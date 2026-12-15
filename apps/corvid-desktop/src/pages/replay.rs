//! Replay: editable requests sent on demand, grouped into sessions and
//! collections, with session tabs, environment variables and a response diff
//! against the previous attempt.

use std::collections::{HashMap, HashSet};

use corvid_service::model::{Connection, ReplaySession};
use corvid_service::replay::RequestSource;
use corvid_store::Stored;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::diff::{Diff, DiffFile, DiffState};
use gpui_kit::component::input::{EditorState, Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::pages::detail::MessageDetail;
use crate::theme::{self, c, ca};
use crate::ui;

actions!(corvid_replay, [ReplaySend]);

/// One attempt in a session's history, for the attempt strip.
#[derive(Clone)]
struct Attempt {
    id: i64,
    status: Option<i64>,
    rtt: Option<i64>,
    length: Option<i64>,
    failed: bool,
    draft: bool,
}

/// A snapshot to push into the editors on the next render (which has a window).
struct Load {
    entry_id: i64,
    raw: String,
    /// When the request is shown abbreviated: (shown text, real bytes).
    original: Option<(String, Vec<u8>)>,
    host: String,
    port: String,
    tls: bool,
    resp: Vec<u8>,
    /// The response of the closest earlier attempt that got one.
    prev_resp: Option<Vec<u8>>,
}

/// What the editors held when an entry was last loaded or sent, to spot unsent edits.
struct Loaded {
    entry_id: i64,
    raw: String,
    host: String,
    port: String,
    tls: bool,
}

/// An unsent edit to persist as an entry's draft.
type DraftSave = (i64, Vec<u8>, Connection);

/// What an inline rename edits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rename {
    Session(i64),
    Collection(i64),
}

/// A session as loaded by `open`.
struct Opened {
    entry_id: i64,
    raw: String,
    original: Option<(String, Vec<u8>)>,
    conn: Connection,
    resp: Option<Vec<u8>>,
    prev_resp: Option<Vec<u8>>,
    request_id: Option<i64>,
    error: Option<String>,
    attempts: Vec<Attempt>,
}

pub struct ReplayPage {
    backend: BackendHandle,
    sessions: Vec<Stored<ReplaySession>>,
    selected: Option<i64>,
    active_entry: Option<i64>,
    /// The active request as loaded, when shown abbreviated: (shown text, real bytes).
    req_original: Option<(String, Vec<u8>)>,
    tls: bool,
    req: Entity<EditorState>,
    resp: Entity<MessageDetail>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    load: Option<Load>,
    /// The entry the editors currently show, as loaded.
    loaded: Option<Loaded>,
    /// The selected session is still loading; sending is disabled until it is.
    loading: bool,
    /// Sessions with a send in flight.
    sending: HashSet<i64>,
    /// Unsent edits taken from the editors when leaving a session, by session. The next
    /// `open` of that session saves them again before loading, so the load sees them
    /// however the earlier save raced; while the session's send is in flight they are
    /// only held here, as the send clears the old entry's draft when it finishes.
    drafts: HashMap<i64, DraftSave>,
    error: Option<SharedString>,
    attempts: Vec<Attempt>,
    collections: Vec<(i64, String)>,
    flash: Option<SharedString>,
    /// Open session tabs, in order.
    tabs: Vec<i64>,
    /// The inline rename in progress, and its input.
    renaming: Option<Rename>,
    rename_input: Entity<InputState>,
    /// Environment variables (name, value) for the `{{NAME}}` picker.
    variables: Vec<(String, String)>,
    /// The History id of the active attempt, once sent.
    active_request: Option<i64>,
    /// The active and previous responses, for the diff.
    cur_resp: Vec<u8>,
    prev_resp: Option<Vec<u8>>,
    /// Show the response as a diff against the previous attempt.
    diff_on: bool,
    diff: Option<Entity<DiffState>>,
    diff_note: Option<SharedString>,
    _subs: Vec<Subscription>,
}

impl ReplayPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let req = ui::code_editor(window, cx, "http");
        let resp = cx.new(|cx| MessageDetail::new(false, window, cx));
        let host = cx.new(|cx| InputState::new(window, cx).placeholder("host"));
        let port = cx.new(|cx| InputState::new(window, cx).placeholder("443"));
        let rename_input = cx.new(|cx| InputState::new(window, cx));
        let subs = vec![
            // Ctrl/Cmd+Enter in the request editor sends it.
            cx.subscribe(&req, |this, _, ev: &InputEvent, cx| {
                if let InputEvent::PressEnter {
                    secondary: true, ..
                } = ev
                {
                    this.send(cx);
                }
            }),
            // Enter in the host or port box sends too.
            cx.subscribe(&host, |this, _, ev: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.send(cx);
                }
            }),
            cx.subscribe(&port, |this, _, ev: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.send(cx);
                }
            }),
            // Enter or leaving the box saves an inline rename.
            cx.subscribe(&rename_input, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.commit_rename(cx);
                }
            }),
        ];
        let mut this = ReplayPage {
            backend,
            sessions: Vec::new(),
            selected: None,
            active_entry: None,
            req_original: None,
            tls: true,
            req,
            resp,
            host,
            port,
            load: None,
            loaded: None,
            loading: false,
            sending: HashSet::new(),
            drafts: HashMap::new(),
            error: None,
            attempts: Vec::new(),
            collections: Vec::new(),
            flash: None,
            tabs: Vec::new(),
            renaming: None,
            rename_input,
            variables: Vec::new(),
            active_request: None,
            cur_resp: Vec::new(),
            prev_resp: None,
            diff_on: false,
            diff: None,
            diff_note: None,
            _subs: subs,
        };
        this.reload(cx);
        this.reload_variables(cx);
        this.listen(cx);
        this
    }

    fn reload_variables(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.variables().await.unwrap_or_default() });
        cx.spawn(async move |this, cx| {
            if let Ok(vars) = fut.await {
                let _ = this.update(cx, |this, cx| {
                    this.variables = vars;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Insert `{{NAME}}` at the cursor in the request editor.
    fn insert_variable(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = format!("{{{{{name}}}}}");
        self.req.update(cx, |e, cx| {
            e.focus(window, cx);
            e.insert(text, window, cx);
        });
    }

    // ---- tabs ---------------------------------------------------------------------------------

    fn close_tab(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(pos) = self.tabs.iter().position(|t| *t == id) else {
            return;
        };
        self.tabs.remove(pos);
        if self.selected == Some(id) {
            let next = self
                .tabs
                .get(pos)
                .or_else(|| pos.checked_sub(1).and_then(|p| self.tabs.get(p)))
                .copied();
            match next {
                Some(next) => self.open(next, cx),
                None => self.clear_selection(),
            }
        }
        cx.notify();
    }

    fn clear_selection(&mut self) {
        self.selected = None;
        self.active_entry = None;
        self.active_request = None;
        self.req_original = None;
        self.load = None;
        self.loaded = None;
        self.loading = false;
        self.attempts.clear();
        self.cur_resp.clear();
        self.prev_resp = None;
        self.diff = None;
    }

    // ---- collections and renames ----------------------------------------------------------------

    fn start_rename(
        &mut self,
        target: Rename,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.renaming = Some(target);
        self.rename_input.update(cx, |s, cx| {
            s.set_value(name, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.renaming.take() else {
            return;
        };
        let name = self.rename_input.read(cx).value().trim().to_string();
        cx.notify();
        if name.is_empty() {
            return;
        }
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let r = match target {
                Rename::Session(id) => svc.rename_replay_session(id, &name).await.map(|_| ()),
                Rename::Collection(id) => svc.rename_replay_collection(id, &name).await.map(|_| ()),
            };
            r.map_err(|e| e.to_string())
        });
        self.after(fut, "Rename failed", cx);
    }

    /// Reload after a backend change; show `what: error` on failure.
    fn after(
        &mut self,
        fut: impl std::future::Future<Output = Result<Result<(), String>, String>> + 'static,
        what: &'static str,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = r {
                    this.error = Some(format!("{what}: {e}").into());
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn new_collection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.create_replay_collection("New collection")
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update_in(cx, |this, window, cx| {
                match r {
                    Ok(c) => {
                        this.collections.push((c.id, c.data.name.clone()));
                        this.start_rename(Rename::Collection(c.id), c.data.name, window, cx);
                    }
                    Err(e) => {
                        this.error = Some(format!("Could not create the collection: {e}").into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn delete_collection(&mut self, id: i64, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.delete_replay_collection(id)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        });
        self.after(fut, "Could not delete the collection", cx);
    }

    fn confirm_delete_collection(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let name = self
            .collections
            .iter()
            .find(|(c, _)| *c == id)
            .map(|(_, n)| n.clone())
            .unwrap_or_default();
        let n = self
            .sessions
            .iter()
            .filter(|s| s.collection_id == id)
            .count();
        ui::confirm(
            window,
            cx,
            "Delete collection?",
            format!("\"{name}\" and its {n} session(s), with all their attempts, will be removed."),
            "Delete collection",
            move |this, _, cx| this.delete_collection(id, cx),
        );
    }

    fn move_session(&mut self, id: i64, collection_id: i64, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.move_replay_session(id, collection_id)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        });
        self.after(fut, "Could not move the session", cx);
    }

    fn new_session_in(&mut self, collection_id: Option<i64>, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.create_replay_session(RequestSource::Empty, collection_id, None)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(s)) = fut.await {
                let _ = this.update(cx, |this, cx| this.open(s.id, cx));
            }
        })
        .detach();
    }

    fn confirm_delete_session(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let name = self
            .sessions
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.name.clone())
            .unwrap_or_default();
        ui::confirm(
            window,
            cx,
            "Delete Replay session?",
            format!("\"{name}\" and all its attempts will be removed."),
            "Delete session",
            move |this, _, cx| this.delete(id, cx),
        );
    }

    // ---- response diff --------------------------------------------------------------------------

    /// Diff the active response against the previous attempt's.
    fn compute_diff(&mut self, cx: &mut Context<Self>) {
        self.diff = None;
        self.diff_note = None;
        let Some(prev) = self.prev_resp.as_ref() else {
            self.diff_note = Some("No earlier response in this session to compare with".into());
            return;
        };
        if self.cur_resp.is_empty() {
            self.diff_note = Some("This attempt has no response yet".into());
            return;
        }
        let a = corvid_core::http::display_text(prev, corvid_core::http::MAX_DISPLAY_BODY).0;
        let b =
            corvid_core::http::display_text(&self.cur_resp, corvid_core::http::MAX_DISPLAY_BODY).0;
        if a == b {
            self.diff_note = Some("Identical to the previous response".into());
            return;
        }
        let (patch, added, removed) = unified_diff("previous", "current", &a, &b);
        match DiffFile::parse(&patch) {
            Ok(files) => {
                self.diff = Some(cx.new(|cx| DiffState::new(files, cx)));
                self.diff_note = Some(format!("+{added} −{removed} lines vs previous").into());
            }
            Err(e) => self.diff_note = Some(format!("Diff error: {e}").into()),
        }
    }

    fn toggle_diff(&mut self, cx: &mut Context<Self>) {
        self.diff_on = !self.diff_on;
        if self.diff_on {
            self.compute_diff(cx);
        }
        cx.notify();
    }

    fn send_to_automate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.active_request else {
            return;
        };
        window.dispatch_action(
            Box::new(ui::SendRequest {
                id,
                dest: ui::SendDest::Automate,
            }),
            cx,
        );
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let sessions = svc.replay_sessions().await.map_err(|e| e.to_string())?;
            let cols = svc
                .replay_collections()
                .await
                .map(|v| v.into_iter().map(|c| (c.id, c.name.clone())).collect())
                .unwrap_or_default();
            Ok::<_, String>((sessions, cols))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok((list, cols)) => {
                        this.collections = cols;
                        let first = list.first().map(|s| s.id);
                        this.sessions = list;
                        let sessions = &this.sessions;
                        this.tabs.retain(|t| sessions.iter().any(|s| s.id == *t));
                        this.error = None;
                        if this.selected.is_none()
                            || !this.sessions.iter().any(|s| Some(s.id) == this.selected)
                        {
                            if let Some(id) = first {
                                this.open(id, cx);
                            }
                        }
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn listen(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.backend.service_events();
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = recv(&mut rx).await {
                use corvid_service::ServiceEvent as E;
                let alive = match ev {
                    E::ReplayChanged | E::ProjectChanged => {
                        this.update(cx, |this, cx| this.reload(cx))
                    }
                    E::EnvironmentsChanged => this.update(cx, |this, cx| this.reload_variables(cx)),
                    _ => Ok(()),
                };
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// The request and connection as currently in the editors.
    fn editor_request(&self, cx: &App) -> (String, Vec<u8>, Connection) {
        let text = self.req.read(cx).value().to_string();
        let raw = match &self.req_original {
            Some((shown, bytes)) if *shown == text => bytes.clone(),
            Some((_, bytes)) => corvid_core::http::splice_edited_head(&text, bytes),
            None => text.clone().into_bytes(),
        };
        let host = self.host.read(cx).value().trim().to_string();
        let port: u16 = self
            .port
            .read(cx)
            .value()
            .trim()
            .parse()
            .unwrap_or(if self.tls { 443 } else { 80 });
        let conn = Connection {
            host,
            port,
            is_tls: self.tls,
            sni: None,
        };
        (text, raw, conn)
    }

    /// Take the unsent edits in the editors, if any, to save as the shown entry's draft.
    fn take_unsent_edits(&mut self, cx: &App) -> Option<DraftSave> {
        let loaded = self.loaded.take()?;
        let edited = *self.req.read(cx).value() != *loaded.raw
            || *self.host.read(cx).value() != *loaded.host
            || *self.port.read(cx).value() != *loaded.port
            || self.tls != loaded.tls;
        if !edited {
            return None;
        }
        let (_, raw, conn) = self.editor_request(cx);
        Some((loaded.entry_id, raw, conn))
    }

    fn open(&mut self, id: i64, cx: &mut Context<Self>) {
        // Keep unsent edits of the entry being left, then drop its state so nothing
        // (e.g. Ctrl+Enter) acts on it while the new session loads.
        let left = self.selected;
        if let (Some(prev), Some(save)) = (left, self.take_unsent_edits(cx)) {
            self.drafts.insert(prev, save);
        }
        let mut saves = Vec::new();
        if let Some(prev) = left.filter(|p| *p != id && !self.sending.contains(p)) {
            saves.extend(self.drafts.get(&prev).cloned());
        }
        // Saved in this same task, so this session's load is ordered after it.
        if !self.sending.contains(&id) {
            saves.extend(self.drafts.remove(&id));
        }
        self.selected = Some(id);
        if !self.tabs.contains(&id) {
            self.tabs.push(id);
        }
        self.flash = None;
        self.active_entry = None;
        self.active_request = None;
        self.req_original = None;
        self.load = None;
        self.attempts.clear();
        self.error = None;
        self.loading = true;
        let svc = self.backend.service();
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            for (entry_id, raw, conn) in saves {
                // Best effort: the draft is only a convenience over the sent attempts.
                let _ = svc.update_replay_draft(entry_id, raw, conn).await;
            }
            let session = svc.replay_session(id).await.ok().flatten()?;
            let entry_id = session.active_entry?;
            let entry = svc.replay_entry(entry_id).await.ok().flatten()?;
            let (raw_bytes, conn) = entry.current();
            // Binary or huge bodies are shown abbreviated; `send` restores them.
            let (raw, abbreviated) =
                corvid_core::http::display_text(raw_bytes, corvid_core::http::MAX_DISPLAY_BODY);
            let original = abbreviated.then(|| (raw.clone(), raw_bytes.to_vec()));
            let conn = conn.clone();
            let p = ws.current().await;
            // The response of history request `rid`, if any.
            let response_of = |rid: i64| {
                let p = p.clone();
                async move {
                    let p = p?;
                    let r = p.request(rid).await.ok().flatten()?;
                    let s = r.response.as_ref()?;
                    p.raw(s.raw_id).await.ok()
                }
            };
            // The response, if this entry was already sent.
            let resp = match entry.request_id {
                Some(rid) => response_of(rid).await,
                None => None,
            };
            // The session's attempts (most recent 40), with response metadata.
            let mut attempts = Vec::new();
            let entries = svc.replay_entries(id).await.unwrap_or_default();
            for e in entries.iter().rev().take(40).rev() {
                let row = match (e.request_id, p.as_ref()) {
                    (Some(rid), Some(p)) => p.request(rid).await.ok().flatten(),
                    _ => None,
                };
                let r = row.as_ref().and_then(|r| r.response.as_ref());
                attempts.push(Attempt {
                    id: e.id,
                    status: r.map(|r| r.status_code),
                    rtt: r.map(|r| r.roundtrip_time),
                    length: r.map(|r| r.length),
                    failed: e.error.is_some(),
                    draft: e.request_id.is_none(),
                });
            }
            // The closest earlier attempt with a response, for the diff.
            let mut prev_resp = None;
            if let Some(pos) = entries.iter().position(|e| e.id == entry_id) {
                for e in entries[..pos].iter().rev() {
                    if let Some(rid) = e.request_id {
                        if let Some(raw) = response_of(rid).await {
                            prev_resp = Some(raw);
                            break;
                        }
                    }
                }
            }
            Some(Opened {
                entry_id,
                raw,
                original,
                conn,
                resp,
                prev_resp,
                request_id: entry.request_id,
                error: entry.error.clone(),
                attempts,
            })
        });
        cx.spawn(async move |this, cx| {
            let got = fut.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                // Ignore a late load for a session the user already left.
                if this.selected != Some(id) {
                    return;
                }
                this.loading = false;
                match got {
                    Some(o) => {
                        this.attempts = o.attempts;
                        this.active_entry = Some(o.entry_id);
                        this.active_request = o.request_id;
                        this.error = o.error.map(Into::into);
                        this.load = Some(Load {
                            entry_id: o.entry_id,
                            raw: o.raw,
                            original: o.original,
                            host: o.conn.host,
                            port: o.conn.port.to_string(),
                            tls: o.conn.is_tls,
                            resp: o.resp.unwrap_or_default(),
                            prev_resp: o.prev_resp,
                        });
                    }
                    None => {
                        this.error = Some("Could not load this Replay session".into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn new_session(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.create_replay_session(RequestSource::Empty, None, None)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(s)) = fut.await {
                let _ = this.update(cx, |this, cx| this.open(s.id, cx));
            }
        })
        .detach();
    }

    fn delete(&mut self, id: i64, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.delete_replay_sessions(&[id])
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let _ = fut.await;
            let _ = this.update(cx, |this, cx| {
                this.tabs.retain(|t| *t != id);
                this.drafts.remove(&id);
                if this.selected == Some(id) {
                    this.clear_selection();
                    if let Some(next) = this.tabs.first().copied() {
                        this.open(next, cx);
                    }
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let (Some(session_id), Some(entry_id)) = (self.selected, self.active_entry) else {
            return;
        };
        if self.loading || self.sending.contains(&session_id) {
            return;
        }
        let (text, raw, conn) = self.editor_request(cx);
        // What is sent is persisted below, so it no longer counts as an unsent edit.
        self.loaded = Some(Loaded {
            entry_id,
            raw: text,
            host: self.host.read(cx).value().to_string(),
            port: self.port.read(cx).value().to_string(),
            tls: self.tls,
        });
        let svc = self.backend.service();
        let ws = self.backend.server.workspace.clone();
        self.sending.insert(session_id);
        self.error = None;
        cx.notify();
        let fut = self.backend.call(async move {
            svc.update_replay_draft(entry_id, raw, conn)
                .await
                .map_err(|e| e.to_string())?;
            let entry = svc
                .send_replay(session_id)
                .await
                .map_err(|e| e.to_string())?;
            let (raw, c) = entry.current();
            let sent_raw = raw.len();
            let conn = c.clone();
            let resp = match entry.request_id {
                Some(rid) => {
                    (async {
                        let p = ws.current().await?;
                        let r = p.request(rid).await.ok().flatten()?;
                        let s = r.response.as_ref()?;
                        p.raw(s.raw_id).await.ok()
                    })
                    .await
                }
                None => None,
            };
            Ok::<_, String>((entry.id, sent_raw, conn, resp, entry.error.clone()))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.sending.remove(&session_id);
                // Edits kept while sending belong to the new active entry now.
                if let (Ok((new_entry, ..)), Some(d)) = (&r, this.drafts.get_mut(&session_id)) {
                    if d.0 == entry_id {
                        d.0 = *new_entry;
                    }
                }
                // The user may have moved to another session meanwhile: only save its
                // held edits (kept in `drafts` too, so a reopen re-saves them first).
                if this.selected != Some(session_id) {
                    if let Some((id, raw, conn)) = this.drafts.get(&session_id).cloned() {
                        let svc = this.backend.service();
                        // `call` spawns the task; its result is not needed.
                        drop(this.backend.call(async move {
                            let _ = svc.update_replay_draft(id, raw, conn).await;
                        }));
                    }
                    cx.notify();
                    return;
                }
                match r {
                    Ok((new_entry, _raw, _conn, _resp, err)) => {
                        // Edits typed while sending go to the new active entry.
                        if let Some(l) = this.loaded.as_mut().filter(|l| l.entry_id == entry_id) {
                            l.entry_id = new_entry;
                        }
                        // Re-read the session: new active entry, attempts and response.
                        this.open(session_id, cx);
                        this.error = err.map(Into::into);
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(load) = self.load.take() else { return };
        self.tls = load.tls;
        self.req_original = load.original;
        self.loaded = Some(Loaded {
            entry_id: load.entry_id,
            raw: load.raw.clone(),
            host: load.host.clone(),
            port: load.port.clone(),
            tls: load.tls,
        });
        self.req
            .update(cx, |e, cx| e.set_value(load.raw, window, cx));
        self.cur_resp = load.resp.clone();
        self.prev_resp = load.prev_resp;
        if self.diff_on {
            self.compute_diff(cx);
        }
        self.resp.update(cx, |d, cx| d.set_raw(load.resp, cx));
        self.host
            .update(cx, |s, cx| s.set_value(load.host, window, cx));
        self.port
            .update(cx, |s, cx| s.set_value(load.port, window, cx));
    }

    /// Make an earlier attempt the active one and load it.
    fn pick_attempt(&mut self, entry_id: i64, cx: &mut Context<Self>) {
        let Some(session_id) = self.selected else {
            return;
        };
        // A send in flight would move the active entry and clear the left one's draft.
        if self.loading || self.sending.contains(&session_id) {
            return;
        }
        // Keep unsent edits of the attempt being left.
        let save = self.take_unsent_edits(cx);
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            if let Some((id, raw, conn)) = save {
                let _ = svc.update_replay_draft(id, raw, conn).await;
            }
            svc.set_active_replay_entry(session_id, entry_id)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| match r {
                Ok(()) => this.open(session_id, cx),
                Err(e) => {
                    this.error = Some(e.into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn step_attempt(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(pos) = self
            .attempts
            .iter()
            .position(|a| Some(a.id) == self.active_entry)
        else {
            return;
        };
        let next = pos as isize + delta;
        if next < 0 || next as usize >= self.attempts.len() {
            return;
        }
        let id = self.attempts[next as usize].id;
        self.pick_attempt(id, cx);
    }

    fn copy_curl(&mut self, cx: &mut Context<Self>) {
        let raw = self.req.read(cx).value().to_string();
        let host = self.host.read(cx).value().trim().to_string();
        let port: u16 = self
            .port
            .read(cx)
            .value()
            .trim()
            .parse()
            .unwrap_or(if self.tls { 443 } else { 80 });
        cx.write_to_clipboard(ClipboardItem::new_string(corvid_core::http::to_curl(
            raw.as_bytes(),
            &host,
            port,
            self.tls,
        )));
        self.flash = Some("Copied as cURL".into());
        cx.notify();
    }

    fn sessions_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Every collection (even empty ones), then sessions whose collection is gone.
        let mut groups: Vec<SessionGroup<'_>> = self
            .collections
            .iter()
            .map(|(id, n)| (Some(*id), n.clone(), Vec::new()))
            .collect();
        for s in &self.sessions {
            if let Some(i) = groups.iter().position(|g| g.0 == Some(s.collection_id)) {
                groups[i].2.push(s);
            } else if let Some(i) = groups.iter().position(|g| g.0.is_none()) {
                groups[i].2.push(s);
            } else {
                groups.push((None, "Sessions".into(), vec![s]));
            }
        }
        let weak = cx.entity().downgrade();
        let cols = self.collections.clone();
        v_flex().children(groups.into_iter().map(|(cid, name, list)| {
            let n = list.len();
            let renaming_col = cid.is_some() && self.renaming == cid.map(Rename::Collection);
            v_flex()
                .child(
                    h_flex()
                        .h(px(28.))
                        .pl_3()
                        .pr_1()
                        .gap_2()
                        .items_center()
                        .child(ui::icon(IconName::FolderOpen, 12., theme::FG_FAINT))
                        .child(if renaming_col {
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.rename_input).xsmall())
                                .into_any_element()
                        } else {
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c(theme::FG_FAINT))
                                .child(name.to_uppercase())
                                .into_any_element()
                        })
                        .child(
                            div()
                                .text_xs()
                                .text_color(c(theme::FG_FAINT))
                                .child(n.to_string()),
                        )
                        .when_some(cid, |el, cid| {
                            let weak = weak.clone();
                            let name = name.clone();
                            el.child(
                                Button::new(("cmenu", cid as usize))
                                    .icon(IconName::EllipsisVertical)
                                    .ghost()
                                    .xsmall()
                                    .tooltip("Collection actions")
                                    .dropdown_menu(move |menu, _, _| {
                                        let (w1, w2, w3) =
                                            (weak.clone(), weak.clone(), weak.clone());
                                        let name = name.clone();
                                        menu.item(
                                            PopupMenuItem::new("New session here")
                                                .icon(IconName::Plus)
                                                .on_click(move |_, _, cx: &mut App| {
                                                    let _ = w1.update(cx, |this, cx| {
                                                        this.new_session_in(Some(cid), cx)
                                                    });
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new("Rename collection")
                                                .icon(IconName::Pencil)
                                                .on_click(move |_, window, cx: &mut App| {
                                                    let name = name.clone();
                                                    let _ = w2.update(cx, |this, cx| {
                                                        this.start_rename(
                                                            Rename::Collection(cid),
                                                            name,
                                                            window,
                                                            cx,
                                                        )
                                                    });
                                                }),
                                        )
                                        .separator()
                                        .item(
                                            PopupMenuItem::new("Delete collection")
                                                .icon(IconName::Trash)
                                                .on_click(move |_, window, cx: &mut App| {
                                                    let _ = w3.update(cx, |this, cx| {
                                                        this.confirm_delete_collection(
                                                            cid, window, cx,
                                                        )
                                                    });
                                                }),
                                        )
                                    }),
                            )
                        }),
                )
                .children(list.into_iter().map(|s| {
                    let id = s.id;
                    let active = self.selected == Some(id);
                    let renaming = self.renaming == Some(Rename::Session(id));
                    let (m1, m2) = (weak.clone(), weak.clone());
                    let (c1, c2) = (cols.clone(), cols.clone());
                    let (n1, n2) = (s.name.clone(), s.name.clone());
                    let col = s.collection_id;
                    h_flex()
                        .id(("rs", id as usize))
                        .h(px(32.))
                        .pl_3()
                        .pr_1()
                        .gap_2()
                        .items_center()
                        .cursor_pointer()
                        .border_l_2()
                        .border_color(if active {
                            c(theme::ACCENT)
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .when(active, |e| e.bg(ca(theme::ACCENT, 0.10)))
                        .hover(|e| e.bg(c(theme::BG_2)))
                        .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                            // Double-click renames.
                            if ev.click_count() >= 2 {
                                let name = this
                                    .sessions
                                    .iter()
                                    .find(|s| s.id == id)
                                    .map(|s| s.name.clone())
                                    .unwrap_or_default();
                                this.start_rename(Rename::Session(id), name, window, cx);
                            } else {
                                this.open(id, cx);
                            }
                        }))
                        .child(ui::icon(
                            IconName::Repeat,
                            13.,
                            if active { theme::ACCENT } else { theme::FG_DIM },
                        ))
                        .child(if renaming {
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.rename_input).xsmall())
                                .into_any_element()
                        } else {
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_sm()
                                .text_color(c(if active { theme::FG } else { theme::FG_DIM }))
                                .child(s.name.clone())
                                .into_any_element()
                        })
                        .child(
                            Button::new(("smenu", id as usize))
                                .icon(IconName::EllipsisVertical)
                                .ghost()
                                .xsmall()
                                .tooltip("Rename, move or delete")
                                .dropdown_menu(move |menu, _, _| {
                                    session_menu(menu, m1.clone(), id, n1.clone(), col, &c1)
                                }),
                        )
                        .context_menu(move |menu, _, _| {
                            session_menu(menu, m2.clone(), id, n2.clone(), col, &c2)
                        })
                }))
        }))
    }

    /// The open sessions as tabs above the workbench.
    fn tabs_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self
            .tabs
            .iter()
            .filter_map(|id| self.sessions.iter().find(|s| s.id == *id))
            .map(|s| {
                let id = s.id;
                let active = self.selected == Some(id);
                v_flex()
                    .id(("rtab", id as usize))
                    .h_full()
                    .flex_shrink_0()
                    .max_w(px(220.))
                    .cursor_pointer()
                    .border_r_1()
                    .border_color(c(theme::LINE))
                    .when(active, |e| e.bg(c(theme::BG)))
                    .when(!active, |e| e.hover(|e| e.bg(c(theme::BG_2))))
                    // A tab whose close button was just pressed is no longer in `tabs`.
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.tabs.contains(&id) && this.selected != Some(id) {
                            this.open(id, cx);
                        }
                    }))
                    .child(div().h(px(2.)).w_full().bg(if active {
                        c(theme::ACCENT)
                    } else {
                        gpui_kit::transparent_black()
                    }))
                    .child(
                        h_flex()
                            .flex_1()
                            .pl_3()
                            .pr_1()
                            .gap_1()
                            .items_center()
                            .child(ui::icon(
                                IconName::Repeat,
                                12.,
                                if active {
                                    theme::ACCENT
                                } else {
                                    theme::FG_FAINT
                                },
                            ))
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_sm()
                                    .text_color(c(if active { theme::FG } else { theme::FG_DIM }))
                                    .child(s.name.clone()),
                            )
                            .child(
                                Button::new(("rtab-x", id as usize))
                                    .icon(IconName::X)
                                    .ghost()
                                    .xsmall()
                                    .tooltip("Close tab")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.close_tab(id, cx);
                                    })),
                            ),
                    )
            });
        h_flex()
            .id("rtabs")
            .h(px(32.))
            .flex_shrink_0()
            .overflow_x_scroll()
            .bg(c(theme::BG_1))
            .border_b_1()
            .border_color(c(theme::LINE))
            .children(tabs)
    }

    fn attempts_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pos = self
            .attempts
            .iter()
            .position(|a| Some(a.id) == self.active_entry);
        let total = self.attempts.len();
        h_flex()
            .h(px(34.))
            .px_2()
            .gap_1()
            .items_center()
            .bg(c(theme::BG))
            .border_b_1()
            .border_color(c(theme::LINE))
            .child(ui::icon(IconName::Clock, 13., theme::FG_FAINT))
            .child(ui::caption(match pos {
                Some(p) => format!("Attempt {} of {total}", p + 1),
                None => "No attempts".into(),
            }))
            .child(
                Button::new("prev")
                    .icon(IconName::ChevronLeft)
                    .ghost()
                    .tooltip("Previous attempt")
                    .xsmall()
                    .disabled(pos.is_none_or(|p| p == 0))
                    .on_click(cx.listener(|this, _, _, cx| this.step_attempt(-1, cx))),
            )
            .child(
                Button::new("next")
                    .icon(IconName::ChevronRight)
                    .ghost()
                    .tooltip("Next attempt")
                    .xsmall()
                    .disabled(pos.is_none_or(|p| p + 1 >= total))
                    .on_click(cx.listener(|this, _, _, cx| this.step_attempt(1, cx))),
            )
            .child(
                h_flex()
                    .id("attempts")
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .overflow_x_scroll()
                    .children(self.attempts.iter().enumerate().map(|(i, a)| {
                        let active = Some(a.id) == self.active_entry;
                        let id = a.id;
                        let col = if a.failed {
                            c(theme::ERR)
                        } else if a.draft {
                            c(theme::FG_FAINT)
                        } else {
                            theme::status_color(a.status)
                        };
                        let label = if a.failed {
                            "error".to_string()
                        } else if a.draft {
                            "draft".to_string()
                        } else {
                            a.status
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| "—".into())
                        };
                        h_flex()
                            .id(("att", i))
                            .flex_shrink_0()
                            .h(px(22.))
                            .px_2()
                            .gap_1()
                            .items_center()
                            .cursor_pointer()
                            .border_1()
                            .border_color(if active {
                                c(theme::ACCENT)
                            } else {
                                c(theme::LINE)
                            })
                            .bg(if active {
                                ca(theme::ACCENT, 0.10)
                            } else {
                                c(theme::BG_2)
                            })
                            .on_click(cx.listener(move |this, _, _, cx| this.pick_attempt(id, cx)))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(c(theme::FG_FAINT))
                                    .child(format!("{}", i + 1)),
                            )
                            .child(div().size(px(6.)).bg(col))
                            .child(div().text_xs().text_color(c(theme::FG_DIM)).child(label))
                    })),
            )
    }

    fn workbench(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.selected.is_none() {
            return ui::empty_state(
                IconName::Repeat,
                "No replay session",
                "Press New, or right-click a request in HTTP History and choose Send to Replay.",
            )
            .into_any_element();
        }
        let tls = self.tls;
        let sending = self.selected.is_some_and(|id| self.sending.contains(&id));
        let can_send = !sending && !self.loading && self.active_entry.is_some();
        let current = self
            .attempts
            .iter()
            .find(|a| Some(a.id) == self.active_entry)
            .cloned();
        let resp_meta = h_flex()
            .gap_2()
            .items_center()
            .when_some(current.clone().filter(|a| !a.draft), |el, a| {
                el.child(ui::status_badge(a.status))
                    .when_some(a.length, |el, l| el.child(ui::caption(ui::human_bytes(l))))
                    .when_some(a.rtt, |el, r| el.child(ui::caption(format!("{r} ms"))))
            })
            .child(
                Button::new("diff")
                    .icon(IconName::Diff)
                    .label("Diff vs previous")
                    .xsmall()
                    .when(self.diff_on, |b| b.primary())
                    .when(!self.diff_on, |b| b.ghost())
                    .tooltip("Compare this response with the previous attempt's, side by side")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_diff(cx))),
            );
        let weak = cx.entity().downgrade();
        let vars: Vec<String> = self.variables.iter().map(|(n, _)| n.clone()).collect();
        let var_picker = Button::new("vars")
            .icon(IconName::Variable)
            .label("Variables")
            .small()
            .ghost()
            .tooltip("Insert an environment variable as {{NAME}} at the cursor")
            .dropdown_menu(move |menu, _, _| {
                if vars.is_empty() {
                    return menu.label("No variables: add them on the Environment page");
                }
                let mut menu = menu;
                for name in &vars {
                    let (name, weak) = (name.clone(), weak.clone());
                    menu = menu.item(
                        PopupMenuItem::new(format!("{{{{{name}}}}}"))
                            .icon(IconName::Braces)
                            .on_click(move |_, window, cx: &mut App| {
                                let name = name.clone();
                                let _ = weak
                                    .update(cx, |this, cx| this.insert_variable(&name, window, cx));
                            }),
                    );
                }
                menu
            });
        let can_automate = self.active_request.is_some();
        let response_body = if self.diff_on {
            match &self.diff {
                Some(state) => v_flex()
                    .size_full()
                    .when_some(self.diff_note.clone(), |el, n| {
                        el.child(
                            div()
                                .px_3()
                                .py_1()
                                .border_b_1()
                                .border_color(c(theme::LINE))
                                .child(ui::caption(n)),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .child(Diff::new(state).line_number(true).split_ratio(0.5)),
                    )
                    .into_any_element(),
                None => ui::empty_state(
                    IconName::Diff,
                    "Nothing to compare",
                    self.diff_note.clone().unwrap_or_default(),
                )
                .into_any_element(),
            }
        } else {
            self.resp.clone().into_any_element()
        };
        v_flex()
            .size_full()
            .child(self.tabs_strip(cx))
            .child(
                ui::toolbar()
                    .child(
                        div()
                            .id("tls")
                            .h(px(26.))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .border_1()
                            .border_color(if tls { ca(theme::OK, 0.5) } else { c(theme::LINE) })
                            .bg(if tls { ca(theme::OK, 0.10) } else { c(theme::BG_2) })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.tls = !this.tls;
                                cx.notify();
                            }))
                            .child(ui::icon(if tls { IconName::Lock } else { IconName::LockOpen }, 12., if tls { theme::OK } else { theme::FG_DIM }))
                            .child(div().text_xs().text_color(c(if tls { theme::OK } else { theme::FG_DIM })).child(if tls { "HTTPS" } else { "HTTP" })),
                    )
                    .child(div().flex_1().min_w(px(140.)).max_w(px(320.)).child(Input::new(&self.host).small().prefix(ui::icon(IconName::Globe, 12., theme::FG_FAINT))))
                    .child(div().w(px(80.)).child(Input::new(&self.port).small().prefix(ui::caption(":"))))
                    .child(div().flex_1())
                    .when_some(self.flash.clone(), |el, f| el.child(div().text_xs().text_color(c(theme::OK)).child(f)))
                    .child(var_picker)
                    .child(Button::new("curl").icon(IconName::Copy).label("cURL").ghost().small().tooltip("Copy the request as cURL").on_click(cx.listener(|this, _, _, cx| this.copy_curl(cx))))
                    .child(
                        Button::new("to-automate")
                            .icon(IconName::Zap)
                            .label("Automate")
                            .ghost()
                            .small()
                            .disabled(!can_automate)
                            .tooltip(if can_automate { "Send the last sent attempt to Automate" } else { "Send the request once first: Automate starts from a recorded request" })
                            .on_click(cx.listener(|this, _, window, cx| this.send_to_automate(window, cx))),
                    )
                    .child(
                        Button::new("send")
                            .icon(IconName::Send)
                            .label(if sending { "Sending…" } else { "Send" })
                            .small()
                            .primary()
                            .loading(sending)
                            .disabled(!can_send)
                            .on_click(cx.listener(|this, _, _, cx| this.send(cx))),
                    )
                    .child(ui::kbd("Ctrl ↵")),
            )
            .child(self.attempts_strip(cx))
            .child(ui::error_banner(&self.error))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("replay-split")
                        .child(resizable_panel().child(
                            v_flex()
                                .size_full()
                                .border_r_1()
                                .border_color(c(theme::LINE))
                                .child(ui::section_with("Request", ui::caption("editable")))
                                .child(ui::editor(&self.req, false)),
                        ))
                        .child(resizable_panel().child(
                            v_flex().size_full().child(ui::section_with("Response", resp_meta)).child(div().flex_1().min_h_0().child(response_body)),
                        )),
                ),
            )
            .into_any_element()
    }
}

impl Render for ReplayPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_load(window, cx);
        let side = v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(ui::caption(format!("{} sessions", self.sessions.len())))
                    .child(div().flex_1())
                    .child(
                        Button::new("new-col")
                            .icon(IconName::FolderPlus)
                            .small()
                            .ghost()
                            .tooltip("New collection")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_collection(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("new")
                            .icon(IconName::Plus)
                            .label("New")
                            .small()
                            .tooltip("New Replay session")
                            .on_click(cx.listener(|this, _, _, cx| this.new_session(cx))),
                    ),
            )
            .child(
                div()
                    .id("rlist")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(self.sessions_list(cx)),
            );
        div()
            .key_context("Replay")
            .on_action(cx.listener(|this, _: &ReplaySend, _, cx| this.send(cx)))
            .size_full()
            .child(ui::page_split(
                "replay",
                240.,
                true,
                side,
                self.workbench(cx),
                cx,
            ))
    }
}

/// The menu of a session row: rename, move to another collection, delete.
fn session_menu(
    menu: PopupMenu,
    weak: WeakEntity<ReplayPage>,
    id: i64,
    name: String,
    collection: i64,
    cols: &[(i64, String)],
) -> PopupMenu {
    let w = weak.clone();
    let mut menu = menu.item(
        PopupMenuItem::new("Rename")
            .icon(IconName::Pencil)
            .on_click(move |_, window, cx: &mut App| {
                let name = name.clone();
                let _ = w.update(cx, |this, cx| {
                    this.start_rename(Rename::Session(id), name, window, cx)
                });
            }),
    );
    let others: Vec<&(i64, String)> = cols.iter().filter(|(c, _)| *c != collection).collect();
    if !others.is_empty() {
        menu = menu.separator().label("Move to collection");
        for (cid, cname) in others {
            let (cid, w) = (*cid, weak.clone());
            menu = menu.item(
                PopupMenuItem::new(cname.clone())
                    .icon(IconName::FolderInput)
                    .on_click(move |_, _, cx: &mut App| {
                        let _ = w.update(cx, |this, cx| this.move_session(id, cid, cx));
                    }),
            );
        }
    }
    let w = weak;
    menu.separator().item(
        PopupMenuItem::new("Delete session")
            .icon(IconName::Trash)
            .on_click(move |_, window, cx: &mut App| {
                let _ = w.update(cx, |this, cx| this.confirm_delete_session(id, window, cx));
            }),
    )
}

/// A unified diff of `a` → `b` for [`DiffFile::parse`], with added / removed line
/// counts. Myers with a deadline, so two large responses cannot freeze the window
/// (same approach as the Comparer).
fn unified_diff(from: &str, to: &str, a: &str, b: &str) -> (String, usize, usize) {
    let diff = similar::TextDiff::configure()
        .algorithm(similar::Algorithm::Myers)
        .timeout(std::time::Duration::from_millis(500))
        .diff_lines(a, b);
    let (n, m) = (a.lines().count(), b.lines().count());
    let (mut added, mut removed) = (0, 0);
    let mut out = format!(
        "--- {from}\n+++ {to}\n@@ -1,{} +1,{} @@\n",
        n.max(1),
        m.max(1)
    );
    for change in diff.iter_all_changes() {
        let sign = match change.tag() {
            similar::ChangeTag::Delete => {
                removed += 1;
                '-'
            }
            similar::ChangeTag::Insert => {
                added += 1;
                '+'
            }
            similar::ChangeTag::Equal => ' ',
        };
        out.push(sign);
        out.push_str(change.value().trim_end_matches(['\n', '\r']));
        out.push('\n');
    }
    (out, added, removed)
}

/// A collection id (None = orphaned sessions), its name, and its sessions.
type SessionGroup<'a> = (Option<i64>, String, Vec<&'a Stored<ReplaySession>>);
