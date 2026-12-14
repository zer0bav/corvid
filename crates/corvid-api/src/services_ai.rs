// AI assistant. Included into services.rs.

use corvid_service::ai::{AiConfig, AiMessage};
use corvid_service::ai_stream::AiStreamEvent;

#[derive(SimpleObject)]
pub struct AiClientConfig {
    pub enabled: bool,
    pub provider: String,
    #[graphql(name = "baseUrl")]
    pub base_url: String,
    pub model: String,
    #[graphql(name = "maxTokens")]
    pub max_tokens: i32,
    pub temperature: f64,
    #[graphql(name = "systemPrompt")]
    pub system_prompt: String,
    /// Whether an API key is stored (the key itself is never returned).
    #[graphql(name = "hasApiKey")]
    pub has_api_key: bool,
    /// AI tools may send traffic outside the project's scopes.
    #[graphql(name = "allowOutOfScope")]
    pub allow_out_of_scope: bool,
    /// Scopes bounding AI traffic; empty = every operator scope.
    #[graphql(name = "scopeIds")]
    pub scope_ids: Vec<ID>,
    /// Redaction setting as stored: null = automatic (on for remote endpoints).
    #[graphql(name = "redactSecrets")]
    pub redact_secrets: Option<bool>,
    /// Whether secrets are redacted with the current endpoint.
    #[graphql(name = "redactsSecrets")]
    pub redacts_secrets: bool,
    #[graphql(name = "useUpstreamProxy")]
    pub use_upstream_proxy: bool,
    /// Context budget in estimated tokens (0 = default).
    #[graphql(name = "contextBudget")]
    pub context_budget: i32,
    #[graphql(name = "maxRetries")]
    pub max_retries: i32,
    /// The endpoint is on this machine (loopback IP or localhost).
    #[graphql(name = "isLocal")]
    pub is_local: bool,
}

impl AiClientConfig {
    pub fn build(c: &AiConfig) -> Self {
        AiClientConfig {
            enabled: c.enabled,
            provider: c.provider.clone(),
            base_url: c.base_url.clone(),
            model: c.model.clone(),
            max_tokens: c.max_tokens as i32,
            temperature: c.temperature as f64,
            system_prompt: c.system_prompt.clone(),
            has_api_key: !c.api_key.trim().is_empty(),
            allow_out_of_scope: c.allow_out_of_scope,
            scope_ids: c.scope_ids.iter().map(|i| gid(*i)).collect(),
            redact_secrets: c.redact_secrets,
            redacts_secrets: c.redacts(),
            use_upstream_proxy: c.use_upstream_proxy,
            context_budget: c.context_budget.min(i32::MAX as u32) as i32,
            max_retries: c.max_retries as i32,
            is_local: corvid_service::ai::is_loopback_url(&c.base_url),
        }
    }
}

#[derive(InputObject)]
pub struct SetAiConfigInput {
    pub enabled: bool,
    pub provider: String,
    #[graphql(name = "baseUrl")]
    pub base_url: String,
    pub model: String,
    #[graphql(name = "maxTokens")]
    pub max_tokens: i32,
    pub temperature: f64,
    #[graphql(name = "systemPrompt")]
    pub system_prompt: String,
    /// New API key; omit (null) to keep the stored one. The stored key is dropped when
    /// the base URL moves to another host or port.
    #[graphql(name = "apiKey")]
    pub api_key: Option<String>,
    /// Omitted fields below keep their current value.
    #[graphql(name = "allowOutOfScope")]
    pub allow_out_of_scope: Option<bool>,
    #[graphql(name = "scopeIds")]
    pub scope_ids: Option<Vec<ID>>,
    /// `true`/`false` to force; omit to keep the current setting.
    #[graphql(name = "redactSecrets")]
    pub redact_secrets: Option<bool>,
    /// Go back to automatic redaction (on for remote endpoints).
    #[graphql(name = "redactSecretsAuto")]
    pub redact_secrets_auto: Option<bool>,
    #[graphql(name = "useUpstreamProxy")]
    pub use_upstream_proxy: Option<bool>,
    #[graphql(name = "contextBudget")]
    pub context_budget: Option<i32>,
    #[graphql(name = "maxRetries")]
    pub max_retries: Option<i32>,
}

impl SetAiConfigInput {
    /// Merge the input over the current config (preserving the key when omitted and the
    /// endpoint host is unchanged).
    pub fn merge(self, current: &AiConfig) -> Result<AiConfig> {
        let scope_ids = match self.scope_ids {
            Some(ids) => ids.iter().map(parse_id).collect::<Result<Vec<_>>>()?,
            None => current.scope_ids.clone(),
        };
        let redact_secrets = if self.redact_secrets_auto == Some(true) { None } else { self.redact_secrets.or(current.redact_secrets) };
        Ok(AiConfig {
            enabled: self.enabled,
            provider: self.provider,
            api_key: corvid_service::ai::carry_api_key(current, &self.base_url, self.api_key),
            base_url: self.base_url,
            model: self.model,
            max_tokens: self.max_tokens.clamp(1, 200_000) as u32,
            temperature: self.temperature.clamp(0.0, 2.0) as f32,
            system_prompt: self.system_prompt,
            allow_out_of_scope: self.allow_out_of_scope.unwrap_or(current.allow_out_of_scope),
            scope_ids,
            redact_secrets,
            use_upstream_proxy: self.use_upstream_proxy.unwrap_or(current.use_upstream_proxy),
            context_budget: self.context_budget.map(|b| b.clamp(0, 2_000_000) as u32).unwrap_or(current.context_budget),
            max_retries: self.max_retries.map(|r| r.clamp(0, 10) as u32).unwrap_or(current.max_retries),
        })
    }
}

#[derive(SimpleObject)]
pub struct SetAiConfigPayload {
    pub config: Option<AiClientConfig>,
}

#[derive(InputObject)]
pub struct AiMessageInput {
    pub role: String,
    pub content: String,
}

impl From<AiMessageInput> for AiMessage {
    fn from(m: AiMessageInput) -> Self {
        AiMessage { role: m.role, content: m.content }
    }
}

#[derive(SimpleObject)]
pub struct AiReplyPayload {
    pub reply: String,
}

#[derive(SimpleObject)]
pub struct AiProviderPreset {
    pub provider: String,
    #[graphql(name = "baseUrl")]
    pub base_url: String,
    pub model: String,
}

#[derive(SimpleObject)]
pub struct AiModelUsage {
    pub model: String,
    pub provider: String,
    #[graphql(name = "promptTokens")]
    pub prompt_tokens: i64,
    #[graphql(name = "completionTokens")]
    pub completion_tokens: i64,
    pub requests: i64,
    #[graphql(name = "updatedAt")]
    pub updated_at: String,
}

#[derive(SimpleObject)]
pub struct AiUsage {
    #[graphql(name = "promptTokens")]
    pub prompt_tokens: i64,
    #[graphql(name = "completionTokens")]
    pub completion_tokens: i64,
    pub requests: i64,
    pub models: Vec<AiModelUsage>,
}

impl AiUsage {
    pub fn build(t: &corvid_service::ai::AiUsageTotals) -> Self {
        AiUsage {
            prompt_tokens: t.prompt_tokens,
            completion_tokens: t.completion_tokens,
            requests: t.requests,
            models: t
                .models
                .iter()
                .map(|m| AiModelUsage {
                    model: m.model.clone(),
                    provider: m.provider.clone(),
                    prompt_tokens: m.prompt_tokens,
                    completion_tokens: m.completion_tokens,
                    requests: m.requests,
                    updated_at: m.updated_at.clone(),
                })
                .collect(),
        }
    }
}

#[derive(SimpleObject)]
pub struct AiConversationMessage {
    pub id: ID,
    /// `system`, `user`, `assistant` or `tool`.
    pub role: String,
    pub content: String,
    /// JSON text: an assistant turn's tool calls, or `{call_id, name, is_error}` of a tool result.
    #[graphql(name = "toolCalls")]
    pub tool_calls: Option<String>,
    #[graphql(name = "createdAt")]
    pub created_at: String,
}

impl AiConversationMessage {
    fn build(m: &corvid_store::AiMessageRow) -> Self {
        AiConversationMessage { id: gid(m.id), role: m.role.clone(), content: m.content.clone(), tool_calls: m.tool_calls.clone(), created_at: m.created_at.clone() }
    }
}

#[derive(SimpleObject)]
pub struct AiConversation {
    pub id: ID,
    pub title: String,
    /// `chat` or `agent`.
    pub kind: String,
    #[graphql(name = "createdAt")]
    pub created_at: String,
    #[graphql(name = "updatedAt")]
    pub updated_at: String,
    #[graphql(name = "messageCount")]
    pub message_count: i32,
    /// Filled by `aiConversation(id)`; empty in lists.
    pub messages: Vec<AiConversationMessage>,
}

impl AiConversation {
    fn build(c: &corvid_store::AiConversationRow, messages: &[corvid_store::AiMessageRow]) -> Self {
        AiConversation {
            id: gid(c.id),
            title: c.title.clone(),
            kind: c.kind.clone(),
            created_at: c.created_at.clone(),
            updated_at: c.updated_at.clone(),
            message_count: c.message_count as i32,
            messages: messages.iter().map(AiConversationMessage::build).collect(),
        }
    }
}

#[derive(SimpleObject)]
pub struct AiConversationPayload {
    pub conversation: Option<AiConversation>,
}

#[derive(SimpleObject)]
pub struct AppendAiMessagePayload {
    pub message: Option<AiConversationMessage>,
}

#[derive(SimpleObject)]
pub struct DeleteAiConversationPayload {
    #[graphql(name = "deletedId")]
    pub deleted_id: Option<ID>,
}

#[derive(SimpleObject)]
pub struct AiSuggestHttpqlPayload {
    /// A query that parses as HTTPQL.
    pub query: String,
}

#[derive(SimpleObject)]
pub struct AiSuggestTamperRulePayload {
    /// The suggested rule as JSON (`TamperRule`: name, section, operation, condition,
    /// sources, enabled=false, collection_id=0). Not saved.
    pub rule: String,
}

#[derive(SimpleObject)]
pub struct AiFindingTriage {
    #[graphql(name = "findingId")]
    pub finding_id: ID,
    /// `info`, `low`, `medium`, `high` or `critical`.
    pub severity: String,
    /// 0 (surely real) to 1 (surely a false positive).
    #[graphql(name = "falsePositiveLikelihood")]
    pub false_positive_likelihood: f64,
    pub rationale: String,
}

#[derive(SimpleObject)]
pub struct AiTriageFindingsPayload {
    pub triage: Vec<AiFindingTriage>,
}

#[derive(SimpleObject)]
pub struct AiReportPayload {
    pub markdown: String,
}

#[derive(SimpleObject)]
pub struct ResetAiUsagePayload {
    pub success: bool,
}

/// One event of `aiChatStream`: text deltas, then a final event with `done` (or `error`).
#[derive(SimpleObject)]
pub struct AiChatStreamEvent {
    pub delta: Option<String>,
    pub done: bool,
    /// The whole reply, on the final event.
    pub text: Option<String>,
    pub error: Option<String>,
    #[graphql(name = "promptTokens")]
    pub prompt_tokens: Option<i64>,
    #[graphql(name = "completionTokens")]
    pub completion_tokens: Option<i64>,
}

impl From<AiStreamEvent> for AiChatStreamEvent {
    fn from(e: AiStreamEvent) -> Self {
        let empty = AiChatStreamEvent { delta: None, done: false, text: None, error: None, prompt_tokens: None, completion_tokens: None };
        match e {
            AiStreamEvent::Delta(d) => AiChatStreamEvent { delta: Some(d), ..empty },
            AiStreamEvent::Done { text, usage } => AiChatStreamEvent { done: true, text: Some(text), prompt_tokens: Some(usage.prompt_tokens), completion_tokens: Some(usage.completion_tokens), ..empty },
            AiStreamEvent::Error(err) => AiChatStreamEvent { done: true, error: Some(err), ..empty },
        }
    }
}

#[derive(Default)]
pub struct AiSubscription;

#[async_graphql::Subscription]
impl AiSubscription {
    /// Stream a chat reply. Ends after the `done` event.
    async fn ai_chat_stream(&self, ctx: &Context<'_>, messages: Vec<AiMessageInput>) -> Result<impl futures::Stream<Item = AiChatStreamEvent>> {
        use futures::StreamExt;
        let msgs = messages.into_iter().map(Into::into).collect();
        let rx = service(ctx).ai_chat_stream(msgs).await.map_err(svc)?;
        Ok(tokio_stream::wrappers::UnboundedReceiverStream::new(rx).map(AiChatStreamEvent::from))
    }
}
