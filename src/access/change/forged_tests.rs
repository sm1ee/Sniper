use std::sync::Mutex;

use axum::http::{Method, Uri};
use serde_json::json;

use super::{
    super::{
        super::{
            inputs::Retested,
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
    scanner::ScannerFinding,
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
        self.asked_without(write, None, preview).await
    }

    async fn asked_without(
        &self,
        write: &Write,
        left: Option<&str>,
        preview: bool,
    ) -> Result<Value, String> {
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
            "leave_out": left,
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
        let ours = |it: &ScannerFinding| it.category == other_site::OTHER_SITE;
        all.into_iter().filter(ours).collect()
    }
}

/// "name: "ada" → "eve"", for each change that an answer has.
fn changes(answer: &Value) -> Vec<String> {
    let of = |it: &Value| {
        let side = |side: &str| it[side].as_str().unwrap_or("nothing").to_string();
        format!("{}: {} → {}", side("at"), side("old"), side("new"))
    };
    let changes = answer["changes"].as_array().unwrap();
    changes.iter().map(of).collect()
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
async fn a_write_goes_out_as_any_site_can_send_it() {
    let shows: Shop = |it| it.shows();
    let does: Shop = |it| it.does(true);
    let took_name = r#"name: "ada" → "eve""#;
    let not_known = "HTTP has no Set-Cookie of sid, so whether a browser sends it from another site is not known.";
    let table: Vec<(&str, Shop, Write, Option<&str>, &str, &str)> = vec![
        ("no check", does, form(NAME), Some(NONE), "", took_name),
        ("HTTP does not know the cookie", does, form(NAME), None, not_known, took_name),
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
            "",
            "balance: 100 → 40",
        ),
    ];
    let mut wrong = Vec::new();
    for (name, writes, write, set, went, change) in table {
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
        let is_right = answer["verdict"] == "sent"
            && answer["went"].as_str().unwrap_or_default() == went
            && changes(&answer) == [change]
            && answer.get("finding").or(answer.get("severity")).is_none()
            && site.findings().await.is_empty();
        if !is_right || site.writes().len() != 1 {
            wrong.push(format!("{name}: {answer}"));
            continue;
        }
        let rows = site.app.sent().await;
        let write = rows.iter().find(|(row, _)| row.method == "POST").unwrap();
        assert!(write.0.notes.iter().any(|it| it == CHANGE_NOTE), "{name}");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A token that went out with its value is one that somebody has to look at. Without it
/// the same write says whether anybody does.
#[tokio::test(flavor = "multi_thread")]
async fn a_value_that_was_not_tried_without_can_be_left_out() {
    let asks: Shop = |it| {
        let has = it.body.contains(TOKEN);
        it.does(has)
    };
    let does: Shop = |it| it.does(true);
    let parts = "--x1\r\nContent-Disposition: form-data; name=\"_token\"\r\n\r\n9f8e7d6c5b4a\r\n--x1\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\neve\r\n--x1--\r\n";
    let took: &[&str] = &[r#"name: "ada" → "eve""#];
    let not_tried = "went out with its value and was not tried without it.";
    for (shop, write, name, body, went, why, changed) in [
        (
            asks,
            form(WITH_TOKEN),
            "_token",
            NAME,
            "It went without _token.",
            "The write answers 403. Nothing changed in /me.",
            &[] as &[&str],
        ),
        (
            does,
            also(form(WITH_TOKEN), "x-team", "blue"),
            "_token",
            NAME,
            "It went without _token, x-team.",
            "The write answers 200.",
            took,
        ),
        (
            does,
            typed("application/json", r#"{"name":"eve","in":{"key":"9f8e7d6c5b4a"}}"#),
            "in.key",
            r#"{"name":"eve","in":{}}"#,
            "It went without in.key, and as text/plain.",
            "The write answers 200.",
            took,
        ),
        (
            does,
            typed("multipart/form-data; boundary=x1", parts),
            "_token",
            "--x1\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\neve\r\n--x1--\r\n",
            "It went without _token.",
            "The write answers 200.",
            took,
        ),
        // The one in the body is what is left then.
        (
            does,
            to(form(WITH_TOKEN), "/me?_token=9f8e7d6c5b4a"),
            "_token (query)",
            WITH_TOKEN,
            "It went without _token (query).",
            "The write answers 200. \"_token\" went out with its value and was not tried without it.",
            took,
        ),
    ] {
        let site = Site::with(shop, |it| it.shows()).await;
        site.captured("/me", &[("cookie", ADA)], &[("set-cookie", NONE)], "")
            .await;
        let first = site.asked(&write, false).await.unwrap();
        assert!(first["why"].as_str().unwrap().contains(not_tried), "{first}");
        let names = first["not_tried_without"].as_array().unwrap();
        assert!(names.contains(&json!(name)), "{first}");
        site.me.lock().unwrap().name = "ada";
        site.me.lock().unwrap().writes.clear();

        let shown = site.asked_without(&write, Some(name), true).await.unwrap();
        let warns = format!("Without {name} it can change more than the one thing.");
        assert!(shown["goes"].as_str().unwrap().ends_with(&warns), "{shown}");
        let answer = site.asked_without(&write, Some(name), false).await.unwrap();
        assert_eq!((&answer["why"], &answer["went"]), (&json!(why), &json!(went)));
        assert_eq!(changes(&answer), changed, "{answer}");
        let rest = names.iter().filter(|it| *it != name).cloned();
        let rest = Some(rest.collect::<Vec<_>>()).filter(|it| !it.is_empty());
        assert_eq!(answer["not_tried_without"], json!(rest), "{answer}");
        let writes = site.writes();
        let [(headers, path, its)] = &writes[..] else {
            panic!("the write goes out once: {writes:?}");
        };
        assert_eq!((&**its, path.contains('?')), (body, false));
        assert_eq!(headers["content-length"], body.len().to_string());
    }
}

/// The first write has set what the one without the token sends.
#[tokio::test(flavor = "multi_thread")]
async fn the_same_write_once_more_says_what_stood_there() {
    let site = Site::with(|it| it.does(true), |it| it.shows()).await;
    site.captured("/me", &[("cookie", ADA)], &[("set-cookie", NONE)], "")
        .await;
    let write = form("name=eve&note=hello&_token=9f8e7d6c5b4a");
    for (left, why) in [
        (None, "The write answers 200. \"_token\" went out with its value and was not tried without it."),
        (
            Some("_token"),
            "The write answers 200. Nothing changed in /me. The value of name stood there before. Type another value.",
        ),
    ] {
        let answer = site.asked_without(&write, left, false).await.unwrap();
        assert_eq!(answer["why"], why, "{answer}");
    }
}

/// No row has a verdict: what the write was answered, what changed, and what such a
/// page has to know is all that is said.
#[tokio::test(flavor = "multi_thread")]
async fn what_came_of_a_write_is_told_and_judged_by_nobody() {
    let shows: Shop = |it| it.shows();
    let page: Shop = |it| it.shows_a_page();
    let does: Shop = |it| it.does(true);
    let yes: Shop = |_| StatusCode::OK.into_response();
    let took: &[&str] = &[r#"name: "ada" → "eve""#];
    let table: Vec<(&str, Shop, Shop, Write, &str, &[&str])> = vec![
        ("nothing keeps it", does, shows, form(NAME), "The write answers 200.", took),
        (
            "a token that is asked for",
            |it| {
                let has = it.body.contains(TOKEN);
                it.does(has)
            },
            shows,
            form(WITH_TOKEN),
            "The write answers 200. \"_token\" went out with its value and was not tried without it.",
            took,
        ),
        // As cPanel has it.
        (
            "a token in the path",
            does,
            shows,
            to(form(NAME), "/me/cpsess3547384756"),
            "The write answers 200. Another site has to know part 2 of the path.",
            took,
        ),
        (
            "a PIN, a short password and a token beside the variables",
            does,
            shows,
            typed(
                "application/json",
                r#"{"query":"mutation Set($name: Name2026Input!) { set(name: $name) }","operationName":"Set","variables":{"name":"eve","pin":"4821","old_password":"fluffy"},"csrfToken":"9f8e7d6c5b4a"}"#,
            ),
            "The write answers 200. \"old_password\", \"pin\", \"csrfToken\" went out with their values and were not tried without them.",
            took,
        ),
        (
            "a mutation without variables has a token in its text",
            does,
            shows,
            typed(
                "application/json",
                r#"{"query":"mutation { set(name: \"eve\", key: \"9f8e7d6c5b4a\") }","variables":{}}"#,
            ),
            "The write answers 200. \"key\" went out with its value and was not tried without it.",
            took,
        ),
        (
            "the Origin is looked at",
            |it| {
                let is_own = it.header("origin") == "http://app.example.com";
                it.does(is_own)
            },
            shows,
            form(NAME),
            "The write answers 403. Nothing changed in /me.",
            &[],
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
            "The write answers 401. Nothing changed in /me.",
            &[],
        ),
        (
            "it hangs up",
            |it| {
                it.does(true);
                StatusCode::SWITCHING_PROTOCOLS.into_response()
            },
            shows,
            form(NAME),
            "The write answers 101.",
            took,
        ),
        // As Laravel does it with `back()->withInput()`, and Flask.
        (
            "what was typed comes back in the form once",
            |it| it.back("The page has expired.", Some("eve")),
            page,
            form(NAME),
            "The write answers 302 to /me. The page showed it once.",
            &["line 3: nothing → (hidden).", "line 5: ada → eve"],
        ),
        (
            "what was typed comes back once, and the page has a newer time then",
            |it| it.back("", Some("eve")),
            |it| {
                let (_, typed) = it.me.flash.take().unwrap_or_default();
                let day = 28 + it.me.writes.len();
                let at = format!("2026-12-{day}T10:15:00Z");
                Json(json!({ "name": typed.unwrap_or("ada"), "tried": at })).into_response()
            },
            form(NAME),
            "The write answers 302 to /me. The page showed it once.",
            took,
        ),
        (
            "a message stands there once beside what stays",
            |it| {
                it.me.name = "eve";
                it.back("Saved for eve", None)
            },
            page,
            form(NAME),
            "The write answers 302 to /me.",
            &["line 5: ada → eve"],
        ),
        // Its query and a part of its path can be good for a sign-in.
        (
            "it leads to another host",
            |_| {
                let to = "https://login.example.net/in/3f9a8b7c6d5e/now?code=9f8e7d6c5b4a";
                (StatusCode::SEE_OTHER, [("location", to)]).into_response()
            },
            shows,
            form(NAME),
            "The write answers 303 to login.example.net/in/(hidden)/now. Nothing changed in /me.",
            &[],
        ),
        // Of HedgeDoc, where whoever has the link reads the note, and of an invitation.
        (
            "it leads to a secret link with one digit",
            |_| {
                let to = "/notes/hTqWzRvBnMkLpXcDfGjS2a/edit";
                (StatusCode::FOUND, [("location", to)]).into_response()
            },
            shows,
            form(NAME),
            "The write answers 302 to /notes/(hidden)/edit. Nothing changed in /me.",
            &[],
        ),
        (
            "it leads to a short code without a digit",
            |_| (StatusCode::FOUND, [("location", "/join/AbCd-EfGh")]).into_response(),
            shows,
            form(NAME),
            "The write answers 302 to /join/(hidden). Nothing changed in /me.",
            &[],
        ),
        (
            "the thing is gone",
            |it| {
                it.me.status = "gone";
                StatusCode::NO_CONTENT.into_response()
            },
            |it| match it.me.status {
                "gone" => StatusCode::NOT_FOUND.into_response(),
                _ => it.shows(),
            },
            form("order=7"),
            "The write answers 204.",
            &["HTTP status: 200 → 404"],
        ),
        (
            "the look fails then",
            |it| {
                it.me.status = "gone";
                StatusCode::OK.into_response()
            },
            |it| match it.me.status {
                "gone" => StatusCode::BAD_GATEWAY.into_response(),
                _ => it.shows(),
            },
            form(NAME),
            "The write answers 200. The last look failed: the owner's GET answers 502.",
            &[],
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
            "The write answers 403.",
            &["balance: 100 → 95", r#"status: "open" → "shipped""#],
        ),
        (
            "a list says what was tried",
            |it| {
                let tried = "Blocked: another site tried to change your name to eve";
                it.me.notices.push(tried.into());
                it.back("", None)
            },
            shows,
            form(NAME),
            "The write answers 302 to /me.",
            &[r#"notices[0]: nothing → "(hidden) eve""#],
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
            "The write answers 200. The look came from a cache.",
            &[],
        ),
        (
            "the value stands there already",
            yes,
            shows,
            form("name=ada"),
            "The write answers 200. Nothing changed in /me. Every value sent stood there before. Type another value.",
            &[],
        ),
        (
            "the value stands in a page already",
            yes,
            page,
            form("name=ada&on=1"),
            "The write answers 200. Nothing changed in /me. Every value sent stood there before. Type another value.",
            &[],
        ),
        // The page has a 1 in its tags, and nobody knows of what.
        (
            "a 1 stands in any page",
            yes,
            page,
            form("notifications=1"),
            "The write answers 200. Nothing changed in /me.",
            &[],
        ),
        (
            "nothing at all stands in any page",
            yes,
            page,
            form("bio="),
            "The write answers 200. Nothing changed in /me.",
            &[],
        ),
        (
            "a part of a word is no value",
            yes,
            page,
            form("name=file"),
            "The write answers 200. Nothing changed in /me.",
            &[],
        ),
        (
            "JSON with the type of a form",
            yes,
            page,
            form(r#"{"name":"eve"}"#),
            "The write answers 200. Nothing changed in /me.",
            &[],
        ),
        // The names of an object can be codes too, and those of before are none.
        (
            "new codes are the names of an object",
            does,
            |it| {
                let mut shown = json!({ "line2": "ada", "codes": null, "keys": { "a": 1 } });
                if it.me.name == "eve" {
                    shown = json!({
                        "line2": "eve",
                        "codes": { "4f9a-1c7e": false },
                        "keys": { "a": 1, "ak7Lm2Np8Rs5Wq9": true },
                    });
                }
                Json(shown).into_response()
            },
            form(NAME),
            "The write answers 200.",
            &[
                r#"codes: null → {"(hidden)":false}"#,
                "keys.(hidden): nothing → true",
                r#"line2: "ada" → "eve""#,
            ],
        ),
    ];
    let all = table
        .into_iter()
        .map(|(name, writes, looks, write, why, change)| async move {
            let site = Site::with(writes, looks).await;
            site.captured("/me", &[("cookie", ADA)], &[("set-cookie", NONE)], "")
                .await;
            let answer = site.asked(&write, false).await.unwrap();
            let is_right = answer["verdict"] == "sent"
                && answer["why"] == why
                && changes(&answer) == change
                && site.findings().await.is_empty()
                && site.writes().len() == 1;
            (!is_right).then(|| format!("{name}: {answer}"))
        });
    let wrong = futures_util::future::join_all(all).await;
    let wrong: Vec<_> = wrong.into_iter().flatten().collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The person sees these on the page. The agent, a file of `sniper-cli` and a finding,
/// which goes to other people, must not have them.
#[test]
fn only_what_was_sent_is_shown_of_a_change() {
    let wrote = [
        "eve@example.com",
        "Guest room",
        "mallory",
        "totp",
        "4",
        "250",
        "I like coffee and long walks",
        "1042",
    ];
    let wrote = wrote.map(String::from);
    let none = None::<&str>;
    for (at, old, new, shows) in [
        (
            "email",
            Some(r#""ada@example.com""#),
            Some(r#""eve@example.com""#),
            r#"email: "ada@example.com" → "eve@example.com""#,
        ),
        ("line 7", Some("ada"), Some("eve"), "line 7: ada → eve"),
        (
            "line 7",
            Some("tea"),
            Some("coffee\nand long walks"),
            "line 7: tea → coffee and long walks",
        ),
        (
            "line 7",
            none,
            Some("<li><b>Guest room</b> <i>just now</i></li>"),
            "line 7: nothing → Guest room (hidden)",
        ),
        (
            "line 7",
            Some("<li>Order #1042</li>"),
            none,
            "line 7: (hidden) #1042 → nothing",
        ),
        (
            "line 7",
            none,
            Some(r#"<input name=a value="mallory">"#),
            "line 7: nothing → mallory",
        ),
        (
            "line 7",
            none,
            Some(r#"<input name=a value="tiger22">"#),
            "line 7: nothing → (hidden)",
        ),
        // How a thing stands.
        (
            "status",
            Some(r#""open""#),
            Some(r#""CANCELLED""#),
            r#"status: "open" → "CANCELLED""#,
        ),
        ("on", Some("true"), Some("false"), "on: true → false"),
        ("paid", Some("0"), Some("250.00"), "paid: 0 → 250.00"),
        (
            "due",
            Some("null"),
            Some(r#""2026-12-30""#),
            r#"due: null → "2026-12-30""#,
        ),
        (
            "status",
            Some(r#""OPEN""#),
            Some(r#""CANCELLED_BY_CUSTOMER""#),
            r#"status: "OPEN" → "CANCELLED_BY_CUSTOMER""#,
        ),
        // Codes and passwords, whatever their name is.
        (
            "recovery_codes[0]",
            none,
            Some(r#""4f9a-1c7e""#),
            r#"recovery_codes[0]: nothing → "(hidden)""#,
        ),
        (
            "backupCodes[0]",
            Some(r#""12345678""#),
            Some(r#""48210937""#),
            r#"backupCodes[0]: "(hidden)" → "(hidden)""#,
        ),
        (
            "line 4",
            Some("abcd efgh ijkl mnop"),
            Some("qkzt vwbn rmhx jpdf"),
            "line 4: (hidden) → (hidden)",
        ),
        (
            "line 4",
            none,
            Some("krsx g5ct mvrw 64tm"),
            "line 4: nothing → (hidden)",
        ),
        (
            "line 5",
            Some("tiger22"),
            Some("zebra91"),
            "line 5: (hidden) → (hidden)",
        ),
        (
            "line 5",
            Some("tiger22"),
            Some("mallory"),
            "line 5: (hidden) → mallory",
        ),
        (
            "line 4",
            none,
            Some("<tr><td>mallory</td><td>Password: tiger22</td></tr>"),
            "line 4: nothing → mallory (hidden)",
        ),
        (
            "vouchers[0]",
            none,
            Some(r#"{"note": "Guest room", "code": "48210-93755", "pin": 482109, "used":false}"#),
            r#"vouchers[0]: nothing → {"note": "Guest room", "code": "(hidden)", "pin": (hidden), "used":false}"#,
        ),
        // It has no end here.
        (
            "key",
            none,
            Some(r#"{"a\"b":"4f9a-1c7e","note":"Guest r…"#),
            r#"key: nothing → {"a\"b":"(hidden)","note":"Guest r…"#,
        ),
        (
            "integration.value",
            Some(r#""Zk3vQ9xT7bLm2Np8""#),
            Some(r#""Wq8nB4yU6hJc1Mf5""#),
            r#"integration.value: "(hidden)" → "(hidden)""#,
        ),
        // A count is near the one before, and a new PIN is not.
        ("views", Some("1290"), Some("1291"), "views: 1290 → 1291"),
        (
            "balance",
            Some(r#""12,500.00""#),
            Some(r#""11,950.50""#),
            r#"balance: "12,500.00" → "11,950.50""#,
        ),
        (
            "line 3",
            Some("1290"),
            Some("4821"),
            "line 3: (hidden) → (hidden)",
        ),
        (
            "line 4",
            none,
            Some("<tr><td>mallory</td><td>48213</td></tr>"),
            "line 4: nothing → mallory (hidden)",
        ),
        (
            "doorCode",
            Some(r#""1111""#),
            Some(r#""5932""#),
            r#"doorCode: "(hidden)" → "(hidden)""#,
        ),
        ("bridge", none, Some("74821"), "bridge: nothing → (hidden)"),
        ("count", Some("1000"), Some("999"), "count: 1000 → 999"),
        // The key of an object.
        (
            "tokens.5f4dcc3b5aa765d61d8327deb882cf99",
            none,
            Some("true"),
            "tokens.(hidden): nothing → true",
        ),
        (
            "tokens",
            none,
            Some(r#"{"5f4dcc3b5aa765d61d8327deb882cf99":true}"#),
            r#"tokens: nothing → {"(hidden)":true}"#,
        ),
        // Another item of a list has the same names.
        (
            "items[1]",
            none,
            Some(r#"{"line2":"mallory","sha256":true,"4f9a-1c7e":true}"#),
            r#"items[1]: nothing → {"line2":"mallory","sha256":true,"(hidden)":true}"#,
        ),
        (
            "HTTP status",
            Some("200"),
            Some("404"),
            "HTTP status: 200 → 404",
        ),
    ] {
        let mut change = Seen {
            at: at.to_string(),
            old: old.map(String::from),
            new: new.map(String::from),
            by_itself: None,
        };
        hide_rest(&mut change, &wrote, r#"{"line2":"","sha256":""}"#);
        assert_eq!(changes(&json!({ "changes": [change] })), [shows]);
    }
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
    // Of Wise, YooKassa, PayPal, Azure and Amazon; with those of Unpoly and Laravel the
    // server only looks at the form.
    let kept = [
        "X-idempotence-uuid",
        "Idempotence-Key",
        "X-Idempotent-Key",
        "PayPal-Request-Id",
        "Repeatability-Request-ID",
        "X-Amz-Client-Token",
        "X-Up-Validate",
        "Precognition",
        "X-Dry-Run",
        "X-Validate-Only",
    ];
    let kept = kept.map(|name| (also(form(NAME), name, "true"), NONE, more(name)));
    for (write, set, why) in table.into_iter().chain(kept) {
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
    assert_eq!(answer["verdict"], "sent", "{answer}");
    let says = answer["went"].as_str().unwrap();
    assert_eq!(says, went.split_once(" HTTP").unwrap().0);
    let writes = site.writes();
    let headers = &writes[0].0;
    assert_eq!(headers["cookie"], "sid=3f9a8b7c6d5e4f3a2b1c; lang=en");
    assert!(headers.get("referer").is_none());
    assert_eq!(headers["sec-fetch-site"], "cross-site");
    assert_eq!(headers["content-length"], "16");
}

/// A server can keep a shop for each team, or read no body of another type.
#[tokio::test(flavor = "multi_thread")]
async fn what_stays_behind_is_said_before_and_after() {
    let json = || typed("application/json", r#"{"name":"eve"}"#);
    let mut team = form(NAME);
    team.headers[0].1 = "sid=3f9a8b7c6d5e4f3a2b1c; team=blue";
    let table = [
        (form(NAME), "", ""),
        (also(form(NAME), "X-Team", "blue"), "It goes without X-Team.", "It went without X-Team."),
        (team, "It goes without the cookie team.", "It went without the cookie team."),
        (
            json(),
            "It goes as text/plain: a server that reads only JSON sees an empty body.",
            "It went as text/plain.",
        ),
        (
            also(also(json(), "x-requested-with", "XMLHttpRequest"), "x-team", "blue"),
            "It goes without x-requested-with, x-team, and as text/plain: a server that reads only JSON sees an empty body.",
            "It went without x-requested-with, x-team, and as text/plain.",
        ),
    ];
    let all = table.map(|(write, goes, went)| async move {
        let site = Site::with(|_| StatusCode::OK.into_response(), |it| it.shows()).await;
        let set = [("set-cookie", "team=blue; SameSite=Lax")];
        site.captured("/login", &[], &set, "").await;
        site.captured("/me", &[("cookie", ADA)], &[("set-cookie", NONE)], "")
            .await;
        let shown = site.asked(&write, true).await.unwrap();
        assert_eq!(shown["goes"].as_str().unwrap_or_default(), goes, "{shown}");
        let answer = site.asked(&write, false).await.unwrap();
        assert_eq!(answer["went"].as_str().unwrap_or_default(), went);
        assert_eq!(answer["sent"].as_array().unwrap().len(), 5, "{answer}");
    });
    futures_util::future::join_all(all).await;
}

/// Each run makes up another origin.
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
    assert_eq!(answer["verdict"], "sent", "{answer}");
    let session = &site.app.session;
    let config = session.scanner.get_config().await;
    let rows = site.app.sent().await;
    let (write, _) = rows.iter().find(|(row, _)| row.method == "POST").unwrap();
    let mut found = crate::scanner::scan_transaction(write, &config);
    let of_cors = |all: &[ScannerFinding]| all.iter().any(|it| it.category == "cors");
    assert!(of_cors(&found));
    Retested::of(session).await.leave_out(write, &mut found);
    assert!(!of_cors(&found), "{found:?}");
}

/// A rule that signs the request in again, or puts the token back, sends what no
/// page of another site does.
#[tokio::test(flavor = "multi_thread")]
async fn a_replace_rule_is_told() {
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
    let why = "The write answers 200. A Replace rule changed the request.";
    assert_eq!(
        (&answer["verdict"], &answer["why"]),
        (&json!("sent"), &json!(why))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_forgery_goes_out_no_second_time() {
    let its = Stops::at(3, |method, _, _| match *method {
        Method::GET => Json(json!({ "id": 7, "name": "ada" })).into_response(),
        _ => Json(json!({ "ok": true })).into_response(),
    })
    .await;
    its.app.walk("/me", &[("cookie", ADA)]).await;
    let answer = stopped(&its).await;
    let why = answer["why"].as_str().unwrap();
    assert!(why.ends_with(" Stopped after 3 requests."), "{why}");
    its.went().await;
}

/// Runs a check as another site that is stopped on its way.
async fn stopped(its: &Stops) -> Value {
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
    checked(state, &None, &its.headers, asked).await.unwrap()
}

/// The change was there in the look after the write.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_was_seen_stays_when_it_is_stopped() {
    let its = Stops::at(4, |method, _, now| match *method {
        Method::GET => {
            let name = if now > 3 { "eve" } else { "ada" };
            Json(json!({ "id": 7, "name": name })).into_response()
        }
        _ => Json(json!({ "ok": true })).into_response(),
    })
    .await;
    its.app.walk("/me", &[("cookie", ADA)]).await;
    let answer = stopped(&its).await;
    let why = answer["why"].as_str().unwrap();
    assert!(why.ends_with(" Stopped after 4 requests."), "{why}");
    assert_eq!(changes(&answer), [r#"name: "ada" → "eve""#]);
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
        let went = answer["went"].as_str().unwrap();
        assert!(went.starts_with("It went without x-csrf-token"), "{went}");
    });
    futures_util::future::join_all(all).await;
}

/// The value that is there against forgery has any name and any form, so what is not
/// plain is named.
#[test]
fn what_another_site_has_to_know() {
    let hex = "5f4dcc3b5aa765d61d8327deb882cf99";
    let named = |name: &str, value: &str| {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        let path = format!("/me?{}", query.append_pair(name, value).finish());
        let write = json!({ "scheme": "http", "host": HOST, "method": "POST", "path": path });
        needs(&serde_json::from_value(write).unwrap())
    };
    let path = |path: &str| {
        let write = json!({ "scheme": "http", "host": HOST, "method": "POST", "path": path });
        needs(&serde_json::from_value(write).unwrap())
    };
    assert_eq!(
        path("/cpsess3547384756/api/v2/email"),
        ["part 1 of the path"]
    );
    assert!(path("/api/v1/oauth2/getUserName/1042").is_empty());
    for path_with_one in [
        "/invites/KvQxTbLmNpRsWzKvQxTbLmN7",
        "/join/AbCd-EfGh-IjKl/yes",
    ] {
        assert_eq!(path(path_with_one), ["part 2 of the path"]);
    }
    // jQuery and curl send JSON with the type of a form.
    let body = |body: &str| {
        let kind = json!([{ "name": "Content-Type", "value": FORM }]);
        let write = json!({ "scheme": "http", "host": HOST, "method": "POST", "path": "/me", "headers": kind, "body": body });
        needs(&serde_json::from_value(write).unwrap())
    };
    assert_eq!(
        body(
            r#"{"api_key":"ak_live_7Lm2Np8Rs5","link":"https://example.com/?v=dQw4w9WgXcQ","name":"Eve"}"#
        ),
        ["\"api_key\""]
    );
    // It is cut off, and its text is no name of a field.
    assert_eq!(
        body(r#"{"password":"sunny day","link":"https://example.com/?v=dQw4w9WgXcQ"#),
        ["the name of a field"]
    );
    // One word reads as a part of the sentence that it stands in.
    assert_eq!(named("to", "ab12cd34"), ["\"to\""]);
    // Joomla has it as the name of a field.
    assert_eq!(named(hex, "1"), ["the name of a field"]);
    for (name, value) in [
        // Of WooCommerce, JSF, Liferay, Jenkins, SharePoint, Moodle, Magento, Yahoo and
        // TYPO3, and one that has digits alone.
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
        ("__VIEWSTATE", "/wEPDwUKMTY1NDU2MTA1MmRkQ3J5cHRv"),
        ("ticket", "ST-48213-hGc2Kq9"),
        ("item", "0f8e7d6c-5b4a-4f3a-8b1c-0d9e8f7a6b5c"),
        // What only the person knows, or reads in a picture.
        ("password", "fluffy"),
        ("old", "hunter2"),
        ("pin", "4821"),
        ("cvv", "737"),
        ("otp", "1234"),
        ("code", "482913"),
        ("captcha", "xk4p9"),
        ("verifyCode", "x7k2"),
    ] {
        assert_eq!(named(name, value), [format!("\"{name}\"")], "{value}");
    }
    for (name, value) in [
        ("csrf", "1"),
        ("name", "McDonald"),
        ("name", "이브 러브레이스2026"),
        ("email", "eve2026@example.com"),
        ("action", "updateUserEmail"),
        ("state", "IN_PROGRESS"),
        ("theme", "dark-mode/high-contrast"),
        ("bio", "I like JavaScript, and long walks (since 1998)!"),
        ("address", "14 Main Street, Springfield"),
        ("phone", "+82 10-1234-9999"),
        ("price", "-12500.99"),
        ("on", "2026-12-29"),
        ("at", "2026-12-29T10:15:00.123+09:00"),
        ("url", "https://hooks.example.org/a1B2c3D4e5F6g7H8i9J0k1"),
        ("server", "192.168.100.200"),
        ("roles", r#"["member","admin"]"#),
        ("zipcode", "12345"),
        ("empty", ""),
    ] {
        assert!(named(name, value).is_empty(), "{name}={value}");
    }
}
