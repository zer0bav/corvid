//! Byte-level helpers for raw HTTP/1 messages: parsing heads, editing headers,
//! fixing lengths, decoding bodies and rendering exports.
//!
//! Everything works on the raw bytes so that untouched parts of a message stay
//! byte-identical after an edit.

use std::io::Read;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub name: String,
    pub value: String,
}

/// A parsed message head. `body` is the offset of the first body byte.
#[derive(Debug, Clone)]
pub struct Head {
    /// Request: method, target, version. Response: version, status, reason.
    pub start: [String; 3],
    pub headers: Vec<Header>,
    pub body: usize,
}

impl Head {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }
    pub fn headers_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.headers
            .iter()
            .filter(move |h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }
    pub fn method(&self) -> &str {
        &self.start[0]
    }
    pub fn target(&self) -> &str {
        &self.start[1]
    }
    pub fn status(&self) -> u16 {
        self.start[1].parse().unwrap_or(0)
    }
}

/// End of the head (index just past the blank line), accepting bare `\n` line endings.
pub fn head_end(raw: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\n' {
            if raw.get(i + 1) == Some(&b'\n') {
                return Some(i + 2);
            }
            if raw.get(i + 1) == Some(&b'\r') && raw.get(i + 2) == Some(&b'\n') {
                return Some(i + 3);
            }
        }
        i += 1;
    }
    None
}

/// Parse the head of a request or response. Messages without a blank line are
/// treated as head-only.
pub fn parse_head(raw: &[u8]) -> Option<Head> {
    let end = head_end(raw).unwrap_or(raw.len());
    let text = String::from_utf8_lossy(&raw[..end]);
    let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    let first = lines.next()?.trim();
    if first.is_empty() {
        return None;
    }
    let mut parts = first.splitn(3, ' ');
    let start = [
        parts.next().unwrap_or("").to_string(),
        parts.next().unwrap_or("").to_string(),
        parts.next().unwrap_or("").to_string(),
    ];
    let mut headers = Vec::new();
    for l in lines {
        if l.is_empty() {
            break;
        }
        if let Some((n, v)) = l.split_once(':') {
            headers.push(Header {
                name: n.trim().to_string(),
                value: v.trim().to_string(),
            });
        }
    }
    Some(Head {
        start,
        headers,
        body: end,
    })
}

pub fn body(raw: &[u8]) -> &[u8] {
    match head_end(raw) {
        Some(e) => &raw[e..],
        None => &[],
    }
}

/// Rebuild a message from a head and body using CRLF line endings.
pub fn build(start: &str, headers: &[Header], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(start.len() + body.len() + headers.len() * 32 + 4);
    out.extend_from_slice(start.as_bytes());
    out.extend_from_slice(b"\r\n");
    for h in headers {
        out.extend_from_slice(h.name.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(h.value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(body);
    out
}

/// Replace (or add) a header, keeping every other byte of the message.
pub fn set_header(raw: &[u8], name: &str, value: &str) -> Vec<u8> {
    let Some(head) = parse_head(raw) else {
        return raw.to_vec();
    };
    let mut headers = head.headers.clone();
    let mut found = false;
    headers.retain_mut(|h| {
        if h.name.eq_ignore_ascii_case(name) {
            if found {
                return false;
            }
            found = true;
            h.value = value.to_string();
        }
        true
    });
    if !found {
        headers.push(Header {
            name: name.to_string(),
            value: value.to_string(),
        });
    }
    build(&head.start.join(" "), &headers, &raw[head.body..])
}

pub fn remove_header(raw: &[u8], name: &str) -> Vec<u8> {
    let Some(head) = parse_head(raw) else {
        return raw.to_vec();
    };
    let headers: Vec<Header> = head
        .headers
        .into_iter()
        .filter(|h| !h.name.eq_ignore_ascii_case(name))
        .collect();
    build(&head.start.join(" "), &headers, &raw[head.body..])
}

/// Normalise text from an editor into wire format: CRLF in the head, body untouched.
pub fn from_editor(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let (head, body) = match head_end(bytes) {
        Some(e) => (&text[..e], &bytes[e..]),
        None => (text, &[][..]),
    };
    let mut out = Vec::with_capacity(bytes.len() + 32);
    let head = head.trim_end_matches(['\r', '\n']);
    for line in head.split('\n') {
        out.extend_from_slice(line.strip_suffix('\r').unwrap_or(line).as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(body);
    out
}

/// Make `Content-Length` match the body (unless the body is chunked).
pub fn fix_content_length(raw: &[u8]) -> Vec<u8> {
    let Some(head) = parse_head(raw) else {
        return raw.to_vec();
    };
    if head
        .header("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        return raw.to_vec();
    }
    let len = raw.len() - head.body;
    let has = head.header("content-length").is_some();
    if !has && len == 0 {
        return raw.to_vec();
    }
    if head.header("content-length") == Some(len.to_string().as_str()) {
        return raw.to_vec();
    }
    set_header(raw, "Content-Length", &len.to_string())
}

/// Decode a `Transfer-Encoding: chunked` body. Returns the input on malformed data.
pub fn dechunk(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    let mut i = 0;
    loop {
        let Some(nl) = body[i..].iter().position(|&b| b == b'\n') else {
            return body.to_vec();
        };
        let line = String::from_utf8_lossy(&body[i..i + nl]);
        let size_str = line
            .trim()
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        let Ok(size) = usize::from_str_radix(&size_str, 16) else {
            return body.to_vec();
        };
        i += nl + 1;
        if size == 0 {
            return out;
        }
        // A hostile size (e.g. `ffffffffffffffff`) must not overflow the offset.
        let end = match i.checked_add(size) {
            Some(end) if end <= body.len() => end,
            _ => {
                out.extend_from_slice(&body[i..]);
                return out;
            }
        };
        out.extend_from_slice(&body[i..end]);
        i = end;
        while i < body.len() && (body[i] == b'\r' || body[i] == b'\n') {
            i += 1;
            if body.get(i - 1) == Some(&b'\n') {
                break;
            }
        }
    }
}

/// Most bytes a compressed body may inflate to; the rest is cut (decompression bombs).
pub const MAX_DECOMPRESSED: u64 = 64 * 1024 * 1024;

/// Read at most [`MAX_DECOMPRESSED`] bytes from a decoder. Returns `None` on a decode
/// error, otherwise the bytes and whether the output was cut at the limit.
pub fn read_limited(r: impl Read) -> Option<(Vec<u8>, bool)> {
    let mut out = Vec::new();
    r.take(MAX_DECOMPRESSED + 1).read_to_end(&mut out).ok()?;
    let truncated = out.len() as u64 > MAX_DECOMPRESSED;
    out.truncate(MAX_DECOMPRESSED as usize);
    Some((out, truncated))
}

/// The body with transfer- and content-encodings removed (chunked, gzip, deflate).
/// Inflated output is capped at [`MAX_DECOMPRESSED`] bytes.
pub fn decoded_body(raw: &[u8]) -> Vec<u8> {
    decoded_body_limited(raw).0
}

/// Like [`decoded_body`], also telling whether decompression hit the size cap.
pub fn decoded_body_limited(raw: &[u8]) -> (Vec<u8>, bool) {
    let Some(head) = parse_head(raw) else {
        return (Vec::new(), false);
    };
    let mut b = raw[head.body..].to_vec();
    if head
        .header("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        b = dechunk(&b);
    }
    match head
        .header("content-encoding")
        .map(|v| v.trim().to_ascii_lowercase())
    {
        Some(e) if e == "gzip" || e == "x-gzip" => {
            if let Some(r) = read_limited(flate2::read::MultiGzDecoder::new(&b[..])) {
                return r;
            }
        }
        Some(e) if e == "deflate" => {
            if let Some(r) = read_limited(flate2::read::ZlibDecoder::new(&b[..])) {
                return r;
            }
            if let Some(r) = read_limited(flate2::read::DeflateDecoder::new(&b[..])) {
                return r;
            }
        }
        _ => {}
    }
    (b, false)
}

/// Percent-decode (`+` as space when `form` is set).
pub fn url_decode(s: &str, form: bool) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h << 4 | l);
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            b'+' if form => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

/// Percent-encode everything except unreserved characters.
pub fn url_encode(s: &str, all: bool) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for &b in s.as_bytes() {
        if !all && (b.is_ascii_alphanumeric() || b"-_.~".contains(&b)) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `a=1&b=2` → pairs (decoded).
pub fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (url_decode(k, true), url_decode(v, true)),
            None => (url_decode(p, true), String::new()),
        })
        .collect()
}

/// Cookies from every `Cookie` header of a request.
pub fn request_cookies(head: &Head) -> Vec<(String, String)> {
    head.headers_named("cookie")
        .flat_map(|v| v.split(';'))
        .filter_map(|c| {
            let c = c.trim();
            if c.is_empty() {
                return None;
            }
            Some(match c.split_once('=') {
                Some((k, v)) => (k.trim().to_string(), v.trim().to_string()),
                None => (c.to_string(), String::new()),
            })
        })
        .collect()
}

/// A `Set-Cookie` header, split into name, value and attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetCookie {
    pub name: String,
    pub value: String,
    pub attributes: Vec<(String, String)>,
}

pub fn response_cookies(head: &Head) -> Vec<SetCookie> {
    head.headers_named("set-cookie")
        .filter_map(|v| {
            let mut parts = v.split(';');
            let (name, value) = parts.next()?.split_once('=')?;
            let attributes = parts
                .map(|a| {
                    let a = a.trim();
                    match a.split_once('=') {
                        Some((k, v)) => (k.trim().to_string(), v.trim().to_string()),
                        None => (a.to_string(), String::new()),
                    }
                })
                .filter(|(k, _)| !k.is_empty())
                .collect();
            Some(SetCookie {
                name: name.trim().to_string(),
                value: value.trim().to_string(),
                attributes,
            })
        })
        .collect()
}

/// Pretty-print a body for display, based on content type and sniffing.
/// Returns the text and a language hint (`json`, `html`, `xml`, `javascript`, `css`, `text`).
pub fn pretty_body(content_type: Option<&str>, body: &[u8]) -> (String, &'static str) {
    let ct = content_type.unwrap_or("").to_ascii_lowercase();
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim_start();
    let looks_json = trimmed.starts_with('{') || trimmed.starts_with('[');
    if ct.contains("json") || looks_json {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) {
            if let Ok(s) = serde_json::to_string_pretty(&v) {
                return (s, "json");
            }
        }
    }
    if ct.contains("html")
        || trimmed.starts_with("<!")
        || trimmed.to_ascii_lowercase().starts_with("<html")
    {
        return (indent_markup(&text), "html");
    }
    if ct.contains("xml") || trimmed.starts_with("<?xml") {
        return (indent_markup(&text), "html");
    }
    if ct.contains("javascript") || ct.contains("ecmascript") {
        return (text.into_owned(), "javascript");
    }
    if ct.contains("css") {
        return (text.into_owned(), "css");
    }
    (text.into_owned(), "text")
}

/// A forgiving markup indenter: one tag per line, nested by depth.
fn indent_markup(s: &str) -> String {
    const VOID: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source",
        "track", "wbr",
    ];
    let mut out = String::with_capacity(s.len() + s.len() / 4);
    let mut depth: usize = 0;
    let mut rest = s;
    let push_line = |out: &mut String, depth: usize, line: &str| {
        let line = line.trim();
        if !line.is_empty() {
            for _ in 0..depth {
                out.push_str("  ");
            }
            out.push_str(line);
            out.push('\n');
        }
    };
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            push_line(&mut out, depth, rest);
            break;
        };
        push_line(&mut out, depth, &rest[..lt]);
        rest = &rest[lt..];
        // Keep script/style bodies verbatim.
        let lower: String = rest
            .chars()
            .take(8)
            .collect::<String>()
            .to_ascii_lowercase();
        let raw_block = ["<script", "<style"]
            .into_iter()
            .find(|t| lower.starts_with(t));
        let Some(gt) = rest.find('>') else {
            push_line(&mut out, depth, rest);
            break;
        };
        let tag = &rest[..=gt];
        let name: String = tag
            .trim_start_matches(['<', '/'])
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect::<String>()
            .to_ascii_lowercase();
        if tag.starts_with("</") {
            depth = depth.saturating_sub(1);
            push_line(&mut out, depth, tag);
        } else if tag.starts_with("<!")
            || tag.starts_with("<?")
            || tag.ends_with("/>")
            || VOID.contains(&name.as_str())
        {
            push_line(&mut out, depth, tag);
        } else if let Some(t) = raw_block {
            let close = format!("</{}", &t[1..]);
            // Search after the opening tag: `<script </script>` has its only `>` inside
            // the close tag, which would put `end` before `gt + 1`.
            let end = rest[gt + 1..]
                .to_ascii_lowercase()
                .find(&close)
                .map_or(rest.len(), |i| gt + 1 + i);
            push_line(&mut out, depth, tag);
            let inner = &rest[gt + 1..end];
            for l in inner.lines() {
                push_line(&mut out, depth + 1, l);
            }
            rest = &rest[end..];
            continue;
        } else {
            push_line(&mut out, depth, tag);
            depth += 1;
        }
        rest = &rest[gt + 1..];
    }
    out
}

/// Largest body shown as text in an editor; larger bodies are cut with a note.
/// Text editors lay out every line on the UI thread, so megabytes of text (or
/// binary shown lossily) freeze the window.
pub const MAX_DISPLAY_BODY: usize = 256 * 1024;

/// Whether a body is binary, judged by content type and then by sniffing.
pub fn is_binary_body(content_type: Option<&str>, body: &[u8]) -> bool {
    let ct = content_type.unwrap_or("").to_ascii_lowercase();
    let textual = ct.starts_with("text/")
        || [
            "json",
            "xml",
            "javascript",
            "ecmascript",
            "html",
            "css",
            "x-www-form-urlencoded",
            "graphql",
            "yaml",
            "csv",
            "x-component",
        ]
        .iter()
        .any(|t| ct.contains(t));
    if textual {
        return false;
    }
    if [
        "image/",
        "video/",
        "audio/",
        "font/",
        "application/octet-stream",
        "application/zip",
        "application/pdf",
        "application/wasm",
        "protobuf",
        "grpc",
        "msgpack",
    ]
    .iter()
    .any(|t| ct.contains(t))
    {
        return true;
    }
    let sample = &body[..body.len().min(4096)];
    if sample.is_empty() {
        return false;
    }
    if sample.contains(&0) {
        return true;
    }
    let odd = sample
        .iter()
        .filter(|&&b| b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0c))
        .count();
    odd * 20 > sample.len()
        || std::str::from_utf8(&sample[..sample.len().saturating_sub(3)]).is_err() && odd > 0
}

/// A raw message as editor text: the head verbatim, and the body unless it is
/// binary or longer than `max`, in which case a short note stands in for it (or
/// for the cut part). The flag is true when the text is not the whole message.
pub fn display_text(raw: &[u8], max: usize) -> (String, bool) {
    // No blank line: a bare payload (e.g. a WebSocket frame), all body.
    let end = head_end(raw).unwrap_or(0);
    let body = &raw[end..];
    let head_text = String::from_utf8_lossy(&raw[..end]);
    if body.is_empty() {
        return (head_text.into_owned(), false);
    }
    let head = if end > 0 { parse_head(raw) } else { None };
    let ct = head
        .as_ref()
        .and_then(|h| h.header("content-type").map(str::to_string));
    let encoded = head.as_ref().is_some_and(|h| {
        h.header("content-encoding")
            .is_some_and(|e| !e.trim().eq_ignore_ascii_case("identity"))
    });
    let mut out = head_text.into_owned();
    if encoded || is_binary_body(ct.as_deref(), body) {
        let (what, tab) = if encoded {
            ("encoded", "the Pretty tab shows it decoded")
        } else {
            ("binary", "see the Hex tab")
        };
        out.push_str(&format!(
            "[{what} body, {} bytes{}: {tab}]",
            body.len(),
            ct.map(|c| format!(", {c}")).unwrap_or_default()
        ));
        return (out, true);
    }
    if body.len() > max {
        let mut cut = max;
        while cut > 0 && (body[cut] & 0xC0) == 0x80 {
            cut -= 1;
        }
        out.push_str(&String::from_utf8_lossy(&body[..cut]));
        out.push_str(&format!(
            "\n\n[… {} more bytes not shown]",
            body.len() - cut
        ));
        return (out, true);
    }
    out.push_str(&String::from_utf8_lossy(body));
    (out, false)
}

/// Cut text for an editor to at most `max` bytes (on a char boundary), noting what was left out.
pub fn cap_text(mut text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut cut = max;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let rest = text.len() - cut;
    text.truncate(cut);
    text.push_str(&format!("\n\n[… {rest} more bytes not shown]"));
    text
}

/// Rebuild a message after its abbreviated `display_text` was edited: the edited
/// head with the original body bytes.
pub fn splice_edited_head(edited: &str, original: &[u8]) -> Vec<u8> {
    let head_only = match head_end(edited.as_bytes()) {
        Some(e) => &edited[..e],
        None => edited,
    };
    let mut out = from_editor(head_only);
    out.extend_from_slice(body(original));
    out
}

/// Classic 16-bytes-per-line hex dump.
pub fn hexdump(data: &[u8], limit: usize) -> String {
    let mut out = String::new();
    for (i, chunk) in data.chunks(16).take(limit.div_ceil(16)).enumerate() {
        out.push_str(&format!("{:08x}  ", i * 16));
        for j in 0..16 {
            match chunk.get(j) {
                Some(b) => out.push_str(&format!("{b:02x} ")),
                None => out.push_str("   "),
            }
            if j == 7 {
                out.push(' ');
            }
        }
        out.push_str(" |");
        for &b in chunk {
            out.push(if (0x20..0x7f).contains(&b) {
                b as char
            } else {
                '.'
            });
        }
        out.push_str("|\n");
    }
    if data.len() > limit {
        out.push_str(&format!("… {} more bytes\n", data.len() - limit));
    }
    out
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Request URL from its target and connection info.
pub fn url_of(head: &Head, host: &str, port: u16, tls: bool) -> String {
    let target = head.target();
    if target.starts_with("http://") || target.starts_with("https://") {
        return target.to_string();
    }
    let default = if tls { 443 } else { 80 };
    let scheme = if tls { "https" } else { "http" };
    let host_part = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    if port == default {
        format!("{scheme}://{host_part}{target}")
    } else {
        format!("{scheme}://{host_part}:{port}{target}")
    }
}

const HOP: &[&str] = &[
    "host",
    "content-length",
    "connection",
    "proxy-connection",
    "transfer-encoding",
];

/// Render a request as a `curl` command.
pub fn to_curl(raw: &[u8], host: &str, port: u16, tls: bool) -> String {
    let Some(head) = parse_head(raw) else {
        return String::new();
    };
    let mut s = format!(
        "curl -i -s -k -X {} {}",
        shell_quote(head.method()),
        shell_quote(&url_of(&head, host, port, tls))
    );
    for h in &head.headers {
        if HOP.contains(&h.name.to_ascii_lowercase().as_str()) {
            continue;
        }
        s.push_str(&format!(
            " \\\n  -H {}",
            shell_quote(&format!("{}: {}", h.name, h.value))
        ));
    }
    let body = &raw[head.body..];
    if !body.is_empty() {
        s.push_str(&format!(
            " \\\n  --data-binary {}",
            shell_quote(&String::from_utf8_lossy(body))
        ));
    }
    s
}

/// Render a request as a Python `requests` snippet.
pub fn to_python(raw: &[u8], host: &str, port: u16, tls: bool) -> String {
    let Some(head) = parse_head(raw) else {
        return String::new();
    };
    let lit = |s: &str| serde_json::to_string(s).unwrap_or_default();
    let mut s = String::from("import requests\n\n");
    s.push_str(&format!("url = {}\n", lit(&url_of(&head, host, port, tls))));
    s.push_str("headers = {\n");
    for h in &head.headers {
        if HOP.contains(&h.name.to_ascii_lowercase().as_str()) {
            continue;
        }
        s.push_str(&format!("    {}: {},\n", lit(&h.name), lit(&h.value)));
    }
    s.push_str("}\n");
    let body = &raw[head.body..];
    if body.is_empty() {
        s.push_str(&format!(
            "r = requests.request({}, url, headers=headers, verify=False)\n",
            lit(head.method())
        ));
    } else {
        s.push_str(&format!("data = {}\n", lit(&String::from_utf8_lossy(body))));
        s.push_str(&format!(
            "r = requests.request({}, url, headers=headers, data=data, verify=False)\n",
            lit(head.method())
        ));
    }
    s.push_str("print(r.status_code, len(r.content))\n");
    s
}

/// Build a raw GET request for a URL (used by "new replay from URL").
pub fn request_for_url(url: &str) -> Option<(Vec<u8>, String, u16, bool)> {
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        (false, url)
    };
    let split = rest.find(['/', '?']).unwrap_or(rest.len());
    let (auth, path) = rest.split_at(split);
    if auth.is_empty() {
        return None;
    }
    let (host, port) = match auth.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => (h.to_string(), p.parse().ok()?),
        _ => (auth.to_string(), if tls { 443 } else { 80 }),
    };
    let target = if path.is_empty() {
        "/".to_string()
    } else if path.starts_with('?') {
        format!("/{path}")
    } else {
        path.to_string()
    };
    let raw = format!("GET {target} HTTP/1.1\r\nHost: {auth}\r\nUser-Agent: corvid\r\nAccept: */*\r\nConnection: close\r\n\r\n").into_bytes();
    Some((raw, host, port, tls))
}

#[cfg(test)]
mod tests {
    #[test]
    fn dechunk_hostile_size_does_not_panic() {
        assert_eq!(
            super::dechunk(b"ffffffffffffffff\r\nabc\r\n0\r\n\r\n"),
            b"abc\r\n0\r\n\r\n"
        );
        assert_eq!(super::dechunk(b"3\r\nabc\r\n0\r\n\r\n"), b"abc");
    }

    #[test]
    fn indent_markup_unclosed_script_tag() {
        for html in [
            "<script </script>",
            "<style </style>",
            "<script <x></script>",
            "<script",
        ] {
            let _ = super::indent_markup(html);
        }
    }

    #[test]
    fn decompression_is_capped() {
        use std::io::Write;
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        let zeros = vec![0u8; 1024 * 1024];
        for _ in 0..(super::MAX_DECOMPRESSED / zeros.len() as u64 + 2) {
            enc.write_all(&zeros).unwrap();
        }
        let gz = enc.finish().unwrap();
        let mut raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
            gz.len()
        )
        .into_bytes();
        raw.extend_from_slice(&gz);
        let (body, truncated) = super::decoded_body_limited(&raw);
        assert!(truncated);
        assert_eq!(body.len() as u64, super::MAX_DECOMPRESSED);
    }

    #[test]
    fn display_text_hides_binary_and_cuts_long_bodies() {
        let mut img = b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\n\r\n".to_vec();
        img.extend(std::iter::repeat_n(0u8, 5000));
        let (t, abbr) = super::display_text(&img, 1024);
        assert!(
            abbr && t.starts_with("HTTP/1.1 200 OK")
                && t.contains("[binary body, 5000 bytes, image/png")
        );

        let mut big = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\n".to_vec();
        big.extend(std::iter::repeat_n(b'a', 5000));
        let (t, abbr) = super::display_text(&big, 1024);
        assert!(abbr && t.contains("[… 3976 more bytes not shown]"));

        let small = b"GET / HTTP/1.1\r\nHost: x\r\n\r\nhello";
        assert_eq!(
            super::display_text(small, 1024),
            (String::from_utf8_lossy(small).into_owned(), false)
        );
        // Bare binary payload without a head (WebSocket frame).
        assert!(super::display_text(&[0, 1, 2, 3, 0xff], 1024).1);
    }

    #[test]
    fn splice_keeps_original_body() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\n\r\n\x00\x01\x02";
        let (shown, _) = super::display_text(raw, 1024);
        let edited = shown.replace("200 OK", "403 Forbidden");
        assert_eq!(
            super::splice_edited_head(&edited, raw),
            b"HTTP/1.1 403 Forbidden\r\nContent-Type: image/png\r\n\r\n\x00\x01\x02".to_vec()
        );
    }

    use super::*;

    const REQ: &[u8] = b"POST /a?x=1&y=%20z HTTP/1.1\r\nHost: h.com\r\nCookie: a=1; b=2\r\nContent-Length: 3\r\n\r\nabc";

    #[test]
    fn head() {
        let h = parse_head(REQ).unwrap();
        assert_eq!(h.method(), "POST");
        assert_eq!(h.target(), "/a?x=1&y=%20z");
        assert_eq!(h.header("HOST"), Some("h.com"));
        assert_eq!(body(REQ), b"abc");
        assert_eq!(
            request_cookies(&h),
            vec![("a".into(), "1".into()), ("b".into(), "2".into())]
        );
    }

    #[test]
    fn editor_roundtrip_and_length() {
        let edited = from_editor("POST / HTTP/1.1\nHost: h\nContent-Length: 1\n\nhello");
        assert_eq!(
            edited,
            b"POST / HTTP/1.1\r\nHost: h\r\nContent-Length: 1\r\n\r\nhello"
        );
        let fixed = fix_content_length(&edited);
        assert_eq!(
            parse_head(&fixed).unwrap().header("content-length"),
            Some("5")
        );
        let nobody = from_editor("GET / HTTP/1.1\nHost: h\n");
        assert_eq!(fix_content_length(&nobody), nobody);
    }

    #[test]
    fn query_and_decode() {
        assert_eq!(
            parse_query("x=1&y=%20z&f"),
            vec![
                ("x".into(), "1".into()),
                ("y".into(), " z".into()),
                ("f".into(), "".into())
            ]
        );
        assert_eq!(url_decode("a%2", false), "a%2");
        assert_eq!(url_decode("%41+", true), "A ");
        assert_eq!(dechunk(b"3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"), b"abcde");
    }

    #[test]
    fn exports() {
        let c = to_curl(REQ, "h.com", 443, true);
        assert!(c.contains("'https://h.com/a?x=1&y=%20z'"));
        assert!(c.contains("--data-binary 'abc'"));
        assert!(!c.contains("Content-Length"));
        let (raw, host, port, tls) = request_for_url("https://ex.com:8443/p?q").unwrap();
        assert_eq!((host.as_str(), port, tls), ("ex.com", 8443, true));
        assert!(raw.starts_with(b"GET /p?q HTTP/1.1\r\nHost: ex.com:8443\r\n"));
    }

    #[test]
    fn pretty() {
        let (s, lang) = pretty_body(Some("application/json"), br#"{"a":[1,2]}"#);
        assert_eq!(lang, "json");
        assert!(s.contains("\n"));
        let (h, _) = pretty_body(Some("text/html"), b"<html><body><p>x</p><br></body></html>");
        assert_eq!(
            h,
            "<html>\n  <body>\n    <p>\n      x\n    </p>\n    <br>\n  </body>\n</html>\n"
        );
    }
}
