use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::Uri;
use serde_json::json;

use super::{
    super::tests::{App, ADA},
    *,
};
use crate::{
    model::{MessageRecord, OTHER_SITE_NOTE},
    runtime::RuntimeSettingsUpdate,
    upstream_proxy::ConnectElsewhere,
};

const HOST: &str = "app.example.com";
const NONE: &str = "sid=3f9a8b7c6d5e4f3a2b1c; Path=/; Secure; HttpOnly; SameSite=None";
const LAX: &str = "sid=3f9a8b7c6d5e4f3a2b1c; Path=/; SameSite=Lax";

/// What a server gets, and how many came before it.
struct Asked<'a> {
    headers: &'a HeaderMap,
    path: &'a str,
    count: usize,
}

impl Asked<'_> {
    fn header(&self, name: &str) -> &str {
        let value = self.headers.get(name);
        value.map_or("", |it| it.to_str().unwrap())
    }

    fn origin(&self) -> &str {
        self.header("origin")
    }

    fn is_in(&self) -> bool {
        self.header("cookie").contains(ADA)
    }
}

type Shop = fn(&Asked) -> Response;

fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
    let pair = |(name, value): &(&'static str, &str)| {
        (
            name.parse::<axum::http::HeaderName>().unwrap(),
            value.parse().unwrap(),
        )
    };
    pairs.iter().map(pair).collect()
}

/// The data of whoever is signed in, for the origin if it is one that is allowed.
fn me(asked: &Asked, is_allowed: bool) -> Response {
    let data = match asked.is_in() {
        true => (
            StatusCode::OK,
            r#"{"id":1042,"email":"ada@example.com","plan":"team"}"#,
        ),
        false => (StatusCode::UNAUTHORIZED, r#"{"error":"sign in"}"#),
    };
    let origin = asked.origin();
    match is_allowed && !origin.is_empty() {
        true => (allowed(origin, "true"), data).into_response(),
        false => data.into_response(),
    }
}

fn allowed(origin: &str, credentials: &str) -> HeaderMap {
    headers(&[
        ("access-control-allow-origin", origin),
        ("access-control-allow-credentials", credentials),
        ("content-type", "application/json"),
    ])
}

/// Another part of the host than the one of the site.
fn host_of(origin: &str) -> &str {
    origin.split("://").nth(1).unwrap_or_default()
}

struct Site {
    app: App,
}

impl Site {
    /// A site at app.example.com, which is led to this server.
    async fn with(shop: Shop) -> Self {
        let count = Arc::new(AtomicUsize::new(0));
        let router = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
            let count = count.fetch_add(1, Ordering::SeqCst);
            async move {
                shop(&Asked {
                    headers: &headers,
                    path: uri.path_and_query().map_or("/", |it| it.as_str()),
                    count,
                })
            }
        });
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
        Self { app }
    }

    /// Puts a request of a browser in History, with the cookie that its answer
    /// sets.
    async fn captured(&self, path: &str, sent: &[(&'static str, &str)], set: Option<&str>) -> Uuid {
        let message = |pairs: &[(&'static str, &str)]| {
            MessageRecord::from_headers_and_body(&headers(pairs), &[], 0)
        };
        let set: Vec<_> = set.iter().map(|it| ("set-cookie", *it)).collect();
        let record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "http".to_string(),
            HOST.to_string(),
            path.to_string(),
            Some(200),
            1,
            message(sent),
            Some(message(&set)),
            Vec::new(),
            None,
            None,
        );
        let id = record.id;
        self.app.session.store.insert(record).await;
        id
    }

    async fn asked(&self, id: Uuid, preview: bool) -> Result<Value, String> {
        let asked = TryOtherSite {
            session_id: self.app.session.id(),
            request: id.to_string(),
            preview,
        };
        let state = Arc::clone(&self.app.state);
        let answer = checked(state, &Allowed::default(), &HeaderMap::new(), asked).await;
        match answer {
            Ok(answer) => Ok(answer),
            Err(response) => {
                let body = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap();
                Err(String::from_utf8(body.to_vec()).unwrap())
            }
        }
    }

    /// Runs a check, and holds it to what it said before it sent anything.
    async fn tried(&self, path: &str, sent: &[(&'static str, &str)], set: Option<&str>) -> Value {
        let id = self.captured(path, sent, set).await;
        let planned = self.asked(id, true).await.unwrap()["planned"]
            .as_u64()
            .unwrap();
        assert!(self.app.sent().await.is_empty(), "a preview sends nothing");
        let answer = self.asked(id, false).await.unwrap();
        let rows = self.app.sent().await;
        assert_eq!(answer["sent"], rows.len(), "{answer}");
        assert!(rows.len() as u64 <= planned, "{answer}, {planned} planned");
        for (row, _) in &rows {
            assert!(row.notes.iter().any(|it| it == OTHER_SITE_NOTE));
        }
        let listed = answer.get("finding").is_some();
        assert_eq!(listed, answer["came"] == "found", "{answer}");
        assert_eq!(listed, !self.findings().await.is_empty(), "{answer}");
        answer
    }

    async fn findings(&self) -> Vec<ScannerFinding> {
        let all = self.app.session.scanner.snapshot(None).await;
        let ours = |it: &ScannerFinding| it.category == OTHER_SITE;
        all.into_iter().filter(ours).collect()
    }
}

/// `{random}` stands for a name that nobody can guess.
fn matches(says: &str, pattern: &str) -> bool {
    let pattern = regex::escape(pattern).replace(r"\{random\}", "k[0-9a-f]{15}");
    regex::Regex::new(&format!("^{pattern}$"))
        .unwrap()
        .is_match(says)
}

#[test]
fn the_origins_that_people_let_through() {
    let of = |own: &str, to: &str| {
        let all = origins(&Url::parse(own).unwrap(), &Url::parse(to).unwrap());
        let all = all
            .into_iter()
            .map(|it| (it.whose, it.value, it.is_same_site));
        all.collect::<Vec<_>>()
    };
    let is = |found: Vec<(Whose, String, bool)>, expected: &[(Whose, &str, bool)]| {
        assert_eq!(found.len(), expected.len(), "{found:?}");
        for (it, (whose, value, is_same_site)) in found.iter().zip(expected) {
            assert!(matches(&it.1, value), "{} is no {value}", it.1);
            assert_eq!((it.0, it.2), (*whose, *is_same_site), "{value}");
        }
    };
    use Whose::*;
    let expected = [
        (Anybody, "https://{random}.example.net", false),
        (Anybody, "null", false),
        (
            Lookalike,
            "https://app.example.com.{random}.example.net",
            false,
        ),
        (Lookalike, "https://{random}example.com", false),
        (Lookalike, "https://appxexample.com", false),
        (Subdomain, "https://{random}.example.com", true),
        (Http, "http://app.example.com", false),
    ];
    is(
        of("https://app.example.com", "https://app.example.com:8443"),
        &expected,
    );
    // The API is on another host than the page.
    is(
        of("https://app.example.com", "https://api.example.com"),
        &expected,
    );
    // No dot is before the site, and nothing is less than http.
    is(
        of("http://example.co.kr", "http://example.co.kr"),
        &[
            (Anybody, "http://{random}.example.net", false),
            (Anybody, "null", false),
            (
                Lookalike,
                "http://example.co.kr.{random}.example.net",
                false,
            ),
            (Lookalike, "http://{random}example.co.kr", false),
            (Subdomain, "http://{random}.example.co.kr", true),
        ],
    );
    for host in ["127.0.0.1", "localhost"] {
        let begins = format!("http://{host}.{{random}}.example.net");
        let expected = [
            (Anybody, "http://{random}.example.net", false),
            (Anybody, "null", false),
            (Lookalike, &*begins, false),
        ];
        let own = format!("http://{host}:8080");
        is(of(&own, &own), &expected);
    }
}

#[test]
fn what_a_browser_does_with_a_cookie() {
    let none = Goes::Held("has no SameSite, which Chrome takes as Lax");
    for (set, expected) in [
        ("a=1; SameSite=None; Secure", Goes::Along),
        ("a=1; samesite = none ;secure", Goes::Along),
        ("a=1; SameSite=Lax", Goes::Held("is SameSite=Lax")),
        ("a=1; SAMESITE=STRICT", Goes::Held("is SameSite=Strict")),
        ("a=1; SameSite=Lax; SameSite=None", Goes::Along),
        (
            "a=1; SameSite=None; Secure; Partitioned",
            Goes::Held("is Partitioned"),
        ),
        ("a=1; Path=/", none.clone()),
        ("a=SameSite=None", none.clone()),
        ("a=1; SameSite=Whatever", none),
    ] {
        assert_eq!(goes(set), expected, "{set}");
    }
}

/// The ways to be right.
#[tokio::test(flavor = "multi_thread")]
async fn it_finds_an_answer_that_another_site_can_read() {
    const ANY: &str = "Any site can read this answer with the person's cookies: it allows http://{random}.example.net with credentials.";
    const HELD: &str = "A page on another subdomain can read this answer with the person's cookies: it allows http://{random}.example.com with credentials. The cookie sid is SameSite=Lax, so a browser does not send it from another site.";
    let table: [(&str, Shop, Option<&str>, &str, &str, usize); 11] = [
        ("any", |it| me(it, true), Some(NONE), "high", ANY, 4),
        (
            "nothing says how the cookie was set",
            |it| me(it, true),
            None,
            "medium",
            "Any site can read this answer with the person's cookies: it allows http://{random}.example.net with credentials. HTTP has no Set-Cookie of sid, so whether a browser sends it from another site is not known.",
            4,
        ),
        (
            "null",
            |it| me(it, it.origin() == "null"),
            Some(NONE),
            "high",
            "Any site can read this answer with the person's cookies: it allows null with credentials.",
            5,
        ),
        (
            "begins as its own",
            |it| me(it, it.origin().starts_with("http://app.example.com")),
            Some(NONE),
            "high",
            "Another site can read this answer with the person's cookies: it allows http://app.example.com.{random}.example.net with credentials.",
            6,
        ),
        (
            "ends as its own",
            |it| me(it, it.origin().ends_with("example.com")),
            Some(NONE),
            "high",
            "Another site can read this answer with the person's cookies: it allows http://{random}example.com with credentials.",
            7,
        ),
        (
            "a dot that is any letter",
            |it| {
                let pattern = regex::Regex::new("^http://app.example.com$").unwrap();
                me(it, pattern.is_match(it.origin()))
            },
            Some(NONE),
            "high",
            "Another site can read this answer with the person's cookies: it allows http://appxexample.com with credentials.",
            8,
        ),
        (
            "each subdomain",
            |it| me(it, it.origin().ends_with(".example.com")),
            Some(NONE),
            "low",
            "A page on another subdomain can read this answer with the person's cookies: it allows http://{random}.example.com with credentials.",
            9,
        ),
        // The cookie goes to a page of the same site alone.
        ("any, and a cookie that stays", |it| me(it, true), Some(LAX), "low", HELD, 5),
        (
            "each subdomain, and a cookie that stays",
            |it| me(it, it.origin().ends_with(".example.com")),
            Some(LAX),
            "low",
            // It does go along from there, so there is nothing more to say.
            "A page on another subdomain can read this answer with the person's cookies: it allows http://{random}.example.com with credentials.",
            9,
        ),
        // The list of a page has another order, and a clock.
        (
            "an answer that changes by itself",
            |it| {
                let mut answer = me(it, true);
                if it.is_in() {
                    let body = format!(
                        r#"{{"id":1042,"email":"ada@example.com","plan":"team","time":"2026-12-29T10:00:{:02}Z"}}"#,
                        it.count
                    );
                    *answer.body_mut() = body.into();
                }
                answer
            },
            Some(NONE),
            "high",
            ANY,
            4,
        ),
        // Signed out it is a page to sign in on, with 200.
        (
            "a page to sign in on",
            |it| match it.is_in() {
                true => me(it, true),
                false => axum::response::Html("<title>Sign in</title><form><input type=password></form>").into_response(),
            },
            Some(NONE),
            "high",
            ANY,
            4,
        ),
    ];
    for (name, shop, set, severity, says, sent) in table {
        let site = Site::with(shop).await;
        let answer = site.tried("/api/me", &[("cookie", ADA)], set).await;
        let said = answer["says"].as_str().unwrap();
        assert!(matches(said, says), "{name}: {said}");
        let expected = json!(["found", severity, sent]);
        let found = json!([answer["came"], answer["severity"], answer["sent"]]);
        assert_eq!(found, expected, "{name}: {said}");
        let findings = site.findings().await;
        let [finding] = &findings[..] else {
            panic!("{name}: {} findings", findings.len());
        };
        assert_eq!(finding.id.to_string(), answer["finding"], "{name}");
        assert_eq!(finding.record_id.to_string(), answer["shown_by"], "{name}");
        assert!(finding.check.is_some(), "{name}: Retest cannot check it");
        assert!(!finding.detail.contains("ada@"), "{name}");
    }
}

/// The ways to be wrong.
#[tokio::test(flavor = "multi_thread")]
async fn it_finds_nothing_where_no_other_site_can() {
    const COUNT: &str = "None of 6 origins of another site is allowed.";
    const SAME: &str = "The answer is the same signed out.";
    const OWN: &str = "http://app.example.com";
    let table: [(&str, Shop, Option<&str>, &str, &str); 25] = [
        ("nothing is allowed", |it| me(it, false), Some(NONE), "not_found", COUNT),
        (
            "anybody, without credentials",
            |it| (headers(&[("access-control-allow-origin", "*")]), me(it, false)).into_response(),
            Some(NONE),
            "not_found",
            COUNT,
        ),
        // No browser takes the two together.
        (
            "anybody, with credentials",
            |it| (allowed("*", "true"), me(it, false)).into_response(),
            Some(NONE),
            "not_found",
            COUNT,
        ),
        (
            "the hosts of the company",
            |it| me(it, ["app.example.com", "www.example.com"].contains(&host_of(it.origin()))),
            Some(NONE),
            "not_found",
            COUNT,
        ),
        (
            "one partner",
            |it| (allowed("https://partner.example.org", "true"), me(it, false)).into_response(),
            Some(NONE),
            "not_found",
            COUNT,
        ),
        (
            "without credentials",
            |it| (allowed(it.origin(), "false"), me(it, false)).into_response(),
            Some(NONE),
            "not_found",
            COUNT,
        ),
        (
            "no word of credentials",
            |it| {
                let allows = headers(&[("access-control-allow-origin", it.origin())]);
                (allows, me(it, false)).into_response()
            },
            Some(NONE),
            "not_found",
            COUNT,
        ),
        // A proxy in front has one of its own, and a browser takes neither.
        (
            "the header is there twice",
            |it| {
                let mut answer = me(it, true);
                let more = "*".parse().unwrap();
                answer.headers_mut().append("access-control-allow-origin", more);
                answer
            },
            Some(NONE),
            "not_found",
            COUNT,
        ),
        (
            "data that all may see",
            |it| (allowed(it.origin(), "true"), r#"{"stores":["Leeds","York"]}"#).into_response(),
            Some(NONE),
            "not_found",
            SAME,
        ),
        // The cookie stays, and no subdomain is allowed.
        (
            "a cookie that is Lax",
            |it| me(it, it.origin().ends_with(".example.net")),
            Some(LAX),
            "not_found",
            "It allows http://{random}.example.net with credentials. The cookie sid is SameSite=Lax, so a browser does not send it from another site.",
        ),
        (
            "a cookie that is Strict",
            |it| me(it, it.origin().ends_with(".example.net")),
            Some("sid=3f9a8b7c6d5e4f3a2b1c; SameSite=Strict"),
            "not_found",
            "It allows http://{random}.example.net with credentials. The cookie sid is SameSite=Strict, so a browser does not send it from another site.",
        ),
        (
            "a cookie without a word of it",
            |it| me(it, it.origin().ends_with(".example.net")),
            Some("sid=3f9a8b7c6d5e4f3a2b1c; Path=/; Domain=example.com"),
            "not_found",
            "It allows http://{random}.example.net with credentials. The cookie sid has no SameSite, which Chrome takes as Lax, so a browser does not send it from another site.",
        ),
        (
            "a cookie of each site apart",
            |it| me(it, it.origin().ends_with(".example.net")),
            Some("sid=3f9a8b7c6d5e4f3a2b1c; SameSite=None; Secure; Partitioned"),
            "not_found",
            "It allows http://{random}.example.net with credentials. The cookie sid is Partitioned, so a browser does not send it from another site.",
        ),
        // The origin is allowed on each answer, the data is not for it.
        (
            "it looks where a request comes from",
            |it| match it.header("sec-fetch-site") {
                "cross-site" => (allowed(it.origin(), "true"), StatusCode::FORBIDDEN).into_response(),
                _ => me(it, true),
            },
            Some(NONE),
            "unclear",
            "It allows http://{random}.example.net with credentials, and answers 403 there. It went without x-requested-with, which a page of another site does not send by itself.",
        ),
        (
            "a header of the app",
            |it| match it.header("x-requested-with") {
                "" => (allowed(it.origin(), "true"), StatusCode::BAD_REQUEST).into_response(),
                _ => me(it, true),
            },
            Some(NONE),
            "unclear",
            "It allows http://{random}.example.net with credentials, and answers 400 there. It went without x-requested-with, which a page of another site does not send by itself.",
        ),
        (
            "the origin gets an empty answer",
            |it| match it.origin() {
                "" | OWN => me(it, true),
                origin => (allowed(origin, "true"), r#"{"id":null,"email":null,"plan":null}"#).into_response(),
            },
            Some(NONE),
            "unclear",
            "It allows http://{random}.example.net with credentials, and gives another answer there. It went without x-requested-with, which a page of another site does not send by itself.",
        ),
        // Who asked is not to be told by it.
        (
            "it says another thing each time",
            |it| {
                let body = format!(r#"{{"word":"{}"}}"#, ["pear", "plum", "fig", "lime", "kiwi", "date", "melon"][it.count % 7]);
                (allowed(it.origin(), "true"), body).into_response()
            },
            Some(NONE),
            "unclear",
            "It allows http://{random}.example.net with credentials. Signed out: The answer says nothing.",
        ),
        (
            "the session has ended",
            |it| (allowed(it.origin(), "true"), StatusCode::UNAUTHORIZED).into_response(),
            Some(NONE),
            "unclear",
            "Looks signed out.",
        ),
        (
            "the session ends meanwhile",
            |it| match it.count {
                0..=2 => me(it, true),
                _ => StatusCode::UNAUTHORIZED.into_response(),
            },
            Some(NONE),
            "unclear",
            "Looks signed out.",
        ),
        (
            "an error of the server",
            |_| StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            Some(NONE),
            "unclear",
            "The owner gets 500.",
        ),
        (
            "it is asked too often",
            |it| match it.count {
                0..=1 => me(it, true),
                _ => StatusCode::TOO_MANY_REQUESTS.into_response(),
            },
            Some(NONE),
            "unclear",
            "Stopped: the server answers 429.",
        ),
        (
            "it has no more room",
            |it| match it.count {
                0 => me(it, true),
                _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            },
            Some(NONE),
            "unclear",
            "Stopped: the server answers 503.",
        ),
        // An outage is no refusal.
        (
            "it fails signed out",
            |it| match it.is_in() {
                true => me(it, true),
                false => StatusCode::BAD_GATEWAY.into_response(),
            },
            Some(NONE),
            "unclear",
            "It allows http://{random}.example.net with credentials. Signed out the answer is 502.",
        ),
        // It opens a page for all, with the name of who is signed in.
        (
            "nearly the same signed out",
            |it| {
                let name = if it.is_in() { "Ada" } else { "Guest" };
                let rest = "A long page about the shop and all that is in it. ".repeat(40);
                let page = axum::response::Html(format!("<p>Hello {name}</p><p>{rest}</p>"));
                let mut answer = page.into_response();
                if !it.origin().is_empty() {
                    answer.headers_mut().extend(allowed(it.origin(), "true"));
                }
                answer
            },
            Some(NONE),
            "unclear",
            "It allows http://{random}.example.net with credentials. Signed out: Nearly the same.",
        ),
        (
            "it does not know the path of the token",
            |it| match it.path.contains("csrf_token=") {
                true => me(it, true),
                false => (allowed(it.origin(), "true"), StatusCode::FORBIDDEN).into_response(),
            },
            Some(NONE),
            "unclear",
            "It allows http://{random}.example.net with credentials, and answers 403 there. It went without x-requested-with, csrf_token, which a page of another site does not send by itself.",
        ),
    ];
    let mut wrong = Vec::new();
    for (name, shop, set, came, says) in table {
        let site = Site::with(shop).await;
        let sent = [
            ("cookie", ADA),
            ("origin", OWN),
            ("x-requested-with", "XMLHttpRequest"),
            ("sec-fetch-site", "same-origin"),
        ];
        let path = match name.contains("token") {
            true => "/api/me?csrf_token=9f8e7d6c",
            false => "/api/me",
        };
        let answer = site.tried(path, &sent, set).await;
        let said = answer["says"].as_str().unwrap();
        if !matches(said, says) || answer["came"] != came {
            wrong.push(format!("{name}: {}: {said}", answer["came"]));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What is no use to a page of another site is refused before anything goes out.
#[tokio::test(flavor = "multi_thread")]
async fn it_is_for_a_request_that_a_browser_signs_in() {
    let site = Site::with(|it| me(it, true)).await;
    let bearer = "Bearer 3f9a8b7c6d5e4f3a2b1c";
    let by_header = |name: &str| {
        format!(
            "This request signs in by its {name} header, which a browser does not send by itself."
        )
    };
    let none = "This request has no cookie that signs in.";
    for (sent, says) in [
        (vec![("authorization", bearer)], by_header("authorization")),
        // Only a count of visits is beside it.
        (
            vec![("authorization", bearer), ("cookie", "_ga=GA1.2.3.4")],
            by_header("authorization"),
        ),
        (
            vec![("x-api-key", "3f9a8b7c6d5e4f3a2b1c")],
            by_header("x-api-key"),
        ),
        (
            vec![("authorization", "Basic YWRhOnB3")],
            "This request signs in by Basic, which this check does not try.".to_string(),
        ),
        (vec![], none.to_string()),
        (vec![("cookie", "_ga=GA1.2.3.4")], none.to_string()),
    ] {
        let id = site.captured("/api/me", &sent, None).await;
        for preview in [true, false] {
            assert_eq!(site.asked(id, preview).await, Err(says.clone()), "{sent:?}");
        }
    }
    let id = site.captured("/api/me", &[("cookie", ADA)], None).await;
    let session = &site.app.session;
    for (method, status) in [("POST", 200), ("HEAD", 200), ("GET", 302), ("GET", 403)] {
        let mut record = session.store.get(id).await.unwrap();
        (record.id, record.method, record.status) =
            (Uuid::new_v4(), method.to_string(), Some(status));
        let id = record.id;
        session.store.insert(record).await;
        let why = "This is for a GET that got its answer.".to_string();
        assert_eq!(site.asked(id, false).await, Err(why), "{method} {status}");
    }
    let update = RuntimeSettingsUpdate {
        scope_patterns: Some(vec!["*.example.org".to_string()]),
        ..Default::default()
    };
    session.runtime.update(update).await.unwrap();
    let outside = "app.example.com is outside Scope.".to_string();
    assert_eq!(site.asked(id, false).await, Err(outside));
    assert!(site.app.sent().await.is_empty());
}

/// As a browser sends it: what the app adds by itself stays away, and so does
/// what nobody else knows.
#[test]
fn the_request_of_a_page_of_another_site() {
    let request = |path: &str, sent: &[(&'static str, &str)]| {
        let mut asks = EditableRequest {
            scheme: "https".to_string(),
            host: HOST.to_string(),
            method: "GET".to_string(),
            path: path.to_string(),
            headers: Vec::new(),
            body: String::new(),
            body_encoding: Default::default(),
            preview_truncated: false,
        };
        asks.headers = MessageRecord::from_headers_and_body(&headers(sent), &[], 0).headers;
        asks
    };
    let from = |value: &str, is_same_site| Origin {
        whose: Whose::Anybody,
        value: value.to_string(),
        is_same_site,
    };
    let sent = [
        ("host", HOST),
        ("user-agent", "Mozilla/5.0"),
        ("accept", "application/json"),
        ("sec-ch-ua-platform", "\"macOS\""),
        ("authorization", "Bearer 3f9a8b7c6d5e4f3a2b1c"),
        ("x-csrf-token", "9f8e7d6c5b4a"),
        ("content-type", "application/json"),
        ("origin", "https://app.example.com"),
        ("referer", "https://app.example.com/account?tab=2"),
        ("sec-fetch-site", "same-origin"),
        ("cookie", "sid=1; theme=dark"),
    ];
    let path = "/api/me?csrf=9f8e7d6c&id=7&access_token=3f9a8b7c6d5e4f3a2b1c&u=0b0e7f9e-6d0f-4d25-9a39-0a7b1c1b2d3e";
    let (went, without) = sent_from(
        &request(path, &sent),
        &from("https://k.example.net", false),
        |_| true,
    );
    assert_eq!(
        went.path,
        "/api/me?id=7&u=0b0e7f9e-6d0f-4d25-9a39-0a7b1c1b2d3e"
    );
    assert_eq!(
        without,
        ["authorization", "x-csrf-token", "csrf", "access_token"]
    );
    let lines = |request: &EditableRequest| {
        let line = |it: &HeaderRecord| format!("{}: {}", it.name.to_lowercase(), it.value);
        request.headers.iter().map(line).collect::<Vec<_>>()
    };
    let expected = [
        "host: app.example.com",
        "user-agent: Mozilla/5.0",
        "accept: application/json",
        "sec-ch-ua-platform: \"macOS\"",
        "cookie: sid=1; theme=dark",
        "origin: https://k.example.net",
        "referer: https://k.example.net/",
        "sec-fetch-site: cross-site",
        "sec-fetch-mode: cors",
        "sec-fetch-dest: empty",
    ];
    assert_eq!(lines(&went), expected);
    // A cookie that stays, and a frame that has no address to name.
    let (went, _) = sent_from(&request("/", &sent), &from("null", false), |name| {
        name != "sid"
    });
    let all = lines(&went);
    assert!(
        all.contains(&"cookie: theme=dark".to_string())
            && all.contains(&"origin: null".to_string())
    );
    assert!(!all.iter().any(|it| it.starts_with("referer")), "{all:?}");
    // Over http a browser says nothing of the site.
    let mut plain = request("/", &sent[..1]);
    plain.scheme = "http".to_string();
    let (went, without) = sent_from(&plain, &from("http://k.example.com", true), |_| true);
    assert_eq!(went.path, "/");
    assert!(without.is_empty() && !lines(&went).iter().any(|it| it.starts_with("sec-")));
    let (went, _) = sent_from(
        &request("/", &sent),
        &from("https://k.example.com", true),
        |_| true,
    );
    assert!(lines(&went).contains(&"sec-fetch-site: same-site".to_string()));
}

/// Of several cookies the one that signs in decides, wherever it was set.
#[tokio::test(flavor = "multi_thread")]
async fn which_cookie_has_to_go_along() {
    let site = Site::with(|it| me(it, true)).await;
    // One that signs in too, and goes along by itself.
    let second = "auth=9c8b7a6d5e4f3a2b1c0d";
    let both = format!("{ADA}; {second}; theme=dark");
    let set = "auth=9c8b7a6d5e4f3a2b1c0d; SameSite=None; Secure";
    site.captured("/login", &[], Some(LAX)).await;
    site.captured("/login/step2", &[], Some(set)).await;
    // Of another host, a later one with another value, and one that ends it.
    let other = "sid=3f9a8b7c6d5e4f3a2b1c; SameSite=None; Secure; Domain=shop.example.com";
    site.captured("/other", &[], Some(other)).await;
    site.captured(
        "/later",
        &[],
        Some("sid=other5e4f3a2b1c; SameSite=None; Secure"),
    )
    .await;
    site.captured("/logout", &[], Some("sid=; SameSite=None; Max-Age=0"))
        .await;
    let id = site.captured("/api/me", &[("cookie", &both)], None).await;
    let asks = site
        .app
        .session
        .store
        .get(id)
        .await
        .unwrap()
        .editable_request();
    let found = cookies(&site.app.session, &asks).await;
    let found: Vec<_> = found
        .iter()
        .map(|it| (&*it.name, it.signs_in, it.goes.clone()))
        .collect();
    let expected = [
        ("sid", true, Goes::Held("is SameSite=Lax")),
        ("auth", true, Goes::Along),
        ("theme", false, Goes::Unknown),
    ];
    assert_eq!(found, expected);
    // The app wants the one that stays.
    let answer = site.asked(id, false).await.unwrap();
    assert_eq!(answer["severity"], "low", "{answer}");
    let without = site.app.sent().await;
    let has = |it: &TransactionRecord| {
        it.request
            .header_value("cookie")
            .unwrap_or_default()
            .to_string()
    };
    assert!(without
        .iter()
        .any(|(it, _)| has(it) == "auth=9c8b7a6d5e4f3a2b1c0d; theme=dark"));

    // Here the other one is enough.
    let site = Site::with(|it| {
        let is_in = it.header("cookie").contains("auth=9c8b7a6d5e4f3a2b1c0d");
        let allows = allowed(it.origin(), "true");
        match is_in {
            true => (allows, r#"{"id":1042,"email":"ada@example.com"}"#).into_response(),
            false => StatusCode::UNAUTHORIZED.into_response(),
        }
    })
    .await;
    site.captured("/login", &[], Some(LAX)).await;
    site.captured("/login/step2", &[], Some(set)).await;
    let id = site.captured("/api/me", &[("cookie", &both)], None).await;
    let answer = site.asked(id, false).await.unwrap();
    assert_eq!(
        (&answer["severity"], &answer["sent"]),
        (&json!("high"), &json!(5)),
        "{answer}"
    );
}

/// The passive scan sees the same header in the rows of the check, and says
/// nothing more of it, also after a rescan.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_leaves_one_finding_and_a_retest_reads_it() {
    let site = Site::with(|it| me(it, true)).await;
    let first = site.tried("/api/me", &[("cookie", ADA)], Some(NONE)).await;
    let all = || async { site.app.session.scanner.snapshot(None).await };
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        assert!(!all().await.iter().any(|it| it.category == "cors"));
    }
    let [finding] = &site.findings().await[..] else {
        panic!("one finding");
    };
    let check = finding.check.as_ref().unwrap();
    let origin = finding
        .evidence
        .strip_prefix("Access-Control-Allow-Origin: ")
        .unwrap();
    let header = |name: &str, value: &str| Shows::Header {
        name: name.to_string(),
        value: value.to_string(),
    };
    let expected = [
        Shows::Status(200),
        header("Access-Control-Allow-Origin", origin),
        header("Access-Control-Allow-Credentials", "true"),
    ];
    assert_eq!(check.shows, expected);
    // The same again is the same finding, by another origin.
    let id = site
        .captured("/api/me", &[("cookie", ADA)], Some(NONE))
        .await;
    let again = site.asked(id, false).await.unwrap();
    assert_eq!(again["finding"], first["finding"]);
    assert_eq!(site.findings().await.len(), 1);
}
