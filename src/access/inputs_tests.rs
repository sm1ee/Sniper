use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{
    body::Bytes,
    extract::Path,
    http::{Method, Uri},
    response::Html,
};
use serde_json::json;
use url::{form_urlencoded, Url};

use super::{
    super::{
        follow,
        tests::{from_before, renewing, token, with_a_newer_one, App, Stops, ADA},
        Going, RUN_HEADER,
    },
    *,
};
use crate::{
    model::{HeaderRecord, MessageRecord, INPUTS_NOTE},
    runtime::RuntimeSettingsUpdate,
};

/// What a page answers to a value, and to which request in a row.
pub(super) type Page = fn(&str, usize) -> Response;

pub(super) fn page(body: String) -> Response {
    Html(format!("<title>Shop</title><main>{body}</main>")).into_response()
}

pub(super) fn status(status: u16, body: &str) -> Response {
    let status = StatusCode::from_u16(status).unwrap();
    (status, body.to_string()).into_response()
}

pub(super) fn escaped(text: &str) -> String {
    let text = text.replace('&', "&amp;").replace('<', "&lt;");
    text.replace('"', "&quot;").replace('\'', "&#39;")
}

const SHOES: [&str; 4] = ["Red shoe", "Blue shoe", "Women boot", "Women's hat"];

/// The shoes with this in their name, as every search shows them.
fn results(name: &str) -> Response {
    let is_it = |shoe: &&str| shoe.to_lowercase().contains(&name.to_lowercase());
    let list = SHOES.into_iter().filter(is_it).map(escaped);
    let list = list.collect::<Vec<_>>().join("</li><li>");
    page(format!(
        "<h1>Results for {}</h1><ul><li>{list}</li></ul>",
        escaped(name)
    ))
}

/// What a database reads between two quotes, or None when they do not end.
fn between_quotes(text: &str, quote: char) -> Option<String> {
    let two = String::from_iter([quote, quote]);
    let is_closed = !text.replace(&two, "").contains(quote);
    is_closed.then(|| text.replace(&two, &quote.to_string()))
}

pub(super) const ACCOUNTS: &str =
    "root:x:0:0:root:/root:/bin/bash\ndaemon:x:1:1:daemon:/usr/sbin:/usr/sbin/nologin\n";

pub(super) fn leads(to: &str) -> Response {
    (StatusCode::FOUND, [("location", to)]).into_response()
}

fn in_a_header(text: &str) -> Response {
    ([("x-lang", text.to_string())], "Hello").into_response()
}

fn sql_error() -> Response {
    status(
        500,
        "SQLSTATE[42000]: Syntax error: unterminated quoted string",
    )
}

/// `WHERE id = <text>`: None is an error, and Some(None) no row.
fn worked_out(text: &str) -> Option<Option<u64>> {
    let plain = |it: &str| it.parse::<u64>().ok();
    let part = |it: &str| match it.strip_prefix('(').and_then(|it| it.strip_suffix(')')) {
        Some(inner) => inner
            .split_once('-')
            .and_then(|(a, b)| Some(plain(a)? - plain(b)?)),
        None => plain(it),
    };
    match text.split_once('/') {
        Some((one, two)) => Some(plain(one)?.checked_div(part(two)?)),
        None => plain(text).map(Some),
    }
}

/// `ORDER BY <text>`: a name, or an error.
fn sorted_by(text: &str) -> Response {
    let comments = Regex::new(r"(?s)/\*.*?\*/|--.*?\n").unwrap();
    match comments.replace_all(text, "").trim() {
        "price" => results("shoe"),
        _ => sql_error(),
    }
}

/// `{{ }}` as Jinja reads it.
fn jinja(text: &str) -> String {
    let sum = Regex::new(r"\{\{(\d+)\*(\d+)\}\}").unwrap();
    let product = |found: &regex::Captures| {
        let number = |at: usize| found[at].parse::<u64>().unwrap();
        (number(1) * number(2)).to_string()
    };
    sum.replace_all(text, product).into_owned()
}

/// An app that calls another one, whose server tidies up the path.
fn other_app(id: &str) -> Response {
    let mut parts = Vec::new();
    let address = format!("/items/{id}");
    for part in address.split('?').next().unwrap().split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            part => parts.push(part.to_string()),
        }
    }
    match &*parts.join("/") {
        "items/1002" => Json(json!({ "id": 1002, "name": "Red shoe" })).into_response(),
        _ => status(404, "nothing"),
    }
}

pub(super) async fn serve(page: Page) -> App {
    let asked = Arc::new(AtomicUsize::new(0));
    let router = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
        let at = asked.fetch_add(1, Ordering::SeqCst);
        let is_json = headers
            .get("content-type")
            .is_some_and(|it| it == "application/json");
        let body = String::from_utf8(body.to_vec()).unwrap();
        let text = match (uri.query(), is_json) {
            (Some(query), _) => query.to_string(),
            (_, true) => {
                let body: Value = serde_json::from_str(&body).unwrap();
                // An app that wants a text there.
                let q = body["filter"]["q"].as_str().unwrap_or_default().to_string();
                form_urlencoded::Serializer::new(String::new())
                    .append_pair("q", &q)
                    .finish()
            }
            _ => body,
        };
        let q = form_urlencoded::parse(text.as_bytes()).find(|(name, _)| name == "q");
        let q = q.map(|(_, value)| value.into_owned());
        let id = uri.path().strip_prefix("/items/").map(percent_decode);
        let q = q.or(id);
        async move { q.map_or_else(|| status(404, "nothing"), |q| page(&q, at)) }
    });
    App::with(router).await
}

pub(super) async fn run(app: &App, request: Uuid, more: Value) -> Result<Value, String> {
    let mut asked = json!({ "can_lock": true });
    let fields = asked.as_object_mut().unwrap();
    fields.extend(more.as_object().unwrap().clone());
    run_as(app, &HeaderMap::new(), request, asked).await
}

pub(super) async fn run_as(
    app: &App,
    headers: &HeaderMap,
    request: Uuid,
    more: Value,
) -> Result<Value, String> {
    let mut asked = json!({ "session_id": app.session.id(), "request": request.to_string() });
    let fields = asked.as_object_mut().unwrap();
    fields.extend(more.as_object().unwrap().clone());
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

/// The captured answer is that to this request in a row.
const CAPTURED: usize = 999;

/// A request of a browser, with what the page answered to it.
pub(super) async fn browsed(app: &App, path: &str, page: Page) -> Uuid {
    let id = app.walk(path, &[("cookie", ADA)]).await;
    let query = path.split_once('?').map_or("", |it| it.1);
    let q = form_urlencoded::parse(query.as_bytes()).find(|(name, _)| name == "q");
    let (parts, body) = page(&q.unwrap().1, CAPTURED).into_parts();
    let body = axum::body::to_bytes(body, 4096).await.unwrap();
    let mut record = app.session.store.get(id).await.unwrap();
    (record.id, record.status) = (Uuid::new_v4(), Some(parts.status.as_u16()));
    let answer = MessageRecord::from_headers_and_body(&parts.headers, &body, body.len());
    record.response = Some(answer);
    let id = record.id;
    app.session.store.insert(record).await;
    id
}

/// Puts what the app answers now into a captured request.
pub(super) async fn answered(app: &App, id: Uuid) -> Uuid {
    let mut record = app.session.store.get(id).await.unwrap();
    let client = reqwest::Client::builder().no_proxy();
    let client = client.redirect(reqwest::redirect::Policy::none());
    let method = record.method.parse().unwrap();
    let client = client.build().unwrap();
    let mut asks = client.request(method, format!("http://{}{}", app.shop, record.path));
    for it in &record.request.headers {
        asks = asks.header(&it.name, &it.value);
    }
    let asks = asks.body(record.request.body_preview.clone());
    let its = asks.send().await.unwrap();
    let (status, headers) = (its.status().as_u16(), its.headers().clone());
    let body = its.bytes().await.unwrap();
    let answer = MessageRecord::from_headers_and_body(&headers, &body, 1 << 16);
    (record.id, record.status) = (Uuid::new_v4(), Some(status));
    record.response = Some(answer);
    let id = record.id;
    app.session.store.insert(record).await;
    id
}

/// What a check of `path` says, and that it kept to what it counted.
async fn says(app: &App, path: &str) -> (String, Vec<String>) {
    says_of(app, app.walk(path, &[("cookie", ADA)]).await).await
}

pub(super) async fn says_of(app: &App, id: Uuid) -> (String, Vec<String>) {
    let planned = run(app, id, json!({ "preview": true })).await.unwrap()["planned"].clone();
    let before = app.sent().await.len();
    let answer = run(app, id, json!({})).await.unwrap();
    let sent = app.sent().await.len() - before;
    assert_eq!(answer["sent"], sent, "{answer}");
    assert!(sent as u64 <= planned.as_u64().unwrap(), "{answer}");
    let values = answer["values"].as_array().unwrap().iter();
    let reacted = values.filter(|it| it["came"] == "reacts");
    let reacted = reacted.map(|it| it["says"].as_str().unwrap().to_string());
    (
        answer["says"].as_str().unwrap().to_string(),
        reacted.collect(),
    )
}

/// The findings of Check inputs, and those of the rule for a page.
pub(super) async fn listed(app: &App) -> Vec<ScannerFinding> {
    let mut found = app.session.scanner.snapshot(None).await;
    found.retain(|it| it.category == INPUTS || it.category == returned_input::CATEGORY);
    found
}

#[test]
fn the_values_of_a_request() {
    let names = |method: &str, path: &str, kind: &str, body: &str, graphql: bool| {
        let header = |name: &str, value: &str| HeaderRecord {
            name: name.into(),
            value: value.into(),
        };
        let request = EditableRequest {
            scheme: "http".into(),
            host: "example.com".into(),
            method: method.into(),
            path: path.into(),
            headers: vec![header("Content-Type", kind), header("Content-Length", "0")],
            body: body.into(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let sent = AtOnceRequest {
            request,
            target: None,
            source_transaction_id: None,
            http_version: None,
            unspaced: Vec::new(),
        };
        let found = inputs(&sent.request, graphql, &HashSet::new()).inputs;
        // What stands there is the value, and a sign goes in without a loss.
        for input in &found {
            let asks = input.put(&sent, "a/", "'\"\\ é").request;
            let again = inputs(&asks, graphql, &HashSet::new()).inputs;
            let written = |it: &&Input| it.part == input.part && it.value.ends_with("'\"\\ é");
            if input.part != Part::Path {
                let again = again.iter().find(written).map(|it| it.value.clone());
                assert_eq!(again, Some(format!("a/{}'\"\\ é", input.value)));
            }
            assert_eq!(asks.headers[1].value, asks.body.len().to_string());
        }
        found.into_iter().map(|it| it.name).collect::<Vec<_>>()
    };
    let get = |path: &str| names("GET", path, "", "", false);
    assert_eq!(
        get("/search?q=a+b&sort=&page=2&debug&q=c#x=1"),
        ["q", "sort", "page"]
    );
    assert_eq!(
        get("/orders/1002/items/64a7c3f29b1d0e8f5a6b7c8d?a%5Bb%5D=1"),
        ["orders/{number}", "items/{hex}", "a[b]"]
    );
    assert_eq!(get("/7"), ["{number}"]);
    let none = "/a?sid=1&access_token=2&csrf_token=3&password=4&new_pwd=5&s=eyJhbGciOiJIUzI1NiJ9.eyJhbGciOiJIUzI1NiJ9.eyJhbGciOiJIUzI1NiJ9";
    assert!(get(none).is_empty(), "{:?}", get(none));
    let none = "/a?otp=1&totpCode=2&pin=3&user%5Bpin%5D=4&mfa_code=5&passcode=6&smsCode=7&verification_code=8&api_key=9&apiKey=10&x-api-key=11&client_secret=12&refreshToken=13&cvc=14";
    assert!(get(none).is_empty(), "{:?}", get(none));
    let some = "/a?code=KR&postcode=1&pins=2&spin=3&footprint=4&signature=5&key=6&tokens=7";
    assert_eq!(get(some).len(), 8, "{:?}", get(some));
    // What the report hides goes out with no wrong value either. In JSON it shows a `key`.
    const KEY: &str = "AIzaSyA56xQ9mZ2LpR7vTk1Wd8NcB4eHfGjKs0";
    for name in ["key", "crtfc_key", "confmKey", "code", "sig"] {
        assert_eq!(get(&format!("/a?{name}={KEY}&q=1")), ["q"], "{name}");
        let form = "application/x-www-form-urlencoded";
        let body = format!("{name}={KEY}&q=1");
        assert_eq!(names("POST", "/a", form, &body, false), ["q"], "{name}");
        let body = format!(r#"{{"{name}":"{KEY}","q":"1"}}"#);
        let found = names("POST", "/a", "application/json", &body, false);
        assert_eq!(found, [name, "q"]);
    }
    assert_eq!(get("/a?sortKey=price-low-to-high-by-name"), ["sortKey"]);
    assert_eq!(get("/key/64a7c3f29b1d0e8f5a6b7c8d"), ["key/{hex}"]);
    // However a password, a code or a key is called, and where it stands.
    for name in [
        "pass",
        "user_pass",
        "userpass",
        "pw",
        "userPw",
        "userPW",
        "mb_pw",
        "mbpw",
        "loginPw",
        "pwCheck",
        "passphrase",
        "pswd",
        "passKey",
        "%EB%B9%84%EB%B0%80%EB%B2%88%ED%98%B8",
        "OTPCode",
        "otpcode",
        "TOTPCode",
        "mfacode",
        "tfaCode",
        "2faCode",
        "certNo",
        "certNum",
        "cert_number",
        "authNo",
        "authNum",
        "authenticationCode",
        "smsNo",
        "verifyNo",
        "verifyCode",
        "emailCode",
        "%EC%9D%B8%EC%A6%9D%EB%B2%88%ED%98%B8",
        "%ED%95%80%EB%B2%88%ED%98%B8",
        "appKey",
        "accessKey",
        "serviceKey",
        "subscription-key",
        "authKey",
        "privateKey",
    ] {
        assert_eq!(get(&format!("/a?{name}=483920&q=1")), ["q"], "{name}");
    }
    for name in [
        "compass",
        "bypass",
        "concertNo",
        "author",
        "authorNo",
        "phoneNo",
        "monkey",
        "opinion",
    ] {
        assert_eq!(get(&format!("/a?{name}=7")), [name]);
    }
    for path in [
        "/otp/verify/483920",
        "/verify-code/483920",
        "/user/passwordReset/64a7c3f29b1d0e8f5a6b7c8d",
        "/otp/verify?code=483920",
        "/sms-verification?no=483920",
    ] {
        assert!(get(path).is_empty(), "{path}: {:?}", get(path));
    }
    assert_eq!(get("/certificates/1002"), ["certificates/{number}"]);

    let form = "application/x-www-form-urlencoded";
    assert_eq!(names("POST", "/a", form, "q=1&w=%C3%A9", false), ["q", "w"]);
    let body = r#" {"a": "x\"y", "n": 5, "list": [{"b": "é"}, {"b": ""}], "in": {"c": "1"}} "#;
    assert_eq!(
        names("POST", "/a?z=1", "application/json", body, false),
        ["z", "a", "list.b", "in.c"]
    );
    let body = r#"{"user": {"accessToken": "a", "one_time_code": "1", "name": "b"}}"#;
    assert_eq!(
        names("POST", "/a", "application/json", body, false),
        ["user.name"]
    );
    let body = r#"{"otp": {"code": "1"}, "pin": {"value": "2"}, "verification": {"code": "3"}, "address": {"code": "4"}}"#;
    assert_eq!(
        names("POST", "/a", "application/json", body, false),
        ["address.code"]
    );
    // Only what is shown of a name is cut.
    let long = format!("/a?{}password=1&q=1", "a.".repeat(40));
    assert_eq!(get(&long), ["q"]);
    // A user name is no secret, nor what is said of a session.
    for (path, body, its) in [
        ("/api/session", r#"{"login":"bob","password":"x"}"#, "login"),
        ("/users", r#"{"user":{"login":"bob"}}"#, "user.login"),
        (
            "/users",
            r#"{"login":{"email":"bob@example.com"}}"#,
            "login.email",
        ),
        (
            "/users",
            r#"{"session":{"username":"bob","id":"8f2k"}}"#,
            "session.username",
        ),
        (
            "/users",
            r#"{"auth":{"user":"bob","token":"8f2k"}}"#,
            "auth.user",
        ),
    ] {
        assert_eq!(names("POST", path, "application/json", body, false), [its]);
    }
    for name in [
        "login",
        "user_login",
        "loginId",
        "login_name",
        "assessment_id",
        "session_type",
        "sessionName",
        "authUser",
        "possession",
    ] {
        assert_eq!(get(&format!("/users?{name}=user3")), [name]);
    }
    for name in [
        "sess",
        "sessId",
        "sessionid",
        "session_id",
        "JSESSIONID",
        "PHPSESSID",
        "ASPSESSIONIDQQ",
        "ASP.NET_SessionId",
        "connect.sid",
        "user%5Bsid%5D",
        "ssoToken",
        "auth",
        "accessToken",
        "session.token",
        "jwt",
    ] {
        assert_eq!(get(&format!("/users?{name}=8f2k&q=1")), ["q"], "{name}");
    }
    // Each request to sign in is an attempt, whatever else is wrong in it.
    for (body, its) in [
        ("name=bob&pass=s3&form_id=user_login_form&op=Log+in", "name"),
        (
            "user%5Bemail%5D=a&user%5Bpassword%5D=b&locale=en",
            "user[email]",
        ),
        ("mb_id=bob&mb_password=b&url=%2F", "mb_id"),
        ("userId=bob&userPw=b&login_type=1&client_id=x", "userId"),
    ] {
        assert_eq!(names("POST", "/user/login", form, body, false), [its]);
    }
    assert!(names("POST", "/login/7", form, "lang=en", false).is_empty());
    let query = "email=a&password=b&lang=en";
    assert_eq!(get(&format!("/login?{query}")), ["email"]);
    // A page to sign in on is none.
    assert_eq!(get("/login?next=/account&lang=en"), ["next", "lang"]);
    assert!(names("POST", "/a", "application/json", r#"{"a": "x""#, false).is_empty());
    assert!(names("POST", "/a", "multipart/form-data", "q=1", false).is_empty());
    // The stack of a thread has no room for each level of such a body.
    let deep = format!("{}\"a\"{}", "[".repeat(100_000), "]".repeat(100_000));
    assert!(names("POST", "/a", "application/json", &deep, false).is_empty());
    let body = r#"{"query":"{ a }","operationName":"A","variables":{"id":"7"}}"#;
    assert_eq!(
        names("POST", "/graphql", "application/json", body, true),
        ["variables.id"]
    );
}

#[tokio::test]
async fn a_value_that_reacts_is_told_with_its_proof() {
    let cases: [(&str, Page, &str, &str); 15] = [
        // `LIKE '%<q>%'`: with two quotes it looks for one, and has no result.
        (
            "/search?q=shoe",
            |q, _| between_quotes(q, '\'').map_or_else(sql_error, |q| results(&q)),
            "q reacts to a quote",
            "' gives 500, '' gives 200",
        ),
        // A page that has the length of what it got, or that of what it is.
        (
            "/search?q=shoe",
            |q, _| match between_quotes(q, '\'') {
                Some(_) => page(format!("<p>{} letters</p>", q.len())),
                None => sql_error(),
            },
            "q reacts to a quote",
            "' gives 500, '' gives 200",
        ),
        (
            "/search?q=shoe",
            |q, _| match between_quotes(q, '\'') {
                Some(q) => Json(json!({ "length": q.len(), "q": q })).into_response(),
                None => sql_error(),
            },
            "q reacts to a quote",
            "' gives 500, '' gives 200",
        ),
        // An app that keeps its errors to itself.
        (
            "/search?q=shoe",
            |q, _| match between_quotes(q, '\'') {
                Some(q) => results(&q),
                None => page("<h1>Something went wrong</h1>".to_string()),
            },
            "q reacts to a quote",
            "' gives another answer than ''",
        ),
        (
            "/search?q=shoe",
            |q, _| between_quotes(q, '"').map_or_else(sql_error, |q| results(&q)),
            "q reacts to a double quote",
            "\" gives 500, \"\" gives 200",
        ),
        (
            "/search?q=shoe",
            |q, _| between_quotes(q, '\\').map_or_else(sql_error, |q| results(&q)),
            "q reacts to a backslash",
            "\\ gives 500, \\\\ gives 200",
        ),
        // A column of numbers. MySQL has no row for `/0`, and PostgreSQL an
        // error like any other.
        (
            "/list?q=1002",
            |q, _| match worked_out(q) {
                None => sql_error(),
                Some(id) => page(id.map_or(String::new(), |id| format!("Order {id}"))),
            },
            "q is worked out",
            "/0 gives another answer than /1",
        ),
        (
            "/list?q=1002",
            |q, _| match worked_out(q).flatten() {
                None => sql_error(),
                Some(id) => page(format!("Order {id}")),
            },
            "q is worked out",
            "/0 gives 500, /1 gives 200",
        ),
        (
            "/list?q=price",
            |q, _| sorted_by(q),
            "q reacts to a comment",
            "/x*/ gives 500, /*x*/ gives 200",
        ),
        (
            "/items/1002",
            |id, _| other_app(id),
            "items/{number} is read as a path",
            "x/../1002 gives 200, x/../x1002 gives 404",
        ),
        (
            "/item?q=1002",
            |id, _| other_app(id),
            "q is read as a path",
            "x/../1002 gives 200, x/../x1002 gives 404",
        ),
        (
            "/hello?q=ada",
            |q, _| page(format!("Hello {}", escaped(&jinja(q)))),
            "q is run as a template",
            "",
        ),
        (
            "/hello?q=ada",
            |q, _| page(format!("Hello {q}")),
            "q comes back unescaped",
            "",
        ),
        (
            "/hello?q=ada",
            |q, _| {
                page(format!(
                    "<input value=\"{}\">",
                    escaped(q).replace("&quot;", "\"")
                ))
            },
            "q comes back unescaped",
            "",
        ),
        (
            "/hello?q=ada",
            // As PHP did it for long.
            |q, _| {
                page(format!(
                    "<input value='{}'>",
                    escaped(q).replace("&#39;", "'")
                ))
            },
            "q comes back unescaped",
            "",
        ),
    ];
    for (path, page, title, proof) in cases {
        let app = serve(page).await;
        let (told, reacted) = says(&app, path).await;
        assert_eq!(told, "1 of 1 value reacted.", "{title}: {reacted:?}");
        assert!(reacted[0].starts_with(title), "{reacted:?}");
        assert!(reacted[0].ends_with(proof), "{reacted:?}");
        let found = listed(&app).await;
        let found: Vec<_> = found.iter().filter(|it| it.title == title).collect();
        assert_eq!(found.len(), 1, "{title}");
        assert_eq!(
            found[0].check.is_some(),
            proof.contains("gives 2") || proof.contains("gives 5") || title.ends_with("template"),
            "{title}"
        );
        assert!(found[0].path == path || found[0].category == returned_input::CATEGORY);

        // The second time it is the same finding.
        let id = app.walk(path, &[]).await;
        let again = run(&app, id, json!({})).await.unwrap();
        assert_eq!(again["values"][0]["finding"], json!(found[0].id), "{again}");
    }
}

// A page that hands its state to its own script as JSON escapes the quotes, and
// `</script` ends the script in there all the same.
#[tokio::test]
async fn a_string_of_a_script_gets_one_more_request() {
    fn state(json: String) -> Response {
        page(format!("<script>window.state = {{\"q\": {json}}}</script>"))
    }
    // What reacts is looked at seven times more.
    let cases: [(&str, Page, u64, bool); 7] = [
        ("as it is", |q, _| state(json!(q).to_string()), 18, true),
        (
            "the state of a page as JSON",
            |q, _| {
                let state = json!({ "q": q });
                page(format!(
                    "<script type=\"application/json\">{state}</script>"
                ))
            },
            18,
            true,
        ),
        // As `json_encode` of PHP does.
        (
            "with \\/",
            |q, _| state(json!(q).to_string().replace('/', "\\/")),
            11,
            false,
        ),
        (
            "without the end of a script",
            |q, _| state(json!(q.replace("</script", "")).to_string()),
            11,
            false,
        ),
        (
            "with \\u003c",
            |q, _| state(json!(q).to_string().replace('<', "\\u003c")),
            10,
            false,
        ),
        (
            "in an attribute",
            |q, _| {
                let q = escaped(q).replace("&lt;", "<");
                page(format!("<input value=\"{q}\">"))
            },
            10,
            false,
        ),
        // The page has a finding by then.
        (
            "in the text too",
            |q, _| page(format!("<p>{q}</p><script>q = {}</script>", json!(q))),
            17,
            true,
        ),
    ];
    for (what, page, sent, reacts) in cases {
        let app = serve(page).await;
        let id = app.walk("/hello?q=ada", &[]).await;
        let answer = run(&app, id, json!({})).await.unwrap();
        let expected = match reacts {
            true => "1 of 1 value reacted.",
            false => "Nothing reacted.",
        };
        assert_eq!(
            (&answer["says"], &answer["sent"]),
            (&json!(expected), &json!(sent)),
            "{what}: {answer}"
        );
        let titles: Vec<_> = listed(&app).await.into_iter().map(|it| it.title).collect();
        let one = reacts.then_some("q comes back unescaped");
        assert_eq!(titles, Vec::from_iter(one), "{what}");
    }
}

// It said "Gone" of what a check had found a moment ago.
#[tokio::test]
async fn a_token_that_was_renewed_meanwhile_is_taken() {
    let (app, seen) = renewing(4, |_| page("nothing of it".to_string())).await;
    let id = app.walk("/?q=shoe", &[("cookie", &token(1))]).await;
    run(&app, id, json!({})).await.unwrap();
    let seen = seen.lock().unwrap();
    let (before, since) = seen.split_at(4);
    assert!(before.iter().all(|it| *it == token(1)));
    assert!(since.len() > 3 && since.iter().all(|it| *it == token(301)));
}

// With tokens of five minutes, each check of a request from before looked signed out.
#[tokio::test]
async fn a_request_from_before_goes_on_as_the_same_account() {
    let (app, id, seen) = from_before(|_| page("nothing of it".to_string())).await;
    let answer = run(&app, id, json!({})).await.unwrap();
    assert_eq!(answer["sign_in"], "ada", "{answer}");
    let seen = seen.lock().unwrap();
    assert!(seen.len() > 3 && seen.iter().all(|it| *it == token(301)));
}

#[tokio::test]
async fn a_check_that_ends_signed_out_names_the_newer_sign_in() {
    let (app, id, says) = with_a_newer_one().await;
    let answer = run(&app, id, json!({})).await.unwrap();
    assert_eq!(answer["says"], format!("Stopped: {says}."));
}

#[tokio::test]
async fn a_fault_that_is_found_again_is_still_there() {
    let app = serve(|q, _| between_quotes(q, '\'').map_or_else(sql_error, |q| results(&q))).await;
    let id = app.walk("/search?q=shoe", &[("cookie", ADA)]).await;
    run(&app, id, json!({})).await.unwrap();
    let found = listed(&app).await.remove(0);
    // Nobody has checked it by then: that is what a check of its own does.
    assert_eq!(found.check.as_ref().unwrap().last, None);
    let gone = crate::recheck::Checked {
        at: Utc::now() - chrono::Duration::hours(1),
        result: crate::recheck::Outcome::Gone,
        says: "Gone (200)".to_string(),
        sent: 3,
        reproduced: 0,
        each_time: false,
        sign_in: None,
        attack_id: id,
        control_id: None,
        before: Vec::new(),
    };
    let scanner = &app.session.scanner;
    assert!(scanner.set_checked(&found, gone.clone()).await);

    let again = run(&app, id, json!({})).await.unwrap();
    assert_eq!(again["values"][0]["finding"], json!(found.id), "{again}");
    let last = scanner.get(found.id).await.unwrap().check.unwrap().last;
    let last = last.unwrap();
    assert_eq!(last.says, "Still there", "{last:?}");
    assert_eq!(last.result, crate::recheck::Outcome::StillThere);
    assert!(last.at > gone.at);
    // The two that show it now, beside each other.
    let sent = |id: Uuid| app.session.store.get(id);
    let attack = sent(last.attack_id).await.unwrap();
    let control = sent(last.control_id.unwrap()).await.unwrap();
    assert_eq!((attack.status, control.status), (Some(500), Some(200)));
    assert!(attack.sequence > found_sequence(&app, &found).await);
}

async fn found_sequence(app: &App, finding: &ScannerFinding) -> u64 {
    app.session
        .store
        .get(finding.record_id)
        .await
        .unwrap()
        .sequence
}

#[tokio::test]
async fn nothing_is_written_in_doubt() {
    fn clock(at: usize) -> String {
        format!("<p>{} people look at this</p>", 1000 + at * 7)
    }
    let nothing = "Nothing reacted.";
    let moves = "1 value unclear: the page changes by itself.";
    // One of so many, by chance.
    fn any(at: usize, of: usize) -> usize {
        ((at + 1).wrapping_mul(2_654_435_761) >> 9) % of
    }
    fn word(at: usize, length: usize) -> String {
        let letter = |it| char::from(b"abcdefghkmnpqrstuvwxyz+/"[any(at * 31 + it, 24)]);
        (0..length).map(letter).collect()
    }
    let cases: [(&str, &str, Page, &str); 57] = [
        (
            "a search that echoes",
            "/search?q=shoe",
            |q, _| results(q),
            nothing,
        ),
        // `shoe"` was sent, and stands in the page.
        (
            "a picture with the word at the end of its text",
            "/search?q=shoe",
            |q, _| match q {
                "shoe" => results(q),
                "shoe\"" => page("<h1>0 results</h1><img alt=\"Red shoe\">".into()),
                _ => page("<h1>0 results</h1><img alt=\"Red boot\">".into()),
            },
            "1 value unclear: its answers do not agree.",
        ),
        // `women'` is in a name, and `women''` in none.
        (
            "a quote in the data",
            "/search?q=women",
            |q, _| results(q),
            "1 value unclear: its answers do not agree.",
        ),
        (
            "a filter in front",
            "/search?q=shoe",
            |q, _| match q.contains(['\'', '"', '\\', '{', '<']) {
                true => status(403, "Blocked"),
                false => results(q),
            },
            nothing,
        ),
        (
            "a filter for quotes that do not end",
            "/search?q=shoe",
            |q, _| match between_quotes(q, '\'') {
                Some(_) => results("shoe"),
                None => status(406, "Blocked"),
            },
            nothing,
        ),
        (
            "the length of it",
            "/a?q=shoe",
            |q, _| page(format!("<p>{} letters</p>", q.len())),
            nothing,
        ),
        (
            "the length of it, up to a limit",
            "/a?q=shoe",
            |q, _| match q.len() {
                0..=5 => page(format!("<p>{} letters</p>", q.len())),
                _ => status(400, "Too long"),
            },
            nothing,
        ),
        (
            "ignored",
            "/a?q=shoe",
            |_, _| page("Hello".to_string()),
            nothing,
        ),
        (
            "parseInt",
            "/a?q=7",
            |q, _| {
                let digits: String = q.chars().take_while(char::is_ascii_digit).collect();
                match digits.parse::<u64>() {
                    Ok(id) => page(format!("Item {id}")),
                    Err(_) => status(400, "No number"),
                }
            },
            nothing,
        ),
        (
            "a date",
            "/a?q=12",
            // As `new Date` of a browser reads the month, the day and the year.
            |q, _| {
                let parts: Vec<_> = q.split('/').map(str::parse::<u32>).collect();
                match &parts[..] {
                    [Ok(12)] | [Ok(12), Ok(1)] | [Ok(12), Ok(1), Ok(1)] => {
                        page("1 December".into())
                    }
                    _ => status(400, "No date"),
                }
            },
            "1 value unclear: its answers do not agree.",
        ),
        (
            "a list of allowed values",
            "/a?q=price",
            |q, _| match q {
                "price" => results("shoe"),
                _ => status(400, &format!("{q} is not a field")),
            },
            nothing,
        ),
        (
            "a token of another length each time",
            "/login?q=ada",
            |_, at| {
                let token = word(at, 5 + any(at, 9));
                Json(json!({ "ok": true, "token": token })).into_response()
            },
            nothing,
        ),
        (
            "numbers and times of its own",
            "/me?q=ada",
            |_, at| {
                let own =
                    json!({ "at": 1_700_000 + at, "seen": any(at, 9), "is_new": any(at, 2) == 0 });
                Json(json!({ "name": "ada", "own": own })).into_response()
            },
            nothing,
        ),
        (
            "a list of JSON in random order",
            "/shoes?q=shoe",
            |_, at| {
                let mut shoes = SHOES.map(|it| (any(at * 5 + it.len(), 97), json!({ "name": it })));
                shoes.sort_by_key(|it| it.0);
                Json(json!(shoes.map(|it| it.1))).into_response()
            },
            nothing,
        ),
        (
            "an advertisement now and then",
            "/shoes?q=shoe",
            |_, at| {
                let mut shoes = json!({ "shoes": SHOES });
                if at % 3 == 1 {
                    shoes["ad"] = json!({ "text": "Boots for less" });
                }
                Json(shoes).into_response()
            },
            moves,
        ),
        (
            "another advertisement out of a hundred each time",
            "/search?q=shoe",
            |_, at| {
                page(format!(
                    "<h1>Shoes</h1><p>Red</p><b>New in: {}</b>",
                    word(any(at, 100), 6)
                ))
            },
            nothing,
        ),
        (
            "one of a hundred texts each time",
            "/search?q=shoe",
            |_, at| {
                let any = any(at, 100);
                page(format!(
                    "<h1>Shoes</h1><p>Red</p><b>{} is {}</b>",
                    word(any, 6),
                    word(any * 3, 5)
                ))
            },
            moves,
        ),
        (
            "an A/B test",
            "/shoes?q=shoe",
            |_, at| {
                let of = |look: &str, more: Value| json!({ "shoes": SHOES, look: more });
                Json(match any(at, 2) {
                    0 => of("grid", json!({ "columns": 3 })),
                    _ => of("list", json!(true)),
                })
                .into_response()
            },
            moves,
        ),
        (
            "an A/B test in a page",
            "/shoes?q=shoe",
            |_, at| match any(at, 2) {
                0 => page("<h1>Shoes</h1><p>Red</p><p>Blue</p><button>Buy</button>".into()),
                _ => page("<h1>Shoes</h1><p>Red</p><p>Blue</p><a class=add>Add to bag</a>".into()),
            },
            nothing,
        ),
        (
            "two pages that have nothing in common",
            "/shoes?q=shoe",
            |_, at| match any(at, 2) {
                0 => page("<h1>Shoes</h1><p>Red</p><p>Blue</p>".into()),
                _ => Html("<h2>All that we sell</h2><i>Red</i><i>Blue</i>").into_response(),
            },
            moves,
        ),
        (
            "what is left of a rate, in the body",
            "/me?q=ada",
            |_, at| Json(json!({ "name": "ada", "left": 60 - at.min(60) })).into_response(),
            nothing,
        ),
        // It is none left with the first requests for the value.
        (
            "a rate that ends, in the body",
            "/me?q=ada",
            |_, at| {
                Json(match at {
                    0..=6 | CAPTURED => json!({ "name": "ada", "left": 7 - at.min(7) }),
                    _ => json!({ "error": "Too many requests" }),
                })
                .into_response()
            },
            "Stopped after 0 of 1 value: the request as it is gets another answer now. 1 value \
             unclear.",
        ),
        (
            "a balancer with two versions",
            "/me?q=ada",
            |_, at| {
                let new =
                    json!({ "name": "ada", "version": 2, "groups": [], "token": word(at, 6) });
                let old = json!({ "name": "ada", "version": 1, "token": word(at, 6) });
                Json(if at % 2 == 0 { new } else { old }).into_response()
            },
            moves,
        ),
        (
            "a balancer with two versions, by chance",
            "/me?q=ada",
            |_, at| {
                let new =
                    json!({ "name": "ada", "version": 2, "groups": [], "token": word(at, 6) });
                let old = json!({ "name": "ada", "version": 1, "token": word(at, 6) });
                Json(if any(at, 3) == 0 { new } else { old }).into_response()
            },
            moves,
        ),
        (
            "a page with a new nonce and a field against forgery",
            "/search?q=shoe",
            |q, at| {
                page(format!(
                    "<h1>Results for {}</h1><script nonce=\"{}==\" src=/a.js></script>\
                     <input type=hidden name=csrf value={}><p>Red</p>",
                    escaped(q),
                    word(at, 22),
                    word(at * 7, 9)
                ))
            },
            nothing,
        ),
        (
            "it leads on with a new code",
            "/authorize?q=shop",
            |_, at| {
                leads(&format!(
                    "https://app.example.com/cb?code={}&state=1",
                    word(at, 9)
                ))
            },
            nothing,
        ),
        (
            "it leads to a new page each time",
            "/start?q=shop",
            |_, at| leads(&format!("/orders/{}", word(at, 9))),
            moves,
        ),
        (
            "a counter",
            "/search?q=shoe",
            |_, at| page(clock(at)),
            nothing,
        ),
        (
            "a list in another order",
            "/search?q=shoe",
            |_, at| page(format!("{} {}", SHOES[at % 3], SHOES[(at + 1) % 3])),
            nothing,
        ),
        (
            "a 500 now and then",
            "/search?q=shoe",
            |_, at| match at % 5 {
                3 => status(500, "Oops"),
                _ => page("Shoes".to_string()),
            },
            "1 value unclear: its answers do not agree.",
        ),
        // The page as it is comes from a cache for the first two.
        (
            "each second request fails",
            "/search?q=shoe",
            |_, at| match at > 1 && at % 2 == 0 {
                true => status(500, "Oops"),
                false => page("Shoes".to_string()),
            },
            "1 value unclear: its answers do not agree.",
        ),
        (
            "the last part of what it gets",
            "/a?q=1002",
            |q, _| match q.rsplit('/').next() {
                Some("1002") => page("Order 1002".to_string()),
                _ => status(404, "nothing"),
            },
            nothing,
        ),
        (
            "an unknown id gets the first",
            "/a?q=1002",
            |_, _| page("Order 1".into()),
            nothing,
        ),
        (
            "a template that stays a text",
            "/hello?q=ada",
            |q, _| page(format!("Hello {}", escaped(q))),
            nothing,
        ),
        (
            "too long a value",
            "/a?q=shoe",
            |q, _| match q.len() > 5 {
                true => status(400, "Too long"),
                false => page("Shoe".to_string()),
            },
            nothing,
        ),
        (
            "it signs out",
            "/a?q=shoe",
            |_, at| match at {
                CAPTURED => page("Shoe".to_string()),
                _ => axum::response::Redirect::to("/login").into_response(),
            },
            "Stopped: Looks signed out.",
        ),
        (
            "a file that nobody asks for",
            "/file?q=invoice.pdf",
            |_, _| page("Invoice 7".to_string()),
            nothing,
        ),
        (
            "the name of a file without its folder",
            "/file?q=invoice.pdf",
            |q, _| match q.rsplit(['/', '\\']).next() {
                Some("invoice.pdf") => page("Invoice 7".to_string()),
                _ => status(404, "nothing"),
            },
            nothing,
        ),
        (
            "a list of allowed files",
            "/file?q=mail/welcome",
            |q, _| match q {
                "mail/welcome" => page("Welcome".to_string()),
                _ => status(404, &format!("There is no {q}")),
            },
            nothing,
        ),
        (
            "a filter in front of ../",
            "/file?q=invoice.pdf",
            |q, _| match percent_decode(q) {
                it if it.contains("..") || it.contains("etc/passwd") => status(403, "Blocked"),
                it if it.trim_start_matches("./") == "invoice.pdf" => page("Invoice 7".into()),
                _ => status(404, "nothing"),
            },
            nothing,
        ),
        // It steps over the signs, and a word more finds nothing.
        (
            "a search for a file",
            "/file?q=invoice.pdf",
            |q, _| {
                let words = q.split(|it: char| !it.is_ascii_alphanumeric());
                let words: Vec<_> = words.filter(|it| !it.is_empty()).collect();
                page(match &words[..] {
                    ["invoice", "pdf"] => format!("{}: 1 result", escaped(q)),
                    _ => format!("{}: no results", escaped(q)),
                })
            },
            nothing,
        ),
        (
            "a page about the file",
            "/wiki?q=mail/welcome",
            |q, _| match q {
                _ if percent_decode(q).contains("passwd") => page(format!("<pre>{ACCOUNTS}</pre>")),
                "mail/welcome" | "mail/./welcome" => page("Welcome".to_string()),
                _ => status(404, "nothing"),
            },
            nothing,
        ),
        (
            "a page about the file, for whatever has ../ in it",
            "/wiki?q=mail/welcome",
            |q, _| match q.contains("..") {
                true => page(format!("<pre>{ACCOUNTS}</pre>")),
                false if q.ends_with("/welcome") && q.len() < 15 => page("Welcome".to_string()),
                false => status(404, "nothing"),
            },
            nothing,
        ),
        (
            "a file that counts its visitors",
            "/file?q=invoice.pdf",
            |_, at| page(clock(at)),
            nothing,
        ),
        (
            "it leads to a page to sign in on, which has the address",
            "/cart?q=/account",
            |q, _| leads(&format!("/login?next={q}")),
            "Each request got 302, so nothing can be said.",
        ),
        (
            "a list of hosts that it may lead to",
            "/go?q=https://partner.example.com/a",
            |q, _| match Url::parse("http://127.0.0.1/go").unwrap().join(q) {
                Ok(it) if it.host_str() == Some("partner.example.com") => leads(q),
                _ => leads("/"),
            },
            nothing,
        ),
        (
            "it leads to pages of its own alone",
            "/go?q=/account",
            |q, _| leads(&format!("/{}", q.trim_matches(['/', '\\', '\t']))),
            nothing,
        ),
        (
            "a page that says goodbye",
            "/go?q=/account",
            |q, _| {
                match q {
                "/account" => leads(q),
                _ => page(format!(
                    "You are leaving us: <a href=\"{0}\">{0}</a><!-- <meta http-equiv=refresh content=\"0;url={0}\"> -->",
                    escaped(q)
                )),
            }
            },
            nothing,
        ),
        (
            "an address of its own that has the other one in its query",
            "/go?q=/account",
            |q, _| match q {
                "/account" => leads(q),
                _ => leads(&format!("/leaving?to={q}")),
            },
            nothing,
        ),
        (
            "the slashes are written in numbers",
            "/go?q=/account",
            |q, _| {
                leads(&format!(
                    "/{}",
                    percent_encode(q.trim_start_matches('/'), |it| it != b'/' && it != b'\\')
                ))
            },
            nothing,
        ),
        (
            "an answer that is no redirect",
            "/go?q=/account",
            |q, _| {
                (
                    StatusCode::CREATED,
                    [("location", q.replace(char::is_control, ""))],
                )
                    .into_response()
            },
            "Nothing reacted. 12 answers were 201, and what they made is still there.",
        ),
        (
            "an app of the phone, whatever stands behind its name",
            "/go?q=shop://open",
            |q, _| leads(if q.starts_with("shop:") { q } else { "/" }),
            nothing,
        ),
        (
            "a line break stays in numbers",
            "/lang?q=en",
            |q, _| in_a_header(&percent_encode(q, |it| it.is_ascii_graphic())),
            nothing,
        ),
        (
            "a line break becomes a space",
            "/lang?q=en",
            |q, _| in_a_header(&q.split(char::is_control).collect::<Vec<_>>().join(" ")),
            nothing,
        ),
        (
            "nobody takes a line break",
            "/lang?q=en",
            |q, _| match q.is_ascii() && !q.contains(char::is_control) {
                true => in_a_header(q),
                false => status(400, "no"),
            },
            nothing,
        ),
        (
            "a cache that keeps the header of the first",
            "/lang?q=en",
            |q, _| {
                static KEPT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
                let mut answer = in_a_header("en");
                let its = q.split_once("\r\n").and_then(|(_, it)| it.split_once(':'));
                if let Some((name, _)) = its {
                    let name = KEPT.get_or_init(|| name.to_string());
                    let name = axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap();
                    answer.headers_mut().insert(name, "1".parse().unwrap());
                }
                answer
            },
            "1 value unclear: %0D%0Ax-NAME: 1 came back as a header once: its answers do not agree.",
        ),
        // Whoever asks next gets what the one before was sent to.
        (
            "a cache that keeps one answer for all",
            "/go?q=/account",
            |q, at| {
                static KEPT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
                match q.contains(".example.com") && at != CAPTURED {
                    true => leads(KEPT.get_or_init(|| q.to_string())),
                    false => leads("/account"),
                }
            },
            "1 value unclear: https://NAME.example.com/ sent a browser to https://NAME.example.com/ once: its answers do not agree.",
        ),
    ];
    let at_random = Regex::new("k[0-9a-f]{15}").unwrap();
    for (what, path, page, expected) in cases {
        let app = serve(page).await;
        let (told, reacted) = says_of(&app, browsed(&app, path, page).await).await;
        let told = at_random.replace_all(&told, "NAME");
        assert!(reacted.is_empty(), "{what}: {reacted:?}");
        assert_eq!(told, expected, "{what}");
        assert!(listed(&app).await.is_empty(), "{what}");
    }
}

/// A request with a body, as a browser would have sent it.
pub(super) async fn post(app: &App, method: &str, kind: &'static str, body: &str) -> Uuid {
    let id = app.walk("/search", &[("content-type", kind)]).await;
    let mut record = app.session.store.get(id).await.unwrap();
    (record.id, record.method) = (Uuid::new_v4(), method.to_string());
    record.request.body_preview = body.to_string();
    record.request.body_size = body.len();
    let id = record.id;
    app.session.store.insert(record).await;
    id
}

/// What MySQL reads of a statement: a comment goes up to the end of its line. None
/// where a quote stays open, which is an error.
fn without_comments(statement: &str) -> Option<String> {
    let mut read = String::new();
    let mut rest = statement;
    while let Some(letter) = rest.chars().next() {
        let end = match letter {
            '\'' | '"' => 1 + rest[1..].find(letter)? + 1,
            '#' => rest.find('\n').unwrap_or(rest.len()),
            '-' if rest.starts_with("-- ") => rest.find('\n').unwrap_or(rest.len()),
            '/' if rest.starts_with("/*") => rest.find("*/")? + 2,
            _ => letter.len_utf8(),
        };
        if !matches!(&rest[..end], it if it.starts_with(['#']) || it.starts_with("-- ") || it.starts_with("/*"))
        {
            read += &rest[..end];
        }
        rest = &rest[end..];
    }
    Some(read)
}

// Without its WHERE, a statement that changes one row changes each.
#[tokio::test]
async fn no_value_cuts_the_end_off_a_statement() {
    let app = serve(|_, _| page("Saved".to_string())).await;
    let form = "application/x-www-form-urlencoded";
    for value in ["42", "bob", "/cart", "Ada Lovelace"] {
        let id = post(
            &app,
            "POST",
            form,
            &format!("q={}", value.replace(' ', "+")),
        )
        .await;
        let before = app.sent().await.len();
        run(&app, id, json!({ "can_change": true })).await.unwrap();
        // The last one first.
        let mut sent = app.sent().await;
        sent.truncate(sent.len() - before);
        assert!(sent.len() > 7, "{value}: {}", sent.len());
        for (row, _) in sent {
            let body = row.request.body_preview;
            let (_, q) = form_urlencoded::parse(body.as_bytes()).next().unwrap();
            for around in ["", "'", "\""] {
                let statement = format!("UPDATE users SET age={around}{q}{around} WHERE id=7");
                if let Some(read) = without_comments(&statement) {
                    assert!(read.contains("WHERE id=7"), "{q:?} makes it {read}");
                }
            }
        }
    }
}

// Three wrong ones in a row, and the right one opens nothing any more.
#[tokio::test]
async fn no_check_locks_an_account() {
    let router = axum::Router::new().fallback(|body: String| async move {
        static WRONG: AtomicUsize = AtomicUsize::new(0);
        let fields: std::collections::HashMap<_, _> = form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        let of = |name: &str| fields.get(name).map(String::as_str);
        match (of("name"), of("pass"), of("certNo")) {
            _ if WRONG.load(Ordering::SeqCst) > 2 => page("Blocked".to_string()),
            (Some("bob"), Some("s3"), _) => {
                WRONG.store(0, Ordering::SeqCst);
                page("Hello bob".to_string())
            }
            (.., Some("483920")) => {
                WRONG.store(0, Ordering::SeqCst);
                page("Verified".to_string())
            }
            (Some(name), ..) if name != "bob" => page("Unknown".to_string()),
            _ => {
                WRONG.fetch_add(1, Ordering::SeqCst);
                page("Wrong".to_string())
            }
        }
    });
    let app = App::with(router).await;
    for (path, body) in [
        ("/user/login", "name=bob&pass=s3&form_id=user_login_form"),
        ("/cert/check.do", "certNo=483920&phone=010"),
    ] {
        let id = post(&app, "POST", "application/x-www-form-urlencoded", body).await;
        let mut record = app.session.store.get(id).await.unwrap();
        (record.id, record.path) = (Uuid::new_v4(), path.to_string());
        let id = record.id;
        app.session.store.insert(record).await;
        let id = answered(&app, id).await;
        let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
        let says = answer["says"].as_str().unwrap();
        assert!(says.starts_with("Nothing reacted. Not tried: "), "{answer}");
        for (row, _) in app.sent().await {
            let shown = row.response.unwrap().body_preview;
            assert!(!shown.contains("Blocked"), "{path}: {shown}");
        }
    }
}

// A number of JSON is where the ID stands in many an API, and "Nothing reacted" was all
// that anybody read of it.
#[tokio::test]
async fn a_value_that_gets_no_sign_is_named() {
    const FORM: &str = "multipart/form-data; boundary=x1";
    let parts =
        "--x1\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nRed shoe\r\n--x1\r\n\
                 Content-Disposition: form-data; name=\"photo\"; filename=\"a.txt\"\r\n\
                 Content-Type: text/plain\r\n\r\nA shoe: red\r\n--x1--\r\n";
    let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<order xmlns=\"http://example.com/order\">\n  \
               <title>Red shoe</title>\n  <text lang=\"en\">Ring twice</order>";
    let graphql = |variables: Value| {
        let query = "query Shoes($first: Int, $name: String) { shoes(first: $first, name: $name, \
                     size: 42) { id } }";
        json!({ "query": query, "variables": variables }).to_string()
    };
    let (json, xml_type, gql) = ("application/json", "text/xml", "application/graphql");
    let app = serve(|q, _| results(q)).await;
    for (kind, body, tried, says) in [
        (json, r#"{"productId":3,"note":"blue"}"#, "note", "productId"),
        (json, r#"{"items":[{"id":3},{"id":4}],"note":"blue","at":[1,2],"is_new":true}"#, "note", "items.id, at"),
        // First what a wrong one can do harm by.
        (json, r#"{"productId":3,"note":"blue","csrf":"ab12"}"#, "note", "csrf, productId"),
        (json, &graphql(json!({ "first": 3, "name": "Ada" })), "variables.name", "variables.first"),
        (json, r#"{"productId":3,"qty":2}"#, "", "productId, qty are not tried"),
        (json, r#"{"qty":2}"#, "", "qty is not tried"),
        (json, &graphql(json!({ "first": 3 })), "", "variables.first is not tried"),
        (json, r#"{"password":"x","qty":2}"#, "", "password is left out, as a wrong one can sign out or lock an account, and qty is not tried"),
        (FORM, parts, "", "title, photo are not tried"),
        (xml_type, xml, "", "the XML body (it is not well-formed) is not tried"),
        // The text of an operation is no value, and neither is a text of no kind.
        (gql, "query Shoes { shoes(first: 3, name: \"Ada\") { id } }", "", ""),
        ("text/plain", "Dear shop: a shoe = red", "", ""),
    ] {
        let id = post(&app, "PUT", kind, body).await;
        let answer = run(&app, id, json!({ "preview": true })).await;
        let expected = match (tried, says) {
            ("", "") => Err("400 This request has no value to check.".to_string()),
            ("", _) => Err(format!("400 This request has no value to check: {says}.")),
            _ => Ok((json!([tried]), json!(format!("Not tried: {says}")))),
        };
        let told = answer.map(|it| {
            let last = it["tries"].as_array().and_then(|it| it.last().cloned());
            (it["values"].clone(), last.unwrap_or_default())
        });
        assert_eq!(told, expected, "{body}");
    }
}

// The same wrong password again and again is what locks an account.
#[tokio::test]
async fn a_sign_in_that_was_refused_is_not_sent_again() {
    let app = serve(|q, _| results(q)).await;
    let form = "application/x-www-form-urlencoded";
    for (body, status, goes_out) in [
        ("user=bob&pass=wrong", 401, false),
        ("user=bob&pass=wrong", 403, false),
        ("user=bob&apiKey=wrong", 403, false),
        ("phone=010&parcel=0000", 429, false),
        ("q=shoe&csrf_token=ab12cd34ef56", 403, true),
    ] {
        let id = post(&app, "POST", form, body).await;
        let mut record = app.session.store.get(id).await.unwrap();
        (record.id, record.status) = (Uuid::new_v4(), Some(status));
        let id = record.id;
        app.session.store.insert(record).await;
        let before = app.sent().await.len();
        let answer = run(&app, id, json!({ "can_change": true })).await;
        let case = format!("{body} {status}: {answer:?}");
        assert_eq!(answer.is_ok(), goes_out, "{case}");
        if let Err(why) = answer {
            assert!(why.contains("can lock an account"), "{case}");
            assert_eq!(app.sent().await.len(), before, "{case}");
        }
    }
}

// It was accepted once, and nothing that is said of it now is of its values.
#[tokio::test]
async fn a_request_that_gets_another_answer_by_now_ends_the_check() {
    /// Each answer has a token of its own and a count of the day beside its words.
    fn with_token(at: usize, was: &str, is: &str) -> Response {
        let (count, says) = if at == CAPTURED { (9, was) } else { (12, is) };
        let token = [(); 2]
            .map(|_| Uuid::new_v4().simple().to_string())
            .concat();
        let token = format!("<meta name=\"csrf-token\" content=\"{token}\">");
        page(format!(
            "{token}<h1>{says}</h1><p>{count} people are here</p>"
        ))
    }
    let cases: [(&str, Page, &str, usize); 11] = [
        (
            "an invitation that was used",
            |_, at| match at {
                CAPTURED => page("Welcome".to_string()),
                _ => status(410, "Gone"),
            },
            "Stopped: the request as it is answers 410 now.",
            1,
        ),
        (
            "an order that was paid",
            |_, at| match at {
                CAPTURED => Json(json!({ "ok": true })).into_response(),
                _ => status(409, "It is paid"),
            },
            "Stopped: the request as it is answers 409 now.",
            1,
        ),
        (
            "the same in a page",
            |_, at| match at {
                CAPTURED => page("Your order is on its way".to_string()),
                _ => page("This order was paid before".to_string()),
            },
            "Stopped: the request as it is gets another answer now.",
            5,
        ),
        (
            "a number that is another one",
            |_, at| Json(json!({ "result": i32::from(at == CAPTURED) })).into_response(),
            "Stopped: the request as it is gets another answer now.",
            5,
        ),
        (
            "the same without a word",
            |_, at| status(200, &i32::from(at == CAPTURED).to_string()),
            "Stopped: the request as it is gets another answer now.",
            5,
        ),
        (
            "a page that refuses, with a token",
            |_, at| with_token(at, "Your orders", "You may not see this"),
            "Stopped: the request as it is gets another answer now.",
            5,
        ),
        (
            "a link that was used, with a token",
            |_, at| with_token(at, "Your address is confirmed", "This link was used"),
            "Stopped: the request as it is gets another answer now.",
            5,
        ),
        (
            "a session that ended, with a token",
            |_, at| with_token(at, "Your orders", "Your session has ended"),
            "Stopped: the request as it is gets another answer now.",
            5,
        ),
        (
            "a new token in each answer",
            |_, at| with_token(at, "Your orders", "Your orders"),
            "Nothing reacted.",
            0,
        ),
        // What a page counts has changed since.
        (
            "a page with a count of the day",
            |_, at| {
                page(format!(
                    "{} people look at this",
                    if at == CAPTURED { 9 } else { 12 }
                ))
            },
            "Nothing reacted.",
            0,
        ),
        // It changes by itself, and all that holds still is as it was.
        (
            "a page with a clock",
            |_, at| page(format!("12 orders. It is {at} past noon.")),
            "Nothing reacted.",
            0,
        ),
    ];
    for (what, page, expected, sent) in cases {
        let app = serve(page).await;
        let id = browsed(&app, "/order?q=ada", page).await;
        let answer = run(&app, id, json!({})).await.unwrap();
        assert_eq!(answer["says"], expected, "{what}: {answer}");
        assert!(sent == 0 || answer["sent"] == sent, "{what}: {answer}");
    }
}

/// Checks a finding again as the person does who said yes to one more request.
async fn retested(app: &App, finding: Uuid) -> String {
    let routes = recheck::routes().with_state(Arc::clone(&app.state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await });
    let session = app.session.id();
    let url = format!("http://{at}/api/findings/{finding}/retest?session_id={session}&once=true");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let answer = client.post(url).send().await.unwrap().text().await.unwrap();
    match serde_json::from_str::<Value>(&answer) {
        Ok(told) => told["says"].as_str().unwrap().to_string(),
        Err(_) => answer,
    }
}

// Each value that goes out can make one more webhook, and nobody takes them away.
#[tokio::test]
async fn what_a_check_made_is_told() {
    let form = "application/x-www-form-urlencoded";
    let made: Page = |_, _| (StatusCode::CREATED, Json(json!({ "ok": true }))).into_response();
    let once: Page = |_, at| match at {
        0 => (StatusCode::CREATED, Json(json!({ "ok": true }))).into_response(),
        _ => status(429, "Later"),
    };
    let none: Page = |_, _| Json(json!({ "ok": true })).into_response();
    for (page, ends) in [
        (
            made,
            " answers were 201, and what they made is still there.",
        ),
        (once, " 1 answer was 201, and what it made is still there."),
        (none, "Nothing reacted."),
    ] {
        let app = serve(page).await;
        let id = post(&app, "POST", form, "q=shoe").await;
        let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
        let says = answer["says"].as_str().unwrap();
        assert!(says.ends_with(ends), "{answer}");
        if ends.starts_with(" answers") {
            assert!(
                says.contains(&format!(" {}{ends}", answer["sent"])),
                "{answer}"
            );
        }
    }
}

// A session ends before a finding is checked again, and each framework says so in its own
// way before the app reads a value. A POST goes out alone, so no control tells it.
#[tokio::test]
async fn a_refusal_of_a_request_that_goes_out_alone_is_no_repair() {
    static NOW: AtomicUsize = AtomicUsize::new(0);
    /// The status now, and where the app takes the value for a name that nobody has.
    fn answers(q: &str, unknown: u16) -> Response {
        match NOW.load(Ordering::SeqCst) {
            0 if between_quotes(q, '\'').is_none() => sql_error(),
            0 | 1 if q == "shoe" || unknown == 302 => leads("/profile"),
            0 | 1 => status(unknown, "Nobody has this name"),
            302 => leads("/login"),
            now => status(now as u16, "Not now"),
        }
    }
    let pages: [(Page, &str); 2] = [
        (|q, _| answers(q, 302), "Gone (302)"),
        // The harmless sign had this status, so it is that of an app that is repaired.
        (|q, _| answers(q, 404), "Gone (404)"),
    ];
    for (page, gone) in pages {
        NOW.store(0, Ordering::SeqCst);
        let app = serve(page).await;
        let id = post(&app, "POST", "application/x-www-form-urlencoded", "q=shoe").await;
        let mut record = app.session.store.get(id).await.unwrap();
        record.id = Uuid::new_v4();
        record.request.headers.push(HeaderRecord {
            name: "cookie".into(),
            value: ADA.into(),
        });
        let id = record.id;
        app.session.store.insert(record).await;
        let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
        assert_eq!(answer["says"], "1 of 1 value reacted.", "{answer}");
        let finding = listed(&app).await[0].id;
        for (now, says) in [
            (0, "Still there"),
            (
                400,
                "The server answered 400, which says nothing of the finding.",
            ),
            (
                403,
                "The server answered 403, which says nothing of the finding.",
            ),
            (
                419,
                "The server answered 419, which says nothing of the finding.",
            ),
            (
                422,
                "The server answered 422, which says nothing of the finding.",
            ),
            // The status of the fault, but not its answer.
            (
                500,
                "The server answered 500, which says nothing of the finding.",
            ),
            (302, "Signed out"),
            (401, "Signed out"),
            (0, "Still there"),
            (1, gone),
        ] {
            NOW.store(now, Ordering::SeqCst);
            assert_eq!(retested(&app, finding).await, says, "{gone}, now {now}");
        }
    }
}

// An app can say with 200 that a session is over, and a filter that it looks at the
// browser first.
#[tokio::test]
async fn an_answer_of_200_that_has_little_of_the_captured_one_is_no_repair() {
    static NOW: AtomicUsize = AtomicUsize::new(0);
    const FIXED: usize = 1;
    const OVER: usize = 2;
    /// What the query finds, if it does not fail.
    fn found(q: &str) -> Option<bool> {
        let is_open = NOW.load(Ordering::SeqCst) == 0 && between_quotes(q, '\'').is_none();
        (!is_open).then_some(q == "shoe")
    }
    let pages: [(&str, Page); 3] = [
        ("a code in the body", |q, _| {
            let answer = match (NOW.load(Ordering::SeqCst), found(q)) {
                (OVER, _) => json!({ "code": 40101, "msg": "Login expired", "data": null }),
                (_, Some(true)) => json!({ "code": 0, "msg": "ok", "data": ["Red shoe"] }),
                (_, Some(false)) => json!({ "code": 0, "msg": "ok", "data": [] }),
                (_, None) => return sql_error(),
            };
            Json(answer).into_response()
        }),
        ("an error by its name", |q, _| {
            let answer = match (NOW.load(Ordering::SeqCst), found(q)) {
                (OVER, _) => json!({ "success": false, "error": "SESSION_EXPIRED" }),
                (_, Some(is_any)) => json!({ "success": true, "saved": is_any }),
                (_, None) => return sql_error(),
            };
            Json(answer).into_response()
        }),
        ("a page of a filter", |q, _| {
            match (NOW.load(Ordering::SeqCst), found(q)) {
                (OVER, _) => {
                    Html("<title>One moment</title><p>We look at your browser").into_response()
                }
                (_, Some(true)) => results("shoe"),
                (_, Some(false)) => results("no shoe"),
                (_, None) => sql_error(),
            }
        }),
    ];
    for (what, page) in pages {
        for alone in [false, true] {
            NOW.store(0, Ordering::SeqCst);
            let app = serve(page).await;
            let form = "application/x-www-form-urlencoded";
            let id = match alone {
                true => post(&app, "POST", form, "q=shoe").await,
                false => app.walk("/search?q=shoe", &[]).await,
            };
            let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
            assert_eq!(answer["says"], "1 of 1 value reacted.", "{what}: {answer}");
            let finding = listed(&app).await[0].id;
            let another = match alone {
                true => "The server answered 200, which says nothing of the finding.",
                false => {
                    "The control no longer answers as it did, which says nothing of the finding."
                }
            };
            for (now, says) in [
                (0, "Still there"),
                (OVER, another),
                (0, "Still there"),
                (FIXED, "Gone (200)"),
            ] {
                NOW.store(now, Ordering::SeqCst);
                let told = retested(&app, finding).await;
                assert_eq!(told, says, "{what}, alone: {alone}, now {now}");
            }
        }
    }
}

// Who is refused before a value is read learns nothing of it.
#[tokio::test]
async fn a_server_that_refuses_each_request_says_nothing_of_a_value() {
    let cases: [(Page, u16); 5] = [
        (|_, _| status(401, "Who is it?"), 401),
        (|_, _| status(403, "Not for you"), 403),
        (|_, _| status(404, "Not here"), 404),
        (|_, _| status(422, "No"), 422),
        (|_, _| leads("/login?next=%2Forder"), 302),
    ];
    for (page, status) in cases {
        let app = serve(page).await;
        let id = browsed(&app, "/order?q=ada&sort=price", page).await;
        let answer = run(&app, id, json!({})).await.unwrap();
        let says = format!("Each request got {status}, so nothing can be said");
        assert_eq!(answer["says"], format!("{says}."));
        for value in answer["values"].as_array().unwrap() {
            assert_eq!(
                (&value["came"], &value["says"]),
                (&json!("unclear"), &json!(says))
            );
        }
    }
    // One value is refused in another way, which is no fault by itself.
    let page: Page = |q, _| status(if q.contains('\'') { 400 } else { 401 }, "No");
    let app = serve(page).await;
    let id = browsed(&app, "/order?q=ada", page).await;
    let says = run(&app, id, json!({})).await.unwrap()["says"].clone();
    assert!(!says.to_string().contains("Each request"), "{says}");
    assert!(!says.to_string().contains("Nothing reacted"), "{says}");
    // What leads elsewhere, and a page that is there, say it as before.
    let page: Page = |_, _| leads("/orders/12");
    let app = serve(page).await;
    let id = browsed(&app, "/order?q=ada", page).await;
    assert_eq!(
        run(&app, id, json!({})).await.unwrap()["says"],
        "Nothing reacted."
    );
}

// Ten wrong ones under a name that nobody knows lock an account in a GET too.
#[tokio::test]
async fn no_more_than_two_wrong_ones_go_out_in_a_row() {
    static IN_A_ROW: AtomicUsize = AtomicUsize::new(0);
    static MOST: AtomicUsize = AtomicUsize::new(0);
    let router = axum::Router::new().fallback(|uri: Uri| async move {
        if uri.query().unwrap().contains("geheim=s3cret&") {
            IN_A_ROW.store(0, Ordering::SeqCst);
            return page("Orders".to_string());
        }
        MOST.fetch_max(
            1 + IN_A_ROW.fetch_add(1, Ordering::SeqCst),
            Ordering::SeqCst,
        );
        status(401, "Who is it?")
    });
    let app = App::with(router).await;
    let path = "/export?user=bob&geheim=s3cret&format=csv";
    let (told, reacted) = says(&app, path).await;
    assert_eq!((&*told, reacted.len()), ("Nothing reacted.", 0));
    assert_eq!(MOST.load(Ordering::SeqCst), WRONG_IN_A_ROW);
}

#[tokio::test]
async fn what_can_change_data_needs_a_yes() {
    let app = serve(|q, _| between_quotes(q, '\'').map_or_else(sql_error, |q| results(&q))).await;
    for (method, kind, body, name) in [
        (
            "POST",
            "application/x-www-form-urlencoded",
            "q=shoe&n=1",
            "q",
        ),
        (
            "PATCH",
            "application/json",
            r#"{"filter": {"q": "shoe", "n": 1}}"#,
            "filter.q",
        ),
    ] {
        let id = post(&app, method, kind, body).await;
        let before = app.sent().await.len();
        let counts = run(&app, id, json!({ "preview": true })).await.unwrap();
        assert_eq!(
            (&counts["can_change"], &counts["values"][0]),
            (&json!(true), &json!(name))
        );
        let why = format!("400 {method} can change data each time it is sent. Confirm that it goes out again and again.");
        assert_eq!(run(&app, id, json!({})).await.unwrap_err(), why);
        assert_eq!(app.sent().await.len(), before);

        let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
        let says = format!("{name} reacts to a quote: ' gives 500, '' gives 200");
        assert_eq!(answer["values"][0]["says"], says, "{answer}");
    }
    for (row, _) in app.sent().await {
        assert!(row.notes.iter().any(|it| it == INPUTS_NOTE));
    }
    let asked: CheckInputs = serde_json::from_value(json!({
        "session_id": app.session.id(), "request": "1", "can_change": true,
    }))
    .unwrap();
    let by_agent = asked.plan(&app.session, &app.state).await;
    // The first row is the GET that `post` made its request of.
    assert_eq!(
        by_agent.err().unwrap(),
        "This request has no value to check."
    );
    let asked = CheckInputs {
        request: "2".into(),
        ..asked
    };
    let plan = asked.plan(&app.session, &app.state).await.unwrap();
    let why = "POST can change data each time it is sent, so only the person checks its values.";
    assert_eq!(plan.refuses(true, &asked).unwrap(), why);
}

// It can be there, in another session: one was forgotten to be named.
#[tokio::test]
async fn a_request_of_another_session_is_not_called_gone() {
    let app = serve(|q, _| results(q)).await;
    let (session_id, request) = (app.session.id(), Uuid::new_v4().to_string());
    let inputs = CheckInputs {
        session_id,
        request: request.clone(),
        can_change: false,
        can_lock: false,
        preview: false,
    };
    let around = crate::access::around::TryAround {
        session_id,
        request,
        preview: false,
    };
    let refused = [
        inputs.plan(&app.session, &app.state).await.err(),
        around.plan(&app.session, &app.state).await.err(),
    ];
    let says = Some("This session has no such request.".to_string());
    assert_eq!(refused, [says.clone(), says]);
}

#[tokio::test]
async fn only_a_request_in_scope_with_a_value_goes_out() {
    let app = serve(|q, _| results(q)).await;
    let id = app.walk("/search?sid=1", &[]).await;
    let none = "400 This request has no value to check: sid is left out, as a wrong one can sign \
                out or lock an account.";
    assert_eq!(run(&app, id, json!({})).await.unwrap_err(), none);
    let id = app.walk("/login/7?password=a&lang=en", &[]).await;
    let none = "400 This request has no value to check: login/{number}, password, lang are left \
                out, as a wrong one can sign out or lock an account.";
    assert_eq!(run(&app, id, json!({})).await.unwrap_err(), none);
    let id = app.walk("/search", &[]).await;
    let none = "400 This request has no value to check.";
    assert_eq!(run(&app, id, json!({})).await.unwrap_err(), none);

    // The most values, and what is counted for them.
    let many: Vec<_> = (0..12).map(|at| format!("v{at}=x")).collect();
    let id = app.walk(&format!("/search?{}", many.join("&")), &[]).await;
    let counts = run(&app, id, json!({ "preview": true })).await.unwrap();
    let told = ["left_out", "usual", "planned"].map(|name| counts[name].as_u64().unwrap());
    assert_eq!(
        (told, counts["values"].as_array().unwrap().len()),
        ([2, 73, 186], 10)
    );

    let id = app.walk("/search?q=shoe", &[]).await;
    let scope = RuntimeSettingsUpdate {
        scope_patterns: Some(vec!["other.example.com".to_string()]),
        ..Default::default()
    };
    app.session.runtime.update(scope).await.unwrap();
    let why = run(&app, id, json!({})).await.unwrap_err();
    assert_eq!(why, format!("400 {} is outside Scope.", app.shop));
    assert!(app.sent().await.is_empty());
}

// A HAR file of a browser has such rows, and Sniper sends none over HTTP/3.
#[tokio::test]
async fn a_row_of_http_3_goes_out_over_what_the_server_speaks() {
    let app = serve(|q, _| results(q)).await;
    let id = app.walk("/search?q=shoe", &[]).await;
    let mut record = app.session.store.get(id).await.unwrap();
    record.id = Uuid::new_v4();
    record.http_version = Some("HTTP/3".to_string());
    let id = record.id;
    app.session.store.insert(record).await;
    let answer = run(&app, id, json!({})).await.unwrap();
    assert_eq!(answer["sent"], app.sent().await.len(), "{answer}");
    assert!(answer["sent"].as_u64().unwrap() > 0, "{answer}");
}

#[tokio::test]
async fn it_ends_where_the_server_has_enough() {
    let cases: [(Page, &str, usize); 3] = [
        (
            |q, at| match at < 12 {
                true => between_quotes(q, '\'').map_or_else(sql_error, |q| results(&q)),
                false => status(429, "Slow down"),
            },
            "Stopped after 1 of 2 values: the server answers 429. 1 value unclear: the check ended before it was sure.",
            13,
        ),
        (|_, _| status(503, "Down"), "Stopped: the server answers 503.", 1),
        (|_, _| status(500, "Oops"), "Stopped: the request as it is answers 500.", 1),
    ];
    for (page, expected, sent) in cases {
        let app = serve(page).await;
        let (told, reacted) = says(&app, "/search?q=shoe&w=shoe").await;
        assert_eq!((&*told, reacted.len()), (expected, 0));
        assert_eq!(app.sent().await.len(), sent);
        assert!(listed(&app).await.is_empty());
    }
}

/// A page whose third value alone stands in a query. The server has enough after `from`
/// requests, until `to`.
async fn has_enough(blocked: fn() -> Response, from: usize, to: usize) -> (Value, usize) {
    let asked = Arc::new(AtomicUsize::new(0));
    let app = App::with(axum::Router::new().fallback(move |uri: Uri| {
        let at = asked.fetch_add(1, Ordering::SeqCst);
        let query = uri.query().unwrap_or_default().as_bytes();
        let name = form_urlencoded::parse(query).find(|(name, _)| name == "name");
        let name = name
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        async move {
            match between_quotes(&name, '\'') {
                _ if (from..to).contains(&at) => blocked(),
                Some(name) => results(&name),
                None => sql_error(),
            }
        }
    }))
    .await;
    let id = app.walk("/list?cat=shoes&kind=ab&name=shoe", &[]).await;
    let planned = run(&app, id, json!({ "preview": true })).await.unwrap()["planned"].clone();
    let answer = run(&app, id, json!({})).await.unwrap();
    let sent = app.sent().await.len();
    assert_eq!(answer["sent"], sent, "{answer}");
    assert!(sent as u64 <= planned.as_u64().unwrap(), "{answer}");
    (answer, sent)
}

// It said "Nothing reacted" of a value whose every answer was that of the block.
#[tokio::test]
async fn a_server_that_has_enough_in_the_middle_leaves_what_came_since_unclear() {
    let blocks: [(fn() -> Response, &str); 3] = [
        (
            || status(403, "Your address was blocked"),
            "the request as it is answers 403 now",
        ),
        (
            || page("Are you a robot?".to_string()),
            "the request as it is gets another answer now",
        ),
        (|| leads("/login"), SIGNED_OUT),
    ];
    for (blocked, why) in blocks {
        // Without it the third value reacts.
        let (answer, all) = has_enough(blocked, 999, 999).await;
        assert_eq!(answer["says"], "1 of 3 values reacted.", "{answer}");
        for from in 2..all - TURNS {
            let (answer, sent) = has_enough(blocked, from, 999).await;
            let says = answer["says"].as_str().unwrap();
            let values = answer["values"].to_string();
            assert!(
                (says.to_string() + &values).contains(why),
                "from {from}: {answer}"
            );
            assert!(!says.contains("Nothing"), "from {from}: {answer}");
            // Three of the same, and the request as it is.
            assert!(sent <= from + 6, "from {from}: {answer}");
            let values = answer["values"].as_array().unwrap();
            for value in values.iter().filter(|it| it["came"] == "nothing") {
                assert_ne!(value["name"], "name", "from {from}: {answer}");
            }
        }
        // It has forgotten by the time that the check ends.
        let (answer, _) = has_enough(blocked, 14, 24).await;
        assert!(answer["says"].as_str().unwrap().contains(why), "{answer}");
    }
}

/// Which requests a limit lets through that lets some pass in between.
type Lets = fn(usize) -> bool;

// The value stands in a query, and the limit had answered in its place.
#[tokio::test]
async fn a_limit_that_blocks_now_and_then_is_no_filter() {
    const ON: usize = 8;
    let limits: [(&str, fn() -> Response); 3] = [
        ("403", || status(403, "Too many requests")),
        ("a page", || page("Too many requests".to_string())),
        ("a page to sign in on", || leads("/login")),
    ];
    let ways: [(&str, Lets); 3] = [
        ("each second", |at| at % 2 == 0),
        ("each third", |at| at % 3 == 0),
        ("two of three", |at| at % 3 != 0),
    ];
    let mut wrong = Vec::new();
    for (what, blocked) in limits {
        for (way, lets) in ways {
            for from in ON..ON + 14 {
                let asked = Arc::new(AtomicUsize::new(0));
                let app = App::with(axum::Router::new().fallback(move |uri: Uri| {
                    let at = asked.fetch_add(1, Ordering::SeqCst);
                    let query = uri.query().unwrap_or_default().as_bytes();
                    let name = form_urlencoded::parse(query).find(|(name, _)| name == "name");
                    let name = name.map(|(_, value)| value.into_owned());
                    async move {
                        match between_quotes(&name.unwrap_or_default(), '\'') {
                            _ if at >= from && !lets(at - from) => blocked(),
                            Some(name) => results(&name),
                            None => sql_error(),
                        }
                    }
                }))
                .await;
                let id = app.walk("/list?cat=shoes&name=shoe", &[]).await;
                let answer = run(&app, id, json!({})).await.unwrap();
                let values = answer["values"].as_array().unwrap().iter();
                let mut name = values.filter(|it| it["name"] == "name");
                if name.any(|it| it["came"] == "nothing") {
                    wrong.push(format!("{what}, {way}, from {from}: {}", answer["says"]));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}: {}", wrong.len(), wrong.join("\n"));
}

thread_local! {
    /// Whether a check lets a second pass, as it does outside of tests.
    pub(super) static WAITS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// The first two requests came within one second, and the next ones did not: so nothing
// that a sign did was ever the same twice.
#[tokio::test]
async fn a_page_that_shows_its_time_in_seconds_is_checked_too() {
    WAITS.set(true);
    let pages: [(&str, fn(Option<String>, u64) -> Response); 5] = [
        ("JSON", |name, now| {
            let names = name.map_or(json!({ "error": "syntax" }), |it| json!({ "names": [it] }));
            Json(json!({ "found": names, "server_time": now })).into_response()
        }),
        ("JSON with an error of its own", |name, now| {
            let status = match name {
                Some(_) => StatusCode::OK,
                None => StatusCode::INTERNAL_SERVER_ERROR,
            };
            let found = json!({ "ok": name.is_some(), "server_time": now });
            (status, Json(found)).into_response()
        }),
        ("a page with the seconds", |name, now| match name {
            Some(_) => page(format!("<h1>Shoes</h1><p>Red</p><i>{now}</i>")),
            None => page(format!("<h1>Syntax error</h1><i>{now}</i>")),
        }),
        ("a page with a clock", |name, now| {
            let (hours, minutes, seconds) = (now / 3600 % 24, now / 60 % 60, now % 60);
            let clock = format!("Server time {hours:02}:{minutes:02}:{seconds:02}");
            match name {
                Some(_) => page(format!("<h1>Shoes</h1><p>Red</p><i>{clock}</i>")),
                None => page(format!("<h1>Syntax error</h1><i>{clock}</i>")),
            }
        }),
        ("a token and the time", |name, now| {
            let token = random_name();
            Json(json!({ "ok": name.is_some(), "token": token, "at": now })).into_response()
        }),
    ];
    for (what, shows) in pages {
        // Each answer takes 100 ms more of its time than it does here.
        let (began, asked) = (std::time::Instant::now(), Arc::new(AtomicUsize::new(0)));
        let router = axum::Router::new().fallback(move |uri: Uri| {
            let at = asked.fetch_add(1, Ordering::SeqCst) as u64;
            let now = 1_767_000_000_000 + at * 100 + began.elapsed().as_millis() as u64;
            let query = uri.query().unwrap_or_default().as_bytes();
            let name = form_urlencoded::parse(query).next().unwrap().1;
            let answer = shows(between_quotes(&name, '\''), now / 1000);
            async move { answer }
        });
        let app = App::with(router).await;
        let (told, reacted) = says(&app, "/list?name=shoe").await;
        assert_eq!(reacted.len(), 1, "{what}: {told}");
        assert!(
            reacted[0].starts_with("name reacts to a quote"),
            "{reacted:?}"
        );
    }
}

// What a value did is sure once the page has kept still to the end.
#[tokio::test]
async fn a_stop_writes_nothing_that_is_not_sure() {
    // While the second value is checked, and in the last look at the page.
    for path in ["/search?q=shoe&w=shoe", "/search?q=shoe"] {
        let its = Stops::at(14, |_, uri, _| {
            let query = uri.query().unwrap().as_bytes();
            let (_, q) = form_urlencoded::parse(query).next().unwrap();
            between_quotes(&q, '\'').map_or_else(sql_error, |q| results(&q))
        })
        .await;
        let id = its.app.walk(path, &[]).await;
        let answer = run_as(&its.app, &its.headers, id, json!({}));
        let answer = answer.await.unwrap();
        let why = "the check ended before it was sure";
        let says = format!("Stopped after 14 requests. 1 value unclear: {why}.");
        assert_eq!(answer["says"], says, "{path}: {answer}");
        let first = &answer["values"][0];
        assert_eq!((&first["name"], &first["says"]), (&json!("q"), &json!(why)));
        assert!(listed(&its.app).await.is_empty(), "{path}");
        its.went().await;
    }
}

// Its Stop would end the run of the other window, and its end would leave the
// other one with an id that nobody knows.
#[tokio::test]
async fn an_id_is_of_one_run_while_that_goes_on() {
    let its = Stops::at(99, |_, _, _| page("shoes".to_string())).await;
    let id = its.app.walk("/search?q=shoe", &[]).await;
    let begin = |headers: &HeaderMap| Going::begin(&its.app.state, headers).ok();
    let mut others = HeaderMap::new();
    others.insert(RUN_HEADER, Uuid::new_v4().to_string().parse().unwrap());
    let (first, other) = (begin(&its.headers).unwrap(), begin(&others).unwrap());
    let sent = its.app.sent().await.len();
    let again = run_as(&its.app, &its.headers, id, json!({})).await;
    assert_eq!(again.unwrap_err(), "409 This run is still going.");
    assert_eq!(its.app.sent().await.len(), sent);

    let run = its.headers[RUN_HEADER].to_str().unwrap().parse().unwrap();
    let state = State(Arc::clone(&its.app.state));
    let told = follow(state, Method::POST, Path(run)).await.unwrap().0;
    assert_eq!(told, json!({ "sent": 0, "waits": false }));
    assert_eq!((first.is_stopped(), other.is_stopped()), (true, false));
    drop(first);
    assert!(begin(&its.headers).is_some());
}

#[tokio::test]
async fn what_tidies_up_each_path_puts_the_id_in_no_other_one() {
    // Nginx tidies up all of it, and a server of files what is below its own.
    for is_below in [false, true] {
        let router = axum::Router::new().fallback(move |uri: Uri| async move {
            if is_below && !uri.path().starts_with("/items/") {
                return status(404, "nothing");
            }
            let mut parts = Vec::new();
            for part in percent_decode(uri.path()).split('/') {
                match part {
                    "" | "." => {}
                    ".." => drop(parts.pop()),
                    part => parts.push(part.to_string()),
                }
            }
            match parts.join("/").strip_prefix("items/") {
                Some("1002") => page("Order 1002".to_string()),
                _ => status(404, "nothing"),
            }
        });
        let app = App::with(router).await;
        let (told, reacted) = says(&app, "/items/1002").await;
        assert_eq!((&*told, reacted.len()), ("Nothing reacted.", 0));
    }
}

/// A server that answers whatever takes the longest way through a check: each
/// sign opens something and closes nothing, `../` leads back whatever stands in
/// front, and one of two templates is worked out once.
#[tokio::test]
async fn no_value_takes_more_than_was_counted() {
    for path in ["/items/1002", "/items?q=1002"] {
        let sums = Arc::new(AtomicUsize::new(0));
        let router = axum::Router::new().fallback(move |uri: Uri| {
            let asks = percent_decode(&uri.to_string());
            let is_first = asks.contains("#{") && sums.fetch_add(1, Ordering::SeqCst) == 0;
            let sign = asks.chars().filter(|it| "'\"\\".contains(*it)).count();
            async move {
                match () {
                    () if is_first => page(jinja(&asks.replace("#{", "{{").replace('}', "}}"))),
                    () if sign > 0 => status(500, &"no ".repeat(sign)),
                    () if asks.ends_with("/1002") || asks == path => page(String::new()),
                    () => status(404, "nothing"),
                }
            }
        });
        let app = App::with(router).await;
        let id = app.walk(path, &[]).await;
        let answer = run(&app, id, json!({})).await.unwrap();
        assert_eq!(answer["values"][0]["says"], DIFFER, "{answer}");
        let sent = answer["sent"].as_u64().unwrap() as usize;
        assert!(
            (18..=AS_IT_IS + MOST_FOR_A_VALUE).contains(&sent),
            "{answer}"
        );
    }
}
