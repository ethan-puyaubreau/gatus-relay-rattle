// Everything that touches bytes on a socket: the webhook server and the Telegram client.

use crate::core::Event;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

pub const MAX_HEADERS: usize = 8192;
pub const MAX_BODY: usize = 4096;

// ------------------------------------------------------------------ webhook

pub struct Request {
    pub method: String,
    pub path: String,
    pub authorization: String,
    pub body: String,
}

pub enum ReadError {
    Closed,
    Bad(u16),
}

/// Read one HTTP/1.1 request, with a hard overall deadline.
pub fn read_request(stream: &mut TcpStream, deadline: Instant) -> Result<Request, ReadError> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 1024];
    let head_end;
    loop {
        if let Some(p) = find(&buf, b"\r\n\r\n") {
            head_end = p;
            break;
        }
        if buf.len() > MAX_HEADERS {
            return Err(ReadError::Bad(431));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ReadError::Bad(408));
        }
        let _ = stream.set_read_timeout(Some(left));
        match stream.read(&mut chunk) {
            Ok(0) => return Err(ReadError::Closed),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                return Err(ReadError::Bad(408))
            }
            Err(_) => return Err(ReadError::Closed),
        }
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut authorization = String::new();
    let mut length: Option<usize> = None;
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            if k == "authorization" {
                authorization = v.to_string();
            } else if k == "content-length" {
                length = v.parse().ok();
            } else if k == "transfer-encoding" {
                return Err(ReadError::Bad(411));
            }
        }
    }
    let mut body: Vec<u8> = buf[head_end + 4..].to_vec();
    if method == "POST" {
        let want = match length {
            Some(n) => n,
            None => return Err(ReadError::Bad(411)),
        };
        if want > MAX_BODY {
            return Err(ReadError::Bad(413));
        }
        while body.len() < want {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ReadError::Bad(408));
            }
            let _ = stream.set_read_timeout(Some(left));
            match stream.read(&mut chunk) {
                Ok(0) => return Err(ReadError::Closed),
                Ok(n) => body.extend_from_slice(&chunk[..n]),
                Err(_) => return Err(ReadError::Bad(408)),
            }
        }
        body.truncate(want);
    } else {
        body.clear();
    }
    Ok(Request {
        method,
        path,
        authorization,
        body: String::from_utf8_lossy(&body).to_string(),
    })
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

pub fn respond(stream: &mut TcpStream, code: u16, body: &str) {
    let reason = match code {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Service Unavailable",
    };
    let msg = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n{}",
        code,
        reason,
        body.len(),
        body
    );
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.write_all(msg.as_bytes());
}

/// Constant-time comparison of the bearer token.
pub fn token_ok(header: &str, token: &str) -> bool {
    let want = format!("Bearer {}", token);
    let (a, b) = (header.as_bytes(), want.as_bytes());
    let mut diff = (a.len() != b.len()) as u8;
    for i in 0..b.len() {
        let x = if i < a.len() { a[i] } else { 0 };
        diff |= x ^ b[i];
    }
    diff == 0
}

fn clean(s: &str, max: usize) -> String {
    let mut o = String::new();
    for c in s.chars() {
        let c = if c.is_control() { ' ' } else { c };
        if o.len() + c.len_utf8() > max {
            break;
        }
        o.push(c);
    }
    o.trim().to_string()
}

/// `STATE\ngroup\nname\nurl\nerrors...`  (errors is everything after the fourth newline)
pub fn parse_event(body: &str) -> Result<Event, &'static str> {
    let mut it = body.splitn(5, '\n');
    let state = it.next().unwrap_or("").trim();
    let group = it.next().ok_or("missing group")?;
    let name = it.next().ok_or("missing name")?;
    let url = it.next().ok_or("missing url")?;
    let errors = it.next().unwrap_or("");
    let triggered = match state {
        "TRIGGERED" => true,
        "RESOLVED" => false,
        _ => return Err("state must be TRIGGERED or RESOLVED"),
    };
    let name = clean(name, 120);
    if name.is_empty() {
        return Err("empty name");
    }
    Ok(Event {
        triggered,
        group: clean(group, 120),
        name,
        url: clean(url, 200),
        errors: clean(errors, 200),
    })
}

// ----------------------------------------------------------------- telegram

pub enum Outcome {
    /// Telegram accepted; the message id (0 if the reply had none).
    Ok(i64),
    /// Retrying will not help (a 4xx that is not 429).
    Refused(String),
    /// Try again later, after at least this many seconds.
    Retry(u64),
}

pub fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn chat(chat_id: &str) -> String {
    if !chat_id.is_empty() && chat_id.trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) {
        chat_id.to_string()
    } else {
        json_str(chat_id)
    }
}

pub fn send_body(chat_id: &str, text: &str, reply_to: i64) -> String {
    let mut b = format!(
        "{{\"chat_id\":{},\"text\":{},\"parse_mode\":\"HTML\",\"disable_web_page_preview\":true",
        chat(chat_id),
        json_str(text)
    );
    if reply_to > 0 {
        b.push_str(&format!(",\"reply_parameters\":{{\"message_id\":{}}}", reply_to));
    }
    b.push('}');
    b
}

pub fn edit_body(chat_id: &str, tg: i64, text: &str) -> String {
    format!(
        "{{\"chat_id\":{},\"message_id\":{},\"text\":{},\"parse_mode\":\"HTML\",\"disable_web_page_preview\":true}}",
        chat(chat_id),
        tg,
        json_str(text)
    )
}

fn after<'a>(hay: &'a str, key: &str) -> Option<&'a str> {
    hay.find(key).map(|i| &hay[i + key.len()..])
}

fn leading_number(s: &str) -> Option<i64> {
    let s = s.trim_start();
    let end = s.find(|c: char| !c.is_ascii_digit() && c != '-').unwrap_or(s.len());
    s[..end].parse().ok()
}

/// Interpret an HTTP status and JSON body from the Bot API.
pub fn classify(status: u16, raw: &str) -> Outcome {
    // Match on a whitespace-free copy so that the JSON layout does not matter.
    let compact: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let body = compact.as_str();
    if status == 200 && body.contains("\"ok\":true") {
        let id = after(body, "\"message_id\":").and_then(leading_number).unwrap_or(0);
        return Outcome::Ok(id);
    }
    if status == 400 && raw.contains("message is not modified") {
        return Outcome::Ok(0);
    }
    if status == 429 {
        let wait = after(body, "\"retry_after\":").and_then(leading_number).unwrap_or(5);
        return Outcome::Retry(wait.max(1) as u64);
    }
    if status >= 500 || status == 0 {
        return Outcome::Retry(0);
    }
    // A bad or revoked token (Telegram also answers 404 to one), or a blocked bot: that is an
    // operator's mistake, not the message's. Keep the message, so /healthz turns red.
    if status == 401 || status == 403 || status == 404 {
        return Outcome::Retry(30);
    }
    Outcome::Refused(format!("HTTP {}: {}", status, clean(raw, 160)))
}

/// POST `body` as JSON to `base`+`path`, where `base` looks like `http://host:port`.
/// Returns (status, body); status 0 means a transport failure.
pub fn post_json(base: &str, path: &str, body: &str) -> (u16, String) {
    let hostport = base.trim_start_matches("http://").trim_end_matches('/');
    let addr = match hostport.to_socket_addrs().ok().and_then(|mut a| a.next()) {
        Some(a) => a,
        None => return (0, format!("cannot resolve {}", hostport)),
    };
    let mut s = match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
        Ok(s) => s,
        Err(e) => return (0, format!("connect: {}", e)),
    };
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
    let req = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        path,
        hostport,
        body.len(),
        body
    );
    if let Err(e) = s.write_all(req.as_bytes()) {
        return (0, format!("write: {}", e));
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || buf.len() > 65536 {
            break;
        }
        let _ = s.set_read_timeout(Some(left));
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    let status: u16 = text
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = match text.find("\r\n\r\n") {
        Some(i) => text[i + 4..].to_string(),
        None => String::new(),
    };
    (status, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_parsing() {
        let e = parse_event("TRIGGERED\nCore & Infra\nsso\nhttps://x\n[STATUS] == 500\nline two").unwrap();
        assert!(e.triggered);
        assert_eq!(e.key(), "Core & Infra/sso");
        assert!(e.errors.contains("500") && e.errors.contains("line two"));
        assert!(parse_event("MAYBE\na\nb\nc\nd").is_err());
        assert!(parse_event("RESOLVED\na\n\nc\n").is_err());
        assert!(parse_event("TRIGGERED\na").is_err());
        let e = parse_event("RESOLVED\na\nb\nc\n").unwrap();
        assert!(!e.triggered && e.errors.is_empty());
    }

    #[test]
    fn token_comparison() {
        assert!(token_ok("Bearer s3cret", "s3cret"));
        assert!(!token_ok("Bearer s3cre", "s3cret"));
        assert!(!token_ok("", "s3cret"));
    }

    #[test]
    fn telegram_replies() {
        match classify(200, "{\"ok\":true,\"result\":{\"message_id\":42,\"chat\":{}}}") {
            Outcome::Ok(42) => {}
            _ => panic!("ok"),
        }
        assert!(matches!(classify(200, "{\"ok\": true, \"result\": {\"message_id\": 43}}"), Outcome::Ok(43)));
        assert!(matches!(classify(429, "{\"ok\":false,\"parameters\":{\"retry_after\":7}}"), Outcome::Retry(7)));
        assert!(matches!(classify(0, ""), Outcome::Retry(0)));
        assert!(matches!(classify(502, ""), Outcome::Retry(0)));
        for code in [401, 403, 404] {
            assert!(matches!(classify(code, "{\"ok\":false}"), Outcome::Retry(_)));
        }
        assert!(matches!(classify(400, "{\"description\":\"Bad Request: message is not modified\"}"), Outcome::Ok(0)));
        assert!(matches!(classify(400, "{\"description\":\"chat not found\"}"), Outcome::Refused(_)));
    }

    #[test]
    fn json_escaping() {
        assert_eq!(json_str("a\"b\n\u{1}"), "\"a\\\"b\\n\\u0001\"");
        assert!(send_body("-100123", "x", 5).contains("\"chat_id\":-100123"));
        assert!(send_body("@chan", "x", 0).contains("\"chat_id\":\"@chan\""));
    }
}
