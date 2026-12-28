//! Guess parameters: which names an endpoint takes that no page, script or
//! answer shows. Many go out in one request, each with a value of its own, and a
//! group that is answered in another way is halved until one name is left. A
//! name counts only where it does the same each time and a made-up one beside it
//! does nothing. In doubt nothing is written.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{Arc, LazyLock},
};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{
    around::RULE,
    cache::shows_a_cache,
    inputs::{is_secret, to_send_again, Answer, Asker, Ended, DIFFER, MOVES},
    number_of, random_name, session_load_error, wait_for, with_why,
};
use crate::{
    agent::acts::{is_as_allowed, Allowed},
    at_once::AtOnceRequest,
    event_log::count_of,
    model::{HeaderRecord, TransactionRecord, PARAMS_NOTE},
    response_changes::text,
    scanner::{origin_is_same_site, ScannerFinding, Severity, AGENT_RULE_PREFIX, PARAMS},
    service_map::path_group,
    service_map_parameters::ParameterTally,
    session::SessionContext,
    sign_ins::looks_signed_out,
    state::AppState,
};

/// The names, the likeliest first.
const LIST: &str = include_str!("params.txt");
/// Many servers take no address of 8 KB.
const LONGEST_ADDRESS: usize = 6_000;
/// The bytes of the headers in one request: many servers take a hundred of them.
const HEADERS: usize = 1_600;
/// Where a request has a long address of its own.
const LEAST_ROOM: usize = 1_000;
const LONGEST_NAME: usize = 40;
/// Of the names that the session has.
const MOST_OF_THE_SESSION: usize = 300;
/// The endpoints whose newest bodies are read for them.
const MOST_READ: usize = 150;
const LONGEST_READ: usize = 256 * 1024;
/// The request as it is, and how much of one the server takes.
const FIRST: usize = 20;
/// How often the request as it is goes out where the page changes by itself: what
/// all of these answers have holds still.
const IF_IT_MOVES: usize = 5;
/// The requests that lead to one name and show it, and for how many of them
/// there is room.
const FOR_A_NAME: usize = 26;
const NAMES_FOUND: usize = 8;
/// How often a page may become another one within one group.
const MOST_MOVES: usize = 2;
/// How often a name has to do the same. A page with two looks by chance showed
/// one for the name and the other beside it three times in a row.
const ROUNDS: usize = 5;
/// How often the request as it is goes out before it is the names that a page
/// changes with.
const HOLDS: usize = 8;
/// Where a page repeats all it was sent, more values at a time say nothing.
const MOST_BACK: usize = 4;

/// Words of names that make some old apps do it, whatever the value is.
const ACTS: [&str; 48] = [
    "add",
    "approve",
    "buy",
    "cancel",
    "checkout",
    "clear",
    "close",
    "confirm",
    "create",
    "delete",
    "destroy",
    "drop",
    "erase",
    "flush",
    "insert",
    "install",
    "kill",
    "logoff",
    "logout",
    "notify",
    "pay",
    "publish",
    "purchase",
    "purge",
    "reboot",
    "refund",
    "reject",
    "remove",
    "reset",
    "restart",
    "revoke",
    "save",
    "send",
    "shutdown",
    "signoff",
    "signout",
    "stop",
    "submit",
    "subscribe",
    "transfer",
    "uninstall",
    "unpublish",
    "unsubscribe",
    "update",
    "upgrade",
    "vote",
    "withdraw",
    "wipe",
];

/// A value that was sent, in no other form than this, and with the name that it
/// had: in an address, in a field of a form, or in JSON that repeats what came,
/// which can stand in an attribute or in a text of a script.
const VALUE: &str = "7-k[0-9a-f]{15}";
const NAME: &str = "[0-9a-z_.-]{1,60}";
/// What an address begins its names with, and what stands before each other one.
const STARTS: &str = r"(?:\?|%(?:25)*3f)";
const AND: &str = r"(?:&(?:amp|#0*38|#x0*26);|&|%(?:25)*26|\\+u0026)(?:amp;)*";
static VALUES: LazyLock<Regex> = LazyLock::new(|| Regex::new(VALUE).expect("valid"));
/// Those before a name that the request itself has, where a page sorts them.
static SORTED: LazyLock<Regex> = LazyLock::new(|| {
    let first = format!("(?i)({STARTS})(?:{}{AND})+", pair());
    Regex::new(&first).expect("valid")
});
static REPEATED: LazyLock<Regex> = LazyLock::new(|| Regex::new(&repeated()).expect("valid"));
/// The same but for a field of a form, which can stand there for one name alone.
static ADDRESSED: LazyLock<Regex> = LazyLock::new(|| Regex::new(&addressed()).expect("valid"));
static IN_A_FIELD: LazyLock<Regex> = LazyLock::new(|| Regex::new(&field()).expect("valid"));
static SENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("{}|{VALUE}", repeated())).expect("valid"));

fn pair() -> String {
    let is = r"(?:=|%(?:25)*3d|\\+u003d|&(?:#0*61|#x0*3d|equals);)";
    format!("{NAME}{is}{VALUE}")
}

fn addressed() -> String {
    let quote = r#"(?:\\*"|&quot;|&#0*34;|&#x0*22;)"#;
    let field = format!(r"{quote}{NAME}{quote}\s*:\s*{quote}{VALUE}{quote}");
    let pair = pair();
    format!(r"(?i:(?:{STARTS}|{AND}){pair}|,\s*{field}|{field}\s*,?)")
}

fn field() -> String {
    format!(r"(?i:\s*<input\b[^<>]*{VALUE}[^<>]*>)")
}

fn repeated() -> String {
    format!("{}|{}", addressed(), field())
}

/// A text without what was sent: `sent` is `REPEATED`, `ADDRESSED` or `SENT`.
pub(super) fn without_sent(text: &str, sent: &Regex) -> String {
    let text = SORTED.replace_all(text, "$1");
    sent.replace_all(&text, "").into_owned()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    #[default]
    Query,
    Headers,
}

// A misspelled `preview` would send all of it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuessParameters {
    pub session_id: Uuid,
    /// The request of History, by its id or its number.
    pub request: String,
    #[serde(default, rename = "in")]
    pub part: Part,
    /// Says what would go out, and sends nothing.
    #[serde(default)]
    pub preview: bool,
}

// ── The names ──

fn listed(part: Part) -> impl Iterator<Item = &'static str> {
    // A checkout on Windows ends its lines with \r\n.
    let (query, headers) = LIST.split_once("# Headers").expect("two parts");
    let names = match part {
        Part::Query => query,
        Part::Headers => headers,
    };
    let names = names.lines();
    names.filter(|it| !it.is_empty() && !it.starts_with('#'))
}

/// `doDelete` and `delete_user`, but not `deleted` or `logout_url`.
fn acts(name: &str) -> bool {
    static WORDS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("[A-Z]?[a-z]+|[A-Z]+").expect("valid"));
    let words: Vec<_> = WORDS
        .find_iter(name)
        .map(|it| it.as_str().to_ascii_lowercase())
        .collect();
    let leads = matches!(words.last().map(String::as_str), Some("url" | "uri"));
    !leads && words.iter().any(|it| ACTS.contains(&&**it))
}

/// Whether a name of the session is one to guess: a key of JSON can be somebody's
/// address, and what an old app does by a name is not asked for.
fn is_a_name(name: &str) -> bool {
    let is_id = |it: String| it.starts_with('{');
    name.len() <= LONGEST_NAME
        && name.starts_with(|it: char| it.is_ascii_alphabetic() || it == '_')
        && name
            .bytes()
            .all(|it| it.is_ascii_alphanumeric() || b"_.-".contains(&it))
        && !path_group(name).is_some_and(is_id)
        && !is_secret(name, "")
        && !acts(name)
}

/// What the requests and the JSON answers of a session have.
#[derive(Default)]
struct Seen {
    tally: ParameterTally,
    /// The fields of the answers, by the number of endpoints that have them.
    fields: HashMap<String, usize>,
}

/// The names that the site of a request has anywhere, the most common first, and
/// those that this endpoint is known to take.
async fn of_the_session(
    session: &SessionContext,
    captured: &TransactionRecord,
) -> (Vec<String>, HashSet<String>) {
    let parts = |record: &TransactionRecord| {
        let path = record.path.split('#').next().unwrap_or_default();
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let group = path_group(path).unwrap_or_else(|| path.to_string());
        let place = (record.scheme.clone(), record.host.to_ascii_lowercase());
        ((record.method.clone(), place, group), query.to_string())
    };
    let row = |record: &TransactionRecord| {
        let origin = format!("{}://{}", record.scheme, record.host);
        let is_ours = !record.is_a_guess()
            && record.path.starts_with('/')
            && origin_is_same_site(&origin, &captured.scheme, &captured.host);
        is_ours.then(|| (record.id, parts(record)))
    };
    let ids: Vec<_> = session.store.ids().await.into_iter().map(Some).collect();
    let rows = session.store.read_without_bodies(&ids, row).await;
    let (this, _) = parts(captured);
    let (mut known, mut seen, mut read) = (HashSet::new(), Seen::default(), Vec::new());
    let mut endpoints = HashSet::new();
    let names = |query: &str| {
        let pairs = url::form_urlencoded::parse(query.as_bytes());
        pairs.map(|(name, _)| name.into_owned()).collect::<Vec<_>>()
    };
    known.extend(names(&parts(captured).1));
    for (id, (endpoint, query)) in rows.into_iter().rev().flatten() {
        if endpoint == this {
            known.extend(names(&query));
        }
        seen.tally.add_row(Some(&query), None, "");
        if read.len() < MOST_READ && endpoints.insert(endpoint) {
            read.push(id);
        }
    }
    let look = |seen: &mut Seen, record: &TransactionRecord| {
        let kind = record.request.content_type.as_deref();
        if let Some(body) = record.request.text() {
            seen.tally.add_row(None, kind, &body);
        }
        let answer = record.response.as_ref().and_then(|it| it.text());
        let answer = answer.filter(|it| it.len() <= LONGEST_READ);
        let Some(Ok(answer)) = answer.map(|it| serde_json::from_str::<Value>(&it)) else {
            return;
        };
        let mut found = BTreeSet::new();
        fields(&answer, 3, &mut found);
        for name in found {
            *seen.fields.entry(name.to_string()).or_default() += 1;
        }
    };
    let seen = session.store.visit_these(read, seen, look).await;
    let seen = seen.map(|(seen, _)| seen).unwrap_or_default();
    // What requests have before what answers have.
    let mut sent = seen.tally.finish().0;
    sent.sort_by_key(|it| std::cmp::Reverse(it.rows));
    let mut returned: Vec<_> = seen.fields.into_iter().collect();
    returned.sort_by(|(a, more), (b, less)| (less, a).cmp(&(more, b)));
    let names = sent.into_iter().map(|it| it.name);
    let names = names.chain(returned.into_iter().map(|(name, _)| name));
    (names.filter(|it| is_a_name(it)).collect(), known)
}

/// The names of the fields down to this depth.
fn fields<'a>(value: &'a Value, depth: usize, found: &mut BTreeSet<&'a str>) {
    match value {
        _ if depth == 0 => {}
        Value::Array(items) => {
            for item in items.iter().take(5) {
                fields(item, depth, found);
            }
        }
        Value::Object(members) => {
            for (name, value) in members {
                found.insert(name);
                fields(value, depth - 1, found);
            }
        }
        _ => {}
    }
}

/// What a run sends.
pub(crate) struct Plan {
    pub place: String,
    pub request: AtOnceRequest,
    pub part: Part,
    number: u64,
    /// The saved sign-in that it carries.
    sign_in: Option<String>,
    names: Vec<String>,
    /// How many of them, from the first, the session has.
    of_the_session: usize,
    /// The captured answer was one to somebody signed out.
    is_signed_out: bool,
}

impl GuessParameters {
    /// The error is a sentence for whoever asked.
    pub(crate) async fn plan(
        &self,
        session: &SessionContext,
        state: &AppState,
    ) -> Result<Plan, String> {
        let (captured, place, sign_in, request) =
            to_send_again(session, state, &self.request).await?;
        if !matches!(&*captured.method, "GET" | "HEAD") {
            let method = &captured.method;
            return Err(format!(
                "Only a GET or HEAD is guessed at: a {method} can change data each time."
            ));
        }
        let mut names: Vec<String> = Vec::new();
        let mut of_the_session = 0;
        match self.part {
            Part::Query => {
                let (own, mut known) = self::of_the_session(session, &captured).await;
                names.extend(own.into_iter().filter(|it| known.insert(it.clone())));
                names.truncate(MOST_OF_THE_SESSION);
                of_the_session = names.len();
                let rest = listed(self.part).map(str::to_string);
                known.extend(names.iter().cloned());
                names.extend(rest.filter(|it| known.insert(it.clone())));
            }
            Part::Headers => {
                let headers = &request.request.headers;
                let is_there = |name: &&str| {
                    let mut own = headers.iter().map(|it| it.name.trim());
                    own.any(|it| it.eq_ignore_ascii_case(name))
                };
                let rest = listed(self.part).filter(|it| !is_there(it));
                names.extend(rest.map(str::to_string));
            }
        }
        Ok(Plan {
            place,
            request,
            part: self.part,
            number: captured.sequence,
            sign_in,
            names,
            of_the_session,
            is_signed_out: looks_signed_out(&captured),
        })
    }
}

impl Plan {
    /// The request, where the names go, and whose sign-in it gets.
    pub(crate) fn reads(&self) -> Value {
        serde_json::json!((self.request.source_transaction_id, self.part, &self.sign_in))
    }

    pub(crate) fn names(&self) -> usize {
        self.names.len()
    }

    /// The bytes that the names of one request have.
    fn room(&self) -> usize {
        match self.part {
            Part::Query => {
                let own = self.request.request.path.len();
                LONGEST_ADDRESS.saturating_sub(own).max(LEAST_ROOM)
            }
            Part::Headers => HEADERS,
        }
    }

    /// The most requests that go out.
    pub(crate) fn sends(&self) -> usize {
        FIRST + groups(&self.names, self.room()).len() + NAMES_FOUND * FOR_A_NAME
    }

    /// How many go out where no name does anything.
    fn usual(&self) -> usize {
        3 + groups(&self.names, self.room()).len()
    }

    /// The request with these names, each with its value.
    fn with(&self, names: &[(String, String)]) -> AtOnceRequest {
        let mut asks = self.request.clone();
        let request = &mut asks.request;
        let path = &mut request.path;
        let mut add = |pairs: &[(String, String)]| {
            let end = path.find('#').unwrap_or(path.len());
            let pairs: Vec<_> = pairs.iter().map(|(a, b)| format!("{a}={b}")).collect();
            let sign = if path[..end].contains('?') { "&" } else { "?" };
            path.insert_str(end, &format!("{sign}{}", pairs.join("&")));
        };
        // No cache gives the answer to a guess to anybody else. Many leave a name
        // such as `utm_source` out of what they go by, so one alone is not enough.
        add(&[(random_name(), value())]);
        match self.part {
            Part::Query => add(names),
            Part::Headers => {
                let header = |(name, value): &(String, String)| HeaderRecord {
                    name: name.clone(),
                    value: value.clone(),
                };
                request.headers.extend(names.iter().map(header));
            }
        }
        asks
    }
}

/// What a name costs in a request, with its value and the signs around it.
fn cost(name: &str) -> usize {
    name.len() + 22
}

fn groups(names: &[String], room: usize) -> Vec<Vec<String>> {
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut left = 0;
    for name in names {
        match groups.last_mut() {
            Some(group) if cost(name) <= left => group.push(name.clone()),
            _ => {
                groups.push(vec![name.clone()]);
                left = room;
            }
        }
        left = left.saturating_sub(cost(name));
    }
    groups
}

/// A value that no other request has. What reads a number reads 7.
fn value() -> String {
    format!("7-{}", random_name())
}

/// A name as long as this one that no app has. It begins as this one does: a page
/// can cut the address that it shows right there.
fn made_up(name: &str) -> String {
    let random = random_name();
    let rest = random[1..].chars().cycle();
    let begins = name.chars().take(2);
    begins.chain(rest).take(name.len().max(6)).collect()
}

// ── The run ──

/// What a name does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Does {
    Changes(Option<u16>),
    /// Its value stands there in the answer.
    ComesBack(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Came {
    ComesBack,
    Changes,
    /// Nothing can be said. In doubt it is this one.
    Unclear,
}

/// What one name came to, where it did anything.
#[derive(Debug, Serialize)]
struct Guessed {
    name: String,
    came: Came,
    /// What it does, or why nothing can be said.
    says: String,
    /// The row in History that shows it, and the number of that.
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    number: Option<u64>,
}

#[derive(Debug, Serialize)]
struct Outcome {
    /// The result in the words that everybody reads.
    says: String,
    /// How many names were asked for to the end.
    asked: usize,
    /// The requests that went out.
    sent: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    finding: Option<Uuid>,
    /// The names that did something.
    values: Vec<Guessed>,
}

/// The values that stand in an answer, and where. It `repeats` what is sent in
/// these ways, so that a value there says nothing.
fn values_in(record: &TransactionRecord, repeats: Option<&Regex>) -> HashMap<String, String> {
    let mut found = HashMap::new();
    let Some(response) = &record.response else {
        return found;
    };
    let mut look = |text: &str, place: &str| {
        let bare = repeats.map(|it| without_sent(text, it));
        for value in VALUES.find_iter(bare.as_deref().unwrap_or(text)) {
            let place = || place.to_string();
            found
                .entry(value.as_str().to_string())
                .or_insert_with(place);
        }
    };
    if let Some(body) = text(Some(response)) {
        look(&body, "the page");
    }
    for header in &response.headers {
        look(&header.value, &header.name);
    }
    found
}

// ── A page that changes by itself ──

type Pieces = HashSet<String>;
/// The pieces that an answer has and no other had, by true, and those that it
/// lacks and each other had.
type News = HashSet<(bool, String)>;

/// A body without what was sent, cut where a tag, a line or a part of JSON ends.
/// All numbers are one, and so are long random words.
fn pieces(body: &str) -> Pieces {
    static COUNTS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[0-9A-Za-z_-]{16,}|[0-9]+(?:[.:][0-9]+)*").expect("valid"));
    let plain = |it: &Captures| match it[0].bytes().any(|it| it.is_ascii_digit()) {
        true => "0".to_string(),
        false => it[0].to_string(),
    };
    let body = without_sent(body, &SENT);
    let pieces = body.split(|it| "<>{}[],\r\n".contains(it)).map(str::trim);
    let pieces = pieces.filter(|it| !it.is_empty());
    pieces
        .map(|it| COUNTS.replace_all(it, plain).into_owned())
        .collect()
}

/// Those of an answer, away from the proxy: a long body takes a while to read.
async fn pieces_of(answer: &Answer) -> Option<Pieces> {
    let record = Arc::clone(answer);
    let cut = move || Some(pieces(&text(record.response.as_ref())?));
    tokio::task::spawn_blocking(cut).await.ok().flatten()
}

/// Whether a page can have a new piece only because it shows this name, whole
/// or cut. `made_up` has the first two letters.
fn shows(piece: &str, name: &str) -> bool {
    let begins = name[..name.len().min(3)].to_ascii_lowercase();
    piece.to_ascii_lowercase().contains(&begins)
}

/// What of a page that changes by itself can be compared. One answer never
/// tells: what comes or goes in one of two alone does so by itself.
struct Still {
    /// Each answer without a name, or with made-up ones, had these.
    steady: Pieces,
    /// At least one answer had these, and not because of a name.
    known: Pieces,
}

impl Still {
    /// None where too little holds still.
    async fn of(answers: &[Answer]) -> Option<Self> {
        let steady = pieces_of(answers.first()?).await?;
        let mut still = Self {
            known: steady.clone(),
            steady,
        };
        for answer in answers {
            if !still.learn(pieces_of(answer).await?) {
                return None;
            }
        }
        Some(still)
    }

    /// Takes the pieces of an answer without a name that an app can have. False
    /// when less than half of them hold still.
    fn learn(&mut self, pieces: Pieces) -> bool {
        self.steady.retain(|it| pieces.contains(it));
        let is_enough = self.steady.len() * 2 >= pieces.len();
        self.known.extend(pieces);
        is_enough
    }

    fn is_news(&self, (came, piece): &(bool, String)) -> bool {
        match came {
            true => !self.known.contains(piece),
            false => self.steady.contains(piece),
        }
    }

    fn news(&self, pieces: Pieces) -> News {
        let gone = self.steady.difference(&pieces).cloned();
        let mut news: News = gone.map(|it| (false, it)).collect();
        news.extend(pieces.into_iter().map(|it| (true, it)));
        news.retain(|it| self.is_news(it));
        news
    }

    /// What two answers to the same names share. The rest changes by itself.
    fn both(&mut self, one: &News, other: &News) -> News {
        for (came, piece) in one.symmetric_difference(other) {
            match came {
                true => _ = self.known.insert(piece.clone()),
                false => _ = self.steady.remove(piece),
            }
        }
        one.intersection(other).cloned().collect()
    }
}

/// The request as it is, and what holds still where its page changes by itself:
/// `moved` when it did so before, whatever two answers say.
async fn first(asker: &mut Asker, moved: bool) -> Result<(Answer, Option<Still>), Ended> {
    let [base, second] = asker.first().await?;
    if moved {
        asker.by_status.get_or_insert(MOVES);
    }
    if asker.by_status != Some(MOVES) {
        return Ok((base, None));
    }
    let asks = asker.request.clone();
    let mut answers = vec![Arc::clone(&base), second];
    while answers.len() < IF_IT_MOVES {
        let more = asker.send(&asks).await?;
        answers.push(more.ok_or_else(|| asker.unclear())?);
    }
    let still = Still::of(&answers).await;
    Ok((base, still))
}

struct Run {
    asker: Asker,
    plan: Plan,
    base: Answer,
    /// There where the page changes by itself. Without it, the bodies are
    /// compared as they are, or by `Asker::by_status` not at all.
    still: Option<Still>,
    /// The first answer to the request as it is, which `fit` can change.
    captured: Answer,
    /// What the names that reacted last did to the body, empty where it holds
    /// still. None when it was the status.
    stirred: Option<News>,
    /// How the page has each name that it was sent, known or not.
    repeats: Option<&'static Regex>,
    /// Whether it has them in yet other ways, so that it lists all it is sent.
    lists: bool,
    /// Whether names did something that none of them does alone.
    together: bool,
    /// The bytes that the names of one request have.
    room: usize,
    found: Vec<(String, Does, Answer)>,
    unclear: Vec<(String, String)>,
    /// The names that got no answer, or none that tells anything, and why.
    unanswered: (usize, String),
    asked: usize,
}

/// An answer, and the names whose value stands in it with the place.
type Given = (Answer, Vec<(String, String)>);

impl Run {
    async fn go(mut asker: Asker, plan: Plan) -> Result<Outcome, String> {
        let (base, still) = match first(&mut asker, false).await {
            Ok(first) => first,
            Err(why) if asker.sent == 0 => return Err(with_why("Not sent", &why)),
            Err(why) => {
                return Ok(Outcome {
                    says: with_why("Stopped", &why),
                    asked: 0,
                    sent: asker.sent,
                    finding: None,
                    values: Vec::new(),
                })
            }
        };
        let mut run = Self {
            room: plan.room(),
            asker,
            plan,
            captured: Arc::clone(&base),
            base,
            still,
            stirred: None,
            repeats: None,
            lists: false,
            together: false,
            found: Vec::new(),
            unclear: Vec::new(),
            unanswered: (0, String::new()),
            asked: 0,
        };
        let stopped = run.guess().await.err();
        let mut values = Vec::new();
        for (name, does, answer) in &run.found {
            let says = run.says(name, does);
            values.push(Guessed {
                name: name.clone(),
                came: match does {
                    Does::Changes(_) => Came::Changes,
                    Does::ComesBack(_) => Came::ComesBack,
                },
                says,
                request: Some(answer.id),
                number: number_of(&run.asker.sender.session, Some(answer.id)).await,
            });
        }
        let finding = run.write(&values, stopped.is_none()).await;
        values.extend(run.unclear.iter().map(|(name, why)| Guessed {
            name: name.clone(),
            came: Came::Unclear,
            says: why.clone(),
            request: None,
            number: None,
        }));
        Ok(Outcome {
            says: run.in_words(stopped),
            asked: run.asked,
            sent: run.asker.sent,
            finding,
            values,
        })
    }

    async fn guess(&mut self) -> Result<(), Ended> {
        self.fit().await?;
        for group in groups(&self.plan.names, self.room) {
            let count = group.len();
            self.look(group).await?;
            self.asked += count;
        }
        Ok(())
    }

    /// Asks for the page anew, as it is another one by now, or changes by itself.
    /// What was found by the old one has to show again.
    async fn renew(&mut self) -> Result<(), Ended> {
        let (base, still) = first(&mut self.asker, true).await?;
        if base.status != self.base.status {
            self.asker.by_status = None;
            // What stands in front lets nothing through any more, so no
            // name would do anything from here on.
            let status = base.status.unwrap_or_default();
            return Err(format!("the request as it is answers {status} now"));
        }
        self.compare_with(base, still).await;
        let found = std::mem::take(&mut self.found).into_iter();
        let (again, sure): (Vec<_>, _) =
            found.partition(|it| it.1 == Does::Changes(self.base.status));
        self.found = sure;
        let mut ended = Ok(());
        for (name, _, _) in again {
            let told = self.found.len() + self.unclear.len();
            if ended.is_ok() {
                ended = self.confirm(&name, None).await.map(|_| ());
            }
            // It was told before, so it is not left out without a word.
            if self.found.len() + self.unclear.len() == told {
                self.unclear.push((name, MOVES.to_string()));
            }
        }
        ended
    }

    /// Whether a name does nothing alone, in a page that holds still.
    async fn does_nothing(&mut self, name: &str) -> Result<bool, Ended> {
        for round in 0..6 {
            let name = match round % 2 {
                0 => name.to_string(),
                _ => made_up(name),
            };
            let Some((answer, _)) = self.ask(&[name]).await? else {
                return Ok(false);
            };
            if self.is_plain(&answer).await != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn compare_with(&mut self, base: Answer, mut still: Option<Still>) {
        // A page that cuts its address can leave out a longer name than the one
        // that is asked for, and then has what it has without any.
        if let (Some(still), Some(first)) = (&mut still, pieces_of(&self.captured).await) {
            still.known.extend(first);
        }
        (self.base, self.still) = (base, still);
    }

    /// Takes the answer to made-up names for what the page does by itself.
    async fn learn(&mut self, answer: &Answer) {
        let Some(mut still) = self.still.take() else {
            return;
        };
        let pieces = pieces_of(answer).await;
        let is_enough = pieces.is_some_and(|it| still.learn(it));
        self.still = is_enough.then_some(still);
    }

    async fn news(&self, answer: &Answer) -> News {
        let pieces = pieces_of(answer).await.unwrap_or_default();
        match &self.still {
            Some(still) if !pieces.is_empty() => still.news(pieces),
            _ => News::new(),
        }
    }

    /// Whether these names do the same twice in a page that changes by itself.
    async fn stirs(&mut self, names: &[String], answer: &Answer) -> Result<bool, Ended> {
        let one = self.news(answer).await;
        if one.is_empty() {
            return Ok(false);
        }
        let again = match self.ask(names).await? {
            Some((again, _)) if again.status == self.base.status => again,
            _ => {
                self.stirred = None;
                return Ok(true);
            }
        };
        let other = self.news(&again).await;
        let same = self.still.as_mut().map(|it| it.both(&one, &other));
        let same = same.filter(|it| !it.is_empty());
        let reacts = same.is_some();
        if reacts {
            self.stirred = same;
        }
        Ok(reacts)
    }

    /// Sends these names, each with a value of its own. None when it got no
    /// answer that counts.
    async fn ask(&mut self, names: &[String]) -> Result<Option<Given>, Ended> {
        let pairs: Vec<_> = names.iter().map(|name| (name.clone(), value())).collect();
        let asks = self.plan.with(&pairs);
        let Some(answer) = self.asker.send(&asks).await? else {
            return Ok(None);
        };
        let went_out =
            |(name, value): &(String, String)| answer.request.header_value(name) == Some(value);
        if self.plan.part == Part::Headers && !pairs.iter().all(went_out) {
            self.asker.doubt = Some(RULE.to_string());
            return Ok(None);
        }
        // An error can repeat the address where the page does not.
        let is_the_page = answer.status == self.base.status;
        let repeats = self.repeats.filter(|_| is_the_page);
        let repeats = repeats.or_else(|| (!is_the_page).then(|| &*REPEATED));
        let record = Arc::clone(&answer);
        let lists = self.lists || !is_the_page;
        // A long body takes a while to read.
        let look = move || {
            let mut found = values_in(&record, repeats);
            if !lists {
                return found;
            }
            if found.len() > MOST_BACK {
                found = values_in(&record, Some(&REPEATED));
            }
            if found.len() > MOST_BACK {
                found.clear();
            }
            found
        };
        let mut found = tokio::task::spawn_blocking(look).await.unwrap_or_default();
        let back = |(name, value)| Some((name, found.remove::<String>(&value)?));
        let back = pairs.into_iter().filter_map(back).collect();
        Ok(Some((answer, back)))
    }

    /// Whether an answer is the one to the request as it is. None when nobody can
    /// tell.
    async fn is_plain(&mut self, answer: &Answer) -> Option<bool> {
        let base = Arc::clone(&self.base);
        self.asker.alike(&base, answer, &SENT).await
    }

    /// Finds how many names the server takes in one request, by names that no app
    /// has: some refuse a long address, and some each name that they do not know.
    async fn fit(&mut self) -> Result<(), Ended> {
        let many = |room: usize| -> Vec<String> {
            let one = made_up("a_name_more");
            let count = (room / cost(&one)).max(1);
            (0..count).map(|_| made_up(&one)).collect()
        };
        if self.refuses(&many(self.room)).await?.is_none() {
            return Ok(());
        }
        // One alone tells whether it is their number.
        if let Some(why) = self.refuses(&many(0)).await? {
            // Or whether there is any: a page can show that it has a query.
            self.asker.request = self.plan.with(&[(random_name(), value())]);
            let (base, still) = first(&mut self.asker, false).await?;
            if base.status != self.base.status {
                return Err(why);
            }
            self.compare_with(base, still).await;
            // Three, as one more would not show that it is their number after all.
            if self
                .refuses(&many(3 * cost("a_name_more")))
                .await?
                .is_some()
            {
                // Or the page did so by itself, each time that it was asked.
                let asks = self.asker.request.clone();
                for _ in 0..HOLDS {
                    if let Some(answer) = self.asker.send(&asks).await? {
                        if self.is_plain(&answer).await == Some(false) {
                            self.renew().await?;
                            // It leads to another address each time.
                            return match self.is_plain(&answer).await {
                                Some(false) => {
                                    self.asker.by_status = None;
                                    Err(MOVES.to_string())
                                }
                                _ => Ok(()),
                            };
                        }
                    }
                }
                return Err(why);
            }
            if self.refuses(&many(self.room)).await?.is_none() {
                return Ok(());
            }
        }
        while self.room > 2 * LONGEST_NAME {
            self.room /= 2;
            // It answered one name, so it is a long address that gets no answer.
            self.asker.silent = 0;
            if self.refuses(&many(self.room)).await?.is_none() {
                break;
            }
        }
        Ok(())
    }

    /// Why made-up names are answered in another way than none, if they are.
    async fn refuses(&mut self, names: &[String]) -> Result<Option<String>, Ended> {
        let Some((answer, _)) = self.ask(names).await? else {
            return Ok(Some(self.asker.unclear()));
        };
        if answer
            .response
            .as_ref()
            .is_some_and(|it| shows_a_cache(it).1)
        {
            // It would give the answer to a guess to others.
            let why = "a cache gives one answer whatever names the address has";
            return Err(why.to_string());
        }
        if !values_in(&answer, None).is_empty() {
            let body = text(answer.response.as_ref()).unwrap_or_default();
            // The address itself can stand in one.
            let in_fields = IN_A_FIELD.is_match(&without_sent(&body, &ADDRESSED));
            let more = self.repeats.is_none() || in_fields;
            let how: &'static Regex = if in_fields { &REPEATED } else { &ADDRESSED };
            self.repeats = if more { Some(how) } else { self.repeats };
            self.lists |= !values_in(&answer, self.repeats).is_empty();
        }
        Ok(match self.is_plain(&answer).await {
            Some(true) => {
                self.learn(&answer).await;
                // A page that lists the names has the known ones too.
                let body = text(answer.response.as_ref()).unwrap_or_default();
                let body = without_sent(&body, &SENT);
                if names.iter().any(|it| body.contains(&**it)) {
                    self.still = None;
                }
                None
            }
            None => Some(self.asker.unclear()),
            Some(false) if answer.status == self.base.status => {
                Some("each unknown name changes the answer".to_string())
            }
            Some(false) => {
                let status = answer.status.unwrap_or_default();
                Some(format!("each unknown name is answered with {status}"))
            }
        })
    }

    /// Finds the names of one group that do anything.
    async fn look(&mut self, names: Vec<String>) -> Result<(), Ended> {
        // Each with whether it reacts, once that is known: true by its own answer,
        // false as the other half of these does nothing.
        let mut left = vec![(names, None)];
        let mut moved = 0;
        while let Some((mut names, reacts)) = left.pop() {
            let is_sure = reacts.is_some_and(|its_own| its_own || names.len() > 1);
            if !is_sure && !self.reacts(&mut names).await? {
                // It took one of each half.
                self.together |= reacts.is_some() && !names.is_empty() && self.still.is_none();
                continue;
            }
            if let [name] = &*names {
                let same = self.stirred.take();
                if self.confirm(name, same).await? {
                    continue;
                }
                if self.asker.by_status.is_none() && self.does_nothing(name).await? {
                    // It did something once and no more.
                    self.unclear.push((name.clone(), DIFFER.to_string()));
                    continue;
                }
                // The page is another one by now, such as a list with one more.
                names.extend(left.drain(..).rev().flat_map(|(names, _)| names));
                moved += 1;
                if moved > MOST_MOVES {
                    self.unanswered.0 += names.len();
                    self.unanswered.1 = MOVES.to_string();
                    break;
                }
                self.renew().await?;
                left.push((names, None));
                continue;
            }
            let rest = names.split_off(names.len().div_ceil(2));
            let half = names.len();
            let reacts = self.reacts(&mut names).await?;
            // Where the first half does nothing it is in the other one.
            let is_known = !reacts && names.len() == half;
            left.push((rest, is_known.then_some(false)));
            if reacts {
                left.push((names, Some(true)));
            }
        }
        Ok(())
    }

    /// Whether these names are answered in another way than none. One whose value
    /// comes back is known at once, and leaves them.
    async fn reacts(&mut self, names: &mut Vec<String>) -> Result<bool, Ended> {
        while !names.is_empty() {
            self.asker.doubt = None;
            let mut given = self.ask(names).await?;
            if given.is_none() {
                given = self.ask(names).await?;
            }
            let back = match given {
                Some((answer, back)) if back.is_empty() => match self.is_plain(&answer).await {
                    Some(true) => return self.stirs(names, &answer).await,
                    Some(false) => {
                        let is_of_the_body = answer.status == self.base.status;
                        self.stirred = is_of_the_body.then(News::new);
                        return Ok(true);
                    }
                    None => None,
                },
                Some((_, back)) => Some(back),
                None => None,
            };
            // Too many to ask for each, so they are found by halves.
            if back.as_ref().is_some_and(|it| it.len() > MOST_BACK) {
                self.stirred = None;
                return Ok(true);
            }
            let Some(back) = back else {
                self.unanswered.0 += names.len();
                self.unanswered.1 = self.asker.unclear();
                names.clear();
                break;
            };
            names.retain(|name| !back.iter().any(|(it, _)| it == name));
            for (name, _) in back {
                if !self.confirm(&name, None).await? {
                    self.unclear.push((name, MOVES.to_string()));
                }
            }
        }
        Ok(false)
    }

    /// Asks for one name again and again, each time with a made-up one beside it.
    /// False when the page is no longer the one that it is compared with. `same`
    /// is what `stirred` has of the names that it was one of.
    async fn confirm(&mut self, name: &str, mut same: Option<News>) -> Result<bool, Ended> {
        self.asker.doubt = None;
        let mut shown: Option<(Does, Answer)> = None;
        let moves = self.still.is_some();
        for round in 0..ROUNDS {
            let (one, other) = ([name.to_string()], [made_up(name)]);
            let (mut its, mut others) = (None, None);
            // The order turns: every second request can have a broken server.
            let turns = matches!(round, 1 | 4);
            for is_one in [!turns, turns] {
                match is_one {
                    true => its = self.ask(&one).await?,
                    false => others = self.ask(&other).await?,
                }
            }
            let mut does = None;
            if let (Some(its), Some(others)) = (&its, &others) {
                does = self.does(its).await;
                // What comes back is its value, whatever the page is by now.
                let is_its_own = matches!(does, Some(Does::ComesBack(_)));
                match self.does(others).await {
                    Some(Does::Changes(_)) if !is_its_own => return Ok(false),
                    Some(Does::ComesBack(_)) => does = None,
                    None if moves && does.is_none() => {
                        self.learn(&others.0).await;
                        let news = self.news(&its.0).await;
                        let Some(still) = &mut self.still else {
                            return Ok(true);
                        };
                        let mut now = match &same {
                            Some(same) => still.both(same, &news),
                            None => news,
                        };
                        now.retain(|it| still.is_news(it) && !(it.0 && shows(&it.1, name)));
                        if now.is_empty() {
                            return Ok(true);
                        }
                        same = Some(now);
                        does = Some(Does::Changes(self.base.status));
                    }
                    _ => {}
                }
            }
            let is_the_same = |(it, _): &(Does, Answer)| does.as_ref() == Some(it);
            if !shown.as_ref().is_none_or(is_the_same) {
                does = None;
            }
            let status = self.base.status;
            let is_of_the_body = same.is_some()
                && its.as_ref().is_some_and(|(it, _)| it.status == status)
                && !matches!(&shown, Some((it, _)) if *it != Does::Changes(status));
            let (Some(does), Some((answer, _))) = (does, its) else {
                // Where only the bodies do not agree it is often the page.
                let is_sure = self.asker.doubt.is_some() || self.asker.by_status.is_some();
                if is_of_the_body && !is_sure {
                    return Ok(false);
                }
                let why = self.asker.unclear();
                self.unclear.push((name.to_string(), why));
                return Ok(true);
            };
            shown.get_or_insert((does, answer));
        }
        let shown = shown.map(|(does, answer)| (name.to_string(), does, answer));
        self.found.extend(shown);
        Ok(true)
    }

    async fn does(&mut self, (answer, back): &Given) -> Option<Does> {
        let changes = Some(Does::Changes(answer.status));
        if answer.status != self.base.status {
            return changes;
        }
        if let [(_, place)] = &**back {
            return Some(Does::ComesBack(place.clone()));
        }
        let differs = self.is_plain(answer).await == Some(false);
        changes.filter(|_| differs)
    }

    /// "include_deleted changes the answer".
    fn says(&self, name: &str, does: &Does) -> String {
        match does {
            Does::ComesBack(place) => format!("{name} comes back in {place}"),
            Does::Changes(status) if *status == self.base.status => {
                format!("{name} changes the answer")
            }
            Does::Changes(status) => {
                let (its, own) = (status.unwrap_or_default(), self.base.status);
                let own = own.unwrap_or_default();
                format!("{name} changes the answer: {its} and not {own}")
            }
        }
    }

    fn in_words(&self, stopped: Option<String>) -> String {
        let (names, found) = (count_of(self.plan.names.len(), "name"), self.found.len());
        let mut says = Vec::new();
        match stopped {
            Some(why) if self.asked == 0 && found == 0 => says.push(format!("Stopped: {why}")),
            Some(why) => says.push(format!("Stopped after {} of {names}: {why}", self.asked)),
            None => {}
        }
        match found {
            0 if !says.is_empty() => {}
            0 => says.push("Nothing found".to_string()),
            _ => says.push(format!("{} found", count_of(found, "name"))),
        }
        if let Some((_, first)) = self.unclear.first() {
            let unclear = count_of(self.unclear.len(), "name");
            says.push(match self.unclear.iter().all(|(_, why)| why == first) {
                true => format!("{unclear} unclear: {first}"),
                false => format!("{unclear} unclear"),
            });
        }
        if self.together {
            says.push("Some names may change the answer only together".to_string());
        }
        if let (count @ 1.., why) = &self.unanswered {
            says.push(format!(
                "{} without an answer: {why}",
                count_of(*count, "name")
            ));
        }
        if let Some(why) = self.asker.by_status {
            says.push(match &self.still {
                Some(_) => "What the page changes by itself was left out".to_string(),
                None => format!("Only the status was compared: {why}"),
            });
        }
        format!("{}.", says.join(". "))
    }

    /// Lists what was found, in the place of what an earlier run found.
    async fn write(&self, values: &[Guessed], to_the_end: bool) -> Option<Uuid> {
        let (_, _, first) = self.found.first()?;
        let session = &self.asker.sender.session;
        let request = &self.plan.request.request;
        let of = |it: &Guessed| match it.number {
            Some(number) => format!("{} (#{number})", it.says),
            None => it.says.clone(),
        };
        let path = request.path.split(['?', '#']).next().unwrap_or_default();
        let (title, what) = match self.plan.part {
            Part::Query => ("Parameters that nothing shows", "parameters"),
            Part::Headers => ("Headers that nothing shows", "headers"),
        };
        let evidence: Vec<_> = self.found.iter().map(|(name, _, _)| &**name).collect();
        let finding = ScannerFinding {
            id: Uuid::new_v4(),
            record_id: first.id,
            found_at: Utc::now(),
            rule_id: format!("{AGENT_RULE_PREFIX}{PARAMS}"),
            severity: Severity::Info,
            category: PARAMS.to_string(),
            title: title.to_string(),
            detail: format!(
                "{} {path} takes {what} that no request to it had:\n{}",
                request.method,
                values.iter().map(of).collect::<Vec<_>>().join("\n")
            ),
            evidence: evidence.join("\n"),
            scheme: first.scheme.clone(),
            host: first.host.clone(),
            path: request.path.clone(),
            location: None,
            check: None,
            hidden: false,
            also_at: Vec::new(),
        };
        let generation = session.scanner.clear_generation();
        let id = match session.scanner.listed_request(&finding).await {
            None => session.list_finding(finding, generation).await,
            // One that was stopped has seen less than the one before it.
            Some(listed) if !to_the_end && session.store.contains(listed).await => None,
            Some(listed) => {
                let scanner = &session.scanner;
                scanner.replace_listed(finding, listed, generation).await
            }
        };
        session.schedule_state_persist();
        id
    }
}

/// Says what a run would send, or runs it and comes back with what it found.
pub async fn guess(
    State(state): State<Arc<AppState>>,
    allowed: Allowed,
    headers: HeaderMap,
    Json(asked): Json<GuessParameters>,
) -> Response {
    match guessed(state, &allowed, &headers, asked).await {
        Ok(answer) => Json(answer).into_response(),
        Err(response) => response,
    }
}

async fn guessed(
    state: Arc<AppState>,
    allowed: &Allowed,
    headers: &HeaderMap,
    asked: GuessParameters,
) -> Result<Value, Response> {
    let session = state.session_context_for_id(asked.session_id).await;
    let session = session.map_err(|error| session_load_error(error).into_response())?;
    let refused = |why: String| (StatusCode::BAD_REQUEST, why).into_response();
    let plan = asked.plan(&session, &state).await.map_err(refused)?;
    let request = &plan.request.request;
    let mut answer = serde_json::json!({
        "session_id": session.id(),
        "number": plan.number,
        "method": request.method,
        "host": plan.place,
        "path": request.path,
        "in": plan.part,
        "names": plan.names(),
    });
    if asked.preview {
        answer["preview"] = true.into();
        answer["of_the_session"] = plan.of_the_session.into();
        answer["usual"] = plan.usual().into();
        answer["planned"] = plan.sends().into();
        return Ok(answer);
    }
    let changed = |why| (StatusCode::CONFLICT, why).into_response();
    is_as_allowed(allowed, || plan.reads()).map_err(changed)?;
    wait_for(state, session, headers, PARAMS_NOTE, |sender| async move {
        let (sign_in, place) = (&plan.sign_in, &plan.place);
        let (request, is_signed_out) = (&plan.request, plan.is_signed_out);
        let asker = Asker::new(sender, sign_in, place, request, is_signed_out, plan.sends());
        let outcome = serde_json::json!(Run::go(asker, plan).await?);
        for (name, value) in outcome.as_object().into_iter().flatten() {
            answer[name] = value.clone();
        }
        Ok(answer)
    })
    .await
}

#[cfg(test)]
#[path = "params_tests.rs"]
mod tests;
