//! Invisible (transparent) proxying: a second proxy listener that MITMs direct
//! connections, deriving the target from the TLS SNI or the `Host` header rather
//! than from a `CONNECT`. The config is app-global and persisted; it is applied
//! on change and at startup, mirroring [`crate::upstream`].

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

use crate::{Error, Result, Service, ServiceEvent};

const KEY: &str = "invisible_proxy";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InvisibleProxyConfig {
    pub enabled: bool,
    /// Address the invisible-proxy listener binds to, as `ip:port`.
    pub listen: String,
    /// Upstream port used for intercepted TLS connections (SNI gives the host).
    pub tls_port: u16,
    /// Upstream port used for intercepted plaintext connections.
    pub http_port: u16,
}

impl Default for InvisibleProxyConfig {
    fn default() -> Self {
        InvisibleProxyConfig {
            enabled: false,
            listen: "127.0.0.1:8081".to_string(),
            tls_port: 443,
            http_port: 80,
        }
    }
}

impl InvisibleProxyConfig {
    fn parse_listen(&self) -> Result<SocketAddr> {
        self.listen
            .parse()
            .map_err(|e| Error::Invalid(format!("invalid listen address {:?}: {e}", self.listen)))
    }
}

impl Service {
    /// The stored invisible-proxy configuration (default: disabled).
    pub async fn invisible_proxy_config(&self) -> Result<InvisibleProxyConfig> {
        Ok(self.workspace.kv_json(KEY).await?.unwrap_or_default())
    }

    /// Persist a new configuration, apply it, and notify front ends.
    pub async fn set_invisible_proxy_config(
        &self,
        cfg: InvisibleProxyConfig,
    ) -> Result<InvisibleProxyConfig> {
        cfg.parse_listen()?; // reject a bad address before storing
        self.workspace.kv_set_json(KEY, &cfg).await?;
        self.apply_invisible_proxy().await?;
        self.emit(ServiceEvent::TransparentProxyChanged);
        Ok(cfg)
    }

    /// Start or stop the invisible-proxy listener to match the stored config.
    pub async fn apply_invisible_proxy(&self) -> Result<()> {
        let cfg = self.invisible_proxy_config().await?;
        if cfg.enabled {
            let listen = cfg.parse_listen()?;
            self.proxy
                .start_transparent(corvid_proxy::TransparentConfig {
                    listen,
                    tls_port: cfg.tls_port,
                    http_port: cfg.http_port,
                })
                .await
                .map_err(|e| {
                    Error::Invalid(format!(
                        "cannot start invisible proxy on {}: {e}",
                        cfg.listen
                    ))
                })?;
        } else {
            self.proxy.stop_transparent();
        }
        Ok(())
    }

    /// The address the invisible-proxy listener is actually bound to, if running.
    pub fn invisible_proxy_running(&self) -> Option<SocketAddr> {
        self.proxy.transparent_config().map(|c| c.listen)
    }
}
