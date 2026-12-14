use std::sync::Arc;

use async_graphql::{Context, Enum, InputObject, Object, Result, SimpleObject, Subscription, ID};
use corvid_proxy::Event;
use corvid_store::{PageArgs, Project, RequestRow, ResponseRow};
use futures::{Stream, StreamExt};
use tokio_stream::wrappers::BroadcastStream;

use crate::scalars::{Blob, Port, Snapshot, Timestamp, Uri};
use crate::state::{db, presets, project, state};

#[derive(InputObject)]
#[graphql(name = "HTTPQLInput")]
pub struct HttpqlInput {
    pub code: String,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum Source {
    Automate,
    Intercept,
    Replay,
    Workflow,
    Sample,
    Plugin,
    Import,
}

impl Source {
    pub fn from_stored(s: &str) -> Self {
        match corvid_core::Source::parse(s) {
            Some(corvid_core::Source::Automate) => Source::Automate,
            Some(corvid_core::Source::Replay) => Source::Replay,
            Some(corvid_core::Source::Workflow) => Source::Workflow,
            Some(corvid_core::Source::Sample) => Source::Sample,
            Some(corvid_core::Source::Plugin) => Source::Plugin,
            Some(corvid_core::Source::Import) => Source::Import,
            _ => Source::Intercept,
        }
    }

    pub fn as_core(self) -> corvid_core::Source {
        match self {
            Source::Automate => corvid_core::Source::Automate,
            Source::Intercept => corvid_core::Source::Intercept,
            Source::Replay => corvid_core::Source::Replay,
            Source::Workflow => corvid_core::Source::Workflow,
            Source::Sample => corvid_core::Source::Sample,
            Source::Plugin => corvid_core::Source::Plugin,
            Source::Import => corvid_core::Source::Import,
        }
    }
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum Alteration {
    None,
    Manual,
    Tamper,
}

impl Alteration {
    pub fn from_stored(s: &str) -> Self {
        match s {
            "MANUAL" => Alteration::Manual,
            "TAMPER" => Alteration::Tamper,
            _ => Alteration::None,
        }
    }
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum RequestResponseOrderBy {
    CreatedAt,
    FileExtension,
    Host,
    Id,
    Method,
    Path,
    Query,
    Source,
    RespStatusCode,
    RespRoundtripTime,
    RespLength,
}

#[derive(Enum, Copy, Clone, PartialEq, Eq)]
pub enum Ordering {
    Asc,
    Desc,
}

/// Accepted for compatibility; results are currently always ordered by id ascending.
#[derive(InputObject)]
pub struct RequestResponseOrderInput {
    pub by: RequestResponseOrderBy,
    pub ordering: Ordering,
}

fn clamp_i32(n: i64) -> i32 {
    n.clamp(0, i32::MAX as i64) as i32
}

pub struct Request {
    pub row: RequestRow,
    pub project: Arc<Project>,
    /// Bytes of a request held by intercept that has no stored row yet.
    pub held_raw: Option<Vec<u8>>,
}

impl Request {
    /// A request held by intercept (not stored yet), shown from its raw bytes.
    /// Its id is 0 and it has no response.
    pub fn held(
        target: &corvid_proxy::Target,
        raw: Vec<u8>,
        created_at: &str,
        project: Arc<Project>,
    ) -> Self {
        let (method, path, query) = match corvid_core::http::parse_head(&raw) {
            Some(h) => {
                let (path, query) = corvid_core::split_target(h.target());
                (h.method().to_string(), path, query)
            }
            None => (String::new(), String::new(), String::new()),
        };
        let row = RequestRow {
            id: 0,
            host: target.host.clone(),
            port: target.port as i64,
            is_tls: target.tls,
            method,
            file_extension: corvid_core::file_extension(&path),
            path,
            query,
            length: raw.len() as i64,
            source: corvid_core::Source::Intercept.as_str().to_string(),
            alteration: "NONE".into(),
            edited: false,
            parent_id: None,
            raw_id: 0,
            created_at: created_at.to_string(),
            color: None,
            annotation: None,
            response: None,
        };
        Request {
            row,
            project,
            held_raw: Some(raw),
        }
    }
}

#[Object]
impl Request {
    async fn id(&self) -> ID {
        ID(self.row.id.to_string())
    }
    async fn host(&self) -> &str {
        &self.row.host
    }
    async fn method(&self) -> &str {
        &self.row.method
    }
    async fn path(&self) -> &str {
        &self.row.path
    }
    async fn query(&self) -> &str {
        &self.row.query
    }
    async fn length(&self) -> i32 {
        clamp_i32(self.row.length)
    }
    async fn port(&self) -> Port {
        Port(self.row.port)
    }
    async fn is_tls(&self) -> bool {
        self.row.is_tls
    }
    async fn sni(&self) -> Option<String> {
        self.row.is_tls.then(|| self.row.host.clone())
    }
    async fn file_extension(&self) -> Option<&str> {
        (!self.row.file_extension.is_empty()).then_some(self.row.file_extension.as_str())
    }
    async fn source(&self) -> Source {
        Source::from_stored(&self.row.source)
    }
    async fn alteration(&self) -> Alteration {
        Alteration::from_stored(&self.row.alteration)
    }
    async fn edited(&self) -> bool {
        self.row.edited
    }
    async fn created_at(&self) -> Timestamp {
        Timestamp::from_stored(&self.row.created_at)
    }
    async fn raw(&self) -> Result<Blob> {
        if let Some(raw) = &self.held_raw {
            return Ok(Blob(raw.clone()));
        }
        Ok(Blob(self.project.raw(self.row.raw_id).await.map_err(db)?))
    }
    async fn response(&self) -> Option<Response> {
        self.row.response.clone().map(|row| Response {
            row,
            project: self.project.clone(),
            held_raw: None,
        })
    }
    async fn edits(&self) -> Vec<Request> {
        Vec::new()
    }
    async fn metadata(&self) -> RequestMetadata {
        RequestMetadata {
            id: ID(self.row.id.to_string()),
            color: self.row.color.clone(),
        }
    }
    /// Free-text note (Corvid extension; stored in the `annotation` column).
    async fn note(&self) -> Option<&str> {
        self.row.annotation.as_deref()
    }
}

pub struct Response {
    pub row: ResponseRow,
    pub project: Arc<Project>,
    /// Bytes of a response held by intercept that has no stored row yet.
    pub held_raw: Option<Vec<u8>>,
}

impl Response {
    /// A response held by intercept (not stored yet), shown from its raw bytes. Its id is 0.
    pub fn held(raw: Vec<u8>, created_at: &str, project: Arc<Project>) -> Self {
        let status = corvid_core::http::parse_head(&raw)
            .map(|h| h.status() as i64)
            .unwrap_or(0);
        let row = ResponseRow {
            id: 0,
            status_code: status,
            length: raw.len() as i64,
            roundtrip_time: 0,
            alteration: "NONE".into(),
            edited: false,
            raw_id: 0,
            created_at: created_at.to_string(),
        };
        Response {
            row,
            project,
            held_raw: Some(raw),
        }
    }
}

#[Object]
impl Response {
    async fn id(&self) -> ID {
        ID(self.row.id.to_string())
    }
    async fn status_code(&self) -> i32 {
        self.row.status_code as i32
    }
    async fn length(&self) -> i32 {
        clamp_i32(self.row.length)
    }
    async fn roundtrip_time(&self) -> i32 {
        clamp_i32(self.row.roundtrip_time)
    }
    async fn alteration(&self) -> Alteration {
        Alteration::from_stored(&self.row.alteration)
    }
    async fn edited(&self) -> bool {
        self.row.edited
    }
    async fn created_at(&self) -> Timestamp {
        Timestamp::from_stored(&self.row.created_at)
    }
    async fn raw(&self) -> Result<Blob> {
        if let Some(raw) = &self.held_raw {
            return Ok(Blob(raw.clone()));
        }
        Ok(Blob(self.project.raw(self.row.raw_id).await.map_err(db)?))
    }
    async fn edits(&self) -> Vec<Response> {
        Vec::new()
    }
    async fn download_uri(&self) -> Uri {
        Uri(format!("/api/responses/{}/raw", self.row.id))
    }
}

#[derive(SimpleObject)]
pub struct RequestMetadata {
    pub id: ID,
    pub color: Option<String>,
}

#[derive(SimpleObject)]
pub struct PageInfo {
    pub has_previous_page: bool,
    pub has_next_page: bool,
    pub start_cursor: Option<String>,
    pub end_cursor: Option<String>,
}

#[derive(SimpleObject)]
pub struct Count {
    pub value: i32,
    pub snapshot: Snapshot,
}

#[derive(SimpleObject)]
pub struct RequestEdge {
    pub node: Request,
    pub cursor: String,
}

pub struct RequestConnection {
    edges: Vec<RequestEdge>,
    page_info: PageInfo,
    count: i64,
    snapshot: i64,
}

#[Object]
impl RequestConnection {
    async fn page_info(&self) -> &PageInfo {
        &self.page_info
    }
    async fn edges(&self) -> &Vec<RequestEdge> {
        &self.edges
    }
    async fn nodes(&self) -> Vec<&Request> {
        self.edges.iter().map(|e| &e.node).collect()
    }
    async fn snapshot(&self) -> Snapshot {
        Snapshot(self.snapshot)
    }
    async fn count(&self) -> Count {
        Count {
            value: clamp_i32(self.count),
            snapshot: Snapshot(self.snapshot),
        }
    }
}

#[derive(Default)]
pub struct RequestsQuery;

#[Object]
impl RequestsQuery {
    async fn request(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Request>> {
        let project = project(ctx).await?;
        let Ok(id) = id.parse::<i64>() else {
            return Ok(None);
        };
        Ok(project.request(id).await.map_err(db)?.map(|row| Request {
            row,
            project,
            held_raw: None,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn requests(
        &self,
        ctx: &Context<'_>,
        after: Option<String>,
        before: Option<String>,
        first: Option<i32>,
        last: Option<i32>,
        filter: Option<HttpqlInput>,
        #[graphql(name = "order")] _order: Option<RequestResponseOrderInput>,
        #[graphql(name = "scopeId")] _scope_id: Option<ID>,
    ) -> Result<RequestConnection> {
        let project = project(ctx).await?;
        let args = PageArgs {
            first: first.map(i64::from),
            last: last.map(i64::from),
            after,
            before,
            filter: filter.map(|f| f.code),
        };
        let page = project.requests(&args, &presets).await.map_err(db)?;
        let snapshot = page.items.iter().map(|(_, r)| r.id).max().unwrap_or(0);
        Ok(RequestConnection {
            page_info: PageInfo {
                has_previous_page: page.has_previous_page,
                has_next_page: page.has_next_page,
                start_cursor: page.start_cursor(),
                end_cursor: page.end_cursor(),
            },
            count: page.count,
            snapshot,
            edges: page
                .items
                .into_iter()
                .map(|(cursor, row)| RequestEdge {
                    node: Request {
                        row,
                        project: project.clone(),
                        held_raw: None,
                    },
                    cursor,
                })
                .collect(),
        })
    }
}

#[derive(InputObject)]
pub struct UpdateRequestMetadataInput {
    pub color: Option<String>,
}

#[derive(SimpleObject)]
pub struct UpdateRequestMetadataPayload {
    pub metadata: Option<RequestMetadata>,
    pub snapshot: Option<Snapshot>,
}

#[derive(Default)]
pub struct RequestsMutation;

#[Object]
impl RequestsMutation {
    async fn update_request_metadata(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: UpdateRequestMetadataInput,
    ) -> Result<UpdateRequestMetadataPayload> {
        let project = project(ctx).await?;
        let Ok(n) = id.parse::<i64>() else {
            return Ok(UpdateRequestMetadataPayload {
                metadata: None,
                snapshot: None,
            });
        };
        let Some(row) = project.request(n).await.map_err(db)? else {
            return Ok(UpdateRequestMetadataPayload {
                metadata: None,
                snapshot: None,
            });
        };
        project
            .set_request_metadata(n, input.color.as_deref(), row.annotation.as_deref())
            .await
            .map_err(db)?;
        Ok(UpdateRequestMetadataPayload {
            metadata: Some(RequestMetadata {
                id,
                color: input.color,
            }),
            snapshot: Some(Snapshot(n)),
        })
    }

    /// Set the free-text note on a request (Corvid extension).
    async fn set_request_note(
        &self,
        ctx: &Context<'_>,
        id: ID,
        note: Option<String>,
    ) -> Result<SetRequestNotePayload> {
        let project = project(ctx).await?;
        let Ok(n) = id.parse::<i64>() else {
            return Ok(SetRequestNotePayload { request: None });
        };
        let note = note.filter(|s| !s.is_empty());
        project
            .set_request_note(n, note.as_deref())
            .await
            .map_err(db)?;
        let request = project.request(n).await.map_err(db)?.map(|row| Request {
            row,
            project: project.clone(),
            held_raw: None,
        });
        Ok(SetRequestNotePayload { request })
    }
}

#[derive(SimpleObject)]
pub struct SetRequestNotePayload {
    pub request: Option<Request>,
}

pub struct RequestChangePayload {
    edge_row: RequestRow,
    project: Arc<Project>,
}

impl RequestChangePayload {
    fn edge(&self) -> RequestEdge {
        RequestEdge {
            cursor: corvid_store::Cursor::from_id(self.edge_row.id).encode(),
            node: Request {
                row: self.edge_row.clone(),
                project: self.project.clone(),
                held_raw: None,
            },
        }
    }
}

#[Object(name = "CreatedRequestPayload")]
impl RequestChangePayload {
    async fn request_edge(
        &self,
        #[graphql(name = "order")] _order: Option<RequestResponseOrderInput>,
    ) -> RequestEdge {
        self.edge()
    }
    async fn snapshot(&self) -> Snapshot {
        Snapshot(self.edge_row.id)
    }
}

pub struct UpdatedRequestPayload(RequestChangePayload);

#[Object]
impl UpdatedRequestPayload {
    async fn request_edge(
        &self,
        #[graphql(name = "order")] _order: Option<RequestResponseOrderInput>,
    ) -> RequestEdge {
        self.0.edge()
    }
    async fn snapshot(&self) -> Snapshot {
        Snapshot(self.0.edge_row.id)
    }
}

#[derive(Default)]
pub struct RequestsSubscription;

/// Requests in the current project matching `filter`, as they appear in `kind` events.
fn request_events(
    ctx: &Context<'_>,
    filter: Option<HttpqlInput>,
    on_response: bool,
) -> impl Stream<Item = RequestChangePayload> + 'static {
    let st = state(ctx);
    let workspace = st.workspace.clone();
    let rx = st.proxy.subscribe();
    let filter = filter.map(|f| f.code).filter(|c| !c.trim().is_empty());
    BroadcastStream::new(rx).filter_map(move |ev| {
        let workspace = workspace.clone();
        let filter = filter.clone();
        async move {
            let (project_id, request_id) = match ev.ok()? {
                Event::RequestCreated {
                    project_id,
                    request_id,
                } if !on_response => (project_id, request_id),
                Event::ResponseCreated {
                    project_id,
                    request_id,
                    ..
                } if on_response => (project_id, request_id),
                _ => return None,
            };
            let project = workspace.current().await.filter(|p| p.id == project_id)?;
            if let Some(f) = &filter {
                if !project
                    .request_matches(request_id, f, &presets)
                    .await
                    .ok()?
                {
                    return None;
                }
            }
            let row = project.request(request_id).await.ok()??;
            Some(RequestChangePayload {
                edge_row: row,
                project,
            })
        }
    })
}

#[Subscription]
impl RequestsSubscription {
    async fn created_request(
        &self,
        ctx: &Context<'_>,
        filter: Option<HttpqlInput>,
        #[graphql(name = "scopeId")] _scope_id: Option<ID>,
    ) -> impl Stream<Item = RequestChangePayload> {
        request_events(ctx, filter, false)
    }

    async fn updated_request(
        &self,
        ctx: &Context<'_>,
        filter: Option<HttpqlInput>,
        #[graphql(name = "scopeId")] _scope_id: Option<ID>,
    ) -> impl Stream<Item = UpdatedRequestPayload> {
        request_events(ctx, filter, true).map(UpdatedRequestPayload)
    }
}
