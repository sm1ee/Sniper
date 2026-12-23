//! gRPC through the proxy: a client and an origin that speak HTTP/2 alone, as
//! gRPC libraries do, with the proxy between them. The status of a call comes
//! in the trailers, after the body.

use std::{convert::Infallible, net::SocketAddr, sync::Arc, time::Duration};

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
    let (frames, body) = as_it_comes();
    let mut answer = Response::builder().header("content-type", "application/grpc");
    if let Some(te) = te {
        answer = answer.header("x-te", te);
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
        let _ = frames.send(Frame::trailers(status("0", "fine")));
    });
    answer.body(body).unwrap()
}

async fn serve_connection(stream: impl Io, go_on: Arc<Notify>) {
    let service = service_fn(move |request| {
        let go_on = go_on.clone();
        async move { Ok::<_, Infallible>(serve_call(request, go_on).await) }
    });
    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
        .serve_connection(TokioIo::new(stream), service)
        .await;
}

/// An origin on loopback that speaks HTTP/2 alone.
async fn origin(tls: bool, go_on: Arc<Notify>) -> SocketAddr {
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
    config.alpn_protocols = vec![b"h2".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (acceptor, go_on) = (acceptor.clone(), go_on.clone());
            tokio::spawn(async move {
                if !tls {
                    serve_connection(stream, go_on).await;
                } else if let Ok(stream) = acceptor.accept(stream).await {
                    serve_connection(stream, go_on).await;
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
    let port = origin.port();
    let mut stream = TcpStream::connect(proxy).await.unwrap();
    let connect = format!("CONNECT localhost:{port} HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n");
    stream.write_all(connect.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.unwrap());
    }
    stream
}

async fn speak_http2(stream: impl Io) -> SendRequest<Body> {
    let (sender, connection) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
            .await
            .unwrap();
    tokio::spawn(connection);
    sender
}

/// A gRPC channel to `origin` through the proxy.
async fn channel(state: &AppState, proxy: SocketAddr, origin: SocketAddr) -> SendRequest<Body> {
    let stream = tunnel(proxy, origin).await;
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
        .connect(ServerName::try_from("localhost").unwrap(), stream)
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

async fn soon<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .unwrap_or_else(|_| panic!("{what} did not come"))
}

/// The next message of an answer.
async fn next(body: &mut Incoming) -> Bytes {
    let frame = soon("a message", body.frame()).await.unwrap().unwrap();
    frame.into_data().expect("a message, not the trailers")
}

async fn record_for(state: &AppState, path: &str) -> TransactionRecord {
    let session = state.session().await;
    for _ in 0..500 {
        let rows = session.store.list(&ListFilters::default()).await;
        if let Some(summary) = rows.into_iter().find(|summary| summary.path == path) {
            let record = session.store.get(summary.id).await.unwrap();
            if !record.response_trailers.is_empty() {
                return record;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no record with trailers for {path}");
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
