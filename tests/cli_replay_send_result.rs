//! `sniper-cli replay send` leaves the response in the tab it was sent from. The
//! workspace that tab is in is saved by others too, the window first of all, and
//! has a size limit. The request has gone out by the time the CLI saves, so
//! neither may cost the tab its response, nor another writer its change.
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use serde_json::{json, Value};
use sniper::{config::AppConfig, state::AppState};
use tokio::task::JoinHandle;
use uuid::Uuid;

/// What the window saves once a request has gone out, before the CLI hears of
/// it, or while the CLI reads the request it opens a tab with.
type Meanwhile = Arc<Mutex<Option<fn(&mut Value)>>>;

const LARGE: usize = 4 * 1024 * 1024;

struct Fixture {
    dir: PathBuf,
    api: String,
    upstream: String,
    meanwhile: Meanwhile,
    /// What it saves once the CLI has read the workspace.
    after_a_read: Meanwhile,
    servers: [JoinHandle<()>; 2],
}

async fn serve(app: axum::Router) -> (String, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, server)
}

async fn workspace(api: &str) -> Value {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("{api}/api/workspace-state");
    client.get(url).send().await.unwrap().json().await.unwrap()
}

async fn save_as_the_window(api: &str, change: impl FnOnce(&mut Value)) {
    let mut workspace = workspace(api).await;
    change(&mut workspace);
    workspace["client_id"] = json!("synthetic-ui");
    workspace["client_version"] = json!(Uuid::new_v4().as_u128() as u32);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("{api}/api/workspace-state");
    let saved = client.post(url).json(&workspace).send().await.unwrap();
    assert!(
        saved.status().is_success(),
        "{}",
        saved.text().await.unwrap()
    );
}

impl Fixture {
    async fn start() -> Self {
        let (upstream, upstream_server) = serve(
            axum::Router::new()
                .route("/large", axum::routing::get(|| async { "x".repeat(LARGE) }))
                .fallback(|| async { "small" }),
        )
        .await;
        let dir = std::env::temp_dir().join(format!("sniper-replay-result-{}", Uuid::new_v4()));
        let state = Arc::new(
            AppState::new(AppConfig {
                data_dir: dir.clone(),
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 100,
                max_transaction_entries: 100,
                body_preview_bytes: 2 * LARGE,
            })
            .unwrap(),
        );
        let (meanwhile, after_a_read) = (Meanwhile::default(), Meanwhile::default());
        let (hook, read_hook) = (meanwhile.clone(), after_a_read.clone());
        let (api, server) = serve(sniper::api::router(state).layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let is_read =
                    request.uri().path() == "/api/workspace-state" && request.method() == "GET";
                let hook = if is_read { &read_hook } else { &hook }.clone();
                async move {
                    let sends = ["/api/replay/send", "/api/fuzzer/attacks"]
                        .contains(&request.uri().path())
                        && request.method() == "POST"
                        || request.uri().path().starts_with("/api/transactions/")
                        || is_read;
                    let host = request.headers()["host"].to_str().unwrap().to_string();
                    let response = next.run(request).await;
                    let change = sends.then(|| hook.lock().unwrap().take()).flatten();
                    if let Some(change) = change {
                        save_as_the_window(&format!("http://{host}"), change).await;
                    }
                    response
                }
            },
        )))
        .await;
        std::fs::create_dir_all(&dir).unwrap();
        Self {
            dir,
            api: format!("http://{api}"),
            upstream,
            meanwhile,
            after_a_read,
            servers: [server, upstream_server],
        }
    }

    /// Adds a tab of the person's that asks the upstream for `path`.
    async fn open(&self, id: &str, path: &str) {
        let (host, port) = self.upstream.split_once(':').unwrap();
        let tab = json!({
            "id": id, "type": "http",
            "request_text": format!("GET {path} HTTP/1.1\r\nHost: {}\r\n\r\n", self.upstream),
            "base_request": {
                "scheme": "http", "host": self.upstream, "method": "GET", "path": path,
                "headers": [{ "name": "Host", "value": self.upstream }],
            },
            "target_scheme": "http", "target_host": host, "target_port": port,
        });
        save_as_the_window(&self.api, |workspace| {
            let tabs = workspace["replay"]["tabs"].as_array_mut().unwrap();
            let sequence = tabs.len() + 1;
            tabs.push(tab);
            tabs[sequence - 1]["sequence"] = json!(sequence);
        })
        .await;
    }

    async fn tab(&self, id: &str) -> Value {
        let workspace = workspace(&self.api).await;
        let tabs = workspace["replay"]["tabs"].as_array().unwrap();
        tabs.iter().find(|tab| tab["id"] == id).unwrap().clone()
    }

    async fn command(&self, args: &[&str]) -> Value {
        let (code, value) = self.outcome(args).await;
        assert_eq!(code, 0, "{args:?}: {value}");
        value
    }

    /// The exit code, and the answer or the error.
    async fn outcome(&self, args: &[&str]) -> (i32, Value) {
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
            .env("SNIPER_DATA_DIR", &self.dir)
            .args(["--output", "compact", "--api", &self.api])
            .args(args)
            .output()
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
            let [out, err] =
                [&output.stdout, &output.stderr].map(|text| String::from_utf8_lossy(text));
            panic!("{args:?}: {out} / {err}")
        });
        let told = value.get("data").or(value.get("error")).unwrap_or(&value);
        (output.status.code().unwrap(), told.clone())
    }

    /// A template for the upstream with one position, and one payload.
    async fn draft_an_attack(&self) {
        let file = self.dir.join("request.txt");
        let template = format!("GET /$payload$ HTTP/1.1\r\nHost: {}\r\n\r\n", self.upstream);
        std::fs::write(&file, template).unwrap();
        let set = ["fuzzer", "set-template", "--scheme", "http", "--yes"];
        let file = ["--request-file", file.to_str().unwrap()];
        self.command(&[&set[..], &file].concat()).await;
        self.command(&["fuzzer", "set-payloads", "--payload", "one", "--yes"])
            .await;
    }

    async fn requests(&self) -> Vec<Value> {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("{}/api/transactions", self.api);
        client.get(url).send().await.unwrap().json().await.unwrap()
    }

    async fn send(&self, id: &str) -> Value {
        self.command(&["replay", "send", "--tab-id", id, "--yes"])
            .await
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
async fn a_response_reaches_its_tab_though_the_window_saved_meanwhile() {
    let fixture = Fixture::start().await;
    fixture.open("sent", "/sent").await;
    fixture.open("edited", "/before").await;
    *fixture.meanwhile.lock().unwrap() = Some(|workspace| {
        workspace["replay"]["tabs"][1]["request_text"] = json!("GET /after HTTP/1.1\r\n\r\n");
    });
    let record = fixture.send("sent").await;
    assert!(fixture.meanwhile.lock().unwrap().is_none());
    assert_eq!(record["workspace_save_error"], Value::Null);

    let sent = fixture.tab("sent").await;
    assert_eq!(sent["response_record"]["id"], record["id"]);
    assert_eq!(sent["history_entries"].as_array().unwrap().len(), 1);
    let edited = fixture.tab("edited").await;
    assert_eq!(edited["request_text"], "GET /after HTTP/1.1\r\n\r\n");
}

// Several opened at once each read the workspace and saved it, and all but one
// failed with a conflict, though a new tab touches nobody else's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_opens_though_the_window_saved_meanwhile() {
    let fixture = Fixture::start().await;
    fixture.open("sent", "/sent").await;
    let id = fixture.send("sent").await["id"]
        .as_str()
        .unwrap()
        .to_string();
    *fixture.meanwhile.lock().unwrap() = Some(|workspace| {
        let mut tab = workspace["replay"]["tabs"][0].clone();
        tab["id"] = json!("theirs");
        tab["sequence"] = json!(2);
        workspace["replay"]["tab_sequence"] = json!(2);
        let tabs = workspace["replay"]["tabs"].as_array_mut().unwrap();
        tabs.push(tab);
    });
    let opened = fixture
        .command(&["replay", "open", "--transaction-id", &id, "--yes"])
        .await;
    assert!(fixture.meanwhile.lock().unwrap().is_none());
    assert_eq!(opened["sequence"], 3);
    let tabs = workspace(&fixture.api).await["replay"]["tabs"].clone();
    let ids: Vec<_> = tabs.as_array().unwrap().iter().map(|t| &t["id"]).collect();
    assert_eq!(ids, [&json!("sent"), &json!("theirs"), &opened["id"]]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_of_the_tab_while_its_request_was_out_stays() {
    let fixture = Fixture::start().await;
    fixture.open("sent", "/sent").await;
    *fixture.meanwhile.lock().unwrap() = Some(|workspace| {
        let tab = &mut workspace["replay"]["tabs"][0];
        tab["request_text"] = json!("GET /next HTTP/1.1\r\nHost: example.com\r\n\r\n");
        tab["base_request"] = Value::Null;
        tab["target_host"] = json!("example.com");
        tab["target_port"] = json!("80");
    });
    let record = fixture.send("sent").await;

    // As in the window: the edit is what the tab shows, and what was sent is in
    // the tab's own history.
    let tab = fixture.tab("sent").await;
    assert!(tab["request_text"]
        .as_str()
        .unwrap()
        .starts_with("GET /next"));
    assert_eq!(tab["base_request"], Value::Null);
    assert_eq!(tab["target_host"], "example.com");
    assert_eq!(tab["response_record"], Value::Null);
    let entry = &tab["history_entries"][0];
    assert!(entry["request_text"]
        .as_str()
        .unwrap()
        .starts_with("GET /sent"));
    assert_eq!(entry["target_host"], "127.0.0.1");
    assert_eq!(entry["response_record"]["id"], record["id"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_response_reaches_its_tab_when_the_workspace_is_nearly_full() {
    let fixture = Fixture::start().await;
    fixture.open("large", "/large").await;
    fixture.open("small", "/small").await;
    let small = fixture.send("small").await;
    fixture.send("large").await;
    // As ten sends leave it: the tab's response, and one for each in its history.
    save_as_the_window(&fixture.api, |workspace| {
        let tab = &mut workspace["replay"]["tabs"][0];
        let entry = tab["history_entries"][0].clone();
        tab["history_entries"] = json!(vec![entry; 10]);
        tab["history_index"] = json!(9);
    })
    .await;

    let record = fixture.send("large").await;
    assert_eq!(record["workspace_save_error"], Value::Null);
    let workspace = workspace(&fixture.api).await;
    let [large, other] = [0, 1].map(|index| &workspace["replay"]["tabs"][index]);
    assert_eq!(large["response_record"]["id"], record["id"]);
    let entries = large["history_entries"].as_array().unwrap();
    assert_eq!(entries.len(), 11, "every request stays");
    assert!(entries.iter().all(|entry| entry["request"].is_object()));
    let kept = entries
        .iter()
        .filter(|entry| entry["response_record"].is_object());
    assert!(kept.count() >= 8, "no more goes than has to");
    assert_eq!(other["response_record"]["id"], small["id"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_whose_tab_was_closed_meanwhile_is_not_to_be_repeated() {
    let fixture = Fixture::start().await;
    fixture.open("sent", "/sent").await;
    fixture.open("other", "/other").await;
    *fixture.meanwhile.lock().unwrap() = Some(|workspace| {
        let tabs = workspace["replay"]["tabs"].as_array_mut().unwrap();
        tabs.remove(0);
    });
    let (code, error) = fixture
        .outcome(&["replay", "send", "--tab-id", "sent", "--yes"])
        .await;
    let says = "the request was sent, but its tab does not show it: replay tab not found in this session: sent; --session-id picks another one";
    assert_eq!(
        (code, &error["code"]),
        (5, &json!("PARTIAL_APPLY")),
        "{error}"
    );
    assert_eq!(error["message"], says);
    assert_eq!(error["retryable"], false);
    let details = &error["details"];
    assert_eq!(details["workspace_save_error"], says);
    assert_eq!(details["record"]["status"], 200);
    assert_eq!(fixture.requests().await[0]["id"], details["record"]["id"]);
}

// An open window saves its layout all the time, and other tabs are sent beside
// this one. Each such save refused the send with a conflict.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_is_refused_only_when_its_own_tab_changed() {
    let fixture = Fixture::start().await;
    fixture.open("sent", "/sent").await;
    fixture.open("edited", "/before").await;
    *fixture.after_a_read.lock().unwrap() = Some(|workspace| {
        workspace["replay"]["tabs"][1]["request_text"] = json!("GET /after HTTP/1.1\r\n\r\n");
    });
    let record = fixture.send("sent").await;
    assert!(fixture.after_a_read.lock().unwrap().is_none());
    assert_eq!(
        fixture.tab("sent").await["response_record"]["id"],
        record["id"]
    );

    *fixture.after_a_read.lock().unwrap() = Some(|workspace| {
        let tab = &mut workspace["replay"]["tabs"][0];
        let text = tab["request_text"].as_str().unwrap();
        tab["request_text"] = json!(text.replace("/sent", "/changed"));
        tab["base_request"] = Value::Null;
    });
    let (code, error) = fixture
        .outcome(&["replay", "send", "--tab-id", "sent", "--yes"])
        .await;
    assert_eq!(
        (code, &error["code"]),
        (5, &json!("WORKSPACE_CONFLICT")),
        "{error}"
    );
    let message = error["message"].as_str().unwrap();
    assert!(
        message.starts_with("the tab changed while it was read, so nothing was sent"),
        "{message}"
    );
    assert_eq!(fixture.requests().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tabs_that_are_sent_at_the_same_time_each_show_their_answer() {
    let fixture = Fixture::start().await;
    let mut tabs = Vec::new();
    for at in 0..8 {
        let id = format!("tab-{at}");
        fixture.open(&id, &format!("/{at}")).await;
        tabs.push(id);
    }
    // One of them more often: its request does not change.
    let sends = tabs.iter().chain(std::iter::repeat_n(&tabs[0], 5));
    let sent = futures_util::future::join_all(sends.map(|id| async {
        let record = fixture.send(id).await;
        assert!(record["sequence"].as_u64().unwrap() > 0, "{record}");
        (id.clone(), record["id"].clone())
    }))
    .await;
    assert_eq!(fixture.requests().await.len(), 13);
    for (id, record) in sent {
        let tab = fixture.tab(&id).await;
        let entries = tab["history_entries"].as_array().unwrap();
        let mut records = entries.iter().map(|it| &it["response_record"]["id"]);
        assert!(records.any(|it| *it == record), "{id}");
        assert_eq!(entries.len(), if id == "tab-0" { 6 } else { 1 });
    }
}

// It was the number before the row had one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_gives_the_number_that_history_has() {
    let fixture = Fixture::start().await;
    fixture.open("sent", "/sent").await;
    for _ in 0..2 {
        let record = fixture.send("sent").await;
        let row = fixture.requests().await.remove(0);
        assert_eq!(row["id"], record["id"]);
        assert_eq!(row["sequence"], record["sequence"], "{record}");
        assert!(row["sequence"].as_u64().unwrap() > 0);
        let shown = fixture.tab("sent").await["response_record"]["sequence"].clone();
        assert_eq!(shown, record["sequence"]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attack_reaches_the_fuzzer_though_the_window_saved_meanwhile() {
    let fixture = Fixture::start().await;
    fixture.draft_an_attack().await;
    *fixture.meanwhile.lock().unwrap() = Some(|workspace| {
        workspace["replay"]["folded_groups"] = json!(["Later"]);
    });
    let attack = fixture.command(&["fuzzer", "run", "--yes"]).await;
    assert_eq!(attack["workspace_save_error"], Value::Null);
    let workspace = workspace(&fixture.api).await;
    assert_eq!(workspace["fuzzer"]["attack_record_id"], attack["id"]);
    assert_eq!(workspace["replay"]["folded_groups"], json!(["Later"]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attack_is_refused_only_when_its_draft_changed() {
    let fixture = Fixture::start().await;
    fixture.draft_an_attack().await;
    *fixture.after_a_read.lock().unwrap() = Some(|workspace| {
        workspace["replay"]["folded_groups"] = json!(["Later"]);
    });
    let attack = fixture.command(&["fuzzer", "run", "--yes"]).await;
    assert!(fixture.after_a_read.lock().unwrap().is_none());
    let saved = workspace(&fixture.api).await;
    assert_eq!(saved["fuzzer"]["attack_record_id"], attack["id"]);

    let changes: [fn(&mut Value); 3] = [
        |workspace| workspace["fuzzer"]["payloads_text"] = json!("two"),
        |workspace| {
            let text = workspace["fuzzer"]["request_text"].as_str().unwrap();
            let text = text.replace("GET /", "GET /other/");
            workspace["fuzzer"]["request_text"] = json!(text);
            workspace["fuzzer"]["base_request"] = Value::Null;
        },
        |workspace| {
            let options = json!({
                "attack_type": "battering_ram", "pitchfork": true, "url_encode": true,
                "concurrency": 1, "delay": "", "stop_match": "", "stop_regex": false,
            });
            workspace["fuzzer"]["options"] = options;
        },
    ];
    for change in changes {
        *fixture.after_a_read.lock().unwrap() = Some(change);
        let (code, error) = fixture.outcome(&["fuzzer", "run", "--yes"]).await;
        assert!(fixture.after_a_read.lock().unwrap().is_none());
        let told = (code, &error["code"]);
        assert_eq!(told, (5, &json!("WORKSPACE_CONFLICT")), "{error}");
        let message = error["message"].as_str().unwrap();
        let says = "the Fuzzer draft changed while it was read, so nothing was sent";
        assert!(message.starts_with(says), "{message}");
    }
    assert_eq!(fixture.requests().await.len(), 1);
}
