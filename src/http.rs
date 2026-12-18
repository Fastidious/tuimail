//! Just enough HTTP/1.1 for tuimail's few web requests: Microsoft's sign-in
//! tokens, pictures you asked to load, and PGP key lookups. HTTPS only,
//! except to this machine; no cookies, no referrer, nothing kept.

use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::net;

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

struct Url {
    tls: bool,
    host: String,
    port: u16,
    /// Path and query.
    target: String,
}

fn loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

fn parse(url: &str) -> Result<Url, String> {
    let (scheme, rest) = url.split_once("://").ok_or("not a web address")?;
    let tls = match scheme.to_ascii_lowercase().as_str() {
        "https" => true,
        "http" => false,
        _ => return Err("not a web address".into()),
    };
    if url.chars().any(|c| c.is_control() || c == ' ') {
        return Err("a web address with spaces in it".into());
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (auth, tail) = rest.split_at(end);
    if auth.contains('@') {
        return Err("a web address with a password in it".into());
    }
    let (host, port) = if let Some(h) = auth.strip_prefix('[') {
        let (h, p) = h.split_once(']').ok_or("bad address")?;
        (h.to_string(), p.strip_prefix(':').map(str::to_string))
    } else {
        match auth.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p.to_string())),
            None => (auth.to_string(), None),
        }
    };
    let port = match port {
        Some(p) => p.parse().map_err(|_| "bad port")?,
        None if tls => 443,
        None => 80,
    };
    let host = host.to_ascii_lowercase();
    if host.is_empty() {
        return Err("no server in the address".into());
    }
    if !tls && !loopback(&host) {
        return Err("only secure (https) addresses are used".into());
    }
    let tail = tail.split('#').next().unwrap_or("");
    let target = if tail.is_empty() {
        "/".to_string()
    } else if tail.starts_with('?') {
        format!("/{tail}")
    } else {
        tail.to_string()
    };
    Ok(Url { tls, host, port, target })
}

pub struct Request<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub body: &'a [u8],
    /// The most to read back.
    pub limit: usize,
    /// For tests: trust this CA instead of the system's.
    pub ca_file: Option<&'a Path>,
}

impl Request<'_> {
    pub fn get(url: &str, limit: usize) -> Request<'_> {
        Request { method: "GET", url, headers: &[], body: &[], limit, ca_file: None }
    }
}

/// Send a request; GETs follow up to five redirects (never to plain http).
pub async fn send(req: &Request<'_>) -> Result<Response, String> {
    let mut url = req.url.to_string();
    for _ in 0..6 {
        let resp = tokio::time::timeout(Duration::from_secs(30), once(req, &url))
            .await
            .map_err(|_| "the server took too long".to_string())??;
        let redirect = matches!(resp.status, 301 | 302 | 303 | 307 | 308) && req.method == "GET";
        match (redirect, resp.header("location")) {
            (true, Some(loc)) => url = join(&url, loc)?,
            _ => return Ok(resp),
        }
    }
    Err("too many redirects".into())
}

fn join(base: &str, loc: &str) -> Result<String, String> {
    if loc.contains("://") {
        return Ok(loc.to_string());
    }
    let b = parse(base)?;
    let origin = format!("{}://{}:{}", if b.tls { "https" } else { "http" }, b.host, b.port);
    if let Some(rest) = loc.strip_prefix("//") {
        return Ok(format!("{}://{rest}", if b.tls { "https" } else { "http" }));
    }
    if loc.starts_with('/') {
        return Ok(format!("{origin}{loc}"));
    }
    let dir = b.target.split('?').next().unwrap_or("/");
    let dir = &dir[..dir.rfind('/').map(|i| i + 1).unwrap_or(0)];
    Ok(format!("{origin}{dir}{loc}"))
}

async fn once(req: &Request<'_>, url: &str) -> Result<Response, String> {
    let u = parse(url)?;
    let tcp = net::tcp(&u.host, u.port).await?;
    if u.tls {
        let stream = net::tls(tcp, &u.host, req.ca_file).await?;
        exchange(stream, &u, req).await
    } else {
        exchange(tcp, &u, req).await
    }
}

async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(mut s: S, u: &Url, req: &Request<'_>) -> Result<Response, String> {
    let default_port = if u.tls { 443 } else { 80 };
    let host = if u.host.contains(':') { format!("[{}]", u.host) } else { u.host.clone() };
    let host = if u.port == default_port { host } else { format!("{host}:{}", u.port) };
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: tuimail\r\nAccept-Encoding: identity\r\nConnection: close\r\n",
        req.method, u.target
    );
    for (k, v) in req.headers {
        if k.contains(['\r', '\n', ':']) || v.contains(['\r', '\n']) {
            return Err("a bad header".into());
        }
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if !req.body.is_empty() || req.method == "POST" {
        head.push_str(&format!("Content-Length: {}\r\n", req.body.len()));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).await.map_err(|e| e.to_string())?;
    s.write_all(req.body).await.map_err(|e| e.to_string())?;
    s.flush().await.map_err(|e| e.to_string())?;

    let mut raw = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    let cap = req.limit + 64 * 1024;
    loop {
        let n = match s.read(&mut buf).await {
            Ok(n) => n,
            // A server that closes without TLS close_notify still sent it all.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => 0,
            Err(e) => return Err(e.to_string()),
        };
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if raw.len() > cap {
            return Err("more than expected came back".into());
        }
        if let Some(done) = complete(&raw) {
            raw.truncate(done);
            break;
        }
    }
    parse_response(&raw, req.limit)
}

/// The length of a whole response, once it has all arrived (so a server
/// that keeps the connection open anyway doesn't keep us waiting).
fn complete(raw: &[u8]) -> Option<usize> {
    let end = find(raw, b"\r\n\r\n")? + 4;
    let head = String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase();
    if let Some(len) =
        head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok())
    {
        return (raw.len() >= end + len).then_some(end + len);
    }
    if head.lines().any(|l| l.starts_with("transfer-encoding:") && l.contains("chunked")) {
        return find(&raw[end..], b"\r\n0\r\n\r\n")
            .map(|i| end + i + 7)
            .or_else(|| raw[end..].starts_with(b"0\r\n\r\n").then_some(end + 5));
    }
    None
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn parse_response(raw: &[u8], limit: usize) -> Result<Response, String> {
    let end = find(raw, b"\r\n\r\n").ok_or("the server's answer was cut off")?;
    let head = std::str::from_utf8(&raw[..end]).map_err(|_| "a garbled answer")?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status = status_line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or("not an HTTP answer")?;
    let headers: Vec<(String, String)> =
        lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect();
    let rest = &raw[end + 4..];
    let chunked = headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked"));
    let mut body = if chunked { dechunk(rest)? } else { rest.to_vec() };
    if let Some(len) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
    {
        if body.len() < len {
            return Err("the answer was cut off".into());
        }
        body.truncate(len);
    }
    if body.len() > limit {
        return Err("more than expected came back".into());
    }
    Ok(Response { status, headers, body })
}

fn dechunk(mut b: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = find(b, b"\r\n").ok_or("the answer was cut off")?;
        let size_text = std::str::from_utf8(&b[..line_end]).map_err(|_| "bad chunk")?;
        let size =
            usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16).map_err(|_| "bad chunk")?;
        b = &b[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if b.len() < size + 2 {
            return Err("the answer was cut off".into());
        }
        out.extend_from_slice(&b[..size]);
        b = &b[size + 2..];
    }
}

/// application/x-www-form-urlencoded
pub fn form(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{}={}", encode(k), encode(v))).collect::<Vec<_>>().join("&")
}

pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// A one-shot web server on this machine: answers each connection with
    /// the next canned response, and hands back what it was sent.
    pub async fn serve(answers: Vec<Vec<u8>>) -> (u16, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            for a in answers {
                let (mut s, _) = l.accept().await.unwrap();
                let mut got = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = s.read(&mut buf).await.unwrap();
                    got.extend_from_slice(&buf[..n]);
                    if let Some(e) = find(&got, b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&got[..e]).to_ascii_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if got.len() >= e + 4 + len {
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                let _ = tx.send(String::from_utf8_lossy(&got).into_owned());
                s.write_all(&a).await.unwrap();
                s.shutdown().await.ok();
            }
        });
        (port, rx)
    }

    #[test]
    fn addresses() {
        let u = parse("https://Login.Example.com/common/oauth2?x=1#frag").unwrap();
        assert_eq!(
            (u.tls, u.host.as_str(), u.port, u.target.as_str()),
            (true, "login.example.com", 443, "/common/oauth2?x=1")
        );
        assert!(parse("http://tracker.example/p.gif").is_err());
        assert!(parse("http://127.0.0.1:8080/token").is_ok());
        assert!(parse("https://user:pw@host.example/").is_err());
        assert!(parse("ftp://host.example/").is_err());
        assert_eq!(join("https://a.example/x/y.png?q", "z.png").unwrap(), "https://a.example:443/x/z.png");
        assert_eq!(join("https://a.example/x/y", "/r").unwrap(), "https://a.example:443/r");
        assert_eq!(form(&[("code", "a b&c"), ("x", "é")]), "code=a%20b%26c&x=%C3%A9");
    }

    #[test]
    fn requests_redirects_and_chunks() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: image/png\r\n\r\n4\r\nabcd\r\n3;x=y\r\nefg\r\n0\r\n\r\n".to_vec();
            let (port, mut seen2) = serve(vec![
                b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\n\r\n".to_vec(),
                chunked,
            ])
            .await;
            let url = format!("http://127.0.0.1:{port}/start");
            let r = send(&Request::get(&url, 1000)).await.unwrap();
            assert_eq!((r.status, r.body.as_slice(), r.header("content-type")), (200, &b"abcdefg"[..], Some("image/png")));
            let first = seen2.recv().await.unwrap();
            assert!(first.starts_with("GET /start HTTP/1.1\r\nHost: 127.0.0.1:"), "{first}");
            assert!(seen2.recv().await.unwrap().starts_with("GET /final "));

            let (port, mut seen) = serve(vec![b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".to_vec()]).await;
            let url = format!("http://127.0.0.1:{port}/token");
            let body = form(&[("grant_type", "refresh_token")]);
            let r = send(&Request {
                method: "POST",
                url: &url,
                headers: &[("Content-Type", "application/x-www-form-urlencoded")],
                body: body.as_bytes(),
                limit: 100,
                ca_file: None,
            })
            .await
            .unwrap();
            assert_eq!(r.body, b"{}");
            let sent = seen.recv().await.unwrap();
            assert!(sent.contains("Content-Length: 24\r\n") && sent.ends_with("grant_type=refresh_token"), "{sent}");

            let (port, _) = serve(vec![b"HTTP/1.1 200 OK\r\nContent-Length: 5000\r\n\r\nshort".to_vec()]).await;
            let url = format!("http://127.0.0.1:{port}/big");
            assert!(send(&Request::get(&url, 100)).await.is_err());
        });
    }
}
