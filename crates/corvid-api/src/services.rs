//! GraphQL resolvers for the service layer: scopes, filter presets, environments,
//! findings, intercept, sitemap, replay, match & replace, automate, and the
//! read-only surfaces (tasks, workflows, plugins, hosted files, streams).
//!
//! Types mirror the upstream schema only in the fields the Tier-1 MCP documents
//! select (see `spec/mcp-operations.graphql`); resolvers are backed by `corvid_service`.

#![allow(
    clippy::too_many_arguments,
    clippy::enum_variant_names,
    clippy::wrong_self_convention
)]

use std::sync::Arc;

use async_graphql::{
    Context, Enum, InputObject, Interface, Object, Result, SimpleObject, Union, ID,
};
use corvid_service::{model, Service};
use corvid_store::Stored;

use crate::requests::{Count, PageInfo, Request, Response};
use crate::scalars::{Blob, DateTime, Timestamp};
use crate::state::{project, service, svc};

fn gid(id: i64) -> ID {
    ID(id.to_string())
}

fn parse_id(id: &ID) -> Result<i64> {
    id.0.parse()
        .map_err(|_| async_graphql::Error::new(format!("invalid id {}", id.0)))
}

fn cursor(id: i64) -> String {
    corvid_store::Cursor::from_id(id).encode()
}

// ===========================================================================================
// Scopes
// ===========================================================================================

pub struct Scope(Stored<model::Scope>);

#[Object]
impl Scope {
    async fn id(&self) -> ID {
        gid(self.0.id)
    }
    async fn name(&self) -> &str {
        &self.0.name
    }
    async fn allowlist(&self) -> &[String] {
        &self.0.allowlist
    }
    async fn denylist(&self) -> &[String] {
        &self.0.denylist
    }
    /// Corvid indexes all history; scopes are filters, so this is always true.
    async fn indexed(&self) -> bool {
        true
    }
}

#[derive(InputObject)]
pub struct CreateScopeInput {
    pub name: String,
    pub allowlist: Vec<String>,
    pub denylist: Vec<String>,
}

#[derive(InputObject)]
pub struct UpdateScopeInput {
    pub name: String,
    pub allowlist: Vec<String>,
    pub denylist: Vec<String>,
}

#[derive(SimpleObject)]
pub struct InvalidGlobTermsUserError {
    pub terms: Vec<String>,
    pub code: String,
}

#[derive(Union)]
pub enum CreateScopeError {
    InvalidGlobTermsUserError(InvalidGlobTermsUserError),
    OtherUserError(crate::errors::OtherUserError),
}

#[derive(SimpleObject)]
pub struct CreateScopePayload {
    pub scope: Option<Scope>,
    pub error: Option<CreateScopeError>,
}

#[derive(SimpleObject)]
pub struct DeleteScopePayload {
    pub deleted_id: ID,
}

#[derive(SimpleObject)]
pub struct RenameScopePayload {
    pub scope: Scope,
}

#[derive(SimpleObject)]
pub struct UpdateScopePayload {
    pub scope: Option<Scope>,
    pub error: Option<CreateScopeError>,
}

fn to_model_scope(name: String, allowlist: Vec<String>, denylist: Vec<String>) -> model::Scope {
    model::Scope {
        name,
        allowlist,
        denylist,
    }
}

// ===========================================================================================
// Filter presets
// ===========================================================================================

#[derive(SimpleObject)]
#[graphql(name = "HTTPQL")]
pub struct Httpql {
    pub code: String,
}

#[derive(SimpleObject)]
#[graphql(name = "StreamQL")]
pub struct StreamQl {
    pub code: String,
}

#[derive(Union)]
#[graphql(name = "Query")]
pub enum QueryClause {
    Httpql(Httpql),
    StreamQl(StreamQl),
}

pub struct FilterPreset(Stored<model::FilterPreset>);

#[Object]
impl FilterPreset {
    async fn id(&self) -> ID {
        gid(self.0.id)
    }
    async fn name(&self) -> &str {
        &self.0.name
    }
    async fn alias(&self) -> &str {
        &self.0.alias
    }
    async fn clause(&self) -> QueryClause {
        match self.0.kind {
            model::QueryKind::Httpql => QueryClause::Httpql(Httpql {
                code: self.0.clause.clone(),
            }),
            model::QueryKind::StreamQl => QueryClause::StreamQl(StreamQl {
                code: self.0.clause.clone(),
            }),
        }
    }
    async fn global(&self) -> bool {
        self.0.global
    }
}

#[derive(InputObject)]
pub struct StreamQlInput {
    pub code: String,
}

#[derive(InputObject)]
#[graphql(name = "QueryInput")]
pub struct QueryInput {
    #[graphql(name = "HTTPQL")]
    pub httpql: Option<crate::requests::HttpqlInput>,
    #[graphql(name = "streamQL")]
    pub stream_ql: Option<StreamQlInput>,
}

impl QueryInput {
    fn parts(self) -> (String, model::QueryKind) {
        match (self.httpql, self.stream_ql) {
            (Some(h), _) => (h.code, model::QueryKind::Httpql),
            (_, Some(s)) => (s.code, model::QueryKind::StreamQl),
            _ => (String::new(), model::QueryKind::Httpql),
        }
    }
}

#[derive(InputObject)]
pub struct CreateFilterPresetInput {
    pub name: String,
    pub alias: String,
    pub clause: QueryInput,
    pub global: bool,
}

#[derive(SimpleObject)]
pub struct AliasTakenUserError {
    pub alias: String,
    pub code: String,
}

#[derive(Union)]
pub enum CreateFilterPresetError {
    NameTakenUserError(crate::errors::NameTakenUserError),
    AliasTakenUserError(AliasTakenUserError),
    OtherUserError(crate::errors::OtherUserError),
}

#[derive(SimpleObject)]
pub struct CreateFilterPresetPayload {
    pub filter: Option<FilterPreset>,
    pub error: Option<CreateFilterPresetError>,
}

#[derive(SimpleObject)]
pub struct DeleteFilterPresetPayload {
    pub deleted_id: Option<ID>,
}

// ===========================================================================================
// Environments
// ===========================================================================================

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum EnvironmentVariableKind {
    Plain,
    Secret,
}

#[derive(SimpleObject)]
pub struct EnvironmentVariable {
    pub name: String,
    pub value: String,
    pub kind: EnvironmentVariableKind,
}

pub struct Environment(Stored<model::Environment>);

#[Object]
impl Environment {
    async fn id(&self) -> ID {
        gid(self.0.id)
    }
    async fn name(&self) -> &str {
        &self.0.name
    }
    async fn version(&self) -> i32 {
        self.0.version
    }
    async fn variables(&self) -> Vec<EnvironmentVariable> {
        self.0
            .variables
            .iter()
            .map(|v| EnvironmentVariable {
                name: v.name.clone(),
                value: v.value.clone(),
                kind: match v.kind {
                    model::VariableKind::Plain => EnvironmentVariableKind::Plain,
                    model::VariableKind::Secret => EnvironmentVariableKind::Secret,
                },
            })
            .collect()
    }
}

#[derive(SimpleObject)]
pub struct EnvironmentContext {
    pub global: Option<Environment>,
    pub selected: Option<Environment>,
}

#[derive(InputObject)]
pub struct EnvironmentVariableInput {
    pub name: String,
    pub value: String,
    pub kind: EnvironmentVariableKind,
}

impl EnvironmentVariableInput {
    fn to_model(self) -> model::Variable {
        model::Variable {
            name: self.name,
            value: self.value,
            kind: match self.kind {
                EnvironmentVariableKind::Plain => model::VariableKind::Plain,
                EnvironmentVariableKind::Secret => model::VariableKind::Secret,
            },
        }
    }
}

#[derive(InputObject)]
pub struct CreateEnvironmentInput {
    pub name: String,
    pub variables: Vec<EnvironmentVariableInput>,
}

#[derive(InputObject)]
pub struct UpdateEnvironmentInput {
    pub name: String,
    pub version: i32,
    pub variables: Vec<EnvironmentVariableInput>,
}

#[derive(Union)]
pub enum CreateEnvironmentError {
    NameTakenUserError(crate::errors::NameTakenUserError),
    OtherUserError(crate::errors::OtherUserError),
}

#[derive(Union)]
pub enum DeleteEnvironmentError {
    UnknownIdUserError(crate::errors::UnknownIdUserError),
    OtherUserError(crate::errors::OtherUserError),
}

#[derive(SimpleObject)]
pub struct CreateEnvironmentPayload {
    pub environment: Option<Environment>,
    pub error: Option<CreateEnvironmentError>,
}

#[derive(SimpleObject)]
pub struct DeleteEnvironmentPayload {
    pub deleted_id: Option<ID>,
    pub error: Option<DeleteEnvironmentError>,
}

#[derive(SimpleObject)]
pub struct SelectEnvironmentPayload {
    pub environment: Option<Environment>,
    pub error: Option<DeleteEnvironmentError>,
}

#[derive(SimpleObject)]
pub struct UpdateEnvironmentPayload {
    pub environment: Option<Environment>,
    pub error: Option<CreateEnvironmentError>,
}

// ===========================================================================================
// Findings
// ===========================================================================================

pub struct Finding(corvid_store::FindingRow, Arc<corvid_store::Project>);

#[Object]
impl Finding {
    async fn id(&self) -> ID {
        gid(self.0.id)
    }
    async fn title(&self) -> &str {
        &self.0.title
    }
    async fn description(&self) -> Option<&str> {
        self.0.description.as_deref()
    }
    async fn host(&self) -> &str {
        &self.0.host
    }
    async fn path(&self) -> &str {
        &self.0.path
    }
    async fn reporter(&self) -> &str {
        &self.0.reporter
    }
    async fn hidden(&self) -> bool {
        self.0.hidden
    }
    async fn dedupe_key(&self) -> Option<&str> {
        self.0.dedupe_key.as_deref()
    }
    /// Triage severity: info, low, medium, high or critical.
    async fn severity(&self) -> Option<&str> {
        self.0.severity.as_deref()
    }
    /// Triage status: open, confirmed, false_positive or fixed.
    async fn status(&self) -> &str {
        &self.0.status
    }
    async fn created_at(&self) -> Timestamp {
        Timestamp::from_stored(&self.0.created_at)
    }
    async fn request(&self) -> Result<Option<Request>> {
        Ok(self
            .1
            .request(self.0.request_id)
            .await
            .map_err(crate::state::db)?
            .map(|row| Request {
                row,
                project: self.1.clone(),
                held_raw: None,
            }))
    }
}

#[derive(SimpleObject)]
pub struct FindingEdge {
    pub node: Finding,
    pub cursor: String,
}

pub struct FindingConnection {
    page: corvid_store::Page<corvid_store::FindingRow>,
    project: Arc<corvid_store::Project>,
}

#[Object]
impl FindingConnection {
    async fn edges(&self) -> Vec<FindingEdge> {
        self.page
            .items
            .iter()
            .map(|(c, r)| FindingEdge {
                node: Finding(r.clone(), self.project.clone()),
                cursor: c.clone(),
            })
            .collect()
    }
    async fn nodes(&self) -> Vec<Finding> {
        self.page
            .items
            .iter()
            .map(|(_, r)| Finding(r.clone(), self.project.clone()))
            .collect()
    }
    async fn page_info(&self) -> PageInfo {
        PageInfo {
            has_previous_page: self.page.has_previous_page,
            has_next_page: self.page.has_next_page,
            start_cursor: self.page.items.first().map(|(c, _)| c.clone()),
            end_cursor: self.page.items.last().map(|(c, _)| c.clone()),
        }
    }
    async fn count(&self) -> Count {
        Count {
            value: self.page.count.clamp(0, i32::MAX as i64) as i32,
            snapshot: crate::scalars::Snapshot(0),
        }
    }
}

#[derive(InputObject)]
pub struct CreateFindingInput {
    pub title: String,
    pub description: Option<String>,
    pub reporter: String,
    pub dedupe_key: Option<String>,
}

#[derive(InputObject)]
pub struct DeleteFindingsInput {
    pub ids: Option<Vec<ID>>,
    pub reporter: Option<String>,
}

#[derive(InputObject)]
pub struct FilterClauseFindingInput {
    pub reporter: Option<String>,
    pub severity: Option<String>,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
#[allow(clippy::upper_case_acronyms)]
pub enum FindingOrderBy {
    Id,
    Title,
    Host,
    Path,
    Reporter,
    CreatedAt,
}

#[derive(InputObject)]
pub struct FindingOrderInput {
    pub by: FindingOrderBy,
    pub ordering: crate::requests::Ordering,
}

#[derive(InputObject)]
pub struct ExportFindingsInput {
    pub ids: Option<Vec<ID>>,
    pub filter: Option<FilterClauseFindingInput>,
}

#[derive(Union)]
pub enum CreateFindingError {
    UnknownIdUserError(crate::errors::UnknownIdUserError),
    OtherUserError(crate::errors::OtherUserError),
}

#[derive(SimpleObject)]
pub struct CreateFindingPayload {
    pub finding: Option<Finding>,
    pub error: Option<CreateFindingError>,
}

#[derive(SimpleObject)]
pub struct DeleteFindingsPayload {
    pub deleted_ids: Option<Vec<ID>>,
}

#[derive(SimpleObject)]
pub struct DataExportOnDemand {
    pub id: ID,
}

#[derive(SimpleObject)]
pub struct ExportFindingsPayload {
    pub export: Option<DataExportOnDemand>,
    pub error: Option<DeleteEnvironmentError>,
}

#[derive(SimpleObject)]
pub struct ExportHarPayload {
    pub filename: String,
    /// HAR 1.2 JSON document.
    pub content: String,
    pub count: i32,
}

#[derive(SimpleObject)]
pub struct ImportHarPayload {
    pub imported: i32,
}

#[derive(SimpleObject)]
pub struct UpdateFindingPayload {
    pub finding: Option<Finding>,
}

#[derive(InputObject)]
pub struct UpdateFindingInput {
    pub title: Option<String>,
    pub description: Option<String>,
    pub hidden: Option<bool>,
}

// ===========================================================================================
// Intercept
// ===========================================================================================

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum InterceptStatus {
    Paused,
    Running,
}

pub struct InterceptEntry {
    request: Request,
    id: i64,
}

#[Object]
impl InterceptEntry {
    async fn id(&self) -> ID {
        gid(self.id)
    }
    async fn request(&self) -> &Request {
        &self.request
    }
}

#[derive(SimpleObject)]
pub struct InterceptEntryEdge {
    pub node: InterceptEntry,
    pub cursor: String,
}

#[derive(SimpleObject)]
pub struct InterceptEntryConnection {
    pub edges: Vec<InterceptEntryEdge>,
    pub page_info: PageInfo,
    pub count: Count,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
#[allow(clippy::upper_case_acronyms)]
pub enum InterceptEntryOrderBy {
    Id,
    ReqCreatedAt,
    ReqFileExtension,
    ReqHost,
    ReqMethod,
    ReqPath,
    ReqQuery,
    RespLength,
    RespRoundtripTime,
    RespStatusCode,
}

#[derive(InputObject)]
pub struct InterceptEntryOrderInput {
    pub by: InterceptEntryOrderBy,
    pub ordering: crate::requests::Ordering,
}

#[derive(SimpleObject)]
pub struct PauseInterceptPayload {
    pub status: InterceptStatus,
}

#[derive(SimpleObject)]
pub struct DropInterceptMessagePayload {
    pub dropped_id: Option<ID>,
}

#[derive(SimpleObject)]
pub struct ForwardInterceptMessagePayload {
    pub forwarded_id: Option<ID>,
}

#[derive(InputObject)]
pub struct ForwardInterceptRequestMessageInput {
    pub update_raw: Blob,
    pub update_content_length: bool,
}

#[derive(InputObject)]
pub struct ForwardInterceptResponseMessageInput {
    pub update_raw: Blob,
    pub update_content_length: bool,
}

#[derive(InputObject)]
pub struct ForwardInterceptStreamWsMessageInput {
    pub update_raw: Blob,
}

#[derive(InputObject)]
pub struct ForwardInterceptMessageInput {
    pub request: Option<ForwardInterceptRequestMessageInput>,
    pub response: Option<ForwardInterceptResponseMessageInput>,
    pub stream_ws: Option<ForwardInterceptStreamWsMessageInput>,
}

// ---- intercept options -----------------------------------------------------

#[derive(SimpleObject)]
pub struct InterceptRequestOptions {
    pub enabled: bool,
    pub filter: Option<QueryClause>,
}

#[derive(SimpleObject)]
pub struct InterceptResponseOptions {
    pub enabled: bool,
    pub filter: Option<QueryClause>,
}

#[derive(SimpleObject)]
pub struct InterceptStreamWsOptions {
    pub enabled: bool,
}

#[derive(SimpleObject)]
pub struct InterceptScopeOptions {
    pub scope_id: ID,
}

#[derive(SimpleObject)]
pub struct InterceptOptions {
    pub request: InterceptRequestOptions,
    pub response: InterceptResponseOptions,
    pub stream_ws: InterceptStreamWsOptions,
    pub scope: Option<InterceptScopeOptions>,
}

impl InterceptOptions {
    fn build(o: &model::InterceptOptions) -> Self {
        let clause = |f: &Option<String>| {
            f.clone()
                .filter(|c| !c.trim().is_empty())
                .map(|code| QueryClause::Httpql(Httpql { code }))
        };
        InterceptOptions {
            request: InterceptRequestOptions {
                enabled: o.request_enabled,
                filter: clause(&o.request_filter),
            },
            response: InterceptResponseOptions {
                enabled: o.response_enabled,
                filter: clause(&o.response_filter),
            },
            stream_ws: InterceptStreamWsOptions {
                enabled: o.ws_enabled,
            },
            scope: o
                .scope_id
                .map(|id| InterceptScopeOptions { scope_id: gid(id) }),
        }
    }
}

#[derive(InputObject)]
pub struct InterceptRequestOptionsInput {
    pub enabled: bool,
    pub filter: Option<QueryInput>,
}

#[derive(InputObject)]
pub struct InterceptResponseOptionsInput {
    pub enabled: bool,
    pub filter: Option<QueryInput>,
}

#[derive(InputObject)]
pub struct InterceptStreamWsOptionsInput {
    pub enabled: bool,
}

#[derive(InputObject)]
pub struct InterceptScopeOptionsInput {
    pub scope_id: ID,
}

#[derive(InputObject)]
pub struct InterceptOptionsInput {
    pub request: InterceptRequestOptionsInput,
    pub response: InterceptResponseOptionsInput,
    pub stream_ws: InterceptStreamWsOptionsInput,
    pub scope: Option<InterceptScopeOptionsInput>,
}

impl InterceptOptionsInput {
    fn into_model(self) -> Result<model::InterceptOptions> {
        let code = |f: Option<QueryInput>| f.map(|q| q.parts().0).filter(|c| !c.trim().is_empty());
        Ok(model::InterceptOptions {
            request_enabled: self.request.enabled,
            request_filter: code(self.request.filter),
            response_enabled: self.response.enabled,
            response_filter: code(self.response.filter),
            ws_enabled: self.stream_ws.enabled,
            scope_id: self.scope.map(|s| parse_id(&s.scope_id)).transpose()?,
        })
    }
}

#[derive(SimpleObject)]
pub struct SetInterceptOptionsPayload {
    pub options: InterceptOptions,
}

// ---- intercept messages ----------------------------------------------------

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum InterceptKind {
    Request,
    Response,
    StreamWs,
}

#[derive(SimpleObject)]
pub struct InterceptRequestMessage {
    pub id: ID,
    pub request: Request,
}

/// A held response, with the request it answers.
#[derive(SimpleObject)]
pub struct InterceptResponseMessage {
    pub id: ID,
    pub request: Request,
    pub response: Response,
}

/// A held WebSocket message. It is recorded only once forwarded, so `message`
/// carries the held payload with the intercept entry's id.
#[derive(SimpleObject)]
pub struct InterceptStreamWsMessage {
    pub id: ID,
    pub message: StreamWsMessage,
}

#[derive(Interface)]
#[graphql(field(name = "id", ty = "&ID"))]
#[allow(clippy::large_enum_variant)] // short-lived GraphQL output values
pub enum InterceptMessage {
    InterceptRequestMessage(InterceptRequestMessage),
    InterceptResponseMessage(InterceptResponseMessage),
    InterceptStreamWsMessage(InterceptStreamWsMessage),
}

#[derive(SimpleObject)]
pub struct InterceptMessageEdge {
    pub node: InterceptMessage,
    pub cursor: String,
}

#[derive(SimpleObject)]
pub struct InterceptMessageConnection {
    pub page_info: PageInfo,
    pub edges: Vec<InterceptMessageEdge>,
    pub nodes: Vec<InterceptMessage>,
    pub count: Count,
}

// ===========================================================================================
// Sitemap
// ===========================================================================================

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum SitemapEntryKind {
    Domain,
    Directory,
    Request,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum SitemapDescendantsDepth {
    Direct,
    All,
}

pub struct SitemapEntry {
    entry: corvid_service::sitemap::Entry,
    project: Arc<corvid_store::Project>,
}

#[Object]
impl SitemapEntry {
    async fn id(&self) -> ID {
        ID(self.entry.id.clone())
    }
    async fn label(&self) -> &str {
        &self.entry.label
    }
    async fn kind(&self) -> SitemapEntryKind {
        match self.entry.kind {
            corvid_service::sitemap::EntryKind::Domain => SitemapEntryKind::Domain,
            corvid_service::sitemap::EntryKind::Directory => SitemapEntryKind::Directory,
            corvid_service::sitemap::EntryKind::Request => SitemapEntryKind::Request,
        }
    }
    async fn parent_id(&self) -> Option<ID> {
        self.entry.parent_id.clone().map(ID)
    }
    async fn has_descendants(&self) -> bool {
        self.entry.has_descendants
    }
    async fn request(&self) -> Result<Option<Request>> {
        match self.entry.request_id {
            Some(id) => Ok(self
                .project
                .request(id)
                .await
                .map_err(crate::state::db)?
                .map(|row| Request {
                    row,
                    project: self.project.clone(),
                    held_raw: None,
                })),
            None => Ok(None),
        }
    }
}

#[derive(SimpleObject)]
pub struct SitemapEntryEdge {
    pub node: SitemapEntry,
    pub cursor: String,
}

#[derive(SimpleObject)]
pub struct SitemapEntryConnection {
    pub edges: Vec<SitemapEntryEdge>,
    pub page_info: PageInfo,
    pub count: Count,
}

// ===========================================================================================
// Replay
// ===========================================================================================

#[derive(SimpleObject)]
pub struct ConnectionInfo {
    pub host: String,
    pub port: crate::scalars::Port,
    #[graphql(name = "isTLS")]
    pub is_tls: bool,
    #[graphql(name = "SNI")]
    pub sni: Option<String>,
}

fn conn_info(c: &model::Connection) -> ConnectionInfo {
    ConnectionInfo {
        host: c.host.clone(),
        port: crate::scalars::Port(c.port as i64),
        is_tls: c.is_tls,
        sni: c.sni.clone(),
    }
}

#[derive(SimpleObject)]
pub struct Range {
    pub start: i32,
    pub end: i32,
}

#[derive(SimpleObject)]
pub struct ReplayPrefixPreprocessor {
    pub value: String,
}

#[derive(SimpleObject)]
pub struct ReplaySuffixPreprocessor {
    pub value: String,
}

#[derive(Union)]
pub enum ReplayPreprocessorOptions {
    ReplayPrefixPreprocessor(ReplayPrefixPreprocessor),
    ReplaySuffixPreprocessor(ReplaySuffixPreprocessor),
}

#[derive(SimpleObject)]
pub struct ReplayPreprocessor {
    pub options: ReplayPreprocessorOptions,
}

#[derive(SimpleObject)]
pub struct ReplayPlaceholder {
    pub input_range: Range,
    pub output_range: Range,
    pub preprocessors: Vec<ReplayPreprocessor>,
}

#[derive(SimpleObject)]
pub struct ReplayEntryHttpSettings {
    pub placeholders: Vec<ReplayPlaceholder>,
}

#[derive(SimpleObject)]
pub struct ReplaySessionHttpSettings {
    pub update_content_length: bool,
    pub connection_close: bool,
}

pub struct ReplayEntryHttp {
    entry: Stored<model::ReplayEntry>,
    project: Arc<corvid_store::Project>,
}

#[Object]
impl ReplayEntryHttp {
    async fn id(&self) -> ID {
        gid(self.entry.id)
    }
    async fn error(&self) -> Option<String> {
        self.entry.error.clone()
    }
    async fn created_at(&self) -> Timestamp {
        Timestamp(self.entry.data.created_at)
    }
    async fn raw(&self) -> Blob {
        let (raw, _) = self.entry.current();
        Blob(raw.to_vec())
    }
    async fn connection(&self) -> ConnectionInfo {
        let (_, c) = self.entry.current();
        conn_info(c)
    }
    async fn settings(&self) -> ReplayEntryHttpSettings {
        ReplayEntryHttpSettings {
            placeholders: Vec::new(),
        }
    }
    async fn request(&self) -> Result<Option<Request>> {
        match self.entry.request_id {
            Some(id) => Ok(self
                .project
                .request(id)
                .await
                .map_err(crate::state::db)?
                .map(|row| Request {
                    row,
                    project: self.project.clone(),
                    held_raw: None,
                })),
            None => Ok(None),
        }
    }
}

/// The ReplayEntry interface (only HTTP entries exist in Corvid so far).
#[derive(Interface)]
#[graphql(
    field(name = "id", ty = "ID"),
    field(name = "error", ty = "Option<String>"),
    field(name = "created_at", ty = "Timestamp")
)]
pub enum ReplayEntry {
    Http(ReplayEntryHttp),
}

#[derive(SimpleObject)]
pub struct ReplayEntryEdge {
    pub node: ReplayEntry,
    pub cursor: String,
}

#[derive(SimpleObject)]
pub struct ReplayEntryConnection {
    pub edges: Vec<ReplayEntryEdge>,
    pub page_info: PageInfo,
}

pub struct ReplaySessionHttp {
    session: Stored<model::ReplaySession>,
    service: Arc<Service>,
}

#[Object]
impl ReplaySessionHttp {
    async fn id(&self) -> ID {
        gid(self.session.id)
    }
    async fn name(&self) -> &str {
        &self.session.name
    }
    async fn active_entry(&self) -> Result<Option<ReplayEntry>> {
        let project = self.service.project().await.map_err(svc)?;
        match self.session.active_entry {
            Some(id) => Ok(self
                .service
                .replay_entry(id)
                .await
                .map_err(svc)?
                .map(|entry| ReplayEntry::Http(ReplayEntryHttp { entry, project }))),
            None => Ok(None),
        }
    }
    async fn collection(&self) -> Result<ReplaySessionCollection> {
        let cols = self.service.replay_collections().await.map_err(svc)?;
        let c = cols
            .into_iter()
            .find(|c| c.id == self.session.collection_id)
            .ok_or_else(|| async_graphql::Error::new("collection not found"))?;
        Ok(ReplaySessionCollection {
            collection: c,
            service: self.service.clone(),
        })
    }
    async fn settings(&self) -> ReplaySessionHttpSettings {
        ReplaySessionHttpSettings {
            update_content_length: self.session.settings.update_content_length,
            connection_close: self.session.settings.connection_close,
        }
    }
    async fn entries(&self, #[graphql(default = 100)] first: i32) -> Result<ReplayEntryConnection> {
        let project = self.service.project().await.map_err(svc)?;
        let mut entries = self
            .service
            .replay_entries(self.session.id)
            .await
            .map_err(svc)?;
        entries.truncate(first.max(0) as usize);
        let edges = entries
            .into_iter()
            .map(|entry| {
                let c = cursor(entry.id);
                ReplayEntryEdge {
                    node: ReplayEntry::Http(ReplayEntryHttp {
                        entry,
                        project: project.clone(),
                    }),
                    cursor: c,
                }
            })
            .collect::<Vec<_>>();
        let end = edges.last().map(|e| e.cursor.clone());
        Ok(ReplayEntryConnection {
            edges,
            page_info: PageInfo {
                has_previous_page: false,
                has_next_page: false,
                start_cursor: None,
                end_cursor: end,
            },
        })
    }
}

/// The ReplaySession interface.
#[derive(Interface)]
#[graphql(field(name = "id", ty = "ID"), field(name = "name", ty = "String"))]
pub enum ReplaySession {
    Http(ReplaySessionHttp),
}

fn to_session(s: Stored<model::ReplaySession>, service: Arc<Service>) -> ReplaySession {
    ReplaySession::Http(ReplaySessionHttp {
        session: s,
        service,
    })
}

pub struct ReplaySessionCollection {
    collection: Stored<model::ReplayCollection>,
    service: Arc<Service>,
}

#[Object]
impl ReplaySessionCollection {
    async fn id(&self) -> ID {
        gid(self.collection.id)
    }
    async fn name(&self) -> &str {
        &self.collection.name
    }
    async fn sessions(&self) -> Result<Vec<ReplaySession>> {
        let sessions = self.service.replay_sessions().await.map_err(svc)?;
        Ok(sessions
            .into_iter()
            .filter(|s| s.collection_id == self.collection.id)
            .map(|s| to_session(s, self.service.clone()))
            .collect())
    }
}

#[derive(SimpleObject)]
pub struct ReplaySessionEdge {
    pub node: ReplaySession,
    pub cursor: String,
}

#[derive(SimpleObject)]
pub struct ReplaySessionConnection {
    pub edges: Vec<ReplaySessionEdge>,
    pub page_info: PageInfo,
    pub count: Count,
}

#[derive(SimpleObject)]
pub struct ReplaySessionCollectionEdge {
    pub node: ReplaySessionCollection,
    pub cursor: String,
}

#[derive(SimpleObject)]
pub struct ReplaySessionCollectionConnection {
    pub edges: Vec<ReplaySessionCollectionEdge>,
    pub page_info: PageInfo,
    pub count: Count,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
#[allow(clippy::upper_case_acronyms)]
pub enum ReplaySessionKind {
    Http,
    HttpPipeline,
    Ws,
}

#[derive(InputObject)]
pub struct RequestRawInput {
    pub raw: Blob,
    pub connection_info: ConnectionInfoInput,
}

#[derive(InputObject)]
pub struct ConnectionInfoInput {
    pub host: String,
    pub port: crate::scalars::Port,
    #[graphql(name = "isTLS")]
    pub is_tls: bool,
    #[graphql(name = "SNI")]
    pub sni: Option<String>,
}

impl ConnectionInfoInput {
    fn to_model(self) -> model::Connection {
        // `Port` rejects out-of-range values when parsed, so this never falls back.
        model::Connection {
            host: self.host,
            port: u16::try_from(self.port.0).unwrap_or_default(),
            is_tls: self.is_tls,
            sni: self.sni,
        }
    }
}

#[derive(InputObject)]
pub struct RequestSourceInput {
    pub id: Option<ID>,
    pub raw: Option<RequestRawInput>,
}

#[derive(InputObject)]
pub struct ReplaySessionHttpSettingsInput {
    pub update_content_length: bool,
    pub connection_close: bool,
}

#[derive(InputObject)]
pub struct ReplaySessionSettingsInput {
    pub http: Option<ReplaySessionHttpSettingsInput>,
}

#[derive(InputObject)]
pub struct CreateReplaySessionInput {
    pub request_source: Option<RequestSourceInput>,
    pub collection_id: Option<ID>,
    pub settings: Option<ReplaySessionSettingsInput>,
    pub kind: ReplaySessionKind,
}

#[derive(InputObject)]
pub struct CreateReplaySessionCollectionInput {
    pub name: String,
}

#[derive(SimpleObject)]
pub struct CreateReplaySessionPayload {
    pub session: Option<ReplaySession>,
}

#[derive(SimpleObject)]
pub struct CreateReplaySessionCollectionPayload {
    pub collection: Option<ReplaySessionCollection>,
}

#[derive(SimpleObject)]
pub struct DeleteReplaySessionCollectionPayload {
    pub deleted_id: Option<ID>,
}

#[derive(SimpleObject)]
pub struct DeleteReplaySessionsPayload {
    pub deleted_ids: Option<Vec<ID>>,
}

#[derive(SimpleObject)]
pub struct MoveReplaySessionPayload {
    pub session: Option<ReplaySession>,
}

#[derive(SimpleObject)]
pub struct RenameReplaySessionPayload {
    pub session: Option<ReplaySession>,
}

#[derive(SimpleObject)]
pub struct RenameReplaySessionCollectionPayload {
    pub collection: Option<ReplaySessionCollection>,
}

#[derive(SimpleObject)]
pub struct UpdateReplayEntryDraftPayload {
    pub entry: Option<ReplayEntry>,
}

#[derive(InputObject)]
pub struct UpdateReplayEntryHttpDraftInput {
    pub raw: Blob,
    pub connection: ConnectionInfoInput,
}

#[derive(InputObject)]
pub struct UpdateReplayEntryDraftInput {
    pub http: Option<UpdateReplayEntryHttpDraftInput>,
}

pub struct ReplayTask {
    id: i64,
}

#[Object]
impl ReplayTask {
    async fn id(&self) -> ID {
        gid(self.id)
    }
}

#[derive(Union)]
pub enum StartReplayTaskError {
    UnknownIdUserError(crate::errors::UnknownIdUserError),
    OtherUserError(crate::errors::OtherUserError),
}

#[derive(SimpleObject)]
pub struct StartReplayTaskPayload {
    pub task: Option<ReplayTask>,
    pub error: Option<StartReplayTaskError>,
}

include!("services_tamper.rs");
include!("services_misc.rs");
include!("services_upstream.rs");
include!("services_ai.rs");
include!("services_root.rs");
