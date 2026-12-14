//! HTTPQL: the filter language for HTTP history (see `spec/httpql.md`).
//!
//! `parse` turns a query string into an [`Expr`]; [`sql::compile`] turns an `Expr`
//! into a parameterised SQLite `WHERE` fragment for the Corvid store schema.

mod ast;
pub mod eval;
mod lexer;
mod parser;
pub mod sql;

pub use ast::{Clause, Expr, Field, Namespace, Op, Value};
pub use eval::{MessageView, ResponseView};
pub use parser::parse;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("unexpected character {ch:?} at {pos}")]
    UnexpectedChar { ch: char, pos: usize },
    #[error("unterminated string starting at {0}")]
    UnterminatedString(usize),
    #[error("unexpected token {found} at {pos}, expected {expected}")]
    Unexpected {
        found: String,
        expected: &'static str,
        pos: usize,
    },
    #[error("unknown field {0}")]
    UnknownField(String),
    #[error("operator {op} is not valid for field {field}")]
    InvalidOperator { field: String, op: String },
    #[error("invalid value for field {field}: {reason}")]
    InvalidValue { field: String, reason: String },
    #[error("preset nesting too deep")]
    PresetDepth,
}
