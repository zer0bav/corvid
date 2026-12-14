//! Match & Replace: applying tamper rules to raw messages.

use corvid_core::http::{self, Header};

use crate::model::{Matcher, Operation, Replacer, Section};

#[derive(Debug, thiserror::Error)]
pub enum TamperError {
    #[error("invalid regex: {0}")]
    Regex(String),
    #[error("operation {op} is not supported for section {section}")]
    Unsupported {
        section: &'static str,
        op: &'static str,
    },
}

fn op_name(op: &Operation) -> &'static str {
    match op {
        Operation::Raw { .. } => "raw",
        Operation::Update { .. } => "update",
        Operation::Add { .. } => "add",
        Operation::Remove { .. } => "remove",
    }
}

/// Validate a rule without applying it.
pub fn validate(section: Section, op: &Operation) -> Result<(), TamperError> {
    #[allow(clippy::match_like_matches_macro)]
    let ok = match (section, op) {
        (Section::RequestMethod | Section::ResponseStatusCode, Operation::Update { .. }) => true,
        (Section::RequestSni, Operation::Update { .. }) => true,
        (Section::RequestHeader | Section::ResponseHeader | Section::RequestQuery, _) => true,
        (
            Section::RequestPath
            | Section::RequestBody
            | Section::RequestFirstLine
            | Section::RequestAll
            | Section::ResponseBody
            | Section::ResponseFirstLine
            | Section::ResponseAll
            | Section::WsUpstream
            | Section::WsDownstream,
            Operation::Raw { .. },
        ) => true,
        _ => false,
    };
    if !ok {
        return Err(TamperError::Unsupported {
            section: section.label(),
            op: op_name(op),
        });
    }
    if let Operation::Raw {
        matcher: Matcher::Regex(r),
        ..
    } = op
    {
        regex::bytes::Regex::new(r).map_err(|e| TamperError::Regex(e.to_string()))?;
    }
    Ok(())
}

/// Replace inside `input` according to the matcher. Regex replacers may use `$1`.
pub fn replace(
    input: &[u8],
    matcher: &Matcher,
    replacer: &Replacer,
) -> Result<Vec<u8>, TamperError> {
    let term = replacer.term().as_bytes();
    Ok(match matcher {
        Matcher::Full => term.to_vec(),
        Matcher::Value(v) if v.is_empty() => input.to_vec(),
        Matcher::Value(v) => {
            let v = v.as_bytes();
            let mut out = Vec::with_capacity(input.len());
            let mut i = 0;
            while i < input.len() {
                if input[i..].starts_with(v) {
                    out.extend_from_slice(term);
                    i += v.len();
                } else {
                    out.push(input[i]);
                    i += 1;
                }
            }
            out
        }
        Matcher::Regex(r) => {
            let re = regex::bytes::Regex::new(r).map_err(|e| TamperError::Regex(e.to_string()))?;
            re.replace_all(input, term).into_owned()
        }
    })
}

/// Apply one rule to a raw message. Returns `Ok(None)` when nothing changed.
/// Request SNI rules do not edit bytes; see [`sni_override`].
pub fn apply(raw: &[u8], section: Section, op: &Operation) -> Result<Option<Vec<u8>>, TamperError> {
    validate(section, op)?;
    let Some(head) = http::parse_head(raw) else {
        return Ok(None);
    };
    let body = &raw[head.body..];
    let start = head.start.join(" ");
    let out: Vec<u8> = match (section, op) {
        (
            Section::RequestAll
            | Section::ResponseAll
            | Section::WsUpstream
            | Section::WsDownstream,
            Operation::Raw { matcher, replacer },
        ) => replace(raw, matcher, replacer)?,
        (Section::RequestBody | Section::ResponseBody, Operation::Raw { matcher, replacer }) => {
            let nb = replace(body, matcher, replacer)?;
            if nb == body {
                return Ok(None);
            }
            let mut m = raw[..head.body].to_vec();
            m.extend_from_slice(&nb);
            http::fix_content_length(&m)
        }
        (
            Section::RequestFirstLine | Section::ResponseFirstLine,
            Operation::Raw { matcher, replacer },
        ) => {
            let nl = String::from_utf8_lossy(&replace(start.as_bytes(), matcher, replacer)?)
                .into_owned();
            http::build(&nl, &head.headers, body)
        }
        (Section::RequestMethod, Operation::Update { replacer, .. }) => http::build(
            &format!("{} {} {}", replacer.term(), head.start[1], head.start[2]),
            &head.headers,
            body,
        ),
        (Section::ResponseStatusCode, Operation::Update { replacer, .. }) => {
            let code = replacer.term().trim();
            let reason = code
                .parse::<u16>()
                .ok()
                .and_then(|c| oc_core_reason(c))
                .unwrap_or(&head.start[2])
                .to_string();
            http::build(
                &format!("{} {} {}", head.start[0], code, reason),
                &head.headers,
                body,
            )
        }
        (Section::RequestPath, Operation::Raw { matcher, replacer }) => {
            let (path, query) = split(&head.start[1]);
            let np =
                String::from_utf8_lossy(&replace(path.as_bytes(), matcher, replacer)?).into_owned();
            let target = if query.is_empty() && !head.start[1].contains('?') {
                np
            } else {
                format!("{np}?{query}")
            };
            http::build(
                &format!("{} {} {}", head.start[0], target, head.start[2]),
                &head.headers,
                body,
            )
        }
        (Section::RequestQuery, op) => {
            let (path, query) = split(&head.start[1]);
            let nq = edit_query(query, op)?;
            let target = if nq.is_empty() {
                path.to_string()
            } else {
                format!("{path}?{nq}")
            };
            http::build(
                &format!("{} {} {}", head.start[0], target, head.start[2]),
                &head.headers,
                body,
            )
        }
        (Section::RequestHeader | Section::ResponseHeader, op) => {
            let headers = edit_headers(&head.headers, op)?;
            http::build(&start, &headers, body)
        }
        (Section::RequestSni, _) => return Ok(None),
        _ => {
            return Err(TamperError::Unsupported {
                section: section.label(),
                op: op_name(op),
            })
        }
    };
    Ok((out != raw).then_some(out))
}

/// The SNI an `RequestSni` rule asks for.
pub fn sni_override(op: &Operation) -> Option<String> {
    match op {
        Operation::Update { replacer, .. } | Operation::Raw { replacer, .. } => {
            Some(replacer.term().to_string())
        }
        _ => None,
    }
}

fn oc_core_reason(code: u16) -> Option<&'static str> {
    Some(match code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => return None,
    })
}

fn split(target: &str) -> (&str, &str) {
    target.split_once('?').unwrap_or((target, ""))
}

fn edit_headers(headers: &[Header], op: &Operation) -> Result<Vec<Header>, TamperError> {
    Ok(match op {
        Operation::Raw { matcher, replacer } => {
            let joined: String = headers
                .iter()
                .map(|h| format!("{}: {}\r\n", h.name, h.value))
                .collect();
            let replaced = String::from_utf8_lossy(&replace(joined.as_bytes(), matcher, replacer)?)
                .into_owned();
            replaced
                .split("\r\n")
                .filter_map(|l| {
                    l.split_once(':').map(|(n, v)| Header {
                        name: n.trim().into(),
                        value: v.trim().into(),
                    })
                })
                .collect()
        }
        Operation::Update { name, replacer } => headers
            .iter()
            .map(|h| {
                if h.name.eq_ignore_ascii_case(name) {
                    Header {
                        name: h.name.clone(),
                        value: replacer.term().into(),
                    }
                } else {
                    h.clone()
                }
            })
            .collect(),
        Operation::Add { name, replacer } => {
            let mut v = headers.to_vec();
            v.push(Header {
                name: name.clone(),
                value: replacer.term().into(),
            });
            v
        }
        Operation::Remove { name } => headers
            .iter()
            .filter(|h| !h.name.eq_ignore_ascii_case(name))
            .cloned()
            .collect(),
    })
}

fn edit_query(query: &str, op: &Operation) -> Result<String, TamperError> {
    let pairs: Vec<(String, String)> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (k.to_string(), v.to_string()),
            None => (p.to_string(), String::new()),
        })
        .collect();
    let join = |v: &[(String, String)]| {
        v.iter()
            .map(|(k, v)| {
                if v.is_empty() {
                    k.clone()
                } else {
                    format!("{k}={v}")
                }
            })
            .collect::<Vec<_>>()
            .join("&")
    };
    Ok(match op {
        Operation::Raw { matcher, replacer } => {
            String::from_utf8_lossy(&replace(query.as_bytes(), matcher, replacer)?).into_owned()
        }
        Operation::Update { name, replacer } => join(
            &pairs
                .into_iter()
                .map(|(k, v)| {
                    if &k == name {
                        (k, replacer.term().into())
                    } else {
                        (k, v)
                    }
                })
                .collect::<Vec<_>>(),
        ),
        Operation::Add { name, replacer } => {
            let mut p = pairs;
            p.push((name.clone(), replacer.term().into()));
            join(&p)
        }
        Operation::Remove { name } => join(
            &pairs
                .into_iter()
                .filter(|(k, _)| k != name)
                .collect::<Vec<_>>(),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQ: &[u8] = b"GET /a/b?x=1&y=2 HTTP/1.1\r\nHost: h\r\nUser-Agent: curl\r\n\r\n";

    fn t(s: &str) -> Replacer {
        Replacer::Term(s.into())
    }

    #[test]
    fn header_ops() {
        let out = apply(
            REQ,
            Section::RequestHeader,
            &Operation::Update {
                name: "user-agent".into(),
                replacer: t("x"),
            },
        )
        .unwrap()
        .unwrap();
        assert!(out.windows(15).any(|w| w == b"User-Agent: x\r\n"));
        let out = apply(
            REQ,
            Section::RequestHeader,
            &Operation::Add {
                name: "X-A".into(),
                replacer: t("1"),
            },
        )
        .unwrap()
        .unwrap();
        assert!(out.ends_with(b"X-A: 1\r\n\r\n"));
        let out = apply(
            REQ,
            Section::RequestHeader,
            &Operation::Remove {
                name: "host".into(),
            },
        )
        .unwrap()
        .unwrap();
        assert!(!out.windows(5).any(|w| w == b"Host:"));
    }

    #[test]
    fn query_path_method_body() {
        let out = apply(
            REQ,
            Section::RequestQuery,
            &Operation::Update {
                name: "x".into(),
                replacer: t("9"),
            },
        )
        .unwrap()
        .unwrap();
        assert!(out.starts_with(b"GET /a/b?x=9&y=2 "));
        let out = apply(
            REQ,
            Section::RequestPath,
            &Operation::Raw {
                matcher: Matcher::Regex("^/a".into()),
                replacer: t("/z"),
            },
        )
        .unwrap()
        .unwrap();
        assert!(out.starts_with(b"GET /z/b?x=1&y=2 "));
        let out = apply(
            REQ,
            Section::RequestMethod,
            &Operation::Update {
                name: String::new(),
                replacer: t("POST"),
            },
        )
        .unwrap()
        .unwrap();
        assert!(out.starts_with(b"POST /a/b"));
        let post = b"POST / HTTP/1.1\r\nContent-Length: 3\r\n\r\nabc";
        let out = apply(
            post,
            Section::RequestBody,
            &Operation::Raw {
                matcher: Matcher::Value("b".into()),
                replacer: t("XYZ"),
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(out, b"POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\naXYZc");
        assert!(apply(
            REQ,
            Section::RequestAll,
            &Operation::Raw {
                matcher: Matcher::Value("nomatch".into()),
                replacer: t("")
            }
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn status_and_errors() {
        let resp = b"HTTP/1.1 403 Forbidden\r\nA: b\r\n\r\nno";
        let out = apply(
            resp,
            Section::ResponseStatusCode,
            &Operation::Update {
                name: String::new(),
                replacer: t("200"),
            },
        )
        .unwrap()
        .unwrap();
        assert!(out.starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert!(apply(
            REQ,
            Section::RequestAll,
            &Operation::Raw {
                matcher: Matcher::Regex("(".into()),
                replacer: t("")
            }
        )
        .is_err());
        assert!(validate(
            Section::RequestBody,
            &Operation::Remove { name: "a".into() }
        )
        .is_err());
    }
}
