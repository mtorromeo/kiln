//! A small HTTP/1.1 server on 127.0.0.1 for the tests of the HTTP
//! transport and of the code built on it. It serves files from a map, with
//! `HEAD`, `Range`, `If-Range`, `If-None-Match`, `If-Modified-Since`,
//! ETags and Basic auth, one thread per connection, and closes every
//! connection after its answer.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

/// One file the server answers with.
#[derive(Debug, Clone, Default)]
pub struct Resource {
    pub body: Vec<u8>,
    pub content_type: Option<String>,
    /// Sent as `ETag`, and compared with `If-Range`.
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// Answer `Range` requests with 206 and say `Accept-Ranges: bytes`.
    pub ranges: bool,
    /// Ask for this `user:password` with Basic auth.
    pub auth: Option<String>,
    /// Send only this many bytes of the body, then close the connection.
    pub cut_after: Option<usize>,
}

impl Resource {
    pub fn file(body: impl Into<Vec<u8>>) -> Resource {
        Resource {
            body: body.into(),
            ranges: true,
            ..Resource::default()
        }
    }

    pub fn html(body: &str) -> Resource {
        Resource {
            body: body.as_bytes().to_vec(),
            content_type: Some("text/html".into()),
            ..Resource::default()
        }
    }
}

/// A request the server received.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct Request {
    pub method: String,
    /// The decoded path.
    pub path: String,
    pub headers: HashMap<String, String>,
}

/// A running server. It stops when the test process exits.
#[derive(Clone)]
pub struct Server {
    pub base: String,
    files: Arc<Mutex<HashMap<String, Resource>>>,
    log: Arc<Mutex<Vec<Request>>>,
}

impl Server {
    pub fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
        let base = format!("http://{}", listener.local_addr().expect("has an address"));
        let server = Server {
            base,
            files: Arc::default(),
            log: Arc::default(),
        };
        let s = server.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let s = s.clone();
                std::thread::spawn(move || {
                    let _ = s.answer(stream);
                });
            }
        });
        server
    }

    /// Serves `res` at the decoded `path`, which starts with `/`.
    pub fn put(&self, path: &str, res: Resource) {
        self.files.lock().unwrap().insert(path.to_owned(), res);
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    pub fn requests(&self) -> Vec<Request> {
        self.log.lock().unwrap().clone()
    }

    fn answer(&self, stream: TcpStream) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let mut parts = line.split_whitespace();
        let method = parts.next().unwrap_or("").to_owned();
        let raw = parts.next().unwrap_or("/");
        let raw = raw.split('?').next().unwrap_or(raw);
        let path = percent_decode(raw);
        let mut headers = HashMap::new();
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
            }
        }
        self.log.lock().unwrap().push(Request {
            method: method.clone(),
            path: path.clone(),
            headers: headers.clone(),
        });
        let res = self.files.lock().unwrap().get(&path).cloned();
        let mut out = stream;
        let Some(res) = res else {
            return write!(
                out,
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        };
        if let Some(auth) = &res.auth {
            let want = format!("Basic {}", base64(auth.as_bytes()));
            if headers.get("authorization") != Some(&want) {
                return write!(
                    out,
                    "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"t\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        }
        let len = res.body.len() as u64;
        let mut extra = String::new();
        if let Some(t) = &res.content_type {
            extra.push_str(&format!("Content-Type: {t}\r\n"));
        }
        if let Some(e) = &res.etag {
            extra.push_str(&format!("ETag: {e}\r\n"));
        }
        if let Some(lm) = &res.last_modified {
            extra.push_str(&format!("Last-Modified: {lm}\r\n"));
        }
        if res.ranges {
            extra.push_str("Accept-Ranges: bytes\r\n");
        }
        let not_modified = headers
            .get("if-none-match")
            .is_some_and(|v| res.etag.as_ref() == Some(v))
            || headers
                .get("if-modified-since")
                .is_some_and(|v| res.etag.is_none() && res.last_modified.as_ref() == Some(v));
        if not_modified {
            return write!(
                out,
                "HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\n{extra}Connection: close\r\n\r\n"
            );
        }
        let if_range_ok = match headers.get("if-range") {
            None => true,
            Some(v) => res.etag.as_ref() == Some(v) || res.last_modified.as_ref() == Some(v),
        };
        let range = headers
            .get("range")
            .filter(|_| res.ranges && if_range_ok)
            .and_then(|r| r.strip_prefix("bytes="))
            .and_then(|r| r.split_once('-'))
            .map(|(a, b)| {
                let start: u64 = a.parse().unwrap_or(0);
                let end: u64 = b.parse().unwrap_or(len.saturating_sub(1));
                (start, end.min(len.saturating_sub(1)))
            });
        let (status, body, range_header) = match range {
            Some((start, _)) if start >= len => {
                return write!(
                    out,
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\nContent-Length: 0\r\n{extra}Connection: close\r\n\r\n"
                );
            }
            Some((start, end)) => (
                "206 Partial Content",
                &res.body[start as usize..=end as usize],
                format!("Content-Range: bytes {start}-{end}/{len}\r\n"),
            ),
            None => ("200 OK", &res.body[..], String::new()),
        };
        write!(
            out,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{range_header}{extra}Connection: close\r\n\r\n",
            body.len()
        )?;
        if method != "HEAD" {
            let n = res.cut_after.unwrap_or(body.len()).min(body.len());
            out.write_all(&body[..n])?;
        }
        out.flush()
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(h) = s.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(h, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn base64(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}
