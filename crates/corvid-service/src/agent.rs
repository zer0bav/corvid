//! Agent mode for the AI assistant: the model may call Corvid's own tools
//! ([`crate::tools`]) and tools from external MCP servers ([`crate::mcp_client`]).
//!
//! The loop is driven by the caller, one model turn at a time, so a UI can ask the
//! operator to approve each tool call:
//!
//! 1. [`Service::agent_tools`] builds the catalogue.
//! 2. [`Service::agent_step`] sends the transcript and returns text plus tool calls.
//! 3. For each approved call, [`Service::agent_execute`] runs it; denied calls get a
//!    "denied" result. Both are appended as [`AgentItem::ToolResult`], then step again.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::{http_post_json, AiConfig};
use crate::mcp_client::{sanitize, McpServerConfig};
use crate::{Error, Result, Service};

/// Longest tool result sent back to the model.
const MAX_RESULT: usize = 16 * 1024;
/// Prefix of Corvid's built-in tools as the model sees them.
pub const BUILTIN: &str = "corvid";

const AGENT_PROMPT: &str = "You can call tools. Corvid's own tools are prefixed `corvid__`; tools from other \
MCP servers are prefixed with that server's name. Work step by step: gather evidence with read-only tools first, \
then act. The operator approves tool calls that send traffic or change state; if a call is denied, do not retry \
it; continue with what you have or ask. Never target hosts outside the operator's scope. When you are done, \
answer with a short summary of what you found and what to test next.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    /// Name the model uses: `<server>__<tool>`.
    pub name: String,
    /// `None` for Corvid's own tools.
    pub server: Option<String>,
    /// Name on the server.
    pub tool: String,
    pub title: String,
    pub description: String,
    pub schema: Value,
    /// Safe to run without asking (no traffic, no state change).
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AgentItem {
    User(String),
    Assistant { text: String, calls: Vec<ToolCall> },
    ToolResult { call_id: String, name: String, content: String, is_error: bool },
}

#[derive(Debug, Clone, Default)]
pub struct AgentReply {
    pub text: String,
    pub calls: Vec<ToolCall>,
}

/// The tool catalogue plus servers that could not be reached.
#[derive(Debug, Clone, Default)]
pub struct Catalogue {
    pub tools: Vec<ToolSpec>,
    pub errors: Vec<(String, String)>,
}

impl Catalogue {
    pub fn find(&self, name: &str) -> Option<&ToolSpec> {
        self.tools.iter().find(|t| t.name == name)
    }
}

fn qualified(server: &str, tool: &str) -> String {
    let mut n = format!("{server}__{}", sanitize(tool, 64));
    n.truncate(64);
    n
}

fn clip(s: &str) -> String {
    if s.len() <= MAX_RESULT {
        return s.to_string();
    }
    let mut cut = MAX_RESULT;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n…[{} more bytes truncated]", &s[..cut], s.len() - cut)
}

impl Service {
    /// Corvid's tools plus those of every enabled external MCP server.
    pub async fn agent_tools(&self) -> Result<Catalogue> {
        let mut cat = Catalogue::default();
        for t in crate::tools::tools() {
            let name = t["name"].as_str().unwrap_or_default().to_string();
            cat.tools.push(ToolSpec {
                name: qualified(BUILTIN, &name),
                server: None,
                title: t["title"].as_str().unwrap_or(&name).to_string(),
                tool: name,
                description: t["description"].as_str().unwrap_or_default().to_string(),
                schema: t["inputSchema"].clone(),
                read_only: t.pointer("/annotations/readOnlyHint").and_then(Value::as_bool).unwrap_or(false),
            });
        }
        let servers: Vec<McpServerConfig> = self.mcp_servers().await?.into_iter().filter(|s| s.enabled).collect();
        let results = futures::future::join_all(servers.iter().map(|s| self.mcp_server_tools(s))).await;
        for (s, r) in servers.iter().zip(results) {
            match r {
                Ok(tools) => {
                    for t in tools {
                        cat.tools.push(ToolSpec {
                            name: qualified(&s.prefix(), &t.name),
                            server: Some(s.name.clone()),
                            title: t.name.clone(),
                            tool: t.name,
                            description: t.description,
                            schema: t.schema,
                            read_only: t.read_only,
                        });
                    }
                }
                Err(e) => cat.errors.push((s.name.clone(), e.to_string())),
            }
        }
        Ok(cat)
    }

    /// One model turn: send the transcript with the tool catalogue.
    pub async fn agent_step(&self, items: &[AgentItem], cat: &Catalogue) -> Result<AgentReply> {
        let cfg = self.ai_config().await?;
        if !cfg.enabled {
            return Err(Error::Invalid("AI assistant is disabled — configure an endpoint first".into()));
        }
        let system = format!("{}\n\n{}\n\n{}", cfg.system_prompt.trim(), AGENT_PROMPT, crate::tools::INSTRUCTIONS);
        let (path, body, headers) = match cfg.provider.as_str() {
            "anthropic" => anthropic_body(&cfg, &system, items, &cat.tools),
            _ => openai_body(&cfg, &system, items, &cat.tools),
        };
        let bytes = serde_json::to_vec(&body).unwrap_or_default();
        let fut = http_post_json(&cfg.base_url, &path, &headers, &bytes);
        let raw = tokio::time::timeout(std::time::Duration::from_secs(180), fut)
            .await
            .map_err(|_| Error::Upstream("AI request timed out".into()))??;
        let v: Value = serde_json::from_slice(&raw).map_err(|e| Error::Upstream(format!("AI returned invalid JSON: {e}")))?;
        if let Some(msg) = v.pointer("/error/message").and_then(Value::as_str) {
            return Err(Error::Upstream(format!("AI error: {msg}")));
        }
        let reply = if cfg.provider == "anthropic" { parse_anthropic(&v) } else { parse_openai(&v) };
        if reply.text.trim().is_empty() && reply.calls.is_empty() {
            return Err(Error::Upstream("AI returned an empty response".into()));
        }
        Ok(reply)
    }

    /// Run one tool call. Errors come back as `(message, true)` so the model can react.
    pub async fn agent_execute(&self, call: &ToolCall, cat: &Catalogue) -> (String, bool) {
        let Some(spec) = cat.find(&call.name) else {
            return (format!("unknown tool `{}`", call.name), true);
        };
        let args = if call.arguments.is_object() { call.arguments.clone() } else { json!({}) };
        match &spec.server {
            None => match crate::tools::call_tool(self, &spec.tool, &args).await {
                Ok(v) => (clip(&serde_json::to_string_pretty(&v).unwrap_or_default()), false),
                Err(e) => (e, true),
            },
            Some(server) => {
                let cfg = match self.mcp_servers().await {
                    Ok(list) => list.into_iter().find(|s| &s.name == server),
                    Err(e) => return (e.to_string(), true),
                };
                let Some(cfg) = cfg else { return (format!("MCP server `{server}` is no longer configured"), true) };
                match self.mcp_server_call(&cfg, &spec.tool, args).await {
                    Ok(r) => (clip(&r.text), r.is_error),
                    Err(e) => (e.to_string(), true),
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Provider wire formats
// ---------------------------------------------------------------------------

fn openai_body(cfg: &AiConfig, system: &str, items: &[AgentItem], tools: &[ToolSpec]) -> (String, Value, Vec<(String, String)>) {
    let mut messages = vec![json!({ "role": "system", "content": system })];
    for it in items {
        messages.push(match it {
            AgentItem::User(t) => json!({ "role": "user", "content": t }),
            AgentItem::Assistant { text, calls } => {
                let mut m = json!({ "role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) } });
                if !calls.is_empty() {
                    m["tool_calls"] = calls
                        .iter()
                        .map(|c| json!({ "id": c.id, "type": "function", "function": { "name": c.name, "arguments": c.arguments.to_string() } }))
                        .collect();
                }
                m
            }
            AgentItem::ToolResult { call_id, content, .. } => json!({ "role": "tool", "tool_call_id": call_id, "content": content }),
        });
    }
    let mut body = json!({ "model": cfg.model, "messages": messages, "max_tokens": cfg.max_tokens, "temperature": cfg.temperature });
    if !tools.is_empty() {
        body["tools"] = tools
            .iter()
            .map(|t| json!({ "type": "function", "function": { "name": t.name, "description": t.description, "parameters": t.schema } }))
            .collect();
    }
    let headers = vec![("Authorization".into(), format!("Bearer {}", cfg.api_key))];
    ("/v1/chat/completions".into(), body, headers)
}

fn parse_openai(v: &Value) -> AgentReply {
    let msg = v.pointer("/choices/0/message").cloned().unwrap_or(Value::Null);
    let text = msg.get("content").and_then(Value::as_str).unwrap_or("").to_string();
    let calls = msg
        .get("tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, c)| {
            let name = c.pointer("/function/name")?.as_str()?.to_string();
            let arguments = match c.pointer("/function/arguments") {
                Some(Value::String(s)) => serde_json::from_str(s).unwrap_or_else(|_| json!({})),
                Some(v @ Value::Object(_)) => v.clone(),
                _ => json!({}),
            };
            let id = c.get("id").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| format!("call_{i}"));
            Some(ToolCall { id, name, arguments })
        })
        .collect();
    AgentReply { text, calls }
}

fn anthropic_body(cfg: &AiConfig, system: &str, items: &[AgentItem], tools: &[ToolSpec]) -> (String, Value, Vec<(String, String)>) {
    let mut messages: Vec<Value> = Vec::new();
    for it in items {
        match it {
            AgentItem::User(t) => messages.push(json!({ "role": "user", "content": t })),
            AgentItem::Assistant { text, calls } => {
                let mut content = Vec::new();
                if !text.is_empty() {
                    content.push(json!({ "type": "text", "text": text }));
                }
                for c in calls {
                    content.push(json!({ "type": "tool_use", "id": c.id, "name": c.name, "input": c.arguments }));
                }
                messages.push(json!({ "role": "assistant", "content": content }));
            }
            AgentItem::ToolResult { call_id, content, is_error, .. } => {
                let block = json!({ "type": "tool_result", "tool_use_id": call_id, "content": content, "is_error": is_error });
                // Consecutive results share one user message.
                match messages.last_mut() {
                    Some(last) if last["role"] == "user" && last["content"].as_array().is_some_and(|a| a.iter().all(|b| b["type"] == "tool_result")) => {
                        last["content"].as_array_mut().unwrap().push(block)
                    }
                    _ => messages.push(json!({ "role": "user", "content": [block] })),
                }
            }
        }
    }
    let mut body = json!({ "model": cfg.model, "system": system, "messages": messages, "max_tokens": cfg.max_tokens, "temperature": cfg.temperature });
    if !tools.is_empty() {
        body["tools"] = tools.iter().map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.schema })).collect();
    }
    let headers = vec![("x-api-key".into(), cfg.api_key.clone()), ("anthropic-version".into(), "2023-06-01".to_string())];
    ("/v1/messages".into(), body, headers)
}

fn parse_anthropic(v: &Value) -> AgentReply {
    let mut reply = AgentReply::default();
    for b in v.get("content").and_then(Value::as_array).into_iter().flatten() {
        match b.get("type").and_then(Value::as_str) {
            Some("text") => {
                if !reply.text.is_empty() {
                    reply.text.push('\n');
                }
                reply.text.push_str(b.get("text").and_then(Value::as_str).unwrap_or(""));
            }
            Some("tool_use") => reply.calls.push(ToolCall {
                id: b.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                name: b.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                arguments: b.get("input").cloned().unwrap_or_else(|| json!({})),
            }),
            _ => {}
        }
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> ToolSpec {
        ToolSpec {
            name: "corvid__list_requests".into(),
            server: None,
            tool: "list_requests".into(),
            title: "List".into(),
            description: "d".into(),
            schema: json!({ "type": "object" }),
            read_only: true,
        }
    }

    fn transcript() -> Vec<AgentItem> {
        vec![
            AgentItem::User("find idor".into()),
            AgentItem::Assistant { text: "".into(), calls: vec![ToolCall { id: "c1".into(), name: "corvid__list_requests".into(), arguments: json!({ "limit": 5 }) }] },
            AgentItem::ToolResult { call_id: "c1".into(), name: "corvid__list_requests".into(), content: "[]".into(), is_error: false },
        ]
    }

    #[test]
    fn openai_round_trip() {
        let (path, body, _) = openai_body(&AiConfig::default(), "sys", &transcript(), &[spec()]);
        assert_eq!(path, "/v1/chat/completions");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][2]["tool_calls"][0]["function"]["arguments"], "{\"limit\":5}");
        assert!(body["messages"][2]["content"].is_null());
        assert_eq!(body["messages"][3]["role"], "tool");
        assert_eq!(body["tools"][0]["function"]["name"], "corvid__list_requests");

        let v = json!({ "choices": [{ "message": { "content": null, "tool_calls": [
            { "id": "x", "type": "function", "function": { "name": "corvid__get_request", "arguments": "{\"id\":3}" } }
        ] } }] });
        let r = parse_openai(&v);
        assert_eq!(r.calls, vec![ToolCall { id: "x".into(), name: "corvid__get_request".into(), arguments: json!({ "id": 3 }) }]);
        assert!(r.text.is_empty());
    }

    #[test]
    fn anthropic_round_trip() {
        let mut items = transcript();
        items.push(AgentItem::ToolResult { call_id: "c2".into(), name: "x".into(), content: "e".into(), is_error: true });
        let cfg = AiConfig { provider: "anthropic".into(), ..Default::default() };
        let (path, body, _) = anthropic_body(&cfg, "sys", &items, &[spec()]);
        assert_eq!(path, "/v1/messages");
        assert_eq!(body["system"], "sys");
        assert_eq!(body["messages"][1]["content"][0]["type"], "tool_use");
        // Both results grouped into one user message.
        assert_eq!(body["messages"].as_array().unwrap().len(), 3);
        assert_eq!(body["messages"][2]["content"].as_array().unwrap().len(), 2);
        assert_eq!(body["messages"][2]["content"][1]["is_error"], true);
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");

        let v = json!({ "content": [{ "type": "text", "text": "Looking." }, { "type": "tool_use", "id": "t1", "name": "corvid__risky_requests", "input": {} }] });
        let r = parse_anthropic(&v);
        assert_eq!(r.text, "Looking.");
        assert_eq!(r.calls[0].name, "corvid__risky_requests");
    }

    #[test]
    fn names_and_clipping() {
        assert_eq!(qualified("corvid", "list_requests"), "corvid__list_requests");
        assert_eq!(qualified("gh", "search.code"), "gh__search_code");
        assert!(qualified("s", &"x".repeat(100)).len() <= 64);
        let big = "é".repeat(MAX_RESULT);
        assert!(clip(&big).contains("truncated"));
    }
}
