//! Traffic intelligence: a small, local, pure-Rust language model of the captured
//! traffic. No LLM and no network: everything is learned from the project history.
//!
//! * **Templates** - paths are tokenised and variable segments (ids, uuids, hashes,
//!   tokens, emails, dates) become placeholders: `/api/v1/users/42` -> `/api/v1/users/{id}`.
//! * **Endpoint prediction** - unseen endpoints that the observed structure implies:
//!   sub-resources seen on sibling resources, other API versions, other REST verbs,
//!   and high-value names next to known collections.
//! * **Parameter prediction** - names used elsewhere on the host, ranked by
//!   co-occurrence with the parameters the endpoint already takes.
//! * **Next request** - a first-order Markov chain over endpoint templates.
//! * **Classification** - tags such as auth, upload, IDOR / SSRF / redirect candidate,
//!   each with the reason it was given.
//! * **Anomalies** - responses that deviate from the endpoint's usual status, size or time.
//! * **Similar requests** - TF-IDF cosine over structural tokens.

use std::collections::{BTreeMap, HashMap, HashSet};

use corvid_core::http;
use serde::Serialize;

/// One captured exchange, as the model sees it.
#[derive(Debug, Clone, Default)]
pub struct Sample {
    pub id: i64,
    pub host: String,
    pub method: String,
    pub path: String,
    pub query: String,
    /// Raw request bytes (head + body). May be empty.
    pub request: Vec<u8>,
    pub status: Option<u16>,
    pub response_length: Option<i64>,
    pub roundtrip_ms: Option<i64>,
    /// Decoded response body (a prefix is enough). May be empty.
    pub response_body: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamLocation {
    Query,
    Body,
    Json,
    Multipart,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Param {
    pub name: String,
    pub value: String,
    pub location: ParamLocation,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct EndpointKey {
    pub host: String,
    pub method: String,
    pub template: String,
}

impl std::fmt::Display for EndpointKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}{}", self.method, self.host, self.template)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct EndpointPrediction {
    pub host: String,
    pub method: String,
    pub template: String,
    /// A concrete path to try, with placeholders filled from observed values.
    pub path: String,
    pub score: f32,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ParamPrediction {
    pub name: String,
    pub score: f32,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NextRequest {
    pub endpoint: EndpointKey,
    pub probability: f32,
    pub count: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Tag {
    pub kind: &'static str,
    pub label: &'static str,
    pub confidence: f32,
    pub reason: String,
}

/// A request worth testing, standing for every request of its endpoint that got the same tags.
#[derive(Debug, Clone, Serialize)]
pub struct Risky {
    pub id: i64,
    pub method: String,
    pub host: String,
    pub path: String,
    pub status: Option<u16>,
    pub tags: Vec<Tag>,
    /// Other requests of the same endpoint with the same tag kinds.
    pub similar: u32,
}

/// Tag kinds that describe a request without making it risky.
pub const NOT_RISKY: [&str; 2] = ["static", "api"];

/// Response fields that suggest the object belongs to someone.
const OWNER_FIELDS: [&str; 8] = [
    "\"email\"",
    "\"user_id\"",
    "\"userid\"",
    "\"owner\"",
    "\"account",
    "\"phone\"",
    "\"address\"",
    "\"username\"",
];

#[derive(Debug, Clone, Serialize)]
pub struct Anomaly {
    pub id: i64,
    pub endpoint: EndpointKey,
    pub kind: &'static str,
    pub score: f32,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Similar {
    pub id: i64,
    pub score: f32,
}

// ---------------------------------------------------------------------------
// Tokenising
// ---------------------------------------------------------------------------

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_uuid(s: &str) -> bool {
    let p: Vec<&str> = s.split('-').collect();
    p.len() == 5
        && [8, 4, 4, 4, 12]
            .iter()
            .zip(&p)
            .all(|(n, part)| part.len() == *n && is_hex(part))
}

fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && s.bytes()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

fn is_tokenish(s: &str) -> bool {
    if s.len() < 20 {
        return false;
    }
    let digits = s.bytes().filter(|b| b.is_ascii_digit()).count();
    let alpha = s.bytes().filter(|b| b.is_ascii_alphabetic()).count();
    let other_ok = s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.=~".contains(&b));
    other_ok && digits > 0 && alpha > 0 && !s.contains("--")
}

/// The placeholder for a variable path segment, or `None` for a literal one.
pub fn placeholder(seg: &str) -> Option<&'static str> {
    if seg.is_empty() {
        return None;
    }
    if seg.bytes().all(|b| b.is_ascii_digit()) {
        return Some("{id}");
    }
    if is_uuid(seg) {
        return Some("{uuid}");
    }
    if seg.len() >= 16 && is_hex(seg) {
        return Some("{hash}");
    }
    if is_date(seg) {
        return Some("{date}");
    }
    if seg.contains('@') && seg.contains('.') {
        return Some("{email}");
    }
    if is_tokenish(seg) {
        return Some("{token}");
    }
    None
}

fn is_placeholder(seg: &str) -> bool {
    seg.starts_with('{') && seg.ends_with('}')
}

/// `/api/v1/users/42/orders` -> `/api/v1/users/{id}/orders`.
pub fn template(path: &str) -> String {
    let path = path.split('?').next().unwrap_or("");
    if path.is_empty() || path == "/" {
        return "/".into();
    }
    let mut out = String::new();
    for seg in path.split('/').skip(1) {
        out.push('/');
        match placeholder(seg) {
            Some(p) => out.push_str(p),
            None => out.push_str(seg),
        }
    }
    out
}

fn segments(t: &str) -> Vec<&str> {
    t.split('/').filter(|s| !s.is_empty()).collect()
}

fn join(segs: &[&str]) -> String {
    if segs.is_empty() {
        "/".into()
    } else {
        format!("/{}", segs.join("/"))
    }
}

const STATIC_EXT: &[&str] = &[
    "js", "mjs", "css", "png", "jpg", "jpeg", "gif", "svg", "ico", "webp", "woff", "woff2", "ttf",
    "eot", "map", "mp4", "webm", "mp3",
];

fn is_static(path: &str) -> bool {
    let last = path.rsplit('/').next().unwrap_or("");
    match last.rsplit_once('.') {
        Some((_, ext)) => STATIC_EXT.contains(&ext.to_ascii_lowercase().as_str()),
        None => false,
    }
}

fn json_keys(v: &serde_json::Value, depth: usize, out: &mut Vec<(String, String)>) {
    if depth > 2 {
        return;
    }
    match v {
        serde_json::Value::Object(m) => {
            for (k, v) in m {
                let shown = match v {
                    serde_json::Value::String(s) => s.clone(),
                    serde_json::Value::Number(n) => n.to_string(),
                    serde_json::Value::Bool(b) => b.to_string(),
                    _ => String::new(),
                };
                out.push((k.clone(), shown));
                json_keys(v, depth + 1, out);
            }
        }
        serde_json::Value::Array(a) => {
            if let Some(first) = a.first() {
                json_keys(first, depth + 1, out);
            }
        }
        _ => {}
    }
}

/// Every parameter of a request: query string, urlencoded or JSON body, multipart fields.
pub fn params(s: &Sample) -> Vec<Param> {
    let mut out: Vec<Param> = http::parse_query(&s.query)
        .into_iter()
        .filter(|(k, _)| !k.is_empty())
        .map(|(name, value)| Param {
            name,
            value,
            location: ParamLocation::Query,
        })
        .collect();
    let Some(head) = http::parse_head(&s.request) else {
        return out;
    };
    let body = http::body(&s.request);
    if body.is_empty() {
        return out;
    }
    let ct = head
        .header("content-type")
        .unwrap_or("")
        .to_ascii_lowercase();
    if ct.contains("json") || (body.first() == Some(&b'{')) {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) {
            let mut kv = Vec::new();
            json_keys(&v, 0, &mut kv);
            out.extend(kv.into_iter().map(|(name, value)| Param {
                name,
                value,
                location: ParamLocation::Json,
            }));
        }
    } else if ct.contains("multipart/") {
        let text = String::from_utf8_lossy(body);
        for part in text.split("Content-Disposition:").skip(1) {
            if let Some(i) = part.find("name=\"") {
                let rest = &part[i + 6..];
                if let Some(end) = rest.find('"') {
                    out.push(Param {
                        name: rest[..end].to_string(),
                        value: String::new(),
                        location: ParamLocation::Multipart,
                    });
                }
            }
        }
    } else if ct.contains("x-www-form-urlencoded")
        || (!ct.contains("xml") && body.contains(&b'=') && !body.contains(&b'\n'))
    {
        let text = String::from_utf8_lossy(body);
        out.extend(
            http::parse_query(&text)
                .into_iter()
                .filter(|(k, _)| !k.is_empty())
                .map(|(name, value)| Param {
                    name,
                    value,
                    location: ParamLocation::Body,
                }),
        );
    }
    out
}

// ---------------------------------------------------------------------------
// Classification
// ---------------------------------------------------------------------------

const AUTH_WORDS: &[&str] = &[
    "login",
    "logout",
    "signin",
    "signup",
    "register",
    "auth",
    "oauth",
    "oauth2",
    "token",
    "session",
    "password",
    "reset",
    "2fa",
    "mfa",
    "otp",
    "sso",
    "saml",
    "callback",
    "authorize",
    "verify",
];
const ADMIN_WORDS: &[&str] = &[
    "admin",
    "administrator",
    "internal",
    "debug",
    "_debug",
    "manage",
    "management",
    "console",
    "actuator",
    "metrics",
    "staff",
    "superuser",
];
const SSRF_PARAMS: &[&str] = &[
    "url",
    "uri",
    "link",
    "src",
    "source",
    "dest",
    "destination",
    "callback",
    "callback_url",
    "webhook",
    "webhook_url",
    "feed",
    "host",
    "domain",
    "image_url",
    "imageurl",
    "img",
    "proxy",
    "fetch",
    "endpoint",
    "target",
    "site",
    "remote",
    "load",
    "preview",
];
const REDIRECT_PARAMS: &[&str] = &[
    "next",
    "redirect",
    "redirect_uri",
    "redirect_url",
    "redirecturl",
    "return",
    "returnurl",
    "return_url",
    "return_to",
    "returnto",
    "continue",
    "goto",
    "r",
    "back",
    "forward",
    "success_url",
    "cancel_url",
];
const FILE_PARAMS: &[&str] = &[
    "file", "filename", "path", "filepath", "template", "page", "include", "doc", "document",
    "folder", "dir", "download", "view", "layout", "lang",
];
const INJECT_PARAMS: &[&str] = &[
    "sort", "order", "orderby", "order_by", "sortby", "sort_by", "filter", "where", "q", "search",
    "query", "column", "field", "fields", "group", "groupby",
];
const ID_PARAMS: &[&str] = &[
    "id",
    "uid",
    "user",
    "userid",
    "user_id",
    "account",
    "account_id",
    "accountid",
    "owner",
    "owner_id",
    "customer_id",
    "order_id",
    "profile_id",
    "org_id",
    "team_id",
    "doc_id",
    "file_id",
    "invoice_id",
];

fn looks_like_url(v: &str) -> bool {
    let v = v.trim().to_ascii_lowercase();
    v.starts_with("http://")
        || v.starts_with("https://")
        || v.starts_with("//")
        || v.starts_with("http%3a")
        || v.starts_with("https%3a")
}

fn looks_like_jwt(v: &str) -> bool {
    v.split_whitespace().any(|w| {
        let w = w.trim_matches(|c: char| c == '"' || c == ';' || c == ',');
        let w = w.rsplit('=').next().unwrap_or(w);
        let p: Vec<&str> = w.split('.').collect();
        p.len() == 3 && p[0].starts_with("eyJ") && p[1].starts_with("eyJ") && p[2].len() > 8
    })
}

fn name_hits(params: &[Param], set: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = params
        .iter()
        .filter(|p| set.contains(&p.name.to_ascii_lowercase().as_str()))
        .map(|p| p.name.clone())
        .collect();
    v.sort();
    v.dedup();
    v
}

/// Tags describing what a request is and which bug classes it is a candidate for.
pub fn classify(s: &Sample) -> Vec<Tag> {
    let mut tags = Vec::new();
    let ps = params(s);
    let head = http::parse_head(&s.request);
    let path_l = s.path.to_ascii_lowercase();
    let words: Vec<&str> = path_l
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    let tmpl = template(&s.path);
    let ct = head
        .as_ref()
        .and_then(|h| h.header("content-type"))
        .unwrap_or("")
        .to_ascii_lowercase();
    let authed = head
        .as_ref()
        .is_some_and(|h| h.header("authorization").is_some() || h.header("cookie").is_some());

    if is_static(&s.path) {
        tags.push(Tag {
            kind: "static",
            label: "Static asset",
            confidence: 0.95,
            reason: "File extension of a static asset".into(),
        });
        return tags;
    }

    // Auth.
    let aw: Vec<&str> = words
        .iter()
        .copied()
        .filter(|w| AUTH_WORDS.contains(w))
        .collect();
    let pw: Vec<String> = ps
        .iter()
        .filter(|p| {
            matches!(
                p.name.to_ascii_lowercase().as_str(),
                "password" | "passwd" | "pwd" | "pass" | "otp" | "mfa_code" | "totp"
            )
        })
        .map(|p| p.name.clone())
        .collect();
    if !aw.is_empty() || !pw.is_empty() {
        let mut why = Vec::new();
        if !aw.is_empty() {
            why.push(format!("path mentions {}", aw.join(", ")));
        }
        if !pw.is_empty() {
            why.push(format!("credential field {}", pw.join(", ")));
        }
        tags.push(Tag {
            kind: "auth",
            label: "Authentication",
            confidence: if pw.is_empty() { 0.6 } else { 0.9 },
            reason: why.join("; "),
        });
    }

    // Upload.
    if ct.contains("multipart/form-data") || s.request.windows(10).any(|w| w == b"filename=\"") {
        tags.push(Tag {
            kind: "upload",
            label: "File upload",
            confidence: 0.9,
            reason: "multipart body with a file part".into(),
        });
    }

    // GraphQL.
    let gql_body = ps.iter().any(|p| {
        p.name == "query" && p.location == ParamLocation::Json && {
            let v = p.value.trim_start();
            v.starts_with('{')
                || v.starts_with("query")
                || v.starts_with("mutation")
                || v.starts_with("subscription")
        }
    });
    if path_l.contains("graphql") || gql_body {
        tags.push(Tag {
            kind: "graphql",
            label: "GraphQL",
            confidence: 0.9,
            reason: if gql_body {
                "JSON body carries a GraphQL query".into()
            } else {
                "path contains graphql".into()
            },
        });
    }

    // Admin / internal surface.
    let adm: Vec<&str> = words
        .iter()
        .copied()
        .filter(|w| ADMIN_WORDS.contains(w))
        .collect();
    if !adm.is_empty() {
        tags.push(Tag {
            kind: "admin",
            label: "Privileged surface",
            confidence: 0.7,
            reason: format!("path mentions {}", adm.join(", ")),
        });
    }

    // IDOR candidate: object identifiers on an authenticated request.
    let id_segs = segments(&tmpl)
        .iter()
        .filter(|s| matches!(**s, "{id}" | "{uuid}"))
        .count();
    let id_params: Vec<String> = ps
        .iter()
        .filter(|p| {
            let n = p.name.to_ascii_lowercase();
            (ID_PARAMS.contains(&n.as_str())
                || n.ends_with("_id")
                || n.ends_with("id") && n.len() <= 12)
                && (p.value.parse::<i64>().is_ok() || is_uuid(&p.value))
        })
        .map(|p| p.name.clone())
        .collect();
    if (id_segs > 0 || !id_params.is_empty()) && authed {
        let mut why = Vec::new();
        if id_segs > 0 {
            why.push(format!("{id_segs} object id(s) in the path"));
        }
        if !id_params.is_empty() {
            why.push(format!("id parameter(s) {}", id_params.join(", ")));
        }
        why.push("sent with credentials".into());
        tags.push(Tag {
            kind: "idor",
            label: "IDOR candidate",
            confidence: 0.55 + 0.1 * (id_params.len().min(2) as f32),
            reason: why.join("; "),
        });
    }

    // SSRF candidate.
    let ssrf: Vec<String> = ps
        .iter()
        .filter(|p| {
            SSRF_PARAMS.contains(&p.name.to_ascii_lowercase().as_str())
                || (looks_like_url(&p.value)
                    && !REDIRECT_PARAMS.contains(&p.name.to_ascii_lowercase().as_str()))
        })
        .map(|p| p.name.clone())
        .collect();
    if !ssrf.is_empty() {
        let url_val = ps
            .iter()
            .any(|p| ssrf.contains(&p.name) && looks_like_url(&p.value));
        tags.push(Tag {
            kind: "ssrf",
            label: "SSRF candidate",
            confidence: if url_val { 0.75 } else { 0.5 },
            reason: format!(
                "parameter(s) {} {}",
                ssrf.join(", "),
                if url_val {
                    "carry a URL"
                } else {
                    "name a remote resource"
                }
            ),
        });
    }

    // Open redirect candidate.
    let redir: Vec<String> = ps
        .iter()
        .filter(|p| {
            REDIRECT_PARAMS.contains(&p.name.to_ascii_lowercase().as_str())
                && (looks_like_url(&p.value) || p.value.starts_with('/'))
        })
        .map(|p| p.name.clone())
        .collect();
    if !redir.is_empty() {
        tags.push(Tag {
            kind: "redirect",
            label: "Open redirect candidate",
            confidence: 0.65,
            reason: format!("{} holds a URL or path", redir.join(", ")),
        });
    }

    // File / path traversal candidate.
    let files = name_hits(&ps, FILE_PARAMS);
    if !files.is_empty() {
        tags.push(Tag {
            kind: "file",
            label: "Path traversal candidate",
            confidence: 0.5,
            reason: format!("parameter(s) {} look like file names", files.join(", ")),
        });
    }

    // Injection-prone parameters.
    let inj = name_hits(&ps, INJECT_PARAMS);
    if !inj.is_empty() {
        tags.push(Tag {
            kind: "injection",
            label: "Injection-prone",
            confidence: 0.4,
            reason: format!("{} often reach queries unescaped", inj.join(", ")),
        });
    }

    // JWT in use.
    if let Some(h) = &head {
        let jwt = h.headers.iter().any(|x| {
            (x.name.eq_ignore_ascii_case("authorization") || x.name.eq_ignore_ascii_case("cookie"))
                && looks_like_jwt(&x.value)
        });
        if jwt || ps.iter().any(|p| looks_like_jwt(&p.value)) {
            tags.push(Tag {
                kind: "jwt",
                label: "JWT",
                confidence: 0.9,
                reason: "a JSON Web Token is sent".into(),
            });
        }
    }

    // Reflected input.
    if !s.response_body.is_empty() {
        let body = String::from_utf8_lossy(&s.response_body);
        let refl: Vec<String> = ps
            .iter()
            .filter(|p| {
                p.value.len() >= 4
                    && !p.value.chars().all(|c| c.is_ascii_digit())
                    && !matches!(p.value.as_str(), "true" | "false" | "null")
            })
            .filter(|p| body.contains(&p.value) || body.contains(&http::url_decode(&p.value, true)))
            .map(|p| p.name.clone())
            .collect();
        if !refl.is_empty() {
            tags.push(Tag {
                kind: "reflected",
                label: "Reflected input",
                confidence: 0.7,
                reason: format!("value of {} appears in the response", refl.join(", ")),
            });
        }
    }

    // API.
    if path_l.starts_with("/api")
        || ct.contains("json")
        || words.iter().any(|w| {
            w.len() >= 2 && w.starts_with('v') && w[1..].bytes().all(|b| b.is_ascii_digit())
        })
    {
        tags.push(Tag {
            kind: "api",
            label: "API",
            confidence: 0.6,
            reason: "versioned path, /api prefix or JSON body".into(),
        });
    }
    tags
}

// ---------------------------------------------------------------------------
// The model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct EndpointStats {
    count: u32,
    example: String,
    ids: Vec<i64>,
    statuses: BTreeMap<u16, u32>,
    lengths: Vec<f64>,
    rtts: Vec<f64>,
}

/// High-value sub-resources and siblings worth guessing next to a known collection.
const SIBLING_WORDS: &[&str] = &[
    "admin",
    "internal",
    "debug",
    "export",
    "import",
    "search",
    "config",
    "settings",
    "all",
    "count",
    "bulk",
    "backup",
    "me",
    "stats",
    "history",
    "audit",
    "logs",
    "permissions",
    "roles",
    "invite",
    "delete",
    "share",
];
/// Well-known documents worth checking on every host.
const ROOT_FILES: &[&str] = &[
    "/robots.txt",
    "/sitemap.xml",
    "/.well-known/security.txt",
    "/.well-known/openid-configuration",
    "/swagger.json",
    "/openapi.json",
    "/api-docs",
    "/v2/api-docs",
    "/swagger-ui.html",
    "/graphql",
    "/.git/HEAD",
    "/.env",
    "/server-status",
    "/actuator/health",
    "/actuator/env",
];
/// Parameter names that frequently unlock hidden behaviour.
const HIDDEN_PARAMS: &[&str] = &[
    "debug", "test", "admin", "is_admin", "role", "callback", "redirect", "url", "next", "format",
    "fields", "include", "expand", "lang", "preview", "verbose", "internal", "user_id", "id",
];

/// A model of one project's traffic, built once and queried many times.
#[derive(Debug, Default)]
pub struct Model {
    endpoints: BTreeMap<EndpointKey, EndpointStats>,
    by_id: HashMap<i64, EndpointKey>,
    params: HashMap<EndpointKey, HashMap<String, u32>>,
    host_params: HashMap<String, HashMap<String, u32>>,
    cooccur: HashMap<(String, String), u32>,
    transitions: HashMap<EndpointKey, HashMap<EndpointKey, u32>>,
    docs: Vec<(i64, HashMap<String, f32>)>,
    idf: HashMap<String, f32>,
    hosts: BTreeMap<String, u32>,
}

fn median(v: &[f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    s[s.len() / 2]
}

impl Model {
    /// Build from samples. Order matters for the Markov chain: pass them oldest first.
    pub fn build(samples: &[Sample]) -> Model {
        let mut m = Model::default();
        let mut last_by_host: HashMap<String, EndpointKey> = HashMap::new();
        let mut df: HashMap<String, u32> = HashMap::new();

        for s in samples {
            let key = EndpointKey {
                host: s.host.clone(),
                method: s.method.to_ascii_uppercase(),
                template: template(&s.path),
            };
            *m.hosts.entry(s.host.clone()).or_default() += 1;
            let st = m.endpoints.entry(key.clone()).or_default();
            st.count += 1;
            if st.example.is_empty() {
                st.example = s.path.split('?').next().unwrap_or("/").to_string();
            }
            st.ids.push(s.id);
            if let Some(code) = s.status {
                *st.statuses.entry(code).or_default() += 1;
            }
            if let Some(l) = s.response_length {
                st.lengths.push(l as f64);
            }
            if let Some(t) = s.roundtrip_ms {
                st.rtts.push(t as f64);
            }
            m.by_id.insert(s.id, key.clone());

            let ps = params(s);
            let mut names: Vec<String> = ps.iter().map(|p| p.name.clone()).collect();
            names.sort();
            names.dedup();
            for n in &names {
                *m.params
                    .entry(key.clone())
                    .or_default()
                    .entry(n.clone())
                    .or_default() += 1;
                *m.host_params
                    .entry(s.host.clone())
                    .or_default()
                    .entry(n.clone())
                    .or_default() += 1;
            }
            for a in &names {
                for b in &names {
                    if a != b {
                        *m.cooccur.entry((a.clone(), b.clone())).or_default() += 1;
                    }
                }
            }

            if !is_static(&s.path) {
                if let Some(prev) = last_by_host.get(&s.host) {
                    if *prev != key {
                        *m.transitions
                            .entry(prev.clone())
                            .or_default()
                            .entry(key.clone())
                            .or_default() += 1;
                    }
                }
                last_by_host.insert(s.host.clone(), key.clone());
            }

            // Document for similarity search.
            let mut doc: HashMap<String, f32> = HashMap::new();
            let mut add = |t: String, w: f32| *doc.entry(t).or_default() += w;
            add(format!("m:{}", key.method), 1.0);
            add(format!("h:{}", s.host), 1.0);
            add(format!("t:{}", key.template), 2.0);
            for seg in segments(&key.template) {
                add(format!("s:{seg}"), 1.0);
            }
            for n in &names {
                add(format!("p:{n}"), 1.5);
            }
            if let Some(code) = s.status {
                add(format!("c:{}xx", code / 100), 0.5);
            }
            for t in doc.keys() {
                *df.entry(t.clone()).or_default() += 1;
            }
            m.docs.push((s.id, doc));
        }

        let n = m.docs.len().max(1) as f32;
        m.idf = df
            .into_iter()
            .map(|(t, d)| (t, (n / d as f32).ln() + 1.0))
            .collect();
        m
    }

    pub fn hosts(&self) -> Vec<(String, u32)> {
        let mut v: Vec<_> = self.hosts.iter().map(|(h, c)| (h.clone(), *c)).collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1));
        v
    }

    /// Observed endpoints (optionally for one host), most frequent first.
    pub fn endpoints(&self, host: Option<&str>) -> Vec<(EndpointKey, u32)> {
        let mut v: Vec<_> = self
            .endpoints
            .iter()
            .filter(|(k, _)| host.is_none_or(|h| k.host == h))
            .map(|(k, s)| (k.clone(), s.count))
            .collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v
    }

    /// Risky requests, one per endpoint and tag set, best first.
    ///
    /// IDOR needs endpoint-level evidence on top of the per-request tag: some request
    /// of the endpoint returned a 2xx with a body. Confidence rises when several object
    /// ids were seen and when the body carries owner-like fields.
    pub fn risky(&self, samples: &[Sample], limit: usize) -> Vec<Risky> {
        #[derive(Default)]
        struct Evidence {
            ok_body: bool,
            owner: bool,
            urls: HashSet<String>,
        }
        let mut ev: HashMap<EndpointKey, Evidence> = HashMap::new();
        for smp in samples {
            let Some(key) = self.by_id.get(&smp.id) else {
                continue;
            };
            let e = ev.entry(key.clone()).or_default();
            if smp.status.is_some_and(|c| (200..300).contains(&c))
                && smp.response_length.unwrap_or(0) > 2
            {
                e.ok_body = true;
                let body = String::from_utf8_lossy(
                    &smp.response_body[..smp.response_body.len().min(8192)],
                )
                .to_ascii_lowercase();
                e.owner |= OWNER_FIELDS.iter().any(|f| body.contains(f));
            }
            if e.urls.len() < 8 {
                e.urls.insert(format!("{}?{}", smp.path, smp.query));
            }
        }
        let mut groups: HashMap<(String, String, String, Vec<&'static str>), Risky> =
            HashMap::new();
        let mut order = Vec::new();
        for smp in samples.iter().rev() {
            let key = self.by_id.get(&smp.id);
            let mut tags: Vec<Tag> = classify(smp)
                .into_iter()
                .filter(|t| !NOT_RISKY.contains(&t.kind))
                .collect();
            if let Some(t) = tags.iter_mut().find(|t| t.kind == "idor") {
                let e = key.and_then(|k| ev.get(k));
                match e {
                    Some(e) if e.ok_body => {
                        if e.urls.len() >= 2 {
                            t.confidence += 0.1;
                            t.reason.push_str(&format!(
                                "; {} different objects requested",
                                e.urls.len()
                            ));
                        }
                        if e.owner {
                            t.confidence += 0.1;
                            t.reason
                                .push_str("; responses carry owner fields (email, user id, …)");
                        }
                        t.confidence = t.confidence.min(0.95);
                    }
                    _ => t.kind = "",
                }
            }
            tags.retain(|t| !t.kind.is_empty());
            if tags.is_empty() {
                continue;
            }
            let mut kinds: Vec<&'static str> = tags.iter().map(|t| t.kind).collect();
            kinds.sort_unstable();
            let (h, m, tpl) = match key {
                Some(k) => (k.host.clone(), k.method.clone(), k.template.clone()),
                None => (smp.host.clone(), smp.method.clone(), smp.path.clone()),
            };
            let gk = (h, m, tpl, kinds);
            match groups.get_mut(&gk) {
                Some(r) => r.similar += 1,
                None => {
                    order.push(gk.clone());
                    groups.insert(
                        gk,
                        Risky {
                            id: smp.id,
                            method: smp.method.clone(),
                            host: smp.host.clone(),
                            path: smp.path.clone(),
                            status: smp.status,
                            tags,
                            similar: 0,
                        },
                    );
                }
            }
        }
        let mut out: Vec<Risky> = order
            .into_iter()
            .filter_map(|k| groups.remove(&k))
            .collect();
        let best = |r: &Risky| r.tags.iter().map(|t| t.confidence).fold(0.0f32, f32::max);
        out.sort_by(|a, b| best(b).total_cmp(&best(a)).then(b.id.cmp(&a.id)));
        out.truncate(limit);
        out
    }

    pub fn endpoint_of(&self, id: i64) -> Option<&EndpointKey> {
        self.by_id.get(&id)
    }

    /// Endpoints the observed structure implies but that were never requested.
    pub fn predict_endpoints(&self, host: Option<&str>, limit: usize) -> Vec<EndpointPrediction> {
        let mut out: HashMap<(String, String, String), EndpointPrediction> = HashMap::new();
        let mut push =
            |host: &str, method: &str, tmpl: String, path: String, score: f32, reason: String| {
                let k = (host.to_string(), method.to_string(), tmpl.clone());
                let e = out.entry(k).or_insert(EndpointPrediction {
                    host: host.into(),
                    method: method.into(),
                    template: tmpl,
                    path,
                    score: 0.0,
                    reason: String::new(),
                });
                if score > e.score {
                    e.score = score;
                    e.reason = reason;
                }
            };

        let hosts: Vec<String> = self
            .hosts
            .keys()
            .filter(|h| host.is_none_or(|x| x == h.as_str()))
            .cloned()
            .collect();
        for h in &hosts {
            let eps: Vec<(&EndpointKey, &EndpointStats)> = self
                .endpoints
                .iter()
                .filter(|(k, _)| &k.host == h && !is_static(&k.template))
                .collect();
            let seen: HashSet<(String, String)> = eps
                .iter()
                .map(|(k, _)| (k.method.clone(), k.template.clone()))
                .collect();
            let seen_any: HashSet<String> = eps.iter().map(|(k, _)| k.template.clone()).collect();
            let example: HashMap<String, String> = eps
                .iter()
                .map(|(k, s)| (k.template.clone(), s.example.clone()))
                .collect();
            let is_seen = |t: &str| seen_any.contains(t);

            // 1. Sub-resources seen under one `{id}` transferred to sibling resources.
            //    `/users/{id}/orders` + `/teams/{id}` => `/teams/{id}/orders`.
            let mut children: HashMap<String, HashSet<String>> = HashMap::new(); // child -> resources having it
            let mut item_templates: Vec<String> = Vec::new();
            for t in &seen_any {
                let segs = segments(t);
                for i in 1..segs.len() {
                    if is_placeholder(segs[i]) && !is_placeholder(segs[i - 1]) {
                        if i + 1 < segs.len() && !is_placeholder(segs[i + 1]) {
                            children
                                .entry(segs[i + 1].to_string())
                                .or_default()
                                .insert(join(&segs[..i]));
                        }
                        if i + 1 == segs.len() {
                            item_templates.push(t.clone());
                        }
                    }
                }
            }
            let resources = item_templates.len().max(1) as f32;
            for item in &item_templates {
                let parent = join(&segments(item)[..segments(item).len() - 1]);
                for (child, owners) in &children {
                    if owners.contains(&parent) {
                        continue;
                    }
                    let t = format!("{item}/{child}");
                    if is_seen(&t) {
                        continue;
                    }
                    let ex = example.get(item).cloned().unwrap_or_else(|| item.clone());
                    let score = 0.45 + 0.4 * (owners.len() as f32 / resources).min(1.0);
                    let mut from: Vec<&String> = owners.iter().collect();
                    from.sort();
                    push(
                        h,
                        "GET",
                        t,
                        format!("{ex}/{child}"),
                        score,
                        format!(
                            "`{child}` exists under {}",
                            from.iter()
                                .take(2)
                                .map(|s| format!("{s}/{{id}}"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    );
                }
            }

            // 2. Other API versions of versioned endpoints.
            for (k, s) in &eps {
                let segs = segments(&k.template);
                for (i, seg) in segs.iter().enumerate() {
                    let Some(n) = seg.strip_prefix('v').and_then(|d| d.parse::<u32>().ok()) else {
                        continue;
                    };
                    for alt in [n.saturating_sub(1), n + 1] {
                        if alt == n {
                            continue;
                        }
                        let mut ns = segs.clone();
                        let v = format!("v{alt}");
                        ns[i] = &v;
                        let t = join(&ns);
                        if is_seen(&t) {
                            continue;
                        }
                        let ex_segs: Vec<String> = s
                            .example
                            .split('/')
                            .map(|x| if x == *seg { v.clone() } else { x.to_string() })
                            .collect();
                        let score = if alt < n { 0.6 } else { 0.45 };
                        push(
                            h,
                            &k.method,
                            t,
                            ex_segs.join("/"),
                            score,
                            format!(
                                "{} is versioned; {} may still be served{}",
                                k.template,
                                v,
                                if alt < n { " with weaker checks" } else { "" }
                            ),
                        );
                    }
                    break;
                }
            }

            // 3. Missing REST verbs on items and collections.
            for (k, s) in &eps {
                let segs = segments(&k.template);
                if k.method == "GET" && segs.last().is_some_and(|l| matches!(*l, "{id}" | "{uuid}"))
                {
                    for verb in ["PUT", "PATCH", "DELETE"] {
                        if !seen.contains(&(verb.to_string(), k.template.clone())) {
                            push(
                                h,
                                verb,
                                k.template.clone(),
                                s.example.clone(),
                                0.5,
                                format!(
                                    "{} is a REST item read with GET; try modifying it",
                                    k.template
                                ),
                            );
                        }
                    }
                    let coll = join(&segs[..segs.len() - 1]);
                    if !seen.contains(&("POST".to_string(), coll.clone())) {
                        let ex = s
                            .example
                            .rsplit_once('/')
                            .map(|(a, _)| a.to_string())
                            .unwrap_or_else(|| coll.clone());
                        push(
                            h,
                            "POST",
                            coll.clone(),
                            ex,
                            0.45,
                            format!(
                                "{coll} is a collection of {}; creation may be open",
                                k.template
                            ),
                        );
                    }
                }
            }

            // 4. High-value siblings next to known API collections.
            let mut collections: HashMap<String, u32> = HashMap::new();
            for (k, s) in &eps {
                let segs = segments(&k.template);
                for i in 1..segs.len() {
                    if !is_placeholder(segs[i - 1])
                        && !is_placeholder(segs[i])
                        && (segs[0] == "api" || segs[0].starts_with('v'))
                    {
                        *collections.entry(join(&segs[..i])).or_default() += s.count;
                    }
                }
            }
            let mut colls: Vec<(String, u32)> = collections.into_iter().collect();
            colls.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            for (c, _) in colls.into_iter().take(6) {
                for w in SIBLING_WORDS {
                    let t = format!("{}/{w}", c.trim_end_matches('/'));
                    if !is_seen(&t) {
                        push(
                            h,
                            "GET",
                            t.clone(),
                            t,
                            0.25,
                            format!("common high-value name under {c}"),
                        );
                    }
                }
            }

            // 5. Well-known documents.
            for f in ROOT_FILES {
                if !is_seen(f) {
                    let score = if f.contains("api")
                        || f.contains("swagger")
                        || f.contains("openapi")
                        || *f == "/graphql"
                    {
                        0.3
                    } else {
                        0.2
                    };
                    push(
                        h,
                        "GET",
                        f.to_string(),
                        f.to_string(),
                        score,
                        "well-known document".into(),
                    );
                }
            }
        }

        let mut v: Vec<EndpointPrediction> = out.into_values().collect();
        v.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.template.cmp(&b.template))
                .then(a.method.cmp(&b.method))
        });
        v.truncate(limit);
        v
    }

    /// Parameters an endpoint probably accepts but was not seen with.
    pub fn predict_params(&self, endpoint: &EndpointKey, limit: usize) -> Vec<ParamPrediction> {
        let own: HashSet<String> = self
            .params
            .get(endpoint)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let mut score: HashMap<String, (f32, String)> = HashMap::new();
        let mut bump = |name: &str, s: f32, why: String| {
            if own.contains(name) {
                return;
            }
            let e = score.entry(name.to_string()).or_insert((0.0, why.clone()));
            if s > e.0 {
                e.1 = why;
            }
            e.0 = e.0.max(s) + s * 0.1;
        };
        // Co-occurring with the endpoint's own parameters.
        for a in &own {
            let total: u32 = self
                .host_params
                .get(&endpoint.host)
                .and_then(|m| m.get(a))
                .copied()
                .unwrap_or(1);
            for ((x, b), c) in &self.cooccur {
                if x == a {
                    bump(
                        b,
                        0.4 + 0.5 * (*c as f32 / total as f32).min(1.0),
                        format!("sent together with `{a}` {c}x elsewhere"),
                    );
                }
            }
        }
        // Used elsewhere on the same host.
        if let Some(hp) = self.host_params.get(&endpoint.host) {
            let max = hp.values().copied().max().unwrap_or(1) as f32;
            for (n, c) in hp {
                bump(
                    n,
                    0.2 + 0.3 * (*c as f32 / max),
                    format!("used by other endpoints on this host ({c}x)"),
                );
            }
        }
        // Path words as parameters: `/users/{id}` => `user_id`.
        for seg in segments(&endpoint.template) {
            if !is_placeholder(seg) && seg.len() > 2 && seg.chars().all(|c| c.is_ascii_alphabetic())
            {
                let singular = seg.strip_suffix('s').unwrap_or(seg);
                bump(
                    &format!("{singular}_id"),
                    0.3,
                    format!("derived from the `{seg}` path segment"),
                );
            }
        }
        for n in HIDDEN_PARAMS {
            bump(n, 0.15, "often unlocks hidden behaviour".into());
        }
        let mut v: Vec<ParamPrediction> = score
            .into_iter()
            .map(|(name, (s, reason))| ParamPrediction {
                name,
                score: s.min(1.0),
                reason,
            })
            .collect();
        v.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.name.cmp(&b.name))
        });
        v.truncate(limit);
        v
    }

    /// Likely next requests after `endpoint`, from the observed flow.
    pub fn next_requests(&self, endpoint: &EndpointKey, limit: usize) -> Vec<NextRequest> {
        let Some(next) = self.transitions.get(endpoint) else {
            return Vec::new();
        };
        let total: u32 = next.values().sum();
        let mut v: Vec<NextRequest> = next
            .iter()
            .map(|(k, c)| NextRequest {
                endpoint: k.clone(),
                probability: *c as f32 / total.max(1) as f32,
                count: *c,
            })
            .collect();
        v.sort_by(|a, b| b.count.cmp(&a.count).then(a.endpoint.cmp(&b.endpoint)));
        v.truncate(limit);
        v
    }

    /// Responses that deviate from what their endpoint usually returns.
    pub fn anomalies(&self, samples: &[Sample], limit: usize) -> Vec<Anomaly> {
        let mut out = Vec::new();
        for s in samples {
            let Some(key) = self.by_id.get(&s.id) else {
                continue;
            };
            let Some(st) = self.endpoints.get(key) else {
                continue;
            };
            if let Some(code) = s.status {
                let n: u32 = st.statuses.values().sum();
                let (mode, mode_n) = st
                    .statuses
                    .iter()
                    .max_by_key(|(_, c)| **c)
                    .map(|(k, c)| (*k, *c))
                    .unwrap_or((0, 0));
                let mine = st.statuses.get(&code).copied().unwrap_or(0);
                if code >= 500 {
                    out.push(Anomaly {
                        id: s.id,
                        endpoint: key.clone(),
                        kind: "server_error",
                        score: 0.8,
                        reason: format!("{code} server error"),
                    });
                } else if n >= 4
                    && code != mode
                    && mode_n * 2 > n
                    && (mine as f32) / (n as f32) <= 0.2
                {
                    out.push(Anomaly {
                        id: s.id,
                        endpoint: key.clone(),
                        kind: "status",
                        score: 0.6 + 0.3 * (1.0 - mine as f32 / n as f32),
                        reason: format!("status {code}, usually {mode} ({mode_n}/{n})"),
                    });
                }
            }
            if let Some(len) = s.response_length {
                if st.lengths.len() >= 5 {
                    // Robust: median and MAD, so the outlier itself does not widen the band.
                    let m = median(&st.lengths);
                    let dev: Vec<f64> = st.lengths.iter().map(|x| (x - m).abs()).collect();
                    let sd = (median(&dev) * 1.4826).max(1.0);
                    let d = (len as f64 - m).abs();
                    if d > (5.0 * sd).max(0.2 * m).max(64.0) {
                        out.push(Anomaly {
                            id: s.id,
                            endpoint: key.clone(),
                            kind: "length",
                            score: (0.5 + (d / sd / 100.0)).min(0.95) as f32,
                            reason: format!("{len} bytes, usually ~{m:.0}"),
                        });
                    }
                }
            }
            if let Some(t) = s.roundtrip_ms {
                if st.rtts.len() >= 5 {
                    let med = median(&st.rtts);
                    if (t as f64) > (3.0 * med).max(med + 1000.0) {
                        out.push(Anomaly {
                            id: s.id,
                            endpoint: key.clone(),
                            kind: "time",
                            score: (0.5 + (t as f64 / med.max(1.0)) as f32 / 40.0).min(0.9),
                            reason: format!("{t} ms, usually ~{med:.0} ms"),
                        });
                    }
                }
            }
        }
        out.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.id.cmp(&a.id))
        });
        out.truncate(limit);
        out
    }

    fn vector(&self, doc: &HashMap<String, f32>) -> (HashMap<String, f32>, f32) {
        let v: HashMap<String, f32> = doc
            .iter()
            .map(|(t, w)| (t.clone(), w * self.idf.get(t).copied().unwrap_or(1.0)))
            .collect();
        let norm = v.values().map(|x| x * x).sum::<f32>().sqrt();
        (v, norm)
    }

    /// Requests structurally similar to `id` (excluding itself).
    pub fn similar(&self, id: i64, limit: usize) -> Vec<Similar> {
        let Some((_, doc)) = self.docs.iter().find(|(i, _)| *i == id) else {
            return Vec::new();
        };
        let (q, qn) = self.vector(doc);
        if qn == 0.0 {
            return Vec::new();
        }
        let mut v: Vec<Similar> = self
            .docs
            .iter()
            .filter(|(i, _)| *i != id)
            .map(|(i, d)| {
                let (x, xn) = self.vector(d);
                let dot: f32 = q
                    .iter()
                    .map(|(t, w)| w * x.get(t).copied().unwrap_or(0.0))
                    .sum();
                Similar {
                    id: *i,
                    score: if xn == 0.0 { 0.0 } else { dot / (qn * xn) },
                }
            })
            .filter(|s| s.score > 0.05)
            .collect();
        v.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.id.cmp(&a.id))
        });
        v.truncate(limit);
        v
    }
}

// ---------------------------------------------------------------------------
// Service glue
// ---------------------------------------------------------------------------

/// Requests the model learns from by default (newest first are kept).
pub const DEFAULT_SAMPLE: i64 = 3000;
const BODY_PREFIX: usize = 16 * 1024;

/// A built model plus the samples it was built from.
pub struct Snapshot {
    pub model: Model,
    pub samples: Vec<Sample>,
}

impl Snapshot {
    pub fn sample(&self, id: i64) -> Option<&Sample> {
        self.samples.iter().find(|s| s.id == id)
    }
}

impl crate::Service {
    /// Load up to `limit` of the newest requests matching `filter` (HTTPQL) as samples, oldest first.
    pub async fn intel_samples(
        &self,
        filter: Option<&str>,
        limit: Option<i64>,
    ) -> crate::Result<Vec<Sample>> {
        let p = self.project().await?;
        let presets = self.presets().await?;
        let args = corvid_store::PageArgs {
            last: Some(limit.unwrap_or(DEFAULT_SAMPLE).clamp(1, 20_000)),
            filter: filter.filter(|f| !f.trim().is_empty()).map(str::to_string),
            ..Default::default()
        };
        let page = p.requests(&args, &presets).await?;
        let mut out = Vec::with_capacity(page.items.len());
        for (_, r) in page.items {
            let request = p.raw(r.raw_id).await.unwrap_or_default();
            let (status, response_length, roundtrip_ms, response_body) = match &r.response {
                Some(resp) => {
                    let raw = p.raw(resp.raw_id).await.unwrap_or_default();
                    let mut body = http::decoded_body(&raw);
                    body.truncate(BODY_PREFIX);
                    (
                        Some(resp.status_code as u16),
                        Some(resp.length),
                        Some(resp.roundtrip_time),
                        body,
                    )
                }
                None => (None, None, None, Vec::new()),
            };
            out.push(Sample {
                id: r.id,
                host: r.host,
                method: r.method,
                path: r.path,
                query: r.query,
                request,
                status,
                response_length,
                roundtrip_ms,
                response_body,
            });
        }
        out.sort_by_key(|s| s.id);
        Ok(out)
    }

    /// Build the traffic model over the newest `limit` requests matching `filter`.
    pub async fn intel(&self, filter: Option<&str>, limit: Option<i64>) -> crate::Result<Snapshot> {
        let samples = self.intel_samples(filter, limit).await?;
        let model = Model::build(&samples);
        Ok(Snapshot { model, samples })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(id: i64, method: &str, path: &str, body: &str, status: u16, len: i64) -> Sample {
        let (p, q) = path.split_once('?').unwrap_or((path, ""));
        let ct = if body.starts_with('{') {
            "application/json"
        } else {
            "application/x-www-form-urlencoded"
        };
        let req = format!("{method} {path} HTTP/1.1\r\nHost: shop.test\r\nCookie: sid=abc\r\nContent-Type: {ct}\r\n\r\n{body}");
        Sample {
            id,
            host: "shop.test".into(),
            method: method.into(),
            path: p.into(),
            query: q.into(),
            request: req.into_bytes(),
            status: Some(status),
            response_length: Some(len),
            roundtrip_ms: Some(40),
            response_body: Vec::new(),
        }
    }

    #[test]
    fn templates() {
        assert_eq!(
            template("/api/v1/users/42/orders"),
            "/api/v1/users/{id}/orders"
        );
        assert_eq!(
            template("/u/3f2504e0-4f89-11d3-9a0c-0305e82c3301"),
            "/u/{uuid}"
        );
        assert_eq!(template("/blob/0123456789abcdef0123"), "/blob/{hash}");
        assert_eq!(template("/reports/2026-12-08"), "/reports/{date}");
        assert_eq!(template("/"), "/");
        assert_eq!(template("/static/app.js"), "/static/app.js");
    }

    #[test]
    fn params_from_query_form_and_json() {
        let a = s(
            1,
            "POST",
            "/login?next=/home",
            "user=bob&password=x",
            200,
            10,
        );
        let names: Vec<String> = params(&a).into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["next", "user", "password"]);
        let b = s(
            2,
            "POST",
            "/api/items",
            r#"{"name":"x","owner":{"user_id":7}}"#,
            201,
            10,
        );
        let names: Vec<String> = params(&b).into_iter().map(|p| p.name).collect();
        assert!(names.contains(&"owner".into()) && names.contains(&"user_id".into()));
    }

    #[test]
    fn classifies_requests() {
        let kinds = |x: &Sample| classify(x).into_iter().map(|t| t.kind).collect::<Vec<_>>();
        let login = s(
            1,
            "POST",
            "/login?next=https://evil.test",
            "user=bob&password=x",
            302,
            0,
        );
        let k = kinds(&login);
        assert!(k.contains(&"auth") && k.contains(&"redirect"), "{k:?}");
        let idor = s(2, "GET", "/api/v1/users/42", "", 200, 100);
        let k = kinds(&idor);
        assert!(k.contains(&"idor") && k.contains(&"api"), "{k:?}");
        let ssrf = s(3, "GET", "/fetch?url=http://169.254.169.254/", "", 200, 10);
        assert!(kinds(&ssrf).contains(&"ssrf"));
        assert_eq!(
            kinds(&s(4, "GET", "/static/app.js", "", 200, 10)),
            ["static"]
        );
        let mut refl = s(5, "GET", "/search?q=hello123", "", 200, 10);
        refl.response_body = b"<p>results for hello123</p>".to_vec();
        let k = kinds(&refl);
        assert!(
            k.contains(&"reflected") && k.contains(&"injection"),
            "{k:?}"
        );
    }

    fn corpus() -> Vec<Sample> {
        let mut v = vec![
            s(1, "GET", "/api/v1/users/1", "", 200, 500),
            s(2, "GET", "/api/v1/users/1/orders", "", 200, 900),
            s(3, "GET", "/api/v1/teams/9", "", 200, 300),
            s(4, "GET", "/api/v1/users/2", "", 200, 510),
            s(5, "GET", "/api/v1/users/3", "", 200, 505),
            s(6, "GET", "/api/v1/users/4", "", 200, 495),
            s(7, "GET", "/api/v1/users/5", "", 200, 500),
            s(8, "GET", "/api/v1/users/6", "", 403, 9000),
            s(9, "GET", "/search?q=a&sort=asc", "", 200, 10),
            s(10, "GET", "/search?q=b&sort=desc&page=2", "", 200, 10),
        ];
        v.push(s(11, "GET", "/api/v1/users/7/orders", "", 200, 880));
        v
    }

    #[test]
    fn predicts_endpoints() {
        let m = Model::build(&corpus());
        let p = m.predict_endpoints(Some("shop.test"), 200);
        let has = |method: &str, t: &str| p.iter().any(|x| x.method == method && x.template == t);
        assert!(
            has("GET", "/api/v1/teams/{id}/orders"),
            "sub-resource transfer"
        );
        assert!(has("GET", "/api/v0/users/{id}"), "older version");
        assert!(has("DELETE", "/api/v1/users/{id}"), "REST verb");
        assert!(has("POST", "/api/v1/users"), "collection create");
        assert!(has("GET", "/robots.txt"));
        assert!(
            !has("GET", "/api/v1/users/{id}"),
            "never predicts a seen endpoint"
        );
        let t = p
            .iter()
            .find(|x| x.template == "/api/v1/teams/{id}/orders")
            .unwrap();
        assert_eq!(t.path, "/api/v1/teams/9/orders");
        assert!(p.windows(2).all(|w| w[0].score >= w[1].score));
    }

    #[test]
    fn predicts_params_and_flow() {
        let m = Model::build(&corpus());
        let ep = EndpointKey {
            host: "shop.test".into(),
            method: "GET".into(),
            template: "/search".into(),
        };
        let pp = m.predict_params(&ep, 50);
        assert!(
            !pp.iter().any(|p| p.name == "q" || p.name == "sort"),
            "own params are not predicted"
        );
        assert!(pp.iter().any(|p| p.name == "debug"));
        let users = EndpointKey {
            host: "shop.test".into(),
            method: "GET".into(),
            template: "/api/v1/users/{id}".into(),
        };
        let next = m.next_requests(&users, 5);
        assert!(next
            .iter()
            .any(|n| n.endpoint.template == "/api/v1/users/{id}/orders"));
        let total: f32 = next.iter().map(|n| n.probability).sum();
        assert!((total - 1.0).abs() < 1e-4);
    }

    #[test]
    fn finds_anomalies_and_similar() {
        let c = corpus();
        let m = Model::build(&c);
        let a = m.anomalies(&c, 20);
        assert!(a.iter().any(|x| x.id == 8 && x.kind == "status"), "{a:?}");
        assert!(a.iter().any(|x| x.id == 8 && x.kind == "length"), "{a:?}");
        assert!(!a.iter().any(|x| x.id == 4));
        let sim = m.similar(1, 3);
        assert!(
            sim.iter().take(3).all(|x| [4, 5, 6, 7, 8].contains(&x.id)),
            "{sim:?}"
        );
        assert!(m.similar(999, 3).is_empty());
    }

    #[test]
    fn risky_groups_endpoints_and_needs_idor_evidence() {
        let mut c = Vec::new();
        for i in 1..=5 {
            let mut x = s(i, "GET", &format!("/api/v1/users/{i}"), "", 200, 60);
            x.response_body = format!(r#"{{"id":{i},"email":"u{i}@shop.test"}}"#).into_bytes();
            c.push(x);
        }
        // Enforced endpoint: every object answers 403.
        c.push(s(6, "GET", "/api/v1/invoices/9", "", 403, 20));
        c.push(s(7, "GET", "/api/v1/invoices/10", "", 403, 20));
        c.push(s(
            8,
            "GET",
            "/fetch?url=http://169.254.169.254/",
            "",
            200,
            10,
        ));
        let m = Model::build(&c);
        let r = m.risky(&c, 50);
        let idor: Vec<&Risky> = r
            .iter()
            .filter(|x| x.tags.iter().any(|t| t.kind == "idor"))
            .collect();
        assert_eq!(idor.len(), 1, "{r:#?}");
        assert_eq!(idor[0].id, 5);
        assert_eq!(idor[0].similar, 4);
        let t = idor[0].tags.iter().find(|t| t.kind == "idor").unwrap();
        assert!(t.confidence > 0.7 && t.reason.contains("owner"), "{t:?}");
        assert!(r.iter().any(|x| x.tags.iter().any(|t| t.kind == "ssrf")));
        assert!(!r
            .iter()
            .any(|x| x.path.contains("invoices") && x.tags.iter().any(|t| t.kind == "idor")));
    }
}
