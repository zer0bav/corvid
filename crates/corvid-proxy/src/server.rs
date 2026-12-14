use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use bytes::BytesMut;
use chrono::Utc;
use corvid_core::{split_target, Alteration, NewRequest, NewResponse, Source};
use corvid_store::Workspace;
use futures::future::BoxFuture;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;

use crate::ca::CertificateAuthority;
use crate::h1::{self, Conn};
use crate::io::{BoxIo, Rewind};
use crate::upstream::{Target, Upstream};
use crate::{Error, Result};

/// Handles connections that are not proxy traffic (UI / API).
pub type ApiHandler = Arc<dyn Fn(BoxIo, SocketAddr) -> BoxFuture<'static, ()> + Send + Sync>;

#[derive(Debug, Clone)]
pub enum Event {
    RequestCreated {
        project_id: String,
        request_id: i64,
    },
    ResponseCreated {
        project_id: String,
        request_id: i64,
        response_id: i64,
    },
}

/// What to do with a message after the hooks have seen it.
#[derive(Debug, Clone)]
pub enum Verdict {
    /// Send these bytes on (possibly edited, as recorded by the alteration).
    Forward(Vec<u8>, Alteration),
    /// Do not send anything; the client connection is closed.
    Drop,
}

/// Exchange hooks (tamper rules, intercept, workflows). Implemented by the service layer.
pub trait Hooks: Send + Sync {
    /// A client request, before it is stored and sent upstream.
    fn request<'a>(&'a self, target: &'a Target, raw: Vec<u8>) -> BoxFuture<'a, Verdict>;
    /// An upstream response, before it is stored and returned to the client.
    fn response<'a>(
        &'a self,
        target: &'a Target,
        request_id: Option<i64>,
        request: &'a [u8],
        raw: Vec<u8>,
    ) -> BoxFuture<'a, Verdict>;
    /// A WebSocket handshake just succeeded (`101`). Return a session (record
    /// sink + optional injection channel), or `None` to relay without recording.
    fn websocket_open<'a>(
        &'a self,
        _target: &'a Target,
        _request_id: Option<i64>,
        _request: &'a [u8],
    ) -> BoxFuture<'a, Option<crate::ws::Session>> {
        Box::pin(async { None })
    }
}

/// Does this `101` response upgrade to WebSocket?
fn is_websocket(resp: &crate::h1::Response) -> bool {
    resp.header("upgrade")
        .is_some_and(|v| v.eq_ignore_ascii_case(b"websocket"))
}

#[derive(Debug, Clone)]
pub struct ProxyConfig {
    pub listen: SocketAddr,
}

/// Invisible (transparent) proxying: a separate listener that MITMs direct
/// connections, deriving the target from the TLS SNI or the `Host` header
/// rather than from a `CONNECT` request. Intended behind an iptables/pf
/// redirect, or reached with `curl --connect-to host:port:listen`.
#[derive(Debug, Clone)]
pub struct TransparentConfig {
    pub listen: SocketAddr,
    /// Upstream port used for intercepted TLS connections (SNI gives the host).
    pub tls_port: u16,
    /// Upstream port used for intercepted plaintext connections.
    pub http_port: u16,
}

struct TransparentState {
    handle: tokio::task::JoinHandle<()>,
    config: TransparentConfig,
}

pub struct Proxy {
    pub workspace: Arc<Workspace>,
    pub ca: Arc<CertificateAuthority>,
    events: broadcast::Sender<Event>,
    hooks: std::sync::RwLock<Option<Arc<dyn Hooks>>>,
    upstream_proxy: std::sync::RwLock<Option<Arc<crate::upstream::ProxyRoute>>>,
    transparent: std::sync::Mutex<Option<TransparentState>>,
}

impl Proxy {
    pub fn new(workspace: Arc<Workspace>, ca: Arc<CertificateAuthority>) -> Arc<Self> {
        let (events, _) = broadcast::channel(4096);
        Arc::new(Proxy {
            workspace,
            ca,
            events,
            hooks: Default::default(),
            upstream_proxy: Default::default(),
            transparent: Default::default(),
        })
    }

    pub fn set_hooks(&self, hooks: Arc<dyn Hooks>) {
        *self.hooks.write().expect("hooks lock") = Some(hooks);
    }

    /// Route all outbound connections through `route` (or `None` for direct).
    pub fn set_upstream_proxy(&self, route: Option<crate::upstream::ProxyRoute>) {
        *self.upstream_proxy.write().expect("upstream proxy lock") = route.map(Arc::new);
    }

    pub fn upstream_proxy(&self) -> Option<Arc<crate::upstream::ProxyRoute>> {
        self.upstream_proxy
            .read()
            .expect("upstream proxy lock")
            .clone()
    }

    /// Start (or restart) the invisible-proxy listener. Returns the bound address.
    pub async fn start_transparent(self: &Arc<Self>, cfg: TransparentConfig) -> Result<SocketAddr> {
        // Abort any running listener and wait for it to drop its socket, so we can
        // rebind the same address without an "address already in use" race. Take the
        // handle out and drop the lock guard before awaiting (the guard is not Send).
        let old = self.transparent.lock().expect("transparent lock").take();
        if let Some(old) = old {
            old.handle.abort();
            let _ = old.handle.await;
        }
        let listener = TcpListener::bind(cfg.listen).await?;
        let addr = listener.local_addr()?;
        let this = self.clone();
        let running = TransparentConfig {
            listen: addr,
            ..cfg
        };
        let serve_cfg = running.clone();
        let handle = tokio::spawn(async move {
            if let Err(e) = this.serve_transparent(listener, serve_cfg).await {
                tracing::error!(error = %e, "transparent listener stopped");
            }
        });
        *self.transparent.lock().expect("transparent lock") = Some(TransparentState {
            handle,
            config: running,
        });
        Ok(addr)
    }

    /// Stop the invisible-proxy listener if one is running.
    pub fn stop_transparent(&self) {
        if let Some(s) = self.transparent.lock().expect("transparent lock").take() {
            s.handle.abort();
        }
    }

    /// Configuration of the running invisible-proxy listener, if any.
    pub fn transparent_config(&self) -> Option<TransparentConfig> {
        self.transparent
            .lock()
            .expect("transparent lock")
            .as_ref()
            .map(|s| s.config.clone())
    }

    async fn serve_transparent(
        self: Arc<Self>,
        listener: TcpListener,
        cfg: TransparentConfig,
    ) -> Result<()> {
        loop {
            let Some((tcp, peer)) = accept(&listener).await else {
                continue;
            };
            tcp.set_nodelay(true).ok();
            let this = self.clone();
            let cfg = cfg.clone();
            tokio::spawn(async move {
                if let Err(e) = this.handle_transparent(tcp, peer, cfg).await {
                    tracing::debug!(%peer, error = %e, "transparent connection ended with error");
                }
            });
        }
    }

    /// Handle one invisible-proxy connection: MITM it and derive the target from
    /// the TLS SNI (for TLS) or the `Host` header (for plaintext).
    async fn handle_transparent(
        self: Arc<Self>,
        tcp: TcpStream,
        _peer: SocketAddr,
        cfg: TransparentConfig,
    ) -> Result<()> {
        let mut conn = Conn::new(Box::new(tcp) as BoxIo);
        if !conn.ready().await? {
            return Ok(());
        }
        if conn.buf[0] == 0x16 {
            let (io, buf) = conn.into_parts();
            let acceptor = tokio_rustls::TlsAcceptor::from(
                self.ca.server_config("invalid.corvid", &[b"http/1.1"]),
            );
            let tls = acceptor.accept(Rewind::new(buf.freeze(), io)).await?;
            let Some(host) = tls.get_ref().1.server_name().map(str::to_string) else {
                tracing::debug!("transparent TLS connection without SNI: target unknown, dropping");
                return Ok(());
            };
            if is_self_target(&host, cfg.tls_port, cfg.listen) {
                tracing::debug!(%host, "transparent TLS target is the proxy itself, dropping");
                return Ok(());
            }
            self.exchange_loop(
                Conn::new(Box::new(tls)),
                Some(Target {
                    host,
                    port: cfg.tls_port,
                    tls: true,
                }),
            )
            .await
        } else {
            let Some(h) = conn.peek_header("host").await? else {
                conn.write_all(&simple_response(
                    400,
                    "corvid transparent proxy: missing Host header",
                ))
                .await?;
                return Ok(());
            };
            let h = String::from_utf8_lossy(&h);
            let (host, port) = parse_authority(h.trim(), cfg.http_port)
                .unwrap_or_else(|| (h.trim().to_string(), cfg.http_port));
            if is_self_target(&host, port, cfg.listen) {
                conn.write_all(&simple_response(
                    508,
                    "corvid transparent proxy: request targets the proxy itself",
                ))
                .await
                .ok();
                return Ok(());
            }
            self.exchange_loop(
                conn,
                Some(Target {
                    host,
                    port,
                    tls: false,
                }),
            )
            .await
        }
    }

    pub(crate) fn hooks(&self) -> Option<Arc<dyn Hooks>> {
        self.hooks.read().expect("hooks lock").clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    pub fn events(&self) -> broadcast::Sender<Event> {
        self.events.clone()
    }

    pub async fn serve(
        self: Arc<Self>,
        listener: TcpListener,
        api: Option<ApiHandler>,
    ) -> Result<()> {
        loop {
            let Some((tcp, peer)) = accept(&listener).await else {
                continue;
            };
            tcp.set_nodelay(true).ok();
            let this = self.clone();
            let api = api.clone();
            tokio::spawn(async move {
                if let Err(e) = this.handle(tcp, peer, api).await {
                    tracing::debug!(%peer, error = %e, "connection ended with error");
                }
            });
        }
    }

    async fn handle(
        self: Arc<Self>,
        tcp: TcpStream,
        peer: SocketAddr,
        api: Option<ApiHandler>,
    ) -> Result<()> {
        let mut conn = Conn::new(Box::new(tcp) as BoxIo);
        let Some((method, target)) = conn.peek_request_line().await? else {
            return Ok(());
        };
        if method.eq_ignore_ascii_case("CONNECT") {
            return self.tunnel(conn).await;
        }
        if target.starts_with("http://") || target.starts_with("https://") {
            return self.exchange_loop(conn, None).await;
        }
        match api {
            Some(api) => {
                let (io, buf) = conn.into_parts();
                api(Box::new(Rewind::new(buf.freeze(), io)), peer).await;
                Ok(())
            }
            None => {
                conn.write_all(&simple_response(404, "Not a proxy request"))
                    .await
            }
        }
    }

    async fn tunnel(self: Arc<Self>, mut conn: Conn<BoxIo>) -> Result<()> {
        let req = conn
            .read_request()
            .await?
            .ok_or_else(|| Error::Http("eof".into()))?;
        let (host, port) = parse_authority(&req.target, 443)
            .ok_or_else(|| Error::Http(format!("bad CONNECT target {:?}", req.target)))?;
        conn.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await?;
        if !conn.ready().await? {
            return Ok(());
        }
        let is_tls = conn.buf[0] == 0x16;
        let (io, buf) = conn.into_parts();
        if is_tls {
            let acceptor = tokio_rustls::TlsAcceptor::from(
                self.ca.server_config(&host, &[b"h2", b"http/1.1"]),
            );
            let tls = acceptor.accept(Rewind::new(buf.freeze(), io)).await?;
            let (host, is_h2) = {
                let conn = tls.get_ref().1;
                (
                    conn.server_name().map(str::to_string).unwrap_or(host),
                    conn.alpn_protocol() == Some(b"h2"),
                )
            };
            let target = Target {
                host,
                port,
                tls: true,
            };
            if is_h2 {
                self.h2_serve(Box::new(tls), target).await
            } else {
                self.exchange_loop(Conn::new(Box::new(tls)), Some(target))
                    .await
            }
        } else {
            self.exchange_loop(
                Conn::with_buffer(io, buf),
                Some(Target {
                    host,
                    port,
                    tls: false,
                }),
            )
            .await
        }
    }

    /// Proxy requests read from `conn` until either side closes.
    /// `fixed` is the tunnel target; `None` means absolute-form requests.
    async fn exchange_loop(
        self: Arc<Self>,
        mut conn: Conn<BoxIo>,
        fixed: Option<Target>,
    ) -> Result<()> {
        let mut upstream: Option<Upstream> = None;
        loop {
            let req = match conn.read_request().await {
                Ok(Some(req)) => req,
                Ok(None) => return Ok(()),
                Err(e @ (Error::Http(_) | Error::TooLarge)) => {
                    let status = if matches!(e, Error::TooLarge) {
                        413
                    } else {
                        400
                    };
                    conn.write_all(&simple_response(status, &format!("corvid: {e}")))
                        .await
                        .ok();
                    return Err(e);
                }
                Err(e) => return Err(e),
            };
            let (target, origin, raw) =
                if req.target.starts_with("http://") || req.target.starts_with("https://") {
                    let Some((t, origin)) = parse_absolute(&req.target) else {
                        conn.write_all(&simple_response(400, "Invalid request target"))
                            .await?;
                        return Ok(());
                    };
                    let raw = h1::with_target(&req.raw, &origin);
                    (t, origin, raw)
                } else if let Some(t) = &fixed {
                    (t.clone(), req.target.clone(), req.raw.to_vec())
                } else {
                    conn.write_all(&simple_response(400, "Expected an absolute-form request"))
                        .await?;
                    return Ok(());
                };

            let hooks = self.hooks();
            let (raw, alteration) = match &hooks {
                Some(h) => match h.request(&target, raw).await {
                    Verdict::Forward(raw, alt) => (raw, alt),
                    Verdict::Drop => {
                        conn.io.shutdown().await.ok();
                        return Ok(());
                    }
                },
                None => (raw, Alteration::None),
            };
            let (method, origin) = if alteration == Alteration::None {
                (req.method.clone(), origin)
            } else {
                match corvid_core::http::parse_head(&raw) {
                    Some(h) => (h.method().to_string(), h.target().to_string()),
                    None => (req.method.clone(), origin),
                }
            };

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

            if upstream.as_ref().is_none_or(|u| u.target != target) {
                upstream = Some(Upstream::with_route(target.clone(), self.upstream_proxy()));
            }
            let up = upstream.as_mut().expect("set above");
            let started = Instant::now();
            let resp = match up.send(&method, &raw).await {
                Ok(r) => r,
                Err(e) => {
                    tracing::info!(host = %target.host, error = %e, "upstream request failed");
                    conn.write_all(&simple_response(
                        502,
                        &format!("corvid: upstream error: {e}"),
                    ))
                    .await?;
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
                        resp.raw.to_vec(),
                    )
                    .await
                {
                    Verdict::Forward(r, alt) => (r, alt),
                    Verdict::Drop => {
                        conn.io.shutdown().await.ok();
                        return Ok(());
                    }
                },
                None => (resp.raw.to_vec(), Alteration::None),
            };
            let status = if resp_alt == Alteration::None {
                resp.status
            } else {
                corvid_core::http::parse_head(&resp_raw)
                    .map(|h| h.status())
                    .unwrap_or(resp.status)
            };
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
            conn.write_all(&resp_raw).await?;

            if resp.status == 101 {
                let Some(up_conn) = up.take() else {
                    return Ok(());
                };
                if is_websocket(&resp) {
                    if let Some(h) = &hooks {
                        if let Some(session) = h
                            .websocket_open(&target, stored.as_ref().map(|s| s.1), &raw)
                            .await
                        {
                            let (c_io, cbuf) = conn.into_parts();
                            let (u_io, ubuf) = up_conn.into_parts();
                            return crate::ws::relay(c_io, cbuf, u_io, ubuf, session).await;
                        }
                    }
                }
                return splice(conn, up_conn).await;
            }
            if !(req.keep_alive() && resp.keep_alive()) {
                conn.io.shutdown().await.ok();
                return Ok(());
            }
        }
    }

    pub(crate) async fn store_request(
        &self,
        r: NewRequest,
    ) -> Option<(Arc<corvid_store::Project>, i64)> {
        let project = self.workspace.current().await?;
        match project.insert_request(&r).await {
            Ok(id) => {
                let _ = self.events.send(Event::RequestCreated {
                    project_id: project.id.clone(),
                    request_id: id,
                });
                Some((project, id))
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to store request");
                None
            }
        }
    }

    pub(crate) async fn store_response(
        &self,
        project: &corvid_store::Project,
        request_id: i64,
        r: NewResponse,
    ) {
        match project.insert_response(request_id, &r).await {
            Ok(response_id) => {
                let _ = self.events.send(Event::ResponseCreated {
                    project_id: project.id.clone(),
                    request_id,
                    response_id,
                });
            }
            Err(e) => tracing::warn!(error = %e, "failed to store response"),
        }
    }
}

/// Relay bytes both ways after a protocol upgrade.
async fn splice(client: Conn<BoxIo>, upstream: Conn<BoxIo>) -> Result<()> {
    let (mut c, cbuf) = client.into_parts();
    let (mut u, ubuf) = upstream.into_parts();
    flush_leftover(&mut u, cbuf).await?;
    flush_leftover(&mut c, ubuf).await?;
    tokio::io::copy_bidirectional(&mut c, &mut u).await?;
    Ok(())
}

async fn flush_leftover(io: &mut BoxIo, buf: BytesMut) -> Result<()> {
    if !buf.is_empty() {
        io.write_all(&buf).await?;
        io.flush().await?;
    }
    Ok(())
}

/// Accept one connection. Errors (e.g. out of file descriptors) are logged and, for
/// resource exhaustion, followed by a short pause instead of stopping the listener.
pub(crate) async fn accept(listener: &TcpListener) -> Option<(TcpStream, SocketAddr)> {
    match listener.accept().await {
        Ok(c) => Some(c),
        Err(e) => {
            let exhausted = matches!(e.raw_os_error(), Some(23 | 24)) // ENFILE, EMFILE
                || e.kind() == std::io::ErrorKind::OutOfMemory;
            tracing::warn!(error = %e, "accept failed");
            let pause = if exhausted { 500 } else { 50 };
            tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
            None
        }
    }
}

/// Whether `host:port` would connect back to the listener at `own` (a forwarding loop).
fn is_self_target(host: &str, port: u16, own: SocketAddr) -> bool {
    if port != own.port() {
        return false;
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback() || ip.is_unspecified() || ip == own.ip(),
        Err(_) => false,
    }
}

fn simple_response(code: u16, msg: &str) -> Vec<u8> {
    let reason = http::StatusCode::from_u16(code)
        .ok()
        .and_then(|s| s.canonical_reason())
        .unwrap_or("");
    format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{msg}",
        msg.len()
    )
    .into_bytes()
}

/// `host:port`, `[v6]:port` or `host` (with a default port).
pub(crate) fn parse_authority(s: &str, default_port: u16) -> Option<(String, u16)> {
    if let Some(rest) = s.strip_prefix('[') {
        let (h, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None if after.is_empty() => default_port,
            None => return None,
        };
        return Some((h.to_string(), port));
    }
    match s.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => Some((h.to_string(), p.parse().ok()?)),
        _ if !s.is_empty() => Some((s.to_string(), default_port)),
        _ => None,
    }
}

/// Split an absolute-form target into its target and origin-form (`/path?query`).
pub(crate) fn parse_absolute(url: &str) -> Option<(Target, String)> {
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else {
        (false, url.strip_prefix("http://")?)
    };
    let split = rest.find(['/', '?']).unwrap_or(rest.len());
    let (auth, path) = rest.split_at(split);
    let auth = auth.rsplit_once('@').map_or(auth, |(_, a)| a);
    let (host, port) = parse_authority(auth, if tls { 443 } else { 80 })?;
    let origin = if path.is_empty() {
        "/".to_string()
    } else if path.starts_with('?') {
        format!("/{path}")
    } else {
        path.to_string()
    };
    Some((Target { host, port, tls }, origin))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute() {
        let (t, o) = parse_absolute("http://example.com:8080/a?b=1").unwrap();
        assert_eq!(
            (t.host.as_str(), t.port, t.tls, o.as_str()),
            ("example.com", 8080, false, "/a?b=1")
        );
        let (t, o) = parse_absolute("https://[::1]?x").unwrap();
        assert_eq!((t.host.as_str(), t.port, o.as_str()), ("::1", 443, "/?x"));
        assert!(parse_absolute("ftp://x").is_none());
    }

    #[test]
    fn self_target_detected() {
        let own: SocketAddr = "0.0.0.0:8081".parse().unwrap();
        assert!(is_self_target("127.0.0.1", 8081, own));
        assert!(is_self_target("localhost", 8081, own));
        assert!(is_self_target("::1", 8081, own));
        assert!(is_self_target("0.0.0.0", 8081, own));
        assert!(!is_self_target("127.0.0.1", 80, own));
        assert!(!is_self_target("example.com", 8081, own));
        let own: SocketAddr = "10.0.0.5:8081".parse().unwrap();
        assert!(is_self_target("10.0.0.5", 8081, own));
    }

    #[test]
    fn authority() {
        assert_eq!(
            parse_authority("a.com:8443", 443),
            Some(("a.com".into(), 8443))
        );
        assert_eq!(parse_authority("a.com", 443), Some(("a.com".into(), 443)));
        assert_eq!(parse_authority("[::1]:1", 443), Some(("::1".into(), 1)));
        assert_eq!(parse_authority("a.com:x", 443), None);
    }
}
