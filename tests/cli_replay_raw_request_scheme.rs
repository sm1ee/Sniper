//! A raw request handed to `sniper-cli replay` names no scheme of its own, so the
//! scheme given on the command line has to become the request's scheme. Left at the
//! parser's default (or at the scheme of the placeholder `replay open` starts from),
//! `--scheme http` reads as a target override, which the server refuses outright
//! when the request's host is an IP address: plain-HTTP replay to `127.0.0.1` or any
//! other address could not be set up from the CLI at all. The Fuzzer template takes
//! a raw request the same way.
use std::{path::Path, path::PathBuf, sync::Arc};

use serde_json::Value;
use sniper::{config::AppConfig, state::AppState};
use tokio::task::JoinHandle;
use uuid::Uuid;

async fn command(dir: &Path, api: &str, args: &[&str]) -> (bool, Value) {
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
        .env("SNIPER_DATA_DIR", dir)
        .args(["--output", "compact", "--api", api])
        .args(args)
        .output()
        .await
        .unwrap();
    let value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "invalid CLI JSON: {} / {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.success(), value)
}

fn tab_id(value: &Value) -> String {
    let tab = value.get("data").unwrap_or(value);
    tab["id"].as_str().expect("tab id").to_string()
}

struct Fixture {
    dir: PathBuf,
    api: String,
    upstream_port: u16,
    servers: [JoinHandle<()>; 2],
}

impl Fixture {
    /// Sniper's API and a plain-HTTP upstream on an IP address.
    async fn start(name: &str) -> Self {
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let upstream_app = axum::Router::new().fallback(|| async { "plain-http-upstream" });
        let upstream_server = tokio::spawn(async move {
            axum::serve(upstream, upstream_app).await.unwrap();
        });

        let dir = std::env::temp_dir().join(format!("sniper-{name}-{}", Uuid::new_v4()));
        let state = Arc::new(
            AppState::new(AppConfig {
                data_dir: dir.clone(),
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 100,
                max_transaction_entries: 100,
                body_preview_bytes: 1024,
            })
            .unwrap(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let app = sniper::api::router(state.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        std::fs::create_dir_all(&dir).unwrap();
        Self {
            dir,
            api,
            upstream_port,
            servers: [server, upstream_server],
        }
    }

    fn request_file(&self, path: &str) -> String {
        let file = self.dir.join("raw-request.txt");
        std::fs::write(
            &file,
            format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                self.upstream_port
            ),
        )
        .unwrap();
        file.to_str().unwrap().to_string()
    }

    async fn command(&self, args: &[&str]) -> (bool, Value) {
        command(&self.dir, &self.api, args).await
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for server in &self.servers {
            server.abort();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_raw_request_follows_the_cli_scheme_on_an_ip_address_host() {
    let fixture = Fixture::start("replay-scheme").await;
    let request_file = fixture.request_file("/raw");
    let port = fixture.upstream_port.to_string();
    let target = [
        "--request-file",
        &request_file,
        "--scheme",
        "http",
        "--host",
        "127.0.0.1",
        "--port",
        &port,
        "--yes",
    ];

    // Opened straight from the file.
    let mut open = vec!["replay", "open"];
    open.extend(target);
    let (ok, opened) = fixture.command(&open).await;
    assert!(ok, "{opened}");
    let opened_tab = tab_id(&opened);

    // Opened as a placeholder first, then filled in, the way an agent drives it.
    let (ok, placeholder) = fixture.command(&["replay", "open", "--yes"]).await;
    assert!(ok, "{placeholder}");
    let filled_tab = tab_id(&placeholder);
    let mut update = vec!["replay", "update", "--tab-id", &filled_tab];
    update.extend(target);
    let (ok, filled) = fixture.command(&update).await;
    assert!(ok, "{filled}");

    for tab in [&opened_tab, &filled_tab] {
        let (ok, sent) = fixture
            .command(&["replay", "send", "--tab-id", tab, "--yes"])
            .await;
        assert!(ok, "{sent}");
        assert!(
            sent.to_string().contains("plain-http-upstream"),
            "the replay reached the plain-HTTP upstream: {sent}"
        );
    }
}

/// With a server given, `Host` is only text: none, an empty one and one that is
/// no server are what a test of `Host` sends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_to_a_given_server_needs_no_host() {
    let fixture = Fixture::start("replay-no-host").await;
    let port = fixture.upstream_port.to_string();
    let to_it = ["--host", "http://127.0.0.1", "--port", &port, "--yes"];
    let file = fixture.dir.join("request.txt");
    let file = file.to_str().unwrap();
    for host in ["", "Host:\r\n", "Host: evil.example/@127.0.0.1\r\n"] {
        std::fs::write(file, format!("GET /raw HTTP/1.1\r\n{host}\r\n")).unwrap();
        let (ok, placeholder) = fixture.command(&["replay", "open", "--yes"]).await;
        assert!(ok, "{placeholder}");
        let filled = tab_id(&placeholder);
        for start in [
            vec!["replay", "open"],
            vec!["replay", "update", "--tab-id", &filled],
        ] {
            let args = [&start[..], &["--request-file", file], &to_it].concat();
            let (ok, tab) = fixture.command(&args).await;
            assert!(ok, "{host:?} {start:?}: {tab}");
            let (ok, sent) = fixture
                .command(&["replay", "send", "--tab-id", &tab_id(&tab), "--yes"])
                .await;
            assert!(
                ok && sent.to_string().contains("plain-http-upstream"),
                "{host:?} {start:?}: {sent}"
            );
        }
    }
    // Without a server there is nowhere to send it.
    std::fs::write(file, "GET /raw HTTP/1.1\r\n\r\n").unwrap();
    let (ok, refused) = fixture
        .command(&["replay", "open", "--request-file", file, "--yes"])
        .await;
    assert!(!ok && refused.to_string().contains("missing a Host header"));
}

/// The URL in a request line names where the request is to go. The `Host` of a
/// request does not: a tab keeps its target under another one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_file_with_a_whole_url_moves_the_tab_to_it() {
    let fixture = Fixture::start("replay-whole-url").await;
    let named = format!("127.0.0.1:{}", fixture.upstream_port);
    let file = fixture.dir.join("request.txt");
    let file = file.to_str().unwrap();
    std::fs::write(file, format!("GET /raw HTTP/1.1\r\nHost: {named}\r\n\r\n")).unwrap();
    let open = [
        "replay",
        "open",
        "--request-file",
        file,
        "--scheme",
        "http",
        "--host",
        "127.0.0.1",
        "--port",
        "9",
        "--yes",
    ];
    let (ok, opened) = fixture.command(&open).await;
    assert!(ok, "{opened}");
    let tab = tab_id(&opened);

    for (target, options, port) in [
        ("/raw".to_string(), vec![], "9".to_string()),
        (
            format!("http://{named}/raw"),
            vec![],
            fixture.upstream_port.to_string(),
        ),
        (
            format!("http://{named}/raw"),
            vec!["--port", "9"],
            "9".to_string(),
        ),
    ] {
        std::fs::write(
            file,
            format!("GET {target} HTTP/1.1\r\nHost: {named}\r\n\r\n"),
        )
        .unwrap();
        let mut update = vec!["replay", "update", "--tab-id", &tab, "--request-file", file];
        update.extend(&options);
        update.push("--yes");
        let (ok, updated) = fixture.command(&update).await;
        assert!(ok, "{updated}");
        let updated = updated.get("data").unwrap_or(&updated);
        assert_eq!(
            updated["target_port"], port,
            "{target} {options:?}: {updated}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fuzzer_template_follows_the_cli_scheme_on_an_ip_address_host() {
    let fixture = Fixture::start("fuzzer-scheme").await;
    let request_file = fixture.request_file("/fuzz/$payload$");
    let (ok, set) = fixture
        .command(&[
            "fuzzer",
            "set-template",
            "--request-file",
            &request_file,
            "--scheme",
            "http",
            "--yes",
        ])
        .await;
    assert!(ok, "{set}");
    let (ok, payloads) = fixture
        .command(&["fuzzer", "set-payloads", "--payload", "one", "--yes"])
        .await;
    assert!(ok, "{payloads}");
    let (ok, run) = fixture.command(&["fuzzer", "run", "--yes"]).await;
    assert!(ok, "{run}");
    let attack = run.get("data").unwrap_or(&run);
    assert_eq!(
        attack["results"][0]["status"], 200,
        "the attack reached the plain-HTTP upstream: {run}"
    );
}

/// As `a_request_to_a_given_server_needs_no_host`, for the Fuzzer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fuzzer_template_for_a_given_server_needs_no_host() {
    let fixture = Fixture::start("fuzzer-no-host").await;
    let port = fixture.upstream_port.to_string();
    let to_it = ["--host", "http://127.0.0.1", "--port", &port];
    let file = fixture.dir.join("request.txt");
    let file = file.to_str().unwrap();
    let set = ["fuzzer", "set-template", "--request-file", file, "--yes"];
    // Without a server there is nowhere to send it.
    std::fs::write(file, "GET /$payload$ HTTP/1.1\r\n\r\n").unwrap();
    let (ok, refused) = fixture.command(&set).await;
    assert!(!ok && refused.to_string().contains("missing a Host header"));

    let payloads = ["fuzzer", "set-payloads", "--payload", "one", "--yes"];
    let (ok, kept) = fixture.command(&payloads).await;
    assert!(ok, "{kept}");
    for host in ["", "Host:\r\n", "Host: evil.example/@127.0.0.1\r\n"] {
        for body in ["", "a=$payload$"] {
            let text = format!("POST /$payload$ HTTP/1.1\r\n{host}\r\n{body}");
            std::fs::write(file, text).unwrap();
            // The second time, the draft has the server.
            for server in [&to_it[..], &[]] {
                let (ok, draft) = fixture.command(&[&set[..], server].concat()).await;
                assert!(ok, "{host:?} {server:?}: {draft}");
                let (ok, run) = fixture.command(&["fuzzer", "run", "--yes"]).await;
                let attack = run.get("data").unwrap_or(&run);
                assert!(
                    ok && attack["results"][0]["status"] == 200,
                    "{host:?} {server:?}: {run}"
                );
            }
        }
    }
}
