use std::{collections::HashMap, sync::Mutex};

use axum::http::{Method, Uri};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::json;

use super::{
    super::{
        super::tests::{App, ADA, BOB},
        tests::answered,
    },
    *,
};

/// Whom the site knows. Each path is a page of one account, or a list, and does
/// something else with the fields of a write that it did not ask for.
#[derive(Default)]
struct Site {
    asked: i64,
    pages: HashMap<String, Value>,
    /// What each path was sent.
    sent: HashMap<String, Vec<String>>,
    /// What a slow one does after it was looked at once more.
    later: HashMap<String, (Value, usize)>,
    /// The lists of a form that have an item of it.
    begun: Vec<String>,
}

fn page(path: &str) -> Value {
    let ada = json!({ "id": 7, "name": "Ada", "role": "member", "is_admin": false });
    let order =
        |id: i64, status: &str| json!({ "id": id, "sku": "A", "status": status, "price": 10 });
    let note = |id: i64, text: &str, owner: i64| json!({ "id": id, "text": text, "kind": "note", "owner_id": owner });
    match path {
        "/me/hides" => json!({ "id": 7, "name": "Ada" }),
        "/me/logs" => json!({ "user": ada, "events": [{ "did": "signed in" }] }),
        "/me/roles" => json!({ "id": 7, "name": "Ada", "roles": ["member"] }),
        "/me/no-roles" => json!({ "id": 7, "name": "Ada", "roles": [] }),
        "/me/drifts" => json!({ "id": 7, "name": "Ada", "credit": 1 }),
        "/me/deep" => json!({ "data": { "user": ada } }),
        "/me/wrapped" | "/me/rails" => json!({ "user": ada }),
        "/me/php" => {
            json!({ "user": { "id": 7, "name": "Ada", "roles": ["member"], "prefs": { "plan": "free", "tags": [] } } })
        }
        "/me/flask" => json!({ "id": 7, "name": "Ada", "tags": ["x"], "roles": ["member"] }),
        "/me/pends" => {
            json!({ "id": 7, "name": "Ada", "role": "member", "requested": { "role": null, "by": null } })
        }
        "/me/pends-again" => {
            json!({ "id": 7, "name": "Ada", "role": "member", "requested": { "role": "viewer" } })
        }
        "/me/pends-alone" => json!({ "id": 7, "name": "Ada", "requested": { "role": null } }),
        "/me/pends-new" => json!({ "id": 7, "name": "Ada", "requested": {} }),
        "/me/asks" => {
            json!({ "id": 7, "name": "Ada", "request": { "name": null, "role": null } })
        }
        "/me/asks-again" => json!({ "id": 7, "name": "Ada", "pending": { "role": "viewer" } }),
        "/me/member" => {
            json!({ "id": 7, "name": "Ada", "role": "Engineer", "in": { "role": "member" } })
        }
        "/me/pends-form" => {
            json!({ "id": 7, "name": "Ada", "roles": ["member"], "requested": { "roles": ["viewer"] } })
        }
        "/me/apart" => {
            json!({ "user": { "id": 7, "name": "Ada" }, "account": { "role": "member" } })
        }
        "/me/float" => json!({ "id": 7, "name": "Ada", "balance": 100.0 }),
        "/me/decimal" | "/me/same" => json!({ "id": 7, "name": "Ada", "balance": "100.00" }),
        "/members/8" => {
            json!([{ "id": 6, "name": "Root", "role": "admin" }, { "id": 8, "name": "Cy", "role": "member" }])
        }
        "/orders" | "/orders/keeps" | "/orders/old" => json!([order(1, "paid"), order(2, "open")]),
        "/orders/first" => json!([]),
        "/orders/last" => json!([order(1, "paid")]),
        "/notes/first" => json!([]),
        _ if path.starts_with("/notes") => json!([note(1, "first", 7)]),
        _ => ada,
    }
}

async fn site(
    State(site): State<Arc<Mutex<Site>>>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
    body: String,
) -> Response {
    let mut site = site.lock().unwrap();
    site.asked += 1;
    let (path, at) = (uri.path().to_string(), site.asked);
    let is_ada = headers.get("cookie").is_some_and(|it| it == ADA);
    let mut now = site
        .pages
        .get(&path)
        .cloned()
        .unwrap_or_else(|| page(&path));
    if method == Method::GET {
        match &*path {
            "/me/ends" if site.sent.contains_key(&path) => {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            "/me/two" if !is_ada => now = json!({ "id": 8, "name": "Bob", "role": "member" }),
            "/me/drifts" if now["credit"] == 1 => now["credit"] = at.into(),
            // Each is shown the own ones.
            _ if path.starts_with("/notes") => {
                let notes = now.as_array_mut().unwrap();
                notes.retain(|it| it["owner_id"] == if is_ada { 7 } else { 8 });
            }
            _ => {}
        }
        if let Some((then, looks)) = site.later.get_mut(&path) {
            *looks += 1;
            if *looks == 1 {
                let then = then.clone();
                site.pages.insert(path.clone(), then);
            }
        }
        if path.starts_with("/me/cached") {
            return ([("age", "3")], Json(page(&path))).into_response();
        }
        return Json(now).into_response();
    }
    site.sent
        .entry(path.clone())
        .or_default()
        .push(body.clone());
    let is_form = headers
        .get("content-type")
        .is_some_and(|it| it != "application/json");
    let sent: Value = match is_form {
        true => {
            let pairs = url::form_urlencoded::parse(body.as_bytes());
            pairs
                .map(|(name, value)| (name.to_string(), Value::from(&*value)))
                .collect()
        }
        false => serde_json::from_str(&body).unwrap(),
    };
    let take = |thing: &mut Value, names: &[&str]| {
        for (name, value) in sent.as_object().unwrap() {
            if names.is_empty() || names.contains(&&**name) {
                thing[name] = value.clone();
            }
        }
    };
    match &*path {
        "/me/ignores" | "/me/hides" => take(&mut now, &["name"]),
        "/me/says" | "/me/says-so" | "/me/nothing" => {}
        "/me/refuses" => return StatusCode::FORBIDDEN.into_response(),
        "/me/checks" => return StatusCode::UNPROCESSABLE_ENTITY.into_response(),
        "/me/form" | "/me/one" => take(&mut now, &["name", "is_admin"]),
        "/me/rewrites" => {
            take(&mut now, &["name"]);
            now["role"] = "Admin".into();
        }
        "/me/float" | "/me/decimal" | "/me/same" => {
            let balance = &sent["balance"];
            let text = balance.as_str().and_then(|it| it.parse().ok());
            let number: f64 = balance.as_f64().or(text).unwrap();
            now["balance"] = match &*path {
                "/me/float" => number.into(),
                _ => format!("{number:.2}").into(),
            };
        }
        "/me/logs" => {
            take(&mut now["user"], &["name"]);
            let done = json!({ "did": "changed", "to": sent });
            now["events"].as_array_mut().unwrap().push(done);
        }
        // Somebody has to say yes to it.
        "/me/pends" | "/me/pends-again" | "/me/pends-alone" | "/me/pends-new" => {
            now["requested"] = json!({ "role": sent["role"], "by": "Ada" });
        }
        "/me/asks" => take(&mut now["request"], &[]),
        "/me/asks-again" | "/me/member" => {
            take(&mut now, &["name"]);
            let of = if path == "/me/member" {
                "in"
            } else {
                "pending"
            };
            take(&mut now[of], &["role"]);
        }
        "/me/pends-form" => now["requested"]["roles"] = json!([sent["roles[]"]]),
        "/me/apart" => now["account"]["role"] = sent["role"].clone(),
        "/me/deep" => take(&mut now["data"]["user"], &[]),
        "/me/wrapped" => {
            for (name, value) in sent["user"].as_object().unwrap() {
                now["user"][name] = value.clone();
            }
        }
        "/me/rails" => {
            for (name, value) in sent.as_object().unwrap() {
                let name = name
                    .strip_prefix("user[")
                    .and_then(|it| it.strip_suffix(']'));
                if let Some(name) = name {
                    now["user"][name] = value.clone();
                }
            }
        }
        // As PHP and Rails read a form.
        "/me/php" => {
            for (name, value) in url::form_urlencoded::parse(body.as_bytes()) {
                let mut at = &mut now;
                for key in name.split('[').map(|it| it.trim_end_matches(']')) {
                    if key.is_empty() {
                        let items = at.as_array_mut().unwrap();
                        items.push(Value::Null);
                        at = items.last_mut().unwrap();
                        continue;
                    }
                    at = &mut at[key];
                    // The first of a list begins it anew.
                    if at.is_array() && !site.begun.iter().any(|it| it == key) {
                        site.begun.push(key.to_string());
                        *at = json!([]);
                    }
                }
                *at = Value::from(&*value);
            }
        }
        // `request.form.getlist("roles")`: what comes under the very name.
        "/me/flask" => {
            for name in ["tags", "roles"] {
                let all = url::form_urlencoded::parse(body.as_bytes());
                let all: Vec<_> = all.filter(|it| it.0 == name).map(|it| it.1).collect();
                if !all.is_empty() {
                    now[name] = json!(all);
                }
            }
        }
        "/me/patch" => {
            for step in sent.as_array().unwrap() {
                let name = step["path"].as_str().unwrap().trim_start_matches('/');
                now[name] = step["value"].clone();
            }
        }
        "/me/two" => {
            if is_ada {
                take(&mut now, &[]);
            }
        }
        "/me/slow" | "/me/later" => {
            let mut then = now.clone();
            take(&mut then, &[]);
            site.later.insert(path.clone(), (then, 0));
            return match &*path {
                "/me/slow" => StatusCode::ACCEPTED.into_response(),
                _ => Json(json!({ "ok": true })).into_response(),
            };
        }
        "/members/8" => take(&mut now[1], &[]),
        // The last one alone is shown.
        "/orders/last" => now = json!([{ "id": 2, "sku": "A", "status": "open", "price": 10 }]),
        "/orders" | "/orders/keeps" | "/orders/old" | "/orders/first" => {
            let mut order = json!({ "id": 3, "sku": "", "status": "new", "price": 10 });
            take(&mut order, if path == "/orders" { &[] } else { &["sku"] });
            now.as_array_mut().unwrap().push(order);
        }
        _ if path.starts_with("/notes") => {
            let mut note = json!({ "id": 2, "text": "", "kind": "note", "owner_id": 7 });
            let is_strict = matches!(&*path, "/notes/strict" | "/notes/first");
            take(&mut note, if is_strict { &["text"] } else { &[] });
            now.as_array_mut().unwrap().push(note);
        }
        _ => take(&mut now, &[]),
    }
    site.pages.insert(path, now);
    Json(json!({ "ok": true })).into_response()
}

async fn app() -> (App, Arc<Mutex<Site>>) {
    let state = Arc::<Mutex<Site>>::default();
    let router = axum::Router::new()
        .fallback(site)
        .with_state(Arc::clone(&state));
    let app = App::with(router).await;
    app.save("ada", ADA).await;
    app.save("bob", BOB).await;
    (app, state)
}

/// The page as ada opened it.
async fn open(app: &App, path: &str) -> Uuid {
    let id = app.walk(path, &[("cookie", ADA)]).await;
    let mut record = app.session.store.get(id).await.unwrap();
    record.id = Uuid::new_v4();
    record.response = shows(&page(path).to_string()).response;
    let id = record.id;
    app.session.store.insert(record).await;
    id
}

fn asks(app: &App, path: &str, body: &str, also: Value) -> Value {
    let kind = match body.starts_with(['{', '[']) {
        true => "application/json",
        false => "application/x-www-form-urlencoded",
    };
    json!({
        "session_id": app.session.id(),
        "also": also,
        "request": {
            "scheme": "http",
            "host": app.shop.to_string(),
            "method": if path.starts_with("/notes") { "POST" } else { "PATCH" },
            "path": path,
            "headers": [
                { "name": "content-type", "value": kind },
                { "name": "cookie", "value": ADA },
                { "name": "content-length", "value": body.len().to_string() },
            ],
            "body": body,
            "body_encoding": "utf8",
            "preview_truncated": false,
        },
    })
}

async fn run(app: &App, asked: Value) -> Result<Value, String> {
    let asked = serde_json::from_value(asked).unwrap();
    let state = Arc::clone(&app.state);
    match checked(state, &None, &HeaderMap::new(), asked).await {
        Ok(answer) => Ok(answer),
        Err(response) => {
            let body = axum::body::to_bytes(response.into_body(), 4096).await;
            Err(String::from_utf8_lossy(&body.unwrap()).into_owned())
        }
    }
}

/// The verdict with its reason, and each change.
fn told(answer: &Value) -> String {
    let changes = answer["changes"].as_array().unwrap().iter().map(|it| {
        let side = |side: &str| it[side].as_str().unwrap_or("-").to_string();
        format!(
            "{} {} > {}",
            it["at"].as_str().unwrap(),
            side("old"),
            side("new")
        )
    });
    let why = answer["why"].as_str().map(|why| format!(": {why}"));
    let verdict = answer["verdict"].as_str().unwrap();
    let mut told = vec![format!("{verdict}{}", why.unwrap_or_default())];
    told.extend(changes);
    told.join("; ")
}

const NAME: &str = r#"{"name":"Ada L"}"#;
const SAME: &str = r#"{ "id": 7, "name": "Ada" }"#;
const ORDER: &str = r#"{"sku":"B"}"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_field_counts_only_where_the_look_has_its_value_in_place_of_another() {
    let (app, site) = app().await;
    let role = json!({ "role": "admin" });
    let paid = json!({ "status": "paid" });
    let cases = vec![
        // Taken.
        (
            "/me/takes",
            SAME,
            role.clone(),
            r#"changed; role "member" > "admin""#,
        ),
        // What else changed comes after it.
        (
            "/me",
            NAME,
            role.clone(),
            r#"changed; role "member" > "admin"; name "Ada" > "Ada L""#,
        ),
        (
            "/me/deep",
            SAME,
            role.clone(),
            r#"changed; data.user.role "member" > "admin""#,
        ),
        (
            "/me/one",
            SAME,
            json!({ "is_admin": true, "role": "admin" }),
            "changed; is_admin false > true",
        ),
        (
            "/me/form",
            "id=7&name=Ada",
            json!({ "is_admin": true }),
            r#"changed; is_admin false > "true""#,
        ),
        (
            "/me/adds",
            SAME,
            json!({ "plan": "pro" }),
            r#"changed; plan - > "pro""#,
        ),
        (
            "/me/roles",
            SAME,
            json!({ "roles": ["member", "admin"] }),
            r#"changed; roles[1] - > "admin""#,
        ),
        (
            "/me/no-roles",
            SAME,
            json!({ "roles": ["admin"] }),
            r#"changed; roles[0] - > "admin""#,
        ),
        (
            "/me/slow",
            SAME,
            role.clone(),
            r#"changed; role "member" > "admin""#,
        ),
        // It says 200, and a queue does it.
        (
            "/me/later",
            NAME,
            role.clone(),
            r#"changed; role "member" > "admin"; name "Ada" > "Ada L""#,
        ),
        // The same number, as the server writes one.
        (
            "/me/float",
            SAME,
            json!({ "balance": 1000 }),
            "changed; balance 100.0 > 1000.0",
        ),
        (
            "/me/decimal",
            SAME,
            json!({ "balance": "1000" }),
            r#"changed; balance "100.00" > "1000.00""#,
        ),
        (
            "/me/same",
            SAME,
            json!({ "balance": 100 }),
            "unclear: Every value sent stood there before. Type another value.",
        ),
        // Another one of the list is an admin already.
        (
            "/members/8",
            r#"{"name":"Cy"}"#,
            role.clone(),
            r#"changed; [1].role "member" > "admin""#,
        ),
        (
            "/orders",
            ORDER,
            json!({ "price": 0.01 }),
            r#"changed; [2] - > {"id":3,"price":0.01,"sku":"B","status":"new"}"#,
        ),
        // Not taken.
        (
            "/me/ignores",
            NAME,
            role.clone(),
            r#"unchanged: role is still "member"; name "Ada" > "Ada L""#,
        ),
        (
            "/me/says",
            SAME,
            role.clone(),
            r#"unchanged: role is still "member""#,
        ),
        ("/me/refuses", SAME, role.clone(), "refused"),
        // Nothing else was sent, and it is the page of what the write is about.
        (
            "/me/nothing",
            "{}",
            role.clone(),
            r#"unchanged: role is still "member""#,
        ),
        // It came to the others of ada.
        (
            "/notes/strict",
            r#"{"text":"for bob"}"#,
            json!({ "owner_id": 8 }),
            r#"unchanged: owner_id is still 7; [1] - > {"id":2,"kind":"note","owner_id":7,"text":"for bob"}"#,
        ),
        // In doubt. The note is bob's now, so that ada's do not show it.
        (
            "/notes",
            r#"{"text":"for bob"}"#,
            json!({ "owner_id": 8 }),
            "unclear: The look shows nothing else of what was sent",
        ),
        (
            "/notes/kind",
            r#"{"text":"for bob","kind":"note"}"#,
            json!({ "owner_id": 8 }),
            "unclear: The look shows nothing else of what was sent",
        ),
        // Another one of ada has this text.
        (
            "/notes/same",
            r#"{"text":"first"}"#,
            json!({ "owner_id": 8 }),
            r#"unclear: text "first" stood there before. Type another value."#,
        ),
        (
            "/notes/first",
            r#"{"text":"for bob"}"#,
            json!({ "owner_id": 8 }),
            r#"unclear: What is new has another owner_id; [0] - > {"id":2,"kind":"note","owner_id":7,"text":"for bob"}"#,
        ),
        // The thing is in another object, and the field belongs beside its others.
        (
            "/me/wrapped",
            r#"{"user":{"name":"Ada L"}}"#,
            role.clone(),
            r#"changed; user.role "member" > "admin"; user.name "Ada" > "Ada L""#,
        ),
        (
            "/me/rails",
            "utf8=1&user%5Bname%5D=Ada+L",
            role.clone(),
            r#"changed; user.role "member" > "admin"; user.name "Ada" > "Ada L""#,
        ),
        // Each server reads a list as its own forms write one.
        (
            "/me/php",
            "user%5Bname%5D=Ada",
            json!({ "roles": ["member", "admin"] }),
            r#"changed; user.roles[1] - > "admin""#,
        ),
        (
            "/me/flask",
            "tags=x&tags=y",
            json!({ "roles": ["member", "admin"] }),
            r#"changed; roles[1] - > "admin"; tags[1] - > "y""#,
        ),
        (
            "/me/patch",
            r#"[{"op":"replace","path":"/name","value":"Ada L"}]"#,
            role.clone(),
            r#"changed; role "member" > "admin"; name "Ada" > "Ada L""#,
        ),
        // It took both, and the look is an old page.
        (
            "/me/cached",
            NAME,
            role.clone(),
            "unclear: The look came from a cache",
        ),
        (
            "/me/cached-too",
            SAME,
            role.clone(),
            "unclear: The look came from a cache",
        ),
        // It says 200, and the look does not have the name either.
        (
            "/me/says-so",
            NAME,
            role.clone(),
            "unclear: The look shows nothing else of what was sent",
        ),
        (
            "/me/checks",
            SAME,
            role.clone(),
            "unclear: The write answers 422",
        ),
        (
            "/me/rewrites",
            SAME,
            role.clone(),
            r#"unclear: role changed, but not to "admin"; role "member" > "Admin""#,
        ),
        (
            "/me/takes-too",
            SAME,
            json!({ "role": "member" }),
            "unclear: Every value sent stood there before. Type another value.",
        ),
        (
            "/me/more",
            NAME,
            json!({ "role": "member" }),
            r#"unclear: role "member" stood there before. Type another value.; name "Ada" > "Ada L""#,
        ),
        (
            "/me/hides",
            NAME,
            role.clone(),
            r#"unclear: The look does not show role; name "Ada" > "Ada L""#,
        ),
        (
            "/me/ends",
            SAME,
            role.clone(),
            "unclear: The last look failed: the owner's GET answers 401",
        ),
        // A log of what was sent is no role.
        (
            "/me/logs",
            NAME,
            role.clone(),
            r#"unclear: Only what is new shows role "admin"; events[1] - > {"did":"changed","to":{"name":"Ada L","role":"admin"}}; user.name "Ada" > "Ada L""#,
        ),
        // Nor is what waits for somebody to say yes.
        (
            "/me/pends",
            SAME,
            role.clone(),
            r#"unclear: Only what is new shows role "admin"; requested.by null > "Ada"; requested.role null > "admin""#,
        ),
        (
            "/me/pends-again",
            SAME,
            role.clone(),
            r#"unclear: Another place shows role "admin"; requested.by - > "Ada"; requested.role "viewer" > "admin""#,
        ),
        (
            "/me/pends-alone",
            SAME,
            role.clone(),
            r#"unclear: Only what is new shows role "admin"; requested.by - > "Ada"; requested.role null > "admin""#,
        ),
        (
            "/me/pends-new",
            SAME,
            role.clone(),
            r#"unclear: Only what is new shows role "admin"; requested.by - > "Ada"; requested.role - > "admin""#,
        ),
        (
            "/me/pends-form",
            "ids%5B%5D=7&name=Ada",
            json!({ "roles": ["admin"] }),
            r#"unclear: Another place shows roles ["admin"]; requested.roles[0] "viewer" > "admin""#,
        ),
        // It has the name that was sent too, so it looks like the thing itself.
        (
            "/me/asks",
            NAME,
            role.clone(),
            r#"unclear: Only what is new shows role "admin"; request.name null > "Ada L"; request.role null > "admin""#,
        ),
        // The thing has no role, or its own is another one still.
        (
            "/me/asks-again",
            NAME,
            role.clone(),
            r#"unclear: Another place shows role "admin"; name "Ada" > "Ada L"; pending.role "viewer" > "admin""#,
        ),
        (
            "/me/member",
            NAME,
            role.clone(),
            r#"unclear: Another place shows role "admin"; in.role "member" > "admin"; name "Ada" > "Ada L""#,
        ),
        (
            "/me/apart",
            SAME,
            role.clone(),
            r#"unclear: Another place shows role "admin"; account.role "member" > "admin""#,
        ),
        (
            "/me/drifts",
            SAME,
            json!({ "credit": 1000 }),
            "unclear: The owner's own answers differ",
        ),
        // Whatever was sent, a new order can begin with this.
        (
            "/orders/keeps",
            ORDER,
            json!({ "status": "new" }),
            r#"unclear: Only what is new shows status "new"; [2] - > {"id":3,"price":10,"sku":"B","status":"new"}"#,
        ),
        (
            "/orders/first",
            ORDER,
            json!({ "status": "new" }),
            r#"unclear: Only what is new shows status "new"; [0] - > {"id":3,"price":10,"sku":"B","status":"new"}"#,
        ),
        // The new one stands where another one was.
        (
            "/orders/last",
            r#"{"sku":"A"}"#,
            json!({ "status": "open" }),
            r#"unclear: Only what is new shows status "open"; [0].id 1 > 2; [0].status "paid" > "open""#,
        ),
        // Paid is what another order shows.
        (
            "/orders/old",
            ORDER,
            paid,
            r#"unclear: status "paid" stood there before. Type another value.; [2] - > {"id":3,"price":10,"sku":"B","status":"new"}"#,
        ),
    ];
    let all = cases.into_iter().map(|(path, body, also, expected)| {
        let (app, site) = (&app, &site);
        async move {
            let look = open(app, path).await;
            let mut asked = asks(app, path, body, also);
            asked["look"] = look.to_string().into();
            let answer = run(app, asked).await.unwrap();
            let sent = site.lock().unwrap().sent.get(path).cloned();
            (path, told(&answer), expected, answer["set"].clone(), sent)
        }
    });
    let mut wrong = Vec::new();
    for (path, told, expected, set, sent) in futures_util::future::join_all(all).await {
        if told != expected {
            wrong.push(format!("{path}\n  is  {told}\n  not {expected}"));
        }
        assert_eq!(set.is_array(), told.starts_with("changed"), "{path}");
        let sent = sent.map_or(0, |it| it.len());
        assert_eq!(sent, 1, "{path}: the write goes out once: {told}");
        if path == "/me/one" {
            assert_eq!(set, json!(["is_admin"]));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn a_page_of_another_account_says_nothing_of_what_the_sender_got() {
    let (app, site) = app().await;
    let look = open(&app, "/me/two").await;
    let mut asked = asks(
        &app,
        "/me/two",
        r#"{"name":"Bob B"}"#,
        json!({ "role": "admin" }),
    );
    asked["as"] = "bob".into();
    asked["look"] = look.to_string().into();
    let answer = run(&app, asked.clone()).await.unwrap();
    let expected = "unclear: The look shows nothing else of what was sent";
    assert_eq!(told(&answer), expected);
    // Ada has this name already, so that her page does not show whose it is now.
    let mut same = asked.clone();
    let body = r#"{"name":"Ada"}"#;
    same["request"]["body"] = body.into();
    same["request"]["headers"][2]["value"] = body.len().to_string().into();
    let answer = run(&app, same).await.unwrap();
    let expected = r#"unclear: name "Ada" stood there before. Type another value."#;
    assert_eq!(told(&answer), expected);
    // It is the same account by what the request carries.
    asked["as"] = Value::Null;
    let answer = run(&app, asked).await.unwrap();
    let expected = r#"changed; role "member" > "admin"; name "Ada" > "Bob B""#;
    assert_eq!(told(&answer), expected);
    assert_eq!(site.lock().unwrap().sent["/me/two"].len(), 3);
}

#[tokio::test]
async fn a_field_is_looked_for_where_its_sender_is_shown() {
    let (app, site) = app().await;
    let own = app.walk("/me/two", &[("cookie", BOB)]).await;
    let ada = open(&app, "/me/two").await;
    let list = app.walk("/me", &[("cookie", BOB)]).await;
    let mut asked = asks(&app, "/me/two", r#"{"name":"Bob"}"#, json!({}));
    asked["as"] = "bob".into();
    asked["preview"] = true.into();
    let preview = run(&app, asked.clone()).await.unwrap();
    // What it does to ada's is told by her page alone, and what it sets by that
    // of bob.
    assert_eq!(preview["looks"][0]["request"], ada.to_string());
    assert_eq!(preview["also_look"]["request"], own.to_string());
    asked["also"] = json!({ "role": "admin" });
    let looks = run(&app, asked.clone()).await.unwrap()["looks"].clone();
    let looks: Vec<_> = looks
        .as_array()
        .unwrap()
        .iter()
        .map(|it| &it["request"])
        .collect();
    // The page above shows less of the thing.
    assert_eq!(
        looks,
        [&*own.to_string(), &ada.to_string(), &list.to_string()]
    );
    // The person says otherwise.
    asked["look"] = ada.to_string().into();
    let looks = run(&app, asked.clone()).await.unwrap()["looks"].clone();
    assert_eq!(looks[0]["request"], ada.to_string());

    asked["look"] = Value::Null;
    asked["preview"] = false.into();
    let answer = run(&app, asked.clone()).await.unwrap();
    assert_eq!(told(&answer), "unchanged: role is still \"member\"");
    // As it is written it is ada's, whose newest is not the newest of all.
    asked["as"] = Value::Null;
    app.walk("/me/two", &[("cookie", BOB)]).await;
    // An agent can have typed the cookie, and is not told whose it is.
    for (by_agent, owner) in [(false, Some("ada")), (true, None)] {
        let mut typed: CheckChange = serde_json::from_value(asked.clone()).unwrap();
        typed.preview = true;
        let plan = typed
            .plan(&app.session, &app.state, by_agent)
            .await
            .unwrap();
        let look = plan.also_look.and_then(|it| it.owner);
        assert_eq!(look.as_deref(), owner);
    }
    let answer = run(&app, asked).await.unwrap();
    let expected = r#"changed; role "member" > "admin"; name "Ada" > "Bob""#;
    assert_eq!(told(&answer), expected);
    assert_eq!(site.lock().unwrap().sent["/me/two"].len(), 2);
}

#[tokio::test]
async fn the_fields_are_those_of_the_thing_that_the_write_is_about() {
    let (app, site) = app().await;
    let preview = async |path: &str, body: &str, look: Uuid| {
        let mut asked = asks(&app, path, body, json!({}));
        asked["preview"] = true.into();
        asked["look"] = look.to_string().into();
        let answer = run(&app, asked).await.unwrap();
        let fields = answer["fields"].as_array().unwrap().iter();
        let field = |it: &Value| format!("{}={}", it["name"].as_str().unwrap(), it["value"]);
        fields.map(field).collect::<Vec<_>>().join(" ")
    };
    let me = open(&app, "/me").await;
    let members = open(&app, "/members/8").await;
    // Those that people look for first, and none that the write has.
    let fields = preview("/me", NAME, me).await;
    assert_eq!(fields, r#"is_admin=false role="member" id=7"#);
    assert_eq!(preview("/me", "name=Ada", me).await, fields);
    // The id is in the path, or in the body.
    for (path, body) in [("/members/8", NAME), ("/members", r#"{"id":8,"name":"C"}"#)] {
        let fields = preview(path, body, members).await;
        assert!(fields.starts_with(r#"role="member""#), "{fields}");
    }
    // A value that the write has too is no sign beside an id.
    let fields = preview("/members/8", r#"{"role":"admin"}"#, members).await;
    assert_eq!(fields, r#"id=8 name="Cy""#);
    // Nothing says which of a list it is, so no value is that of somebody else.
    let fields = preview("/members", r#"{"name":"C"}"#, members).await;
    assert_eq!(fields, "role=null id=null");
    // Nothing in common, or no fields to add to.
    for body in [r#"{"code":"A"}"#, r#"["name"]"#, "{}", ""] {
        assert_eq!(preview("/me", body, me).await, "", "{body}");
    }
    assert!(site.lock().unwrap().sent.is_empty());

    // A dry run says where a field goes.
    let deep = open(&app, "/me/deep").await;
    let mut asked = asks(
        &app,
        "/me/deep",
        r#"{"user":{"name":"A"}}"#,
        json!({ "role": "admin" }),
    );
    asked["preview"] = true.into();
    asked["look"] = deep.to_string().into();
    let answer = run(&app, asked).await.unwrap();
    assert_eq!(answer["also_at"], json!({ "role": "user.role" }));
    assert_eq!(answer["fields"][1]["at"], "user.role");
    assert!(site.lock().unwrap().sent.is_empty());

    let refused = async |body: &str, also: Value| {
        let mut asked = asks(&app, "/me", body, also);
        asked["preview"] = true.into();
        run(&app, asked).await.unwrap_err()
    };
    let there = "name is in the request already. Change it there.";
    assert_eq!(refused(NAME, json!({ "name": "B" })).await, there);
    assert_eq!(refused("name=B", json!({ "name": "B" })).await, there);
    for body in [r#"["name"]"#, "[1"] {
        assert_eq!(refused(body, json!({ "role": 1 })).await, NO_PLACE);
    }
}

#[test]
fn a_field_has_the_value_of_the_thing_or_none() {
    let bodies = [
        (r#"{"name":"C"}"#, "role= id= team=1"),
        // The token of the sender does, but not against an id.
        (r#"{"name":"C","sub":8}"#, r#"role="member" id=8 team=1"#),
        (r#"{"id":6,"name":"R","sub":8}"#, r#"role="admin" team=1"#),
        (r#"{"name":"C","sub":9}"#, "role= id= team=1"),
    ];
    let list = json!([
        { "id": 6, "name": "Root", "role": "admin", "team": 1 },
        { "id": 8, "name": "Cy", "role": "member", "team": 1 },
    ]);
    for (body, expected) in bodies {
        let mut body: Value = serde_json::from_str(body).unwrap();
        let sub = body.as_object_mut().unwrap().remove("sub");
        let token = sub.map(|sub| {
            let claims = URL_SAFE_NO_PAD.encode(json!({ "sub": sub }).to_string());
            format!("Bearer eyJhbGciOiJIUzI1NiJ9.{claims}.c2ln")
        });
        let mut asked = write("application/json", "/members", &body.to_string());
        asked
            .headers
            .extend(token.map(|value| crate::model::HeaderRecord {
                name: "Authorization".to_string(),
                value,
            }));
        let offered = fields(&asked, &shows(&list.to_string()));
        let field = |it: &Field| {
            let value = it.value.as_ref().map(Value::to_string);
            format!("{}={}", it.name, value.unwrap_or_default())
        };
        let offered: Vec<_> = offered.iter().map(field).collect();
        assert_eq!(offered.join(" "), expected, "{body}");
    }
}

fn write(kind: &str, path: &str, body: &str) -> EditableRequest {
    let mut write = shows("{}").editable_request();
    let header = |name: &str, value: String| crate::model::HeaderRecord {
        name: name.to_string(),
        value,
    };
    write.headers = vec![
        header("Content-Type", kind.to_string()),
        header("Content-Length", body.len().to_string()),
    ];
    (write.path, write.body) = (path.to_string(), body.to_string());
    write
}

fn shows(body: &str) -> TransactionRecord {
    answered(200, "application/json", body)
}

#[test]
fn a_field_goes_beside_the_others_and_the_rest_stays_as_it_was_typed() {
    const JSON: &str = "application/json";
    const FORM: &str = "application/x-www-form-urlencoded";
    let me = r#"{"data":{"me":{"id":7,"name":"Ada","role":"member"}}}"#;
    let role = json!({ "role": "admin" });
    let mutation =
        r#"{"query":"mutation($id:ID!,$input:In!){f}","variables":{"id":7,"input":{"name":"A"}}}"#;
    let cases = [
        (
            JSON,
            "{ \"name\": \"A\"\n}",
            role.clone(),
            "{ \"name\": \"A\",\"role\":\"admin\"\n}",
        ),
        (JSON, "{ }", role.clone(), "{\"role\":\"admin\" }"),
        // In the object that the look has, and not beside it.
        (
            JSON,
            r#"{"csrf":"1","user":{"name":"A"},"tail":1}"#,
            role.clone(),
            r#"{"csrf":"1","user":{"name":"A","role":"admin"},"tail":1}"#,
        ),
        // A variable that the mutation does not name is an error.
        (
            JSON,
            mutation,
            role.clone(),
            r#"{"query":"mutation($id:ID!,$input:In!){f}","variables":{"id":7,"input":{"name":"A","role":"admin"}}}"#,
        ),
        (
            JSON,
            r#"{"name":"é"}"#,
            json!({ "a\"b": [1, null], "x": "é" }),
            r#"{"name":"é","a\"b":[1,null],"x":"é"}"#,
        ),
        (
            FORM,
            "name=A+B",
            json!({ "a b": "c&d é", "n": 1 }),
            "name=A+B&a%20b=c%26d%20%C3%A9&n=1",
        ),
    ];
    for (kind, body, also, expected) in cases {
        let mut asked = write(kind, "/me", body);
        let also: Also = serde_json::from_value(also).unwrap();
        add(&mut asked, &also, Some(&shows(me))).unwrap();
        assert_eq!(asked.body, expected);
        assert_eq!(asked.headers[1].value, expected.len().to_string());
    }
    // It goes where the thing is that the look has it in.
    let ada = r#"{"id":7,"name":"Ada","role":"member","address":{"city":"A","zip":"1"}}"#;
    let user = format!(r#"{{"user":{ada},"plan":"free"}}"#);
    let user = &*user;
    let api = r#"{"data":{"type":"users","id":"7","attributes":{"name":"Ada","role":"member"}}}"#;
    let cart = r#"{"items":[{"id":1,"count":1},{"id":2,"count":1,"price":5}]}"#;
    let pro = json!({ "role": "admin", "plan": "pro" });
    let cases = [
        (
            JSON,
            r#"{"user":{"name":"Ada L"}}"#,
            user,
            pro,
            r#"{"user":{"name":"Ada L","role":"admin"},"plan":"pro"}"#,
            "plan user.role",
        ),
        (
            JSON,
            r#"{"address":{"city":"B"}}"#,
            ada,
            json!({ "role": "admin", "zip": "2" }),
            r#"{"address":{"city":"B","zip":"2"},"role":"admin"}"#,
            "role address.zip",
        ),
        // Nobody shows such a field: into the thing itself.
        (
            JSON,
            r#"{"address":{"city":"B"}}"#,
            ada,
            json!({ "beta": true }),
            r#"{"address":{"city":"B"},"beta":true}"#,
            "beta",
        ),
        (
            JSON,
            r#"{"user":{"nickname":"A"}}"#,
            user,
            json!({ "beta": true }),
            r#"{"user":{"nickname":"A","beta":true}}"#,
            "user.beta",
        ),
        (
            JSON,
            r#"{"user":{"nickname":"A"}}"#,
            "<p>Ada</p>",
            role.clone(),
            r#"{"user":{"nickname":"A","role":"admin"}}"#,
            "user.role",
        ),
        (
            JSON,
            r#"{"data":{"type":"users","id":"7","attributes":{"name":"A"}}}"#,
            api,
            role.clone(),
            r#"{"data":{"type":"users","id":"7","attributes":{"name":"A","role":"admin"}}}"#,
            "data.attributes.role",
        ),
        (
            JSON,
            r#"{"items":[{"id":1,"count":2},{"id":2,"count":2}]}"#,
            cart,
            json!({ "price": 0.01 }),
            r#"{"items":[{"id":1,"count":2},{"id":2,"count":2,"price":0.01}]}"#,
            "items[1].price",
        ),
        (
            FORM,
            "utf8=1&user%5Bname%5D=A&user%5Btags%5D%5B%5D=x",
            user,
            role.clone(),
            "utf8=1&user%5Bname%5D=A&user%5Btags%5D%5B%5D=x&user%5Brole%5D=admin",
            "user[role]",
        ),
        (
            FORM,
            "user[address][city]=B",
            user,
            json!({ "zip": "2" }),
            "user[address][city]=B&user%5Baddress%5D%5Bzip%5D=2",
            "user[address][zip]",
        ),
        // Typed as the form has them.
        (
            FORM,
            "user[name]=A",
            user,
            json!({ "user[role]": "admin" }),
            "user[name]=A&user%5Brole%5D=admin",
            "user[role]",
        ),
        (
            FORM,
            "ids%5B%5D=1&name=A",
            ada,
            role.clone(),
            "ids%5B%5D=1&name=A&role=admin",
            "role",
        ),
        (
            FORM,
            "name=A",
            ada,
            json!({ "roles[]": "admin", "user[role]": "admin" }),
            "name=A&roles%5B%5D=admin&user%5Brole%5D=admin",
            "roles[] user[role]",
        ),
        // A step of its own for each: "replace" fails where nothing stands.
        (
            JSON,
            r#"[ {"op":"replace","path":"/name","value":"A"} ]"#,
            ada,
            json!({ "beta": true, "role": "admin" }),
            r#"[ {"op":"replace","path":"/name","value":"A"},{"op":"add","path":"/beta","value":true},{"op":"replace","path":"/role","value":"admin"} ]"#,
            "/beta /role",
        ),
        (
            JSON,
            r#"[{"op":"remove","path":"/address/city"}]"#,
            ada,
            json!({ "a/b~": 1, "zip": "2" }),
            r#"[{"op":"remove","path":"/address/city"},{"op":"add","path":"/address/a~1b~0","value":1},{"op":"replace","path":"/address/zip","value":"2"}]"#,
            "/address/a~1b~0 /address/zip",
        ),
    ];
    for (kind, body, look, also, expected, places) in cases {
        let mut asked = write(kind, "/me", body);
        let also: Also = serde_json::from_value(also).unwrap();
        let at = add(&mut asked, &also, Some(&shows(look))).unwrap();
        assert_eq!(asked.body, expected);
        let at = at.values().map(|it| it.as_str().unwrap());
        assert_eq!(at.collect::<Vec<_>>().join(" "), places, "{expected}");
    }
    // Where the form shows how it writes such a value it goes in like that, and
    // else a server would drop it, and "Unchanged" would be wrong.
    let ada = r#"{"id":7,"name":"Ada","roles":["member"],"prefs":{"plan":"free"}}"#;
    let list = json!({ "roles": ["a", "b"] });
    let prefs = json!({ "prefs": { "plan": "pro", "tags": ["x", "y"] } });
    let by_brackets = "ids%5B%5D=1&name=A";
    let by_key = "user%5Bname%5D=A";
    let twice = "name=A&tags=x&tags=y";
    let cases = [
        (by_brackets, &list, "&roles%5B%5D=a&roles%5B%5D=b"),
        (by_key, &list, "&user%5Broles%5D%5B%5D=a&user%5Broles%5D%5B%5D=b"),
        (twice, &list, "&roles=a&roles=b"),
        // A box that is ticked, with what stands for one that is not.
        ("name=A&news=0&news=1", &list, "a list"),
        ("name=A&news=no&news=yes", &list, "a list"),
        ("name=A&step=&step=two", &list, "a list"),
        ("name=A&same=x&same=x", &list, "a list"),
        ("name=A", &list, "a list"),
        ("items%5B0%5D=x&name=A", &list, "a list"),
        ("items%5B0%5D.id=x&name=A", &list, "a list"),
        ("name=A&tags=x&tags=y&ids%5B%5D=1", &list, "a list"),
        // The person says it with the name.
        ("name=A", &json!({ "roles[]": ["a", "b"] }), "&roles%5B%5D=a&roles%5B%5D=b"),
        ("name=A", &json!({ "roles[]": "a" }), "&roles%5B%5D=a"),
        ("name=A", &json!({ "user[roles]": ["a"] }), "&user%5Broles%5D%5B%5D=a"),
        // The look shows that it is a list.
        (by_brackets, &json!({ "roles": "a" }), "&roles%5B%5D=a"),
        ("name=A", &json!({ "roles": "a" }), "a list"),
        (
            by_key,
            &prefs,
            "&user%5Bprefs%5D%5Bplan%5D=pro&user%5Bprefs%5D%5Btags%5D%5B%5D=x&user%5Bprefs%5D%5Btags%5D%5B%5D=y",
        ),
        ("name=A", &prefs, "an object"),
        // It can be the whole name of a field for the app.
        (by_brackets, &prefs, "an object"),
        (twice, &prefs, "an object"),
        (by_key, &json!({ "roles": [] }), "an empty list"),
        (by_key, &json!({ "prefs": {} }), "an empty object"),
        (by_key, &json!({ "roles": [{ "id": 1 }] }), "a list of lists or objects"),
        (by_key, &json!({ "nickname": null }), "null"),
        (by_key, &json!({ "prefs": { "plan": null } }), "null"),
        (by_key, &json!({ "n": 1.50, "is_on": true, "bio": "" }), "&user%5Bbio%5D=&user%5Bis_on%5D=true&user%5Bn%5D=1.5"),
    ];
    for (body, also, expected) in cases {
        let mut asked = write(FORM, "/me", body);
        let also: Also = serde_json::from_value(also.clone()).unwrap();
        let shown = match body == by_key {
            true => format!(r#"{{"user":{ada}}}"#),
            false => ada.to_string(),
        };
        let added = add(&mut asked, &also, Some(&shows(&shown)));
        let name = also.keys().next().unwrap();
        match added {
            Ok(_) => assert_eq!(asked.body, format!("{body}{expected}")),
            Err(why) => {
                let says = format!(
                    "This form does not show how it writes {expected}, so add {name} to the request itself."
                );
                assert_eq!((why, &*asked.body), (says, body));
            }
        }
    }
    let mut asked = write(FORM, "/me", by_key);
    let also: Also = serde_json::from_value(list).unwrap();
    let at = add(&mut asked, &also, None).unwrap();
    assert_eq!(at["roles"], "user[roles][]");

    let mut asked = write(FORM, "/me", "user[role]=member");
    let also: Also = serde_json::from_value(json!({ "user[role]": "admin" })).unwrap();
    let there = "user[role] is in the request already. Change it there.";
    assert_eq!(add(&mut asked, &also, None), Err(there.to_string()));
    // The window has each field once, with the place where it goes.
    let offered = fields(
        &write(JSON, "/me", r#"{"user":{"name":"A","address":{}}}"#),
        &shows(user),
    );
    let offered: Vec<_> = offered
        .iter()
        .map(|it| it.at.as_deref().unwrap_or(&it.name))
        .collect();
    assert_eq!(
        offered,
        [
            "user.role",
            "plan",
            "user.id",
            "user.address.city",
            "user.address.zip"
        ]
    );

    // No object is in it that a field could go to.
    let mut asked = write(JSON, "/graphql", r#"{"query":"{a}","variables":{"id":7}}"#);
    let also: Also = serde_json::from_value(role).unwrap();
    assert_eq!(add(&mut asked, &also, None), Err(NO_PLACE.to_string()));

    // What signs in, and what is too long to type, is not offered.
    let long = "a".repeat(300);
    let page = json!({
        "id": 7, "name": "Ada", "api_token": "7d1f0a9c3b5e2864", "password": "x", "bio": long,
        "ownerId": 3, "nickname": null, "team": { "id": 1 }, "isBeta": false,
    });
    let fields = fields(&write(JSON, "/me", NAME), &shows(&page.to_string()));
    let mut names: Vec<_> = fields.iter().map(|it| &*it.name).collect();
    let rest = names.split_off(2);
    names.sort_unstable();
    assert_eq!(names, ["isBeta", "ownerId"]);
    assert_eq!(rest, ["id", "nickname", "team"]);
}
