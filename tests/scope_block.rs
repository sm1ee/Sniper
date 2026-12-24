//! "Block out-of-scope requests", on every way out of a session. Scope holds
//! `localhost`; the same loopback server under `127.0.0.1` is outside it, and
//! counts who connects.
use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use serde_json::{json, Value};
use sniper::{config::AppConfig, proxy::serve_proxy, state::AppState, store::ListFilters};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
};
use uuid::Uuid;

struct Bench {
    state: Arc<AppState>,
    session_id: Uuid,
    proxy: SocketAddr,
    api: String,
    client: reqwest::Client,
    port: u16,
    connections: Arc<AtomicUsize>,
}

impl Bench {
    async fn new() -> Self {
        let state = Arc::new(
            AppState::new(AppConfig {
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 200,
                max_transaction_entries: 200,
                body_preview_bytes: 4096,
                data_dir: std::env::temp_dir()
                    .join(format!("sniper-test-scope-block-{}", Uuid::new_v4())),
            })
            .unwrap(),
        );
        let session_id = state.session().await.id();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        let serving = state.clone();
        tokio::spawn(async move { serve_proxy(listener, serving).await.unwrap() });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let app = sniper::api::router(state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = upstream.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let counted = connections.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = upstream.accept().await.unwrap();
                counted.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut request = [0; 4096];
                    let _ = socket.read(&mut request).await;
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nworld",
                        )
                        .await;
                });
            }
        });
        Self {
            state,
            session_id,
            proxy,
            api,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            port,
            connections,
        }
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let response = self
            .client
            .post(format!("{}{path}", self.api))
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let text = response.text().await.unwrap();
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn settings(&self, mut change: Value) -> Value {
        change["session_id"] = json!(self.session_id);
        let (status, saved) = self.post("/api/runtime", change).await;
        assert_eq!(status, 200, "{saved}");
        saved
    }

    /// A Scope of `localhost`, blocking. A host outside does not get in where
    /// Connect elsewhere leads it to a server that is inside.
    async fn blocking() -> Self {
        let bench = Self::new().await;
        let led = json!([{ "host": "127.0.0.1", "server": "localhost" }]);
        bench
            .settings(json!({
                "scope_patterns": ["localhost"], "block_out_of_scope": true,
                "connect_elsewhere": led,
            }))
            .await;
        bench
    }

    async fn proxied(&self, host: &str, path: &str, extra: &str) -> String {
        let target = format!("{host}:{}", self.port);
        let mut stream = TcpStream::connect(self.proxy).await.unwrap();
        stream
            .write_all(
                format!("GET http://{target}{path} HTTP/1.1\r\nHost: {target}\r\n{extra}\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        read_all(&mut stream).await
    }

    async fn connect(&self, host: &str) -> (TcpStream, String) {
        let target = format!("{host}:{}", self.port);
        let mut stream = TcpStream::connect(self.proxy).await.unwrap();
        stream
            .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }
        (stream, String::from_utf8(head).unwrap())
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// Method, scheme, host, path and status of each row.
    async fn rows(&self) -> Vec<(String, String, String, String, Option<u16>)> {
        self.state
            .session()
            .await
            .store
            .list(&ListFilters::default())
            .await
            .into_iter()
            .map(|row| (row.method, row.scheme, row.host, row.path, row.status))
            .collect()
    }

    async fn events(&self, title: &str) -> Vec<String> {
        self.state
            .session()
            .await
            .event_log
            .snapshot(None)
            .await
            .into_iter()
            .filter(|entry| entry.title == title)
            .map(|entry| entry.message)
            .collect()
    }
}

async fn read_all(stream: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> String {
    let mut bytes = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(30), stream.read_to_end(&mut bytes))
        .await
        .expect("the answer ends");
    String::from_utf8_lossy(&bytes).into_owned()
}

const CLOSE: &str = "Connection: close\r\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proxied_request_outside_scope_is_answered_here_and_listed_once() {
    let bench = Bench::new().await;
    // Off until somebody turns it on, and with no Scope set there is no
    // outside.
    let saved = bench
        .settings(json!({"scope_patterns": ["localhost"]}))
        .await;
    assert_eq!(saved["block_out_of_scope"], false);
    assert!(bench
        .proxied("127.0.0.1", "/off", CLOSE)
        .await
        .contains("world"));
    let saved = bench
        .settings(json!({"scope_patterns": [], "block_out_of_scope": true}))
        .await;
    assert_eq!(saved["block_out_of_scope"], true);
    assert!(bench
        .proxied("127.0.0.1", "/unset", CLOSE)
        .await
        .contains("world"));
    assert_eq!(bench.connections(), 2);

    bench
        .settings(json!({"scope_patterns": ["localhost"]}))
        .await;
    for path in ["/a", "/b?q=1"] {
        let answer = bench.proxied("127.0.0.1", path, CLOSE).await;
        assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
        assert!(answer.contains("127.0.0.1 is out of scope"), "{answer}");
    }
    assert_eq!(bench.connections(), 2, "nothing was sent");
    assert!(bench
        .proxied("localhost", "/in", CLOSE)
        .await
        .contains("world"));
    // Sniper's own page is not a target.
    let own = {
        let mut stream = TcpStream::connect(bench.proxy).await.unwrap();
        stream
            .write_all(b"GET http://sniper/ HTTP/1.1\r\nHost: sniper\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        read_all(&mut stream).await
    };
    assert!(own.starts_with("HTTP/1.1 200"), "{own}");

    let blocked = |rows: Vec<(String, String, String, String, Option<u16>)>| {
        rows.into_iter()
            .filter(|row| row.4 == Some(403))
            .map(|row| row.3)
            .collect::<Vec<_>>()
    };
    assert_eq!(blocked(bench.rows().await), ["/a"], "one row for the host");

    // An excluded host is outside, with no include pattern too. A changed
    // Scope is a new answer, so it is listed again.
    bench
        .settings(json!({"scope_patterns": [], "excluded_scope_patterns": ["127.0.0.1"]}))
        .await;
    let answer = bench.proxied("127.0.0.1", "/c", CLOSE).await;
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    let mut rows = blocked(bench.rows().await);
    rows.sort();
    assert_eq!(rows, ["/a", "/c"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tunnel_outside_scope_reaches_nobody() {
    let bench = Bench::blocking().await;

    // HTTPS that Sniper decrypts: the tunnel ends here, so the browser can be
    // told and History shows the whole request.
    let (stream, head) = bench.connect("127.0.0.1").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(bench.state.certificates.root_der_bytes().to_vec().into())
        .unwrap();
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let mut tls = connector
        .connect("127.0.0.1".try_into().unwrap(), stream)
        .await
        .unwrap();
    tls.write_all(
        format!(
            "GET /secure HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            bench.port
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let answer = read_all(&mut tls).await;
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    assert!(bench
        .rows()
        .await
        .iter()
        .any(|row| row.1 == "https" && row.3 == "/secure" && row.4 == Some(403)));

    // No HTTP inside the TLS, and no TLS at all: the bytes have nowhere to go.
    let (stream, _) = bench.connect("127.0.0.1").await;
    let mut tls = connector
        .connect("127.0.0.1".try_into().unwrap(), stream)
        .await
        .unwrap();
    tls.write_all(&[0, 1, 2, 3, 4, 5, 6, 7]).await.unwrap();
    assert_eq!(read_all(&mut tls).await, "");
    let (mut stream, head) = bench.connect("127.0.0.1").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    stream.write_all(&[0, 1, 2, 3, 4, 5, 6, 7]).await.unwrap();
    assert_eq!(read_all(&mut stream).await, "");

    // A passthrough tunnel is never read, so it is refused before it opens.
    bench
        .settings(json!({"passthrough_hosts": ["127.0.0.1"]}))
        .await;
    for _ in 0..2 {
        let (_, head) = bench.connect("127.0.0.1").await;
        assert!(head.starts_with("HTTP/1.1 403"), "{head}");
    }
    assert_eq!(bench.connections(), 0, "nothing was dialled");
    // The History screen hides CONNECT rows, so the Event log says it: once
    // for a host, whichever tunnel it was.
    let events = bench.events("Blocked out of scope").await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].starts_with("127.0.0.1 is out of scope"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_websocket_outside_scope_is_not_opened() {
    let bench = Bench::blocking().await;
    let answer = bench
        .proxied(
            "127.0.0.1",
            "/socket",
            "Connection: Upgrade, close\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n",
        )
        .await;
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");

    bench
        .settings(json!({"excluded_scope_patterns": ["pay.example.com"]}))
        .await;
    for (host, header, refused) in [
        ("127.0.0.1", "127.0.0.1", "127.0.0.1"),
        ("localhost", "pay.example.com", "pay.example.com"),
    ] {
        let id = Uuid::new_v4();
        let (status, body) = bench
            .post(
                "/api/replay/ws-connect",
                json!({
                    "session_id": bench.session_id, "id": id, "scheme": "ws",
                    "host": host, "port": bench.port, "path": "/socket",
                    "headers": [{"name": "Host", "value": header}],
                }),
            )
            .await;
        assert!(status < 300, "{status} {body}");
        let mut snapshot = Value::Null;
        for _ in 0..1_500 {
            snapshot = bench
                .client
                .get(format!(
                    "{}/api/replay/ws-snapshot/{id}?session_id={}",
                    bench.api, bench.session_id
                ))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if snapshot["error"].is_string() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            snapshot["error"]
                .as_str()
                .is_some_and(|error| error.contains(&format!("{refused} is out of scope"))),
            "{snapshot}"
        );
    }
    assert_eq!(bench.connections(), 0);
}

// Replay's path is the Fuzzer's, Sequence's and the agent's too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replay_is_judged_by_where_it_connects() {
    let bench = Bench::blocking().await;
    let port = bench.port;
    let send = |host: &str, header: &str, target: Option<Value>| {
        let request = json!({
            "method": "GET", "scheme": "http", "host": format!("{host}:{port}"), "path": "/",
            "headers": [{"name": "Host", "value": header}],
            "body": "", "body_encoding": "utf8", "preview_truncated": false,
        });
        bench.post(
            "/api/replay/send",
            json!({"session_id": bench.session_id, "request": request, "target": target}),
        )
    };
    let (status, body) = send("127.0.0.1", "127.0.0.1", None).await;
    assert_eq!(status, 400, "{body}");
    assert!(body["error"]
        .as_str()
        .unwrap()
        .contains("127.0.0.1 is out of scope"));
    // The target field connects elsewhere, whatever the request names.
    let elsewhere = json!({"host": "127.0.0.1", "port": port.to_string(), "scheme": "http"});
    let (status, body) = send("localhost", "localhost", Some(elsewhere)).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(bench.connections(), 0);
    // A foreign Host header sent to a host in Scope is an ordinary test.
    let (status, body) = send("localhost", "other.example.com", None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(bench.connections(), 1);
    // One that Out of scope names leads to that host behind the same address,
    // and so does the name a target field stands in for.
    bench
        .settings(json!({"excluded_scope_patterns": ["pay.example.com"]}))
        .await;
    let inside = json!({"host": "localhost", "port": port.to_string(), "scheme": "http"});
    for (host, header, target) in [
        ("localhost", "pay.example.com:8080", None),
        ("pay.example.com", "localhost", Some(inside)),
    ] {
        let (status, body) = send(host, header, target).await;
        assert_eq!(status, 400, "{body}");
        assert!(body.to_string().contains("pay.example.com is out of scope"));
    }
    // A request goes out as it is written, and a server reads these as Host too.
    for (path, name) in [
        ("http://pay.example.com/a", "Host"),
        ("/", "Host "),
        ("/", "host\t"),
    ] {
        let host = if path == "/" {
            "pay.example.com"
        } else {
            "localhost"
        };
        let request = json!({
            "method": "GET", "scheme": "http", "host": format!("localhost:{port}"), "path": path,
            "headers": [{"name": "Host", "value": "localhost"}, {"name": name, "value": host}],
            "body": "", "body_encoding": "utf8", "preview_truncated": false,
        });
        let payload = json!({"session_id": bench.session_id, "request": request});
        let (status, body) = bench.post("/api/replay/send", payload).await;
        assert_eq!(status, 400, "{body}");
        assert!(body.to_string().contains("pay.example.com is out of scope"));
    }
    assert_eq!(bench.connections(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_or_a_fetch_outside_scope_does_not_start() {
    let bench = Bench::blocking().await;
    let outside = format!("http://127.0.0.1:{}/", bench.port);
    let (status, body) = bench
        .post(
            "/api/recon/jobs",
            json!({"session_id": bench.session_id, "target_url": outside, "sources": ["crawler"]}),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("127.0.0.1 is out of scope"));
    let (status, body) = bench
        .post(
            "/api/templates/scans",
            json!({
                "session_id": bench.session_id, "targets": [outside],
                "filter": {}, "preview": true,
            }),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("127.0.0.1 is out of scope"));

    let mut ui = bench.state.ui_settings.snapshot().await;
    ui.display_settings.render_resources = true;
    bench.state.ui_settings.replace_snapshot(ui).await.unwrap();
    let response = bench
        .client
        .get(format!("{}/api/render-resource", bench.api))
        .query(&[
            ("url", format!("{outside}a.png")),
            ("session_id", bench.session_id.to_string()),
        ])
        .send()
        .await
        .unwrap();
    assert!(!response.status().is_success());
    assert_eq!(bench.connections(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_outside_scope_says_so_in_tcp_history() {
    let bench = Bench::blocking().await;
    let target = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target_port = target.local_addr().unwrap().port();
    let (tcp_port, udp_port) = {
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        (
            tcp.local_addr().unwrap().port(),
            udp.local_addr().unwrap().port(),
        )
    };
    for listener in [
        json!({"local_port": tcp_port, "target_port": bench.port}),
        json!({"local_port": udp_port, "target_port": target_port, "protocol": "udp"}),
    ] {
        let mut settings: Value = listener;
        settings["target_host"] = json!("127.0.0.1");
        let (status, body) = bench
            .post(
                &format!("/api/tcp/listeners?session_id={}", bench.session_id),
                json!({"enabled": true, "settings": settings}),
            )
            .await;
        assert_eq!(status, 200, "{body}");
    }
    let mut stream = TcpStream::connect(("127.0.0.1", tcp_port)).await.unwrap();
    let _ = stream.write_all(b"hello").await;
    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    client
        .send_to(b"hello", ("127.0.0.1", udp_port))
        .await
        .unwrap();

    let session = bench.state.session().await;
    let mut failures = Vec::new();
    for _ in 0..1_500 {
        failures = session
            .tcp_capture
            .summaries()
            .await
            .into_iter()
            .filter(|record| record.ended_at.is_some())
            .map(|record| serde_json::to_value(record.failure).unwrap())
            .collect();
        if failures.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(failures, [json!("outside_scope"), json!("outside_scope")]);
    assert_eq!(bench.connections(), 0);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), target.recv_from(&mut [0; 16]))
            .await
            .is_err(),
        "no datagram left"
    );
}
