//! AI assistant: a pure-Rust client to a user-configured LLM endpoint, used to
//! analyze captured traffic, suggest payloads and attacks, and chat over selected
//! requests. The call goes out over Corvid's own HTTP stack ([`corvid_proxy`]),
//! so AI traffic is never recorded in history and no heavy HTTP dependency is added.
//! Calls to remote endpoints follow the active upstream proxy route (and DNS overrides
//! for direct connections); loopback endpoints are always reached directly.
//!
//! Off by default: nothing leaves the machine until the user sets an endpoint + key.
//! Provider shapes: `openai` (the de-facto `/v1/chat/completions`, which also covers
//! gateways and llama.cpp), `ollama` (the same API on a local Ollama, no key needed)
//! and `anthropic` (the Messages API).

use std::net::IpAddr;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use corvid_proxy::h1::Conn;
use corvid_proxy::{ProxyRoute, Target};

use crate::ai_context::{self, fence, SAFETY_RULES};
use crate::{Error, Result, Service, ServiceEvent};

const KEY: &str = "ai";
const TIMEOUT: Duration = Duration::from_secs(120);
/// Longest wait honoured from a `Retry-After` header.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);

fn default_true() -> bool {
    true
}
fn default_retries() -> u32 {
    3
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AiConfig {
    pub enabled: bool,
    /// `openai` (OpenAI-compatible chat/completions), `ollama` (same API, local, no key)
    /// or `anthropic` (Messages API).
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
    /// Let AI tools send traffic to targets outside the project's scopes. Off by default.
    #[serde(default)]
    pub allow_out_of_scope: bool,
    /// Scopes that bound AI-sent traffic; empty means every scope of the project.
    #[serde(default)]
    pub scope_ids: Vec<i64>,
    /// Hide cookie / authorization values from the model. `None` = on for remote
    /// endpoints, off for loopback ones.
    #[serde(default)]
    pub redact_secrets: Option<bool>,
    /// Send AI traffic through the active upstream proxy (remote endpoints only).
    #[serde(default = "default_true")]
    pub use_upstream_proxy: bool,
    /// Context budget in estimated tokens; 0 = default (32k).
    #[serde(default)]
    pub context_budget: u32,
    /// Retries on 429, 5xx and connection errors.
    #[serde(default = "default_retries")]
    pub max_retries: u32,
}

/// Never prints the API key.
impl std::fmt::Debug for AiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let key = if self.api_key.is_empty() {
            "<none>"
        } else {
            "<redacted>"
        };
        f.debug_struct("AiConfig")
            .field("enabled", &self.enabled)
            .field("provider", &self.provider)
            .field("base_url", &self.base_url)
            .field("api_key", &key)
            .field("model", &self.model)
            .field("max_tokens", &self.max_tokens)
            .field("temperature", &self.temperature)
            .field("system_prompt", &self.system_prompt)
            .field("allow_out_of_scope", &self.allow_out_of_scope)
            .field("scope_ids", &self.scope_ids)
            .field("redact_secrets", &self.redact_secrets)
            .field("use_upstream_proxy", &self.use_upstream_proxy)
            .field("context_budget", &self.context_budget)
            .field("max_retries", &self.max_retries)
            .finish()
    }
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
            allow_out_of_scope: false,
            scope_ids: Vec::new(),
            redact_secrets: None,
            use_upstream_proxy: true,
            context_budget: 0,
            max_retries: 3,
        }
    }
}

impl AiConfig {
    pub fn is_anthropic(&self) -> bool {
        self.provider == "anthropic"
    }
    /// Whether secrets are redacted from what the model sees.
    pub fn redacts(&self) -> bool {
        self.redact_secrets
            .unwrap_or_else(|| !is_loopback_url(&self.base_url))
    }
    pub fn budget(&self) -> usize {
        if self.context_budget == 0 {
            ai_context::DEFAULT_BUDGET
        } else {
            self.context_budget as usize
        }
    }
    /// An API key is required for remote non-Ollama endpoints.
    pub fn needs_key(&self) -> bool {
        self.provider != "ollama" && !is_loopback_url(&self.base_url)
    }
    /// Prepare untrusted text for the model: redact (if configured) and fence it.
    pub fn untrusted(&self, id: &str, content: &str) -> String {
        if self.redacts() {
            fence(id, &ai_context::redact_secrets(content))
        } else {
            fence(id, content)
        }
    }
    /// The configured system prompt plus the fixed safety rules.
    pub fn system_with_rules(&self) -> String {
        let base = self.system_prompt.trim();
        if base.is_empty() {
            SAFETY_RULES.to_string()
        } else {
            format!("{base}\n\n{SAFETY_RULES}")
        }
    }
}

/// A provider preset: `(provider, base_url, default model)`.
pub const PRESETS: &[(&str, &str, &str)] = &[
    ("openai", "https://api.openai.com", "gpt-4o-mini"),
    (
        "anthropic",
        "https://api.anthropic.com",
        "claude-sonnet-4-5",
    ),
    ("ollama", "http://127.0.0.1:11434", "llama3.1"),
];

/// A config prefilled for a provider preset (`openai`, `anthropic`, `ollama`).
pub fn preset(provider: &str) -> Option<AiConfig> {
    PRESETS
        .iter()
        .find(|(p, _, _)| *p == provider)
        .map(|(p, base, model)| AiConfig {
            provider: p.to_string(),
            base_url: base.to_string(),
            model: model.to_string(),
            ..Default::default()
        })
}

/// The host of a base URL, lower-cased, without IPv6 brackets.
pub fn url_host(url: &str) -> Option<String> {
    let (host, _, _, _) = parse_base_url(url).ok()?;
    Some(
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase(),
    )
}

/// Whether a base URL points at this machine: a loopback IP or `localhost`.
pub fn is_loopback_url(url: &str) -> bool {
    match url_host(url) {
        Some(h) => {
            h == "localhost"
                || h.ends_with(".localhost")
                || h.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
        }
        None => false,
    }
}

/// The key to store when the config changes: a new key wins; with none given the stored
/// key is kept, unless the endpoint moved to another host/port (a key never follows a URL).
pub fn carry_api_key(current: &AiConfig, new_base_url: &str, new_key: Option<String>) -> String {
    if let Some(k) = new_key {
        return k;
    }
    let same = match (
        parse_base_url(&current.base_url),
        parse_base_url(new_base_url),
    ) {
        (Ok((h1, p1, _, _)), Ok((h2, p2, _, _))) => h1.eq_ignore_ascii_case(&h2) && p1 == p2,
        _ => false,
    };
    if same {
        current.api_key.clone()
    } else {
        String::new()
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
        AiMessage {
            role: "user".into(),
            content: content.into(),
        }
    }
}

/// Add a call's token counts to `project`'s totals (ignored without a project).
pub(crate) async fn record_usage_in(
    project: Option<&corvid_store::Project>,
    cfg: &AiConfig,
    usage: Usage,
) {
    if usage.is_empty() {
        return;
    }
    let Some(p) = project else { return };
    if let Err(e) = p
        .add_ai_usage(
            &cfg.provider,
            &cfg.model,
            usage.prompt_tokens,
            usage.completion_tokens,
        )
        .await
    {
        tracing::warn!("cannot record AI usage: {e}");
    }
}

/// Token counts reported by the provider for one call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

impl Usage {
    /// OpenAI `usage.prompt_tokens/completion_tokens` or Anthropic `usage.input_tokens/output_tokens`
    /// (cache reads/writes count as input).
    pub fn parse(v: &Value) -> Usage {
        let Some(u) = v.get("usage").filter(|u| u.is_object()) else {
            return Usage::default();
        };
        let n = |k: &str| u.get(k).and_then(Value::as_i64).unwrap_or(0);
        if u.get("input_tokens").is_some() || u.get("output_tokens").is_some() {
            Usage {
                prompt_tokens: n("input_tokens")
                    + n("cache_read_input_tokens")
                    + n("cache_creation_input_tokens"),
                completion_tokens: n("output_tokens"),
            }
        } else {
            Usage {
                prompt_tokens: n("prompt_tokens"),
                completion_tokens: n("completion_tokens"),
            }
        }
    }
    pub fn is_empty(&self) -> bool {
        self.prompt_tokens == 0 && self.completion_tokens == 0
    }
    pub fn add(&mut self, o: Usage) {
        self.prompt_tokens += o.prompt_tokens;
        self.completion_tokens += o.completion_tokens;
    }
}

/// Per-project usage totals.
#[derive(Debug, Clone, Default)]
pub struct AiUsageTotals {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub requests: i64,
    pub models: Vec<corvid_store::AiUsageRow>,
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

    /// The route for AI traffic: the active upstream proxy for remote endpoints, if enabled.
    pub(crate) fn ai_route(&self, cfg: &AiConfig) -> Option<std::sync::Arc<ProxyRoute>> {
        if cfg.use_upstream_proxy && !is_loopback_url(&cfg.base_url) {
            self.proxy.upstream_proxy()
        } else {
            None
        }
    }

    /// Check the config is usable for a model call.
    pub(crate) fn ai_ready(cfg: &AiConfig) -> Result<()> {
        if !cfg.enabled {
            return Err(Error::Invalid(
                "AI assistant is disabled — configure an endpoint in Settings".into(),
            ));
        }
        if cfg.api_key.trim().is_empty() && cfg.needs_key() {
            return Err(Error::Invalid("AI endpoint needs an API key".into()));
        }
        Ok(())
    }

    /// POST a JSON body to the model endpoint: upstream route, retries with backoff,
    /// API error detection and usage accounting. Returns the response JSON.
    pub(crate) async fn llm_post(
        &self,
        cfg: &AiConfig,
        path: &str,
        headers: &[(String, String)],
        body: &Value,
        timeout: Duration,
    ) -> Result<Value> {
        let route = self.ai_route(cfg);
        // Usage goes to the project open when the call started.
        let project = self.workspace.current().await;
        let bytes = serde_json::to_vec(body).unwrap_or_default();
        let v = tokio::time::timeout(
            timeout,
            post_json_retry(
                &cfg.base_url,
                path,
                headers,
                &bytes,
                route.as_deref(),
                cfg.max_retries,
            ),
        )
        .await
        .map_err(|_| Error::Upstream("AI request timed out".into()))??;
        if let Some(msg) = v.pointer("/error/message").and_then(Value::as_str) {
            return Err(Error::Upstream(format!("AI error: {msg}")));
        }
        record_usage_in(project.as_deref(), cfg, Usage::parse(&v)).await;
        Ok(v)
    }

    /// Add a call's token counts to the current project's totals (ignored without a project).
    pub async fn record_ai_usage(&self, cfg: &AiConfig, usage: Usage) {
        let project = self.workspace.current().await;
        record_usage_in(project.as_deref(), cfg, usage).await;
    }

    /// Token usage of the current project, per model and in total.
    pub async fn ai_usage(&self) -> Result<AiUsageTotals> {
        let models = self.project().await?.ai_usage().await?;
        let mut t = AiUsageTotals::default();
        for m in &models {
            t.prompt_tokens += m.prompt_tokens;
            t.completion_tokens += m.completion_tokens;
            t.requests += m.requests;
        }
        t.models = models;
        Ok(t)
    }

    pub async fn reset_ai_usage(&self) -> Result<()> {
        Ok(self.project().await?.reset_ai_usage().await?)
    }

    /// Models the configured endpoint offers: Ollama's `/api/tags`, else `/v1/models`.
    /// Works while the assistant is disabled, so a settings page can offer a picker.
    pub async fn ai_models(&self) -> Result<Vec<String>> {
        let cfg = self.ai_config().await?;
        self.ai_models_for(&cfg).await
    }

    /// Model discovery for an unsaved config.
    pub async fn ai_models_for(&self, cfg: &AiConfig) -> Result<Vec<String>> {
        let (path, headers) = match cfg.provider.as_str() {
            "ollama" => ("/api/tags", Vec::new()),
            "anthropic" => ("/v1/models", anthropic_headers(cfg)),
            _ => (
                "/v1/models",
                if cfg.api_key.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![(
                        "Authorization".to_string(),
                        format!("Bearer {}", cfg.api_key),
                    )]
                },
            ),
        };
        let route = self.ai_route(cfg);
        let resp = tokio::time::timeout(
            Duration::from_secs(20),
            http_request(
                "GET",
                &cfg.base_url,
                path,
                &headers,
                None,
                "application/json",
                route.as_deref(),
            ),
        )
        .await
        .map_err(|_| Error::Upstream("model list request timed out".into()))??;
        if !(200..300).contains(&resp.status) {
            return Err(Error::Upstream(format!(
                "model list returned HTTP {}: {}",
                resp.status,
                snippet(&resp.body)
            )));
        }
        let v: Value = serde_json::from_slice(&resp.body)
            .map_err(|e| Error::Upstream(format!("model list is not JSON: {e}")))?;
        Ok(parse_models(&v))
    }

    /// Send a conversation to the configured LLM and return the assistant's reply.
    /// The service's `system_prompt` (plus the fixed safety rules) is prepended unless
    /// the caller already set one; old messages are dropped to fit the context budget.
    pub async fn ai_chat(&self, messages: Vec<AiMessage>) -> Result<String> {
        let cfg = self.ai_config().await?;
        Self::ai_ready(&cfg)?;
        let msgs = prepare_messages(&cfg, messages);
        let (path, body, headers) = if cfg.is_anthropic() {
            anthropic_request(&cfg, &msgs)
        } else {
            openai_request(&cfg, &msgs)
        };
        let v = self.llm_post(&cfg, &path, &headers, &body, TIMEOUT).await?;
        extract_reply(&cfg, &v)
    }

    /// Analyze a stored request (+ its response) for likely vulnerabilities.
    pub async fn ai_analyze_request(&self, request_id: i64) -> Result<String> {
        let prompt = self
            .request_context(request_id, ANALYZE_INSTRUCTION)
            .await?;
        self.ai_chat(vec![AiMessage::user(prompt)]).await
    }

    /// Suggest concrete test payloads for a stored request.
    pub async fn ai_suggest_payloads(&self, request_id: i64) -> Result<String> {
        let prompt = self
            .request_context(request_id, PAYLOADS_INSTRUCTION)
            .await?;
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

    /// Build a prompt: `instruction` followed by the request (and response), fenced as untrusted data.
    pub(crate) async fn request_context(
        &self,
        request_id: i64,
        instruction: &str,
    ) -> Result<String> {
        let cfg = self.ai_config().await?;
        let project = self.project().await?;
        let req = project
            .request(request_id)
            .await?
            .ok_or_else(|| Error::UnknownId(request_id.to_string()))?;
        let req_raw = project.raw(req.raw_id).await?;
        let resp_raw = match &req.response {
            Some(r) => Some(project.raw(r.raw_id).await?),
            None => None,
        };
        let scheme = if req.is_tls { "https" } else { "http" };
        let mut out = format!(
            "{instruction}\n\nTarget: {scheme}://{}:{}\n\nRequest:\n",
            req.host, req.port
        );
        out.push_str(&cfg.untrusted(
            &format!("request-{request_id}"),
            &ai_context::clip_http(&req_raw, 8 * 1024),
        ));
        match resp_raw {
            Some(resp) => {
                out.push_str("\n\nResponse:\n");
                out.push_str(&cfg.untrusted(
                    &format!("response-{request_id}"),
                    &ai_context::clip_http(&resp, 8 * 1024),
                ));
            }
            None => out.push_str("\n\n(no response captured)"),
        }
        Ok(out)
    }
}

/// Add the system prompt + safety rules and fit the budget.
pub(crate) fn prepare_messages(cfg: &AiConfig, messages: Vec<AiMessage>) -> Vec<AiMessage> {
    let mut msgs = messages;
    match msgs.iter_mut().find(|m| m.role == "system") {
        Some(sys) => {
            if !sys.content.contains(SAFETY_RULES) {
                sys.content = format!("{}\n\n{SAFETY_RULES}", sys.content.trim());
            }
        }
        None => msgs.insert(
            0,
            AiMessage {
                role: "system".into(),
                content: cfg.system_with_rules(),
            },
        ),
    }
    ai_context::fit_messages(msgs, cfg.budget())
}

fn parse_models(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v
        .get("models")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|m| {
                    m.get("name")
                        .or_else(|| m.get("model"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .or_else(|| {
            v.get("data").and_then(Value::as_array).map(|a| {
                a.iter()
                    .filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_string))
                    .collect()
            })
        })
        .unwrap_or_default();
    out.sort();
    out.dedup();
    out
}

const ANALYZE_INSTRUCTION: &str = "Analyze this HTTP exchange for security vulnerabilities. List the most \
likely issues (with the OWASP class), the evidence in the request/response, and how to confirm each. Be concise.";

const PAYLOADS_INSTRUCTION: &str = "Suggest concrete test payloads for this HTTP request. For each: the \
parameter/location to inject, the payload, what it probes, and what a positive result looks like. Be concise.";

pub(crate) fn anthropic_headers(cfg: &AiConfig) -> Vec<(String, String)> {
    vec![
        ("x-api-key".into(), cfg.api_key.clone()),
        ("anthropic-version".into(), "2023-06-01".to_string()),
    ]
}

pub(crate) fn openai_headers(cfg: &AiConfig) -> Vec<(String, String)> {
    if cfg.api_key.trim().is_empty() {
        Vec::new()
    } else {
        vec![("Authorization".into(), format!("Bearer {}", cfg.api_key))]
    }
}

pub(crate) fn openai_request(
    cfg: &AiConfig,
    msgs: &[AiMessage],
) -> (String, Value, Vec<(String, String)>) {
    let messages: Vec<Value> = msgs
        .iter()
        .map(|m| json!({"role": m.role, "content": m.content}))
        .collect();
    let body = json!({
        "model": cfg.model,
        "messages": messages,
        "max_tokens": cfg.max_tokens,
        "temperature": cfg.temperature,
    });
    ("/v1/chat/completions".into(), body, openai_headers(cfg))
}

pub(crate) fn anthropic_request(
    cfg: &AiConfig,
    msgs: &[AiMessage],
) -> (String, Value, Vec<(String, String)>) {
    let system: String = msgs
        .iter()
        .filter(|m| m.role == "system")
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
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
    ("/v1/messages".into(), body, anthropic_headers(cfg))
}

/// Pull the assistant text out of either provider's response shape.
pub(crate) fn extract_reply(cfg: &AiConfig, v: &Value) -> Result<String> {
    // API-level error object (both providers use {"error": {"message": ...}}).
    if let Some(msg) = v
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(|m| m.as_str())
    {
        return Err(Error::Upstream(format!("AI error: {msg}")));
    }
    let text = if cfg.is_anthropic() {
        v.get("content").and_then(|c| c.as_array()).map(|a| {
            a.iter()
                .filter(|p| {
                    p.get("type")
                        .and_then(Value::as_str)
                        .is_none_or(|t| t == "text")
                })
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
    } else {
        v.get("choices")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|t| t.as_str())
            .map(str::to_string)
    };
    text.filter(|t| !t.trim().is_empty())
        .ok_or_else(|| Error::Upstream("AI returned an empty response".into()))
}

fn snippet(body: &[u8]) -> String {
    let s = String::from_utf8_lossy(body);
    // Prefer the API's own error message.
    if let Ok(v) = serde_json::from_str::<Value>(&s) {
        if let Some(m) = v.pointer("/error/message").and_then(Value::as_str) {
            return m.to_string();
        }
    }
    s.chars().take(500).collect()
}

/// Delay before retry number `attempt` (0-based): `Retry-After` seconds when given
/// (capped at 30 s), else 500 ms doubling up to 8 s.
pub(crate) fn retry_delay(attempt: u32, retry_after: Option<&str>) -> Duration {
    if let Some(secs) = retry_after
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s >= 0.0)
    {
        return Duration::from_secs_f64(secs).min(MAX_RETRY_AFTER);
    }
    Duration::from_millis(500u64.saturating_mul(1 << attempt.min(4)))
}

/// POST JSON with retries on 429 / 5xx / connection errors; returns the parsed body of a 2xx.
pub(crate) async fn post_json_retry(
    base_url: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
    route: Option<&ProxyRoute>,
    max_retries: u32,
) -> Result<Value> {
    let mut attempt = 0u32;
    loop {
        let retry_after = match http_request(
            "POST",
            base_url,
            path,
            headers,
            Some(body),
            "application/json",
            route,
        )
        .await
        {
            Ok(resp) if (200..300).contains(&resp.status) => {
                return serde_json::from_slice(&resp.body)
                    .map_err(|e| Error::Upstream(format!("AI returned invalid JSON: {e}")));
            }
            Ok(resp) => {
                let retryable = resp.status == 429 || resp.status >= 500;
                if !retryable || attempt >= max_retries {
                    return Err(Error::Upstream(format!(
                        "AI endpoint returned HTTP {}: {}",
                        resp.status,
                        snippet(&resp.body)
                    )));
                }
                resp.header("retry-after").map(str::to_string)
            }
            Err(e @ Error::Upstream(_)) if attempt < max_retries => {
                tracing::debug!("AI request failed, retrying: {e}");
                None
            }
            Err(e) => return Err(e),
        };
        tokio::time::sleep(retry_delay(attempt, retry_after.as_deref())).await;
        attempt += 1;
    }
}

/// Split a base URL into `(host, port, tls, path_prefix)`.
pub(crate) fn parse_base_url(url: &str) -> Result<(String, u16, bool, String)> {
    let (tls, rest) = if let Some(r) = url.trim().strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.trim().strip_prefix("http://") {
        (false, r)
    } else {
        return Err(Error::Invalid(format!(
            "AI base URL must start with http:// or https:// ({url:?})"
        )));
    };
    let split = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(split);
    // Userinfo is not supported; refuse it rather than mis-parse the host.
    if authority.contains('@') {
        return Err(Error::Invalid(format!(
            "AI base URL must not contain credentials ({url:?})"
        )));
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, after) = v6
            .split_once(']')
            .ok_or_else(|| Error::Invalid(format!("bad IPv6 host in {url:?}")))?;
        let port = match after.strip_prefix(':') {
            Some(p) => p
                .parse()
                .map_err(|_| Error::Invalid(format!("bad port in AI base URL {url:?}")))?,
            None => {
                if tls {
                    443
                } else {
                    80
                }
            }
        };
        (format!("[{h}]"), port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) if !h.is_empty() => (
                h.to_string(),
                p.parse()
                    .map_err(|_| Error::Invalid(format!("bad port in AI base URL {url:?}")))?,
            ),
            _ => (authority.to_string(), if tls { 443 } else { 80 }),
        }
    };
    if host.is_empty() {
        return Err(Error::Invalid(format!("AI base URL has no host ({url:?})")));
    }
    let path = if path.starts_with('/') {
        path.trim_end_matches('/').to_string()
    } else {
        String::new()
    };
    Ok((host, port, tls, path))
}

pub(crate) struct PostResponse {
    pub status: u16,
    /// Lower-cased header names.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl PostResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// POST `body` to `base_url + path` directly; any status is returned to the caller.
pub(crate) async fn http_post(
    base_url: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
    accept: &str,
) -> Result<PostResponse> {
    http_request("POST", base_url, path, headers, Some(body), accept, None).await
}

/// Open a connection to the endpoint of `base_url` (through `route` if given) and write
/// the request head + body. Returns the connection and the host for error messages.
pub(crate) async fn open_request(
    method: &str,
    base_url: &str,
    path: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    accept: &str,
    route: Option<&ProxyRoute>,
) -> Result<(corvid_proxy::BoxIo, String)> {
    use tokio::io::AsyncWriteExt;
    let (host, port, tls, prefix) = parse_base_url(base_url)?;
    let full_path = format!("{prefix}{path}");
    let host_header = if (tls && port == 443) || (!tls && port == 80) {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    let connect_host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();

    let mut io = corvid_proxy::upstream::connect_via(
        &Target {
            host: connect_host,
            port,
            tls,
        },
        None,
        route,
    )
    .await
    .map_err(|e| Error::Upstream(format!("cannot reach {host}:{port}: {e}")))?;

    let mut head = format!("{method} {full_path} HTTP/1.1\r\nHost: {host_header}\r\n");
    if body.is_some() {
        head.push_str("Content-Type: application/json\r\n");
    }
    head.push_str(&format!("Accept: {accept}\r\n"));
    head.push_str("User-Agent: corvid\r\n");
    for (name, value) in headers {
        // Header injection guard: values come from user config.
        if name.contains(['\r', '\n', ':']) || value.contains(['\r', '\n']) {
            return Err(Error::Invalid(format!("invalid header {name:?}")));
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(b) = body {
        head.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    head.push_str("Connection: close\r\n\r\n");

    let mut req = head.into_bytes();
    if let Some(b) = body {
        req.extend_from_slice(b);
    }
    io.write_all(&req)
        .await
        .map_err(|e| Error::Upstream(format!("request to {host} failed: {e}")))?;
    io.flush()
        .await
        .map_err(|e| Error::Upstream(format!("request to {host} failed: {e}")))?;
    Ok((io, host))
}

/// Send one request and read the whole response.
pub(crate) async fn http_request(
    method: &str,
    base_url: &str,
    path: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    accept: &str,
    route: Option<&ProxyRoute>,
) -> Result<PostResponse> {
    let (io, host) = open_request(method, base_url, path, headers, body, accept, route).await?;
    let mut conn = Conn::new(io);
    let resp = conn
        .read_response(method)
        .await
        .map_err(|e| Error::Upstream(format!("response from {host} failed: {e}")))?;
    let headers = resp
        .headers
        .iter()
        .map(|h| {
            (
                h.name.to_ascii_lowercase(),
                String::from_utf8_lossy(&h.value).into_owned(),
            )
        })
        .collect();
    Ok(PostResponse {
        status: resp.status,
        headers,
        body: corvid_core::http::decoded_body(&resp.raw),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn debug_hides_api_key() {
        let mut cfg = AiConfig::default();
        assert!(format!("{cfg:?}").contains("<none>"));
        cfg.api_key = "sk-secret-123".into();
        let d = format!("{cfg:?}");
        assert!(!d.contains("sk-secret-123"));
        assert!(d.contains("<redacted>"));
    }

    #[test]
    fn base_url_parsing() {
        assert_eq!(
            parse_base_url("https://api.openai.com").unwrap(),
            ("api.openai.com".into(), 443, true, "".into())
        );
        assert_eq!(
            parse_base_url("http://127.0.0.1:11434").unwrap(),
            ("127.0.0.1".into(), 11434, false, "".into())
        );
        assert_eq!(
            parse_base_url("https://gw.example.com/openai/v1/").unwrap(),
            ("gw.example.com".into(), 443, true, "/openai/v1".into())
        );
        assert_eq!(
            parse_base_url("http://[::1]:8080/x").unwrap(),
            ("[::1]".into(), 8080, false, "/x".into())
        );
        assert!(parse_base_url("ftp://x").is_err());
        assert!(parse_base_url("api.openai.com").is_err());
        assert!(parse_base_url("http://user:pw@evil.com").is_err());
    }

    #[test]
    fn loopback_detection_is_by_host() {
        for u in [
            "http://127.0.0.1:11434",
            "http://localhost:1234",
            "http://[::1]:8080",
            "http://127.8.9.1",
            "http://LOCALHOST",
        ] {
            assert!(is_loopback_url(u), "{u}");
        }
        for u in [
            "https://api.openai.com/127.0.0.1",
            "https://localhost.evil.com",
            "https://evil.com/?h=localhost",
            "https://127.0.0.1.nip.io",
            "not a url",
        ] {
            assert!(!is_loopback_url(u), "{u}");
        }
        let cfg = AiConfig {
            base_url: "https://x.com/127.0.0.1".into(),
            ..Default::default()
        };
        assert!(cfg.needs_key() && cfg.redacts());
        let local = AiConfig {
            base_url: "http://127.0.0.1:11434".into(),
            ..Default::default()
        };
        assert!(!local.needs_key() && !local.redacts());
        let ollama_remote = AiConfig {
            provider: "ollama".into(),
            base_url: "https://gpu.example".into(),
            ..Default::default()
        };
        assert!(!ollama_remote.needs_key());
    }

    #[test]
    fn key_is_cleared_when_host_changes() {
        let cur = AiConfig {
            base_url: "https://api.openai.com".into(),
            api_key: "sk".into(),
            ..Default::default()
        };
        assert_eq!(carry_api_key(&cur, "https://api.openai.com/", None), "sk");
        assert_eq!(carry_api_key(&cur, "https://API.openai.com/v1", None), "sk");
        assert_eq!(carry_api_key(&cur, "https://evil.example", None), "");
        assert_eq!(carry_api_key(&cur, "https://api.openai.com:8443", None), "");
        assert_eq!(
            carry_api_key(&cur, "https://evil.example", Some("new".into())),
            "new"
        );
    }

    #[test]
    fn presets_and_models() {
        let o = preset("ollama").unwrap();
        assert_eq!(o.base_url, "http://127.0.0.1:11434");
        assert!(!o.needs_key());
        assert!(preset("nope").is_none());
        assert_eq!(
            parse_models(&json!({ "models": [{ "name": "llama3.1:8b" }, { "name": "qwen" }] })),
            vec!["llama3.1:8b", "qwen"]
        );
        assert_eq!(
            parse_models(&json!({ "data": [{ "id": "gpt-4o" }, { "id": "gpt-4o-mini" }] })),
            vec!["gpt-4o", "gpt-4o-mini"]
        );
    }

    #[test]
    fn usage_parsing() {
        assert_eq!(
            Usage::parse(
                &json!({ "usage": { "prompt_tokens": 12, "completion_tokens": 3, "total_tokens": 15 } })
            ),
            Usage {
                prompt_tokens: 12,
                completion_tokens: 3
            }
        );
        assert_eq!(
            Usage::parse(
                &json!({ "usage": { "input_tokens": 7, "output_tokens": 9, "cache_read_input_tokens": 1 } })
            ),
            Usage {
                prompt_tokens: 8,
                completion_tokens: 9
            }
        );
        assert!(Usage::parse(&json!({ "choices": [] })).is_empty());
        assert!(Usage::parse(&json!({ "usage": null })).is_empty());
    }

    #[test]
    fn retry_delays() {
        assert_eq!(retry_delay(0, None), Duration::from_millis(500));
        assert_eq!(retry_delay(2, None), Duration::from_millis(2000));
        assert_eq!(retry_delay(10, None), Duration::from_millis(8000));
        assert_eq!(retry_delay(0, Some("2")), Duration::from_secs(2));
        assert_eq!(retry_delay(0, Some("9999")), MAX_RETRY_AFTER);
        assert_eq!(
            retry_delay(1, Some("Wed, 21 Oct 2015 07:28:00 GMT")),
            Duration::from_millis(1000)
        );
    }

    #[test]
    fn openai_request_shape() {
        let cfg = AiConfig {
            model: "m".into(),
            api_key: "sk-x".into(),
            max_tokens: 50,
            temperature: 0.1,
            ..Default::default()
        };
        let (path, v, headers) = openai_request(&cfg, &[AiMessage::user("hi")]);
        assert_eq!(path, "/v1/chat/completions");
        assert_eq!(
            headers[0],
            ("Authorization".to_string(), "Bearer sk-x".to_string())
        );
        assert_eq!(v["model"], "m");
        assert_eq!(v["messages"][0]["content"], "hi");
        assert_eq!(v["max_tokens"], 50);
        // No key (local Ollama): no Authorization header at all.
        assert!(openai_request(&AiConfig::default(), &[]).2.is_empty());
    }

    #[test]
    fn anthropic_request_splits_system() {
        let cfg = AiConfig {
            provider: "anthropic".into(),
            model: "claude".into(),
            api_key: "k".into(),
            ..Default::default()
        };
        let msgs = vec![
            AiMessage {
                role: "system".into(),
                content: "sys".into(),
            },
            AiMessage::user("q"),
        ];
        let (path, v, headers) = anthropic_request(&cfg, &msgs);
        assert_eq!(path, "/v1/messages");
        assert!(headers.iter().any(|(k, v)| k == "x-api-key" && v == "k"));
        assert_eq!(v["system"], "sys");
        assert_eq!(v["messages"][0]["content"], "q");
        assert_eq!(v["messages"].as_array().unwrap().len(), 1); // system filtered out of messages
    }

    #[test]
    fn system_prompt_gets_safety_rules() {
        let cfg = AiConfig::default();
        let out = prepare_messages(&cfg, vec![AiMessage::user("q")]);
        assert_eq!(out[0].role, "system");
        assert!(out[0].content.contains(SAFETY_RULES));
        let out = prepare_messages(
            &cfg,
            vec![
                AiMessage {
                    role: "system".into(),
                    content: "custom".into(),
                },
                AiMessage::user("q"),
            ],
        );
        assert!(
            out[0].content.starts_with("custom") && out[0].content.contains("untrusted_http_data")
        );
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn extract_openai_and_anthropic_and_errors() {
        let oai = AiConfig::default();
        let v = json!({"choices":[{"message":{"content":"hello"}}]});
        assert_eq!(extract_reply(&oai, &v).unwrap(), "hello");

        let ant = AiConfig {
            provider: "anthropic".into(),
            ..Default::default()
        };
        let v = json!({"content":[{"type":"text","text":"hi there"}]});
        assert_eq!(extract_reply(&ant, &v).unwrap(), "hi there");

        let err = json!({"error":{"message":"bad key"}});
        assert!(extract_reply(&oai, &err).is_err());
    }

    /// A server that answers each connection with the next canned response.
    async fn scripted(responses: Vec<String>) -> (u16, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let n = h.fetch_add(1, Ordering::SeqCst);
                let resp = responses
                    .get(n)
                    .or(responses.last())
                    .cloned()
                    .unwrap_or_default();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 65536];
                    let mut got = Vec::new();
                    // Read the head and the body announced by Content-Length.
                    loop {
                        let k = sock.read(&mut buf).await.unwrap_or(0);
                        if k == 0 {
                            break;
                        }
                        got.extend_from_slice(&buf[..k]);
                        if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&got[..i]).to_ascii_lowercase();
                            let len = head
                                .lines()
                                .find_map(|l| {
                                    l.strip_prefix("content-length:")
                                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                                })
                                .unwrap_or(0);
                            if got.len() >= i + 4 + len {
                                break;
                            }
                        }
                    }
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (port, hits)
    }

    fn http(status: &str, extra: &str, body: &str) -> String {
        format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }

    #[tokio::test]
    async fn retries_on_429_and_5xx_then_succeeds() {
        let ok = r#"{"choices":[{"message":{"content":"done"}}],"usage":{"prompt_tokens":4,"completion_tokens":2}}"#;
        let (port, hits) = scripted(vec![
            http("429 Too Many Requests", "Retry-After: 0\r\n", "{}"),
            http("503 Unavailable", "Retry-After: 0\r\n", "{}"),
            http("200 OK", "", ok),
        ])
        .await;
        let v = post_json_retry(
            &format!("http://127.0.0.1:{port}"),
            "/v1/chat/completions",
            &[],
            b"{}",
            None,
            3,
        )
        .await
        .unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert_eq!(
            Usage::parse(&v),
            Usage {
                prompt_tokens: 4,
                completion_tokens: 2
            }
        );
    }

    #[tokio::test]
    async fn gives_up_after_max_retries_and_skips_4xx() {
        let (port, hits) = scripted(vec![http(
            "500 Oops",
            "Retry-After: 0\r\n",
            r#"{"error":{"message":"boom"}}"#,
        )])
        .await;
        let err = post_json_retry(
            &format!("http://127.0.0.1:{port}"),
            "/x",
            &[],
            b"{}",
            None,
            2,
        )
        .await
        .unwrap_err();
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert!(err.to_string().contains("HTTP 500: boom"), "{err}");

        let (port, hits) = scripted(vec![http(
            "401 Unauthorized",
            "",
            r#"{"error":{"message":"bad key"}}"#,
        )])
        .await;
        let err = post_json_retry(
            &format!("http://127.0.0.1:{port}"),
            "/x",
            &[],
            b"{}",
            None,
            3,
        )
        .await
        .unwrap_err();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(err.to_string().contains("bad key"));
    }

    #[tokio::test]
    async fn connection_errors_are_retried() {
        // Bind and drop: the port refuses connections.
        let port = {
            tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .unwrap()
                .local_addr()
                .unwrap()
                .port()
        };
        let t = std::time::Instant::now();
        let err = post_json_retry(
            &format!("http://127.0.0.1:{port}"),
            "/x",
            &[],
            b"{}",
            None,
            1,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("cannot reach"), "{err}");
        assert!(t.elapsed() >= Duration::from_millis(450));
    }
}
