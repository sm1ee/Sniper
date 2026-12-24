//! What a person writes in a request is what the server receives, over
//! HTTP/1.x: a request smuggling test is made of the bytes that an HTTP client
//! puts right or refuses.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use rcgen::generate_simple_self_signed;
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    ServerConfig,
};
use sniper::{
    config::AppConfig,
    fuzzer::{start_attack, FuzzerAttackOptions, FuzzerAttackRecord, FuzzerAttackType},
    intercept::{InterceptRule, InterceptScope},
    model::{EditableRequest, HeaderRecord, RequestTargetOverride, TransactionRecord},
    proxy::{send_replay_request, serve_proxy, try_send_replay_request_for_session, SentFrom},
    runtime::RuntimeSettingsUpdate,
    sequence::{run_sequence, SequenceDefinition, SequenceStep},
    session::SessionContext,
    state::AppState,
    upstream_proxy::UpstreamProxy,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

const NO_HOST: &str = "no Host";

/// Requests as they are written, `{host}` being the server's address.
const CASES: &[(&str, &str)] = &[
    ("header names and order", "GET /x HTTP/1.1\r\nx-b: 1\r\nHOST: {host}\r\nX-CustomName: 2\r\naccept: */*\r\nX-A: 3\r\n\r\n"),
    ("two Content-Length", "POST /x HTTP/1.1\r\nHost: {host}\r\nContent-Length: 5\r\nContent-Length: 3\r\n\r\nhello"),
    ("two Host", "GET /x HTTP/1.1\r\nHost: {host}\r\nHost: example.com\r\n\r\n"),
    ("two Cookie", "GET /x HTTP/1.1\r\nHost: {host}\r\nCookie: a=1\r\nX-Between: 1\r\nCookie: b=2\r\n\r\n"),
    ("a space before the colon", "GET /x HTTP/1.1\r\nHost: {host}\r\nX-Odd : 1\r\n\r\n"),
    ("an empty value", "GET /x HTTP/1.1\r\nHost: {host}\r\nX-Empty: \r\n\r\n"),
    ("spaces around a value", "GET /x HTTP/1.1\r\nHost: {host}\r\nX-Spaced:   a  \r\n\r\n"),
    ("a value that is not ASCII", "GET /x HTTP/1.1\r\nHost: {host}\r\nX-Word: caf\u{e9}\r\n\r\n"),
    (NO_HOST, "GET /x HTTP/1.1\r\nX-A: 1\r\n\r\n"),
    ("another Host", "GET /x HTTP/1.1\r\nHost: example.com\r\n\r\n"),
    ("Content-Length too short", "POST /x HTTP/1.1\r\nHost: {host}\r\nContent-Length: 3\r\n\r\nhello"),
    ("Content-Length too long", "POST /x HTTP/1.1\r\nHost: {host}\r\nContent-Length: 50\r\n\r\nhello"),
    ("Content-Length: +5", "POST /x HTTP/1.1\r\nHost: {host}\r\nContent-Length: +5\r\n\r\nhello"),
    ("Content-Length:  5", "POST /x HTTP/1.1\r\nHost: {host}\r\nContent-Length:  5\r\n\r\nhello"),
    ("chunked", "POST /x HTTP/1.1\r\nHost: {host}\r\nTransfer-Encoding: chunked\r\n\r\n5;x=1\r\nhello\r\n0\r\n\r\n"),
    ("xchunked", "POST /x HTTP/1.1\r\nHost: {host}\r\nTransfer-Encoding: xchunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n"),
    ("chunked twice", "POST /x HTTP/1.1\r\nHost: {host}\r\nTransfer-Encoding: chunked\r\nTransfer-encoding: identity, chunked\r\n\r\n0\r\n\r\n"),
    ("Transfer-Encoding : chunked", "POST /x HTTP/1.1\r\nHost: {host}\r\nTransfer-Encoding : chunked\r\n\r\n0\r\n\r\n"),
    ("Content-Length and chunked", "POST /x HTTP/1.1\r\nHost: {host}\r\nContent-Length: 6\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\nG"),
    ("a method in lower case", "get /x HTTP/1.1\r\nHost: {host}\r\n\r\n"),
    ("a method of its own", "PWN /x HTTP/1.1\r\nHost: {host}\r\n\r\n"),
    ("a target in absolute form", "GET http://example.com/x HTTP/1.1\r\nHost: {host}\r\n\r\n"),
    ("the target *", "OPTIONS * HTTP/1.1\r\nHost: {host}\r\n\r\n"),
    ("the target //x", "GET //x/../y HTTP/1.1\r\nHost: {host}\r\n\r\n"),
    ("a target with < > \" and spaces", "GET /<b> \"c\"?d=<e> f HTTP/1.1\r\nHost: {host}\r\n\r\n"),
    ("a target with a fragment", "GET /x#y HTTP/1.1\r\nHost: {host}\r\n\r\n"),
    ("a target without a slash", "GET @example.com/x HTTP/1.1\r\nHost: {host}\r\n\r\n"),
    ("HTTP/1.0", "GET /x HTTP/1.0\r\nHost: {host}\r\nConnection: keep-alive\r\n\r\n"),
    ("a body on GET", "GET /x HTTP/1.1\r\nHost: {host}\r\nContent-Length: 5\r\n\r\nhello"),
    ("headers of the connection", "GET /x HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade, X-Hop, HTTP2-Settings\r\nUpgrade: h2c\r\nHTTP2-Settings: AAMAAABkAAQAAP__\r\nX-Hop: 1\r\nTE: trailers\r\nKeep-Alive: timeout=5\r\nProxy-Connection: close\r\n\r\n"),
];

/// What a server does with a connection: wait for these bytes, or for no more
/// to come, then say these and hang up.
#[derive(Clone, Default)]
struct Script {
    wanted: Vec<u8>,
    answer: Vec<u8>,
}

const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
const OK_AND_MORE: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";

#[derive(Clone)]
struct Origin {
    addr: SocketAddr,
    script: Arc<Mutex<Script>>,
    came: Arc<Mutex<Vec<String>>>,
}

impl Origin {
    async fn start() -> Self {
        Self::listen(None).await
    }

    /// Over TLS, offering `alpn`.
    async fn over_tls(alpn: &[&str]) -> Self {
        let certificate = generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(certificate.cert.der().to_vec())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                    certificate.key_pair.serialize_der(),
                )),
            )
            .unwrap();
        config.alpn_protocols = alpn.iter().map(|name| name.as_bytes().to_vec()).collect();
        Self::listen(Some(TlsAcceptor::from(Arc::new(config)))).await
    }

    async fn listen(tls: Option<TlsAcceptor>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = Self {
            addr: listener.local_addr().unwrap(),
            script: Arc::default(),
            came: Arc::default(),
        };
        let kept = origin.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (kept, tls) = (kept.clone(), tls.clone());
                tokio::spawn(async move {
                    match tls {
                        Some(tls) => kept.serve(tls.accept(stream).await.unwrap()).await,
                        None => kept.serve(stream).await,
                    }
                });
            }
        });
        origin
    }

    async fn serve(&self, mut stream: impl AsyncRead + AsyncWrite + Unpin) {
        let Script { wanted, answer } = self.script.lock().unwrap().clone();
        let mut came = Vec::new();
        while came != wanted {
            let more = tokio::time::timeout(Duration::from_secs(3), stream.read_buf(&mut came));
            if !matches!(more.await, Ok(Ok(1..))) {
                break;
            }
        }
        let came = String::from_utf8_lossy(&came).into_owned();
        self.came.lock().unwrap().push(came);
        let _ = stream.write_all(&answer).await;
        let _ = stream.shutdown().await;
    }

    fn expect(&self, wanted: &str, answer: &[u8]) {
        *self.script.lock().unwrap() = Script {
            wanted: wanted.into(),
            answer: answer.into(),
        };
    }

    /// What each connection carried since the last call.
    fn came(&self) -> Vec<String> {
        std::mem::take(&mut self.came.lock().unwrap())
    }

    /// Sends every request to this server, whatever `Host` it names.
    fn as_target(&self) -> Option<RequestTargetOverride> {
        Some(RequestTargetOverride {
            scheme: "http".into(),
            host: "127.0.0.1".into(),
            port: self.addr.port().to_string(),
        })
    }
}

fn state(name: &str) -> Arc<AppState> {
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 200,
        max_transaction_entries: 200,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!("sniper-test-{name}-{}", Uuid::new_v4())),
    };
    Arc::new(AppState::new(config).unwrap())
}

/// Turns "Update Content-Length after a body edit" off.
async fn keep_lengths(state: &AppState) {
    let mut settings = state.ui_settings.snapshot().await;
    settings.auto_content_length = false;
    state.ui_settings.replace_snapshot(settings).await.unwrap();
}

/// The request as the editors keep it, and its version.
fn read(text: &str, host: &str) -> (EditableRequest, String) {
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let mut lines = head.split("\r\n");
    let (line, version) = lines.next().unwrap().rsplit_once(' ').unwrap();
    let (method, path) = line.split_once(' ').unwrap();
    let headers = lines
        .map(|line| line.split_once(':').unwrap())
        .map(|(name, value)| HeaderRecord {
            name: name.into(),
            value: value.strip_prefix(' ').unwrap_or(value).into(),
        })
        .collect();
    let request = EditableRequest {
        scheme: "http".into(),
        host: host.into(),
        method: method.into(),
        path: path.into(),
        headers,
        body: body.into(),
        body_encoding: Default::default(),
        preview_truncated: false,
    };
    (request, version.into())
}

async fn replay(
    state: &Arc<AppState>,
    request: &EditableRequest,
    version: Option<String>,
) -> anyhow::Result<TransactionRecord> {
    send_replay_request(state.clone(), request.clone(), None, None, version).await
}

#[tokio::test]
async fn replay_sends_a_request_as_written() {
    let origin = Origin::start().await;
    let state = state("written-replay");
    for (what, text) in CASES {
        let text = text.replace("{host}", &origin.addr.to_string());
        let (request, version) = read(&text, &origin.addr.to_string());
        origin.expect(&text, OK);
        let row = replay(&state, &request, Some(version))
            .await
            .unwrap_or_else(|error| panic!("{what}: {error}"));
        assert_eq!(origin.came(), [text], "{what}");
        assert_eq!(row.status, Some(200), "{what}");
        // The row is what was sent, and says nothing went out changed.
        assert_eq!(row.request.headers, request.headers, "{what}");
        assert_eq!(row.path, request.path, "{what}");
        let notes = row.notes.join(" ");
        assert!(!notes.contains("Transfer-Encoding"), "{what}: {notes}");
        let wrong = ["too short", "too long", "two Content-Length"];
        let wrong = wrong.iter().any(|wrong| what.contains(wrong));
        assert_eq!(notes.contains("over a body of"), wrong, "{what}: {notes}");
        let unnamed = notes.contains("No Host header");
        assert_eq!(unnamed, *what == NO_HOST, "{what}: {notes}");
    }
}

/// A proxy on which Intercept holds every request, and no answer.
async fn proxy_that_holds(state: &Arc<AppState>) -> SocketAddr {
    let session = state.session().await;
    let holds = RuntimeSettingsUpdate {
        intercept_enabled: Some(true),
        intercept_scope_only: Some(false),
        ..Default::default()
    };
    session.runtime.update(holds).await.unwrap();
    let requests = InterceptRule {
        id: Uuid::new_v4(),
        enabled: true,
        scope: InterceptScope::Request,
        host_pattern: String::new(),
        path_pattern: String::new(),
        method_filter: Vec::new(),
    };
    session.intercept_rules.upsert(requests).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve_proxy(listener, state.clone()));
    addr
}

/// Asks the proxy for a page of the request's host, edits what is held into
/// the request, and gives what the client got.
async fn send_held(
    state: &Arc<AppState>,
    proxy: SocketAddr,
    request: &EditableRequest,
    by_agent: bool,
) -> String {
    send_held_with(state, proxy, "Connection: close", request, by_agent).await
}

/// The same of a client whose request has these `headers` too.
async fn send_held_with(
    state: &Arc<AppState>,
    proxy: SocketAddr,
    headers: &'static str,
    request: &EditableRequest,
    by_agent: bool,
) -> String {
    let session = state.session().await;
    let host = request.host.clone();
    let client = tokio::spawn(async move {
        let mut stream = TcpStream::connect(proxy).await.unwrap();
        let page = format!("GET http://{host}/held HTTP/1.1\r\nHost: {host}\r\n{headers}\r\n\r\n");
        stream.write_all(page.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        let read = stream.read_to_end(&mut answer);
        let _ = tokio::time::timeout(Duration::from_secs(20), read).await;
        String::from_utf8_lossy(&answer).into_owned()
    });
    while session.intercepts.held().await == 0 {
        assert!(!client.is_finished(), "{}", client.await.unwrap());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let id = session.intercepts.list().await[0].id;
    let queue = &session.intercepts;
    let edited = queue.forward_from(id, request.clone(), true, by_agent, Vec::new());
    edited.await.unwrap();
    client.await.unwrap()
}

// What the editor of Intercept shows went through an HTTP client, which put it
// right: the same text gave another request than from Replay.
#[tokio::test]
async fn an_edited_held_request_goes_out_as_written() {
    let origin = Origin::start().await;
    let state = state("written-held");
    let proxy = proxy_that_holds(&state).await;
    let session = state.session().await;
    let mut changed = Vec::new();
    for (what, text) in CASES {
        let text = text.replace("{host}", &origin.addr.to_string());
        let (request, version) = read(&text, &origin.addr.to_string());
        // What is held says no version: it goes out in the client's.
        let wanted = text.replacen(&version, "HTTP/1.1", 1);
        origin.expect(&wanted, OK);
        let answer = send_held(&state, proxy, &request, false).await;
        // The row of an answer that passes on as it comes is made at its end.
        while session.store.is_empty().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let row = session.store.snapshot(None).await.pop().unwrap();
        session.store.delete_all().await.unwrap();
        let came = origin.came();
        let listed = (&row.request.headers, &row.path) == (&request.headers, &request.path);
        if came != [wanted] || !answer.ends_with("\r\n\r\nok") || !listed {
            changed.push(format!("{what}: {came:?}, listed as sent: {listed}"));
            continue;
        }
        let notes = row.notes.join(" ");
        assert!(!notes.contains("Transfer-Encoding"), "{what}: {notes}");
        let wrong = ["too short", "too long", "two Content-Length"];
        let wrong = wrong.iter().any(|wrong| what.contains(wrong));
        assert_eq!(notes.contains("over a body of"), wrong, "{what}: {notes}");
        let unnamed = notes.contains("No Host header");
        assert_eq!(unnamed, *what == NO_HOST, "{what}: {notes}");
    }
    assert!(changed.is_empty(), "{}", changed.join("\n"));
}

const UPGRADE: &str = "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==";

/// Replay's routes, as a window or `sniper-cli` calls them.
async fn replay_api(state: &Arc<AppState>) -> (reqwest::Client, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/api/replay", listener.local_addr().unwrap());
    let app = sniper::api::router(state.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    (client, api)
}

// A header went out as `name: value` however it was typed, and nothing said so.
// The space is not in the value, so whoever read the text counts those without.
#[tokio::test]
async fn a_header_goes_out_without_the_space_that_was_not_typed() {
    let origin = Origin::start().await;
    let state = state("written-space");
    let session = state.session().await;
    let (client, api) = replay_api(&state).await;
    let host = origin.addr.to_string();
    let typed =
        format!("GET /x HTTP/1.1\r\nHost:{host}\r\nZ: a\r\nZ:a\r\nW:\tb\r\nX-Empty:\r\n\r\n");
    let (request, _) = read(&typed, &host);
    for (rules, wanted) in [(false, typed.clone()), (true, typed.replace('a', "c"))] {
        if rules {
            rule(&state, "header_value", "a", "c").await;
        }
        origin.expect(&wanted, OK);
        let one = serde_json::json!({
            "request": request, "http_version": "HTTP/1.1", "unspaced": [0, 2, 3, 4],
        });
        let mut send = one.clone();
        send["session_id"] = serde_json::json!(session.id());
        let sent = client.post(format!("{api}/send")).json(&send);
        assert!(sent.send().await.unwrap().status().is_success());
        assert_eq!(origin.came(), [wanted.clone()], "rules: {rules}");
        let row = session.store.snapshot(None).await.pop().unwrap();
        let note = "Sent with no space after the colon: Host, Z, W, X-Empty.";
        assert!(row.notes.iter().any(|it| it == note), "{:?}", row.notes);

        let sends =
            serde_json::json!({ "session_id": session.id(), "requests": [one], "copies": 2 });
        let sent = client.post(format!("{api}/at-once")).json(&sends);
        assert!(sent.send().await.unwrap().status().is_success());
        assert_eq!(origin.came(), [wanted.clone(), wanted], "rules: {rules}");
    }
}

// HTTP/2 has no colon. Where nobody chose a version, a server that offers it got
// such a header over that, and the row said that no space went out.
#[tokio::test]
async fn a_header_without_its_space_goes_over_http1_when_nobody_chose() {
    let origin = Origin::over_tls(&["h2", "http/1.1"]).await;
    let state = state("written-space-version");
    let session = state.session().await;
    let trusts = RuntimeSettingsUpdate {
        upstream_insecure: Some(true),
        ..Default::default()
    };
    session.runtime.update(trusts).await.unwrap();
    let (client, api) = replay_api(&state).await;
    let host = format!("localhost:{}", origin.addr.port());
    let typed = format!("GET /x HTTP/1.1\r\nHost: {host}\r\nX-A:1\r\n\r\n");
    let (mut request, _) = read(&typed, &host);
    request.scheme = "https".into();
    origin.expect(&typed, OK);
    let one = serde_json::json!({ "request": request, "unspaced": [1] });
    let mut send = one.clone();
    send["session_id"] = serde_json::json!(session.id());
    let sent = client.post(format!("{api}/send")).json(&send);
    let sent = sent.send().await.unwrap().text().await.unwrap();
    assert_eq!(origin.came(), [typed.clone()], "{sent}");

    let sends = serde_json::json!({ "session_id": session.id(), "requests": [one], "copies": 2 });
    let sent = client.post(format!("{api}/at-once")).json(&sends);
    let sent = sent.send().await.unwrap().text().await.unwrap();
    assert_eq!(origin.came(), [typed.clone(), typed], "{sent}");
}

// Only Replay had the places of such headers. The Fuzzer, a step of a Sequence
// and an edit in Intercept wrote a space that nobody typed, and said nothing.
#[tokio::test]
async fn the_other_screens_send_a_header_without_the_space_that_was_not_typed() {
    let origin = Origin::start().await;
    let state = state("written-space-elsewhere");
    let session = state.session().await;
    let proxy = proxy_that_holds(&state).await;
    let (client, api) = replay_api(&state).await;
    let api = api.replace("/replay", "");
    let host = origin.addr.to_string();
    let typed =
        format!("GET /x HTTP/1.1\r\nHost:{host}\r\nZ: a\r\nZ:a\r\nW:\tb\r\nX-Empty:\r\n\r\n");
    let (request, _) = read(&typed, &host);
    origin.expect(&typed, OK);
    let note = "Sent with no space after the colon: Host, Z, W, X-Empty.";
    let is_sent = async |wanted: &str| {
        while session.store.is_empty().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let row = session.store.snapshot(None).await.pop().unwrap();
        session.store.delete_all().await.unwrap();
        assert_eq!(origin.came(), [wanted]);
        assert!(row.notes.iter().any(|it| it == note), "{:?}", row.notes);
    };

    let mut template = request.clone();
    template.path = "/\u{a7}y\u{a7}".into();
    template.headers[1].value = "\u{a7}a\u{a7}".into();
    let attack = serde_json::json!({
        "session_id": session.id(), "template": template, "unspaced": [0, 2, 3, 4],
        "payload_lists": [["x", "x"], ["a", "a\r\nX-B: 1"]], "http_version": "HTTP/1.1",
    });
    let started = client.post(format!("{api}/fuzzer/attacks")).json(&attack);
    let started = started.send().await.unwrap().text().await.unwrap();
    let mut record: FuzzerAttackRecord = serde_json::from_str(&started).expect(&started);
    while record.running {
        tokio::time::sleep(Duration::from_millis(5)).await;
        record = session.fuzzer.get(record.id).await.unwrap();
    }
    is_sent(&typed).await;
    // So no payload moves the headers after it.
    let split = record.results[1].note.as_deref().unwrap();
    assert!(split.starts_with("Not sent: "), "{split}");

    let step = SequenceStep {
        id: Uuid::new_v4(),
        label: "written".into(),
        request: request.clone(),
        source_transaction_id: None,
        http_version: None,
        target: None,
        request_text: Some(typed.clone()),
        request_parse_error: None,
        extractions: Vec::new(),
    };
    let sequence = SequenceDefinition {
        id: Uuid::new_v4(),
        name: "written".into(),
        steps: vec![step],
    };
    let run = run_sequence(state.clone(), session.clone(), sequence, None, None);
    assert_eq!(run.await.unwrap().step_results[0].error, None);
    is_sent(&typed).await;

    // Sniper leaves the extension out, which moves the headers after it.
    let extension = "Sec-WebSocket-Extensions: permessage-deflate\r\n";
    let upgrade = typed.replace("Z:a", &format!("{extension}Z:a"));
    let upgrade = upgrade.replace("\r\n\r\n", &format!("\r\n{UPGRADE}\r\n\r\n"));
    for (headers, edited, unspaced) in [
        ("Connection: close", typed, [0, 2, 3, 4]),
        (UPGRADE, upgrade, [0, 3, 4, 5]),
    ] {
        let mut held = TcpStream::connect(proxy).await.unwrap();
        let page = format!("GET http://{host}/held HTTP/1.1\r\nHost: {host}\r\n{headers}\r\n\r\n");
        held.write_all(page.as_bytes()).await.unwrap();
        while session.intercepts.held().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let id = session.intercepts.list().await[0].id;
        let wanted = edited.replace(extension, "");
        origin.expect(&wanted, OK);
        let edit = serde_json::json!({
            "session_id": session.id(), "request": read(&edited, &host).0,
            "edited": true, "unspaced": unspaced,
        });
        let edit = client
            .post(format!("{api}/intercepts/{id}/forward"))
            .json(&edit);
        assert!(edit.send().await.unwrap().status().is_success());
        is_sent(&wanted).await;
    }
}

// A WebSocket tab sent another handshake than the one in it: the last `Host`
// alone, names in lower case, two cookies as one, a key and a version of its
// own. It said nothing of that.
#[tokio::test]
async fn a_websocket_tab_sends_its_handshake_as_written() {
    let origin = Origin::start().await;
    let state = state("written-websocket");
    let session = state.session().await.id();
    let (client, api) = replay_api(&state).await;
    let host = origin.addr.to_string();

    let odd = format!("x-b: 1\r\nHost: {host}\r\nHost: second.example.com\r\nX-Aa:  two\r\nCookie: a=1\r\nCookie: b=2\r\nX-Odd : 1\r\nConnection: keep-alive, Upgrade\r\nUpgrade: WebSocket\r\nSec-WebSocket-Version: 8\r\nSec-WebSocket-Key: short\r\n");
    let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(b"short");
    let opens = format!("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
    let own = "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: <key>\r\n";
    let named = "Sniper added Connection, Upgrade, Sec-WebSocket-Version, Sec-WebSocket-Key.";
    for (what, written, sent, notes) in [
        ("odd", odd.clone(), odd, vec![]),
        (
            "an extension",
            format!("Host: {host}\r\nSec-WebSocket-Extensions: permessage-deflate\r\n{UPGRADE}\r\n"),
            format!("Host: {host}\r\n{UPGRADE}\r\n"),
            vec!["Not sent: Sec-WebSocket-Extensions. Sniper reads frames that no extension changed."],
        ),
        (
            NO_HOST,
            "X-A: 1\r\n".to_string(),
            format!("X-A: 1\r\n{own}"),
            vec![named, "No Host header went out."],
        ),
        (
            "nothing",
            String::new(),
            format!("Host: {host}\r\n{own}"),
            vec!["Sniper added Host, Connection, Upgrade, Sec-WebSocket-Version, Sec-WebSocket-Key."],
        ),
    ] {
        let wanted = format!("GET /live?x=1 HTTP/1.1\r\n{sent}\r\n");
        origin.expect(&wanted, opens.as_bytes());
        let id = Uuid::new_v4();
        let headers = written.lines().map(|line| line.split_once(':').unwrap());
        let headers = headers.map(|(name, value)| {
            let value = value.strip_prefix(' ').unwrap_or(value);
            HeaderRecord { name: name.into(), value: value.into() }
        });
        let tab = serde_json::json!({
            "session_id": session, "id": id, "scheme": "ws", "host": "127.0.0.1",
            "port": origin.addr.port(), "path": "/live?x=1",
            "headers": headers.collect::<Vec<_>>(),
        });
        let asked = client.post(format!("{api}/ws-connect")).json(&tab).send();
        let asked = asked.await.unwrap();
        assert!(asked.status().is_success(), "{what}: {}", asked.text().await.unwrap());
        // It ends with the connection, or with what the answer has to say.
        let tab: serde_json::Value = loop {
            let tab = client.get(format!("{api}/ws-snapshot/{id}?session_id={session}"));
            let tab: serde_json::Value = tab.send().await.unwrap().json().await.unwrap();
            if ["disconnected", "error"].contains(&tab["status"].as_str().unwrap()) {
                break tab;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let mut came = origin.came().concat();
        if sent.contains("<key>") {
            let at = came.find("Sec-WebSocket-Key: ").expect("a key") + 19;
            came.replace_range(at..at + 24, "<key>");
        }
        assert_eq!(came, wanted, "{what}");
        assert_eq!(tab["notes"], serde_json::json!(notes), "{what}");
        let opened = !tab["error"].to_string().contains("Accept");
        assert_eq!(opened, what == "odd", "{what}: {tab}");
    }
}

/// The one rule of the session, for what it sends.
async fn rule(state: &AppState, target: &str, search: &str, replace: &str) {
    let rule = serde_json::json!({
        "id": Uuid::new_v4(), "enabled": true, "description": "One", "scope": "request",
        "target": target, "search": search, "replace": replace,
        "regex": false, "case_sensitive": true,
    });
    let rule = serde_json::from_value(rule).unwrap();
    let session = state.session().await;
    session.match_replace.replace_all(vec![rule]).await;
}

// The relay puts back the slash that a rule took from a path. An edited request
// and Replay sent the path without it, and a line break in one as it was.
#[tokio::test]
async fn a_rule_leaves_a_path_that_can_be_sent() {
    let origin = Origin::start().await;
    let state = state("written-rule-path");
    let proxy = proxy_that_holds(&state).await;
    let session = state.session().await;
    let host = origin.addr.to_string();
    let text = format!("GET /api/v1/users HTTP/1.1\r\nHost: {host}\r\n\r\n");
    let (request, _) = read(&text, &host);
    let wanted = text.replace("/api/v1", "/v1");
    for replayed in [false, true] {
        rule(&state, "path", "/api/", "").await;
        origin.expect(&wanted, OK);
        if replayed {
            replay(&state, &request, None).await.unwrap();
        } else {
            send_held(&state, proxy, &request, false).await;
        }
        assert_eq!(origin.came(), [wanted.clone()], "replayed: {replayed}");
    }
    rule(
        &state,
        "path",
        "/api/",
        "/x HTTP/1.1\r\nX-A: 1\r\n\r\nGET /",
    )
    .await;
    session.store.delete_all().await.unwrap();
    let answer = send_held(&state, proxy, &request, false).await;
    assert!(answer.contains("must not have a line break"), "{answer}");
    assert_eq!(origin.came(), [""; 0]);
    let row = session.store.snapshot(None).await.pop().unwrap();
    assert_eq!(row.status, Some(400));
}

// The relay's HTTP client puts in a Host that a rule took out, and the row has
// what went out.
#[tokio::test]
async fn the_row_has_the_host_that_went_out_in_place_of_a_renamed_one() {
    let origin = Origin::start().await;
    let state = state("written-rule-host");
    let session = state.session().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = listener.local_addr().unwrap();
    tokio::spawn(serve_proxy(listener, state.clone()));
    rule(&state, "header_name", "Host", "x-old").await;
    let host = origin.addr.to_string();
    for headers in ["Connection: close", UPGRADE] {
        origin.expect("all of it", OK);
        let mut client = TcpStream::connect(proxy).await.unwrap();
        let page = format!("GET http://{host}/a HTTP/1.1\r\nHost: {host}\r\n{headers}\r\n\r\n");
        client.write_all(page.as_bytes()).await.unwrap();
        while session.store.is_empty().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let row = session.store.snapshot(None).await.pop().unwrap();
        session.store.delete_all().await.unwrap();
        let came = origin.came().join("").to_ascii_lowercase();
        for name in ["host", "x-old"] {
            let line = format!("\r\n{name}: {host}\r\n");
            assert!(came.contains(&line), "{headers}: {came}");
        }
        let mut listed = row.request.headers.iter();
        let listed = listed.any(|it| it.name.eq_ignore_ascii_case("host") && it.value == host);
        assert!(listed, "{headers}: {:?}", row.request.headers);
    }
}

// The agent's edit of an upgrade names the hosts that were checked, or is not
// sent.
#[tokio::test]
async fn a_rule_changes_no_host_of_an_upgrade_that_the_agent_edited() {
    let origin = Origin::start().await;
    let state = state("written-rule-upgrade");
    let proxy = proxy_that_holds(&state).await;
    let session = state.session().await;
    let host = origin.addr.to_string();
    let elsewhere = host.replace("127.0.0.1", "localhost");
    rule(&state, "header_value", &host, &elsewhere).await;
    for kept in [UPGRADE, "X-A: 1"] {
        let text = format!("GET /edited HTTP/1.1\r\nHost: {host}\r\n{kept}\r\n\r\n");
        origin.expect("", OK);
        let (request, _) = read(&text, &host);
        let answer = send_held_with(&state, proxy, UPGRADE, &request, true).await;
        assert!(answer.contains("would change the host"), "{kept}: {answer}");
        assert_eq!(origin.came(), [""; 0], "{kept}");
        let row = session.store.snapshot(None).await.pop().unwrap();
        assert_eq!(row.status, Some(400), "{kept}");
        session.store.delete_all().await.unwrap();
    }
}

// A client that offers h2c says so in three headers, for its own connection. An
// edit of another header sent them on, and the server's 101 was the answer.
#[tokio::test]
async fn an_edit_does_not_pass_on_the_clients_offer_of_h2c() {
    let origin = Origin::start().await;
    let state = state("written-h2c");
    let proxy = proxy_that_holds(&state).await;
    let session = state.session().await;
    let host = origin.addr.to_string();
    for (sent, kept) in [
        ("Connection: Upgrade, HTTP2-Settings", ""),
        (
            "Connection: close, Upgrade, HTTP2-Settings",
            "Connection: close\r\n",
        ),
    ] {
        let page = format!(
            "GET http://{host}/held HTTP/1.1\r\nHost: {host}\r\n{sent}\r\nUpgrade: h2c\r\nHTTP2-Settings: AAMAAABkAAQAAP__\r\n\r\n"
        );
        let wanted = format!("GET /held HTTP/1.1\r\nHost: {host}\r\n{kept}X-Edited: 1\r\n\r\n");
        origin.expect(&wanted, OK);
        let mut client = TcpStream::connect(proxy).await.unwrap();
        client.write_all(page.as_bytes()).await.unwrap();
        while session.intercepts.held().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let held = session.intercepts.list().await[0].id;
        let mut request = session.intercepts.get(held).await.unwrap().request;
        request.headers.push(HeaderRecord {
            name: "X-Edited".into(),
            value: "1".into(),
        });
        let queue = &session.intercepts;
        queue.forward(held, request, true).await.unwrap();
        while session.store.is_empty().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(origin.came(), [wanted], "{sent}");
        // The row still has what the client sent.
        let row = session.store.snapshot(None).await.pop().unwrap();
        let original = row.original_request.expect("it was edited");
        let mut offered = original.headers.iter();
        assert!(offered.any(|it| it.name.eq_ignore_ascii_case("http2-settings")));
        session.store.delete_all().await.unwrap();
    }
}

/// Runs an attack to its end.
async fn attack(
    state: &Arc<AppState>,
    template: EditableRequest,
    payloads: Vec<String>,
    version: Option<String>,
    target: Option<RequestTargetOverride>,
) -> FuzzerAttackRecord {
    let session = state.session().await;
    let options = FuzzerAttackOptions {
        attack_type: FuzzerAttackType::Sniper,
        url_encode: false,
        concurrency: 1,
        delay: None,
        stop_match: None,
        by_agent: false,
        unspaced: Vec::new(),
    };
    let started = start_attack(
        state.clone(),
        session.clone(),
        template,
        payloads,
        None,
        version,
        target,
        options,
    );
    let mut attack = started.await.unwrap();
    while attack.running {
        tokio::time::sleep(Duration::from_millis(5)).await;
        attack = session.fuzzer.get(attack.id).await.unwrap();
    }
    attack
}

#[tokio::test]
async fn a_payload_that_is_the_whole_host_goes_to_the_target() {
    let origin = Origin::start().await;
    let state = state("written-host");
    for payload in ["other.example.com", "a b", "x@y", ""] {
        let text = format!("GET /x HTTP/1.1\r\nHost: {payload}\r\n\r\n");
        let (mut template, version) = read(&text, "$payload$");
        template.headers[0].value = "$payload$".into();
        origin.expect(&text, OK);
        let payloads = vec![payload.to_string()];
        let target = origin.as_target();
        let sent = attack(&state, template, payloads, Some(version), target).await;
        assert_eq!(sent.results[0].note, None, "{payload}");
        assert_eq!(origin.came(), [text], "{payload}");
    }
}

#[tokio::test]
async fn an_attack_and_a_sequence_send_a_request_as_written() {
    let origin = Origin::start().await;
    let state = state("written-attack");
    keep_lengths(&state).await;
    let session = state.session().await;
    for (what, text) in CASES {
        let text = text.replace("{host}", &origin.addr.to_string());
        let (request, version) = read(&text, &origin.addr.to_string());
        origin.expect(&text, OK);

        let mut template = request.clone();
        template.method = format!("\u{a7}{}\u{a7}", request.method);
        let payloads = vec![request.method.clone()];
        let target = origin.as_target();
        let attack = attack(&state, template, payloads, Some(version.clone()), target).await;
        assert_eq!(attack.results[0].status, Some(200), "{what}: {attack:?}");

        let step = SequenceStep {
            id: Uuid::new_v4(),
            label: "written".into(),
            request: request.clone(),
            source_transaction_id: None,
            http_version: Some(version),
            target: origin.as_target(),
            request_text: None,
            request_parse_error: None,
            extractions: Vec::new(),
        };
        let definition = SequenceDefinition {
            id: Uuid::new_v4(),
            name: "written".into(),
            steps: vec![step],
        };
        let run = run_sequence(state.clone(), session.clone(), definition, None, None)
            .await
            .unwrap_or_else(|error| panic!("{what}: {error}"));
        assert_eq!(run.step_results[0].error, None, "{what}");
        assert_eq!(origin.came(), [text.clone(), text], "{what}");
    }
}

#[tokio::test]
async fn a_body_without_a_length_gets_one_unless_lengths_are_kept() {
    let origin = Origin::start().await;
    let state = state("written-length");
    let host = origin.addr.to_string();
    let bare = format!("POST /x HTTP/1.1\r\nHost: {host}\r\n\r\nhello");
    let (request, _) = read(&bare, &host);

    let with_length = format!("POST /x HTTP/1.1\r\nHost: {host}\r\nContent-Length: 5\r\n\r\nhello");
    origin.expect(&with_length, OK);
    let row = replay(&state, &request, None).await.unwrap();
    assert_eq!(origin.came(), [with_length.clone()]);
    assert_eq!(row.request.headers.last().unwrap().value, "5");
    let added = "Sniper added Content-Length: 5.".to_string();
    assert!(row.notes.contains(&added), "{:?}", row.notes);

    let proxy = proxy_that_holds(&state).await;
    let session = state.session().await;
    session.store.delete_all().await.unwrap();
    send_held(&state, proxy, &request, false).await;
    assert_eq!(origin.came(), [with_length]);
    while session.store.is_empty().await {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let row = session.store.snapshot(None).await.pop().unwrap();
    assert!(row.notes.contains(&added), "{:?}", row.notes);

    keep_lengths(&state).await;
    origin.expect(&bare, OK);
    let row = replay(&state, &request, None).await.unwrap();
    assert_eq!(origin.came(), [bare]);
    assert!(row.notes.join(" ").contains("without a Content-Length"));
}

#[tokio::test]
async fn an_odd_request_goes_over_tls_as_written_when_no_version_was_chosen() {
    for alpn in [&[][..], &["h2", "http/1.1"]] {
        let origin = Origin::over_tls(alpn).await;
        let state = state("written-tls");
        let runtime = &state.session().await.runtime;
        let insecure = RuntimeSettingsUpdate {
            upstream_insecure: Some(true),
            ..Default::default()
        };
        runtime.update(insecure).await.unwrap();
        let host = origin.addr.to_string();
        let text = format!(
            "POST /x HTTP/1.1\r\nHost: {host}\r\nTransfer-Encoding: chunked\r\nX-Odd : 1\r\n\r\n0\r\n\r\n"
        );
        let (mut request, _) = read(&text, &host);
        request.scheme = "https".into();
        origin.expect(&text, OK);
        replay(&state, &request, None).await.unwrap();
        assert_eq!(origin.came(), [text]);

        // HTTP/2 was asked for, and cannot say this.
        let refused = replay(&state, &request, Some("HTTP/2".into())).await;
        let refused = refused.unwrap_err().to_string();
        assert!(refused.contains("HTTP/2 cannot carry"), "{refused}");
        assert!(refused.contains("X-Odd"), "{refused}");
        assert!(origin.came().is_empty());
    }
}

#[tokio::test]
async fn a_chain_gets_the_server_and_the_sign_in_and_the_rest_as_written() {
    let chain = Origin::start().await;
    let state = state("written-chain");
    let runtime = &state.session().await.runtime;
    let proxied = RuntimeSettingsUpdate {
        upstream_proxy: Some(UpstreamProxy {
            enabled: true,
            url: format!("http://{}", chain.addr),
            username: "user".into(),
            password: "p:w%".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    runtime.update(proxied).await.unwrap();
    for (target, line) in [
        ("/a/../b?c=\"d\"", "http://example.com:81/a/../b?c=\"d\""),
        ("*", "http://example.com:81"),
        ("http://example.com/x", "http://example.com/x"),
    ] {
        let head = "HTTP/1.1\r\nHost: example.com:81\r\nX-A : 1\r\n";
        let text = format!("GET {target} {head}\r\n");
        let (request, _) = read(&text, "example.com:81");
        // The Base64 of user:p:w%
        let signed_in = "Proxy-Authorization: Basic dXNlcjpwOncl";
        let wanted = format!("GET {line} {head}{signed_in}\r\n\r\n");
        chain.expect(&wanted, OK);
        let row = replay(&state, &request, None).await.unwrap();
        assert_eq!(chain.came(), [wanted]);
        assert_eq!(row.request.headers, request.headers);
    }
}

#[tokio::test]
async fn an_answer_that_comes_before_the_whole_request_is_read() {
    let origin = Origin::start().await;
    let state = state("written-early");
    let host = origin.addr.to_string();
    let head = format!("POST /x HTTP/1.1\r\nHost: {host}\r\nContent-Length: 30000000\r\n\r\n");
    let (mut request, _) = read(&head, &host);
    request.body = "a".repeat(30_000_000);
    // It reads the first bytes and hangs up on the rest.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    request.host = listener.local_addr().unwrap().to_string();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.read(&mut [0; 1024]).await.unwrap();
        let answer = b"HTTP/1.1 413 Too Large\r\nContent-Length: 2\r\n\r\nno";
        stream.write_all(answer).await.unwrap();
        stream
    });
    let row = replay(&state, &request, None).await.unwrap();
    assert_eq!(row.status, Some(413));
    drop(server.await.unwrap());
}

/// Answers a request by its head, and then reads on. Gives how much came.
async fn reads_on(answer: &'static [u8]) -> (SocketAddr, tokio::task::JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buffer = vec![0; 65_536];
        let mut came = stream.read(&mut buffer).await.unwrap();
        stream.write_all(answer).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        while let Ok(read @ 1..) = stream.read(&mut buffer).await {
            came += read;
        }
        came
    });
    (address, server)
}

// hyper was told that all was sent as soon as it handed the request over, and
// hung up on the rest when the answer was there.
#[tokio::test]
async fn a_large_body_is_sent_whole_when_its_answer_comes_first() {
    const LENGTH: usize = 5_000_000;
    let upload = |address: SocketAddr| {
        let head =
            format!("POST /x HTTP/1.1\r\nHost: {address}\r\nContent-Length: {LENGTH}\r\n\r\n");
        let (mut request, _) = read(&head, &address.to_string());
        request.body = "a".repeat(LENGTH);
        (request, head.len() + LENGTH)
    };
    let state = state("written-whole");
    let (address, server) = reads_on(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await;
    let (request, length) = upload(address);
    let row = replay(&state, &request, None).await.unwrap();
    assert_eq!(row.status, Some(200));
    assert_eq!(server.await.unwrap(), length);

    // Cancel still ends the send where it is.
    let (address, server) = reads_on(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nok").await;
    let (request, length) = upload(address);
    let sent = replay(&state, &request, None);
    let cancelled = tokio::time::timeout(Duration::from_millis(100), sent).await;
    assert!(cancelled.is_err());
    let came = server.await.unwrap();
    // Windows takes a send of any size at once.
    assert!(came < length || cfg!(windows), "{came}");
}

#[tokio::test]
async fn an_answer_ends_where_it_says_whatever_the_request_was() {
    let origin = Origin::start().await;
    let state = state("written-answers");
    let host = origin.addr.to_string();
    for (method, answer, body) in [
        (
            "HEAD",
            &b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n"[..],
            "",
        ),
        (
            "GET",
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
            "ok",
        ),
        (
            "GET",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n",
            "ok",
        ),
        ("GET", b"HTTP/1.0 200 OK\r\n\r\nto the end", "to the end"),
    ] {
        let text = format!("{method} /x HTTP/1.1\r\nHost: {host}\r\n\r\n");
        let (request, _) = read(&text, &host);
        origin.expect(&text, answer);
        let row = replay(&state, &request, None).await.unwrap();
        assert_eq!(row.status, Some(200));
        assert_eq!(row.response.unwrap().body_preview, body);
    }
    // One that is no HTTP: the row has what came, and the log does not.
    for (answer, began) in [
        (
            &b"HTTP/1.1 200 OK\r\nno header\r\n\r\n"[..],
            "HTTP/1.1 200 OK",
        ),
        (b"<b>hi</b>\n", "<b>hi</b>"),
    ] {
        let text = format!("GET /x HTTP/1.1\r\nHost: {host}\r\n\r\n");
        let (request, _) = read(&text, &host);
        origin.expect(&text, answer);
        replay(&state, &request, None).await.unwrap_err();
        let session = state.session().await;
        let rows = session.store.snapshot(Some(5)).await;
        let came = String::from_utf8_lossy(answer);
        let shows = |row: &sniper::model::TransactionRecord| {
            (row.response.iter()).any(|it| it.body_preview.ends_with(&format!("\n\n{came}")))
        };
        assert!(rows.iter().any(shows), "{began}");
        let log = session.event_log.list(None).await;
        assert!(log.iter().all(|entry| !entry.message.contains(began)));
    }
}

/// A proxy that reads what comes on a connection as one request after another,
/// and is as lenient about each as some proxies are: the line of every one.
async fn lenient_chain() -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let read: Arc<Mutex<Vec<String>>> = Arc::default();
    let lines = read.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let lines = lines.clone();
            tokio::spawn(async move {
                let mut came = Vec::new();
                while matches!(stream.read_buf(&mut came).await, Ok(1..)) {
                    while let Some((line, end)) = first_request(&came) {
                        came.drain(..end);
                        lines.lock().unwrap().push(line);
                        let _ = stream.write_all(OK_AND_MORE).await;
                    }
                }
            });
        }
    });
    (addr, read)
}

/// The line of the first request in `came`, and where that request ends.
fn first_request(came: &[u8]) -> Option<(String, usize)> {
    let text = String::from_utf8_lossy(came);
    let (head, rest) = text.split_once("\r\n\r\n")?;
    let mut lines = head.split("\r\n");
    let line = lines.next()?.to_string();
    let (mut length, mut chunked) = (0, false);
    for (name, value) in lines.filter_map(|line| line.split_once(':')) {
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().unwrap_or(0),
            "transfer-encoding" => chunked = value.contains("chunked"),
            _ => {}
        }
    }
    if chunked {
        length = rest.find("0\r\n\r\n")? + 5;
    }
    (rest.len() >= length).then_some((line, head.len() + 4 + length))
}

/// Requests from which a proxy may read another request, or another host than
/// `shop.example.com:81`: `{second}` is a request to somewhere else.
const SAID_TWO_WAYS: &[(&str, &str)] = &[
    (
        "Content-Length: 0",
        "POST /a HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\n\r\n{second}",
    ),
    (
        "no Content-Length",
        "POST /a HTTP/1.1\r\nHost: {host}\r\n\r\n{second}",
    ),
    (
        "Content-Length : 0",
        "POST /a HTTP/1.1\r\nHost: {host}\r\nContent-Length : 0\r\n\r\n{second}",
    ),
    (
        "chunked",
        "POST /a HTTP/1.1\r\nHost: {host}\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n{second}",
    ),
    (
        "Transfer-Encoding : chunked",
        "POST /a HTTP/1.1\r\nHost: {host}\r\nTransfer-Encoding : chunked\r\n\r\n0\r\n\r\n{second}",
    ),
    (
        "xchunked",
        "POST /a HTTP/1.1\r\nHost: {host}\r\nTransfer-Encoding: xchunked\r\n\r\n0\r\n\r\n{second}",
    ),
    (
        "a whole URL",
        "GET http://other.example.com/x HTTP/1.1\r\nHost: {host}\r\n\r\n",
    ),
    (
        "http:/host",
        "GET http:/other.example.com/x HTTP/1.1\r\nHost: {host}\r\n\r\n",
    ),
    (
        "?@",
        "GET http://{host}?@other.example.com/x HTTP/1.1\r\nHost: {host}\r\n\r\n",
    ),
    (
        "\\@",
        "GET http://{host}\\@other.example.com/x HTTP/1.1\r\nHost: {host}\r\n\r\n",
    ),
    (
        "#@",
        "GET http://{host}#@other.example.com/x HTTP/1.1\r\nHost: {host}\r\n\r\n",
    ),
    (
        "%31",
        "GET http://%31%32%37.0.0.1/x HTTP/1.1\r\nHost: {host}\r\n\r\n",
    ),
    (
        "two Host",
        "GET /a HTTP/1.1\r\nHost: {host}\r\nHost: {host}\r\n\r\n",
    ),
];

const SECOND: &str = "GET http://other.example.com/x HTTP/1.1\r\nHost: other.example.com\r\n\r\n";

/// Sends a request in each way there is to send one that a person or an agent
/// wrote, and says how each was refused. `None` is a request that went out.
async fn send_each_way(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    proxy: SocketAddr,
    text: &str,
    host: &str,
    by_agent: bool,
) -> [Option<String>; 4] {
    let (request, _) = read(text, host);
    let version = || Some("HTTP/1.1".to_string());
    let from = if by_agent {
        SentFrom::Agent("Claude Code")
    } else {
        SentFrom::Replay
    };
    let (state, session) = (state.clone(), session.clone());
    let answer = send_held(&state, proxy, &request, by_agent).await;
    let held = (!answer.starts_with("HTTP/1.1 200")).then_some(answer);
    let replayed = try_send_replay_request_for_session(
        state.clone(),
        session.clone(),
        request.clone(),
        None,
        None,
        version(),
        from,
        &[],
    )
    .await
    .err()
    .map(|error| error.to_string());

    let mut template = request.clone();
    template.path = "\u{a7}/a\u{a7}".into();
    let options = FuzzerAttackOptions {
        attack_type: FuzzerAttackType::Sniper,
        url_encode: false,
        concurrency: 1,
        delay: None,
        stop_match: None,
        by_agent,
        unspaced: Vec::new(),
    };
    let payloads = vec![request.path.clone()];
    let started = start_attack(
        state.clone(),
        session.clone(),
        template,
        payloads,
        None,
        version(),
        None,
        options,
    );
    let attack = started.await.unwrap().id;
    let attack = loop {
        let attack = session.fuzzer.get(attack).await.unwrap();
        if !attack.running {
            break attack;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let result = &attack.results[0];
    let fuzzed = result
        .status
        .is_none()
        .then(|| result.note.clone().unwrap());

    let step = SequenceStep {
        id: Uuid::new_v4(),
        label: "send".into(),
        request,
        source_transaction_id: None,
        http_version: version(),
        target: None,
        request_text: None,
        request_parse_error: None,
        extractions: Vec::new(),
    };
    let definition = SequenceDefinition {
        id: Uuid::new_v4(),
        name: "two ways".into(),
        steps: vec![step],
    };
    let run = by_agent.then(|| {
        state
            .agents
            .begin(session.id(), sniper::agent::Kind::Claude)
    });
    let agent = run.as_ref().map(|(token, _)| token.as_str());
    let ran = run_sequence(state.clone(), session, definition, agent, None).await;
    let ran = match ran {
        Ok(run) => run.step_results[0].error.clone(),
        Err(error) => Some(error.to_string()),
    };
    [replayed, fuzzed, ran, held]
}

// A proxy sends on to the host that it reads, in a request that it finds:
// what was checked is the host and the one request that Sniper knows of.
#[tokio::test]
async fn a_proxy_can_read_what_was_checked_in_one_way_alone() {
    let (chain, came) = lenient_chain().await;
    let state = state("written-one-way");
    keep_lengths(&state).await;
    let proxy = proxy_that_holds(&state).await;
    let session = state.session().await;
    let through = |chain: Option<SocketAddr>, blocks: bool| {
        let update = RuntimeSettingsUpdate {
            scope_patterns: Some(vec!["shop.example.com".into()]),
            block_out_of_scope: Some(blocks),
            upstream_proxy: Some(UpstreamProxy {
                enabled: chain.is_some(),
                url: chain.map_or(String::new(), |chain| format!("http://{chain}")),
                ..Default::default()
            }),
            ..Default::default()
        };
        let session = session.clone();
        async move { session.runtime.update(update).await.unwrap() }
    };
    let own = chain.to_string();
    let mut went = Vec::new();
    for (who, host, chain, blocks, by_agent) in [
        (
            "an agent, a chain",
            "shop.example.com:81",
            Some(chain),
            false,
            true,
        ),
        (
            "a session that blocks",
            "shop.example.com:81",
            Some(chain),
            true,
            false,
        ),
        ("an agent, a proxy here", &own, None, false, true),
    ] {
        through(chain, blocks).await;
        for (what, text) in SAID_TWO_WAYS {
            let text = text.replace("{second}", SECOND).replace("{host}", host);
            let refused = send_each_way(&state, &session, proxy, &text, host, by_agent).await;
            let read = std::mem::take(&mut *came.lock().unwrap());
            let ways = ["Replay", "Fuzzer", "Sequence", "Intercept"];
            for (way, refused) in ways.iter().zip(refused) {
                // One line that says what to change, or that it goes elsewhere.
                let said = refused.is_some_and(|why| {
                    why.contains("could read another request in this one")
                        || why.contains("another host")
                        || why.contains("no host can be read")
                        || why.contains("out of scope")
                });
                if !said {
                    went.push(format!("{who}: {what} from {way}"));
                }
            }
            if !read.is_empty() {
                went.push(format!("{who}: {what} was read as {read:?}"));
            }
        }
        // What can be read in one way goes out, and so does an odd header.
        let body = "a=1";
        let text = format!(
            "POST /a?b=1 HTTP/1.1\r\nhOST: {host}\r\nContent-Length: 3\r\nX-A: 1\r\nx-a: 2\r\n\r\n{body}"
        );
        let refused = send_each_way(&state, &session, proxy, &text, host, by_agent).await;
        assert_eq!(refused, [const { None }; 4], "{who}");
        assert_eq!(std::mem::take(&mut *came.lock().unwrap()).len(), 4, "{who}");
    }
    assert!(went.is_empty(), "{}", went.join("\n"));
    // The names of this machine that a URL can have.
    for host in ["localhost", "[::1]", "127.1", "0", "[::ffff:127.0.0.1]"] {
        let host = format!("{host}:{}", chain.port());
        let text = SAID_TWO_WAYS[0].1.replace("{host}", &host);
        let refused = send_each_way(&state, &session, proxy, &text, &host, true).await;
        for why in [&refused[0], &refused[3]] {
            let why = why.clone().unwrap_or_default();
            assert!(why.contains("another request in this one"), "{host}: {why}");
        }
    }

    // A person's own test of a proxy goes out as it is written.
    through(Some(chain), false).await;
    let host = "shop.example.com:81";
    for (what, text) in SAID_TWO_WAYS {
        let text = text.replace("{second}", SECOND).replace("{host}", host);
        let refused = send_each_way(&state, &session, proxy, &text, host, false).await;
        assert_eq!(refused, [const { None }; 4], "{what}");
        let read = std::mem::take(&mut *came.lock().unwrap());
        let each = if text.contains(SECOND) { 2 } else { 1 };
        assert_eq!(read.len(), 4 * each, "{what}: {read:?}");
    }
}
