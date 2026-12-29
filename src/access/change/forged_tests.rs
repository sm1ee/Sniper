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
    async fn with(
        writes: impl Fn(&mut Asked) -> Response + Clone + Send + Sync + 'static,
        looks: impl Fn(&mut Asked) -> Response + Clone + Send + Sync + 'static,
    ) -> Self {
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
                let is_look = method == Method::GET;
                if !is_look {
                    let write = (headers.clone(), path.to_string(), body.clone());
                    its.lock().unwrap().writes.push(write);
                }
                let answer = {
                    let mut asked = Asked {
                        headers: &headers,
                        body: &body,
                        me: &mut its.lock().unwrap(),
                    };
                    match is_look {
                        true => looks(&mut asked),
                        false => writes(&mut asked),
                    }
                };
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
                let its = it.header("x-csrf-token").to_string();
                it.does(its.is_empty() || its == TOKEN)
            },
            also(form(NAME), "x-csrf-token", "9f8e7d6c5b4b"),
            Some(NONE),
            "high",
            "It went without x-csrf-token.",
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
                it.does(is_right && it.body.contains("\r\n\r\nabc\r\n"))
            },
            typed(
                "multipart/form-data; boundary=x1",
                "--x1\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\neve\r\n--x1\r\nContent-Disposition: form-data; name=\"csrf\"\r\n\r\nabc\r\n--x1--\r\n",
            ),
            Some(NONE),
            "high",
            "",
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
    let can_do = "It took effect. Another site can do the same if it can know or choose";
    let take_out = "Take it out of the request to see whether the server asks for it";
    let token = &*format!("{can_do} _token. {take_out}");
    let key = &*format!("{can_do} page_key. {take_out}");
    let take_out = "Take them out of the request to see whether the server asks for them";
    let password = &*format!("{can_do} current_password, mfa_code. {take_out}");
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
            "unclear",
            token,
            "",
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
            key,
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
            key,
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
            password,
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
            "The write was refused, and yet the look changed",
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
            "refused",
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
    let refused = "The write was refused, and yet the look changed";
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
            "It took effect. Another site can do the same if it can know or choose page_key. Take it out of the request to see whether the server asks for it",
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
            refused,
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
            refused,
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
            refused,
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
            refused,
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
                let new = json!({ "by": "Ada", "text": "hello there" });
                it.me.notices.push(new);
                StatusCode::CREATED.into_response()
            },
            shows,
            form("comment=hello+there"),
            &["", r#"{"by":"Ada","text":"hello there"}"#],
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

/// A page of each shape: `was` before the write and `now` after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_finding_has_the_whole_value_that_was_sent() {
    const CHANGED: &str = "";
    const NOT_ITS: &str = "What changed has nothing of what was sent";
    const QUOTED: &str = "What changed only quotes what was sent";
    const REFUSED: &str = "The write was refused, and yet the look changed";
    const EMAIL: &str = "email=eve%40example.com";
    const ADA_IS: &str = r#"{"email":"ada@example.com"}"#;
    const SAID: &str = "text=hello+there+from+afar";
    const COMMENTS: &str = r#"{"comments":[{"id":1,"text":"first one"}]}"#;
    const ONE_MORE: &str =
        r#"{"comments":[{"id":1,"text":"first one"},{"id":2,"text":"hello there from afar"}]}"#;
    const LOG: &str = r#"{"email":"ada@example.com","log":["Signed in"]}"#;
    const LOGGED: &str = r#"{"email":"ada@example.com","log":["Signed in","Blocked a change of the email to eve@example.com (no token)"]}"#;
    let cancel = |body| to(form(body), "/me/7/cancel");
    let table = vec![
        // The old and the new value have a part in common.
        (302, "", form(EMAIL), "<input name=email value=\"ada@example.com\">", "<input name=email value=\"eve@example.com\">", CHANGED),
        (302, "", form(EMAIL), "<dt>Email</dt><dd>ada@example.com</dd>", "<dt>Email</dt><dd>eve@example.com</dd>", CHANGED),
        (302, "", form(EMAIL), "<p>You sign in with ada@example.com</p>", "<p>You sign in with eve@example.com</p>", CHANGED),
        (302, "", form("name=Eve+Lovelace"), "<title>Edit Ada Lovelace - Shop</title>", "<title>Edit Eve Lovelace - Shop</title>", CHANGED),
        (302, "", form("name=Eve+%26+Bob"), "<h1>Ada &amp; Bob</h1>", "<h1>Eve &amp; Bob</h1>", CHANGED),
        (302, "", form("bio=I+like+coffee"), "<textarea>I like tea</textarea>", "<textarea>I like coffee</textarea>", CHANGED),
        (302, "", form("user%5Bqty%5D=3"), "<input value='1' name='user[qty]'>", "<input value='3' name='user[qty]'>", CHANGED),
        (200, "", form(EMAIL), r#"{"email":null}"#, r#"{"email":"eve@example.com"}"#, CHANGED),
        (200, "", form("mail=off"), r#"{"mail":true}"#, r#"{"mail":false}"#, CHANGED),
        (200, "", form("mail=false"), r#"{"mail":true}"#, r#"{"mail":false}"#, CHANGED),
        // A list that is chosen from, and a text of all that was sent.
        (302, "", form("theme=dark"), "<select name=theme><option value=light selected>Light<option value=dark>Dark</select>", "<select name=theme><option value=light>Light<option value=dark selected>Dark</select>", CHANGED),
        (302, "", form("plan=pro"), "<input type=radio name=plan value=free checked><input type=radio name=plan value=pro>", "<input type=radio name=plan value=free><input type=radio name=plan value=pro checked>", CHANGED),
        (302, "", form("name=Eve&role=admin"), "<li>Ada - owner</li>", "<li>Ada - owner</li><li>Eve - admin</li>", CHANGED),
        (302, "", form("name=Eve&role=admin"), "<li>Ada - owner</li>", "<li>Ada - owner</li><li>Eve - admin?</li><li>Blocked</li>", QUOTED),
        // An answer that has the field for an error, and none in it.
        (200, r#"{"error":0,"data":{"id":2}}"#, form(SAID), COMMENTS, ONE_MORE, CHANGED),
        (200, r#"{"errors":{},"id":2}"#, form(SAID), COMMENTS, ONE_MORE, CHANGED),
        (200, r#"{"error":"","id":2}"#, form(SAID), COMMENTS, ONE_MORE, CHANGED),
        (
            200,
            "<p>Saved.</p><input type=password>",
            form(SAID),
            "<p>first one</p><input type=password>",
            "<p>first one</p><p>hello there from afar</p><input type=password>",
            CHANGED,
        ),
        // How a thing stands, by the path or the body.
        (200, "", cancel(""), r#"{"status":"OPEN"}"#, r#"{"status":"CANCELLED_BY_USER"}"#, CHANGED),
        (200, "", cancel(""), r#"{"status":"open"}"#, r#"{"status":"order cancelled"}"#, CHANGED),
        (302, "", cancel(""), "<p>Status: open</p>", "<p>Status: cancelled by you</p>", CHANGED),
        (302, "", cancel(""), "<i class=\"dot open\"></i> Open", "<i class=\"dot cancelled\"></i> Cancelled", CHANGED),
        (200, "", form("action=archive&id=7"), r#"{"status":"open"}"#, r#"{"status":"archived"}"#, CHANGED),
        (200, "", cancel(""), r#"{"status":"open"}"#, r#"{"status":"not cancelled"}"#, NOT_ITS),
        // The thing is no longer in its list.
        (302, "", form("item=beta"), "<li>alpha</li><li>beta</li>", "<li>alpha</li>", CHANGED),
        (200, "", to(form(""), "/me/7/delete"), r#"[{"id":7,"on":true},{"id":8,"on":true}]"#, r#"[{"id":8,"on":true}]"#, CHANGED),
        (302, "", to(form(""), "/me/1234/delete"), "<p>2 notes</p><li>Order #1234</li><li>Order #1235</li>", "<p>1 note</p><li>Order #1235</li>", CHANGED),
        (302, "", to(form(""), "/me/notes/delete"), "<p>2 notes</p><li>one</li><li>two</li>", "<p>1 note</p><li>one</li>", NOT_ITS),
        // It is refused, and a page keeps a log of it.
        (200, "<p>The CSRF token is invalid.</p>", form(EMAIL), LOG, LOGGED, QUOTED),
        (200, "-1", form(EMAIL), LOG, LOGGED, REFUSED),
        (200, r#"{"status":"error"}"#, form(EMAIL), LOG, LOGGED, REFUSED),
        (200, r#"{"code":403}"#, form(EMAIL), LOG, LOGGED, REFUSED),
        (200, r#"{"Success":false}"#, form(EMAIL), LOG, LOGGED, REFUSED),
        (200, r#"{"isSuccess":false}"#, form(EMAIL), LOG, LOGGED, REFUSED),
        (200, r#"{"result":"fail"}"#, form(EMAIL), LOG, LOGGED, REFUSED),
        (
            302,
            "",
            form(EMAIL),
            "<p>ada@example.com</p><table><td>login</td><td>ok</td></table>",
            "<p>ada@example.com</p><table><td>login</td><td>ok</td><td>email</td><td>eve@example.com</td><td>blocked</td></table>",
            QUOTED,
        ),
        (
            200,
            "",
            form(EMAIL),
            r#"{"tried":[]}"#,
            r#"{"tried":[{"email":"eve@example.com","ok":false}]}"#,
            QUOTED,
        ),
        // The newest of a log stands first, and it had a refusal before.
        (
            302,
            "",
            form(EMAIL),
            r#"{"log":[{"email":"bob@example.com","ok":false},{"email":"cy@example.com","ok":true}]}"#,
            r#"{"log":[{"email":"eve@example.com","ok":false},{"email":"bob@example.com","ok":false},{"email":"cy@example.com","ok":true}]}"#,
            QUOTED,
        ),
        (
            302,
            "",
            form(EMAIL),
            "<h2>Log</h2><div>email</div><div>bob@example.com</div><div>blocked</div>",
            "<h2>Log</h2><div>email</div><div>eve@example.com</div><div>blocked</div><div>email</div><div>bob@example.com</div><div>blocked</div>",
            QUOTED,
        ),
        (302, "", form(EMAIL), r#"{"blocked":null}"#, r#"{"blocked":{"email":"eve@example.com"}}"#, QUOTED),
        // A new address is not verified yet.
        (
            302,
            "",
            form(EMAIL),
            "<td>ada@example.com</td><td>Verified</td>",
            "<td>eve@example.com</td><td>Not verified</td>",
            CHANGED,
        ),
        (200, "", form("comment=All+done%2C+thank+you"), r#"{"job":"pending"}"#, r#"{"job":"done"}"#, NOT_ITS),
        // A form has what was typed, and the page still says the old one.
        (
            302,
            "",
            form(EMAIL),
            "<p>Now: ada@example.com</p><input name=email value=ada@example.com>",
            "<p>Now: ada@example.com</p><input name=email value=eve@example.com>",
            QUOTED,
        ),
        // Whatever takes the value after a refusal can be a record of it.
        (403, "", form(EMAIL), r#"{"email":"ada@example.com","blocked":null}"#, r#"{"email":"ada@example.com","blocked":{"email":"eve@example.com"}}"#, REFUSED),
        (403, "", form(EMAIL), ADA_IS, r#"{"email":"eve@example.com"}"#, REFUSED),
        (403, "", form("rating=5"), r#"{"used":10}"#, r#"{"used":15}"#, REFUSED),
        (403, "", to(form("x=1"), "/me/email"), r#"{"last":"login"}"#, r#"{"last":"email"}"#, REFUSED),
        // The refusal ends the session, and the page is nobody's then.
        (422, "", form(EMAIL), ADA_IS, "", REFUSED),
        (302, "", form(EMAIL), ADA_IS, "", CHANGED),
    ];
    let all = table
        .into_iter()
        .map(|(status, says, write, was, now, why)| async move {
            let page = |body: &'static str| match body {
                "" => StatusCode::NOT_FOUND.into_response(),
                _ if body.starts_with('<') => {
                    ([("content-type", "text/html")], body).into_response()
                }
                _ => ([("content-type", "application/json")], body).into_response(),
            };
            let status = StatusCode::from_u16(status).unwrap();
            let answers = move |_: &mut Asked| {
                let mut answer = (status, [("location", "/me")], says).into_response();
                if says.starts_with('<') {
                    answer
                        .headers_mut()
                        .insert("content-type", "text/html".parse().unwrap());
                }
                answer
            };
            let looks = move |it: &mut Asked| page(if it.me.writes.is_empty() { was } else { now });
            let site = Site::with(answers, looks).await;
            let above = write.path.rsplit_once('/').unwrap().0;
            let of = if above.is_empty() { write.path } else { above };
            let kind = if was.starts_with('<') {
                "text/html"
            } else {
                "application/json"
            };
            let got = [("set-cookie", NONE), ("content-type", kind)];
            site.captured(of, &[("cookie", ADA)], &got, was).await;
            let answer = site.asked(&write, false).await.unwrap();
            let verdict = if why.is_empty() { "changed" } else { "unclear" };
            let is_right = answer["verdict"] == verdict
                && answer["why"].as_str().unwrap_or_default() == why
                && site.findings().await.is_empty() != why.is_empty()
                && site.writes().len() == 1;
            (!is_right).then(|| {
                format!(
                    "{status} {says} {now}: not {why:?}: {} {}",
                    answer["verdict"], answer["why"]
                )
            })
        });
    let wrong = futures_util::future::join_all(all).await;
    let wrong: Vec<_> = wrong.into_iter().flatten().collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// An answer that says no is a refusal, whatever its status, where nothing changed.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_without_a_change_is_refused() {
    let table = [
        (400, "", "refused", "The write answers 400"),
        (422, "", "refused", "The write answers 422"),
        (200, r#"{"ok":false}"#, "refused", ""),
        (200, r#"{"status":"error"}"#, "refused", ""),
        (200, r#"{"status":"ok","error":0}"#, "unchanged", ""),
        // Neither is a word on who sends it.
        (429, "", "unclear", "The write answers 429"),
        (500, "", "unclear", "The write answers 500"),
    ];
    let all = table.map(|(status, says, verdict, why)| async move {
        let answers =
            move |_: &mut Asked| (StatusCode::from_u16(status).unwrap(), says).into_response();
        let site = Site::with(answers, |it| it.shows()).await;
        site.captured("/me", &[("cookie", ADA)], &[("set-cookie", NONE)], "")
            .await;
        let answer = site.asked(&form(NAME), false).await.unwrap();
        assert_eq!(answer["verdict"], verdict, "{status} {says}: {answer}");
        assert_eq!(answer["why"].as_str().unwrap_or_default(), why, "{answer}");
    });
    futures_util::future::join_all(all).await;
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
    // The person's own request pays once, and changes one field.
    let more = |what: &str| {
        format!("Another site cannot send {what}. The server can do more without that, so nothing goes out.")
    };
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
        (also(form(NAME), "Idempotency-Key", "7f3c9a"), NONE, more("Idempotency-Key")),
        (also(form(NAME), "If-Match", "\"7\""), NONE, more("If-Match")),
        (
            also(form(NAME), "If-Unmodified-Since", "Tue, 29 Dec 2026 10:00:00 GMT"),
            NONE,
            more("If-Unmodified-Since"),
        ),
        (
            also(also(form(NAME), "X-HTTP-Method-Override", "PATCH"), "x-idempotency-key", "7"),
            NONE,
            more("X-HTTP-Method-Override, x-idempotency-key"),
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
    let without = "It goes without x-team, the cookie team, the cookie remember.";
    assert_eq!(before.as_deref(), Some(without));
    assert!(site.app.sent().await.is_empty());
    let answer = site.asked(&write, false).await.unwrap();
    let went = "It went without x-team, the cookie team. The cookie remember is SameSite=Strict, so a browser does not send it from another site. HTTP has no Set-Cookie of lang";
    assert_eq!(answer["verdict"], "changed", "{answer}");
    assert_eq!(answer["severity"], "high", "{answer}");
    let says = answer["went"].as_str().unwrap();
    assert_eq!(says, went.split_once(" HTTP").unwrap().0);
    let writes = site.writes();
    let headers = &writes[0].0;
    assert_eq!(headers["cookie"], "sid=3f9a8b7c6d5e4f3a2b1c; lang=en");
    assert!(headers.get("referer").is_none());
    assert_eq!(headers["sec-fetch-site"], "cross-site");
    assert_eq!(headers["content-length"], "16");
}

/// A server can keep a shop for each team, or read no body of another type, and a
/// page shows nothing of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_without_what_the_app_adds_does_not_say_unchanged() {
    let json = typed("application/json", r#"{"name":"eve"}"#);
    let mut team = form(NAME);
    team.headers[0].1 = "sid=3f9a8b7c6d5e4f3a2b1c; team=blue";
    let table = [
        (form(NAME), "", ""),
        (
            also(form(NAME), "X-Team", "blue"),
            "It goes without X-Team.",
            "The server may need X-Team",
        ),
        (
            also(form(NAME), "x-csrf-token", "x"),
            "It goes without x-csrf-token.",
            "The server may need x-csrf-token",
        ),
        (
            team,
            "It goes without the cookie team.",
            "The server may need the cookie team",
        ),
        (
            json,
            "It goes as text/plain.",
            "The server may not have read the body",
        ),
        (
            also(
                also(
                    typed("application/json", r#"{"name":"eve"}"#),
                    "x-requested-with",
                    "XMLHttpRequest",
                ),
                "x-team",
                "blue",
            ),
            "It goes as text/plain, without x-requested-with, x-team.",
            "The server may need x-requested-with, x-team, or may not have read the body",
        ),
    ];
    let all = table.map(|(write, goes, why)| async move {
        let site = Site::with(|_| StatusCode::OK.into_response(), |it| it.shows()).await;
        let set = [("set-cookie", "team=blue; SameSite=Lax")];
        site.captured("/login", &[], &set, "").await;
        site.captured("/me", &[("cookie", ADA)], &[("set-cookie", NONE)], "")
            .await;
        let shown = site.asked(&write, true).await.unwrap();
        assert_eq!(shown["goes"].as_str().unwrap_or_default(), goes, "{shown}");
        let answer = site.asked(&write, false).await.unwrap();
        let verdict = if why.is_empty() {
            "unchanged"
        } else {
            "unclear"
        };
        assert_eq!(answer["verdict"], verdict, "{answer}");
        assert_eq!(answer["why"].as_str().unwrap_or_default(), why, "{answer}");
        let went = goes.replace("It goes", "It went");
        assert_eq!(answer["went"].as_str().unwrap_or_default(), went);
        assert_eq!(answer["sent"].as_array().unwrap().len(), 5, "{answer}");
    });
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
/// `id: undefined`, deleted every note for one, and one that saves a box that is not
/// ticked turned its own check off. So nothing stays behind, also not a token.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_goes_out_with_all_that_it_has() {
    let json = "application/json";
    let table = [
        (
            "/me?_csrf=9f8e7d6c5b4a&of=7",
            FORM,
            "note=cm5a1b2c30001qz8xk3f7d9e2&_token=9f8e7d6c5b4a",
        ),
        ("/me", FORM, "session=9f8e7d6c5b4a"),
        (
            "/me",
            FORM,
            "timeout=60&csrf_protection=1&csrf_trusted_origins=https%3A%2F%2Fa.example.com",
        ),
        (
            "/me",
            json,
            r#"{"csrf_protection": true, "csrf_trusted_origins": ["https://a.example.com"], "csrfToken":"x","n":12345678901234567890}"#,
        ),
        (
            "/me",
            "multipart/form-data; boundary=x1",
            "--x1\r\nContent-Disposition: form-data; name=\"csrf\"\r\n\r\nabc\r\n--x1--\r\n",
        ),
    ];
    let all = table.map(|(path, kind, body)| async move {
        let site = Site::with(|it| it.does(true), |it| it.shows()).await;
        site.captured("/me", &[("cookie", ADA)], &[("set-cookie", NONE)], "")
            .await;
        // The session is what the app has against forgery too.
        let write = to(
            also(typed(kind, body), "x-csrf-token", "9f8e7d6c5b4a"),
            path,
        );
        let answer = site.asked(&write, false).await.unwrap();
        let writes = site.writes();
        let went = writes.iter().map(|it| (&*it.1, &*it.2));
        assert_eq!(went.collect::<Vec<_>>(), [(path, body)], "{answer}");
        let without = "without x-csrf-token.";
        assert!(answer["went"].as_str().unwrap().ends_with(without));
    });
    futures_util::future::join_all(all).await;
}

/// The value that is there against forgery has any name and any form, so what is
/// not known to be harmless leaves a doubt.
#[test]
fn what_a_page_of_another_site_may_not_know() {
    let hex = "5f4dcc3b5aa765d61d8327deb882cf99";
    for (name, value) in [
        // Of Joomla, WooCommerce, JSF, Liferay, Jenkins, SharePoint, Moodle, Magento,
        // Yahoo and TYPO3, and one that has digits alone.
        (hex, "1"),
        ("security", "a1b2c3d4e5"),
        (
            "javax.faces.ViewState",
            "-4861297398127389421:7738412093847120934",
        ),
        ("p_auth", "x7RkQ2bV"),
        ("Jenkins-Crumb", hex),
        (
            "__REQUESTDIGEST",
            "0x4B1D3C9A7E5F,29 Dec 2026 10:00:00 -0000",
        ),
        ("sesskey", "KjHgTrEwQz"),
        ("form_key", "KqWmZtYbNcRdSfGh"),
        (".crumb", "LpF9xTq2WzB"),
        ("__trustedProperties", r#"{"name":1}d0b5a1c2e3f4a5b6c7d8"#),
        ("authkey", "847362910482"),
        ("atl_token", "B7ZQ-JUNR-9XPN-4XTC|e57f5a2b9c1d4e6f|lin"),
        ("ccm_token", "1798550000:0cc175b9c0f1b6a831c399e269772661"),
        ("__VIEWSTATE", "/wEPDwUKMTY1NDU2MTA1MmRkQ3J5cHRv"),
        ("ticket", "ST-48213-hGc2Kq9"),
        ("note", "cm5a1b2c30001qz8xk3f7d9e2"),
        ("item", "0f8e7d6c-5b4a-4f3a-8b1c-0d9e8f7a6b5c"),
        ("order", "10000001"),
        // What only the person knows.
        ("password", "hunter2"),
        ("old_pwd", "Hunter 2"),
        ("otp", "123456"),
        ("smsCode", "1234"),
    ] {
        assert!(!may_know(name, value), "{name}={value}");
    }
    for (name, value) in [
        ("csrf", "1"),
        ("name", "eve"),
        ("name", "Lovelace"),
        ("name", "이브 러브레이스2026"),
        ("email", "eve2026@example.com"),
        ("state", "cancelled"),
        ("state", "IN_PROGRESS"),
        ("theme", "dark-mode/high-contrast"),
        ("bio", "I like JavaScript, and long walks (since 1998)!"),
        ("address", "14 Main Street, Springfield"),
        ("phone", "+82 10-1234-9999"),
        ("phone", "010-1234-9999"),
        ("price", "-12500.99"),
        ("on", "2026-12-29"),
        ("at", "2026-12-29T10:15:00.123+09:00"),
        ("url", "https://hooks.example.org/a1B2c3D4e5F6g7H8i9J0k1"),
        ("server", "192.168.100.200"),
        ("roles", r#"["member","admin"]"#),
        ("new_password", "Evil12345"),
        ("passwordConfirm", "Evil12345"),
        ("enable_2fa", "false"),
        ("zipcode", "12345"),
    ] {
        assert!(may_know(name, value), "{name}={value}");
    }
}

/// What the page shows, or the address has, is what the write is about. A token
/// stands where nobody sees it.
#[tokio::test(flavor = "multi_thread")]
async fn an_id_that_is_shown_leaves_no_doubt() {
    let id = "cm5a1b2c30001qz8xk3f7d9e2";
    let shown = [
        ("/team", format!("<li>Eve ({id})</li>")),
        (&*format!("/teams/{id}/edit?x=1"), String::new()),
    ];
    let hidden = [
        (
            "/team",
            format!(r#"<input type="hidden" name="k" value="{id}">"#),
        ),
        (
            "/team",
            format!(r#"<a title="a > b" data-k="{id}">Eve</a>"#),
        ),
        (
            "/team",
            format!(r#"<script>k = "<b>{id}</b>"</script><!-- <b>{id}</b> -->"#),
        ),
        ("/team", format!("<li>{id}9</li>")),
        (&*format!("/team?k={id}"), String::new()),
    ];
    let shown = shown.iter().map(|it| (it, "changed"));
    let all = shown.chain(hidden.iter().map(|it| (it, "unclear")));
    let all = all.map(|((path, page), verdict)| async move {
        let site = Site::with(|it| it.does(true), |it| it.shows()).await;
        let html = [("content-type", "text/html")];
        site.captured(path, &[("cookie", ADA)], &html, page).await;
        site.captured("/me", &[("cookie", ADA)], &[("set-cookie", NONE)], "")
            .await;
        let write = form("name=eve&member=cm5a1b2c30001qz8xk3f7d9e2");
        let answer = site.asked(&write, false).await.unwrap();
        assert_eq!(answer["verdict"], verdict, "{path} {page}: {answer}");
    });
    futures_util::future::join_all(all).await;
}
