// Automate, tasks, workflows, plugins, hosted files, streams and currentProject.
// Included into services.rs.

use corvid_service::automate::AutomateConfig;

// ---- automate --------------------------------------------------------------

pub struct AutomateSession(Stored<AutomateConfig>);

#[Object]
impl AutomateSession {
    async fn id(&self) -> ID {
        gid(self.0.id)
    }
    async fn name(&self) -> &str {
        &self.0.name
    }
    async fn connection(&self) -> ConnectionInfo {
        conn_info(&self.0.connection)
    }
    async fn raw(&self) -> Blob {
        Blob(self.0.template.clone())
    }
    async fn created_at(&self) -> Timestamp {
        Timestamp(self.0.created_at_ms())
    }
    async fn entries(&self) -> Vec<AutomateEntry> {
        // Corvid models one entry (the template) per session.
        vec![AutomateEntry(self.0.clone())]
    }
}

pub struct AutomateEntry(Stored<AutomateConfig>);

#[Object]
impl AutomateEntry {
    async fn id(&self) -> ID {
        gid(self.0.id)
    }
    async fn name(&self) -> &str {
        &self.0.name
    }
    async fn created_at(&self) -> Timestamp {
        Timestamp(self.0.created_at_ms())
    }
    async fn connection(&self) -> ConnectionInfo {
        conn_info(&self.0.connection)
    }
    async fn raw(&self) -> Blob {
        Blob(self.0.template.clone())
    }
    async fn requests(
        &self,
        ctx: &Context<'_>,
        _first: Option<i32>,
        _last: Option<i32>,
        _after: Option<String>,
        _before: Option<String>,
        _filter: Option<crate::requests::HttpqlInput>,
        _order: Option<AutomateEntryRequestOrderInput>,
    ) -> Result<AutomateEntryRequestConnection> {
        let project = project(ctx).await?;
        let results = service(ctx).automate.results(self.0.id).unwrap_or_default();
        let mut edges = Vec::new();
        for e in results.entries {
            let Some(rid) = e.request_id else { continue };
            let Some(row) = project.request(rid).await.map_err(crate::state::db)? else { continue };
            edges.push(AutomateEntryRequestEdge {
                cursor: cursor(e.index as i64),
                node: AutomateEntryRequest {
                    sequence_id: gid(e.index as i64),
                    automate_entry_id: gid(self.0.id),
                    error: e.error.clone(),
                    payloads: e.payloads.iter().enumerate().map(|(i, p)| AutomateEntryRequestPayload { position: i as i32, raw: p.clone() }).collect(),
                    request: Request { row, project: project.clone(), held_raw: None },
                },
            });
        }
        let count = edges.len() as i32;
        Ok(AutomateEntryRequestConnection { edges, page_info: empty_page_info(), count: Count { value: count, snapshot: crate::scalars::Snapshot(0) } })
    }
    async fn requests_by_offset(
        &self,
        ctx: &Context<'_>,
        _limit: Option<i32>,
        _offset: Option<i32>,
        _filter: Option<crate::requests::HttpqlInput>,
        _order: Option<AutomateEntryRequestOrderInput>,
    ) -> Result<AutomateEntryRequestConnection> {
        self.requests(ctx, None, None, None, None, None, None).await
    }
}

#[derive(SimpleObject)]
pub struct AutomateEntryRequestPayload {
    pub position: i32,
    pub raw: String,
}

pub struct AutomateEntryRequest {
    sequence_id: ID,
    automate_entry_id: ID,
    error: Option<String>,
    payloads: Vec<AutomateEntryRequestPayload>,
    request: Request,
}

#[Object]
impl AutomateEntryRequest {
    async fn sequence_id(&self) -> &ID {
        &self.sequence_id
    }
    async fn automate_entry_id(&self) -> &ID {
        &self.automate_entry_id
    }
    async fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    async fn payloads(&self) -> &[AutomateEntryRequestPayload] {
        &self.payloads
    }
    async fn request(&self) -> &Request {
        &self.request
    }
}

#[derive(SimpleObject)]
pub struct AutomateEntryRequestEdge {
    pub node: AutomateEntryRequest,
    pub cursor: String,
}

#[derive(SimpleObject)]
pub struct AutomateEntryRequestConnection {
    pub edges: Vec<AutomateEntryRequestEdge>,
    pub page_info: PageInfo,
    pub count: Count,
}

/// Helper so AutomateConfig timestamps read like other entities.
trait CreatedAtMs {
    fn created_at_ms(&self) -> i64;
}
impl CreatedAtMs for Stored<AutomateConfig> {
    fn created_at_ms(&self) -> i64 {
        chrono::DateTime::parse_from_rfc3339(&self.created_at).map(|d| d.timestamp_millis()).unwrap_or(0)
    }
}

#[derive(SimpleObject)]
pub struct AutomateSessionEdge {
    pub node: AutomateSession,
    pub cursor: String,
}

#[derive(SimpleObject)]
pub struct AutomateSessionConnection {
    pub edges: Vec<AutomateSessionEdge>,
    pub page_info: PageInfo,
    pub count: Count,
}

pub struct AutomateTask {
    id: i64,
}

#[Object]
impl AutomateTask {
    async fn id(&self) -> ID {
        gid(self.id)
    }
}

#[derive(SimpleObject)]
pub struct StartAutomateTaskPayload {
    pub automate_task: Option<AutomateTask>,
}

#[derive(SimpleObject)]
pub struct PauseAutomateTaskPayload {
    pub automate_task: Option<AutomateTask>,
}

#[derive(SimpleObject)]
pub struct ResumeAutomateTaskPayload {
    pub automate_task: Option<AutomateTask>,
}

#[derive(SimpleObject)]
pub struct CancelAutomateTaskPayload {
    pub cancelled_id: Option<ID>,
}

// ---- tasks -----------------------------------------------------------------

pub struct Task {
    id: i64,
}

#[Object]
impl Task {
    async fn id(&self) -> ID {
        gid(self.id)
    }
}

#[derive(Union)]
pub enum CancelTaskError {
    OtherUserError(crate::errors::OtherUserError),
}

#[derive(SimpleObject)]
pub struct CancelTaskPayload {
    pub cancelled_id: Option<ID>,
    pub error: Option<CancelTaskError>,
}

// ---- workflows (not implemented yet; empty) --------------------------------

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum WorkflowKind {
    Convert,
    Passive,
    Active,
}

#[derive(SimpleObject)]
pub struct Workflow {
    pub id: ID,
    pub name: String,
    pub kind: WorkflowKind,
    pub enabled: bool,
    pub global: bool,
    pub read_only: bool,
    pub created_at: DateTime,
    pub updated_at: DateTime,
}

impl Workflow {
    pub fn from_stored(s: &corvid_store::Stored<corvid_service::model::Workflow>) -> Self {
        use corvid_service::model::WorkflowKind as K;
        Workflow {
            id: ID(s.id.to_string()),
            name: s.data.name.clone(),
            kind: match s.data.kind {
                K::Convert => WorkflowKind::Convert,
                K::Passive => WorkflowKind::Passive,
                K::Active => WorkflowKind::Active,
            },
            enabled: s.data.enabled,
            global: false,
            read_only: false,
            created_at: DateTime(s.created_at.clone()),
            updated_at: DateTime(s.updated_at.clone()),
        }
    }
}

#[derive(Union)]
pub enum ToggleWorkflowError {
    UnknownIdUserError(crate::errors::UnknownIdUserError),
    OtherUserError(crate::errors::OtherUserError),
}

#[derive(SimpleObject)]
pub struct ToggleWorkflowPayload {
    pub workflow: Option<Workflow>,
    pub error: Option<ToggleWorkflowError>,
}

pub struct WorkflowTask {
    id: i64,
    created_at: chrono::DateTime<chrono::Utc>,
    workflow: Workflow,
}

impl WorkflowTask {
    pub fn new(id: i64, created_at: chrono::DateTime<chrono::Utc>, workflow: Workflow) -> Self {
        WorkflowTask { id, created_at, workflow }
    }
}

#[Object]
impl WorkflowTask {
    async fn id(&self) -> ID {
        gid(self.id)
    }
    async fn created_at(&self) -> DateTime {
        DateTime(self.created_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
    }
    async fn workflow(&self) -> &Workflow {
        &self.workflow
    }
}

#[derive(InputObject)]
pub struct RunActiveWorkflowInput {
    pub request_id: ID,
}

#[derive(Union)]
pub enum RunActiveWorkflowError {
    UnknownIdUserError(crate::errors::UnknownIdUserError),
    OtherUserError(crate::errors::OtherUserError),
}

#[derive(SimpleObject)]
pub struct RunActiveWorkflowPayload {
    pub task: Option<WorkflowTask>,
    pub error: Option<RunActiveWorkflowError>,
}

#[derive(SimpleObject)]
pub struct RunConvertWorkflowPayload {
    pub output: Option<Blob>,
    pub error: Option<RunActiveWorkflowError>,
}

// ---- plugins ---------------------------------------------------------------

#[derive(SimpleObject)]
pub struct PluginAuthor {
    pub name: Option<String>,
    pub email: Option<String>,
    pub url: Option<String>,
}

#[derive(SimpleObject)]
pub struct PluginLinks {
    pub sponsor: Option<String>,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
#[graphql(name = "PluginPackageOrigin")]
pub enum PluginPackageOrigin {
    Store,
    Url,
    File,
}

impl PluginPackageOrigin {
    fn from_db(s: &str) -> Self {
        match s {
            "STORE" => PluginPackageOrigin::Store,
            "URL" => PluginPackageOrigin::Url,
            _ => PluginPackageOrigin::File,
        }
    }
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
#[graphql(name = "PluginRuntime")]
pub enum PluginRuntime {
    Javascript,
}

#[derive(SimpleObject)]
pub struct PluginState {
    pub running: bool,
    pub error: Option<String>,
}

/// A backend plugin (code that would run server-side; Corvid records but does not execute it).
pub struct PluginBackend {
    row: corvid_store::PluginRow,
}

#[Object]
impl PluginBackend {
    async fn id(&self) -> ID {
        gid(self.row.id)
    }
    async fn manifest_id(&self) -> ID {
        ID(self.row.manifest_id.clone())
    }
    async fn name(&self) -> Option<String> {
        self.row.name.clone()
    }
    async fn enabled(&self) -> bool {
        self.row.enabled
    }
    async fn runtime(&self) -> PluginRuntime {
        PluginRuntime::Javascript
    }
    async fn state(&self) -> PluginState {
        PluginState { running: self.row.running, error: self.row.error.clone() }
    }
}

/// A frontend plugin (a UI panel declared by the package).
pub struct PluginFrontend {
    row: corvid_store::PluginRow,
}

#[Object]
impl PluginFrontend {
    async fn id(&self) -> ID {
        gid(self.row.id)
    }
    async fn manifest_id(&self) -> ID {
        ID(self.row.manifest_id.clone())
    }
    async fn name(&self) -> Option<String> {
        self.row.name.clone()
    }
    async fn enabled(&self) -> bool {
        self.row.enabled
    }
    async fn entrypoint(&self) -> Option<&str> {
        self.row.entrypoint.as_deref()
    }
    async fn style(&self) -> Option<&str> {
        self.row.style.as_deref()
    }
    async fn assets(&self) -> Option<&str> {
        self.row.assets.as_deref()
    }
}

#[derive(Interface)]
#[allow(clippy::duplicated_attributes)] // id and manifest_id are distinct fields that share the ID type
#[graphql(
    field(name = "id", ty = "ID"),
    field(name = "manifest_id", ty = "ID"),
    field(name = "name", ty = "Option<String>"),
    field(name = "enabled", ty = "bool")
)]
pub enum Plugin {
    Backend(PluginBackend),
    Frontend(PluginFrontend),
}

impl Plugin {
    fn from_row(row: corvid_store::PluginRow) -> Self {
        if row.kind == "frontend" {
            Plugin::Frontend(PluginFrontend { row })
        } else {
            Plugin::Backend(PluginBackend { row })
        }
    }
}

#[derive(SimpleObject)]
pub struct PluginPackage {
    pub id: ID,
    pub name: Option<String>,
    pub description: Option<String>,
    pub version: String,
    pub manifest_id: ID,
    pub installed_at: DateTime,
    pub origin: PluginPackageOrigin,
    pub author: Option<PluginAuthor>,
    pub links: Option<PluginLinks>,
    pub plugins: Vec<Plugin>,
}

impl PluginPackage {
    pub fn build(pkg: &corvid_store::PluginPackageRow, plugins: Vec<corvid_store::PluginRow>) -> Self {
        let author = if pkg.author_name.is_some() || pkg.author_email.is_some() || pkg.author_url.is_some() {
            Some(PluginAuthor { name: pkg.author_name.clone(), email: pkg.author_email.clone(), url: pkg.author_url.clone() })
        } else {
            None
        };
        PluginPackage {
            id: gid(pkg.id),
            name: pkg.name.clone(),
            description: pkg.description.clone(),
            version: pkg.version.clone(),
            manifest_id: ID(pkg.manifest_id.clone()),
            installed_at: DateTime(pkg.installed_at.clone()),
            origin: PluginPackageOrigin::from_db(&pkg.origin),
            author,
            links: pkg.sponsor_url.clone().map(|s| PluginLinks { sponsor: Some(s) }),
            plugins: plugins.into_iter().map(Plugin::from_row).collect(),
        }
    }
}

// ---- hosted files (empty) --------------------------------------------------

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum HostedFileStatus {
    Ready,
    Error,
}

#[derive(SimpleObject)]
pub struct HostedFile {
    pub id: ID,
    pub name: String,
    pub path: String,
    pub size: i32,
    pub status: HostedFileStatus,
    pub created_at: DateTime,
    pub updated_at: DateTime,
}

impl HostedFile {
    pub fn from_row(r: &corvid_store::HostedFileRow) -> Self {
        HostedFile {
            id: ID(r.id.to_string()),
            name: r.name.clone(),
            path: format!("/files/{}", r.name),
            size: r.size.clamp(0, i32::MAX as i64) as i32,
            status: if r.status == "ERROR" { HostedFileStatus::Error } else { HostedFileStatus::Ready },
            created_at: DateTime(r.created_at.clone()),
            updated_at: DateTime(r.updated_at.clone()),
        }
    }
}

// ---- streams (WS history; empty until M5) ----------------------------------

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum StreamDirection {
    Both,
    Client,
    Server,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
#[allow(clippy::upper_case_acronyms)]
pub enum StreamProtocol {
    Ws,
    Sse,
}

#[derive(SimpleObject)]
pub struct Stream {
    pub id: ID,
    pub host: String,
    pub port: crate::scalars::Port,
    pub path: String,
    pub is_tls: bool,
    pub direction: StreamDirection,
    pub source: crate::requests::Source,
    pub protocol: StreamProtocol,
    pub created_at: Timestamp,
}

impl Stream {
    pub fn from_row(r: &corvid_store::StreamRow) -> Self {
        let direction = match r.direction.as_str() {
            "CLIENT_TO_SERVER" => StreamDirection::Client,
            "SERVER_TO_CLIENT" => StreamDirection::Server,
            _ => StreamDirection::Both,
        };
        let protocol = match r.protocol.as_str() {
            "SSE" => StreamProtocol::Sse,
            _ => StreamProtocol::Ws,
        };
        Stream {
            id: ID(r.id.to_string()),
            host: r.host.clone(),
            port: crate::scalars::Port(r.port),
            path: r.path.clone(),
            is_tls: r.is_tls,
            direction,
            source: crate::requests::Source::from_stored(&r.source),
            protocol,
            created_at: Timestamp::from_stored(&r.created_at),
        }
    }
}

#[derive(SimpleObject)]
pub struct StreamEdge {
    pub node: Stream,
    pub cursor: String,
}

#[derive(SimpleObject)]
pub struct StreamConnection {
    pub edges: Vec<StreamEdge>,
    pub page_info: PageInfo,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum StreamMessageDirection {
    Client,
    Server,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum StreamWsMessageFormat {
    Binary,
    Text,
    Close,
    Ping,
    Pong,
}

#[derive(SimpleObject)]
pub struct StreamWsMessageEdit {
    pub id: ID,
    pub direction: StreamMessageDirection,
    pub format: StreamWsMessageFormat,
    pub length: i32,
    pub raw: Blob,
    pub alteration: crate::requests::Alteration,
    pub created_at: Timestamp,
}

impl StreamWsMessageEdit {
    pub fn from_row(r: &corvid_store::StreamMessageRow, raw: Vec<u8>) -> Self {
        let direction = match r.direction.as_str() {
            "SERVER_TO_CLIENT" => StreamMessageDirection::Server,
            _ => StreamMessageDirection::Client,
        };
        let format = match r.format.as_str() {
            "TEXT" => StreamWsMessageFormat::Text,
            "CLOSE" => StreamWsMessageFormat::Close,
            "PING" => StreamWsMessageFormat::Ping,
            "PONG" => StreamWsMessageFormat::Pong,
            _ => StreamWsMessageFormat::Binary,
        };
        StreamWsMessageEdit {
            id: ID(r.id.to_string()),
            direction,
            format,
            length: r.length.clamp(0, i32::MAX as i64) as i32,
            raw: Blob(raw),
            alteration: crate::requests::Alteration::from_stored(&r.alteration),
            created_at: Timestamp::from_stored(&r.created_at),
        }
    }
}

#[derive(SimpleObject)]
pub struct StreamWsMessage {
    pub id: ID,
    pub head: StreamWsMessageEdit,
}

/// Corvid extension: a message to inject into a live WebSocket stream.
#[derive(InputObject)]
pub struct ReplayStreamWsMessageInput {
    /// `CLIENT` sends to the server (as if from the client), `SERVER` to the client.
    pub direction: StreamMessageDirection,
    /// `TEXT` (default) or `BINARY`; control formats are rejected.
    pub format: Option<StreamWsMessageFormat>,
    /// The payload, base64-encoded.
    pub raw: Blob,
}

#[derive(SimpleObject)]
pub struct ReplayStreamWsMessagePayload {
    pub stream_id: ID,
}

#[derive(SimpleObject)]
pub struct StreamWsMessageEdge {
    pub node: StreamWsMessage,
    pub cursor: String,
}

#[derive(SimpleObject)]
pub struct StreamWsMessageConnection {
    pub edges: Vec<StreamWsMessageEdge>,
    pub page_info: PageInfo,
}

#[derive(InputObject)]
#[graphql(name = "StreamQLInput")]
pub struct StreamQlFilterInput {
    pub code: String,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum StreamOrderBy {
    Id,
}

#[derive(InputObject)]
pub struct StreamOrderInput {
    pub by: StreamOrderBy,
    pub ordering: crate::requests::Ordering,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum StreamWsMessageOrderBy {
    Id,
}

#[derive(InputObject)]
pub struct StreamWsMessageOrderInput {
    pub by: StreamWsMessageOrderBy,
    pub ordering: crate::requests::Ordering,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum AutomateEntryRequestOrderBy {
    Id,
    Position,
    RespLength,
    RespRoundtripTime,
    RespStatusCode,
    ReqCreatedAt,
}

#[derive(InputObject)]
pub struct AutomateEntryRequestOrderInput {
    pub by: AutomateEntryRequestOrderBy,
    pub ordering: crate::requests::Ordering,
}

fn empty_page_info() -> PageInfo {
    PageInfo { has_previous_page: false, has_next_page: false, start_cursor: None, end_cursor: None }
}

/// A count for a list that is returned whole.
pub(crate) fn count_of(n: usize) -> Count {
    Count { value: n as i32, snapshot: crate::scalars::Snapshot(0) }
}
