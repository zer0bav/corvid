//! Hosted files: named blobs the proxy serves at `/files/<name>`.

use sqlx::sqlite::SqliteRow;
use sqlx::{AssertSqlSafe, Row};

use crate::{Error, Project, Result};

#[derive(Debug, Clone)]
pub struct HostedFileRow {
    pub id: i64,
    pub name: String,
    pub content_id: i64,
    pub size: i64,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

const COLS: &str = "id, name, content_id, size, status, created_at, updated_at";

fn map(row: &SqliteRow) -> Result<HostedFileRow> {
    Ok(HostedFileRow {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        content_id: row.try_get("content_id")?,
        size: row.try_get("size")?,
        status: row.try_get("status")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

impl Project {
    /// Create or replace a hosted file by name; returns the stored row.
    pub async fn upsert_hosted_file(
        &self,
        name: &str,
        content: &[u8],
        now: &str,
    ) -> Result<HostedFileRow> {
        let mut tx = self.pool.begin().await?;
        let content_id = Self::insert_blob(&mut tx, content).await?;
        sqlx::query(
            "INSERT INTO hosted_files (name, content_id, size, status, created_at, updated_at) \
             VALUES (?, ?, ?, 'READY', ?, ?) \
             ON CONFLICT(name) DO UPDATE SET content_id = excluded.content_id, size = excluded.size, \
             status = 'READY', updated_at = excluded.updated_at",
        )
        .bind(name)
        .bind(content_id)
        .bind(content.len() as i64)
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.hosted_file_by_name(name).await?.ok_or(Error::NotFound)
    }

    pub async fn hosted_files(&self) -> Result<Vec<HostedFileRow>> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {COLS} FROM hosted_files ORDER BY name ASC"
        )))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(map).collect()
    }

    pub async fn hosted_file(&self, id: i64) -> Result<Option<HostedFileRow>> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {COLS} FROM hosted_files WHERE id = ?"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(map).transpose()
    }

    pub async fn hosted_file_by_name(&self, name: &str) -> Result<Option<HostedFileRow>> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {COLS} FROM hosted_files WHERE name = ?"
        )))
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(map).transpose()
    }

    pub async fn rename_hosted_file(
        &self,
        id: i64,
        name: &str,
        now: &str,
    ) -> Result<Option<HostedFileRow>> {
        let n = sqlx::query("UPDATE hosted_files SET name = ?, updated_at = ? WHERE id = ?")
            .bind(name)
            .bind(now)
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected();
        if n == 0 {
            return Ok(None);
        }
        self.hosted_file(id).await
    }

    /// Delete a hosted file; returns true if a row was removed.
    pub async fn delete_hosted_file(&self, id: i64) -> Result<bool> {
        let n = sqlx::query("DELETE FROM hosted_files WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok(n > 0)
    }
}
