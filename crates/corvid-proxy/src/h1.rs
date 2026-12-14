//! Byte-exact HTTP/1.x message reader.
//!
//! Messages are returned as the exact bytes seen on the wire (head + body, including any
//! chunked framing), together with the parsed fields needed for routing and storage.

use bytes::{Buf, Bytes, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{Error, Result};

pub const MAX_HEAD: usize = 64 * 1024;
pub const MAX_BODY: usize = 512 * 1024 * 1024;
const MAX_HEADERS: usize = 256;
/// Longest single trailer line after the last chunk.
const MAX_TRAILER_LINE: usize = 8 * 1024;
/// Total bytes of all trailers after the last chunk.
const MAX_TRAILERS: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct Header {
    pub name: String,
    pub value: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub target: String,
    /// Minor version: 0 for HTTP/1.0, 1 for HTTP/1.1.
    pub version: u8,
    pub headers: Vec<Header>,
    pub head_len: usize,
    pub raw: Bytes,
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub version: u8,
    pub headers: Vec<Header>,
    pub head_len: usize,
    pub raw: Bytes,
    /// Body was delimited by connection close.
    pub close_delimited: bool,
}

pub fn header<'a>(headers: &'a [Header], name: &str) -> Option<&'a [u8]> {
    headers
        .iter()
        .rev()
        .find(|h| h.name.eq_ignore_ascii_case(name))
        .map(|h| h.value.as_slice())
}

fn header_has_token(headers: &[Header], name: &str, token: &str) -> bool {
    headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case(name))
        .any(|h| {
            String::from_utf8_lossy(&h.value)
                .split(',')
                .any(|t| t.trim().eq_ignore_ascii_case(token))
        })
}

fn is_chunked(headers: &[Header]) -> bool {
    headers
        .iter()
        .rfind(|h| h.name.eq_ignore_ascii_case("transfer-encoding"))
        .is_some_and(|h| {
            String::from_utf8_lossy(&h.value)
                .rsplit(',')
                .next()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("chunked"))
        })
}

fn has_transfer_encoding(headers: &[Header]) -> bool {
    headers
        .iter()
        .any(|h| h.name.eq_ignore_ascii_case("transfer-encoding"))
}

/// The message's Content-Length. Multiple headers (or comma-separated lists) are only
/// accepted when every value is identical; anything else is a framing error.
fn content_length(headers: &[Header]) -> Result<Option<usize>> {
    let mut found: Option<usize> = None;
    for h in headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("content-length"))
    {
        let s = std::str::from_utf8(&h.value)
            .map_err(|_| Error::Http("invalid Content-Length".into()))?;
        for part in s.split(',') {
            let part = part.trim();
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Error::Http("invalid Content-Length".into()));
            }
            let n: usize = part
                .parse()
                .map_err(|_| Error::Http("invalid Content-Length".into()))?;
            match found {
                Some(prev) if prev != n => {
                    return Err(Error::Http("conflicting Content-Length headers".into()))
                }
                _ => found = Some(n),
            }
        }
    }
    Ok(found)
}

/// How a request body is delimited (RFC 9112 6.3). Ambiguous framing is rejected,
/// because a proxy that disagrees with the origin about it enables request smuggling.
fn request_framing(headers: &[Header]) -> Result<Option<Framing>> {
    let cl = content_length(headers)?;
    if has_transfer_encoding(headers) {
        if cl.is_some() {
            return Err(Error::Http(
                "both Transfer-Encoding and Content-Length present".into(),
            ));
        }
        if !is_chunked(headers) {
            return Err(Error::Http(
                "Transfer-Encoding does not end in chunked".into(),
            ));
        }
        return Ok(Some(Framing::Chunked));
    }
    Ok(cl.map(Framing::Length))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    Chunked,
    Length(usize),
}

impl Request {
    pub fn keep_alive(&self) -> bool {
        if header_has_token(&self.headers, "connection", "close") {
            return false;
        }
        self.version == 1 || header_has_token(&self.headers, "connection", "keep-alive")
    }
    pub fn header(&self, name: &str) -> Option<&[u8]> {
        header(&self.headers, name)
    }
    pub fn body(&self) -> &[u8] {
        &self.raw[self.head_len..]
    }
    pub fn is_upgrade(&self) -> bool {
        header_has_token(&self.headers, "connection", "upgrade")
    }
}

impl Response {
    pub fn keep_alive(&self) -> bool {
        if self.close_delimited || header_has_token(&self.headers, "connection", "close") {
            return false;
        }
        self.version == 1 || header_has_token(&self.headers, "connection", "keep-alive")
    }
    pub fn header(&self, name: &str) -> Option<&[u8]> {
        header(&self.headers, name)
    }
}

/// A buffered connection that yields whole HTTP messages.
pub struct Conn<S> {
    pub io: S,
    pub buf: BytesMut,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Conn<S> {
    pub fn new(io: S) -> Self {
        Conn {
            io,
            buf: BytesMut::with_capacity(16 * 1024),
        }
    }

    pub fn with_buffer(io: S, buf: BytesMut) -> Self {
        Conn { io, buf }
    }

    /// Read more bytes; returns false on EOF.
    async fn fill(&mut self) -> Result<bool> {
        self.buf.reserve(16 * 1024);
        Ok(self.io.read_buf(&mut self.buf).await? > 0)
    }

    /// Wait until at least one byte is buffered. Returns false on clean EOF.
    pub async fn ready(&mut self) -> Result<bool> {
        while self.buf.is_empty() {
            if !self.fill().await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Request line `(method, target)` of the next buffered message, reading until the
    /// head is complete. Nothing is consumed. `Ok(None)` on clean EOF.
    pub async fn peek_request_line(&mut self) -> Result<Option<(String, String)>> {
        let Some(len) = self.head().await? else {
            return Ok(None);
        };
        let line_end = find(&self.buf[..len], b"\r\n").unwrap_or(len);
        let line = String::from_utf8_lossy(&self.buf[..line_end]);
        let mut parts = line.split(' ');
        Ok(Some((
            parts.next().unwrap_or("").to_string(),
            parts.next().unwrap_or("").to_string(),
        )))
    }

    /// Value of a header in the next buffered request head, without consuming it.
    /// Reads until the head is complete. `Ok(None)` on clean EOF.
    pub async fn peek_header(&mut self, name: &str) -> Result<Option<Vec<u8>>> {
        let Some(head_len) = self.head().await? else {
            return Ok(None);
        };
        let mut hdrs = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut req = httparse::Request::new(&mut hdrs);
        req.parse(&self.buf[..head_len])
            .map_err(|e| Error::Http(e.to_string()))?;
        Ok(header(&to_headers(req.headers), name).map(|v| v.to_vec()))
    }

    /// Read until the head is complete; returns its length.
    async fn head(&mut self) -> Result<Option<usize>> {
        loop {
            if let Some(i) = find(&self.buf, b"\r\n\r\n") {
                return Ok(Some(i + 4));
            }
            if self.buf.len() > MAX_HEAD {
                return Err(Error::TooLarge);
            }
            if !self.fill().await? {
                return if self.buf.is_empty() {
                    Ok(None)
                } else {
                    Err(Error::Http("connection closed mid-head".into()))
                };
            }
        }
    }

    /// Buffer `head_len + n` bytes; rejects lengths that overflow or exceed the limits.
    async fn need_body(&mut self, head_len: usize, n: usize) -> Result<usize> {
        if n > MAX_BODY {
            return Err(Error::TooLarge);
        }
        let end = head_len.checked_add(n).ok_or(Error::TooLarge)?;
        self.need(end).await?;
        Ok(end)
    }

    async fn need(&mut self, n: usize) -> Result<()> {
        if n > MAX_HEAD + MAX_BODY {
            return Err(Error::TooLarge);
        }
        while self.buf.len() < n {
            if !self.fill().await? {
                return Err(Error::Http("connection closed mid-body".into()));
            }
        }
        Ok(())
    }

    /// Returns the end offset (from buffer start) of a chunked body starting at `start`.
    async fn chunked_end(&mut self, start: usize) -> Result<usize> {
        let mut pos = start;
        loop {
            let line_end = loop {
                if let Some(i) = find(&self.buf[pos..], b"\r\n") {
                    break pos + i;
                }
                if self.buf.len() - pos > 4096 {
                    return Err(Error::Http("chunk size line too long".into()));
                }
                if !self.fill().await? {
                    return Err(Error::Http("connection closed in chunk header".into()));
                }
            };
            let line = std::str::from_utf8(&self.buf[pos..line_end])
                .map_err(|_| Error::Http("bad chunk size".into()))?;
            let size_s = line.split(';').next().unwrap_or("").trim();
            let size = usize::from_str_radix(size_s, 16)
                .map_err(|_| Error::Http(format!("bad chunk size {size_s:?}")))?;
            if size > MAX_BODY {
                return Err(Error::TooLarge);
            }
            pos = line_end + 2;
            if size == 0 {
                // Trailers until an empty line. Each line and their total are capped, and
                // the search resumes where the previous read stopped (no quadratic rescan).
                let trailers_start = pos;
                loop {
                    let mut scanned = pos;
                    let end = loop {
                        if let Some(i) = find(&self.buf[scanned..], b"\r\n") {
                            break scanned + i;
                        }
                        if self.buf.len() - pos > MAX_TRAILER_LINE {
                            return Err(Error::Http("trailer line too long".into()));
                        }
                        // Keep one byte back: a CR may be the last byte read so far.
                        scanned = self.buf.len().saturating_sub(1).max(pos);
                        if !self.fill().await? {
                            return Err(Error::Http("connection closed in trailers".into()));
                        }
                    };
                    let empty = end == pos;
                    pos = end + 2;
                    if empty {
                        return Ok(pos);
                    }
                    if pos - trailers_start > MAX_TRAILERS {
                        return Err(Error::Http("trailers too large".into()));
                    }
                }
            }
            if pos - start > MAX_BODY {
                return Err(Error::TooLarge);
            }
            let data_end = pos.checked_add(size).ok_or(Error::TooLarge)?;
            let next = data_end.checked_add(2).ok_or(Error::TooLarge)?;
            self.need(next).await?;
            if &self.buf[data_end..next] != b"\r\n" {
                return Err(Error::Http("missing CRLF after chunk data".into()));
            }
            pos = next;
        }
    }

    /// Read one request. `Ok(None)` on clean EOF before any byte.
    pub async fn read_request(&mut self) -> Result<Option<Request>> {
        let Some(head_len) = self.head().await? else {
            return Ok(None);
        };
        let mut hdrs = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut req = httparse::Request::new(&mut hdrs);
        let status = req
            .parse(&self.buf[..head_len])
            .map_err(|e| Error::Http(e.to_string()))?;
        if !status.is_complete() {
            return Err(Error::Http("incomplete request head".into()));
        }
        let method = req.method.unwrap_or_default().to_string();
        let target = req.path.unwrap_or_default().to_string();
        let version = req.version.unwrap_or(1);
        let headers = to_headers(req.headers);

        // The client waits for an interim response before sending the body.
        let expects_continue =
            header(&headers, "expect").is_some_and(|v| v.eq_ignore_ascii_case(b"100-continue"));
        if expects_continue && self.buf.len() == head_len && version == 1 {
            self.io.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
            self.io.flush().await?;
        }

        let end = match request_framing(&headers)? {
            Some(Framing::Chunked) => self.chunked_end(head_len).await?,
            Some(Framing::Length(n)) => self.need_body(head_len, n).await?,
            None => head_len,
        };
        let raw = self.buf.split_to(end).freeze();
        Ok(Some(Request {
            method,
            target,
            version,
            headers,
            head_len,
            raw,
        }))
    }

    /// Read one response to a request with the given method.
    pub async fn read_response(&mut self, req_method: &str) -> Result<Response> {
        loop {
            let head_len = self
                .head()
                .await?
                .ok_or_else(|| Error::Http(crate::upstream::UPSTREAM_CLOSED.into()))?;
            let mut hdrs = [httparse::EMPTY_HEADER; MAX_HEADERS];
            let mut resp = httparse::Response::new(&mut hdrs);
            resp.parse(&self.buf[..head_len])
                .map_err(|e| Error::Http(e.to_string()))?;
            let status = resp.code.unwrap_or(0);
            let version = resp.version.unwrap_or(1);
            let headers = to_headers(resp.headers);

            // Interim 1xx (except 101) responses are passed through as part of the raw.
            let no_body = req_method.eq_ignore_ascii_case("HEAD")
                || (100..200).contains(&status)
                || status == 204
                || status == 304;
            let mut close_delimited = false;
            let end = if no_body {
                head_len
            } else if is_chunked(&headers) {
                // Chunked wins over any Content-Length (RFC 9112 6.3).
                self.chunked_end(head_len).await?
            } else if let (false, Some(n)) =
                (has_transfer_encoding(&headers), content_length(&headers)?)
            {
                self.need_body(head_len, n).await?
            } else {
                close_delimited = true;
                while self.fill().await? {
                    if self.buf.len() > MAX_HEAD + MAX_BODY {
                        return Err(Error::TooLarge);
                    }
                }
                self.buf.len()
            };
            if (100..200).contains(&status) && status != 101 {
                // Skip interim responses: drop them and read the final one.
                self.buf.advance(end);
                continue;
            }
            let raw = self.buf.split_to(end).freeze();
            return Ok(Response {
                status,
                version,
                headers,
                head_len,
                raw,
                close_delimited,
            });
        }
    }

    pub async fn write_all(&mut self, data: &[u8]) -> Result<()> {
        self.io.write_all(data).await?;
        self.io.flush().await?;
        Ok(())
    }

    pub fn into_parts(self) -> (S, BytesMut) {
        (self.io, self.buf)
    }
}

fn to_headers(h: &[httparse::Header<'_>]) -> Vec<Header> {
    h.iter()
        .map(|h| Header {
            name: h.name.to_string(),
            value: h.value.to_vec(),
        })
        .collect()
}

pub fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Replace the request-target in the request line of `raw`.
pub fn with_target(raw: &[u8], target: &str) -> Vec<u8> {
    let line_end = find(raw, b"\r\n").unwrap_or(raw.len());
    let line = &raw[..line_end];
    let (Some(a), Some(b)) = (
        line.iter().position(|&c| c == b' '),
        line.iter().rposition(|&c| c == b' '),
    ) else {
        return raw.to_vec();
    };
    if a >= b {
        return raw.to_vec();
    }
    let mut out = Vec::with_capacity(raw.len());
    out.extend_from_slice(&raw[..=a]);
    out.extend_from_slice(target.as_bytes());
    out.extend_from_slice(&raw[b..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn parse_req(bytes: &[u8]) -> Result<Option<Request>> {
        let (mut a, b) = tokio::io::duplex(1 << 20);
        a.write_all(bytes).await.unwrap();
        drop(a);
        Conn::new(b).read_request().await
    }

    #[tokio::test]
    async fn preserves_raw_bytes_and_case() {
        let raw =
            b"POST /x?y=1 HTTP/1.1\r\nhOsT: a\r\nX-Weird:  v \r\nContent-Length: 3\r\n\r\nabcEXTRA";
        let r = parse_req(raw).await.unwrap().unwrap();
        assert_eq!(r.method, "POST");
        assert_eq!(&r.raw[..], &raw[..raw.len() - 5]);
        assert_eq!(r.headers[0].name, "hOsT");
        assert_eq!(r.body(), b"abc");
    }

    #[tokio::test]
    async fn chunked_kept_verbatim() {
        let raw = b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3;ext=1\r\nabc\r\n0\r\nX-T: 1\r\n\r\n";
        let r = parse_req(raw).await.unwrap().unwrap();
        assert_eq!(&r.raw[..], &raw[..]);
    }

    #[tokio::test]
    async fn response_close_delimited_and_head() {
        let (mut a, b) = tokio::io::duplex(1 << 16);
        a.write_all(b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.0 200 OK\r\nServer: x\r\n\r\nbody...")
            .await
            .unwrap();
        drop(a);
        let r = Conn::new(b).read_response("GET").await.unwrap();
        assert_eq!(r.status, 200);
        assert!(r.close_delimited && !r.keep_alive());
        assert!(r.raw.ends_with(b"body..."));

        let (mut a, b) = tokio::io::duplex(1 << 16);
        a.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n")
            .await
            .unwrap();
        let r = Conn::new(b).read_response("HEAD").await.unwrap();
        assert!(r.keep_alive());
        assert_eq!(r.raw.len(), r.head_len);
    }

    #[tokio::test]
    async fn peek_header_does_not_consume() {
        let (mut a, b) = tokio::io::duplex(1 << 16);
        a.write_all(b"GET /p HTTP/1.1\r\nHost: ex.com:8443\r\nX-A: 1\r\n\r\n")
            .await
            .unwrap();
        let mut conn = Conn::new(b);
        assert_eq!(
            conn.peek_header("host").await.unwrap().as_deref(),
            Some(&b"ex.com:8443"[..])
        );
        assert!(conn.peek_header("missing").await.unwrap().is_none());
        // The request is still fully readable afterwards.
        let req = conn.read_request().await.unwrap().unwrap();
        assert_eq!(req.target, "/p");
        assert_eq!(req.header("x-a"), Some(&b"1"[..]));
    }

    #[tokio::test]
    async fn rejects_ambiguous_framing() {
        for raw in [
            &b"POST / HTTP/1.1\r\nContent-Length: 3\r\nContent-Length: 4\r\n\r\nabcd"[..],
            b"POST / HTTP/1.1\r\nContent-Length: 3, 4\r\n\r\nabcd",
            b"POST / HTTP/1.1\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            b"POST / HTTP/1.1\r\nTransfer-Encoding: gzip\r\n\r\n",
            b"POST / HTTP/1.1\r\nContent-Length: +3\r\n\r\nabc",
            b"POST / HTTP/1.1\r\nContent-Length: 18446744073709551615\r\n\r\n",
            b"POST / HTTP/1.1\r\nContent-Length: 99999999999999999999999\r\n\r\n",
        ] {
            assert!(
                parse_req(raw).await.is_err(),
                "{:?}",
                String::from_utf8_lossy(raw)
            );
        }
        // Identical duplicates are fine.
        let r = parse_req(b"POST / HTTP/1.1\r\nContent-Length: 3\r\nContent-Length: 3\r\n\r\nabc")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r.body(), b"abc");
    }

    #[tokio::test]
    async fn hostile_chunk_sizes() {
        for raw in [
            &b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\nabc\r\n0\r\n\r\n"[..],
            b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\nfffffffffffffffe\r\n",
            b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabcXY0\r\n\r\n",
        ] {
            assert!(parse_req(raw).await.is_err());
        }
    }

    #[tokio::test]
    async fn trailers_are_capped() {
        let mut raw = b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n".to_vec();
        raw.extend(std::iter::repeat_n(b'a', MAX_TRAILER_LINE + 10));
        assert!(parse_req(&raw).await.is_err());
        let mut raw = b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n".to_vec();
        for _ in 0..(MAX_TRAILERS / 10 + 10) {
            raw.extend_from_slice(b"X-T: 1234\r\n");
        }
        raw.extend_from_slice(b"\r\n");
        assert!(parse_req(&raw).await.is_err());
    }

    #[tokio::test]
    async fn response_chunked_wins_over_length() {
        let (mut a, b) = tokio::io::duplex(1 << 16);
        a.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n").await.unwrap();
        let r = Conn::new(b).read_response("GET").await.unwrap();
        assert!(r.raw.ends_with(b"0\r\n\r\n"));
    }

    #[test]
    fn rewrite_target() {
        assert_eq!(
            with_target(b"GET http://a/b?c HTTP/1.1\r\nHost: a\r\n\r\n", "/b?c"),
            b"GET /b?c HTTP/1.1\r\nHost: a\r\n\r\n"
        );
    }
}
