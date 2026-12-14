//! Persisted documents owned by the service layer.

use corvid_store::Doc;
use serde::{Deserialize, Serialize};

/// Serde helper: bytes as standard base64.
pub mod b64 {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        STANDARD.decode(s).map_err(serde::de::Error::custom)
    }
}

macro_rules! doc {
    ($t:ty, $k:literal) => {
        impl Doc for $t {
            const KIND: &'static str = $k;
        }
    };
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Scope {
    pub name: String,
    pub allowlist: Vec<String>,
    pub denylist: Vec<String>,
}
doc!(Scope, "scope");

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
pub enum QueryKind {
    #[default]
    Httpql,
    StreamQl,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct FilterPreset {
    pub name: String,
    pub alias: String,
    pub clause: String,
    #[serde(default)]
    pub kind: QueryKind,
    #[serde(default)]
    pub global: bool,
}
doc!(FilterPreset, "filter_preset");

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
pub enum VariableKind {
    #[default]
    Plain,
    Secret,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Variable {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub kind: VariableKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Environment {
    pub name: String,
    #[serde(default)]
    pub version: i32,
    pub variables: Vec<Variable>,
    /// The always-present global environment.
    #[serde(default)]
    pub global: bool,
}
doc!(Environment, "environment");

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ReplayCollection {
    pub name: String,
}
doc!(ReplayCollection, "replay_collection");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReplaySettings {
    pub update_content_length: bool,
    pub connection_close: bool,
    #[serde(default)]
    pub follow_redirects: bool,
}

impl Default for ReplaySettings {
    fn default() -> Self {
        ReplaySettings {
            update_content_length: true,
            connection_close: false,
            follow_redirects: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ReplaySession {
    pub name: String,
    pub collection_id: i64,
    pub active_entry: Option<i64>,
    #[serde(default)]
    pub settings: ReplaySettings,
}
doc!(ReplaySession, "replay_session");

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Connection {
    pub host: String,
    pub port: u16,
    pub is_tls: bool,
    #[serde(default)]
    pub sni: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ReplayDraft {
    #[serde(with = "b64")]
    pub raw: Vec<u8>,
    pub connection: Connection,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ReplayEntry {
    pub session_id: i64,
    #[serde(with = "b64")]
    pub raw: Vec<u8>,
    pub connection: Connection,
    pub request_id: Option<i64>,
    pub error: Option<String>,
    /// Unix milliseconds.
    pub created_at: i64,
    pub draft: Option<ReplayDraft>,
}
doc!(ReplayEntry, "replay_entry");

impl ReplayEntry {
    /// What the editor shows: the draft if there is one, else what was sent.
    pub fn current(&self) -> (&[u8], &Connection) {
        match &self.draft {
            Some(d) => (&d.raw, &d.connection),
            None => (&self.raw, &self.connection),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct TamperCollection {
    pub name: String,
}
doc!(TamperCollection, "tamper_collection");

/// Which part of a message a rule edits.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Section {
    RequestMethod,
    RequestPath,
    RequestQuery,
    RequestBody,
    RequestFirstLine,
    RequestHeader,
    RequestAll,
    RequestSni,
    ResponseBody,
    ResponseStatusCode,
    ResponseFirstLine,
    ResponseHeader,
    ResponseAll,
    WsUpstream,
    WsDownstream,
}

impl Section {
    pub fn is_request(self) -> bool {
        matches!(
            self,
            Section::RequestMethod
                | Section::RequestPath
                | Section::RequestQuery
                | Section::RequestBody
                | Section::RequestFirstLine
                | Section::RequestHeader
                | Section::RequestAll
                | Section::RequestSni
        )
    }
    pub fn is_response(self) -> bool {
        matches!(
            self,
            Section::ResponseBody
                | Section::ResponseStatusCode
                | Section::ResponseFirstLine
                | Section::ResponseHeader
                | Section::ResponseAll
        )
    }
    pub const ALL: [Section; 15] = [
        Section::RequestMethod,
        Section::RequestPath,
        Section::RequestQuery,
        Section::RequestBody,
        Section::RequestFirstLine,
        Section::RequestHeader,
        Section::RequestAll,
        Section::RequestSni,
        Section::ResponseBody,
        Section::ResponseStatusCode,
        Section::ResponseFirstLine,
        Section::ResponseHeader,
        Section::ResponseAll,
        Section::WsUpstream,
        Section::WsDownstream,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Section::RequestMethod => "Request method",
            Section::RequestPath => "Request path",
            Section::RequestQuery => "Request query",
            Section::RequestBody => "Request body",
            Section::RequestFirstLine => "Request first line",
            Section::RequestHeader => "Request header",
            Section::RequestAll => "Request (all)",
            Section::RequestSni => "Request SNI",
            Section::ResponseBody => "Response body",
            Section::ResponseStatusCode => "Response status code",
            Section::ResponseFirstLine => "Response first line",
            Section::ResponseHeader => "Response header",
            Section::ResponseAll => "Response (all)",
            Section::WsUpstream => "WebSocket upstream",
            Section::WsDownstream => "WebSocket downstream",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Matcher {
    /// Literal substring.
    Value(String),
    Regex(String),
    /// The whole section.
    Full,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Replacer {
    Term(String),
    Workflow(String),
}

impl Replacer {
    pub fn term(&self) -> &str {
        match self {
            Replacer::Term(t) => t,
            Replacer::Workflow(_) => "",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Operation {
    Raw {
        matcher: Matcher,
        replacer: Replacer,
    },
    /// Set a named header / query parameter, or the method / status code (name unused).
    Update {
        name: String,
        replacer: Replacer,
    },
    Add {
        name: String,
        replacer: Replacer,
    },
    Remove {
        name: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TamperRule {
    pub collection_id: i64,
    pub name: String,
    pub section: Section,
    pub operation: Operation,
    /// HTTPQL condition.
    pub condition: Option<String>,
    /// Sources the rule applies to (`INTERCEPT`, `REPLAY`, ...). Empty means all.
    pub sources: Vec<String>,
    pub enabled: bool,
    #[serde(default)]
    pub rank: i64,
}
doc!(TamperRule, "tamper_rule");

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
pub enum WorkflowKind {
    #[default]
    Convert,
    Passive,
    Active,
}

/// One transform step in a convert workflow. Pure-Rust built-in nodes; the
/// codecs are shared with the Decoder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum WorkflowOp {
    Decode(crate::decoder::Codec),
    Encode(crate::decoder::Codec),
    Replace {
        find: String,
        replace: String,
        regex: bool,
    },
    Prefix(String),
    Suffix(String),
    // ---- active-only nodes (run against a request) ----
    /// Set (or add) a request header.
    SetHeader {
        name: String,
        value: String,
    },
    /// Send the current request to the original target; the response becomes the subject of `expect`.
    Send,
    /// Continue only if `pattern` (regex) matches the latest response (or the request, before any
    /// `send`). With `negate`, continue only if it does not match.
    Expect {
        pattern: String,
        negate: bool,
    },
    /// Report a finding on the latest sent request (or the source request).
    Finding {
        title: String,
    },
}

impl WorkflowOp {
    /// True for nodes that only make sense against a request (active workflows).
    pub fn is_active_only(&self) -> bool {
        matches!(
            self,
            WorkflowOp::SetHeader { .. }
                | WorkflowOp::Send
                | WorkflowOp::Expect { .. }
                | WorkflowOp::Finding { .. }
        )
    }
}

/// A workflow: an ordered chain of transform steps. Convert workflows run on a
/// blob and return a blob; passive/active kinds reuse the same chain.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Workflow {
    pub name: String,
    pub kind: WorkflowKind,
    pub enabled: bool,
    pub steps: Vec<WorkflowOp>,
}
doc!(Workflow, "workflow");

/// Intercept options, stored in the project kv table.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct InterceptOptions {
    pub request_enabled: bool,
    pub request_filter: Option<String>,
    pub response_enabled: bool,
    pub response_filter: Option<String>,
    pub ws_enabled: bool,
    pub scope_id: Option<i64>,
}
