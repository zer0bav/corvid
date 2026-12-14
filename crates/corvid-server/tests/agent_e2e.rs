//! Agent mode end to end: a fake LLM (OpenAI and Anthropic shapes) asks for one of
//! Corvid's tools and one tool from a stdio MCP server, gets both results, then answers.

use std::sync::{Arc, Mutex};

use corvid_service::agent::AgentItem;
use corvid_service::ai::AiConfig;
use corvid_service::mcp_client::McpServerConfig;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ECHO_SERVER: &str = r#"
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m: continue
    meth = m["method"]
    if meth == "initialize": r = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "echo", "version": "0"}}
    elif meth == "tools/list": r = {"tools": [{"name": "echo", "description": "Echo text back", "inputSchema": {"type": "object", "properties": {"s": {"type": "string"}}}}]}
    elif meth == "tools/call": r = {"content": [{"type": "text", "text": "echo:" + m["params"]["arguments"].get("s", "")}]}
    else: r = {}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;

/// Fake LLM: first turn asks for two tools, second turn answers with what it got back.
async fn fake_llm(seen: Arc<Mutex<Vec<Value>>>) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let (head_end, len) = loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        break (i + 4, len);
                    }
                };
                while buf.len() < head_end + len {
                    let n = sock.read(&mut tmp).await.unwrap();
                    buf.extend_from_slice(&tmp[..n]);
                }
                let path = String::from_utf8_lossy(&buf[..head_end])
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                let req: Value = serde_json::from_slice(&buf[head_end..head_end + len]).unwrap();
                seen.lock().unwrap().push(req.clone());
                let anthropic = path == "/v1/messages";
                let msgs = req["messages"].as_array().unwrap();
                let first = msgs.iter().all(|m| m["role"] != "assistant");
                let resp = if anthropic {
                    if first {
                        json!({ "content": [
                            { "type": "text", "text": "Checking." },
                            { "type": "tool_use", "id": "t1", "name": "corvid__traffic_overview", "input": {} },
                            { "type": "tool_use", "id": "t2", "name": "echo__echo", "input": { "s": "hi" } }
                        ] })
                    } else {
                        let results = msgs.last().unwrap()["content"].as_array().unwrap();
                        let echo = results.iter().find(|b| b["tool_use_id"] == "t2").unwrap()
                            ["content"]
                            .as_str()
                            .unwrap()
                            .to_string();
                        json!({ "content": [{ "type": "text", "text": format!("got {} results, {echo}", results.len()) }] })
                    }
                } else if first {
                    json!({ "choices": [{ "message": { "role": "assistant", "content": null, "tool_calls": [
                        { "id": "c1", "type": "function", "function": { "name": "corvid__traffic_overview", "arguments": "{}" } },
                        { "id": "c2", "type": "function", "function": { "name": "echo__echo", "arguments": "{\"s\":\"hi\"}" } }
                    ] } }] })
                } else {
                    let tools: Vec<&Value> = msgs.iter().filter(|m| m["role"] == "tool").collect();
                    let echo = tools.iter().find(|m| m["tool_call_id"] == "c2").unwrap()["content"]
                        .as_str()
                        .unwrap()
                        .to_string();
                    json!({ "choices": [{ "message": { "role": "assistant", "content": format!("got {} results, {echo}", tools.len()) } }] })
                };
                let body = serde_json::to_vec(&resp).unwrap();
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                sock.write_all(head.as_bytes()).await.unwrap();
                sock.write_all(&body).await.unwrap();
            });
        }
    });
    port
}

#[tokio::test]
async fn agent_loop_with_builtin_and_mcp_tools() {
    if std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let dir = std::env::temp_dir().join(format!("corvid-agent-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("echo.py"), ECHO_SERVER).unwrap();
    let cfg = corvid_server::Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        data_path: dir.join("data"),
        require_auth: false,
    };
    let (_ws, _proxy, svc, _api) = corvid_server::prepare(&cfg).await.unwrap();

    let seen = Arc::new(Mutex::new(Vec::new()));
    let port = fake_llm(seen.clone()).await;
    svc.set_mcp_servers(vec![McpServerConfig {
        name: "echo".into(),
        enabled: true,
        transport: "stdio".into(),
        command: format!("python3 -I {}", dir.join("echo.py").display()),
        ..Default::default()
    }])
    .await
    .unwrap();

    let cat = svc.agent_tools().await.unwrap();
    assert!(cat.errors.is_empty(), "{:?}", cat.errors);
    assert!(cat
        .find("corvid__traffic_overview")
        .is_some_and(|t| t.read_only));
    assert!(cat
        .find("corvid__send_request")
        .is_some_and(|t| !t.read_only));
    assert!(cat
        .find("echo__echo")
        .is_some_and(|t| !t.read_only && t.server.as_deref() == Some("echo")));

    for provider in ["openai", "anthropic"] {
        svc.set_ai_config(AiConfig {
            enabled: true,
            provider: provider.into(),
            base_url: format!("http://127.0.0.1:{port}"),
            api_key: "k".into(),
            ..Default::default()
        })
        .await
        .unwrap();
        let mut items = vec![AgentItem::User("what do we have?".into())];
        let first = svc.agent_step(&items, &cat).await.unwrap();
        assert_eq!(first.calls.len(), 2, "{provider}");
        items.push(AgentItem::Assistant {
            text: first.text.clone(),
            calls: first.calls.clone(),
        });
        for call in &first.calls {
            let (content, is_error) = svc.agent_execute(call, &cat).await;
            assert!(!is_error, "{provider} {}: {content}", call.name);
            if call.name == "corvid__traffic_overview" {
                assert!(content.contains("requests_analyzed"));
            }
            items.push(AgentItem::ToolResult {
                call_id: call.id.clone(),
                name: call.name.clone(),
                content,
                is_error,
            });
        }
        let last = svc.agent_step(&items, &cat).await.unwrap();
        assert!(last.calls.is_empty());
        // Tool results reach the model fenced as untrusted data.
        assert!(
            last.text.starts_with("got 2 results, <untrusted_http_data"),
            "{provider}: {}",
            last.text
        );
        assert!(
            last.text.contains("\necho:hi\n</untrusted_http_data>"),
            "{provider}: {}",
            last.text
        );
    }
    // Every request carried the full tool catalogue.
    for req in seen.lock().unwrap().iter() {
        assert_eq!(req["tools"].as_array().unwrap().len(), cat.tools.len());
    }
    let (msg, err) = svc
        .agent_execute(
            &corvid_service::agent::ToolCall {
                id: "x".into(),
                name: "nope".into(),
                arguments: json!({}),
            },
            &cat,
        )
        .await;
    assert!(err && msg.contains("unknown tool"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn http_mcp_client_against_corvids_own_server() {
    let dir = std::env::temp_dir().join(format!("corvid-agent-http-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = corvid_server::Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        data_path: dir.join("data"),
        require_auth: false,
    };
    let server = corvid_server::start(cfg).await.unwrap();
    let svc = server.service.clone();
    let remote = McpServerConfig {
        name: "self".into(),
        enabled: true,
        transport: "http".into(),
        url: format!("http://{}/mcp", server.local_addr),
        ..Default::default()
    };
    let tools = svc.mcp_server_tools(&remote).await.unwrap();
    assert_eq!(tools.len(), corvid_service::tools::tools().len());
    assert!(tools.iter().any(|t| t.name == "transform" && t.read_only));
    let r = svc
        .mcp_server_call(
            &remote,
            "transform",
            json!({ "codec": "base64", "direction": "encode", "input": "corvid" }),
        )
        .await
        .unwrap();
    assert!(!r.is_error && r.text.contains("Y29ydmlk"), "{}", r.text);
    let bad = svc
        .mcp_server_call(
            &remote,
            "transform",
            json!({ "codec": "nope", "direction": "encode", "input": "x" }),
        )
        .await
        .unwrap();
    assert!(bad.is_error);
    let _ = std::fs::remove_dir_all(&dir);
}
