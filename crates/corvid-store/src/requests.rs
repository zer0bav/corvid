use corvid_core::{NewRequest, NewResponse};
use corvid_httpql::sql::{compile, format_date, Param};
use sqlx::sqlite::{SqliteArguments, SqliteRow};
use sqlx::{Arguments, AssertSqlSafe, Row};

// All dynamic SQL in this module is assembled from fixed column names and `?`
// placeholders produced by `corvid_httpql::sql`; user values are always bound.

use crate::{Cursor, Error, Project, Result};

#[derive(Debug, Clone)]
pub struct ResponseRow {
    pub id: i64,
    pub status_code: i64,
    pub length: i64,
    pub roundtrip_time: i64,
    pub alteration: String,
    pub edited: bool,
    pub raw_id: i64,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct RequestRow {
    pub id: i64,
    pub host: String,
    pub port: i64,
    pub is_tls: bool,
    pub method: String,
    pub path: String,
    pub query: String,
    pub file_extension: String,
    pub length: i64,
    pub source: String,
    pub alteration: String,
    pub edited: bool,
    pub parent_id: Option<i64>,
    pub raw_id: i64,
    pub created_at: String,
    pub color: Option<String>,
    pub annotation: Option<String>,
    pub response: Option<ResponseRow>,
}

#[derive(Debug, Clone, Default)]
pub struct PageArgs {
    pub first: Option<i64>,
    pub last: Option<i64>,
    pub after: Option<String>,
    pub before: Option<String>,
    /// HTTPQL source.
    pub filter: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Page<T> {
    pub items: Vec<(String, T)>,
    pub has_next_page: bool,
    pub has_previous_page: bool,
    pub count: i64,
}

impl<T> Page<T> {
    pub fn start_cursor(&self) -> Option<String> {
        self.items.first().map(|(c, _)| c.clone())
    }
    pub fn end_cursor(&self) -> Option<String> {
        self.items.last().map(|(c, _)| c.clone())
    }
}

const DEFAULT_PAGE: i64 = 100;
const MAX_PAGE: i64 = 5000;

const SELECT: &str = "SELECT r.id, r.host, r.port, r.is_tls, r.method, r.path, r.query, r.file_extension, \
    r.length, r.source, r.alteration, r.edited, r.parent_id, r.raw_id, r.created_at, \
    m.color, m.annotation, \
    s.id AS s_id, s.status_code, s.length AS s_length, s.roundtrip_time, s.alteration AS s_alteration, \
    s.edited AS s_edited, s.raw_id AS s_raw_id, s.created_at AS s_created_at \
    FROM requests r \
    LEFT JOIN responses s ON s.id = r.response_id \
    LEFT JOIN requests_metadata m ON m.request_id = r.id";

fn map_row(row: &SqliteRow) -> Result<RequestRow> {
    let s_id: Option<i64> = row.try_get("s_id")?;
    let response = match s_id {
        None => None,
        Some(id) => Some(ResponseRow {
            id,
            status_code: row.try_get("status_code")?,
            length: row.try_get("s_length")?,
            roundtrip_time: row.try_get("roundtrip_time")?,
            alteration: row.try_get("s_alteration")?,
            edited: row.try_get("s_edited")?,
            raw_id: row.try_get("s_raw_id")?,
            created_at: row.try_get("s_created_at")?,
        }),
    };
    Ok(RequestRow {
        id: row.try_get("id")?,
        host: row.try_get("host")?,
        port: row.try_get("port")?,
        is_tls: row.try_get("is_tls")?,
        method: row.try_get("method")?,
        path: row.try_get("path")?,
        query: row.try_get("query")?,
        file_extension: row.try_get("file_extension")?,
        length: row.try_get("length")?,
        source: row.try_get("source")?,
        alteration: row.try_get("alteration")?,
        edited: row.try_get("edited")?,
        parent_id: row.try_get("parent_id")?,
        raw_id: row.try_get("raw_id")?,
        created_at: row.try_get("created_at")?,
        color: row.try_get("color")?,
        annotation: row.try_get("annotation")?,
        response,
    })
}

fn bind(args: &mut SqliteArguments, params: &[Param]) -> Result<()> {
    for p in params {
        let r = match p {
            Param::Text(s) => args.add(s.clone()),
            Param::Int(n) => args.add(*n),
        };
        r.map_err(|e| Error::Db(sqlx::Error::Encode(e)))?;
    }
    Ok(())
}

impl Project {
    pub(crate) async fn insert_blob(conn: &mut sqlx::SqliteConnection, data: &[u8]) -> Result<i64> {
        Ok(sqlx::query("INSERT INTO raw.blobs (data) VALUES (?)")
            .bind(data)
            .execute(conn)
            .await?
            .last_insert_rowid())
    }

    pub async fn insert_request(&self, r: &NewRequest) -> Result<i64> {
        let mut tx = self.pool.begin().await?;
        let raw_id = Self::insert_blob(&mut tx, &r.raw).await?;
        let id = sqlx::query(
            "INSERT INTO requests (host, port, is_tls, method, path, query, file_extension, length, source, alteration, edited, raw_id, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&r.host)
        .bind(r.port as i64)
        .bind(r.is_tls)
        .bind(&r.method)
        .bind(&r.path)
        .bind(&r.query)
        .bind(corvid_core::file_extension(&r.path))
        .bind(r.raw.len() as i64)
        .bind(r.source.as_str())
        .bind(r.alteration.as_str())
        .bind(r.alteration != corvid_core::Alteration::None)
        .bind(raw_id)
        .bind(format_date(&r.created_at))
        .execute(&mut *tx)
        .await?
        .last_insert_rowid();
        tx.commit().await?;
        Ok(id)
    }

    pub async fn insert_response(&self, request_id: i64, r: &NewResponse) -> Result<i64> {
        let mut tx = self.pool.begin().await?;
        let raw_id = Self::insert_blob(&mut tx, &r.raw).await?;
        let id = sqlx::query(
            "INSERT INTO responses (status_code, length, roundtrip_time, alteration, edited, raw_id, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(r.status_code as i64)
        .bind(r.raw.len() as i64)
        .bind(r.roundtrip_ms)
        .bind(r.alteration.as_str())
        .bind(r.alteration != corvid_core::Alteration::None)
        .bind(raw_id)
        .bind(format_date(&r.created_at))
        .execute(&mut *tx)
        .await?
        .last_insert_rowid();
        let n = sqlx::query("UPDATE requests SET response_id = ? WHERE id = ?")
            .bind(id)
            .bind(request_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        tx.commit().await?;
        Ok(id)
    }

    pub async fn request(&self, id: i64) -> Result<Option<RequestRow>> {
        let row = sqlx::query(AssertSqlSafe(format!("{SELECT} WHERE r.id = ?")))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(map_row).transpose()
    }

    pub async fn request_by_response(&self, response_id: i64) -> Result<Option<RequestRow>> {
        let row = sqlx::query(AssertSqlSafe(format!("{SELECT} WHERE r.response_id = ?")))
            .bind(response_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(map_row).transpose()
    }

    pub async fn set_request_metadata(
        &self,
        id: i64,
        color: Option<&str>,
        annotation: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO requests_metadata (request_id, color, annotation) VALUES (?, ?, ?) \
             ON CONFLICT(request_id) DO UPDATE SET color = excluded.color, annotation = excluded.annotation",
        )
        .bind(id)
        .bind(color)
        .bind(annotation)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Set only the free-text note (annotation) on a request, preserving its color.
    pub async fn set_request_note(&self, id: i64, note: Option<&str>) -> Result<()> {
        sqlx::query(
            "INSERT INTO requests_metadata (request_id, color, annotation) VALUES (?, NULL, ?) \
             ON CONFLICT(request_id) DO UPDATE SET annotation = excluded.annotation",
        )
        .bind(id)
        .bind(note)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Whether request `id` matches an HTTPQL filter (used for subscriptions).
    pub async fn request_matches(
        &self,
        id: i64,
        filter: &str,
        presets: &(dyn Fn(&str) -> Option<String> + Sync),
    ) -> Result<bool> {
        let args = PageArgs {
            first: Some(1),
            filter: Some(format!("row.id.eq:{id} AND ({filter})")),
            ..Default::default()
        };
        Ok(!self.requests(&args, presets).await?.items.is_empty())
    }

    /// Approximate on-disk size of the project in bytes.
    pub fn size(&self) -> u64 {
        std::fs::read_dir(&self.dir)
            .map(|d| {
                d.flatten()
                    .filter_map(|e| e.metadata().ok())
                    .map(|m| m.len())
                    .sum()
            })
            .unwrap_or(0)
    }

    /// List requests in ascending id order with Relay-style pagination and an HTTPQL filter.
    /// `presets` resolves `preset:"name"` references.
    pub async fn requests(
        &self,
        args: &PageArgs,
        presets: &(dyn Fn(&str) -> Option<String> + Sync),
    ) -> Result<Page<RequestRow>> {
        let (filter_sql, filter_params) = match args
            .filter
            .as_deref()
            .map(corvid_httpql::parse)
            .transpose()?
            .flatten()
        {
            Some(expr) => {
                let s = compile(&expr, presets)?;
                (s.where_clause, s.params)
            }
            None => ("1".to_string(), Vec::new()),
        };

        let mut count_args = SqliteArguments::default();
        bind(&mut count_args, &filter_params)?;
        let count: i64 = sqlx::query_scalar_with(
            AssertSqlSafe(format!("SELECT COUNT(*) FROM requests r LEFT JOIN responses s ON s.id = r.response_id WHERE {filter_sql}")),
            count_args,
        )
        .fetch_one(&self.pool)
        .await?;

        let mut conds = vec![filter_sql];
        let mut params = filter_params;
        if let Some(c) = &args.after {
            conds.push("r.id > ?".into());
            params.push(Param::Int(Cursor::decode(c)?.id()?));
        }
        if let Some(c) = &args.before {
            conds.push("r.id < ?".into());
            params.push(Param::Int(Cursor::decode(c)?.id()?));
        }
        let backwards = args.last.is_some() && args.first.is_none();
        let limit = if backwards { args.last } else { args.first }
            .unwrap_or(DEFAULT_PAGE)
            .clamp(0, MAX_PAGE);
        params.push(Param::Int(limit + 1));

        let sql = format!(
            "{SELECT} WHERE {} ORDER BY r.id {} LIMIT ?",
            conds.join(" AND "),
            if backwards { "DESC" } else { "ASC" }
        );
        let mut q_args = SqliteArguments::default();
        bind(&mut q_args, &params)?;
        let rows = sqlx::query_with(AssertSqlSafe(sql), q_args)
            .fetch_all(&self.pool)
            .await?;
        let more = rows.len() as i64 > limit;
        let mut items = rows
            .iter()
            .take(limit as usize)
            .map(|r| map_row(r).map(|row| (Cursor::from_id(row.id).encode(), row)))
            .collect::<Result<Vec<_>>>()?;
        if backwards {
            items.reverse();
        }
        Ok(Page {
            items,
            has_next_page: if backwards {
                args.before.is_some()
            } else {
                more
            },
            has_previous_page: if backwards {
                more
            } else {
                args.after.is_some()
            },
            count,
        })
    }
}
