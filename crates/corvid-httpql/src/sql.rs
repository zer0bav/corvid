//! Compile HTTPQL to a SQLite `WHERE` fragment.
//!
//! Expected query shape (see `corvid-store`):
//! ```sql
//! FROM requests r LEFT JOIN responses s ON s.id = r.response_id
//! ```
//! with raw bytes in an attached database `raw` (`raw.blobs(id, data)`).
//! Regex operators use the SQLite `REGEXP` function, which the store registers.

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};

use crate::ast::{Clause, Expr, Field, Namespace, Op, Value};
use crate::Error;

#[derive(Debug, Clone, PartialEq)]
pub enum Param {
    Text(String),
    Int(i64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sql {
    pub where_clause: String,
    pub params: Vec<Param>,
}

/// Timestamp format used for stored `created_at` columns; sorts lexicographically.
pub fn format_date(d: &DateTime<Utc>) -> String {
    d.to_rfc3339_opts(SecondsFormat::Micros, true)
}

/// Parse an RFC 3339 timestamp or a bare `YYYY-MM-DD` date into the stored format.
pub fn normalize_date(s: &str) -> Option<String> {
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(format_date(&d.with_timezone(&Utc)));
    }
    let d = NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?;
    Some(format_date(&d.and_hms_opt(0, 0, 0)?.and_utc()))
}

const MAX_PRESET_DEPTH: usize = 8;

/// Compile an expression. `presets` resolves `preset:"name"` to its HTTPQL source;
/// an unknown preset matches everything.
pub fn compile(
    expr: &Expr,
    presets: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Result<Sql, Error> {
    let mut c = Compiler {
        params: Vec::new(),
        presets,
        depth: 0,
    };
    let where_clause = c.expr(expr)?;
    Ok(Sql {
        where_clause,
        params: c.params,
    })
}

struct Compiler<'a> {
    params: Vec<Param>,
    presets: &'a (dyn Fn(&str) -> Option<String> + Sync),
    depth: usize,
}

fn column(f: Field) -> &'static str {
    use Field::*;
    match f {
        ReqMethod => "r.method",
        ReqHost => "r.host",
        ReqPort => "r.port",
        ReqPath => "r.path",
        ReqQuery => "r.query",
        ReqExt => "r.file_extension",
        ReqRaw => "(SELECT data FROM raw.blobs WHERE id = r.raw_id)",
        ReqLen => "r.length",
        ReqTls => "r.is_tls",
        ReqCreatedAt => "r.created_at",
        RespCode => "s.status_code",
        RespRaw => "(SELECT data FROM raw.blobs WHERE id = s.raw_id)",
        RespLen => "s.length",
        RespRoundtrip => "s.roundtrip_time",
        RowId => "r.id",
    }
}

impl Compiler<'_> {
    fn push(&mut self, p: Param) -> &'static str {
        self.params.push(p);
        "?"
    }

    fn expr(&mut self, e: &Expr) -> Result<String, Error> {
        Ok(match e {
            Expr::And(a, b) => format!("({} AND {})", self.expr(a)?, self.expr(b)?),
            Expr::Or(a, b) => format!("({} OR {})", self.expr(a)?, self.expr(b)?),
            Expr::Text(t) => {
                let a = self.positive(Field::ReqRaw, Op::Cont, &Value::Str(t.clone()))?;
                let b = self.positive(Field::RespRaw, Op::Cont, &Value::Str(t.clone()))?;
                format!("({a} OR (s.id IS NOT NULL AND {b}))")
            }
            Expr::Preset(name) => match (self.presets)(name) {
                None => "1".into(),
                Some(src) => {
                    if self.depth >= MAX_PRESET_DEPTH {
                        return Err(Error::PresetDepth);
                    }
                    match crate::parse(&src)? {
                        None => "1".into(),
                        Some(inner) => {
                            self.depth += 1;
                            let s = self.expr(&inner);
                            self.depth -= 1;
                            s?
                        }
                    }
                }
            },
            Expr::Clause(c) => self.clause(c)?,
        })
    }

    fn clause(&mut self, c: &Clause) -> Result<String, Error> {
        let resp = c.field.namespace() == Namespace::Resp;
        match c.op.positive() {
            // Negations: NOT(positive). A missing response satisfies a negation.
            Some(pos) => {
                let p = self.positive(c.field, pos, &c.value)?;
                Ok(if resp {
                    format!("(s.id IS NULL OR NOT {p})")
                } else {
                    format!("(NOT {p})")
                })
            }
            None => {
                let p = self.positive(c.field, c.op, &c.value)?;
                Ok(if resp {
                    format!("(s.id IS NOT NULL AND {p})")
                } else {
                    p
                })
            }
        }
    }

    fn positive(&mut self, f: Field, op: Op, v: &Value) -> Result<String, Error> {
        let col = column(f);
        let invalid = |reason: &str| Error::InvalidValue {
            field: format!("{f:?}"),
            reason: reason.into(),
        };
        let param = match (f, v) {
            (Field::ReqCreatedAt, Value::Str(s)) => {
                Param::Text(normalize_date(s).ok_or_else(|| invalid("bad date"))?)
            }
            (_, Value::Str(s)) => Param::Text(s.clone()),
            (_, Value::Int(n)) => Param::Int(*n),
            (_, Value::Bool(b)) => Param::Int(*b as i64),
        };
        let q = self.push(param);
        Ok(match op {
            Op::Eq => format!("({col} = {q})"),
            Op::Gt => format!("({col} > {q})"),
            Op::Gte => format!("({col} >= {q})"),
            Op::Lt => format!("({col} < {q})"),
            Op::Lte => format!("({col} <= {q})"),
            Op::Cont => format!("(instr(lower(CAST({col} AS TEXT)), lower({q})) > 0)"),
            Op::Like => format!("(CAST({col} AS TEXT) LIKE {q})"),
            Op::Regex => format!("(CAST({col} AS TEXT) REGEXP {q})"),
            Op::Ne | Op::Ncont | Op::Nlike | Op::Nregex => {
                unreachable!("negations are handled in clause()")
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(q: &str) -> Sql {
        compile(&crate::parse(q).unwrap().unwrap(), &|n| {
            (n == "api").then(|| r#"req.path.cont:"/api""#.to_string())
        })
        .unwrap()
    }

    #[test]
    fn eq_and_negation() {
        let s = c(r#"req.method.eq:"GET" AND resp.code.ne:200"#);
        assert_eq!(
            s.where_clause,
            "((r.method = ?) AND (s.id IS NULL OR NOT (s.status_code = ?)))"
        );
        assert_eq!(s.params, vec![Param::Text("GET".into()), Param::Int(200)]);
    }

    #[test]
    fn presets() {
        assert!(c(r#"preset:"api""#).where_clause.contains("instr"));
        assert_eq!(c(r#"preset:"nope""#).where_clause, "1");
    }

    #[test]
    fn dates() {
        assert_eq!(
            normalize_date("2026-01-01").unwrap(),
            "2026-01-01T00:00:00.000000Z"
        );
        assert_eq!(
            normalize_date("2026-01-01T03:00:00+03:00").unwrap(),
            "2026-01-01T00:00:00.000000Z"
        );
    }
}
