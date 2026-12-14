//! Out-of-band (OOB) interaction client: a self-hosted DNS + HTTP listener that
//! records interactions (blind SSRF/RCE/XXE callbacks, DNS exfiltration, …) and
//! correlates them to generated payloads.
//!
//! The user controls a domain (e.g. `oob.example.com`) delegated to the machine
//! running Corvid. A payload is `<id>.<domain>`; when a target resolves or
//! fetches it, the matching listener records the hit and extracts `<id>` as the
//! correlation key. The config is app-global and persisted, applied on change and
//! at startup, mirroring [`crate::transparent`].

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};

use corvid_store::NewOobInteraction;

use crate::{Error, Result, Service, ServiceEvent};

const KEY: &str = "oob";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OobConfig {
    pub enabled: bool,
    /// The OOB domain delegated to this instance, e.g. `oob.example.com`.
    pub domain: String,
    /// The A-record value answered for every query, e.g. the public IP of this host.
    pub public_ip: String,
    /// Address the DNS listener binds to, as `ip:port`. Production uses port 53,
    /// which needs root or CAP_NET_BIND_SERVICE; the default is unprivileged.
    pub dns_listen: String,
    /// Address the HTTP listener binds to, as `ip:port`. Production uses port 80,
    /// which needs root or CAP_NET_BIND_SERVICE; the default is unprivileged.
    pub http_listen: String,
}

/// Unprivileged defaults (8080 is taken by the proxy).
pub const DEFAULT_DNS_LISTEN: &str = "0.0.0.0:8053";
pub const DEFAULT_HTTP_LISTEN: &str = "0.0.0.0:8081";

/// A bind failure with a hint at the usual causes.
fn bind_error(kind: &str, addr: SocketAddr, e: std::io::Error) -> Error {
    let hint = match e.kind() {
        std::io::ErrorKind::PermissionDenied if addr.port() < 1024 => {
            let exe = std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "<corvid binary>".into());
            format!(". Ports below 1024 need root: use a port of 1024 or above (e.g. {}) and redirect to it, or run: sudo setcap cap_net_bind_service=+ep {exe}", if kind == "DNS" { DEFAULT_DNS_LISTEN } else { DEFAULT_HTTP_LISTEN })
        }
        std::io::ErrorKind::AddrInUse => {
            ". Another program is already listening there; pick another port".to_string()
        }
        _ => String::new(),
    };
    Error::Invalid(format!("cannot bind OOB {kind} on {addr}: {e}{hint}"))
}

impl Default for OobConfig {
    fn default() -> Self {
        OobConfig {
            enabled: false,
            domain: String::new(),
            public_ip: "127.0.0.1".to_string(),
            dns_listen: DEFAULT_DNS_LISTEN.to_string(),
            http_listen: DEFAULT_HTTP_LISTEN.to_string(),
        }
    }
}

/// A generated OOB payload and its correlation id.
#[derive(Debug, Clone)]
pub struct OobPayload {
    pub id: String,
    pub payload: String,
}

/// Handles of the running listeners, aborted on stop/restart.
pub struct OobListeners {
    dns: tokio::task::JoinHandle<()>,
    http: tokio::task::JoinHandle<()>,
}

/// The correlation id of an interacted hostname: the label immediately left of
/// the configured domain (`secret.<id>.<domain>` and `<id>.<domain>` → `<id>`).
fn correlate(hostname: &str, domain: &str) -> String {
    let h = hostname.trim_end_matches('.').to_ascii_lowercase();
    let d = domain
        .trim_end_matches('.')
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if d.is_empty() {
        return String::new();
    }
    let suffix = format!(".{d}");
    match h.strip_suffix(&suffix).or_else(|| (h == d).then_some("")) {
        Some(prefix) => prefix.rsplit('.').next().unwrap_or("").to_string(),
        None => String::new(),
    }
}

impl Service {
    pub async fn oob_config(&self) -> Result<OobConfig> {
        Ok(self.workspace.kv_json(KEY).await?.unwrap_or_default())
    }

    /// Generate a fresh payload for the configured domain.
    pub async fn new_oob_payload(&self) -> Result<OobPayload> {
        let cfg = self.oob_config().await?;
        if cfg.domain.trim().is_empty() {
            return Err(Error::Invalid(
                "set an OOB domain before generating payloads".into(),
            ));
        }
        let id = oob_id();
        let payload = format!("{id}.{}", cfg.domain.trim().trim_end_matches('.'));
        Ok(OobPayload { id, payload })
    }

    pub async fn oob_interactions(
        &self,
        correlation: Option<&str>,
        limit: i64,
    ) -> Result<Vec<corvid_store::OobInteractionRow>> {
        Ok(self.workspace.oob_interactions(correlation, limit).await?)
    }

    pub async fn clear_oob_interactions(&self, correlation: Option<&str>) -> Result<u64> {
        let n = self.workspace.clear_oob_interactions(correlation).await?;
        self.emit(ServiceEvent::OobConfigChanged);
        Ok(n)
    }

    /// Persist a new config, apply it, and notify front ends.
    pub async fn set_oob_config(self: &Arc<Self>, mut cfg: OobConfig) -> Result<OobConfig> {
        if cfg.dns_listen.trim().is_empty() {
            cfg.dns_listen = DEFAULT_DNS_LISTEN.to_string();
        }
        if cfg.http_listen.trim().is_empty() {
            cfg.http_listen = DEFAULT_HTTP_LISTEN.to_string();
        }
        if cfg.enabled {
            cfg.dns_listen.parse::<SocketAddr>().map_err(|e| {
                Error::Invalid(format!("invalid DNS address {:?}: {e}", cfg.dns_listen))
            })?;
            cfg.http_listen.parse::<SocketAddr>().map_err(|e| {
                Error::Invalid(format!("invalid HTTP address {:?}: {e}", cfg.http_listen))
            })?;
        }
        self.workspace.kv_set_json(KEY, &cfg).await?;
        if let Err(e) = self.apply_oob().await {
            // Do not leave a config marked enabled that cannot start (it would be
            // retried and fail silently on every launch).
            cfg.enabled = false;
            self.workspace.kv_set_json(KEY, &cfg).await?;
            self.emit(ServiceEvent::OobConfigChanged);
            return Err(e);
        }
        self.emit(ServiceEvent::OobConfigChanged);
        Ok(cfg)
    }

    /// Start or stop the OOB listeners to match the stored config.
    pub async fn apply_oob(self: &Arc<Self>) -> Result<()> {
        self.stop_oob().await;
        let cfg = self.oob_config().await?;
        if !cfg.enabled {
            return Ok(());
        }
        let dns_addr: SocketAddr = cfg.dns_listen.parse().map_err(|e| {
            Error::Invalid(format!("invalid DNS address {:?}: {e}", cfg.dns_listen))
        })?;
        let http_addr: SocketAddr = cfg.http_listen.parse().map_err(|e| {
            Error::Invalid(format!("invalid HTTP address {:?}: {e}", cfg.http_listen))
        })?;
        let sock = UdpSocket::bind(dns_addr)
            .await
            .map_err(|e| bind_error("DNS", dns_addr, e))?;
        let listener = TcpListener::bind(http_addr)
            .await
            .map_err(|e| bind_error("HTTP", http_addr, e))?;
        let dns = tokio::spawn(serve_dns(self.clone(), sock, cfg.clone()));
        let http = tokio::spawn(serve_http(self.clone(), listener, cfg.clone()));
        *self.oob.lock().expect("oob lock") = Some(OobListeners { dns, http });
        Ok(())
    }

    /// Stop the OOB listeners, waiting for their sockets to drop (so a restart can rebind).
    pub async fn stop_oob(&self) {
        let old = self.oob.lock().expect("oob lock").take();
        if let Some(old) = old {
            old.dns.abort();
            old.http.abort();
            let _ = old.dns.await;
            let _ = old.http.await;
        }
    }

    /// Whether the OOB listeners are currently running.
    pub fn oob_running(&self) -> bool {
        self.oob.lock().expect("oob lock").is_some()
    }

    async fn record_oob(
        &self,
        kind: &str,
        hostname: &str,
        remote: &str,
        detail: &str,
        raw: String,
        domain: &str,
    ) {
        let interaction = NewOobInteraction {
            kind: kind.to_string(),
            correlation: correlate(hostname, domain),
            hostname: hostname.to_string(),
            remote_addr: remote.to_string(),
            detail: detail.to_string(),
            raw,
        };
        match self.workspace.insert_oob_interaction(&interaction).await {
            Ok(id) => self.emit(ServiceEvent::OobInteraction { id }),
            Err(e) => tracing::warn!(error = %e, "failed to record OOB interaction"),
        }
    }
}

/// 16 lowercase hex-ish characters, unique enough for a correlation id.
fn oob_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..16].to_string()
}

// ---- DNS listener ----

async fn serve_dns(svc: Arc<Service>, sock: UdpSocket, cfg: OobConfig) {
    let ip = cfg.public_ip.trim().parse::<Ipv4Addr>().ok();
    let mut buf = vec![0u8; 512];
    let mut limiter = RateLimit::new(DNS_PER_SEC);
    loop {
        let (n, peer) = match sock.recv_from(&mut buf).await {
            Ok(x) => x,
            Err(_) => continue,
        };
        let req = &buf[..n];
        if !is_standard_query(req) {
            continue;
        }
        if !limiter.allow(std::time::Instant::now()) {
            continue;
        }
        let Some((qname, qend)) = parse_qname(req) else {
            continue;
        };
        let qtype = if qend + 2 <= req.len() {
            u16::from_be_bytes([req[qend], req[qend + 1]])
        } else {
            0
        };
        let resp = build_dns_response(req, qend, qtype, ip);
        sock.send_to(&resp, peer).await.ok();
        if under_domain(&qname, &cfg.domain) {
            svc.record_oob(
                "dns",
                &qname,
                &peer.to_string(),
                &format!("{} query", qtype_name(qtype)),
                String::new(),
                &cfg.domain,
            )
            .await;
        }
    }
}

/// A query (QR=0) with the standard opcode. Responses and other opcodes are dropped,
/// so the listener never answers (or loops with) another resolver's replies.
fn is_standard_query(req: &[u8]) -> bool {
    req.len() >= 12 && req[2] & 0x80 == 0 && (req[2] >> 3) & 0x0f == 0
}

/// Whether `name` is the configured domain or below it. With no domain set, all
/// names are recorded.
fn under_domain(name: &str, domain: &str) -> bool {
    let d = domain
        .trim_end_matches('.')
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if d.is_empty() {
        return true;
    }
    let n = name.trim_end_matches('.').to_ascii_lowercase();
    n == d || n.ends_with(&format!(".{d}"))
}

/// Fixed-window limit on DNS packets handled per second.
struct RateLimit {
    window: std::time::Instant,
    count: u32,
    per_sec: u32,
}

impl RateLimit {
    fn new(per_sec: u32) -> Self {
        RateLimit {
            window: std::time::Instant::now(),
            count: 0,
            per_sec,
        }
    }

    fn allow(&mut self, now: std::time::Instant) -> bool {
        if now.saturating_duration_since(self.window) >= std::time::Duration::from_secs(1) {
            self.window = now;
            self.count = 0;
        }
        self.count += 1;
        self.count <= self.per_sec
    }
}

/// DNS packets answered per second; the rest are dropped.
const DNS_PER_SEC: u32 = 200;
/// Concurrent OOB HTTP connections; more are closed at once.
const HTTP_MAX_CONNS: usize = 256;
/// Time a client has to send its request head.
const HTTP_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Parse the question name of a DNS query (no compression, as in a question).
/// Returns the dotted name and the offset of the following QTYPE.
fn parse_qname(buf: &[u8]) -> Option<(String, usize)> {
    let mut pos = 12;
    let mut labels: Vec<String> = Vec::new();
    loop {
        let len = *buf.get(pos)? as usize;
        pos += 1;
        if len == 0 {
            break;
        }
        if len & 0xC0 != 0 {
            return None; // compression pointer: not expected in a question
        }
        let end = pos.checked_add(len)?;
        if end > buf.len() {
            return None;
        }
        labels.push(String::from_utf8_lossy(&buf[pos..end]).into_owned());
        pos = end;
        if labels.len() > 127 {
            return None;
        }
    }
    Some((labels.join("."), pos))
}

/// Build a response: answer A with `ip` for A/ANY queries, else NOERROR with no answer.
fn build_dns_response(req: &[u8], qend: usize, qtype: u16, ip: Option<Ipv4Addr>) -> Vec<u8> {
    let qdata_end = (qend + 4).min(req.len()); // QTYPE(2) + QCLASS(2)
    let answer = ip.filter(|_| qtype == 1 || qtype == 255);
    let ancount: u16 = if answer.is_some() { 1 } else { 0 };
    let mut out = Vec::with_capacity(qdata_end + 16);
    out.extend_from_slice(&req[0..2]); // transaction id
    out.extend_from_slice(&0x8580u16.to_be_bytes()); // QR=1 AA=1 RD=1 RA=1, RCODE=0
    out.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    out.extend_from_slice(&ancount.to_be_bytes()); // ANCOUNT
    out.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    out.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
    out.extend_from_slice(&req[12..qdata_end]); // echo the question
    if let Some(ip) = answer {
        out.extend_from_slice(&[0xC0, 0x0C]); // pointer to the question name
        out.extend_from_slice(&1u16.to_be_bytes()); // TYPE A
        out.extend_from_slice(&1u16.to_be_bytes()); // CLASS IN
        out.extend_from_slice(&60u32.to_be_bytes()); // TTL
        out.extend_from_slice(&4u16.to_be_bytes()); // RDLENGTH
        out.extend_from_slice(&ip.octets());
    }
    out
}

fn qtype_name(t: u16) -> &'static str {
    match t {
        1 => "A",
        2 => "NS",
        5 => "CNAME",
        6 => "SOA",
        12 => "PTR",
        15 => "MX",
        16 => "TXT",
        28 => "AAAA",
        33 => "SRV",
        255 => "ANY",
        _ => "OTHER",
    }
}

// ---- HTTP listener ----

async fn serve_http(svc: Arc<Service>, listener: TcpListener, cfg: OobConfig) {
    let slots = Arc::new(tokio::sync::Semaphore::new(HTTP_MAX_CONNS));
    loop {
        let (tcp, peer) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                tracing::debug!(error = %e, "OOB HTTP accept failed");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            drop(tcp); // too many open connections
            continue;
        };
        let svc = svc.clone();
        let cfg = cfg.clone();
        tokio::spawn(async move {
            let _permit = permit;
            handle_http(&svc, tcp, peer, &cfg).await;
        });
    }
}

async fn handle_http(
    svc: &Arc<Service>,
    mut tcp: tokio::net::TcpStream,
    peer: SocketAddr,
    cfg: &OobConfig,
) {
    let mut buf: Vec<u8> = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    // Read up to the end of the header block (bounded).
    let deadline = tokio::time::Instant::now() + HTTP_READ_TIMEOUT;
    loop {
        let Ok(read) = tokio::time::timeout_at(deadline, tcp.read(&mut tmp)).await else {
            return;
        };
        match read {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if find(&buf, b"\r\n\r\n").is_some() || buf.len() > 16 * 1024 {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    let body = b"corvid oob\n";
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\nServer: corvid\r\n\r\n",
        body.len()
    );
    tcp.write_all(head.as_bytes()).await.ok();
    tcp.write_all(body).await.ok();
    tcp.flush().await.ok();

    let text = String::from_utf8_lossy(&buf);
    let request_line = text.lines().next().unwrap_or("").to_string();
    let host = header_value(&text, "host").unwrap_or_default();
    let host = host_without_port(&host);
    svc.record_oob(
        "http",
        host,
        &peer.to_string(),
        &request_line,
        text.into_owned(),
        &cfg.domain,
    )
    .await;
}

/// Strip a trailing `:port` from a `Host` header value (`[v6]:port` and `host:port`).
fn host_without_port(host: &str) -> &str {
    let host = host.trim();
    if let Some(end) = host.strip_prefix('[').and_then(|_| host.find(']')) {
        return &host[1..end]; // IPv6 literal, drop brackets and any :port
    }
    match host.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => host,
    }
}

fn header_value(head: &str, name: &str) -> Option<String> {
    head.lines().skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case(name)
            .then(|| v.trim().to_string())
    })
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_filters_and_rate_limit() {
        let mut q = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        assert!(is_standard_query(&q));
        q[2] = 0x81; // QR=1: a response
        assert!(!is_standard_query(&q));
        q[2] = 0x28; // opcode 5 (update)
        assert!(!is_standard_query(&q));
        assert!(!is_standard_query(&[0; 5]));

        assert!(under_domain("abc.oob.example.com.", "oob.example.com"));
        assert!(under_domain("OOB.example.com", ".oob.example.com."));
        assert!(!under_domain("evil-oob.example.com", "oob.example.com"));
        assert!(under_domain("anything", ""));

        let mut rl = RateLimit::new(3);
        let t = std::time::Instant::now();
        assert!((0..3).all(|_| rl.allow(t)));
        assert!(!rl.allow(t));
        assert!(rl.allow(t + std::time::Duration::from_secs(1)));
    }

    #[test]
    fn correlation_extracts_id() {
        assert_eq!(
            correlate("abc123.oob.example.com", "oob.example.com"),
            "abc123"
        );
        assert_eq!(
            correlate("secret.abc123.oob.example.com", "oob.example.com"),
            "abc123"
        );
        assert_eq!(
            correlate("ABC123.OOB.EXAMPLE.COM.", "oob.example.com"),
            "abc123"
        );
        assert_eq!(correlate("oob.example.com", "oob.example.com"), "");
        assert_eq!(correlate("unrelated.net", "oob.example.com"), "");
        assert_eq!(correlate("x.oob.example.com", ""), "");
    }

    #[test]
    fn dns_roundtrip_a_query() {
        // Query for "id.oob.test" type A.
        let mut q = vec![
            0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        for label in ["id", "oob", "test"] {
            q.push(label.len() as u8);
            q.extend_from_slice(label.as_bytes());
        }
        q.push(0); // end of name
        q.extend_from_slice(&1u16.to_be_bytes()); // QTYPE A
        q.extend_from_slice(&1u16.to_be_bytes()); // QCLASS IN

        let (name, qend) = parse_qname(&q).unwrap();
        assert_eq!(name, "id.oob.test");
        let qtype = u16::from_be_bytes([q[qend], q[qend + 1]]);
        assert_eq!(qtype, 1);

        let resp = build_dns_response(&q, qend, qtype, Some(Ipv4Addr::new(203, 0, 113, 7)));
        assert_eq!(&resp[0..2], &[0x12, 0x34]); // echoed id
        assert_eq!(u16::from_be_bytes([resp[6], resp[7]]), 1); // ANCOUNT = 1
                                                               // Last 4 bytes are the A record RDATA.
        assert_eq!(&resp[resp.len() - 4..], &[203, 0, 113, 7]);
    }

    #[test]
    fn bind_errors_carry_hints() {
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let msg = bind_error("DNS", "0.0.0.0:53".parse().unwrap(), denied).to_string();
        assert!(
            msg.contains("cannot bind OOB DNS on 0.0.0.0:53")
                && msg.contains("setcap")
                && msg.contains(DEFAULT_DNS_LISTEN)
        );
        let busy = std::io::Error::from(std::io::ErrorKind::AddrInUse);
        assert!(bind_error("HTTP", "0.0.0.0:8081".parse().unwrap(), busy)
            .to_string()
            .contains("already listening"));
        // Defaults are unprivileged.
        let d = OobConfig::default();
        assert!(d.dns_listen.parse::<SocketAddr>().unwrap().port() >= 1024);
        assert!(d.http_listen.parse::<SocketAddr>().unwrap().port() >= 1024);
    }

    #[test]
    fn http_header_parse() {
        let head = "GET /cb HTTP/1.1\r\nHost: abc.oob.test\r\nUser-Agent: x\r\n\r\n";
        assert_eq!(header_value(head, "host").as_deref(), Some("abc.oob.test"));
        assert_eq!(header_value(head, "missing"), None);
    }

    #[test]
    fn host_port_stripping_keeps_correlation() {
        assert_eq!(host_without_port("abc.oob.test:18088"), "abc.oob.test");
        assert_eq!(host_without_port("abc.oob.test"), "abc.oob.test");
        assert_eq!(host_without_port("[::1]:80"), "::1");
        assert_eq!(
            host_without_port("abc.oob.test:notaport"),
            "abc.oob.test:notaport"
        );
        assert_eq!(
            correlate(host_without_port("id1.oob.test:8080"), "oob.test"),
            "id1"
        );
    }
}
