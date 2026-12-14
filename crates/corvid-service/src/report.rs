//! Markdown pentest report from findings and their evidence requests. [`markdown`] needs
//! no model; [`crate::ai_tasks`] uses it as the evidence base for an AI-written report.

use corvid_store::{FindingArgs, FindingRow};

use crate::ai_context::{clip_http, redact_secrets};
use crate::{Error, Result, Service};

/// A finding with the evidence a report needs.
#[derive(Debug, Clone, Default)]
pub struct ReportFinding {
    pub id: i64,
    pub title: String,
    pub description: Option<String>,
    pub reporter: String,
    pub host: String,
    pub path: String,
    pub created_at: String,
    pub request_id: i64,
    pub url: Option<String>,
    pub method: Option<String>,
    pub status: Option<i64>,
    /// Clipped raw request (secrets redacted).
    pub request: Option<String>,
    /// Clipped raw response (secrets redacted).
    pub response: Option<String>,
}

/// A fenced code block whose fence is longer than any backtick run in `s`.
pub fn code_block(lang: &str, s: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in s.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{lang}\n{}\n{fence}\n", s.trim_end_matches('\n'))
}

/// One line of plain text, safe in a Markdown heading or table cell.
fn inline(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
        .replace('|', "\\|")
        .trim()
        .to_string()
}

/// A Markdown report: summary table, then one section per finding with its evidence.
pub fn markdown(findings: &[ReportFinding]) -> String {
    let mut out = String::from("# Penetration test report\n\n");
    if findings.is_empty() {
        out.push_str("No findings were recorded.\n");
        return out;
    }
    let mut hosts: Vec<&str> = findings.iter().map(|f| f.host.as_str()).collect();
    hosts.sort();
    hosts.dedup();
    out.push_str(&format!(
        "## Summary\n\n{} finding(s) across {} host(s): {}.\n\n",
        findings.len(),
        hosts.len(),
        hosts
            .iter()
            .map(|h| format!("`{}`", inline(h)))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    out.push_str(
        "| # | Title | Host | Path | Reporter |\n|---|-------|------|------|----------|\n",
    );
    for (n, f) in findings.iter().enumerate() {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            n + 1,
            inline(&f.title),
            inline(&f.host),
            inline(&f.path),
            inline(&f.reporter)
        ));
    }
    out.push_str("\n## Findings\n");
    for (n, f) in findings.iter().enumerate() {
        out.push_str(&format!("\n### {}. {}\n\n", n + 1, inline(&f.title)));
        out.push_str(&format!(
            "- **Location:** `{}`\n",
            inline(f.url.as_deref().unwrap_or(&format!("{}{}", f.host, f.path)))
        ));
        if let Some(m) = &f.method {
            out.push_str(&format!("- **Method:** {}\n", inline(m)));
        }
        if let Some(s) = f.status {
            out.push_str(&format!("- **Response status:** {s}\n"));
        }
        out.push_str(&format!(
            "- **Reported by:** {} at {}\n- **Finding id:** {} (request {})\n\n",
            inline(&f.reporter),
            inline(&f.created_at),
            f.id,
            f.request_id
        ));
        match f
            .description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            Some(d) => {
                out.push_str(d);
                out.push_str("\n\n");
            }
            None => out.push_str("_No description._\n\n"),
        }
        if let Some(r) = &f.request {
            out.push_str("**Request**\n\n");
            out.push_str(&code_block("http", r));
            out.push('\n');
        }
        if let Some(r) = &f.response {
            out.push_str("**Response**\n\n");
            out.push_str(&code_block("http", r));
            out.push('\n');
        }
    }
    out
}

impl Service {
    /// Findings (all visible ones when `ids` is `None`) with clipped, redacted evidence.
    pub async fn report_findings(&self, ids: Option<&[i64]>) -> Result<Vec<ReportFinding>> {
        let p = self.project().await?;
        let rows: Vec<FindingRow> = match ids {
            Some(ids) => {
                let mut v = Vec::new();
                for id in ids {
                    v.push(
                        p.finding(*id)
                            .await?
                            .ok_or_else(|| Error::UnknownId(id.to_string()))?,
                    );
                }
                v
            }
            None => p
                .findings(&FindingArgs {
                    first: Some(1000),
                    ..Default::default()
                })
                .await?
                .items
                .into_iter()
                .map(|(_, f)| f)
                .filter(|f| !f.hidden)
                .collect(),
        };
        let mut out = Vec::new();
        for f in rows {
            let mut rf = ReportFinding {
                id: f.id,
                title: f.title,
                description: f.description,
                reporter: f.reporter,
                host: f.host,
                path: f.path,
                created_at: f.created_at,
                request_id: f.request_id,
                ..Default::default()
            };
            if let Some(r) = p.request(f.request_id).await? {
                let raw = p.raw(r.raw_id).await?;
                rf.method = Some(r.method.clone());
                rf.url = corvid_core::http::parse_head(&raw)
                    .map(|h| corvid_core::http::url_of(&h, &r.host, r.port as u16, r.is_tls));
                rf.request = Some(redact_secrets(&clip_http(&raw, 4096)));
                if let Some(resp) = &r.response {
                    rf.status = Some(resp.status_code);
                    rf.response =
                        Some(redact_secrets(&clip_http(&p.raw(resp.raw_id).await?, 4096)));
                }
            }
            out.push(rf);
        }
        Ok(out)
    }

    /// The Markdown report without a model.
    pub async fn findings_report(&self, ids: Option<&[i64]>) -> Result<String> {
        Ok(markdown(&self.report_findings(ids).await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_markdown() {
        let f = ReportFinding {
            id: 7,
            title: "Reflected XSS | in q\nparam".into(),
            description: Some("The `q` parameter is reflected.".into()),
            reporter: "scanner".into(),
            host: "a.example".into(),
            path: "/search".into(),
            request_id: 3,
            status: Some(200),
            request: Some("GET /search?q=```x``` HTTP/1.1\r\nHost: a.example\r\n\r\n".into()),
            ..Default::default()
        };
        let md = markdown(&[f]);
        assert!(md.starts_with("# Penetration test report"));
        assert!(md.contains("| 1 | Reflected XSS \\| in q param | a.example | /search | scanner |"));
        assert!(md.contains("### 1. Reflected XSS \\| in q param"));
        assert!(md.contains("````http\nGET /search?q=```x```"));
        assert!(md.contains("- **Response status:** 200"));
        assert!(markdown(&[]).contains("No findings"));
    }
}
