//! Findings: notes about a request, created by users, the scanner, workflows or plugins.

use sqlx::{AssertSqlSafe, Row};

use crate::{now, Cursor, Error, Page, Project, Result};

#[derive(Debug, Clone)]
pub struct FindingRow {
    pub id: i64,
    pub request_id: i64,
    pub title: String,
    pub description: Option<String>,
    pub reporter: String,
    pub dedupe_key: Option<String>,
    pub host: String,
    pub path: String,
    pub hidden: bool,
    pub created_at: String,
    pub severity: Option<String>,
    pub status: String,
}

/// Allowed finding severities.
pub const SEVERITIES: [&str; 5] = ["info", "low", "medium", "high", "critical"];
/// Allowed finding statuses.
pub const STATUSES: [&str; 4] = ["open", "confirmed", "false_positive", "fixed"];

#[derive(Debug, Clone, Default)]
pub struct NewFinding {
    pub request_id: i64,
    pub title: String,
    pub description: Option<String>,
    pub reporter: String,
    pub dedupe_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FindingOrder {
    #[default]
    Id,
    Title,
    Host,
    Path,
    Reporter,
    CreatedAt,
}

impl FindingOrder {
    fn column(self) -> &'static str {
        match self {
            FindingOrder::Id => "id",
            FindingOrder::Title => "title",
            FindingOrder::Host => "host",
            FindingOrder::Path => "path",
            FindingOrder::Reporter => "reporter",
            FindingOrder::CreatedAt => "created_at",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FindingArgs {
    pub first: Option<i64>,
    pub last: Option<i64>,
    pub after: Option<String>,
    pub before: Option<String>,
    pub reporter: Option<String>,
    pub severity: Option<String>,
    pub order: FindingOrder,
    pub descending: bool,
    pub offset: Option<i64>,
}

fn map(row: &sqlx::sqlite::SqliteRow) -> Result<FindingRow> {
    Ok(FindingRow {
        id: row.try_get("id")?,
        request_id: row.try_get("request_id")?,
        title: row.try_get("title")?,
        description: row.try_get("description")?,
        reporter: row.try_get("reporter")?,
        dedupe_key: row.try_get("dedupe_key")?,
        host: row.try_get("host")?,
        path: row.try_get("path")?,
        hidden: row.try_get("hidden")?,
        created_at: row.try_get("created_at")?,
        severity: row.try_get("severity")?,
        status: row.try_get("status")?,
    })
}

const COLS: &str = "id, request_id, title, description, reporter, dedupe_key, host, path, hidden, created_at, severity, status";

impl Project {
    /// Insert a finding. With a dedupe key that already exists, returns `Ok(None)`.
    pub async fn insert_finding(&self, f: &NewFinding) -> Result<Option<FindingRow>> {
        self.insert_finding_with_severity(f, None).await
    }

    /// Like [`insert_finding`](Self::insert_finding), also setting the triage severity.
    pub async fn insert_finding_with_severity(
        &self,
        f: &NewFinding,
        severity: Option<&str>,
    ) -> Result<Option<FindingRow>> {
        let req = self.request(f.request_id).await?.ok_or(Error::NotFound)?;
        let res = sqlx::query(
            "INSERT INTO findings (request_id, title, description, reporter, dedupe_key, host, path, created_at, severity) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(f.request_id)
        .bind(&f.title)
        .bind(&f.description)
        .bind(&f.reporter)
        .bind(&f.dedupe_key)
        .bind(&req.host)
        .bind(&req.path)
        .bind(now())
        .bind(severity)
        .execute(&self.pool)
        .await;
        match res {
            Ok(r) => self.finding(r.last_insert_rowid()).await,
            Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn finding(&self, id: i64) -> Result<Option<FindingRow>> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {COLS} FROM findings WHERE id = ?"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(map).transpose()
    }

    pub async fn update_finding(
        &self,
        id: i64,
        title: Option<&str>,
        description: Option<&str>,
        hidden: Option<bool>,
    ) -> Result<Option<FindingRow>> {
        sqlx::query("UPDATE findings SET title = COALESCE(?, title), description = COALESCE(?, description), hidden = COALESCE(?, hidden) WHERE id = ?")
            .bind(title)
            .bind(description)
            .bind(hidden)
            .bind(id)
            .execute(&self.pool)
            .await?;
        self.finding(id).await
    }

    /// Set severity and/or status (both validated against the allowed values).
    pub async fn set_finding_triage(
        &self,
        id: i64,
        severity: Option<&str>,
        status: Option<&str>,
    ) -> Result<Option<FindingRow>> {
        if severity.is_some_and(|s| !SEVERITIES.contains(&s)) {
            return Err(Error::Conflict(format!(
                "severity must be one of {}",
                SEVERITIES.join(", ")
            )));
        }
        if status.is_some_and(|s| !STATUSES.contains(&s)) {
            return Err(Error::Conflict(format!(
                "status must be one of {}",
                STATUSES.join(", ")
            )));
        }
        sqlx::query("UPDATE findings SET severity = COALESCE(?, severity), status = COALESCE(?, status) WHERE id = ?")
            .bind(severity)
            .bind(status)
            .bind(id)
            .execute(&self.pool)
            .await?;
        self.finding(id).await
    }

    /// Delete by ids and/or reporter. Returns the deleted ids.
    pub async fn delete_findings(
        &self,
        ids: Option<&[i64]>,
        reporter: Option<&str>,
    ) -> Result<Vec<i64>> {
        let all: Vec<(i64, String)> = sqlx::query_as("SELECT id, reporter FROM findings")
            .fetch_all(&self.pool)
            .await?;
        let doomed: Vec<i64> = all
            .into_iter()
            .filter(|(id, rep)| {
                ids.is_none_or(|ids| ids.contains(id)) && reporter.is_none_or(|r| r == rep)
            })
            .map(|(id, _)| id)
            .collect();
        if ids.is_none() && reporter.is_none() {
            return Ok(Vec::new());
        }
        for id in &doomed {
            sqlx::query("DELETE FROM findings WHERE id = ?")
                .bind(id)
                .execute(&self.pool)
                .await?;
        }
        Ok(doomed)
    }

    pub async fn hide_findings(
        &self,
        ids: Option<&[i64]>,
        reporter: Option<&str>,
    ) -> Result<Vec<FindingRow>> {
        let mut out = Vec::new();
        let all: Vec<(i64, String)> = sqlx::query_as("SELECT id, reporter FROM findings")
            .fetch_all(&self.pool)
            .await?;
        for (id, rep) in all {
            if ids.is_none_or(|ids| ids.contains(&id)) && reporter.is_none_or(|r| r == rep) {
                if let Some(f) = self.update_finding(id, None, None, Some(true)).await? {
                    out.push(f);
                }
            }
        }
        Ok(out)
    }

    pub async fn finding_reporters(&self) -> Result<Vec<String>> {
        Ok(
            sqlx::query_scalar("SELECT DISTINCT reporter FROM findings ORDER BY reporter")
                .fetch_all(&self.pool)
                .await?,
        )
    }

    pub async fn findings(&self, a: &FindingArgs) -> Result<Page<FindingRow>> {
        // Always two placeholders, so the bind list lines up whether or not a reporter is given.
        let where_sql = "(? IS NULL OR reporter = ?) AND (? IS NULL OR severity = ?)";
        let rep = a.reporter.clone();
        let sev = a.severity.clone();
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM findings WHERE {where_sql}"
        )))
        .bind(rep.clone())
        .bind(rep.clone())
        .bind(sev.clone())
        .bind(sev.clone())
        .fetch_one(&self.pool)
        .await?;
        let col = a.order.column();
        let dir = if a.descending { "DESC" } else { "ASC" };
        // Offset pagination keeps arbitrary ordering simple; cursors carry the offset.
        let start = match (&a.after, &a.before, a.offset) {
            (_, _, Some(o)) => o.max(0),
            (Some(c), _, _) => Cursor::decode(c)?.id()? + 1,
            _ => 0,
        };
        let (start, limit) = match (a.first, a.last, &a.before) {
            (None, Some(l), Some(b)) => {
                let end = Cursor::decode(b)?.id()?;
                ((end - l).max(0), l.min(end))
            }
            (None, Some(l), None) => ((count - l).max(0), l),
            (f, _, _) => (start, f.unwrap_or(100)),
        };
        let rows = sqlx::query(AssertSqlSafe(format!("SELECT {COLS} FROM findings WHERE {where_sql} ORDER BY {col} {dir}, id {dir} LIMIT ? OFFSET ?")))
            .bind(rep.clone())
            .bind(rep)
            .bind(sev.clone())
            .bind(sev)
            .bind(limit.clamp(0, 5000))
            .bind(start)
            .fetch_all(&self.pool)
            .await?;
        let items = rows
            .iter()
            .enumerate()
            .map(|(i, r)| map(r).map(|f| (Cursor::from_id(start + i as i64).encode(), f)))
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
