//! The proxy moves to another session while clients send without a pause.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use sniper::{config::AppConfig, proxy::serve_proxy, state::AppState, store::ListFilters};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufStream},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use uuid::Uuid;

const MOVES: usize = 50;

/// Answers a request at once and keeps the connection, and gives back what
/// comes after an upgrade.
async fn upstream() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut socket = BufStream::new(socket);
                while let Some(head) = read_head(&mut socket).await {
                    if let Some(key) = head
                        .lines()
                        .find_map(|line| line.strip_prefix("Sec-WebSocket-Key: "))
                    {
                        let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(
                            key.as_bytes(),
                        );
                        let answer = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
                        socket.write_all(answer.as_bytes()).await.unwrap();
                        socket.flush().await.unwrap();
                        let mut rest = Vec::new();
                        let _ = socket.read_to_end(&mut rest).await;
                        return;
                    }
                    let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
                    if socket.write_all(answer).await.is_err() || socket.flush().await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    address
}

/// The next head on a connection, or `None` once it has ended.
async fn read_head(socket: &mut BufStream<TcpStream>) -> Option<String> {
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        if !matches!(socket.read_line(&mut head).await, Ok(count) if count > 0) {
            return None;
        }
    }
    Some(head)
}

struct Lab {
    state: Arc<AppState>,
    proxy: SocketAddr,
    upstream: SocketAddr,
    sessions: [Uuid; 2],
    stop: Arc<AtomicBool>,
    clients: Vec<JoinHandle<Vec<String>>>,
}

impl Lab {
    async fn start(name: &str) -> Self {
        let data_dir = std::env::temp_dir().join(format!("sniper-moves-{name}-{}", Uuid::new_v4()));
        let state = Arc::new(
            AppState::new(AppConfig {
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 1_000_000,
                max_transaction_entries: 1_000_000,
                body_preview_bytes: 4096,
                data_dir,
            })
            .unwrap(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = listener.local_addr().unwrap();
        tokio::spawn(serve_proxy(listener, state.clone()));
        let first = state.session().await.id();
        let other = state.create_inactive_session(Some("other".into())).await;
        Self {
            proxy,
            upstream: upstream().await,
            sessions: [first, other.unwrap().id],
            state,
            stop: Arc::default(),
            clients: Vec::new(),
        }
    }

    /// A client that asks again as soon as it is answered, plainly or through
    /// a tunnel, and says at the end what it had an answer to.
    fn client(&mut self, name: String, tunnel: bool, pause: Duration) {
        let (proxy, upstream, stop) = (self.proxy, self.upstream, self.stop.clone());
        self.clients.push(tokio::spawn(async move {
            let mut answered = Vec::new();
            let mut sent = 0;
            while !stop.load(Ordering::Relaxed) {
                let mut socket = BufStream::new(TcpStream::connect(proxy).await.unwrap());
                if tunnel {
                    let connect =
                        format!("CONNECT {upstream} HTTP/1.1\r\nHost: {upstream}\r\n\r\n");
                    socket.write_all(connect.as_bytes()).await.unwrap();
                    let _ = socket.flush().await;
                    if read_head(&mut socket).await.is_none() {
                        continue;
                    }
                }
                while !stop.load(Ordering::Relaxed) {
                    let path = format!("/{name}-{sent}");
                    sent += 1;
                    let site = if tunnel {
                        String::new()
                    } else {
                        format!("http://{upstream}")
                    };
                    let request = format!("GET {site}{path} HTTP/1.1\r\nHost: {upstream}\r\n\r\n");
                    if socket.write_all(request.as_bytes()).await.is_err()
                        || socket.flush().await.is_err()
                    {
                        break;
                    }
                    let mut body = [0; 2];
                    match read_head(&mut socket).await {
                        Some(head) if head.starts_with("HTTP/1.1 200") => {}
                        _ => break,
                    }
                    if socket.read_exact(&mut body).await.is_err() {
                        break;
                    }
                    answered.push(path);
                    tokio::time::sleep(pause).await;
                }
            }
            answered
        }));
    }

    fn steady_clients(&mut self) {
        for client in 0..16 {
            self.client(client.to_string(), false, Duration::ZERO);
        }
    }

    /// A page that opens its WebSocket again whenever it goes.
    fn page_with_a_websocket(&mut self) {
        let (proxy, upstream, stop) = (self.proxy, self.upstream, self.stop.clone());
        self.clients.push(tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                let mut socket = BufStream::new(TcpStream::connect(proxy).await.unwrap());
                let request = format!("GET http://{upstream}/socket HTTP/1.1\r\nHost: {upstream}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n");
                let _ = socket.write_all(request.as_bytes()).await;
                let _ = socket.flush().await;
                if read_head(&mut socket).await.is_some() {
                    // An empty text, masked with nothing.
                    while !stop.load(Ordering::Relaxed)
                        && socket.write_all(b"\x81\x80\0\0\0\0").await.is_ok()
                        && socket.flush().await.is_ok()
                    {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Vec::new()
        }));
    }

    async fn moves_to_and_fro(&self, force: bool) {
        // Each client has its first answers.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let began = Instant::now();
        let mut longest = Duration::ZERO;
        for index in 0..MOVES {
            let to = self.sessions[(index + 1) % 2];
            let asked = Instant::now();
            self.state
                .activate_session_with_options(to, force)
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "move {index} was refused after {:?}: {error}",
                        asked.elapsed()
                    )
                });
            longest = longest.max(asked.elapsed());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let each = began.elapsed() / MOVES as u32;
        println!("a move took {each:?}, the longest {longest:?}");
        // The mean, as a machine under load can hold any one of them up.
        assert!(each < Duration::from_secs(1), "a move took {each:?}");
    }

    async fn each_answered_request_is_in_one_session(self) {
        self.stop.store(true, Ordering::Relaxed);
        let mut answered = Vec::new();
        for client in self.clients {
            let of_one = tokio::time::timeout(Duration::from_secs(30), client).await;
            answered.extend(of_one.expect("a client still waits").unwrap());
        }
        assert!(answered.len() > MOVES, "{} answers", answered.len());
        let all = ListFilters {
            limit: Some(0),
            ..Default::default()
        };
        let mut rows: HashMap<String, usize> = HashMap::new();
        for id in self.sessions {
            let session = self.state.session_context_for_id(id).await.unwrap();
            for row in session.store.list(&all).await {
                *rows.entry(row.path).or_default() += 1;
            }
        }
        let lost: Vec<_> = answered
            .iter()
            .filter(|path| rows.get(*path) != Some(&1))
            .collect();
        assert!(
            lost.is_empty(),
            "{} of {} answered requests are not in one session: {:?}",
            lost.len(),
            answered.len(),
            &lost[..lost.len().min(5)]
        );
        let _ = std::fs::remove_dir_all(&self.state.config.data_dir);
    }
}

// The listener went on recording in the session that was left while the move
// waited for that session to have no work, so each look found some. The move
// took many seconds, was refused, and cut what stored the rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_proxy_moves_under_steady_requests() {
    for force in [false, true] {
        let mut lab = Lab::start("steady").await;
        lab.steady_clients();
        lab.moves_to_and_fro(force).await;
        lab.each_answered_request_is_in_one_session().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_proxy_moves_by_force_past_a_relay_and_a_tunnel() {
    let mut lab = Lab::start("relay").await;
    lab.steady_clients();
    lab.client("tunnel".into(), true, Duration::from_millis(20));
    lab.page_with_a_websocket();
    lab.moves_to_and_fro(true).await;
    lab.each_answered_request_is_in_one_session().await;
}

// Nothing in a tunnel is cut without `force`, but one that is idle is closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_proxy_moves_past_a_tunnel_between_two_requests() {
    let mut lab = Lab::start("tunnel").await;
    lab.steady_clients();
    lab.client("tunnel".into(), true, Duration::from_millis(20));
    lab.moves_to_and_fro(false).await;
    lab.each_answered_request_is_in_one_session().await;
}
