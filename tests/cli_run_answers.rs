//! What `sniper-cli` says of a sequence or an attack that failed, and of a
//! saved step that uses a variable nothing sets: a caller that sees only the
//! answer needs the step, the count and the reason.
use std::{path::PathBuf, sync::Arc};

use serde_json::{json, Value};
use sniper::{config::AppConfig, state::AppState};
use tokio::task::JoinHandle;
use uuid::Uuid;

struct Fixture {
    dir: PathBuf,
    api: String,
    server: JoinHandle<()>,
}

impl Fixture {
    async fn start() -> Self {
        let dir = std::env::temp_dir().join(format!("sniper-run-answers-{}", Uuid::new_v4()));
        let state = Arc::new(
            AppState::new(AppConfig {
                data_dir: dir.clone(),
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 100,
                max_transaction_entries: 100,
                body_preview_bytes: 4096,
            })
            .unwrap(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let router = sniper::api::router(state);
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        std::fs::create_dir_all(&dir).unwrap();
        Self { dir, api, server }
    }

    async fn command(&self, args: &[&str]) -> (i32, Value) {
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
            .env("SNIPER_DATA_DIR", &self.dir)
            .args(["--output", "compact", "--api", &self.api])
            .args(args)
            .output()
            .await
            .unwrap();
        let answer = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| panic!("{args:?}: {output:?}"));
        (output.status.code().unwrap(), answer)
    }

    /// Saves a sequence of one GET per path to a port that refuses, and gives
    /// its id and the answer.
    async fn create(&self, steps: &[(&str, &str)]) -> (String, Value) {
        let id = Uuid::new_v4().to_string();
        let steps: Vec<_> = steps
            .iter()
            .map(|(label, path)| {
                json!({
                    "id": Uuid::new_v4(), "label": label,
                    "request": {
                        "scheme": "http", "host": "127.0.0.1:1", "method": "GET", "path": path,
                        "headers": [], "body": "", "body_encoding": "utf8", "preview_truncated": false,
                    },
                })
            })
            .collect();
        let file = self.dir.join("sequence.json");
        let sequence = json!({ "id": id, "name": "Example", "steps": steps });
        std::fs::write(&file, sequence.to_string()).unwrap();
        let (exit, answer) = self
            .command(&[
                "sequence",
                "create",
                "--file",
                file.to_str().unwrap(),
                "--yes",
            ])
            .await;
        assert_eq!(exit, 0, "{answer}");
        (id, answer)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_run_says_which_step_of_how_many_failed_and_why() {
    let fixture = Fixture::start().await;
    let (id, _) = fixture
        .create(&[("Sign in", "/sign-in"), ("Profile", "/profile")])
        .await;
    let (exit, failed) = fixture
        .command(&["sequence", "run", "--id", &id, "--yes"])
        .await;
    assert_eq!(exit, 5, "{failed}");
    let message = failed["error"]["message"].as_str().unwrap();
    assert!(
        message
            .starts_with("sequence run failed: step 1 of 2 (\"Sign in\"): Upstream request failed"),
        "{message}"
    );
    let record = &failed["error"]["details"]["record"];
    assert_eq!(record["planned_steps"], 2);
    assert_eq!(record["step_results"].as_array().unwrap().len(), 1);

    let (_, runs) = fixture.command(&["sequence", "runs"]).await;
    let run = &runs[0];
    assert_eq!(run["status"], "failed");
    assert_eq!(
        (&run["step_count"], &run["planned_steps"]),
        (&json!(1), &json!(2))
    );
    assert_eq!(
        format!("sequence run failed: {}", run["error"].as_str().unwrap()),
        message
    );
}

// "11 of 11 requests sent" was said of an attack that could not send three.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_attack_tells_what_was_sent_from_what_was_not() {
    let fixture = Fixture::start().await;
    let file = fixture.dir.join("template.txt");
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = upstream.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(upstream, axum::Router::new()).await });
    let template = format!("GET /$payload$ HTTP/1.1\r\nHost: {host}\r\n\r\n");
    std::fs::write(&file, template).unwrap();
    let file = file.to_str().unwrap();
    let set = ["fuzzer", "set-template", "--scheme", "http", "--yes"];
    let (exit, answer) = fixture
        .command(&[&set[..], &["--request-file", file]].concat())
        .await;
    assert_eq!(exit, 0, "{answer}");
    let set = ["fuzzer", "set-payloads", "--yes"];
    let payloads = ["--payload", "a", "--payload", "b c"];
    let (exit, answer) = fixture.command(&[&set[..], &payloads].concat()).await;
    assert_eq!(exit, 0, "{answer}");

    let run = ["fuzzer", "run", "--raw-payloads", "--yes"];
    let (exit, failed) = fixture.command(&run).await;
    assert_eq!(exit, 5, "{failed}");
    assert_eq!(
        failed["error"]["message"],
        "fuzzer attack failed: 1 of 2 requests sent, 1 failed"
    );
    let id = failed["error"]["details"]["record"]["id"].as_str().unwrap();
    let (_, status) = fixture.command(&["fuzzer", "status", "--id", id]).await;
    let (_, list) = fixture.command(&["fuzzer", "list"]).await;
    for attack in [&status, &list[0]] {
        assert_eq!(attack["result_count"], 2, "{attack}");
        assert_eq!(attack["failed_count"], 1, "{attack}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_save_warns_of_a_variable_that_no_earlier_step_sets() {
    let fixture = Fixture::start().await;
    let warning = "Step 2 (\"Profile\"): no earlier step sets {{token}}.";
    // `{{7*7}}` is no name: it can be what is tested.
    let (id, saved) = fixture
        .create(&[
            ("Sign in", "/sign-in?q={{7*7}}"),
            ("Profile", "/profile?t={{token}}"),
        ])
        .await;
    assert_eq!(saved["warnings"], json!([warning]));
    let (_, kept) = fixture.command(&["sequence", "get", "--id", &id]).await;
    assert_eq!(kept["steps"].as_array().unwrap().len(), 2, "it is saved");
    assert_eq!(kept.get("warnings"), None);

    let file = fixture.dir.join("sequence.json");
    let input = json!({ "file": file }).to_string();
    let (exit, called) = fixture
        .command(&["call", "sequence.create", "--input", &input, "--yes"])
        .await;
    assert_eq!(exit, 0, "{called}");
    assert_eq!(called["warnings"], json!([warning]));

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut definition = kept;
    definition["session_id"] = saved["session_id"].clone();
    let save = |definition: Value| {
        let request = client.post(format!("{}/api/sequences", fixture.api));
        async move { request.json(&definition).send().await.unwrap() }
    };
    let answer: Value = save(definition.clone()).await.json().await.unwrap();
    assert_eq!(answer, json!({ "warnings": [warning] }));

    definition["steps"][0]["extractions"] = json!([
        { "variable_name": "token", "source": "response_header", "pattern": "X-Token" },
    ]);
    let answer = save(definition).await;
    assert_eq!(answer.status(), 204, "nothing to say");

    let (_, quiet) = fixture.create(&[("Sign in", "/sign-in")]).await;
    assert_eq!(quiet.get("warnings"), None);
}

// "failed to parse sequence JSON" was all there was, and its hint led to a
// schema that named the options and not what the file holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wrong_file_is_told_what_is_wrong_and_the_schema_shows_a_right_one() {
    let fixture = Fixture::start().await;
    let file = fixture.dir.join("input.json");
    let path = file.to_str().unwrap();
    let rules = ["capture", "auto-replace", "set", "--file", path, "--yes"];
    let sequence = ["sequence", "create", "--file", path, "--yes"];
    for (command, text, why) in [
        (
            &rules[..],
            "[{\"enabled\":true}]",
            "missing field `id` at line 1",
        ),
        (
            &rules,
            "{\"rules\":[{\"enabled\":true}]}",
            "missing field `id` at line 1",
        ),
        (&rules, "{\"enabled\":true}", "missing field `rules`"),
        (&rules, "[{]", "at line 1 column 3"),
        (&sequence, "{\"name\":\"x\"}", "missing field `id`"),
    ] {
        std::fs::write(&file, text).unwrap();
        let (exit, failed) = fixture.command(command).await;
        assert_eq!(exit, 2, "{failed}");
        assert_eq!(failed["error"]["code"], "INVALID_INPUT");
        let message = failed["error"]["message"].as_str().unwrap();
        assert!(message.contains(why), "{text}: {message}");
    }

    for (operation, command) in [
        ("capture.auto_replace.set", &rules[..]),
        ("sequence.create", &sequence),
    ] {
        let (_, schema) = fixture.command(&["schema", "input", operation]).await;
        let about = &schema["schema"]["properties"]["file"]["description"];
        let about = about.as_str().unwrap();
        let (_, example) = about.split_once("Example: ").unwrap();
        std::fs::write(&file, example).unwrap();
        let (exit, saved) = fixture.command(command).await;
        assert_eq!(exit, 0, "{saved}");
    }
}
