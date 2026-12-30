//! Requests that are sent at once: each server here notes when a request was
//! there but for its end, and when its end came.

use std::{
    convert::Infallible,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, Instant},
};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{body::Incoming, service::service_fn, Request, Response};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rcgen::generate_simple_self_signed;
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    ServerConfig,
};
use serde_json::{json, Value};
use sniper::{config::AppConfig, state::AppState};
use tokio::{
    io::{copy_bidirectional, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

const LONG: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Seen {
    connections: usize,
    open: usize,
    /// What each request asked, as soon as that was there.
    asked: Vec<String>,
    ended: Vec<Instant>,
    /// When the read came that brought the end of each HTTP/2 stream: the
    /// handlers start later, one after the other.
    stream_ends: Vec<Instant>,
}

/// Notes when the end of each HTTP/2 stream comes. The last is what came and
/// is not read as a frame yet.
struct Reads<T>(T, Origin, Vec<u8>);

impl<T> Reads<T> {
    fn came(&mut self, read: &[u8]) {
        const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
        let now = Instant::now();
        self.2.extend(read);
        if self.2.starts_with(PREFACE) {
            self.2.drain(..PREFACE.len());
        }
        while let [a, b, c, kind, flags, _, _, _, _, rest @ ..] = &*self.2 {
            let len = u32::from_be_bytes([0, *a, *b, *c]) as usize;
            // The preface came in part.
            if self.2.starts_with(b"PRI") || rest.len() < len {
                return;
            }
            // DATA or HEADERS with END_STREAM.
            if matches!(kind, 0 | 1) && flags & 1 == 1 {
                self.1.seen().stream_ends.push(now);
            }
            self.2.drain(..9 + len);
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Reads<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let read = Pin::new(&mut self.0).poll_read(cx, buf);
        self.came(&buf.filled()[before..]);
        read
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Reads<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[derive(Clone, Default)]
struct Origin {
    seen: Arc<Mutex<Seen>>,
    /// HTTP/2 streams at a time.
    most: Option<u32>,
    /// Reads all and answers nothing.
    silent: bool,
    /// Takes this long to say hello.
    late: Duration,
}

impl Origin {
    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap()
    }

    /// The first 18 get what they ask for.
    fn answer(&self) -> u16 {
        let mut seen = self.seen();
        seen.ended.push(Instant::now());
        if seen.ended.len() > 18 {
            409
        } else {
            200
        }
    }

    /// `alpn` is what it offers over TLS, or None for plain HTTP.
    async fn listen(self, alpn: Option<&[&str]>) -> SocketAddr {
        let tls = alpn.map(|alpn| {
            let made = generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let key = PrivatePkcs8KeyDer::from(made.key_pair.serialize_der());
            let certificate = CertificateDer::from(made.cert.der().to_vec());
            let mut config = ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![certificate], PrivateKeyDer::Pkcs8(key))
                .unwrap();
            config.alpn_protocols = alpn.iter().map(|name| name.as_bytes().to_vec()).collect();
            TlsAcceptor::from(Arc::new(config))
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                stream.set_nodelay(true).unwrap();
                let (origin, tls) = (self.clone(), tls.clone());
                {
                    let mut seen = origin.seen();
                    seen.connections += 1;
                    seen.open += 1;
                }
                tokio::spawn(async move {
                    match tls {
                        Some(tls) => {
                            tokio::time::sleep(origin.late).await;
                            let stream = tls.accept(stream).await.unwrap();
                            match stream.get_ref().1.alpn_protocol() {
                                Some(b"h2") => origin.http2(stream).await,
                                _ => origin.http1(stream).await,
                            }
                        }
                        None => origin.http1(stream).await,
                    }
                    origin.seen().open -= 1;
                });
            }
        });
        addr
    }

    async fn http1(&self, mut stream: impl AsyncRead + AsyncWrite + Unpin) {
        let mut came = Vec::new();
        loop {
            if !matches!(stream.read_buf(&mut came).await, Ok(1..)) {
                return;
            }
            let text = String::from_utf8_lossy(&came);
            let Some((head, body)) = text.split_once("\r\n\r\n") else {
                continue;
            };
            let length = head.split("Content-Length: ").nth(1);
            let length = length.map_or(0, |it| it.split('\r').next().unwrap().parse().unwrap());
            if body.len() == length {
                let line = head.lines().next().unwrap().to_string();
                self.seen().asked.push(line);
                break;
            }
        }
        let status = self.answer();
        if self.silent {
            let _ = stream.read_buf(&mut came).await;
            return;
        }
        let head = format!("HTTP/1.1 {status} It\r\nContent-Length: 2\r\n\r\nok");
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.read_buf(&mut came).await;
    }

    async fn http2(&self, stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static) {
        let service = service_fn(|request: Request<Incoming>| {
            let origin = self.clone();
            async move { origin.answer_stream(request).await }
        });
        let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
            .max_concurrent_streams(self.most)
            .serve_connection(
                TokioIo::new(Reads(stream, self.clone(), Vec::new())),
                service,
            )
            .await;
    }

    async fn answer_stream(
        &self,
        request: Request<Incoming>,
    ) -> Result<Response<Full<Bytes>>, Infallible> {
        let line = format!("{} {}", request.method(), request.uri().path());
        self.seen().asked.push(line);
        let Ok(body) = request.into_body().collect().await else {
            std::future::pending().await
        };
        let status = self.answer();
        if self.silent {
            std::future::pending::<()>().await;
        }
        let answer = Response::builder().status(status);
        Ok(answer.body(Full::new(body.to_bytes())).unwrap())
    }

    /// How far apart the ends came.
    fn spread(&self) -> Duration {
        let seen = self.seen();
        let ends = match &*seen.stream_ends {
            [] => &seen.ended,
            ends => {
                assert_eq!(ends.len(), seen.ended.len());
                ends
            }
        };
        *ends.iter().max().unwrap() - *ends.iter().min().unwrap()
    }
}

struct Bench {
    state: Arc<AppState>,
    session: Uuid,
    api: String,
    client: reqwest::Client,
    dir: std::path::PathBuf,
}

impl Bench {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("sniper-test-at-once-{}", Uuid::new_v4()));
        let config = AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 2_000,
            max_transaction_entries: 2_000,
            body_preview_bytes: 4096,
            data_dir: dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let app = sniper::api::router(state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            session: state.session().await.id(),
            state,
            api,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            dir,
        }
    }

    async fn post(&self, path: &str, mut body: Value) -> (u16, Value) {
        body["session_id"] = json!(self.session);
        let sent = self.client.post(format!("{}{path}", self.api));
        let answer = sent.json(&body).send().await.unwrap();
        let status = answer.status().as_u16();
        let text = answer.text().await.unwrap();
        let answer = serde_json::from_str(&text).unwrap_or(Value::String(text));
        (status, answer)
    }

    async fn at_once(&self, requests: Value, copies: usize) -> Value {
        let body = json!({ "requests": requests, "copies": copies });
        let sent = self.post("/api/replay/at-once", body);
        let (status, answer) = tokio::time::timeout(LONG, sent).await.unwrap();
        assert_eq!(status, 200, "{answer}");
        answer
    }

    async fn rows(&self) -> Vec<Value> {
        let sent = self.client.get(format!("{}/api/transactions", self.api));
        sent.send().await.unwrap().json().await.unwrap()
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn request(scheme: &str, host: SocketAddr, path: &str, body: &str) -> Value {
    let mut headers = vec![json!({ "name": "Host", "value": host.to_string() })];
    if !body.is_empty() {
        headers.push(json!({ "name": "Content-Length", "value": body.len().to_string() }));
    }
    let method = if body.is_empty() { "GET" } else { "POST" };
    json!({ "request": {
        "scheme": scheme, "host": host.to_string(), "method": method, "path": path,
        "headers": headers, "body": body, "body_encoding": "utf8", "preview_truncated": false,
    } })
}

/// A proxy that is asked for tunnels.
async fn tunnels() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            client.set_nodelay(true).unwrap();
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    assert!(client.read_buf(&mut head).await.unwrap() > 0);
                }
                let head = String::from_utf8(head).unwrap();
                let to = head.split(' ').nth(1).unwrap();
                let mut server = TcpStream::connect(to).await.unwrap();
                server.set_nodelay(true).unwrap();
                client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
                let _ = copy_bidirectional(&mut client, &mut server).await;
            });
        }
    });
    addr
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_go_at_once_and_their_answers_are_counted() {
    let bench = Bench::new().await;
    let h2 = &["h2", "http/1.1"][..];
    for (alpn, body, over, connections) in [
        (None, "amount=5", "HTTP/1.1", 20),
        (None, "", "HTTP/1.1", 20),
        (Some(&["http/1.1"][..]), "amount=5", "HTTP/1.1", 20),
        (Some(h2), "amount=5", "HTTP/2", 1),
        // Nothing but the headers, and a body of one byte.
        (Some(h2), "", "HTTP/2", 1),
        (Some(h2), "5", "HTTP/2", 1),
    ] {
        let origin = Origin::default();
        let addr = origin.clone().listen(alpn).await;
        let scheme = if alpn.is_some() { "https" } else { "http" };
        let sent = json!([request(scheme, addr, "/redeem", body)]);
        let answer = bench.at_once(sent, 20).await;
        let what = format!("{alpn:?} {body:?}: {answer}");
        assert_eq!(answer["over"], json!([over]), "{what}");
        assert_eq!(
            (&answer["asked"], &answer["together"]),
            (&json!(20), &json!(20)),
            "{what}"
        );
        assert_eq!(origin.seen().connections, connections, "{what}");
        let kinds = answer["answers"].as_array().unwrap();
        let counts: Vec<_> = kinds
            .iter()
            .map(|it| (&it["count"], &it["status"]))
            .collect();
        assert_eq!(
            counts,
            [(&json!(18), &json!(200)), (&json!(2), &json!(409))],
            "{what}"
        );
        // Each kind leads to its rows.
        let rows = bench.rows().await;
        for kind in kinds {
            let ids = kind["transaction_ids"].as_array().unwrap();
            assert_eq!(json!(ids.len()), kind["count"]);
            let row = rows.iter().find(|row| row["id"] == ids[0]).unwrap();
            assert_eq!(row["status"], kind["status"]);
        }
        let session = bench.state.session().await;
        let id: Uuid = serde_json::from_value(kinds[0]["transaction_ids"][0].clone()).unwrap();
        let row = session.store.get(id).await.unwrap();
        for note in ["Sent from Replay.", "Sent at the same moment as others."] {
            assert!(row.notes.iter().any(|it| it == note), "{:?}", row.notes);
        }
        assert_eq!(row.request.body_bytes(), body.as_bytes(), "{what}");
    }
    let log = bench.state.session().await.event_log.list(None).await;
    let lines: Vec<_> = log.iter().filter(|it| it.source == "replay").collect();
    assert_eq!(lines.len(), 6, "one line for all that go at once");
    assert!(
        lines[0].message.ends_with("18 × 200, 2 × 409"),
        "{:?}",
        lines[0]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ends_wait_for_the_slowest_connection() {
    let bench = Bench::new().await;
    let slow = Origin {
        late: Duration::from_millis(400),
        ..Origin::default()
    };
    let origins = [Origin::default(), Origin::default(), slow];
    let mut requests = Vec::new();
    for (origin, alpn) in origins.iter().zip(["h2", "http/1.1", "http/1.1"]) {
        let addr = origin.clone().listen(Some(&[alpn])).await;
        requests.push(request("https", addr, "/", "a=1"));
        requests.push(request("https", addr, "/", ""));
    }
    let began = Instant::now();
    let answer = bench.at_once(json!(requests), 1).await;
    assert_eq!(answer["together"], 6, "{answer}");
    assert_eq!(answer["answered_early"], 0, "{answer}");
    for origin in &origins {
        // The second of the slow one waited until the first had connected.
        let first = *origin.seen().ended.iter().min().unwrap();
        let waited = first - began;
        assert!(waited >= Duration::from_millis(800), "{waited:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_more_go_than_the_server_takes() {
    let bench = Bench::new().await;
    let origin = Origin {
        most: Some(8),
        ..Origin::default()
    };
    let addr = origin.clone().listen(Some(&["h2"])).await;
    let answer = bench
        .at_once(json!([request("https", addr, "/", "a=1")]), 20)
        .await;
    assert_eq!(origin.seen().ended.len(), 8);
    let told = [
        &answer["asked"],
        &answer["together"],
        &answer["server_takes"],
    ];
    assert_eq!(told, [&json!(20), &json!(8), &json!(8)], "{answer}");
    assert_eq!(answer["not_sent"], 12, "{answer}");
}

// One that finds no connection keeps the others back, and nothing said so:
// 4 were asked for and one came back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ones_that_were_not_sent_are_counted() {
    let bench = Bench::new().await;
    let gone = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = gone.local_addr().unwrap();
    drop(gone);
    let answer = bench
        .at_once(json!([request("http", closed, "/x", "")]), 4)
        .await;
    assert_eq!(answer["answers"][0]["count"], 1, "{answer}");
    assert_eq!(answer["not_sent"], 3, "{answer}");
    let log = bench.state.session().await.event_log.list(None).await;
    let said = &log.iter().find(|it| it.source == "replay").unwrap().message;
    assert!(said.ends_with("1 × no answer, 3 not sent"), "{said}");

    let open = Origin::default().listen(None).await;
    let answer = bench
        .at_once(json!([request("http", open, "/", "")]), 4)
        .await;
    assert_eq!(answer.get("not_sent"), None, "{answer}");
}

/// The tabs of a group: each once, to whatever server it goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_of_several_requests_goes_once() {
    let bench = Bench::new().await;
    let (one, two) = (Origin::default(), Origin::default());
    let first = one.clone().listen(Some(&["h2"])).await;
    let second = two.clone().listen(None).await;
    let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gone = nobody.local_addr().unwrap();
    drop(nobody);
    let requests = json!([
        request("https", first, "/a", "x=1"),
        request("http", second, "/b", ""),
        request("https", first, "/c", ""),
        request("http", gone, "/", ""),
    ]);
    let answer = bench.at_once(requests, 1).await;
    assert_eq!(answer["over"], json!(["HTTP/2", "HTTP/1.1"]), "{answer}");
    assert_eq!(answer["together"], 3, "{answer}");
    let lines = |origin: &Origin| {
        let mut lines: Vec<_> = origin.seen().asked.clone();
        lines.sort();
        lines
    };
    assert_eq!(lines(&one), ["GET /c", "POST /a"]);
    assert_eq!(lines(&two), ["GET /b HTTP/1.1"]);
    assert_eq!(one.seen().connections, 1);
    let failed = &answer["answers"][1];
    assert_eq!(
        (&failed["count"], &failed["status"]),
        (&json!(1), &Value::Null),
        "{answer}"
    );
    assert!(failed["error"].is_string());
    let log = bench.state.session().await.event_log.list(None).await;
    let line = &log.iter().find(|it| it.source == "replay").unwrap().message;
    let said =
        format!("3 of 4 requests sent at the same moment, POST {first}/a and 3 others: 3 × 200, 1 × no answer");
    assert_eq!(*line, said);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_log_names_where_they_went() {
    let bench = Bench::new().await;
    let origin = Origin::default();
    let addr = origin.clone().listen(None).await;
    let mut tab = request("http", addr, "/redeem", "a=1");
    tab["request"]["host"] = json!("shop.example.com");
    tab["request"]["headers"][0]["value"] = json!("shop.example.com");
    let port = addr.port().to_string();
    tab["target"] = json!({ "scheme": "http", "host": "127.0.0.1", "port": port });
    bench.at_once(json!([tab]), 3).await;
    let log = bench.state.session().await.event_log.list(None).await;
    let line = &log.iter().find(|it| it.source == "replay").unwrap().message;
    let said = format!("3 of 3 requests sent at the same moment, POST {addr}/redeem: 3 × 200");
    assert_eq!(*line, said);

    // The same request to two targets is not one address.
    let other = origin.listen(None).await;
    let mut there = tab.clone();
    there["target"]["port"] = json!(other.port().to_string());
    bench.at_once(json!([tab, there]), 1).await;
    let log = bench.state.session().await.event_log.list(None).await;
    let said =
        format!("2 of 2 requests sent at the same moment, POST {addr}/redeem and 1 other: 2 × 200");
    let lines: Vec<_> = log.iter().map(|it| &it.message).collect();
    assert!(lines.contains(&&said), "{lines:?}");
}

// It would go out as the last of what is sent, and the server answers and goes
// on reading: a client that is let go ends its connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_that_is_answered_early_is_still_sent_whole() {
    let bench = Bench::new().await;
    let slow = Origin {
        late: Duration::from_millis(400),
        ..Origin::default()
    };
    let slow = slow.listen(Some(&["http/1.1"])).await;
    let fails = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gone = fails.local_addr().unwrap();
    tokio::spawn(async move {
        let (_stream, _) = fails.accept().await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
    });
    let large = format!("{}amount=5", "a".repeat(8_000_000));
    let third = |addr| Some(request("https", addr, "/", ""));
    // The others are answered while the moment waits for the third. Where that
    // one fails, or there is none, no answer is left to wait for.
    for (body, answered_at, third) in [
        ("amount=5", "amount=", third(slow)),
        ("amount=5", "amount=", third(gone)),
        (&*large, "\r\n\r\n", None),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let reads = (0..2).map(|_| async {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut came = Vec::new();
                while !String::from_utf8_lossy(&came).contains(answered_at) {
                    assert!(stream.read_buf(&mut came).await.unwrap() > 0);
                }
                let answer = b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n";
                stream.write_all(answer).await.unwrap();
                tokio::time::sleep(Duration::from_millis(50)).await;
                while !came.ends_with(b"amount=5") && stream.read_buf(&mut came).await.unwrap() > 0
                {
                }
                came.len() - came.windows(4).position(|it| it == b"\r\n\r\n").unwrap() - 4
            });
            futures_util::future::join_all(reads).await
        });
        let upload = request("http", addr, "/", body);
        let uploads = [upload.clone(), upload].into_iter();
        // Windows takes a send of any size at once, so all of it can be gone by then.
        let can_be_gone = cfg!(windows) && third.is_none();
        let all: Vec<_> = uploads.chain(third).collect();
        let answer = bench.at_once(json!(all), 1).await;
        assert!(answer["answered_early"] == 2 || can_be_gone, "{answer}");
        assert_eq!(server.await.unwrap(), [body.len(); 2]);
    }
}

// The server says no by the head of an upload, and hangs up on the rest of it.
// Windows forgets what came before a reset.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_to_a_part_of_an_upload_is_read() {
    let bench = Bench::new().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = stream.read(&mut [0; 1024]).await.unwrap();
                // The connection has all it can take by then.
                tokio::time::sleep(Duration::from_millis(100)).await;
                let answer = b"HTTP/1.1 413 Too Large\r\nContent-Length: 2\r\n\r\nno";
                stream.write_all(answer).await.unwrap();
            });
        }
    });
    let body = "a".repeat(20_000_000);
    let answer = bench
        .at_once(json!([request("http", addr, "/", &body)]), 2)
        .await;
    assert_eq!(answer["answers"][0]["status"], 413, "{answer}");
    assert_eq!(answer["answers"][0]["count"], 2, "{answer}");
}

// The one who asked went away, by Cancel or by closing the window.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_one_leaves_no_connection() {
    let bench = Bench::new().await;
    for alpn in [None, Some(&["h2"][..])] {
        let origin = Origin {
            silent: true,
            ..Origin::default()
        };
        let addr = origin.clone().listen(alpn).await;
        let scheme = if alpn.is_some() { "https" } else { "http" };
        let sent = json!([request(scheme, addr, "/", "a=1")]);
        let sending = bench.at_once(sent, 10);
        tokio::select! {
            answer = sending => panic!("{answer}"),
            () = async {
                while origin.seen().ended.len() < 10 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            } => {}
        }
        let closed = async {
            while origin.seen().open > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let closed = tokio::time::timeout(LONG, closed).await;
        assert!(closed.is_ok(), "{alpn:?}: {} are open", origin.seen().open);
    }
}

// A server that hangs kept the answers of the others with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_one_says_what_came_by_then() {
    let bench = Bench::new().await;
    let silent = Origin {
        silent: true,
        ..Origin::default()
    };
    // No end goes before this one has said hello.
    let late = Origin {
        late: LONG,
        ..Origin::default()
    };
    for (slow, ended, together, answers) in [(silent, 3, 3, 2), (late, 0, 0, 0)] {
        let origin = Origin::default();
        let (addr, stuck) = (origin.clone().listen(None).await, slow.clone());
        let stuck = stuck.listen(Some(&["http/1.1"])).await;
        let requests = json!([
            request("http", addr, "/", "a=1"),
            request("http", addr, "/", "a=2"),
            request("https", stuck, "/", "a=3"),
        ]);
        let run = Uuid::new_v4();
        let sent = bench
            .client
            .post(format!("{}/api/replay/at-once", bench.api))
            .header("x-sniper-run", run.to_string())
            .json(&json!({ "session_id": bench.session, "requests": requests }))
            .send();
        let follow = format!("{}/api/access/runs/{run}", bench.api);
        let stop = async {
            loop {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let said = bench.client.get(&follow).send().await.unwrap();
                if said.status().is_success()
                    && said.json::<Value>().await.unwrap()["sent"] == answers
                    && origin.seen().asked.len() + slow.seen().asked.len() == ended
                {
                    break;
                }
            }
            bench.client.post(&follow).send().await.unwrap()
        };
        let both = async { tokio::join!(sent, stop) };
        let (answer, _) = tokio::time::timeout(LONG / 2, both).await.unwrap();
        let answer: Value = answer.unwrap().json().await.unwrap();
        assert_eq!(
            (&answer["asked"], &answer["together"], &answer["stopped"]),
            (&json!(3), &json!(together), &json!(3 - answers)),
            "{answer}"
        );
        assert_eq!(answer.get("not_sent"), None, "{answer}");
        let count = answer["answers"][0]["count"].as_u64().unwrap_or(0);
        assert_eq!(count, answers, "{answer}");
        // What was kept back does not go afterwards.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(origin.seen().ended.len() as u64, answers);
        // The next run of the window has another id, and this one is gone.
        let over = bench.client.get(&follow).send().await.unwrap();
        assert_eq!(over.status().as_u16(), 404);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scope_and_the_limits_hold() {
    let bench = Bench::new().await;
    let origin = Origin::default();
    let addr = origin.clone().listen(None).await;
    let one = request("http", addr, "/", "");
    for (requests, copies, why) in [
        (json!([one]), 1, "Send 2 to 50 requests at once."),
        (json!([one]), 51, "Send 2 to 50 requests at once."),
        (json!([]), 20, "Only one request goes out more than once."),
        (
            json!([one, one]),
            20,
            "Only one request goes out more than once.",
        ),
    ] {
        let body = json!({ "requests": requests, "copies": copies });
        let (status, said) = bench.post("/api/replay/at-once", body).await;
        assert_eq!((status, said), (400, json!(why)));
    }
    let scope = json!({ "scope_patterns": ["example.com"], "block_out_of_scope": true });
    let (status, said) = bench.post("/api/runtime", scope).await;
    assert_eq!(status, 200, "{said}");
    let answer = bench.at_once(json!([one]), 20).await;
    assert_eq!(answer["together"], 0, "{answer}");
    assert_eq!(answer["answers"][0]["status"], Value::Null, "{answer}");
    assert_eq!(origin.seen().connections, 0);
}

// The connection of a tab was made for the host its request names. A rule gave
// another tab another host, for which that connection looked the name up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_a_rule_changes_still_goes_to_the_target_of_its_tab() {
    let bench = Bench::new().await;
    let origin = Origin::default();
    let addr = origin.clone().listen(Some(&["h2"])).await;
    let rules = json!({ "rules": [{
        "id": Uuid::new_v4(), "enabled": true, "description": "", "scope": "request",
        "target": "header_value", "search": "app.example.com", "replace": "localhost",
        "regex": false, "case_sensitive": false, "path_pattern": "/b",
    }] });
    let (status, said) = bench.post("/api/match-replace", rules).await;
    assert_eq!(status, 200, "{said}");
    let scope = json!({ "scope_patterns": ["127.0.0.1"], "block_out_of_scope": true });
    let (status, said) = bench.post("/api/runtime", scope).await;
    assert_eq!(status, 200, "{said}");
    let tab = |path: &str| {
        let mut tab = request("https", addr, path, "");
        tab["request"]["host"] = json!("app.example.com");
        tab["request"]["headers"][0]["value"] = json!("app.example.com");
        let port = addr.port().to_string();
        tab["target"] = json!({ "scheme": "https", "host": "127.0.0.1", "port": port });
        tab
    };
    let answer = bench.at_once(json!([tab("/a"), tab("/b")]), 1).await;
    let mut asked = origin.seen().asked.clone();
    asked.sort();
    assert_eq!(asked, ["GET /a", "GET /b"], "{answer}");
    assert_eq!(answer["together"], 2, "{answer}");
}

/// How far apart the ends come. Run it by hand, with --nocapture.
#[ignore = "a measurement"]
#[tokio::test(flavor = "multi_thread")]
async fn how_far_apart() {
    let bench = Bench::new().await;
    let through = tunnels().await;
    let h2 = &["h2", "http/1.1"][..];
    let ways = [
        ("HTTP/1.1", None),
        ("HTTP/1.1 over TLS", Some(&["http/1.1"][..])),
        ("HTTP/2 over TLS", Some(h2)),
    ];
    for chain in [false, true] {
        let proxy = json!({ "enabled": chain, "url": format!("http://{through}"), "username": "", "password": "" });
        let (status, said) = bench
            .post("/api/runtime", json!({ "upstream_proxy": proxy }))
            .await;
        assert_eq!(status, 200, "{said}");
        for (name, alpn) in ways {
            if chain && alpn.is_none() {
                continue;
            }
            for held in [true, false] {
                let mut spreads = Vec::new();
                for _ in 0..30 {
                    let origin = Origin::default();
                    let addr = origin.clone().listen(alpn).await;
                    let scheme = if alpn.is_some() { "https" } else { "http" };
                    let one = request(scheme, addr, "/redeem", "amount=5");
                    if held {
                        let answer = bench.at_once(json!([one]), 20).await;
                        assert_eq!(answer["together"], 20, "{answer}");
                        spreads.push(origin.spread());
                    } else {
                        // Twenty presses of Send, for comparison.
                        let sends = (0..20).map(|_| bench.post("/api/replay/send", one.clone()));
                        futures_util::future::join_all(sends).await;
                        spreads.push(origin.spread());
                    }
                }
                spreads.sort();
                let what = if held { "at once" } else { "20 × Send" };
                let chain = if chain { "through a proxy" } else { "direct" };
                println!(
                    "{name}, {chain}, {what}: median {:?}, most {:?}",
                    spreads[15], spreads[29]
                );
            }
        }
    }
}
