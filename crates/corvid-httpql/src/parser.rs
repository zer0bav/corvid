use crate::ast::{Clause, Expr, Field, Kind, Op, Value};
use crate::lexer::{lex, Tok};
use crate::Error;

/// Parse an HTTPQL query. An empty (or whitespace-only) query returns `None`: no filter.
pub fn parse(input: &str) -> Result<Option<Expr>, Error> {
    let toks = lex(input)?;
    if toks.is_empty() {
        return Ok(None);
    }
    let mut p = Parser {
        toks,
        i: 0,
        end: input.len(),
    };
    let e = p.or_expr()?;
    if let Some((t, pos)) = p.toks.get(p.i) {
        return Err(Error::Unexpected {
            found: format!("{t:?}"),
            expected: "AND, OR or end of query",
            pos: *pos,
        });
    }
    Ok(Some(e))
}

struct Parser {
    toks: Vec<(Tok, usize)>,
    i: usize,
    end: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.i).map(|(t, _)| t)
    }

    fn next(&mut self, expected: &'static str) -> Result<(Tok, usize), Error> {
        let t = self.toks.get(self.i).cloned().ok_or(Error::Unexpected {
            found: "end of query".into(),
            expected,
            pos: self.end,
        })?;
        self.i += 1;
        Ok(t)
    }

    fn expect(&mut self, want: Tok, expected: &'static str) -> Result<(), Error> {
        let (t, pos) = self.next(expected)?;
        if t != want {
            return Err(Error::Unexpected {
                found: format!("{t:?}"),
                expected,
                pos,
            });
        }
        Ok(())
    }

    fn or_expr(&mut self) -> Result<Expr, Error> {
        let mut l = self.and_expr()?;
        while self.peek() == Some(&Tok::Or) {
            self.i += 1;
            let r = self.and_expr()?;
            l = Expr::Or(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn and_expr(&mut self) -> Result<Expr, Error> {
        let mut l = self.primary()?;
        while self.peek() == Some(&Tok::And) {
            self.i += 1;
            let r = self.primary()?;
            l = Expr::And(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn primary(&mut self) -> Result<Expr, Error> {
        let (t, pos) = self.next("a clause, a string or '('")?;
        match t {
            Tok::LParen => {
                let e = self.or_expr()?;
                self.expect(Tok::RParen, "')'")?;
                Ok(e)
            }
            Tok::Str(s) => Ok(Expr::Text(s)),
            Tok::Ident(id) if id == "preset" => {
                self.expect(Tok::Colon, "':'")?;
                match self.next("a preset name string")? {
                    (Tok::Str(s), _) => Ok(Expr::Preset(s)),
                    (t, pos) => Err(Error::Unexpected {
                        found: format!("{t:?}"),
                        expected: "a preset name string",
                        pos,
                    }),
                }
            }
            Tok::Ident(ns) => self.clause(ns),
            t => Err(Error::Unexpected {
                found: format!("{t:?}"),
                expected: "a clause, a string or '('",
                pos,
            }),
        }
    }

    fn ident(&mut self, expected: &'static str) -> Result<String, Error> {
        match self.next(expected)? {
            (Tok::Ident(s), _) => Ok(s),
            (t, pos) => Err(Error::Unexpected {
                found: format!("{t:?}"),
                expected,
                pos,
            }),
        }
    }

    fn clause(&mut self, ns: String) -> Result<Expr, Error> {
        self.expect(Tok::Dot, "'.'")?;
        let name = self.ident("a field name")?;
        let full = format!("{ns}.{name}");
        let field = Field::lookup(&ns, &name).ok_or_else(|| Error::UnknownField(full.clone()))?;
        self.expect(Tok::Dot, "'.'")?;
        let op_s = self.ident("an operator")?;
        let op = Op::lookup(&op_s).ok_or_else(|| Error::InvalidOperator {
            field: full.clone(),
            op: op_s.clone(),
        })?;
        if !op.allowed_for(field.kind()) {
            return Err(Error::InvalidOperator {
                field: full,
                op: op_s,
            });
        }
        self.expect(Tok::Colon, "':'")?;
        let (vt, _) = self.next("a value")?;
        let bad = |reason: &str| Error::InvalidValue {
            field: full.clone(),
            reason: reason.into(),
        };
        let value = match (field.kind(), vt) {
            (Kind::Str | Kind::Bytes, Tok::Str(s)) => {
                if matches!(op, Op::Regex | Op::Nregex) {
                    regex_check(&s).map_err(|e| bad(&e))?;
                }
                Value::Str(s)
            }
            (Kind::Date, Tok::Str(s)) => {
                crate::sql::normalize_date(&s).ok_or_else(|| bad("expected an RFC 3339 date"))?;
                Value::Str(s)
            }
            (Kind::Int, Tok::Int(n)) => Value::Int(n),
            (Kind::Bool, Tok::Ident(b)) if b == "true" => Value::Bool(true),
            (Kind::Bool, Tok::Ident(b)) if b == "false" => Value::Bool(false),
            (Kind::Int, _) => return Err(bad("expected an integer")),
            (Kind::Bool, _) => return Err(bad("expected true or false")),
            _ => return Err(bad("expected a double-quoted string")),
        };
        Ok(Expr::Clause(Clause { field, op, value }))
    }
}

/// Light validation so obviously broken patterns fail at parse time.
/// (Full compilation happens in the database's REGEXP function.)
fn regex_check(s: &str) -> Result<(), String> {
    let mut depth = 0i32;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            esc = false;
            continue;
        }
        match c {
            '\\' => esc = true,
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return Err("unbalanced ')'".into());
        }
    }
    if depth != 0 {
        return Err("unbalanced '('".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(q: &str) -> Expr {
        parse(q).unwrap_or_else(|e| panic!("{q}: {e}")).unwrap()
    }

    #[test]
    fn valid_queries() {
        for q in [
            r#"req.method.eq:"GET""#,
            r#"req.method.eq:"GET" AND resp.code.gt:399"#,
            r#"req.host.cont:"x" OR (req.path.like:"/api%" and resp.len.lt:100)"#,
            r#""admin""#,
            r#"resp.roundtrip.gte:100 AND req.tls.eq:true AND req.ext.eq:".js" AND row.id.gt:1 AND req.raw.regex:"a.b""#,
            r#"req.created_at.gt:"2026-01-01T00:00:00Z""#,
            r#"req.method.ne:"GET" AND req.query.ncont:"a" AND resp.raw.nregex:"zzzq" AND req.host.nlike:"%x%""#,
            r#"preset:"x""#,
            r#"req.path.cont:"a\"b""#,
        ] {
            ok(q);
        }
        assert_eq!(parse("   ").unwrap(), None);
    }

    #[test]
    fn invalid_queries() {
        for q in [
            r#"req.method.foo:"x""#,
            r#"req.host.eq:"a" req.port.eq:80"#,
            r#"source.eq:"automate""#,
            r#"resp.code.gt:"399""#,
            r#"req.host.cont:'example'"#,
            r#"REQ.METHOD.EQ:"GET""#,
            r#"req.method.eq:GET"#,
            r#"req.port.cont:"1""#,
            r#"(req.port.eq:1"#,
            r#"req.tls.eq:"true""#,
            r#"req.raw.regex:"(a""#,
            r#"req.method.eq:"GET" AND"#,
        ] {
            assert!(parse(q).is_err(), "should fail: {q}");
        }
    }

    #[test]
    fn and_binds_tighter_than_or() {
        let e = ok(r#"req.path.cont:"a" OR req.path.cont:"b" AND req.port.eq:1"#);
        match e {
            Expr::Or(_, r) => assert!(matches!(*r, Expr::And(_, _))),
            other => panic!("{other:?}"),
        }
    }
}
