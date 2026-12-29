use std::sync::Mutex;

use axum::http::{Method, Uri};
use serde_json::json;

use super::{
    super::{
        super::{
            other_site,
            tests::{App, Stops, ADA, BOB},
        },
        checked, CheckChange,
    },
    *,
};
use crate::{
    model::{MessageRecord, CHANGE_NOTE},
    runtime::RuntimeSettingsUpdate,
    upstream_proxy::ConnectElsewhere,
};

/// It is led to the server of the test.
const HOST: &str = "app.example.com";
const NONE: &str = "sid=3f9a8b7c6d5e4f3a2b1c; Path=/; Secure; HttpOnly; SameSite=None";
const LAX: &str = "sid=3f9a8b7c6d5e4f3a2b1c; Path=/; SameSite=Lax";
const FORM: &str = "application/x-www-form-urlencoded";
const TOKEN: &str = "9f8e7d6c5b4a";

/// Ada at the server.
#[derive(Clone, Debug)]
struct Me {
    name: &'static str,
    status: &'static str,
    balance: i64,
    views: usize,
    /// What a page shows once: a message, and what was typed into its form.
    flash: Option<(&'static str, Option<&'static str>)>,
    notices: Vec<Value>,
    /// The writes that came: how often counts more than what came of them.
    writes: Vec<(HeaderMap, String, String)>,
}

/// What a server gets, and what it has.
struct Asked<'a> {
    headers: &'a HeaderMap,
    /// With its query.
    path: &'a str,
    body: &'a str,
    me: &'a mut Me,
}

impl Asked<'_> {
    fn header(&self, name: &str) -> &str {
        let value = self.headers.get(name);
        value.map_or("", |it| it.to_str().unwrap())
    }

    fn is_in(&self) -> bool {
        self.header("cookie").contains(ADA)
    }

    /// Does it for whoever has the cookie, if `is_right`.
    fn does(&mut self, is_right: bool) -> Response {
        match is_right && self.is_in() {
            true => {
                self.me.name = "eve";
                (StatusCode::OK, r#"{"ok":true}"#).into_response()
            }
            false if !self.is_in() => StatusCode::UNAUTHORIZED.into_response(),
            false => StatusCode::FORBIDDEN.into_response(),
        }
    }

    fn shows(&mut self) -> Response {
        self.me.views += 1;
        if !self.is_in() {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        Json(json!({
            "id": 7,
            "name": self.me.name,
            "status": self.me.status,
            "balance": self.me.balance,
            "views": self.me.views,
            "notices": self.me.notices,
        }))
        .into_response()
    }

    /// The same as a page, with a form.
    fn shows_a_page(&mut self) -> Response {
        let (flash, typed) = self.me.flash.take().unwrap_or_default();
        let name = typed.unwrap_or(self.me.name);
        let notices = self.me.notices.iter();
        let notices = notices.map(|it| format!("<li>{}</li>\n", it.as_str().unwrap()));
        let body = format!(
            "<!doctype html>\n<h1>Profile</h1>\n<p class=\"alert\">{flash}</p>\n<form method=\"post\">\n\
            <input name=\"name\" value=\"{name}\">\n<p>Status: {}</p>\n</form>\n<ul>\n{}</ul>",
            self.me.status,
            notices.collect::<String>(),
        );
        ([("content-type", "text/html; charset=utf-8")], body).into_response()
    }

    /// Leads back to the page, with a message.
    fn back(&mut self, flash: &'static str, typed: Option<&'static str>) -> Response {
        self.me.flash = Some((flash, typed));
        (StatusCode::FOUND, [("location", "/me")]).into_response()
    }
}

type Shop = fn(&mut Asked) -> Response;

struct Site {
    app: App,
    me: Arc<Mutex<Me>>,
}

impl Site {
    async fn with(writes: Shop, looks: Shop) -> Self {
        let me = Arc::new(Mutex::new(Me {
            name: "ada",
            status: "open",
            balance: 100,
            views: 0,
            flash: None,
            notices: Vec::new(),
            writes: Vec::new(),
        }));
        let its = Arc::clone(&me);
        let router = axum::Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: String| async move {
                let path = uri.path_and_query().unwrap().as_str();
                let shop = match method == Method::GET {
                    true => looks,
                    false => {
                        let write = (headers.clone(), path.to_string(), body.clone());
                        its.lock().unwrap().writes.push(write);
                        writes
                    }
                };
                let answer = shop(&mut Asked {
                    headers: &headers,
                    path,
                    body: &body,
                    me: &mut its.lock().unwrap(),
                });
                if answer.status() == StatusCode::GATEWAY_TIMEOUT {
                    std::future::pending::<()>().await;
                }
                answer
            },
        );
        let app = App::with(router).await;
        let entry = ConnectElsewhere {
            host: HOST.to_string(),
            server: app.shop.to_string(),
        };
        let update = RuntimeSettingsUpdate {
            connect_elsewhere: Some(vec![entry]),
            ..Default::default()
        };
        app.session.runtime.update(update).await.unwrap();
        Self { app, me }
    }

    /// Puts an exchange of the browser in History.
    async fn captured(&self, path: &str, sent: &[(&str, &str)], got: &[(&str, &str)], body: &str) {
        let of = |pairs: &[(&str, &str)], body: &str| {
            let pair = |(name, value): &(&str, &str)| {
                let name: axum::http::HeaderName = name.parse().unwrap();
                (name, value.parse().unwrap())
            };
            let headers: HeaderMap = pairs.iter().map(pair).collect();
            MessageRecord::from_headers_and_body(&headers, body.as_bytes(), body.len())
        };
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            "GET".to_string(),
            "http".to_string(),
            HOST.to_string(),
            path.to_string(),
            Some(200),
            1,
            of(sent, ""),
            Some(of(got, body)),
            Vec::new(),
            None,
            None,
        );
        self.app.session.store.insert(record).await;
    }

    async fn asked(&self, write: &Write, preview: bool) -> Result<Value, String> {
        let headers = write.headers.iter();
        let headers = headers.map(|(name, value)| json!({ "name": name, "value": value }));
        let asked = json!({
            "session_id": self.app.session.id(),
            "request": {
                "scheme": "http",
                "host": HOST,
                "method": write.method,
                "path": write.path,
                "headers": headers.collect::<Vec<_>>(),
                "body": write.body,
                "body_encoding": "utf8",
                "preview_truncated": false,
            },
            "another_site": true,
            "preview": preview,
        });
        let asked: CheckChange = serde_json::from_value(asked).unwrap();
        let state = Arc::clone(&self.app.state);
        match checked(state, &None, &HeaderMap::new(), asked).await {
            Ok(answer) => Ok(answer),
            Err(response) => {
                let body = axum::body::to_bytes(response.into_body(), 4096).await;
                Err(String::from_utf8_lossy(&body.unwrap()).into_owned())
            }
        }
    }

    fn writes(&self) -> Vec<(HeaderMap, String, String)> {
        self.me.lock().unwrap().writes.clone()
    }

    async fn findings(&self) -> Vec<ScannerFinding> {
        let all = self.app.session.scanner.snapshot(None).await;
        let ours = |it: &ScannerFinding| it.category == OTHER_SITE;
        all.into_iter().filter(ours).collect()
    }
}

struct Write {
    method: &'static str,
    path: &'static str,
    headers: Vec<(&'static str, &'static str)>,
    body: &'static str,
}

/// A form of ada's, as her browser sends it from the page of the site.
fn form(body: &'static str) -> Write {
    Write {
        method: "POST",
        path: "/me",
        headers: vec![
            ("cookie", ADA),
            ("content-type", FORM),
            ("origin", "http://app.example.com"),
            ("referer", "http://app.example.com/profile"),
            ("sec-fetch-site", "same-origin"),
        ],
        body,
    }
}

fn typed(kind: &'static str, body: &'static str) -> Write {
    let mut write = form(body);
    write.headers[1].1 = kind;
    write
}

fn also(mut write: Write, name: &'static str, value: &'static str) -> Write {
    write.headers.push((name, value));
    write
}

fn to(mut write: Write, path: &'static str) -> Write {
    write.path = path;
    write
}

const NAME: &str = "name=eve";
const WITH_TOKEN: &str = "name=eve&_token=9f8e7d6c5b4a";

#[tokio::test(flavor = "multi_thread")]
async fn a_write_that_any_site_can_send() {
    let shows: Shop = |it| it.shows();
    let does: Shop = |it| it.does(true);
    let took_name = r#"name: "ada" → "eve""#;
    let not_known = "HTTP has no Set-Cookie of sid, so whether a browser sends it from another site is not known.";
    let table: Vec<(&str, Shop, Write, Option<&str>, &str, &str, &str)> = vec![
        ("no check", does, form(NAME), Some(NONE), "high", "", took_name),
        ("HTTP does not know the cookie", does, form(NAME), None, "medium", not_known, took_name),
        (
            "the cookie has no SameSite",
            |it| {
                let is_form = it.header("origin") == "null"
                    && it.header("sec-fetch-mode") == "navigate"
                    && it.header("sec-fetch-dest") == "document";
                it.does(is_form)
            },
            form(NAME),
            Some("sid=3f9a8b7c6d5e4f3a2b1c; Path=/"),
            "medium",
            "The cookie sid has no SameSite: Chrome sends it from another site only with a form, for two minutes after it was set.",
            took_name,
        ),
        (
            "a token that is looked at where it is",
            |it| {
                let is_right = !it.body.contains("_token") || it.body.contains(TOKEN);
                let its = it.header("x-csrf-token").to_string();
                it.does(is_right && (its.is_empty() || its == TOKEN))
            },
            also(form("name=eve&_token=9f8e7d6c5b4b&_token=9f8e7d6c5b4b"), "x-csrf-token", "9f8e7d6c5b4b"),
            Some(NONE),
            "high",
            "It went without x-csrf-token, _token.",
            took_name,
        ),
        (
            "a Referer that is looked at where it is",
            |it| {
                let from = it.header("referer").to_string();
                it.does(from.is_empty() || from.starts_with("http://app.example.com/"))
            },
            form(NAME),
            Some(NONE),
            "high",
            "",
            took_name,
        ),
        (
            "an Origin that begins with the site's",
            |it| {
                let from = it.header("origin").to_string();
                it.does(from.starts_with("http://app.example.com"))
            },
            form(NAME),
            Some(NONE),
            "high",
            "",
            took_name,
        ),
        (
            "JSON that is taken as text",
            |it| {
                let is_right = it.header("content-type") == "text/plain"
                    && it.body == "{\"name\": \"eve\" }";
                it.does(is_right)
            },
            typed("application/json; charset=utf-8", "{\"name\": \"eve\" }"),
            Some(NONE),
            "high",
            "It went as text/plain.",
            took_name,
        ),
        (
            "a token in the JSON, and one in the address",
            |it| {
                let is_right = it.body == r#"{"user":{"name":"eve"},"n":12345678901234567890}"#;
                it.does(is_right && it.path == "/me?of=7")
            },
            to(
                typed(
                    "application/json",
                    r#"{"user":{"name":"eve","csrfToken":"x"},"n":12345678901234567890}"#,
                ),
                "/me?_csrf=9f8e7d6c5b4a&of=7",
            ),
            Some(NONE),
            "high",
            "It went as text/plain, without _csrf, csrfToken.",
            took_name,
        ),
        (
            "a mutation of GraphQL",
            does,
            typed(
                "application/json",
                r#"{"query":"mutation { rename(to: \"eve\") { id } }"}"#,
            ),
            Some(NONE),
            "high",
            "It went as text/plain.",
            took_name,
        ),
        (
            "a form with parts",
            |it| {
                let is_right = it.header("content-type").ends_with("boundary=x1");
                let has = it.body == "--x1\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\neve\r\n--x1--\r\n";
                it.does(is_right && has)
            },
            typed(
                "multipart/form-data; boundary=x1",
                "--x1\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\neve\r\n--x1\r\nContent-Disposition: form-data; name=\"csrf\"\r\n\r\nabc\r\n--x1--\r\n",
            ),
            Some(NONE),
            "high",
            "It went without csrf.",
            took_name,
        ),
        // The cookie is enough, and the header is one that nobody asks for.
        (
            "a header that signs in beside the cookie",
            |it| {
                let alone = it.header("authorization").is_empty();
                it.does(alone)
            },
            also(form(NAME), "authorization", "Bearer 3f9a8b7c6d5e4f3a2b1c"),
            Some(NONE),
            "high",
            "It went without authorization.",
            took_name,
        ),
        // A browser that asked for a password sends it by itself.
        (
            "a password of HTTP beside the cookie",
            |it| {
                let is_form = it.header("origin") == "null"
                    && it.header("sec-fetch-mode") == "navigate"
                    && it.header("sec-fetch-dest") == "document";
                match it.header("authorization") {
                    "Basic YWRhOmxvdmVsYWNl" => it.does(is_form),
                    _ => StatusCode::UNAUTHORIZED.into_response(),
                }
            },
            also(form(NAME), "authorization", "Basic YWRhOmxvdmVsYWNl"),
            Some(NONE),
            "high",
            "A browser sends Basic by itself where the person is signed in there, from another site only with a form.",
            took_name,
        ),
        (
            "it fails and does it",
            |it| {
                it.does(true);
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            },
            form(NAME),
            Some(NONE),
            "high",
            "",
            took_name,
        ),
        // Hyper closes the connection, and no answer comes.
        (
            "it hangs up and does it",
            |it| {
                it.does(true);
                StatusCode::SWITCHING_PROTOCOLS.into_response()
            },
            form(NAME),
            Some(NONE),
            "high",
            "",
            took_name,
        ),
        (
            "it does it and never answers",
            |it| {
                it.does(true);
                StatusCode::GATEWAY_TIMEOUT.into_response()
            },
            form(NAME),
            Some(NONE),
            "high",
            "",
            took_name,
        ),
        (
            "nothing but the address says what it does",
            |it| {
                it.me.status = "cancelled";
                StatusCode::OK.into_response()
            },
            to(form(""), "/me/cancel"),
            Some(NONE),
            "high",
            "",
            r#"status: "open" → "cancelled""#,
        ),
        (
            "money goes, by the amount that was sent",
            |it| {
                it.me.balance -= 60;
                StatusCode::OK.into_response()
            },
            form("to=8&amount=60"),
            Some(NONE),
            "high",
            "",
            "balance: 100 → 40",
        ),
    ];
    let mut wrong = Vec::new();
    for (name, writes, write, set, severity, went, change) in table {
        let site = Site::with(writes, shows).await;
        site.captured("/me", &[("cookie", ADA)], &[], "").await;
        if let Some(set) = set {
            site.captured("/login", &[], &[("set-cookie", set)], "")
                .await;
        }
        let shown = site.asked(&write, true).await.unwrap();
        assert_eq!(shown["another_site"], true, "{name}");
        assert_eq!(site.writes().len(), 0, "{name}: a preview sends nothing");
        let answer = site.asked(&write, false).await.unwrap();
        let findings = site.findings().await;
        let is_right = answer["verdict"] == "changed"
            && answer["severity"] == severity
            && answer["went"].as_str().unwrap_or_default() == went
            && findings.len() == 1
            && answer["finding"] == json!(findings[0].id)
            && findings[0].detail.contains(change)
            && findings[0].detail.ends_with(went)
            && findings[0].check.is_none();
        if !is_right || site.writes().len() != 1 {
            wrong.push(format!("{name}: {answer} {findings:?}"));
            continue;
        }
        let rows = site.app.sent().await;
        let write = rows.iter().find(|(row, _)| row.method == "POST").unwrap();
        assert!(write.0.notes.iter().any(|it| it == CHANGE_NOTE), "{name}");
        assert_eq!(findings[0].record_id, write.0.id, "{name}");
        assert_eq!(findings[0].title, "Any site can make this change");
        // A second time there is nothing left to change.
        let _ = site.asked(&form(NAME), false).await;
        assert_eq!(site.findings().await.len(), 1, "{name}");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Each of these must not be a finding, and its write goes out once too.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_that_no_other_site_can_send() {
    let shows: Shop = |it| it.shows();
    let does: Shop = |it| it.does(true);
    let without = "It went without _token.";
    let twice = "sid=3f9a8b7c6d5e4f3a2b1c; guard=9f8e7d6c-5b4a-4f3a-8b1c-0d9e8f7a6b5c";
    let table: Vec<(&str, Shop, Shop, Write, &str, &str, &str)> = vec![
        (
            "a token that is asked for",
            |it| {
                let has = it.body.contains(TOKEN);
                it.does(has)
            },
            shows,
            form(WITH_TOKEN),
            "refused",
            "",
            without,
        ),
        (
            "a token that is asked for with another status",
            |it| match it.body.contains(TOKEN) {
                true => it.does(true),
                false => StatusCode::BAD_REQUEST.into_response(),
            },
            shows,
            form(WITH_TOKEN),
            "unclear",
            "The write answers 400",
            without,
        ),
        (
            "the Origin is looked at",
            |it| {
                let is_own = it.header("origin") == "http://app.example.com";
                it.does(is_own)
            },
            shows,
            form(NAME),
            "refused",
            "",
            "",
        ),
        (
            "the browser says where it comes from",
            |it| {
                let is_own = it.header("sec-fetch-site") != "cross-site";
                it.does(is_own)
            },
            shows,
            form(NAME),
            "refused",
            "",
            "",
        ),
        // The cookie has it too, and that of a cart is what the write is about.
        (
            "a cookie that is sent twice",
            |it| {
                let is_right = it.body.contains("page_key=9f8e7d6c-5b4a-4f3a-8b1c-0d9e8f7a6b5c");
                it.does(is_right)
            },
            shows,
            {
                let mut write = form("name=eve&page_key=9f8e7d6c-5b4a-4f3a-8b1c-0d9e8f7a6b5c");
                write.headers[0].1 = twice;
                write
            },
            "unclear",
            "It took effect. Another site can do the same if it can know or choose page_key",
            "HTTP has no Set-Cookie of guard, so whether a browser sends it from another site is not known.",
        ),
        // The page before it has it in a hidden field.
        (
            "a value that the page gives",
            |it| {
                let is_right = it.body.contains("page_key=4f3a8b1c0d9e8f7a");
                it.does(is_right)
            },
            shows,
            form("name=eve&page_key=4f3a8b1c0d9e8f7a"),
            "unclear",
            "It took effect. Another site can do the same if it can know or choose page_key",
            "",
        ),
        (
            "the password is asked for",
            |it| {
                let is_right = it.body.contains("current_password=hunter2") && it.body.contains("mfa_code=123456");
                it.does(is_right)
            },
            shows,
            form("name=eve&current_password=hunter2&mfa_code=123456"),
            "unclear",
            "It took effect. Another site can do the same if it can know or choose current_password, mfa_code",
            "",
        ),
        (
            "it says yes and does nothing",
            |_| (StatusCode::OK, r#"{"ok":true}"#).into_response(),
            shows,
            form(NAME),
            "unchanged",
            "",
            "",
        ),
        // Between the second look and the last one, and the write is refused.
        (
            "somebody else changes something",
            |it| {
                it.me.status = "shipped";
                it.me.balance -= 5;
                StatusCode::FORBIDDEN.into_response()
            },
            shows,
            form(NAME),
            "unclear",
            "What changed has nothing of what was sent",
            "",
        ),
        (
            "somebody else changes the same thing",
            |it| {
                it.me.name = "bob";
                StatusCode::OK.into_response()
            },
            shows,
            form(NAME),
            "unclear",
            "What changed has nothing of what was sent",
            "",
        ),
        (
            "the header is what signs in",
            |it| match it.header("authorization").is_empty() {
                true => StatusCode::UNAUTHORIZED.into_response(),
                false => it.does(true),
            },
            shows,
            also(form(NAME), "authorization", "Bearer 3f9a8b7c6d5e4f3a2b1c"),
            "refused",
            "",
            "It went without authorization.",
        ),
        // Each request needs an answer of its own to the server's nonce.
        (
            "the header is good for one request",
            |_| StatusCode::UNAUTHORIZED.into_response(),
            shows,
            also(form(NAME), "authorization", r#"Digest username="ada", nonce="9f8e7d6c5b4a", nc=00000001"#),
            "unclear",
            "The write looks signed out: its sign-in may have ended",
            "A browser sends Digest by itself where the person is signed in there, from another site only with a form.",
        ),
        (
            "the page comes out of a cache",
            does,
            |it| {
                it.me.name = "ada";
                let mut page = it.shows();
                page.headers_mut().insert("age", "31".parse().unwrap());
                page
            },
            form(NAME),
            "unclear",
            "The look came from a cache",
            "",
        ),
        (
            "only JSON is taken",
            |it| match it.header("content-type").starts_with("application/json") {
                true => it.does(true),
                false => StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response(),
            },
            shows,
            typed("application/json", r#"{"name":"eve"}"#),
            "unclear",
            "The write answers 415",
            "It went as text/plain.",
        ),
        (
            "the value stands there already",
            |_| StatusCode::OK.into_response(),
            shows,
            form("name=ada"),
            "unclear",
            "Every value sent stood there before. Type another value.",
            "",
        ),
        (
            "a form with parts has the value that stands there",
            |_| StatusCode::OK.into_response(),
            shows,
            typed(
                "multipart/form-data; boundary=x1",
                "--x1\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nada\r\n--x1--\r\n",
            ),
            "unclear",
            "Every value sent stood there before. Type another value.",
            "",
        ),
        (
            "the session of the write has ended",
            does,
            shows,
            {
                let mut write = form(NAME);
                write.headers[0].1 = BOB;
                write
            },
            "unclear",
            "The write looks signed out: its sign-in may have ended",
            "HTTP has no Set-Cookie of sid, so whether a browser sends it from another site is not known.",
        ),
    ];
    let mut wrong = Vec::new();
    for (name, writes, looks, write, verdict, why, went) in table {
        let site = Site::with(writes, looks).await;
        let page = r#"<form><input type="hidden" name="page_key" value="4f3a8b1c0d9e8f7a">
            <input type="hidden" name="_token" value="9f8e7d6c5b4a"></form>"#;
        let kind = ("content-type", "text/html; charset=utf-8");
        site.captured("/profile", &[("cookie", ADA)], &[kind], page)
            .await;
        let set = match write.headers[0].1 == BOB {
            true => vec![],
            false => vec![("set-cookie", NONE)],
        };
        site.captured("/login", &[], &set, "").await;
        site.captured("/me", &[("cookie", ADA)], &[], "").await;
        let answer = site.asked(&write, false).await.unwrap();
        let is_right = answer["verdict"] == verdict
            && answer["why"].as_str().unwrap_or_default() == why
            && answer["went"].as_str().unwrap_or_default() == went
            && answer.get("finding").is_none()
            && site.findings().await.is_empty();
        if !is_right || site.writes().len() != 1 {
            wrong.push(format!("{name}: {answer}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A page shows what it refused, and a list says what was tried.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_shown_once_or_only_quoted_is_no_finding() {
    let page: Shop = |it| it.shows_a_page();
    let shows: Shop = |it| it.shows();
    let once = "The page showed it once";
    let quoted = "What changed only quotes what was sent";
    let not_its = "What changed has nothing of what was sent";
    let table: Vec<(&str, Shop, Shop, Write, &str, &str)> = vec![
        (
            "it is gone, and nobody knows whether the site can send it",
            |it| {
                it.me.status = "gone";
                StatusCode::OK.into_response()
            },
            |it| match it.me.status {
                "gone" => StatusCode::NOT_FOUND.into_response(),
                _ => it.shows(),
            },
            form("page_key=4f3a8b1c0d9e8f7a"),
            "unclear",
            "It took effect. Another site can do the same if it can know or choose page_key",
        ),
        // As Laravel does it with `back()->withInput()`, and Flask.
        (
            "what was typed comes back in the form",
            |it| it.back("The page has expired. Please try again.", Some("eve")),
            page,
            form(NAME),
            "unclear",
            once,
        ),
        (
            "the same, and nobody knows whether the site can send it",
            |it| it.back("The page has expired. Please try again.", Some("eve")),
            page,
            form("name=eve&page_key=4f3a8b1c0d9e8f7a"),
            "unclear",
            once,
        ),
        (
            "it says yes",
            |it| {
                it.me.flash = Some(("Not saved", Some("eve")));
                StatusCode::OK.into_response()
            },
            page,
            form(NAME),
            "unclear",
            once,
        ),
        (
            "the message has the last word of the path",
            |it| it.back("Email not changed: invalid form token.", None),
            page,
            to(form("address=eve%40example.org"), "/me/email"),
            "unclear",
            not_its,
        ),
        (
            "a message that stays has it",
            |it| {
                it.me.notices.push(json!("Cancel was refused"));
                StatusCode::FORBIDDEN.into_response()
            },
            page,
            to(form(""), "/me/cancel"),
            "unclear",
            not_its,
        ),
        (
            "a message in place of another one has it",
            |it| {
                it.me.status = "cancel refused";
                StatusCode::OK.into_response()
            },
            shows,
            to(form(""), "/me/cancel"),
            "unclear",
            not_its,
        ),
        (
            "a list says what was blocked",
            |it| {
                let tried = "Blocked: another site tried to change your name to eve";
                it.me.notices.push(tried.into());
                StatusCode::FORBIDDEN.into_response()
            },
            shows,
            form(NAME),
            "unclear",
            quoted,
        ),
        (
            "a list has the very value that was blocked",
            |it| {
                it.me
                    .notices
                    .push(json!({ "did": "blocked", "name": "eve" }));
                StatusCode::FORBIDDEN.into_response()
            },
            shows,
            form(NAME),
            "unclear",
            quoted,
        ),
        (
            "a list says it with a 200 that says no",
            |it| {
                let tried = "Blocked: another site tried to change your name to eve";
                it.me.notices.push(tried.into());
                Json(json!({ "ok": false, "error": "cross-site request" })).into_response()
            },
            shows,
            form(NAME),
            "unclear",
            quoted,
        ),
        (
            "it leads back with an error, and a list says what was tried",
            |it| {
                let tried = "Blocked: another site tried to change your name to eve";
                it.me.notices.push(tried.into());
                it.back("The page has expired. Please try again.", None)
            },
            page,
            form(NAME),
            "unclear",
            quoted,
        ),
        (
            "the address says that it failed, and a list what was tried",
            |it| {
                let tried = "Blocked: another site tried to change your name to eve";
                it.me.notices.push(tried.into());
                (StatusCode::SEE_OTHER, [("location", "/me?error=expired")]).into_response()
            },
            page,
            form(NAME),
            "unclear",
            quoted,
        ),
        // The first look did not get the message, so nobody knows that it stays.
        (
            "the page comes out of a cache once",
            |it| {
                it.me.views = 0;
                it.me.flash = Some(("Not saved", Some("eve")));
                StatusCode::OK.into_response()
            },
            |it| {
                it.me.views += 1;
                if it.me.flash.is_none() || it.me.views > 1 {
                    return it.shows_a_page();
                }
                let flash = it.me.flash.take();
                let mut page = it.shows_a_page();
                it.me.flash = flash;
                page.headers_mut().insert("age", "1".parse().unwrap());
                page
            },
            form(NAME),
            "unclear",
            once,
        ),
    ];
    let all = table
        .into_iter()
        .map(|(name, writes, looks, write, verdict, why)| async move {
            let site = Site::with(writes, looks).await;
            let kind = [("content-type", "text/html; charset=utf-8")];
            let key = r#"<input type="hidden" name="page_key" value="4f3a8b1c0d9e8f7a">"#;
            site.captured("/form", &[], &kind, key).await;
            site.captured("/me", &[("cookie", ADA)], &[("set-cookie", NONE)], "")
                .await;
            let answer = site.asked(&write, false).await.unwrap();
            let is_right = answer["verdict"] == verdict
                && answer["why"] == why
                && !answer["changes"].as_array().unwrap().is_empty()
                && answer.get("finding").is_none()
                && site.findings().await.is_empty()
                && site.writes().len() == 1;
            (!is_right).then(|| format!("{name}: {answer}"))
        });
    let wrong = futures_util::future::join_all(all).await;
    let wrong: Vec<_> = wrong.into_iter().flatten().collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What is still there when the page is looked at again took effect, whatever
/// the write was answered.
#[tokio::test(flavor = "multi_thread")]
async fn what_stays_is_a_finding() {
    let page: Shop = |it| it.shows_a_page();
    let shows: Shop = |it| it.shows();
    let table: Vec<(&str, Shop, Shop, Write, &[&str])> = vec![
        (
            "it leads back with a message that all is well",
            |it| {
                it.me.name = "eve";
                it.back("Saved for eve", None)
            },
            page,
            form(NAME),
            &["ada", "eve"],
        ),
        (
            "it says 403 and does it",
            |it| {
                it.does(true);
                StatusCode::FORBIDDEN.into_response()
            },
            shows,
            form(NAME),
            &["\"ada\"", "\"eve\""],
        ),
        (
            "the thing is gone",
            |it| {
                it.me.status = "gone";
                StatusCode::OK.into_response()
            },
            |it| match it.me.status {
                "gone" => StatusCode::NOT_FOUND.into_response(),
                _ => it.shows(),
            },
            form("order=7"),
            &["200", "404"],
        ),
        (
            "one more in a list, and it leads back with a message",
            |it| {
                it.me
                    .notices
                    .push("<b>deploy key</b> <i>just now</i>".into());
                it.back("Key added", None)
            },
            page,
            form("title=deploy+key"),
            &["", "<li><b>deploy key</b> <i>just now</i></li>"],
        ),
        (
            "one more in a list that says more",
            |it| {
                it.me.notices.push(json!({ "text": "Ada: hello there" }));
                StatusCode::CREATED.into_response()
            },
            shows,
            form("comment=hello+there"),
            &["", r#"{"text":"Ada: hello there"}"#],
        ),
    ];
    let all = table
        .into_iter()
        .map(|(name, writes, looks, write, change)| async move {
            let site = Site::with(writes, looks).await;
            site.captured("/me", &[("cookie", ADA)], &[("set-cookie", NONE)], "")
                .await;
            let answer = site.asked(&write, false).await.unwrap();
            let changes = answer["changes"].as_array().unwrap().iter();
            let side = |it: &Value, side: &str| it[side].as_str().unwrap_or_default().to_string();
            let changes: Vec<_> = changes
                .flat_map(|it| [side(it, "old"), side(it, "new")])
                .collect();
            let is_right = answer["verdict"] == "changed"
                && answer["severity"] == "high"
                && changes == change
                && site.findings().await.len() == 1
                && site.writes().len() == 1;
            (!is_right).then(|| format!("{name}: {answer}"))
        });
    let wrong = futures_util::future::join_all(all).await;
    let wrong: Vec<_> = wrong.into_iter().flatten().collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What no page of another site can have a browser send does not go out.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_goes_out_that_a_browser_would_not_send() {
    let first = |what: &str| {
        format!("A browser asks the server first before a page of another site sends {what}, so nothing goes out.")
    };
    let held = |why: &str| {
        format!(
            "The cookie sid is SameSite={why}, so a browser does not send it from another site."
        )
    };
    let of = |method: &'static str| Write {
        method,
        ..form(NAME)
    };
    let mut by_header = also(form(NAME), "authorization", "Bearer 3f9a8b7c6d5e4f3a2b1c");
    by_header.headers.remove(0);
    let strict = "sid=3f9a8b7c6d5e4f3a2b1c; SameSite=Strict";
    let table = [
        (of("PUT"), NONE, first("a PUT")),
        (of("PATCH"), NONE, first("a PATCH")),
        (of("DELETE"), NONE, first("a DELETE")),
        (typed("application/xml", "<a/>"), NONE, first("application/xml")),
        (form(NAME), LAX, held("Lax")),
        (typed("application/json", "{}"), strict, held("Strict")),
        (
            by_header,
            NONE,
            "This request signs in by its authorization header, which a browser does not send by itself.".to_string(),
        ),
    ];
    for (write, set, why) in table {
        let site = Site::with(|it| it.does(true), |it| it.shows()).await;
        site.captured("/me", &[("cookie", ADA)], &[("set-cookie", set)], "")
            .await;
        for preview in [true, false] {
            assert_eq!(site.asked(&write, preview).await.unwrap_err(), why);
        }
        assert!(site.app.sent().await.is_empty(), "{why}");
    }
}

/// A cookie that is held stays behind, and the one beside it signs in alone.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_cookies_that_a_browser_sends_go_along() {
    let site = Site::with(|it| it.does(true), |it| it.shows()).await;
    for set in [
        "remember=5c4b3a29f8e7d6c5b4a3; Path=/; SameSite=Strict",
        "team=blue; SameSite=Lax",
    ] {
        site.captured("/login", &[], &[("set-cookie", set)], "")
            .await;
    }
    site.captured("/me", &[("cookie", ADA)], &[("set-cookie", NONE)], "")
        .await;
    // Who is asked before it goes out reads what it does without.
    let goes = |answer: Value| answer["goes"].as_str().map(String::from);
    let all = goes(site.asked(&form(NAME), true).await.unwrap());
    assert_eq!(all, None);
    let mut write = also(form("name=eve&_csrf=x"), "x-team", "blue");
    write.headers[0].1 =
        "remember=5c4b3a29f8e7d6c5b4a3; sid=3f9a8b7c6d5e4f3a2b1c; team=blue; lang=en";
    let before = goes(site.asked(&write, true).await.unwrap());
    let without = "It goes without x-team, _csrf, the cookie team, the cookie remember.";
    assert_eq!(before.as_deref(), Some(without));
    assert!(site.app.sent().await.is_empty());
    let answer = site.asked(&write, false).await.unwrap();
    let went = "It went without x-team, _csrf, the cookie team. The cookie remember is SameSite=Strict, so a browser does not send it from another site. HTTP has no Set-Cookie of lang";
    assert_eq!(answer["verdict"], "changed", "{answer}");
    assert_eq!(answer["severity"], "high", "{answer}");
    let says = answer["went"].as_str().unwrap();
    assert_eq!(says, went.split_once(" HTTP").unwrap().0);
    let writes = site.writes();
    let headers = &writes[0].0;
    assert_eq!(headers["cookie"], "sid=3f9a8b7c6d5e4f3a2b1c; lang=en");
    assert!(headers.get("referer").is_none());
    assert_eq!(headers["sec-fetch-site"], "cross-site");
    assert_eq!(headers["content-length"], "8");
}

/// A server can keep a shop for each value of what stays behind: the write went to
/// another one than the look shows.
#[tokio::test(flavor = "multi_thread")]
async fn a_look_with_what_the_write_goes_without_does_not_say_unchanged() {
    const TEAM: &str = "sid=3f9a8b7c6d5e4f3a2b1c; team=blue";
    let why = |it: &str| format!("The look has {it}, and the write went without it");
    let table = [
        (
            TEAM,
            ("x-team", "blue"),
            TEAM,
            ("x-team", "blue"),
            "unclear",
            why("x-team"),
        ),
        (
            TEAM,
            ("accept", "*/*"),
            TEAM,
            ("accept", "*/*"),
            "unclear",
            why("the cookie team"),
        ),
        (
            ADA,
            ("X-Team", "blue"),
            ADA,
            ("accept", "*/*"),
            "unchanged",
            String::new(),
        ),
        (
            ADA,
            ("x-csrf-token", "x"),
            ADA,
            ("x-csrf-token", "x"),
            "unchanged",
            String::new(),
        ),
    ];
    let all = table.map(
        |(cookie, header, looks_as, look, verdict, why)| async move {
            let site = Site::with(|_| StatusCode::OK.into_response(), |it| it.shows()).await;
            let set = [("set-cookie", "team=blue; SameSite=Lax")];
            site.captured("/login", &[], &set, "").await;
            let set = [("set-cookie", NONE)];
            site.captured("/me", &[("cookie", looks_as), look], &set, "")
                .await;
            let mut write = also(form(NAME), header.0, header.1);
            write.headers[0].1 = cookie;
            let answer = site.asked(&write, false).await.unwrap();
            assert_eq!(answer["verdict"], verdict, "{answer}");
            assert_eq!(answer["why"].as_str().unwrap_or_default(), why, "{answer}");
            assert_eq!(answer["sent"].as_array().unwrap().len(), 5, "{answer}");
        },
    );
    futures_util::future::join_all(all).await;
}

/// Each run makes up another origin, and the finding has said it.
#[tokio::test(flavor = "multi_thread")]
async fn an_origin_that_it_made_up_is_no_finding_of_its_own() {
    let writes: Shop = |it| {
        let origin = it.header("origin").parse().unwrap();
        it.does(true);
        let mut answer = it.shows();
        let headers = answer.headers_mut();
        headers.insert("access-control-allow-origin", origin);
        headers.insert("access-control-allow-credentials", "true".parse().unwrap());
        answer
    };
    let site = Site::with(writes, |it| it.shows()).await;
    site.captured("/me", &[("cookie", ADA)], &[("set-cookie", NONE)], "")
        .await;
    let answer = site.asked(&form(NAME), false).await.unwrap();
    assert_eq!(answer["verdict"], "changed", "{answer}");
    let session = &site.app.session;
    let config = session.scanner.get_config().await;
    let rows = site.app.sent().await;
    let (write, _) = rows.iter().find(|(row, _)| row.method == "POST").unwrap();
    let mut found = crate::scanner::scan_transaction(write, &config);
    let of_cors = |all: &[ScannerFinding]| all.iter().any(|it| it.category == "cors");
    assert!(of_cors(&found));
    other_site::without_its_own(session, &mut found).await;
    assert!(!of_cors(&found), "{found:?}");
}

/// A rule that signs the request in again, or puts the token back, sends what no
/// page of another site does.
#[tokio::test(flavor = "multi_thread")]
async fn a_replace_rule_leaves_a_doubt() {
    let site = Site::with(|it| it.does(true), |it| it.shows()).await;
    site.captured("/me", &[("cookie", ADA)], &[("set-cookie", NONE)], "")
        .await;
    let rule = json!([{
        "id": Uuid::new_v4(),
        "enabled": true,
        "description": "",
        "scope": "request",
        "target": "header_value",
        "search": r"http://app\.example\.com\.k\w+\.example\.net",
        "replace": "http://app.example.com",
        "regex": true,
        "case_sensitive": false,
    }]);
    let rules = serde_json::from_value(rule).unwrap();
    site.app.session.match_replace.replace_all(rules).await;
    let answer = site.asked(&form(NAME), false).await.unwrap();
    let why = "A Replace rule changed the request";
    assert_eq!(
        (&answer["verdict"], &answer["why"]),
        (&json!("unclear"), &json!(why))
    );
    assert!(site.findings().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_forgery_goes_out_no_second_time() {
    let its = Stops::at(3, |method, _, _| match *method {
        Method::GET => Json(json!({ "id": 7, "name": "ada" })).into_response(),
        _ => Json(json!({ "ok": true })).into_response(),
    })
    .await;
    its.app.walk("/me", &[("cookie", ADA)]).await;
    let asked = json!({
        "session_id": its.app.session.id(),
        "request": {
            "scheme": "http", "host": its.app.shop.to_string(), "method": "POST", "path": "/me",
            "headers": [{ "name": "cookie", "value": ADA }, { "name": "content-type", "value": FORM }],
            "body": NAME, "body_encoding": "utf8", "preview_truncated": false,
        },
        "another_site": true,
    });
    let asked = serde_json::from_value(asked).unwrap();
    let state = Arc::clone(&its.app.state);
    let answer = checked(state, &None, &its.headers, asked).await.unwrap();
    assert_eq!(answer["why"], "Stopped after 3 requests");
    its.went().await;
}

/// A server that takes a field that is not there for all, as Prisma does with
/// `id: undefined`, deleted every note for one. So only what HTTP has under a
/// name against forgery stays behind.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_goes_out_with_what_it_is_about() {
    let json = "application/json";
    let share = "token=7d1f0a9c3b5e2864";
    let row = r#"<form action="/shares/delete"><input type="hidden" name="token" value="7d1f0a9c3b5e2864"></form>"#;
    let given = r#"<input type="hidden" name="_token" value="9f8e7d6c5b4a">"#;
    let given_twice = r#"<input name='profile[_token]' type=hidden value='9f8e7d6c5b4a'>"#;
    let meta = r#"<meta name="csrf-token" content="7d1f0a9c3b5e2864">"#;
    let about = r#"<input type="hidden" name="_csrf" data-value="7d1f0a9c3b5e2864" value="1">"#;
    let member = r#"<input type="hidden" name="member" value="cm5a1b2c30001qz8xk3f7d9e2">
        <input type="hidden" name="member" value="4f3a8b1c-0d9e-4f7a-8b1c-0d9e8f7a6b5c">"#;
    // What the page has, what the request has beside its cookie, and the body
    // with what goes out of it.
    let table: Vec<(&str, Option<(&str, &str)>, &str, &str, &str)> = vec![
        ("", None, FORM, "note=cm5a1b2c30001qz8xk3f7d9e2", ""),
        (
            given,
            None,
            FORM,
            "note=cm5a1b2c30001qz8xk3f7d9e2&_token=9f8e7d6c5b4a",
            "&_token=9f8e7d6c5b4a",
        ),
        (
            "",
            None,
            json,
            r#"{"notes":["507f1f77bcf86cd799439011"],"state":"deleted"}"#,
            "",
        ),
        (
            member,
            None,
            FORM,
            "member=4f3a8b1c-0d9e-4f7a-8b1c-0d9e8f7a6b5c",
            "",
        ),
        (
            "",
            None,
            FORM,
            "target=https%3A%2F%2Fhooks.example.org%2Fa1B2c3D4e5F6g7H8i9J0k1",
            "",
        ),
        (
            "",
            None,
            FORM,
            "user%5Bpassword%5D=Evil12345&user%5Bpassword_confirmation%5D=Evil12345",
            "",
        ),
        // A token that is what the write is about: of a share, an invitation, an
        // app, the sign-in of another device, a cart.
        ("", None, FORM, share, ""),
        (row, None, FORM, share, ""),
        (about, None, FORM, share, ""),
        (
            given,
            None,
            json,
            r#"{"inviteToken":"7d1f0a9c3b5e2864"}"#,
            "",
        ),
        (given, None, FORM, "_token=7d1f0a9c3b5e2864", ""),
        (
            "",
            Some((
                "cookie",
                "sid=3f9a8b7c6d5e4f3a2b1c; cart_token=7d1f0a9c3b5e2864",
            )),
            FORM,
            "cart_token=7d1f0a9c3b5e2864",
            "",
        ),
        (
            "",
            Some((
                "cookie",
                "sid=3f9a8b7c6d5e4f3a2b1c; cart=4f3a8b1c-0d9e-4f7a-8b1c-0d9e8f7a6b5c",
            )),
            FORM,
            "cart=4f3a8b1c-0d9e-4f7a-8b1c-0d9e8f7a6b5c",
            "",
        ),
        ("", None, FORM, "session=3f9a8b7c6d5e4f3a2b1c", ""),
        (
            "",
            Some(("x-cart-token", "7d1f0a9c3b5e2864")),
            FORM,
            share,
            "",
        ),
        // The same beside one that is against forgery, or as one.
        (
            given,
            None,
            FORM,
            "_token=9f8e7d6c5b4a&token=7d1f0a9c3b5e2864",
            "_token=9f8e7d6c5b4a&",
        ),
        (
            given_twice,
            None,
            FORM,
            "profile%5Bname%5D=eve&profile%5B_token%5D=9f8e7d6c5b4a",
            "&profile%5B_token%5D=9f8e7d6c5b4a",
        ),
        (
            meta,
            None,
            FORM,
            "name=eve&token=7d1f0a9c3b5e2864",
            "&token=7d1f0a9c3b5e2864",
        ),
        (
            "",
            Some(("x-csrf-token", "7d1f0a9c3b5e2864")),
            FORM,
            "name=eve&token=7d1f0a9c3b5e2864",
            "&token=7d1f0a9c3b5e2864",
        ),
        (
            "",
            Some((
                "cookie",
                "sid=3f9a8b7c6d5e4f3a2b1c; XSRF-TOKEN=7d1f0a9c%2F3b5e2864",
            )),
            FORM,
            "name=eve&token=7d1f0a9c/3b5e2864",
            "&token=7d1f0a9c/3b5e2864",
        ),
    ];
    let all = table
        .into_iter()
        .map(|(page, has, kind, body, out)| async move {
            let site = Site::with(|it| it.does(true), |it| it.shows()).await;
            let html = [("content-type", "text/html")];
            site.captured("/team", &[("cookie", ADA)], &html, page)
                .await;
            site.captured("/login", &[], &[("set-cookie", NONE)], "")
                .await;
            site.captured("/me", &[("cookie", ADA)], &[], "").await;
            let mut write = typed(kind, body);
            match has {
                Some(("cookie", cookie)) => write.headers[0].1 = cookie,
                Some((name, value)) => write = also(write, name, value),
                None => {}
            }
            let answer = site.asked(&write, false).await.unwrap();
            let writes = site.writes();
            assert_eq!(writes.len(), 1, "{body}: {answer}");
            let went = body.replace(out, "");
            (writes[0].2 != went).then(|| format!("{body}\n  went {}: {answer}", writes[0].2))
        });
    let wrong = futures_util::future::join_all(all).await;
    let wrong: Vec<_> = wrong.into_iter().flatten().collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn what_is_a_token_and_what_is_not() {
    #[derive(Debug, PartialEq)]
    enum Way {
        Out,
        Unsure,
        Stays,
    }
    use Way::*;
    let known = Known {
        against: ["9f8e7d6c5b4a"].map(String::from).into(),
        cookies: ["7a6b5c4d-1e2f-4a3b-8c9d-0e1f2a3b4c5d", "ada"]
            .map(String::from)
            .into(),
        hidden: ["4f3a8b1c0d9e8f7a"].map(String::from).into(),
    };
    let random = "aB3dE5fG7hJ9kL2mN4pQ6rS8";
    for (name, value, expected) in [
        ("csrf", "1", Out),
        ("csrf_id", "1", Out),
        ("__RequestVerificationToken", "x", Out),
        ("authenticity_token", "x", Out),
        ("_token", "9f8e7d6c5b4a", Out),
        ("profile[_token]", "9f8e7d6c5b4a", Out),
        // HTTP does not have it under such a name: it can be of a share.
        ("token", "7d1f0a9c3b5e", Unsure),
        ("profile[_token]", "7d1f0a9c3b5e", Unsure),
        ("inviteToken", "7d1f0a9c3b5e", Unsure),
        ("_wpnonce", "a1b2c3d4e5", Unsure),
        ("state", "7d1f0a9c3b5e", Unsure),
        // Words, and what the write is about.
        ("state", "cancelled", Stays),
        ("state", "in transit 2", Stays),
        ("token", "12", Stays),
        ("name", "eve", Stays),
        ("email", "eve2026@example.com", Stays),
        ("user_id", "7a6b5c4d1e2f4a3b8c9d0e1f", Stays),
        ("item", "0f8e7d6c-5b4a-4f3a-8b1c-0d9e8f7a6b5c", Stays),
        ("at", "2026-12-29T10:15:00Z", Stays),
        // Random, or given with the page or in a cookie.
        ("guard", random, Unsure),
        ("guard", "4f3a8b1c0d9e8f7a", Unsure),
        ("order_id", "4f3a8b1c0d9e8f7a", Stays),
        ("session_id", "7a6b5c4d-1e2f-4a3b-8c9d-0e1f2a3b4c5d", Unsure),
        ("name", "ada", Stays),
        // The names of things in a database, and a place that anybody can choose.
        ("order", "507f1f77bcf86cd799439011", Stays),
        ("note", "cm5a1b2c30001qz8xk3f7d9e2", Unsure),
        (
            "target",
            "https://hooks.example.org/a1B2c3D4e5F6g7H8i9J0k1",
            Unsure,
        ),
        // What only the person knows, and a new one that anybody can choose.
        ("password", "hunter2", Unsure),
        ("old_pwd", "hunter2", Unsure),
        ("new_password", "hunter2", Stays),
        ("passwordConfirm", "hunter2", Stays),
        ("otp", "123456", Unsure),
        ("smsCode", "1234", Unsure),
        ("enable_2fa", "false", Stays),
        ("zipcode", "12345", Stays),
    ] {
        let came = match known.is_token(name, value) {
            true => Out,
            false if known.is_unsure(name, value) => Unsure,
            false => Stays,
        };
        assert_eq!(came, expected, "{name}={value}");
    }
}
