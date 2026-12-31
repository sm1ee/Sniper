use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde_json::json;

use super::{
    super::tests::{from_before, with_a_newer_one, App, ADA},
    *,
};
use crate::{
    model::{MessageRecord, OTHER_SITE_NOTE},
    proxy::{send_handshake, SentFrom},
    runtime::RuntimeSettingsUpdate,
    upstream_proxy::ConnectElsewhere,
};

pub(super) const HOST: &str = "app.example.com";
pub(super) const NONE: &str = "sid=3f9a8b7c6d5e4f3a2b1c; Path=/; Secure; HttpOnly; SameSite=None";
pub(super) const LAX: &str = "sid=3f9a8b7c6d5e4f3a2b1c; Path=/; SameSite=Lax";

/// What a server gets, how many came before it, and whether it is after the
/// change that a test makes to the server.
struct Asked<'a> {
    headers: &'a HeaderMap,
    path: &'a str,
    count: usize,
    later: bool,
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

pub(super) fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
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

/// What a server sends by itself behind its 101, and whether it hangs up then
/// without a word.
#[derive(Clone, Default)]
struct Speaks {
    frames: Vec<u8>,
    hangs_up: bool,
    /// What it says after a while.
    later: Option<(u64, Vec<u8>)>,
}

impl Speaks {
    async fn to(self, request: axum::extract::Request) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let stream = hyper::upgrade::on(request).await.unwrap();
        let mut stream = hyper_util::rt::TokioIo::new(stream);
        // Who has heard enough hangs up before the end of a long one.
        let _ = stream.write_all(&self.frames).await;
        if let Some((after, frames)) = &self.later {
            tokio::time::sleep(std::time::Duration::from_millis(*after)).await;
            let _ = stream.write_all(frames).await;
        }
        if !self.hangs_up {
            // As long as the other side is there.
            let _ = stream.read_to_end(&mut Vec::new()).await;
        }
    }

    /// A WebSocket that opens, for who may, and speaks.
    fn on(self, asked: &Asked) -> Response {
        let mut answer = socket(asked, true);
        answer.extensions_mut().insert(self);
        answer
    }
}

/// A short message.
fn said(text: &str) -> Speaks {
    let head = [0x81, u8::try_from(text.len()).unwrap()];
    assert!(head[1] < 126);
    Speaks {
        frames: [&head, text.as_bytes()].concat(),
        ..Speaks::default()
    }
}

/// The beginning of a message of 5 MB, in one frame.
fn begun(text: &str, length: usize) -> Speaks {
    let whole: u64 = 5 << 20;
    let mut text = text.repeat(length / text.len() + 1);
    text.truncate(length);
    Speaks {
        frames: [&[0x81, 127][..], &whole.to_be_bytes(), text.as_bytes()].concat(),
        ..Speaks::default()
    }
}

/// A close with its code.
fn closed(code: u16) -> Speaks {
    let frames = [&[0x88, 6][..], &code.to_be_bytes(), b"wait"].concat();
    Speaks {
        frames,
        ..Speaks::default()
    }
}

struct Site {
    app: App,
    shop: Shop,
    later: Arc<AtomicBool>,
}

impl Site {
    /// A site at app.example.com, which is led to this server.
    async fn with(shop: Shop) -> Self {
        let count = Arc::new(AtomicUsize::new(0));
        let later = Arc::new(AtomicBool::new(false));
        let is_later = Arc::clone(&later);
        let router = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let count = count.fetch_add(1, Ordering::SeqCst);
            let later = is_later.load(Ordering::SeqCst);
            async move {
                let answer = shop(&Asked {
                    headers: request.headers(),
                    path: request.uri().path_and_query().map_or("/", |it| it.as_str()),
                    count,
                    later,
                });
                if answer.status() == StatusCode::SWITCHING_PROTOCOLS {
                    let speaks = answer.extensions().get::<Speaks>().cloned();
                    tokio::spawn(speaks.unwrap_or_default().to(request));
                }
                answer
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
        Self { app, shop, later }
    }

    /// Puts a request of a browser in History, with the cookie that its answer
    /// sets.
    async fn captured(&self, path: &str, sent: &[(&'static str, &str)], set: Option<&str>) -> Uuid {
        let sent = headers(sent);
        let asked = Asked {
            headers: &sent,
            path,
            count: 0,
            later: false,
        };
        let (mut answer, body) = (self.shop)(&asked).into_parts();
        if let Some(set) = set {
            answer.headers.insert("set-cookie", set.parse().unwrap());
        }
        let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
        let message = |headers: &HeaderMap, body: &[u8]| {
            MessageRecord::from_headers_and_body(headers, body, body.len())
        };
        let record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "http".to_string(),
            HOST.to_string(),
            path.to_string(),
            Some(if answer.status == 101 { 101 } else { 200 }),
            1,
            message(&sent, &[]),
            Some(message(&answer.headers, &body)),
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
            ask_only: false,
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

    /// What Retest says of a finding.
    async fn retested(&self, finding: Uuid) -> Value {
        let routes = crate::recheck::routes().with_state(Arc::clone(&self.app.state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, routes).await });
        let session = self.app.session.id();
        let url = format!("http://{at}/api/findings/{finding}/retest?session_id={session}");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let answer = client.post(url).send().await.unwrap().text().await.unwrap();
        serde_json::from_str(&answer).unwrap_or(Value::String(answer))
    }

    async fn findings(&self) -> Vec<ScannerFinding> {
        let all = self.app.session.scanner.snapshot(None).await;
        let ours = |it: &ScannerFinding| it.category == OTHER_SITE;
        all.into_iter().filter(ours).collect()
    }
}

/// `{random}` stands for a name that nobody can guess.
pub(super) fn matches(says: &str, pattern: &str) -> bool {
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
    let table: [(&str, Shop, Option<&str>, &str, &str, usize); 13] = [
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
        // A gateway allows whoever asks, and the app behind it does not.
        (
            "a gateway, and an app that lets one through",
            |it| match it.is_in() && ["", "http://app.example.com"].iter().any(|own| it.origin() == *own) || it.origin().starts_with("http://app.example.com.") {
                true => me(it, true),
                false => (StatusCode::FORBIDDEN, allowed(it.origin(), "true"), "{}").into_response(),
            },
            Some(NONE),
            "high",
            "Another site can read this answer with the person's cookies: it allows http://app.example.com.{random}.example.net with credentials.",
            6,
        ),
        (
            "a guest for all but one",
            |it| match it.is_in() && !["", "http://app.example.com", "null"].contains(&it.origin()) {
                true => (allowed(it.origin(), "true"), r#"{"id":0,"email":"","plan":""}"#).into_response(),
                false => me(it, true),
            },
            Some(NONE),
            "high",
            "Any site can read this answer with the person's cookies: it allows null with credentials.",
            6,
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
            5,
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
    let table: [(&str, Shop, Option<&str>, &str, &str); 26] = [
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
                "cross-site" | "same-site" => (allowed(it.origin(), "true"), StatusCode::FORBIDDEN).into_response(),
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
                let body = format!(r#"{{"word":"{}"}}"#, "pear ".repeat(it.count + 1));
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
            "it ends before an origin is tried",
            |it| match it.count {
                0..=1 => me(it, true),
                _ => StatusCode::UNAUTHORIZED.into_response(),
            },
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
    for (method, status) in [("POST", 302), ("HEAD", 200), ("GET", 302), ("GET", 403)] {
        let mut record = session.store.get(id).await.unwrap();
        (record.id, record.method, record.status) =
            (Uuid::new_v4(), method.to_string(), Some(status));
        let id = record.id;
        session.store.insert(record).await;
        let why = "This is for a GET, POST, PUT, PATCH, DELETE or a WebSocket that got its answer.";
        let why = why.to_string();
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
        How::Reads,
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
    let (went, _) = sent_from(
        &request("/", &sent),
        How::Reads,
        &from("null", false),
        |name| name != "sid",
    );
    let all = lines(&went);
    assert!(
        all.contains(&"cookie: theme=dark".to_string())
            && all.contains(&"origin: null".to_string())
    );
    assert!(!all.iter().any(|it| it.starts_with("referer")), "{all:?}");
    // Over http a browser says nothing of the site.
    let mut plain = request("/", &sent[..1]);
    plain.scheme = "http".to_string();
    let (went, without) = sent_from(
        &plain,
        How::Reads,
        &from("http://k.example.com", true),
        |_| true,
    );
    assert_eq!(went.path, "/");
    assert!(without.is_empty() && !lines(&went).iter().any(|it| it.starts_with("sec-")));
    let (went, _) = sent_from(
        &request("/", &sent),
        How::Reads,
        &from("https://k.example.com", true),
        |_| true,
    );
    assert!(lines(&went).contains(&"sec-fetch-site: same-site".to_string()));
    // A script has no origin, and calls what the page says.
    let path = "/me.js?callback=k3f9a8b7c6d5e4f3a2b1c0d9e8";
    let from = from("https://k.example.net", false);
    let (went, _) = sent_from(&request(path, &sent), How::Runs, &from, |_| true);
    let expected = [
        "referer: https://k.example.net/",
        "sec-fetch-site: cross-site",
        "sec-fetch-mode: no-cors",
        "sec-fetch-dest: script",
    ];
    assert_eq!(
        (&*went.path, &lines(&went)[5..]),
        (path, &expected.map(String::from)[..])
    );
}

#[test]
fn what_a_page_gets_by_a_script() {
    use Script::*;
    let (calls, sets) = (
        |it: &str| Some(Calls(it.into())),
        |it: &str| Some(Sets(it.into())),
    );
    for (body, expected) in [
        ("onSession({\"id\":1})", calls("onSession")),
        ("/**/ typeof cb === 'function' && cb([1]);", calls("cb")),
        (
            "\u{feff}// made at noon\nshop.api.done( {id:1} );",
            calls("shop.api.done"),
        ),
        ("var user = {\"id\":1};", sets("user")),
        (
            "\"use strict\";\nwindow.__USER__={id:1}",
            sets("window.__USER__"),
        ),
        ("/* a\n b */ const me = JSON.parse('{}')", sets("me")),
        ("window[\"me\"] = [1]", sets("window[\"me\"]")),
        ("token = 'abc'", sets("token")),
        // It has nothing in it, or is no script at all.
        ("onSession(null)", None),
        ("onSession()", None),
        ("{\"id\":1}", None),
        ("[{\"id\":1}]", None),
        (")]}',\n{\"id\":1}", None),
        ("for(;;);{\"id\":1}", None),
        ("<p>user = [1]</p>", None),
        ("Hello Ada (you)", None),
        // Nothing gets out of a function.
        ("(function(){var user={id:1}})()", None),
        ("import {a} from './a.js'", None),
        ("", None),
    ] {
        assert_eq!(Script::of(body), expected, "{body}");
    }
}

/// A script with the session, for who is signed in.
fn session(asked: &Asked, kind: &str, more: &[(&'static str, &str)]) -> Response {
    let mut all = headers(more);
    all.insert("content-type", kind.parse().unwrap());
    let body = match asked.is_in() {
        true => r#"/**/onSession({"id":1042,"email":"ada@example.com"});"#,
        false => "/**/onSession(null);",
    };
    (all, body).into_response()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_with_the_data_of_the_person() {
    const JS: &str = "text/javascript";
    const COUNT: &str = "None of 6 origins of another site is allowed.";
    let calls =
        "Any site can read this answer with the person's cookies: as a script it calls onSession.";
    let lax = " The cookie sid is SameSite=Lax, so a browser does not send it from another site.";
    let below = calls.replace("Any site", "A page on another subdomain") + lax;
    let table: [(&str, Shop, &str, Option<&str>, &str); 14] = [
        (
            "it calls a function",
            |it| session(it, JS, &[]),
            NONE,
            Some("high"),
            calls,
        ),
        (
            "a cookie that stays",
            |it| session(it, JS, &[]),
            LAX,
            Some("low"),
            &below,
        ),
        // Chrome runs what does not say that it is something else.
        (
            "a type that is no script",
            |it| session(it, "application/json", &[]),
            NONE,
            Some("high"),
            calls,
        ),
        (
            "it leaves a value",
            |it| match it.is_in() {
                true => "var user = {\"email\":\"ada@example.com\"};".into_response(),
                false => "var user = {\"email\":\"\"};".into_response(),
            },
            NONE,
            Some("high"),
            "Any site can read this answer with the person's cookies: as a script it sets user.",
        ),
        (
            "a number of the moment before the data",
            |it| {
                let mail = if it.is_in() { "ada@example.com" } else { "" };
                let (at, count) = ("var user = {\"at\":", 7001 + it.count);
                format!("{at}{count},\"email\":\"{mail}\"}};").into_response()
            },
            NONE,
            Some("high"),
            "Any site can read this answer with the person's cookies: as a script it sets user.",
        ),
        // A page can say that its requests have no Referer.
        (
            "it lets one through that does not say where it comes from",
            |it| match it.header("referer") {
                "" | "http://app.example.com/" => session(it, JS, &[]),
                _ => StatusCode::FORBIDDEN.into_response(),
            },
            NONE,
            Some("high"),
            calls,
        ),
        // The ways to be wrong.
        (
            "a script that all may see",
            |_| "var shop = {\"stores\":[\"Leeds\"]};".into_response(),
            NONE,
            None,
            "The answer is the same signed out.",
        ),
        (
            "a type that a browser does not run",
            |it| {
                session(
                    it,
                    "application/json",
                    &[("x-content-type-options", "nosniff")],
                )
            },
            NONE,
            None,
            COUNT,
        ),
        (
            "a script of the same origin alone",
            |it| session(it, JS, &[("cross-origin-resource-policy", "same-origin")]),
            NONE,
            None,
            COUNT,
        ),
        (
            "a script of the same site alone",
            |it| session(it, JS, &[("cross-origin-resource-policy", "same-site")]),
            NONE,
            None,
            COUNT,
        ),
        (
            "it looks where a request comes from",
            |it| match it.header("referer") {
                "http://app.example.com/" => session(it, JS, &[]),
                _ => StatusCode::FORBIDDEN.into_response(),
            },
            NONE,
            None,
            COUNT,
        ),
        (
            "another site gets what nobody gets",
            |it| match it.is_in() && it.header("referer") == "http://app.example.com/" {
                true => "var user = {\"email\":\"ada@example.com\"};".into_response(),
                false => "var user = {\"email\":\"\"};".into_response(),
            },
            NONE,
            None,
            COUNT,
        ),
        (
            "another site gets somebody else",
            |it| match it.header("referer") {
                "http://app.example.com/" => session(it, JS, &[]),
                _ => "onSession({\"id\":0,\"email\":\"\"})".into_response(),
            },
            NONE,
            None,
            "As a script it calls onSession, and gives another answer there.",
        ),
        // The data goes to the function of a page, and no page gets JSON so.
        ("it is no script", |it| me(it, false), NONE, None, COUNT),
    ];
    let mut wrong = Vec::new();
    for (name, shop, set, severity, says) in table {
        let site = Site::with(shop).await;
        let sent = [("cookie", ADA), ("referer", "http://app.example.com/")];
        let answer = site
            .tried("/session.js?callback=onSession", &sent, Some(set))
            .await;
        let said = answer["says"].as_str().unwrap();
        if said != says || answer["severity"].as_str() != severity {
            wrong.push(format!("{name}: {}: {said}", answer["severity"]));
        }
        for finding in site.findings().await {
            let check = finding.check.expect("Retest can check it");
            let [Shows::Text(text)] = &check.shows[..] else {
                panic!("{name}: {:?}", check.shows);
            };
            assert!(
                !text.is_empty() && finding.evidence == *text,
                "{name}: {text}"
            );
            let checked = site.retested(finding.id).await;
            assert_eq!(checked["result"], "still_there", "{name}: {checked}");
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// One that begins with something else than its data was called safe, by its origins.
#[tokio::test(flavor = "multi_thread")]
async fn a_script_that_was_not_tried_as_one_is_told() {
    fn gives(asked: &Asked, kind: &str, more: &[(&'static str, &str)]) -> Response {
        let mut all = headers(more);
        all.insert("content-type", kind.parse().unwrap());
        let body = match asked.is_in() {
            true => r#"var isLoggedIn = true; var user = {"email":"ada@example.com"};"#,
            false => r#"var isLoggedIn = false; var user = {"email":""};"#,
        };
        (all, body).into_response()
    }
    const COUNT: &str = "None of 6 origins of another site is allowed.";
    const UNTRIED: &str = "None of 6 origins of another site is allowed. It is a script, which a \
                           page of any site can run, and what such a page gets by that was not \
                           tried.";
    let js: Shop = |it| gives(it, "application/javascript; charset=utf-8", &[]);
    let table: [(&str, Shop, Option<&str>, &str); 7] = [
        ("its cookie goes along", js, Some(NONE), UNTRIED),
        ("nothing says how the cookie was set", js, None, UNTRIED),
        (
            "a script needs no more than its type",
            |it| {
                gives(
                    it,
                    "text/javascript",
                    &[("x-content-type-options", "nosniff")],
                )
            },
            Some(NONE),
            UNTRIED,
        ),
        // No page of another site has the data then.
        ("a cookie that stays", js, Some(LAX), COUNT),
        (
            "a script of the same origin alone",
            |it| {
                gives(
                    it,
                    "text/javascript",
                    &[("cross-origin-resource-policy", "same-origin")],
                )
            },
            Some(NONE),
            COUNT,
        ),
        (
            "a page",
            |it| gives(it, "text/html", &[]),
            Some(NONE),
            COUNT,
        ),
        ("it is no script", |it| me(it, false), Some(NONE), COUNT),
    ];
    for (name, shop, set, says) in table {
        let site = Site::with(shop).await;
        let answer = site.tried("/session.js", &[("cookie", ADA)], set).await;
        let came = if says == COUNT {
            "not_found"
        } else {
            "unclear"
        };
        assert_eq!(
            (&answer["says"], &answer["came"]),
            (&json!(says), &json!(came)),
            "{name}"
        );
        // The answer to the request as it is has the script.
        assert_eq!(answer["shown_by"].is_string(), came == "unclear", "{name}");
        assert!(site.findings().await.is_empty(), "{name}");
    }
}

/// The agent reads the evidence, and Sniper hides a token from it by the name
/// beside it: a value alone would go through.
#[tokio::test(flavor = "multi_thread")]
async fn the_evidence_of_a_script_is_a_name() {
    fn gives(asked: &Asked, data: &str, nobody: &str) -> Response {
        let body = if asked.is_in() { data } else { nobody };
        ([("content-type", "text/javascript")], body.to_string()).into_response()
    }
    let table: [(&str, Shop, &str); 7] = [
        (
            "a token alone",
            |it| {
                gives(
                    it,
                    "window.__TOKEN__ = \"Qm7Zt2Kx9Lp4Wv8Rb3Ns6Yd1\";",
                    "window.__TOKEN__ = \"\";",
                )
            },
            "window.__TOKEN__",
        ),
        (
            "the cookie itself",
            |it| gives(it, "var sid = \"3f9a8b7c6d5e4f3a2b1c\";", "var sid = \"\";"),
            "sid",
        ),
        (
            "a password in a list",
            |it| gives(it, "onSession([\"ada\",\"hunter2\"])", "onSession([])"),
            "onSession",
        ),
        (
            "a password in a field",
            |it| {
                gives(
                    it,
                    "onSession({\"v\":1,\"password\":\"hunter2\"})",
                    "onSession({\"v\":1,\"password\":\"\"})",
                )
            },
            "\"password\":",
        ),
        (
            "fields without quotes",
            |it| {
                gives(
                    it,
                    "var user = {at: 'home', id: 1042, name: 'ada'};",
                    "var user = {at: 'home', id: 0, name: ''};",
                )
            },
            "id:",
        ),
        (
            "an address",
            |it| {
                gives(
                    it,
                    "onSession([\"https://example.com/k/Qm7Zt2Kx9Lp4\"])",
                    "onSession([\"https://example.com/\"])",
                )
            },
            "onSession",
        ),
        (
            "fields that nobody gets",
            |it| {
                gives(
                    it,
                    "onSession({\"user\":{\"id\":1042}})",
                    "onSession({\"error\":\"sign in\"})",
                )
            },
            "\"user\":",
        ),
    ];
    let mut wrong = Vec::new();
    for (name, shop, evidence) in table {
        let site = Site::with(shop).await;
        let answer = site
            .tried("/session.js", &[("cookie", ADA)], Some(NONE))
            .await;
        assert_eq!(answer["came"], "found", "{name}: {answer}");
        let finding = site.findings().await.remove(0);
        let shows = finding.check.map(|it| it.shows).unwrap_or_default();
        if finding.evidence != evidence || shows != [Shows::Text(evidence.to_string())] {
            wrong.push(format!("{name}: {}, {shows:?}", finding.evidence));
        }
        let checked = site.retested(finding.id).await;
        if checked["result"] != "still_there" {
            wrong.push(format!("{name}: {checked}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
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

/// A name does not say whether the app needs a cookie: the answer without the
/// ones that stay does.
#[tokio::test(flavor = "multi_thread")]
async fn a_cookie_that_the_app_needs_has_to_go_along_whatever_its_name() {
    /// The data for a request with all of these cookies.
    fn needs(asked: &Asked, all: &[&str]) -> Response {
        let sent = asked.header("cookie");
        let has = |it: &&str| sent.split("; ").any(|sent| sent == *it);
        let answer = match (all.iter().all(has), sent.contains(all[0])) {
            (true, _) => (StatusCode::OK, r#"{"id":1042,"email":"ada@example.com"}"#),
            (_, true) => (
                StatusCode::BAD_REQUEST,
                r#"{"error":"pick an organisation"}"#,
            ),
            _ => (StatusCode::UNAUTHORIZED, r#"{"error":"sign in"}"#),
        };
        (allowed(asked.origin(), "true"), answer).into_response()
    }
    const ORG: &str = "sid=3f9a8b7c6d5e4f3a2b1c; org=acme";
    const ALONG: &str = "org=acme; Secure; SameSite=None";
    const STAYS: &str = "org=acme; SameSite=Lax";
    const ANY: &str = "Any site can read this answer with the person's cookies: it allows http://{random}.example.net with credentials.";
    const BELOW: &str = "A page on another subdomain can read this answer with the person's cookies: it allows http://{random}.example.com with credentials.";
    let is_lax = |name: &str| {
        format!("{BELOW} The cookie {name} is SameSite=Lax, so a browser does not send it from another site.")
    };
    let is_unknown = |names: &str| {
        format!("{ANY} HTTP has no Set-Cookie of {names}, so whether a browser sends it from another site is not known.")
    };
    let table: [(&str, Shop, &str, &[&str], &str, String, usize); 8] = [
        (
            "a needed one that stays",
            |it| needs(it, &["sid=3f9a8b7c6d5e4f3a2b1c", "org=acme"]),
            ORG,
            &[NONE, STAYS],
            "low",
            is_lax("org"),
            6,
        ),
        (
            "the session under a plain name, beside the number of the person",
            |it| needs(it, &["s=17.ada"]),
            "s=17.ada; user_id=17",
            &[
                "s=17.ada; SameSite=Lax",
                "user_id=17; Secure; SameSite=None",
            ],
            "low",
            is_lax("s"),
            6,
        ),
        (
            "one that stays and that nobody asks for",
            |it| needs(it, &["sid=3f9a8b7c6d5e4f3a2b1c"]),
            "sid=3f9a8b7c6d5e4f3a2b1c; theme=dark",
            &[NONE, "theme=dark; SameSite=Lax"],
            "high",
            ANY.to_string(),
            5,
        ),
        (
            "both go along",
            |it| needs(it, &["sid=3f9a8b7c6d5e4f3a2b1c", "org=acme"]),
            ORG,
            &[NONE, ALONG],
            "high",
            ANY.to_string(),
            4,
        ),
        // The same data each time, and the second that it is.
        (
            "one that stays, beside a clock",
            |it| {
                let answer = needs(it, &["sid=3f9a8b7c6d5e4f3a2b1c"]);
                let body = format!(
                    r#"{{"id":1042,"email":"ada@example.com","at":{}}}"#,
                    Utc::now().timestamp()
                );
                match answer.status() {
                    StatusCode::OK => (allowed(it.origin(), "true"), body).into_response(),
                    _ => answer,
                }
            },
            "sid=3f9a8b7c6d5e4f3a2b1c; theme=dark",
            &[NONE, "theme=dark; SameSite=Lax"],
            "high",
            ANY.to_string(),
            0,
        ),
        // A script of the page can have set them, and Chrome takes those as Lax.
        (
            "nothing says how a needed one was set",
            |it| needs(it, &["sid=3f9a8b7c6d5e4f3a2b1c", "org=acme"]),
            "sid=3f9a8b7c6d5e4f3a2b1c; org=acme; theme=dark",
            &[NONE],
            "medium",
            is_unknown("org, theme"),
            5,
        ),
        (
            "the same, beside one that stays and is not needed",
            |it| needs(it, &["sid=3f9a8b7c6d5e4f3a2b1c", "org=acme"]),
            "sid=3f9a8b7c6d5e4f3a2b1c; org=acme; theme=dark",
            &[NONE, "theme=dark; SameSite=Lax"],
            "medium",
            is_unknown("org"),
            6,
        ),
        (
            "nothing says it of one that nobody asks for",
            |it| needs(it, &["sid=3f9a8b7c6d5e4f3a2b1c"]),
            "sid=3f9a8b7c6d5e4f3a2b1c; _ga=GA1.2.3.4",
            &[NONE],
            "high",
            ANY.to_string(),
            5,
        ),
    ];
    let mut wrong = Vec::new();
    for (name, shop, sent, set, severity, says, count) in table {
        let site = Site::with(shop).await;
        for set in set {
            site.captured("/login", &[], Some(set)).await;
        }
        let answer = site.tried("/api/me", &[("cookie", sent)], None).await;
        let said = answer["says"].as_str().unwrap();
        let is_right = matches(said, &says) && answer["severity"] == severity;
        // How many depends on when a second begins.
        if !is_right || count > 0 && answer["sent"] != count {
            let (severity, sent) = (&answer["severity"], &answer["sent"]);
            wrong.push(format!("{name}: {severity}, {sent} sent: {said}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The passive scan sees the same header in the rows of the check, and says
/// nothing more of it, also after a rescan.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_leaves_one_finding_and_a_retest_reads_it() {
    let site = Site::with(|it| me(it, true)).await;
    let first = site.tried("/api/me", &[("cookie", ADA)], Some(NONE)).await;
    let all = || async { site.app.session.scanner.snapshot(None).await };
    let nothing_twice = || async {
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            assert!(!all().await.iter().any(|it| it.category == "cors"));
        }
    };
    nothing_twice().await;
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
    let checked = site.retested(finding.id).await;
    assert_eq!(checked["result"], "still_there", "{checked}");
    nothing_twice().await;
    // The same again is the same finding, by another origin.
    let id = site
        .captured("/api/me", &[("cookie", ADA)], Some(NONE))
        .await;
    let again = site.asked(id, false).await.unwrap();
    assert_eq!(again["finding"], first["finding"]);
    assert_eq!(site.findings().await.len(), 1);
}

/// The load of a journal scans its rows once more. Neither those of the check are
/// to be told nor that of a Retest. What a page of the app sent is.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_after_a_crash_lists_no_origin_of_the_check() {
    let site = Site::with(|it| me(it, true)).await;
    site.tried("/api/me", &[("cookie", ADA)], Some(NONE)).await;
    let finding = site.findings().await.remove(0);
    let checked = site.retested(finding.id).await;
    assert_eq!(checked["result"], "still_there", "{checked}");
    let told = site.app.listed_after_a_crash("CORS").await;
    assert!(told.is_empty(), "{told:?}");
    let other = ("origin", "https://partner.example.org");
    site.captured("/api/orders", &[("cookie", ADA), other], None)
        .await;
    assert_eq!(site.app.listed_after_a_crash("CORS").await.len(), 1);
}

/// An older version saves the finding without the name of the person's own request.
/// A session that ended is no repair then either.
#[tokio::test(flavor = "multi_thread")]
async fn a_retest_without_the_own_request_calls_nothing_gone() {
    let site = Site::with(|it| match it.later && it.is_in() {
        true => (StatusCode::FORBIDDEN, r#"{"error":"no"}"#).into_response(),
        false => me(it, true),
    })
    .await;
    site.tried("/api/me", &[("cookie", ADA)], Some(NONE)).await;
    let mut finding = site.findings().await.remove(0);
    let id = finding.id;
    assert!(finding.check.as_mut().unwrap().signed_id.take().is_some());
    site.app.session.scanner.replace_all(vec![finding]).await;
    let told = site.retested(id).await;
    assert_eq!(told["says"], "Still there", "{told}");
    site.later.store(true, Ordering::SeqCst);
    let gone = "It did not show, but the request that tells a repair from the end of \
                your sign-in is gone. Run the check on this request again.";
    assert_eq!(site.retested(id).await, gone);
}

/// What HTTP says of a cookie can come later than the finding.
#[tokio::test(flavor = "multi_thread")]
async fn a_finding_has_what_is_known_of_the_cookie_now() {
    const SENT: [(&str, &str); 1] = [("cookie", "sid=3f9a8b7c6d5e4f3a2b1c; theme=dark")];
    let site = Site::with(|it| me(it, true)).await;
    let id = site.captured("/api/me", &SENT, None).await;
    let first = site.asked(id, false).await.unwrap();
    assert_eq!(first["severity"], "medium", "{first}");

    site.captured("/login", &[], Some(NONE)).await;
    let again = site.asked(id, false).await.unwrap();
    assert_eq!(again["severity"], "high", "{again}");
    assert_eq!(again["finding"], first["finding"]);
    let [finding] = &site.findings().await[..] else {
        panic!("one finding");
    };
    assert_eq!(finding.severity, Severity::High);
    assert_eq!(again["says"], finding.detail);
    let check = finding.check.as_ref().unwrap();
    assert_eq!(check.last.as_ref().unwrap().says, "Still there");

    // One that stays and that nobody asks for repairs nothing.
    site.captured("/theme", &[], Some("theme=dark; SameSite=Lax"))
        .await;
    let checked = site.retested(finding.id).await;
    assert_eq!(checked["says"], "Still there", "{checked}");
    // The session itself is another thing.
    site.captured("/login", &[], Some(LAX)).await;
    let checked = site.retested(finding.id).await;
    assert_eq!(
        (&checked["result"], &checked["says"]),
        (
            &json!("gone"),
            &json!("Gone (the cookie sid is SameSite=Lax)")
        ),
        "{checked}"
    );
}

/// That somebody is signed in is all that such an answer tells another site.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_only_says_whether_somebody_is_signed_in_is_low() {
    const SAYS: &str = " Signed out, only a true or false in it differs.";
    /// The answer in place of `?`, and what stands there signed out.
    fn gives(asked: &Asked, body: &str, own: &str, nobody: &str) -> Response {
        let body = body.replace('?', if asked.is_in() { own } else { nobody });
        (allowed(asked.origin(), "true"), body).into_response()
    }
    let table: [(&str, Shop, bool); 9] = [
        (
            "a field beside the version",
            |it| {
                gives(
                    it,
                    r#"{"authenticated":?,"version":"4.2.1"}"#,
                    "true",
                    "false",
                )
            },
            true,
        ),
        (
            "a script",
            |it| {
                gives(
                    it,
                    r#"var env = {"loggedIn":?,"api":"/api","build":"4.2.1"};"#,
                    "true",
                    "false",
                )
            },
            true,
        ),
        (
            "the other way round, twice",
            |it| {
                gives(
                    it,
                    r#"{"guest":?,"anonymous":?,"version":"4.2.1"}"#,
                    "false",
                    "true",
                )
            },
            true,
        ),
        (
            "beside a clock",
            |it| {
                let body = format!(
                    r#"{{"authenticated":?,"version":"4.2.1","at":{}}}"#,
                    7001 + it.count
                );
                gives(it, &body, "true", "false")
            },
            true,
        ),
        // It says more than that.
        (
            "a name beside it",
            |it| {
                gives(
                    it,
                    r#"{"authenticated":?,"version":"4.2.1"}"#,
                    r#"true,"name":"ada""#,
                    r#"false,"name":"""#,
                )
            },
            false,
        ),
        (
            "a number",
            |it| {
                gives(
                    it,
                    r#"{"authenticated":true,"orders":?,"version":"4.2.1"}"#,
                    "17",
                    "0",
                )
            },
            false,
        ),
        (
            "a field that nobody gets",
            |it| gives(it, r#"{"version":"4.2.1"?}"#, r#","admin":true"#, ""),
            false,
        ),
        (
            "what somebody has bought",
            |it| {
                gives(
                    it,
                    r#"{"plans":{"team":?,"solo":false},"version":"4.2.1"}"#,
                    r#"{"on":true}"#,
                    "null",
                )
            },
            false,
        ),
        (
            "a refusal",
            |it| match it.is_in() {
                true => (
                    allowed(it.origin(), "true"),
                    r#"{"authenticated":true,"version":"4.2.1"}"#,
                )
                    .into_response(),
                false => StatusCode::UNAUTHORIZED.into_response(),
            },
            false,
        ),
    ];
    let mut wrong = Vec::new();
    for (name, shop, is_low) in table {
        let site = Site::with(shop).await;
        let answer = site.tried("/env", &[("cookie", ADA)], Some(NONE)).await;
        let says = answer["says"].as_str().unwrap();
        let severity = if is_low { "low" } else { "high" };
        if answer["severity"] != severity || says.ends_with(SAYS) != is_low {
            wrong.push(format!("{name}: {}: {says}", answer["severity"]));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    // With nothing beside it the two cannot be told apart, and no origin more
    // does that.
    let site = Site::with(|it| gives(it, r#"{"authenticated":?}"#, "true", "false")).await;
    let answer = site.tried("/env", &[("cookie", ADA)], Some(NONE)).await;
    let nothing =
        "It allows http://{random}.example.net with credentials. The answer says nothing.";
    assert!(
        matches(answer["says"].as_str().unwrap(), nothing),
        "{answer}"
    );
    assert_eq!(
        (&answer["came"], &answer["sent"]),
        (&json!("unclear"), &json!(4))
    );
}

/// Opens a WebSocket, for who may.
fn socket(asked: &Asked, is_let_in: bool) -> Response {
    use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
    if !is_let_in {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let accept = derive_accept_key(asked.header("sec-websocket-key").as_bytes());
    let answer = [
        ("connection", "Upgrade"),
        ("upgrade", "websocket"),
        ("sec-websocket-accept", &*accept),
    ];
    (StatusCode::SWITCHING_PROTOCOLS, headers(&answer)).into_response()
}

const HANDSHAKE: [(&str, &str); 7] = [
    ("host", HOST),
    ("connection", "Upgrade"),
    ("upgrade", "websocket"),
    ("sec-websocket-version", "13"),
    ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
    ("origin", "http://app.example.com"),
    ("cookie", ADA),
];

#[tokio::test(flavor = "multi_thread")]
async fn a_websocket_that_another_site_can_open() {
    const COUNT: &str = "None of 6 origins of another site opens it.";
    const PUBLIC: &str = "It opens signed out too: it is public, or it signs in by its address, its first message, or the cookie once it is open.";
    const HELLO: &str = r#"{"type":"hello","email":"ada@example.com"}"#;
    const GUEST: &str = r#"{"type":"hello","email":"guest@example.com"}"#;
    const ANY: &str = "Any site can open this WebSocket with the person's cookies: it opens for http://{random}.example.net, and signed out it answers 401.";
    fn is_own(asked: &Asked) -> bool {
        asked.origin() == "http://app.example.com"
    }
    /// The close comes once the server has looked up the origin.
    fn hangs_up_later(asked: &Asked, greets: Speaks, after: u64) -> Response {
        let bye = Some((after, closed(4403).frames));
        let later = bye.filter(|_| !is_own(asked));
        match asked.is_in() {
            true => Speaks { later, ..greets }.on(asked),
            false => socket(asked, false),
        }
    }
    /// The second message comes once the server has looked up the origin.
    fn goes_on(asked: &Asked, text: &str) -> Response {
        let later = Some((100, said(text).frames));
        match asked.is_in() {
            true => Speaks {
                later,
                ..said(HELLO)
            }
            .on(asked),
            false => socket(asked, false),
        }
    }
    let table: [(&str, Shop, &str, &str, &str, &str); 37] = [
        ("any", |it| socket(it, it.is_in()), "/live", NONE, "high", ANY),
        (
            "it greets, and hangs up on another origin a moment later",
            |it| hangs_up_later(it, said(HELLO), 600),
            "/live",
            NONE,
            "not_found",
            COUNT,
        ),
        (
            "it greets with 5 MB, and hangs up on another origin a moment later",
            |it| hangs_up_later(it, begun(HELLO, 5 << 20), 300),
            "/live",
            NONE,
            "not_found",
            COUNT,
        ),
        // Sniper keeps the beginning of such a message, and the handshake shows the rest.
        (
            "a first message of 5 MB",
            |it| match it.is_in() {
                true => begun(HELLO, 5 << 20).on(it),
                false => socket(it, false),
            },
            "/live",
            NONE,
            "high",
            ANY,
        ),
        (
            "half a message",
            |it| match it.is_in() {
                true => begun(HELLO, 1 << 10).on(it),
                false => socket(it, false),
            },
            "/live",
            NONE,
            "high",
            ANY,
        ),
        (
            "begins as its own",
            |it| socket(it, it.is_in() && it.origin().starts_with("http://app.example.com")),
            "/live",
            NONE,
            "high",
            "Another site can open this WebSocket with the person's cookies: it opens for http://app.example.com.{random}.example.net, and signed out it answers 401.",
        ),
        (
            "a cookie that stays",
            |it| socket(it, it.is_in()),
            "/live",
            LAX,
            "low",
            "A page on another subdomain can open this WebSocket with the person's cookies: it opens for http://{random}.example.com, and signed out it answers 401. The cookie sid is SameSite=Lax, so a browser does not send it from another site.",
        ),
        // Many servers read who it is only once it is open.
        (
            "it reads the cookie behind the 101",
            |it| match it.is_in() {
                true => said(HELLO).on(it),
                false => closed(4401).on(it),
            },
            "/live",
            NONE,
            "high",
            "Any site can open this WebSocket with the person's cookies: it opens for http://{random}.example.net, and signed out it closes at once with 4401.",
        ),
        (
            "it is quiet, and hangs up on nobody without a word",
            |it| match it.is_in() {
                true => socket(it, true),
                false => Speaks { hangs_up: true, ..Speaks::default() }.on(it),
            },
            "/live",
            NONE,
            "high",
            "Any site can open this WebSocket with the person's cookies: it opens for http://{random}.example.net, and signed out it closes at once.",
        ),
        (
            "it greets a guest",
            |it| said(if it.is_in() { HELLO } else { GUEST }).on(it),
            "/live",
            NONE,
            "high",
            "Any site can open this WebSocket with the person's cookies: it opens for http://{random}.example.net, and signed out its first message is another one.",
        ),
        (
            "a clock for who is signed in",
            |it| match it.is_in() {
                true => said(&format!(r#"{{"type":"tick","at":{}}}"#, 7001 + it.count)).on(it),
                false => socket(it, false),
            },
            "/live",
            NONE,
            "high",
            ANY,
        ),
        (
            "it greets, and then gives the data",
            |it| goes_on(it, r#"{"orders":[1042,1043]}"#),
            "/live",
            NONE,
            "high",
            ANY,
        ),
        (
            "it greets, and then a clock goes on",
            |it| goes_on(it, &format!(r#"{{"type":"tick","at":{}}}"#, 7001 + it.count)),
            "/live",
            NONE,
            "high",
            ANY,
        ),
        (
            "it greets, and then gives the data with an id of its own each time",
            |it| goes_on(it, &format!(r#"a["{{\"id\":{},\"user\":\"ada\"}}"]"#, 7001 + it.count)),
            "/live",
            NONE,
            "high",
            ANY,
        ),
        // The ways to be wrong.
        (
            "it greets, and then says a number that is another one each time",
            |it| goes_on(it, &(7001 + it.count).to_string()),
            "/live",
            NONE,
            "unclear",
            "It opens for http://{random}.example.net, and gives another answer there: its later messages are not the person's.",
        ),
        (
            "it greets, and then refuses another origin, with an id of its own each time",
            |it| {
                let (what, id) = (if is_own(it) { "session" } else { "error" }, 7001 + it.count);
                goes_on(it, &format!(r#"{{"id":{id},"type":"{what}"}}"#))
            },
            "/live",
            NONE,
            "unclear",
            "It opens for http://{random}.example.net, and gives another answer there: its later messages are not the person's.",
        ),
        (
            "it greets, and another origin gets one message less, with an id each time",
            |it| {
                let config = said(r#"{"lang":"en"}"#).frames;
                let data = said(&format!(r#"{{"id":{},"user":"ada"}}"#, 7001 + it.count)).frames;
                let all = if is_own(it) { [config, data].concat() } else { config };
                match it.is_in() {
                    true => Speaks { later: Some((100, all)), ..said(HELLO) }.on(it),
                    false => socket(it, false),
                }
            },
            "/live",
            NONE,
            "unclear",
            "It opens for http://{random}.example.net, and gives another answer there: its later messages are not the person's.",
        ),
        (
            "it greets, and then refuses another origin",
            |it| goes_on(it, if is_own(it) { r#"{"orders":[1042]}"# } else { r#"{"error":"origin"}"# }),
            "/live",
            NONE,
            "unclear",
            "It opens for http://{random}.example.net, and gives another answer there: its later messages are not the person's.",
        ),
        (
            "it greets, and says no more to another origin",
            |it| match is_own(it) || !it.is_in() {
                true => goes_on(it, r#"{"orders":[1042]}"#),
                false => said(HELLO).on(it),
            },
            "/live",
            NONE,
            "unclear",
            "It opens for http://{random}.example.net, and gives another answer there: its later messages are not the person's.",
        ),
        (
            "a first message of 5 MB for everybody",
            |it| begun(HELLO, 5 << 20).on(it),
            "/live",
            NONE,
            "unclear",
            PUBLIC,
        ),
        (
            "a first message of 5 MB, and another one for a guest",
            |it| match it.is_in() {
                true => begun(if is_own(it) { HELLO } else { GUEST }, 5 << 20).on(it),
                false => socket(it, false),
            },
            "/live",
            NONE,
            "unclear",
            "It opens for http://{random}.example.net, and gives another answer there: Sniper has only the beginning of a body: the rest is not compared.",
        ),
        (
            "it reads the origin behind the 101",
            |it| match (it.is_in(), is_own(it)) {
                (false, _) => socket(it, false),
                (_, true) => said(HELLO).on(it),
                (_, false) => closed(1008).on(it),
            },
            "/live",
            NONE,
            "not_found",
            COUNT,
        ),
        (
            "it hangs up on another origin without a word",
            |it| match (it.is_in(), is_own(it)) {
                (false, _) => socket(it, false),
                (_, true) => socket(it, true),
                (_, false) => Speaks { hangs_up: true, ..Speaks::default() }.on(it),
            },
            "/live",
            NONE,
            "not_found",
            COUNT,
        ),
        (
            "another origin is a guest",
            |it| match it.is_in() {
                true => said(if is_own(it) { HELLO } else { GUEST }).on(it),
                false => socket(it, false),
            },
            "/live",
            NONE,
            "unclear",
            "It opens for http://{random}.example.net, and gives another answer there.",
        ),
        (
            "everybody has to send a token first",
            |it| said(r#"{"type":"auth_required"}"#).on(it),
            "/live",
            NONE,
            "unclear",
            PUBLIC,
        ),
        (
            "a session of the socket for everybody",
            |it| said(&format!(r#"0{{"sid":"{}","upgrades":[],"pingInterval":25000}}"#, crate::access::random_name())).on(it),
            "/live",
            NONE,
            "unclear",
            PUBLIC,
        ),
        (
            "it is quiet signed out",
            |it| match it.is_in() {
                true => said(HELLO).on(it),
                false => socket(it, true),
            },
            "/live",
            NONE,
            "unclear",
            "It opens for http://{random}.example.net. Signed out: it says nothing at once.",
        ),
        (
            "it hangs up on everybody now",
            |it| closed(4401).on(it),
            "/live",
            NONE,
            "unclear",
            "The WebSocket closes at once with 4401 now.",
        ),
        ("its own origin alone", |it| socket(it, it.is_in() && is_own(it)), "/live", NONE, "not_found", COUNT),
        (
            "it hangs up on another origin",
            |it| match is_own(it) {
                true => socket(it, it.is_in()),
                false => panic!("the server of the test hangs up"),
            },
            "/live",
            NONE,
            "not_found",
            COUNT,
        ),
        ("public", |it| socket(it, true), "/live", NONE, "unclear", PUBLIC),
        (
            "a ticket in the address",
            |it| socket(it, it.path.contains("ticket=")),
            "/live?ticket=k3f9a8b7c6d5e4f3a2b1c0d9e8",
            NONE,
            "not_found",
            COUNT,
        ),
        (
            "a ticket beside the cookie",
            |it| socket(it, it.is_in() && it.path.contains("ticket=")),
            "/live?ticket=k3f9a8b7c6d5e4f3a2b1c0d9e8",
            NONE,
            "not_found",
            COUNT,
        ),
        (
            "a handshake that is refused now",
            |it| socket(it, it.header("sec-websocket-key") == HANDSHAKE[4].1),
            "/live",
            NONE,
            "unclear",
            "The handshake gets 401 now.",
        ),
        (
            "it fails signed out",
            |it| match it.is_in() {
                true => socket(it, true),
                false => StatusCode::BAD_GATEWAY.into_response(),
            },
            "/live",
            NONE,
            "unclear",
            "It opens for http://{random}.example.net. Signed out the answer is 502.",
        ),
        (
            "it is down after a while",
            |it| match it.count {
                0..=1 => socket(it, it.is_in()),
                _ => StatusCode::BAD_GATEWAY.into_response(),
            },
            "/live",
            NONE,
            "unclear",
            "The handshake gets 502 now.",
        ),
        (
            "a page and no WebSocket",
            |it| match it.header("sec-websocket-key") == HANDSHAKE[4].1 {
                true => socket(it, true),
                false => "Hello".into_response(),
            },
            "/live",
            NONE,
            "unclear",
            "The handshake gets 200 now.",
        ),
    ];
    // A quiet one is listened to for a while, so they are asked at the same time.
    let rows = table.map(|(name, shop, path, set, came, says)| async move {
        let site = Site::with(shop).await;
        let answer = site.tried(path, &HANDSHAKE, Some(set)).await;
        let said = answer["says"].as_str().unwrap();
        let severity = answer["severity"].as_str();
        let is = severity.or(answer["came"].as_str()).unwrap();
        for finding in site.findings().await {
            let check = finding.check.expect("Retest can check it");
            assert_eq!(check.shows, [Shows::Status(101)], "{name}");
            let checked = site.retested(finding.id).await;
            assert_eq!(checked["result"], "still_there", "{name}: {checked}");
        }
        (!matches(said, says) || is != came).then(|| format!("{name}: {is}: {said}"))
    });
    let wrong: Vec<_> = futures_util::future::join_all(rows)
        .await
        .into_iter()
        .flatten()
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What a server is asked, for the table of what a Retest says.
struct Again {
    name: &'static str,
    shop: Shop,
    /// The headers that sign in, and more of a WebSocket.
    is_socket: bool,
    result: &'static str,
    says: &'static str,
}

/// A Retest reads what the check reads, so the end of a session, a server that
/// is down and an answer that moves on are no repair, and a repair is one.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_retest_says_after_a_change() {
    const JS: &str = "text/javascript";
    const NOTHING: &str = "The answer is another one now, which says nothing of the finding.";
    const SAME: &str = "The answer is the same signed out, which says nothing of the finding.";
    fn cart(asked: &Asked, beside: &str) -> Response {
        let items = match asked.is_in() && !asked.later {
            true => r#""mug","lamp and a chair""#,
            false => "",
        };
        let body = format!(r#"{{"items":[{items}]{beside}}}"#);
        (allowed(asked.origin(), "true"), body).into_response()
    }
    fn user(is_in: bool, nobody: &str) -> Response {
        let data = r#"{"id":1042,"email":"ada@example.com"}"#;
        let data = if is_in { data } else { nobody };
        let js = [("content-type", "text/javascript")];
        (js, format!("window.__USER__ = {data};")).into_response()
    }
    fn is_own(asked: &Asked) -> bool {
        ["", "http://app.example.com"].contains(&asked.origin())
            && !asked.header("referer").contains("example.net")
    }
    let row = |name, shop, result, says| Again {
        name,
        shop,
        is_socket: false,
        result,
        says,
    };
    let socket_row = |name, shop, result, says| Again {
        is_socket: true,
        ..row(name, shop, result, says)
    };
    let table = [
        // The session has ended, and nothing is repaired.
        row(
            "a script that says null to nobody",
            |it| user(it.is_in() && !it.later, "null"),
            "",
            SAME,
        ),
        row(
            "a script with empty fields for nobody",
            |it| user(it.is_in() && !it.later, r#"{"id":0,"email":""}"#),
            "",
            SAME,
        ),
        row(
            "a script that nobody gets",
            |it| match it.is_in() && !it.later {
                true => user(true, ""),
                false => StatusCode::UNAUTHORIZED.into_response(),
            },
            "signed_out",
            "Signed out",
        ),
        row(
            "an answer that is allowed",
            |it| match it.later {
                true => (allowed(it.origin(), "true"), StatusCode::UNAUTHORIZED).into_response(),
                false => me(it, true),
            },
            "signed_out",
            "Signed out",
        ),
        row(
            "a short 200 for whoever is not signed in",
            |it| {
                let is_in = it.is_in() && !it.later;
                let nobody = r#"{"ok":false,"code":"NEED_LOGIN"}"#;
                let body = r#"{"ok":true,"data":{"id":1042,"email":"ada@example.com"}}"#;
                let body = if is_in { body } else { nobody };
                (allowed(it.origin(), "true"), body).into_response()
            },
            "signed_out",
            "Signed out",
        ),
        socket_row(
            "a WebSocket that answers nobody 403",
            |it| match it.is_in() && !it.later {
                true => socket(it, true),
                false => StatusCode::FORBIDDEN.into_response(),
            },
            "signed_out",
            "Signed out",
        ),
        socket_row(
            "a WebSocket that answers nobody 401",
            |it| socket(it, it.is_in() && !it.later),
            "signed_out",
            "Signed out",
        ),
        socket_row(
            "a WebSocket that reads the cookie behind the 101",
            |it| match it.is_in() && !it.later {
                true => said("hello, ada").on(it),
                false => closed(4401).on(it),
            },
            "signed_out",
            "Signed out",
        ),
        // It is there still.
        row(
            "a balance that has changed",
            |it| {
                let balance = if it.later { 1310 } else { 1250 };
                let body = match it.is_in() {
                    true => format!(
                        r#"var account = {{"balance":{balance},"email":"ada@example.com"}};"#
                    ),
                    false => r#"var account = {"balance":0,"email":""};"#.to_string(),
                };
                ([("content-type", JS)], body).into_response()
            },
            "still_there",
            "Still there",
        ),
        row(
            "a clock",
            |it| {
                let mail = if it.is_in() { "ada@example.com" } else { "" };
                format!(
                    "var user = {{\"at\":{},\"email\":\"{mail}\"}};",
                    7001 + it.count
                )
                .into_response()
            },
            "still_there",
            "Still there",
        ),
        // It is repaired.
        row(
            "JSON in place of a script",
            |it| match it.later {
                true => session(
                    it,
                    "application/json",
                    &[("x-content-type-options", "nosniff")],
                ),
                false => session(it, JS, &[]),
            },
            "gone",
            "Gone (200)",
        ),
        row(
            "a script of its own origin alone",
            |it| match it.later {
                true => session(it, JS, &[("cross-origin-resource-policy", "same-origin")]),
                false => session(it, JS, &[]),
            },
            "gone",
            "Gone (200)",
        ),
        row(
            "a script that gives another site what nobody gets",
            |it| {
                user(
                    it.is_in() && (is_own(it) || !it.later),
                    r#"{"id":0,"email":""}"#,
                )
            },
            "gone",
            "Gone (200)",
        ),
        row(
            "a list of origins",
            |it| me(it, is_own(it) || !it.later),
            "gone",
            "Gone (200)",
        ),
        socket_row(
            "a WebSocket of its own origin alone",
            |it| match is_own(it) || !it.later {
                true => socket(it, it.is_in()),
                false => StatusCode::FORBIDDEN.into_response(),
            },
            "gone",
            "Gone (403)",
        ),
        socket_row(
            "a WebSocket that hangs up on another origin",
            |it| match is_own(it) || !it.later {
                true => socket(it, it.is_in()),
                false => closed(1008).on(it),
            },
            "gone",
            "Gone (closes at once with 1008)",
        ),
        // Nothing can be said.
        socket_row(
            "a WebSocket that opens for everybody now",
            |it| socket(it, it.is_in() || it.later),
            "",
            SAME,
        ),
        socket_row(
            "a WebSocket that refuses another origin behind its greeting, with an id each time",
            |it| {
                let is_refused = it.later && !is_own(it);
                let what = if is_refused { "error" } else { "session" };
                let id = 7001 + it.count;
                let next = said(&format!(r#"{{"id":{id},"type":"{what}"}}"#));
                match it.is_in() {
                    true => Speaks {
                        later: Some((100, next.frames)),
                        ..said("hello, ada")
                    }
                    .on(it),
                    false => socket(it, false),
                }
            },
            "",
            NOTHING,
        ),
        row(
            "another site gets something else",
            |it| match it.later && !is_own(it) {
                true => (
                    allowed(it.origin(), "true"),
                    r#"{"id":7,"email":"guest@example.com","plan":"none"}"#,
                )
                    .into_response(),
                false => me(it, true),
            },
            "",
            NOTHING,
        ),
        row(
            "a script for another site with something else in it",
            |it| match it.later && !is_own(it) {
                true => {
                    r#"window.__USER__ = {"id":7,"email":"guest@example.com"};"#.into_response()
                }
                false => user(it.is_in(), "null"),
            },
            "",
            NOTHING,
        ),
        row(
            "it is down",
            |it| match it.later {
                true => StatusCode::BAD_GATEWAY.into_response(),
                false => user(it.is_in(), "null"),
            },
            "",
            "The server answered 502, which says nothing of the finding.",
        ),
        row(
            "it is not there any more",
            |it| match it.later {
                true => StatusCode::NOT_FOUND.into_response(),
                false => me(it, true),
            },
            "",
            "The owner gets 404, which says nothing of the finding.",
        ),
        socket_row(
            "a WebSocket that hangs up on everybody now",
            |it| match it.later {
                true => closed(1013).on(it),
                false => socket(it, it.is_in()),
            },
            "",
            "The WebSocket closes at once with 1013 now, which says nothing of the finding.",
        ),
        row(
            "nobody gets anything any more, in other words than before",
            |it| {
                let mine = r#"{"ok":true,"data":{"id":1042,"email":"ada@example.com"}}"#;
                let body = match (it.is_in(), it.later) {
                    (_, true) => r#"{"ok":false,"code":"CLOSED"}"#,
                    (true, _) => mine,
                    (false, _) => r#"{"ok":false,"code":"NEED_LOGIN"}"#,
                };
                (allowed(it.origin(), "true"), body).into_response()
            },
            "",
            SAME,
        ),
        // They are signed in, and have bought all of it.
        row(
            "a list that is empty now, as for nobody",
            |it| cart(it, ""),
            "",
            SAME,
        ),
        row(
            "a list that is empty now, with more beside it",
            |it| {
                let beside = r#","currency":"EUR","shipping":["parcel","letter","pick up at the shop"],"open":"from Monday to Saturday, nine to five""#;
                cart(it, beside)
            },
            "",
            SAME,
        ),
        row(
            "it is for all now",
            |it| user(it.is_in() || it.later, "null"),
            "",
            SAME,
        ),
    ];
    let rows = table.map(|it| async move {
        let site = Site::with(it.shop).await;
        let sent = match it.is_socket {
            true => &HANDSHAKE[..],
            false => &[("cookie", ADA)],
        };
        let answer = site
            .tried("/session.js?callback=onSession", sent, Some(NONE))
            .await;
        assert_eq!(answer["came"], "found", "{}: {answer}", it.name);
        let id = site.findings().await[0].id;
        let before = site.retested(id).await;
        assert_eq!(before["result"], "still_there", "{}: {before}", it.name);
        site.later.store(true, Ordering::SeqCst);
        let after = site.retested(id).await;
        let result = after["result"].as_str().unwrap_or_default();
        let says = after["says"]
            .as_str()
            .or(after.as_str())
            .unwrap_or_default();
        let is_right = (result, says) == (it.result, it.says);
        (!is_right).then(|| format!("{}: {result}: {says}", it.name))
    });
    let wrong: Vec<_> = futures_util::future::join_all(rows)
        .await
        .into_iter()
        .flatten()
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The handshake alone goes out, as a browser makes it.
#[tokio::test(flavor = "multi_thread")]
async fn no_frame_goes_out() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let site = Site::with(|it| socket(it, true)).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let entry = ConnectElsewhere {
        host: "*.example.com".to_string(),
        server: listener.local_addr().unwrap().to_string(),
    };
    let update = RuntimeSettingsUpdate {
        connect_elsewhere: Some(vec![entry]),
        ..Default::default()
    };
    site.app.session.runtime.update(update).await.unwrap();
    let got = tokio::spawn(async move {
        let mut got = Vec::new();
        // Refuses who is signed out, and opens for any origin.
        for _ in 0..4 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut read = Vec::new();
            while !read.ends_with(b"\r\n\r\n") {
                read.push(stream.read_u8().await.unwrap());
            }
            let head = String::from_utf8(read).unwrap();
            let line = |name: &str| {
                let line = head.lines().find(|it| it.to_lowercase().starts_with(name));
                line.map(|it| it.split_once(": ").unwrap().1.to_string())
            };
            let answer = match line("cookie") {
                Some(_) => {
                    let key = line("sec-websocket-key").unwrap();
                    let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(
                        key.as_bytes(),
                    );
                    format!("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n")
                }
                None => "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".to_string(),
            };
            stream.write_all(answer.as_bytes()).await.unwrap();
            if line("cookie").is_some() {
                // A ping, which nobody answers.
                stream.write_all(&[0x89, 2, b'h', b'i']).await.unwrap();
            }
            let mut rest = Vec::new();
            stream.read_to_end(&mut rest).await.unwrap();
            assert!(rest.is_empty(), "{} bytes behind the handshake", rest.len());
            got.push((line("origin"), line("cookie").is_some(), line("referer")));
        }
        got
    });
    let answer = site.tried("/live", &HANDSHAKE, Some(NONE)).await;
    assert_eq!(
        (&answer["came"], &answer["sent"]),
        (&json!("found"), &json!(4)),
        "{answer}"
    );
    let got = got.await.unwrap();
    let own = Some("http://app.example.com".to_string());
    assert_eq!([&got[0], &got[3]], [&(own.clone(), true, None); 2]);
    assert_eq!(got[1], (own, false, None));
    assert!(matches(got[2].0.as_ref().unwrap(), "http://{random}.example.net") && got[2].1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handshake_has_the_guards_of_replay() {
    let site = Site::with(|it| socket(it, true)).await;
    let (state, session) = (&site.app.state, &site.app.session);
    let id = site.captured("/live", &HANDSHAKE, Some(NONE)).await;
    let request = session.store.get(id).await.unwrap().editable_request();
    let send = |request: &EditableRequest, by_agent| {
        let note = OTHER_SITE_NOTE;
        let from = SentFrom::Access { by_agent, note };
        let request = request.clone();
        async move {
            let sent = send_handshake(state, session, request, from, note).await;
            sent.map(|it| it.status).map_err(|error| error.to_string())
        }
    };
    let refused = |answer: Result<Option<u16>, String>, why: &str| {
        let said = answer.expect_err(why);
        assert!(said.contains(why), "{said}");
    };
    // The agent gets none of Sniper's own ports.
    let mut own = request.clone();
    own.host = "127.0.0.1:9".to_string();
    let _announced = (state.own_listeners()).announce("127.0.0.1:9".parse().unwrap());
    refused(send(&own, true).await, "Sniper itself");
    let rule = json!({
        "id": Uuid::new_v4(), "enabled": true, "description": "", "scope": "request",
        "target": "header_value", "search": HOST, "replace": "other.example.com",
        "regex": false, "case_sensitive": true,
    });
    let rules = vec![serde_json::from_value(rule).unwrap()];
    session.match_replace.replace_all(rules).await;
    refused(send(&request, false).await, "would change the host");
    session.match_replace.replace_all(Vec::new()).await;
    let scope = |block| RuntimeSettingsUpdate {
        scope_patterns: Some(vec!["other.example.com".to_string()]),
        block_out_of_scope: Some(block),
        ..Default::default()
    };
    session.runtime.update(scope(true)).await.unwrap();
    refused(send(&request, false).await, "out of scope");
    assert!(site.app.sent().await.is_empty());
    session.runtime.update(scope(false)).await.unwrap();
    assert_eq!(send(&request, false).await, Ok(Some(101)));
    assert_eq!(site.app.sent().await.len(), 1);
}

#[tokio::test]
async fn a_request_from_before_goes_on_as_the_same_account() {
    let (app, id, seen) = from_before(|_| "an order".into_response()).await;
    let asked = TryOtherSite {
        ask_only: false,
        session_id: app.session.id(),
        request: id.to_string(),
        preview: false,
    };
    let state = Arc::clone(&app.state);
    let answer = checked(state, &Allowed::default(), &HeaderMap::new(), asked).await;
    assert_eq!(answer.unwrap()["sign_in"], "ada");
    let old = super::super::tests::token(2);
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty() && !seen.contains(&old));
}

#[tokio::test]
async fn a_check_that_ends_signed_out_names_the_newer_sign_in() {
    let (app, id, says) = with_a_newer_one().await;
    let asked = TryOtherSite {
        ask_only: false,
        session_id: app.session.id(),
        request: id.to_string(),
        preview: false,
    };
    let state = Arc::clone(&app.state);
    let answer = checked(state, &Allowed::default(), &HeaderMap::new(), asked).await;
    assert_eq!(answer.unwrap()["says"], format!("{says}."));
}
