//! Domain services shared by the GraphQL API and the desktop app: scopes, filter
//! presets, environments, findings, replay, intercept, match & replace, sitemap,
//! automate and the passive scanner.
//!
//! Every mutation emits a [`ServiceEvent`] so that every front end stays in sync.

pub mod agent;
pub mod ai;
pub mod ai_context;
pub mod ai_store;
pub mod ai_stream;
pub mod ai_tasks;
pub mod automate;
pub mod bundle;
pub mod decoder;
pub mod dns;
pub mod env;
pub mod files;
pub mod har;
pub mod hooks;
pub mod intel;
pub mod intercept;
pub mod mcp_client;
pub mod model;
pub mod oob;
pub mod paramdiscovery;
pub mod plugins;
pub mod replay;
pub mod report;
pub mod scanner;
pub mod scope;
pub mod sequencer;
pub mod sitemap;
pub mod streamql;
pub mod tamper;
pub mod tools;
mod tools_ext;
pub mod transparent;
pub mod upstream;
pub mod workflow;
pub mod ws;

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use corvid_proxy::Proxy;
use corvid_store::{FindingRow, NewFinding, Project, Stored, Workspace};
use tokio::sync::broadcast;

pub use model::*;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Store(#[from] corvid_store::Error),
    #[error("no project is selected")]
    NoProject,
    #[error("unknown id {0}")]
    UnknownId(String),
    #[error("name {0:?} is already taken")]
    NameTaken(String),
    #[error("alias {0:?} is already taken")]
    AliasTaken(String),
    #[error("invalid HTTPQL query: {0}")]
    Httpql(#[from] corvid_httpql::Error),
    #[error(transparent)]
    Tamper(#[from] tamper::TamperError),
    #[error("{0}")]
    Invalid(String),
    #[error("upstream error: {0}")]
    Upstream(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, Clone, PartialEq)]
pub enum ServiceEvent {
    ScopesChanged,
    FilterPresetsChanged,
    EnvironmentsChanged,
    FindingCreated { id: i64 },
    FindingsChanged,
    TamperChanged,
    ReplayChanged,
    ReplayEntryCreated { session_id: i64, entry_id: i64 },
    InterceptQueueChanged,
    InterceptOptionsChanged,
    AutomateChanged { session_id: i64 },
    AutomateResult { session_id: i64, task_id: i64 },
    TasksChanged,
    ProjectChanged,
    WsStreamsChanged,
    WsMessage { stream_id: i64, message_id: i64 },
    HostedFilesChanged,
    WorkflowsChanged,
    WorkflowRunFinished { workflow_id: i64, task_id: i64 },
    PluginsChanged,
    UpstreamProxiesChanged,
    TransparentProxyChanged,
    OobConfigChanged,
    OobInteraction { id: i64 },
    AiConfigChanged,
    DnsOverridesChanged,
}

/// Cached per-project state read on the proxy hot path.
#[derive(Default)]
pub struct Snapshot {
    pub project_id: String,
    pub presets: HashMap<String, String>,
    pub tamper: Vec<Stored<TamperRule>>,
    pub intercept: InterceptOptions,
    pub intercept_running: bool,
    pub scopes: HashMap<i64, Scope>,
    pub scanner_enabled: bool,
}

impl Snapshot {
    pub fn preset(&self, alias: &str) -> Option<String> {
        self.presets.get(alias).cloned()
    }
}

pub struct Service {
    pub workspace: Arc<Workspace>,
    pub proxy: Arc<Proxy>,
    events: broadcast::Sender<ServiceEvent>,
    snapshot: RwLock<Option<Arc<Snapshot>>>,
    /// Bumped by every invalidation, so a rebuild that raced with one is not cached.
    snapshot_gen: std::sync::atomic::AtomicU64,
    pub intercept: intercept::Queue,
    pub automate: automate::Runner,
    pub tasks: replay::Tasks,
    /// Running OOB interaction listeners (DNS + HTTP), if enabled.
    oob: std::sync::Mutex<Option<oob::OobListeners>>,
    /// Live WebSocket streams that accept injected (replayed) messages.
    pub(crate) ws_live: ws::LiveStreams,
    /// Recent active-workflow runs.
    pub(crate) workflow_runs: workflow::Runs,
}

impl Service {
    /// Create the service and install its proxy hooks.
    pub fn new(workspace: Arc<Workspace>, proxy: Arc<Proxy>) -> Arc<Self> {
        let (events, _) = broadcast::channel(4096);
        let svc = Arc::new(Service {
            workspace,
            proxy: proxy.clone(),
            events,
            snapshot: RwLock::new(None),
            snapshot_gen: Default::default(),
            intercept: intercept::Queue::default(),
            automate: automate::Runner::default(),
            tasks: replay::Tasks::default(),
            oob: std::sync::Mutex::new(None),
            ws_live: Default::default(),
            workflow_runs: Default::default(),
        });
        proxy.set_hooks(Arc::new(hooks::ServiceHooks(Arc::downgrade(&svc))));
        scanner::spawn(&svc);
        svc
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ServiceEvent> {
        self.events.subscribe()
    }

    pub fn emit(&self, ev: ServiceEvent) {
        let _ = self.events.send(ev);
    }

    pub async fn project(&self) -> Result<Arc<Project>> {
        self.workspace.current().await.ok_or(Error::NoProject)
    }

    /// Drop the cache (after a change or a project switch).
    pub fn invalidate(&self) {
        let mut g = self.snapshot.write().expect("snapshot lock");
        self.snapshot_gen
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *g = None;
    }

    pub async fn select_project(&self, id: &str) -> Result<()> {
        self.workspace.select_project(id).await?;
        self.intercept.forward_all();
        self.invalidate();
        self.emit(ServiceEvent::ProjectChanged);
        Ok(())
    }

    /// The current project's cached state, rebuilt when stale.
    pub async fn snapshot(&self) -> Result<Arc<Snapshot>> {
        let project = self.project().await?;
        if let Some(s) = self.snapshot.read().expect("snapshot lock").as_ref() {
            if s.project_id == project.id {
                return Ok(s.clone());
            }
        }
        let generation = self.snapshot_gen.load(std::sync::atomic::Ordering::SeqCst);
        let presets = project
            .docs::<FilterPreset>()
            .await?
            .into_iter()
            .map(|p| (p.data.alias, p.data.clause))
            .collect();
        let mut tamper: Vec<Stored<TamperRule>> = project
            .docs::<TamperRule>()
            .await?
            .into_iter()
            .filter(|r| r.enabled)
            .collect();
        tamper.sort_by_key(|r| (r.rank, r.id));
        let scopes = project
            .docs::<Scope>()
            .await?
            .into_iter()
            .map(|s| (s.id, s.data))
            .collect();
        let snap = Arc::new(Snapshot {
            project_id: project.id.clone(),
            presets,
            tamper,
            intercept: self.intercept_options_of(&project).await?,
            intercept_running: project.kv_get("intercept.status").await?.as_deref()
                == Some("RUNNING"),
            scopes,
            scanner_enabled: project.kv_get("scanner.enabled").await?.as_deref() != Some("false"),
        });
        // Only cache it if nothing was invalidated while we were reading (across the
        // awaits above); otherwise a stale rebuild would overwrite a newer invalidate.
        let mut g = self.snapshot.write().expect("snapshot lock");
        if self.snapshot_gen.load(std::sync::atomic::Ordering::SeqCst) == generation {
            *g = Some(snap.clone());
        }
        Ok(snap)
    }

    /// Resolver for `preset:"alias"` in HTTPQL.
    pub async fn presets(&self) -> Result<impl Fn(&str) -> Option<String> + Sync + Send + use<>> {
        let s = self.snapshot().await?;
        Ok(move |alias: &str| s.preset(alias))
    }

    // ---- scopes ------------------------------------------------------------------------------

    pub async fn scopes(&self) -> Result<Vec<Stored<Scope>>> {
        Ok(self.project().await?.docs().await?)
    }

    pub async fn scope(&self, id: i64) -> Result<Option<Stored<Scope>>> {
        Ok(self.project().await?.doc(id).await?)
    }

    pub async fn save_scope(&self, id: Option<i64>, scope: Scope) -> Result<Stored<Scope>> {
        scope::validate(&scope)?;
        let p = self.project().await?;
        let out = match id {
            Some(id) => p
                .update_doc(id, &scope)
                .await
                .map_err(|e| not_found(e, id))?,
            None => p.insert_doc(&scope).await?,
        };
        self.changed(ServiceEvent::ScopesChanged);
        Ok(out)
    }

    pub async fn rename_scope(&self, id: i64, name: &str) -> Result<Stored<Scope>> {
        let mut s = self
            .scope(id)
            .await?
            .ok_or_else(|| Error::UnknownId(id.to_string()))?
            .data;
        s.name = name.to_string();
        self.save_scope(Some(id), s).await
    }

    pub async fn delete_scope(&self, id: i64) -> Result<bool> {
        let ok = self.project().await?.delete_doc::<Scope>(id).await?;
        self.changed(ServiceEvent::ScopesChanged);
        Ok(ok)
    }

    pub async fn in_scope(&self, scope_id: i64, host: &str, path: &str) -> Result<bool> {
        let s = self.snapshot().await?;
        Ok(s.scopes
            .get(&scope_id)
            .is_none_or(|sc| scope::matches(sc, host, path)))
    }

    // ---- filter presets ----------------------------------------------------------------------

    pub async fn filter_presets(&self) -> Result<Vec<Stored<FilterPreset>>> {
        Ok(self.project().await?.docs().await?)
    }

    pub async fn save_filter_preset(
        &self,
        id: Option<i64>,
        f: FilterPreset,
    ) -> Result<Stored<FilterPreset>> {
        if f.kind == QueryKind::Httpql {
            corvid_httpql::parse(&f.clause)?;
        }
        let p = self.project().await?;
        for other in p.docs::<FilterPreset>().await? {
            if Some(other.id) == id {
                continue;
            }
            if other.name == f.name {
                return Err(Error::NameTaken(f.name));
            }
            if other.alias == f.alias {
                return Err(Error::AliasTaken(f.alias));
            }
        }
        let out = match id {
            Some(id) => p.update_doc(id, &f).await.map_err(|e| not_found(e, id))?,
            None => p.insert_doc(&f).await?,
        };
        self.changed(ServiceEvent::FilterPresetsChanged);
        Ok(out)
    }

    pub async fn delete_filter_preset(&self, id: i64) -> Result<bool> {
        let ok = self.project().await?.delete_doc::<FilterPreset>(id).await?;
        self.changed(ServiceEvent::FilterPresetsChanged);
        Ok(ok)
    }

    // ---- findings ----------------------------------------------------------------------------

    pub async fn create_finding(&self, f: NewFinding) -> Result<Option<FindingRow>> {
        let p = self.project().await?;
        let row = p
            .insert_finding(&f)
            .await
            .map_err(|e| not_found(e, f.request_id))?;
        if let Some(r) = &row {
            self.emit(ServiceEvent::FindingCreated { id: r.id });
        }
        Ok(row)
    }

    pub async fn delete_findings(
        &self,
        ids: Option<&[i64]>,
        reporter: Option<&str>,
    ) -> Result<Vec<i64>> {
        let out = self.project().await?.delete_findings(ids, reporter).await?;
        self.emit(ServiceEvent::FindingsChanged);
        Ok(out)
    }

    pub async fn update_finding(
        &self,
        id: i64,
        title: Option<&str>,
        description: Option<&str>,
        hidden: Option<bool>,
    ) -> Result<Option<FindingRow>> {
        let out = self
            .project()
            .await?
            .update_finding(id, title, description, hidden)
            .await?;
        self.emit(ServiceEvent::FindingsChanged);
        Ok(out)
    }

    /// Set the severity and/or status of a finding.
    pub async fn set_finding_triage(
        &self,
        id: i64,
        severity: Option<&str>,
        status: Option<&str>,
    ) -> Result<Option<FindingRow>> {
        let out = self
            .project()
            .await?
            .set_finding_triage(id, severity, status)
            .await
            .map_err(|e| match e {
                corvid_store::Error::Conflict(m) => Error::Invalid(m),
                e => e.into(),
            })?;
        self.emit(ServiceEvent::FindingsChanged);
        Ok(out)
    }

    pub async fn hide_findings(
        &self,
        ids: Option<&[i64]>,
        reporter: Option<&str>,
    ) -> Result<Vec<FindingRow>> {
        let out = self.project().await?.hide_findings(ids, reporter).await?;
        self.emit(ServiceEvent::FindingsChanged);
        Ok(out)
    }

    // ---- tamper ------------------------------------------------------------------------------

    pub async fn tamper_collections(
        &self,
    ) -> Result<Vec<(Stored<TamperCollection>, Vec<Stored<TamperRule>>)>> {
        let p = self.project().await?;
        let mut rules = p.docs::<TamperRule>().await?;
        rules.sort_by_key(|r| (r.rank, r.id));
        let mut cols = p.docs::<TamperCollection>().await?;
        if cols.is_empty() {
            cols.push(
                p.insert_doc(&TamperCollection {
                    name: "Default".into(),
                })
                .await?,
            );
        }
        Ok(cols
            .into_iter()
            .map(|c| {
                let r = rules
                    .iter()
                    .filter(|r| r.collection_id == c.id)
                    .cloned()
                    .collect();
                (c, r)
            })
            .collect())
    }

    pub async fn save_tamper_collection(
        &self,
        id: Option<i64>,
        name: &str,
    ) -> Result<Stored<TamperCollection>> {
        let p = self.project().await?;
        let c = TamperCollection { name: name.into() };
        let out = match id {
            Some(id) => p.update_doc(id, &c).await.map_err(|e| not_found(e, id))?,
            None => p.insert_doc(&c).await?,
        };
        self.changed(ServiceEvent::TamperChanged);
        Ok(out)
    }

    pub async fn delete_tamper_collection(&self, id: i64) -> Result<bool> {
        let p = self.project().await?;
        for r in p.docs::<TamperRule>().await? {
            if r.collection_id == id {
                p.delete_doc::<TamperRule>(r.id).await?;
            }
        }
        let ok = p.delete_doc::<TamperCollection>(id).await?;
        self.changed(ServiceEvent::TamperChanged);
        Ok(ok)
    }

    pub async fn tamper_rule(&self, id: i64) -> Result<Option<Stored<TamperRule>>> {
        Ok(self.project().await?.doc(id).await?)
    }

    pub async fn save_tamper_rule(
        &self,
        id: Option<i64>,
        mut rule: TamperRule,
    ) -> Result<Stored<TamperRule>> {
        tamper::validate(rule.section, &rule.operation)?;
        if let Some(c) = rule.condition.as_deref().filter(|c| !c.trim().is_empty()) {
            corvid_httpql::parse(c)?;
        }
        let p = self.project().await?;
        if p.doc::<TamperCollection>(rule.collection_id)
            .await?
            .is_none()
        {
            return Err(Error::UnknownId(rule.collection_id.to_string()));
        }
        let out = match id {
            Some(id) => {
                let old = p
                    .doc::<TamperRule>(id)
                    .await?
                    .ok_or_else(|| Error::UnknownId(id.to_string()))?;
                rule.rank = old.rank;
                p.update_doc(id, &rule).await?
            }
            None => {
                rule.rank = p
                    .docs::<TamperRule>()
                    .await?
                    .iter()
                    .map(|r| r.rank)
                    .max()
                    .unwrap_or(0)
                    + 1;
                p.insert_doc(&rule).await?
            }
        };
        self.changed(ServiceEvent::TamperChanged);
        Ok(out)
    }

    pub async fn toggle_tamper_rule(&self, id: i64, enabled: bool) -> Result<Stored<TamperRule>> {
        let p = self.project().await?;
        let mut r = p
            .doc::<TamperRule>(id)
            .await?
            .ok_or_else(|| Error::UnknownId(id.to_string()))?
            .data;
        r.enabled = enabled;
        let out = p.update_doc(id, &r).await?;
        self.changed(ServiceEvent::TamperChanged);
        Ok(out)
    }

    pub async fn delete_tamper_rule(&self, id: i64) -> Result<bool> {
        let ok = self.project().await?.delete_doc::<TamperRule>(id).await?;
        self.changed(ServiceEvent::TamperChanged);
        Ok(ok)
    }

    pub async fn move_tamper_rule(
        &self,
        id: i64,
        before: Option<i64>,
        collection_id: Option<i64>,
    ) -> Result<()> {
        let p = self.project().await?;
        let mut rules = p.docs::<TamperRule>().await?;
        rules.sort_by_key(|r| (r.rank, r.id));
        let Some(pos) = rules.iter().position(|r| r.id == id) else {
            return Err(Error::UnknownId(id.to_string()));
        };
        let mut moving = rules.remove(pos);
        if let Some(c) = collection_id {
            moving.data.collection_id = c;
        }
        let at = before
            .and_then(|b| rules.iter().position(|r| r.id == b))
            .unwrap_or(rules.len());
        rules.insert(at, moving);
        for (i, r) in rules.iter_mut().enumerate() {
            r.data.rank = i as i64 + 1;
            p.update_doc(r.id, &r.data).await?;
        }
        self.changed(ServiceEvent::TamperChanged);
        Ok(())
    }

    fn changed(&self, ev: ServiceEvent) {
        self.invalidate();
        self.emit(ev);
    }
}

fn not_found(e: corvid_store::Error, id: i64) -> Error {
    match e {
        corvid_store::Error::NotFound => Error::UnknownId(id.to_string()),
        e => Error::Store(e),
    }
}

pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
