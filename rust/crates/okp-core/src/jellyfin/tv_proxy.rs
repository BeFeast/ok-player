//! A per-playback loopback origin for AVPlayer. Only the master supplied by
//! PlaybackInfo and resources referenced by its playlists have local routes.
//! The authenticated transport, query strings and upstream errors stay here.
use super::Failure;
use crate::sha256sums::sha256_hex;
use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
use ureq::http::{Response, Uri};
use uuid::Uuid;

const MAX_MANIFEST: u64 = 16 * 1024 * 1024;
const MAX_ROUTES: usize = 32768;
type Get = dyn Fn(&str, Option<&str>) -> Result<Response<ureq::Body>, Failure> + Send + Sync;

pub(super) struct Proxy {
    url: String,
    done: Arc<AtomicBool>,
    listener: thread::Thread,
}

impl Proxy {
    pub(super) fn start(
        origin: &str,
        item: Uuid,
        master: &str,
        get: impl Fn(&str, Option<&str>) -> Result<Response<ureq::Body>, Failure>
        + Send
        + Sync
        + 'static,
        stop: impl FnOnce() + Send + 'static,
    ) -> Result<Self, Failure> {
        let socket =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| Failure::Unavailable)?;
        socket
            .set_nonblocking(true)
            .map_err(|_| Failure::Unavailable)?;
        let local = socket.local_addr().map_err(|_| Failure::Unavailable)?;
        let mut routes = Routes {
            origin: origin.parse().map_err(|_| Failure::InvalidServer)?,
            item,
            prefix: Uuid::new_v4(),
            bytes: 0,
            paths: HashMap::new(),
        };
        let path = routes.register(master, true)?;
        let url = format!("http://{local}{path}");
        let done = Arc::new(AtomicBool::new(false));
        let session = Arc::new(Session {
            routes: Mutex::new(routes),
            done: done.clone(),
            get: Box::new(get),
        });
        let worker = thread::Builder::new()
            .name("tv-hls".into())
            .spawn(move || {
                while !session.done.load(Ordering::Acquire) {
                    match socket.accept() {
                        Ok((stream, _)) => {
                            // Only the listener and active requests own this Arc.
                            if Arc::strong_count(&session) <= 8 {
                                let request = session.clone();
                                let _ = thread::Builder::new().name("tv-hls-get".into()).spawn(
                                    move || {
                                        let _ = request.serve(stream);
                                    },
                                );
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::park_timeout(Duration::from_millis(15));
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                drop(socket);
                stop();
            })
            .map_err(|_| Failure::Unavailable)?;
        Ok(Self {
            url,
            done,
            listener: worker.thread().clone(),
        })
    }

    pub(super) fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        self.listener.unpark();
    }
}

struct Routes {
    origin: Uri,
    item: Uuid,
    prefix: Uuid,
    bytes: usize,
    paths: HashMap<String, String>,
}

impl Routes {
    // Both Jellyfin playlists live directly under /Videos/{id}/. Resolve only
    // their known children, never a URL chosen by the loopback client.
    fn register(&mut self, raw: &str, master: bool) -> Result<String, Failure> {
        if raw.len() > 16384 || raw.contains(['#', '\\']) || raw.starts_with("//") {
            return Err(Failure::InvalidReply);
        }
        let full = raw.split('?').next().unwrap_or_default().contains("://");
        let uri: Uri = if full || raw.starts_with('/') {
            raw.to_owned()
        } else {
            format!("/Videos/{}/{raw}", self.item)
        }
        .parse()
        .map_err(|_| Failure::InvalidReply)?;
        let base = self.origin.path().trim_end_matches('/');
        let path = if full {
            if uri.scheme() != self.origin.scheme() || uri.authority() != self.origin.authority() {
                return Err(Failure::InvalidReply);
            }
            uri.path().strip_prefix(base).ok_or(Failure::InvalidReply)?
        } else {
            uri.path().strip_prefix(base).unwrap_or(uri.path())
        };
        let mut parts = path.splitn(4, '/');
        if parts.next() != Some("")
            || !parts
                .next()
                .is_some_and(|p| p.eq_ignore_ascii_case("Videos"))
            || !parts.next().is_some_and(|id| {
                matches!(id.len(), 32 | 36) && Uuid::parse_str(id).ok() == Some(self.item)
            })
        {
            return Err(Failure::InvalidReply);
        }
        let tail = parts.next().ok_or(Failure::InvalidReply)?;
        let ext = match tail {
            "master.m3u8" if master => "m3u8",
            "main.m3u8" if !master => "m3u8",
            _ if !master => {
                let (number, ext) = tail
                    .strip_prefix("hls1/main/")
                    .and_then(|s| s.split_once('.'))
                    .ok_or(Failure::InvalidReply)?;
                if !(number == "-1" || number.parse::<u32>().is_ok())
                    || !matches!(ext, "ts" | "mp4" | "m4s")
                {
                    return Err(Failure::InvalidReply);
                }
                ext
            }
            _ => return Err(Failure::InvalidReply),
        };
        let mut route = path.to_owned();
        for param in uri
            .query()
            .unwrap_or("")
            .split('&')
            .filter(|s| !s.is_empty())
        {
            let key = param.split('=').next().unwrap_or_default();
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            {
                return Err(Failure::InvalidReply);
            }
            if key.eq_ignore_ascii_case("api_key") || key.eq_ignore_ascii_case("apikey") {
                continue;
            }
            route.push(if route.len() == path.len() { '?' } else { '&' });
            route.push_str(param);
        }
        // AVPlayer may request the same playlist repeatedly, including HEAD
        // before GET. Preserve segment identities across these refreshes.
        let key = if master {
            format!("/{}/master.m3u8", self.prefix.simple())
        } else {
            let hash = sha256_hex(route.as_bytes());
            format!("/{}/{hash}.{ext}", self.prefix.simple())
        };
        if !self.paths.contains_key(&key) {
            if self.paths.len() >= MAX_ROUTES
                || self.bytes + route.len() > 2 * MAX_MANIFEST as usize
            {
                return Err(Failure::InvalidReply);
            }
            self.bytes += route.len();
            self.paths.insert(key.clone(), route);
        }
        Ok(key)
    }

    fn rewrite(&mut self, input: &str) -> Result<String, Failure> {
        let mut lines = input.lines();
        if lines.next() != Some("#EXTM3U") {
            return Err(Failure::InvalidReply);
        }
        let mut result = String::from("#EXTM3U\n");
        for line in lines.map(str::trim).filter(|s| !s.is_empty()) {
            if !line.starts_with('#') {
                result.push_str(&self.register(line, false)?);
            } else if !line.starts_with("#EXT") || line.starts_with("#EXT-X-IMAGE-STREAM-INF:") {
                // Jellyfin advertises optional Trickplay thumbnails in the
                // master. They have their own authenticated playlist outside
                // the video routes. Omit it without granting access to it.
                continue;
            } else if let Some((before, attr)) = line.split_once("URI=\"") {
                let (uri, after) = attr.split_once('"').ok_or(Failure::InvalidReply)?;
                if !matches!(before.chars().last(), Some(':' | ',')) || after.contains("URI=") {
                    return Err(Failure::InvalidReply);
                }
                result.push_str(before);
                result.push_str("URI=\"");
                result.push_str(&self.register(uri, false)?);
                result.push('"');
                result.push_str(after);
            } else if line.contains("URI=") || line.contains("://") {
                return Err(Failure::InvalidReply);
            } else {
                result.push_str(line);
            }
            result.push('\n');
        }
        let lower = result.to_ascii_lowercase();
        if lower.contains("api_key") || lower.contains("apikey") || lower.contains("://") {
            return Err(Failure::InvalidReply);
        }
        Ok(result)
    }
}

struct Session {
    routes: Mutex<Routes>,
    done: Arc<AtomicBool>,
    get: Box<Get>,
}

fn reject(stream: &mut TcpStream, code: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {code}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

fn valid_range(range: &str) -> bool {
    let Some((from, to)) = range.strip_prefix("bytes=").and_then(|r| r.split_once('-')) else {
        return false;
    };
    if from.is_empty() {
        return to.parse::<u64>().is_ok_and(|n| n > 0);
    }
    from.parse::<u64>()
        .is_ok_and(|start| to.is_empty() || to.parse::<u64>().is_ok_and(|n| n >= start))
}

impl Session {
    fn serve(&self, mut stream: TcpStream) -> io::Result<()> {
        // Darwin can inherit O_NONBLOCK from the listening socket. The worker
        // reads the HTTP request with a timeout even when accept precedes GET.
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut reader = BufReader::new(&stream).take(16384);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let mut words = line.split_ascii_whitespace();
        let head = match words.next() {
            Some("GET") => false,
            Some("HEAD") => true,
            _ => return reject(&mut stream, "405 Method Not Allowed"),
        };
        let name = words.next().unwrap_or_default();
        let Some(path) = self.routes.lock().unwrap().paths.get(name).cloned() else {
            return reject(&mut stream, "404 Not Found");
        };
        let mut range = None;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header)? == 0 {
                return reject(&mut stream, "400 Bad Request");
            }
            if header == "\r\n" || header == "\n" {
                break;
            }
            if let Some((key, value)) = header.split_once(':')
                && key.eq_ignore_ascii_case("range")
            {
                if range.is_some() || !valid_range(value.trim()) {
                    return reject(&mut stream, "416 Range Not Satisfiable");
                }
                range = Some(value.trim().to_owned());
            }
        }
        if self.done.load(Ordering::Acquire) {
            return Ok(());
        }
        let playlist = name.ends_with(".m3u8");
        let range = if playlist { None } else { range.as_deref() };
        let Ok(response) = (self.get)(&path, range) else {
            return reject(&mut stream, "502 Bad Gateway");
        };
        match response.status().as_u16() {
            200 => (),
            206 if range.is_some() => (),
            416 => return reject(&mut stream, "416 Range Not Satisfiable"),
            _ => return reject(&mut stream, "502 Bad Gateway"),
        }
        if playlist {
            let mut body = String::new();
            response
                .into_body()
                .into_reader()
                .take(MAX_MANIFEST + 1)
                .read_to_string(&mut body)?;
            if body.len() as u64 > MAX_MANIFEST {
                return reject(&mut stream, "502 Bad Gateway");
            }
            let result = self.routes.lock().unwrap().rewrite(&body);
            let Ok(data) = result else {
                return reject(&mut stream, "502 Bad Gateway");
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                data.len()
            )?;
            if !head {
                stream.write_all(data.as_bytes())?;
            }
            return Ok(());
        }
        let mime = if name.ends_with(".ts") {
            "video/mp2t"
        } else {
            "video/mp4"
        };
        write!(
            stream,
            "HTTP/1.1 {}\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\nConnection: close\r\n",
            response.status()
        )?;
        for h in ["Content-Length", "Content-Range"] {
            if let Some(v) = response.headers().get(h).and_then(|v| v.to_str().ok()) {
                write!(stream, "{h}: {v}\r\n")?;
            }
        }
        write!(stream, "\r\n")?;
        if !head {
            let mut upstream = response.into_body().into_reader();
            let mut buf = [0; 32768];
            while !self.done.load(Ordering::Acquire) {
                let n = upstream.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                stream.write_all(&buf[..n])?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const ORIGIN: &str = "https://media.example.test/sub";

    fn load(url: &Uri, target: &str, headers: &str) -> String {
        let mut stream = TcpStream::connect(url.authority().unwrap().as_str()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            stream,
            "GET {target} HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n"
        )
        .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply
    }

    #[test]
    fn avplayer_gets_local_playlists_and_ranges_without_access_to_credentials() {
        let id = Uuid::new_v4();
        let master = format!(
            "{ORIGIN}/Videos/{}/master.m3u8?api_key=secret&VideoCodec=h264",
            id.simple()
        );
        let (notify, stopped) = mpsc::channel();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let proxy = Proxy::start(ORIGIN, id, &master, move |path, range| {
            seen.lock().unwrap().push((path.to_owned(), range.map(str::to_owned)));
            let reply = Response::builder().header("Set-Cookie", "secret");
            Ok(if path.contains("master.m3u8") {
                reply.body(ureq::Body::builder().data(
                    "#EXTM3U\r\n#EXT-X-STREAM-INF:BANDWIDTH=800000\r\nmain.m3u8?Api_Key=secret&PlaySessionId=abc\r\n"
                )).unwrap()
            } else if path.contains("main.m3u8") {
                reply.body(ureq::Body::builder().data(format!(
                    "#EXTM3U\n#EXT-X-MAP:URI=\"hls1/main/-1.mp4?api_key=secret\"\n#EXTINF:4,\n/sub/Videos/{id}/hls1/main/0.mp4?api_key=secret\n#EXT-X-ENDLIST\n"
                ))).unwrap()
            } else if path.ends_with("-1.mp4") {
                reply.body(ureq::Body::builder().data("init")).unwrap()
            } else {
                reply.status(206).header("Content-Range", "bytes 2-3/8")
                    .header("Content-Length", "2")
                    .body(ureq::Body::builder().data("ab")).unwrap()
            })
        }, move || { let _ = notify.send(()); }).unwrap();
        let url: Uri = proxy.url().parse().unwrap();
        assert_eq!(url.host(), Some("127.0.0.1"));
        assert!(url.path().ends_with("/master.m3u8"));
        assert!(url.query().is_none());
        let root = load(&url, url.path(), "");
        let child = root.lines().last().unwrap();
        assert!(child.starts_with('/') && child.ends_with(".m3u8"));
        let list = load(&url, child, "");
        assert_eq!(list, load(&url, child, ""));
        let init = list
            .split("URI=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        let part = list.lines().find(|l| l.ends_with(".mp4")).unwrap();
        let first = load(&url, init, "");
        assert!(first.ends_with("\r\n\r\ninit"));
        let segment = load(&url, part, "Range: bytes=2-3\r\nAuthorization: fake\r\n");
        assert!(segment.starts_with("HTTP/1.1 206"));
        assert!(segment.contains("Content-Range: bytes 2-3/8"));
        assert!(segment.ends_with("\r\n\r\nab"));
        for reply in [root.as_str(), &list, &first, &segment] {
            assert!(!reply.contains("secret") && !reply.contains("PlaySessionId"));
        }
        assert!(load(&url, &format!("{part}?extra=bad"), "").starts_with("HTTP/1.1 404"));
        assert!(load(&url, part, "Range: bytes=2-3,4-6\r\n").starts_with("HTTP/1.1 416"));
        let get = calls.lock().unwrap();
        assert_eq!(get.len(), 5);
        assert_eq!(
            get[0].0,
            format!("/Videos/{}/master.m3u8?VideoCodec=h264", id.simple())
        );
        assert_eq!(
            get[1].0,
            format!("/Videos/{id}/main.m3u8?PlaySessionId=abc")
        );
        assert_eq!(get[3].0, format!("/Videos/{id}/hls1/main/-1.mp4"));
        assert_eq!(
            get[4],
            (
                format!("/Videos/{id}/hls1/main/0.mp4"),
                Some("bytes=2-3".to_owned())
            )
        );
        drop(proxy);
        stopped.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(TcpStream::connect(url.authority().unwrap().as_str()).is_err());
    }

    #[test]
    fn jellyfin_trickplay_does_not_block_the_video_or_expose_its_key() {
        let id = Uuid::new_v4();
        let (sent, received) = mpsc::channel();
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            move |path, _| {
                sent.send(path.to_owned()).unwrap();
                let data = if path.ends_with("master.m3u8") {
                    concat!(
                        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=4283994,RESOLUTION=1920x800\n",
                        "main.m3u8?MediaSourceId=film\n",
                        "#EXT-X-IMAGE-STREAM-INF:BANDWIDTH=7934,RESOLUTION=320x132,",
                        "CODECS=\"jpeg\",URI=\"Trickplay/320/tiles.m3u8?ApiKey=secret&MediaSourceId=film\"\n"
                    )
                } else {
                    "#EXTM3U\n#EXTINF:4,\nhls1/main/0.ts\n#EXT-X-ENDLIST\n"
                };
                Ok(Response::new(ureq::Body::builder().data(data)))
            },
            || {},
        )
        .unwrap();
        let url = proxy.url().parse::<Uri>().unwrap();
        let master = load(&url, url.path(), "");
        assert!(master.starts_with("HTTP/1.1 200"), "{master}");
        assert!(master.contains("#EXT-X-STREAM-INF:BANDWIDTH=4283994"));
        assert!(!master.contains("IMAGE-STREAM") && !master.contains("secret"));
        let child = master.lines().last().unwrap();
        assert!(child.ends_with(".m3u8"));
        assert!(load(&url, child, "").contains(".ts\n#EXT-X-ENDLIST"));
        assert_eq!(
            received.try_iter().collect::<Vec<_>>(),
            [
                format!("/Videos/{id}/master.m3u8"),
                format!("/Videos/{id}/main.m3u8?MediaSourceId=film"),
            ]
        );
    }

    #[test]
    fn playlists_cannot_expand_the_authenticated_origin_or_item() {
        let id = Uuid::new_v4();
        let mut routes = Routes {
            origin: ORIGIN.parse().unwrap(),
            item: id,
            prefix: Uuid::new_v4(),
            bytes: 0,
            paths: HashMap::new(),
        };
        let master = format!("/Videos/{id}/master.m3u8");
        for server in [
            "https://other.example.test/sub",
            "http://media.example.test/sub",
            "https://media.example.test",
            "https://media.example.test:8443/sub",
            "//media.example.test/sub",
        ] {
            assert!(routes.register(&format!("{server}{master}"), true).is_err());
        }
        assert!(routes.register(&master, true).is_ok());
        assert!(routes.register("hls1/main/42.ts", false).is_ok());
        for path in [
            "../main.m3u8",
            "%2e%2e/main.m3u8",
            "hls1/main/../../0.ts",
            "http://other.example.test/main.m3u8",
            "main.m3u8?api%5fkey=secret",
            "//other.example.test/main.m3u8",
            "/System/Info",
            "main.m3u8#fragment",
        ] {
            assert!(routes.rewrite(&format!("#EXTM3U\n{path}\n")).is_err());
            assert!(
                routes
                    .rewrite(&format!("#EXTM3U\n#EXT-X-MAP:URI=\"{path}\"\n"))
                    .is_err()
            );
        }
        let other = Uuid::new_v4();
        assert!(
            routes
                .register(&format!("{ORIGIN}/Videos/{other}/main.m3u8"), false)
                .is_err()
        );
    }

    #[test]
    fn upstream_errors_are_never_forwarded() {
        let id = Uuid::new_v4();
        let proxy = Proxy::start(
            ORIGIN,
            id,
            &format!("/Videos/{id}/master.m3u8"),
            |_, _| {
                Ok(Response::builder()
                    .status(302)
                    .header("Location", "https://example.test/secret")
                    .body(ureq::Body::builder().data("secret"))
                    .unwrap())
            },
            || {},
        )
        .unwrap();
        let url = proxy.url().parse::<Uri>().unwrap();
        let reply = load(&url, url.path(), "");
        assert!(reply.starts_with("HTTP/1.1 502") && !reply.contains("secret"));
    }
}
