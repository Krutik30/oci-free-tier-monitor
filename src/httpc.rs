//! A deliberately tiny HTTP/1.0 GET client for local, plain-HTTP endpoints:
//! the OCI metadata service, the Ollama API and the Docker Unix socket.
//! Using HTTP/1.0 keeps responses unchunked in practice; chunked bodies are
//! still decoded defensively. No TLS, no redirects, bounded response size.

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_RESPONSE: u64 = 4 * 1024 * 1024;

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn json(&self) -> Result<serde_json::Value> {
        Ok(serde_json::from_slice(&self.body)?)
    }
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// GET `path` from a TCP `host:port`.
pub async fn get_tcp(addr: &str, path: &str, headers: &[(&str, &str)], timeout: Duration) -> Result<Response> {
    let request = build_request(addr, path, headers);
    tokio::time::timeout(timeout, tcp_exchange(addr, &request))
        .await
        .map_err(|_| anyhow!("timed out"))?
}

async fn tcp_exchange(addr: &str, request: &str) -> Result<Response> {
    let stream = tokio::net::TcpStream::connect(addr).await?;
    exchange(stream, request).await
}

/// GET `path` over a Unix domain socket (e.g. /var/run/docker.sock).
#[cfg(unix)]
pub async fn get_unix(socket: &std::path::Path, path: &str, timeout: Duration) -> Result<Response> {
    let request = build_request("localhost", path, &[]);
    tokio::time::timeout(timeout, unix_exchange(socket, &request))
        .await
        .map_err(|_| anyhow!("timed out"))?
}

#[cfg(unix)]
async fn unix_exchange(socket: &std::path::Path, request: &str) -> Result<Response> {
    let stream = tokio::net::UnixStream::connect(socket).await?;
    exchange(stream, request).await
}

fn build_request(host: &str, path: &str, headers: &[(&str, &str)]) -> String {
    let mut req = format!(
        "GET {path} HTTP/1.0\r\nHost: {host}\r\nUser-Agent: infrapulse/{}\r\nAccept: application/json\r\nConnection: close\r\n",
        env!("CARGO_PKG_VERSION")
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req
}

async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, request: &str) -> Result<Response> {
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;
    let mut buf = Vec::new();
    stream.take(MAX_RESPONSE).read_to_end(&mut buf).await?;
    parse_response(&buf)
}

pub fn parse_response(buf: &[u8]) -> Result<Response> {
    let split = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed HTTP response"))?;
    let head = String::from_utf8_lossy(&buf[..split]);
    let mut lines = head.lines();
    let status_line = lines.next().ok_or_else(|| anyhow!("empty response"))?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow!("bad status line"))?;
    let chunked = lines.any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let raw = &buf[split + 4..];
    let body = if chunked { dechunk(raw)? } else { raw.to_vec() };
    Ok(Response { status, body })
}

fn dechunk(mut raw: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = raw
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| anyhow!("bad chunk header"))?;
        let size_str = String::from_utf8_lossy(&raw[..eol]);
        let size = usize::from_str_radix(size_str.split(';').next().unwrap_or("").trim(), 16)?;
        raw = &raw[eol + 2..];
        if size == 0 {
            return Ok(out);
        }
        if raw.len() < size {
            bail!("truncated chunk");
        }
        out.extend_from_slice(&raw[..size]);
        raw = raw.get(size + 2..).unwrap_or(&[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_response() {
        let r = parse_response(b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{\"a\":1}").unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.json().unwrap()["a"], 1);
    }

    #[test]
    fn parses_chunked_response() {
        let r = parse_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n").unwrap();
        assert_eq!(r.body, b"Wikipedia");
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_response(b"nope").is_err());
    }
}
