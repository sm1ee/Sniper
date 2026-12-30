//! Sniper gets the scripts that a captured script names and that nobody loaded,
//! and the source maps: over the API, from a shop whose admin screen is in files
//! of its own.
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use serde_json::{json, Value};
use sniper::{
    agent::{Answer, AskState, Kind, Mode, What, RUN_HEADER},
    config::AppConfig,
    state::AppState,
};
use tokio::task::JoinHandle;
use uuid::Uuid;

const COOKIE: &str = "session=a11ce0a7d2b8e6053112233445566778";
const JS: &str = "text/javascript";
/// The end of a script that has its map inside, so that none is asked for.
const HAS_ITS_MAP: &str = "\n//# sourceMappingURL=data:application/json,{}";

/// How the shop answers for a script that its first one names.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shop {
    Open,
    /// Every path has the start page.
    StartPage,
    /// From the second script on.
    Busy,
    Gone,
}

#[derive(Clone, Debug)]
struct Seen {
    at: Instant,
    line: String,
    headers: HeaderMap,
}

impl Seen {
    fn header(&self, name: &str) -> &str {
        let value = self.headers.get(name).map(|it| it.to_str().unwrap());
        value.unwrap_or_default()
    }
}

struct Toy {
    now: Mutex<Shop>,
    first: Mutex<String>,
    /// What the shop has beside that, by its path: its type and its text.
    files: Mutex<HashMap<String, (String, String)>>,
    seen: Mutex<Vec<Seen>>,
    /// An answer waits for as long as a test holds it.
    gate: tokio::sync::Mutex<()>,
}

async fn shop(
    State(toy): State<Arc<Toy>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let path = uri.path().to_string();
    let first = path == "/assets/index.js";
    let so_far = {
        let mut seen = toy.seen.lock().unwrap();
        let line = format!("{method} {uri}");
        let at = Instant::now();
        seen.push(Seen { at, line, headers });
        seen.len()
    };
    drop(toy.gate.lock().await);
    let script = |text: String| ([("content-type", JS)], text).into_response();
    if let Some((kind, text)) = toy.files.lock().unwrap().get(&path).cloned() {
        return ([("content-type", kind)], text).into_response();
    }
    let now = *toy.now.lock().unwrap();
    match now {
        _ if path.ends_with(".map") => StatusCode::NOT_FOUND.into_response(),
        _ if first => script(toy.first.lock().unwrap().clone()),
        _ if path == "/account" => {
            let page = toy.first.lock().unwrap().clone();
            ([("content-type", "text/html")], page).into_response()
        }
        Shop::StartPage => ([("content-type", "text/html")], "<title>Shop</title>").into_response(),
        Shop::Busy if so_far > 1 => StatusCode::TOO_MANY_REQUESTS.into_response(),
        Shop::Gone => StatusCode::NOT_FOUND.into_response(),
        _ if path.ends_with("/moved.js") => {
            (StatusCode::FOUND, [("location", "/assets/elsewhere.js")]).into_response()
        }
        _ => {
            let name = path.rsplit('/').next().unwrap().trim_end_matches(".js");
            script(format!(r#"get("/api/v1/{name}/list"){HAS_ITS_MAP}"#))
        }
    }
}

struct Fixture {
    dir: PathBuf,
    api: String,
    shop: String,
    /// The same shop at another origin, for its scripts.
    files: String,
    toy: Arc<Toy>,
    state: Arc<AppState>,
    session: Uuid,
    servers: Vec<JoinHandle<()>>,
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
            first: Mutex::default(),
            files: Mutex::default(),
            seen: Mutex::default(),
            gate: Default::default(),
        });
        let routes = axum::Router::new().fallback(shop).with_state(toy.clone());
        let (shop, shop_server) = serve(routes.clone()).await;
        let (files, files_server) = serve(routes).await;
        let dir = std::env::temp_dir().join(format!("sniper-scripts-{}", Uuid::new_v4()));
        let state = Arc::new(AppState::new(config(&dir)).unwrap());
        let (api, api_server) = serve(sniper::api::router(state.clone())).await;
        state.set_active_ui_addr(api.parse().unwrap()).await;
        Self {
            session: state.session().await.id(),
            dir,
            api: format!("http://{api}"),
            shop,
            files,
            toy,
            state,
            servers: vec![api_server, shop_server, files_server],
        }
    }

    /// Has the first script of the shop in HTTP, with this text in it.
    async fn capture(&self, text: &str) {
        self.capture_with(text, HAS_ITS_MAP).await;
    }

    async fn capture_with(&self, text: &str, end: &str) {
        let text = &format!("{text}{end}");
        let page = format!("http://{}/account/orders", self.shop);
        let headers = [("If-None-Match", "\"4c1f\""), ("Referer", &page)];
        self.capture_at("/assets/index.js", text, &headers).await;
    }

    async fn capture_at(&self, path: &str, text: &str, headers: &[(&str, &str)]) {
        *self.toy.first.lock().unwrap() = text.to_string();
        let shop = &self.shop;
        let of_all = [
            ("Host", &**shop),
            ("User-Agent", "Shop/1.0"),
            ("Cookie", COOKIE),
            ("Authorization", "Bearer 0a1b2c3d4e5f60718293a4b5c6d7e8f9"),
        ];
        let headers = of_all.iter().chain(headers);
        let headers = headers.map(|(name, value)| json!({ "name": name, "value": value }));
        let request = json!({
            "session_id": self.session,
            "request": {
                "scheme": "http", "host": shop, "method": "GET", "path": path,
                "headers": headers.collect::<Vec<_>>(),
            },
        });
        let (status, text) = self.call(None, "/api/replay/send", request).await;
        assert_eq!(status, 200, "{text}");
        self.toy.seen.lock().unwrap().clear();
    }

    /// The same with these scripts named in it.
    async fn capture_names(&self, names: &[&str]) {
        let names = names.iter().map(|name| format!("import(\"{name}\");"));
        self.capture(&names.collect::<String>()).await;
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

    async fn get(&self, token: Option<&str>) -> Result<Value, String> {
        let body = json!({ "session_id": self.session });
        match self
            .call(token, "/api/target/service-map/get-scripts", body)
            .await
        {
            (200, text) => Ok(serde_json::from_str(&text).unwrap()),
            (_, text) => Err(text),
        }
    }

    async fn left(&self) -> Value {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let path = "/api/target/service-map/get-scripts";
        let url = format!("{}{path}?session_id={}", self.api, self.session);
        client.get(url).send().await.unwrap().json().await.unwrap()
    }

    async fn says(&self) -> String {
        self.get(None).await.unwrap()["says"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn list(&self) -> Value {
        let list = sniper::not_called::read(&*self.state.session().await).await;
        serde_json::to_value(list).unwrap()
    }

    /// The scripts that the list names, without the address of the shop.
    async fn named(&self) -> Vec<String> {
        self.missing("scripts").await
    }

    async fn missing(&self, what: &str) -> Vec<String> {
        let list = self.list().await;
        let scripts = list[what].as_array().cloned().unwrap_or_default();
        let shop = format!("http://{}", self.shop);
        let url = |it: &Value| it["url"].as_str().unwrap().replace(&shop, "");
        scripts.iter().map(url).collect()
    }

    fn seen(&self) -> Vec<Seen> {
        self.toy.seen.lock().unwrap().clone()
    }

    fn lines(&self) -> Vec<String> {
        self.seen().into_iter().map(|it| it.line).collect()
    }

    fn shop_is(&self, shop: Shop) {
        *self.toy.now.lock().unwrap() = shop;
    }

    async fn scope(&self, include: &[&str], exclude: &[&str]) {
        let session = self.state.session().await;
        let scope = json!({ "scope_patterns": include, "excluded_scope_patterns": exclude });
        let scope = serde_json::from_value(scope).unwrap();
        session.runtime.update(scope).await.unwrap();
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
}

async fn until(is_so: impl Fn() -> bool) {
    let waits = async {
        while !is_so() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(30), waits);
    waited.await.expect("what is waited for comes");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_scripts_that_a_script_names_are_got_once() {
    let fixture = Fixture::start().await;
    let list = r#"const __vite__mapDeps=(i,m=__vite__mapDeps,d=(m.f||(m.f=["assets/admin.js","assets/admin.css","assets/billing.js"])))=>i.map(i=>d[i]);
        x(()=>import("./admin.js?v=2"),__vite__mapDeps([0,1,2]));import("./admin.js");import("./index.js?v=3");get("/api/v1/me")"#;
    fixture.capture(list).await;
    let named = ["/assets/admin.js?v=2", "/assets/billing.js"];
    assert_eq!(fixture.named().await, named);

    let got = fixture.get(None).await.unwrap();
    assert_eq!(got["says"], "2 scripts read, 2 endpoints more.");
    let seen = fixture.seen();
    let lines = ["GET /assets/admin.js?v=2", "GET /assets/billing.js"];
    assert_eq!(fixture.lines(), lines);
    assert!(seen[1].at - seen[0].at >= Duration::from_millis(450));
    for request in &seen {
        // As the script that names it was asked for.
        let referer = format!("http://{}/account/orders", fixture.shop);
        assert_eq!(request.header("referer"), referer);
        assert_eq!(request.header("cookie"), COOKIE);
        assert_eq!(request.header("user-agent"), "Shop/1.0");
        // The server would say that nothing has changed.
        assert_eq!(request.header("if-none-match"), "");
    }

    // What HTTP has is not asked for again, after a restart either, and it is
    // read like any other script.
    let session = fixture.state.session().await;
    session.persist().await.unwrap();
    let loaded = fixture.state.sessions.load_context(session.id()).unwrap();
    for session in [&*session, &loaded] {
        let list = serde_json::to_value(sniper::not_called::read(session).await).unwrap();
        assert_eq!(list.get("scripts"), None, "{list}");
        let paths = list["endpoints"].as_array().unwrap().iter();
        let paths: Vec<_> = paths.map(|it| it["path"].as_str().unwrap()).collect();
        let endpoints = ["/api/v1/admin/list", "/api/v1/billing/list", "/api/v1/me"];
        assert_eq!(paths, endpoints);
        let rows = session.store.snapshot(None).await;
        let got = rows
            .iter()
            .filter(|it| it.notes == ["Sent by Get scripts."]);
        assert_eq!(got.count(), 2);
    }
}

/// A word for each number. A path with the number is one endpoint, by its id.
fn word(number: u32) -> String {
    let letter = |place: u32| char::from_digit(10 + number / 26u32.pow(place) % 26, 36);
    format!("part{}", (0..3).filter_map(letter).collect::<String>())
}

// The list has room for 2,000, so what the new script names is not in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_list_with_no_room_is_not_said_to_be_all() {
    let fixture = Fixture::start().await;
    let many = (0..2_001).map(|it| format!(r#"get("/api/{}/list");"#, word(it)));
    let many = many.collect::<String>() + r#"import("./admin.js")"#;
    fixture.capture(&many).await;
    let says = "1 script read, 0 endpoints more. Not all endpoints are listed.";
    assert_eq!(fixture.says().await, says);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_origin_does_not_get_the_sign_in_and_no_redirect_is_followed() {
    let fixture = Fixture::start().await;
    let files = fixture.files.clone();
    let on_files = format!("http://{files}/v7/admin.js");
    let elsewhere = "https://cdn.example.net/pay.js";
    fixture
        .capture_names(&[&on_files, "./moved.js", elsewhere])
        .await;
    assert_eq!(fixture.named().await, [&*on_files, "/assets/moved.js"]);
    let says = fixture.says().await;
    assert_eq!(says, "1 script read, 1 endpoint more. 1 of 2 did not come.");
    let seen = fixture.seen();
    assert_eq!(
        fixture.lines(),
        ["GET /v7/admin.js", "GET /assets/moved.js"]
    );
    assert_eq!(seen[0].header("host"), files);
    assert_eq!(seen[0].header("cookie"), "");
    assert_eq!(seen[0].header("authorization"), "");
    assert_eq!(
        seen[0].header("referer"),
        format!("http://{}/", fixture.shop)
    );
    assert_eq!(seen[0].header("user-agent"), "Shop/1.0");
    assert_eq!(seen[1].header("cookie"), COOKIE);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn it_ends_when_the_server_has_enough_or_has_no_scripts() {
    let names = ["./1.js", "./2.js", "./3.js", "./4.js", "./5.js", "./6.js"];
    for (shop, says, sent) in [
        (Shop::StartPage, "These names lead to no scripts.", 5),
        (
            Shop::Busy,
            "1 script read, 1 endpoint more. Stopped at 429.",
            2,
        ),
    ] {
        let fixture = Fixture::start().await;
        fixture.capture_names(&names).await;
        fixture.shop_is(shop);
        assert_eq!(fixture.says().await, says);
        assert_eq!(fixture.lines().len(), sent, "{shop:?}");
        // The start page is an answer. A server that is busy gave none.
        let left = if shop == Shop::Busy { 5 } else { 1 };
        assert_eq!(fixture.named().await.len(), left, "{shop:?}");
    }
    let fixture = Fixture::start().await;
    fixture.capture_names(&names[..2]).await;
    fixture.shop_is(Shop::Gone);
    assert_eq!(fixture.says().await, "2 of 2 did not come.");
    assert!(fixture.named().await.is_empty());
    let nothing = fixture.get(None).await.unwrap_err();
    assert_eq!(nothing, "No script is named that HTTP does not have.");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn it_ends_with_its_caller_and_the_rest_is_still_named() {
    let fixture = Arc::new(Fixture::start().await);
    fixture
        .capture_names(&["./1.js", "./2.js", "./3.js", "./4.js"])
        .await;
    let held = fixture.toy.gate.lock().await;
    let caller = tokio::spawn({
        let fixture = fixture.clone();
        async move { fixture.get(None).await }
    });
    until(|| fixture.lines().len() == 1).await;
    // Meanwhile the list says how many are left, and a second one is refused.
    assert_eq!(fixture.list().await["getting"], 4);
    assert_eq!(fixture.left().await, json!({ "getting": 4 }));
    let refused = fixture.get(None).await.unwrap_err();
    assert_eq!(refused, "The scripts are being fetched already.");
    caller.abort();
    drop(held);
    let session = fixture.state.session().await;
    let is_over = || async { fixture.list().await.get("getting").is_none() };
    let waited = tokio::time::timeout(Duration::from_secs(30), async {
        while !is_over().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    waited.await.expect("the run ends");
    assert_eq!(fixture.left().await, json!({ "getting": null }));
    // What went out has its row, and nothing more goes out.
    assert_eq!(fixture.lines(), ["GET /assets/1.js"]);
    assert_eq!(session.store.snapshot(None).await.len(), 2);
    assert_eq!(fixture.named().await.len(), 3);
}

// Stop dropped the call, and with it what the call had to say.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_ends_it_and_what_came_is_told() {
    let fixture = Fixture::start().await;
    fixture.capture_names(&["./1.js", "./2.js", "./3.js"]).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let run = Uuid::new_v4();
    let path = "/api/target/service-map/get-scripts";
    let gets = client
        .post(format!("{}{path}", fixture.api))
        .header("x-sniper-run", run.to_string())
        .json(&json!({ "session_id": fixture.session }));
    let stop = || client.post(format!("{}/api/access/runs/{run}", fixture.api));
    let held = fixture.toy.gate.lock().await;
    let stops = async {
        until(|| fixture.lines().len() == 1).await;
        let status = stop().send().await.unwrap().status();
        drop(held);
        status
    };
    let (got, status) = tokio::join!(gets.send(), stops);
    assert_eq!(status, 200);
    let got: Value = got.unwrap().json().await.unwrap();
    let says = "1 script read, 1 endpoint more. Stopped after 1 request.";
    assert_eq!((&got["says"], &got["sent"]), (&json!(says), &json!(1)));
    assert_eq!(fixture.lines(), ["GET /assets/1.js"]);
    assert_eq!(fixture.named().await.len(), 2);
    // Its id is good for nothing any more.
    assert_eq!(stop().send().await.unwrap().status(), 404);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_goes_outside_scope_or_to_sniper_itself() {
    let fixture = Fixture::start().await;
    let own = format!("{}/admin.js", fixture.api);
    fixture.capture_names(&[&own, "./1.js"]).await;
    assert_eq!(fixture.named().await.len(), 2);
    let says = fixture.says().await;
    assert_eq!(
        says,
        "1 script read, 1 endpoint more. 1 of 2 did not come: \
         This is Sniper itself, so nothing is sent."
    );
    assert_eq!(fixture.lines(), ["GET /assets/1.js"]);

    // The Scope that holds is the one of now, while they are fetched too.
    fixture.capture_names(&["./2.js", "./3.js"]).await;
    let held = fixture.toy.gate.lock().await;
    let narrows = async {
        until(|| fixture.lines().len() == 1).await;
        fixture.scope(&[], &["127.0.0.1"]).await;
        drop(held);
    };
    let (got, ()) = tokio::join!(fixture.get(None), narrows);
    assert_eq!(got.unwrap()["sent"], 1);
    assert_eq!(fixture.lines(), ["GET /assets/2.js"]);

    fixture.scope(&[], &[]).await;
    fixture.capture_names(&["./3.js"]).await;
    assert_eq!(fixture.named().await, ["/assets/3.js"]);
    fixture.scope(&["example.com"], &[]).await;
    assert!(fixture.named().await.is_empty());
    fixture.scope(&[], &["127.0.0.1"]).await;
    assert!(fixture.named().await.is_empty());
    assert!(fixture.get(None).await.is_err());
    assert!(fixture.lines().is_empty());
}

// The list reads 64 MiB of scripts, the newest first. The ones that Sniper got
// are the newest, and the one that names the rest is among the oldest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_came_does_not_push_out_what_names_the_rest() {
    let fixture = Fixture::start().await;
    fixture.capture_names(&["./1.js", "./2.js"]).await;
    let session = fixture.state.session().await;
    let mut row = session.store.snapshot(None).await.remove(0);
    row.id = Uuid::new_v4();
    row.path = "/assets/1.js".to_string();
    row.notes = vec![sniper::model::SCRIPT_NOTE.to_string()];
    let response = row.response.as_mut().unwrap();
    response.body_preview = format!("get(\"/api/v1/users\"){HAS_ITS_MAP}");
    response.body_size = 64 << 20;
    session.store.insert(row).await;
    assert_eq!(fixture.named().await, ["/assets/2.js"]);
}

// Older React apps have webpack's function in the page itself. A browser asks
// for the script of a page, and not for another page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_script_that_a_page_names_is_asked_for_as_its_page_does() {
    let fixture = Fixture::start().await;
    let page = r#"<script>o.p="/",s.src=o.p+"static/js/"+({}[e]||e)+"."+{3:"dffad2bf"}[e]+".chunk.js"</script>"#;
    let headers = [
        ("Accept", "text/html,application/xhtml+xml"),
        ("Referer", "https://example.com/mail"),
        ("Sec-Fetch-Dest", "document"),
        ("Sec-Fetch-Mode", "navigate"),
        ("Upgrade-Insecure-Requests", "1"),
    ];
    let path = "/account?tab=2";
    fixture.capture_at(path, page, &headers).await;
    assert_eq!(fixture.named().await, ["/static/js/3.dffad2bf.chunk.js"]);
    assert!(fixture.says().await.starts_with("1 script read"));
    let seen = fixture.seen();
    assert_eq!(seen[0].line, "GET /static/js/3.dffad2bf.chunk.js");
    let page = format!("http://{}{path}", fixture.shop);
    for (name, value) in [
        ("referer", &*page),
        ("accept", "*/*"),
        ("sec-fetch-dest", ""),
        ("sec-fetch-mode", ""),
        ("upgrade-insecure-requests", ""),
        ("user-agent", "Shop/1.0"),
        ("cookie", COOKIE),
    ] {
        assert_eq!(seen[0].header(name), value, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_gets_them_after_one_card() {
    let fixture = Fixture::start().await;
    fixture.capture_names(&["./users.js", "./roles.js"]).await;
    let agents = &fixture.state.agents;
    let token = agents.begin(fixture.session, Kind::Claude).0;
    let answer = async {
        let (card, title, detail) = fixture.card().await;
        assert!(fixture.lines().is_empty(), "nothing goes out before it");
        assert!(agents.answer(fixture.session, card, Answer::Send));
        (title, detail)
    };
    let (got, (title, detail)) = tokio::join!(fixture.get(Some(&token)), answer);
    assert_eq!(got.unwrap()["says"], "2 scripts read, 2 endpoints more.");
    assert_eq!(title, format!("Get 2 scripts from {}?", fixture.shop));
    let whom = "Signed in as the captured requests were, but not at another origin";
    assert_eq!(
        detail,
        format!("{whom}\nGET /assets/users.js\nGET /assets/roles.js")
    );
    assert_eq!(fixture.lines().len(), 2);

    fixture.capture_names(&["./3.js"]).await;
    agents.set_mode(fixture.session, Mode::Look);
    let refused = fixture.get(Some(&token)).await.unwrap_err();
    assert!(refused.contains("Look only"), "{refused}");
    assert!(fixture.lines().is_empty());
}

/// A map with this code, as webpack writes it: the sources stand at its end.
fn map(mappings: usize, code: &str) -> String {
    let mappings = "AAAA;".repeat(mappings);
    format!(
        r#"{{"version":3,"file":"index.js","mappings":"{mappings}","sources":["webpack://shop/./src/index.ts"],"sourcesContent":[{}],"names":[],"sourceRoot":""}}"#,
        json!(code)
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_maps_come_with_the_scripts_and_are_no_sign_of_the_app() {
    let fixture = Fixture::start().await;
    let file = |path: &str, kind: &str, text: String| {
        let mut files = fixture.toy.files.lock().unwrap();
        files.insert(path.to_string(), (kind.to_string(), text));
    };
    // The map has the endpoint of its script once more, and one in a comment.
    let code = r#"get("/api/v1/me"); // TODO: drop get("/api/v0/debug/users")"#;
    file("/maps/index.js.map", JS, map(1, code));
    // It names no map, like the one after it, and it has one.
    file("/assets/admin.js", JS, r#"get("/api/v1/roles")"#.into());
    file("/assets/admin.js.map", "application/json", map(1, code));
    file("/assets/later.js", JS, r#"get("/api/v1/carts")"#.into());
    let text = r#"get("/api/v1/me");import("./admin.js");"#;
    let names = "\n//# sourceMappingURL=/maps/index.js.map?v=2";
    fixture.capture_with(text, names).await;
    assert_eq!(fixture.named().await, ["/assets/admin.js"]);
    assert_eq!(fixture.missing("maps").await, ["/maps/index.js.map?v=2"]);

    let says = fixture.says().await;
    assert_eq!(says, "1 script read, 1 endpoint more. 1 source map read.");
    let lines = ["GET /assets/admin.js", "GET /maps/index.js.map?v=2"];
    assert_eq!(fixture.lines(), lines);
    let page = format!("http://{}/account/orders", fixture.shop);
    let seen = &fixture.seen()[1];
    assert_eq!(seen.header("cookie"), COOKIE);
    assert_eq!(seen.header("referer"), page);

    // Where a script names none, it is looked for beside it.
    let list = fixture.list().await;
    assert_eq!(list["scripts"], Value::Null);
    assert_eq!(list["maps"][0]["guessed"], true);
    assert_eq!(fixture.missing("maps").await, ["/assets/admin.js.map"]);
    assert_eq!(fixture.says().await, "1 source map read.");

    // One was there, so the folder goes on. This one has none.
    fixture.capture_with(text, names).await;
    let later = r#"import("./later.js")"#;
    fixture.capture_with(&format!("{text}{later}"), names).await;
    assert_eq!(fixture.says().await, "1 script read, 1 endpoint more.");
    assert_eq!(fixture.missing("maps").await, ["/assets/later.js.map"]);
    assert_eq!(fixture.says().await, "No source maps are there.");
    let nothing = fixture.get(None).await.unwrap_err();
    assert_eq!(nothing, "No script is named that HTTP does not have.");

    let session = fixture.state.session().await;
    session.persist().await.unwrap();
    let loaded = fixture.state.sessions.load_context(session.id()).unwrap();
    for session in [&*session, &loaded] {
        let list = serde_json::to_value(sniper::not_called::read(session).await).unwrap();
        assert_eq!((list.get("scripts"), list.get("maps")), (None, None));
        let endpoints = list["endpoints"].as_array().unwrap().iter();
        let paths: Vec<_> = endpoints.map(|it| it["path"].as_str().unwrap()).collect();
        assert_eq!(paths, ["/api/v1/carts", "/api/v1/me", "/api/v1/roles"]);
    }
    // They are rows like others in HTTP, and nowhere else.
    let rows = session.store.snapshot(None).await;
    let noted = "Sent by Get scripts for a source map.";
    let maps = rows.iter().filter(|it| it.notes == [noted]);
    assert_eq!(maps.count(), 3);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for path in ["target/service-map", "target/site-map"] {
        let url = format!("{}/api/{path}?session_id={}", fixture.api, fixture.session);
        let text = client.get(url).send().await.unwrap().text().await.unwrap();
        assert!(text.contains("/assets/admin.js"), "{text}");
        assert!(!text.contains(".js.map"), "{path}: {text}");
    }
}

// The beginning of a map has nothing but its mappings.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_map_is_kept_whole_where_another_answer_is_cut() {
    let fixture = Fixture::start().await;
    let text = map(400_000, "export const last = 1;");
    let kind = "application/octet-stream".to_string();
    let path = "/assets/index.js.map".to_string();
    (fixture.toy.files.lock().unwrap()).insert(path.clone(), (kind, text.clone()));
    fixture
        .capture_with("a()", "\n//# sourceMappingURL=index.js.map")
        .await;
    assert_eq!(fixture.says().await, "1 source map read.");
    let session = fixture.state.session().await;
    session.persist().await.unwrap();
    let loaded = fixture.state.sessions.load_context(session.id()).unwrap();
    for session in [&*session, &loaded] {
        let rows = session.store.snapshot(None).await;
        let row = rows.iter().find(|row| row.path == path).unwrap();
        let row = session.store.get(row.id).await.unwrap();
        let response = row.response.unwrap();
        assert!(!response.preview_truncated);
        assert!(response.body_preview == text, "{}", response.body_size);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_origin_without_maps_is_left_alone() {
    // The page that an app has for any address is no map either.
    for page in [None, Some("<title>Shop</title>")] {
        let fixture = Fixture::start().await;
        for name in 'a'..='g' {
            let path = format!("/{name}/a.js");
            let text = "a()\n//# sourceMappingURL=a.js.map".to_string();
            let mut files = fixture.toy.files.lock().unwrap();
            files.insert(path.clone(), (JS.into(), text));
            if let Some(page) = page {
                files.insert(format!("{path}.map"), ("text/html".into(), page.into()));
            }
        }
        let names: Vec<_> = ('a'..='g').map(|name| format!("/{name}/a.js")).collect();
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        fixture.capture_names(&names).await;
        assert!(fixture.says().await.starts_with("7 scripts read"));
        assert_eq!(fixture.missing("maps").await.len(), 7);
        fixture.toy.seen.lock().unwrap().clear();
        assert_eq!(fixture.says().await, "No source maps are there.");
        assert_eq!(fixture.lines().len(), 5);
        assert!(fixture.missing("maps").await.is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_card_says_how_many_are_maps() {
    let fixture = Fixture::start().await;
    fixture.capture_with(r#"import("./users.js")"#, "").await;
    let agents = &fixture.state.agents;
    let token = agents.begin(fixture.session, Kind::Claude).0;
    let answer = async {
        let (card, title, detail) = fixture.card().await;
        assert!(agents.answer(fixture.session, card, Answer::Send));
        (title, detail)
    };
    let (got, (title, detail)) = tokio::join!(fixture.get(Some(&token)), answer);
    let says = "1 script read, 1 endpoint more. No source maps are there.";
    assert_eq!(got.unwrap()["says"], says);
    let what = "1 script and 1 source map";
    assert_eq!(title, format!("Get {what} from {}?", fixture.shop));
    let lines: Vec<_> = detail.lines().skip(1).collect();
    let guess = "1 source map may not be there: nothing names them";
    let gets = ["GET /assets/users.js", "GET /assets/index.js.map"];
    assert_eq!(lines, [guess, gets[0], gets[1]]);
}

// An app that loads itself again names the same scripts in a new request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_yes_counts_when_the_same_page_was_loaded_again() {
    let fixture = Fixture::start().await;
    let (names, more) = (["./users.js"], ["./users.js", "./roles.js"]);
    let agents = &fixture.state.agents;
    let token = agents.begin(fixture.session, Kind::Claude).0;
    let another = [("Authorization", "Bearer 9f8e7d6c5b4a39281706f5e4d3c2b1a0")];
    for (what, names_then, headers, counts) in [
        ("another account", &names[..], &another[..], false),
        ("one more", &more[..], &[], false),
        ("the same", &more[..], &[], true),
    ] {
        fixture.capture_names(&names).await;
        let text: String = names_then
            .iter()
            .map(|name| format!("import(\"{name}\");"))
            .collect();
        if counts {
            fixture.capture_names(&more).await;
        }
        let answer = async {
            let (card, ..) = fixture.card().await;
            let text = format!("{text}{HAS_ITS_MAP}");
            let again = fixture.capture_at("/assets/index.js", &text, headers);
            again.await;
            assert!(agents.answer(fixture.session, card, Answer::Send));
        };
        let (got, ()) = tokio::join!(fixture.get(Some(&token)), answer);
        assert_eq!(got.is_ok(), counts, "{what}: {got:?}");
        assert_eq!(fixture.lines().is_empty(), !counts, "{what}");
        if let Err(why) = got {
            assert!(why.contains("Ask again"), "{what}: {why}");
        }
    }
}

// The names come from the site, which can put its harmless ones first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_card_says_as_whom_and_where_and_how_many_it_does_not_show() {
    let fixture = Fixture::start().await;
    let (shop, files) = (&fixture.shop, &fixture.files);
    let long = "a".repeat(60);
    let mut names: Vec<_> = (0..120).map(|at| format!("./{at}-{long}.js")).collect();
    names.push(format!("http://{files}/last.js"));
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    fixture.capture_names(&names).await;
    let first = json!({ "session_id": fixture.session, "request": "1", "name": "Ann" });
    let (status, text) = fixture.call(None, "/api/sign-ins", first).await;
    assert_eq!(status, 200, "{text}");

    let agents = &fixture.state.agents;
    let token = agents.begin(fixture.session, Kind::Claude).0;
    let answer = async {
        let (card, title, detail) = fixture.card().await;
        assert!(agents.answer(fixture.session, card, Answer::Skip));
        (title, detail)
    };
    let (got, (title, detail)) = tokio::join!(fixture.get(Some(&token)), answer);
    assert!(got.is_err(), "{got:?}");
    assert!(fixture.lines().is_empty());
    assert_eq!(title, "Get 121 scripts from 2 hosts?");
    let lines: Vec<_> = detail.lines().collect();
    let mut hosts = [format!("http://{shop}"), format!("http://{files}")];
    hosts.sort();
    assert_eq!(lines[0], "As Ann");
    assert!(lines[1].starts_with("Signed in as "), "{detail}");
    assert_eq!(lines[2..4], hosts);
    let shown = lines[4..].iter().filter(|line| line.starts_with("GET "));
    let more = format!("and {} more", 121 - shown.count());
    assert_eq!(lines.last(), Some(&&*more));
    assert!((3_500..=4_010).contains(&detail.len()), "{}", detail.len());

    // A host that has no room is not left out.
    let names: Vec<_> = (20_000..20_200)
        .map(|port| format!("http://127.0.0.1:{port}/a.js"))
        .collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    fixture.capture_names(&names).await;
    let refused = fixture.get(Some(&token)).await.unwrap_err();
    assert!(refused.contains("more than a card can name"), "{refused}");
    assert!(fixture.lines().is_empty());
}
