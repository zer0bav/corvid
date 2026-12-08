//! Shared domain types for Corvid.

pub mod http;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Where a stored request came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Source {
    Intercept,
    Replay,
    Automate,
    Import,
    Plugin,
    Workflow,
    Sample,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Intercept => "INTERCEPT",
            Source::Replay => "REPLAY",
            Source::Automate => "AUTOMATE",
            Source::Import => "IMPORT",
            Source::Plugin => "PLUGIN",
            Source::Workflow => "WORKFLOW",
            Source::Sample => "SAMPLE",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "INTERCEPT" => Source::Intercept,
            "REPLAY" => Source::Replay,
            "AUTOMATE" => Source::Automate,
            "IMPORT" => Source::Import,
            "PLUGIN" => Source::Plugin,
            "WORKFLOW" => Source::Workflow,
            "SAMPLE" => Source::Sample,
            _ => return None,
        })
    }
}

/// A request about to be stored (before it has an id).
#[derive(Debug, Clone)]
pub struct NewRequest {
    pub host: String,
    pub port: u16,
    pub is_tls: bool,
    pub method: String,
    pub path: String,
    pub query: String,
    pub raw: Vec<u8>,
    pub source: Source,
    pub alteration: Alteration,
    pub created_at: DateTime<Utc>,
}

/// Whether a stored message differs from what the client sent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Alteration {
    #[default]
    None,
    Manual,
    Tamper,
}

impl Alteration {
    pub fn as_str(self) -> &'static str {
        match self {
            Alteration::None => "NONE",
            Alteration::Manual => "MANUAL",
            Alteration::Tamper => "TAMPER",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "MANUAL" => Alteration::Manual,
            "TAMPER" => Alteration::Tamper,
            _ => Alteration::None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NewResponse {
    pub status_code: u16,
    pub raw: Vec<u8>,
    pub roundtrip_ms: i64,
    pub alteration: Alteration,
    pub created_at: DateTime<Utc>,
}

/// Split a request target into (path, query) where query has no leading `?`.
pub fn split_target(target: &str) -> (String, String) {
    match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    }
}

/// File extension of a path including the dot (`/a/b.js` → `.js`), or empty.
pub fn file_extension(path: &str) -> String {
    let last = path.rsplit('/').next().unwrap_or("");
    match last.rfind('.') {
        Some(i) if i + 1 < last.len() => last[i..].to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext() {
        assert_eq!(file_extension("/a/main.2b41.js"), ".js");
        assert_eq!(file_extension("/a.b/c"), "");
        assert_eq!(file_extension("/"), "");
        assert_eq!(file_extension("/x."), "");
    }

    #[test]
    fn target() {
        assert_eq!(split_target("/a?b=1"), ("/a".into(), "b=1".into()));
        assert_eq!(split_target("/a"), ("/a".into(), "".into()));
    }
}
