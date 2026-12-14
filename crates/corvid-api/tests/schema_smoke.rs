//! In-process smoke tests: build the schema the way `corvid-server` does and execute
//! queries and mutations against a throwaway data directory. No network involved.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use async_graphql::Request;
use corvid_api::{ApiOptions, ApiState, Authed};
use corvid_core::{Alteration, NewRequest, NewResponse, Source};
use corvid_proxy::{CertificateAuthority, Proxy};
use corvid_service::Service;
use corvid_store::Workspace;
use serde_json::{json, Value};

static N: AtomicU32 = AtomicU32::new(0);

fn data_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "schema-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

async fn state() -> Arc<ApiState> {
    let dir = data_dir();
    let workspace = Arc::new(Workspace::open(&dir).await.unwrap());
    workspace.restore_or_default().await.unwrap();
    let ca = Arc::new(CertificateAuthority::load_or_create(&dir.join("ca")).unwrap());
    let proxy = Proxy::new(workspace.clone(), ca);
    let service = Service::new(workspace.clone(), proxy.clone());
    Arc::new(ApiState {
        workspace,
        proxy,
        service,
        version: "test".into(),
    })
}

async fn exec(schema: &corvid_api::ApiSchema, query: &str) -> Value {
    let resp = schema.execute(Request::new(query).data(Authed(true))).await;
    assert!(resp.errors.is_empty(), "{query}\n{:?}", resp.errors);
    serde_json::to_value(resp.data).unwrap()
}

async fn seed_request(st: &ApiState, path: &str) -> i64 {
    let p = st.workspace.current().await.unwrap();
    let raw = format!("GET {path} HTTP/1.1\r\nHost: example.test\r\n\r\n").into_bytes();
    let id = p
        .insert_request(&NewRequest {
            host: "example.test".into(),
            port: 80,
            is_tls: false,
            method: "GET".into(),
            path: path.into(),
            query: String::new(),
            raw,
            source: Source::Intercept,
            alteration: Alteration::None,
            created_at: chrono::Utc::now(),
        })
        .await
        .unwrap();
    let body =
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\nok".to_vec();
    p.insert_response(
        id,
        &NewResponse {
            status_code: 200,
            raw: body,
            roundtrip_ms: 5,
            alteration: Alteration::None,
            created_at: chrono::Utc::now(),
        },
    )
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn unauthenticated_requests_are_rejected() {
    let st = state().await;
    let schema = corvid_api::schema(st);
    let resp = schema.execute(Request::new("{ scopes { id } }")).await;
    assert!(!resp.errors.is_empty());
    assert!(format!("{:?}", resp.errors).contains("Operation error"));
}

#[tokio::test]
async fn requests_list_and_filter() {
    let st = state().await;
    let schema = corvid_api::schema(st.clone());
    let a = seed_request(&st, "/a").await;
    seed_request(&st, "/b").await;
    let data = exec(
        &schema,
        "{ requests(first: 10) { count { value } edges { node { id path } } } }",
    )
    .await;
    assert_eq!(data["requests"]["count"]["value"], 2);
    assert_eq!(data["requests"]["edges"][0]["node"]["id"], a.to_string());
    let data = exec(
        &schema,
        r#"{ requests(first: 10, filter: { code: "req.path.eq:\"/b\"" }) { count { value } } }"#,
    )
    .await;
    assert_eq!(data["requests"]["count"]["value"], 1);
}

#[tokio::test]
async fn findings_crud_and_triage() {
    let st = state().await;
    let schema = corvid_api::schema(st.clone());
    let rid = seed_request(&st, "/vuln").await;

    let data = exec(
        &schema,
        &format!(r#"mutation {{ createFinding(requestId: "{rid}", input: {{ title: "Bad", description: "d", reporter: "tester", dedupeKey: "k1" }}) {{ finding {{ id title severity status }} error {{ __typename }} }} }}"#),
    )
    .await;
    let f = &data["createFinding"]["finding"];
    assert_eq!(f["title"], "Bad");
    assert_eq!(f["status"], "open");
    assert_eq!(f["severity"], Value::Null);
    let fid = f["id"].as_str().unwrap().to_string();

    // Duplicate dedupe key is reported as an error payload, not a second row.
    let dup = exec(&schema, &format!(r#"mutation {{ createFinding(requestId: "{rid}", input: {{ title: "Bad", reporter: "tester", dedupeKey: "k1" }}) {{ finding {{ id }} error {{ __typename }} }} }}"#)).await;
    assert_eq!(dup["createFinding"]["finding"], Value::Null);
    assert_eq!(
        dup["createFinding"]["error"]["__typename"],
        "OtherUserError"
    );

    // Triage.
    let t = exec(&schema, &format!(r#"mutation {{ updateFindingTriage(id: "{fid}", severity: "high", status: "confirmed") {{ finding {{ severity status title }} }} }}"#)).await;
    assert_eq!(
        t["updateFindingTriage"]["finding"],
        json!({ "severity": "high", "status": "confirmed", "title": "Bad" })
    );
    // Partial update keeps the other field.
    let t = exec(&schema, &format!(r#"mutation {{ updateFindingTriage(id: "{fid}", status: "fixed") {{ finding {{ severity status }} }} }}"#)).await;
    assert_eq!(
        t["updateFindingTriage"]["finding"],
        json!({ "severity": "high", "status": "fixed" })
    );
    // Invalid values are rejected.
    let bad = schema.execute(Request::new(format!(r#"mutation {{ updateFindingTriage(id: "{fid}", severity: "urgent") {{ finding {{ id }} }} }}"#)).data(Authed(true))).await;
    assert!(!bad.errors.is_empty());

    // Severity filter and the plain update/query paths keep working.
    let q = exec(&schema, r#"{ findings(first: 10, filter: { severity: "high" }) { count { value } nodes { id severity status } } }"#).await;
    assert_eq!(q["findings"]["count"]["value"], 1);
    let q = exec(
        &schema,
        r#"{ findings(first: 10, filter: { severity: "low" }) { count { value } } }"#,
    )
    .await;
    assert_eq!(q["findings"]["count"]["value"], 0);
    let u = exec(&schema, &format!(r#"mutation {{ updateFinding(id: "{fid}", input: {{ title: "Worse" }}) {{ finding {{ title severity }} }} }}"#)).await;
    assert_eq!(
        u["updateFinding"]["finding"],
        json!({ "title": "Worse", "severity": "high" })
    );
    let d = exec(
        &schema,
        &format!(r#"mutation {{ deleteFindings(input: {{ ids: ["{fid}"] }}) {{ deletedIds }} }}"#),
    )
    .await;
    assert_eq!(d["deleteFindings"]["deletedIds"], json!([fid]));
    let q = exec(&schema, "{ findings(first: 10) { count { value } } }").await;
    assert_eq!(q["findings"]["count"]["value"], 0);
}

#[tokio::test]
async fn scopes_crud() {
    let st = state().await;
    let schema = corvid_api::schema(st);
    let c = exec(&schema, r#"mutation { createScope(input: { name: "lab", allowlist: ["*.example.test"], denylist: [] }) { scope { id name allowlist denylist } } }"#).await;
    let scope = &c["createScope"]["scope"];
    assert_eq!(scope["name"], "lab");
    assert_eq!(scope["allowlist"], json!(["*.example.test"]));
    let id = scope["id"].as_str().unwrap().to_string();
    let q = exec(&schema, "{ scopes { id name } }").await;
    assert_eq!(q["scopes"].as_array().unwrap().len(), 1);
    exec(
        &schema,
        &format!(r#"mutation {{ deleteScope(id: "{id}") {{ deletedId }} }}"#),
    )
    .await;
    let q = exec(&schema, "{ scopes { id } }").await;
    assert!(q["scopes"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn har_export_and_import_through_the_schema() {
    let st = state().await;
    let schema = corvid_api::schema(st.clone());
    seed_request(&st, "/har").await;
    let data = exec(
        &schema,
        r#"mutation { exportHar { filename count content } }"#,
    )
    .await;
    assert_eq!(data["exportHar"]["count"], 1);
    let har: Value = serde_json::from_str(data["exportHar"]["content"].as_str().unwrap()).unwrap();
    assert_eq!(har["log"]["version"], "1.2");
    assert_eq!(
        har["log"]["entries"][0]["request"]["url"],
        "http://example.test/har"
    );
    assert_eq!(har["log"]["entries"][0]["response"]["status"], 200);
    // Filtered export that matches nothing.
    let data = exec(
        &schema,
        r#"mutation { exportHar(filter: "req.path.eq:\"/nope\"") { count } }"#,
    )
    .await;
    assert_eq!(data["exportHar"]["count"], 0);

    // Import back into the same project and read it.
    let n = st
        .service
        .import_har(serde_json::to_string(&har).unwrap().as_bytes())
        .await
        .unwrap();
    assert_eq!(n, 1);
    let data = exec(&schema, "{ requests(first: 10) { count { value } } }").await;
    assert_eq!(data["requests"]["count"]["value"], 2);
    // Garbage is refused.
    assert!(st.service.import_har(b"{}").await.is_err());
}

#[tokio::test]
async fn project_bundle_round_trip() {
    let st = state().await;
    seed_request(&st, "/bundle").await;
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("bundle-{}.corvid", std::process::id()));
    st.service.export_project_bundle(None, &out).await.unwrap();
    let (id, name) = st
        .service
        .import_project_bundle(&out, Some("copy"))
        .await
        .unwrap();
    assert_eq!(name, "copy");
    st.service.select_project(&id).await.unwrap();
    let schema = corvid_api::schema(st.clone());
    let data = exec(
        &schema,
        r#"{ requests(first: 10) { count { value } edges { node { path } } } }"#,
    )
    .await;
    assert_eq!(data["requests"]["count"]["value"], 1);
    assert_eq!(data["requests"]["edges"][0]["node"]["path"], "/bundle");
    // Garbage is rejected.
    let junk = out.with_extension("junk");
    std::fs::write(&junk, b"not a bundle at all").unwrap();
    assert!(st.service.import_project_bundle(&junk, None).await.is_err());
    let _ = std::fs::remove_file(out);
    let _ = std::fs::remove_file(junk);
}

#[tokio::test]
async fn mcp_endpoint_in_process() {
    use axum::body::Body;
    use axum::http::{header, Request as HttpRequest};
    use tower::ServiceExt;

    let st = state().await;
    let router = corvid_api::router(
        st,
        ApiOptions {
            require_auth: false,
        },
    );
    let call = |body: Value| {
        let router = router.clone();
        async move {
            let req = HttpRequest::post("/mcp")
                .header(header::HOST, "localhost")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json, text/event-stream")
                .body(Body::from(body.to_string()))
                .unwrap();
            let resp = router.oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, bytes)
        }
    };
    let (status, bytes) = call(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } } })).await;
    assert!(status.is_success(), "{status}");
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["id"], 1);
    assert!(v["result"]["serverInfo"].is_object(), "{v}");
    let (_, bytes) = call(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).await;
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    let tools = v["result"]["tools"].as_array().expect("tools list");
    assert!(tools.iter().any(|t| t["name"] == "list_findings"));
    // A non-loopback Host is refused (DNS rebinding protection).
    let req = HttpRequest::post("/mcp")
        .header(header::HOST, "evil.example")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(router.clone().oneshot(req).await.unwrap().status(), 403);
}
