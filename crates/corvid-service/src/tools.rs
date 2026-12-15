//! Corvid's built-in tools for AI agents: traffic queries, sending requests, intercept
//! control, findings, codecs and the local traffic model. Served over MCP by `corvid-api`
//! and called directly by the desktop assistant's agent mode.

use std::sync::Arc;

use corvid_core::http;
use corvid_store::{FindingArgs, NewFinding, PageArgs};
use serde_json::{json, Value};

use crate::ai::AiConfig;
use crate::intel::{self, EndpointKey};
use crate::model::{Connection, ReplaySettings};
use crate::{scope, Scope, Service};

pub const MAX_TEXT: usize = 24 * 1024;

pub const INSTRUCTIONS: &str = "Corvid is an intercepting HTTP(S) proxy. Captured traffic is searchable with HTTPQL \
(e.g. req.host.cont:\"api\" AND resp.code.gte:400; fields req.method/host/port/path/query/ext/raw/len/tls, \
resp.code/raw/len/roundtrip; operators eq ne gt gte lt lte cont ncont like nlike regex nregex; strings quoted). \
Start with list_requests or traffic_overview, inspect with get_request, and use the traffic-model tools \
(predict_endpoints, risky_requests, find_anomalies, similar_requests, predict_params, next_requests) to decide what to test. \
send_request, resend_request, replay_send, automate_start and workflow_run_active put real traffic on the wire and are \
refused for targets outside the project's scopes: only target hosts the user is authorised to test. Other tools: \
sitemap_tree, scopes_list, replay_sessions_list, automate_create/automate_results, tamper_rules_list/tamper_rule_test, \
oob_payload/oob_interactions (out-of-band callbacks), workflows_list/workflow_run_convert, ws_streams/ws_messages, diff_responses.";

/// Scopes created by an AI tool get this name prefix and do not widen the AI's own
/// scope until the operator renames them (or lists them in the AI config's scope ids).
pub const AI_SCOPE_PREFIX: &str = "[AI] ";

/// The scopes that bound AI-sent traffic: the configured ids, else every operator scope.
pub async fn active_scopes(svc: &Service, cfg: &AiConfig) -> crate::Result<Vec<Scope>> {
    let all = svc.scopes().await?;
    Ok(all
        .into_iter()
        .filter(|s| {
            if cfg.scope_ids.is_empty() {
                !s.name.starts_with(AI_SCOPE_PREFIX)
            } else {
                cfg.scope_ids.contains(&s.id)
            }
        })
        .map(|s| s.data)
        .collect())
}

/// Refuse a target outside the active scopes (no scopes = no restriction), unless the
/// AI config explicitly allows out-of-scope traffic.
pub async fn scope_guard(svc: &Service, host: &str, path: &str) -> Result<(), String> {
    let cfg = svc.ai_config().await.map_err(e)?;
    if cfg.allow_out_of_scope {
        return Ok(());
    }
    let scopes = active_scopes(svc, &cfg).await.map_err(e)?;
    check_scope(&cfg, &scopes, host, path)
}

/// The scope decision for `host`/`path` given the resolved active scopes.
fn check_scope(cfg: &AiConfig, scopes: &[Scope], host: &str, path: &str) -> Result<(), String> {
    if cfg.allow_out_of_scope {
        return Ok(());
    }
    if scopes.is_empty() {
        if !cfg.scope_ids.is_empty() {
            // Configured scopes were deleted: refuse rather than fall back to "no restriction".
            return Err(format!(
                "blocked: {host}{path} was not sent because the AI scope refers to scopes that no longer exist. \
                 The operator can pick existing scopes in the AI settings."
            ));
        }
        return Ok(());
    }
    if scopes.iter().any(|s| scope::matches(s, host, path)) {
        return Ok(());
    }
    let names: Vec<&str> = scopes.iter().map(|s| s.name.as_str()).collect();
    Err(format!(
        "blocked: {host}{path} is outside the active scope ({}). Corvid does not send AI or MCP traffic out of scope; \
         the operator can add the target to a scope or enable \"allow out-of-scope\" in the AI settings.",
        names.join(", ")
    ))
}

/// Path (without query) of a raw request's target, for scope matching.
pub fn request_path(raw: &[u8]) -> String {
    let target = http::parse_head(raw)
        .map(|h| h.start[1].clone())
        .unwrap_or_default();
    let target = match target.split_once("://") {
        Some((_, rest)) => rest
            .find('/')
            .map(|i| rest[i..].to_string())
            .unwrap_or_else(|| "/".into()),
        None => target,
    };
    let path = target.split(['?', '#']).next().unwrap_or("").to_string();
    if path.starts_with('/') {
        path
    } else {
        format!("/{path}")
    }
}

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
    let limit =
        |d: i64, max: i64| json!({ "type": "integer", "minimum": 1, "maximum": max, "default": d });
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
            "Endpoints whose captured requests are candidates for a bug class (idor ssrf redirect file injection auth upload admin graphql jwt reflected), one entry per endpoint, best first.",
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
        // ---- automate ----
        tool(
            "automate_create",
            "Create automate session",
            "Create a fuzzing session: a raw request template with §payload§ markers and one payload list per marker (sniper uses the first list for every marker). Does not send anything; run it with automate_start.",
            obj(
                json!({
                    "name": { "type": "string" },
                    "host": { "type": "string" },
                    "port": { "type": "integer" },
                    "tls": { "type": "boolean", "default": true },
                    "raw": { "type": "string", "description": "Request template with §markers§ around payload positions" },
                    "payloads": { "type": "array", "items": { "type": "array", "items": { "type": "string" } }, "description": "One list of payloads per position (or a single list)" },
                    "mode": { "type": "string", "enum": ["sniper", "battering_ram", "pitchfork", "cluster_bomb"], "default": "sniper" },
                    "concurrency": { "type": "integer", "minimum": 1, "maximum": 32, "default": 5 },
                    "delay_ms": { "type": "integer", "minimum": 0, "default": 0 },
                    "grep": { "type": "string", "description": "Regex flagging interesting responses" },
                    "extract": { "type": "string", "description": "Regex whose first match is reported per response" }
                }),
                &["host", "raw", "payloads"],
            ),
            false,
        ),
        tool("automate_start", "Start automate session", "Run an automate session (sends every planned request to its target).", obj(json!({ "session_id": { "type": "integer" } }), &["session_id"]), false),
        tool(
            "automate_results",
            "Automate results",
            "Progress and per-request results of an automate session: payloads, status, length, time, grep/extract hits.",
            obj(json!({ "session_id": { "type": "integer" }, "limit": limit(100, 1000), "only_flagged": { "type": "boolean", "default": false } }), &["session_id"]),
            true,
        ),
        // ---- replay ----
        tool("replay_sessions_list", "List replay sessions", "Replay sessions with the target and first line of their active request.", obj(json!({}), &[]), true),
        tool(
            "replay_send",
            "Send replay session",
            "Send a replay session's current request (optionally replacing its raw request first) and return the response. Creates a new entry in the session.",
            obj(json!({ "session_id": { "type": "integer" }, "raw": { "type": "string" }, "max_bytes": limit(8192, 262144) }), &["session_id"]),
            false,
        ),
        // ---- sitemap / scopes ----
        tool(
            "sitemap_tree",
            "Sitemap",
            "The host → directory → request tree. Without parent_id: the hosts; with it: that entry's children.",
            obj(json!({ "parent_id": { "type": "string" }, "scope_id": { "type": "integer" } }), &[]),
            true,
        ),
        tool("scopes_list", "List scopes", "The project's scopes (allow/deny globs) and which ones bound AI traffic.", obj(json!({}), &[]), true),
        tool(
            "scope_create",
            "Create scope",
            "Create a scope. It is named with an \"[AI] \" prefix and does not widen what AI tools may reach until the operator renames it.",
            obj(json!({ "name": { "type": "string" }, "allowlist": { "type": "array", "items": { "type": "string" } }, "denylist": { "type": "array", "items": { "type": "string" } } }), &["name", "allowlist"]),
            false,
        ),
        // ---- tamper (match & replace) ----
        tool("tamper_rules_list", "List match & replace rules", "Match & replace rules by collection.", obj(json!({}), &[]), true),
        tool(
            "tamper_rule_test",
            "Test match & replace rule",
            "Apply a rule to a raw message without saving it. section: RequestHeader, RequestBody, RequestPath, RequestQuery, RequestMethod, RequestFirstLine, RequestAll, ResponseBody, ResponseHeader, ResponseStatusCode, ResponseFirstLine, ResponseAll, ... operation (JSON): {\"Raw\":{\"matcher\":{\"Regex\":\"x\"}|{\"Value\":\"x\"}|\"Full\",\"replacer\":{\"Term\":\"y\"}}}, {\"Update\":{\"name\":\"H\",\"replacer\":{\"Term\":\"v\"}}}, {\"Add\":{...}}, {\"Remove\":{\"name\":\"H\"}}.",
            obj(json!({ "raw": { "type": "string" }, "section": { "type": "string" }, "operation": { "type": "object" } }), &["raw", "section", "operation"]),
            true,
        ),
        tool(
            "tamper_rule_create",
            "Create match & replace rule",
            "Save a match & replace rule (same section/operation format as tamper_rule_test). Created disabled unless enabled is true.",
            obj(
                json!({
                    "name": { "type": "string" },
                    "section": { "type": "string" },
                    "operation": { "type": "object" },
                    "condition": { "type": "string", "description": "HTTPQL condition" },
                    "collection_id": { "type": "integer" },
                    "enabled": { "type": "boolean", "default": false }
                }),
                &["name", "section", "operation"],
            ),
            false,
        ),
        // ---- OOB ----
        tool("oob_payload", "New OOB payload", "A fresh out-of-band hostname (DNS/HTTP callbacks to it are recorded); needs an OOB domain configured.", obj(json!({}), &[]), true),
        tool(
            "oob_interactions",
            "OOB interactions",
            "Recorded out-of-band DNS/HTTP interactions, optionally for one payload id (correlation).",
            obj(json!({ "correlation": { "type": "string" }, "limit": limit(50, 500) }), &[]),
            true,
        ),
        // ---- workflows ----
        tool("workflows_list", "List workflows", "Convert, passive and active workflows with their steps.", obj(json!({}), &[]), true),
        tool(
            "workflow_run_convert",
            "Run convert workflow",
            "Run a convert workflow over some input text and return the output.",
            obj(json!({ "id": { "type": "integer" }, "input": { "type": "string" } }), &["id", "input"]),
            true,
        ),
        tool(
            "workflow_run_active",
            "Run active workflow",
            "Run an active workflow against a captured request (it may send traffic) and return its report.",
            obj(json!({ "id": { "type": "integer" }, "request_id": id }), &["id", "request_id"]),
            false,
        ),
        // ---- WebSocket ----
        tool("ws_streams", "WebSocket streams", "Captured WebSocket streams, newest first.", obj(json!({ "limit": limit(50, 500) }), &[]), true),
        tool(
            "ws_messages",
            "WebSocket messages",
            "Messages of a WebSocket stream with their payloads (text, or a note for binary).",
            obj(json!({ "stream_id": { "type": "integer" }, "limit": limit(50, 500), "max_bytes": limit(2048, 65536) }), &["stream_id"]),
            true,
        ),
        // ---- diff ----
        tool(
            "diff_responses",
            "Diff responses",
            "Compare the responses of two captured requests: status, length, headers and a line diff of the bodies.",
            obj(json!({ "a": id, "b": id, "max_lines": limit(200, 2000) }), &["a", "b"]),
            true,
        ),
    ]
}

// ---------------------------------------------------------------------------
// Tool implementations
// ---------------------------------------------------------------------------

pub type ToolResult = Result<Value, String>;

pub(crate) fn arg_str<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str)
}
pub(crate) fn arg_i64(a: &Value, k: &str) -> Option<i64> {
    a.get(k).and_then(Value::as_i64)
}
pub(crate) fn arg_bool(a: &Value, k: &str) -> Option<bool> {
    a.get(k).and_then(Value::as_bool)
}
pub(crate) fn need_i64(a: &Value, k: &str) -> Result<i64, String> {
    arg_i64(a, k).ok_or_else(|| format!("missing integer argument `{k}`"))
}
pub(crate) fn need_str<'a>(a: &'a Value, k: &str) -> Result<&'a str, String> {
    arg_str(a, k).ok_or_else(|| format!("missing string argument `{k}`"))
}
pub(crate) fn limit(a: &Value, d: i64, max: i64) -> i64 {
    arg_i64(a, "limit").unwrap_or(d).clamp(1, max)
}
pub(crate) fn e<E: std::fmt::Display>(err: E) -> String {
    err.to_string()
}

/// A raw HTTP message as text for a model: head kept, body decoded and clipped
/// (JSON shortened structurally, binary summarised).
pub(crate) fn text(raw: &[u8], max: usize) -> Value {
    json!(crate::ai_context::clip_http(raw, max))
}

pub(crate) fn row_json(r: &corvid_store::RequestRow) -> Value {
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

async fn send(
    svc: &Service,
    conn: Connection,
    raw: Vec<u8>,
    update_cl: bool,
    max: usize,
) -> ToolResult {
    scope_guard(svc, &conn.host, &request_path(&raw)).await?;
    let settings = ReplaySettings {
        update_content_length: update_cl,
        ..Default::default()
    };
    let sent = svc
        .send_raw(&conn, raw, corvid_core::Source::Replay, &settings)
        .await
        .map_err(e)?;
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

pub async fn call_tool(svc: &Arc<Service>, name: &str, a: &Value) -> ToolResult {
    if let Some(r) = crate::tools_ext::call(svc, name, a).await {
        return r;
    }
    match name {
        "traffic_overview" => {
            let snap = snapshot(svc, a).await?;
            let n = limit(a, 20, 200) as usize;
            let eps: Vec<Value> = snap
                .model
                .endpoints(None)
                .into_iter()
                .take(n)
                .map(|(k, c)| json!({ "endpoint": endpoint_json(&k), "count": c }))
                .collect();
            Ok(json!({
                "requests_analyzed": snap.samples.len(),
                "hosts": snap.model.hosts().into_iter().map(|(h, c)| json!({ "host": h, "count": c })).collect::<Vec<_>>(),
                "top_endpoints": eps,
            }))
        }
        "list_requests" => {
            let p = svc.project().await.map_err(e)?;
            let presets = svc.presets().await.map_err(e)?;
            let args = PageArgs {
                last: Some(limit(a, 50, 500)),
                filter: arg_str(a, "filter")
                    .filter(|f| !f.trim().is_empty())
                    .map(str::to_string),
                ..Default::default()
            };
            let page = p.requests(&args, &presets).await.map_err(e)?;
            let mut rows: Vec<Value> = page.items.iter().map(|(_, r)| row_json(r)).collect();
            rows.reverse();
            Ok(json!({ "total_matching": page.count, "requests": rows }))
        }
        "get_request" => {
            let id = need_i64(a, "id")?;
            let max = arg_i64(a, "max_bytes").unwrap_or(8192).clamp(256, 262_144) as usize;
            let p = svc.project().await.map_err(e)?;
            let r = p
                .request(id)
                .await
                .map_err(e)?
                .ok_or_else(|| format!("no request {id}"))?;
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
            let port = arg_i64(a, "port")
                .map(|p| p as u16)
                .unwrap_or(if tls { 443 } else { 80 });
            let raw = http::from_editor(need_str(a, "raw")?);
            let max = arg_i64(a, "max_bytes").unwrap_or(8192).clamp(256, 262_144) as usize;
            send(
                svc,
                Connection {
                    host,
                    port,
                    is_tls: tls,
                    sni: None,
                },
                raw,
                arg_bool(a, "update_content_length").unwrap_or(true),
                max,
            )
            .await
        }
        "resend_request" => {
            let id = need_i64(a, "id")?;
            let max = arg_i64(a, "max_bytes").unwrap_or(8192).clamp(256, 262_144) as usize;
            let p = svc.project().await.map_err(e)?;
            let r = p
                .request(id)
                .await
                .map_err(e)?
                .ok_or_else(|| format!("no request {id}"))?;
            let raw = match arg_str(a, "raw") {
                Some(s) => http::from_editor(s),
                None => p.raw(r.raw_id).await.map_err(e)?,
            };
            send(
                svc,
                Connection {
                    host: r.host,
                    port: r.port as u16,
                    is_tls: r.is_tls,
                    sni: None,
                },
                raw,
                true,
                max,
            )
            .await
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
            if ok {
                Ok(json!({ "forwarded": id }))
            } else {
                Err(format!("no held message {id}"))
            }
        }
        "intercept_drop" => {
            let id = need_i64(a, "id")? as u64;
            if svc.drop_intercept(id) {
                Ok(json!({ "dropped": id }))
            } else {
                Err(format!("no held message {id}"))
            }
        }
        "list_findings" => {
            let p = svc.project().await.map_err(e)?;
            let args = FindingArgs {
                first: Some(limit(a, 50, 500)),
                reporter: arg_str(a, "reporter").map(str::to_string),
                descending: true,
                ..Default::default()
            };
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
            use crate::decoder;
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
            Ok(
                json!({ "predictions": snap.model.predict_endpoints(arg_str(a, "host"), limit(a, 30, 300) as usize) }),
            )
        }
        "risky_requests" => {
            let snap = snapshot(svc, a).await?;
            let kinds: Vec<String> = a
                .get("kinds")
                .and_then(Value::as_array)
                .map(|v| {
                    v.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let n = limit(a, 50, 500) as usize;
            let out: Vec<Value> = snap
                .model
                .risky(&snap.samples, usize::MAX)
                .into_iter()
                .filter(|r| {
                    kinds.is_empty() || r.tags.iter().any(|t| kinds.iter().any(|k| k == t.kind))
                })
                .take(n)
                .map(|r| json!(r))
                .collect();
            Ok(
                json!({ "requests": out, "note": "one entry per endpoint and tag set; `similar` counts the other requests it stands for" }),
            )
        }
        "find_anomalies" => {
            let snap = snapshot(svc, a).await?;
            Ok(
                json!({ "anomalies": snap.model.anomalies(&snap.samples, limit(a, 30, 300) as usize) }),
            )
        }
        "similar_requests" | "predict_params" | "next_requests" => {
            let id = need_i64(a, "id")?;
            let snap = snapshot(svc, &json!({})).await?;
            let key = snap
                .model
                .endpoint_of(id)
                .cloned()
                .ok_or_else(|| format!("request {id} is not among the analysed requests"))?;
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
                "predict_params" => {
                    json!({ "endpoint": endpoint_json(&key), "params": snap.model.predict_params(&key, limit(a, 25, 200) as usize) })
                }
                _ => {
                    json!({ "endpoint": endpoint_json(&key), "next": snap.model.next_requests(&key, limit(a, 10, 100) as usize) })
                }
            })
        }
        other => Err(format!("unknown tool `{other}`")),
    }
}

// ---------------------------------------------------------------------------
// JSON-RPC
// ---------------------------------------------------------------------------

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

    #[test]
    fn scope_check_refuses_when_configured_scopes_are_gone() {
        let scope = Scope {
            name: "app".into(),
            allowlist: vec!["app.example.com".into()],
            denylist: vec![],
        };
        let mut cfg = AiConfig::default();
        // No scopes at all and none configured: no restriction.
        assert!(check_scope(&cfg, &[], "x.test", "/").is_ok());
        // Configured ids that no longer exist: refused.
        cfg.scope_ids = vec![42];
        let err = check_scope(&cfg, &[], "x.test", "/").unwrap_err();
        assert!(err.contains("no longer exist"));
        // Existing configured scope: matched normally.
        let scopes = [scope];
        assert!(check_scope(&cfg, &scopes, "app.example.com", "/").is_ok());
        assert!(check_scope(&cfg, &scopes, "other.test", "/").is_err());
        // Out-of-scope allowed overrides everything.
        cfg.allow_out_of_scope = true;
        assert!(check_scope(&cfg, &[], "x.test", "/").is_ok());
    }
}
