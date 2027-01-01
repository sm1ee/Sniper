//! A finding that needs the requests before it: it has the run of a Sequence that
//! showed it, and Sniper runs that Sequence again to look whether it is still there.
//! Over the API, against a shop that answers what a test tells it to.
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::Response,
};
use serde_json::{json, Value};
use sniper::{
    agent::{Answer, AskState, Kind, Mode, What, RUN_HEADER},
    config::AppConfig,
    state::AppState,
};
use tokio::task::JoinHandle;
use uuid::Uuid;

/// Stands for a body that ends before its length.
const CUT: &str = "[cut]";

#[derive(Clone, Default)]
struct Says {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
}

fn says(status: u16, body: &str) -> Says {
    Says {
        status,
        body: body.to_string(),
        ..Default::default()
    }
}

#[derive(Default)]
struct Shop {
    /// What it answers, by the path.
    answers: Mutex<HashMap<String, Says>>,
    /// The method, the target and the body of each request.
    seen: Mutex<Vec<String>>,
}

async fn answer(
    State(shop): State<Arc<Shop>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let token = headers.get("authorization");
    let token = token.map(|it| it.to_str().unwrap()).unwrap_or_default();
    let body = String::from_utf8_lossy(&body);
    let line = format!("{method} {uri} {token} {body}");
    shop.seen.lock().unwrap().push(line.trim().to_string());
    let says = shop.answers.lock().unwrap().get(uri.path()).cloned();
    let says = says.unwrap_or(self::says(404, ""));
    let mut answer = Response::builder().status(StatusCode::from_u16(says.status).unwrap());
    for (name, value) in &says.headers {
        answer = answer.header(*name, value);
    }
    let body = match says.body.strip_suffix(CUT) {
        Some(begins) => {
            answer = answer.header("content-length", begins.len() + 100);
            let begins = Bytes::from(begins.to_string());
            let parts = [Ok(begins), Err(std::io::Error::other("cut"))];
            Body::from_stream(tokio_stream(parts))
        }
        None => Body::from(says.body),
    };
    answer.body(body).unwrap()
}

/// The parts one after the other, with time for the first to go out.
fn tokio_stream(
    parts: [Result<Bytes, std::io::Error>; 2],
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> {
    futures_util::stream::unfold(parts.into_iter(), |mut parts| async {
        let part = parts.next()?;
        if part.is_err() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Some((part, parts))
    })
}

struct Fixture {
    dir: PathBuf,
    api: String,
    host: String,
    shop: Arc<Shop>,
    state: Arc<AppState>,
    session: Uuid,
    servers: [JoinHandle<()>; 2],
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.servers.iter().for_each(JoinHandle::abort);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn serve(app: axum::Router) -> (String, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, server)
}

/// The last step reads the order of somebody else, once a visit was opened.
const OWNER: &str = r#"{"id":7,"owner":"bob"}"#;

impl Fixture {
    async fn start() -> Self {
        let shop = Arc::new(Shop::default());
        let routes = axum::Router::new()
            .fallback(axum::routing::any(answer))
            .with_state(shop.clone());
        let (host, shop_server) = serve(routes).await;
        let dir = std::env::temp_dir().join(format!("sniper-steps-{}", Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            data_dir: dir.clone(),
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 1_000,
            max_transaction_entries: 1_000,
            body_preview_bytes: 256 * 1024,
        });
        let state = Arc::new(state.unwrap());
        let (api, api_server) = serve(sniper::api::router(state.clone())).await;
        state.set_active_ui_addr(api.parse().unwrap()).await;
        let fixture = Self {
            session: state.session().await.id(),
            dir,
            api: format!("http://{api}"),
            host,
            shop,
            state,
            servers: [api_server, shop_server],
        };
        fixture.shop_says("/visit", says(200, r#"{"visit":"v-81273"}"#));
        fixture.shop_says("/cart", says(200, r#"{"cart":"c-5"}"#));
        fixture.shop_says("/orders/7", says(200, OWNER));
        fixture
    }

    fn shop_says(&self, path: &str, says: Says) {
        let mut answers = self.shop.answers.lock().unwrap();
        answers.insert(path.to_string(), says);
    }

    fn seen(&self) -> Vec<String> {
        std::mem::take(&mut self.shop.seen.lock().unwrap())
    }

    async fn ask(
        &self,
        method: Method,
        token: Option<&str>,
        path: &str,
        body: Option<Value>,
    ) -> (u16, String) {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut request = client.request(method, format!("{}{path}", self.api));
        if let Some(body) = body {
            request = request.json(&body);
        }
        if let Some(token) = token {
            request = request.header(RUN_HEADER, token);
        }
        let answer = request.send().await.unwrap();
        (answer.status().as_u16(), answer.text().await.unwrap())
    }

    async fn post(&self, path: &str, body: Value) -> (u16, String) {
        self.ask(Method::POST, None, path, Some(body)).await
    }

    async fn get(&self, path: &str) -> Value {
        let path = format!("{path}?session_id={}", self.session);
        let (status, text) = self.ask(Method::GET, None, &path, None).await;
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    }

    fn step(&self, line: &str, takes: &[(&str, &str)]) -> Value {
        let (method, path) = line.split_once(' ').unwrap();
        let rules = takes.iter().map(|(name, pattern)| {
            json!({ "variable_name": name, "source": "response_body", "pattern": pattern })
        });
        json!({
            "id": Uuid::new_v4(), "label": path,
            "request": {
                "scheme": "http", "host": self.host, "method": method, "path": path,
                "headers": [{ "name": "Host", "value": self.host }],
            },
            "extractions": rules.collect::<Vec<_>>(),
        })
    }

    /// Two reads and one step more, which no finding here is about.
    fn checkout(&self) -> Value {
        json!({
            "id": Uuid::new_v4(), "name": "Checkout", "session_id": self.session,
            "steps": [
                self.step("GET /visit", &[("visit", r#""visit":"([^"]+)"#)]),
                self.step("GET /orders/7?visit={{visit}}", &[("owner", r#""owner":"([^"]+)"#)]),
                self.step("GET /cart?of={{owner}}", &[]),
            ],
        })
    }

    async fn save(&self, sequence: &Value) {
        let (status, text) = self.post("/api/sequences", sequence.clone()).await;
        assert!(status < 300, "{text}");
    }

    /// Saves and runs it, and gives the rows of its steps.
    async fn run(&self, sequence: &Value) -> Vec<Uuid> {
        self.save(sequence).await;
        let path = format!("/api/sequences/{}/run", sequence["id"].as_str().unwrap());
        let own = json!({ "session_id": self.session });
        let (status, text) = self.post(&path, own).await;
        assert_eq!(status, 200, "{text}");
        self.seen();
        let run: Value = serde_json::from_str(&text).unwrap();
        let steps = run["step_results"].as_array().unwrap().iter();
        steps
            .filter_map(|it| id_of(&it["transaction_id"]))
            .collect()
    }

    async fn add(&self, token: Option<&str>, row: Uuid, more: Value) -> Result<Uuid, String> {
        let mut finding = json!({
            "session_id": self.session, "record_id": row, "severity": "high",
            "title": format!("Any order can be read {}", Uuid::new_v4()), "detail": "",
        });
        let own = finding.as_object_mut().unwrap();
        own.extend(more.as_object().unwrap().clone());
        let added = self.ask(Method::POST, token, "/api/findings", Some(finding));
        match added.await {
            (201, text) => {
                let added: Value = serde_json::from_str(&text).unwrap();
                Ok(id_of(&added["id"]).unwrap())
            }
            (_, text) => Err(text),
        }
    }

    /// A finding of the second step of a run of `sequence`.
    async fn found(&self, sequence: &Value) -> Uuid {
        let rows = self.run(sequence).await;
        let shows = json!({ "shows": [{ "text": r#""owner":"bob""# }] });
        self.add(None, rows[1], shows).await.unwrap()
    }

    async fn retest(&self, token: Option<&str>, id: Uuid, more: &str) -> Result<Value, String> {
        let session = self.session;
        let path = format!("/api/findings/{id}/retest?session_id={session}{more}");
        match self.ask(Method::POST, token, &path, Some(json!({}))).await {
            (200, text) => Ok(serde_json::from_str(&text).unwrap()),
            (_, text) => Err(text),
        }
    }

    async fn finding(&self, id: Uuid) -> Value {
        self.get(&format!("/api/findings/{id}")).await
    }

    async fn report(&self, id: Uuid) -> String {
        let session = self.session;
        let path = format!("/api/findings/report?ids={id}&session_id={session}");
        let (_, text) = self.ask(Method::GET, None, &path, None).await;
        serde_json::from_str(&text).unwrap()
    }

    async fn runs(&self) -> Vec<Value> {
        let runs = self.get("/api/sequence-runs").await;
        runs.as_array().unwrap().clone()
    }

    fn agent(&self) -> String {
        self.state.agents.begin(self.session, Kind::Claude).0
    }

    /// Answers the card that comes up, and gives its title and its detail.
    async fn answer(&self, answer: Answer) -> (String, String) {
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
                    assert!(self.state.agents.answer(self.session, item.id, answer));
                    return (title, detail);
                }
            }
            let change = tokio::time::timeout(Duration::from_secs(30), changed.changed());
            change.await.expect("a card comes up").unwrap();
        }
    }
}

fn id_of(value: &Value) -> Option<Uuid> {
    value.as_str().map(|it| it.parse().unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finding_of_a_step_is_checked_by_its_sequence() {
    let it = Fixture::start().await;
    let sequence = it.checkout();
    let rows = it.run(&sequence).await;
    let shows = json!({ "shows": [{ "text": r#""owner":"bob""# }] });
    let id = it.add(None, rows[1], shows).await.unwrap();
    let finding = it.finding(id).await;
    let steps = &finding["steps"];
    assert_eq!(steps["sequence_id"], sequence["id"], "{finding}");
    assert_eq!(steps["sequence"], "Checkout");
    assert_eq!(steps["step_id"], sequence["steps"][1]["id"]);
    let before = json!([{
        "step_id": sequence["steps"][0]["id"], "record_id": rows[0], "takes": ["visit"],
    }]);
    assert_eq!(steps["before"], before);
    // A version that does not know the steps would send the last request alone.
    assert_eq!(finding.get("check"), None);

    // As it is saved now, and no further than the step of the finding.
    let mut sequence = sequence;
    sequence["steps"][1]["request"]["path"] = json!("/orders/7?again=1&visit={{visit}}");
    it.save(&sequence).await;
    let told = it.retest(None, id, "").await.unwrap();
    assert_eq!(
        (&told["says"], &told["sent"]),
        (&json!("Still there"), &json!(2))
    );
    let sent = ["GET /visit", "GET /orders/7?again=1&visit=v-81273"];
    assert_eq!(it.seen(), sent);
    let runs = it.runs().await;
    assert_eq!((runs.len(), &runs[0]["step_count"]), (2, &json!(2)));
    let last = it.finding(id).await["steps"]["last"].clone();
    assert_eq!(last["says"], "Still there");
    assert_eq!(last["before"].as_array().unwrap().len(), 1);

    // No control says that the rest of the app is as it was.
    for (status, says_now) in [(403, "Not shown now (403)"), (200, "Not shown now (200)")] {
        it.shop_says("/orders/7", says(status, "{}"));
        let told = it.retest(None, id, "").await.unwrap();
        assert_eq!(told["says"], says_now);
        assert_eq!(told["result"], "not_reproduced");
    }
    it.shop_says("/orders/7", says(200, OWNER));
    let told = it.retest(None, id, "").await.unwrap();
    assert_eq!(told["says"], "Still there");
}

/// What stands in `Host` is sent, and is not where a request goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_with_another_host_in_it_goes_where_it_went() {
    let it = Fixture::start().await;
    let mut sequence = it.checkout();
    let step = &mut sequence["steps"][1];
    let port = it.host.split_once(':').unwrap().1;
    step["target"] = json!({ "scheme": "http", "host": "127.0.0.1", "port": port });
    step["request"]["host"] = json!("shop.example.com");
    step["request"]["headers"][0]["value"] = json!("shop.example.com");
    let id = it.found(&sequence).await;
    assert_eq!(
        it.retest(None, id, "").await.unwrap()["says"],
        "Still there"
    );
    sequence["steps"][1]["target"]["port"] = json!("1");
    it.save(&sequence).await;
    let told = it.retest(None, id, "").await.unwrap_err();
    assert_eq!(told, "The step of this finding goes to another host now.");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finding_can_have_its_steps_and_no_retest() {
    let it = Fixture::start().await;
    let rows = it.run(&it.checkout()).await;
    let id = it.add(None, rows[1], json!({})).await.unwrap();
    assert_eq!(it.finding(id).await["steps"]["sequence"], "Checkout");
    let told = it.retest(None, id, "").await.unwrap_err();
    assert_eq!(told, "This finding does not say what shows it.");
    assert!(it.seen().is_empty());

    // The first step alone, and what the answer does not have.
    let shows = |text: &str| json!({ "shows": [{ "text": text }] });
    let id = it.add(None, rows[0], json!({})).await.unwrap();
    assert_eq!(it.finding(id).await.get("steps"), None);
    let told = it.add(None, rows[0], shows("v-81273")).await.unwrap_err();
    let why = "No Sequence has sent this request behind another one, so say with a control \
               request what shows the bug, or neither.";
    assert_eq!(told, why);
    let told = it.add(None, rows[1], shows("alice")).await.unwrap_err();
    assert!(
        told.starts_with("The response of the request does not show this."),
        "{told}"
    );

    // With a control it is one request, as today.
    let control = it.run(&it.checkout()).await[1];
    it.shop_says("/orders/7", says(403, ""));
    let refused = it.run(&it.checkout()).await[1];
    let mut asked = shows("bob");
    asked["control_id"] = json!(refused);
    let id = it.add(None, control, asked).await.unwrap();
    let finding = it.finding(id).await;
    assert_eq!(finding.get("steps"), None);
    assert_eq!(finding["check"]["control_id"], json!(refused));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_that_can_change_something_asks_the_person_first() {
    let it = Fixture::start().await;
    let mut sequence = it.checkout();
    sequence["steps"][0]["request"]["method"] = json!("POST");
    let id = it.found(&sequence).await;
    let why = it.retest(None, id, "").await.unwrap_err();
    let host = &it.host;
    let asks = format!(
        "POST can change something each time it is sent:\n1. POST http://{host}/visit\n\
         2. GET http://{host}/orders/7?visit={{{{visit}}}}\nConfirm that it goes out once more."
    );
    assert_eq!(why, asks);
    let token = it.agent();
    it.state.agents.set_mode(it.session, Mode::Any);
    let why = it.retest(Some(&token), id, "&once=true").await.unwrap_err();
    let only = "POST can change something each time it is sent, so only the person sends it again.";
    assert_eq!(why, only);
    assert!(it.seen().is_empty());

    let told = it.retest(None, id, "&once=true").await.unwrap();
    assert_eq!(told["says"], "Still there");
    assert_eq!(it.seen(), ["POST /visit", "GET /orders/7?visit=v-81273"]);
}

/// The person reads which requests go out, and somebody can save the Sequence meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_steps_that_the_person_was_shown_go_out() {
    let it = Fixture::start().await;
    let mut sequence = it.checkout();
    sequence["steps"][0]["request"]["method"] = json!("POST");
    let id = it.found(&sequence).await;
    let retest = async |more: &str| {
        let path = format!("/api/findings/{id}/retest?session_id={}{more}", it.session);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let answer = client
            .post(format!("{}{path}", it.api))
            .send()
            .await
            .unwrap();
        let shown = answer.headers().get("x-sniper-steps").cloned();
        let shown = shown.map(|it| it.to_str().unwrap().to_string());
        (
            answer.status().as_u16(),
            shown,
            answer.text().await.unwrap(),
        )
    };
    let (status, first, _) = retest("").await;
    assert_eq!(status, 422);
    let first = first.expect("it says which steps it lists");

    // The method and the address alone do not tell what a request does.
    let body = json!({ "body": "all=1" });
    let request = sequence["steps"][0]["request"].as_object_mut().unwrap();
    request.extend(body.as_object().unwrap().clone());
    it.save(&sequence).await;
    let (status, now, why) = retest(&format!("&once=true&steps={first}")).await;
    assert_eq!(status, 422, "{why}");
    assert!(why.contains("Confirm that it goes out once more."), "{why}");
    assert!(it.seen().is_empty());

    let now = now.unwrap();
    assert_ne!(now, first);
    let (status, _, told) = retest(&format!("&once=true&steps={now}")).await;
    assert_eq!(status, 200, "{told}");
    assert_eq!(it.seen().len(), 2);
}

/// The bug needs that step, so an answer without it is no news of the bug.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sequence_without_a_step_of_the_finding_says_nothing_of_it() {
    let it = Fixture::start().await;
    let mut sequence = it.checkout();
    sequence["steps"][1]["request"]["path"] = json!("/orders/7");
    let id = it.found(&sequence).await;
    it.retest(None, id, "").await.unwrap();
    let steps = sequence["steps"].as_array_mut().unwrap();
    let first = steps.remove(0);
    it.save(&sequence).await;
    // It needs that one no more.
    let told = it.retest(None, id, "").await.unwrap();
    assert_eq!(told["says"], "Still there");

    it.shop_says("/orders/7", says(200, "{}"));
    let why = "The sequence no longer has step 1 of this finding before it. This says nothing \
               of the finding.";
    assert_eq!(it.retest(None, id, "").await.unwrap_err(), why);
    let steps = sequence["steps"].as_array_mut().unwrap();
    steps.insert(1, first);
    it.save(&sequence).await;
    assert_eq!(it.retest(None, id, "").await.unwrap_err(), why);
    assert_eq!(it.finding(id).await["steps"]["last"]["says"], "Still there");
}

/// Each of these is another answer than the bug, and none of them says that it is
/// not there. What was known stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_that_says_nothing_leaves_what_was_known() {
    let it = Fixture::start().await;
    let id = it.found(&it.checkout()).await;
    it.retest(None, id, "").await.unwrap();
    let hit = |status: u16| Says {
        headers: vec![("x-cache", "HIT".to_string()), ("age", "60".to_string())],
        ..says(status, "{}")
    };
    let visit = says(200, r#"{"visit":"v-81273"}"#);
    for (at, answer, why) in [
        ("/visit", says(401, ""), "step 1 of 2"),
        ("/visit", says(200, "{}"), "step 1 of 2"),
        (
            "/visit",
            says(201, r#"{"visit":"v-81273"}"#),
            "Step 1 was answered 201, and 200 when the finding was made",
        ),
        ("/orders/7", says(503, ""), "The server answered 503"),
        ("/orders/7", says(500, ""), "The server answered 500"),
        ("/orders/7", says(429, ""), "The server answered 429"),
        (
            "/orders/7",
            says(200, "{\"id\":7,[cut]"),
            "did not come whole",
        ),
        ("/orders/7", hit(200), "out of a cache"),
    ] {
        it.shop_says(at, answer);
        let told = it.retest(None, id, "").await;
        let told = told.expect_err(why);
        assert!(told.contains(why), "{told}");
        assert!(told.contains("says nothing of the finding"), "{told}");
        assert_eq!(it.finding(id).await["steps"]["last"]["says"], "Still there");
        it.shop_says("/visit", visit.clone());
        it.shop_says("/orders/7", says(200, OWNER));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_that_looks_signed_out_is_told_as_that() {
    let it = Fixture::start().await;
    let mut sequence = it.checkout();
    let token = json!({ "name": "Authorization", "value": "Bearer {{visit}}" });
    let headers = &mut sequence["steps"][1]["request"]["headers"];
    headers.as_array_mut().unwrap().push(token);
    let id = it.found(&sequence).await;
    let page = says(200, r#"<form><input name="p" type="password"></form>"#);
    for answer in [says(401, ""), page] {
        it.shop_says("/orders/7", answer);
        let told = it.retest(None, id, "").await.unwrap();
        assert_eq!(told["says"], "Signed out");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_sequence_has_become_can_refuse_it() {
    let it = Fixture::start().await;
    let sequence = it.checkout();
    let id = it.found(&sequence).await;
    let changed = |change: &dyn Fn(&mut Value)| {
        let mut sequence = sequence.clone();
        change(&mut sequence);
        sequence
    };
    let request = |name: &'static str, value: Value| {
        move |it: &mut Value| it["steps"][1]["request"][name] = value.clone()
    };
    let elsewhere = json!([{ "name": "Host", "value": "shop.example.com" }]);
    for (now, why) in [
        (
            changed(&|it| drop(it["steps"].as_array_mut().unwrap().remove(1))),
            "The sequence “Checkout” no longer has the step of this finding.",
        ),
        (
            changed(&request("method", json!("HEAD"))),
            "The step of this finding is another request now: HEAD, and it was GET.",
        ),
        (
            changed(&request("headers", elsewhere)),
            "The step of this finding goes to another host now.",
        ),
        (
            changed(&|it| it["steps"][0]["extractions"] = json!([])),
            "Step 2 takes {{visit}} from no step before it.",
        ),
    ] {
        it.save(&now).await;
        let mut now = now;
        // It is of the sequence still where a later step sets it.
        if why.contains("{{visit}}") {
            now["steps"][2]["extractions"] = sequence["steps"][0]["extractions"].clone();
            it.save(&now).await;
        }
        assert_eq!(it.retest(None, id, "").await.unwrap_err(), why);
        assert!(it.seen().is_empty(), "{why}");
    }
    it.save(&sequence).await;

    let scope = |blocks: bool| {
        json!({
            "session_id": it.session, "scope_patterns": ["shop.example.com"],
            "block_out_of_scope": blocks,
        })
    };
    it.post("/api/runtime", scope(true)).await;
    let told = it.retest(None, id, "").await.unwrap_err();
    assert!(told.contains("out of scope"), "{told}");
    assert!(it.seen().is_empty());
    it.post("/api/runtime", scope(false)).await;

    let path = format!(
        "/api/sequences/{}?session_id={}",
        sequence["id"].as_str().unwrap(),
        it.session
    );
    it.ask(Method::DELETE, None, &path, None).await;
    let told = it.retest(None, id, "").await.unwrap_err();
    assert_eq!(told, "The sequence “Checkout” of this finding is gone.");
    assert!(it.seen().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_card_of_the_agent_names_every_request() {
    let it = Fixture::start().await;
    let sequence = it.checkout();
    let id = it.found(&sequence).await;
    let token = it.agent();
    let (told, (title, detail)) =
        tokio::join!(it.retest(Some(&token), id, ""), it.answer(Answer::Send));
    assert_eq!(told.unwrap()["says"], "Reproduced 1 of 1");
    assert!(
        title.starts_with("Send 2 requests to check “Any order"),
        "{title}"
    );
    let host = &it.host;
    for line in [
        format!("1. GET http://{host}/visit"),
        format!("2. GET http://{host}/orders/7?visit={{{{visit}}}}"),
    ] {
        assert!(detail.contains(&line), "{detail}");
    }
    assert!(!detail.contains("/cart"), "{detail}");
    assert_eq!(it.seen().len(), 2);

    // What the card showed is what goes out.
    let mut changed = sequence.clone();
    changed["steps"][0]["request"]["path"] = json!("/visit?admin=1");
    let lock = it.state.session_operation_lock(it.session).await;
    let held = lock.lock().await;
    let before = Arc::strong_count(&lock);
    let (told, ()) = tokio::join!(it.retest(Some(&token), id, ""), async {
        it.answer(Answer::Send).await;
        let waits = async {
            while Arc::strong_count(&lock) == before {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let waited = tokio::time::timeout(Duration::from_secs(30), waits).await;
        waited.expect("the call waits for the session");
        let session = it.state.session().await;
        let definition = serde_json::from_value(changed).unwrap();
        session.sequence.upsert_definition(definition).await;
        drop(held);
    });
    let why = "It changed while the person looked at it. Ask again.";
    assert_eq!(told.unwrap_err(), why);
    assert!(it.seen().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_rows_of_the_steps_are_kept_and_there_after_a_restart() {
    let it = Fixture::start().await;
    let id = it.found(&it.checkout()).await;
    it.retest(None, id, "").await.unwrap();
    let finding = it.finding(id).await;
    let steps = &finding["steps"];
    let kept = [
        &finding["record_id"],
        &steps["before"][0]["record_id"],
        &steps["last"]["attack_id"],
        &steps["last"]["before"][0],
    ];
    let session = it.state.session().await;
    let needed = session.scanner.needed_requests().await;
    for row in kept {
        assert!(needed.contains(&id_of(row).unwrap()), "{finding}");
    }
    assert_eq!(needed.len(), 4);
    session.persist().await.unwrap();
    let loaded = it.state.sessions.load_context(session.id()).unwrap();
    let [was, now] = [&session, &loaded].map(|it| it.scanner.get(id));
    assert_eq!(json!(was.await.unwrap()), json!(now.await.unwrap()));

    // Hidden or edited, it is the same finding.
    let own = json!({ "session_id": it.session, "id": id, "severity": "low" });
    assert_eq!(it.post("/api/findings/edit", own).await.0, 200);
    let own = json!({ "session_id": it.session, "ids": [id], "hidden": true });
    assert_eq!(it.post("/api/findings/hide", own).await.0, 200);
    let own = json!({ "session_id": it.session });
    let (status, text) = it.post("/api/findings/rescan", own).await;
    assert!(status < 300, "{text}");
    assert_eq!(it.finding(id).await["steps"], *steps);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_command_line_adds_it_without_a_control() {
    let it = Fixture::start().await;
    let rows = it.run(&it.checkout()).await;
    let run = async |args: &[&str]| {
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
            .env("SNIPER_DATA_DIR", &it.dir)
            .env_remove("SNIPER_API_ADDR")
            .args(["--output", "compact", "--api", &it.api, "findings", "--yes"])
            .args(args)
            .output();
        let output = output.await.unwrap();
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let row = rows[1].to_string();
    let add = [
        "add",
        "--record",
        &row,
        "--title",
        "Orders",
        "--severity",
        "high",
        "--detail",
        "Any",
    ];
    let shows = ["--shows", r#"{"text":"\"owner\":\"bob\""}"#];
    let added = run(&[&add[..], &shows[..]].concat()).await;
    let id = added["id"].as_str().expect("it is added").to_string();
    let told = run(&["retest", "--id", &id]).await;
    assert_eq!(told["says"], "Still there", "{told}");
    let read = run(&["get", "--id", &id]).await;
    assert_eq!(read["steps"]["last"]["says"], "Still there", "{read}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_window_is_told_what_a_finding_would_have() {
    let it = Fixture::start().await;
    let rows = it.run(&it.checkout()).await;
    let asked = async |row: Uuid| {
        let session = it.session;
        let path = format!("/api/findings/steps?record_id={row}&session_id={session}");
        let (status, text) = it.ask(Method::GET, None, &path, None).await;
        assert_eq!(status, 200, "{text}");
        serde_json::from_str::<Value>(&text).unwrap()
    };
    assert_eq!(asked(rows[0]).await, Value::Null);
    let has = json!({ "sequence": "Checkout", "requests": 3 });
    assert_eq!(asked(rows[2]).await, has);
}

/// A report goes to other people, and a step before is often a sign-in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_report_has_each_step_and_none_of_its_secrets() {
    let it = Fixture::start().await;
    // It says it again where no name tells what it is.
    let (password, token) = ("correct-horse-battery", "tok5f2a9c1b7e3d4a68");
    let signed_in = format!(r#"{{"access_token":"{token}","hello":"alice"}}"#);
    it.shop_says("/login", says(200, &signed_in));
    it.shop_says("/reset/9f8e7d6c5b4a39281706f5e4", says(200, "{}"));
    let echo = format!(r#"{{"owner":"bob","you":"{token}","typed":"{password}"}}"#);
    it.shop_says(&format!("/orders/{token}"), says(200, &echo));
    let takes = [("session", r#""access_token":"([^"]+)"#)];
    let login = |body: String, kind: &str| {
        let mut step = it.step("POST /login", &takes);
        step["request"]["body"] = json!(body);
        let kind = json!({ "name": "Content-Type", "value": kind });
        let headers = &mut step["request"]["headers"];
        headers.as_array_mut().unwrap().push(kind);
        step
    };
    let json_body = format!(r#"{{"user":"alice","password":"{password}"}}"#);
    let multipart = format!(
        "--b\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\n{password}\r\n--b--\r\n"
    );
    let mut basic = it.step("GET /login", &takes);
    // alice:correct-horse-battery
    let key = "YWxpY2U6Y29ycmVjdC1ob3JzZS1iYXR0ZXJ5";
    let header = json!({ "name": "Authorization", "value": format!("Basic {key}") });
    basic["request"]["headers"]
        .as_array_mut()
        .unwrap()
        .push(header);
    let form = "application/x-www-form-urlencoded";
    for (which, first) in [
        login(json_body, "application/json"),
        login(format!("user=alice&password={password}"), form),
        login(multipart, "multipart/form-data; boundary=b"),
        basic,
        it.step("GET /reset/9f8e7d6c5b4a39281706f5e4", &[]),
    ]
    .into_iter()
    .enumerate()
    {
        let mut last = it.step(&format!("POST /orders/{token}"), &[]);
        last["request"]["body"] = json!(format!("q={token}&note={password}"));
        let kind = json!({ "name": "Content-Type", "value": form });
        last["request"]["headers"]
            .as_array_mut()
            .unwrap()
            .push(kind);
        let sequence = json!({
            "id": Uuid::new_v4(), "name": "Checkout", "session_id": it.session,
            "steps": [first, it.step("GET /visit", &[]), last],
        });
        let rows = it.run(&sequence).await;
        assert_eq!(rows.len(), 3);
        let detail = json!({ "detail": format!("The order of {token} and {password}.") });
        let id = it.add(None, rows[2], detail).await.unwrap();
        let report = it.report(id).await;
        for at in [
            "1. Send this request",
            "2. Send this request",
            "3. Send this request",
        ] {
            assert!(report.contains(at), "{report}");
        }
        assert!(report.contains("4. The response"), "{report}");
        assert!(
            !report.contains("9f8e7d6c5b4a39281706f5e4"),
            "{which}: {report}"
        );
        assert!(!report.contains(key), "{which}: {report}");
        // The last one has no step that told what these two are.
        if which < 4 {
            assert!(!report.contains(password), "{which}: {report}");
            assert!(!report.contains(token), "{which}: {report}");
            assert!(
                report.contains("It gets 200. Take `session` from the answer."),
                "{report}"
            );
        }
        assert!(report.contains("It gets 200.\n"), "{report}");
    }
}

/// The report says the names of the values that a step takes, and the next one can send
/// such a value where no name tells what it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_report_has_no_value_that_its_name_in_the_sequence_or_in_the_answer_tells() {
    let it = Fixture::start().await;
    let (long, short) = ("9d8c7b6a5f4e3d2c1b0a", "482913");
    for (name, answer, value) in [
        ("token", format!(r#"{{"d":"{long}"}}"#), long),
        ("session", format!(r#"{{"d":"{long}"}}"#), long),
        ("otp", format!(r#"{{"d":"{short}"}}"#), short),
        ("x", format!(r#"{{"access_token":"{short}"}}"#), short),
        ("x", format!(r#"{{"otp":"{short}"}}"#), short),
    ] {
        it.shop_says("/visit", says(200, &answer));
        it.shop_says(&format!("/go/{value}"), says(200, "{}"));
        let takes = [(name, r#":"([^"]+)"#)];
        let sequence = json!({
            "id": Uuid::new_v4(), "name": "Checkout", "session_id": it.session,
            "steps": [it.step("GET /visit", &takes), it.step(&format!("GET /go/{{{{{name}}}}}"), &[])],
        });
        let rows = it.run(&sequence).await;
        let id = it.add(None, rows[1], json!({})).await.unwrap();
        let report = it.report(id).await;
        assert!(report.contains("GET /go/[hidden]"), "{name}: {report}");
        assert!(!report.contains(value), "{name}: {report}");
    }

    // What no name tells is part of the bug.
    it.shop_says("/visit", says(200, r#"{"order":"1002-88134"}"#));
    it.shop_says("/go/1002-88134", says(200, "{}"));
    let takes = [("order", r#""order":"([^"]+)"#)];
    let sequence = json!({
        "id": Uuid::new_v4(), "name": "Checkout", "session_id": it.session,
        "steps": [it.step("GET /visit", &takes), it.step("GET /go/{{order}}", &[])],
    });
    let rows = it.run(&sequence).await;
    let id = it.add(None, rows[1], json!({})).await.unwrap();
    assert!(it.report(id).await.contains("GET /go/1002-88134"));
}

/// PHP writes `\/` in its JSON, the next address has it encoded, and the page with entities.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_report_has_no_value_of_a_step_in_another_spelling() {
    let it = Fixture::start().await;
    let answer = r#"{"access_token":"tk5f2a\/9c1b+7e3d4a68=="}"#;
    it.shop_says("/visit", says(200, answer));
    let page = "<a href='/in?u=tk5f2a%2f9c1b%2b7e3d4a68%3d%3d'>tk5f2a&#x2F;9c1b&#43;7e3d4a68==</a>";
    it.shop_says("/go", says(200, page));
    let encoded = "tk5f2a%2F9c1b%2B7e3d4a68%3D%3D";
    let twice = encoded.replace('%', "%25");
    let mut go = it.step(&format!("GET /go?q={encoded}&to=%2Fin%3Fu%3D{twice}"), &[]);
    let referer =
        json!({ "name": "Referer", "value": format!("http://{}/a/{encoded}/b", it.host) });
    let headers = &mut go["request"]["headers"];
    headers.as_array_mut().unwrap().push(referer);
    let sequence = json!({
        "id": Uuid::new_v4(), "name": "Checkout", "session_id": it.session,
        "steps": [it.step("GET /visit", &[]), go],
    });
    let rows = it.run(&sequence).await;
    let id = it.add(None, rows[1], json!({})).await.unwrap();
    let report = it.report(id).await;
    assert!(!report.contains("7e3d4a68"), "{report}");
    for shown in [
        "GET /go?q=[hidden]&to=",
        "/a/[hidden]/b",
        "u=[hidden]'>[hidden]</a>",
    ] {
        assert!(report.contains(shown), "{shown}: {report}");
    }
}
