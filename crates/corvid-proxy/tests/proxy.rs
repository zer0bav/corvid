//! End-to-end: client → proxy → local upstream (plain and TLS), checking stored history.

use std::sync::Arc;

use corvid_proxy::h1::Conn;
use corvid_proxy::{CertificateAuthority, Proxy};
use corvid_store::{PageArgs, Workspace};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Upstream that answers every request with its own request line in the body.
async fn upstream_loop<S: AsyncRead + AsyncWrite + Unpin>(io: S) {
    let mut conn = Conn::new(io);
    while let Ok(Some(req)) = conn.read_request().await {
        let body = format!(
            "{} {} body={}",
            req.method,
            req.target,
            String::from_utf8_lossy(req.body())
        );
        let resp = if req.target == "/chunked" {
            format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                body.len()
            )
        } else {
            format!(
                "HTTP/1.1 201 Created\r\nX-Up: yes\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
        };
        if conn.write_all(resp.as_bytes()).await.is_err() {
            break;
        }
    }
}

async fn plain_upstream() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            tokio::spawn(upstream_loop(s));
        }
    });
    port
}

async fn tls_upstream() -> u16 {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(cert.signing_key.serialize_der().into());
    let cfg = rustls::ServerConfig::builder_with_provider(corvid_proxy::crypto_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.der().clone()], key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(tls) = acceptor.accept(s).await {
                    upstream_loop(tls).await;
                }
            });
        }
    });
    port
}

async fn start_proxy(dir: &std::path::Path) -> (Arc<Proxy>, u16) {
    let ws = Arc::new(Workspace::open(dir).await.unwrap());
    ws.restore_or_default().await.unwrap();
    let ca = Arc::new(CertificateAuthority::load_or_create(&dir.join("ca")).unwrap());
    let proxy = Proxy::new(ws, ca);
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(proxy.clone().serve(l, None));
    (proxy, port)
}

#[tokio::test]
async fn plain_and_tls_through_proxy() {
    let dir = std::env::temp_dir().join(format!("corvid-proxy-test-{}", uuid_like()));
    let (proxy, pport) = start_proxy(&dir).await;
    let up = plain_upstream().await;
    let tls_up = tls_upstream().await;

    // 1. Plain HTTP, absolute form, two requests on one keep-alive connection.
    let mut c = Conn::new(TcpStream::connect(("127.0.0.1", pport)).await.unwrap());
    c.write_all(
        format!("GET http://127.0.0.1:{up}/a?x=1 HTTP/1.1\r\nhost: 127.0.0.1:{up}\r\n\r\n")
            .as_bytes(),
    )
    .await
    .unwrap();
    let r = c.read_response("GET").await.unwrap();
    assert_eq!(r.status, 201);
    assert!(r.raw.ends_with(b"GET /a?x=1 body="));
    c.write_all(
        format!(
            "POST http://127.0.0.1:{up}/chunked HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\nhi"
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let r = c.read_response("POST").await.unwrap();
    assert_eq!(r.status, 200);
    assert!(String::from_utf8_lossy(&r.raw).contains("POST /chunked body=hi"));

    // 2. HTTPS via CONNECT + MITM, client trusts only our CA.
    let mut tcp = TcpStream::connect(("127.0.0.1", pport)).await.unwrap();
    tcp.write_all(
        format!("CONNECT localhost:{tls_up} HTTP/1.1\r\nHost: localhost:{tls_up}\r\n\r\n")
            .as_bytes(),
    )
    .await
    .unwrap();
    let mut buf = [0u8; 39];
    tcp.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"HTTP/1.1 200 Connection Established\r\n\r\n");
    let mut roots = rustls::RootCertStore::empty();
    roots.add(proxy.ca.cert_der().to_vec().into()).unwrap();
    let ccfg = rustls::ClientConfig::builder_with_provider(corvid_proxy::crypto_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let tls = tokio_rustls::TlsConnector::from(Arc::new(ccfg))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .expect("client must trust the minted leaf");
    let mut c = Conn::new(tls);
    c.write_all(b"GET /secure HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let r = c.read_response("GET").await.unwrap();
    assert_eq!(r.status, 201);
    assert!(r.raw.ends_with(b"GET /secure body="));

    // 3. Non-proxy request without an API handler → 404.
    let mut c = Conn::new(TcpStream::connect(("127.0.0.1", pport)).await.unwrap());
    c.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    assert_eq!(c.read_response("GET").await.unwrap().status, 404);

    // History
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let p = proxy.workspace.current().await.unwrap();
    let page = p.requests(&PageArgs::default(), &|_| None).await.unwrap();
    let rows: Vec<_> = page.items.iter().map(|(_, r)| r).collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        (
            rows[0].method.as_str(),
            rows[0].path.as_str(),
            rows[0].query.as_str(),
            rows[0].is_tls
        ),
        ("GET", "/a", "x=1", false)
    );
    assert!(String::from_utf8(p.raw(rows[0].raw_id).await.unwrap())
        .unwrap()
        .starts_with("GET /a?x=1 HTTP/1.1\r\nhost: "));
    assert_eq!(rows[1].response.as_ref().unwrap().status_code, 200);
    assert_eq!(
        (rows[2].host.as_str(), rows[2].is_tls, rows[2].port),
        ("localhost", true, tls_up as i64)
    );
    assert_eq!(rows[2].response.as_ref().unwrap().status_code, 201);

    std::fs::remove_dir_all(dir).ok();
}

fn uuid_like() -> String {
    format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}
