//! The embedded backend: proxy, storage and API on a tokio runtime thread.
//!
//! gpui runs its own executor, so work is spawned onto the tokio runtime and the
//! result is sent back over a oneshot channel, which any executor can await.

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use corvid_proxy::Event;
use corvid_server::{Config, Server};
use corvid_service::{Service, ServiceEvent};
use tokio::sync::{broadcast, oneshot};

pub struct Backend {
    rt: tokio::runtime::Handle,
    pub server: Server,
}

pub type BackendHandle = Arc<Backend>;

impl Backend {
    /// Start the runtime thread and the server; blocks until it is listening.
    pub fn start(listen: SocketAddr, data_path: PathBuf) -> Result<BackendHandle, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("oc-backend".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                        return;
                    }
                };
                let handle = rt.handle().clone();
                rt.block_on(async move {
                    let cfg = Config {
                        listen,
                        data_path,
                        require_auth: true,
                    };
                    match corvid_server::start(cfg).await {
                        Ok(server) => {
                            let _ = tx.send(Ok(Arc::new(Backend { rt: handle, server })));
                            std::future::pending::<()>().await;
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e.to_string()));
                        }
                    }
                });
            })
            .map_err(|e| e.to_string())?;
        rx.recv().map_err(|e| e.to_string())?
    }

    /// Run `fut` on the backend runtime; await the returned future from gpui.
    pub fn call<F, T>(&self, fut: F) -> impl Future<Output = Result<T, String>> + 'static
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let _ = tx.send(fut.await);
        });
        async move {
            rx.await
                .map_err(|_| "backend task was cancelled".to_string())
        }
    }

    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.server.proxy.subscribe()
    }

    /// Service-layer event stream (scopes, replay, intercept, findings, ...).
    pub fn service_events(&self) -> broadcast::Receiver<ServiceEvent> {
        self.server.service.subscribe()
    }

    /// The shared domain service.
    pub fn service(&self) -> Arc<Service> {
        self.server.service.clone()
    }

    pub fn listen(&self) -> SocketAddr {
        self.server.local_addr
    }
}
