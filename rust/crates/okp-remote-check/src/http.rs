//! Enough of HTTP/1.1 for one request on a connection, with the bytes as they came.
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::{Duration, Instant};

const MAX_REQUEST: usize = 64 * 1024;

/// A connection on which everything has to happen before `until`.
pub(crate) struct Timed {
    pub(crate) stream: TcpStream,
    pub(crate) until: Instant,
}

impl Timed {
    pub(crate) fn new(stream: TcpStream, limit: Duration) -> Self {
        Self {
            stream,
            until: Instant::now() + limit,
        }
    }

    fn left(&self) -> io::Result<Duration> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        Ok(left)
    }

    /// The first byte, which stays where it is. `None` when none comes.
    pub(crate) fn first(&self) -> Option<u8> {
        let mut first = [0];
        self.stream.set_read_timeout(Some(self.left().ok()?)).ok()?;
        let count = self.stream.peek(&mut first).ok()?;
        (count > 0).then_some(first[0])
    }

    /// Ends the connection so that what was written arrives: closing with unread
    /// input would reset it. Returns the bytes that still came.
    pub(crate) fn close(&mut self) -> usize {
        let _ = self.stream.shutdown(Shutdown::Write);
        self.until = Instant::now() + Duration::from_secs(1);
        self.drain()
    }

    /// Reads until the other side is done or the time is up.
    pub(crate) fn drain(&mut self) -> usize {
        let (mut sink, mut total) = ([0; 4096], 0);
        while let Ok(count) = self.read(&mut sink)
            && count > 0
        {
            total += count;
        }
        total
    }
}

impl Read for Timed {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            self.stream.set_read_timeout(Some(self.left()?))?;
            match self.stream.read(buffer) {
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                // What a read timeout is called depends on the system.
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    return Err(ErrorKind::TimedOut.into());
                }
                done => return done,
            }
        }
    }
}

impl Write for Timed {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.left()?))?;
        self.stream.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// A request or a reply.
pub(crate) struct Message {
    /// The first line, split at its first two spaces.
    pub(crate) first: [String; 3],
    headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
    /// Everything, byte for byte.
    pub(crate) raw: Vec<u8>,
}

impl Message {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub(crate) fn method(&self) -> &str {
        &self.first[0]
    }

    pub(crate) fn target(&self) -> &str {
        &self.first[1]
    }

    pub(crate) fn path(&self) -> &str {
        self.target().split('?').next().unwrap_or_default()
    }

    pub(crate) fn query(&self, name: &str) -> Option<String> {
        let (_, query) = self.target().split_once('?')?;
        let pairs = query.split('&').filter_map(|pair| pair.split_once('='));
        let value = pairs
            .filter(|(key, _)| *key == name)
            .map(|(_, v)| v)
            .next()?;
        decode(value).filter(|value| !value.is_empty())
    }

    pub(crate) fn status(&self) -> Option<u16> {
        self.first[1].parse().ok()
    }
}

/// Percent decoding. A plus stays a plus.
fn decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        out.push(if byte == b'%' {
            let digits = [bytes.next()?, bytes.next()?];
            u8::from_str_radix(std::str::from_utf8(&digits).ok()?, 16).ok()?
        } else {
            byte
        });
    }
    String::from_utf8(out).ok()
}

/// Reads one request. `arrived` counts every byte, also of one that never ends.
/// `InvalidData` is a broken one, `FileTooLarge` one over the limit, and
/// `Unsupported` one that does not say how long its body is.
pub(crate) fn read_request(stream: &mut impl Read, arrived: &mut usize) -> io::Result<Message> {
    let request = read(stream, arrived, MAX_REQUEST)?;
    let whole = request.target().starts_with('/')
        && ["HTTP/1.0", "HTTP/1.1"].contains(&request.first[2].as_str());
    if !whole {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(request)
}

/// Reads one reply. A reply that ends before its `Content-Length` is an error.
pub(crate) fn read_reply(stream: &mut impl Read) -> io::Result<Message> {
    read(stream, &mut 0, 4 * 1024 * 1024)
}

fn read(stream: &mut impl Read, arrived: &mut usize, limit: usize) -> io::Result<Message> {
    let mut raw = Vec::new();
    let end = loop {
        if let Some(end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        more(stream, &mut raw, arrived, limit)?;
    };
    let broken = || io::Error::from(ErrorKind::InvalidData);
    let head = std::str::from_utf8(&raw[..end]).map_err(|_| broken())?;
    let mut lines = head.split("\r\n");
    let mut parts = lines.next().unwrap_or_default().splitn(3, ' ');
    let first = [(); 3].map(|()| parts.next().unwrap_or_default().to_owned());
    let headers = lines
        .map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.to_ascii_lowercase(), value.trim().to_owned()))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(broken)?;
    let mut message = Message {
        first,
        headers,
        body: Vec::new(),
        raw: Vec::new(),
    };
    let length: usize = match message.header("content-length") {
        _ if message.header("transfer-encoding").is_some() => {
            return Err(ErrorKind::Unsupported.into());
        }
        Some(length) => length.parse().map_err(|_| broken())?,
        None if message.method() == "POST" => return Err(ErrorKind::Unsupported.into()),
        None => 0,
    };
    let total = end.saturating_add(4).saturating_add(length);
    if total > limit {
        return Err(ErrorKind::FileTooLarge.into());
    }
    while raw.len() < total {
        more(stream, &mut raw, arrived, limit)?;
    }
    raw.truncate(total);
    message.body = raw[end + 4..].to_vec();
    message.raw = raw;
    Ok(message)
}

fn more(
    stream: &mut impl Read,
    raw: &mut Vec<u8>,
    arrived: &mut usize,
    limit: usize,
) -> io::Result<()> {
    if raw.len() >= limit {
        return Err(ErrorKind::FileTooLarge.into());
    }
    let mut chunk = [0; 8192];
    let count = stream.read(&mut chunk)?;
    if count == 0 {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    *arrived += count;
    raw.extend_from_slice(&chunk[..count]);
    Ok(())
}

pub(crate) fn reply(status: u16, kind: &str, body: &[u8]) -> Vec<u8> {
    let mut message = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        if status < 400 { "OK" } else { "Refused" },
        body.len(),
    )
    .into_bytes();
    message.extend_from_slice(body);
    message
}
