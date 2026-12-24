//! A changed `Host` is what goes out and never where a request goes: the
//! server, its name in TLS and the row stay as they were, whoever changed it.
use std::{
    convert::Infallible,
    future::Future,
    net::SocketAddr,
    sync::{Arc, Mutex},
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
use sniper::{config::AppConfig, model::TransactionRecord, proxy::serve_proxy, state::AppState};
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
        let kept = came.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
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
        Self { addr, came }
    }

    /// The name that the certificate has, and the port.
    fn place(&self) -> String {
        format!("localhost:{}", self.addr.port())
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
        let mut stream = TcpStream::connect(self.proxy).await.unwrap();
        let ask = Request::get(format!("{}://{place}/a", over.scheme()));
        let ask = ask.body(Empty::<bytes::Bytes>::new()).unwrap();
        if over == Over::Http {
            let ask = format!(
                "GET http://{place}/a HTTP/1.1\r\nHost: {place}\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(ask.as_bytes()).await.unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();
            return answer[9..12].parse().unwrap();
        }
        let connect = format!("CONNECT {tunnel} HTTP/1.1\r\nHost: {tunnel}\r\n\r\n");
        stream.write_all(connect.as_bytes()).await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }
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

// A client that looks names up itself opens its tunnel to an address and asks
// for the site by name in TLS. Both stay, whatever `Host` becomes.
#[tokio::test]
async fn a_tunnel_to_an_address_keeps_the_name_that_its_client_asked_for() {
    let bench = Bench::start("host-in-a-tunnel").await;
    for over in [Over::Https, Over::Http2] {
        let site = Site::start(over).await;
        let host = "evil.example.com";
        let (tunnel, place) = (site.addr.to_string(), site.place());
        for by in [By::Rule, By::Intercept] {
            let what = format!("{by:?} over {over:?}");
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
        for by in [By::Rule, By::Intercept] {
            let what = format!("{by:?} over {over:?}");
            let status = if let By::Rule = by {
                bench.rules(host_rule(&place, host)).await;
                let status = bench.browse(over, &place).await;
                bench.rules(json!([])).await;
                status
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
