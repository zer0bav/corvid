//! Passive scanner: inspects stored responses for common issues and records findings.
//! Runs in the background, subscribing to proxy events.

use std::sync::{Arc, LazyLock};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use corvid_core::http::{self, Head};
use corvid_store::NewFinding;
use regex::bytes::Regex as BRegex;

use crate::{Service, ServiceEvent};

const REPORTER: &str = "Passive scanner";

/// Bodies larger than this are only scanned up to this many (decoded) bytes.
const MAX_SCAN_BODY: usize = 512 * 1024;

#[derive(Debug, Clone)]
pub struct Issue {
    pub title: String,
    pub description: String,
    /// Deduplicated per host+path with this suffix.
    pub key: String,
    /// Default triage severity: info, low, medium, high or critical.
    pub severity: &'static str,
}

fn issue(
    severity: &'static str,
    title: impl Into<String>,
    description: impl Into<String>,
    key: impl Into<String>,
) -> Issue {
    Issue {
        title: title.into(),
        description: description.into(),
        key: key.into(),
        severity,
    }
}

fn re(p: &str) -> BRegex {
    BRegex::new(p).expect("valid scanner regex")
}

struct Secret {
    label: &'static str,
    severity: &'static str,
    re: BRegex,
}

static SECRETS: LazyLock<Vec<Secret>> = LazyLock::new(|| {
    [
        ("AWS access key", "high", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
        ("Google API key", "high", r"AIza[0-9A-Za-z_\-]{35}"),
        (
            "GitHub token",
            "high",
            r"\b(?:gh[pousr]_[0-9A-Za-z]{36,}|github_pat_[0-9A-Za-z_]{40,})",
        ),
        ("Slack token", "high", r"xox[baprs]-[0-9A-Za-z\-]{10,}"),
        (
            "private key",
            "critical",
            r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |ENCRYPTED |PGP )?PRIVATE KEY(?: BLOCK)?-----",
        ),
    ]
    .into_iter()
    .map(|(label, severity, p)| Secret {
        label,
        severity,
        re: re(p),
    })
    .collect()
});

static JWT: LazyLock<BRegex> =
    LazyLock::new(|| re(r"eyJ[A-Za-z0-9_\-]{5,}\.eyJ[A-Za-z0-9_\-]{5,}\.[A-Za-z0-9_\-]*"));

struct Trace {
    kind: &'static str,
    re: BRegex,
}

static TRACES: LazyLock<Vec<Trace>> = LazyLock::new(|| {
    [
        ("Java", r"(?:Exception|Error)[^\n]{0,200}\n\s+at [\w$.<>]+\([\w$]+\.java:\d+\)"),
        ("Python", r"Traceback \(most recent call last\)"),
        ("PHP", r"(?:Fatal error|Parse error|Warning|Notice)(?:</b>)?:[^\n]{0,300} (?:in|on) [^\n]{0,200}(?:line |:)\d+"),
        (".NET", r"(?:Server Error in '[^']*' Application|at [\w.<>$]+\([^)\n]*\) in [^\n]+:line \d+|System\.\w+Exception:)"),
        ("Rails", r"(?:ActionController::\w+Error|ActiveRecord::\w+|ActionView::Template::Error|\(?app/(?:controllers|models|views)/[\w/.]+\.rb:\d+)"),
    ]
    .into_iter()
    .map(|(kind, p)| Trace { kind, re: re(p) })
    .collect()
});

static MIXED: LazyLock<BRegex> =
    LazyLock::new(|| re(r#"(?is)<(?:script|iframe)\b[^>]*?\bsrc\s*=\s*["']?\s*http://[^\s"'>]+"#));

/// Inspect a request/response pair and return any issues.
pub fn scan(req: &[u8], resp: Option<&[u8]>, host: &str, path: &str, is_tls: bool) -> Vec<Issue> {
    let mut out = Vec::new();
    let req_head = http::parse_head(req);
    let resp_head = resp.and_then(http::parse_head);

    // JWTs sent by the client: in the URL (leaks via logs and Referer) or with `alg: none`.
    if let Some(rq) = &req_head {
        let target = rq.target();
        if let Some(m) = JWT.find(target.as_bytes()) {
            if target.find('?').is_some_and(|q| m.start() > q) {
                out.push(issue("medium", "JWT sent in URL query string", format!("A JSON Web Token is passed in the query string of {path}; URLs end up in logs, history and Referer headers."), "jwt-url"));
            }
        }
        let sources = rq
            .headers
            .iter()
            .filter(|h| {
                h.name.eq_ignore_ascii_case("authorization")
                    || h.name.eq_ignore_ascii_case("cookie")
            })
            .map(|h| h.value.as_str())
            .chain(std::iter::once(target));
        for src in sources {
            for m in JWT.find_iter(src.as_bytes()) {
                if jwt_alg_none(m.as_bytes()) {
                    out.push(issue(
                        "high",
                        "JWT with alg \"none\" in request",
                        "A request carries an unsigned JWT (`alg: none`).",
                        "jwt-none-req",
                    ));
                    break;
                }
            }
        }
    }

    if let Some(rh) = &resp_head {
        let status = rh.status();
        let ct = rh.header("content-type").unwrap_or("").to_ascii_lowercase();
        let html = ct.contains("html");
        let raw = resp.unwrap_or_default();
        let mut body = http::decoded_body(raw);
        body.truncate(MAX_SCAN_BODY);
        let scannable = !http::is_binary_body(Some(&ct), &body);

        // Missing security headers (only for successful HTML documents).
        if html && (200..300).contains(&status) {
            for (hdr, title) in [
                (
                    "content-security-policy",
                    "Missing Content-Security-Policy header",
                ),
                (
                    "x-content-type-options",
                    "Missing X-Content-Type-Options header",
                ),
                (
                    "x-frame-options",
                    "Missing X-Frame-Options / frame-ancestors",
                ),
            ] {
                if rh.header(hdr).is_none()
                    && !(hdr == "x-frame-options" && csp_frame_ancestors(rh))
                {
                    out.push(issue(
                        "info",
                        title,
                        format!("The response for {path} has no `{hdr}` header."),
                        hdr,
                    ));
                }
            }
            if is_tls && rh.header("strict-transport-security").is_none() {
                out.push(issue(
                    "low",
                    "Missing Strict-Transport-Security header",
                    "The HTTPS response does not set HSTS.",
                    "hsts",
                ));
            }
        }

        // Permissive CORS reflecting the Origin with credentials.
        if let Some(acao) = rh.header("access-control-allow-origin") {
            let creds = rh
                .header("access-control-allow-credentials")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"));
            if acao == "*"
                || (creds
                    && req_head
                        .as_ref()
                        .and_then(|h| h.header("origin"))
                        .is_some_and(|o| o == acao))
            {
                out.push(issue(
                    "medium",
                    "Permissive CORS configuration",
                    format!(
                        "`Access-Control-Allow-Origin: {acao}`{}.",
                        if creds {
                            " with credentials allowed"
                        } else {
                            ""
                        }
                    ),
                    "cors",
                ));
            }
        }

        // Insecure cookies.
        for sc in http::response_cookies(rh) {
            let attrs: Vec<String> = sc
                .attributes
                .iter()
                .map(|(k, _)| k.to_ascii_lowercase())
                .collect();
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
                out.push(issue(
                    "low",
                    format!(
                        "Cookie `{}` missing {} attribute(s)",
                        sc.name,
                        missing.join(", ")
                    ),
                    format!(
                        "`Set-Cookie: {}` is missing: {}.",
                        sc.name,
                        missing.join(", ")
                    ),
                    format!("cookie:{}", sc.name),
                ));
            }
        }

        // Server/framework version disclosure.
        for hdr in [
            "server",
            "x-powered-by",
            "x-aspnet-version",
            "x-aspnetmvc-version",
        ] {
            if let Some(v) = rh.header(hdr) {
                if v.chars().any(|c| c.is_ascii_digit()) {
                    out.push(issue(
                        "info",
                        format!("Technology disclosed in `{hdr}` header"),
                        format!("`{hdr}: {v}`."),
                        format!("disclosure:{hdr}"),
                    ));
                }
            }
        }

        if scannable {
            // Secrets in the body.
            for s in SECRETS.iter() {
                if s.re.is_match(&body) {
                    out.push(issue(
                        s.severity,
                        format!("Possible {} in response body", s.label),
                        format!("The response for {path} appears to contain a {}.", s.label),
                        format!("secret:{}", s.label),
                    ));
                }
            }
            let mut jwt_none = false;
            let mut jwt_any = false;
            for m in JWT.find_iter(&body).take(10) {
                jwt_any = true;
                jwt_none |= jwt_alg_none(m.as_bytes());
            }
            if jwt_none {
                out.push(issue(
                    "high",
                    "JWT with alg \"none\" in response body",
                    format!("The response for {path} contains an unsigned JWT (`alg: none`)."),
                    "jwt-none-body",
                ));
            }
            if jwt_any {
                out.push(issue(
                    "medium",
                    "Possible JWT in response body",
                    format!("The response for {path} appears to contain a JSON Web Token."),
                    "secret:JWT",
                ));
            }

            // Stack traces and verbose errors.
            for t in TRACES.iter() {
                if t.re.is_match(&body) {
                    out.push(issue(
                        "medium",
                        format!("{} stack trace or verbose error in response", t.kind),
                        format!(
                            "The response for {path} (status {status}) leaks a {} error trace.",
                            t.kind
                        ),
                        format!("trace:{}", t.kind),
                    ));
                }
            }

            if html {
                // Mixed content.
                if is_tls {
                    if let Some(m) = MIXED.find(&body) {
                        let snippet =
                            String::from_utf8_lossy(&m.as_bytes()[..m.as_bytes().len().min(160)])
                                .into_owned();
                        out.push(issue("medium", "Mixed content: HTTP script or iframe on HTTPS page", format!("The HTTPS page {path} loads an active resource over HTTP: `{snippet}`."), "mixed-content"));
                    }
                }
                // Reflected input.
                if (200..300).contains(&status) {
                    if let Some(rq) = &req_head {
                        let query = rq
                            .target()
                            .split_once('?')
                            .map(|(_, q)| q.split('#').next().unwrap_or(""))
                            .unwrap_or("");
                        for (name, value) in http::parse_query(query).into_iter().take(20) {
                            if value.chars().count() < 4
                                || value.len() > 200
                                || !contains(&body, value.as_bytes())
                            {
                                continue;
                            }
                            if value.contains(['<', '>', '"', '\'']) {
                                out.push(issue("medium", format!("Input `{name}` reflected without encoding"), format!("The value of query parameter `{name}` appears verbatim, including markup characters, in the HTML response for {path}. Possible XSS."), format!("reflect-raw:{name}")));
                            } else {
                                out.push(issue("low", format!("Input `{name}` reflected in response"), format!("The value of query parameter `{name}` is reflected in the HTML response for {path}."), format!("reflect:{name}")));
                            }
                        }
                    }
                }
            }
        }
    }

    let _ = host;
    out
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// Whether the JWT's header declares the `none` algorithm.
fn jwt_alg_none(token: &[u8]) -> bool {
    let Some(end) = token.iter().position(|&b| b == b'.') else {
        return false;
    };
    let Ok(h) = URL_SAFE_NO_PAD.decode(&token[..end]) else {
        return false;
    };
    serde_json::from_slice::<serde_json::Value>(&h)
        .ok()
        .and_then(|v| v["alg"].as_str().map(|a| a.eq_ignore_ascii_case("none")))
        .unwrap_or(false)
}

fn csp_frame_ancestors(head: &Head) -> bool {
    head.header("content-security-policy")
        .is_some_and(|c| c.to_ascii_lowercase().contains("frame-ancestors"))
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
            let corvid_proxy::Event::ResponseCreated { request_id, .. } = ev else {
                continue;
            };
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
            if futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(item))
                .await
                .is_err()
            {
                tracing::error!(
                    request_id,
                    "passive scanner panicked on this request; skipping it"
                );
            }
        }
    });
}

impl Service {
    pub async fn scanner_enabled(&self) -> crate::Result<bool> {
        Ok(self.snapshot().await?.scanner_enabled)
    }

    pub async fn set_scanner_enabled(&self, enabled: bool) -> crate::Result<()> {
        self.project()
            .await?
            .kv_set(
                "scanner.enabled",
                Some(if enabled { "true" } else { "false" }),
            )
            .await?;
        self.invalidate();
        Ok(())
    }

    async fn scan_request(&self, request_id: i64) -> crate::Result<()> {
        let snap = self.snapshot().await?;
        if !snap.scanner_enabled {
            return Ok(());
        }
        let p = self.project().await?;
        let Some(row) = p.request(request_id).await? else {
            return Ok(());
        };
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
            if p.insert_finding_with_severity(&f, Some(issue.severity))
                .await?
                .is_some()
            {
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

    fn b64(s: &str) -> String {
        URL_SAFE_NO_PAD.encode(s)
    }

    fn jwt(alg: &str) -> String {
        format!(
            "{}.{}.sig12345",
            b64(&format!(r#"{{"alg":"{alg}","typ":"JWT"}}"#)),
            b64(r#"{"sub":"1234567890"}"#)
        )
    }

    fn html_resp(extra_headers: &str, body: &str) -> Vec<u8> {
        format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n{extra_headers}\r\n{body}")
            .into_bytes()
    }

    fn run(req: &str, resp: &[u8], tls: bool) -> Vec<Issue> {
        scan(req.as_bytes(), Some(resp), "h", "/p", tls)
    }

    fn has(issues: &[Issue], key: &str) -> bool {
        issues.iter().any(|i| i.key == key)
    }

    const GET: &str = "GET / HTTP/1.1\r\nHost: h\r\n\r\n";

    #[test]
    fn flags_missing_headers_and_cookies() {
        let req = b"GET / HTTP/1.1\r\nHost: h\r\n\r\n";
        let resp = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nSet-Cookie: sid=1\r\nAccess-Control-Allow-Origin: *\r\nServer: nginx/1.2.3\r\n\r\n<html></html>";
        let issues = scan(req, Some(resp), "h", "/", true);
        let titles: Vec<&str> = issues.iter().map(|i| i.title.as_str()).collect();
        assert!(titles.iter().any(|t| t.contains("Content-Security-Policy")));
        assert!(titles
            .iter()
            .any(|t| t.contains("Strict-Transport-Security")));
        assert!(titles.iter().any(|t| t.contains("Permissive CORS")));
        assert!(titles
            .iter()
            .any(|t| t.contains("Secure, HttpOnly, SameSite")));
        assert!(titles.iter().any(|t| t.contains("`server`")));
    }

    #[test]
    fn clean_response_is_quiet() {
        let req = b"GET / HTTP/1.1\r\nHost: h\r\n\r\n";
        let resp = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}";
        assert!(scan(req, Some(resp), "h", "/api", true).is_empty());
    }

    #[test]
    fn cookie_flags() {
        let bad = html_resp("Set-Cookie: a=1\r\n", "x");
        let i = run(GET, &bad, true);
        let c = i.iter().find(|i| i.key == "cookie:a").unwrap();
        assert!(c.title.contains("Secure, HttpOnly, SameSite") && c.severity == "low");
        let good = html_resp("Set-Cookie: a=1; Secure; HttpOnly; SameSite=Lax\r\n", "x");
        assert!(!has(&run(GET, &good, true), "cookie:a"));
        // Secure is only demanded over TLS.
        assert!(run(GET, &bad, false)
            .iter()
            .find(|i| i.key == "cookie:a")
            .is_some_and(|i| !i.title.contains("Secure,")));
    }

    #[test]
    fn secrets_in_body() {
        let cases = [
            ("secret:AWS access key", "key=AKIAIOSFODNN7EXAMPLE"),
            (
                "secret:Google API key",
                "k: AIzaSyA1234567890abcdefghijklmnopqrstuv",
            ),
            (
                "secret:GitHub token",
                "t=ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            ),
            (
                "secret:GitHub token",
                "t=gho_abcdefghijklmnopqrstuvwxyz0123456789",
            ),
            ("secret:Slack token", "xoxb-1234567890-abcdefghij"),
            (
                "secret:private key",
                "-----BEGIN RSA PRIVATE KEY-----\nMIIE",
            ),
            ("secret:private key", "-----BEGIN PRIVATE KEY-----"),
        ];
        for (key, body) in cases {
            let i = run(GET, &html_resp("", body), true);
            assert!(has(&i, key), "{key} not found for {body}");
        }
        let pk = run(GET, &html_resp("", "-----BEGIN PRIVATE KEY-----"), true);
        assert_eq!(
            pk.iter()
                .find(|i| i.key == "secret:private key")
                .unwrap()
                .severity,
            "critical"
        );
        // Negatives.
        for body in [
            "AKIA short",
            "ghp_tooshort",
            "AIza123",
            "-----BEGIN CERTIFICATE-----",
            "plain text",
        ] {
            let i = run(GET, &html_resp("", body), true);
            assert!(
                !i.iter().any(|i| i.key.starts_with("secret:")),
                "false positive for {body}"
            );
        }
    }

    #[test]
    fn jwt_in_body_and_none_alg() {
        let i = run(
            GET,
            &html_resp("", &format!("token={}", jwt("HS256"))),
            true,
        );
        assert!(has(&i, "secret:JWT") && !has(&i, "jwt-none-body"));
        let i = run(GET, &html_resp("", &format!("token={}", jwt("none"))), true);
        assert!(has(&i, "jwt-none-body"));
        assert_eq!(
            i.iter()
                .find(|i| i.key == "jwt-none-body")
                .unwrap()
                .severity,
            "high"
        );
        assert!(!has(
            &run(GET, &html_resp("", "eyJ not a token"), true),
            "secret:JWT"
        ));
    }

    #[test]
    fn jwt_in_url_and_request() {
        let req = format!("GET /a?token={} HTTP/1.1\r\nHost: h\r\n\r\n", jwt("HS256"));
        assert!(has(&run(&req, &html_resp("", "x"), true), "jwt-url"));
        let req = format!(
            "GET /a HTTP/1.1\r\nHost: h\r\nAuthorization: Bearer {}\r\n\r\n",
            jwt("HS256")
        );
        let i = run(&req, &html_resp("", "x"), true);
        assert!(!has(&i, "jwt-url") && !has(&i, "jwt-none-req"));
        let req = format!(
            "GET /a HTTP/1.1\r\nHost: h\r\nAuthorization: Bearer {}\r\n\r\n",
            jwt("None")
        );
        assert!(has(&run(&req, &html_resp("", "x"), true), "jwt-none-req"));
        // A JWT in the path (not the query) is not a query leak.
        let req = format!("GET /{} HTTP/1.1\r\nHost: h\r\n\r\n", jwt("HS256"));
        assert!(!has(&run(&req, &html_resp("", "x"), true), "jwt-url"));
    }

    #[test]
    fn version_disclosure() {
        let i = run(
            GET,
            &html_resp(
                "Server: Apache/2.4.1\r\nX-Powered-By: PHP/8.1\r\nX-AspNet-Version: 4.0.30319\r\n",
                "x",
            ),
            true,
        );
        assert!(
            has(&i, "disclosure:server")
                && has(&i, "disclosure:x-powered-by")
                && has(&i, "disclosure:x-aspnet-version")
        );
        let i = run(
            GET,
            &html_resp("Server: nginx\r\nX-Powered-By: Express\r\n", "x"),
            true,
        );
        assert!(!i.iter().any(|i| i.key.starts_with("disclosure:")));
    }

    #[test]
    fn reflected_input() {
        let req = "GET /s?q=hello123&n=ab HTTP/1.1\r\nHost: h\r\n\r\n";
        let i = run(
            req,
            &html_resp("", "<p>You searched hello123 and ab</p>"),
            true,
        );
        let r = i.iter().find(|i| i.key == "reflect:q").unwrap();
        assert_eq!(r.severity, "low");
        assert!(!has(&i, "reflect:n"), "short values are ignored");
        let req = "GET /s?q=%3Cb%3Ex%3C/b%3E HTTP/1.1\r\nHost: h\r\n\r\n";
        let i = run(req, &html_resp("", "<div><b>x</b></div>"), true);
        assert_eq!(
            i.iter()
                .find(|i| i.key == "reflect-raw:q")
                .unwrap()
                .severity,
            "medium"
        );
        // Encoded reflection, or no reflection, or non-HTML: nothing.
        let i = run(req, &html_resp("", "<div>&lt;b&gt;x&lt;/b&gt;</div>"), true);
        assert!(!i.iter().any(|i| i.key.starts_with("reflect")));
        let json = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"q\":\"hello123\"}";
        assert!(
            !run("GET /s?q=hello123 HTTP/1.1\r\nHost: h\r\n\r\n", json, true)
                .iter()
                .any(|i| i.key.starts_with("reflect"))
        );
    }

    #[test]
    fn stack_traces() {
        let cases = [
            (
                "trace:Java",
                "java.lang.NullPointerException: boom\n\tat com.acme.App.run(App.java:42)\n",
            ),
            (
                "trace:Python",
                "Traceback (most recent call last):\n  File \"a.py\", line 1",
            ),
            (
                "trace:PHP",
                "<b>Fatal error</b>: Uncaught Error: x in /var/www/a.php on line 12",
            ),
            ("trace:.NET", "Server Error in '/' Application."),
            (
                "trace:.NET",
                "at Acme.Foo.Bar(Int32 x) in C:\\src\\Foo.cs:line 55",
            ),
            (
                "trace:Rails",
                "ActionController::RoutingError (No route matches)",
            ),
        ];
        for (key, body) in cases {
            assert!(
                has(&run(GET, &html_resp("", body), true), key),
                "{key} missed: {body}"
            );
        }
        for body in [
            "The traceback of history",
            "Fatal attraction",
            "an Exception was thrown yesterday",
        ] {
            assert!(
                !run(GET, &html_resp("", body), true)
                    .iter()
                    .any(|i| i.key.starts_with("trace:")),
                "false positive: {body}"
            );
        }
    }

    #[test]
    fn mixed_content() {
        let bad = html_resp("", r#"<script src="http://cdn.example/x.js"></script>"#);
        assert!(has(&run(GET, &bad, true), "mixed-content"));
        let iframe = html_resp("", "<IFRAME class=a SRC='http://x.example/'>");
        assert!(has(&run(GET, &iframe, true), "mixed-content"));
        // Not on plain HTTP pages, not for https refs, not for passive/other tags.
        assert!(!has(&run(GET, &bad, false), "mixed-content"));
        assert!(!has(
            &run(
                GET,
                &html_resp("", r#"<script src="https://cdn.example/x.js"></script>"#),
                true
            ),
            "mixed-content"
        ));
        assert!(!has(
            &run(
                GET,
                &html_resp(
                    "",
                    r#"<a href="http://x.example/">l</a><img src="http://x/y.png">"#
                ),
                true
            ),
            "mixed-content"
        ));
    }

    #[test]
    fn binary_bodies_are_not_scanned() {
        let mut resp = b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\n\r\n".to_vec();
        resp.extend_from_slice(b"AKIAIOSFODNN7EXAMPLE");
        assert!(run(GET, &resp, true).is_empty());
    }
}
