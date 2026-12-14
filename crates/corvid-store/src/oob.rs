//! Out-of-band (OOB) interactions (app-global): DNS/HTTP hits recorded by the
//! built-in interaction listeners, correlated to generated payloads.

use sqlx::Row;

use crate::{now, Result, Workspace};

#[derive(Debug, Clone)]
pub struct OobInteractionRow {
    pub id: i64,
    pub kind: String,
    pub correlation: String,
    pub hostname: String,
    pub remote_addr: String,
    pub detail: String,
    pub raw: String,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct NewOobInteraction {
    pub kind: String,
    pub correlation: String,
    pub hostname: String,
    pub remote_addr: String,
    pub detail: String,
    pub raw: String,
}

fn row(r: &sqlx::sqlite::SqliteRow) -> OobInteractionRow {
    OobInteractionRow {
        id: r.get("id"),
        kind: r.get("kind"),
        correlation: r.get("correlation"),
        hostname: r.get("hostname"),
        remote_addr: r.get("remote_addr"),
        detail: r.get("detail"),
        raw: r.get("raw"),
        created_at: r.get("created_at"),
    }
}

impl Workspace {
    /// Record an interaction; returns its new id.
    pub async fn insert_oob_interaction(&self, i: &NewOobInteraction) -> Result<i64> {
        let id = sqlx::query_scalar(
            "INSERT INTO oob_interactions (kind, correlation, hostname, remote_addr, detail, raw, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(&i.kind)
        .bind(&i.correlation)
        .bind(&i.hostname)
        .bind(&i.remote_addr)
        .bind(&i.detail)
        .bind(&i.raw)
        .bind(now())
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    /// Most recent interactions first, optionally filtered by `correlation`.
    pub async fn oob_interactions(
        &self,
        correlation: Option<&str>,
        limit: i64,
    ) -> Result<Vec<OobInteractionRow>> {
        let limit = limit.clamp(1, 1000);
        let rows =
            match correlation {
                Some(c) => sqlx::query(
                    "SELECT * FROM oob_interactions WHERE correlation = ? ORDER BY id DESC LIMIT ?",
                )
                .bind(c)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?,
                None => {
                    sqlx::query("SELECT * FROM oob_interactions ORDER BY id DESC LIMIT ?")
                        .bind(limit)
                        .fetch_all(&self.pool)
                        .await?
                }
            };
        Ok(rows.iter().map(row).collect())
    }

    /// Delete all interactions (optionally only those for one `correlation`). Returns the count removed.
    pub async fn clear_oob_interactions(&self, correlation: Option<&str>) -> Result<u64> {
        let n = match correlation {
            Some(c) => {
                sqlx::query("DELETE FROM oob_interactions WHERE correlation = ?")
                    .bind(c)
                    .execute(&self.pool)
                    .await?
            }
            None => {
                sqlx::query("DELETE FROM oob_interactions")
                    .execute(&self.pool)
                    .await?
            }
        };
        Ok(n.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn oob_interactions_crud() {
        let dir = std::env::temp_dir().join(format!("corvid-store-oob-{}", uuid::Uuid::new_v4()));
        let ws = Workspace::open(&dir).await.unwrap();
        for (corr, kind) in [("abc", "dns"), ("abc", "http"), ("xyz", "dns")] {
            ws.insert_oob_interaction(&NewOobInteraction {
                kind: kind.into(),
                correlation: corr.into(),
                hostname: format!("{corr}.oob.test"),
                remote_addr: "1.2.3.4:5".into(),
                detail: "A".into(),
                raw: String::new(),
            })
            .await
            .unwrap();
        }
        assert_eq!(ws.oob_interactions(None, 100).await.unwrap().len(), 3);
        assert_eq!(
            ws.oob_interactions(Some("abc"), 100).await.unwrap().len(),
            2
        );
        // Newest first.
        let all = ws.oob_interactions(None, 100).await.unwrap();
        assert_eq!(all[0].correlation, "xyz");
        assert_eq!(ws.clear_oob_interactions(Some("abc")).await.unwrap(), 2);
        assert_eq!(ws.oob_interactions(None, 100).await.unwrap().len(), 1);
        assert_eq!(ws.clear_oob_interactions(None).await.unwrap(), 1);
    }
}
