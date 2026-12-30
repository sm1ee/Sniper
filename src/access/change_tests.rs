use std::{collections::HashMap, sync::Mutex};

use axum::http::{Method, Uri};
use serde_json::json;

use super::{
    super::tests::{token, with_a_newer_one, App, Stops, ADA, BOB},
    *,
};
use crate::model::{MessageRecord, CHANGE_NOTE};

const ADAS_TOKEN: &str = "3f9a8b7c-of-ada";
const BOBS_TOKEN: &str = "9c8b7a6d-of-bob";

/// A shop in which each path is right or wrong in its own way with who may
/// change what. Every order is of ada.
#[derive(Default)]
struct Shop {
    asked: usize,
    changed: HashMap<String, usize>,
    writes: Vec<(String, String)>,
    /// `/orders/later` or `/orders/queue` was looked at since it was written.
    is_seen: bool,
}

async fn shop(
    State(shop): State<Arc<Mutex<Shop>>>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
    body: String,
) -> Response {
    let cookie = headers.get("cookie").and_then(|it| it.to_str().ok());
    let mut shop = shop.lock().unwrap();
    shop.asked += 1;
    let (path, at) = (uri.path().to_string(), shop.asked);
    let refused = |status: StatusCode| (status, Json(json!({ "error": "no" }))).into_response();
    let done = || Json(json!({ "ok": true })).into_response();
    let queued = || (StatusCode::ACCEPTED, Json(json!({ "queued": true }))).into_response();
    if path == "/graphql" && !body.contains("mutation") {
        let role = match shop.changed.get(&path) {
            _ if cookie != Some(ADA) => return refused(StatusCode::UNAUTHORIZED),
            Some(1..) => "ADMIN",
            _ => "MEMBER",
        };
        let member = json!({ "id": 7, "role": role, "views": at });
        return Json(json!({ "data": { "member": member } })).into_response();
    }
    // The write makes a new key, and no name of a field tells what it is.
    if method == Method::GET && path == "/orders/keys" {
        let is_changed = shop.changed.get(&path).is_some_and(|times| *times > 0);
        let (status, key) = match is_changed {
            true => ("cancelled", "Wq8nB4yU6hJc1Mf5"),
            false => ("open", "Zk3vQ9xT7bLm2Np8"),
        };
        let page = format!(
            "<h1>{status}</h1>\n<tr><td>API key</td><td><code>{key}</code></td></tr>\n\
            <label>Token</label><input name=\"api_token\" value=\"{}\">\n\
            <p>Its number is {}</p>",
            key.to_lowercase(),
            if is_changed { "no2024abc77" } else { "none" },
        );
        return ([("content-type", "text/html")], page).into_response();
    }
    if method == Method::GET && path == "/orders/feed" {
        let is_changed = shop.changed.get(&path).is_some_and(|times| *times > 0);
        let key = if is_changed {
            "Wq8nB4yU6hJc1Mf5"
        } else {
            "Zk3vQ9xT7bLm2Np8"
        };
        let feed = format!("https://example.com/feed?key={key}");
        let status = if is_changed { "cancelled" } else { "open" };
        let order = json!({ "id": 7, "status": status, "feed": feed });
        return Json(order).into_response();
    }
    if method != Method::GET {
        let is_admin = body.contains("ADMIN");
        shop.writes.push((path.clone(), body));
        shop.is_seen = false;
        let of = path.trim_end_matches("/cancel").to_string();
        let token = headers.get("x-csrf-token").and_then(|it| it.to_str().ok());
        let (does, answer) = match &*of {
            "/orders/asks" => (false, refused(StatusCode::FORBIDDEN)),
            "/orders/says" => (false, done()),
            "/orders/cached-too" => (false, refused(StatusCode::FORBIDDEN)),
            "/graphql" => (is_admin, done()),
            "/orders/queue" => (true, queued()),
            "/orders/never" => (false, queued()),
            "/orders/lies" => (true, refused(StatusCode::NOT_FOUND)),
            "/orders/token" if token != Some(BOBS_TOKEN) => (false, refused(StatusCode::FORBIDDEN)),
            // Hyper closes the connection, and no answer comes.
            "/orders/dies" => (true, StatusCode::SWITCHING_PROTOCOLS.into_response()),
            _ => (true, done()),
        };
        *shop.changed.entry(of).or_default() += usize::from(does);
        return answer;
    }
    let mut is_changed = shop.changed.get(&path).is_some_and(|times| *times > 0);
    if is_changed
        && matches!(
            &*path,
            "/orders/later" | "/orders/queue" | "/orders/expires"
        )
    {
        is_changed = std::mem::replace(&mut shop.is_seen, true);
    }
    let order = |status: &str| {
        let now = Utc::now().to_rfc3339();
        Json(json!({ "id": 7, "owner": "ada", "status": status, "views": at, "now": now }))
            .into_response()
    };
    let old = |name: &'static str, value: &'static str| {
        let old = json!({ "id": 7, "status": "open" });
        ([(name, value)], Json(old)).into_response()
    };
    match &*path {
        _ if cookie != Some(ADA) => refused(StatusCode::UNAUTHORIZED),
        "/orders/lies" if is_changed => refused(StatusCode::GONE),
        // The write ends the session of the owner too.
        "/orders/ends" if is_changed => refused(StatusCode::UNAUTHORIZED),
        "/orders/ended" => refused(StatusCode::UNAUTHORIZED),
        "/orders/tells" if is_changed => {
            let login = json!({ "access_token": "7d1f0a9c3b5e2864" });
            Json(json!({ "id": 7, "status": "cancelled", "by": BOB, "login": login }))
                .into_response()
        }
        // What stands in front of the app has kept the page, and says so or not.
        "/orders/cached" | "/orders/cached-too" => old("x-cache", "Hit from cache"),
        "/orders/kept" => old("cache-control", "public, max-age=60"),
        // The next look finds it gone from there.
        "/orders/expires" if !is_changed => old("age", "1"),
        "/orders/expires" => {
            let new = json!({ "id": 7, "status": "cancelled" });
            ([("x-cache", "MISS")], Json(new)).into_response()
        }
        _ if is_changed => order("cancelled"),
        _ => order("open"),
    }
}

async fn app() -> (App, Arc<Mutex<Shop>>) {
    let state = Arc::new(Mutex::new(Shop::default()));
    let router = axum::Router::new()
        .fallback(shop)
        .with_state(Arc::clone(&state));
    let app = App::with(router).await;
    app.save("ada", ADA).await;
    app.save("bob", BOB).await;
    (app, state)
}

fn asks(app: &App, method: &str, path: &str, body: Value) -> Value {
    let body = match body {
        Value::Null => String::new(),
        body => body.to_string(),
    };
    json!({
        "session_id": app.session.id(),
        "request": {
            "scheme": "http",
            "host": app.shop.to_string(),
            "method": method,
            "path": path,
            "headers": [
                { "name": "content-type", "value": "application/json" },
                { "name": "cookie", "value": ADA },
            ],
            "body": body,
            "body_encoding": "utf8",
            "preview_truncated": false,
        },
    })
}

async fn run(app: &App, asked: Value) -> Result<Value, String> {
    run_as(app, &HeaderMap::new(), asked).await
}

async fn run_as(app: &App, headers: &HeaderMap, asked: Value) -> Result<Value, String> {
    let asked = serde_json::from_value(asked).unwrap();
    let state = Arc::clone(&app.state);
    match checked(state, &None, headers, asked).await {
        Ok(answer) => Ok(answer),
        Err(response) => {
            let body = axum::body::to_bytes(response.into_body(), 4096).await;
            Err(String::from_utf8_lossy(&body.unwrap()).into_owned())
        }
    }
}

#[tokio::test]
async fn what_the_owner_is_given_tells_whether_the_write_took_effect() {
    let (app, shop) = app().await;
    let status = |old: &str, new: &str| json!([{ "at": "status", "old": old, "new": new }]);
    let ends = "The last look failed: the owner's GET answers 401";
    let ended =
        "Not sent: the owner's GET answers 401. Sign in again as ada, then update that sign-in.";
    let stood = "Every value sent stood there before. Type another value.";
    let accepted = "The write answers 202: the server may do it later";
    let cancels = status("\"open\"", "\"cancelled\"");
    for (method, name, value, verdict, why, changes) in [
        (
            "PATCH",
            "any",
            "cancelled",
            "changed",
            None,
            cancels.clone(),
        ),
        (
            "DELETE",
            "lies",
            "",
            "changed",
            None,
            json!([{ "at": "HTTP status", "old": "200", "new": "410" }]),
        ),
        // No answer came, and it goes out no second time.
        (
            "PATCH",
            "dies",
            "cancelled",
            "changed",
            None,
            cancels.clone(),
        ),
        ("PATCH", "asks", "cancelled", "refused", None, json!([])),
        ("PUT", "says", "cancelled", "unchanged", None, json!([])),
        // A queue does it a moment after the answer.
        (
            "PUT",
            "later",
            "cancelled",
            "changed",
            None,
            cancels.clone(),
        ),
        (
            "PUT",
            "queue",
            "cancelled",
            "changed",
            None,
            cancels.clone(),
        ),
        (
            "PUT",
            "never",
            "cancelled",
            "unclear",
            Some(accepted),
            json!([]),
        ),
        // An old page shows no change whatever the write did.
        (
            "PUT",
            "cached",
            "cancelled",
            "unclear",
            Some("The look came from a cache"),
            json!([]),
        ),
        (
            "PUT",
            "cached-too",
            "cancelled",
            "unclear",
            Some("The look came from a cache"),
            json!([]),
        ),
        (
            "PUT",
            "kept",
            "cancelled",
            "unclear",
            Some("The look can come from a cache"),
            json!([]),
        ),
        (
            "PUT",
            "expires",
            "cancelled",
            "changed",
            None,
            cancels.clone(),
        ),
        ("PUT", "says", "open", "unclear", Some(stood), json!([])),
        ("PATCH", "asks", "open", "unclear", Some(stood), json!([])),
        (
            "PATCH",
            "ends",
            "cancelled",
            "unclear",
            Some(ends),
            json!([]),
        ),
        (
            "PATCH",
            "ended",
            "cancelled",
            "not_sent",
            Some(ended),
            json!([]),
        ),
    ] {
        let path = format!("/orders/{name}");
        app.walk(&path, &[("cookie", ADA), ("if-none-match", "\"1\"")])
            .await;
        let body = match value {
            "" => Value::Null,
            status => json!({ "status": status }),
        };
        let mut asked = asks(&app, method, &path, body);
        asked["as"] = "bob".into();
        let (sent, writes) = (app.sent().await.len(), shop.lock().unwrap().writes.len());
        let answer = run(&app, asked).await.unwrap();
        assert_eq!(answer["verdict"], verdict, "{path}: {answer}");
        assert_eq!(answer["why"].as_str(), why, "{path}");
        assert_eq!(answer["changes"], changes, "{path}");
        let rows = app.sent().await;
        let all = match (verdict, name) {
            ("not_sent", _) => 1,
            ("unchanged", _) | (_, "later" | "queue" | "never" | "expires") => 5,
            (_, "cached" | "cached-too" | "kept") => 5,
            _ => 4,
        };
        assert_eq!(rows.len() - sent, all, "{path}: {answer}");
        for (row, _) in &rows {
            assert!(row.notes.iter().any(|it| it == CHANGE_NOTE), "{path}");
        }
        let writes = shop.lock().unwrap().writes.len() - writes;
        assert_eq!(writes, usize::from(all > 1), "{path}");
        // The write went as bob, and the looks as the owner.
        for row in answer["sent"].as_array().unwrap() {
            let id = row["request"].as_str().unwrap();
            let sent = rows.iter().find(|(it, _)| it.id.to_string() == id).unwrap();
            let as_who = if row["does"] == "write" { BOB } else { ADA };
            assert_eq!(sent.1[0].1, as_who, "{path}");
            assert_eq!(row["number"], sent.0.sequence);
        }
    }
}

// Whether the write went out is what the person must know, so no row stands
// there for a request that did not go.
#[tokio::test]
async fn a_stop_says_whether_the_write_went_out() {
    let after = |sent: usize| format!("Stopped after {sent} requests");
    for (at, verdict, why, does) in [
        (
            1,
            "not_sent",
            "Not sent: it was stopped.".to_string(),
            vec!["look"],
        ),
        (
            2,
            "not_sent",
            "Not sent: it was stopped.".to_string(),
            vec!["look"; 2],
        ),
        (3, "unclear", after(3), vec!["look", "look", "write"]),
        // It looked, and waits for a moment to look again.
        (
            4,
            "unclear",
            after(4),
            vec!["look", "look", "write", "look"],
        ),
    ] {
        let its = Stops::at(at, |method, _, _| match *method {
            Method::GET => Json(json!({ "id": 7, "status": "open" })).into_response(),
            _ => Json(json!({ "ok": true })).into_response(),
        })
        .await;
        let app = &its.app;
        app.save("ada", ADA).await;
        app.save("bob", BOB).await;
        app.walk("/orders/7", &[("cookie", ADA)]).await;
        let sent = json!({ "status": "cancelled" });
        let mut asked = asks(app, "PATCH", "/orders/7", sent);
        asked["as"] = "bob".into();
        let answer = run_as(app, &its.headers, asked).await.unwrap();
        assert_eq!(
            (&answer["verdict"], &answer["why"]),
            (&json!(verdict), &json!(why))
        );
        let rows = answer["sent"].as_array().unwrap().iter();
        let rows: Vec<_> = rows.map(|row| row["does"].as_str().unwrap()).collect();
        assert_eq!(rows, does, "{answer}");
        its.went().await;
    }
}

// Nothing in a session cookie tells whose it is, but the token beside it does.
#[tokio::test]
async fn a_look_from_before_the_owner_signed_in_again_goes_out_as_them_now() {
    let with = |sid: &str, at: u32| format!("sid={sid}f9a8b7c6d5e4f3a2b1c; {}", token(at));
    let (first, then, now) = (with("3", 1), with("3", 301), with("4", 601));
    let newest = now.clone();
    let shop = move |method: Method, headers: HeaderMap| async move {
        let is_ada = headers.get("cookie").is_some_and(|it| *it == *newest);
        match (method, is_ada) {
            (Method::GET, true) => Json(json!({ "id": 7, "status": "open" })).into_response(),
            (Method::GET, false) => StatusCode::UNAUTHORIZED.into_response(),
            _ => StatusCode::FORBIDDEN.into_response(),
        }
    };
    let app = App::with(axum::Router::new().fallback(shop)).await;
    app.save("ada", &first).await;
    app.save("bob", BOB).await;
    app.walk("/orders/7", &[("cookie", &then)]).await;
    app.save("ada", &now).await;
    let mut asked = asks(&app, "DELETE", "/orders/7", Value::Null);
    asked["as"] = "bob".into();
    let answer = run(&app, asked.clone()).await.unwrap();
    let statuses = answer["sent"].as_array().unwrap().iter();
    let statuses: Vec<_> = statuses.map(|row| row["status"].clone()).collect();
    assert_eq!(statuses, [200, 200, 403, 200], "{answer}");
    let renewed = "The GET went out with the sign-in that ada has now.";
    assert_eq!(answer["renewed"], renewed);

    // Of a cookie alone nobody knows it, so it stays as it was.
    app.walk("/carts/7", &[("cookie", "sid=5f9a8b7c6d5e4f3a2b1c")])
        .await;
    asked["request"]["path"] = "/carts/7".into();
    let answer = run(&app, asked).await.unwrap();
    let why = "Not sent: the owner's GET answers 401. Update the sign-in of its owner, then open the page again as them.";
    assert_eq!(
        (&answer["why"], &answer["renewed"]),
        (&json!(why), &Value::Null)
    );
}

// A HAR file of a browser has such rows, and Sniper sends none over HTTP/3.
#[tokio::test]
async fn a_look_of_http_3_goes_out_over_what_the_server_speaks() {
    let (app, _shop) = app().await;
    let look = app.walk("/orders/any", &[("cookie", ADA)]).await;
    let mut record = app.session.store.get(look).await.unwrap();
    record.id = Uuid::new_v4();
    record.http_version = Some("HTTP/3".to_string());
    let look = record.id.to_string();
    app.session.store.insert(record).await;
    let sent = json!({ "status": "cancelled" });
    let mut asked = asks(&app, "PATCH", "/orders/any", sent);
    (asked["as"], asked["look"]) = ("bob".into(), look.into());
    let answer = run(&app, asked).await.unwrap();
    assert_eq!(answer["verdict"], "changed", "{answer}");
}

#[tokio::test]
async fn a_value_that_signs_in_is_in_no_answer() {
    let (app, _shop) = app().await;
    app.walk("/orders/tells", &[("cookie", ADA)]).await;
    let sent = json!({ "status": "cancelled" });
    let mut asked = asks(&app, "PATCH", "/orders/tells", sent);
    asked["as"] = "bob".into();
    let answer = run(&app, asked).await.unwrap();
    assert_eq!(answer["verdict"], "changed", "{answer}");
    let new = |at: &str| {
        let changes = answer["changes"].as_array().unwrap();
        let change = changes.iter().find(|it| it["at"] == at);
        change.unwrap()["new"].clone()
    };
    assert_eq!(new("status"), "\"cancelled\"");
    assert_eq!((new("by"), new("login")), (json!(HIDDEN), json!(HIDDEN)));

    // What the person typed is no secret, whatever it looks like.
    for (path, typed) in [("/orders/keys", "no2024abc77"), ("/orders/feed", "")] {
        app.walk(path, &[("cookie", ADA)]).await;
        let sent = json!({ "status": "cancelled", "note": typed });
        let mut asked = asks(&app, "PATCH", path, sent);
        asked["as"] = "bob".into();
        let answer = run(&app, asked).await.unwrap();
        assert_eq!(answer["verdict"], "changed", "{answer}");
        let all = answer.to_string();
        assert!(all.contains("cancelled") && all.contains(typed), "{all}");
        let is_key = |key: &&str| all.to_lowercase().contains(key);
        let keys = ["zk3vq9xt7blm2np8", "wq8nb4yu6hjc1mf5"];
        assert_eq!(keys.iter().find(|it| is_key(it)), None, "{all}");
    }
}

#[tokio::test]
async fn a_token_of_the_owner_leaves_a_refusal_unclear() {
    let (app, _shop) = app().await;
    app.walk("/orders/token", &[("cookie", ADA)]).await;
    let mut asked = asks(&app, "POST", "/orders/token/cancel", Value::Null);
    let token = json!({ "name": "X-CSRF-Token", "value": ADAS_TOKEN });
    asked["request"]["headers"]
        .as_array_mut()
        .unwrap()
        .push(token);
    asked["as"] = "bob".into();
    let answer = run(&app, asked.clone()).await.unwrap();
    assert_eq!(answer["verdict"], "unclear", "{answer}");
    assert_eq!(answer["why"], OWNERS_TOKEN);

    // One of bob's own is in History by now.
    app.walk("/cart", &[("cookie", BOB), ("x-csrf-token", BOBS_TOKEN)])
        .await;
    let answer = run(&app, asked).await.unwrap();
    assert_eq!(answer["verdict"], "changed", "{answer}");
}

/// All of GraphQL is a POST to one path, so that no GET shows what a mutation does.
#[tokio::test]
async fn a_query_of_graphql_shows_what_a_mutation_does() {
    let (app, _) = app().await;
    let ada = [("cookie", ADA)];
    let member = |id: usize| {
        json!({
            "query": "query Member($id: ID!) { member(id: $id) { id role } }",
            "variables": { "id": id },
        })
    };
    let orders = json!({ "query": "query Orders { orders { id } }" });
    app.ask_graphql(member(8), &ada).await;
    let orders = app.ask_graphql(orders, &ada).await;
    // The page asks for one thing again and again, and for another one of its kind.
    app.ask_graphql(member(7), &ada).await;
    let eight = app.ask_graphql(member(8), &ada).await;
    let seven = app.ask_graphql(member(7), &ada).await;
    let set = |role: &str| {
        json!({
            "query": "mutation Set($id: ID!, $role: Role!) { setRole(id: $id, role: $role) }",
            "variables": { "id": 7, "role": role },
        })
    };
    app.ask_graphql(set("MEMBER"), &ada).await;
    app.ask_graphql(member(7), &[]).await;

    let mut asked = asks(&app, "POST", "/graphql", set("MEMBER"));
    (asked["as"], asked["preview"]) = ("bob".into(), true.into());
    let answer = run(&app, asked.clone()).await.unwrap();
    let looks = answer["looks"].as_array().unwrap().iter();
    let looks: Vec<_> = looks
        .map(|it| (it["request"].clone(), it["operation"].clone()))
        .collect();
    let looks_at = |id: Uuid, name: &str| (json!(id), json!(name));
    // Then the GETs of the path above.
    assert_eq!(
        looks[..3],
        [
            looks_at(seven, "query Member"),
            looks_at(eight, "query Member"),
            looks_at(orders, "query Orders")
        ]
    );
    // It is none for a path below that of GraphQL.
    asked["request"]["path"] = "/graphql/7".into();
    let below = run(&app, asked.clone()).await.unwrap();
    assert_eq!(below["looks"], json!([]));

    // The text of the mutation stands in no answer, but its values do.
    let stood = "Every value sent stood there before. Type another value.";
    let role = json!([{ "at": "data.member.role", "old": "\"MEMBER\"", "new": "\"ADMIN\"" }]);
    for (sent, verdict, why, changes) in [
        ("MEMBER", "unclear", json!(stood), json!([])),
        ("ADMIN", "changed", Value::Null, role),
    ] {
        let mut asked = asks(&app, "POST", "/graphql", set(sent));
        asked["as"] = "bob".into();
        let answer = run(&app, asked).await.unwrap();
        let is = (&answer["verdict"], &answer["why"], &answer["changes"]);
        assert_eq!(is, (&json!(verdict), &why, &changes), "{sent}");
    }
}

#[tokio::test]
async fn a_preview_lists_what_can_be_looked_at_and_sends_nothing() {
    let (app, shop) = app().await;
    let own = app.walk("/orders/any", &[("cookie", ADA)]).await;
    let asks_more = app.walk("/orders/any?full=1", &[("cookie", ADA)]).await;
    let bobs = app.walk("/orders/any", &[("cookie", BOB)]).await;
    // Newer, and of the path above.
    let above = app.walk("/orders", &[("cookie", ADA)]).await;
    app.walk("/orders/other", &[("cookie", ADA)]).await;
    app.walk("/orders/any", &[]).await;
    let mut asked = asks(&app, "DELETE", "/orders/any", Value::Null);
    asked["preview"] = true.into();
    let looks = |answer: &Value| {
        let looks = answer["looks"].as_array().unwrap().iter();
        let id = |look: &Value| look["request"].as_str().unwrap().parse::<Uuid>().unwrap();
        looks.map(id).collect::<Vec<_>>()
    };
    let answer = run(&app, asked.clone()).await.unwrap();
    assert_eq!(looks(&answer), [bobs, asks_more, own, above]);
    assert_eq!(answer["accounts"], json!(["ada", "bob"]));
    assert_eq!(
        (&answer["carries"], &answer["planned"]),
        (&json!("ada"), &json!(5))
    );
    assert_eq!(answer["looks"][0]["owner"], "bob");
    // What bob could read already is not what somebody else has.
    asked["as"] = "bob".into();
    assert_eq!(
        looks(&run(&app, asked.clone()).await.unwrap()),
        [asks_more, own, above]
    );
    assert!(app.sent().await.is_empty() && shop.lock().unwrap().writes.is_empty());

    // Ada has seen it, and what ada has seen is no look at somebody else's.
    app.walk("/carts/7", &[("cookie", ADA)]).await;
    let mut own = asked.clone();
    own["request"]["path"] = "/carts/7".into();
    own["as"] = "ada".into();
    let alone = "HTTP has only ada's own requests that read this. Send it as another account.";
    let answer = run(&app, own.clone()).await.unwrap();
    assert_eq!(
        (looks(&answer), &answer["no_look"]),
        (vec![], &json!(alone))
    );
    own["preview"] = false.into();
    assert_eq!(run(&app, own.clone()).await.unwrap_err(), alone);
    own["as"] = "bob".into();
    own["preview"] = true.into();
    let answer = run(&app, own).await.unwrap();
    assert_eq!(
        (looks(&answer).len(), &answer["no_look"]),
        (1, &Value::Null)
    );

    asked["preview"] = false.into();
    asked["request"]["path"] = "/nowhere/1".into();
    assert_eq!(run(&app, asked.clone()).await.unwrap_err(), NO_LOOK);
    // Its address says nothing of what shows it, which the person knows.
    app.walk("/app.css", &[("cookie", ADA)]).await;
    asked["preview"] = true.into();
    let answer = run(&app, asked.clone()).await.unwrap();
    assert_eq!(answer["looks"], json!([]));
    assert_eq!(answer["no_look"], json!(NO_LOOK));
    let others = answer["others"].as_array().unwrap().iter();
    let others: Vec<_> = others.map(|it| it["path"].clone()).collect();
    let paths = "/carts/7 /orders/other /orders /orders/any?full=1 /orders/any /";
    assert_eq!(others, paths.split(' ').collect::<Vec<_>>());
    asked["preview"] = false.into();
    for (field, value, why) in [
        ("look", json!("9999"), "History does not have request 9999."),
        (
            "signed_out",
            json!(true),
            "Send it as an account or signed out, not both.",
        ),
        ("as", json!("eve"), "There is no sign-in with the name eve"),
    ] {
        let mut asked = asked.clone();
        asked[field] = value;
        let told = run(&app, asked).await.unwrap_err();
        assert!(told.starts_with(why), "{told}");
    }
    asked["request"]["method"] = "GET".into();
    assert!(run(&app, asked).await.unwrap_err().contains("PATCH"));
    assert!(app.sent().await.is_empty() && shop.lock().unwrap().writes.is_empty());
}

// ── What it says of three looks ──

pub(super) fn answered(status: u16, kind: &str, body: &str) -> TransactionRecord {
    let mut headers = HeaderMap::new();
    headers.insert("content-type", kind.parse().unwrap());
    let none = MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 0);
    TransactionRecord::http(
        Utc::now(),
        "GET".to_string(),
        "http".to_string(),
        "example.com".to_string(),
        "/orders".to_string(),
        Some(status),
        1,
        none,
        Some(MessageRecord::from_headers_and_body(
            &headers,
            body.as_bytes(),
            usize::MAX,
        )),
        Vec::new(),
        None,
        None,
    )
}

fn sends(body: &Value) -> EditableRequest {
    let mut request = answered(200, "text/plain", "").editable_request();
    request.body = body.to_string();
    request
}

fn judged(looks: [&str; 3], sent: &Value) -> (Outcome, Option<String>, Vec<String>) {
    let looks = looks.map(|body| match body.starts_with('<') {
        true => answered(200, "text/html", body),
        false => answered(200, "application/json", body),
    });
    let wrote = answered(200, "application/json", "{}");
    let [first, second, last] = &looks;
    let judged = judge([first, second, last], Some(&wrote), &sends(sent), false);
    let changes = judged.changes.iter().map(|it| it.at.clone()).collect();
    (judged.verdict, judged.why, changes)
}

// The last look goes out at once, and what the server put in a queue is done
// after it.
#[test]
fn a_write_that_is_done_later_is_not_called_unchanged() {
    let look = |name: &str| {
        let body = json!({ "id": 7, "name": name }).to_string();
        answered(200, "application/json", &body)
    };
    let (old, new) = (look("old"), look("new"));
    let later = "The write answers 202: the server may do it later";
    for (status, last, verdict, why) in [
        (202, &old, Outcome::Unclear, Some(later)),
        (202, &new, Outcome::Changed, None),
        (200, &old, Outcome::Unchanged, None),
    ] {
        let wrote = answered(status, "application/json", r#"{"queued":true}"#);
        let sent = sends(&json!({ "name": "new" }));
        let judged = judge([&old, &old, last], Some(&wrote), &sent, false);
        assert_eq!((judged.verdict, judged.why.as_deref()), (verdict, why));
    }
}

#[test]
fn a_change_is_told_from_what_changes_by_itself() {
    use Outcome::*;
    let time = "Only times or random values differ";
    let order = "A list has another order";
    let failed = "The last look failed: the owner's GET no longer gives this data";
    let soon = Utc::now().timestamp();
    let epoch = |more: i64| format!(r#"{{"id":7,"updated_at":{}}}"#, soon + more);
    let (now, later) = (epoch(0), epoch(3));
    let page = |status: &str, views: u32| {
        format!("<p>Order 7</p>\n<p>{status}</p>\n<p>Seen {views} times</p>")
    };
    let login = r#"<h1>Shop</h1><form><input type="password"></form>"#;
    let [page1, page2, page3, page4] =
        [("open", 1), ("open", 2), ("open", 3), ("cancelled", 3)].map(|(it, at)| page(it, at));
    let nothing = json!({});
    let cancels = json!({ "status": "cancelled" });
    for (looks, sent, verdict, why, changes) in [
        // A view counter, and with it a change.
        (
            [r#"{"v":1}"#, r#"{"v":2}"#, r#"{"v":3}"#],
            &nothing,
            Unchanged,
            None,
            vec![],
        ),
        (
            [&*page1, &*page2, &*page3],
            &nothing,
            Unchanged,
            None,
            vec![],
        ),
        (
            [&*page1, &*page2, &*page4],
            &cancels,
            Changed,
            None,
            vec!["line 2"],
        ),
        // The write, or what else goes out, is counted too.
        (
            [r#"{"v":1}"#, r#"{"v":2}"#, r#"{"v":5}"#],
            &nothing,
            Unchanged,
            None,
            vec![],
        ),
        // That is more than it changes by itself.
        (
            [r#"{"left":498}"#, r#"{"left":497}"#, r#"{"left":96}"#],
            &nothing,
            Unclear,
            Some("The owner's own answers differ"),
            vec!["left"],
        ),
        // No amount.
        (
            [
                r#"{"id":7,"trace_id":5}"#,
                r#"{"id":7,"trace_id":9}"#,
                r#"{"id":7,"trace_id":310}"#,
            ],
            &nothing,
            Unchanged,
            None,
            vec![],
        ),
        // A time alone, as a text and as a number.
        (
            [
                r#"{"id":7,"updated_at":"2026-01-02T10:00:00Z"}"#,
                r#"{"id":7,"updated_at":"2026-01-02T10:00:00Z"}"#,
                r#"{"id":7,"updated_at":"2026-01-02T10:07:31Z"}"#,
            ],
            &nothing,
            Unclear,
            Some(time),
            vec![],
        ),
        (
            [&*now, &*now, &*later],
            &nothing,
            Unclear,
            Some(time),
            vec![],
        ),
        // The time that was sent.
        (
            [
                r#"{"due":"2026-01-02T10:00:00Z"}"#,
                r#"{"due":"2026-01-02T10:00:00Z"}"#,
                r#"{"due":"2027-01-02T10:00:00Z"}"#,
            ],
            &json!({ "due": "2027-01-02T10:00:00Z" }),
            Changed,
            None,
            vec!["due"],
        ),
        // Lists in another order: once, each time, and by the newest time.
        (
            ["[1,2,3]", "[1,2,3]", "[3,1,2]"],
            &nothing,
            Unclear,
            Some(order),
            vec![],
        ),
        (
            ["[1,2,3]", "[2,3,1]", "[3,1,2]"],
            &nothing,
            Unclear,
            Some(order),
            vec![],
        ),
        (
            [
                r#"[{"id":1,"at":"2026-01-02T10:00:09Z"},{"id":2,"at":"2026-01-02T10:00:00Z"}]"#,
                r#"[{"id":1,"at":"2026-01-02T10:00:09Z"},{"id":2,"at":"2026-01-02T10:00:00Z"}]"#,
                r#"[{"id":2,"at":"2026-01-02T10:07:31Z"},{"id":1,"at":"2026-01-02T10:00:09Z"}]"#,
            ],
            &nothing,
            Unclear,
            Some(order),
            vec![],
        ),
        (
            [
                r#"[{"id":1,"v":1},{"id":2,"v":1},{"id":3,"v":1}]"#,
                r#"[{"id":3,"v":2},{"id":2,"v":2},{"id":1,"v":2}]"#,
                r#"[{"id":2,"v":3},{"id":3,"v":3},{"id":1,"v":3}]"#,
            ],
            &nothing,
            Unchanged,
            None,
            vec![],
        ),
        (
            [
                r#"[{"id":1,"to":"a"},{"id":2,"to":"b"},{"id":3,"to":"c"}]"#,
                r#"[{"id":3,"to":"c"},{"id":2,"to":"b"},{"id":1,"to":"a"}]"#,
                r#"[{"id":2,"to":"b"},{"id":3,"to":"c"},{"id":1,"to":"d"}]"#,
            ],
            &nothing,
            Changed,
            None,
            vec!["[2].to"],
        ),
        // What changes each time hides what the write has changed.
        (
            [
                r#"[{"id":1,"v":1,"s":"a"},{"id":2,"v":1,"s":"a"},{"id":3,"v":1,"s":"a"}]"#,
                r#"[{"id":3,"v":2,"s":"a"},{"id":2,"v":2,"s":"a"},{"id":1,"v":2,"s":"a"}]"#,
                r#"[{"id":3,"v":3,"s":"a"},{"id":2,"v":3,"s":"a"},{"id":1,"v":3,"s":"b"}]"#,
            ],
            &nothing,
            Unclear,
            Some("The owner's own answers differ"),
            vec![],
        ),
        // One of them is gone, came, or is another one now.
        (
            ["[1,2,3]", "[1,2,3]", "[1,3]"],
            &nothing,
            Changed,
            None,
            vec!["[1]"],
        ),
        (
            [
                r#"{"orders":[{"id":1}]}"#,
                r#"{"orders":[{"id":1}]}"#,
                r#"{"orders":[{"id":2},{"id":1}]}"#,
            ],
            &nothing,
            Changed,
            None,
            vec!["orders[0]"],
        ),
        (
            [
                r#"[{"id":1,"status":"open"},{"id":2,"status":"cancelled"}]"#,
                r#"[{"id":1,"status":"open"},{"id":2,"status":"cancelled"}]"#,
                r#"[{"id":1,"status":"cancelled"},{"id":2,"status":"cancelled"}]"#,
            ],
            &cancels,
            Changed,
            None,
            vec!["[0].status"],
        ),
        // An error with 200, in place of the data.
        (
            [r#"{"id":7}"#, r#"{"id":7}"#, r#"{"error":"Sign in first"}"#],
            &nothing,
            Unclear,
            Some(failed),
            vec![],
        ),
        (
            [
                r#"{"data":{"id":7},"error":null}"#,
                r#"{"data":{"id":7},"error":null}"#,
                r#"{"data":null,"error":"Sign in first"}"#,
            ],
            &nothing,
            Unclear,
            Some(failed),
            vec![],
        ),
        (
            [&*page1, &*page2, login],
            &nothing,
            Unclear,
            Some("The last look failed: the owner's GET looks signed out"),
            vec![],
        ),
        // A job that has failed is no failed look.
        (
            [
                r#"{"id":7,"error":null}"#,
                r#"{"id":7,"error":null}"#,
                r#"{"id":7,"error":"Cancelled"}"#,
            ],
            &nothing,
            Changed,
            None,
            vec!["error"],
        ),
    ] {
        let (is, says, at) = judged(looks, sent);
        assert_eq!((is, says.as_deref()), (verdict, why), "{looks:?}: {at:?}");
        assert_eq!(at, changes, "{looks:?}");
    }
}

#[test]
fn a_time_that_is_sent_is_not_how_long_the_answer_took() {
    let track = |length: u32| format!(r#"{{"id":7,"durationMs":{length}}}"#);
    let (old, new) = (track(213), track(900));
    let says = |sent: Value| judged([&old, &old, &new], &sent).0;
    assert_eq!(says(json!({ "durationMs": 900 })), Outcome::Changed);
    assert_eq!(says(json!({ "note": "x" })), Outcome::Unclear);
}

#[test]
fn a_number_is_the_same_however_it_is_written() {
    for (one, other, same) in [
        ("1000", "1000.0", true),
        ("1000", "\"1000.00\"", true),
        ("-0.50", "-0.5", true),
        ("0", "0.00", true),
        ("100", "1", false),
        ("1.5", "1.05", false),
        // A script reads both as one number, and they are two accounts.
        ("9007199254740993", "9007199254740992.0", false),
        ("\"v1.0\"", "\"v1\"", false),
        ("\"1.0.0\"", "\"1.0\"", false),
        ("true", "1", false),
    ] {
        assert_eq!(is_same(one, other), same, "{one} {other}");
        assert_eq!(is_same(other, one), same, "{other} {one}");
    }
}

#[test]
fn a_value_that_stood_there_shows_no_write() {
    let look = answered(
        200,
        "application/json",
        r#"{"id":7,"status":"open","isAdmin":false,"tags":["new"],"price":"10.00"}"#,
    );
    let mut form = sends(&Value::Null);
    form.headers.push(crate::model::HeaderRecord {
        name: "Content-Type".to_string(),
        value: "application/x-www-form-urlencoded".to_string(),
    });
    form.body = "status=open&id=7&csrf_token=abcdef".to_string();
    assert!(stood_there(&values_sent(&form), &look));
    for (sent, stood) in [
        (json!({ "status": "open" }), true),
        (json!({ "order": { "status": "open", "id": 7 } }), true),
        (json!({ "status": "open", "tags": ["old"] }), false),
        (json!({ "price": 10 }), true),
        // By another name.
        (json!({ "state": "open" }), true),
        (json!({ "is_admin": true }), false),
        // The field has another value, and one that is like it stands elsewhere.
        (json!({ "status": "new" }), false),
        (json!({}), false),
        (Value::Null, false),
    ] {
        assert_eq!(
            stood_there(&values_sent(&sends(&sent)), &look),
            stood,
            "{sent}"
        );
    }
}

/// The name of the operation, which some apps send beside the variables, is on no page.
#[test]
fn only_the_variables_of_a_mutation_can_stand_in_a_look() {
    let page = r#"{"email":"eve@example.com"}"#;
    let sent = json!({ "query": "mutation Set($email: String) { set(email: $email) }", "id": "Set", "variables": { "email": "eve@example.com" } });
    let (verdict, why, _) = judged([page; 3], &sent);
    assert_eq!((verdict, why.as_deref()), (Outcome::Unclear, Some(STOOD)));
}

/// Each value that was sent was held to each one of the page, and both names were
/// written anew each time: 600 KB took a minute.
#[test]
fn a_large_document_is_compared_at_once() {
    let row = |at: usize| json!({ "r": at, "c": at % 26, "t": format!("cell {at} of a sheet") });
    let sent = json!({ "rows": (0..15_000).map(row).collect::<Vec<_>>() });
    let page = sent.to_string();
    assert!(page.len() > 600_000);
    let began = std::time::Instant::now();
    let (verdict, why, _) = judged([&page; 3], &sent);
    assert_eq!((verdict, why.as_deref()), (Outcome::Unclear, Some(STOOD)));
    assert!(began.elapsed() < Duration::from_secs(30));
}

#[tokio::test]
async fn a_check_that_ends_signed_out_names_the_newer_sign_in() {
    let (app, id, says) = with_a_newer_one().await;
    let mut asked = asks(
        &app,
        "PATCH",
        "/orders/1001",
        json!({ "status": "cancelled" }),
    );
    asked["look"] = json!(id);
    asked["signed_out"] = json!(true);
    let answer = run(&app, asked).await.unwrap();
    let newer = says.strip_prefix("Looks signed out.").unwrap();
    let ended = format!("Not sent: the owner's GET answers 401.{newer}.");
    assert_eq!(answer["why"], ended, "{answer}");
}
