//! Upstream proxies: manage the proxies and push the active route onto the proxy.
//!
//! Corvid applies a single active route globally: the lowest-`rank` enabled proxy.
//! `allowlist`/`denylist` are stored for fidelity with the upstream schema but are not
//! yet enforced per-target (routing is all-or-nothing for now).

use corvid_proxy::{ProxyKind, ProxyRoute};
use corvid_store::{NewUpstreamProxy, UpstreamProxyRow};

use crate::{Result, Service, ServiceEvent};

fn to_route(row: &UpstreamProxyRow) -> ProxyRoute {
    let kind = if row.kind == "socks5" {
        ProxyKind::Socks5
    } else {
        ProxyKind::Http
    };
    let auth = match (&row.auth_user, &row.auth_pass) {
        (Some(u), Some(p)) => Some((u.clone(), p.clone())),
        (Some(u), None) => Some((u.clone(), String::new())),
        _ => None,
    };
    ProxyRoute {
        kind,
        host: row.host.clone(),
        port: row.port as u16,
        auth,
    }
}

impl Service {
    pub async fn upstream_proxies(&self) -> Result<Vec<UpstreamProxyRow>> {
        Ok(self.workspace.upstream_proxies().await?)
    }

    pub async fn upstream_proxy(&self, id: i64) -> Result<Option<UpstreamProxyRow>> {
        Ok(self.workspace.upstream_proxy(id).await?)
    }

    pub async fn create_upstream_proxy(&self, p: NewUpstreamProxy) -> Result<UpstreamProxyRow> {
        let row = self.workspace.create_upstream_proxy(&p).await?;
        self.apply_upstream_proxy().await?;
        self.emit(ServiceEvent::UpstreamProxiesChanged);
        Ok(row)
    }

    pub async fn set_upstream_proxy_enabled(
        &self,
        id: i64,
        enabled: bool,
    ) -> Result<Option<UpstreamProxyRow>> {
        let row = self
            .workspace
            .set_upstream_proxy_enabled(id, enabled)
            .await?;
        if row.is_some() {
            self.apply_upstream_proxy().await?;
            self.emit(ServiceEvent::UpstreamProxiesChanged);
        }
        Ok(row)
    }

    pub async fn delete_upstream_proxy(&self, id: i64) -> Result<bool> {
        let removed = self.workspace.delete_upstream_proxy(id).await?;
        if removed {
            self.apply_upstream_proxy().await?;
            self.emit(ServiceEvent::UpstreamProxiesChanged);
        }
        Ok(removed)
    }

    /// Recompute the active route (lowest-rank enabled proxy) and install it on the proxy.
    pub async fn apply_upstream_proxy(&self) -> Result<()> {
        let proxies = self.workspace.upstream_proxies().await?;
        let active = proxies.iter().find(|p| p.enabled).map(to_route);
        self.proxy.set_upstream_proxy(active);
        Ok(())
    }
}
