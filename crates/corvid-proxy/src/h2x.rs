//! HTTP/2 MITM. Activated only when a client negotiates ALPN `h2` on a MITM'd
//! TLS connection; the HTTP/1 path is untouched. Each h2 request stream is
//! translated to our byte-exact HTTP/1 request model, run through the same hooks
//! and storage, sent upstream (HTTP/1, or HTTP/2 when the server negotiates it),
//! and the response is translated back to HTTP/2.

use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use chrono::Utc;
use corvid_core::{split_target, Alteration, NewRequest, NewResponse, Source};

use crate::h1::Conn;
use crate::io::BoxIo;
use crate::server::Verdict;
use crate::upstream::{connect_h2aware, Target, RESPONSE_TIMEOUT};
use crate::{Error, Proxy, Result};

/// Headers that must not be forwarded between HTTP versions (hop-by-hop or
/// framing headers that each version manages itself).
fn is_hop_by_hop(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "proxy-connection"
            | "transfer-encoding"
            | "upgrade"
            | "te"
            | "trailer"
            | "host"
    )
}

/// Build byte-exact HTTP/1 request bytes from an HTTP/2 request's parts + body.
fn h2_request_to_h1(parts: &http::request::Parts, body: &[u8], target: &Target) -> Vec<u8> {
    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/");
    let authority = parts
        .uri
        .authority()
        .map(|a| a.as_str().to_string())
        .unwrap_or_else(|| target.authority());
    let mut out = Vec::with_capacity(256 + body.len());
    out.extend_from_slice(format!("{} {} HTTP/1.1\r\n", parts.method.as_str(), path).as_bytes());
    out.extend_from_slice(format!("Host: {authority}\r\n").as_bytes());
    for (name, value) in parts.headers.iter() {
        let n = name.as_str();
        if is_hop_by_hop(n) || n.eq_ignore_ascii_case("content-length") {
            continue;
        }
        out.extend_from_slice(n.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
    out.extend_from_slice(body);
    out
}

/// Translate stored HTTP/1 response bytes into an HTTP/2 response + body (the body
/// is de-chunked; content-encoding is preserved).
fn h1_response_to_h2(resp_raw: &[u8], status: u16) -> Result<(http::Response<()>, Vec<u8>)> {
    let head = corvid_core::http::parse_head(resp_raw);
    let mut builder = http::Response::builder().status(status.clamp(100, 599));
    let mut chunked = false;
    if let Some(h) = &head {
        for header in &h.headers {
            let n = header.name.as_str();
            if n.eq_ignore_ascii_case("transfer-encoding") {
                chunked = header.value.to_ascii_lowercase().contains("chunked");
            }
            if is_hop_by_hop(n) || n.eq_ignore_ascii_case("content-length") {
                continue; // h2 forbids these; length is implicit in DATA framing
            }
            if let (Ok(name), Ok(value)) = (
                http::header::HeaderName::from_bytes(n.as_bytes()),
                http::header::HeaderValue::from_bytes(header.value.as_bytes()),
            ) {
                builder = builder.header(name, value);
            }
        }
    }
    let raw_body = corvid_core::http::body(resp_raw);
    let body = if chunked {
        corvid_core::http::dechunk(raw_body)
    } else {
        raw_body.to_vec()
    };
    let resp = builder
        .body(())
        .map_err(|e| Error::Http(format!("h2 response build: {e}")))?;
    Ok((resp, body))
}

/// Build an HTTP/2 request (headers only) and body from byte-exact HTTP/1 request
/// bytes — the reverse of [`h2_request_to_h1`], for sending to an h2 upstream.
fn h1_request_to_h2(raw: &[u8], target: &Target) -> Result<(http::Request<()>, Vec<u8>)> {
    let head = corvid_core::http::parse_head(raw)
        .ok_or_else(|| Error::Http("h2 upstream: bad request head".into()))?;
    let method = head.method();
    let path = head.target();
    let authority = head
        .header("host")
        .map(|h| h.to_string())
        .unwrap_or_else(|| target.authority());
    let scheme = if target.tls { "https" } else { "http" };
    let uri = format!("{scheme}://{authority}{path}");
    let mut builder = http::Request::builder()
        .method(
            http::Method::from_bytes(method.as_bytes())
                .map_err(|e| Error::Http(format!("h2 method: {e}")))?,
        )
        .uri(uri);
    for header in &head.headers {
        let n = header.name.as_str();
        if is_hop_by_hop(n) || n.eq_ignore_ascii_case("content-length") {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            http::header::HeaderName::from_bytes(n.as_bytes()),
            http::header::HeaderValue::from_bytes(header.value.as_bytes()),
        ) {
            builder = builder.header(name, value);
        }
    }
    let raw_body = corvid_core::http::body(raw);
    let chunked = head
        .headers_named("transfer-encoding")
        .any(|v| v.to_ascii_lowercase().contains("chunked"));
    let body = if chunked {
        corvid_core::http::dechunk(raw_body)
    } else {
        raw_body.to_vec()
    };
    let req = builder
        .body(())
        .map_err(|e| Error::Http(format!("h2 upstream request build: {e}")))?;
    Ok((req, body))
}

/// Build byte-exact HTTP/1 response bytes from an HTTP/2 response's parts + body.
fn h2_response_to_h1(parts: &http::response::Parts, body: &[u8]) -> Vec<u8> {
    let status = parts.status.as_u16();
    let reason = parts.status.canonical_reason().unwrap_or("");
    let mut out = format!("HTTP/1.1 {status} {reason}\r\n").into_bytes();
    for (name, value) in parts.headers.iter() {
        let n = name.as_str();
        if is_hop_by_hop(n) || n.eq_ignore_ascii_case("content-length") {
            continue;
        }
        out.extend_from_slice(n.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
    out.extend_from_slice(body);
    out
}

/// Send a whole body over an HTTP/2 send stream, respecting flow-control capacity.
async fn send_full_body(stream: &mut h2::SendStream<Bytes>, mut data: Bytes) -> Result<()> {
    if data.is_empty() {
        return stream
            .send_data(data, true)
            .map_err(|e| Error::Http(format!("h2 send_data: {e}")));
    }
    while !data.is_empty() {
        stream.reserve_capacity(data.len());
        let n = std::future::poll_fn(|cx| stream.poll_capacity(cx))
            .await
            .ok_or_else(|| Error::Http("h2 stream closed before body sent".into()))?
            .map_err(|e| Error::Http(format!("h2 capacity: {e}")))?;
        let take = n.min(data.len());
        let chunk = data.split_to(take);
        let end = data.is_empty();
        stream
            .send_data(chunk, end)
            .map_err(|e| Error::Http(format!("h2 send_data: {e}")))?;
    }
    Ok(())
}

/// Concurrent streams a MITM'd client may open on one connection.
const H2_MAX_STREAMS: u32 = 128;
/// Largest request body buffered per client stream (all 128 streams may be in flight).
const H2_MAX_STREAM_BODY: usize = 64 * 1024 * 1024;

/// Read a whole HTTP/2 recv-stream body into memory (bounded).
async fn recv_full_body(body: &mut h2::RecvStream) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = body.data().await {
        let chunk = chunk.map_err(|e| Error::Http(format!("h2 body: {e}")))?;
        body.flow_control().release_capacity(chunk.len()).ok();
        out.extend_from_slice(&chunk);
        if out.len() > crate::h1::MAX_BODY {
            return Err(Error::TooLarge);
        }
    }
    Ok(out)
}

/// Send `raw` (HTTP/1 bytes) to an h2 upstream and return the response as HTTP/1 bytes.
async fn h2_upstream_exchange(io: BoxIo, raw: &[u8], target: &Target) -> Result<Vec<u8>> {
    let (send_request, connection) = h2::client::handshake(io)
        .await
        .map_err(|e| Error::Http(format!("h2 upstream handshake: {e}")))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut send_request = send_request
        .ready()
        .await
        .map_err(|e| Error::Http(format!("h2 upstream not ready: {e}")))?;
    let (req, body) = h1_request_to_h2(raw, target)?;
    let (response, mut stream) = send_request
        .send_request(req, body.is_empty())
        .map_err(|e| Error::Http(format!("h2 send_request: {e}")))?;
    if !body.is_empty() {
        send_full_body(&mut stream, Bytes::from(body)).await?;
    }
    let response = tokio::time::timeout(RESPONSE_TIMEOUT, response)
        .await
        .map_err(|_| Error::Http("h2 upstream timed out".into()))?
        .map_err(|e| Error::Http(format!("h2 upstream response: {e}")))?;
    let (parts, mut rbody) = response.into_parts();
    let body_bytes = recv_full_body(&mut rbody).await?;
    Ok(h2_response_to_h1(&parts, &body_bytes))
}

impl Proxy {
    /// Send a request upstream, speaking HTTP/2 when the server negotiates it and
    /// HTTP/1 otherwise. Returns the response as byte-exact HTTP/1 bytes so that
    /// hooks and storage see one consistent form.
    async fn upstream_exchange(
        &self,
        target: &Target,
        method: &str,
        raw: &[u8],
    ) -> Result<Vec<u8>> {
        let route = self.upstream_proxy();
        let (io, is_h2) = connect_h2aware(target, None, route.as_deref()).await?;
        if is_h2 {
            h2_upstream_exchange(io, raw, target).await
        } else {
            let mut conn = Conn::new(io);
            conn.write_all(raw).await?;
            let resp = tokio::time::timeout(RESPONSE_TIMEOUT, conn.read_response(method))
                .await
                .map_err(|_| Error::Http("timed out waiting for response".into()))??;
            Ok(resp.raw.to_vec())
        }
    }

    /// Serve a MITM'd HTTP/2 connection for `target` (client negotiated ALPN `h2`).
    /// Stream tasks live in a `JoinSet`, so they are aborted when the connection ends.
    pub(crate) async fn h2_serve(self: Arc<Self>, io: BoxIo, target: Target) -> Result<()> {
        let mut conn = h2::server::Builder::new()
            .max_concurrent_streams(H2_MAX_STREAMS)
            .handshake(io)
            .await
            .map_err(|e| Error::Http(format!("h2 handshake: {e}")))?;
        let mut tasks = tokio::task::JoinSet::new();
        while let Some(accepted) = conn.accept().await {
            let (req, respond) = match accepted {
                Ok(x) => x,
                Err(e) => {
                    tracing::debug!(error = %e, "h2 accept failed");
                    break;
                }
            };
            // Reap finished streams so the set does not grow with the connection's age.
            while tasks.try_join_next().is_some() {}
            let this = self.clone();
            let target = target.clone();
            tasks.spawn(async move {
                if let Err(e) = this.h2_stream(req, respond, target).await {
                    tracing::debug!(error = %e, "h2 stream ended with error");
                }
            });
        }
        tasks.abort_all();
        Ok(())
    }

    async fn h2_stream(
        self: Arc<Self>,
        req: http::Request<h2::RecvStream>,
        mut respond: h2::server::SendResponse<Bytes>,
        target: Target,
    ) -> Result<()> {
        let (parts, mut body) = req.into_parts();

        // Reassemble the request body from DATA frames (bounded).
        let mut req_body = Vec::new();
        while let Some(chunk) = body.data().await {
            let chunk = chunk.map_err(|e| Error::Http(format!("h2 request body: {e}")))?;
            body.flow_control().release_capacity(chunk.len()).ok();
            req_body.extend_from_slice(&chunk);
            if req_body.len() > H2_MAX_STREAM_BODY {
                return Err(Error::TooLarge);
            }
        }

        let raw = h2_request_to_h1(&parts, &req_body, &target);
        let hooks = self.hooks();
        let (raw, alteration) = match &hooks {
            Some(h) => match h.request(&target, raw).await {
                Verdict::Forward(raw, alt) => (raw, alt),
                Verdict::Drop => return Ok(()),
            },
            None => (raw, Alteration::None),
        };

        let head = corvid_core::http::parse_head(&raw);
        let method = head
            .as_ref()
            .map(|h| h.method().to_string())
            .unwrap_or_else(|| parts.method.to_string());
        let origin = head
            .as_ref()
            .map(|h| h.target().to_string())
            .unwrap_or_else(|| "/".to_string());
        let (path, query) = split_target(&origin);

        let stored = self
            .store_request(NewRequest {
                host: target.host.clone(),
                port: target.port,
                is_tls: target.tls,
                method: method.clone(),
                path,
                query,
                raw: raw.clone(),
                source: Source::Intercept,
                alteration,
                created_at: Utc::now(),
            })
            .await;

        let started = Instant::now();
        let upstream_raw = match self.upstream_exchange(&target, &method, &raw).await {
            Ok(r) => r,
            Err(e) => {
                tracing::info!(host = %target.host, error = %e, "h2 upstream request failed");
                let r = http::Response::builder()
                    .status(502)
                    .body(())
                    .expect("valid 502");
                if let Ok(mut s) = respond.send_response(r, false) {
                    s.send_data(Bytes::from_static(b"corvid: upstream error"), true)
                        .ok();
                }
                return Ok(());
            }
        };
        let roundtrip_ms = started.elapsed().as_millis() as i64;

        let (resp_raw, resp_alt) = match &hooks {
            Some(h) => match h
                .response(
                    &target,
                    stored.as_ref().map(|s| s.1),
                    &raw,
                    upstream_raw.clone(),
                )
                .await
            {
                Verdict::Forward(r, alt) => (r, alt),
                Verdict::Drop => return Ok(()),
            },
            None => (upstream_raw, Alteration::None),
        };
        let status = corvid_core::http::parse_head(&resp_raw)
            .map(|h| h.status())
            .unwrap_or(0);

        if let Some((project, request_id)) = &stored {
            self.store_response(
                project,
                *request_id,
                NewResponse {
                    status_code: status,
                    raw: resp_raw.clone(),
                    roundtrip_ms,
                    alteration: resp_alt,
                    created_at: Utc::now(),
                },
            )
            .await;
        }

        let (h2_resp, body_bytes) = h1_response_to_h2(&resp_raw, status)?;
        let empty = body_bytes.is_empty();
        let mut send = respond
            .send_response(h2_resp, empty)
            .map_err(|e| Error::Http(format!("h2 send_response: {e}")))?;
        if !empty {
            send_full_body(&mut send, Bytes::from(body_bytes)).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_translation_sets_host_and_length() {
        let req = http::Request::builder()
            .method("POST")
            .uri("https://api.example.com/v1/x?q=1")
            .header("content-type", "application/json")
            .header("connection", "keep-alive") // hop-by-hop, must be dropped
            .body(())
            .unwrap();
        let (parts, _) = req.into_parts();
        let raw = h2_request_to_h1(
            &parts,
            b"{}",
            &Target {
                host: "api.example.com".into(),
                port: 443,
                tls: true,
            },
        );
        let text = String::from_utf8(raw).unwrap();
        assert!(text.starts_with("POST /v1/x?q=1 HTTP/1.1\r\n"));
        assert!(text.contains("Host: api.example.com\r\n"));
        assert!(text.contains("content-type: application/json\r\n"));
        assert!(!text.to_ascii_lowercase().contains("connection:"));
        assert!(text.contains("Content-Length: 2\r\n\r\n{}"));
    }

    #[test]
    fn response_translation_dechunks_and_drops_framing() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n3\r\nabc\r\n0\r\n\r\n";
        let (resp, body) = h1_response_to_h2(raw, 200).unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers().get("content-type").unwrap(), "text/plain");
        assert!(resp.headers().get("transfer-encoding").is_none());
        assert!(resp.headers().get("connection").is_none());
        assert_eq!(body, b"abc");
    }
}
