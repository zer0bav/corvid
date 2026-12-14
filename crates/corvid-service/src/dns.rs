//! DNS overrides: pin outbound connections for chosen hosts to specific addresses
//! (like curl's `--resolve` / an `/etc/hosts` entry), without changing the TLS SNI
//! or `Host` header. The config is app-global and persisted; it is applied on change
//! and at startup, mirroring [`crate::transparent`] and [`crate::upstream`].

use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::{Error, Result, Service, ServiceEvent};

const KEY: &str = "dns_overrides";

/// One override rule: a matching host resolves to `ip` instead of its real address.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DnsOverrideRule {
    /// Exact host (e.g. `api.example.com`) or a wildcard (`*.example.com`).
    pub host: String,
    /// The address to connect to, as an IPv4 or IPv6 literal.
    pub ip: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DnsOverrideConfig {
    pub rules: Vec<DnsOverrideRule>,
}

impl DnsOverrideConfig {
    /// Validate and lower to the proxy's rule type, keeping only enabled, well-formed rules.
    fn compile(&self) -> Result<Vec<corvid_proxy::DnsRule>> {
        let mut out = Vec::new();
        for r in &self.rules {
            if !r.enabled {
                continue;
            }
            let host = r.host.trim();
            if host.is_empty() {
                return Err(Error::Invalid("DNS override host is empty".into()));
            }
            let ip: IpAddr = r.ip.trim().parse().map_err(|_| {
                Error::Invalid(format!(
                    "DNS override for {host:?} has an invalid IP address: {:?}",
                    r.ip
                ))
            })?;
            out.push(corvid_proxy::DnsRule::new(host, ip));
        }
        Ok(out)
    }
}

impl Service {
    /// The stored DNS overrides (default: none).
    pub async fn dns_overrides(&self) -> Result<DnsOverrideConfig> {
        Ok(self.workspace.kv_json(KEY).await?.unwrap_or_default())
    }

    /// Persist a new set of overrides, apply them, and notify front ends.
    pub async fn set_dns_overrides(&self, cfg: DnsOverrideConfig) -> Result<DnsOverrideConfig> {
        cfg.compile()?; // reject bad IPs/empty hosts before storing
        self.workspace.kv_set_json(KEY, &cfg).await?;
        self.apply_dns_overrides().await?;
        self.emit(ServiceEvent::DnsOverridesChanged);
        Ok(cfg)
    }

    /// Push the stored overrides into the proxy's connect path.
    pub async fn apply_dns_overrides(&self) -> Result<()> {
        let rules = self.dns_overrides().await?.compile()?;
        corvid_proxy::set_dns_overrides(rules);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_filters_and_validates() {
        let cfg = DnsOverrideConfig {
            rules: vec![
                DnsOverrideRule {
                    host: "a.test".into(),
                    ip: "127.0.0.1".into(),
                    enabled: true,
                },
                DnsOverrideRule {
                    host: "b.test".into(),
                    ip: "10.0.0.1".into(),
                    enabled: false,
                },
            ],
        };
        let out = cfg.compile().unwrap();
        assert_eq!(out.len(), 1); // the disabled rule is dropped
        assert_eq!(out[0].pattern, "a.test");
    }

    #[test]
    fn compile_rejects_bad_ip() {
        let cfg = DnsOverrideConfig {
            rules: vec![DnsOverrideRule {
                host: "a.test".into(),
                ip: "not-an-ip".into(),
                enabled: true,
            }],
        };
        assert!(cfg.compile().is_err());
    }

    #[test]
    fn compile_rejects_empty_host() {
        let cfg = DnsOverrideConfig {
            rules: vec![DnsOverrideRule {
                host: "   ".into(),
                ip: "127.0.0.1".into(),
                enabled: true,
            }],
        };
        assert!(cfg.compile().is_err());
    }
}
