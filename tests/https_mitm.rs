use std::{convert::Infallible, sync::Arc, time::Duration};

use axum::body::Body;
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use rcgen::generate_simple_self_signed;
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
    version::{TLS12, TLS13},
    ClientConfig, RootCertStore, ServerConfig, SupportedProtocolVersion,
};
use sniper::{
    config::AppConfig,
    model::{MessageRecord, TransactionRecord, TransactionSummary},
    proxy::serve_proxy,
    runtime::RuntimeSettingsUpdate,
    state::AppState,
    store::{ListFilters, TransactionStore},
    unread::UnreadReason,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

#[tokio::test]
async fn proxy_mitm_captures_inner_https_requests() {
    let upstream = start_https_upstream().await;

    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!("sniper-test-mitm-{}", uuid::Uuid::new_v4())),
    };
    let state = Arc::new(AppState::new(config).unwrap());

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_state = state.clone();
    let proxy_handle = tokio::spawn(async move {
        serve_proxy(proxy_listener, proxy_state).await.unwrap();
    });

    let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
    let connect_request = format!(
        "CONNECT localhost:{} HTTP/1.1\r\nHost: localhost:{}\r\nConnection: keep-alive\r\n\r\n",
        upstream.port, upstream.port
    );
    stream.write_all(connect_request.as_bytes()).await.unwrap();

    let connect_response = read_headers(&mut stream).await;
    assert!(connect_response.starts_with("HTTP/1.1 200"));

    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(
            state.certificates.root_der_bytes().to_vec(),
        ))
        .unwrap();
    let client_config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(client_config));
    let server_name = ServerName::try_from("localhost").unwrap();
    let mut tls_stream = connector.connect(server_name, stream).await.unwrap();

    let request = format!(
        "GET /secure HTTP/1.1\r\nHost: localhost:{}\r\nConnection: close\r\n\r\n",
        upstream.port
    );
    tls_stream.write_all(request.as_bytes()).await.unwrap();

    let mut response = Vec::new();
    tls_stream.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8_lossy(&response);
    assert!(response.contains("200 OK"));
    assert!(response.contains("secure-world"));

    let session = state.session().await;
    wait_for_record(
        &session.store,
        |record| record.method == "CONNECT",
        "CONNECT tunnel record",
    )
    .await;
    wait_for_record(
        &session.store,
        |record| {
            record.method == "GET"
                && record.host == format!("localhost:{}", upstream.port)
                && record.path == "/secure"
                && record.scheme == "https"
        },
        "inner HTTPS GET record",
    )
    .await;

    proxy_handle.abort();
    upstream.handle.abort();
}

#[tokio::test]
async fn mitm_connect_tls_failure_after_200_records_connect_success_status() {
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!(
            "sniper-test-mitm-post-ok-failure-{}",
            uuid::Uuid::new_v4()
        )),
    };
    let state = Arc::new(AppState::new(config).unwrap());

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_state = state.clone();
    let proxy_handle = tokio::spawn(async move {
        serve_proxy(proxy_listener, proxy_state).await.unwrap();
    });

    let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
    stream
        .write_all(
            b"CONNECT example.test:443 HTTP/1.1\r\nHost: example.test:443\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();

    let connect_response = read_headers(&mut stream).await;
    assert!(connect_response.starts_with("HTTP/1.1 200"));

    // Opens like a TLS handshake record, so it goes to TLS and fails there;
    // plain bytes would be relayed as a TCP connection instead.
    stream
        .write_all(b"\x16\x03\x01\x00\x05not a client hello")
        .await
        .unwrap();
    stream.shutdown().await.unwrap();

    let mut ignored = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(30), stream.read_to_end(&mut ignored)).await;
    let session = state.session().await;
    let record = wait_for_record(
        &session.store,
        |record| record.method == "CONNECT" && record.host == "example.test:443",
        "CONNECT post-200 TLS failure record",
    )
    .await;
    assert_eq!(record.status, Some(200));
    let detail = session.store.get(record.id).await.unwrap();
    assert!(detail.notes.iter().any(|note| {
        note.contains("TLS handshake failed") && note.contains("CONNECT 200 had already been sent")
    }));

    proxy_handle.abort();
}

// A client that looks a name up itself opens the tunnel to the address, and
// `curl --connect-to` opens it to another host. TLS and `Host` then name what it
// asked for: that was refused, and the server heard the wrong name.
#[tokio::test]
async fn a_tunnel_to_another_host_carries_the_name_its_client_asks_for() {
    let upstream = start_https_upstream().await;
    let port = upstream.port;
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!("sniper-test-named-{}", uuid::Uuid::new_v4())),
    };
    let data_dir = config.data_dir.clone();
    let state = Arc::new(AppState::new(config).unwrap());
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_handle = tokio::spawn(serve_proxy(proxy_listener, state.clone()));
    let mut roots = RootCertStore::empty();
    roots
        .add(state.certificates.root_der_bytes().to_vec().into())
        .unwrap();
    let connector = TlsConnector::from(Arc::new(
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ));
    let connect = async |target: &str, port: u16| {
        let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
        let connect = format!("CONNECT {target}:{port} HTTP/1.1\r\nHost: {target}:{port}\r\n\r\n");
        stream.write_all(connect.as_bytes()).await.unwrap();
        assert!(read_headers(&mut stream).await.starts_with("HTTP/1.1 200"));
        stream
    };
    let shop = || ServerName::try_from("shop.example.com").unwrap();
    let open = async |target: &str, port: u16| {
        let stream = connect(target, port).await;
        connector.connect(shop(), stream).await.unwrap()
    };
    let ask = async |target: &str, host: &str, more: &str| {
        let mut stream = open(target, port).await;
        let request = format!("GET /secure HTTP/1.1\r\nHost: {host}:{port}\r\n{more}\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        // A refused upgrade leaves the connection open, so only the head is read.
        read_headers(&mut stream).await.to_ascii_lowercase()
    };
    let close = "Connection: close\r\n";
    let upgrade = "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
        Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
    for target in ["127.0.0.1", "localhost"] {
        for more in [close, upgrade] {
            let answer = ask(target, "shop.example.com", more).await;
            assert!(answer.starts_with("http/1.1 200"), "{target}: {answer}");
            assert!(answer.contains("x-sni: shop.example.com\r\n"), "{answer}");
            let host = format!("x-host: shop.example.com:{port}\r\n");
            assert!(answer.contains(&host), "{answer}");
        }
        // The row says where the request went.
        wait_for_record(
            &state.session().await.store,
            |record| record.method == "GET" && record.host == format!("{target}:{port}"),
            "a request in the tunnel",
        )
        .await;
        // A request may also write its URL in full.
        let mut stream = open(target, port).await;
        let request = format!(
            "GET https://shop.example.com:{port}/secure HTTP/1.1\r\nHost: shop.example.com:{port}\r\n{close}\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let answer = read_headers(&mut stream).await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{target}: {answer}");
        // Another `Host` is sent as it is written, to where the tunnel goes.
        for more in [close, upgrade] {
            let answer = ask(target, "other.example.com", more).await;
            assert!(answer.starts_with("http/1.1 200"), "{target}: {answer}");
            assert!(answer.contains("x-sni: shop.example.com\r\n"), "{answer}");
            let host = format!("x-host: other.example.com:{port}\r\n");
            assert!(answer.contains(&host), "{answer}");
        }
    }

    // Plain HTTP says the name in `Host` alone.
    let plain = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let plain_port = plain.local_addr().unwrap().port();
    let plain_handle = tokio::spawn(async move {
        loop {
            let (mut stream, _) = plain.accept().await.unwrap();
            let head = read_headers(&mut stream).await.to_ascii_lowercase();
            let host = head.lines().find(|line| line.starts_with("host:")).unwrap();
            let answer = format!("HTTP/1.1 200 OK\r\nX-Was-{host}\r\nContent-Length: 0\r\n\r\n");
            stream.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    let ask_plain = async |target: &str, line: &str| {
        let mut stream = connect(target, plain_port).await;
        let request = format!("{line}\r\nHost: shop.example.com:{plain_port}\r\n{close}\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        read_headers(&mut stream).await.to_ascii_lowercase()
    };
    let in_full = format!("GET http://shop.example.com:{plain_port}/ HTTP/1.1");
    for (target, line) in [
        ("127.0.0.1", "GET / HTTP/1.1"),
        ("127.0.0.1", &in_full),
        ("localhost", "GET / HTTP/1.1"),
    ] {
        let answer = ask_plain(target, line).await;
        assert!(answer.starts_with("http/1.1 200"), "{line}: {answer}");
        let host = format!("x-was-host: shop.example.com:{plain_port}\r\n");
        assert!(answer.contains(&host), "{line}: {answer}");
    }

    // A request that names its site in its URL alone still names it.
    let mut stream = connect("127.0.0.1", plain_port).await;
    let request = format!("GET http://shop.example.com:{plain_port}/ HTTP/1.0\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let answer = read_headers(&mut stream).await.to_ascii_lowercase();
    let host = format!("x-was-host: shop.example.com:{plain_port}\r\n");
    assert!(answer.contains(&host), "{answer}");

    // Out of scope holds for the name as well as for the address.
    let runtime = &state.session().await.runtime;
    let update = |passthrough: &[&str], exclude: &[&str]| RuntimeSettingsUpdate {
        passthrough_hosts: Some(passthrough.iter().map(|host| host.to_string()).collect()),
        excluded_scope_patterns: Some(exclude.iter().map(|host| host.to_string()).collect()),
        block_out_of_scope: Some(true),
        ..Default::default()
    };
    runtime
        .update(update(&[], &["shop.example.com"]))
        .await
        .unwrap();
    for more in [close, upgrade] {
        let answer = ask("127.0.0.1", "shop.example.com", more).await;
        assert!(answer.starts_with("http/1.1 403"), "{answer}");
    }
    let answer = ask_plain("127.0.0.1", "GET / HTTP/1.1").await;
    assert!(answer.starts_with("http/1.1 403"), "{answer}");
    // One that is in `Host` alone leads to its site as well.
    runtime
        .update(update(&[], &["other.example.com"]))
        .await
        .unwrap();
    for more in [close, upgrade] {
        let answer = ask("127.0.0.1", "other.example.com", more).await;
        assert!(answer.starts_with("http/1.1 403"), "{answer}");
    }

    // And so does TLS passthrough: the client gets the server's certificate.
    runtime
        .update(update(&["shop.example.com"], &[]))
        .await
        .unwrap();
    let stream = connect("127.0.0.1", port).await;
    let error = connector.connect(shop(), stream).await.unwrap_err();
    assert!(error.to_string().contains("UnknownIssuer"), "{error}");
    let row = wait_for_record(
        &state.session().await.store,
        |record| record.note_count > 0 && record.method == "CONNECT",
        "the tunnel that is passed through",
    )
    .await;
    let row = state.session().await.store.get(row.id).await.unwrap();
    assert!(
        row.notes.iter().any(|note| note.contains("passthrough")),
        "{:?}",
        row.notes
    );

    // One that ends in a reset is still one row, and so is a name that is
    // refused as often as its client tries.
    let connects = async || {
        let session = state.session().await;
        let rows = session.store.list(&ListFilters::default()).await;
        rows.iter().filter(|row| row.method == "CONNECT").count()
    };
    let before = connects().await;
    let reset = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reset_port = reset.local_addr().unwrap().port();
    let reset_handle = tokio::spawn(async move {
        let (mut stream, _) = reset.accept().await.unwrap();
        stream.read_exact(&mut [0; 16]).await.unwrap();
        // Closing with bytes left unread resets the connection.
    });
    let stream = connect("127.0.0.1", reset_port).await;
    connector.connect(shop(), stream).await.unwrap_err();
    reset_handle.await.unwrap();
    runtime
        .update(update(&["shop.example.com"], &["shop.example.com"]))
        .await
        .unwrap();
    for _ in 0..3 {
        let stream = connect("127.0.0.1", port).await;
        connector.connect(shop(), stream).await.unwrap_err();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(connects().await, before + 2);

    proxy_handle.abort();
    plain_handle.abort();
    upstream.handle.abort();
    let _ = std::fs::remove_dir_all(data_dir);
}

/// A server that is not one of HTTP: it greets, and gives back what it hears.
async fn start_echo_over_tls(greeting: &'static [u8], alpn: &[&str]) -> HttpsUpstream {
    let mut config = localhost_tls();
    config.alpn_protocols = alpn.iter().map(|name| name.as_bytes().to_vec()).collect();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let mut tls = acceptor.accept(stream).await.unwrap();
                tls.write_all(greeting).await.unwrap();
                let (mut read, mut write) = tokio::io::split(tls);
                let _ = tokio::io::copy(&mut read, &mut write).await;
            });
        }
    });
    HttpsUpstream { handle, port }
}

// A phone's push connection speaks its own protocol inside TLS. It was read as
// HTTP, answered with a 400 and closed, every ten minutes.
#[tokio::test]
async fn tls_that_carries_no_http_is_relayed_to_its_server() {
    let data_dir = std::env::temp_dir().join(format!("sniper-mitm-other-{}", uuid::Uuid::new_v4()));
    let state = Arc::new(
        AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap(),
    );
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy = tokio::spawn(serve_proxy(proxy_listener, state.clone()));
    let session = state.session().await;

    for (what, greeting, alpn, words) in [
        ("push", &b""[..], &[][..], &b"&\x02\x09\x0a\x05hello"[..]),
        ("words in lines", b"", &[], b"LOGIN alice\r\n"),
        ("the server first", b"* OK ready\r\n", &[], b"a1 NOOP\r\n"),
        ("a name of its own", b"", &["mqtt"], b"\x10\x0c\x00\x04MQTT"),
    ] {
        let upstream = start_echo_over_tls(greeting, alpn).await;
        let target = format!("localhost:{}", upstream.port);
        let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
        let connect = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
        stream.write_all(connect.as_bytes()).await.unwrap();
        assert!(read_headers(&mut stream).await.starts_with("HTTP/1.1 200"));
        let mut roots = RootCertStore::empty();
        roots
            .add(state.certificates.root_der_bytes().to_vec().into())
            .unwrap();
        let mut config =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth();
        config.alpn_protocols = alpn.iter().map(|name| name.as_bytes().to_vec()).collect();
        let mut tls = TlsConnector::from(Arc::new(config))
            .connect(ServerName::try_from("localhost").unwrap(), stream)
            .await
            .unwrap_or_else(|error| panic!("{what}: {error}"));
        assert_eq!(
            tls.get_ref().1.alpn_protocol(),
            alpn.first().map(|name| name.as_bytes()),
            "{what}"
        );
        for (say, hear) in [(&b""[..], greeting), (words, words)] {
            tls.write_all(say).await.unwrap();
            let mut heard = vec![0; hear.len()];
            tokio::time::timeout(Duration::from_secs(30), tls.read_exact(&mut heard))
                .await
                .unwrap_or_else(|_| panic!("{what}: nothing came"))
                .unwrap_or_else(|error| panic!("{what}: {error}"));
            assert_eq!(heard, hear, "{what}");
        }

        let relayed = session.tcp_capture.summaries().await;
        let relayed = relayed
            .iter()
            .find(|record| record.target == target)
            .unwrap_or_else(|| panic!("{what}: not in TCP history"));
        assert!(relayed.client_tls && relayed.server_tls, "{what}");
        drop(tls);
        upstream.handle.abort();
    }
    assert!(session
        .event_log
        .list(None)
        .await
        .iter()
        .all(|entry| entry.title != "Request not read"));
    proxy.abort();
    let _ = std::fs::remove_dir_all(data_dir);
}

async fn wait_for_record(
    store: &TransactionStore,
    predicate: impl Fn(&TransactionSummary) -> bool,
    description: &str,
) -> TransactionSummary {
    // Socket completion can precede the journal acknowledgement that publishes
    // a record. Wait for the observable record instead of assuming disk timing.
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let records = store.list(&ListFilters::default()).await;
            if let Some(record) = records.into_iter().find(&predicate) {
                return record;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {description}"))
}

#[tokio::test]
async fn record_wait_observes_publication_after_the_old_fixed_delay() {
    let store = TransactionStore::new();
    let record = TransactionRecord::tunnel(
        chrono::Utc::now(),
        "example.test:443".to_string(),
        Some(200),
        0,
        MessageRecord::from_headers_and_body(&http::HeaderMap::new(), &[], 4096),
        Vec::new(),
    );
    let record_id = record.id;
    let waiting = wait_for_record(
        &store,
        |record| record.id == record_id,
        "delayed fixture record",
    );
    tokio::pin!(waiting);

    // Withhold publication beyond the old 150 ms wait without depending on
    // thread or filesystem scheduling to reproduce the race.
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut waiting)
            .await
            .is_err()
    );
    store.insert(record).await;
    assert_eq!(waiting.await.id, record_id);
}

struct HttpsUpstream {
    handle: tokio::task::JoinHandle<()>,
    port: u16,
}

fn localhost_tls() -> ServerConfig {
    let certificate = generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let cert_der = certificate.cert.der().to_vec();
    let key_der = certificate.key_pair.serialize_der();
    ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert_der)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der)),
        )
        .unwrap()
}

async fn start_https_upstream() -> HttpsUpstream {
    let acceptor = TlsAcceptor::from(Arc::new(localhost_tls()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let handle = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();

            tokio::spawn(async move {
                let tls_stream = acceptor.accept(stream).await.unwrap();
                let sni = tls_stream.get_ref().1.server_name().unwrap_or("none");
                let sni = sni.to_string();
                let io = TokioIo::new(tls_stream);
                let service = service_fn(|request: Request<Incoming>| async {
                    let path = request.uri().path().to_string();
                    let host = request.headers()["host"].clone();
                    let body = request.into_body().collect().await.unwrap().to_bytes();
                    let payload = if path == "/secure" && body.is_empty() {
                        "{\"message\":\"secure-world\"}"
                    } else {
                        "{\"message\":\"unexpected\"}"
                    };

                    let response = Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .header("x-sni", &sni)
                        .header("x-host", host)
                        .body(Body::from(payload))
                        .unwrap();
                    Ok::<_, Infallible>(response)
                });

                http1::Builder::new()
                    .serve_connection(io, service)
                    .await
                    .unwrap();
            });
        }
    });

    HttpsUpstream { handle, port }
}

async fn read_headers(stream: &mut (impl AsyncReadExt + Unpin)) -> String {
    let mut response = Vec::new();
    let mut chunk = [0_u8; 1024];

    loop {
        let read = stream.read(&mut chunk).await.unwrap();
        assert!(read > 0, "stream closed before headers completed");
        response.extend_from_slice(&chunk[..read]);

        if response.windows(4).any(|window| window == b"\r\n\r\n") {
            return String::from_utf8(response).unwrap();
        }
    }
}

/// A client that takes Sniper's certificate, or one that knows no CA at all.
fn tls_client(ca: Option<&AppState>, version: &'static SupportedProtocolVersion) -> ClientConfig {
    let mut roots = RootCertStore::empty();
    if let Some(state) = ca {
        roots
            .add(state.certificates.root_der_bytes().to_vec().into())
            .unwrap();
    }
    ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[version])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

// An app that refuses the certificate left the same row as one that hangs up,
// and one that looks at its pins only once TLS is up left the row of a tunnel
// that was read. No request came of any, and no screen named their hosts.
#[tokio::test]
async fn the_hosts_that_were_not_read_are_told_with_why() {
    let upstream = start_https_upstream().await;
    let data_dir =
        std::env::temp_dir().join(format!("sniper-mitm-unread-{}", uuid::Uuid::new_v4()));
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: data_dir.clone(),
    };
    let state = Arc::new(AppState::new(config.clone()).unwrap());
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy = tokio::spawn(serve_proxy(proxy_listener, state.clone()));
    let session = state.session().await;
    let connect = async |target: &str| {
        let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
        let connect = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
        stream.write_all(connect.as_bytes()).await.unwrap();
        assert!(read_headers(&mut stream).await.starts_with("HTTP/1.1 200"));
        stream
    };
    let name = |host: &str| ServerName::try_from(host.to_string()).unwrap();
    // What the list says of a host, once it says `connections` of it.
    let told = async |host: &str, connections: usize| {
        for _ in 0..3_000 {
            let list = session.store.unread_hosts(&[]).await.hosts;
            let found = list.into_iter().find(|row| row.host == host);
            if found.as_ref().map_or(0, |row| row.connections) == connections {
                return found.map(|row| row.reason);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let list = session.store.unread_hosts(&[]).await;
        panic!("{host} is not told {connections} times: {list:?}");
    };
    let refuse = async |host: &str, target: &str, version| {
        let stream = connect(target).await;
        let error = TlsConnector::from(Arc::new(tls_client(None, version)))
            .connect(name(host), stream)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("UnknownIssuer"), "{error}");
    };
    let hello = |host: &str| {
        let config = Arc::new(tls_client(None, &TLS13));
        let mut client = rustls::ClientConnection::new(config, name(host)).unwrap();
        let mut bytes = Vec::new();
        client.write_tls(&mut bytes).unwrap();
        bytes
    };
    let trust = async |target: &str, host: &str| {
        let mut config = tls_client(Some(&state), &TLS13);
        config.alpn_protocols = vec!["h2".into(), "http/1.1".into()];
        TlsConnector::from(Arc::new(config))
            .connect(name(host), connect(target).await)
            .await
            .unwrap()
    };

    let refused = Some(UnreadReason::CertificateRefused);
    refuse("new.example.com", "new.example.com:443", &TLS13).await;
    refuse("old.example.com", "old.example.com:443", &TLS12).await;
    assert_eq!(told("new.example.com", 1).await, refused);
    assert_eq!(told("old.example.com", 1).await, refused);
    // A client that looks names up itself: the name says more than its address.
    refuse("phone.example.com", "192.0.2.10:8443", &TLS13).await;
    assert_eq!(told("phone.example.com:8443", 1).await, refused);

    drop(connect("closes.example.com:443").await);
    assert_eq!(
        told("closes.example.com", 1).await,
        Some(UnreadReason::Closed)
    );
    // Hangs up when it has seen the certificate, without an alert.
    let mut stream = connect("leaves.example.com:443").await;
    stream
        .write_all(&hello("leaves.example.com"))
        .await
        .unwrap();
    assert!(stream.read(&mut [0; 1024]).await.unwrap() > 0);
    drop(stream);
    assert_eq!(
        told("leaves.example.com", 1).await,
        Some(UnreadReason::Closed)
    );
    let mut stream = connect("garbled.example.com:443").await;
    stream
        .write_all(b"\x16\x03\x01\x00\x05not a client hello")
        .await
        .unwrap();
    assert_eq!(
        told("garbled.example.com", 1).await,
        Some(UnreadReason::HandshakeFailed)
    );
    drop(stream);

    // TLS is up, the pins do not match, and the app hangs up.
    let pins = "pins.example.com";
    let mut stream = trust("pins.example.com:443", pins).await;
    stream.shutdown().await.unwrap();
    assert_eq!(told(pins, 1).await, Some(UnreadReason::NoRequest));
    drop(trust("pins.example.com:443", pins).await);
    assert_eq!(told(pins, 2).await, Some(UnreadReason::NoRequest));

    // What a browser reads and what is passed through is not one of them.
    let target = format!("localhost:{}", upstream.port);
    refuse("localhost", &target, &TLS13).await;
    refuse("localhost", &target, &TLS13).await;
    assert_eq!(told(&target, 2).await, refused);
    let mut stream = trust(&target, "localhost").await;
    let request = format!("GET /secure HTTP/1.1\r\nHost: {target}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    assert!(read_headers(&mut stream).await.starts_with("HTTP/1.1 200"));
    assert_eq!(told(&target, 0).await, None);
    let rows = async || {
        let rows = session.store.list(&ListFilters::default()).await;
        rows.iter().filter(|row| row.host == target).count()
    };
    let before = rows().await;
    drop(connect(&target).await);
    drop(trust(&target, "localhost").await);
    while rows().await < before + 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(told(&target, 0).await, None);
    refuse("localhost", &target, &TLS13).await;
    assert_eq!(told(&target, 1).await, refused);
    let passed = ["*.example.com".to_string()];
    let left = session.store.unread_hosts(&passed).await.hosts;
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].host, target);

    // The words of the row are Sniper's own.
    let rows = session.store.list(&ListFilters::default()).await;
    let row = rows.iter().find(|row| row.host == "new.example.com:443");
    let row = session.store.get(row.unwrap().id).await.unwrap();
    assert_eq!(
        row.notes,
        [
            "HTTPS MITM failed: TLS handshake failed for new.example.com: the client refused \
          Sniper's certificate; CONNECT 200 had already been sent to the client"
        ]
    );

    // The rows are on disk, and so is what the list is made of.
    let before = serde_json::to_value(session.store.unread_hosts(&[]).await).unwrap();
    assert_eq!(before["hosts"].as_array().unwrap().len(), 8, "{before}");
    proxy.abort();
    let _ = proxy.await;
    let id = session.id();
    drop(session);
    drop(state);
    let reopened = AppState::new(config).unwrap();
    let session = reopened.session().await;
    assert_eq!(session.id(), id);
    let after = serde_json::to_value(session.store.unread_hosts(&[]).await).unwrap();
    assert_eq!(after, before);
    upstream.handle.abort();
    let _ = std::fs::remove_dir_all(data_dir);
}
