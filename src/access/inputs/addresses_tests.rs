use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
};

use axum::{
    extract::Path,
    http::{Method, Uri},
    response::Redirect,
    routing::get,
};
use serde_json::json;
use tokio::sync::Semaphore;
use url::form_urlencoded;

use super::{
    super::{
        super::{follow, tests::App, RUN_HEADER},
        tests::{answered, escaped, listed, page, run, run_as},
    },
    *,
};
use crate::oast::{OastConfig, OastProvider};

/// The values of a request with its headers, and what the shop makes of them:
/// the calls that it makes, each with its protocol, and its answer. Its body has no name.
pub(in crate::access::inputs) type Shop =
    fn(&HashMap<String, String>, &HeaderMap) -> (Vec<(&'static str, String)>, Response);

/// The calls that came to an OAST server, as it lists them.
#[derive(Clone)]
pub(in crate::access::inputs) struct Heard {
    pub calls: Arc<Mutex<Vec<Value>>>,
    was_asked: Arc<AtomicBool>,
    /// A poll waits for one of these.
    polls: Arc<Semaphore>,
}

impl Heard {
    async fn poll(self) -> Result<Json<Vec<Value>>, StatusCode> {
        self.was_asked.store(true, Ordering::SeqCst);
        let poll = self.polls.acquire().await;
        poll.map_err(|_| StatusCode::BAD_GATEWAY)?.forget();
        Ok(Json(self.calls.lock().unwrap().clone()))
    }

    /// Only a name under `.localhost` leads there.
    fn call(&self, protocol: &str, address: &str) -> Option<String> {
        let host = address.split("//").last()?.split('/').next()?;
        let mark = host.strip_suffix(".localhost")?.to_string();
        let mut calls = self.calls.lock().unwrap();
        let call = json!({
            "id": calls.len(), "protocol": protocol, "correlation_id": mark,
            "remote_addr": "192.0.2.10", "raw_data": "", "timestamp": Utc::now(),
        });
        calls.push(call);
        Some(host.to_string())
    }
}

const TOKEN: &str = "token-of-the-server";
const NO_ANSWER: &str = "x-no-answer";
/// Behind the protocol of a call that comes when nobody waits for the first ones any more.
pub(in crate::access::inputs) const LATE: &str = " late";

/// `opens` when a client of Sniper opens what the shop has called.
pub(in crate::access::inputs) async fn serve(shop: Shop, opens: bool) -> (App, Heard) {
    let heard = Heard {
        calls: Arc::default(),
        was_asked: Arc::default(),
        polls: Arc::new(Semaphore::new(100)),
    };
    let (its, session) = (heard.clone(), Arc::new(OnceLock::new()));
    let here = Arc::clone(&session);
    let router = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: String| {
        let (its, here) = (its.clone(), Arc::clone(&here));
        async move {
            let query = uri.query().unwrap_or_default().as_bytes();
            let mut values: HashMap<_, _> = form_urlencoded::parse(query).into_owned().collect();
            // `url[$ne]` is another name to it.
            for name in ["url", "q", "page", "host", "image"] {
                values.entry(name.to_string()).or_default();
            }
            values.insert(String::new(), body);
            let (calls, answer) = shop(&values, &headers);
            for (protocol, address) in calls {
                if let Some(protocol) = protocol.strip_suffix(LATE) {
                    let its = its.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(PAUSE * (POLLS as u32 + 3)).await;
                        its.call(protocol, &address);
                    });
                    continue;
                }
                let called = its.call(protocol, &address);
                if let Some(host) = called.filter(|_| opens) {
                    let here: &Arc<SessionContext> = here.get().unwrap();
                    let mut row = here.store.newest(|_| true).await.unwrap();
                    (row.id, row.host, row.started_at) = (Uuid::new_v4(), host, Utc::now());
                    here.store.insert(row).await;
                }
            }
            assert!(!answer.headers().contains_key(NO_ANSWER), "it hangs up");
            answer
        }
    });
    let app = App::with(router).await;
    session.set(Arc::clone(&app.session)).ok().unwrap();

    let its = heard.clone();
    let oast = axum::Router::new().route("/poll", get(move || its.clone().poll()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = OastConfig {
        enabled: true,
        server_url: format!("http://localhost:{}", listener.local_addr().unwrap().port()),
        token: TOKEN.to_string(),
        polling_interval_secs: 60,
        provider: OastProvider::Custom,
    };
    tokio::spawn(async move { axum::serve(listener, oast).await });
    app.session.oast.update_config(config).await;
    (app, heard)
}

/// A server that opens an address, with a scheme or without one.
fn opens(address: &str) -> Vec<(&'static str, String)> {
    vec![("http", address.to_string())]
}

pub(in crate::access::inputs) fn hello() -> Response {
    page("Hello".to_string())
}

const FETCH: &str = "/fetch?q=shoe&url=https%3A%2F%2Fexample.com%2Fa.png&page=2";

#[test]
fn the_values_that_can_be_an_address() {
    let forms = |name: &str, value: &str| {
        let input = Input {
            name: name.to_string(),
            part: Part::Query,
            at: 0..0,
            value: value.to_string(),
        };
        let forms = input.address_forms().iter().map(|form| match form {
            Form::Url(start) => format!("{start}…"),
            Form::Host => "…".to_string(),
        });
        forms.collect::<Vec<_>>().join(" ")
    };
    for value in [
        "example.com",
        "api.example.com:8443",
        "example.com/a?b=c",
        "127.0.0.1",
        "localhost:3000",
        "Example.COM",
    ] {
        assert_eq!(forms("q", value), "…", "{value}");
    }
    assert_eq!(forms("q", "HTTP://example.com/a"), "http://…");
    assert_eq!(forms("q", "https://example.com"), "https://…");
    assert_eq!(forms("q", "//example.com/a.png"), "//…");
    assert_eq!(forms("image", "a.png"), "https://… …");
    for name in [
        "url",
        "imageUrl",
        "callback_url",
        "webhook",
        "user[avatar]",
        "hub.callback",
        "redirect-uri",
        "variables.input.feedURL",
    ] {
        assert_eq!(forms(name, "7"), "https://… …", "{name}");
    }
    for (name, value) in [
        ("q", "shoe"),
        ("q", ""),
        ("sort", "price"),
        ("curl", "1"),
        ("hosting", "1"),
        ("url.id", "7"),
        ("mail", "ada@example.com"),
        ("at", "12:30"),
        ("version", "1.2.3"),
        ("path", "/images/a.png"),
        ("text", "See example.com for more"),
    ] {
        assert_eq!(forms(name, value), "", "{name}={value}");
    }
}

#[tokio::test]
async fn a_value_that_the_server_calls_is_told_with_the_callback() {
    let cases: [(&str, &str, Shop, &str, &str, Severity); 7] = [
        (
            "one of three values",
            FETCH,
            |values, _| (opens(&values["url"]), hello()),
            "Server requests an address from the request: url",
            "HTTP",
            Severity::High,
        ),
        // The name of the host comes first, as it does for each such call.
        (
            "with the look-up",
            FETCH,
            |values, _| {
                let url = &values["url"];
                let calls = vec![("dns", url.clone()), ("https", url.clone())];
                (calls, hello())
            },
            "Server requests an address from the request: url",
            "HTTPS",
            Severity::High,
        ),
        (
            "looked up alone",
            "/mail?to=mail.example.com",
            |values, _| (vec![("DNS", values["to"].clone())], hello()),
            "Server looks up a host from the request: to",
            "DNS",
            Severity::Low,
        ),
        (
            "it puts the scheme in front itself",
            "/hook?webhook=",
            |values, _| match values["webhook"].contains('/') {
                true => (Vec::new(), hello()),
                false => (opens(&values["webhook"]), hello()),
            },
            "Server requests an address from the request: webhook",
            "HTTP",
            Severity::High,
        ),
        (
            "a filter looks up each host, and the app opens one",
            FETCH,
            |values, _| {
                let mut calls = opens(&values["url"]);
                calls.extend(values.values().map(|it| ("dns", it.clone())));
                (calls, hello())
            },
            "Server requests an address from the request: url",
            "HTTP",
            Severity::High,
        ),
        (
            "it gives no answer once it has called",
            FETCH,
            |values, _| match values["url"].contains(".localhost") {
                true => (opens(&values["url"]), [(NO_ANSWER, "1")].into_response()),
                false => (Vec::new(), hello()),
            },
            "Server requests an address from the request: url",
            "HTTP",
            Severity::High,
        ),
        // Nobody can compare its answers.
        (
            "a page that changes by itself",
            "/fetch?url=https%3A%2F%2Fexample.com",
            |values, _| {
                let body = format!("{} people", rand::random::<u32>());
                (opens(&values["url"]), page(body))
            },
            "Server requests an address from the request: url",
            "HTTP",
            Severity::High,
        ),
    ];
    for (what, path, shop, title, protocol, severity) in cases {
        let (app, _) = serve(shop, false).await;
        let id = app.walk(path, &[]).await;
        let counts = run(&app, id, json!({ "preview": true })).await.unwrap();
        let answer = run(&app, id, json!({})).await.unwrap();
        assert!(counts["planned"].as_u64() >= answer["sent"].as_u64());
        let first = &answer["values"][0];
        assert_eq!(first["came"], "reacts", "{what}: {answer}");
        let says = first["says"].as_str().unwrap();
        let start = format!("{title} ({protocol} callback at ");
        assert!(says.starts_with(&start), "{what}: {says}");
        let told = answer["says"].as_str().unwrap();
        assert!(told.starts_with("1 of "), "{what}: {told}");

        let found = listed(&app).await;
        assert_eq!(found.len(), 1, "{what}: {found:?}");
        let found = &found[0];
        assert_eq!((&*found.title, &found.severity), (title, &severity));
        assert_eq!((&*found.path, found.check.is_some()), (path, false));
        assert!(found.detail.contains("from 192.0.2.10"), "{found:?}");
        assert!(!format!("{found:?}{answer}").contains(TOKEN));
        // Its request is the one that carried the address.
        let shown = app.session.store.get(found.record_id).await.unwrap();
        let mark = found.evidence.split("//").last().unwrap();
        let mark = mark.split('.').next().unwrap();
        assert!(mark.len() > 9 && shown.path.contains(mark), "{found:?}");
        assert_eq!(first["request"], json!(shown.id));

        // The second time it is the same finding.
        let again = run(&app, id, json!({})).await.unwrap();
        assert_eq!(again["values"][0]["finding"], json!(found.id), "{again}");
        let retest = recheck::Plan::of(&app.state, &app.session, found.id).await;
        assert_eq!(
            retest.err().unwrap(),
            "Retest cannot check this finding. Use Check inputs on its request again."
        );
    }
}

#[tokio::test]
async fn no_call_of_the_server_is_written_in_doubt() {
    fn seen(values: &HashMap<String, String>, headers: &HeaderMap) -> Vec<(&'static str, String)> {
        let headers = headers.values().map(|it| it.to_str().unwrap().to_string());
        let all = headers.chain(values.values().cloned());
        all.map(|it| ("http", it)).collect()
    }
    let nothing = "Nothing reacted.";
    let filter = "Nothing reacted. 1 value unclear: something calls each address that it sees.";
    let cases: [(&str, Shop, bool, &str); 11] = [
        (
            "it leads there",
            |values, _| {
                let to = Redirect::to(&values["url"].replace(char::is_control, ""));
                (Vec::new(), to.into_response())
            },
            false,
            nothing,
        ),
        (
            "the page has it",
            |values, _| {
                let image = format!("<img src=\"{}\">", escaped(&values["url"]));
                (Vec::new(), page(image))
            },
            false,
            nothing,
        ),
        (
            "a filter for all that it sees",
            |values, headers| (seen(values, headers), hello()),
            false,
            filter,
        ),
        // It calls each one when its turn comes.
        (
            "a filter that takes its time",
            |values, headers| {
                let mut calls = opens(&values["url"]);
                let others = values.iter().filter(|(name, _)| *name != "url");
                let others = others.map(|(_, it)| it.clone());
                let headers = headers.values().map(|it| it.to_str().unwrap().to_string());
                calls.extend(others.chain(headers).map(|it| ("http late", it)));
                (calls, hello())
            },
            false,
            filter,
        ),
        (
            "a call that comes once",
            |values, _| {
                static ONE: AtomicBool = AtomicBool::new(true);
                let is_one = values["url"].contains(".localhost");
                match is_one && ONE.swap(false, Ordering::SeqCst) {
                    true => (opens(&values["url"]), hello()),
                    false => (Vec::new(), hello()),
                }
            },
            false,
            "Nothing reacted. 1 value unclear: something called its address once and not again.",
        ),
        (
            "and a look-up behind it",
            |values, _| {
                static ONE: AtomicBool = AtomicBool::new(true);
                let is_one = values["url"].contains(".localhost");
                match is_one && ONE.swap(false, Ordering::SeqCst) {
                    true => (opens(&values["url"]), hello()),
                    false => (vec![("dns", values["url"].clone())], hello()),
                }
            },
            false,
            "Nothing reacted. 1 value unclear: something called its address once and not again.",
        ),
        (
            "a filter for the headers",
            |_, headers| (seen(&HashMap::new(), headers), hello()),
            false,
            nothing,
        ),
        (
            "a filter that looks up each host",
            |values, headers| {
                let calls = seen(values, headers).into_iter();
                (calls.map(|(_, it)| ("dns", it)).collect(), hello())
            },
            false,
            filter,
        ),
        (
            "opened here",
            |values, _| (opens(&values["url"]), hello()),
            true,
            "Nothing reacted. 1 value unclear: this machine opened its address through Sniper.",
        ),
        (
            "mail",
            |values, _| (vec![("smtp", values["url"].clone())], hello()),
            false,
            nothing,
        ),
        (
            "the call of another request",
            |_, _| (opens("https://0123456789ab.localhost/"), hello()),
            false,
            nothing,
        ),
    ];
    for (what, shop, opens, expected) in cases {
        let (app, heard) = serve(shop, opens).await;
        let id = app.walk(FETCH, &[]).await;
        let answer = run(&app, id, json!({})).await.unwrap();
        assert_eq!(answer["says"], expected, "{what}: {answer}");
        assert!(listed(&app).await.is_empty(), "{what}");
        // Sniper did not go there itself.
        let rows = app.sent().await;
        let there = rows.iter().filter(|(it, _)| it.host.contains(".localhost"));
        assert_eq!(there.count() > 0, opens, "{what}");
        // It was heard, so it is left out on purpose.
        let calls = heard.calls.lock().unwrap().len();
        assert_eq!(app.session.oast.count().await, calls, "{what}");
    }
}

/// The address of the OAST server leads away as well, where the check has proved
/// that another one does.
#[tokio::test(flavor = "multi_thread")]
async fn a_redirect_is_listed_once_beside_the_callbacks() {
    let shop: Shop = |values, _| match &*values["url"] {
        // Its captured answer leads nowhere, so the check looks for no redirect.
        "a.png" => (Vec::new(), hello()),
        to => {
            let to = Redirect::to(&to.replace(char::is_control, ""));
            (Vec::new(), to.into_response())
        }
    };
    for (path, titles) in [
        (
            "/go?url=http://127.0.0.1/a",
            ["url leads to another site"].as_slice(),
        ),
        ("/show?url=a.png", &["Possible open redirect"]),
    ] {
        let (app, _heard) = serve(shop, false).await;
        let id = app.walk(path, &[]).await;
        let id = answered(&app, id).await;
        run(&app, id, json!({})).await.unwrap();
        let said = || async {
            let mut all = app.session.scanner.snapshot(None).await;
            all.retain(|it| it.title.contains("redirect") || it.title.contains("another site"));
            all.into_iter().map(|it| it.title).collect::<Vec<_>>()
        };
        let waits = async {
            while said().await.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let waited = tokio::time::timeout(Duration::from_secs(30), waits).await;
        assert!(waited.is_ok(), "{path}");
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            assert_eq!(said().await, titles, "{path}");
        }
        app.session.persist().await.unwrap();
        let api = crate::api::router(Arc::clone(&app.state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, api).await });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let rescan = client.post(format!("http://{at}/api/findings/rescan"));
        let answer = rescan.json(&json!({})).send().await.unwrap();
        assert!(answer.status().is_success(), "{}", answer.status());
        assert_eq!(said().await, titles, "{path} by a rescan");
    }
}

#[tokio::test]
async fn what_goes_out_is_counted_and_said_first() {
    let shop: Shop = |values, _| (opens(&values["url"]), hello());
    let (app, heard) = serve(shop, false).await;
    let id = app.walk(FETCH, &[]).await;
    let count = |answer: &Value| ["usual", "planned"].map(|it| answer[it].as_u64().unwrap());
    let on = run(&app, id, json!({ "preview": true })).await.unwrap();
    let says =
        "url: also with an address at the OAST server localhost, and 10 seconds for its callbacks";
    assert_eq!(on["addresses"], says);
    assert!(heard.calls.lock().unwrap().is_empty());
    // A yes for one server is none for another.
    let asked = json!({ "session_id": app.session.id(), "request": id.to_string() });
    let asked: CheckInputs = serde_json::from_value(asked).unwrap();
    let reads = asked.plan(&app.session, &app.state).await.unwrap().reads();

    let mut config = app.session.oast.get_config().await;
    config.provider = OastProvider::Interactsh;
    app.session.oast.update_config(config.clone()).await;
    let none = run(&app, id, json!({ "preview": true })).await.unwrap();
    let says =
        "url: not tried with an address, as this session has no registration at the OAST server";
    assert_eq!(none["addresses"], says);
    config.enabled = false;
    app.session.oast.update_config(config).await;
    let off = run(&app, id, json!({})).await.unwrap();
    let says = "url: not tried with an address, as OAST is off in Capture ▸ Settings";
    assert_eq!(
        (&off["addresses"], &off["says"]),
        (&json!(says), &json!("Nothing reacted."))
    );
    assert!(heard.calls.lock().unwrap().is_empty());
    let off = run(&app, id, json!({ "preview": true })).await.unwrap();
    // What is called goes out twice more, beside the one that no app reads.
    let [usual, planned] = count(&off);
    assert_eq!(count(&on), [usual + 2, planned + 6]);
    let now = asked.plan(&app.session, &app.state).await.unwrap().reads();
    assert_ne!(now, reads);

    let id = app.walk("/fetch?q=shoe", &[]).await;
    let none = run(&app, id, json!({ "preview": true })).await.unwrap();
    assert_eq!(none.get("addresses"), None);
}

#[tokio::test]
async fn stop_ends_the_wait_and_nothing_is_written() {
    let shop: Shop = |values, _| (opens(&values["url"]), hello());
    let (app, heard) = serve(shop, false).await;
    let app = Arc::new(app);
    let id = app.walk(FETCH, &[]).await;
    heard.polls.acquire_many(100).await.unwrap().forget();
    let its = Arc::clone(&app);
    let going = tokio::spawn(async move { run(&its, id, json!({})).await });
    // The address went out and was called, and the poll has no answer yet.
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while !heard.was_asked.load(Ordering::SeqCst) {
        assert!(std::time::Instant::now() < until, "nobody polled");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    going.abort();
    let _ = going.await;
    tokio::time::sleep(PAUSE * 10).await;
    heard.polls.add_permits(100);
    while app.session.oast.count().await == 0 {
        assert!(std::time::Instant::now() < until, "the poll was cut off");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(PAUSE * 10).await;
    assert!(listed(&app).await.is_empty());
}

// A filter that calls each address it sees can call the one in no value later.
#[tokio::test]
async fn a_stop_while_it_waits_tells_a_call_as_one_that_is_not_sure() {
    let shop: Shop = |values, _| (opens(&values["url"]), hello());
    let (app, heard) = serve(shop, false).await;
    let (app, run) = (Arc::new(app), Uuid::new_v4());
    let id = app.walk(FETCH, &[]).await;
    // The second poll gets no answer, so that it waits until it is stopped.
    heard.polls.acquire_many(99).await.unwrap().forget();
    let mut headers = HeaderMap::new();
    headers.insert(RUN_HEADER, run.to_string().parse().unwrap());
    let its = Arc::clone(&app);
    let going = tokio::spawn(async move { run_as(&its, &headers, id, json!({})).await });
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while app.session.oast.count().await == 0 {
        assert!(std::time::Instant::now() < until, "nobody polled");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let state = State(Arc::clone(&app.state));
    let stopped = follow(state, Method::POST, Path(run)).await.unwrap().0;
    let answer = going.await.unwrap().unwrap();
    assert_eq!(stopped, json!({ "sent": answer["sent"], "waits": true }));
    let why = "the check ended before it was sure";
    let says = format!(
        "Stopped after {} requests. 1 value unclear: {why}.",
        answer["sent"]
    );
    assert_eq!(answer["says"], says, "{answer}");
    let first = &answer["values"][0];
    assert_eq!(
        (&first["name"], &first["says"]),
        (&json!("url"), &json!(why))
    );
    assert!(listed(&app).await.is_empty());
}

#[tokio::test]
async fn a_server_that_cannot_be_asked_leaves_it_unclear() {
    let shop: Shop = |values, _| (opens(&values["url"]), hello());
    let (app, heard) = serve(shop, false).await;
    let id = app.walk(FETCH, &[]).await;
    heard.polls.close();
    let answer = run(&app, id, json!({})).await.unwrap();
    assert_eq!(
        answer["says"],
        "Nothing reacted. 1 value unclear: the OAST server could not be asked for callbacks."
    );
    assert!(listed(&app).await.is_empty());
}

// Render keeps no row, so nothing would tell its call from one of the server.
#[tokio::test]
async fn render_does_not_call_an_address() {
    let shop: Shop = |values, _| (Vec::new(), Redirect::to(&values["url"]).into_response());
    let (app, _) = serve(shop, false).await;
    let there = own_payload(&app.session.oast).await.unwrap().address;
    let direct = format!("http://{there}a.png");
    let led = format!("http://{}/fetch?url={direct}", app.shop);
    for url in [direct, led] {
        let got = crate::proxy::fetch_render_resource(&app.session, &url, Vec::new()).await;
        let why = got.err().unwrap().to_string();
        assert_eq!(why, "Render does not call the OAST server", "{url}");
    }
}
