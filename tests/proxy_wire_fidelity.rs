//! What an origin receives from Sniper, byte for byte, and what the history
//! keeps of it. Each test sends through a real proxy to an origin that keeps
//! every request as its bytes arrived.

use std::io::Write as _;
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use rcgen::generate_simple_self_signed;
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
    ClientConfig, RootCertStore, ServerConfig,
};
use sniper::{
    config::AppConfig,
    fuzzer::{start_attack, FuzzerAttackOptions, FuzzerAttackType},
    model::{EditableRequest, EditableResponse, HeaderRecord, TransactionRecord},
    proxy::{send_replay_request, serve_proxy},
    runtime::RuntimeSettingsUpdate,
    state::AppState,
    store::ListFilters,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

/// An origin on loopback that keeps each request as it arrived.
struct Origin {
    addr: SocketAddr,
    seen: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Origin {
    /// The kept request whose first line holds `marker`, once it has come.
    async fn request(&self, marker: &str) -> String {
        for _ in 0..3_000 {
            let found = self.seen.lock().unwrap().iter().find_map(|request| {
                let text = String::from_utf8_lossy(request).into_owned();
                text.lines()
                    .next()
                    .is_some_and(|line| line.contains(marker))
                    .then_some(text)
            });
            if let Some(found) = found {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the origin never received a request for {marker}");
    }
}

/// One request: its head, and a body by its Content-Length or by its chunks.
async fn read_request(stream: &mut (impl AsyncRead + Unpin)) -> Vec<u8> {
    let mut request = Vec::new();
    let mut byte = [0; 1];
    while !request.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).await.unwrap_or(0) == 0 {
            return request;
        }
        request.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&request).to_ascii_lowercase();
    let header = |name: &str| {
        head.lines()
            .find_map(|line| line.strip_prefix(name))
            .map(|value| value.trim().to_string())
    };
    let coding = header("transfer-encoding:");
    if coding.is_some_and(|value| value.split(", ").last() == Some("chunked")) {
        while !request.ends_with(b"0\r\n\r\n") {
            if stream.read(&mut byte).await.unwrap_or(0) == 0 {
                break;
            }
            request.push(byte[0]);
        }
    } else if let Some(length) = header("content-length:").and_then(|value| value.parse().ok()) {
        let mut body = vec![0; length];
        let _ = stream.read_exact(&mut body).await;
        request.extend(body);
    }
    request
}

async fn answer(mut stream: impl AsyncRead + AsyncWrite + Unpin, seen: Arc<Mutex<Vec<Vec<u8>>>>) {
    let request = read_request(&mut stream).await;
    seen.lock().unwrap().push(request);
    let _ = stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
        .await;
    let _ = stream.shutdown().await;
}

async fn origin() -> Origin {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer(stream, kept.clone()));
        }
    });
    Origin { addr, seen }
}

fn self_signed_acceptor() -> TlsAcceptor {
    let certificate = generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let config =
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
    TlsAcceptor::from(Arc::new(config))
}

async fn tls_origin() -> Origin {
    let acceptor = self_signed_acceptor();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (acceptor, kept) = (acceptor.clone(), kept.clone());
            tokio::spawn(async move {
                if let Ok(stream) = acceptor.accept(stream).await {
                    answer(stream, kept).await;
                }
            });
        }
    });
    Origin { addr, seen }
}

async fn start_proxy(name: &str) -> (Arc<AppState>, SocketAddr) {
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
    tokio::spawn(async move {
        let _ = serve_proxy(listener, proxy_state).await;
    });
    (state, address)
}

/// Sends raw bytes to the proxy and reads its answer to the end.
async fn through_proxy(proxy: SocketAddr, request: String) -> String {
    let mut stream = TcpStream::connect(proxy).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(30), stream.read_to_end(&mut answer)).await;
    String::from_utf8_lossy(&answer).into_owned()
}

/// The record of the request for `path`, once the history has it.
async fn record_for(state: &AppState, path: &str) -> TransactionRecord {
    let session = state.session().await;
    for _ in 0..3_000 {
        let found = session
            .store
            .list(&ListFilters::default())
            .await
            .into_iter()
            .find(|summary| summary.path == path && summary.method != "CONNECT");
        if let Some(summary) = found {
            return session.store.get(summary.id).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no record for {path}");
}

fn header<'a>(record: &'a TransactionRecord, name: &str) -> Vec<&'a str> {
    record
        .request
        .headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case(name))
        .map(|header| header.value.as_str())
        .collect()
}

fn editable(
    origin: &Origin,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> EditableRequest {
    EditableRequest {
        scheme: "http".into(),
        host: origin.addr.to_string(),
        method: method.into(),
        path: path.into(),
        headers: headers
            .iter()
            .map(|(name, value)| HeaderRecord {
                name: (*name).into(),
                value: (*value).into(),
            })
            .collect(),
        body: String::new(),
        body_encoding: Default::default(),
        preview_truncated: false,
    }
}

// A client's chunked request was kept with its `Transfer-Encoding: chunked`
// beside a body that had been read out of its chunks. Replay, Fuzzer and
// Sequence refuse a chunked message, so the row could not be sent again.
#[tokio::test]
async fn a_chunked_request_is_kept_as_one_that_can_be_sent_again() {
    let origin = origin().await;
    let (state, proxy) = start_proxy("wire-chunked").await;
    let target = origin.addr;
    let answer = through_proxy(
        proxy,
        format!(
            "POST http://{target}/chunked HTTP/1.1\r\nHost: {target}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n0\r\n\r\n"
        ),
    )
    .await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");

    let record = record_for(&state, "/chunked").await;
    assert_eq!(header(&record, "transfer-encoding"), Vec::<&str>::new());
    assert_eq!(header(&record, "content-length"), ["5"]);
    assert_eq!(record.request.body_preview, "hello");

    let mut again = record.editable_request();
    again.path = "/chunked-again".into();
    send_replay_request(state.clone(), again, None, Some(record.id), None)
        .await
        .expect("the kept request is sent again");
    let received = origin.request("/chunked-again").await;
    assert!(received.ends_with("\r\n\r\nhello"), "{received}");
}

// `Proxy-Connection` and `Proxy-Authorization` are a client's words to the
// proxy. The origin never received them, but the row kept them, and a row
// that was sent again from Replay gave them to the origin.
#[tokio::test]
async fn a_header_for_the_proxy_itself_is_not_kept_with_the_request() {
    let origin = origin().await;
    let (state, proxy) = start_proxy("wire-proxy-headers").await;
    let target = origin.addr;
    through_proxy(
        proxy,
        format!(
            "GET http://{target}/first HTTP/1.1\r\nHost: {target}\r\nProxy-Connection: keep-alive\r\nProxy-Authorization: Basic c3ludGhldGljOnZhbHVl\r\nX-Kept: yes\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    let first = origin.request("/first").await.to_ascii_lowercase();
    assert!(!first.contains("proxy-"), "{first}");

    let record = record_for(&state, "/first").await;
    assert_eq!(header(&record, "proxy-connection"), Vec::<&str>::new());
    assert_eq!(header(&record, "proxy-authorization"), Vec::<&str>::new());
    assert_eq!(header(&record, "x-kept"), ["yes"]);

    let mut again = record.editable_request();
    again.path = "/again".into();
    send_replay_request(state.clone(), again, None, Some(record.id), None)
        .await
        .unwrap();
    let again = origin.request("/again").await.to_ascii_lowercase();
    assert!(!again.contains("proxy-"), "{again}");
    assert!(again.contains("x-kept: yes"), "{again}");
}

// The HTTP client put `Accept: */*` on a request that had none, so the origin
// received a header that neither the client nor the operator had written.
#[tokio::test]
async fn a_request_with_no_accept_header_is_sent_with_none() {
    let origin = origin().await;
    let (state, proxy) = start_proxy("wire-accept").await;
    let target = origin.addr;
    through_proxy(
        proxy,
        format!(
            "GET http://{target}/proxied HTTP/1.1\r\nHost: {target}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    let proxied = origin.request("/proxied").await.to_ascii_lowercase();
    assert!(!proxied.contains("accept:"), "{proxied}");

    let replayed = editable(
        &origin,
        "GET",
        "/replayed",
        &[("Host", &target.to_string())],
    );
    send_replay_request(state.clone(), replayed, None, None, None)
        .await
        .unwrap();
    let replayed = origin.request("/replayed").await.to_ascii_lowercase();
    assert!(!replayed.contains("accept:"), "{replayed}");

    // One that the request carries is sent as it is.
    let asked = editable(
        &origin,
        "GET",
        "/asked",
        &[("Host", &target.to_string()), ("Accept", "text/plain")],
    );
    send_replay_request(state.clone(), asked, None, None, None)
        .await
        .unwrap();
    assert!(origin
        .request("/asked")
        .await
        .to_ascii_lowercase()
        .contains("accept: text/plain"));
}

// With Intercept on, a request that was held and forwarded as it came went
// out with a `Host` that Sniper had written again from the URL: lower case,
// and without a default port. Without Intercept the same request went out
// with the client's own `Host`, so turning Intercept on changed what the
// server received.
#[tokio::test]
async fn a_held_request_goes_out_with_the_host_the_client_wrote() {
    let origin = tls_origin().await;
    let (state, proxy) = start_proxy("wire-host").await;
    let port = origin.addr.port();
    let session = state.session().await;

    let send = |path: &'static str| {
        let state = state.clone();
        async move {
            let mut stream = TcpStream::connect(proxy).await.unwrap();
            stream
                .write_all(
                    format!("CONNECT localhost:{port} HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
            let mut roots = RootCertStore::empty();
            roots
                .add(CertificateDer::from(
                    state.certificates.root_der_bytes().to_vec(),
                ))
                .unwrap();
            let config = ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
            let mut tls = TlsConnector::from(Arc::new(config))
                .connect(ServerName::try_from("localhost").unwrap(), stream)
                .await
                .unwrap();
            tls.write_all(
                format!(
                    "GET {path} HTTP/1.1\r\nHost: LOCALHOST:{port}\r\nConnection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            let mut answer = Vec::new();
            let _ =
                tokio::time::timeout(Duration::from_secs(30), tls.read_to_end(&mut answer)).await;
        }
    };

    send("/streamed").await;
    let streamed = origin.request("/streamed").await;
    assert!(
        streamed.to_ascii_lowercase().contains("host:")
            && streamed.contains(&format!("LOCALHOST:{port}")),
        "{streamed}"
    );

    session
        .runtime
        .update(RuntimeSettingsUpdate {
            intercept_enabled: Some(true),
            intercept_scope_only: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    let client = tokio::spawn(send("/held"));
    let mut held = Vec::new();
    for _ in 0..3_000 {
        held = session.intercepts.list().await;
        if !held.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let held = held.first().expect("the request is held");
    let request = session.intercepts.get(held.id).await.unwrap().request;
    session
        .intercepts
        .forward(held.id, request, false)
        .await
        .unwrap();
    let forwarded = origin.request("/held").await;
    assert!(
        forwarded.contains(&format!("LOCALHOST:{port}")),
        "{forwarded}"
    );
    // Intercept holds the answer too; let it go so that the client ends.
    let mut answers = Vec::new();
    for _ in 0..3_000 {
        answers = session.response_intercepts.list().await;
        if !answers.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let answer = answers.first().expect("the answer is held");
    let response = session
        .response_intercepts
        .get(answer.id)
        .await
        .unwrap()
        .response;
    session
        .response_intercepts
        .forward(answer.id, response, false)
        .await
        .unwrap();
    client.await.unwrap();
}

/// Lets the held request go, with `edit` done to it.
async fn forward_held(
    session: &sniper::session::SessionContext,
    edit: impl Fn(&mut EditableRequest),
) {
    for _ in 0..500 {
        if let Some(held) = session.intercepts.list().await.first() {
            let mut request = session.intercepts.get(held.id).await.unwrap().request;
            edit(&mut request);
            session
                .intercepts
                .forward(held.id, request, true)
                .await
                .unwrap();
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the request is not held");
}

// The relay wrote a client's header names in lower case, put Host last and moved
// others where one had been taken out. A server that tells clients apart by the
// case and the order of their headers saw another client than without Sniper.
#[tokio::test]
async fn relayed_headers_keep_the_case_and_the_order_the_client_wrote() {
    let origin = origin().await;
    let (state, proxy) = start_proxy("wire-order").await;
    let target = origin.addr;
    let client = |line: &str, rest: &str| {
        format!(
            "{line} HTTP/1.1\r\nUser-Agent: test\r\nProxy-Connection: close\r\nhOst: {target}\r\n\
             X-Twice: 1\r\nConnection: close\r\nx-low: a\r\nX-TWICE: 2\r\nACCEPT: */*\r\n{rest}"
        )
    };
    let server = |line: &str, rest: &str| {
        format!(
            "{line} HTTP/1.1\r\nUser-Agent: test\r\nhOst: {target}\r\nX-Twice: 1\r\nX-TWICE: 2\r\n\
             x-low: a\r\nACCEPT: */*\r\n{rest}"
        )
    };

    through_proxy(proxy, client(&format!("GET http://{target}/get"), "\r\n")).await;
    assert_eq!(origin.request("/get").await, server("GET /get", "\r\n"));

    let body = "CONTENT-length: 2\r\nCookie: a=1\r\nX-Last: 1\r\n\r\nhi";
    through_proxy(proxy, client(&format!("POST http://{target}/post"), body)).await;
    assert_eq!(origin.request("/post").await, server("POST /post", body));

    // With Intercept on, the relay waits for the whole answer: another sender.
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
    let sent = client(&format!("POST http://{target}/held"), body);
    let waits = tokio::spawn(through_proxy(proxy, sent));
    forward_held(&session, |request| {
        request.body = "longer".into();
        let mut headers = request.headers.iter_mut();
        // As the client wrote it, since it goes out as it is shown.
        let length = headers.find(|header| header.name == "CONTENT-length");
        length.unwrap().value = "6".into();
    })
    .await;
    assert_eq!(
        origin.request("/held").await,
        server(
            "POST /held",
            "CONTENT-length: 6\r\nCookie: a=1\r\nX-Last: 1\r\n\r\nlonger"
        )
        // It is written by hand now, and this was in it.
        .replace("x-low", "Connection: close\r\nx-low")
    );
    waits.abort();

    let kept = record_for(&state, "/get").await;
    let names = kept.request.headers.iter().map(|header| &*header.name);
    assert_eq!(
        names.collect::<Vec<_>>(),
        [
            "User-Agent",
            "hOst",
            "X-Twice",
            "X-TWICE",
            "Connection",
            "x-low",
            "ACCEPT"
        ]
    );
}

/// The one rule of the session, for the header names of its requests.
async fn name_rule(state: &AppState, search: &str, replace: &str) {
    let rule = serde_json::json!({
        "id": uuid::Uuid::new_v4(), "enabled": true, "description": "One",
        "scope": "request", "target": "header_name", "search": search,
        "replace": replace, "regex": false, "case_sensitive": true,
    });
    let rules = vec![serde_json::from_value(rule).unwrap()];
    state.session().await.match_replace.replace_all(rules).await;
}

// To the rules every name of a proxied request was in lower case: one that knows
// the case did nothing to `X-Tok`, and what a rule wrote went out as `x-new`.
#[tokio::test]
async fn a_rule_sees_and_writes_header_names_as_the_client_wrote_them() {
    let origin = origin().await;
    let (state, proxy) = start_proxy("wire-rule-names").await;
    let target = origin.addr;
    let head = |line: &str, rest: &str| {
        format!("{line} HTTP/1.1\r\nhOst: {target}\r\nX-Tok: a\r\nx-low: 1\r\n{rest}\r\n")
    };
    for (path, (search, replace), wanted) in [
        ("/named", ("X-Tok", "X-Other"), ("X-Tok", "X-Other")),
        ("/unlike", ("x-tok", "X-Other"), ("", "")),
        (
            "/added",
            ("", "X-New: 1"),
            ("x-low: 1", "x-low: 1\r\nX-New: 1"),
        ),
    ] {
        name_rule(&state, search, replace).await;
        let line = format!("GET http://{target}{path}");
        through_proxy(proxy, head(&line, "Connection: close\r\n")).await;
        let (from, to) = wanted;
        let wanted = head(&format!("GET {path}"), "");
        let wanted = match from {
            "" => wanted,
            from => wanted.replace(from, to),
        };
        assert_eq!(origin.request(path).await, wanted);
        let row = record_for(&state, path).await;
        let names = row.request.headers.iter().map(|it| format!("{}:", it.name));
        let names = names.collect::<Vec<_>>().join(" ");
        for line in to.lines().filter(|line| line.contains("X-")) {
            assert!(
                names.contains(line.split(':').next().unwrap()),
                "{path}: {names}"
            );
        }
    }
}

// The row had both lines of a `Host` that a rule added, and a `Connection` with
// what it names. The server got the first `Host` and neither of the others.
#[tokio::test]
async fn what_a_rule_writes_of_host_and_connection_goes_out() {
    let origin = origin().await;
    let (state, proxy) = start_proxy("wire-rule-host").await;
    let target = origin.addr;
    for (path, added, kept) in [
        ("/host", "Host: second.example.com", "Connection: close\r\n"),
        (
            "/hop",
            "Connection: X-Foo",
            "Connection: close\r\nX-Foo: 1\r\n",
        ),
    ] {
        name_rule(&state, "", added).await;
        let page = format!("GET http://{target}{path} HTTP/1.1\r\nHost: {target}\r\n{kept}\r\n");
        through_proxy(proxy, page).await;
        let wanted = format!("GET {path} HTTP/1.1\r\nHost: {target}\r\n{kept}{added}\r\n\r\n");
        assert_eq!(origin.request(path).await, wanted);
        let row = record_for(&state, path).await;
        let listed = row.request.headers.iter();
        let listed: String = listed
            .map(|it| format!("{}: {}\r\n", it.name, it.value))
            .collect();
        assert!(wanted.contains(&format!("\r\n{listed}\r\n")), "{listed}");
    }
}

// What the client itself names in `Connection` is for the proxy and stays here,
// and the row had it with no word of that.
#[tokio::test]
async fn the_row_says_which_headers_connection_kept_from_the_server() {
    let origin = origin().await;
    let (state, proxy) = start_proxy("wire-hop").await;
    let target = origin.addr;
    for (path, connection, said) in [
        ("/named", "close, X-Foo, X-Absent", true),
        ("/plain", "close, TE, Keep-Alive", false),
    ] {
        let page = format!("GET http://{target}{path} HTTP/1.1\r\nHost: {target}\r\nConnection: {connection}\r\nKeep-Alive: 5\r\nX-Foo: 1\r\n\r\n");
        through_proxy(proxy, page).await;
        let kept = if said { "" } else { "X-Foo: 1\r\n" };
        let wanted = format!("GET {path} HTTP/1.1\r\nHost: {target}\r\n{kept}\r\n");
        assert_eq!(origin.request(path).await, wanted);
        let mut notes = record_for(&state, path).await.notes;
        notes.retain(|note| note.starts_with("Not sent"));
        let wanted =
            "Not sent: X-Foo. The Connection header names it, so it was for the proxy alone.";
        assert_eq!(notes, vec![wanted; said.into()]);
    }
}

// The handshake is written from the row, which has text alone: a byte that is not
// UTF-8 went out as U+FFFD, where a page has it as the client wrote it.
#[tokio::test]
async fn an_upgrade_keeps_the_bytes_that_are_not_utf_8() {
    let origin = origin().await;
    let (state, proxy) = start_proxy("wire-upgrade-bytes").await;
    let target = origin.addr;
    let own = b"X-L: caf\xe9\r\nx-l: caf\xe8\r\nCookie: a=\xe9\r\nX-Word: caf\xc3\xa9\r\n";
    for (path, added) in [("/own", ""), ("/rule", "X-New: 1\r\n")] {
        if !added.is_empty() {
            name_rule(&state, "", added.trim_end()).await;
        }
        let line = format!("GET http://{target}{path} HTTP/1.1\r\nHost: {target}\r\n");
        let upgrade = "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
        let mut stream = TcpStream::connect(proxy).await.unwrap();
        let sent = [line.as_bytes(), own, upgrade.as_bytes(), b"\r\n"].concat();
        stream.write_all(&sent).await.unwrap();
        origin.request(path).await;
        let came = origin.seen.lock().unwrap().pop().unwrap();
        let line = format!("GET {path} HTTP/1.1\r\nHost: {target}\r\n");
        let wanted = [line.as_bytes(), own, upgrade.as_bytes(), added.as_bytes()];
        let wanted = [&wanted.concat()[..], b"\r\n"].concat();
        assert_eq!(
            came.escape_ascii().to_string(),
            wanted.escape_ascii().to_string()
        );
    }
}

// What came after a chunked body was dropped: the client did not get it, and
// the row did not say so.
#[tokio::test]
async fn trailers_after_a_chunked_answer_reach_the_client_and_the_row() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = listener.local_addr().unwrap();
    let asked = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = read_request(&mut stream).await;
        let answer = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: X-Sum\r\n\r\n\
                      2\r\nok\r\n0\r\nX-Sum: abc\r\n\r\n";
        stream.write_all(answer.as_bytes()).await.unwrap();
        String::from_utf8(request).unwrap()
    });
    let (state, proxy) = start_proxy("wire-trailers").await;
    let request = format!(
        "GET http://{target}/sum HTTP/1.1\r\nHost: {target}\r\nTE: trailers\r\nConnection: TE, close\r\n\r\n"
    );
    let answer = through_proxy(proxy, request).await;
    assert!(asked.await.unwrap().contains("\r\nTE: trailers\r\n"));
    let (_, body) = answer.split_once("\r\n\r\n").unwrap();
    assert_eq!(
        body.to_ascii_lowercase(),
        "2\r\nok\r\n0\r\nx-sum: abc\r\n\r\n",
        "{answer}"
    );
    // The row is there from the start of the answer.
    let mut record = record_for(&state, "/sum").await;
    for _ in 0..500 {
        if !record.response_trailers.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        record = record_for(&state, "/sum").await;
    }
    let sum = HeaderRecord {
        name: "x-sum".into(),
        value: "abc".into(),
    };
    assert_eq!(record.response_trailers, [sum]);
}

// The HTTP client made `xchunked` into `xchunked, chunked` over a chunked body,
// without the Content-Length. How two servers read such a request is what the
// test is about, so it goes out as it is written, and the row has no note.
#[tokio::test]
async fn a_transfer_encoding_goes_out_as_it_is_written() {
    let origin = origin().await;
    let (state, _proxy) = start_proxy("wire-te-replay").await;
    let target = origin.addr.to_string();
    let mut request = editable(
        &origin,
        "POST",
        "/te",
        &[
            ("Host", &target),
            ("Transfer-Encoding", "xchunked"),
            ("Content-Length", "4"),
        ],
    );
    request.body = "abcd".into();
    let record = send_replay_request(state.clone(), request, None, None, None)
        .await
        .unwrap();
    let received = origin.request("/te").await;
    assert!(
        received.contains("\r\nTransfer-Encoding: xchunked\r\nContent-Length: 4\r\n"),
        "{received}"
    );
    let notes = &record.notes;
    assert!(
        !notes.iter().any(|note| note.contains("Transfer-Encoding")),
        "{notes:?}"
    );
}

// A captured gzip body is kept as text to be read and edited, so Replay sends
// it as that text. Nothing said that the server got another form than before.
#[tokio::test]
async fn a_body_sent_again_without_its_compression_is_said_on_the_row() {
    let origin = origin().await;
    let (state, proxy) = start_proxy("wire-gzip-replay").await;
    let target = origin.addr;
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), Default::default());
    gzip.write_all(b"{\"user\":\"alice\"}").unwrap();
    let body = gzip.finish().unwrap();
    let mut raw = format!(
        "POST http://{target}/gzip HTTP/1.1\r\nHost: {target}\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    raw.extend(body);
    let mut client = TcpStream::connect(proxy).await.unwrap();
    client.write_all(&raw).await.unwrap();
    client.read_to_end(&mut Vec::new()).await.unwrap();
    let captured = record_for(&state, "/gzip").await;

    let note = "Sent without the compression of the original (Content-Encoding: gzip).".to_string();
    let send = async |request: EditableRequest| {
        send_replay_request(state.clone(), request, None, Some(captured.id), None)
            .await
            .unwrap()
    };
    let mut request = captured.editable_request();
    request.path = "/untouched".into();
    let sent = send(request.clone()).await;
    let received = origin.request("/untouched").await.to_ascii_lowercase();
    assert!(!received.contains("content-encoding"), "{received}");
    assert!(received.ends_with("{\"user\":\"alice\"}"), "{received}");
    assert!(sent.notes.contains(&note), "{:?}", sent.notes);

    // One with no body, or with an encoding of its own, lost nothing.
    let mut bare = request.clone();
    bare.body.clear();
    request.headers.push(HeaderRecord {
        name: "Content-Encoding".into(),
        value: "br".into(),
    });
    for other in [bare, request] {
        let sent = send(other).await;
        assert!(!sent.notes.contains(&note), "{:?}", sent.notes);
    }
}

// An edit goes out as it is written, but not where the client signs in a
// connection: that one is the relay's, and a request on it is sent with its
// Content-Length. The row showed a Transfer-Encoding as if the origin had it.
#[tokio::test]
async fn an_edit_on_a_connection_that_is_signed_in_is_said_to_leave_a_transfer_encoding_out() {
    let origin = origin().await;
    let (state, proxy) = start_proxy("wire-te-held").await;
    let target = origin.addr;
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
    let client = tokio::spawn(through_proxy(
        proxy,
        format!(
            "POST http://{target}/held HTTP/1.1\r\nHost: {target}\r\nAuthorization: NTLM AAAA\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd"
        ),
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
    request.headers.push(HeaderRecord {
        name: "Transfer-Encoding".into(),
        value: "xchunked".into(),
    });
    session
        .intercepts
        .forward(held.id, request, true)
        .await
        .unwrap();
    let received = origin.request("/held").await.to_ascii_lowercase();
    assert!(!received.contains("transfer-encoding"), "{received}");
    assert!(received.contains("content-length: 4"), "{received}");

    let mut answers = Vec::new();
    for _ in 0..3_000 {
        answers = session.response_intercepts.list().await;
        if !answers.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let answer = answers.first().expect("the answer is held");
    let response = session
        .response_intercepts
        .get(answer.id)
        .await
        .unwrap()
        .response;
    session
        .response_intercepts
        .forward(answer.id, response, false)
        .await
        .unwrap();
    client.await.unwrap();
    let record = record_for(&state, "/held").await;
    assert!(
        record
            .notes
            .iter()
            .any(|note| note.contains("Transfer-Encoding") && note.contains("not")),
        "{:?}",
        record.notes
    );
}

// hyper keeps to HTTP/1.0 on a connection whose last answer was that. The next
// request then went out as HTTP/1.0 with a `connection: keep-alive` that nobody
// wrote, and one in chunks without its body, while its row said HTTP/1.1.
#[tokio::test]
async fn a_request_after_an_http_1_0_answer_goes_out_as_it_came() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = listener.local_addr().unwrap();
    let (heads, mut seen) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let heads = heads.clone();
            tokio::spawn(async move {
                loop {
                    let head = read_request(&mut stream).await;
                    if head.is_empty() {
                        break;
                    }
                    heads.send(head).unwrap();
                    let answer =
                        b"HTTP/1.0 200 OK\r\nConnection: keep-alive\r\nContent-Length: 2\r\n\r\nhi";
                    stream.write_all(answer).await.unwrap();
                }
            });
        }
    });
    let (_state, proxy) = start_proxy("wire-after-http-1-0").await;
    for path in ["/first", "/second"] {
        let request = format!(
            "GET http://{origin}{path} HTTP/1.1\r\nHost: {origin}\r\nConnection: close\r\n\r\n"
        );
        let answer = through_proxy(proxy, request).await;
        assert!(answer.ends_with("hi"), "{answer}");
        let head = String::from_utf8(seen.recv().await.unwrap()).unwrap();
        assert!(
            head.starts_with(&format!("GET {path} HTTP/1.1\r\n")),
            "{head}"
        );
        assert!(!head.contains("keep-alive"), "{head}");
    }
}

/// What a client got of the answer of `origin` to `path`, after `edit` in Intercept.
async fn edited_in_intercept(
    state: &AppState,
    proxy: SocketAddr,
    origin: SocketAddr,
    path: &str,
    edit: impl FnOnce(&mut EditableResponse),
) -> Vec<u8> {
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
    let mut client = TcpStream::connect(proxy).await.unwrap();
    let request = format!(
        "GET http://{origin}{path} HTTP/1.1\r\nHost: {origin}\r\nConnection: close\r\n\r\n"
    );
    client.write_all(request.as_bytes()).await.unwrap();
    let mut held = Vec::new();
    for _ in 0..3_000 {
        held = session.intercepts.list().await;
        if !held.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let held = held.first().expect("the request is held");
    let request = session.intercepts.get(held.id).await.unwrap().request;
    session
        .intercepts
        .forward(held.id, request, false)
        .await
        .unwrap();
    let mut answers = Vec::new();
    for _ in 0..3_000 {
        answers = session.response_intercepts.list().await;
        if !answers.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let answer = answers.first().expect("the answer is held");
    let answers = &session.response_intercepts;
    let mut response = answers.get(answer.id).await.unwrap().response;
    edit(&mut response);
    answers.forward(answer.id, response, true).await.unwrap();
    let mut got = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(30), client.read_to_end(&mut got)).await;
    got
}

// A response that Intercept changed is kept beside what the server sent, for
// the scan to judge the server by. What the server sent has headers and a body
// and no status, so the record keeps that too when the edit changes it.
#[tokio::test]
async fn a_response_edited_to_another_status_keeps_the_status_the_server_sent() {
    let origin = origin().await;
    let (state, proxy) = start_proxy("wire-edited-status").await;
    let received = edited_in_intercept(&state, proxy, origin.addr, "/edited", |response| {
        assert_eq!(response.status, 200);
        response.status = 404;
    })
    .await;
    assert!(
        received.starts_with(b"HTTP/1.1 404"),
        "{}",
        String::from_utf8_lossy(&received)
    );
    let record = record_for(&state, "/edited").await;
    assert_eq!(
        (record.status, record.original_status),
        (Some(404), Some(200))
    );
}

// An edit of one header sent the others on as the editor shows them, with
// U+FFFD in place of each byte that is not UTF-8. An edited request keeps them.
#[tokio::test]
async fn an_edited_response_keeps_the_bytes_that_are_not_utf_8() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_request(&mut stream).await;
        let answer = b"HTTP/1.1 200 OK\r\nX-Name: caf\xe9\r\nX-Name: caf\xe8\r\nX-Other: \xe9\r\nContent-Length: 2\r\n\r\nhi";
        stream.write_all(answer).await.unwrap();
    });
    let (state, proxy) = start_proxy("wire-edited-bytes").await;
    let received = edited_in_intercept(&state, proxy, origin, "/bytes", |response| {
        let other = response.headers.iter_mut().find(|it| it.name == "x-other");
        other.unwrap().value = "\u{e9}".into();
    })
    .await;
    let has = |line: &[u8]| received.windows(line.len()).any(|part| part == line);
    let shown = String::from_utf8_lossy(&received);
    assert!(has(b"X-Name: caf\xe9\r\nX-Name: caf\xe8\r\n"), "{shown}");
    // What was typed goes out as that.
    assert!(has("X-Other: \u{e9}\r\n".as_bytes()), "{shown}");
}

// `HTTP/1.1 201 Made`, typed in Intercept, reached the client as `201 Created`,
// and the editor did not show the words that the server had sent.
#[tokio::test]
async fn an_edited_response_goes_out_with_the_words_beside_its_status() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            read_request(&mut stream).await;
            let answer = b"HTTP/1.1 200 Very Fine\r\nContent-Length: 2\r\n\r\nhi";
            stream.write_all(answer).await.unwrap();
        }
    });
    let (state, proxy) = start_proxy("wire-edited-words").await;
    for (status, words, line) in [
        (200, Some("Very Fine"), "HTTP/1.1 200 Very Fine"),
        (201, Some("Made"), "HTTP/1.1 201 Made"),
        (777, Some("Lucky"), "HTTP/1.1 777 Lucky"),
        (200, Some(""), "HTTP/1.1 200 "),
        // Who says nothing of them, as an older sniper-cli.
        (200, None, "HTTP/1.1 200 Very Fine"),
        (201, None, "HTTP/1.1 201 Created"),
    ] {
        let received = edited_in_intercept(&state, proxy, origin, "/words", |response| {
            let mut held = serde_json::to_value(&*response).unwrap();
            assert_eq!(held["reason"], "Very Fine", "what the editor shows");
            held["status"] = status.into();
            held["reason"] = words.into();
            *response = serde_json::from_value(held).unwrap();
        })
        .await;
        let received = String::from_utf8_lossy(&received);
        assert_eq!(received.split("\r\n").next(), Some(line));
    }
}

// The request went out and the server answered. Intercept holds the answer,
// and the client gives up before the operator lets it go, as a client with a
// short timeout does. The request's future is dropped with the connection,
// and the row went with it: History had nothing for a request that the server
// had taken and the operator had seen answered.
#[tokio::test]
async fn a_request_whose_client_leaves_while_its_answer_is_held_keeps_its_row() {
    let origin = origin().await;
    let (state, proxy) = start_proxy("wire-gone-client").await;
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
    let authority = origin.addr;
    let mut client = TcpStream::connect(proxy).await.unwrap();
    client
        .write_all(
            format!("GET http://{authority}/gone HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
    let mut held = Vec::new();
    for _ in 0..3_000 {
        held = session.intercepts.list().await;
        if !held.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let held = held.first().expect("the request is held");
    let request = session.intercepts.get(held.id).await.unwrap().request;
    session
        .intercepts
        .forward(held.id, request, false)
        .await
        .unwrap();
    let mut answers = Vec::new();
    for _ in 0..3_000 {
        answers = session.response_intercepts.list().await;
        if !answers.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(answers.len(), 1, "the answer is held");

    drop(client);

    let record = record_for(&state, "/gone").await;
    assert_eq!(record.status, Some(200));
    assert!(
        record
            .notes
            .iter()
            .any(|note| note.contains("client") && note.contains("Intercept")),
        "{:?}",
        record.notes
    );
}

// Intercept holds the request itself, and its client gives up before the
// operator decides. The request never went out, and nothing said that it had
// come: the queue lost it, and History had no row.
#[tokio::test]
async fn a_held_request_whose_client_leaves_keeps_its_row() {
    let websocket = "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
    for upgrade in ["", websocket] {
        let origin = origin().await;
        let (state, proxy) = start_proxy("wire-held-client-left").await;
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
        let authority = origin.addr;
        let mut client = TcpStream::connect(proxy).await.unwrap();
        client
            .write_all(
                format!(
                    "GET http://{authority}/left HTTP/1.1\r\nHost: {authority}\r\nX-Kept: yes\r\n{upgrade}\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        for _ in 0..3_000 {
            if session.intercepts.held().await == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(session.intercepts.held().await, 1);

        drop(client);

        let record = record_for(&state, "/left").await;
        assert_eq!((record.status, record.response.is_none()), (None, true));
        assert_eq!(header(&record, "x-kept"), ["yes"]);
        assert!(
            record
                .notes
                .iter()
                .any(|note| note.contains("Not sent") && note.contains("Intercept")),
            "{:?}",
            record.notes
        );
        assert!(origin.seen.lock().unwrap().is_empty());
        assert_eq!(session.intercepts.held().await, 0);
    }
}

// History, Replay and a replace rule read a compressed body. Intercept showed
// its raw bytes, so it could be neither read nor edited there.
#[tokio::test]
async fn a_held_compressed_request_is_read_decoded_and_forwarded_as_it_came() {
    let origin = origin().await;
    let (state, proxy) = start_proxy("wire-held-gzip").await;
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
    let plain = r#"{"user":"alice","role":"user"}"#;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut encoder, plain.as_bytes()).unwrap();
    let compressed = encoder.finish().unwrap();

    for (path, edit) in [("/as-it-came", false), ("/edited", true)] {
        let (host, length) = (origin.addr, compressed.len());
        let mut request = format!(
            "POST http://{host}{path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        request.extend(&compressed);
        let client = tokio::spawn(async move {
            let mut stream = TcpStream::connect(proxy).await.unwrap();
            stream.write_all(&request).await.unwrap();
            let _ = stream.read_to_end(&mut Vec::new()).await;
        });
        for _ in 0..3_000 {
            if session.intercepts.held().await == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let id = session.intercepts.list().await[0].id;
        let mut held = session.intercepts.get(id).await.unwrap().request;
        assert_eq!(held.body, plain);
        let shown = |name: &str| {
            let mut headers = held.headers.iter();
            headers
                .find(|header| header.name.eq_ignore_ascii_case(name))
                .map(|header| header.value.clone())
        };
        assert_eq!(shown("content-encoding"), None);
        assert_eq!(shown("content-length"), Some(plain.len().to_string()));
        if edit {
            held.body = plain.replace(r#""role":"user""#, r#""role":"boss""#);
        }
        session.intercepts.forward(id, held, edit).await.unwrap();
        // Its answer is held too.
        while !client.is_finished() {
            session.response_intercepts.forward_all().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        origin.request(path).await;
        let sent = origin.seen.lock().unwrap().last().unwrap().clone();
        let text = String::from_utf8_lossy(&sent).to_ascii_lowercase();
        assert_eq!(text.contains("content-encoding: gzip"), !edit, "{text}");
        if edit {
            assert!(
                text.ends_with(r#"{"user":"alice","role":"boss"}"#),
                "{text}"
            );
        } else {
            assert!(sent.ends_with(&compressed), "{text}");
        }
        let record = record_for(&state, path).await;
        assert_eq!(record.original_request.is_some(), edit);
    }
}

/// An origin that takes a request and does not answer it. It says when it
/// has one.
async fn silent_origin() -> (SocketAddr, tokio::sync::mpsc::UnboundedReceiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (taken, has_request) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let taken = taken.clone();
            tokio::spawn(async move {
                let _ = read_request(&mut stream).await;
                let _ = taken.send(());
                tokio::time::sleep(Duration::from_secs(60)).await;
                drop(stream);
            });
        }
    });
    (addr, has_request)
}

// A client that gives up before the server answers takes the request's future
// with its connection, and nothing was recorded: the server had the request,
// and History had no row for it. So with Intercept off, where the answer is
// streamed, and with it on, where the answer is read whole first.
#[tokio::test]
async fn a_request_whose_client_leaves_before_the_answer_keeps_its_row() {
    for intercept in [false, true] {
        let (origin, mut has_request) = silent_origin().await;
        let (state, proxy) = start_proxy("wire-unanswered").await;
        let session = state.session().await;
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                intercept_enabled: Some(intercept),
                intercept_scope_only: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        let mut client = TcpStream::connect(proxy).await.unwrap();
        client
            .write_all(
                format!(
                    "POST http://{origin}/unanswered HTTP/1.1\r\nHost: {origin}\r\nContent-Length: 4\r\n\r\nbody"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        if intercept {
            let mut held = Vec::new();
            for _ in 0..3_000 {
                held = session.intercepts.list().await;
                if !held.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let held = held.first().expect("the request is held");
            let request = session.intercepts.get(held.id).await.unwrap().request;
            session
                .intercepts
                .forward(held.id, request, false)
                .await
                .unwrap();
        }
        tokio::time::timeout(Duration::from_secs(30), has_request.recv())
            .await
            .expect("the origin has the request");

        drop(client);

        let record = record_for(&state, "/unanswered").await;
        assert_eq!(
            (record.status, record.response.is_none()),
            (None, true),
            "intercept: {intercept}"
        );
        assert_eq!(record.request.body_preview, "body");
        assert!(
            record
                .notes
                .iter()
                .any(|note| note.contains("before") && note.contains("answer")),
            "intercept: {intercept}: {:?}",
            record.notes
        );
    }
}

/// Sends the request as Replay does, in a task that can be stopped as a
/// caller that goes away stops it.
fn replay_in_a_task(
    state: &Arc<AppState>,
    request: EditableRequest,
) -> tokio::task::JoinHandle<()> {
    let state = state.clone();
    tokio::spawn(async move {
        let _ = send_replay_request(state, request, None, None, None).await;
    })
}

// Cancel in Replay ends the call that sends, and the send was dropped with it:
// the server had the request, and History had no row for it. Pausing capture
// takes no Replay row away, so it does not take this one.
#[tokio::test]
async fn a_replay_send_that_is_cancelled_before_the_answer_keeps_its_row() {
    for (method, body) in [("POST", "body"), ("GET", "")] {
        let (addr, mut has_request) = silent_origin().await;
        let origin = Origin {
            addr,
            seen: Default::default(),
        };
        let (state, _) = start_proxy("wire-replay-cancelled").await;
        let session = state.session().await;
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                http_capture_enabled: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        let mut request = editable(&origin, method, "/cancelled", &[]);
        request.body = body.into();
        let send = replay_in_a_task(&state, request);
        tokio::time::timeout(Duration::from_secs(30), has_request.recv())
            .await
            .expect("the origin has the request");

        send.abort();

        let record = record_for(&state, "/cancelled").await;
        assert_eq!((record.status, record.response.is_none()), (None, true));
        assert_eq!(record.request.body_preview, body);
        for part in ["Replay", "may have reached the server"] {
            assert!(
                record.notes.iter().any(|note| note.contains(part)),
                "{method}: {part}: {:?}",
                record.notes
            );
        }
    }
}

// Stopping an attack drops the requests that wait for their answers.
#[tokio::test]
async fn a_request_of_a_stopped_attack_keeps_its_row() {
    let (addr, mut has_request) = silent_origin().await;
    let origin = Origin {
        addr,
        seen: Default::default(),
    };
    let (state, _) = start_proxy("wire-attack-stopped").await;
    let session = state.session().await;
    let attack = start_attack(
        state.clone(),
        session.clone(),
        editable(&origin, "GET", "/$payload$", &[]),
        vec!["stopped".into()],
        None,
        None,
        None,
        FuzzerAttackOptions {
            attack_type: FuzzerAttackType::BatteringRam,
            url_encode: true,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        },
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(30), has_request.recv())
        .await
        .expect("the origin has the request");

    assert!(session.fuzzer.stop(Some(attack.id)).await);

    let record = record_for(&state, "/stopped").await;
    assert_eq!((record.status, record.response.is_none()), (None, true));
}

// So does a send that is cancelled while its connection is still being made,
// like one whose connection fails.
#[tokio::test]
async fn a_replay_send_that_is_cancelled_while_it_connects_keeps_its_row() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = Origin {
        addr: listener.local_addr().unwrap(),
        seen: Default::default(),
    };
    let (state, _) = start_proxy("wire-replay-not-sent").await;
    let mut request = editable(&origin, "POST", "/not-sent", &[]);
    request.scheme = "https".into();
    request.body = "body".into();
    let send = replay_in_a_task(&state, request);
    // The server takes the connection and never answers in TLS.
    let (mut stream, _) = listener.accept().await.unwrap();
    stream.read_exact(&mut [0; 5]).await.unwrap();

    send.abort();

    let record = record_for(&state, "/not-sent").await;
    assert_eq!((record.status, record.response.is_none()), (None, true));
}

// Many servers end a TLS connection without saying so in TLS (close_notify),
// and rustls gives that another error than the end of a plain connection. The
// request that met such an end got a 502, where a browser sends it again, and
// the row did not have what came of an answer.
#[tokio::test]
async fn a_tls_connection_that_ends_without_a_word_is_one_that_closed() {
    let acceptor = self_signed_acceptor();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let told = seen.clone();
    // Each connection answers one request, begins an answer to `/half` and
    // hangs up on any other, always without a close_notify.
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (acceptor, told) = (acceptor.clone(), told.clone());
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(stream).await else {
                    return;
                };
                for turn in 0.. {
                    let request = String::from_utf8(read_request(&mut stream).await).unwrap();
                    if request.is_empty() {
                        return;
                    }
                    let path = request.split(' ').nth(1).unwrap().to_string();
                    told.lock().unwrap().push(path.clone());
                    let answer = match (&*path, turn) {
                        ("/half", _) => "HTTP/1.1 200 OK\r\nX-Shop: to",
                        (_, 0) => "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nworld",
                        _ => return,
                    };
                    stream.write_all(answer.as_bytes()).await.unwrap();
                    stream.flush().await.unwrap();
                    if path == "/half" {
                        return;
                    }
                }
            });
        }
    });
    let (state, proxy) = start_proxy("no-close-notify").await;
    let get = |path: &str| {
        format!(
            "GET https://{address}{path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
        )
    };
    for path in ["/first", "/second"] {
        let answer = through_proxy(proxy, get(path)).await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{path}: {answer}");
        // The connection goes back to the pool when the body is read.
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(*seen.lock().unwrap(), ["/first", "/second", "/second"]);
    let notes = record_for(&state, "/second").await.notes;
    assert!(
        notes[0].ends_with("the request was sent again."),
        "{notes:?}"
    );

    // One that began to answer has taken the request: it is asked once.
    let answer = through_proxy(proxy, get("/half")).await;
    assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");
    let row = record_for(&state, "/half").await;
    let shown = row.response.unwrap().body_preview;
    assert!(shown.ends_with("HTTP/1.1 200 OK\r\nX-Shop: to"), "{shown}");
    let half = |path: &&String| *path == "/half";
    assert_eq!(seen.lock().unwrap().iter().filter(half).count(), 1);
    assert!(!row.notes[0].contains("sent again"), "{:?}", row.notes);
}
