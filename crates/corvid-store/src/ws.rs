//! WebSocket (duplex stream) history: streams and their messages.

use sqlx::sqlite::SqliteRow;
use sqlx::{AssertSqlSafe, Row};

use crate::requests::{Page, PageArgs};
use crate::{Cursor, Project, Result};

/// A duplex stream (WebSocket today), created from a `101` handshake.
#[derive(Debug, Clone)]
pub struct StreamRow {
    pub id: i64,
    pub host: String,
    pub port: i64,
    pub is_tls: bool,
    pub path: String,
    pub direction: String,
    pub source: String,
    pub protocol: String,
    pub request_id: Option<i64>,
    pub created_at: String,
    pub closed_at: Option<String>,
}

/// One message observed on a stream.
#[derive(Debug, Clone)]
pub struct StreamMessageRow {
    pub id: i64,
    pub stream_id: i64,
    pub direction: String,
    pub format: String,
    pub length: i64,
    pub raw_id: i64,
    pub alteration: String,
    pub edited: bool,
    pub created_at: String,
}

/// Values needed to open a stream record.
#[derive(Debug, Clone)]
pub struct NewStream {
    pub host: String,
    pub port: i64,
    pub is_tls: bool,
    pub path: String,
    pub source: String,
    pub request_id: Option<i64>,
    pub created_at: String,
}

/// Values needed to record a stream message.
#[derive(Debug, Clone)]
pub struct NewStreamMessage {
    pub stream_id: i64,
    pub direction: String,
    pub format: String,
    pub raw: Vec<u8>,
    /// Changed by the user (intercept) before being forwarded.
    pub edited: bool,
    pub created_at: String,
}

const STREAM_COLS: &str =
    "id, host, port, is_tls, path, direction, source, protocol, request_id, created_at, closed_at";

fn map_stream(row: &SqliteRow) -> Result<StreamRow> {
    Ok(StreamRow {
        id: row.try_get("id")?,
        host: row.try_get("host")?,
        port: row.try_get("port")?,
        is_tls: row.try_get("is_tls")?,
        path: row.try_get("path")?,
        direction: row.try_get("direction")?,
        source: row.try_get("source")?,
        protocol: row.try_get("protocol")?,
        request_id: row.try_get("request_id")?,
        created_at: row.try_get("created_at")?,
        closed_at: row.try_get("closed_at")?,
    })
}

const MSG_COLS: &str =
    "id, stream_id, direction, format, length, raw_id, alteration, edited, created_at";

fn map_message(row: &SqliteRow) -> Result<StreamMessageRow> {
    Ok(StreamMessageRow {
        id: row.try_get("id")?,
        stream_id: row.try_get("stream_id")?,
        direction: row.try_get("direction")?,
        format: row.try_get("format")?,
        length: row.try_get("length")?,
        raw_id: row.try_get("raw_id")?,
        alteration: row.try_get("alteration")?,
        edited: row.try_get("edited")?,
        created_at: row.try_get("created_at")?,
    })
}

/// Resolve offset-cursor pagination the same way `findings` does.
fn window(args: &PageArgs, count: i64) -> Result<(i64, i64)> {
    let start = match (&args.after, &args.before) {
        (Some(c), _) => Cursor::decode(c)?.id()? + 1,
        _ => 0,
    };
    Ok(match (args.first, args.last, &args.before) {
        (None, Some(l), Some(b)) => {
            let end = Cursor::decode(b)?.id()?;
            ((end - l).max(0), l.min(end))
        }
        (None, Some(l), None) => ((count - l).max(0), l),
        (f, _, _) => (start, f.unwrap_or(100)),
    })
}

impl Project {
    pub async fn insert_stream(&self, s: &NewStream) -> Result<i64> {
        let id = sqlx::query(
            "INSERT INTO streams (host, port, is_tls, path, source, request_id, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&s.host)
        .bind(s.port)
        .bind(s.is_tls)
        .bind(&s.path)
        .bind(&s.source)
        .bind(s.request_id)
        .bind(&s.created_at)
        .execute(&self.pool)
        .await?
        .last_insert_rowid();
        Ok(id)
    }

    pub async fn close_stream(&self, stream_id: i64, closed_at: &str) -> Result<()> {
        sqlx::query("UPDATE streams SET closed_at = ? WHERE id = ?")
            .bind(closed_at)
            .bind(stream_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn insert_stream_message(&self, m: &NewStreamMessage) -> Result<i64> {
        let mut tx = self.pool.begin().await?;
        let raw_id = Self::insert_blob(&mut tx, &m.raw).await?;
        let id = sqlx::query(
            "INSERT INTO stream_messages (stream_id, direction, format, length, raw_id, alteration, edited, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(m.stream_id)
        .bind(&m.direction)
        .bind(&m.format)
        .bind(m.raw.len() as i64)
        .bind(raw_id)
        .bind(if m.edited { "MANUAL" } else { "NONE" })
        .bind(m.edited)
        .bind(&m.created_at)
        .execute(&mut *tx)
        .await?
        .last_insert_rowid();
        tx.commit().await?;
        Ok(id)
    }

    pub async fn stream(&self, id: i64) -> Result<Option<StreamRow>> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {STREAM_COLS} FROM streams WHERE id = ?"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(map_stream).transpose()
    }

    pub async fn streams(&self, args: &PageArgs) -> Result<Page<StreamRow>> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM streams")
            .fetch_one(&self.pool)
            .await?;
        let (start, limit) = window(args, count)?;
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {STREAM_COLS} FROM streams ORDER BY id ASC LIMIT ? OFFSET ?"
        )))
        .bind(limit.clamp(0, 5000))
        .bind(start)
        .fetch_all(&self.pool)
        .await?;
        let items = rows
            .iter()
            .enumerate()
            .map(|(i, r)| map_stream(r).map(|s| (Cursor::from_id(start + i as i64).encode(), s)))
            .collect::<Result<Vec<_>>>()?;
        let end = start + items.len() as i64;
        Ok(Page {
            items,
            has_next_page: end < count,
            has_previous_page: start > 0,
            count,
        })
    }

    /// Load a stream's messages together with their payloads in one query, for
    /// in-memory filtering (StreamQL). Capped; ordered oldest-first.
    pub async fn stream_messages_with_payloads(
        &self,
        stream_id: i64,
        limit: i64,
    ) -> Result<Vec<(StreamMessageRow, Vec<u8>)>> {
        let rows = sqlx::query(
            "SELECT m.id AS id, m.stream_id AS stream_id, m.direction AS direction, m.format AS format, \
                    m.length AS length, m.raw_id AS raw_id, m.alteration AS alteration, m.edited AS edited, \
                    m.created_at AS created_at, b.data AS payload \
             FROM stream_messages m JOIN raw.blobs b ON b.id = m.raw_id \
             WHERE m.stream_id = ? ORDER BY m.id ASC LIMIT ?",
        )
        .bind(stream_id)
        .bind(limit.clamp(0, 20000))
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                let msg = map_message(r)?;
                let payload: Vec<u8> = r.try_get("payload")?;
                Ok((msg, payload))
            })
            .collect()
    }

    pub async fn stream_message(&self, id: i64) -> Result<Option<StreamMessageRow>> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {MSG_COLS} FROM stream_messages WHERE id = ?"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(map_message).transpose()
    }

    pub async fn stream_messages(
        &self,
        stream_id: i64,
        args: &PageArgs,
    ) -> Result<Page<StreamMessageRow>> {
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM stream_messages WHERE stream_id = ?")
                .bind(stream_id)
                .fetch_one(&self.pool)
                .await?;
        let (start, limit) = window(args, count)?;
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {MSG_COLS} FROM stream_messages WHERE stream_id = ? ORDER BY id ASC LIMIT ? OFFSET ?"
        )))
        .bind(stream_id)
        .bind(limit.clamp(0, 5000))
        .bind(start)
        .fetch_all(&self.pool)
        .await?;
        let items = rows
            .iter()
            .enumerate()
            .map(|(i, r)| map_message(r).map(|m| (Cursor::from_id(start + i as i64).encode(), m)))
            .collect::<Result<Vec<_>>>()?;
        let end = start + items.len() as i64;
        Ok(Page {
            items,
            has_next_page: end < count,
            has_previous_page: start > 0,
            count,
        })
    }
}
