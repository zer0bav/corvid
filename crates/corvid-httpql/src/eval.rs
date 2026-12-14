//! In-memory evaluation of HTTPQL against a message that may not be stored yet
//! (intercept filters, tamper conditions, scanners). Semantics match `sql.rs`:
//! `eq` is case-sensitive, `cont`/`like` are ASCII case-insensitive, negated
//! `resp.*` clauses match messages without a response, unknown presets match all.

use crate::ast::{Clause, Expr, Field, Op, Value};
use crate::sql::normalize_date;
use crate::Error;

#[derive(Debug, Clone, Default)]
pub struct ResponseView<'a> {
    pub code: i64,
    pub raw: &'a [u8],
    pub roundtrip: i64,
}

#[derive(Debug, Clone, Default)]
pub struct MessageView<'a> {
    pub id: i64,
    pub method: &'a str,
    pub host: &'a str,
    pub port: i64,
    pub path: &'a str,
    pub query: &'a str,
    pub ext: &'a str,
    pub raw: &'a [u8],
    pub tls: bool,
    /// RFC3339 (normalised with `normalize_date`).
    pub created_at: String,
    pub response: Option<ResponseView<'a>>,
}

enum V<'a> {
    S(&'a [u8]),
    I(i64),
    B(bool),
    D(String),
}

pub fn eval(
    expr: &Expr,
    m: &MessageView<'_>,
    presets: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Result<bool, Error> {
    eval_depth(expr, m, presets, 0)
}

/// Parse and evaluate in one go; an empty query matches everything.
pub fn matches(
    query: &str,
    m: &MessageView<'_>,
    presets: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Result<bool, Error> {
    match crate::parse(query)? {
        Some(e) => eval(&e, m, presets),
        None => Ok(true),
    }
}

fn eval_depth(
    expr: &Expr,
    m: &MessageView<'_>,
    presets: &(dyn Fn(&str) -> Option<String> + Sync),
    depth: u8,
) -> Result<bool, Error> {
    Ok(match expr {
        Expr::And(a, b) => eval_depth(a, m, presets, depth)? && eval_depth(b, m, presets, depth)?,
        Expr::Or(a, b) => eval_depth(a, m, presets, depth)? || eval_depth(b, m, presets, depth)?,
        Expr::Text(t) => {
            contains_ci(m.raw, t.as_bytes())
                || m.response
                    .as_ref()
                    .is_some_and(|r| contains_ci(r.raw, t.as_bytes()))
        }
        Expr::Preset(name) => {
            if depth >= 8 {
                return Err(Error::PresetDepth);
            }
            match presets(name) {
                Some(q) => match crate::parse(&q)? {
                    Some(e) => eval_depth(&e, m, presets, depth + 1)?,
                    None => true,
                },
                None => true,
            }
        }
        Expr::Clause(c) => clause(c, m)?,
    })
}

fn field<'a>(f: Field, m: &'a MessageView<'a>) -> Option<V<'a>> {
    use Field::*;
    let resp = m.response.as_ref();
    Some(match f {
        ReqMethod => V::S(m.method.as_bytes()),
        ReqHost => V::S(m.host.as_bytes()),
        ReqPort => V::I(m.port),
        ReqPath => V::S(m.path.as_bytes()),
        ReqQuery => V::S(m.query.as_bytes()),
        ReqExt => V::S(m.ext.as_bytes()),
        ReqRaw => V::S(m.raw),
        ReqLen => V::I(m.raw.len() as i64),
        ReqTls => V::B(m.tls),
        ReqCreatedAt => V::D(m.created_at.clone()),
        RespCode => V::I(resp?.code),
        RespRaw => V::S(resp?.raw),
        RespLen => V::I(resp?.raw.len() as i64),
        RespRoundtrip => V::I(resp?.roundtrip),
        RowId => V::I(m.id),
    })
}

fn clause(c: &Clause, m: &MessageView<'_>) -> Result<bool, Error> {
    let (op, negate) = match c.op.positive() {
        Some(p) => (p, true),
        None => (c.op, false),
    };
    let Some(v) = field(c.field, m) else {
        // No response: positive resp clauses fail, negated ones match.
        return Ok(negate);
    };
    let r = match (v, &c.value) {
        (V::S(s), Value::Str(want)) => match op {
            Op::Eq => s == want.as_bytes(),
            Op::Cont => contains_ci(s, want.as_bytes()),
            Op::Like => like(s, want.as_bytes()),
            Op::Regex => regex::bytes::Regex::new(want)
                .map_err(|e| Error::InvalidValue {
                    field: "regex".into(),
                    reason: e.to_string(),
                })?
                .is_match(s),
            _ => false,
        },
        (V::S(s), Value::Int(i)) => cmp_eq(op, s == i.to_string().as_bytes()),
        (V::I(n), Value::Int(want)) => match op {
            Op::Eq => n == *want,
            Op::Gt => n > *want,
            Op::Gte => n >= *want,
            Op::Lt => n < *want,
            Op::Lte => n <= *want,
            _ => false,
        },
        (V::B(b), Value::Bool(want)) => b == *want,
        (V::D(d), Value::Str(s)) => {
            let want = normalize_date(s).ok_or_else(|| Error::InvalidValue {
                field: "req.created_at".into(),
                reason: "bad date".into(),
            })?;
            let d = normalize_date(&d).unwrap_or(d);
            match op {
                Op::Eq => d == want,
                Op::Gt => d > want,
                Op::Gte => d >= want,
                Op::Lt => d < want,
                Op::Lte => d <= want,
                _ => false,
            }
        }
        _ => false,
    };
    Ok(r != negate)
}

fn cmp_eq(op: Op, eq: bool) -> bool {
    op == Op::Eq && eq
}

fn contains_ci(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    hay.windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

/// SQL LIKE: `%` any run, `_` one byte, ASCII case-insensitive.
fn like(s: &[u8], p: &[u8]) -> bool {
    let (mut si, mut pi) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == b'_' || p[pi].eq_ignore_ascii_case(&s[si])) {
            si += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == b'%' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'%' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg<'a>(resp: Option<ResponseView<'a>>) -> MessageView<'a> {
        MessageView {
            id: 7,
            method: "POST",
            host: "api.example.com",
            port: 443,
            path: "/v1/Login",
            query: "a=1",
            ext: "",
            raw: b"POST /v1/Login HTTP/1.1\r\nHost: api.example.com\r\n\r\nuser=SECRET",
            tls: true,
            created_at: "2026-01-02T03:04:05Z".into(),
            response: resp,
        }
    }

    fn t(q: &str, m: &MessageView) -> bool {
        matches(q, m, &|_| None).unwrap()
    }

    #[test]
    fn semantics() {
        let r = ResponseView {
            code: 403,
            raw: b"HTTP/1.1 403 Forbidden\r\n\r\ndenied",
            roundtrip: 30,
        };
        let with = msg(Some(r));
        let without = msg(None);
        assert!(t(r#"req.method.eq:"POST""#, &with));
        assert!(!t(r#"req.method.eq:"post""#, &with));
        assert!(t(r#"req.path.cont:"login""#, &with));
        assert!(t(r#"req.host.like:"%.EXAMPLE.com""#, &with));
        assert!(t(r#"req.path.regex:"^/v[0-9]+/""#, &with));
        assert!(t(r#"resp.code.gte:400 AND req.tls.eq:true"#, &with));
        assert!(!t(r#"resp.code.gte:400"#, &without));
        assert!(t(r#"resp.raw.ncont:"x""#, &without));
        assert!(t(r#""secret""#, &with));
        assert!(t(r#"req.created_at.gt:"2026-01-01T00:00:00Z""#, &with));
        assert!(t(
            r#"req.port.eq:80 OR req.port.eq:443 AND row.id.eq:7"#,
            &with
        ));
        assert!(t(r#"preset:"nope""#, &with));
        assert!(matches(r#"preset:"a""#, &with, &|n| (n == "a")
            .then(|| r#"req.method.eq:"GET""#.into()))
        .map(|b| !b)
        .unwrap());
    }

    #[test]
    fn like_patterns() {
        assert!(like(b"abc", b"a%"));
        assert!(like(b"abc", b"_b_"));
        assert!(!like(b"abc", b"b%"));
        assert!(like(b"", b"%"));
    }
}
