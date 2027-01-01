//! gRPC through the proxy: a client and an origin that speak HTTP/2 alone, as
//! gRPC libraries do, with the proxy between them. The status of a call comes
//! in the trailers, after the body.

use std::{convert::Infallible, net::SocketAddr, sync::Arc, time::Duration};

use base64::{engine::general_purpose::STANDARD, Engine};
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Request, Response};
use http_body_util::{combinators::BoxBody, BodyExt, Full, StreamBody};
use hyper::{
    body::{Frame, Incoming},
    client::conn::http2::SendRequest,
    service::service_fn,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rcgen::generate_simple_self_signed;
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
    ClientConfig, RootCertStore, ServerConfig,
};
use sniper::{
    config::AppConfig,
    model::{EditableRequest, HeaderRecord, TransactionRecord},
    proxy::{send_replay_request, serve_proxy},
    runtime::RuntimeSettingsUpdate,
    state::AppState,
    store::ListFilters,
    upstream_proxy::UpstreamProxy,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, Notify},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

trait Io: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Io for T {}

type Body = BoxBody<Bytes, Infallible>;
type Frames = mpsc::UnboundedSender<Frame<Bytes>>;

/// One gRPC message: a flag, a length, and the bytes.
fn message(text: &str) -> Bytes {
    let mut message = vec![0];
    message.extend((text.len() as u32).to_be_bytes());
    message.extend(text.as_bytes());
    message.into()
}

fn status(code: &'static str, text: &'static str) -> HeaderMap {
    let mut trailers = HeaderMap::new();
    trailers.insert("grpc-status", HeaderValue::from_static(code));
    trailers.insert("grpc-message", HeaderValue::from_static(text));
    trailers
}

/// A body whose frames are sent as the test goes on.
fn as_it_comes() -> (Frames, Body) {
    let (frames, mut from) = mpsc::unbounded_channel();
    let body =
        futures_util::stream::poll_fn(move |context| from.poll_recv(context).map(|it| it.map(Ok)));
    (frames, StreamBody::new(body).boxed())
}

async fn serve_call(request: Request<Incoming>, go_on: Arc<Notify>) -> Response<Body> {
    let path = request.uri().path().to_owned();
    let te = request.headers().get("te").cloned();
    let authority = request.uri().authority().unwrap().to_string();
    let host = request.headers().get("host").cloned();
    let (frames, body) = as_it_comes();
    let mut answer = Response::builder().header("content-type", "application/grpc");
    if let Some(te) = te {
        answer = answer.header("x-te", te);
    }
    answer = answer.header("x-authority", authority);
    if let Some(host) = host {
        answer = answer.header("x-host", host);
    }
    if path == "/echo.Echo/Silent" {
        let _ = request.into_body().collect().await;
        go_on.notify_one();
        return std::future::pending().await;
    }
    if let Some(large) = request.headers().get("x-large") {
        answer = answer.header("x-large", large);
    }
    let mut ends = status("0", "fine");
    if let Some(large) = request.headers().get("x-large") {
        ends.insert("x-large", large.clone());
    }
    if path == "/echo.Echo/Missing" {
        // An error before any message: the status is in the headers.
        let answer = answer.header("grpc-status", "12");
        return answer.body(Full::default().boxed()).unwrap();
    }
    tokio::spawn(async move {
        let mut asked = request.into_body();
        match path.as_str() {
            "/echo.Echo/Unary" => {
                let asked = asked.collect().await.unwrap().to_bytes();
                let _ = frames.send(Frame::data(asked));
            }
            // More than every window on the way.
            "/echo.Echo/Flood" => {
                for _ in 0..100 {
                    let _ = frames.send(Frame::data(vec![0; 65_536].into()));
                }
            }
            "/echo.Echo/Deaf" => go_on.notified().await,
            "/echo.Echo/ServerStream" => {
                let _ = frames.send(Frame::data(message("one")));
                go_on.notified().await;
                let _ = frames.send(Frame::data(message("two")));
            }
            _ => {
                while let Some(Ok(frame)) = asked.frame().await {
                    // The end of the request comes as a frame with nothing in it.
                    let said = frame.into_data().unwrap();
                    if !said.is_empty() {
                        let _ = frames.send(Frame::data(said));
                    }
                }
            }
        }
        let _ = frames.send(Frame::trailers(ends));
    });
    answer.body(body).unwrap()
}

/// What a connection has of its own: no window of these tests' own servers and
/// clients is what stops a call.
const WINDOW: u32 = i32::MAX as u32;
const HEADERS_LIST: u32 = 1 << 20;

async fn serve_connection(stream: impl Io, go_on: Arc<Notify>, calls: u32) {
    let service = service_fn(move |request| {
        let go_on = go_on.clone();
        async move { Ok::<_, Infallible>(serve_call(request, go_on).await) }
    });
    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
        .initial_connection_window_size(WINDOW)
        .max_header_list_size(HEADERS_LIST)
        .max_concurrent_streams(calls)
        .serve_connection(TokioIo::new(stream), service)
        .await;
}

/// Gives back in HTTP/1.1 the bytes of a request that ends in HELLO.
async fn give_back(mut stream: impl Io) {
    let mut came = Vec::new();
    while !came.ends_with(b"HELLO") {
        if !matches!(stream.read_buf(&mut came).await, Ok(1..)) {
            return;
        }
    }
    let length = came.len();
    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n");
    let _ = stream.write_all(&[head.as_bytes(), &came].concat()).await;
    let _ = stream.shutdown().await;
}

/// An origin on loopback that speaks HTTP/2, and HTTP/1.1 to who asks for that
/// alone.
async fn origin(tls: bool, go_on: Arc<Notify>) -> SocketAddr {
    origin_that_takes(200, tls, go_on).await
}

/// One that has no more than `calls` open at once on a connection.
async fn origin_that_takes(calls: u32, tls: bool, go_on: Arc<Notify>) -> SocketAddr {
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
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (acceptor, go_on) = (acceptor.clone(), go_on.clone());
            tokio::spawn(async move {
                if !tls {
                    serve_connection(stream, go_on, calls).await;
                } else if let Ok(stream) = acceptor.accept(stream).await {
                    match stream.get_ref().1.alpn_protocol() {
                        Some(b"http/1.1") => give_back(stream).await,
                        _ => serve_connection(stream, go_on, calls).await,
                    }
                }
            });
        }
    });
    address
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

/// A CONNECT tunnel to `origin`.
async fn tunnel(proxy: SocketAddr, origin: SocketAddr) -> TcpStream {
    tunnel_to(proxy, &format!("localhost:{}", origin.port())).await
}

async fn tunnel_to(proxy: SocketAddr, to: &str) -> TcpStream {
    let mut stream = TcpStream::connect(proxy).await.unwrap();
    let connect = format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n\r\n");
    stream.write_all(connect.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.unwrap());
    }
    stream
}

async fn speak_http2(stream: impl Io) -> SendRequest<Body> {
    let (sender, connection) = hyper::client::conn::http2::Builder::new(TokioExecutor::new())
        .initial_connection_window_size(WINDOW)
        .max_header_list_size(HEADERS_LIST)
        .handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(connection);
    sender
}

/// A gRPC channel to `origin` through the proxy.
async fn channel(state: &AppState, proxy: SocketAddr, origin: SocketAddr) -> SendRequest<Body> {
    let stream = tunnel(proxy, origin).await;
    channel_in(state, stream, "localhost").await
}

/// A gRPC channel in a tunnel, which asks for `name` in TLS.
async fn channel_in(state: &AppState, stream: TcpStream, name: &str) -> SendRequest<Body> {
    let mut roots = RootCertStore::empty();
    let root = state.certificates.root_der_bytes().to_vec();
    roots.add(CertificateDer::from(root)).unwrap();
    let mut config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec()];
    let stream = TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from(name.to_string()).unwrap(), stream)
        .await
        .expect("a client that speaks HTTP/2 alone gets a connection");
    assert_eq!(stream.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
    speak_http2(stream).await
}

fn call(origin: SocketAddr, method: &str, body: Body) -> Request<Body> {
    Request::post(format!(
        "https://localhost:{}/echo.Echo/{method}",
        origin.port()
    ))
    .header("content-type", "application/grpc")
    .header("te", "trailers")
    .body(body)
    .unwrap()
}

fn unary(origin: SocketAddr, method: &str) -> Request<Body> {
    call(origin, method, Full::new(message("hello")).boxed())
}

async fn soon<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .unwrap_or_else(|_| panic!("{what} did not come"))
}

/// Leaves a call to `Silent` once the origin has all of it.
async fn give_up<T>(answer: impl std::future::Future<Output = T>, has_it: &Notify) {
    tokio::select! {
        _ = answer => panic!("the origin says nothing"),
        () = soon("the call", has_it.notified()) => {}
    }
}

/// The next message of an answer.
async fn next(body: &mut Incoming) -> Bytes {
    let frame = soon("a message", body.frame()).await.unwrap().unwrap();
    frame.into_data().expect("a message, not the trailers")
}

async fn record_for(state: &AppState, path: &str) -> TransactionRecord {
    record_that(state, path, |record| !record.response_trailers.is_empty()).await
}

/// The row of `path`, as soon as it is as asked.
async fn record_that(
    state: &AppState,
    path: &str,
    is_as_asked: impl Fn(&TransactionRecord) -> bool,
) -> TransactionRecord {
    let session = state.session().await;
    for _ in 0..500 {
        let rows = session.store.list(&ListFilters::default()).await;
        if let Some(summary) = rows.into_iter().find(|summary| summary.path == path) {
            let record = session.store.get(summary.id).await.unwrap();
            if is_as_asked(&record) {
                return record;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no such record for {path}");
}

#[tokio::test]
async fn a_unary_call_gets_its_answer_and_its_status() {
    let origin = origin(true, Arc::default()).await;
    let (state, proxy) = start_proxy("grpc-unary").await;
    let mut channel = channel(&state, proxy, origin).await;

    let ask = call(origin, "Unary", Full::new(message("hello")).boxed());
    let answer = soon("the answer", channel.send_request(ask)).await.unwrap();
    assert_eq!(answer.status(), 200);
    // Without `te: trailers` some servers refuse a call.
    assert_eq!(answer.headers()["x-te"], "trailers");
    let answer = soon("the body", answer.into_body().collect())
        .await
        .unwrap();
    assert_eq!(answer.trailers(), Some(&status("0", "fine")));
    assert_eq!(answer.to_bytes(), message("hello"));

    let record = record_for(&state, "/echo.Echo/Unary").await;
    assert_eq!(record.http_version.as_deref(), Some("HTTP/2"));
    assert_eq!(record.response_http_version.as_deref(), Some("HTTP/2"));
    let trailer = |name: &str, value: &str| HeaderRecord {
        name: name.into(),
        value: value.into(),
    };
    assert_eq!(
        record.response_trailers,
        [trailer("grpc-status", "0"), trailer("grpc-message", "fine")]
    );

    let ask = call(origin, "Missing", Full::new(message("hello")).boxed());
    let answer = soon("the answer", channel.send_request(ask)).await.unwrap();
    assert_eq!(answer.headers()["grpc-status"], "12");
}

#[tokio::test]
async fn a_streamed_answer_arrives_as_it_comes() {
    let go_on = Arc::new(Notify::new());
    let origin = origin(true, go_on.clone()).await;
    let (state, proxy) = start_proxy("grpc-server-stream").await;
    let mut channel = channel(&state, proxy, origin).await;

    let ask = call(origin, "ServerStream", Full::new(message("go")).boxed());
    let answer = soon("the answer", channel.send_request(ask)).await.unwrap();
    let mut answer = answer.into_body();
    assert_eq!(next(&mut answer).await, message("one"));
    go_on.notify_one();
    assert_eq!(next(&mut answer).await, message("two"));
    let end = soon("the trailers", answer.frame()).await.unwrap().unwrap();
    assert_eq!(end.into_trailers().unwrap(), status("0", "fine"));
    record_for(&state, "/echo.Echo/ServerStream").await;
}

#[tokio::test]
async fn a_two_way_call_is_answered_before_the_client_has_ended() {
    let origin = origin(true, Arc::default()).await;
    let (state, proxy) = start_proxy("grpc-two-way").await;
    let mut channel = channel(&state, proxy, origin).await;

    let (says, body) = as_it_comes();
    let answer = channel.send_request(call(origin, "Chat", body));
    says.send(Frame::data(message("one"))).unwrap();
    let mut answer = soon("the answer", answer).await.unwrap().into_body();
    assert_eq!(next(&mut answer).await, message("one"));
    says.send(Frame::data(message("two"))).unwrap();
    assert_eq!(next(&mut answer).await, message("two"));
    drop(says);
    let end = soon("the trailers", answer.frame()).await.unwrap().unwrap();
    assert_eq!(end.into_trailers().unwrap(), status("0", "fine"));

    let record = record_for(&state, "/echo.Echo/Chat").await;
    let both = [message("one"), message("two")].concat();
    assert_eq!(record.request.body_bytes(), both);
    assert_eq!(record.response.unwrap().body_bytes(), both);
}

// The size that a call gives is that of all of it, also while its row has the
// first message alone.
#[tokio::test]
async fn a_call_that_gives_its_length_has_all_its_messages_in_its_row() {
    const KEPT: usize = 4096;
    let origin = origin(true, Arc::default()).await;
    // The second one is more than a row keeps of a body.
    for second in ["two".to_string(), "x".repeat(2 * KEPT)] {
        let (state, proxy) = start_proxy("grpc-length").await;
        let mut channel = channel(&state, proxy, origin).await;
        let all = [message("one"), message(&second)].concat();

        let (says, body) = as_it_comes();
        let mut ask = call(origin, "Chat", body);
        ask.headers_mut().insert("content-length", all.len().into());
        let answer = channel.send_request(ask);
        says.send(Frame::data(message("one"))).unwrap();
        let mut answer = soon("the answer", answer).await.unwrap().into_body();
        assert_eq!(next(&mut answer).await, message("one"));
        says.send(Frame::data(message(&second))).unwrap();
        drop(says);
        soon("the end", answer.collect()).await.unwrap();

        let record = record_for(&state, "/echo.Echo/Chat").await;
        assert_eq!(record.request.body_size, all.len());
        assert_eq!(record.request.body_bytes(), all[..all.len().min(KEPT)]);
        assert_eq!(record.request.preview_truncated, all.len() > KEPT);
    }
}

#[tokio::test]
async fn a_call_without_tls_goes_out_over_http2_too() {
    let origin = origin(false, Arc::default()).await;
    let (state, proxy) = start_proxy("grpc-cleartext").await;
    let mut channel = speak_http2(tunnel(proxy, origin).await).await;

    let mut ask = call(origin, "Unary", Full::new(message("hello")).boxed());
    let uri = ask.uri().to_string().replace("https:", "http:");
    *ask.uri_mut() = uri.parse().unwrap();
    let answer = soon("the answer", channel.send_request(ask)).await.unwrap();
    let answer = soon("the body", answer.into_body().collect())
        .await
        .unwrap();
    assert_eq!(answer.trailers(), Some(&status("0", "fine")));
    assert_eq!(answer.to_bytes(), message("hello"));
    record_for(&state, "/echo.Echo/Unary").await;
}

// With Intercept on, the answer is read to its end and shown first.
#[tokio::test]
async fn an_answer_that_was_held_keeps_its_status() {
    let origin = origin(true, Arc::default()).await;
    let (state, proxy) = start_proxy("grpc-held").await;
    let session = state.session().await;
    let intercept = RuntimeSettingsUpdate {
        intercept_enabled: Some(true),
        intercept_scope_only: Some(false),
        ..Default::default()
    };
    session.runtime.update(intercept).await.unwrap();
    let mut channel = channel(&state, proxy, origin).await;

    let ask = call(origin, "Unary", Full::new(message("hello")).boxed());
    let answer = tokio::spawn(channel.send_request(ask));
    let lets_go = async {
        loop {
            for held in session.intercepts.list().await {
                let request = session.intercepts.get(held.id).await.unwrap().request;
                assert_eq!(request.body_bytes(), message("hello"));
                let _ = session.intercepts.forward(held.id, request, false).await;
            }
            for held in session.response_intercepts.list().await {
                let held_answer = session.response_intercepts.get(held.id).await.unwrap();
                let answers = &session.response_intercepts;
                let _ = answers.forward(held.id, held_answer.response, false).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon("the held answer", lets_go).await;
    let answer = soon("the answer", answer).await.unwrap().unwrap();
    let answer = soon("the body", answer.into_body().collect())
        .await
        .unwrap();
    assert_eq!(answer.trailers(), Some(&status("0", "fine")));
    record_for(&state, "/echo.Echo/Unary").await;
}

// An edit that HTTP/2 can say goes out over it, and another one over HTTP/1.1.
// A server without TLS is spoken to in HTTP/2 alone, so the other is refused
// there, with a row.
#[tokio::test]
async fn an_edited_call_goes_out_over_http2() {
    for (tls, odd) in [(true, false), (true, true), (false, false), (false, true)] {
        let origin = origin(tls, Arc::default()).await;
        let (state, proxy) = start_proxy("grpc-edited").await;
        let session = state.session().await;
        let holds = RuntimeSettingsUpdate {
            intercept_enabled: Some(true),
            intercept_scope_only: Some(false),
            ..Default::default()
        };
        session.runtime.update(holds).await.unwrap();
        let requests = serde_json::json!({
            "id": uuid::Uuid::new_v4(), "enabled": true, "scope": "request",
        });
        let requests = serde_json::from_value(requests).unwrap();
        session.intercept_rules.upsert(requests).await;

        let mut ask = unary(origin, "Unary");
        for cookie in ["a=1", "b=2"] {
            let cookie = HeaderValue::from_static(cookie);
            ask.headers_mut().append("cookie", cookie);
        }
        let mut channel = if tls {
            channel(&state, proxy, origin).await
        } else {
            let uri = ask.uri().to_string().replace("https:", "http:");
            *ask.uri_mut() = uri.parse().unwrap();
            speak_http2(tunnel(proxy, origin).await).await
        };
        let answer = tokio::spawn(channel.send_request(ask));
        let edit = async {
            while session.intercepts.held().await == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let id = session.intercepts.list().await[0].id;
            let mut request = session.intercepts.get(id).await.unwrap().request;
            // The pieces that HTTP/2 makes of it are one header to edit.
            let cookies = request.headers.iter().filter(|it| it.name == "cookie");
            let cookies: Vec<_> = cookies.map(|it| &*it.value).collect();
            assert_eq!(cookies, ["a=1; b=2"]);
            request.body = STANDARD.encode(message("HELLO"));
            if odd {
                request.headers.push(HeaderRecord {
                    name: "X-Odd ".into(),
                    value: "1".into(),
                });
            }
            session.intercepts.forward(id, request, true).await.unwrap();
        };
        soon("the held call", edit).await;
        let answer = soon("the answer", answer).await.unwrap().unwrap();
        let status_is = answer.status();
        let answer = soon("the body", answer.into_body().collect())
            .await
            .unwrap();
        if odd && tls {
            let came = String::from_utf8(answer.to_bytes().to_vec()).unwrap();
            let line = "POST /echo.Echo/Unary HTTP/1.1\r\n";
            assert!(came.starts_with(line), "{came}");
            assert!(came.contains("\r\ncookie: a=1; b=2\r\n"), "{came}");
            assert!(came.contains("\r\nX-Odd : 1\r\n"), "{came}");
            continue;
        }
        if odd {
            assert_eq!(status_is, 400);
            let said = String::from_utf8(answer.to_bytes().to_vec()).unwrap();
            assert!(said.contains("cannot go out as it is written"), "{said}");
            record_that(&state, "/echo.Echo/Unary", |row| row.status == Some(400)).await;
            continue;
        }
        assert_eq!(answer.trailers(), Some(&status("0", "fine")), "tls: {tls}");
        assert_eq!(answer.to_bytes(), message("HELLO"), "tls: {tls}");
        let record = record_for(&state, "/echo.Echo/Unary").await;
        assert_eq!(record.request.body_bytes(), message("HELLO"));
        let notes = record.notes.join(" ");
        assert!(!notes.contains("Not sent"), "{notes}");
    }
}

/// A captured call sent again from Replay, whose version is left to Sniper.
#[tokio::test]
async fn a_replayed_call_says_how_it_went() {
    let origin = origin(true, Arc::default()).await;
    let (state, proxy) = start_proxy("grpc-replay").await;
    let mut channel = channel(&state, proxy, origin).await;
    let ask = call(origin, "Unary", Full::new(message("hello")).boxed());
    let answer = soon("the answer", channel.send_request(ask)).await.unwrap();
    soon("the body", answer.into_body().collect())
        .await
        .unwrap();
    let captured = record_for(&state, "/echo.Echo/Unary").await;

    let request = EditableRequest::from_message_record(
        &captured.scheme,
        &captured.host,
        &captured.method,
        &captured.path,
        &captured.request,
    );
    let sent = send_replay_request(state, request, None, Some(captured.id), None);
    let replayed = soon("the answer", sent).await.unwrap();
    assert_eq!(replayed.status, Some(200), "{:?}", replayed.notes);
    assert_eq!(replayed.response_http_version.as_deref(), Some("HTTP/2"));
    assert_eq!(replayed.response_trailers, captured.response_trailers);
}

/// HTTP/2 by hand, for what a library does not do, or does not tell.
const DATA: u8 = 0;
const HEADERS: u8 = 1;
const RST_STREAM: u8 = 3;
const SETTINGS: u8 = 4;
const END_STREAM: u8 = 1;
const END_HEADERS: u8 = 4;

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut frame = (payload.len() as u32).to_be_bytes()[1..].to_vec();
    frame.extend([kind, flags]);
    frame.extend(stream.to_be_bytes());
    frame.extend(payload);
    frame
}

/// The headers of a message, none of them compressed.
fn head(flags: u8, stream: u32, fields: &[(&str, &str)]) -> Vec<u8> {
    let mut block = Vec::new();
    for (name, value) in fields {
        block.push(0);
        for text in [name, value] {
            block.push(text.len() as u8);
            block.extend(text.as_bytes());
        }
    }
    frame(HEADERS, END_HEADERS | flags, stream, &block)
}

fn reset(stream: u32, reason: u32) -> Vec<u8> {
    frame(RST_STREAM, 0, stream, &reason.to_be_bytes())
}

/// The kind, the flags and the stream of the next frame.
async fn read_frame(stream: &mut TcpStream) -> Option<(u8, u8, u32)> {
    let mut head = [0; 9];
    stream.read_exact(&mut head).await.ok()?;
    let length = u32::from_be_bytes([0, head[0], head[1], head[2]]);
    stream
        .read_exact(&mut vec![0; length as usize])
        .await
        .ok()?;
    let id = u32::from_be_bytes(head[5..].try_into().unwrap());
    Some((head[3], head[4], id))
}

/// An origin without TLS that answers each request with these frames.
async fn origin_by_hand(answer: fn(u32) -> Vec<u8>) -> SocketAddr {
    origin_that_tells(HEADERS, answer).await.0
}

/// One that answers each frame of a kind, and tells which frames came: the
/// kind, the flags and the stream.
async fn origin_that_tells(
    answered: u8,
    answer: fn(u32) -> Vec<u8>,
) -> (SocketAddr, mpsc::UnboundedReceiver<(u8, u8, u32)>) {
    let (tells, told) = mpsc::unbounded_channel();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let tells = tells.clone();
            tokio::spawn(async move {
                stream.read_exact(&mut [0; 24]).await.unwrap();
                stream.write_all(&frame(SETTINGS, 0, 0, &[])).await.unwrap();
                while let Some((kind, flags, id)) = read_frame(&mut stream).await {
                    let _ = tells.send((kind, flags, id));
                    let said = match kind {
                        SETTINGS if flags == 0 => frame(SETTINGS, 1, 0, &[]),
                        _ if kind == answered => answer(id),
                        _ => continue,
                    };
                    let _ = stream.write_all(&said).await;
                }
            });
        }
    });
    (address, told)
}

const ANSWER: [(&str, &str); 2] = [(":status", "200"), ("content-type", "application/grpc")];

/// A call of a client that writes its frames by hand, its first on a connection.
fn call_by_hand(origin: SocketAddr, method: &str, flags: u8) -> Vec<u8> {
    let asks = [
        (":method", "POST"),
        (":scheme", "http"),
        (":path", &format!("/echo.Echo/{method}")),
        (":authority", &format!("localhost:{}", origin.port())),
        ("content-type", "application/grpc"),
        ("te", "trailers"),
    ];
    let mut call = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    call.extend(frame(SETTINGS, 0, 0, &[]));
    call.extend(head(flags, 1, &asks));
    call
}

// `Internal: server closed the stream without sending trailers` is what a gRPC
// library made of an error whose headers did not end the stream.
#[tokio::test]
async fn an_error_without_a_message_ends_with_its_headers() {
    fn refused(stream: u32) -> Vec<u8> {
        head(
            END_STREAM,
            stream,
            &[ANSWER[0], ANSWER[1], ("grpc-status", "7")],
        )
    }
    // How a server ends a call whose upload it does not want.
    fn refused_upload(stream: u32) -> Vec<u8> {
        [refused(stream), reset(stream, 0)].concat()
    }
    for (what, answer, uploads) in [
        ("a call", refused as fn(u32) -> Vec<u8>, false),
        ("an upload", refused_upload, true),
    ] {
        let origin = origin_by_hand(answer).await;
        let (state, proxy) = start_proxy("grpc-error").await;
        let mut stream = tunnel(proxy, origin).await;
        let ends = if uploads { 0 } else { END_STREAM };
        let ask = call_by_hand(origin, "Refused", ends);
        stream.write_all(&ask).await.unwrap();
        let flags = loop {
            let (kind, flags, id) = soon("a frame", read_frame(&mut stream)).await.unwrap();
            if (kind, id) == (HEADERS, 1) {
                break flags;
            }
        };
        assert_eq!(flags & END_STREAM, END_STREAM, "{what}");
        let ended = |record: &TransactionRecord| record.response.is_some();
        let record = record_that(&state, "/echo.Echo/Refused", ended).await;
        let headers = record.response.unwrap().headers;
        assert!(headers
            .iter()
            .any(|it| it.name == "grpc-status" && it.value == "7"));
        assert!(record.notes.is_empty(), "{what}: {:?}", record.notes);
    }
}

// hyper tells of a stream that was cancelled as of one that ended. A server that
// got that end kept a part of the data as the whole.
#[tokio::test]
async fn an_upload_that_its_client_cancels_does_not_end_at_the_server() {
    fn nothing(_: u32) -> Vec<u8> {
        Vec::new()
    }
    fn begins(stream: u32) -> Vec<u8> {
        head(0, stream, &ANSWER)
    }
    for (what, answer) in [
        ("before its answer", nothing as fn(u32) -> Vec<u8>),
        ("in its answer", begins),
    ] {
        let (origin, mut told) = origin_that_tells(HEADERS, answer).await;
        let (_state, proxy) = start_proxy("grpc-cancelled").await;
        let mut stream = tunnel(proxy, origin).await;
        let ask = call_by_hand(origin, "Upload", 0);
        let said = frame(DATA, 0, 1, &message("one"));
        stream.write_all(&[ask, said].concat()).await.unwrap();
        while soon("the message", told.recv()).await.unwrap().0 != DATA {}
        stream.write_all(&reset(1, 8)).await.unwrap();
        let next = async {
            loop {
                match told.recv().await.unwrap() {
                    (_, _, 0) => {}
                    frame => return frame,
                }
            }
        };
        let (kind, flags, _) = soon("the reset", next).await;
        assert_eq!((kind, flags), (RST_STREAM, 0), "{what}");
    }
}

// A client may name another server than its tunnel goes to, as one does that
// looks names up itself, or that is told which name to ask for.
#[tokio::test]
async fn a_call_goes_where_its_tunnel_does_whatever_name_it_has() {
    for tls in [true, false] {
        let origin = origin(tls, Arc::default()).await;
        let (state, proxy) = start_proxy("grpc-names").await;
        let port = origin.port();
        let own = format!("localhost:{port}");
        let other = format!("shop.example.com:{port}");
        for tunnel in [&own, &format!("127.0.0.1:{port}")] {
            for sni in ["localhost", "shop.example.com"] {
                for name in [&own, &other, "shop.example.com", "shop.example.com:1"] {
                    let what = format!("tls {tls}, {tunnel}, {sni}, {name}");
                    let stream = tunnel_to(proxy, tunnel).await;
                    let mut channel = match tls {
                        true => channel_in(&state, stream, sni).await,
                        false => speak_http2(stream).await,
                    };
                    let mut ask = unary(origin, "Unary");
                    let scheme = if tls { "https" } else { "http" };
                    let uri = format!("{scheme}://{name}/echo.Echo/Unary");
                    *ask.uri_mut() = uri.parse().unwrap();
                    let answer = soon(&what, channel.send_request(ask)).await.unwrap();
                    assert_eq!(answer.status(), 200, "{what}");
                    let read = answer.headers();
                    // The port is the tunnel's, whatever the name has, and the
                    // row says so where that is another than the client wrote.
                    let named = if name == own { &own } else { &other };
                    assert_eq!(read["x-authority"], *named, "{what}");
                    assert_eq!(read.get("x-host"), None, "{what}");
                    soon(&what, answer.into_body().collect()).await.unwrap();
                    let record = record_for(&state, "/echo.Echo/Unary").await;
                    let mut headers = record.request.headers.iter();
                    let host = headers.find(|it| it.name == "host").unwrap();
                    assert_eq!(host.value, name, "{what}");
                    let says = format!("Sent as :authority {named}.");
                    let changed = name != named.as_str();
                    assert_eq!(record.notes.contains(&says), changed, "{what}");
                    state.session().await.store.delete_all().await.unwrap();
                }
            }
        }
    }
}

// HTTP/2 lets a client say its site in `Host` alone. The site of the tunnel went
// out as `:authority` beside that, and a server goes by `:authority`.
#[tokio::test]
async fn a_call_without_an_authority_goes_to_the_site_of_its_host() {
    let origin = origin(false, Arc::default()).await;
    let (state, proxy) = start_proxy("grpc-host-alone").await;
    let mut stream = tunnel(proxy, origin).await;
    let asks = [
        (":method", "POST"),
        (":scheme", "http"),
        (":path", "/echo.Echo/Missing"),
        ("host", "shop.example.com"),
        ("content-type", "application/grpc"),
    ];
    let mut call = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    call.extend(frame(SETTINGS, 0, 0, &[]));
    call.extend(head(END_STREAM, 1, &asks));
    stream.write_all(&call).await.unwrap();
    let answered = |record: &TransactionRecord| record.response.is_some();
    let record = record_that(&state, "/echo.Echo/Missing", answered).await;
    let answer = record.response.unwrap().headers;
    let read = |name: &str| Some(&*answer.iter().find(|it| it.name == name)?.value);
    let named = format!("shop.example.com:{}", origin.port());
    assert_eq!(read("x-authority"), Some(&*named));
    assert_eq!(read("x-host"), None);
    let says = format!("Sent as :authority {named}.");
    assert!(record.notes.contains(&says), "{:?}", record.notes);
}

/// An upstream proxy that leads every tunnel to `origin`, answers any other
/// request itself, and tells what it was asked for.
async fn chain_to(origin: SocketAddr) -> (SocketAddr, mpsc::UnboundedReceiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (told, asked) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let told = told.clone();
            tokio::spawn(async move {
                let mut head = vec![socket.read_u8().await.unwrap()];
                let is_socks = head[0] == 5;
                if is_socks {
                    let mut methods = vec![0; socket.read_u8().await.unwrap().into()];
                    socket.read_exact(&mut methods).await.unwrap();
                    socket.write_all(&[5, 0]).await.unwrap();
                    let mut ask = [0; 5];
                    socket.read_exact(&mut ask).await.unwrap();
                    let mut name = vec![0; ask[4].into()];
                    socket.read_exact(&mut name).await.unwrap();
                    let port = socket.read_u16().await.unwrap();
                    let name = String::from_utf8(name).unwrap();
                    told.send(format!("SOCKS {name}:{port}")).unwrap();
                    let done = [5, 0, 0, 1, 0, 0, 0, 0, 0, 0];
                    socket.write_all(&done).await.unwrap();
                } else {
                    while !head.ends_with(b"\r\n\r\n") {
                        head.push(socket.read_u8().await.unwrap());
                    }
                    let nothing =
                        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let is_tunnel = head.starts_with(b"CONNECT ");
                    let done: &[u8] = match is_tunnel {
                        true => b"HTTP/1.1 200 OK\r\n\r\n",
                        false => nothing,
                    };
                    told.send(String::from_utf8(head).unwrap()).unwrap();
                    socket.write_all(done).await.unwrap();
                    if !is_tunnel {
                        // Windows forgets what came before a reset, which is
                        // what a close with the body unread is.
                        let _ = socket.shutdown().await;
                        let _ = tokio::io::copy(&mut socket, &mut tokio::io::sink()).await;
                        return;
                    }
                }
                let mut origin = TcpStream::connect(origin).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut socket, &mut origin).await;
            });
        }
    });
    (address, asked)
}

// grpc-go and grpc-java write out the port that the scheme has by itself. No
// test can listen on it, so an upstream proxy leads the call to the origin.
#[tokio::test]
async fn a_port_that_the_scheme_has_anyway_goes_out_as_it_was_written() {
    for (kind, tls, held) in [
        ("http", true, false),
        ("http", true, true),
        ("socks5h", false, false),
        ("socks5h", false, true),
        ("http", false, false),
    ] {
        let what = format!("{kind}, tls {tls}, held {held}");
        let origin = origin(tls, Arc::default()).await;
        let (chain, mut asked) = chain_to(origin).await;
        let (state, proxy) = start_proxy("grpc-port").await;
        let session = state.session().await;
        let settings = RuntimeSettingsUpdate {
            intercept_enabled: Some(held),
            intercept_scope_only: Some(false),
            upstream_proxy: Some(UpstreamProxy {
                enabled: true,
                url: format!("{kind}://{chain}"),
                ..Default::default()
            }),
            ..Default::default()
        };
        session.runtime.update(settings).await.unwrap();
        let requests = serde_json::json!({
            "id": uuid::Uuid::new_v4(), "enabled": true, "scope": "request",
        });
        let requests = serde_json::from_value(requests).unwrap();
        session.intercept_rules.upsert(requests).await;

        let (scheme, name) = match tls {
            true => ("https", "localhost:443"),
            false => ("http", "localhost:80"),
        };
        for name in [name, "localhost"] {
            let what = format!("{what}, {name}");
            let to = if tls { "localhost:443" } else { "localhost:80" };
            let stream = tunnel_to(proxy, to).await;
            let mut channel = match tls {
                true => channel_in(&state, stream, "localhost").await,
                false => speak_http2(stream).await,
            };
            let mut ask = unary(origin, "Unary");
            let uri = format!("{scheme}://{name}/echo.Echo/Unary");
            *ask.uri_mut() = uri.parse().unwrap();
            let answer = tokio::spawn(channel.send_request(ask));
            if held {
                let lets_go = async {
                    while session.intercepts.held().await == 0 {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    let id = session.intercepts.list().await[0].id;
                    let request = session.intercepts.get(id).await.unwrap().request;
                    let sent = session.intercepts.forward(id, request, false).await;
                    sent.unwrap();
                };
                soon(&what, lets_go).await;
            }
            let answer = soon(&what, answer).await.unwrap().unwrap();
            assert_eq!(answer.status(), 200, "{what}");
            let mut heads = Vec::new();
            while let Ok(head) = asked.try_recv() {
                heads.push(head);
            }
            let is = |start: &str| heads.iter().any(|head| head.starts_with(start));
            if kind == "http" && !tls {
                // Such a proxy is asked in HTTP/1.1, where nothing changes.
                assert!(
                    is("POST http://localhost/echo.Echo/Unary HTTP/1.1\r\n"),
                    "{heads:?}"
                );
                assert!(heads[0].contains("\r\nhost: localhost\r\n"), "{heads:?}");
                continue;
            }
            assert_eq!(answer.headers()["x-authority"], name, "{what}");
            assert_eq!(answer.headers().get("x-host"), None, "{what}");
            let dialed = match tls {
                true => "CONNECT localhost:443 ",
                false => "SOCKS localhost:80",
            };
            assert!(
                heads.iter().all(|head| head.starts_with(dialed)),
                "{what}: {heads:?}"
            );
            assert!(is(dialed), "{what}");
            soon(&what, answer.into_body().collect()).await.unwrap();
            let record = record_for(&state, "/echo.Echo/Unary").await;
            let mut headers = record.request.headers.iter();
            let host = headers.find(|it| it.name == "host").unwrap();
            assert_eq!(host.value, name, "{what}");
            let said = record.notes.join(" ");
            assert!(!said.contains(":authority"), "{what}: {said}");
            session.store.delete_all().await.unwrap();
        }
    }
}

// The calls to a server share a connection, and shared its window: three
// answers that nobody read stopped every other call.
#[tokio::test]
async fn a_call_that_nobody_reads_stops_no_other() {
    let go_on = Arc::new(Notify::new());
    let origin = origin(true, go_on.clone()).await;
    let (state, proxy) = start_proxy("grpc-windows").await;
    let mut channel = channel(&state, proxy, origin).await;

    let mut unread = Vec::new();
    for _ in 0..4 {
        let ask = unary(origin, "Flood");
        unread.push(soon("an answer", channel.send_request(ask)).await.unwrap());
    }
    // Long enough for the windows to fill.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let answer = channel.send_request(unary(origin, "Unary"));
    let answer = soon("the answer beside unread ones", answer).await.unwrap();
    soon("its body", answer.into_body().collect())
        .await
        .unwrap();
    drop(unread);

    let mut stuck = Vec::new();
    for _ in 0..3 {
        let upload = Full::new(Bytes::from(vec![0; 3 << 20])).boxed();
        let ask = call(origin, "Deaf", upload);
        stuck.push(soon("an answer", channel.send_request(ask)).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let answer = channel.send_request(unary(origin, "Unary"));
    let answer = soon("the answer beside stuck uploads", answer)
        .await
        .unwrap();
    soon("its body", answer.into_body().collect())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_row_of_a_call_has_its_client() {
    let origin = origin(true, Arc::default()).await;
    let (state, proxy) = start_proxy("grpc-client").await;
    // A client that does not trust the certificate, and later does.
    let stream = tunnel(proxy, origin).await;
    let config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(RootCertStore::empty())
            .with_no_client_auth();
    let name = ServerName::try_from("localhost").unwrap();
    let refused = TlsConnector::from(Arc::new(config)).connect(name, stream);
    assert!(refused.await.is_err());
    let session = state.session().await;
    let unread = async || session.store.unread_hosts(&[]).await.hosts.len();
    for _ in 0..500 {
        if unread().await == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(unread().await, 1);

    let mut channel = channel(&state, proxy, origin).await;
    let answer = soon("the answer", channel.send_request(unary(origin, "Unary"))).await;
    soon("the body", answer.unwrap().into_body().collect())
        .await
        .unwrap();
    let record = record_for(&state, "/echo.Echo/Unary").await;
    assert_eq!(record.client_address, Some(proxy.ip()));
    assert_eq!(unread().await, 0, "the host was read");
}

#[tokio::test]
async fn a_call_with_much_metadata_passes() {
    let origin = origin(true, Arc::default()).await;
    let (state, proxy) = start_proxy("grpc-metadata").await;
    let mut channel = channel(&state, proxy, origin).await;
    let large = HeaderValue::from_str(&"a".repeat(20_000)).unwrap();
    let mut ask = unary(origin, "Unary");
    ask.headers_mut().insert("x-large", large.clone());
    let answer = soon("the answer", channel.send_request(ask)).await.unwrap();
    assert_eq!(answer.status(), 200);
    assert_eq!(answer.headers().get("x-large"), Some(&large));
    let answer = soon("the body", answer.into_body().collect())
        .await
        .unwrap();
    assert_eq!(answer.trailers().unwrap().get("x-large"), Some(&large));
    let record = record_for(&state, "/echo.Echo/Unary").await;
    assert_eq!(record.response_trailers.len(), 3);

    // And from Replay.
    let request = EditableRequest::from_message_record(
        &record.scheme,
        &record.host,
        &record.method,
        &record.path,
        &record.request,
    );
    let sent = send_replay_request(state, request, None, Some(record.id), None);
    let replayed = soon("the answer", sent).await.unwrap();
    assert_eq!(replayed.status, Some(200), "{:?}", replayed.notes);
    assert_eq!(replayed.response_trailers, record.response_trailers);
}

#[tokio::test]
async fn an_answer_dropped_in_intercept_has_no_status_of_the_server() {
    let origin = origin(true, Arc::default()).await;
    let (state, proxy) = start_proxy("grpc-dropped").await;
    let session = state.session().await;
    let intercept = RuntimeSettingsUpdate {
        intercept_enabled: Some(true),
        intercept_scope_only: Some(false),
        ..Default::default()
    };
    session.runtime.update(intercept).await.unwrap();
    let mut channel = channel(&state, proxy, origin).await;
    let answer = tokio::spawn(channel.send_request(unary(origin, "Unary")));
    let drops = async {
        loop {
            for held in session.intercepts.list().await {
                let request = session.intercepts.get(held.id).await.unwrap().request;
                let _ = session.intercepts.forward(held.id, request, false).await;
            }
            for held in session.response_intercepts.list().await {
                let _ = session.response_intercepts.drop_response(held.id).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon("the held answer", drops).await;
    let answer = soon("the answer", answer).await.unwrap().unwrap();
    assert_eq!(answer.status(), 502);
    let answer = soon("the body", answer.into_body().collect())
        .await
        .unwrap();
    assert_eq!(answer.trailers(), None);
    let record = record_that(&state, "/echo.Echo/Unary", |_| true).await;
    assert_eq!(record.response_trailers, []);
}

#[tokio::test]
async fn a_call_given_up_before_its_answer_keeps_what_it_said() {
    let has_it = Arc::new(Notify::new());
    let origin = origin(true, has_it.clone()).await;
    let (state, proxy) = start_proxy("grpc-given-up").await;
    let mut channel = channel(&state, proxy, origin).await;
    let answer = channel.send_request(unary(origin, "Silent"));
    give_up(answer, &has_it).await;
    let record = record_that(&state, "/echo.Echo/Silent", |_| true).await;
    assert_eq!(record.request.body_bytes(), message("hello"));
    assert!(record.notes.join(" ").contains("connection ended"));
}

// A rule that changes a header leaves two requests with one body.
#[tokio::test]
async fn the_original_of_a_call_has_its_body_too() {
    let has_it = Arc::new(Notify::new());
    let origin = origin(true, has_it.clone()).await;
    let (state, proxy) = start_proxy("grpc-original").await;
    let rule = serde_json::from_value(serde_json::json!({
        "id": uuid::Uuid::new_v4(), "enabled": true, "description": "Other te",
        "scope": "request", "target": "header_value",
        "search": "synthetic", "replace": "changed", "regex": false, "case_sensitive": false,
    }))
    .unwrap();
    let session = state.session().await;
    session.match_replace.replace_all(vec![rule]).await;
    let mut channel = channel(&state, proxy, origin).await;

    let (says, body) = as_it_comes();
    let mut ask = call(origin, "Chat", body);
    let value = HeaderValue::from_static("synthetic");
    ask.headers_mut().insert("x-told", value);
    let answer = channel.send_request(ask);
    says.send(Frame::data(message("one"))).unwrap();
    let mut answer = soon("the answer", answer).await.unwrap().into_body();
    assert_eq!(next(&mut answer).await, message("one"));
    // After the row was made.
    says.send(Frame::data(message("two"))).unwrap();
    assert_eq!(next(&mut answer).await, message("two"));
    drop(says);
    soon("the end", answer.collect()).await.unwrap();

    let gives_up = unary(origin, "Silent");
    let (mut parts, body) = gives_up.into_parts();
    let value = HeaderValue::from_static("synthetic");
    parts.headers.insert("x-told", value);
    let gives_up = channel.send_request(Request::from_parts(parts, body));
    give_up(gives_up, &has_it).await;

    let both = [message("one"), message("two")].concat();
    let record = record_for(&state, "/echo.Echo/Chat").await;
    let given_up = record_that(&state, "/echo.Echo/Silent", |_| true).await;
    for (record, said) in [(record, both), (given_up, message("hello").to_vec())] {
        let original = record.original_request.expect("the rule changed it");
        assert_eq!(record.request.body_bytes(), said, "{}", record.path);
        assert_eq!(original.body_bytes(), said, "{}", record.path);
    }
}

// No rule can run on the frames of a call, so there is nothing to wait for.
#[tokio::test]
async fn a_rule_for_the_body_does_not_hold_a_call_and_the_row_says_it_did_not_run() {
    let origin = origin(true, Arc::default()).await;
    let (state, proxy) = start_proxy("grpc-body-rule").await;
    let rule = |target: &str, search: &str| {
        serde_json::from_value(serde_json::json!({
            "id": uuid::Uuid::new_v4(), "enabled": true, "description": "Body",
            "scope": "request", "target": target,
            "search": search, "replace": "9", "regex": true, "case_sensitive": true,
        }))
        .unwrap()
    };
    // The first finds something in a body that is empty, too, and the second
    // finds the length that a client gives.
    let rules = vec![rule("body", "^"), rule("any", "^10$")];
    let session = state.session().await;
    session.match_replace.replace_all(rules).await;
    let mut channel = channel(&state, proxy, origin).await;

    let (says, body) = as_it_comes();
    let answer = channel.send_request(call(origin, "Chat", body));
    says.send(Frame::data(message("one"))).unwrap();
    let mut answer = soon("the answer", answer).await.unwrap().into_body();
    assert_eq!(next(&mut answer).await, message("one"));
    says.send(Frame::data(message("two"))).unwrap();
    assert_eq!(next(&mut answer).await, message("two"));
    drop(says);
    soon("the end", answer.collect()).await.unwrap();

    let mut ask = unary(origin, "Unary");
    let length = HeaderValue::from_static("10");
    ask.headers_mut().insert("content-length", length);
    let answer = soon("the answer", channel.send_request(ask)).await.unwrap();
    assert_eq!(answer.status(), 200);
    let answer = soon("the body", answer.into_body().collect()).await;
    assert_eq!(answer.unwrap().to_bytes(), message("hello"));

    let both = [message("one"), message("two")].concat();
    for (path, said) in [("Chat", &both[..]), ("Unary", &message("hello"))] {
        let record = record_for(&state, &format!("/echo.Echo/{path}")).await;
        assert_eq!(record.request.body_bytes(), said);
        let note = "The request is a gRPC call, so a rule for the body did not run.";
        let notes = record.notes.iter().filter(|said| *said == note);
        assert_eq!(notes.count(), 1, "{:?}", record.notes);
    }
}

// A server that is stopped in the middle of an answer resets it, and hyper
// tells of that as of an ordinary end.
#[tokio::test]
async fn an_answer_that_a_server_gave_up_is_no_whole_one() {
    fn given_up(stream: u32) -> Vec<u8> {
        let said = frame(DATA, 0, stream, &message("one"));
        [head(0, stream, &ANSWER), said, reset(stream, 8)].concat()
    }
    let origin = origin_by_hand(given_up).await;
    let (state, proxy) = start_proxy("grpc-cut").await;
    let mut channel = speak_http2(tunnel(proxy, origin).await).await;
    let mut ask = unary(origin, "Unary");
    let uri = ask.uri().to_string().replace("https:", "http:");
    *ask.uri_mut() = uri.parse().unwrap();
    let answer = soon("the answer", channel.send_request(ask)).await.unwrap();
    let mut answer = answer.into_body();
    assert_eq!(next(&mut answer).await, message("one"));
    let end = soon("the end", answer.frame()).await;
    assert!(matches!(end, Some(Err(_))), "{end:?}");
    let noted = |record: &TransactionRecord| !record.notes.join("").contains("still");
    let record = record_that(&state, "/echo.Echo/Unary", noted).await;
    assert!(record.cut_off().is_some(), "{:?}", record.notes);

    // Replay reads the same answer.
    let request = EditableRequest::from_message_record(
        &record.scheme,
        &record.host,
        &record.method,
        &record.path,
        &record.request,
    );
    let sent = send_replay_request(state, request, None, None, Some("HTTP/2".into()));
    let replayed = soon("the answer", sent).await.unwrap();
    assert_eq!(replayed.status, Some(200));
    assert!(replayed.cut_off().is_some(), "{:?}", replayed.notes);
}

// A gRPC server resets a call that it ended while the client's side was open,
// right behind the status.
#[tokio::test]
async fn an_answer_with_its_status_is_whole_whatever_follows_it() {
    fn ended(stream: u32) -> Vec<u8> {
        let said = frame(DATA, 0, stream, &message("one"));
        let status = head(END_STREAM, stream, &[("grpc-status", "0")]);
        [head(0, stream, &ANSWER), said, status, reset(stream, 0)].concat()
    }
    for held in [false, true] {
        let (origin, mut told) = origin_that_tells(DATA, ended).await;
        let (state, proxy) = start_proxy("grpc-ended-early").await;
        let mut channel = speak_http2(tunnel(proxy, origin).await).await;
        let (says, body) = as_it_comes();
        let mut ask = call(origin, "Chat", body);
        let uri = ask.uri().to_string().replace("https:", "http:");
        *ask.uri_mut() = uri.parse().unwrap();
        let answer = tokio::spawn(channel.send_request(ask));
        while soon("the call", told.recv()).await.unwrap().0 != HEADERS {}
        // Turned on in the middle of the call, Intercept holds its answer.
        let session = state.session().await;
        let intercept = RuntimeSettingsUpdate {
            intercept_enabled: Some(held),
            intercept_scope_only: Some(false),
            ..Default::default()
        };
        session.runtime.update(intercept).await.unwrap();
        says.send(Frame::data(message("go"))).unwrap();
        let lets_go = async {
            while held {
                for answer in session.response_intercepts.list().await {
                    let answers = &session.response_intercepts;
                    let shown = answers.get(answer.id).await.unwrap().response;
                    let _ = answers.forward(answer.id, shown, false).await;
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        soon("the held answer", lets_go).await;
        let answer = soon("the answer", answer).await.unwrap().unwrap();
        let mut answer = answer.into_body();
        assert_eq!(next(&mut answer).await, message("one"), "held: {held}");
        let end = soon("the trailers", answer.frame()).await.unwrap().unwrap();
        assert_eq!(end.into_trailers().unwrap()["grpc-status"], "0");
        let noted = |record: &TransactionRecord| !record.notes.join("").contains("still");
        let record = record_that(&state, "/echo.Echo/Chat", noted).await;
        assert!(
            record.cut_off().is_none(),
            "held: {held}, {:?}",
            record.notes
        );
        assert_eq!(record.response_trailers.len(), 1);
    }
}

// Go and nginx end most answers with an empty frame. It went on without the end that it
// has, and a client of Node ends its connection after 1,000 of these.
#[tokio::test]
async fn an_answer_that_ends_with_an_empty_frame_has_no_other_one() {
    const PAGE: [(&str, &str); 2] = [(":status", "200"), ("content-type", "text/plain")];
    fn answer(stream: u32, parts: &[&[u8]]) -> Vec<u8> {
        let parts = parts.iter().map(|part| frame(DATA, 0, stream, part));
        let parts: Vec<_> = parts.collect();
        let end = frame(DATA, END_STREAM, stream, b"");
        [head(0, stream, &PAGE), parts.concat(), end].concat()
    }
    let answers: [(&[u8], fn(u32) -> Vec<u8>); 3] = [
        (b"one", |stream| answer(stream, &[b"one"])),
        (b"", |stream| answer(stream, &[])),
        // Nor one in the middle, as a sign of life.
        (b"onetwo", |stream| answer(stream, &[b"one", b"", b"two"])),
    ];
    for (whole, answer) in answers {
        let origin = origin_by_hand(answer).await;
        let (state, proxy) = start_proxy("empty-last-frame").await;
        let mut channel = speak_http2(tunnel(proxy, origin).await).await;
        let mut ask = unary(origin, "Page");
        let uri = ask.uri().to_string().replace("https:", "http:");
        *ask.uri_mut() = uri.parse().unwrap();
        let answer = soon("the answer", channel.send_request(ask)).await.unwrap();
        let mut answer = answer.into_body();
        let mut parts = Vec::new();
        while let Some(part) = soon("the end", answer.frame()).await {
            parts.push(part.unwrap().into_data().unwrap());
        }
        assert_eq!(parts.concat(), whole);
        let empty = parts.iter().filter(|part| part.is_empty()).count();
        assert!(empty <= 1, "{parts:?}");
        let noted = |record: &TransactionRecord| !record.notes.join("").contains("still");
        let record = record_that(&state, "/echo.Echo/Page", noted).await;
        assert!(record.cut_off().is_none(), "{:?}", record.notes);
        assert_eq!(record.response.unwrap().body_size, whole.len());
    }
}

// A client waits for its own calls when the server takes no more, not for
// those of another client.
#[tokio::test]
async fn each_client_has_the_servers_limit_of_calls_to_itself() {
    let origin = origin_that_takes(5, true, Arc::default()).await;
    let (state, proxy) = start_proxy("grpc-limit").await;
    let mut open = Vec::new();
    for client in ["the first client", "the second client"] {
        let mut channel = channel(&state, proxy, origin).await;
        for _ in 0..4 {
            let answer = channel.send_request(unary(origin, "ServerStream"));
            open.push(soon(client, answer).await.unwrap());
        }
    }
}

// hyper takes 200 at once if it is told nothing, and a client keeps the next one
// to itself: it has no row.
#[tokio::test]
async fn sniper_sets_no_limit_of_calls_of_its_own() {
    let origin = origin_that_takes(1_000, true, Arc::default()).await;
    let (state, proxy) = start_proxy("grpc-no-limit").await;
    let mut channel = channel(&state, proxy, origin).await;
    let mut open = Vec::new();
    for nth in 1..=201 {
        let answer = channel.send_request(unary(origin, "ServerStream"));
        open.push(soon(&format!("call {nth}"), answer).await.unwrap());
    }
}

/// An error with those behind it.
fn whole_error(error: &dyn std::error::Error) -> String {
    let mut why = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        why += &format!(": {cause}");
        source = cause.source();
    }
    why
}

/// The reset a client gets is the server's own: by its reason a gRPC library
/// knows whether it can send the call again.
#[tokio::test]
async fn a_call_the_server_did_not_take_is_refused_to_the_client_too() {
    // GOAWAY with NO_ERROR says that streams above the last one it names were
    // not looked at.
    fn going_away(_: u32) -> Vec<u8> {
        frame(7, 0, 0, &[0; 8])
    }
    const REFUSED: &str = "refused stream";
    for (what, reason, answer) in [
        (
            "refused",
            REFUSED,
            (|stream| reset(stream, 7)) as fn(u32) -> Vec<u8>,
        ),
        ("going away", REFUSED, going_away),
        ("cancelled", "no longer needed", |stream| reset(stream, 8)),
        ("overloaded", "excessive load", |stream| reset(stream, 11)),
    ] {
        let origin = origin_by_hand(answer).await;
        let (state, proxy) = start_proxy("grpc-refused").await;
        let mut channel = speak_http2(tunnel(proxy, origin).await).await;
        let mut ask = unary(origin, "Unary");
        let uri = ask.uri().to_string().replace("https:", "http:");
        *ask.uri_mut() = uri.parse().unwrap();
        let refused = soon(what, channel.send_request(ask)).await;
        let refused = refused.map(|answer| answer.status()).unwrap_err();
        let why = whole_error(&refused);
        assert!(why.contains(reason), "{what}: {why}");
        let record = record_that(&state, "/echo.Echo/Unary", |_| true).await;
        assert_eq!(record.request.body_bytes(), message("hello"), "{what}");
        let notes = record.notes.join(" ");
        assert!(notes.contains("not this 502"), "{what}: {notes}");
    }
}

// In the middle of an answer the reason went lost too.
#[tokio::test]
async fn an_answer_that_breaks_off_says_why_as_the_server_did() {
    fn overloaded(stream: u32) -> Vec<u8> {
        let said = frame(DATA, 0, stream, &message("one"));
        [head(0, stream, &ANSWER), said, reset(stream, 11)].concat()
    }
    let origin = origin_by_hand(overloaded).await;
    let (state, proxy) = start_proxy("grpc-overloaded").await;
    let mut channel = speak_http2(tunnel(proxy, origin).await).await;
    let mut ask = unary(origin, "Unary");
    let uri = ask.uri().to_string().replace("https:", "http:");
    *ask.uri_mut() = uri.parse().unwrap();
    let answer = soon("the answer", channel.send_request(ask)).await.unwrap();
    let mut answer = answer.into_body();
    assert_eq!(next(&mut answer).await, message("one"));
    let end = soon("the end", answer.frame()).await.unwrap().unwrap_err();
    let why = whole_error(&end);
    assert!(why.contains("excessive load"), "{why}");
    let noted = |record: &TransactionRecord| !record.notes.join("").contains("still");
    let record = record_that(&state, "/echo.Echo/Unary", noted).await;
    assert!(record.cut_off().is_some(), "{:?}", record.notes);
}

// hyper tells of a stream that its server cancels as of one that ended: an
// answer without its last bytes stood in its row as a whole one.
#[tokio::test]
async fn an_answer_that_is_cancelled_is_none_that_came_whole() {
    const LONG: [(&str, &str); 2] = [(":status", "200"), ("content-length", "700")];
    const WHOLE: [(&str, &str); 2] = [(":status", "200"), ("content-length", "6")];
    // Many answers do not say how long they are.
    const UNTOLD: [(&str, &str); 1] = [(":status", "200")];
    fn part(stream: u32) -> Vec<u8> {
        frame(DATA, 0, stream, b"a part")
    }
    fn end(stream: u32) -> Vec<u8> {
        frame(DATA, END_STREAM, stream, b"a part")
    }
    // SETTINGS that let more of each request come.
    fn more() -> Vec<u8> {
        frame(SETTINGS, 0, 0, &[0, 4, 0, 32, 0, 0])
    }
    let answers: [(fn(u32) -> Vec<u8>, &str); 9] = [
        (
            |id| [head(0, id, &LONG), part(id), reset(id, 8)].concat(),
            "6 of 700 bytes",
        ),
        (
            |id| [head(0, id, &UNTOLD), part(id), reset(id, 8)].concat(),
            "after 6 bytes",
        ),
        (
            |id| [head(0, id, &UNTOLD), part(id), reset(id, 0)].concat(),
            "after 6 bytes",
        ),
        (
            |id| [head(0, id, &LONG), reset(id, 8)].concat(),
            "0 of 700 bytes",
        ),
        (|id| [head(0, id, &WHOLE), end(id)].concat(), ""),
        // It wants no more of the request.
        (
            |id| [head(0, id, &UNTOLD), end(id), reset(id, 0)].concat(),
            "",
        ),
        (
            |id| [head(0, id, &WHOLE), part(id), reset(id, 0)].concat(),
            "",
        ),
        (|id| head(END_STREAM, id, &UNTOLD), ""),
        // The rest of a long request is about to go out when it comes.
        (
            |id| [more(), head(0, id, &UNTOLD), end(id), reset(id, 0)].concat(),
            "",
        ),
    ];
    let (state, proxy) = start_proxy("h2-cancelled").await;
    for (at, (answer, expected)) in answers.into_iter().enumerate() {
        let origin = origin_by_hand(answer).await;
        let mut channel = speak_http2(tunnel(proxy, origin).await).await;
        let path = format!("/echo.Echo/Unary{at}");
        let mut ask = unary(origin, &format!("Unary{at}"));
        let uri = ask.uri().to_string().replace("https:", "http:");
        *ask.uri_mut() = uri.parse().unwrap();
        let answer = soon("the answer", channel.send_request(ask)).await.unwrap();
        let mut answer = answer.into_body();
        let came = loop {
            match soon("the end", answer.frame()).await {
                Some(Ok(_)) => {}
                Some(Err(_)) => break false,
                None => break true,
            }
        };
        assert_eq!(came, expected.is_empty(), "{at}: the client");
        let relayed = record_that(&state, &path, |_| true).await;
        let request = EditableRequest::from_message_record(
            &relayed.scheme,
            &relayed.host,
            &relayed.method,
            &relayed.path,
            &relayed.request,
        );
        let replay = |request: EditableRequest| {
            let http2 = Some("HTTP/2".to_string());
            let sent = send_replay_request(state.clone(), request, None, Some(relayed.id), http2);
            async move { soon("the replay", sent).await.unwrap() }
        };
        let replayed = replay(request.clone()).await;
        // One that the server does not take in full.
        let mut long = request;
        long.body = "x".repeat(1 << 20);
        (long.headers).retain(|it| !it.name.eq_ignore_ascii_case("content-length"));
        let uploaded = replay(long).await;
        // Beside one, a cancelled answer looks as a whole one does.
        let told = Some(expected).filter(|it| it.contains(" of "));
        for (what, record, expected) in [
            ("relayed", &relayed, expected),
            ("replayed", &replayed, expected),
            ("uploaded", &uploaded, told.unwrap_or_default()),
        ] {
            let why = record.cut_off().unwrap_or_default();
            assert_eq!(why.is_empty(), expected.is_empty(), "{at}, {what}: {why}");
            assert!(why.contains(expected), "{at}, {what}: {why}");
            let response = record.response.as_ref().unwrap();
            assert_eq!(
                response.preview_truncated,
                !expected.is_empty(),
                "{at}, {what}"
            );
        }
    }
}
