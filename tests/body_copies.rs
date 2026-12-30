//! How often a captured body is copied on its way from the server to the disk,
//! and how often a row holds its headers.
//! macOS keeps what a burst of large answers took, so each copy that is held at
//! the same time as another shows in the memory of Sniper for hours.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        Arc,
    },
    time::Duration,
};

use sniper::{
    config::AppConfig,
    proxy::{serve_proxy, session_has_active_proxy_work},
    state::AppState,
    store::{ListFilters, TransactionStore},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const BODY: usize = 8 * 1024 * 1024;
/// Smaller blocks are no copies of the body.
const LARGE: usize = BODY / 8;

static ASKED: AtomicUsize = AtomicUsize::new(0);
static HELD: AtomicUsize = AtomicUsize::new(0);
static MOST_HELD: AtomicUsize = AtomicUsize::new(0);

struct Counted;

fn asked(size: usize) {
    if size >= LARGE {
        ASKED.fetch_add(size, Relaxed);
        MOST_HELD.fetch_max(HELD.fetch_add(size, Relaxed) + size, Relaxed);
    }
}

fn given_back(size: usize) {
    if size >= LARGE {
        HELD.fetch_sub(size, Relaxed);
    }
}

unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        asked(layout.size());
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        given_back(layout.size());
        System.dealloc(block, layout)
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        given_back(layout.size());
        asked(size);
        System.realloc(block, layout, size)
    }
}

#[global_allocator]
static ALLOCATOR: Counted = Counted;

/// What was asked for since the last call, and the most that was held at once,
/// as so many bodies.
fn since_the_last() -> (f64, f64) {
    let bodies = |bytes: usize| bytes as f64 / BODY as f64;
    let most = MOST_HELD.swap(HELD.load(Relaxed), Relaxed);
    (bodies(ASKED.swap(0, Relaxed)), bodies(most))
}

/// Until nothing works on the last answer. Its scan reads 8 MB in more than one
/// step, and what comes after a short rest would count for the save. The first scan
/// makes the rules ready without a large block for seconds, so quiet is not enough.
/// An answer that stays open is work without an end: None is for that one.
async fn settled(state: Option<&AppState>) {
    let mut session = None;
    if let Some(state) = state {
        session = Some(state.session().await.id());
    }
    let (mut before, mut quiet) = ((0, 0), 0);
    for _ in 0..600 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let now = (ASKED.load(Relaxed), HELD.load(Relaxed));
        let rests = now == before && !session.is_some_and(session_has_active_proxy_work);
        quiet = if rests { quiet + 1 } else { 0 };
        if quiet == 10 {
            return;
        }
        before = now;
    }
    panic!("still at work after 30 s");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_answer_is_not_copied_again_and_again() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = server.local_addr().unwrap();
    tokio::spawn(async move {
        let line = "function named(value) { return \"text\" + value; }\n";
        let body: String = line.chars().cycle().take(BODY).collect();
        loop {
            let (mut client, _) = server.accept().await.unwrap();
            let mut request = [0; 4096];
            let read = client.read(&mut request).await.unwrap();
            // This one tells a length and sends almost nothing.
            let stops = request[..read].starts_with(b"GET /stops");
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/javascript\r\n\
                 content-length: {BODY}\r\nconnection: close\r\n\r\n"
            );
            client.write_all(head.as_bytes()).await.unwrap();
            if stops {
                client.write_all(&body.as_bytes()[..9]).await.unwrap();
                tokio::spawn(async move { client.read(&mut request).await });
                continue;
            }
            client.write_all(body.as_bytes()).await.unwrap();
        }
    });
    let data_dir = std::env::temp_dir().join(format!("sniper-copies-{}", uuid::Uuid::new_v4()));
    let config = AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 10 * 1024 * 1024,
        data_dir: data_dir.clone(),
    };
    let state = Arc::new(AppState::new(config).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = listener.local_addr().unwrap();
    tokio::spawn(serve_proxy(listener, state.clone()));
    let get = || async {
        let mut client = TcpStream::connect(proxy).await.unwrap();
        let request = format!(
            "GET http://{host}/app.js HTTP/1.1\r\nhost: {host}\r\nconnection: close\r\n\r\n"
        );
        client.write_all(request.as_bytes()).await.unwrap();
        let (mut got, mut buffer) = (0, [0; 65536]);
        loop {
            match client.read(&mut buffer).await.unwrap() {
                0 => return got,
                read => got += read,
            }
        }
    };
    // The first makes ready what stays, such as the rules of the scanner. Its
    // row is one of the bodies that are held below, and the server's is another.
    assert!(get().await > BODY);
    settled(Some(&state)).await;
    since_the_last();

    assert!(get().await > BODY);
    settled(Some(&state)).await;
    let (asked, held) = since_the_last();
    println!("captured: {asked:.2} bodies asked for, {held:.2} held at once");
    // A third of one is the table of the first words (`src/scanner/words.rs`), which
    // stays: in a tenth of the room it takes three times as long over a page.
    assert!(asked < 6.0 && held < 7.0, "{asked:.2} and {held:.2}");

    state.session().await.persist().await.unwrap();
    settled(Some(&state)).await;
    let (asked, held) = since_the_last();
    println!("saved: {asked:.2} bodies asked for, {held:.2} held at once");
    assert!(asked < 8.0 && held < 7.0, "{asked:.2} and {held:.2}");

    let mut client = TcpStream::connect(proxy).await.unwrap();
    let request = format!("GET http://{host}/stops HTTP/1.1\r\nhost: {host}\r\n\r\n");
    client.write_all(request.as_bytes()).await.unwrap();
    let mut got = Vec::new();
    while !got.ends_with(b"\r\n\r\nfunction ") {
        assert!(client.read_buf(&mut got).await.unwrap() > 0);
    }
    settled(None).await;
    let (asked, _) = since_the_last();
    assert_eq!(asked, 0.0, "bodies asked for by a length alone");
    let _ = std::fs::remove_dir_all(&data_dir);

    // The headers of a row are for as long as its session is open, and a
    // browser's are more than all the rest of it.
    let mut row = state
        .session()
        .await
        .store
        .snapshot(Some(1))
        .await
        .remove(0);
    row.request.headers[0].value = "c".repeat(BODY);
    let store = TransactionStore::new();
    let before = HELD.load(Relaxed);
    store.insert(row).await;
    let more = HELD.load(Relaxed) - before;
    assert_eq!(more, 0, "the headers are held once more");
    let found = |query: &str| ListFilters {
        query: Some(query.into()),
        search_headers: true,
        ..Default::default()
    };
    assert_eq!(store.list(&found("ccccc")).await.len(), 1);
    assert_eq!(store.list(&found("ccccd")).await.len(), 0);
}
