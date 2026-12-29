//! Read-only metadata fixtures: no runtime, captured traffic, or real user paths.
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

const SESSION_ID: &str = "00000000-0000-4000-8000-000000000001";
const PRIVATE_MARKER: &str = "synthetic-private-diagnostic";

#[derive(Clone)]
struct Reply {
    status: u16,
    content_type: &'static str,
    body: String,
    incomplete: bool,
    hold_open: bool,
}

struct MockApi {
    api: String,
    root: PathBuf,
    reply: Arc<Mutex<Reply>>,
    requests: Arc<Mutex<Vec<(String, String)>>>,
    body_release: Arc<tokio::sync::Notify>,
    server: tokio::task::JoinHandle<()>,
}

impl MockApi {
    async fn new() -> Self {
        let root = std::env::temp_dir().join(format!("sniper-read-http-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let settings = json!({
            "runtime_instance_id": Uuid::new_v4(),
            "proxy_addr": "127.0.0.1:0",
            "ui_addr": addr.to_string(),
            "data_dir": root.to_string_lossy(),
            "max_entries": 100,
            "features": ["http_capture", "session_storage", "replay"],
        })
        .to_string();
        let reply = Arc::new(Mutex::new(Reply {
            status: 503,
            content_type: "application/json",
            body: String::new(),
            incomplete: false,
            hold_open: false,
        }));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let body_release = Arc::new(tokio::sync::Notify::new());
        let server_reply = reply.clone();
        let server_requests = requests.clone();
        let server_body_release = body_release.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let byte = tokio::time::timeout(Duration::from_secs(30), stream.read_u8())
                        .await
                        .unwrap()
                        .unwrap();
                    request.push(byte);
                    assert!(request.len() < 16 * 1024);
                }
                let request = String::from_utf8(request).unwrap();
                let mut line = request.lines().next().unwrap().split_whitespace();
                let method = line.next().unwrap();
                let path = line.next().unwrap();
                server_requests
                    .lock()
                    .unwrap()
                    .push((method.to_owned(), path.to_owned()));
                assert_eq!(method, "GET");
                let reply = if path == "/api/settings" {
                    Reply {
                        status: 200,
                        content_type: "application/json",
                        body: settings.clone(),
                        incomplete: false,
                        hold_open: false,
                    }
                } else {
                    assert!(matches!(
                        path.split('?').next().unwrap(),
                        "/api/sessions"
                            | "/api/findings/count"
                            | "/api/event-log"
                            | "/api/workspace-state"
                            | "/api/transactions/retention"
                            | "/api/transactions/upstream-peer-settings"
                            | "/api/templates/scans"
                            | "/api/target/service-map"
                            | "/api/target/service-map/flow"
                            | "/api/target/service-map/evidence"
                    ));
                    server_reply.lock().unwrap().clone()
                };
                let status = reqwest::StatusCode::from_u16(reply.status).unwrap();
                let len = reply.body.len() + usize::from(reply.incomplete) * 100;
                let response = format!(
                    "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{}",
                    status, reply.content_type, reply.body
                );
                // The CLI may close an HTTP-error response without consuming it.
                let _ = stream.write_all(response.as_bytes()).await;
                if reply.hold_open {
                    server_body_release.notified().await;
                }
                let _ = stream.shutdown().await;
            }
        });
        Self {
            api: format!("http://{addr}"),
            root,
            reply,
            requests,
            body_release,
            server,
        }
    }

    fn respond(&self, status: u16, body: String, incomplete: bool) {
        *self.reply.lock().unwrap() = Reply {
            status,
            content_type: "application/json",
            body,
            incomplete,
            hold_open: false,
        };
    }

    /// As Sniper's own routes answer a request they refuse.
    fn refuse(&self, status: u16, body: &str) {
        self.respond(status, body.to_string(), false);
        self.reply.lock().unwrap().content_type = "text/plain; charset=utf-8";
    }

    async fn command(&self, operation: &str, call: bool) -> (i32, Value) {
        let (command, action) = operation.split_once('.').unwrap();
        let command = command.replace('_', "-");
        let input = if operation == "session.list" {
            json!({})
        } else {
            json!({"session_id":SESSION_ID})
        }
        .to_string();
        let args = if call {
            vec!["call", operation, "--input", &input]
        } else if operation == "session.list" {
            vec![command.as_str(), action]
        } else {
            vec![command.as_str(), action, "--session-id", SESSION_ID]
        };
        let (exit, value) = self.run(&args).await;
        let requests = std::mem::take(&mut *self.requests.lock().unwrap());
        assert_eq!(
            requests.len(),
            2,
            "no fallback reads or retries: operation={operation}, call={call}, exit={exit}, envelope={value}"
        );
        assert!(requests.iter().all(|(method, _)| method == "GET"));
        assert_eq!(requests[0].1, "/api/settings");
        let resource = match operation {
            "session.list" => "/api/sessions",
            "findings.count" => "/api/findings/count",
            "event_log.list" => "/api/event-log",
            _ => unreachable!(),
        };
        assert_eq!(requests[1].1.split('?').next().unwrap(), resource);
        for name in ["home", "codex-home", "data"] {
            assert!(!self.root.join(name).exists(), "CLI created {name}");
        }
        (exit, value)
    }

    async fn run(&self, args: &[&str]) -> (i32, Value) {
        let mut cli = tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"));
        cli.env_clear()
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("CODEX_HOME", self.root.join("codex-home"))
            .env("SNIPER_DATA_DIR", self.root.join("data"))
            .current_dir(&self.root)
            .args(["--output", "compact", "--api", &self.api])
            .args(args)
            .kill_on_drop(true);
        // Windows socket-provider DLL paths can depend on SystemRoot. Preserve
        // that OS dependency without inheriting user, API, or proxy settings.
        #[cfg(windows)]
        if let Some(system_root) = std::env::var_os("SystemRoot") {
            cli.env("SystemRoot", system_root);
        }
        let output = tokio::time::timeout(Duration::from_secs(30), cli.output())
            .await
            .expect("metadata CLI timed out")
            .unwrap();
        assert!(output.stderr.is_empty(), "{output:?}");
        assert_eq!(
            output.stdout.iter().filter(|&&byte| byte == b'\n').count(),
            1
        );
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output.status.code().unwrap(), value)
    }

    fn blocked_discovery_data(&self, name: &str) -> (PathBuf, Vec<u8>) {
        let data = self.root.join(format!("{PRIVATE_MARKER}-{name}"));
        let lock = data.join(".runtime-state.lock");
        std::fs::create_dir_all(&lock).unwrap();
        std::fs::write(lock.join("fixture"), b"preserve this directory").unwrap();
        let state = json!({
            "instance_id":Uuid::new_v4(), "proxy_addr":"127.0.0.1:0",
            "ui_addr":self.api.strip_prefix("http://").unwrap(),
            "proxy_online":false, "updated_at":"2026-10-11T00:00:00Z"
        })
        .to_string()
        .into_bytes();
        std::fs::write(data.join("runtime-state.json"), &state).unwrap();
        (data, state)
    }

    fn discovery_command(
        &self,
        data: &Path,
        call_operation: Option<&str>,
        explicit_api: bool,
    ) -> tokio::process::Command {
        let mut cli = tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"));
        cli.env_clear()
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("CODEX_HOME", self.root.join("codex-home"))
            .env("SNIPER_DATA_DIR", data)
            .current_dir(&self.root)
            .args(["--output", "compact"])
            .kill_on_drop(true);
        #[cfg(windows)]
        if let Some(system_root) = std::env::var_os("SystemRoot") {
            cli.env("SystemRoot", system_root);
        }
        if explicit_api {
            cli.args(["--api", &self.api]);
        }
        if let Some(operation) = call_operation {
            cli.args(["call", operation, "--input", "{}"]);
        } else {
            cli.args(["session", "list"]);
        }
        cli
    }
}

impl Drop for MockApi {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn assert_discovery_data_unchanged(data: &Path, state: &[u8]) {
    assert_eq!(
        std::fs::read(data.join("runtime-state.json")).unwrap(),
        state
    );
    assert_eq!(
        std::fs::read(data.join(".runtime-state.lock/fixture")).unwrap(),
        b"preserve this directory"
    );
    let mut entries: Vec<_> = std::fs::read_dir(data)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    entries.sort();
    assert_eq!(entries, [".runtime-state.lock", "runtime-state.json"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_discovery_failures_have_path_independent_recovery_guidance() {
    let mock = MockApi::new().await;
    for name in [
        "plain",
        "invalid",
        "unknown operation",
        "requires --dry-run or --yes",
        "workspace state revision conflict",
        "failed (503 Synthetic)",
    ] {
        let (data, state) = mock.blocked_discovery_data(name);
        for call in [None, Some("session.list")] {
            let output = tokio::time::timeout(
                Duration::from_secs(30),
                mock.discovery_command(&data, call, false).output(),
            )
            .await
            .expect("local discovery timed out")
            .unwrap();
            assert_eq!(output.status.code(), Some(6), "{output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let value: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(value["ok"], false);
            assert_eq!(value["operation"], "session.list");
            assert_eq!(value["schema_version"], "2026-06-22");
            assert_eq!(value["error"]["code"], "API_UNAVAILABLE");
            assert_eq!(value["error"]["retryable"], false);
            assert_eq!(value["error"]["details"], json!({}));
            assert_eq!(
                value["error"]["message"],
                "Could not read local Sniper runtime-state; no API call was sent"
            );
            let hint = value["error"]["hint"].as_str().unwrap();
            assert!(hint.contains("SNIPER_DATA_DIR"), "{value}");
            assert!(hint.contains("--api"), "{value}");
            assert!(hint.contains("Preserve"), "{value}");
            assert!(!value.to_string().contains(PRIVATE_MARKER));
            assert!(mock.requests.lock().unwrap().is_empty());
            assert_discovery_data_unchanged(&data, &state);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_api_bypasses_local_discovery_failure_without_changing_state() {
    let mock = MockApi::new().await;
    mock.respond(200, "[]".to_string(), false);
    let (data, state) = mock.blocked_discovery_data("invalid");
    for call in [None, Some("session.list")] {
        let output = tokio::time::timeout(
            Duration::from_secs(30),
            mock.discovery_command(&data, call, true).output(),
        )
        .await
        .expect("explicit API metadata read timed out")
        .unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        if call.is_some() {
            assert_eq!(value["ok"], true);
            assert_eq!(value["operation"], "session.list");
            assert_eq!(value["data"], json!([]));
        } else {
            assert_eq!(value, json!([]));
        }
        assert_eq!(
            std::mem::take(&mut *mock.requests.lock().unwrap()),
            [
                ("GET".into(), "/api/settings".into()),
                ("GET".into(), "/api/sessions".into())
            ]
        );
        assert_discovery_data_unchanged(&data, &state);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_reads_keep_their_existing_local_discovery_error_contract() {
    let mock = MockApi::new().await;
    for name in ["plain", "invalid"] {
        let (data, state) = mock.blocked_discovery_data(name);
        let output = tokio::time::timeout(
            Duration::from_secs(30),
            mock.discovery_command(&data, Some("saved.v1.session.list"), false)
                .output(),
        )
        .await
        .expect("saved read local discovery timed out")
        .unwrap();
        assert_eq!(output.status.code(), Some(5), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["ok"], false);
        assert_eq!(value["operation"], "saved.v1.session.list");
        assert_eq!(value["schema_version"], "saved.v1");
        assert_eq!(value["error"]["code"], "API_UNAVAILABLE");
        assert_eq!(value["error"]["retryable"], false);
        assert_eq!(
            value["error"]["message"],
            "Could not reach a Sniper API; no saved-data call was sent"
        );
        assert_eq!(
            value["error"]["hint"],
            "Check the selected API endpoint and that Sniper is running, then deliberately rerun this read."
        );
        assert_eq!(
            value["error"]["details"],
            json!({"outcome":"not_applied", "operation_id":null, "session_id":null})
        );
        assert!(!value.to_string().contains(PRIVATE_MARKER));
        assert!(mock.requests.lock().unwrap().is_empty());
        assert_discovery_data_unchanged(&data, &state);
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_discovery_output_failure_does_not_reveal_source_paths() {
    let mock = MockApi::new().await;
    let (data, state) = mock.blocked_discovery_data("invalid");
    for call in [None, Some("session.list")] {
        let mut cli = mock.discovery_command(&data, call, false);
        cli.stdout(std::process::Stdio::from(
            std::fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .unwrap(),
        ))
        .stderr(std::process::Stdio::piped());
        let output = tokio::time::timeout(
            Duration::from_secs(30),
            cli.spawn().unwrap().wait_with_output(),
        )
        .await
        .expect("local discovery output failure timed out")
        .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("failed to write JSON error output"),
            "{stderr}"
        );
        assert!(stderr.contains("original error"), "{stderr}");
        assert!(
            stderr.contains("Could not read local Sniper runtime-state"),
            "{stderr}"
        );
        assert!(!stderr.contains(PRIVATE_MARKER), "{stderr}");
        assert!(!stderr.contains(".runtime-state.lock"), "{stderr}");
        assert!(mock.requests.lock().unwrap().is_empty());
        assert_discovery_data_unchanged(&data, &state);
    }
}

fn assert_http_error(status: u16, operation: &str, result: &(i32, Value)) {
    let (exit, value) = result;
    assert_eq!(*exit, if status >= 500 { 6 } else { 5 });
    assert_eq!(value["ok"], false);
    assert_eq!(value["operation"], operation);
    assert_eq!(value["schema_version"], "2026-06-22");
    assert_eq!(value["error"]["code"], "HTTP_STATUS_ERROR");
    assert_eq!(value["error"]["retryable"], status >= 500);
    assert_eq!(value["error"]["details"], json!({"status":status}));
    assert!(value["error"]["hint"].is_null());
    assert_eq!(
        value["error"]["message"],
        format!(
            "API read failed ({})",
            reqwest::StatusCode::from_u16(status).unwrap()
        )
    );
    assert!(!value.to_string().contains(PRIVATE_MARKER));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn actual_read_status_wins_over_server_diagnostic_words() {
    let mock = MockApi::new().await;
    for status in [400, 409, 503] {
        for diagnostic in [
            "requires --dry-run or --yes",
            "unknown operation",
            "is not responding",
            "workspace state revision conflict",
            "failed (599 Synthetic)",
            "invalid input",
        ] {
            mock.respond(
                status,
                json!({"error":format!("{PRIVATE_MARKER}: {diagnostic}")}).to_string(),
                false,
            );
            for operation in ["session.list", "findings.count", "event_log.list"] {
                let direct = mock.command(operation, false).await;
                let called = mock.command(operation, true).await;
                assert_http_error(status, operation, &direct);
                assert_eq!(direct, called);
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn error_body_shape_and_additive_fields_do_not_affect_status_or_leak() {
    let mock = MockApi::new().await;
    for status in [404, 503] {
        for body in [
            String::new(),
            format!("plain {PRIVATE_MARKER}"),
            format!("{{invalid JSON {PRIVATE_MARKER}"),
            json!({
                "error":PRIVATE_MARKER,
                "session_id":SESSION_ID,
                "owner_session_id":SESSION_ID,
                "future_field":{"diagnostic":PRIVATE_MARKER},
            })
            .to_string(),
        ] {
            mock.respond(status, body, false);
            let direct = mock.command("session.list", false).await;
            let called = mock.command("session.list", true).await;
            assert_http_error(status, "session.list", &direct);
            assert_eq!(direct, called);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incomplete_error_bodies_still_use_received_http_status() {
    let mock = MockApi::new().await;
    for status in [400, 503] {
        mock.respond(status, PRIVATE_MARKER.to_string(), true);
        let direct = mock.command("session.list", false).await;
        let called = mock.command("session.list", true).await;
        assert_http_error(status, "session.list", &direct);
        assert_eq!(direct, called);
    }
}

// "API read failed (400 Bad Request)" named no field, though the server had
// said which one was wrong and what it takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_read_says_the_sentence_the_server_wrote_and_no_other_body() {
    let mock = MockApi::new().await;
    let refusal = "invalid status_range filter: 40O (expected a class such as 4xx)";
    for reason in [
        refusal,
        "workspace state revision conflict: unknown operation",
    ] {
        mock.refuse(400, reason);
        let direct = mock.command("session.list", false).await;
        let called = mock.command("session.list", true).await;
        assert_eq!(direct, called);
        assert_eq!(direct.0, 5);
        let error = &direct.1["error"];
        assert_eq!(error["code"], "HTTP_STATUS_ERROR");
        assert_eq!(error["details"], json!({"status":400}));
        let message = format!("API read failed (400 Bad Request): {reason}");
        assert_eq!(error["message"], message);
    }

    // A failure of the server can quote anything, and what is long or has
    // lines is no sentence of a route.
    for (status, body) in [
        (503, PRIVATE_MARKER.to_string()),
        (400, format!("GET / HTTP/1.1\nCookie: {PRIVATE_MARKER}")),
        (400, format!("{PRIVATE_MARKER} ").repeat(100)),
        (400, " ".to_string()),
    ] {
        mock.refuse(status, &body);
        let result = mock.command("session.list", false).await;
        assert_http_error(status, "session.list", &result);
    }
    for hold_open in [false, true] {
        mock.refuse(400, PRIVATE_MARKER);
        mock.reply.lock().unwrap().incomplete = true;
        mock.reply.lock().unwrap().hold_open = hold_open;
        let result = mock.command("session.list", false).await;
        mock.body_release.notify_one();
        assert_http_error(400, "session.list", &result);
    }
}

// A wrong session ID was "The selected API does not draw flows; update the app
// to use this feature", and "Saved tab read was rejected" named no reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_is_not_there_is_no_older_app() {
    let mock = MockApi::new().await;
    let token = format!("v1.{SESSION_ID}.{SESSION_ID}.1.{SESSION_ID}.{SESSION_ID}");
    let origin = "https://example.com";
    let commands: [&[&str]; 8] = [
        &["scope", "service-map"],
        &["scope", "service-map", "flow", "--origin", origin],
        &["scope", "service-map-evidence", "--evidence-id", &token],
        &["capture", "http", "retention", "get"],
        &["capture", "http", "retention", "set", "--off", "--yes"],
        &["capture", "http", "upstream-peer", "get"],
        &["replay", "close", "--tab-id", "tab-1", "--yes"],
        &["templates", "scan", "list"],
    ];
    let gone = format!("There is no session {SESSION_ID}.");
    for command in commands {
        let args = [command, &["--session-id", SESSION_ID]].concat();
        // These routes have their own words, in a JSON object.
        let by_json = command[0] == "templates";
        let gone = if by_json { "Session not found." } else { &gone };
        if by_json {
            mock.respond(404, json!({ "error": gone }).to_string(), false);
        } else {
            mock.refuse(404, gone);
        }
        let (exit, value) = mock.run(&args).await;
        assert_eq!(exit, 5, "{command:?}: {value}");
        assert_eq!(value["error"]["code"], "HTTP_STATUS_ERROR", "{command:?}");
        assert_eq!(
            value["error"]["message"],
            format!("API read failed (404 Not Found): {gone}"),
            "{command:?}"
        );
        // Whatever else a 404 has to say stays out, as it did.
        if !by_json {
            mock.refuse(404, &format!("There is no session {PRIVATE_MARKER}."));
            let (_, value) = mock.run(&args).await;
            assert!(!value.to_string().contains(PRIVATE_MARKER), "{value}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn error_headers_finish_before_an_unreleased_body() {
    let mock = MockApi::new().await;
    for status in [400, 503] {
        mock.respond(status, String::new(), true);
        mock.reply.lock().unwrap().hold_open = true;
        for call in [false, true] {
            // The server cannot finish the advertised body until after this
            // bounded CLI call returns; no sleeps or production timeout changes.
            let result = mock.command("session.list", call).await;
            mock.body_release.notify_one();
            assert_http_error(status, "session.list", &result);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn successful_status_with_invalid_or_incomplete_json_keeps_decode_contract() {
    let mock = MockApi::new().await;
    for (body, incomplete) in [
        (format!("{{invalid JSON {PRIVATE_MARKER}"), false),
        (format!("[{{\"name\":\"{PRIVATE_MARKER}\"}}]"), false),
        ("[]".to_owned(), true),
    ] {
        mock.respond(200, body, incomplete);
        let direct = mock.command("session.list", false).await;
        let called = mock.command("session.list", true).await;
        assert_eq!(direct, called);
        assert_eq!(direct.0, 1);
        assert_eq!(direct.1["error"]["code"], "CLI_ERROR");
        assert_eq!(direct.1["error"]["retryable"], false);
        assert_eq!(direct.1["error"]["details"], json!({}));
        assert_eq!(
            direct.1["error"]["message"],
            "failed to decode JSON response from /api/sessions"
        );
        assert!(!direct.1.to_string().contains(PRIVATE_MARKER));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn successful_metadata_still_accepts_harmless_additive_fields() {
    let mock = MockApi::new().await;
    mock.respond(
        200,
        json!({"count":0,"future_field":{"fixture":true}}).to_string(),
        false,
    );
    let direct = mock.command("findings.count", false).await;
    let called = mock.command("findings.count", true).await;
    assert_eq!(direct.0, 0);
    assert_eq!(called.0, 0);
    assert_eq!(direct.1, json!({"count":0}));
    assert_eq!(called.1["data"], direct.1);
    assert_eq!(called.1["meta"]["session_id"], SESSION_ID);
}
