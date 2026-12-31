use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};

use axum::{http::Uri, response::Html};
use serde_json::json;

use super::{
    super::tests::{from_before, renewing, token, with_a_newer_one, App, Stops, ADA, BOB},
    *,
};
use crate::{model::AROUND_NOTE, runtime::RuntimeSettingsUpdate};

fn written(path: &str) -> Vec<String> {
    WAYS.iter().filter_map(|way| way.path(path)).collect()
}

#[test]
fn the_ways_to_write_a_path() {
    let ways = [
        "/api/v2/admin/",
        "/api/v2/admin/.",
        "/api/v2/admin;",
        "/api/v2/admin;.json",
        "/api/v2/admin.json",
        "/api/v2/admin%20",
        "/api/v2/admin%09",
        "//api/v2/admin",
        "/./api/v2/admin",
        "/x/..;/api/v2/admin",
        "/x/%2e%2e/api/v2/admin",
        "/api/v2//admin",
        "/api/v2/./admin",
        "/api/v2/x/..;/admin",
        "/api/v2/x/%2e%2e/admin",
        "/%61pi/v2/admin",
        "/%2561pi/v2/admin",
        "/api/v2/%61dmin",
        "/api/v2/%2561dmin",
        "/API/V2/ADMIN",
        "/api/v1/admin",
    ];
    assert_eq!(written("/api/v2/admin"), ways);
    let has = |path: &str, way: &str| written(path).iter().any(|it| it == way);
    assert!(has("/admin/", "/admin") && has("/admin/", "/admin;"));
    assert!(has("/%ED%95%9C/7", "/%ED%95%9C/%37"));
    assert!(has("/V10/me", "/V1/me"));
    for path in ["/v1/me", "/api/v2", "/views/me", "/me/v2/"] {
        let old = |way: &String| way.to_lowercase().contains("v1") && !path.contains("v1");
        assert!(!written(path).iter().any(old), "{path}");
    }
    // Nothing in these can be written in another way, or stands twice.
    for path in ["/", "/7", "/%ED%95%9C", "/a", "//", "/%aé/é"] {
        assert!(!written(path).iter().any(|way| way == path), "{path}");
    }
}

/// What the app behind reads of a path, as Tomcat does it.
fn read_by_the_app(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        let part = percent_decode(part.split(';').next().unwrap_or_default());
        match part.trim() {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part.to_string()),
        }
    }
    format!("/{}", parts.join("/"))
}

type Shop = fn(&str, &HeaderMap, usize) -> Response;

const PATH: &str = "/admin/users";

fn users() -> Response {
    Json(json!({ "users": [{ "name": "ada", "mail": "ada@example.com" }] })).into_response()
}

fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, Html("<h1>403</h1> No entry here.")).into_response()
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "nothing").into_response()
}

/// The app behind a front that has let a path through.
fn app_at(path: &str) -> Response {
    match &*read_by_the_app(path) {
        "/" => Html("<title>Shop</title><p>Welcome to the shop.</p>").into_response(),
        PATH => users(),
        _ => not_found(),
    }
}

async fn serve(shop: Shop) -> (App, Arc<Mutex<Vec<Uri>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (asked, uris) = (Arc::new(AtomicUsize::new(0)), Arc::clone(&seen));
    let router = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
        let at = asked.fetch_add(1, Ordering::SeqCst);
        uris.lock().unwrap().push(uri.clone());
        async move { shop(uri.path(), &headers, at) }
    });
    (App::with(router).await, seen)
}

async fn refused(app: &App, path: &str, status: u16, headers: &[(&'static str, &str)]) -> Uuid {
    let id = app.walk(path, headers).await;
    let mut record = app.session.store.get(id).await.unwrap();
    (record.id, record.status) = (Uuid::new_v4(), Some(status));
    let id = record.id;
    app.session.store.insert(record).await;
    id
}

async fn run(app: &App, request: Uuid, preview: bool) -> Result<Value, String> {
    run_as(app, &HeaderMap::new(), request, preview).await
}

async fn run_as(
    app: &App,
    headers: &HeaderMap,
    request: Uuid,
    preview: bool,
) -> Result<Value, String> {
    let asked = json!({
        "session_id": app.session.id(), "request": request.to_string(), "preview": preview,
    });
    let asked = serde_json::from_value(asked).unwrap();
    match checked(Arc::clone(&app.state), &None, headers, asked).await {
        Ok(answer) => Ok(answer),
        Err(response) => {
            let status = response.status().as_u16();
            let body = axum::body::to_bytes(response.into_body(), 4096).await;
            let why = String::from_utf8_lossy(&body.unwrap()).into_owned();
            Err(format!("{status} {why}"))
        }
    }
}

fn through(answer: &Value) -> Vec<&str> {
    let answers = answer["answers"].as_array().unwrap().iter();
    let through = answers.filter(|it| it["came"] == "got_through" || it["came"] == "same_as");
    through.map(|it| it["way"].as_str().unwrap()).collect()
}

/// Whether a front that compares letters stops this.
fn is_seen(path: &str) -> bool {
    path.starts_with("/admin")
}

#[tokio::test]
async fn a_front_that_compares_letters_is_gone_around() {
    let shop: Shop = |path, headers, _| match headers.get("cookie") {
        _ if is_seen(path) => forbidden(),
        Some(_) => app_at(path),
        None => StatusCode::UNAUTHORIZED.into_response(),
    };
    let (app, seen) = serve(shop).await;
    let id = refused(&app, PATH, 403, &[("cookie", BOB)]).await;
    let counts = run(&app, id, true).await.unwrap();
    let told = (&counts["ways"], &counts["planned"], &counts["status"]);
    assert_eq!(told, (&json!(23), &json!(50), &json!(403)));
    assert!(seen.lock().unwrap().is_empty());

    let answer = run(&app, id, false).await.unwrap();
    let ways = [
        "//admin/users",
        "/./admin/users",
        "/x/..;/admin/users",
        "/x/%2e%2e/admin/users",
        "/%61dmin/users",
    ];
    assert_eq!(through(&answer), ways, "{answer}");
    // Each header that names the path is ignored here.
    let says = "5 of 23 ways got through. 2 answer so for any path.";
    assert_eq!(answer["says"], says, "{answer}");
    // The refused one first and eight times last, each way, and seven that a path
    // which does not exist was asked for.
    assert_eq!(answer["sent"], 1 + 8 + 23 + 7);
    let sent = app.sent().await;
    assert_eq!(sent.len(), 39);
    assert_eq!(seen.lock().unwrap().len(), 39);
    let as_bob = vec![("cookie".to_string(), BOB.to_string())];
    for (record, with) in &sent {
        assert_eq!((&*record.method, with), ("GET", &as_bob));
        assert_eq!(record.host, app.shop.to_string());
        assert!(record.is_a_guess() && record.notes.iter().any(|it| it == AROUND_NOTE));
        let hosts = record.request.headers.iter();
        let hosts = hosts.filter(|it| it.name.to_lowercase().contains("host"));
        assert!(hosts.count() == 0, "{:?}", record.request.headers);
    }
    let first = &answer["answers"][0];
    assert_eq!(
        (&first["status"], &first["came"]),
        (&json!(200), &json!("got_through"))
    );
    let row = first["request"].as_str().unwrap().parse().unwrap();
    let row = app.session.store.get(row).await.unwrap();
    assert_eq!(Some(row.sequence), first["number"].as_u64());
    assert_eq!(row.path, "//admin/users");
}

#[tokio::test]
async fn what_another_sign_in_is_given_there_is_named() {
    let shop: Shop = |path, headers, _| match headers.get("x-rewrite-url") {
        // As IIS does it, and with a page of its own for what is not there.
        Some(to) if to.to_str().unwrap().starts_with(PATH) => users(),
        Some(_) => Html("<title>Oh no</title><p>There is no such page.</p>").into_response(),
        None if path == "/" => app_at("/"),
        None => forbidden(),
    };
    let (app, _) = serve(shop).await;
    let id = refused(&app, "/admin/users?all=1", 403, &[("cookie", BOB)]).await;
    let answer = run(&app, id, false).await.unwrap();
    assert_eq!(
        through(&answer),
        ["X-Rewrite-URL: /admin/users"],
        "{answer}"
    );
    assert_eq!(answer["answers"][0]["came"], "got_through");
    let sent = app.sent().await;
    let named =
        |it: &TransactionRecord| it.request.header_value("x-rewrite-url").map(str::to_string);
    let mut named = sent
        .iter()
        .filter(|(it, _)| named(it).as_deref() == Some("/admin/users?all=1"));
    assert_eq!(named.next().unwrap().0.path, "/?all=1");

    // The administrator has opened it since.
    let given = app.walk("/admin/users?all=1", &[("cookie", ADA)]).await;
    let mut given = app.session.store.get(given).await.unwrap();
    given.id = Uuid::new_v4();
    let body = json!({ "users": [{ "name": "ada", "mail": "ada@example.com" }] }).to_string();
    let response = given.response.as_mut().unwrap();
    (response.body_size, response.body_preview) = (body.len(), body);
    let number = {
        let id = given.id;
        app.session.store.insert(given).await;
        app.session.store.get(id).await.unwrap().sequence
    };
    let answer = run(&app, id, false).await.unwrap();
    let first = &answer["answers"][0];
    assert_eq!(
        (&first["came"], &first["same_as"]),
        (&json!("same_as"), &json!(number))
    );
    assert_eq!(first["way"], "X-Rewrite-URL: /admin/users");
}

#[tokio::test]
async fn a_token_that_was_renewed_meanwhile_is_taken() {
    let (app, seen) = renewing(4, |_| forbidden()).await;
    let request = refused(&app, PATH, 403, &[("cookie", &token(1))]).await;
    run(&app, request, false).await.unwrap();
    let seen = seen.lock().unwrap();
    let (before, since) = seen.split_at(4);
    assert!(before.iter().all(|it| *it == token(1)));
    assert!(since.len() > 10 && since.iter().all(|it| *it == token(301)));
}

#[tokio::test]
async fn a_request_from_before_goes_on_as_the_same_account() {
    let (app, _, seen) = from_before(|_| forbidden()).await;
    let request = refused(&app, PATH, 403, &[("cookie", &token(2))]).await;
    let answer = run(&app, request, false).await.unwrap();
    assert_eq!(answer["sign_in"], "ada", "{answer}");
    let seen = seen.lock().unwrap();
    assert!(seen.len() > 10 && seen.iter().all(|it| *it == token(301)));
}

#[tokio::test]
async fn a_check_that_ends_signed_out_names_the_newer_sign_in() {
    let (app, id, says) = with_a_newer_one().await;
    // From before the newer sign-in.
    let mut request = app.session.store.get(id).await.unwrap();
    (request.id, request.status) = (Uuid::new_v4(), Some(403));
    request.started_at -= chrono::Duration::hours(1);
    let id = request.id;
    app.session.store.insert(request).await;
    let answer = run(&app, id, false).await.unwrap();
    assert_eq!(answer["says"], format!("{says}."));
}

#[tokio::test]
async fn what_is_no_way_around() {
    // Each is a front that compares letters, and what an app gives behind it.
    fn start_page(path: &str, at: usize) -> Response {
        let offers = ["a tent and a lamp", "five ropes", "a map of the river"];
        let page = format!(
            "<title>Shop</title><p>Today: {}.</p><p>You are visitor {at}.</p><a href=\"{path}\">Reload</a>",
            offers[at % 3]
        );
        Html(page).into_response()
    }
    let shops: [(&str, Shop, &str); 14] = [
        (
            "a refusal for all",
            |_, _, _| forbidden(),
            "23 ways, all refused.",
        ),
        (
            "a start page for any path",
            |path, _, at| match is_seen(path) {
                true => forbidden(),
                false => start_page(path, at),
            },
            "23 ways, none got through. 9 answer so for any path.",
        ),
        (
            "a start page without a title, with other words each time",
            |path, _, at| match path {
                "/" => {
                    let words = ["Good day", "Hello there", "Welcome back"];
                    Json(json!({ "hits": at, "says": words[at % 3] })).into_response()
                }
                _ if is_seen(path) => forbidden(),
                _ => not_found(),
            },
            "23 ways, none got through. 2 unclear.",
        ),
        (
            "an error for any path, which names it, with 200",
            |path, _, at| match is_seen(path) {
                true => forbidden(),
                false => Json(json!({ "error": "No such thing", "path": path, "at": at }))
                    .into_response(),
            },
            "23 ways, none got through. 9 answer so for any path.",
        ),
        (
            "a sign-in page with 200, only where there is something",
            |path, _, _| match &*read_by_the_app(path) {
                _ if is_seen(path) => forbidden(),
                PATH => Html("<title>Welcome</title><form><input type=\"password\"></form>")
                    .into_response(),
                _ => not_found(),
            },
            "23 ways, all refused.",
        ),
        (
            "\"Access denied\" with 200, only where there is something",
            |path, _, _| match &*read_by_the_app(path) {
                _ if is_seen(path) => forbidden(),
                PATH => Html("<title>Shop</title><p>Access denied</p>").into_response(),
                _ => not_found(),
            },
            "23 ways, none got through. 5 unclear.",
        ),
        (
            "the refusal itself with 200",
            |path, _, _| match &*read_by_the_app(path) {
                _ if is_seen(path) => forbidden(),
                PATH => Html("<h1>403</h1> No entry here.").into_response(),
                _ => not_found(),
            },
            "23 ways, all refused.",
        ),
        (
            "nothing with 200",
            |path, _, _| match &*read_by_the_app(path) {
                _ if is_seen(path) => forbidden(),
                PATH => StatusCode::OK.into_response(),
                _ => not_found(),
            },
            "23 ways, none got through. 5 unclear.",
        ),
        (
            "a redirect to sign in",
            |path, _, _| match is_seen(path) {
                true => forbidden(),
                false => (StatusCode::FOUND, [("location", "/login")]).into_response(),
            },
            "23 ways, all refused.",
        ),
        (
            "a refusal that is over at the end",
            |path, _, at| match at {
                0..=3 => forbidden(),
                _ => app_at(path),
            },
            "The refusal is gone by itself.",
        ),
        (
            "a refusal that one of three servers does not make",
            |path, _, at| match at % 3 {
                0 | 2 => refused_or(path),
                _ => app_at(path),
            },
            "The refusal is gone by itself.",
        ),
        (
            "a refusal that is over at once",
            |path, _, _| app_at(path),
            "The refusal is gone by itself.",
        ),
        (
            "a sign-in that has ended",
            |_, _, _| StatusCode::UNAUTHORIZED.into_response(),
            "Looks signed out.",
        ),
        (
            "a server that wants no more",
            |path, _, at| match at {
                0..=9 => refused_or(path),
                _ => StatusCode::TOO_MANY_REQUESTS.into_response(),
            },
            "Stopped after 8 of 23 ways: the server answers 429. 1 got through.",
        ),
    ];
    fn refused_or(path: &str) -> Response {
        match is_seen(path) {
            true => forbidden(),
            false => app_at(path),
        }
    }
    for (what, shop, says) in shops {
        let (app, _) = serve(shop).await;
        let id = refused(&app, PATH, 403, &[("cookie", BOB)]).await;
        let answer = run(&app, id, false).await.unwrap();
        assert_eq!(answer["says"], says, "{what}: {answer}");
        let most = usize::from(what == "a server that wants no more");
        assert_eq!(through(&answer).len(), most, "{what}: {answer}");
    }
}

#[tokio::test]
async fn a_stop_tells_what_got_through_by_then() {
    let its = Stops::at(10, |_, uri, _| match is_seen(uri.path()) {
        true => forbidden(),
        false => app_at(uri.path()),
    })
    .await;
    let id = refused(&its.app, PATH, 403, &[("cookie", BOB)]).await;
    let answer = run_as(&its.app, &its.headers, id, false).await.unwrap();
    assert_eq!(answer["says"], "Stopped after 10 requests. 1 got through.");
    assert_eq!((&answer["sent"], through(&answer).len()), (&json!(10), 1));
    its.went().await;
}

// Sniper's own row of a request that got no answer says 502, and each of the 23
// went out.
#[tokio::test]
async fn it_ends_where_the_server_hangs_up() {
    let (app, seen) = serve(|path, _, _| match path {
        PATH => forbidden(),
        // Its connection ends with it.
        _ => panic!("the server hangs up"),
    })
    .await;
    let id = refused(&app, PATH, 403, &[("cookie", BOB)]).await;
    let answer = run(&app, id, false).await.unwrap();
    let says = "Stopped after 3 of 23 ways: the server gives no answer any more. 3 unclear.";
    assert_eq!(answer["says"], says, "{answer}");
    assert_eq!(
        (&answer["sent"], seen.lock().unwrap().len()),
        (&json!(4), 4)
    );
}

#[tokio::test]
async fn only_a_refused_get_in_scope_goes_out() {
    let (app, seen) = serve(|path, _, _| app_at(path)).await;
    let sentence = "400 This is for a GET or HEAD that was answered with 401 or 403.";
    let read = app.walk(PATH, &[]).await;
    assert_eq!(run(&app, read, false).await.unwrap_err(), sentence);
    let post = refused(&app, PATH, 403, &[]).await;
    let mut record = app.session.store.get(post).await.unwrap();
    (record.id, record.method) = (Uuid::new_v4(), "POST".to_string());
    let post = record.id;
    app.session.store.insert(record).await;
    assert_eq!(run(&app, post, false).await.unwrap_err(), sentence);

    let id = refused(&app, PATH, 401, &[]).await;
    let scope = RuntimeSettingsUpdate {
        scope_patterns: Some(vec!["other.example.com".to_string()]),
        ..Default::default()
    };
    app.session.runtime.update(scope).await.unwrap();
    let why = run(&app, id, false).await.unwrap_err();
    assert_eq!(why, format!("400 {} is outside Scope.", app.shop));
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn a_path_that_does_not_exist_is_of_the_same_kind() {
    let of = |path: &str| {
        let request = json!({
            "scheme": "http", "host": "shop.example.com", "method": "GET", "path": path,
            "headers": [], "body": "", "body_encoding": "utf8", "preview_truncated": false,
        });
        let sent = json!({
            "request": request, "target": null, "source_transaction_id": null, "http_version": null,
        });
        let (nowhere, names) = Names::of(&serde_json::from_value(sent).unwrap());
        let path = nowhere.request.path.replace(&names.random, "*");
        (path, names)
    };
    for (path, random, real) in [
        ("/admin/users", "/admin/*", "users"),
        ("/admin/users/?all=1", "/admin/*/?all=1", "users"),
        ("/users.html?x=/a/b.c", "/*.html?x=/a/b.c", "users"),
        ("/.env", "/*", ".env"),
        ("/", "/*", ""),
        ("/%55sers", "/*", "users"),
    ] {
        let (path, names) = of(path);
        assert_eq!((&*path, &*names.real), (random, real));
        assert!(names.random.starts_with('k'), "{}", names.random);
    }
    assert!(of("/orders/1001").1.random.parse::<i32>().is_ok());
    let id = "0f8fad5b-d9cb-469f-a165-70867728950e";
    let id = of(&format!("/orders/{id}")).1.random;
    assert!(Uuid::parse_str(&id).is_ok(), "{id}");
}

#[tokio::test]
async fn an_answer_that_was_not_kept_whole_is_one_all_the_same() {
    let (app, _) = serve(|_, _, _| forbidden()).await;
    let refusal = refused(&app, PATH, 403, &[]).await;
    let mut refusal = app.session.store.get(refusal).await.unwrap();
    let response = refusal.response.as_mut().unwrap();
    response.body_preview = "No entry here.".to_string();
    response.body_size = response.body_preview.len();
    let mut answer = refusal.clone();
    answer.status = Some(200);
    let of_the_refusal = says(&answer, &refusal).map(|it| it.0);
    assert_eq!(of_the_refusal, Some(Came::Refused));
    let response = answer.response.as_mut().unwrap();
    response.preview_truncated = true;
    response.body_size *= 1000;
    assert!(says(&answer, &refusal).is_none());
}

#[test]
fn a_text_that_says_no() {
    for text in [
        "Access Denied",
        r#"{"code":403,"message":"nope"}"#,
        r#"{"success":false,"message":"You don't have permission to see this."}"#,
        r#"{"error":"Login required"}"#,
        r#"{"ok":false,"code":"NEED_LOGIN"}"#,
        r#"{"code":"NOT_LOGGED_IN"}"#,
        "{\"message\":\"권한이 없습니다.\"}",
        "<title>Not authorized</title>",
    ] {
        assert!(denies(text), "{text}");
    }
    let page = format!(
        "<title>Unauthorized</title><p>{}</p>",
        "The shop is open. ".repeat(60)
    );
    assert!(denies(&page));
    let log = "Ada signed in. Bob was denied. ".repeat(60);
    for text in [
        r#"{"users":[{"name":"ada","permissions":["read"],"last_login":"2026-01-02"}]}"#,
        "<title>Piano accessories</title>",
        &*log,
    ] {
        assert!(!denies(text), "{text}");
    }
}
