//! Check token. Whoever has a JWT can write another name into it, and only the
//! signature stops them. So a signed-in GET goes out with tokens that nobody
//! signed: a broken signature, none, `alg` none, a changed payload, and the public
//! key taken for a secret. That one of them is answered says nothing by itself:
//! the token has to be what signs the request in, and a token beside it has to be
//! refused.

use std::{
    collections::HashSet,
    ops::Range,
    sync::{Arc, LazyLock},
};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine as _,
};
use regex::Regex;
use rsa::pkcs8::EncodePublicKey;
use serde::Deserialize;
use serde_json::{Map, Value};
use url::Url;
use uuid::Uuid;
use x509_parser::parse_x509_certificate;

use super::{
    around::RULE,
    credentials,
    inputs::to_send_again,
    other_site::{capital, finding, no_measure, status, Came, Ended, Found, Outcome, Row, Said},
    random_name, session_load_error,
    verdict::{judge, Verdict},
    wait_for, Sender, Sent,
};
use crate::{
    agent::{
        acts::{is_as_allowed, Allowed},
        hidden,
    },
    at_once::AtOnceRequest,
    model::{EditableRequest, HeaderRecord, TransactionRecord, TOKEN_NOTE},
    recheck::{FindingCheck, Shows},
    response_changes::text,
    scanner::{origin_is_same_site, ScannerFinding, Severity},
    service_map_auth::signs_in,
    session::SessionContext,
    sign_ins::{self, may_sign_in},
    state::AppState,
    templates::dsl::hmac_sha256,
};

/// The category of what it found, and the end of its rule.
const TOKEN: &str = "token";
/// A page with more of them has those of other apps.
const MOST_TOKENS: usize = 3;
/// The key and its certificate, each with and without the last line break.
const MOST_KEYS: usize = 4;
/// Answers that are read for the public key of a token.
const MOST_KEY_ROWS: usize = 20;

// ── The token ──

type Members = Map<String, Value>;

#[derive(Clone, Debug)]
struct Token {
    text: String,
    /// `Authorization header`, `cookie at`: wherever the request has this one.
    places: Vec<String>,
    header: Members,
    claims: Members,
    signature: Vec<u8>,
}

/// A signed one, wherever it stands in the value of a header or a cookie.
static JWT: LazyLock<Regex> = LazyLock::new(|| {
    let part = "[A-Za-z0-9_-]+";
    Regex::new(&format!(r"eyJ{part}\.{part}\.{part}")).expect("a valid pattern")
});

fn is_cookie(header: &HeaderRecord) -> bool {
    header.name.trim().eq_ignore_ascii_case("cookie")
}

/// `a=1` of a cookie, by the name that `who` has for it.
fn cookie(pair: &str) -> (String, &str) {
    let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
    (format!("cookie {}", name.trim()), value.trim())
}

impl Token {
    fn read(text: &str) -> Option<Self> {
        let mut parts = text.split('.').map(|it| URL_SAFE_NO_PAD.decode(it).ok());
        let mut part = || parts.next().flatten();
        let (header, claims, signature) = (part()?, part()?, part()?);
        let header: Members = serde_json::from_slice(&header).ok()?;
        header.get("alg")?.as_str()?;
        Some(Self {
            text: text.to_string(),
            places: Vec::new(),
            header,
            claims: serde_json::from_slice(&claims).ok()?,
            signature,
        })
    }

    /// The tokens of a request in what signs in there, a header before a cookie.
    fn all(headers: &[HeaderRecord]) -> Vec<Self> {
        let (cookies, others): (Vec<_>, Vec<_>) = headers.iter().partition(|it| is_cookie(it));
        let others = others.into_iter().map(|header| {
            let its = signs_in(&header.name, &header.value).then_some(&*header.value);
            let place = format!("{} header", header.name.trim());
            (place, its.unwrap_or_default())
        });
        let cookies = cookies
            .iter()
            .flat_map(|it| it.value.split(';'))
            .map(cookie);
        let mut all: Vec<Self> = Vec::new();
        for (place, value) in others.chain(cookies) {
            for found in JWT.find_iter(value) {
                // One with five parts is encrypted.
                let goes_on = value[found.end()..].starts_with('.');
                let Some(mut token) = Self::read(found.as_str()).filter(|_| !goes_on) else {
                    continue;
                };
                match all.iter_mut().find(|it| it.text == token.text) {
                    Some(known) => known.places.push(place.clone()),
                    None => {
                        token.places.push(place.clone());
                        all.push(token);
                    }
                }
            }
        }
        all.truncate(MOST_TOKENS);
        all
    }

    fn alg(&self) -> &str {
        self.header["alg"].as_str().unwrap_or_default()
    }

    fn part(&self, index: usize) -> &str {
        self.text.split('.').nth(index).unwrap_or_default()
    }

    /// The names of its claims, and no value of them.
    fn claims_by_name(&self) -> String {
        const MOST: usize = 20;
        let mut names: Vec<_> = self.claims.keys().take(MOST).map(String::as_str).collect();
        names.extend((self.claims.len() > MOST).then_some("…"));
        names.join(", ")
    }
}

/// Whether a request has a token that a check can try, for the menu of its row.
pub(crate) fn has_one(headers: &[HeaderRecord]) -> bool {
    // Most rows are out here.
    headers.iter().any(|it| it.value.contains("eyJ")) && !Token::all(headers).is_empty()
}

// ── What nobody signed ──

/// The claims that say when and for whom a token was made, and not whose it is.
const OF_ANYBODY: [&str; 5] = ["iss", "aud", "exp", "nbf", "iat"];

#[derive(Clone, Debug, PartialEq)]
enum Way {
    /// One bit of the signature is another one.
    Broken,
    NoSignature,
    None(&'static str),
    /// The old signature, beside one more claim.
    Changed,
    /// The old signature, beside no claim that says whose it is.
    Nobodys,
    /// HS256, with the public key as its secret, which this row of HTTP has.
    PublicKey(String, u64),
}

impl Way {
    fn forge(&self, token: &Token) -> String {
        let encoded = |it: &Members| URL_SAFE_NO_PAD.encode(Value::Object(it.clone()).to_string());
        let (header, claims, signature) = (token.part(0), token.part(1), token.part(2));
        let with_alg = |alg: &str| {
            let mut header = token.header.clone();
            header.insert("alg".to_string(), alg.into());
            encoded(&header)
        };
        match self {
            Self::Broken => {
                // Not at its end, where a letter can have bits that nobody reads.
                let mut signature = token.signature.clone();
                let middle = signature.len() / 2;
                signature[middle] ^= 1;
                format!("{header}.{claims}.{}", URL_SAFE_NO_PAD.encode(signature))
            }
            Self::NoSignature => format!("{header}.{claims}."),
            Self::None(alg) => format!("{}.{claims}.", with_alg(alg)),
            Self::Changed => {
                let mut claims = token.claims.clone();
                claims.insert(random_name(), true.into());
                format!("{header}.{}.{signature}", encoded(&claims))
            }
            Self::Nobodys => {
                let mut claims = token.claims.clone();
                claims.retain(|name, _| OF_ANYBODY.contains(&&**name));
                format!("{header}.{}.{signature}", encoded(&claims))
            }
            Self::PublicKey(secret, _) => {
                let signed = format!("{}.{claims}", with_alg("HS256"));
                let signature = hmac_sha256(secret.as_bytes(), signed.as_bytes());
                format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature))
            }
        }
    }

    /// What was done to the token.
    fn name(&self) -> String {
        match self {
            Self::Broken => "a broken signature".to_string(),
            Self::NoSignature => "an empty signature".to_string(),
            Self::None(alg) => format!("alg {alg}"),
            Self::Changed => "a changed payload".to_string(),
            Self::Nobodys => "a token that names nobody".to_string(),
            Self::PublicKey(_, from) => format!("HS256 with the public key of #{from}"),
        }
    }

    fn accepted(&self) -> &'static str {
        match self {
            Self::Broken => "with a broken signature",
            Self::NoSignature | Self::None(_) => "without a signature",
            Self::Changed | Self::Nobodys => "with a changed payload",
            Self::PublicKey(..) => "with the public key as its secret",
        }
    }
}

/// What is tried where a broken signature is refused.
fn ways(keys: Vec<(String, u64)>) -> Vec<Way> {
    let mut ways = vec![Way::NoSignature];
    ways.extend(["none", "None", "NONE", "nOnE"].map(Way::None));
    ways.push(Way::Changed);
    ways.extend(
        keys.into_iter()
            .map(|(key, from)| Way::PublicKey(key, from)),
    );
    ways
}

// ── The public key ──

fn pem(label: &str, der: &[u8]) -> String {
    let base64 = STANDARD.encode(der);
    let lines: String = base64
        .as_bytes()
        .chunks(64)
        .fold(String::new(), |all, line| {
            all + &String::from_utf8_lossy(line) + "\n"
        });
    format!("-----BEGIN {label}-----\n{lines}-----END {label}-----\n")
}

/// A certificate as a text, and the key that it is for.
fn of_certificate(der: &[u8]) -> Vec<String> {
    let key = parse_x509_certificate(der).ok();
    let key = key.map(|(_, it)| pem("PUBLIC KEY", it.public_key().raw));
    key.into_iter().chain([pem("CERTIFICATE", der)]).collect()
}

/// A key of a JWKS as a text: that of RSA, or of a curve that a token is often
/// signed on.
// shortcut: no ES512, whose keys are rare. Add its first bytes when one is met.
fn of_jwk(key: &Value) -> Vec<String> {
    let number = |name: &str| URL_SAFE_NO_PAD.decode(key[name].as_str()?).ok();
    let of_curve = |begins: &[u8]| Some([begins, &[4], &number("x")?, &number("y")?].concat());
    let der = match (key["kty"].as_str(), key["crv"].as_str()) {
        (Some("RSA"), _) => number("n").zip(number("e")).and_then(|(n, e)| {
            let [n, e] = [n, e].map(|it| rsa::BigUint::from_bytes_be(&it));
            let key = rsa::RsaPublicKey::new(n, e).ok()?;
            Some(key.to_public_key_der().ok()?.into_vec())
        }),
        (_, Some("P-256")) => of_curve(&[
            0x30, 0x59, 0x30, 0x13, 6, 7, 0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1, 6, 8, 0x2a, 0x86,
            0x48, 0xce, 0x3d, 3, 1, 7, 3, 0x42, 0,
        ]),
        (_, Some("P-384")) => of_curve(&[
            0x30, 0x76, 0x30, 0x10, 6, 7, 0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1, 6, 5, 0x2b, 0x81, 4,
            0, 0x22, 3, 0x62, 0,
        ]),
        _ => None,
    };
    let certificate = key["x5c"][0].as_str();
    let certificate = certificate.and_then(|it| STANDARD.decode(it).ok());
    let certificate = certificate.map(|it| pem("CERTIFICATE", &it));
    let der = der.map(|it| pem("PUBLIC KEY", &it));
    der.into_iter().chain(certificate).collect()
}

/// The public keys that an answer has, or the one that `kid` names: of a JWKS, of
/// a list of certificates by their names, or as they stand there.
fn keys_in(body: &str, kid: Option<&str>) -> Vec<String> {
    static PEM: LazyLock<Regex> = LazyLock::new(|| {
        let label = "(?:PUBLIC KEY|RSA PUBLIC KEY|CERTIFICATE)";
        let key = format!("-----BEGIN {label}-----[A-Za-z0-9+/=\\s]+-----END {label}-----");
        Regex::new(&key).expect("a valid pattern")
    });
    let in_text = |text: &str| {
        PEM.find_iter(text)
            .flat_map(|it| {
                let is_certificate = it.as_str().contains("BEGIN CERTIFICATE");
                let base64 = it.as_str().split("-----").nth(2).unwrap_or_default();
                let base64: String = base64.split_whitespace().collect();
                let der = STANDARD.decode(base64).ok().filter(|_| is_certificate);
                match der {
                    Some(der) => of_certificate(&der),
                    None => vec![format!("{}\n", it.as_str())],
                }
            })
            .collect::<Vec<_>>()
    };
    let Ok(body) = serde_json::from_str::<Value>(body) else {
        return in_text(body);
    };
    if let Some(keys) = body["keys"].as_array() {
        let is_it = |key: &&Value| match (kid, key["kid"].as_str()) {
            (Some(kid), Some(its)) => kid == its,
            _ => true,
        };
        let signs = |key: &&Value| key["use"].as_str() != Some("enc");
        let keys = keys.iter().filter(is_it).filter(signs);
        return keys.flat_map(of_jwk).collect();
    }
    let named = body.as_object().into_iter().flatten();
    let named = named.filter_map(|(name, it)| Some((name, it.as_str()?)));
    let is_by_name = kid.is_some_and(|kid| body.get(kid).is_some());
    let named = named.filter(|(name, _)| !is_by_name || kid == Some(&**name));
    named.flat_map(|(_, text)| in_text(text)).collect()
}

/// The texts that a server can have the public key of a token in, where HTTP has
/// it: from the issuer of the token, or from the site that takes it.
async fn keys(session: &SessionContext, token: &Token, place: &str) -> Vec<(String, u64)> {
    if !["RS", "PS", "ES"]
        .iter()
        .any(|it| token.alg().starts_with(it))
    {
        return Vec::new();
    }
    let issuer = token.claims.get("iss").and_then(Value::as_str);
    let issuer = issuer.and_then(|it| Url::parse(it).ok());
    let near = |host: &str| {
        let of = |url: &Url| origin_is_same_site(&url[..], url.scheme(), host);
        issuer.as_ref().is_some_and(of) || Url::parse(place).is_ok_and(|it| of(&it))
    };
    let may_have_it = |record: &TransactionRecord| {
        let path = record.path.to_ascii_lowercase();
        let names = ["jwk", "key", "cert", ".pem", ".crt"];
        let is_named = names.iter().any(|it| path.contains(it));
        let is_answer = matches!(record.status, Some(200..=299)) && !record.is_a_guess();
        (is_named && is_answer && near(&record.host)).then_some(record.id)
    };
    let ids: Vec<_> = session.store.ids().await.into_iter().map(Some).collect();
    let rows = session.store.read_without_bodies(&ids, may_have_it).await;
    let kid = token.header.get("kid").and_then(Value::as_str);
    let mut found: Vec<(String, u64)> = Vec::new();
    for id in rows.into_iter().flatten().rev().take(MOST_KEY_ROWS) {
        let Some(row) = session.store.get(id).await else {
            continue;
        };
        for key in keys_in(&text(row.response.as_ref()).unwrap_or_default(), kid) {
            for form in [key.clone(), key.trim_end().to_string()] {
                if found.len() < MOST_KEYS && !found.iter().any(|it| it.0 == form) {
                    found.push((form, row.sequence));
                }
            }
        }
    }
    found
}

// ── What a request signs in by ──

/// The request with the credentials that `has` lets through, by the names that
/// `who` has for them.
fn with_those(request: &EditableRequest, has: impl Fn(&str, &str) -> bool) -> EditableRequest {
    let mut request = request.clone();
    for header in request.headers.iter_mut().filter(|it| is_cookie(it)) {
        let pairs = header.value.split(';').map(str::trim);
        let pairs = pairs.filter(|pair| {
            let (name, value) = cookie(pair);
            has(&name, value)
        });
        header.value = pairs.collect::<Vec<_>>().join("; ");
    }
    request.headers.retain(|header| match is_cookie(header) {
        true => !header.value.is_empty(),
        false => {
            let name = header.name.trim().to_ascii_lowercase();
            !signs_in(&name, &header.value) || has(&name, header.value.trim())
        }
    });
    request
}

fn without(request: &EditableRequest, token: &Token) -> EditableRequest {
    with_those(request, |_, value| !value.contains(&token.text))
}

/// What else in it may sign in, by the names that `who` has. The key of an app is
/// the same for all of its people.
fn beside(request: &EditableRequest, token: &Token) -> Vec<String> {
    let rest = without(request, token);
    let mut names = Vec::new();
    for header in sign_ins::of(&rest.headers) {
        if !is_cookie(&header) {
            let name = header.name.trim().to_ascii_lowercase();
            let is_of_the_app = name.replace(['-', '_'], "").contains("apikey");
            names.extend((!is_of_the_app).then_some(name));
            continue;
        }
        for pair in header.value.split(';') {
            let one = HeaderRecord {
                value: pair.trim().to_string(),
                ..header.clone()
            };
            names.extend(may_sign_in(&[one]).then(|| cookie(pair).0));
        }
    }
    names
}

fn with_token(request: &EditableRequest, token: &Token, other: &str) -> EditableRequest {
    let mut request = request.clone();
    for header in &mut request.headers {
        header.value = header.value.replace(&token.text, other);
    }
    request
}

// ── The plan ──

// A misspelled `preview` would send all of it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckToken {
    pub session_id: Uuid,
    /// The request of History, by its id or its number.
    pub request: String,
    /// Says what would go out, and sends nothing.
    #[serde(default)]
    pub preview: bool,
}

/// What a check sends.
pub(crate) struct Plan {
    pub place: String,
    pub request: AtOnceRequest,
    number: u64,
    /// The saved sign-in that it carries.
    sign_in: Option<String>,
    /// Each with what is tried in it.
    tokens: Vec<(Token, Vec<Way>)>,
}

impl CheckToken {
    /// The error is a sentence for whoever asked.
    pub(crate) async fn plan(
        &self,
        session: &SessionContext,
        state: &AppState,
    ) -> Result<Plan, String> {
        let (captured, place, sign_in, request) =
            to_send_again(session, state, &self.request).await?;
        let is_read = matches!(&*captured.method, "GET" | "HEAD") && captured.status != Some(101);
        if !is_read {
            return Err("This is for a GET or HEAD.".to_string());
        }
        let mut tokens = Vec::new();
        for token in Token::all(&request.request.headers) {
            let keys = keys(session, &token, &place).await;
            tokens.push((token, ways(keys)));
        }
        if tokens.is_empty() {
            let why = "This request has no signed JWT in what signs it in.";
            return Err(why.to_string());
        }
        Ok(Plan {
            place,
            request,
            number: captured.sequence,
            sign_in,
            tokens,
        })
    }
}

impl Plan {
    /// The request that is tried, and whose sign-in it gets: the values can be
    /// newer by the time it goes out. A key that came since makes it send more.
    pub(crate) fn reads(&self) -> Value {
        let sends = self.sends();
        serde_json::json!((self.request.source_transaction_id, &self.sign_in, sends))
    }

    /// The most requests that go out: it as it is twice and last, up to three for
    /// each token to tell what signs in, and each way once, with a broken
    /// signature before and after them and one of them again.
    pub(crate) fn sends(&self) -> usize {
        let finds = |(token, _): &(Token, _)| match beside(&self.request.request, token)[..] {
            [] => 1,
            _ => 3,
        };
        let ways = self.tokens.iter().map(|it| it.1.len()).max();
        3 + self.tokens.iter().map(finds).sum::<usize>() + ways.unwrap_or_default() + 3
    }
}

// ── The run ──

/// What an answer is, beside those that the request gets as it is.
enum Given {
    Same,
    /// How: "401", or "another answer" where the status is the same.
    Refused(String),
    /// Why nobody can tell.
    Unclear(String),
}

/// `judge` for what has the token changed. A server that fails on such a token
/// refuses it too: the request as it is comes before and after.
async fn given(own: &[Row; 2], other: &Row) -> Given {
    const ANOTHER: &str = "another answer";
    let now = status(other);
    match other.status {
        Some(200..=299) => {}
        Some(300..=407 | 409..=500) => return Given::Refused(now),
        _ => return Given::Unclear("The server did not answer it".to_string()),
    }
    let is_empty = |it: &Row| it.response.as_ref().is_none_or(|it| it.body_size == 0);
    if own.iter().all(is_empty) {
        // To a HEAD, all that tells is how long the answer to a GET would be.
        let size = |it: &Row| {
            let length = it.response.as_ref()?.header_value("content-length");
            length.map(str::to_string)
        };
        let is_as_long = size(other) == size(&own[0]) || size(&own[0]) != size(&own[1]);
        return match (other.status == own[0].status, is_empty(other) && is_as_long) {
            (true, true) => Given::Same,
            (true, false) => Given::Refused(ANOTHER.to_string()),
            (false, _) => Given::Refused(now),
        };
    }
    let ([first, again], row) = (own.clone(), Arc::clone(other));
    let judged = tokio::task::spawn_blocking(move || judge(&first, &again, &row, true));
    match judged.await.unwrap_or((Verdict::Unclear, None)) {
        (Verdict::Same, _) => Given::Same,
        (Verdict::Refused | Verdict::Different, _) => Given::Refused(ANOTHER.to_string()),
        (Verdict::Unclear, why) => {
            Given::Unclear(why.unwrap_or("The status is another one".to_string()))
        }
    }
}

fn unclear(says: String, row: &Row) -> Said {
    Said::new(Came::Unclear, says).by(row)
}

fn not_told(what: &str, row: &Row, why: &str) -> Said {
    let what = capital(what);
    unclear(format!("{what} gives {}. {why}.", status(row)), row)
}

/// The token that signs the request in.
struct SignsIn {
    token: Token,
    ways: Vec<Way>,
    /// The request, without what else may sign in where it does not need that.
    request: EditableRequest,
    /// Its answer with the token as it is.
    signed: Uuid,
    /// The answer without the token, and what that is.
    nobody: (Row, String),
    /// What the request does not do without, besides the token.
    beside: Vec<String>,
}

struct Run {
    sender: Sender,
    plan: Plan,
    sent: usize,
    /// The request that a Retest tells the end of the token by.
    signed: Option<Uuid>,
    /// What the scan lists of a secret that anybody knows.
    known: Option<Uuid>,
}

impl Run {
    /// Sends one request, once.
    async fn send(&mut self, request: EditableRequest) -> Result<Row, Ended> {
        let asks = AtOnceRequest {
            request,
            ..self.plan.request.clone()
        };
        let Sent { answer, record } = self.sender.send(&asks).await;
        self.sent += usize::from(answer.request.is_some());
        let Some(record) = record else {
            return Err(answer.why.unwrap_or_default());
        };
        if let Some(status @ (429 | 503)) = record.status {
            return Err(format!("the server answers {status}"));
        }
        let is_as_sent = record.path == asks.request.path
            && credentials(&record.request.headers) == credentials(&asks.request.headers);
        match is_as_sent {
            true => Ok(Arc::new(record)),
            false => Err(RULE.to_string()),
        }
    }

    async fn send_with(&mut self, it: &SignsIn, way: &Way) -> Result<Row, Ended> {
        let forged = way.forge(&it.token);
        self.send(with_token(&it.request, &it.token, &forged)).await
    }

    /// Finds the token that the answer is not given without: each is left out in
    /// its turn, and goes out alone where something beside it may sign in too.
    async fn which_signs_in(&mut self, own: &[Row; 2]) -> Result<Result<SignsIn, Said>, Ended> {
        const SAME: &str = "The answer is the same without the token";
        const NOBODY: &str = "the request without the token";
        let asks = self.plan.request.request.clone();
        let mut left = None;
        for (token, ways) in self.plan.tokens.clone() {
            let row = self.send(without(&asks, &token)).await?;
            let without_it = given(own, &row).await;
            if let Given::Unclear(why) = &without_it {
                left.get_or_insert(not_told(NOBODY, &row, why));
                continue;
            }
            let mut it = SignsIn {
                beside: beside(&asks, &token),
                nobody: (row, String::new()),
                signed: own[1].id,
                request: asks.clone(),
                token,
                ways,
            };
            if !it.beside.is_empty() {
                let is_its_own = |name: &str, value: &str| {
                    value.contains(&it.token.text) || !it.beside.iter().any(|other| other == name)
                };
                let alone = with_those(&asks, is_its_own);
                let row = self.send(alone.clone()).await?;
                if matches!(given(own, &row).await, Given::Same) {
                    (it.request, it.signed, it.beside) = (alone, row.id, Vec::new());
                }
            }
            if let Given::Refused(how) = without_it {
                it.nobody.1 = how;
                return Ok(Ok(it));
            }
            // Both of them may sign in, or none has to.
            if it.request.headers != asks.headers {
                let row = self.send(without(&it.request, &it.token)).await?;
                match given(own, &row).await {
                    Given::Refused(how) => {
                        it.nobody = (row, how);
                        return Ok(Ok(it));
                    }
                    Given::Unclear(why) => return Ok(Err(not_told(NOBODY, &row, &why))),
                    Given::Same => {}
                }
            }
            let says = match it.beside.join(", ") {
                others if others.is_empty() => format!("{SAME}."),
                others => format!("{SAME}, with {others}."),
            };
            left.get_or_insert(Said::new(Came::NotFound, says).by(&it.nobody.0));
        }
        Ok(Err(left.expect("a plan has a token")))
    }

    async fn look(&mut self) -> Result<Said, Ended> {
        let mut own = Vec::new();
        for _ in 0..2 {
            let row = self.send(self.plan.request.request.clone()).await?;
            if let Some(why) = no_measure(&row) {
                return Ok(unclear(format!("{why}."), &row));
            }
            own.push(row);
        }
        let own: [Row; 2] = own.try_into().expect("it was sent twice");
        if let Given::Unclear(why) = given(&own, &own[1]).await {
            return Ok(unclear(format!("{why}."), &own[1]));
        }
        let it = match self.which_signs_in(&own).await? {
            Ok(it) => it,
            Err(said) => return Ok(said),
        };
        self.signed = Some(it.signed);
        let said = self.look_at(&own, &it).await?;
        if said.came == Came::Unclear {
            return Ok(said);
        }
        // An ended token and a server that is down take no other one either.
        let last = self.send(it.request.clone()).await?;
        let now = match given(&own, &last).await {
            Given::Same if said.came == Came::Found => return Ok(said),
            Given::Same => {
                self.known = known_secret(&self.sender.session, &last, &it.token).await;
                return Ok(match self.known {
                    Some(_) => Said {
                        came: Came::Found,
                        says: format!("Signed with a known secret. {}", said.says),
                        ..said
                    },
                    None => said,
                });
            }
            Given::Refused(how) => how,
            Given::Unclear(_) => status(&last),
        };
        Ok(unclear(format!("The signed token gives {now} now."), &last))
    }

    async fn look_at(&mut self, own: &[Row; 2], it: &SignsIn) -> Result<Said, Ended> {
        let broken = self.send_with(it, &Way::Broken).await?;
        let refused = match given(own, &broken).await {
            Given::Refused(how) => how,
            Given::Same => return self.look_at_an_unread_one(own, it, broken).await,
            Given::Unclear(why) => return Ok(not_told(&Way::Broken.name(), &broken, &why)),
        };
        let mut left = None;
        for way in &it.ways {
            let row = self.send_with(it, way).await?;
            match given(own, &row).await {
                Given::Refused(_) => continue,
                Given::Unclear(why) => {
                    left.get_or_insert(not_told(&way.name(), &row, &why));
                    continue;
                }
                Given::Same => {}
            }
            // By chance one gets through, and a broken one does not.
            for (way, same) in [(way, true), (&Way::Broken, false)] {
                let again = self.send_with(it, way).await?;
                if matches!(given(own, &again).await, Given::Same) != same {
                    let name = capital(&way.name());
                    let says = format!("{name} is taken one time and refused another.");
                    return Ok(unclear(says, &again));
                }
            }
            let refused = format!("a broken one gives {refused}");
            return Ok(found(own, it, way, row, &broken, &refused));
        }
        Ok(left.unwrap_or_else(|| {
            let count = it.ways.len() + 1;
            let says = format!(
                "None of {count} forged tokens is accepted: a broken signature gives {refused}."
            );
            Said::new(Came::NotFound, says).by(&broken)
        }))
    }

    /// A broken signature is taken. A gate that only wants a token, before an app
    /// that reads none, does the same: whose the token is has to matter. A gate
    /// that keeps the tokens it has checked takes the old claims alone.
    async fn look_at_an_unread_one(
        &mut self,
        own: &[Row; 2],
        it: &SignsIn,
        broken: Row,
    ) -> Result<Said, Ended> {
        const SAME: &str = "A broken signature gives the same";
        for (way, is_right) in [
            (Way::Changed, true),
            (Way::Nobodys, false),
            (Way::Broken, true),
        ] {
            let row = self.send_with(it, &way).await?;
            let name = way.name();
            let says = match (given(own, &row).await, is_right) {
                (Given::Same, true) | (Given::Refused(_), false) => continue,
                (Given::Same, false) => format!("{SAME}, and so does {name}."),
                (Given::Refused(how), true) => format!("{SAME}, and {name} gives {how}."),
                (Given::Unclear(why), _) => return Ok(not_told(&name, &row, &why)),
            };
            return Ok(unclear(says, &row));
        }
        let refused = format!("no token gives {}", it.nobody.1);
        Ok(found(own, it, &Way::Broken, broken, &it.nobody.0, &refused))
    }

    /// Lists a finding, and gives its id. One that is listed gets the newer
    /// requests, as the token of the older ones ends.
    async fn write(&self, found: Found) -> Option<Uuid> {
        let (state, session) = (&self.sender.state, &self.sender.session);
        let (mut finding, scanner) = (found.finding, &session.scanner);
        let (control, shows) = (Some(found.control), Some(found.shows));
        let check = FindingCheck::new(state, session, &found.row, control, shows).await;
        finding.check = check.ok().flatten().map(|check| FindingCheck {
            signed_id: self.signed,
            ..check
        });
        let generation = scanner.clear_generation();
        let listed = match scanner.listed_as(&finding).await {
            Some(id) => scanner.get(id).await,
            None => None,
        };
        let id = match listed {
            Some(it) => {
                scanner
                    .replace_listed(finding, it.record_id, generation)
                    .await
            }
            None => session.list_finding(finding, generation).await,
        };
        session.schedule_state_persist();
        id
    }

    async fn go(mut self) -> Result<Outcome, String> {
        let said = Said::of(self.look().await, self.sent)?;
        let finding = match said.found {
            Some(found) => self.write(found).await,
            None => self.known,
        };
        Ok(Outcome {
            came: said.came,
            says: said.says,
            sent: self.sent,
            shown_by: said.shown_by,
            severity: (said.came == Came::Found).then_some(Severity::High),
            finding,
        })
    }
}

/// The finding of the scan, if the token is signed with a secret of its list. No
/// request is needed for that.
async fn known_secret(session: &Arc<SessionContext>, row: &Row, token: &Token) -> Option<Uuid> {
    let mut only = (**row).clone();
    // The scan reads no request of a check, and this one is signed by the server.
    (only.notes, only.response) = (Vec::new(), None);
    let its = with_those(&row.editable_request(), |_, value| {
        value.contains(&token.text)
    });
    only.request.headers = its.headers;
    let tried = Arc::clone(&session.scanner);
    let found = tokio::task::spawn_blocking(move || tried.jwt_secrets.findings(&only));
    let finding = found.await.ok()?.pop()?;
    let generation = session.scanner.clear_generation();
    match session.list_finding(finding.clone(), generation).await {
        None => session.scanner.listed_as(&finding).await,
        id => id,
    }
}

fn found(own: &[Row; 2], it: &SignsIn, way: &Way, row: Row, control: &Row, refused: &str) -> Said {
    let accepted = way.accepted();
    if !it.beside.is_empty() {
        let (name, others) = (capital(&way.name()), it.beside.join(", "));
        let says =
            format!("{name} gives the same, but the token does not sign in without {others}.");
        return unclear(says, &row);
    }
    let what = match way {
        Way::Broken => "it".to_string(),
        Way::NoSignature => "an empty one".to_string(),
        _ => way.name(),
    };
    let says =
        format!("Accepted {accepted}: {what} gives the same as the signed token, {refused}.");
    let (places, claims) = (it.token.places.join(" and "), it.token.claims_by_name());
    let claims = match claims.is_empty() {
        true => String::new(),
        false => format!(" Its claims: {claims}."),
    };
    let text = only_in(&row, [&own[0], &own[1]], control).map(Shows::Text);
    let shows = Shows::Status(row.status.unwrap_or_default());
    let mut said = Said::new(Came::Found, says).by(&row);
    said.found = Some(Found {
        finding: finding(
            TOKEN,
            format!("JWT accepted {accepted}"),
            Severity::High,
            format!("{} The token is in the {places}.{claims}", said.says),
            format!("{}: {}", capital(&places), way.name()),
            &row,
        ),
        control: control.id,
        shows: std::iter::once(shows).chain(text).collect(),
        row,
    });
    said
}

/// A text to know an answer by, that the one signed out lacks: the name of a
/// field before a value of the person's, and no value that is hidden from the
/// agent. The person's `own` answers have it too, or it is of that moment, and a
/// Retest would say "Gone".
fn only_in(
    answer: &TransactionRecord,
    own: [&Row; 2],
    nobody: &TransactionRecord,
) -> Option<String> {
    static NAMES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"["']?[A-Za-z_]\w*["']?\s*:"#).expect("a valid pattern"));
    static WORDS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\w@.-]{3,}").expect("a valid pattern"));
    let (has, lacks) = (
        text(answer.response.as_ref())?,
        text(nobody.response.as_ref()),
    );
    let lacks = lacks.unwrap_or_default();
    let own = own.map(|it| text(it.response.as_ref()).unwrap_or_default());
    let secrets = hidden::named(&has);
    let is_secret = |it: &regex::Match| {
        let is_in = |secret: &Range<usize>| secret.start < it.end() && it.start() < secret.end;
        secrets.iter().any(is_in) || hidden::looks_random(it.as_str())
    };
    let words = WORDS.find_iter(&has).filter(|it| !is_secret(it));
    let one = NAMES.find_iter(&has).chain(words).find(|it| {
        let it = it.as_str();
        !lacks.contains(it) && own.iter().all(|own| own.contains(it))
    })?;
    Some(one.as_str().to_string())
}

/// Takes out what the passive scan says of the tokens that this check made, by
/// itself or in a Retest: the check says it.
pub(crate) async fn without_its_own(session: &SessionContext, findings: &mut Vec<ScannerFinding>) {
    let is_of_one = |it: &ScannerFinding| it.category == "jwt" && it.rule_id.is_empty();
    let ids = findings.iter().filter(|it| is_of_one(it));
    let ids: Vec<_> = ids.map(|it| Some(it.record_id)).collect();
    if ids.is_empty() {
        return;
    }
    let ours = |record: &TransactionRecord| {
        let is_ours = record.notes.iter().any(|it| it == TOKEN_NOTE);
        is_ours.then_some(record.id)
    };
    let ours = session.store.read_without_bodies(&ids, ours).await;
    let ours: HashSet<Uuid> = ours.into_iter().flatten().collect();
    let told = session.scanner.snapshot(None).await;
    let is_told = |one: &ScannerFinding| {
        one.title.contains("alg:none")
            && told
                .iter()
                .filter(|it| it.category == TOKEN)
                .any(|it| (&it.host, &it.path) == (&one.host, &one.path))
    };
    findings.retain(|it| !(is_of_one(it) && (ours.contains(&it.record_id) || is_told(it))));
}

/// Says what a check would send, or runs it and comes back with what it found.
pub async fn check(
    State(state): State<Arc<AppState>>,
    allowed: Allowed,
    headers: HeaderMap,
    Json(asked): Json<CheckToken>,
) -> Response {
    match checked(state, &allowed, &headers, asked).await {
        Ok(answer) => Json(answer).into_response(),
        Err(response) => response,
    }
}

async fn checked(
    state: Arc<AppState>,
    allowed: &Allowed,
    headers: &HeaderMap,
    asked: CheckToken,
) -> Result<Value, Response> {
    let session = state.session_context_for_id(asked.session_id).await;
    let session = session.map_err(|error| session_load_error(error).into_response())?;
    let plan = asked.plan(&session, &state).await;
    let plan = plan.map_err(|why| (StatusCode::BAD_REQUEST, why).into_response())?;
    let request = &plan.request.request;
    let mut answer = serde_json::json!({
        "session_id": session.id(),
        "number": plan.number,
        "method": request.method,
        "host": plan.place,
        "path": request.path,
    });
    if asked.preview {
        answer["preview"] = true.into();
        answer["planned"] = plan.sends().into();
        return Ok(answer);
    }
    let changed = |why| (StatusCode::CONFLICT, why).into_response();
    is_as_allowed(allowed, || plan.reads()).map_err(changed)?;
    wait_for(state, session, headers, TOKEN_NOTE, |sender| async move {
        let run = Run {
            sender,
            plan,
            sent: 0,
            signed: None,
            known: None,
        };
        let outcome = serde_json::json!(run.go().await?);
        for (name, value) in outcome.as_object().into_iter().flatten() {
            answer[name] = value.clone();
        }
        Ok(answer)
    })
    .await
}

#[cfg(test)]
#[path = "token_tests.rs"]
mod tests;
