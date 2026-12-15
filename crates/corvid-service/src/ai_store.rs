//! Saved AI conversations (chat and agent transcripts) in the current project.

use corvid_store::{AiConversationRow, AiMessageRow, Project};
use serde_json::{json, Value};

use crate::agent::{AgentItem, ToolCall};
use crate::{Error, Result, Service};

pub const KINDS: &[&str] = &["chat", "agent"];
pub const ROLES: &[&str] = &["system", "user", "assistant", "tool"];

/// A conversation with its messages.
#[derive(Debug, Clone)]
pub struct AiConversation {
    pub info: AiConversationRow,
    pub messages: Vec<AiMessageRow>,
}

impl Service {
    pub async fn ai_conversations(&self) -> Result<Vec<AiConversationRow>> {
        Ok(self.project().await?.ai_conversations().await?)
    }

    pub async fn ai_conversation(&self, id: i64) -> Result<Option<AiConversation>> {
        let p = self.project().await?;
        let Some(info) = p.ai_conversation(id).await? else {
            return Ok(None);
        };
        let messages = p.ai_messages(id).await?;
        Ok(Some(AiConversation { info, messages }))
    }

    /// `kind` is `chat` or `agent`.
    pub async fn create_ai_conversation(
        &self,
        title: &str,
        kind: &str,
    ) -> Result<AiConversationRow> {
        if !KINDS.contains(&kind) {
            return Err(Error::Invalid(format!(
                "conversation kind must be chat or agent, not {kind:?}"
            )));
        }
        let title = if title.trim().is_empty() {
            "New conversation"
        } else {
            title.trim()
        };
        Ok(self
            .project()
            .await?
            .create_ai_conversation(title, kind)
            .await?)
    }

    pub async fn rename_ai_conversation(&self, id: i64, title: &str) -> Result<AiConversationRow> {
        let row = self
            .project()
            .await?
            .rename_ai_conversation(id, title.trim())
            .await?
            .ok_or_else(|| Error::UnknownId(id.to_string()))?;
        Ok(row)
    }

    pub async fn delete_ai_conversation(&self, id: i64) -> Result<bool> {
        Ok(self.project().await?.delete_ai_conversation(id).await?)
    }

    /// Append a message. `tool_calls` is JSON text (validated) or `None`.
    pub async fn append_ai_message(
        &self,
        conversation_id: i64,
        role: &str,
        content: &str,
        tool_calls: Option<&str>,
    ) -> Result<AiMessageRow> {
        let p = self.project().await?;
        append_message_in(&p, conversation_id, role, content, tool_calls).await
    }

    /// Persist one agent transcript item.
    pub async fn agent_persist(
        &self,
        conversation_id: i64,
        item: &AgentItem,
    ) -> Result<AiMessageRow> {
        let p = self.project().await?;
        agent_persist_in(&p, conversation_id, item).await
    }

    /// Rebuild an agent transcript from a saved conversation (system messages are skipped).
    pub async fn agent_transcript(&self, conversation_id: i64) -> Result<Vec<AgentItem>> {
        let p = self.project().await?;
        agent_transcript_in(&p, conversation_id).await
    }
}

async fn append_message_in(
    project: &Project,
    conversation_id: i64,
    role: &str,
    content: &str,
    tool_calls: Option<&str>,
) -> Result<AiMessageRow> {
    if !ROLES.contains(&role) {
        return Err(Error::Invalid(format!(
            "message role must be one of {}, not {role:?}",
            ROLES.join(", ")
        )));
    }
    if let Some(t) = tool_calls {
        serde_json::from_str::<Value>(t)
            .map_err(|e| Error::Invalid(format!("toolCalls is not JSON: {e}")))?;
    }
    project
        .append_ai_message(conversation_id, role, content, tool_calls)
        .await?
        .ok_or_else(|| Error::UnknownId(conversation_id.to_string()))
}

/// Persist one agent transcript item into `project`, the project the conversation
/// lives in (which may no longer be the open one).
pub async fn agent_persist_in(
    project: &Project,
    conversation_id: i64,
    item: &AgentItem,
) -> Result<AiMessageRow> {
    let (role, content, extra) = agent_item_to_row(item);
    append_message_in(project, conversation_id, role, &content, extra.as_deref()).await
}

/// [`Service::agent_transcript`] for a given project.
pub async fn agent_transcript_in(
    project: &Project,
    conversation_id: i64,
) -> Result<Vec<AgentItem>> {
    let msgs = project.ai_messages(conversation_id).await?;
    Ok(msgs.iter().filter_map(agent_item_from_row).collect())
}

/// `(role, content, tool_calls JSON)` for an agent item.
pub fn agent_item_to_row(item: &AgentItem) -> (&'static str, String, Option<String>) {
    match item {
        AgentItem::User(t) => ("user", t.clone(), None),
        AgentItem::Assistant { text, calls } => {
            let extra = (!calls.is_empty()).then(|| {
                serde_json::to_string(
                    &calls
                        .iter()
                        .map(|c| json!({ "id": c.id, "name": c.name, "arguments": c.arguments }))
                        .collect::<Vec<_>>(),
                )
                .unwrap_or_default()
            });
            ("assistant", text.clone(), extra)
        }
        AgentItem::ToolResult {
            call_id,
            name,
            content,
            is_error,
        } => (
            "tool",
            content.clone(),
            Some(json!({ "call_id": call_id, "name": name, "is_error": is_error }).to_string()),
        ),
    }
}

pub fn agent_item_from_row(m: &AiMessageRow) -> Option<AgentItem> {
    let extra: Option<Value> = m
        .tool_calls
        .as_deref()
        .and_then(|t| serde_json::from_str(t).ok());
    match m.role.as_str() {
        "user" => Some(AgentItem::User(m.content.clone())),
        "assistant" => {
            let calls = extra
                .as_ref()
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|c| ToolCall {
                            id: c
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            name: c
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            arguments: c.get("arguments").cloned().unwrap_or_else(|| json!({})),
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(AgentItem::Assistant {
                text: m.content.clone(),
                calls,
            })
        }
        "tool" => {
            let x = extra.unwrap_or(Value::Null);
            Some(AgentItem::ToolResult {
                call_id: x
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                name: x
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                content: m.content.clone(),
                is_error: x.get("is_error").and_then(Value::as_bool).unwrap_or(false),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_items_round_trip_through_rows() {
        let items = [
            AgentItem::User("go".into()),
            AgentItem::Assistant {
                text: "ok".into(),
                calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "corvid__list_requests".into(),
                    arguments: json!({ "limit": 3 }),
                }],
            },
            AgentItem::ToolResult {
                call_id: "c1".into(),
                name: "corvid__list_requests".into(),
                content: "[]".into(),
                is_error: true,
            },
        ];
        for (n, it) in items.iter().enumerate() {
            let (role, content, extra) = agent_item_to_row(it);
            let row = AiMessageRow {
                id: n as i64,
                conversation_id: 1,
                role: role.into(),
                content,
                tool_calls: extra,
                created_at: String::new(),
            };
            let back = agent_item_from_row(&row).unwrap();
            assert_eq!(format!("{back:?}"), format!("{it:?}"));
        }
    }
}
