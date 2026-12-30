//! Local playback origin. AVPlayer and libmpv receive a byte stream with seek
//! support while the device credential stays inside the HTTPS client.

use super::*;
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::thread;

pub struct PlaybackStream {
    url: String,
    closed: Arc<AtomicBool>,
    interrupted: Arc<AtomicBool>,
    listener: thread::Thread,
}

struct Route {
    client: Client,
    remote: String,
    path: String,
    closed: Arc<AtomicBool>,
    interrupted: Arc<AtomicBool>,
}

impl PlaybackStream {
    pub fn open(client: &Client, video: &Video) -> Result<Self, Error> {
        let remote = client.playback_url(video).ok_or(Error::Unavailable)?;
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| Error::Unavailable)?;
        socket
            .set_nonblocking(true)
            .map_err(|_| Error::Unavailable)?;
        let address = socket.local_addr().map_err(|_| Error::Unavailable)?;
        let path = format!("/{}.mp4", uuid::Uuid::new_v4());
        let url = format!("http://{address}{path}");
        let closed = Arc::new(AtomicBool::new(false));
        let interrupted = Arc::new(AtomicBool::new(false));
        let route = Arc::new(Route {
            client: client.clone(),
            remote,
            path,
            closed: Arc::clone(&closed),
            interrupted: interrupted.clone(),
        });
        let worker = thread::Builder::new()
            .name("okp-replay-stream".into())
            .spawn(move || {
                while !route.stopped() {
                    match socket.accept() {
                        Ok((stream, _)) if Arc::strong_count(&route) <= 8 => {
                            let route = Arc::clone(&route);
                            let _ = thread::Builder::new()
                                .name("okp-replay-range".into())
                                .spawn(move || {
                                    let _ = route.serve(stream);
                                });
                        }
                        Ok(_) => {}
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::park_timeout(Duration::from_millis(15));
                        }
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
            })
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            url,
            closed,
            interrupted,
            listener: worker.thread().clone(),
        })
    }

    pub fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::Acquire)
    }

    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for PlaybackStream {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        self.listener.unpark();
    }
}

impl Route {
    fn stopped(&self) -> bool {
        self.closed.load(Ordering::Acquire) || self.client.check_allowed().is_err()
    }

    fn serve(&self, mut socket: TcpStream) -> io::Result<()> {
        socket.set_read_timeout(Some(Duration::from_secs(2)))?;
        socket.set_write_timeout(Some(Duration::from_secs(3)))?;
        let mut reader = BufReader::new(&mut socket).take(8192);
        let mut first = String::new();
        reader.read_line(&mut first)?;
        let mut parts = first.split_ascii_whitespace();
        let (Some(method @ ("HEAD" | "GET")), Some(path), Some("HTTP/1.0" | "HTTP/1.1"), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return status(&mut socket, "400 Bad Request");
        };
        if path != self.path {
            return status(&mut socket, "404 Not Found");
        }
        let mut range = None;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header)? == 0 {
                return status(&mut socket, "400 Bad Request");
            }
            if header == "\r\n" {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("range")
            {
                let value = value.trim();
                if range.is_some() || !valid_range(value) {
                    return status(&mut socket, "416 Range Not Satisfiable");
                }
                range = Some(value.to_owned());
            }
        }
        if self.stopped() {
            return status(&mut socket, "503 Service Unavailable");
        }
        let mut request = if method == "HEAD" {
            self.client.agent.head(&self.remote)
        } else {
            self.client.agent.get(&self.remote)
        }
        .header("Authorization", self.client.authorization.clone());
        if let Some(range) = range {
            request = request.header("Range", range);
        }
        let reply = request
            .config()
            .timeout_global(Some(Duration::from_secs(1800)))
            .timeout_recv_response(Some(Duration::from_secs(2)))
            .build()
            .call();
        let Ok(reply) = reply else {
            self.interrupted.store(true, Ordering::Release);
            return status(&mut socket, "502 Bad Gateway");
        };
        let code = match reply.status().as_u16() {
            200 => "200 OK",
            206 => "206 Partial Content",
            416 => "416 Range Not Satisfiable",
            _ => {
                self.interrupted.store(true, Ordering::Release);
                return status(&mut socket, "502 Bad Gateway");
            }
        };
        write!(
            socket,
            "HTTP/1.1 {code}\r\nConnection: close\r\nCache-Control: no-store\r\n"
        )?;
        for name in [
            "content-type",
            "content-range",
            "content-length",
            "accept-ranges",
        ] {
            if let Some(value) = reply.headers().get(name).and_then(|h| h.to_str().ok()) {
                write!(socket, "{name}: {value}\r\n")?;
            }
        }
        socket.write_all(b"\r\n")?;
        if method == "GET" {
            let length = reply
                .headers()
                .get("content-length")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok());
            let mut received = 0u64;
            let mut body = reply.into_body().into_reader();
            let mut buffer = vec![0; 64 * 1024];
            while !self.stopped() {
                let read = match body.read(&mut buffer) {
                    Ok(read) => read,
                    Err(error) => {
                        self.interrupted.store(true, Ordering::Release);
                        return Err(error);
                    }
                };
                if read == 0 {
                    if length.is_some_and(|length| received < length) {
                        self.interrupted.store(true, Ordering::Release);
                    }
                    break;
                }
                received += read as u64;
                socket.write_all(&buffer[..read])?;
            }
        }
        Ok(())
    }
}

fn valid_range(range: &str) -> bool {
    range
        .strip_prefix("bytes=")
        .and_then(|bounds| bounds.split_once('-'))
        .is_some_and(|(start, end)| {
            !(start.is_empty() && end.is_empty())
                && start.bytes().chain(end.bytes()).all(|c| c.is_ascii_digit())
        })
}

fn status(socket: &mut TcpStream, code: &str) -> io::Result<()> {
    write!(
        socket,
        "HTTP/1.1 {code}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    )
}
