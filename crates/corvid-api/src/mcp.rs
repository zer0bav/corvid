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
use corvid_core::http;
use corvid_service::intel::{self, EndpointKey};
use corvid_service::model::{Connection, ReplaySettings};
use corvid_service::Service;
use corvid_store::{FindingArgs, NewFinding, PageArgs};
use serde_json::{json, Value};

use crate::state::ApiState;

/// Protocol revisions this server speaks, newest first.
const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_TEXT: usize = 24 * 1024;

const INSTRUCTIONS: &str = "Corvid is an intercepting HTTP(S) proxy. Captured traffic is searchable with HTTPQL \
(e.g. req.host.cont:\"api\" AND resp.code.gte:400; fields req.method/host/port/path/query/ext/raw/len/tls, \
resp.code/raw/len/roundtrip; operators eq ne gt gte lt lte cont ncont like nlike regex nregex; strings quoted). \
Start with list_requests or traffic_overview, inspect with get_request, and use the traffic-model tools \
(predict_endpoints, risky_requests, find_anomalies, similar_requests, predict_params, next_requests) to decide what to test. \
send_request and resend_request put real traffic on the wire: only target hosts the user is authorised to test.";

fn tool(name: &str, title: &str, description: &str, schema: Value, read_only: bool) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": schema,
        "annotations": { "title": title, "readOnlyHint": read_only, "destructiveHint": false, "openWorldHint": !read_only }
    })
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub fn tools() -> Vec<Value> {
    let filter = json!({ "type": "string", "description": "HTTPQL filter, e.g. req.host.eq:\"example.com\" AND resp.code.gte:400" });
    let limit = |d: i64, max: i64| json!({ "type": "integer", "minimum": 1, "maximum": max, "default": d });
    let id = json!({ "type": "integer", "description": "Request id" });
    vec![
        tool("traffic_overview", "Traffic overview", "Hosts seen, request counts and the most frequent endpoints (templated paths).", obj(json!({ "filter": filter, "limit": limit(20, 200) }), &[]), true),
        tool(
            "list_requests",
            "List requests",
            "Newest captured requests matching an HTTPQL filter, with status, size and timing.",
            obj(json!({ "filter": filter, "limit": limit(50, 500) }), &[]),
            true,
        ),
        tool(
            "get_request",
            "Get request",
            "Raw request and response of one captured request, plus the tags the traffic model gives it.",
            obj(json!({ "id": id, "max_bytes": limit(8192, 262144) }), &["id"]),
            true,
        ),
        tool(
            "send_request",
            "Send request",
            "Send a raw HTTP/1.1 request to host:port and return the response. It is stored in history (source Replay).",
            obj(
                json!({
                    "host": { "type": "string" },
                    "port": { "type": "integer", "description": "Defaults to 443 with tls, else 80" },
                    "tls": { "type": "boolean", "default": true },
                    "raw": { "type": "string", "description": "Full request: request line, headers, blank line, body. \\n line endings are accepted." },
                    "update_content_length": { "type": "boolean", "default": true },
                    "max_bytes": limit(8192, 262144)
                }),
                &["host", "raw"],
            ),
            false,
        ),
        tool(
            "resend_request",
            "Resend request",
            "Resend a captured request to its original target, optionally with a modified raw request.",
            obj(json!({ "id": id, "raw": { "type": "string", "description": "Replacement raw request" }, "max_bytes": limit(8192, 262144) }), &["id"]),
            false,
        ),
        tool("intercept_status", "Intercept status", "Whether intercept is on and the messages currently held.", obj(json!({}), &[]), true),
        tool("intercept_set", "Toggle intercept", "Turn intercept on or off.", obj(json!({ "running": { "type": "boolean" } }), &["running"]), false),
        tool(
            "intercept_forward",
            "Forward held message",
            "Forward a held message, optionally replacing it.",
            obj(json!({ "id": { "type": "integer" }, "raw": { "type": "string" } }), &["id"]),
            false,
        ),
        tool("intercept_drop", "Drop held message", "Drop a held message.", obj(json!({ "id": { "type": "integer" } }), &["id"]), false),
        tool("list_findings", "List findings", "Findings reported so far, newest first.", obj(json!({ "limit": limit(50, 500), "reporter": { "type": "string" } }), &[]), true),
        tool(
            "create_finding",
            "Create finding",
            "Record a finding against a request.",
            obj(json!({ "request_id": id, "title": { "type": "string" }, "description": { "type": "string" } }), &["request_id", "title"]),
            false,
        ),
        tool(
            "transform",
            "Encode / decode / hash",
            "Run a codec over text: base64 base64url url urlall html hex unicode gzip jwt (decode only) md5 sha1 sha256 sha512 (encode = hash).",
            obj(
                json!({ "codec": { "type": "string" }, "direction": { "type": "string", "enum": ["encode", "decode"] }, "input": { "type": "string" } }),
                &["codec", "direction", "input"],
            ),
            true,
        ),
        tool(
            "predict_endpoints",
            "Predict endpoints",
            "Unseen endpoints the observed traffic implies: sub-resources of sibling resources, other API versions, missing REST verbs, high-value names, well-known documents. Ranked, with reasons.",
            obj(json!({ "host": { "type": "string" }, "filter": filter, "limit": limit(30, 300) }), &[]),
            true,
        ),
        tool(
            "risky_requests",
            "Risky requests",
            "Captured requests tagged as candidates for a bug class: idor ssrf redirect file injection auth upload admin graphql jwt reflected.",
            obj(json!({ "kinds": { "type": "array", "items": { "type": "string" } }, "filter": filter, "limit": limit(50, 500) }), &[]),
            true,
        ),
        tool(
            "find_anomalies",
            "Find anomalies",
            "Responses that deviate from what their endpoint usually returns (status, size, time, server errors).",
            obj(json!({ "filter": filter, "limit": limit(30, 300) }), &[]),
            true,
        ),
        tool("similar_requests", "Similar requests", "Requests structurally similar to one request.", obj(json!({ "id": id, "limit": limit(10, 100) }), &["id"]), true),
        tool(
            "predict_params",
            "Predict parameters",
            "Parameters the request's endpoint probably accepts but was not seen with.",
            obj(json!({ "id": id, "limit": limit(25, 200) }), &["id"]),
            true,
        ),
        tool("next_requests", "Next requests", "What usually follows this request's endpoint in the observed flow.", obj(json!({ "id": id, "limit": limit(10, 100) }), &["id"]), true),
    ]
}

// ---------------------------------------------------------------------------
// Tool implementations
// ---------------------------------------------------------------------------

type ToolResult = Result<Value, String>;

fn arg_str<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str)
}
fn arg_i64(a: &Value, k: &str) -> Option<i64> {
    a.get(k).and_then(Value::as_i64)
}
fn arg_bool(a: &Value, k: &str) -> Option<bool> {
    a.get(k).and_then(Value::as_bool)
}
fn need_i64(a: &Value, k: &str) -> Result<i64, String> {
    arg_i64(a, k).ok_or_else(|| format!("missing integer argument `{k}`"))
}
fn need_str<'a>(a: &'a Value, k: &str) -> Result<&'a str, String> {
    arg_str(a, k).ok_or_else(|| format!("missing string argument `{k}`"))
}
fn limit(a: &Value, d: i64, max: i64) -> i64 {
    arg_i64(a, "limit").unwrap_or(d).clamp(1, max)
}
fn e<E: std::fmt::Display>(err: E) -> String {
    err.to_string()
}

fn text(raw: &[u8], max: usize) -> Value {
    let s = String::from_utf8_lossy(&raw[..raw.len().min(max)]).into_owned();
    if raw.len() > max {
        json!(format!("{s}\n…[{} more bytes truncated]", raw.len() - max))
    } else {
        json!(s)
    }
}

fn row_json(r: &corvid_store::RequestRow) -> Value {
    json!({
        "id": r.id,
        "method": r.method,
        "host": r.host,
        "port": r.port,
        "tls": r.is_tls,
        "path": r.path,
        "query": r.query,
        "source": r.source,
        "created_at": r.created_at,
        "status": r.response.as_ref().map(|x| x.status_code),
        "response_length": r.response.as_ref().map(|x| x.length),
        "roundtrip_ms": r.response.as_ref().map(|x| x.roundtrip_time),
    })
}

async fn send(svc: &Service, conn: Connection, raw: Vec<u8>, update_cl: bool, max: usize) -> ToolResult {
    let settings = ReplaySettings { update_content_length: update_cl, ..Default::default() };
    let sent = svc.send_raw(&conn, raw, corvid_core::Source::Replay, &settings).await.map_err(e)?;
    Ok(json!({
        "request_id": sent.request_id,
        "status": sent.status,
        "roundtrip_ms": sent.roundtrip_ms,
        "error": sent.error,
        "response": sent.response.as_deref().map(|r| text(r, max)),
    }))
}

async fn snapshot(svc: &Service, a: &Value) -> Result<intel::Snapshot, String> {
    svc.intel(arg_str(a, "filter"), None).await.map_err(e)
}

fn endpoint_json(k: &EndpointKey) -> Value {
    json!({ "method": k.method, "host": k.host, "template": k.template })
}

pub async fn call_tool(st: &ApiState, name: &str, a: &Value) -> ToolResult {
    let svc = &st.service;
    match name {
        "traffic_overview" => {
            let snap = snapshot(svc, a).await?;
            let n = limit(a, 20, 200) as usize;
            let eps: Vec<Value> = snap.model.endpoints(None).into_iter().take(n).map(|(k, c)| json!({ "endpoint": endpoint_json(&k), "count": c })).collect();
            Ok(json!({
                "requests_analyzed": snap.samples.len(),
                "hosts": snap.model.hosts().into_iter().map(|(h, c)| json!({ "host": h, "count": c })).collect::<Vec<_>>(),
                "top_endpoints": eps,
            }))
        }
        "list_requests" => {
            let p = svc.project().await.map_err(e)?;
            let presets = svc.presets().await.map_err(e)?;
            let args = PageArgs { last: Some(limit(a, 50, 500)), filter: arg_str(a, "filter").filter(|f| !f.trim().is_empty()).map(str::to_string), ..Default::default() };
            let page = p.requests(&args, &presets).await.map_err(e)?;
            let mut rows: Vec<Value> = page.items.iter().map(|(_, r)| row_json(r)).collect();
            rows.reverse();
            Ok(json!({ "total_matching": page.count, "requests": rows }))
        }
        "get_request" => {
            let id = need_i64(a, "id")?;
            let max = arg_i64(a, "max_bytes").unwrap_or(8192).clamp(256, 262_144) as usize;
            let p = svc.project().await.map_err(e)?;
            let r = p.request(id).await.map_err(e)?.ok_or_else(|| format!("no request {id}"))?;
            let req = p.raw(r.raw_id).await.map_err(e)?;
            let resp = match &r.response {
                Some(x) => Some(p.raw(x.raw_id).await.map_err(e)?),
                None => None,
            };
            let sample = intel::Sample {
                id,
                host: r.host.clone(),
                method: r.method.clone(),
                path: r.path.clone(),
                query: r.query.clone(),
                request: req.clone(),
                status: r.response.as_ref().map(|x| x.status_code as u16),
                response_length: r.response.as_ref().map(|x| x.length),
                roundtrip_ms: r.response.as_ref().map(|x| x.roundtrip_time),
                response_body: resp.as_deref().map(http::decoded_body).unwrap_or_default(),
            };
            Ok(json!({
                "request": row_json(&r),
                "url": http::parse_head(&req).map(|h| http::url_of(&h, &r.host, r.port as u16, r.is_tls)),
                "raw_request": text(&req, max),
                "raw_response": resp.as_deref().map(|x| text(x, max)),
                "tags": intel::classify(&sample),
                "params": intel::params(&sample),
            }))
        }
        "send_request" => {
            let host = need_str(a, "host")?.to_string();
            let tls = arg_bool(a, "tls").unwrap_or(true);
            let port = arg_i64(a, "port").map(|p| p as u16).unwrap_or(if tls { 443 } else { 80 });
            let raw = http::from_editor(need_str(a, "raw")?);
            let max = arg_i64(a, "max_bytes").unwrap_or(8192).clamp(256, 262_144) as usize;
            send(svc, Connection { host, port, is_tls: tls, sni: None }, raw, arg_bool(a, "update_content_length").unwrap_or(true), max).await
        }
        "resend_request" => {
            let id = need_i64(a, "id")?;
            let max = arg_i64(a, "max_bytes").unwrap_or(8192).clamp(256, 262_144) as usize;
            let p = svc.project().await.map_err(e)?;
            let r = p.request(id).await.map_err(e)?.ok_or_else(|| format!("no request {id}"))?;
            let raw = match arg_str(a, "raw") {
                Some(s) => http::from_editor(s),
                None => p.raw(r.raw_id).await.map_err(e)?,
            };
            send(svc, Connection { host: r.host, port: r.port as u16, is_tls: r.is_tls, sni: None }, raw, true, max).await
        }
        "intercept_status" => {
            let held: Vec<Value> = svc
                .intercept
                .list()
                .into_iter()
                .map(|p| {
                    let first = p.raw.split(|b| *b == b'\n').next().map(|l| String::from_utf8_lossy(l).trim().to_string()).unwrap_or_default();
                    json!({ "id": p.id, "kind": format!("{:?}", p.kind).to_lowercase(), "host": p.target.host, "port": p.target.port, "tls": p.target.tls, "first_line": first, "request_id": p.request_id })
                })
                .collect();
            Ok(json!({ "running": svc.intercept_running().await.map_err(e)?, "held": held }))
        }
        "intercept_set" => {
            let on = arg_bool(a, "running").ok_or("missing boolean argument `running`")?;
            svc.set_intercept_running(on).await.map_err(e)?;
            Ok(json!({ "running": on }))
        }
        "intercept_forward" => {
            let id = need_i64(a, "id")? as u64;
            let ok = svc.forward_intercept(id, arg_str(a, "raw").map(http::from_editor), true);
            if ok { Ok(json!({ "forwarded": id })) } else { Err(format!("no held message {id}")) }
        }
        "intercept_drop" => {
            let id = need_i64(a, "id")? as u64;
            if svc.drop_intercept(id) { Ok(json!({ "dropped": id })) } else { Err(format!("no held message {id}")) }
        }
        "list_findings" => {
            let p = svc.project().await.map_err(e)?;
            let args = FindingArgs { first: Some(limit(a, 50, 500)), reporter: arg_str(a, "reporter").map(str::to_string), descending: true, ..Default::default() };
            let page = p.findings(&args).await.map_err(e)?;
            let rows: Vec<Value> = page
                .items
                .iter()
                .map(|(_, f)| json!({ "id": f.id, "request_id": f.request_id, "title": f.title, "description": f.description, "reporter": f.reporter, "host": f.host, "path": f.path, "created_at": f.created_at }))
                .collect();
            Ok(json!({ "total": page.count, "findings": rows }))
        }
        "create_finding" => {
            let f = NewFinding {
                request_id: need_i64(a, "request_id")?,
                title: need_str(a, "title")?.to_string(),
                description: arg_str(a, "description").map(str::to_string),
                reporter: "mcp".into(),
                dedupe_key: None,
            };
            let row = svc.create_finding(f).await.map_err(e)?;
            Ok(json!({ "created": row.is_some() }))
        }
        "transform" => {
            use corvid_service::decoder;
            let codec = decoder::Codec::from_slug(need_str(a, "codec")?).ok_or("unknown codec")?;
            let input = need_str(a, "input")?.as_bytes();
            let out = match need_str(a, "direction")? {
                "encode" => decoder::encode(codec, input),
                "decode" => decoder::decode(codec, input),
                d => return Err(format!("direction must be encode or decode, not {d}")),
            }?;
            Ok(json!({ "output": String::from_utf8_lossy(&out) }))
        }
        "predict_endpoints" => {
            let snap = snapshot(svc, a).await?;
            Ok(json!({ "predictions": snap.model.predict_endpoints(arg_str(a, "host"), limit(a, 30, 300) as usize) }))
        }
        "risky_requests" => {
            let snap = snapshot(svc, a).await?;
            let kinds: Vec<String> = a.get("kinds").and_then(Value::as_array).map(|v| v.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
            let n = limit(a, 50, 500) as usize;
            let mut out = Vec::new();
            for s in snap.samples.iter().rev() {
                let tags: Vec<intel::Tag> = intel::classify(s)
                    .into_iter()
                    .filter(|t| !matches!(t.kind, "static" | "api") && (kinds.is_empty() || kinds.iter().any(|k| k == t.kind)))
                    .collect();
                if !tags.is_empty() {
                    out.push(json!({ "id": s.id, "method": s.method, "host": s.host, "path": s.path, "status": s.status, "tags": tags }));
                    if out.len() >= n {
                        break;
                    }
                }
            }
            Ok(json!({ "requests": out }))
        }
        "find_anomalies" => {
            let snap = snapshot(svc, a).await?;
            Ok(json!({ "anomalies": snap.model.anomalies(&snap.samples, limit(a, 30, 300) as usize) }))
        }
        "similar_requests" | "predict_params" | "next_requests" => {
            let id = need_i64(a, "id")?;
            let snap = snapshot(svc, &json!({})).await?;
            let key = snap.model.endpoint_of(id).cloned().ok_or_else(|| format!("request {id} is not among the analysed requests"))?;
            Ok(match name {
                "similar_requests" => {
                    let sims: Vec<Value> = snap
                        .model
                        .similar(id, limit(a, 10, 100) as usize)
                        .into_iter()
                        .map(|x| {
                            let s = snap.sample(x.id);
                            json!({ "id": x.id, "score": x.score, "method": s.map(|s| &s.method), "host": s.map(|s| &s.host), "path": s.map(|s| &s.path), "status": s.and_then(|s| s.status) })
                        })
                        .collect();
                    json!({ "endpoint": endpoint_json(&key), "similar": sims })
                }
                "predict_params" => json!({ "endpoint": endpoint_json(&key), "params": snap.model.predict_params(&key, limit(a, 25, 200) as usize) }),
                _ => json!({ "endpoint": endpoint_json(&key), "next": snap.model.next_requests(&key, limit(a, 10, 100) as usize) }),
            })
        }
        other => Err(format!("unknown tool `{other}`")),
    }
}

// ---------------------------------------------------------------------------
// JSON-RPC
// ---------------------------------------------------------------------------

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
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(VERSIONS[0]);
            let version = if VERSIONS.contains(&asked) { asked } else { VERSIONS[0] };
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
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match call_tool(st, name, &args).await {
                Ok(v) => {
                    let mut s = serde_json::to_string_pretty(&v).unwrap_or_default();
                    if s.len() > MAX_TEXT * 8 {
                        s.truncate(MAX_TEXT * 8);
                        s.push_str("\n…[truncated]");
                    }
                    rpc_ok(id, json!({ "content": [{ "type": "text", "text": s }], "structuredContent": v, "isError": false }))
                }
                Err(err) => rpc_ok(id, json!({ "content": [{ "type": "text", "text": err }], "isError": true })),
            }
        }
        "resources/list" => rpc_ok(id, json!({ "resources": [] })),
        "prompts/list" => rpc_ok(id, json!({ "prompts": [] })),
        _ => rpc_error(id, -32601, &format!("method not found: {method}")),
    })
}

pub(crate) async fn http_post(st: Arc<ApiState>, authed: bool, headers: &HeaderMap, body: Bytes) -> Response {
    if !authed {
        let mut r = (StatusCode::UNAUTHORIZED, axum::Json(rpc_error(Value::Null, -32001, "missing or invalid bearer token"))).into_response();
        r.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return r;
    }
    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => return (StatusCode::BAD_REQUEST, axum::Json(rpc_error(Value::Null, -32700, &format!("parse error: {err}")))).into_response(),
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
            if out.is_empty() { None } else { Some(Value::Array(out)) }
        }
        m => handle(&st, m).await,
    };
    let mut resp = match reply {
        Some(v) => axum::Json(v).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    };
    let session = headers.get("mcp-session-id").cloned().or_else(|| is_init.then(|| HeaderValue::from_str(&uuid_like()).expect("ascii")));
    if let Some(s) = session {
        resp.headers_mut().insert("mcp-session-id", s);
    }
    resp
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("corvid-{n:x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_schemas_are_objects_with_unique_names() {
        let t = tools();
        let mut names: Vec<&str> = t.iter().map(|x| x["name"].as_str().unwrap()).collect();
        assert!(t.iter().all(|x| x["inputSchema"]["type"] == "object"));
        let n = names.len();
        names.sort();
        names.dedup();
        assert_eq!(n, names.len());
    }
}
