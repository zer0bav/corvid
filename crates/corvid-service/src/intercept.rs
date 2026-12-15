//! Intercept: hold requests/responses until the user forwards (optionally edited) or drops them.

use std::sync::Mutex;

use chrono::{DateTime, Utc};
use corvid_proxy::Target;
use corvid_store::Project;
use tokio::sync::oneshot;

use crate::{InterceptOptions, Result, Service, ServiceEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Request,
    Response,
    /// A complete WebSocket message (see [`Pending::ws`]).
    StreamWs,
}

/// Where a held WebSocket message belongs.
#[derive(Debug, Clone)]
pub struct WsHeld {
    pub stream_id: i64,
    pub direction: corvid_proxy::ws::Direction,
    /// 0x1 text, 0x2 binary.
    pub opcode: u8,
}

#[derive(Debug, Clone)]
pub struct Pending {
    pub id: u64,
    pub kind: Kind,
    pub target: Target,
    /// The held message.
    pub raw: Vec<u8>,
    /// For responses: the request it answers.
    pub request_raw: Option<Vec<u8>>,
    pub request_id: Option<i64>,
    /// Set for [`Kind::StreamWs`].
    pub ws: Option<WsHeld>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug)]
pub enum Decision {
    /// Forward, optionally with replacement bytes.
    Forward(Option<Vec<u8>>),
    Drop,
}

type Waiting = (u64, Vec<(Pending, Option<oneshot::Sender<Decision>>)>);

#[derive(Default)]
pub struct Queue {
    inner: Mutex<Waiting>,
    /// Serialises read-modify-writes of the intercept options.
    options_lock: tokio::sync::Mutex<()>,
}

impl Queue {
    pub fn push(&self, mut p: Pending) -> (u64, oneshot::Receiver<Decision>) {
        let (tx, rx) = oneshot::channel();
        let mut g = self.inner.lock().expect("intercept lock");
        g.0 += 1;
        p.id = g.0;
        let id = p.id;
        g.1.push((p, Some(tx)));
        (id, rx)
    }

    pub fn list(&self) -> Vec<Pending> {
        self.inner
            .lock()
            .expect("intercept lock")
            .1
            .iter()
            .map(|(p, _)| p.clone())
            .collect()
    }

    pub fn get(&self, id: u64) -> Option<Pending> {
        self.inner
            .lock()
            .expect("intercept lock")
            .1
            .iter()
            .find(|(p, _)| p.id == id)
            .map(|(p, _)| p.clone())
    }

    /// Resolve one message. Returns false when the id is unknown.
    pub fn resolve(&self, id: u64, d: Decision) -> bool {
        let mut g = self.inner.lock().expect("intercept lock");
        let Some(pos) = g.1.iter().position(|(p, _)| p.id == id) else {
            return false;
        };
        let (_, tx) = g.1.remove(pos);
        if let Some(tx) = tx {
            let _ = tx.send(d);
        }
        true
    }

    /// Forward everything unchanged (when intercept is paused or the project changes).
    pub fn forward_all(&self) {
        let mut g = self.inner.lock().expect("intercept lock");
        for (_, tx) in g.1.drain(..) {
            if let Some(tx) = tx {
                let _ = tx.send(Decision::Forward(None));
            }
        }
    }

    /// Drop entries whose waiting connection went away.
    pub fn prune(&self) {
        self.inner
            .lock()
            .expect("intercept lock")
            .1
            .retain(|(_, tx)| tx.as_ref().is_some_and(|t| !t.is_closed()));
    }

    pub fn len(&self) -> usize {
        self.inner.lock().expect("intercept lock").1.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

const OPTIONS: &str = "intercept.options";
const STATUS: &str = "intercept.status";

impl Service {
    pub(crate) async fn intercept_options_of(&self, p: &Project) -> Result<InterceptOptions> {
        Ok(p.kv_json(OPTIONS).await?.unwrap_or(InterceptOptions {
            request_enabled: true,
            ..Default::default()
        }))
    }

    pub async fn intercept_options(&self) -> Result<InterceptOptions> {
        let p = self.project().await?;
        self.intercept_options_of(&p).await
    }

    pub async fn set_intercept_options(&self, o: InterceptOptions) -> Result<InterceptOptions> {
        let _guard = self.intercept.options_lock.lock().await;
        self.save_intercept_options(o).await
    }

    /// Change the intercept options with `f` and save them. Updates are serialised,
    /// so concurrent changes to different fields do not revert each other.
    pub async fn update_intercept_options(
        &self,
        f: impl FnOnce(&mut InterceptOptions) + Send,
    ) -> Result<InterceptOptions> {
        let _guard = self.intercept.options_lock.lock().await;
        let mut o = self.intercept_options().await?;
        f(&mut o);
        self.save_intercept_options(o).await
    }

    async fn save_intercept_options(&self, o: InterceptOptions) -> Result<InterceptOptions> {
        for f in [&o.request_filter, &o.response_filter]
            .into_iter()
            .flatten()
        {
            corvid_httpql::parse(f)?;
        }
        self.project().await?.kv_set_json(OPTIONS, &o).await?;
        self.invalidate();
        self.emit(ServiceEvent::InterceptOptionsChanged);
        Ok(o)
    }

    /// `true` when messages are being held.
    pub async fn intercept_running(&self) -> Result<bool> {
        Ok(self.snapshot().await?.intercept_running)
    }

    pub async fn set_intercept_running(&self, running: bool) -> Result<()> {
        self.project()
            .await?
            .kv_set(STATUS, Some(if running { "RUNNING" } else { "PAUSED" }))
            .await?;
        // Invalidate before releasing the queue: a message being held concurrently
        // re-checks the (fresh) status after queuing and releases itself if paused.
        self.invalidate();
        if !running {
            self.intercept.forward_all();
            self.emit(ServiceEvent::InterceptQueueChanged);
        }
        self.emit(ServiceEvent::InterceptOptionsChanged);
        Ok(())
    }

    pub fn forward_intercept(
        &self,
        id: u64,
        raw: Option<Vec<u8>>,
        update_content_length: bool,
    ) -> bool {
        // Content-Length only means something for HTTP messages.
        let http = self
            .intercept
            .get(id)
            .is_some_and(|p| p.kind != Kind::StreamWs);
        let raw = raw.map(|r| {
            if update_content_length && http {
                corvid_core::http::fix_content_length(&r)
            } else {
                r
            }
        });
        let ok = self.intercept.resolve(id, Decision::Forward(raw));
        self.emit(ServiceEvent::InterceptQueueChanged);
        ok
    }

    pub fn drop_intercept(&self, id: u64) -> bool {
        let ok = self.intercept.resolve(id, Decision::Drop);
        self.emit(ServiceEvent::InterceptQueueChanged);
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn queue() {
        let q = Queue::default();
        let p = Pending {
            id: 0,
            kind: Kind::Request,
            target: Target {
                host: "h".into(),
                port: 80,
                tls: false,
            },
            raw: b"GET / HTTP/1.1\r\n\r\n".to_vec(),
            request_raw: None,
            request_id: None,
            ws: None,
            created_at: Utc::now(),
        };
        let (a, ra) = q.push(p.clone());
        let (b, rb) = q.push(p);
        assert_eq!((a, b, q.len()), (1, 2, 2));
        assert!(q.resolve(a, Decision::Forward(Some(b"x".to_vec()))));
        assert!(matches!(ra.await.unwrap(), Decision::Forward(Some(_))));
        q.forward_all();
        assert!(matches!(rb.await.unwrap(), Decision::Forward(None)));
        assert!(q.is_empty());
        assert!(!q.resolve(a, Decision::Drop));
    }
}
