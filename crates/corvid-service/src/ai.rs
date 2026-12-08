//! AI assistant: a pure-Rust client to a user-configured LLM endpoint, used to
//! analyze captured traffic, suggest payloads and attacks, and chat over selected
//! requests. The call goes out over Corvid's own HTTP stack ([`corvid_proxy`]),
//! so AI traffic is never recorded in history and no heavy HTTP dependency is added.
//!
//! Off by default: nothing leaves the machine until the user sets an endpoint + key.
//! Two provider shapes are supported: `openai` (the de-facto `/v1/chat/completions`,
//! which also covers local servers like Ollama/llama.cpp and gateways) and
//! `anthropic` (the Messages API).

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use corvid_proxy::h1::Conn;
use corvid_proxy::Target;

use crate::{Error, Result, Service, ServiceEvent};

const KEY: &str = "ai";
const TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiConfig {
    pub enabled: bool,
    /// `openai` (OpenAI-compatible chat/completions) or `anthropic` (Messages API).
    pub provider: String,
    /// Endpoint base, e.g. `https://api.openai.com`, `https://api.anthropic.com`,
    /// or a local `http://127.0.0.1:11434` (Ollama's OpenAI-compatible server).
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub max_tokens: u32,
    pub temperature: f32,
    /// Prepended to every conversation; sets the assistant's role and guardrails.
    pub system_prompt: String,
}

impl Default for AiConfig {
    fn default() -> Self {
        AiConfig {
            enabled: false,
            provider: "openai".to_string(),
            base_url: "https://api.openai.com".to_string(),
            api_key: String::new(),
            model: "gpt-4o-mini".to_string(),
            max_tokens: 1024,
            temperature: 0.2,
            system_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
        }
    }
}

pub const DEFAULT_SYSTEM_PROMPT: &str = "You are corvid's security analysis assistant, embedded in an \
intercepting web proxy used for authorized penetration testing and bug-bounty work. You help the operator \
understand captured HTTP traffic, spot likely vulnerabilities, and craft test payloads. Be concise and \
technical. When you suggest payloads, explain what each one probes and what a positive result looks like. \
Only reason about the scope the operator is testing.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiMessage {
    /// `system`, `user`, or `assistant`.
    pub role: String,
    pub content: String,
}

impl AiMessage {
    pub fn user(content: impl Into<String>) -> Self {
        AiMessage { role: "user".into(), content: content.into() }
    }
}

impl Service {
    pub async fn ai_config(&self) -> Result<AiConfig> {
        Ok(self.workspace.kv_json(KEY).await?.unwrap_or_default())
    }

    pub async fn set_ai_config(&self, cfg: AiConfig) -> Result<AiConfig> {
        self.workspace.kv_set_json(KEY, &cfg).await?;
        self.emit(ServiceEvent::AiConfigChanged);
        Ok(cfg)
    }

    /// Send a conversation to the configured LLM and return the assistant's reply.
    /// The service's `system_prompt` is prepended unless the caller already set one.
    pub async fn ai_chat(&self, messages: Vec<AiMessage>) -> Result<String> {
        let cfg = self.ai_config().await?;
        if !cfg.enabled {
            return Err(Error::Invalid("AI assistant is disabled — configure an endpoint in Settings".into()));
        }
        if cfg.api_key.trim().is_empty() && !cfg.base_url.contains("127.0.0.1") && !cfg.base_url.contains("localhost") {
            return Err(Error::Invalid("AI endpoint needs an API key".into()));
        }
        let mut msgs = messages;
        if !msgs.iter().any(|m| m.role == "system") && !cfg.system_prompt.trim().is_empty() {
            msgs.insert(0, AiMessage { role: "system".into(), content: cfg.system_prompt.clone() });
        }
        let reply = tokio::time::timeout(TIMEOUT, self.call_llm(&cfg, &msgs))
            .await
            .map_err(|_| Error::Upstream("AI request timed out".into()))??;
        Ok(reply)
    }

    /// Analyze a stored request (+ its response) for likely vulnerabilities.
    pub async fn ai_analyze_request(&self, request_id: i64) -> Result<String> {
        let prompt = self.request_context(request_id, ANALYZE_INSTRUCTION).await?;
        self.ai_chat(vec![AiMessage::user(prompt)]).await
    }

    /// Suggest concrete test payloads for a stored request.
    pub async fn ai_suggest_payloads(&self, request_id: i64) -> Result<String> {
        let prompt = self.request_context(request_id, PAYLOADS_INSTRUCTION).await?;
        self.ai_chat(vec![AiMessage::user(prompt)]).await
    }

    /// Ask a free-form question, optionally with a stored request as context.
    pub async fn ai_ask(&self, question: String, request_id: Option<i64>) -> Result<String> {
        let prompt = match request_id {
            Some(id) => self.request_context(id, &question).await?,
            None => question,
        };
        self.ai_chat(vec![AiMessage::user(prompt)]).await
    }

    /// Build a prompt: `instruction` followed by the request (and response) text.
    async fn request_context(&self, request_id: i64, instruction: &str) -> Result<String> {
        let project = self.project().await?;
        let req = project.request(request_id).await?.ok_or_else(|| Error::UnknownId(request_id.to_string()))?;
        let req_raw = project.raw(req.raw_id).await?;
        let resp_raw = match &req.response {
            Some(r) => Some(project.raw(r.raw_id).await?),
            None => None,
        };
        let scheme = if req.is_tls { "https" } else { "http" };
        let mut out = format!("{instruction}\n\nTarget: {scheme}://{}:{}\n\n--- REQUEST ---\n", req.host, req.port);
        out.push_str(&clip(&req_raw, 8 * 1024));
        if let Some(resp) = resp_raw {
            out.push_str("\n\n--- RESPONSE ---\n");
            out.push_str(&clip(&resp, 8 * 1024));
        } else {
            out.push_str("\n\n(no response captured)");
        }
        Ok(out)
    }

    async fn call_llm(&self, cfg: &AiConfig, msgs: &[AiMessage]) -> Result<String> {
        let (path, body, headers) = match cfg.provider.as_str() {
            "anthropic" => anthropic_request(cfg, msgs),
            _ => openai_request(cfg, msgs),
        };
        let raw_resp = http_post_json(&cfg.base_url, &path, &headers, &body).await?;
        let value: Value = serde_json::from_slice(&raw_resp).map_err(|e| Error::Upstream(format!("AI returned invalid JSON: {e}")))?;
        extract_reply(cfg, &value)
    }
}

const ANALYZE_INSTRUCTION: &str = "Analyze this HTTP exchange for security vulnerabilities. List the most \
likely issues (with the OWASP class), the evidence in the request/response, and how to confirm each. Be concise.";

const PAYLOADS_INSTRUCTION: &str = "Suggest concrete test payloads for this HTTP request. For each: the \
parameter/location to inject, the payload, what it probes, and what a positive result looks like. Be concise.";

/// Render raw HTTP bytes as text, truncated to `max` bytes (lossy UTF-8).
fn clip(raw: &[u8], max: usize) -> String {
    let slice = if raw.len() > max { &raw[..max] } else { raw };
    let mut s = String::from_utf8_lossy(slice).into_owned();
    if raw.len() > max {
        s.push_str(&format!("\n… [truncated, {} bytes total]", raw.len()));
    }
    s
}

fn openai_request(cfg: &AiConfig, msgs: &[AiMessage]) -> (String, Vec<u8>, Vec<(String, String)>) {
    let messages: Vec<Value> = msgs.iter().map(|m| json!({"role": m.role, "content": m.content})).collect();
    let body = json!({
        "model": cfg.model,
        "messages": messages,
        "max_tokens": cfg.max_tokens,
        "temperature": cfg.temperature,
    });
    let headers = vec![("Authorization".into(), format!("Bearer {}", cfg.api_key))];
    ("/v1/chat/completions".into(), serde_json::to_vec(&body).unwrap_or_default(), headers)
}

fn anthropic_request(cfg: &AiConfig, msgs: &[AiMessage]) -> (String, Vec<u8>, Vec<(String, String)>) {
    let system: String = msgs.iter().filter(|m| m.role == "system").map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
    let messages: Vec<Value> = msgs
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| json!({"role": if m.role == "assistant" { "assistant" } else { "user" }, "content": m.content}))
        .collect();
    let mut body = json!({
        "model": cfg.model,
        "messages": messages,
        "max_tokens": cfg.max_tokens,
        "temperature": cfg.temperature,
    });
    if !system.trim().is_empty() {
        body["system"] = json!(system);
    }
    let headers = vec![("x-api-key".into(), cfg.api_key.clone()), ("anthropic-version".into(), "2023-06-01".to_string())];
    ("/v1/messages".into(), serde_json::to_vec(&body).unwrap_or_default(), headers)
}

/// Pull the assistant text out of either provider's response shape.
fn extract_reply(cfg: &AiConfig, v: &Value) -> Result<String> {
    // API-level error object (both providers use {"error": {"message": ...}}).
    if let Some(msg) = v.get("error").and_then(|e| e.get("message")).and_then(|m| m.as_str()) {
        return Err(Error::Upstream(format!("AI error: {msg}")));
    }
    let text = if cfg.provider == "anthropic" {
        v.get("content").and_then(|c| c.as_array()).and_then(|a| a.iter().find_map(|p| p.get("text").and_then(|t| t.as_str()))).map(str::to_string)
    } else {
        v.get("choices")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|t| t.as_str())
            .map(str::to_string)
    };
    text.filter(|t| !t.trim().is_empty()).ok_or_else(|| Error::Upstream("AI returned an empty response".into()))
}

/// Split a base URL into `(host, port, tls, path_prefix)`.
pub(crate) fn parse_base_url(url: &str) -> Result<(String, u16, bool, String)> {
    let (tls, rest) = if let Some(r) = url.trim().strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.trim().strip_prefix("http://") {
        (false, r)
    } else {
        return Err(Error::Invalid(format!("AI base URL must start with http:// or https:// ({url:?})")));
    };
    let split = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(split);
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() => (h.to_string(), p.parse().map_err(|_| Error::Invalid(format!("bad port in AI base URL {url:?}")))?),
        _ => (authority.to_string(), if tls { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(Error::Invalid(format!("AI base URL has no host ({url:?})")));
    }
    Ok((host, port, tls, path.trim_end_matches('/').to_string()))
}

/// POST JSON to `base_url + path` over our own HTTP stack; return the response body.
pub(crate) async fn http_post_json(base_url: &str, path: &str, headers: &[(String, String)], body: &[u8]) -> Result<Vec<u8>> {
    let resp = http_post(base_url, path, headers, body, "application/json").await?;
    if !(200..300).contains(&resp.status) {
        let snippet = String::from_utf8_lossy(&resp.body);
        let snippet = snippet.chars().take(500).collect::<String>();
        return Err(Error::Upstream(format!("AI endpoint returned HTTP {}: {snippet}", resp.status)));
    }
    Ok(resp.body)
}

pub(crate) struct PostResponse {
    pub status: u16,
    /// Lower-cased header names.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl PostResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

/// POST `body` to `base_url + path`; any status is returned to the caller.
pub(crate) async fn http_post(base_url: &str, path: &str, headers: &[(String, String)], body: &[u8], accept: &str) -> Result<PostResponse> {
    let (host, port, tls, prefix) = parse_base_url(base_url)?;
    let full_path = format!("{prefix}{path}");
    let host_header = if (tls && port == 443) || (!tls && port == 80) { host.clone() } else { format!("{host}:{port}") };

    let io = corvid_proxy::upstream::connect_via(&Target { host: host.clone(), port, tls }, None, None)
        .await
        .map_err(|e| Error::Upstream(format!("cannot reach {host}:{port}: {e}")))?;
    let mut conn = Conn::new(io);

    let mut head = format!("POST {full_path} HTTP/1.1\r\nHost: {host_header}\r\n");
    head.push_str("Content-Type: application/json\r\n");
    head.push_str(&format!("Accept: {accept}\r\n"));
    head.push_str("User-Agent: corvid\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", body.len()));

    let mut req = head.into_bytes();
    req.extend_from_slice(body);
    conn.write_all(&req).await.map_err(|e| Error::Upstream(format!("request to {host} failed: {e}")))?;

    let resp = conn.read_response("POST").await.map_err(|e| Error::Upstream(format!("response from {host} failed: {e}")))?;
    let headers = resp.headers.iter().map(|h| (h.name.to_ascii_lowercase(), String::from_utf8_lossy(&h.value).into_owned())).collect();
    Ok(PostResponse { status: resp.status, headers, body: corvid_core::http::decoded_body(&resp.raw) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_url_parsing() {
        assert_eq!(parse_base_url("https://api.openai.com").unwrap(), ("api.openai.com".into(), 443, true, "".into()));
        assert_eq!(parse_base_url("http://127.0.0.1:11434").unwrap(), ("127.0.0.1".into(), 11434, false, "".into()));
        assert_eq!(parse_base_url("https://gw.example.com/openai/v1/").unwrap(), ("gw.example.com".into(), 443, true, "/openai/v1".into()));
        assert!(parse_base_url("ftp://x").is_err());
        assert!(parse_base_url("api.openai.com").is_err());
    }

    #[test]
    fn openai_request_shape() {
        let cfg = AiConfig { model: "m".into(), api_key: "sk-x".into(), max_tokens: 50, temperature: 0.1, ..Default::default() };
        let (path, body, headers) = openai_request(&cfg, &[AiMessage::user("hi")]);
        assert_eq!(path, "/v1/chat/completions");
        assert_eq!(headers[0], ("Authorization".to_string(), "Bearer sk-x".to_string()));
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["model"], "m");
        assert_eq!(v["messages"][0]["content"], "hi");
        assert_eq!(v["max_tokens"], 50);
    }

    #[test]
    fn anthropic_request_splits_system() {
        let cfg = AiConfig { provider: "anthropic".into(), model: "claude".into(), api_key: "k".into(), ..Default::default() };
        let msgs = vec![AiMessage { role: "system".into(), content: "sys".into() }, AiMessage::user("q")];
        let (path, body, headers) = anthropic_request(&cfg, &msgs);
        assert_eq!(path, "/v1/messages");
        assert!(headers.iter().any(|(k, v)| k == "x-api-key" && v == "k"));
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["system"], "sys");
        assert_eq!(v["messages"][0]["content"], "q");
        assert_eq!(v["messages"].as_array().unwrap().len(), 1); // system filtered out of messages
    }

    #[test]
    fn extract_openai_and_anthropic_and_errors() {
        let oai = AiConfig::default();
        let v = json!({"choices":[{"message":{"content":"hello"}}]});
        assert_eq!(extract_reply(&oai, &v).unwrap(), "hello");

        let ant = AiConfig { provider: "anthropic".into(), ..Default::default() };
        let v = json!({"content":[{"type":"text","text":"hi there"}]});
        assert_eq!(extract_reply(&ant, &v).unwrap(), "hi there");

        let err = json!({"error":{"message":"bad key"}});
        assert!(extract_reply(&oai, &err).is_err());
    }
}
