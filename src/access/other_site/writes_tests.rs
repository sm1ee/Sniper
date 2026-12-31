use std::sync::Mutex;

use axum::{body::Bytes, http::Method};

use super::{
    super::{
        super::tests::{App, ADA},
        tests::{headers, matches, HOST, LAX, NONE},
    },
    *,
};
use crate::{runtime::RuntimeSettingsUpdate, upstream_proxy::ConnectElsewhere};

/// What a server gets.
struct Asked {
    method: Method,
    headers: HeaderMap,
    path: String,
    body: String,
}

impl Asked {
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |it| it.to_str().unwrap())
    }

    /// An answer that allows whoever asks for all that is asked for.
    fn allows(&self, status: u16, body: &str) -> Response {
        self.allows_but(status, body, "")
    }

    /// The same without what has `not` in it.
    fn allows_but(&self, status: u16, body: &str, not: &str) -> Response {
        let list = |name| {
            let all = self.header(name).split(',');
            let all = all.filter(|it| not.is_empty() || !it.contains(not));
            all.collect::<Vec<_>>().join(", ")
        };
        let cors = headers(&[
            ("access-control-allow-origin", self.header("origin")),
            ("access-control-allow-credentials", "true"),
            (
                "access-control-allow-methods",
                &list("access-control-request-method"),
            ),
            (
                "access-control-allow-headers",
                &list("access-control-request-headers"),
            ),
        ]);
        let status = StatusCode::from_u16(status).unwrap();
        (status, cors, body.to_string()).into_response()
    }

    fn asks(&self) -> bool {
        self.method == Method::OPTIONS
    }
}

type Shop = fn(&Asked) -> Response;

const SAVED: &str = r#"{"id":31,"email":"ada@example.com","saved":true}"#;

/// A write as ada's browser sent it.
#[derive(Clone)]
struct Sent {
    method: &'static str,
    headers: Vec<(&'static str, &'static str)>,
    path: &'static str,
    body: &'static str,
    /// What came back.
    was: &'static str,
}

const SIGN_IN: &str = r#"{"error":"sign in"}"#;

fn typed(method: &'static str, kind: &'static str, body: &'static str) -> Sent {
    Sent {
        method,
        headers: vec![
            ("cookie", ADA),
            ("origin", "http://app.example.com"),
            ("content-type", kind),
        ],
        path: "/me?note=7",
        body,
        was: SAVED,
    }
}

fn sends_json(method: &'static str) -> Sent {
    typed(method, "application/json", r#"{"name":"eve"}"#)
}

fn form() -> Sent {
    typed("POST", "application/x-www-form-urlencoded", "name=eve")
}

fn also(mut sent: Sent, name: &'static str, value: &'static str) -> Sent {
    sent.headers.push((name, value));
    sent
}

fn answered(mut sent: Sent, was: &'static str) -> Sent {
    sent.was = was;
    sent
}

struct Site {
    app: App,
    seen: Arc<Mutex<Vec<Asked>>>,
}

impl Site {
    async fn with(shop: Shop) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let its = Arc::clone(&seen);
        let router = axum::Router::new().fallback(
            move |method: Method, uri: axum::http::Uri, headers: HeaderMap, body: Bytes| {
                let asked = Asked {
                    method,
                    headers,
                    path: uri.to_string(),
                    body: String::from_utf8(body.to_vec()).unwrap(),
                };
                let answer = shop(&asked);
                its.lock().unwrap().push(asked);
                async move { answer }
            },
        );
        let app = App::with(router).await;
        let entry = ConnectElsewhere {
            host: "*.example.com".to_string(),
            server: app.shop.to_string(),
        };
        let update = RuntimeSettingsUpdate {
            connect_elsewhere: Some(vec![entry]),
            ..Default::default()
        };
        app.session.runtime.update(update).await.unwrap();
        Self { app, seen }
    }

    async fn captured(&self, sent: &Sent, host: &str, set: &[&str]) -> Uuid {
        let message = |headers: &HeaderMap, body: &str| {
            MessageRecord::from_headers_and_body(headers, body.as_bytes(), body.len())
        };
        let set: Vec<_> = set.iter().map(|it| ("set-cookie", *it)).collect();
        let record = TransactionRecord::http(
            Utc::now(),
            sent.method.to_string(),
            "http".to_string(),
            host.to_string(),
            sent.path.to_string(),
            Some(if sent.was == SIGN_IN { 401 } else { 200 }),
            1,
            message(&headers(&sent.headers), sent.body),
            Some(message(&headers(&set), sent.was)),
            Vec::new(),
            None,
            None,
        );
        let id = record.id;
        self.app.session.store.insert(record).await;
        id
    }

    /// The same without the cookie, and what came back.
    async fn captured_signed_out(&self, sent: &Sent, was: &'static str) -> Uuid {
        let mut nobody = answered(sent.clone(), was);
        nobody.headers.retain(|it| it.0 != "cookie");
        self.captured(&nobody, HOST, &[]).await
    }

    async fn asked(&self, id: Uuid, ask_only: bool, preview: bool) -> Result<Value, String> {
        let asked = TryOtherSite {
            session_id: self.app.session.id(),
            request: id.to_string(),
            ask_only,
            preview,
        };
        let state = Arc::clone(&self.app.state);
        match checked(state, &Allowed::default(), &HeaderMap::new(), asked).await {
            Ok(answer) => Ok(answer),
            Err(response) => {
                let body = axum::body::to_bytes(response.into_body(), 4096).await;
                Err(String::from_utf8(body.unwrap().to_vec()).unwrap())
            }
        }
    }
}

struct Case {
    name: &'static str,
    shop: Shop,
    sent: Sent,
    set: Option<&'static str>,
    ask_only: bool,
    /// The verdict, and how bad a finding is.
    came: &'static str,
    says: &'static str,
    /// How often OPTIONS goes out, and the write.
    count: (usize, usize),
}

fn case(name: &'static str, sent: Sent, shop: Shop) -> Case {
    Case {
        name,
        shop,
        sent,
        set: Some(NONE),
        ask_only: false,
        came: "not_found",
        says: "",
        count: (6, 0),
    }
}

/// Each row is a server, and a way to be wrong about it.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_goes_out_once_at_most_from_a_site_that_was_let_through() {
    const SENT: &str = " Signed out it is refused (#2).";
    const NOT: &str = "OPTIONS allows none of 6 origins of another site, so a browser does not send the PATCH from there. It did not go out.";
    let closed: Shop = |it| match it.asks() {
        true => StatusCode::NO_CONTENT.into_response(),
        false => SAVED.into_response(),
    };
    let open: Shop = |it| it.allows(200, SAVED);
    let refuses: Shop = |it| match it.asks() {
        true => it.allows(204, ""),
        false => it.allows(200, r#"{"id":0,"email":"","saved":false}"#),
    };
    let found = "medium: Any site can read the answer to this POST with the person's cookies: it allows http://{random}.example.net with credentials.";
    let table = vec![
        Case {
            came: "found",
            says: found,
            count: (1, 1),
            ..case("allows whoever asks", sends_json("POST"), open)
        },
        Case {
            says: NOT,
            ..case("allows nobody", sends_json("PATCH"), closed)
        },
        Case {
            says: "OPTIONS allows none of 6 origins of another site, and the answer to the POST does not allow http://{random}.example.net.",
            count: (6, 1),
            ..case("a form needs no question", form(), closed)
        },
        // As a gateway that knows no OPTIONS.
        Case {
            came: "found",
            says: found,
            count: (6, 1),
            ..case("only the answer allows it", form(), |it| match it.asks() {
                true => StatusCode::METHOD_NOT_ALLOWED.into_response(),
                false => it.allows(200, SAVED),
            })
        },
        Case {
            says: "OPTIONS allows http://{random}.example.net with credentials, but it does not allow DELETE. The DELETE did not go out.",
            ..case("not the method", sends_json("DELETE"), |it| {
                it.allows_but(204, "", "DELETE")
            })
        },
        // Of a form a browser asks for no type, with any method.
        Case {
            came: "found",
            says: "medium: Any site can read the answer to this PUT with the person's cookies: it allows http://{random}.example.net with credentials.",
            count: (1, 1),
            ..case(
                "a form by PUT",
                typed("PUT", "application/x-www-form-urlencoded; charset=UTF-8", "name=eve"),
                |it| match it.asks() {
                    true => it.allows_but(204, "", "content-type"),
                    false => it.allows(200, SAVED),
                },
            )
        },
        Case {
            came: "unclear",
            says: "OPTIONS allows http://{random}.example.net with credentials, but it does not allow the header content-type. The POST did not go out. Whether it does the same as text/plain was not tried.",
            ..case("not JSON", sends_json("POST"), |it| {
                it.allows_but(204, "", "content-type")
            })
        },
        // `*` is no word for all with credentials.
        Case {
            says: "OPTIONS allows http://{random}.example.net with credentials, but it does not allow PUT. The PUT did not go out.",
            ..case("a star for the methods", sends_json("PUT"), |it| {
                let mut answer = it.allows(204, "");
                let star = "*".parse().unwrap();
                answer.headers_mut().insert("access-control-allow-methods", star);
                answer
            })
        },
        Case {
            came: "unclear",
            says: "OPTIONS allows http://{random}.example.net with credentials, but it does not allow the header x-client. The POST did not go out. Whether it does the same without x-client was not tried.",
            ..case("not a header of the app", also(sends_json("POST"), "X-Client", "web"), |it| {
                it.allows_but(204, "", "x-client")
            })
        },
        // A page can send a POST as plain text, and nobody is asked before that.
        Case {
            came: "unclear",
            says: "OPTIONS allows none of 6 origins of another site. The POST did not go out. Whether it does the same as text/plain was not tried.",
            ..case("JSON where nobody knows OPTIONS", sends_json("POST"), closed)
        },
        Case {
            came: "unclear",
            says: "OPTIONS allows none of 6 origins of another site. The POST did not go out. Whether it does the same without x-requested-with was not tried.",
            ..case(
                "a form of the app where nobody knows OPTIONS",
                also(form(), "X-Requested-With", "XMLHttpRequest"),
                closed,
            )
        },
        Case {
            came: "unclear",
            says: "OPTIONS allows http://{random}.example.net with credentials, but it answers 405. The POST did not go out. Whether it does the same as text/plain and without x-client was not tried.",
            ..case(
                "a gateway that allows a 405",
                also(sends_json("POST"), "X-Client", "web"),
                |it| it.allows(405, ""),
            )
        },
        Case {
            says: "OPTIONS allows http://{random}.example.net with credentials, but it answers 403. The PATCH did not go out.",
            ..case("a question that is refused", sends_json("PATCH"), |it| it.allows(403, ""))
        },
        Case {
            says: "OPTIONS allows http://{random}.example.net with credentials, but the answer to the PATCH does not, so such a page cannot read it.",
            count: (1, 1),
            ..case("the answer allows nobody", sends_json("PATCH"), |it| match it.asks() {
                true => it.allows(204, ""),
                false => SAVED.into_response(),
            })
        },
        Case {
            came: "unclear",
            says: "It allows http://{random}.example.net with credentials, and the POST answers 403 there.",
            count: (1, 1),
            ..case("the write is refused", sends_json("POST"), |it| {
                let status = if it.asks() { 204 } else { 403 };
                it.allows(status, SAVED)
            })
        },
        // It has the names of the other one.
        Case {
            came: "unclear",
            says: "It allows http://{random}.example.net with credentials, but its answer is not like that of #1.",
            count: (1, 1),
            ..case("a refusal that says 200", sends_json("POST"), refuses)
        },
        Case {
            came: "unclear",
            says: "It allows http://{random}.example.net with credentials, and the POST gets a refusal there.",
            count: (1, 1),
            ..case("a refusal in words", sends_json("POST"), |it| {
                it.allows(200, r#"{"error":"Access denied"}"#)
            })
        },
        Case {
            says: "It allows http://{random}.example.net with credentials, but the answer to the POST is empty.",
            count: (1, 1),
            ..case("nothing to read", answered(sends_json("POST"), ""), |it| it.allows(204, ""))
        },
        // What a token is no page knows.
        Case {
            came: "unclear",
            says: "It allows http://{random}.example.net with credentials. Such a page has to know \"csrf\".",
            count: (1, 1),
            ..case(
                "a token in the body",
                typed("POST", "application/json", r#"{"name":"eve","csrf":"9f8e7d6c5b4a"}"#),
                open,
            )
        },
        // Without a field of it a write can reach more than the one thing.
        Case {
            came: "unclear",
            says: "It allows http://{random}.example.net with credentials. Such a page has to know the header x-csrf-token.",
            count: (1, 1),
            ..case(
                "a token in a header goes along",
                also(sends_json("POST"), "X-CSRF-Token", "9f8e7d6c5b4a"),
                open,
            )
        },
        Case {
            came: "unclear",
            says: "It allows http://{random}.example.net with credentials. Such a page has to know the header x-org-id.",
            count: (1, 1),
            ..case(
                "a header that names the thing",
                also(form(), "X-Org-Id", "7f3a9c1e5b8d2046af13"),
                open,
            )
        },
        Case {
            came: "found",
            says: found,
            count: (1, 1),
            ..case(
                "a form with a header of the app",
                also(form(), "X-Requested-With", "XMLHttpRequest"),
                |it| match it.asks() || it.header("x-requested-with") == "XMLHttpRequest" {
                    true => it.allows(200, SAVED),
                    false => it.allows(200, "<html>page</html>"),
                },
            )
        },
        Case {
            came: "found",
            says: "low: Any site can read the answer to this POST with the person's cookies: it allows http://{random}.example.net with credentials. It has only a true or false in it.",
            count: (1, 1),
            ..case(
                "it says that it was done",
                answered(sends_json("POST"), r#"{"ok":true,"error":null}"#),
                |it| it.allows(200, r#"{"ok":true,"error":null}"#),
            )
        },
        // Such a cookie goes along from the site's own subdomains alone.
        Case {
            set: Some(LAX),
            came: "found",
            says: "low: A page on another subdomain can read the answer to this POST with the person's cookies: it allows http://{random}.example.com with credentials. The cookie sid is SameSite=Lax, so a browser does not send it from another site.",
            count: (1, 1),
            ..case("the cookie stays out", sends_json("POST"), open)
        },
        Case {
            set: None,
            came: "found",
            says: "medium: Any site can read the answer to this POST with the person's cookies: it allows http://{random}.example.net with credentials. HTTP has no Set-Cookie of sid, so whether a browser sends it from another site is not known.",
            count: (1, 1),
            ..case("how the cookie was set is not known", sends_json("POST"), open)
        },
        Case {
            came: "found",
            says: "medium: Another site can read the answer to this POST with the person's cookies: it allows http://app.example.com.{random}.example.net with credentials.",
            count: (3, 1),
            ..case("a name that begins like its own", sends_json("POST"), |it| {
                match it.header("origin").starts_with("http://app.example.com") {
                    true => it.allows(200, SAVED),
                    false => SAVED.into_response(),
                }
            })
        },
        Case {
            came: "unclear",
            says: "Stopped: the server answers 429.",
            count: (1, 0),
            ..case("too many questions", sends_json("POST"), |it| it.allows(429, ""))
        },
        Case {
            came: "unclear",
            says: "The POST went out once: the server answers 503.",
            count: (1, 1),
            ..case("it is down for the write", sends_json("POST"), |it| {
                it.allows(if it.asks() { 204 } else { 503 }, "")
            })
        },
        // The person has left the write out.
        Case {
            ask_only: true,
            came: "unclear",
            says: "OPTIONS allows http://{random}.example.net with credentials. The POST did not go out, so whether such a page can read its answer is not known.",
            count: (1, 0),
            ..case("asks only", sends_json("POST"), open)
        },
        Case {
            ask_only: true,
            came: "unclear",
            says: "OPTIONS allows none of 6 origins of another site, but a browser sends this POST without asking. It did not go out.",
            ..case("asks only where nobody asks", form(), closed)
        },
    ];
    let mut wrong = Vec::new();
    for case in table {
        let site = Site::with(case.shop).await;
        let id = site.captured(&case.sent, HOST, case.set.as_slice()).await;
        site.captured_signed_out(&case.sent, SIGN_IN).await;
        let shown = site.asked(id, case.ask_only, true).await.unwrap();
        assert!(
            site.seen.lock().unwrap().is_empty(),
            "a preview sends nothing"
        );
        let answer = site.asked(id, case.ask_only, false).await.unwrap();
        let seen = std::mem::take(&mut *site.seen.lock().unwrap());
        let (questions, writes): (Vec<_>, Vec<_>) = seen.iter().partition(|it| it.asks());

        let severity = answer["severity"].as_str();
        let severity = severity.map_or(String::new(), |it| format!("{it}: "));
        let says = severity + answer["says"].as_str().unwrap();
        let expected = case.says.to_string() + if case.came == "found" { SENT } else { "" };
        let count = (questions.len(), writes.len());
        let is_right = answer["came"] == case.came && matches(&says, &expected);
        if !is_right || count != case.count {
            wrong.push(format!("{}: {says} {count:?}", case.name));
            continue;
        }
        let planned = shown["planned"].as_u64().unwrap() as usize;
        assert!(seen.len() <= planned, "{}: {shown}", case.name);
        assert_eq!(answer["sent"], seen.len());
        let asks = shown["asks"].as_u64().unwrap() as usize;
        assert_eq!(planned, asks + usize::from(!case.ask_only));

        for question in questions {
            assert_eq!(question.path, case.sent.path);
            assert_eq!((question.header("cookie"), &*question.body), ("", ""));
            let method = question.header("access-control-request-method");
            assert_eq!(method, case.sent.method);
        }
        for write in writes {
            assert_eq!(write.method, case.sent.method);
            assert_eq!(
                (&*write.path, &*write.body),
                (case.sent.path, case.sent.body)
            );
            assert_eq!(write.header("cookie"), ADA);
            for (name, value) in &case.sent.headers {
                let is_its_own = *name == "origin" || write.header(name) == *value;
                assert!(is_its_own, "{}: {name}", case.name);
            }
            assert!(!write.header("origin").contains("http://app.example.com/"));
            assert_ne!(write.header("origin"), "http://app.example.com");
        }
        let listed = site.app.session.scanner.snapshot(None).await;
        assert_eq!(
            listed.len(),
            usize::from(case.came == "found"),
            "{listed:?}"
        );
        for it in listed {
            // A Retest would send the write once more.
            assert_eq!((&*it.category, it.check), (OTHER_SITE, None));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What a page can say itself goes along, and a browser asks for its name first.
#[tokio::test(flavor = "multi_thread")]
async fn a_header_of_the_app_is_asked_for_and_goes_along() {
    let site = Site::with(|it| it.allows(200, SAVED)).await;
    let mut sent = also(sends_json("PUT"), "X-Client", "web");
    sent = also(sent, "If-None-Match", "*");
    sent = also(sent, "Authorization-Token", "9f8e7d6c5b4a3f2e1d0c9b8a");
    let id = site.captured(&sent, HOST, &[NONE]).await;
    let answer = site.asked(id, false, false).await.unwrap();
    let needs = " Such a page has to know the header authorization-token.";
    assert!(
        answer["says"].as_str().unwrap().ends_with(needs),
        "{answer}"
    );
    let seen = site.seen.lock().unwrap();
    let names = seen[0].header("access-control-request-headers");
    assert_eq!(
        names,
        "authorization-token,content-type,if-none-match,x-client"
    );
    assert_eq!(seen[0].header("x-client"), "");
    let write = &seen[1];
    let its = ["x-client", "if-none-match", "content-type"].map(|name| write.header(name));
    assert_eq!(its, ["web", "*", "application/json"]);
}

/// A browser holds it back, and it can be what names the thing.
#[tokio::test(flavor = "multi_thread")]
async fn a_cookie_that_stays_behind_is_told_before() {
    let site = Site::with(|it| it.allows(200, SAVED)).await;
    let mut sent = form();
    sent.headers[0].1 = "sid=3f9a8b7c6d5e4f3a2b1c; project=7";
    let project = "project=7; Path=/; SameSite=Lax";
    let id = site.captured(&sent, HOST, &[NONE, project]).await;
    let shown = site.asked(id, false, true).await.unwrap();
    let goes = "From another site it goes without the cookie project.";
    assert_eq!(shown["goes"], goes);
    assert_eq!(
        site.asked(id, true, true).await.unwrap()["goes"],
        Value::Null
    );
    let answer = site.asked(id, false, false).await.unwrap();
    let went = " It went without the cookie project.";
    assert!(answer["says"].as_str().unwrap().ends_with(went), "{answer}");
    assert_eq!(site.seen.lock().unwrap()[1].header("cookie"), ADA);
    // From a subdomain they all go along.
    let id = site.captured(&sent, HOST, &[LAX, project]).await;
    assert_eq!(
        site.asked(id, false, true).await.unwrap()["goes"],
        Value::Null
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_goes_out_that_no_other_site_can_send() {
    let site = Site::with(|it| it.allows(200, SAVED)).await;
    let bearer = Sent {
        headers: vec![("authorization", "Bearer 9f8e7d6c5b4a3f2e1d0c9b8a")],
        ..form()
    };
    let not = Sent {
        method: "PROPFIND",
        ..form()
    };
    let at = site.app.shop.to_string();
    for (sent, host, set, why) in [
        (bearer, HOST, NONE, "This request signs in by its authorization header, which a browser does not send by itself."),
        (not, HOST, NONE, "This is for a GET, POST, PUT, PATCH, DELETE or a WebSocket that got its answer."),
        // An address has no subdomain, from which alone the cookie would go along.
        (form(), &*at, LAX, "The cookie sid is SameSite=Lax, so a browser does not send it from another site."),
    ] {
        let id = site.captured(&sent, host, &[set]).await;
        assert_eq!(site.asked(id, false, true).await, Err(why.to_string()));
        assert_eq!(site.asked(id, false, false).await, Err(why.to_string()));
    }
    let get = Sent {
        method: "GET",
        body: "",
        ..form()
    };
    let id = site.captured(&get, HOST, &[NONE]).await;
    let why = "A browser asks nothing before a GET.";
    assert_eq!(site.asked(id, true, false).await, Err(why.to_string()));
    assert!(site.seen.lock().unwrap().is_empty());
}

/// One request alone cannot tell the ID of a new thing from the code of a refusal.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_is_another_one_is_not_the_persons() {
    let table: [(&'static str, Shop, &str); 9] = [
        (
            r#"{"id":31,"email":"ada@example.com","at":"2026-01-02T10:00:00Z"}"#,
            |it| {
                it.allows(
                    200,
                    r#"{"id":31,"email":"ada@example.com","at":"2026-01-02T10:05:07Z"}"#,
                )
            },
            "found",
        ),
        (
            r#"{"name":"ada","request":"0f8fad5b-d9cb-469f-a165-70867728950e"}"#,
            |it| {
                it.allows(
                    200,
                    r#"{"name":"ada","request":"7c9e6679-7425-40de-944b-e07fc1f90ae7"}"#,
                )
            },
            "found",
        ),
        (
            r#"{"code":20000,"trace":"a1b2"}"#,
            |it| it.allows(200, r#"{"code":40301,"trace":"c3d4"}"#),
            "unclear",
        ),
        (
            r#"{"result":1,"items":[{"id":7}]}"#,
            |it| it.allows(200, r#"{"result":-1,"items":[]}"#),
            "unclear",
        ),
        // The session has ended.
        (
            r#"{"total":2,"orders":[{"id":7}]}"#,
            |it| it.allows(200, r#"{"total":2,"orders":[]}"#),
            "unclear",
        ),
        (
            r#"{"resultCode":"0000","resultMsg":"M0001"}"#,
            |it| it.allows(200, r#"{"resultCode":"E403","resultMsg":"M0403"}"#),
            "unclear",
        ),
        (
            r#"{"ok":true}"#,
            |it| it.allows(200, r#"{"ok":false}"#),
            "unclear",
        ),
        (
            r#"{"message":"Saved"}"#,
            |it| it.allows(200, r#"{"message":"Later"}"#),
            "unclear",
        ),
        (
            "<p>Saved</p>",
            |it| it.allows(200, "<p>Sorry</p>"),
            "unclear",
        ),
    ];
    for (was, shop, came) in table {
        let site = Site::with(shop).await;
        let sent = answered(sends_json("POST"), was);
        let id = site.captured(&sent, HOST, &[NONE]).await;
        site.captured_signed_out(&sent, SIGN_IN).await;
        let answer = site.asked(id, false, false).await.unwrap();
        assert_eq!(answer["came"], came, "{was}: {answer}");
        let says = "with credentials, but its answer is not like that of #1.";
        let says_so = answer["says"].as_str().unwrap().ends_with(says);
        assert_eq!(says_so, came == "unclear", "{answer}");
    }
}

/// A search for everybody can let any site in. The write does not go out signed out, so
/// only what HTTP has tells.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_everybody_gets_is_no_finding() {
    let public = r#"{"hits":[{"id":1,"title":"Blue shoe"}],"total":1}"#;
    let earlier = r#"{"hits":[{"id":4,"title":"Red shoe"}],"total":1}"#;
    let sent = answered(also(sends_json("POST"), "X-Client", "web"), public);
    let mut bare = sent.clone();
    bare.headers.retain(|it| it.0 != "X-Client");
    let mut other = sent.clone();
    other.body = r#"{"name":"bob"}"#;
    let not_known = "It allows http://{random}.example.net with credentials. HTTP does not show this POST refused signed out, so whether the answer is the person's own is not known.";
    let same = "The answer is the same signed out (#2).";
    for (nobody, came, says, count) in [
        (None, "unclear", not_known, 2),
        (Some((&sent, public)), "not_found", same, 0),
        // What is refused can be the lack of the header.
        (Some((&bare, SIGN_IN)), "unclear", not_known, 2),
        (Some((&bare, public)), "not_found", same, 0),
        // It had another hit then, and nobody is refused.
        (Some((&sent, earlier)), "unclear", not_known, 2),
        (Some((&other, public)), "unclear", not_known, 2),
        (Some((&other, SIGN_IN)), "unclear", not_known, 2),
        (Some((&sent, SIGN_IN)), "found", "", 2),
    ] {
        let site =
            Site::with(|it| it.allows(200, r#"{"hits":[{"id":1,"title":"Blue shoe"}],"total":1}"#));
        let site = site.await;
        let id = site.captured(&sent, HOST, &[NONE]).await;
        if let Some((nobody, was)) = nobody {
            site.captured_signed_out(nobody, was).await;
        }
        let answer = site.asked(id, false, false).await.unwrap();
        assert_eq!(answer["came"], came, "{answer}");
        assert_eq!(answer["sent"], count, "{answer}");
        assert_eq!(site.seen.lock().unwrap().len(), count);
        let told = answer["says"].as_str().unwrap();
        assert!(came == "found" || matches(told, says), "{answer}");
        assert_eq!(answer["finding"].is_string(), came == "found");
    }
}
