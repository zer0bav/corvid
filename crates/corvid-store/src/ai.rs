//! AI assistant storage: saved conversations, their messages, and per-model token usage.

use sqlx::sqlite::SqliteRow;
use sqlx::Row;

use crate::{now, Project, Result};

#[derive(Debug, Clone, PartialEq)]
pub struct AiConversationRow {
    pub id: i64,
    pub title: String,
    /// `chat` or `agent`.
    pub kind: String,
    pub created_at: String,
    pub updated_at: String,
    pub message_count: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AiMessageRow {
    pub id: i64,
    pub conversation_id: i64,
    /// `system`, `user`, `assistant` or `tool`.
    pub role: String,
    pub content: String,
    /// JSON text: tool calls of an assistant turn, or `{call_id, name, is_error}` of a tool result.
    pub tool_calls: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AiUsageRow {
    pub model: String,
    pub provider: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub requests: i64,
    pub updated_at: String,
}

fn map_conv(row: &SqliteRow) -> Result<AiConversationRow> {
    Ok(AiConversationRow {
        id: row.try_get("id")?,
        title: row.try_get("title")?,
        kind: row.try_get("kind")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        message_count: row.try_get("message_count")?,
    })
}

fn map_msg(row: &SqliteRow) -> Result<AiMessageRow> {
    Ok(AiMessageRow {
        id: row.try_get("id")?,
        conversation_id: row.try_get("conversation_id")?,
        role: row.try_get("role")?,
        content: row.try_get("content")?,
        tool_calls: row.try_get("tool_calls")?,
        created_at: row.try_get("created_at")?,
    })
}

const CONV_SELECT: &str = "SELECT c.id, c.title, c.kind, c.created_at, c.updated_at, \
     (SELECT COUNT(*) FROM ai_messages m WHERE m.conversation_id = c.id) AS message_count FROM ai_conversations c";

impl Project {
    pub async fn create_ai_conversation(
        &self,
        title: &str,
        kind: &str,
    ) -> Result<AiConversationRow> {
        let ts = now();
        let id: i64 = sqlx::query_scalar("INSERT INTO ai_conversations (title, kind, created_at, updated_at) VALUES (?, ?, ?, ?) RETURNING id")
            .bind(title)
            .bind(kind)
            .bind(&ts)
            .bind(&ts)
            .fetch_one(&self.pool)
            .await?;
        self.ai_conversation(id)
            .await?
            .ok_or(crate::Error::NotFound)
    }

    /// Newest first.
    pub async fn ai_conversations(&self) -> Result<Vec<AiConversationRow>> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{CONV_SELECT} ORDER BY c.updated_at DESC, c.id DESC"
        )))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(map_conv).collect()
    }

    pub async fn ai_conversation(&self, id: i64) -> Result<Option<AiConversationRow>> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!("{CONV_SELECT} WHERE c.id = ?")))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(map_conv).transpose()
    }

    pub async fn rename_ai_conversation(
        &self,
        id: i64,
        title: &str,
    ) -> Result<Option<AiConversationRow>> {
        let n = sqlx::query("UPDATE ai_conversations SET title = ?, updated_at = ? WHERE id = ?")
            .bind(title)
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected();
        if n == 0 {
            return Ok(None);
        }
        self.ai_conversation(id).await
    }

    pub async fn delete_ai_conversation(&self, id: i64) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM ai_messages WHERE conversation_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let n = sqlx::query("DELETE FROM ai_conversations WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(n > 0)
    }

    /// Append a message and bump the conversation's `updated_at`. `None` when the conversation is gone.
    pub async fn append_ai_message(
        &self,
        conversation_id: i64,
        role: &str,
        content: &str,
        tool_calls: Option<&str>,
    ) -> Result<Option<AiMessageRow>> {
        let ts = now();
        let mut tx = self.pool.begin().await?;
        let n = sqlx::query("UPDATE ai_conversations SET updated_at = ? WHERE id = ?")
            .bind(&ts)
            .bind(conversation_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if n == 0 {
            return Ok(None);
        }
        let row = sqlx::query(
            "INSERT INTO ai_messages (conversation_id, role, content, tool_calls, created_at) VALUES (?, ?, ?, ?, ?) \
             RETURNING id, conversation_id, role, content, tool_calls, created_at",
        )
        .bind(conversation_id)
        .bind(role)
        .bind(content)
        .bind(tool_calls)
        .bind(&ts)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(map_msg(&row)?))
    }

    /// Messages of a conversation, oldest first.
    pub async fn ai_messages(&self, conversation_id: i64) -> Result<Vec<AiMessageRow>> {
        let rows = sqlx::query("SELECT id, conversation_id, role, content, tool_calls, created_at FROM ai_messages WHERE conversation_id = ? ORDER BY id ASC")
            .bind(conversation_id)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(map_msg).collect()
    }

    /// Add one call's token counts to the model's running totals.
    pub async fn add_ai_usage(
        &self,
        provider: &str,
        model: &str,
        prompt_tokens: i64,
        completion_tokens: i64,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO ai_usage (model, provider, prompt_tokens, completion_tokens, requests, updated_at) VALUES (?, ?, ?, ?, 1, ?) \
             ON CONFLICT(model) DO UPDATE SET provider = excluded.provider, prompt_tokens = prompt_tokens + excluded.prompt_tokens, \
             completion_tokens = completion_tokens + excluded.completion_tokens, requests = requests + 1, updated_at = excluded.updated_at",
        )
        .bind(model)
        .bind(provider)
        .bind(prompt_tokens)
        .bind(completion_tokens)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn ai_usage(&self) -> Result<Vec<AiUsageRow>> {
        let rows = sqlx::query("SELECT model, provider, prompt_tokens, completion_tokens, requests, updated_at FROM ai_usage ORDER BY model")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|r| {
                Ok(AiUsageRow {
                    model: r.try_get("model")?,
                    provider: r.try_get("provider")?,
                    prompt_tokens: r.try_get("prompt_tokens")?,
                    completion_tokens: r.try_get("completion_tokens")?,
                    requests: r.try_get("requests")?,
                    updated_at: r.try_get("updated_at")?,
                })
            })
            .collect()
    }

    pub async fn reset_ai_usage(&self) -> Result<()> {
        sqlx::query("DELETE FROM ai_usage")
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn conversation_crud_and_usage() {
        let dir = std::env::temp_dir().join(format!("corvid-store-ai-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = Project::open("t", &dir).await.unwrap();

        let c = p.create_ai_conversation("first", "chat").await.unwrap();
        assert_eq!(
            (c.title.as_str(), c.kind.as_str(), c.message_count),
            ("first", "chat", 0)
        );
        let a = p
            .create_ai_conversation("agent run", "agent")
            .await
            .unwrap();

        let m1 = p
            .append_ai_message(c.id, "user", "hello", None)
            .await
            .unwrap()
            .unwrap();
        let m2 = p
            .append_ai_message(c.id, "assistant", "", Some(r#"[{"id":"x"}]"#))
            .await
            .unwrap()
            .unwrap();
        assert!(m2.id > m1.id);
        assert!(p
            .append_ai_message(9999, "user", "x", None)
            .await
            .unwrap()
            .is_none());

        let msgs = p.ai_messages(c.id).await.unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1].tool_calls.as_deref(), Some(r#"[{"id":"x"}]"#));
        assert_eq!(
            p.ai_conversation(c.id)
                .await
                .unwrap()
                .unwrap()
                .message_count,
            2
        );
        assert_eq!(p.ai_conversations().await.unwrap().len(), 2);

        let r = p
            .rename_ai_conversation(a.id, "renamed")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r.title, "renamed");
        assert!(p.rename_ai_conversation(9999, "x").await.unwrap().is_none());

        assert!(p.delete_ai_conversation(c.id).await.unwrap());
        assert!(!p.delete_ai_conversation(c.id).await.unwrap());
        assert!(p.ai_messages(c.id).await.unwrap().is_empty());
        assert_eq!(p.ai_conversations().await.unwrap().len(), 1);

        p.add_ai_usage("openai", "gpt", 10, 5).await.unwrap();
        p.add_ai_usage("openai", "gpt", 1, 2).await.unwrap();
        p.add_ai_usage("anthropic", "claude", 3, 4).await.unwrap();
        let u = p.ai_usage().await.unwrap();
        assert_eq!(u.len(), 2);
        let gpt = u.iter().find(|x| x.model == "gpt").unwrap();
        assert_eq!(
            (gpt.prompt_tokens, gpt.completion_tokens, gpt.requests),
            (11, 7, 2)
        );
        p.reset_ai_usage().await.unwrap();
        assert!(p.ai_usage().await.unwrap().is_empty());

        p.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
