//! Native Model Context Protocol server: `POST /mcp` (Streamable HTTP transport, JSON
//! responses, no server-initiated stream). AI agents drive the proxy through tools that
//! wrap the service layer and the local traffic model (`corvid_service::intel`).
//!
//! Auth is the same bearer token as the GraphQL API. `corvid mcp` (in the CLI) bridges
//! stdio clients to this endpoint.

use std::sync::Arc;

use axum::body::Bytes;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use corvid_service::tools::{call_tool, tools, INSTRUCTIONS, MAX_TEXT};
use serde_json::{json, Value};

use crate::state::ApiState;

/// Protocol revisions this server speaks, newest first.
const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// Handle one JSON-RPC message. `None` for notifications.
pub async fn handle(st: &ApiState, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str);
    let (Some(id), Some(method)) = (id, method) else {
        // Notification (no id) or a response from the client: nothing to answer.
        return None;
    };
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    Some(match method {
        "initialize" => {
            let asked = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(VERSIONS[0]);
            let version = if VERSIONS.contains(&asked) {
                asked
            } else {
                VERSIONS[0]
            };
            rpc_ok(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "corvid", "title": "Corvid", "version": st.version },
                    "instructions": INSTRUCTIONS,
                }),
            )
        }
        "ping" => rpc_ok(id, json!({})),
        "tools/list" => rpc_ok(id, json!({ "tools": tools() })),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if !tools().iter().any(|t| t["name"] == name) {
                return Some(rpc_error(id, -32602, &format!("unknown tool `{name}`")));
            }
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match call_tool(&st.service, name, &args).await {
                Ok(v) => {
                    let mut s = serde_json::to_string_pretty(&v).unwrap_or_default();
                    if s.len() > MAX_TEXT * 8 {
                        let mut cut = MAX_TEXT * 8;
                        while !s.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        s.truncate(cut);
                        s.push_str("\n…[truncated]");
                    }
                    rpc_ok(
                        id,
                        json!({ "content": [{ "type": "text", "text": s }], "structuredContent": v, "isError": false }),
                    )
                }
                Err(err) => rpc_ok(
                    id,
                    json!({ "content": [{ "type": "text", "text": err }], "isError": true }),
                ),
            }
        }
        "resources/list" => rpc_ok(id, json!({ "resources": [] })),
        "prompts/list" => rpc_ok(id, json!({ "prompts": [] })),
        _ => rpc_error(id, -32601, &format!("method not found: {method}")),
    })
}

pub(crate) async fn http_post(
    st: Arc<ApiState>,
    authed: bool,
    headers: &HeaderMap,
    body: Bytes,
) -> Response {
    if !authed {
        let mut r = (
            StatusCode::UNAUTHORIZED,
            axum::Json(rpc_error(
                Value::Null,
                -32001,
                "missing or invalid bearer token",
            )),
        )
            .into_response();
        r.headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return r;
    }
    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                axum::Json(rpc_error(
                    Value::Null,
                    -32700,
                    &format!("parse error: {err}"),
                )),
            )
                .into_response()
        }
    };
    let is_init = msg.get("method").and_then(Value::as_str) == Some("initialize");
    let reply = match &msg {
        Value::Array(batch) => {
            let mut out = Vec::new();
            for m in batch {
                if let Some(r) = handle(&st, m).await {
                    out.push(r);
                }
            }
            if out.is_empty() {
                None
            } else {
                Some(Value::Array(out))
            }
        }
        m => handle(&st, m).await,
    };
    let mut resp = match reply {
        Some(v) => axum::Json(v).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    };
    let session = headers
        .get("mcp-session-id")
        .cloned()
        .or_else(|| is_init.then(|| HeaderValue::from_str(&uuid_like()).expect("ascii")));
    if let Some(s) = session {
        resp.headers_mut().insert("mcp-session-id", s);
    }
    resp
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("corvid-{n:x}")
}
