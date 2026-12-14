//! Outgoing connections to target servers. Raw request bytes are written as-is.
//!
//! Connections may be made directly, or chained through an upstream proxy (an HTTP
//! `CONNECT` proxy, or a SOCKS5 proxy) — see [`ProxyRoute`].

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::h1::{Conn, Response};
use crate::io::BoxIo;
use crate::{Error, Result};

/// An upstream proxy all outbound connections are chained through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyRoute {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    /// Optional `(username, password)` credentials.
    pub auth: Option<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyKind {
    /// An HTTP proxy reached with a `CONNECT` tunnel.
    Http,
    /// A SOCKS5 proxy (RFC 1928; username/password auth per RFC 1929).
    Socks5,
}

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);

/// Upstream certificates are not verified: the proxy must reach any target,
/// including ones with self-signed or expired certificates.
#[derive(Debug)]
struct AcceptAll(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for AcceptAll {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn client_config() -> Arc<rustls::ClientConfig> {
    static CFG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let provider = crate::crypto_provider();
        let mut cfg = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .expect("ring supports default protocol versions")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAll(provider)))
            .with_no_client_auth();
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        Arc::new(cfg)
    })
    .clone()
}

/// Like [`client_config`] but offers `h2` ahead of `http/1.1` (for the h2 path).
fn client_config_h2() -> Arc<rustls::ClientConfig> {
    static CFG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let provider = crate::crypto_provider();
        let mut cfg = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .expect("ring supports default protocol versions")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAll(provider)))
            .with_no_client_auth();
        cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Arc::new(cfg)
    })
    .clone()
}

/// A DNS override: outbound connections to a matching host go to `ip` instead of
/// the host's real address (the TLS SNI and `Host` header keep the original host —
/// like curl's `--resolve`). `pattern` is an exact host, or `*.suffix` for a wildcard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsRule {
    pub pattern: String,
    pub ip: IpAddr,
}

impl DnsRule {
    pub fn new(pattern: impl Into<String>, ip: IpAddr) -> Self {
        DnsRule {
            pattern: pattern.into().trim().to_ascii_lowercase(),
            ip,
        }
    }

    fn matches(&self, host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        match self.pattern.strip_prefix("*.") {
            Some(suffix) => host == suffix || host.ends_with(&format!(".{suffix}")),
            None => host == self.pattern,
        }
    }
}

/// Process-wide DNS overrides, consulted for every direct outbound connection.
/// One `Proxy` per process, so a global registry keeps `connect_*` signatures stable.
static DNS_OVERRIDES: RwLock<Vec<DnsRule>> = RwLock::new(Vec::new());

/// Replace the active DNS overrides (applied on config change and at startup).
pub fn set_dns_overrides(rules: Vec<DnsRule>) {
    if let Ok(mut w) = DNS_OVERRIDES.write() {
        *w = rules;
    }
}

/// The override address for `host`, if a rule matches; `port` is carried through.
fn override_addr(host: &str, port: u16) -> Option<SocketAddr> {
    let rules = DNS_OVERRIDES.read().ok()?;
    rules
        .iter()
        .find(|r| r.matches(host))
        .map(|r| SocketAddr::new(r.ip, port))
}

/// Where a request goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub tls: bool,
}

impl Target {
    /// `Host` header value form: port omitted when it is the scheme default.
    pub fn authority(&self) -> String {
        let default = if self.tls { 443 } else { 80 };
        let h = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == default {
            h
        } else {
            format!("{h}:{}", self.port)
        }
    }
}

pub async fn connect(t: &Target) -> Result<BoxIo> {
    connect_via(t, None, None).await
}

/// Connect, presenting `sni` (instead of the host) in the TLS handshake.
pub async fn connect_sni(t: &Target, sni: Option<&str>) -> Result<BoxIo> {
    connect_via(t, sni, None).await
}

/// Open the raw (pre-TLS) transport to `t`, directly or chained through `route`.
async fn connect_tcp(t: &Target, route: Option<&ProxyRoute>) -> Result<BoxIo> {
    match route {
        None => {
            // A DNS override (if any) pins the TCP destination; the host is otherwise resolved normally.
            let connect = async {
                match override_addr(&t.host, t.port) {
                    Some(addr) => TcpStream::connect(addr).await,
                    None => TcpStream::connect((t.host.as_str(), t.port)).await,
                }
            };
            let tcp = tokio::time::timeout(CONNECT_TIMEOUT, connect)
                .await
                .map_err(|_| {
                    Error::Http(format!("timed out connecting to {}:{}", t.host, t.port))
                })??;
            tcp.set_nodelay(true).ok();
            Ok(Box::new(tcp))
        }
        Some(route) => {
            let tcp = tokio::time::timeout(
                CONNECT_TIMEOUT,
                TcpStream::connect((route.host.as_str(), route.port)),
            )
            .await
            .map_err(|_| {
                Error::Http(format!(
                    "timed out connecting to upstream proxy {}:{}",
                    route.host, route.port
                ))
            })??;
            tcp.set_nodelay(true).ok();
            match route.kind {
                ProxyKind::Http => http_connect(tcp, t, route).await,
                ProxyKind::Socks5 => socks5_connect(tcp, t, route).await,
            }
        }
    }
}

fn server_name(t: &Target, sni: Option<&str>) -> Result<ServerName<'static>> {
    ServerName::try_from(sni.filter(|s| !s.is_empty()).unwrap_or(&t.host).to_string())
        .map_err(|e| Error::Http(format!("invalid server name: {e}")))
}

/// Connect to `t`, optionally chaining through `route`, then wrap in TLS when `t.tls`.
pub async fn connect_via(
    t: &Target,
    sni: Option<&str>,
    route: Option<&ProxyRoute>,
) -> Result<BoxIo> {
    let tcp = connect_tcp(t, route).await?;
    if !t.tls {
        return Ok(tcp);
    }
    let tls = tokio_rustls::TlsConnector::from(client_config())
        .connect(server_name(t, sni)?, tcp)
        .await?;
    Ok(Box::new(tls))
}

/// Connect for the HTTP/2 path: offer `h2,http/1.1` and report whether the server
/// negotiated h2. A plaintext target never speaks h2 here (no h2c upstream).
pub async fn connect_h2aware(
    t: &Target,
    sni: Option<&str>,
    route: Option<&ProxyRoute>,
) -> Result<(BoxIo, bool)> {
    let tcp = connect_tcp(t, route).await?;
    if !t.tls {
        return Ok((tcp, false));
    }
    let tls = tokio_rustls::TlsConnector::from(client_config_h2())
        .connect(server_name(t, sni)?, tcp)
        .await?;
    let is_h2 = tls.get_ref().1.alpn_protocol() == Some(b"h2");
    Ok((Box::new(tls), is_h2))
}

/// Open a tunnel to `t` through an HTTP `CONNECT` proxy; returns the tunneled stream.
async fn http_connect(mut tcp: TcpStream, t: &Target, route: &ProxyRoute) -> Result<BoxIo> {
    let authority = format!("{}:{}", t.host, t.port);
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some((user, pass)) = &route.auth {
        let cred = STANDARD.encode(format!("{user}:{pass}"));
        req.push_str(&format!("Proxy-Authorization: Basic {cred}\r\n"));
    }
    req.push_str("\r\n");
    tcp.write_all(req.as_bytes()).await?;
    // Read the response head up to the blank line.
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        let n = tcp.read(&mut byte).await?;
        if n == 0 {
            return Err(Error::Http("upstream proxy closed during CONNECT".into()));
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
        if buf.len() > 8192 {
            return Err(Error::Http(
                "upstream proxy CONNECT response too large".into(),
            ));
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status) {
        let line = head.lines().next().unwrap_or("").trim();
        return Err(Error::Http(format!(
            "upstream proxy refused CONNECT: {line}"
        )));
    }
    Ok(Box::new(tcp))
}

/// Open a tunnel to `t` through a SOCKS5 proxy (RFC 1928, optional RFC 1929 auth).
async fn socks5_connect(mut tcp: TcpStream, t: &Target, route: &ProxyRoute) -> Result<BoxIo> {
    // Greeting: offer no-auth, and username/password when we have credentials.
    if route.auth.is_some() {
        tcp.write_all(&[0x05, 0x02, 0x00, 0x02]).await?;
    } else {
        tcp.write_all(&[0x05, 0x01, 0x00]).await?;
    }
    let mut sel = [0u8; 2];
    tcp.read_exact(&mut sel).await?;
    if sel[0] != 0x05 {
        return Err(Error::Http(
            "SOCKS5: bad version in method selection".into(),
        ));
    }
    match sel[1] {
        0x00 => {}
        0x02 => {
            let (user, pass) = route.auth.as_ref().ok_or_else(|| {
                Error::Http("SOCKS5: proxy wants auth but none configured".into())
            })?;
            if user.len() > 255 || pass.len() > 255 {
                return Err(Error::Http("SOCKS5: credentials too long".into()));
            }
            let mut msg = vec![0x01, user.len() as u8];
            msg.extend_from_slice(user.as_bytes());
            msg.push(pass.len() as u8);
            msg.extend_from_slice(pass.as_bytes());
            tcp.write_all(&msg).await?;
            let mut rep = [0u8; 2];
            tcp.read_exact(&mut rep).await?;
            if rep[1] != 0x00 {
                return Err(Error::Http("SOCKS5: authentication failed".into()));
            }
        }
        0xFF => {
            return Err(Error::Http(
                "SOCKS5: proxy rejected all offered auth methods".into(),
            ))
        }
        other => {
            return Err(Error::Http(format!(
                "SOCKS5: unexpected auth method {other:#x}"
            )))
        }
    }
    // CONNECT request: address as a domain name, so the proxy resolves it.
    if t.host.len() > 255 {
        return Err(Error::Http("SOCKS5: hostname too long".into()));
    }
    let mut req = vec![0x05, 0x01, 0x00, 0x03, t.host.len() as u8];
    req.extend_from_slice(t.host.as_bytes());
    req.extend_from_slice(&t.port.to_be_bytes());
    tcp.write_all(&req).await?;
    // Reply: VER REP RSV ATYP BND.ADDR BND.PORT — read and discard the bound address.
    let mut head = [0u8; 4];
    tcp.read_exact(&mut head).await?;
    if head[0] != 0x05 {
        return Err(Error::Http("SOCKS5: bad version in reply".into()));
    }
    if head[1] != 0x00 {
        return Err(Error::Http(format!(
            "SOCKS5: connect failed (reply code {:#x})",
            head[1]
        )));
    }
    let addr_len = match head[3] {
        0x01 => 4,
        0x04 => 16,
        0x03 => {
            let mut l = [0u8; 1];
            tcp.read_exact(&mut l).await?;
            l[0] as usize
        }
        other => {
            return Err(Error::Http(format!(
                "SOCKS5: unknown bound-address type {other:#x}"
            )))
        }
    };
    let mut rest = vec![0u8; addr_len + 2]; // address + 2-byte port
    tcp.read_exact(&mut rest).await?;
    Ok(Box::new(tcp))
}

/// Errors meaning the peer closed a kept-alive connection before answering.
fn is_stale_error(e: &Error) -> bool {
    use std::io::ErrorKind::*;
    match e {
        Error::Io(io) => matches!(
            io.kind(),
            ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof
        ),
        Error::Http(m) => m == UPSTREAM_CLOSED,
        _ => false,
    }
}

pub(crate) const UPSTREAM_CLOSED: &str = "upstream closed before responding";

/// An upstream connection kept alive across requests to the same target.
pub struct Upstream {
    pub target: Target,
    /// TLS server name override.
    pub sni: Option<String>,
    /// An upstream proxy to chain through, if any.
    pub route: Option<Arc<ProxyRoute>>,
    conn: Option<Conn<BoxIo>>,
}

impl Upstream {
    pub fn new(target: Target) -> Self {
        Upstream {
            target,
            sni: None,
            route: None,
            conn: None,
        }
    }

    /// Build an upstream that chains through `route` (if `Some`).
    pub fn with_route(target: Target, route: Option<Arc<ProxyRoute>>) -> Self {
        Upstream {
            target,
            sni: None,
            route,
            conn: None,
        }
    }

    /// Send `raw` and read the response. A reused (pooled) connection that turns out
    /// to be stale (the write failed, or the peer closed/reset it before sending a
    /// single response byte) is retried once on a fresh connection. Timeouts and
    /// failures after a partial response are never retried: the request may have run.
    pub async fn send(&mut self, method: &str, raw: &[u8]) -> Result<Response> {
        let reused = self.conn.is_some();
        match self.try_send(method, raw).await {
            Ok(r) => Ok(r),
            Err((e, stale)) if reused && stale => {
                tracing::debug!(error = %e, "stale pooled upstream connection; retrying on a fresh one");
                self.conn = None;
                self.try_send(method, raw).await.map_err(|(e, _)| e)
            }
            Err((e, _)) => Err(e),
        }
    }

    /// On error, also returns whether the failure looks like a stale connection that
    /// is safe to retry (nothing was received and no timeout happened).
    async fn try_send(&mut self, method: &str, raw: &[u8]) -> Result<Response, (Error, bool)> {
        if self.conn.is_none() {
            let io = connect_via(&self.target, self.sni.as_deref(), self.route.as_deref())
                .await
                .map_err(|e| (e, false))?;
            self.conn = Some(Conn::new(io));
        }
        let conn = self.conn.as_mut().expect("just connected");
        let res = match conn.write_all(raw).await {
            Err(e) => Err((e, true)),
            Ok(()) => {
                match tokio::time::timeout(RESPONSE_TIMEOUT, conn.read_response(method)).await {
                    Err(_) => Err((Error::Http("timed out waiting for response".into()), false)),
                    Ok(Ok(r)) => Ok(r),
                    Ok(Err(e)) => {
                        let stale = conn.buf.is_empty() && is_stale_error(&e);
                        Err((e, stale))
                    }
                }
            }
        };
        match &res {
            Ok(r) if r.keep_alive() && r.status != 101 => {}
            _ => {
                if res.as_ref().map(|r| r.status != 101).unwrap_or(true) {
                    self.conn = None;
                }
            }
        }
        res
    }

    /// Take the underlying connection (after a 101 upgrade).
    pub fn take(&mut self) -> Option<Conn<BoxIo>> {
        self.conn.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn dns_rule_matching() {
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let exact = DnsRule::new("Api.Example.com", ip);
        assert_eq!(exact.pattern, "api.example.com"); // normalized
        assert!(exact.matches("api.example.com"));
        assert!(exact.matches("API.EXAMPLE.COM"));
        assert!(!exact.matches("x.api.example.com"));
        assert!(!exact.matches("example.com"));

        let wild = DnsRule::new("*.example.com", ip);
        assert!(wild.matches("a.example.com"));
        assert!(wild.matches("a.b.example.com"));
        assert!(wild.matches("example.com")); // apex also matches the wildcard
        assert!(!wild.matches("example.org"));
        assert!(!wild.matches("notexample.com"));
    }

    #[test]
    fn dns_override_lookup_carries_port() {
        let ip: IpAddr = "10.0.0.5".parse().unwrap();
        set_dns_overrides(vec![DnsRule::new("pinned.test", ip)]);
        assert_eq!(
            override_addr("pinned.test", 8443),
            Some(SocketAddr::new(ip, 8443))
        );
        assert_eq!(override_addr("other.test", 80), None);
        set_dns_overrides(Vec::new()); // reset shared global for other tests
        assert_eq!(override_addr("pinned.test", 8443), None);
    }

    async fn read_until_crlf2(tcp: &mut TcpStream) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut b = [0u8; 1];
        loop {
            tcp.read_exact(&mut b).await.unwrap();
            buf.push(b[0]);
            if buf.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        buf
    }

    // A fake HTTP CONNECT proxy that accepts the tunnel then echoes bytes.
    async fn fake_http_proxy(expect_auth: bool) -> (String, u16) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut tcp, _) = l.accept().await.unwrap();
            let head = read_until_crlf2(&mut tcp).await;
            let head = String::from_utf8_lossy(&head);
            assert!(
                head.starts_with("CONNECT target.test:1234 HTTP/1.1"),
                "got: {head}"
            );
            if expect_auth {
                assert!(
                    head.contains("Proxy-Authorization: Basic "),
                    "no auth: {head}"
                );
            }
            tcp.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            // Echo one line.
            let mut buf = [0u8; 4];
            tcp.read_exact(&mut buf).await.unwrap();
            tcp.write_all(&buf).await.unwrap();
        });
        (addr.ip().to_string(), addr.port())
    }

    #[tokio::test]
    async fn http_connect_tunnel() {
        let (host, port) = fake_http_proxy(false).await;
        let target = Target {
            host: "target.test".into(),
            port: 1234,
            tls: false,
        };
        let route = ProxyRoute {
            kind: ProxyKind::Http,
            host,
            port,
            auth: None,
        };
        let mut io = connect_via(&target, None, Some(&route)).await.unwrap();
        io.write_all(b"ping").await.unwrap();
        let mut back = [0u8; 4];
        io.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"ping");
    }

    #[tokio::test]
    async fn http_connect_with_auth() {
        let (host, port) = fake_http_proxy(true).await;
        let target = Target {
            host: "target.test".into(),
            port: 1234,
            tls: false,
        };
        let route = ProxyRoute {
            kind: ProxyKind::Http,
            host,
            port,
            auth: Some(("user".into(), "pass".into())),
        };
        let mut io = connect_via(&target, None, Some(&route)).await.unwrap();
        io.write_all(b"ping").await.unwrap();
        let mut back = [0u8; 4];
        io.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"ping");
    }

    /// Server: answers the first request keep-alive, then on the same connection
    /// handles the second request with `second`; counts accepted connections.
    async fn reuse_server(second: &'static [u8]) -> (Target, Arc<std::sync::atomic::AtomicUsize>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let conns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = conns.clone();
        tokio::spawn(async move {
            loop {
                let (mut tcp, _) = l.accept().await.unwrap();
                let n = c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move {
                    let _ = read_until_crlf2(&mut tcp).await;
                    tcp.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                        .await
                        .unwrap();
                    if n == 0 {
                        let _ = read_until_crlf2(&mut tcp).await;
                        tcp.write_all(second).await.unwrap();
                    }
                });
            }
        });
        (
            Target {
                host: addr.ip().to_string(),
                port: addr.port(),
                tls: false,
            },
            conns,
        )
    }

    #[tokio::test]
    async fn retries_only_stale_connections() {
        let req = b"GET / HTTP/1.1\r\nHost: x\r\n\r\n";
        // Closed without a byte: stale, retried on a fresh connection.
        let (t, conns) = reuse_server(b"").await;
        let mut up = Upstream::new(t);
        up.send("GET", req).await.unwrap();
        assert_eq!(up.send("GET", req).await.unwrap().status, 200);
        assert_eq!(conns.load(std::sync::atomic::Ordering::SeqCst), 2);
        // Partial response then close: the request ran, so it is not resent.
        let (t, conns) = reuse_server(b"HTTP/1.1 200 OK\r\nContent-Le").await;
        let mut up = Upstream::new(t);
        up.send("GET", req).await.unwrap();
        assert!(up.send("GET", req).await.is_err());
        assert_eq!(conns.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn http_connect_refused() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut tcp, _) = l.accept().await.unwrap();
            let _ = read_until_crlf2(&mut tcp).await;
            tcp.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n")
                .await
                .unwrap();
        });
        let target = Target {
            host: "target.test".into(),
            port: 1234,
            tls: false,
        };
        let route = ProxyRoute {
            kind: ProxyKind::Http,
            host: addr.ip().to_string(),
            port: addr.port(),
            auth: None,
        };
        let err = match connect_via(&target, None, Some(&route)).await {
            Ok(_) => panic!("expected CONNECT to be refused"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("403"), "err: {err}");
    }

    #[tokio::test]
    async fn socks5_connect_tunnel() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut tcp, _) = l.accept().await.unwrap();
            // Greeting: VER NMETHODS METHODS...
            let mut g = [0u8; 2];
            tcp.read_exact(&mut g).await.unwrap();
            assert_eq!(g[0], 0x05);
            let mut methods = vec![0u8; g[1] as usize];
            tcp.read_exact(&mut methods).await.unwrap();
            tcp.write_all(&[0x05, 0x00]).await.unwrap(); // no-auth
                                                         // CONNECT request: VER CMD RSV ATYP ...
            let mut head = [0u8; 4];
            tcp.read_exact(&mut head).await.unwrap();
            assert_eq!(&head[..2], &[0x05, 0x01]);
            assert_eq!(head[3], 0x03); // domain
            let mut l2 = [0u8; 1];
            tcp.read_exact(&mut l2).await.unwrap();
            let mut dom = vec![0u8; l2[0] as usize + 2];
            tcp.read_exact(&mut dom).await.unwrap();
            // Reply success with a dummy IPv4 bound address.
            tcp.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
            let mut buf = [0u8; 4];
            tcp.read_exact(&mut buf).await.unwrap();
            tcp.write_all(&buf).await.unwrap();
        });
        let target = Target {
            host: "target.test".into(),
            port: 1234,
            tls: false,
        };
        let route = ProxyRoute {
            kind: ProxyKind::Socks5,
            host: addr.ip().to_string(),
            port: addr.port(),
            auth: None,
        };
        let mut io = connect_via(&target, None, Some(&route)).await.unwrap();
        io.write_all(b"pong").await.unwrap();
        let mut back = [0u8; 4];
        io.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"pong");
    }
}
