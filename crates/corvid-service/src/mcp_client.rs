//! Client side of the Model Context Protocol: Corvid's assistant can use tools from
//! external MCP servers next to its own. Two transports:
//!
//! - `http`: Streamable HTTP. Each JSON-RPC request is a POST; the reply is either a JSON
//!   body or an SSE stream whose `data:` lines carry the response. The `Mcp-Session-Id`
//!   from `initialize` is sent on every later request.
//! - `stdio`: a child process speaking newline-delimited JSON-RPC on stdin/stdout.
//!
//! Connections are cached per server config and reused until the config changes.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex};

use crate::{Error, Result, Service, ServiceEvent};

const KEY: &str = "mcp_servers";
const PROTOCOL: &str = "2025-06-18";
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
const INIT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct McpServerConfig {
    /// Short name; tools appear to the model as `<name>__<tool>`.
    pub name: String,
    pub enabled: bool,
    /// `http` or `stdio`.
    pub transport: String,
    /// Endpoint for `http`, e.g. `http://127.0.0.1:3000/mcp`.
    #[serde(default)]
    pub url: String,
    /// Extra HTTP headers, one `Name: value` per entry (e.g. an Authorization header).
    #[serde(default)]
    pub headers: Vec<String>,
    /// Command line for `stdio`, e.g. `npx -y @modelcontextprotocol/server-everything`.
    #[serde(default)]
    pub command: String,
    /// Extra environment for `stdio`, one `NAME=value` per entry.
    #[serde(default)]
    pub env: Vec<String>,
}

impl McpServerConfig {
    /// Model-safe prefix: `[A-Za-z0-9_-]`, at most 24 chars.
    pub fn prefix(&self) -> String {
        sanitize(&self.name, 24)
    }
}

/// Keep `[A-Za-z0-9_-]`, map everything else to `_`, cut to `max` chars.
pub fn sanitize(s: &str, max: usize) -> String {
    let out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(max)
        .collect();
    if out.is_empty() {
        "mcp".into()
    } else {
        out
    }
}

/// A tool offered by an external server.
#[derive(Debug, Clone)]
pub struct RemoteTool {
    pub name: String,
    pub description: String,
    pub schema: Value,
    pub read_only: bool,
}

/// Result of calling a remote tool.
#[derive(Debug, Clone)]
pub struct RemoteResult {
    pub text: String,
    pub is_error: bool,
}

// ---------------------------------------------------------------------------
// Connections
// ---------------------------------------------------------------------------

enum Transport {
    Http {
        url: String,
        headers: Vec<(String, String)>,
        session: Mutex<Option<String>>,
    },
    Stdio(StdioConn),
}

struct StdioConn {
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<std::sync::Mutex<HashMap<i64, oneshot::Sender<Value>>>>,
    stderr: Arc<std::sync::Mutex<String>>,
    _child: Mutex<Child>,
}

struct Client {
    transport: Transport,
    next_id: AtomicI64,
    tools: Mutex<Option<Vec<RemoteTool>>>,
}

type Registry = Mutex<HashMap<String, (McpServerConfig, Arc<Client>)>>;

fn registry() -> &'static Registry {
    static R: OnceLock<Registry> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

fn rpc_error_text(v: &Value) -> Option<String> {
    let e = v.get("error")?;
    Some(format!(
        "{} (code {})",
        e.get("message").and_then(Value::as_str).unwrap_or("error"),
        e.get("code").and_then(Value::as_i64).unwrap_or(0)
    ))
}

/// Find the JSON-RPC response with `id` inside an SSE body.
fn sse_response(body: &str, id: i64) -> Option<Value> {
    let mut data = String::new();
    let mut found = None;
    let mut flush = |data: &mut String| {
        if !data.is_empty() {
            if let Ok(v) = serde_json::from_str::<Value>(data) {
                if v.get("id").and_then(Value::as_i64) == Some(id) && found.is_none() {
                    found = Some(v);
                }
            }
            data.clear();
        }
    };
    for line in body.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            flush(&mut data);
        } else if let Some(d) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(d.strip_prefix(' ').unwrap_or(d));
        }
    }
    flush(&mut data);
    found
}

/// Split `http://host:port/path` into a base URL and a path for [`crate::ai::http_post`].
fn split_url(url: &str) -> Result<(String, String)> {
    let (_, _, _, path) = crate::ai::parse_base_url(url)?;
    let trimmed = url.trim().trim_end_matches('/');
    let base = trimmed
        .strip_suffix(path.as_str())
        .unwrap_or(trimmed)
        .to_string();
    Ok((base, if path.is_empty() { "/".into() } else { path }))
}

/// Split a command line on whitespace, honouring single and double quotes.
pub fn split_command(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has = false;
    for c in cmd.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                has = true;
            }
            (None, c) if c.is_whitespace() => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

impl Client {
    async fn connect(cfg: &McpServerConfig) -> Result<Client> {
        let transport = match cfg.transport.as_str() {
            "stdio" => Transport::Stdio(spawn(cfg)?),
            _ => {
                if cfg.url.trim().is_empty() {
                    return Err(Error::Invalid(format!(
                        "MCP server `{}` has no URL",
                        cfg.name
                    )));
                }
                let headers = cfg
                    .headers
                    .iter()
                    .filter_map(|h| {
                        h.split_once(':')
                            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                    })
                    .filter(|(k, _)| !k.is_empty())
                    .collect();
                Transport::Http {
                    url: cfg.url.trim().to_string(),
                    headers,
                    session: Mutex::new(None),
                }
            }
        };
        let client = Client {
            transport,
            next_id: AtomicI64::new(1),
            tools: Mutex::new(None),
        };
        let init = tokio::time::timeout(
            INIT_TIMEOUT,
            client.request(
                "initialize",
                json!({ "protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": { "name": "corvid", "version": env!("CARGO_PKG_VERSION") } }),
            ),
        )
        .await
        .map_err(|_| Error::Upstream(format!("MCP server `{}` did not answer initialize", cfg.name)))??;
        if init.get("protocolVersion").is_none() {
            return Err(Error::Upstream(format!(
                "MCP server `{}` sent an invalid initialize result",
                cfg.name
            )));
        }
        client.notify("notifications/initialized").await?;
        Ok(client)
    }

    async fn notify(&self, method: &str) -> Result<()> {
        let msg = json!({ "jsonrpc": "2.0", "method": method });
        match &self.transport {
            Transport::Http { .. } => {
                // Servers answer 202; the body (if any) is ignored.
                let _ = self.post(&msg).await?;
                Ok(())
            }
            Transport::Stdio(s) => write_line(&s.stdin, &msg).await,
        }
    }

    /// Send a request and return its `result`.
    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let reply = match &self.transport {
            Transport::Http { .. } => {
                let resp = self.post(&msg).await?;
                let text = String::from_utf8_lossy(&resp.body).into_owned();
                if !(200..300).contains(&resp.status) {
                    return Err(Error::Upstream(format!(
                        "MCP server returned HTTP {}: {}",
                        resp.status,
                        text.chars().take(300).collect::<String>()
                    )));
                }
                let is_sse = resp
                    .header("content-type")
                    .is_some_and(|c| c.contains("text/event-stream"));
                if is_sse {
                    sse_response(&text, id).ok_or_else(|| {
                        Error::Upstream("MCP server's event stream had no response".into())
                    })?
                } else {
                    serde_json::from_str::<Value>(&text).map_err(|e| {
                        Error::Upstream(format!("MCP server sent invalid JSON: {e}"))
                    })?
                }
            }
            Transport::Stdio(s) => {
                let (tx, rx) = oneshot::channel();
                s.pending.lock().unwrap().insert(id, tx);
                if let Err(e) = write_line(&s.stdin, &msg).await {
                    s.pending.lock().unwrap().remove(&id);
                    return Err(e);
                }
                match tokio::time::timeout(CALL_TIMEOUT, rx).await {
                    Ok(Ok(v)) => v,
                    Ok(Err(_)) => {
                        let tail = s.stderr.lock().unwrap().clone();
                        return Err(Error::Upstream(format!(
                            "MCP server exited{}",
                            if tail.trim().is_empty() {
                                String::new()
                            } else {
                                format!(": {}", tail.trim())
                            }
                        )));
                    }
                    Err(_) => {
                        s.pending.lock().unwrap().remove(&id);
                        return Err(Error::Upstream(format!(
                            "MCP server did not answer `{method}` in time"
                        )));
                    }
                }
            }
        };
        if let Some(err) = rpc_error_text(&reply) {
            return Err(Error::Upstream(format!("MCP `{method}` failed: {err}")));
        }
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn post(&self, msg: &Value) -> Result<crate::ai::PostResponse> {
        let Transport::Http {
            url,
            headers,
            session,
        } = &self.transport
        else {
            unreachable!()
        };
        let (base, path) = split_url(url)?;
        let mut hs = headers.clone();
        hs.push(("MCP-Protocol-Version".into(), PROTOCOL.into()));
        if let Some(sid) = session.lock().await.clone() {
            hs.push(("Mcp-Session-Id".into(), sid));
        }
        let body = serde_json::to_vec(msg).unwrap_or_default();
        let resp = tokio::time::timeout(
            CALL_TIMEOUT,
            crate::ai::http_post(
                &base,
                &path,
                &hs,
                &body,
                "application/json, text/event-stream",
            ),
        )
        .await
        .map_err(|_| Error::Upstream("MCP server timed out".into()))??;
        if let Some(sid) = resp.header("mcp-session-id") {
            *session.lock().await = Some(sid.to_string());
        }
        Ok(resp)
    }

    async fn tools(&self) -> Result<Vec<RemoteTool>> {
        if let Some(t) = self.tools.lock().await.clone() {
            return Ok(t);
        }
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..20 {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let page = self.request("tools/list", params).await?;
            for t in page
                .get("tools")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(name) = t.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let mut schema = t
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "object" }));
                if schema.get("type").is_none() {
                    schema["type"] = json!("object");
                }
                out.push(RemoteTool {
                    name: name.to_string(),
                    description: t
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    schema,
                    read_only: t
                        .pointer("/annotations/readOnlyHint")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                });
            }
            cursor = page
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        *self.tools.lock().await = Some(out.clone());
        Ok(out)
    }

    async fn call(&self, tool: &str, args: Value) -> Result<RemoteResult> {
        let r = self
            .request("tools/call", json!({ "name": tool, "arguments": args }))
            .await?;
        let mut text = String::new();
        for part in r
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let piece = match part.get("type").and_then(Value::as_str) {
                Some("text") => part
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                Some("resource") => part
                    .pointer("/resource/text")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| "[resource]".into()),
                Some(other) => format!("[{other} content]"),
                None => continue,
            };
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&piece);
        }
        if text.is_empty() {
            if let Some(sc) = r.get("structuredContent") {
                text = serde_json::to_string_pretty(sc).unwrap_or_default();
            }
        }
        Ok(RemoteResult {
            text,
            is_error: r.get("isError").and_then(Value::as_bool).unwrap_or(false),
        })
    }
}

async fn write_line(stdin: &Mutex<ChildStdin>, msg: &Value) -> Result<()> {
    let mut line = serde_json::to_vec(msg).unwrap_or_default();
    line.push(b'\n');
    let mut w = stdin.lock().await;
    w.write_all(&line)
        .await
        .map_err(|e| Error::Upstream(format!("cannot write to MCP server: {e}")))?;
    w.flush()
        .await
        .map_err(|e| Error::Upstream(format!("cannot write to MCP server: {e}")))
}

fn spawn(cfg: &McpServerConfig) -> Result<StdioConn> {
    let argv = split_command(&cfg.command);
    let Some((prog, args)) = argv.split_first() else {
        return Err(Error::Invalid(format!(
            "MCP server `{}` has no command",
            cfg.name
        )));
    };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for kv in &cfg.env {
        if let Some((k, v)) = kv.split_once('=') {
            cmd.env(k.trim(), v);
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::Upstream(format!("cannot start `{prog}`: {e}")))?;
    let stdin = Arc::new(Mutex::new(child.stdin.take().expect("piped stdin")));
    let stdout = child.stdout.take().expect("piped stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");
    let pending: Arc<std::sync::Mutex<HashMap<i64, oneshot::Sender<Value>>>> = Arc::default();
    let stderr: Arc<std::sync::Mutex<String>> = Arc::default();

    // stderr: keep the last ~2 KB for error messages.
    let tail = stderr.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 1024];
        while let Ok(n) = stderr_pipe.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let mut t = tail.lock().unwrap();
            t.push_str(&String::from_utf8_lossy(&buf[..n]));
            if t.len() > 2048 {
                let cut = t.len() - 2048;
                let cut = (cut..t.len())
                    .find(|i| t.is_char_boundary(*i))
                    .unwrap_or(t.len());
                t.drain(..cut);
            }
        }
    });

    // stdout: route responses to waiters, answer server requests.
    let (p, w) = (pending.clone(), stdin.clone());
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            let id = v.get("id").cloned();
            match (v.get("method").and_then(Value::as_str), id) {
                (None, Some(id)) => {
                    if let Some(tx) = id.as_i64().and_then(|i| p.lock().unwrap().remove(&i)) {
                        let _ = tx.send(v);
                    }
                }
                (Some(method), Some(id)) => {
                    let reply = if method == "ping" {
                        json!({ "jsonrpc": "2.0", "id": id, "result": {} })
                    } else {
                        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "not supported by corvid" } })
                    };
                    let _ = write_line(&w, &reply).await;
                }
                _ => {} // notifications: logging, progress, list_changed
            }
        }
        // EOF: fail everything still waiting.
        p.lock().unwrap().clear();
    });

    Ok(StdioConn {
        stdin,
        pending,
        stderr,
        _child: Mutex::new(child),
    })
}

/// Connected client for `cfg`, reusing a cached one when the config is unchanged.
async fn client(cfg: &McpServerConfig) -> Result<Arc<Client>> {
    let mut reg = registry().lock().await;
    if let Some((c, cl)) = reg.get(&cfg.name) {
        if c == cfg {
            return Ok(cl.clone());
        }
    }
    reg.remove(&cfg.name);
    let cl = Arc::new(Client::connect(cfg).await?);
    reg.insert(cfg.name.clone(), (cfg.clone(), cl.clone()));
    Ok(cl)
}

/// Drop a cached connection (stdio children are killed).
async fn forget(name: &str) {
    registry().lock().await.remove(name);
}

impl Service {
    pub async fn mcp_servers(&self) -> Result<Vec<McpServerConfig>> {
        Ok(self.workspace.kv_json(KEY).await?.unwrap_or_default())
    }

    pub async fn set_mcp_servers(
        &self,
        servers: Vec<McpServerConfig>,
    ) -> Result<Vec<McpServerConfig>> {
        let mut seen = std::collections::HashSet::new();
        for s in &servers {
            if s.name.trim().is_empty() {
                return Err(Error::Invalid("MCP server needs a name".into()));
            }
            if !seen.insert(s.prefix()) {
                return Err(Error::Invalid(format!(
                    "two MCP servers share the name `{}`",
                    s.prefix()
                )));
            }
        }
        // Close connections whose server went away or changed.
        let names: Vec<String> = registry().lock().await.keys().cloned().collect();
        for n in names {
            if !servers.iter().any(|s| s.name == n && s.enabled) {
                forget(&n).await;
            }
        }
        self.workspace.kv_set_json(KEY, &servers).await?;
        self.emit(ServiceEvent::AiConfigChanged);
        Ok(servers)
    }

    /// Connect (if needed) and list a server's tools.
    pub async fn mcp_server_tools(&self, cfg: &McpServerConfig) -> Result<Vec<RemoteTool>> {
        let cl = client(cfg).await?;
        match cl.tools().await {
            Ok(t) => Ok(t),
            Err(e) => {
                forget(&cfg.name).await;
                Err(e)
            }
        }
    }

    /// Call one tool on an external server.
    pub async fn mcp_server_call(
        &self,
        cfg: &McpServerConfig,
        tool: &str,
        args: Value,
    ) -> Result<RemoteResult> {
        let cl = client(cfg).await?;
        let r = cl.call(tool, args).await;
        if r.is_err() {
            // A broken stdio pipe or expired HTTP session: reconnect next time.
            forget(&cfg.name).await;
        }
        r
    }

    /// Forget cached connections so the next use reconnects (e.g. after "Test").
    pub async fn mcp_reconnect(&self, name: &str) {
        forget(name).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_split() {
        assert_eq!(
            split_command("npx -y @x/server --root '/a b'"),
            vec!["npx", "-y", "@x/server", "--root", "/a b"]
        );
        assert_eq!(
            split_command(r#"python3 "s p.py" """#),
            vec!["python3", "s p.py", ""]
        );
        assert!(split_command("   ").is_empty());
    }

    #[test]
    fn sse_parsing() {
        let body = "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n\r\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":3,\n\ndata: {\"jsonrpc\":\"2.0\",\"id\":4,\"result\":{\"ok\":true}}\n\n";
        assert_eq!(sse_response(body, 4).unwrap()["result"]["ok"], true);
        assert!(sse_response(body, 9).is_none());
    }

    #[test]
    fn url_split_and_names() {
        assert_eq!(
            split_url("http://127.0.0.1:3000/mcp").unwrap(),
            ("http://127.0.0.1:3000".into(), "/mcp".into())
        );
        assert_eq!(
            split_url("https://x.test").unwrap(),
            ("https://x.test".into(), "/".into())
        );
        assert_eq!(sanitize("my server.v2", 24), "my_server_v2");
        assert_eq!(sanitize("", 24), "mcp");
    }

    #[tokio::test]
    async fn stdio_round_trip() {
        // A tiny MCP server in Python: initialize, tools/list, tools/call (echo).
        let script = r#"
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m: continue
    meth = m["method"]
    if meth == "initialize": r = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "t", "version": "0"}}
    elif meth == "tools/list": r = {"tools": [{"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": True}}]}
    elif meth == "tools/call": r = {"content": [{"type": "text", "text": "echo:" + m["params"]["arguments"].get("s", "")}]}
    else: r = None
    out = {"jsonrpc": "2.0", "id": m["id"], "result": r} if r is not None else {"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32601, "message": "no"}}
    print(json.dumps(out), flush=True)
"#;
        if std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let dir = std::env::temp_dir().join(format!("corvid-mcp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("srv.py");
        std::fs::write(&path, script).unwrap();
        let cfg = McpServerConfig {
            name: "t".into(),
            enabled: true,
            transport: "stdio".into(),
            command: format!("python3 -I {}", path.display()),
            ..Default::default()
        };
        let cl = Client::connect(&cfg).await.unwrap();
        let tools = cl.tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        assert!(tools[0].read_only);
        let r = cl.call("echo", json!({ "s": "hi" })).await.unwrap();
        assert_eq!(r.text, "echo:hi");
        assert!(!r.is_error);
        assert!(cl.request("nope", json!({})).await.is_err());
        drop(cl);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
