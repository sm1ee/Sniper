//! `sniper-cli agent`: another agent gives work to the one of the Agent panel
//! and reads its answer. The program that answers is the stand-in for Claude
//! Code in `agents/`: the last line of a message says what it does.
#![cfg(unix)]
use std::{path::Path, path::PathBuf, process::Stdio, sync::Arc, sync::Once, time::Duration};

use serde_json::{json, Value};
use sniper::{
    agent::{acts::Act, Kind},
    config::AppConfig,
    model::{MessageRecord, TransactionRecord},
    state::AppState,
};
use tokio::{io::AsyncWriteExt, task::JoinHandle};
use uuid::Uuid;

struct Fixture {
    dir: PathBuf,
    api: String,
    state: Arc<AppState>,
    session: Uuid,
    server: JoinHandle<()>,
}

/// What a command printed, and how it ended.
#[derive(Debug)]
struct Said {
    exit: i32,
    answer: Value,
    errors: String,
}

impl Fixture {
    async fn start() -> Self {
        static STAND_INS: Once = Once::new();
        STAND_INS.call_once(|| {
            // Before every program that is really installed here.
            let agents = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/agents");
            let path = std::env::var_os("PATH").unwrap_or_default();
            let dirs = std::iter::once(agents).chain(std::env::split_paths(&path));
            std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());
            // So that no login shell is asked for another PATH.
            std::env::set_var("SHLVL", "1");
            std::env::set_var("STAND_IN_LOG", "/dev/null");
        });
        let dir = std::env::temp_dir().join(format!("sniper-cli-agent-{}", Uuid::new_v4()));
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
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let session = state.session().await.id();
        Self {
            dir,
            api,
            state,
            session,
            server,
        }
    }

    /// Runs sniper-cli with only the given variables to say who drives it.
    async fn command(&self, vars: &[(&str, &str)], input: &str, args: &[&str]) -> Said {
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
            .env_remove("SNIPER_ACTOR")
            .env_remove("SNIPER_AGENT_TOKEN")
            .env_remove("CLAUDECODE")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("CODEX_SANDBOX")
            .env_remove("CODEX_MANAGED_PACKAGE_ROOT")
            .envs(vars.iter().copied())
            .env("SNIPER_DATA_DIR", &self.dir)
            .args(["--output", "compact", "--api", &self.api, "agent"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).await.unwrap();
        drop(stdin);
        let output = child.wait_with_output().await.unwrap();
        Said {
            exit: output.status.code().unwrap(),
            // A file comes as it is.
            answer: serde_json::from_slice(&output.stdout)
                .unwrap_or_else(|_| json!(String::from_utf8_lossy(&output.stdout))),
            errors: String::from_utf8(output.stderr).unwrap(),
        }
    }

    /// The same for Claude Code, where it has to work and to answer as its
    /// schema says.
    async fn claude(&self, args: &[&str]) -> Value {
        let said = self.command(&[("CLAUDECODE", "1")], "", args).await;
        assert_eq!(said.exit, 0, "{args:?}: {said:?}");
        let schema = tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
            .env("SNIPER_DATA_DIR", &self.dir)
            .args(["schema", "output", &format!("agent.{}", args[0])])
            .output();
        let schema: Value = serde_json::from_slice(&schema.await.unwrap().stdout).unwrap();
        let schema = &schema["schema"];
        let answer = said.answer.as_object().unwrap();
        for key in schema["required"].as_array().unwrap() {
            assert!(
                answer.contains_key(key.as_str().unwrap()),
                "{key}: {answer:?}"
            );
        }
        for key in answer.keys() {
            assert!(schema["properties"].get(key).is_some(), "{key}: {schema}");
        }
        said.answer
    }

    /// The same where it must not, with the message of the error.
    async fn refused(&self, args: &[&str]) -> (i32, String) {
        let said = self.command(&[("CLAUDECODE", "1")], "", args).await;
        assert_ne!(said.exit, 0, "{args:?}: {said:?}");
        let message = said.answer["error"]["message"].as_str().unwrap();
        (said.exit, message.to_string())
    }

    /// What the panel shows.
    fn items(&self, session: Uuid) -> Vec<Value> {
        let changes = self.state.agents.changes_since(session, 0);
        changes.map_or_else(Vec::new, |(_, changes)| {
            let items = serde_json::to_value(changes).unwrap()["items"].take();
            serde_json::from_value(items).unwrap()
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.state.agents.stop_all();
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_is_sent_and_its_whole_answer_read() {
    let it = Fixture::start().await;
    let message = MessageRecord::from_headers_and_body(&Default::default(), b"", 0);
    let record = TransactionRecord::http(
        chrono::Utc::now(),
        "GET".into(),
        "http".into(),
        "shop.example.com".into(),
        "/orders/1002".into(),
        Some(200),
        1,
        message.clone(),
        Some(message),
        vec![],
        None,
        None,
    );
    it.state.session().await.store.insert(record).await;

    let send = ["send", "Whose is it?", "--request", "1", "--wait", "--yes"];
    let sent = it.claude(&send).await;
    let after = sent["after"].as_str().unwrap();
    let expected = json!({
        "session_id": it.session, "after": after, "status": "done",
        "answer": "opus-5 medium", "steps": 0,
    });
    assert_eq!(sent, expected);
    let asked = json!({
        "id": 1, "kind": "you", "text": "Whose is it?", "from": "Claude", "message": after,
        "about": "#1 GET /orders/1002",
    });
    assert_eq!(it.items(it.session)[0], asked);

    // Long ones come from stdin, and nobody that says who it is is the CLI.
    let send = ["send", "-", "--wait", "--yes"];
    let sent = it.command(&[], "First line\nLast line\n", &send).await;
    assert_eq!(sent.answer["status"], "done", "{sent:?}");
    let last = it.items(it.session).into_iter().nth(2).unwrap();
    assert_eq!(
        (&last["text"], &last["from"]),
        (&json!("First line\nLast line\n"), &json!("CLI"))
    );

    // The first answer is still there under its name, and the last without one.
    let mut read = it.claude(&["read", "--after", after]).await;
    assert_eq!(read["items"].take(), json!([]));
    read.as_object_mut().unwrap().remove("items");
    assert_eq!(read, expected);
    let read = it.claude(&["read"]).await;
    assert_eq!(read["after"], sent.answer["after"]);

    // A new conversation is one, and what was asked before it is not there.
    it.claude(&["send", "Hello", "--new", "--wait", "--yes"])
        .await;
    assert_eq!(it.items(it.session).len(), 2);
    let (exit, why) = it.refused(&["read", "--after", after]).await;
    assert_eq!(
        (exit, why.contains("not in the session's conversation")),
        (5, true),
        "{why}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_turn_is_waited_for_in_parts_and_can_be_stopped() {
    let it = Fixture::start().await;
    let sent = it
        .claude(&["send", "wait", "--wait", "--timeout", "1", "--yes"])
        .await;
    assert_eq!(sent["status"], "working");
    let hint = sent["hint"].as_str().unwrap();
    assert!(
        hint.contains(&format!(
            "--after {} --wait",
            sent["after"].as_str().unwrap()
        )),
        "{hint}"
    );

    // What the person sees at work is not taken away for another conversation.
    let (exit, why) = it.refused(&["send", "Hello", "--new", "--yes"]).await;
    assert_eq!((exit, why.contains("The agent works")), (5, true), "{why}");
    // A second message goes on with the first, as one of the person's does.
    let second = it
        .claude(&["send", "And the carts?", "--wait", "--yes"])
        .await;
    assert_eq!(
        (&second["status"], &second["answer"]),
        (&json!("done"), &json!("opus-5 medium"))
    );
    let first = it
        .claude(&["read", "--after", sent["after"].as_str().unwrap()])
        .await;
    assert_eq!(first["answer"], "Working on it\n\nopus-5 medium");

    let sent = it.claude(&["send", "wait", "--yes"]).await;
    let stopped = json!({ "session_id": it.session, "stopped": true });
    assert_eq!(it.claude(&["stop", "--yes"]).await, stopped);
    let read = it
        .claude(&["read", "--after", sent["after"].as_str().unwrap()])
        .await;
    assert_eq!(read["status"], "failed", "{read}");
    assert!(read["error"].as_str().unwrap().contains("stopped"));
    assert_eq!(read["steps"], 0);
    let nothing = json!({ "session_id": it.session, "stopped": false });
    assert_eq!(it.claude(&["stop", "--yes"]).await, nothing);
    let failed = it.claude(&["send", "fail", "--wait", "--yes"]).await;
    assert_eq!(
        (&failed["status"], &failed["error"]),
        (&json!("failed"), &json!("Not logged in"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_is_the_person_s_to_answer_and_the_wait_goes_on_after_it() {
    let it = Fixture::start().await;
    let (token, _messages) = it.state.agents.begin(it.session, Kind::Claude);
    let sent = it.claude(&["send", "Buy it", "--yes"]).await;
    assert_eq!(sent["status"], "working");
    let act = Act {
        title: "Run this attack?".to_string(),
        detail: "20 requests to shop.example.com".to_string(),
        button: "Run",
        ..Act::default()
    };
    let agents = it.state.agents.clone();
    let asked = tokio::spawn(async move { agents.allow(&token, &act, &Default::default()).await });
    let mut changed = it.state.agents.subscribe();
    while it.state.agents.activity(it.session).1 == 0 {
        let change = tokio::time::timeout(Duration::from_secs(30), changed.changed());
        change.await.expect("the card comes up").unwrap();
    }

    let args = ["read", "--wait", "--timeout", "2"];
    let read = it.command(&[], "", &args).await;
    assert_eq!(read.answer["status"], "waits_for_person");
    let card = json!({ "title": "Run this attack?", "detail": "20 requests to shop.example.com" });
    assert_eq!(read.answer["card"], card);
    assert!(read.answer["hint"]
        .as_str()
        .unwrap()
        .contains("Only the person can answer"));
    let line = "The agent waits for the person: Run this attack? Only they can answer, in Sniper's Agent panel.\n";
    assert_eq!(read.errors, line, "once");
    let (exit, why) = it.refused(&["send", "Never mind", "--yes"]).await;
    assert_eq!((exit, why.contains("the person")), (5, true), "{why}");
    let (exit, _) = it.refused(&["send", "Hello", "--new", "--yes"]).await;
    assert_eq!(exit, 5);
    assert_eq!(it.state.agents.activity(it.session), (true, 1));

    // As the panel does it.
    let answer = json!({ "session_id": it.session, "item": 2, "answer": "send" });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let call = client
        .post(format!("{}/api/agent/answer", it.api))
        .json(&answer);
    assert_eq!(call.send().await.unwrap().status(), 204);
    asked.await.unwrap().unwrap();
    assert_eq!(it.claude(&["read"]).await["status"], "working");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_names_the_files_that_were_made_for_it() {
    let it = Fixture::start().await;
    let (token, _messages) = it.state.agents.begin(it.session, Kind::Claude);
    let agents = &it.state.agents;
    let make = async |text: &str| {
        let file = agents.make_file(&token, "report.md".to_string(), text.to_string());
        json!(file.await.unwrap())
    };
    make("Of a message before").await;
    it.claude(&["send", "Write it up", "--yes"]).await;
    let made = [make("One").await, make("One\nTwo").await];
    // Neither is a step of the agent.
    let read = it.claude(&["read"]).await;
    assert_eq!((&read["files"], &read["steps"]), (&json!(made), &json!(0)));
    assert_eq!(made[1]["lines"], 2);
}

// The answer alone says little when the work is in a file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_of_the_conversation_can_be_read_and_saved() {
    let it = Fixture::start().await;
    let other = it.state.sessions.create_session(None).unwrap().id;
    let none = json!({ "session_id": it.session, "files": [] });
    assert_eq!(it.claude(&["file"]).await, none);

    let (token, _messages) = it.state.agents.begin(it.session, Kind::Claude);
    let agents = &it.state.agents;
    let make = async |name: &str, text: &str| {
        let file = agents.make_file(&token, name.to_string(), text.to_string());
        json!(file.await.unwrap())
    };
    let old = make("report.md", "One\n").await;
    let new = make("report.md", "One\n두울\n").await;
    let list = json!({ "session_id": it.session, "files": [old, new] });
    assert_eq!(it.claude(&["file"]).await, list);

    // The last one of a name, as the agent reads it, and any by its id.
    let vars = [("CLAUDECODE", "1")];
    for (which, text) in [
        ("report.md", "One\n두울\n"),
        (old["id"].as_str().unwrap(), "One\n"),
    ] {
        let said = it.command(&vars, "", &["file", which]).await;
        assert_eq!((said.exit, &said.answer), (0, &json!(text)), "{said:?}");
    }
    let to = it.dir.join("saved.md");
    let path = to.to_str().unwrap();
    let saved = it
        .claude(&["file", "report.md", "--output-file", path])
        .await;
    let expected = json!({ "session_id": it.session, "files": [new], "output_file": path });
    assert_eq!(saved, expected);
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "One\n두울\n");

    let other = other.to_string();
    let nobody = Uuid::new_v4().to_string();
    for (args, says) in [
        (&["file", "notes.md"][..], "no file “notes.md”"),
        (
            &["file", "report.md", "--session-id", &other],
            "no file “report.md”",
        ),
        (
            &["file", "--session-id", &nobody],
            "There is no such session",
        ),
        (
            &[
                "file",
                "report.md",
                "--output-file",
                it.dir.to_str().unwrap(),
            ],
            "failed to write",
        ),
        (&["file", "--output-file", path], "<FILE>"),
    ] {
        let (_, why) = it.refused(args).await;
        assert!(why.contains(says), "{args:?}: {why}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_is_not_active_has_its_own_agent() {
    let it = Fixture::start().await;
    let made = it
        .state
        .sessions
        .create_session(Some("Other".to_string()))
        .unwrap();
    let other = made.id.to_string();
    let send = ["send", "Hello", "--session-id", &other, "--wait", "--yes"];
    let sent = it.claude(&send).await;
    assert_eq!(
        (&sent["status"], &sent["session_id"]),
        (&json!("done"), &json!(other))
    );
    assert_eq!(it.items(made.id).len(), 2);
    assert!(it.items(it.session).is_empty());
    let (exit, why) = it.refused(&["read"]).await;
    assert_eq!((exit, why.contains("Nothing was said")), (5, true), "{why}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_cannot_be_sent_says_why() {
    let it = Fixture::start().await;
    let nobody = Uuid::new_v4().to_string();
    for (args, exit, says) in [
        (&["send", " \n", "--yes"][..], 2, "must not be empty"),
        (&["send", "-", "--yes"], 2, "must not be empty"),
        (&["send", " ", "--dry-run"], 2, "must not be empty"),
        (&["send", "Hello"], 2, "--yes"),
        (&["stop"], 2, "--yes"),
        (
            &["send", "Hello", "--request", "7", "--yes"],
            2,
            "request #7 was not found in History",
        ),
        (
            &["send", "Hello", "--session-id", &nobody, "--yes"],
            5,
            "There is no such session",
        ),
        (
            &["read", "--session-id", &nobody],
            5,
            "There is no such session",
        ),
        (
            &["stop", "--session-id", &nobody, "--yes"],
            2,
            "was not found",
        ),
    ] {
        let (code, why) = it.refused(args).await;
        assert!(why.contains(says), "{args:?}: {why}");
        assert_eq!(code, exit, "{args:?}: {why}");
    }
    assert!(it.items(it.session).is_empty());

    it.server.abort();
    let (exit, why) = it.refused(&["read"]).await;
    assert_eq!(exit, 6, "{why}");
}

/// It would wait for itself. Its program can have a shell, and what starts
/// there has its environment.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_of_the_panel_cannot_write_to_itself() {
    let it = Fixture::start().await;
    let (token, _messages) = it.state.agents.begin(it.session, Kind::Claude);
    it.claude(&["send", "Hello", "--yes"]).await;
    // The second is what the environment of a program has without a run.
    for (token, exit, says) in [(&*token, 5, "The agent cannot do this"), ("none", 6, "403")] {
        for args in [
            &["send", "Hello", "--yes"][..],
            &["send", "Hello", "--new", "--yes"],
            &["read"],
            &["file"],
            &["file", "report.md"],
            &["stop", "--yes"],
        ] {
            let vars = [("SNIPER_AGENT_TOKEN", token), ("CLAUDECODE", "1")];
            let said = it.command(&vars, "", args).await;
            assert_eq!(said.exit, exit, "{args:?}: {said:?}");
            let why = said.answer["error"]["message"].as_str().unwrap();
            assert!(why.contains(says), "{args:?}: {why}");
        }
    }
    assert_eq!(it.items(it.session).len(), 1);
    assert_eq!(it.state.agents.activity(it.session), (true, 0));
}
