//! Sniper sends the request of a finding again, with a control beside it, and
//! says what came of it: over the API, against a shop whose orders anybody can
//! read until somebody repairs it.
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sniper::{
    agent::{Answer, AskState, Kind, Mode, What, RUN_HEADER},
    config::AppConfig,
    model::{HeaderRecord, MessageRecord, TransactionRecord},
    state::AppState,
};
use tokio::task::JoinHandle;
use uuid::Uuid;

const ALICE: &str = "session=a11ce0a7d2b8e6053112233445566778";
const ALICE_AGAIN: &str = "session=a11ce1b8c3d4e5f60718293a4b5c6d7e";
const BOB: &str = "session=b0b5e55107d2b8e60531122334455667";

/// How the shop answers for an order of somebody else.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shop {
    /// Anybody who is signed in reads it.
    Open,
    Repaired,
    /// It is read every other time.
    Sometimes,
    /// Everybody reads it, signed in or not: it is public.
    Public,
    Busy,
    /// The status for an order of Alice, and the one for an order of Bob.
    Answers(u16, u16),
    /// Everybody is asked to sign in, by a page with status 200.
    LoginPage,
    /// One page with status 200 for everything.
    BackSoon,
    /// An error with status 200 for everything.
    SaysError,
    /// The order of somebody else has no owner, and these two headers.
    Copies(&'static str, &'static str),
}

struct Toy {
    now: Mutex<Shop>,
    /// The cookie that Alice is signed in with.
    alice: Mutex<&'static str>,
    /// The method, the path and the cookie of each request.
    seen: Mutex<Vec<(String, String, String)>>,
    /// An answer waits for as long as a test holds it.
    gate: tokio::sync::Mutex<()>,
}

async fn order(
    State(toy): State<Arc<Toy>>,
    method: Method,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> Response {
    let cookie = headers.get("cookie").map(|it| it.to_str().unwrap());
    let cookie = cookie.unwrap_or_default().to_string();
    let so_far = {
        let mut seen = toy.seen.lock().unwrap();
        seen.push((method.to_string(), format!("/orders/{id}"), cookie.clone()));
        seen.len()
    };
    drop(toy.gate.lock().await);
    let now = *toy.now.lock().unwrap();
    if now == Shop::Busy {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    if now == Shop::LoginPage {
        return r#"<form method="post"><input name="p" type="password"></form>"#.into_response();
    }
    if now == Shop::BackSoon {
        return axum::response::Html("<h1>Back soon</h1>").into_response();
    }
    if now == Shop::SaysError {
        return r#"{"error":"maintenance"}"#.into_response();
    }
    if let (Shop::Copies(kept, cache), true) = (now, id != 1001) {
        let (name, value) = cache.split_once(": ").unwrap();
        let headers = [("cache-control", kept), (name, value)];
        return (headers, r#"{"owner":null}"#).into_response();
    }
    let owner = if id == 1001 { "alice" } else { "bob" };
    if let Shop::Answers(mine, bobs) = now {
        let status = if id == 1001 { mine } else { bobs };
        let body = match status {
            200 => format!(r#"{{"id":{id},"owner":"{owner}"}}"#),
            _ => String::new(),
        };
        return (StatusCode::from_u16(status).unwrap(), body).into_response();
    }
    let alice = *toy.alice.lock().unwrap();
    if now != Shop::Public && !cookie.contains(alice) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let reads = match now {
        Shop::Open | Shop::Public => true,
        Shop::Sometimes => so_far % 2 == 0,
        _ => false,
    };
    match owner == "alice" || reads {
        true => (
            [("x-owner", owner)],
            // A page that shows the visitor their own cookie.
            format!(r#"{{"id":{id},"owner":"{owner}","you":"{cookie}"}}"#),
        )
            .into_response(),
        false => StatusCode::FORBIDDEN.into_response(),
    }
}

struct Fixture {
    dir: PathBuf,
    api: String,
    shop: String,
    toy: Arc<Toy>,
    state: Arc<AppState>,
    session: Uuid,
    servers: [JoinHandle<()>; 2],
}

async fn serve(app: axum::Router) -> (String, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, server)
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.servers.iter().for_each(JoinHandle::abort);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn until(is_so: impl Fn() -> bool) {
    let waits = async {
        while !is_so() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(10), waits);
    waited.await.expect("what is waited for comes")
}

fn config(dir: &std::path::Path) -> AppConfig {
    AppConfig {
        data_dir: dir.to_path_buf(),
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 1_000,
        max_transaction_entries: 1_000,
        body_preview_bytes: 256 * 1024,
    }
}

impl Fixture {
    async fn start() -> Self {
        let toy = Arc::new(Toy {
            now: Mutex::new(Shop::Open),
            alice: Mutex::new(ALICE),
            seen: Mutex::default(),
            gate: Default::default(),
        });
        let routes = axum::Router::new()
            .route("/orders/:id", axum::routing::any(order))
            .with_state(toy.clone());
        let (shop, shop_server) = serve(routes).await;
        let dir = std::env::temp_dir().join(format!("sniper-recheck-{}", Uuid::new_v4()));
        let state = Arc::new(AppState::new(config(&dir)).unwrap());
        let (api, api_server) = serve(sniper::api::router(state.clone())).await;
        state.set_active_ui_addr(api.parse().unwrap()).await;
        Self {
            session: state.session().await.id(),
            dir,
            api: format!("http://{api}"),
            shop,
            toy,
            state,
            servers: [api_server, shop_server],
        }
    }

    async fn call(&self, token: Option<&str>, path: &str, body: Value) -> (u16, String) {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut request = client.post(format!("{}{path}", self.api)).json(&body);
        if let Some(token) = token {
            request = request.header(RUN_HEADER, token);
        }
        let answer = request.send().await.unwrap();
        (answer.status().as_u16(), answer.text().await.unwrap())
    }

    /// Sends a request as the person does, so that History has it.
    async fn capture(&self, method: &str, id: u64, cookie: &str) -> Uuid {
        self.capture_at(&self.shop, method, id, cookie).await
    }

    async fn capture_at(&self, host: &str, method: &str, id: u64, cookie: &str) -> Uuid {
        let mut headers = vec![json!({ "name": "Host", "value": host })];
        if !cookie.is_empty() {
            headers.push(json!({ "name": "Cookie", "value": cookie }));
        }
        let request = json!({
            "session_id": self.session,
            "request": {
                "scheme": "http", "host": host, "method": method,
                "path": format!("/orders/{id}"), "headers": headers,
            },
        });
        let (status, text) = self.call(None, "/api/replay/send", request).await;
        assert_eq!(status, 200, "{text}");
        let record: Value = serde_json::from_str(&text).unwrap();
        record["id"].as_str().unwrap().parse().unwrap()
    }

    /// Puts an order that a browser was given at a time in History, with one more
    /// header of the answer.
    async fn browsed(
        &self,
        id: u64,
        cookie: &str,
        at: DateTime<Utc>,
        header: Option<(&'static str, &'static str)>,
    ) -> Uuid {
        let owner = if id == 1001 { "alice" } else { "bob" };
        let body = format!(r#"{{"id":{id},"owner":"{owner}"}}"#);
        let answer = [("content-type", "text/plain; charset=utf-8")].into_iter();
        let answer = answer.chain(header);
        let answer = answer.map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap()));
        let answer: HeaderMap = answer.collect();
        let mut record = TransactionRecord::http(
            at,
            "GET".to_string(),
            "http".to_string(),
            self.shop.clone(),
            format!("/orders/{id}"),
            Some(200),
            1,
            MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 0),
            Some(MessageRecord::from_headers_and_body(
                &answer,
                body.as_bytes(),
                body.len(),
            )),
            Vec::new(),
            None,
            None,
        );
        record.request.headers = vec![HeaderRecord {
            name: "Cookie".to_string(),
            value: cookie.to_string(),
        }];
        let id = record.id;
        self.state.session().await.store.insert(record).await;
        id
    }

    async fn save_sign_in(&self, request: Uuid, name: &str) {
        let body = json!({ "session_id": self.session, "request": request, "name": name });
        let (status, text) = self.call(None, "/api/sign-ins", body).await;
        assert_eq!(status, 200, "{text}");
    }

    fn agent(&self) -> String {
        self.state.agents.begin(self.session, Kind::Claude).0
    }

    fn finding(&self, attack: Uuid, control: Uuid, shows: Value) -> Value {
        json!({
            "session_id": self.session, "record_id": attack, "severity": "high",
            "title": format!("Any order can be read {}", Uuid::new_v4()), "detail": "No owner check.",
            "control_id": control, "shows": shows,
        })
    }

    async fn add(&self, token: &str, finding: Value) -> Result<Uuid, String> {
        let (status, text) = self.call(Some(token), "/api/findings", finding).await;
        if status != 201 {
            return Err(text);
        }
        let added: Value = serde_json::from_str(&text).unwrap();
        Ok(added["id"].as_str().unwrap().parse().unwrap())
    }

    /// The finding of the bug that the shop has: Alice reads an order of Bob.
    async fn add_the_bug(&self, token: &str) -> Uuid {
        let attack = self.capture("GET", 1002, ALICE).await;
        let control = self.capture("GET", 1001, ALICE).await;
        let shows = json!([{ "status": 200 }, { "text": "\"owner\":\"bob\"" }]);
        let id = self.add(token, self.finding(attack, control, shows)).await;
        self.toy.seen.lock().unwrap().clear();
        id.unwrap()
    }

    async fn retest(&self, token: Option<&str>, id: Uuid, more: &str) -> Result<Value, String> {
        let path = format!(
            "/api/findings/{id}/retest?session_id={}{more}",
            self.session
        );
        match self.call(token, &path, json!({})).await {
            (200, text) => Ok(serde_json::from_str(&text).unwrap()),
            (_, text) => Err(text),
        }
    }

    /// What `sniper-cli findings` prints to an agent that drives it.
    async fn cli(&self, args: &[&str]) -> Value {
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
            .env("SNIPER_DATA_DIR", &self.dir)
            .env("SNIPER_ACTOR", "Codex")
            .args(["--output", "compact", "--api", &self.api])
            .args(["findings", "--yes"])
            .args(args)
            .output()
            .await
            .unwrap();
        serde_json::from_slice(&output.stdout).unwrap()
    }

    /// The error that `sniper-cli findings retest` gives.
    async fn retest_by_cli(&self, id: Uuid) -> Value {
        let answer = self.cli(&["retest", "--id", &id.to_string()]).await;
        answer["error"].clone()
    }

    async fn says(&self, id: Uuid) -> String {
        let finding = self.state.session().await.scanner.get(id).await.unwrap();
        let finding = serde_json::to_value(finding).unwrap();
        let says = finding["check"]["last"]["says"].as_str();
        says.unwrap_or("Not checked").to_string()
    }

    fn shop_is(&self, shop: Shop) {
        *self.toy.now.lock().unwrap() = shop;
        self.toy.seen.lock().unwrap().clear();
    }

    fn seen(&self) -> Vec<(String, String, String)> {
        self.toy.seen.lock().unwrap().clone()
    }

    fn seen_paths(&self) -> Vec<String> {
        let seen = self.seen().into_iter();
        seen.map(|(method, path, _)| format!("{method} {path}"))
            .collect()
    }

    /// The card that waits for the person: its title and its detail.
    async fn card(&self) -> (u64, String, String) {
        let mut changed = self.state.agents.subscribe();
        loop {
            let changes = self.state.agents.changes_since(self.session, 0);
            let items = changes.map(|(_, it)| it.items).unwrap_or_default();
            for item in items {
                if let What::Allow {
                    title,
                    detail,
                    state: AskState::Waiting,
                    ..
                } = item.what
                {
                    return (item.id, title, detail);
                }
            }
            let change = tokio::time::timeout(Duration::from_secs(30), changed.changed());
            change.await.expect("a card comes up").unwrap();
        }
    }

    async fn answer(&self, answer: Answer) -> (String, String) {
        let (card, title, detail) = self.card().await;
        assert!(self.state.agents.answer(self.session, card, answer));
        (title, detail)
    }
}

/// The same for a value that is hidden from the agent, or it could try letters until
/// one is right.
const NOT_IN_IT: &str = "The response of the request does not show this. A value that signs in, \
     such as a token, counts as not there.";

// The control says that the condition tells the bug from what is normal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_condition_that_does_not_tell_the_two_apart_is_refused() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let attack = fixture.capture("GET", 1002, ALICE).await;
    let control = fixture.capture("GET", 1001, ALICE).await;
    let bob = json!({ "text": "\"owner\":\"bob\"" });
    for (shows, control, why) in [
        (
            json!([{ "status": 200 }]),
            control,
            "The control request gives the same.",
        ),
        (
            json!([bob.clone()]),
            attack,
            "The control request gives the same.",
        ),
        (json!([{ "text": "\"owner\":\"eve\"" }]), control, NOT_IN_IT),
        (json!([bob.clone(), { "status": 500 }]), control, NOT_IN_IT),
        (
            json!([]),
            control,
            "Say in one to three ways what shows the bug.",
        ),
        (
            json!([bob, bob, bob, bob]),
            control,
            "Say in one to three ways what shows the bug.",
        ),
        (
            json!([{ "text": "" }]),
            control,
            "Say in one to three ways what shows the bug.",
        ),
        (
            json!([bob]),
            Uuid::new_v4(),
            "HTTP does not have the control request.",
        ),
    ] {
        let told = fixture
            .add(&token, fixture.finding(attack, control, shows))
            .await;
        assert_eq!(told, Err(why.to_string()));
    }
    let mut half = fixture.finding(attack, control, json!([bob]));
    half.as_object_mut().unwrap().remove("control_id");
    let told = fixture.add(&token, half).await.unwrap_err();
    assert_eq!(
        told,
        "No Sequence has sent this request behind another one, so say with a control request \
         what shows the bug, or neither."
    );
    let listed = fixture.state.session().await.scanner.list(None).await;
    assert!(listed.iter().all(|finding| finding.category != "agent"));

    for shows in [
        json!([{ "text": "\"owner\":\"bob\"" }]),
        json!([{ "header": { "name": "X-Owner", "value": "bob" } }, { "status": 200 }]),
    ] {
        let added = fixture
            .add(&token, fixture.finding(attack, control, shows))
            .await;
        assert_eq!(fixture.says(added.unwrap()).await, "Not checked");
    }
}

// Who drives Sniper from outside has no tool for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finding_is_added_from_the_command_line_and_checked_again() {
    let fixture = Fixture::start().await;
    let attack = fixture.capture("GET", 1002, ALICE).await;
    let control = fixture.capture("GET", 1001, ALICE).await;
    let store = &fixture.state.session().await.store;
    let number = store.get(attack).await.unwrap().sequence.to_string();
    let sent = fixture.seen().len();
    let add = |record: &str, shows: &str| {
        let line =
            format!("add --severity high --record {record} --control {control} --shows {shows}");
        let mut args: Vec<_> = line.split(' ').map(str::to_string).collect();
        args.extend(["--title", "Any order can be read"].map(str::to_string));
        args.extend(["--detail", "No owner check."].map(str::to_string));
        let fixture = &fixture;
        async move {
            let args: Vec<_> = args.iter().map(String::as_str).collect();
            fixture.cli(&args).await
        }
    };
    let bob = r#"{"text":"\"owner\":\"bob\""}"#;
    // The sentence of the server, and none of its own.
    let same = add(&number, r#"{"status":200}"#).await;
    let message = same["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("The control request gives the same."),
        "{same}"
    );
    let unknown = add("999", bob).await;
    let message = unknown["error"]["message"].as_str().unwrap();
    assert!(message.contains("HTTP has no request #999"), "{unknown}");

    let added = add(&number, bob).await;
    let id: Uuid = added["id"].as_str().unwrap().parse().unwrap();
    let finding = fixture.state.session().await.scanner.get(id).await.unwrap();
    assert_eq!(
        (finding.record_id, finding.path.as_str()),
        (attack, "/orders/1002")
    );
    // As one that the agent beside the session writes.
    let by = (finding.rule_id.as_str(), finding.category.as_str());
    assert_eq!(by, ("agent:codex", "agent"));
    let own = fixture.finding(attack, control, json!([{ "text": "\"owner\":\"bob\"" }]));
    let (_, own) = fixture.call(None, "/api/findings", own).await;
    let own: Uuid = serde_json::from_str::<Value>(&own).unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let own = fixture
        .state
        .session()
        .await
        .scanner
        .get(own)
        .await
        .unwrap();
    let by = (own.rule_id.as_str(), own.category.as_str());
    assert_eq!(
        by,
        ("agent:you", "you"),
        "the button in the window names nobody"
    );
    assert_eq!(fixture.says(id).await, "Not checked");
    assert_eq!(fixture.seen().len(), sent, "to add one sends nothing");
    let told = fixture.cli(&["retest", "--id", &id.to_string()]).await;
    assert_eq!(told["says"], "Still there", "{told}");
}

// What the person does not see any more, they cannot judge.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_hides_a_finding_only_after_a_card() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let one = fixture.add_the_bug(&token).await;
    let two = fixture.add_the_bug(&token).await;
    let hide = |ids: Vec<Uuid>, hidden: bool| {
        let body = json!({ "session_id": fixture.session, "ids": ids, "hidden": hidden });
        fixture.call(Some(&token), "/api/findings/hide", body)
    };
    let session = fixture.state.session().await;
    let title = session.scanner.get(one).await.unwrap().title;
    let shop = &fixture.shop;

    let ((status, told), card) = tokio::join!(hide(vec![one], true), fixture.answer(Answer::Skip));
    assert_eq!(
        (card.0, card.1),
        (format!("Hide “{title}”?"), format!("{shop}/orders/1002"))
    );
    assert_eq!((status, told.contains("skipped")), (403, true), "{told}");
    assert_eq!(session.scanner.hidden_count().await, 0);

    let ((status, _), card) =
        tokio::join!(hide(vec![one, two], true), fixture.answer(Answer::Send));
    assert_eq!((status, card.0.as_str()), (200, "Hide 2 findings?"));
    assert!(
        card.1.contains(&format!("{title}, {shop}/orders/1002")),
        "{}",
        card.1
    );
    assert_eq!(session.scanner.hidden_count().await, 2);

    let ((status, _), card) = tokio::join!(hide(vec![one], false), fixture.answer(Answer::Send));
    assert_eq!((status, card.0), (200, format!("Show “{title}” again?")));

    // A page could talk the agent into hiding what is wrong with it.
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let ((status, _), card) = tokio::join!(hide(vec![one], true), fixture.answer(Answer::Skip));
    assert_eq!((status, card.0), (403, format!("Hide “{title}”?")));
    let (status, told) = hide(vec![two], false).await;
    assert_eq!(status, 200, "to show one again hides nothing: {told}");
    let ((status, _), _) = tokio::join!(hide(vec![two], true), fixture.answer(Answer::Send));
    assert_eq!((status, session.scanner.hidden_count().await), (200, 1));

    // Nobody would see what went in Never ask.
    fixture.state.agents.set_mode(fixture.session, Mode::Never);
    let (status, told) = hide(vec![one], true).await;
    assert_eq!(
        (status, told.contains("only the person hides")),
        (403, true),
        "{told}"
    );
    assert_eq!(session.scanner.hidden_count().await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_card_lets_the_agent_send_the_attack_three_times_and_the_control_once() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let id = fixture.add_the_bug(&token).await;
    let (told, _) = tokio::join!(
        fixture.retest(Some(&token), id, ""),
        fixture.answer(Answer::Skip)
    );
    assert!(told.unwrap_err().contains("skipped"));
    assert_eq!(
        (fixture.seen().len(), fixture.says(id).await),
        (0, "Not checked".into())
    );

    let (told, card) = tokio::join!(
        fixture.retest(Some(&token), id, ""),
        fixture.answer(Answer::Send)
    );
    let shop = &fixture.shop;
    assert!(
        card.0.starts_with("Send 4 requests to check “Any order"),
        "{}",
        card.0
    );
    let lines = format!(
        "3 × GET http://{shop}/orders/1002\n1 × GET http://{shop}/orders/1001, the control"
    );
    assert_eq!(card.1, lines);
    assert_eq!(told.unwrap()["says"], "Reproduced 3 of 3");
    let orders = ["GET /orders/1002"; 3]
        .into_iter()
        .chain(["GET /orders/1001"]);
    assert_eq!(fixture.seen_paths(), orders.collect::<Vec<_>>());
    assert_eq!(fixture.says(id).await, "Reproduced 3 of 3");

    fixture.state.agents.set_mode(fixture.session, Mode::Look);
    fixture.shop_is(Shop::Open);
    assert!(fixture.retest(Some(&token), id, "").await.is_err());
    assert_eq!(fixture.seen().len(), 0);
}

// The attack and the control are often the same request, and only who sends them
// is different.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_card_says_of_each_request_as_whom_it_goes() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let attack = fixture.capture("GET", 1002, ALICE).await;
    let same = fixture.capture("GET", 1001, ALICE).await;
    let nobody = fixture.capture("GET", 1002, "").await;
    let bobs = fixture.capture("GET", 1002, BOB).await;
    let old = fixture.capture("GET", 1002, ALICE_AGAIN).await;
    fixture.save_sign_in(attack, "alice").await;
    fixture.save_sign_in(bobs, "bob").await;
    let shop = &fixture.shop;
    let line = |order: u64| format!("GET http://{shop}/orders/{order}");
    let (one, other) = (line(1002), line(1001));
    for (control, card) in [
        (
            same,
            format!("As alice\n3 × {one}\n1 × {other}, the control"),
        ),
        (
            nobody,
            format!("3 × {one}, as alice\n1 × {one}, the control, signed out"),
        ),
        (
            bobs,
            format!("3 × {one}, as alice\n1 × {one}, the control, as bob"),
        ),
        (
            old,
            format!("3 × {one}, as alice\n1 × {one}, the control, with an unsaved sign-in"),
        ),
    ] {
        let shows = json!([{ "text": "\"owner\":\"bob\"" }]);
        let finding = fixture.finding(attack, control, shows);
        let id = fixture.add(&token, finding).await.unwrap();
        let (_, asked) = tokio::join!(
            fixture.retest(Some(&token), id, ""),
            fixture.answer(Answer::Skip)
        );
        assert_eq!(asked.1, card);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_check_says_what_came_of_it() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    for (shop, first, again) in [
        (Shop::Open, "Reproduced 3 of 3", "Still there"),
        // The control comes fourth, and is an order of Alice's own.
        (Shop::Sometimes, "Reproduced 1 of 3", "Still there, 1 of 3"),
        (Shop::Repaired, "Reproduced 0 of 3", "Reproduced 0 of 3"),
    ] {
        fixture.shop_is(Shop::Open);
        let id = fixture.add_the_bug(&token).await;
        for (token, says) in [
            (Some(&*token), first),
            (None, again),
            (Some(&*token), again),
        ] {
            fixture.shop_is(shop);
            assert_eq!(
                fixture.retest(token, id, "").await.unwrap()["says"],
                says,
                "{shop:?}"
            );
            assert_eq!(fixture.seen().len(), 4);
            assert_eq!(fixture.says(id).await, says);
        }
    }
}

// A HAR file of a browser has such rows, and Sniper sends none over HTTP/3.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_of_http_3_go_out_over_what_the_server_speaks() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let store = &fixture.state.session().await.store;
    let mut rows = Vec::new();
    for order in [1002, 1001] {
        let row = fixture.capture("GET", order, ALICE).await;
        let mut row = store.get(row).await.unwrap();
        (row.id, row.http_version) = (Uuid::new_v4(), Some("HTTP/3".to_string()));
        rows.push(row.id);
        store.insert(row).await;
    }
    let shows = json!([{ "text": "\"owner\":\"bob\"" }]);
    let finding = fixture.finding(rows[0], rows[1], shows);
    let id = fixture.add(&token, finding).await.unwrap();
    let told = fixture.retest(None, id, "").await.unwrap();
    assert_eq!(told["says"], "Still there");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_control_that_gives_the_same_now_is_told() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let attack = fixture.capture("GET", 1002, ALICE).await;
    let control = fixture.capture("GET", 1002, "").await;
    let shows = json!([{ "text": "\"owner\":\"bob\"" }]);
    let id = fixture
        .add(&token, fixture.finding(attack, control, shows))
        .await;
    fixture.shop_is(Shop::Public);
    let told = fixture.retest(None, id.unwrap(), "").await.unwrap();
    assert_eq!(told["says"], "The control gives the same");
}

// An answer that is about the server says nothing of the bug.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_server_leaves_what_was_known() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let id = fixture.add_the_bug(&token).await;
    fixture.retest(None, id, "").await.unwrap();
    fixture.shop_is(Shop::Busy);
    let told = fixture.retest(None, id, "").await.unwrap_err();
    assert_eq!(
        told,
        "The server answered 429, which says nothing of the finding."
    );
    assert_eq!(fixture.seen().len(), 1);
    assert_eq!(fixture.says(id).await, "Still there");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_sign_in_goes_out_with_its_newest_value() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    // The attack is a cookie that says more than it should. It stays.
    let attack = fixture
        .capture("GET", 1002, &format!("{ALICE}; role=admin"))
        .await;
    let control = fixture.capture("GET", 1001, ALICE).await;
    let save = |request| {
        let body = json!({ "session_id": fixture.session, "request": request, "name": "alice" });
        fixture.call(None, "/api/sign-ins", body)
    };
    assert_eq!(save(control).await.0, 200);
    let shows = json!([{ "text": "\"owner\":\"bob\"" }]);
    let id = fixture
        .add(&token, fixture.finding(attack, control, shows))
        .await
        .unwrap();

    // A link has the old one too, and an app can refuse two that differ.
    let store = &fixture.state.session().await.store;
    let mut link = store.get(attack).await.unwrap();
    link.id = Uuid::new_v4();
    link.path += &format!("?{ALICE}");
    let link_id = link.id;
    store.insert(link).await;
    let shows = json!([{ "text": "\"owner\":\"bob\"" }]);
    let mut finding = fixture.finding(link_id, control, shows);
    finding["title"] = json!("A link reads any order");
    let link = fixture.add(&token, finding).await.unwrap();

    *fixture.toy.alice.lock().unwrap() = ALICE_AGAIN;
    fixture.shop_is(Shop::Open);
    let told = fixture.retest(None, id, "").await.unwrap();
    assert_eq!(
        (&told["says"], &told["sign_in"]),
        (&json!("Signed out"), &json!("alice"))
    );

    let newer = fixture.capture("GET", 1001, ALICE_AGAIN).await;
    assert_eq!(save(newer).await.0, 200);
    fixture.shop_is(Shop::Open);
    let told = fixture.retest(None, id, "").await.unwrap();
    assert_eq!(
        (&told["says"], &told["sign_in"]),
        (&json!("Still there"), &json!("alice"))
    );
    let cookies: Vec<_> = fixture
        .seen()
        .into_iter()
        .map(|(.., cookie)| cookie)
        .collect();
    let sent = format!("{ALICE_AGAIN}; role=admin");
    assert_eq!(cookies, [&*sent, &*sent, &*sent, ALICE_AGAIN]);

    let told = fixture.retest(None, link, "").await.unwrap();
    assert_eq!(
        (&told["says"], &told["sign_in"]),
        (&json!("Signed out"), &json!(null))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_that_can_change_something_goes_once_and_only_for_the_person() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let attack = fixture.capture("DELETE", 1002, ALICE).await;
    let control = fixture.capture("DELETE", 1001, ALICE).await;
    let shows = json!([{ "text": "\"owner\":\"bob\"" }]);
    let id = fixture
        .add(&token, fixture.finding(attack, control, shows))
        .await
        .unwrap();
    fixture.shop_is(Shop::Open);
    for once in ["", "&once=true"] {
        let told = fixture.retest(Some(&token), id, once).await.unwrap_err();
        assert_eq!(
            told,
            "DELETE can change something each time it is sent, so only the person sends it again."
        );
    }
    let told = fixture.retest(None, id, "").await.unwrap_err();
    assert_eq!(
        told,
        "DELETE can change something each time it is sent. Confirm that it goes out once more."
    );
    // For the CLI the confirmation is a flag, and nothing was sent yet.
    let error = fixture.retest_by_cli(id).await;
    let message = error["message"].as_str().unwrap();
    assert!(message.ends_with("once more. Add --once to send it once."));
    assert_eq!(error["hint"], Value::Null, "{error}");
    let error = fixture.retest_by_cli(Uuid::new_v4()).await;
    assert_eq!(
        error["message"].as_str().unwrap().split(": ").last(),
        Some("There is no such finding.")
    );
    assert_eq!(error["hint"], Value::Null, "{error}");
    assert_eq!(fixture.seen().len(), 0);

    let told = fixture.retest(None, id, "&once=true").await.unwrap();
    assert_eq!(told["says"], "Still there");
    assert_eq!(fixture.seen_paths(), ["DELETE /orders/1002"]);
}

// A right guess must not be told from a wrong one: neither when the finding is
// written, nor by the check, nor through the control.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_condition_tells_nothing_of_a_hidden_value() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let mine = fixture.capture("GET", 1001, ALICE).await;
    let bobs = fixture.capture("GET", 1002, ALICE).await;
    let bob = json!({ "text": "\"owner\":\"bob\"" });
    // Both answers have the cookie of the visitor.
    for (right, wrong) in [
        ("session=a11ce0a7", "session=a11ce0a8"),
        ("a11ce0a7d2b8e605", "a11ce0a7d2b8e606"),
        ("\u{0}", "\u{1}"),
    ] {
        let mut told = Vec::new();
        for guess in [right, wrong] {
            let shows = json!([bob, { "text": guess }]);
            let finding = fixture.finding(bobs, mine, shows);
            told.push(fixture.add(&token, finding).await.unwrap_err());
        }
        assert_eq!(told[0], told[1]);
        assert!(told[0].contains("does not show this"), "{told:?}");
    }

    // Nor by a finding that has such a condition already.
    let id = fixture.add_the_bug(&token).await;
    let session = fixture.state.session().await;
    for guess in ["session=a11ce0a7", "session=a11ce0a8"] {
        let mut finding = session.scanner.get(id).await.unwrap();
        let mut check = serde_json::to_value(&finding.check).unwrap();
        check["shows"] = json!([{ "text": guess }]);
        check["last"] = Value::Null;
        finding.check = serde_json::from_value(check).unwrap();
        session.scanner.replace_all(vec![finding]).await;
        let told = fixture.retest(Some(&token), id, "").await.unwrap_err();
        assert_eq!(told, NOT_SHOWN);
    }
    assert!(fixture.seen().is_empty());
}

const NOT_SHOWN: &str = "The captured answer does not show this any more, so a retest says \
                         nothing. Nothing was sent.";

// A value that is hidden since then would make each bug look repaired.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_condition_that_the_captured_answer_no_longer_shows_is_not_retested() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let attack = fixture.capture("GET", 1002, ALICE).await;
    let control = fixture.capture("GET", 1001, ALICE).await;
    let shows = json!([{ "text": "\"id\":1002,\"owner\":\"bob\"" }]);
    let finding = fixture.finding(attack, control, shows);
    let id = fixture.add(&token, finding).await.unwrap();
    let told = fixture.retest(None, id, "").await.unwrap();
    assert_eq!(told["says"], "Still there");
    // Somebody signs in with the same text.
    let cookie = "session=\"id\":1002,\"owner\":\"bob\"";
    fixture.capture("GET", 1001, cookie).await;
    fixture.toy.seen.lock().unwrap().clear();
    assert_eq!(fixture.retest(None, id, "").await.unwrap_err(), NOT_SHOWN);
    assert!(fixture.seen().is_empty());
    assert_eq!(fixture.says(id).await, "Still there");
    let error = fixture.retest_by_cli(id).await;
    assert_eq!(error["details"]["status"], 422, "{error}");
}

// The limit of History takes the oldest rows, which are these.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_requests_of_a_finding_outlive_the_limit_of_history() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let id = fixture.add_the_bug(&token).await;
    fixture.retest(None, id, "").await.unwrap();
    for _ in 0..8 {
        fixture.capture("GET", 1001, ALICE).await;
    }
    let path = format!("/api/transactions/retention?session_id={}", fixture.session);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let now = client.get(format!("{}{path}", fixture.api)).send().await;
    let now: Value = now.unwrap().json().await.unwrap();
    let keep = json!({
        "expected_config_token": now["config_token"],
        "policy": { "mode": "keep_newest", "max_entries": 5 },
    });
    let (status, text) = fixture.call(None, &path, keep).await;
    assert_eq!(status, 200, "{text}");
    let session = fixture.state.session().await;
    let trimmed = async {
        while session.store.len().await > 5 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let trimmed = tokio::time::timeout(Duration::from_secs(30), trimmed).await;
    trimmed.expect("History is trimmed to its limit");
    let finding = serde_json::to_value(session.scanner.get(id).await.unwrap()).unwrap();
    for kept in [
        &finding["record_id"],
        &finding["check"]["control_id"],
        &finding["check"]["last"]["attack_id"],
        &finding["check"]["last"]["control_id"],
    ] {
        let kept = kept.as_str().unwrap().parse().unwrap();
        assert!(session.store.contains(kept).await, "{finding}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_check_is_there_after_a_restart() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let id = fixture.add_the_bug(&token).await;
    fixture.retest(None, id, "").await.unwrap();
    let session = fixture.state.session().await;
    session.persist().await.unwrap();
    let loaded = fixture.state.sessions.load_context(session.id()).unwrap();
    let [before, after] = [&session, &loaded].map(|it| it.scanner.get(id));
    let (before, after) = (before.await.unwrap(), after.await.unwrap());
    assert_eq!(json!(before), json!(after));
    assert_eq!(json!(after)["check"]["last"]["says"], "Still there");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_command_line_prints_what_came_of_it() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let id = fixture.add_the_bug(&token).await.to_string();
    let run = |args: Vec<&str>| {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"));
        command
            .args(["--api", &fixture.api])
            .args(args)
            .env("SNIPER_DATA_DIR", &fixture.dir)
            .env_remove("SNIPER_API_ADDR")
            .kill_on_drop(true);
        async move { command.output().await.unwrap() }
    };
    let asked = run(vec!["findings", "retest", "--id", &id]).await;
    assert!(!asked.status.success());
    assert_eq!(fixture.seen().len(), 0);
    for (shop, result) in [(Shop::Open, "still_there"), (Shop::Repaired, "gone")] {
        fixture.shop_is(shop);
        let done = run(vec!["--yes", "findings", "retest", "--id", &id]).await;
        assert!(done.status.success(), "{done:?}");
        let told: Value = serde_json::from_slice(&done.stdout).unwrap();
        assert_eq!(told["result"], result, "{told}");
        assert_eq!((&told["sent"], fixture.seen().len()), (&json!(4), 4));
    }
    let finding = run(vec!["findings", "get", "--id", &id]).await;
    let finding: Value = serde_json::from_slice(&finding.stdout).unwrap();
    assert_eq!(finding["check"]["last"]["says"], "Gone (403)");
}

// What holds for a Replay send holds here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_goes_outside_scope_when_that_is_blocked() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let id = fixture.add_the_bug(&token).await;
    let session = fixture.session;
    let block = json!({
        "session_id": session, "scope_patterns": ["shop.example.com"], "block_out_of_scope": true,
    });
    let (status, text) = fixture.call(None, "/api/runtime", block).await;
    assert_eq!(status, 200, "{text}");
    let told = fixture.retest(None, id, "").await.unwrap_err();
    assert!(told.contains("out of scope"), "{told}");
    assert_eq!(
        (fixture.seen().len(), fixture.says(id).await),
        (0, "Not checked".into())
    );
}

// A write that holds the session can be in between: the run is asked for again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_was_stopped_before_the_check_sends_nothing() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let id = fixture.add_the_bug(&token).await;
    let lock = fixture.state.session_operation_lock(fixture.session).await;
    let held = lock.lock().await;
    let before = Arc::strong_count(&lock);
    let (told, ()) = tokio::join!(fixture.retest(Some(&token), id, ""), async {
        // The guard has let the call through once it waits for the session.
        until(|| Arc::strong_count(&lock) > before).await;
        fixture.state.agents.stop(fixture.session);
        drop(held);
    });
    assert_eq!(told.unwrap_err(), "This agent run has ended.");
    assert_eq!(fixture.seen().len(), 0);
}

// The person sees the request of the finding, and sends the control with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_control_goes_to_the_same_host_and_is_named() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let attack = fixture.capture("GET", 1002, ALICE).await;
    let elsewhere = fixture.shop.replace("127.0.0.1", "localhost");
    let elsewhere = fixture.capture_at(&elsewhere, "GET", 1001, ALICE).await;
    let other = fixture.capture("HEAD", 1001, ALICE).await;
    let shows = json!([{ "text": "\"owner\":\"bob\"" }]);
    for control in [elsewhere, other] {
        let finding = fixture.finding(attack, control, shows.clone());
        assert_eq!(
            fixture.add(&token, finding).await.unwrap_err(),
            "The control has to be the same request, with the same method and host."
        );
    }
    let id = fixture.add_the_bug(&token).await;
    let finding = fixture.state.session().await.scanner.get(id).await;
    assert_eq!(
        json!(finding)["check"]["control"],
        format!("GET http://{}/orders/1001", fixture.shop)
    );

    // The same server can have another site under another name.
    let mut other = json!({
        "session_id": fixture.session,
        "request": {
            "scheme": "http", "host": fixture.shop, "method": "GET", "path": "/orders/1001",
            "headers": [{ "name": "Host", "value": "admin.example.com" }, { "name": "Cookie", "value": ALICE }],
        },
    });
    other = serde_json::from_str(&fixture.call(None, "/api/replay/send", other).await.1).unwrap();
    let control = other["id"].as_str().unwrap().parse().unwrap();
    let finding = fixture.finding(attack, control, shows);
    let id = fixture.add(&token, finding).await.unwrap();
    let finding = fixture.state.session().await.scanner.get(id).await;
    assert_eq!(
        json!(finding)["check"]["control"],
        format!(
            "GET http://{}/orders/1001 (Host: admin.example.com)",
            fixture.shop
        )
    );
}

// It was saved again with a cookie more, which the requests do not have.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_card_says_as_whom_it_goes_out() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let first = fixture.capture("GET", 1001, ALICE).await;
    fixture.save_sign_in(first, "alice").await;
    let id = fixture.add_the_bug(&token).await;
    *fixture.toy.alice.lock().unwrap() = ALICE_AGAIN;
    let newer = format!("{ALICE_AGAIN}; device=de51ce0a7d2b8e60531122334455667f");
    let newer = fixture.capture("GET", 1001, &newer).await;
    fixture.save_sign_in(newer, "alice").await;
    let (told, card) = tokio::join!(
        fixture.retest(Some(&token), id, ""),
        fixture.answer(Answer::Send)
    );
    let whom: Vec<_> = card
        .1
        .lines()
        .take_while(|it| it.starts_with("As "))
        .collect();
    assert_eq!(whom, ["As alice"], "{}", card.1);
    assert_eq!(told.unwrap()["sign_in"], "alice");
}

// A move of the proxy holds the session while it waits for the work in it to
// end, so what is left of a check must not wait for the session as work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_that_has_sent_all_no_longer_counts_as_work() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let id = fixture.add_the_bug(&token).await;
    let gate = fixture.toy.gate.lock().await;
    let (told, ()) = tokio::join!(fixture.retest(None, id, ""), async {
        until(|| fixture.seen().len() == 1).await;
        let lock = fixture.state.session_operation_lock(fixture.session).await;
        let _held = lock.lock().await;
        drop(gate);
        until(|| !sniper::proxy::session_has_active_proxy_work(fixture.session)).await;
    });
    assert_eq!(told.unwrap()["says"], "Still there");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_caller_that_hangs_up_leaves_what_was_sent() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let attack = fixture.capture("DELETE", 1002, ALICE).await;
    let control = fixture.capture("DELETE", 1001, ALICE).await;
    let shows = json!([{ "text": "\"owner\":\"bob\"" }]);
    let once = fixture.finding(attack, control, shows);
    let once = fixture.add(&token, once).await.unwrap();
    let safe = fixture.add_the_bug(&token).await;
    for (id, more, says) in [
        // It was sent, and is not sent a second time to learn what came of it.
        (once, "&once=true", "Still there"),
        // Nothing more goes out for a caller that left, and one answer is no check.
        (safe, "", "Not checked"),
    ] {
        fixture.shop_is(Shop::Open);
        let gate = fixture.toy.gate.lock().await;
        tokio::select! {
            told = fixture.retest(None, id, more) => panic!("{told:?}"),
            () = until(|| fixture.seen().len() == 1) => {}
        }
        // The server hears of the closed connection before the answer comes.
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(gate);
        until(|| !sniper::proxy::session_has_active_proxy_work(fixture.session)).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while fixture.says(id).await != says && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(fixture.says(id).await, says);
        assert_eq!(fixture.seen().len(), 1);
    }
}

// An answer without the bug says something only while the control answers as it
// did when it was captured.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_control_tells_a_repair_from_a_server_that_fails() {
    const FAILS: &str =
        "The control no longer answers as it did, which says nothing of the finding.";
    const VISITOR: &str = "_ga=GA1.1.123456.789; theme=dark";
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let was = |mine| Shop::Answers(mine, 200);
    for (cookie, captured, now, says) in [
        // All of it fails, or the session has ended and the app says 403.
        (ALICE, was(200), Shop::Answers(500, 500), FAILS),
        (ALICE, was(200), Shop::Answers(403, 403), FAILS),
        (ALICE, was(200), Shop::Answers(408, 408), FAILS),
        (ALICE, was(200), Shop::Answers(404, 404), FAILS),
        // A cookie that no rule knows as a session.
        ("u=17", was(200), Shop::Answers(401, 401), FAILS),
        (ALICE, was(200), Shop::Answers(401, 401), "Signed out"),
        (ALICE, was(200), Shop::LoginPage, "Signed out"),
        // A 200 can say so too.
        (ALICE, was(200), Shop::BackSoon, FAILS),
        (ALICE, was(200), Shop::SaysError, FAILS),
        (VISITOR, was(200), Shop::LoginPage, FAILS),
        // The repair itself fails, for the attack alone.
        (ALICE, was(200), Shop::Answers(200, 500), "Gone (500)"),
        // Nobody was signed in, so 401 is the repair.
        (VISITOR, was(401), Shop::Answers(401, 401), "Gone (401)"),
        // A limit that was got past, and a target that cannot be reached.
        (ALICE, was(429), was(429), "Still there"),
        (ALICE, was(429), Shop::Answers(429, 429), "Gone (429)"),
        (ALICE, was(503), was(503), "Still there"),
        (ALICE, was(503), Shop::Answers(503, 403), "Gone (403)"),
        (
            ALICE,
            was(503),
            Shop::Answers(503, 503),
            "The server answered 503, which says nothing of the finding.",
        ),
    ] {
        fixture.shop_is(captured);
        let attack = fixture.capture("GET", 1002, cookie).await;
        let control = fixture.capture("GET", 1001, cookie).await;
        let shows = json!([{ "text": "\"owner\":\"bob\"" }]);
        let id = fixture.add(&token, fixture.finding(attack, control, shows));
        let id = id.await.unwrap();
        fixture.shop_is(now);
        let told = match fixture.retest(None, id, "").await {
            Ok(told) => told["says"].as_str().unwrap().to_string(),
            Err(why) => why,
        };
        assert_eq!(told, says, "{cookie} {captured:?} {now:?}");
        // Not the status of a refusal: the requests went out.
        if says.starts_with("The server answered") {
            let error = fixture.retest_by_cli(id).await;
            assert_eq!(error["details"]["status"], 409, "{error}");
            let hint = error["hint"].as_str().unwrap();
            assert!(hint.contains("may have partially applied"), "{hint}");
        }
    }
}

// What can change something goes out alone: only its own answer is there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_fails_says_nothing_of_a_request_sent_once() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    for (mine, now, says) in [
        (
            200,
            500,
            "The server answered 500, which says nothing of the finding.",
        ),
        (
            200,
            408,
            "The server answered 408, which says nothing of the finding.",
        ),
        (
            200,
            429,
            "The server answered 429, which says nothing of the finding.",
        ),
        (200, 403, "Gone (403)"),
        // Getting past a limit is the bug.
        (429, 429, "Gone (429)"),
    ] {
        fixture.shop_is(Shop::Answers(mine, 200));
        let attack = fixture.capture("DELETE", 1002, ALICE).await;
        let control = fixture.capture("DELETE", 1001, ALICE).await;
        let shows = json!([{ "text": "\"owner\":\"bob\"" }]);
        let id = fixture.add(&token, fixture.finding(attack, control, shows));
        let id = id.await.unwrap();
        fixture.shop_is(Shop::Answers(mine, now));
        let told = match fixture.retest(None, id, "&once=true").await {
            Ok(told) => told["says"].as_str().unwrap().to_string(),
            Err(why) => why,
        };
        assert_eq!(told, says, "{mine} {now}");
    }
}

// 200 alone is no sign of the bug where the app says with 200 that a session is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_page_with_the_status_of_the_bug_says_nothing() {
    const NOTHING: &str = "The server answered 200, which says nothing of the finding.";
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    for method in ["GET", "DELETE"] {
        fixture.shop_is(Shop::Answers(403, 200));
        let attack = fixture.capture(method, 1002, ALICE).await;
        let control = fixture.capture(method, 1001, ALICE).await;
        let id = fixture.finding(attack, control, json!([{ "status": 200 }]));
        let id = fixture.add(&token, id).await.unwrap();
        for (now, says) in [
            (Shop::Answers(403, 200), "Still there"),
            (Shop::SaysError, NOTHING),
            (Shop::LoginPage, NOTHING),
            (Shop::BackSoon, NOTHING),
            (Shop::Answers(403, 200), "Still there"),
        ] {
            fixture.shop_is(now);
            let told = match fixture.retest(None, id, "&once=true").await {
                Ok(told) => told["says"].as_str().unwrap().to_string(),
                Err(why) => why,
            };
            assert_eq!(told, says, "{method} {now:?}");
        }
    }
}

// Only what was there each time can be gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gone_is_said_only_of_what_was_reproduced() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    fixture.state.agents.set_mode(fixture.session, Mode::Any);
    let agent = Some(&*token);
    let not_reproduced = ("Reproduced 0 of 3", "not_reproduced");
    let gone = ("Gone (403)", "gone");
    let still = ("Still there", "still_there");
    for steps in [
        // The condition was of the moment: it never held again.
        vec![
            (agent, Shop::Repaired, not_reproduced),
            (None, Shop::Repaired, not_reproduced),
            (None, Shop::Repaired, not_reproduced),
        ],
        // One that shows now and then can stay away by chance.
        vec![
            (
                None,
                Shop::Sometimes,
                ("Still there, 1 of 3", "still_there"),
            ),
            (None, Shop::Repaired, not_reproduced),
            (None, Shop::Open, still),
            (None, Shop::Repaired, gone),
        ],
        // It was there when it was captured. What is gone stays gone.
        vec![
            (None, Shop::Repaired, gone),
            (None, Shop::Repaired, gone),
            (agent, Shop::Repaired, gone),
        ],
    ] {
        fixture.shop_is(Shop::Open);
        let id = fixture.add_the_bug(&token).await;
        for (token, shop, expected) in steps {
            fixture.shop_is(shop);
            let told = fixture.retest(token, id, "").await.unwrap();
            let told = (&told["says"], &told["result"]);
            assert_eq!(told, (&json!(expected.0), &json!(expected.1)), "{shop:?}");
        }
    }
}

// Another account can have the name since: the values say who it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_name_that_went_to_another_account_is_not_taken() {
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let mine = fixture.capture("GET", 1001, ALICE).await;
    fixture.save_sign_in(mine, "alice").await;
    let id = fixture.add_the_bug(&token).await;
    let rename = json!({ "from": "alice", "to": "alice2" });
    let (status, text) = fixture.call(None, "/api/sign-ins/rename", rename).await;
    assert_eq!(status, 200, "{text}");
    let bobs = fixture.capture("GET", 1002, BOB).await;
    fixture.save_sign_in(bobs, "alice").await;
    fixture.shop_is(Shop::Open);
    let told = fixture.retest(None, id, "").await.unwrap();
    assert_eq!(told["sign_in"], "alice2");
    assert!(fixture.seen().iter().all(|(.., cookie)| cookie == ALICE));
}

// A key that every client sends says nothing of who it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_name_that_went_to_another_account_is_not_taken_for_a_shared_cookie() {
    let shared = |who: &str| format!("{who}; device_id=3f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c");
    let (alice, newer, bob) = (shared(ALICE), shared("session=alice-2"), shared(BOB));
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    *fixture.toy.alice.lock().unwrap() = "session=";
    let attack = fixture.capture("GET", 1002, &alice).await;
    let control = fixture.capture("GET", 1001, &alice).await;
    fixture.save_sign_in(control, "alice").await;
    let shows = json!([{ "status": 200 }, { "text": "\"owner\":\"bob\"" }]);
    let id = fixture
        .add(&token, fixture.finding(attack, control, shows))
        .await
        .unwrap();
    let rename = json!({ "from": "alice", "to": "alice2" });
    let (status, text) = fixture.call(None, "/api/sign-ins/rename", rename).await;
    assert_eq!(status, 200, "{text}");
    let newer = fixture.capture("GET", 1001, &newer).await;
    fixture.save_sign_in(newer, "alice2").await;
    let bobs = fixture.capture("GET", 1002, &bob).await;
    fixture.save_sign_in(bobs, "alice").await;
    fixture.shop_is(Shop::Open);
    fixture.retest(None, id, "").await.unwrap();
    let sent = fixture.seen();
    assert!(
        sent.iter().all(|(.., cookie)| *cookie == alice),
        "it went out as bob"
    );
}

// A login can bring a cookie that the sign-in did not have, and the requests of
// the finding have it with the value of then. A visitor who has the cookie of the
// device alone is not who sent them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sign_in_that_got_one_cookie_more_is_still_the_one_of_a_finding() {
    const DEVICE: &str = "device_id=3f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c";
    let with = |session: &str, refresh: &str| {
        format!("{session}; {DEVICE}; refresh_token={refresh}d2b8e6053112233445566778")
    };
    let fixture = Fixture::start().await;
    let token = fixture.agent();
    let visitor = fixture.capture("GET", 1001, DEVICE).await;
    fixture.save_sign_in(visitor, "visitor").await;
    let saved = format!("{ALICE}; {DEVICE}");
    let saved = fixture.capture("GET", 1001, &saved).await;
    fixture.save_sign_in(saved, "alice").await;
    let old = with(ALICE, "1");
    let attack = fixture.capture("GET", 1002, &old).await;
    let control = fixture.capture("GET", 1001, &old).await;
    let shows = json!([{ "status": 200 }, { "text": "\"owner\":\"bob\"" }]);
    let finding = fixture.finding(attack, control, shows);
    let id = fixture.add(&token, finding).await.unwrap();

    let newest = "session=a11ce2c9d4e5f60718293a4b5c6d7e8f";
    for (session, refresh) in [(ALICE_AGAIN, "2"), (newest, "3")] {
        *fixture.toy.alice.lock().unwrap() = session;
        let now = with(session, refresh);
        let newer = fixture.capture("GET", 1001, &now).await;
        fixture.save_sign_in(newer, "alice").await;
        fixture.shop_is(Shop::Open);
        let told = fixture.retest(None, id, "").await.unwrap();
        assert!(fixture.seen().iter().all(|(.., cookie)| *cookie == now));
        assert_eq!(
            (&told["says"], &told["sign_in"]),
            (&json!("Still there"), &json!("alice"))
        );
    }
}

// A cache can have given what the next visitor does not get, or give the page of
// somebody else for a while: the app has not said that it is repaired.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_cache_gave_is_not_gone_by_one_request() {
    let fixture = Fixture::start().await;
    let agent = fixture.agent();
    let captured = "The captured answer came out of a cache, so one without the bug says \
                    nothing of the finding.";
    let now = "Each answer came out of a cache, so one without the bug says nothing of the \
               finding.";
    let can_be = "Each answer can come out of a cache, so one without the bug says nothing \
                  of the finding.";
    for (header, shop, says) in [
        (Some(("x-cache", "HIT")), Shop::Repaired, Err(captured)),
        (Some(("age", "31")), Shop::Repaired, Err(captured)),
        (
            Some(("cf-cache-status", "HIT")),
            Shop::Repaired,
            Err(captured),
        ),
        (Some(("x-cache", "HIT")), Shop::Open, Ok("Still there")),
        (Some(("x-cache", "MISS")), Shop::Repaired, Ok("Gone (403)")),
        (Some(("age", "0")), Shop::Repaired, Ok("Gone (403)")),
        (None, Shop::Repaired, Ok("Gone (403)")),
        (None, Shop::Copies("private", "x-cache: HIT"), Err(now)),
        // Most say nothing of themselves, and a copy can be younger than a second.
        (
            None,
            Shop::Copies("public, max-age=300", "x-a: b"),
            Err(can_be),
        ),
        (
            None,
            Shop::Copies("public, max-age=300", "age: 0"),
            Err(can_be),
        ),
        (
            None,
            Shop::Copies("public, max-age=300", "x-cache: MISS"),
            Ok("Gone (200)"),
        ),
        (
            None,
            Shop::Copies("private, max-age=300", "age: 0"),
            Ok("Gone (200)"),
        ),
    ] {
        let attack = fixture.browsed(1002, ALICE, Utc::now(), header).await;
        let control = fixture.browsed(1001, ALICE, Utc::now(), None).await;
        let shows = json!([{ "status": 200 }, { "text": "\"owner\":\"bob\"" }]);
        let finding = fixture.finding(attack, control, shows);
        let id = fixture.add(&agent, finding).await.unwrap();
        fixture.shop_is(shop);
        let told = fixture.retest(None, id, "").await;
        let told = told.map(|it| it["says"].as_str().unwrap().to_string());
        assert_eq!(
            told,
            says.map(str::to_string).map_err(str::to_string),
            "{header:?} {shop:?}"
        );
        assert_eq!(fixture.says(id).await, says.unwrap_or("Not checked"));
    }
}

// Its token of five minutes had ended, and "Signed out" is no answer while Sniper has
// the newest one of the account.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finding_from_before_is_checked_with_the_newest_token() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    let now = Utc::now();
    let ago = |minutes| now - chrono::Duration::minutes(minutes);
    let token = |at: DateTime<Utc>| {
        let at = at.timestamp();
        let claims = json!({ "sub": "alice", "iat": at, "exp": at + 300 }).to_string();
        let [head, claims] = [r#"{"alg":"HS256"}"#, &*claims].map(|it| URL_SAFE_NO_PAD.encode(it));
        format!("session={head}.{claims}.{claims}")
    };
    let (first, old, new) = (token(ago(30)), token(ago(20)), token(now));
    let fixture = Fixture::start().await;
    let agent = fixture.agent();
    let store = &fixture.state.session().await.store;
    let browsed = |id, cookie, minutes| fixture.browsed(id, cookie, ago(minutes), None);
    // Else somebody could have made it.
    let given = Some(("set-cookie", &*String::leak(old.clone())));
    fixture.browsed(1001, "", ago(20), given).await;
    let saved = browsed(1001, &first, 29).await;
    fixture.save_sign_in(saved, "alice").await;
    let (attack, control) = (browsed(1002, &old, 19).await, browsed(1001, &old, 18).await);
    let shows = json!([{ "status": 200 }, { "text": "\"owner\":\"bob\"" }]);
    let finding = fixture.finding(attack, control, shows.clone());
    let id = fixture.add(&agent, finding).await.unwrap();
    // That the token works at all can be what this one is about.
    let nobody = browsed(1001, "", 18).await;
    let finding = fixture.finding(attack, nobody, shows.clone());
    let of_the_token = fixture.add(&agent, finding).await.unwrap();
    // The server did not let it in where the control was captured.
    let refused = fixture.capture("GET", 1001, &old).await;
    let finding = fixture.finding(attack, refused, shows);
    let of_one_page = fixture.add(&agent, finding).await.unwrap();
    let newer = browsed(1001, &new, 1).await;
    fixture.save_sign_in(newer, "alice").await;

    *fixture.toy.alice.lock().unwrap() = String::leak(new.clone());
    for (shop, says) in [
        (Shop::Open, "Still there, with a newer token"),
        (Shop::Repaired, "Gone (403), with a newer token"),
    ] {
        fixture.shop_is(shop);
        let told = fixture.retest(None, id, "").await.unwrap();
        assert_eq!(
            (&told["says"], &told["sign_in"]),
            (&json!(says), &json!("alice"))
        );
        assert!(fixture.seen().iter().all(|(.., cookie)| *cookie == new));
    }
    fixture.shop_is(Shop::Open);
    for id in [of_the_token, of_one_page] {
        let told = fixture.retest(None, id, "").await.unwrap();
        let (says, sign_in) = (&told["says"], &told["sign_in"]);
        assert_eq!((says, sign_in), (&json!("Signed out"), &Value::Null));
    }
    assert!(fixture.seen().iter().all(|(.., cookie)| *cookie != new));

    // One more cookie, and nothing takes it by itself.
    let more = "pg_sid=5c6b7a8d9e0f1a2b3c4d5e6f";
    let more = browsed(1001, &format!("{}; {more}", token(now)), 0).await;
    *fixture.toy.alice.lock().unwrap() = "pg_sid=";
    let told = fixture.retest(None, id, "").await.unwrap();
    let number = store.get(more).await.unwrap().sequence;
    let says = format!(
        "Signed out. HTTP has a newer sign-in in #{number}: if it is alice's, update alice"
    );
    assert_eq!(
        (&told["says"], &told["result"]),
        (&json!(says), &json!("signed_out"))
    );
}

// The same once the account has newer values, which its browser gets by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_name_that_went_to_another_account_is_not_taken_for_an_older_token() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    let token = |sub: &str, at: u64| {
        let claims = json!({ "sub": sub, "iat": at, "exp": at + 300 }).to_string();
        let head = URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256"}"#);
        let claims = URL_SAFE_NO_PAD.encode(claims);
        format!("session={head}.{claims}.{claims}")
    };
    let (old, new) = (token("alice", 1_760_000_900), token("alice", 1_760_001_200));
    let theirs = token("bob", 1_760_001_200);
    let fixture = Fixture::start().await;
    let agent = fixture.agent();
    // The shop takes the old one and the new one.
    *fixture.toy.alice.lock().unwrap() = "session=";
    let attack = fixture.capture("GET", 1002, &old).await;
    let control = fixture.capture("GET", 1001, &old).await;
    fixture.save_sign_in(control, "alice").await;
    let shows = json!([{ "status": 200 }, { "text": "\"owner\":\"bob\"" }]);
    let finding = fixture.finding(attack, control, shows);
    let id = fixture.add(&agent, finding).await.unwrap();

    let newer = fixture.capture("GET", 1001, &new).await;
    fixture.save_sign_in(newer, "alice").await;
    let rename = json!({ "from": "alice", "to": "alice2" });
    let (status, text) = fixture.call(None, "/api/sign-ins/rename", rename).await;
    assert_eq!(status, 200, "{text}");
    let bobs = fixture.capture("GET", 1002, &theirs).await;
    fixture.save_sign_in(bobs, "alice").await;

    fixture.shop_is(Shop::Open);
    let told = fixture.retest(None, id, "").await.unwrap();
    let sent = || fixture.seen().into_iter().map(|(.., cookie)| cookie);
    assert!(sent().all(|cookie| cookie == new), "it went out as bob");
    assert_eq!(told["sign_in"], "alice2");

    // Alice's sign-in is gone, and the name is still no reason to be Bob.
    let remove = json!({ "name": "alice2" });
    let (status, text) = fixture.call(None, "/api/sign-ins/remove", remove).await;
    assert_eq!(status, 200, "{text}");
    fixture.shop_is(Shop::Open);
    let told = fixture.retest(None, id, "").await.unwrap();
    assert!(sent().all(|cookie| cookie == old), "it went out as bob");
    assert_eq!(told["sign_in"], Value::Null);
}
