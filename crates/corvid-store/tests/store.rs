use chrono::Utc;
use corvid_core::{NewRequest, NewResponse, Source};
use corvid_store::{NewStream, NewStreamMessage, Page, PageArgs, RequestRow, Workspace};

fn req(method: &str, host: &str, path: &str) -> NewRequest {
    NewRequest {
        host: host.into(),
        port: 443,
        is_tls: true,
        method: method.into(),
        path: path.into(),
        query: String::new(),
        raw: format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").into_bytes(),
        source: Source::Intercept,
        alteration: Default::default(),
        created_at: Utc::now(),
    }
}

fn resp(code: u16, body: &str) -> NewResponse {
    NewResponse {
        status_code: code,
        raw: format!("HTTP/1.1 {code} X\r\n\r\n{body}").into_bytes(),
        roundtrip_ms: 12,
        alteration: Default::default(),
        created_at: Utc::now(),
    }
}

fn ids(page: &Page<RequestRow>) -> Vec<i64> {
    page.items.iter().map(|(_, r)| r.id).collect()
}

#[tokio::test]
async fn insert_filter_paginate() {
    let dir = std::env::temp_dir().join(format!("corvid-store-test-{}", uuid::Uuid::new_v4()));
    let ws = Workspace::open(&dir).await.unwrap();
    let p = ws.restore_or_default().await.unwrap();

    let a = p
        .insert_request(&req("GET", "example.com", "/app.js"))
        .await
        .unwrap();
    p.insert_response(a, &resp(200, "hello SECRET"))
        .await
        .unwrap();
    let b = p
        .insert_request(&req("POST", "api.example.com", "/api/login"))
        .await
        .unwrap();
    p.insert_response(b, &resp(403, "denied")).await.unwrap();
    p.insert_request(&req("GET", "other.net", "/"))
        .await
        .unwrap(); // no response

    let none = |_: &str| None;
    let q = |f: &str| PageArgs {
        filter: Some(f.into()),
        ..Default::default()
    };
    let cases: &[(&str, &[i64])] = &[
        (r#"req.method.eq:"GET""#, &[1, 3]),
        (r#"req.method.eq:"get""#, &[]),
        (r#"req.method.cont:"ge""#, &[1, 3]),
        ("resp.code.gt:399", &[2]),
        ("resp.code.ne:200", &[2, 3]),
        (r#""secret""#, &[1]),
        (r#"resp.raw.regex:"SEC.ET""#, &[1]),
        (r#"req.ext.eq:".js" OR req.host.like:"API%""#, &[1, 2]),
        (r#"req.created_at.gt:"2000-01-01""#, &[1, 2, 3]),
        ("req.tls.eq:true AND row.id.gte:2", &[2, 3]),
    ];
    for (f, want) in cases {
        assert_eq!(ids(&p.requests(&q(f), &none).await.unwrap()), *want, "{f}");
    }
    assert!(p
        .requests(&q(r#"req.method.foo:"x""#), &none)
        .await
        .is_err());

    let first = p
        .requests(
            &PageArgs {
                first: Some(2),
                ..Default::default()
            },
            &none,
        )
        .await
        .unwrap();
    assert_eq!(first.count, 3);
    assert!(first.has_next_page);
    let next = p
        .requests(
            &PageArgs {
                first: Some(2),
                after: first.end_cursor(),
                ..Default::default()
            },
            &none,
        )
        .await
        .unwrap();
    assert_eq!(ids(&next), vec![3]);
    assert!(!next.has_next_page && next.has_previous_page);
    let last = p
        .requests(
            &PageArgs {
                last: Some(2),
                ..Default::default()
            },
            &none,
        )
        .await
        .unwrap();
    assert_eq!(ids(&last), vec![2, 3]);

    let r = p.request(1).await.unwrap().unwrap();
    assert_eq!(r.file_extension, ".js");
    assert_eq!(r.response.as_ref().unwrap().status_code, 200);
    assert!(String::from_utf8(p.raw(r.raw_id).await.unwrap())
        .unwrap()
        .starts_with("GET /app.js"));

    // reopening restores the selected project
    drop(p);
    let ws2 = Workspace::open(&dir).await.unwrap();
    assert_eq!(
        ws2.restore_or_default()
            .await
            .unwrap()
            .request(2)
            .await
            .unwrap()
            .unwrap()
            .method,
        "POST"
    );

    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn ws_streams_and_messages() {
    let dir = std::env::temp_dir().join(format!("corvid-store-ws-test-{}", uuid::Uuid::new_v4()));
    let ws = Workspace::open(&dir).await.unwrap();
    let p = ws.restore_or_default().await.unwrap();

    let now = corvid_httpql::sql::format_date(&Utc::now());
    let sid = p
        .insert_stream(&NewStream {
            host: "echo.example".into(),
            port: 443,
            is_tls: true,
            path: "/chat".into(),
            source: "INTERCEPT".into(),
            request_id: None,
            created_at: now.clone(),
        })
        .await
        .unwrap();

    let msg = |dir: &str, text: &str| NewStreamMessage {
        stream_id: sid,
        direction: dir.into(),
        format: "TEXT".into(),
        raw: text.as_bytes().to_vec(),
        edited: false,
        created_at: now.clone(),
    };
    p.insert_stream_message(&msg("CLIENT_TO_SERVER", "hello"))
        .await
        .unwrap();
    p.insert_stream_message(&msg("SERVER_TO_CLIENT", "echo:hello"))
        .await
        .unwrap();
    p.insert_stream_message(&msg("CLIENT_TO_SERVER", "world"))
        .await
        .unwrap();

    // The stream is listed with its metadata.
    let streams = p.streams(&PageArgs::default()).await.unwrap();
    assert_eq!(streams.count, 1);
    let (_, s) = &streams.items[0];
    assert_eq!(s.host, "echo.example");
    assert_eq!(s.path, "/chat");
    assert!(s.is_tls);
    assert_eq!(s.protocol, "WS");
    assert!(s.closed_at.is_none());

    // Messages come back in order with payloads and lengths intact.
    let msgs = p.stream_messages(sid, &PageArgs::default()).await.unwrap();
    assert_eq!(msgs.count, 3);
    let mut texts: Vec<String> = Vec::new();
    for (_, m) in &msgs.items {
        texts.push(String::from_utf8(p.raw(m.raw_id).await.unwrap()).unwrap());
    }
    assert_eq!(texts, vec!["hello", "echo:hello", "world"]);
    assert_eq!(msgs.items[0].1.direction, "CLIENT_TO_SERVER");
    assert_eq!(msgs.items[1].1.direction, "SERVER_TO_CLIENT");
    assert_eq!(msgs.items[0].1.length, 5);

    // Messages-with-payloads JOIN returns rows and payloads together, in order.
    let withp = p.stream_messages_with_payloads(sid, 100).await.unwrap();
    assert_eq!(withp.len(), 3);
    assert_eq!(withp[0].1, b"hello");
    assert_eq!(withp[1].1, b"echo:hello");
    assert_eq!(withp[0].0.direction, "CLIENT_TO_SERVER");

    // Pagination: first 2, then the rest.
    let first = p
        .stream_messages(
            sid,
            &PageArgs {
                first: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    assert!(first.has_next_page);
    let next = p
        .stream_messages(
            sid,
            &PageArgs {
                first: Some(2),
                after: first.end_cursor(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(next.items.len(), 1);
    assert!(!next.has_next_page);

    // Closing stamps closed_at.
    p.close_stream(sid, &now).await.unwrap();
    assert!(p.stream(sid).await.unwrap().unwrap().closed_at.is_some());

    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn hosted_files_crud() {
    let dir =
        std::env::temp_dir().join(format!("corvid-store-files-test-{}", uuid::Uuid::new_v4()));
    let ws = Workspace::open(&dir).await.unwrap();
    let p = ws.restore_or_default().await.unwrap();
    let now = corvid_httpql::sql::format_date(&Utc::now());

    let f = p
        .upsert_hosted_file("payload.js", b"alert(1)", &now)
        .await
        .unwrap();
    assert_eq!(f.name, "payload.js");
    assert_eq!(f.size, 8);
    assert_eq!(f.status, "READY");

    // Content round-trips via the blob store.
    assert_eq!(p.raw(f.content_id).await.unwrap(), b"alert(1)");

    // Upsert on the same name replaces content, keeps one row.
    let f2 = p
        .upsert_hosted_file("payload.js", b"alert(2);//longer", &now)
        .await
        .unwrap();
    assert_eq!(f2.id, f.id);
    assert_eq!(p.raw(f2.content_id).await.unwrap(), b"alert(2);//longer");
    assert_eq!(p.hosted_files().await.unwrap().len(), 1);

    // Lookup by name, rename, delete.
    assert!(p.hosted_file_by_name("payload.js").await.unwrap().is_some());
    let renamed = p
        .rename_hosted_file(f.id, "x.js", &now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(renamed.name, "x.js");
    assert!(p.hosted_file_by_name("payload.js").await.unwrap().is_none());
    assert!(p.delete_hosted_file(f.id).await.unwrap());
    assert!(p.hosted_files().await.unwrap().is_empty());

    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn plugin_packages_crud() {
    use corvid_store::{NewPlugin, NewPluginPackage};
    let dir = std::env::temp_dir().join(format!("corvid-store-test-{}", uuid::Uuid::new_v4()));
    let ws = Workspace::open(&dir).await.unwrap();

    let pkg = NewPluginPackage {
        manifest_id: "com.example.demo".into(),
        name: Some("Demo".into()),
        description: Some("A demo package".into()),
        version: "1.2.3".into(),
        author_name: Some("Jane".into()),
        author_email: Some("jane@example.com".into()),
        author_url: None,
        sponsor_url: Some("https://example.com/sponsor".into()),
        origin: "FILE".into(),
        plugins: vec![
            NewPlugin {
                manifest_id: "backend".into(),
                name: Some("Backend".into()),
                kind: "backend".into(),
                runtime: Some("JAVASCRIPT".into()),
                entrypoint: None,
                style: None,
                assets: None,
                backend_ref: None,
            },
            NewPlugin {
                manifest_id: "frontend".into(),
                name: Some("Frontend".into()),
                kind: "frontend".into(),
                runtime: None,
                entrypoint: Some("index.js".into()),
                style: Some("style.css".into()),
                assets: Some("assets".into()),
                backend_ref: Some("backend".into()),
            },
        ],
    };
    let installed = ws.install_plugin_package(&pkg).await.unwrap();
    assert_eq!(installed.name.as_deref(), Some("Demo"));
    assert_eq!(installed.version, "1.2.3");

    // Duplicate manifest id is rejected.
    assert!(ws.install_plugin_package(&pkg).await.is_err());

    let all = ws.plugin_packages().await.unwrap();
    assert_eq!(all.len(), 1);

    let plugins = ws.package_plugins(installed.id).await.unwrap();
    assert_eq!(plugins.len(), 2);
    let backend = plugins.iter().find(|p| p.kind == "backend").unwrap();
    assert!(backend.enabled && !backend.running); // enabled, not yet started

    // Toggling a backend plugin flips running too.
    let b = ws
        .set_plugin_enabled(backend.id, true)
        .await
        .unwrap()
        .unwrap();
    assert!(b.enabled && b.running);
    let b = ws
        .set_plugin_enabled(backend.id, false)
        .await
        .unwrap()
        .unwrap();
    assert!(!b.enabled && !b.running);

    // Uninstalling cascades to the plugins.
    assert!(ws.delete_plugin_package(installed.id).await.unwrap());
    assert!(ws.plugin_packages().await.unwrap().is_empty());
    assert!(ws.package_plugins(installed.id).await.unwrap().is_empty());

    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn upstream_proxies_crud() {
    use corvid_store::NewUpstreamProxy;
    let dir = std::env::temp_dir().join(format!("corvid-store-test-{}", uuid::Uuid::new_v4()));
    let ws = Workspace::open(&dir).await.unwrap();

    let mk = |host: &str| NewUpstreamProxy {
        kind: "http".into(),
        enabled: true,
        host: host.into(),
        port: 8080,
        is_tls: false,
        sni: None,
        include_dns: false,
        auth_user: Some("u".into()),
        auth_pass: Some("p".into()),
        allowlist: "[]".into(),
        denylist: "[]".into(),
    };
    let a = ws.create_upstream_proxy(&mk("a.proxy")).await.unwrap();
    let b = ws.create_upstream_proxy(&mk("b.proxy")).await.unwrap();
    assert!(b.rank > a.rank, "second proxy ranks after the first");

    let all = ws.upstream_proxies().await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].host, "a.proxy"); // ordered by rank

    let toggled = ws
        .set_upstream_proxy_enabled(a.id, false)
        .await
        .unwrap()
        .unwrap();
    assert!(!toggled.enabled);

    assert!(ws.delete_upstream_proxy(a.id).await.unwrap());
    assert_eq!(ws.upstream_proxies().await.unwrap().len(), 1);

    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn request_stats_aggregates() {
    let dir = std::env::temp_dir().join(format!("corvid-store-test-{}", uuid::Uuid::new_v4()));
    let ws = Workspace::open(&dir).await.unwrap();
    let p = ws.restore_or_default().await.unwrap();

    let a = p
        .insert_request(&req("GET", "api.example.com", "/a"))
        .await
        .unwrap();
    p.insert_response(a, &resp(200, "ok")).await.unwrap();
    let b = p
        .insert_request(&req("POST", "api.example.com", "/b"))
        .await
        .unwrap();
    p.insert_response(b, &resp(404, "no")).await.unwrap();
    p.insert_request(&req("GET", "other.net", "/c"))
        .await
        .unwrap(); // no response

    let s = p.request_stats().await.unwrap();
    assert_eq!(s.total, 3);
    assert_eq!(s.with_response, 2);
    assert_eq!(s.tls, 3); // req() builds tls requests
    assert_eq!(s.plaintext, 0);
    // status classes: one 2xx, one 4xx, one "none"
    assert_eq!(
        s.status_classes
            .iter()
            .find(|(l, _)| l == "2xx")
            .map(|(_, n)| *n),
        Some(1)
    );
    assert_eq!(
        s.status_classes
            .iter()
            .find(|(l, _)| l == "4xx")
            .map(|(_, n)| *n),
        Some(1)
    );
    assert_eq!(
        s.status_classes
            .iter()
            .find(|(l, _)| l == "none")
            .map(|(_, n)| *n),
        Some(1)
    );
    // methods: GET x2, POST x1 (GET first)
    assert_eq!(
        s.methods.first().map(|(m, n)| (m.as_str(), *n)),
        Some(("GET", 2))
    );
    // top hosts: api.example.com (2) before other.net (1)
    assert_eq!(
        s.top_hosts.first().map(|(h, n)| (h.as_str(), *n)),
        Some(("api.example.com", 2))
    );
    assert_eq!(s.sources.iter().map(|(_, n)| *n).sum::<i64>(), 3);
    assert_eq!(s.slowest.len(), 2);
    assert!(s.request_bytes > 0 && s.response_bytes > 0);
    assert_eq!(s.timeline.iter().sum::<u32>(), 3);
    assert_eq!(s.top_paths.len(), 3);

    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn findings_list_with_and_without_reporter() {
    let dir = std::env::temp_dir().join(format!(
        "corvid-store-findings-test-{}",
        uuid::Uuid::new_v4()
    ));
    let ws = Workspace::open(&dir).await.unwrap();
    let p = ws.restore_or_default().await.unwrap();
    let r = p
        .insert_request(&req("GET", "example.com", "/"))
        .await
        .unwrap();
    for (title, reporter) in [("a", "wf"), ("b", "scanner"), ("c", "wf")] {
        let f = corvid_store::NewFinding {
            request_id: r,
            title: title.into(),
            description: None,
            reporter: reporter.into(),
            dedupe_key: None,
        };
        p.insert_finding(&f).await.unwrap().unwrap();
    }
    let all = p
        .findings(&corvid_store::FindingArgs {
            first: Some(10),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!((all.count, all.items.len()), (3, 3));
    let wf = p
        .findings(&corvid_store::FindingArgs {
            first: Some(10),
            reporter: Some("wf".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!((wf.count, wf.items.len()), (2, 2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sitemap_paths_groups_and_takes_latest_status() {
    let dir = std::env::temp_dir().join(format!("corvid-store-test-{}", uuid::Uuid::new_v4()));
    let ws = Workspace::open(&dir).await.unwrap();
    let p = ws.restore_or_default().await.unwrap();

    let a = p.insert_request(&req("GET", "h.test", "/a")).await.unwrap();
    p.insert_response(a, &resp(500, "")).await.unwrap();
    let b = p.insert_request(&req("GET", "h.test", "/a")).await.unwrap();
    p.insert_response(b, &resp(200, "")).await.unwrap();
    p.insert_request(&req("POST", "h.test", "/b"))
        .await
        .unwrap(); // no response
    p.insert_request(&req("GET", "other.test", "/c"))
        .await
        .unwrap();

    let paths = p.sitemap_paths("h.test", 443, true).await.unwrap();
    let got: Vec<_> = paths
        .iter()
        .map(|s| (s.path.as_str(), s.method.as_str(), s.count, s.status))
        .collect();
    assert_eq!(
        got,
        vec![("/a", "GET", 2, Some(200)), ("/b", "POST", 1, None)]
    );
    assert_eq!(paths[0].latest_id, b);
    let _ = std::fs::remove_dir_all(&dir);
}
