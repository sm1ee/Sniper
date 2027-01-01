//! Check inputs: which value of one request makes the server stumble. A value
//! gets a sign that a database, a path, a template or a page reads as its own,
//! and beside it one that is as strange and does no harm there. It counts only
//! where the two are answered in two ways each time, and the harmless one as the
//! request itself or as a text that means nothing. In doubt nothing is written.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ops::Range,
    sync::{Arc, LazyLock},
    time::Duration,
};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use rand::Rng;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{from_str, Deserializer, Value};
use uuid::Uuid;

use super::{
    around::RULE,
    ended_early, has_random_name, is_conditional, named, number_of, other_site,
    params::{is_made_up, without_sent},
    plan::only_reads,
    random_name, session_load_error, token,
    verdict::{in_body, is_time_spent, visible, SIGNED_OUT},
    wait_for, with_newer, with_why, Sender, STOPPED,
};
use crate::{
    agent::{
        acts::{is_as_allowed, Allowed},
        hidden::{tells, Use},
    },
    api::{agent_token, version_to_send_again},
    at_once::AtOnceRequest,
    event_log::count_of,
    graphql,
    model::{
        percent_encode, BodyEncoding, EditableRequest, TrafficKind, TransactionRecord, INPUTS_NOTE,
        PARAMS_NOTE,
    },
    recheck::{self, FindingCheck, Shows},
    response_changes::{compare, is_random, members, text, Change, Stopped},
    scanner::{
        is_proved_by_inputs, percent_decode, returned_input, ScannerFinding, Severity,
        AGENT_RULE_PREFIX, INPUTS, OPEN_REDIRECT,
    },
    scope::is_host_in_scope,
    service_map::path_group,
    service_map_auth::names_a_session,
    session::SessionContext,
    sign_ins::{self, is_against_forgery, looks_signed_out, place_of, signs_in_on, Taken},
    state::AppState,
};

mod accounts;
mod addresses;
mod entities;
mod moves;
mod operators;
mod reaches;
mod xml;

use accounts::{came_again, refuses, text_without, Accounts};
pub(super) use accounts::{can_lock, has_to_come_again, measure, secrets_in, warns};
pub(crate) use accounts::{
    hide, is_of_an_account, password_fields, secrets_to_hide, to_hide, without, PasswordFields,
    Secret, Sought,
};
pub(crate) use addresses::LOOK_AGAIN;
use entities::{Came as OfEntities, Entities};
use moves::Moves;
use operators::{MOST_FOR_AN_OPERATOR, WRONG};
use reaches::Reach;
pub(crate) use reaches::{leads_to_made_up_site, site_led_to};

const MOST_VALUES: usize = 10;
/// The most requests for the signs in one value, with the one of `IN_A_ROW`.
const MOST_FOR_A_VALUE: usize = 18;
/// The request as it is, twice first and once last.
const AS_IT_IS: usize = 3;
/// And so often more where these show that the page changes by itself.
const IF_IT_MOVES: usize = 3;
/// How long the second of them waits for: a page that shows its time in whole seconds
/// has another one by then, and what differs between these two changes by itself.
const A_SECOND: Duration = Duration::from_millis(1_100);
/// How often a sign has to be answered in the same way.
const ROUNDS: usize = 3;
/// The requests in a row without an answer that end a check.
const SILENT: usize = 3;
/// So many in a row with the same answer, which is not the one of the request as it is,
/// and that one goes out in between, once for a value: the server can have enough.
const IN_A_ROW: usize = 3;
/// So many changed ones in a row where a request can change data, names a user, or has a
/// password, a code or a key. Then the request as it is has to get its own answer, which
/// sets back what a server counts: many lock an account at three.
const WRONG_IN_A_ROW: usize = 2;
/// Of the answers to a value that a limit can have given, so many are asked for again.
const MOST_AGAIN: usize = 3;
/// How often the request as it is goes out at the end, when a value reacted and
/// so many of the requests that were counted are left.
const TURNS: usize = 8;
/// Of a request. A longer one holds a file, not values.
const LONGEST_BODY: usize = 256 * 1024;
const LONGEST_NAME: usize = 60;
const MOST_EVIDENCE: usize = 300;

const SIGNS: [(&str, &str); 3] = [
    ("'", "a quote"),
    ("\"", "a double quote"),
    ("\\", "a backslash"),
];

/// Where nothing was sent that an answer can have.
pub(super) static NOTHING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[^\\s\\S]").expect("valid"));

// A misspelled `preview` would send all of it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckInputs {
    pub session_id: Uuid,
    /// The request of History, by its id or its number.
    pub request: String,
    /// The person knows that each request of a POST, PUT, PATCH or DELETE can
    /// change data.
    #[serde(default)]
    pub can_change: bool,
    /// And that each has a password, a PIN or a code, by which an account can lock.
    #[serde(default)]
    pub can_lock: bool,
    /// Says what would go out, and sends nothing.
    #[serde(default)]
    pub preview: bool,
}

// ── The values ──

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Path,
    Query,
    Form,
    Json,
    Xml(xml::Place),
    /// A number of JSON, and a text of a form in parts or of GraphQL: it is read for what
    /// signs in, and nothing is tried in it.
    Raw,
}

/// A value of the request, and where it stands.
#[derive(Clone, Debug, PartialEq)]
struct Input {
    name: String,
    part: Part,
    /// In the path with its query, or in the body. In JSON between the quotes.
    at: Range<usize>,
    value: String,
}

impl Input {
    fn is_number(&self) -> bool {
        !self.value.is_empty() && self.value.bytes().all(|it| it.is_ascii_digit())
    }

    /// Those of its name: `imageUrl` has two.
    fn words(&self) -> impl Iterator<Item = String> {
        words(self.name.rsplit(['.', '/']).next().unwrap_or_default()).into_iter()
    }

    fn is_id(&self) -> bool {
        is_an_id(&self.value)
    }

    fn stands_in_the_body(&self) -> bool {
        !matches!(self.part, Part::Path | Part::Query)
    }

    /// The request with these texts before and after the value, which stays as
    /// it is written.
    fn put(&self, request: &AtOnceRequest, before: &str, after: &str) -> AtOnceRequest {
        let mut asks = request.clone();
        let text = self.text(&mut asks.request);
        text.insert_str(self.at.end, &self.written(after));
        text.insert_str(self.at.start, &self.written(before));
        asks.request.normalize_content_length();
        asks
    }

    fn written(&self, text: &str) -> String {
        match self.part {
            Part::Raw => text.to_string(),
            Part::Json => {
                let text = Value::from(text).to_string();
                text[1..text.len() - 1].to_string()
            }
            Part::Xml(place) => place.written(text),
            _ => percent_encode(text, |it| {
                it.is_ascii_alphanumeric() || b"-._~".contains(&it)
            }),
        }
    }

    /// The text that it stands in, with this in place of the value.
    fn within(&self, text: &str, value: &str) -> String {
        let (before, after) = (&text[..self.at.start], &text[self.at.end..]);
        format!("{before}{}{after}", self.written(value))
    }

    /// The request with this in place of the value.
    fn instead(&self, request: &EditableRequest, value: &str) -> EditableRequest {
        let mut request = request.clone();
        let text = self.text(&mut request);
        *text = self.within(text, value);
        request.normalize_content_length();
        request
    }

    fn only(&self, request: &AtOnceRequest, value: &str) -> AtOnceRequest {
        AtOnceRequest {
            request: self.instead(&request.request, value),
            ..request.clone()
        }
    }

    fn text<'a>(&self, request: &'a mut EditableRequest) -> &'a mut String {
        match self.part {
            Part::Path | Part::Query => &mut request.path,
            Part::Form | Part::Json | Part::Xml(_) | Part::Raw => &mut request.body,
        }
    }

    /// The requests where nothing reacts: three signs, a sum or a comment, two
    /// templates, a path and a page.
    fn usual(&self) -> usize {
        6 + usize::from(self.is_id()) + usize::from(self.can_come_back())
    }

    /// Whether the rule that judges a page knows its values.
    fn can_come_back(&self) -> bool {
        !matches!(self.part, Part::Path | Part::Xml(_))
    }
}

pub(super) fn is_an_id(text: &str) -> bool {
    path_group(text).is_some_and(|it| it.starts_with('{') && it.ends_with('}'))
}

/// A text cut at its signs, its digits and its humps: `userPW` and `OTPCode` are two
/// words each.
fn words(text: &str) -> Vec<String> {
    static HUMPS: LazyLock<[Regex; 2]> = LazyLock::new(|| {
        ["([a-z0-9])([A-Z])", "([A-Z])([A-Z][a-z])"].map(|it| Regex::new(it).expect("valid"))
    });
    let mut text = text.to_string();
    for hump in HUMPS.iter() {
        text = hump.replace_all(&text, "$1 $2").into_owned();
    }
    let words = text.split(|it: char| !it.is_ascii_alphabetic());
    let words = words.filter(|it| !it.is_empty());
    words.map(str::to_ascii_lowercase).collect()
}

/// What a request has for a check.
struct Values {
    /// Those that are worth one, each name once.
    inputs: Vec<Input>,
    /// The names of those that are left out.
    left_out: Vec<String>,
    /// And of those that get no sign as they stand where none is put.
    as_they_are: Vec<String>,
    /// What a server counts the wrong ones of.
    secrets: Vec<Secret>,
    signs_in: bool,
    /// Whether a few changed ones in a row can do harm.
    is_guarded: bool,
    /// Where a DTD goes in a body of XML.
    dtd: Option<xml::Dtd>,
    /// Those of `inputs` that nobody can tell from a password.
    unnamed: Vec<String>,
}

fn is_a_file(part: &str) -> bool {
    part.rsplit('.').next().is_some_and(|it| it.len() <= 5)
}

/// `fields` are those for a password in the page that it came from.
fn inputs(request: &EditableRequest, is_graphql: bool, fields: &HashSet<String>) -> Values {
    let mut found = Vec::new();
    let whole = request.path.split('#').next().unwrap_or_default();
    let (path, query) = whole.split_at(whole.find('?').unwrap_or(whole.len()));
    let grouped = path_group(path).unwrap_or_else(|| path.to_string());
    let (mut at, mut before) = (0, "");
    for (part, mut kind) in path.split('/').zip(grouped.split('/')) {
        // `/reset/MQ/c4x1ab-2c358e…/`, but not `/reset/page-4ed993c7….js`.
        if part == kind && is_random(part) && !is_a_file(part) && is_about_a_code(&path[..at]) {
            kind = "{token}";
        }
        if part != kind {
            found.push(Input {
                name: format!("{before}/{kind}").trim_matches('/').to_string(),
                part: Part::Path,
                at: at..at + part.len(),
                value: part.to_string(),
            });
        }
        (at, before) = (at + part.len() + 1, kind);
    }
    if !query.is_empty() {
        pairs(&query[1..], path.len() + 1, Part::Query, &mut found);
    }
    let body = &request.body;
    let is_text = request.body_encoding == BodyEncoding::Utf8 && body.len() <= LONGEST_BODY;
    // Into a `Value`: that parse ends at 128 levels, and `strings` calls itself
    // for each of them.
    let is_json = is_text && from_str::<Value>(body).is_ok();
    let is_other = !request.has_form_body() && !request.has_json_body();
    let xml = (is_other && body.len() <= LONGEST_BODY).then(|| xml::read(request));
    let (mut paths, mut asks_for, mut no_xml) = (HashMap::new(), String::new(), None);
    let mut dtd = None;
    let xml = xml.flatten().and_then(|it| {
        it.map_err(|why| no_xml = Some(format!("the XML body ({why})")))
            .ok()
    });
    let (is_xml, mut others, mut unnamed) = (xml.is_some(), Vec::new(), HashSet::new());
    if let Some(xml) = xml {
        let first = found.len();
        others = xml.others;
        others.iter_mut().for_each(|(at, _)| *at += first);
        found.extend(xml.found);
        (paths, asks_for, dtd) = (xml.shown, xml.asks_for, xml.dtd);
        unnamed = xml.unnamed;
        no_xml = dtd
            .is_none()
            .then(|| "the XML body (it has a DTD of its own)".to_string());
    } else if !is_text {
    } else if request.has_form_body() {
        pairs(body, 0, Part::Form, &mut found);
    } else if request.has_json_body() && is_json {
        strings(body, "", body.trim(), &mut found);
    } else {
        let raw = |it| Input {
            part: Part::Raw,
            ..it
        };
        found.extend(read(body, true).into_iter().map(raw));
    }
    let writes = !matches!(&*request.method, "GET" | "HEAD");
    let is_a_user = |it: &Input| {
        let name = own_name(it, is_xml).to_ascii_lowercase();
        // `login_username` too.
        matches!(&*name, "u" | "user") || name.ends_with("username")
    };
    let mut given = Given::of(&found);
    if is_text && !is_json {
        // A query can be all of the body, with the variables in the address.
        gives(body, &mut given.names);
    }
    // Each value under each name that it can have.
    let others = others.into_iter().map(|(at, name)| {
        let input = found[at].clone();
        (at, Input { name, ..input })
    });
    let others: Vec<_> = others.collect();
    let all = found.iter().chain(others.iter().map(|(_, it)| it));
    let has_user = all.flat_map(|it| given.named(it)).any(|it| is_a_user(&it));
    // What the document asks for says as much as the address.
    let whole = format!("{path}/{asks_for}");
    let accounts = Accounts {
        path: &whole,
        writes,
        has_user,
        is_graphql,
        is_xml,
        fields,
        given: &given,
    };
    let is_named_so = |it: Cow<Input>| {
        let is_of_a_code =
            is_a_code_or_key(&it.name) || is_about_a_code(&whole) && can_be_a_code(&it.name);
        // As the report writes it: in JSON `key` and `code` are names of much else.
        let is_typed = matches!(it.part, Part::Query | Part::Form);
        !accounts.held(&it, accounts::DEEP).is_empty()
            || it.part != Part::Path && (is_of_a_code || tells(&it.name, &it.value, is_typed))
            || is_secret(&it.name, &it.value)
    };
    let is_named_so = |it: &Input| given.named(it).any(is_named_so);
    // `<password id="1">` and `<field id="password">`: the name that tells a secret counts.
    let says = |it: &Input| {
        (
            !accounts.held(it, accounts::DEEP).is_empty(),
            is_named_so(it),
        )
    };
    for (at, other) in others {
        if says(&other) > says(&found[at]) {
            found[at] = other;
        }
    }
    let is_left_out = |it: &Input| is_named_so(it) || accounts.has_digits(it);
    // Each request to sign in is an attempt, whatever is wrong in it. A page to sign in
    // on is none. `{"method":"auth.login"}` is one at any address.
    let says_so =
        |it: Cow<Input>| operators::chooses(&it.name) && signs_in_on(&it.value.replace('.', "/"));
    let says_so = |it: &Input| given.named(it).any(says_so);
    // `signOn`, `getAccessToken` and `verifyOtp` are all that says what `arg1` is.
    let says_it_all = || {
        let words = words(&asks_for);
        signs_in_on(&words.join("-"))
            || words.iter().any(|it| signs_in_on(it))
            || is_secret(&asks_for, "")
            || is_about_a_code(&asks_for)
    };
    let by_its_name = signs_in_on(&asks_for)
        || is_a_password(&asks_for)
        || is_a_code_or_key(&asks_for)
        || !unnamed.is_empty() && says_it_all();
    let signs_in = (signs_in_on(path) || by_its_name || found.iter().any(says_so))
        && (writes || found.iter().any(is_left_out));
    let mut secrets = accounts.secrets(&request.headers, &found, signs_in);
    if is_xml {
        let in_body = found.iter().filter(|it| it.stands_in_the_body());
        let mut more = Vec::new();
        for it in in_body {
            let of_it = secrets.iter_mut();
            let of_it = of_it.filter(|its| its.name == it.name && its.value == it.value);
            for its in of_it {
                its.name = paths[&it.at.start].clone();
                // A report has the body as it was sent: `a&amp;b`.
                let text = &body[it.at.clone()];
                if text != it.value {
                    let mut its = its.clone();
                    its.value = text.to_string();
                    more.push(its);
                }
            }
        }
        secrets.extend(more);
    }
    if no_xml.is_some() {
        let in_xml = found
            .iter_mut()
            .filter(|it| matches!(it.part, Part::Xml(_)));
        in_xml.for_each(|it| it.part = Part::Raw);
    }
    found.retain(|it| {
        // The text of an operation is no value of it.
        let name = it.name.to_ascii_lowercase();
        let is_an_operation = is_graphql && it.part != Part::Path && !name.contains("variables");
        !name.is_empty() && !is_an_operation
    });
    let is_known = |it: &Input| it.part != Part::Raw || is_left_out(it);
    let (mut found, mut raw): (Vec<_>, Vec<_>) = found.into_iter().partition(is_known);
    // By where it stands in the body.
    let path_of = |it: &Input| {
        let path = paths.get(&it.at.start);
        path.filter(|_| it.stands_in_the_body())
    };
    let mut seen = HashSet::new();
    let mut is_new = |it: &Input| seen.insert(path_of(it).unwrap_or(&it.name).clone());
    found.retain(&mut is_new);
    // What stands in an element or in a part of a form: `encoding="UTF-8"` does not.
    let is_a_value = |it: &Input| is_json || body[..it.at.start].ends_with(['>', '\n']);
    raw.retain(|it| no_xml.is_none() && is_a_value(it) && is_new(it));
    let is_the_user =
        |it: &Input| it.part != Part::Path && given.named(it).any(|it| names_the_user(&it.name));
    let (found, left_out): (Vec<_>, Vec<_>) = found
        .into_iter()
        .partition(|it| !is_left_out(it) && (!signs_in || is_the_user(it)));
    let shown = |it: Input| Input {
        name: match path_of(&it) {
            Some(path) => path.clone(),
            None => it.name.chars().take(LONGEST_NAME).collect(),
        },
        ..it
    };
    let raw = raw.into_iter().map(|it| shown(it).name);
    let is_unnamed = |it: &&Input| {
        // Of a hash only the server has the text.
        let is_a_variable = is_graphql && it.name.contains("variables.");
        is_a_variable && given.named(it).nth(1).is_none()
            || it.stands_in_the_body() && unnamed.contains(&it.at.start)
    };
    let unnamed = found
        .iter()
        .filter(is_unnamed)
        .map(|it| shown(it.clone()).name);
    Values {
        unnamed: unnamed.collect(),
        is_guarded: writes || has_user || !secrets.is_empty(),
        inputs: found.into_iter().map(shown).collect(),
        left_out: left_out.into_iter().map(|it| shown(it).name).collect(),
        as_they_are: raw.chain(no_xml).collect(),
        secrets,
        signs_in,
        dtd,
    }
}

/// What the queries of GraphQL in a request give each variable to, whose own name is
/// anybody's choice.
#[derive(Default)]
struct Given {
    names: HashMap<String, Vec<String>>,
    /// The values that a query has for its variables itself, which stand in none of ours.
    defaults: Vec<Input>,
}

impl Given {
    fn of(found: &[Input]) -> Self {
        let mut given = Self::default();
        given.read(found, accounts::DEEP);
        given
    }

    fn read(&mut self, found: &[Input], deep: usize) {
        for it in found {
            // Some apps call the text of a query a document.
            if matches!(it.name.rsplit('.').next(), Some("query" | "document")) {
                gives(&it.value, &mut self.names);
                let defaults = graphql::defaults(&it.value).into_iter();
                self.defaults
                    .extend(defaults.map(|(variable, value)| Input {
                        name: format!("variables.{variable}"),
                        part: Part::Raw,
                        at: 0..0,
                        value: from_str(value).unwrap_or_else(|_| value.trim_matches('"').into()),
                    }));
            } else if deep > 0
                && ["query", "document"]
                    .iter()
                    .any(|name| it.value.contains(name))
            {
                self.read(&read(&it.value, false), deep - 1);
            }
        }
    }

    /// A value, and the same under the name of each thing that a query gives it to:
    /// `variables.p.raw` is `password.raw` too.
    fn named<'a>(&'a self, it: &'a Input) -> impl Iterator<Item = Cow<'a, Input>> {
        let (_, its) = it.name.split_once("variables.").unwrap_or_default();
        let (variable, rest) = its.split_at(its.find('.').unwrap_or(its.len()));
        let others = self.names.get(variable).into_iter().flatten();
        let others = others.map(move |to| {
            let name = format!("{to}{rest}");
            Cow::Owned(Input { name, ..it.clone() })
        });
        std::iter::once(Cow::Borrowed(it)).chain(others)
    }
}

/// Adds what a query gives each of its variables to.
fn gives(query: &str, names: &mut HashMap<String, Vec<String>>) {
    const MOST_NAMES: usize = 10;
    for (variable, to) in graphql::given(query) {
        let its = names.entry(variable.into()).or_default();
        if its.len() < MOST_NAMES && !its.iter().any(|it| it == to) {
            its.push(to.into());
        }
    }
}

/// The name that a value has by itself. In XML there is always more around it.
fn own_name(it: &Input, is_xml: bool) -> &str {
    let name = Some(&*it.name).filter(|_| is_xml && it.stands_in_the_body());
    let name = name.and_then(|it| it.rsplit('.').next());
    name.unwrap_or(&it.name)
}

/// Whether it signs in or is against forgery: a wrong password sixteen times
/// locks an account.
pub(super) fn is_secret(name: &str, value: &str) -> bool {
    // Under this name it is one by its form alone, which is that of a JWT.
    names_a_session("x", value)
        || holds_a_session(name)
        || is_against_forgery(name)
        || is_a_password(name)
}

/// Whether a value of this name holds a session: `sid`, `authToken`, `JSESSIONID`. Not
/// `login`, which is whose it is, nor `session_type`. The rule for cookies takes these
/// too, since no cookie has a user name that somebody typed.
fn holds_a_session(name: &str) -> bool {
    const SAY_NO_MORE: [&str; 18] = [
        "count", "date", "email", "kind", "lang", "language", "locale", "login", "mail", "method",
        "mode", "name", "provider", "status", "time", "type", "user", "username",
    ];
    let words = words(name);
    let is_it = |it: &String| {
        matches!(&**it, "auth" | "jwt" | "sid" | "sso" | "token") || it.starts_with("sess")
    };
    let plain = name.to_ascii_lowercase();
    ["sessid", "sessionid", "wordpress_logged_in"]
        .iter()
        .any(|it| plain.contains(it))
        || words.iter().any(is_it) && !words.last().is_some_and(|it| SAY_NO_MORE.contains(&&**it))
}

fn is_a_password(name: &str) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        let text = "(?i)passw|passphrase|passhash|passord|pwd|pss?wd|contrase|mot_?de_?passe|kennwort|\
                    wachtwoord|mat_?khau|kata_?sandi|l[oö]senord|adgangskode|salasana|jelsz[oó]|\
                    geheimwort|has[lł]o$|[sş]ifre|пароль|비밀번호|비번|암호|패스워드|パスワード|暗証番号|密码|密碼|口令";
        Regex::new(text).expect("valid")
    });
    const NONE: [&str; 8] = [
        "bypass",
        "compass",
        "encompass",
        "overpass",
        "pwa",
        "surpass",
        "trespass",
        "underpass",
    ];
    let is_it = |it: &String| {
        // `mbpw`, `pwcheck` and `userpass`: no other word begins or ends so.
        let has_one = it.starts_with("pw") || it.ends_with("pw") || it.ends_with("pass");
        has_one && !NONE.contains(&&**it)
            || matches!(
                &**it,
                "clave"
                    | "geslo"
                    | "heslo"
                    | "lozinka"
                    | "mdp"
                    | "parola"
                    | "passe"
                    | "passkey"
                    | "psw"
                    | "sandi"
                    | "senha"
            )
    };
    // The object with this name has the user too.
    let last = name.rsplit(['.', '[']).next().unwrap_or_default();
    let is_last = |it: &String| matches!(&**it, "credential" | "credentials" | "pword");
    words(name).iter().any(is_it) || words(last).iter().any(is_last) || NAME.is_match(name)
}

/// The words for a code for one time, a PIN or a key.
const CODES: [&str; 17] = [
    "csc", "cvc", "cvn", "cvv", "mfa", "mnemonic", "mpin", "mtan", "passcode", "pin", "secret",
    "tan", "tancode", "tfa", "token", "tpin", "yzm",
];

/// `smsotp` and `otpvalue` are two too.
fn is_a_code(word: &str) -> bool {
    CODES.contains(&word) || word.starts_with("otp") || word.ends_with("otp")
}

/// Whether it names one of these: a few wrong ones use the code up or lock the account.
/// Not `code`, which is a country or a coupon as well. For Guess parameters such a name
/// is one to guess: no request had it.
pub(super) fn is_a_code_or_key(name: &str) -> bool {
    static CODE: LazyLock<Regex> = LazyLock::new(|| {
        let of = "verif[a-z]*|security|sms|login|auth(?:entication|orization)?|reset|recovery|\
                  backup|confirm[a-z]*|activation|(?:one|1)time|otp|[mt]fa|(?:^|[^n])cert[a-z]*";
        // `checkNo` is one of a bank.
        let of_a_code = "access|card|valid[a-z]*|unlock|check|mail|mobile|phone|pin|^v|^ver";
        let key = "access|activation|api|app|auth|encryption|licen[cs]e|login|master|priv|private|\
                   secret|service|signing|ssh|subscription|wallet";
        Regex::new(&format!(
            "(?:{of})(?:code|no|num|number|password)$|(?:{of_a_code})code$|(?:{key})key|\
             ^pin(?:no|num|number)$|^cv(?:code|no|num)$|(?:challenge|secret|security)answer|\
             (?:backup|recovery|secret|seed)phrase|2fa|twofactor|last(?:4|four)$|onaykodu|\
             認証番号|验证码|驗證碼|인증번호|인증코드|인증키|핀번호|보안코드|보안번호|확인코드"
        ))
        .expect("valid")
    });
    // `otp.code` is one, whatever part of the name says it.
    let plain: String = name.chars().filter(|it| it.is_alphanumeric()).collect();
    words(name).iter().any(|it| is_a_code(it)) || CODE.is_match(&plain.to_lowercase())
}

/// Whether a path is of such a code: `/otp/verify` with a `code`, `/verify-code/483920`,
/// `/security-question` with an `answer`.
fn is_about_a_code(path: &str) -> bool {
    let is_it = |it: &String| {
        let begins = ["activat", "reset", "securi", "verif"];
        is_a_code(it) || it == "cert" || begins.iter().any(|its| it.starts_with(its))
    };
    words(path).iter().any(is_it) || path.contains("2fa")
}

fn can_be_a_code(name: &str) -> bool {
    let last = words(name).pop().unwrap_or_default();
    matches!(
        &*last,
        "answer" | "code" | "key" | "no" | "num" | "number" | "value"
    )
}

/// Whether it is the name of whoever signs in: `userId`, `user[email]`, `mb_id`.
fn names_the_user(name: &str) -> bool {
    const WORDS: [&str; 32] = [
        "account",
        "acct",
        "address",
        "customer",
        "email",
        "handle",
        "id",
        "identifier",
        "identity",
        "j",
        "log",
        "login",
        "loginid",
        "logon",
        "mail",
        "mb",
        "mem",
        "member",
        "memberid",
        "mobile",
        "name",
        "nick",
        "nickname",
        "nm",
        "no",
        "number",
        "phone",
        "uid",
        "user",
        "userid",
        "username",
        "usr",
    ];
    let its = words(name.rsplit(['.', '[', '$', ':']).next().unwrap_or_default());
    !its.is_empty() && its.iter().all(|it| WORDS.contains(&&**it))
        || ["아이디", "이메일"].iter().any(|it| name.contains(it))
}

/// What a text has under names of its own: JSON in a form, a form in JSON, and with
/// `any` whatever else it is.
fn read(text: &str, any: bool) -> Vec<Input> {
    static NAMED: LazyLock<Regex> = LazyLock::new(|| {
        let text = r#"<(?:[\w-]+:)?([\w.-]+)(?:\s[^<>]*)?>([^<>]*[^<>\s][^<>]*)<|\bname="([^"]+)"[^\r\n]*\r?\n(?:[^\r\n]+\r?\n)*\r?\n([^\r\n]+)|([\w.-]+)["']?\s*[:=]\s*(?:"([^"]*)"|'([^']*)'|([\w.-]+))"#;
        Regex::new(text).expect("valid")
    });
    let mut found = Vec::new();
    let is_a_pair = |it: &str| it.contains('=') && !it.contains(char::is_whitespace);
    // A document in another one mostly begins on a line of its own.
    let begins = text.trim_start();
    if begins.starts_with(['{', '[']) && from_str::<Value>(text).is_ok() {
        strings(text, "", text.trim(), &mut found);
    } else if text.split('&').all(is_a_pair) {
        pairs(text, 0, Part::Form, &mut found);
    } else if any || begins.starts_with('<') {
        found.extend(NAMED.captures_iter(text).filter_map(|it| {
            let mut its = it.iter().skip(1).flatten();
            let (name, value) = (its.next()?.as_str(), its.next()?);
            Some(Input {
                name: name.to_string(),
                part: Part::Raw,
                at: value.range(),
                value: value.as_str().to_string(),
            })
        }));
    }
    found
}

/// The pairs of a form. `f[1][value]` has the name that `f[1][name]` gives it.
fn pairs(text: &str, from: usize, part: Part, found: &mut Vec<Input>) {
    let decoded = |text: &str| percent_decode(&text.replace('+', " "));
    let (mut at, first) = (from, found.len());
    for pair in text.split('&') {
        if let Some((name, value)) = pair.split_once('=') {
            let start = at + name.len() + 1;
            found.push(Input {
                name: decoded(name),
                part,
                at: start..start + value.len(),
                value: decoded(value),
            });
        }
        at += pair.len() + 1;
    }
    for at in first..found.len() {
        let Some(of) = found[at].name.strip_suffix("[value]") else {
            continue;
        };
        let (its, near) = (format!("{of}[name]"), at.saturating_sub(4).max(first));
        if let Some(it) = found[near..].iter().take(9).find(|it| it.name == its) {
            found[at].name = format!("{of}[{}]", it.value);
        }
    }
}

/// The texts and the numbers of a JSON body, which has parsed. Those of a list have its
/// name, and the value of `{"name":"pin","value":"4711"}` has the one beside it.
fn strings(body: &str, name: &str, value: &str, found: &mut Vec<Input>) {
    if value.starts_with(['{', '[']) {
        let members = members(value);
        let its_name = members.iter().find(|((key, _), _)| key == "name");
        let its_name = its_name.and_then(|(_, it)| from_str::<String>(it).ok());
        for ((key, _), inner) in members {
            let key = match &its_name {
                Some(name) if key == "value" => name.clone(),
                _ => key,
            };
            let name = match (name, &*key) {
                (_, "") => name.to_string(),
                ("", _) => key,
                _ => format!("{name}.{key}"),
            };
            strings(body, &name, inner, found);
        }
    } else if value.starts_with('"') {
        let start = value.as_ptr() as usize - body.as_ptr() as usize;
        found.push(Input {
            name: name.to_string(),
            part: Part::Json,
            at: start + 1..start + value.len() - 1,
            value: from_str(value).unwrap_or_default(),
        });
    } else if value.starts_with(|it: char| it == '-' || it.is_ascii_digit()) {
        let start = value.as_ptr() as usize - body.as_ptr() as usize;
        found.push(Input {
            name: name.to_string(),
            part: Part::Raw,
            at: start..start + value.len(),
            value: value.to_string(),
        });
    }
}

/// What a text has of GraphQL, also of several requests.
#[derive(Default)]
struct OfGraphql {
    queries: Vec<String>,
    /// What says which operation runs where no query does: its name, its hash and its ID.
    runs: Vec<String>,
    /// The variables of each, with where every byte of that stands.
    variables: Vec<(String, Vec<usize>)>,
    /// The variables that a query has a value for itself, and where that stands.
    defaults: Vec<(String, Range<usize>)>,
}

impl OfGraphql {
    /// In JSON, where the variables can be a text themselves, in an address and in a form.
    /// All of it can be a text in these too, which is read as `deep` as it says.
    fn of(text: &str, deep: usize) -> Self {
        const QUERY: usize = 0;
        const VARIABLES: usize = 1;
        const ID: usize = 4;
        static FIELD: LazyLock<Regex> = LazyLock::new(|| {
            // A server reads `"quer\u0079"` and `quer%79=` as the same name.
            let written = |names: &str, begins: &str, escape: &str| {
                let of_one = |name: &str| {
                    let letters = name.bytes().enumerate().map(|(at, it)| {
                        let begins = if at == 0 { begins } else { "" };
                        format!("(?:{begins}{}|{escape}(?i:{it:02x}))", char::from(it))
                    });
                    letters.collect::<String>()
                };
                let all: Vec<_> = names.split(' ').map(of_one).collect();
                format!("({})", all.join("|"))
            };
            let ids =
                "id doc_id docId queryId query_id documentId document_id query_hash queryHash";
            let names = [
                "query document",
                "variables",
                "operationName",
                "extensions",
                ids,
            ];
            let json = names.map(|it| written(it, "", r"\\u00")).join("|");
            let pairs = names.map(|it| written(it, r"(?-u:\b)", "%")).join("|");
            Regex::new(&format!(r#""(?:{json})"\s*:\s*|(?:{pairs})="#)).expect("valid")
        });
        let mut found = Self::default();
        // A text can have thousands of them that end nowhere.
        let (mut end, mut left) = (0, 16 * graphql::LONGEST_TEXT);
        let mut left_of_pairs = 4 * graphql::LONGEST_TEXT;
        let mut ids = Vec::new();
        for field in FIELD.captures_iter(text) {
            let from = field.get(0).expect("whole").end();
            let to = text.ceil_char_boundary(from + graphql::LONGEST_TEXT);
            let rest = &text[from..to];
            let name = (1..field.len()).find(|it| field.get(*it).is_some());
            let name = name.expect("one of them") - 1;
            let (name, is_a_pair) = (name % 5, name > 4);
            if name == ID {
                // One that is a variable itself says nothing of the query.
                let last = found.variables.last().and_then(|(_, places)| places.last());
                if last.is_none_or(|last| *last < from) {
                    // One is short, and a text can have thousands of them.
                    let value = &rest[..rest.floor_char_boundary(300)];
                    let ends = |it: char| match value.starts_with('"') {
                        true => it == '"',
                        false => it.is_whitespace() || ",]}&#<>\"".contains(it),
                    };
                    let mut letters = value.char_indices().skip(1);
                    let end = letters.find(|(_, it)| ends(*it));
                    let end = end.map_or(value.len(), |(at, _)| at);
                    ids.push(field.get(0).expect("whole").start()..from + end);
                }
                continue;
            }
            // The others are JSON.
            let is_a_text = name % 2 == 0;
            let (meant, places) = if is_a_pair {
                // An address in JSON ends with a quote, and variables that nobody encoded have some.
                let ends =
                    |it: char| it.is_whitespace() || "&#<>".contains(it) || is_a_text && it == '"';
                let value = &rest[..rest.find(ends).unwrap_or(rest.len())];
                if value.len() > left_of_pairs {
                    continue;
                }
                left_of_pairs -= value.len();
                meant(value, from, false)
            } else {
                let begins = if is_a_text { "\"" } else { "\"{" };
                if from < end || !rest.starts_with(|it| begins.contains(it)) {
                    continue;
                }
                if left == 0 {
                    break;
                }
                let mut read = Deserializer::from_str(rest).into_iter::<Value>();
                if !matches!(read.next(), Some(Ok(_))) {
                    left = left.saturating_sub(rest.len());
                    continue;
                }
                end = from + read.byte_offset();
                match rest.starts_with('"') {
                    true => meant(&text[from + 1..end - 1], from + 1, true),
                    false => (text[from..end].to_string(), (from..=end).collect()),
                }
            };
            match name {
                QUERY => {
                    for (variable, value) in graphql::defaults(&meant) {
                        let value = value.trim_matches('"');
                        let start = value.as_ptr() as usize - meant.as_ptr() as usize;
                        let at = places[start]..places[start + value.len()];
                        found.defaults.push((variable.into(), at));
                    }
                    found.queries.push(meant);
                }
                VARIABLES if meant.trim_start().starts_with('{') => {
                    found.variables.push((meant, places));
                }
                VARIABLES => {}
                _ => found.runs.push(meant),
            }
        }
        // A query can be all of the body, with the variables in the address.
        if !found.variables.is_empty() {
            let ids = ids.into_iter().map(|at| text[at].split_whitespace());
            found.runs.extend(ids.map(Iterator::collect::<String>));
            let behind = ["\n", "\n\n", "\r\n\r\n"].iter();
            let behind = behind.filter_map(|it| Some(text.split_once(it)?.1));
            let before = text.rsplit_once('\n').map(|it| it.0);
            let mut bodies = before.into_iter().chain(behind);
            let body = bodies.find(|it| !graphql::given(it).is_empty());
            found.queries.extend(body.map(str::to_string));
        }
        // Each letter of one takes eight bytes here.
        let is_short = deep > 0 && text.len() <= 4 * graphql::LONGEST_TEXT;
        for (sign, in_json) in [("variables\\", true), ("variables%", false)] {
            if !is_short || !text.contains(sign) {
                continue;
            }
            let (text, places) = meant(text, 0, in_json);
            let inner = Self::of(&text, deep - 1);
            found.queries.extend(inner.queries);
            found.runs.extend(inner.runs);
            for (text, at) in inner.variables {
                let at = at.into_iter().map(|it| places[it]).collect();
                found.variables.push((text, at));
            }
            let at = |it: Range<usize>| places[it.start]..places[it.end];
            let defaults = inner.defaults.into_iter();
            found
                .defaults
                .extend(defaults.map(|(it, its)| (it, at(its))));
        }
        found
    }

    /// The names and the values of some of its variables.
    fn members(text: &str) -> Vec<((String, usize), &str)> {
        let mut read = Deserializer::from_str(text).into_iter::<Value>();
        match read.next() {
            Some(Ok(Value::Object(_))) => members(text[..read.byte_offset()].trim_start()),
            _ => Vec::new(),
        }
    }
}

/// Where a text has the values of the variables of GraphQL, each with its name and with
/// that of what a query in the same text gives it to.
pub(crate) fn variables(text: &str) -> Vec<(String, Range<usize>)> {
    let found = OfGraphql::of(text, accounts::DEEP);
    let (mut names, mut all) = (HashMap::new(), Vec::new());
    found.queries.iter().for_each(|it| gives(it, &mut names));
    for (text, places) in &found.variables {
        for ((variable, _), value) in OfGraphql::members(text) {
            let given = names.get(&variable).into_iter().flatten();
            for name in given.chain([&variable]) {
                let mut found = Vec::new();
                strings(text, name, value, &mut found);
                // A field of an input has a name of its own.
                let own = |it: &str| it.rsplit('.').next().unwrap_or_default().to_string();
                for it in found {
                    let at = places[it.at.start]..places[it.at.end];
                    // In `{"password":{"raw":"…"}}` only the name around it says what it is.
                    if it.name != *name && is_secret(&it.name, "") {
                        all.push((name.clone(), at.clone()));
                    }
                    all.push((own(&it.name), at));
                }
            }
        }
    }
    for (variable, at) in found.defaults {
        let given = names.get(&variable).into_iter().flatten().cloned();
        all.extend(given.map(|name| (name, at.clone())));
        all.push((variable, at));
    }
    all
}

/// Where a text has the values of the variables of GraphQL, each with what it is used for.
pub(crate) fn uses(text: &str) -> Vec<(Range<usize>, Use)> {
    let found = OfGraphql::of(text, accounts::DEEP);
    let queries = found.queries.iter();
    let queries = queries.map(|it| (it, graphql::given(it), graphql::operations(it)));
    let queries: Vec<_> = queries.collect();
    let all = found.variables.iter();
    let all = all.map(|(text, places)| (text, places, OfGraphql::members(text)));
    let all: Vec<_> = all.collect();
    let use_of = |variable: &str| {
        let given = queries.iter().map(|(query, given, operations)| {
            // Nobody can read this one, so each letter of it counts.
            if *operations == 0 {
                return vec![query.to_string()];
            }
            let its = given.iter().filter(|(its, _)| *its == variable);
            let mut its: Vec<_> = its.map(|(_, to)| to.to_string()).collect();
            its.sort_unstable();
            its.dedup();
            its
        });
        let mut its: Vec<_> = given.collect();
        let has_it = all
            .iter()
            .map(|(.., members)| members.iter().any(|it| it.0 .0 == variable));
        let has_it: Vec<_> = has_it.collect();
        let given = its.iter().filter(|it| !it.is_empty());
        let (count, holds) = (
            given.clone().count(),
            has_it.iter().filter(|it| **it).count(),
        );
        if given.collect::<HashSet<_>>().len() > 1 || holds > count.max(1) {
            return None;
        }
        if count == 0 || queries.iter().any(|(.., operations)| *operations > 1) {
            its.push(found.runs.clone());
        }
        its.push(has_it.iter().map(bool::to_string).collect());
        Some(its)
    };
    let (mut known, mut uses) = (HashMap::new(), Vec::new());
    for (text, places, members) in &all {
        for ((variable, _), value) in members {
            let its = known.entry(variable).or_insert_with(|| use_of(variable));
            let start = value.as_ptr() as usize - text.as_ptr() as usize;
            uses.push((places[start]..places[start + value.len()], its.clone()));
        }
    }
    let defaults = found.defaults.iter();
    uses.extend(defaults.map(|(variable, at)| (at.clone(), use_of(variable))));
    uses
}

/// What a text means that is written for JSON or for an address, and where each byte of that
/// stands, and its end: the text begins at `from`.
fn meant(text: &str, from: usize, in_json: bool) -> (String, Vec<usize>) {
    let (mut meant, mut places, mut at) = (Vec::new(), Vec::new(), 0);
    while let Some(letter) = text[at..].chars().next() {
        let rest = &text[at..];
        let escape = |length: usize| {
            let it = rest.get(..length)?;
            match in_json {
                true => from_str::<String>(&format!("\"{it}\""))
                    .ok()
                    .map(String::into_bytes),
                false => u8::from_str_radix(it.strip_prefix('%')?, 16)
                    .ok()
                    .map(|it| vec![it]),
            }
        };
        // `\n`, `\u00e9` and a letter of two of these, and `%22`.
        let lengths: &[usize] = match letter {
            '\\' if in_json => &[2, 6, 12],
            '%' if !in_json => &[3],
            _ => &[],
        };
        let found = lengths.iter().find_map(|it| Some((escape(*it)?, *it)));
        let (bytes, length) = found.unwrap_or_else(|| {
            let is_a_blank = letter == '+' && !in_json;
            let plain = if is_a_blank { ' ' } else { letter };
            (plain.to_string().into_bytes(), letter.len_utf8())
        });
        places.resize(places.len() + bytes.len(), from + at);
        meant.extend(bytes);
        at += length;
    }
    places.push(from + at);
    // In another encoding each letter keeps its place.
    let plain = |it: &u8| if it.is_ascii() { char::from(*it) } else { '?' };
    let meant = String::from_utf8(meant);
    let meant = meant.unwrap_or_else(|it| it.as_bytes().iter().map(plain).collect());
    (meant, places)
}

/// What a check sends.
pub(crate) struct Plan {
    pub place: String,
    pub request: AtOnceRequest,
    number: u64,
    /// The saved sign-in that it carries.
    sign_in: Option<String>,
    inputs: Vec<Input>,
    /// The names of the values that a wrong one can sign out by or lock an account, and of
    /// those that stand where no sign is put.
    not_tried: Vec<String>,
    secrets: Vec<Secret>,
    signs_in: bool,
    is_guarded: bool,
    captured: Option<Answer>,
    /// What else is tried in each of them.
    reaches: Vec<Vec<Reach>>,
    /// Whether an operator of a database is tried in them.
    operators: bool,
    /// What is tried in a DTD, where the body is XML.
    entities: Option<Entities>,
    unnamed: Vec<String>,
    /// How many values are more than one check takes.
    left_out: usize,
    /// The captured answer was one to somebody signed out.
    is_signed_out: bool,
    /// The OAST server that an address can lead to, or why none does.
    oast: Result<String, &'static str>,
}

/// The captured request with this id or number, as it goes out again, with the
/// place that it goes to and the saved sign-in that it goes out as. A check that is
/// `of_its_token` sends no other one than it had. The error is a sentence for whoever
/// asked.
pub(super) async fn to_send_again(
    session: &SessionContext,
    state: &AppState,
    request: &str,
    of_its_token: bool,
) -> Result<(TransactionRecord, String, Option<String>, AtOnceRequest), String> {
    let id = named(session, request).await?;
    let captured = session.store.get(id).await;
    let captured = captured.ok_or("This session has no such request.")?;
    if !matches!(captured.kind, TrafficKind::Http) || !captured.path.starts_with('/') {
        return Err("This is for a request of HTTP.".to_string());
    }
    let (include, exclude) = session.runtime.scope_lists().await;
    if !is_host_in_scope(&captured.host, &include, &exclude) {
        return Err(format!("{} is outside Scope.", captured.host));
    }
    let place = place_of(&captured)?;
    let mut request = captured.editable_request();
    request.headers.retain(|header| !is_conditional(header));
    let sign_in = match of_its_token {
        true => state.sign_ins.had(&request.headers, &place),
        false => {
            let taken = Taken::of(&session.store);
            let reads = only_reads(&captured);
            let sign_ins = &state.sign_ins;
            sign_ins.goes_on_as(&request, &place, reads, &taken).await
        }
    };
    if let Some(name) = &sign_in {
        sign_ins::renew_as(state, name, &place, &mut request.headers).await?;
    }
    let request = AtOnceRequest {
        request,
        target: None,
        source_transaction_id: Some(captured.id),
        http_version: version_to_send_again(captured.http_version.as_deref()),
        unspaced: Vec::new(),
    };
    request.check()?;
    Ok((captured, place, sign_in, request))
}

fn listed(names: &[String]) -> String {
    let more = if names.len() > MOST_VALUES {
        ", …"
    } else {
        ""
    };
    names[..names.len().min(MOST_VALUES)].join(", ") + more
}

impl CheckInputs {
    /// The error is a sentence for whoever asked.
    pub(crate) async fn plan(
        &self,
        session: &SessionContext,
        state: &AppState,
    ) -> Result<Plan, String> {
        let (captured, place, sign_in, request) =
            to_send_again(session, state, &self.request, false).await?;
        let is_graphql = captured.graphql.is_some();
        let fields = password_fields(session, &captured).await;
        let Values {
            mut inputs,
            left_out: mut not_tried,
            as_they_are,
            secrets,
            signs_in,
            is_guarded,
            dtd,
            unnamed,
        } = inputs(&request.request, is_graphql, &fields);
        // The names that Guess parameters put beside its guess do nothing.
        if captured.notes.iter().any(|it| it == PARAMS_NOTE) {
            inputs.retain(|it| !is_made_up(&it.name));
        }
        if inputs.is_empty() {
            let why = [
                (
                    &not_tried,
                    "left out, as a wrong one can sign out or lock an account",
                ),
                (&as_they_are, "not tried"),
            ];
            let whys = why.into_iter().filter(|(names, _)| !names.is_empty());
            let whys = whys.map(|(names, why)| {
                let are = if names.len() == 1 { "is" } else { "are" };
                format!("{} {are} {why}", listed(names))
            });
            let whys = whys.collect::<Vec<_>>().join(", and ");
            let colon = if whys.is_empty() { "" } else { ": " };
            return Err(format!("This request has no value to check{colon}{whys}."));
        }
        not_tried.extend(as_they_are);
        refuses(&secrets, &captured)?;
        // The types of GraphQL let no object stand for a text.
        let operators = !is_graphql && Self::takes_operators(&request.request);
        let left_out = inputs.len().saturating_sub(MOST_VALUES);
        inputs.truncate(MOST_VALUES);
        Ok(Plan {
            place,
            request,
            number: captured.sequence,
            sign_in,
            reaches: inputs.iter().map(|it| it.reaches(&captured)).collect(),
            entities: dtd.map(|it| Entities::of(it, &inputs, &captured)),
            unnamed,
            inputs,
            not_tried,
            secrets,
            signs_in,
            is_guarded,
            captured: measure(&captured),
            operators,
            left_out,
            is_signed_out: looks_signed_out(&captured),
            oast: session.oast.payload_domain().await,
        })
    }
}

impl Plan {
    /// The request that is checked, and whose sign-in it gets: the values can
    /// be newer by the time it goes out. And the server that hears of it.
    pub(crate) fn reads(&self) -> Value {
        let oast = self.oast.as_ref().ok();
        serde_json::json!((self.request.source_transaction_id, &self.sign_in, oast))
    }

    /// Whether each request can change data.
    pub(crate) fn can_change(&self) -> bool {
        !matches!(&*self.request.request.method, "GET" | "HEAD")
    }

    pub(crate) fn names(&self) -> Vec<&str> {
        self.inputs.iter().map(|it| &*it.name).collect()
    }

    fn not_tried(&self) -> Option<String> {
        let is_any = !self.not_tried.is_empty();
        is_any.then(|| format!("Not tried: {}", listed(&self.not_tried)))
    }

    /// The most requests that go out.
    pub(crate) fn sends(&self) -> usize {
        let changed = self.changed();
        AS_IT_IS + IF_IT_MOVES + self.and_between(changed)
    }

    fn changed(&self) -> usize {
        let signs = MOST_FOR_A_VALUE * self.inputs.len();
        let signs = signs + MOST_FOR_AN_OPERATOR * self.operators();
        signs + self.reach_sends() + self.entity_sends() + self.address_sends()
    }

    /// What the person has to know of the password in it: at the end the request as it is
    /// goes out so often, and once more for a value that is refused in another way.
    pub(crate) fn warns(&self) -> Option<String> {
        let unnamed = (!self.unnamed.is_empty()).then(|| {
            let are = if self.unnamed.len() == 1 {
                "is. If it"
            } else {
                "are. If one"
            };
            format!(
                "Nothing says what {} {are} is a password, it goes out wrong too, and an \
                 account can lock.",
                listed(&self.unnamed)
            )
        });
        let all = self.warns_of_secrets().into_iter().chain(unnamed);
        Some(all.collect::<Vec<_>>().join(" ")).filter(|it| !it.is_empty())
    }

    fn warns_of_secrets(&self) -> Option<String> {
        let between = self.and_between(self.changed()) - self.changed();
        let as_it_is = AS_IT_IS + IF_IT_MOVES + between + TURNS - 1 + self.inputs.len();
        let as_it_is = as_it_is.min(self.sends());
        let says = warns(&self.secrets, self.sends(), Some(as_it_is))?;
        Some(match self.signs_in {
            true => {
                says + " The others are failed sign-ins: a server that counts them for your \
                        address can lock that out, even with the right password."
            }
            false => says,
        })
    }

    /// So many changed requests, with those as it is between them.
    fn and_between(&self, changed: usize) -> usize {
        match self.is_guarded {
            true => changed + changed / WRONG_IN_A_ROW,
            false => changed,
        }
    }

    /// How many values get an operator.
    fn operators(&self) -> usize {
        let is_one = |it: &&Input| self.operators && it.part != Part::Path;
        self.inputs.iter().filter(is_one).count()
    }

    /// How many go out where nothing reacts.
    fn usual(&self) -> usize {
        // An operator has a wrong value beside it.
        let signs = self.inputs.iter().map(Input::usual).sum::<usize>() + 2 * self.operators();
        let entities = self.usual_entity_sends();
        let changed = signs + self.usual_reach_sends() + entities + self.usual_address_sends();
        AS_IT_IS + self.and_between(changed)
    }

    /// Why it does not go out: the agent sends nothing that can change data, and
    /// the person when they have said so. That is a yes to the password in it too, for
    /// which the agent asks by its card.
    pub(crate) fn refuses(&self, by_agent: bool, asked: &CheckInputs) -> Option<String> {
        let method = &self.request.request.method;
        let why = match (self.can_change(), by_agent) {
            (true, true) => {
                let why = "can change data each time it is sent, so only the person checks its";
                return Some(format!("{method} {why} values."));
            }
            _ if asked.can_change => return None,
            (true, false) => {
                let why = format!("{method} can change data each time it is sent.");
                let more = self.warns().map(|it| format!(" {it}"));
                why + &more.unwrap_or_default()
            }
            (false, false) if !asked.can_lock => self.warns()?,
            _ => return None,
        };
        Some(format!("{why} Confirm that it goes out again and again."))
    }
}

// ── Two answers ──

/// What of an answer says nothing after an hour: a page counts what is in stock. A number
/// alone, and one in JSON, can be all that it says.
fn counted(captured: &TransactionRecord) -> &'static Regex {
    static NUMBERS: LazyLock<Regex> = LazyLock::new(|| Regex::new("[0-9]+").expect("valid"));
    let body = text(captured.response.as_ref()).unwrap_or_default();
    let seen = visible(&body);
    let has_words = seen.trim().contains(' ') && seen.contains(char::is_alphabetic);
    match has_words && from_str::<Value>(&body).is_err() {
        true => &NUMBERS,
        false => &NOTHING,
    }
}

/// Whether the two sides of a change are the same but for these numbers. They go out of the
/// change and not out of the page: `compare` knows no token without its digits.
fn is_a_count(change: &Change, counts: &Regex) -> bool {
    match (&change.old, &change.new) {
        (Some(old), Some(new)) => without_sent(old, counts) == without_sent(new, counts),
        _ => false,
    }
}

/// What was sent, in each form that a page can write it in. It stands in the
/// answer to it alone, and says nothing.
fn echo(texts: &[&str]) -> Regex {
    let form = |letter: char| {
        let code = u32::from(letter);
        let named = match letter {
            '\'' => "apos|[lr]squo|#821[67]",
            '"' => "quot|[lr]dquo|#822[01]",
            '/' => "sol",
            '\\' => "bsol",
            _ => "#0",
        };
        let raw = regex::escape(&letter.to_string());
        format!(
            r"(?:\\*{raw}|&(?:amp;)*(?:#0*{code}|#x0*{code:x}|{named});|%(?:25)*{code:02x}|\\+u00{code:02x}|\\+x{code:02x})"
        )
    };
    let texts = texts.iter().map(|it| it.chars().map(form).collect());
    let texts: Vec<String> = texts.collect();
    Regex::new(&format!("(?i)(?:{})+", texts.join("|"))).expect("a valid pattern")
}

/// The lengths that a page can show of a value with `text` behind it. What reads
/// two signs as one counts half of them.
fn lengths(value: &str, text: &str) -> Vec<usize> {
    let of = |value: usize| [value + text.len(), value + text.len() / 2];
    [value.len(), value.chars().count()].map(of).concat()
}

/// Whether two answers are the same but for what was sent, and for its length
/// where `lengths` has those of the two. None when nobody can tell.
fn is_like(
    one: &TransactionRecord,
    other: &TransactionRecord,
    echo: &Regex,
    lengths: &[Vec<usize>; 2],
    by_status: bool,
) -> Option<bool> {
    let leads_to = |record: &TransactionRecord| {
        let location = record.response.as_ref()?.header_value("location")?;
        Some(without_sent(location, echo))
    };
    if one.status != other.status || leads_to(one) != leads_to(other) {
        return Some(false);
    }
    if by_status {
        return Some(true);
    }
    let without = |record: &TransactionRecord| {
        let mut record = record.clone();
        let body = text(record.response.as_ref()).map(|it| without_sent(&it, echo));
        if let (Some(response), Some(body)) = (&mut record.response, body) {
            response.body_encoding = BodyEncoding::Utf8;
            response.body_preview = body;
        }
        record
    };
    let (one, other) = (without(one), without(other));
    let found = compare((&one).into(), (&other).into());
    match found.stopped {
        None | Some(Stopped::ManyChanges) => {}
        Some(_) => return None,
    }
    let says_nothing = |it: &Change| it.noise || is_time_spent(&it.at) || is_length(it, lengths);
    let is_like = in_body(&found).all(says_nothing);
    Some(is_like)
}

/// Whether a page shows how long each value is. Both have to be the length of their
/// own: `5 results` are none.
fn is_length(change: &Change, [was, is]: &[Vec<usize>; 2]) -> bool {
    let shows = |text: &Option<String>, of: &[usize]| {
        let number = text.as_ref().and_then(|it| it.parse().ok());
        number.is_some_and(|it| of.contains(&it))
    };
    shows(&change.old, was) && shows(&change.new, is)
}

/// A number as an answer has it, however its digits are grouped.
fn number_in(record: &TransactionRecord, number: u64) -> Option<String> {
    let digits: Vec<_> = number.to_string().chars().map(String::from).collect();
    let digits = Regex::new(&digits.join(r"[,.'\x{a0}\x{202f}\x{2009} ]?")).ok()?;
    let body = record.response.as_ref()?.text_or_bytes();
    Some(digits.find(&body)?.as_str().to_string())
}

// ── The run ──

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Came {
    Reacts,
    /// Nothing can be said. In doubt it is this one.
    Unclear,
    Nothing,
}

/// What one value came to.
#[derive(Debug, Serialize)]
struct Checked {
    name: String,
    came: Came,
    /// How it reacted, or why nothing can be said.
    #[serde(skip_serializing_if = "Option::is_none")]
    says: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    finding: Option<Uuid>,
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
    /// How many values were checked to the end.
    checked: usize,
    /// The requests that went out.
    sent: usize,
    /// Those that reacted first.
    values: Vec<Checked>,
}

pub(super) type Answer = Arc<TransactionRecord>;
/// Why a check ends before its last value.
pub(super) type Ended = String;

/// How a value reacted, before it is written down.
struct Found {
    says: String,
    finding: ScannerFinding,
    shown_by: Answer,
    /// The answer beside it that does not show it, and what does.
    control: Option<(Uuid, Shows)>,
    /// The host that a browser is sent to, where that is the bug.
    leads_to: Option<String>,
}

enum Judged {
    Reacts(Box<Found>),
    /// It is worth to know, and no fault by itself: the words, and the answer.
    Told(String, Answer),
    Unclear(String),
    /// Unclear as well, with the answer that a person can look at.
    Once(String, Answer),
}

/// What two signs beside each other came to.
enum Pair {
    Nothing,
    Unclear(String),
    /// The answers to the one that opens something, and to the harmless one.
    Differ(Answer, Answer),
}

/// One value while it is checked.
struct Asked {
    input: Input,
    base: Answer,
    /// Letters that mean nothing, and the answer to the value with them behind
    /// it: a search has no results for these either.
    word: String,
    plain: Option<Answer>,
}

pub(super) const DIFFER: &str = "its answers do not agree";
pub(super) const MOVES: &str = "the page changes by itself";
const ANOTHER: &str = "the request as it is gets another answer now";
pub(super) const IT_ANSWERS: &str = "the request as it is answers";
const NOT_SURE: &str = "the check ended before it was sure";
/// How the title of a redirect ends, behind the name of the value.
const LEADS_AWAY: &str = " leads to another site";
/// Then the value of a sign-in gets no other sign: the server has counted enough of them.
const REFUSED: &str = "the server refuses it in another way by now";

fn short() -> String {
    random_name()[..5].to_string()
}

pub(super) async fn a_second() {
    // Hundreds of checks in the tests have a page that shows no time.
    #[cfg(test)]
    let waits = tests::WAITS.get();
    #[cfg(not(test))]
    let waits = true;
    if waits {
        tokio::time::sleep(A_SECOND).await;
    }
}

/// Whether a filter in front can have stopped a request, so that the app did not see it.
fn is_a_filter(answer: &Answer, own: &Answer) -> bool {
    matches!(answer.status, Some(403 | 406)) && answer.status != own.status
}

/// Sends the requests of a check, counts them, and compares the answers.
pub(super) struct Asker {
    pub(super) sender: Sender,
    /// The saved sign-in that the requests carry, and where they go: a token can
    /// end before the check does.
    who: Option<Uuid>,
    place: String,
    /// The request as it is, and whether its captured answer was one to somebody
    /// signed out.
    pub(super) request: AtOnceRequest,
    is_signed_out: bool,
    /// The captured answer, and whether an account can lock by what it has.
    pub(super) captured: Option<Answer>,
    pub(super) can_lock: bool,
    /// Whether it has to come again then, and not its status alone.
    pub(super) has_to_come_again: bool,
    /// How many changed ones went out in a row, where `WRONG_IN_A_ROW` is the most.
    in_a_row: Option<usize>,
    /// Whether it signs in, and with which status a value of it was refused last.
    signs_in: bool,
    refused: Option<u16>,
    /// The most that go out.
    most: usize,
    pub(super) sent: usize,
    pub(super) silent: usize,
    /// The row of the last one, which it has without an answer too.
    last: Option<Uuid>,
    /// With which statuses the server answered, and how often with 201.
    statuses: HashSet<Option<u16>>,
    created: usize,
    /// Why the bodies cannot be compared, so that only the status counts.
    pub(super) by_status: Option<&'static str>,
    /// The same for the request as it is, whatever is asked for between two of them.
    settled: Option<&'static str>,
    /// What can be compared of a page that changes by itself.
    moves: Option<Arc<Moves>>,
    /// Why nothing can be said of what is asked for now.
    pub(super) doubt: Option<String>,
    /// What came once and has to come again to count, in words, and the answer.
    once: Option<(String, Answer)>,
    /// The answer to the request as it is, while a server is watched that can block or
    /// sign out the check: whatever came after that says nothing of a value.
    own: Option<Answer>,
    /// The last answer that is another one, and how often it came in a row.
    news: Option<(Answer, usize)>,
    /// The first answer of each such row, and what a limit can have answered in the place
    /// of the app: a refusal, or a row that came before.
    rows: Vec<Answer>,
    by_a_limit: Vec<(AtOnceRequest, Answer)>,
    /// Whether the request as it is went out for this value.
    looked: bool,
    /// How many results there are, and how many of them the server gave before it last
    /// answered the request as it is as ever.
    results: usize,
    sure: usize,
    /// Whether it answers that in another way by now.
    is_lost: bool,
    /// Answers in the place of a server: a test over many runs would take every
    /// port of the machine.
    #[cfg(test)]
    pub(super) stands_in: Option<StandsIn>,
}

#[cfg(test)]
pub(super) type StandsIn = Box<dyn Fn(&AtOnceRequest, usize) -> TransactionRecord + Send + Sync>;

impl Asker {
    pub(super) fn new(
        sender: Sender,
        sign_in: &Option<String>,
        place: &str,
        request: &AtOnceRequest,
        is_signed_out: bool,
        most: usize,
    ) -> Self {
        let who = sign_in
            .as_ref()
            .and_then(|it| sender.state.sign_ins.id(it, place));
        Self {
            sender,
            who,
            place: place.to_string(),
            request: request.clone(),
            is_signed_out,
            captured: None,
            can_lock: false,
            has_to_come_again: false,
            in_a_row: None,
            signs_in: false,
            refused: None,
            most,
            sent: 0,
            silent: 0,
            last: None,
            statuses: HashSet::new(),
            created: 0,
            by_status: None,
            settled: None,
            moves: None,
            doubt: None,
            once: None,
            own: None,
            news: None,
            rows: Vec::new(),
            by_a_limit: Vec::new(),
            looked: false,
            results: 0,
            sure: 0,
            is_lost: false,
            #[cfg(test)]
            stands_in: None,
        }
    }

    /// Sends one request, once. It is an end when no more may go out, and None
    /// when it got no answer that counts.
    pub(super) async fn send(&mut self, asks: &AtOnceRequest) -> Result<Option<Answer>, Ended> {
        let Some(own) = self.own.clone() else {
            return self.send_once(asks).await;
        };
        self.is_one_more().await?;
        let answer = self.send_once(asks).await?;
        if let Some(answer) = &answer {
            let status = answer.status.filter(|it| matches!(it, 401 | 403 | 423));
            if self.signs_in && status.is_some() {
                let last = std::mem::replace(&mut self.refused, status);
                if last.is_some_and(|it| Some(it) != status) {
                    return Err(REFUSED.to_string());
                }
            }
            self.watch(&own, asks, answer).await?;
        }
        Ok(answer)
    }

    /// The right one comes in time where a server can count the wrong ones.
    async fn is_one_more(&mut self) -> Result<(), Ended> {
        if self.in_a_row == Some(WRONG_IN_A_ROW) {
            self.look_between().await?;
        }
        self.in_a_row = self.in_a_row.map(|it| it + 1);
        Ok(())
    }

    /// Asks for the request as it is where the server can have enough of the check.
    async fn watch(
        &mut self,
        own: &Answer,
        asks: &AtOnceRequest,
        answer: &Answer,
    ) -> Result<(), Ended> {
        if self.is_same(own, answer, own).await {
            self.news = None;
            return Ok(());
        }
        let is_on = match self.news.clone() {
            Some((last, _)) => self.is_same(&last, answer, own).await,
            None => false,
        };
        if self.by_a_limit.len() < MOST_AGAIN {
            let mut is_one = is_a_filter(answer, own);
            if !is_one && !is_on {
                for row in self.rows.clone() {
                    is_one = is_one || self.is_same(&row, answer, own).await;
                }
                if !is_one && self.rows.len() < MOST_AGAIN {
                    self.rows.push(Arc::clone(answer));
                }
            }
            if is_one {
                self.by_a_limit.push((asks.clone(), Arc::clone(answer)));
            }
        }
        let times = match self.news.take() {
            Some((_, times)) if is_on => times + 1,
            _ => 1,
        };
        self.news = Some((Arc::clone(answer), times));
        if times < IN_A_ROW || self.looked {
            return Ok(());
        }
        self.look_between().await
    }

    /// Why nothing can be said of a value where no answer shows anything: a limit that
    /// lets some requests pass answers one of them in another way by now, and a filter
    /// does not.
    async fn is_limited(&mut self) -> Result<Option<String>, Ended> {
        let again = std::mem::take(&mut self.by_a_limit);
        let Some(own) = self.own.clone().filter(|_| !again.is_empty()) else {
            return Ok(None);
        };
        a_second().await;
        for (asks, was) in again {
            self.is_one_more().await?;
            let Some(answer) = self.send_once(&asks).await? else {
                return Ok(Some(self.unclear()));
            };
            if !self.is_same(&was, &answer, &own).await {
                return Ok(Some(match was.status.unwrap_or_default() {
                    status @ 400.. => format!("the server answers {status} now and then"),
                    _ => DIFFER.to_string(),
                }));
            }
        }
        Ok(None)
    }

    async fn look_between(&mut self) -> Result<(), Ended> {
        self.looked = true;
        let looked = self.look().await;
        (self.news, self.in_a_row) = (None, self.in_a_row.map(|_| 0));
        match looked {
            // It says nothing of the server, and the end of the check asks again.
            Err(why) if why == MOVES => {
                self.is_lost = false;
                Ok(())
            }
            looked => looked,
        }
    }

    /// Whether two answers are one, of which nobody has to know why. An error has its
    /// number and its time, so its status is enough.
    async fn is_same(&mut self, one: &Answer, other: &Answer, own: &Answer) -> bool {
        let kept = (self.by_status, self.doubt.take());
        if one.status != own.status {
            self.by_status = Some(MOVES);
        }
        let is_same = self.alike(one, other, &NOTHING).await == Some(true);
        (self.by_status, self.doubt) = kept;
        is_same
    }

    /// The request as it is once more: whether it still gets its own answer.
    async fn look(&mut self) -> Result<(), Ended> {
        let kept = std::mem::replace(&mut self.by_status, self.settled);
        let looked = self.look_once().await;
        self.by_status = kept;
        match &looked {
            Ok(()) => self.sure = self.results,
            Err(why) => self.is_lost = why != STOPPED,
        }
        looked
    }

    async fn look_once(&mut self) -> Result<(), Ended> {
        let asks = self.request.clone();
        let answer = self.send_once(&asks).await?;
        let (Some(answer), Some(own)) = (answer, self.own.clone()) else {
            return Err(self.unclear());
        };
        let is_its_own = self.alike(&own, &answer, &NOTHING).await;
        match answer.status.unwrap_or_default() {
            _ if is_its_own == Some(true) => Ok(()),
            _ if looks_signed_out(&answer) && !self.is_signed_out => Err(self.signed_out().await),
            status if answer.status != own.status => Err(format!("{IT_ANSWERS} {status} now")),
            _ if is_its_own.is_none() => Err(self.unclear()),
            _ => {
                let is_news = match self.news.clone() {
                    Some((last, _)) => self.is_same(&last, &answer, &own).await,
                    None => false,
                };
                Err(match is_news || self.moves.is_none() {
                    true => ANOTHER.to_string(),
                    false => MOVES.to_string(),
                })
            }
        }
    }

    async fn send_once(&mut self, asks: &AtOnceRequest) -> Result<Option<Answer>, Ended> {
        // Whatever is wrong here, the person said yes to so many.
        if self.sent == self.most {
            return Err("all that was counted went out".to_string());
        }
        #[cfg(test)]
        if let Some(answer) = &self.stands_in {
            self.sent += 1;
            let record = answer(asks, self.sent);
            return self.counts(asks, record);
        }
        let mut newest = asks.clone();
        let state = &self.sender.state;
        newest.request = sign_ins::renewed(state, self.who, &self.place, &asks.request).await;
        let sent = self.sender.send(&newest).await;
        self.last = sent.answer.request;
        if sent.answer.request.is_none() {
            return Err(sent.answer.why.unwrap_or_default());
        }
        self.sent += 1;
        let Some(record) = sent.record else {
            self.silent += 1;
            if self.silent == SILENT {
                return Err("the server gives no answer any more".to_string());
            }
            self.doubt = sent.answer.why;
            return Ok(None);
        };
        self.silent = 0;
        self.counts(asks, record)
    }

    /// The answer where it tells anything: what went out has to be what was asked.
    fn counts(
        &mut self,
        asks: &AtOnceRequest,
        record: TransactionRecord,
    ) -> Result<Option<Answer>, Ended> {
        self.statuses.insert(record.status);
        self.created += usize::from(record.status == Some(201));
        if let Some(status @ (429 | 503)) = record.status {
            return Err(format!("the server answers {status}"));
        }
        let is_whole = !record.request.preview_truncated;
        if record.path != asks.request.path
            || is_whole && record.request.body_bytes() != asks.request.body_bytes()
        {
            self.doubt = Some(RULE.to_string());
            return Ok(None);
        }
        Ok(Some(Arc::new(record)))
    }

    /// What is left on the server: no check takes back what it made.
    fn made(&self) -> String {
        match self.created {
            0 => String::new(),
            1 => " 1 answer was 201, and what it made is still there.".to_string(),
            times => format!(" {times} answers were 201, and what they made is still there."),
        }
    }

    /// What is to say where nothing came of a request whose own answer is `base`: a server
    /// that refuses it has not read its values.
    pub(super) fn refusal(&self, base: &Answer) -> Option<String> {
        let is_one = |it: &u16| *it >= 400 || looks_signed_out(base);
        let status = base.status.filter(is_one)?;
        Some(match self.statuses.len() {
            1 => format!("Each request got {status}, so nothing can be said"),
            _ => format!("The request as it is gets {status}, so nothing can be said"),
        })
    }

    /// Whether two answers are alike. None when nobody can tell, so ask for the
    /// one that has to be so.
    pub(super) async fn alike(
        &mut self,
        one: &Answer,
        other: &Answer,
        echo: &Regex,
    ) -> Option<bool> {
        self.alike_but(one, other, echo, Default::default()).await
    }

    /// The same where a page can show how long each of the two values is.
    async fn alike_but(
        &mut self,
        one: &Answer,
        other: &Answer,
        echo: &Regex,
        lengths: [Vec<usize>; 2],
    ) -> Option<bool> {
        let (one, other, echo) = (Arc::clone(one), Arc::clone(other), echo.clone());
        let by_status = self.by_status.is_some();
        let moves = self.moves.clone();
        let doubt = match &moves {
            Some(_) => MOVES,
            None => "its answers cannot be compared",
        };
        // A long body takes a while to read.
        let like = move || match moves {
            Some(moves) if by_status => {
                Some(one.status == other.status && moves.lead_alike(&one, &other, &echo))
            }
            Some(moves) => moves.are_alike(&one, &other, &echo, &lengths),
            None => is_like(&one, &other, &echo, &lengths, by_status),
        };
        let like = tokio::task::spawn_blocking(like).await.ok().flatten();
        if like.is_none() {
            self.doubt = Some(doubt.to_string());
        }
        like
    }

    async fn signed_out(&self) -> Ended {
        let Sender { state, session, .. } = &self.sender;
        with_newer(
            state,
            session,
            self.who,
            &self.place,
            SIGNED_OUT.to_string(),
        )
        .await
    }

    pub(super) fn unclear(&mut self) -> String {
        self.doubt.take().unwrap_or_else(|| DIFFER.to_string())
    }

    /// The request as it is, twice: what differs between the two changes by
    /// itself.
    pub(super) async fn first(&mut self) -> Result<[Answer; 2], Ended> {
        let asks = self.request.clone();
        let base = self.send(&asks).await?;
        let base = base.ok_or_else(|| self.unclear())?;
        let status = base.status.unwrap_or_default();
        if status >= 500 {
            return Err(format!("{IT_ANSWERS} {status}"));
        }
        if looks_signed_out(&base) && !self.is_signed_out {
            return Err(self.signed_out().await);
        }
        if let Some(captured) = self.captured.clone() {
            if captured.status != base.status {
                return Err(format!("{IT_ANSWERS} {status} now"));
            }
            let answer = Arc::clone(&base);
            let look = move || came_again(&captured, &answer);
            if self.has_to_come_again && !tokio::task::spawn_blocking(look).await.unwrap_or(false) {
                return Err(ANOTHER.to_string());
            }
        }
        a_second().await;
        let again = self.send(&asks).await?;
        let again = again.ok_or_else(|| self.unclear())?;
        if base.status != again.status {
            return Err(MOVES.to_string());
        }
        self.by_status = match self.alike(&base, &again, &NOTHING).await {
            Some(true) => None,
            Some(false) => Some(MOVES),
            None => Some("the page is too long to compare"),
        };
        Ok([base, again])
    }

    /// The same for Check inputs. More answers show what of a page that changes by
    /// itself holds still.
    async fn settle(&mut self) -> Result<Answer, Ended> {
        let mut answers = self.first().await?.to_vec();
        let base = Arc::clone(&answers[0]);
        let captured = self.captured.clone().filter(|_| !self.can_lock);
        let mut moves = self.by_status == Some(MOVES);
        if self.by_status.is_none() {
            let [one, other] = [&answers[0], &answers[1]].map(Arc::clone);
            let look = move || in_body(&compare((&*one).into(), (&*other).into())).count() > 0;
            // A short token looks random in these two and not in each, and an advertisement
            // out of four is the same one in both now and then.
            moves = tokio::task::spawn_blocking(look).await.unwrap_or(false);
            if let Some(captured) = &captured {
                moves |= self.alike(captured, &base, &NOTHING).await == Some(false);
            }
        }
        if moves {
            let asks = self.request.clone();
            for _ in 0..IF_IT_MOVES {
                let more = self.send(&asks).await?;
                let Some(more) = more.filter(|it| it.status == base.status) else {
                    self.by_status = Some(MOVES);
                    return Ok(base);
                };
                answers.push(more);
            }
            let learned = tokio::task::spawn_blocking(move || Moves::of(&answers));
            self.moves = learned.await.ok().flatten().map(Arc::new);
            self.by_status = self.moves.is_none().then_some(MOVES);
        }
        // It is the measure of what is accepted.
        if let (Some(captured), None) = (captured, self.by_status) {
            if self.alike(&captured, &base, &NOTHING).await == Some(false)
                && self.alike(&captured, &base, counted(&captured)).await == Some(false)
            {
                return Err(ANOTHER.to_string());
            }
        }
        Ok(base)
    }
}

struct Run {
    asker: Asker,
    plan: Plan,
}

impl Run {
    async fn go(mut self) -> Result<Outcome, String> {
        let base = match self.asker.settle().await {
            Ok(base) => base,
            Err(why) if self.asker.sent == 0 => return Err(with_why("Not sent", &why)),
            Err(why) => {
                return Ok(Outcome {
                    says: format!(
                        "{}.{}",
                        ended_early("", &why, self.asker.sent),
                        self.asker.made()
                    ),
                    checked: 0,
                    sent: self.asker.sent,
                    values: Vec::new(),
                })
            }
        };
        (self.asker.own, self.asker.settled) = (Some(Arc::clone(&base)), self.asker.by_status);
        let (mut values, mut stopped) = (Vec::new(), None);
        // What is proven by itself: no page has to keep still for it.
        let (mut proven, mut checked) = (Vec::new(), 0);
        let inputs = self.plan.inputs.clone().into_iter();
        for (input, reaches) in inputs.zip(self.plan.reaches.clone()) {
            self.asker.doubt = None;
            (self.asker.looked, self.asker.results) = (false, values.len());
            (self.asker.rows, self.asker.by_a_limit) = Default::default();
            let name = input.name.clone();
            self.asker.refused = None;
            let (base, word) = (Arc::clone(&base), short());
            let plain = None;
            let mut asked = Asked {
                input,
                base,
                word,
                plain,
            };
            let mut reached = Vec::new();
            let mut went = match self.check(&mut asked).await {
                Ok(judged) => {
                    let why = self.asker.by_status.map(str::to_string);
                    let doubt = || self.asker.doubt.take().or(why).map(Judged::Unclear);
                    let judged = judged.or_else(doubt);
                    values.push((name.clone(), judged));
                    self.reaches(&asked, &reaches, &mut reached).await
                }
                Err(why) => {
                    if self.asker.is_lost {
                        values.push((name.clone(), None));
                    }
                    Err(why)
                }
            };
            if went.as_ref().is_err_and(|why| why == REFUSED) {
                // The right one again, as many servers count the wrong ones in a row.
                went = self.asker.look_between().await;
                let judged = Judged::Unclear(REFUSED.to_string());
                values.push((name.clone(), Some(judged)));
            }
            for judged in reached {
                match judged {
                    Judged::Reacts(_) => proven.push((name.clone(), Some(judged))),
                    _ => values.push((name.clone(), Some(judged))),
                }
            }
            let is_told = |(it, judged): &(String, Option<Judged>)| *it == name && judged.is_some();
            if went.is_ok() && !values.iter().chain(&proven).any(is_told) {
                went = self.asker.is_limited().await.map(|why| {
                    let judged = why.map(Judged::Unclear);
                    values.extend(judged.map(|it| (name.clone(), Some(it))));
                });
            }
            if let Err(why) = went {
                // Nothing came of it by then, which is not all that can.
                let is_lost = self.asker.is_lost;
                values.retain(|(it, judged)| *it != name || judged.is_some() || is_lost);
                stopped = Some(why);
                break;
            }
            checked += 1;
        }
        let is_one =
            |(_, judged): &(_, _)| matches!(judged, Some(Judged::Reacts(_) | Judged::Told(..)));
        let reacts = values.iter().any(is_one);
        self.asker.results = values.len();
        let mut last = match &stopped {
            Some(why) if self.asker.is_lost => Err(why.clone()),
            Some(_) => Err(NOT_SURE.to_string()),
            None => self.last(reacts).await,
        };
        self.asker.looked = true;
        if let (Err(why), true) = (&last, self.asker.is_lost) {
            let sure = values.iter().take(self.asker.sure).map(|(name, _)| name);
            checked = sure.collect::<HashSet<_>>().len();
            for (_, judged) in values.iter_mut().skip(self.asker.sure) {
                judged.get_or_insert_with(|| Judged::Unclear(why.clone()));
            }
        }
        // Then it was not sure of the page yet.
        if last.as_ref().is_err_and(|why| why == STOPPED) {
            stopped = last.err();
            last = Err(NOT_SURE.to_string());
        }
        let (mut written, mut xml) = (HashMap::new(), OfEntities::default());
        if stopped.is_none() {
            stopped = self.entities(&base, &mut xml).await.err();
            proven.extend(xml.found.take().map(|(name, it)| (name, Some(it))));
        }
        if stopped.is_none() {
            if !self.plan.is_guarded {
                self.asker.own = None;
            }
            // Before the addresses go out: the scan of their rows asks what is proven.
            for (_, judged) in &proven {
                if let Some(Judged::Reacts(found)) = judged {
                    written.insert(found.finding.id, self.write(found).await);
                }
            }
            let (found, went) = self.addresses(xml.goes_on).await;
            proven.extend(found.into_iter().map(|(name, it)| (name, Some(it))));
            stopped = went.err();
        }
        let mut told: Vec<Checked> = Vec::new();
        let proven = proven.into_iter().map(|(name, it)| (name, it, &Ok(())));
        let values = values.into_iter().map(|(name, it)| (name, it, &last));
        for (name, judged, last) in values.chain(proven) {
            let mut value = Checked {
                name,
                came: Came::Nothing,
                says: None,
                finding: None,
                request: None,
                number: None,
            };
            match (judged, last) {
                (Some(Judged::Reacts(found)), Ok(())) => {
                    let id = Some(found.shown_by.id);
                    value.number = number_of(&self.asker.sender.session, id).await;
                    value.finding = match written.remove(&found.finding.id) {
                        Some(its) => its,
                        None => self.write(&found).await,
                    };
                    (value.came, value.says) = (Came::Reacts, Some(found.says));
                    value.request = id;
                }
                (Some(Judged::Told(says, shown_by)), Ok(())) => {
                    value.request = Some(shown_by.id);
                    value.number = number_of(&self.asker.sender.session, value.request).await;
                    (value.came, value.says) = (Came::Reacts, Some(says));
                }
                (Some(Judged::Reacts(_) | Judged::Told(..)), Err(why)) => {
                    (value.came, value.says) = (Came::Unclear, Some(why.clone()));
                }
                (Some(Judged::Unclear(why)), _) => {
                    (value.came, value.says) = (Came::Unclear, Some(why));
                }
                (Some(Judged::Once(says, shown_by)), _) => {
                    value.request = Some(shown_by.id);
                    value.number = number_of(&self.asker.sender.session, value.request).await;
                    (value.came, value.says) = (Came::Unclear, Some(says));
                }
                (None, _) => {}
            }
            let came_once = value.came == Came::Unclear && value.request.is_some();
            match told.iter_mut().find(|it| it.name == value.name) {
                Some(listed) if listed.came == Came::Nothing => *listed = value,
                // With what a person can look at, in place of a why alone.
                Some(listed)
                    if came_once && listed.came == Came::Unclear && listed.request.is_none() =>
                {
                    *listed = value;
                }
                // Of a value that is told already, only that and a finding is news.
                Some(_) if value.came != Came::Reacts && !came_once => {}
                _ => told.push(value),
            }
        }
        let refusal = self.asker.refusal(&base);
        let refusal = refusal.filter(|_| told.iter().all(|it| it.came != Came::Reacts));
        for value in told.iter_mut().filter(|it| it.came == Came::Nothing) {
            if let Some(why) = &refusal {
                (value.came, value.says) = (Came::Unclear, Some(why.clone()));
            }
        }
        told.sort_by_key(|it| it.came);
        let of = count_of(self.plan.inputs.len(), "value");
        let done = format!("{checked} of {of}");
        let stopped = stopped.map(|why| ended_early(&done, &why, self.asker.sent));
        let mut says = in_words(self.plan.inputs.len(), &told, stopped, refusal);
        for it in xml.says.into_iter().chain(self.plan.not_tried()) {
            says += &format!(" {it}.");
        }
        says += &self.asker.made();
        Ok(Outcome {
            says,
            checked,
            sent: self.asker.sent,
            values: told,
        })
    }

    /// The request as it is once more. One server of several can fail, and its
    /// turn comes, or the page is another one by now.
    async fn last(&mut self, reacts: bool) -> Result<(), String> {
        let times = if reacts { TURNS } else { 1 };
        let later = self.plan.entity_sends() + self.plan.address_sends();
        let left = self.plan.sends() - self.plan.and_between(later) - self.asker.sent;
        for _ in 0..times.min(left) {
            self.asker.look().await?;
        }
        Ok(())
    }

    /// How a value reacts. None when nothing shows that it does.
    async fn check(&mut self, asked: &mut Asked) -> Result<Option<Judged>, Ended> {
        let input = asked.input.clone();
        for (sign, named) in SIGNS {
            // One opens something, and two are one letter of it. Then more of
            // them: a page can have the word with one quote behind it.
            let times = |round: usize| (sign.repeat(2 * round + 1), sign.repeat(2 * round + 2));
            let echo = echo(&[sign, &asked.word]);
            match self.pairs(asked, [0, 1, 2].map(times), &echo, true).await? {
                Pair::Nothing => {}
                Pair::Unclear(why) => return Ok(Some(Judged::Unclear(why))),
                Pair::Differ(one, two) => {
                    let title = format!("{} reacts to {named}", input.name);
                    let why = "The server reads the sign as a part of a query, a pattern or a \
                               script, and not as text.";
                    let two = (&*sign.repeat(2), two);
                    let found = self.found(title, Severity::Medium, why, (sign, one), two);
                    return Ok(Some(found.await));
                }
            }
        }
        let word = &asked.word;
        let (ways, (one, two), title, why) = match input.is_number() {
            // Only what works them out has one answer for all three.
            true => (
                [("/0", "/1"), ("/(1-1)", "/(2-1)"), ("/(3-3)", "/(3-2)")]
                    .map(|(zero, one)| (zero.to_string(), one.to_string())),
                ("/0", "/1"),
                format!("{} is worked out", input.name),
                "The server works out what stands in the value. Often it is in a query of a \
                 database without quotes around it.",
            ),
            // A column to sort by has no quotes around it either.
            false => (
                [
                    (format!("/{word}*/"), format!("/*{word}*/")),
                    (format!("- {word}\n"), format!("-- {word}\n")),
                    (format!("/{word}\n{word}*/"), format!("/*{word}\n{word}*/")),
                ],
                ("/x*/", "/*x*/"),
                format!("{} reacts to a comment", input.name),
                "The server steps over a comment in the value, as a database does. Often the \
                 value is a name in a query, such as the column to sort by.",
            ),
        };
        let all: Vec<&str> = ways
            .iter()
            .flat_map(|(one, two)| [&**one, &**two])
            .collect();
        let echo = echo(&all);
        match self.pairs(asked, ways, &echo, false).await? {
            Pair::Nothing => {}
            Pair::Unclear(why) => return Ok(Some(Judged::Unclear(why))),
            Pair::Differ(its, other) => {
                let found = self.found(title, Severity::High, why, (one, its), (two, other));
                return Ok(Some(found.await));
            }
        }
        if input.is_id() {
            if let Some(judged) = self.path(asked).await? {
                return Ok(Some(judged));
            }
        }
        if let Some(judged) = self.templates(asked).await? {
            return Ok(Some(judged));
        }
        if self.plan.operators && input.part != Part::Path {
            if let Some(judged) = self.operator(asked).await? {
                return Ok(Some(judged));
            }
        }
        match input.can_come_back() {
            true => self.page(asked).await,
            false => Ok(None),
        }
    }

    /// Sends the first of a pair, which has to be answered in another way than
    /// the request, and the second, which must not. `plain` when it may be
    /// answered as letters that mean nothing, and the first may not.
    async fn pairs(
        &mut self,
        asked: &mut Asked,
        pairs: [(String, String); ROUNDS],
        echo: &Regex,
        plain: bool,
    ) -> Result<Pair, Ended> {
        let by_status = self.asker.by_status;
        let pair = self.rounds(asked, pairs, echo, plain).await;
        self.asker.by_status = by_status;
        pair
    }

    async fn rounds(
        &mut self,
        asked: &mut Asked,
        pairs: [(String, String); ROUNDS],
        echo: &Regex,
        plain: bool,
    ) -> Result<Pair, Ended> {
        let mut opened = Vec::new();
        let mut shown: Option<(Answer, Answer)> = None;
        for (round, (one, two)) in pairs.into_iter().enumerate() {
            let mut answers = [None, None];
            // The order turns: every second request can have a broken server.
            for at in if round == 1 { [1, 0] } else { [0, 1] } {
                let text = if at == 0 { &one } else { &two };
                let asks = asked.input.put(&self.plan.request, "", text);
                let mut fits = false;
                if let Some(answer) = self.asker.send(&asks).await? {
                    fits = match at {
                        0 => {
                            let was = shown.as_ref().map(|(it, _)| it.status);
                            was.is_none_or(|it| it == answer.status)
                                && self.is_open(asked, &answer, text, echo, plain).await?
                        }
                        _ => self.is_closed(asked, &answer, text, echo, plain).await,
                    };
                    if at == 0 {
                        opened.push(Arc::clone(&answer));
                    }
                    answers[at] = Some(answer);
                }
                match round {
                    _ if fits => {}
                    0 => return Ok(Pair::Nothing),
                    _ => return Ok(Pair::Unclear(self.asker.unclear())),
                }
            }
            if let ([Some(one), Some(two)], None) = (answers, &shown) {
                shown = Some((one, two));
            }
        }
        if let (Some(moves), None) = (self.asker.moves.clone(), self.asker.by_status) {
            let echo = echo.clone();
            let share = move || moves.share(&opened, &echo);
            if tokio::task::spawn_blocking(share).await.ok() != Some(true) {
                return Ok(Pair::Unclear(MOVES.to_string()));
            }
        }
        Ok(shown.map_or(Pair::Nothing, |(one, two)| Pair::Differ(one, two)))
    }

    /// Whether a sign got an answer that neither the request gets nor letters.
    async fn is_open(
        &mut self,
        asked: &mut Asked,
        answer: &Answer,
        text: &str,
        echo: &Regex,
        plain: bool,
    ) -> Result<bool, Ended> {
        let beside = |other: &str| [other, text].map(|it| lengths(&asked.input.value, it));
        let (as_it_is, with_word) = (beside(""), beside(&asked.word));
        let base = &asked.base;
        // Another status tells enough, whatever else changes in the page.
        if self.asker.moves.is_some() && answer.status != base.status {
            self.asker.by_status = Some(MOVES);
        }
        if is_a_filter(answer, base)
            || self.asker.alike_but(base, answer, echo, as_it_is).await != Some(false)
        {
            return Ok(false);
        }
        if !plain {
            return Ok(true);
        }
        Ok(match self.plain(asked).await? {
            Some(plain) => {
                // Nobody asked twice for the page that letters get, so it can change by
                // itself although that of the request does not.
                if answer.status != asked.base.status && answer.status != plain.status {
                    self.asker.by_status = Some(MOVES);
                }
                let like = self.asker.alike_but(&plain, answer, echo, with_word);
                like.await == Some(false)
            }
            None => false,
        })
    }

    /// The answer to the value with letters behind it.
    async fn plain(&mut self, asked: &mut Asked) -> Result<Option<Answer>, Ended> {
        if asked.plain.is_none() {
            let asks = asked.input.put(&self.plan.request, "", &asked.word);
            asked.plain = self.asker.send(&asks).await?;
        }
        Ok(asked.plain.clone())
    }

    async fn is_closed(
        &mut self,
        asked: &Asked,
        answer: &Answer,
        text: &str,
        echo: &Regex,
        plain: bool,
    ) -> bool {
        let plain = asked.plain.as_ref().filter(|_| plain);
        let base = Some((&asked.base, ""));
        let plain = plain.map(|it| (it, &*asked.word));
        for (like, behind) in [base, plain].into_iter().flatten() {
            let lengths = [behind, text].map(|it| lengths(&asked.input.value, it));
            if self.asker.alike_but(like, answer, echo, lengths).await == Some(true) {
                return true;
            }
        }
        false
    }

    /// Whether `../` in an id leads back to it, as it does where the id is put
    /// in the address of another request.
    async fn path(&mut self, asked: &Asked) -> Result<Option<Judged>, Ended> {
        let (input, request) = (&asked.input, self.plan.request.clone());
        let mut shown = Vec::new();
        for round in 0..2 {
            let (one, two) = (short(), short());
            // Behind a `?` it is no path any more. What tidies up a path, or
            // takes the last part of it, reads on.
            let (back, other, query) = (
                format!("{one}/../"),
                format!("{one}/../{two}"),
                format!("{one}?/../"),
            );
            let ways = [(&back, true), (&other, false), (&query, false)];
            let echo = echo(&[&other, &query, &back]);
            for (text, leads_back) in ways.into_iter().take(3 - round) {
                let answer = self.asker.send(&input.put(&request, text, "")).await?;
                let like = match &answer {
                    Some(answer) => self.asker.alike(&asked.base, answer, &echo).await,
                    None => None,
                };
                match answer.filter(|_| like == Some(leads_back)) {
                    Some(answer) => shown.push(answer),
                    None if round == 0 => return Ok(None),
                    None => return Ok(Some(Judged::Unclear(self.asker.unclear()))),
                }
            }
        }
        let title = format!("{} is read as a path", input.name);
        let why = "The server puts the value in the address of another request, so ../ can reach \
                   what is not meant for it.";
        let other = (&*format!("x/../x{}", input.value), shown.remove(1));
        let back = (&*format!("x/../{}", input.value), shown.remove(0));
        let found = self.found(title, Severity::Medium, why, back, other);
        Ok(Some(found.await))
    }

    /// Whether the server works out what a template would.
    async fn templates(&mut self, asked: &Asked) -> Result<Option<Judged>, Ended> {
        // Those that no engine reads as a mistake of its own beside each other. MySQL
        // takes `#` for a comment up to the end of the line: without a line break behind
        // it, the statement loses its WHERE and changes each row.
        for marks in [[("{{", "}}"), ("${", "}")], [("#{", "}"), ("<%=", "%>")]] {
            let mut shown = None;
            for round in 0..2 {
                let number = || rand::thread_rng().gen_range(1_001..10_000_u64);
                let (one, two) = (number(), number());
                let text = marks.map(|(open, close)| format!("{open}{one}*{two}{close}"));
                let text = text.concat() + "\n";
                let asks = asked.input.put(&self.plan.request, "", &text);
                let mut product = None;
                if let Some(answer) = self.asker.send(&asks).await? {
                    let (base, its) = (Arc::clone(&asked.base), Arc::clone(&answer));
                    let look = move || match number_in(&base, one * two) {
                        None => number_in(&its, one * two),
                        Some(_) => None,
                    };
                    let has = tokio::task::spawn_blocking(look).await.ok().flatten();
                    product = has.map(|it| (answer, it, format!("{one}*{two}")));
                }
                match product {
                    Some(product) => shown = shown.or(Some(product)),
                    None if round == 0 => break,
                    None => return Ok(Some(Judged::Unclear(self.asker.unclear()))),
                }
            }
            if let Some((answer, product, sum)) = shown {
                let title = format!("{} is run as a template", asked.input.name);
                let says = format!("{title}: {sum} gives {product}");
                let why = "A template engine or an expression language reads the value, which \
                           often leads to code on the server.";
                return Ok(Some(Judged::Reacts(Box::new(Found {
                    finding: self.finding(title, Severity::High, &says, why, &product, &answer),
                    says,
                    shown_by: answer,
                    control: Some((asked.base.id, Shows::Text(product))),
                    leads_to: None,
                }))));
            }
        }
        Ok(None)
    }

    /// Whether a sign comes back in a page as it was sent, by the rule of the
    /// scanner. That one can have listed the value a moment ago.
    async fn page(&mut self, asked: &Asked) -> Result<Option<Judged>, Ended> {
        let word = &asked.word;
        let markup = format!("{word}<{word}>");
        // Often one of them is escaped and another is not. A quote needs more behind it, or
        // the rule takes it for one of the page.
        let signs = vec![
            markup.clone(),
            format!("{word}\"{word}"),
            format!("{word}'{word}"),
        ];
        let (found, answer) = self.comes_back(asked, signs).await?;
        let Some(answer) = answer.filter(|_| found.is_none()) else {
            return Ok(found);
        };
        let look = move || returned_input::is_in_a_script(&answer, &markup);
        if !tokio::task::spawn_blocking(look).await.unwrap_or_default() {
            return Ok(None);
        }
        // The word behind it keeps the script from ending here.
        let ends = vec![format!("{word}</script{word}")];
        Ok(self.comes_back(asked, ends).await?.0)
    }

    /// What the rule finds of each of these, as if it had been sent alone, and the answer
    /// to them all.
    async fn comes_back(
        &mut self,
        asked: &Asked,
        signs: Vec<String>,
    ) -> Result<(Option<Judged>, Option<Answer>), Ended> {
        let input = &asked.input;
        let asks = input.put(&self.plan.request, "", &signs.concat());
        let Some(answer) = self.asker.send(&asks).await? else {
            return Ok((None, None));
        };
        let alone = signs.into_iter().map(|sign| {
            let (mut record, asks) = ((*answer).clone(), input.only(&self.plan.request, &sign));
            record.path = asks.request.path;
            record.request.body_preview = asks.request.body;
            record
        });
        let alone: Vec<_> = alone.collect();
        let store = Arc::clone(&self.asker.sender.session.store);
        let word = asked.word.clone();
        let look = move || {
            let found = |it| returned_input::findings(&store, it, |_| false);
            // Another value of the request can come back too.
            let mut found = alone.iter().flat_map(found);
            found.find(|it| it.evidence.contains(&word))
        };
        let found = tokio::task::spawn_blocking(look).await.ok().flatten();
        let found = found.map(|mut finding| {
            finding.path = answer.path.clone();
            Judged::Reacts(Box::new(Found {
                says: finding.title.clone(),
                finding,
                shown_by: Arc::clone(&answer),
                control: None,
                leads_to: None,
            }))
        });
        Ok((found, Some(answer)))
    }

    /// What an answer shows beside another one, each with what was sent for it.
    async fn found(
        &self,
        title: String,
        severity: Severity,
        why: &str,
        (sent, answer): (&str, Answer),
        (harmless, control): (&str, Answer),
    ) -> Judged {
        let status = |it: &Answer| it.status.unwrap_or_default();
        let (its, other) = (status(&answer), status(&control));
        let says = match its == other {
            true => format!("{title}: {sent} gives another answer than {harmless}"),
            false if harmless == WRONG => {
                format!("{title}: {sent} gives {its}, {harmless} {other}")
            }
            false => format!("{title}: {sent} gives {its}, {harmless} gives {other}"),
        };
        let (one, two) = (Arc::clone(&control), Arc::clone(&answer));
        let moves = self.asker.moves.clone();
        let echo = echo(&[sent, harmless]);
        let evidence = tokio::task::spawn_blocking(move || {
            let found = compare((&*one).into(), (&*two).into());
            match moves {
                Some(moves) => moves.first_new(&one, &two, &echo),
                None => in_body(&found)
                    .filter(|it| !it.noise)
                    .find_map(|it| it.new.clone()),
            }
        });
        let evidence = evidence.await.ok().flatten().unwrap_or_default();
        Judged::Reacts(Box::new(Found {
            finding: self.finding(title, severity, &says, why, &evidence, &answer),
            says,
            control: (its != other).then_some((control.id, Shows::Status(its))),
            leads_to: None,
            shown_by: answer,
        }))
    }

    fn finding(
        &self,
        title: String,
        severity: Severity,
        says: &str,
        why: &str,
        evidence: &str,
        shown_by: &TransactionRecord,
    ) -> ScannerFinding {
        ScannerFinding {
            id: Uuid::new_v4(),
            record_id: shown_by.id,
            found_at: Utc::now(),
            rule_id: format!("{AGENT_RULE_PREFIX}{INPUTS}"),
            severity,
            category: INPUTS.to_string(),
            title,
            detail: format!("{says}. It did so each time. {why}"),
            // Before the cut, or half a password stays.
            evidence: text_without(evidence, &self.plan.secrets)
                .chars()
                .take(MOST_EVIDENCE)
                .collect(),
            scheme: shown_by.scheme.clone(),
            host: shown_by.host.clone(),
            // Without the sign, so that a second check finds it listed.
            path: without(&self.plan.request.request.path, &self.plan.secrets),
            location: None,
            check: None,
            steps: None,
            hidden: false,
            also_at: Vec::new(),
            digest: String::new(),
            edit: None,
        }
    }

    /// Lists a finding, and gives its id or that of the listed one.
    async fn write(&self, found: &Found) -> Option<Uuid> {
        let (state, session) = (&self.asker.sender.state, &self.asker.sender.session);
        let mut finding = found.finding.clone();
        if let Some((control, shows)) = found.control.clone() {
            let shown_by = &found.shown_by;
            let check =
                FindingCheck::new(state, session, shown_by, Some(control), Some(vec![shows]));
            finding.check = check.await.ok().flatten();
            if let Some(check) = &mut finding.check {
                check.control = without(&check.control, &self.plan.secrets);
                check.leads_to = found.leads_to.clone();
            }
        }
        let generation = session.scanner.clear_generation();
        let mut id = session.list_finding(finding.clone(), generation).await;
        if id.is_none() {
            id = session.scanner.listed_as(&finding).await;
            // A retest can have said "Gone" of it since.
            if let Some(listed) = session.scanner.get(id?).await {
                let shown_by = &found.shown_by;
                let sign_in = place_of(shown_by)
                    .ok()
                    .and_then(|place| state.sign_ins.carried(&shown_by.request.headers, &place));
                let control = found.control.as_ref().map(|(id, _)| *id);
                let again = recheck::Checked::found_again(shown_by.id, control, sign_in);
                session.scanner.set_checked(&listed, again).await;
            }
        }
        session.schedule_state_persist();
        id
    }
}

/// The requests that the findings of the checks are of. A Retest sends one again
/// as the person or the agent, so its row has no note of a check, and the passive
/// scan would say of it what the finding says. The live scan, a rescan and the load
/// of a journal all ask here, also for what the rows with a note show.
#[derive(Default)]
pub(crate) struct Retested {
    asked: HashSet<[String; 5]>,
    /// The endpoints and the names of the values that lead to another site.
    leads: Vec<([String; 4], String)>,
    /// What the other checks found.
    others: Vec<ScannerFinding>,
}

impl Retested {
    pub(crate) async fn of(session: &SessionContext) -> Self {
        let mut all = Self::default();
        for finding in session.scanner.of_checks().await {
            let record = session.store.get(finding.record_id).await;
            all.add(finding, record);
        }
        all
    }

    /// `record` is the row of the finding, with its body.
    pub(crate) fn add(&mut self, finding: ScannerFinding, record: Option<TransactionRecord>) {
        if finding.category != INPUTS {
            self.others.push(finding);
        } else if let Some(record) = record {
            self.asked.insert(Self::asked(&record));
            if let Some(name) = finding.title.strip_suffix(LEADS_AWAY) {
                self.leads
                    .push((Self::endpoint(&record), name.to_lowercase()));
            }
        }
    }

    fn endpoint(record: &TransactionRecord) -> [String; 4] {
        let path = record.path.split('?').next().unwrap_or_default();
        [&record.method, &record.scheme, &record.host, path].map(str::to_string)
    }

    fn asked(record: &TransactionRecord) -> [String; 5] {
        let body = &record.request.body_preview;
        [
            &record.method,
            &record.scheme,
            &record.host,
            &record.path,
            body,
        ]
        .map(String::clone)
    }

    pub(crate) fn leave_out(&self, record: &TransactionRecord, found: &mut Vec<ScannerFinding>) {
        found.retain(|it| {
            !other_site::is_its_own(it, record, &self.others)
                && !token::is_its_own(it, record, &self.others)
        });
        let is_its_own = |it: &ScannerFinding| is_proved_by_inputs(it, record);
        if found.iter().any(is_its_own) && self.asked.contains(&Self::asked(record)) {
            found.retain(|it| !is_its_own(it));
        }
        // An address at the OAST server in a value that is proven to lead away.
        if record.notes.iter().any(|it| it == INPUTS_NOTE) {
            let is_proven = |it: &ScannerFinding| {
                let detail = it.detail.to_lowercase();
                let mut leads = self.leads.iter();
                leads.any(|(at, name)| {
                    detail.contains(&format!("'{name}'")) && *at == Self::endpoint(record)
                })
            };
            found.retain(|it| it.title != OPEN_REDIRECT || !is_proven(it));
        }
    }
}

fn in_words(
    values: usize,
    told: &[Checked],
    stopped: Option<String>,
    refusal: Option<String>,
) -> String {
    let is_unclear = |it: &&Checked| it.came == Came::Unclear && it.says != refusal;
    let whys: Vec<_> = told.iter().filter(is_unclear).collect();
    let reacted = told.iter().filter(|it| it.came == Came::Reacts);
    let reacted = reacted.map(|it| &it.name).collect::<HashSet<_>>().len();
    let of = count_of(values, "value");
    let mut says = Vec::new();
    match (stopped, reacted) {
        (Some(stopped), _) => says.push(stopped),
        (None, 0) if whys.len() == values => {}
        (None, 0) => {
            says.push(
                refusal
                    .clone()
                    .unwrap_or_else(|| "Nothing reacted".to_string()),
            );
        }
        (None, _) => says.push(format!("{reacted} of {of} reacted")),
    }
    if let Some(first) = whys.first() {
        let unclear = format!("{} unclear", count_of(whys.len(), "value"));
        let one = first
            .says
            .as_ref()
            .filter(|_| whys.iter().all(|it| it.says == first.says))
            // It stands there already, as why the check ended.
            .filter(|why| !says.iter().any(|it| it.ends_with(&***why)));
        says.push(match one {
            Some(why) => format!("{unclear}: {why}"),
            None => unclear,
        });
    }
    format!("{}.", says.join(". "))
}

/// Says what a check would send, or runs it and comes back with what it found.
pub async fn check(
    State(state): State<Arc<AppState>>,
    allowed: Allowed,
    headers: HeaderMap,
    Json(asked): Json<CheckInputs>,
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
    asked: CheckInputs,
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
    });
    if let Some(says) = plan.addresses() {
        answer["addresses"] = says.into();
    }
    let tries = plan.tries();
    if !tries.is_empty() {
        answer["tries"] = tries.into();
    }
    if asked.preview {
        answer["preview"] = true.into();
        answer["values"] = plan.names().into();
        answer["left_out"] = plan.left_out.into();
        answer["can_change"] = plan.can_change().into();
        answer["can_lock"] = plan.warns().is_some().into();
        answer["usual"] = plan.usual().into();
        answer["planned"] = plan.sends().into();
        return Ok(answer);
    }
    if let Some(why) = plan.refuses(agent_token(headers).is_some(), &asked) {
        return Err(refused(why));
    }
    let changed = |why| (StatusCode::CONFLICT, why).into_response();
    is_as_allowed(allowed, || plan.reads()).map_err(changed)?;
    wait_for(state, session, headers, INPUTS_NOTE, |sender| async move {
        let (sign_in, place) = (&plan.sign_in, &plan.place);
        let (request, is_signed_out) = (&plan.request, plan.is_signed_out);
        let mut asker = Asker::new(sender, sign_in, place, request, is_signed_out, plan.sends());
        (asker.captured, asker.can_lock) = (plan.captured.clone(), can_lock(&plan.secrets));
        asker.has_to_come_again = has_to_come_again(&plan.secrets);
        (asker.signs_in, asker.in_a_row) = (plan.signs_in, plan.is_guarded.then_some(0));
        let run = Run { asker, plan };
        let outcome = serde_json::json!(run.go().await?);
        for (name, value) in outcome.as_object().into_iter().flatten() {
            answer[name] = value.clone();
        }
        Ok(answer)
    })
    .await
}

#[cfg(test)]
#[path = "inputs_tests.rs"]
mod tests;
