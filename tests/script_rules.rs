//! Rules of Replace that are scripts, against servers on this machine.
use std::{
    convert::Infallible,
    future::Future,
    io::Write,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::body::Body;
use bytes::Bytes;
use futures_util::StreamExt;
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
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
use serde_json::{json, Value};
use sniper::{config::AppConfig, model::TransactionRecord, proxy::serve_proxy, state::AppState};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpListener,
};
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

const RAW: &[u8] = &[0xff, 0, 1, 0xfe];
const ME: &str = r#"{"price":5,"role":"user","access_token":"abc"}"#;

/// Ends a hang. No test waits for it otherwise.
async fn soon<T>(of: impl Future<Output = T>) -> T {
    let ended = tokio::time::timeout(Duration::from_secs(30), of).await;
    ended.expect("it did not end")
}

#[derive(Clone, Debug)]
struct Came {
    version: String,
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Bytes,
}

impl Came {
    fn header(&self, name: &str) -> Option<&str> {
        let mut named = self.headers.iter().filter(|(it, _)| it == name);
        named.next().map(|(_, value)| &**value)
    }
}

/// A server that keeps what came, and answers by the path.
struct Site {
    addr: SocketAddr,
    came: Arc<Mutex<Vec<Came>>>,
}

impl Site {
    async fn start(alpn: Option<&str>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let came = Arc::<Mutex<Vec<Came>>>::default();
        let tls = alpn.map(|alpn| {
            let certificate = generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
            let key = PrivatePkcs8KeyDer::from(certificate.key_pair.serialize_der());
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut config = ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from(certificate.cert.der().to_vec())],
                    PrivateKeyDer::Pkcs8(key),
                )
                .unwrap();
            config.alpn_protocols = vec![alpn.as_bytes().to_vec()];
            TlsAcceptor::from(Arc::new(config))
        });
        let kept = came.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (tls, kept) = (tls.clone(), kept.clone());
                tokio::spawn(async move {
                    match tls {
                        None => serve(stream, kept).await,
                        Some(tls) => {
                            if let Ok(stream) = tls.accept(stream).await {
                                serve(stream, kept).await;
                            }
                        }
                    }
                });
            }
        });
        Self { addr, came }
    }

    fn came(&self) -> Vec<Came> {
        std::mem::take(&mut self.came.lock().unwrap())
    }
}

async fn serve(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    came: Arc<Mutex<Vec<Came>>>,
) {
    let service = service_fn(move |request: Request<Incoming>| {
        let came = came.clone();
        async move {
            let (parts, body) = request.into_parts();
            let path = parts.uri.path_and_query().unwrap().to_string();
            let is_head = parts.method == http::Method::HEAD;
            let headers = parts.headers.iter().map(|(name, value)| {
                let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
                (name.to_string(), value)
            });
            let request = Came {
                version: format!("{:?}", parts.version),
                method: parts.method.to_string(),
                path: path.clone(),
                headers: headers.collect(),
                body: body.collect().await.unwrap().to_bytes(),
            };
            came.lock().unwrap().push(request);
            let answer = Response::builder().header("content-type", "text/plain");
            let answer = match &*path {
                _ if is_head => answer.header("content-length", "5").body(Body::empty()),
                "/gzip" => answer
                    .header("content-encoding", "gzip")
                    .body(Body::from(gzip(b"hello"))),
                "/raw" => answer.body(Body::from(RAW)),
                "/login" | "/api/me" => answer.body(Body::from(ME)),
                "/denied" => answer.status(403).body(Body::from("denied")),
                "/events" => {
                    let first = futures_util::stream::iter([Ok::<_, Infallible>("data: 1\n\n")]);
                    let open = first.chain(futures_util::stream::pending());
                    let answer = Response::builder().header("content-type", "text/event-stream");
                    answer.body(Body::from_stream(open))
                }
                _ => answer.body(Body::from("hello")),
            };
            Ok::<_, Infallible>(answer.unwrap())
        }
    });
    let _ = Builder::new(TokioExecutor::new())
        .serve_connection(TokioIo::new(stream), service)
        .await;
}

fn gzip(of: &[u8]) -> Vec<u8> {
    let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    packed.write_all(of).unwrap();
    packed.finish().unwrap()
}

struct Bench {
    state: Arc<AppState>,
    data_dir: PathBuf,
    session: Uuid,
    api: String,
    client: reqwest::Client,
    /// Goes through the proxy, and trusts its certificate.
    browser: reqwest::Client,
    /// As the browser, and knows HTTP/2 alone.
    http2: reqwest::Client,
}

impl Bench {
    async fn start() -> Self {
        let name = format!("sniper-test-script-rules-{}", Uuid::new_v4());
        Self::start_in(std::env::temp_dir().join(name)).await
    }

    async fn start_in(data_dir: PathBuf) -> Self {
        let config = AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 2000,
            max_transaction_entries: 2000,
            body_preview_bytes: 65536,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(serve_proxy(listener, state.clone()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let app = sniper::api::router(state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = reqwest::Certificate::from_der(state.certificates.root_der_bytes()).unwrap();
        let browser = || {
            reqwest::Client::builder()
                .proxy(reqwest::Proxy::all(&proxy).unwrap())
                .use_rustls_tls()
                .add_root_certificate(root.clone())
        };
        let bench = Self {
            session: state.session().await.id(),
            api,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            browser: browser().build().unwrap(),
            http2: browser().http2_prior_knowledge().build().unwrap(),
            state,
            data_dir,
        };
        // The certificates of the servers here are their own.
        let trusts = json!({ "upstream_insecure": true });
        bench.post("/api/runtime", trusts).await.unwrap();
        bench
    }

    async fn post(&self, path: &str, mut body: Value) -> Result<Value, (u16, String)> {
        body["session_id"] = json!(self.session);
        let request = self.client.post(format!("{}{path}", self.api)).json(&body);
        let response = soon(request.send()).await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        match status.is_success() {
            true => Ok(serde_json::from_str(&text).unwrap_or(Value::Null)),
            false => Err((status.as_u16(), text)),
        }
    }

    async fn rules(&self, rules: &[Value]) {
        let saved = self.post("/api/match-replace", json!({ "rules": rules }));
        saved.await.unwrap();
    }

    /// The rules as the API gives them.
    async fn saved(&self) -> Vec<Value> {
        let url = format!("{}/api/match-replace?session_id={}", self.api, self.session);
        let rules = self.client.get(url).send().await.unwrap();
        let rules: Value = rules.json().await.unwrap();
        rules.as_array().unwrap().clone()
    }

    /// All rows of HTTP but the tunnels, the newest last.
    async fn rows(&self) -> Vec<TransactionRecord> {
        let session = self.state.session().await;
        let (mut rows, mut number) = (Vec::new(), 1);
        while let Some(row) = session.store.numbered(number).await {
            number += 1;
            if row.method != "CONNECT" {
                rows.push(row);
            }
        }
        rows
    }

    /// The newest row, once it has its answer: a client can have that before.
    async fn row(&self) -> TransactionRecord {
        soon(async {
            loop {
                if let Some(row) = self.rows().await.pop() {
                    if row.status.is_some() {
                        return row;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
    }

    async fn replay(&self, site: &Site, path: &str) -> Result<Value, (u16, String)> {
        let request = request_for(site, path);
        self.post("/api/replay/send", json!({ "request": request }))
            .await
    }

    /// What the event log has of the rules.
    async fn said(&self) -> String {
        let entries = self.state.session().await.event_log.snapshot(None).await;
        let rules = entries.iter().filter(|it| it.source == "match_replace");
        let said: Vec<_> = rules
            .map(|it| format!("{}: {}", it.title, it.message))
            .collect();
        said.join("\n")
    }

    fn end(self) {
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }
}

fn request_for(site: &Site, path: &str) -> Value {
    let host = site.addr.to_string();
    json!({
        "scheme": "http", "host": host, "method": "GET", "path": path,
        "headers": [{ "name": "Host", "value": host }], "body": "", "body_encoding": "utf8",
        "preview_truncated": false,
    })
}

fn script(name: &str, code: &str) -> Value {
    json!({
        "id": Uuid::new_v4(), "enabled": true, "description": name, "scope": "request",
        "target": "any", "search": "", "replace": code, "regex": false,
        "case_sensitive": false, "script": true,
    })
}

fn with(mut rule: Value, field: &str, value: Value) -> Value {
    rule[field] = value;
    rule
}

#[tokio::test]
async fn a_rule_is_checked_when_it_is_saved() {
    let bench = Bench::start().await;
    let works = "function onRequest() {}";
    for (rules, why) in [
        (
            vec![script(
                "Sign",
                "function onRequest(request) {\n  let = ;\n}",
            )],
            "Replace rule Sign: line 2: ",
        ),
        (
            vec![script("", works), script("", "const a = 1;")],
            "Replace rule 2: it has no function onRequest and none onResponse",
        ),
        (
            vec![script("", "for (;;) {}")],
            "Replace rule 1: it took longer than 1 s",
        ),
        (
            vec![script("Sign", &format!("{works}//{}", "a".repeat(262_144)))],
            "Replace rule Sign: the code cannot be longer than 256 KB",
        ),
        (
            vec![with(script("", works), "used_in", json!([]))],
            "Replace rule 1 is used nowhere",
        ),
        (
            (0..21).map(|_| script("", works)).collect(),
            "No more than 20 scripts can be on",
        ),
    ] {
        let refused = bench.post("/api/match-replace", json!({ "rules": rules }));
        let (status, said) = refused.await.unwrap_err();
        assert_eq!(status, 400);
        assert!(said.starts_with(why), "{said}");
    }
    assert!(bench.saved().await.is_empty());

    // Off, 21 of them are fine.
    let off = (0..21).map(|_| with(script("", works), "enabled", json!(false)));
    bench.rules(&off.collect::<Vec<_>>()).await;
    let rule = with(
        script("Sign", works),
        "used_in",
        json!(["replay", "fuzzer"]),
    );
    bench.rules(&[rule.clone()]).await;
    let mut expected = with(rule, "placed_enabled", json!(true));
    expected["enabled"] = json!(false);
    assert_eq!(bench.saved().await, [expected]);
    bench.end();
}

#[tokio::test]
async fn a_test_shows_what_a_rule_changes_and_sends_nothing() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    // A rule changed the row: a test begins with what came before that.
    let code = "function onRequest(request) { request.headers['X-Was'] = 'there'; }";
    bench.rules(&[script("Was", code)]).await;
    let url = format!("http://{}/gzip", site.addr);
    let asked = bench.browser.post(url).body("price=5");
    asked.send().await.unwrap();
    let row = bench.row().await;
    site.came();

    let request = json!(row.sequence);
    let test = |rule: Value, more: Value| {
        let mut payload = json!({ "rule": rule, "request": request });
        for (field, value) in more.as_object().unwrap() {
            payload[field] = value.clone();
        }
        bench.post("/api/match-replace/test", payload)
    };
    let code = "
        console.log('loaded');
        function onRequest(request) {
            console.log(request.body);
            request.body = request.body.replace('5', '1');
        }
        function onResponse(response, request) {
            response.status = 201;
            response.body += ' ' + request.body;
        }";
    // It is off, and named by its ID.
    let off = with(script("", code), "enabled", json!(false));
    for more in [json!({}), json!({ "request": row.id })] {
        let tested = test(off.clone(), more).await.unwrap();
        let (request, response) = (&tested["request"], &tested["response"]);
        assert_eq!(request["before"]["body"], "price=5");
        assert_eq!(request["after"]["body"], "price=1");
        assert!(!request["before"]
            .to_string()
            .to_lowercase()
            .contains("x-was"));
        assert_eq!(response["before"]["body"], "hello");
        assert_eq!(response["before"]["status"], 200);
        assert_eq!(response["after"]["body"], "hello price=1");
        assert_eq!(response["after"]["status"], 201);
        assert_eq!(tested["output"], json!(["loaded", "price=5"]));
        assert_eq!(tested["notes"], json!([]), "what it wrote is told once");
        assert_eq!(
            (&tested["answered"], &tested["error"]),
            (&Value::Null, &Value::Null)
        );
    }

    let replies = "function onRequest() { return reply({ status: 404, body: 'none' }); }";
    let tested = test(script("Mock", replies), json!({})).await.unwrap();
    assert_eq!(tested["answered"], "reply");
    assert_eq!(tested["response"]["before"], Value::Null);
    assert_eq!(tested["response"]["after"]["status"], 404);
    assert_eq!(tested["response"]["after"]["body"], "none");
    assert_eq!(tested["error"], Value::Null);
    let tested = test(script("Mock", replies), json!({ "place": "checks" }))
        .await
        .unwrap();
    assert_eq!(tested["error"], "Not sent: the rule Mock answered it.");
    let drops = "function onRequest() { return drop(); }";
    let tested = test(script("", drops), json!({})).await.unwrap();
    assert_eq!(
        (&tested["answered"], &tested["response"]),
        (&json!("drop"), &Value::Null)
    );

    let fails = "function onRequest(request) {\n  request.body = '';\n  JSON.parse('x');\n}";
    let tested = test(script("", fails), json!({})).await.unwrap();
    let error = tested["error"].as_str().unwrap();
    assert!(error.starts_with("line 3: SyntaxError"), "{error}");
    assert_eq!(tested["notes"], json!([]));
    assert_eq!(tested["request"]["after"]["body"], "price=5");

    // A rule without a script, and one that is not for this request.
    let mut plain = script("", "six");
    plain.as_object_mut().unwrap().remove("script");
    plain["search"] = json!("5");
    let tested = test(plain.clone(), json!({})).await.unwrap();
    assert_eq!(tested["request"]["after"]["body"], "price=six");
    for (rule, more) in [
        (
            with(plain.clone(), "host_pattern", json!("example.com")),
            json!({}),
        ),
        (
            with(plain.clone(), "used_in", json!(["replay"])),
            json!({ "place": "proxy" }),
        ),
    ] {
        let tested = test(rule, more).await.unwrap();
        let error = tested["error"].as_str().unwrap();
        assert!(
            error.starts_with("The rule is not for this request"),
            "{error}"
        );
        assert_eq!(tested["request"]["after"], tested["request"]["before"]);
    }
    for (rule, more, why) in [
        (script("", "let"), json!({}), "line 1: "),
        (
            plain.clone(),
            json!({ "request": 999 }),
            "History does not have request 999.",
        ),
    ] {
        match test(rule, more).await {
            Ok(tested) => assert!(
                tested["error"].as_str().unwrap().starts_with(why),
                "{tested}"
            ),
            Err((status, said)) => assert_eq!((status, &*said), (400, why)),
        }
    }
    assert!(site.came().is_empty());
    assert_eq!(bench.rows().await.len(), 1);
    assert_eq!(bench.saved().await.len(), 1);
    bench.end();
}

// The proxy runs no script on an answer without an end, nor on gRPC. A test showed the
// one as changed, and said of the other that nothing changes, without the reason.
#[tokio::test]
async fn a_test_leaves_out_what_the_proxy_leaves_out() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let code = "function onRequest(r) { r.headers['X-A'] = '1'; }";
    let both = format!("{code} function onResponse(r) {{ r.body = 'changed'; }}");
    for (path, kind, code, note) in [
        (
            "/events",
            "text/plain",
            &*both,
            "Both did not run on the response: it was passed on as it arrived.",
        ),
        (
            "/raw",
            "application/grpc",
            code,
            "Both did not run: a script leaves WebSocket and gRPC alone.",
        ),
    ] {
        let asked = bench.browser.post(format!("http://{}{path}", site.addr));
        let asked = asked.header("content-type", kind).body("price=5");
        drop(asked.send().await.unwrap());
        let row = soon(async {
            loop {
                let row = bench.row().await;
                if row.path == path && row.response.is_some() {
                    return row.id;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        let request = json!({ "rule": script("Both", code), "request": row.await });
        let test = |payload| bench.post("/api/match-replace/test", payload);
        let tested = test(request.clone()).await.unwrap();
        assert_eq!(tested["response"]["after"], tested["response"]["before"]);
        assert_eq!(tested["notes"], json!([note]));
        let replayed = with(request, "place", json!("replay"));
        let tested = test(replayed).await.unwrap();
        let changes = tested["response"]["after"]["body"] == "changed";
        assert_eq!(changes, path == "/events", "Replay waits for it");
    }
    bench.end();
}

#[tokio::test]
async fn a_test_finds_the_newest_row_that_the_rule_is_for() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let port = site.addr.port();
    for (host, path) in [
        ("localhost", "/old"),
        ("localhost", "/raw"),
        ("127.0.0.1", "/other"),
    ] {
        let url = format!("http://{host}:{port}{path}");
        bench.browser.get(url).send().await.unwrap();
    }
    let rows = soon(async {
        while bench.rows().await.len() < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        bench.rows().await
    });
    let rows = rows.await;
    let here = |rule: Value| with(rule, "host_pattern", json!("localhost"));
    let rule = here(script(
        "",
        "function onRequest(request) { request.path = '/new'; }",
    ));
    let old = with(rule.clone(), "path_pattern", json!("/old"));
    for (rule, more, at) in [
        (rule.clone(), json!({}), 1),
        (old.clone(), json!({}), 0),
        // The one that is marked, and another where the rule is not for it or it is gone.
        (
            rule.clone(),
            json!({ "request": rows[0].id, "or_newest": true }),
            0,
        ),
        (
            rule.clone(),
            json!({ "request": rows[2].id, "or_newest": true }),
            1,
        ),
        (
            rule.clone(),
            json!({ "request": Uuid::new_v4(), "or_newest": true }),
            1,
        ),
    ] {
        let mut payload = json!({ "rule": rule });
        for (field, value) in more.as_object().unwrap() {
            payload[field] = value.clone();
        }
        let tested = bench
            .post("/api/match-replace/test", payload)
            .await
            .unwrap();
        let row = json!({
            "id": rows[at].id, "number": rows[at].sequence, "method": "GET",
            "host": rows[at].host, "path": rows[at].path, "http_version": "HTTP/1.1",
        });
        assert_eq!(tested["row"], row, "{more}");
        assert_eq!(tested["request"]["after"]["path"], "/new");
    }
    let nowhere = with(rule, "host_pattern", json!("example.com"));
    let test = bench.post("/api/match-replace/test", json!({ "rule": nowhere }));
    let (status, said) = test.await.unwrap_err();
    assert_eq!(status, 400);
    assert!(
        said.starts_with("HTTP has no request that this rule is for."),
        "{said}"
    );
    bench.end();
}

/// The examples of the editor, each by its label.
fn examples() -> Vec<(String, String)> {
    let all = include_str!("../web/script-rule.js").replace("\r\n", "\n");
    let (_, all) = all.split_once("const EXAMPLES = [").unwrap();
    let (all, _) = all.split_once("}];").unwrap();
    let parts = all.split("label: \"").skip(1).map(|one| {
        let (label, rest) = one.split_once('"').unwrap();
        let code = rest.split('`').nth(1).unwrap();
        (label.to_string(), code.replace("\\\\", "\\"))
    });
    parts.collect()
}

#[tokio::test]
async fn each_example_of_the_editor_runs_as_it_stands() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let url = format!("http://{}/api/me", site.addr);
    let asked = bench.browser.post(url).body(ME).send().await.unwrap();
    assert_eq!(asked.text().await.unwrap(), ME);
    bench.row().await;
    let examples = examples();
    let labels: Vec<_> = examples.iter().map(|(label, _)| &**label).collect();
    let all = [
        "Change a JSON value",
        "Sign the body",
        "Answer without sending",
        "Change a response",
        "Carry a token over",
    ];
    assert_eq!(labels, all);
    for (label, code) in &examples {
        let payload = json!({ "rule": script(label, code) });
        let tested = bench
            .post("/api/match-replace/test", payload)
            .await
            .unwrap();
        assert_eq!(tested["error"], Value::Null, "{label}");
        let (request, response) = (&tested["request"]["after"], &tested["response"]["after"]);
        let header = |name: &str| {
            let headers = request["headers"].as_array().unwrap();
            let named = headers.iter().find(|it| it["name"] == name);
            named.map(|it| it["value"].as_str().unwrap().to_string())
        };
        match &**label {
            "Change a JSON value" => {
                let body: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
                assert_eq!(body["price"], 1);
            }
            "Sign the body" => assert_eq!(header("X-Signature").unwrap().len(), 64),
            "Answer without sending" => {
                assert_eq!(tested["answered"], "reply");
                assert_eq!(response["body"], r#"{"role":"admin"}"#);
            }
            "Change a response" => assert!(response["body"].as_str().unwrap().contains("admin")),
            // Its first request has none, and the next one has that of the answer.
            _ => {
                assert_eq!(header("Authorization"), None);
                bench.rules(&[script(label, code)]).await;
                for _ in 0..2 {
                    let url = format!("http://{}/api/me", site.addr);
                    let asked = bench.browser.post(url).body(ME).send().await.unwrap();
                    asked.text().await.unwrap();
                }
                let signed = site.came().pop().unwrap();
                assert_eq!(signed.header("authorization"), Some("Bearer abc"));
            }
        }
    }
    bench.end();
}

#[tokio::test]
async fn the_scripts_of_the_guide_run_as_they_stand() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let guide = include_str!("../docs/guides/http-debugging.md").replace("\r\n", "\n");
    let codes: Vec<_> = (guide.split("```js\n").skip(1))
        .map(|rest| rest.split_once("```").unwrap().0)
        .collect();
    let helpers = "function onRequest(request) {
        const secret = { mode: 'cbc', key: '0123456789abcdef', iv: '0123456789abcdef', as: 'base64' };
        const data = aesEncrypt({ ...secret, data: 'é' });
        request.headers['X-A'] = [sha256('a', 'base64').length, hmacSha256('k', 'a', 'bytes').length,
            aesDecrypt({ ...secret, data: base64Decode(data), as: 'text' }) === 'é',
            toText(base64Decode(base64Encode('é'))) === 'é', uuid().length].join();
    }";
    let [signs, carries] = codes[..] else {
        panic!("{codes:?}")
    };
    let sign = with(script("", signs), "path_pattern", json!("/api"));
    let help = script("", helpers);
    bench.rules(&[sign, script("", carries), help]).await;
    for path in ["/login", "/api/me"] {
        let asked = bench.browser.post(format!("http://{}{path}", site.addr));
        soon(asked.body(ME).send()).await.unwrap();
        let notes = bench.row().await.notes.join("\n");
        assert!(!notes.contains("failed"), "{notes}");
    }
    let sent = site.came().pop().unwrap();
    assert_eq!(sent.header("x-signature").unwrap().len(), 64);
    assert_eq!(sent.header("authorization"), Some("Bearer abc"));
    assert_eq!(sent.header("x-a"), Some("44,32,true,true,36"));
    bench.end();
}

#[tokio::test]
async fn a_script_changes_requests_and_answers_over_each_protocol() {
    let bench = Bench::start().await;
    let code = "
        function onRequest(request) {
            request.path = request.path.replace('?x', '');
            request.body = request.body.replace('five', 'one');
            request.headers['X-Sign'] = hmacSha256('key', request.body);
        }
        function onResponse(response, request) {
            if (response.headers['content-type'] === 'text/plain' && request.path !== '/raw') {
                response.body = response.body.toUpperCase();
                response.headers.add('X-Seen', request.headers['x-sign']);
            }
        }";
    bench.rules(&[script("Sign", code)]).await;
    for (alpn, browser, version) in [
        (None, &bench.browser, "HTTP/1.1"),
        (Some("http/1.1"), &bench.browser, "HTTP/1.1"),
        (Some("h2"), &bench.http2, "HTTP/2.0"),
    ] {
        let site = Site::start(alpn).await;
        let scheme = if alpn.is_some() { "https" } else { "http" };
        let place = format!("{scheme}://localhost:{}", site.addr.port());
        for (path, body, came) in [
            ("/plain?x", gzip(b"price=five"), &b"price=one"[..]),
            ("/gzip", b"price=five".to_vec(), b"price=one"),
            ("/raw", RAW.to_vec(), RAW),
        ] {
            let what = format!("{path} over {alpn:?}");
            let mut asked = browser.post(format!("{place}{path}")).body(body.clone());
            if path == "/plain?x" {
                asked = asked.header("content-encoding", "gzip");
            }
            let answer = soon(asked.send()).await.unwrap();
            let sign = answer.headers().get("x-seen").cloned();
            let length = answer.headers()["content-length"]
                .to_str()
                .unwrap()
                .to_string();
            let encoding = answer.headers().get("content-encoding").cloned();
            let got = answer.bytes().await.unwrap();
            assert_eq!(length, got.len().to_string(), "{what}");

            let sent = site.came().pop().unwrap();
            assert_eq!((&*sent.version, &*sent.method), (version, "POST"), "{what}");
            assert_eq!(sent.path, path.replace("?x", ""), "{what}");
            let row = bench.row().await;
            assert!(row.original_request.is_some(), "{what}");
            if path == "/raw" {
                // It wrote the text that it read, which is no change.
                assert_eq!(sent.body, RAW, "{what}");
                assert_eq!(got, RAW, "{what}");
                continue;
            }
            assert_eq!(sent.body, came, "{what}");
            let length = came.len().to_string();
            assert_eq!(sent.header("content-length"), Some(&*length), "{what}");
            assert_eq!(sent.header("content-encoding"), None, "{what}");
            assert_eq!((&got[..], encoding), (&b"HELLO"[..], None), "{what}");
            assert_eq!(sign.unwrap(), sent.header("x-sign").unwrap(), "{what}");
            assert_eq!(row.status, Some(200), "{what}");
            let before = row.original_request.unwrap();
            assert_eq!(before.body_bytes(), b"price=five", "{what}");
            let before = row.original_response.unwrap();
            assert_eq!(before.body_bytes(), b"hello", "{what}");
            for side in ["request", "response"] {
                let note = format!("Replace rule applied to the {side}: Sign");
                assert!(row.notes.contains(&note), "{what}: {:?}", row.notes);
            }
        }
    }
    bench.end();
}

// A body that is no text stays as it is where a script leaves it alone.
#[tokio::test]
async fn a_body_that_is_no_text_outlives_a_script() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let code = "
        function onRequest(request) { request.headers['X-Length'] = request.bytes.length; }
        function onResponse(response) { response.headers['X-First'] = response.bytes[0]; }";
    bench.rules(&[script("", code)]).await;
    let asked = bench
        .browser
        .post(format!("http://{}/raw", site.addr))
        .body(RAW);
    let answer = soon(asked.send()).await.unwrap();
    assert_eq!(answer.headers()["x-first"], "255");
    assert_eq!(answer.bytes().await.unwrap(), RAW);
    let sent = site.came().pop().unwrap();
    assert_eq!((&sent.body[..], sent.header("x-length")), (RAW, Some("4")));
    bench.end();
}

#[tokio::test]
async fn a_script_answers_and_drops_where_a_person_looks_and_is_an_error_elsewhere() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let code = "
        function onRequest(request) {
            if (request.path === '/mock')
                return reply({ status: 202, headers: { 'X-Mock': 'yes' }, body: '{\"a\":1}' });
            if (request.path === '/drop') return drop();
        }";
    bench.rules(&[script("Mock", code)]).await;
    let url = |path: &str| format!("http://{}{path}", site.addr);

    let answer = soon(bench.browser.get(url("/mock")).send()).await.unwrap();
    assert_eq!(
        (answer.status(), &answer.headers()["x-mock"]),
        (StatusCode::ACCEPTED, &"yes".parse().unwrap())
    );
    assert_eq!(answer.text().await.unwrap(), "{\"a\":1}");
    let row = bench.row().await;
    let told = "Answered by a Replace rule, and nothing was sent: Mock";
    assert_eq!((row.status, &*row.notes[0]), (Some(202), told));
    assert_eq!(row.response.unwrap().body_preview, "{\"a\":1}");

    let answer = soon(bench.browser.get(url("/drop")).send()).await.unwrap();
    assert_eq!(answer.status(), StatusCode::FORBIDDEN);
    let row = bench.row().await;
    assert_eq!(
        (row.path.as_str(), &*row.notes[0]),
        ("/drop", "Dropped by a Replace rule: Mock")
    );

    let row = bench.replay(&site, "/mock").await.unwrap();
    assert_eq!(
        (&row["status"], &row["notes"][0]),
        (&json!(202), &json!(told))
    );
    let (_, error) = bench.replay(&site, "/drop").await.unwrap_err();
    assert!(error.contains("Dropped by a Replace rule: Mock"), "{error}");

    // Each of these would take the answer for that of the server.
    let rows = bench.rows().await.len();
    let why = "Not sent: the rule Mock answered it.";
    for (path, at_once) in [("/mock", why), ("/drop", "Dropped by a Replace rule: Mock")] {
        let both = json!([{ "request": request_for(&site, path) }, { "request": request_for(&site, path) }]);
        let sent = bench
            .post("/api/replay/at-once", json!({ "requests": both }))
            .await;
        assert!(format!("{sent:?}").contains(at_once), "{sent:?}");
        let attack =
            json!({ "template": request_for(&site, "/$payload$"), "payloads": [&path[1..]] });
        let attack = bench.post("/api/fuzzer/attacks", attack).await.unwrap();
        let session = bench.state.session().await;
        let id = attack["id"].as_str().unwrap().parse().unwrap();
        let attack = soon(async {
            loop {
                let attack = session.fuzzer.get(id).await.unwrap();
                if !attack.running {
                    return attack;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        let note = attack.await.results[0].note.clone().unwrap();
        assert!(note.contains(why), "{note}");
    }
    assert_eq!(bench.rows().await.len(), rows);
    assert!(site.came().is_empty());
    bench.end();
}

#[tokio::test]
async fn a_rule_is_used_only_where_it_is_for() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let mut rules = Vec::new();
    for place in ["proxy", "replay", "fuzzer", "checks"] {
        let code = format!("function onRequest(request) {{ request.headers['X-{place}'] = 1; }}");
        rules.push(with(script("", &code), "used_in", json!([place])));
    }
    bench.rules(&rules).await;
    let places = |came: &[Came]| -> Vec<String> {
        let names = came
            .iter()
            .flat_map(|it| &it.headers)
            .map(|(name, _)| name.clone());
        let mut names: Vec<_> = names
            .filter(|name| {
                name.starts_with("x-")
                    && !name.contains("original")
                    && !name.contains("rewrite")
                    && !name.contains("forward")
            })
            .collect();
        names.sort();
        names.dedup();
        names
    };
    soon(
        bench
            .browser
            .get(format!("http://{}/denied", site.addr))
            .send(),
    )
    .await
    .unwrap();
    assert_eq!(places(&site.came()), ["x-proxy"]);
    let number = bench.row().await.sequence.to_string();
    bench.replay(&site, "/").await.unwrap();
    assert_eq!(places(&site.came()), ["x-replay"]);
    let around = bench
        .post("/api/access/around", json!({ "request": number }))
        .await;
    around.unwrap();
    let came = site.came();
    assert!(came.len() > 2 && came.iter().all(|it| it.header("x-checks").is_some()));
    assert!(came.iter().all(|it| it.header("x-replay").is_none()));
    bench.end();
}

// What the script of a path did to the request, it undoes in the answer.
#[tokio::test]
async fn a_script_that_changes_the_path_gets_the_answer_too() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let code = "
        function onRequest(request) { request.path = request.path.replace('/old', '/new'); }
        function onResponse(response) { response.headers['X-Seen'] = 1; }";
    let rule = script("", code);
    bench
        .rules(&[with(rule, "path_pattern", json!("/old"))])
        .await;
    let url = |path: &str| format!("http://{}{path}", site.addr);
    let answer = soon(bench.browser.get(url("/old/a")).send()).await.unwrap();
    assert_eq!(site.came()[0].path, "/new/a");
    assert!(answer.headers().contains_key("x-seen"));
    let row = bench.replay(&site, "/old/b").await.unwrap();
    assert!(row["response"].to_string().contains("x-seen"), "{row}");
    let answer = soon(bench.browser.get(url("/new/c")).send()).await.unwrap();
    assert!(!answer.headers().contains_key("x-seen"));
    bench.end();
}

// A browser sends its cookies one by one over HTTP/2, and the row has one header.
#[tokio::test]
async fn a_script_reads_the_cookies_of_http2_as_one_header() {
    let (bench, site) = (Bench::start().await, Site::start(Some("h2")).await);
    let code = "
        function onRequest(request) {
            request.headers['X-Saw'] = request.headers.cookie;
            request.headers.cookie = request.headers.cookie.replace('b=2', 'b=9');
        }";
    bench.rules(&[script("", code)]).await;
    let asked = (bench
        .http2
        .get(format!("https://localhost:{}/plain", site.addr.port())))
    .header("cookie", "a=1")
    .header("cookie", "b=2")
    .header("cookie", "c=3");
    soon(asked.send()).await.unwrap();
    let sent = site.came().pop().unwrap();
    assert_eq!(sent.header("x-saw"), Some("a=1; b=2; c=3"));
    assert_eq!(sent.header("cookie"), Some("a=1; b=9; c=3"));
    bench.end();
}

// The length of a body that the client never gets breaks its HTTP/2 stream.
#[tokio::test]
async fn a_client_that_asked_for_a_body_gets_a_whole_answer_where_a_script_asked_for_the_head() {
    let (bench, site) = (Bench::start().await, Site::start(Some("h2")).await);
    let url = format!("https://localhost:{}/plain", site.addr.port());
    let head = script(
        "",
        "function onRequest(request) { request.method = 'HEAD'; }",
    );
    let mock = script(
        "",
        "function onRequest() { return reply({ body: 'made' }); }",
    );
    let see = script("", "function onResponse(response) { response.body; }");
    for (rules, body) in [
        (vec![head.clone()], ""),
        (vec![head.clone(), see], ""),
        (vec![head, mock], "made"),
    ] {
        bench.rules(&rules).await;
        let answer = soon(bench.http2.get(&url).send()).await.unwrap();
        assert_eq!(answer.text().await.unwrap(), body);
    }
    assert_eq!(site.came()[0].method, "HEAD");
    bench.end();
}

#[tokio::test]
async fn two_hundred_requests_at_once_are_counted_without_a_gap() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let code = "let n = 0; function onRequest(request) { request.path = '/' + ++n; }";
    bench.rules(&[script("", code)]).await;
    let asks = (0..200).map(|_| bench.browser.get(format!("http://{}/x", site.addr)).send());
    for answer in soon(futures_util::future::join_all(asks)).await {
        assert_eq!(answer.unwrap().status(), 200);
    }
    let mut came: Vec<u32> = site
        .came()
        .iter()
        .map(|it| it.path[1..].parse().unwrap())
        .collect();
    came.sort();
    assert_eq!(came, (1..=200).collect::<Vec<_>>());
    bench.end();
}

#[tokio::test]
async fn a_slow_script_holds_up_no_other_host_and_its_message_goes_on() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let code = "function onRequest(request) { request.path = '/changed'; for (;;) {} }";
    bench
        .rules(&[
            with(script("Slow", code), "host_pattern", json!("localhost")),
            with(
                script("Fast", "function onRequest() {}"),
                "host_pattern",
                json!("127.0.0.1"),
            ),
        ])
        .await;
    let slow = bench
        .browser
        .get(format!("http://localhost:{}/slow", site.addr.port()))
        .send();
    let slow = tokio::spawn(slow);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let fast = bench.browser.get(format!("http://{}/fast", site.addr));
    assert_eq!(soon(fast.send()).await.unwrap().status(), 200);
    assert!(!slow.is_finished());
    assert_eq!(soon(slow).await.unwrap().unwrap().status(), 200);
    assert_eq!(site.came().last().unwrap().path, "/slow");
    let row = bench.row().await;
    let why = "Replace rule failed on the request: Slow: it took longer than 1 s";
    assert!(
        row.notes.iter().any(|it| it.starts_with(why)),
        "{:?}",
        row.notes
    );
    assert!(row.original_request.is_none());
    bench.end();
}

#[tokio::test]
async fn an_error_has_its_line_in_the_row_and_its_rule_alone_in_the_event_log() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let code = "function onRequest(request) {\n  throw new Error(request.body);\n}";
    let works = "function onRequest(request) { request.headers['X-A'] = request.body; }";
    bench
        .rules(&[script("Sign", code), script("Copy", works)])
        .await;
    let asked = bench
        .browser
        .post(format!("http://{}/", site.addr))
        .body("hunter2");
    soon(asked.send()).await.unwrap();
    let notes = bench.row().await.notes.join("\n");
    let why = "Replace rule failed on the request: Sign: line 2: Error: hunter2";
    assert!(notes.contains(why), "{notes}");
    let said = bench.said().await;
    assert!(said.contains("Script failed: Sign"), "{said}");
    assert!(
        said.contains("Rules applied: Replace rule applied to the request: Copy"),
        "{said}"
    );
    assert!(!said.contains("hunter2"), "{said}");
    bench.end();
}

// The client was told that an address could not be built, and nobody by what.
#[tokio::test]
async fn a_path_that_no_address_can_have_names_the_rules_that_changed_it() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let code = "function onRequest(request) { request.path = '/a b'; }";
    let idle = script("Idle", "function onRequest() {}");
    bench.rules(&[script("Space", code), idle]).await;
    let asked = bench.browser.get(format!("http://{}/", site.addr));
    let answer = soon(asked.send()).await.unwrap();
    assert_eq!(answer.status(), 400);
    let told = answer.text().await.unwrap();
    assert!(told.contains("a space in it is written as %20"), "{told}");
    assert!(site.came().is_empty());
    let row = bench.row().await;
    assert_eq!(
        row.notes,
        [
            "Replace rule applied to the request: Space",
            "Proxy rejected request: no address can have this path: a space in it is written as %20",
        ]
    );
    bench.end();
}

// It would wait for the end of an answer that has none.
#[tokio::test]
async fn an_answer_without_an_end_goes_on_and_its_row_says_that_no_script_ran() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    for (code, is_told) in [
        (
            "function onResponse(response) { response.body = ''; }",
            true,
        ),
        ("function onRequest() {}", false),
    ] {
        bench.rules(&[script("Live", code)]).await;
        let asked = bench.browser.get(format!("http://{}/events", site.addr));
        let mut answer = soon(asked.send()).await.unwrap();
        assert_eq!(soon(answer.chunk()).await.unwrap().unwrap(), "data: 1\n\n");
        drop(answer);
        let notes = bench.row().await.notes.join("\n");
        assert_eq!(notes.contains("Live"), is_told, "{notes}");
    }
    bench.end();
}

#[tokio::test]
async fn a_rule_can_be_saved_anew_while_requests_run() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let rule = |version: u32| {
        let code = format!("function onRequest(request) {{ request.path = '/v{version}'; }}");
        let mut rule = script("", &code);
        rule["id"] = json!("6f2b0f2e-2f0e-4d6e-9a53-3a3f6d8f6a10");
        rule
    };
    bench.rules(&[rule(0)]).await;
    let client = bench.browser.clone();
    let url = format!("http://{}/x", site.addr);
    let asking = tokio::spawn(async move {
        for _ in 0..40 {
            let asks = (0..5).map(|_| client.get(&url).send());
            for answer in futures_util::future::join_all(asks).await {
                assert_eq!(answer.unwrap().status(), 200);
            }
        }
    });
    let mut last = 0;
    while !asking.is_finished() {
        last += 1;
        bench.rules(&[rule(last)]).await;
    }
    asking.await.unwrap();
    assert!(last > 1);
    let came = site.came();
    assert_eq!(came.len(), 200);
    assert!(came.iter().all(|it| it.path.starts_with("/v")), "{came:?}");
    soon(bench.browser.get(format!("http://{}/x", site.addr)).send())
        .await
        .unwrap();
    assert_eq!(site.came()[0].path, format!("/v{last}"));
    bench.end();
}

#[tokio::test]
async fn a_session_that_is_loaded_again_has_its_scripts_and_an_older_save_leaves_them_off() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let code = "let n = 0; function onRequest(request) { request.path = '/' + ++n; }";
    let rule = with(script("Count", code), "host_pattern", json!("127.0.0.1"));
    bench.rules(&[rule]).await;
    let url = format!("http://{}/x", site.addr);
    for _ in 0..2 {
        soon(bench.browser.get(&url).send()).await.unwrap();
    }
    assert_eq!(site.came()[1].path, "/2");
    let saved = bench.saved().await;
    let data_dir = bench.data_dir.clone();
    drop(bench);

    let bench = Bench::start_in(data_dir).await;
    assert_eq!(bench.saved().await, saved);
    soon(bench.browser.get(&url).send()).await.unwrap();
    assert_eq!(site.came()[0].path, "/1");

    // 0.5.5 reads the rule as off, and writes what it knows of it.
    let mut old = saved[0].clone();
    assert_eq!(
        (&old["enabled"], &old["conditional_enabled"]),
        (&json!(false), &json!(false))
    );
    for field in ["script", "used_in", "placed_enabled"] {
        old.as_object_mut().unwrap().remove(field);
    }
    bench.rules(&[old]).await;
    let saved = bench.saved().await.remove(0);
    assert_eq!(
        (&saved["replace"], &saved["conditional_enabled"]),
        (&json!(code), &json!(false))
    );
    soon(bench.browser.get(&url).send()).await.unwrap();
    assert_eq!(site.came()[0].path, "/x");
    bench.end();
}

/// Says how many requests a second go through the proxy. Run it by itself:
/// `cargo test --release --test script_rules -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn how_many_requests_go_through_in_a_second() {
    let (bench, site) = (Bench::start().await, Site::start(None).await);
    let mut plain = script("", "b");
    plain.as_object_mut().unwrap().remove("script");
    plain["search"] = json!("a");
    plain["target"] = json!("body");
    let request = "function onRequest(request) { request.headers['X-A'] = sha256(request.path); }";
    let both = format!("{request} function onResponse(response) {{ response.body += '!'; }}");
    let mut kinds = [
        ("without rules", vec![], Vec::new()),
        ("with a plain rule", vec![plain], Vec::new()),
        (
            "with a script for requests",
            vec![script("", request)],
            Vec::new(),
        ),
        (
            "with a script for both",
            vec![script("", &both)],
            Vec::new(),
        ),
    ];
    // In turns, since whatever else runs here slows all of them down, and in short
    // ones: after a second of this each kind goes at the same 2,000, rules or not.
    for _ in 0..9 {
        for (_, rules, counts) in &mut kinds {
            bench.rules(rules).await;
            let from = Instant::now();
            let asking = (0..32).map(|_| {
                let (client, url) = (bench.browser.clone(), format!("http://{}/a", site.addr));
                tokio::spawn(async move {
                    for _ in 0..10 {
                        let answer = client.get(&url).send().await.unwrap();
                        assert_eq!(answer.status(), 200);
                        answer.bytes().await.unwrap();
                    }
                })
            });
            for asked in futures_util::future::join_all(asking).await {
                asked.unwrap();
            }
            counts.push((320.0 / from.elapsed().as_secs_f64()) as u32);
        }
    }
    for (what, _, mut counts) in kinds {
        counts.sort();
        println!("{what}: {} requests a second of {counts:?}", counts[4]);
    }
    bench.end();
}
