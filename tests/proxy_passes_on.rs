//! What a proxied exchange keeps of the way it would go without a proxy, and
//! what is said when it cannot.

use std::{net::SocketAddr, sync::Arc};

use sniper::{config::AppConfig, proxy::serve_proxy, state::AppState};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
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
