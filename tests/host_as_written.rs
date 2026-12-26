//! A changed `Host` is what goes out and never where a request goes: the
//! server, its name in TLS and the row stay as they were, whoever changed it.
use std::{
    convert::Infallible,
    future::Future,
    net::SocketAddr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::body::Body;
use http::{header::HOST, Request, Response};
use http_body_util::Empty;
use hyper::{body::Incoming, service::service_fn};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
};
use rcgen::generate_simple_self_signed;
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
    ClientConfig, RootCertStore, ServerConfig,
};
use serde_json::{json, Value};
use sniper::{
    config::AppConfig,
    fuzzer::{start_attack, FuzzerAttackOptions, FuzzerAttackType},
    model::{EditableRequest, RequestTargetOverride, TransactionRecord},
    proxy::{send_replay_request, serve_proxy},
    sequence::{run_sequence, SequenceDefinition},
    state::AppState,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use uuid::Uuid;

/// What a request goes over.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Over {
    Http,
    Https,
    Http2,
}

impl Over {
    fn scheme(self) -> &'static str {
        match self {
            Self::Http => "http",
            _ => "https",
        }
    }

    fn version(self) -> &'static str {
        match self {
            Self::Http2 => "HTTP/2",
            _ => "HTTP/1.1",
        }
    }

    /// As the server writes it down.
    fn on_the_wire(self) -> &'static str {
        match self {
            Self::Http2 => "HTTP/2.0",
            _ => "HTTP/1.1",
        }
    }

    fn tls_name(self) -> &'static str {
        match self {
            Self::Http => "no TLS",
            _ => "localhost",
        }
    }

    fn alpn(self) -> Vec<Vec<u8>> {
        match self {
            Self::Http2 => vec![b"h2".to_vec()],
            _ => vec![b"http/1.1".to_vec()],
        }
    }
}

/// A server that writes down each request: its version, the name asked for in
/// TLS and the host it names, both of them where HTTP/2 says two.
struct Site {
    addr: SocketAddr,
    came: Arc<Mutex<Vec<String>>>,
    /// How many connections it still hangs up on at once.
    cuts: Arc<AtomicUsize>,
}

impl Site {
    async fn start(over: Over) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let came = Arc::<Mutex<Vec<String>>>::default();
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
        config.alpn_protocols = over.alpn();
        let tls = TlsAcceptor::from(Arc::new(config));
        let cuts = Arc::<AtomicUsize>::default();
        let (kept, left) = (came.clone(), cuts.clone());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                if left.load(Ordering::SeqCst) > 0 {
                    left.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                let (tls, kept) = (tls.clone(), kept.clone());
                tokio::spawn(async move {
                    if over == Over::Http {
                        return answer(stream, "no TLS".to_string(), kept).await;
                    }
                    let Ok(stream) = tls.accept(stream).await else {
                        return;
                    };
                    let name = stream.get_ref().1.server_name().map(str::to_string);
                    answer(stream, name.unwrap_or("no name".to_string()), kept).await
                });
            }
        });
        Self { addr, came, cuts }
    }

    /// The name that the certificate has, and the port.
    fn place(&self) -> String {
        format!("localhost:{}", self.addr.port())
    }

    fn as_target(&self, over: Over, host: &str) -> RequestTargetOverride {
        RequestTargetOverride {
            scheme: over.scheme().to_string(),
            host: host.to_string(),
            port: self.addr.port().to_string(),
        }
    }

    fn came(&self) -> Vec<String> {
        std::mem::take(&mut self.came.lock().unwrap())
    }
}

async fn answer(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    tls: String,
    came: Arc<Mutex<Vec<String>>>,
) {
    let service = service_fn(move |request: Request<Incoming>| {
        // Over HTTP/1.1 the URL of a request line names one, too: a chain's.
        let authority = request.uri().authority();
        let authority = authority.filter(|_| request.version() == http::Version::HTTP_2);
        let authority = authority.map(|name| name.to_string());
        let host = request.headers().get_all(HOST).iter();
        let host = host.map(|host| host.to_str().unwrap().to_string());
        let named = authority.into_iter().chain(host).collect::<Vec<_>>();
        let line = format!("{:?} | {tls} | {}", request.version(), named.join(" and "));
        came.lock().unwrap().push(line);
        async { Ok::<_, Infallible>(Response::new(Body::from("ok"))) }
    });
    let _ = Builder::new(TokioExecutor::new())
        .serve_connection(TokioIo::new(stream), service)
        .await;
}

struct Bench {
    state: Arc<AppState>,
    proxy: SocketAddr,
    api: String,
    client: reqwest::Client,
}

impl Bench {
    async fn start(name: &str) -> Self {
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
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve_proxy(listener, state.clone()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let app = sniper::api::router(state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let bench = Self {
            state,
            proxy,
            api,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        };
        let trusts = json!({ "upstream_insecure": true });
        bench.post("/api/runtime", trusts).await;
        let requests = json!({
            "id": Uuid::new_v4(), "enabled": true, "scope": "request",
            "host_pattern": "", "path_pattern": "", "method_filter": [],
        });
        let rules = &bench.state.session().await.intercept_rules;
        rules
            .upsert(serde_json::from_value(requests).unwrap())
            .await;
        bench
    }

    async fn post(&self, path: &str, mut body: Value) {
        body["session_id"] = json!(self.state.session().await.id());
        let request = self.client.post(format!("{}{path}", self.api)).json(&body);
        let response = request.send().await.unwrap();
        let status = response.status();
        assert!(
            status.is_success(),
            "{path}: {}",
            response.text().await.unwrap()
        );
    }

    async fn rules(&self, rules: Value) {
        self.post("/api/match-replace", json!({ "rules": rules }))
            .await;
    }

    /// Sends what follows through a chain of that kind, which leads all of it to
    /// `site`, and gives what the chain is asked for.
    async fn goes_through(&self, through: &str, site: &Site) -> Arc<Mutex<Vec<String>>> {
        let (proxy, asked) = match through {
            "http" => chain_to(site.addr).await,
            _ => socks_to(site.addr).await,
        };
        let url = match through {
            "no proxy" => String::new(),
            _ => format!("{through}://{proxy}"),
        };
        let chain = json!({ "upstream_proxy": {
            "enabled": !url.is_empty(), "url": url, "username": "", "password": "",
        }});
        self.post("/api/runtime", chain).await;
        asked
    }

    async fn holds(&self, holds: bool) {
        let holds = json!({ "intercept_enabled": holds, "intercept_scope_only": false });
        self.post("/api/runtime", holds).await;
    }

    /// Asks for a page of `place` through the proxy, as a browser does, and
    /// gives the status that came.
    async fn browse(&self, over: Over, place: &str) -> u16 {
        self.browse_in(over, place, place).await
    }

    /// The same in a tunnel that goes to `tunnel`.
    async fn browse_in(&self, over: Over, tunnel: &str, place: &str) -> u16 {
        self.ask_in(over, tunnel, place, &[("Connection", "close")])
            .await
    }

    /// The same with `headers`, which HTTP/2 does not have.
    async fn ask_in(
        &self,
        over: Over,
        tunnel: &str,
        place: &str,
        headers: &[(&'static str, &'static str)],
    ) -> u16 {
        async fn head_of(stream: &mut TcpStream) -> String {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
            String::from_utf8(head).unwrap()
        }
        let mut stream = TcpStream::connect(self.proxy).await.unwrap();
        let ask = Request::get(format!("{}://{place}/a", over.scheme()));
        let ask = ask.body(Empty::<bytes::Bytes>::new()).unwrap();
        if over == Over::Http {
            let lines = headers
                .iter()
                .map(|(name, value)| format!("{name}: {value}\r\n"));
            let lines: String = lines.collect();
            let ask = format!("GET http://{place}/a HTTP/1.1\r\nHost: {place}\r\n{lines}\r\n");
            stream.write_all(ask.as_bytes()).await.unwrap();
            return head_of(&mut stream).await[9..12].parse().unwrap();
        }
        let connect = format!("CONNECT {tunnel} HTTP/1.1\r\nHost: {tunnel}\r\n\r\n");
        stream.write_all(connect.as_bytes()).await.unwrap();
        head_of(&mut stream).await;
        let mut roots = RootCertStore::empty();
        let root = self.state.certificates.root_der_bytes().to_vec();
        roots.add(CertificateDer::from(root)).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = over.alpn();
        let name = place.rsplit_once(':').unwrap().0.to_string();
        let stream = TlsConnector::from(Arc::new(config))
            .connect(ServerName::try_from(name).unwrap(), stream)
            .await
            .unwrap();
        let stream = TokioIo::new(stream);
        let answer = if over == Over::Http2 {
            let (mut sender, connection) =
                hyper::client::conn::http2::handshake(TokioExecutor::new(), stream)
                    .await
                    .unwrap();
            tokio::spawn(connection);
            sender.send_request(ask).await.unwrap()
        } else {
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(stream).await.unwrap();
            tokio::spawn(connection);
            let (mut parts, body) = ask.into_parts();
            parts.uri = "/a".parse().unwrap();
            parts.headers.insert(HOST, place.parse().unwrap());
            for (name, value) in headers {
                parts.headers.insert(*name, value.parse().unwrap());
            }
            let ask = Request::from_parts(parts, body);
            sender.send_request(ask).await.unwrap()
        };
        answer.status().as_u16()
    }

    /// What `page` gives with its request held in Intercept, and its `Host`
    /// changed as the window does: it reads the place of a request from there.
    async fn edit_host_of(&self, page: impl Future<Output = u16>, host: &str) -> u16 {
        self.holds(true).await;
        let edit = async {
            let session = self.state.session().await;
            while session.intercepts.held().await == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let id = session.intercepts.list().await[0].id;
            let mut request = session.intercepts.get(id).await.unwrap().request;
            for header in &mut request.headers {
                if header.name.eq_ignore_ascii_case("host") {
                    header.value = host.to_string();
                }
            }
            request.host = host.to_string();
            let edit = json!({ "request": request, "edited": true });
            self.post(&format!("/api/intercepts/{id}/forward"), edit)
                .await;
        };
        let both = async { tokio::join!(page, edit) };
        let both = tokio::time::timeout(Duration::from_secs(30), both).await;
        let (status, ()) = both.expect("the request was not held, or not answered");
        self.holds(false).await;
        status
    }

    /// The row of the last request, and no other.
    async fn row(&self) -> TransactionRecord {
        let store = &self.state.session().await.store;
        let row = loop {
            let rows = store.snapshot(None).await;
            if let Some(row) = rows.into_iter().find(|row| row.method != "CONNECT") {
                break row;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        store.delete_all().await.unwrap();
        row
    }
}

/// `/a` of whoever `host` is, as an editor keeps it.
fn get(over: Over, host: &str) -> EditableRequest {
    serde_json::from_value(json!({
        "scheme": over.scheme(), "host": host, "method": "GET", "path": "/a",
        "headers": [{ "name": "Host", "value": host }],
        "body": "", "body_encoding": "utf8", "preview_truncated": false,
    }))
    .unwrap()
}

/// A Replace rule for header values, as the editor makes one.
fn host_rule(place: &str, host: &str) -> Value {
    json!([{
        "id": Uuid::new_v4(), "enabled": true, "description": "Host",
        "scope": "request", "target": "header_value", "search": place,
        "replace": host, "regex": false, "case_sensitive": true,
    }])
}

fn host_of(row: &TransactionRecord) -> &str {
    let mut headers = row.request.headers.iter();
    let host = headers.find(|header| header.name.eq_ignore_ascii_case("host"));
    &host.expect("the row has the Host").value
}

#[derive(Clone, Copy, Debug)]
enum By {
    Rule,
    Intercept,
    Replay,
    /// Replay, when nobody chose the version.
    ReplayAsItComes,
    Fuzzer,
    Sequence,
}

/// Every way to change `Host` of a request to `localhost`, over each protocol.
async fn host_changed_by(ways: &[By]) {
    let bench = Bench::start("host-as-written").await;
    for over in [Over::Http, Over::Https, Over::Http2] {
        let site = Site::start(over).await;
        // Another server listens at the first name, and must hear nothing. The
        // others lead nowhere.
        let decoy = Site::start(over).await;
        let place = site.place();
        let names = [
            decoy.addr.to_string(),
            "evil.example.com".to_string(),
            "Evil.example.com:8443".to_string(),
        ];
        for host in &names {
            for by in ways {
                let what = format!("{by:?} over {over:?}, Host: {host}");
                let version = Some(over.version().to_string());
                let target = Some(site.as_target(over, "localhost"));
                let send = |version| {
                    let request = get(over, host);
                    send_replay_request(bench.state.clone(), request, target.clone(), None, version)
                };
                match by {
                    By::Rule => {
                        bench.rules(host_rule(&place, host)).await;
                        assert_eq!(bench.browse(over, &place).await, 200, "{what}");
                        bench.rules(json!([])).await;
                    }
                    By::Intercept => {
                        let page = bench.browse(over, &place);
                        let status = bench.edit_host_of(page, host).await;
                        assert_eq!(status, 200, "{what}");
                    }
                    By::Replay => {
                        let sent = send(version).await;
                        sent.unwrap_or_else(|error| panic!("{what}: {error:#}"));
                    }
                    By::ReplayAsItComes => {
                        let sent = send(None).await;
                        sent.unwrap_or_else(|error| panic!("{what}: {error:#}"));
                    }
                    By::Fuzzer => {
                        let mut template = get(over, host);
                        template.path = "/$payload$".to_string();
                        let session = bench.state.session().await;
                        let options = FuzzerAttackOptions {
                            attack_type: FuzzerAttackType::Sniper,
                            url_encode: false,
                            concurrency: 1,
                            delay: None,
                            stop_match: None,
                            by_agent: false,
                            unspaced: Vec::new(),
                        };
                        let attack = start_attack(
                            bench.state.clone(),
                            session.clone(),
                            template,
                            vec!["a".to_string()],
                            None,
                            version,
                            target.clone(),
                            options,
                        );
                        let mut attack = attack.await.unwrap();
                        while attack.running {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                            attack = session.fuzzer.get(attack.id).await.unwrap();
                        }
                        assert_eq!(attack.results[0].note, None, "{what}");
                    }
                    By::Sequence => {
                        let definition: SequenceDefinition = serde_json::from_value(json!({
                            "id": Uuid::new_v4(), "name": "Host",
                            "steps": [{
                                "id": Uuid::new_v4(), "label": "", "request": get(over, host),
                                "http_version": version, "target": target, "extractions": [],
                            }],
                        }))
                        .unwrap();
                        let session = bench.state.session().await;
                        let run =
                            run_sequence(bench.state.clone(), session, definition, None, None)
                                .await
                                .unwrap();
                        assert_eq!(run.step_results[0].error, None, "{what}");
                    }
                }
                let (version, tls) = (over.on_the_wire(), over.tls_name());
                assert_eq!(decoy.came(), [""; 0], "{what}");
                assert_eq!(
                    site.came(),
                    [format!("{version} | {tls} | {host}")],
                    "{what}"
                );
                let row = bench.row().await;
                assert_eq!(
                    (row.status, row.host.as_str()),
                    (Some(200), &*place),
                    "{what}"
                );
                assert_eq!(host_of(&row), host, "{what}");
                assert!(!row.notes.join(" ").contains(":authority"), "{what}");
            }
        }
    }
}

#[tokio::test]
async fn a_rule_that_changes_host_does_not_move_the_request() {
    host_changed_by(&[By::Rule]).await;
}

#[tokio::test]
async fn an_edit_in_intercept_that_changes_host_does_not_move_the_request() {
    host_changed_by(&[By::Intercept]).await;
}

#[tokio::test]
async fn a_send_to_a_target_asks_it_by_its_own_name_whatever_host_says() {
    let ways = [By::Replay, By::ReplayAsItComes, By::Fuzzer, By::Sequence];
    host_changed_by(&ways).await;
}

// A client that looks names up itself opens its tunnel to an address and asks
// for the site by name in TLS. Both stay, whatever `Host` becomes: through a
// chain as without one, and in the second try with the platform's TLS.
#[tokio::test]
async fn a_tunnel_to_an_address_keeps_the_name_that_its_client_asked_for() {
    let bench = Bench::start("host-in-a-tunnel").await;
    for over in [Over::Https, Over::Http2] {
        let site = Site::start(over).await;
        let host = "evil.example.com";
        let (tunnel, place) = (site.addr.to_string(), site.place());
        for through in ["no proxy", "http", "socks5"] {
            let asked = bench.goes_through(through, &site).await;
            for by in [By::Rule, By::Intercept] {
                let what = format!("{by:?} over {over:?} through {through}");
                let status = if let By::Rule = by {
                    bench.rules(host_rule(&place, host)).await;
                    let status = bench.browse_in(over, &tunnel, &place).await;
                    bench.rules(json!([])).await;
                    status
                } else {
                    let page = bench.browse_in(over, &tunnel, &place);
                    bench.edit_host_of(page, host).await
                };
                assert_eq!(status, 200, "{what}");
                let came = format!("{} | localhost | {host}", over.on_the_wire());
                assert_eq!(site.came(), [came], "{what}");
                let row = bench.row().await;
                assert_eq!((&*row.host, host_of(&row)), (&*tunnel, host), "{what}");
            }
            let wanted = match through {
                "no proxy" => vec![],
                "http" => vec![format!("CONNECT {tunnel} HTTP/1.1")],
                _ => vec![tunnel.clone()],
            };
            let mut asked = std::mem::take(&mut *asked.lock().unwrap());
            asked.dedup();
            assert_eq!(asked, wanted, "{over:?} through {through}");
            if over == Over::Http2 {
                continue;
            }
            // Its first handshake fails, as with a server that has old TLS only.
            let old = Site::start(over).await;
            old.cuts.store(1, Ordering::SeqCst);
            let asked = bench.goes_through(through, &old).await;
            let (tunnel, place) = (old.addr.to_string(), old.place());
            let status = bench.browse_in(over, &tunnel, &place).await;
            let row = bench.row().await;
            assert_eq!(status, 200, "{through}: {:?}", row.notes);
            assert_eq!(old.cuts.load(Ordering::SeqCst), 0, "{through}");
            let came = format!("HTTP/1.1 | localhost | {place}");
            assert_eq!(old.came(), [came], "{through}");
            let tunnels = if through == "no proxy" { 0 } else { 2 };
            assert_eq!(asked.lock().unwrap().len(), tunnels, "{through}");
        }
        bench.goes_through("no proxy", &site).await;
    }
}

/// An HTTP proxy as upstream, which leads every tunnel and every request to
/// `site` and tells the first line and the `Host` it was asked with.
async fn chain_to(site: SocketAddr) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let asked = Arc::<Mutex<Vec<String>>>::default();
    let kept = asked.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let kept = kept.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(socket.read_u8().await.unwrap());
                }
                let mut site = TcpStream::connect(site).await.unwrap();
                let text = String::from_utf8(head).unwrap();
                let mut lines = text.lines();
                let line = lines.next().unwrap().to_string();
                if line.starts_with("CONNECT ") {
                    socket.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
                    kept.lock().unwrap().push(line);
                } else {
                    let host = lines.find(|line| line.to_lowercase().starts_with("host: "));
                    let host = host.unwrap_or("no host: none").split_once(": ").unwrap().1;
                    kept.lock().unwrap().push(format!("{line} | {host}"));
                    site.write_all(text.as_bytes()).await.unwrap();
                }
                let _ = tokio::io::copy_bidirectional(&mut socket, &mut site).await;
            });
        }
    });
    (address, asked)
}

// An address as the target asks the server behind a CDN for a site, which it
// finds by the name in TLS. A rule that changes `Host` does not change that name.
#[tokio::test]
async fn a_target_that_is_an_address_is_asked_for_the_site_in_host() {
    let bench = Bench::start("host-at-an-address").await;
    let site_name = "shop.example.com";
    for over in [Over::Https, Over::Http2] {
        let site = Site::start(over).await;
        for host in [site_name, "evil.example.com"] {
            bench.rules(host_rule(site_name, host)).await;
            let request = get(over, site_name);
            let target = Some(site.as_target(over, "127.0.0.1"));
            let version = Some(over.version().to_string());
            let sent = send_replay_request(bench.state.clone(), request, target, None, version);
            let row = sent.await.unwrap();
            let came = format!("{} | {site_name} | {host}", over.on_the_wire());
            assert_eq!(site.came(), [came], "{over:?}");
            assert_eq!((&*row.host, host_of(&row)), (&*site.addr.to_string(), host));
        }
    }
}

// A WebSocket tab of Replay does as an HTTP tab does. It opens its tunnel by
// itself, so an upstream proxy is asked for the address and no name.
#[tokio::test]
async fn a_websocket_tab_with_an_address_asks_for_the_site_in_host() {
    let bench = Bench::start("host-of-a-websocket-tab").await;
    let site = Site::start(Over::Https).await;
    let (at, port) = (site.addr.to_string(), site.addr.port());
    let (chain, asked) = chain_to(site.addr).await;
    let chain = json!({ "upstream_proxy": {
        "enabled": true, "url": format!("http://{chain}"), "username": "", "password": "",
    }});
    for chained in [false, true] {
        if chained {
            bench.post("/api/runtime", chain.clone()).await;
        }
        for (target, host, tls) in [
            ("127.0.0.1", "shop.example.com", "shop.example.com"),
            ("127.0.0.1", "shop.example.com:8443", "shop.example.com"),
            ("127.0.0.1", &at, "no name"),
            // TLS has no such name, and a server may still be asked with it.
            ("127.0.0.1", "'.example.com", "no name"),
            ("localhost", "shop.example.com", "localhost"),
        ] {
            let tab = json!({
                "id": Uuid::new_v4(), "scheme": "wss", "host": target, "port": port,
                "path": "/live", "headers": [{ "name": "Host", "value": host }],
            });
            bench.post("/api/replay/ws-connect", tab).await;
            let came = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    let came = site.came();
                    if !came.is_empty() {
                        break came;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            });
            let came = came.await.expect("the server is asked");
            assert_eq!(came, [format!("HTTP/1.1 | {tls} | {host}")], "{target}");
            let tunnels = std::mem::take(&mut *asked.lock().unwrap());
            let tunnel = format!("CONNECT {target}:{port} HTTP/1.1");
            assert_eq!(tunnels, vec![tunnel; usize::from(chained)], "{target}");
        }
    }
}

// The proxy on the way is asked for the server, by a tunnel or in the request
// line, and `Host` says the new name.
#[tokio::test]
async fn an_upstream_proxy_is_asked_for_the_server_and_not_for_the_new_host() {
    let bench = Bench::start("host-in-a-chain").await;
    let host = "evil.example.com";
    for over in [Over::Http, Over::Https, Over::Http2] {
        let site = Site::start(over).await;
        let place = site.place();
        let (chain, asked) = chain_to(site.addr).await;
        let chain = json!({ "upstream_proxy": {
            "enabled": true, "url": format!("http://{chain}"), "username": "", "password": "",
        }});
        bench.post("/api/runtime", chain).await;
        let wanted = match over {
            Over::Http => format!("GET http://{place}/a HTTP/1.1 | {host}"),
            _ => format!("CONNECT {place} HTTP/1.1"),
        };
        for by in [By::Rule, By::Intercept, By::Replay] {
            let what = format!("{by:?} over {over:?}");
            let status = if let By::Rule = by {
                bench.rules(host_rule(&place, host)).await;
                let status = bench.browse(over, &place).await;
                bench.rules(json!([])).await;
                status
            } else if let By::Replay = by {
                let target = Some(site.as_target(over, "localhost"));
                let version = Some(over.version().to_string());
                let state = bench.state.clone();
                let sent = send_replay_request(state, get(over, host), target, None, version);
                sent.await.unwrap().status.unwrap()
            } else {
                bench.edit_host_of(bench.browse(over, &place), host).await
            };
            assert_eq!(status, 200, "{what}");
            assert_eq!(*asked.lock().unwrap(), [wanted.clone()], "{what}");
            asked.lock().unwrap().clear();
            let tls = over.tls_name();
            let came = format!("{} | {tls} | {host}", over.on_the_wire());
            assert_eq!(site.came(), [came], "{what}");
            assert_eq!(bench.row().await.host, place, "{what}");
        }
        // An address as the target: the tunnel is to it, and TLS in it asks for
        // the site in `Host`.
        let target = Some(site.as_target(over, "127.0.0.1"));
        let version = Some(over.version().to_string());
        let sent = send_replay_request(bench.state.clone(), get(over, host), target, None, version);
        assert_eq!(sent.await.unwrap().host, site.addr.to_string());
        let (line, tls) = match over {
            Over::Http => (
                format!("GET http://{}/a HTTP/1.1 | {host}", site.addr),
                "no TLS",
            ),
            _ => (format!("CONNECT {} HTTP/1.1", site.addr), host),
        };
        assert_eq!(*asked.lock().unwrap(), [line], "{over:?}");
        let came = format!("{} | {tls} | {host}", over.on_the_wire());
        assert_eq!(site.came(), [came], "{over:?}");
    }
}

// A server that has only what the system's TLS still offers gets a second try,
// which goes where the first one went.
#[tokio::test]
async fn the_second_try_of_a_handshake_keeps_the_server_and_the_host() {
    let bench = Bench::start("host-in-a-second-try").await;
    let host = "evil.example.com";
    // An address is asked for the site in `Host`, in the second try too.
    for (target, tls) in [
        (Some("localhost"), "localhost"),
        (None, "localhost"),
        (Some("127.0.0.1"), host),
    ] {
        let site = Site::start(Over::Https).await;
        site.cuts.store(1, Ordering::SeqCst);
        let mut request = get(Over::Https, host);
        if target.is_none() {
            request.host = site.place();
        }
        let to = target.map(|target| site.as_target(Over::Https, target));
        let sent = send_replay_request(bench.state.clone(), request, to, None, None);
        let sent = sent.await;
        let row = sent.unwrap_or_else(|error| panic!("{target:?}: {error:#}"));
        assert_eq!(row.status, Some(200), "{target:?}");
        assert_eq!(site.cuts.load(Ordering::SeqCst), 0);
        let came = format!("HTTP/1.1 | {tls} | {host}");
        assert_eq!(site.came(), [came], "{target:?}");
    }
}

// A WebSocket is dialed on a path of its own.
#[tokio::test]
async fn an_upgrade_whose_host_was_changed_goes_to_its_server() {
    let bench = Bench::start("host-of-an-upgrade").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let place = format!("localhost:{}", listener.local_addr().unwrap().port());
    let heads = Arc::<Mutex<Vec<String>>>::default();
    let kept = heads.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(socket.read_u8().await.unwrap());
            }
            kept.lock().unwrap().push(String::from_utf8(head).unwrap());
            let no = b"HTTP/1.1 403 No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            socket.write_all(no).await.unwrap();
        }
    });
    let host = "evil.example.com";
    let page = || async {
        let mut stream = TcpStream::connect(bench.proxy).await.unwrap();
        let ask = format!(
            "GET http://{place}/live HTTP/1.1\r\nHost: {place}\r\nConnection: Upgrade\r\n\
             Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        );
        stream.write_all(ask.as_bytes()).await.unwrap();
        let mut answer = vec![0; 12];
        stream.read_exact(&mut answer).await.unwrap();
        String::from_utf8_lossy(&answer[9..]).parse().unwrap()
    };
    for by in [By::Rule, By::Intercept] {
        let status = if let By::Rule = by {
            bench.rules(host_rule(&place, host)).await;
            let status = page().await;
            bench.rules(json!([])).await;
            status
        } else {
            bench.edit_host_of(page(), host).await
        };
        assert_eq!(status, 403, "{by:?}");
        let head = std::mem::take(&mut *heads.lock().unwrap()).concat();
        let named = format!("\r\nhost: {host}\r\n");
        assert!(head.to_lowercase().contains(&named), "{by:?}: {head}");
        let row = bench.row().await;
        assert_eq!((&*row.host, host_of(&row)), (&*place, host), "{by:?}");
    }
}

// A session that blocks what is outside its Scope looks at the server, and at a
// name only where that is under Out of scope.
#[tokio::test]
async fn a_changed_host_is_refused_only_when_it_is_out_of_scope() {
    let bench = Bench::start("host-and-scope").await;
    let site = Site::start(Over::Http).await;
    let place = site.place();
    let scope = json!({
        "scope_patterns": ["localhost"], "excluded_scope_patterns": ["out.example.com"],
        "block_out_of_scope": true,
    });
    bench.post("/api/runtime", scope).await;
    for (host, status) in [("evil.example.com", 200), ("out.example.com", 403)] {
        bench.rules(host_rule(&place, host)).await;
        assert_eq!(bench.browse(Over::Http, &place).await, status, "{host}");
        bench.rules(json!([])).await;
        let edit = bench.edit_host_of(bench.browse(Over::Http, &place), host);
        assert_eq!(edit.await, status, "{host}");
        assert_eq!(
            site.came().len(),
            if status == 200 { 2 } else { 0 },
            "{host}"
        );
    }
}

/// A SOCKS proxy as upstream, which leads every connection to `site` and tells
/// the server it was asked for.
async fn socks_to(site: SocketAddr) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let asked = Arc::<Mutex<Vec<String>>>::default();
    let kept = asked.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let kept = kept.clone();
            tokio::spawn(async move {
                let mut hello = [0; 2];
                socket.read_exact(&mut hello).await.unwrap();
                let mut methods = vec![0; hello[1] as usize];
                socket.read_exact(&mut methods).await.unwrap();
                socket.write_all(&[5, 0]).await.unwrap();
                let mut head = [0; 4];
                socket.read_exact(&mut head).await.unwrap();
                let host = if head[3] == 1 {
                    let mut address = [0; 4];
                    socket.read_exact(&mut address).await.unwrap();
                    std::net::Ipv4Addr::from(address).to_string()
                } else {
                    let mut name = vec![0; socket.read_u8().await.unwrap() as usize];
                    socket.read_exact(&mut name).await.unwrap();
                    String::from_utf8(name).unwrap()
                };
                let port = socket.read_u16().await.unwrap();
                kept.lock().unwrap().push(format!("{host}:{port}"));
                let ok = [5, 0, 0, 1, 0, 0, 0, 0, 0, 0];
                socket.write_all(&ok).await.unwrap();
                let mut site = TcpStream::connect(site).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut socket, &mut site).await;
            });
        }
    });
    (address, asked)
}

const AN_UPGRADE: &[(&str, &str)] = &[
    ("Connection", "Upgrade"),
    ("Upgrade", "websocket"),
    ("Sec-WebSocket-Version", "13"),
    ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
];

// Connect elsewhere changes the connection alone. The name in TLS, `Host` and
// the row stay those of the host that was asked for, and a note says the server.
#[tokio::test]
async fn a_host_that_is_led_elsewhere_is_asked_there_by_its_own_name() {
    let bench = Bench::start("led-elsewhere").await;
    let name = "shop.example.com";
    for over in [Over::Http, Over::Https, Over::Http2] {
        let (site, decoy) = (Site::start(over).await, Site::start(over).await);
        let same_port = format!("{name}:{}", site.addr.port());
        let other_port = format!("{name}:8443");
        for through in ["no proxy", "http", "socks5"] {
            let asked = bench.goes_through(through, &site).await;
            for (place, server, reached) in [
                (&same_port, "localhost".to_string(), site.place()),
                (&same_port, "127.0.0.1".to_string(), site.addr.to_string()),
                (&other_port, site.place(), site.place()),
                (&other_port, site.addr.to_string(), site.addr.to_string()),
            ] {
                // The first that fits is taken.
                let elsewhere = json!({ "connect_elsewhere": [
                    { "host": name, "server": server },
                    { "host": "*.example.com", "server": decoy.addr.to_string() },
                ]});
                bench.post("/api/runtime", elsewhere).await;
                for by in ["browser", "WebSocket", "Replay", "Replay with a target"] {
                    if (by, over) == ("WebSocket", Over::Http2) {
                        continue;
                    }
                    let what = format!("{by} over {over:?} through {through}, {place} -> {server}");
                    let status = match by {
                        "browser" => bench.browse(over, place).await,
                        "WebSocket" => bench.ask_in(over, place, place, AN_UPGRADE).await,
                        _ => {
                            let (host, port) = place.split_once(':').unwrap();
                            let target = (by != "Replay").then(|| RequestTargetOverride {
                                scheme: over.scheme().to_string(),
                                host: host.to_string(),
                                port: port.to_string(),
                            });
                            let version = Some(over.version().to_string());
                            let (state, request) = (bench.state.clone(), get(over, place));
                            let sent = send_replay_request(state, request, target, None, version);
                            let sent = sent.await;
                            let row = sent.unwrap_or_else(|error| panic!("{what}: {error:#}"));
                            row.status.unwrap()
                        }
                    };
                    let row = bench.row().await;
                    let notes = row.notes.join(" | ");
                    assert_eq!(status, 200, "{what}: {notes}");
                    assert_eq!(decoy.came(), [""; 0], "{what}");
                    let tls = if over == Over::Http { "no TLS" } else { name };
                    let came = format!("{} | {tls} | {place}", over.on_the_wire());
                    assert_eq!(site.came(), [came], "{what}");
                    assert_eq!((&row.host, host_of(&row)), (place, &**place), "{what}");
                    let note = format!("Connected to {reached}");
                    assert!(row.notes.contains(&note), "{what}: {notes}");
                }
                // The proxy is asked for the new server, and for nothing else.
                let wanted = match through {
                    "no proxy" => vec![],
                    "http" => vec![format!("CONNECT {reached} HTTP/1.1")],
                    _ => vec![reached],
                };
                let mut asked = std::mem::take(&mut *asked.lock().unwrap());
                asked.dedup();
                assert_eq!(asked, wanted, "{over:?} through {through}, {place}");
            }
        }
        // A restart keeps it.
        let session = bench.state.session().await;
        session.persist().await.unwrap();
        let loaded = bench.state.sessions.load_context(session.id()).unwrap();
        let [now, loaded] = [&session, &loaded].map(|it| it.runtime.snapshot());
        let (now, loaded) = (now.await.connect_elsewhere, loaded.await.connect_elsewhere);
        assert_eq!((now.len(), now), (2, loaded));
        let none = json!({ "connect_elsewhere": [] });
        bench.post("/api/runtime", none).await;
    }
}

// Its row said only that the connection failed, under the host that was asked
// for. The row of a page there names the server.
#[tokio::test]
async fn a_websocket_that_fails_elsewhere_names_that_server() {
    let bench = Bench::start("led-elsewhere-cut").await;
    let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr();
    let nobody = nobody.unwrap();
    for over in [Over::Http, Over::Https] {
        let site = Site::start(over).await;
        site.cuts.store(1, Ordering::SeqCst);
        for (server, connected) in [(site.addr, true), (nobody, false)] {
            let elsewhere = json!({ "connect_elsewhere": [
                { "host": "shop.example.com", "server": server.to_string() },
            ]});
            bench.post("/api/runtime", elsewhere).await;
            let place = "shop.example.com:8443";
            let status = bench.ask_in(over, place, place, AN_UPGRADE).await;
            let notes = bench.row().await.notes;
            assert_eq!(status, 502, "{over:?}: {notes:?}");
            let note = format!("Connected to {server}");
            assert_eq!(notes.contains(&note), connected, "{over:?}: {notes:?}");
        }
    }
}

// A WebSocket tab and Recon have no row in HTTP, so each says it with its own.
#[tokio::test]
async fn a_websocket_tab_and_recon_say_the_server_they_were_led_to() {
    let bench = Bench::start("led-without-a-row").await;
    let session = bench.state.session().await;
    for (over, scheme) in [(Over::Http, "ws"), (Over::Https, "wss")] {
        let site = Site::start(over).await;
        let note = format!("Connected to {}", site.addr);
        for led in [true, false] {
            let host = if led { "shop.example.com" } else { "127.0.0.1" };
            let elsewhere = json!([{ "host": "shop.example.com", "server": "127.0.0.1" }]);
            let elsewhere = json!({ "connect_elsewhere": elsewhere });
            bench.post("/api/runtime", elsewhere).await;
            let id = Uuid::new_v4();
            let tab = json!({ "id": id, "scheme": scheme, "host": host, "port": site.addr.port(), "path": "/" });
            bench.post("/api/replay/ws-connect", tab).await;
            let tab = until(async || {
                let tab = bench.state.ws_replay.snapshot(id).await.unwrap();
                tab.error.is_some().then_some(tab)
            });
            let said = tab.await.notes.contains(&note);
            assert_eq!(said, led, "a tab over {scheme}");

            // Recon trusts no certificate of its own making.
            if over == Over::Http {
                let target = format!("http://{host}:{}/", site.addr.port());
                let job = json!({ "target_url": target, "sources": ["crawler"] });
                bench.post("/api/recon/jobs", job).await;
                let job = until(async || {
                    let job = session.recon.snapshot().jobs.pop().unwrap();
                    job.finished_at.is_some().then_some(job)
                });
                let said = job.await.sources[0].warnings.clone();
                let times = said.iter().filter(|warning| **warning == note).count();
                assert_eq!(times, usize::from(led), "{said:?}");
            }
        }
    }
}

async fn until<T>(ready: impl AsyncFn() -> Option<T>) -> T {
    let found = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(found) = ready().await {
                break found;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    found.await.expect("it comes to an end")
}
