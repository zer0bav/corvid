//! Starts the Corvid backend (storage, CA, proxy, API) on a listener.
//! Used by the headless CLI and embedded by the desktop app.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use corvid_api::{ApiOptions, ApiState};
use corvid_proxy::{CertificateAuthority, Proxy};
use corvid_service::Service;
use corvid_store::Workspace;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub struct Config {
    pub listen: SocketAddr,
    pub data_path: PathBuf,
    pub require_auth: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Store(#[from] corvid_store::Error),
    #[error(transparent)]
    Proxy(#[from] corvid_proxy::Error),
    #[error("cannot listen on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        source: std::io::Error,
    },
}

/// A running backend. Dropping it does not stop the server task.
pub struct Server {
    pub workspace: Arc<Workspace>,
    pub proxy: Arc<Proxy>,
    pub service: Arc<Service>,
    pub api: Arc<ApiState>,
    pub local_addr: SocketAddr,
    pub data_path: PathBuf,
}

pub fn default_data_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    let path = base.join("corvid");
    // The project used to be called open-caid: carry its data (projects, CA) over once.
    let legacy = base.join("open-caid");
    if !path.exists() && legacy.is_dir() {
        if let Err(e) = std::fs::rename(&legacy, &path) {
            tracing::warn!(
                "could not move {} to {}: {e}",
                legacy.display(),
                path.display()
            );
            return legacy;
        }
    }
    path
}

/// Open storage and the CA without listening (e.g. for `--dump-schema`).
pub async fn prepare(
    cfg: &Config,
) -> Result<(Arc<Workspace>, Arc<Proxy>, Arc<Service>, Arc<ApiState>), Error> {
    let workspace = Arc::new(Workspace::open(&cfg.data_path).await?);
    workspace.restore_or_default().await?;
    let ca = Arc::new(CertificateAuthority::load_or_create(
        &cfg.data_path.join("ca"),
    )?);
    let proxy = Proxy::new(workspace.clone(), ca);
    let service = Service::new(workspace.clone(), proxy.clone());
    service.apply_upstream_proxy().await.ok(); // install any enabled upstream proxy at startup
    service.apply_invisible_proxy().await.ok(); // start the invisible-proxy listener if enabled
    service.apply_oob().await.ok(); // start the OOB interaction listeners if enabled
    service.apply_dns_overrides().await.ok(); // install any DNS overrides at startup
    let api = Arc::new(ApiState {
        workspace: workspace.clone(),
        proxy: proxy.clone(),
        service: service.clone(),
        version: VERSION.into(),
    });
    Ok((workspace, proxy, service, api))
}

/// Bind and spawn the proxy + API on the current tokio runtime.
pub async fn start(cfg: Config) -> Result<Server, Error> {
    let (workspace, proxy, service, api) = prepare(&cfg).await?;
    let listener = tokio::net::TcpListener::bind(cfg.listen)
        .await
        .map_err(|source| Error::Bind {
            addr: cfg.listen,
            source,
        })?;
    let local_addr = listener.local_addr().map_err(|source| Error::Bind {
        addr: cfg.listen,
        source,
    })?;
    let router = corvid_api::router(
        api.clone(),
        ApiOptions {
            require_auth: cfg.require_auth,
        },
    );
    let p = proxy.clone();
    tokio::spawn(async move {
        if let Err(e) = p
            .serve(listener, Some(corvid_api::api_handler(router)))
            .await
        {
            tracing::error!(error = %e, "proxy listener stopped");
        }
    });
    tracing::info!(listen = %local_addr, data = %cfg.data_path.display(), "corvid backend ready");
    Ok(Server {
        workspace,
        proxy,
        service,
        api,
        local_addr,
        data_path: cfg.data_path,
    })
}
