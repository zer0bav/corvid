//! AI tools end to end on a real service: the scope guard, list/get after a send, smoke
//! calls of the newer tools, the HTTPQL suggestion loop and saved conversations.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use corvid_service::ai::AiConfig;
use corvid_service::tools::call_tool;
use corvid_service::Scope;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Read one request (head + Content-Length body) from a socket.
async fn read_request(sock: &mut tokio::net::TcpStream) -> (String, Vec<u8>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        let n = sock.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            return (String::from_utf8_lossy(&buf).into_owned(), Vec::new());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..i]).into_owned();
            let len = head
                .to_lowercase()
                .lines()
                .find_map(|l| {
                    l.strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            while buf.len() < i + 4 + len {
                let n = sock.read(&mut tmp).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            return (head, buf[i + 4..].to_vec());
        }
    }
}

/// A target web server answering every request with a small HTML page.
async fn target() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (head, _) = read_request(&mut sock).await;
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                let body = format!("<html>hello {path}</html>");
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    port
}

/// An OpenAI-shaped LLM answering with the given replies in order (the last one repeats).
async fn scripted_llm(replies: Vec<&'static str>, calls: Arc<AtomicUsize>) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            let reply = replies[n.min(replies.len() - 1)];
            tokio::spawn(async move {
                let _ = read_request(&mut sock).await;
                let body = serde_json::to_vec(&json!({
                    "choices": [{ "message": { "role": "assistant", "content": reply } }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 3 }
                }))
                .unwrap();
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });
    port
}

fn ok(r: Result<Value, String>, what: &str) -> Value {
    r.unwrap_or_else(|e| panic!("{what}: {e}"))
}

#[tokio::test]
async fn ai_tools_scope_guard_and_services() {
    let dir = std::env::temp_dir().join(format!("corvid-ai-tools-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = corvid_server::Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        data_path: dir.join("data"),
        require_auth: false,
    };
    let (_ws, _proxy, svc, _api) = corvid_server::prepare(&cfg).await.unwrap();

    let port = target().await;
    svc.save_scope(
        None,
        Scope {
            name: "lab".into(),
            allowlist: vec!["127.0.0.1".into()],
            denylist: vec!["127.0.0.1/admin/*".into()],
        },
    )
    .await
    .unwrap();

    // In scope: sent and stored.
    let raw = format!("GET /ok HTTP/1.1\nHost: 127.0.0.1:{port}\n\n");
    let r = ok(
        call_tool(
            &svc,
            "send_request",
            &json!({ "host": "127.0.0.1", "port": port, "tls": false, "raw": raw }),
        )
        .await,
        "send in scope",
    );
    assert!(r.to_string().contains("hello /ok"), "{r}");

    // Out of scope (other host, or a denied path): refused before any connection.
    let err = call_tool(&svc, "send_request", &json!({ "host": "example.invalid", "port": port, "tls": false, "raw": "GET / HTTP/1.1\nHost: example.invalid\n\n" })).await.unwrap_err();
    assert!(err.starts_with("blocked:"), "{err}");
    let err = call_tool(&svc, "send_request", &json!({ "host": "127.0.0.1", "port": port, "tls": false, "raw": "GET /admin/x HTTP/1.1\nHost: x\n\n" })).await.unwrap_err();
    assert!(err.starts_with("blocked:"), "{err}");

    // An AI-created catch-all scope does not widen the AI's reach.
    let s = ok(
        call_tool(
            &svc,
            "scope_create",
            &json!({ "name": "everything", "allowlist": ["*"] }),
        )
        .await,
        "scope_create",
    );
    assert!(s["name"].as_str().unwrap().starts_with("[AI] "));
    assert!(call_tool(&svc, "send_request", &json!({ "host": "example.invalid", "port": port, "tls": false, "raw": "GET / HTTP/1.1\nHost: x\n\n" })).await.is_err());
    let scopes = ok(
        call_tool(&svc, "scopes_list", &json!({})).await,
        "scopes_list",
    );
    assert_eq!(scopes["scopes"].as_array().unwrap().len(), 2);

    // Automate and replay are guarded too.
    let err = call_tool(&svc, "automate_create", &json!({ "host": "example.invalid", "tls": false, "raw": "GET /?q=§x§ HTTP/1.1\nHost: x\n\n", "payloads": ["a"] })).await.unwrap_err();
    assert!(err.starts_with("blocked:"), "{err}");

    // `localhost` is not in the lab scope; the explicit opt-in lets it through.
    let local = json!({ "host": "localhost", "port": port, "tls": false, "raw": "GET /local HTTP/1.1\nHost: localhost\n\n" });
    assert!(call_tool(&svc, "send_request", &local)
        .await
        .unwrap_err()
        .starts_with("blocked:"));
    let mut ai = svc.ai_config().await.unwrap();
    ai.allow_out_of_scope = true;
    svc.set_ai_config(ai.clone()).await.unwrap();
    let r = ok(
        call_tool(&svc, "send_request", &local).await,
        "send with opt-in",
    );
    assert!(r.to_string().contains("hello /local"), "{r}");
    ai.allow_out_of_scope = false;
    svc.set_ai_config(ai).await.unwrap();

    // List and get what was sent.
    let list = ok(
        call_tool(&svc, "list_requests", &json!({ "limit": 10 })).await,
        "list_requests",
    );
    let text = list.to_string();
    assert!(text.contains("/ok"), "{text}");
    let id = list["requests"]
        .as_array()
        .and_then(|r| r.iter().find(|r| r["path"] == "/ok"))
        .and_then(|r| r["id"].as_i64())
        .unwrap_or_else(|| panic!("no id in {list}"));
    let got = ok(
        call_tool(&svc, "get_request", &json!({ "id": id })).await,
        "get_request",
    );
    assert!(got.to_string().contains("hello /ok"), "{got}");

    // Smoke calls of the read-only newcomers.
    for (name, args) in [
        ("sitemap_tree", json!({})),
        ("replay_sessions_list", json!({})),
        ("tamper_rules_list", json!({})),
        ("workflows_list", json!({})),
        ("ws_streams", json!({})),
        ("oob_interactions", json!({})),
        ("diff_responses", json!({ "a": id, "b": id })),
        (
            "tamper_rule_test",
            json!({ "raw": "GET / HTTP/1.1\nHost: a\n\n", "section": "RequestHeader", "operation": { "Add": { "name": "X-T", "replacer": { "Term": "1" } } } }),
        ),
    ] {
        ok(call_tool(&svc, name, &args).await, name);
    }
    let rule = ok(
        call_tool(&svc, "tamper_rule_create", &json!({ "name": "t", "section": "RequestHeader", "operation": { "Add": { "name": "X-T", "replacer": { "Term": "1" } } } })).await,
        "tamper_rule_create",
    );
    assert!(
        rule.to_string().contains("false"),
        "created disabled: {rule}"
    );

    // HTTPQL suggestion: an invalid first answer is fed back once.
    let calls = Arc::new(AtomicUsize::new(0));
    let llm = scripted_llm(
        vec![
            "req.nope.eq:1",
            "```\nreq.host.cont:\"api\" AND resp.code.gte:400\n```",
        ],
        calls.clone(),
    )
    .await;
    svc.set_ai_config(AiConfig {
        enabled: true,
        provider: "openai".into(),
        base_url: format!("http://127.0.0.1:{llm}"),
        ..Default::default()
    })
    .await
    .unwrap();
    let q = svc.ai_suggest_httpql("API errors").await.unwrap();
    assert_eq!(q, "req.host.cont:\"api\" AND resp.code.gte:400");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let usage = svc.ai_usage().await.unwrap();
    assert_eq!(
        (usage.prompt_tokens, usage.completion_tokens, usage.requests),
        (20, 6, 2)
    );

    // Saved conversations.
    let c = svc.create_ai_conversation("", "agent").await.unwrap();
    svc.append_ai_message(c.id, "user", "hi", None)
        .await
        .unwrap();
    svc.append_ai_message(c.id, "assistant", "hello", Some("[]"))
        .await
        .unwrap();
    assert!(svc
        .append_ai_message(c.id, "wizard", "x", None)
        .await
        .is_err());
    svc.rename_ai_conversation(c.id, "first").await.unwrap();
    let full = svc.ai_conversation(c.id).await.unwrap().unwrap();
    assert_eq!(full.info.title, "first");
    assert_eq!(full.messages.len(), 2);
    assert_eq!(svc.ai_conversations().await.unwrap().len(), 1);
    assert!(svc.delete_ai_conversation(c.id).await.unwrap());
    assert!(svc.ai_conversation(c.id).await.unwrap().is_none());

    let _ = std::fs::remove_dir_all(&dir);
}
