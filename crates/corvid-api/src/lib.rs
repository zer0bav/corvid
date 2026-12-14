//! GraphQL API (upstream-compatible subset, see `spec/compat.md`) and HTTP routes.

mod auth;
pub mod mcp;
mod services;
mod errors;
mod projects;
mod requests;
mod runtime;
mod scalars;
mod state;

use std::net::SocketAddr;
use std::sync::Arc;

use async_graphql::http::GraphiQLSource;
use async_graphql::{MergedObject, MergedSubscription, Schema};
use async_graphql_axum::{GraphQLProtocol, GraphQLRequest, GraphQLResponse, GraphQLWebSocket};
use axum::extract::{FromRequestParts, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::body::Bytes;
use axum::Router;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::service::TowerToHyperService;
use corvid_proxy::{ApiHandler, BoxIo};

pub use auth::Authed;
pub use state::ApiState;

#[derive(MergedObject, Default)]
#[graphql(name = "QueryRoot")]
pub struct QueryRoot(requests::RequestsQuery, projects::ProjectsQuery, runtime::RuntimeQuery, services::ServicesQuery);

#[derive(MergedObject, Default)]
#[graphql(name = "MutationRoot")]
pub struct MutationRoot(requests::RequestsMutation, projects::ProjectsMutation, auth::AuthMutation, services::ServicesMutation);

#[derive(MergedSubscription, Default)]
#[graphql(name = "SubscriptionRoot")]
pub struct SubscriptionRoot(requests::RequestsSubscription, auth::AuthSubscription, services::AiSubscription);

pub type ApiSchema = Schema<QueryRoot, MutationRoot, SubscriptionRoot>;

pub fn schema(state: Arc<ApiState>) -> ApiSchema {
    Schema::build(QueryRoot::default(), MutationRoot::default(), SubscriptionRoot::default())
        .data(state)
        .extension(auth::AuthGuard)
        .limit_depth(32)
        .finish()
}

#[derive(Clone)]
struct AppState {
    schema: ApiSchema,
    api: Arc<ApiState>,
    require_auth: bool,
}

pub struct ApiOptions {
    /// Skip token checks (development only).
    pub require_auth: bool,
}

pub fn router(api: Arc<ApiState>, opts: ApiOptions) -> Router {
    let st = AppState { schema: schema(api.clone()), api, require_auth: opts.require_auth };
    Router::new()
        .route("/graphql", get(graphiql).post(graphql))
        .route("/ws/graphql", get(graphql_ws))
        .route("/mcp", get(mcp_get).post(mcp_post).delete(mcp_get))
        .route("/ca.crt", get(ca_pem))
        .route("/ca.der", get(ca_der))
        .route("/files/{name}", get(hosted_file))
        .fallback(get(static_file))
        .layer(axum::middleware::from_fn(host_check))
        .with_state(st)
}

async fn authed(st: &AppState, headers: &HeaderMap) -> Authed {
    if !st.require_auth {
        return Authed(true);
    }
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .map(str::trim);
    match token {
        Some(t) if !t.is_empty() => Authed(st.api.workspace.token_valid(t).await.unwrap_or(false)),
        _ => Authed(false),
    }
}

async fn mcp_post(State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let a = authed(&st, &headers).await;
    mcp::http_post(st.api.clone(), a.0, &headers, body).await
}

/// No server-initiated stream: the MCP transport allows answering GET with 405.
async fn mcp_get() -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response()
}

async fn graphql(State(st): State<AppState>, headers: HeaderMap, req: GraphQLRequest) -> GraphQLResponse {
    let a = authed(&st, &headers).await;
    st.schema.execute(req.into_inner().data(a)).await.into()
}

async fn graphql_ws(
    State(st): State<AppState>,
    protocol: GraphQLProtocol,
    upgrade: WebSocketUpgrade,
) -> Response {
    let schema = st.schema.clone();
    upgrade
        .protocols(async_graphql::http::ALL_WEBSOCKET_PROTOCOLS)
        .on_upgrade(move |socket| async move {
            GraphQLWebSocket::new(socket, schema, protocol)
                .on_connection_init(move |payload| async move {
                    let mut data = async_graphql::Data::default();
                    if !st.require_auth {
                        data.insert(Authed(true));
                        return Ok(data);
                    }
                    let token = payload
                        .get("Authorization")
                        .or_else(|| payload.get("authorization"))
                        .and_then(|v| v.as_str())
                        .and_then(|v| v.strip_prefix("Bearer "))
                        .unwrap_or("")
                        .to_string();
                    let ok = !token.is_empty() && st.api.workspace.token_valid(&token).await.unwrap_or(false);
                    data.insert(Authed(ok));
                    Ok(data)
                })
                .serve()
                .await
        })
}

async fn graphiql() -> impl IntoResponse {
    Html(GraphiQLSource::build().endpoint("/graphql").subscription_endpoint("/ws/graphql").finish())
}

async fn ca_pem(State(st): State<AppState>) -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/x-pem-file"), (header::CONTENT_DISPOSITION, "attachment; filename=\"corvid-ca.crt\"")],
        st.api.proxy.ca.cert_pem().to_string(),
    )
}

async fn ca_der(State(st): State<AppState>) -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/x-x509-ca-cert"), (header::CONTENT_DISPOSITION, "attachment; filename=\"corvid-ca.der\"")],
        st.api.proxy.ca.cert_der().to_vec(),
    )
}

/// Serve a hosted file's bytes from the current project at `/files/<name>`.
async fn hosted_file(State(st): State<AppState>, axum::extract::Path(name): axum::extract::Path<String>) -> Response {
    match st.api.service.hosted_file_content(&name).await {
        Ok(Some(bytes)) => {
            let mime = mime_guess::from_path(&name).first_or_octet_stream();
            ([(header::CONTENT_TYPE, mime.as_ref().to_string())], bytes).into_response()
        }
        _ => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

#[derive(rust_embed::Embed)]
#[folder = "../../web/dist"]
struct WebUi;

/// Serve the embedded web UI; unknown paths get `index.html` (client-side routing).
async fn static_file(uri: axum::http::Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let (file, name) = match WebUi::get(path).filter(|_| !path.is_empty()) {
        Some(f) => (f, path),
        None => match WebUi::get("index.html") {
            Some(f) => (f, "index.html"),
            None => return (StatusCode::NOT_FOUND, "web UI not built").into_response(),
        },
    };
    let mime = mime_guess::from_path(name).first_or_octet_stream();
    let cache = if name.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
    ([(header::CONTENT_TYPE, mime.as_ref().to_string()), (header::CACHE_CONTROL, cache.to_string())], file.data.into_owned()).into_response()
}

/// Reject requests whose Host is not a loopback name (DNS-rebinding protection).
async fn host_check(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.rsplit_once(':').map_or(host, |(h, _)| h)
    };
    let allowed = matches!(name, "localhost" | "127.0.0.1" | "::1" | "0.0.0.0")
        || name.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
        || std::env::var("CORVID_ALLOWED_HOSTS").is_ok_and(|v| v.split(',').any(|h| h.trim() == name));
    if !allowed {
        return (StatusCode::FORBIDDEN, "Host not allowed").into_response();
    }
    next.run(req).await
}

/// Serve the router on connections handed over by the proxy listener.
pub fn api_handler(router: Router) -> ApiHandler {
    Arc::new(move |io: BoxIo, _peer: SocketAddr| {
        let svc = TowerToHyperService::new(router.clone());
        Box::pin(async move {
            let builder = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
            if let Err(e) = builder.serve_connection_with_upgrades(TokioIo::new(io), svc).await {
                tracing::debug!(error = %e, "api connection error");
            }
        })
    })
}

// Keep FromRequestParts in scope for the GraphQLProtocol extractor.
#[allow(unused_imports)]
use FromRequestParts as _;
