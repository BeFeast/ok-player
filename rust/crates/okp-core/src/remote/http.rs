//! One bounded HTTP/1.1 request per connection. Written by hand because the
//! contract allows so little: no chunked bodies, no keep-alive, no upgrades.
use serde_json::{Value, json};
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::{Duration, Instant};

/// Head and body together.
pub(super) const MAX_REQUEST: usize = 64 * 1024;
const MAX_HEADERS: usize = 100;
/// A slow or silent client gives its place back after this long.
const READ_DEADLINE: Duration = Duration::from_secs(8);
const WRITE_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug)]
pub(super) struct ApiError {
    pub(super) status: u16,
    pub(super) code: &'static str,
    pub(super) message: String,
    pub(super) attempts_left: Option<u32>,
    /// Seconds.
    pub(super) retry_after: Option<u64>,
}

impl ApiError {
    pub(super) fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            attempts_left: None,
            retry_after: None,
        }
    }

    pub(super) fn bad_request() -> Self {
        Self::new(
            400,
            "bad_request",
            "The player did not understand this request.",
        )
    }

    fn render(&self) -> Vec<u8> {
        let mut error = json!({"code":self.code,"message":self.message});
        if let Some(left) = self.attempts_left {
            error["attempts_left"] = left.into();
        }
        if let Some(seconds) = self.retry_after {
            error["retry_after"] = seconds.into();
        }
        json_message(self.status, &json!({"error":error}))
    }
}

pub(super) enum Reply {
    Json(u16, Value),
    Jpeg(Vec<u8>),
}

pub(super) struct Request {
    pub(super) method: String,
    /// As it was sent, for the signature.
    pub(super) target: String,
    pub(super) path: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    pub(super) body: Vec<u8>,
}

impl Request {
    pub(super) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// An empty value counts as absent.
    pub(super) fn query(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .filter(|value| !value.is_empty())
    }
}

pub(super) enum ReadError {
    /// The client went away or never finished: there is nobody to answer.
    Gone,
    Refused(ApiError),
}

impl From<ApiError> for ReadError {
    fn from(error: ApiError) -> Self {
        Self::Refused(error)
    }
}

pub(super) fn read(stream: &mut TcpStream) -> Result<Request, ReadError> {
    let deadline = Instant::now() + READ_DEADLINE;
    let mut data = Vec::with_capacity(2048);
    let head_end = loop {
        if let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        if data.len() >= MAX_REQUEST {
            return Err(too_large().into());
        }
        fill(stream, &mut data, deadline)?;
    };
    let (mut request, length) = parse_head(&data[..head_end])?;
    let total = (head_end + 4)
        .checked_add(length)
        .filter(|total| *total <= MAX_REQUEST)
        .ok_or_else(too_large)?;
    while data.len() < total {
        fill(stream, &mut data, deadline)?;
    }
    request.body = data[head_end + 4..total].to_vec();
    Ok(request)
}

fn fill(stream: &mut TcpStream, data: &mut Vec<u8>, deadline: Instant) -> Result<(), ReadError> {
    let mut chunk = [0; 8192];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return Err(ReadError::Gone);
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(ReadError::Gone),
            Ok(count) => {
                data.extend_from_slice(&chunk[..count]);
                return Ok(());
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Err(ReadError::Gone),
        }
    }
}

fn too_large() -> ApiError {
    ApiError::new(413, "too_large", "This request is too large.")
}

fn parse_head(head: &[u8]) -> Result<(Request, usize), ApiError> {
    let bad = ApiError::bad_request;
    let head = std::str::from_utf8(head).map_err(|_| bad())?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(target), Some("HTTP/1.1" | "HTTP/1.0"), None) =
        (first.next(), first.next(), first.next(), first.next())
    else {
        return Err(bad());
    };
    if !target.starts_with('/') || !target.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(bad());
    }
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or_else(bad)?;
        // This also refuses folded lines, which start with a space.
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            || value.bytes().any(|b| b.is_ascii_control() && b != b'\t')
            || headers.len() == MAX_HEADERS
        {
            return Err(bad());
        }
        let name = name.to_ascii_lowercase();
        // Two readers of one request must never see two different answers.
        if matches!(
            name.as_str(),
            "host" | "origin" | "authorization" | "content-length" | "content-type"
        ) && headers.iter().any(|(known, _)| *known == name)
        {
            return Err(bad());
        }
        headers.push((name, value.trim().to_owned()));
    }
    let find = |wanted: &str| {
        headers
            .iter()
            .find(|(name, _)| name == wanted)
            .map(|(_, value)| value.as_str())
    };
    let needs_length = || {
        ApiError::new(
            411,
            "length_required",
            "This request has to say how long its body is.",
        )
    };
    if find("transfer-encoding").is_some() {
        return Err(needs_length());
    }
    let length = match find("content-length") {
        Some(text) if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) => {
            text.parse::<usize>().map_err(|_| too_large())?
        }
        Some(_) => return Err(bad()),
        None if method == "POST" => return Err(needs_length()),
        None => 0,
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            Some((decode(name)?, decode(value)?))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(bad)?;
    Ok((
        Request {
            method: method.to_owned(),
            target: target.to_owned(),
            path: path.to_owned(),
            query,
            headers,
            body: Vec::new(),
        },
        length,
    ))
}

/// Percent decoding. A plus stays a plus: `URLComponents` on the phone does not
/// escape it, and the contract has no form encoding.
fn decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            out.push((high * 16 + low) as u8);
        } else {
            out.push(byte);
        }
    }
    String::from_utf8(out).ok()
}

pub(super) fn write(stream: &mut TcpStream, reply: &Result<Reply, ApiError>) {
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    if stream.write_all(&render(reply)).is_err() {
        return;
    }
    // Closing with unread input resets the connection and can destroy the
    // reply on its way. Take what is left, within bounds.
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let end = Instant::now() + Duration::from_secs(1);
    let mut sink = [0; 8192];
    while Instant::now() < end && matches!(stream.read(&mut sink), Ok(count) if count > 0) {}
}

/// A short refusal that fits the empty send buffer of a new connection.
pub(super) fn write_and_leave(stream: &mut TcpStream, error: &ApiError) {
    let _ = stream.set_nonblocking(true);
    let _ = stream.write(&error.render());
}

fn render(reply: &Result<Reply, ApiError>) -> Vec<u8> {
    match reply {
        Ok(Reply::Json(status, value)) => json_message(*status, value),
        Ok(Reply::Jpeg(bytes)) => message(200, "image/jpeg", "private, max-age=3600", bytes),
        Err(error) => error.render(),
    }
}

fn json_message(status: u16, value: &Value) -> Vec<u8> {
    message(
        status,
        "application/json; charset=utf-8",
        "no-store",
        value.to_string().as_bytes(),
    )
}

fn message(status: u16, kind: &str, cache: &str, body: &[u8]) -> Vec<u8> {
    let mut message = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: {cache}\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        reason(status),
        body.len(),
    )
    .into_bytes();
    message.extend_from_slice(body);
    message
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_values_are_decoded_and_broken_escapes_refused() {
        let head = |target: &str| {
            parse_head(format!("GET {target} HTTP/1.1\r\nHost: localhost").as_bytes())
        };
        let (request, _) = head("/v1/search?q=%D0%BA%D0%B8%D0%BD%D0%BE+1&cursor=").unwrap();
        assert_eq!(request.path, "/v1/search");
        assert_eq!(request.query("q"), Some("кино+1"));
        assert_eq!(request.query("cursor"), None);
        for target in ["/v1/search?q=%", "/v1/search?q=%zz", "/v1/search?q=%ff"] {
            assert_eq!(head(target).err().unwrap().status, 400, "{target}");
        }
    }
}
