//! Typed JSON documents and per-project key/value settings.

use serde::de::DeserializeOwned;
use serde::Serialize;
use sqlx::Row;

use crate::{now, Error, Project, Result};

/// A JSON document kind stored in the `docs` table.
pub trait Doc: Serialize + DeserializeOwned + Send + Sync + Unpin + Clone {
    const KIND: &'static str;
}

#[derive(Debug, Clone)]
pub struct Stored<T> {
    pub id: i64,
    pub created_at: String,
    pub updated_at: String,
    pub data: T,
}

impl<T> std::ops::Deref for Stored<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.data
    }
}

fn decode<T: Doc>(row: &sqlx::sqlite::SqliteRow) -> Result<Stored<T>> {
    let data: String = row.try_get("data")?;
    Ok(Stored {
        id: row.try_get("id")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        data: serde_json::from_str(&data)
            .map_err(|e| Error::Conflict(format!("corrupt {} document: {e}", T::KIND)))?,
    })
}

impl Project {
    pub async fn docs<T: Doc>(&self) -> Result<Vec<Stored<T>>> {
        let rows = sqlx::query(
            "SELECT id, data, created_at, updated_at FROM docs WHERE kind = ? ORDER BY id",
        )
        .bind(T::KIND)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(decode).collect()
    }

    pub async fn doc<T: Doc>(&self, id: i64) -> Result<Option<Stored<T>>> {
        let row = sqlx::query(
            "SELECT id, data, created_at, updated_at FROM docs WHERE kind = ? AND id = ?",
        )
        .bind(T::KIND)
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(decode).transpose()
    }

    pub async fn insert_doc<T: Doc>(&self, v: &T) -> Result<Stored<T>> {
        let ts = now();
        let id = sqlx::query(
            "INSERT INTO docs (kind, data, created_at, updated_at) VALUES (?, ?, ?, ?)",
        )
        .bind(T::KIND)
        .bind(serde_json::to_string(v).expect("document serializes"))
        .bind(&ts)
        .bind(&ts)
        .execute(&self.pool)
        .await?
        .last_insert_rowid();
        Ok(Stored {
            id,
            created_at: ts.clone(),
            updated_at: ts,
            data: v.clone(),
        })
    }

    pub async fn update_doc<T: Doc>(&self, id: i64, v: &T) -> Result<Stored<T>> {
        let ts = now();
        let n = sqlx::query("UPDATE docs SET data = ?, updated_at = ? WHERE kind = ? AND id = ?")
            .bind(serde_json::to_string(v).expect("document serializes"))
            .bind(&ts)
            .bind(T::KIND)
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        self.doc(id).await?.ok_or(Error::NotFound)
    }

    pub async fn delete_doc<T: Doc>(&self, id: i64) -> Result<bool> {
        let n = sqlx::query("DELETE FROM docs WHERE kind = ? AND id = ?")
            .bind(T::KIND)
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok(n > 0)
    }

    pub async fn kv_get(&self, key: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT value FROM kv WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?)
    }

    pub async fn kv_set(&self, key: &str, value: Option<&str>) -> Result<()> {
        match value {
            Some(v) => {
                sqlx::query("INSERT INTO kv (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
                    .bind(key)
                    .bind(v)
                    .execute(&self.pool)
                    .await?;
            }
            None => {
                sqlx::query("DELETE FROM kv WHERE key = ?")
                    .bind(key)
                    .execute(&self.pool)
                    .await?;
            }
        }
        Ok(())
    }

    pub async fn kv_json<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        Ok(self
            .kv_get(key)
            .await?
            .and_then(|s| serde_json::from_str(&s).ok()))
    }

    pub async fn kv_set_json<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        self.kv_set(
            key,
            Some(&serde_json::to_string(value).expect("serializes")),
        )
        .await
    }
}
