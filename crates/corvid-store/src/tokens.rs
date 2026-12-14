use chrono::{Duration, Utc};
use corvid_httpql::sql::format_date;

use crate::{now, Error, Result, Workspace};

#[derive(Debug, Clone)]
pub struct Token {
    pub access_token: String,
    pub refresh_token: String,
    pub kind: String,
    pub expires_at: String,
}

pub const ACCESS_TTL_DAYS: i64 = 7;

fn random_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

impl Workspace {
    pub async fn issue_token(&self, kind: &str) -> Result<Token> {
        let t = Token {
            access_token: random_token(),
            refresh_token: random_token(),
            kind: kind.to_string(),
            expires_at: format_date(&(Utc::now() + Duration::days(ACCESS_TTL_DAYS))),
        };
        sqlx::query("INSERT INTO auth_tokens (access_token, refresh_token, kind, expires_at, created_at) VALUES (?, ?, ?, ?, ?)")
            .bind(&t.access_token)
            .bind(&t.refresh_token)
            .bind(&t.kind)
            .bind(&t.expires_at)
            .bind(now())
            .execute(&self.pool)
            .await?;
        Ok(t)
    }

    pub async fn token_valid(&self, access_token: &str) -> Result<bool> {
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM auth_tokens WHERE access_token = ? AND expires_at > ?",
        )
        .bind(access_token)
        .bind(now())
        .fetch_one(&self.pool)
        .await?;
        Ok(n > 0)
    }

    /// Exchange a refresh token for a new token pair (the old pair is revoked).
    pub async fn refresh_token(&self, refresh_token: &str) -> Result<Token> {
        let kind: String =
            sqlx::query_scalar("DELETE FROM auth_tokens WHERE refresh_token = ? RETURNING kind")
                .bind(refresh_token)
                .fetch_optional(&self.pool)
                .await?
                .ok_or(Error::NotFound)?;
        self.issue_token(&kind).await
    }

    pub async fn revoke_token(&self, access_token: &str) -> Result<()> {
        sqlx::query("DELETE FROM auth_tokens WHERE access_token = ?")
            .bind(access_token)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
