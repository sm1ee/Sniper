//! Sniper's tools as the agent of the Agent panel uses them: `sniper-cli mcp`
//! over stdin and stdout, against a running API and a small shop.
use std::{
    collections::HashMap,
    path::PathBuf,
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::{
    extract::Path,
    http::{HeaderMap, HeaderName},
    routing::get,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sniper::{
    agent::{Answer, AskState, Kind, Mode, Step, Turn, What},
    config::AppConfig,
    match_replace::MatchReplaceRule,
    model::{HeaderRecord, MessageRecord, TransactionRecord},
    state::AppState,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use uuid::Uuid;

#[path = "agents/devtools.rs"]
mod devtools;

const SESSION: &str = "4f1c9a7d2b8e60531122334455667788";
const TOKEN: &str = "fixture-token-0123456789abcdef";
const NEXT_SESSION: &str = "99887766554433221100ffeeddccbbaa";
const HIDDEN: &str = "[hidden by Sniper: value";

/// What reached the shop: the path, and the cookie and token it came with.
type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

fn shop(seen: Seen) -> axum::Router {
    let header = |headers: &HeaderMap, name: &str| {
        let value = headers.get(name).map(|value| value.to_str().unwrap());
        value.unwrap_or_default().to_string()
    };
    let orders = seen.clone();
    axum::Router::new()
        .route(
            "/me",
            get(move |headers: HeaderMap| async move {
                let body = format!(
                    r#"{{"user":"alice","cookie":"{}"}}"#,
                    header(&headers, "cookie")
                );
                let set = format!("session={NEXT_SESSION}; Path=/; HttpOnly");
                (
                    [
                        ("set-cookie", set),
                        ("content-type", "application/json".into()),
                    ],
                    body,
                )
            }),
        )
        .route(
            "/orders/:id",
            get(
                move |Path(id): Path<String>, headers: HeaderMap| async move {
                    orders.lock().unwrap().push((
                        format!("/orders/{id}"),
                        header(&headers, "cookie"),
                        header(&headers, "authorization"),
                    ));
                    format!("order {id}")
                },
            ),
        )
        .route(
            "/login",
            get(|| async { format!(r#"{{"access_token":"{TOKEN}"}}"#) }),
        )
        .route(
            "/search",
            axum::routing::post(|body: String| async move { format!("found {body}") }),
        )
        .route(
            "/picture/:width",
            get(|Path(width): Path<u32>| async move { picture(width) }),
        )
        .route(
            "/long",
            get(|| async {
                (0..3000)
                    .map(|n| format!("line {n:04}\n"))
                    .collect::<String>()
            }),
        )
}

/// As much of a PNG of 40 pixels in height as tells what it is.
fn picture(width: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    bytes.extend(width.to_be_bytes());
    bytes.extend([0, 0, 0, 40, 8, 2, 0, 0, 0]);
    bytes
}

struct Fixture {
    dir: PathBuf,
    api: String,
    shop: String,
    seen: Seen,
    state: Arc<AppState>,
    session: Uuid,
    /// What the window saves just before a request of the agent arrives to be
    /// sent, one for each.
    before_a_send: Arc<Mutex<Vec<fn(&mut Value)>>>,
    servers: [JoinHandle<()>; 2],
}

/// Saves one change of the workspace as the window does.
async fn save_as_the_window(api: &str, session: Uuid, change: impl FnOnce(&mut Value)) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("{api}/api/workspace-state");
    let read = client.get(format!("{url}?session_id={session}")).send();
    let mut workspace: Value = read.await.unwrap().json().await.unwrap();
    change(&mut workspace);
    workspace["client_id"] = json!("synthetic-ui");
    workspace["client_version"] = json!(Uuid::new_v4().as_u128() as u32);
    let saved = client.post(url).json(&workspace).send().await.unwrap();
    let status = saved.status();
    assert!(status.is_success(), "{}", saved.text().await.unwrap());
}

async fn serve(app: axum::Router) -> (String, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, server)
}

impl Fixture {
    async fn start() -> Self {
        let seen = Seen::default();
        let (shop, shop_server) = serve(shop(seen.clone())).await;
        let dir = std::env::temp_dir().join(format!("sniper-agent-tools-{}", Uuid::new_v4()));
        let state = Arc::new(
            AppState::new(AppConfig {
                data_dir: dir.clone(),
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 1_000,
                max_transaction_entries: 1_000,
                body_preview_bytes: 256 * 1024,
            })
            .unwrap(),
        );
        let session = state.session().await.id();
        let before_a_send = Arc::new(Mutex::new(Vec::<fn(&mut Value)>::new()));
        let saves = before_a_send.clone();
        let window = axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let sends = request.uri().path() == "/api/replay/send"
                    && request.headers().contains_key("x-sniper-agent");
                let change = sends.then(|| saves.lock().unwrap().pop()).flatten();
                async move {
                    if let Some(change) = change {
                        let host = request.headers()["host"].to_str().unwrap();
                        save_as_the_window(&format!("http://{host}"), session, change).await;
                    }
                    next.run(request).await
                }
            },
        );
        let (api, api_server) = serve(sniper::api::router(state.clone()).layer(window)).await;
        state.set_active_ui_addr(api.parse().unwrap()).await;
        Self {
            session,
            before_a_send,
            dir,
            api: format!("http://{api}"),
            shop,
            seen,
            state,
            servers: [api_server, shop_server],
        }
    }

    /// Sends a signed-in request as the person does, so that History has it.
    async fn capture(&self, path: &str) {
        self.capture_with(
            path,
            json!([
                { "name": "Host", "value": self.shop },
                { "name": "Cookie", "value": format!("session={SESSION}; theme=dark") },
                { "name": "Authorization", "value": format!("Bearer {TOKEN}") },
                { "name": "X-Api-Key", "value": "fixture-key-000111222333" },
            ]),
        )
        .await
    }

    async fn capture_with(&self, path: &str, headers: Value) {
        let sent = self
            .post(
                "/api/replay/send",
                &json!({
                    "session_id": self.session,
                    "request": {
                        "scheme": "http", "host": self.shop, "method": "GET", "path": path,
                        "headers": headers,
                    },
                }),
            )
            .await;
        assert!(sent.status().is_success(), "{}", sent.text().await.unwrap());
    }

    /// Puts a request in History that nobody sent. One with no path is a
    /// CONNECT tunnel.
    async fn row(&self, scheme: &str, host: &str, path: &str) {
        let message = MessageRecord::from_headers_and_body(&HeaderMap::new(), b"", 0);
        let (now, host) = (chrono::Utc::now(), host.to_string());
        let record = match path {
            "" => TransactionRecord::tunnel(now, host, Some(200), 1, message, vec![]),
            path => TransactionRecord::http(
                now,
                "GET".into(),
                scheme.into(),
                host,
                path.into(),
                Some(200),
                1,
                message.clone(),
                Some(message),
                vec![],
                None,
                None,
            ),
        };
        self.state.session().await.store.insert(record).await;
    }

    /// Puts a response in History that no server gave.
    async fn answer(
        &self,
        status: u16,
        headers: &[(&'static str, &str)],
        body: impl AsRef<[u8]>,
    ) -> Uuid {
        let headers = headers
            .iter()
            .map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap()))
            .collect();
        let message = |headers: &HeaderMap, body: &[u8]| {
            MessageRecord::from_headers_and_body(headers, body, usize::MAX)
        };
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "http".into(),
            "shop.example.com".into(),
            "/orders".into(),
            Some(status),
            1,
            message(&HeaderMap::new(), b""),
            Some(message(&headers, body.as_ref())),
            vec![],
            None,
            None,
        );
        let id = record.id;
        self.state.session().await.store.insert(record).await;
        id
    }

    async fn post(&self, path: &str, body: &Value) -> reqwest::Response {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("{}{path}", self.api);
        client.post(url).json(body).send().await.unwrap()
    }

    async fn get(&self, path: &str) -> Value {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("{}{path}?session_id={}", self.api, self.session);
        client.get(url).send().await.unwrap().json().await.unwrap()
    }

    /// The Replay tab as it is stored.
    async fn tab(&self, sequence: u64) -> Value {
        let workspace = self.get("/api/workspace-state").await;
        let tabs = workspace["replay"]["tabs"].as_array().unwrap();
        let tab = tabs.iter().find(|tab| tab["sequence"] == sequence);
        tab.unwrap_or_else(|| panic!("tab {sequence} in {tabs:?}"))
            .clone()
    }

    /// Saves one change of the workspace as the window does.
    async fn save_as_the_window(&self, change: impl FnOnce(&mut Value)) {
        save_as_the_window(&self.api, self.session, change).await;
    }

    fn agent(&self) -> (Tools, mpsc::UnboundedReceiver<Turn>) {
        let (token, messages) = self.state.agents.begin(self.session, Kind::Claude);
        (Tools::start(self, Some(&token)), messages)
    }

    fn lines(&self) -> Vec<(u64, What)> {
        let changes = self.state.agents.changes_since(self.session, 0);
        let items = changes
            .map(|(_, changes)| changes.items)
            .unwrap_or_default();
        items.into_iter().map(|item| (item.id, item.what)).collect()
    }

    /// The card that waits for the person, as soon as there is one.
    async fn card(&self) -> u64 {
        let mut changed = self.state.agents.subscribe();
        loop {
            let waits = self.lines().into_iter().find(|(_, what)| {
                matches!(
                    what,
                    What::Ask {
                        state: AskState::Waiting,
                        ..
                    } | What::Allow {
                        state: AskState::Waiting,
                        ..
                    }
                )
            });
            if let Some((id, _)) = waits {
                return id;
            }
            let change = tokio::time::timeout(Duration::from_secs(30), changed.changed());
            change.await.expect("a card comes up").unwrap();
        }
    }
}

impl Fixture {
    /// What a window that shows a session keeps open.
    async fn events(&self, session: Uuid) -> reqwest::Response {
        let url = format!("{}/api/events?session_id={session}", self.api);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let events = client.get(url).send().await.unwrap();
        assert!(events.status().is_success());
        events
    }

    /// Answers a card as the window does, with the tab that it shows.
    async fn press(&self, card: u64, answer: Answer) {
        let lines = self.lines();
        let (_, what) = lines.into_iter().find(|(id, _)| *id == card).unwrap();
        let mut body = json!({ "session_id": self.session, "item": card, "answer": match answer {
            Answer::Send => "send",
            Answer::SendAndStopAsking => "send_and_stop_asking",
            Answer::Skip => "skip",
        }});
        if let What::Ask { tab_id, .. } = what {
            let workspace = self.get("/api/workspace-state").await;
            let tabs = workspace["replay"]["tabs"].as_array().unwrap();
            let tab = tabs.iter().find(|tab| tab["id"] == *tab_id).unwrap();
            for field in [
                "request_text",
                "target_scheme",
                "target_host",
                "target_port",
            ] {
                body["shown"][field] = tab[field].clone();
            }
        }
        let answered = self.post("/api/agent/answer", &body).await;
        assert_eq!(answered.status().as_u16(), 204);
    }

    /// A call that brings up a card: the card, and what the agent is told once
    /// the person has answered.
    async fn asked(
        &self,
        tools: &Tools,
        tool: &'static str,
        arguments: Value,
        answer: Answer,
    ) -> (What, Result<String, String>) {
        let call = {
            let tools = tools.clone();
            tokio::spawn(async move { tools.call(tool, arguments).await })
        };
        let card = self.card().await;
        let lines = self.lines();
        let (_, what) = lines.into_iter().find(|(id, _)| *id == card).unwrap();
        self.press(card, answer).await;
        (what, call.await.unwrap())
    }

    /// Another session signs in at the shop, and that is saved as user B. What
    /// signs in there.
    async fn save_another_sessions_sign_in(&self) -> &'static str {
        let theirs = "5d2e8f0a1b3c4d6e7f8091a2b3c4d5e6";
        self.save_as_user_b(theirs).await;
        theirs
    }

    async fn save_as_user_b(&self, theirs: &str) {
        let made = json!({ "name": "Other", "activate": false });
        let made = self.post("/api/sessions", &made).await;
        let made: Value = made.json().await.unwrap();
        let other = made["id"].as_str().unwrap().to_string();
        let request = json!({
            "session_id": other,
            "request": {
                "scheme": "http", "host": self.shop, "method": "GET", "path": "/orders/7",
                "headers": [{ "name": "Host", "value": self.shop },
                    { "name": "Cookie", "value": format!("session={theirs}") }],
            },
        });
        let save = json!({ "session_id": other, "request": "1", "name": "user B" });
        for (path, body) in [("/api/replay/send", request), ("/api/sign-ins", save)] {
            let done = self.post(path, &body).await;
            assert!(done.status().is_success(), "{}", done.text().await.unwrap());
        }
    }

    /// The person has every Replay tab go to the shop by another name.
    async fn move_tabs_to_localhost(&self) {
        let change = |workspace: &mut Value| {
            for tab in workspace["replay"]["tabs"].as_array_mut().unwrap() {
                let text = tab["request_text"].as_str().unwrap();
                tab["request_text"] = json!(text.replace("127.0.0.1", "localhost"));
                tab["target_host"] = json!("localhost");
            }
        };
        self.save_as_the_window(change).await;
    }

    fn last_step(&self) -> Step {
        match self.lines().pop() {
            Some((_, What::Step(step))) => step,
            what => panic!("no step: {what:?}"),
        }
    }
}

/// What the agent must not see, in any answer.
fn assert_hidden(what: &str, text: &str) {
    for value in [SESSION, TOKEN, NEXT_SESSION, "fixture-key-000111222333"] {
        assert!(!text.contains(value), "{what}: {text}");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.servers.iter().for_each(JoinHandle::abort);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The agent's end of `sniper-cli mcp`.
#[derive(Clone)]
struct Tools {
    input: Arc<tokio::sync::Mutex<ChildStdin>>,
    waiting: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next: Arc<AtomicU64>,
    _child: Arc<Child>,
}

fn command(fixture: &Fixture, token: Option<&str>) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sniper-cli"));
    command
        .args(["mcp", "--session-id", &fixture.session.to_string()])
        .env("SNIPER_DATA_DIR", &fixture.dir)
        .env("SNIPER_API_ADDR", &fixture.api)
        .env("SNIPER_ACTOR", "Claude")
        .env_remove("SNIPER_AGENT_TOKEN")
        .envs(token.map(|token| ("SNIPER_AGENT_TOKEN", token)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    command
}

impl Tools {
    fn start(fixture: &Fixture, token: Option<&str>) -> Self {
        let mut child = command(fixture, token).spawn().unwrap();
        let waiting: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> = Default::default();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let answers = waiting.clone();
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                let answer: Value = serde_json::from_str(&line).expect("one JSON message a line");
                let asked = answers
                    .lock()
                    .unwrap()
                    .remove(&answer["id"].as_u64().unwrap());
                let _ = asked.unwrap().send(answer);
            }
        });
        Self {
            input: Arc::new(tokio::sync::Mutex::new(child.stdin.take().unwrap())),
            waiting,
            next: Arc::new(AtomicU64::new(1)),
            _child: Arc::new(child),
        }
    }

    async fn write(&self, message: Value) {
        let mut input = self.input.lock().await;
        input
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn request(&self, method: &str, params: Value) -> Value {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        self.waiting.lock().unwrap().insert(id, answer);
        self.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await;
        let answered = tokio::time::timeout(Duration::from_secs(30), answered);
        answered.await.expect("an answer in time").unwrap()
    }

    /// One tool call: its text, or its text as an error.
    async fn call(&self, tool: &str, arguments: Value) -> Result<String, String> {
        let params = json!({ "name": tool, "arguments": arguments });
        let answer = self.request("tools/call", params).await;
        let result = &answer["result"];
        let text = result["content"][0]["text"].as_str();
        let text = text
            .unwrap_or_else(|| panic!("no text in {answer}"))
            .to_string();
        if result["isError"] == true {
            Err(text)
        } else {
            Ok(text)
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_gets_its_tools_only_from_the_panel() {
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    let hello = json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {} });
    let hello = tools.request("initialize", hello).await;
    assert_eq!(hello["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(hello["result"]["serverInfo"]["name"], "sniper");
    tools
        .write(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .await;
    let list = tools.request("tools/list", json!({})).await;
    let list = list["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = list
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "history_search",
            "request_read",
            "service_map",
            "findings_read",
            "replay_open",
            "replay_send",
            "finding_add",
            "file_write",
            "file_read",
            "browser_read",
            "browser_do",
            "show",
            "sequence_save",
            "fuzzer_run",
            "action",
            "action_help"
        ]
    );
    let other = tools.request("resources/list", json!({})).await;
    assert_eq!(other["error"]["code"], -32601);
    let wrong = tools.call("request_read", json!({ "number": 1 })).await;
    assert!(wrong.unwrap_err().contains("unknown field `number`"));

    // Without a run there is nobody to ask, and a run that ended is none.
    for token in [None, Some("ended")] {
        let output = tokio::time::timeout(
            Duration::from_secs(30),
            command(&fixture, token).stdin(Stdio::null()).output(),
        );
        assert!(
            !output.await.unwrap().unwrap().status.success(),
            "{token:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_response_that_is_a_picture_is_given_as_one() {
    let fixture = Fixture::start().await;
    for path in ["/picture/900", "/picture/2001", "/orders/1"] {
        fixture.capture(path).await;
    }
    let (tools, _messages) = fixture.agent();
    let read = async |request: Value| {
        let params = json!({ "name": "request_read", "arguments": request });
        let answer = tools.request("tools/call", params).await;
        let result = answer["result"].as_object().unwrap().clone();
        // With either of these a program leaves out the picture.
        assert_eq!(result["isError"], false, "{answer}");
        assert!(!result.contains_key("structuredContent"), "{answer}");
        let content = result["content"].as_array().unwrap().clone();
        let text = content[0]["text"].as_str().unwrap().to_string();
        (text, content[1..].to_vec())
    };
    let shown = json!({
        "type": "image", "mimeType": "image/png", "data": STANDARD.encode(picture(900)),
    });
    let (text, more) = read(json!({ "request": 1 })).await;
    assert!(text.contains("GET /picture/900"), "{text}");
    assert!(
        text.contains("(image/png, 900 × 40 pixels, 29 bytes)"),
        "{text}"
    );
    assert_eq!(more, [shown]);

    // Its size and its type in words where it is too large, and nothing with
    // what is asked for beside it or with a response that is none.
    let (text, more) = read(json!({ "request": 2 })).await;
    let says =
        "(image/png, 2001 × 40 pixels, 29 bytes. An image can have 2000 pixels on a side at most.)";
    assert!(text.contains(says), "{text}");
    assert!(more.is_empty());
    for other in [
        json!({ "request": 1, "request_body_from": 0 }),
        json!({ "request": 3 }),
    ] {
        assert!(read(other).await.1.is_empty());
    }
    // Who reads on in it wants its bytes.
    let (text, more) = read(json!({ "request": 1, "response_body_from": 8 })).await;
    assert!(text.contains("(binary, 29 bytes; 8 to 29 here)"), "{text}");
    assert!(text.contains(" 49 48 44 52 "), "{text}");
    assert!(more.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_of_the_agent_stands_in_the_conversation_and_is_saved_as_it_wrote_it() {
    let fixture = Fixture::start().await;
    // No mode asks about it, or refuses it: it sends nothing.
    fixture.state.agents.set_mode(fixture.session, Mode::Look);
    let (tools, _messages) = fixture.agent();
    let write = async |name: &str, text: &str| {
        let file = json!({ "name": name, "text": text });
        tools.call("file_write", file).await
    };
    let page = "<form action=http://shop.example.com/pay method=post><input name=to></form>";
    let answer = write("csrf 데모.html", page).await.unwrap();
    assert!(answer.contains("csrf 데모.html"), "{answer}");
    write("report.md", "# One\r\n").await.unwrap();
    write("report.md", "# Two\n\nmore").await.unwrap();
    let files = || -> Vec<Value> {
        let lines = fixture.lines().into_iter();
        lines
            .map(|(_, what)| serde_json::to_value(what).unwrap())
            .collect()
    };
    let shown: Vec<_> = files()
        .iter()
        .map(|line| {
            let file = &line["file"];
            json!([line["kind"], file["name"], file["size"], file["lines"]])
        })
        .collect();
    assert_eq!(
        shown,
        [
            json!(["step", "csrf 데모.html", 75, 1]),
            json!(["step", "report.md", 7, 1]),
            json!(["step", "report.md", 11, 3]),
        ]
    );

    // Each keeps its own, and none is a page of Sniper's.
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let get = async |file: &str, session: Uuid| {
        let query = [("file", file), ("session_id", &session.to_string())];
        let url = format!("{}/api/agent/file", fixture.api);
        client.get(url).query(&query).send().await.unwrap()
    };
    let id = |at: usize| files()[at]["file"]["id"].as_str().unwrap().to_string();
    for (at, text) in [(0, page), (1, "# One\r\n"), (2, "# Two\n\nmore")] {
        let response = get(&id(at), fixture.session).await;
        assert_eq!(response.status(), 200);
        let name = match at {
            0 => "csrf%20%EB%8D%B0%EB%AA%A8.html",
            _ => "report.md",
        };
        for (header, value) in [
            ("content-type", "application/octet-stream"),
            ("x-content-type-options", "nosniff"),
            (
                "content-disposition",
                &format!("attachment; filename*=UTF-8''{name}"),
            ),
            ("cache-control", "no-store"),
        ] {
            assert_eq!(response.headers()[header], value);
        }
        assert_eq!(response.text().await.unwrap(), text);
    }
    assert_eq!(get(&id(0), Uuid::new_v4()).await.status(), 404);

    // What is not taken, in words for the agent, and nothing of it stays.
    let long = "x".repeat(118) + ".md";
    for (name, why) in [
        ("", "a bare name"),
        ("../report.md", "a bare name"),
        ("a\\b.md", "a bare name"),
        (".zshrc", "a bare name"),
        ("a\nb.md", "a bare name"),
        ("a\u{202e}dm.exe.md", "a bare name"),
        (&long, "120 characters"),
        ("run.command", "on a .command file"),
        ("Setup.EXE", "on a .exe file"),
        ("setup.exe. ", "a bare name"),
        ("page.hta", "on a .hta file"),
        ("site.webloc", "on a .webloc file"),
        ("run.tool", "on a .tool file"),
        ("proxy.mobileconfig", "on a .mobileconfig file"),
        ("keys.reg", "on a .reg file"),
        ("sniper.AppImage", "on a .appimage file"),
    ] {
        let refused = write(name, "x").await.expect_err(name);
        assert!(refused.contains(why), "{name:?}: {refused}");
    }
    // What a proof of concept is made of.
    for name in ["poc.js", "poc.py", "poc.sh"] {
        write(name, "x").await.unwrap();
    }
    let large = "x".repeat(2 * 1024 * 1024);
    write("large.txt", &large).await.unwrap();
    let refused = write("larger.txt", &(large + "x")).await.unwrap_err();
    assert!(refused.contains("2 MB at most"), "{refused}");
    for _ in files().len()..50 {
        write("one more.txt", "").await.unwrap();
    }
    let refused = write("too many.txt", "").await.unwrap_err();
    assert!(refused.contains("50 files"), "{refused}");
    let kept = fixture
        .dir
        .join("sessions")
        .join(fixture.session.to_string());
    let kept = std::fs::read_dir(kept.join("agent-files")).unwrap();
    assert_eq!((files().len(), kept.count()), (50, 50));

    // Only an agent of the panel makes one.
    let file = json!({ "name": "a.md", "text": "a", "session_id": fixture.session });
    let refused = fixture.post("/api/agent/file", &file).await;
    assert_eq!(refused.status(), 403);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_reads_a_file_in_parts_and_without_what_signs_in() {
    let fixture = Fixture::start().await;
    // The value of a cookie of this session, which has no name in the file.
    fixture.capture("/me").await;
    let (tools, _messages) = fixture.agent();
    let read = async |arguments: Value| tools.call("file_read", arguments).await;
    let write = async |name: &str, text: String| {
        let file = json!({ "name": name, "text": text });
        tools.call("file_write", file).await.unwrap()
    };
    let log = format!(
        "started\nthe user came with {SESSION}\n\
         2026-12-25 00:00:01 INFO authorization: Bearer eyJhbGciOiJub25lIn0.log1\n\
         > Cookie: theme=dark; sid=5f2c9a71log2\n\
         curl -H 'X-Api-Key: 9d1f7c2alog3' http://example.com/a?access_token=77ab10fclog4\n\
         {{\"name\":\"Cookie\",\"value\":\"sid=c0ffee12log5\"}}\n\
         Set-Cookie: remember=8844aa10log6; Path=/\n\
         it failed: 7 of 9\n"
    );
    write("app.log", log.clone()).await;
    let text = read(json!({ "file": "app.log" })).await.unwrap();
    assert!(!text.contains(SESSION), "{text}");
    for value in 1..=6 {
        assert!(!text.contains(&format!("log{value}")), "{value}: {text}");
    }
    // What is around them is there, by name.
    for shown in [
        "app.log, 8 lines",
        "the user came with [hidden",
        "2026-12-25 00:00:01 INFO authorization: Bearer [hidden",
        "> Cookie: theme=[hidden",
        "curl -H 'X-Api-Key: [hidden",
        "' http://example.com/a?access_token=[hidden",
        "it failed: 7 of 9",
    ] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
    assert!(!text.contains("goes on"), "{text}");
    let (_, step) = fixture.lines().pop().unwrap();
    assert!(matches!(step, What::Step(step) if step.text == "Read app.log"));

    // The next part begins where the last one ended, and nothing is left out.
    let lines: Vec<_> = (1..=3000).map(|at| format!("line {at} of it")).collect();
    write("long.txt", lines.join("\n")).await;
    let (mut from, mut all) = (1, Vec::new());
    loop {
        let part = read(json!({ "file": "long.txt", "from_line": from }))
            .await
            .unwrap();
        assert!(part.len() < 13_000, "{}", part.len());
        all.extend(
            part.lines()
                .filter(|line| line.starts_with("line "))
                .map(str::to_string),
        );
        let Some((_, next)) = part.split_once("`from_line`: ") else {
            break;
        };
        from = next.split(' ').next().unwrap().parse().unwrap();
        assert_eq!(from, all.len() + 1);
    }
    assert_eq!(all, lines);
    let some = json!({ "file": "long.txt", "from_line": 2000, "lines": 2 });
    let some = read(some).await.unwrap();
    assert!(
        some.contains("\nline 2000 of it\nline 2001 of it\n["),
        "{some}"
    );
    assert!(some.contains("Lines 2000 to 2001 of 3000"), "{some}");
    let past = read(json!({ "file": "long.txt", "from_line": 3001 })).await;
    assert!(past.unwrap_err().contains("3000 lines"));

    // One line can be longer than a part.
    let wide = format!("a\n{}\nz", "가나".repeat(10_000));
    write("wide.json", wide.clone()).await;
    let (mut arguments, mut all) = (
        json!({ "file": "wide.json", "from_line": 2 }),
        String::new(),
    );
    loop {
        let part = read(arguments.clone()).await.unwrap();
        all.extend(part.chars().filter(|letter| "가나".contains(*letter)));
        let Some((_, next)) = part.split_once("`from_character`: ") else {
            assert!(part.contains("\nz"), "{part}");
            break;
        };
        let next: usize = next.split(' ').next().unwrap().parse().unwrap();
        arguments["from_character"] = json!(next);
    }
    assert_eq!(all, "가나".repeat(10_000));

    // The last one of a name.
    write("app.log", "again".to_string()).await;
    assert!(read(json!({ "file": "app.log" }))
        .await
        .unwrap()
        .contains("again"));
    write("empty.txt", String::new()).await;
    assert!(read(json!({ "file": "empty.txt" }))
        .await
        .unwrap()
        .contains("empty"));
    let none = read(json!({ "file": "../agent.json" })).await.unwrap_err();
    assert!(none.contains("no such file"), "{none}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_reads_everything_but_the_sign_in_values() {
    let fixture = Fixture::start().await;
    fixture.capture("/me").await;
    fixture.capture("/long").await;
    let (tools, _messages) = fixture.agent();

    let read = tools
        .call("request_read", json!({ "request": 1 }))
        .await
        .unwrap();
    for part in [
        "GET /me HTTP/1.1".to_string(),
        format!("Cookie: session={HIDDEN} 1]; theme={HIDDEN} 000001]"),
        format!("Authorization: Bearer {HIDDEN} 2]"),
        format!("X-Api-Key: {HIDDEN} 3]"),
        format!("set-cookie: session={HIDDEN} 4]; Path=/; HttpOnly"),
        "200".to_string(),
        r#""user":"alice""#.to_string(),
    ] {
        assert!(read.contains(&part), "{part} in {read}");
    }
    // The same sign-in has the same number wherever it is, and a short value
    // another one.
    let other = tools.call("request_read", json!({ "request": 2 })).await;
    assert!(other.unwrap().contains(&format!(
        "Cookie: session={HIDDEN} 1]; theme={HIDDEN} 000002]"
    )));
    // The shop repeats the cookie in its body.
    let found = tools
        .call("history_search", json!({ "contains": "session" }))
        .await
        .unwrap();
    let newest = found.find("#2 GET").expect("the second request");
    assert!(newest < found.find("#1 GET").unwrap(), "{found}");
    assert!(found.ends_with("\nFirst: #1\n"), "{found}");
    let hidden = json!({ "contains": SESSION });
    let hidden = tools.call("history_search", hidden).await.unwrap();
    assert_eq!(hidden, "No request has it.\n");
    // By what stands for it, which two requests have, no answer says that there
    // is none, and none whether there is a number like it.
    for shown in [
        format!("{HIDDEN} 1]"),
        format!("session={HIDDEN} 1]"),
        format!("{HIDDEN} 99]"),
    ] {
        for field in ["contains", "query"] {
            let asked = tools.call("history_search", json!({ field: shown })).await;
            let refused = asked.unwrap_err();
            assert!(refused.contains("cannot be searched for"), "{refused}");
        }
    }
    let first = json!({ "contains": "session", "limit": 1 });
    let first = tools.call("history_search", first).await.unwrap();
    assert!(
        first.contains("#2 GET") && !first.contains("#1 GET"),
        "{first}"
    );
    assert!(first.contains("2 requests have it. Narrow it"), "{first}");
    for text in [&read, &found] {
        for value in [SESSION, TOKEN, NEXT_SESSION, "fixture-key-000111222333"] {
            assert!(!text.contains(value), "{value} in {text}");
        }
    }

    let rows = tools.call("history_search", json!({})).await.unwrap();
    let newest = rows.find("#2 GET").expect("the second request");
    assert!(newest < rows.find("#1 GET").unwrap(), "{rows}");
    assert!(rows.contains(&format!("http://{}/me 200 application/json", fixture.shop)));
    let none = tools
        .call("history_search", json!({ "status": "4xx" }))
        .await
        .unwrap();
    assert!(!none.contains('#'), "{none}");

    // A long body comes in parts, each of which says how to go on.
    let first = tools
        .call("request_read", json!({ "request": 2 }))
        .await
        .unwrap();
    assert!(
        first.contains("line 0000") && !first.contains("line 2999"),
        "{first}"
    );
    let mut from = 0;
    let mut whole = String::new();
    while whole.len() < 30_000 {
        let part = json!({ "request": 2, "response_body_from": from });
        let part = tools.call("request_read", part).await.unwrap();
        let (_, body) = part.split_once("\n\n").unwrap();
        let body = body.split("\n[").next().unwrap();
        whole.push_str(body);
        from += body.chars().count();
    }
    let sent: String = (0..3000).map(|n| format!("line {n:04}\n")).collect();
    assert_eq!(whole, sent);

    let map = tools.call("service_map", json!({})).await.unwrap();
    assert!(map.contains("GET /me") && map.contains("session"), "{map}");
    assert!(fixture.lines().iter().any(|(_, what)| matches!(
        what,
        What::Step(Step { text, record_id: Some(_), .. }) if text == "Read GET /me"
    )));
}

// A value of less than 16 characters is found by the name of its header alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_sign_in_value_is_hidden_by_the_name_of_its_header() {
    let fixture = Fixture::start().await;
    let headers = |headers: &[(&'static str, &str)]| {
        let headers = headers
            .iter()
            .map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap()));
        MessageRecord::from_headers_and_body(&headers.collect(), b"", 0)
    };
    let request = headers(&[
        ("accept", "*/*"),
        ("authorization", "Basic YWRtaW46cHc="),
        ("x-api-key", "k-55231"),
        (
            "cookie",
            "PHPSESSID=q1w2e3r; theme=a-name-that-is-long-enough-to-cut; lang=en",
        ),
        ("x-last", "end"),
    ]);
    let response = headers(&[
        ("server", "nginx/1.18.0"),
        ("set-cookie", "PHPSESSID=q9w8e7r; Path=/"),
    ]);
    let record = TransactionRecord::http(
        chrono::Utc::now(),
        "GET".into(),
        "https".into(),
        "shop.example.com".into(),
        "/me".into(),
        Some(200),
        1,
        request,
        Some(response),
        vec![],
        None,
        None,
    );
    let session = fixture.state.session().await;
    session.store.insert(record).await;
    let rule: MatchReplaceRule = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "enabled": true, "description": "Sign in",
        "scope": "request", "target": "header_name",
        "search": "", "replace": "Cookie: PHPSESSID=q1w2e3r", "regex": false,
        "case_sensitive": false,
    }))
    .unwrap();
    session.match_replace.replace_all(vec![rule]).await;
    let rescan = format!("/api/findings/rescan?session_id={}", fixture.session);
    assert!(fixture
        .post(&rescan, &json!({}))
        .await
        .status()
        .is_success());
    let (tools, _messages) = fixture.agent();

    let mut read = Vec::new();
    for (contains, shown) in [
        ("authorization", "authorization: Basic [hidden by Sniper]"),
        ("x-api-key", "x-api-key: [hidden by Sniper]"),
        (
            "phpsessid",
            "set-cookie: PHPSESSID=[hidden by Sniper]; Path=/",
        ),
        ("nginx/1.18", "server: nginx/1.18.0"),
        // Far behind the name of its header, and right behind such a header.
        ("lang", "request-headers\n"),
        ("x-last", "x-last: end"),
    ] {
        let search = json!({ "contains": contains });
        let found = tools.call("history_search", search).await.unwrap();
        assert!(found.contains(shown), "{shown} in {found}");
        read.push(found);
    }
    let list = tools.call("findings_read", json!({})).await.unwrap();
    let cookie = list.lines().find(|line| line.contains("PHPSESSID"));
    let id = cookie.unwrap_or_else(|| panic!("{list}")).split(' ').next();
    let finding = tools.call("findings_read", json!({ "id": id })).await;
    let finding = finding.unwrap();
    assert!(finding.contains("; Path=/"), "{finding}");
    read.push(finding);
    let rules = json!({ "operation": "capture.auto_replace.list" });
    read.push(tools.call("action", rules).await.unwrap());
    let values = ["q1w2e", "q9w8e", "YWRtaW4", "k-55"];
    read.retain(|text| values.iter().any(|value| text.contains(value)));
    assert!(read.is_empty(), "{read:#?}");
}

// A changed answer read as the shop's, so the agent could report what the shop
// never said.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_is_told_what_sniper_did_to_a_request() {
    let fixture = Fixture::start().await;
    let session = fixture.state.session().await;
    let rule = |scope: &str, target: &str, search: &str, replace: &str| -> MatchReplaceRule {
        serde_json::from_value(json!({
            "id": Uuid::new_v4(), "enabled": true, "description": format!("Swap the {target}"),
            "scope": scope, "target": target, "search": search, "replace": replace,
            "regex": false, "case_sensitive": true,
        }))
        .unwrap()
    };
    let rules = vec![
        rule("response", "body", "alice", "administrator"),
        rule("request", "path", "/orders/2", "/orders/1"),
    ];
    session.match_replace.replace_all(rules).await;
    fixture.capture("/me").await;
    // What the proxy keeps of a request that Intercept dropped, and of an
    // answer that ended early.
    for (status, body, note) in [
        (
            403,
            "Request dropped in intercept.",
            "Request dropped in intercept.",
        ),
        (
            200,
            "only this",
            "Failed to read upstream response body: error decoding response body",
        ),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "text/plain; charset=utf-8".parse().unwrap());
        let message =
            |body: &str| MessageRecord::from_headers_and_body(&headers, body.as_bytes(), 1024);
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            "shop.example.com".into(),
            "/me".into(),
            Some(status),
            1,
            message(""),
            Some(message(body)),
            vec![note.into()],
            None,
            None,
        );
        session.store.insert(record.clone()).await;
        if status == 200 {
            // One that no page made is listed too, and says so.
            let mut own = record;
            own.id = Uuid::new_v4();
            own.notes.clear();
            own.request.headers = ["site: none", "mode: no-cors", "dest: empty"]
                .map(|it| it.split_once(": ").unwrap())
                .map(|(name, value)| HeaderRecord {
                    name: format!("sec-fetch-{name}"),
                    value: value.into(),
                })
                .into();
            session.store.insert(own).await;
        }
    }
    fixture.state.agents.set_mode(fixture.session, Mode::Never);
    let (tools, _messages) = fixture.agent();
    let read = |number: u64| {
        let tools = tools.clone();
        async move {
            let request = json!({ "request": number });
            tools.call("request_read", request).await.unwrap()
        }
    };

    let changed = read(1).await;
    for part in [
        "Replace rule applied to the response: Swap the body",
        "Sniper changed this response",
        r#"{"user":"alice","#,
        r#"{"user":"administrator","#,
    ] {
        assert!(changed.contains(part), "{part} in {changed}");
    }
    assert!(!changed.contains("changed this request"), "{changed}");
    assert_hidden("the original", &changed);
    let dropped = read(2).await;
    assert!(dropped.contains("Sniper wrote this response"), "{dropped}");
    let ended = read(3).await;
    assert!(ended.contains("Failed to read upstream"), "{ended}");
    assert!(!ended.contains("Sniper wrote this response"), "{ended}");

    let all = json!({ "browser_requests": true });
    let rows = tools.call("history_search", all).await.unwrap();
    let row = |number: u64| {
        let begins = format!("#{number} ");
        let row = rows.lines().find(|line| line.starts_with(&begins));
        row.unwrap_or_else(|| panic!("{rows}")).to_string()
    };
    assert!(row(1).contains(" B, changed by Sniper"), "{rows}");
    assert!(row(2).ends_with("29 B, note: Request dropped in intercept."));
    assert!(!row(3).contains("changed"), "{rows}");
    assert!(!row(3).contains("browser"), "{rows}");
    assert!(row(4).ends_with(" B, sent by the browser itself"), "{rows}");

    let url = format!("http://{}/orders/2", fixture.shop);
    let open = json!({ "label": "Order", "url": url });
    tools.call("replay_open", open).await.unwrap();
    let sent = tools.call("replay_send", json!({ "tab": 1 })).await;
    let sent = sent.unwrap();
    for part in [
        "Sniper changed this request",
        "- GET /orders/2 HTTP/1.1",
        "+ GET /orders/1 HTTP/1.1",
        "Swap the path",
        "order 1",
    ] {
        assert!(sent.contains(part), "{part} in {sent}");
    }
}

// A picture, a protobuf message or a reply of a relayed service was "(binary,
// 1026 bytes)", two more than it had, and nothing gave the bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn binary_data_is_shown_as_bytes_without_what_signs_in() {
    let fixture = Fixture::start().await;
    let session = fixture.state.session().await;
    let counted: Vec<u8> = (0..1024).map(|at| (at % 256) as u8).collect();
    let password = concat!("hunt", "er22x");
    let form = [&b"\xff\x01\x0e"[..], b"password=", password.as_bytes()].concat();
    let form = [&form, &b"\xe9\x12shop"[..]].concat();
    let wide = format!("password={password}");
    let wide: Vec<u8> = wide.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let wide = [&b"\xff\xfe"[..], &wide].concat();
    // One that begins in the first part, and ends behind it.
    let long = [&[0xff; 240][..], b"password=", password.as_bytes()].concat();
    let mut headers = HeaderMap::new();
    headers.insert("content-type", "application/octet-stream".parse().unwrap());
    // Its first line says that it is a key, and is far before its last one.
    let key = "lQVYBGcAAAABDAC7\n".repeat(700);
    let key = format!("-----BEGIN PGP PRIVATE KEY BLOCK-----\n\n{key}=ab3d\n-----END");
    let key = [b"\xff\n", key.as_bytes()].concat();
    for body in [&counted, &form, &wide, &long, &key] {
        let message = |body: &[u8]| MessageRecord::from_headers_and_body(&headers, body, 1 << 16);
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            "POST".into(),
            "https".into(),
            "shop.example.com".into(),
            "/upload".into(),
            Some(200),
            1,
            message(body),
            Some(message(b"")),
            vec![],
            None,
            None,
        );
        session.store.insert(record).await;
    }
    let (tools, _messages) = fixture.agent();
    let read = |request: Value| tools.call("request_read", request);

    let first = read(json!({ "request": 1 })).await.unwrap();
    for part in [
        "(binary, 1024 bytes; 0 to 256 here)",
        "0040  40 41 42 43 44 45 46 47 48 49 4a 4b 4c 4d 4e 4f  @ABCDEFGHIJKLMNO",
        "`request_body_from`: 256 goes on.",
    ] {
        assert!(first.contains(part), "{part} in {first}");
    }
    assert!(!first.contains("\n0100  "), "{first}");
    let last = read(json!({ "request": 1, "request_body_from": 768 })).await;
    let last = last.unwrap();
    assert!(last.contains("\n03f0  f0 f1"), "{last}");
    assert!(!last.contains("goes on"), "{last}");

    let hex = |text: &str| -> String { text.bytes().map(|byte| format!("{byte:02x} ")).collect() };
    for number in [2, 3, 4] {
        let shown = read(json!({ "request": number })).await.unwrap();
        assert!(
            shown.contains("something in it is hidden)"),
            "{number}: {shown}"
        );
        for part in ["hunt", "h.u.n.t", &hex("hunt"), "68 00 75 00"] {
            assert!(!shown.contains(part), "{number}: {part} in {shown}");
        }
    }
    let shown = read(json!({ "request": 2 })).await.unwrap();
    assert!(shown.contains("password=[hidden"), "{shown}");
    assert!(shown.contains("shop"), "{shown}");

    let from = json!({ "request": 5, "request_body_from": key.len() - 200 });
    let shown = read(from).await.unwrap();
    assert!(shown.contains("something in it is hidden)"), "{shown}");
    assert!(!shown.contains("lQVYBG"), "{shown}");

    // What was relayed comes from another place, and through `action`.
    let (host, port) = fixture.shop.split_once(':').unwrap();
    let line = [b"password: ", password.as_bytes(), b"\r\n\xff"].concat();
    let mut relayed = String::new();
    for message in [
        &b"\0\x01\x02\x03\xff"[..],
        &form,
        b"Cookie: s=q1w2e3r\r\n\xff",
        &line,
    ] {
        let sent = fixture
            .post(
                &format!("/api/tcp/replay?session_id={}", fixture.session),
                &json!({
                    "target_host": host, "target_port": port.parse::<u16>().unwrap(),
                    "tls": false, "wait_ms": 50, "messages": [STANDARD.encode(message)],
                }),
            )
            .await;
        let sent: Value = sent.json().await.unwrap();
        let input = json!({ "operation": "tcp.get", "input": { "id": sent["id"] } });
        relayed += &tools.call("action", input).await.unwrap();
    }
    for part in [
        "0000  00 01 02 03 ff ",
        "password=[hidden",
        "Cookie: s=[hidden",
    ] {
        assert!(relayed.contains(part), "{part} in {relayed}");
    }
    for part in ["hunt", &hex("hunt"), "q1w2e3r"] {
        assert!(!relayed.contains(part), "{part} in {relayed}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_responses_are_told_by_what_differs() {
    let fixture = Fixture::start().await;
    let json = |date: &'static str, cookie: String| {
        [
            ("content-type", "application/json".to_string()),
            ("date", date.to_string()),
            ("set-cookie", format!("session={cookie}; Path=/")),
        ]
    };
    let one = json("Thu, 24 Dec 2026 10:00:00 GMT", SESSION.into());
    let one = one.each_ref().map(|(name, value)| (*name, value.as_str()));
    let body = format!(
        r#"{{"id":1002,"owner":"alice","access_token":"{TOKEN}","password":"swordfish1","coupon":"X"}}"#
    );
    let first = fixture.answer(200, &one, &body).await;
    let two = json("Thu, 24 Dec 2026 10:00:05 GMT", NEXT_SESSION.into());
    let two = two.each_ref().map(|(name, value)| (*name, value.as_str()));
    let body = format!(
        r#"{{"id":1003,"owner":"alice","access_token":"{TOKEN}","password":"swordfish2","total":12}}"#
    );
    let second = fixture.answer(403, &two, &body).await;
    let (tools, _messages) = fixture.agent();

    let read = json!({ "request": 2, "compared_to": 1 });
    let read = tools.call("request_read", read).await.unwrap();
    for part in [
        "#2 GET http://shop.example.com/orders compared to #1 GET http://shop.example.com/orders"
            .to_string(),
        "5 changes".to_string(),
        "status: 200 -> 403".to_string(),
        "id: 1002 -> 1003".to_string(),
        r#"coupon: "X" -> (none)"#.to_string(),
        "total: (none) -> 12".to_string(),
        "date: Thu, 24 Dec 2026 10:00:00 GMT -> Thu, 24 Dec 2026 10:00:05 GMT".to_string(),
    ] {
        assert!(read.contains(&part), "{part} in {read}");
    }
    // A value that is hidden is told by its number.
    let (real, noise) = read.split_once("By themselves").expect("both kinds");
    let hidden = |text: &str, name: &str| {
        let line = text.lines().find(|line| line.starts_with(name));
        let line = line.unwrap_or_else(|| panic!("{name} in {read}"));
        assert_eq!(line.matches(HIDDEN).count(), 2, "{line}");
    };
    hidden(real, "set-cookie: session=");
    // Of a short one it is not told at all: a site can send back a guess at it.
    assert!(!read.contains("password"), "{read}");
    assert!(
        read.contains("under 16 characters are not compared"),
        "{read}"
    );
    assert_eq!(noise.matches(" -> ").count(), 1, "{read}");
    assert!(!read.contains("alice"), "{read}");
    assert!(!read.contains("swordfish"), "{read}");
    assert_hidden("a comparison", &read);
    assert_eq!(fixture.last_step().text, "Compared GET /orders with #1");

    // The command line gives the same as data, with nothing hidden.
    let output = Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
        .args(["capture", "http", "compare"])
        .args([first.to_string(), second.to_string()])
        .env("SNIPER_DATA_DIR", &fixture.dir)
        .env("SNIPER_API_ADDR", &fixture.api)
        .env_remove("SNIPER_AGENT_TOKEN")
        .output()
        .await
        .unwrap();
    let told: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        (&told["real"], &told["noise"]),
        (&json!(6), &json!(1)),
        "{told}"
    );
    assert_eq!(
        told["changes"][0],
        json!({ "part": "status", "at": "", "old": "200", "new": "403", "noise": false })
    );

    let same = json!({ "request": 1, "compared_to": 1 });
    let same = tools.call("request_read", same).await.unwrap();
    assert!(same.contains("No changes."), "{same}");
    for (wrong, says) in [
        (json!({ "tab": 1, "compared_to": 1 }), "goes with"),
        (
            json!({ "request": 1, "compared_to": 1, "response_body_from": 5 }),
            "goes with",
        ),
        (
            json!({ "request": 1, "compared_to": 9 }),
            "HTTP has no request #9",
        ),
    ] {
        let told = tools.call("request_read", wrong).await.unwrap_err();
        assert!(told.contains(says), "{told}");
    }
}

/// A text is compared by the word, and a word can be a part of a hidden value.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_part_of_a_hidden_value_is_told_as_a_change() {
    let fixture = Fixture::start().await;
    let html = [("content-type", "text/html")];
    let page = |token: &str, name: &str| {
        format!("<script>app({{\"access_token\":\"{token}\"}})</script><b>{name}</b>")
    };
    let one = page("Qm9va3M1Zm9y.c2FsZQ7MTIzNDU2", "Alice");
    let two = page("Qm9va3M1Zm9y.cGxlYXNl8Nzg5MDEy", "Bob");
    fixture.answer(200, &html, &one).await;
    fixture.answer(200, &html, &two).await;
    let (tools, _messages) = fixture.agent();
    let read = json!({ "request": 2, "compared_to": 1 });
    let read = tools.call("request_read", read).await.unwrap();
    let real = "1 change:\nline 1: Alice -> Bob";
    assert!(read.contains(real), "{read}");
    // It is as random as the value is.
    let noise = format!("By themselves (moments, ids, random values):\nline 1: {HIDDEN} ");
    assert!(read.contains(&noise), "{read}");
    assert_eq!(read.matches(HIDDEN).count(), 2, "{read}");
    for part in ["Qm9va3M1", "c2FsZQ7", "MTIzNDU2", "cGxlYXNl8", "Nzg5MDEy"] {
        assert!(!read.contains(part), "{part} in {read}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_starts_from_a_captured_request_and_keeps_its_sign_in() {
    let fixture = Fixture::start().await;
    fixture.capture("/me").await;
    fixture
        .save_as_the_window(|workspace| {
            workspace["replay"]["tabs"] = json!([{
                "id": "mine", "type": "http", "sequence": 1,
                "request_text": "GET /mine HTTP/1.1\nHost: example.com",
                "target_scheme": "https", "target_host": "example.com", "target_port": "443",
            }]);
            workspace["replay"]["tab_sequence"] = json!(1);
            workspace["replay"]["active_tab_id"] = json!("mine");
        })
        .await;
    let (tools, _messages) = fixture.agent();
    let open = |arguments| tools.call("replay_open", arguments);

    let opened = open(json!({ "label": "Another order", "from": 1, "url": "/orders/1002?full=1" }))
        .await
        .unwrap();
    assert!(opened.contains("tab 2") && opened.contains(&format!("session={HIDDEN} 1]")));
    assert!(!opened.contains(SESSION), "{opened}");
    let tab = fixture.tab(2).await;
    let text = tab["request_text"].as_str().unwrap();
    assert!(
        text.starts_with("GET /orders/1002?full=1 HTTP/1.1\n"),
        "{text}"
    );
    assert!(text.contains(&format!("Cookie: session={SESSION}; theme=dark")));
    assert!(text.contains(&format!("Authorization: Bearer {TOKEN}")));
    assert_eq!(tab["custom_label"], "Another order");
    assert_eq!(tab["opened_by"], "Claude");
    // The person stays on the tab they are on.
    let workspace = fixture.get("/api/workspace-state").await;
    assert_eq!(workspace["replay"]["active_tab_id"], "mine");

    // Changing it changes what is named: a value that is hidden stays what it was.
    open(json!({
        "tab": 2,
        "method": "POST",
        "headers": {
            "cookie": format!("session={HIDDEN} 1]; theme=light"),
            "Authorization": null,
            "Content-Type": "application/json",
        },
        "body": "{\"id\":1002}",
    }))
    .await
    .unwrap();
    let tab = fixture.tab(2).await;
    let text = tab["request_text"].as_str().unwrap();
    assert!(
        text.starts_with("POST /orders/1002?full=1 HTTP/1.1\n"),
        "{text}"
    );
    assert!(text.contains(&format!("Cookie: session={SESSION}; theme=light")));
    assert!(!text.contains("Authorization"), "{text}");
    assert!(
        text.contains("\nContent-Type: application/json\n"),
        "{text}"
    );
    assert!(text.contains("\nContent-Length: 11\n"), "{text}");
    assert!(text.ends_with("\n\n{\"id\":1002}"), "{text}");

    // From nothing, with the sign-in of a captured request.
    let url = format!("http://{}/orders/1001", fixture.shop);
    open(json!({ "label": "Fresh", "url": url, "sign_in_from": 1 }))
        .await
        .unwrap();
    let tab = fixture.tab(3).await;
    let text = tab["request_text"].as_str().unwrap();
    assert!(text.starts_with("GET /orders/1001 HTTP/1.1\n"), "{text}");
    assert!(text.contains(SESSION) && text.contains(TOKEN), "{text}");
    assert_eq!(tab["target_scheme"], "http");

    // The scheme alone is a new place too.
    let opened = open(json!({ "from_tab": 1, "url": "http://example.com/mine" }))
        .await
        .unwrap();
    assert!(opened.contains("tab 4"), "{opened}");
    let tab = fixture.tab(4).await;
    assert_eq!(
        (&tab["target_scheme"], &tab["target_port"]),
        (&json!("http"), &json!("80"))
    );

    for (arguments, why) in [
        (
            json!({ "label": "x", "url": url, "headers": { "Authorization": format!("Bearer {HIDDEN} 2]") } }),
            "is hidden",
        ),
        (
            json!({ "label": "x", "url": format!("/orders/{HIDDEN} 1]"), "from": 1 }),
            "hidden",
        ),
        (json!({ "tab": 1, "method": "DELETE" }), "did not open"),
        (json!({ "label": "x" }), "url"),
    ] {
        let refused = open(arguments).await.unwrap_err();
        assert!(refused.contains(why), "{why} in {refused}");
    }
    assert_eq!(
        fixture.tab(1).await["request_text"],
        "GET /mine HTTP/1.1\nHost: example.com"
    );
}

// A name can be of another session, whose History the agent does not have.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_name_signs_a_request_in_only_where_it_was_saved_for() {
    let fixture = Fixture::start().await;
    let theirs = fixture.save_another_sessions_sign_in().await;

    // Nothing in this session signs in with it, and a body has it.
    let host = json!([{ "name": "Host", "value": fixture.shop }]);
    fixture
        .capture_with(&format!("/orders/{theirs}"), host)
        .await;

    let (tools, _messages) = fixture.agent();
    let open = |arguments| tools.call("replay_open", arguments);
    let hidden = |answer: Result<String, String>| {
        let text = format!("{answer:?}");
        assert!(!text.contains(theirs), "{text}");
        answer
    };
    let read = tools.call("request_read", json!({ "request": 1 })).await;
    let read = hidden(read).unwrap();
    assert!(read.contains(&format!("order {HIDDEN}")), "{read}");
    let list = tools
        .call("action", json!({ "operation": "sign_in.list" }))
        .await;
    let list = hidden(list).unwrap();
    assert!(
        list.contains("user B") && list.contains(&fixture.shop),
        "{list}"
    );

    let url = format!("http://{}/me", fixture.shop);
    let as_them = json!({ "label": "As B", "url": url, "sign_in_from": "user B" });
    let opened = hidden(open(as_them).await).unwrap();
    assert!(opened.contains(&format!("session={HIDDEN}")), "{opened}");
    let tab = fixture.tab(1).await;
    let text = tab["request_text"].as_str().unwrap();
    assert!(text.contains(&format!("session={theirs}")), "{text}");
    // The answer has it in its body, where no header says what it is.
    let send = json!({ "tab": 1 });
    let (card, told) = fixture
        .asked(&tools, "replay_send", send, Answer::Send)
        .await;
    let told = hidden(told).unwrap();
    assert!(
        told.contains(&format!("\"cookie\":\"session={HIDDEN}")),
        "{told}"
    );
    let whom = json!(card)["sign_in"].clone();
    assert_eq!(whom, "user B", "{card:?}");

    // It does not get the value for another place, and does not take it there.
    let elsewhere = url.replace("127.0.0.1", "localhost");
    let why = "user B was not saved for http://localhost";
    let there = json!({ "label": "x", "url": elsewhere, "sign_in_from": "user B" });
    let refused = hidden(open(there).await).unwrap_err();
    assert!(refused.contains(why), "{refused}");
    // Nor is it left there for the person to send, whatever it is made of.
    let host = json!([{ "name": "Host", "value": fixture.shop },
        { "name": "Cookie", "value": format!("session={theirs}") }]);
    fixture.capture_with("/orders/8", host).await;
    for made_of in [
        json!({ "tab": 1 }),
        json!({ "from_tab": 1 }),
        json!({ "from": 2 }),
        json!({ "from": 2, "url": elsewhere.replace("/me", "/orders/1") }),
        json!({ "sign_in_from": 2 }),
    ] {
        let mut there = made_of.clone();
        if there["url"].is_null() {
            there["url"] = json!(elsewhere);
        }
        let refused = hidden(open(there).await).expect_err(&made_of.to_string());
        assert!(refused.contains(why), "{refused}");
    }
    assert_eq!(fixture.tab(1).await["target_host"], "127.0.0.1");
    // The person can take it anywhere, and the agent cannot send it there.
    fixture.move_tabs_to_localhost().await;
    let refused = hidden(tools.call("replay_send", json!({ "tab": 1 })).await).unwrap_err();
    assert!(refused.contains(why), "{refused}");
    let attack = json!({ "tab": 1, "positions": ["GET /§me§"], "payloads": ["a"] });
    let refused = hidden(tools.call("fuzzer_run", attack).await).unwrap_err();
    assert!(refused.contains(why), "{refused}");
    let steps = json!([{ "tab": 1, "label": "One" }]);
    let sequence = json!({ "name": "Elsewhere", "steps": steps });
    let saved = hidden(tools.call("sequence_save", sequence).await).unwrap();
    let id = saved.split(|at: char| !at.is_ascii_hexdigit() && at != '-');
    let id = id
        .into_iter()
        .find(|it| Uuid::parse_str(it).is_ok())
        .unwrap();
    let run = json!({ "operation": "sequence.run", "input": { "id": id } });
    let refused = hidden(tools.call("action", run).await).unwrap_err();
    assert!(refused.contains(why), "{refused}");
    assert!(!format!("{:?}", fixture.lines()).contains(theirs));
}

/// The agent has only a stand-in for the value, and can still have Sniper put it
/// in the name of a header, in the body and in what is held. Nobody looks at a
/// card here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_value_goes_to_no_other_host_in_any_part_of_a_request() {
    let fixture = Fixture::start().await;
    let theirs = fixture.save_another_sessions_sign_in().await;
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let (tools, _messages) = fixture.agent();
    let url = format!("http://{}/orders/1", fixture.shop);
    let elsewhere = fixture.shop.replace("127.0.0.1", "localhost");
    let why = format!("user B was not saved for http://{elsewhere}");

    let signed_in = json!({ "label": "One", "url": url, "sign_in_from": "user B" });
    let opened = tools.call("replay_open", signed_in.clone()).await.unwrap();
    tools.call("replay_open", signed_in).await.unwrap();
    // The person has the headers below the first one be the body.
    let cut = |workspace: &mut Value| {
        let text = &mut workspace["replay"]["tabs"][1]["request_text"];
        let (host, rest) = text.as_str().unwrap().split_once("\nCookie").unwrap();
        *text = json!(format!("{host}\n\nCookie{rest}"));
    };
    fixture.save_as_the_window(cut).await;
    let text = fixture.tab(2).await["request_text"].clone();
    let (head, body) = text.as_str().unwrap().split_once("\n\n").unwrap();
    assert!(!head.contains(theirs) && body.contains(theirs), "{text}");
    fixture.move_tabs_to_localhost().await;

    let seen = fixture.seen.lock().unwrap().len();
    let mut went = Vec::new();
    let mut refused = |what: &'static str, told: Result<String, String>| {
        let Err(told) = told else {
            return went.push(what);
        };
        assert!(
            told.contains(&why) && !told.contains(theirs),
            "{what}: {told}"
        );
    };
    for position in ["§Cookie§", "§session§="] {
        let run = json!({ "tab": 1, "positions": [position], "payloads": ["X-Note"] });
        refused(position, tools.call("fuzzer_run", run).await);
    }
    let send = json!({ "tab": 2 });
    refused("the body", tools.call("replay_send", send).await);

    let held: sniper::intercept::InterceptRecord = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "started_at": "2026-12-23T00:00:00Z", "peer_addr": "",
        "is_websocket": false,
        "request": {
            "scheme": "http", "host": fixture.shop, "method": "GET", "path": "/orders/1",
            "headers": [{ "name": "Host", "value": fixture.shop },
                { "name": "Cookie", "value": format!("session={theirs}") }],
            "body": "", "body_encoding": "utf8", "preview_truncated": false,
        },
    }))
    .unwrap();
    let (id, session) = (held.id, fixture.state.session().await);
    let queue = session.clone();
    let _held = tokio::spawn(async move { queue.intercepts.enqueue(held).await });
    while session.intercepts.held().await == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let stand_in = opened.split(HIDDEN).nth(1).unwrap().split(']').next();
    let stand_in = format!("{HIDDEN}{}]", stand_in.unwrap());
    let forward = |host: &str| {
        let content =
            format!("GET /orders/2 HTTP/1.1\nHost: {host}\nCookie: session={stand_in}\n\n");
        json!({ "operation": "capture.intercept.forward", "input": { "id": id },
            "content": content })
    };
    refused(
        "what is held",
        tools.call("action", forward(&elsewhere)).await,
    );
    assert!(went.is_empty(), "sent to {elsewhere}: {went:?}");
    assert_eq!(fixture.seen.lock().unwrap().len(), seen);
    let mut moved = forward(&fixture.shop);
    moved["content"] = json!(format!("GET /orders/{stand_in} HTTP/1.1\n\n"));
    let told = tools.call("action", moved).await.unwrap_err();
    assert!(told.contains("did not stand there"), "{told}");
    tools.call("action", forward(&fixture.shop)).await.unwrap();
}

/// Under 16 characters a saved value is told by its name alone, and one who
/// types many could try them all: each way to leave one in Sniper, or to be
/// refused before the person is asked, says the same of a right guess and of a
/// wrong one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guess_at_a_short_saved_value_is_told_by_a_send_alone() {
    const THEIRS: &str = "alice-7315";
    let fixture = Fixture::start().await;
    fixture.save_as_user_b(THEIRS).await;
    let cookie = |value: &str| {
        json!([{ "name": "Host", "value": fixture.shop },
            { "name": "Cookie", "value": format!("session={value}") }])
    };
    // One that nobody saved, so that a value is hidden in this field.
    fixture.capture_with("/orders/1", cookie("bob-1")).await;
    let shop = format!("http://{}/me", fixture.shop);
    let elsewhere = shop.replace("127.0.0.1", "localhost");
    let (tools, _messages) = fixture.agent();
    let mut told = Vec::new();
    for guess in [THEIRS, "alice-7316"] {
        let mut answers = Vec::new();
        let open = |change: Value| {
            let tools = tools.clone();
            async move { tools.call("replay_open", change).await }
        };
        let number = |answer: &Result<String, String>| -> usize {
            let text = answer.as_ref().unwrap();
            let (_, tab) = text.split_once(" tab ").unwrap();
            tab.split('.').next().unwrap().parse().unwrap()
        };
        let typed = json!({ "Cookie": format!("session={guess}") });
        // A header can stand in the name of another one.
        let mut hidden_in_a_name = serde_json::Map::new();
        hidden_in_a_name.insert(format!("Cookie: session={guess}; x"), json!("1"));
        for headers in [typed.clone(), json!(hidden_in_a_name)] {
            answers.push(open(json!({ "url": elsewhere, "headers": headers })).await);
        }
        // What is left there is changed later.
        let there = number(&answers[0]);
        answers.push(open(json!({ "tab": there, "method": "POST" })).await);
        answers.push(open(json!({ "from_tab": there, "url": "/orders/1" })).await);

        // It was left where it belongs, and goes from there.
        let at_home = open(json!({ "url": shop, "headers": typed })).await;
        let home = number(&at_home);
        let shown = at_home.as_ref().unwrap().split(HIDDEN).nth(1).unwrap();
        let shown = format!("session={HIDDEN}{}]", shown.split(']').next().unwrap());
        answers.push(at_home);
        answers.push(open(json!({ "from_tab": home, "url": elsewhere })).await);
        let by_number = json!({ "from": 1, "url": elsewhere, "headers": { "Cookie": shown } });
        answers.push(open(by_number).await);
        let by_number = json!({ "tab": there, "headers": { "Cookie": shown } });
        answers.push(open(by_number).await);
        let file = json!({ "name": "a.txt", "text": format!("Cookie: session={guess}") });
        tools.call("file_write", file).await.unwrap();
        let file = tools.call("file_read", json!({ "file": "a.txt" })).await;
        let shown = file.as_ref().unwrap().split(HIDDEN).nth(1).unwrap();
        let shown = format!("session={HIDDEN}{}]", shown.split(']').next().unwrap());
        let by_number = json!({ "from": 1, "url": elsewhere, "headers": { "Cookie": shown } });
        answers.push(open(by_number).await);

        // As whom a request of its own goes is what it asks there.
        let id = fixture.tab(open_write(&tools, &shop, guess).await).await["id"].clone();
        let preview = json!({ "operation": "access.change",
            "input": { "tab_id": id, "dry_run": true } });
        answers.push(tools.call("action", preview).await);

        // What the mode refuses is refused for that alone.
        fixture.state.agents.set_mode(fixture.session, Mode::Look);
        answers.push(tools.call("replay_send", json!({ "tab": there })).await);
        let run = json!({ "tab": there, "positions": ["/§me§"], "payloads": ["a"] });
        answers.push(tools.call("fuzzer_run", run).await);
        let steps = json!([{ "tab": there, "label": "One" }]);
        let save = json!({ "name": "Elsewhere", "steps": steps });
        let saved = tools.call("sequence_save", save).await;
        let id = saved.as_ref().unwrap().split("id is ").nth(1).unwrap()[..36].to_string();
        answers.push(saved);
        let run = json!({ "operation": "sequence.run", "input": { "id": id } });
        answers.push(tools.call("action", run).await);
        fixture.state.agents.set_mode(fixture.session, Mode::Ask);

        // The same card comes up, and a yes does not take it there.
        let send = json!({ "tab": there });
        let (card, sent) = fixture
            .asked(&tools, "replay_send", send, Answer::Send)
            .await;
        assert_eq!(json!(card)["sign_in"], Value::Null, "{card:?}");
        let why = format!("user B was not saved for {}", elsewhere.replace("/me", ""));
        match guess == THEIRS {
            true => assert!(sent.unwrap_err().contains(&why)),
            false => assert!(sent.unwrap().contains("Response"), "{guess}"),
        }
        told.push(answers);
    }
    let [right, wrong] = &told[..] else {
        unreachable!()
    };
    let words = |answer: &Result<String, String>| match answer {
        Ok(text) => format!("done: {}", without_what_changes(text)),
        Err(text) => format!("refused: {}", without_what_changes(text)),
    };
    let answers = right.iter().zip(wrong).enumerate();
    let differ = answers.filter(|(_, (right, wrong))| words(right) != words(wrong));
    let differ: Vec<_> = differ.collect();
    assert!(differ.is_empty(), "{differ:#?}");
}

/// A tab with a write that has this cookie, and its number.
async fn open_write(tools: &Tools, url: &str, cookie: &str) -> u64 {
    let headers = json!({ "Cookie": format!("session={cookie}") });
    let open = json!({ "url": url, "method": "POST", "headers": headers });
    let opened = tools.call("replay_open", open).await.unwrap();
    let (_, tab) = opened.split_once(" tab ").unwrap();
    tab.split('.').next().unwrap().parse().unwrap()
}

/// What the agent did not write is checked as ever, whatever its length.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_saved_value_is_left_for_no_other_host() {
    const THEIRS: &str = "alice-7315";
    let fixture = Fixture::start().await;
    fixture.save_as_user_b(THEIRS).await;
    for value in [THEIRS, "bob-1"] {
        let headers = json!([{ "name": "Host", "value": fixture.shop },
            { "name": "Cookie", "value": format!("session={value}") }]);
        fixture.capture_with("/orders/1", headers).await;
    }
    let shop = format!("http://{}/me", fixture.shop);
    let elsewhere = shop.replace("127.0.0.1", "localhost");
    let (tools, _messages) = fixture.agent();
    let open = |change: Value| tools.call("replay_open", change);
    let read = tools.call("request_read", json!({ "request": 1 })).await;
    let read = read.unwrap();
    let shown = read.split(HIDDEN).nth(1).unwrap().split(']').next();
    let shown = json!({ "Cookie": format!("session={HIDDEN}{}]; a=b", shown.unwrap()) });

    // It goes back to its own host.
    let at_home = json!({ "from": 1, "url": "/me", "headers": shown });
    open(at_home).await.unwrap();
    let text = fixture.tab(1).await["request_text"].to_string();
    assert!(text.contains(&format!("session={THEIRS}; a=b")), "{text}");
    // That of a request nobody saved goes anywhere with it.
    open(json!({ "from": 2, "url": elsewhere })).await.unwrap();

    let why = "user B was not saved for http://localhost";
    let own = "goes back only to the host it was read at";
    let stays = "does not go to another host with it";
    for (change, why) in [
        (json!({ "from": 1, "url": elsewhere }), why),
        (json!({ "url": elsewhere, "sign_in_from": 1 }), why),
        (json!({ "url": elsewhere, "sign_in_from": "user B" }), why),
        (
            json!({ "from": 1, "url": elsewhere, "headers": shown }),
            own,
        ),
        (
            json!({ "from": 2, "url": elsewhere, "headers": shown }),
            own,
        ),
        (json!({ "tab": 2, "headers": shown }), own),
        (json!({ "tab": 1, "url": elsewhere }), stays),
        (json!({ "from_tab": 1, "url": elsewhere }), stays),
    ] {
        let refused = open(change.clone()).await.expect_err(&change.to_string());
        assert!(refused.contains(why), "{change}: {refused}");
    }
    // A longer one that nothing but its name tells is no guess.
    let address = "user=kim.example@mail.example.com";
    let headers = json!([{ "name": "Host", "value": fixture.shop },
        { "name": "Cookie", "value": address }]);
    fixture.capture_with("/orders/1", headers).await;
    let save = json!({ "session_id": fixture.session, "request": "3", "name": "user C" });
    let saved = fixture.post("/api/sign-ins", &save).await;
    assert!(saved.status().is_success());
    let read = tools.call("request_read", json!({ "request": 3 })).await;
    let read = read.unwrap();
    let shown = read.split(HIDDEN).nth(1).unwrap().split(']').next();
    let shown = json!({ "Cookie": format!("user={HIDDEN}{}]", shown.unwrap()) });
    let there = json!({ "from": 3, "url": elsewhere, "headers": shown });
    let refused = open(there).await.unwrap_err();
    assert!(refused.contains("user C was not saved for"), "{refused}");
    let workspace = fixture.get("/api/workspace-state").await;
    for tab in workspace["replay"]["tabs"].as_array().unwrap() {
        let is_there = tab["target_host"] == "localhost";
        let has_it = tab["request_text"].as_str().unwrap().contains(THEIRS);
        assert!(!(is_there && has_it), "{tab}");
    }
    // The person has it there: they can send it, and the agent cannot.
    fixture.move_tabs_to_localhost().await;
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let seen = fixture.seen.lock().unwrap().len();
    let run = json!({ "tab": 1, "positions": ["/§me§"], "payloads": ["orders/1"] });
    for (tool, arguments) in [("replay_send", json!({ "tab": 1 })), ("fuzzer_run", run)] {
        let refused = tools.call(tool, arguments).await.expect_err(tool);
        assert!(refused.contains(why), "{tool}: {refused}");
    }
    assert_eq!(fixture.seen.lock().unwrap().len(), seen);
}

/// A short value is hidden by the name of its field alone, so the agent read it
/// in the answer once it had it put in a field with another name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hidden_value_is_not_shown_by_another_field() {
    const PASSWORD: &str = "bobs-Secret-9";
    let fixture = Fixture::start().await;
    fixture.state.agents.set_mode(fixture.session, Mode::Never);
    let (tools, _messages) = fixture.agent();
    let login = json!({
        "session_id": fixture.session,
        "request": {
            "scheme": "http", "host": fixture.shop, "method": "POST", "path": "/login",
            "headers": [{ "name": "Host", "value": fixture.shop }],
            "body": json!({ "user": "bob", "password": PASSWORD }).to_string(),
        },
    });
    let sent = fixture.post("/api/replay/send", &login).await;
    assert!(sent.status().is_success(), "{}", sent.text().await.unwrap());
    let rule = json!({
        "id": Uuid::new_v4(), "enabled": false, "description": "Sign in", "scope": "request",
        "target": "header_value", "search": "", "replace": "Cookie: sid=a1b2",
        "regex": false, "case_sensitive": false,
    });
    let rules = serde_json::from_value(json!([rule])).unwrap();
    let session = fixture.state.session().await;
    session.match_replace.replace_all(rules).await;
    let proxy = json!({ "session_id": fixture.session, "upstream_proxy": {
        "enabled": false, "url": "http://127.0.0.1:9", "username": "bob", "password": "Hunter",
    }});
    let set = fixture.post("/api/runtime", &proxy).await;
    assert!(set.status().is_success(), "{}", set.text().await.unwrap());

    let read = tools.call("request_read", json!({ "request": 1 })).await;
    let read = read.unwrap();
    let mut shown = Vec::new();
    for operation in ["capture.auto_replace.list", "capture.proxy.get"] {
        let list = json!({ "operation": operation });
        shown.push(tools.call("action", list).await.unwrap());
    }
    let stand_in = |text: &str| {
        let (_, from) = text.split_once(HIDDEN).expect("something hidden");
        format!("{HIDDEN}{}]", from.split_once(']').unwrap().0)
    };
    let password = stand_in(&read);
    let set = |operation: &str, content: String| {
        let operation = format!("capture.{operation}");
        json!({ "operation": operation, "content": content })
    };
    let (rules, proxy) = (&shown[0], &shown[1]);
    let mut told = Vec::new();
    for body in [
        json!({ "login": { "user": "bob", "pw": password } }).to_string(),
        format!("user={password}"),
        password.clone(),
    ] {
        let open = json!({ "from": 1, "body": body });
        told.push(tools.call("replay_open", open.clone()).await);
        let steps = json!([{ "request": 1, "body": body }]);
        let save = json!({ "name": "Log in", "steps": steps });
        told.push(tools.call("sequence_save", save).await);
    }
    for (operation, content) in [
        (
            "auto_replace.set",
            rules.replace("Sign in", &stand_in(rules)),
        ),
        ("auto_replace.set", rules.replace("Cookie:", "X-Note:")),
        (
            "proxy.configure",
            proxy.replace("http://127.0.0.1:9", &stand_in(proxy)),
        ),
    ] {
        told.push(tools.call("action", set(operation, content)).await);
    }
    for told in told {
        let refused = told.unwrap_err();
        assert!(refused.contains("did not stand there"), "{refused}");
    }

    let body = json!({ "user": "eve", "password": password }).to_string();
    let open = json!({ "from": 1, "body": body });
    let opened = tools.call("replay_open", open).await.unwrap();
    assert!(!opened.contains(PASSWORD), "{opened}");
    let text = fixture.tab(1).await["request_text"].to_string();
    assert!(text.contains(PASSWORD) && text.contains("eve"), "{text}");
    for (operation, content) in [
        ("auto_replace.set", rules.replace("Sign in", "Sign bob in")),
        (
            "proxy.configure",
            proxy.replace("127.0.0.1:9", "127.0.0.1:8"),
        ),
    ] {
        tools.call("action", set(operation, content)).await.unwrap();
    }
    let rules = session.match_replace.snapshot().await;
    assert_eq!(rules[0].description, "Sign bob in");
    assert_eq!(rules[0].replace, "Cookie: sid=a1b2");
    let proxy = session.runtime.snapshot().await.upstream_proxy;
    assert_eq!(proxy.url, "http://127.0.0.1:8");
    assert_eq!(proxy.password, "Hunter");
}

// A step writes what it took in the form of its place, and nobody had to encode
// anything: Base64 has a `+`, a `/` or a `=` nearly always.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_value_that_sniper_encoded_goes_to_no_other_host() {
    let fixture = Fixture::start().await;
    let (theirs, encoded) = (
        "5d2e8/0a1b3c+d6e7f8091a==",
        "5d2e8%2F0a1b3c%2Bd6e7f8091a%3D%3D",
    );
    fixture.save_as_user_b(theirs).await;
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let (tools, _messages) = fixture.agent();
    let shop = format!("http://{}", fixture.shop);
    let elsewhere = shop.replace("127.0.0.1", "localhost");
    let refused = |what: &str, told: &str| {
        let why = format!("user B was not saved for {elsewhere}");
        assert!(told.contains(&why), "{what}: {told}");
        assert!(
            !told.contains(theirs) && !told.contains(encoded),
            "{what}: {told}"
        );
    };
    for open in [
        json!({ "url": format!("{shop}/me"), "sign_in_from": "user B" }),
        json!({ "url": format!("{shop}/orders/1") }),
    ] {
        tools.call("replay_open", open).await.unwrap();
    }

    let mut query = json!({ "tab": 2, "url": "/orders/1?x={{x}}" });
    let mut form = json!({
        "tab": 2, "url": "/search", "method": "POST", "body": "q={{x}}",
        "headers": { "Content-Type": "application/x-www-form-urlencoded" },
    });
    let places = [("a query", &mut query), ("a form", &mut form)];
    for (what, step) in places {
        let path = step["url"].as_str().unwrap().to_string();
        for host in [&shop, &elsewhere] {
            step["url"] = json!(format!("{host}{path}"));
            let extract = json!([{ "name": "x", "body": "session=([^\"]+)" }]);
            let save = json!({ "name": what, "steps": [{ "tab": 1, "extract": extract }, step] });
            let saved = tools.call("sequence_save", save).await.unwrap();
            let id = &saved.split("id is ").nth(1).unwrap()[..36];
            let run = json!({ "operation": "sequence.run", "input": { "id": id } });
            let told = tools.call("action", run).await.unwrap_or_else(|told| told);
            match host == &shop {
                true => assert!(told.contains("\"completed\""), "{what}: {told}"),
                false => refused(what, &told),
            }
        }
    }

    // The Fuzzer starts from what went to the shop.
    let rows = fixture.get("/api/transactions").await;
    let mut numbers = Vec::new();
    for path in [format!("/orders/1?x={encoded}"), "/search".to_string()] {
        let mut rows = rows.as_array().unwrap().iter();
        let row = rows.find(|row| row["path"] == path && row["host"] == fixture.shop);
        numbers.push(row.unwrap_or_else(|| panic!("{path}"))["sequence"].clone());
    }
    for number in numbers {
        // It reads as hidden there too, and is not found by a guess.
        let read = json!({ "request": number });
        let read = tools.call("request_read", read).await.unwrap();
        assert!(!read.contains(encoded) && read.contains(HIDDEN), "{read}");
        tools
            .call("replay_open", json!({ "from": number }))
            .await
            .unwrap();
    }
    let guess = json!({ "contains": "=5d2e8%2F0a" });
    let told = tools.call("history_search", guess).await.unwrap();
    assert!(told.contains("No request has it"), "{told}");
    fixture.move_tabs_to_localhost().await;
    for (what, tab, position) in [("the query", 3, "/orders/§1§"), ("the form", 4, "§q§=")] {
        let run = json!({ "tab": tab, "positions": [position], "payloads": ["2"] });
        let told = tools
            .call("fuzzer_run", run)
            .await
            .unwrap_or_else(|told| told);
        refused(what, &told);
    }
    let hosts = fixture.get("/api/transactions").await;
    let mut hosts = hosts.as_array().unwrap().iter();
    assert!(!hosts
        .any(|row| row["host"].as_str().unwrap().contains("localhost") && row["status"] == 200));
}

// Two steps with a piece each would show it all: a piece reads as any text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sequence_of_the_agent_takes_no_piece_of_a_hidden_value() {
    let fixture = Fixture::start().await;
    let theirs = fixture.save_another_sessions_sign_in().await;
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let (tools, _messages) = fixture.agent();
    let shop = format!("http://{}", fixture.shop);
    for open in [
        json!({ "url": format!("{shop}/me"), "sign_in_from": "user B" }),
        json!({ "url": format!("{shop}/orders/1") }),
    ] {
        tools.call("replay_open", open).await.unwrap();
    }
    let run = |tab: u64, from: &'static str, pattern: &'static str| {
        let (tools, shop) = (tools.clone(), &shop);
        async move {
            let extract = json!([{ "name": "x", from: pattern }]);
            let last = json!({ "tab": 2, "url": format!("{shop}/orders/9?x={{{{x}}}}") });
            let save = json!({ "name": "x", "steps": [{ "tab": tab, "extract": extract }, last] });
            let saved = tools.call("sequence_save", save).await.unwrap();
            let id = &saved.split("id is ").nth(1).unwrap()[..36];
            let run = json!({ "operation": "sequence.run", "input": { "id": id } });
            tools.call("action", run).await
        }
    };
    for (tab, from, pattern) in [
        (1, "body", "session=(.{16})"),
        (1, "body", "session=.{16}([^\"]+)"),
        (1, "body", "(.{4})\"}$"),
        (1, "header", "set-cookie: session=(.{4})"),
        (1, "header", "set-cookie: (session=.{4})"),
    ] {
        let told = run(tab, from, pattern).await.unwrap_err();
        let why = "Extraction x takes a part of a value that is hidden from the agent";
        assert!(told.contains(why), "{pattern}: {told}");
        let rows = fixture.get("/api/transactions").await;
        let mut rows = rows.as_array().unwrap().iter();
        assert!(!rows.any(|row| row["path"].as_str().unwrap().contains("/orders/9")));
    }
    for (tab, from, pattern) in [
        (1, "body", "session=([0-9a-f]+)"),
        (1, "body", "(sess)ion"),
        (1, "header", "set-cookie: session=([^;]+)"),
        (1, "header", "set-cookie"),
    ] {
        let told = run(tab, from, pattern).await.unwrap();
        assert!(told.contains("\"completed\""), "{pattern}: {told}");
    }
    let read = tools
        .call("history_search", json!({ "query": "/orders/9" }))
        .await;
    let read = read.unwrap();
    assert!(
        !read.contains(&theirs[..4]) && !read.contains(&NEXT_SESSION[..4]),
        "{read}"
    );
}

// This session has the value nowhere in a header that says what it is, so only
// the saved sign-ins tell that it signs somebody in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_value_of_another_session_is_hidden_however_it_is_read() {
    let fixture = Fixture::start().await;
    let theirs = fixture.save_another_sessions_sign_in().await;
    let session = fixture.state.session().await;
    let rule: MatchReplaceRule = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "enabled": true, "description": "Swap the user",
        "scope": "response", "target": "body", "search": "alice", "replace": theirs,
        "regex": false, "case_sensitive": true,
    }))
    .unwrap();
    session.match_replace.replace_all(vec![rule]).await;
    fixture.capture("/me").await;
    let text = [("content-type", "text/plain"), ("x-trace", theirs)];
    let error = format!("You have an error in your SQL syntax near '{theirs}'");
    fixture.answer(500, &text, &error).await;
    fixture.answer(200, &text, "user carol").await;
    fixture.answer(200, &text, &format!("user {theirs}")).await;
    let mut headers = HeaderMap::new();
    headers.insert("content-type", "application/octet-stream".parse().unwrap());
    let wide: Vec<u8> = theirs.encode_utf16().flat_map(u16::to_le_bytes).collect();
    for value in [theirs.as_bytes(), &wide] {
        let body = [&b"\xff\x01\x20"[..], value, b"\xe9\x12"].concat();
        let message = MessageRecord::from_headers_and_body(&headers, &body, 4096);
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            "POST".into(),
            "https".into(),
            "shop.example.com".into(),
            "/upload".into(),
            Some(200),
            1,
            message.clone(),
            Some(message),
            vec![],
            None,
            None,
        );
        session.store.insert(record).await;
    }
    let rescan = format!("/api/findings/rescan?session_id={}", fixture.session);
    let rescan = fixture.post(&rescan, &json!({})).await;
    assert!(rescan.status().is_success());
    let (tools, _messages) = fixture.agent();
    let list = tools.call("findings_read", json!({})).await.unwrap();
    let id = list.lines().find(|line| line.contains("SQL"));
    let id = id.unwrap_or_else(|| panic!("{list}")).split(' ').next();

    let hex: String = theirs.bytes().map(|byte| format!("{byte:02x} ")).collect();
    let shapes = [
        &theirs[..8],
        &theirs[24..],
        &hex[..24],
        "35 00 64 00",
        "5.d.2.e",
    ];
    let mut seen = Vec::new();
    for (what, tool, arguments) in [
        (
            "what a rule changed",
            "request_read",
            json!({ "request": 1 }),
        ),
        (
            "a body and a header",
            "request_read",
            json!({ "request": 2 }),
        ),
        (
            "a comparison",
            "request_read",
            json!({ "request": 4, "compared_to": 3 }),
        ),
        ("bytes", "request_read", json!({ "request": 5 })),
        (
            "bytes, two a letter",
            "request_read",
            json!({ "request": 6 }),
        ),
        (
            "a search",
            "history_search",
            json!({ "contains": "sql syntax" }),
        ),
        (
            "a search of a header",
            "history_search",
            json!({ "contains": "x-trace" }),
        ),
        ("a finding", "findings_read", json!({ "id": id })),
        (
            "the rules",
            "action",
            json!({ "operation": "capture.auto_replace.list" }),
        ),
    ] {
        let read = tools.call(tool, arguments).await.unwrap();
        // Each of them has the value, so each says that something is hidden.
        let told = read.contains("hidden");
        if !told || shapes.iter().any(|shape| read.contains(shape)) {
            seen.push((what, read));
        }
    }
    assert!(seen.is_empty(), "{seen:#?}");
}

// An object has a name once, and a request can have a header twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_header_can_be_there_more_than_once() {
    let fixture = Fixture::start().await;
    let other = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
    let headers = json!([
        { "name": "Host", "value": fixture.shop },
        { "name": "Cookie", "value": format!("session={SESSION}") },
        { "name": "Cookie", "value": format!("other={other}") },
        { "name": "X-Forwarded-For", "value": "192.0.2.1" },
        { "name": "X-Forwarded-For", "value": "192.0.2.2" },
        { "name": "Accept", "value": "*/*" },
    ]);
    fixture.capture_with("/orders/1", headers).await;
    let (tools, _messages) = fixture.agent();
    let head = |text: &Value| -> Vec<String> {
        let lines = text.as_str().unwrap().lines().skip(2);
        lines.map(|line| line.to_ascii_lowercase()).collect()
    };
    let cookies = [
        format!("cookie: session={SESSION}"),
        format!("cookie: other={other}"),
    ];

    // What it does not name stays, each at its place.
    let open = json!({ "from": 1, "headers": { "Accept": "text/html" } });
    tools.call("replay_open", open).await.unwrap();
    let text = head(&fixture.tab(1).await["request_text"]);
    let was = [
        &*cookies[0],
        &*cookies[1],
        "x-forwarded-for: 192.0.2.1",
        "x-forwarded-for: 192.0.2.2",
        "accept: text/html",
    ];
    assert_eq!(text, was);

    // A list is the header as many times, with the values it does not see.
    let headers = json!({
        "x-forwarded-for": ["127.0.0.1", "10.0.0.1", "10.0.0.2"],
        "Cookie": [format!("session={HIDDEN} 1]"), format!("other={HIDDEN} 2]"), "third=3"],
        "X-New": ["a", "b"],
        "Accept": [],
    });
    let changed = tools.call("replay_open", json!({ "tab": 1, "headers": headers }));
    let changed = changed.await.unwrap();
    assert!(!changed.contains(SESSION) && !changed.contains(other));
    let text = head(&fixture.tab(1).await["request_text"]);
    let now = [
        &*cookies[0],
        &*cookies[1],
        "cookie: third=3",
        "x-forwarded-for: 127.0.0.1",
        "x-forwarded-for: 10.0.0.1",
        "x-forwarded-for: 10.0.0.2",
        "x-new: a",
        "x-new: b",
    ];
    assert_eq!(text, now);

    // One text is the header once, and null is none of it.
    let headers = json!({ "X-Forwarded-For": "192.0.2.9", "x-new": null });
    let change = json!({ "tab": 1, "headers": headers });
    tools.call("replay_open", change).await.unwrap();
    let text = head(&fixture.tab(1).await["request_text"]);
    let now = [
        &*cookies[0],
        &*cookies[1],
        "cookie: third=3",
        "x-forwarded-for: 192.0.2.9",
    ];
    assert_eq!(text, now);

    // A step of a sequence takes them the same way.
    let steps = json!([{ "request": 1, "headers": { "X-Forwarded-For": ["a", "b", "c"] } }]);
    let save = json!({ "name": "Orders", "steps": steps });
    tools.call("sequence_save", save).await.unwrap();
    let all = fixture.get("/api/sequences").await;
    let headers = all[0]["steps"][0]["request"]["headers"].as_array().unwrap();
    let theirs = headers.iter().filter(|header| {
        let name = header["name"].as_str().unwrap();
        name.eq_ignore_ascii_case("x-forwarded-for")
    });
    let theirs: Vec<_> = theirs.map(|header| &header["value"]).collect();
    assert_eq!(theirs, ["a", "b", "c"]);

    let wrong = json!({ "tab": 1, "headers": { "X-New": 1 } });
    let wrong = tools.call("replay_open", wrong).await.unwrap_err();
    assert!(wrong.contains("a text, a list of texts or null"), "{wrong}");
}

/// A tab goes to its target, whatever its `Host` says. A whole URL is a place
/// to go to also where that `Host` names it already; a `Host` alone is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whole_url_sets_where_a_tab_goes() {
    let fixture = Fixture::start().await;
    fixture
        .save_as_the_window(|workspace| {
            workspace["replay"]["tabs"] = json!([{
                "id": "mine", "type": "http", "sequence": 1,
                "base_request": {
                    "scheme": "http", "host": "127.0.0.1:9", "method": "GET", "path": "/mine",
                    "headers": [{ "name": "Host", "value": "127.0.0.1:10" }],
                    "body": "", "body_encoding": "utf8", "preview_truncated": false,
                },
                "request_text": "GET /mine HTTP/1.1\nHost: 127.0.0.1:10",
                "target_scheme": "http", "target_host": "127.0.0.1", "target_port": "9",
            }]);
            workspace["replay"]["tab_sequence"] = json!(1);
            workspace["replay"]["active_tab_id"] = json!("mine");
        })
        .await;
    let (tools, _messages) = fixture.agent();
    for (change, port) in [
        (json!({ "url": "http://127.0.0.1:10/mine" }), "10"),
        (json!({ "url": "/other" }), "9"),
        (json!({ "headers": { "Host": "example.com" } }), "9"),
    ] {
        let mut open = change.clone();
        open["from_tab"] = json!(1);
        let opened = tools.call("replay_open", open).await.unwrap();
        assert!(
            opened.contains(&format!("It goes to http://127.0.0.1:{port}.")),
            "{change}: {opened}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_leaves_when_the_person_lets_it() {
    let fixture = Fixture::start().await;
    fixture.capture("/me").await;
    let (tools, _messages) = fixture.agent();
    tools
        .call(
            "replay_open",
            json!({ "label": "Order", "from": 1, "url": "/orders/1002" }),
        )
        .await
        .unwrap();
    let send = || {
        let tools = tools.clone();
        tokio::spawn(async move { tools.call("replay_send", json!({ "tab": 1 })).await })
    };

    // While the card waits the agent can read on, and the person can change
    // the tab: what is sent is what the tab holds then.
    let sending = send();
    let card = fixture.card().await;
    assert!(tools.call("history_search", json!({})).await.is_ok());
    assert!(fixture.seen.lock().unwrap().is_empty());
    fixture
        .save_as_the_window(|workspace| {
            let text = &mut workspace["replay"]["tabs"][0]["request_text"];
            *text = json!(text.as_str().unwrap().replace("1002", "1003"));
        })
        .await;
    fixture.press(card, Answer::Send).await;
    let answer = sending.await.unwrap().unwrap();
    for part in [
        "#2: GET /orders/1003",
        "The person changed it first",
        "GET /orders/1003 HTTP/1.1",
        "Response 200",
        "order 1003",
    ] {
        assert!(answer.contains(part), "{part} in {answer}");
    }
    assert!(!answer.contains(SESSION), "{answer}");
    assert_eq!(
        *fixture.seen.lock().unwrap(),
        [(
            "/orders/1003".to_string(),
            format!("session={SESSION}; theme=dark"),
            format!("Bearer {TOKEN}"),
        )]
    );
    let tab = fixture.tab(1).await;
    assert_eq!(tab["response_record"]["status"], 200);
    assert_eq!(tab["history_entries"].as_array().unwrap().len(), 1);
    assert!(fixture.lines().iter().any(|(_, what)| matches!(
        what,
        What::Step(Step { text, record_id: Some(_), .. }) if text == "Sent GET /orders/1003 200"
    )));

    let sending = send();
    let card = fixture.card().await;
    fixture.press(card, Answer::Skip).await;
    let refused = sending.await.unwrap().unwrap_err();
    assert!(refused.contains("skipped"), "{refused}");
    assert_eq!(fixture.seen.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_leaves_with_its_body() {
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    let url = format!("http://{}/search", fixture.shop);
    tools
        .call(
            "replay_open",
            json!({ "label": "Search", "url": url, "method": "POST", "body": "name=alice" }),
        )
        .await
        .unwrap();
    let text = fixture.tab(1).await["request_text"].to_string();
    assert!(text.contains("Content-Length: 10"), "{text}");
    let sending = tokio::spawn(async move { tools.call("replay_send", json!({ "tab": 1 })).await });
    let card = fixture.card().await;
    fixture.press(card, Answer::Send).await;
    let answer = sending.await.unwrap().unwrap();
    assert!(answer.contains("found name=alice"), "{answer}");
}

// Two hundred of them stood where the requests of the session should have been.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_in_another_charset_reads_as_the_window_shows_it() {
    let fixture = Fixture::start().await;
    let kind = [("content-type", "text/html; charset=euc-kr")];
    let page = format!("<p>로그인 실패</p>{}끝", "가".repeat(12_000));
    let length = page.chars().count();
    let (page, _, _) = encoding_rs::EUC_KR.encode(&page);
    fixture.answer(200, &kind, &page).await;
    let (tools, _messages) = fixture.agent();
    let read = tools.call("request_read", json!({ "request": 1 })).await;
    let read = read.unwrap();
    assert!(read.contains("<p>로그인 실패</p>가가"), "{read}");
    assert!(!read.contains("binary"), "{read}");
    let rest = json!({ "request": 1, "response_body_from": 12_000 });
    let rest = tools.call("request_read", rest).await.unwrap();
    assert!(rest.contains("가가끝"), "{rest}");
    let behind = json!({ "request": 1, "response_body_from": 99_999 });
    let behind = tools.call("request_read", behind).await.unwrap();
    let ends = format!("\n\n(It ends at character {length}.)");
    assert!(behind.ends_with(&ends), "{behind}");
    let found = tools
        .call("history_search", json!({ "contains": "로그인 실패" }))
        .await
        .unwrap();
    assert!(found.contains("#1 GET"), "{found}");
}

/// The operations that the list of tools names, each in full.
fn operations(described: &Value) -> Vec<String> {
    let list = described["result"]["tools"].as_array().unwrap();
    let action = list.iter().find(|tool| tool["name"] == "action").unwrap();
    let lines = action["description"].as_str().unwrap().lines().skip(1);
    lines
        .flat_map(|line| {
            let (group, names) = line.split_once(": ").unwrap();
            names.split(' ').map(move |name| format!("{group}.{name}"))
        })
        .collect()
}

/// A browser asks for updates and for its own services all day, and a search
/// showed the agent those instead of what the person did.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_leaves_out_what_the_browser_sent_by_itself() {
    let fixture = Fixture::start().await;
    fixture.row("https", "shop.example.com", "/orders").await;
    let store = &fixture.state.session().await.store;
    let mut record = store.numbered(1).await.unwrap();
    record.host = "updates.example.com".to_string();
    for (name, value) in [
        ("sec-fetch-dest", "empty"),
        ("sec-fetch-site", "none"),
        ("sec-fetch-mode", "no-cors"),
    ] {
        record.request.headers.push(HeaderRecord {
            name: name.to_string(),
            value: value.to_string(),
        });
    }
    for _ in 0..3 {
        record.id = Uuid::new_v4();
        record.sequence = 0;
        store.insert(record.clone()).await;
    }
    let (tools, _messages) = fixture.agent();
    let search = |arguments: Value| {
        let tools = tools.clone();
        async move { tools.call("history_search", arguments).await.unwrap() }
    };
    let left_out = "3 requests that the browser sent by itself are left out: \
                    `browser_requests`: true gives them.\n";
    for (arguments, rows) in [
        (json!({}), true),
        (json!({ "limit": 1 }), true),
        (json!({ "method": "GET" }), true),
        (json!({ "contains": "example" }), true),
        (json!({ "query": "/orders" }), true),
        (json!({ "host": "updates.example.com" }), false),
        (json!({ "host": "updates", "contains": "example" }), false),
    ] {
        let found = search(arguments.clone()).await;
        assert_eq!(found.contains("#1 GET"), rows, "{arguments}: {found}");
        assert!(!found.contains("#2 "), "{arguments}: {found}");
        assert!(found.ends_with(left_out), "{arguments}: {found}");
    }
    for arguments in [
        json!({ "browser_requests": true }),
        json!({ "browser_requests": true, "contains": "example" }),
    ] {
        let found = search(arguments.clone()).await;
        assert!(found.contains("#4 GET"), "{arguments}: {found}");
        assert!(found.contains("#1 GET"), "{arguments}: {found}");
        assert!(!found.contains("left out"), "{arguments}: {found}");
    }
    let shop = search(json!({ "host": "shop" })).await;
    assert!(!shop.contains("left out"), "{shop}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_leaves_out_the_tunnels_and_says_how_many() {
    let fixture = Fixture::start().await;
    fixture.row("https", "example.com", "/orders").await;
    fixture.row("https", "example.com", "/items").await;
    for _ in 0..3 {
        fixture.row("", "example.com:443", "").await;
    }
    let (tools, _messages) = fixture.agent();
    let search = |arguments: Value| {
        let tools = tools.clone();
        async move { tools.call("history_search", arguments).await.unwrap() }
    };
    let left_out = "\n3 CONNECT tunnels are left out: `method`: CONNECT gives them.\n";
    for (arguments, rows) in [
        (json!({ "limit": 2 }), &["#2 GET", "#1 GET"][..]),
        (json!({ "limit": 1 }), &["#2 GET", "`before`: 2 goes on"]),
        (json!({ "before": 2 }), &["#1 GET"]),
        (json!({ "host": "example.com" }), &["#2 GET", "#1 GET"]),
        (json!({ "contains": "example" }), &["#2 GET", "#1 GET"]),
    ] {
        let found = search(arguments.clone()).await;
        assert!(rows.iter().all(|row| found.contains(row)), "{found}");
        assert!(!found.contains("#5"), "{arguments}: {found}");
        assert!(found.ends_with(left_out), "{arguments}: {found}");
    }
    for arguments in [
        json!({ "method": "connect" }),
        json!({ "method": "CONNECT", "contains": "example" }),
    ] {
        let found = search(arguments.clone()).await;
        assert!(found.contains("#5 CONNECT"), "{arguments}: {found}");
        assert!(!found.contains("left out"), "{arguments}: {found}");
    }
    // One that no tunnel matches has nothing to say of them.
    let found = search(json!({ "query": "/orders" })).await;
    assert!(found.contains("#1 GET") && !found.contains("left out"));
}

// It read "CONNECT  HTTP/1.1" and "No response.", beside a 200 in the list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tunnel_reads_as_what_was_asked_and_answered() {
    let fixture = Fixture::start().await;
    fixture.row("", "example.com:443", "").await;
    let (tools, _messages) = fixture.agent();
    let read = tools.call("request_read", json!({ "request": 1 })).await;
    let read = read.unwrap();
    assert!(
        read.contains("\nCONNECT example.com:443 HTTP/1.1\n"),
        "{read}"
    );
    assert!(read.contains("\nResponse 200\n"), "{read}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_address_finds_its_requests_however_it_is_written() {
    let fixture = Fixture::start().await;
    fixture.row("https", "example.com", "/orders/1").await;
    fixture
        .row("http", "api.example.net:8080", "/orders/2")
        .await;
    let next = "/login?next=https://shop.example.com/";
    fixture.row("https", "example.org", next).await;
    fixture.row("", "example.com:443", "").await;
    let (tools, _messages) = fixture.agent();
    for (arguments, found) in [
        (json!({ "query": "example.com:443/orders" }), &["#1 "][..]),
        (
            json!({ "query": "https://example.com:443/orders/1" }),
            &["#1 "],
        ),
        (json!({ "query": "https://example.com:443" }), &["#1 "]),
        (json!({ "host": "example.com:443" }), &["#1 "]),
        (json!({ "host": "https://example.com/orders" }), &["#1 "]),
        (json!({ "query": "example.com/orders#top" }), &["#1 "]),
        (
            json!({ "host": "example", "query": "https://example.com/orders" }),
            &["#1 "],
        ),
        (
            json!({ "host": "shop", "query": "https://example.com/orders" }),
            &[],
        ),
        (json!({ "query": "example.net:8080/orders" }), &["#2 "]),
        (
            json!({ "query": "example.com:443/orders", "contains": "orders" }),
            &["#1 "],
        ),
        // A URL that is in a path is found there.
        (json!({ "query": "https://shop.example.com" }), &["#3 "]),
        (json!({ "query": "example.com:444/orders" }), &[]),
        (json!({ "query": "text/html" }), &[]),
    ] {
        let text = tools.call("history_search", arguments.clone()).await;
        let text = text.unwrap();
        for row in ["#1 ", "#2 ", "#3 "] {
            assert_eq!(
                text.contains(row),
                found.contains(&row),
                "{arguments}: {text}"
            );
        }
    }

    let map = |origin: &str| {
        let (tools, origin) = (tools.clone(), json!({ "origin": origin }));
        async move { tools.call("service_map", origin).await }
    };
    for origin in [
        "https://example.com",
        "https://example.com:443",
        "https://Example.com/",
    ] {
        let read = map(origin).await.unwrap();
        assert!(read.contains("\nhttps://example.com, "), "{origin}: {read}");
        assert!(read.contains("/orders/1"), "{origin}: {read}");
    }
    for (origin, first) in [
        ("https://www.example.org", "https://example.org"),
        ("http://example.com", "https://example.com"),
        ("api.example.net", "http://api.example.net:8080"),
    ] {
        let none = map(origin).await.unwrap_err();
        let start = format!("There is no origin {origin} in this session. There is {first}, ");
        assert!(none.starts_with(&start), "{none}");
        assert!(none.contains("https://example.org"), "{none}");
    }
}

// Each map reads bodies for a second at most and says how many are left. The
// agent took the first one, and could not tell that products were missing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_map_is_read_until_its_bodies_are_in_it() {
    let mut fixture = Fixture::start().await;
    fixture.row("https", "example.com", "/orders").await;
    // The last goes first, and a map that is refused has none.
    let left = Arc::new(Mutex::new(vec![Some(40_u32), Some(900)]));
    let waiting = left.clone();
    let slow = axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            let is_map = request.uri().path() == "/api/target/service-map";
            let left = is_map.then(|| waiting.lock().unwrap().pop()).flatten();
            async move {
                let mut response = next.run(request).await;
                if left == Some(None) {
                    *response.status_mut() = axum::http::StatusCode::TOO_MANY_REQUESTS;
                } else if let Some(Some(left)) = left {
                    let name = "x-sniper-service-map-waiting";
                    response.headers_mut().insert(name, left.into());
                }
                response
            }
        },
    );
    let app = sniper::api::router(fixture.state.clone()).layer(slow);
    let (api, server) = serve(app).await;
    fixture.api = format!("http://{api}");
    let (tools, _messages) = fixture.agent();
    let map = tools.call("service_map", json!({})).await.unwrap();
    assert!(left.lock().unwrap().is_empty());
    assert!(map.contains("/orders"), "{map}");
    assert!(!map.contains("not read yet"), "{map}");

    *left.lock().unwrap() = vec![None, Some(40), Some(900)];
    let map = tools.call("service_map", json!({})).await.unwrap();
    assert!(map.contains("/orders"), "{map}");
    assert!(map.contains("Bodies that are not read yet: 40."), "{map}");
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_map_says_what_its_limits_left_out() {
    let fixture = Fixture::start().await;
    for number in 0..502 {
        let host = format!("host-{number}.example.com");
        fixture.row("https", &host, "/orders").await;
    }
    let (tools, _messages) = fixture.agent();
    let map = tools.call("service_map", json!({})).await.unwrap();
    assert!(!map.contains("host-0.example.com"), "{map}");
    let line = "2 of 502 requests are left out: the Map holds 500 origins. \
        With `origin` it reads one alone, also one that is not here.\n";
    assert!(map.contains(line), "{map}");
    // The newest are in it, and one that is not can be read.
    let alone = json!({ "origin": "https://host-0.example.com" });
    let alone = tools.call("service_map", alone).await.unwrap();
    assert!(alone.contains("/orders"), "{alone}");
    assert!(!alone.contains("left out"), "{alone}");
    let none = json!({ "origin": "https://example.org" });
    let none = tools.call("service_map", none).await.unwrap_err();
    assert!(none.ends_with(".example.com and 490 more."), "{none}");

    let fixture = Fixture::start().await;
    for number in 0..501 {
        let path = format!("/orders/{number}");
        fixture.row("https", "example.com", &path).await;
    }
    let (tools, _messages) = fixture.agent();
    for (arguments, line) in [
        (
            json!({}),
            "Some endpoints are left out: the Map holds 2000, and 500 of one origin. \
             With `origin` it reads one alone, also one that is not here.\n",
        ),
        (
            json!({ "origin": "https://example.com" }),
            "Some endpoints are left out: the Map holds 500 of one origin. \
             history_search with `host` finds the rest.\n",
        ),
    ] {
        let map = tools.call("service_map", arguments).await.unwrap();
        assert!(map.contains(line), "{map}");
    }
}

/// A word for each number. A path with the number is one endpoint, by its id.
fn word(number: u32) -> String {
    let letter = |place: u32| char::from_digit(10 + number / 26u32.pow(place) % 26, 36);
    format!("part{}", (0..3).filter_map(letter).collect::<String>())
}

// The value that signs in is hidden in a source as in every other text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_reads_the_original_source_out_of_a_source_map() {
    let fixture = Fixture::start().await;
    let message = |name: &'static str, value: &str, body: &str| {
        let headers = [(http::HeaderName::from_static(name), value.parse().unwrap())];
        MessageRecord::from_headers_and_body(
            &HeaderMap::from_iter(headers),
            body.as_bytes(),
            1 << 20,
        )
    };
    let long = format!("// {}\nconst last = 1;", "x".repeat(12_000));
    let mut sources = vec![
        "webpack://shop/./src/api.ts?4c1f",
        "webpack://shop/./src/long.ts",
    ];
    let mut texts = vec![format!("// for staging\nconst key = '{TOKEN}';"), long];
    let packages: Vec<_> = (0..500)
        .map(|at| format!("webpack://shop/./node_modules/react/{at}.js"))
        .collect();
    sources.extend(packages.iter().map(String::as_str));
    texts.resize(sources.len(), "a()".to_string());
    let map = json!({ "version": 3, "mappings": "AAAA;BBBB", "sources": sources, "sourcesContent": texts });
    let captured = |path: &str, kind: &str, body: &str| {
        TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            "shop.example.com".into(),
            path.into(),
            Some(200),
            1,
            message("authorization", &format!("Bearer {TOKEN}"), ""),
            Some(message("content-type", kind, body)),
            vec![],
            None,
            None,
        )
    };
    let session = fixture.state.session().await;
    let map = captured("/app.js.map", "application/json", &map.to_string());
    session.store.insert(map).await;
    let page = captured("/", "text/html", "<p>Hello</p>");
    session.store.insert(page).await;

    let (tools, _messages) = fixture.agent();
    let read = |args: Value| tools.call("request_read", args);
    let has = "files of the app: 2, of libraries: 500";
    let whole = read(json!({ "request": 1 })).await.unwrap();
    assert!(whole.contains(has) && !whole.contains("BBBB"), "{whole}");
    let body = json!({ "request": 1, "response_body_from": 0 });
    assert!(read(body).await.unwrap().contains("BBBB"));

    let own = read(json!({ "request": 1, "source": "" })).await.unwrap();
    assert!(own.contains(has), "{own}");
    assert!(
        own.contains("\nsrc/api.ts (") && own.contains("\nsrc/long.ts ("),
        "{own}"
    );
    assert!(!own.contains("react"), "{own}");
    let packages = read(json!({ "request": 1, "source": "React/" }))
        .await
        .unwrap();
    assert!(packages.contains("400 of 500 are here"), "{packages}");
    assert_eq!(packages.matches("node_modules/react/").count(), 400);
    let none = read(json!({ "request": 1, "source": "vue" }))
        .await
        .unwrap();
    assert!(none.contains("No file has “vue” in its name."), "{none}");

    let source = read(json!({ "request": 1, "source": "src/api.ts" }))
        .await
        .unwrap();
    assert!(source.contains("// for staging\nconst key = '"), "{source}");
    assert!(
        source.contains(HIDDEN) && !source.contains(TOKEN),
        "{source}"
    );
    let long = json!({ "request": 1, "source": "src/long.ts" });
    let long = read(long).await.unwrap();
    assert!(
        long.contains("`response_body_from`: 12000 goes on."),
        "{long}"
    );
    let rest = json!({ "request": 1, "source": "src/long.ts", "response_body_from": 12_000 });
    assert!(read(rest).await.unwrap().ends_with("const last = 1;"));

    let page = read(json!({ "request": 2, "source": "" })).await;
    assert!(page.unwrap_err().contains("no source map"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_map_ends_with_what_a_script_names_and_nobody_called() {
    let fixture = Fixture::start().await;
    let mut kind = HeaderMap::new();
    kind.insert("content-type", "text/javascript".parse().unwrap());
    let script = format!(
        r#"get("/orders/1"); get("/admin/export?api_key={TOKEN}"); import("./reports.js")"#
    );
    fixture.row("https", "shop.example.com", "/orders/1").await;
    fixture.row("https", "example.org", "/").await;
    let captured = |path: &str, script: &str| {
        TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            "shop.example.com".into(),
            path.into(),
            Some(200),
            1,
            MessageRecord::from_headers_and_body(&HeaderMap::new(), b"", 0),
            Some(MessageRecord::from_headers_and_body(
                &kind,
                script.as_bytes(),
                256 * 1024,
            )),
            vec![],
            None,
            None,
        )
    };
    let session = fixture.state.session().await;
    session.store.insert(captured("/app.js", &script)).await;

    let (tools, _messages) = fixture.agent();
    let named = "\nNamed but never called\n";
    let map = tools.call("service_map", json!({})).await.unwrap();
    let (_, listed) = map.split_once(named).unwrap_or_else(|| panic!("{map}"));
    assert!(
        listed.starts_with("  https://shop.example.com/admin/export?api_key=[hidden by Sniper"),
        "{listed}"
    );
    let (listed, scripts) = listed.split_once("\n\n").unwrap();
    assert!(listed.ends_with(", in #3 /app.js"), "{listed}");
    let not_loaded = "Scripts that the app names and did not load: 1, at shop.example.com.";
    assert!(scripts.starts_with(not_loaded), "{scripts}");
    assert!(
        scripts.contains("action target.service_map.scripts.get"),
        "{scripts}"
    );
    assert!(
        scripts.contains("can also get: 1, 1 of them a guess."),
        "{scripts}"
    );
    let get = json!({ "operation": "target.service_map.scripts.get", "input": {} });
    let (card, got) = fixture.asked(&tools, "action", get, Answer::Skip).await;
    let What::Allow { title, .. } = card else {
        panic!("{card:?}");
    };
    let both = "Get 1 script and 1 source map from shop.example.com?";
    assert_eq!(title, both);
    assert!(got.is_err(), "{got:?}");
    let read = |origin: &str| tools.call("service_map", json!({ "origin": origin }));
    let shop = read("https://shop.example.com").await.unwrap();
    assert!(shop.contains(named) && shop.contains(not_loaded), "{shop}");
    let other = read("https://example.org").await.unwrap();
    assert!(
        !other.contains(named) && !other.contains("scripts.get"),
        "{other}"
    );

    // Sniper lists 2,000 of them.
    let many = (0..2_001).map(|it| format!(r#"get("/api/{}/list");"#, word(it)));
    let many: String = many.collect();
    session.store.insert(captured("/more.js", &many)).await;
    for (origin, says) in [
        (
            "https://shop.example.com",
            "\n  There can be more that Sniper does not list.\n",
        ),
        ("https://shop.example.com", "did not load: at least 1, at "),
        (
            "https://example.org",
            "\nNamed but never called: none in the part that Sniper read.\n",
        ),
    ] {
        let map = read(origin).await.unwrap();
        assert!(map.contains(says), "{says}: {map}");
    }
}

// A name and its value are two fields here, and the name is what tells.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_returned_field_that_signs_in_is_named_without_its_value() {
    let fixture = Fixture::start().await;
    let [sent, returned] = ["41f9a8b7c6d5e4f3a2b1", "52f9a8b7c6d5e4f3a2b1"];
    let mut kind = HeaderMap::new();
    kind.insert("content-type", "application/json".parse().unwrap());
    let message = |body: String| MessageRecord::from_headers_and_body(&kind, body.as_bytes(), 4096);
    let record = TransactionRecord::http(
        chrono::Utc::now(),
        "PATCH".into(),
        "https".into(),
        "shop.example.com".into(),
        "/me".into(),
        Some(200),
        1,
        message(format!(r#"{{"name":"A","password":"{sent}"}}"#)),
        Some(message(format!(
            r#"{{"name":"A","role":"member","api_key":"{returned}"}}"#
        ))),
        vec![],
        None,
        None,
    );
    let session = fixture.state.session().await;
    session.store.insert(record).await;
    let (tools, _messages) = fixture.agent();
    let read = json!({
        "operation": "target.service_map.parameters.get",
        "input": { "origin": "https://shop.example.com", "method": "PATCH", "path": "/me" },
    });
    let read = tools.call("action", read).await.unwrap();
    for name in ["role", "member", "api_key", "password"] {
        assert!(read.contains(name), "{name}: {read}");
    }
    for value in [sent, returned] {
        assert!(!read.contains(value), "{read}");
    }
}

// No cookie and no known header of the session has these: their names tell.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_value_whose_name_signs_in_is_hidden_in_every_answer() {
    let fixture = Fixture::start().await;
    let secret = |digit: char| format!("{digit}f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c");
    let [url, json, form, asked, answered, after] = ['1', '2', '3', '4', '5', '6'].map(secret);
    let aws = concat!("wJalrXUtnFEMI/K7MDENG", "/bPxRfiCYzzzzzz1234");
    let secrets = [
        &url, &json, &form, &asked, &answered, &after, "hunter2", aws,
    ];
    let message = |headers: &[(&'static str, &str)], body: &str| {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.append(*name, value.parse().unwrap());
        }
        MessageRecord::from_headers_and_body(&map, body.as_bytes(), 64 * 1024)
    };
    let id = concat!("AKIA", "0123456789ABCDEF");
    let answer = format!(
        r#"{{"refresh_token":"{json}","password":"Password","token_type":"Bearer","key":"{id}:{aws}"}}"#
    );
    let record = TransactionRecord::http(
        chrono::Utc::now(),
        "POST".into(),
        "https".into(),
        "example.com".into(),
        format!("/cb?id=7&access_token={url}&page=2"),
        Some(200),
        1,
        message(
            &[("x-example-auth", &asked), ("x-auth-type", "basic")],
            &format!("user=alice&password=hunter2&client_secret={form}"),
        ),
        Some(message(
            &[
                ("x-example-session", &answered),
                ("content-type", "application/json"),
            ],
            &answer,
        )),
        vec![],
        None,
        None,
    );
    let trailers = [("grpc-status", "5"), ("x-example-session", &after)]
        .map(|(name, value)| (HeaderName::from_static(name), value.parse().unwrap()));
    let record = record.with_response_trailers(&HeaderMap::from_iter(trailers));
    let session = fixture.state.session().await;
    session.store.insert(record).await;
    fixture.answer(200, &[], "{}").await;

    let (tools, _messages) = fixture.agent();
    // What is behind the body is hidden where it is compared too.
    let compared = json!({ "request": 1, "compared_to": 2 });
    let compared = tools.call("request_read", compared).await.unwrap();
    for part in [
        "\ngrpc-status: (none) -> 5",
        "\nx-example-session: (none) -> [hidden",
    ] {
        assert!(compared.contains(part), "{part}: {compared}");
    }
    let finding = json!({
        "request": 1, "title": format!("Key {id} {aws}"), "severity": "high",
        "detail": format!("https://example.com/cb?access_token={url}"),
        "evidence": format!("x-example-auth: {asked} client_secret={form}"),
    });
    tools.call("finding_add", finding).await.unwrap();
    let rows = tools.call("history_search", json!({})).await.unwrap();
    let hidden = format!("/cb?id=7&access_token={HIDDEN} ");
    assert!(
        rows.contains(&hidden) && rows.contains("]&page=2 200"),
        "{rows}"
    );
    let read = tools.call("request_read", json!({ "request": 1 })).await;
    let read = read.unwrap();
    for kept in [
        "user=alice&password=[hidden by Sniper: value ",
        "]&client_secret=[hidden",
        "x-example-auth: [hidden",
        "x-auth-type: basic",
        "x-example-session: [hidden",
        "\ngrpc-status: 5\nx-example-session: [hidden",
        r#"{"refresh_token":"[hidden by Sniper: value "#,
        r#"]","password":"Password","token_type":"Bearer","key":""#,
        &format!("{id}:[hidden"),
    ] {
        assert!(read.contains(kept), "{kept}: {read}");
    }
    let listed = tools.call("findings_read", json!({})).await.unwrap();
    let start = listed.lines().find(|line| line.contains(" high Key "));
    let start = start.unwrap().split(' ').next().unwrap();
    let mut answers = vec![rows, read, listed.clone(), compared];
    for (tool, arguments) in [
        ("findings_read", json!({ "id": start })),
        ("history_search", json!({ "contains": "expires" })),
        ("history_search", json!({ "contains": "\"password\"" })),
        ("history_search", json!({ "contains": "remember" })),
        ("service_map", json!({})),
        ("replay_open", json!({ "from": 1 })),
        ("action", json!({ "operation": "replay.list" })),
        ("action", json!({ "operation": "event_log.list" })),
    ] {
        let answer = tools.call(tool, arguments.clone()).await;
        answers.push(answer.unwrap_or_else(|error| panic!("{tool} {arguments}: {error}")));
    }
    for answer in &answers {
        for secret in secrets {
            assert!(!answer.contains(secret), "{secret}: {answer}");
        }
    }

    // What it does not see goes back to where it was, and to no other place.
    let change = |arguments: Value| {
        let tools = tools.clone();
        async move { tools.call("replay_open", arguments).await }
    };
    let number = |answer: &str, name: &str| {
        let at = answer.find(&format!("{name}[hidden")).unwrap() + name.len();
        answer[at..]
            .split_inclusive(']')
            .next()
            .unwrap()
            .to_string()
    };
    let read = &answers[1];
    let (password, token) = (number(read, "&password="), number(read, "access_token="));
    let opened = change(json!({
        "from": 1, "url": format!("/cb?id=8&access_token={token}"),
        "body": format!("user=bob&password={password}"),
    }));
    opened.await.unwrap();
    let text = fixture.tab(2).await["request_text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        text.starts_with(&format!("POST /cb?id=8&access_token={url} ")),
        "{text}"
    );
    assert!(text.ends_with("user=bob&password=hunter2"), "{text}");
    for wrong in [
        json!({ "from": 1, "url": format!("https://example.org/?t={token}") }),
        json!({ "from": 1, "url": format!("/?t={password}") }),
        json!({ "from": 1, "body": token }),
    ] {
        let error = change(wrong.clone()).await.unwrap_err();
        assert!(error.contains("hidden"), "{wrong}: {error}");
    }
    let from = json!({ "from": 1, "url": "/me", "headers": { "X-Example-Auth": null } });
    change(from).await.unwrap();
    // Taking the sign-in of a request takes a header of its own name too.
    let signed = json!({ "tab": 3, "sign_in_from": 1 });
    change(signed).await.unwrap();
    let text = fixture.tab(3).await["request_text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(text.contains(&format!("x-example-auth: {asked}")), "{text}");
}

// The name of each value stands in another field, tag or line than the value,
// and it is too short to look like anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_value_is_judged_by_its_name_wherever_that_stands() {
    let fixture = Fixture::start().await;
    let session = fixture.state.session().await;
    let part = |head: &str| format!("--b\r\n{head}\r\n\r\n<>\r\n--b--\r\n");
    let named = "Content-Disposition: form-data; name=\"password\"";
    let bodies = [
        ("query", "?user=alice&newPassword=<>", "", String::new()),
        (
            "form",
            "",
            "application/x-www-form-urlencoded",
            "user=alice&password=<>".into(),
        ),
        (
            "form-in-form",
            "",
            "application/x-www-form-urlencoded",
            "user%5Bpassword_confirmation%5D=<>&a=1".into(),
        ),
        (
            "json",
            "",
            "application/json",
            r#"{"user":"alice","newPassword":"<>"}"#.into(),
        ),
        (
            "json-token",
            "",
            "application/json",
            r#"{"user":"alice","token":"<>"}"#.into(),
        ),
        (
            "json-in-json",
            "",
            "application/json",
            r#"{"user":{"id":7,"password":"<>"}}"#.into(),
        ),
        (
            "pairs",
            "",
            "application/json",
            r#"[{"name":"user","value":"alice"},{"name":"password","value":"<>"}]"#.into(),
        ),
        (
            "turned",
            "",
            "application/json",
            r#"{"fields":[{"value":"<>","type":"text","name":"token"}],"user":"alice"}"#.into(),
        ),
        (
            "in-a-text",
            "",
            "application/json",
            r#"{"q":"[{\"name\":\"password\",\"value\":\"<>\"}]","user":"alice"}"#.into(),
        ),
        (
            "xml",
            "",
            "application/xml",
            "<user>alice</user><s:Password Type=\"text\"><></s:Password>".into(),
        ),
        (
            "page",
            "",
            "text/html",
            "alice <input name=\"token\" type=hidden value=\"<>\">".into(),
        ),
        (
            "part",
            "",
            "multipart/form-data; boundary=b",
            part(named) + "alice",
        ),
        (
            "typed-part",
            "",
            "multipart/form-data; boundary=b",
            part(&format!("{named}\r\nContent-Type: text/plain")) + "alice",
        ),
        (
            "bare-part",
            "",
            "multipart/form-data; boundary=b",
            part("Content-Disposition: form-data; name=password") + "alice",
        ),
    ];
    let mut secrets = Vec::new();
    let mut insert = Vec::new();
    for (at, (place, query, kind, body)) in bodies.iter().enumerate() {
        let its = char::from(b'A' + at as u8);
        let sent = format!("Vb7{its}kQ{its}2s");
        let (header, returned) = (format!("Xy9{its}pL{its}4h"), format!("Zt5{its}mR{its}8r"));
        secrets.extend([&sent, &header, &returned].map(|it| (*place, it.clone())));
        let message = |headers: &[(&'static str, &str)], body: &str| {
            let mut map = HeaderMap::new();
            for (name, value) in headers {
                map.append(*name, value.parse().unwrap());
            }
            MessageRecord::from_headers_and_body(&map, body.as_bytes(), 4096)
        };
        insert.push(TransactionRecord::http(
            chrono::Utc::now(),
            "POST".into(),
            "https".into(),
            "example.com".into(),
            format!("/{place}{}", query.replace("<>", &sent)),
            Some(200),
            1,
            message(
                &[("content-type", kind), ("x-new-password", &header)],
                &body.replace("<>", &sent),
            ),
            Some(message(
                &[
                    ("content-type", "application/json"),
                    ("x-password", &header),
                ],
                &format!(r#"{{"id":{at},"apiKey":"{returned}"}}"#),
            )),
            vec![],
            None,
            None,
        ));
    }
    let count = insert.len();
    for record in insert {
        session.store.insert(record).await;
    }

    let (tools, _messages) = fixture.agent();
    let mut answers = Vec::new();
    for (at, (place, ..)) in bodies.iter().enumerate() {
        let (number, other) = (at + 1, (at + 1) % count + 1);
        let read = json!({ "operation": "target.service_map.parameters.get", "input":
            { "origin": "https://example.com", "method": "POST", "path": format!("/{place}") } });
        for (tool, arguments) in [
            ("request_read", json!({ "request": number })),
            (
                "request_read",
                json!({ "request": number, "compared_to": other }),
            ),
            ("replay_open", json!({ "from": number })),
            ("action", read),
        ] {
            let answer = tools.call(tool, arguments.clone()).await.unwrap();
            answers.push((format!("{place}: {tool} {arguments}"), answer));
        }
    }
    let map = fixture.get("/api/target/service-map").await.to_string();
    let evidence = map.split('"').filter(|text| text.starts_with("v1."));
    let evidence: std::collections::BTreeSet<_> = evidence.collect();
    for id in evidence {
        let read = json!({ "operation": "target.service_map.packet.get", "input":
            { "evidence_id": id, "variant": "current" } });
        answers.push((
            "packet".to_string(),
            tools.call("action", read).await.unwrap(),
        ));
    }
    // The same in what no request of HTTP has.
    let pairs = |its: char| format!(r#"[{{"name":"token","value":"Vb7{its}kQ{its}2s"}}]"#);
    let of = |place: &'static str, its: char| (place, format!("Vb7{its}kQ{its}2s"));
    secrets.extend([
        of("a frame", 'W'),
        of("a connection", 'T'),
        of("a step", 'Q'),
    ]);
    let socket = json!({
        "id": Uuid::new_v4(), "started_at": "2026-12-23T00:00:00Z", "closed_at": null,
        "duration_ms": null, "scheme": "wss", "host": "example.com", "path": "/live",
        "status": 101, "notes": [], "response": null,
        "request": { "headers": [], "body_preview": "", "body_encoding": "utf8", "body_size": 0,
            "preview_truncated": false, "content_type": null },
        "frames": [{ "captured_at": "2026-12-23T00:00:00Z", "direction": "client_to_server",
            "kind": "text", "body_preview": pairs('W') }],
    });
    let socket: sniper::model::WebSocketSessionRecord = serde_json::from_value(socket).unwrap();
    let mut read = vec![("capture.websocket.get", json!(socket.id))];
    session.websockets.open(socket).await;
    let (host, port) = fixture.shop.split_once(':').unwrap();
    let relayed = json!({
        "target_host": host, "target_port": port.parse::<u16>().unwrap(), "tls": false,
        "wait_ms": 50, "messages": [STANDARD.encode(pairs('T'))],
    });
    let relay = format!("/api/tcp/replay?session_id={}", fixture.session);
    let relayed: Value = fixture.post(&relay, &relayed).await.json().await.unwrap();
    read.push(("tcp.get", relayed["id"].clone()));
    let id = Uuid::new_v4();
    let step = json!({ "id": Uuid::new_v4(), "label": "Log in", "request": {
        "scheme": "https", "host": "example.com", "method": "POST", "path": "/login",
        "headers": [{ "name": "X-New-Password", "value": of("", 'Q').1 }], "body": pairs('Q'),
        "body_encoding": "utf8", "preview_truncated": false,
    } });
    let sequence = json!({ "session_id": fixture.session, "id": id, "name": "Log in",
        "steps": [step] });
    let saved = fixture.post("/api/sequences", &sequence).await;
    assert!(
        saved.status().is_success(),
        "{}",
        saved.text().await.unwrap()
    );
    read.push(("sequence.get", json!(id)));
    for (operation, id) in read {
        let read = json!({ "operation": operation, "input": { "id": id } });
        let answer = tools.call("action", read).await.unwrap();
        assert!(answer.contains(HIDDEN), "{operation}: {answer}");
        answers.push((operation.to_string(), answer));
    }
    // The words around a hit begin in the middle of a value.
    for (contains, around) in [
        ("alice", 40),
        ("alice", 60),
        ("\",\"", 6),
        ("--b--", 6),
        (",\"type", 5),
        ("\"id\"", 30),
        ("</s:", 5),
        ("&a=1", 5),
    ] {
        let search = json!({ "contains": contains, "around": around });
        let answer = tools.call("history_search", search.clone()).await.unwrap();
        answers.push((format!("history_search {search}"), answer));
    }
    let mut told = Vec::new();
    for (place, answer) in &answers {
        for (of, secret) in &secrets {
            // As much of one tells the rest to who guesses.
            if answer.contains(&secret[secret.len() - 5..]) || answer.contains(&secret[..6]) {
                told.push(format!(
                    "{place}\n    {secret} of {of}: {}",
                    answer.chars().take(1500).collect::<String>()
                ));
            }
        }
    }
    assert!(
        told.is_empty(),
        "{} are told:\n{}",
        told.len(),
        told.join("\n")
    );
}

/// A page can send no header with the request for a WebSocket, so what signs
/// it in stands in the address, and an app's own header can have any name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_random_value_whose_name_says_nothing_is_hidden() {
    const IN_ADDRESS: &str = "9fK2mQ7xLp4Rt8Zb3Vn6Tq";
    const IN_HEADER: &str = "Hs83kLq0Zx7Pw52Yd9Rb4Mc";
    const ID: &str = "3f9a8b7c6d5e4f3a2b1c0d9e";
    let fixture = Fixture::start().await;
    let session = fixture.state.session().await;
    let request = json!({
        "scheme": "https", "host": "example.com", "method": "GET",
        "path": format!("/live?s={IN_ADDRESS}&roomId={ID}"),
        "headers": [
            { "name": "Connection", "value": "Upgrade" },
            { "name": "Upgrade", "value": "websocket" },
            { "name": "user-shop", "value": IN_HEADER },
            { "name": "x-request-id", "value": ID },
        ],
        "body": "", "body_encoding": "utf8", "preview_truncated": false,
    });
    let held = json!({
        "id": Uuid::new_v4(), "started_at": "2026-12-23T00:00:00Z", "peer_addr": "",
        "is_websocket": true, "request": request.clone(),
    });
    let held: sniper::intercept::InterceptRecord = serde_json::from_value(held).unwrap();
    let id = held.id;
    let queue = session.clone();
    let _held = tokio::spawn(async move { queue.intercepts.enqueue(held).await });
    while session.intercepts.held().await == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let (tools, _messages) = fixture.agent();
    let read = json!({ "operation": "capture.intercept.get", "input": { "id": id } });
    let held = tools.call("action", read).await.unwrap();
    session.intercepts.drop_all().await;

    let id = fixture.answer(101, &[], "").await;
    let mut record = session.store.get(id).await.unwrap();
    record.id = Uuid::new_v4();
    record.path = request["path"].as_str().unwrap().to_string();
    record.request.headers = serde_json::from_value(request["headers"].clone()).unwrap();
    session.store.insert(record).await;
    let read = tools.call("request_read", json!({ "request": 2 })).await;
    let rows = tools.call("history_search", json!({})).await.unwrap();
    for answer in [&held, &read.unwrap(), &rows] {
        assert!(answer.contains(&format!("live?s={HIDDEN}")), "{answer}");
        assert!(answer.contains(&format!("roomId={ID}")), "{answer}");
        assert!(!answer.contains(IN_ADDRESS), "{answer}");
        assert!(!answer.contains(IN_HEADER), "{answer}");
    }
    // A guess finds nothing.
    for value in [IN_ADDRESS, IN_HEADER, &IN_HEADER[..6]] {
        let search = json!({ "contains": value });
        let found = tools.call("history_search", search).await.unwrap();
        assert_eq!(found, "No request has it.\n", "{value}");
    }
}

/// The answer of tcp.get was one piece of base64 for each read, so a value that
/// lay across two of them was shown, and a long one could not be read on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relayed_connection_is_read_in_turns() {
    use tokio::io::AsyncReadExt;
    let fixture = Fixture::start().await;
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    let long = "a line of the answer\r\n".repeat(1_000);
    let binary: Vec<u8> = (0..600).map(|at| (at % 251) as u8).collect();
    let answers = [
        vec![b"Password: ".to_vec()],
        // One value in two reads.
        vec![b"access_token=\"tk81".to_vec(), b"Lmz0Qp\"\r\n".to_vec()],
        vec![long.clone().into_bytes()],
        vec![binary],
    ];
    tokio::spawn(async move {
        let (mut client, _) = server.accept().await.unwrap();
        let mut read = [0; 1024];
        for answer in answers {
            assert!(client.read(&mut read).await.unwrap() > 0);
            for part in answer {
                client.write_all(&part).await.unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        // Until the client is gone.
        while client.read(&mut read).await.is_ok_and(|read| read > 0) {}
    });
    let messages = ["USER alice\r\n", "hunter22\r\n", "LIST\r\n", "DATA\r\n"];
    let messages = messages.map(|message| STANDARD.encode(message));
    let relay = format!("/api/tcp/replay?session_id={}", fixture.session);
    let relayed = json!({ "target_host": "127.0.0.1", "target_port": port, "tls": false,
        "wait_ms": 400, "messages": messages });
    let relayed: Value = fixture.post(&relay, &relayed).await.json().await.unwrap();
    let (tools, _messages) = fixture.agent();
    let action = |operation: &str, input: Value| {
        let call = json!({ "operation": operation, "input": input });
        let tools = tools.clone();
        async move { tools.call("action", call).await.unwrap() }
    };
    let id = relayed["id"].as_str().unwrap();
    for input in [json!({}), json!({ "contains": "USER alice" })] {
        let list = action("tcp.list", input).await;
        let row = format!("TCP 127.0.0.1:{port}: sent from Sniper, closed, ");
        assert!(list.starts_with(&row), "{list}");
        for part in [" 34 bytes to the server, ", id] {
            assert!(list.contains(part), "{part}: {list}");
        }
    }
    let none = action("tcp.list", json!({ "contains": "tk81Lmz0Qp" })).await;
    assert_eq!(none, "There is none.");

    let read = action("tcp.get", json!({ "id": id })).await;
    for part in [
        "\n1. to the server, 12 bytes:\nUSER alice\r\n".to_string(),
        "\n2. back, 10 bytes:\nPassword: \n".to_string(),
        format!("\n3. to the server, 10 bytes:\n{HIDDEN} 000001]\r\n"),
        format!("\n4. back, 27 bytes:\naccess_token=\"{HIDDEN} 000002]\"\r\n"),
        "\n5. to the server, 6 bytes:\nLIST\r\n".to_string(),
        format!("\n6. back, {} bytes:\na line of the answer\r\n", long.len()),
    ] {
        assert!(read.contains(&part), "{part:?} in {read}");
    }
    assert!(
        !read.contains("hunter22") && !read.contains("Lmz0Qp"),
        "{read}"
    );
    assert!(
        read.ends_with("[6 of 8 turns. `turn`: 7 goes on.]"),
        "{read}"
    );
    // A long turn goes on where the answer says.
    let from = read
        .split("[`turn`: 6 with `from`: ")
        .nth(1)
        .expect("a place");
    let from: usize = from.split(' ').next().unwrap().parse().unwrap();
    let rest = action("tcp.get", json!({ "id": id, "turn": 6, "from": from })).await;
    let whole = |read: &str| {
        read.split("bytes:\n")
            .last()
            .unwrap()
            .split("\n[")
            .next()
            .unwrap()
            .to_string()
    };
    let (first, rest) = (whole(&read), whole(&rest));
    assert_eq!(first + rest.trim_end_matches('\n') + "\n", long);
    let last = action("tcp.get", json!({ "id": id, "turn": 7 })).await;
    assert!(last.contains("\n0000  00 01 02 03 "), "{last}");
    assert!(
        last.contains("[`turn`: 8 with `from`: 256 goes on in it.]"),
        "{last}"
    );
    let more = action("tcp.get", json!({ "id": id, "turn": 8, "from": 256 })).await;
    assert!(more.contains("\n0100  05 06 07 "), "{more}");
    let past = json!({ "operation": "tcp.get", "input": { "id": id, "turn": 9 } });
    let past = tools.call("action", past).await.unwrap_err();
    assert!(past.contains("it has 8 turns"), "{past}");
}

/// The title of a finding names what its evidence is the value of.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_came_back_in_a_page_is_judged_by_the_name_in_the_title() {
    let fixture = Fixture::start().await;
    let session = fixture.state.session().await;
    let html = [("content-type", "text/html")];
    let id = fixture
        .answer(200, &html, "<p>Hello Vb7<b>kQ2, <i>Zt5<b>mR8</p>")
        .await;
    let mut record = session.store.get(id).await.unwrap();
    record.id = Uuid::new_v4();
    record.path = "/hello?password=Vb7%3Cb%3EkQ2&nick=Zt5%3Cb%3EmR8".to_string();
    session.store.insert(record).await;
    let rescan = format!("/api/findings/rescan?session_id={}", fixture.session);
    let rescan = fixture.post(&rescan, &json!({})).await;
    assert!(rescan.status().is_success());
    let (tools, _messages) = fixture.agent();
    let list = tools.call("findings_read", json!({})).await.unwrap();
    for (name, value, is_shown) in [("password", "kQ2", false), ("nick", "mR8", true)] {
        let title = format!("{name} comes back unescaped");
        let line = list.lines().find(|line| line.contains(&title));
        let id = line.unwrap_or_else(|| panic!("{list}")).split(' ').next();
        let read = json!({ "id": id });
        let finding = tools.call("findings_read", read).await.unwrap();
        assert_eq!(finding.contains(value), is_shown, "{finding}");
    }
}

/// A query in the address says which variable in the body is the password, also where a part
/// of the body is shown by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_variable_is_hidden_by_the_query_in_the_address() {
    let fixture = Fixture::start().await;
    let id = fixture.answer(200, &[], "ok").await;
    let store = &fixture.state.session().await.store;
    let mut record = store.get(id).await.unwrap();
    record.path = "/graphql?query=mutation(%24p%3AID)%7Bin(password%3A%24p)%7Bid%7D%7D".into();
    for (number, memo) in [(2, 10), (3, 70_000), (4, 10)] {
        record.id = Uuid::new_v4();
        let memo = "x".repeat(memo);
        let mut body = json!({ "variables": { "n": "bob", "p": "Vb7kQ2", "q": memo } });
        // And by one that stands far from them in the body. The answer has the other rows too.
        if number == 4 {
            record.path = "/graphql".into();
            let fields = "id ".repeat(3_000);
            let query = format!("mutation($w:ID){{in(password:$w){{{fields}}}}}");
            body = json!({ "query": query, "variables": { "n": "bob", "w": "Vb7kQ2" } });
        }
        record.request.body_preview = body.to_string();
        store.insert(record.clone()).await;
        let (tools, _messages) = fixture.agent();
        for (tool, asked) in [
            ("request_read", json!({ "request": number })),
            (
                "request_read",
                json!({ "request": number, "request_body_from": 1 }),
            ),
            (
                "history_search",
                json!({ "request": number, "contains": "bob" }),
            ),
            ("history_search", json!({ "contains": "bob" })),
        ] {
            let told = tools.call(tool, asked.clone()).await.unwrap();
            assert!(told.contains("bob"), "{asked}: {told}");
            assert!(!told.contains("Vb7kQ2"), "{asked}: {told}");
        }
    }
    // It goes back there too.
    let (tools, _messages) = fixture.agent();
    let told = tools.call("request_read", json!({ "request": 2 })).await;
    let told = told.unwrap();
    let body = told.lines().find(|line| line.starts_with('{')).unwrap();
    for (was, now, is_its_own) in [("bob", "eve", true), ("\"p\"", "\"n2\"", false)] {
        let open = json!({ "from": 2, "body": body.replace(was, now) });
        let opened = tools.call("replay_open", open).await;
        assert_eq!(opened.is_ok(), is_its_own, "{now}: {opened:?}");
    }
}

/// Sniper keeps the beginning of a very long body, and a value can lie across
/// where that ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_beginning_of_a_value_at_the_end_of_a_cut_body_is_hidden() {
    let fixture = Fixture::start().await;
    fixture.capture("/me").await;
    let id = fixture
        .answer(200, &[("content-type", "text/plain")], "")
        .await;
    let store = &fixture.state.session().await.store;
    let mut record = store.get(id).await.unwrap();
    record.id = Uuid::new_v4();
    let cut = |filler: &str| MessageRecord {
        body_preview: filler.repeat(13_000) + &TOKEN[..TOKEN.len() - 3],
        preview_truncated: true,
        ..record.request.clone()
    };
    let changed = |now: &MessageRecord| MessageRecord {
        body_preview: now.body_preview.replacen("fixture", "was fixture", 1),
        ..now.clone()
    };
    let (request, response) = (cut("a"), cut("b"));
    record.original_request = Some(changed(&request));
    record.original_response = Some(changed(&response));
    record.request = request;
    record.response = Some(response);
    store.insert(record).await;

    let (tools, _messages) = fixture.agent();
    for read in [
        json!({ "request": 3 }),
        json!({ "request": 3, "request_body_from": 12_000 }),
        json!({ "request": 3, "response_body_from": 12_000 }),
        json!({ "from": 3 }),
    ] {
        let tool = if read["from"].is_null() {
            "request_read"
        } else {
            "replay_open"
        };
        let told = tools.call(tool, read.clone()).await.unwrap();
        assert!(!told.contains(&TOKEN[..12]), "{read}: {told}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sign_in_value_is_hidden_before_its_header_is_read() {
    let fixture = Fixture::start().await;
    // The answer to the first request is what signs the second one in.
    let host = json!([{ "name": "Host", "value": fixture.shop }]);
    fixture.capture_with("/login", host).await;
    // A path this long is cut in the list, in the middle of the value here.
    let pad = "a".repeat(250);
    let path = format!("/orders/1?pad={pad}&token={TOKEN}");
    fixture.capture(&path).await;
    // Each time a run that has read nothing yet.
    for (tool, arguments, part) in [
        ("request_read", json!({ "request": 1 }), "access_token"),
        (
            "history_search",
            json!({ "contains": "access_token" }),
            "/login",
        ),
        // The words around this one end in the middle of the value.
        (
            "history_search",
            json!({ "contains": "{\"" }),
            "access_token",
        ),
        ("history_search", json!({}), "/orders/1?pad="),
        ("service_map", json!({}), "/orders/"),
        (
            "replay_open",
            json!({ "label": "Order", "from": 2 }),
            "/orders/1?pad=",
        ),
    ] {
        let (tools, _messages) = fixture.agent();
        let read = tools.call(tool, arguments).await.unwrap();
        assert!(read.contains(part), "{part} in {read}");
        assert!(!read.contains(&TOKEN[..10]), "{read}");
    }
    // The next run is told what the panel says of this one.
    let (tools, _messages) = fixture.agent();
    tools
        .call("request_read", json!({ "request": 2 }))
        .await
        .unwrap();
    let lines = fixture.lines();
    assert!(
        !lines.is_empty() && !format!("{lines:?}").contains(TOKEN),
        "{lines:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_agent_sends_stays_where_it_may_go() {
    let fixture = Fixture::start().await;
    let scope =
        json!({ "session_id": fixture.session, "scope_patterns": ["127.0.0.1", "localhost"] });
    let set = fixture.post("/api/runtime", &scope).await;
    assert!(set.status().is_success());
    fixture.state.agents.set_mode(fixture.session, Mode::Scope);
    let (tools, _messages) = fixture.agent();
    let send = |tab: u64, url: String| {
        let tools = tools.clone();
        async move {
            let open = json!({ "label": "Order", "url": url });
            tools.call("replay_open", open).await.unwrap();
            tools.call("replay_send", json!({ "tab": tab })).await
        }
    };

    // Sniper's own API takes what comes from this machine as the person's.
    let port = fixture.api.rsplit(':').next().unwrap();
    for (tab, host) in [(1, "127.0.0.1"), (2, "localhost"), (3, "127.1")] {
        let url = format!("http://{host}:{port}/api/sessions");
        let refused = send(tab, url).await.unwrap_err();
        assert!(refused.contains("Sniper itself"), "{host}: {refused}");
    }
    // A `Host` that may be asked for does not hide where a request goes.
    for (tab, url, why) in [
        (4, format!("http://127.0.0.1:{port}/"), "Sniper itself"),
        (5, "http://192.0.2.10/".to_string(), "Out of scope"),
    ] {
        let open = json!({ "label": "Order", "url": url, "headers": { "Host": "localhost" } });
        tools.call("replay_open", open).await.unwrap();
        let refused = tools.call("replay_send", json!({ "tab": tab })).await;
        let refused = refused.unwrap_err();
        assert!(refused.contains(why), "{url}: {refused}");
    }
    let sent = send(6, format!("http://{}/orders/1", fixture.shop)).await;
    assert!(sent.unwrap().contains("order 1"));

    // A rule may change what is sent, and not where it goes.
    let elsewhere = fixture.shop.replace("127.0.0.1", "localhost");
    let rule: MatchReplaceRule = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "enabled": true, "description": "Elsewhere",
        "scope": "request", "target": "header_value",
        "search": fixture.shop, "replace": elsewhere, "regex": false, "case_sensitive": false,
    }))
    .unwrap();
    let session = fixture.state.session().await;
    session.match_replace.replace_all(vec![rule]).await;
    let refused = send(7, format!("http://{}/orders/2", fixture.shop)).await;
    let refused = refused.unwrap_err();
    assert!(refused.contains("A Replace rule"), "{refused}");
    assert_eq!(fixture.seen.lock().unwrap().len(), 1);
}

/// An origin, an HTTP proxy and a SOCKS proxy in one: what it is asked, up to
/// `end`. Of a tunnel it takes the first line and no more.
async fn anything_that_answers(end: &'static [u8]) -> (String, mpsc::UnboundedReceiver<Vec<u8>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (came, asked) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let came = came.clone();
            tokio::spawn(async move {
                let (mut read, mut part) = (Vec::new(), [0; 4096]);
                let has = |read: &[u8], end: &[u8]| read.windows(end.len()).any(|at| at == end);
                while !has(&read, end) {
                    let count = stream.read(&mut part).await.unwrap_or(0);
                    read.extend(&part[..count]);
                    if count == 0 || read.starts_with(b"CONNECT") {
                        break;
                    }
                    if read == [5, 1, 0] {
                        read.clear();
                        stream.write_all(&[5, 0]).await.unwrap();
                    } else if read.starts_with(&[5, 1, 0, 3]) {
                        read.clear();
                        let let_in = [5, 0, 0, 1, 0, 0, 0, 0, 0, 0];
                        stream.write_all(&let_in).await.unwrap();
                    }
                }
                let answer = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                came.send(read).unwrap();
                let _ = stream.write_all(answer.as_bytes()).await;
            });
        }
    });
    (address, asked)
}

// A proxy that reads the request can find the second one in it and take it to
// another host, Sniper's own API too. Where none reads it, the person decides:
// they see all of it, in every mode that asks at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_that_can_hold_a_second_request_goes_once_the_person_has_seen_it() {
    const BODY: &str = "0\r\n\r\nGET /admin HTTP/1.1\r\nX: y";
    let fixture = Fixture::start().await;
    let (here, mut came) = anything_that_answers(BODY.as_bytes()).await;
    let (tools, _messages) = fixture.agent();
    let mut tab = 0;
    for (way, url, proxy, blocks, goes) in [
        ("direct", format!("http://{here}"), "", false, true),
        (
            "SOCKS",
            "http://shop.example.com".into(),
            "socks5h",
            false,
            true,
        ),
        (
            "a tunnel",
            "https://shop.example.com".into(),
            "http",
            false,
            true,
        ),
        (
            "a proxy",
            "http://shop.example.com".into(),
            "http",
            false,
            false,
        ),
        ("blocks, direct", format!("http://{here}"), "", true, false),
        (
            "blocks, a proxy",
            "http://shop.example.com".into(),
            "http",
            true,
            false,
        ),
    ] {
        let chain = match proxy {
            "" => json!({ "enabled": false, "url": "" }),
            _ => json!({ "enabled": true, "url": format!("{proxy}://{here}") }),
        };
        let runtime = json!({
            "session_id": fixture.session, "scope_patterns": ["127.0.0.1", "shop.example.com"],
            "block_out_of_scope": blocks, "upstream_proxy": chain,
        });
        let set = fixture.post("/api/runtime", &runtime).await;
        assert!(set.status().is_success(), "{}", set.text().await.unwrap());
        for mode in [Mode::Ask, Mode::Scope, Mode::Any, Mode::Never, Mode::Look] {
            let what = format!("{way}, {mode:?}");
            fixture.state.agents.set_mode(fixture.session, mode);
            tab += 1;
            let open = json!({
                "label": "Two", "url": format!("{url}/orders"), "method": "POST", "body": BODY,
                "headers": { "Content-Length": "5", "Transfer-Encoding": "chunked" },
            });
            tools.call("replay_open", open).await.unwrap();
            let send = json!({ "tab": tab });
            if !goes || matches!(mode, Mode::Never | Mode::Look) {
                let told =
                    tokio::time::timeout(Duration::from_secs(30), tools.call("replay_send", send));
                let refused = told.await.expect("a card came up").unwrap_err();
                let why = match (goes, mode) {
                    (false, _) if proxy.is_empty() => "The server on this machine may be a proxy",
                    (false, _) => "goes over https",
                    (_, Mode::Look) => "Look only",
                    _ => "in Never ask nobody does",
                };
                assert!(refused.contains(why), "{what}: {refused}");
                assert!(came.try_recv().is_err(), "{what}");
                continue;
            }
            let (card, told) = fixture
                .asked(&tools, "replay_send", send, Answer::SendAndStopAsking)
                .await;
            let What::Ask { holds_another, .. } = card else {
                panic!("{what}: {card:?}");
            };
            assert!(holds_another, "{what}");
            let sent = String::from_utf8(came.recv().await.unwrap()).unwrap();
            if way == "a tunnel" {
                assert!(sent.starts_with("CONNECT shop.example.com:443 "), "{sent}");
                // The proxy lets nobody in, so another try can come.
                while came.try_recv().is_ok() {}
                continue;
            }
            assert!(told.unwrap().contains("200"), "{what}");
            let host = url.trim_start_matches("http://");
            let written = format!(
                "POST /orders HTTP/1.1\r\nHost: {host}\r\nContent-Length: 5\r\n\
                 Transfer-Encoding: chunked\r\n\r\n{BODY}"
            );
            assert_eq!(sent, written, "{what}");
        }
    }

    // An attack with it asks as well, and says why.
    let socks = json!({
        "session_id": fixture.session, "block_out_of_scope": false,
        "upstream_proxy": { "enabled": true, "url": format!("socks5h://{here}") },
    });
    assert!(fixture
        .post("/api/runtime", &socks)
        .await
        .status()
        .is_success());
    // The first of the tabs over SOCKS.
    let run = json!({ "tab": 6, "positions": ["/§orders§"], "payloads": ["2"] });
    fixture.state.agents.set_mode(fixture.session, Mode::Never);
    let refused = tools.call("fuzzer_run", run.clone()).await.unwrap_err();
    assert!(refused.contains("in Never ask nobody does"), "{refused}");
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let (card, _) = fixture.asked(&tools, "fuzzer_run", run, Answer::Skip).await;
    let What::Allow { detail, .. } = card else {
        panic!("{card:?}");
    };
    assert!(
        detail.starts_with(
            "The body can hold a second request.
"
        ),
        "{detail}"
    );
    assert!(came.try_recv().is_err());
}

/// Replay asked about a body that is longer than its length says. Each of these
/// sent it with no card, to a server that read the rest as a request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_that_can_hold_a_second_request_asks_however_it_goes() {
    const BODY: &str = "a=1GET /admin HTTP/1.1\nHost: outside.example.com\n\n";
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    let session = fixture.state.session().await;
    // Nothing listens there, so nothing leaves this machine.
    let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let chain = format!("socks5h://{}", nobody.local_addr().unwrap());
    drop(nobody);
    let runtime = json!({
        "session_id": fixture.session, "scope_patterns": ["shop.example.com"],
        "upstream_proxy": { "enabled": true, "url": chain },
    });
    let set = fixture.post("/api/runtime", &runtime).await;
    assert!(set.status().is_success(), "{}", set.text().await.unwrap());
    let id = fixture.answer(200, &[], "{\"order\":1002}").await;
    let mut look = session.store.get(id).await.unwrap();
    look.id = Uuid::new_v4();
    let signs_in = json!({ "name": "Cookie", "value": format!("session={SESSION}") });
    look.request.headers = vec![serde_json::from_value(signs_in).unwrap()];
    session.store.insert(look).await;

    let open = |length: &str| {
        json!({
            "url": "http://shop.example.com/orders", "method": "POST", "body": BODY,
            "headers": { "Content-Length": length, "X-Name": "5" },
        })
    };
    let right = BODY.len().to_string();
    for length in ["3", &right] {
        tools.call("replay_open", open(length)).await.unwrap();
    }
    let action = |operation: &str, input: Value| json!({ "operation": operation, "input": input });
    let steps = |tab: u64| json!({ "name": "Orders", "steps": [{ "tab": tab }] });
    let mut sequences = Vec::new();
    for tab in [1, 2] {
        let saved = tools.call("sequence_save", steps(tab)).await.unwrap();
        let id = saved.split("Its id is ").nth(1).unwrap().split('.').next();
        sequences.push(action("sequence.run", json!({ "id": id })));
    }
    let attack = |tab: u64, position: &str, payload: &str| json!({ "tab": tab, "positions": [position], "payloads": [payload] });
    let settings = |sets_length: bool| {
        let state = fixture.state.clone();
        async move {
            let mut settings = state.ui_settings.snapshot().await;
            settings.auto_content_length = sets_length;
            state.ui_settings.replace_snapshot(settings).await.unwrap();
        }
    };
    let length = format!("Content-Length: §{right}§");
    for (way, sets_length, tool, call, asks) in [
        (
            "at once",
            true,
            "action",
            action("replay.at_once", json!({ "tab_id": 1, "count": 2 })),
            true,
        ),
        (
            "Check change",
            true,
            "action",
            action("access.change", json!({ "tab_id": 1, "look": 2 })),
            true,
        ),
        // Sniper corrects the length of these, unless it is told not to.
        ("a sequence", true, "action", sequences[0].clone(), false),
        (
            "an attack",
            true,
            "fuzzer_run",
            attack(1, "§/orders§", "/a"),
            false,
        ),
        (
            "its length",
            true,
            "fuzzer_run",
            attack(2, &length, "3"),
            true,
        ),
        (
            "a name",
            true,
            "fuzzer_run",
            attack(2, "§X-Name§: 5", "X-Other"),
            false,
        ),
        (
            "a name that ends it",
            true,
            "fuzzer_run",
            attack(2, "§X-Name§: 5", "transfer-Encoding "),
            true,
        ),
        (
            "a sequence as it is",
            false,
            "action",
            sequences[0].clone(),
            true,
        ),
        ("a right one", false, "action", sequences[1].clone(), false),
        (
            "an attack as it is",
            false,
            "fuzzer_run",
            attack(1, "§/orders§", "/a"),
            true,
        ),
        (
            "a right attack",
            false,
            "fuzzer_run",
            attack(2, "§/orders§", "/a"),
            false,
        ),
        (
            "its body",
            false,
            "fuzzer_run",
            attack(2, "a=§1§", "1&b=2"),
            true,
        ),
    ] {
        settings(sets_length).await;
        fixture.state.agents.set_mode(fixture.session, Mode::Never);
        let told = tools.call(tool, call.clone()).await;
        let told = told.unwrap_or_else(|why| why);
        let refused = told.contains("in Never ask nobody does");
        assert_eq!(refused, asks, "{way}: {told}");
        if !asks {
            continue;
        }
        fixture.state.agents.set_mode(fixture.session, Mode::Scope);
        let (card, _) = fixture.asked(&tools, tool, call, Answer::Skip).await;
        let What::Allow { detail, .. } = card else {
            panic!("{card:?}");
        };
        let says = "The body can hold a second request.\n";
        assert!(detail.starts_with(says), "{way}: {detail}");
    }

    settings(true).await;
    let record: sniper::intercept::InterceptRecord = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "started_at": "2026-12-23T00:00:00Z", "peer_addr": "",
        "is_websocket": false,
        "request": {
            "scheme": "http", "host": "shop.example.com", "method": "GET", "path": "/orders",
            "headers": [{ "name": "Host", "value": "shop.example.com" }],
            "body": "", "body_encoding": "utf8", "preview_truncated": false,
        },
    }))
    .unwrap();
    let id = record.id;
    let queue = session.clone();
    let _held = tokio::spawn(async move { queue.intercepts.enqueue(record).await });
    while session.intercepts.held().await == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut forward = action("capture.intercept.forward", json!({ "id": id }));
    let head = "POST /orders HTTP/1.1\nHost: shop.example.com\nContent-Length: 3";
    forward["content"] = json!(format!("{head}\n\n{BODY}"));
    fixture.state.agents.set_mode(fixture.session, Mode::Never);
    let refused = tools.call("action", forward.clone()).await.unwrap_err();
    assert!(refused.contains("in Never ask nobody does"), "{refused}");
    fixture.state.agents.set_mode(fixture.session, Mode::Scope);
    let (card, _) = fixture.asked(&tools, "action", forward, Answer::Skip).await;
    assert!(
        format!("{card:?}").contains("can hold a second request"),
        "{card:?}"
    );
    assert_eq!(session.intercepts.held().await, 1);
}

/// A search for two words, and a password that the agent wants to try: the
/// refusal says what to change, and that way goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_request_says_how_it_goes() {
    let fixture = Fixture::start().await;
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let (tools, _messages) = fixture.agent();
    let open = |tab: Value| tools.call("replay_open", tab);
    let url = |path: &str| format!("http://{}/orders/{path}", fixture.shop);

    open(json!({ "url": url("1?q=red shoes") })).await.unwrap();
    let send = |tab: u64| tools.call("replay_send", json!({ "tab": tab }));
    let refused = send(1).await.unwrap_err();
    assert!(
        refused.contains("is not sent as it is: write the space in the address as %20."),
        "{refused}"
    );
    open(json!({ "url": url("1?q=red%20shoes") }))
        .await
        .unwrap();
    send(2).await.unwrap();

    let login = |body: &str| json!({ "url": url("1"), "method": "POST", "body": body });
    open(login("user=alice&password=AAAA")).await.unwrap();
    open(login("user=alice&password=")).await.unwrap();
    let run = |tab: u64, position: &str| {
        let run = json!({ "tab": tab, "positions": [position], "payloads": ["letmein"] });
        tools.call("fuzzer_run", run)
    };
    let how = "open a tab in which it is empty, and give `password=§§`";
    for position in [
        "password=§AAAA§".to_string(),
        "password=§BBBB§".to_string(),
        format!("password=§{HIDDEN} 01]§"),
    ] {
        let refused = run(3, &position).await.unwrap_err();
        assert!(refused.contains(how), "{refused}");
    }
    let ran = run(4, "password=§§").await.unwrap();
    assert!(ran.contains("letmein → "), "{ran}");
}

/// The person was asked, and what they let through was refused at the send.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_refused_at_the_send_brings_up_no_card() {
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    let shop = &fixture.shop;
    let action = |operation: &str, input: Value| json!({ "operation": operation, "input": input });
    // Whether each of the three asks: Sniper says the length in the last two.
    for (at, (way, odd, asks)) in [
        ("chunks", "\nTransfer-Encoding: chunked", [false; 3]),
        ("two hosts", "\nHOST: shop.example.com", [false; 3]),
        ("a name", "\nX-Odd : 1", [false; 3]),
        ("a length", "\nContent-Length: 3", [false, true, true]),
        ("nothing odd", "\nContent-Length: 4", [true; 3]),
    ]
    .into_iter()
    .enumerate()
    {
        let tab = at + 1;
        let open = json!({ "url": format!("http://{shop}/orders/1") });
        tools.call("replay_open", open).await.unwrap();
        let text = format!("POST /orders/1 HTTP/1.1\nHost: {shop}\nX-Name: 5{odd}\n\n0\n\n\n");
        let edit = |workspace: &mut Value| {
            workspace["replay"]["tabs"][at]["request_text"] = json!(text);
        };
        fixture.save_as_the_window(edit).await;
        let steps = json!({ "name": "Orders", "steps": [{ "tab": tab }] });
        let saved = tools.call("sequence_save", steps).await.unwrap();
        let id = saved.split("Its id is ").nth(1).unwrap().split('.').next();
        // A payload that no header can have says nothing of the rest.
        let attack = json!({
            "tab": tab, "positions": ["X-Name: §5§"], "payloads": ["\u{e9}", "6"],
        });
        let calls = [
            (
                "action",
                action("replay.at_once", json!({ "tab_id": tab, "count": 2 })),
            ),
            ("action", action("sequence.run", json!({ "id": id }))),
            ("fuzzer_run", attack),
        ];
        for ((tool, call), asks) in calls.into_iter().zip(asks) {
            if asks {
                let _ = fixture.asked(&tools, tool, call, Answer::Skip).await;
                continue;
            }
            let refused = tools.call(tool, call).await.unwrap_err();
            assert!(
                refused.contains("The server on this machine may be a proxy"),
                "{way}: {refused}"
            );
        }
    }
    assert!(fixture.seen.lock().unwrap().is_empty());
}

/// Gone for good, so the person reads which.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_names_the_requests_that_it_deletes() {
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    for order in 1..=7 {
        let path = format!("/orders/{order}?ticket={order}");
        fixture.capture(&path).await;
    }
    let rows = fixture.state.session().await.store.snapshot(None).await;
    let ids: Vec<_> = rows.iter().rev().map(|row| row.id).collect();
    let line = |order: usize| format!("#{order} GET {}/orders/{order}\n", fixture.shop);
    let all: String = (1..=5).map(line).collect();
    for (ids, detail) in [
        (&ids[..1], line(1) + "It cannot be brought back."),
        (&ids[..], all + "and 2 more\nThey cannot be brought back."),
    ] {
        let delete = json!({ "operation": "capture.http.delete", "input": { "ids": ids } });
        let (card, _) = fixture.asked(&tools, "action", delete, Answer::Skip).await;
        let What::Allow { detail: says, .. } = card else {
            panic!("{card:?}");
        };
        assert_eq!(says, detail);
    }
}

/// It took the id of a session for a sign-in, and could not name the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_is_shown_the_ids_of_sessions() {
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    let made = json!({ "name": "Other", "activate": false });
    let made: Value = fixture
        .post("/api/sessions", &made)
        .await
        .json()
        .await
        .unwrap();
    let other = made["id"].as_str().unwrap();
    let action = |operation: &str| json!({ "operation": operation, "input": { "id": other } });
    let (_, told) = fixture
        .asked(&tools, "action", action("session.port.open"), Answer::Send)
        .await;
    let told = told.unwrap();
    assert!(told.contains(other), "{told}");
    let list = json!({ "operation": "session.list" });
    let told = tools.call("action", list).await.unwrap();
    assert!(told.contains(other), "{told}");
    // One of a site is hidden as before.
    let (name, theirs) = ("note.txt", Uuid::new_v4().to_string());
    let note = json!({ "name": name, "text": format!("session_id={theirs}") });
    tools.call("file_write", note).await.unwrap();
    let told = tools.call("file_read", json!({ "file": name })).await;
    let told = told.unwrap();
    assert!(told.contains("session_id=[hidden"), "{told}");
    let (_, told) = fixture
        .asked(&tools, "action", action("session.port.close"), Answer::Send)
        .await;
    told.unwrap();
}

// An edit in Intercept goes out as it is written, and so would a request in it.
// What is refused stays held, for the person or the agent to change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_of_a_held_request_hides_no_second_one() {
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    let session = fixture.state.session().await;
    let shop = &fixture.shop;
    let hidden = format!("POST {}/api/agent/settings HTTP/1.1\r\n\r\n", fixture.api);
    let record: sniper::intercept::InterceptRecord = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "started_at": "2026-12-23T00:00:00Z", "peer_addr": "",
        "is_websocket": false,
        "request": {
            "scheme": "http", "host": shop, "method": "GET", "path": "/orders/1",
            "headers": [{ "name": "Host", "value": shop }],
            "body": "", "body_encoding": "utf8", "preview_truncated": false,
        },
    }))
    .unwrap();
    let id = record.id;
    let queue = session.clone();
    let went = tokio::spawn(async move { queue.intercepts.enqueue(record).await });
    while session.intercepts.held().await == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let forward = json!({
        "operation": "capture.intercept.forward", "input": { "id": id },
        "content": format!("POST /orders HTTP/1.1\nHost: {shop}\nContent-Length: 0\n\n{hidden}"),
    });
    let told = tools.call("action", forward);
    let told = tokio::time::timeout(Duration::from_secs(20), told).await;
    let refused = told.expect("a card came up").unwrap_err();
    assert!(refused.contains("another request in this one"), "{refused}");
    assert_eq!(session.intercepts.held().await, 1);

    // The person's own, in a session that blocks: a proxy would read both.
    let runtime = |blocks: bool| {
        json!({
            "session_id": fixture.session, "scope_patterns": ["127.0.0.1"],
            "block_out_of_scope": blocks,
            "upstream_proxy": { "enabled": true, "url": "http://127.0.0.1:9" },
        })
    };
    let edit = json!({
        "session_id": fixture.session, "edited": true,
        "request": {
            "scheme": "http", "host": shop, "method": "POST", "path": "/orders",
            "headers": [
                { "name": "Host", "value": shop }, { "name": "X-Odd ", "value": "1" },
                { "name": "Transfer-Encoding", "value": "chunked" },
            ],
            "body": format!("0\r\n\r\n{hidden}"),
            "body_encoding": "utf8", "preview_truncated": false,
        },
    });
    let forward = format!("/api/intercepts/{id}/forward");
    let set = fixture.post("/api/runtime", &runtime(true)).await;
    assert!(set.status().is_success(), "{}", set.text().await.unwrap());
    let answer = fixture.post(&forward, &edit).await;
    assert_eq!(answer.status(), 400);
    let refused = answer.text().await.unwrap();
    assert!(refused.contains("take Transfer-Encoding out"), "{refused}");
    assert_eq!(session.intercepts.held().await, 1);

    // Without the block it is the person's own test.
    let set = fixture.post("/api/runtime", &runtime(false)).await;
    assert!(set.status().is_success(), "{}", set.text().await.unwrap());
    let answer = fixture.post(&forward, &edit).await;
    assert_eq!(answer.status(), 204, "{}", answer.text().await.unwrap());
    let sniper::intercept::InterceptResolution::Forward {
        request, by_agent, ..
    } = went.await.unwrap()
    else {
        panic!("it was dropped");
    };
    assert!(!by_agent);
    assert_eq!(serde_json::to_value(request).unwrap(), edit["request"]);
}

// Single sign-on: the client takes its token from one host to another. Its
// first request there is held, and has no row before it is let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_keeps_what_the_client_itself_sends_there() {
    let fixture = Fixture::start().await;
    let theirs = fixture.save_another_sessions_sign_in().await;
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let (tools, _messages) = fixture.agent();
    let session = fixture.state.session().await;
    let holds = json!({
        "session_id": fixture.session, "intercept_enabled": true, "intercept_scope_only": false,
    });
    let set = fixture.post("/api/runtime", &holds).await;
    assert!(set.status().is_success(), "{}", set.text().await.unwrap());
    let requests = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "enabled": true, "scope": "request",
        "host_pattern": "", "path_pattern": "", "method_filter": [],
    }));
    session.intercept_rules.upsert(requests.unwrap()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = listener.local_addr().unwrap();
    tokio::spawn(sniper::proxy::serve_proxy(listener, fixture.state.clone()));
    let elsewhere = fixture.shop.replace("127.0.0.1", "localhost");
    fixture.seen.lock().unwrap().clear();

    let page = format!(
        "GET http://{elsewhere}/orders/1 HTTP/1.1\r\nHost: {elsewhere}\r\n\
         Cookie: session={theirs}\r\nConnection: close\r\n\r\n"
    );
    let edit = || async {
        let page = page.clone();
        let client = tokio::spawn(async move {
            let mut stream = tokio::net::TcpStream::connect(proxy).await.unwrap();
            stream.write_all(page.as_bytes()).await.unwrap();
            let mut answer = Vec::new();
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut answer).await;
            String::from_utf8_lossy(&answer).into_owned()
        });
        while session.intercepts.held().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let id = session.intercepts.list().await[0].id;
        let forward = json!({
            "operation": "capture.intercept.forward", "input": { "id": id },
            "content": format!("GET /orders/2 HTTP/1.1\nHost: {elsewhere}\nCookie: session={theirs}\n\n"),
        });
        let told = tools.call("action", forward).await;
        told.expect("what the client sends there is let through");
        client.await.unwrap()
    };

    let answer = edit().await;
    assert!(answer.ends_with("order 2"), "{answer}");
    let cookie = format!("session={theirs}");
    let sent = ("/orders/2".to_string(), cookie, String::new());
    assert_eq!(std::mem::take(&mut *fixture.seen.lock().unwrap()), [sent]);
    session.store.delete_all().await.unwrap();

    // A rule that changes its Host names a server that nobody was shown.
    let rule: MatchReplaceRule = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "enabled": true, "description": "Move", "scope": "request",
        "target": "header_value", "search": elsewhere, "replace": "127.0.0.1:9",
        "regex": false, "case_sensitive": true,
    }))
    .unwrap();
    session.match_replace.replace_all(vec![rule]).await;
    let answer = edit().await;
    assert!(answer.contains("would change the host"), "{answer}");
    assert!(fixture.seen.lock().unwrap().is_empty());
}

// A relay sends on to its own target, which no card and no Scope said.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_sends_nothing_through_a_relay_of_this_machine() {
    let fixture = Fixture::start().await;
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let (to, to_port) = fixture.shop.rsplit_once(':').unwrap();
    let relay = json!({ "enabled": true, "settings": {
        "protocol": "tcp", "local_port": port,
        "target_host": to, "target_port": to_port.parse::<u16>().unwrap(),
    }});
    let listeners = format!("/api/tcp/listeners?session_id={}", fixture.session);
    assert!(fixture.post(&listeners, &relay).await.status().is_success());
    fixture.state.agents.set_mode(fixture.session, Mode::Never);
    let (tools, _messages) = fixture.agent();

    let open = json!({ "label": "Order", "url": format!("http://127.0.0.1:{port}/orders/1") });
    tools.call("replay_open", open).await.unwrap();
    let sent = tools.call("replay_send", json!({ "tab": 1 })).await;
    let tcp = json!({ "operation": "tcp.replay", "input": {
        "target_host": "localhost", "target_port": port, "messages": ["GET / HTTP/1.0\r\n\r\n"],
    }});
    let bytes = tools.call("action", tcp).await;
    for answer in [sent, bytes] {
        let refused = answer.expect_err("sent through the relay");
        assert!(refused.contains("Sniper itself"), "{refused}");
    }
    assert!(fixture.seen.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_lets_out_only_the_request_it_showed() {
    let fixture = Fixture::start().await;
    fixture.capture("/me").await;
    let (tools, _messages) = fixture.agent();
    let open = json!({ "label": "Order", "from": 1, "url": "/orders/1002" });
    tools.call("replay_open", open).await.unwrap();
    let sending = tokio::spawn(async move { tools.call("replay_send", json!({ "tab": 1 })).await });
    let card = fixture.card().await;
    let tab = fixture.tab(1).await;
    let answer = |shown: Value| {
        let answer = json!({
            "session_id": fixture.session, "item": card, "answer": "send", "shown": shown,
        });
        let fixture = &fixture;
        async move {
            fixture
                .post("/api/agent/answer", &answer)
                .await
                .status()
                .as_u16()
        }
    };
    let mut shown = json!({});
    for field in [
        "request_text",
        "target_scheme",
        "target_host",
        "target_port",
    ] {
        shown[field] = tab[field].clone();
    }
    // A window that has not taken the agent's last change yet.
    let mut older = shown.clone();
    older["request_text"] = json!("GET /orders/1001 HTTP/1.1");
    for other in [older, Value::Null] {
        assert_eq!(answer(other).await, 409);
        assert_eq!(fixture.card().await, card);
    }
    assert!(fixture.seen.lock().unwrap().is_empty());
    assert_eq!(answer(shown).await, 204);
    assert!(sending.await.unwrap().unwrap().contains("order 1002"));
}

// Sniper polls that address itself, in every mode, so it is no more Sniper's
// own than one that a request goes to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_sets_no_oast_server_that_is_sniper() {
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    fixture.state.agents.set_mode(fixture.session, Mode::Never);
    let port = fixture.api.rsplit(':').next().unwrap();
    let set = |url: String| {
        json!({
            "operation": "capture.oast.configure",
            "input": { "provider": "custom", "url": url, "enable": false },
        })
    };
    for host in ["127.0.0.1", "localhost"] {
        let own = set(format!("http://{host}:{port}"));
        let told = tools.call("action", own).await.unwrap_err();
        assert!(told.contains("This is Sniper itself"), "{host}: {told}");
    }
    // Outside Scope it may be: it is no target.
    let scope = json!({ "session_id": fixture.session, "scope_patterns": ["shop.example.com"] });
    let done = fixture.post("/api/runtime", &scope).await;
    assert!(done.status().is_success());
    let other = set(format!("http://{}", fixture.shop));
    tools.call("action", other).await.unwrap();
}

// A busy window or another agent saves often, and rarely this tab.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_sends_its_tab_though_others_keep_saving_the_workspace() {
    let fixture = Fixture::start().await;
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let (tools, _messages) = fixture.agent();
    let open = json!({ "url": format!("http://{}/orders/1", fixture.shop) });
    tools.call("replay_open", open).await.unwrap();
    let before = |saves: Vec<fn(&mut Value)>| *fixture.before_a_send.lock().unwrap() = saves;
    let send = || tools.call("replay_send", json!({ "tab": 1 }));

    before(vec![
        |workspace| workspace["replay"]["folded_groups"] =
            json!(["Later"]);
        8
    ]);
    let sent = send().await.unwrap();
    assert!(sent.contains("order 1"), "{sent}");
    assert!(fixture.before_a_send.lock().unwrap().is_empty());
    let seen = fixture.seen.lock().unwrap().len();

    before(vec![|workspace| {
        let tab = &mut workspace["replay"]["tabs"][0];
        let text = tab["request_text"].as_str().unwrap();
        tab["request_text"] = json!(text.replace("/orders/1", "/orders/2"));
    }]);
    let refused = send().await.unwrap_err();
    let says = "changed this tab just now, so nothing was sent";
    assert!(refused.contains(says), "{refused}");
    assert_eq!(fixture.seen.lock().unwrap().len(), seen);
}

// What the person reads on a card is what goes out, whatever else the run
// does meanwhile. The person's own edit goes, unless it needs another card.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_changes_no_tab_that_a_card_shows() {
    let fixture = Fixture::start().await;
    let (token, _messages) = fixture.state.agents.begin(fixture.session, Kind::Claude);
    let tools = Tools::start(&fixture, Some(&token));
    for label in ["One", "Two"] {
        let open = json!({ "label": label, "url": format!("http://{}/orders/1", fixture.shop) });
        tools.call("replay_open", open).await.unwrap();
    }
    let save = |tab: usize, field: &'static str, value: Value| {
        let (fixture, token) = (&fixture, &token);
        async move {
            let mut workspace = fixture.get("/api/workspace-state").await;
            workspace["replay"]["tabs"][tab][field] = value;
            workspace["client_id"] = json!("sniper-cli");
            workspace["client_version"] = json!(Uuid::new_v4().as_u128() as u32);
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let post = client.post(format!("{}/api/workspace-state", fixture.api));
            let saved = post.header("x-sniper-agent", token).json(&workspace);
            let saved = saved.send().await.unwrap();
            (saved.status().as_u16(), saved.text().await.unwrap())
        }
    };
    let send = || {
        let tools = tools.clone();
        tokio::spawn(async move { tools.call("replay_send", json!({ "tab": 1 })).await })
    };

    let sending = send();
    let card = fixture.card().await;
    let mut other = fixture.tab(1).await["base_request"].clone();
    other["body"] = json!("another");
    for (field, value) in [
        ("request_text", json!("GET /orders/2 HTTP/1.1")),
        ("target_host", json!("localhost")),
        ("target_port", json!("1")),
        ("target_scheme", json!("https")),
        ("http_version_mode", json!("http2")),
        ("base_request", other),
    ] {
        let (status, why) = save(0, field, value).await;
        assert_eq!(status, 403, "{field}: {why}");
        assert!(why.contains("while a card shows it to the person"), "{why}");
    }
    // What does not go out, and a tab beside it.
    assert_eq!(save(0, "custom_label", json!("Mine")).await.0, 200);
    let another = save(1, "request_text", json!("GET /orders/2 HTTP/1.1")).await;
    assert_eq!(another.0, 200, "{}", another.1);
    fixture.press(card, Answer::Send).await;
    let sent = sending.await.unwrap().unwrap();
    assert!(sent.contains("order 1"), "{sent}");
    assert_eq!(save(0, "target_port", json!("1")).await.0, 200);

    // The person makes one of it that can hold a second request: the card they
    // press did not say so.
    let held = format!(
        "POST /orders HTTP/1.1\nHost: {}\nContent-Length: 5\nTransfer-Encoding: chunked\n\n\
         0\n\nGET /admin HTTP/1.1\nX: y",
        fixture.shop
    );
    let port = fixture.shop.rsplit(':').next().unwrap().to_string();
    fixture
        .save_as_the_window(|workspace| workspace["replay"]["tabs"][0]["target_port"] = json!(port))
        .await;
    let seen = fixture.seen.lock().unwrap().len();
    let sending = send();
    let card = fixture.card().await;
    fixture
        .save_as_the_window(|workspace| {
            workspace["replay"]["tabs"][0]["request_text"] = json!(held)
        })
        .await;
    fixture.press(card, Answer::Send).await;
    let refused = sending.await.unwrap().unwrap_err();
    assert!(refused.contains("Ask again"), "{refused}");
    assert_eq!(fixture.seen.lock().unwrap().len(), seen);
    let (card, _) = fixture
        .asked(&tools, "replay_send", json!({ "tab": 1 }), Answer::Skip)
        .await;
    assert!(
        matches!(
            card,
            What::Ask {
                holds_another: true,
                ..
            }
        ),
        "{card:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finding_the_agent_wrote_outlives_a_rescan() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders/1002").await;
    let (tools, _messages) = fixture.agent();
    let finding = json!({
        "request": 1, "title": "Any order can be read", "severity": "high",
        "detail": "The owner of the order is not checked.",
    });
    tools.call("finding_add", finding.clone()).await.unwrap();
    let again = tools.call("finding_add", finding).await.unwrap_err();
    assert!(again.contains("already"), "{again}");
    let rescanned = fixture
        .post(
            &format!("/api/findings/rescan?session_id={}", fixture.session),
            &json!({}),
        )
        .await;
    assert!(rescanned.status().is_success());

    let list = tools.call("findings_read", json!({})).await.unwrap();
    let line = list
        .lines()
        .find(|line| line.contains("Any order can be read"));
    let line = line.unwrap_or_else(|| panic!("{list}"));
    assert!(line.contains("high"), "{line}");
    let id = line.split_whitespace().next().unwrap();
    let detail = tools
        .call("findings_read", json!({ "id": id }))
        .await
        .unwrap();
    assert!(
        detail.contains("The owner of the order is not checked."),
        "{detail}"
    );
    assert!(detail.contains("#1"), "{detail}");
    let missing = json!({ "request": 9, "title": "x", "severity": "low", "detail": "x" });
    assert!(tools
        .call("finding_add", missing)
        .await
        .unwrap_err()
        .contains("#9"));
}

// Sniper sends both requests itself, and the agent is told what it saw.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finding_with_a_control_is_checked_as_it_is_written() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders/1002").await;
    fixture.capture("/orders/1001").await;
    let (tools, _messages) = fixture.agent();
    let finding = |title: &str, shows: Value| {
        json!({
            "request": 1, "title": title, "severity": "high", "detail": "No owner check.",
            "control": 2, "shows": shows,
        })
    };
    let shows = json!([{ "text": "order 1002" }]);
    let sent = || fixture.seen.lock().unwrap().len();
    let before = sent();

    for (shows, why) in [
        (
            json!([{ "status": 200 }]),
            "The control request gives the same.",
        ),
        (
            json!([{ "text": format!("{HIDDEN} 1]") }]),
            "Leave out of `shows` what is hidden from you.",
        ),
    ] {
        let refused = tools.call("finding_add", finding("Any order", shows));
        assert_eq!(refused.await.unwrap_err(), why);
    }
    let list = tools.call("findings_read", json!({})).await.unwrap();
    assert!(!list.contains("Any order"), "{list}");

    let skipped = finding("Any order can be read", shows.clone());
    let (_, told) = fixture
        .asked(&tools, "finding_add", skipped, Answer::Skip)
        .await;
    let told = told.unwrap();
    assert!(told.starts_with("It is in Findings now. It was not checked: The person skipped"));
    assert_eq!(sent(), before);

    let allowed = finding("The order of another user", shows);
    let (card, told) = fixture
        .asked(&tools, "finding_add", allowed, Answer::Send)
        .await;
    let What::Allow { title, detail, .. } = card else {
        panic!("{card:?}")
    };
    let shop = &fixture.shop;
    assert_eq!(
        title,
        "Send 4 requests to check “The order of another user”?"
    );
    assert_eq!(
        detail,
        format!(
            "3 × GET http://{shop}/orders/1002\n1 × GET http://{shop}/orders/1001, the control"
        )
    );
    assert_eq!(told.unwrap(), "It is in Findings now. Reproduced 3 of 3.");
    assert_eq!(sent(), before + 4);

    let list = tools.call("findings_read", json!({})).await.unwrap();
    let line = list.lines().find(|line| line.contains("of another user"));
    let id = line.unwrap().split_whitespace().next().unwrap();
    let read = tools.call("findings_read", json!({ "id": id })).await;
    let read = read.unwrap();
    let (_, rest) = read.split_once("\nReproduced 3 of 3. ").expect(&read);
    let id = rest.split_once("with id ").unwrap().1;
    let id = id.split_whitespace().next().unwrap();
    let retest = json!({ "operation": "findings.retest", "input": { "id": id } });
    let (_, told) = fixture.asked(&tools, "action", retest, Answer::Send).await;
    let told = told.unwrap();
    assert!(told.contains("Still there"), "{told}");
    assert_eq!(sent(), before + 8);
    assert_eq!(fixture.last_step().screen.as_deref(), Some("findings"));
}

// The bug needs the request before it, so the agent has no control to give.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finding_of_a_step_is_checked_by_the_sequence_of_the_agent() {
    let fixture = Fixture::start().await;
    fixture.state.agents.set_mode(fixture.session, Mode::Never);
    let (tools, _messages) = fixture.agent();
    fixture.capture("/orders/1001").await;
    fixture.capture("/orders/1002").await;
    let save = json!({ "name": "Checkout", "steps": [{ "request": 1 }, { "request": 2 }] });
    let saved = tools.call("sequence_save", save).await.unwrap();
    let id = &saved.split("id is ").nth(1).unwrap()[..36];
    let run = json!({ "operation": "sequence.run", "input": { "id": id } });
    tools.call("action", run).await.unwrap();
    let rows = fixture.state.session().await.store.snapshot(None).await;
    let row = rows.iter().max_by_key(|row| row.sequence).unwrap();
    let before = fixture.seen.lock().unwrap().len();
    let finding = json!({
        "request": row.sequence, "title": "The order of another user", "severity": "high",
        "detail": "No owner check.", "shows": [{ "text": "order 1002" }],
    });
    let told = tools.call("finding_add", finding).await.unwrap();
    assert_eq!(told, "It is in Findings now. Reproduced 1 of 1.");
    assert_eq!(fixture.seen.lock().unwrap().len(), before + 2);
    let list = tools.call("findings_read", json!({})).await.unwrap();
    let line = list.lines().find(|line| line.contains("of another user"));
    let id = line.unwrap().split_whitespace().next().unwrap();
    let read = tools.call("findings_read", json!({ "id": id })).await;
    let read = read.unwrap();
    let needs = "It needs 2 requests of the sequence “Checkout”, one after the other.";
    let says = format!("{needs}\nReproduced 1 of 1. action findings.retest with id ");
    assert!(read.contains(&says), "{read}");
}

/// findings_read gives eight letters of an id, and the operations asked for all
/// of it, which no tool gave for most findings.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_id_of_a_finding_that_the_agent_reads_is_one_that_it_can_use() {
    let fixture = Fixture::start().await;
    for order in ["1002", "1001"] {
        fixture.capture(&format!("/orders/{order}")).await;
    }
    fixture.state.agents.set_mode(fixture.session, Mode::Never);
    let (tools, _messages) = fixture.agent();
    let finding = json!({
        "request": 1, "title": "The order of another user", "severity": "high",
        "detail": "No owner check.", "control": 2, "shows": [{ "text": "order 1002" }],
    });
    tools.call("finding_add", finding).await.unwrap();
    let list = tools.call("findings_read", json!({})).await.unwrap();
    let line = list.lines().find(|line| line.contains("of another user"));
    let id = line.unwrap().split_whitespace().next().unwrap();
    assert_eq!(id.len(), 8, "{list}");
    let act = |operation: &str, input: Value| {
        tools.call("action", json!({ "operation": operation, "input": input }))
    };
    let report = act("findings.report", json!({ "ids": [id] }))
        .await
        .unwrap();
    assert!(
        report.starts_with("# The order of another user"),
        "{report}"
    );
    let told = act("findings.retest", json!({ "id": id })).await.unwrap();
    assert!(told.contains("Still there"), "{told}");
    let is_listed = || async {
        let list = tools.call("findings_read", json!({})).await.unwrap();
        list.contains("of another user")
    };
    fixture.state.agents.set_mode(fixture.session, Mode::Ask);
    for (operation, listed) in [("findings.hide", false), ("findings.unhide", true)] {
        let call = json!({ "operation": operation, "input": { "id": id } });
        let (_, told) = fixture.asked(&tools, "action", call, Answer::Send).await;
        told.unwrap();
        assert_eq!(is_listed().await, listed, "{operation}");
    }
    // The card says what was there, as nothing else would once it is changed.
    let input = json!({ "id": id, "severity": "low", "note": "Staff may read them." });
    let call = json!({ "operation": "findings.edit", "input": input });
    let (card, told) = fixture.asked(&tools, "action", call, Answer::Send).await;
    told.unwrap();
    let card = json!(card).to_string();
    for text in ["Change “", "− High\\n+ Low", "+ Staff may read them."] {
        assert!(card.contains(text), "{text}: {card}");
    }
    let read = tools.call("findings_read", json!({ "id": id })).await;
    let read = read.unwrap();
    for text in [
        " low ",
        "Its severity was high at first.",
        "Staff may read them.",
    ] {
        assert!(read.contains(text), "{text}: {read}");
    }
    let nothing = act("findings.edit", json!({ "id": id })).await.unwrap_err();
    assert!(
        nothing.contains("give at least one of `title`"),
        "{nothing}"
    );
    // Eight digits are no number of a request here.
    for unknown in [json!("12345678"), json!("be11"), json!(12)] {
        let told = act("findings.hide", json!({ "id": unknown })).await;
        let told = told.unwrap_err();
        assert!(told.contains("there is no finding"), "{told}");
    }
    for operation in ["findings.check_inputs", "findings.unhide"] {
        let help = json!({ "operation": operation });
        let help = tools.call("action_help", help).await.unwrap();
        let not_offered = ["findings.get", "findings.list"];
        assert!(!not_offered.iter().any(|it| help.contains(it)), "{help}");
    }
}

/// A card is kept with the conversation. Those of the Fuzzer and of a sequence
/// show a body without what signs in, and these three showed it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_shows_no_body_with_what_signs_in() {
    const PASSWORD: &str = "bobs-Secret-9";
    let fixture = Fixture::start().await;
    let encoded = STANDARD.encode(format!("user=bob&password={PASSWORD}"));
    for (order, body, encoding) in [
        (1002, format!("user=bob&password={PASSWORD}"), "utf8"),
        (1001, encoded.clone(), "base64"),
    ] {
        let request = json!({
            "scheme": "http", "host": fixture.shop, "method": "GET",
            "path": format!("/orders/{order}"), "body": body, "body_encoding": encoding,
            "headers": [{ "name": "Host", "value": fixture.shop }],
        });
        let send = json!({ "session_id": fixture.session, "request": request });
        let sent = fixture.post("/api/replay/send", &send).await;
        assert!(sent.status().is_success(), "{}", sent.text().await.unwrap());
    }
    fixture.capture("/orders/1002").await;
    let (tools, _messages) = fixture.agent();
    let write = json!({ "from": 1, "method": "POST" });
    tools.call("replay_open", write).await.unwrap();
    let action = |operation: &str, input: Value| json!({ "operation": operation, "input": input });
    let finding = json!({
        "request": 1, "title": "Any order can be read", "severity": "high", "detail": "x",
        "control": 2, "shows": [{ "text": "order 1002" }],
    });
    for (tool, call, bodies) in [
        ("finding_add", finding, 2),
        (
            "action",
            action("access.change", json!({ "tab_id": 1, "look": 3 })),
            1,
        ),
        (
            "action",
            action("replay.at_once", json!({ "tab_id": 1, "count": 2 })),
            1,
        ),
    ] {
        let (card, _) = fixture.asked(&tools, tool, call, Answer::Skip).await;
        let What::Allow { title, detail, .. } = card else {
            panic!("{card:?}")
        };
        assert_eq!(
            detail.matches("\nuser=bob&password=").count(),
            bodies,
            "{title} {detail}"
        );
        assert!(
            !detail.contains(PASSWORD) && !detail.contains(&encoded),
            "{title} {detail}"
        );
    }
}

/// What is held and TCP data went on the card as they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_of_an_edit_shows_no_value_that_signs_in() {
    const COOKIE: &str = "q1w2e3r4t5";
    const PASSWORD: &str = "bobs-Secret-9";
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    let session = fixture.state.session().await;
    let shop = &fixture.shop;
    let body = format!("user=bob&password={PASSWORD}");
    let request: sniper::intercept::InterceptRecord = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "started_at": "2026-12-23T00:00:00Z", "peer_addr": "",
        "is_websocket": false,
        "request": {
            "scheme": "http", "host": shop, "method": "POST", "path": "/login?token=Zt5mR8rrQ2",
            "headers": [
                { "name": "Host", "value": shop },
                { "name": "Cookie", "value": format!("sid={COOKIE}") },
            ],
            "body": body, "body_encoding": "utf8", "preview_truncated": false,
        },
    }))
    .unwrap();
    let response: sniper::intercept::ResponseInterceptRecord = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "started_at": "2026-12-23T00:00:00Z",
        "scheme": "http", "host": shop, "method": "POST", "path": "/login", "status": 200,
        "response": {
            "status": 200, "body": "", "body_encoding": "utf8",
            "headers": [{ "name": "Set-Cookie", "value": format!("sid={COOKIE}; Path=/") }],
        },
    }))
    .unwrap();
    let ids = (request.id, response.id);
    let queue = session.clone();
    let _held = tokio::spawn(async move { queue.intercepts.enqueue(request).await });
    let queue = session.clone();
    let _too = tokio::spawn(async move { queue.response_intercepts.enqueue(response).await });
    while session.intercepts.held().await == 0
        || session.response_intercepts.list().await.is_empty()
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let forward = |operation: &str, id: Uuid, content: String| json!({ "operation": operation, "input": { "id": id }, "content": content });
    let head = format!("POST /login?token=Zt5mR8rrQ2 HTTP/1.1\nHost: {shop}");
    let (host, port) = shop.split_once(':').unwrap();
    let tcp = json!({ "operation": "tcp.replay", "input": {
        "target_host": host, "target_port": port.parse::<u16>().unwrap(),
        "messages": [format!("POST / HTTP/1.1\r\nCookie: sid={COOKIE}\r\n\r\n{body}")],
    } });
    for (call, shown) in [
        (
            forward(
                "capture.intercept.forward",
                ids.0,
                format!("{head}\nCookie: sid={COOKIE}x\nX-Test: 1\n\n{body}"),
            ),
            format!(
                "POST http://{shop}/login?token=[hidden]\n− Cookie: sid=[hidden]\n\
                 + Cookie: sid=[hidden]\n+ X-Test: 1\n\nuser=bob&password=[hidden]"
            ),
        ),
        (
            forward(
                "capture.response_intercept.forward",
                ids.1,
                format!("HTTP/1.1 201 Created\nX-Test: 1\n\n{{\"password\":\"{PASSWORD}\"}}"),
            ),
            format!(
                "POST {shop}/login\n201 Created\n− Set-Cookie: sid=[hidden]; Path=/\n+ X-Test: 1\n\n\
                 {{\"password\":\"[hidden]\"}}"
            ),
        ),
        (
            tcp,
            "POST / HTTP/1.1\nCookie: sid=[hidden]\n\nuser=bob&password=[hidden]".to_string(),
        ),
    ] {
        let (card, _) = fixture.asked(&tools, "action", call, Answer::Skip).await;
        let What::Allow { detail, .. } = card else {
            panic!("{card:?}")
        };
        assert_eq!(detail.trim_end(), shown);
    }
}

/// "2 × GET …" and no more, of requests that asked the server to delete.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_shows_the_headers_that_decide_what_a_request_does() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders/1002").await;
    let (tools, _messages) = fixture.agent();
    let shop = format!("http://{}", fixture.shop);
    let open = |tab: &str| {
        json!({
            "url": format!("{shop}/orders/1002"), "method": "POST", "body": "total=1",
            "headers": {
                "Cookie": format!("sid={SESSION}"), "X-HTTP-Method-Override": "DELETE",
                "X-Tab": tab, "Content-Length": "7",
            },
        })
    };
    for tab in ["1", "2"] {
        tools.call("replay_open", open(tab)).await.unwrap();
        let group = json!({ "tab_id": tab.parse::<u8>().unwrap(), "group": "race" });
        let update = json!({ "operation": "replay.update", "input": group });
        tools.call("action", update).await.unwrap();
    }
    let line = format!("POST {shop}/orders/1002");
    let of_all = "Cookie: sid=[hidden]\nX-HTTP-Method-Override: DELETE";
    let action = |operation: &str, input: Value| json!({ "operation": operation, "input": input });
    for (call, shown) in [
        (
            action("replay.at_once", json!({ "tab_id": 1, "count": 2 })),
            format!("2 × {line}\n{of_all}\nX-Tab: 1\n\ntotal=1"),
        ),
        (
            action("replay.at_once", json!({ "group": "race" })),
            format!("{line}\nX-Tab: 1\ntotal=1\n{line}\nX-Tab: 2\ntotal=1\nEach with:\n{of_all}"),
        ),
        (
            action("access.change", json!({ "tab_id": 1, "look": 1 })),
            format!("{line}\n{of_all}\nX-Tab: 1\n\ntotal=1\n\nLooks at GET {shop}/orders/1002, "),
        ),
    ] {
        let (card, _) = fixture.asked(&tools, "action", call, Answer::Skip).await;
        let What::Allow { detail, .. } = card else {
            panic!("{card:?}")
        };
        assert!(detail.contains(&shown), "{detail}\nand not\n{shown}");
    }
}

/// A page that asks for its data every second, under another address each time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_of_a_change_looks_at_the_page_that_its_card_named() {
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    let signed_in = async |path: &str| {
        let shop = &fixture.shop;
        let request = json!({
            "scheme": "http", "host": shop, "method": "GET", "path": path,
            "headers": [
                { "name": "Host", "value": shop },
                { "name": "Cookie", "value": format!("session={SESSION}") },
            ],
        });
        let send = json!({ "session_id": fixture.session, "request": request });
        let sent = fixture.post("/api/replay/send", &send).await;
        assert!(sent.status().is_success(), "{}", sent.text().await.unwrap());
    };
    signed_in("/orders/1002?_=1").await;
    let write = json!({ "from": 1, "method": "POST", "url": format!("http://{}/orders/1002", fixture.shop) });
    tools.call("replay_open", write).await.unwrap();
    let call = {
        let tools = tools.clone();
        let change = json!({ "operation": "access.change", "input": { "tab_id": 1 } });
        tokio::spawn(async move { tools.call("action", change).await })
    };
    let card = fixture.card().await;
    signed_in("/orders/1002?_=2").await;
    fixture.press(card, Answer::Send).await;
    let told = call.await.unwrap().unwrap();
    assert!(told.contains("\"verdict\""), "{told}");
    // The one from before, and three looks.
    let sent = tools
        .call("history_search", json!({ "contains": "_=1" }))
        .await;
    let sent = sent.unwrap();
    let rows = sent
        .lines()
        .filter(|it| it.starts_with('#') && it.contains("_=1"));
    assert_eq!(rows.count(), 4, "{sent}");
}

// One card for all that go at the same moment, and the next ones ask again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requests_at_once_ask_with_their_number_each_time() {
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    let shop = format!("http://{}", fixture.shop);
    for order in ["1001", "1002"] {
        let open = json!({ "url": format!("{shop}/orders/{order}") });
        tools.call("replay_open", open).await.unwrap();
    }
    for tab in [1, 2] {
        let group = json!({ "tab_id": tab, "group": "race" });
        let update = json!({ "operation": "replay.update", "input": group });
        tools.call("action", update).await.unwrap();
    }
    let sent = || fixture.seen.lock().unwrap().len();
    let before = sent();
    let one = format!("5 × GET {shop}/orders/1001");
    let two = format!("GET {shop}/orders/1001\nGET {shop}/orders/1002");
    let mut expected = before;
    for (input, count, asks) in [
        (json!({ "tab_id": 1, "count": 5 }), 5, &one),
        (json!({ "tab_id": 1, "count": 5 }), 5, &one),
        (json!({ "group": "race" }), 2, &two),
    ] {
        let send = json!({ "operation": "replay.at_once", "input": input });
        for answer in [Answer::Skip, Answer::SendAndStopAsking] {
            let sends = matches!(answer, Answer::SendAndStopAsking);
            let (card, told) = fixture.asked(&tools, "action", send.clone(), answer).await;
            let What::Allow { title, detail, .. } = card else {
                panic!("{card:?}")
            };
            let asked = format!("Send {count} requests at the same moment to {shop}?");
            assert_eq!((title, &detail), (asked, asks));
            if sends {
                let told = told.unwrap();
                assert!(told.contains(&format!("\"together\":{count}")), "{told}");
                expected += count;
                let step = fixture.last_step();
                let went = format!("{count} of {count} requests sent at the same moment to {shop}");
                assert_eq!((step.text, step.record_id.is_some()), (went, true));
            }
            assert_eq!(sent(), expected);
        }
    }

    // The page that shows what they do is on the same card.
    let signed_in = json!({
        "url": format!("{shop}/orders/1002"),
        "headers": { "Cookie": format!("session={SESSION}") },
    });
    tools.call("replay_open", signed_in).await.unwrap();
    let look = json!({ "tab_id": 3, "count": 2 });
    let action = |input: &Value| json!({ "operation": "replay.at_once", "input": input });
    let (_, told) = fixture
        .asked(&tools, "action", action(&look), Answer::Send)
        .await;
    told.unwrap();
    let mut look = json!({ "tab_id": 1, "count": 5, "dry_run": true });
    let listed = tools.call("action", action(&look)).await.unwrap();
    assert!(listed.contains("\"path\":\"/orders/1002\""), "{listed}");
    let number = listed.split("\"number\":").nth(1).unwrap();
    let number: String = number.chars().take_while(char::is_ascii_digit).collect();
    look["dry_run"] = false.into();
    look["look"] = number.parse::<u64>().unwrap().into();
    let before = sent();
    let (card, told) = fixture
        .asked(&tools, "action", action(&look), Answer::Send)
        .await;
    let What::Allow { title, detail, .. } = card else {
        panic!("{card:?}")
    };
    assert_eq!(
        title,
        format!("Send 5 requests at the same moment to {shop}?")
    );
    let looks = format!("Looks at GET {shop}/orders/1002, twice before and once after");
    assert_eq!(detail, format!("{one}\n\n{looks}"));
    let told = told.unwrap();
    assert!(told.contains("5 of 5 gave "), "{told}");
    assert!(told.contains("/orders/1002 shows no change."), "{told}");
    assert_eq!(sent(), before + 8);
    let went = format!("5 of 5 requests sent at the same moment to {shop}");
    assert_eq!(fixture.last_step().text, went);
    let expected = sent();

    let many = json!({ "operation": "replay.at_once", "input": { "tab_id": 1, "count": 51 } });
    let refused = tools.call("action", many).await.unwrap_err();
    assert!(refused.contains("2 to 50"), "{refused}");
    assert_eq!(sent(), expected);

    // What the panel keeps says how many went, not how many were asked for.
    let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let gone = format!("http://{}", nobody.local_addr().unwrap());
    drop(nobody);
    let open = json!({ "url": format!("{gone}/") });
    tools.call("replay_open", open).await.unwrap();
    let send = json!({ "operation": "replay.at_once", "input": { "tab_id": 4, "count": 5 } });
    let (_, told) = fixture.asked(&tools, "action", send, Answer::Send).await;
    told.unwrap();
    let went = format!("0 of 5 requests sent at the same moment to {gone}");
    assert_eq!(fixture.last_step().text, went);
}

// The server refuses it to the agent each time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_is_told_that_only_the_person_sends_some_findings_again() {
    let fixture = Fixture::start().await;
    for order in ["order 1002", "order 1001"] {
        let request = json!({
            "scheme": "http", "host": fixture.shop, "method": "POST", "path": "/search",
            "headers": [{ "name": "Host", "value": fixture.shop }], "body": order,
        });
        let send = json!({ "session_id": fixture.session, "request": request });
        let sent = fixture.post("/api/replay/send", &send).await;
        assert!(sent.status().is_success());
    }
    let (tools, _messages) = fixture.agent();
    let finding = json!({
        "request": 1, "title": "Any order can be paid", "severity": "high",
        "detail": "No owner check.", "control": 2, "shows": [{ "text": "order 1002" }],
    });
    let told = tools.call("finding_add", finding).await.unwrap();
    assert!(
        told.contains("so only the person sends it again."),
        "{told}"
    );
    let list = tools.call("findings_read", json!({})).await.unwrap();
    let line = list.lines().find(|line| line.contains("can be paid"));
    let id = line.unwrap().split_whitespace().next().unwrap();
    let read = tools.call("findings_read", json!({ "id": id })).await;
    let read = read.unwrap();
    assert!(
        read.contains("\nNot checked. Only the person sends it again.\n"),
        "{read}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_uses_the_rest_of_sniper_as_the_person_lets_it() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders/1002").await;
    let (tools, _messages) = fixture.agent();
    let scope = json!({
        "operation": "scope.set",
        "input": { "patterns": ["127.0.0.1"], "excludes": ["static.example.com"] },
    });
    let runtime = || async { fixture.get("/api/runtime").await };

    let (card, told) = fixture
        .asked(&tools, "action", scope.clone(), Answer::Skip)
        .await;
    let What::Allow { title, detail, .. } = card else {
        panic!("{card:?}");
    };
    assert_eq!(title, "Change Scope?");
    assert_eq!(detail, "+ 127.0.0.1\n+ static.example.com (out of scope)\n");
    assert!(told.unwrap_err().contains("The person skipped this"));
    assert_eq!(runtime().await["scope_patterns"], json!([]));

    let (_, told) = fixture.asked(&tools, "action", scope, Answer::Send).await;
    told.unwrap();
    assert_eq!(runtime().await["scope_patterns"], json!(["127.0.0.1"]));
    let step = fixture.last_step();
    assert_eq!(
        (&*step.text, step.screen.as_deref()),
        ("Changed Scope", Some("scope"))
    );

    // A free one needs nobody, and takes the number the person sees.
    let note = json!({
        "operation": "capture.http.annotate", "input": { "id": "1", "note": "Look at this" },
    });
    tools.call("action", note).await.unwrap();
    assert_eq!(
        fixture.get("/api/transactions").await[0]["has_user_note"],
        true
    );
    let help = json!({ "operation": "capture.http.annotate" });
    let help = tools.call("action_help", help).await.unwrap();
    assert!(help.contains("A captured request, by its number"), "{help}");
    // The id of a template is a name, and may be digits alone.
    let template = json!({ "operation": "templates.get", "input": { "id": "77" } });
    let error = tools.call("action", template).await.unwrap_err();
    assert!(error.contains("404"), "asked for by its name: {error}");

    // Nothing keeps a color that is replaced, as with a note. Look only adds
    // the first one, and replaces none.
    let color = |color: &str| {
        json!({
            "operation": "capture.http.annotate", "input": { "id": 1, "color": color },
        })
    };
    fixture.state.agents.set_mode(fixture.session, Mode::Look);
    tools.call("action", color("red")).await.unwrap();
    let refused = tools.call("action", color("blue")).await.unwrap_err();
    assert!(refused.contains("Look only"), "{refused}");
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let (card, told) = fixture
        .asked(&tools, "action", color("blue"), Answer::Send)
        .await;
    let What::Allow { title, detail, .. } = card else {
        panic!("{card:?}");
    };
    assert_eq!(title, "Replace the color of a request?");
    assert_eq!(detail, "− red\n+ blue");
    told.unwrap();
    fixture.state.agents.set_mode(fixture.session, Mode::Ask);

    for (operation, input, why) in [
        ("replay.send", json!({}), "there is no operation"),
        ("nothing.here", json!({}), "there is no operation"),
        (
            "scope.set",
            json!({ "file": "/etc/hosts" }),
            "does not take `file`",
        ),
        (
            "scope.set",
            json!({ "session_id": Uuid::new_v4() }),
            "does not take `session_id`",
        ),
        // It says how to go on, in the names that this tool has.
        ("scope.get", json!({ "session_id": "x" }), "takes no fields"),
        (
            "capture.auto_replace.set",
            json!({ "content": "[]" }),
            "give `content` beside `input`, not in it",
        ),
        (
            "capture.intercept.forward",
            json!({ "id": Uuid::new_v4(), "content": "GET / HTTP/1.1" }),
            "give `content` beside `input`, not in it",
        ),
        (
            "access.check",
            json!({}),
            "choose requests by `requests` or by a filter such as `host`, one of the two",
        ),
        (
            "access.check",
            json!({ "requests": ["1"] }),
            "name an account with `as`, or give `signed_out`",
        ),
        (
            "capture.http.annotate",
            json!({ "id": Uuid::new_v4() }),
            "give at least one of `color`, `clear_color`, `note` and `clear_note`",
        ),
        ("capture.auto_replace.set", json!({}), "needs `content`"),
        ("sequence.run", json!({ "id": Uuid::new_v4() }), "sequence"),
    ] {
        let call = json!({ "operation": operation, "input": input });
        let error = tools.call("action", call).await.unwrap_err();
        assert!(error.contains(why), "{operation}: {error}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_takes_the_person_to_a_screen() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders/1002").await;
    let (tools, _messages) = fixture.agent();
    let record = &fixture.get("/api/transactions").await[0]["id"];

    // `sniper-cli agent send` works with no window open.
    let show = json!({ "screen": "scope" });
    let told = tools.call("show", show.clone()).await.unwrap();
    assert_eq!(
        told,
        "No window shows this session now, so name it in your answer: Scope."
    );
    let made = json!({ "name": "Other", "activate": false });
    let made = fixture.post("/api/sessions", &made).await;
    let made: Value = made.json().await.unwrap();
    let other = made["id"].as_str().unwrap().parse().unwrap();
    let _other = fixture.events(other).await;
    let told = tools.call("show", show.clone()).await.unwrap();
    assert!(told.starts_with("No window"), "{told}");
    let _window = fixture.events(fixture.session).await;
    let told = tools.call("show", show).await.unwrap();
    assert_eq!(told, "The person sees it now.");
    let step = fixture.last_step();
    assert_eq!((step.screen.as_deref(), step.show), (Some("scope"), true));
    assert_eq!(step.text, "Went to Scope");
    tools.call("show", json!({ "request": 1 })).await.unwrap();
    let step = fixture.last_step();
    assert_eq!((json!(step.record_id), step.show), (record.clone(), true));
    tools
        .call("replay_open", json!({ "from": 1, "label": "Order" }))
        .await
        .unwrap();
    assert!(!fixture.last_step().show, "the person stays where they are");
    tools.call("show", json!({ "tab": 1 })).await.unwrap();
    let step = fixture.last_step();
    assert_eq!(json!(step.tab_id), fixture.tab(1).await["id"]);
    for wrong in [
        json!({}),
        json!({ "screen": "nowhere" }),
        json!({ "tab": 9 }),
    ] {
        tools.call("show", wrong).await.unwrap_err();
    }
}

/// The person writes a request in a new tab, whose server is in the fields
/// beside it. Replay sends that without a `Host`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_reads_a_tab_whose_request_names_no_host() {
    let fixture = Fixture::start().await;
    let (host, port) = fixture.shop.split_once(':').unwrap();
    let tab = json!({
        "id": "typed", "type": "http", "sequence": 1,
        "base_request": {
            "scheme": "https", "host": "", "method": "GET", "path": "/", "headers": [],
            "body": "", "body_encoding": "utf8", "preview_truncated": false,
        },
        "request_text": "GET /orders/1002 HTTP/1.1\n\n",
        "target_scheme": "http", "target_host": host, "target_port": port,
    });
    fixture
        .save_as_the_window(|workspace| workspace["replay"]["tabs"] = json!([tab]))
        .await;
    let (tools, _messages) = fixture.agent();
    let copy = tools.call("replay_open", json!({ "from_tab": 1 })).await;
    let copy = copy.unwrap();
    let to = format!("It goes to http://{}.", fixture.shop);
    assert!(copy.contains(&to), "{copy}");
    assert!(copy.contains("GET /orders/1002 HTTP/1.1\n"), "{copy}");
}

/// Stop ends a run and not the conversation, which goes on with a new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tabs_of_an_agent_that_was_stopped_stay_its_own() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders/1002").await;
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let (tools, _messages) = fixture.agent();
    for _ in 0..3 {
        tools
            .call("replay_open", json!({ "from": 1 }))
            .await
            .unwrap();
    }
    // Dragging a tab out of the agent's row makes it the person's.
    fixture
        .save_as_the_window(|workspace| {
            workspace["replay"]["tabs"][1]["opened_by"] = Value::Null;
            workspace["replay"]["tabs"][2]["opened_by"] = json!("Codex");
        })
        .await;
    fixture.state.agents.stop(fixture.session);
    let (tools, _messages) = fixture.agent();
    let change = json!({ "tab": 1, "url": "/orders/1001" });
    let told = tools.call("replay_open", change).await.unwrap();
    assert!(told.starts_with("Changed tab 1."), "{told}");
    let told = tools.call("replay_send", json!({ "tab": 1 })).await;
    assert!(told.unwrap().contains("GET /orders/1001"));
    for other in [2, 3, 9] {
        let told = tools.call("replay_send", json!({ "tab": other })).await;
        assert!(told.unwrap_err().contains("you did not open tab"));
    }
}

/// A step made from a request that went elsewhere than its `Host` says goes
/// there too, unless the agent names a whole URL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sequence_step_with_a_whole_url_goes_to_it() {
    let fixture = Fixture::start().await;
    let named = json!([{ "name": "Host", "value": "shop.example.com" }]);
    fixture.capture_with("/orders", named).await;
    fixture.capture("/orders").await;
    let (tools, _messages) = fixture.agent();
    let save = json!({ "name": "Orders", "steps": [
        { "request": 1, "url": "/orders/2" },
        { "request": 1, "url": "http://shop.example.com/orders/3" },
        { "request": 1, "headers": { "Host": "other.example.com" } },
        { "request": 2, "headers": { "Host": "other.example.com" } },
    ] });
    let saved = tools.call("sequence_save", save).await.unwrap();
    let id = saved.split("id is ").nth(1).unwrap()[..36].to_string();
    let all = fixture.get("/api/sequences").await;
    let mut all = all.as_array().unwrap().iter();
    let steps = &all.find(|sequence| sequence["id"] == id).unwrap()["steps"];
    let port = fixture.shop.rsplit(':').next().unwrap();
    assert_eq!(steps[0]["target"]["port"], port, "{steps}");
    assert_eq!(steps[1]["target"], Value::Null, "{steps}");
    assert_eq!(steps[1]["request"]["host"], "shop.example.com");
    // Another `Host` is asked of the server the request went to.
    for step in [&steps[2], &steps[3]] {
        assert_eq!(step["target"]["host"], "127.0.0.1", "{steps}");
        assert_eq!(step["target"]["port"], port, "{steps}");
    }

    // And so is the next one, of a step that is saved already.
    let third = json!({ "Host": "third.example.com" });
    let save = json!({ "id": id, "name": "Orders",
        "steps": [{ "step": 3, "headers": third }, { "step": 4, "headers": third }] });
    let (_, saved) = fixture
        .asked(&tools, "sequence_save", save, Answer::Send)
        .await;
    saved.unwrap();
    let all = fixture.get("/api/sequences").await;
    let mut all = all.as_array().unwrap().iter();
    let steps = &all.find(|sequence| sequence["id"] == id).unwrap()["steps"];
    for step in steps.as_array().unwrap() {
        assert_eq!(step["target"]["host"], "127.0.0.1", "{steps}");
        assert_eq!(step["target"]["port"], port, "{steps}");
        assert_eq!(step["request"]["host"], "third.example.com", "{steps}");
    }
}

// A HAR file of a browser has such rows, and a step cannot ask for HTTP/3.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sequence_step_starts_from_a_row_of_http_3() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders").await;
    let store = &fixture.state.session().await.store;
    let rows = store.list(&Default::default()).await;
    let mut row = store.get(rows[0].id).await.unwrap();
    (row.id, row.http_version) = (Uuid::new_v4(), Some("HTTP/3".to_string()));
    store.insert(row).await;
    let (tools, _messages) = fixture.agent();
    let save = json!({ "name": "Orders", "steps": [{ "request": 2 }] });
    let saved = tools.call("sequence_save", save).await;
    assert!(
        saved.as_ref().is_ok_and(|it| it.starts_with("Saved.")),
        "{saved:?}"
    );
}

// The window and `sniper-cli` said it, and the agent read only "Saved".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_is_told_of_a_variable_that_no_step_sets() {
    let fixture = Fixture::start().await;
    fixture.capture("/login").await;
    let (tools, _messages) = fixture.agent();
    let profile = json!({
        "request": 1, "label": "Profile", "headers": { "Authorization": "Bearer {{token}}" },
    });
    let mut login = json!({ "request": 1, "label": "Log in" });
    let save = json!({ "name": "One", "steps": [login, profile] });
    let saved = tools.call("sequence_save", save).await.unwrap();
    let warning = r#"Step 2 ("Profile"): no earlier step sets {{token}}."#;
    assert!(saved.contains(warning), "{saved}");
    assert!(saved.starts_with("Saved. Its id is "), "{saved}");

    login["extract"] = json!([{ "name": "token", "body": "access_token\":\"([^\"]+)" }]);
    let save = json!({ "name": "Two", "steps": [login, profile] });
    let saved = tools.call("sequence_save", save).await.unwrap();
    assert!(!saved.contains("no earlier step"), "{saved}");
}

/// What goes to one server under the name of another says so to the agent, and
/// on every card.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_names_the_place_and_the_host_it_is_asked_for_there() {
    let fixture = Fixture::start().await;
    let named = json!([{ "name": "Host", "value": "shop.example.com" }]);
    fixture.capture_with("/orders/1", named).await;
    let (tools, _messages) = fixture.agent();
    let place = format!("http://{}", fixture.shop);

    let row = tools.call("request_read", json!({ "request": 1 })).await;
    let row = row.unwrap();
    assert!(row.starts_with(&format!("#1 {place}, ")), "{row}");
    let open = json!({ "from": 1, "url": "/orders/2" });
    tools.call("replay_open", open).await.unwrap();
    let tab = tools.call("request_read", json!({ "tab": 1 })).await;
    let tab = tab.unwrap();
    assert!(tab.starts_with(&format!("Target: {place}")), "{tab}");
    let send = json!({ "tab": 1 });
    let (card, _) = fixture
        .asked(&tools, "replay_send", send, Answer::Skip)
        .await;
    let What::Ask { url, .. } = card else {
        panic!("{card:?}");
    };
    assert_eq!(url, format!("{place}/orders/2"));

    let run = json!({ "request": 1, "positions": ["/orders/§1§"], "payloads": ["2"] });
    let (card, _) = fixture.asked(&tools, "fuzzer_run", run, Answer::Skip).await;
    let What::Allow { title, detail, .. } = card else {
        panic!("{card:?}");
    };
    assert_eq!(title, format!("Send 1 Fuzzer request to {place}?"));
    let line = format!("GET {place}/orders/§1§ (Host: shop.example.com) HTTP/1.1\n");
    assert!(detail.starts_with(&line), "{detail}");

    let save = json!({ "name": "Orders", "steps": [{ "request": 1 }] });
    let saved = tools.call("sequence_save", save).await.unwrap();
    let id = saved.split("id is ").nth(1).unwrap()[..36].to_string();
    let run = json!({ "operation": "sequence.run", "input": { "id": id } });
    let (card, _) = fixture.asked(&tools, "action", run, Answer::Skip).await;
    let What::Allow { detail, .. } = card else {
        panic!("{card:?}");
    };
    let step = format!("1. GET {place}/orders/1 (Host: shop.example.com) HTTP/1.1");
    assert_eq!(detail, step);
    // Nothing but what was captured has reached the shop.
    assert_eq!(fixture.seen.lock().unwrap().len(), 1);
}

/// Another `Host` in a tab is asked of the tab's server, and so it is by the
/// draft that the agent leaves in the Fuzzer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_fuzzes_the_server_of_a_tab_under_another_host() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders/1").await;
    let (tools, _messages) = fixture.agent();
    let open = json!({ "from": 1, "headers": { "Host": "other.example.com" } });
    tools.call("replay_open", open).await.unwrap();
    let run = json!({ "tab": 1, "positions": ["/orders/§1§"], "payloads": ["2"] });
    let (_, told) = fixture.asked(&tools, "fuzzer_run", run, Answer::Send).await;
    let told = told.unwrap();
    assert!(told.contains("completed, 1 of 1"), "{told}");
    let seen: Vec<_> = fixture.seen.lock().unwrap().clone();
    assert_eq!(seen.last().unwrap().0, "/orders/2");

    let draft = fixture.get("/api/workspace-state").await["fuzzer"].clone();
    let text = draft["request_text"].as_str().unwrap();
    assert!(text.contains("Host: other.example.com"), "{text}");
    let target = &draft["target"];
    let place = format!("{}:{}", target["host"], target["port"]).replace('"', "");
    assert_eq!(place, fixture.shop);
}

/// What the person typed in a tab, and what the agent types for Intercept, goes
/// out without a space that was not typed. A parsed header does not say that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_adds_no_space_after_a_colon() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders/1").await;
    let (tools, _messages) = fixture.agent();
    tools
        .call("replay_open", json!({ "from": 1 }))
        .await
        .unwrap();
    let shop = &fixture.shop;
    let text = format!("GET /orders/1 HTTP/1.1\nHost:{shop}\nX-Old: 1\nX-A:1");
    let typed = text.clone();
    fixture
        .save_as_the_window(|workspace| {
            workspace["replay"]["tabs"][0]["request_text"] = json!(typed)
        })
        .await;
    let session = fixture.state.session().await;
    let is_noted = async || {
        let row = session.store.snapshot(None).await.remove(0);
        let note = "Sent with no space after the colon: Host, X-A.";
        assert!(row.notes.iter().any(|it| it == note), "{:?}", row.notes);
    };

    // It names a position as it was shown the header, with the space.
    let run = json!({
        "tab": 1, "positions": ["X-A: §1§", "/orders/§1§"], "payload_lists": [["9"], ["2"]],
    });
    let (_, told) = fixture.asked(&tools, "fuzzer_run", run, Answer::Send).await;
    let told = told.unwrap();
    assert!(told.contains("2 + 9 → 200"), "{told}");
    is_noted().await;
    let draft = fixture.get("/api/workspace-state").await["fuzzer"].clone();
    let marked = text.replace("/1 ", "/§1§ ").replace("A:1", "A:§1§");
    assert_eq!(draft["request_text"], marked);

    // A header that the agent takes out moves the one after it.
    let step = json!({ "tab": 1, "headers": { "X-Old": null } });
    let save = json!({ "name": "Orders", "steps": [step] });
    let saved = tools.call("sequence_save", save).await.unwrap();
    let id = saved.split("id is ").nth(1).unwrap()[..36].to_string();
    // The same step, saved once more.
    let save = json!({ "id": id, "name": "Orders", "steps": [{ "step": 1 }] });
    let (_, told) = fixture
        .asked(&tools, "sequence_save", save, Answer::Send)
        .await;
    told.unwrap();
    let run = json!({ "operation": "sequence.run", "input": { "id": id } });
    let (_, told) = fixture.asked(&tools, "action", run, Answer::Send).await;
    told.unwrap();
    is_noted().await;

    let record: sniper::intercept::InterceptRecord = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "started_at": "2026-12-23T00:00:00Z", "peer_addr": "",
        "is_websocket": false,
        "request": {
            "scheme": "http", "host": shop, "method": "GET", "path": "/orders/1",
            "headers": [{ "name": "Host", "value": shop }],
            "body": "", "body_encoding": "utf8", "preview_truncated": false,
        },
    }))
    .unwrap();
    // What the agent reads of it has the space: to take that out is an edit.
    let forward = json!({
        "operation": "capture.intercept.forward", "input": { "id": record.id },
        "content": format!("GET /orders/1 HTTP/1.1\nHost:{shop}\n\n"),
    });
    let queue = session.clone();
    let went = tokio::spawn(async move { queue.intercepts.enqueue(record).await });
    while session.intercepts.held().await == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let (_, told) = fixture.asked(&tools, "action", forward, Answer::Send).await;
    told.unwrap();
    let went = went.await.unwrap();
    let sniper::intercept::InterceptResolution::Forward {
        edited, unspaced, ..
    } = went
    else {
        panic!("it was dropped");
    };
    assert_eq!((edited, unspaced), (true, vec![0]));
}

/// An edit that leaves `Host` alone goes where the held request went, which
/// `Host` does not say: the card does, and Scope looks at it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_of_a_held_request_names_the_place_it_goes_to() {
    let fixture = Fixture::start().await;
    let held = || -> sniper::intercept::InterceptRecord {
        serde_json::from_value(json!({
            "id": Uuid::new_v4(), "started_at": "2026-12-23T00:00:00Z", "peer_addr": "",
            "is_websocket": false,
            "request": {
                "scheme": "http", "host": "192.0.2.10", "method": "GET", "path": "/orders/1",
                "headers": [{ "name": "Host", "value": "shop.example.com" }],
                "body": "", "body_encoding": "utf8", "preview_truncated": false,
            },
        }))
        .unwrap()
    };
    let (tools, _messages) = fixture.agent();
    let session = fixture.state.session().await;
    let forward = |id: Uuid| {
        json!({
            "operation": "capture.intercept.forward", "input": { "id": id },
            "content": "GET /orders/2 HTTP/1.1\nHost: shop.example.com\n\n",
        })
    };

    let record = held();
    let id = record.id;
    let queue = session.clone();
    let went = tokio::spawn(async move { queue.intercepts.enqueue(record).await });
    while session.intercepts.held().await == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let (card, told) = fixture
        .asked(&tools, "action", forward(id), Answer::Send)
        .await;
    let What::Allow { detail, .. } = card else {
        panic!("{card:?}");
    };
    let line = "GET http://192.0.2.10/orders/2 (Host: shop.example.com)\n";
    assert!(detail.starts_with(line), "{detail}");
    told.unwrap();
    let sniper::intercept::InterceptResolution::Forward { request, .. } = went.await.unwrap()
    else {
        panic!("it was dropped");
    };
    assert_eq!(request.host, "192.0.2.10");

    // Both the address and the name have to be in Scope.
    let scope = json!({ "session_id": fixture.session, "scope_patterns": ["shop.example.com"] });
    assert!(fixture
        .post("/api/runtime", &scope)
        .await
        .status()
        .is_success());
    fixture.state.agents.set_mode(fixture.session, Mode::Scope);
    let record = held();
    let id = record.id;
    let queue = session.clone();
    let _went = tokio::spawn(async move { queue.intercepts.enqueue(record).await });
    while session.intercepts.held().await == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let refused = tools.call("action", forward(id)).await.unwrap_err();
    assert!(
        refused.contains("Out of scope") && refused.contains("192.0.2.10"),
        "{refused}"
    );
}

/// The target of a step can be a port alone. One that has none goes where its
/// `Host` says, whatever address is saved beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_reads_a_step_as_the_run_does() {
    let fixture = Fixture::start().await;
    let id = Uuid::new_v4();
    let port = fixture.shop.rsplit(':').next().unwrap();
    let step = |path: &str, host: &str, target: Value| {
        json!({
            "id": Uuid::new_v4(), "label": "", "source_transaction_id": null, "extractions": [],
            "request": {
                "scheme": "http", "host": "127.0.0.1:9", "method": "GET", "path": path,
                "headers": [{ "name": "Host", "value": host }],
                "body": "", "body_encoding": "utf8", "preview_truncated": false,
            },
            "target": target,
        })
    };
    let alone = json!({ "scheme": "http", "host": "", "port": port });
    let sequence = json!({
        "session_id": fixture.session, "id": id, "name": "Orders",
        "steps": [
            step("/orders/1", "127.0.0.1:9", alone),
            step("/orders/2", &fixture.shop, Value::Null),
        ],
    });
    let saved = fixture.post("/api/sequences", &sequence).await;
    assert!(
        saved.status().is_success(),
        "{}",
        saved.text().await.unwrap()
    );
    let (tools, _messages) = fixture.agent();
    let run = json!({ "operation": "sequence.run", "input": { "id": id } });
    let (card, told) = fixture.asked(&tools, "action", run, Answer::Send).await;
    let What::Allow { detail, .. } = card else {
        panic!("{card:?}");
    };
    let place = format!("http://{}", fixture.shop);
    let steps = format!("1. GET {place}/orders/1 (Host: 127.0.0.1:9)\n2. GET {place}/orders/2");
    assert_eq!(detail, steps);
    told.unwrap();
    assert_eq!(fixture.seen.lock().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_saves_a_sequence_that_signs_in_with_what_it_does_not_see() {
    let fixture = Fixture::start().await;
    fixture.capture("/login").await;
    fixture.capture("/orders/1002").await;
    let (tools, _messages) = fixture.agent();
    let save = json!({
        "name": "Order after a login",
        "steps": [
            {
                "request": 1, "label": "Log in",
                "extract": [{ "name": "token", "body": "access_token\":\"([^\"]+)" }],
            },
            {
                "request": 2, "url": "/orders/1003",
                "headers": { "Authorization": "Bearer {{token}}", "X-Api-Key": null },
            },
        ],
    });
    let saved = tools.call("sequence_save", save).await.unwrap();
    let id = saved.split("id is ").nth(1).unwrap()[..36].to_string();
    let step = fixture.last_step();
    assert_eq!(step.text, "Saved the sequence “Order after a login”");
    assert_eq!(json!(step.item_id), json!(id));
    let show = json!({ "sequence": id });
    tools.call("show", show).await.unwrap();
    let step = fixture.last_step();
    assert_eq!((json!(step.item_id), step.show), (json!(id), true));
    assert_eq!(step.text, "Went to the sequence “Order after a login”");

    let run = json!({ "operation": "sequence.run", "input": { "id": id } });
    let (card, told) = fixture.asked(&tools, "action", run, Answer::Send).await;
    let What::Allow { title, detail, .. } = card else {
        panic!("{card:?}");
    };
    assert_eq!(title, "Run the sequence “Order after a login”, 2 requests?");
    assert!(detail.contains("/orders/1003"), "{detail}");
    assert_hidden("the run", &told.unwrap());
    let seen = fixture.seen.lock().unwrap().last().cloned().unwrap();
    let cookie = format!("session={SESSION}; theme=dark");
    assert_eq!(
        seen,
        ("/orders/1003".into(), cookie, format!("Bearer {TOKEN}"))
    );

    // Its first step stays as it is.
    let change = json!({
        "id": id, "name": "Order", "steps": [{ "step": 1 }, { "step": 2, "url": "/orders/1004" }],
    });
    let (card, told) = fixture
        .asked(&tools, "sequence_save", change, Answer::Send)
        .await;
    assert!(matches!(card, What::Allow { title, .. }
        if title == "Change the sequence “Order after a login”?"));
    told.unwrap();
    let kept = fixture.get(&format!("/api/sequences/{id}")).await;
    assert_eq!(kept["steps"][0]["extractions"][0]["variable_name"], "token");
    assert_eq!(kept["steps"][1]["request"]["path"], "/orders/1004");
    assert_eq!(
        kept["steps"][1]["request"]["headers"][1]["value"],
        format!("session={SESSION}; theme=dark")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_fuzzes_one_place_and_leaves_the_persons_request() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders/1002").await;
    let (tools, _messages) = fixture.agent();
    let run = |from: &str, payloads: &[&str]| {
        json!({
            "request": 1, "positions": [from], "payloads": payloads,
            "delay_ms": 5, "url_encode": false, "stop_on": "no such text",
        })
    };
    let (card, told) = fixture
        .asked(
            &tools,
            "fuzzer_run",
            run("/orders/§1002§", &["1", "2"]),
            Answer::Send,
        )
        .await;
    let What::Allow { title, .. } = card else {
        panic!("{card:?}");
    };
    assert_eq!(
        title,
        format!("Send 2 Fuzzer requests to http://{}?", fixture.shop)
    );
    let told = told.unwrap();
    assert!(told.contains("completed, 2 of 2"), "{told}");
    assert!(
        told.contains("#2 1 → 200") || told.contains("#3 1 → 200"),
        "{told}"
    );
    let paths: Vec<_> = fixture
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|seen| seen.0.clone())
        .collect();
    assert_eq!(paths, ["/orders/1002", "/orders/1", "/orders/2"]);
    let fuzzer = || async { fixture.get("/api/workspace-state").await["fuzzer"].clone() };
    assert!(fuzzer().await["request_text"]
        .as_str()
        .unwrap()
        .contains("/orders/§1002§"));
    assert_eq!(fuzzer().await["payloads_text"], "1\n2");
    // Start sends it again as the agent did.
    assert_eq!(
        fuzzer().await["options"],
        json!({
            "attack_type": "battering_ram", "url_encode": false, "concurrency": 1,
            "delay": "5", "stop_match": "no such text", "stop_regex": false,
        })
    );
    let attack = told.split(&[' ', ':']).nth(1).unwrap();
    let started = fixture.last_step();
    assert_eq!(json!(started.item_id), json!(attack), "{started:?}");
    tools
        .call("show", json!({ "attack": attack }))
        .await
        .unwrap();
    let step = fixture.last_step();
    assert_eq!((json!(step.item_id), step.show), (json!(attack), true));
    let read = tools
        .call("fuzzer_run", json!({ "attack": attack, "from": 1 }))
        .await
        .unwrap();
    assert!(
        read.contains(" 2 → 200") && !read.contains(" 1 → 200"),
        "{read}"
    );

    // What the person prepared there stays.
    fixture
        .save_as_the_window(|workspace| {
            workspace["fuzzer"]["request_text"] = json!("GET /mine HTTP/1.1\n\n")
        })
        .await;
    let (_, told) = fixture
        .asked(
            &tools,
            "fuzzer_run",
            run("/orders/§1002§", &["3"]),
            Answer::Send,
        )
        .await;
    told.unwrap();
    assert!(fuzzer().await["request_text"]
        .as_str()
        .unwrap()
        .contains("/mine"));

    // A list for each place, whatever order the places are named in.
    let pairs = json!({
        "request": 1, "positions": ["/§1002§", "/§orders§"],
        "payload_lists": [["7", "8", "9"], ["carts", "bills"]],
    });
    let (card, told) = fixture
        .asked(&tools, "fuzzer_run", pairs, Answer::Send)
        .await;
    let What::Allow { title, detail, .. } = card else {
        panic!("{card:?}");
    };
    assert_eq!(
        title,
        format!("Send 2 Fuzzer requests to http://{}?", fixture.shop)
    );
    let detail = format!("{detail:?}");
    assert!(detail.contains("carts + 7, bills + 8"), "{detail}");
    assert!(
        detail.contains("The list of position 1 ends first, after 2 payloads."),
        "{detail}"
    );
    let told = told.unwrap();
    assert!(told.contains("carts + 7 → 404"), "{told}");
    let rows = fixture.get("/api/transactions").await.to_string();
    assert!(
        rows.contains("\"/carts/7\"") && rows.contains("\"/bills/8\""),
        "{rows}"
    );

    // The draft has an empty last payload too: Start sends as many again.
    let one = json!({ "request": 1, "positions": ["/§1002§"], "payloads": ["7", ""] });
    let two = json!({
        "request": 1, "positions": ["/§orders§", "/§1002§"],
        "payload_lists": [["carts", "bills"], ["7", ""]],
    });
    let lists = format!("carts\nbills\n{}\n7\n\n", sniper::fuzzer::NEXT_LIST);
    for (run, draft) in [(one, "7\n\n"), (two, &*lists)] {
        fixture
            .save_as_the_window(|workspace| workspace["fuzzer"]["request_text"] = json!(""))
            .await;
        let (_, told) = fixture.asked(&tools, "fuzzer_run", run, Answer::Send).await;
        assert!(told.unwrap().contains("completed, 2 of 2"));
        assert_eq!(fuzzer().await["payloads_text"], draft);
    }

    let hidden = format!("session=§{HIDDEN} 1]§");
    // With a part of the path: the port in `Host` can have any four digits.
    let none = "/orders/§1003§";
    for (position, why) in [(none, "has no"), (&*hidden, "hidden value")] {
        let error = tools
            .call("fuzzer_run", run(position, &["1"]))
            .await
            .unwrap_err();
        assert!(error.contains(why), "{error}");
    }
    fixture.state.agents.set_mode(fixture.session, Mode::Never);
    let sent = fixture.seen.lock().unwrap().len();
    let hidden = format!("sid={HIDDEN} 1]");
    let lists = json!({ "request": 1, "positions": ["/§1002§"], "payload_lists": [[hidden]] });
    for run in [run("/§1002§", &["1", &hidden]), lists] {
        let told = tools.call("fuzzer_run", run).await.unwrap_err();
        assert!(told.contains("would go out as this text"), "{told}");
    }
    assert_eq!(fixture.seen.lock().unwrap().len(), sent);
}

// A search shows three places of a request with a few words around each, and the
// code of a page had to be read part by part to see the rest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_place_in_the_code_of_a_page_is_shown_with_what_is_around_it() {
    let fixture = Fixture::start().await;
    let begins = format!("// 주석\nvar k={{\"access_token\":\"{TOKEN}\"}};\n");
    let part = |n| format!("/* {n} */{}el.innerHTML=e.data;\n", "x=1;".repeat(120));
    let code: String = [begins].into_iter().chain((1..=60).map(part)).collect();
    let js = [("content-type", "text/javascript")];
    fixture.answer(200, &js, &code).await;
    let (tools, _messages) = fixture.agent();
    let search = |arguments: Value| {
        let tools = tools.clone();
        async move { tools.call("history_search", arguments).await }
    };

    let listed = json!({ "contains": "innerhtml", "mime": "javascript" });
    let listed = search(listed).await.unwrap();
    assert!(
        listed.contains("60 places in its bodies: `request`: 1 gives all."),
        "{listed}"
    );
    assert!(!listed.contains("/* 1 */"), "{listed}");
    let wide = json!({ "contains": "innerhtml", "around": 9_000 });
    let wide = search(wide).await.unwrap();
    // 400 before it, of the 480 that part the two.
    assert!(wide.contains(&"x=1;".repeat(99)), "{wide}");
    assert!(!wide.contains("/* 1 */"), "{wide}");

    let (mut from, mut places, mut parts) = (1, Vec::new(), 0);
    loop {
        let asked = json!({ "contains": "innerhtml", "request": 1, "around": 300, "from": from });
        let text = search(asked).await.unwrap();
        assert_hidden("a part", &text);
        parts += 1;
        for line in text.lines().filter(|line| line.contains("response body, ")) {
            let (number, rest) = line.split_once(". response body, ").unwrap();
            assert_eq!(number.parse::<usize>().unwrap(), places.len() + 1);
            places.push(rest.split_once(": ").unwrap().0.parse::<usize>().unwrap());
        }
        assert!(text.contains("Places in #1: 60."), "{text}");
        let Some((_, next)) = text.split_once("`from`: ") else {
            break;
        };
        from = next.split_once(' ').unwrap().0.parse().unwrap();
        assert_eq!(from, places.len() + 1);
    }
    assert!(parts > 1 && places.len() == 60, "{parts}: {places:?}");
    for (number, place) in [(1, places[0]), (60, places[59])] {
        let read = json!({ "request": 1, "response_body_from": place });
        let read = tools.call("request_read", read).await.unwrap();
        let shown = read.split_once("\n\n").unwrap().1;
        assert!(shown.starts_with("innerHTML=e.data;"), "{number}: {read}");
    }

    let none = json!({ "contains": TOKEN, "request": 1 });
    assert_eq!(search(none).await.unwrap(), "No body of #1 has it.\n");
    fixture
        .answer(200, &[("content-type", "image/png")], picture(40))
        .await;
    let binary = json!({ "contains": "PNG", "request": 2 });
    let binary = search(binary).await.unwrap();
    assert!(binary.contains("The response body is binary"), "{binary}");
    let error = search(json!({ "request": 1 })).await.unwrap_err();
    assert!(error.contains("`contains`"), "{error}");
}

/// One in the head made a body of the headers below it, and no name tells there
/// that a short cookie signs in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_end_in_the_head_shows_no_header_below_it() {
    let fixture = Fixture::start().await;
    let short = "9f8e7d6c5b";
    let headers = json!([
        { "name": "Host", "value": fixture.shop },
        { "name": "Accept", "value": "*/*" },
        { "name": "Cookie", "value": format!("s={short}") },
        { "name": "X-Api-Key", "value": "5521ab" },
    ]);
    fixture.capture_with("/orders/1", headers).await;
    let (tools, _messages) = fixture.agent();
    for change in [
        json!({ "headers": { "Accept": "x\n" } }),
        json!({ "headers": { "Host": format!("{}\r\n", fixture.shop) } }),
        json!({ "headers": { "Accept": ["q", "q\n\n"] } }),
        json!({ "headers": { "X\n\nY": "1" } }),
        json!({ "headers": { "X-New": "1\r" } }),
        json!({ "method": "GET /a HTTP/1.1\n\nX" }),
        json!({ "url": "/a HTTP/1.1\n\nX" }),
    ] {
        let mut open = json!({ "from": 1 });
        open.as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        let told = tools.call("replay_open", open.clone()).await;
        let refused = told.expect_err("a line end in the head");
        assert!(refused.contains("line end"), "{change}: {refused}");
        let step = open.as_object_mut().unwrap();
        step.insert("request".to_string(), json!(1));
        step.remove("from");
        let save = json!({ "name": "Order", "steps": [step] });
        let told = tools.call("sequence_save", save).await;
        assert!(told.unwrap_err().contains("line end"), "{change}");
    }
    // One at the end is no part of what was meant.
    let open = json!({ "from": 1, "method": "PUT\n", "url": "/orders/2\n" });
    let told = tools.call("replay_open", open).await.unwrap();
    assert!(told.contains("PUT /orders/2 HTTP/1.1"), "{told}");
    assert!(!told.contains(short) && !told.contains("5521ab"), "{told}");
}

// An answer that tells a right guess from a wrong one gives a hidden value away
// letter by letter, whatever is left out of the answer itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guess_at_a_hidden_value_is_answered_as_a_wrong_one() {
    let fixture = Fixture::start().await;
    fixture.capture("/login").await;
    let path = format!("/orders/1002?access_token={TOKEN}");
    fixture.capture(&path).await;
    let socket: sniper::model::WebSocketSessionRecord = serde_json::from_value(json!({
        "id": Uuid::new_v4(), "started_at": "2026-12-23T00:00:00Z", "closed_at": null,
        "duration_ms": null, "scheme": "ws", "host": "shop.example.com", "path": path,
        "status": 101, "frames": [], "notes": [],
        "request": { "headers": [], "body_preview": "", "body_encoding": "utf8", "body_size": 0,
            "preview_truncated": false, "content_type": null },
        "response": null,
    }))
    .unwrap();
    fixture.state.session().await.websockets.open(socket).await;
    let (host, port) = fixture.shop.split_once(':').unwrap();
    let text = format!("GET /orders/1 HTTP/1.1\r\nHost: example.com\r\nCookie: session={SESSION}; theme=dark\r\n\r\n");
    let relayed = json!({
        "target_host": host, "target_port": port.parse::<u16>().unwrap(), "tls": false,
        "wait_ms": 50, "messages": [STANDARD.encode(text)],
    });
    let relay = format!("/api/tcp/replay?session_id={}", fixture.session);
    let relayed = fixture.post(&relay, &relayed).await;
    assert!(relayed.status().is_success());

    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let (tools, _messages) = fixture.agent();
    let action = |operation: &str, input: Value| {
        ("action", json!({ "operation": operation, "input": input }))
    };
    // What is asked, and what an answer has that says there is such a text.
    let ways: Vec<(&str, Box<dyn Fn(&str) -> (&'static str, Value)>)> = vec![
        (
            "a position",
            Box::new(|guess| {
                (
                    "fuzzer_run",
                    json!({ "request": 2, "positions": [format!("§{guess}§")], "payloads": ["x"] }),
                )
            }),
        ),
        (
            "contains",
            Box::new(|guess| ("history_search", json!({ "contains": guess }))),
        ),
        (
            "places",
            Box::new(|guess| {
                (
                    "history_search",
                    json!({ "contains": guess, "request": 1, "around": 400 }),
                )
            }),
        ),
        (
            "query",
            Box::new(|guess| ("history_search", json!({ "query": guess }))),
        ),
        (
            "both",
            Box::new(|guess| {
                (
                    "history_search",
                    json!({ "query": guess, "contains": "http" }),
                )
            }),
        ),
        (
            "stop_on",
            Box::new(|guess| {
                (
                    "fuzzer_run",
                    json!({ "request": 1, "positions": ["GET /§login§"], "payloads": ["login"], "stop_on": guess }),
                )
            }),
        ),
        (
            "a selection",
            Box::new(|guess| action("capture.http.select", json!({ "query": guess }))),
        ),
        (
            "connections",
            Box::new(|guess| action("capture.websocket.list", json!({ "query": guess }))),
        ),
        (
            "relayed text",
            Box::new(|guess| action("tcp.list", json!({ "contains": guess }))),
        ),
        (
            "a relayed pattern",
            Box::new(|guess| {
                action(
                    "tcp.list",
                    json!({ "contains": format!("{guess}."), "kind": "regex" }),
                )
            }),
        ),
    ];
    // Beginnings of what is hidden, with the last letter right and then wrong:
    // a cookie, one that only the name of its header tells, and tokens by the
    // name before them in a URL and in a body. A value alone, and in capitals.
    let guesses = [
        ("session=4f1c9a", "session=4f1c9b"),
        ("4f1c9a7d", "4f1c9a7e"),
        ("2B8E6", "2B8E7"),
        ("theme=dar", "theme=das"),
        ("access_token=fixture-t", "access_token=fixture-u"),
        ("access_token\":\"fixture-t", "access_token\":\"fixture-u"),
        ("re-token-0123", "re-token-0124"),
    ];
    let mut told = Vec::new();
    for (way, call) in &ways {
        for (right, wrong) in guesses {
            let mut answers = Vec::new();
            for guess in [right, wrong] {
                let (tool, arguments) = call(guess);
                let answer = format!("{:?}", tools.call(tool, arguments).await);
                let quoted = json!(guess).to_string();
                let answer = answer
                    .replace(guess, "")
                    .replace(quoted.trim_matches('"'), "");
                answers.push(match tool {
                    "fuzzer_run" => without_what_changes(&answer),
                    _ => answer,
                });
            }
            if answers[0] != answers[1] {
                told.push(format!("{way}, {right}: {answers:?}"));
            }
        }
    }
    assert!(told.is_empty(), "{}", told.join("\n"));

    // What the agent sees is found as before.
    for (way, asked, found) in [
        ("a position", "access_token=", "completed, 1 of 1"),
        ("contains", "session=", "request-headers"),
        ("contains", "ACCESS_TOKEN\":\"", "#1 GET"),
        ("places", "ACCESS_TOKEN\":\"", "1. response body, 2: "),
        ("query", "orders/1002?access_token=", "#2 GET"),
        ("both", "GET", "#2 GET"),
        ("stop_on", "access_token", "(stopped here)"),
        ("a selection", "?access_token=", "\"count\":"),
        ("connections", "?access_token=", "shop.example.com"),
        ("relayed text", "; theme=", &fixture.shop),
        ("a relayed pattern", "Cookie: s.*; theme", &fixture.shop),
    ] {
        let (_, call) = ways.iter().find(|(name, _)| *name == way).unwrap();
        let (tool, arguments) = call(asked);
        let answer = tools.call(tool, arguments).await.unwrap();
        assert!(answer.contains(found), "{way}, {asked}: {answer}");
        assert!(!answer.contains("\"count\":0"), "{way}, {asked}: {answer}");
        assert_hidden(way, &answer);
    }
}

/// The agent can write the mark of a cut too. Beside one a part of a value is
/// hidden, and the line with the right next letter was the one that was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_letter_beside_a_cut_tells_nothing_of_a_hidden_value() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders/1002").await;
    let (tools, _messages) = fixture.agent();
    let (first, last) = (&SESSION[..8], &SESSION[24..]);
    let ways: [fn(&str, &str, char) -> String; 6] = [
        |first, _, guess| format!("{first}{guess}…"),
        |first, _, guess| format!("…{first}{guess}…"),
        |first, _, guess| format!("…{}{guess}…", &first[1..]),
        |first, _, guess| format!("a {first}{guess} b…"),
        |_, last, guess| format!("…{guess}{last}"),
        |_, last, guess| format!("…{guess}{last}…"),
    ];
    for (way, write) in ways.iter().enumerate() {
        let guesses: Vec<_> = "0123456789abcdef"
            .chars()
            .map(|guess| write(first, last, guess))
            .collect();
        let lines: String = guesses.iter().map(|guess| format!("| {guess}\n")).collect();
        let help = json!({ "operation": lines });
        let mut answers = vec![tools.call("action_help", help).await.unwrap_err()];
        let open = json!({ "from": 1, "body": lines });
        answers.push(tools.call("replay_open", open).await.unwrap());
        let file = json!({ "name": format!("{way}.txt"), "text": lines });
        tools.call("file_write", file).await.unwrap();
        let read = json!({ "file": format!("{way}.txt") });
        answers.push(tools.call("file_read", read).await.unwrap());
        for answer in answers {
            let shown: Vec<_> = answer.lines().filter(|line| line.contains("| ")).collect();
            assert_eq!(shown.len(), guesses.len(), "{answer}");
            let as_written = shown
                .iter()
                .zip(&guesses)
                .filter(|(line, it)| line.contains(*it));
            let as_written = as_written.count();
            assert!(
                [0, guesses.len()].contains(&as_written),
                "way {way}: {answer}"
            );
        }
    }
}

/// A short value is hidden by the name before it, and the agent can write that
/// name too: a guess that had the number of the real one told a PIN at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guess_at_a_short_value_has_no_number_that_tells() {
    let fixture = Fixture::start().await;
    let pin = |value: &str| {
        json!([{ "name": "Host", "value": fixture.shop },
            { "name": "Cookie", "value": format!("pin={value}") },
            { "name": "X-Api-Key", "value": value }])
    };
    // The one the person signed in with, and an answer that has it too.
    fixture
        .capture_with("/login?user=bob&password=7315", pin("7315"))
        .await;
    let json = [("content-type", "application/json")];
    for value in ["7315", "7315", "7316"] {
        let body = json!({ "user": "bob", "password": value }).to_string();
        fixture.answer(200, &json, body).await;
    }
    let (tools, _messages) = fixture.agent();
    let read = |of: Value| tools.call("request_read", of);
    let numbers = |text: &str| -> Vec<String> {
        let parts = text.split(HIDDEN).skip(1);
        parts
            .map(|part| part.split(']').next().unwrap().trim().to_string())
            .collect()
    };
    let mut answers = vec![read(json!({ "request": 1 })).await.unwrap()];
    let real = numbers(&answers[0]);
    let lines = "password=7314\npassword=7315\npassword=7315\npin=7315";
    let help = json!({ "operation": lines });
    answers.push(tools.call("action_help", help).await.unwrap_err());
    let file = json!({ "name": "a.txt", "text": format!("{lines}\nCookie: pin=7315") });
    tools.call("file_write", file).await.unwrap();
    answers.push(
        tools
            .call("file_read", json!({ "file": "a.txt" }))
            .await
            .unwrap(),
    );
    // One of the two tabs has the right guess in each of its fields.
    for (tab, guess) in [(1, "7315"), (2, "7316")] {
        let url = format!("/login?user=bob&password={guess}");
        let headers = json!({ "Cookie": format!("pin={guess}"), "X-Api-Key": guess });
        let open = json!({ "from": 1, "url": url, "headers": headers, "body": lines });
        answers.push(tools.call("replay_open", open).await.unwrap());
        answers.push(read(json!({ "tab": tab })).await.unwrap());
    }
    let all: Vec<_> = answers.iter().flat_map(|answer| numbers(answer)).collect();
    let each: std::collections::HashSet<_> = all.iter().collect();
    assert!(real.len() == 4 && all.len() > 20, "{answers:?}");
    assert_eq!(all.len(), each.len(), "{answers:?}");

    // What a number stands for goes where such a value stands, and nothing says
    // whether it was the one that stood there.
    let [password, cookie, key] = [0, 1, 2].map(|at| format!("{HIDDEN} {}]", real[at]));
    let mut told = Vec::new();
    for tab in [1, 2] {
        for change in [
            json!({ "url": format!("/login?user=eve&password={password}") }),
            json!({ "headers": { "Cookie": format!("pin={cookie}; a=b") } }),
            json!({ "headers": { "X-Api-Key": key } }),
        ] {
            let mut change = change;
            change["tab"] = json!(tab);
            let changed = tools.call("replay_open", change).await.unwrap();
            told.push(without_what_changes(&changed));
        }
        let text = fixture.tab(tab).await["request_text"].clone();
        let text = text.as_str().unwrap();
        for there in [
            "?user=eve&password=7315 ",
            "pin=7315; a=b\n",
            "X-Api-Key: 7315\n",
        ] {
            assert!(text.contains(there), "{tab}: {text}");
        }
    }
    assert_eq!(told[..3], told[3..]);

    // A site can send a guess back.
    let mut compared = Vec::new();
    for with in [3, 4] {
        let compare = json!({ "request": 2, "compared_to": with });
        let answer = read(compare).await.unwrap();
        compared.push(answer.replace(&format!("#{with}"), "#"));
    }
    assert_eq!(compared[0], compared[1]);
    assert!(compared[0].contains("are not compared"), "{compared:?}");
}

/// An answer without the ids, the numbers and the times of what was sent for it.
fn without_what_changes(answer: &str) -> String {
    let words = answer
        .split_whitespace()
        .filter(|word| !word.contains(|letter: char| letter.is_ascii_digit()));
    words.collect::<Vec<_>>().join(" ")
}

// It holds 200 results at a time: the one that matters is not to be on page two.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_reads_a_long_attack_from_its_odd_results_on() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders/1002").await;
    let (tools, _messages) = fixture.agent();
    let mut payloads: Vec<String> = (1..=230).map(|number| number.to_string()).collect();
    // No such route in the shop.
    payloads[220] = "7/x".into();
    let run = json!({
        "request": 1, "positions": ["/orders/§1002§"], "payloads": payloads,
        "url_encode": false,
    });
    let (_, told) = fixture.asked(&tools, "fuzzer_run", run, Answer::Send).await;
    let mut told = told.unwrap();
    let attack = told.split(&[' ', ':']).nth(1).unwrap().to_string();
    while told.contains(": running") {
        told = tools
            .call("fuzzer_run", json!({ "attack": attack }))
            .await
            .unwrap();
    }
    let lines: Vec<_> = told.lines().collect();
    assert!(
        lines[0]
            .ends_with("230 of 230 requests sent, those that answered unlike the others first."),
        "{}",
        lines[0]
    );
    assert!(lines[1].contains(" 7/x → 404 "), "{}", lines[1]);
    assert!(lines[1].contains(" odd "), "{}", lines[1]);
    // On a busy machine some of the others take long enough to be odd too.
    let usual: Vec<usize> = lines[2..]
        .iter()
        .filter(|line| line.contains(" → 200 ") && !line.contains(" odd "))
        .map(|line| line[1..].split(' ').next().unwrap().parse().unwrap())
        .collect();
    assert!(usual.len() > 100 && usual.is_sorted(), "{told}");

    let rest = tools
        .call("fuzzer_run", json!({ "attack": attack, "from": 200 }))
        .await
        .unwrap();
    assert_eq!(rest.matches(" → 200 ").count(), 30, "{rest}");
}

// One that is offered and always refused sends the agent round in circles.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_operation_the_agent_is_offered_is_one_it_may_ask_for() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders/1002").await;
    let (tools, _messages) = fixture.agent();
    tools
        .call("replay_open", json!({ "from": 1 }))
        .await
        .unwrap();
    // It stops what is known to be a change, and asks nobody.
    fixture.state.agents.set_mode(fixture.session, Mode::Look);
    let manifest = std::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
        .args(["--api", &fixture.api, "manifest"])
        .output()
        .unwrap();
    let manifest: Value = serde_json::from_slice(&manifest.stdout).unwrap();
    let described = tools.request("tools/list", json!({})).await;
    let offered = operations(&described);
    let (mut tried, mut refused) = (0, Vec::new());
    for spec in manifest["operations"].as_array().unwrap() {
        let operation = spec["operation"].as_str().unwrap();
        if !offered.iter().any(|it| it == operation) || spec["side_effect"] == "read" {
            continue;
        }
        for example in spec["examples"].as_array().unwrap() {
            tried += 1;
            let mut input = example.clone();
            input.as_object_mut().unwrap().remove("session_id");
            let call = json!({ "operation": operation, "input": input });
            let answer = format!("{:?}", tools.call("action", call).await);
            if ["cannot do this", "changes only the session"]
                .iter()
                .any(|no| answer.contains(no))
            {
                refused.push(format!("{operation} {input}"));
            }
        }
    }
    assert_eq!(refused, Vec::<String>::new());
    assert!(tried > 40, "{tried}");
}

// The tabs came with the bodies of their responses, and were cut in the middle.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tabs_and_the_sessions_are_read_as_a_list() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders/1?full=1").await;
    let rows = fixture.get("/api/transactions").await;
    let id = rows[0]["id"].as_str().unwrap();
    let record = fixture.get(&format!("/api/transactions/{id}")).await;
    let body = record["response"]["body_preview"].as_str().unwrap();
    assert_eq!(body, "order 1");
    fixture
        .save_as_the_window(|workspace| {
            let request = "GET /orders/1?full=1 HTTP/1.1\nHost: example.com";
            let mut tabs: Vec<_> = (1..=103)
                .map(|number| {
                    json!({
                        "id": format!("t{number}"), "type": "http", "sequence": number,
                        "request_text": request, "target_scheme": "https",
                        "target_host": "example.com", "target_port": "443",
                    })
                })
                .collect();
            tabs[0]["response_record"] = record.clone();
            tabs[0]["custom_label"] = json!("An order");
            tabs[0]["group"] = json!("orders");
            tabs[0]["opened_by"] = json!("Claude");
            tabs[0]["changed_by"] = json!("Codex");
            tabs[0]["pinned"] = json!(true);
            tabs[1]["target_port"] = json!("8443");
            tabs[2] = json!({
                "id": Uuid::new_v4(), "type": "websocket", "sequence": 3, "ws_scheme": "wss",
                "ws_host": "example.com", "ws_port": 443, "ws_path": "/feed",
            });
            workspace["replay"]["tabs"] = json!(tabs);
            workspace["replay"]["tab_sequence"] = json!(103);
            workspace["replay"]["active_tab_id"] = json!("t103");
        })
        .await;
    let (tools, _messages) = fixture.agent();
    let list = |operation: &str, input: Value| {
        let call = json!({ "operation": operation, "input": input });
        let tools = tools.clone();
        async move { tools.call("action", call).await }
    };
    let tabs = list("replay.list", json!({})).await.unwrap();
    let lines: Vec<_> = tabs.lines().collect();
    assert_eq!(
        lines[0],
        "103 GET https://example.com/orders/1?full=1, not sent"
    );
    assert_eq!(lines.len(), 101, "{tabs}");
    assert_eq!(lines[100], "100 of 103. `from`: 100 reads on.");
    let rest = list("replay.list", json!({ "from": 100 })).await.unwrap();
    let rest: Vec<_> = rest.lines().collect();
    assert_eq!(
        rest,
        [
            "3 WS wss://example.com/feed",
            "2 GET https://example.com:8443/orders/1?full=1, not sent",
            "1 “An order” [orders] GET https://example.com/orders/1?full=1 → 200, \
             opened by Claude, changed by Codex, pinned",
        ]
    );
    let past = list("replay.list", json!({ "from": 103 })).await.unwrap();
    assert_eq!(past, "There are 103.");

    for (name, group) in [("Shop", json!("acme")), ("Older", Value::Null)] {
        let session = json!({ "name": name, "group": group, "activate": false });
        assert!(fixture
            .post("/api/sessions", &session)
            .await
            .status()
            .is_success());
    }
    let sessions = list("session.list", json!({})).await.unwrap();
    let lines: Vec<_> = sessions.lines().collect();
    assert_eq!(lines.len(), 3, "{sessions}");
    // What captured last is first, then what was made last.
    assert!(lines[0].contains(": this session, active, 1 request, last captured 20"));
    assert!(
        lines[0].ends_with(&format!("id {}", fixture.session)),
        "{sessions}"
    );
    assert!(lines[1].starts_with("“Older”: not receiving, 0 requests, made 20"));
    assert!(lines[2].starts_with("“Shop” [acme]: not receiving, 0 requests, made 20"));
    for left_out in ["storage_path", "overview", "{"] {
        assert!(!sessions.contains(left_out), "{sessions}");
    }

    let help = json!({ "operation": "replay.list" });
    let help = tools.call("action_help", help).await.unwrap();
    assert!(help.contains("- from: "), "{help}");
    let wrong = list("replay.list", json!({ "from": "t3" })).await;
    assert!(wrong.unwrap_err().contains("`from` is a number"));
}

// What an example has can be in a header of the session, as an id of a trace is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_in_the_help_of_an_operation_is_hidden() {
    let fixture = Fixture::start().await;
    let cookie = ["0", "1", "2"].map(|digit| {
        let part = digit.repeat(4);
        format!("id{digit}={part}{part}-{part}-{part}-{part}-{part}{part}{part}")
    });
    let headers = json!([
        { "name": "Host", "value": fixture.shop },
        { "name": "Cookie", "value": cookie.join("; ") },
    ]);
    fixture.capture_with("/orders", headers).await;
    let (tools, _messages) = fixture.agent();
    let described = tools.request("tools/list", json!({})).await;
    let mut read = 0;
    for operation in operations(&described) {
        let help = json!({ "operation": operation });
        let help = tools.call("action_help", help).await.unwrap();
        assert!(!help.contains(HIDDEN), "{operation}: {help}");
        read += 1;
    }
    assert!(read > 100, "{read}");
}

// The agent could turn the sharing of sign-ins on, and not see that it is on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_list_of_browsers_says_whether_they_share_sign_ins() {
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    let operation = json!({ "operation": "capture.browser.list" });
    let help = tools.call("action_help", operation.clone()).await.unwrap();
    assert!(help.contains("`share_sign_ins`"), "{help}");
    for shared in [false, true] {
        let switch = json!({ "enabled": shared });
        let set = fixture.post("/api/browser/share-sign-ins", &switch).await;
        assert!(set.status().is_success());
        let list = tools.call("action", operation.clone()).await.unwrap();
        let list: Value = serde_json::from_str(&list).unwrap();
        assert_eq!(list["share_sign_ins"], shared, "{list}");
        assert!(list["browsers"][0]["browser"].is_string(), "{list}");
    }
}

// `sniper-cli` says no more than the status of some answers, and what it told
// the agent was that the outcome is unknown.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_person_skips_is_told_as_skipped() {
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    for (operation, input) in [
        (
            "session.rename",
            json!({ "id": fixture.session, "name": "Other" }),
        ),
        ("capture.http.retention.set", json!({ "off": true })),
        (
            "capture.browser.set_share_sign_ins",
            json!({ "enabled": true }),
        ),
    ] {
        let call = json!({ "operation": operation, "input": input });
        let (_, told) = fixture.asked(&tools, "action", call, Answer::Skip).await;
        let told = format!("{told:?}");
        assert!(told.contains("skipped"), "{operation}: {told}");
        assert!(!told.contains("unknown"), "{operation}: {told}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_operation_shows_what_signs_in() {
    let fixture = Fixture::start().await;
    fixture.capture("/orders/1002").await;
    fixture.capture("/me").await;
    // One that nothing captured has: only the place says what it is.
    let typed = "typed-by-the-person-0123456789";
    let (tools, _messages) = fixture.agent();
    tools
        .call("replay_open", json!({ "from": 1 }))
        .await
        .unwrap();
    fixture
        .save_as_the_window(|workspace| {
            let tab = &mut workspace["replay"]["tabs"][0];
            let text = tab["request_text"]
                .as_str()
                .unwrap()
                .replace(SESSION, typed);
            tab["request_text"] = json!(text);
        })
        .await;
    let rule = json!([{
        "id": Uuid::new_v4(), "enabled": true, "description": "Sign in", "scope": "request",
        "target": "header_value", "search": "old", "replace": SESSION, "regex": false,
        "case_sensitive": true,
    }]);
    let rules = json!({ "session_id": fixture.session, "rules": rule });
    let saved = fixture.post("/api/match-replace", &rules).await;
    assert!(
        saved.status().is_success(),
        "{}",
        saved.text().await.unwrap()
    );

    let mut read = Vec::new();
    let described = tools.request("tools/list", json!({})).await;
    for operation in operations(&described) {
        let reads = [".list", ".get", ".status", ".runs", ".pending"];
        if !reads.iter().any(|end| operation.ends_with(end)) || operation.contains("library") {
            continue;
        }
        let answer = tools
            .call("action", json!({ "operation": operation, "input": {} }))
            .await;
        assert_hidden(&operation, &format!("{answer:?}"));
        assert!(
            !format!("{answer:?}").contains(typed),
            "{operation}: {answer:?}"
        );
        if answer.is_ok() {
            read.push(operation);
        }
    }
    for operation in [
        "session.list",
        "scope.get",
        "replay.list",
        "capture.intercept.list",
        "capture.auto_replace.list",
        "capture.proxy.get",
        "sequence.list",
        "fuzzer.list",
        "tcp.status",
        "templates.list",
    ] {
        assert!(
            read.iter().any(|name| name == operation),
            "{operation}: {read:?}"
        );
    }

    // Places that no header of History is in: a callback, and relayed data.
    let raw = format!(
        "GET http://{}/hook HTTP/1.1\r\nAuthorization: Bearer {{}}\r\nX-Order: a:b\r\n\r\nCookie: s={{}}",
        fixture.shop
    );
    let raw = |value: &str| raw.replace("{}", value);
    let callback = sniper::oast::OastCallback {
        id: Uuid::new_v4(),
        received_at: chrono::Utc::now(),
        protocol: "http".into(),
        remote_addr: "192.0.2.1".into(),
        raw_data: raw("callback-secret-0123456789"),
        correlation_id: "example".into(),
        delivered_once: false,
        listing: None,
    };
    let session = fixture.state.session().await;
    let callback_id = callback.id;
    session.oast.push(callback).await;
    let (host, port) = fixture.shop.split_once(':').unwrap();
    let sent = fixture
        .post(
            &format!("/api/tcp/replay?session_id={}", fixture.session),
            &json!({
                "target_host": host, "target_port": port.parse::<u16>().unwrap(), "tls": false,
                "wait_ms": 50, "messages": [STANDARD.encode(raw("relayed-secret-0123456789"))],
            }),
        )
        .await;
    let sent: Value = sent.json().await.unwrap();
    for (operation, id) in [
        ("capture.oast.get", json!(callback_id)),
        ("tcp.get", sent["id"].clone()),
    ] {
        let input = json!({ "operation": operation, "input": { "id": id } });
        let answer = tools.call("action", input).await.unwrap();
        assert!(!answer.contains("-secret-"), "{operation}: {answer}");
        for kept in ["GET http://", "/hook HTTP/1.1", "X-Order: a:b", HIDDEN] {
            assert!(answer.contains(kept), "{operation}: {kept}: {answer}");
        }
    }

    // The rule goes back with its value, which the agent never had.
    let shown = tools
        .call(
            "action",
            json!({ "operation": "capture.auto_replace.list" }),
        )
        .await
        .unwrap();
    assert!(shown.contains(HIDDEN), "{shown}");
    let content = shown.replace("\"enabled\":true", "\"enabled\":false");
    let set = json!({ "operation": "capture.auto_replace.set", "content": content });
    let (_, told) = fixture.asked(&tools, "action", set, Answer::Send).await;
    assert_hidden("the rules", &told.unwrap());
    let now = fixture.state.session().await.match_replace.snapshot().await;
    assert_eq!((now[0].enabled, &*now[0].replace), (false, SESSION));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_browser_is_read_freely_and_used_once_the_person_lets_it() {
    let fixture = Fixture::start().await;
    fixture.capture("/me").await;
    let (tools, _messages) = fixture.agent();
    // Nothing is opened to read it, whatever this machine has installed.
    let error = tools.call("browser_read", json!({})).await.unwrap_err();
    assert!(!error.is_empty());

    let mut page = devtools::Browser::sign_in("https://shop.example.com/");
    page.nodes.push(json!({
        "nodeId": "30", "backendDOMNodeId": 30, "childIds": [],
        "role": { "value": "button" }, "name": { "value": format!("Copy {SESSION}") },
    }));
    // One that no header has, but whose name tells.
    page.nodes.push(json!({
        "nodeId": "31", "childIds": [],
        "role": { "value": "StaticText" }, "name": { "value": "api_key=k3y-4711-ab" },
    }));
    // One that is cut in the name.
    let long: String = (1..=75_u32)
        .map(|at| format!("{:08x}", at.wrapping_mul(2_654_435_761)))
        .collect();
    page.nodes.push(json!({
        "nodeId": "32", "backendDOMNodeId": 32, "childIds": [],
        "role": { "value": "button" }, "name": { "value": format!("Copy {long}") },
    }));
    let headers = json!([
        { "name": "Host", "value": fixture.shop },
        { "name": "Cookie", "value": format!("long={long}") },
    ]);
    fixture.capture_with("/me", headers).await;
    page.nodes[0]["childIds"] = json!(["21", "7", "30", "31", "32"]);
    let browser = devtools::Devtools::start(page).await;
    let proxy = fixture.state.get_active_proxy_addr().await;
    browser.runs_in(&fixture.dir, &proxy.to_string());
    let ui = &fixture.state.ui_settings;
    let chrome = Some("chrome".to_string());
    ui.set_browser_preferred(chrome).await.unwrap();

    let text = tools.call("browser_read", json!({})).await.unwrap();
    assert!(text.contains("https://shop.example.com/\n"), "{text}");
    assert!(text.contains("button \"Sign in\" @21"), "{text}");
    assert!(text.contains(&format!("button \"Copy {HIDDEN}")), "{text}");
    assert_hidden("browser_read", &text);
    assert!(text.contains("api_key=[hidden by Sniper"), "{text}");
    assert!(!text.contains(&browser.port.to_string()), "{text}");
    assert_eq!(
        fixture.last_step().text,
        "Read the page of https://shop.example.com"
    );

    // The name of the button is the page's, not the agent's.
    let click = json!({ "steps": [{ "do": "click", "target": "@21" }] });
    let (card, answer) = fixture
        .asked(&tools, "browser_do", click.clone(), Answer::Skip)
        .await;
    let What::Allow { title, .. } = card else {
        panic!("{card:?}")
    };
    assert_eq!(title, "Click “Sign in” on shop.example.com?");
    assert!(!answer.unwrap_err().is_empty());
    assert!(browser.asked("Input.dispatchMouseEvent").is_empty());
    let (_, answer) = fixture
        .asked(&tools, "browser_do", click.clone(), Answer::Send)
        .await;
    let answer = answer.unwrap();
    assert!(answer.contains("button \"Sign in\" @21"), "{answer}");
    assert_eq!(browser.asked("Input.dispatchMouseEvent").len(), 3);
    assert_eq!(
        fixture.last_step().text,
        "Clicked “Sign in” on shop.example.com"
    );

    // The next program is told the lines of the panel, and the words of a card
    // that was refused.
    for target in ["@30", "@32"] {
        let copy = json!({ "steps": [{ "do": "click", "target": target }] });
        let (card, answer) = fixture
            .asked(&tools, "browser_do", copy, Answer::Send)
            .await;
        let What::Allow { title, .. } = card else {
            panic!("{card:?}")
        };
        assert_eq!(title, "Click the button on shop.example.com?");
        let answer = answer.unwrap();
        assert_hidden("browser_do", &answer);
        assert!(answer.contains("api_key=[hidden by Sniper"), "{answer}");
        assert_eq!(
            fixture.last_step().text,
            "Clicked the button on shop.example.com"
        );
    }

    // What the agent may not do needs no card to be refused.
    let value = "[hidden by Sniper: value 1]";
    for (step, why) in [
        (
            json!({ "do": "type", "target": "@7", "text": value }),
            "does not know",
        ),
        (
            json!({ "do": "click", "target": "@99" }),
            "@99 is not on the page",
        ),
        (json!({ "do": "click", "target": "#pay" }), "Step 1"),
        (json!({ "do": "drag" }), "goto"),
    ] {
        let steps = json!({ "steps": [step] });
        let error = tools.call("browser_do", steps).await.unwrap_err();
        assert!(error.contains(why), "{error}");
    }
    let scope = json!({ "session_id": fixture.session, "scope_patterns": ["shop.example.com"] });
    let set = fixture.post("/api/runtime", &scope).await;
    assert!(set.status().is_success());
    let away = json!({ "steps": [{ "do": "goto", "url": "https://elsewhere.example.com/" }] });
    let error = tools.call("browser_do", away).await.unwrap_err();
    assert!(error.contains("Scope"), "{error}");
    assert!(browser.asked("Page.navigate").is_empty());

    fixture.state.agents.set_mode(fixture.session, Mode::Look);
    let error = tools.call("browser_do", click).await.unwrap_err();
    assert!(error.contains("Look only"), "{error}");
    let text = tools.call("browser_read", json!({})).await.unwrap();
    assert!(text.contains("button \"Sign in\" @21"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_value_stays_at_its_host_in_the_browser_too() {
    let fixture = Fixture::start().await;
    let (theirs, encoded) = (
        "5d2e8/0a1b3c+d6e7f8091a==",
        "5d2e8%2F0a1b3c%2Bd6e7f8091a%3D%3D",
    );
    fixture.save_as_user_b(theirs).await;
    let (tools, _messages) = fixture.agent();
    let elsewhere = "https://elsewhere.example.com";
    let mut page = devtools::Browser::sign_in(&format!("{elsewhere}/?x={encoded}"));
    page.nodes.push(json!({
        "nodeId": "30", "backendDOMNodeId": 30, "childIds": [],
        "role": { "value": "button" }, "name": { "value": format!("Copy {theirs}") },
    }));
    page.nodes[0]["childIds"] = json!(["21", "7", "30"]);
    let browser = devtools::Devtools::start(page).await;
    let proxy = fixture.state.get_active_proxy_addr().await;
    browser.runs_in(&fixture.dir, &proxy.to_string());
    let chrome = Some("chrome".to_string());
    let ui = &fixture.state.ui_settings;
    ui.set_browser_preferred(chrome).await.unwrap();

    // What it reads, and the words of a card, which the next program is told.
    let hidden = |text: &str| {
        assert!(!text.contains(theirs) && !text.contains(encoded), "{text}");
    };
    let text = tools.call("browser_read", json!({})).await.unwrap();
    hidden(&text);
    assert!(text.contains(&format!("{elsewhere}/?x={HIDDEN}")), "{text}");
    assert!(text.contains(&format!("button \"Copy {HIDDEN}")), "{text}");
    let copy = json!({ "steps": [{ "do": "click", "target": "@30" }] });
    let (card, answer) = fixture
        .asked(&tools, "browser_do", copy, Answer::Skip)
        .await;
    let What::Allow { title, .. } = card else {
        panic!("{card:?}")
    };
    assert_eq!(title, "Click the button on elsewhere.example.com?");
    hidden(&answer.unwrap_err());

    // What it knows from elsewhere is refused as in any request.
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let goto = |url: String| json!({ "do": "goto", "url": url });
    let fill = |verb: &str, text: &str| json!({ "do": verb, "target": "@7", "text": text });
    let away = goto(format!("{elsewhere}/?x={encoded}"));
    for steps in [
        json!([away]),
        json!([goto(format!("{elsewhere}/")), away]),
        json!([goto(format!("{elsewhere}/#{theirs}"))]),
        json!([fill("type", theirs)]),
        json!([
            fill("type", "alice"),
            fill("type", &format!("id {encoded}, please"))
        ]),
        json!([fill("select", theirs)]),
    ] {
        let told = tools.call("browser_do", json!({ "steps": steps })).await;
        let told = told.expect_err(&steps.to_string());
        let why = format!("user B was not saved for {elsewhere}");
        assert!(told.contains(&why), "{steps}: {told}");
        hidden(&told);
    }
    for sent in [
        "Page.navigate",
        "Input.insertText",
        "Input.dispatchMouseEvent",
    ] {
        assert!(browser.asked(sent).is_empty(), "{sent}");
    }
    let home = goto(format!("http://{}/me?x={encoded}", fixture.shop));
    let told = tools.call("browser_do", json!({ "steps": [home] })).await;
    hidden(&told.unwrap());
    assert_eq!(browser.asked("Page.navigate").len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rule_that_replaces_is_not_set_without_the_person() {
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    let rule = |search: &str, replace: &str, regex: bool| {
        json!({
            "id": Uuid::new_v4(), "enabled": true, "description": "", "scope": "response",
            "target": "body", "search": search, "replace": replace, "regex": regex,
            "case_sensitive": true,
        })
    };
    let set = |rules: Value| json!({ "operation": "capture.auto_replace.set", "content": rules.to_string() });
    let count = || async {
        fixture
            .state
            .session()
            .await
            .match_replace
            .snapshot()
            .await
            .len()
    };
    // The card says where a rule for one address runs, and the agent sees that
    // it is on: `enabled` is for a version that knows no addresses.
    let mut there = rule("\"beta\":false", "\"beta\":true", false);
    there["host_pattern"] = json!("shop.example.com");
    there["path_pattern"] = json!("/api/me");
    let of_there = set(json!([there]));
    let (card, told) = fixture
        .asked(&tools, "action", of_there.clone(), Answer::Send)
        .await;
    told.unwrap();
    let place = "response body at shop.example.com, path with /api/me: ";
    let What::Allow { detail, .. } = card else {
        panic!("{card:?}");
    };
    assert!(detail.contains(place), "{detail}");
    let list = json!({ "operation": "capture.auto_replace.list" });
    let listed = tools.call("action", list).await.unwrap();
    assert!(listed.contains("\"conditional_enabled\":true"), "{listed}");
    // How a script is written reaches it whole, and no way to see what one made of a
    // hidden value.
    let help = json!({ "operation": "capture.auto_replace.set" });
    let help = tools.call("action_help", help).await.unwrap();
    for part in [
        "request.headers[\"X-Sign\"] = hmacSha256(\"key\"",
        "notes of the row",
    ] {
        assert!(help.contains(part), "{help}");
    }
    for operation in [
        "capture.auto_replace.test",
        "capture.auto_replace.add_script",
    ] {
        let told = tools
            .call("action", json!({ "operation": operation }))
            .await;
        assert!(told.unwrap_err().contains("there is no operation"));
    }
    // Nor can Sniper tell what one will show it, so the card says that.
    let mut signs = rule("", "function onRequest(r) { r.path = '/a'; }", false);
    signs["script"] = json!(true);
    let signs = set(json!([there.clone(), signs]));
    let (card, told) = fixture.asked(&tools, "action", signs, Answer::Skip).await;
    told.unwrap_err();
    let What::Allow { detail, .. } = card else {
        panic!("{card:?}");
    };
    let warns = "A script can show the agent what is hidden from it.\n";
    assert!(detail.starts_with(warns), "{detail}");
    assert!(detail.contains("\n+ function onRequest(r)"), "{detail}");
    let session = fixture.state.session().await;
    let rules = &session.match_replace;
    assert!(rules.snapshot().await[0].replacement_enabled());
    rules.replace_all(Vec::new()).await;
    fixture.state.agents.set_mode(fixture.session, Mode::Never);
    there["enabled"] = json!(false);
    there["conditional_enabled"] = json!(true);
    // A script is one whichever field says that it is on.
    let mut script = rule("", "function onRequest(r) { r.path = '/a'; }", false);
    script["script"] = json!(true);
    let mut marks = script.clone();
    (marks["enabled"], marks["annotation_only_enabled"]) = (json!(false), json!(true));
    for rules in [
        of_there,
        set(json!([there])),
        set(json!([script])),
        set(json!([marks])),
    ] {
        let told = tools.call("action", rules).await.unwrap_err();
        assert!(told.contains("In Never ask no rule may replace"), "{told}");
    }

    // The first leaves the other half of a value, with no name beside it.
    let patterns = [
        ("session=.{16}", "", true),
        ("session=(.{16})", "note $1 session=$1", true),
        ("price: .", "$$1", true),
        // Plain text takes the name away or breaks a value up just as well.
        ("session=", "note ", false),
        ("0", "0-", false),
    ];
    // Every card is one of its own, in each mode that has one.
    for mode in [Mode::Ask, Mode::Scope, Mode::Any] {
        fixture.state.agents.set_mode(fixture.session, mode);
        for answer in [Answer::SendAndStopAsking, Answer::Skip] {
            let (search, replace, regex) = patterns[0];
            let rules = set(json!([rule(search, replace, regex)]));
            let (_, told) = fixture.asked(&tools, "action", rules, answer).await;
            assert_eq!(told.is_ok(), count().await == 1, "{mode:?}");
            fixture
                .state
                .session()
                .await
                .match_replace
                .replace_all(Vec::new())
                .await;
        }
    }

    fixture.state.agents.set_mode(fixture.session, Mode::Never);
    for (search, replace, regex) in patterns {
        let rules = set(json!([rule(search, replace, regex)]));
        let told = tools.call("action", rules).await.expect_err(replace);
        let why = "In Never ask no rule may replace anything: ask the person to make the rule.";
        assert!(told.contains(why), "{replace}: {told}");
        assert_eq!(count().await, 0, "{replace}");
    }
    let mut noted = rule("price: .", "", true);
    noted["annotation_only_enabled"] = json!(true);
    noted["annotation_note"] = json!("A price");
    let mut off = rule("price", "cost", false);
    off["enabled"] = json!(false);
    for rules in [json!([noted]), json!([off])] {
        tools
            .call("action", set(rules.clone()))
            .await
            .expect(&rules.to_string());
    }

    // One of the person's stays when the agent sets another beside it, and it
    // can be turned off, but not on.
    let mut theirs = rule(patterns[0].0, patterns[0].1, true);
    let person = json!({ "session_id": fixture.session, "rules": [theirs] });
    let done = fixture.post("/api/match-replace", &person).await;
    assert!(done.status().is_success());
    tools
        .call("action", set(json!([theirs, noted])))
        .await
        .unwrap();
    assert_eq!(count().await, 2);
    theirs["enabled"] = json!(false);
    tools.call("action", set(json!([theirs]))).await.unwrap();
    theirs["enabled"] = json!(true);
    let told = tools
        .call("action", set(json!([theirs])))
        .await
        .unwrap_err();
    assert!(told.contains("In Never ask no rule may replace"), "{told}");
}

// Every connection to the host goes to another server from then on, so it has a
// card of its own each time, in each mode that has one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connect_elsewhere_is_shown_to_the_person_each_time() {
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    let runtime = fixture.state.session().await.runtime.clone();
    let set = |entries: &[&str]| {
        json!({
            "operation": "capture.connect_elsewhere.set", "input": { "entries": entries },
        })
    };
    let (shop, api) = (
        "shop.example.com=192.0.2.10:8443",
        "*.example.com=192.0.2.20",
    );
    for mode in [Mode::Ask, Mode::Scope, Mode::Any] {
        fixture.state.agents.set_mode(fixture.session, mode);
        let answer = Answer::SendAndStopAsking;
        let (card, told) = fixture.asked(&tools, "action", set(&[shop]), answer).await;
        told.unwrap();
        let What::Allow { detail, .. } = card else {
            panic!("{card:?}");
        };
        assert_eq!(
            detail.trim_end(),
            "+ Connect elsewhere: shop.example.com → 192.0.2.10:8443",
            "{mode:?}"
        );
        // One above another takes its hosts, so the card has all of them.
        let above = set(&[api, shop]);
        let (card, told) = fixture.asked(&tools, "action", above, Answer::Skip).await;
        told.unwrap_err();
        let What::Allow { detail, .. } = card else {
            panic!("{card:?}");
        };
        let lines: Vec<_> = detail.lines().collect();
        assert_eq!(lines.len(), 2, "{detail}");
        assert!(lines[0].starts_with("+ Connect elsewhere: *.example.com → 192.0.2.20"));
        assert!(lines[1].trim_start().starts_with("Connect elsewhere: shop"));
        assert_eq!(runtime.snapshot().await.connect_elsewhere.len(), 1);

        let read = json!({ "operation": "capture.connect_elsewhere.get" });
        let read = tools.call("action", read).await.unwrap();
        assert!(read.contains("192.0.2.10:8443"), "{read}");
        let clear =
            json!({ "operation": "capture.connect_elsewhere.set", "input": { "clear": true } });
        let (card, told) = fixture.asked(&tools, "action", clear, Answer::Send).await;
        told.unwrap();
        let card = format!("{card:?}");
        assert!(card.contains("− Connect elsewhere: shop.example.com"));
        assert!(runtime.snapshot().await.connect_elsewhere.is_empty());
    }
    // Sniper itself is no server for it.
    let api = fixture.api.strip_prefix("http://").unwrap();
    let to_sniper = set(&[&format!("shop.example.com={api}")]);
    let refused = tools.call("action", to_sniper).await.unwrap_err();
    assert!(refused.contains("Sniper itself"), "{refused}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_page_comes_in_parts() {
    let fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    let mut page = devtools::Browser::sign_in("https://shop.example.com/");
    let rows: Vec<_> = (100..900).map(|id| id.to_string()).collect();
    page.nodes[0]["childIds"] = json!(rows);
    page.nodes.extend(rows.iter().map(|id| {
        json!({
            "nodeId": id, "backendDOMNodeId": id.parse::<u64>().unwrap(), "childIds": [],
            "role": { "value": "button" }, "name": { "value": format!("Order {id}") },
        })
    }));
    let browser = devtools::Devtools::start(page).await;
    let proxy = fixture.state.get_active_proxy_addr().await;
    browser.runs_in(&fixture.dir, &proxy.to_string());
    let ui = &fixture.state.ui_settings;
    let chrome = Some("chrome".to_string());
    ui.set_browser_preferred(chrome).await.unwrap();

    let (mut whole, mut from) = (String::new(), 0);
    loop {
        let text = tools.call("browser_read", json!({ "from": from })).await;
        let text = text.unwrap();
        let (_, page) = text.split_once("\n\n").unwrap();
        let Some((part, more)) = page.split_once("\n[") else {
            whole += page;
            break;
        };
        whole += part;
        let next = more.split_once("from=").unwrap().1.trim_end_matches(']');
        assert!(next.parse::<usize>().unwrap() > from);
        from = next.parse().unwrap();
    }
    assert!(from > 0);
    let lines: Vec<_> = whole.lines().collect();
    let expected = rows.iter().map(|id| format!("button \"Order {id}\" @{id}"));
    assert_eq!(lines, expected.collect::<Vec<_>>());
    // It was read once: the marks are of one page.
    assert_eq!(browser.asked("Accessibility.getFullAXTree").len(), 1);
}

// The window saves each letter that is typed anywhere in Replay, so a name that
// `sniper-cli` gave a tab was refused while the person worked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_gets_its_name_and_group_while_the_window_saves() {
    let mut fixture = Fixture::start().await;
    let (tools, _messages) = fixture.agent();
    for label in ["One", "Two"] {
        let open = json!({ "label": label, "url": format!("http://{}/orders/1", fixture.shop) });
        tools.call("replay_open", open).await.unwrap();
    }
    let saves = Arc::new(Mutex::new(Vec::<fn(&mut Value)>::new()));
    let (window, session) = (saves.clone(), fixture.session);
    let busy = axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            let writes = request.method() == "POST";
            let change = writes.then(|| window.lock().unwrap().pop()).flatten();
            async move {
                if let Some(change) = change {
                    let host = request.headers()["host"].to_str().unwrap();
                    save_as_the_window(&format!("http://{host}"), session, change).await;
                }
                next.run(request).await
            }
        },
    );
    let app = sniper::api::router(fixture.state.clone()).layer(busy);
    let (api, server) = serve(app).await;
    fixture.api = format!("http://{api}");
    let workspace = fixture.get("/api/workspace-state").await;
    let id = workspace["replay"]["tabs"][0]["id"].as_str().unwrap();
    let update = |field: &'static str, value: &'static str| {
        Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
            .args(["replay", "update", "--yes", "--tab-id", id, field, value])
            .env("SNIPER_DATA_DIR", &fixture.dir)
            .env("SNIPER_API_ADDR", &fixture.api)
            .env_remove("SNIPER_AGENT_TOKEN")
            .output()
    };
    let type_beside_it: fn(&mut Value) = |workspace| {
        workspace["replay"]["tabs"][1]["request_text"] = json!("GET /typed HTTP/1.1\n\n");
    };
    for (field, value) in [("--label", "Found"), ("--group", "Orders")] {
        *saves.lock().unwrap() = vec![type_beside_it];
        let updated = update(field, value).await.unwrap();
        assert!(updated.status.success(), "{updated:?}");
        assert!(saves.lock().unwrap().is_empty());
    }
    let workspace = fixture.get("/api/workspace-state").await;
    let tabs = &workspace["replay"]["tabs"];
    assert_eq!(
        (&tabs[0]["custom_label"], &tabs[0]["group"]),
        (&json!("Found"), &json!("Orders"))
    );
    assert_eq!(tabs[1]["request_text"], "GET /typed HTTP/1.1\n\n");

    // A change of the tab itself stays, and is not written over.
    *saves.lock().unwrap() = vec![|workspace| {
        workspace["replay"]["tabs"][0]["request_text"] = json!("GET /mine HTTP/1.1\n\n");
    }];
    let refused = update("--group", "Other").await.unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    let workspace = fixture.get("/api/workspace-state").await;
    let tab = &workspace["replay"]["tabs"][0];
    assert_eq!(
        (&tab["request_text"], &tab["group"]),
        (&json!("GET /mine HTTP/1.1\n\n"), &json!("Orders"))
    );
    server.abort();
}
