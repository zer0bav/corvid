// AI assistant. Included into services.rs.

use corvid_service::ai::{AiConfig, AiMessage};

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
    /// New API key; omit (null) to keep the stored one.
    #[graphql(name = "apiKey")]
    pub api_key: Option<String>,
}

impl SetAiConfigInput {
    /// Merge the input over the current config (preserving the key when omitted).
    pub fn merge(self, current: &AiConfig) -> AiConfig {
        AiConfig {
            enabled: self.enabled,
            provider: self.provider,
            base_url: self.base_url,
            model: self.model,
            max_tokens: self.max_tokens.clamp(1, 200_000) as u32,
            temperature: self.temperature.clamp(0.0, 2.0) as f32,
            system_prompt: self.system_prompt,
            api_key: match self.api_key {
                Some(k) => k,
                None => current.api_key.clone(),
            },
        }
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
