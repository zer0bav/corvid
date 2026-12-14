//! Parameter discovery: probe a request with candidate query-parameter names and
//! report which ones the server reacts to (reflected marker, or a changed response).
//!
//! Probes are sent WITHOUT storing each in history (hundreds of requests would swamp
//! it); only the caller-visible summary is returned. This is an Corvid extension.

use corvid_core::http;
use corvid_proxy::h1;
use corvid_proxy::{Target, Upstream};

use crate::{Connection, Error, Result, Service};

/// One probe outcome for a candidate parameter name.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamHit {
    pub name: String,
    pub status: u16,
    /// Response body length with the parameter added.
    pub length: i64,
    /// The unique marker value was echoed back in the response body.
    pub reflected: bool,
    /// Status code differs from the baseline.
    pub status_changed: bool,
    /// Body length differs from the baseline (beyond the marker's own bytes).
    pub length_changed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParamReport {
    pub baseline_status: u16,
    pub baseline_length: i64,
    pub tested: usize,
    /// Only the candidates that reacted (reflected or changed), most interesting first.
    pub hits: Vec<ParamHit>,
}

struct Probe {
    status: u16,
    body: Vec<u8>,
}

impl Service {
    /// Send a raw request to `target` WITHOUT storing it. Used for high-volume probing.
    async fn probe_once(&self, target: &Target, sni: Option<&str>, raw: &[u8]) -> Result<Probe> {
        let method = http::parse_head(raw)
            .map(|h| h.method().to_string())
            .unwrap_or_else(|| "GET".into());
        let mut up = Upstream::with_route(target.clone(), self.proxy.upstream_proxy());
        up.sni = sni.map(str::to_string);
        let resp = up
            .send(&method, raw)
            .await
            .map_err(|e| Error::Upstream(e.to_string()))?;
        let body = resp.raw.to_vec();
        let status = http::parse_head(&body)
            .map(|h| h.status())
            .unwrap_or(resp.status);
        Ok(Probe { status, body })
    }

    /// Discover query parameters: for each candidate name, add `?name=<marker>` to the
    /// request target and look for a reflected marker or a changed response.
    ///
    /// `raw` is the full base request. `candidates` are parameter names to try.
    pub async fn discover_params(
        &self,
        conn: &Connection,
        raw: &[u8],
        candidates: &[String],
    ) -> Result<ParamReport> {
        let target = Target {
            host: conn.host.clone(),
            port: conn.port,
            tls: conn.is_tls,
        };
        let head = http::parse_head(raw)
            .ok_or_else(|| Error::Invalid("the request has no request line".into()))?;
        let base_target = head.target().to_string();

        let baseline = self.probe_once(&target, conn.sni.as_deref(), raw).await?;
        let baseline_length = baseline.body.len() as i64;

        let mut hits = Vec::new();
        let mut tested = 0usize;
        for name in candidates {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            tested += 1;
            let marker = format!("ocpd{:x}", fxhash(name));
            let probed_target = add_query_param(&base_target, name, &marker);
            let probe_raw = h1::with_target(raw, &probed_target);
            let probe_raw = http::fix_content_length(&probe_raw);
            let Ok(p) = self
                .probe_once(&target, conn.sni.as_deref(), &probe_raw)
                .await
            else {
                continue;
            };

            let reflected = find_marker(&p.body, marker.as_bytes());
            let status_changed = p.status != baseline.status;
            // The marker itself adds bytes; only flag a length change beyond that.
            let marker_bytes = marker.len() as i64;
            let length_changed = (p.body.len() as i64 - baseline_length).abs() > marker_bytes;

            if reflected || status_changed || length_changed {
                hits.push(ParamHit {
                    name: name.to_string(),
                    status: p.status,
                    length: p.body.len() as i64,
                    reflected,
                    status_changed,
                    length_changed,
                });
            }
        }

        // Most interesting first: reflected, then status change, then length change.
        hits.sort_by_key(|h| (!h.reflected, !h.status_changed, !h.length_changed));

        Ok(ParamReport {
            baseline_status: baseline.status,
            baseline_length,
            tested,
            hits,
        })
    }
}

/// A tiny non-cryptographic hash, just to make per-name markers unique.
fn fxhash(s: &str) -> u32 {
    let mut h: u32 = 0x811c9dc5;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn find_marker(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Add `name=value` to the query string of a request target (origin-form or absolute).
fn add_query_param(target: &str, name: &str, value: &str) -> String {
    let sep = if target.contains('?') { '&' } else { '?' };
    // Keep any fragment out of the way (targets rarely have one, but be safe).
    match target.split_once('#') {
        Some((base, frag)) => format!("{base}{sep}{name}={value}#{frag}"),
        None => format!("{target}{sep}{name}={value}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_query_param() {
        assert_eq!(add_query_param("/a", "x", "1"), "/a?x=1");
        assert_eq!(add_query_param("/a?b=2", "x", "1"), "/a?b=2&x=1");
        assert_eq!(add_query_param("/a#f", "x", "1"), "/a?x=1#f");
        assert_eq!(
            add_query_param("http://h/a?b=2", "x", "1"),
            "http://h/a?b=2&x=1"
        );
    }

    #[test]
    fn finds_marker() {
        assert!(find_marker(b"hello ocpd123 world", b"ocpd123"));
        assert!(!find_marker(b"nothing here", b"ocpd123"));
        assert!(!find_marker(b"", b"x"));
    }

    #[test]
    fn marker_is_stable_per_name() {
        assert_eq!(fxhash("debug"), fxhash("debug"));
        assert_ne!(fxhash("debug"), fxhash("admin"));
    }
}
