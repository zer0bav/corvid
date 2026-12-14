//! Passive scanner: inspects stored responses for common issues and records findings.
//! Runs in the background, subscribing to proxy events.

use std::sync::Arc;

use corvid_core::http::{self, Head};
use corvid_store::NewFinding;

use crate::{Service, ServiceEvent};

const REPORTER: &str = "Passive scanner";

#[derive(Debug, Clone)]
pub struct Issue {
    pub title: String,
    pub description: String,
    /// Deduplicated per host+path with this suffix.
    pub key: String,
}

/// Inspect a request/response pair and return any issues.
pub fn scan(req: &[u8], resp: Option<&[u8]>, host: &str, path: &str, is_tls: bool) -> Vec<Issue> {
    let mut out = Vec::new();
    let req_head = http::parse_head(req);
    let resp_head = resp.and_then(http::parse_head);

    if let Some(rh) = &resp_head {
        let status = rh.status();
        let body = resp.map(http::body).unwrap_or_default();
        let ct = rh.header("content-type").unwrap_or("").to_ascii_lowercase();
        let html = ct.contains("html");

        // Missing security headers (only for successful HTML documents).
        if html && (200..300).contains(&status) {
            for (hdr, title) in [
                ("content-security-policy", "Missing Content-Security-Policy header"),
                ("x-content-type-options", "Missing X-Content-Type-Options header"),
                ("x-frame-options", "Missing X-Frame-Options / frame-ancestors"),
            ] {
                if rh.header(hdr).is_none() && !(hdr == "x-frame-options" && csp_frame_ancestors(rh)) {
                    out.push(Issue { title: title.into(), description: format!("The response for {path} has no `{hdr}` header."), key: hdr.into() });
                }
            }
            if is_tls && rh.header("strict-transport-security").is_none() {
                out.push(Issue {
                    title: "Missing Strict-Transport-Security header".into(),
                    description: "The HTTPS response does not set HSTS.".into(),
                    key: "hsts".into(),
                });
            }
        }

        // Permissive CORS reflecting the Origin with credentials.
        if let Some(acao) = rh.header("access-control-allow-origin") {
            let creds = rh.header("access-control-allow-credentials").is_some_and(|v| v.eq_ignore_ascii_case("true"));
            if acao == "*" || (creds && req_head.as_ref().and_then(|h| h.header("origin")).is_some_and(|o| o == acao)) {
                out.push(Issue {
                    title: "Permissive CORS configuration".into(),
                    description: format!("`Access-Control-Allow-Origin: {acao}`{}.", if creds { " with credentials allowed" } else { "" }),
                    key: "cors".into(),
                });
            }
        }

        // Insecure cookies.
        for sc in http::response_cookies(rh) {
            let attrs: Vec<String> = sc.attributes.iter().map(|(k, _)| k.to_ascii_lowercase()).collect();
            let mut missing = Vec::new();
            if is_tls && !attrs.iter().any(|a| a == "secure") {
                missing.push("Secure");
            }
            if !attrs.iter().any(|a| a == "httponly") {
                missing.push("HttpOnly");
            }
            if !attrs.iter().any(|a| a == "samesite") {
                missing.push("SameSite");
            }
            if !missing.is_empty() {
                out.push(Issue {
                    title: format!("Cookie `{}` missing {} attribute(s)", sc.name, missing.join(", ")),
                    description: format!("`Set-Cookie: {}` is missing: {}.", sc.name, missing.join(", ")),
                    key: format!("cookie:{}", sc.name),
                });
            }
        }

        // Server/version disclosure.
        for hdr in ["server", "x-powered-by", "x-aspnet-version"] {
            if let Some(v) = rh.header(hdr) {
                if v.chars().any(|c| c.is_ascii_digit()) {
                    out.push(Issue {
                        title: format!("Technology disclosed in `{hdr}` header"),
                        description: format!("`{hdr}: {v}`."),
                        key: format!("disclosure:{hdr}"),
                    });
                }
            }
        }

        // Secrets reflected in the body.
        for (label, re) in secret_patterns() {
            if re.is_match(body) {
                out.push(Issue {
                    title: format!("Possible {label} in response body"),
                    description: format!("The response for {path} appears to contain a {label}."),
                    key: format!("secret:{label}"),
                });
            }
        }
    }

    let _ = host;
    out
}

fn csp_frame_ancestors(head: &Head) -> bool {
    head.header("content-security-policy").is_some_and(|c| c.to_ascii_lowercase().contains("frame-ancestors"))
}

fn secret_patterns() -> Vec<(&'static str, regex::bytes::Regex)> {
    [
        ("AWS access key", r"AKIA[0-9A-Z]{16}"),
        ("Google API key", r"AIza[0-9A-Za-z_\-]{35}"),
        ("Slack token", r"xox[baprs]-[0-9A-Za-z\-]{10,}"),
        ("private key", r"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----"),
        ("JWT", r"eyJ[A-Za-z0-9_\-]{10,}\.eyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}"),
    ]
    .into_iter()
    .filter_map(|(l, p)| regex::bytes::Regex::new(p).ok().map(|r| (l, r)))
    .collect()
}

/// Start the background scanner task.
pub fn spawn(svc: &Arc<Service>) {
    let weak = Arc::downgrade(svc);
    let mut rx = svc.proxy.subscribe();
    tokio::spawn(async move {
        loop {
            let ev = match rx.recv().await {
                Ok(ev) => ev,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            };
            let corvid_proxy::Event::ResponseCreated { request_id, .. } = ev else { continue };
            let Some(svc) = weak.upgrade() else { break };
            // A panic on one hostile response must not kill the scanner for good.
            let item = async {
                if let Err(e) = svc.scan_request(request_id).await {
                    tracing::debug!(request_id, error = %e, "passive scan failed");
                }
                if let Err(e) = svc.run_passive_workflows(request_id).await {
                    tracing::debug!(request_id, error = %e, "passive workflows failed");
                }
            };
            if futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(item)).await.is_err() {
                tracing::error!(request_id, "passive scanner panicked on this request; skipping it");
            }
        }
    });
}

impl Service {
    pub async fn scanner_enabled(&self) -> crate::Result<bool> {
        Ok(self.snapshot().await?.scanner_enabled)
    }

    pub async fn set_scanner_enabled(&self, enabled: bool) -> crate::Result<()> {
        self.project().await?.kv_set("scanner.enabled", Some(if enabled { "true" } else { "false" })).await?;
        self.invalidate();
        Ok(())
    }

    async fn scan_request(&self, request_id: i64) -> crate::Result<()> {
        let snap = self.snapshot().await?;
        if !snap.scanner_enabled {
            return Ok(());
        }
        let p = self.project().await?;
        let Some(row) = p.request(request_id).await? else { return Ok(()) };
        let req = p.raw(row.raw_id).await?;
        let resp = match &row.response {
            Some(s) => Some(p.raw(s.raw_id).await?),
            None => return Ok(()),
        };
        let mut created = false;
        for issue in scan(&req, resp.as_deref(), &row.host, &row.path, row.is_tls) {
            let f = NewFinding {
                request_id,
                title: issue.title,
                description: Some(issue.description),
                reporter: REPORTER.into(),
                dedupe_key: Some(format!("{}:{}:{}", row.host, row.path, issue.key)),
            };
            if p.insert_finding(&f).await?.is_some() {
                created = true;
            }
        }
        if created {
            self.emit(ServiceEvent::FindingsChanged);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_missing_headers_and_cookies() {
        let req = b"GET / HTTP/1.1\r\nHost: h\r\n\r\n";
        let resp = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nSet-Cookie: sid=1\r\nAccess-Control-Allow-Origin: *\r\nServer: nginx/1.2.3\r\n\r\n<html></html>";
        let issues = scan(req, Some(resp), "h", "/", true);
        let titles: Vec<&str> = issues.iter().map(|i| i.title.as_str()).collect();
        assert!(titles.iter().any(|t| t.contains("Content-Security-Policy")));
        assert!(titles.iter().any(|t| t.contains("Strict-Transport-Security")));
        assert!(titles.iter().any(|t| t.contains("Permissive CORS")));
        assert!(titles.iter().any(|t| t.contains("Secure, HttpOnly, SameSite")));
        assert!(titles.iter().any(|t| t.contains("`server`")));
    }

    #[test]
    fn clean_response_is_quiet() {
        let req = b"GET / HTTP/1.1\r\nHost: h\r\n\r\n";
        let resp = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}";
        assert!(scan(req, Some(resp), "h", "/api", true).is_empty());
    }
}
