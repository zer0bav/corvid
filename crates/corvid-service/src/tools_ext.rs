//! Agent tools over automate, replay, sitemap, scopes, match & replace, OOB, workflows,
//! WebSocket history and response diffing. Declared in [`crate::tools::tools`].

use std::sync::Arc;

use corvid_store::PageArgs;
use serde_json::{json, Value};

use crate::automate::{AutomateConfig, Mode, PayloadSet};
use crate::sitemap::{Entry, EntryKind};
use crate::tools::{
    arg_bool, arg_i64, arg_str, e, limit, need_i64, need_str, request_path, scope_guard, text,
    ToolResult, AI_SCOPE_PREFIX,
};
use crate::{Connection, Operation, Scope, Section, Service, TamperRule};

/// Most requests an AI-created automate session may plan.
const MAX_AUTOMATE_REQUESTS: usize = 5000;

fn max_bytes(a: &Value, d: i64) -> usize {
    arg_i64(a, "max_bytes").unwrap_or(d).clamp(256, 262_144) as usize
}

fn string_list(a: &Value, k: &str) -> Vec<String> {
    a.get(k)
        .and_then(Value::as_array)
        .map(|v| {
            v.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_section(a: &Value) -> Result<Section, String> {
    let s = need_str(a, "section")?;
    serde_json::from_value(json!(s)).map_err(|_| {
        format!(
            "unknown section `{s}`; one of: {}",
            Section::ALL
                .iter()
                .map(|s| format!("{s:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

fn parse_operation(a: &Value) -> Result<Operation, String> {
    let op = a.get("operation").ok_or("missing argument `operation`")?;
    // Accept the operation as an object or as JSON text.
    let op = match op {
        Value::String(s) => {
            serde_json::from_str(s).map_err(|e| format!("operation is not JSON: {e}"))?
        }
        v => v.clone(),
    };
    serde_json::from_value(op).map_err(|e| format!("invalid operation: {e}. Example: {{\"Update\":{{\"name\":\"User-Agent\",\"replacer\":{{\"Term\":\"x\"}}}}}}"))
}

fn entry_json(x: &Entry) -> Value {
    json!({
        "id": x.id,
        "label": x.label,
        "kind": match x.kind { EntryKind::Domain => "domain", EntryKind::Directory => "directory", EntryKind::Request => "request" },
        "has_children": x.has_descendants,
        "host": x.host,
        "port": x.port,
        "tls": x.is_tls,
        "path": x.path,
        "request_id": x.request_id,
        "method": x.method,
        "status": x.status,
        "count": x.count,
    })
}

fn first_line(raw: &[u8]) -> String {
    raw.split(|b| *b == b'\n')
        .next()
        .map(|l| String::from_utf8_lossy(l).trim().to_string())
        .unwrap_or_default()
}

/// The stored response of a request, clipped.
async fn response_of(
    svc: &Service,
    request_id: i64,
    max: usize,
) -> Result<(Option<i64>, Option<Value>), String> {
    let p = svc.project().await.map_err(e)?;
    let Some(r) = p.request(request_id).await.map_err(e)? else {
        return Ok((None, None));
    };
    match &r.response {
        Some(x) => Ok((
            Some(x.status_code),
            Some(text(&p.raw(x.raw_id).await.map_err(e)?, max)),
        )),
        None => Ok((None, None)),
    }
}

/// Handle the tools of this module; `None` when `name` is not one of them.
pub(crate) async fn call(svc: &Arc<Service>, name: &str, a: &Value) -> Option<ToolResult> {
    Some(match name {
        "automate_create" => automate_create(svc, a).await,
        "automate_start" => automate_start(svc, a).await,
        "automate_results" => automate_results(svc, a),
        "replay_sessions_list" => replay_sessions_list(svc).await,
        "replay_send" => replay_send(svc, a).await,
        "sitemap_tree" => sitemap_tree(svc, a).await,
        "scopes_list" => scopes_list(svc).await,
        "scope_create" => scope_create(svc, a).await,
        "tamper_rules_list" => tamper_rules_list(svc).await,
        "tamper_rule_test" => tamper_rule_test(a),
        "tamper_rule_create" => tamper_rule_create(svc, a).await,
        "oob_payload" => svc.new_oob_payload().await.map(|p| json!({ "id": p.id, "payload": p.payload, "usage": "use the payload as a hostname (e.g. http://<payload>/ or nslookup <payload>), then check oob_interactions with correlation = id" })).map_err(e),
        "oob_interactions" => oob_interactions(svc, a).await,
        "workflows_list" => workflows_list(svc).await,
        "workflow_run_convert" => workflow_run_convert(svc, a).await,
        "workflow_run_active" => workflow_run_active(svc, a).await,
        "ws_streams" => ws_streams(svc, a).await,
        "ws_messages" => ws_messages(svc, a).await,
        "diff_responses" => diff_responses(svc, a).await,
        _ => return None,
    })
}

async fn automate_create(svc: &Service, a: &Value) -> ToolResult {
    let host = need_str(a, "host")?.to_string();
    let tls = arg_bool(a, "tls").unwrap_or(true);
    let port = arg_i64(a, "port")
        .map(|p| p as u16)
        .unwrap_or(if tls { 443 } else { 80 });
    let template = corvid_core::http::from_editor(need_str(a, "raw")?);
    scope_guard(svc, &host, &request_path(&template)).await?;
    let sets: Vec<PayloadSet> = match a.get("payloads") {
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => vec![PayloadSet::List(
            items
                .iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect(),
        )],
        Some(Value::Array(items)) => items
            .iter()
            .map(|set| {
                set.as_array()
                    .map(|v| {
                        PayloadSet::List(
                            v.iter()
                                .map(|x| {
                                    x.as_str()
                                        .map(str::to_string)
                                        .unwrap_or_else(|| x.to_string())
                                })
                                .collect(),
                        )
                    })
                    .ok_or("each payload set must be an array of strings")
            })
            .collect::<Result<_, _>>()?,
        _ => return Err("`payloads` must be an array of payload lists".into()),
    };
    let mode = match arg_str(a, "mode").unwrap_or("sniper") {
        "sniper" => Mode::Sniper,
        "battering_ram" => Mode::BatteringRam,
        "pitchfork" => Mode::Pitchfork,
        "cluster_bomb" => Mode::ClusterBomb,
        m => return Err(format!("unknown mode `{m}`")),
    };
    for (k, label) in [("grep", "grep"), ("extract", "extract")] {
        if let Some(r) = arg_str(a, k) {
            regex::bytes::Regex::new(r).map_err(|err| format!("invalid {label} regex: {err}"))?;
        }
    }
    let positions = crate::automate::position_count(&template);
    if positions == 0 {
        return Err("the template has no §payload§ markers".into());
    }
    let config = AutomateConfig {
        name: arg_str(a, "name").unwrap_or("AI automate").to_string(),
        connection: Connection {
            host,
            port,
            is_tls: tls,
            sni: None,
        },
        template,
        mode,
        payload_sets: sets,
        concurrency: arg_i64(a, "concurrency").unwrap_or(5).clamp(1, 32) as usize,
        delay_ms: arg_i64(a, "delay_ms").unwrap_or(0).max(0) as u64,
        retries: 0,
        extract: arg_str(a, "extract").map(str::to_string),
        grep: arg_str(a, "grep").map(str::to_string),
    };
    let planned = crate::automate::plan(&config).map_err(e)?.len();
    if planned > MAX_AUTOMATE_REQUESTS {
        return Err(format!(
            "{planned} requests planned; at most {MAX_AUTOMATE_REQUESTS} for an AI-created session"
        ));
    }
    let s = svc.create_automate_session(config).await.map_err(e)?;
    Ok(json!({ "session_id": s.id, "positions": positions, "planned_requests": planned }))
}

async fn automate_start(svc: &Arc<Service>, a: &Value) -> ToolResult {
    let id = need_i64(a, "session_id")?;
    let cfg = svc
        .automate_session(id)
        .await
        .map_err(e)?
        .ok_or_else(|| format!("no automate session {id}"))?
        .data;
    scope_guard(svc, &cfg.connection.host, &request_path(&cfg.template)).await?;
    let planned = crate::automate::plan(&cfg).map_err(e)?.len();
    let task = svc.start_automate(id).await.map_err(e)?;
    Ok(
        json!({ "task_id": task, "session_id": id, "planned_requests": planned, "note": "poll automate_results for progress" }),
    )
}

fn automate_results(svc: &Service, a: &Value) -> ToolResult {
    let id = need_i64(a, "session_id")?;
    let Some(r) = svc.automate.results(id) else {
        return Err(format!("automate session {id} has not been started"));
    };
    let flagged = arg_bool(a, "only_flagged").unwrap_or(false);
    let mut statuses = std::collections::BTreeMap::<String, usize>::new();
    for x in &r.entries {
        *statuses
            .entry(
                x.status
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "error".into()),
            )
            .or_default() += 1;
    }
    let rows: Vec<Value> = r
        .entries
        .iter()
        .filter(|x| !flagged || x.grep_match || x.extracted.is_some() || x.error.is_some())
        .take(limit(a, 100, 1000) as usize)
        .map(|x| json!({ "index": x.index, "payloads": x.payloads, "request_id": x.request_id, "status": x.status, "length": x.length, "roundtrip_ms": x.roundtrip_ms, "error": x.error, "extracted": x.extracted, "grep_match": x.grep_match }))
        .collect();
    Ok(
        json!({ "running": r.running, "done": r.done, "total": r.total, "status_counts": statuses, "results": rows }),
    )
}

async fn replay_sessions_list(svc: &Service) -> ToolResult {
    let mut out = Vec::new();
    for s in svc.replay_sessions().await.map_err(e)? {
        let active = match s.active_entry {
            Some(id) => svc.replay_entry(id).await.map_err(e)?,
            None => None,
        };
        let (target, line) = match &active {
            Some(en) => {
                let (raw, c) = en.current();
                (
                    Some(json!({ "host": c.host, "port": c.port, "tls": c.is_tls })),
                    Some(first_line(raw)),
                )
            }
            None => (None, None),
        };
        out.push(json!({ "id": s.id, "name": s.name, "collection_id": s.collection_id, "active_entry": s.active_entry, "target": target, "first_line": line }));
    }
    Ok(json!({ "sessions": out }))
}

async fn replay_send(svc: &Service, a: &Value) -> ToolResult {
    let id = need_i64(a, "session_id")?;
    let s = svc
        .replay_session(id)
        .await
        .map_err(e)?
        .ok_or_else(|| format!("no replay session {id}"))?;
    let entry_id = s.active_entry.ok_or("the session has no request yet")?;
    let entry = svc
        .replay_entry(entry_id)
        .await
        .map_err(e)?
        .ok_or("the session's active entry is gone")?;
    let (cur_raw, conn) = entry.current();
    let (raw, conn) = (cur_raw.to_vec(), conn.clone());
    let raw = match arg_str(a, "raw") {
        Some(r) => corvid_core::http::from_editor(r),
        None => raw,
    };
    scope_guard(svc, &conn.host, &request_path(&raw)).await?;
    if arg_str(a, "raw").is_some() {
        svc.update_replay_draft(entry_id, raw, conn)
            .await
            .map_err(e)?;
    }
    let sent = svc.send_replay(id).await.map_err(e)?;
    let (status, response) = match sent.request_id {
        Some(rid) => response_of(svc, rid, max_bytes(a, 8192)).await?,
        None => (None, None),
    };
    Ok(
        json!({ "entry_id": sent.id, "request_id": sent.request_id, "error": sent.error, "status": status, "response": response }),
    )
}

async fn sitemap_tree(svc: &Service, a: &Value) -> ToolResult {
    let entries = match arg_str(a, "parent_id") {
        Some(p) => svc.sitemap_children(p, false).await.map_err(e)?,
        None => svc.sitemap_roots(arg_i64(a, "scope_id")).await.map_err(e)?,
    };
    Ok(
        json!({ "entries": entries.iter().take(500).map(entry_json).collect::<Vec<_>>(), "total": entries.len() }),
    )
}

async fn scopes_list(svc: &Service) -> ToolResult {
    let cfg = svc.ai_config().await.map_err(e)?;
    let active: Vec<Scope> = crate::tools::active_scopes(svc, &cfg).await.map_err(e)?;
    let rows: Vec<Value> = svc
        .scopes()
        .await
        .map_err(e)?
        .iter()
        .map(|s| json!({ "id": s.id, "name": s.name, "allowlist": s.allowlist, "denylist": s.denylist, "bounds_ai": active.iter().any(|x| x == &s.data) }))
        .collect();
    Ok(json!({ "scopes": rows, "out_of_scope_allowed": cfg.allow_out_of_scope }))
}

async fn scope_create(svc: &Service, a: &Value) -> ToolResult {
    let name = need_str(a, "name")?.trim();
    let name = if name.starts_with(AI_SCOPE_PREFIX) {
        name.to_string()
    } else {
        format!("{AI_SCOPE_PREFIX}{name}")
    };
    let scope = Scope {
        name,
        allowlist: string_list(a, "allowlist"),
        denylist: string_list(a, "denylist"),
    };
    let s = svc.save_scope(None, scope).await.map_err(e)?;
    Ok(
        json!({ "id": s.id, "name": s.name, "note": "AI-created scopes do not widen the AI's own scope until the operator renames them" }),
    )
}

async fn tamper_rules_list(svc: &Service) -> ToolResult {
    let cols = svc.tamper_collections().await.map_err(e)?;
    let out: Vec<Value> = cols
        .iter()
        .map(|(c, rules)| {
            json!({
                "id": c.id,
                "name": c.name,
                "rules": rules.iter().map(|r| json!({ "id": r.id, "name": r.name, "section": r.section, "operation": r.operation, "condition": r.condition, "sources": r.sources, "enabled": r.enabled })).collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(json!({ "collections": out }))
}

fn tamper_rule_test(a: &Value) -> ToolResult {
    let section = parse_section(a)?;
    let op = parse_operation(a)?;
    crate::tamper::validate(section, &op).map_err(e)?;
    let raw = corvid_core::http::from_editor(need_str(a, "raw")?);
    match crate::tamper::apply(&raw, section, &op).map_err(e)? {
        Some(out) => Ok(json!({ "changed": out != raw, "output": String::from_utf8_lossy(&out) })),
        None => Ok(
            json!({ "changed": false, "output": String::from_utf8_lossy(&raw), "note": "the section does not apply to this message" }),
        ),
    }
}

async fn tamper_rule_create(svc: &Service, a: &Value) -> ToolResult {
    let section = parse_section(a)?;
    let operation = parse_operation(a)?;
    let collection_id = match arg_i64(a, "collection_id") {
        Some(c) => c,
        None => svc
            .tamper_collections()
            .await
            .map_err(e)?
            .first()
            .map(|(c, _)| c.id)
            .ok_or("no match & replace collection")?,
    };
    let rule = TamperRule {
        collection_id,
        name: need_str(a, "name")?.to_string(),
        section,
        operation,
        condition: arg_str(a, "condition")
            .filter(|c| !c.trim().is_empty())
            .map(str::to_string),
        sources: Vec::new(),
        enabled: arg_bool(a, "enabled").unwrap_or(false),
        rank: 0,
    };
    let r = svc.save_tamper_rule(None, rule).await.map_err(e)?;
    Ok(json!({ "id": r.id, "collection_id": r.collection_id, "enabled": r.enabled }))
}

async fn oob_interactions(svc: &Service, a: &Value) -> ToolResult {
    let rows = svc
        .oob_interactions(arg_str(a, "correlation"), limit(a, 50, 500))
        .await
        .map_err(e)?;
    let out: Vec<Value> = rows
        .iter()
        .map(|r| json!({ "id": r.id, "kind": r.kind, "correlation": r.correlation, "hostname": r.hostname, "remote_addr": r.remote_addr, "detail": r.detail, "created_at": r.created_at, "raw": crate::ai_context::clip_http(r.raw.as_bytes(), 2048) }))
        .collect();
    Ok(json!({ "interactions": out }))
}

async fn workflows_list(svc: &Service) -> ToolResult {
    let rows: Vec<Value> = svc
        .workflows()
        .await
        .map_err(e)?
        .iter()
        .map(|w| json!({ "id": w.id, "name": w.name, "kind": format!("{:?}", w.kind).to_lowercase(), "enabled": w.enabled, "steps": crate::workflow::steps_to_text(&w.steps) }))
        .collect();
    Ok(json!({ "workflows": rows }))
}

async fn workflow_run_convert(svc: &Service, a: &Value) -> ToolResult {
    let id = need_i64(a, "id")?;
    match svc
        .run_convert_workflow(id, need_str(a, "input")?.as_bytes())
        .await
        .map_err(e)?
    {
        Ok(out) => Ok(json!({ "output": String::from_utf8_lossy(&out) })),
        Err(err) => Err(err),
    }
}

async fn workflow_run_active(svc: &Arc<Service>, a: &Value) -> ToolResult {
    let id = need_i64(a, "id")?;
    let rid = need_i64(a, "request_id")?;
    let p = svc.project().await.map_err(e)?;
    let row = p
        .request(rid)
        .await
        .map_err(e)?
        .ok_or_else(|| format!("no request {rid}"))?;
    scope_guard(svc, &row.host, &row.path).await?;
    let task = svc.run_active_workflow(id, rid).await.map_err(e)??;
    // Wait (bounded) for the run's report.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        if let Some(r) = svc
            .workflow_runs(Some(id))
            .into_iter()
            .find(|r| r.task_id == task && r.finished_at > 0)
        {
            return Ok(json!({
                "task_id": task,
                "workflow": r.workflow_name,
                "sends": r.run.sends,
                "findings": r.run.findings,
                "stopped": r.run.stopped,
                "error": r.error,
                "last_request_id": r.run.request_id,
                "log": r.run.log,
                "last_response": r.run.response.as_deref().map(|x| text(x, 4096)),
            }));
        }
        if std::time::Instant::now() > deadline {
            return Ok(
                json!({ "task_id": task, "note": "still running; the report will appear in the workflow's runs" }),
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

async fn ws_streams(svc: &Service, a: &Value) -> ToolResult {
    let p = svc.project().await.map_err(e)?;
    let page = p
        .streams(&PageArgs {
            last: Some(limit(a, 50, 500)),
            ..Default::default()
        })
        .await
        .map_err(e)?;
    let mut rows: Vec<Value> = page
        .items
        .iter()
        .map(|(_, s)| json!({ "id": s.id, "host": s.host, "port": s.port, "tls": s.is_tls, "path": s.path, "protocol": s.protocol, "source": s.source, "request_id": s.request_id, "created_at": s.created_at, "closed_at": s.closed_at }))
        .collect();
    rows.reverse();
    Ok(json!({ "streams": rows }))
}

async fn ws_messages(svc: &Service, a: &Value) -> ToolResult {
    let id = need_i64(a, "stream_id")?;
    let max = arg_i64(a, "max_bytes").unwrap_or(2048).clamp(64, 65_536) as usize;
    let p = svc.project().await.map_err(e)?;
    let msgs = p
        .stream_messages_with_payloads(id, limit(a, 50, 500))
        .await
        .map_err(e)?;
    let rows: Vec<Value> = msgs
        .iter()
        .map(|(m, payload)| {
            let body = if m.format.eq_ignore_ascii_case("binary") || corvid_core::http::is_binary_body(None, payload) {
                format!("[binary {} bytes]", payload.len())
            } else {
                crate::ai_context::clip_http(payload, max)
            };
            json!({ "id": m.id, "direction": m.direction, "format": m.format, "length": m.length, "edited": m.edited, "created_at": m.created_at, "payload": body })
        })
        .collect();
    Ok(json!({ "stream_id": id, "messages": rows }))
}

/// Line diff by longest common subsequence (inputs capped for memory).
pub(crate) fn line_diff(a: &str, b: &str, max_out: usize) -> (Vec<String>, usize) {
    const CAP: usize = 1500;
    let la: Vec<&str> = a.lines().take(CAP).collect();
    let lb: Vec<&str> = b.lines().take(CAP).collect();
    let (n, m) = (la.len(), lb.len());
    let mut dp = vec![0u16; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * (m + 1) + j] = if la[i] == lb[j] {
                dp[(i + 1) * (m + 1) + j + 1] + 1
            } else {
                dp[(i + 1) * (m + 1) + j].max(dp[i * (m + 1) + j + 1])
            };
        }
    }
    let (mut i, mut j, mut out, mut changes) = (0, 0, Vec::new(), 0);
    let mut push = |s: String, out: &mut Vec<String>| {
        changes += 1;
        if out.len() < max_out {
            out.push(s);
        }
    };
    while i < n || j < m {
        if i < n && j < m && la[i] == lb[j] {
            i += 1;
            j += 1;
        } else if j < m && (i == n || dp[i * (m + 1) + j + 1] >= dp[(i + 1) * (m + 1) + j]) {
            push(format!("+{}: {}", j + 1, lb[j]), &mut out);
            j += 1;
        } else {
            push(format!("-{}: {}", i + 1, la[i]), &mut out);
            i += 1;
        }
    }
    (out, changes)
}

async fn diff_responses(svc: &Service, a: &Value) -> ToolResult {
    let (ida, idb) = (need_i64(a, "a")?, need_i64(a, "b")?);
    let p = svc.project().await.map_err(e)?;
    let mut sides = Vec::new();
    for id in [ida, idb] {
        let r = p
            .request(id)
            .await
            .map_err(e)?
            .ok_or_else(|| format!("no request {id}"))?;
        let resp = r
            .response
            .as_ref()
            .ok_or_else(|| format!("request {id} has no response"))?;
        sides.push(p.raw(resp.raw_id).await.map_err(e)?);
    }
    let heads: Vec<corvid_core::http::Head> = sides
        .iter()
        .map(|r| corvid_core::http::parse_head(r).ok_or_else(|| "unparseable response".to_string()))
        .collect::<Result<_, _>>()?;
    let hmap = |h: &corvid_core::http::Head| {
        h.headers
            .iter()
            .map(|x| (x.name.to_ascii_lowercase(), x.value.clone()))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let (ha, hb) = (hmap(&heads[0]), hmap(&heads[1]));
    let mut header_changes = Vec::new();
    for (k, v) in &ha {
        match hb.get(k) {
            None => header_changes.push(json!({ "header": k, "a": v, "b": null })),
            Some(w) if w != v => header_changes.push(json!({ "header": k, "a": v, "b": w })),
            _ => {}
        }
    }
    for (k, w) in &hb {
        if !ha.contains_key(k) {
            header_changes.push(json!({ "header": k, "a": null, "b": w }));
        }
    }
    let bodies: Vec<Vec<u8>> = sides
        .iter()
        .map(|r| corvid_core::http::decoded_body(r))
        .collect();
    let binary = bodies
        .iter()
        .zip(&heads)
        .any(|(b, h)| corvid_core::http::is_binary_body(h.header("content-type"), b));
    let (lines, changes) = if binary {
        (
            vec![format!(
                "[binary bodies: {} vs {} bytes, {}]",
                bodies[0].len(),
                bodies[1].len(),
                if bodies[0] == bodies[1] {
                    "identical"
                } else {
                    "different"
                }
            )],
            usize::from(bodies[0] != bodies[1]),
        )
    } else {
        line_diff(
            &String::from_utf8_lossy(&bodies[0]),
            &String::from_utf8_lossy(&bodies[1]),
            limit(a, 200, 2000) as usize,
        )
    };
    Ok(json!({
        "a": { "id": ida, "status_line": first_line(&sides[0]), "body_length": bodies[0].len() },
        "b": { "id": idb, "status_line": first_line(&sides[1]), "body_length": bodies[1].len() },
        "identical_bodies": bodies[0] == bodies[1],
        "header_changes": header_changes,
        "body_changed_lines": changes,
        "body_diff": lines,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_diffs() {
        let (d, n) = line_diff("a\nb\nc\nd", "a\nB\nc\nd\ne", 10);
        assert_eq!(n, 3);
        assert_eq!(d, vec!["+2: B", "-2: b", "+5: e"]);
        let (d, n) = line_diff("same", "same", 10);
        assert!(d.is_empty() && n == 0);
        let (d, n) = line_diff("", &"x\n".repeat(50), 5);
        assert_eq!((d.len(), n), (5, 50));
    }

    #[test]
    fn tamper_test_tool() {
        let r = tamper_rule_test(&json!({ "raw": "GET / HTTP/1.1\nHost: a\nUser-Agent: x\n\n", "section": "RequestHeader", "operation": { "Update": { "name": "User-Agent", "replacer": { "Term": "corvid" } } } })).unwrap();
        assert_eq!(r["changed"], true);
        assert!(r["output"].as_str().unwrap().contains("User-Agent: corvid"));
        assert!(
            tamper_rule_test(&json!({ "raw": "x", "section": "Nope", "operation": {} }))
                .unwrap_err()
                .contains("unknown section")
        );
        assert!(tamper_rule_test(
            &json!({ "raw": "x", "section": "RequestBody", "operation": { "Bad": 1 } })
        )
        .unwrap_err()
        .contains("invalid operation"));
        // Operation given as JSON text.
        let r = tamper_rule_test(&json!({ "raw": "GET / HTTP/1.1\r\nHost: a\r\n\r\nhello", "section": "RequestBody", "operation": "{\"Raw\":{\"matcher\":{\"Value\":\"hello\"},\"replacer\":{\"Term\":\"bye\"}}}" })).unwrap();
        assert!(r["output"].as_str().unwrap().ends_with("bye"));
    }
}
