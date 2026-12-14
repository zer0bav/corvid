//! Replay: collections of sessions, each a list of sent entries plus an editable draft.
//! Also hosts [`Service::send_raw`], the single path used to send a request from
//! Replay, Automate and the scanner.

use std::sync::Mutex;
use std::time::Instant;

use chrono::{DateTime, Utc};
use corvid_core::{http, Alteration, NewRequest, NewResponse, Source};
use corvid_proxy::{Event, Target, Upstream};
use corvid_store::Stored;

use crate::{
    now_ms, Connection, Error, ReplayCollection, ReplayDraft, ReplayEntry, ReplaySession,
    ReplaySettings, Result, Service, ServiceEvent,
};

/// Outcome of sending one request.
#[derive(Debug, Clone, Default)]
pub struct Sent {
    pub request_id: Option<i64>,
    pub raw: Vec<u8>,
    pub response_id: Option<i64>,
    pub status: Option<u16>,
    pub response: Option<Vec<u8>>,
    pub roundtrip_ms: i64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskKind {
    Replay,
    Automate,
    Workflow,
}

#[derive(Debug, Clone)]
pub struct TaskInfo {
    pub id: i64,
    pub kind: TaskKind,
    pub label: String,
    pub created_at: DateTime<Utc>,
    /// Replay entry or automate session id.
    pub subject: i64,
}

/// Running background tasks.
type TaskList = (i64, Vec<(TaskInfo, Option<tokio::task::AbortHandle>)>);

#[derive(Default)]
pub struct Tasks {
    inner: Mutex<TaskList>,
}

impl Tasks {
    pub fn start(&self, kind: TaskKind, label: String, subject: i64) -> TaskInfo {
        let mut g = self.inner.lock().expect("tasks lock");
        g.0 += 1;
        let t = TaskInfo {
            id: g.0,
            kind,
            label,
            created_at: Utc::now(),
            subject,
        };
        g.1.push((t.clone(), None));
        t
    }
    pub fn attach(&self, id: i64, h: tokio::task::AbortHandle) {
        if let Some(e) = self
            .inner
            .lock()
            .expect("tasks lock")
            .1
            .iter_mut()
            .find(|(t, _)| t.id == id)
        {
            e.1 = Some(h);
        }
    }
    pub fn finish(&self, id: i64) {
        self.inner
            .lock()
            .expect("tasks lock")
            .1
            .retain(|(t, _)| t.id != id);
    }
    pub fn cancel(&self, id: i64) -> bool {
        let mut g = self.inner.lock().expect("tasks lock");
        let Some(pos) = g.1.iter().position(|(t, _)| t.id == id) else {
            return false;
        };
        let (_, h) = g.1.remove(pos);
        if let Some(h) = h {
            h.abort();
        }
        true
    }
    pub fn list(&self) -> Vec<TaskInfo> {
        self.inner
            .lock()
            .expect("tasks lock")
            .1
            .iter()
            .map(|(t, _)| t.clone())
            .collect()
    }
}

/// Where a new replay session's request comes from.
#[derive(Debug, Clone)]
pub enum RequestSource {
    History(i64),
    Raw {
        raw: Vec<u8>,
        connection: Connection,
    },
    Empty,
}

pub fn default_request(host: &str) -> Vec<u8> {
    format!("GET / HTTP/1.1\r\nHost: {host}\r\nUser-Agent: corvid\r\nAccept: */*\r\n\r\n")
        .into_bytes()
}

impl Service {
    /// Send a raw request to a connection target, store it with `source`, and
    /// return what happened. Applies tamper rules for that source and
    /// substitutes `{{variables}}`.
    pub async fn send_raw(
        &self,
        conn: &Connection,
        raw: Vec<u8>,
        source: Source,
        settings: &ReplaySettings,
    ) -> Result<Sent> {
        let project = self.project().await?;
        let target = Target {
            host: conn.host.clone(),
            port: conn.port,
            tls: conn.is_tls,
        };
        let mut raw = self.substitute(&raw).await?;
        if settings.update_content_length {
            raw = http::fix_content_length(&raw);
        }
        if settings.connection_close {
            raw = http::set_header(&raw, "Connection", "close");
        }
        let snap = self.snapshot().await?;
        let mut alteration = Alteration::None;
        if let Some(t) = Self::apply_tamper(&snap, source, &target, &raw, None) {
            raw = t;
            alteration = Alteration::Tamper;
        }
        let head = http::parse_head(&raw)
            .ok_or_else(|| Error::Invalid("the request has no request line".into()))?;
        let method = head.method().to_string();
        let (path, query) = corvid_core::split_target(head.target());
        let request_id = project
            .insert_request(&NewRequest {
                host: conn.host.clone(),
                port: conn.port,
                is_tls: conn.is_tls,
                method: method.clone(),
                path,
                query,
                raw: raw.clone(),
                source,
                alteration,
                created_at: Utc::now(),
            })
            .await?;
        let _ = self.proxy.events().send(Event::RequestCreated {
            project_id: project.id.clone(),
            request_id,
        });

        let mut up = Upstream::with_route(target.clone(), self.proxy.upstream_proxy());
        up.sni = conn.sni.clone();
        let started = Instant::now();
        let res = up.send(&method, &raw).await;
        let roundtrip_ms = started.elapsed().as_millis() as i64;
        let mut sent = Sent {
            request_id: Some(request_id),
            raw,
            roundtrip_ms,
            ..Default::default()
        };
        match res {
            Ok(resp) => {
                let mut body = resp.raw.to_vec();
                let mut alt = Alteration::None;
                if let Some(t) = Self::apply_tamper(&snap, source, &target, &sent.raw, Some(&body))
                {
                    body = t;
                    alt = Alteration::Tamper;
                }
                let status = http::parse_head(&body)
                    .map(|h| h.status())
                    .unwrap_or(resp.status);
                let response_id = project
                    .insert_response(
                        request_id,
                        &NewResponse {
                            status_code: status,
                            raw: body.clone(),
                            roundtrip_ms,
                            alteration: alt,
                            created_at: Utc::now(),
                        },
                    )
                    .await?;
                let _ = self.proxy.events().send(Event::ResponseCreated {
                    project_id: project.id.clone(),
                    request_id,
                    response_id,
                });
                sent.response_id = Some(response_id);
                sent.status = Some(status);
                sent.response = Some(body);
            }
            Err(e) => sent.error = Some(e.to_string()),
        }
        Ok(sent)
    }

    // ---- collections -------------------------------------------------------------------------

    pub async fn replay_collections(&self) -> Result<Vec<Stored<ReplayCollection>>> {
        let p = self.project().await?;
        let mut c = p.docs::<ReplayCollection>().await?;
        if c.is_empty() {
            c.push(
                p.insert_doc(&ReplayCollection {
                    name: "Default".into(),
                })
                .await?,
            );
        }
        Ok(c)
    }

    pub async fn create_replay_collection(&self, name: &str) -> Result<Stored<ReplayCollection>> {
        let c = self
            .project()
            .await?
            .insert_doc(&ReplayCollection { name: name.into() })
            .await?;
        self.emit(ServiceEvent::ReplayChanged);
        Ok(c)
    }

    pub async fn rename_replay_collection(
        &self,
        id: i64,
        name: &str,
    ) -> Result<Stored<ReplayCollection>> {
        let c = self
            .project()
            .await?
            .update_doc(id, &ReplayCollection { name: name.into() })
            .await
            .map_err(|_| Error::UnknownId(id.to_string()))?;
        self.emit(ServiceEvent::ReplayChanged);
        Ok(c)
    }

    pub async fn delete_replay_collection(&self, id: i64) -> Result<bool> {
        let p = self.project().await?;
        let ids: Vec<i64> = p
            .docs::<ReplaySession>()
            .await?
            .into_iter()
            .filter(|s| s.collection_id == id)
            .map(|s| s.id)
            .collect();
        self.delete_replay_sessions(&ids).await?;
        let ok = p.delete_doc::<ReplayCollection>(id).await?;
        self.emit(ServiceEvent::ReplayChanged);
        Ok(ok)
    }

    // ---- sessions ----------------------------------------------------------------------------

    pub async fn replay_sessions(&self) -> Result<Vec<Stored<ReplaySession>>> {
        Ok(self.project().await?.docs().await?)
    }

    pub async fn replay_session(&self, id: i64) -> Result<Option<Stored<ReplaySession>>> {
        Ok(self.project().await?.doc(id).await?)
    }

    pub async fn create_replay_session(
        &self,
        source: RequestSource,
        collection_id: Option<i64>,
        settings: Option<ReplaySettings>,
    ) -> Result<Stored<ReplaySession>> {
        let p = self.project().await?;
        let cols = self.replay_collections().await?;
        let collection_id = match collection_id {
            Some(id) if cols.iter().any(|c| c.id == id) => id,
            Some(id) => return Err(Error::UnknownId(id.to_string())),
            None => cols[0].id,
        };
        let (raw, connection, request_id) = match source {
            RequestSource::History(id) => {
                let r = p
                    .request(id)
                    .await?
                    .ok_or_else(|| Error::UnknownId(id.to_string()))?;
                let raw = p.raw(r.raw_id).await?;
                (
                    raw,
                    Connection {
                        host: r.host,
                        port: r.port as u16,
                        is_tls: r.is_tls,
                        sni: None,
                    },
                    Some(id),
                )
            }
            RequestSource::Raw { raw, connection } => (raw, connection, None),
            RequestSource::Empty => (
                default_request("example.com"),
                Connection {
                    host: "example.com".into(),
                    port: 443,
                    is_tls: true,
                    sni: None,
                },
                None,
            ),
        };
        let n = p.docs::<ReplaySession>().await?.len() + 1;
        let name = session_name(&raw, n);
        let mut session = p
            .insert_doc(&ReplaySession {
                name,
                collection_id,
                active_entry: None,
                settings: settings.unwrap_or_default(),
            })
            .await?;
        let entry = p
            .insert_doc(&ReplayEntry {
                session_id: session.id,
                raw: raw.clone(),
                connection,
                request_id,
                error: None,
                created_at: now_ms(),
                draft: None,
            })
            .await?;
        session.data.active_entry = Some(entry.id);
        let session = p.update_doc(session.id, &session.data).await?;
        self.emit(ServiceEvent::ReplayChanged);
        Ok(session)
    }

    pub async fn rename_replay_session(
        &self,
        id: i64,
        name: &str,
    ) -> Result<Stored<ReplaySession>> {
        let p = self.project().await?;
        let mut s = p
            .doc::<ReplaySession>(id)
            .await?
            .ok_or_else(|| Error::UnknownId(id.to_string()))?
            .data;
        s.name = name.into();
        let out = p.update_doc(id, &s).await?;
        self.emit(ServiceEvent::ReplayChanged);
        Ok(out)
    }

    pub async fn update_replay_settings(
        &self,
        id: i64,
        settings: ReplaySettings,
    ) -> Result<Stored<ReplaySession>> {
        let p = self.project().await?;
        let mut s = p
            .doc::<ReplaySession>(id)
            .await?
            .ok_or_else(|| Error::UnknownId(id.to_string()))?
            .data;
        s.settings = settings;
        let out = p.update_doc(id, &s).await?;
        self.emit(ServiceEvent::ReplayChanged);
        Ok(out)
    }

    pub async fn move_replay_session(
        &self,
        id: i64,
        collection_id: i64,
    ) -> Result<Stored<ReplaySession>> {
        let p = self.project().await?;
        if p.doc::<ReplayCollection>(collection_id).await?.is_none() {
            return Err(Error::UnknownId(collection_id.to_string()));
        }
        let mut s = p
            .doc::<ReplaySession>(id)
            .await?
            .ok_or_else(|| Error::UnknownId(id.to_string()))?
            .data;
        s.collection_id = collection_id;
        let out = p.update_doc(id, &s).await?;
        self.emit(ServiceEvent::ReplayChanged);
        Ok(out)
    }

    pub async fn delete_replay_sessions(&self, ids: &[i64]) -> Result<Vec<i64>> {
        let p = self.project().await?;
        let entries = p.docs::<ReplayEntry>().await?;
        let mut deleted = Vec::new();
        for &id in ids {
            if p.delete_doc::<ReplaySession>(id).await? {
                deleted.push(id);
                for e in entries.iter().filter(|e| e.session_id == id) {
                    p.delete_doc::<ReplayEntry>(e.id).await?;
                }
            }
        }
        self.emit(ServiceEvent::ReplayChanged);
        Ok(deleted)
    }

    // ---- entries -----------------------------------------------------------------------------

    /// Entries of a session, oldest first.
    pub async fn replay_entries(&self, session_id: i64) -> Result<Vec<Stored<ReplayEntry>>> {
        Ok(self
            .project()
            .await?
            .docs::<ReplayEntry>()
            .await?
            .into_iter()
            .filter(|e| e.session_id == session_id)
            .collect())
    }

    pub async fn replay_entry(&self, id: i64) -> Result<Option<Stored<ReplayEntry>>> {
        Ok(self.project().await?.doc(id).await?)
    }

    pub async fn set_active_replay_entry(&self, session_id: i64, entry_id: i64) -> Result<()> {
        let p = self.project().await?;
        let mut s = p
            .doc::<ReplaySession>(session_id)
            .await?
            .ok_or_else(|| Error::UnknownId(session_id.to_string()))?
            .data;
        s.active_entry = Some(entry_id);
        p.update_doc(session_id, &s).await?;
        self.emit(ServiceEvent::ReplayChanged);
        Ok(())
    }

    pub async fn update_replay_draft(
        &self,
        entry_id: i64,
        raw: Vec<u8>,
        connection: Connection,
    ) -> Result<Stored<ReplayEntry>> {
        let p = self.project().await?;
        let mut e = p
            .doc::<ReplayEntry>(entry_id)
            .await?
            .ok_or_else(|| Error::UnknownId(entry_id.to_string()))?
            .data;
        e.draft = Some(ReplayDraft { raw, connection });
        Ok(p.update_doc(entry_id, &e).await?)
    }

    /// Send the session's active draft; the result becomes a new active entry.
    pub async fn send_replay(&self, session_id: i64) -> Result<Stored<ReplayEntry>> {
        let p = self.project().await?;
        let session = p
            .doc::<ReplaySession>(session_id)
            .await?
            .ok_or_else(|| Error::UnknownId(session_id.to_string()))?;
        let active = match session.active_entry {
            Some(id) => p.doc::<ReplayEntry>(id).await?,
            None => None,
        };
        let (raw, connection) = match &active {
            Some(e) => {
                let (r, c) = e.current();
                (r.to_vec(), c.clone())
            }
            None => (
                default_request("example.com"),
                Connection {
                    host: "example.com".into(),
                    port: 443,
                    is_tls: true,
                    sni: None,
                },
            ),
        };
        let task = self
            .tasks
            .start(TaskKind::Replay, session.name.clone(), session_id);
        self.emit(ServiceEvent::TasksChanged);
        let sent = self
            .send_raw(&connection, raw.clone(), Source::Replay, &session.settings)
            .await;
        self.tasks.finish(task.id);
        self.emit(ServiceEvent::TasksChanged);
        let sent = sent?;
        // The old entry keeps what it originally sent; clear its draft.
        if let Some(mut old) = active {
            old.data.draft = None;
            p.update_doc(old.id, &old.data).await?;
        }
        let entry = p
            .insert_doc(&ReplayEntry {
                session_id,
                raw: sent.raw.clone(),
                connection,
                request_id: sent.request_id,
                error: sent.error.clone(),
                created_at: now_ms(),
                draft: None,
            })
            .await?;
        let mut s = session.data;
        s.active_entry = Some(entry.id);
        p.update_doc(session_id, &s).await?;
        self.emit(ServiceEvent::ReplayEntryCreated {
            session_id,
            entry_id: entry.id,
        });
        self.emit(ServiceEvent::ReplayChanged);
        Ok(entry)
    }
}

/// Default session name: method and path, the path cut to 40 characters.
fn session_name(raw: &[u8], n: usize) -> String {
    match http::parse_head(raw) {
        Some(h) => {
            let path = h.target().split('?').next().unwrap_or("/");
            format!(
                "{} {}",
                h.method(),
                path.chars().take(40).collect::<String>()
            )
        }
        None => format!("Session {n}"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn session_name_cuts_multibyte_paths() {
        let path = "/".to_string() + &"\u{e9}".repeat(60);
        let raw = format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n");
        let name = super::session_name(raw.as_bytes(), 1);
        assert_eq!(name.chars().count(), "GET ".len() + 40);
    }
}
