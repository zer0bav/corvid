//! StreamQL: a small filter language for recorded WebSocket messages, the
//! WebSocket analogue of HTTPQL. Evaluated in memory (message volumes are far
//! smaller than HTTP history), it supports `AND`/`OR`/`NOT`, parentheses, and
//! these atoms:
//!
//! - `dir:client` | `c` | `c2s` | `server` | `s` | `s2c` — message direction
//! - `format:text` | `t` | `binary` | `b`  (also `fmt:`) — message format
//! - `len:>N` | `>=N` | `<N` | `<=N` | `=N` | `N` — payload length
//! - `contains:TEXT` — case-insensitive substring of the payload (TEXT may be quoted)
//! - `regex:TEXT` — a regular expression matched against the payload
//! - a bare word or `"quoted string"` — shorthand for `contains:`
//!
//! Example: `dir:c2s AND (contains:token OR regex:"id=\d+") AND NOT format:binary`

use regex::Regex;

/// The fields of one message a query is evaluated against.
pub struct MsgView<'a> {
    /// The stored direction string, e.g. `CLIENT_TO_SERVER`.
    pub direction: &'a str,
    /// The stored format string, e.g. `TEXT` / `BINARY`.
    pub format: &'a str,
    pub length: usize,
    pub payload: &'a [u8],
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Dir {
    ClientToServer,
    ServerToClient,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Fmt {
    Text,
    Binary,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Cmp {
    Gt,
    Ge,
    Lt,
    Le,
    Eq,
}

enum Atom {
    Dir(Dir),
    Format(Fmt),
    Len(Cmp, usize),
    Contains(String),
    Regex(Regex),
}

enum Expr {
    Atom(Atom),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

impl Atom {
    fn matches(&self, m: &MsgView) -> bool {
        match self {
            Atom::Dir(d) => match d {
                Dir::ClientToServer => m.direction.eq_ignore_ascii_case("CLIENT_TO_SERVER"),
                Dir::ServerToClient => m.direction.eq_ignore_ascii_case("SERVER_TO_CLIENT"),
            },
            Atom::Format(f) => match f {
                Fmt::Text => m.format.eq_ignore_ascii_case("TEXT"),
                Fmt::Binary => !m.format.eq_ignore_ascii_case("TEXT"),
            },
            Atom::Len(cmp, n) => {
                let len = m.length;
                match cmp {
                    Cmp::Gt => len > *n,
                    Cmp::Ge => len >= *n,
                    Cmp::Lt => len < *n,
                    Cmp::Le => len <= *n,
                    Cmp::Eq => len == *n,
                }
            }
            Atom::Contains(needle) => {
                let hay = String::from_utf8_lossy(m.payload).to_lowercase();
                hay.contains(&needle.to_lowercase())
            }
            Atom::Regex(re) => re.is_match(&String::from_utf8_lossy(m.payload)),
        }
    }
}

impl Expr {
    fn matches(&self, m: &MsgView) -> bool {
        match self {
            Expr::Atom(a) => a.matches(m),
            Expr::Not(e) => !e.matches(m),
            Expr::And(a, b) => a.matches(m) && b.matches(m),
            Expr::Or(a, b) => a.matches(m) || b.matches(m),
        }
    }
}

/// A compiled StreamQL query. An empty query matches everything.
pub struct Query(Option<Expr>);

impl Query {
    pub fn matches(&self, m: &MsgView) -> bool {
        match &self.0 {
            None => true,
            Some(e) => e.matches(m),
        }
    }
}

// ---- lexer ----

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    LParen,
    RParen,
    And,
    Or,
    Not,
    Word(String),
}

fn lex(input: &str) -> Result<Vec<Tok>, String> {
    let mut toks = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(&ch) = chars.peek() {
        match ch {
            c if c.is_whitespace() => {
                chars.next();
            }
            '(' => {
                chars.next();
                toks.push(Tok::LParen);
            }
            ')' => {
                chars.next();
                toks.push(Tok::RParen);
            }
            '-' => {
                // Leading `-` is NOT shorthand, but a `-` inside a word stays part of it.
                let is_prefix = toks
                    .last()
                    .map(|t| matches!(t, Tok::LParen | Tok::And | Tok::Or | Tok::Not))
                    .unwrap_or(true);
                if is_prefix {
                    chars.next();
                    toks.push(Tok::Not);
                } else {
                    toks.push(Tok::Word(read_word(&mut chars)?));
                }
            }
            '"' | '\'' => {
                let quote = ch;
                chars.next();
                let mut s = String::new();
                let mut closed = false;
                while let Some(c) = chars.next() {
                    if c == '\\' {
                        // Only `\"`/`\'` and `\\` are unescaped; keep every other
                        // backslash literal so regex escapes (e.g. `\d`) survive.
                        match chars.peek() {
                            Some(&n) if n == quote || n == '\\' => {
                                s.push(n);
                                chars.next();
                            }
                            _ => s.push('\\'),
                        }
                    } else if c == quote {
                        closed = true;
                        break;
                    } else {
                        s.push(c);
                    }
                }
                if !closed {
                    return Err("unterminated quoted string".into());
                }
                // A quoted string directly after a `field:` joins it.
                if let Some(Tok::Word(w)) = toks.last_mut() {
                    if w.ends_with(':') {
                        w.push_str(&s);
                        continue;
                    }
                }
                toks.push(Tok::Word(format!("contains:{s}")));
            }
            _ => {
                let w = read_word(&mut chars)?;
                match w.to_ascii_uppercase().as_str() {
                    "AND" => toks.push(Tok::And),
                    "OR" => toks.push(Tok::Or),
                    "NOT" => toks.push(Tok::Not),
                    _ => toks.push(Tok::Word(w)),
                }
            }
        }
    }
    Ok(toks)
}

fn read_word(chars: &mut std::iter::Peekable<std::str::Chars>) -> Result<String, String> {
    let mut w = String::new();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() || c == '(' || c == ')' {
            break;
        }
        // A quote starts a new token (handled by the caller), unless it opens a value.
        if (c == '"' || c == '\'') && !w.ends_with(':') {
            break;
        }
        if c == '"' || c == '\'' {
            break;
        }
        w.push(c);
        chars.next();
    }
    Ok(w)
}

// ---- parser (recursive descent: or -> and -> not -> primary) ----

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Some(Tok::Or)) {
            self.pos += 1;
            let right = self.parse_and()?;
            left = Expr::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_not()?;
        loop {
            match self.peek() {
                Some(Tok::And) => {
                    self.pos += 1;
                    let right = self.parse_not()?;
                    left = Expr::And(Box::new(left), Box::new(right));
                }
                // Implicit AND: another primary with no explicit operator.
                Some(Tok::Not | Tok::LParen | Tok::Word(_)) => {
                    let right = self.parse_not()?;
                    left = Expr::And(Box::new(left), Box::new(right));
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Expr, String> {
        if matches!(self.peek(), Some(Tok::Not)) {
            self.pos += 1;
            return Ok(Expr::Not(Box::new(self.parse_not()?)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.peek().cloned() {
            Some(Tok::LParen) => {
                self.pos += 1;
                let e = self.parse_or()?;
                if !matches!(self.peek(), Some(Tok::RParen)) {
                    return Err("expected )".into());
                }
                self.pos += 1;
                Ok(e)
            }
            Some(Tok::Word(w)) => {
                self.pos += 1;
                Ok(Expr::Atom(parse_atom(&w)?))
            }
            other => Err(format!("unexpected token: {other:?}")),
        }
    }
}

fn parse_atom(word: &str) -> Result<Atom, String> {
    let (field, value) = match word.split_once(':') {
        Some((f, v)) => (f.to_ascii_lowercase(), v.to_string()),
        None => ("contains".to_string(), word.to_string()),
    };
    match field.as_str() {
        "dir" | "direction" => match value.to_ascii_lowercase().as_str() {
            "client" | "c" | "c2s" | "out" | "request" | "req" => {
                Ok(Atom::Dir(Dir::ClientToServer))
            }
            "server" | "s" | "s2c" | "in" | "response" | "resp" => {
                Ok(Atom::Dir(Dir::ServerToClient))
            }
            v => Err(format!("unknown direction {v:?} (use client/server)")),
        },
        "format" | "fmt" => match value.to_ascii_lowercase().as_str() {
            "text" | "t" | "txt" => Ok(Atom::Format(Fmt::Text)),
            "binary" | "bin" | "b" => Ok(Atom::Format(Fmt::Binary)),
            v => Err(format!("unknown format {v:?} (use text/binary)")),
        },
        "len" | "length" => parse_len(&value),
        "contains" | "has" => Ok(Atom::Contains(value)),
        "regex" | "re" | "matches" => Regex::new(&value)
            .map(Atom::Regex)
            .map_err(|e| format!("invalid regex: {e}")),
        other => Err(format!("unknown field {other:?}")),
    }
}

fn parse_len(value: &str) -> Result<Atom, String> {
    let (cmp, num) = if let Some(n) = value.strip_prefix(">=") {
        (Cmp::Ge, n)
    } else if let Some(n) = value.strip_prefix("<=") {
        (Cmp::Le, n)
    } else if let Some(n) = value.strip_prefix('>') {
        (Cmp::Gt, n)
    } else if let Some(n) = value.strip_prefix('<') {
        (Cmp::Lt, n)
    } else if let Some(n) = value.strip_prefix('=') {
        (Cmp::Eq, n)
    } else {
        (Cmp::Eq, value)
    };
    let n: usize = num
        .trim()
        .parse()
        .map_err(|_| format!("len expects a number, got {num:?}"))?;
    Ok(Atom::Len(cmp, n))
}

/// Parse a StreamQL query. An empty or whitespace-only string matches everything.
pub fn parse(input: &str) -> Result<Query, String> {
    if input.trim().is_empty() {
        return Ok(Query(None));
    }
    let toks = lex(input)?;
    if toks.is_empty() {
        return Ok(Query(None));
    }
    let mut p = Parser { toks, pos: 0 };
    let e = p.parse_or()?;
    if p.pos != p.toks.len() {
        return Err(format!("unexpected trailing input near token {}", p.pos));
    }
    Ok(Query(Some(e)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view<'a>(dir: &'a str, fmt: &'a str, payload: &'a [u8]) -> MsgView<'a> {
        MsgView {
            direction: dir,
            format: fmt,
            length: payload.len(),
            payload,
        }
    }

    #[test]
    fn empty_matches_all() {
        let q = parse("   ").unwrap();
        assert!(q.matches(&view("CLIENT_TO_SERVER", "TEXT", b"anything")));
    }

    #[test]
    fn dir_and_format() {
        let q = parse("dir:c2s format:text").unwrap();
        assert!(q.matches(&view("CLIENT_TO_SERVER", "TEXT", b"x")));
        assert!(!q.matches(&view("SERVER_TO_CLIENT", "TEXT", b"x")));
        assert!(!q.matches(&view("CLIENT_TO_SERVER", "BINARY", b"x")));
    }

    #[test]
    fn contains_is_case_insensitive_and_bare() {
        let q = parse("Token").unwrap();
        assert!(q.matches(&view("CLIENT_TO_SERVER", "TEXT", b"here is a TOKEN=abc")));
        assert!(!q.matches(&view("CLIENT_TO_SERVER", "TEXT", b"nothing")));
    }

    #[test]
    fn len_comparisons() {
        assert!(parse("len:>3")
            .unwrap()
            .matches(&view("x", "TEXT", b"abcd")));
        assert!(!parse("len:>3").unwrap().matches(&view("x", "TEXT", b"abc")));
        assert!(parse("len:<=3")
            .unwrap()
            .matches(&view("x", "TEXT", b"abc")));
        assert!(parse("len:5")
            .unwrap()
            .matches(&view("x", "TEXT", b"hello")));
    }

    #[test]
    fn boolean_and_parens_and_not() {
        let q =
            parse("dir:c2s AND (contains:alpha OR contains:beta) AND NOT format:binary").unwrap();
        assert!(q.matches(&view("CLIENT_TO_SERVER", "TEXT", b"the alpha one")));
        assert!(q.matches(&view("CLIENT_TO_SERVER", "TEXT", b"the beta one")));
        assert!(!q.matches(&view("CLIENT_TO_SERVER", "TEXT", b"the gamma one")));
        assert!(!q.matches(&view("CLIENT_TO_SERVER", "BINARY", b"the alpha one")));
        assert!(!q.matches(&view("SERVER_TO_CLIENT", "TEXT", b"the alpha one")));
    }

    #[test]
    fn negation_shorthand_and_quotes() {
        let q = parse(r#"-format:binary contains:"hello world""#).unwrap();
        assert!(q.matches(&view("x", "TEXT", b"say hello world!")));
        assert!(!q.matches(&view("x", "BINARY", b"say hello world!")));
        assert!(!q.matches(&view("x", "TEXT", b"hello")));
    }

    #[test]
    fn regex_atom() {
        let q = parse(r#"regex:"id=\d+""#).unwrap();
        assert!(q.matches(&view("x", "TEXT", b"user id=42 here")));
        assert!(!q.matches(&view("x", "TEXT", b"no number")));
    }

    #[test]
    fn errors_are_reported() {
        assert!(parse("dir:sideways").is_err());
        assert!(parse("len:abc").is_err());
        assert!(parse("(unbalanced").is_err());
        assert!(parse("regex:(").is_err());
        assert!(parse("bogus:field").is_err());
    }
}
