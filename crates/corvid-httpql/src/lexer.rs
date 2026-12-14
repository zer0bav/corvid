use crate::Error;

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    LParen,
    RParen,
    Dot,
    Colon,
    And,
    Or,
    Ident(String),
    Str(String),
    Int(i64),
}

pub fn lex(input: &str) -> Result<Vec<(Tok, usize)>, Error> {
    let mut out = Vec::new();
    let chars: Vec<(usize, char)> = input.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let (pos, c) = chars[i];
        match c {
            c if c.is_whitespace() => i += 1,
            '(' => {
                out.push((Tok::LParen, pos));
                i += 1
            }
            ')' => {
                out.push((Tok::RParen, pos));
                i += 1
            }
            '.' => {
                out.push((Tok::Dot, pos));
                i += 1
            }
            ':' => {
                out.push((Tok::Colon, pos));
                i += 1
            }
            '"' => {
                let mut s = String::new();
                i += 1;
                loop {
                    let Some(&(_, c)) = chars.get(i) else {
                        return Err(Error::UnterminatedString(pos));
                    };
                    i += 1;
                    match c {
                        '"' => break,
                        '\\' => {
                            let Some(&(_, n)) = chars.get(i) else {
                                return Err(Error::UnterminatedString(pos));
                            };
                            i += 1;
                            match n {
                                'n' => s.push('\n'),
                                'r' => s.push('\r'),
                                't' => s.push('\t'),
                                other => s.push(other),
                            }
                        }
                        c => s.push(c),
                    }
                }
                out.push((Tok::Str(s), pos));
            }
            c if c.is_ascii_digit()
                || (c == '-' && chars.get(i + 1).is_some_and(|(_, d)| d.is_ascii_digit())) =>
            {
                let start = i;
                i += 1;
                while chars.get(i).is_some_and(|(_, d)| d.is_ascii_digit()) {
                    i += 1;
                }
                let s: String = chars[start..i].iter().map(|(_, c)| c).collect();
                let n = s
                    .parse()
                    .map_err(|_| Error::UnexpectedChar { ch: c, pos })?;
                out.push((Tok::Int(n), pos));
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while chars
                    .get(i)
                    .is_some_and(|(_, d)| d.is_ascii_alphanumeric() || *d == '_')
                {
                    i += 1;
                }
                let s: String = chars[start..i].iter().map(|(_, c)| c).collect();
                let tok = match s.as_str() {
                    "AND" | "and" => Tok::And,
                    "OR" | "or" => Tok::Or,
                    _ => Tok::Ident(s),
                };
                out.push((tok, pos));
            }
            ch => return Err(Error::UnexpectedChar { ch, pos }),
        }
    }
    Ok(out)
}
