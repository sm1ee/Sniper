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
    fuzzer::{start_attack, FuzzerAttackOptions, FuzzerAttackType},
    model::{EditableRequest, HeaderRecord, RequestTargetOverride, TransactionRecord},
    proxy::send_replay_request,
    runtime::RuntimeSettingsUpdate,
    sequence::{run_sequence, SequenceDefinition, SequenceStep},
    state::AppState,
    upstream_proxy::UpstreamProxy,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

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
    ("no Host", "GET /x HTTP/1.1\r\nX-A: 1\r\n\r\n"),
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
        .map(|line| line.split_once(": ").unwrap())
        .map(|(name, value)| HeaderRecord {
            name: name.into(),
            value: value.into(),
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
        let attack = start_attack(
            state.clone(),
            session.clone(),
            template,
            vec![request.method.clone()],
            None,
            Some(version.clone()),
            origin.as_target(),
            FuzzerAttackOptions {
                attack_type: FuzzerAttackType::Sniper,
                url_encode: false,
                concurrency: 1,
                delay: None,
                stop_match: None,
                by_agent: false,
            },
        )
        .await
        .unwrap();
        let mut attack = session.fuzzer.get(attack.id).await.unwrap();
        while attack.running {
            tokio::time::sleep(Duration::from_millis(5)).await;
            attack = session.fuzzer.get(attack.id).await.unwrap();
        }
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
    assert_eq!(origin.came(), [with_length]);
    assert_eq!(row.request.headers.last().unwrap().value, "5");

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
    // One that is no HTTP: the row says how it began, and the log does not.
    for (answer, began) in [
        (
            &b"HTTP/1.1 200 OK\r\nno header\r\n\r\n"[..],
            "\"HTTP/1.1 200 OK\"",
        ),
        (b"<b>hi</b>\n", "\"<b>hi</b>\""),
    ] {
        let text = format!("GET /x HTTP/1.1\r\nHost: {host}\r\n\r\n");
        let (request, _) = read(&text, &host);
        origin.expect(&text, answer);
        replay(&state, &request, None).await.unwrap_err();
        let session = state.session().await;
        let rows = session.store.snapshot(Some(5)).await;
        let notes = rows.iter().map(|row| row.notes.join(" "));
        assert!(
            notes.into_iter().any(|notes| notes.contains(began)),
            "{began}"
        );
        let log = session.event_log.list(None).await;
        assert!(log.iter().all(|entry| !entry.message.contains(began)));
    }
}
