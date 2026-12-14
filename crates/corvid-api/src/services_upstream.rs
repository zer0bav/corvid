// Upstream proxies (HTTP / SOCKS5). Included into services.rs.

use crate::scalars::{Rank, Sensitive};
use corvid_store::{NewUpstreamProxy, UpstreamProxyRow};

// ConnectionInfo / ConnectionInfoInput are defined in services.rs and reused here.

#[derive(SimpleObject)]
pub struct UpstreamProxyAuthBasic {
    pub username: String,
    /// Always empty: the stored password is never sent back to clients.
    pub password: Sensitive,
    /// Whether a password is stored.
    pub has_password: bool,
}

#[derive(Union)]
pub enum UpstreamProxyAuth {
    Basic(UpstreamProxyAuthBasic),
}

fn auth_of(row: &UpstreamProxyRow) -> Option<UpstreamProxyAuth> {
    row.auth_user.as_ref().map(|u| {
        UpstreamProxyAuth::Basic(UpstreamProxyAuthBasic {
            username: u.clone(),
            password: Sensitive(String::new()),
            has_password: row.auth_pass.as_deref().is_some_and(|p| !p.is_empty()),
        })
    })
}

fn connection_of(row: &UpstreamProxyRow) -> ConnectionInfo {
    ConnectionInfo {
        host: row.host.clone(),
        port: crate::scalars::Port(row.port),
        is_tls: row.is_tls,
        sni: row.sni.clone(),
    }
}

fn parse_list(s: &str) -> Vec<String> {
    serde_json::from_str(s).unwrap_or_default()
}

#[derive(SimpleObject)]
pub struct UpstreamProxyHttp {
    pub id: ID,
    pub enabled: bool,
    pub connection: ConnectionInfo,
    pub auth: Option<UpstreamProxyAuth>,
    pub rank: Rank,
    pub allowlist: Vec<String>,
    pub denylist: Vec<String>,
}

impl UpstreamProxyHttp {
    pub fn from_row(row: &UpstreamProxyRow) -> Self {
        UpstreamProxyHttp {
            id: gid(row.id),
            enabled: row.enabled,
            connection: connection_of(row),
            auth: auth_of(row),
            rank: Rank(row.rank.to_string()),
            allowlist: parse_list(&row.allowlist),
            denylist: parse_list(&row.denylist),
        }
    }
}

#[derive(SimpleObject)]
pub struct UpstreamProxySocks {
    pub id: ID,
    pub enabled: bool,
    #[graphql(name = "includeDns")]
    pub include_dns: bool,
    pub connection: ConnectionInfo,
    pub auth: Option<UpstreamProxyAuth>,
    pub rank: Rank,
    pub allowlist: Vec<String>,
    pub denylist: Vec<String>,
}

impl UpstreamProxySocks {
    pub fn from_row(row: &UpstreamProxyRow) -> Self {
        UpstreamProxySocks {
            id: gid(row.id),
            enabled: row.enabled,
            include_dns: row.include_dns,
            connection: connection_of(row),
            auth: auth_of(row),
            rank: Rank(row.rank.to_string()),
            allowlist: parse_list(&row.allowlist),
            denylist: parse_list(&row.denylist),
        }
    }
}

#[derive(InputObject)]
pub struct UpstreamProxyAuthBasicInput {
    pub username: String,
    pub password: Sensitive,
}

#[derive(InputObject)]
pub struct UpstreamProxyAuthInput {
    pub basic: Option<UpstreamProxyAuthBasicInput>,
}

#[derive(InputObject)]
pub struct CreateUpstreamProxyHttpInput {
    pub enabled: bool,
    pub connection: ConnectionInfoInput,
    pub auth: Option<UpstreamProxyAuthInput>,
    pub allowlist: Vec<String>,
    pub denylist: Vec<String>,
}

#[derive(InputObject)]
pub struct CreateUpstreamProxySocksInput {
    pub enabled: bool,
    pub connection: ConnectionInfoInput,
    pub auth: Option<UpstreamProxyAuthInput>,
    #[graphql(name = "includeDns")]
    pub include_dns: bool,
    pub allowlist: Vec<String>,
    pub denylist: Vec<String>,
}

#[derive(SimpleObject)]
pub struct CreateUpstreamProxyHttpPayload {
    pub proxy: Option<UpstreamProxyHttp>,
}

#[derive(SimpleObject)]
pub struct CreateUpstreamProxySocksPayload {
    pub proxy: Option<UpstreamProxySocks>,
}

#[derive(SimpleObject)]
pub struct ToggleUpstreamProxyHttpPayload {
    pub proxy: Option<UpstreamProxyHttp>,
}

#[derive(SimpleObject)]
pub struct ToggleUpstreamProxySocksPayload {
    pub proxy: Option<UpstreamProxySocks>,
}

#[derive(SimpleObject)]
pub struct DeleteUpstreamProxyHttpPayload {
    pub deleted_id: Option<ID>,
}

#[derive(SimpleObject)]
pub struct DeleteUpstreamProxySocksPayload {
    pub deleted_id: Option<ID>,
}

/// Build a store insert from the HTTP input.
fn http_new(input: CreateUpstreamProxyHttpInput) -> NewUpstreamProxy {
    let (auth_user, auth_pass) = basic_auth(input.auth);
    NewUpstreamProxy {
        kind: "http".into(),
        enabled: input.enabled,
        host: input.connection.host,
        port: input.connection.port.0,
        is_tls: input.connection.is_tls,
        sni: input.connection.sni,
        include_dns: false,
        auth_user,
        auth_pass,
        allowlist: serde_json::to_string(&input.allowlist).unwrap_or_else(|_| "[]".into()),
        denylist: serde_json::to_string(&input.denylist).unwrap_or_else(|_| "[]".into()),
    }
}

fn socks_new(input: CreateUpstreamProxySocksInput) -> NewUpstreamProxy {
    let (auth_user, auth_pass) = basic_auth(input.auth);
    NewUpstreamProxy {
        kind: "socks5".into(),
        enabled: input.enabled,
        host: input.connection.host,
        port: input.connection.port.0,
        is_tls: input.connection.is_tls,
        sni: input.connection.sni,
        include_dns: input.include_dns,
        auth_user,
        auth_pass,
        allowlist: serde_json::to_string(&input.allowlist).unwrap_or_else(|_| "[]".into()),
        denylist: serde_json::to_string(&input.denylist).unwrap_or_else(|_| "[]".into()),
    }
}

fn basic_auth(auth: Option<UpstreamProxyAuthInput>) -> (Option<String>, Option<String>) {
    match auth.and_then(|a| a.basic) {
        Some(b) => (Some(b.username), Some(b.password.0)),
        None => (None, None),
    }
}

// ---- invisible (transparent) proxy ----

use corvid_service::transparent::InvisibleProxyConfig;

/// Invisible proxying config: a separate MITM listener that intercepts direct
/// connections, taking the target from the TLS SNI or the `Host` header.
#[derive(SimpleObject)]
pub struct InvisibleProxy {
    pub enabled: bool,
    /// Address the listener binds to, as `ip:port`.
    pub listen: String,
    #[graphql(name = "tlsPort")]
    pub tls_port: crate::scalars::Port,
    #[graphql(name = "httpPort")]
    pub http_port: crate::scalars::Port,
    /// The address actually bound while the listener is running, else null.
    #[graphql(name = "boundAddress")]
    pub bound_address: Option<String>,
}

impl InvisibleProxy {
    pub fn build(cfg: &InvisibleProxyConfig, bound: Option<std::net::SocketAddr>) -> Self {
        InvisibleProxy {
            enabled: cfg.enabled,
            listen: cfg.listen.clone(),
            tls_port: crate::scalars::Port(cfg.tls_port as i64),
            http_port: crate::scalars::Port(cfg.http_port as i64),
            bound_address: bound.map(|a| a.to_string()),
        }
    }
}

#[derive(InputObject)]
pub struct SetInvisibleProxyInput {
    pub enabled: bool,
    pub listen: String,
    #[graphql(name = "tlsPort")]
    pub tls_port: crate::scalars::Port,
    #[graphql(name = "httpPort")]
    pub http_port: crate::scalars::Port,
}

impl From<SetInvisibleProxyInput> for InvisibleProxyConfig {
    fn from(i: SetInvisibleProxyInput) -> Self {
        InvisibleProxyConfig {
            enabled: i.enabled,
            listen: i.listen,
            tls_port: i.tls_port.0.clamp(0, u16::MAX as i64) as u16,
            http_port: i.http_port.0.clamp(0, u16::MAX as i64) as u16,
        }
    }
}

#[derive(SimpleObject)]
pub struct SetInvisibleProxyPayload {
    pub invisible_proxy: Option<InvisibleProxy>,
}

// ---- OOB interaction client ----

use corvid_service::oob::{OobConfig, OobPayload};
use corvid_store::OobInteractionRow;

#[derive(SimpleObject)]
pub struct OobClientConfig {
    pub enabled: bool,
    pub domain: String,
    #[graphql(name = "publicIp")]
    pub public_ip: String,
    #[graphql(name = "dnsListen")]
    pub dns_listen: String,
    #[graphql(name = "httpListen")]
    pub http_listen: String,
    /// Whether the DNS/HTTP listeners are currently running.
    pub running: bool,
}

impl OobClientConfig {
    pub fn build(cfg: &OobConfig, running: bool) -> Self {
        OobClientConfig {
            enabled: cfg.enabled,
            domain: cfg.domain.clone(),
            public_ip: cfg.public_ip.clone(),
            dns_listen: cfg.dns_listen.clone(),
            http_listen: cfg.http_listen.clone(),
            running,
        }
    }
}

#[derive(InputObject)]
pub struct SetOobConfigInput {
    pub enabled: bool,
    pub domain: String,
    #[graphql(name = "publicIp")]
    pub public_ip: String,
    #[graphql(name = "dnsListen")]
    pub dns_listen: String,
    #[graphql(name = "httpListen")]
    pub http_listen: String,
}

impl From<SetOobConfigInput> for OobConfig {
    fn from(i: SetOobConfigInput) -> Self {
        OobConfig {
            enabled: i.enabled,
            domain: i.domain,
            public_ip: i.public_ip,
            dns_listen: i.dns_listen,
            http_listen: i.http_listen,
        }
    }
}

#[derive(SimpleObject)]
pub struct SetOobConfigPayload {
    pub config: Option<OobClientConfig>,
}

#[derive(SimpleObject)]
pub struct OobPayloadGql {
    pub id: String,
    pub payload: String,
}

impl From<OobPayload> for OobPayloadGql {
    fn from(p: OobPayload) -> Self {
        OobPayloadGql { id: p.id, payload: p.payload }
    }
}

#[derive(SimpleObject)]
pub struct GenerateOobPayloadPayload {
    pub payload: Option<OobPayloadGql>,
}

#[derive(SimpleObject)]
pub struct OobInteraction {
    pub id: ID,
    pub kind: String,
    pub correlation: String,
    pub hostname: String,
    #[graphql(name = "remoteAddress")]
    pub remote_address: String,
    pub detail: String,
    pub raw: String,
    #[graphql(name = "createdAt")]
    pub created_at: crate::scalars::DateTime,
}

impl OobInteraction {
    pub fn from_row(r: &OobInteractionRow) -> Self {
        OobInteraction {
            id: gid(r.id),
            kind: r.kind.clone(),
            correlation: r.correlation.clone(),
            hostname: r.hostname.clone(),
            remote_address: r.remote_addr.clone(),
            detail: r.detail.clone(),
            raw: r.raw.clone(),
            created_at: crate::scalars::DateTime(r.created_at.clone()),
        }
    }
}

#[derive(SimpleObject)]
pub struct ClearOobInteractionsPayload {
    pub removed: i32,
}

// ---- DNS overrides ----
use corvid_service::dns::{DnsOverrideConfig, DnsOverrideRule};

/// A DNS override: a matching host connects to `ip` instead of its real address.
#[derive(SimpleObject)]
pub struct DnsOverrideRuleGql {
    /// Exact host (e.g. `api.example.com`) or a wildcard (`*.example.com`).
    pub host: String,
    /// The address to connect to, as an IPv4/IPv6 literal.
    pub ip: String,
    pub enabled: bool,
}

#[derive(SimpleObject)]
pub struct DnsOverrides {
    pub rules: Vec<DnsOverrideRuleGql>,
}

impl DnsOverrides {
    pub fn build(cfg: &DnsOverrideConfig) -> Self {
        DnsOverrides {
            rules: cfg
                .rules
                .iter()
                .map(|r| DnsOverrideRuleGql { host: r.host.clone(), ip: r.ip.clone(), enabled: r.enabled })
                .collect(),
        }
    }
}

#[derive(InputObject)]
pub struct DnsOverrideRuleInput {
    pub host: String,
    pub ip: String,
    pub enabled: bool,
}

#[derive(InputObject)]
pub struct SetDnsOverridesInput {
    pub rules: Vec<DnsOverrideRuleInput>,
}

impl From<SetDnsOverridesInput> for DnsOverrideConfig {
    fn from(i: SetDnsOverridesInput) -> Self {
        DnsOverrideConfig {
            rules: i.rules.into_iter().map(|r| DnsOverrideRule { host: r.host, ip: r.ip, enabled: r.enabled }).collect(),
        }
    }
}

#[derive(SimpleObject)]
pub struct SetDnsOverridesPayload {
    pub dns_overrides: Option<DnsOverrides>,
}
