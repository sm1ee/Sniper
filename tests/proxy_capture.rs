use std::{sync::Arc, time::Duration};

use axum::{routing::get, Router};
use sniper::{
    config::AppConfig,
    intercept::{InterceptRule, InterceptScope},
    proxy::{flush_pending_session_persists, serve_proxy},
    runtime::RuntimeSettingsUpdate,
    state::AppState,
    store::ListFilters,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

#[tokio::test]
async fn proxy_captures_basic_http_exchange() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    let upstream_app = Router::new().route("/hello", get(|| async { "world" }));
    let upstream_handle = tokio::spawn(async move {
        axum::serve(upstream, upstream_app).await.unwrap();
    });

    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!("sniper-test-http-{}", uuid::Uuid::new_v4())),
    };
    let state = Arc::new(AppState::new(config).unwrap());

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_state = state.clone();
    let proxy_handle = tokio::spawn(async move {
        serve_proxy(proxy_listener, proxy_state).await.unwrap();
    });

    let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
    let request = format!(
        "GET http://{upstream_addr}/hello HTTP/1.1\r\nHost: {upstream_addr}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();

    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).await.unwrap();
    let response = String::from_utf8_lossy(&buffer);
    assert!(response.contains("200 OK"));
    assert!(response.contains("world"));

    tokio::time::sleep(Duration::from_millis(120)).await;

    let session = state.session().await;
    let list = session.store.list(&ListFilters::default()).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].method, "GET");
    assert!(list[0].host.contains(&upstream_addr.to_string()));

    let detail = session.store.get(list[0].id).await.unwrap();
    assert_eq!(detail.status, Some(200));
    assert!(detail
        .request
        .headers
        .iter()
        .any(|header| header.name == "Host"));
    assert_eq!(detail.response.unwrap().body_preview, "world");

    proxy_handle.abort();
    upstream_handle.abort();
}

#[tokio::test]
async fn websocket_upstream_http_handshake_failure_preserves_status_and_body() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    let upstream_handle = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        let _ = socket.read(&mut request).await.unwrap();
        socket
            .write_all(
                b"HTTP/1.1 401 Unauthorized\r\nContent-Type: text/plain\r\nX-Upstream-Reject: auth\r\nContent-Length: 12\r\nConnection: close\r\n\r\nnot allowed\n",
            )
            .await
            .unwrap();
    });

    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!(
            "sniper-test-websocket-http-failure-{}",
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
    let request = format!(
        "GET http://{upstream_addr}/socket HTTP/1.1\r\nHost: {upstream_addr}\r\nConnection: Upgrade, close\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();

    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).await.unwrap();
    let response = String::from_utf8_lossy(&buffer);
    assert!(
        response.contains("401 Unauthorized"),
        "unexpected websocket failure response: {response:?}"
    );
    assert!(response.contains("not allowed"));
    assert!(!response.contains("502 Bad Gateway"));

    tokio::time::sleep(Duration::from_millis(120)).await;
    let session = state.session().await;
    let list = session.store.list(&ListFilters::default()).await;
    let record = list
        .iter()
        .find(|record| record.method == "GET" && record.path == "/socket")
        .expect("websocket handshake failure should be recorded");
    assert_eq!(record.status, Some(401));
    let detail = session.store.get(record.id).await.unwrap();
    assert!(detail
        .notes
        .iter()
        .any(|note| note.contains("Upstream WebSocket handshake returned HTTP 401")));
    assert_eq!(
        detail
            .response
            .as_ref()
            .map(|response| response.body_preview.as_str()),
        Some("not allowed\n")
    );

    proxy_handle.abort();
    upstream_handle.abort();
}

#[tokio::test]
async fn proxy_streams_open_upstream_response_before_eof() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    let upstream_handle = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        let _ = socket.read(&mut request).await.unwrap();
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 100\r\n\r\nhello",
            )
            .await
            .unwrap();
        // Longer than any wait below: what comes, comes before the end.
        tokio::time::sleep(Duration::from_secs(60)).await;
    });

    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!(
            "sniper-test-streaming-http-{}",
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
    let request =
        format!("GET http://{upstream_addr}/stream HTTP/1.1\r\nHost: {upstream_addr}\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();

    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 128];
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let read = stream.read(&mut chunk).await.unwrap();
            assert!(read > 0, "proxy closed before streaming body");
            buffer.extend_from_slice(&chunk[..read]);
            if buffer.windows(5).any(|window| window == b"hello") {
                break;
            }
        }
    })
    .await
    .expect("proxy should stream response bytes before upstream EOF");

    drop(stream);
    let session = state.session().await;
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let records = session.store.snapshot(Some(10)).await;
            if let Some(record) = records.iter().find(|record| record.path == "/stream") {
                if record.notes.iter().any(|note| {
                    note.contains("Client disconnected before streamed response completed")
                }) {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("streaming recorder should store a partial record after client disconnect");

    proxy_handle.abort();
    upstream_handle.abort();
}

// A download shows how far it is only when the client is told the length.
#[tokio::test]
async fn a_streamed_response_keeps_the_length_the_upstream_gave() {
    let (_state, proxy_addr, proxy_handle) = start_proxy("response-length").await;
    for (answer, length, body) in [
        ("Content-Length: 5\r\n\r\nworld", Some(5), "world"),
        // The chunks count, not the length beside them.
        (
            "Transfer-Encoding: chunked\r\nContent-Length: 999\r\n\r\n5\r\nworld\r\n0\r\n\r\n",
            None,
            "5\r\nworld\r\n0\r\n\r\n",
        ),
        // Cut off: the client can tell, as it could without Sniper.
        ("Content-Length: 10\r\n\r\nworld", Some(10), "world"),
    ] {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = upstream.accept().await.unwrap();
            let _ = socket.read(&mut [0_u8; 1024]).await;
            let answer = format!("HTTP/1.1 200 OK\r\nConnection: close\r\n{answer}");
            socket.write_all(answer.as_bytes()).await.unwrap();
        });
        let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
        let request = format!(
            "GET http://{upstream_addr}/file HTTP/1.1\r\nHost: {upstream_addr}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut received = Vec::new();
        let _ = stream.read_to_end(&mut received).await;
        let received = String::from_utf8_lossy(&received).to_ascii_lowercase();
        let (head, rest) = received.split_once("\r\n\r\n").unwrap();
        let given = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .map(|value| value.parse().unwrap());
        assert_eq!(given, length, "{answer:?}: {head}");
        assert_eq!(head.contains("chunked"), length.is_none(), "{head}");
        assert_eq!(rest, body, "{answer:?}");
    }
    proxy_handle.abort();
}

// A redirect, or a 200 after a save. The client is told that nothing follows
// and lets go of the body at once, which is not a client that left.
#[tokio::test]
async fn an_empty_response_is_not_listed_as_a_client_that_left() {
    let (state, proxy_addr, proxy_handle) = start_proxy("empty-response").await;
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = upstream.accept().await {
            let _ = socket.read(&mut [0_u8; 1024]).await;
            let answer = "HTTP/1.1 302 Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
            socket.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    for _ in 0..30 {
        let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
        let request = format!(
            "GET http://{upstream_addr}/ HTTP/1.1\r\nHost: {upstream_addr}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut received = String::new();
        stream.read_to_string(&mut received).await.unwrap();
        assert!(received.to_ascii_lowercase().contains("content-length: 0"));
    }
    let session = state.session().await;
    let notes = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let records = session.store.snapshot(Some(100)).await;
            let notes: Vec<_> = records.iter().flat_map(|record| &record.notes).collect();
            if records.len() == 30 && !notes.iter().any(|note| note.contains("in progress")) {
                break notes.into_iter().cloned().collect::<Vec<_>>();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("every response ends");
    assert_eq!(notes, Vec::<String>::new());
    proxy_handle.abort();
}

#[tokio::test]
async fn a_response_keeps_the_status_line_the_upstream_gave() {
    let (state, proxy_addr, proxy_handle) = start_proxy("status-line").await;
    // Streamed first. Then with a rule for responses on, which reads them whole.
    for buffered in [false, true] {
        if buffered {
            let rule = serde_json::from_value(serde_json::json!({
                "id": uuid::Uuid::new_v4(), "enabled": true, "description": "",
                "scope": "response", "target": "body",
                "search": "world", "replace": "there", "regex": false, "case_sensitive": true,
            }))
            .unwrap();
            let session = state.session().await;
            session.match_replace.replace_all(vec![rule]).await;
        }
        for status in ["200 Very Fine", "299 Odd", "404 Not Found", "200 OK"] {
            let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let upstream_addr = upstream.local_addr().unwrap();
            tokio::spawn(async move {
                let (mut socket, _) = upstream.accept().await.unwrap();
                let _ = socket.read(&mut [0_u8; 1024]).await;
                let answer = format!("HTTP/1.1 {status}\r\nContent-Length: 5\r\n\r\nworld");
                socket.write_all(answer.as_bytes()).await.unwrap();
            });
            let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
            let request = format!(
                "GET http://{upstream_addr}/file HTTP/1.1\r\nHost: {upstream_addr}\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut received = Vec::new();
            let _ = stream.read_to_end(&mut received).await;
            let received = String::from_utf8_lossy(&received);
            assert_eq!(
                received.lines().next(),
                Some(format!("HTTP/1.1 {status}").as_str()),
                "buffered: {buffered}"
            );
            assert!(received.ends_with(if buffered { "there" } else { "world" }));
        }
    }
    proxy_handle.abort();
}

#[tokio::test]
async fn a_request_that_cannot_be_read_is_explained_in_the_event_log() {
    let (state, proxy_addr, proxy_handle) = start_proxy("unread-request").await;
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    // Straight to the proxy, then in a tunnel.
    for tunnel in [false, true] {
        let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
        if tunnel {
            let connect =
                format!("CONNECT {upstream_addr} HTTP/1.1\r\nHost: {upstream_addr}\r\n\r\n");
            stream.write_all(connect.as_bytes()).await.unwrap();
            let read = stream.read(&mut [0_u8; 1024]).await.unwrap();
            assert!(read > 0);
        }
        // No host has a `|`.
        let request = format!(
            "GET http://{upstream_addr}|/?q=script HTTP/1.1\r\nHost: {upstream_addr}\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut received = Vec::new();
        let _ = stream.read_to_end(&mut received).await;
        let received = String::from_utf8_lossy(&received);
        assert!(received.starts_with("HTTP/1.1 400 "), "{received}");

        let session = state.session().await;
        let mut entries = Vec::new();
        for _ in 0..1_500 {
            entries = session.event_log.list(None).await;
            entries.retain(|entry| entry.title == "Request not read");
            if entries.len() > usize::from(tunnel) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(entries.len(), 1 + usize::from(tunnel));
        // The newest one is the first.
        let named = entries[0].message.contains(&format!("to {upstream_addr}"));
        assert_eq!(named, tunnel, "{}", entries[0].message);
        for entry in entries {
            assert!(entry.message.contains("%XX"), "{}", entry.message);
            assert!(
                entry.message.contains("from 127.0.0.1"),
                "{}",
                entry.message
            );
            assert!(!entry.message.contains("script"), "{}", entry.message);
        }
    }
    proxy_handle.abort();
}

#[tokio::test]
async fn flush_pending_persists_waits_for_streaming_body_pump_store() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    let upstream_handle = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        let _ = socket.read(&mut request).await.unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nhello")
            .await
            .unwrap();
        // Held open well past the read below: the flush has to find the body
        // still streaming, and a slow runner must not turn that into an EOF.
        tokio::time::sleep(Duration::from_secs(60)).await;
    });

    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir()
            .join(format!("sniper-test-stream-flush-{}", uuid::Uuid::new_v4())),
    };
    let state = Arc::new(AppState::new(config).unwrap());

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_state = state.clone();
    let proxy_handle = tokio::spawn(async move {
        serve_proxy(proxy_listener, proxy_state).await.unwrap();
    });

    let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
    let request =
        format!("GET http://{upstream_addr}/stream HTTP/1.1\r\nHost: {upstream_addr}\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();

    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 128];
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let read = stream.read(&mut chunk).await.unwrap();
            assert!(read > 0, "proxy closed before streaming body");
            buffer.extend_from_slice(&chunk[..read]);
            if buffer.windows(5).any(|window| window == b"hello") {
                break;
            }
        }
    })
    .await
    .expect("proxy should stream response bytes before upstream EOF");
    let response_text = String::from_utf8_lossy(&buffer);
    assert!(!response_text
        .to_ascii_lowercase()
        .contains("content-length"));

    let session = state.session().await;
    flush_pending_session_persists(state.as_ref())
        .await
        .unwrap();

    let records = session.store.snapshot(Some(10)).await;
    let record = records
        .iter()
        .find(|record| record.path == "/stream")
        .expect("streaming record should be stored before flush returns");
    assert_eq!(record.status, Some(200));
    assert!(record
        .notes
        .iter()
        .any(|note| note.contains("Shutdown finalized streamed response capture")));
    let record_id = record.id;

    // Shutdown persists the active session right after the flush, and the flush
    // persists it itself when the pump's last write outlasts its wait. Either way
    // the body moves to disk, where `snapshot` leaves it, so read it back with
    // `get` as the API does.
    state.persist_active_session().await.unwrap();
    let stored = session.store.get(record_id).await.unwrap();
    assert_eq!(
        stored.response.map(|response| response.body_preview),
        Some("hello".to_string())
    );

    let restored = state.sessions.load_context(session.id()).unwrap();
    let restored = restored
        .store
        .get(record_id)
        .await
        .expect("streaming record should survive a reload");
    assert_eq!(
        restored.response.map(|response| response.body_preview),
        Some("hello".to_string())
    );

    drop(stream);
    proxy_handle.abort();
    upstream_handle.abort();
}

#[tokio::test]
async fn response_intercept_drop_records_synthetic_response_version() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    let upstream_handle = tokio::spawn(async move {
        let (mut socket, _) = upstream.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        let _ = socket.read(&mut request).await.unwrap();
        socket
            .write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
    });

    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!(
            "sniper-test-response-intercept-drop-version-{}",
            uuid::Uuid::new_v4()
        )),
    };
    let state = Arc::new(AppState::new(config).unwrap());
    let session = state.session().await;
    session
        .runtime
        .update(RuntimeSettingsUpdate {
            intercept_enabled: Some(true),
            intercept_scope_only: Some(false),
            ..RuntimeSettingsUpdate::default()
        })
        .await
        .unwrap();
    session
        .intercept_rules
        .upsert(InterceptRule {
            id: uuid::Uuid::new_v4(),
            enabled: true,
            scope: InterceptScope::Response,
            host_pattern: String::new(),
            path_pattern: "/drop-response-version".to_string(),
            method_filter: Vec::new(),
        })
        .await;

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_state = state.clone();
    let proxy_handle = tokio::spawn(async move {
        serve_proxy(proxy_listener, proxy_state).await.unwrap();
    });

    let client = tokio::spawn(async move {
        let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
        let request = format!(
            "GET http://{upstream_addr}/drop-response-version HTTP/1.1\r\nHost: {upstream_addr}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut buffer = Vec::new();
        stream.read_to_end(&mut buffer).await.unwrap();
        String::from_utf8(buffer).unwrap()
    });

    let mut held = None;
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let pending = session.response_intercepts.list().await;
            if let Some(item) = pending.first() {
                held = Some(item.id);
                session
                    .response_intercepts
                    .drop_response(item.id)
                    .await
                    .unwrap();
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("response intercept should be queued");

    let response = client.await.unwrap();
    assert!(response.contains("502 Bad Gateway"));
    let queued = logged(&session, "Response queued").await;
    let place = format!("{upstream_addr}/drop-response-version");
    assert_eq!(queued["message"], format!("GET {place} answered 200"));
    assert_eq!(queued["about"]["id"], held.unwrap().to_string());

    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let records = session.store.snapshot(Some(10)).await;
            if let Some(record) = records
                .iter()
                .find(|record| record.path == "/drop-response-version")
            {
                // So the log's row leads to it held and let go.
                assert_eq!(Some(record.id), held);
                assert_eq!(record.status, Some(502));
                assert_eq!(record.http_version.as_deref(), Some("HTTP/1.1"));
                assert_eq!(record.response_http_version.as_deref(), Some("HTTP/1.1"));
                assert!(record
                    .notes
                    .iter()
                    .any(|note| note.contains("Response dropped in intercept")));
                // The client got Sniper's 502, but the server had answered.
                assert_eq!(record.original_status, Some(200));
                let original = record
                    .original_response
                    .as_ref()
                    .expect("the server's answer should be kept");
                assert_eq!(original.body_preview, "ok");
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("dropped response record should be stored");

    proxy_handle.abort();
    upstream_handle.abort();
}

#[tokio::test]
async fn proxy_records_origin_form_rejection_without_host_header() {
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!(
            "sniper-test-missing-host-rejection-{}",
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
        .write_all(b"GET /missing-host HTTP/1.1\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();

    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).await.unwrap();
    let response = String::from_utf8_lossy(&buffer);
    assert!(response.contains("400 Bad Request"));

    tokio::time::sleep(Duration::from_millis(120)).await;
    let session = state.session().await;
    let records = session.store.snapshot(Some(10)).await;
    let record = records
        .iter()
        .find(|record| record.path == "/missing-host")
        .expect("proxy rejection should be recorded");
    assert_eq!(record.status, Some(400));
    assert_eq!(record.http_version.as_deref(), Some("HTTP/1.1"));
    assert_eq!(record.response_http_version.as_deref(), Some("HTTP/1.1"));
    assert!(record
        .notes
        .iter()
        .any(|note| note.contains("Proxy rejected request")));

    proxy_handle.abort();
}

#[tokio::test]
async fn proxy_records_http10_rejection_version() {
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!(
            "sniper-test-http10-rejection-{}",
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
        .write_all(b"GET /missing-host-http10 HTTP/1.0\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();

    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).await.unwrap();
    let response = String::from_utf8_lossy(&buffer);
    assert!(response.contains("400 Bad Request"));

    tokio::time::sleep(Duration::from_millis(120)).await;
    let session = state.session().await;
    let records = session.store.snapshot(Some(10)).await;
    let record = records
        .iter()
        .find(|record| record.path == "/missing-host-http10")
        .expect("proxy rejection should be recorded");
    assert_eq!(record.status, Some(400));
    assert_eq!(record.http_version.as_deref(), Some("HTTP/1.0"));
    assert_eq!(record.response_http_version.as_deref(), Some("HTTP/1.1"));

    proxy_handle.abort();
}

#[tokio::test]
async fn a_host_that_differs_from_the_url_is_sent_as_written_to_the_url() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!(
            "sniper-test-absolute-host-mismatch-{}",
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

    let upstream_handle = tokio::spawn(async move {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let mut head = [0; 2048];
        let count = stream.read(&mut head).await.unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        String::from_utf8_lossy(&head[..count]).to_ascii_lowercase()
    });

    let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
    let request = format!(
        "GET http://{upstream_addr}/vhost HTTP/1.1\r\nHost: admin.example.com\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).await.unwrap();
    let response = String::from_utf8_lossy(&buffer);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let sent = upstream_handle.await.unwrap();
    assert!(sent.starts_with("get /vhost http/1.1\r\n"), "{sent}");
    assert_eq!(
        sent.matches("\r\nhost: admin.example.com\r\n").count(),
        1,
        "{sent}"
    );
    assert_eq!(sent.matches("\r\nhost:").count(), 1, "{sent}");

    let session = state.session().await;
    let records = session.store.snapshot(Some(10)).await;
    let record = records
        .iter()
        .find(|record| record.path == "/vhost")
        .expect("the request is recorded");
    assert_eq!(record.host, upstream_addr.to_string());

    proxy_handle.abort();
}

#[tokio::test]
async fn proxy_rejects_duplicate_host_headers_before_upstream_dial() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!(
            "sniper-test-duplicate-host-rejection-{}",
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
    let request = format!(
        "GET http://{upstream_addr}/duplicate-host HTTP/1.1\r\nHost: {upstream_addr}\r\nHost: duplicate.test\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();

    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).await.unwrap();
    let response = String::from_utf8_lossy(&buffer);
    assert!(response.contains("400 Bad Request"));
    assert!(
        tokio::time::timeout(Duration::from_millis(150), upstream.accept())
            .await
            .is_err()
    );

    tokio::time::sleep(Duration::from_millis(120)).await;
    let session = state.session().await;
    let records = session.store.snapshot(Some(10)).await;
    let record = records
        .iter()
        .find(|record| record.path == "/duplicate-host")
        .expect("proxy rejection should be recorded");
    assert_eq!(record.status, Some(400));
    assert!(record
        .notes
        .iter()
        .any(|note| note.contains("multiple Host headers are not supported")));

    proxy_handle.abort();
}

#[tokio::test]
async fn proxy_rejects_origin_form_host_userinfo_before_upstream_dial() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!(
            "sniper-test-host-userinfo-rejection-{}",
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
    let request = format!(
        "GET /userinfo-origin HTTP/1.1\r\nHost: user@{upstream_addr}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();

    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).await.unwrap();
    let response = String::from_utf8_lossy(&buffer);
    assert!(response.contains("400 Bad Request"));
    assert!(
        tokio::time::timeout(Duration::from_millis(150), upstream.accept())
            .await
            .is_err()
    );

    tokio::time::sleep(Duration::from_millis(120)).await;
    let session = state.session().await;
    let records = session.store.snapshot(Some(10)).await;
    let record = records
        .iter()
        .find(|record| record.path == "/userinfo-origin")
        .expect("proxy rejection should be recorded");
    assert_eq!(record.status, Some(400));
    assert!(record
        .notes
        .iter()
        .any(|note| note.contains("Host header must not include URI userinfo")));

    proxy_handle.abort();
}

#[tokio::test]
async fn proxy_rejects_absolute_form_userinfo_even_when_host_header_matches() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!(
            "sniper-test-absolute-userinfo-rejection-{}",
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
    let request = format!(
        "GET http://user@{upstream_addr}/userinfo-absolute HTTP/1.1\r\nHost: {upstream_addr}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();

    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).await.unwrap();
    let response = String::from_utf8_lossy(&buffer);
    assert!(response.contains("400 Bad Request"));
    assert!(
        tokio::time::timeout(Duration::from_millis(150), upstream.accept())
            .await
            .is_err()
    );

    tokio::time::sleep(Duration::from_millis(120)).await;
    let session = state.session().await;
    let records = session.store.snapshot(Some(10)).await;
    let record = records
        .iter()
        .find(|record| record.path == "/userinfo-absolute")
        .expect("proxy rejection should be recorded");
    assert_eq!(record.status, Some(400));
    assert!(
        record
            .notes
            .iter()
            .any(|note| note
                .contains("absolute-form request authority must not include URI userinfo"))
    );

    proxy_handle.abort();
}

#[tokio::test]
async fn proxy_records_invalid_connect_rejection() {
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!(
            "sniper-test-invalid-connect-rejection-{}",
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
            b"CONNECT example.test HTTP/1.0\r\nHost: example.test\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();

    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).await.unwrap();
    let response = String::from_utf8_lossy(&buffer);
    assert!(response.contains("400 Bad Request"));

    tokio::time::sleep(Duration::from_millis(120)).await;
    let session = state.session().await;
    let records = session.store.snapshot(Some(10)).await;
    let record = records
        .iter()
        .find(|record| record.host == "example.test")
        .expect("CONNECT rejection should be recorded");
    let record_id = record.id;
    assert_eq!(record.status, Some(400));
    assert_eq!(record.http_version.as_deref(), Some("HTTP/1.0"));
    assert_eq!(record.response_http_version.as_deref(), Some("HTTP/1.1"));
    assert!(record.summary().has_response);
    let response_capture = record
        .response
        .as_ref()
        .expect("CONNECT rejection should keep the 400 response capture");
    assert!(response_capture
        .body_preview
        .contains("CONNECT target authority must include a port"));
    assert!(record
        .notes
        .iter()
        .any(|note| note.contains("Proxy rejected CONNECT")));

    let visible_with_response_filter = session
        .store
        .list(&ListFilters {
            hide_without_responses: true,
            ..ListFilters::default()
        })
        .await;
    assert!(visible_with_response_filter
        .iter()
        .any(|summary| summary.id == record_id));

    proxy_handle.abort();
}

#[tokio::test]
async fn proxy_rejects_connect_userinfo_authority() {
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!(
            "sniper-test-connect-userinfo-rejection-{}",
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
            b"CONNECT user@example.test:443 HTTP/1.1\r\nHost: example.test:443\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();

    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).await.unwrap();
    let response = String::from_utf8_lossy(&buffer);
    assert!(response.contains("400 Bad Request"));

    tokio::time::sleep(Duration::from_millis(120)).await;
    let session = state.session().await;
    let records = session.store.snapshot(Some(10)).await;
    let record = records
        .iter()
        .find(|record| record.method == "CONNECT")
        .expect("CONNECT rejection should be recorded");
    assert_eq!(record.status, Some(400));
    assert!(record.response.as_ref().is_some_and(|response| response
        .body_preview
        .contains("CONNECT target authority must not include URI userinfo")));
    assert!(record
        .notes
        .iter()
        .any(|note| note.contains("Proxy rejected CONNECT")));

    proxy_handle.abort();
}

#[tokio::test]
async fn passthrough_connect_returns_bad_gateway_when_upstream_dial_fails() {
    // A free port below every OS's ephemeral range (Linux 32768-60999, macOS
    // and Windows 49152-65535), so a dial to it is refused at once. A port
    // from a dropped `bind(0)` listener sat inside that range, and a test
    // running alongside could bind it before the dial, which then succeeded
    // (Debian CI, 2026-10-23). A bound socket that never listens is no
    // substitute: macOS drops the SYN and the dial waits for a timeout.
    let closed_addr = (20_000..30_000)
        .map(|port| std::net::SocketAddr::from(([127, 0, 0, 1], port)))
        .find(|addr| std::net::TcpListener::bind(addr).is_ok())
        .expect("a free port below the ephemeral range");

    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!(
            "sniper-test-passthrough-connect-failure-{}",
            uuid::Uuid::new_v4()
        )),
    };
    let state = Arc::new(AppState::new(config).unwrap());
    let session = state.session().await;
    session
        .runtime
        .update(RuntimeSettingsUpdate {
            passthrough_hosts: Some(vec!["127.0.0.1".to_string()]),
            ..RuntimeSettingsUpdate::default()
        })
        .await
        .unwrap();

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_state = state.clone();
    let proxy_handle = tokio::spawn(async move {
        serve_proxy(proxy_listener, proxy_state).await.unwrap();
    });

    let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
    let request = format!(
        "CONNECT {closed_addr} HTTP/1.1\r\nHost: {closed_addr}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();

    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).await.unwrap();
    let response = String::from_utf8_lossy(&buffer);
    assert!(response.contains("502 Bad Gateway"));

    tokio::time::sleep(Duration::from_millis(120)).await;
    let records = session.store.snapshot(Some(10)).await;
    let record = records
        .iter()
        .find(|record| record.host == closed_addr.to_string())
        .expect("passthrough connect failure should be recorded");
    assert_eq!(record.status, Some(502));
    assert_eq!(record.http_version.as_deref(), Some("HTTP/1.1"));
    assert_eq!(record.response_http_version.as_deref(), Some("HTTP/1.1"));
    assert!(record
        .notes
        .iter()
        .any(|note| note.contains("failed to connect to upstream")));
    // The row has the answer that the client read, and both say why.
    let answer = record.response.as_ref().expect("the answer is kept");
    assert!(answer.body_preview.contains("os error"), "{answer:?}");
    assert!(response.ends_with(&answer.body_preview), "{response}");

    proxy_handle.abort();
}

async fn start_proxy(
    name: &str,
) -> (
    Arc<AppState>,
    std::net::SocketAddr,
    tokio::task::JoinHandle<()>,
) {
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!("sniper-test-{name}-{}", uuid::Uuid::new_v4())),
    };
    let state = Arc::new(AppState::new(config).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let proxy_state = state.clone();
    let handle = tokio::spawn(async move {
        serve_proxy(listener, proxy_state).await.unwrap();
    });
    (state, address, handle)
}

/// The newest event with this title, as the API gives it.
async fn logged(session: &sniper::session::SessionContext, title: &str) -> serde_json::Value {
    for _ in 0..1_500 {
        let events = session.event_log.list(None).await;
        if let Some(event) = events.iter().find(|event| event.title == title) {
            return serde_json::to_value(event).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no event \"{title}\"");
}

// An error in the log said that a request failed and not which row of History
// has it.
#[tokio::test]
async fn an_event_of_a_failed_request_leads_to_its_row() {
    let (state, proxy, handle) = start_proxy("event-leads-to-row").await;
    let session = state.session().await;
    // A server that promises more than it sends, and an address without one.
    let cut = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cut_addr = cut.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = cut.accept().await {
            let _ = socket.read(&mut [0_u8; 1024]).await;
            let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nend";
            let _ = socket.write_all(answer).await;
        }
    });
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed.local_addr().unwrap();
    drop(closed);

    for (through_proxy, addr, title) in [
        (true, closed_addr, "Upstream request failed"),
        (false, closed_addr, "Upstream request failed"),
        (false, cut_addr, "Response read failed"),
    ] {
        session.event_log.clear().await;
        if through_proxy {
            let mut stream = send_through(proxy, plain_get(addr, "/gone")).await;
            read_until(&mut stream, "502").await;
        } else {
            let request = serde_json::from_value(serde_json::json!({
                "scheme": "http", "host": addr.to_string(), "method": "GET", "path": "/gone",
                "headers": [{ "name": "host", "value": addr.to_string() }], "body": "",
            }))
            .unwrap();
            let _ =
                sniper::proxy::send_replay_request(state.clone(), request, None, None, None).await;
        }
        let about = logged(&session, title).await["about"].clone();
        assert_eq!(about["screen"], "history", "{title}");
        let id = about["id"].as_str().expect("a row").parse().unwrap();
        let mut row = None;
        for _ in 0..1_500 {
            row = session.store.get(id).await;
            if row.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(row.expect("the row is in History").host, addr.to_string());
    }
    handle.abort();
}

/// A server that sends `answer` to each request and ends the connection.
async fn answers_with(answer: &'static [u8]) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                read_until(&mut socket, "\r\n\r\n").await;
                let _ = socket.write_all(answer).await;
            });
        }
    });
    address
}

/// A server that sends each request the answer to its path, on one connection.
async fn answers_by_path(answer: fn(&str) -> String) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                loop {
                    let request = read_until(&mut socket, "\r\n\r\n").await;
                    let Some(path) = request.split(' ').nth(1) else {
                        break;
                    };
                    let _ = socket.write_all(answer(path).as_bytes()).await;
                }
            });
        }
    });
    address
}

/// What a client of the proxy gets, and the answer in the row of a Replay.
async fn both_ways(
    state: &Arc<AppState>,
    proxy: std::net::SocketAddr,
    address: std::net::SocketAddr,
    path: &str,
) -> (String, sniper::model::TransactionRecord) {
    let mut client = send_through(proxy, plain_get(address, path)).await;
    let mut answer = Vec::new();
    let read = client.read_to_end(&mut answer);
    let _ = tokio::time::timeout(Duration::from_secs(30), read)
        .await
        .expect("the connection ends");
    let request = serde_json::from_value(serde_json::json!({
        "scheme": "http", "host": address.to_string(), "method": "GET", "path": path,
        "headers": [{ "name": "Host", "value": address.to_string() }], "body": "",
    }))
    .unwrap();
    let sent = sniper::proxy::send_replay_request(state.clone(), request, None, None, None).await;
    let replayed = match &sent {
        Ok(record) => record.clone(),
        Err(_) => rows(state, 1).await.remove(0),
    };
    (String::from_utf8_lossy(&answer).into_owned(), replayed)
}

// A line break that a parameter puts into a head makes a line that is no
// header. The client got a 502, and the row had not what the server sent.
#[tokio::test]
async fn an_answer_that_cannot_be_read_is_in_its_row_as_it_came() {
    const INJECTED: &str = "HTTP/1.1 302 Toy\r\nLocation: /x\r\ninjected\r\n\
        Set-Cookie: sid=toy-value\r\nContent-Length: 4\r\n\r\nbody";
    let (state, proxy, handle) = start_proxy("unread-answer").await;
    let address = answers_by_path(|path| match path {
        "/injected" => INJECTED.to_string(),
        _ => "HTTP/1.1 200 OK\r\nX-First: one\r\nContent-Length: 5\r\n\r\nfirst".to_string(),
    })
    .await;
    // The next answer on the connection is not shown with this one's.
    let (first, _) = both_ways(&state, proxy, address, "/first").await;
    assert!(first.starts_with("HTTP/1.1 200 OK"), "{first}");
    let (answer, _) = both_ways(&state, proxy, address, "/injected").await;
    // A page could read a cookie in it that is kept from scripts.
    assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");
    assert!(!answer.contains("Location: /x"), "{answer}");

    let rows = rows(&state, 4).await;
    let unread: Vec<_> = rows.iter().filter(|row| row.path == "/injected").collect();
    assert_eq!(unread.len(), 2);
    for row in unread {
        assert_eq!(row.status, Some(502));
        let shown = &row.response.as_ref().unwrap().body_preview;
        assert!(shown.starts_with("Upstream request failed: "), "{shown}");
        assert!(shown.ends_with(&format!("\n\n{INJECTED}")), "{shown}");
        assert!(sniper::scanner::response_is_snipers_own(row), "{shown}");
    }
    let session = state.session().await;
    let log = serde_json::to_string(&session.event_log.list(None).await).unwrap();
    assert!(!log.contains("toy-value"), "{log}");
    handle.abort();
}

// What curl and browsers read: a value that goes on in the next line, a space
// before the colon, and more headers than hyper's 100.
#[tokio::test]
async fn an_answer_with_an_untidy_head_is_read() {
    let (state, proxy, handle) = start_proxy("untidy-answer").await;
    let address = answers_by_path(|path| {
        let more = match path {
            "/folded" => "X-Long: one,\r\n two\r\n".to_string(),
            "/spaced" => "X-Long : one, two\r\n".to_string(),
            _ => (0..150).map(|n| format!("X-{n}: {n}\r\n")).collect(),
        };
        format!("HTTP/1.1 200 OK\r\n{more}Content-Length: 5\r\n\r\nhello")
    })
    .await;
    for (path, name, value) in [
        ("/folded", "x-long", "one, two"),
        ("/spaced", "x-long", "one, two"),
        ("/many", "x-149", "149"),
    ] {
        let (answer, replayed) = both_ways(&state, proxy, address, path).await;
        assert!(answer.starts_with("HTTP/1.1 200 OK"), "{path}: {answer}");
        let line = format!("\r\n{name}: {value}\r\n");
        assert!(answer.to_lowercase().contains(&line), "{path}: {answer}");
        assert_eq!(replayed.status, Some(200), "{path}: {:?}", replayed.notes);
        let headers = &replayed.response.as_ref().unwrap().headers;
        assert!(
            headers
                .iter()
                .any(|it| it.name == name && it.value == value),
            "{path}: {headers:?}"
        );
    }
    handle.abort();
}

const CUT_ANSWER: &[u8] =
    b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nX-Shop: toy\r\n\r\nonly this";

// Replay showed a 502 of Sniper's own for an answer that broke off, and what
// the server had sent was nowhere.
#[tokio::test]
async fn a_replay_keeps_what_came_of_an_answer_that_was_cut_off() {
    let (state, _proxy, handle) = start_proxy("replay-cut-answer").await;
    let address = answers_with(CUT_ANSWER).await;
    let request = serde_json::from_value(serde_json::json!({
        "scheme": "http", "host": address.to_string(), "method": "GET", "path": "/broken",
        "headers": [{ "name": "host", "value": address.to_string() }], "body": "",
    }))
    .unwrap();
    let record = sniper::proxy::send_replay_request(state.clone(), request, None, None, None)
        .await
        .expect("an answer came");
    assert_eq!(record.status, Some(200));
    let response = record.response.as_ref().unwrap();
    assert_eq!(
        (&*response.body_preview, response.body_size),
        ("only this", 9)
    );
    let shop = response.headers.iter().find(|it| it.name == "x-shop");
    assert_eq!(shop.expect("the site's headers").value, "toy");
    let cut = record.cut_off().expect("a note of the cut");
    assert!(
        cut.contains("end of file before message length reached"),
        "{cut}"
    );
    let row = state.session().await.store.get(record.id).await.unwrap();
    assert_eq!((row.status, row.notes), (Some(200), record.notes));
    handle.abort();
}

// hyper threw away what it had not written yet when the site broke off, so a
// client often got nothing at all while its row had a 200 and a body.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_gets_all_that_came_of_an_answer_that_was_cut_off() {
    let (state, proxy, handle) = start_proxy("client-cut-answer").await;
    let address = answers_with(CUT_ANSWER).await;
    let session = state.session().await;
    let rule = replace_rule("response", "body", "not in it", "there");
    // Passed on as it comes, and read whole first for a rule on the body.
    for rules in [vec![], vec![serde_json::from_value(rule).unwrap()]] {
        let held = !rules.is_empty();
        session.match_replace.replace_all(rules).await;
        let mut clients = tokio::task::JoinSet::new();
        for _ in 0..40 {
            clients.spawn(async move {
                let mut stream = send_through(proxy, plain_get(address, "/broken")).await;
                let mut answer = Vec::new();
                let read = stream.read_to_end(&mut answer);
                let _ = tokio::time::timeout(Duration::from_secs(30), read)
                    .await
                    .expect("the connection ends");
                String::from_utf8_lossy(&answer).into_owned()
            });
        }
        for answer in clients.join_all().await {
            assert!(answer.starts_with("HTTP/1.1 200 OK"), "{held}: {answer:?}");
            assert!(answer.contains("only this"), "{held}: {answer:?}");
            // Nothing says that this was all of it.
            let whole = answer.contains("\r\n0\r\n") || answer.contains("content-length: 9\r\n");
            assert!(!whole, "{held}: {answer:?}");
        }
    }
    for row in rows(&state, 80).await {
        assert_eq!(row.status, Some(200));
        let response = row.response.as_ref().unwrap();
        assert_eq!(response.body_preview, "only this");
        // What asks for a whole body goes by this.
        assert!(response.preview_truncated, "{:?}", row.notes);
    }
    handle.abort();
}

/// A loopback server that says `greeting` on accept, then echoes.
async fn echo_server(greeting: &'static [u8]) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                socket.write_all(greeting).await.unwrap();
                let (mut reader, mut writer) = socket.split();
                let _ = tokio::io::copy(&mut reader, &mut writer).await;
            });
        }
    });
    address
}

/// CONNECTs through the proxy and reads the response head a byte at a time,
/// so no byte of the tunnel is taken with it.
async fn open_tunnel(proxy: std::net::SocketAddr, target: std::net::SocketAddr) -> TcpStream {
    let mut stream = TcpStream::connect(proxy).await.unwrap();
    stream
        .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.unwrap());
    }
    assert!(
        head.starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&head)
    );
    stream
}

async fn read_exactly(stream: &mut TcpStream, length: usize) -> Vec<u8> {
    let mut bytes = vec![0; length];
    tokio::time::timeout(Duration::from_secs(30), stream.read_exact(&mut bytes))
        .await
        .expect("the reply arrives")
        .unwrap();
    bytes
}

async fn ended_tcp_record(
    state: &AppState,
    source: sniper::tcp_capture::TcpSource,
) -> sniper::tcp_capture::TcpConnection {
    let session = state.session().await;
    for _ in 0..1_200 {
        for record in session.tcp_capture.summaries().await {
            if record.source == source && record.ended_at.is_some() {
                return session
                    .tcp_capture
                    .detail(record.id)
                    .await
                    .unwrap()
                    .unwrap();
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("no ended {source:?} record in TCP history");
}

fn tcp_stream(
    record: &sniper::tcp_capture::TcpConnection,
    direction: sniper::tcp_capture::Direction,
) -> Vec<u8> {
    use base64::Engine;
    record
        .chunks
        .iter()
        .filter(|chunk| chunk.direction == direction)
        .flat_map(|chunk| {
            base64::engine::general_purpose::STANDARD
                .decode(&chunk.data_base64)
                .unwrap()
        })
        .collect()
}

#[tokio::test]
async fn a_plaintext_protocol_through_connect_lands_in_tcp_history() {
    use sniper::tcp_capture::{Direction, TcpSource};
    let (state, proxy, handle) = start_proxy("connect-plain").await;
    let target = echo_server(b"").await;
    let mut tunnel = open_tunnel(proxy, target).await;
    tunnel.write_all(b"\x00\x01ping").await.unwrap();
    assert_eq!(read_exactly(&mut tunnel, 6).await, b"\x00\x01ping");
    drop(tunnel);

    let record = ended_tcp_record(&state, TcpSource::Connect).await;
    assert_eq!(record.target, target.to_string());
    assert_eq!(record.status, "closed");
    assert_eq!(
        tcp_stream(&record, Direction::ClientToServer),
        b"\x00\x01ping"
    );
    assert_eq!(
        tcp_stream(&record, Direction::ServerToClient),
        b"\x00\x01ping"
    );
    handle.abort();
}

#[tokio::test]
async fn a_server_that_speaks_first_through_connect_lands_in_tcp_history() {
    use sniper::tcp_capture::{Direction, TcpSource};
    let (state, proxy, handle) = start_proxy("connect-greeting").await;
    let target = echo_server(b"220 mail.example.com ready\r\n").await;
    let mut tunnel = open_tunnel(proxy, target).await;
    assert_eq!(
        read_exactly(&mut tunnel, 28).await,
        b"220 mail.example.com ready\r\n"
    );
    tunnel.write_all(b"QUIT\r\n").await.unwrap();
    assert_eq!(read_exactly(&mut tunnel, 6).await, b"QUIT\r\n");
    drop(tunnel);

    let record = ended_tcp_record(&state, TcpSource::Connect).await;
    assert_eq!(tcp_stream(&record, Direction::ClientToServer), b"QUIT\r\n");
    assert_eq!(
        tcp_stream(&record, Direction::ServerToClient),
        b"220 mail.example.com ready\r\nQUIT\r\n"
    );
    handle.abort();
}

// A mail server may hold its greeting on purpose: Postfix waits six seconds to
// catch a client that talks first. With both ends silent the tunnel is not
// TLS yet, and it waits for whichever speaks.
#[tokio::test]
async fn a_server_that_greets_late_through_connect_is_still_relayed() {
    let (_state, proxy, handle) = start_proxy("connect-late-greeting").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_millis(5500)).await;
        let _ = socket.write_all(b"220 mail.example.com ready\r\n").await;
        let mut rest = Vec::new();
        let _ = socket.read_to_end(&mut rest).await;
    });
    let mut tunnel = open_tunnel(proxy, target).await;

    let mut greeting = vec![0; 28];
    tokio::time::timeout(Duration::from_secs(30), tunnel.read_exact(&mut greeting))
        .await
        .expect("the late greeting comes through")
        .unwrap();
    assert_eq!(greeting, b"220 mail.example.com ready\r\n");
    handle.abort();
}

// Clients send UTF-8 in a URL as it is, and a sign-in link can be longer than
// the part of a request line that tells what a tunnel carries. Both went to TCP
// history, past Intercept and the Replace rules.
#[tokio::test]
async fn plain_http_through_connect_is_recorded_as_http() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = upstream.local_addr().unwrap();
    let app = Router::new().route("/hello", get(|| async { "world" }));
    let upstream_handle = tokio::spawn(async move {
        axum::serve(upstream, app).await.unwrap();
    });
    let (state, proxy, handle) = start_proxy("connect-http").await;
    let long = format!("/hello?next={}", "a".repeat(9_000));
    for path in ["/hello", "/hello?q=한글", &long] {
        let mut tunnel = open_tunnel(proxy, target).await;
        tunnel
            .write_all(
                format!("GET {path} HTTP/1.1\r\nHost: {target}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(30), tunnel.read_to_end(&mut response))
            .await
            .unwrap()
            .unwrap();
        let response = String::from_utf8_lossy(&response);
        assert!(
            response.starts_with("HTTP/1.1 200") && response.ends_with("\r\n\r\nworld"),
            "{response}"
        );
    }

    // A CONNECT row and a GET row for each.
    let rows = rows(&state, 6).await;
    for path in ["/hello", "/hello?q=한글", &long] {
        let record = rows
            .iter()
            .find(|record| record.method == "GET" && record.path == path)
            .expect("the request inside the tunnel is in HTTP history");
        assert_eq!(record.scheme, "http");
        assert_eq!(record.status, Some(200));
    }
    let session = state.session().await;
    assert!(session.tcp_capture.summaries().await.is_empty());
    handle.abort();
    upstream_handle.abort();
}

#[tokio::test]
async fn a_passthrough_tunnel_lands_in_tcp_history() {
    use sniper::tcp_capture::{Direction, TcpSource};
    let (state, proxy, handle) = start_proxy("connect-passthrough").await;
    state
        .session()
        .await
        .runtime
        .update(RuntimeSettingsUpdate {
            passthrough_hosts: Some(vec!["127.0.0.1".to_string()]),
            ..RuntimeSettingsUpdate::default()
        })
        .await
        .unwrap();
    let target = echo_server(b"").await;
    let mut tunnel = open_tunnel(proxy, target).await;
    // Bytes that open like a TLS record still pass untouched.
    tunnel.write_all(b"\x16\x03\x01opaque").await.unwrap();
    assert_eq!(read_exactly(&mut tunnel, 9).await, b"\x16\x03\x01opaque");
    drop(tunnel);

    let record = ended_tcp_record(&state, TcpSource::Passthrough).await;
    assert_eq!(record.target, target.to_string());
    assert_eq!(
        tcp_stream(&record, Direction::ClientToServer),
        b"\x16\x03\x01opaque"
    );
    assert_eq!(
        tcp_stream(&record, Direction::ServerToClient),
        b"\x16\x03\x01opaque"
    );
    handle.abort();
}

const UPGRADE_HEADERS: &str = "Connection: keep-alive, X-Hop, Upgrade\r\n\
     X-Hop: 1\r\n\
     Proxy-Authorization: Basic x\r\n\
     Upgrade: websocket\r\n\
     User-Agent: test/1.0\r\n\
     Sec-WebSocket-Version: 13\r\n\
     Origin: http://example.com\r\n\
     Cookie: a=1; b=2\r\n\
     X-Two: one\r\n\
     X-Two: two\r\n\
     Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
     Sec-WebSocket-Extensions: permessage-deflate\r\n\
     Sec-WebSocket-Protocol: chat, superchat\r\n";

/// Answers one upgrade through the proxy with `answer`, a piece at a time, and
/// returns what the server was sent, the client's connection and the session.
/// The server keeps its connection open where `closes` is false.
async fn upgrade_answered_with(
    name: &str,
    answer: impl FnOnce(&str) -> Vec<Vec<u8>>,
    closes: bool,
) -> (
    String,
    TcpStream,
    Arc<AppState>,
    tokio::task::JoinHandle<()>,
) {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = upstream.local_addr().unwrap();
    let (state, proxy, handle) = start_proxy(name).await;
    let mut client = TcpStream::connect(proxy).await.unwrap();
    client
        .write_all(
            format!(
                "GET http://{target}/live?x=1 HTTP/1.1\r\nHost: {target}\r\n{UPGRADE_HEADERS}\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let (mut server, _) = upstream.accept().await.unwrap();
    let mut sent = Vec::new();
    while !sent.ends_with(b"\r\n\r\n") {
        sent.push(server.read_u8().await.unwrap());
    }
    let sent = String::from_utf8(sent).unwrap();
    let key = sent
        .lines()
        .find_map(|line| line.strip_prefix("Sec-WebSocket-Key: "))
        .unwrap()
        .to_string();
    server.set_nodelay(true).unwrap();
    for piece in answer(&key) {
        // Refused where the proxy has stopped reading, which the caller sees.
        let _ = server.write_all(&piece).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if !closes {
        tokio::spawn(async move {
            let _ = server.read_u8().await;
        });
    }
    let sent = sent
        .replace(&key, "<key>")
        .replace(&target.to_string(), "<host>");
    (sent, client, state, handle)
}

async fn read_head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(
            tokio::time::timeout(Duration::from_secs(30), stream.read_u8())
                .await
                .expect("the answer arrives")
                .unwrap(),
        );
    }
    String::from_utf8(head).unwrap()
}

// Servers can read more than the values: the order of the headers and how a
// name is written are part of what an upgrade looks like.
#[tokio::test]
async fn an_upgrade_is_sent_in_the_same_bytes() {
    let (sent, _client, _state, handle) = upgrade_answered_with(
        "websocket-wire",
        |_| vec![b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n".to_vec()],
        true,
    )
    .await;
    // As its client wrote it, but for what is the proxy's and for what would
    // press the frames together.
    let mut written = UPGRADE_HEADERS.replace("dGhlIHNhbXBsZSBub25jZQ==", "<key>");
    for kept in [
        "X-Hop: 1\r\n",
        "Proxy-Authorization: Basic x\r\n",
        "Sec-WebSocket-Extensions: permessage-deflate\r\n",
    ] {
        written = written.replace(kept, "");
    }
    assert_eq!(
        sent,
        format!("GET /live?x=1 HTTP/1.1\r\nHost: <host>\r\n{written}\r\n")
    );
    handle.abort();
}

// The body was whatever had come along with the head: cut where it was long or
// came in a later packet, and with the chunk sizes in it where it had chunks.
#[tokio::test]
async fn a_refused_upgrade_keeps_its_whole_body() {
    let body = "refused ".repeat(2000);
    let (first, second) = body.split_at(5000);
    let head = "HTTP/1.1 403 Forbidden\r\nX-Reason: origin\r\n";
    let chunk = |part: &str| format!("{:x};note=1\r\n{part}\r\n", part.len());
    let answers = [
        (
            "length",
            vec![
                format!("{head}Content-Length: {}\r\n\r\n", body.len()),
                first.to_string(),
                second.to_string(),
            ],
            false,
        ),
        (
            "chunked",
            vec![
                format!("{head}Transfer-Encoding: chunked\r\n\r\n{}", chunk(first)),
                format!("{}0\r\n\r\n", chunk(second)),
            ],
            false,
        ),
        (
            "close",
            vec![format!("{head}\r\n{first}"), second.to_string()],
            true,
        ),
    ];
    for (framing, answer, closes) in answers {
        let answer = answer.into_iter().map(String::into_bytes).collect();
        let (_, mut client, state, handle) =
            upgrade_answered_with("websocket-refused", |_| answer, closes).await;
        let answered = read_head(&mut client).await;
        assert!(answered.starts_with("HTTP/1.1 403 Forbidden"), "{answered}");
        assert!(
            answered
                .to_lowercase()
                .contains(&format!("content-length: {}\r\n", body.len())),
            "{framing}: {answered}"
        );
        assert!(
            read_exactly(&mut client, body.len()).await == body.as_bytes(),
            "{framing}"
        );
        let session = state.session().await;
        let row = session.store.list(&ListFilters::default()).await[0].id;
        let row = session.store.get(row).await.unwrap();
        assert_eq!(row.response.unwrap().body_size, body.len(), "{framing}");
        assert_eq!(
            row.notes,
            [
                "Not sent: X-Hop. The Connection header names it, so it was for the proxy alone.",
                "Not sent: Sec-WebSocket-Extensions. Sniper reads frames that no extension changed.",
                "Upstream WebSocket handshake returned HTTP 403 Forbidden",
            ],
            "{framing}"
        );
        handle.abort();
    }
}

/// The notes of the one row, and what the Logger says of it.
async fn why_no_websocket(state: &AppState) -> (String, String) {
    let session = state.session().await;
    let row = session.store.list(&ListFilters::default()).await[0].id;
    let mut notes = session.store.get(row).await.unwrap().notes;
    notes.retain(|note| !note.starts_with("Not sent: "));
    let notes = notes.join(" | ");
    let logged = session.event_log.snapshot(None).await;
    let logged: Vec<_> = (logged.into_iter())
        .filter(|entry| entry.title == "WebSocket connect failed")
        .map(|entry| entry.message)
        .collect();
    (notes, logged.join(" | "))
}

// The row said "upstream WebSocket handshake failed" and nothing else, and the
// Logger had no line.
#[tokio::test]
async fn a_websocket_that_does_not_open_says_why() {
    for (answer, noted, logged) in [
        (
            "",
            "WebSocket connect failed: the server closed the connection",
            "the server closed the connection",
        ),
        (
            "HTTP/1.1 403 Origin not allowed\r\nContent-Length: 0\r\n\r\n",
            "Upstream WebSocket handshake returned HTTP 403 Origin not allowed",
            "",
        ),
        (
            "SSH-2.0-example\r\n",
            "WebSocket connect failed: WebSocket protocol error: httparse error: \
             invalid HTTP version. The server answered \"SSH-2.0-example\"",
            "WebSocket protocol error: httparse error: invalid HTTP version",
        ),
    ] {
        let answer = vec![answer.as_bytes().to_vec()];
        let (_, mut client, state, handle) =
            upgrade_answered_with("websocket-why", |_| answer, true).await;
        read_head(&mut client).await;
        let (notes, line) = why_no_websocket(&state).await;
        handle.abort();
        assert_eq!(notes, noted);
        if logged.is_empty() {
            assert_eq!(line, "");
            continue;
        }
        // Where it went, and nothing of its query.
        let place = line
            .strip_prefix(logged)
            .unwrap_or_else(|| panic!("{line}"));
        assert!(place.starts_with(", for ws://127.0.0.1:"), "{line}");
        assert!(place.ends_with("/live?…"), "{line}");
    }

    // Nobody listens there.
    let (state, proxy, handle) = start_proxy("websocket-refused-port").await;
    let mut client = TcpStream::connect(proxy).await.unwrap();
    let request =
        format!("GET http://127.0.0.1:1/ HTTP/1.1\r\nHost: 127.0.0.1:1\r\n{UPGRADE_HEADERS}\r\n");
    client.write_all(request.as_bytes()).await.unwrap();
    read_head(&mut client).await;
    let (notes, line) = why_no_websocket(&state).await;
    for text in [&notes, &line] {
        assert!(text.contains("Upstream connection failed: "), "{text}");
        assert!(text.contains("os error"), "{text}");
    }
    handle.abort();
}

// RFC 6455 asks for an `Upgrade` token in Connection, not for that value alone.
#[tokio::test]
async fn a_websocket_opens_when_connection_names_keep_alive_too() {
    const TEXT_FRAME: &[u8] = b"\x81\x05hello";
    let (_, mut client, _state, handle) = upgrade_answered_with(
        "websocket-keep-alive",
        |key| {
            let accept =
                tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
            let head = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: WebSocket\r\n\
                 Connection: keep-alive, Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\
                 Sec-WebSocket-Protocol: chat\r\n\r\n"
            );
            // The first message comes along with the head.
            vec![[head.as_bytes(), TEXT_FRAME].concat()]
        },
        false,
    )
    .await;
    let answered = read_head(&mut client).await;
    assert!(answered.starts_with("HTTP/1.1 101 "), "{answered}");
    assert_eq!(
        read_exactly(&mut client, TEXT_FRAME.len()).await,
        TEXT_FRAME
    );
    handle.abort();
}

// A server that names no subprotocol agrees to none, and the client decides
// whether it goes on. One that was not offered fails the handshake.
#[tokio::test]
async fn a_websocket_opens_when_the_server_names_no_subprotocol() {
    for (protocol, status) in [
        ("", "101 "),
        ("Sec-WebSocket-Protocol: superchat\r\n", "101 "),
        ("Sec-WebSocket-Protocol: other\r\n", "502 "),
    ] {
        let (_, mut client, _state, handle) = upgrade_answered_with(
            "websocket-no-subprotocol",
            |key| {
                let accept =
                    tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
                let head = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
                     Connection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n{protocol}\r\n"
                );
                vec![head.into_bytes()]
            },
            false,
        )
        .await;
        let answered = read_head(&mut client).await;
        assert!(
            answered.starts_with(&format!("HTTP/1.1 {status}")),
            "{protocol}: {answered}"
        );
        if protocol.is_empty() {
            assert!(!answered.to_lowercase().contains("sec-websocket-protocol"));
        }
        handle.abort();
    }
}

// The server here writes each answer before it reads the next message, and the
// client sends without waiting. One loop carried both ways: while it waited to
// send to the server it read nothing from it, and the server waited for that.
#[tokio::test]
async fn a_websocket_with_much_data_both_ways_does_not_hang() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    const MORE_THAN_THE_BUFFERS: usize = 8 * 1024 * 1024;
    let (_state, proxy, handle) = start_proxy("websocket-both-ways").await;
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = upstream.local_addr().unwrap();
    tokio::spawn(async move {
        let (socket, _) = upstream.accept().await.unwrap();
        let mut echo = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(Ok(message)) = echo.next().await {
            if message.is_binary() {
                echo.send(message).await.unwrap();
            }
        }
    });
    let tunnel = open_tunnel(proxy, target).await;
    let (socket, _) = tokio_tungstenite::client_async(format!("ws://{target}/live"), tunnel)
        .await
        .unwrap();
    let (mut sink, mut stream) = socket.split();
    let sending = tokio::spawn(async move {
        for index in 0..5u8 {
            sink.send(Message::binary(vec![index; MORE_THAN_THE_BUFFERS]))
                .await
                .unwrap();
        }
    });
    for index in 0..5u8 {
        let echo = tokio::time::timeout(Duration::from_secs(30), stream.next())
            .await
            .expect("the relay goes on")
            .unwrap()
            .unwrap();
        assert!(echo.into_data() == vec![index; MORE_THAN_THE_BUFFERS]);
    }
    sending.await.unwrap();
    handle.abort();
}

// The library takes 16 MiB in one frame if nobody says otherwise. An upload in a
// larger one ended the connection, and without Sniper it arrives.
#[tokio::test]
async fn a_websocket_frame_of_17_mib_goes_both_ways() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::{protocol::WebSocketConfig, Message};

    let takes_all = Some(WebSocketConfig::default().max_frame_size(None));
    let (_state, proxy, handle) = start_proxy("websocket-large-frame").await;
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = upstream.local_addr().unwrap();
    tokio::spawn(async move {
        let (socket, _) = upstream.accept().await.unwrap();
        let echo = tokio_tungstenite::accept_async_with_config(socket, takes_all);
        let mut echo = echo.await.unwrap();
        while let Some(Ok(message)) = echo.next().await {
            if message.is_binary() {
                echo.send(message).await.unwrap();
            }
        }
    });
    let tunnel = open_tunnel(proxy, target).await;
    let url = format!("ws://{target}/live");
    let socket = tokio_tungstenite::client_async_with_config(url, tunnel, takes_all);
    let (mut socket, _) = socket.await.unwrap();
    let frame = vec![7; 17 << 20];
    socket.send(Message::binary(frame.clone())).await.unwrap();
    let echo = tokio::time::timeout(Duration::from_secs(30), socket.next()).await;
    let echo = echo.expect("the frame comes back").unwrap().unwrap();
    assert!(echo.into_data() == frame);
    handle.abort();
}

// A full save rewrites all captured traffic: gigabytes on a large session. A
// WebSocket's frames and its end are in `websockets.journal` already, and a
// page with a heartbeat made Sniper rewrite that file every two seconds.
#[tokio::test]
async fn a_websocket_does_not_rewrite_the_saved_traffic() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let (state, proxy, handle) = start_proxy("websocket-save").await;
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = upstream.local_addr().unwrap();
    tokio::spawn(async move {
        let (socket, _) = upstream.accept().await.unwrap();
        let mut echo = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(Ok(message)) = echo.next().await {
            if message.is_text() {
                echo.send(message).await.unwrap();
            }
        }
    });
    state.persist_active_session().await.unwrap();
    let session = state.session().await;
    let saved = session.storage_dir().join("transactions.ndjson");
    let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    std::fs::File::options()
        .write(true)
        .open(&saved)
        .unwrap()
        .set_modified(old)
        .unwrap();

    let tunnel = open_tunnel(proxy, target).await;
    let (mut socket, _) = tokio_tungstenite::client_async(format!("ws://{target}/live"), tunnel)
        .await
        .unwrap();
    socket.send(Message::text("beat")).await.unwrap();
    assert_eq!(
        socket.next().await.unwrap().unwrap(),
        Message::text("beat"),
        "the relay carries the frame both ways"
    );
    socket.close(None).await.unwrap();
    let mut closed = false;
    for _ in 0..1_200 {
        let list = session.websockets.list(None).await;
        closed = list.first().is_some_and(|item| item.closed_at.is_some());
        if closed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(closed, "the relay records its end");
    let id = session.websockets.list(None).await[0].id.to_string();
    for title in ["Session opened", "Session closed"] {
        let about = logged(&session, title).await["about"].clone();
        let here = serde_json::json!({ "screen": "websockets", "id": id });
        assert_eq!(about, here, "{title}");
    }
    // Runs any full save that was asked for.
    let flushed = flush_pending_session_persists(state.as_ref()).await;

    assert_eq!(
        std::fs::metadata(&saved).unwrap().modified().unwrap(),
        old,
        "the saved traffic was written again"
    );
    flushed.unwrap();
    let reloaded = state.sessions.load_context(session.id()).unwrap();
    let id = reloaded.websockets.list(None).await[0].id;
    let record = reloaded.websockets.get(id).await.unwrap();
    assert!(record.closed_at.is_some());
    assert!(
        !record.notes.iter().any(|note| note.contains("restarted")),
        "the end came from the journal: {:?}",
        record.notes
    );
    let beats = record
        .frames
        .iter()
        .filter(|frame| frame.body_preview == "beat")
        .count();
    assert_eq!(beats, 2, "{:?}", record.frames);
    handle.abort();
}

/// Reads until the response holds `text`, or 30 seconds.
async fn read_until(stream: &mut TcpStream, text: &str) -> String {
    let mut read = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(30), async {
        let mut buffer = [0; 4096];
        while !String::from_utf8_lossy(&read).contains(text) {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(count) => read.extend_from_slice(&buffer[..count]),
            }
        }
    })
    .await;
    String::from_utf8_lossy(&read).into_owned()
}

async fn send_through(proxy: std::net::SocketAddr, request: String) -> TcpStream {
    let mut stream = TcpStream::connect(proxy).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    stream
}

fn plain_get(upstream: std::net::SocketAddr, path: &str) -> String {
    format!("GET http://{upstream}{path} HTTP/1.1\r\nHost: {upstream}\r\nConnection: close\r\n\r\n")
}

fn replace_rule(scope: &str, target: &str, search: &str, replace: &str) -> serde_json::Value {
    serde_json::json!({
        "id": uuid::Uuid::new_v4(), "enabled": true, "description": search, "scope": scope,
        "target": target, "search": search, "replace": replace,
        "regex": false, "case_sensitive": false,
    })
}

/// The rows of a session, once there are `count` of them.
async fn rows(state: &Arc<AppState>, count: usize) -> Vec<sniper::model::TransactionRecord> {
    let session = state.session().await;
    let mut listed = Vec::new();
    for _ in 0..1_500 {
        listed = session.store.list(&ListFilters::default()).await;
        if listed.len() >= count {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut records = Vec::new();
    for row in listed {
        records.push(session.store.get(row.id).await.unwrap());
    }
    records
}

// The row had each name in lower case, and Replay sent them so.
#[tokio::test]
async fn a_row_has_the_names_of_headers_as_the_client_wrote_them() {
    let (state, proxy, handle) = start_proxy("names-as-written").await;
    let address = answers_by_path(|_| "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".into()).await;
    let session = state.session().await;
    let names = |message: &sniper::model::MessageRecord| -> Vec<String> {
        message.headers.iter().map(|it| it.name.clone()).collect()
    };
    let request = |path: &str, more: &str| {
        format!(
            "GET http://{address}{path} HTTP/1.1\r\nHost: {address}\r\nUser-Agent: a\r\n\
             X-toKEN: b\r\nx-small: c\r\nx-Twice: 1\r\nX-Twice: 2\r\n{more}\r\n"
        )
    };
    let written = [
        "Host",
        "User-Agent",
        "X-toKEN",
        "x-small",
        "x-Twice",
        "X-Twice",
    ];
    const UPGRADE: &str = "Connection: Upgrade\r\nUpgrade: websocket\r\n\
        Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n";

    let mut client = send_through(proxy, request("/plain", "")).await;
    read_until(&mut client, "\r\n\r\n").await;
    let mut client = send_through(proxy, request("/socket", UPGRADE)).await;
    read_until(&mut client, "\r\n\r\n").await;
    // With what a rule changed, and what the client had sent.
    let rule = replace_rule("request", "header_value", "b", "changed");
    session
        .match_replace
        .replace_all(vec![serde_json::from_value(rule).unwrap()])
        .await;
    let mut client = send_through(proxy, request("/ruled", "")).await;
    read_until(&mut client, "\r\n\r\n").await;
    session.match_replace.replace_all(Vec::new()).await;
    // One that Intercept drops, and one whose client goes while it is held.
    let on = serde_json::json!({ "intercept_enabled": true, "intercept_scope_only": false });
    session
        .runtime
        .update(serde_json::from_value(on).unwrap())
        .await
        .unwrap();
    let held = || async {
        while session.intercepts.held().await == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let mut client = send_through(proxy, request("/dropped", "")).await;
    held().await;
    session.intercepts.drop_all().await;
    read_until(&mut client, "\r\n\r\n").await;
    let client = send_through(proxy, request("/gone", "")).await;
    held().await;
    drop(client);

    let rows = rows(&state, 5).await;
    assert_eq!(rows.len(), 5);
    for row in &rows {
        assert_eq!(names(&row.request)[..6], written, "{}", row.path);
    }
    let row = |path: &str| rows.iter().find(|row| row.path == path).unwrap();
    assert_eq!(names(&row("/socket").request)[8], "Sec-WebSocket-Key");
    let ruled = row("/ruled");
    assert_eq!(ruled.request.header_value("x-token"), Some("changed"));
    let original = ruled.original_request.as_ref().unwrap();
    assert_eq!(names(original), written);
    assert_eq!(original.header_value("x-token"), Some("b"));
    handle.abort();
}

// `printf ... | nc` says that it sends no more as soon as the request is out.
// hyper takes that for a client that left, and drops the request: before the
// server had it, nothing told that there was one.
#[tokio::test]
async fn a_client_that_leaves_right_after_its_request_leaves_one_row() {
    let (state, proxy, handle) = start_proxy("left-at-once").await;
    let session = state.session().await;
    // Answers nobody, and has a word when somebody asks.
    let site = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = site.local_addr().unwrap();
    let (asked, mut was_asked) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = site.accept().await {
            let asked = asked.clone();
            tokio::spawn(async move {
                let head = read_until(&mut socket, "\r\n\r\n").await;
                asked.send(head).unwrap();
                tokio::time::sleep(Duration::from_secs(60)).await;
            });
        }
    });
    const NOT_SENT: &str = "Not sent: the client's connection ended first.";
    const HELD: &str = "Not sent: the connection ended while Intercept held this request.";
    const SENT: &str = "The client's connection ended before the server's answer was read; the request may have reached the server.";
    let request = |line: &str, more: &str| format!("{line} HTTP/1.1\r\nHoST: {address}\r\n{more}");
    const UPGRADE: &str = "Connection: Upgrade\r\nUpgrade: websocket\r\n\
        Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";

    // Written and closed before Sniper reads any of it: Sniper runs on this
    // thread too, and on a busy machine the end of a connection can arrive after
    // the request.
    let both_arrive = || std::thread::sleep(Duration::from_millis(50));
    let at_once = [
        format!("GET http://{address}/plain"),
        "GET /named".to_string(),
        format!("GET ws://{address}/socket"),
    ];
    for line in at_once {
        let more = if line.contains("/socket") {
            UPGRADE
        } else {
            "\r\n"
        };
        let mut client = TcpStream::connect(proxy).await.unwrap();
        client
            .write_all(request(&line, more).as_bytes())
            .await
            .unwrap();
        client.shutdown().await.unwrap();
        both_arrive();
        let mut nothing = Vec::new();
        client.read_to_end(&mut nothing).await.unwrap();
    }
    // Sniper refuses these itself, and a poller has no row for each.
    let blocks = serde_json::json!({ "scope_patterns": ["127.0.0.1"], "block_out_of_scope": true });
    let blocks = serde_json::from_value(blocks).unwrap();
    session.runtime.update(blocks).await.unwrap();
    for path in ["/one", "/two"] {
        let poll = format!("GET {path} HTTP/1.1\r\nHost: out.example.com\r\n\r\n");
        let mut client = send_through(proxy, poll).await;
        client.shutdown().await.unwrap();
        both_arrive();
        let mut nothing = Vec::new();
        client.read_to_end(&mut nothing).await.unwrap();
    }
    let mut tunnel = open_tunnel(proxy, address).await;
    let inside = request("GET /tunnel", "\r\n");
    tunnel.write_all(inside.as_bytes()).await.unwrap();
    tunnel.shutdown().await.unwrap();
    both_arrive();

    // Later: when the server has it, and while Intercept holds it.
    let mut client = send_through(proxy, plain_get(address, "/sent")).await;
    let had = tokio::time::timeout(Duration::from_secs(30), was_asked.recv()).await;
    assert!(
        had.unwrap().unwrap().starts_with("GET /sent "),
        "no other got there"
    );
    client.shutdown().await.unwrap();
    let on = serde_json::json!({ "intercept_enabled": true, "intercept_scope_only": false });
    let on = serde_json::from_value(on).unwrap();
    session.runtime.update(on).await.unwrap();
    let mut client = send_through(proxy, plain_get(address, "/held")).await;
    while session.intercepts.held().await == 0 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    client.shutdown().await.unwrap();

    let told = [
        ("/held", HELD),
        ("/named", NOT_SENT),
        ("/plain", NOT_SENT),
        ("/sent", SENT),
        ("/socket", NOT_SENT),
        ("/tunnel", NOT_SENT),
    ];
    // And the CONNECT of the tunnel.
    rows(&state, told.len() + 1).await;
    // A second row for one of them would come now.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut rows = rows(&state, told.len() + 1).await;
    rows.retain(|row| row.method != "CONNECT");
    rows.sort_by(|one, other| one.path.cmp(&other.path));
    let had = rows.iter().map(|row| (&*row.path, &*row.notes[0]));
    assert_eq!(had.collect::<Vec<_>>(), told);
    for row in rows {
        assert_eq!(
            (row.status, &row.host),
            (None, &address.to_string()),
            "{}",
            row.path
        );
        let host = row.request.headers.iter().find(|it| it.value == row.host);
        let written = if ["/held", "/sent"].contains(&&*row.path) {
            "Host"
        } else {
            "HoST"
        };
        assert_eq!(host.unwrap().name, written, "{}", row.path);
        assert!(row.client_address.is_some(), "{}", row.path);
    }
    handle.abort();
}

#[tokio::test]
async fn a_replace_rule_leaves_event_streams_and_large_downloads_flowing() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = upstream.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = upstream.accept().await.unwrap();
            tokio::spawn(async move {
                let request = read_until(&mut socket, "\r\n\r\n").await;
                let (head, body) = match request.split(' ').nth(1).unwrap() {
                    "/events" => (
                        "Content-Type: text/event-stream\r\nTransfer-Encoding: chunked",
                        "d\r\ndata: world\n\n\r\n",
                    ),
                    "/large" => ("Content-Length: 73400320", "world"),
                    _ => ("Content-Length: 5", "world"),
                };
                let answer = format!("HTTP/1.1 200 OK\r\nConnection: close\r\nX-Policy: strict\r\n{head}\r\n\r\n{body}");
                let _ = socket.write_all(answer.as_bytes()).await;
                // The rest does not come: whoever waits for the end waits.
                tokio::time::sleep(Duration::from_secs(60)).await;
            });
        }
    });
    let (state, proxy, _serving) = start_proxy("replace-streams").await;
    let rules = |rules: Vec<serde_json::Value>| {
        rules
            .into_iter()
            .map(|rule| serde_json::from_value(rule).unwrap())
            .collect::<Vec<_>>()
    };
    let header = replace_rule("response", "header_value", "strict", "loose");
    let body = replace_rule("response", "body", "world", "there");
    let session = state.session().await;
    session
        .match_replace
        .replace_all(rules(vec![header.clone(), body]))
        .await;

    for path in ["/events", "/large"] {
        let mut stream = send_through(proxy, plain_get(address, path)).await;
        let answer = read_until(&mut stream, "world").await;
        assert!(answer.starts_with("HTTP/1.1 200 OK"), "{path}: {answer}");
        assert!(answer.contains("loose"), "{path}: {answer}");
        assert!(answer.contains("world"), "{path}: {answer}");
        drop(stream);
    }
    // A response that ends is read whole, for the rule on its body.
    let mut stream = send_through(proxy, plain_get(address, "/page")).await;
    let answer = read_until(&mut stream, "there").await;
    assert!(
        answer.contains("loose") && answer.contains("there"),
        "{answer}"
    );

    let records = rows(&state, 3).await;
    let row = |path: &str| records.iter().find(|row| row.path == path).unwrap();
    for path in ["/events", "/large", "/page"] {
        let policy = |message: &sniper::model::MessageRecord| {
            let mut headers = message.headers.iter();
            let found = headers.find(|header| header.name.eq_ignore_ascii_case("x-policy"));
            found.unwrap().value.clone()
        };
        assert_eq!(policy(row(path).response.as_ref().unwrap()), "loose");
        let original = row(path).original_response.as_ref();
        assert_eq!(policy(original.expect(path)), "strict", "{path}");
        let unread = row(path)
            .notes
            .iter()
            .any(|note| note.contains("rules for the body did not run"));
        assert_eq!(unread, path != "/page", "{path}: {:?}", row(path).notes);
    }

    // A rule on headers alone needs no body of any response.
    session.match_replace.replace_all(rules(vec![header])).await;
    let mut stream = send_through(proxy, plain_get(address, "/events")).await;
    let answer = read_until(&mut stream, "world").await;
    assert!(
        answer.contains("loose") && answer.contains("world"),
        "{answer}"
    );
    let _ = std::fs::remove_dir_all(&state.config.data_dir);
}

// Intercept took every answer whole before it could hold it. An event stream
// has no end to wait for, so the client got nothing and the queue stayed
// empty, and a download over the limit became a 502.
#[tokio::test]
async fn intercept_passes_on_what_it_cannot_hold_and_says_so() {
    const OVER_THE_LIMIT: usize = 65 * 1024 * 1024;
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = upstream.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = upstream.accept().await.unwrap();
            tokio::spawn(async move {
                let request = read_until(&mut socket, "\r\n\r\n").await;
                let path = request.split(' ').nth(1).unwrap().to_string();
                let (head, body) = match path.as_str() {
                    "/events" => (
                        "Content-Type: text/event-stream\r\nTransfer-Encoding: chunked",
                        "d\r\ndata: world\n\n\r\n",
                    ),
                    "/large" => ("Content-Length: 73400320", "world"),
                    "/no-length" => ("Content-Type: application/zip", ""),
                    _ => ("Content-Length: 5", "world"),
                };
                let answer =
                    format!("HTTP/1.1 200 OK\r\nConnection: close\r\n{head}\r\n\r\n{body}");
                let _ = socket.write_all(answer.as_bytes()).await;
                if path == "/no-length" {
                    let _ = socket.write_all(&vec![b'z'; OVER_THE_LIMIT]).await;
                    let _ = socket.shutdown().await;
                }
                // The rest does not come: whoever waits for the end waits.
                tokio::time::sleep(Duration::from_secs(60)).await;
            });
        }
    });
    let (state, proxy, _serving) = start_proxy("intercept-streams").await;
    let session = state.session().await;
    session
        .runtime
        .update(RuntimeSettingsUpdate {
            intercept_enabled: Some(true),
            intercept_scope_only: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    let ask = |path: &'static str| {
        let session = session.clone();
        async move {
            let stream = send_through(proxy, plain_get(address, path)).await;
            while session.intercepts.held().await == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            session.intercepts.forward_all().await;
            stream
        }
    };

    for path in ["/events", "/large"] {
        let mut stream = ask(path).await;
        let answer = read_until(&mut stream, "world").await;
        assert!(answer.starts_with("HTTP/1.1 200 OK"), "{path}: {answer}");
        assert!(answer.contains("world"), "{path}: {answer}");
    }
    // Only its bytes say that this one is over the limit.
    let mut stream = ask("/no-length").await;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.unwrap();
    assert!(answer.starts_with(b"HTTP/1.1 200 OK"));
    let sent = answer.iter().filter(|byte| **byte == b'z').count();
    assert_eq!(sent, OVER_THE_LIMIT + 1, "the z of application/zip too");
    // A response that ends is held.
    let mut stream = ask("/page").await;
    while session.response_intercepts.held().await == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    session.response_intercepts.forward_all().await;
    assert!(read_until(&mut stream, "world").await.contains("world"));

    let records = rows(&state, 4).await;
    for path in ["/events", "/large", "/no-length", "/page"] {
        let row = records.iter().find(|row| row.path == path).unwrap();
        assert_eq!(row.status, Some(200), "{path}");
        let told = row
            .notes
            .iter()
            .any(|note| note.contains("Intercept did not hold it"));
        assert_eq!(told, path != "/page", "{path}: {:?}", row.notes);
    }
    let _ = std::fs::remove_dir_all(&state.config.data_dir);
}

#[tokio::test]
async fn nothing_is_recorded_while_capture_is_paused() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = upstream.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = upstream.accept().await.unwrap();
            read_until(&mut socket, "\r\n\r\n").await;
            let refused =
                b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = socket.write_all(refused).await;
        }
    });
    let (state, proxy, _serving) = start_proxy("paused-rows").await;
    let session = state.session().await;
    let update = |capture: bool| RuntimeSettingsUpdate {
        http_capture_enabled: Some(capture),
        scope_patterns: Some(vec!["127.0.0.1".to_string()]),
        block_out_of_scope: Some(true),
        passthrough_hosts: Some(vec!["127.0.0.2".to_string()]),
        ..Default::default()
    };
    session.runtime.update(update(false)).await.unwrap();
    let outside = "GET http://outside.example.com/ HTTP/1.1\r\nHost: outside.example.com\r\nConnection: close\r\n\r\n";
    let requests = [
        outside.to_string(),
        // Two Host headers are refused.
        format!("GET http://{address}/ HTTP/1.1\r\nHost: {address}\r\nHost: a.example.com\r\nConnection: close\r\n\r\n"),
        format!("GET http://{address}/socket HTTP/1.1\r\nHost: {address}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"),
        format!("CONNECT {address} HTTP/1.1\r\nHost: {address}\r\n\r\n"),
        "CONNECT user@127.0.0.1:1 HTTP/1.1\r\nHost: 127.0.0.1:1\r\n\r\n".to_string(),
    ];
    for request in requests {
        let mut stream = send_through(proxy, request.clone()).await;
        let answer = read_until(&mut stream, "\r\n\r\n").await;
        assert!(answer.starts_with("HTTP/1.1 "), "{request}: {answer}");
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let listed: Vec<_> = rows(&state, 0)
        .await
        .iter()
        .map(|row| (row.method.clone(), row.path.clone()))
        .collect();
    assert_eq!(listed, []);

    // A refusal is listed once for a host. One that nobody could see is not it.
    session.runtime.update(update(true)).await.unwrap();
    let mut stream = send_through(proxy, outside.to_string()).await;
    read_until(&mut stream, "\r\n\r\n").await;
    assert_eq!(rows(&state, 1).await.len(), 1);
    let _ = std::fs::remove_dir_all(&state.config.data_dir);
}

#[tokio::test]
async fn a_request_that_a_rule_makes_unsendable_is_listed() {
    let (state, proxy, _serving) = start_proxy("unsendable").await;
    let session = state.session().await;
    let rule = replace_rule("request", "path", "/orders", "/or ders");
    session
        .match_replace
        .replace_all(vec![serde_json::from_value(rule).unwrap()])
        .await;
    for upgrade in ["", "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n"] {
        let request = format!("GET http://127.0.0.1:9/orders HTTP/1.1\r\nHost: 127.0.0.1:9\r\n{upgrade}\r\n");
        let mut stream = send_through(proxy, request).await;
        let answer = read_until(&mut stream, "\r\n\r\n").await;
        assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
    }
    let records = rows(&state, 2).await;
    assert_eq!(records.len(), 2);
    for record in records {
        assert_eq!((record.status, &*record.path), (Some(400), "/or ders"));
        assert_eq!(
            record.notes[0],
            "Replace rule applied to the request: /orders"
        );
        assert!(
            record.notes[1].contains("Proxy rejected request"),
            "{:?}",
            record.notes
        );
    }
    let _ = std::fs::remove_dir_all(&state.config.data_dir);
}

#[tokio::test]
async fn a_read_that_meets_a_closing_connection_is_sent_again() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = upstream.local_addr().unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let told = seen.clone();
    // Each connection answers one request and hangs up on the second.
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = upstream.accept().await.unwrap();
            let told = told.clone();
            tokio::spawn(async move {
                let keep = |request: String| {
                    let line = request.lines().next().unwrap_or_default().to_string();
                    told.lock().unwrap().push(line);
                };
                keep(read_until(&mut socket, "\r\n\r\n").await);
                let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nworld";
                let _ = socket.write_all(answer).await;
                keep(read_until(&mut socket, "\r\n\r\n").await);
            });
        }
    });
    let (state, proxy, _serving) = start_proxy("closing-connection").await;
    // Also with Intercept on, which reads each response whole.
    let session = state.session().await;
    session
        .intercept_rules
        .upsert(InterceptRule {
            id: uuid::Uuid::new_v4(),
            enabled: true,
            scope: InterceptScope::Response,
            host_pattern: String::new(),
            path_pattern: String::new(),
            method_filter: Vec::new(),
        })
        .await;
    let held = session.clone();
    tokio::spawn(async move {
        loop {
            held.response_intercepts.forward_all().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    for intercepts in [false, true] {
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                intercept_enabled: Some(intercepts),
                intercept_scope_only: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        for (path, method, status) in [
            ("/first", "GET", "200"),
            ("/second", "GET", "200"),
            ("/third", "POST", "502"),
        ] {
            let request = plain_get(address, path).replacen("GET", method, 1);
            let mut stream = send_through(proxy, request).await;
            let answer = read_until(&mut stream, "\r\n\r\n").await;
            assert!(
                answer.starts_with(&format!("HTTP/1.1 {status}")),
                "{intercepts} {path}: {answer}"
            );
            // The connection goes back to the pool when the body is read.
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let posts =
            |seen: &Vec<String>| seen.iter().filter(|line| line.starts_with("POST")).count();
        assert_eq!(
            posts(&seen.lock().unwrap()),
            1,
            "{:?}",
            seen.lock().unwrap()
        );
        seen.lock().unwrap().clear();
    }
    let records = rows(&state, 6).await;
    let again = records
        .iter()
        .filter(|row| row.notes.iter().any(|note| note.contains("sent again")));
    assert_eq!(
        again.map(|row| &*row.path).collect::<Vec<_>>(),
        ["/second", "/second"]
    );
    let _ = std::fs::remove_dir_all(&state.config.data_dir);
}
