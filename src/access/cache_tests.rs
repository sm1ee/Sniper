use std::sync::Mutex;

use axum::{
    http::{HeaderMap, StatusCode, Uri},
    response::{Html, IntoResponse, Response},
};
use serde_json::json;

use super::{
    super::{
        tests::{App, ADA, BOB},
        AccessCheck,
    },
    *,
};

/// What a cache keeps an answer under, if it keeps it.
type Keeps = fn(&str, &HeaderMap) -> Option<String>;
/// The status and the text for a path, and whether the request is signed in.
type Site = fn(&str, bool) -> (u16, String);

fn by_ending(path: &str, _: &HeaderMap) -> Option<String> {
    let file = path.split('?').next().unwrap_or_default();
    file.ends_with(".css").then(|| path.to_string())
}

fn by_folder(path: &str, _: &HeaderMap) -> Option<String> {
    path.starts_with("/share/").then(|| path.to_string())
}

fn data() -> String {
    json!({ "name": "ada", "mail": "ada@example.com" }).to_string()
}

fn sign_in_page() -> String {
    "<title>Welcome</title><form><input type=\"password\"></form>".to_string()
}

/// Gives `/me` and `/api/…` to whoever is signed in.
fn own(path: &str, signed_in: bool) -> (u16, String) {
    match path {
        "/me" | "/api/me" | "/api/cards" if signed_in => (200, data()),
        "/me" | "/api/me" | "/api/cards" => (401, "no".to_string()),
        "/news" => (200, json!({ "news": "We are open" }).to_string()),
        _ => (404, "nothing".to_string()),
    }
}

/// Reads a path up to the first `;`, however that is written.
fn up_to_a_semicolon(path: &str, signed_in: bool) -> (u16, String) {
    let path = percent_decode(path);
    own(path.split(';').next().unwrap_or_default(), signed_in)
}

/// Steps out of a folder where the path says so in numbers.
fn stepping_out(path: &str, signed_in: bool) -> (u16, String) {
    let path = percent_decode(path.split('?').next().unwrap_or_default());
    match path.rsplit_once("/..") {
        Some((_, rest)) => own(rest, signed_in),
        None => own(&path, signed_in),
    }
}

async fn serve(keeps: Keeps, site: Site) -> (App, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (paths, kept) = (Arc::clone(&asked), Arc::new(Mutex::new(HashMap::new())));
    let router = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
        let path = uri.path_and_query().unwrap().to_string();
        paths.lock().unwrap().push(path.clone());
        let mut kept = kept.lock().unwrap();
        let key = keeps(&path, &headers).filter(|_| !headers.contains_key("cache-control"));
        let had = key.as_ref().and_then(|key| kept.get(key).cloned());
        let cache = if had.is_some() { "HIT" } else { "MISS" };
        let (status, text) = had.unwrap_or_else(|| site(&path, headers.contains_key("cookie")));
        if let Some(key) = key.filter(|_| status == 200) {
            kept.insert(key, (status, text.clone()));
        }
        let status = StatusCode::from_u16(status).unwrap();
        let answer: Response = match text.starts_with('<') {
            true => Html(text).into_response(),
            false => text.into_response(),
        };
        let answer = (status, [("x-cache", cache)], answer).into_response();
        async move { answer }
    });
    (App::with(router).await, asked)
}

/// A row whose answer has this header.
async fn walk(app: &App, path: &str, header: (&str, &str)) -> Uuid {
    let sent = [("cookie", ADA), ("cache-control", "no-cache")];
    let id = app.walk(path, &sent).await;
    let mut record = app.session.store.get(id).await.unwrap();
    record.id = Uuid::new_v4();
    let response = record.response.as_mut().unwrap();
    response.headers.push(HeaderRecord {
        name: header.0.to_string(),
        value: header.1.to_string(),
    });
    let id = record.id;
    app.session.store.insert(record).await;
    id
}

async fn check(app: &App, requests: &[Uuid]) -> AccessCheck {
    let asked = json!({ "requests": requests, "signed_out": true, "through_cache": true });
    let check = app.check(asked).await;
    let summary = &check.summary;
    assert!(summary.through_cache && summary.sent <= summary.planned);
    check
}

#[test]
fn the_forms_of_an_address() {
    let forms = ENDINGS.map(Form::Ending);
    let of = |path: &str| forms.clone().map(|form| form.address(path, "k3f9"));
    assert_eq!(
        of("/me"),
        [
            "/me/k3f9.css",
            "/me;k3f9.css",
            "/me%3bk3f9.css",
            "/me%0ak3f9.css",
            "/me%00k3f9.css",
            "/me%23k3f9.css",
            "/me%3fk3f9.css",
        ]
    );
    assert_eq!(
        of("/me/?all=1")[..2],
        ["/me/k3f9.css?all=1", "/me/;k3f9.css?all=1"]
    );
    let folder = Form::Folder("share".to_string());
    assert_eq!(folder.address("/me", "k3f9"), "/share/%2f..%2fme?k3f9");
    assert_eq!(
        folder.address("/api/me?all=1", "k3f9"),
        "/share/%2f..%2fapi/me?all=1&k3f9"
    );
}

#[test]
fn an_answer_shows_a_cache_by_its_headers() {
    let of = |name: &str, value: &str| {
        let name: axum::http::HeaderName = name.parse().unwrap();
        let headers = HeaderMap::from_iter([(name, value.parse().unwrap())]);
        shows_a_cache(&MessageRecord::from_headers_and_body(&headers, &[], 0))
    };
    for (name, value, shows) in [
        ("age", "12", (true, true)),
        ("age", "0", (true, false)),
        ("x-cache", "Hit from cloudfront", (true, true)),
        ("x-cache-status", "BYPASS", (true, false)),
        ("cf-cache-status", "DYNAMIC", (true, false)),
        ("cf-cache-status", "STALE", (true, true)),
        ("x-proxy-cache", "HIT", (true, true)),
        ("x-vercel-cache", "MISS", (true, false)),
        ("cache-status", "edge; hit; ttl=30", (true, true)),
        ("cache-status", "edge; fwd=stale; stored", (true, false)),
        ("cache-control", "max-age=60", (false, false)),
    ] {
        assert_eq!(of(name, value), shows, "{name}: {value}");
    }
}

#[test]
fn an_answer_can_be_an_old_one_where_a_cache_may_keep_it() {
    let (came, can) = (
        "The look came from a cache",
        "The look can come from a cache",
    );
    for (headers, why) in [
        (vec![("age", "12")], Some(came)),
        (vec![("cache-control", "public, max-age=60")], Some(can)),
        (vec![("cache-control", "max-age=0, s-maxage=5")], Some(can)),
        (vec![("cache-control", "max-age=60, s-maxage=0")], None),
        // A browser may keep it, and Sniper has none.
        (vec![("cache-control", "private, max-age=60")], None),
        (
            vec![
                ("cache-control", "max-age=60"),
                ("cache-control", "no-store"),
            ],
            None,
        ),
        (vec![("cache-control", "no-cache, max-age=60")], None),
        (vec![("cache-control", "public")], None),
        // So does a copy that is not a second old.
        (
            vec![("age", "0"), ("cache-control", "max-age=60")],
            Some(can),
        ),
        (vec![("age", "0")], None),
        // The cache says that it asked the app.
        (
            vec![("x-cache", "MISS"), ("cache-control", "max-age=60")],
            None,
        ),
        (vec![], None),
    ] {
        let name = |name: &str| name.parse::<axum::http::HeaderName>().unwrap();
        let all = headers
            .iter()
            .map(|(it, value)| (name(it), value.parse().unwrap()));
        let answer = MessageRecord::from_headers_and_body(&all.collect(), &[], 0);
        assert_eq!(out_of_a_cache(&answer), why, "{headers:?}");
    }
}

#[tokio::test]
async fn a_page_that_a_cache_gives_to_anybody_stands_out() {
    // The app has to read the form as the page, and the cache as a file.
    let (app, asked) = serve(by_ending, up_to_a_semicolon).await;
    let id = walk(&app, "/me", ("x-cache", "MISS")).await;
    let check_it = check(&app, &[id]).await;
    let row = &check_it.rows[0];
    let cache = row.cache.as_ref().unwrap();
    assert_eq!(cache.verdict, Some(Verdict::Same), "{row:?}");
    let why = cache.why.as_deref().unwrap();
    let address = why.strip_prefix("Anybody can read it at ").unwrap();
    assert!(
        address.starts_with("/me;k") && address.ends_with(".css"),
        "{address}"
    );
    assert!(row.stands_out && check_it.summary.stand_out == 1);
    let nobody = row.signed_out.as_ref().unwrap();
    assert_eq!(nobody.verdict, Some(Verdict::Refused));
    // `/me/k….css` as the owner, `/me;k….css` as both, and another name.
    assert_eq!(
        (check_it.summary.sent, check_it.summary.planned),
        (3 + 4, 3 + 15)
    );
    let asked = asked.lock().unwrap().clone();
    let of_it = asked.iter().filter(|it| *it == address);
    assert_eq!(of_it.count(), 2);
    // Every form has a name of its own.
    let forms: std::collections::HashSet<_> = asked.iter().filter(|it| *it != "/me").collect();
    assert_eq!(forms.len(), 3, "{asked:?}");
    // The row that it names is the one that nobody was signed in for.
    let record = app.session.store.get(cache.request.unwrap()).await.unwrap();
    assert_eq!(record.path, address);
    assert!(record.request.header_value("cookie").is_none());

    // And one that keeps a folder: captured hits name it.
    let (app, _) = serve(by_folder, stepping_out).await;
    let id = walk(&app, "/me", ("age", "0")).await;
    walk(&app, "/share/7", ("age", "31")).await;
    let row = check(&app, &[id]).await.rows.remove(0);
    let why = row.cache.unwrap().why.unwrap();
    assert!(
        why.starts_with("Anybody can read it at /share/%2f..%2fme?k"),
        "{why}"
    );
}

#[tokio::test]
async fn what_no_cache_gives_away() {
    use Verdict::*;
    const SIGNED_OUT: Option<&str> = Some("Looks signed out");
    fn signs_in_with_200(path: &str, signed_in: bool) -> (u16, String) {
        match up_to_a_semicolon(path, signed_in) {
            (401, _) => (200, sign_in_page()),
            answer => answer,
        }
    }
    // Asks for a sign-in at the plain address alone.
    fn open_with_a_semicolon(path: &str, signed_in: bool) -> (u16, String) {
        up_to_a_semicolon(path, signed_in || path.contains(';'))
    }
    // The start page of an app that draws the rest in the browser.
    fn start_page(path: &str, signed_in: bool) -> (u16, String) {
        match path {
            "/me" => own(path, signed_in),
            _ => (200, "<title>Shop</title><div id=app></div>".to_string()),
        }
    }
    let nothing: Keeps = |_, _| None;
    let by_sign_in: Keeps = |path, headers| {
        let cookie = headers.get("cookie").map(|it| it.to_str().unwrap());
        Some(format!("{} {cookie:?}", by_ending(path, headers)?))
    };
    // The second form gets the sign-in page that the first one left.
    let one_for_guests: Keeps = |path, headers| match headers.get("cookie") {
        Some(_) => by_ending(path, headers).map(|path| format!("{path} signed in")),
        None => Some("guests".to_string()),
    };
    let cases: [(&str, Keeps, Site, Verdict, Option<&str>); 6] = [
        ("a form with 404", by_ending, own, Refused, Some(NO_FORM)),
        ("no cache", nothing, up_to_a_semicolon, Refused, SIGNED_OUT),
        (
            "the sign-in in the key",
            by_sign_in,
            up_to_a_semicolon,
            Refused,
            SIGNED_OUT,
        ),
        (
            "a hit on a sign-in page",
            one_for_guests,
            signs_in_with_200,
            Refused,
            None,
        ),
        (
            "no sign-in under the form",
            nothing,
            open_with_a_semicolon,
            Unclear,
            Some(OPEN),
        ),
        (
            "a start page for any path",
            by_ending,
            start_page,
            Refused,
            Some(NO_FORM),
        ),
    ];
    for (what, keeps, site, verdict, why) in cases {
        let (app, _) = serve(keeps, site).await;
        let id = walk(&app, "/me", ("x-cache", "HIT")).await;
        let check = check(&app, &[id]).await;
        let row = &check.rows[0];
        let cache = row.cache.as_ref().unwrap();
        assert_eq!(
            (cache.verdict, cache.why.as_deref()),
            (Some(verdict), why),
            "{what}: {row:?}"
        );
        assert!(!row.stands_out, "{what}");
        if what == "a hit on a sign-in page" {
            let id = cache.request.unwrap();
            let answer = app.session.store.get(id).await.unwrap().response.unwrap();
            assert!(shows_a_cache(&answer).1, "{answer:?}");
        }
    }

    // A public page is given to anybody at its own address.
    let (app, asked) = serve(by_ending, own).await;
    let id = walk(&app, "/news", ("x-cache", "HIT")).await;
    let check = check(&app, &[id]).await;
    assert!(check.rows[0].cache.is_none() && !check.rows[0].stands_out);
    assert_eq!(*asked.lock().unwrap(), ["/news"; 3]);
}

#[tokio::test]
async fn the_next_endpoints_get_the_forms_that_brought_the_page() {
    fn no_cache_after_all(_: &str, _: &HeaderMap) -> Option<String> {
        None
    }
    let (app, asked) = serve(no_cache_after_all, up_to_a_semicolon).await;
    let ids = [
        walk(&app, "/api/me", ("x-cache", "MISS")).await,
        walk(&app, "/api/cards", ("x-cache", "MISS")).await,
    ];
    let check = check(&app, &ids).await;
    // Seven forms as the owner and `;` and `%3b` signed out, then those two.
    assert_eq!(check.summary.sent, 2 * 3 + (7 + 2) + 2 * 2, "{asked:?}");
    assert_eq!(check.summary.planned, 2 * (3 + 15));
    let refused = |it: &AccessAnswer| it.verdict == Some(Verdict::Refused);
    assert!(check
        .rows
        .iter()
        .all(|row| row.cache.as_ref().is_some_and(refused)));
}

/// The first one is asked first: one request starts at a time.
async fn check_in_turn(app: &App, requests: &[Uuid]) -> AccessCheck {
    let delay = json!({ "min_ms": 20, "max_ms": 20 });
    let asked = json!({
        "requests": requests, "signed_out": true, "through_cache": true, "delay": delay,
    });
    app.check(asked).await
}

#[tokio::test]
async fn an_answer_that_says_little_teaches_the_next_endpoints_nothing() {
    fn with_an_empty_list(path: &str, signed_in: bool) -> (u16, String) {
        match percent_decode(path).split(';').next() {
            Some("/api/news") if signed_in => (200, json!({ "items": [] }).to_string()),
            _ => up_to_a_semicolon(path, signed_in),
        }
    }
    let (app, _) = serve(by_ending, with_an_empty_list).await;
    let ids = [
        walk(&app, "/api/news", ("x-cache", "MISS")).await,
        walk(&app, "/api/me", ("x-cache", "MISS")).await,
    ];
    let check = check_in_turn(&app, &ids).await;
    let at = |path: &str| check.rows.iter().find(|row| row.path == path).unwrap();
    let says = |path: &str| {
        at(path)
            .cache
            .as_ref()
            .map(|it| (it.verdict, it.why.clone()))
    };
    let nothing = "The answer says nothing".to_string();
    assert_eq!(
        says("/api/news"),
        Some((Some(Verdict::Unclear), Some(nothing)))
    );
    assert!(at("/api/me").stands_out, "{:?}", at("/api/me"));
}

#[tokio::test]
async fn an_endpoint_that_is_not_asked_through_a_cache_says_why() {
    let (app, _) = serve(by_ending, own).await;
    let ids = [
        walk(&app, "/api/cards", ("x-cache", "MISS")).await,
        walk(&app, "/api/me", ("x-cache", "MISS")).await,
    ];
    let check = check_in_turn(&app, &ids).await;
    let of = |path: &str| {
        let row = check.rows.iter().find(|row| row.path == path).unwrap();
        let cache = row.cache.as_ref().unwrap_or_else(|| panic!("{row:?}"));
        (cache.verdict, cache.why.as_deref())
    };
    assert_eq!(of("/api/cards"), (Some(Verdict::Refused), Some(NO_FORM)));
    let why = "Not asked: no form of another address in /api brought its page";
    assert_eq!(of("/api/me"), (None, Some(why)));
}

#[tokio::test]
async fn it_is_there_where_http_shows_a_cache() {
    let (app, asked) = serve(by_ending, own).await;
    app.save("bob", BOB).await;
    let plain = app.walk("/me", &[("cookie", ADA)]).await;
    let preview = json!({ "requests": [plain], "preview": true });
    assert_eq!(app.ask(preview.clone()).await.unwrap()["cache_requests"], 0);
    let asks = json!({ "requests": [plain], "signed_out": true, "through_cache": true });
    let why = app.ask(asks).await.unwrap_err().1;
    assert_eq!(why, "HTTP shows no cache before these GET requests.");

    walk(&app, "/a.css", ("cf-cache-status", "HIT")).await;
    let counts = app.ask(preview).await.unwrap();
    assert_eq!(
        (&counts["cache_requests"], &counts["planned"]),
        (&json!(15), &json!(2))
    );
    let asks = json!({ "requests": [plain], "as": ["bob"], "through_cache": true });
    let why = app.ask(asks).await.unwrap_err().1;
    assert_eq!(why, "What a cache gives away is asked for signed out.");
    let all = json!({
        "requests": [plain], "as": ["bob"], "signed_out": true, "through_cache": true, "preview": true,
    });
    assert_eq!(app.ask(all).await.unwrap()["planned"], 4 + 15);

    // An answer to HEAD shows no page.
    let mut head = app.session.store.get(plain).await.unwrap();
    (head.id, head.method) = (Uuid::new_v4(), "HEAD".to_string());
    let asks = json!({ "requests": [head.id], "preview": true });
    app.session.store.insert(head).await;
    assert_eq!(app.ask(asks).await.unwrap()["cache_requests"], 0);
    assert!(asked.lock().unwrap().is_empty());
}

#[test]
fn a_check_of_an_older_version_has_no_such_column() {
    let old = json!({
        "id": Uuid::new_v4(), "started_at": "2026-01-02T10:00:00Z", "running": false, "stopped": false,
        "accounts": [], "signed_out": true, "chosen": 1, "left_out": {}, "endpoints": 1, "planned": 3,
        "sent": 3, "stand_out": 0, "ended": [],
        "rows": [{
            "method": "GET", "host": "http://shop.example.com", "path": "/me", "request": Uuid::new_v4(),
            "number": 1, "stands_out": false,
        }],
    });
    let check: AccessCheck = serde_json::from_value(old).unwrap();
    assert!(!check.summary.through_cache && check.rows[0].cache.is_none());
    let written = serde_json::to_string(&check).unwrap();
    assert!(!written.contains("cache"), "{written}");
}

#[tokio::test]
async fn a_rule_that_takes_the_name_out_ends_it() {
    let (app, asked) = serve(by_ending, up_to_a_semicolon).await;
    let id = walk(&app, "/me", ("x-cache", "MISS")).await;
    let rule = json!({
        "id": Uuid::new_v4(), "enabled": true, "description": "", "scope": "request",
        "target": "path", "search": "k[0-9a-f]+", "replace": "a", "regex": true,
        "case_sensitive": true,
    });
    let rules = vec![serde_json::from_value(rule).unwrap()];
    app.session.match_replace.replace_all(rules).await;
    let row = check(&app, &[id]).await.rows.remove(0);
    let cache = row.cache.as_ref().unwrap();
    let said = (cache.verdict, cache.why.as_deref());
    assert_eq!(said, (Some(Verdict::Unclear), Some(RULE)), "{row:?}");
    assert_eq!(*asked.lock().unwrap(), ["/me", "/me", "/me", "/me/a.css"]);
}

#[tokio::test]
async fn a_page_that_names_its_own_address_is_the_same_page() {
    fn naming_itself(path: &str, signed_in: bool) -> (u16, String) {
        let (status, _) = up_to_a_semicolon(path, signed_in);
        let page = json!({ "name": "ada", "mail": "ada@example.com", "self": path });
        (status, page.to_string())
    }
    let (app, _) = serve(by_ending, naming_itself).await;
    let id = walk(&app, "/me", ("x-cache", "MISS")).await;
    let row = check(&app, &[id]).await.rows.remove(0);
    let cache = row.cache.as_ref().unwrap();
    assert_eq!(cache.verdict, Some(Verdict::Same), "{row:?}");
}
