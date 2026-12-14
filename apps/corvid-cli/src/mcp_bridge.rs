//! `corvid mcp`: a stdio <-> HTTP bridge for MCP clients that only speak stdio.
//! Each line on stdin is a JSON-RPC message; it is POSTed to the running server's
//! `/mcp` endpoint and the reply is written to stdout as one line.

use std::io::Write as _;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// `http://host:port` -> (`host:port`, `host`).
fn authority(url: &str) -> Res<(String, String)> {
    let rest = url
        .strip_prefix("http://")
        .ok_or("only http:// URLs are supported (the API listens on localhost)")?;
    let auth = rest.split('/').next().unwrap_or(rest).to_string();
    let host = auth
        .rsplit_once(':')
        .map(|(h, _)| h.to_string())
        .unwrap_or_else(|| auth.clone());
    let auth = if auth.contains(':') {
        auth
    } else {
        format!("{auth}:80")
    };
    Ok((auth, host))
}

async fn post(
    addr: &str,
    host: &str,
    path: &str,
    token: Option<&str>,
    session: Option<&str>,
    body: &[u8],
) -> Res<(u16, Vec<(String, String)>, Vec<u8>)> {
    let mut s = TcpStream::connect(addr).await?;
    let mut head = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(t) = token {
        head.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    if let Some(sid) = session {
        head.push_str(&format!("Mcp-Session-Id: {sid}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).await?;
    s.write_all(body).await?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).await?;
    let end = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("malformed HTTP response")?;
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut lines = head.lines();
    let status: u16 = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .ok_or("bad status line")?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let mut body = buf[end + 4..].to_vec();
    if headers
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.eq_ignore_ascii_case("chunked"))
    {
        body = dechunk(&body);
    }
    Ok((status, headers, body))
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(i) = b.windows(2).position(|w| w == b"\r\n") {
        let size = usize::from_str_radix(
            String::from_utf8_lossy(&b[..i])
                .split(';')
                .next()
                .unwrap_or("0")
                .trim(),
            16,
        )
        .unwrap_or(0);
        if size == 0 || b.len() < i + 2 + size {
            break;
        }
        out.extend_from_slice(&b[i + 2..i + 2 + size]);
        b = &b[(i + 4 + size).min(b.len())..];
    }
    out
}

async fn guest_token(addr: &str, host: &str) -> Res<String> {
    let q = br#"{"query":"mutation{loginAsGuest{token{accessToken}}}"}"#;
    let (_, _, body) = post(addr, host, "/graphql", None, None, q).await?;
    let v: Value = serde_json::from_slice(&body)?;
    v.pointer("/data/loginAsGuest/token/accessToken")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("loginAsGuest failed: {v}").into())
}

pub async fn run(url: &str, token: Option<String>) -> Res<()> {
    let (addr, host) = authority(url)?;
    let token = match token {
        Some(t) => Some(t),
        None => match guest_token(&addr, &host).await {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!("corvid mcp: no token ({e}); continuing without one");
                None
            }
        },
    };
    let mut session: Option<String> = None;
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let reply = match post(
            &addr,
            &host,
            "/mcp",
            token.as_deref(),
            session.as_deref(),
            line.as_bytes(),
        )
        .await
        {
            Ok((status, headers, body)) => {
                if let Some((_, sid)) = headers.iter().find(|(k, _)| k == "mcp-session-id") {
                    session = Some(sid.clone());
                }
                if status == 202 || body.is_empty() {
                    continue;
                }
                String::from_utf8_lossy(&body).trim().to_string()
            }
            Err(e) => {
                // Answer requests with a JSON-RPC error so the client does not hang.
                let id = serde_json::from_str::<Value>(&line)
                    .ok()
                    .and_then(|v| v.get("id").cloned());
                match id {
                    Some(id) => serde_json::json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": format!("corvid is not reachable at {url}: {e}") } }).to_string(),
                    None => continue,
                }
            }
        };
        let mut out = std::io::stdout().lock();
        writeln!(out, "{reply}")?;
        out.flush()?;
    }
    Ok(())
}
