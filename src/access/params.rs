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

use self::lists::List;
use super::{
    around::RULE,
    cache::{asks_for_a_fresh_one, shows_a_cache},
    ended_early, has_random_name,
    inputs::{
        a_second, can_lock, has_to_come_again, is_secret, measure, secrets_in, to_send_again,
        warns, without, Answer, Asker, Ended, Secret, IT_ANSWERS, MOVES,
    },
    number_of,
    other_site::OF_A_BROWSER,
    random_name, session_load_error, wait_for, with_why,
};
use crate::{
    agent::acts::{is_as_allowed, Allowed},
    api::agent_token,
    at_once::AtOnceRequest,
    event_log::count_of,
    model::{HeaderRecord, TransactionRecord, PARAMS_NOTE},
    response_changes::text,
    scanner::{origin_is_same_site, ScannerFinding, Severity, AGENT_RULE_PREFIX, PARAMS},
    service_map::path_group,
    service_map_parameters::ParameterTally,
    session::SessionContext,
    sign_ins::{looks_signed_out, put_as},
    state::AppState,
};

mod lists;

/// The names, the likeliest first.
const LIST: &str = include_str!("params.txt");
/// Many servers take no address of 8 KB.
const LONGEST_ADDRESS: usize = 6_000;
/// The bytes of the headers in one request: many servers take a hundred of them.
const HEADERS: usize = 1_600;
/// Where a request has a long address of its own.
const LEAST_ROOM: usize = 1_000;
const LONGEST_NAME: usize = 40;
/// What a shorter name counts as: a server can take so many names and no more, and
/// `fit` finds that with names of this length.
const SHORTEST_NAME: usize = 9;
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
/// And for a header that comes back, to see whether a cache gives it to others.
const FOR_THE_CACHE: usize = 3;
/// How often one address is asked for until a cache has it: some keep only what was asked
/// for a few times, and several can answer in turn. Then so many others are asked for.
const UNTIL_IT_IS_KEPT: usize = 6;
const OTHER_ADDRESSES: usize = 4;
const BEFORE_A_GUESS: usize = UNTIL_IT_IS_KEPT + 2 * OTHER_ADDRESSES;
const ONE_ANSWER: &str = "a cache gives one answer whatever names the address has";
/// How often a page may become another one within one group.
const MOST_MOVES: usize = 2;
/// How often a name has to do the same. A page with two looks by chance showed
/// one for the name and the other beside it three times in a row.
const ROUNDS: usize = 5;
/// How often the request as it is goes out before it is the names that a page
/// changes with.
const HOLDS: usize = 8;

/// Names that an app can compare with one of the values of `ON`, by which a value
/// of its own does nothing.
const FLAGS: [&str; 32] = [
    "admin",
    "all",
    "beta",
    "debug",
    "debug_mode",
    "details",
    "dev",
    "dev_mode",
    "developer",
    "draft",
    "explain",
    "full",
    "hidden",
    "include_deleted",
    "internal",
    "isAdmin",
    "is_admin",
    "preview",
    "raw",
    "sandbox",
    "show_all",
    "show_deleted",
    "show_hidden",
    "staff",
    "staging",
    "superuser",
    "test",
    "test_mode",
    "testing",
    "trace",
    "unpublished",
    "verbose",
];
const ON: [&str; 2] = ["1", "true"];

/// Words of names that make some old apps do it, whatever the value is.
pub(super) const ACTS: [&str; 48] = [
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

/// A value that was sent, and the name that it had: in an address, in a field of a
/// form, or in JSON that repeats what came, which can stand in an attribute or in a
/// text of a script.
const VALUE: &str = r"7(?:-|%(?:25)*2d|\\+u002d|&#(?:0*45|x0*2d);)k[0-9a-f]{15}";
const NAME: &str = r"(?:[0-9a-z_.-]|\\+u002d){1,60}";
const IS: &str = r"(?:=|%(?:25)*3d|\\+u003d|&(?:#0*61|#x0*3d|equals);)";
/// What an address begins its names with, and what stands before each other one.
const STARTS: &str = r"(?:\?|%(?:25)*3f)";
const AND: &str = r"(?:&(?:amp|#0*38|#x0*26);|&|%(?:25)*26|\\+u0026)(?:amp;)*";

fn pattern(text: String) -> Regex {
    Regex::new(&format!("(?i){text}")).expect("valid")
}
static VALUES: LazyLock<Regex> = LazyLock::new(|| pattern(VALUE.to_string()));
/// The names and values that stand in a row in an address, up to where the page cuts
/// it, or with the first sign, and the sign and the name that come behind them.
static IN_A_ROW: LazyLock<Regex> = LazyLock::new(|| {
    let pair = format!("{NAME}{IS}{VALUE}");
    let part = format!("(?:{IS}(?:7(?:-(?:k[0-9a-f]{{0,14}})?)?)?)?");
    let cut = r"(?:…|\.\.\.|&hellip;|&#8230;)";
    pattern(format!(
        "(?:({STARTS})|{AND}){pair}(?:{AND}{pair})*\
         (?:(?:{AND}(?:{NAME}(?:{part}|{IS}(?:1|tr?u?)))?)?{cut}|({AND})({NAME}{part})?)?\
         |(?:{STARTS}|{AND})(?:a|aa[0-9a-f]{{0,7}}{part})?{cut}"
    ))
});
/// The flags in an address. `Plan::with` has a name with a value of its own on
/// each side of them.
static ON_IN_A_ROW: LazyLock<Regex> = LazyLock::new(|| {
    let (flags, on) = (FLAGS.join("|"), ON.join("|"));
    pattern(format!(
        r"{AND}(?:{flags}|[a-z_]{{2}}[0-9a-f]{{4,}}){IS}(?:{on})\b"
    ))
});
/// All others.
static SENT: LazyLock<Regex> = LazyLock::new(|| {
    let quote = r#"(?:\\*"|&quot;|&#0*34;|&#x0*22;)"#;
    let member = format!(r"{quote}{NAME}{quote}\s*:\s*{quote}{VALUE}{quote}");
    let field = format!(r"\s*<input\b[^<>]*{VALUE}[^<>]*>");
    pattern(format!(r",\s*{member}|{member}\s*,?|{field}|{VALUE}"))
});

/// A text without what was sent, such as `SENT`.
pub(super) fn without_sent(text: &str, sent: &Regex) -> String {
    let without = |it: &Captures| {
        let Some(and) = it.get(2) else {
            return String::new();
        };
        let name = it.get(3).map_or("", |it| it.as_str());
        let goes_on = |it: char| it.is_alphanumeric() || "%=&[+/\\".contains(it);
        match &text[it.get(3).unwrap_or(and).end()..] {
            // `&quot;`: the address ends here.
            rest if rest.starts_with(';') => format!("{}{name}", and.as_str()),
            // A name of the request itself, where a page sorts them.
            rest if rest.starts_with(goes_on) => {
                format!("{}{name}", it.get(1).unwrap_or(and).as_str())
            }
            // The page cut the name.
            _ => String::new(),
        }
    };
    let text = ON_IN_A_ROW.replace_all(text, "");
    let text = IN_A_ROW.replace_all(&text, without);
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
    /// The person knows that each request has a password, a PIN or a code, by which an
    /// account can lock.
    #[serde(default)]
    pub can_lock: bool,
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

/// Whether a name of the session is one to guess: what an old app does by a name is not
/// asked for.
fn is_a_name(name: &str) -> bool {
    is_a_word(name) && !is_secret(name, "") && !acts(name)
}

/// Whether a key of JSON is the name of a field: it can be an ID or somebody's address.
fn is_a_word(name: &str) -> bool {
    let is_id = |it: String| it.starts_with('{');
    name.len() <= LONGEST_NAME
        && name.starts_with(|it: char| it.is_ascii_alphabetic() || it == '_')
        && name
            .bytes()
            .all(|it| it.is_ascii_alphanumeric() || b"_.-".contains(&it))
        && !path_group(name).is_some_and(is_id)
}

/// What the requests and the JSON answers of a session have.
#[derive(Default)]
struct Seen {
    tally: ParameterTally,
    /// The fields of the answers, by the number of endpoints that have them.
    fields: HashMap<String, usize>,
}

/// The names that the site of a request has anywhere, the most common first, those that
/// this endpoint is known to take, and the queries that it got.
async fn of_the_session(
    session: &SessionContext,
    captured: &TransactionRecord,
) -> (Vec<String>, HashSet<String>, Vec<String>) {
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
    let (mut endpoints, mut queries) = (HashSet::new(), Vec::new());
    let names = |query: &str| {
        let pairs = url::form_urlencoded::parse(query.as_bytes());
        pairs.map(|(name, _)| name.into_owned()).collect::<Vec<_>>()
    };
    known.extend(names(&parts(captured).1));
    for (id, (endpoint, query)) in rows.into_iter().rev().flatten() {
        if endpoint == this {
            known.extend(names(&query));
            queries.push(query.clone());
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
    let names = names.filter(|it| is_a_name(it)).collect();
    (names, known, queries)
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
    /// Those of `FLAGS` that no request to it had.
    flags: Vec<&'static str>,
    /// How many of the names, from the first, the session has.
    of_the_session: usize,
    /// The values of the query that are a list of fields.
    lists: Vec<List>,
    /// What it has that a server counts the wrong ones of, and what it got with that.
    secrets: Vec<Secret>,
    captured: Option<Answer>,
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
        let (captured, place, sign_in, mut request) =
            to_send_again(session, state, &self.request, false).await?;
        if !matches!(&*captured.method, "GET" | "HEAD") {
            let method = &captured.method;
            return Err(format!(
                "Only a GET or HEAD is guessed at: a {method} can change data each time."
            ));
        }
        // With `no-cache` the app would answer in the place of a cache that does not look at
        // the names, which would then keep a guess for others and not say so.
        let headers = &mut request.request.headers;
        headers.retain(|it| !asks_for_a_fresh_one(it));
        // Basic, or a PIN in a header, goes out with each name.
        let (secrets, values) = secrets_in(session, &captured, &request.request).await?;
        let mut names: Vec<String> = Vec::new();
        let mut of_the_session = 0;
        let (mut flags, mut lists) = (Vec::new(), Vec::new());
        match self.part {
            Part::Query => {
                let (own, mut known, queries) = self::of_the_session(session, &captured).await;
                lists = lists::lists(&request.request.path, &values, &captured, &queries);
                flags.extend(FLAGS.into_iter().filter(|it| !known.contains(*it)));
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
            flags,
            of_the_session,
            lists,
            captured: measure(&captured),
            secrets,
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

    /// The flags with each value, `debug=1`. A server takes one value of a name, so
    /// they go out apart from each other and from the names.
    fn flags(&self) -> impl Iterator<Item = Vec<String>> + '_ {
        let with = |on: &'static str| self.flags.iter().map(move |it| format!("{it}={on}"));
        let flags = ON.into_iter().map(move |on| with(on).collect::<Vec<_>>());
        flags.filter(|it| !it.is_empty())
    }

    /// The most requests that go out.
    pub(crate) fn sends(&self) -> usize {
        let for_the_cache = match self.part {
            Part::Query => BEFORE_A_GUESS,
            // Once more for whoever is signed out.
            Part::Headers => 2 * BEFORE_A_GUESS + NAMES_FOUND * FOR_THE_CACHE,
        };
        let for_lists: usize = self.lists.iter().map(List::sends).sum();
        let for_names = 3 + self.for_the_names() + NAMES_FOUND * FOR_A_NAME;
        FIRST + for_names + for_the_cache + for_lists
    }

    /// What the person has to know of the password in it.
    pub(crate) fn warns(&self) -> Option<String> {
        warns(&self.secrets, self.sends(), None)
    }

    /// The same, and what is tried in which list.
    pub(crate) fn tries(&self) -> Vec<String> {
        let lists = self.lists.iter().map(List::says);
        self.warns().into_iter().chain(lists).collect()
    }

    /// How many go out where no name does anything.
    fn usual(&self) -> usize {
        let for_the_cache = match &self.captured {
            Some(it) if cache_of(it).0 => UNTIL_IT_IS_KEPT,
            _ => 0,
        };
        let for_lists = self.lists.iter().map(List::usual).sum::<usize>();
        3 + for_the_cache + self.for_the_names() + for_lists
    }

    fn for_the_names(&self) -> usize {
        groups(&self.names, self.room()).len() + 2 * self.flags().count()
    }

    /// The request with these names, and each with its value. Two that no app has
    /// stand around them: a page that shows what it was sent shows one of the two
    /// as well, also when it cuts the end, shows the end alone, or sorts them.
    fn with(&self, names: &[String]) -> (AtOnceRequest, Vec<(String, String)>) {
        // A request for one name is as long as that for another, or a page that cuts
        // its address does so for one of them alone.
        let more = match names {
            [one] => LONGEST_NAME.saturating_sub(one.len()),
            _ => 0,
        };
        let around = [("a", 0), ("z", more)];
        let around = around.map(|(it, more)| [made_up(&it.repeat(SHORTEST_NAME + more))]);
        let [first, last] = &around;
        let pairs = [&first[..], names, last].concat().into_iter();
        let pair = |name: String| match name.split_once('=') {
            Some((name, on)) => (name.to_string(), on.to_string()),
            None => (name, value()),
        };
        let pairs: Vec<_> = pairs.map(pair).collect();
        let mut asks = self.request.clone();
        let request = &mut asks.request;
        let mut add = |pairs: &[(String, String)]| {
            let path = &mut request.path;
            let end = path.find('#').unwrap_or(path.len());
            let pairs: Vec<_> = pairs.iter().map(|(a, b)| format!("{a}={b}")).collect();
            let sign = if path[..end].contains('?') { "&" } else { "?" };
            path.insert_str(end, &format!("{sign}{}", pairs.join("&")));
        };
        match self.part {
            Part::Query => add(&pairs),
            Part::Headers => {
                // No cache gives the answer to a guess to anybody else.
                add(&[(random_name(), value())]);
                let header = |(name, value): &(String, String)| HeaderRecord {
                    name: name.clone(),
                    value: value.clone(),
                };
                request.headers.extend(pairs.iter().map(header));
            }
        }
        (asks, pairs)
    }
}

/// What a name costs in a request, with its value and the signs around it.
fn cost(name: &str) -> usize {
    name.len().max(SHORTEST_NAME) + 22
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
/// can cut the address that it shows right there. One for a flag is on as well.
fn made_up(name: &str) -> String {
    let (name, on) = name.split_at(name.find('=').unwrap_or(name.len()));
    let random = random_name();
    let rest = random[1..].chars().cycle();
    let begins = name.chars().take(2);
    let made_up = begins.chain(rest).take(name.len().max(6));
    made_up.chain(on.chars()).collect()
}

/// Whether this is one of the two that stand around the guesses in a request, or
/// that of the address.
pub(super) fn is_made_up(name: &str) -> bool {
    let rest = ["aa", "zz"].iter().find_map(|it| name.strip_prefix(it));
    let is_around = rest.is_some_and(|it| {
        it.len() + 2 >= SHORTEST_NAME && it.bytes().all(|it| it.is_ascii_hexdigit())
    });
    is_around || has_random_name(name)
}

// ── The run ──

/// What a name does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Does {
    Changes(Option<u16>),
    /// Its value stands there in the answer.
    ComesBack(String),
    /// These fields come where the list has it too.
    Takes(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Came {
    ComesBack,
    Changes,
    /// Nothing can be said. In doubt it is this one.
    Unclear,
}

/// What came of a name that was asked for alone.
#[derive(PartialEq, Eq)]
enum Alone {
    /// It is in `found` or `unclear`.
    Told,
    Nothing,
    /// The page is no longer the one that it is compared with.
    Moved,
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
    /// The row where a cache gave the same page to somebody who did not send it.
    #[serde(skip_serializing_if = "Option::is_none")]
    from_the_cache: Option<Uuid>,
    /// The finding of that.
    #[serde(skip_serializing_if = "Option::is_none")]
    finding: Option<Uuid>,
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

/// The names whose value stands in an answer more often than those of the two around
/// them, and where: a page that repeats its address, or all that it was sent, has
/// each of them as often.
fn come_back(record: &TransactionRecord, pairs: &[(String, String)]) -> Vec<(String, String)> {
    // By its random end, however the rest of it is written.
    let end = |value: &str| value[value.len().saturating_sub(15)..].to_ascii_lowercase();
    let mut found: Vec<(String, String)> = Vec::new();
    let (Some(response), [first, names @ .., last]) = (&record.response, pairs) else {
        return found;
    };
    let body = text(Some(response)).unwrap_or_default();
    let headers = response.headers.iter().map(|it| (&*it.name, &*it.value));
    for (place, text) in std::iter::once(("the page", &*body)).chain(headers) {
        let mut times: HashMap<String, usize> = HashMap::new();
        for value in VALUES.find_iter(text) {
            *times.entry(end(value.as_str())).or_default() += 1;
        }
        let times = |(_, value): &(String, String)| times.get(&end(value)).copied();
        let anyway = times(first).max(times(last));
        for pair in names.iter().filter(|it| times(it) > anyway) {
            if !found.iter().any(|(name, _)| *name == pair.0) {
                found.push((pair.0.clone(), place.to_string()));
            }
        }
    }
    found
}

/// Whether an answer shows a cache, and whether it came out of it.
fn cache_of(answer: &TransactionRecord) -> (bool, bool) {
    let response = answer.response.as_ref();
    response.map_or((false, false), shows_a_cache)
}

// ── A page that changes by itself ──

type Pieces = HashSet<String>;
/// The pieces that an answer has and no other had, by true, and those that it
/// lacks and each other had.
type News = HashSet<(bool, String)>;

/// A body without what was sent, cut where a tag, a line or a part of JSON ends.
pub(super) fn cut(body: &str, sent: &Regex) -> Vec<String> {
    let body = without_sent(body, sent);
    let pieces = body.split(|it| "<>{}[],\r\n".contains(it)).map(str::trim);
    let pieces = pieces.filter(|it| !it.is_empty());
    pieces.map(str::to_string).collect()
}

/// A piece with all numbers as one, and so are long random words.
pub(super) fn flat(piece: &str) -> String {
    static COUNTS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[0-9A-Za-z_-]{16,}|[0-9]+(?:[.:][0-9]+)*").expect("valid"));
    let plain = |it: &Captures| match it[0].bytes().any(|it| it.is_ascii_digit()) {
        true => "#".to_string(),
        false => it[0].to_string(),
    };
    COUNTS.replace_all(piece, plain).into_owned()
}

fn pieces(body: &str) -> Pieces {
    cut(body, &SENT).iter().map(|it| flat(it)).collect()
}

/// Whether less than half of what an answer had is left in another one.
pub(crate) fn is_another_page(was: &TransactionRecord, now: &TransactionRecord) -> bool {
    let of = |it: &TransactionRecord| pieces(&text(it.response.as_ref()).unwrap_or_default());
    let (steady, known) = (of(was), Pieces::new());
    !Still { steady, known }.learn(of(now))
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
pub(super) struct Still {
    /// Each answer without a name, or with made-up ones, had these.
    pub(super) steady: Pieces,
    /// At least one answer had these, and not because of a name.
    pub(super) known: Pieces,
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
    /// when it is another page, or less than half of it holds still.
    pub(super) fn learn(&mut self, pieces: Pieces) -> bool {
        let steady: Pieces = self.steady.intersection(&pieces).cloned().collect();
        if steady.len() * 2 < pieces.len().max(self.steady.len()) {
            return false;
        }
        self.steady = steady;
        self.known.extend(pieces);
        true
    }

    fn is_news(&self, (came, piece): &(bool, String)) -> bool {
        match came {
            true => !self.known.contains(piece),
            false => self.steady.contains(piece),
        }
    }

    pub(super) fn news(&self, pieces: Pieces) -> News {
        let gone = self.steady.difference(&pieces).cloned();
        let mut news: News = gone.map(|it| (false, it)).collect();
        news.extend(pieces.into_iter().map(|it| (true, it)));
        news.retain(|it| self.is_news(it));
        news
    }

    /// What two answers to the same names share. The rest changes by itself, but for
    /// a whole page that came in the place of this one.
    fn both(&mut self, one: &News, other: &News) -> News {
        let odd: Vec<_> = one.symmetric_difference(other).cloned().collect();
        let gone = odd.iter().filter(|(came, _)| !came).count();
        if gone * 2 <= self.steady.len() {
            for (came, piece) in odd {
                match came {
                    true => _ = self.known.insert(piece),
                    false => _ = self.steady.remove(&piece),
                }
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
    for _ in answers.len()..IF_IT_MOVES {
        let more = asker.send(&asks).await?;
        let more = more.ok_or_else(|| asker.unclear())?;
        // An error that comes now and then is not the page.
        if more.status == base.status {
            answers.push(more);
        }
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
    /// What the names that reacted last did to the body, empty where it holds
    /// still. None when it was the status.
    stirred: Option<News>,
    /// Whether names did something that none of them does alone.
    together: bool,
    /// Whether a cache was seen to tell addresses with other names apart.
    apart: bool,
    /// The bytes that the names of one request have.
    room: usize,
    found: Vec<(String, Does, Answer)>,
    /// The headers whose value a cache gave to somebody who did not send it: the answer
    /// to the one, and to the other.
    kept: Vec<(String, Answer, Answer)>,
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
                    says: format!("{}.", ended_early("", &why, asker.sent)),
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
            base,
            still,
            stirred: None,
            together: false,
            apart: false,
            found: Vec::new(),
            kept: Vec::new(),
            unclear: Vec::new(),
            unanswered: (0, String::new()),
            asked: 0,
        };
        let stopped = run.guess().await.err();
        let mut values = Vec::new();
        for (name, does, answer) in &run.found {
            let mut says = run.says(name, does);
            let session = &run.asker.sender.session;
            let kept = run.kept.iter().find(|it| it.0 == *name);
            let request = kept.map_or(answer.id, |(_, sent, _)| sent.id);
            let number = number_of(session, Some(request)).await;
            let from_the_cache = kept.map(|(_, _, given)| given.id);
            if from_the_cache.is_some() {
                let given = number_of(session, from_the_cache).await;
                let rows = number.zip(given).map_or(String::new(), |(sent, given)| {
                    format!(" (#{sent} with it, then #{given} without it)")
                });
                says += &format!(", and the cache gives that page to others{rows}");
            }
            values.push(Guessed {
                name: name.clone(),
                came: match does {
                    Does::Changes(_) | Does::Takes(_) => Came::Changes,
                    Does::ComesBack(_) => Came::ComesBack,
                },
                says,
                request: Some(request),
                number,
                from_the_cache,
                finding: None,
            });
        }
        let finding = run.write(&values, stopped.is_none()).await;
        let given = run.write_kept(&values, stopped.is_none()).await;
        for value in values.iter_mut().filter(|it| it.from_the_cache.is_some()) {
            value.finding = given;
        }
        values.extend(run.unclear.iter().map(|(name, why)| Guessed {
            name: name.clone(),
            came: Came::Unclear,
            says: why.clone(),
            request: None,
            number: None,
            from_the_cache: None,
            finding: None,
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
        let captured = self.asker.captured.iter();
        if captured.chain([&self.base]).any(|it| cache_of(it).0) {
            self.apart = self.tells_apart(&self.plan.request.clone()).await?;
        }
        self.fit().await?;
        self.look_in_lists().await?;
        for group in groups(&self.plan.names, self.room) {
            let count = group.len();
            self.look(group).await?;
            self.asked += count;
        }
        let flags: Vec<_> = self.plan.flags().collect();
        for mut flags in flags {
            let told = self.found.iter().map(|it| &it.0);
            let told: HashSet<_> = told.chain(self.unclear.iter().map(|it| &it.0)).collect();
            let name = |it: &str| it.split('=').next().unwrap_or_default().to_string();
            let told: HashSet<_> = told.into_iter().map(|it| name(it)).collect();
            flags.retain(|it| !told.contains(&name(it)));
            // A page can show each value that it was sent, and 1 is no value to tell
            // from others.
            let any: Vec<_> = flags.iter().map(|it| made_up(it)).collect();
            if !flags.is_empty() && self.refuses(&any).await?.is_none() {
                self.look(flags).await?;
            }
        }
        self.ask_the_cache().await
    }

    /// Whether the cache tells addresses with other names apart, for whoever asks as this
    /// request does. One that does not would give the answer to a guess to everybody, so it
    /// is asked before any goes out. Nothing shows it where the cache keeps none of these.
    async fn tells_apart(&mut self, asks: &AtOnceRequest) -> Result<bool, Ended> {
        let kept = self.elsewhere(asks);
        let mut is_kept = false;
        for at in 0..UNTIL_IT_IS_KEPT {
            if at == 1 {
                // `Age: 0` does not say that it was kept.
                a_second().await;
            }
            is_kept = self.is_from_the_cache(&kept).await?;
            if is_kept {
                break;
            }
        }
        if !is_kept {
            return Ok(false);
        }
        // One new address says little: it can have come to a cache that has nothing yet.
        for _ in 0..OTHER_ADDRESSES {
            if self.is_from_the_cache(&self.elsewhere(asks)).await? {
                return Err(ONE_ANSWER.to_string());
            }
            if !self.is_from_the_cache(&kept).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The request at an address that nobody asked for before.
    fn elsewhere(&self, asks: &AtOnceRequest) -> AtOnceRequest {
        let mut asks = asks.clone();
        asks.request.path = self.plan.with(&[]).0.request.path;
        asks
    }

    async fn is_from_the_cache(&mut self, asks: &AtOnceRequest) -> Result<bool, Ended> {
        let answer = self.asker.send(asks).await?;
        Ok(answer.is_some_and(|it| cache_of(&it).1))
    }

    /// Whether a cache gives a page with the value of a header to others. The header goes to
    /// an address that nobody else asks for, as each guess does, and then the same address
    /// is asked for without it, signed out and by what every browser sends alone: a value that
    /// comes back there was kept for others.
    async fn ask_the_cache(&mut self) -> Result<(), Ended> {
        let captured = self.asker.captured.iter();
        let is_there = captured.chain([&self.base]).any(|it| cache_of(it).0);
        let back = |(name, does, answer): &(String, Does, Answer)| {
            let is_one = matches!(does, Does::ComesBack(_)) && (is_there || cache_of(answer).0);
            (self.plan.part == Part::Headers && is_one).then(|| name.clone())
        };
        let names: Vec<_> = self.found.iter().filter_map(back).collect();
        if names.is_empty() {
            return Ok(());
        }
        let own = self.plan.request.clone();
        let mut others = own.clone();
        let (sender, place) = (&self.asker.sender, &self.plan.place);
        let request = &mut others.request;
        put_as(&sender.state, &sender.session, request, None, place).await?;
        // The app's own headers can name this device, and the cache can keep a page for each.
        request.headers.retain(|it| {
            let name = it.name.trim().to_ascii_lowercase();
            OF_A_BROWSER.contains(&&*name) || name.starts_with("sec-")
        });
        let is_one = others.request.headers == own.request.headers;
        // Many caches keep nothing of whoever has a session, so what they do for others has
        // not shown yet. Some pages are there for whoever has a session alone.
        let is_safe = match is_one {
            true => self.apart,
            false => self.tells_apart(&others).await?,
        };
        let who = [(&others, is_safe), (&own, self.apart && !is_one)];
        for name in names {
            for (who, _) in who.iter().filter(|it| it.1) {
                let (mut asks, pairs) = self.plan.with(std::slice::from_ref(&name));
                let headers = who.request.headers.iter().cloned();
                let old = ..own.request.headers.len();
                asks.request.headers.splice(old, headers);
                let has_it = |it: &Answer| come_back(it, &pairs).iter().any(|it| it.0 == name);
                let sent = self.asker.send(&asks).await?;
                let Some(sent) = sent.filter(has_it) else {
                    continue;
                };
                if cache_of(&sent).1 {
                    return Err(ONE_ANSWER.to_string());
                }
                // `Age: 0` does not say that it was kept.
                a_second().await;
                asks.request.headers.clone_from(&others.request.headers);
                let given = self.asker.send(&asks).await?;
                if let Some(given) = given.filter(|it| cache_of(it).1 && has_it(it)) {
                    self.kept.push((name.clone(), sent, given));
                }
                break;
            }
        }
        Ok(())
    }

    /// Asks for the page anew, as it is another one by now, or changes by itself.
    /// What was found by the old one has to show again.
    async fn renew(&mut self) -> Result<(), Ended> {
        let by_status = self.asker.by_status;
        // What stands in front can let nothing through any more, or answer 200 with a
        // page of its own. By that no name would do anything from here on.
        let renewed = match first(&mut self.asker, true).await {
            Ok((base, _)) if base.status != self.base.status => Err(format!(
                "{IT_ANSWERS} {} now",
                base.status.unwrap_or_default()
            )),
            Ok((base, Some(_))) if !self.is_like(&base).await => {
                Err("the request as it is gets another page now".to_string())
            }
            renewed => renewed,
        };
        // The same request had its page when the run began.
        let has_session = |it: &HeaderRecord| it.name.eq_ignore_ascii_case("cookie");
        let has_session = self.asker.request.request.headers.iter().any(has_session);
        let renewed = renewed.map_err(|why| match why.starts_with(IT_ANSWERS) && has_session {
            true => format!(
                "{} now: the app can have kept a name in your session, so sign in again",
                why.trim_end_matches(" now")
            ),
            false => why,
        });
        if renewed.is_err() {
            self.asker.by_status = by_status;
        }
        (self.base, self.still) = renewed?;
        let found = std::mem::take(&mut self.found).into_iter();
        let (again, sure): (Vec<_>, _) =
            found.partition(|it| it.1 == Does::Changes(self.base.status));
        self.found = sure;
        let mut ended = Ok(());
        for (name, _, _) in again {
            let told = self.found.len() + self.unclear.len();
            if ended.is_ok() {
                ended = self.confirm(&name, None, true).await.map(|_| ());
            }
            // It was told before, so it is not left out without a word.
            if self.found.len() + self.unclear.len() == told {
                self.unclear.push((name, MOVES.to_string()));
            }
        }
        ended
    }

    /// Whether an answer has at least half of the page.
    async fn is_like(&self, answer: &Answer) -> bool {
        match (pieces_of(&self.base).await, pieces_of(answer).await) {
            (Some(was), Some(now)) => was.intersection(&now).count() * 2 >= was.len(),
            _ => true,
        }
    }

    /// Takes the answer to made-up names for what the page does by itself. False when
    /// it is another page by now.
    async fn learn(&mut self, answer: &Answer) -> bool {
        match (&mut self.still, pieces_of(answer).await) {
            (Some(still), Some(pieces)) => still.learn(pieces),
            (still, _) => still.is_none(),
        }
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
        let (asks, pairs) = self.plan.with(names);
        let Some(answer) = self.asker.send(&asks).await? else {
            return Ok(None);
        };
        if cache_of(&answer).1 {
            // It would give the answer to a guess to others.
            return Err(ONE_ANSWER.to_string());
        }
        let went_out =
            |(name, value): &(String, String)| answer.request.header_value(name) == Some(value);
        if self.plan.part == Part::Headers && !pairs.iter().all(went_out) {
            self.asker.doubt = Some(RULE.to_string());
            return Ok(None);
        }
        let record = Arc::clone(&answer);
        // A long body takes a while to read.
        let back = tokio::task::spawn_blocking(move || come_back(&record, &pairs));
        let back = back.await.unwrap_or_default();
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
            let count = (room / cost("")).max(1);
            let one = |_| made_up(&"a".repeat(SHORTEST_NAME));
            (0..count).map(one).collect()
        };
        if self.refuses(&many(self.room)).await?.is_none() {
            return Ok(());
        }
        // One alone tells whether it is their number.
        if let Some(why) = self.refuses(&many(0)).await? {
            let asks = self.asker.request.clone();
            let now = self.asker.send(&asks).await?;
            if !self.moved(now).await? {
                // Or whether there is any: a page can show that it has a query.
                self.asker.request = self.plan.with(&many(0)).0;
                // The captured answer is that of the request without them.
                let captured = self.asker.captured.take();
                let first = first(&mut self.asker, false).await;
                self.asker.captured = captured;
                let (base, still) = first?;
                if base.status != self.base.status {
                    return Err(why);
                }
                (self.base, self.still) = (base, still);
                // Three, as one more would not show that it is their number after all.
                if self.refuses(&many(3 * cost(""))).await?.is_some() {
                    // Or the page did so by itself, each time that it was asked.
                    let odd = self.odd_one().await?;
                    if !self.moved(odd).await? {
                        return Err(why);
                    }
                }
            }
        }
        while let Some(why) = self.refuses(&many(self.room)).await? {
            if self.room < 2 * LONGEST_NAME {
                return Err(why);
            }
            self.room /= 2;
            // It answered one name, so it is a long address that gets no answer.
            self.asker.silent = 0;
        }
        Ok(())
    }

    /// Whether the page is another one by now than it is compared with, as this
    /// answer to the request as it is has it. Then it is compared anew.
    async fn moved(&mut self, answer: Option<Answer>) -> Result<bool, Ended> {
        let Some(answer) = answer else {
            return Ok(false);
        };
        if self.is_plain(&answer).await != Some(false) {
            return Ok(false);
        }
        self.renew().await?;
        if answer.status == self.base.status && self.is_plain(&answer).await == Some(false) {
            // It leads to another address each time.
            self.asker.by_status = None;
            return Err(MOVES.to_string());
        }
        Ok(true)
    }

    /// Why made-up names are answered in another way than none, if they are.
    async fn refuses(&mut self, names: &[String]) -> Result<Option<String>, Ended> {
        let Some((answer, _)) = self.ask(names).await? else {
            return Ok(Some(self.asker.unclear()));
        };
        Ok(match self.is_plain(&answer).await {
            Some(true) => {
                let holds = self.learn(&answer).await;
                // A page that lists the names has the known ones too.
                let body = text(answer.response.as_ref()).unwrap_or_default();
                let body = without_sent(&body, &SENT);
                if !holds || names.iter().any(|it| body.contains(&**it)) {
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
    async fn look(&mut self, mut names: Vec<String>) -> Result<(), Ended> {
        let (mut reacts, mut moved) = (None, 0);
        loop {
            let told = self.found.len() + self.unclear.len();
            if !self.halve(names.clone(), reacts, &mut moved).await? {
                return Ok(());
            }
            let is_told = |name: &String| {
                let found = self.found.iter().any(|it| it.0 == *name);
                found || self.unclear.iter().any(|it| it.0 == *name)
            };
            names.retain(|it| !is_told(it));
            // One can hide what another does.
            if names.is_empty() || !self.do_so_again(&names).await? {
                return Ok(());
            }
            reacts = Some(true);
            if self.found.len() + self.unclear.len() > told {
                continue;
            }
            // Each of them alone does nothing, unless it is the page.
            let odd = self.odd_one().await?;
            if !self.moved(odd).await? {
                self.together |= names.len() > 1;
                return Ok(());
            }
            moved += 1;
            if moved > MOST_MOVES {
                return Ok(());
            }
        }
    }

    /// Halves a group that does something until one name is left, and asks for that
    /// one. False when nothing is left to say of the group.
    async fn halve(
        &mut self,
        names: Vec<String>,
        reacts: Option<bool>,
        moved: &mut usize,
    ) -> Result<bool, Ended> {
        // Each with whether it reacts, once that is known: true by its own answer,
        // false as the other half of these does nothing.
        let mut left = vec![(names, reacts)];
        let mut any = false;
        while let Some((mut names, reacts)) = left.pop() {
            let is_sure = reacts.is_some_and(|its_own| its_own || names.len() > 1);
            if !is_sure && !self.reacts(&mut names).await? {
                continue;
            }
            any = true;
            if let [name] = &*names {
                let same = self.stirred.take();
                if self.confirm(name, same, true).await? != Alone::Moved {
                    continue;
                }
                // The page is another one by now, such as a list with one more.
                names.extend(left.drain(..).rev().flat_map(|(names, _)| names));
                *moved += 1;
                if *moved > MOST_MOVES {
                    self.unanswered.0 += names.len();
                    self.unanswered.1 = MOVES.to_string();
                    return Ok(false);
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
        Ok(any)
    }

    /// Whether these names do something each time: one odd answer says nothing.
    async fn do_so_again(&mut self, names: &[String]) -> Result<bool, Ended> {
        for _ in 0..2 {
            let Some((answer, back)) = self.ask(names).await? else {
                return Ok(false);
            };
            let is_plain = self.is_plain(&answer).await != Some(false);
            if is_plain && back.is_empty() && self.news(&answer).await.is_empty() {
                return Ok(false);
            }
        }
        Ok(true)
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
                        self.stirred = None;
                        return Ok(true);
                    }
                    None => None,
                },
                Some((_, back)) => Some(back),
                None => None,
            };
            let Some(back) = back else {
                self.unanswered.0 += names.len();
                self.unanswered.1 = self.asker.unclear();
                names.clear();
                break;
            };
            self.stirred = None;
            let back: Vec<_> = back.into_iter().map(|(name, _)| name).collect();
            // Another one of these can have brought them back, as `debug` does. It is
            // found by halves.
            if back.len() > 1 && back.len() < names.len() {
                let given = self.ask(&back).await?;
                if given.is_none_or(|(_, again)| again.len() < back.len()) {
                    return Ok(true);
                }
            }
            let count = names.len();
            for name in back {
                if self.confirm(&name, None, false).await? == Alone::Told {
                    names.retain(|it| *it != name);
                }
            }
            if names.len() == count {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Asks for one name again and again, each time with a made-up one beside it.
    /// `same` is what `stirred` has of the names that it was one of, and `did` whether
    /// it has done something alone.
    async fn confirm(
        &mut self,
        name: &str,
        mut same: Option<News>,
        did: bool,
    ) -> Result<Alone, Ended> {
        self.asker.doubt = None;
        // What it did, how often, and the first answer that shows it.
        let mut shown: Vec<(Does, usize, Answer)> = Vec::new();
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
            let (Some(its), Some(others)) = (its, others) else {
                return Ok(self.is_unclear(name));
            };
            let mut does = self.does(&its).await;
            // What comes back is its value, whatever the page is by now.
            let is_its_own = matches!(does, Some(Does::ComesBack(_)));
            match self.does(&others).await {
                Some(Does::Changes(_)) if !is_its_own => return Ok(Alone::Moved),
                Some(Does::ComesBack(_)) => does = None,
                None if moves && does.is_none() => {
                    if !self.learn(&others.0).await {
                        return Ok(Alone::Moved);
                    }
                    let news = self.news(&its.0).await;
                    let Some(still) = &mut self.still else {
                        return Ok(Alone::Nothing);
                    };
                    let mut now = match &same {
                        Some(same) => still.both(same, &news),
                        None => news,
                    };
                    now.retain(|it| still.is_news(it) && !(it.0 && shows(&it.1, name)));
                    if now.is_empty() {
                        return Ok(Alone::Nothing);
                    }
                    same = Some(now);
                    does = Some(Does::Changes(self.base.status));
                }
                _ => {}
            }
            // An answer that cannot be compared.
            if does.is_none() && self.asker.doubt.is_some() {
                return Ok(self.is_unclear(name));
            }
            match (does, &mut shown) {
                (None, shown) if shown.is_empty() && !did => return Ok(Alone::Nothing),
                (None, _) => {}
                (Some(does), shown) => match shown.iter_mut().find(|it| it.0 == does) {
                    Some(it) => it.1 += 1,
                    None => shown.push((does, 1, its.0)),
                },
            }
        }
        shown.sort_by_key(|it| it.1);
        match shown.pop() {
            Some((does, ROUNDS, answer)) => {
                self.found.push((name.to_string(), does, answer));
                Ok(Alone::Told)
            }
            Some((_, 2.., _)) => {
                let odd = self.odd_one().await?;
                Ok(odd.map_or_else(|| self.is_unclear(name), |_| Alone::Moved))
            }
            // Once is by chance.
            _ => Ok(Alone::Nothing),
        }
    }

    fn is_unclear(&mut self, name: &str) -> Alone {
        let why = self.asker.unclear();
        self.unclear.push((name.to_string(), why));
        Alone::Told
    }

    /// An answer to the request as it is that is not the one that it had, where one
    /// of a few is.
    async fn odd_one(&mut self) -> Result<Option<Answer>, Ended> {
        let asks = self.asker.request.clone();
        for _ in 0..HOLDS {
            if let Some(answer) = self.asker.send(&asks).await? {
                if self.is_plain(&answer).await == Some(false) {
                    return Ok(Some(answer));
                }
            }
        }
        Ok(None)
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
            Does::Takes(fields) => {
                let (list, name) = name.split_once('=').unwrap_or_default();
                format!("{list} also takes {name}: {fields}")
            }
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
        if let Some(why) = stopped {
            let done = match self.asked == 0 && found == 0 {
                true => String::new(),
                false => format!("{} of {names}", self.asked),
            };
            says.push(ended_early(&done, &why, self.asker.sent));
        }
        match found {
            0 if !says.is_empty() => {}
            0 => {
                let refusal = self.asker.refusal(&self.base);
                says.push(refusal.unwrap_or_else(|| "Nothing found".to_string()));
            }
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
        let of = |it: &Guessed| match it.number {
            Some(number) if it.from_the_cache.is_none() => format!("{} (#{number})", it.says),
            _ => it.says.clone(),
        };
        let (title, what) = match self.plan.part {
            Part::Query => ("Parameters that nothing shows", "parameters"),
            Part::Headers => ("Headers that nothing shows", "headers"),
        };
        let evidence: Vec<_> = self.found.iter().map(|(name, _, _)| &**name).collect();
        let detail = format!(
            "takes {what} that no request to it had:\n{}",
            values.iter().map(of).collect::<Vec<_>>().join("\n")
        );
        let evidence = evidence.join("\n");
        self.list(first, Severity::Info, title, &detail, evidence, to_the_end)
            .await
    }

    /// The same for the pages that a cache gives to others.
    async fn write_kept(&self, values: &[Guessed], to_the_end: bool) -> Option<Uuid> {
        let (_, first, _) = self.kept.first()?;
        let says = values.iter().filter(|it| it.from_the_cache.is_some());
        let says: Vec<_> = says.map(|it| &*it.says).collect();
        let detail = format!(
            "gives others a page with what one request said in a header:\n{}\nBoth went to one \
             address with a random name in it. The second was signed out and without the header, \
             and the cache answered it with the value of the first. So whoever asks first can \
             put a value in the page that others then get.",
            says.join("\n")
        );
        let evidence = self.kept.iter().map(|(name, sent, _)| {
            let value = sent.request.header_value(name).unwrap_or_default();
            format!("{name}: {value}")
        });
        let evidence = evidence.collect::<Vec<_>>().join("\n");
        let title = "A cache gives what a header says to others";
        self.list(
            first,
            Severity::Medium,
            title,
            &detail,
            evidence,
            to_the_end,
        )
        .await
    }

    /// Lists a finding of the endpoint, in the place of the one with this title.
    async fn list(
        &self,
        first: &TransactionRecord,
        severity: Severity,
        title: &str,
        detail: &str,
        evidence: String,
        to_the_end: bool,
    ) -> Option<Uuid> {
        let session = &self.asker.sender.session;
        let request = &self.plan.request.request;
        let shown = without(&request.path, &self.plan.secrets);
        let path = shown.split(['?', '#']).next().unwrap_or_default();
        let finding = ScannerFinding {
            id: Uuid::new_v4(),
            record_id: first.id,
            found_at: Utc::now(),
            rule_id: format!("{AGENT_RULE_PREFIX}{PARAMS}"),
            severity,
            category: PARAMS.to_string(),
            title: title.to_string(),
            detail: format!("{} {path} {detail}", request.method),
            evidence,
            scheme: first.scheme.clone(),
            host: first.host.clone(),
            path: shown.clone(),
            location: None,
            check: None,
            steps: None,
            hidden: false,
            also_at: Vec::new(),
            digest: String::new(),
            edit: None,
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
        "sign_in": plan.sign_in,
        "method": request.method,
        "host": plan.place,
        "path": request.path,
        "in": plan.part,
        "names": plan.names(),
    });
    let (warns, tries) = (plan.warns(), plan.tries());
    if !tries.is_empty() {
        answer["tries"] = tries.into();
    }
    if asked.preview {
        answer["preview"] = true.into();
        answer["of_the_session"] = plan.of_the_session.into();
        answer["usual"] = plan.usual().into();
        answer["planned"] = plan.sends().into();
        answer["can_lock"] = warns.is_some().into();
        return Ok(answer);
    }
    // The agent asks by its card.
    let said_so = asked.can_lock || agent_token(headers).is_some();
    if let Some(why) = warns.filter(|_| !said_so) {
        return Err(refused(format!(
            "{why} Confirm that it goes out again and again."
        )));
    }
    let changed = |why| (StatusCode::CONFLICT, why).into_response();
    is_as_allowed(allowed, || plan.reads()).map_err(changed)?;
    wait_for(state, session, headers, PARAMS_NOTE, |sender| async move {
        let (sign_in, place) = (&plan.sign_in, &plan.place);
        let (request, is_signed_out) = (&plan.request, plan.is_signed_out);
        let mut asker = Asker::new(sender, sign_in, place, request, is_signed_out, plan.sends());
        (asker.captured, asker.can_lock) = (plan.captured.clone(), can_lock(&plan.secrets));
        asker.has_to_come_again = has_to_come_again(&plan.secrets);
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
pub(super) mod tests;
