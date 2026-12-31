//! What a proxied exchange keeps of the way it would go without a proxy, and
//! what is said when it cannot.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use rustls::{
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
    server::WebPkiClientVerifier,
    RootCertStore, ServerConfig,
};
use sniper::{
    config::AppConfig,
    model::{TransactionRecord, WebSocketSessionRecord},
    proxy::serve_proxy,
    runtime::RuntimeSettingsUpdate,
    state::AppState,
    upstream_proxy::UpstreamProxy,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

struct Proxy {
    state: Arc<AppState>,
    address: SocketAddr,
    serving: tokio::task::JoinHandle<()>,
}

impl Proxy {
    async fn start(name: &str) -> Self {
        let config = AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: std::env::temp_dir()
                .join(format!("sniper-test-{name}-{}", uuid::Uuid::new_v4())),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let serving = tokio::spawn({
            let state = state.clone();
            async move { serve_proxy(listener, state).await.unwrap() }
        });
        Self {
            state,
            address,
            serving,
        }
    }

    async fn update(&self, update: RuntimeSettingsUpdate) {
        let session = self.state.session().await;
        session.runtime.update(update).await.unwrap();
    }

    async fn rule(&self, scope: &str, target: &str, search: &str, replace: &str) {
        let rule = serde_json::json!({
            "id": uuid::Uuid::new_v4(), "enabled": true, "description": "",
            "scope": scope, "target": target, "search": search, "replace": replace,
            "regex": false, "case_sensitive": true,
        });
        let session = self.state.session().await;
        let rules = vec![serde_json::from_value(rule).unwrap()];
        session.match_replace.replace_all(rules).await;
    }

    /// The row of a request, once it is as `finished` wants it.
    async fn row(
        &self,
        path: &str,
        finished: impl Fn(&TransactionRecord) -> bool,
    ) -> TransactionRecord {
        let session = self.state.session().await;
        for _ in 0..1_500 {
            let rows = session.store.snapshot(None).await;
            if let Some(row) = rows.iter().find(|row| row.path == path && finished(row)) {
                // The list goes without what the disk has.
                return session.store.get(row.id).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no such row of {path}");
    }

    /// Sends a request from Replay; the row it gets, answered or not.
    async fn replay(&self, scheme: &str, host: SocketAddr) -> TransactionRecord {
        let request = serde_json::from_value(serde_json::json!({
            "scheme": scheme, "host": host.to_string(), "method": "GET", "path": "/",
            "headers": [{ "name": "host", "value": host.to_string() }], "body": "",
        }))
        .unwrap();
        let sent = sniper::proxy::try_send_replay_request_for_session(
            self.state.clone(),
            self.state.session().await,
            request,
            None,
            None,
            None,
            sniper::proxy::SentFrom::Replay,
            &[],
        );
        match sent.await {
            Ok(record) => record,
            Err(error) => error.record().expect("it was sent").clone(),
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.serving.abort();
        let _ = std::fs::remove_dir_all(&self.state.config.data_dir);
    }
}

/// The head of the next message, up to its blank line; empty at the end.
async fn read_head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read_u8().await {
            Ok(byte) => head.push(byte),
            Err(_) => return String::new(),
        }
    }
    String::from_utf8_lossy(&head).into_owned()
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

/// A site that signs a connection in and not a request, as NTLM does: the
/// second token has to answer the challenge that this same connection got.
async fn signs_connections_in() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut who, mut challenge) = (None, String::from("none"));
                loop {
                    let head = read_head(&mut socket).await;
                    if head.is_empty() {
                        return;
                    }
                    let token =
                        header(&head, "authorization").and_then(|it| it.strip_prefix("NTLM "));
                    let answer = token.and_then(|token| token.split_once('.'));
                    let (mut status, mut asks) = ("401 Unauthorized", "NTLM".to_string());
                    if let Some((name, _)) = answer.filter(|(_, seen)| *seen == challenge) {
                        who = Some(name.to_string());
                    } else if token.is_some() && answer.is_none() {
                        challenge = uuid::Uuid::new_v4().to_string();
                        asks = format!("NTLM {challenge}");
                    }
                    let body = who.clone().unwrap_or_default();
                    if who.is_some() {
                        status = "200 OK";
                    }
                    let answer = format!("HTTP/1.1 {status}\r\nWWW-Authenticate: {asks}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                    if socket.write_all(answer.as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    address
}

/// One connection of a browser to the proxy.
struct Browser {
    stream: TcpStream,
    site: SocketAddr,
    in_tunnel: bool,
}

impl Browser {
    async fn open(proxy: &Proxy, site: SocketAddr, in_tunnel: bool) -> Self {
        let mut stream = TcpStream::connect(proxy.address).await.unwrap();
        if in_tunnel {
            let connect = format!("CONNECT {site} HTTP/1.1\r\nHost: {site}\r\n\r\n");
            stream.write_all(connect.as_bytes()).await.unwrap();
            assert!(read_head(&mut stream).await.contains(" 200 "));
        }
        Self {
            stream,
            site,
            in_tunnel,
        }
    }

    /// Whom the site takes this connection for, and what it asks.
    async fn get(&mut self, token: Option<&str>) -> (String, String) {
        let site = self.site;
        let target = match self.in_tunnel {
            true => "/".to_string(),
            false => format!("http://{site}/"),
        };
        let sign_in = token.map_or(String::new(), |it| format!("Authorization: NTLM {it}\r\n"));
        let request = format!("GET {target} HTTP/1.1\r\nHost: {site}\r\n{sign_in}\r\n");
        self.stream.write_all(request.as_bytes()).await.unwrap();
        let head = read_head(&mut self.stream).await;
        let length = header(&head, "content-length").unwrap().parse().unwrap();
        let mut body = vec![0; length];
        self.stream.read_exact(&mut body).await.unwrap();
        let asks = header(&head, "www-authenticate").unwrap_or_default();
        (String::from_utf8(body).unwrap(), asks.to_string())
    }

    async fn sign_in(&mut self, name: &str) -> String {
        let (_, asks) = self.get(Some("hello")).await;
        let challenge = asks.strip_prefix("NTLM ").unwrap_or("no challenge");
        self.get(Some(&format!("{name}.{challenge}"))).await.0
    }
}

// The proxy put every client's requests on the same connections to a site, so
// one client was served as another that had signed its connection in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_that_a_client_signed_in_is_that_clients_alone() {
    for in_tunnel in [false, true] {
        let proxy = Proxy::start("signed-in-connection").await;
        let site = signs_connections_in().await;
        let mut alice = Browser::open(&proxy, site, in_tunnel).await;
        assert_eq!(alice.get(None).await.0, "", "nobody yet");
        assert_eq!(alice.sign_in("alice").await, "alice");
        let mut bob = Browser::open(&proxy, site, in_tunnel).await;
        assert_eq!(bob.get(None).await.0, "", "tunnel {in_tunnel}: not alice");
        assert_eq!(bob.sign_in("bob").await, "bob");
        for _ in 0..50 {
            assert_eq!(alice.get(None).await.0, "alice", "tunnel {in_tunnel}");
            assert_eq!(bob.get(None).await.0, "bob", "tunnel {in_tunnel}");
        }
    }
}

// curl --ntlm signs in without a request that is refused first, and a page
// opens six connections at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn six_connections_sign_in_at_once() {
    let proxy = Arc::new(Proxy::start("sign-in-at-once").await);
    let site = signs_connections_in().await;
    let mut browsers = tokio::task::JoinSet::new();
    for number in 0..6 {
        let proxy = proxy.clone();
        browsers.spawn(async move {
            let name = format!("user{number}");
            let mut browser = Browser::open(&proxy, site, false).await;
            assert_eq!(browser.sign_in(&name).await, name);
            for _ in 0..20 {
                assert_eq!(browser.get(None).await.0, name);
            }
        });
    }
    while let Some(ended) = browsers.join_next().await {
        ended.unwrap();
    }
}

// The platform's TLS still speaks 1.0 and 1.1, and was not asked to.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_server_with_tls_1_0_alone_is_not_refused() {
    let proxy = Proxy::start("old-tls").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = listener.local_addr().unwrap();
    let (told, mut heard) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let _ = socket.read(&mut [0; 4096]).await;
            // A ServerHello of TLS 1.0 with TLS_RSA_WITH_AES_128_CBC_SHA.
            let mut hello = vec![22, 3, 1, 0, 42, 2, 0, 0, 38, 3, 1];
            hello.extend([7; 32]);
            hello.extend([0, 0, 0x2f, 0]);
            let _ = socket.write_all(&hello).await;
            let mut answer = [0; 7];
            let read = socket.read(&mut answer);
            // A client that takes this waits for the certificate.
            let waits = tokio::time::timeout(Duration::from_millis(500), read).await;
            let _ = told.send(waits.is_err());
        }
    });
    let row = proxy.replay("https", site).await;
    assert_eq!(row.status, Some(502));
    let mut waited = Vec::new();
    while let Ok(waits) = heard.try_recv() {
        waited.push(waits);
    }
    assert_eq!(waited, [false, true], "rustls, then the platform's TLS");
}

fn tls_that_wants_a_client_certificate() -> ServerConfig {
    let certificate = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(certificate.cert.der().clone()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let wants = WebPkiClientVerifier::builder_with_provider(roots.into(), provider.clone());
    let key = PrivatePkcs8KeyDer::from(certificate.key_pair.serialize_der());
    ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(wants.build().unwrap())
        .with_single_cert(
            vec![certificate.cert.der().clone()],
            PrivateKeyDer::from(key),
        )
        .unwrap()
}

// "handshake failure" says nothing to somebody whose browser gets in with the
// certificate that is installed there.
#[tokio::test]
async fn a_server_that_wants_a_client_certificate_is_said_to() {
    let proxy = Proxy::start("client-certificate").await;
    proxy
        .update(RuntimeSettingsUpdate {
            upstream_insecure: Some(true),
            ..Default::default()
        })
        .await;
    // One that says so once TLS is up, as TLS 1.3 does.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let after = listener.local_addr().unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls_that_wants_a_client_certificate()));
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            // Windows forgets what came before a reset, which is what a close
            // with something unread is.
            if let Err((_, mut socket)) = acceptor.accept(socket).into_fallible().await {
                let _ = socket.shutdown().await;
                let _ = tokio::io::copy(&mut socket, &mut tokio::io::sink()).await;
            }
        }
    });
    let mut sites = vec![(after, "The server wants a client certificate")];
    // Those that end the handshake: bad_certificate, and handshake_failure,
    // which can have another reason.
    for (alert, says) in [
        (42, "The server wants a client certificate"),
        (40, "The server may want a client certificate"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        sites.push((listener.local_addr().unwrap(), says));
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let _ = socket.read(&mut [0; 4096]).await;
                let _ = socket.write_all(&[21, 3, 3, 0, 2, 2, alert]).await;
                let _ = socket.shutdown().await;
            }
        });
    }
    for (site, says) in sites {
        let row = proxy.replay("https", site).await;
        assert_eq!(row.status, Some(502));
        let told = row.notes.iter().any(|note| note.contains(says));
        assert!(told, "{says}: {:?}", row.notes);
    }
}

// The first try's "handshake failure" stood there, though the second one got
// further: the server had the request and hung up on it.
#[tokio::test]
async fn an_old_server_is_shown_with_the_error_of_the_try_that_got_further() {
    let certificate = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let key = PrivatePkcs8KeyDer::from(certificate.key_pair.serialize_der());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate.cert.der().clone()],
            PrivateKeyDer::from(key),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut first, _)) = listener.accept().await {
            // Stands for ciphers that only the platform's TLS has.
            let _ = first.read(&mut [0; 4096]).await;
            let _ = first.write_all(&[21, 3, 3, 0, 2, 2, 40]).await;
            drop(first);
            let (second, _) = listener.accept().await.unwrap();
            if let Ok(mut second) = acceptor.accept(second).await {
                let _ = second.read(&mut [0; 4096]).await;
            }
        }
    });
    let proxy = Proxy::start("old-ciphers").await;
    for insecure in [true, false] {
        let update = RuntimeSettingsUpdate {
            upstream_insecure: Some(insecure),
            ..Default::default()
        };
        proxy.update(update).await;
        let mut browser = Browser::open(&proxy, site, false).await;
        let request = format!("GET https://{site}/{insecure} HTTP/1.1\r\nHost: {site}\r\n\r\n");
        browser.stream.write_all(request.as_bytes()).await.unwrap();
        let path = format!("/{insecure}");
        let proxied = proxy.row(&path, |row| row.status.is_some()).await;
        for row in [proxied, proxy.replay("https", site).await] {
            let notes = format!("{:?}", row.notes);
            assert!(notes.contains("Upstream request failed"), "{notes}");
            assert!(!notes.contains("HandshakeFailure"), "{notes}");
            // The request arrived, so no certificate is asked for.
            let hinted = notes.contains("client certificate");
            assert_eq!(hinted, !insecure, "{notes}");
        }
    }
}

// The second try has the platform's words. Those of macOS are one sentence for
// every certificate, and "bad protocol version" where a server has TLS 1.3 alone.
#[tokio::test]
async fn a_certificate_that_is_refused_is_said_to_be_with_why() {
    let proxy = Proxy::start("refused-certificate").await;
    let update = RuntimeSettingsUpdate {
        upstream_insecure: Some(false),
        ..Default::default()
    };
    proxy.update(update).await;
    for (ended, why) in [
        (2000, "The server's certificate has expired."),
        (
            4000,
            "No authority that Sniper knows signed the server's certificate.",
        ),
    ] {
        let mut params = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        params.not_before = rcgen::date_time_ymd(1999, 1, 1);
        params.not_after = rcgen::date_time_ymd(ended, 1, 1);
        let key = rcgen::KeyPair::generate().unwrap();
        let certificate = params.self_signed(&key).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.der().clone()],
                PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der())),
            )
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let _ = acceptor.accept(stream).await;
            }
        });
        let mut browser = Browser::open(&proxy, site, false).await;
        let request = format!("GET https://{site}/{ended} HTTP/1.1\r\nHost: {site}\r\n\r\n");
        browser.stream.write_all(request.as_bytes()).await.unwrap();
        let path = format!("/{ended}");
        let proxied = proxy.row(&path, |row| row.status.is_some()).await;
        for row in [proxied, proxy.replay("https", site).await] {
            assert!(row.notes.concat().contains(why), "{:?}", row.notes);
        }
    }
}

// The platform's words for it are "record overflow" on macOS.
#[tokio::test]
async fn a_server_that_speaks_plain_http_is_said_to() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let _ = socket.read(&mut [0; 4096]).await;
            let answer = b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n";
            let _ = socket.write_all(answer).await;
            let _ = socket.shutdown().await;
        }
    });
    let proxy = Proxy::start("plain-http").await;
    let row = proxy.replay("https", site).await;
    let says = "The server did not answer in TLS. It may speak plain HTTP.";
    assert!(row.notes.concat().contains(says), "{:?}", row.notes);
}

/// An address that nothing listens on.
async fn closed() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap()
}

// With the chain down, the row blamed the site in the words it has for a site
// that refuses.
#[tokio::test]
async fn an_upstream_proxy_that_is_down_is_named() {
    let proxy = Proxy::start("chain-down").await;
    let (chain, site) = (closed().await, closed().await);
    let chained = |bypass: Vec<String>| RuntimeSettingsUpdate {
        upstream_proxy: Some(UpstreamProxy {
            enabled: true,
            url: format!("http://{chain}"),
            username: "carol".into(),
            password: "q1w2e3".into(),
            ..Default::default()
        }),
        upstream_bypass_hosts: Some(bypass),
        ..Default::default()
    };
    proxy.update(chained(Vec::new())).await;
    let named = format!("Upstream request failed: through the upstream proxy {chain}: ");
    for scheme in ["http", "https"] {
        let row = proxy.replay(scheme, site).await;
        let told = row.notes.iter().any(|note| note.starts_with(&named));
        assert!(told, "{scheme}: {:?}", row.notes);
        assert!(!format!("{:?}", row.notes).contains("q1w2e3"));
    }
    // This one is not reached through it.
    proxy.update(chained(vec!["127.0.0.1".into()])).await;
    let direct = proxy.replay("http", site).await;
    // The client looked the name up itself, so the address is what counts.
    let tunnel = Browser::open(&proxy, site, true).await;
    let mut roots = RootCertStore::empty();
    let ca = proxy.state.certificates.root_der_bytes();
    roots.add(ca.to_vec().into()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let shop = "shop.example.com".try_into().unwrap();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(tls));
    let mut browser = connector.connect(shop, tunnel.stream).await.unwrap();
    let request = b"GET /named HTTP/1.1\r\nHost: shop.example.com\r\n\r\n";
    browser.write_all(request).await.unwrap();
    let named = proxy.row("/named", |row| row.status.is_some()).await;
    assert!(format!("{:?}", named.notes).contains("https://shop.example.com"));
    let session = proxy.state.session().await;
    let request = serde_json::json!({
        "scheme": "http", "host": "shop.example.com", "method": "GET", "path": "/",
        "headers": [{ "name": "host", "value": "shop.example.com" }], "body": "",
    });
    let target = serde_json::json!({
        "scheme": "http", "host": "127.0.0.1", "port": site.port().to_string(),
    });
    let sent = sniper::proxy::try_send_replay_request_for_session(
        proxy.state.clone(),
        session,
        serde_json::from_value(request).unwrap(),
        Some(serde_json::from_value(target).unwrap()),
        None,
        None,
        sniper::proxy::SentFrom::Replay,
        &[],
    );
    let overridden = sent.await.unwrap_err().record().unwrap().clone();
    for row in [direct, named, overridden] {
        let notes = format!("{:?}", row.notes);
        assert!(notes.contains("Upstream request failed"), "{notes}");
        assert!(!notes.contains("through"), "{notes}");
    }
}

/// One frame of a WebSocket, unmasked: its first byte and its payload.
async fn read_frame(stream: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let first = stream.read_u8().await.ok()?;
    let second = stream.read_u8().await.ok()?;
    let mut mask = [0; 4];
    if second & 0x80 != 0 {
        stream.read_exact(&mut mask).await.ok()?;
    }
    let mut payload = vec![0; (second & 0x7f) as usize];
    stream.read_exact(&mut payload).await.ok()?;
    for (at, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[at % 4];
    }
    Some((first, payload))
}

/// The row of the only WebSocket, once it has ended.
async fn ended_websocket(proxy: &Proxy) -> WebSocketSessionRecord {
    let session = proxy.state.session().await;
    let mut row: Option<WebSocketSessionRecord> = None;
    for _ in 0..1_500 {
        let listed = session.websockets.list(None).await;
        if let Some(listed) = listed.first() {
            row = session.websockets.get(listed.id).await;
        }
        if row.as_ref().is_some_and(|row| row.closed_at.is_some()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    row.unwrap()
}

/// The row of the only WebSocket ends, and says why.
async fn ends_for_its_bad_text(proxy: &Proxy) {
    let notes = ended_websocket(proxy).await.notes;
    let told = notes.iter().any(|note| {
        note == "Client websocket stream had text that is not UTF-8. It was not passed on, and Sniper ended the connection."
    });
    assert!(told, "{notes:?}");
}

// The client saw the connection die, and the row gave a word of the library.
#[tokio::test]
async fn a_websocket_text_that_is_not_utf_8_ends_the_socket_with_its_reason() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = listener.local_addr().unwrap();
    let (told, mut heard) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let head = read_head(&mut socket).await;
        let key = header(&head, "sec-websocket-key").unwrap();
        let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
        let answer = format!("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
        socket.write_all(answer.as_bytes()).await.unwrap();
        while let Some(frame) = read_frame(&mut socket).await {
            let _ = told.send(frame);
        }
    });
    let proxy = Proxy::start("bad-websocket-text").await;
    let mut client = TcpStream::connect(proxy.address).await.unwrap();
    let request = format!("GET http://{site}/chat HTTP/1.1\r\nHost: {site}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n");
    client.write_all(request.as_bytes()).await.unwrap();
    assert!(read_head(&mut client).await.contains(" 101 "));
    // Masked with zeros: `ok`, then a text that is not UTF-8.
    let sent = [
        &[0x81, 0x82, 0, 0, 0, 0, b'o', b'k'][..],
        &[0x81, 0x82, 0, 0, 0, 0, 0xff, 0xfe],
    ];
    client.write_all(&sent.concat()).await.unwrap();

    let ended = tokio::time::timeout(Duration::from_secs(30), read_frame(&mut client)).await;
    let (kind, reason) = ended.unwrap().expect("a close frame");
    assert_eq!((kind, &reason[..2]), (0x88, &1007_u16.to_be_bytes()[..]));
    assert_eq!(heard.recv().await.unwrap(), (0x81, b"ok".to_vec()));
    let closed = heard.recv().await.map(|(kind, _)| kind);
    assert_eq!(closed, Some(0x88), "the site is told too");

    ends_for_its_bad_text(&proxy).await;
}

// The library that reads the frames answered a ping at each side: the server got
// no ping, and the history had a pong that it never sent.
#[tokio::test]
async fn a_websocket_ping_goes_to_the_other_side_which_answers_it_or_not() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = listener.local_addr().unwrap();
    let (told, mut heard) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let head = read_head(&mut socket).await;
        let key = header(&head, "sec-websocket-key").unwrap();
        let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
        // Its first ping comes with the head.
        let answer = format!("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
        let answer = [answer.as_bytes(), &[0x89, 2, b'u', b'p']].concat();
        socket.write_all(&answer).await.unwrap();
        while let Some((kind, payload)) = read_frame(&mut socket).await {
            let answer: &[u8] = match &*payload {
                // What no library would say.
                b"hi" => &[0x8a, 3, b'h', b'i', b'!'],
                b"ok" => &[0x81, 2, b'o', b'k'],
                _ if kind == 0x88 => &[0x88, 0],
                _ => &[],
            };
            let _ = told.send((kind, String::from_utf8(payload).unwrap()));
            let _ = socket.write_all(answer).await;
        }
    });
    let proxy = Proxy::start("websocket-pings").await;
    let mut client = TcpStream::connect(proxy.address).await.unwrap();
    let request = format!("GET http://{site}/chat HTTP/1.1\r\nHost: {site}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n");
    client.write_all(request.as_bytes()).await.unwrap();
    assert!(read_head(&mut client).await.contains(" 101 "));
    // Masked with zeros. The server says nothing to the ping `no`.
    let frame = |kind: u8, text: &str| {
        [
            &[kind, 0x80 | text.len() as u8, 0, 0, 0, 0],
            text.as_bytes(),
        ]
        .concat()
    };
    for (sent, answer) in [
        (vec![], (0x89, "up")),
        (
            [frame(0x8a, "up!"), frame(0x89, "hi")].concat(),
            (0x8a, "hi!"),
        ),
        (
            [frame(0x89, "no"), frame(0x81, "ok")].concat(),
            (0x81, "ok"),
        ),
        (frame(0x88, ""), (0x88, "")),
    ] {
        client.write_all(&sent).await.unwrap();
        let came = tokio::time::timeout(Duration::from_secs(30), read_frame(&mut client)).await;
        let (kind, text) = came.unwrap().expect("a frame");
        assert_eq!((kind, &*String::from_utf8(text).unwrap()), answer);
    }
    for wanted in [
        (0x8a, "up!"),
        (0x89, "hi"),
        (0x89, "no"),
        (0x81, "ok"),
        (0x88, ""),
    ] {
        let (kind, text) = heard.recv().await.unwrap();
        assert_eq!((kind, &*text), wanted, "the server");
    }
    use sniper::model::{WebSocketFrameDirection::*, WebSocketFrameKind::*};
    let row = ended_websocket(&proxy).await;
    let frames = row
        .frames
        .iter()
        .map(|frame| (&frame.direction, &frame.kind));
    assert_eq!(
        format!("{:?}", frames.collect::<Vec<_>>()),
        format!(
            "{:?}",
            [
                (ServerToClient, Ping),
                (ClientToServer, Pong),
                (ClientToServer, Ping),
                (ServerToClient, Pong),
                (ClientToServer, Ping),
                (ClientToServer, Text),
                (ServerToClient, Text),
                (ClientToServer, Close),
                (ServerToClient, Close),
            ]
        )
    );
}

// The relay ended with the client's close. What the server said after it was in
// no history, its own close neither, and nothing told so.
#[tokio::test]
async fn what_a_server_sends_after_the_clients_close_is_in_the_history() {
    // After `one` and two bytes the first server closes, and the other does not.
    let late = [0x81, 3, b'o', b'n', b'e', 0x82, 2, 1, 2];
    let cases = [
        (&[0x88, 2, 0x0f, 0xa1][..], " 2 of the frames came after a close and were not passed on."),
        (&[], " 2 of the frames came after a close and were not passed on. The server sent no close within 2 seconds."),
    ];
    for (close, rest) in cases {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let head = read_head(&mut socket).await;
            let key = header(&head, "sec-websocket-key").unwrap();
            let accept =
                tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
            let answer = format!("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
            socket.write_all(answer.as_bytes()).await.unwrap();
            while read_frame(&mut socket).await.unwrap().0 != 0x88 {}
            socket.write_all(&[&late, close].concat()).await.unwrap();
            // Open until Sniper ends it.
            while read_frame(&mut socket).await.is_some() {}
        });
        let proxy = Proxy::start("late-websocket-frames").await;
        let mut client = TcpStream::connect(proxy.address).await.unwrap();
        let request = format!("GET http://{site}/chat HTTP/1.1\r\nHost: {site}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n");
        client.write_all(request.as_bytes()).await.unwrap();
        assert!(read_head(&mut client).await.contains(" 101 "));
        // Masked with zeros: `ok`, then a close with 4000.
        let sent = [
            &[0x81, 0x82, 0, 0, 0, 0, b'o', b'k'][..],
            &[0x88, 0x82, 0, 0, 0, 0, 0x0f, 0xa0],
        ];
        client.write_all(&sent.concat()).await.unwrap();
        let answered = tokio::time::timeout(Duration::from_secs(30), read_frame(&mut client)).await;
        let (kind, reason) = answered.unwrap().expect("a close frame");
        assert_eq!((kind, reason), (0x88, vec![0x0f, 0xa0]));

        let row = ended_websocket(&proxy).await;
        let frames = row.frames.iter();
        let frames: Vec<_> = frames.map(|frame| &*frame.body_preview).collect();
        let mut all = vec!["ok", "4000 ", "one", "AQI=", "4001 "];
        all.truncate(if close.is_empty() { 4 } else { 5 });
        assert_eq!(frames, all);
        let note = format!("Client initiated websocket close.{rest}");
        assert!(row.notes.contains(&note), "{:?}", row.notes);
    }
}

// The close waited for a client that reads nothing, and the site was not told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_that_does_not_read_does_not_keep_a_bad_websocket_open() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = listener.local_addr().unwrap();
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (told, ended) = tokio::sync::oneshot::channel();
    let counts = sent.clone();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let head = read_head(&mut socket).await;
        let key = header(&head, "sec-websocket-key").unwrap();
        let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
        let answer = format!("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
        socket.write_all(answer.as_bytes()).await.unwrap();
        let mut frame = vec![0x82, 126, 0x40, 0];
        frame.resize(4 + 0x4000, 0);
        while socket.write_all(&frame).await.is_ok() {
            counts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let _ = told.send(());
    });
    let proxy = Proxy::start("bad-text-full-socket").await;
    let mut client = TcpStream::connect(proxy.address).await.unwrap();
    let request = format!("GET http://{site}/chat HTTP/1.1\r\nHost: {site}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n");
    client.write_all(request.as_bytes()).await.unwrap();
    assert!(read_head(&mut client).await.contains(" 101 "));
    // Until nothing more goes through.
    let mut before = usize::MAX;
    while before != sent.load(std::sync::atomic::Ordering::Relaxed) {
        before = sent.load(std::sync::atomic::Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let bad = [0x81, 0x82, 0, 0, 0, 0, 0xff, 0xfe];
    client.write_all(&bad).await.unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(30), ended).await;
    assert!(ended.is_ok(), "the site still has its connection");
    ends_for_its_bad_text(&proxy).await;
}

/// Tells of each upload how it was framed, its size, and whether it is what
/// `upload` sends.
async fn takes_uploads() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let head = read_head(&mut socket).await;
                let length = header(&head, "content-length").map(str::to_string);
                let chunked = header(&head, "transfer-encoding").map(str::to_string);
                let mut socket = tokio::io::BufReader::new(socket);
                let mut body = Vec::new();
                if let Some(length) = &length {
                    body.resize(length.parse().unwrap(), 0);
                    socket.read_exact(&mut body).await.unwrap();
                } else if chunked.is_some() {
                    loop {
                        let mut size = String::new();
                        socket.read_line(&mut size).await.unwrap();
                        let size = usize::from_str_radix(size.trim(), 16).unwrap();
                        let start = body.len();
                        body.resize(start + size + 2, 0);
                        socket.read_exact(&mut body[start..]).await.unwrap();
                        body.truncate(start + size);
                        if size == 0 {
                            break;
                        }
                    }
                }
                let same = body == upload(body.len());
                let told = format!("{length:?} {chunked:?} {} {same}", body.len());
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{told}",
                    told.len()
                );
                socket.write_all(answer.as_bytes()).await.unwrap();
            });
        }
    });
    address
}

fn upload(size: usize) -> Vec<u8> {
    (0..size).map(|at| (at % 251) as u8).collect()
}

const OVER_THE_LIMIT: usize = (64 << 20) + 100_000;

/// Starts a request and sends `body` as far as it is taken, in chunks if
/// `framing` says so.
async fn send_upload(proxy: &Proxy, line: &str, framing: &str, body: &[u8]) -> TcpStream {
    let mut client = TcpStream::connect(proxy.address).await.unwrap();
    let head = format!("{line} HTTP/1.1\r\nHost: 127.0.0.1\r\n{framing}\r\n\r\n");
    client.write_all(head.as_bytes()).await.unwrap();
    let mut parts = Vec::new();
    if framing.contains("chunked") {
        for part in body.chunks(1 << 20) {
            parts.extend([format!("{:x}\r\n", part.len()).into_bytes(), part.to_vec()]);
            parts.push(b"\r\n".to_vec());
        }
        parts.push(b"0\r\n\r\n".to_vec());
    } else {
        parts.push(body.to_vec());
    }
    for part in parts {
        if client.write_all(&part).await.is_err() {
            break;
        }
    }
    client
}

// The answer was a 413 of Sniper's own: the site never heard of the upload.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_over_the_limit_goes_to_the_site_as_it_comes() {
    const SIZE: usize = OVER_THE_LIMIT;
    let proxy = Proxy::start("large-upload").await;
    let site = takes_uploads().await;
    let session = proxy.state.session().await;
    proxy.rule("request", "body", "ABC", "changed").await;
    // Nobody is there to let a held request go. An answer is held as any other.
    proxy
        .update(RuntimeSettingsUpdate {
            intercept_enabled: Some(true),
            intercept_scope_only: Some(false),
            ..Default::default()
        })
        .await;
    let body = upload(SIZE);
    let length = format!("Content-Length: {SIZE}");
    for (at, (method, framing)) in [
        ("POST", length.as_str()),
        ("POST", "Transfer-Encoding: chunked"),
        // hyper gives these no body unless it is told of one.
        ("GET", "Transfer-Encoding: chunked"),
        ("POST", "Content-Length: 0\r\nTransfer-Encoding: chunked"),
    ]
    .into_iter()
    .enumerate()
    {
        let line = format!("{method} http://{site}/{at}");
        let mut client = send_upload(&proxy, &line, framing, &body).await;
        while session.response_intercepts.forward_all().await == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let head = read_head(&mut client).await;
        assert!(head.starts_with("HTTP/1.1 200"), "{framing}: {head}");
        let mut told = vec![0; header(&head, "content-length").unwrap().parse().unwrap()];
        client.read_exact(&mut told).await.unwrap();
        let as_it_came = match framing.contains("chunked") {
            true => format!("None Some(\"chunked\") {SIZE} true"),
            false => format!("Some(\"{SIZE}\") None {SIZE} true"),
        };
        let told = String::from_utf8(told).unwrap();
        assert_eq!(told, as_it_came, "{method} {framing}");

        let row = proxy.row(&format!("/{at}"), |_| true).await;
        assert_eq!(row.request.body_size, SIZE);
        assert_eq!(row.request.headers[0].name, "Host");
        assert!(row.request.preview_truncated);
        let says = |note: &String| note.starts_with("The request body is over 64 MiB");
        assert!(row.notes.iter().any(says), "{:?}", row.notes);
        assert!(row.original_request.is_none());
    }
}

/// Answers each request at once and reads on to its end.
async fn answers_early(answer: impl Into<Vec<u8>>) -> SocketAddr {
    let answer = answer.into();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let answer = answer.clone();
            tokio::spawn(async move {
                read_head(&mut socket).await;
                let _ = socket.write_all(&answer).await;
                let _ = tokio::io::copy(&mut socket, &mut tokio::io::sink()).await;
            });
        }
    });
    address
}

// It had no body and said that the body had reached the site.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_over_the_limit_keeps_its_part_when_the_site_is_down() {
    let proxy = Proxy::start("upload-site-down").await;
    let site = closed().await;
    let body = upload(OVER_THE_LIMIT);
    let length = format!("Content-Length: {OVER_THE_LIMIT}");
    let _client = send_upload(&proxy, &format!("POST http://{site}/down"), &length, &body).await;
    let row = proxy.row("/down", |row| row.status.is_some()).await;
    assert_eq!(row.status, Some(502));
    assert_eq!(row.request.body_size, OVER_THE_LIMIT);
    assert_eq!(row.request.body_bytes(), &body[..4096]);
    assert_eq!(row.request.headers[0].name, "Host");
    assert!(!format!("{:?}", row.notes).contains("it went to the site"));
}

// The row had what had passed at the end of the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_that_is_answered_early_has_its_whole_size() {
    let proxy = Proxy::start("upload-early-answer").await;
    let site = answers_early("HTTP/1.1 413 Too Large\r\nContent-Length: 2\r\n\r\nno").await;
    let part = upload(OVER_THE_LIMIT - 10_000);
    let length = format!("Content-Length: {OVER_THE_LIMIT}");
    let line = format!("POST http://{site}/early");
    let mut client = send_upload(&proxy, &line, &length, &part).await;
    assert!(read_head(&mut client).await.contains(" 413 "));
    let answered = |row: &TransactionRecord| {
        let response = row.response.as_ref();
        response.is_some_and(|response| response.body_preview == "no")
    };
    let row = proxy.row("/early", answered).await;
    assert_eq!(row.request.body_size, OVER_THE_LIMIT);
}

// The row had a 502 and blamed the site, or it had no body.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_whose_client_leaves_is_no_failure_of_the_site() {
    let proxy = Proxy::start("upload-client-left").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = listener.local_addr().unwrap();
    let body = upload(OVER_THE_LIMIT);
    let length = format!("Content-Length: {OVER_THE_LIMIT}");
    // In the middle of it, and while it waits for the answer.
    for size in [OVER_THE_LIMIT - 10_000, OVER_THE_LIMIT] {
        let path = format!("/{size}");
        let line = format!("POST http://{site}{path}");
        let taken = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_head(&mut socket).await;
            let mut taken = vec![0; size];
            socket.read_exact(&mut taken).await.unwrap();
            socket
        };
        let upload = send_upload(&proxy, &line, &length, &body[..size]);
        let (client, _socket) = tokio::join!(upload, taken);
        drop(client);
        let row = proxy.row(&path, |_| true).await;
        assert_eq!(row.status, None, "{:?}", row.notes);
        assert_eq!(row.request.body_size, size);
        assert_eq!(row.request.body_bytes(), &body[..4096]);
        let left = |note: &String| note.starts_with("The client's connection ended before");
        assert!(row.notes.iter().any(left), "{:?}", row.notes);
    }
    let logged = proxy.state.session().await.event_log.snapshot(None).await;
    let failed = logged
        .iter()
        .any(|it| it.title == "Upstream request failed");
    assert!(!failed, "{logged:?}");
}

// A small one never does: it is a page of Sniper's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_upload_to_the_certificate_page_does_not_leave() {
    let proxy = Proxy::start("upload-to-sniper").await;
    let chain = TcpListener::bind("127.0.0.1:0").await.unwrap();
    proxy
        .update(RuntimeSettingsUpdate {
            upstream_proxy: Some(UpstreamProxy {
                enabled: true,
                url: format!("http://{}", chain.local_addr().unwrap()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await;
    let (told, mut heard) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = chain.accept().await {
            let _ = told.send(read_head(&mut socket).await);
        }
    });
    let body = upload(OVER_THE_LIMIT);
    let length = format!("Content-Length: {OVER_THE_LIMIT}");
    let _client = send_upload(&proxy, "POST http://sniper/cert", &length, &body).await;
    let row = proxy.row("/cert", |row| row.status.is_some()).await;
    assert!(heard.try_recv().is_err(), "it left: {:?}", row.notes);
    assert_eq!(row.status, Some(413));
}

/// Sends a head and gives all that comes until the connection ends.
async fn answer_to(proxy: &Proxy, head: String) -> String {
    let mut client = TcpStream::connect(proxy.address).await.unwrap();
    client.write_all(head.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    let read = client.read_to_end(&mut answer);
    let ended = tokio::time::timeout(Duration::from_secs(30), read).await;
    let answer = String::from_utf8_lossy(&answer).into_owned();
    assert!(ended.is_ok(), "the connection stays open: {answer}");
    answer
}

/// Promises 1000 bytes and breaks off after nine.
async fn breaks_off() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                read_head(&mut socket).await;
                let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\nonly this";
                let _ = socket.write_all(answer).await;
            });
        }
    });
    address
}

// Its head said nine bytes, and the connection stayed open.
#[tokio::test]
async fn a_cut_answer_to_a_websocket_that_lost_its_upgrade_is_no_whole_one() {
    let proxy = Proxy::start("cut-no-upgrade").await;
    let site = breaks_off().await;
    proxy
        .rule("request", "header_value", "websocket", "none")
        .await;
    let answer = answer_to(&proxy, format!("GET http://{site}/chat HTTP/1.1\r\nHost: {site}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n")).await;
    assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    assert!(answer.contains("only this"), "{answer}");
    assert_ne!(header(&answer, "content-length"), Some("9"), "{answer}");
}

// It has no chunks, so without the length a part reads as all of it.
#[tokio::test]
async fn an_http_1_0_client_sees_that_an_answer_was_cut_off() {
    let proxy = Proxy::start("cut-http-1-0").await;
    let site = breaks_off().await;
    // The answer is read whole for it, and it changes nothing.
    proxy.rule("response", "body", "not in it", "there").await;
    for version in ["1.0", "1.1"] {
        let head = format!("GET http://{site}/ HTTP/{version}\r\nHost: {site}\r\n\r\n");
        let answer = answer_to(&proxy, head).await;
        assert!(answer.ends_with("only this"), "{answer}");
        let length = header(&answer, "content-length");
        assert_eq!(length, Some("1000"), "{answer}");
    }
}

// The row had the compressed bytes, and nothing said what was wrong with them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_compressed_answer_without_a_good_end_is_shown_up_to_there() {
    let proxy = Proxy::start("bad-gzip").await;
    let text: String = (0..60).map(|line| format!("line {line}\n")).collect();
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), Default::default());
    std::io::Write::write_all(&mut gzip, text.as_bytes()).unwrap();
    let whole = gzip.finish().unwrap();
    let cut = whole[..whole.len() - 30].to_vec();
    let more = [&whole[..], b"no gzip"].concat();
    let early = "The response is compressed and ends early or is damaged: this is what came of it.";
    let after = "7 bytes come after the end of the compressed response.";
    for (body, note, all) in [(cut, early, false), (more, after, true)] {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        let site = answers_early([head.as_bytes(), &body].concat()).await;
        let mut client = TcpStream::connect(proxy.address).await.unwrap();
        let request = format!("GET http://{site}/{all} HTTP/1.1\r\nHost: {site}\r\n\r\n");
        client.write_all(request.as_bytes()).await.unwrap();
        read_head(&mut client).await;
        let mut passed = vec![0; body.len()];
        client.read_exact(&mut passed).await.unwrap();
        assert_eq!(passed, body, "the client gets what the server sent");

        let relayed = (proxy.row(&format!("/{all}"), |row| row.response.is_some())).await;
        for row in [relayed, proxy.replay("http", site).await] {
            let response = row.response.unwrap();
            let shown = &response.body_preview;
            assert!(shown.starts_with("line 0\nline 1\n"), "{shown:.40}");
            assert!(text.starts_with(shown.as_str()) && (*shown == text) == all);
            assert!(response.preview_truncated, "a part is no whole body");
            assert_eq!(response.body_size, body.len());
            assert!(row.notes.iter().any(|it| it == note), "{:?}", row.notes);
        }
    }
}

// The row had the 502 alone, and nobody saw what the server had sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_with_a_refused_transfer_encoding_is_in_the_row() {
    let proxy = Proxy::start("refused-coding").await;
    let long = "z".repeat(40_000);
    for (at, (framing, body, shown_of_it, whole)) in [
        (
            "Transfer-Encoding: identity\r\nContent-Length: 5",
            "hello and more",
            "hello",
            true,
        ),
        (
            "Transfer-Encoding: gzip, chunked",
            "5\r\nhello\r\n0\r\n\r\n",
            "hello",
            true,
        ),
        // One that goes on, and one that is long.
        (
            "Transfer-Encoding: gzip, chunked",
            "5\r\nhello\r\n",
            "hello",
            false,
        ),
        (
            "Transfer-Encoding: identity\r\nContent-Length: 40000",
            &long,
            &long[..16 * 1024],
            false,
        ),
        // Line feeds alone end a head too.
        (
            "Transfer-Encoding: identity\nContent-Length: 14",
            "hello\r\n\r\nmore!",
            "hello\r\n\r\nmore!",
            true,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut head = format!("HTTP/1.1 203 Fine\r\nX-Site: one\r\n{framing}\r\n\r\n");
        if !framing.contains('\r') && framing.contains('\n') {
            head = head.replace('\r', "");
        }
        let (body, shown_of_it) = (body.to_string(), shown_of_it.to_string());
        let sent = head.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (head, body) = (head.clone(), body.clone());
                tokio::spawn(async move {
                    read_head(&mut socket).await;
                    socket.write_all(head.as_bytes()).await.unwrap();
                    // With line feeds alone its body comes along with the head.
                    if head.contains('\r') {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    let _ = socket.write_all(body.as_bytes()).await;
                    let _ = tokio::io::copy(&mut socket, &mut tokio::io::sink()).await;
                });
            }
        });
        let mut client = TcpStream::connect(proxy.address).await.unwrap();
        let request = format!("GET http://{site}/{at} HTTP/1.1\r\nHost: {site}\r\n\r\n");
        client.write_all(request.as_bytes()).await.unwrap();
        let answer = read_head(&mut client).await;
        assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");
        let mut told = vec![0; header(&answer, "content-length").unwrap().parse().unwrap()];
        client.read_exact(&mut told).await.unwrap();
        assert!(!String::from_utf8_lossy(&told).contains("X-Site"));

        let path = format!("/{at}");
        let relayed = proxy.row(&path, |row| row.status.is_some()).await;
        for row in [relayed, proxy.replay("http", site).await] {
            assert_eq!(row.status, Some(502));
            let response = row.response.unwrap();
            assert_eq!(response.preview_truncated, !whole, "{framing}");
            let shown = response.body_preview;
            let (own, came) = shown
                .split_once("\n\nThe server sent:\n\n")
                .unwrap_or((&shown, ""));
            assert!(own.contains("unsupported Transfer-Encoding"), "{own}");
            assert_eq!(came, format!("{sent}{shown_of_it}"));
        }
    }
}

// Nothing said that it had come.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_1xx_that_goes_no_further_is_in_a_note() {
    let proxy = Proxy::start("early-hints").await;
    let hints = "HTTP/1.1 103 Early Hints\r\nLink: </a.css>; rel=preload\r\nX-Other: 1\r\nlink: </b.js>; rel=preload\r\n\r\n";
    let going = "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 102 Processing\r\n\r\nHTTP/1.1 102 Processing\r\n\r\n";
    let last = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
    let answer = [hints, going, last].concat();
    let early = "103 Early Hints came before the answer, and Sniper did not pass it on. Link: </a.css>; rel=preload, </b.js>; rel=preload";
    let on = "100 Continue came before the answer, and Sniper did not pass it on.";
    let busy = "102 Processing came before the answer, and Sniper did not pass it on.";
    // Who asks to go on with an upload expects a 100.
    for (path, extra, notes) in [
        ("/plain", "", vec![early, on, busy]),
        ("/expects", "Expect: 100-continue\r\n", vec![early, busy]),
    ] {
        // It answers once on a connection.
        let site = answers_early(answer.clone()).await;
        let mut client = TcpStream::connect(proxy.address).await.unwrap();
        let request = format!("GET http://{site}{path} HTTP/1.1\r\nHost: {site}\r\n{extra}\r\n");
        client.write_all(request.as_bytes()).await.unwrap();
        assert!(read_head(&mut client).await.starts_with("HTTP/1.1 200"));
        let row = proxy.row(path, |row| row.response.is_some()).await;
        assert_eq!(row.response.unwrap().body_preview, "ok");
        assert_eq!(row.notes, notes);
    }
    let row = proxy
        .replay("http", answers_early(answer.clone()).await)
        .await;
    assert!([early, on, busy]
        .iter()
        .all(|note| row.notes.iter().any(|it| it == note)));

    // With line feeds alone, the links of the answer were in the note as well.
    let answer = answer.replace("OK\r\n", "OK\r\nLink: </real>\r\n");
    let site = answers_early(answer.replace('\r', "")).await;
    let row = proxy.replay("http", site).await;
    assert!(row.notes.iter().any(|it| it == early), "{:?}", row.notes);
}

// The library that reads an answer gives such words as none at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_words_beside_a_status_pass_in_any_letters() {
    let proxy = Proxy::start("reason").await;
    let hints = "HTTP/1.1 103 Early Hints\r\nLink: </a.css>\r\n\r\n";
    for (path, before, line) in [
        ("/korean", "", "HTTP/1.1 200 정상"),
        ("/behind-hints", hints, "HTTP/1.1 404 페이지 없음"),
        ("/mixed", "", "HTTP/1.1 200 OK 정상"),
        ("/none", "", "HTTP/1.1 200 "),
    ] {
        let answer = format!("{before}{line}\r\nContent-Length: 2\r\n\r\nok");
        let site = answers_early(answer).await;
        let mut client = TcpStream::connect(proxy.address).await.unwrap();
        let request = format!("GET http://{site}{path} HTTP/1.1\r\nHost: {site}\r\n\r\n");
        client.write_all(request.as_bytes()).await.unwrap();
        let head = read_head(&mut client).await;
        assert_eq!(head.split("\r\n").next(), Some(line), "{path}");
    }
}
