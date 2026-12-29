//! What `sniper-cli` says of a sequence or an attack that failed, and of a
//! saved step that uses a variable nothing sets: a caller that sees only the
//! answer needs the step, the count and the reason.
use std::{path::PathBuf, sync::Arc};

use axum::response::IntoResponse;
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
        Self::behind(|api| api).await
    }

    /// The API as `changed` lets it through.
    async fn behind(changed: fn(axum::Router) -> axum::Router) -> Self {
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
        let router = changed(sniper::api::router(state));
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

    /// Makes a template with one position, sent to `target`, and its payloads.
    async fn prepare_attack(&self, target: axum::Router, payloads: &[&str]) {
        let file = self.dir.join("template.txt");
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = upstream.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(upstream, target).await });
        let template = format!("GET /$payload$ HTTP/1.1\r\nHost: {host}\r\n\r\n");
        std::fs::write(&file, template).unwrap();
        let file = file.to_str().unwrap();
        let set = ["fuzzer", "set-template", "--scheme", "http", "--yes"];
        let (exit, answer) = self
            .command(&[&set[..], &["--request-file", file]].concat())
            .await;
        assert_eq!(exit, 0, "{answer}");
        let set = ["fuzzer", "set-payloads", "--yes"];
        let payloads: Vec<_> = payloads.iter().flat_map(|it| ["--payload", it]).collect();
        let (exit, answer) = self.command(&[&set[..], &payloads].concat()).await;
        assert_eq!(exit, 0, "{answer}");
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
    fixture
        .prepare_attack(axum::Router::new(), &["a", "b\rc"])
        .await;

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

const PARTLY: &str =
    "This operation may have partially applied; inspect current state before retrying.";

// Each typing error said that it may have partially applied, and whoever reads
// that each time does not look where it is true.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_server_refuses_is_not_said_to_be_applied_in_part() {
    let fixture = Fixture::start().await;
    let slow = axum::Router::new().fallback(|| async {
        tokio::time::sleep(std::time::Duration::from_secs(600)).await;
    });
    fixture.prepare_attack(slow, &["a"]).await;
    let run = ["fuzzer", "run", "--async", "--yes"];
    let nobody = Uuid::new_v4().to_string();
    let forward = ["capture", "intercept", "forward", "--yes", "--id"];
    for (args, status, why) in [
        (
            [&run[..], &["--stop-on-regex", "("]].concat(),
            400,
            "not a valid regex",
        ),
        ([&forward[..], &[&nobody]].concat(), 404, "404"),
        (run.to_vec(), 0, ""),
        (run.to_vec(), 409, "already running"),
    ] {
        let (exit, answer) = fixture.command(&args).await;
        if status == 0 {
            assert_eq!(exit, 0, "{answer}");
            continue;
        }
        let error = &answer["error"];
        assert_eq!(error["details"]["status"], status, "{answer}");
        assert!(error["message"].as_str().unwrap().contains(why), "{answer}");
        assert_eq!(error["hint"], Value::Null, "{answer}");
    }
}

/// A script waits again after this one, and stops after any other failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_that_runs_out_of_time_is_told_from_a_failure() {
    let fixture = Fixture::start().await;
    for (queue, what) in [("intercept", "request"), ("response-intercept", "response")] {
        let wait = ["capture", queue, "wait", "--timeout", "1"];
        let (exit, answer) = fixture.command(&wait).await;
        let error = &answer["error"];
        assert_eq!((exit, &error["code"]), (1, &json!("TIMEOUT")), "{answer}");
        assert_eq!(error["retryable"], true);
        let says = format!("no {what} was intercepted within 1s");
        assert_eq!(error["message"], says);
    }
}

/// `--session-id` was forgotten, and what it names is there, in another one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_of_another_session_is_said_to_be_missing_in_this_one() {
    let fixture = Fixture::start().await;
    let create = ["session", "create", "--name", "beside", "--no-activate"];
    let (_, beside) = fixture.command(&[&create[..], &["--yes"]].concat()).await;
    let beside = beside["id"].as_str().unwrap();
    let open = ["replay", "open", "--session-id", beside, "--yes"];
    let (exit, tab) = fixture.command(&open).await;
    assert_eq!(exit, 0, "{tab}");
    let tab = tab["id"].as_str().unwrap();
    for act in [
        &["replay", "send"][..],
        &["replay", "update", "--group", "a"],
    ] {
        let act = [act, &["--tab-id", tab, "--yes"]].concat();
        let (exit, answer) = fixture.command(&act).await;
        let error = &answer["error"];
        assert_eq!((exit, &error["code"]), (2, &json!("INVALID_INPUT")));
        let says =
            format!("replay tab not found in this session: {tab}; --session-id picks another one");
        assert_eq!(error["message"], says);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attack_whose_end_cannot_be_read_is_said_to_be_started() {
    let fixture = Fixture::behind(|api| {
        let gone = |request: axum::extract::Request, next: axum::middleware::Next| async move {
            let path = request.uri().path();
            if request.method() == "GET" && path.starts_with("/api/fuzzer/attacks/") {
                return axum::http::StatusCode::NOT_FOUND.into_response();
            }
            next.run(request).await
        };
        api.layer(axum::middleware::from_fn(gone))
    })
    .await;
    fixture.prepare_attack(axum::Router::new(), &["a"]).await;
    let (exit, answer) = fixture.command(&["fuzzer", "run", "--yes"]).await;
    assert_eq!(exit, 5, "{answer}");
    let error = &answer["error"];
    assert_eq!(error["hint"], PARTLY, "{answer}");
    let (_, list) = fixture.command(&["fuzzer", "list"]).await;
    assert_eq!(error["details"]["attack_id"], list[0]["id"], "{answer}");
}

// Marking a value in the body of a captured request made its right
// Content-Length a wrong one, and the template before it stayed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_template_keeps_its_content_length() {
    let fixture = Fixture::start().await;
    let file = fixture.dir.join("template.txt");
    let set = async |length: usize, body: &str| {
        let template = format!(
            "POST /login HTTP/1.1\r\nHost: example.com\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {length}\r\n\r\n{body}"
        );
        std::fs::write(&file, &template).unwrap();
        let file = file.to_str().unwrap();
        let set = ["fuzzer", "set-template", "--request-file", file, "--yes"];
        let (exit, answer) = fixture.command(&set).await;
        (exit, answer, template)
    };
    for (length, body) in [
        (24, "user=alice&password=wron"),
        (24, "user=alice&password=§wron§"),
        // Counted with its marks, as it had to be.
        (28, "user=alice&password=§wron§"),
        (20, "user=alice&password=$payload$"),
        // A wrong one is sent as it is written, and a note on the row says so.
        (23, "user=alice&password=wron"),
    ] {
        let (exit, answer, template) = set(length, body).await;
        assert_eq!(exit, 0, "{answer}");
        assert_eq!(answer["request_text"], json!(template));
        assert_eq!(answer["base_request"]["body"], body);
    }
}

// Only `status` said that an attack ran or was stopped. The others said that it
// was completed, so a script went on with 1 of 3 results.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_command_has_the_same_word_for_where_an_attack_is() {
    let fixture = Fixture::start().await;
    let waits = || async { std::future::pending::<&str>().await };
    let target = axum::Router::new()
        .route("/a", axum::routing::get(|| async { "found" }))
        .route("/b", axum::routing::get(waits));
    fixture.prepare_attack(target, &["a", "b", "c"]).await;

    let run = ["fuzzer", "run", "--async", "--yes"];
    let (exit, started) = fixture.command(&run).await;
    assert_eq!(exit, 0, "{started}");
    let started = &started["attack"];
    assert_eq!(started["status"], "running", "{started}");
    assert_eq!(started.get("completed_at"), None, "{started}");
    let id = started["id"].as_str().unwrap();
    let answers = || async {
        let (_, list) = fixture.command(&["fuzzer", "list"]).await;
        let (_, results) = fixture.command(&["fuzzer", "results", "--id", id]).await;
        let odd = ["fuzzer", "results", "--id", id, "--sort", "odd"];
        let (_, odd) = fixture.command(&odd).await;
        let (_, status) = fixture.command(&["fuzzer", "status", "--id", id]).await;
        [list[0].clone(), results, odd, status]
    };
    for answer in answers().await {
        assert_eq!(answer["status"], "running", "{answer}");
        assert_eq!(answer.get("completed_at"), None, "{answer}");
    }

    let stop = ["fuzzer", "stop", "--id", id, "--yes"];
    let (exit, stopped) = fixture.command(&stop).await;
    assert_eq!((exit, &stopped["status"]), (0, &json!("stopped")));
    for answer in answers().await {
        assert_eq!(answer["status"], "stopped", "{answer}");
        assert!(answer["completed_at"].is_string(), "{answer}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_results_of_an_attack_begin_with_the_odd_one_when_asked() {
    let fixture = Fixture::start().await;
    let target = axum::Router::new().route("/c", axum::routing::get(|| async { "found" }));
    fixture
        .prepare_attack(target, &["a", "b", "c", "d", "e", "f"])
        .await;
    let (exit, run) = fixture.command(&["fuzzer", "run", "--yes"]).await;
    assert_eq!(exit, 0, "{run}");
    let id = run["id"].as_str().unwrap();
    let payloads = |answer: &Value| -> String {
        let results = answer["results"].as_array().unwrap();
        let payloads = results.iter().map(|it| it["payload"].as_str().unwrap());
        payloads.collect()
    };

    let results = ["fuzzer", "results", "--id", id];
    let (exit, plain) = fixture.command(&results).await;
    assert_eq!(exit, 0, "{plain}");
    assert_eq!(payloads(&plain), "abcdef");
    assert_eq!(plain.get("odd"), None);
    assert_eq!(plain["results"][0].get("odd"), None);

    let sorted = [&results[..], &["--sort", "odd"]].concat();
    let input = json!({ "id": id, "sort": "odd" }).to_string();
    let called = ["call", "fuzzer.results", "--input", &input];
    for command in [&sorted[..], &called] {
        let (exit, answer) = fixture.command(command).await;
        assert_eq!(exit, 0, "{answer}");
        let odd = answer.get("data").unwrap_or(&answer);
        // A busy machine makes the time of another far from the rest as well.
        assert_eq!(payloads(odd)[..1], *"c", "{odd}");
        let numbers = odd["results"].as_array().unwrap().iter();
        let numbers: Vec<_> = numbers.map(|it| it["odd"].as_u64().unwrap()).collect();
        assert!(numbers[0] > 2 * numbers[1], "{numbers:?}");
        assert_eq!(numbers.len(), 6);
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

    for (operation, command, tells) in [
        (
            "capture.auto_replace.set",
            &rules[..],
            "conditional_enabled is whether it is on",
        ),
        ("sequence.create", &sequence, "{{token}}"),
    ] {
        let (_, schema) = fixture.command(&["schema", "input", operation]).await;
        let about = &schema["schema"]["properties"]["file"]["description"];
        let about = about.as_str().unwrap();
        assert!(about.contains(tells), "{about}");
        let (_, example) = about.split_once("Example: ").unwrap();
        std::fs::write(&file, example).unwrap();
        let (exit, saved) = fixture.command(command).await;
        assert_eq!(exit, 0, "{saved}");
    }
}

// A binary body is kept as Base64, so the text of its template is a new one,
// with a space after each colon.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_template_of_a_binary_request_adds_no_space_after_a_colon() {
    let fixture = Fixture::start().await;
    fixture.prepare_attack(axum::Router::new(), &["one"]).await;
    let (_, draft) = fixture
        .command(&["fuzzer", "set-payloads", "--payload", "one", "--yes"])
        .await;
    let text = draft["request_text"].as_str().unwrap().trim_end();
    let text = text.replace("Host: ", "Host:") + "\r\nX-A:1\r\nX-B: 2\r\n\r\n";
    let file = fixture.dir.join("binary.txt");
    std::fs::write(&file, [text.as_bytes(), b"\xff\xfe"].concat()).unwrap();
    let set = ["fuzzer", "set-template", "--scheme", "http", "--yes"];
    let set = [&set[..], &["--request-file", file.to_str().unwrap()]].concat();
    let (exit, draft) = fixture.command(&set).await;
    assert_eq!(exit, 0, "{draft}");
    let (exit, record) = fixture.command(&["fuzzer", "run", "--yes"]).await;
    assert_eq!(exit, 0, "{record}");
    let row = record["results"][0]["transaction_id"].as_str().unwrap();
    let (_, row) = fixture
        .command(&["capture", "http", "get", "--id", row])
        .await;
    let notes = row["notes"].as_array().unwrap();
    let note = "Sent with no space after the colon: Host, X-A.";
    assert!(notes.iter().any(|it| it == note), "{notes:?}");
}

// Two files are a list for each position. A run without a type then sends them
// as they were given, not the first list into both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_for_each_position_is_sent_line_by_line() {
    let fixture = Fixture::start().await;
    fixture.prepare_attack(axum::Router::new(), &["one"]).await;
    let (_, draft) = fixture
        .command(&["fuzzer", "set-payloads", "--payload", "one", "--yes"])
        .await;
    let request = draft["request_text"].as_str().unwrap();
    let template = fixture.dir.join("two.txt");
    std::fs::write(&template, request.replace("/$payload$", "/§a§/§b§")).unwrap();
    let set = [
        "fuzzer",
        "set-template",
        "--scheme",
        "http",
        "--yes",
        "--request-file",
    ];
    let set = [&set[..], &[template.to_str().unwrap()]].concat();
    assert_eq!(fixture.command(&set).await.0, 0);

    let paths = |attack: &serde_json::Value| -> Vec<String> {
        let results = attack["results"].as_array().unwrap().iter();
        results
            .map(|it| it["payload"].as_str().unwrap().to_string())
            .collect()
    };
    // The draft of one list goes on as it was.
    let (_, record) = fixture.command(&["fuzzer", "run", "--yes"]).await;
    assert_eq!(paths(&record), ["one"], "{record}");
    assert_eq!(record.get("pitchfork"), None);

    let mut set = vec!["fuzzer", "set-payloads", "--yes"];
    let files = [("users", "ann\nben\nzoe\n"), ("passwords", "pw1\npw2")];
    let files = files.map(|(name, text)| {
        let file = fixture.dir.join(name);
        std::fs::write(&file, text).unwrap();
        file.to_str().unwrap().to_string()
    });
    files.iter().for_each(|file| set.extend(["--file", file]));
    let (exit, draft) = fixture.command(&set).await;
    assert_eq!((exit, &draft["options"]["pitchfork"]), (0, &json!(true)));
    assert_eq!(draft["options"]["attack_type"], "battering_ram");

    let (exit, record) = fixture.command(&["fuzzer", "run", "--yes"]).await;
    assert_eq!(exit, 0, "{record}");
    assert_eq!(paths(&record), ["ann\npw1", "ben\npw2"], "{record}");
    assert_eq!(
        (&record["pitchfork"], &record["planned"]),
        (&json!(true), &json!(2))
    );
    assert_eq!(
        record["shortest_list"],
        "The list of position 2 ends first, after 2 payloads."
    );
    let (_, rows) = fixture
        .command(&["capture", "http", "list", "--limit", "2"])
        .await;
    let sent = rows.to_string();
    assert!(
        sent.contains("/ann/pw1") && sent.contains("/ben/pw2"),
        "{sent}"
    );
    // A list more than there are positions was left out without a word.
    let more = [&set[..], &["--file", files[0].as_str()]].concat();
    assert_eq!(fixture.command(&more).await.0, 0);
    let (exit, refused) = fixture.command(&["fuzzer", "run", "--yes"]).await;
    assert_ne!(exit, 0, "{refused}");
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(
        why.contains("3 payload lists for 2 marked positions"),
        "{why}"
    );
    assert_eq!(fixture.command(&set).await.0, 0);
    // Another way to attack has the first list.
    let ram = ["fuzzer", "run", "--attack-type", "battering-ram", "--yes"];
    let (_, record) = fixture.command(&ram).await;
    assert_eq!(paths(&record), ["ann", "ben", "zoe"], "{record}");

    // With one list again it is one payload in all positions, as before the two.
    let one = ["fuzzer", "set-payloads", "--yes"];
    let one = [&one[..], &["--payload", "one", "--payload", "two"]].concat();
    let (exit, draft) = fixture.command(&one).await;
    assert_eq!(exit, 0, "{draft}");
    assert_ne!(draft["options"]["pitchfork"], true, "{draft}");
    let (exit, record) = fixture.command(&["fuzzer", "run", "--yes"]).await;
    assert_eq!(exit, 0, "{record}");
    assert_eq!(paths(&record), ["one", "two"], "{record}");
}

// It ended with exit code 0, and whoever looked in Fuzzer started it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attack_that_fuzzer_does_not_show_is_not_to_be_repeated() {
    let fixture = Fixture::behind(|api| {
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        api.layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let started = started.clone();
                async move {
                    let route = format!("{} {}", request.method(), request.uri().path());
                    if route == "POST /api/fuzzer/attacks" {
                        started.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    if route == "POST /api/workspace-state"
                        && started.load(std::sync::atomic::Ordering::SeqCst)
                    {
                        let refused = axum::http::StatusCode::INTERNAL_SERVER_ERROR;
                        return axum::response::IntoResponse::into_response(refused);
                    }
                    next.run(request).await
                }
            },
        ))
    })
    .await;
    fixture.prepare_attack(axum::Router::new(), &["one"]).await;
    for (more, attack) in [(&[][..], "record"), (&["--async"][..], "attack")] {
        let run = [&["fuzzer", "run", "--yes"][..], more].concat();
        let (exit, answer) = fixture.command(&run).await;
        let error = &answer["error"];
        assert_eq!(
            (exit, &error["code"]),
            (5, &json!("PARTIAL_APPLY")),
            "{answer}"
        );
        let says = error["message"].as_str().unwrap();
        let started = "the attack was started, but Fuzzer does not show it: ";
        assert!(says.starts_with(started), "{says}");
        assert_eq!(error["retryable"], false);
        let details = &error["details"];
        assert_eq!(details["workspace_save_error"], says);
        assert!(details[attack]["id"].is_string(), "{details}");
    }
}

// Without a template it told of a request line, and without a mark in one that
// there are no payloads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_says_what_the_draft_lacks() {
    let fixture = Fixture::start().await;
    let run = ["fuzzer", "run", "--yes"];
    let pitchfork = [&run[..], &["--attack-type", "pitchfork"]].concat();
    let payload = ["fuzzer", "set-payloads", "--payload", "one", "--yes"];
    let template = fixture.dir.join("template.txt");
    std::fs::write(&template, "GET /a HTTP/1.1\r\nHost: 127.0.0.1:1\r\n\r\n").unwrap();
    let file = template.to_str().unwrap();
    let template = ["fuzzer", "set-template", "--request-file", file, "--yes"];

    let no_template = "No template is set. Set one first, with `fuzzer set-template`.";
    let no_mark = "Mark at least one position: ";
    let steps = [
        (None, no_template),
        (Some(&template), "fuzzer payloads are empty"),
        (Some(&payload), no_mark),
    ];
    for (set, says) in steps {
        if let Some(set) = set {
            let (exit, answer) = fixture.command(set).await;
            assert_eq!(exit, 0, "{answer}");
        }
        for run in [&run[..], &pitchfork] {
            let (exit, answer) = fixture.command(run).await;
            assert_ne!(exit, 0, "{answer}");
            let told = answer["error"]["message"].as_str().unwrap();
            assert!(told.contains(says), "{run:?}: {told}");
        }
    }
}

// `Host` is what is sent, and not where it goes: a draft or a step that has a
// server keeps it, as a Replay tab does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_host_is_asked_of_the_same_server() {
    let fixture = Fixture::start().await;
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hosts = Arc::clone(&seen);
    let target = axum::Router::new().fallback(move |headers: axum::http::HeaderMap| {
        let host = headers["host"].to_str().unwrap().to_string();
        hosts.lock().unwrap().push(host);
        async { "" }
    });
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = upstream.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(upstream, target).await });
    let arrived = || std::mem::take(&mut *seen.lock().unwrap());
    let set = async |host: &str, more: &[&str]| {
        let file = fixture.dir.join("template.txt");
        std::fs::write(&file, format!("GET /§a§ HTTP/1.1\r\nHost: {host}\r\n\r\n")).unwrap();
        let file = file.to_str().unwrap();
        let set = ["fuzzer", "set-template", "--yes", "--request-file", file];
        let (exit, answer) = fixture.command(&[&set[..], more].concat()).await;
        assert_eq!(exit, 0, "{answer}");
        answer
    };
    let run = async || {
        let (exit, answer) = fixture.command(&["fuzzer", "run", "--yes"]).await;
        assert_eq!(exit, 0, "{answer}");
    };

    // A server that was given before.
    let port = server.port().to_string();
    let given = ["--scheme", "http", "--host", "127.0.0.1", "--port", &port];
    let answer = set("shop.example.com", &given).await;
    assert_eq!(answer.get("warnings"), None, "it was named");
    let payloads = ["fuzzer", "set-payloads", "--payload", "one", "--yes"];
    assert_eq!(fixture.command(&payloads).await.0, 0);
    run().await;
    let answer = set("other.example.com", &[]).await;
    let warning =
        format!("The draft still goes to http://{server}. Name another server with --host.");
    assert_eq!(answer["warnings"], json!([warning]));
    run().await;
    set("§third§.example.com", &["--scheme", "http"]).await;
    run().await;
    assert_eq!(
        arrived(),
        ["shop.example.com", "other.example.com", "one.example.com"]
    );

    // The one of a captured request, which its own Host names.
    let own = server.to_string();
    set(&own, &given).await;
    run().await;
    let list = ["capture", "http", "list", "--limit", "1"];
    let (_, rows) = fixture.command(&list).await;
    let id = rows[0]["id"].as_str().unwrap();
    let from = ["fuzzer", "set-template", "--transaction-id", id, "--yes"];
    assert_eq!(fixture.command(&from).await.0, 0);
    let answer = set(&own, &[]).await;
    assert_eq!(answer.get("warnings"), None, "its Host says it");
    set("fourth.example.com", &[]).await;
    run().await;
    assert_eq!(arrived(), [&own, "fourth.example.com"]);

    // A draft as an older window saved it, with another Host typed since: with a
    // target of its own, and as one of a captured request.
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let workspace = format!("{}/api/workspace-state", fixture.api);
    let went = json!({ "scheme": "http", "host": "127.0.0.1", "port": port });
    for (target, beside) in [(went, json!("http://shop.example.com")), Default::default()] {
        set(&own, &given).await;
        let answer = http.get(&workspace).send().await.unwrap();
        let mut saved: Value = answer.json().await.unwrap();
        let fuzzer = &mut saved["fuzzer"];
        if beside.is_null() {
            fuzzer["source_transaction_id"] = json!(id);
        } else {
            fuzzer["base_request"]["host"] = json!("shop.example.com");
        }
        fuzzer["target"] = target;
        fuzzer["target_request_authority"] = beside;
        fuzzer["request_text"] = json!("GET /§a§ HTTP/1.1\nHost: older.example.com\n\n");
        saved["client_id"] = json!("synthetic-ui");
        let answer = http.post(&workspace).json(&saved).send().await.unwrap();
        assert!(answer.status().is_success(), "{answer:?}");
        run().await;
        assert_eq!(arrived(), ["older.example.com"]);
    }

    // One written by hand goes where its Host says, with a scheme or without.
    set("a.example.com", &["--host", "a.example.com"]).await;
    let whole = fixture.dir.join("whole.txt");
    let text = format!("GET http://{own}/§a§ HTTP/1.1\r\nHost: {own}\r\n\r\n");
    std::fs::write(&whole, text).unwrap();
    let whole = whole.to_str().unwrap();
    let whole = ["fuzzer", "set-template", "--request-file", whole, "--yes"];
    let (_, answer) = fixture.command(&whole).await;
    assert_eq!(answer["target"], Value::Null, "{answer}");
    let answer = set("b.example.com", &["--scheme", "http"]).await;
    assert_eq!(answer["target"], Value::Null, "{answer}");
    let answer = set("c.example.com", &[]).await;
    assert_eq!(answer["target"], Value::Null, "{answer}");
    assert_eq!(answer["base_request"]["host"], "c.example.com");

    // A step of a sequence: `host` is the server, and the header the Host.
    let (id, _) = fixture.create(&[("One", "/one")]).await;
    let (_, mut saved) = fixture.command(&["sequence", "get", "--id", &id]).await;
    let request = &mut saved["steps"][0]["request"];
    request["host"] = json!(own);
    for host in ["fifth.example.com", "sixth.example.com"] {
        saved["steps"][0]["request"]["headers"] = json!([{ "name": "Host", "value": host }]);
        let file = fixture.dir.join("sequence.json");
        std::fs::write(&file, saved.to_string()).unwrap();
        let file = file.to_str().unwrap();
        let create = ["sequence", "create", "--file", file, "--yes"];
        assert_eq!(fixture.command(&create).await.0, 0);
        let run = ["sequence", "run", "--id", &id, "--yes"];
        let (exit, answer) = fixture.command(&run).await;
        assert_eq!(exit, 0, "{answer}");
        saved = fixture.command(&["sequence", "get", "--id", &id]).await.1;
    }
    assert_eq!(arrived(), ["fifth.example.com", "sixth.example.com"]);
}
