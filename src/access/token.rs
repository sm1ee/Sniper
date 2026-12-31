//! Check token. Whoever has a JWT can write another name into it, and only the
//! signature stops them. So a signed-in GET goes out with tokens that nobody
//! signed: a broken signature, none, `alg` none, a changed payload, and the public
//! key taken for a secret. That one of them is answered says nothing by itself:
//! the token has to be what signs the request in, and a token beside it has to be
//! refused. So the request is made small first, while the good token is in it:
//! nothing that may sign in or renew the token goes out beside a forged one.
//! Another folder of the host can have another verifier: the answer names where else
//! the token signs in, and nothing goes out there.

use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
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
use chrono::{DateTime, Utc};
use regex::Regex;
use rsa::{
    pkcs1::EncodeRsaPublicKey,
    pkcs8::{DecodePublicKey, EncodePublicKey},
};
use serde::Deserialize;
use serde_json::{Map, Value};
use url::Url;
use uuid::Uuid;
use x509_parser::parse_x509_certificate;

use super::{
    around::RULE,
    credentials,
    inputs::to_send_again,
    other_site::{
        capital, finding, list, no_measure, status, Came, Ended, Found, Outcome, Row, Said,
        OF_A_BROWSER, OF_ITS_KIND,
    },
    random_name, session_load_error,
    verdict::{judge, plain, Verdict},
    wait_for, with_newer, Sender, Sent,
};
use crate::{
    agent::{
        acts::{is_as_allowed, Allowed},
        hidden,
    },
    at_once::AtOnceRequest,
    model::{BodyEncoding, EditableRequest, HeaderRecord, TransactionRecord, TOKEN_NOTE},
    recheck::{FindingCheck, Shows},
    response_changes::text,
    scanner::{origin_is_same_site, percent_decode, ScannerFinding, Severity},
    service_map::request_kind,
    service_map_auth::signs_in,
    session::SessionContext,
    sign_ins::{self, may_sign_in},
    state::AppState,
    store::host_without_default_port,
    templates::dsl::hmac_sha256,
};

/// The category of what it found, and the end of its rule.
pub(crate) const TOKEN: &str = "token";
/// Those that forged ones go out for. The rest is named.
const MOST_TOKENS: usize = 3;
/// The key in both of its forms and its certificate, each with and without the last line
/// break.
const MOST_KEYS: usize = 6;
/// Answers that are read for the public key of a token.
const MOST_KEY_ROWS: usize = 20;
/// The other places of a token that are named.
const MOST_ELSEWHERE: usize = 3;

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
    match pair.split_once('=') {
        // It can be a value in base64 alone, which ends like that.
        Some((_, rest)) if rest.trim().trim_matches('=').is_empty() => {
            ("a cookie without a value".to_string(), pair.trim())
        }
        Some((name, value)) => (format!("cookie {}", name.trim()), value.trim()),
        // All of it is the value, which no text may have.
        None => ("a cookie without a name".to_string(), pair.trim()),
    }
}

/// Each header of a request, and then each cookie: its place, as `who` has it, the
/// name of the header and the value.
fn places<'a>(
    headers: impl IntoIterator<Item = &'a HeaderRecord>,
) -> Vec<(String, &'a str, &'a str)> {
    let headers = headers.into_iter();
    let (cookies, others): (Vec<_>, Vec<_>) = headers.partition(|it| is_cookie(it));
    let others = others.into_iter().map(|it| {
        let name = it.name.trim();
        (format!("{name} header"), name, &*it.value)
    });
    let cookies = cookies.into_iter().flat_map(|header| {
        let pairs = header.value.split(';').map(cookie);
        pairs.map(|(place, value)| (place, header.name.trim(), value))
    });
    others.chain(cookies).collect()
}

impl Token {
    /// The signed ones in a text. One with five parts is encrypted.
    fn all_in(text: &str) -> impl Iterator<Item = Self> + '_ {
        let found = JWT.find_iter(text);
        let found = found.filter(|it| !text[it.end()..].starts_with('.'));
        found.filter_map(|it| Self::read(it.as_str()))
    }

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

    /// The tokens of a request in what signs in there, a header before a cookie,
    /// and the one that ends first before all: another one can be what renews it.
    /// Beside them the places of those that share a value with a secret: a forged
    /// one would go out with it, so such a value is not taken apart.
    fn all(headers: &[HeaderRecord]) -> (Vec<Self>, Vec<String>) {
        let (mut all, mut shared) = (Vec::<Self>::new(), Vec::new());
        for (place, header, value) in places(headers) {
            if !signs_in(header, value) {
                continue;
            }
            for mut token in Self::all_in(value).filter(|it| !it.renews(&place)) {
                if !token.is_alone_in(value) {
                    shared.push(place);
                    break;
                }
                match all.iter_mut().find(|it| it.text == token.text) {
                    Some(known) => known.places.push(place.clone()),
                    None => {
                        token.places.push(place.clone());
                        all.push(token);
                    }
                }
            }
        }
        all.sort_by(|a, b| a.ends().total_cmp(&b.ends()));
        (all, shared)
    }

    fn is_alone_in(&self, value: &str) -> bool {
        value.contains(&self.text) && !may_renew(&value.replace(&self.text, " "))
    }

    /// Whether it is the key of an app, which is the same for all of its people.
    fn is_of_the_app(&self) -> bool {
        self.places.iter().all(|it| is_a_key_of_the_app(it))
    }

    /// Whether it is good for one use, or renews a session, by its name or by the
    /// claim that says what it is. It is spent where it goes out alone.
    fn renews(&self, place: &str) -> bool {
        const KIND: [&str; 6] = ["typ", "type", "tokentype", "tokenuse", "use", "kind"];
        let says = self.header.iter().chain(&self.claims);
        let mut says = says.filter(|(name, _)| KIND.contains(&&*plain(name)));
        let is_one = |it: &str| {
            let words = ["refresh", "remember", "invit"];
            words.iter().any(|word| plain(it).contains(word))
        };
        is_one(place) || says.any(|(_, it)| it.as_str().is_some_and(is_one))
    }

    fn ends(&self) -> f64 {
        let ends = self.claims.get("exp").and_then(Value::as_f64);
        ends.unwrap_or(f64::INFINITY)
    }

    /// Whether it may be what renews another one: that ends before it, or neither
    /// says when it does. Where both end at one moment none renews the other.
    fn can_renew(&self, other: &Self) -> bool {
        let is_later = self.ends() > other.ends() || self.ends().is_infinite();
        is_later && ![self, other].iter().any(|it| it.is_of_the_app())
    }

    fn is_in(&self, request: &EditableRequest) -> bool {
        let mut headers = request.headers.iter();
        headers.any(|it| it.value.contains(&self.text))
    }

    /// Where it is, in a sentence.
    fn place(&self) -> String {
        self.places.join(" and ")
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

/// Whether a request has a token that a check can try, for the menu of its row:
/// whether `Token::all` has something of it.
pub(crate) fn has_one(headers: &[HeaderRecord]) -> bool {
    thread_local! {
        /// The headers that were read last, as a hash, and the answer. A start asks for
        /// each row, and one client sends the same token with all of its requests.
        static LAST: Cell<(u64, bool)> = const { Cell::new((0, false)) };
    }
    let may_be = |value: &str| value.contains("eyJ");
    let headers: Vec<_> = headers.iter().filter(|it| may_be(&it.value)).collect();
    if headers.is_empty() {
        return false;
    }
    let mut asked = DefaultHasher::new();
    let names = headers.iter().map(|it| (&it.name, &it.value));
    names.for_each(|it| it.hash(&mut asked));
    let asked = asked.finish();
    let (last, had_one) = LAST.get();
    if last == asked {
        return had_one;
    }
    let mut places = places(headers).into_iter();
    let has_one = places.any(|(place, header, value)| {
        let is_one = |it: Token| !it.renews(&place);
        may_be(value) && signs_in(header, value) && Token::all_in(value).any(is_one)
    });
    LAST.set((asked, has_one));
    has_one
}

// ── What nobody signed ──

/// None of them says that the token is somebody else's, or nobody's: an app that
/// reads no signature can make an account for a name that it does not know, or
/// write into the one that has none.
#[derive(Clone, Debug, PartialEq)]
enum Way {
    /// One bit of the signature is another one.
    Broken,
    NoSignature,
    None(&'static str),
    /// The old signature, beside one more claim.
    Changed,
    /// HS256, with the public key as its secret, which this address has.
    PublicKey(String, String),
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
            Self::PublicKey(_, from) => format!("HS256 with the public key of {from}"),
        }
    }

    fn accepted(&self) -> &'static str {
        match self {
            Self::Broken | Self::Changed => "with a broken signature",
            Self::NoSignature | Self::None(_) => "without a signature",
            Self::PublicKey(..) => "with the public key as its secret",
        }
    }
}

/// What is tried where a broken signature is refused.
fn ways(keys: Vec<(String, String)>) -> Vec<Way> {
    let mut ways = vec![Way::NoSignature];
    ways.extend(["none", "None", "NONE", "nOnE"].map(Way::None));
    ways.extend(
        keys.into_iter()
            .map(|(key, from)| Way::PublicKey(key, from)),
    );
    ways.push(Way::Changed);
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

/// A key of RSA as `RSA PUBLIC KEY`, as openssl and older libraries write one.
fn as_pkcs1(key: &str) -> Option<String> {
    let key = rsa::RsaPublicKey::from_public_key_pem(key.trim()).ok()?;
    Some(pem("RSA PUBLIC KEY", key.to_pkcs1_der().ok()?.as_bytes()))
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
/// it: from the issuer of the token, or from the site that takes it. Each with
/// its address, as a report goes to people who have no row of that number.
async fn keys(session: &SessionContext, token: &Token, place: &str) -> Vec<(String, String)> {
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
    let mut found: Vec<(String, String)> = Vec::new();
    for id in rows.into_iter().flatten().rev().take(MOST_KEY_ROWS) {
        let Some(row) = session.store.get(id).await else {
            continue;
        };
        let host = host_without_default_port(&row.host, &row.scheme);
        let path = row.path.split(['?', '#']).next().unwrap_or_default();
        let address = format!("{}://{host}{path}", row.scheme);
        let its = keys_in(&text(row.response.as_ref()).unwrap_or_default(), kid);
        let its = its.into_iter().flat_map(|key| {
            let other = as_pkcs1(&key);
            [Some(key), other].into_iter().flatten()
        });
        for key in its {
            for form in [key.clone(), key.trim_end().to_string()] {
                if found.len() < MOST_KEYS && !found.iter().any(|it| it.0 == form) {
                    found.push((form, address.clone()));
                }
            }
        }
    }
    found
}

// ── Where else a token signs in ──

/// Where else HTTP has a token of the same account, by the first folders of the path:
/// `/api/v1` can have another verifier than `/api/v2`, and this check says nothing of
/// it. Those that were checked are left out, and nothing goes out for it.
async fn elsewhere(session: &SessionContext, plan: &Plan) -> Vec<Value> {
    /// `/api/v1`, `/admin/api/2024-01`, and else the first folder.
    fn first_folders(path: &str) -> String {
        static VERSION: LazyLock<Regex> = LazyLock::new(|| {
            let version = r"(?i)^(?:v\d[\w.]*|\d{4}-\d\d(?:-\d\d)?)$";
            Regex::new(version).expect("a valid pattern")
        });
        let path = path.split('?').next().unwrap_or_default();
        let parts: Vec<_> = path.split('/').skip(1).collect();
        let version = parts.iter().take(4).position(|it| VERSION.is_match(it));
        let first = &parts[..parts.len().min(version.map_or(1, |at| at + 1))];
        format!("/{}", first.join("/"))
    }
    let tokens: Vec<_> = plan.tokens.iter().map(|it| it.0.clone()).collect();
    let is_same = move |token: &Token| {
        let is_same_as = |own: &Token| {
            let is = |claim: &str| own.claims.get(claim) == token.claims.get(claim);
            own.text == token.text || own.claims.contains_key("sub") && is("sub") && is("iss")
        };
        tokens.iter().any(is_same_as)
    };
    // One client sends the same token with all of its requests.
    let known = RefCell::new(HashMap::<String, bool>::new());
    let place = plan.place.clone();
    let with_it = move |record: &TransactionRecord| {
        let is_checked = record.notes.iter().any(|it| it == TOKEN_NOTE);
        let is_answered = matches!(record.status, Some(200..=299));
        let is_file = || matches!(request_kind(record), "script" | "static");
        if !is_checked && (!is_answered || record.is_a_guess() || is_file()) {
            return None;
        }
        let sent = record.request.headers.iter();
        let sent = sent.filter(|it| it.value.contains("eyJ") && signs_in(&it.name, &it.value));
        let is_its = sent.fold(false, |is_its, header| {
            let mut known = known.borrow_mut();
            let ask = || {
                Token::all(std::slice::from_ref(header))
                    .0
                    .iter()
                    .any(&is_same)
            };
            is_its || *known.entry(header.value.clone()).or_insert_with(ask)
        });
        let is_there = is_checked || is_its;
        if !is_there || sign_ins::place_of(record).ok().as_ref() != Some(&place) {
            return None;
        }
        let leads = matches!(&*record.method, "GET" | "HEAD") && record.status != Some(101);
        let leads = leads.then_some((record.id, record.sequence));
        Some((first_folders(&record.path), is_checked, leads))
    };
    let ids: Vec<_> = session.store.ids().await.into_iter().map(Some).collect();
    let rows = session.store.read_without_bodies(&ids, with_it).await;
    // How many there are, and the last one that can be checked.
    let mut all = BTreeMap::<String, (usize, Option<(Uuid, u64)>)>::new();
    let mut checked = HashSet::from([first_folders(&plan.request.request.path)]);
    for (path, is_checked, leads) in rows.into_iter().flatten() {
        if is_checked {
            checked.insert(path);
            continue;
        }
        let (count, last) = all.entry(path).or_default();
        *count += 1;
        *last = leads.or(*last);
    }
    all.retain(|path, _| !checked.contains(path));
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_by_key(|(_, (count, _))| std::cmp::Reverse(*count));
    let all = all.into_iter().filter_map(|(path, (count, last))| {
        let (request, number) = last?;
        let requests = if count == 1 { "request" } else { "requests" };
        let says =
            format!("The same token also signs in {path} ({count} {requests}). Not checked there.");
        Some(serde_json::json!({
            "says": says, "path": path, "requests": count, "request": request, "number": number,
        }))
    });
    all.take(MOST_ELSEWHERE).collect()
}

// ── What a request signs in by ──

/// The request with the credentials that `has` lets through, by the names that
/// `who` has for them.
fn with_those(
    request: &EditableRequest,
    mut has: impl FnMut(&str, &str) -> bool,
) -> EditableRequest {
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
            is_of_all(&name) || has(&name, header.value.trim())
        }
    });
    request
}

/// What libraries write by themselves, and signs nobody in.
const OF_A_LIBRARY: [&str; 12] = [
    "x-requested-with",
    "x-inertia-version",
    "x-client-info",
    "x-apollo-operation-name",
    "apollographql-client-name",
    "apollographql-client-version",
    "next-router-state-tree",
    "x-request-id",
    "x-correlation-id",
    "traceparent",
    "sentry-trace",
    "baggage",
];

/// Whether a header is of those that go out each time.
fn is_of_all(name: &str) -> bool {
    let known = [&OF_A_BROWSER[..], &OF_ITS_KIND, &OF_A_LIBRARY];
    known.iter().any(|it| it.contains(&name)) || name.starts_with("sec-")
}

fn is_a_key_of_the_app(name: &str) -> bool {
    plain(name).contains("apikey")
}

/// The signs of the shortest value that may sign in.
const SHORTEST_SECRET: usize = 8;

/// Whether a value may sign in, or renew a token: each of some length that is no
/// number and no date. A random one can have letters alone, so nothing tells a
/// word from a secret. In JSON it is asked of each value.
fn may_renew(value: &str) -> bool {
    let value = percent_decode(value);
    let values = match serde_json::from_str(&value) {
        Ok(json @ (Value::Object(_) | Value::Array(_))) => leaves(&json),
        _ => vec![(String::new(), value)],
    };
    values.into_iter().any(|(_, value)| {
        let signs = value.chars();
        let signs = signs.filter(|it| !it.is_whitespace() && !"\"'".contains(*it));
        let (digits, others): (Vec<_>, Vec<_>) = signs.partition(char::is_ascii_digit);
        // The largest numbers have twenty of them.
        let is_a_number = digits.len() <= 20 && others.iter().all(|it| "-+.:TZ".contains(*it));
        digits.len() + others.len() >= SHORTEST_SECRET && !is_a_number
    })
}

/// What stands beside the tokens of a request, other than what goes out each time.
#[derive(Clone, Debug)]
struct Beside {
    /// `cookie sid`
    name: String,
    value: String,
    /// Whether it may sign in too, or renew a token.
    may_sign_in: bool,
}

impl Beside {
    fn all(request: &EditableRequest, tokens: &[Token]) -> Vec<Self> {
        let mut found = Vec::new();
        with_those(request, |name, value| {
            if !tokens.iter().any(|it| it.is_alone_in(value)) {
                let may_be = match name.strip_prefix("cookie ") {
                    // An app called gallery has a `_gallery_session`, and `_ga` counts visits.
                    Some(name) => {
                        let says_so = ["sess", "auth", "token"];
                        says_so.iter().any(|it| plain(name).contains(it))
                            || may_sign_in(&[HeaderRecord {
                                name: "cookie".to_string(),
                                value: format!("{name}={value}"),
                            }])
                    }
                    None => !is_a_key_of_the_app(name),
                };
                found.push(Self {
                    name: name.to_string(),
                    value: value.to_string(),
                    may_sign_in: may_be && may_renew(value),
                });
            }
            true
        });
        found
    }
}

fn names(of: &[Beside]) -> String {
    let names: Vec<_> = of.iter().map(|it| &*it.name).collect();
    names.join(", ")
}

fn without(request: &EditableRequest, token: &Token) -> EditableRequest {
    let mut rest = with_those(request, |_, value| !value.contains(&token.text));
    // An app can copy it into a header of any name.
    rest.headers.retain(|it| !it.value.contains(&token.text));
    rest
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
    /// Each with what is tried in its place.
    tokens: Vec<(Token, Vec<Way>)>,
    beside: Vec<Beside>,
}

const ADDRESS: &str = "address";

/// Where a request has a signed token that is none of those `tried`.
fn untried(request: &EditableRequest, tried: &[String]) -> Vec<String> {
    let has_one = |text: &str| Token::all_in(text).any(|it| !tried.contains(&it.text));
    // It has the address of a page, and signs nobody in.
    let is_read = |header: &str| !header.eq_ignore_ascii_case("referer");
    let places = places(&request.headers).into_iter();
    let places = places.filter(|(_, header, value)| is_read(header) && has_one(value));
    let address = has_one(&percent_decode(&request.path)).then(|| ADDRESS.to_string());
    places.map(|it| it.0).chain(address).collect()
}

impl CheckToken {
    /// The error is a sentence for whoever asked.
    pub(crate) async fn plan(
        &self,
        session: &SessionContext,
        state: &AppState,
    ) -> Result<Plan, String> {
        let (captured, place, sign_in, request) =
            to_send_again(session, state, &self.request, true).await?;
        let is_read = matches!(&*captured.method, "GET" | "HEAD") && captured.status != Some(101);
        if !is_read {
            return Err("This is for a GET or HEAD.".to_string());
        }
        let (all, shared) = Token::all(&request.request.headers);
        if all.is_empty() {
            return Err(match shared.first() {
                Some(place) => {
                    format!("The {place} has something beside the token that may renew it.")
                }
                None => "This request has no signed JWT in what signs it in.".to_string(),
            });
        }
        let address = percent_decode(&request.request.path);
        // It would sign in from there, and a finding names the address.
        if let Some(token) = all.iter().find(|it| address.contains(&it.text)) {
            let place = token.place();
            return Err(format!(
                "The token in the {place} stands in the address too."
            ));
        }
        let has_ended = |it: &Token, at: DateTime<Utc>| it.ends() < at.timestamp() as f64;
        let (ended, good): (Vec<_>, Vec<_>) =
            all.into_iter().partition(|it| has_ended(it, Utc::now()));
        // What renews a token is good for one use. Nothing renewed one that had ended
        // before the answer came, and no server reads that one.
        let mut answer = captured.response.iter().flat_map(|it| &it.headers);
        let is_renewed = answer.any(|it| it.name.eq_ignore_ascii_case("set-cookie"));
        let is_of_before = |it: &Token| !is_renewed && has_ended(it, captured.started_at);
        let goes_on = !good.is_empty() && ended.iter().all(is_of_before);
        if let Some(token) = ended.first().filter(|_| !goes_on) {
            let mut others = Beside::all(&request.request, std::slice::from_ref(token));
            others.retain(|it| it.may_sign_in);
            if !others.is_empty() {
                let (place, others) = (token.place(), names(&others));
                return Err(format!(
                    "The token in the {place} has ended, and {others} may renew it."
                ));
            }
        }
        let tried = if goes_on { good } else { ended };
        let beside = Beside::all(&request.request, &tried);
        let mut tokens = Vec::new();
        for token in tried {
            let ways = ways(keys(session, &token, &place).await);
            tokens.push((token, ways));
        }
        Ok(Plan {
            place,
            request,
            number: captured.sequence,
            sign_in,
            tokens,
            beside,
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

    /// The most requests that go out: it as it is twice, without what stands beside
    /// the tokens or what of it may sign in, and without each token. Then for each
    /// that is tried it alone, a broken signature, each way, one of them again beside
    /// a broken one, and the token as it is.
    pub(crate) fn sends(&self) -> usize {
        let (all, count) = (self.beside.len(), self.tokens.len());
        let words = self.beside.iter().filter(|it| !it.may_sign_in).count();
        let beside = usize::from(all > 0) + usize::from((1..all).contains(&words));
        let mut tried: Vec<_> = self.tokens.iter().map(|it| it.1.len() + 5).collect();
        tried.sort_by(|a, b| b.cmp(a));
        // The first one is not sent alone again.
        2 + beside + count + tried.iter().take(MOST_TOKENS).sum::<usize>() - 1
    }
}

// ── The run ──

const ANOTHER: &str = "another answer";
const PART: &str = "Only a part is the same";

/// What an answer is, beside those that the request gets as it is.
enum Given {
    Same,
    /// How: "401", or "another answer" where the status is the same.
    Refused(String),
    /// Why nobody can tell.
    Unclear(String),
}

/// Whether an answer is the person's `own`, all of it. A server that fails on a
/// token refuses it too: the request as it is comes before and after. Another
/// answer is no refusal while it has a whole value of the person's that none of
/// those has that are `refused`, if there are any to tell by.
async fn given(own: &[Row; 2], other: &Row, refused: &[Row]) -> Given {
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
        if other.status != own[0].status {
            return Given::Refused(now);
        }
        if is_empty(other) && is_as_long {
            return Given::Same;
        }
        // A page that has the token in it is as long as that makes it.
        let asks = |it: &Row| {
            let values = it.request.headers.iter().map(|it| it.value.len());
            values.sum::<usize>()
        };
        let is_known = asks(other) == asks(&own[1])
            || refused.is_empty()
            || refused.iter().any(|it| size(it) == size(other));
        return match is_known || !is_empty(other) {
            true => Given::Refused(ANOTHER.to_string()),
            false => Given::Unclear("It has another length".to_string()),
        };
    }
    let ([first, again], row, refused) = (own.clone(), Arc::clone(other), refused.to_vec());
    let judged = tokio::task::spawn_blocking(move || {
        let judged = judge(&first, &again, &row, true);
        let is_told = match judged.0 {
            Verdict::Same => !lacks_a_value([&first, &again], &row),
            Verdict::Different => {
                let of_both: HashSet<_> = values(&first)
                    .intersection(&values(&again))
                    .cloned()
                    .collect();
                let theirs: HashSet<_> = refused.iter().flat_map(|it| values(it)).collect();
                let mut its = values(&row).into_iter();
                refused.is_empty() || !its.any(|it| of_both.contains(&it) && !theirs.contains(&it))
            }
            _ => true,
        };
        match is_told {
            true => judged,
            false => (Verdict::Unclear, Some(PART.to_string())),
        }
    });
    match judged.await.unwrap_or((Verdict::Unclear, None)) {
        (Verdict::Same, _) => Given::Same,
        (Verdict::Refused | Verdict::Different, _) => Given::Refused(ANOTHER.to_string()),
        (Verdict::Unclear, why) => {
            Given::Unclear(why.unwrap_or("The status is another one".to_string()))
        }
    }
}

/// Each value in JSON that says something, with the names it stands under.
fn leaves(json: &Value) -> Vec<(String, String)> {
    fn add(json: &Value, at: &str, all: &mut Vec<(String, String)>) {
        match json {
            Value::Null => {}
            Value::String(text) if text.trim().is_empty() => {}
            Value::Array(items) => items.iter().for_each(|it| add(it, &format!("{at}[]"), all)),
            Value::Object(fields) => {
                let fields = fields.iter();
                fields.for_each(|(name, it)| add(it, &format!("{at}.{name}"), all));
            }
            value => all.push((at.to_string(), value.to_string())),
        }
    }
    let mut all = Vec::new();
    add(json, "", &mut all);
    all
}

/// The JSON that is all of a script, or that it gives to one name.
fn json_of_script(text: &str) -> Option<Value> {
    let (start, end) = (text.find(['{', '['])?, text.rfind(['}', ']'])?);
    let before = text[..start].trim_end();
    let is_given = before.is_empty() || before.ends_with(['=', '(']);
    serde_json::from_str(text.get(start..=end).filter(|_| is_given)?).ok()
}

/// The whole values of an answer: those of JSON, also in a script, the texts between
/// two tags, or the lines.
fn values(row: &TransactionRecord) -> HashSet<(String, String)> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new("<[^>]*>").expect("a valid pattern"));
    let body = text(row.response.as_ref()).unwrap_or_default();
    if let Ok(json) = serde_json::from_str(&body) {
        return leaves(&json).into_iter().collect();
    }
    let parts: Vec<_> = match body.trim_start().starts_with('<') {
        true => TAG.split(&body).collect(),
        false => body.lines().collect(),
    };
    let parts = parts.into_iter().map(str::trim);
    let parts = parts.filter(|it| it.contains(char::is_alphanumeric));
    let parts = parts.flat_map(|it| match json_of_script(it) {
        Some(json) => leaves(&json),
        None => vec![(String::new(), it.to_string())],
    });
    parts.collect()
}

/// Whether an answer has nothing where both of the person's `own` have a value,
/// also one that changes by itself.
fn lacks_a_value(own: [&Row; 2], row: &TransactionRecord) -> bool {
    let places = |row: &TransactionRecord| -> HashSet<String> {
        values(row).into_iter().map(|(at, _)| at).collect()
    };
    let ([first, again], its) = (own.map(|it| places(it)), places(row));
    first
        .iter()
        .any(|it| again.contains(it) && !its.contains(it))
}

/// Finds each of these values in an answer, also escaped: a page can give back what
/// it was asked with. It is nothing of the person's.
fn shape_of<'a>(values: impl Iterator<Item = &'a str>) -> Option<Regex> {
    let as_written = |text: &str| {
        let sign = |it: char| match it {
            '.' | '-' | '_' => {
                let (hex, number) = (format!("{:02x}", it as u32), it as u32);
                format!(r"(?:\\?[{it}]|(?i:%{hex}|\\u00{hex}|\\x{hex}|&#x0*{hex};)|&#0*{number};)")
            }
            it => regex::escape(&it.to_string()),
        };
        text.chars().map(sign).collect::<String>()
    };
    let shapes: Vec<_> = values.map(as_written).collect();
    Regex::new(&shapes.join("|"))
        .ok()
        .filter(|_| !shapes.is_empty())
}

/// The answer with `put` in the place of what has this shape.
fn with_put(row: &Row, shape: &Regex, put: &str) -> Row {
    let body = text(row.response.as_ref()).unwrap_or_default();
    let Cow::Owned(body) = shape.replace_all(&body, put) else {
        return Arc::clone(row);
    };
    let mut rest = (**row).clone();
    if let Some(response) = &mut rest.response {
        response.body_preview = body;
        response.body_encoding = BodyEncoding::Utf8;
    }
    Arc::new(rest)
}

/// The answers without the person's own token and the one that was `sent`, or a
/// part of these.
fn without_sent(rows: [Row; 3], sent: &str, own: &str) -> [Row; 3] {
    // A shorter part is found in other words.
    const SHORTEST: usize = 16;
    // The own one comes first: one without its signature is the start of it.
    let parts = own.split('.').chain(sent.split('.'));
    let parts = parts.filter(|it| it.len() >= SHORTEST);
    match shape_of([own, sent].into_iter().chain(parts)) {
        Some(shape) => rows.map(|row| with_put(&row, &shape, "")),
        None => rows,
    }
}

/// The person's answers to `before`, with what `now` lacks of it as if it changed by
/// itself: an answer can give back an id that was sent, or make one where none was.
/// Beside them whether the `other` answer has the rest: what was sent can be the name
/// of a field too, and all in it be missing. `None` where nothing was left out.
fn without_left_out(
    own: &[Row; 2],
    before: &EditableRequest,
    now: &EditableRequest,
    other: &Row,
) -> Option<([Row; 2], bool)> {
    let values = |request: &EditableRequest| -> HashSet<String> {
        let places = places(&request.headers).into_iter();
        let values = places.flat_map(|(_, _, value)| value.split_whitespace());
        let values = values.filter(|it| it.len() >= SHORTEST_SECRET);
        values.map(str::to_string).collect()
    };
    let gone = &values(before) - &values(now);
    let shape = shape_of(gone.iter().map(String::as_str))?;
    let [first, again] = [&own[0], &own[1]].map(|it| with_put(it, &shape, ""));
    let has_the_rest = !lacks_a_value([&first, &again], other);
    let again = with_put(&own[1], &shape, &random_name());
    Some(([first, again], has_the_rest))
}

fn unclear(says: String, row: &Row) -> Said {
    Said::new(Came::Unclear, says).by(row)
}

fn not_told(what: &str, row: &Row, why: &str) -> Said {
    let what = capital(what);
    unclear(format!("{what} gives {}. {why}.", status(row)), row)
}

/// A request of the person's, and two of its answers.
struct Asked {
    /// It loses what the answer does not need.
    request: EditableRequest,
    own: [Row; 2],
}

/// A token that the answer is not given without.
struct SignsIn {
    token: Token,
    ways: Vec<Way>,
    /// The answer without the token, and what that is.
    nobody: (Row, String),
}

/// The tokens of which no forged one was taken.
#[derive(Default)]
struct Refused {
    places: Vec<String>,
    /// Those whose public key could be the secret of one, and is not known.
    without_key: Vec<String>,
    /// What a broken signature gives.
    how: Vec<String>,
    shown_by: Option<Uuid>,
}

impl Refused {
    fn add(&mut self, it: &SignsIn, how: String, broken: &Row) {
        let has_none = |alg: &str| alg.starts_with("HS") || alg.eq_ignore_ascii_case("none");
        let is_tried = it.ways.iter().any(|it| matches!(it, Way::PublicKey(..)));
        if !is_tried && !has_none(it.token.alg()) {
            self.without_key.push(it.token.place());
        }
        self.places.push(it.token.place());
        self.how.extend((!self.how.contains(&how)).then_some(how));
        self.shown_by = Some(broken.id);
    }

    fn said(&self) -> Said {
        let (places, how) = (self.places.join(" and "), self.how.join(" or "));
        let mut says = format!(
            "No forged token in the {places} is accepted, and a broken signature gives {how}."
        );
        if !self.without_key.is_empty() {
            says += &format!(
                " The public key of the token in the {} was not tried as a secret, as Sniper \
                 found none in HTTP that it can use.",
                self.without_key.join(" and ")
            );
        }
        Said {
            shown_by: self.shown_by,
            ..Said::new(Came::NotFound, says)
        }
    }
}

struct Run {
    sender: Sender,
    plan: Plan,
    sent: usize,
    /// The request that a Retest tells the end of the token by.
    signed: Option<Uuid>,
    /// What the scan lists of a secret that anybody knows.
    known: Option<Uuid>,
    /// The tokens that forged ones went out for.
    tried: Vec<String>,
    refused: Refused,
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

    /// Sends a token that nobody signed, and says what is given for it.
    async fn send_with(
        &mut self,
        asked: &Asked,
        it: &SignsIn,
        way: &Way,
        refused: &[Row],
    ) -> Result<(Row, Given), Ended> {
        let (forged, own) = (way.forge(&it.token), &asked.own);
        let sent = with_token(&asked.request, &it.token, &forged);
        let row = self.send(sent).await?;
        let rows = [&own[0], &own[1], &row].map(Arc::clone);
        let (sent, signed) = (forged.clone(), it.token.text.clone());
        let rows = tokio::task::spawn_blocking(move || without_sent(rows, &sent, &signed));
        let [first, again, answer] = rows.await.map_err(|error| error.to_string())?;
        let own = [first, again];
        let given = given(&own, &answer, refused).await;
        // An answer that says what is in the token shows that the claim was read.
        let forged = Token::read(&forged).filter(|_| *way == Way::Changed);
        let shows_the_claim = forged.is_some_and(|forged| {
            let body = text(row.response.as_ref()).unwrap_or_default();
            let mut names = forged.claims.keys();
            names.any(|name| !it.token.claims.contains_key(name) && body.contains(&**name))
        });
        let given = match given {
            Given::Unclear(_)
                if shows_the_claim
                    && row.status == own[0].status
                    && !lacks_a_value([&own[0], &own[1]], &answer) =>
            {
                Given::Same
            }
            given => given,
        };
        Ok((row, given))
    }

    /// Whether the person gets their own answer to a request that lacks something of
    /// theirs, which then stays out. If not, the answer that they get.
    async fn is_enough(
        &mut self,
        asked: &mut Asked,
        request: EditableRequest,
    ) -> Result<Result<(), (Row, Given)>, Ended> {
        let row = self.send(request.clone()).await?;
        let mut came = given(&asked.own, &row, &[]).await;
        if !matches!(came, Given::Same) {
            let (own, before, now) = (asked.own.clone(), asked.request.clone(), request.clone());
            let other = Arc::clone(&row);
            let own =
                tokio::task::spawn_blocking(move || without_left_out(&own, &before, &now, &other));
            if let Some((own, has_the_rest)) = own.await.map_err(|error| error.to_string())? {
                match given(&own, &row, &[]).await {
                    Given::Same if !has_the_rest => {}
                    without => came = without,
                }
            }
        }
        Ok(match came {
            Given::Same => {
                (asked.request, asked.own[1]) = (request, row);
                Ok(())
            }
            given => Err((row, given)),
        })
    }

    /// Leaves out what stands beside the tokens, while each of them is there, or all
    /// of it that may sign in, and gives the rest. That goes out in the request as it
    /// is and in no other: where a proxy signs several cookies together, one that is
    /// missing makes the server use what renews them. So where it is needed the check
    /// ends.
    async fn make_small(&mut self, asked: &mut Asked) -> Result<Result<Vec<Beside>, Said>, Ended> {
        let all = self.plan.beside.clone();
        let (may_sign_in, words): (Vec<_>, Vec<_>) =
            all.iter().cloned().partition(|it| it.may_sign_in);
        let mut last = None;
        let with_words = (!words.is_empty()).then_some(words);
        for left in std::iter::once(Vec::new()).chain(with_words) {
            if left.len() == all.len() {
                return Ok(Ok(left));
            }
            let has = |those: &[Beside], name: &str, value: &str| {
                let mut those = those.iter();
                those.any(|it| (&*it.name, &*it.value) == (name, value))
            };
            let request = with_those(&asked.request, |name, value| {
                has(&left, name, value) || !has(&all, name, value)
            });
            match self.is_enough(asked, request).await? {
                Ok(()) => return Ok(Ok(left)),
                Err(other) => last = Some(other),
            }
        }
        let (tokens, others) = (self.tokens(), names(&may_sign_in));
        let does = if tokens == "token" { "does" } else { "do" };
        let (row, given) = last.expect("one went out");
        let says = match given {
            Given::Unclear(why) => {
                return Ok(Err(not_told(
                    &format!("the request without {others}"),
                    &row,
                    &why,
                )));
            }
            Given::Refused(how) if how == ANOTHER => {
                format!("The answer is another one without {others}.")
            }
            _ => format!("The {tokens} {does} not sign in without {others}."),
        };
        Ok(Err(unclear(says, &row)))
    }

    fn tokens(&self) -> &'static str {
        match self.plan.tokens.len() {
            1 => "token",
            _ => "tokens",
        }
    }

    async fn look(&mut self) -> Result<Said, Ended> {
        let mut own = Vec::new();
        for _ in 0..2 {
            let row = self.send(self.plan.request.request.clone()).await?;
            if let Some(why) = no_measure(&row) {
                let (Sender { state, session, .. }, place) = (&self.sender, &self.plan.place);
                let who = self.plan.sign_in.as_ref();
                let who = who.and_then(|name| state.sign_ins.id(name, place));
                let why = with_newer(state, session, who, place, why).await;
                return Ok(unclear(format!("{why}."), &row));
            }
            own.push(row);
        }
        let own: [Row; 2] = own.try_into().expect("it was sent twice");
        if let Given::Unclear(why) = given(&own, &own[1], &[]).await {
            return Ok(unclear(format!("{why}."), &own[1]));
        }
        let request = self.plan.request.request.clone();
        let mut asked = Asked { request, own };
        let left = match self.make_small(&mut asked).await? {
            Ok(left) => left,
            Err(said) => return Ok(said),
        };
        let small = asked.request.clone();
        let (mut needed, mut others) = (Vec::new(), Vec::new());
        // The one that ends last goes first, as it can be what renews another. Where
        // it is needed, none goes out without that one.
        for (token, ways) in self.plan.tokens.clone().into_iter().rev() {
            let mut all = self.plan.tokens.iter().map(|it| &it.0);
            let renews = |it: &&Token| it.text != token.text && it.can_renew(&token);
            if let Some(other) = all.find(|it| renews(it) && it.is_in(&asked.request)) {
                let says = format!(
                    "Not sent without the token in the {}: the one in the {} may renew it.",
                    token.place(),
                    other.place()
                );
                return Ok(unclear(says, &asked.own[1]));
            }
            let rest = without(&asked.request, &token);
            match self.is_enough(&mut asked, rest).await? {
                Err((row, Given::Refused(how))) => needed.push(SignsIn {
                    token,
                    ways,
                    nobody: (row, how),
                }),
                Err((row, Given::Unclear(why))) => {
                    return Ok(not_told("the request without the token", &row, &why));
                }
                // One that ends before a needed one was there without it, and signs
                // nobody in.
                _ if !needed.is_empty() => {}
                _ => others.push((token, ways)),
            }
        }
        needed.reverse();
        needed.sort_by_key(|it| it.token.is_of_the_app());
        let Some(first) = needed.first() else {
            let (tokens, with) = (self.tokens(), names(&left));
            let (came, with) = match with.is_empty() {
                true => (Came::NotFound, with),
                false => (Came::Unclear, format!(", with {with}")),
            };
            let says = format!("The answer is the same without the {tokens}{with}.");
            return Ok(Said::new(came, says).by(&asked.own[1]));
        };
        if let Some(other) = needed.get(1).filter(|it| !it.token.is_of_the_app()) {
            let says = format!(
                "The token in the {} does not sign in without the one in the {}.",
                first.token.place(),
                other.token.place()
            );
            return Ok(unclear(says, &other.nobody.0));
        }
        for it in &needed {
            if let Some(said) = self.try_one(&asked, it).await? {
                return Ok(said);
            }
        }
        // One that may renew another does not go out without that.
        others.retain(|(it, _)| {
            !self
                .plan
                .tokens
                .iter()
                .any(|(other, _)| it.can_renew(other))
        });
        let most = MOST_TOKENS.saturating_sub(needed.len());
        for (token, ways) in others.into_iter().take(most) {
            let of_others = self.plan.tokens.iter().map(|it| &it.0);
            let of_others = of_others.filter(|it| it.text != token.text && !it.is_of_the_app());
            let alone = of_others.fold(small.clone(), |it, other| without(&it, other));
            let mut own = Asked {
                request: small.clone(),
                own: asked.own.clone(),
            };
            if self.is_enough(&mut own, alone).await?.is_err() {
                continue;
            }
            let nobody = first.nobody.clone();
            let it = SignsIn {
                token,
                ways,
                nobody,
            };
            if let Some(said) = self.try_one(&own, &it).await? {
                return Ok(said);
            }
        }
        Ok(self.refused.said())
    }

    /// Tries what nobody signed in the place of one token. Nothing comes back where
    /// each is refused, and the signed one is taken still.
    async fn try_one(&mut self, asked: &Asked, it: &SignsIn) -> Result<Option<Said>, Ended> {
        self.signed = Some(asked.own[1].id);
        self.tried.push(it.token.text.clone());
        let said = match self.look_at(asked, it).await? {
            Some(mut said) if said.came == Came::Unclear => {
                if self.plan.tokens.len() > 1 {
                    said.says = format!("{}: {}", capital(&it.token.place()), said.says);
                }
                return Ok(Some(said));
            }
            said => said,
        };
        // An ended token and a server that is down take no other one either.
        let last = self.send(asked.request.clone()).await?;
        let now = match given(&asked.own, &last, &[]).await {
            Given::Same => None,
            Given::Refused(how) => Some(how),
            Given::Unclear(_) => Some(status(&last)),
        };
        if let Some(now) = now {
            let says = format!("The signed token gives {now} now.");
            return Ok(Some(unclear(says, &last)));
        }
        if said.is_some() {
            return Ok(said);
        }
        self.known = known_secret(&self.sender.session, &last, &it.token).await;
        Ok(self.known.map(|_| {
            let said = self.refused.said();
            Said {
                came: Came::Found,
                says: format!("Signed with a known secret. {}", said.says),
                ..said
            }
        }))
    }

    /// What one of its forged tokens comes to, or nothing where each is refused.
    async fn look_at(&mut self, asked: &Asked, it: &SignsIn) -> Result<Option<Said>, Ended> {
        let mut nobody = vec![Arc::clone(&it.nobody.0)];
        let (broken, given) = self.send_with(asked, it, &Way::Broken, &nobody).await?;
        let mut left = None;
        let refused = match given {
            Given::Refused(how) => how,
            Given::Same => {
                return self
                    .look_at_an_unread_one(asked, it, broken)
                    .await
                    .map(Some)
            }
            Given::Unclear(why) => {
                let said = not_told(&Way::Broken.name(), &broken, &why);
                // It is another answer, and only one that gets all of it is taken.
                if why != PART {
                    return Ok(Some(said));
                }
                left = Some(said);
                ANOTHER.to_string()
            }
        };
        nobody.push(Arc::clone(&broken));
        for way in &it.ways {
            let (row, given) = self.send_with(asked, it, way, &nobody).await?;
            match given {
                Given::Refused(_) => continue,
                Given::Unclear(why) => {
                    left.get_or_insert(not_told(&way.name(), &row, &why));
                    continue;
                }
                Given::Same => {}
            }
            // By chance one gets through, and a broken one does not.
            for (way, same) in [(way, true), (&Way::Broken, false)] {
                let (again, given) = self.send_with(asked, it, way, &nobody[..1]).await?;
                if matches!(given, Given::Same) != same {
                    let name = capital(&way.name());
                    let says = format!("{name} is taken one time and refused another.");
                    return Ok(Some(unclear(says, &again)));
                }
            }
            if *way == Way::Changed {
                let says = format!("A changed payload gives the same, and a broken signature gives {refused}. A session that is kept by its signature does the same.");
                return Ok(Some(unclear(says, &row)));
            }
            let refused = format!("a broken one gives {refused}");
            return Ok(Some(found(&asked.own, it, way, row, &broken, &refused)));
        }
        if left.is_none() {
            self.refused.add(it, refused, &broken);
        }
        Ok(left)
    }

    /// A broken signature is taken. A gate that keeps the tokens it has checked takes
    /// the old claims alone. Whose the token is stays untried, for the reason at `Way`,
    /// and the finding tells the person to look.
    async fn look_at_an_unread_one(
        &mut self,
        asked: &Asked,
        it: &SignsIn,
        broken: Row,
    ) -> Result<Said, Ended> {
        for way in [Way::Changed, Way::Broken] {
            let nobody = std::slice::from_ref(&it.nobody.0);
            let (row, given) = self.send_with(asked, it, &way, nobody).await?;
            let gives = match given {
                Given::Same => continue,
                Given::Refused(how) => format!("{how}."),
                Given::Unclear(why) => format!("{}. {why}.", status(&row)),
            };
            let name = way.name();
            let says = format!("A broken signature gives the same, and {name} gives {gives}");
            return Ok(unclear(says, &row));
        }
        let refused = format!("no token gives {}", it.nobody.1);
        Ok(found(
            &asked.own,
            it,
            &Way::Broken,
            broken,
            &it.nobody.0,
            &refused,
        ))
    }

    /// Lists a finding, and gives its id.
    async fn write(&self, found: Found) -> Option<Uuid> {
        let (state, session) = (&self.sender.state, &self.sender.session);
        let mut finding = found.finding;
        let (control, shows) = (found.control, Some(found.shows));
        let check = FindingCheck::new(state, session, &found.row, control, shows).await;
        finding.check = check.ok().flatten().map(|check| FindingCheck {
            signed_id: self.signed,
            ..check
        });
        let id = list(session, finding).await;
        session.schedule_state_persist();
        id
    }

    async fn go(mut self) -> Result<Outcome, String> {
        let mut said = Said::of(self.look().await, self.sent)?;
        let mut rest = untried(&self.plan.request.request, &self.tried);
        // Where nothing was tried, the reason for that says all, or the answer is the
        // same without each but this one.
        if self.tried.is_empty() {
            rest.retain(|it| it == ADDRESS && said.came != Came::Unclear);
        }
        if said.came != Came::Found && !rest.is_empty() {
            if said.came == Came::NotFound {
                // It is no word on those that are left.
                let (first, says) = said.says.split_at(1);
                said.says = format!("Not all was tried: {}{says}", first.to_ascii_lowercase());
            }
            said.came = Came::Unclear;
            said.says += &format!(" Not tried: {}.", rest.join(", "));
        }
        let severity = said.found.as_ref().map(|it| it.finding.severity.clone());
        let severity = severity.unwrap_or(Severity::High);
        let finding = match said.found {
            Some(found) => self.write(found).await,
            None => self.known,
        };
        Ok(Outcome {
            came: said.came,
            says: said.says,
            sent: self.sent,
            shown_by: said.shown_by,
            severity: (said.came == Came::Found).then_some(severity),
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
    let what = match way {
        Way::Broken => "it".to_string(),
        Way::NoSignature => "an empty one".to_string(),
        _ => way.name(),
    };
    let mut says =
        format!("Accepted {accepted}: {what} gives the same as the signed token, {refused}.");
    let (mut severity, mut facts) = (Severity::High, says.clone());
    if *way == Way::Broken {
        severity = Severity::Medium;
        says += " Whose the token is was not tried.";
        facts = format!("The server gives the same answer for a token whose signature is broken, and {} without a token. Whose the token is was not tried: check whether the answer has anything of the person's.", it.nobody.1);
    }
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
            severity,
            format!("{facts} The token is in the {places}.{claims}"),
            format!("{}: {}", capital(&places), way.name()),
            &row,
        ),
        control: Some(control.id),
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

/// Whether the passive scan says this of a token that this check made, by itself or
/// in a Retest: the check says it. `told` is what the checks found.
pub(super) fn is_its_own(
    one: &ScannerFinding,
    record: &TransactionRecord,
    told: &[ScannerFinding],
) -> bool {
    if one.category != "jwt" || !one.rule_id.is_empty() {
        return false;
    }
    let mut words = ["alg:none", "without a signature"].into_iter();
    let mut told = told.iter().filter(|it| it.category == TOKEN);
    record.notes.iter().any(|it| it == TOKEN_NOTE)
        || words.any(|it| one.title.contains(it))
            && told.any(|it| (&it.host, &it.path) == (&one.host, &one.path))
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
        "sign_in": plan.sign_in,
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
    let elsewhere = elsewhere(&session, &plan).await;
    if !elsewhere.is_empty() {
        answer["elsewhere"] = elsewhere.into();
    }
    wait_for(state, session, headers, TOKEN_NOTE, |sender| async move {
        let run = Run {
            sender,
            plan,
            sent: 0,
            signed: None,
            known: None,
            tried: Vec::new(),
            refused: Refused::default(),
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
