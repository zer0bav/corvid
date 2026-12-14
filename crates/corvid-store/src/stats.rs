//! Aggregate statistics over the current project's traffic, for the dashboard.

use sqlx::Row;

use crate::{Project, Result};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RequestStats {
    pub total: i64,
    pub with_response: i64,
    /// `("2xx", n)`, `("3xx", n)`, … plus `("none", n)` for responseless requests.
    pub status_classes: Vec<(String, i64)>,
    /// Request method counts, most frequent first.
    pub methods: Vec<(String, i64)>,
    /// Busiest hosts, most requests first (capped).
    pub top_hosts: Vec<(String, i64)>,
    /// TLS vs. plaintext request split.
    pub tls: i64,
    pub plaintext: i64,
    /// Mean response round-trip time in milliseconds.
    pub avg_roundtrip_ms: f64,
    /// Request counts by source (`INTERCEPT`, `REPLAY`, `AUTOMATE`, …), most first.
    pub sources: Vec<(String, i64)>,
    /// Busiest `host` + `path` pairs, most requests first (capped).
    pub top_paths: Vec<(String, i64)>,
    /// Slowest responses, slowest first (capped).
    pub slowest: Vec<SlowRequest>,
    /// Total request / response bytes.
    pub request_bytes: i64,
    pub response_bytes: i64,
    /// Request counts over time: `TIMELINE_BUCKETS` equal slices of the most
    /// recent activity window (1, 5, 15 or 60 minutes, oldest first).
    pub timeline: Vec<u32>,
    /// RFC 3339 bounds of the timeline window.
    pub first_seen: Option<String>,
    pub last_seen: Option<String>,
}

/// Number of slices in [`RequestStats::timeline`].
pub const TIMELINE_BUCKETS: usize = 48;

/// One entry in [`RequestStats::slowest`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SlowRequest {
    pub id: i64,
    pub method: String,
    pub host: String,
    pub path: String,
    pub status: i64,
    pub roundtrip_ms: i64,
}

impl Project {
    pub async fn request_stats(&self) -> Result<RequestStats> {
        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM requests")
            .fetch_one(&self.pool)
            .await?;
        let with_response: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM requests WHERE response_id IS NOT NULL")
                .fetch_one(&self.pool)
                .await?;
        let tls: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM requests WHERE is_tls = 1")
            .fetch_one(&self.pool)
            .await?;
        let plaintext = total - tls;
        let avg_roundtrip_ms: f64 = sqlx::query_scalar::<_, Option<f64>>(
            "SELECT AVG(roundtrip_time) FROM responses r JOIN requests q ON q.response_id = r.id",
        )
        .fetch_one(&self.pool)
        .await?
        .unwrap_or(0.0);

        // Status classes (2xx..5xx + "1xx"/"other"), plus a synthetic "none".
        let class_rows = sqlx::query(
            "SELECT (r.status_code / 100) AS cls, COUNT(*) AS n \
             FROM responses r JOIN requests q ON q.response_id = r.id \
             GROUP BY cls ORDER BY cls",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut status_classes: Vec<(String, i64)> = class_rows
            .iter()
            .map(|row| {
                let cls: i64 = row.get("cls");
                let n: i64 = row.get("n");
                let label = match cls {
                    1 => "1xx".to_string(),
                    2 => "2xx".to_string(),
                    3 => "3xx".to_string(),
                    4 => "4xx".to_string(),
                    5 => "5xx".to_string(),
                    _ => "other".to_string(),
                };
                (label, n)
            })
            .collect();
        let no_response = total - with_response;
        if no_response > 0 {
            status_classes.push(("none".to_string(), no_response));
        }

        let methods = sqlx::query(
            "SELECT method, COUNT(*) AS n FROM requests GROUP BY method ORDER BY n DESC",
        )
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|r| (r.get::<String, _>("method"), r.get::<i64, _>("n")))
        .collect();

        let top_hosts = sqlx::query(
            "SELECT host, COUNT(*) AS n FROM requests GROUP BY host ORDER BY n DESC LIMIT 8",
        )
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|r| (r.get::<String, _>("host"), r.get::<i64, _>("n")))
        .collect();

        let sources = sqlx::query(
            "SELECT source, COUNT(*) AS n FROM requests GROUP BY source ORDER BY n DESC",
        )
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|r| (r.get::<String, _>("source"), r.get::<i64, _>("n")))
        .collect();

        let top_paths = sqlx::query("SELECT host || path AS hp, COUNT(*) AS n FROM requests GROUP BY hp ORDER BY n DESC LIMIT 8")
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|r| (r.get::<String, _>("hp"), r.get::<i64, _>("n")))
            .collect();

        let slowest = sqlx::query(
            "SELECT q.id, q.method, q.host, q.path, r.status_code, r.roundtrip_time \
             FROM requests q JOIN responses r ON q.response_id = r.id \
             ORDER BY r.roundtrip_time DESC, q.id DESC LIMIT 6",
        )
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|r| SlowRequest {
            id: r.get("id"),
            method: r.get("method"),
            host: r.get("host"),
            path: r.get("path"),
            status: r.get("status_code"),
            roundtrip_ms: r.get("roundtrip_time"),
        })
        .collect();

        let request_bytes: i64 =
            sqlx::query_scalar::<_, Option<i64>>("SELECT SUM(length) FROM requests")
                .fetch_one(&self.pool)
                .await?
                .unwrap_or(0);
        let response_bytes: i64 = sqlx::query_scalar::<_, Option<i64>>(
            "SELECT SUM(r.length) FROM responses r JOIN requests q ON q.response_id = r.id",
        )
        .fetch_one(&self.pool)
        .await?
        .unwrap_or(0);

        // Timeline over the most recent requests (bounded so huge projects stay cheap).
        let stamps: Vec<String> =
            sqlx::query_scalar("SELECT created_at FROM requests ORDER BY id DESC LIMIT 5000")
                .fetch_all(&self.pool)
                .await?;
        let (timeline, first_seen, last_seen) = timeline(&stamps);

        Ok(RequestStats {
            total,
            with_response,
            status_classes,
            methods,
            top_hosts,
            tls,
            plaintext,
            avg_roundtrip_ms,
            sources,
            top_paths,
            slowest,
            request_bytes,
            response_bytes,
            timeline,
            first_seen,
            last_seen,
        })
    }
}

/// Spread timestamps over [`TIMELINE_BUCKETS`] equal slices of a 1, 5, 15 or
/// 60 minute window ending at the latest one. Unparseable stamps are skipped.
fn timeline(stamps: &[String]) -> (Vec<u32>, Option<String>, Option<String>) {
    let times: Vec<i64> = stamps
        .iter()
        .filter_map(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.timestamp_millis())
        .collect();
    let mut buckets = vec![0u32; TIMELINE_BUCKETS];
    let Some(&hi) = times.iter().max() else {
        return (buckets, None, None);
    };
    // Window: the smallest of 1/5/15/60 minutes, ending at the latest request,
    // that holds every request of the last hour; older stamps are left out.
    let earliest = times
        .iter()
        .copied()
        .filter(|&t| t >= hi - 3_600_000)
        .min()
        .unwrap_or(hi);
    let span = [60_000, 300_000, 900_000, 3_600_000]
        .into_iter()
        .find(|&w| hi - earliest <= w)
        .unwrap_or(3_600_000);
    let lo = hi - span;
    for t in times.iter().filter(|&&t| t >= lo) {
        let i = (((t - lo) as i128 * TIMELINE_BUCKETS as i128) / (span as i128 + 1)) as usize;
        buckets[i.min(TIMELINE_BUCKETS - 1)] += 1;
    }
    let fmt = |ms: i64| chrono::DateTime::from_timestamp_millis(ms).map(|d| d.to_rfc3339());
    (buckets, fmt(lo), fmt(hi))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_spreads_and_bounds() {
        let stamps = vec![
            "2026-01-01T00:00:00Z".to_string(),
            "2026-01-01T00:00:30Z".to_string(),
            "2026-01-01T00:01:00Z".to_string(),
            "garbage".to_string(),
        ];
        let (b, first, last) = timeline(&stamps);
        assert_eq!(b.len(), TIMELINE_BUCKETS);
        assert_eq!(b.iter().sum::<u32>(), 3);
        assert_eq!(b[0], 1);
        assert_eq!(b[TIMELINE_BUCKETS - 1], 1);
        // Stamps older than an hour before the latest fall outside the window.
        let old = vec![
            "2026-01-01T00:00:00Z".to_string(),
            "2026-01-01T05:00:00Z".to_string(),
        ];
        let (b2, first2, _) = timeline(&old);
        assert_eq!(b2.iter().sum::<u32>(), 1);
        assert!(first2.unwrap().starts_with("2026-01-01T04:59:00"));
        assert!(first.as_deref().unwrap().starts_with("2026-01-01T00:00:00"));
        assert!(last.unwrap().starts_with("2026-01-01T00:01:00"));
        let (empty, none, _) = timeline(&[]);
        assert_eq!(empty.iter().sum::<u32>(), 0);
        assert!(none.is_none());
    }
}
