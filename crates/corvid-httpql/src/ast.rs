use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Clause(Clause),
    /// `preset:"name"`
    Preset(String),
    /// Bare string: full-text search over raw request and response.
    Text(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Namespace {
    Req,
    Resp,
    Row,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    ReqMethod,
    ReqHost,
    ReqPort,
    ReqPath,
    ReqQuery,
    ReqExt,
    ReqRaw,
    ReqLen,
    ReqTls,
    ReqCreatedAt,
    RespCode,
    RespRaw,
    RespLen,
    RespRoundtrip,
    RowId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Str,
    Bytes,
    Int,
    Bool,
    Date,
}

impl Field {
    pub fn lookup(ns: &str, name: &str) -> Option<Field> {
        use Field::*;
        Some(match (ns, name) {
            ("req", "method") => ReqMethod,
            ("req", "host") => ReqHost,
            ("req", "port") => ReqPort,
            ("req", "path") => ReqPath,
            ("req", "query") => ReqQuery,
            ("req", "ext") => ReqExt,
            ("req", "raw") => ReqRaw,
            ("req", "len") => ReqLen,
            ("req", "tls") => ReqTls,
            ("req", "created_at") => ReqCreatedAt,
            ("resp", "code") => RespCode,
            ("resp", "raw") => RespRaw,
            ("resp", "len") => RespLen,
            ("resp", "roundtrip") => RespRoundtrip,
            ("row", "id") => RowId,
            _ => return None,
        })
    }

    pub fn namespace(self) -> Namespace {
        use Field::*;
        match self {
            RespCode | RespRaw | RespLen | RespRoundtrip => Namespace::Resp,
            RowId => Namespace::Row,
            _ => Namespace::Req,
        }
    }

    pub fn kind(self) -> Kind {
        use Field::*;
        match self {
            ReqMethod | ReqHost | ReqPath | ReqQuery | ReqExt => Kind::Str,
            ReqRaw | RespRaw => Kind::Bytes,
            ReqPort | ReqLen | RespCode | RespLen | RespRoundtrip | RowId => Kind::Int,
            ReqTls => Kind::Bool,
            ReqCreatedAt => Kind::Date,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Eq,
    Ne,
    Gt,
    Gte,
    Lt,
    Lte,
    Cont,
    Ncont,
    Like,
    Nlike,
    Regex,
    Nregex,
}

impl Op {
    pub fn lookup(s: &str) -> Option<Op> {
        use Op::*;
        Some(match s {
            "eq" => Eq,
            "ne" => Ne,
            "gt" => Gt,
            "gte" => Gte,
            "lt" => Lt,
            "lte" => Lte,
            "cont" => Cont,
            "ncont" => Ncont,
            "like" => Like,
            "nlike" => Nlike,
            "regex" => Regex,
            "nregex" => Nregex,
            _ => return None,
        })
    }

    /// The positive form of a negated operator, if this is one.
    pub fn positive(self) -> Option<Op> {
        Some(match self {
            Op::Ne => Op::Eq,
            Op::Ncont => Op::Cont,
            Op::Nlike => Op::Like,
            Op::Nregex => Op::Regex,
            _ => return None,
        })
    }

    pub fn allowed_for(self, kind: Kind) -> bool {
        use Op::*;
        match kind {
            Kind::Str | Kind::Bytes => {
                matches!(self, Eq | Ne | Cont | Ncont | Like | Nlike | Regex | Nregex)
            }
            Kind::Int | Kind::Date => matches!(self, Eq | Ne | Gt | Gte | Lt | Lte),
            Kind::Bool => matches!(self, Eq | Ne),
        }
    }
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", format!("{self:?}").to_lowercase())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Str(String),
    Int(i64),
    Bool(bool),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Clause {
    pub field: Field,
    pub op: Op,
    pub value: Value,
}
