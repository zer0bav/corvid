//! HAR 1.2 import and export of the request history.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{DateTime, Utc};
use corvid_core::http::{self, Head};
use corvid_core::{Alteration, NewRequest, NewResponse, Source};
use corvid_store::{PageArgs, RequestRow};
use serde_json::{json, Value};

use crate::{Error, Result, Service};

fn headers_json(head: &Head) -> Vec<Value> {
    head.headers
        .iter()
        .map(|h| json!({ "name": h.name, "value": h.value }))
        .collect()
}

fn content_json(raw: &[u8], head: &Head) -> Value {
    let body = http::decoded_body(raw);
    let mime = head.header("content-type").unwrap_or("");
    if http::is_binary_body(Some(mime), &body) {
        json!({ "size": body.len(), "mimeType": mime, "text": STANDARD.encode(&body), "encoding": "base64" })
    } else {
        json!({ "size": body.len(), "mimeType": mime, "text": String::from_utf8_lossy(&body) })
    }
}

/// One HAR entry from stored raw messages.
pub fn entry_json(row: &RequestRow, req_raw: &[u8], resp_raw: Option<&[u8]>) -> Value {
    let started = DateTime::parse_from_rfc3339(&row.created_at)
        .map(|d| d.to_rfc3339())
        .unwrap_or_else(|_| row.created_at.clone());
    let time = row.response.as_ref().map(|r| r.roundtrip_time).unwrap_or(0);
    let req_head = http::parse_head(req_raw);
    let req = match &req_head {
        Some(h) => {
            let url = http::url_of(h, &row.host, row.port as u16, row.is_tls);
            let body = http::decoded_body(req_raw);
            let mut r = json!({
                "method": h.method(),
                "url": url,
                "httpVersion": h.start[2],
                "cookies": http::request_cookies(h).into_iter().map(|(n, v)| json!({ "name": n, "value": v })).collect::<Vec<_>>(),
                "headers": headers_json(h),
                "queryString": http::parse_query(&row.query).into_iter().map(|(n, v)| json!({ "name": n, "value": v })).collect::<Vec<_>>(),
                "headersSize": h.body,
                "bodySize": body.len(),
            });
            if !body.is_empty() {
                r["postData"] = json!({ "mimeType": h.header("content-type").unwrap_or(""), "text": String::from_utf8_lossy(&body) });
            }
            r
        }
        None => {
            json!({ "method": row.method, "url": "", "httpVersion": "HTTP/1.1", "cookies": [], "headers": [], "queryString": [], "headersSize": -1, "bodySize": 0 })
        }
    };
    let resp = match resp_raw.and_then(|r| http::parse_head(r).map(|h| (r, h))) {
        Some((raw, h)) => {
            let content = content_json(raw, &h);
            json!({
                "status": h.status(),
                "statusText": h.start[2],
                "httpVersion": h.start[0],
                "cookies": [],
                "headers": headers_json(&h),
                "content": content,
                "redirectURL": h.header("location").unwrap_or(""),
                "headersSize": h.body,
                "bodySize": raw.len() - h.body,
            })
        }
        None => json!({
            "status": 0, "statusText": "", "httpVersion": "HTTP/1.1", "cookies": [], "headers": [],
            "content": { "size": 0, "mimeType": "" }, "redirectURL": "", "headersSize": -1, "bodySize": -1,
        }),
    };
    json!({
        "startedDateTime": started,
        "time": time,
        "request": req,
        "response": resp,
        "cache": {},
        "timings": { "send": 0, "wait": time, "receive": 0 },
        "_corvidId": row.id,
    })
}

/// Wrap entries into a HAR 1.2 document.
pub fn document(entries: Vec<Value>) -> Value {
    json!({ "log": { "version": "1.2", "creator": { "name": "Corvid", "version": env!("CARGO_PKG_VERSION") }, "entries": entries } })
}

fn split_url(url: &str) -> Option<(bool, String, u16, String)> {
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return None;
    };
    let split = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (auth, tail) = rest.split_at(split);
    let auth = auth.rsplit('@').next().unwrap_or(auth);
    let (host, port) = if let Some(v6) = auth.strip_prefix('[') {
        let (h, after) = v6.split_once(']')?;
        (
            h.to_string(),
            after
                .strip_prefix(':')
                .and_then(|p| p.parse().ok())
                .unwrap_or(if tls { 443 } else { 80 }),
        )
    } else {
        match auth.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse().ok()?),
            None => (auth.to_string(), if tls { 443 } else { 80 }),
        }
    };
    if host.is_empty() {
        return None;
    }
    let tail = tail.split('#').next().unwrap_or("");
    let target = if tail.is_empty() {
        "/".to_string()
    } else if tail.starts_with('?') {
        format!("/{tail}")
    } else {
        tail.to_string()
    };
    Some((tls, host, port, target))
}

fn har_headers(v: &Value, drop: &[&str]) -> Vec<http::Header> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|h| {
                    Some(http::Header {
                        name: h["name"].as_str()?.to_string(),
                        value: h["value"].as_str().unwrap_or("").to_string(),
                    })
                })
                .filter(|h| {
                    !h.name.starts_with(':') && !drop.iter().any(|d| h.name.eq_ignore_ascii_case(d))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A request/response parsed from one HAR entry.
pub struct Imported {
    pub request: NewRequest,
    pub response: Option<NewResponse>,
}

/// Convert one HAR entry to raw messages. `None` when it has no usable URL.
pub fn entry_to_raw(e: &Value) -> Option<Imported> {
    let r = &e["request"];
    let (tls, host, port, target) = split_url(r["url"].as_str()?)?;
    let method = r["method"].as_str().unwrap_or("GET").to_string();
    let version = r["httpVersion"]
        .as_str()
        .filter(|v| v.to_ascii_uppercase().starts_with("HTTP/1"))
        .unwrap_or("HTTP/1.1");
    let mut headers = har_headers(&r["headers"], &["content-length", "transfer-encoding"]);
    if !headers.iter().any(|h| h.name.eq_ignore_ascii_case("host")) {
        let default = if tls { 443 } else { 80 };
        let value = if port == default {
            host.clone()
        } else {
            format!("{host}:{port}")
        };
        headers.insert(
            0,
            http::Header {
                name: "Host".into(),
                value,
            },
        );
    }
    let body = match (&r["postData"]["text"], r["postData"]["params"].as_array()) {
        (Value::String(t), _) => t.clone().into_bytes(),
        (_, Some(ps)) => ps
            .iter()
            .filter_map(|p| {
                Some(format!(
                    "{}={}",
                    http::url_encode(p["name"].as_str()?, false),
                    http::url_encode(p["value"].as_str().unwrap_or(""), false)
                ))
            })
            .collect::<Vec<_>>()
            .join("&")
            .into_bytes(),
        _ => Vec::new(),
    };
    if !body.is_empty() {
        headers.push(http::Header {
            name: "Content-Length".into(),
            value: body.len().to_string(),
        });
    }
    let raw = http::build(&format!("{method} {target} {version}"), &headers, &body);
    let (path, query) = corvid_core::split_target(&target);
    let created_at = e["startedDateTime"]
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(Utc::now);
    let request = NewRequest {
        host,
        port,
        is_tls: tls,
        method,
        path,
        query,
        raw,
        source: Source::Import,
        alteration: Alteration::None,
        created_at,
    };

    let s = &e["response"];
    let status = s["status"].as_u64().unwrap_or(0) as u16;
    let response = (status > 0).then(|| {
        let mut headers = har_headers(
            &s["headers"],
            &["content-length", "transfer-encoding", "content-encoding"],
        );
        let c = &s["content"];
        let body = match c["text"].as_str() {
            Some(t) if c["encoding"].as_str() == Some("base64") => {
                STANDARD.decode(t).unwrap_or_default()
            }
            Some(t) => t.as_bytes().to_vec(),
            None => Vec::new(),
        };
        headers.push(http::Header {
            name: "Content-Length".into(),
            value: body.len().to_string(),
        });
        let reason = s["statusText"].as_str().unwrap_or("");
        let raw = http::build(
            &format!("HTTP/1.1 {status} {reason}").trim_end().to_string(),
            &headers,
            &body,
        );
        NewResponse {
            status_code: status,
            raw,
            roundtrip_ms: e["time"].as_f64().unwrap_or(0.0).max(0.0) as i64,
            alteration: Alteration::None,
            created_at,
        }
    });
    Some(Imported { request, response })
}

impl Service {
    /// Export requests as a HAR 1.2 JSON string plus the number of entries.
    /// Either `ids` or an HTTPQL `filter` (or neither: everything) selects them.
    pub async fn export_har(
        &self,
        filter: Option<&str>,
        ids: Option<&[i64]>,
    ) -> Result<(String, usize)> {
        let p = self.project().await?;
        let snap = self.snapshot().await?;
        let mut rows: Vec<RequestRow> = Vec::new();
        if let Some(ids) = ids {
            for id in ids {
                if let Some(r) = p.request(*id).await? {
                    rows.push(r);
                }
            }
        } else {
            let mut after = None;
            loop {
                let args = PageArgs {
                    first: Some(1000),
                    after: after.clone(),
                    filter: filter.filter(|f| !f.trim().is_empty()).map(str::to_string),
                    ..Default::default()
                };
                let page = p.requests(&args, &|a| snap.preset(a)).await?;
                after = page.end_cursor();
                let more = page.has_next_page;
                rows.extend(page.items.into_iter().map(|(_, r)| r));
                if !more || after.is_none() {
                    break;
                }
            }
        }
        let mut entries = Vec::with_capacity(rows.len());
        for row in &rows {
            let req = p.raw(row.raw_id).await?;
            let resp = match &row.response {
                Some(s) => Some(p.raw(s.raw_id).await?),
                None => None,
            };
            entries.push(entry_json(row, &req, resp.as_deref()));
        }
        let n = entries.len();
        let text = serde_json::to_string_pretty(&document(entries))
            .map_err(|e| Error::Invalid(e.to_string()))?;
        Ok((text, n))
    }

    /// Import a HAR document into the project history. Returns the number of entries stored.
    pub async fn import_har(&self, data: &[u8]) -> Result<usize> {
        let doc: Value = serde_json::from_slice(data)
            .map_err(|e| Error::Invalid(format!("not a valid HAR file: {e}")))?;
        let entries = doc["log"]["entries"]
            .as_array()
            .ok_or_else(|| Error::Invalid("HAR has no log.entries".into()))?;
        let p = self.project().await?;
        let mut n = 0;
        for e in entries {
            let Some(imp) = entry_to_raw(e) else { continue };
            let id = p.insert_request(&imp.request).await?;
            if let Some(resp) = &imp.response {
                p.insert_response(id, resp).await?;
            }
            n += 1;
        }
        self.emit(crate::ServiceEvent::ProjectChanged);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({ "log": { "version": "1.2", "entries": [{
            "startedDateTime": "2024-01-02T03:04:05.000Z", "time": 42,
            "request": { "method": "POST", "url": "https://example.com:8443/a/b?x=1&y=2", "httpVersion": "HTTP/2",
                "headers": [{ "name": ":authority", "value": "example.com" }, { "name": "Content-Type", "value": "application/json" }],
                "postData": { "mimeType": "application/json", "text": "{\"k\":1}" } },
            "response": { "status": 201, "statusText": "Created", "headers": [{ "name": "Content-Encoding", "value": "gzip" }, { "name": "X-A", "value": "b" }],
                "content": { "text": "AAEC", "encoding": "base64", "size": 3, "mimeType": "application/octet-stream" } }
        }] } })
    }

    #[test]
    fn imports_entry_as_raw_http() {
        let imp = entry_to_raw(&sample()["log"]["entries"][0]).unwrap();
        let r = &imp.request;
        assert_eq!(
            (
                r.host.as_str(),
                r.port,
                r.is_tls,
                r.path.as_str(),
                r.query.as_str()
            ),
            ("example.com", 8443, true, "/a/b", "x=1&y=2")
        );
        let text = String::from_utf8_lossy(&r.raw);
        assert!(
            text.starts_with("POST /a/b?x=1&y=2 HTTP/1.1\r\nHost: example.com:8443\r\n"),
            "{text}"
        );
        assert!(
            !text.contains(":authority")
                && text.contains("Content-Length: 7")
                && text.ends_with("{\"k\":1}")
        );
        let resp = imp.response.unwrap();
        assert_eq!(resp.status_code, 201);
        assert_eq!(http::body(&resp.raw), &[0, 1, 2]);
        assert!(http::parse_head(&resp.raw)
            .unwrap()
            .header("content-encoding")
            .is_none());
    }

    #[test]
    fn entry_without_url_or_scheme_is_skipped() {
        assert!(entry_to_raw(&json!({ "request": { "url": "ftp://x/" } })).is_none());
        assert!(entry_to_raw(&json!({ "request": {} })).is_none());
        assert!(entry_to_raw(&json!({ "request": { "url": "http:///x" } })).is_none());
    }

    #[test]
    fn export_then_import_round_trips() {
        let imp = entry_to_raw(&sample()["log"]["entries"][0]).unwrap();
        let resp = imp.response.unwrap();
        let row = RequestRow {
            id: 7,
            host: "example.com".into(),
            port: 8443,
            is_tls: true,
            method: "POST".into(),
            path: "/a/b".into(),
            query: "x=1&y=2".into(),
            file_extension: String::new(),
            length: imp.request.raw.len() as i64,
            source: "IMPORT".into(),
            alteration: "NONE".into(),
            edited: false,
            parent_id: None,
            raw_id: 1,
            created_at: "2024-01-02T03:04:05.000000Z".into(),
            color: None,
            annotation: None,
            response: Some(corvid_store::ResponseRow {
                id: 1,
                status_code: 201,
                length: 0,
                roundtrip_time: 42,
                alteration: "NONE".into(),
                edited: false,
                raw_id: 2,
                created_at: String::new(),
            }),
        };
        let doc = document(vec![entry_json(&row, &imp.request.raw, Some(&resp.raw))]);
        let e = &doc["log"]["entries"][0];
        assert_eq!(e["request"]["url"], "https://example.com:8443/a/b?x=1&y=2");
        assert_eq!(e["request"]["queryString"][1]["name"], "y");
        assert_eq!(e["response"]["content"]["encoding"], "base64");
        let again = entry_to_raw(e).unwrap();
        assert_eq!(again.request.raw, imp.request.raw);
        assert_eq!(again.response.unwrap().raw, resp.raw);
    }
}
