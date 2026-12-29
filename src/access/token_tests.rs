use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::Method;
use serde_json::json;

use super::{super::tests::App, *};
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
            "Accepted with a broken signature: it gives the same as the signed token, no token gives 401.",
            format!("{HEADER}a broken signature"),
        ),
        (
            "it knows the signature, and does not look what it is of",
            |it| {
                let own = read(&adas()).unwrap().signature;
                me(it.token().filter(|it| it.alg == "HS256" && it.signature == own))
            },
            in_header.clone(),
            "Accepted with a changed payload: a changed payload gives the same as the signed token, a broken one gives 401.",
            format!("{HEADER}a changed payload"),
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
            if answer["says"] != says || answer["came"] != "found" || answer["severity"] != "high" {
                wrong.push(format!(
                    "{method} {name}: {}: {}",
                    answer["came"], answer["says"]
                ));
                continue;
            }
            let found = &site.findings().await[0];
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
    let table: [(&str, Shop, &[(&'static str, &str)], &str, &str); 22] = [
        (
            "it checks the signature",
            |it| me(it.if_signed_or(|_| false)),
            &token,
            "not_found",
            "None of 7 forged tokens is accepted: a broken signature gives 401.",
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
            "not_found",
            "The answer is the same without the token, with cookie sid.",
        ),
        (
            "a public page beside a session",
            |_| data(),
            &with_session,
            "not_found",
            "The answer is the same without the token.",
        ),
        // The app behind it gives everybody the same.
        (
            "a gate wants a token, whatever it is",
            |it| match it.header("authorization").is_empty() {
                true => refused(),
                false => data(),
            },
            &token,
            "unclear",
            "A broken signature gives the same, and so does a token that names nobody.",
        ),
        (
            "a gate wants a token that has not ended",
            |it| match it.token().is_some_and(|it| it.claims["exp"].is_u64()) {
                true => data(),
                false => refused(),
            },
            &token,
            "unclear",
            "A broken signature gives the same, and so does a token that names nobody.",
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
        (
            "it wants the session and any token",
            |it| match it.cookie("sid").is_empty() {
                true => refused(),
                false => me(it.token()),
            },
            &with_session,
            "unclear",
            "A broken signature gives the same, but the token does not sign in without cookie sid.",
        ),
        (
            "it wants the session and a token that can be without a signature",
            |it| match it.cookie("sid").is_empty() {
                true => refused(),
                false => me(it.if_signed_or(takes_none)),
            },
            &with_session,
            "unclear",
            "Alg none gives the same, but the token does not sign in without cookie sid.",
        ),
        // Its name and its value say nothing, and it says who it is.
        (
            "a short cookie says who it is",
            |it| match it.cookie("u") {
                "17" => me(it.token()),
                _ => refused(),
            },
            &[token[0], ("cookie", "u=17")],
            "unclear",
            "A broken signature gives the same, but the token does not sign in without cookie u.",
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
            "None of 7 forged tokens is accepted: a broken signature gives another answer.",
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
    let jwks = json!({ "keys": [jwk("one", 0xcd), jwk("two", 0xab)] }).to_string();
    let pem = as_the_server_has_it(0xab);
    let path = "/.well-known/jwks.json";
    let found = |number: usize| {
        format!("Accepted with the public key as its secret: HS256 with the public key of #{number} gives the same as the signed token, a broken one gives 401.")
    };
    let none = |count: usize| {
        format!("None of {count} forged tokens is accepted: a broken signature gives 401.")
    };
    let bearer = format!("Bearer {}", rs256());
    for (name, shop, host, path, body, says) in [
        ("a JWKS", two, "", path, &*jwks, found(2)),
        (
            "the server has no line break at its end",
            trimmed,
            "",
            path,
            &jwks,
            found(2),
        ),
        (
            "the issuer has it",
            two,
            "keys.example.com",
            path,
            &jwks,
            found(2),
        ),
        (
            "the key as it stands",
            two,
            "",
            "/public.pem",
            &pem,
            found(2),
        ),
        (
            "keys by their names",
            two,
            "",
            "/certs",
            &json!({ "one": as_the_server_has_it(0xcd), "two": pem }).to_string(),
            found(2),
        ),
        ("HTTP has none", two, "", "/api/other", &jwks, none(7)),
        (
            "the key of another site",
            two,
            "keys.example.org",
            path,
            &jwks,
            none(7),
        ),
        (
            "it has another name",
            two,
            "",
            path,
            &json!({ "keys": [jwk("one", 0xab)] }).to_string(),
            none(7),
        ),
        (
            "it is refused",
            |it| me(it.token().filter(|it| it.text == rs256())),
            "",
            path,
            &jwks,
            none(9),
        ),
    ] {
        let site = Site::with(shop).await;
        give(&site, host, path, body).await;
        let answer = site
            .tried(&Method::GET, &[("authorization", &bearer)])
            .await;
        assert_eq!(answer["says"], says, "{name}");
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
    let says = "Signed with a known secret. None of 7 forged tokens is accepted: a broken signature gives 401.";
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
