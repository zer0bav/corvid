//! Automate: send a templated request over payload sets and tabulate results.
//!
//! The editor marks positions with `§…§`, picks an attack mode and fills one
//! payload set per position (list, number range, empty or brute force). The
//! results table sorts and filters, flags responses that differ from the
//! typical one, and shows the full request and response of the selected row.

use std::collections::HashMap;

use corvid_service::automate::{
    position_count, AutomateConfig, AutomateEntry, AutomateResults, Mode, PayloadSet, MAX_BRUTE_LEN,
};
use corvid_service::model::Connection;
use corvid_service::replay::{default_request, TaskKind};
use corvid_store::Stored;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, Input, InputState};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::recv;

actions!(corvid_automate, [AutomateStart]);
use crate::backend::BackendHandle;
use crate::pages::detail::MessageDetail;
use crate::theme::{self, c, ca};
use crate::ui;

fn mode_label(m: Mode) -> &'static str {
    match m {
        Mode::Sniper => "Sniper",
        Mode::BatteringRam => "Battering ram",
        Mode::Pitchfork => "Pitchfork",
        Mode::ClusterBomb => "Cluster bomb",
    }
}

fn mode_help(m: Mode) -> &'static str {
    match m {
        Mode::Sniper => "One set, one position at a time; other positions keep their text",
        Mode::BatteringRam => "One set, the same payload in every position",
        Mode::Pitchfork => "One set per position, used in lock-step",
        Mode::ClusterBomb => "One set per position, every combination",
    }
}

const MODES: [Mode; 4] = [
    Mode::Sniper,
    Mode::BatteringRam,
    Mode::Pitchfork,
    Mode::ClusterBomb,
];

/// The kind of a payload set in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetKind {
    List,
    Numbers,
    Brute,
    Null,
}

const SET_KINDS: [(SetKind, &str); 4] = [
    (SetKind::List, "List"),
    (SetKind::Numbers, "Numbers"),
    (SetKind::Brute, "Brute force"),
    (SetKind::Null, "Empty"),
];

/// One payload set as edited (text fields kept as typed).
#[derive(Debug, Clone)]
struct SetDraft {
    kind: SetKind,
    list: String,
    from: String,
    to: String,
    step: String,
    charset: String,
    min_len: String,
    max_len: String,
}

impl Default for SetDraft {
    fn default() -> Self {
        SetDraft {
            kind: SetKind::List,
            list: String::new(),
            from: "1".into(),
            to: "100".into(),
            step: "1".into(),
            charset: "abcdefghijklmnopqrstuvwxyz0123456789".into(),
            min_len: "1".into(),
            max_len: "3".into(),
        }
    }
}

impl SetDraft {
    fn from_set(set: &PayloadSet) -> Self {
        let mut d = SetDraft::default();
        match set {
            PayloadSet::List(v) => d.list = v.join("\n"),
            PayloadSet::Numbers { start, end, step } => {
                d.kind = SetKind::Numbers;
                d.from = start.to_string();
                d.to = end.to_string();
                d.step = step.to_string();
            }
            PayloadSet::Brute {
                charset,
                min_len,
                max_len,
            } => {
                d.kind = SetKind::Brute;
                d.charset = charset.clone();
                d.min_len = min_len.to_string();
                d.max_len = max_len.to_string();
            }
            PayloadSet::Null => d.kind = SetKind::Null,
        }
        d
    }

    fn to_set(&self) -> PayloadSet {
        let num = |s: &str, dflt: i64| s.trim().parse::<i64>().unwrap_or(dflt);
        let len = |s: &str, dflt: usize| s.trim().parse::<usize>().unwrap_or(dflt);
        match self.kind {
            SetKind::List => PayloadSet::List(
                self.list
                    .lines()
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect(),
            ),
            SetKind::Numbers => PayloadSet::Numbers {
                start: num(&self.from, 1),
                end: num(&self.to, 100),
                step: num(&self.step, 1),
            },
            SetKind::Brute => PayloadSet::Brute {
                charset: self.charset.clone(),
                min_len: len(&self.min_len, 1),
                max_len: len(&self.max_len, 3).min(MAX_BRUTE_LEN),
            },
            SetKind::Null => PayloadSet::Null,
        }
    }

    /// A short description for the set tab.
    fn summary(&self) -> String {
        match self.kind {
            SetKind::List => format!(
                "{} items",
                self.list.lines().filter(|l| !l.is_empty()).count()
            ),
            SetKind::Numbers => format!("{}..{}", self.from.trim(), self.to.trim()),
            SetKind::Brute => format!("brute {}-{}", self.min_len.trim(), self.max_len.trim()),
            SetKind::Null => "empty".into(),
        }
    }
}

/// Text fields to push into the inputs on the next render (needs a window).
struct Load {
    name: String,
    host: String,
    port: String,
    template: Option<String>,
    concurrency: String,
    delay: String,
    retries: String,
    grep: String,
    extract: String,
}

/// Columns of the results table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Col {
    Index,
    Payload,
    Status,
    Length,
    Time,
    Grep,
    Extract,
}

/// Quick result filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quick {
    All,
    Anomalies,
    Class(u16),
    Errors,
    Grep,
}

/// The most frequent key (ties go to the larger key, so the result is stable).
fn most_common<K: Ord + Copy>(counts: HashMap<K, usize>) -> Option<K> {
    counts
        .into_iter()
        .max_by_key(|(k, n)| (*n, *k))
        .map(|(k, _)| k)
}

/// What a typical response in this run looks like.
#[derive(Default)]
struct Baseline {
    status: Option<u16>,
    length: usize,
}

impl Baseline {
    fn of(entries: &[AutomateEntry]) -> Self {
        let mut status: HashMap<Option<u16>, usize> = HashMap::new();
        let mut len: HashMap<usize, usize> = HashMap::new();
        for e in entries.iter().filter(|e| e.error.is_none()) {
            *status.entry(e.status).or_default() += 1;
            *len.entry(e.length).or_default() += 1;
        }

        Baseline {
            status: most_common(status).flatten(),
            length: most_common(len).unwrap_or(0),
        }
    }

    fn is_anomaly(&self, e: &AutomateEntry) -> bool {
        e.error.is_some() || e.grep_match || e.status != self.status || e.length != self.length
    }
}

pub struct AutomatePage {
    backend: BackendHandle,
    sessions: Vec<Stored<AutomateConfig>>,
    selected: Option<i64>,
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    template: Entity<EditorState>,
    // The payload-set editor (holds the set at `cur_set`).
    list: Entity<EditorState>,
    num_from: Entity<InputState>,
    num_to: Entity<InputState>,
    num_step: Entity<InputState>,
    charset: Entity<InputState>,
    min_len: Entity<InputState>,
    max_len: Entity<InputState>,
    sets: Vec<SetDraft>,
    cur_set: usize,
    load_set: bool,
    concurrency: Entity<InputState>,
    delay: Entity<InputState>,
    retries: Entity<InputState>,
    grep: Entity<InputState>,
    extract: Entity<InputState>,
    tls: bool,
    mode: Mode,
    results: Option<AutomateResults>,
    planned: Option<(i64, usize)>,
    /// A start request is on its way to the backend (blocks a second Start).
    starting: Option<i64>,
    load: Option<Load>,
    error: Option<SharedString>,
    // Results table.
    filter: Entity<InputState>,
    _filter_sub: Subscription,
    quick: Quick,
    sort: Col,
    sort_desc: bool,
    picked: Option<usize>,
    req_detail: Entity<MessageDetail>,
    resp_detail: Entity<MessageDetail>,
}

impl AutomatePage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let line = |ph: &str, window: &mut Window, cx: &mut Context<Self>| {
            let ph = ph.to_string();
            cx.new(|cx| InputState::new(window, cx).placeholder(ph))
        };
        let (filter, filter_sub) = ui::search_input("Filter payload, status, extract", window, cx);
        let mut this = AutomatePage {
            name: line("Name", window, cx),
            host: line("host", window, cx),
            port: line("443", window, cx),
            template: ui::code_editor(window, cx, "http"),
            list: ui::code_editor(window, cx, ""),
            num_from: line("from", window, cx),
            num_to: line("to", window, cx),
            num_step: line("step", window, cx),
            charset: line("characters", window, cx),
            min_len: line("min", window, cx),
            max_len: line("max", window, cx),
            sets: vec![SetDraft::default()],
            cur_set: 0,
            load_set: false,
            concurrency: line("10", window, cx),
            delay: line("0", window, cx),
            retries: line("0", window, cx),
            grep: line("Flag regex (optional)", window, cx),
            extract: line("Extract regex (optional)", window, cx),
            req_detail: cx.new(|cx| MessageDetail::new(true, window, cx)),
            resp_detail: cx.new(|cx| MessageDetail::new(false, window, cx)),
            filter,
            _filter_sub: filter_sub,
            quick: Quick::All,
            sort: Col::Index,
            sort_desc: false,
            picked: None,
            backend,
            sessions: Vec::new(),
            selected: None,
            tls: true,
            mode: Mode::Sniper,
            results: None,
            planned: None,
            starting: None,
            load: None,
            error: None,
        };
        this.reload(cx);
        this.listen(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.automate_sessions().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(list) => {
                        let first = list.first().map(|s| s.id);
                        this.sessions = list;
                        if this.selected.is_none()
                            || !this.sessions.iter().any(|s| Some(s.id) == this.selected)
                        {
                            this.selected = None;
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
                let alive = this.update(cx, |this, cx| match ev {
                    corvid_service::ServiceEvent::AutomateChanged { session_id } => {
                        if this.selected == Some(session_id) {
                            this.refresh_results(cx);
                        }
                        this.reload(cx);
                    }
                    corvid_service::ServiceEvent::AutomateResult { session_id, .. }
                        if this.selected == Some(session_id) =>
                    {
                        this.refresh_results(cx);
                    }
                    _ => {}
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn refresh_results(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected {
            self.results = self.backend.service().automate.results(id);
            cx.notify();
        }
    }

    /// The running task of the selected session, if any.
    fn running_task(&self) -> Option<i64> {
        let id = self.selected?;
        self.backend
            .service()
            .tasks
            .list()
            .into_iter()
            .find(|t| t.kind == TaskKind::Automate && t.subject == id)
            .map(|t| t.id)
    }

    fn is_running(&self) -> bool {
        (self.starting.is_some() && self.starting == self.selected)
            || self.results.as_ref().is_some_and(|r| r.running)
            || self.running_task().is_some()
    }

    fn open(&mut self, id: i64, cx: &mut Context<Self>) {
        if self.selected == Some(id) {
            // Re-selecting the open session keeps unsaved edits.
            return;
        }
        let Some(cfg) = self
            .sessions
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.data.clone())
        else {
            return;
        };
        self.selected = Some(id);
        self.tls = cfg.connection.is_tls;
        self.mode = cfg.mode;
        self.sets = cfg.payload_sets.iter().map(SetDraft::from_set).collect();
        if self.sets.is_empty() {
            self.sets.push(SetDraft::default());
        }
        self.cur_set = 0;
        self.load_set = true;
        self.planned = None;
        self.picked = None;
        self.load = Some(Load {
            name: cfg.name,
            host: cfg.connection.host,
            port: cfg.connection.port.to_string(),
            template: Some(String::from_utf8_lossy(&cfg.template).into_owned()),
            concurrency: cfg.concurrency.to_string(),
            delay: cfg.delay_ms.to_string(),
            retries: cfg.retries.to_string(),
            grep: cfg.grep.unwrap_or_default(),
            extract: cfg.extract.unwrap_or_default(),
        });
        self.results = self.backend.service().automate.results(id);
        self.req_detail.update(cx, |d, cx| d.clear(cx));
        self.resp_detail.update(cx, |d, cx| d.clear(cx));
        cx.notify();
    }

    /// Copy the set inputs back into `sets[cur_set]`.
    fn stash_set(&mut self, cx: &Context<Self>) {
        let v = |s: &Entity<InputState>| s.read(cx).value().to_string();
        let list = self.list.read(cx).value().to_string();
        if let Some(d) = self.sets.get_mut(self.cur_set) {
            d.list = list;
            d.from = v(&self.num_from);
            d.to = v(&self.num_to);
            d.step = v(&self.num_step);
            d.charset = v(&self.charset);
            d.min_len = v(&self.min_len);
            d.max_len = v(&self.max_len);
        }
    }

    /// Keep one draft per needed set and the current set in range, as
    /// positions are added or removed in the template.
    fn sync_sets(&mut self, cx: &Context<Self>) {
        let needed = self.sets_needed(cx);
        while self.sets.len() < needed {
            self.sets.push(SetDraft::default());
        }
        if self.cur_set >= needed {
            self.stash_set(cx);
            self.cur_set = needed - 1;
            self.load_set = true;
        }
    }

    fn switch_set(&mut self, i: usize, cx: &mut Context<Self>) {
        self.sync_sets(cx);
        self.stash_set(cx);
        self.cur_set = i.min(self.sets.len().saturating_sub(1));
        self.load_set = true;
        cx.notify();
    }

    /// Positions marked in the template right now.
    fn positions(&self, cx: &App) -> usize {
        position_count(self.template.read(cx).value().as_bytes())
    }

    /// How many payload sets the mode needs.
    fn sets_needed(&self, cx: &App) -> usize {
        match self.mode {
            Mode::Sniper | Mode::BatteringRam => 1,
            Mode::Pitchfork | Mode::ClusterBomb => self.positions(cx).max(1),
        }
    }

    fn gather(&mut self, cx: &Context<Self>) -> AutomateConfig {
        self.sync_sets(cx);
        self.stash_set(cx);
        let host = self.host.read(cx).value().trim().to_string();
        let port: u16 = self
            .port
            .read(cx)
            .value()
            .trim()
            .parse()
            .unwrap_or(if self.tls { 443 } else { 80 });
        let num = |s: &Entity<InputState>| s.read(cx).value().trim().to_string();
        let grep = num(&self.grep);
        let extract = num(&self.extract);
        let needed = self.sets_needed(cx);
        let payload_sets = self
            .sets
            .iter()
            .take(needed.max(1))
            .map(SetDraft::to_set)
            .collect();
        AutomateConfig {
            name: num(&self.name),
            connection: Connection {
                host,
                port,
                is_tls: self.tls,
                sni: None,
            },
            template: self.template.read(cx).value().as_bytes().to_vec(),
            mode: self.mode,
            payload_sets,
            concurrency: num(&self.concurrency).parse().unwrap_or(10).clamp(1, 64),
            delay_ms: num(&self.delay).parse().unwrap_or(0),
            retries: num(&self.retries).parse().unwrap_or(0).min(5),
            extract: (!extract.is_empty()).then_some(extract),
            grep: (!grep.is_empty()).then_some(grep),
        }
    }

    fn new_session(&mut self, cx: &mut Context<Self>) {
        let conn = Connection {
            host: "example.com".into(),
            port: 443,
            is_tls: true,
            sni: None,
        };
        self.create_session(
            "New attack".into(),
            conn,
            default_request("example.com"),
            cx,
        );
    }

    /// Create an Automate session from a raw request (e.g. from history) and show it in the editor.
    pub fn new_from_request(
        &mut self,
        raw: Vec<u8>,
        connection: Connection,
        cx: &mut Context<Self>,
    ) {
        let line = String::from_utf8_lossy(raw.split(|&b| b == b'\n').next().unwrap_or(&[]))
            .trim()
            .to_string();
        let mut parts = line.split_whitespace();
        let name = match (parts.next(), parts.next()) {
            (Some(m), Some(p)) => {
                let path: String = p.chars().take(60).collect();
                format!("{m} {}{path}", connection.host)
            }
            _ => "From history".to_string(),
        };
        self.create_session(name, connection, raw, cx);
    }

    fn create_session(
        &mut self,
        name: String,
        connection: Connection,
        template: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        let cfg = AutomateConfig {
            name,
            connection,
            template,
            mode: Mode::Sniper,
            payload_sets: vec![PayloadSet::List(vec![])],
            concurrency: 10,
            delay_ms: 0,
            retries: 0,
            extract: None,
            grep: None,
        };
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.create_automate_session(cfg)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| match r {
                Ok(s) => {
                    let id = s.id;
                    if !this.sessions.iter().any(|x| x.id == id) {
                        this.sessions.insert(0, s);
                    }
                    this.selected = None;
                    this.results = None;
                    this.open(id, cx);
                }
                Err(e) => {
                    this.error = Some(e.into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn save_and_run(&mut self, run: bool, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        if run && self.is_running() {
            return;
        }
        let cfg = self.gather(cx);
        if run && cfg.connection.host.is_empty() {
            self.error = Some("Set a host first".into());
            cx.notify();
            return;
        }
        let svc = self.backend.service();
        self.error = None;
        let fut = self.backend.call(async move {
            // Validates the configuration (sizes, limits) before anything is sent.
            let planned = corvid_service::automate::plan(&cfg)
                .map(|p| p.len())
                .map_err(|e| e.to_string())?;
            svc.update_automate_session(id, cfg)
                .await
                .map_err(|e| e.to_string())?;
            if run {
                if planned == 0 {
                    return Err("No payloads: the run would send nothing".to_string());
                }
                svc.start_automate(id).await.map_err(|e| e.to_string())?;
            }
            Ok::<_, String>(planned)
        });
        if run {
            self.picked = None;
            self.starting = Some(id);
        }
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if run && this.starting == Some(id) {
                    this.starting = None;
                }
                // The user may have opened another attack meanwhile.
                match r {
                    Ok(n) => this.planned = Some((id, n)),
                    Err(e) if this.selected == Some(id) => this.error = Some(e.into()),
                    Err(_) => {}
                }
                this.refresh_results(cx);
            });
        })
        .detach();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(task) = self.running_task() {
            self.backend.service().tasks.cancel(task);
        }
        self.refresh_results(cx);
    }

    fn delete(&mut self, id: i64, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.delete_automate_session(id)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let _ = fut.await;
            let _ = this.update(cx, |this, cx| {
                if this.selected == Some(id) {
                    this.selected = None;
                    this.results = None;
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    /// Wrap the template selection in `§` markers (or insert a pair at the cursor).
    fn mark_position(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.template.update(cx, |s, cx| {
            let sel = s.selected_value().to_string();
            s.replace(format!("§{sel}§"), window, cx);
        });
        cx.notify();
    }

    /// Remove every `§` marker from the template.
    fn clear_positions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.template.read(cx).value().replace('§', "");
        self.template
            .update(cx, |s, cx| s.set_value(text, window, cx));
        cx.notify();
    }

    fn apply_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(l) = self.load.take() {
            let set = |s: &Entity<InputState>, v: String, window: &mut Window, cx: &mut App| {
                s.update(cx, |s, cx| s.set_value(v, window, cx));
            };
            set(&self.name, l.name, window, cx);
            set(&self.host, l.host, window, cx);
            set(&self.port, l.port, window, cx);
            if let Some(t) = l.template {
                self.template.update(cx, |s, cx| s.set_value(t, window, cx));
            }
            set(&self.concurrency, l.concurrency, window, cx);
            set(&self.delay, l.delay, window, cx);
            set(&self.retries, l.retries, window, cx);
            set(&self.grep, l.grep, window, cx);
            set(&self.extract, l.extract, window, cx);
        }
        if std::mem::take(&mut self.load_set) {
            let d = self.sets.get(self.cur_set).cloned().unwrap_or_default();
            self.list
                .update(cx, |s, cx| s.set_value(d.list, window, cx));
            for (state, v) in [
                (&self.num_from, d.from),
                (&self.num_to, d.to),
                (&self.num_step, d.step),
                (&self.charset, d.charset),
                (&self.min_len, d.min_len),
                (&self.max_len, d.max_len),
            ] {
                state.update(cx, |s, cx| s.set_value(v, window, cx));
            }
        }
    }

    // ---- results ---------------------------------------------------------

    fn visible_entries(&self, cx: &App) -> (Vec<AutomateEntry>, Baseline) {
        let Some(r) = &self.results else {
            return (Vec::new(), Baseline::default());
        };
        let base = Baseline::of(&r.entries);
        let query = self.filter.read(cx).value().to_string();
        let mut rows: Vec<AutomateEntry> = r
            .entries
            .iter()
            .filter(|e| match self.quick {
                Quick::All => true,
                Quick::Anomalies => base.is_anomaly(e),
                Quick::Class(k) => e.status.is_some_and(|s| s / 100 == k),
                Quick::Errors => e.error.is_some(),
                Quick::Grep => e.grep_match,
            })
            .filter(|e| {
                let status = e.status.map(|s| s.to_string()).unwrap_or_default();
                let payloads = e.payloads.join(" ");
                ui::matches_query(
                    &query,
                    &[
                        &payloads,
                        &status,
                        e.extracted.as_deref().unwrap_or(""),
                        e.error.as_deref().unwrap_or(""),
                    ],
                )
            })
            .cloned()
            .collect();
        rows.sort_by(|a, b| {
            let o = match self.sort {
                Col::Index => a.index.cmp(&b.index),
                Col::Payload => a.payloads.cmp(&b.payloads),
                Col::Status => a.status.cmp(&b.status),
                Col::Length => a.length.cmp(&b.length),
                Col::Time => a.roundtrip_ms.cmp(&b.roundtrip_ms),
                Col::Grep => a.grep_match.cmp(&b.grep_match),
                Col::Extract => a.extracted.cmp(&b.extracted),
            };
            let o = o.then(a.index.cmp(&b.index));
            if self.sort_desc {
                o.reverse()
            } else {
                o
            }
        });
        (rows, base)
    }

    fn set_sort(&mut self, col: Col, cx: &mut Context<Self>) {
        if self.sort == col {
            self.sort_desc = !self.sort_desc;
        } else {
            self.sort = col;
            // Numbers read best largest-first; text and index smallest-first.
            self.sort_desc = matches!(col, Col::Length | Col::Time | Col::Grep | Col::Status);
        }
        cx.notify();
    }

    fn pick(&mut self, e: &AutomateEntry, cx: &mut Context<Self>) {
        self.picked = Some(e.index);
        let (session, index) = (self.selected, e.index);
        let Some(request_id) = e.request_id else {
            self.req_detail.update(cx, |d, cx| d.clear(cx));
            self.resp_detail.update(cx, |d, cx| d.clear(cx));
            cx.notify();
            return;
        };
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let p = ws.current().await?;
            let row = p.request(request_id).await.ok()??;
            let req = p.raw(row.raw_id).await.ok()?;
            let resp = match &row.response {
                Some(s) => p.raw(s.raw_id).await.ok(),
                None => None,
            };
            Some((req, resp))
        });
        cx.spawn(async move |this, cx| {
            let Ok(Some((req, resp))) = fut.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.selected != session || this.picked != Some(index) {
                    return;
                }
                this.req_detail
                    .update(cx, |d, cx| d.set_message(req, Some(request_id), cx));
                this.resp_detail.update(cx, |d, cx| match resp {
                    Some(bytes) => d.set_message(bytes, Some(request_id), cx),
                    None => d.clear(cx),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn copy_csv(&mut self, cx: &mut Context<Self>) {
        let (rows, _) = self.visible_entries(cx);
        let esc = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        let mut out =
            String::from("index,payloads,status,length,time_ms,grep,extracted,error,request_id\n");
        for e in rows {
            out.push_str(&format!(
                "{},{},{},{},{},{},{},{},{}\n",
                e.index,
                esc(&e.payloads.join(" | ")),
                e.status.map(|s| s.to_string()).unwrap_or_default(),
                e.length,
                e.roundtrip_ms,
                e.grep_match,
                esc(e.extracted.as_deref().unwrap_or("")),
                esc(e.error.as_deref().unwrap_or("")),
                e.request_id.map(|i| i.to_string()).unwrap_or_default(),
            ));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(out));
    }

    fn results_table(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (rows, base) = self.visible_entries(cx);
        let total = self.results.as_ref().map_or(0, |r| r.entries.len());
        let anomalies = self.results.as_ref().map_or(0, |r| {
            r.entries.iter().filter(|e| base.is_anomaly(e)).count()
        });
        let show_extract = self.results.as_ref().is_some_and(|r| {
            r.entries
                .iter()
                .any(|e| e.extracted.is_some() || e.error.is_some())
        });
        let sort = self.sort;
        let desc = self.sort_desc;
        let head_cell = |id: &'static str,
                         label: &'static str,
                         col: Col,
                         w: Option<f32>,
                         cx: &mut Context<Self>| {
            let active = sort == col;
            let el = div()
                .id(id)
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .hover(|s| s.text_color(c(theme::FG)))
                .when(active, |d| d.text_color(c(theme::ACCENT)))
                .child(label)
                .when(active, |d| {
                    d.child(ui::icon(
                        if desc {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronUp
                        },
                        11.,
                        theme::ACCENT,
                    ))
                })
                .on_click(cx.listener(move |this, _, _, cx| this.set_sort(col, cx)));
            match w {
                Some(w) => el.w(px(w)).flex_shrink_0(),
                None => el.flex_1().min_w(px(80.)),
            }
        };
        let head = h_flex()
            .px_3()
            .h(px(28.))
            .gap_3()
            .bg(c(theme::BG_1))
            .text_xs()
            .text_color(c(theme::FG_DIM))
            .border_b_1()
            .border_color(c(theme::LINE))
            .child(head_cell("h-idx", "#", Col::Index, Some(48.), cx))
            .child(head_cell("h-pay", "Payload", Col::Payload, None, cx))
            .child(head_cell("h-st", "Status", Col::Status, Some(60.), cx))
            .child(head_cell("h-len", "Length", Col::Length, Some(84.), cx))
            .child(head_cell("h-time", "Time", Col::Time, Some(64.), cx))
            .child(head_cell("h-grep", "Flag", Col::Grep, Some(40.), cx))
            .when(show_extract, |el| {
                el.child(
                    head_cell("h-ext", "Extract", Col::Extract, Some(140.), cx)
                        .flex_shrink(1.)
                        .min_w_0(),
                )
            });

        let picked = self.picked;
        let body: Vec<AnyElement> = rows
            .into_iter()
            .map(|e| {
                let anomaly = base.is_anomaly(&e);
                let active = picked == Some(e.index);
                let delta = e.length as i64 - base.length as i64;
                let request_id = e.request_id;
                let entry = e.clone();
                h_flex()
                    .id(("arow", e.index))
                    .relative()
                    .px_3()
                    .h(px(26.))
                    .gap_3()
                    .text_xs()
                    .cursor_pointer()
                    .border_b_1()
                    .border_color(c(theme::LINE))
                    // Rows unlike the typical response get a bar on the left edge.
                    .when(anomaly, |d| {
                        d.child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom_0()
                                .w(px(3.))
                                .bg(c(theme::WARN)),
                        )
                    })
                    .when(active, |d| d.bg(ca(theme::ACCENT, 0.12)))
                    .when(!active, |d| d.hover(|s| s.bg(c(theme::BG_2))))
                    .on_click(cx.listener(move |this, _, _, cx| this.pick(&entry, cx)))
                    .context_menu(move |menu, _, _| match request_id {
                        Some(id) => ui::request_menu(menu, id),
                        None => menu,
                    })
                    .child(
                        div()
                            .w(px(48.))
                            .flex_shrink_0()
                            .text_color(c(theme::FG_DIM))
                            .child(e.index.to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(80.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .font_family("monospace")
                            .child(if e.payloads.iter().all(String::is_empty) {
                                "(empty)".to_string()
                            } else {
                                e.payloads.join(" · ")
                            }),
                    )
                    .child(div().w(px(60.)).flex_shrink_0().child(match &e.error {
                        Some(_) => ui::tag("ERR", c(theme::ERR)).into_any_element(),
                        None => ui::status_badge(e.status.map(i64::from)).into_any_element(),
                    }))
                    .child(
                        h_flex()
                            .w(px(84.))
                            .flex_shrink_0()
                            .gap_1()
                            .child(e.length.to_string())
                            .when(delta != 0 && e.error.is_none(), |d| {
                                d.child(
                                    div()
                                        .text_color(c(if delta > 0 {
                                            theme::OK
                                        } else {
                                            theme::WARN
                                        }))
                                        .child(format!("{delta:+}")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w(px(64.))
                            .flex_shrink_0()
                            .text_color(c(theme::FG_DIM))
                            .child(format!("{} ms", e.roundtrip_ms)),
                    )
                    .child(div().w(px(40.)).flex_shrink_0().when(e.grep_match, |d| {
                        d.child(ui::icon(IconName::Check, 13., theme::OK))
                    }))
                    .when(show_extract, |el| {
                        el.child(
                            div()
                                .w(px(140.))
                                .flex_shrink(1.)
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_color(c(theme::FG_DIM))
                                .child(e.error.clone().or(e.extracted.clone()).unwrap_or_default()),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        let quick = self.quick;
        let chip = |id: &'static str, label: String, q: Quick, cx: &mut Context<Self>| {
            ui::chip(id, label, quick == q).on_click(cx.listener(move |this, _, _, cx| {
                this.quick = q;
                cx.notify();
            }))
        };
        let count_of = |f: &dyn Fn(&AutomateEntry) -> bool| {
            self.results
                .as_ref()
                .map_or(0, |r| r.entries.iter().filter(|e| f(e)).count())
        };
        let filters = ui::toolbar()
            .child(chip("q-all", format!("All {total}"), Quick::All, cx))
            .child(chip(
                "q-anom",
                format!("Anomalies {anomalies}"),
                Quick::Anomalies,
                cx,
            ))
            .children(
                [(2u16, "q-2"), (3, "q-3"), (4, "q-4"), (5, "q-5")]
                    .into_iter()
                    .filter_map(|(k, id)| {
                        let n = count_of(&|e| e.status.is_some_and(|s| s / 100 == k));
                        (n > 0).then_some((k, id, n))
                    })
                    .map(|(k, id, n)| chip(id, format!("{k}xx {n}"), Quick::Class(k), cx))
                    .collect::<Vec<_>>(),
            )
            .when(count_of(&|e| e.error.is_some()) > 0, |el| {
                let n = count_of(&|e| e.error.is_some());
                el.child(chip("q-err", format!("Errors {n}"), Quick::Errors, cx))
            })
            .when(count_of(&|e| e.grep_match) > 0, |el| {
                let n = count_of(&|e| e.grep_match);
                el.child(chip("q-grep", format!("Flagged {n}"), Quick::Grep, cx))
            })
            .child(div().flex_1())
            .child(
                div()
                    .w(px(220.))
                    .child(Input::new(&self.filter).small().cleanable(true)),
            )
            .child(
                Button::new("csv")
                    .icon(IconName::Copy)
                    .ghost()
                    .small()
                    .tooltip("Copy the shown rows as CSV")
                    .disabled(total == 0)
                    .on_click(cx.listener(|this, _, _, cx| this.copy_csv(cx))),
            );

        let empty = body.is_empty();
        v_flex()
            .size_full()
            .child(filters)
            .when(total > 0, |el| {
                el.child(
                    h_flex()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .text_xs()
                        .text_color(c(theme::FG_FAINT))
                        .border_b_1()
                        .border_color(c(theme::LINE))
                        .child(format!(
                            "Typical response: {} · {} bytes. Rows that differ are marked on the left.",
                            base.status.map_or("no status".to_string(), |s| s.to_string()),
                            base.length
                        )),
                )
            })
            .child(head)
            .child(
                div()
                    .id("ares")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(if empty {
                        if total == 0 {
                            ui::empty_state(
                                IconName::Table,
                                "No results yet",
                                "Press Start to send the template with every payload. Each request becomes a row here.",
                            )
                            .into_any_element()
                        } else {
                            ui::empty_state(IconName::Search, "No matching rows", "Change the filter to see more results.")
                                .into_any_element()
                        }
                    } else {
                        v_flex().children(body).into_any_element()
                    }),
            )
    }

    fn results_area(&self, wide: bool, cx: &mut Context<Self>) -> AnyElement {
        let detail = h_resizable("automate-detail")
            .child(
                resizable_panel().child(
                    v_flex()
                        .size_full()
                        .border_r_1()
                        .border_color(c(theme::LINE))
                        .child(ui::section("Request"))
                        .child(div().flex_1().min_h_0().child(self.req_detail.clone())),
                ),
            )
            .child(
                resizable_panel().child(
                    v_flex()
                        .size_full()
                        .child(ui::section("Response"))
                        .child(div().flex_1().min_h_0().child(self.resp_detail.clone())),
                ),
            );
        let side = if self.picked.is_some() {
            detail.into_any_element()
        } else {
            ui::empty_state(
                IconName::MousePointerClick,
                "Pick a row",
                "Click a result to see the request that was sent and the response. Right-click for Send to.",
            )
            .into_any_element()
        };
        let table = self.results_table(cx).into_any_element();
        if wide {
            h_resizable("automate-results")
                .child(resizable_panel().child(table))
                .child(resizable_panel().size(px(460.)).child(side))
                .into_any_element()
        } else if self.picked.is_none() {
            table
        } else {
            v_resizable("automate-results-v")
                .child(resizable_panel().child(table))
                .child(
                    resizable_panel().size(px(240.)).child(
                        div()
                            .size_full()
                            .border_t_1()
                            .border_color(c(theme::LINE))
                            .child(side),
                    ),
                )
                .into_any_element()
        }
    }

    // ---- editor ----------------------------------------------------------

    fn set_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let needed = self.sets_needed(cx);
        let cur = self.cur_set.min(needed - 1);
        let kind = self.sets.get(cur).map_or(SetKind::List, |d| d.kind);
        let tabs = h_flex().gap_1().flex_wrap().children((0..needed).map(|i| {
            let label = match self.sets.get(i) {
                Some(d) if needed > 1 => format!("Set {} · {}", i + 1, d.summary()),
                Some(d) => d.summary(),
                None => format!("Set {}", i + 1),
            };
            ui::chip(("set", i), label, i == cur)
                .on_click(cx.listener(move |this, _, _, cx| this.switch_set(i, cx)))
        }));
        let kinds = h_flex()
            .gap_1()
            .children(SET_KINDS.iter().map(|&(k, label)| {
                Button::new(SharedString::from(format!("kind-{label}")))
                    .label(label)
                    .xsmall()
                    .when(k == kind, |b| b.primary())
                    .when(k != kind, |b| b.ghost())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.stash_set(cx);
                        let i = this.cur_set;
                        if let Some(d) = this.sets.get_mut(i) {
                            d.kind = k;
                        }
                        cx.notify();
                    }))
            }));
        let field = |label: &'static str, state: &Entity<InputState>, w: f32| {
            v_flex()
                .gap_1()
                .child(ui::caption(label))
                .child(div().w(px(w)).child(Input::new(state).small()))
        };
        let body = match kind {
            SetKind::List => v_flex()
                .flex_1()
                .min_h_0()
                .child(ui::caption("One payload per line").px_2().py_1())
                .child(ui::editor(&self.list, false))
                .into_any_element(),
            SetKind::Numbers => v_flex()
                .p_2()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .child(field("From", &self.num_from, 80.))
                        .child(field("To", &self.num_to, 80.))
                        .child(field("Step", &self.num_step, 60.)),
                )
                .child(ui::caption("Every number from From to To, counting by Step (negative counts down)."))
                .into_any_element(),
            SetKind::Brute => v_flex()
                .p_2()
                .gap_2()
                .child(field("Characters", &self.charset, 240.))
                .child(
                    h_flex()
                        .gap_2()
                        .child(field("Min length", &self.min_len, 70.))
                        .child(field("Max length", &self.max_len, 70.)),
                )
                .child(ui::caption(format!(
                    "Every string of the characters, lengths min to max (at most {MAX_BRUTE_LEN}). Large sets are refused before sending."
                )))
                .into_any_element(),
            SetKind::Null => v_flex()
                .p_2()
                .child(ui::caption("One empty payload: sends the request once per position with the marked text removed."))
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .child(ui::section("Payloads"))
            .child(tabs.px_2().pt_1())
            .child(h_flex().px_2().py_1().child(kinds))
            .child(body)
    }

    fn panel(&self, wide: bool, cx: &mut Context<Self>) -> AnyElement {
        if self.selected.is_none() {
            return ui::empty_state(
                IconName::Zap,
                "No attack yet",
                "Press New, or right-click a request anywhere and choose Send to Automate. Mark positions with §, pick payloads, then Start.",
            )
            .into_any_element();
        }
        let tls = self.tls;
        let mode = self.mode;
        let running = self.is_running();
        let positions = self.positions(cx);
        let (done, total) = self.results.as_ref().map_or((0, 0), |r| (r.done, r.total));
        let frac = if total > 0 {
            done as f32 / total as f32
        } else {
            0.0
        };
        let status_line = if running {
            format!("Running · {done}/{total}")
        } else if total > 0 {
            if done < total {
                format!("Stopped · {done}/{total}")
            } else {
                format!("Finished · {done}/{total}")
            }
        } else {
            match self.planned {
                Some((sid, n)) if Some(sid) == self.selected => format!("{n} requests planned"),
                _ => String::new(),
            }
        };
        let top = ui::toolbar()
            .child(div().w(px(180.)).child(Input::new(&self.name).small()))
            .child(ui::caption("Target"))
            .child(
                Button::new("tls")
                    .label(if tls { "https" } else { "http" })
                    .xsmall()
                    .when(tls, |b| b.primary())
                    .when(!tls, |b| b.ghost())
                    .tooltip("Toggle TLS")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.tls = !this.tls;
                        cx.notify();
                    })),
            )
            .child(div().w(px(180.)).child(Input::new(&self.host).small()))
            .child(div().w(px(76.)).child(Input::new(&self.port).small()))
            .child(div().flex_1())
            .when(total > 0 || running, |el| {
                el.child(div().w(px(120.)).child(ui::meter(
                    frac,
                    if running { theme::ACCENT } else { theme::OK },
                )))
            })
            .child(
                div()
                    .text_xs()
                    .text_color(c(theme::FG_DIM))
                    .child(status_line),
            )
            .child(
                Button::new("save")
                    .icon(IconName::Save)
                    .label("Save")
                    .small()
                    .ghost()
                    .tooltip("Save and count the requests this run would send")
                    .on_click(cx.listener(|this, _, _, cx| this.save_and_run(false, cx))),
            )
            .child(if running {
                Button::new("stop")
                    .icon(IconName::CircleStop)
                    .label("Stop")
                    .small()
                    .danger()
                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
            } else {
                Button::new("start")
                    .icon(IconName::Play)
                    .label("Start")
                    .small()
                    .primary()
                    .tooltip("Save and send every request (Ctrl Enter)")
                    .on_click(cx.listener(|this, _, _, cx| this.save_and_run(true, cx)))
            });

        let options = h_flex()
            .gap_2()
            .px_2()
            .py_1()
            .items_center()
            .flex_wrap()
            .bg(c(theme::BG_1))
            .border_b_1()
            .border_color(c(theme::LINE))
            .child(ui::caption("Mode"))
            .children(MODES.iter().map(|&m| {
                let active = m == mode;
                Button::new(SharedString::from(mode_label(m)))
                    .label(mode_label(m))
                    .xsmall()
                    .tooltip(mode_help(m))
                    .when(active, |b| b.primary())
                    .when(!active, |b| b.ghost())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.stash_set(cx);
                        this.mode = m;
                        let need = this.sets_needed(cx);
                        while this.sets.len() < need {
                            this.sets.push(SetDraft::default());
                        }
                        if this.cur_set >= need {
                            this.cur_set = 0;
                            this.load_set = true;
                        }
                        cx.notify();
                    }))
            }))
            .child(div().flex_1())
            .child(ui::caption("Threads"))
            .child(
                div()
                    .w(px(48.))
                    .child(Input::new(&self.concurrency).small()),
            )
            .child(ui::caption("Delay ms"))
            .child(div().w(px(56.)).child(Input::new(&self.delay).small()))
            .child(ui::caption("Retries"))
            .child(div().w(px(40.)).child(Input::new(&self.retries).small()))
            .child(div().w(px(150.)).child(Input::new(&self.grep).small()))
            .child(div().w(px(150.)).child(Input::new(&self.extract).small()));

        let template_head = ui::section_with(
            format!(
                "Template · {positions} position{}",
                if positions == 1 { "" } else { "s" }
            ),
            h_flex()
                .gap_1()
                .child(
                    Button::new("mark")
                        .label("Add §")
                        .xsmall()
                        .ghost()
                        .tooltip("Wrap the selection in § markers")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.mark_position(window, cx)),
                        ),
                )
                .child(
                    Button::new("unmark")
                        .label("Clear §")
                        .xsmall()
                        .ghost()
                        .tooltip("Remove every § marker")
                        .disabled(positions == 0)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.clear_positions(window, cx)),
                        ),
                ),
        );

        v_flex()
            .size_full()
            .child(top)
            .child(ui::error_banner(&self.error))
            .child(options)
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("automate-split")
                        .child(
                            resizable_panel().child(
                                h_resizable("automate-editor")
                                    .child(
                                        resizable_panel().child(
                                            v_flex()
                                                .size_full()
                                                .border_r_1()
                                                .border_color(c(theme::LINE))
                                                .child(template_head)
                                                .child(ui::editor(&self.template, false)),
                                        ),
                                    )
                                    .child(
                                        resizable_panel().size(px(320.)).child(self.set_editor(cx)),
                                    ),
                            ),
                        )
                        .child(
                            resizable_panel()
                                .size(px(if wide { 320. } else { 460. }))
                                .child(self.results_area(wide, cx)),
                        ),
                ),
            )
            .into_any_element()
    }
}

impl Render for AutomatePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.load.is_none() {
            self.sync_sets(cx);
        }
        self.apply_load(window, cx);
        // Below this width the request/response pane goes under the table.
        let wide = window.viewport_size().width > px(1400.);
        let rows = self.sessions.iter().map(|s| {
            let id = s.id;
            let active = self.selected == Some(id);
            let name = s.name.clone();
            let running = self
                .backend
                .service()
                .automate
                .results(id)
                .is_some_and(|r| r.running);
            ui::list_row(
                ("attack", id as usize),
                if running { IconName::Loader } else { IconName::Zap },
                s.name.clone(),
                Some(mode_label(s.mode).into()),
                active,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.open(id, cx)))
            .child(
                Button::new(("x", id as usize))
                    .icon(IconName::X)
                    .ghost()
                    .xsmall()
                    .tooltip("Delete attack")
                    .on_click(cx.listener(move |_this, _, window, cx| {
                        ui::confirm(
                            window,
                            cx,
                            format!("Delete {name}?"),
                            "The attack and its settings are removed. Sent requests stay in History.",
                            "Delete",
                            move |this, _, cx| this.delete(id, cx),
                        );
                    })),
            )
        });
        let side = v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(ui::caption(format!("{} attacks", self.sessions.len())))
                    .child(div().flex_1())
                    .child(
                        Button::new("new")
                            .icon(IconName::Plus)
                            .label("New")
                            .small()
                            .tooltip("New Automate attack")
                            .on_click(cx.listener(|this, _, _, cx| this.new_session(cx))),
                    ),
            )
            .child(
                div()
                    .id("aslist")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(v_flex().children(rows)),
            );
        div()
            .size_full()
            .key_context("Automate")
            .on_action(cx.listener(|this, _: &AutomateStart, _, cx| {
                if !this.is_running() {
                    this.save_and_run(true, cx)
                }
            }))
            .child(ui::page_split(
                "automate",
                220.,
                true,
                side,
                self.panel(wide, cx),
                cx,
            ))
    }
}
