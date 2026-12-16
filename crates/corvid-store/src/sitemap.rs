//! Aggregations used to build the sitemap tree.

use crate::{Project, Result};

#[derive(Debug, Clone)]
pub struct SitemapHost {
    pub host: String,
    pub port: i64,
    pub is_tls: bool,
    pub count: i64,
}

#[derive(Debug, Clone)]
pub struct SitemapPath {
    pub path: String,
    pub method: String,
    pub latest_id: i64,
    pub count: i64,
    pub status: Option<i64>,
}

impl Project {
    pub async fn sitemap_hosts(&self) -> Result<Vec<SitemapHost>> {
        let rows: Vec<(String, i64, bool, i64)> =
            sqlx::query_as("SELECT host, port, is_tls, COUNT(*) FROM requests GROUP BY host, port, is_tls ORDER BY host, port")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows
            .into_iter()
            .map(|(host, port, is_tls, count)| SitemapHost {
                host,
                port,
                is_tls,
                count,
            })
            .collect())
    }

    pub async fn sitemap_paths(
        &self,
        host: &str,
        port: i64,
        is_tls: bool,
    ) -> Result<Vec<SitemapPath>> {
        let rows: Vec<(String, String, i64, i64, Option<i64>)> = sqlx::query_as(
            // Group first, then look up the latest response: an aggregate inside the
            // correlated subquery is rejected by SQLite ("misuse of aggregate").
            "SELECT g.path, g.method, g.latest, g.cnt, \
             (SELECT s.status_code FROM requests r2 JOIN responses s ON s.id = r2.response_id WHERE r2.id = g.latest) \
             FROM (SELECT path, method, MAX(id) AS latest, COUNT(*) AS cnt FROM requests \
                   WHERE host = ? AND port = ? AND is_tls = ? GROUP BY path, method) g \
             ORDER BY g.path, g.method",
        )
        .bind(host)
        .bind(port)
        .bind(is_tls)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(path, method, latest_id, count, status)| SitemapPath {
                path,
                method,
                latest_id,
                count,
                status,
            })
            .collect())
    }
}
