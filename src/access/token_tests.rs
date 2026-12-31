use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::Method;
use serde_json::json;

use super::{
    super::{
        inputs::Retested,
        tests::{from_before, with_a_newer_one, App},
    },
    *,
};
use crate::model::MessageRecord;

const SID: &str = "sid=3f9a8b7c6d5e4f3a2b1c";
/// On no list of secrets that anybody knows.
const KEY: &[u8] = b"kept by the server of this test alone";

fn signed(header: Value, claims: Value, key: &[u8]) -> String {
    let [header, claims] = [header, claims].map(|it| URL_SAFE_NO_PAD.encode(it.to_string()));
    let signature = hmac_sha256(key, format!("{header}.{claims}").as_bytes());
    format!("{header}.{claims}.{}", URL_SAFE_NO_PAD.encode(signature))
}

fn claims() -> Value {
    json!({ "sub": "1042", "email": "ada@example.com", "iss": "https://id.example.com", "exp": 4102444800u64 })
}

fn adas() -> String {
    signed(json!({ "alg": "HS256", "typ": "JWT" }), claims(), KEY)
}

/// What a server gets, and how many came before it.
struct Asked<'a> {
    headers: &'a HeaderMap,
    count: usize,
}

/// A token as a server reads it.
struct Read {
    alg: String,
    claims: Value,
    signature: Vec<u8>,
    is_signed: bool,
    text: String,
}

fn read(text: &str) -> Option<Read> {
    let mut parts = text.split('.');
    let mut part = || URL_SAFE_NO_PAD.decode(parts.next()?).ok();
    let (header, claims, signature) = (part()?, part()?, part()?);
    let header: Value = serde_json::from_slice(&header).ok()?;
    let alg = header["alg"].as_str()?.to_string();
    let over = text.rsplit_once('.')?.0;
    Some(Read {
        is_signed: alg == "HS256" && signature == hmac_sha256(KEY, over.as_bytes()),
        alg,
        claims: serde_json::from_slice(&claims).ok()?,
        signature,
        text: text.to_string(),
    })
}

impl Asked<'_> {
    fn header(&self, name: &str) -> &str {
        let value = self.headers.get(name);
        value.map_or("", |it| it.to_str().unwrap())
    }

    fn cookie(&self, name: &str) -> &str {
        let pairs = self.header("cookie").split("; ");
        let mut pairs = pairs.filter_map(|it| it.split_once('='));
        pairs.find(|it| it.0 == name).map_or("", |it| it.1)
    }

    fn token(&self) -> Option<Read> {
        read(self.header("authorization").strip_prefix("Bearer ")?)
    }

    /// The token, if this server takes it.
    fn if_signed_or(&self, taken: fn(&Read) -> bool) -> Option<Read> {
        self.token().filter(|it| it.is_signed || taken(it))
    }
}

type Shop = fn(&Asked) -> Response;

const DATA: &str = r#"{"id":1042,"email":"ada@example.com","plan":"team"}"#;

fn data() -> Response {
    ([("content-type", "application/json")], DATA).into_response()
}

fn refused() -> Response {
    let body = r#"{"error":"sign in"}"#;
    let json = [("content-type", "application/json")];
    (StatusCode::UNAUTHORIZED, json, body).into_response()
}

/// The data of the one whose token it is.
fn me(token: Option<Read>) -> Response {
    match token {
        Some(token) if token.claims["sub"] == "1042" => data(),
        _ => refused(),
    }
}

fn takes_none(token: &Read) -> bool {
    token.alg == "none" && token.signature.is_empty()
}

/// The key of a server, as a JWKS has it and as its own code reads it.
fn jwk(kid: &str, byte: u8) -> Value {
    let number = |bytes: &[u8]| URL_SAFE_NO_PAD.encode(bytes);
    json!({ "kty": "RSA", "kid": kid, "use": "sig", "n": number(&[byte; 256]), "e": number(&[1, 0, 1]) })
}

fn rs256() -> String {
    // The model server knows this one by its text.
    signed(json!({ "alg": "RS256", "kid": "two" }), claims(), KEY)
}

fn is_hs256_with(token: &Read, key: &str) -> bool {
    let over = token.text.rsplit_once('.').unwrap().0;
    token.alg == "HS256" && token.signature == hmac_sha256(key.as_bytes(), over.as_bytes())
}

struct Site {
    app: App,
}

impl Site {
    async fn with(shop: Shop) -> Self {
        let count = Arc::new(AtomicUsize::new(0));
        let router = axum::Router::new().fallback(move |headers: HeaderMap| {
            let count = count.fetch_add(1, Ordering::SeqCst);
            async move {
                shop(&Asked {
                    headers: &headers,
                    count,
                })
            }
        });
        let app = App::with(router).await;
        Self { app }
    }

    async fn asked(&self, id: Uuid, preview: bool) -> Result<Value, String> {
        let asked = CheckToken {
            session_id: self.app.session.id(),
            request: id.to_string(),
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

    /// Runs a check, and holds it to what it said before it sent anything.
    async fn tried(&self, method: &Method, sent: &[(&'static str, &str)]) -> Value {
        let id = self.app.walk("/api/me", sent).await;
        let mut record = self.app.session.store.get(id).await.unwrap();
        (record.id, record.method) = (Uuid::new_v4(), method.to_string());
        let id = record.id;
        self.app.session.store.insert(record).await;
        let before = self.app.sent().await.len();
        let planned = self.asked(id, true).await.unwrap()["planned"].as_u64();
        assert_eq!(
            self.app.sent().await.len(),
            before,
            "a preview sends nothing"
        );
        let answer = self.asked(id, false).await.unwrap();
        let rows = self.app.sent().await.split_off(before);
        assert_eq!(answer["sent"], rows.len(), "{answer}");
        assert!(
            rows.len() as u64 <= planned.unwrap(),
            "{answer}, {planned:?}"
        );
        for (row, _) in &rows {
            assert!(row.notes.iter().any(|it| it == TOKEN_NOTE));
        }
        let listed = answer.get("finding").is_some();
        assert_eq!(listed, answer["came"] == "found", "{answer}");
        assert_eq!(listed, !self.findings().await.is_empty(), "{answer}");
        // No part of a token is in what anybody reads.
        let told = answer.to_string() + &json!(self.findings().await).to_string();
        assert!(
            !told.contains("eyJ") && !told.contains("ada@example.com"),
            "{told}"
        );
        answer
    }

    /// What Retest says of a finding.
    async fn retested(&self, finding: &Value) -> Value {
        let routes = crate::recheck::routes().with_state(Arc::clone(&self.app.state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, routes).await });
        let (session, finding) = (self.app.session.id(), finding.as_str().unwrap());
        let url = format!("http://{at}/api/findings/{finding}/retest?session_id={session}");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let answer = client.post(url).send().await.unwrap().text().await.unwrap();
        serde_json::from_str(&answer).unwrap_or(Value::String(answer))
    }

    async fn findings(&self) -> Vec<ScannerFinding> {
        let all = self.app.session.scanner.snapshot(None).await;
        all.into_iter().filter(|it| it.category == TOKEN).collect()
    }
}

/// The ways to be right.
#[tokio::test(flavor = "multi_thread")]
async fn it_finds_a_token_that_nobody_signed() {
    let bearer = format!("Bearer {}", adas());
    let in_header = vec![("authorization", bearer.clone())];
    let cookies = |rest: &str| vec![("cookie", format!("{rest}at={}", adas()))];
    const NONE: &str = "Accepted without a signature: alg none gives the same as the signed token, a broken one gives 401.";
    const HEADER: &str = "Authorization header: ";
    let table: Vec<(&str, Shop, Vec<(&'static str, String)>, &str, String)> = vec![
        ("alg none", |it| me(it.if_signed_or(takes_none)), in_header.clone(), NONE, format!("{HEADER}alg none")),
        (
            "alg None",
            |it| me(it.if_signed_or(|it| it.alg == "None")),
            in_header.clone(),
            "Accepted without a signature: alg None gives the same as the signed token, a broken one gives 401.",
            format!("{HEADER}alg None"),
        ),
        (
            "alg NONE",
            |it| me(it.if_signed_or(|it| it.alg == "NONE")),
            in_header.clone(),
            "Accepted without a signature: alg NONE gives the same as the signed token, a broken one gives 401.",
            format!("{HEADER}alg NONE"),
        ),
        // The one that is spelled right is refused by its name.
        (
            "alg nOnE",
            |it| me(it.if_signed_or(|it| it.alg == "nOnE")),
            in_header.clone(),
            "Accepted without a signature: alg nOnE gives the same as the signed token, a broken one gives 401.",
            format!("{HEADER}alg nOnE"),
        ),
        (
            "an empty signature",
            |it| me(it.if_signed_or(|it| it.signature.is_empty())),
            in_header.clone(),
            "Accepted without a signature: an empty one gives the same as the signed token, a broken one gives 401.",
            format!("{HEADER}an empty signature"),
        ),
        (
            "it reads the claims and no signature",
            |it| me(it.token()),
            in_header.clone(),
            "Accepted with a broken signature: it gives the same as the signed token, no token gives 401. Whose the token is was not tried.",
            format!("{HEADER}a broken signature"),
        ),
        // The page is the same for all, and nobody tried whose the token is.
        (
            "a gate wants a token that names somebody, before a page for all",
            |it| match it.token().is_some_and(|it| it.claims["sub"].is_string()) {
                true => axum::response::Html("<h1>Orders</h1><p>Loading your orders</p>").into_response(),
                false => (StatusCode::FOUND, [("location", "/login")]).into_response(),
            },
            in_header.clone(),
            "Accepted with a broken signature: it gives the same as the signed token, no token gives 302. Whose the token is was not tried.",
            format!("{HEADER}a broken signature"),
        ),
        (
            "in a cookie",
            |it| me(read(it.cookie("at")).filter(|it| it.is_signed || takes_none(it))),
            cookies(""),
            NONE,
            "Cookie at: alg none".to_string(),
        ),
        (
            "beside cookies that sign nobody in",
            |it| me(read(it.cookie("at")).filter(|it| it.is_signed || takes_none(it))),
            cookies("_ga=GA1.2.3.4; theme=dark; "),
            NONE,
            "Cookie at: alg none".to_string(),
        ),
        (
            "in a header of its own",
            |it| me(read(it.header("x-access-token")).filter(|it| it.is_signed || takes_none(it))),
            vec![("x-access-token", adas())],
            NONE,
            "X-access-token header: alg none".to_string(),
        ),
        (
            "in two places, and both are read",
            |it| {
                let is_one = it.token().map(|it| it.text) == read(it.cookie("at")).map(|it| it.text);
                me(it.if_signed_or(takes_none).filter(|_| is_one))
            },
            [in_header.clone(), cookies("")].concat(),
            NONE,
            "Authorization header and cookie at: alg none".to_string(),
        ),
        // The cookie alone does it too, so the token goes out alone.
        (
            "beside a session that signs in too",
            |it| match it.cookie("sid").is_empty() {
                true => me(it.if_signed_or(takes_none)),
                false => data(),
            },
            [in_header.clone(), vec![("cookie", SID.to_string())]].concat(),
            NONE,
            format!("{HEADER}alg none"),
        ),
        (
            "beside a session that nobody asks for",
            |it| me(it.if_signed_or(takes_none)),
            [in_header.clone(), vec![("cookie", SID.to_string())]].concat(),
            NONE,
            format!("{HEADER}alg none"),
        ),
        // A short word signs nobody in, and the answer is not given without it.
        (
            "beside the cookie that names the team",
            |it| match it.cookie("org") {
                "acme" => me(it.if_signed_or(takes_none)),
                _ => (StatusCode::FOUND, [("location", "/choose-org")]).into_response(),
            },
            [in_header.clone(), vec![("cookie", format!("{SID}; org=acme; _ga=GA1.2.3.4"))]].concat(),
            NONE,
            format!("{HEADER}alg none"),
        ),
        (
            "beside a header that the app wants",
            |it| match it.header("x-tenant-token").is_empty() {
                true => StatusCode::BAD_REQUEST.into_response(),
                false => me(it.if_signed_or(takes_none)),
            },
            [in_header.clone(), vec![("x-tenant-token", "acme".to_string())]].concat(),
            NONE,
            format!("{HEADER}alg none"),
        ),
        (
            "beside a header that a library writes",
            |it| match it.header("x-requested-with") {
                "XMLHttpRequest" => me(it.if_signed_or(takes_none)),
                _ => StatusCode::BAD_REQUEST.into_response(),
            },
            [in_header.clone(), vec![("x-requested-with", "XMLHttpRequest".to_string())]].concat(),
            NONE,
            format!("{HEADER}alg none"),
        ),
        // The key of the app is the same for all, and nothing goes without it.
        (
            "beside the key of the app",
            |it| match it.header("x-api-key").is_empty() {
                true => StatusCode::FORBIDDEN.into_response(),
                false => me(it.if_signed_or(takes_none)),
            },
            [in_header.clone(), vec![("x-api-key", "3f9a8b7c6d5e4f3a2b1c".to_string())]].concat(),
            NONE,
            format!("{HEADER}alg none"),
        ),
        // The first one is of another app, and does nothing here.
        (
            "beside another token",
            |it| me(read(it.cookie("at")).filter(|it| it.is_signed || takes_none(it))),
            [
                vec![("authorization", format!("Bearer {}", signed(json!({ "alg": "HS256" }), json!({ "app": 7 }), KEY)))],
                cookies(""),
            ]
            .concat(),
            NONE,
            "Cookie at: alg none".to_string(),
        ),
        (
            "a refusal is a page",
            |it| match it.if_signed_or(takes_none) {
                Some(_) => data(),
                None => (StatusCode::OK, r#"{"error":"sign in"}"#).into_response(),
            },
            in_header.clone(),
            "Accepted without a signature: alg none gives the same as the signed token, a broken one gives another answer.",
            format!("{HEADER}alg none"),
        ),
        (
            "a refusal leads to the sign-in page",
            |it| match it.if_signed_or(takes_none) {
                Some(_) => data(),
                None => (StatusCode::FOUND, [("location", "/login")]).into_response(),
            },
            in_header.clone(),
            "Accepted without a signature: alg none gives the same as the signed token, a broken one gives 302.",
            format!("{HEADER}alg none"),
        ),
        // It throws where it finds a signature that is wrong.
        (
            "a refusal is an error",
            |it| match it.token() {
                Some(it) if !it.is_signed && !takes_none(&it) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                it => me(it),
            },
            in_header.clone(),
            "Accepted without a signature: alg none gives the same as the signed token, a broken one gives 500.",
            format!("{HEADER}alg none"),
        ),
        // The answer has the time in it.
        (
            "a part of it changes by itself",
            |it| match it.if_signed_or(takes_none) {
                Some(_) => {
                    let body = DATA.replace('}', &format!(r#","request_id":"{}"}}"#, Uuid::new_v4()));
                    ([("content-type", "application/json")], body).into_response()
                }
                None => refused(),
            },
            in_header.clone(),
            NONE,
            format!("{HEADER}alg none"),
        ),
    ];
    let mut wrong = Vec::new();
    for (name, shop, sent, says, evidence) in table {
        let sent: Vec<_> = sent.iter().map(|(name, value)| (*name, &**value)).collect();
        for method in [Method::GET, Method::HEAD] {
            let site = Site::with(shop).await;
            let answer = site.tried(&method, &sent).await;
            let is_unread = evidence.ends_with("a broken signature");
            let severity = if is_unread { "medium" } else { "high" };
            if answer["says"] != says || answer["came"] != "found" || answer["severity"] != severity
            {
                wrong.push(format!(
                    "{method} {name}: {}, {}: {}",
                    answer["came"], answer["severity"], answer["says"]
                ));
                continue;
            }
            let found = &site.findings().await[0];
            assert_eq!(json!(found.severity), severity);
            if is_unread {
                let none = if says.contains("302") { "302" } else { "401" };
                let facts = format!("The server gives the same answer for a token whose signature is broken, and {none} without a token. Whose the token is was not tried: check whether the answer has anything of the person's.");
                assert_eq!(found.title, "JWT accepted with a broken signature");
                assert!(found.detail.starts_with(&facts), "{}", found.detail);
            }
            if found.evidence != evidence {
                wrong.push(format!("{method} {name}: {}", found.evidence));
            }
            let place = evidence.split_once(": ").unwrap().0;
            let place = place[..1].to_ascii_lowercase() + &place[1..];
            assert!(
                found
                    .detail
                    .to_ascii_lowercase()
                    .contains(&place.to_ascii_lowercase()),
                "{}",
                found.detail
            );
            assert!(
                found.detail.ends_with("Its claims: email, exp, iss, sub."),
                "{}",
                found.detail
            );
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The ways to be wrong.
#[tokio::test(flavor = "multi_thread")]
async fn it_says_nothing_that_the_token_does_not_prove() {
    let bearer = format!("Bearer {}", adas());
    let token = [("authorization", &*bearer)];
    let with_session = [token[0], ("cookie", SID)];
    let own = adas();
    let twice = [token[0], ("x-trace", &*own)];
    const KEPT: &str = "A changed payload gives the same, and a broken signature gives 401. A session that is kept by its signature does the same.";
    let table: [(&str, Shop, &[(&'static str, &str)], &str, &str); 22] = [
        (
            "it checks the signature",
            |it| me(it.if_signed_or(|_| false)),
            &token,
            "not_found",
            "No forged token in the authorization header is accepted, and a broken signature gives 401.",
        ),
        (
            "a public page",
            |_| data(),
            &token,
            "not_found",
            "The answer is the same without the token.",
        ),
        (
            "the session signs in, and nobody reads the token",
            |it| match it.cookie("sid").is_empty() {
                true => refused(),
                false => data(),
            },
            &with_session,
            "unclear",
            "The token does not sign in without cookie sid.",
        ),
        (
            "a public page beside a session",
            |_| data(),
            &with_session,
            "not_found",
            "The answer is the same without the token.",
        ),
        // It has checked this one before, and does not check it again.
        (
            "a gate keeps the claims it has checked",
            |it| {
                let own = read(&adas()).unwrap().claims;
                me(it
                    .token()
                    .filter(|it| it.claims == own && it.alg == "HS256"))
            },
            &token,
            "unclear",
            "A broken signature gives the same, and a changed payload gives 401.",
        ),
        // It gives what belongs to the signature, whatever the token says.
        (
            "it knows whose the signature is",
            |it| {
                let own = read(&adas()).unwrap().signature;
                match it.token().is_some_and(|it| it.signature == own && it.alg == "HS256") {
                    true => data(),
                    false => refused(),
                }
            },
            &token,
            "unclear",
            KEPT,
        ),
        // The same, and it reads the claims too: nobody can tell the two.
        (
            "it knows the signature, and reads whose the token is",
            |it| {
                let own = read(&adas()).unwrap().signature;
                me(it.token().filter(|it| it.alg == "HS256" && it.signature == own))
            },
            &token,
            "unclear",
            KEPT,
        ),
        // It copies all that it gets into the header that it reads.
        (
            "the token stands in another header too",
            |it| me(read(it.header("x-trace")).filter(|it| it.is_signed)),
            &twice,
            "not_found",
            "No forged token in the authorization header is accepted, and a broken signature gives 401.",
        ),
        (
            "it wants the session and any token",
            |it| match it.cookie("sid").is_empty() {
                true => refused(),
                false => me(it.token()),
            },
            &with_session,
            "unclear",
            "The token does not sign in without cookie sid.",
        ),
        (
            "it wants the session and a token that can be without a signature",
            |it| match it.cookie("sid").is_empty() {
                true => refused(),
                false => me(it.if_signed_or(takes_none)),
            },
            &with_session,
            "unclear",
            "The token does not sign in without cookie sid.",
        ),
        (
            "it says another thing each time",
            |it| {
                let words = ["pear", "plum", "fig", "lime", "kiwi", "date", "melon"];
                let body = format!(r#"{{"word":"{}"}}"#, words[it.count % 7]);
                body.into_response()
            },
            &token,
            "unclear",
            "",
        ),
        // The answer has no body, and that is no sign of a refusal.
        (
            "it answers nothing, and says so when it refuses",
            |it| match it.if_signed_or(|_| false) {
                Some(_) => StatusCode::OK.into_response(),
                None => (StatusCode::OK, r#"{"error":"sign in"}"#).into_response(),
            },
            &token,
            "not_found",
            "No forged token in the authorization header is accepted, and a broken signature gives another answer.",
        ),
        (
            "the token has ended",
            |_| refused(),
            &token,
            "unclear",
            "Looks signed out.",
        ),
        (
            "the token ends meanwhile",
            |it| match it.count {
                0..=3 => me(it.if_signed_or(|_| false)),
                _ => refused(),
            },
            &token,
            "unclear",
            "The signed token gives 401 now.",
        ),
        // The session goes on, and it is not what is tried.
        (
            "the token ends meanwhile, and the session does not",
            |it| match (it.cookie("sid").is_empty(), it.count) {
                (false, _) => data(),
                (true, 0..=5) => me(it.if_signed_or(|_| false)),
                _ => refused(),
            },
            &with_session,
            "unclear",
            "The signed token gives 401 now.",
        ),
        (
            "the server goes down",
            |it| match it.count {
                0..=2 => me(it.if_signed_or(|_| false)),
                _ => StatusCode::BAD_GATEWAY.into_response(),
            },
            &token,
            "unclear",
            "A broken signature gives 502. The server did not answer it.",
        ),
        (
            "it is down for one of them",
            |it| match it.token() {
                Some(it) if it.alg == "NONE" => StatusCode::GATEWAY_TIMEOUT.into_response(),
                it => me(it.filter(|it| it.is_signed)),
            },
            &token,
            "unclear",
            "Alg NONE gives 504. The server did not answer it.",
        ),
        (
            "it fails signed out",
            |it| match it.token() {
                Some(it) => me(Some(it)),
                None => StatusCode::BAD_GATEWAY.into_response(),
            },
            &token,
            "unclear",
            "The request without the token gives 502. The server did not answer it.",
        ),
        (
            "it is asked too often",
            |it| match it.count {
                0..=3 => me(it.if_signed_or(|_| false)),
                _ => StatusCode::TOO_MANY_REQUESTS.into_response(),
            },
            &token,
            "unclear",
            "Stopped: the server answers 429.",
        ),
        // Behind one name are two servers, and one of them reads no signature.
        (
            "it takes one now and then",
            |it| match it.count {
                4 => me(it.token()),
                _ => me(it.if_signed_or(|_| false)),
            },
            &token,
            "unclear",
            "An empty signature is taken one time and refused another.",
        ),
        (
            "a broken one is taken now and then",
            |it| match it.count {
                3 | 5 => me(it.token()),
                _ => me(it.if_signed_or(|_| false)),
            },
            &token,
            "unclear",
            "A broken signature gives the same, and a changed payload gives 401.",
        ),
        // It opens a page for all, with the name of who is signed in.
        (
            "nearly the same signed out",
            |it| {
                let name = if it.token().is_some() { "Ada" } else { "Guest" };
                let rest = "A long page about the shop and all that is in it. ".repeat(40);
                axum::response::Html(format!("<p>Hello {name}</p><p>{rest}</p>")).into_response()
            },
            &token,
            "unclear",
            "The request without the token gives 200. Nearly the same.",
        ),
    ];
    let mut wrong = Vec::new();
    for (name, shop, sent, came, says) in table {
        let site = Site::with(shop).await;
        let answer = site.tried(&Method::GET, sent).await;
        let is_said = answer["says"] == says || says.is_empty();
        if !is_said || answer["came"] != came {
            wrong.push(format!("{name}: {}: {}", answer["came"], answer["says"]));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A token of another app, or of another part of this one.
fn other(claims: Value) -> String {
    signed(json!({ "alg": "HS256" }), claims, b"the key of another app")
}

/// The key of an app that is a token itself, and says nothing of the person.
fn anon() -> String {
    other(json!({ "role": "anon", "exp": 5000000000u64 }))
}

/// The same, and it ends before the token of the person does.
fn early_anon() -> String {
    other(json!({ "role": "anon", "exp": 3000000000u64 }))
}

fn json_of(body: Value) -> Response {
    let json = [("content-type", "application/json")];
    (json, body.to_string()).into_response()
}

/// Runs each server of a table, and says which came to something else.
async fn hold(method: &Method, table: &[(&str, Shop, Vec<(&'static str, String)>, &str, &str)]) {
    let mut wrong = Vec::new();
    for (name, shop, sent, came, says) in table {
        let sent: Vec<_> = sent.iter().map(|(name, value)| (*name, &**value)).collect();
        let answer = Site::with(*shop).await.tried(method, &sent).await;
        if answer["came"] != *came || answer["says"] != *says {
            wrong.push(format!("{name}: {}: {}", answer["came"], answer["says"]));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A request can have several, and what is said names those that were tried.
#[tokio::test(flavor = "multi_thread")]
async fn it_tries_each_token_that_the_answer_needs() {
    const BROKEN: &str = "Accepted with a broken signature: it gives the same as the signed token, no token gives 401. Whose the token is was not tried.";
    let bearer = ("authorization", format!("Bearer {}", adas()));
    let cookie = |all: &[(&str, String)]| {
        let pairs = all.iter().map(|(name, value)| format!("{name}={value}"));
        ("cookie", pairs.collect::<Vec<_>>().join("; "))
    };
    let access = || {
        signed(
            json!({ "alg": "HS256" }),
            json!({ "scope": "read", "exp": 4102444800u64 }),
            KEY,
        )
    };
    let ends = |exp: u64| other(json!({ "device": exp, "exp": exp }));
    let table: Vec<(&str, Shop, Vec<(&'static str, String)>, &str, &str)> = vec![
        (
            "a gate wants the key of the app, and the app reads no signature",
            |it| match it.header("apikey") == anon() {
                true => me(it.token()),
                false => refused(),
            },
            vec![("apikey", anon()), bearer.clone()],
            "found",
            BROKEN,
        ),
        (
            "the key of the app ends before the token",
            |it| match it.header("apikey") == early_anon() {
                true => me(it.token()),
                false => refused(),
            },
            vec![("apikey", early_anon()), bearer.clone()],
            "found",
            BROKEN,
        ),
        // It ends last, and nobody renews anything by it.
        (
            "a key of the app that nobody reads",
            |it| me(it.if_signed_or(|_| false)),
            vec![("apikey", anon()), bearer.clone()],
            "unclear",
            "Not all was tried: no forged token in the authorization header is accepted, and a broken signature gives 401. Not tried: apikey header.",
        ),
        // Without the other one it takes this one, so the answer needs that in neither way.
        (
            "a gate checks one, and the app reads another without its signature where it is there",
            |it| match it.token().filter(|it| it.is_signed) {
                Some(own) => me(read(it.cookie("id_token")).or(Some(own))),
                None => refused(),
            },
            vec![bearer.clone(), cookie(&[("id_token", signed(json!({ "alg": "HS256" }), claims(), b"of the identity provider"))])],
            "unclear",
            "Not all was tried: no forged token in the authorization header is accepted, and a broken signature gives 401. Not tried: cookie id_token.",
        ),
        (
            "a gate checks one, and the app reads another without its signature",
            |it| match it.token().is_some_and(|it| it.is_signed) {
                true => me(read(it.cookie("id_token"))),
                false => refused(),
            },
            vec![("authorization", format!("Bearer {}", access())), cookie(&[("id_token", adas())])],
            "unclear",
            "The token in the authorization header does not sign in without the one in the cookie id_token.",
        ),
        (
            "the same with the other one in a header",
            |it| match it.token().is_some_and(|it| it.is_signed) {
                true => me(read(it.header("x-id-token"))),
                false => refused(),
            },
            vec![("authorization", format!("Bearer {}", access())), ("x-id-token", adas())],
            "unclear",
            "The token in the authorization header does not sign in without the one in the x-id-token header.",
        ),
        (
            "both are checked",
            |it| match it.token().is_some_and(|it| it.is_signed) {
                true => match read(it.cookie("id_token")).filter(|it| it.is_signed) {
                    Some(it) => me(Some(it)),
                    None => StatusCode::FORBIDDEN.into_response(),
                },
                false => refused(),
            },
            vec![("authorization", format!("Bearer {}", access())), cookie(&[("id_token", adas())])],
            "unclear",
            "The token in the authorization header does not sign in without the one in the cookie id_token.",
        ),
        // They end at one moment, so none renews the other, and each goes out alone.
        (
            "either signs in, and nobody looks at the signature of one",
            |it| match it.token().is_some_and(|it| it.is_signed) {
                true => data(),
                false => me(read(it.cookie("id_token"))),
            },
            vec![bearer.clone(), cookie(&[("id_token", signed(json!({ "alg": "HS256" }), claims(), b"of the identity provider"))])],
            "found",
            BROKEN,
        ),
        (
            "either signs in, and both are checked",
            |it| match it.token().is_some_and(|it| it.is_signed) {
                true => data(),
                false => me(read(it.cookie("id_token")).filter(|it| it.is_signed)),
            },
            vec![bearer.clone(), cookie(&[("id_token", access())])],
            "unclear",
            "Not all was tried: no forged token in the authorization header is accepted, and a broken signature gives 401. Not tried: cookie id_token.",
        ),
        (
            "either signs in, the app wants its team, and nobody looks at the signature of the first",
            |it| match (it.cookie("org"), it.token().is_some_and(|it| it.is_signed || takes_none(&it))) {
                ("acme", true) => data(),
                ("acme", false) => me(read(it.cookie("jid")).filter(|it| it.is_signed)),
                _ => (StatusCode::FOUND, [("location", "/choose-org")]).into_response(),
            },
            vec![
                bearer.clone(),
                cookie(&[("jid", signed(json!({ "alg": "HS256" }), json!({ "sub": "1042", "exp": 4200000000u64 }), KEY)), ("org", "acme".to_string())]),
            ],
            "found",
            "Accepted without a signature: alg none gives the same as the signed token, a broken one gives 401.",
        ),
        // Alone it may be what renews the other one, and nobody knows.
        (
            "either signs in, and nobody looks at the signature of the one that is not needed",
            |it| match it.token().is_some_and(|it| it.is_signed) {
                true => data(),
                false => me(read(it.cookie("jid"))),
            },
            vec![
                bearer.clone(),
                cookie(&[("jid", signed(json!({ "alg": "HS256" }), json!({ "sub": "1042", "exp": 4200000000u64 }), KEY))]),
            ],
            "unclear",
            "Not all was tried: no forged token in the authorization header is accepted, and a broken signature gives 401. Not tried: cookie jid.",
        ),
        (
            "others of other apps, which end before it",
            |it| me(read(it.cookie("at"))),
            vec![cookie(&[("a", ends(4000000001)), ("b", ends(4000000002)), ("c", ends(4000000003)), ("at", adas())])],
            "unclear",
            "Not sent without the token in the cookie c: the one in the cookie at may renew it.",
        ),
        (
            "a public page",
            |_| data(),
            vec![bearer.clone(), cookie(&[("id_token", access())])],
            "not_found",
            "The answer is the same without the tokens.",
        ),
        // The word can say who it is, and then nobody has asked for the tokens.
        (
            "a page that is public in one language",
            |it| match it.cookie("lang") {
                "ko" => data(),
                _ => StatusCode::NOT_FOUND.into_response(),
            },
            vec![bearer.clone(), cookie(&[("lang", "ko".to_string())])],
            "unclear",
            "The answer is the same without the token, with cookie lang.",
        ),
        (
            "a public page, and many of them",
            |_| data(),
            vec![cookie(&[
                ("a", ends(4000000001)),
                ("b", ends(4000000002)),
                ("c", ends(4000000003)),
                ("at", adas()),
            ])],
            "not_found",
            "The answer is the same without the tokens.",
        ),
    ];
    hold(&Method::GET, &table).await;
}

/// The answer has the token that it was asked with, and is the person's own.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_that_comes_back_makes_no_other_answer() {
    fn page(it: &Asked, taken: fn(&Read) -> bool, shown: fn(&str) -> String) -> Response {
        match it
            .if_signed_or(taken)
            .filter(|it| it.claims["sub"] == "1042")
        {
            Some(it) => {
                let shown = shown(&it.text);
                let body = format!("<h1>Ada</h1><p>ada@example.com</p><script>app({{\"plan\":\"team\",\"token\":\"{shown}\"}})</script>");
                axum::response::Html(body).into_response()
            }
            None => refused(),
        }
    }
    let sent = || vec![("authorization", format!("Bearer {}", adas()))];
    const NONE: &str = "Accepted without a signature: alg none gives the same as the signed token, a broken one gives 401.";
    const BROKEN: &str = "Accepted with a broken signature: it gives the same as the signed token, no token gives 401. Whose the token is was not tried.";
    let table: Vec<(&str, Shop, Vec<(&'static str, String)>, &str, &str)> = vec![
        ("in a page", |it| page(it, takes_none, str::to_string), sent(), "found", NONE),
        (
            "in JSON, and nobody looks at a signature",
            |it| match it.token().filter(|it| it.claims["sub"] == "1042") {
                Some(it) => json_of(json!({ "user": { "id": 1042, "plan": "team" }, "accessToken": it.text })),
                None => refused(),
            },
            sent(),
            "found",
            BROKEN,
        ),
        (
            "its parts, each by itself",
            |it| match it.token().filter(|it| it.claims["sub"] == "1042") {
                Some(it) => {
                    let parts: Vec<_> = it.text.split('.').collect();
                    json_of(json!({ "id": 1042, "plan": "team", "head": parts[0], "payload": parts[1], "signature": parts[2] }))
                }
                None => refused(),
            },
            sent(),
            "found",
            BROKEN,
        ),
        ("in a link", |it| page(it, takes_none, |it| it.replace('.', "%2E")), sent(), "found", NONE),
        // As the escapejs of Django and the encoders of others write it.
        ("in a script", |it| page(it, takes_none, |it| it.replace('.', "\\u002E").replace('-', "\\u002D")), sent(), "found", NONE),
        // Its first part is that of the token.
        ("beside another one", |it| page(it, takes_none, |it| format!("{it}, {}", signed(json!({ "alg": "HS256", "typ": "JWT" }), json!({ "id": "A-1" }), KEY))), sent(), "found", NONE),
        ("in HTML", |it| page(it, takes_none, |it| it.replace('.', "&#46;").replace('_', "&#x5f;")), sent(), "found", NONE),
        ("it is checked", |it| page(it, |_| false, str::to_string), sent(), "not_found", "No forged token in the authorization header is accepted, and a broken signature gives 401."),
        // Everybody with a token gets this, and their own token back.
        (
            "a gate wants a token, whatever it is",
            |it| match it.token() {
                Some(it) => json_of(json!({ "stores": ["Leeds", "York"], "token": it.text })),
                None => refused(),
            },
            sent(),
            "found",
            BROKEN,
        ),
        (
            "what it was signed with, in the script of a page",
            |it| {
                let own = it.if_signed_or(takes_none).filter(|it| it.claims["sub"] == "1042");
                let state = own.map(|it| json!({ "user": { "id": 1042, "plan": "team" }, "token": { "alg": it.alg } }));
                let state = state.unwrap_or(json!({ "user": null }));
                axum::response::Html(format!("<title>Shop</title><script>window.STATE = {state};</script><p>Shop of Leeds</p>")).into_response()
            },
            sent(),
            "unclear",
            "Alg none gives 200. Only a part is the same.",
        ),
        // Nobody knows each form that a part of a token can have in an answer.
        (
            "what it was signed with",
            |it| match it.if_signed_or(takes_none).filter(|it| it.claims["sub"] == "1042") {
                Some(it) => json_of(json!({ "id": 1042, "email": "ada@example.com", "signed_with": it.alg })),
                None => refused(),
            },
            sent(),
            "unclear",
            "Alg none gives 200. Only a part is the same.",
        ),
    ];
    hold(&Method::GET, &table).await;
    // To a HEAD there is only how long it would be.
    let says = "Alg none gives 200. It has another length.";
    hold(
        &Method::HEAD,
        &[("a page", table[0].1, sent(), "unclear", says)],
    )
    .await;
}

/// An id that the app sends comes back in the answer, and is nothing of the person's.
#[tokio::test(flavor = "multi_thread")]
async fn a_value_that_comes_back_is_not_needed() {
    const ID: &str = "3f2504e0-4f89-41d3-9a0c-0305e82c3301";
    /// What came, or one of its own.
    fn or_new(value: &str) -> String {
        match value.is_empty() {
            true => Uuid::new_v4().to_string(),
            false => value.to_string(),
        }
    }
    let bearer = ("authorization", format!("Bearer {}", adas()));
    let with_cookie = |name: &str| vec![bearer.clone(), ("cookie", format!("{name}={ID}"))];
    const NONE: &str = "Accepted without a signature: alg none gives the same as the signed token, a broken one gives 401.";
    let table: Vec<(&str, Shop, Vec<(&'static str, String)>, &str, &str)> = vec![
        (
            "in the envelope",
            |it| match it.if_signed_or(takes_none) {
                Some(_) => json_of(json!({ "code": 0, "traceId": or_new(it.header("x-call")), "data": { "id": 1042, "plan": "team" } })),
                None => refused(),
            },
            vec![bearer.clone(), ("x-call", ID.to_string())],
            "found",
            NONE,
        ),
        (
            "in a page",
            |it| match it.if_signed_or(takes_none) {
                Some(_) => {
                    let id = or_new(it.header("x-call"));
                    axum::response::Html(format!("<h1>Ada Archer</h1><p>Two orders</p><footer>Call {id}</footer>")).into_response()
                }
                None => refused(),
            },
            vec![bearer.clone(), ("x-call", ID.to_string())],
            "found",
            NONE,
        ),
        (
            "nothing in its place",
            |it| match it.if_signed_or(takes_none) {
                Some(_) => {
                    let id = Some(it.cookie("anonymous")).filter(|it| !it.is_empty());
                    json_of(json!({ "user": { "id": 1042, "plan": "team" }, "anonymousId": id }))
                }
                None => refused(),
            },
            with_cookie("anonymous"),
            "found",
            NONE,
        ),
        (
            "it is checked",
            |it| match it.if_signed_or(|_| false) {
                Some(_) => json_of(json!({ "code": 0, "traceId": or_new(it.header("x-call")), "data": { "id": 1042, "plan": "team" } })),
                None => refused(),
            },
            vec![bearer.clone(), ("x-call", ID.to_string())],
            "not_found",
            "No forged token in the authorization header is accepted, and a broken signature gives 401.",
        ),
        // The value is the name of a field, whoever asks.
        (
            "the name of what is asked for",
            |it| match it.if_signed_or(takes_none) {
                Some(_) => json_of(json!({ "data": { "currentUser": { "id": 1042, "plan": "team" } } })),
                None => refused(),
            },
            vec![bearer.clone(), ("x-operation", "currentUser".to_string())],
            "found",
            NONE,
        ),
        (
            "the name of a field in each row",
            |it| match it.if_signed_or(takes_none) {
                Some(_) => json_of((1..60).map(|day| json!({ "id": day, "created_at": day * 86400 })).collect()),
                None => refused(),
            },
            vec![bearer.clone(), ("cookie", "sort=created_at".to_string())],
            "found",
            NONE,
        ),
        // Without it, or without the token, comes what everybody gets.
        (
            "the name of the part that is the person's",
            |it| {
                let mut all = json!({ "version": "2.1.0", "region": "eu-west", "currency": "GBP" });
                if it.header("x-portal") == "customer" && it.if_signed_or(takes_none).is_some() {
                    all["customer"] = serde_json::from_str(DATA).unwrap();
                }
                json_of(all)
            },
            vec![bearer.clone(), ("x-portal", "customer".to_string())],
            "unclear",
            "The answer is another one without x-portal.",
        ),
        // It says what came, and signs nobody in.
        (
            "the headers that came",
            |it| {
                let came = Some(it.header("authorization")).filter(|it| !it.is_empty());
                let mut all = json!({ "host": "example.com", "accept": "*/*" });
                if let Some(came) = came {
                    all["authorization"] = came.into();
                }
                json_of(json!({ "headers": all }))
            },
            vec![bearer.clone()],
            "unclear",
            "The request without the token gives 200. Only a part is the same.",
        ),
        // It does something else with it.
        (
            "what is in the cart",
            |it| match it.if_signed_or(takes_none) {
                Some(_) => json_of(json!({ "id": 1042, "plan": "team", "cart": if it.cookie("cart").is_empty() { 0 } else { 2 } })),
                None => refused(),
            },
            with_cookie("cart"),
            "unclear",
            "The answer is another one without cookie cart.",
        ),
    ];
    hold(&Method::GET, &table).await;
}

/// An answer that says what is in the token has the claim that was added too.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_that_comes_back_was_read() {
    fn whose(it: &Asked, taken: fn(&Read) -> bool) -> Option<Value> {
        let token = it.if_signed_or(taken)?;
        (token.claims["sub"] == "1042").then_some(token.claims)
    }
    fn added(claims: &Value) -> Option<&String> {
        let mut names = claims.as_object()?.keys();
        names.find(|it| super::super::has_random_name(it))
    }
    let sent = || vec![("authorization", format!("Bearer {}", adas()))];
    const BROKEN: &str = "Accepted with a broken signature: it gives the same as the signed token, no token gives 401. Whose the token is was not tried.";
    fn page(it: &Asked, taken: fn(&Read) -> bool) -> Response {
        let Some(Value::Object(claims)) = whose(it, taken) else {
            return refused();
        };
        let rows = claims
            .iter()
            .map(|(name, value)| format!("<tr><td>{name}</td><td>{value}</td></tr>"));
        axum::response::Html(format!("<table>{}</table>", rows.collect::<String>())).into_response()
    }
    let table: Vec<(&str, Shop, Vec<(&'static str, String)>, &str, &str)> = vec![
        (
            "the claims",
            |it| whose(it, |_| true).map_or_else(refused, json_of),
            sent(),
            "found",
            BROKEN,
        ),
        (
            "the claims in an answer",
            |it| whose(it, |_| true).map_or_else(refused, |it| json_of(json!({ "active": true, "claims": it }))),
            sent(),
            "found",
            BROKEN,
        ),
        (
            "a page of them",
            |it| page(it, |_| true),
            sent(),
            "found",
            BROKEN,
        ),
        // A signature is looked at, and one without any is taken.
        (
            "a page of them, and alg none is taken",
            |it| page(it, takes_none),
            sent(),
            "found",
            "Accepted without a signature: alg none gives the same as the signed token, a broken one gives 401.",
        ),
        (
            "the claims, and what the app gives the person",
            |it| whose(it, |_| true).map_or_else(refused, |it| json_of(json!({ "authorities": ["ROLE_USER"], "claims": it }))),
            sent(),
            "found",
            BROKEN,
        ),
        (
            "they are checked",
            |it| whose(it, |_| false).map_or_else(refused, json_of),
            sent(),
            "not_found",
            "No forged token in the authorization header is accepted, and a broken signature gives 401.",
        ),
        // It quotes what it refuses.
        (
            "it knows each claim",
            |it| match whose(it, |_| true) {
                Some(it) => match added(&it) {
                    Some(name) => json_of(json!({ "error": format!("no such claim: {name}") })),
                    None => data(),
                },
                None => refused(),
            },
            sent(),
            "unclear",
            "A broken signature gives the same, and a changed payload gives another answer.",
        ),
        (
            "it fails for a claim that it does not know",
            |it| match whose(it, |_| true) {
                Some(it) if added(&it).is_some() => StatusCode::BAD_GATEWAY.into_response(),
                Some(_) => data(),
                None => refused(),
            },
            sent(),
            "unclear",
            "A broken signature gives the same, and a changed payload gives 502. The server did not answer it.",
        ),
    ];
    hold(&Method::GET, &table).await;
}

/// What renews a token is good for one use, and the browser still has it.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_goes_out_that_renews_the_token() {
    // Whoever has no good `at` gets one for the other cookie.
    let shop: Shop = |it| {
        let own = read(it.cookie("at")).filter(|it| it.is_signed);
        match own.is_some()
            || ["rt", "jid", "refresh_token", "remember_me", "invitation"]
                .iter()
                .any(|name| !it.cookie(name).is_empty())
        {
            true => data(),
            false => refused(),
        }
    };
    let long = |claims: Value| signed(json!({ "alg": "HS256" }), claims, KEY);
    let none = "No forged token in the cookie at is accepted, and a broken signature gives 401.";
    let but = "Not all was tried: no forged token in the cookie at is accepted, and a broken signature gives 401. Not tried";
    for (name, value, came, says) in [
        (
            "rt",
            "3f9a8b7c6d5e4f3a2b1c".to_string(),
            "not_found",
            none.to_string(),
        ),
        (
            "refresh_token",
            long(json!({ "sub": "1042", "exp": 4000000000u64 })),
            "unclear",
            format!("{but}: cookie refresh_token."),
        ),
        // What signs in for months renews a session too, and an invitation is for one use.
        (
            "remember_me",
            long(json!({ "sub": "1042", "exp": 4000000000u64 })),
            "unclear",
            format!("{but}: cookie remember_me."),
        ),
        (
            "invitation",
            long(json!({ "sub": "1042", "exp": 4000000000u64 })),
            "unclear",
            format!("{but}: cookie invitation."),
        ),
        (
            "jid",
            long(json!({ "sub": "1042", "token_type": "refresh", "exp": 4000000000u64 })),
            "unclear",
            format!("{but}: cookie jid."),
        ),
        (
            "jid",
            long(json!({ "sub": "1042", "exp": 4200000000u64 })),
            "unclear",
            format!("{but}: cookie jid."),
        ),
    ] {
        for cookie in [
            format!("at={}; {name}={value}", adas()),
            format!("{name}={value}; at={}", adas()),
        ] {
            let site = Site::with(shop).await;
            let answer = site.tried(&Method::GET, &[("cookie", &cookie)]).await;
            for (row, _) in site.app.sent().await {
                let sent = row.request.header_value("cookie").unwrap_or_default();
                let is_renewed = sent.contains(&value) && !sent.contains(&adas());
                assert!(!is_renewed, "{name}: #{}", row.sequence);
            }
            assert_eq!(
                (&answer["came"], &answer["says"]),
                (&json!(came), &json!(says))
            );
        }
    }
}

/// A server counts what it is given. All that may sign in beside a token goes out
/// in the person's own request alone, and never beside a forged one.
#[tokio::test(flavor = "multi_thread")]
async fn what_may_renew_the_token_is_only_in_the_request_as_it_is() {
    fn renews(it: &Asked, access: &str) -> Response {
        match read(it.cookie(access)).is_some_and(|it| it.is_signed) || !it.cookie("rt").is_empty()
        {
            true => data(),
            false => refused(),
        }
    }
    let later = || {
        signed(
            json!({ "alg": "HS256" }),
            json!({ "sub": "1042", "exp": 4200000000u64 }),
            KEY,
        )
    };
    let endless = |name: &str| signed(json!({ "alg": "HS256" }), json!({ name: "1042" }), KEY);
    let none = "No forged token in the cookie at is accepted, and a broken signature gives 401.";
    let but = "Not all was tried: no forged token in the cookie at is accepted, and a broken signature gives 401. Not tried";
    let not_without = |others: &str| format!("The token does not sign in without {others}.");
    const RT: &str = "rt=rt-3f9a8b7c6d5e4f3a2b1c";
    let table: [(&str, Shop, String, &str, String); 14] = [
        (
            "the app wants its team",
            |it| match it.cookie("org") {
                "acme" => renews(it, "at"),
                _ => (StatusCode::FOUND, [("location", "/choose-org")]).into_response(),
            },
            format!("at={}; {RT}; org=acme", adas()),
            "not_found",
            none.to_string(),
        ),
        (
            "one that is not random, and has what signs in",
            |it| match it.cookie("tenant") {
                "acme" => match read(it.cookie("at")).is_some_and(|it| it.is_signed)
                    || !it.cookie("remember-me").is_empty()
                {
                    true => data(),
                    false => refused(),
                },
                _ => StatusCode::BAD_REQUEST.into_response(),
            },
            format!("at={}; remember-me=c2VyaWVz:dG9rZW4x; tenant=acme", adas()),
            "not_found",
            none.to_string(),
        ),
        // By chance a random one has letters alone, and another one has words.
        (
            "letters alone",
            |it| match it.cookie("org") {
                "acme" => renews(it, "at"),
                _ => refused(),
            },
            format!("at={}; rt=hlqsywmwqkmf; org=acme", adas()),
            "not_found",
            none.to_string(),
        ),
        (
            "words, and the app wants them",
            |it| match it.cookie("rt") {
                "correct-horse" => renews(it, "at"),
                _ => refused(),
            },
            format!(
                "at={}; rt=correct-horse; org=acme; at_ends=2026-12-30T10:00:00.000Z",
                adas()
            ),
            "unclear",
            not_without("cookie rt"),
        ),
        (
            "a cookie without a name",
            |it| match it.header("cookie").contains("9c1f77e0b24d5e9a6c3f9a1c") {
                true => me(read(it.cookie("at")).filter(|it| it.is_signed)),
                false => refused(),
            },
            format!("at={}; 9c1f77e0b24d5e9a6c3f9a1c; org=acme", adas()),
            "unclear",
            not_without("a cookie without a name"),
        ),
        // The end of a value in base64 is no name before one.
        (
            "a cookie without a name that ends like one in base64",
            |it| match it.header("cookie").contains("OWMxZjc3ZTBiMjRkNWU5YQ") {
                true => me(read(it.cookie("at")).filter(|it| it.is_signed)),
                false => refused(),
            },
            format!("at={}; OWMxZjc3ZTBiMjRkNWU5YQ==; org=acme", adas()),
            "unclear",
            not_without("a cookie without a value"),
        ),
        // It begins like one that counts visits.
        (
            "the session of an app called gallery",
            |it| match it.cookie("_gallery_session").is_empty() {
                true => refused(),
                false => me(read(it.cookie("at"))),
            },
            format!("at={}; _gallery_session=5f0b7c1d9e3a4b6c8d2e", adas()),
            "unclear",
            not_without("cookie _gallery_session"),
        ),
        // As the filter of a proxy has them: where one is missing, the rest is wrong.
        (
            "a signature over all of them",
            |it| {
                let is_whole = ["at", "id", "rt", "hmac"]
                    .iter()
                    .all(|name| !it.cookie(name).is_empty());
                match is_whole && read(it.cookie("at")).is_some_and(|it| it.is_signed)
                    || !it.cookie("rt").is_empty()
                {
                    true if is_whole => data(),
                    true => json_of(json!({ "renewed": true })),
                    false => refused(),
                }
            },
            format!(
                "hmac=Qm7Zt2Kx9Lp4Wv8Rb3Ns6Yd1; at={}; id={}; {RT}; expires=4102444800",
                adas(),
                early_anon()
            ),
            "unclear",
            "The tokens do not sign in without cookie hmac, cookie rt.".to_string(),
        ),
        (
            "two tokens that are both checked",
            |it| match read(it.cookie("id_token")).is_some_and(|it| it.is_signed) {
                true => renews(it, "at"),
                false => refused(),
            },
            format!(
                "at={}; id_token={}; {RT}",
                adas(),
                signed(
                    json!({ "alg": "HS256" }),
                    json!({ "aud": "web", "exp": 4100000000u64 }),
                    KEY
                )
            ),
            "unclear",
            "Not sent without the token in the cookie id_token: the one in the cookie at may renew it."
                .to_string(),
        ),
        // What renews it is a token too, and does not say so.
        (
            "a later token, and the app wants its team",
            |it| match (
                it.cookie("org"),
                ["at", "jid"]
                    .iter()
                    .any(|name| read(it.cookie(name)).is_some_and(|it| it.is_signed)),
            ) {
                ("acme", true) => data(),
                ("acme", false) => refused(),
                _ => (StatusCode::FOUND, [("location", "/choose-org")]).into_response(),
            },
            format!("at={}; jid={}; org=acme", adas(), later()),
            "unclear",
            format!("{but}: cookie jid."),
        ),
        (
            "a later token that the app wants too",
            |it| match it.cookie("jid").is_empty() {
                true => (StatusCode::FOUND, [("location", "/login")]).into_response(),
                false => me(read(it.cookie("at")).filter(|it| it.is_signed)),
            },
            format!("at={}; jid={}", adas(), later()),
            "unclear",
            "Not sent without the token in the cookie at: the one in the cookie jid may renew it."
                .to_string(),
        ),
        (
            "neither says when it ends",
            |it| me(read(it.cookie("at")).filter(|it| it.is_signed)),
            format!("jid={}; at={}", endless("jti"), endless("sub")),
            "unclear",
            "Not sent without the token in the cookie at: the one in the cookie jid may renew it."
                .to_string(),
        ),
        (
            "a later token, a session and the team",
            |it| match it.cookie("org") {
                "acme" => renews(it, "at"),
                _ => (StatusCode::FOUND, [("location", "/choose-org")]).into_response(),
            },
            format!("at={}; jid={}; {RT}; org=acme", adas(), later()),
            "unclear",
            format!("{but}: cookie jid."),
        ),
        (
            "the token is bound to another cookie",
            |it| match it.cookie("fgp").is_empty() {
                true => refused(),
                false => me(read(it.cookie("at")).filter(|it| it.is_signed)),
            },
            format!("at={}; fgp=5f0b7c1d9e3a4b6c8d2e", adas()),
            "unclear",
            not_without("cookie fgp"),
        ),
    ];
    let mut wrong = Vec::new();
    for (name, shop, cookie, came, says) in &table {
        let site = Site::with(*shop).await;
        let answer = site.tried(&Method::GET, &[("cookie", cookie)]).await;
        if answer["came"] != *came || answer["says"] != *says {
            wrong.push(format!("{name}: {}: {}", answer["came"], answer["says"]));
        }
        for (row, _) in site.app.sent().await {
            let sent = row.request.header_value("cookie").unwrap_or_default();
            let has = |name: &str| {
                sent.split("; ")
                    .any(|it| it.starts_with(&format!("{name}=")))
            };
            let may_renew = ["rt", "remember-me", "hmac", "fgp", "_gallery_session"]
                .iter()
                .any(|name| has(name));
            let is_good = sent.contains(&adas()) || sent.contains(&endless("sub"));
            if may_renew && sent != *cookie || has("jid") && !is_good {
                wrong.push(format!(
                    "{name}: #{} went out without the rest",
                    row.sequence
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A refusal can come as 200, and say more to a bad token than to none. Only a
/// whole value of the person's own is a part of their answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_with_status_200_is_one() {
    fn envelope(it: &Asked, taken: fn(&Read) -> bool) -> Response {
        json_of(match (it.if_signed_or(taken), it.token()) {
            (Some(_), _) => {
                json!({ "code": 0, "msg": "ok", "data": { "id": 1042, "email": "ada@example.com", "note": "Please sign the invoice again" } })
            }
            (None, Some(_)) => {
                json!({ "code": 40102, "msg": "Invalid token, please sign in again", "data": null })
            }
            _ => json!({ "code": 40101, "msg": "Token missing", "data": null }),
        })
    }
    fn page(it: &Asked, taken: fn(&Read) -> bool) -> Response {
        let body = match (it.if_signed_or(taken), it.token()) {
            (Some(_), _) => "<h1>Your orders</h1><p>Ada Archer</p><p>A-1</p><footer>Your session ends at noon</footer>",
            (None, Some(_)) => "<h1>Sign in</h1><p>Your session has ended. Sign in again.</p>",
            _ => "<h1>Sign in</h1><p>Welcome</p>",
        };
        axum::response::Html(format!(
            "<nav><a href=/>Home</a><a href=/orders>Orders</a></nav>{body}"
        ))
        .into_response()
    }
    fn is_in(it: &Asked, taken: fn(&Read) -> bool) -> Response {
        let is_in = it.if_signed_or(taken).is_some();
        match it.token() {
            Some(_) => {
                json_of(json!({ "authenticated": is_in, "user": is_in.then_some("Ada Archer") }))
            }
            None => refused(),
        }
    }
    // Without a token it leads to the sign-in, and each page has the menu.
    fn leads(it: &Asked, taken: fn(&Read) -> bool) -> Response {
        match it.token() {
            Some(_) => page(it, taken),
            None => (StatusCode::FOUND, [("location", "/login")]).into_response(),
        }
    }
    // It quotes the token that it refuses.
    fn quotes(it: &Asked, taken: fn(&Read) -> bool) -> Response {
        json_of(match (it.if_signed_or(taken), it.token()) {
            (Some(it), _) => json!({ "user": { "id": 1042, "plan": "team" }, "token": it.text }),
            (None, Some(it)) => json!({ "error": "bad token", "token": it.text }),
            _ => json!({ "error": "no token" }),
        })
    }
    let sent = || vec![("authorization", format!("Bearer {}", adas()))];
    const NONE: &str = "Accepted without a signature: alg none gives the same as the signed token, a broken one gives another answer.";
    const CHECKED: &str = "No forged token in the authorization header is accepted, and a broken signature gives another answer.";
    let table: Vec<(&str, Shop, Vec<(&'static str, String)>, &str, &str)> = vec![
        (
            "an envelope",
            |it| envelope(it, takes_none),
            sent(),
            "found",
            NONE,
        ),
        (
            "an envelope, checked",
            |it| envelope(it, |_| false),
            sent(),
            "not_found",
            CHECKED,
        ),
        ("a page", |it| page(it, takes_none), sent(), "found", NONE),
        (
            "a page, checked",
            |it| page(it, |_| false),
            sent(),
            "not_found",
            CHECKED,
        ),
        (
            "whether somebody is in",
            |it| is_in(it, takes_none),
            sent(),
            "found",
            NONE,
        ),
        (
            "whether somebody is in, checked",
            |it| is_in(it, |_| false),
            sent(),
            "not_found",
            CHECKED,
        ),
    ];
    hold(&Method::GET, &table).await;
    // To a HEAD there is only how long each is.
    hold(&Method::HEAD, &table).await;
    let quoted: Vec<(&str, Shop, Vec<(&'static str, String)>, &str, &str)> = vec![
        (
            "it quotes the token",
            |it| quotes(it, takes_none),
            sent(),
            "found",
            NONE,
        ),
        (
            "it quotes the token, checked",
            |it| quotes(it, |_| false),
            sent(),
            "not_found",
            CHECKED,
        ),
        (
            "each page has the menu",
            |it| leads(it, takes_none),
            sent(),
            "found",
            NONE,
        ),
        (
            "each page has the menu, checked",
            |it| leads(it, |_| false),
            sent(),
            "unclear",
            "A broken signature gives 200. Only a part is the same.",
        ),
    ];
    hold(&Method::GET, &quoted).await;
}

/// The answer to the token alone has to be the person's own in whole, and so has
/// that to a forged one.
#[tokio::test(flavor = "multi_thread")]
async fn a_part_of_the_answer_is_another_answer() {
    fn is_whole(it: &Asked) -> bool {
        !it.cookie("sid").is_empty() && it.token().is_some_and(|it| it.is_signed)
    }
    let with_session = || {
        vec![
            ("authorization", format!("Bearer {}", adas())),
            ("cookie", SID.to_string()),
        ]
    };
    let bearer = || vec![("authorization", format!("Bearer {}", adas()))];
    const ALONE: &str = "The answer is another one without cookie sid.";
    let table: Vec<(&str, Shop, Vec<(&'static str, String)>, &str, &str)> = vec![
        // Without the session it says who it was, by the token as it stands.
        (
            "it asks to sign in again",
            |it| match (is_whole(it), it.token()) {
                (true, _) => json_of(
                    json!({ "status": "ok", "user": { "name": "Ada", "email": "ada@example.com" }, "orders": ["A-1", "A-7"] }),
                ),
                (false, Some(token)) => json_of(
                    json!({ "status": "reauth", "user": { "name": "Ada", "email": token.claims["email"] }, "next": "/reauth" }),
                ),
                _ => refused(),
            },
            with_session(),
            "unclear",
            ALONE,
        ),
        (
            "welcome back",
            |it| {
                match (is_whole(it), it.token()) {
                (true, _) => axum::response::Html("<h1>Ada Archer</h1><p>ada@example.com</p><ul><li>A-1<li>A-7</ul><p>Card ending 4242</p>").into_response(),
                (false, Some(_)) => axum::response::Html("<h1>Welcome back, Ada Archer</h1><p>ada@example.com</p><a href=/start>Continue</a>").into_response(),
                _ => (StatusCode::FOUND, [("location", "/login")]).into_response(),
            }
            },
            with_session(),
            "unclear",
            ALONE,
        ),
        // The proxy failed once, and the token has signed in all the same.
        (
            "a proxy that fails for the token alone",
            |it| match it.cookie("sid").is_empty() && it.count == 2 {
                true => StatusCode::BAD_GATEWAY.into_response(),
                false => me(it.if_signed_or(|_| false)),
            },
            with_session(),
            "unclear",
            "The request without cookie sid gives 502. The server did not answer it.",
        ),
        // What shows the refusal is a field that changes by itself.
        (
            "it says when it has checked the token",
            |it| match it.token() {
                Some(token) => {
                    let at = token.is_signed.then(|| {
                        format!(
                            "2026-12-30T10:00:{:02}.{:03}Z",
                            it.count % 60,
                            it.count * 37 % 1000
                        )
                    });
                    json_of(json!({ "claims": token.claims, "verified_at": at }))
                }
                None => refused(),
            },
            bearer(),
            "unclear",
            "A broken signature gives 200. Only a part is the same.",
        ),
    ];
    hold(&Method::GET, &table).await;
}

/// An app that reads no signature can make an account for a name that it does not
/// know, or find that of somebody else where there is none. So each token says of
/// the person what theirs does.
#[tokio::test(flavor = "multi_thread")]
async fn no_token_goes_out_that_names_anybody_else() {
    let kept: Shop = |it| {
        let own = read(&adas()).unwrap().signature;
        me(it.token().filter(|it| it.signature == own))
    };
    for shop in [
        |it: &Asked| me(it.token()),
        kept,
        |it: &Asked| me(it.if_signed_or(|_| false)),
    ] {
        let site = Site::with(shop).await;
        let bearer = format!("Bearer {}", adas());
        site.tried(&Method::GET, &[("authorization", &bearer)])
            .await;
        for (row, _) in site.app.sent().await {
            let sent = row.request.header_value("authorization");
            let Some(token) = sent.and_then(|it| read(it.strip_prefix("Bearer ")?)) else {
                assert_eq!(sent, None, "#{}", row.sequence);
                continue;
            };
            let mut its = token.claims.as_object().unwrap().clone();
            its.retain(|name, _| !super::super::has_random_name(name));
            assert_eq!(Value::Object(its), claims(), "#{}", row.sequence);
        }
    }
}

/// The token signs in by itself, and the page it opens is in another language.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_that_opens_another_page_goes_out_alone() {
    fn page(it: &Asked, taken: fn(&Read) -> bool) -> Response {
        let own = read(it.cookie("at")).filter(|it| it.is_signed || taken(it));
        if own.is_none() && it.cookie("rt").is_empty() {
            return (StatusCode::FOUND, [("location", "/login")]).into_response();
        }
        let [hello, orders] = match it.cookie("locale") {
            "ko" => ["안녕하세요", "주문 두 건이 있습니다"],
            _ => ["Hello", "You have two orders"],
        };
        let body = format!("<h1>{hello} Ada</h1><p>{orders}</p><p>ada@example.com</p>");
        axum::response::Html(body).into_response()
    }
    let cookie = format!("at={}; rt=3f9a8b7c6d5e4f3a2b1c; locale=ko", adas());
    let table: [(Shop, &str, &str); 2] = [
        (
            |it| page(it, |_| false),
            "not_found",
            "No forged token in the cookie at is accepted, and a broken signature gives 302.",
        ),
        (
            |it| page(it, takes_none),
            "found",
            "Accepted without a signature: alg none gives the same as the signed token, a broken one gives 302.",
        ),
    ];
    for (shop, came, says) in table {
        let site = Site::with(shop).await;
        let answer = site.tried(&Method::GET, &[("cookie", &cookie)]).await;
        assert_eq!(
            (&answer["came"], &answer["says"]),
            (&json!(came), &json!(says))
        );
        for (row, _) in site.app.sent().await {
            let sent = row.request.header_value("cookie").unwrap_or_default();
            assert!(
                !sent.contains("rt=") || sent.contains(&adas()),
                "#{}",
                row.sequence
            );
        }
    }
}

/// What there is no use to begin with is told before anything goes out.
#[tokio::test(flavor = "multi_thread")]
async fn it_does_not_begin_where_it_can_only_do_harm() {
    let ended = signed(
        json!({ "alg": "HS256" }),
        json!({ "sub": "1042", "exp": 1700000000 }),
        KEY,
    );
    let own = adas();
    let bearer = format!("Bearer {own}");
    let site = Site::with(|it| me(it.token())).await;
    let escaped = own.replace('.', "%2E");
    for (path, sent, why) in [
        (
            "/api/me".to_string(),
            vec![("cookie", format!("at={ended}; rt=3f9a8b7c6d5e4f3a2b1c"))],
            "The token in the cookie at has ended, and cookie rt may renew it.",
        ),
        // The refresh token goes wherever the other one does.
        (
            "/api/me".to_string(),
            vec![("cookie", format!("session=%7B%22access_token%22%3A%22{own}%22%2C%22refresh_token%22%3A%22rt-3f9a8b7c6d5e4f3a2b1c%22%7D"))],
            "The cookie session has something beside the token that may renew it.",
        ),
        (
            "/api/me".to_string(),
            vec![("cookie", format!("sb=%5B%22{own}%22%2C%22hlqsywmwqkmf%22%2Cnull%5D"))],
            "The cookie sb has something beside the token that may renew it.",
        ),
        (
            format!("/api/me?access_token={own}"),
            vec![("authorization", bearer.clone())],
            "The token in the authorization header stands in the address too.",
        ),
        (
            format!("/api/me?access_token={escaped}"),
            vec![("authorization", bearer.clone())],
            "The token in the authorization header stands in the address too.",
        ),
    ] {
        let sent: Vec<_> = sent.iter().map(|(name, value)| (*name, &**value)).collect();
        let id = site.app.walk(&path, &sent).await;
        for preview in [true, false] {
            assert_eq!(site.asked(id, preview).await, Err(why.to_string()));
        }
    }
    assert!(site.app.sent().await.is_empty());
    // Nothing is beside this one, and not each server looks when it ends.
    let id = site
        .app
        .walk("/api/me", &[("authorization", &format!("Bearer {ended}"))])
        .await;
    assert_eq!(site.asked(id, false).await.unwrap()["came"], "found");
    // Another one in the address stays there, and is named.
    let path = format!("/api/me?invite={}", other(json!({ "invite": 7 })));
    let site = Site::with(|it| me(it.if_signed_or(|_| false))).await;
    let id = site.app.walk(&path, &[("authorization", &bearer)]).await;
    let answer = site.asked(id, false).await.unwrap();
    let says = "Not all was tried: no forged token in the authorization header is accepted, and a broken signature gives 401. Not tried: address.";
    assert_eq!(
        (&answer["came"], &answer["says"]),
        (&json!("unclear"), &json!(says))
    );
}

/// A token that had ended when the answer came was not asked for. One that has
/// ended since is what another one there may renew.
#[tokio::test(flavor = "multi_thread")]
async fn an_ended_token_keeps_no_other_one_from_being_tried() {
    let ended = |claims: Value| signed(json!({ "alg": "HS256" }), claims, KEY);
    let old = ended(json!({ "app": "legacy", "exp": 1700000000 }));
    let bearer = format!("Bearer {}", adas());
    let cookies = format!("legacy_jwt={old}; {SID}");
    let sent = [("authorization", &*bearer), ("cookie", &*cookies)];
    let site = Site::with(|it| me(it.token())).await;
    let answer = site.tried(&Method::GET, &sent).await;
    assert_eq!(answer["came"], "found", "{answer}");
    let site = Site::with(|it| me(it.if_signed_or(|_| false))).await;
    let answer = site.tried(&Method::GET, &sent).await;
    let says = "Not all was tried: no forged token in the authorization header is accepted, and a broken signature gives 401. Not tried: cookie legacy_jwt.";
    assert_eq!(
        (&answer["came"], &answer["says"]),
        (&json!("unclear"), &json!(says))
    );

    let site = Site::with(|_| refused()).await;
    let answer = site.tried(&Method::GET, &sent).await;
    assert_eq!(answer["says"], "Looks signed out.");

    let before = site.app.sent().await.len();
    let id = site.app.walk("/api/me", &sent).await;
    let why =
        "The token in the cookie legacy_jwt has ended, and cookie sid, authorization may renew it.";
    let captured = site.app.session.store.get(id).await.unwrap();
    let mut since = captured.clone();
    (since.id, since.started_at) = (
        Uuid::new_v4(),
        chrono::DateTime::from_timestamp(1690000000, 0).unwrap(),
    );
    let mut renewed = captured;
    renewed.id = Uuid::new_v4();
    renewed
        .response
        .as_mut()
        .unwrap()
        .headers
        .push(HeaderRecord {
            name: "Set-Cookie".to_string(),
            value: "sid=9c8b7a6d5e4f3a2b1c0d".to_string(),
        });
    for record in [since, renewed] {
        let id = record.id;
        site.app.session.store.insert(record).await;
        assert_eq!(site.asked(id, false).await, Err(why.to_string()));
    }
    assert_eq!(site.app.sent().await.len(), before);
}

/// A value that has more than its token in it stays whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_that_shares_its_cookie_is_not_tried() {
    let site = Site::with(|it| me(it.if_signed_or(|_| false))).await;
    let bearer = format!("Bearer {}", adas());
    let both = format!(
        "session=%7B%22at%22%3A%22{}%22%2C%22rt%22%3A%22rt-3f9a8b7c6d5e4f3a2b1c%22%7D",
        early_anon()
    );
    let sent = [("authorization", &*bearer), ("cookie", &*both)];
    let answer = site.tried(&Method::GET, &sent).await;
    let says = "Not all was tried: no forged token in the authorization header is accepted, and a broken signature gives 401. Not tried: cookie session.";
    assert_eq!(
        (&answer["came"], &answer["says"]),
        (&json!("unclear"), &json!(says))
    );
}

/// Puts what a server gives everybody in History.
async fn give(site: &Site, host: &str, path: &str, body: &str) {
    let id = site.app.walk(path, &[]).await;
    let mut record = site.app.session.store.get(id).await.unwrap();
    record.id = Uuid::new_v4();
    record.host = match host {
        "" => record.host,
        host => host.to_string(),
    };
    let type_is = [(
        "content-type".parse().unwrap(),
        "application/json".parse().unwrap(),
    )];
    let headers = type_is.into_iter().collect();
    let message = MessageRecord::from_headers_and_body(&headers, body.as_bytes(), body.len());
    record.response = Some(message);
    site.app.session.store.insert(record).await;
}

/// The key as the code of a server has it.
fn as_the_server_has_it(byte: u8) -> String {
    let n = rsa::BigUint::from_bytes_be(&[byte; 256]);
    let key = rsa::RsaPublicKey::new(n, 65537u32.into()).unwrap();
    key.to_public_key_pem(rsa::pkcs8::LineEnding::LF).unwrap()
}

/// The same key as openssl and older libraries write one of RSA.
fn as_an_older_server_has_it(byte: u8) -> String {
    use rsa::{pkcs1::EncodeRsaPublicKey, pkcs8::DecodePublicKey};
    let key = rsa::RsaPublicKey::from_public_key_pem(&as_the_server_has_it(byte)).unwrap();
    key.to_pkcs1_pem(rsa::pkcs8::LineEnding::LF).unwrap()
}

/// An RS256 token as HS256 with the public key as the secret, where HTTP has it.
#[tokio::test(flavor = "multi_thread")]
async fn it_signs_with_the_public_key_that_http_has() {
    fn takes(it: &Asked, key: fn() -> String) -> Response {
        me(it
            .token()
            .filter(|it| it.text == rs256() || is_hs256_with(it, &key())))
    }
    let two: Shop = |it| takes(it, || as_the_server_has_it(0xab));
    let trimmed: Shop = |it| takes(it, || as_the_server_has_it(0xab).trim_end().to_string());
    let older: Shop = |it| takes(it, || as_an_older_server_has_it(0xab));
    let older_trimmed: Shop = |it| {
        takes(it, || {
            as_an_older_server_has_it(0xab).trim_end().to_string()
        })
    };
    let jwks = json!({ "keys": [jwk("one", 0xcd), jwk("two", 0xab)] }).to_string();
    let pem = as_the_server_has_it(0xab);
    let path = "/.well-known/jwks.json";
    // By an address, which others can open too.
    let found = "Accepted with the public key as its secret: HS256 with the public key of {address} gives the same as the signed token, a broken one gives 401.".to_string();
    const NONE: &str = "No forged token in the authorization header is accepted, and a broken signature gives 401.";
    let untried = format!(
        "{NONE} The public key of the token in the authorization header was not tried as a secret, \
         as Sniper found none in HTTP that it can use."
    );
    let bearer = format!("Bearer {}", rs256());
    for (name, shop, host, path, body, says) in [
        ("a JWKS", two, "", path, &*jwks, found.clone()),
        (
            "the server has no line break at its end",
            trimmed,
            "",
            path,
            &jwks,
            found.clone(),
        ),
        (
            "the server has it as RSA PUBLIC KEY",
            older,
            "",
            path,
            &jwks,
            found.clone(),
        ),
        (
            "and HTTP as a PEM",
            older_trimmed,
            "",
            "/public.pem",
            &pem,
            found.clone(),
        ),
        (
            "the issuer has it",
            two,
            "keys.example.com",
            path,
            &jwks,
            found.clone(),
        ),
        (
            "the key as it stands",
            two,
            "",
            "/public.pem",
            &pem,
            found.clone(),
        ),
        (
            "keys by their names",
            two,
            "",
            "/certs",
            &json!({ "one": as_the_server_has_it(0xcd), "two": pem }).to_string(),
            found.clone(),
        ),
        (
            "HTTP has none",
            two,
            "",
            "/api/other",
            &jwks,
            untried.clone(),
        ),
        (
            "the key of another site",
            two,
            "keys.example.org",
            path,
            &jwks,
            untried.clone(),
        ),
        (
            "it has another name",
            two,
            "",
            path,
            &json!({ "keys": [jwk("one", 0xab)] }).to_string(),
            untried.clone(),
        ),
        (
            "it is refused",
            |it| me(it.token().filter(|it| it.text == rs256())),
            "",
            path,
            &jwks,
            NONE.to_string(),
        ),
    ] {
        let site = Site::with(shop).await;
        give(&site, host, path, body).await;
        let answer = site
            .tried(&Method::GET, &[("authorization", &bearer)])
            .await;
        let shop = site.app.shop.to_string();
        let host = if host.is_empty() { &shop } else { host };
        let says = says.replace("{address}", &format!("http://{host}{path}"));
        assert_eq!(answer["says"], says, "{name}");
        // The forms of the key go out only where HTTP has it.
        if says.starts_with(NONE) {
            let count = if says == NONE { 11 } else { 7 };
            assert_eq!(answer["sent"], 2 + 1 + count + 1, "{name}");
        }
    }
}

/// The bytes are those that openssl gives for these keys.
#[test]
fn a_key_is_written_as_others_write_it() {
    let ec = json!({
        "kty": "EC", "crv": "P-256",
        "x": "jvOnpH4KOeTJiSEJSiucRsg-_B4s7ct2DtPkpsAAMUw", "y": "Kag16zw4BY3UNAy9mfP-eB23N8cY7cz5lM8EvAqDf1w",
    });
    let pem = "-----BEGIN PUBLIC KEY-----\n\
        MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEjvOnpH4KOeTJiSEJSiucRsg+/B4s\n\
        7ct2DtPkpsAAMUwpqDXrPDgFjdQ0DL2Z8/54Hbc3xxjtzPmUzwS8CoN/XA==\n\
        -----END PUBLIC KEY-----\n";
    assert_eq!(of_jwk(&ec), [pem]);
    assert_eq!(of_jwk(&jwk("one", 0xab)), [as_the_server_has_it(0xab)]);
    let key = rcgen::KeyPair::generate().unwrap();
    let certificate = rcgen::CertificateParams::default()
        .self_signed(&key)
        .unwrap();
    let [own, whole] = [key.public_key_pem(), certificate.pem()].map(|it| it.replace("\r\n", "\n"));
    assert_eq!(keys_in(&whole, None), [own, whole.clone()]);
    let base64: String = whole.lines().filter(|it| !it.starts_with('-')).collect();
    let by_x5c = json!({ "keys": [{ "kty": "RSA", "x5c": [base64] }] }).to_string();
    assert_eq!(keys_in(&by_x5c, None), [whole]);
}

/// It is known by its name, or by the claim for what a token is, and by no other.
#[test]
fn a_refresh_token_is_none_of_those_that_sign_in() {
    let table = [
        ("at", json!({ "typ": "Bearer" }), true),
        ("at", json!({ "authenticationType": "REFRESH_TOKEN" }), true),
        ("at", json!({ "token_type": "refresh" }), false),
        ("at", json!({ "typ": "Refresh" }), false),
        ("my-refresh-token", json!({}), false),
        ("refreshToken", json!({}), false),
    ];
    for (name, claims, signs_in) in table {
        let header = HeaderRecord {
            name: "cookie".to_string(),
            value: format!("{name}={}", other(claims.clone())),
        };
        assert_eq!(has_one(&[header]), signs_in, "{name}: {claims}");
    }
}

/// Nothing is sent for a secret of the list, and the scan has said what it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_known_secret_is_told_and_nothing_is_sent_for_it() {
    fn token() -> String {
        signed(json!({ "alg": "HS256" }), claims(), b"secret")
    }
    let site = Site::with(|it| me(it.token().filter(|it| it.text == token()))).await;
    let bearer = format!("Bearer {}", token());
    let id = site
        .app
        .walk("/api/me", &[("authorization", &bearer)])
        .await;
    let answer = site.asked(id, false).await.unwrap();
    let says = "Signed with a known secret. No forged token in the authorization header is accepted, and a broken signature gives 401.";
    assert_eq!(
        (&answer["says"], &answer["came"]),
        (&json!(says), &json!("found"))
    );
    assert_eq!(answer["sent"], 2 + 1 + 7 + 1);
    let all = site.app.session.scanner.snapshot(None).await;
    let listed = all
        .iter()
        .find(|it| json!(it.id) == answer["finding"])
        .unwrap();
    assert_eq!(listed.title, "JWT signed with a known secret");
}

/// What there is nothing to try in is refused before anything goes out.
#[tokio::test(flavor = "multi_thread")]
async fn it_is_for_a_get_that_a_signed_token_is_in() {
    let site = Site::with(|it| me(it.token())).await;
    let own = adas();
    let [header, claims, signature]: [&str; 3] =
        own.split('.').collect::<Vec<_>>().try_into().unwrap();
    let encrypted = format!("Bearer {header}.{claims}.{signature}.{claims}.{signature}");
    let unsigned = format!("Bearer {header}.{claims}.");
    // A session of Flask: it begins the same, and names no algorithm.
    let flask = format!("session={claims}.{}.{signature}", "aZ9x-Q");
    let none = "This request has no signed JWT in what signs it in.";
    for sent in [
        vec![],
        vec![("authorization", "Bearer 3f9a8b7c6d5e4f3a2b1c")],
        vec![("authorization", &*encrypted)],
        vec![("authorization", &*unsigned)],
        vec![("cookie", &*flask)],
        // It signs nobody in.
        vec![("x-trace", &*own)],
    ] {
        let id = site.app.walk("/api/me", &sent).await;
        let row = site.app.session.store.get(id).await.unwrap();
        assert!(!row.summary().has_jwt, "{sent:?}");
        for preview in [true, false] {
            assert_eq!(
                site.asked(id, preview).await,
                Err(none.to_string()),
                "{sent:?}"
            );
        }
    }
    let bearer = format!("Bearer {own}");
    let id = site
        .app
        .walk("/api/me", &[("authorization", &bearer)])
        .await;
    let session = &site.app.session;
    assert!(session.store.get(id).await.unwrap().summary().has_jwt);
    for method in ["POST", "DELETE"] {
        let mut record = session.store.get(id).await.unwrap();
        (record.id, record.method) = (Uuid::new_v4(), method.to_string());
        let id = record.id;
        session.store.insert(record).await;
        let why = "This is for a GET or HEAD.".to_string();
        assert_eq!(site.asked(id, false).await, Err(why), "{method}");
    }
    assert!(site.app.sent().await.is_empty());
}

/// What is long in a token: the claims and a signature.
static JWT_PART: LazyLock<Regex> = LazyLock::new(|| Regex::new("[A-Za-z0-9_-]{40,}").unwrap());

/// The agent reads these rows, and no part of a token that was made of the
/// person's may be in what it gets.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_sees_no_part_of_a_token() {
    let own = adas();
    let bearer = format!("Bearer {own}");
    let cookie = format!("at={own}");
    for sent in [
        ("authorization", &*bearer),
        ("cookie", &*cookie),
        ("x-access-token", &*own),
    ] {
        let site = Site::with(|it| match it.headers.len() {
            0 => refused(),
            _ => {
                let own = ["authorization", "cookie", "x-access-token"].map(|name| it.header(name));
                let text = own
                    .into_iter()
                    .find(|it| !it.is_empty())
                    .unwrap_or_default();
                let text = text.trim_start_matches("Bearer ").trim_start_matches("at=");
                me(read(text).filter(|it| it.is_signed || takes_none(it)))
            }
        })
        .await;
        let answer = site.tried(&Method::GET, &[sent]).await;
        assert_eq!(answer["came"], "found", "{answer}");
        for (row, _) in site.app.sent().await {
            let mut text = format!("GET {} HTTP/1.1\r\n", row.path);
            for header in &row.request.headers {
                text += &format!("{}: {}\r\n", header.name, header.value);
            }
            let unseen = site.app.state.unseen_in(&site.app.session, &text).await;
            let shown = unseen.blank(&text, text.len());
            for header in &row.request.headers {
                for part in JWT_PART.find_iter(&header.value) {
                    assert!(!shown.contains(part.as_str()), "{}", header.name);
                }
            }
            assert!(!shown.contains("eyJ"), "{shown}");
        }
    }
}

/// A refusal after the repair is told from the end of the token.
#[tokio::test(flavor = "multi_thread")]
async fn a_retest_tells_a_repair_from_a_token_that_ended() {
    static NOW: AtomicUsize = AtomicUsize::new(0);
    let shop: Shop = |it| match NOW.load(Ordering::SeqCst) {
        0 => me(it.if_signed_or(takes_none)),
        1 => me(it.if_signed_or(|_| false)),
        2 => refused(),
        // It says so with the status of an answer.
        3 => (StatusCode::OK, r#"{"error":"sign in"}"#).into_response(),
        _ => match it.if_signed_or(|_| false) {
            Some(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            None => refused(),
        },
    };
    let bearer = format!("Bearer {}", adas());
    let session = [("authorization", &*bearer), ("cookie", SID)];
    for sent in [&session[..1], &session] {
        NOW.store(0, Ordering::SeqCst);
        let site = Site::with(shop).await;
        let answer = site.tried(&Method::GET, sent).await;
        let finding = &answer["finding"];
        for (now, result, says) in [
            (0, "still_there", "Still there"),
            (2, "signed_out", "Signed out"),
            (3, "signed_out", "Signed out"),
            (1, "gone", "Gone"),
        ] {
            NOW.store(now, Ordering::SeqCst);
            let told = site.retested(finding).await;
            assert_eq!(told["result"], result, "{told}");
            assert!(told["says"].as_str().unwrap().starts_with(says), "{told}");
        }
        NOW.store(4, Ordering::SeqCst);
        let says = "The server answered 500, which says nothing of the finding.";
        assert_eq!(site.retested(finding).await, says);
        // Found again, it is the same finding with the newer requests.
        NOW.store(0, Ordering::SeqCst);
        let before = site.findings().await.remove(0);
        let id = before.check.clone().unwrap().signed_id.unwrap();
        assert!(site
            .app
            .session
            .scanner
            .needed_requests()
            .await
            .contains(&id));
        let again = site.tried(&Method::GET, sent).await;
        let listed = site.findings().await;
        assert_eq!((&again["finding"], listed.len()), (finding, 1));
        assert_ne!(listed[0].record_id, before.record_id);
        let told = site.retested(finding).await;
        assert_eq!(told["result"], "still_there", "{told}");
    }
}

/// An older version saves the finding without the name of the signed request, and a
/// person can delete its row. A token that ended is no repair then either.
#[tokio::test(flavor = "multi_thread")]
async fn a_retest_without_the_signed_request_calls_nothing_gone() {
    static NOW: AtomicUsize = AtomicUsize::new(0);
    let shop: Shop = |it| match (it.if_signed_or(takes_none), NOW.load(Ordering::SeqCst)) {
        (Some(_), 0) => data(),
        (_, 2) => refused(),
        _ => (StatusCode::FORBIDDEN, r#"{"error":"no"}"#).into_response(),
    };
    let bearer = format!("Bearer {}", adas());
    for is_deleted in [false, true] {
        NOW.store(0, Ordering::SeqCst);
        let site = Site::with(shop).await;
        let sent = [("authorization", &*bearer)];
        let answer = site.tried(&Method::GET, &sent).await;
        let mut finding = site.findings().await.remove(0);
        let signed = finding.check.as_mut().unwrap().signed_id.take().unwrap();
        let session = &site.app.session;
        match is_deleted {
            true => assert_eq!(session.store.delete_ids(&[signed]).await.unwrap(), 1),
            false => session.scanner.replace_all(vec![finding]).await,
        }
        let gone = "It did not show, but the request that tells a repair from the end of \
                    your sign-in is gone. Run the check on this request again.";
        let told = site.retested(&answer["finding"]).await;
        assert_eq!(told["says"], "Still there", "{told}");
        NOW.store(1, Ordering::SeqCst);
        assert_eq!(site.retested(&answer["finding"]).await, gone);
        NOW.store(2, Ordering::SeqCst);
        let told = site.retested(&answer["finding"]).await;
        assert_eq!(told["says"], "Signed out", "{told}");
    }
}

/// The scan reads these rows too, and says of none that the server made it.
#[tokio::test(flavor = "multi_thread")]
async fn the_scan_says_nothing_of_a_token_that_was_made_here() {
    let site = Site::with(|it| me(it.if_signed_or(takes_none))).await;
    let bearer = format!("Bearer {}", adas());
    let answer = site
        .tried(&Method::GET, &[("authorization", &bearer)])
        .await;
    let nothing_twice = || async {
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            let all = site.app.session.scanner.snapshot(None).await;
            let said: Vec<_> = all.iter().filter(|it| it.category == "jwt").collect();
            assert!(said.is_empty(), "{said:?}");
        }
    };
    nothing_twice().await;
    site.retested(&answer["finding"]).await;
    nothing_twice().await;
    // Nor does the load of the journal, which scans its rows once more.
    let told = site.app.listed_after_a_crash("JWT").await;
    assert!(told.is_empty(), "{told:?}");
}

/// Nor does it repeat what the check said where the person tries such a token too.
#[tokio::test(flavor = "multi_thread")]
async fn the_scan_does_not_repeat_what_the_check_said_of_an_address() {
    let site = Site::with(|it| me(it.if_signed_or(takes_none))).await;
    let bearer = |token: &str| ("authorization", format!("Bearer {token}"));
    let none = signed(json!({ "alg": "none" }), claims(), KEY);
    let none = bearer(&none[..=none.rfind('.').unwrap()]);
    let (own, sid) = (bearer(&adas()), ("cookie", SID.to_string()));
    site.tried(&Method::GET, &[(own.0, &own.1)]).await;
    let session = &site.app.session;
    let json = HeaderMap::from_iter([(
        "content-type".parse().unwrap(),
        "application/json".parse().unwrap(),
    )]);
    for (path, count) in [("/api/me", 0), ("/api/you", 2)] {
        let rescan = || {
            crate::scanner::Rescan::new(Default::default())
                .with_history(Some(Arc::clone(&session.store)))
        };
        let (mut alone, mut beside) = (rescan(), rescan().without(Retested::of(session).await));
        for sent in [
            &[][..],
            &[own.clone()],
            &[none.clone()],
            &[own.clone(), sid.clone()],
            &[none.clone(), sid.clone()],
        ] {
            let sent: Vec<_> = sent.iter().map(|it| (it.0, &*it.1)).collect();
            let id = site.app.walk(path, &sent).await;
            let mut row = session.store.get(id).await.unwrap();
            row.id = Uuid::new_v4();
            row.status = Some(if sent.is_empty() { 401 } else { 200 });
            let (body, long) = (DATA.as_bytes(), DATA.len());
            row.response = Some(MessageRecord::from_headers_and_body(&json, body, long));
            session.store.insert(row.clone()).await;
            tokio::task::block_in_place(|| {
                alone.scan(&row);
                beside.scan(&row);
            });
        }
        let [alone, beside] = [alone, beside].map(|it| {
            let (mut found, _) = it.finish();
            found.retain(|it| it.category == "jwt");
            found
        });
        let titles: Vec<_> = alone.iter().rev().map(|it| &*it.title).collect();
        let [accepted, same] = [
            "JWT accepted without a signature",
            "JWT without a signature gets the same answer",
        ];
        assert_eq!(titles, [accepted, same], "{path}");
        assert_eq!(beside.len(), count, "{path}");
    }
}

/// The agent is told what shows a finding, and a Retest reads no hidden value.
#[test]
fn a_secret_is_no_text_to_know_an_answer_by() {
    let row = |body: &str| {
        let mut json = HeaderMap::new();
        json.insert("content-type", "application/json".parse().unwrap());
        let message = MessageRecord::from_headers_and_body(&json, body.as_bytes(), body.len());
        let request = MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 0);
        let get = ["GET", "https", "app.example.com", "/api/me"].map(str::to_string);
        let [method, scheme, host, path] = get;
        Arc::new(TransactionRecord::http(
            chrono::Utc::now(),
            method,
            scheme,
            host,
            path,
            Some(200),
            1,
            request,
            Some(message),
            Vec::new(),
            None,
            None,
        ))
    };
    let table = [
        (
            r#"{"token":"hunter2hunter2","name":"ada"}"#,
            r#"{"token":"","name":""}"#,
            Some("ada"),
        ),
        (r#"["Qm7Zt2Kx9Lp4Wv8Rb3Ns6Yd1","ada"]"#, "[]", Some("ada")),
        (r#"["Qm7Zt2Kx9Lp4Wv8Rb3Ns6Yd1"]"#, "[]", None),
        (
            r#"{"token":"hunter2hunter2"}"#,
            r#"{"error":"sign in"}"#,
            Some("\"token\":"),
        ),
    ];
    for (has, lacks, text) in table {
        let has = row(has);
        let found = only_in(&has, [&has, &has], &row(lacks));
        assert_eq!(found.as_deref(), text, "{lacks}");
    }
}

/// The menu of a row asks `has_one`, which reads less than the check does and keeps the
/// last answer: both must say the same of each request, whatever was asked before it.
#[test]
fn a_row_says_that_it_has_a_token_as_the_check_finds_it() {
    let token = adas();
    let refresh = signed(json!({ "alg": "HS256", "typ": "refresh" }), claims(), KEY);
    let unread = format!("eyJub3QganNvbg.eyJub3QganNvbg.{}", "a".repeat(43));
    let rows: Vec<(Vec<(&str, String)>, bool)> = vec![
        (vec![], false),
        (vec![("Authorization", format!("Bearer {token}"))], true),
        (
            vec![("authorization", format!("Bearer {token}.x.y"))],
            false,
        ),
        (vec![("Authorization", format!("Bearer {unread}"))], false),
        (vec![("Authorization", format!("Bearer {refresh}"))], false),
        (vec![("Cookie", format!("{SID}; at={token}"))], true),
        (
            vec![("Cookie", format!("{SID}; refresh_token={token}"))],
            false,
        ),
        (
            vec![
                ("Cookie", SID.to_string()),
                ("cookie", format!("at={token}")),
            ],
            true,
        ),
        // It stands beside a secret, so the check tries none and says why.
        (
            vec![("Cookie", format!("at={token}|{SID}3f9a8b7c6d5e4f3a2b1c"))],
            true,
        ),
        (vec![("Accept", format!("text/{token}"))], false),
        (
            vec![
                ("Accept", format!("text/{token}")),
                ("X-Token", token.clone()),
            ],
            true,
        ),
    ];
    let rows = rows.into_iter().map(|(headers, expected)| {
        let headers = headers.into_iter().map(|(name, value)| HeaderRecord {
            name: name.to_string(),
            value,
        });
        (headers.collect::<Vec<_>>(), expected)
    });
    let rows: Vec<_> = rows.collect();
    for (before, _) in &rows {
        for (headers, expected) in &rows {
            has_one(before);
            let (all, shared) = Token::all(headers);
            assert_eq!(
                !(all.is_empty() && shared.is_empty()),
                *expected,
                "{headers:?}"
            );
            assert_eq!(has_one(headers), *expected, "{headers:?} after {before:?}");
        }
    }
}

/// One host had another verifier behind each version of its API, and the check of one
/// said nothing of the other, which took the forged token.
#[tokio::test(flavor = "multi_thread")]
async fn it_names_where_else_the_token_signs_in() {
    let site = Site::with(|it| me(it.if_signed_or(|_| false))).await;
    let (app, store) = (&site.app, &site.app.session.store);
    let bearer = |token: String| format!("Bearer {token}");
    let own = bearer(adas());
    // One that was renewed since is of the same account.
    let mut renewed = claims();
    (renewed["exp"], renewed["jti"]) = (4102444900u64.into(), "2".into());
    let renewed = bearer(signed(json!({ "alg": "HS256" }), renewed, KEY));
    let mut bobs = claims();
    bobs["sub"] = "2077".into();
    let bobs = bearer(signed(json!({ "alg": "HS256" }), bobs, KEY));

    app.walk("/api/v1/orders", &[("authorization", &own)]).await;
    let last = app
        .walk("/api/v1/orders/7?page=2", &[("authorization", &renewed)])
        .await;
    // Neither leads there: one is no GET, and the other was refused.
    let mut record = store.get(last).await.unwrap();
    (record.id, record.method) = (Uuid::new_v4(), "POST".into());
    store.insert(record.clone()).await;
    (record.id, record.method, record.status) = (Uuid::new_v4(), "GET".into(), Some(401));
    store.insert(record).await;
    for path in [
        "/billing",
        "/billing/7",
        "/graphql",
        "/graphql",
        "/admin/api/2024-01/shop",
    ] {
        app.walk(path, &[("authorization", &own)]).await;
    }
    // Its own folder, somebody else's, and what tells nothing of a sign-in.
    app.walk("/api/orders", &[("authorization", &own)]).await;
    for _ in 0..9 {
        app.walk("/team/rooms", &[("authorization", &bobs)]).await;
        app.walk("/news", &[("accept", "*/*")]).await;
        let script = [("authorization", &*own), ("sec-fetch-dest", "script")];
        app.walk("/build/app.js", &script).await;
    }

    let id = app.walk("/api/me", &[("authorization", &own)]).await;
    let before = store.ids().await.len();
    let answer = site.asked(id, false).await.unwrap();
    assert_eq!(answer["came"], "not_found", "{answer}");
    let sent = store.ids().await.len() - before;
    assert_eq!(answer["sent"], sent, "nothing goes out for it");
    let all = answer["elsewhere"].as_array().unwrap();
    let says: Vec<_> = all.iter().map(|it| it["says"].as_str().unwrap()).collect();
    assert_eq!(
        says,
        [
            "The same token also signs in /api/v1 (3 requests). Not checked there.",
            "The same token also signs in /billing (2 requests). Not checked there.",
            "The same token also signs in /graphql (2 requests). Not checked there.",
        ]
    );
    let number = store.get(last).await.unwrap().sequence;
    let leads_to = json!({ "says": says[0], "path": "/api/v1", "requests": 3, "request": last, "number": number });
    assert_eq!(all[0], leads_to);

    // From there the first one was tried already, and there is room for the last.
    let there = site.asked(last, false).await.unwrap();
    let paths = |answer: &Value| {
        let all = answer["elsewhere"].as_array().cloned().unwrap_or_default();
        let paths = all
            .into_iter()
            .map(|it| it["path"].as_str().unwrap().to_string());
        paths.collect::<Vec<_>>()
    };
    let left = ["/billing", "/graphql", "/admin/api/2024-01"];
    assert_eq!(paths(&there), left);
    // Nor does the first name this one any more.
    assert_eq!(paths(&site.asked(id, false).await.unwrap()), left);
    assert!(site
        .asked(id, true)
        .await
        .unwrap()
        .get("elsewhere")
        .is_none());
}

// Another token in its place would be tried instead of it.
#[tokio::test]
async fn a_token_from_before_goes_out_as_it_is() {
    let (app, id, seen) = from_before(|_| StatusCode::NO_CONTENT.into_response()).await;
    let asked = CheckToken {
        session_id: app.session.id(),
        request: id.to_string(),
        preview: false,
    };
    let state = Arc::clone(&app.state);
    let answer = checked(state, &Allowed::default(), &HeaderMap::new(), asked).await;
    assert_eq!(answer.unwrap()["sign_in"], Value::Null);
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty() && !seen.contains(&super::super::tests::token(301)));
}

#[tokio::test]
async fn a_check_that_ends_signed_out_names_the_newer_sign_in() {
    let (app, id, says) = with_a_newer_one().await;
    let asked = CheckToken {
        session_id: app.session.id(),
        request: id.to_string(),
        preview: false,
    };
    let state = Arc::clone(&app.state);
    let answer = checked(state, &Allowed::default(), &HeaderMap::new(), asked).await;
    assert_eq!(answer.unwrap()["says"], format!("{says}."));
}
