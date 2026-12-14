//! WebSocket stream recording: bridges the proxy's synchronous [`ws::Sink`]
//! callback onto the async store, and emits [`ServiceEvent`]s.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use chrono::Utc;
use corvid_core::Source;
use corvid_httpql::sql::format_date;
use corvid_proxy::{ws, Target};
use corvid_store::{NewStream, NewStreamMessage, Project};
use tokio::sync::mpsc;

use crate::hooks::Parts;
use crate::intercept::{Decision, Kind, Pending, WsHeld};
use crate::{Error, Result, Service, ServiceEvent};
use futures::future::BoxFuture;

/// Injection senders for streams whose relay is still running, keyed by stream
/// id. The project is kept (weakly) so ids from another project never match.
#[derive(Default)]
pub(crate) struct LiveStreams(Mutex<HashMap<i64, LiveEntry>>);

type LiveEntry = (Weak<Project>, mpsc::UnboundedSender<ws::Injection>);

impl LiveStreams {
    fn insert(
        &self,
        project: &Arc<Project>,
        stream_id: i64,
        tx: mpsc::UnboundedSender<ws::Injection>,
    ) {
        self.0
            .lock()
            .unwrap()
            .insert(stream_id, (Arc::downgrade(project), tx));
    }

    fn remove(&self, stream_id: i64) {
        self.0.lock().unwrap().remove(&stream_id);
    }

    fn get(
        &self,
        project: &Arc<Project>,
        stream_id: i64,
    ) -> Option<mpsc::UnboundedSender<ws::Injection>> {
        let map = self.0.lock().unwrap();
        let (p, tx) = map.get(&stream_id)?;
        let same = p.upgrade().is_some_and(|p| Arc::ptr_eq(&p, project));
        (same && !tx.is_closed()).then(|| tx.clone())
    }

    fn contains(&self, project: &Arc<Project>, stream_id: i64) -> bool {
        self.get(project, stream_id).is_some()
    }

    fn ids(&self, project: &Arc<Project>) -> Vec<i64> {
        let map = self.0.lock().unwrap();
        map.iter()
            .filter(|(_, (p, tx))| {
                !tx.is_closed() && p.upgrade().is_some_and(|p| Arc::ptr_eq(&p, project))
            })
            .map(|(id, _)| *id)
            .collect()
    }
}

/// The sink handed to the proxy relay. `record` is called synchronously on the
/// relay's hot path, so it only forwards to the drain task over a channel.
/// The channel is bounded: when the store falls behind a flood of frames, further
/// messages are relayed but not recorded (and counted), instead of queuing without limit.
struct StreamSink {
    tx: mpsc::Sender<(ws::Direction, ws::Message)>,
    stream_id: i64,
    dropped: std::sync::atomic::AtomicU64,
}

/// Messages buffered between the relay and the store, per stream.
const RECORD_QUEUE: usize = 4096;

impl ws::Sink for StreamSink {
    fn record(&self, dir: ws::Direction, msg: ws::Message) {
        if let Err(mpsc::error::TrySendError::Full(_)) = self.tx.try_send((dir, msg)) {
            let n = self
                .dropped
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1;
            if n.is_power_of_two() {
                tracing::warn!(
                    stream_id = self.stream_id,
                    dropped = n,
                    "websocket recording queue full; messages relayed but not recorded"
                );
            }
        }
    }
}

/// Holds WebSocket messages in the intercept queue while intercept is running
/// with WebSocket interception enabled (and the stream is in the intercept scope).
struct StreamInterceptor {
    svc: Weak<Service>,
    stream_id: i64,
    target: Target,
    path: String,
}

impl ws::Interceptor for StreamInterceptor {
    fn intercept(
        &self,
        dir: ws::Direction,
        opcode: u8,
        payload: Vec<u8>,
    ) -> BoxFuture<'static, ws::Verdict> {
        let svc = self.svc.clone();
        let (stream_id, target, path) = (self.stream_id, self.target.clone(), self.path.clone());
        Box::pin(async move {
            let Some(svc) = svc.upgrade() else {
                return ws::Verdict::Forward(None);
            };
            let Ok(snap) = svc.snapshot().await else {
                return ws::Verdict::Forward(None);
            };
            if !snap.intercept_running || !snap.intercept.ws_enabled {
                return ws::Verdict::Forward(None);
            }
            if let Some(sc) = snap.intercept.scope_id.and_then(|id| snap.scopes.get(&id)) {
                if !crate::scope::matches(sc, &target.host, &path) {
                    return ws::Verdict::Forward(None);
                }
            }
            let p = Pending {
                id: 0,
                kind: Kind::StreamWs,
                target,
                raw: payload,
                request_raw: None,
                request_id: None,
                ws: Some(WsHeld {
                    stream_id,
                    direction: dir,
                    opcode,
                }),
                created_at: Utc::now(),
            };
            match svc.hold(p).await {
                Decision::Drop => ws::Verdict::Drop,
                Decision::Forward(edit) => ws::Verdict::Forward(edit),
            }
        })
    }
}

/// Map a data opcode (text/binary) to the stored `format` string.
fn format_of(opcode: u8) -> &'static str {
    match opcode {
        0x1 => "TEXT",
        0x2 => "BINARY",
        0x8 => "CLOSE",
        0x9 => "PING",
        0xA => "PONG",
        _ => "BINARY",
    }
}

impl Service {
    /// Open a stream record for a successful WebSocket handshake and return a
    /// sink that records its frames. `None` means "relay without recording".
    pub async fn open_ws_stream(
        self: &Arc<Self>,
        target: &Target,
        request_id: Option<i64>,
        request: &[u8],
    ) -> Option<ws::Session> {
        let project = self.project().await.ok()?;
        let parts = Parts::of(request);
        let path = if parts.query.is_empty() {
            parts.path.clone()
        } else {
            format!("{}?{}", parts.path, parts.query)
        };
        let stream_id = project
            .insert_stream(&NewStream {
                host: target.host.clone(),
                port: target.port as i64,
                is_tls: target.tls,
                path,
                source: Source::Intercept.as_str().to_string(),
                request_id,
                created_at: format_date(&Utc::now()),
            })
            .await
            .ok()?;
        // Register the injection channel before announcing the stream, so a
        // listener reloading on the event already sees it as live.
        let (inject_tx, inject_rx) = mpsc::unbounded_channel();
        self.ws_live.insert(&project, stream_id, inject_tx);
        self.emit(ServiceEvent::WsStreamsChanged);

        let (tx, mut rx) = mpsc::channel::<(ws::Direction, ws::Message)>(RECORD_QUEUE);
        let weak: Weak<Service> = Arc::downgrade(self);
        let weak_icp = weak.clone();
        let drain_project = project.clone();
        tokio::spawn(async move {
            while let Some((dir, msg)) = rx.recv().await {
                let row = NewStreamMessage {
                    stream_id,
                    direction: dir.as_str().to_string(),
                    format: format_of(msg.opcode).to_string(),
                    raw: msg.payload,
                    edited: msg.edited,
                    created_at: format_date(&Utc::now()),
                };
                match drain_project.insert_stream_message(&row).await {
                    Ok(message_id) => {
                        if let Some(svc) = weak.upgrade() {
                            svc.emit(ServiceEvent::WsMessage {
                                stream_id,
                                message_id,
                            });
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "failed to store ws message"),
                }
            }
            // The channel closed: both relay directions ended. Mark the stream closed.
            if let Some(svc) = weak.upgrade() {
                svc.ws_live.remove(stream_id);
            }
            let _ = drain_project
                .close_stream(stream_id, &format_date(&Utc::now()))
                .await;
            if let Some(svc) = weak.upgrade() {
                svc.emit(ServiceEvent::WsStreamsChanged);
            }
        });

        let interceptor = StreamInterceptor {
            svc: weak_icp,
            stream_id,
            target: target.clone(),
            path: parts.path.clone(),
        };
        Some(ws::Session {
            sink: Arc::new(StreamSink {
                tx,
                stream_id,
                dropped: Default::default(),
            }),
            inject: Some(inject_rx),
            interceptor: Some(Arc::new(interceptor)),
        })
    }

    /// Is this stream's relay still running (so messages can be injected)?
    pub async fn ws_stream_is_live(&self, stream_id: i64) -> bool {
        match self.project().await {
            Ok(p) => self.ws_live.contains(&p, stream_id),
            Err(_) => false,
        }
    }

    /// Ids of the current project's streams whose relay is still running.
    pub async fn live_ws_stream_ids(&self) -> Vec<i64> {
        match self.project().await {
            Ok(p) => self.ws_live.ids(&p),
            Err(_) => Vec::new(),
        }
    }

    /// Inject a message into a live WebSocket stream. `to_server` picks the
    /// direction; client→server frames are masked by the relay. The message is
    /// recorded in the stream like any relayed one.
    pub async fn replay_ws_message(
        &self,
        stream_id: i64,
        to_server: bool,
        text: bool,
        payload: Vec<u8>,
    ) -> Result<()> {
        let project = self.project().await?;
        let tx = self
            .ws_live
            .get(&project, stream_id)
            .ok_or_else(|| Error::Invalid(format!("websocket stream {stream_id} is not open")))?;
        let direction = if to_server {
            ws::Direction::ClientToServer
        } else {
            ws::Direction::ServerToClient
        };
        tx.send(ws::Injection {
            direction,
            opcode: if text { 0x1 } else { 0x2 },
            payload,
        })
        .map_err(|_| Error::Invalid(format!("websocket stream {stream_id} is not open")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use corvid_proxy::ws::Sink;

    #[test]
    fn recording_queue_is_bounded() {
        let (tx, mut rx) = mpsc::channel(RECORD_QUEUE);
        let sink = StreamSink {
            tx,
            stream_id: 1,
            dropped: Default::default(),
        };
        for _ in 0..RECORD_QUEUE + 10 {
            sink.record(
                ws::Direction::ClientToServer,
                ws::Message {
                    opcode: 1,
                    payload: b"x".to_vec(),
                    edited: false,
                },
            );
        }
        assert_eq!(sink.dropped.load(std::sync::atomic::Ordering::Relaxed), 10);
        let mut n = 0;
        while rx.try_recv().is_ok() {
            n += 1;
        }
        assert_eq!(n, RECORD_QUEUE);
    }
}
