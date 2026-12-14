//! Upstream proxies (app-global): outbound connections can be chained through them.

use sqlx::Row;

use crate::{now, Error, Result, Workspace};

#[derive(Debug, Clone)]
pub struct UpstreamProxyRow {
    pub id: i64,
    pub kind: String,
    pub enabled: bool,
    pub host: String,
    pub port: i64,
    pub is_tls: bool,
    pub sni: Option<String>,
    pub include_dns: bool,
    pub auth_user: Option<String>,
    pub auth_pass: Option<String>,
    /// JSON array strings as stored.
    pub allowlist: String,
    pub denylist: String,
    pub rank: f64,
}

#[derive(Debug, Clone)]
pub struct NewUpstreamProxy {
    pub kind: String,
    pub enabled: bool,
    pub host: String,
    pub port: i64,
    pub is_tls: bool,
    pub sni: Option<String>,
    pub include_dns: bool,
    pub auth_user: Option<String>,
    pub auth_pass: Option<String>,
    pub allowlist: String,
    pub denylist: String,
}

fn row(r: &sqlx::sqlite::SqliteRow) -> UpstreamProxyRow {
    UpstreamProxyRow {
        id: r.get("id"),
        kind: r.get("kind"),
        enabled: r.get::<i64, _>("enabled") != 0,
        host: r.get("host"),
        port: r.get("port"),
        is_tls: r.get::<i64, _>("is_tls") != 0,
        sni: r.get("sni"),
        include_dns: r.get::<i64, _>("include_dns") != 0,
        auth_user: r.get("auth_user"),
        auth_pass: r.get("auth_pass"),
        allowlist: r.get("allowlist"),
        denylist: r.get("denylist"),
        rank: r.get("rank"),
    }
}

impl Workspace {
    pub async fn upstream_proxies(&self) -> Result<Vec<UpstreamProxyRow>> {
        let rows = sqlx::query("SELECT * FROM upstream_proxies ORDER BY rank, id")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.iter().map(row).collect())
    }

    pub async fn upstream_proxy(&self, id: i64) -> Result<Option<UpstreamProxyRow>> {
        let r = sqlx::query("SELECT * FROM upstream_proxies WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(r.as_ref().map(row))
    }

    pub async fn create_upstream_proxy(&self, p: &NewUpstreamProxy) -> Result<UpstreamProxyRow> {
        // New proxies get the next rank (applied last).
        let next_rank: f64 = sqlx::query_scalar(
            "SELECT CAST(COALESCE(MAX(rank), 0.0) + 1.0 AS REAL) FROM upstream_proxies",
        )
        .fetch_one(&self.pool)
        .await?;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO upstream_proxies (kind, enabled, host, port, is_tls, sni, include_dns, auth_user, auth_pass, allowlist, denylist, rank, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(&p.kind)
        .bind(p.enabled as i64)
        .bind(&p.host)
        .bind(p.port)
        .bind(p.is_tls as i64)
        .bind(&p.sni)
        .bind(p.include_dns as i64)
        .bind(&p.auth_user)
        .bind(&p.auth_pass)
        .bind(&p.allowlist)
        .bind(&p.denylist)
        .bind(next_rank)
        .bind(now())
        .fetch_one(&self.pool)
        .await?;
        self.upstream_proxy(id).await?.ok_or(Error::NotFound)
    }

    pub async fn set_upstream_proxy_enabled(
        &self,
        id: i64,
        enabled: bool,
    ) -> Result<Option<UpstreamProxyRow>> {
        let n = sqlx::query("UPDATE upstream_proxies SET enabled = ? WHERE id = ?")
            .bind(enabled as i64)
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected();
        if n == 0 {
            return Ok(None);
        }
        self.upstream_proxy(id).await
    }

    pub async fn delete_upstream_proxy(&self, id: i64) -> Result<bool> {
        let n = sqlx::query("DELETE FROM upstream_proxies WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok(n > 0)
    }
}
