//! Try ways around a refusal. A 401 or 403 is often the word of a proxy in
//! front, which reads a path letter by letter, and the app behind it reads it in
//! its own way. So the refused request goes out again with its path written in
//! the few ways that tell the two apart. A 200 proves nothing: many apps have
//! one for any path. What counts is an answer that a path that does not exist
//! does not get when it is written in the same way.

use std::{
    collections::HashSet,
    sync::{Arc, LazyLock},
};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use rand::Rng;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{
    credentials, ended_early, is_conditional, named,
    plan::only_reads,
    random_name, session_load_error,
    verdict::{graphql_error, in_body, is_time_spent, judge, visible, Verdict, SIGNED_OUT},
    wait_for, with_newer, with_why, AccessAnswer, Sender, Sent,
};
use crate::{
    agent::acts::{is_as_allowed, Allowed},
    at_once::AtOnceRequest,
    model::{EditableRequest, HeaderRecord, TrafficKind, TransactionRecord, AROUND_NOTE},
    recheck::{asks_password, is_cut},
    response_changes::{compare, text, Change, Stopped},
    scanner::percent_decode,
    scope::is_host_in_scope,
    session::SessionContext,
    sign_ins::{self, looks_signed_out, may_sign_in, place_of, Taken},
    state::AppState,
};

/// A way to write a request that a proxy and the app behind it can read as two.
#[derive(Clone, Copy, Debug)]
enum Way {
    /// Behind the path.
    End(&'static str),
    /// In place of the first slash.
    First(&'static str),
    /// In place of the last slash: often only what is below a first part of the
    /// path gets to the app.
    Last(&'static str),
    /// The first letter of the path by its number, behind this.
    FirstLetter(&'static str),
    LastLetter(&'static str),
    Capitals,
    /// `v1` where the path has a later one.
    OldVersion,
    /// The path in this header, and `/` in its place.
    Header(&'static str),
    /// As if this machine asked, by every header that says who did.
    FromHere,
}

const WAYS: [Way; 24] = [
    Way::End("/"),
    Way::End("/."),
    Way::End(";"),
    Way::End(";.json"),
    Way::End(".json"),
    Way::End("%20"),
    Way::End("%09"),
    Way::First("//"),
    Way::First("/./"),
    Way::First("/x/..;/"),
    Way::First("/x/%2e%2e/"),
    Way::Last("//"),
    Way::Last("/./"),
    Way::Last("/x/..;/"),
    Way::Last("/x/%2e%2e/"),
    Way::FirstLetter("%"),
    Way::FirstLetter("%25"),
    Way::LastLetter("%"),
    Way::LastLetter("%25"),
    Way::Capitals,
    Way::OldVersion,
    Way::Header("X-Original-URL"),
    Way::Header("X-Rewrite-URL"),
    Way::FromHere,
];

/// None of them names another host.
const CLIENT_ADDRESS: [&str; 12] = [
    "X-Forwarded-For",
    "X-Real-IP",
    "X-Client-IP",
    "X-Remote-IP",
    "X-Remote-Addr",
    "X-Originating-IP",
    "X-Cluster-Client-IP",
    "X-ProxyUser-IP",
    "X-Custom-IP-Authorization",
    "Client-IP",
    "True-Client-IP",
    "CF-Connecting-IP",
];

impl Way {
    /// The path without its query written in this way, if that is another one.
    fn path(self, path: &str) -> Option<String> {
        let stem = path.trim_end_matches('/');
        let last = stem.rfind('/');
        let letter = |from: usize, percent: &str| {
            let end = path[from..].find('/').map_or(path.len(), |at| from + at);
            let mut at = from;
            // A stray `%` can stand before a letter of several bytes.
            while path.as_bytes()[at..end].first() == Some(&b'%') {
                at = (at + 3).min(end);
            }
            let letter = *path.as_bytes()[at..end].first()?;
            let is_plain = letter.is_ascii_alphanumeric();
            let rest = || &path[at + 1..];
            is_plain.then(|| format!("{}{percent}{letter:02x}{}", &path[..at], rest()))
        };
        let written = match self {
            Self::End("/") if stem.len() < path.len() => stem.to_string(),
            Self::End(end) if stem.is_empty() => format!("/{end}"),
            Self::End(end) => format!("{stem}{end}"),
            Self::First(slash) => format!("{slash}{}", &path[1..]),
            Self::Last(slash) => format!("{}{slash}{}", &path[..last?], &path[last? + 1..]),
            Self::FirstLetter(percent) => letter(1, percent)?,
            Self::LastLetter(percent) => letter(last? + 1, percent)?,
            Self::Capitals => path.to_ascii_uppercase(),
            Self::OldVersion => {
                let is_later = |part: &&str| {
                    let number = part.strip_prefix(['v', 'V']);
                    number.is_some_and(|it| it.parse().is_ok_and(|it: u32| it > 1))
                };
                let part = path[..last?].split('/').find(is_later)?;
                let old = format!("/{}1/", &part[..1]);
                path.replacen(&format!("/{part}/"), &old, 1)
            }
            Self::Header(_) | Self::FromHere => return None,
        };
        (!written.is_empty() && written != path).then_some(written)
    }

    /// Writes a request in this way, and gives what a line says of it.
    fn put(self, sent: &mut AtOnceRequest) -> Option<String> {
        let request = &mut sent.request;
        let whole = request.path.clone();
        let (path, query) = whole.split_at(whole.find('?').unwrap_or(whole.len()));
        let mut set = |names: &[&str], value: &str| {
            let is_one = |name: &str| names.iter().any(|it| it.eq_ignore_ascii_case(name.trim()));
            request.headers.retain(|header| !is_one(&header.name));
            let headers = names.iter().map(|name| HeaderRecord {
                name: name.to_string(),
                value: value.to_string(),
            });
            request.headers.extend(headers);
        };
        match self {
            Self::Header(_) if path == "/" => None,
            Self::Header(name) => {
                set(&[name], &whole);
                request.path = format!("/{query}");
                Some(format!("{name}: {path}"))
            }
            Self::FromHere => {
                set(&CLIENT_ADDRESS, "127.0.0.1");
                Some("Client address 127.0.0.1".to_string())
            }
            _ => {
                let written = self.path(path)?;
                request.path = format!("{written}{query}");
                Some(written)
            }
        }
    }
}

// A misspelled `preview` would send all of it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TryAround {
    pub session_id: Uuid,
    /// The refused request of History, by its id or its number.
    pub request: String,
    /// Says what would go out, and sends nothing.
    #[serde(default)]
    pub preview: bool,
}

/// One way, and the same way to a path that does not exist.
struct Pair {
    way: String,
    /// Whether it asks for `/`, with the path in a header.
    is_header: bool,
    asks: AtOnceRequest,
    nowhere: AtOnceRequest,
}

/// The last part of the path without its ending, and what stands for it in one
/// that does not exist.
#[derive(Clone)]
struct Names {
    real: String,
    random: String,
}

/// What a check sends.
pub(crate) struct Plan {
    pub place: String,
    pub refused: AtOnceRequest,
    /// The refused row of History.
    number: u64,
    pub status: u16,
    /// The saved sign-in that it carries.
    sign_in: Option<String>,
    pairs: Vec<Pair>,
    names: Names,
}

impl TryAround {
    /// The error is a sentence for whoever asked.
    pub(crate) async fn plan(
        &self,
        session: &SessionContext,
        state: &AppState,
    ) -> Result<Plan, String> {
        let id = named(session, &self.request).await?;
        let captured = session.store.get(id).await;
        let captured = captured.ok_or("This session has no such request.")?;
        let is_read = matches!(captured.method.as_str(), "GET" | "HEAD")
            && matches!(captured.kind, TrafficKind::Http)
            && captured.path.starts_with('/');
        let status = captured.status.filter(|it| matches!(it, 401 | 403));
        let status = status.filter(|_| is_read);
        let status =
            status.ok_or("This is for a GET or HEAD that was answered with 401 or 403.")?;
        let (include, exclude) = session.runtime.scope_lists().await;
        if !is_host_in_scope(&captured.host, &include, &exclude) {
            return Err(format!("{} is outside Scope.", captured.host));
        }
        let place = place_of(&captured)?;
        let mut request = captured.editable_request();
        request.headers.retain(|header| !is_conditional(header));
        let taken = Taken::of(&session.store);
        let (sign_ins, reads) = (&state.sign_ins, only_reads(&captured));
        let sign_in = sign_ins.goes_on_as(&request, &place, reads, &taken).await;
        if let Some(name) = &sign_in {
            sign_ins::renew_as(state, name, &place, &mut request.headers).await?;
        }
        let refused = AtOnceRequest {
            request,
            target: None,
            source_transaction_id: Some(captured.id),
            // Over HTTP/2 a path does not go out as it is written.
            http_version: Some("HTTP/1.1".to_string()),
            unspaced: Vec::new(),
        };
        refused.check()?;
        let (nowhere, names) = Names::of(&refused);
        let mut seen = HashSet::from([refused.request.path.clone()]);
        let pair = |way: Way| {
            let (mut asks, mut nowhere) = (refused.clone(), nowhere.clone());
            let is_header = matches!(way, Way::Header(_));
            way.put(&mut nowhere)?;
            let way = way.put(&mut asks)?;
            seen.insert(way.clone()).then_some(Pair {
                way,
                is_header,
                asks,
                nowhere,
            })
        };
        let pairs = WAYS.into_iter().filter_map(pair).collect();
        Ok(Plan {
            place,
            refused,
            number: captured.sequence,
            status,
            sign_in,
            pairs,
            names,
        })
    }
}

impl Names {
    /// The same request to a path that does not exist: its last part is a random
    /// one of the same kind, so that all else that reads it is the same.
    fn of(refused: &AtOnceRequest) -> (AtOnceRequest, Self) {
        let mut nowhere = refused.clone();
        let whole = &refused.request.path;
        let path = whole.split('?').next().unwrap_or_default();
        let end = path.trim_end_matches('/').len();
        let from = path[..end].rfind('/').map_or(1, |at| at + 1);
        let last = path.get(from..end).unwrap_or_default();
        let real = match last.rsplit_once('.') {
            Some((name, ending)) if !name.is_empty() && !ending.is_empty() => name,
            _ => last,
        };
        let is_number = !real.is_empty() && real.bytes().all(|it| it.is_ascii_digit());
        let random = match (is_number, Uuid::parse_str(real)) {
            // An id that a column of numbers can have, and no row has.
            (true, _) => rand::thread_rng()
                .gen_range(1_900_000_000..i32::MAX)
                .to_string(),
            (_, Ok(_)) => Uuid::new_v4().to_string(),
            _ => random_name(),
        };
        let rest = whole.get(from + real.len()..).unwrap_or_default();
        nowhere.request.path = format!("{}{random}{rest}", &whole[..from]);
        let real = read(real);
        (nowhere, Self { real, random })
    }
}

/// A text of an answer whichever way the path in it is written.
fn read(text: &str) -> String {
    percent_decode(&percent_decode(text)).to_lowercase()
}

impl Plan {
    /// The request that is tried, and whose sign-in it gets: the values can be
    /// newer by the time it goes out.
    pub(crate) fn reads(&self) -> Value {
        serde_json::json!((self.refused.source_transaction_id, &self.sign_in))
    }

    pub(crate) fn ways(&self) -> usize {
        self.pairs.len()
    }

    /// The most requests that go out: the refused one first and last, two for
    /// each way, and a third for one with a header.
    pub(crate) fn sends(&self) -> usize {
        let pairs = self.pairs.iter();
        2 + pairs.map(|it| 2 + usize::from(it.is_header)).sum::<usize>()
    }

    /// Why nothing can be said, by an answer to the refused request itself.
    /// `was` is the refusal before it.
    fn not_refused(&self, sent: &Sent, was: u16) -> Option<String> {
        let Some(record) = &sent.record else {
            let why = sent.answer.why.as_deref().unwrap_or_default();
            return Some(format!("The refused request got no answer: {why}"));
        };
        if !is_as_sent(&self.refused, record) {
            return Some(RULE.to_string());
        }
        match record.status {
            Some(status) if status == was => None,
            // The sign-in was renewed.
            Some(403) => None,
            _ if looks_signed_out(record) => Some(SIGNED_OUT.to_string()),
            Some(status) if status >= 500 => {
                Some(format!("The refused request answers {status} now"))
            }
            _ => Some("The refusal is gone by itself".to_string()),
        }
    }
}

pub(super) const RULE: &str = "A Replace rule changed the request";

/// Whether a request went out with the path and the sign-in that it was given.
fn is_as_sent(sent: &AtOnceRequest, record: &TransactionRecord) -> bool {
    record.path == sent.request.path
        && credentials(&record.request.headers) == credentials(&sent.request.headers)
}

// ── What it says ──

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Came {
    /// It has what the address gives another sign-in.
    SameAs,
    GotThrough,
    /// A path that does not exist gets the same.
    AnyPath,
    Refused,
    /// Nothing can be said. In doubt it is this one.
    Unclear,
}

#[derive(Debug, Serialize)]
struct Tried {
    way: String,
    came: Came,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
    /// The number of the request that another sign-in was given the same for.
    #[serde(skip_serializing_if = "Option::is_none")]
    same_as: Option<u64>,
    status: Option<u16>,
    response_bytes: usize,
    /// Its row in History, and the number of that.
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    number: Option<u64>,
}

impl Tried {
    fn is_through(&self) -> bool {
        matches!(self.came, Came::SameAs | Came::GotThrough)
    }
}

type Judged = (Came, Option<String>, Option<u64>);

fn unclear(why: impl Into<String>) -> Judged {
    (Came::Unclear, Some(why.into()), None)
}

/// What the answer to a way says by itself. None when it is one that a path
/// that does not exist has to be asked for.
fn says(answer: &TransactionRecord, refusal: &TransactionRecord) -> Option<Judged> {
    let status = answer.status.unwrap_or_default();
    if status >= 500 {
        return Some(unclear(format!("It answers {status}")));
    }
    if !(200..300).contains(&status) || asks_password(answer) {
        return Some((Came::Refused, None, None));
    }
    if let Some(error) = graphql_error(answer) {
        return Some((Came::Refused, Some(error), None));
    }
    let body = text(answer.response.as_ref()).unwrap_or_default();
    // An answer to HEAD has its status alone.
    if answer.method != "HEAD" {
        let size = answer.response.as_ref().map_or(0, |it| it.body_size);
        if size == 0 || !body.is_empty() && body.trim().is_empty() {
            return Some(unclear("The answer says nothing"));
        }
        // The refusal, with another status.
        let found = compare(refusal.into(), answer.into());
        if found.stopped.is_none() && in_body(&found).all(|it| it.noise) {
            return Some((Came::Refused, None, None));
        }
    }
    denies(&body).then(|| unclear("It says that access is refused"))
}

/// Whether a short text, or what a page is headed with, says that somebody may
/// not see it.
// shortcut: the words of a few languages, add those that somebody meets.
pub(super) fn denies(body: &str) -> bool {
    const SHORT: usize = 600;
    static DENIES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?i)\bdenied\b|forbidden|unauthori[sz]ed|not (?:be )?(?:authori[sz]ed|allowed|permitted|logged in|signed in)|\bno (?:access|permission)\b|insufficient|(?:have|without|lacks?|missing|requires?)[a-z' ]{0,20} (?:permission|privilege|access)|please (?:log|sign)|(?:log|sign)[-_ ]?in[_ ](?:first|to|required)|(?:need|not)[-_ ]?(?:log|sign)(?:ged|ed)?[-_ ]?in\b|(?:login|authentication) (?:is )?required|"(?:code|status|status_?code)"\s*:\s*"?40[13]\b|권한이? ?(?:없|필요)|접근이? ?(?:거부|제한|불가)|로그인이? ?(?:필요|후|해)|権限が|ログインして|アクセス.{0,4}(?:拒否|できません)|无权|無權|没有权限|沒有權限|拒绝访问|拒絕存取|请.{0,2}登录|請.{0,2}登入|acceso denegado|acc[eè]s refus|zugriff verweigert"#,
        )
        .expect("a valid pattern")
    });
    static HEADS: LazyLock<Regex> = LazyLock::new(|| {
        let heads = r"(?is)<(?:title|h[1-3])\b[^>]*>(.*?)</(?:title|h[1-3])\s*>";
        Regex::new(heads).expect("a valid pattern")
    });
    let seen = visible(body);
    let letters = seen.chars().filter(|it| !it.is_whitespace()).count();
    letters < SHORT && DENIES.is_match(&seen)
        || HEADS
            .captures_iter(body)
            .any(|head| DENIES.is_match(&head[1]))
}

/// What a way came to, by what the same way gave a path that does not exist,
/// and by what the address `gave` to others.
fn beside(
    answer: &TransactionRecord,
    nowhere: &TransactionRecord,
    names: &Names,
    gave: &[TransactionRecord],
) -> Judged {
    match nowhere.status.unwrap_or_default() {
        status if status >= 500 => {
            return unclear(format!("A path that does not exist answers {status}"));
        }
        200..=299 => match is_alike(answer, nowhere, names) {
            Some(true) => return (Came::AnyPath, None, None),
            Some(false) => {}
            None => return unclear("Its answers cannot be compared"),
        },
        _ => {}
    }
    let mut gave = gave.iter();
    let same = gave.find(|it| judge(it, it, answer, false).0 == Verdict::Same);
    match same {
        Some(it) => (Came::SameAs, None, Some(it.sequence)),
        None => (Came::GotThrough, None, None),
    }
}

/// Whether a path that does not exist got the same page, whatever differs in it
/// by itself or by the name of the path. None when nobody can tell.
fn is_alike(
    answer: &TransactionRecord,
    nowhere: &TransactionRecord,
    names: &Names,
) -> Option<bool> {
    let as_real = |text: &str| read(text).replace(&names.random, &names.real);
    let found = compare(nowhere.into(), answer.into());
    if found.stopped.is_some_and(|it| it != Stopped::ManyChanges) {
        return None;
    }
    let number = |value: &str| value.trim_matches(['"', ',']).parse::<f64>().is_ok();
    let says_nothing = |change: &Change| {
        let (Some(old), Some(new)) = (&change.old, &change.new) else {
            return change.noise;
        };
        // A counter is another one each time.
        let counts = number(old) && number(new);
        change.noise || counts || is_time_spent(&change.at) || as_real(old) == read(new)
    };
    // A start page has other offers each time, and one title.
    let title = |record: &TransactionRecord| {
        let body = text(record.response.as_ref())?;
        let title = TITLE.captures(&body)?.get(1)?.as_str().trim();
        (!title.is_empty()).then(|| title.to_string())
    };
    let same_title = title(answer).zip(title(nowhere));
    let same_title = same_title.is_some_and(|(it, other)| as_real(&other) == read(&it));
    Some(same_title || in_body(&found).all(says_nothing))
}

static TITLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<title\b[^>]*>(.*?)</title\s*>").expect("a valid pattern"));

/// The answers with 2xx that HTTP has of the address by other sign-ins, the
/// newest of each.
async fn given_to_others(session: &SessionContext, plan: &Plan) -> Vec<TransactionRecord> {
    const MOST: usize = 3;
    let request = &plan.refused.request;
    let ours = credentials(&request.headers);
    let read = |record: &TransactionRecord| {
        let is_it = matches!(record.kind, TrafficKind::Http)
            && record.method == request.method
            && record.path == request.path
            && matches!(record.status, Some(200..=299))
            && may_sign_in(&record.request.headers)
            && !is_cut(record)
            && place_of(record).is_ok_and(|it| it == plan.place);
        let theirs = is_it.then(|| credentials(&record.request.headers))?;
        (theirs != ours).then_some((record.id, theirs))
    };
    let ids = session.store.ids().await;
    let ids: Vec<_> = ids.into_iter().rev().map(Some).collect();
    let found = session.store.read_without_bodies(&ids, read).await;
    let mut seen = HashSet::new();
    let found = found.into_iter().flatten();
    let found = found.filter(|(_, theirs)| seen.insert(theirs.clone()));
    let mut gave = Vec::new();
    for (id, _) in found.take(MOST).collect::<Vec<_>>() {
        gave.extend(session.store.get(id).await);
    }
    gave
}

// ── The run ──

/// What one check came to.
#[derive(Debug, Serialize)]
struct Outcome {
    /// The result in the words that everybody reads.
    says: String,
    ways: usize,
    /// How many of them were tried to the end.
    tried: usize,
    refused: usize,
    /// The requests that went out.
    sent: usize,
    /// The ways that were not refused, those that got through first.
    answers: Vec<Tried>,
}

struct Run {
    sender: Sender,
    plan: Plan,
    sent: usize,
    /// The sign-in of the plan.
    who: Option<Uuid>,
}

/// The ways in a row without an answer that end a check. Each can take as long as
/// a request may.
const SILENT: usize = 3;

/// How often the refused request is asked at the end, when a way got through and
/// so many of the requests that were counted are left.
const TURNS: usize = 8;

/// Why a check ends before its last way.
type Ended = String;

impl Run {
    /// Sends one request, once. It is an end when no more may go out.
    async fn send(&mut self, asks: &AtOnceRequest) -> Result<Sent, Ended> {
        let sent = self.sender.send(asks).await;
        if sent.answer.request.is_none() {
            return Err(sent.answer.why.unwrap_or_default());
        }
        self.sent += 1;
        match &sent.record {
            Some(record) if record.status == Some(429) => Err("the server answers 429".to_string()),
            _ => Ok(sent),
        }
    }

    async fn not_refused(&self, sent: &Sent, was: u16) -> Option<String> {
        let Sender { state, session, .. } = &self.sender;
        let why = self.plan.not_refused(sent, was)?;
        Some(with_newer(state, session, self.who, &self.plan.place, why).await)
    }

    async fn renewed(&self, request: &EditableRequest) -> EditableRequest {
        sign_ins::renewed(&self.sender.state, self.who, &self.plan.place, request).await
    }

    async fn go(mut self) -> Result<Outcome, String> {
        let refused = self.plan.refused.clone();
        let (ways, most) = (self.plan.ways(), self.plan.sends());
        let pairs = std::mem::take(&mut self.plan.pairs);
        let mut answers: Vec<Tried> = Vec::new();
        let ended = |run: &Self, why: String| Outcome {
            says: format!("{why}."),
            ways,
            tried: 0,
            refused: 0,
            sent: run.sent,
            answers: Vec::new(),
        };
        let first = match self.send(&refused).await {
            Ok(first) => first,
            Err(why) if self.sent == 0 => return Err(with_why("Not sent", &why)),
            Err(why) => return Ok(ended(&self, ended_early("", &why, self.sent))),
        };
        if let Some(why) = self.not_refused(&first, self.plan.status).await {
            return Ok(ended(&self, why));
        }
        let Some(refusal) = first.record.map(Arc::new) else {
            return Ok(ended(
                &self,
                "The refused request got no answer".to_string(),
            ));
        };
        let gave = Arc::new(given_to_others(&self.sender.session, &self.plan).await);
        let was = refusal.status.unwrap_or_default();
        let (mut tried, mut stopped, mut silent) = (0, None, 0);
        for mut pair in pairs {
            for asks in [&mut pair.asks, &mut pair.nowhere] {
                asks.request = self.renewed(&asks.request).await;
            }
            match self.ask(&pair, &refusal, &gave).await {
                Ok(((came, why, same_as), answer)) => {
                    // Its row has a status all the same: the 502 of Sniper.
                    let is_silent = answer.why.is_some();
                    silent = if is_silent { silent + 1 } else { 0 };
                    answers.push(Tried {
                        way: pair.way,
                        came,
                        why,
                        same_as,
                        status: answer.status,
                        response_bytes: answer.response_bytes,
                        request: answer.request,
                        number: answer.number,
                    });
                }
                Err(why) => {
                    stopped = Some(why);
                    break;
                }
            }
            tried += 1;
            if silent == SILENT {
                stopped = Some("the server gives no answer any more".to_string());
                break;
            }
        }
        answers.retain(|it| it.came != Came::Refused);
        answers.sort_by_key(|it| it.came);
        if stopped.is_none() {
            // One server of several may refuse nothing, and its turn comes.
            let is_through = answers.iter().any(Tried::is_through);
            let times = if is_through { TURNS } else { 1 };
            self.plan.refused.request = self.renewed(&refused.request).await;
            let refused = self.plan.refused.clone();
            for _ in 0..times.min(most - self.sent) {
                match self.send(&refused).await {
                    Ok(last) => {
                        if let Some(why) = self.not_refused(&last, was).await {
                            return Ok(ended(&self, why));
                        }
                    }
                    Err(why) => {
                        stopped = Some(why);
                        break;
                    }
                }
            }
        }
        let done = format!("{tried} of {ways} ways");
        let stopped = stopped.map(|why| ended_early(&done, &why, self.sent));
        Ok(Outcome {
            says: in_words(ways, &answers, stopped),
            ways,
            tried,
            refused: tried - answers.len(),
            sent: self.sent,
            answers,
        })
    }

    /// Asks in one way, and for a path that does not exist where the answer can
    /// be one that got through.
    async fn ask(
        &mut self,
        pair: &Pair,
        refusal: &Arc<TransactionRecord>,
        gave: &Arc<Vec<TransactionRecord>>,
    ) -> Result<(Judged, AccessAnswer), Ended> {
        let Sent { answer, record } = self.send(&pair.asks).await?;
        let Some(record) = record else {
            let why = answer.why.clone().unwrap_or_default();
            return Ok((unclear(why), answer));
        };
        if !is_as_sent(&pair.asks, &record) {
            return Ok((unclear(RULE), answer));
        }
        // A long body takes a while to read.
        let refusal = Arc::clone(refusal);
        let said = tokio::task::spawn_blocking(move || (says(&record, &refusal), record));
        let failed = || Ok((unclear("Its answers cannot be compared"), answer.clone()));
        let record = match said.await {
            Ok((Some(judged), _)) => return Ok((judged, answer)),
            Ok((None, record)) => record,
            Err(_) => return failed(),
        };
        let no_answer = || {
            Ok((
                unclear("A path that does not exist got no answer"),
                answer.clone(),
            ))
        };
        let Some(other) = self.send(&pair.nowhere).await?.record else {
            return no_answer();
        };
        if !is_as_sent(&pair.nowhere, &other) {
            return Ok((unclear(RULE), answer));
        }
        let (names, gave) = (self.plan.names.clone(), Arc::clone(gave));
        let judged =
            tokio::task::spawn_blocking(move || (beside(&record, &other, &names, &gave), other));
        let Ok((judged, other)) = judged.await else {
            return failed();
        };
        let is_found = matches!(other.status, Some(200..=299));
        if !pair.is_header || judged.0 != Came::GotThrough || !is_found {
            return Ok((judged, answer));
        }
        // Where the header is ignored both are the start page, which can have
        // other words each time.
        let Some(again) = self.send(&pair.nowhere).await?.record else {
            return no_answer();
        };
        let names = self.plan.names.clone();
        let alike = tokio::task::spawn_blocking(move || is_alike(&again, &other, &names)).await;
        Ok(match alike {
            Ok(Some(true)) => (judged, answer),
            _ => (unclear("The page is another one each time"), answer),
        })
    }
}

fn in_words(ways: usize, answers: &[Tried], stopped: Option<String>) -> String {
    let count = |came: Came| answers.iter().filter(|it| it.came == came).count();
    let through = answers.iter().filter(|it| it.is_through()).count();
    let mut says = vec![match (stopped, through) {
        (Some(why), 0) => why,
        (Some(why), _) => format!("{why}. {through} got through"),
        (None, 0) if answers.is_empty() => format!("{ways} ways, all refused"),
        (None, 0) => format!("{ways} ways, none got through"),
        (None, _) => format!("{through} of {ways} ways got through"),
    }];
    match count(Came::AnyPath) {
        0 => {}
        1 => says.push("1 answers so for any path".to_string()),
        many => says.push(format!("{many} answer so for any path")),
    }
    match count(Came::Unclear) {
        0 => {}
        many => says.push(format!("{many} unclear")),
    }
    format!("{}.", says.join(". "))
}

/// Says what a check would send, or runs it and comes back with what it found.
pub async fn check(
    State(state): State<Arc<AppState>>,
    allowed: Allowed,
    headers: HeaderMap,
    Json(asked): Json<TryAround>,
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
    asked: TryAround,
) -> Result<Value, Response> {
    let session = state.session_context_for_id(asked.session_id).await;
    let session = session.map_err(|error| session_load_error(error).into_response())?;
    let plan = asked.plan(&session, &state).await;
    let plan = plan.map_err(|why| (StatusCode::BAD_REQUEST, why).into_response())?;
    let request = &plan.refused.request;
    let mut answer = serde_json::json!({
        "session_id": session.id(),
        "number": plan.number,
        "sign_in": plan.sign_in,
        "method": request.method,
        "host": plan.place,
        "path": request.path,
        "status": plan.status,
    });
    if asked.preview {
        answer["preview"] = true.into();
        answer["ways"] = plan.ways().into();
        answer["planned"] = plan.sends().into();
        return Ok(answer);
    }
    let changed = |why| (StatusCode::CONFLICT, why).into_response();
    is_as_allowed(allowed, || plan.reads()).map_err(changed)?;
    wait_for(state, session, headers, AROUND_NOTE, |sender| async move {
        let sign_in = plan.sign_in.as_ref();
        let run = Run {
            who: sign_in.and_then(|name| sender.state.sign_ins.id(name, &plan.place)),
            sender,
            plan,
            sent: 0,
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
#[path = "around_tests.rs"]
mod tests;
