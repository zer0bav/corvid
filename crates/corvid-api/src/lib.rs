//! GraphQL API (upstream-compatible subset, see `spec/compat.md`) and HTTP routes.

mod auth;
mod errors;
pub mod mcp;
mod projects;
mod requests;
mod runtime;
mod scalars;
mod services;
mod state;

use std::net::SocketAddr;
use std::sync::Arc;

use async_graphql::http::GraphiQLSource;
use async_graphql::{MergedObject, MergedSubscription, Schema};
use async_graphql_axum::{GraphQLProtocol, GraphQLRequest, GraphQLResponse, GraphQLWebSocket};
use axum::body::Bytes;
use axum::extract::{FromRequestParts, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use corvid_proxy::{ApiHandler, BoxIo};
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::service::TowerToHyperService;

pub use auth::{Authed, ClientPeer, RequestToken};
pub use state::ApiState;

#[derive(MergedObject, Default)]
#[graphql(name = "QueryRoot")]
pub struct QueryRoot(
    requests::RequestsQuery,
    projects::ProjectsQuery,
    runtime::RuntimeQuery,
    services::ServicesQuery,
);

#[derive(MergedObject, Default)]
#[graphql(name = "MutationRoot")]
pub struct MutationRoot(
    requests::RequestsMutation,
    projects::ProjectsMutation,
    auth::AuthMutation,
    services::ServicesMutation,
);

#[derive(MergedSubscription, Default)]
#[graphql(name = "SubscriptionRoot")]
pub struct SubscriptionRoot(
    requests::RequestsSubscription,
    auth::AuthSubscription,
    services::AiSubscription,
);

pub type ApiSchema = Schema<QueryRoot, MutationRoot, SubscriptionRoot>;

pub fn schema(state: Arc<ApiState>) -> ApiSchema {
    Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        SubscriptionRoot::default(),
    )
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
    let st = AppState {
        schema: schema(api.clone()),
        api,
        require_auth: opts.require_auth,
    };
    // The API itself: only same-origin (or Origin-less, e.g. CLI) callers.
    let api_routes = Router::new()
        .route("/graphql", get(graphiql).post(graphql))
        .route("/ws/graphql", get(graphql_ws))
        .route("/mcp", get(mcp_get).post(mcp_post).delete(mcp_get))
        .route_layer(axum::middleware::from_fn(csrf_check));
    // Hosted files are meant to be fetched by targets under test, so they skip the
    // loopback Host check; they are served sandboxed (see `hosted_file`).
    let files = Router::new().route("/files/{name}", get(hosted_file));
    Router::new()
        .merge(api_routes)
        .route("/ca.crt", get(ca_pem))
        .route("/ca.der", get(ca_der))
        .fallback(get(static_file))
        .layer(axum::middleware::from_fn(host_check))
        .merge(files)
        .with_state(st)
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

async fn authed(st: &AppState, headers: &HeaderMap) -> Authed {
    if !st.require_auth {
        return Authed(true);
    }
    match bearer(headers) {
        Some(t) => Authed(st.api.workspace.token_valid(&t).await.unwrap_or(false)),
        None => Authed(false),
    }
}

/// Peer address stored per connection by [`api_handler`]; `None` when unknown.
fn peer_of(ext: Option<axum::Extension<ClientPeer>>) -> ClientPeer {
    ext.map(|e| e.0).unwrap_or(ClientPeer(None))
}

async fn mcp_post(State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let a = authed(&st, &headers).await;
    mcp::http_post(st.api.clone(), a.0, &headers, body).await
}

/// No server-initiated stream: the MCP transport allows answering GET with 405.
async fn mcp_get() -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response()
}

async fn graphql(
    State(st): State<AppState>,
    peer: Option<axum::Extension<ClientPeer>>,
    headers: HeaderMap,
    req: GraphQLRequest,
) -> GraphQLResponse {
    let a = authed(&st, &headers).await;
    let req = req
        .into_inner()
        .data(a)
        .data(peer_of(peer))
        .data(RequestToken(bearer(&headers)));
    st.schema.execute(req).await.into()
}

async fn graphql_ws(
    State(st): State<AppState>,
    peer: Option<axum::Extension<ClientPeer>>,
    protocol: GraphQLProtocol,
    upgrade: WebSocketUpgrade,
) -> Response {
    let schema = st.schema.clone();
    let peer = peer_of(peer);
    upgrade
        .protocols(async_graphql::http::ALL_WEBSOCKET_PROTOCOLS)
        .on_upgrade(move |socket| async move {
            GraphQLWebSocket::new(socket, schema, protocol)
                .on_connection_init(move |payload| async move {
                    let mut data = async_graphql::Data::default();
                    data.insert(peer);
                    let token = payload
                        .get("Authorization")
                        .or_else(|| payload.get("authorization"))
                        .and_then(|v| v.as_str())
                        .and_then(|v| v.strip_prefix("Bearer "))
                        .unwrap_or("")
                        .to_string();
                    if !st.require_auth {
                        data.insert(Authed(true));
                        data.insert(RequestToken((!token.is_empty()).then_some(token)));
                        return Ok(data);
                    }
                    let ok = !token.is_empty()
                        && st.api.workspace.token_valid(&token).await.unwrap_or(false);
                    data.insert(Authed(ok));
                    data.insert(RequestToken((!token.is_empty()).then_some(token)));
                    Ok(data)
                })
                .serve()
                .await
        })
}

async fn graphiql() -> impl IntoResponse {
    Html(
        GraphiQLSource::build()
            .endpoint("/graphql")
            .subscription_endpoint("/ws/graphql")
            .finish(),
    )
}

async fn ca_pem(State(st): State<AppState>) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "application/x-pem-file"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"corvid-ca.crt\"",
            ),
        ],
        st.api.proxy.ca.cert_pem().to_string(),
    )
}

async fn ca_der(State(st): State<AppState>) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "application/x-x509-ca-cert"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"corvid-ca.der\"",
            ),
        ],
        st.api.proxy.ca.cert_der().to_vec(),
    )
}

/// Serve a hosted file's bytes from the current project at `/files/<name>`.
///
/// The files are attacker-influenced content served from the UI's own origin, so
/// they are sandboxed (no script access to the origin), never MIME-sniffed, and only
/// shown inline for passive types.
async fn hosted_file(
    State(st): State<AppState>,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> Response {
    match st.api.service.hosted_file_content(&name).await {
        Ok(Some(bytes)) => {
            let mime = mime_guess::from_path(&name).first_or_octet_stream();
            let headers = [
                (header::CONTENT_TYPE, mime.as_ref().to_string()),
                (header::CONTENT_SECURITY_POLICY, "sandbox".to_string()),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    if inline_safe(mime.essence_str()) {
                        "inline"
                    } else {
                        "attachment"
                    }
                    .to_string(),
                ),
            ];
            (headers, bytes).into_response()
        }
        _ => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

/// Types a browser renders without running script (SVG and HTML are not among them).
fn inline_safe(mime: &str) -> bool {
    matches!(
        mime,
        "text/plain"
            | "text/csv"
            | "application/json"
            | "application/pdf"
            | "image/png"
            | "image/jpeg"
            | "image/gif"
            | "image/webp"
    ) || mime.starts_with("audio/")
        || mime.starts_with("video/")
}

/// Block cross-site use of the API (CSRF and cross-site WebSocket hijacking).
///
/// * A request with an `Origin` header must come from the server's own origin
///   (same scheme-less authority as `Host`, which `host_check` limits to loopback
///   names) or from `CORVID_ALLOWED_ORIGINS`. Non-browser clients send no Origin.
/// * POSTs must be JSON or carry an `Authorization` header: both force a CORS
///   preflight, so an HTML form or a `text/plain` "simple" request cannot reach the
///   API even with `--no-auth`.
async fn csrf_check(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    if !origin_allowed(req.headers()) {
        return (StatusCode::FORBIDDEN, "Origin not allowed").into_response();
    }
    if req.method() == axum::http::Method::POST && !preflighted_post(req.headers()) {
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
        )
            .into_response();
    }
    next.run(req).await
}

fn origin_allowed(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let origin = origin.trim().trim_end_matches('/');
    if std::env::var("CORVID_ALLOWED_ORIGINS").is_ok_and(|v| {
        v.split(',')
            .any(|o| o.trim().trim_end_matches('/').eq_ignore_ascii_case(origin))
    }) {
        return true;
    }
    let Some(authority) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    !host.is_empty() && authority.eq_ignore_ascii_case(host)
}

fn preflighted_post(headers: &HeaderMap) -> bool {
    if headers.contains_key(header::AUTHORIZATION) {
        return true;
    }
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let essence = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    essence == "application/json"
        || (essence.starts_with("application/") && essence.ends_with("+json"))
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
    let cache = if name.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        [
            (header::CONTENT_TYPE, mime.as_ref().to_string()),
            (header::CACHE_CONTROL, cache.to_string()),
        ],
        file.data.into_owned(),
    )
        .into_response()
}

/// Reject requests whose Host is not a loopback name (DNS-rebinding protection).
async fn host_check(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.rsplit_once(':').map_or(host, |(h, _)| h)
    };
    let allowed = matches!(name, "localhost" | "127.0.0.1" | "::1" | "0.0.0.0")
        || name
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
        || std::env::var("CORVID_ALLOWED_HOSTS")
            .is_ok_and(|v| v.split(',').any(|h| h.trim() == name));
    if !allowed {
        return (StatusCode::FORBIDDEN, "Host not allowed").into_response();
    }
    next.run(req).await
}

/// Serve the router on connections handed over by the proxy listener.
pub fn api_handler(router: Router) -> ApiHandler {
    Arc::new(move |io: BoxIo, peer: SocketAddr| {
        let svc = TowerToHyperService::new(
            router
                .clone()
                .layer(axum::Extension(ClientPeer(Some(peer)))),
        );
        Box::pin(async move {
            let builder = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
            if let Err(e) = builder
                .serve_connection_with_upgrades(TokioIo::new(io), svc)
                .await
            {
                tracing::debug!(error = %e, "api connection error");
            }
        })
    })
}

// Keep FromRequestParts in scope for the GraphQLProtocol extractor.
#[allow(unused_imports)]
use FromRequestParts as _;

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(k.clone(), v.parse().unwrap());
        }
        h
    }

    #[test]
    fn origin_must_match_host() {
        assert!(origin_allowed(&headers(&[(
            header::HOST,
            "127.0.0.1:8080"
        )])));
        assert!(origin_allowed(&headers(&[
            (header::HOST, "127.0.0.1:8080"),
            (header::ORIGIN, "http://127.0.0.1:8080")
        ])));
        assert!(origin_allowed(&headers(&[
            (header::HOST, "localhost:5173"),
            (header::ORIGIN, "http://localhost:5173")
        ])));
        assert!(!origin_allowed(&headers(&[
            (header::HOST, "127.0.0.1:8080"),
            (header::ORIGIN, "https://evil.example")
        ])));
        assert!(!origin_allowed(&headers(&[
            (header::HOST, "127.0.0.1:8080"),
            (header::ORIGIN, "http://127.0.0.1:3000")
        ])));
        assert!(!origin_allowed(&headers(&[
            (header::HOST, "127.0.0.1:8080"),
            (header::ORIGIN, "null")
        ])));
        assert!(!origin_allowed(&headers(&[
            (header::HOST, "127.0.0.1:8080"),
            (header::ORIGIN, "http://127.0.0.1:8080.evil.example")
        ])));
    }

    #[test]
    fn simple_posts_are_rejected() {
        assert!(preflighted_post(&headers(&[(
            header::CONTENT_TYPE,
            "application/json"
        )])));
        assert!(preflighted_post(&headers(&[(
            header::CONTENT_TYPE,
            "application/json; charset=utf-8"
        )])));
        assert!(preflighted_post(&headers(&[
            (header::CONTENT_TYPE, "multipart/form-data; boundary=x"),
            (header::AUTHORIZATION, "Bearer t")
        ])));
        assert!(!preflighted_post(&headers(&[(
            header::CONTENT_TYPE,
            "text/plain"
        )])));
        assert!(!preflighted_post(&headers(&[(
            header::CONTENT_TYPE,
            "application/x-www-form-urlencoded"
        )])));
        assert!(!preflighted_post(&headers(&[(
            header::CONTENT_TYPE,
            "multipart/form-data; boundary=x"
        )])));
        assert!(!preflighted_post(&HeaderMap::new()));
    }

    #[test]
    fn hosted_file_inline_types() {
        assert!(inline_safe("image/png"));
        assert!(!inline_safe("text/html"));
        assert!(!inline_safe("image/svg+xml"));
        assert!(!inline_safe("application/xml"));
    }
}
