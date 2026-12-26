//! The target of a request reaches the server byte for byte, whoever wrote it:
//! a person in Replay, a payload, a sequence, or a client of the proxy. A path
//! traversal test is made of the dot segments that a URL parser takes out.

use std::{
    convert::Infallible,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::body::Body;
use http::{Request, Response};
use hyper::{body::Incoming, service::service_fn};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
};
use rcgen::generate_simple_self_signed;
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    ServerConfig,
};
use sniper::{
    config::AppConfig,
    fuzzer::{start_attack, FuzzerAttackOptions, FuzzerAttackType},
    model::{EditableRequest, HeaderRecord, RequestTargetOverride},
    proxy::{send_replay_request, serve_proxy},
    runtime::RuntimeSettingsUpdate,
    sequence::{run_sequence, SequenceDefinition, SequenceStep},
    state::AppState,
    upstream_proxy::UpstreamProxy,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

type Seen = Arc<Mutex<Vec<String>>>;

/// Targets that a URL parser changes, or that only look as if it would.
const TARGETS: &[&str] = &[
    "/p/a/../b/%2e%2e/c/x",
    "/icons/.%2e/%2e%2e/etc/passwd",
    "/./a/%2E%2e/b",
    "/a\\..\\b",
    "/a/..%2f..;/%252e%252e/x",
    "//a///b",
    "/q?file=../../x&s='1'&t=%27",
    "/q?a={b}|c^d`e`&[f]=%zz",
    // curl sends these as they are typed.
    "/q?a=\"b\"&c=<d>",
    "/<b>\"c\"`d`/{e}",
];

/// An origin that keeps the request line of each request, and answers.
async fn origin() -> (SocketAddr, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Seen::default();
    let kept = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let kept = kept.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read_u8().await {
                        Ok(byte) => head.push(byte),
                        Err(_) => return,
                    }
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let line = head.lines().next().unwrap().to_string();
                kept.lock().unwrap().push(line);
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            });
        }
    });
    (addr, seen)
}

/// The same over HTTP/2 without TLS: it keeps `:path`.
async fn h2_origin() -> (SocketAddr, Seen) {
    h2_origin_that_keeps(|request| request.uri().path_and_query().unwrap().to_string()).await
}

async fn h2_origin_that_keeps(what: fn(&Request<Incoming>) -> String) -> (SocketAddr, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Seen::default();
    let kept = seen.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let kept = kept.clone();
            tokio::spawn(async move {
                let service = service_fn(move |request: Request<Incoming>| {
                    kept.lock().unwrap().push(what(&request));
                    async { Ok::<_, Infallible>(Response::new(Body::from("ok"))) }
                });
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    (addr, seen)
}

/// An origin over TLS that offers `alpn`: it keeps the version and the target.
async fn tls_origin(alpn: &[&str]) -> (SocketAddr, Seen) {
    tls_origin_that_keeps(alpn, |request| {
        let target = request.uri().path_and_query().unwrap();
        format!("{:?} {target}", request.version())
    })
    .await
}

async fn tls_origin_that_keeps(
    alpn: &[&str],
    what: fn(&Request<Incoming>) -> String,
) -> (SocketAddr, Seen) {
    let certificate = generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let mut config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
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
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Seen::default();
    let kept = seen.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (acceptor, kept) = (acceptor.clone(), kept.clone());
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(stream).await else {
                    return;
                };
                let service = service_fn(move |request: Request<Incoming>| {
                    kept.lock().unwrap().push(what(&request));
                    async { Ok::<_, Infallible>(Response::new(Body::from("ok"))) }
                });
                let _ = Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    (addr, seen)
}

async fn start_proxy(name: &str) -> (Arc<AppState>, SocketAddr) {
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 200,
        max_transaction_entries: 200,
        body_preview_bytes: 4096,
        data_dir: std::env::temp_dir().join(format!("sniper-test-{name}-{}", Uuid::new_v4())),
    };
    let state = Arc::new(AppState::new(config).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let proxy_state = state.clone();
    tokio::spawn(async move {
        let _ = serve_proxy(listener, proxy_state).await;
    });
    (state, address)
}

fn get(host: &str, path: &str) -> EditableRequest {
    EditableRequest {
        scheme: "http".into(),
        host: host.into(),
        method: "GET".into(),
        path: path.into(),
        headers: vec![HeaderRecord {
            name: "Host".into(),
            value: host.into(),
        }],
        body: String::new(),
        body_encoding: Default::default(),
        preview_truncated: false,
    }
}

fn lines(targets: &[&str]) -> Vec<String> {
    targets
        .iter()
        .map(|target| format!("GET {target} HTTP/1.1"))
        .collect()
}

/// What each send came to: a target Sniper refused is said so, and not lost.
async fn replay_all(
    state: &Arc<AppState>,
    host: &str,
    targets: &[&str],
    version: Option<&str>,
) -> Vec<String> {
    let mut refused = Vec::new();
    for target in targets {
        let sent = send_replay_request(
            state.clone(),
            get(host, target),
            None,
            None,
            version.map(str::to_string),
        )
        .await;
        match sent {
            Ok(record) => assert_eq!(record.path, *target, "the row says another target"),
            Err(error) => refused.push(format!("{target}: {error}")),
        }
    }
    refused
}

#[tokio::test]
async fn replay_sends_the_target_as_written() {
    let (addr, seen) = origin().await;
    let (state, _) = start_proxy("target-replay").await;
    let refused = replay_all(&state, &addr.to_string(), TARGETS, None).await;
    assert_eq!(refused, [] as [String; 0]);
    assert_eq!(*seen.lock().unwrap(), lines(TARGETS));
}

#[tokio::test]
async fn replay_over_http2_sends_the_target_as_written() {
    let (addr, seen) = h2_origin().await;
    let (state, _) = start_proxy("target-replay-h2").await;
    let refused = replay_all(&state, &addr.to_string(), TARGETS, Some("HTTP/2")).await;
    assert_eq!(refused, [] as [String; 0]);
    assert_eq!(*seen.lock().unwrap(), TARGETS);
}

/// HTTP/2 has no headers of a connection, so the row says which went out
/// without a word before: Sniper leaves them out where HTTP/2 was asked for, and
/// the HTTP client where the server chose it.
#[tokio::test]
async fn a_row_says_which_headers_http2_left_out() {
    let names = |request: &Request<Incoming>| {
        let mut names: Vec<_> = request.headers().keys().map(|name| name.as_str()).collect();
        names.sort();
        names.join(" ")
    };
    let (state, _) = start_proxy("headers-h2").await;
    let insecure = RuntimeSettingsUpdate {
        upstream_insecure: Some(true),
        ..Default::default()
    };
    let runtime = &state.session().await.runtime;
    runtime.update(insecure).await.unwrap();
    let written = [
        ("Connection", "Upgrade, X-Hop"),
        ("Upgrade", "h2c"),
        ("X-Hop", "1"),
        ("Keep-Alive", "timeout=5"),
        ("TE", "deflate"),
        ("Trailer", "x-sum"),
        ("X-Kept", "1"),
    ];
    let (plain, plain_seen) = h2_origin_that_keeps(names).await;
    let (tls, tls_seen) = tls_origin_that_keeps(&["h2", "http/1.1"], names).await;
    let left_out = "Not sent over HTTP/2: connection, upgrade, x-hop, keep-alive, te";
    for (addr, seen, scheme, version, note, kept) in [
        (
            plain,
            plain_seen,
            "http",
            Some("HTTP/2"),
            format!("{left_out}, trailer."),
            "x-kept",
        ),
        (
            tls,
            tls_seen,
            "https",
            None,
            format!("{left_out}."),
            "trailer x-kept",
        ),
    ] {
        let mut request = get(&addr.to_string(), "/");
        request.scheme = scheme.into();
        for said in [vec![], vec![note]] {
            let version = version.map(str::to_string);
            let sent = request.clone();
            let row = send_replay_request(state.clone(), sent, None, None, version).await;
            let mut notes = row.unwrap().notes;
            notes.retain(|note| note.contains("HTTP/2"));
            assert_eq!(notes, said, "{scheme}");
            let more = written.map(|(name, value)| HeaderRecord {
                name: name.into(),
                value: value.into(),
            });
            request.headers.extend(more);
        }
        assert_eq!(seen.lock().unwrap()[1], kept, "{scheme}");
    }
}

// Over TLS the server picks the version, and a target override changes where the
// connection goes. Neither has a say in the target.
#[tokio::test]
async fn replay_over_tls_and_to_another_place_sends_the_target_as_written() {
    for (alpn, version) in [
        (&["h2", "http/1.1"][..], "HTTP/2.0"),
        (&["http/1.1"][..], "HTTP/1.1"),
    ] {
        let (addr, seen) = tls_origin(alpn).await;
        let (state, _) = start_proxy("target-replay-tls").await;
        let runtime = &state.session().await.runtime;
        runtime
            .update(RuntimeSettingsUpdate {
                upstream_insecure: Some(true),
                ..Default::default()
            })
            .await
            .unwrap();
        for target in TARGETS {
            for host in [addr.to_string(), "example.com".to_string()] {
                let mut request = get(&host, target);
                request.scheme = "https".into();
                let elsewhere = (host == "example.com").then(|| RequestTargetOverride {
                    scheme: "https".into(),
                    host: "127.0.0.1".into(),
                    port: addr.port().to_string(),
                });
                send_replay_request(state.clone(), request, elsewhere, None, None)
                    .await
                    .unwrap();
            }
        }
        let wanted: Vec<_> = TARGETS
            .iter()
            .flat_map(|target| vec![format!("{version} {target}"); 2])
            .collect();
        assert_eq!(*seen.lock().unwrap(), wanted);
    }
}

#[tokio::test]
async fn replay_through_a_chain_sends_the_target_as_written() {
    // The chain is the origin: it keeps the line it was asked with.
    let (addr, seen) = origin().await;
    let (state, _) = start_proxy("target-replay-chain").await;
    state
        .session()
        .await
        .runtime
        .update(RuntimeSettingsUpdate {
            upstream_proxy: Some(UpstreamProxy {
                enabled: true,
                url: format!("http://{addr}"),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    let refused = replay_all(&state, "example.com", TARGETS, None).await;
    assert_eq!(refused, [] as [String; 0]);
    let wanted: Vec<_> = TARGETS
        .iter()
        .map(|target| format!("GET http://example.com{target} HTTP/1.1"))
        .collect();
    assert_eq!(*seen.lock().unwrap(), wanted);
}

#[tokio::test]
async fn an_attack_sends_its_payload_as_written() {
    let (addr, seen) = origin().await;
    let (state, _) = start_proxy("target-fuzzer").await;
    let session = state.session().await;
    start_attack(
        state.clone(),
        session.clone(),
        get(&addr.to_string(), "/a/../$payload$"),
        TARGETS
            .iter()
            .map(|target| target[1..].to_string())
            .collect::<Vec<_>>(),
        None,
        None,
        None,
        FuzzerAttackOptions {
            attack_type: FuzzerAttackType::BatteringRam,
            url_encode: false,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        },
    )
    .await
    .unwrap();
    for _ in 0..3_000 {
        if seen.lock().unwrap().len() == TARGETS.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let wanted: Vec<_> = TARGETS
        .iter()
        .map(|target| format!("GET /a/..{target} HTTP/1.1"))
        .collect();
    assert_eq!(*seen.lock().unwrap(), wanted);
}

#[tokio::test]
async fn a_sequence_sends_its_targets_as_written() {
    let (addr, seen) = origin().await;
    let (state, _) = start_proxy("target-sequence").await;
    let session = state.session().await;
    let steps = TARGETS
        .iter()
        .map(|target| SequenceStep {
            id: Uuid::new_v4(),
            label: target.to_string(),
            request: get(&addr.to_string(), target),
            source_transaction_id: None,
            http_version: None,
            target: None,
            request_text: None,
            request_parse_error: None,
            extractions: Vec::new(),
        })
        .collect();
    let definition = SequenceDefinition {
        id: Uuid::new_v4(),
        name: "targets".into(),
        steps,
    };
    let run = run_sequence(state.clone(), session, definition, None, None)
        .await
        .unwrap();
    let errors: Vec<_> = run
        .step_results
        .iter()
        .filter_map(|step| step.error.clone())
        .collect();
    assert_eq!(errors, [] as [String; 0]);
    assert_eq!(*seen.lock().unwrap(), lines(TARGETS));
}

/// Sends raw bytes to the proxy and reads its answer to the end.
async fn through_proxy(proxy: SocketAddr, request: String) -> String {
    let mut stream = TcpStream::connect(proxy).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(30), stream.read_to_end(&mut answer)).await;
    String::from_utf8_lossy(&answer).into_owned()
}

#[tokio::test]
async fn the_proxy_relays_the_target_as_written() {
    let (addr, seen) = origin().await;
    let (_state, proxy) = start_proxy("target-relay").await;
    for target in TARGETS {
        let answer = through_proxy(
            proxy,
            format!(
                "GET http://{addr}{target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{target}: {answer}");
    }
    // In a tunnel the target has no host in it.
    for target in TARGETS {
        let mut stream = TcpStream::connect(proxy).await.unwrap();
        stream
            .write_all(format!("CONNECT {addr} HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }
        stream
            .write_all(
                format!("GET {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        let mut answer = Vec::new();
        let _ =
            tokio::time::timeout(Duration::from_secs(30), stream.read_to_end(&mut answer)).await;
        let answer = String::from_utf8_lossy(&answer).into_owned();
        assert!(answer.starts_with("HTTP/1.1 200"), "{target}: {answer}");
    }
    let mut wanted = lines(TARGETS);
    wanted.extend(lines(TARGETS));
    assert_eq!(*seen.lock().unwrap(), wanted);
}

#[tokio::test]
async fn an_edited_intercept_sends_the_target_as_written() {
    let (addr, seen) = origin().await;
    let (state, proxy) = start_proxy("target-held").await;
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
    for target in TARGETS {
        let client = tokio::spawn(through_proxy(
            proxy,
            format!("GET http://{addr}/held HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
        ));
        let mut held = Vec::new();
        for _ in 0..3_000 {
            held = session.intercepts.list().await;
            if !held.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let held = held.first().expect("the request is held");
        let mut request = session.intercepts.get(held.id).await.unwrap().request;
        request.path = (*target).into();
        session
            .intercepts
            .forward(held.id, request, true)
            .await
            .unwrap();
        for _ in 0..3_000 {
            let answers = session.response_intercepts.list().await;
            if let Some(answer) = answers.first() {
                let held = session.response_intercepts.get(answer.id).await.unwrap();
                session
                    .response_intercepts
                    .forward(answer.id, held.response, false)
                    .await
                    .unwrap();
                break;
            }
            if client.is_finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let answer = client.await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{target}: {answer}");
    }
    assert_eq!(*seen.lock().unwrap(), lines(TARGETS));
}

// The HTTP client's error quotes its own reading of the URL, in which the dot
// segments are gone: a person took it for what was sent.
#[tokio::test]
async fn what_is_said_of_a_failed_request_names_the_target_as_written() {
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = closed.local_addr().unwrap();
    drop(closed);
    let host = addr.to_string();
    let (state, proxy) = start_proxy("target-failed").await;
    let session = state.session().await;
    for path in ["/p/a/../b/x", "/p/%2e%2e/.%2e/x", "/q'/x"] {
        let target = format!("{path}?s='1'&f=../y");
        let request = get(&host, &target);
        let mut said = Vec::new();

        let replayed = send_replay_request(state.clone(), request.clone(), None, None, None).await;
        said.push(("Replay", replayed.unwrap_err().to_string()));

        let mut template = request.clone();
        template.path = "/$payload$".into();
        let attack = start_attack(
            state.clone(),
            session.clone(),
            template,
            vec![target[1..].to_string()],
            None,
            None,
            None,
            FuzzerAttackOptions {
                attack_type: FuzzerAttackType::BatteringRam,
                url_encode: false,
                concurrency: 1,
                delay: None,
                stop_match: None,
                by_agent: false,
                unspaced: Vec::new(),
            },
        )
        .await
        .unwrap();
        let mut attack = session.fuzzer.get(attack.id).await.unwrap();
        while attack.running {
            tokio::time::sleep(Duration::from_millis(5)).await;
            attack = session.fuzzer.get(attack.id).await.unwrap();
        }
        said.push(("Fuzzer", attack.results[0].note.clone().unwrap()));

        let definition = SequenceDefinition {
            id: Uuid::new_v4(),
            name: "failed".into(),
            steps: vec![SequenceStep {
                id: Uuid::new_v4(),
                label: "failed".into(),
                request,
                source_transaction_id: None,
                http_version: None,
                target: None,
                request_text: None,
                request_parse_error: None,
                extractions: Vec::new(),
            }],
        };
        let run = run_sequence(state.clone(), session.clone(), definition, None, None)
            .await
            .unwrap();
        said.push(("Sequence", run.step_results[0].error.clone().unwrap()));

        let answer = through_proxy(
            proxy,
            format!(
                "GET http://{host}{target} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        said.push(("the proxy's answer", answer));

        let rows = session.store.snapshot(Some(4)).await;
        assert_eq!(rows.len(), 4);
        for row in rows {
            assert_eq!(row.path, target);
            said.push(("the row", row.notes.join(" ")));
        }
        for (who, text) in &said {
            assert!(
                text.contains(&format!("http://{host}{target}")),
                "{who}: {text}"
            );
            assert!(text.contains("(os error"), "{who} gives no reason: {text}");
        }

        // The log names where it went, and leaves what the query holds out.
        let log = session.event_log.list(Some(20)).await;
        let failed: Vec<_> = log
            .iter()
            .filter(|entry| entry.title == "Upstream request failed")
            .take(4)
            .collect();
        assert_eq!(failed.len(), 4);
        for entry in failed {
            let text = &entry.message;
            assert!(
                text.contains(&format!("http://{host}{path}?…")),
                "log: {text}"
            );
            assert!(
                !text.contains("s='1'") && !text.contains("f=../y"),
                "log: {text}"
            );
            assert!(text.contains("(os error"), "log: {text}");
        }
    }

    // A target that is a whole URL can name a user: the log does not.
    let target = format!("http://user:secret@{host}/a@b?t=1");
    let sent = send_replay_request(state.clone(), get(&host, &target), None, None, None).await;
    assert!(sent.unwrap_err().to_string().contains(&target));
    let text = &session.event_log.list(Some(1)).await[0].message;
    assert!(text.contains("(os error") && text.contains("b?…"), "{text}");
    assert!(!text.contains("user") && !text.contains("secret"), "{text}");
}

// The log can be shown to others: it has no user, no password and nothing of a
// query, whatever stands in the target.
#[tokio::test]
async fn the_log_of_what_was_sent_has_no_user_and_no_query() {
    let (origin, _) = origin().await;
    let (state, _) = start_proxy("target-log").await;
    let session = state.session().await;
    let host = origin.to_string();
    for target in [
        format!("http://alice:hunter22@{host}/a"),
        format!("http://alice:p?hunter22@{host}/a"),
        "/search?q=a b&access_token=hunter22".to_string(),
        "/search?q=\"a\"&access_token=hunter22".to_string(),
    ] {
        let request = get(&host, &target);
        let sent = send_replay_request(state.clone(), request.clone(), None, None, None).await;
        sent.unwrap();
        let mut template = request;
        template.method = "\u{a7}GET\u{a7}".into();
        let options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::Sniper,
            url_encode: false,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        let payloads = vec!["GET".to_string()];
        let to = (None, None, None);
        let started = start_attack(
            state.clone(),
            session.clone(),
            template,
            payloads,
            to.0,
            to.1,
            to.2,
            options,
        );
        let attack = started.await.unwrap().id;
        while session.fuzzer.get(attack).await.unwrap().running {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let mut titles = Vec::new();
        for entry in session.event_log.list(Some(3)).await {
            let text = &entry.message;
            let said = ["alice", "hunter22", "access_token"];
            assert!(!said.iter().any(|it| text.contains(it)), "{target}: {text}");
            assert!(text.contains(&host), "{target}: {text}");
            titles.push(entry.title);
        }
        titles.sort();
        assert_eq!(titles, ["Completed", "Request sent", "Started"]);
    }
}

// The lines of what Intercept holds and of a WebSocket were built from the raw
// target, and a quote in a query ended what was cut from them.
#[tokio::test]
async fn the_log_of_what_is_held_and_of_a_websocket_has_no_query() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let socket = tokio_tungstenite::accept_async(stream).await;
                let _ = socket.unwrap().close(None).await;
            });
        }
    });
    let (origin, _) = origin().await;
    let (state, proxy) = start_proxy("target-log-held").await;
    let session = state.session().await;
    let hold = |held| RuntimeSettingsUpdate {
        intercept_enabled: Some(held),
        intercept_scope_only: Some(false),
        ..Default::default()
    };
    session.runtime.update(hold(true)).await.unwrap();
    let query = "q=\"a\"&access_token=hunter22";
    let page = format!(
        "GET http://{origin}/search?{query} HTTP/1.1\r\nHost: {origin}\r\nConnection: close\r\n\r\n"
    );
    let client = tokio::spawn(through_proxy(proxy, page));
    while session.intercepts.held().await == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let held = session.intercepts.list().await[0].id;
    let mut request = session.intercepts.get(held).await.unwrap().request;
    // A whole URL can name a user, and the row keeps what was sent.
    request.path = format!("http://alice:hunter22@{origin}/search?{query}");
    let queue = &session.intercepts;
    queue.forward(held, request, true).await.unwrap();
    let answers = &session.response_intercepts;
    while answers.list().await.is_empty() {
        assert!(!client.is_finished(), "the answer is held");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let held = answers.list().await[0].id;
    let answer = answers.get(held).await.unwrap().response;
    answers.forward(held, answer, false).await.unwrap();
    client.await.unwrap();

    session.runtime.update(hold(false)).await.unwrap();
    let upgrade = format!(
        "GET http://{host}/live?{query} HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\n\
         Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    let _open = tokio::spawn(through_proxy(proxy, upgrade));
    let titles = [
        "Request queued",
        "Response queued",
        "Session opened",
        "Session closed",
    ];
    let mut left = titles.to_vec();
    for _ in 0..3_000 {
        for entry in session.event_log.list(None).await {
            left.retain(|title| *title != entry.title);
            let text = &entry.message;
            let said = ["alice", "hunter22", "access_token"];
            assert!(
                !said.iter().any(|it| text.contains(it)),
                "{}: {text}",
                entry.title
            );
        }
        if left.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("not logged: {left:?}");
}
