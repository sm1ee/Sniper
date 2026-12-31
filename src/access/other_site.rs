//! Try as another site. A page of any site can make a browser send a request
//! with the person's cookies, and the server says by the origin that it allows
//! whether that page reads the answer. So a signed-in GET goes out as such a page
//! would send it, with the origins that a check of them often lets through. One
//! that is allowed counts only where a browser sends the cookie from there, and
//! where the answer has what nobody gets who is signed out. An answer that is a
//! script needs no such word: any page runs it. Neither does a WebSocket, whose
//! server has to look at the origin itself: only its handshake goes out. A write goes
//! out once at most, behind what a browser asks first (`writes`).

use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock},
};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;
use uuid::Uuid;

use super::{
    around::{denies, RULE},
    credentials, ended_early, has_random_name,
    inputs::to_send_again,
    is_kept, random_name, session_load_error,
    verdict::{holds, in_body, judge, Verdict, CUT_OFF},
    wait_for, with_newer, with_why, AccessAnswer, Sender, Sent,
};
use crate::{
    agent::acts::{is_as_allowed, Allowed},
    at_once::AtOnceRequest,
    model::{
        BodyEncoding, EditableRequest, HeaderRecord, MessageRecord, TransactionRecord, CHANGE_NOTE,
        OTHER_SITE_NOTE,
    },
    proxy::{is_websocket_upgrade_editable, HUNG_UP, NEXT_MESSAGE},
    recheck::{self, is_cut, FindingCheck, Shows},
    response_changes::{compare, is_random, text, Change},
    scanner::{origin_is_same_site, ScannerFinding, Severity, AGENT_RULE_PREFIX},
    service_map_auth::{credentials as scheme_of, has_key_in_url, signs_in},
    session::SessionContext,
    sign_ins::{self, is_against_forgery, looks_signed_out, may_sign_in, who},
    state::AppState,
};

pub(crate) mod writes;

use writes::{is_write, Write};

/// The category of what it found, and the end of its rule.
pub(crate) const OTHER_SITE: &str = "other_site";
/// How the finding of an origin that is allowed says which.
const ALLOWS: &str = "Access-Control-Allow-Origin: ";

// ── The origins ──

/// Whose page an origin is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Whose {
    Anybody,
    /// Of a name that anybody can register, since it looks like the site's own.
    Lookalike,
    /// Of the site, on a host that somebody else may write to.
    Subdomain,
    /// Of whoever is on the network of the person.
    Http,
}

impl Whose {
    fn page(self) -> &'static str {
        match self {
            Self::Anybody => "Any site",
            Self::Lookalike => "Another site",
            Self::Subdomain => "A page on another subdomain",
            Self::Http => "A page over http",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Origin {
    pub whose: Whose,
    pub value: String,
    /// Whether a browser sends cookies with SameSite from there.
    is_same_site: bool,
}

/// The part of a host that somebody registers.
fn site_of(host: &str) -> &str {
    let ends = host.rmatch_indices('.').map(|(dot, _)| &host[dot + 1..]);
    let is_site = |end: &&str| origin_is_same_site(&format!("https://{end}"), "https", host);
    ends.chain([host]).find(is_site).unwrap_or(host)
}

/// The origins that go out, the worst first. `own` is the one that the pages of
/// the site have, and `to` is where the request goes.
pub(super) fn origins(own: &Url, to: &Url) -> Vec<Origin> {
    let (scheme, host) = (own.scheme(), own.host_str().unwrap_or_default());
    let mut all = vec![
        (
            Whose::Anybody,
            format!("{scheme}://{}.example.net", random_name()),
        ),
        // What a frame in a sandbox has, on any page.
        (Whose::Anybody, "null".to_string()),
    ];
    if !host.starts_with('[') {
        let begins = format!("{scheme}://{host}.{}.example.net", random_name());
        all.push((Whose::Lookalike, begins));
    }
    let site = site_of(host);
    if site.contains('.') && host.parse::<std::net::Ipv4Addr>().is_err() {
        // Behind more letters of the app's own host it would be a subdomain.
        all.push((
            Whose::Lookalike,
            format!("{scheme}://{}{site}", random_name()),
        ));
        let front = host.strip_suffix(site).and_then(|it| it.strip_suffix('.'));
        // The dot of a pattern that is any letter.
        all.extend(front.map(|front| (Whose::Lookalike, format!("{scheme}://{front}x{site}"))));
        let below = format!("{scheme}://{}.{site}", random_name());
        all.push((Whose::Subdomain, below));
    }
    if scheme == "https" {
        all.push((Whose::Http, format!("http://{host}")));
    }
    let to_host = to.host_str().unwrap_or_default();
    let origin = |(whose, value): (Whose, String)| Origin {
        whose,
        is_same_site: origin_is_same_site(&value, to.scheme(), to_host),
        value,
    };
    all.into_iter().map(origin).collect()
}

/// Whether an origin is one of `origins` with more letters before the site of `to`: a
/// random name, or the front of its own host and an `x`.
pub(crate) fn is_lookalike(to: &str, origin: &str) -> bool {
    let host = |it: &str| Url::parse(it).ok()?.host_str().map(str::to_string);
    let (Some(to), Some(host)) = (host(to), host(origin)) else {
        return false;
    };
    let front = host.strip_suffix(site_of(&to));
    front.is_some_and(|front| front.ends_with('x') || has_random_name(front))
}

/// Whether a browser lets a page of this origin read the answer that came with
/// the person's cookies. `*` does not, and neither does a header that is there
/// twice.
fn allows(answer: &TransactionRecord, origin: &str) -> bool {
    let headers = answer.response.iter().flat_map(|it| &it.headers);
    let says = |name: &str, value: &str| {
        let mut all = headers
            .clone()
            .filter(|it| it.name.eq_ignore_ascii_case(name));
        let is_it = all
            .next()
            .is_some_and(|it| it.value.trim_matches([' ', '\t']) == value);
        is_it && all.next().is_none()
    };
    says("access-control-allow-origin", origin) && says("access-control-allow-credentials", "true")
}

/// What a page has of an answer that it runs as a script.
#[derive(Clone, Debug, PartialEq)]
enum Script {
    /// It calls this function of the page.
    Calls(String),
    /// It leaves the data in this variable.
    Sets(String),
}

impl Script {
    /// What a script does first, if a page gets something by it.
    fn of(body: &str) -> Option<Self> {
        static FIRST: LazyLock<Regex> = LazyLock::new(|| {
            let first = r#"(?sx)^(?:\s|\u{feff}|;|/\*.*?\*/|//[^\n]*\n|(?:"use\ strict"|'use\ strict');?)*
                (?:typeof\s+[\w$.]+\s*===?\s*["']function["']\s*&&\s*)?
                (?:
                    (?:var|let|const)\s+(?P<new>[\w$]+)\s*=\s*(?:[\[{"']|JSON\.parse)
                    | (?P<old>[A-Za-z_$][\w$]*(?:\.[\w$]+|\["?\w+"?\])*)\s*(?:
                        (?P<calls>\()\s*[\[{"']
                        | =\s*(?:[\[{"']|JSON\.parse)
                    )
                )"#;
            Regex::new(first).expect("a valid pattern")
        });
        let first = FIRST.captures(body)?;
        let name = first
            .name("new")
            .or(first.name("old"))?
            .as_str()
            .to_string();
        Some(match first.name("calls") {
            Some(_) => Self::Calls(name),
            None => Self::Sets(name),
        })
    }

    /// The same of an answer that a browser lets a page of another site run.
    fn in_answer(answer: &TransactionRecord, is_same_site: bool) -> Option<Self> {
        runs(answer, is_same_site)?;
        Self::of(&text(answer.response.as_ref())?)
    }

    fn says(&self) -> String {
        match self {
            Self::Calls(name) => format!("as a script it calls {name}"),
            Self::Sets(name) => format!("as a script it sets {name}"),
        }
    }
}

/// Whether an answer is a script by its type. None where a browser lets no page of another
/// site run it.
fn runs(answer: &TransactionRecord, is_same_site: bool) -> Option<bool> {
    let response = answer.response.as_ref()?;
    let header = |name: &str| {
        response
            .header_value(name)
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    let kind = header("content-type");
    let kind = kind.split(';').next().unwrap_or_default().trim();
    let is_script = kind.ends_with("javascript") || kind.ends_with("ecmascript");
    let is_kept_out = match header("x-content-type-options").trim() {
        "nosniff" => !is_script,
        _ => {
            kind == "text/csv"
                || ["image/", "audio/", "video/"]
                    .iter()
                    .any(|it| kind.starts_with(it))
        }
    };
    let is_kept_out = is_kept_out
        || match header("cross-origin-resource-policy").trim() {
            "same-origin" => true,
            "same-site" => !is_same_site,
            _ => false,
        };
    let is_one = !is_kept_out && matches!(answer.status, Some(200..=299));
    is_one.then_some(is_script)
}

/// What to know the data of a script by: the name before the first value that the
/// one signed out lacks, or that of the script. Never the value, which can be a
/// token. The person's `own` answers have it too, or it is of that moment.
fn named_in(script: &Script, answer: &Row, own: [&Row; 2], nobody: &Row) -> String {
    static FIELDS: LazyLock<Regex> = LazyLock::new(|| {
        let field = r#"(["']?[A-Za-z_]\w*["']?\s*:)\s*(?:"[^"]*"|'[^']*'|[^\s,}\]"'/]+)"#;
        Regex::new(field).expect("a valid pattern")
    });
    let [has, lacks, before, after] =
        [answer, nobody, own[0], own[1]].map(|row| text(row.response.as_ref()).unwrap_or_default());
    let own = [before, after];
    let mut fields = FIELDS.captures_iter(&has);
    let field = fields.find(|it| {
        let all = &it[0];
        !lacks.contains(all) && own.iter().all(|own| own.contains(all))
    });
    let (Script::Calls(name) | Script::Sets(name)) = script;
    field.map_or(name.clone(), |it| it[1].to_string())
}

/// How a page of another site gets at the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum How {
    /// It asks for it, and the server has to allow its origin.
    Reads,
    /// It runs it, and nobody has to allow that.
    Runs,
    /// It opens the WebSocket, and the server has to refuse that itself.
    Opens,
}

fn is_open(answer: &TransactionRecord) -> bool {
    answer.status == Some(101) && closes(answer).is_none()
}

/// How a server hung up behind its 101, by the note of the row.
pub(crate) fn closes(answer: &TransactionRecord) -> Option<String> {
    let mut notes = answer.notes.iter();
    let why = notes.find_map(|it| it.strip_prefix(HUNG_UP))?;
    let code = why.trim_start_matches(": ").split([' ', '.']).next();
    let code = code.filter(|it| !it.is_empty());
    let with = code.map_or(String::new(), |code| format!(" with {code}"));
    Some(format!("closes at once{with}"))
}

/// What a server did with a request that got no data, behind "it".
fn answers(answer: &TransactionRecord) -> String {
    closes(answer).unwrap_or_else(|| format!("answers {}", status(answer)))
}

/// What a page of this origin gets by an answer, in words behind "can read this
/// answer with the person's cookies: " or the same of a WebSocket.
fn gets(how: How, answer: &TransactionRecord, origin: &Origin) -> Option<String> {
    match how {
        How::Reads => allows(answer, &origin.value)
            .then(|| format!("it allows {} with credentials", origin.value)),
        How::Runs => Script::in_answer(answer, origin.is_same_site).map(|it| it.says()),
        How::Opens => is_open(answer).then(|| format!("it opens for {}", origin.value)),
    }
}

// ── The cookies ──

/// What a browser does with a cookie when a page of another site asks.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Goes {
    Along,
    /// Not along, and why, behind the name of the cookie.
    Held(&'static str),
    /// Nothing in HTTP says how it was set.
    Unknown,
}

#[derive(Clone, Debug)]
pub(super) struct Cookie {
    pub name: String,
    pub signs_in: bool,
    pub goes: Goes,
}

/// Why a cookie is held back that a form takes along all the same.
pub(super) const NO_SAME_SITE: &str = "has no SameSite, which Chrome takes as Lax";
pub(super) const PARTITIONED: &str = "is Partitioned";

impl Cookie {
    /// Why a browser holds it back.
    fn stays(&self) -> Option<String> {
        match self.goes {
            Goes::Held(why) => Some(format!("the cookie {} {why}", self.name)),
            _ => None,
        }
    }

    /// What is left to say of it, where it does not simply go along.
    pub(super) fn says(&self) -> Option<String> {
        let name = &self.name;
        match self.goes {
            Goes::Along => None,
            Goes::Held(why) => Some(format!(
                " The cookie {name} {why}, so a browser does not send it from another site."
            )),
            Goes::Unknown => Some(format!(
                " HTTP has no Set-Cookie of {name}, so whether a browser sends it from another site is not known."
            )),
        }
    }
}

fn goes(set_cookie: &str) -> Goes {
    let attributes = set_cookie.split(';').skip(1).map(|it| {
        let (name, value) = it.split_once('=').unwrap_or((it, ""));
        (
            name.trim().to_ascii_lowercase(),
            value.trim().to_ascii_lowercase(),
        )
    });
    // The last one counts.
    let attributes: BTreeMap<_, _> = attributes.collect();
    match attributes.get("samesite").map(String::as_str) {
        Some("lax") => Goes::Held("is SameSite=Lax"),
        Some("strict") => Goes::Held("is SameSite=Strict"),
        Some("none") if attributes.contains_key("partitioned") => Goes::Held(PARTITIONED),
        Some("none") => Goes::Along,
        _ => Goes::Held(NO_SAME_SITE),
    }
}

fn without_port(host: &str) -> &str {
    let port = |it: &(&str, &str)| it.1.bytes().all(|it| it.is_ascii_digit());
    host.rsplit_once(':').filter(port).map_or(host, |it| it.0)
}

/// The cookies of a request, each as HTTP says that it was set: with the value
/// that it has, or else last.
pub(super) async fn cookies(session: &SessionContext, request: &EditableRequest) -> Vec<Cookie> {
    let headers = request.headers.iter();
    let sent = headers.filter(|it| it.name.trim().eq_ignore_ascii_case("cookie"));
    let pairs = sent
        .flat_map(|it| it.value.split(';'))
        .filter_map(|it| it.split_once('='));
    let pairs: Vec<(String, String)> = pairs
        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        .collect();
    let host = without_port(&request.host).to_ascii_lowercase();
    let read = |record: &TransactionRecord| {
        let from = without_port(&record.host).to_ascii_lowercase();
        let answer = record
            .original_response
            .as_ref()
            .or(record.response.as_ref())?;
        let headers = answer.headers.iter();
        let set = headers.filter(|it| it.name.eq_ignore_ascii_case("set-cookie"));
        let ours = set.filter_map(|it| {
            let (name, value) = it.value.split(';').next()?.split_once('=')?;
            let at = pairs.iter().position(|(ours, _)| ours == name.trim())?;
            let domain = it.value.split(';').skip(1).find_map(|it| {
                let (name, value) = it.split_once('=')?;
                let is_it = name.trim().eq_ignore_ascii_case("domain");
                is_it.then(|| value.trim().trim_start_matches('.').to_ascii_lowercase())
            });
            let is_ours = match domain.filter(|it| !it.is_empty()) {
                Some(domain) => host == domain || host.ends_with(&format!(".{domain}")),
                None => host == from,
            };
            // One without a value takes the cookie away.
            let is_set = is_ours && !value.trim().is_empty();
            is_set.then(|| (at, value.trim() == pairs[at].1, goes(&it.value)))
        });
        Some(ours.collect::<Vec<_>>()).filter(|it| !it.is_empty())
    };
    let ids: Vec<_> = session
        .store
        .ids()
        .await
        .into_iter()
        .rev()
        .map(Some)
        .collect();
    let set = session.store.read_without_bodies(&ids, read).await;
    let set: Vec<_> = set.into_iter().flatten().flatten().collect();
    let known = who(&request.headers);
    let is_known = |name: &str| {
        known
            .iter()
            .any(|it| it.0.strip_prefix("cookie ") == Some(name))
    };
    let any_known = pairs.iter().any(|(name, _)| is_known(name));
    let cookie = |(at, (name, value)): (usize, &(String, String))| {
        let mut its = set.iter().filter(|it| it.0 == at);
        let first = its.clone().next();
        let alone = [HeaderRecord {
            name: "cookie".to_string(),
            value: format!("{name}={value}"),
        }];
        Cookie {
            name: name.clone(),
            signs_in: if any_known {
                is_known(name)
            } else {
                may_sign_in(&alone)
            },
            goes: its
                .find(|it| it.1)
                .or(first)
                .map_or(Goes::Unknown, |it| it.2.clone()),
        }
    };
    pairs.iter().enumerate().map(cookie).collect()
}

// ── What a page of another site sends ──

/// What a browser puts on such a request by itself, or lets any page say.
pub(super) const OF_A_BROWSER: [&str; 13] = [
    "host",
    "connection",
    "accept",
    "accept-language",
    "accept-encoding",
    "user-agent",
    "cookie",
    "cache-control",
    "pragma",
    "priority",
    "dnt",
    "sec-gpc",
    "save-data",
];

/// What a request of the site's own page has besides, or one of any page in
/// another way. All else is the app's own.
pub(super) const OF_ITS_KIND: [&str; 7] = [
    "origin",
    "referer",
    "range",
    "content-type",
    "content-length",
    "upgrade-insecure-requests",
    "alt-used",
];

/// Whether a parameter has what a page of another site does not know. What a
/// page calls its function is its own word.
pub(crate) fn is_secret(name: &str, value: &str) -> bool {
    let is_callback = name.to_ascii_lowercase().contains("callback") || name == "jsonp";
    if is_callback {
        return false;
    }
    is_against_forgery(name)
        || has_key_in_url(&format!("/?{name}={value}"))
        || is_random(value) && Uuid::parse_str(value).is_err()
}

/// Takes the cookies out of a request of such a page that no browser sends with
/// it, by what HTTP says of them now, and names the first.
pub(crate) async fn without_held(
    session: &SessionContext,
    request: &mut EditableRequest,
) -> Option<String> {
    if asked_from(request).1.is_same_site {
        return None;
    }
    let [held, _] = may_stay(&cookies(session, request).await);
    let is_held = |name: &str| held.iter().any(|it| it.name == name);
    keep_cookies(request, |name| !is_held(name));
    held.first().and_then(Cookie::stays)
}

/// Leaves the cookies in a request that `has` lets through.
fn keep_cookies(request: &mut EditableRequest, has: impl Fn(&str) -> bool) {
    let is_cookie = |it: &HeaderRecord| it.name.trim().eq_ignore_ascii_case("cookie");
    for header in request.headers.iter_mut().filter(|it| is_cookie(it)) {
        let pairs = header.value.split(';').map(str::trim);
        let pairs = pairs.filter(|it| has(it.split('=').next().unwrap_or_default().trim()));
        header.value = pairs.collect::<Vec<_>>().join("; ");
    }
    let is_left = |it: &HeaderRecord| !is_cookie(it) || !it.value.is_empty();
    request.headers.retain(is_left);
}

/// How a request asks that such a page sent, and from where, as `sent_from`
/// wrote it.
fn asked_from(request: &EditableRequest) -> (How, Origin) {
    let header = |name: &str| {
        let mut headers = request.headers.iter();
        let it = headers.find(|it| it.name.trim().eq_ignore_ascii_case(name));
        it.map(|it| it.value.trim_end_matches('/').to_string())
    };
    let (how, value) = match (is_websocket_upgrade_editable(request), header("origin")) {
        (true, value) => (How::Opens, value),
        (_, Some(value)) => (How::Reads, Some(value)),
        (_, None) => (How::Runs, header("referer")),
    };
    let value = value.unwrap_or_else(|| "null".to_string());
    let host = without_port(&request.host);
    let is_same_site = origin_is_same_site(&value, &request.scheme, host);
    let origin = Origin {
        whose: Whose::Anybody,
        value,
        is_same_site,
    };
    (how, origin)
}

/// The request as a page of another site makes a browser send it, with the
/// cookies that `has` lets through, and what it has to do without.
pub(super) fn sent_from(
    asks: &EditableRequest,
    how: How,
    origin: &Origin,
    has: impl Fn(&str) -> bool,
) -> (EditableRequest, Vec<String>) {
    let mut request = asks.clone();
    let mut without = Vec::new();
    let named = |header: &HeaderRecord| header.name.trim().to_ascii_lowercase();
    let is_socket = how == How::Opens;
    let is_told = asks.scheme == "https"
        || asks
            .headers
            .iter()
            .any(|it| named(it).starts_with("sec-fetch-"));
    request.headers.retain(|header| {
        let name = named(header);
        // A page that has no header for it can put a token there.
        let is_token = name == "sec-websocket-protocol"
            && header.value.split(',').any(|it| is_secret("", it.trim()));
        without.extend(is_token.then(|| header.name.trim().to_string()));
        let is_of_a_socket = name == "upgrade" || name.starts_with("sec-websocket-") && !is_token;
        let is_browsers = OF_A_BROWSER.contains(&&*name)
            || name.starts_with("sec-ch-")
            || is_socket && is_of_a_socket;
        let is_known = is_browsers || OF_ITS_KIND.contains(&&*name) || name.starts_with("sec-");
        without.extend((!is_known).then(|| header.name.trim().to_string()));
        is_browsers
    });
    keep_cookies(&mut request, has);
    let mut add = |name: &str, value: String| {
        let name = name.to_string();
        request.headers.push(HeaderRecord { name, value });
    };
    if how != How::Runs {
        add("Origin", origin.value.clone());
    }
    if origin.value != "null" && !is_socket {
        add("Referer", format!("{}/", origin.value));
    }
    if is_told {
        let site = if origin.is_same_site {
            "same-site"
        } else {
            "cross-site"
        };
        add("Sec-Fetch-Site", site.to_string());
        let (mode, dest) = match how {
            How::Reads => ("cors", "empty"),
            How::Runs => ("no-cors", "script"),
            How::Opens => ("websocket", "websocket"),
        };
        add("Sec-Fetch-Mode", mode.to_string());
        add("Sec-Fetch-Dest", dest.to_string());
    }
    if let Some((path, query)) = asks.path.split_once('?') {
        let pairs = query.split('&').filter(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let secret = is_secret(name, value);
            without.extend(secret.then(|| name.to_string()));
            !secret
        });
        let query = pairs.collect::<Vec<_>>().join("&");
        let mark = if query.is_empty() { "" } else { "?" };
        request.path = format!("{path}{mark}{query}");
    }
    (request, without)
}

// ── The plan ──

// A misspelled `preview` would send all of it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TryOtherSite {
    pub session_id: Uuid,
    /// The request of History, by its id or its number.
    pub request: String,
    /// Of a write: asks the server by OPTIONS alone, and does not send it.
    #[serde(default)]
    pub ask_only: bool,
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
    origins: Vec<Origin>,
    cookies: Vec<Cookie>,
    /// Whether the captured answer is a script that any page can run.
    is_script: bool,
    /// Whether it is the handshake of a WebSocket.
    pub is_socket: bool,
    /// Of a POST, PUT, PATCH or DELETE.
    pub write: Option<Arc<Write>>,
}

/// Why a request is of no use to a page of another site: a browser sends
/// nothing with it that signs in.
pub(super) fn has_no_cookie(headers: &[HeaderRecord]) -> Option<String> {
    let is_cookie = |it: &&HeaderRecord| it.name.trim().eq_ignore_ascii_case("cookie");
    let (cookies, others): (Vec<_>, Vec<_>) = headers.iter().partition(is_cookie);
    if may_sign_in(&cookies.into_iter().cloned().collect::<Vec<_>>()) {
        return None;
    }
    let by = others.into_iter().find(|it| signs_in(&it.name, &it.value));
    let Some(by) = by else {
        return Some("This request has no cookie that signs in.".to_string());
    };
    let name = by.name.trim();
    Some(match scheme_of(&by.value).0 {
        // A browser keeps those and sends them by itself.
        Some(scheme)
            if ["basic", "digest", "ntlm", "negotiate"]
                .contains(&&*scheme.to_ascii_lowercase()) =>
        {
            format!("This request signs in by {scheme}, which this check does not try.")
        }
        _ => format!(
            "This request signs in by its {name} header, which a browser does not send by itself."
        ),
    })
}

impl TryOtherSite {
    /// The error is a sentence for whoever asked.
    pub(crate) async fn plan(
        &self,
        session: &SessionContext,
        state: &AppState,
    ) -> Result<Plan, String> {
        let (captured, place, sign_in, mut request) =
            to_send_again(session, state, &self.request, false).await?;
        let is_socket = is_open(&captured);
        let is_write = is_write(&captured.method);
        if !(is_write || captured.method == "GET")
            || !(is_socket || matches!(captured.status, Some(200..=299)))
        {
            return Err(
                "This is for a GET, POST, PUT, PATCH, DELETE or a WebSocket that got its answer."
                    .to_string(),
            );
        }
        if self.ask_only && !is_write {
            return Err("A browser asks nothing before a GET.".to_string());
        }
        if let Some(why) = has_no_cookie(&request.request.headers) {
            return Err(why);
        }
        let to = Url::parse(&place).map_err(|_| "This request has no host.".to_string())?;
        // The page of the site can be on another host than its API. What Sniper
        // sent can have any origin.
        let own = captured.request.header_value("origin");
        let own = own.filter(|_| !captured.is_sent_by_sniper());
        let own = own.and_then(|it| Url::parse(it).ok());
        let own = own.filter(|it| matches!(it.scheme(), "http" | "https"));
        let mut origins = origins(own.as_ref().unwrap_or(&to), &to);
        let cookies = cookies(session, &request.request).await;
        let (number, is_script) = (
            captured.sequence,
            !is_write && Script::in_answer(&captured, false).is_some(),
        );
        let write = match is_write {
            true => {
                // It goes out once, so no origin is for one that a browser holds back.
                let mut signs_in = cookies.iter().filter(|it| it.signs_in);
                let goes = signs_in.clone().any(|it| !matches!(it.goes, Goes::Held(_)));
                origins.retain(|it| goes || it.is_same_site);
                if origins.is_empty() {
                    let why = signs_in.next().and_then(Cookie::says);
                    return Err(why.unwrap_or_default().trim().to_string());
                }
                let request = &mut request.request;
                Some(Arc::new(Write::of(captured, request, self.ask_only)))
            }
            false => None,
        };
        Ok(Plan {
            origins,
            cookies,
            is_socket,
            is_script,
            number,
            place,
            request,
            sign_in,
            write,
        })
    }
}

impl Plan {
    /// The request that is tried, whose sign-in it gets, and without what it goes: the
    /// values can be newer by the time it goes out.
    pub(crate) fn reads(&self) -> Value {
        let id = self.request.source_transaction_id;
        serde_json::json!((id, &self.sign_in, self.goes()))
    }

    /// Without which cookies a write goes, in a sentence for who is asked before: one
    /// can be what names the thing.
    pub(crate) fn goes(&self) -> Option<String> {
        let goes_out = self.write.as_ref().is_some_and(|it| it.sends() > 0);
        let is_held = self.origins.iter().any(|it| !it.is_same_site);
        let [held, _] = may_stay(&self.cookies);
        let goes_without = goes_out && is_held && !held.is_empty();
        goes_without.then(|| format!("From another site it goes without {}.", named(&held)))
    }

    /// The most requests that go out: it as it is first and last, and once more
    /// where the answer changes by itself, once signed out, one for each origin
    /// and two as a script, and those without the cookies that may stay.
    pub(crate) fn sends(&self) -> usize {
        if let Some(write) = &self.write {
            return self.origins.len() + write.sends();
        }
        let [held, unsure] = may_stay(&self.cookies).map(|it| usize::from(!it.is_empty()));
        self.origins.len() + 2 * usize::from(self.is_script) + 4 + held + unsure
    }

    /// Of a write, how often the server is asked before by OPTIONS at most.
    pub(crate) fn asks(&self) -> Option<usize> {
        self.write.as_ref().map(|_| self.origins.len())
    }
}

/// The cookies that a browser holds back, one that signs in first, and those of
/// which HTTP says nothing. A name that signs in says enough: without that one
/// nobody gets the data.
fn may_stay(cookies: &[Cookie]) -> [Vec<Cookie>; 2] {
    let all = |stays: fn(&Cookie) -> bool| cookies.iter().filter(move |it| stays(it)).cloned();
    let mut held: Vec<_> = all(|it| matches!(it.goes, Goes::Held(_))).collect();
    held.sort_by_key(|it| !it.signs_in);
    let unsure = all(|it| it.goes == Goes::Unknown && !it.signs_in);
    [held, unsure.collect()]
}

fn named<'a>(cookies: impl IntoIterator<Item = &'a Cookie>) -> String {
    let names = cookies.into_iter();
    let names = names.map(|it| format!("the cookie {}", it.name));
    names.collect::<Vec<_>>().join(", ")
}

// ── The run ──

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Came {
    Found,
    NotFound,
    /// Nothing can be said. In doubt it is this one.
    Unclear,
}

/// What one check came to.
#[derive(Debug, Serialize)]
pub(super) struct Outcome {
    pub came: Came,
    /// The result in the words that everybody reads.
    pub says: String,
    /// The requests that went out.
    pub sent: usize,
    /// The row of History that shows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shown_by: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finding: Option<Uuid>,
}

/// What it says, and the row that shows it.
pub(super) struct Said {
    pub came: Came,
    pub says: String,
    pub shown_by: Option<Uuid>,
    pub found: Option<Found>,
}

impl Said {
    pub fn new(came: Came, says: impl Into<String>) -> Self {
        Self {
            came,
            says: says.into(),
            shown_by: None,
            found: None,
        }
    }

    /// What a run came to, also one that ended early. The error is for one that
    /// sent nothing.
    pub fn of(looked: Result<Self, Ended>, sent: usize) -> Result<Self, String> {
        looked.or_else(|why| match sent {
            0 => Err(with_why("Not sent", &why)),
            _ => {
                let why = ended_early("", &why, sent);
                Ok(Self::new(Came::Unclear, format!("{why}.")))
            }
        })
    }

    pub fn by(mut self, row: &TransactionRecord) -> Self {
        self.shown_by = Some(row.id);
        self
    }
}

pub(super) struct Found {
    pub finding: ScannerFinding,
    pub row: Row,
    /// The request where it must not show. A write has none, and no Retest.
    pub control: Option<Uuid>,
    pub shows: Vec<Shows>,
}

pub(crate) type Row = Arc<TransactionRecord>;

/// Why a check ends before it can say anything.
pub(super) type Ended = String;

struct Run {
    sender: Sender,
    plan: Plan,
    sent: usize,
    /// The request as it is, which a Retest sends too.
    own: Option<Uuid>,
}

/// Whether two answers are one, also where they are too short to say whose.
fn is_alike(one: &Row, other: &Row) -> bool {
    one.status == other.status && text(one.response.as_ref()) == text(other.response.as_ref())
}

/// Whether a server turned somebody away, and did not only fail.
fn is_turned_away(row: &Row) -> bool {
    match row.status {
        Some(101) => !is_open(row),
        status => status.is_some_and(|it| (300..500).contains(&it) && it != 429),
    }
}

/// Cuts the row of a WebSocket to its first message, and gives the whole ones behind it.
fn cut_to_first(row: &mut Row) -> Vec<String> {
    let said = row.response.as_ref().map(|it| it.text_or_bytes());
    let said = said.unwrap_or_default().into_owned();
    let mut all: Vec<_> = said.split(NEXT_MESSAGE).map(str::to_string).collect();
    if all.len() > 1 && is_cut(row) {
        all.pop();
    }
    let later = all.split_off(1);
    if said.len() > all[0].len() {
        if let Some(response) = &mut Arc::make_mut(row).response {
            let first = MessageRecord::from_headers_and_body(
                &HeaderMap::new(),
                all[0].as_bytes(),
                all[0].len(),
            );
            let headers = std::mem::take(&mut response.headers);
            *response = MessageRecord { headers, ..first };
        }
    }
    later
}

/// `judge`, for bodies that take a while to read, and for WebSockets: whether it
/// opens and stays open, and the first message where the server sends one. Behind that a
/// server can still refuse, so in doubt a later one leaves it unclear.
async fn judged(own: [&Row; 2], other: &Row, nobody: bool) -> (Verdict, Option<String>) {
    let ([mut first, mut again], mut other) = (own.map(Arc::clone), Arc::clone(other));
    if first.status != Some(101) {
        return judged_by_first(first, again, other, nobody).await;
    }
    let later = [&mut first, &mut again, &mut other].map(cut_to_first);
    let row = TransactionRecord {
        status: Some(200),
        response: None,
        ..(*first).clone()
    };
    let judged = judged_by_first(first, again, other, nobody).await;
    if judged.0 != Verdict::Same {
        return judged;
    }
    let look = move || {
        let [own, same, its] = later;
        let said = |text: &String| {
            let text = text.as_bytes();
            let said = MessageRecord::from_headers_and_body(&HeaderMap::new(), text, text.len());
            let mut row = row.clone();
            row.response = Some(said);
            row
        };
        // To the letter, or but for what is another one for the person each time.
        let is_like = |((own, same), its): ((&String, &String), &String)| {
            let is_the_same = || judge(&said(own), &said(same), &said(its), nobody).0;
            own == its || same == its || own != same && is_the_same() == Verdict::Same
        };
        let are_all = its.len() >= own.len().min(same.len());
        are_all && own.iter().zip(&same).zip(&its).all(is_like)
    };
    let is_alike = tokio::task::spawn_blocking(look).await.unwrap_or(false);
    match is_alike {
        true => judged,
        false => (
            Verdict::Unclear,
            Some("its later messages are not the person's".to_string()),
        ),
    }
}

async fn judged_by_first(
    mut first: Row,
    mut again: Row,
    mut other: Row,
    nobody: bool,
) -> (Verdict, Option<String>) {
    if first.status == Some(101) {
        let verdict = match (is_open(&first), is_open(&other)) {
            (true, true) => None,
            (true, false) if is_turned_away(&other) => Some(Verdict::Refused),
            (false, false) if other.status == first.status => Some(Verdict::Same),
            _ => Some(Verdict::Unclear),
        };
        if let Some(verdict) = verdict {
            return (verdict, None);
        }
        let speaks = |row: &Row| row.response.as_ref().is_some_and(|it| it.body_size > 0);
        match ([&first, &again].map(speaks), speaks(&other)) {
            ([false, false], false) => return (Verdict::Same, None),
            // Who gets it to the letter is let in as the person is, though Sniper has only
            // the beginning of it, or it says nothing.
            ([true, true], true) if is_alike(&first, &other) => return (Verdict::Same, None),
            ([true, true], true) => {}
            (_, speaks) => {
                let what = if speaks { "something" } else { "nothing" };
                return (Verdict::Unclear, Some(format!("it says {what} at once")));
            }
        }
        for row in [&mut first, &mut again, &mut other] {
            Arc::make_mut(row).status = Some(200);
        }
    }
    let judged = tokio::task::spawn_blocking(move || judge(&first, &again, &other, nobody));
    judged.await.unwrap_or((Verdict::Unclear, None))
}

/// Whether an answer says little more than that somebody is signed in: all that
/// the one signed out has in another way is `false` for `true`, or that way round.
async fn only_says_who_is_in(own: [&Row; 2], nobody: &Row) -> bool {
    let ([first, again], nobody) = (own.map(Arc::clone), Arc::clone(nobody));
    let look = move || {
        let to_first = |row: &Row| compare((&**row).into(), (&*first).into());
        let (by_itself, this) = (to_first(&again), to_first(&nobody));
        let by_itself: Vec<_> = in_body(&by_itself)
            .filter_map(|it| it.range.as_ref())
            .collect();
        let moves = |it: &Change| {
            let range = it.range.as_ref();
            range.is_some_and(|range| by_itself.iter().any(|own| holds(own, range)))
        };
        let is_flag = |it: &Change| {
            let both = (it.old.as_deref(), it.new.as_deref());
            matches!(
                both,
                (Some("true"), Some("false")) | (Some("false"), Some("true"))
            )
        };
        let left: Vec<_> = in_body(&this).filter(|it| !moves(it)).collect();
        let is_all = this.stopped.is_none() && nobody.status == first.status;
        is_all && !left.is_empty() && left.into_iter().all(is_flag)
    };
    tokio::task::spawn_blocking(look).await.unwrap_or(false)
}

/// Whether the answer signed out is not the data, by the person's `own` two.
async fn is_kept_from(nobody: &Row, own: [&Row; 2]) -> (bool, Verdict, Option<String>) {
    let (verdict, why) = judged(own, nobody, true).await;
    let is_kept = is_kept(&AccessAnswer {
        verdict: Some(verdict),
        status: nobody.status,
        ..AccessAnswer::default()
    });
    (is_kept, verdict, why)
}

/// Why nothing can be said by the answer that a request gets as it is.
pub(super) fn no_measure(row: &Row) -> Option<String> {
    let sent = Sent {
        answer: AccessAnswer::default(),
        record: Some((**row).clone()),
    };
    let cut = || is_cut(row).then(|| CUT_OFF.to_string());
    sent.no_measure().or_else(cut)
}

/// The same of a WebSocket, whose handshake has to open.
fn no_measure_of(row: &Row, is_socket: bool) -> Option<String> {
    match is_socket {
        true if is_open(row) => None,
        true => Some(match closes(row) {
            Some(closes) => format!("The WebSocket {closes} now"),
            None => format!("The handshake gets {} now", status(row)),
        }),
        false => no_measure(row),
    }
}

/// What a Retest reads in the answers to the request of a finding, as the check
/// does: by the person's `own` before and after them, and by the one signed out,
/// which was another one when it was found. Each answer that shows the bug still
/// is marked. True when the session has ended, and an error is why nothing can
/// be said.
pub(crate) async fn read_again(
    asks: &EditableRequest,
    own: [&Row; 2],
    [was, nobody]: [&Row; 2],
    answers: &mut [(Row, bool)],
) -> Result<bool, String> {
    let nothing = |why: String| format!("{why}, which says nothing of the finding.");
    answers.iter_mut().for_each(|(_, shows)| *shows = false);
    let (how, origin) = asked_from(asks);
    // As nobody was before, too: everybody gets 404 where the page is gone.
    let is_as_nobody = |it: &Row| {
        let mut all = [was, nobody, it].into_iter();
        all.all(|row| is_turned_away(row) && row.status == it.status)
    };
    let is_ended = |it: &Row| looks_signed_out(it) || is_as_nobody(it);
    if own.into_iter().any(is_ended) {
        return Ok(true);
    }
    let is_socket = how == How::Opens;
    if let Some(why) = own.iter().find_map(|it| no_measure_of(it, is_socket)) {
        return Err(nothing(why));
    }
    // Short answers to the letter, where `judge` has too little to tell.
    let is_same = !is_socket && own.into_iter().all(|it| is_alike(it, nobody));
    let (is_kept, verdict) = match is_same {
        true => (false, Verdict::Same),
        false => {
            let (is_kept, verdict, _) = is_kept_from(nobody, own).await;
            (is_kept, verdict)
        }
    };
    if !is_kept && verdict != Verdict::Same {
        let status = status(nobody);
        return Err(nothing(format!("Signed out the answer is {status}")));
    }
    if !is_kept {
        // The session has ended only where the answer says so. A cart can be empty
        // for somebody who is signed in.
        let says_so = |it: &Row| text(it.response.as_ref()).is_some_and(|body| denies(&body));
        let is_ended = own.into_iter().all(says_so);
        let why = "The answer is the same signed out".to_string();
        return is_ended.then_some(true).ok_or_else(|| nothing(why));
    }
    let mut is_another = false;
    for (row, shows) in answers.iter_mut() {
        if gets(how, row, &origin).is_none() {
            continue;
        }
        match judged(own, row, false).await.0 {
            Verdict::Same => *shows = true,
            Verdict::Refused => {}
            _ => is_another |= judged([nobody, nobody], row, false).await.0 != Verdict::Same,
        }
    }
    if is_another && !answers.iter().any(|it| it.1) {
        return Err(nothing("The answer is another one now".to_string()));
    }
    Ok(false)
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
        let mut record = record;
        // A server can hang up on an origin that it does not know.
        if let (None, true, Some(id)) = (&record, self.plan.is_socket, answer.request) {
            record = self.sender.session.store.get(id).await;
        }
        let Some(record) = record else {
            return Err(answer.why.unwrap_or_default());
        };
        if let Some(status @ (429 | 503)) = record.status {
            return Err(format!("the server answers {status}"));
        }
        let origin = |headers: &[HeaderRecord]| {
            let mut all = headers.iter();
            let origin = all.find(|it| it.name.eq_ignore_ascii_case("origin"));
            origin.map(|it| it.value.clone())
        };
        let (went, asked) = (&record.request.headers, &asks.request.headers);
        let is_as_sent = record.path == asks.request.path
            && credentials(went) == credentials(asked)
            && origin(went) == origin(asked)
            && record.request.body_size == asks.request.body_bytes().len();
        if !is_as_sent {
            return Err(RULE.to_string());
        }
        Ok(Arc::new(record))
    }

    /// The request as it is, whose answer has to be the person's own.
    async fn send_as_it_is(&mut self) -> Result<Result<Row, Said>, Ended> {
        let row = self.send(self.plan.request.request.clone()).await?;
        Ok(match no_measure_of(&row, self.plan.is_socket) {
            Some(why) => {
                let (Sender { state, session, .. }, place) = (&self.sender, &self.plan.place);
                let who = self.plan.sign_in.as_ref();
                let who = who.and_then(|name| state.sign_ins.id(name, place));
                let why = with_newer(state, session, who, place, why).await;
                Err(Said::new(Came::Unclear, format!("{why}.")).by(&row))
            }
            None => Ok(row),
        })
    }

    /// Whether an answer is the person's own. What changes in theirs by itself is
    /// told by one more of them, a second later: many clocks show no less.
    async fn is_own(&mut self, own: &mut [Row; 2], row: &Row) -> Result<bool, Ended> {
        let is_same = is_alike(&own[0], row)
            || judged([&own[0], &own[1]], row, false).await.0 == Verdict::Same;
        let is_told = !Arc::ptr_eq(&own[0], &own[1]);
        if is_same || is_told || row.status != own[0].status {
            return Ok(is_same);
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        if let Ok(again) = self.send_as_it_is().await? {
            own[1] = again;
        }
        Ok(judged([&own[0], &own[1]], row, false).await.0 == Verdict::Same)
    }

    async fn send_from(
        &mut self,
        how: How,
        origin: &Origin,
        has: impl Fn(&str) -> bool,
    ) -> Result<(Row, Vec<String>), Ended> {
        let (request, without) = sent_from(&self.plan.request.request, how, origin, has);
        Ok((self.send(request).await?, without))
    }

    async fn look(&mut self) -> Result<Said, Ended> {
        if let Some(write) = self.plan.write.clone() {
            return self.look_at_write(&write).await;
        }
        let is_socket = self.plan.is_socket;
        let same = match is_socket {
            true => "It opens signed out too: it is public, or it signs in by its address, its first message, or the cookie once it is open.",
            false => "The answer is the same signed out.",
        };
        let first = match self.send_as_it_is().await? {
            Ok(first) => first,
            Err(said) => return Ok(said),
        };
        let mut nobody = self.plan.request.request.clone();
        let (state, session) = (&self.sender.state, &self.sender.session);
        sign_ins::put_as(state, session, &mut nobody, None, &self.plan.place).await?;
        let nobody = self.send(nobody).await?;
        // Of a WebSocket that says little, and an origin can be refused still.
        if !is_socket && judged([&first, &first], &nobody, true).await.0 == Verdict::Same {
            return Ok(Said::new(Came::NotFound, same).by(&nobody));
        }
        let origins = self.plan.origins.clone();
        // The second is `null`, which has no Referer: a page can leave it out.
        let script = origins.iter().take(2 * usize::from(self.plan.is_script));
        let script = script.map(|origin| (How::Runs, origin));
        let asks = if is_socket { How::Opens } else { How::Reads };
        let tries = script.chain(origins.iter().map(|origin| (asks, origin)));
        let mut own = [Arc::clone(&first), Arc::clone(&first)];
        let (mut found, mut other) = (None, None);
        for (how, origin) in tries {
            let (row, without) = self.send_from(how, origin, |_| true).await?;
            let Some(got) = gets(how, &row, origin) else {
                continue;
            };
            // It is a script for everybody, and may have nothing in it.
            let is_nobodys = how == How::Runs
                && judged([&nobody, &nobody], &row, false).await.0 == Verdict::Same;
            if is_nobodys {
                continue;
            }
            // A gateway allows whoever asks, and the app behind it may not.
            let is_own = self.is_own(&mut own, &row).await?;
            let allowed = (how, origin, row, without, got);
            if is_own {
                found = Some(allowed);
                break;
            }
            other.get_or_insert(allowed);
        }
        let is_own = found.is_some();
        let Some((how, mut origin, mut row, mut without, mut got)) = found.or(other) else {
            // An ended session and a server that is down allow nothing either.
            if let Err(said) = self.send_as_it_is().await? {
                return Ok(said);
            }
            let count = origins.len();
            let what = if is_socket { "opens it" } else { "is allowed" };
            let says = format!("None of {count} origins of another site {what}.");
            let stays = |it: &Cookie| it.signs_in && matches!(it.goes, Goes::Held(_));
            // It begins with something that tells nothing of what a page gets.
            let is_untried = !self.plan.is_script
                && runs(&first, false) == Some(true)
                && !self.plan.cookies.iter().any(stays);
            return Ok(match is_untried {
                true => {
                    let says = says
                        + " It is a script, which a page of any site can run, and \
                                       what such a page gets by that was not tried.";
                    Said::new(Came::Unclear, says).by(&first)
                }
                false => Said::new(Came::NotFound, says),
            });
        };
        let cookies = match origin.is_same_site || !is_own {
            // They all go along from there, or it got nothing by them.
            true => Vec::new(),
            false => self.plan.cookies.clone(),
        };
        let mut open = cookies
            .iter()
            .find(|it| it.signs_in && it.goes == Goes::Unknown);
        // The app can need one whose name says nothing, and its answer tells.
        let [held, unsure] = may_stay(&cookies);
        let names = |all: &[Cookie]| all.iter().map(|it| it.name.clone()).collect::<Vec<_>>();
        let unknown = Cookie {
            name: names(&unsure).join(", "),
            signs_in: false,
            goes: Goes::Unknown,
        };
        let mut enough = None;
        for (stays, needs) in [
            ([&held[..], &unsure].concat(), None),
            (held.clone(), Some(&unknown)),
        ] {
            let stays = names(&stays);
            let has = |name: &str| !stays.iter().any(|it| it == name);
            // Nobody is signed in by what is left, or it is the same once more.
            let is_nobody = !cookies.iter().any(|it| it.signs_in && has(&it.name));
            if stays.is_empty() || is_nobody || needs.is_some() && unsure.is_empty() {
                continue;
            }
            let (its, _) = self.send_from(how, origin, has).await?;
            let is_got = gets(how, &its, origin).is_some();
            if is_got && self.is_own(&mut own, &its).await? {
                enough = Some((its, needs));
                break;
            }
        }
        match (enough, held.first()) {
            (Some((its, needs)), _) => {
                row = its;
                open = open.or(needs);
            }
            (None, None) => open = open.or(Some(&unknown).filter(|_| !unsure.is_empty())),
            (None, Some(held)) => {
                let says = held.says().unwrap_or_default();
                let says = format!("{}.{says}", capital(&got));
                let said = Said::new(Came::NotFound, says).by(&row);
                let below = origins.iter().find(|it| it.is_same_site);
                // The ones before it were all refused where a page over http is
                // the first that is allowed.
                let Some(below) = below.filter(|_| origin.whose != Whose::Http) else {
                    return Ok(said);
                };
                (row, without) = self.send_from(how, below, |_| true).await?;
                let Some(its) = gets(how, &row, below) else {
                    return Ok(said);
                };
                (origin, got, open) = (below, its, Some(held));
            }
        }
        let last = match self.send_as_it_is().await? {
            Ok(last) => last,
            Err(said) => return Ok(said),
        };
        let own = [&first, &last];
        let (is_kept, verdict, why) = is_kept_from(&nobody, own).await;
        let gets = capital(&got);
        if !is_kept {
            let says = match (verdict, why) {
                (Verdict::Same, _) => same.to_string(),
                (_, Some(why)) => format!("{gets}. Signed out: {why}."),
                (_, None) => format!("{gets}. Signed out the answer is {}.", status(&nobody)),
            };
            let came = match verdict {
                Verdict::Same if !is_socket => Came::NotFound,
                _ => Came::Unclear,
            };
            return Ok(Said::new(came, says).by(&row));
        }
        let (verdict, why) = judged(own, &row, false).await;
        if verdict != Verdict::Same || !is_own {
            let answers = match row.status == first.status {
                true => "gives another answer".to_string(),
                false => format!("answers {}", status(&row)),
            };
            let mut says = match why {
                Some(why) if is_alike(&first, &row) => format!("{gets}. {why}."),
                Some(why) => format!("{gets}, and {answers} there: {why}."),
                None => format!("{gets}, and {answers} there."),
            };
            if !without.is_empty() {
                let without = without.join(", ");
                says += &format!(" It went without {without}, which a page of another site does not send by itself.");
            }
            return Ok(Said::new(Came::Unclear, says).by(&row));
        }
        let page = origin.whose.page();
        let (does, beside) = match is_socket {
            true => {
                let beside = match is_open(&nobody) {
                    true => ", and signed out its first message is another one".to_string(),
                    false => format!(", and signed out it {}", answers(&nobody)),
                };
                ("open this WebSocket", beside)
            }
            false => ("read this answer", String::new()),
        };
        let is_little = !is_socket && only_says_who_is_in(own, &nobody).await;
        let severity = match (origin.whose, open) {
            _ if is_little => Severity::Low,
            (Whose::Subdomain | Whose::Http, _) => Severity::Low,
            (_, Some(_)) => Severity::Medium,
            (_, None) => Severity::High,
        };
        let says = format!(
            "{page} can {does} with the person's cookies: {got}{beside}.{}{}",
            open.and_then(|it| it.says()).unwrap_or_default(),
            match is_little {
                true => " Signed out, only a true or false in it differs.",
                false => "",
            },
        );
        let (shows, evidence) = match how {
            How::Reads => {
                let header = |name: &str, value: &str| Shows::Header {
                    name: name.to_string(),
                    value: value.to_string(),
                };
                let shows = vec![
                    Shows::Status(row.status.unwrap_or_default()),
                    header("Access-Control-Allow-Origin", &origin.value),
                    header("Access-Control-Allow-Credentials", "true"),
                ];
                let evidence = format!("{ALLOWS}{}", origin.value);
                (shows, evidence)
            }
            How::Runs => {
                let script = Script::in_answer(&row, origin.is_same_site);
                let script = script.expect("the page gets it by the script");
                let name = named_in(&script, &row, own, &nobody);
                (vec![Shows::Text(name.clone())], name)
            }
            How::Opens => {
                let evidence = format!("Origin: {}", origin.value);
                (vec![Shows::Status(101)], evidence)
            }
        };
        self.own = Some(first.id);
        let title = format!("{page} can {does}");
        let mut said = Said::new(Came::Found, says.clone()).by(&row);
        said.found = Some(Found {
            finding: ScannerFinding {
                path: self.plan.request.request.path.clone(),
                ..finding(OTHER_SITE, title, severity, says, evidence, &row)
            },
            control: Some(nobody.id),
            shows,
            row,
        });
        Ok(said)
    }

    /// Lists a finding, and gives its id or that of the listed one.
    async fn write(&self, found: Found) -> Option<Uuid> {
        let (state, session) = (&self.sender.state, &self.sender.session);
        let Found {
            mut finding,
            row,
            control,
            shows,
        } = found;
        let nobody = session.store.get(control.unwrap_or_default()).await;
        finding.check = nobody.map(|nobody| FindingCheck {
            signed_id: self.own,
            ..FindingCheck::proved(state, &row, &nobody, shows)
        });
        let is_listed = session.scanner.listed_as(&finding).await.is_some();
        let id = list(session, finding).await?;
        // A retest can have said "Gone" of it since.
        let is_checked = is_listed && control.is_some();
        if let Some(listed) = session.scanner.get(id).await.filter(|_| is_checked) {
            let sign_in = listed.check.as_ref().and_then(|it| it.sign_in.clone());
            let again = recheck::Checked::found_again(row.id, control, sign_in);
            session.scanner.set_checked(&listed, again).await;
        }
        session.schedule_state_persist();
        Some(id)
    }

    async fn go(mut self) -> Result<Outcome, String> {
        let said = Said::of(self.look().await, self.sent)?;
        let severity = said.found.as_ref().map(|it| it.finding.severity.clone());
        let finding = match said.found {
            Some(found) => self.write(found).await,
            None => None,
        };
        Ok(Outcome {
            came: said.came,
            says: said.says,
            sent: self.sent,
            shown_by: said.shown_by,
            severity,
            finding,
        })
    }
}

/// Lists a finding, and gives its id. One that is listed gets what is known now,
/// and the newer requests: the session of the older ones ends.
pub(super) async fn list(session: &Arc<SessionContext>, finding: ScannerFinding) -> Option<Uuid> {
    let scanner = &session.scanner;
    let generation = scanner.clear_generation();
    let listed = match scanner.listed_as(&finding).await {
        Some(id) => scanner.get(id).await,
        None => None,
    };
    match listed {
        Some(it) => {
            let newer = scanner.replace_listed(finding, it.record_id, generation);
            newer.await
        }
        None => session.list_finding(finding, generation).await,
    }
}

/// What a check lists of its own, by the row that shows it.
pub(super) fn finding(
    category: &str,
    title: String,
    severity: Severity,
    detail: String,
    evidence: String,
    row: &TransactionRecord,
) -> ScannerFinding {
    ScannerFinding {
        id: Uuid::new_v4(),
        record_id: row.id,
        found_at: Utc::now(),
        rule_id: format!("{AGENT_RULE_PREFIX}{category}"),
        severity,
        category: category.to_string(),
        title,
        detail,
        evidence,
        scheme: row.scheme.clone(),
        host: row.host.clone(),
        path: row.path.clone(),
        location: None,
        check: None,
        steps: None,
        hidden: false,
        also_at: Vec::new(),
        digest: String::new(),
        edit: None,
    }
}

pub(super) fn capital(says: &str) -> String {
    let (first, rest) = says.split_at(says.len().min(1));
    first.to_ascii_uppercase() + rest
}

pub(super) fn status(record: &TransactionRecord) -> String {
    record
        .status
        .map_or("nothing".to_string(), |it| it.to_string())
}

/// Whether the passive scan says this of an origin that this check sent, by itself
/// or in a Retest, or Check change as another site: the check says it, and each run
/// has other ones. `told` is what the checks found.
pub(super) fn is_its_own(
    one: &ScannerFinding,
    record: &TransactionRecord,
    told: &[ScannerFinding],
) -> bool {
    if one.category != "cors" || !one.rule_id.is_empty() {
        return false;
    }
    let has = |note: &str| record.notes.iter().any(|it| it == note);
    let is_made_up = |it: &str| it == "null" || has_random_name(it);
    let origin = record.request.header_value("origin");
    let is_ours = has(OTHER_SITE_NOTE) || has(CHANGE_NOTE) && origin.is_some_and(is_made_up);
    let mut told = told.iter().filter(|it| it.category == OTHER_SITE);
    is_ours
        || told.any(|it| {
            let origin = it.evidence.strip_prefix(ALLOWS);
            origin.is_some_and(|origin| one.evidence == format!("ACAO: {origin}, ACAC: true"))
                && (&it.host, &it.path) == (&one.host, &one.path)
        })
}

/// Says what a check would send, or runs it and comes back with what it found.
pub async fn check(
    State(state): State<Arc<AppState>>,
    allowed: Allowed,
    headers: HeaderMap,
    Json(asked): Json<TryOtherSite>,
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
    asked: TryOtherSite,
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
    if let Some(asks) = plan.asks() {
        answer["asks"] = asks.into();
    }
    if asked.preview {
        answer["preview"] = true.into();
        answer["planned"] = plan.sends().into();
        if let Some(goes) = plan.goes() {
            answer["goes"] = goes.into();
        }
        return Ok(answer);
    }
    let changed = |why| (StatusCode::CONFLICT, why).into_response();
    is_as_allowed(allowed, || plan.reads()).map_err(changed)?;
    wait_for(
        state,
        session,
        headers,
        OTHER_SITE_NOTE,
        |sender| async move {
            let run = Run {
                sender,
                plan,
                sent: 0,
                own: None,
            };
            let outcome = serde_json::json!(run.go().await?);
            for (name, value) in outcome.as_object().into_iter().flatten() {
                answer[name] = value.clone();
            }
            Ok(answer)
        },
    )
    .await
}

#[cfg(test)]
#[path = "other_site_tests.rs"]
mod tests;
