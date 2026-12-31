//! Check change: whether a request that can change something does so when
//! another account sends it. What the server answers proves nothing: some say
//! 200 and do nothing, and some say 404 and do it. So a GET that shows the thing,
//! or a query of GraphQL, goes out as its owner, twice before the write and once
//! after it, and what differs by then tells. Where nothing does it goes out
//! again, a moment later.
//! The write goes out once, whatever comes of it.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::{atomic::Ordering, Arc, LazyLock},
    time::Duration,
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
use uuid::Uuid;

use super::{
    cache::out_of_a_cache,
    credentials, ended_early, is_conditional, named, session_load_error,
    verdict::{
        graphql_error, holds, in_body, is_of_a_form, is_time_spent, may_be_the_token, plain,
        OWNERS_TOKEN, OWN_DIFFER,
    },
    wait_for, with_why, Sender, Sent, STOPPED,
};
use crate::{
    agent::acts::{is_as_allowed, Allowed},
    api::{agent_token, version_to_send_again},
    at_once::AtOnceRequest,
    graphql,
    model::{EditableRequest, RequestTargetOverride, TrafficKind, TransactionRecord, CHANGE_NOTE},
    recheck::{asks_password, is_cut},
    recon_sources::entity_decode,
    response_changes::{compare, is_a_moment, text, Change, Stopped},
    service_map_openapi::static_path,
    session::SessionContext,
    sign_ins::{
        self, is_against_forgery, is_same_account, looks_signed_out, may_sign_in, newer_one,
        place_of, put_as, SignIns,
    },
    state::AppState,
};

mod also;
pub(crate) mod at_once;
mod forged;
mod without;

pub(super) use forged::needs;
use without::Part;

const MOST_LOOKS: usize = 10;
/// Of those that no address tells, for the person to choose from.
const MOST_OTHERS: usize = 50;
/// The queries of GraphQL whose bodies are read to list each once.
const MOST_QUERIES: usize = 200;
/// Two looks, the write, and a look, and another where that shows no change, or
/// one of another site, which has to be there still.
const SENDS: usize = 5;
/// A queue or a cache can take a moment after the server has said yes.
const LATER: Duration = Duration::from_secs(2);
/// Changes that an answer names, and how much of each value.
const MOST_CHANGES: usize = 20;
const LONGEST_VALUE: usize = 200;

pub(crate) const NO_LOOK: &str =
    "HTTP has no request that reads this. Open the page that does, then try again.";
/// Stands for a value that signs somebody in.
const HIDDEN: &str = "(hidden)";
const RULE: &str = "A Replace rule changed the sign-in";
/// Where a change is told by the status alone.
const STATUS: &str = "HTTP status";
const STOOD: &str = "Every value sent stood there before. Type another value.";

// A misspelled `as` would send the request as whoever it is of.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckChange {
    pub session_id: Uuid,
    /// The request that can change something, as Replay sends one.
    pub request: EditableRequest,
    #[serde(default)]
    pub target: Option<RequestTargetOverride>,
    #[serde(default)]
    pub source_transaction_id: Option<Uuid>,
    #[serde(default)]
    pub http_version: Option<String>,
    /// The name of a saved sign-in to send it as. It goes as it is written
    /// without one.
    #[serde(default, rename = "as")]
    pub account: Option<String>,
    #[serde(default)]
    pub signed_out: bool,
    /// As a page of another site can have a browser send it.
    #[serde(default)]
    pub another_site: bool,
    /// The GET of History to look at, by its id or its number: the first that a
    /// preview lists, unless it is given.
    #[serde(default)]
    pub look: Option<String>,
    /// Fields to add to the body, such as a role. What came of them is then all
    /// that the check says.
    #[serde(default)]
    pub also: also::Also,
    /// The one thing that it goes without, as a preview calls it: a field of the body,
    /// a value of the query, a header or a cookie.
    #[serde(default)]
    pub leave_out: Option<String>,
    /// Says what would go out, and sends nothing.
    #[serde(default)]
    pub preview: bool,
}

/// A GET of History, or a query of GraphQL, that shows what the write is about.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct Look {
    pub request: Uuid,
    pub number: u64,
    pub path: String,
    /// `query GetMember`: all of GraphQL have one path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    pub status: Option<u16>,
    /// The saved sign-in whose own request it is, which it goes out as.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

/// What a check sends.
pub(crate) struct Plan {
    pub place: String,
    /// As the account sends it.
    pub write: AtOnceRequest,
    /// Whether it still has a token against forgery of somebody else.
    has_others_token: bool,
    /// The one that was asked for, or all that fit.
    pub looks: Vec<Look>,
    /// The first of those for a field that is added: what it sets is shown to
    /// the account that sends it.
    also_look: Option<Look>,
    /// What else of the host reads anything, where none fits. Which of them
    /// shows the change is for the person to say: another one would show none.
    others: Vec<Look>,
    /// Why there is none. Only a preview goes on without.
    no_look: Option<String>,
    /// Where each field of `also` went.
    also_at: also::Also,
    /// Of a write that goes out as another site.
    forged: Option<forged::Forged>,
    /// All that the write has and can go without.
    parts: Vec<Part>,
    /// The one that it goes without.
    left: Option<Part>,
}

impl Plan {
    /// The page it looks at, and as whom, and how the write goes. Not which
    /// request of it is the newest: a page that loads itself again would never be
    /// let through.
    pub(crate) fn reads(&self) -> Value {
        let look = self.looks.first();
        let look = look.map(|it| (&it.path, &it.operation, &it.owner));
        serde_json::json!((&self.place, look, self.goes()))
    }

    /// As what a write goes and without what, in sentences, where that is not as it is
    /// written.
    pub(crate) fn goes(&self) -> Option<String> {
        let forged = self.forged.as_ref().and_then(|it| it.goes.clone());
        let left = self.left.as_ref().map(Part::warns);
        let all: Vec<_> = forged.into_iter().chain(left).collect();
        (!all.is_empty()).then(|| all.join(" "))
    }

    /// What the write goes without because somebody said so.
    pub(crate) fn left_out(&self) -> Option<&str> {
        self.left.as_ref().map(|it| &*it.name)
    }
}

impl CheckChange {
    /// The error is a sentence for whoever asked.
    pub(crate) async fn plan(
        &self,
        session: &SessionContext,
        state: &AppState,
        by_agent: bool,
    ) -> Result<Plan, String> {
        let method = &*self.request.method;
        if !matches!(method, "POST" | "PUT" | "PATCH" | "DELETE") {
            return Err("This is for a POST, PUT, PATCH or DELETE.".to_string());
        }
        let mut write = AtOnceRequest {
            request: self.request.clone(),
            target: self.target.clone(),
            source_transaction_id: self.source_transaction_id,
            http_version: self.http_version.clone(),
            unspaced: Vec::new(),
        };
        write.check()?;
        let name = self.account.as_deref();
        if name.is_some() && self.signed_out {
            return Err("Send it as an account or signed out, not both.".to_string());
        }
        let place = sign_ins::place(&write.request, write.target.as_ref())?;
        let is_as_written = name.is_none() && !self.signed_out;
        if self.another_site && !(is_as_written && self.also.is_empty()) {
            return Err(
                "As another site it goes out with the person's cookies and the body it has."
                    .to_string(),
            );
        }
        if self.leave_out.is_some() && !self.also.is_empty() {
            return Err("Add a field or leave one out, not both.".to_string());
        }
        let mut has_others_token =
            !is_as_written && put_as(state, session, &mut write.request, name, &place).await?;
        let parts = without::parts(&write.request);
        let left = self.leave_out.as_deref();
        let left = left.map(|name| without::find(&parts, name, self.another_site));
        let left = left.transpose()?.cloned();
        if let Some(left) = &left {
            left.leave_out(&mut write.request);
            // It can be the very token of somebody else.
            has_others_token &= has_a_token(&write.request);
        }
        let forged = match self.another_site {
            true => {
                let name = left.as_ref().map(|it| &*it.name);
                let mut rest = parts.clone();
                rest.retain(|it| Some(&*it.name) != name);
                let write = &mut write.request;
                Some(forged::forge(session, state, write, &place, name, &rest).await?)
            }
            false => None,
        };
        let path = &write.request.path;
        let not_of = |sender| move |_: &_, look: &Look| is_not_of(sender, look);
        let looks_of = |sender| {
            let wanted = not_of(sender);
            looks(session, &state.sign_ins, &place, Some(path), wanted)
        };
        let mut looks = match &self.look {
            Some(look) => vec![Look::named(session, state, &place, look).await?],
            None => looks_of(name).await,
        };
        let mut also_look = None;
        // An own page beside what the agent typed would tell it whose that is.
        let is_known = !(is_as_written && by_agent);
        if self.look.is_none() && is_known && (self.preview || !self.also.is_empty()) {
            let sender = match name {
                Some(name) => Some(name.to_string()),
                None => state.sign_ins.owner(&write.request.headers, &place),
            };
            let is_own = |record: &TransactionRecord, look: &Look| {
                look.owner.is_some() && look.owner == sender
                    || is_same_account(&record.request.headers, &write.request.headers)
            };
            let mut own = self::looks(session, &state.sign_ins, &place, Some(path), is_own).await;
            let rest = looks
                .iter()
                .filter(|it| own.iter().all(|own| own.request != it.request));
            let rest: Vec<_> = rest.cloned().collect();
            own.extend(rest);
            own.sort_by_key(|it| address(&it.path).0 != address(path).0);
            also_look = own.first().filter(|_| !looks.is_empty()).cloned();
            if !self.also.is_empty() {
                looks = own;
            }
        }
        let no_look = if !looks.is_empty() {
            None
        } else if name.is_some() && !looks_of(None).await.is_empty() {
            let name = name.unwrap_or_default();
            Some(format!(
                "HTTP has only {name}'s own requests that read this. Send it as another account."
            ))
        } else {
            Some(NO_LOOK.to_string())
        };
        if let Some(why) = no_look.clone().filter(|_| !self.preview) {
            return Err(why);
        }
        let others = match no_look.as_deref() {
            Some(NO_LOOK) => {
                self::looks(session, &state.sign_ins, &place, None, not_of(name)).await
            }
            _ => Vec::new(),
        };
        let mut also_at = also::Also::new();
        if !self.also.is_empty() {
            let look = looks.first().map(|it| it.request);
            let shown = session.store.get(look.unwrap_or_default()).await;
            also_at = also::add(&mut write.request, &self.also, shown.as_ref())?;
        }
        Ok(Plan {
            place,
            write,
            has_others_token,
            looks,
            also_look,
            others,
            no_look,
            also_at,
            forged,
            parts,
            left,
        })
    }
}

/// Whether a write has a token against forgery, by its name.
fn has_a_token(write: &EditableRequest) -> bool {
    let body = write.body_bytes();
    let mut headers = write.headers.iter();
    headers.any(|it| is_against_forgery(&it.name))
        || is_against_forgery(&write.path)
        || is_against_forgery(&String::from_utf8_lossy(&body))
}

impl Look {
    /// "Looks at GET https://shop.example.com/me as ada", for a card.
    pub(crate) fn line(&self, place: &str, shown: impl Fn(&str) -> String) -> String {
        let what = self.operation.as_deref();
        let what = what.map_or("GET".to_string(), &shown);
        let owner = self.owner.iter().map(|name| format!(" as {name}"));
        let owner: String = owner.collect();
        format!("Looks at {what} {place}{}{owner}", shown(&self.path))
    }

    /// The one that was asked for, by its id or its number.
    async fn named(
        session: &SessionContext,
        state: &AppState,
        place: &str,
        look: &str,
    ) -> Result<Self, String> {
        let id = named(session, look).await?;
        let read = |record: &TransactionRecord| Self::of(record, &state.sign_ins, place);
        let look = session.store.read_without_bodies(&[Some(id)], read).await;
        look.into_iter().next().flatten().ok_or_else(|| {
            format!(
                "Look at a signed-in GET or GraphQL query of {place} that was answered with 2xx."
            )
        })
    }

    fn of(record: &TransactionRecord, sign_ins: &SignIns, place: &str) -> Option<Self> {
        let headers = &record.request.headers;
        let only_reads = match &record.graphql {
            Some(graphql) => graphql.does == graphql::Kind::Query,
            None => record.method == "GET",
        };
        let shows = matches!(record.kind, TrafficKind::Http)
            && only_reads
            && matches!(record.status, Some(200..=299))
            && record.cut_off().is_none()
            && !record.is_a_guess()
            && may_sign_in(headers)
            && place_of(record).is_ok_and(|it| it == place);
        shows.then(|| Self {
            request: record.id,
            number: record.sequence,
            path: record.path.clone(),
            operation: record.graphql.as_ref().and_then(|it| it.title()),
            status: record.status,
            owner: sign_ins.owner(headers, place),
        })
    }
}

/// A path without the slash at its end, and its query.
fn address(path: &str) -> (&str, &str) {
    let path = path.split('#').next().unwrap_or_default();
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    (path.trim_end_matches('/'), query)
}

/// The GETs of the path itself and the queries of its GraphQL, then the GETs of
/// the path above it, the newest first, or without a path all but files.
async fn looks(
    session: &SessionContext,
    sign_ins: &SignIns,
    place: &str,
    path: Option<&str>,
    wanted: impl Fn(&TransactionRecord, &Look) -> bool,
) -> Vec<Look> {
    let without_query = |path: &str| address(path).0.to_string();
    let most = path.map_or(MOST_OTHERS, |_| MOST_LOOKS);
    let path = path.map(without_query);
    let of = |record: &TransactionRecord| {
        Look::of(record, sign_ins, place).filter(|look| wanted(record, look))
    };
    let read = |record: &TransactionRecord| {
        let at = without_query(&record.path);
        let Some(path) = &path else {
            let look = of(record).filter(|_| !static_path(&at));
            return look.map(|look| (false, look));
        };
        let above = path.rsplit_once('/').map_or("", |(above, _)| above);
        if at != *path && (at != above || record.graphql.is_some()) {
            return None;
        }
        of(record).map(|look| (at != *path, look))
    };
    let ids = session.store.ids().await;
    let ids: Vec<_> = ids.into_iter().rev().map(Some).collect();
    let found = session.store.read_without_bodies(&ids, read).await;
    let mut found: Vec<_> = found.into_iter().flatten().collect();
    found.sort_by_key(|(is_above, _)| *is_above);
    // Two queries of one name can be about two things, which their bodies tell.
    let queries = found.iter().filter(|(_, look)| look.operation.is_some());
    let queries = queries.map(|(_, look)| look.request).take(MOST_QUERIES);
    let asks = |asks: &mut HashMap<Uuid, String>, record: &TransactionRecord| {
        asks.insert(
            record.id,
            record.request.text().unwrap_or_default().into_owned(),
        );
    };
    let visited = session
        .store
        .visit_these(queries.collect(), HashMap::new(), asks);
    let mut asks = visited.await.unwrap_or_default().0;
    let mut seen = HashSet::new();
    let found = found.into_iter().map(|(_, look)| look).filter(|look| {
        let asks = asks.remove(&look.request);
        seen.insert((
            look.path.clone(),
            look.operation.clone(),
            asks,
            look.owner.clone(),
        ))
    });
    found.take(most).collect()
}

/// `sender` sends the write, so what it was shown before says nothing of what is
/// somebody else's.
fn is_not_of(sender: Option<&str>, look: &Look) -> bool {
    sender.is_none() || look.owner.as_deref() != sender
}

// ── What it says ──

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Changed,
    Unchanged,
    Refused,
    /// Nothing can be said. In doubt it is this one.
    Unclear,
    /// It stopped before the write.
    NotSent,
    /// It went out as another site: `why` and the changes say what came of it, and
    /// whether that is a bug is for who reads them.
    Sent,
}

/// What the owner is given now in place of what it was.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Seen {
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<String>,
    /// `-1`: how far a number went between the two looks before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by_itself: Option<String>,
}

/// A number that changes without a write too, such as a stock that others buy
/// from. It has the write in it where it went further than that.
struct Moved {
    seen: Seen,
    by_itself: f64,
    now: f64,
}

#[derive(Clone, Debug, Serialize)]
struct Judged {
    verdict: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
    changes: Vec<Seen>,
    /// How many changes there are besides these.
    more: usize,
    /// The fields of `also` that took effect.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    set: Vec<String>,
    /// What it says is held to a later look: this one can be an old page.
    #[serde(skip)]
    may_come: bool,
}

impl Judged {
    fn new(verdict: Outcome, why: impl Into<Option<String>>) -> Self {
        Self {
            verdict,
            why: why.into(),
            changes: Vec::new(),
            more: 0,
            set: Vec::new(),
            may_come: false,
        }
    }

    fn unclear(why: impl Into<String>) -> Self {
        Self::new(Outcome::Unclear, why.into())
    }

    fn changed(mut changes: Vec<Seen>) -> Self {
        let more = changes.len().saturating_sub(MOST_CHANGES);
        changes.truncate(MOST_CHANGES);
        for change in &mut changes {
            for value in [&mut change.old, &mut change.new].into_iter().flatten() {
                if let Some((end, _)) = value.char_indices().nth(LONGEST_VALUE) {
                    value.truncate(end);
                    value.push('…');
                }
            }
        }
        Self {
            changes,
            more,
            ..Self::new(Outcome::Changed, None)
        }
    }
}

fn is_gone(look: &TransactionRecord) -> bool {
    matches!(look.status, Some(404 | 410))
}

/// Why the owner's GET shows nothing, by an answer to it from before.
fn shows_nothing(look: &TransactionRecord, before: &TransactionRecord) -> Option<String> {
    let says = |what: &str| Some(format!("the owner's GET {what}"));
    match look.status {
        Some(200..=299) => {}
        Some(status) if status != 401 && looks_signed_out(look) => return says("looks signed out"),
        Some(status) => return says(&format!("answers {status}")),
        None => return says("got no answer"),
    }
    if is_cut(look) {
        return says("did not come whole");
    }
    if asks_password(look) && !asks_password(before) {
        return says("looks signed out");
    }
    if look.response.as_ref().is_none_or(|it| it.body_size == 0) {
        return says("answers with nothing");
    }
    match is_an_error(before, look) {
        true => says("no longer gives this data"),
        false => None,
    }
}

/// Whether an answer with 2xx is an error in place of the data: it says that
/// it is one and what was there is gone, or it has nothing in common with it.
pub(crate) fn is_an_error(before: &TransactionRecord, after: &TransactionRecord) -> bool {
    let fields = |record: &TransactionRecord| match json(record) {
        Some(Value::Object(fields)) => Some(fields),
        _ => None,
    };
    let (Some(before), Some(after)) = (fields(before), fields(after)) else {
        return false;
    };
    let errs = ["error", "errors"].map(String::from);
    let mut errs = errs.iter();
    let errs = errs.any(|name| is_told(after.get(name)) && !is_told(before.get(name)));
    let mut had = before.iter().filter(|(_, value)| !value.is_null());
    let is_lost = |name: &String| after.get(name).is_none_or(Value::is_null);
    errs && had.any(|(name, _)| is_lost(name))
        || !before.is_empty() && !before.keys().any(|name| after.contains_key(name))
}

/// Whether an answer says that something failed, whatever its status. That of a
/// batch does when one of its answers does.
pub(crate) fn says_an_error(record: &TransactionRecord) -> bool {
    let says = |it: &Value| ["error", "errors"].iter().any(|name| is_told(it.get(name)));
    // The scan asks this of each answer to a token: most need no reading as JSON.
    let body = text(record.response.as_ref()).filter(|it| it.contains("\"error"));
    let answer: Option<Value> = body.and_then(|it| serde_json::from_str(&it).ok());
    answer.is_some_and(|it| says(&it) || it.as_array().is_some_and(|all| all.iter().any(says)))
}

/// Whether a field of an answer has an error in it.
fn is_told(value: Option<&Value>) -> bool {
    let none = ["null", "false", "0", "[]", "{}", r#""""#, r#""0""#];
    value.is_some_and(|it| !none.contains(&&*it.to_string()))
}

fn json(record: &TransactionRecord) -> Option<Value> {
    serde_json::from_str(&text(record.response.as_ref())?).ok()
}

/// What the looks say, whatever was answered to what went out between them:
/// None when nothing changed. Beside it are the numbers that change by themselves.
fn seen(looks: [&TransactionRecord; 3], sent: &[Leaf]) -> (Option<Judged>, Vec<Moved>) {
    let [_, before, after] = looks;
    if is_gone(after) {
        let status = |record: &TransactionRecord| record.status.map(|it| it.to_string());
        let gone = Judged::changed(vec![Seen {
            at: STATUS.to_string(),
            old: status(before),
            new: status(after),
            by_itself: None,
        }]);
        return (Some(gone), Vec::new());
    }
    if let Some(why) = shows_nothing(after, before) {
        let failed = Judged::unclear(format!("The last look failed: {why}"));
        return (Some(failed), Vec::new());
    }
    let (changes, doubt, moved) = changes(looks, sent);
    let judged = match changes.is_empty() {
        true => doubt.map(Judged::unclear),
        false => Some(Judged::changed(changes)),
    };
    (judged, moved)
}

/// What came of the write, by what its owner is given before and after it.
/// `answer` is None when the server gave none.
fn judge(
    looks: [&TransactionRecord; 3],
    answer: Option<&TransactionRecord>,
    write: &EditableRequest,
    has_others_token: bool,
) -> Judged {
    let sent = values_sent(write);
    let unchanged = || answered(answer, has_others_token, &sent, looks[1]);
    looked(looks, &sent, unchanged)
}

/// What the looks say, or `unchanged` where they show no change.
fn looked(
    looks: [&TransactionRecord; 3],
    sent: &[Leaf],
    unchanged: impl FnOnce() -> Judged,
) -> Judged {
    /// The write and two looks: each can be counted.
    const SENT_SINCE: f64 = 3.0;
    let (judged, mut moved) = seen(looks, sent);
    let judged = judged.unwrap_or_else(unchanged);
    moved.retain(|it| it.now.abs() > SENT_SINCE * it.by_itself.abs());
    if judged.verdict != Outcome::Unchanged || moved.is_empty() {
        return judged;
    }
    Judged {
        changes: moved.into_iter().map(|it| it.seen).collect(),
        ..Judged::unclear(OWN_DIFFER)
    }
}

/// Before a status that is no refusal of the account.
const ANSWERS: &str = "The write answers";

/// What the answer to the write says where the looks show no change.
fn answered(
    answer: Option<&TransactionRecord>,
    has_others_token: bool,
    sent: &[Leaf],
    before: &TransactionRecord,
) -> Judged {
    let Some(answer) = answer else {
        return Judged::unclear("The write got no answer");
    };
    if may_be_the_token(has_others_token, answer) {
        return Judged::unclear(OWNERS_TOKEN);
    }
    // Before the refusal: some say 404 and do it, and then this look has the
    // values because of an earlier run.
    if stood_there(sent, before) {
        return Judged::unclear(STOOD);
    }
    let error = graphql_error(answer);
    let is_refused = matches!(answer.status, Some(401 | 403 | 404 | 405))
        || looks_signed_out(answer)
        || asks_password(answer) && !asks_password(before)
        || error.is_some();
    if is_refused {
        return Judged::new(Outcome::Refused, error);
    }
    match answer.status {
        Some(202) => Judged::unclear("The write answers 202: the server may do it later"),
        Some(200..=299) => Judged::new(Outcome::Unchanged, None),
        Some(status) => Judged::unclear(format!("{ANSWERS} {status}")),
        None => Judged::unclear("The write got no answer"),
    }
}

/// What the last look has in place of what the second one had, without what
/// changes by itself, what leaves a doubt, and the numbers among the former.
fn changes(
    [first, second, last]: [&TransactionRecord; 3],
    sent: &[Leaf],
) -> (Vec<Seen>, Option<&'static str>, Vec<Moved>) {
    // The second look is the later side of both, so that the places of the
    // changes are places in one text.
    let own = compare(first.into(), second.into());
    let this = compare(last.into(), second.into());
    if own.stopped == Some(Stopped::ManyChanges) {
        return (Vec::new(), Some(OWN_DIFFER), Vec::new());
    }
    let bodies = [first, second, last].map(json);
    let lists = match &bodies {
        [Some(first), Some(second), Some(last)] => {
            Some((Lists::of(first, second), Lists::of(second, last)))
        }
        _ => None,
    };
    let none = HashSet::new();
    let own_moves = |it: &&Change| {
        let lists = lists.as_ref();
        lists.is_some_and(|(own, _)| own.only_moved(it, &none))
    };
    let own: Vec<_> = in_body(&own).filter(|it| !own_moves(it)).collect();
    let by_itself: Vec<&Range<usize>> = own.iter().filter_map(|it| it.range.as_ref()).collect();
    let body = text(second.response.as_ref()).unwrap_or_default();
    let units: Vec<u16> = body.encode_utf16().collect();

    // One that is sent is what the write is about.
    let sends_a_time = sent.iter().any(|(name, _)| is_time_spent(name));
    let (mut changes, mut doubt, mut moved) = (Vec::new(), None, Vec::new());
    for change in in_body(&this) {
        let is_by_itself = match &change.range {
            Some(range) => {
                by_itself.iter().any(|own| holds(own, range))
                    || change.noise && is_of_a_form(&units, range)
            }
            // Told by its size alone.
            None => own.iter().any(|it| it.range.is_none()),
        };
        let lists = lists.as_ref();
        if is_by_itself || !sends_a_time && is_time_spent(&change.at) {
            // An item of a list that is another one each time can hide it.
            let hides = lists.is_some_and(|(own, this)| {
                let own = own.names();
                this.has_other(change, |name, it| own.contains(name) || is_time(it))
            });
            doubt = doubt.or(hides.then_some(OWN_DIFFER));
            moved.extend(Moved::of(change, &own, &units));
            continue;
        }
        // The sides are the other way round here.
        let (old, new) = (&change.new, &change.old);
        let is_sent = |new: &String| sent.iter().any(|(_, it)| is_same(it, new));
        let is_a_time = |value: &Option<String>| value.as_deref().is_some_and(is_time);
        let changes_alone = change.noise || is_a_time(old) && is_a_time(new);
        if lists.is_some_and(|(own, this)| this.only_moved(change, &own.names())) {
            doubt = Some("A list has another order");
        } else if changes_alone && !new.as_ref().is_some_and(is_sent) {
            doubt = doubt.or(Some("Only times or random values differ"));
        } else {
            changes.push(Seen {
                at: change.at.clone(),
                old: old.clone(),
                new: new.clone(),
                by_itself: None,
            });
        }
    }
    (changes, doubt, moved)
}

impl Moved {
    /// `own` is what changed between the first look and the second, whose text
    /// is `body`.
    fn of(change: &Change, own: &[&Change], body: &[u16]) -> Option<Self> {
        // A script counts no further, and neither does a float.
        const MOST: f64 = 9_007_199_254_740_992.0;
        let is_id = |at: &str| plain(at).ends_with("id");
        let parent = |at: &str| at.rsplit_once('.').map(|it| it.0.to_string());
        let mut others = own.iter().filter(|it| parent(&it.at) == parent(&change.at));
        // Another item stands in this place of the list each time.
        let is_another = change.at.contains('[') && others.any(|it| is_id(&it.at));
        let range = change.range.as_ref()?;
        if is_another || is_id(&change.at) || is_time_spent(&change.at) || is_in_number(body, range)
        {
            return None;
        }
        let before = own.iter().find(|it| it.range.as_ref() == Some(range))?;
        let values = [&before.old, &change.new, &change.old].map(|it| it.as_deref());
        let [Some(first), Some(second), Some(last)] = values else {
            return None;
        };
        if is_time(second) {
            return None;
        }
        let number = |value| {
            let (whole, part) = digits(unquoted(value))?;
            let number: f64 = format!("{whole}.{part}").parse().ok()?;
            (number.abs() < MOST).then_some((number, part.len()))
        };
        let [first, second, last] = [number(first)?, number(second)?, number(last)?];
        let by_itself = second.0 - first.0;
        let places = first.1.max(second.1);
        Some(Self {
            seen: Seen {
                at: change.at.clone(),
                old: change.new.clone(),
                new: change.old.clone(),
                by_itself: Some(format!("{by_itself:+.places$}")),
            },
            by_itself,
            now: last.0 - second.0,
        })
    }
}

/// Whether a part of a text is one of a longer number, as 5 is in 10.5.
fn is_in_number(body: &[u16], part: &Range<usize>) -> bool {
    let unit = |at: Option<usize>| char::from_u32(u32::from(*body.get(at?)?));
    let joins = |mark: Option<usize>, digit: Option<usize>| {
        matches!(unit(mark), Some('.' | ',')) && unit(digit).is_some_and(|it| it.is_ascii_digit())
    };
    joins(part.start.checked_sub(1), part.start.checked_sub(2))
        || joins(Some(part.end), Some(part.end + 1))
}

/// A value in a JSON body, as it is written there, with the name of its field.
type Leaf = (String, String);

fn leaves(name: &str, value: &Value, found: &mut Vec<Leaf>) {
    match value {
        Value::Array(items) if !items.is_empty() => {
            items.iter().for_each(|it| leaves(name, it, found));
        }
        Value::Object(fields) if !fields.is_empty() => {
            fields.iter().for_each(|(name, it)| leaves(name, it, found));
        }
        _ => found.push((name.to_string(), value.to_string())),
    }
}

/// The values that one of two bodies has more often than the other, wherever
/// they stand. A list comes in another order when the time is its order, or in
/// a new one each time, and what is in it is the same then.
struct Lists(HashSet<Leaf>);

impl Lists {
    fn of(one: &Value, other: &Value) -> Self {
        let mut count = HashMap::<Leaf, isize>::new();
        for (body, each) in [(one, 1), (other, -1)] {
            let mut found = Vec::new();
            leaves("", body, &mut found);
            for leaf in found {
                *count.entry(leaf).or_default() += each;
            }
        }
        count.retain(|_, count| *count != 0);
        Self(count.into_keys().collect())
    }

    fn names(&self) -> HashSet<&str> {
        self.0.iter().map(|(name, _)| &**name).collect()
    }

    /// Whether all that a change in a list has is at another place of it. An
    /// item that moved can have a newer time or count in it: `by_itself` are the
    /// names of what changes without a write.
    fn only_moved(&self, change: &Change, by_itself: &HashSet<&str>) -> bool {
        // A name with other letters than those of a word stands in it too.
        let index = change.at.rsplit_once('[').map(|(_, rest)| rest);
        let is_in_list = index.is_some_and(|it| it.starts_with(|it: char| it.is_ascii_digit()));
        is_in_list
            && match change.at.ends_with(']') {
                true => !self.has_other(change, |name, it| by_itself.contains(name) || is_time(it)),
                false => !self.has_other(change, |_, _| false),
            }
    }

    /// Whether a change has a value that is not in both bodies and counts.
    fn has_other(&self, change: &Change, is_noise: impl Fn(&str, &str) -> bool) -> bool {
        let mut name = &*change.at;
        while let Some((list, _)) = name.strip_suffix(']').and_then(|it| it.rsplit_once('[')) {
            name = list;
        }
        let name = name.rsplit('.').next().unwrap_or_default();
        let mut found = Vec::new();
        for value in [&change.old, &change.new].into_iter().flatten() {
            match serde_json::from_str(value) {
                Ok(value) => leaves(name, &value, &mut found),
                Err(_) => return true,
            }
        }
        let mut found = found.iter();
        found.any(|leaf| self.0.contains(leaf) && !is_noise(&leaf.0, &leaf.1))
    }
}

/// Whether a value of a JSON body is a moment: a text with a date and a time of
/// day, or a number that counts the seconds or their thousandths up to today.
fn is_time(value: &str) -> bool {
    const DAY: i64 = 24 * 60 * 60;
    let now = Utc::now().timestamp();
    let is_near = |at: i64| (at - now).abs() < DAY;
    match value.parse::<f64>() {
        Ok(number) => is_near(number as i64) || is_near((number / 1000.0) as i64),
        Err(_) => is_a_moment(value),
    }
}

// shortcut: JSON, forms and the variables of GraphQL, add what stands in the text
// of a mutation when somebody meets one that says "Unchanged" for a value that
// stood there.
fn every_value(write: &EditableRequest) -> Vec<Leaf> {
    let body = write.body_bytes();
    let mut found = Vec::new();
    let json = serde_json::from_slice::<Value>(&body).ok();
    // `$.post(url, JSON.stringify(it))` sends JSON with the type of a form.
    let is_json = matches!(json, Some(Value::Object(_) | Value::Array(_)));
    if is_form(write) && !is_json {
        let pairs = url::form_urlencoded::parse(&body);
        let named = |name: &str| also::in_form(name).1.to_string();
        found.extend(pairs.map(|(name, value)| (named(&name), value.to_string())));
    } else if let Some(steps) = also::steps(&write.body) {
        for (_, name, value) in steps {
            let value = serde_json::from_str(value).ok();
            value.iter().for_each(|it| leaves(&name, it, &mut found));
        }
    } else if let Some(mut body) = json {
        // Its text stands in no answer.
        if body["query"].is_string() && body["variables"].is_object() {
            body = body["variables"].take();
        }
        leaves("", &body, &mut found);
    } else if let Some(kind) = write.content_type() {
        found.extend(forged::parts(&body, &kind));
    }
    found
}

/// Those that a look can show.
fn values_sent(write: &EditableRequest) -> Vec<Leaf> {
    let mut found = every_value(write);
    found.retain(|(name, _)| name != "_method" && !is_against_forgery(name));
    found
}

fn is_form(write: &EditableRequest) -> bool {
    write.headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case("content-type")
            && header.value.contains("x-www-form-urlencoded")
    })
}

fn unquoted(value: &str) -> &str {
    value.trim_matches('"')
}

/// Whether two values are one, as 1000, 1000.0 and "1000.00" are.
fn is_same(one: &str, other: &str) -> bool {
    shortest(one) == shortest(other)
}

/// A number in as few digits as it needs. As floats two long ids would be one.
fn shortest(value: &str) -> &str {
    let value = unquoted(value);
    match digits(value) {
        Some((_, part)) if !part.is_empty() => value.trim_end_matches('0').trim_end_matches('.'),
        _ => value,
    }
}

/// The two parts of a number that is written in digits, as `-10` and `50`.
fn digits(value: &str) -> Option<(&str, &str)> {
    let is_digits = |it: &str| !it.is_empty() && it.bytes().all(|it| it.is_ascii_digit());
    let (whole, part) = value.split_once('.').unwrap_or((value, ""));
    let is_number = is_digits(whole.strip_prefix('-').unwrap_or(whole));
    (is_number && (is_digits(part) || !value.contains('.'))).then_some((whole, part))
}

/// Whether the look had every value that is sent, so that it cannot show the
/// write: by the names of the fields where it has them.
fn stood_there(sent: &[Leaf], look: &TransactionRecord) -> bool {
    // By name, and all of them under none.
    let body = json(look).map(|body| {
        let mut found = Vec::new();
        leaves("", &body, &mut found);
        let mut named = HashMap::<_, HashSet<String>>::new();
        for (name, value) in &found {
            for name in [Some(plain(name)), None] {
                named
                    .entry(name)
                    .or_default()
                    .insert(shortest(value).to_string());
            }
        }
        named
    });
    let page = text(look.response.as_ref()).unwrap_or_default();
    let has = |(name, value): &Leaf| {
        let Some(body) = &body else {
            return page.contains(unquoted(value));
        };
        let named = body.get(&Some(plain(name))).or(body.get(&None));
        named.is_some_and(|it| it.contains(shortest(value)))
    };
    !sent.is_empty() && sent.iter().all(has)
}

/// That a look had what the write sends, under any name, so that it cannot show the
/// write. None where it had another value of one: under the name of the field, or the one
/// that the person typed over, which `was` has. What names the thing is no such field.
fn stood_by_name(
    write: &EditableRequest,
    was: Option<&EditableRequest>,
    look: &TransactionRecord,
) -> Option<String> {
    let mut found = Vec::new();
    let body = json(look);
    if let Some(body) = &body {
        leaves("", body, &mut found);
    }
    let page = text(look.response.as_ref()).filter(|_| body.is_none());
    let page = entity_decode(&page.unwrap_or_default());
    let has = |value: &str| {
        let is_there = found.iter().any(|it| is_same(&it.1, value));
        !unquoted(value).is_empty() && is_there
            || forged::word_in(&page, &forged::plainly(value)).is_some()
    };
    let before = was.map(values_sent).unwrap_or_default();
    // A short one stands in any page.
    let is_told = |it: &&Leaf| it.1.len() >= forged::SHORTEST && has(&it.1);

    let address = format!("{}/{}", look.path, write.path);
    let is_its_id = |value: &str| address.split(['/', '?', '&', '=']).any(|it| it == value);
    let mut stood = Vec::new();
    for (name, value) in values_sent(write) {
        if is_its_id(unquoted(&value)) || without::is_no_name(&name) {
            continue;
        }
        let its = found.iter().filter(|it| plain(&it.0) == plain(&name));
        let its: Vec<_> = its.collect();
        let is_there = match its.is_empty() {
            true => has(&value),
            false => its.iter().any(|it| is_same(&it.1, &value)),
        };
        let mut old = before.iter().filter(|it| it.0 == name).filter(is_told);
        if is_there {
            stood.push(name);
        } else if !its.is_empty() || old.next().is_some() {
            return None;
        }
    }
    let names = stood.join(", ");
    (!names.is_empty())
        .then(|| format!("The value of {names} stood there before. Type another value."))
}

// ── The run ──

/// One request that went out, or why it did not.
#[derive(Debug, Serialize)]
struct Row {
    does: &'static str,
    /// Its row in History, and the number of that.
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    number: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    /// Why there is no answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
}

/// The look of a check: a GET or a query that goes out as its owner, before and
/// after what can change something.
struct Looking {
    sender: Sender,
    owner: Option<String>,
    asks: AtOnceRequest,
    captured: TransactionRecord,
    /// What to say of its sign-in, where that is a newer one.
    renewed: Option<String>,
    /// The values of the write, which are no secret to who typed them.
    wrote: Vec<String>,
    /// The text of the look before the write.
    had: String,
    /// All that went out for the check.
    rows: Vec<Row>,
}

fn not_sent(why: &str) -> Judged {
    Judged::new(Outcome::NotSent, with_why("Not sent", why))
}

impl Looking {
    async fn at(look: &Look, place: &str, sender: Sender) -> Result<Self, String> {
        let captured = sender.session.store.get(look.request).await;
        let captured = captured.ok_or("The GET to look at is no longer in HTTP.")?;
        let mut request = captured.editable_request();
        request.headers.retain(|header| !is_conditional(header));
        let mut renewed = None;
        if let Some(owner) = &look.owner {
            let own = request.headers.clone();
            sign_ins::renew_as(&sender.state, owner, place, &mut request.headers).await?;
            let is_newer = request.headers != own;
            renewed = is_newer
                .then(|| format!("The GET went out with the sign-in that {owner} has now."));
        }
        let asks = AtOnceRequest {
            request,
            target: None,
            source_transaction_id: Some(captured.id),
            http_version: version_to_send_again(captured.http_version.as_deref()),
            unspaced: Vec::new(),
        };
        Ok(Self {
            sender,
            owner: look.owner.clone(),
            asks,
            captured,
            renewed,
            wrote: Vec::new(),
            had: String::new(),
            rows: Vec::new(),
        })
    }

    /// Sends one request, and says why it got no answer.
    async fn send(
        &mut self,
        does: &'static str,
        sent: &AtOnceRequest,
    ) -> Result<TransactionRecord, String> {
        let Sent { answer, record } = self.sender.send(sent).await;
        let why = answer.why.clone().unwrap_or_default();
        self.rows.push(Row {
            does,
            request: answer.request,
            number: answer.number,
            status: answer.status,
            why: answer.why,
        });
        record.ok_or(why)
    }

    /// Looks twice, so that what changes by itself is known. The error says why
    /// nothing else may go out.
    async fn before(&mut self) -> Result<[TransactionRecord; 2], Judged> {
        let (first, second) = (self.one_before().await?, self.one_before().await?);
        Ok([first, second])
    }

    async fn one_before(&mut self) -> Result<TransactionRecord, Judged> {
        let asks = self.asks.clone();
        let record = self.send("look", &asks).await;
        let record = record.map_err(|why| not_sent(&why))?;
        if !is_as(&asks, &record) {
            return Err(not_sent(RULE));
        }
        let Some(why) = shows_nothing(&record, &self.captured) else {
            return Ok(record);
        };
        let mut judged = not_sent(&why);
        if record.status == Some(401) || looks_signed_out(&record) || asks_password(&record) {
            let place = place_of(&record).unwrap_or_default();
            let again = self.sign_in_again(&place).await;
            judged.why = judged.why.map(|why| format!("{why} {again}"));
        }
        Err(judged)
    }

    /// Looks once more, and has `judge` say what the three looks tell.
    async fn after(
        &mut self,
        before: &[TransactionRecord; 2],
        judge: impl FnOnce([&TransactionRecord; 3]) -> Judged + Send + 'static,
    ) -> Judged {
        let asks = self.asks.clone();
        let last = match self.send("look", &asks).await {
            Ok(last) if is_as(&asks, &last) => last,
            Ok(_) => return Judged::unclear(RULE),
            Err(why) if why == STOPPED => {
                let sent = self.sender.going.progress.sent.load(Ordering::Relaxed);
                return Judged::unclear(ended_early("", STOPPED, sent));
            }
            Err(why) => return Judged::unclear(format!("The last look failed: {why}")),
        };
        let old = last.response.as_ref().and_then(out_of_a_cache);
        let shown = last.clone();
        let [first, second] = before.clone();
        // A long body takes a while to compare.
        let judging = tokio::task::spawn_blocking(move || judge([&first, &second, &last]));
        // The write is out: its row must be said whatever happens here.
        let failed = |_| Judged::unclear("The answers could not be compared");
        let mut judged = judging.await.unwrap_or_else(failed);
        // An old page shows no change, whatever came of the write.
        let is_told = matches!(judged.verdict, Outcome::Unchanged | Outcome::Refused);
        if let Some(why) = old.filter(|_| is_told && judged.changes.is_empty()) {
            judged = Judged {
                may_come: true,
                ..Judged::unclear(why)
            };
        }
        self.hide(&mut judged.changes, [&before[1], &shown]).await;
        judged
    }

    /// The rows of what went. "Write · no answer" would say that it went out.
    fn rows(&mut self) -> Value {
        self.rows.retain(|row| row.why.as_deref() != Some(STOPPED));
        serde_json::json!(self.rows)
    }

    /// What to do about a GET that was answered as to nobody.
    async fn sign_in_again(&self, place: &str) -> String {
        let Sender { state, session, .. } = &self.sender;
        match &self.owner {
            Some(name) => match newer_one(state, session, name, place).await {
                Some(newer) => format!("{newer}."),
                None => format!("Sign in again as {name}, then update that sign-in."),
            },
            None => {
                "Update the sign-in of its owner, then open the page again as them.".to_string()
            }
        }
    }

    /// Takes out the values that sign somebody in: these changes go into an
    /// answer, and from there into a finding.
    async fn hide(&self, changes: &mut [Seen], looks: [&TransactionRecord; 2]) {
        /// A part of a secret that is told from any other word.
        const SHORTEST: usize = 6;
        static WORD: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"[\w+-]{8,}").expect("a valid pattern"));
        let Sender { state, session, .. } = &self.sender;
        // A change is told without the words around it, and those of the page say
        // what is a secret.
        let mut secrets = HashSet::new();
        for look in looks.into_iter().filter(|_| !changes.is_empty()) {
            let body = text(look.response.as_ref()).unwrap_or_default();
            let shown = state.unseen_in(session, &body).await.blank(&body, 0);
            for hidden in shown.split(|it| it != '\0') {
                let at = hidden.as_ptr() as usize - shown.as_ptr() as usize;
                secrets.insert(body[at..at + hidden.len()].to_string());
            }
        }
        secrets.retain(|it| it.len() >= SHORTEST);
        let is_secret = |value: &str| {
            let is_part = |it: &String| it.contains(value) && value.len() >= SHORTEST;
            secrets
                .iter()
                .any(|it| value.contains(&**it) || is_part(it))
        };
        // A key in a page or in a URL often has no name beside it.
        let is_made = |word: &str| {
            forged::is_made_up(word)
                && word.contains(|it: char| it.is_ascii_alphabetic())
                && !self.wrote.iter().any(|it| it.contains(word))
        };
        for change in changes {
            let name = change.at.rsplit('.').next().unwrap_or_default();
            let is_page = change.at.starts_with("line ");
            for value in [&mut change.old, &mut change.new].into_iter().flatten() {
                let text = format!("\"{name}\":{value}");
                let unseen = state.unseen_in(session, &text).await;
                if unseen.blank(&text, 0).contains('\0') || is_secret(&forged::plainly(value)) {
                    *value = HIDDEN.to_string();
                } else if is_page || value.contains("://") {
                    let hidden = |it: &regex::Captures| match is_made(&it[0]) {
                        true => HIDDEN.to_string(),
                        false => it[0].to_string(),
                    };
                    *value = WORD.replace_all(value, hidden).into_owned();
                }
            }
        }
    }
}

/// Whether it went out with the sign-in that it was given.
fn is_as(sent: &AtOnceRequest, record: &TransactionRecord) -> bool {
    credentials(&record.request.headers) == credentials(&sent.request.headers)
}

impl CheckChange {
    /// Sends the write once, between the looks.
    async fn go(&self, plan: Plan, looking: &mut Looking) -> Judged {
        let before = match looking.before().await {
            Ok(before) => before,
            Err(why) => return why,
        };
        let write = plan.write;
        let answer = looking.send("write", &write).await;
        if looking.rows.last().is_none_or(|it| it.request.is_none()) {
            return not_sent(&answer.err().unwrap_or_default());
        }
        let answer = answer.ok();
        let is_as_written = self.account.is_none() && !self.signed_out;
        let is_forged = plan.forged.is_some();
        // A row without an answer has the request too.
        let went = looking.rows.last().and_then(|it| it.request);
        let went = looking.sender.session.store.get(went.unwrap_or_default());
        let went = went.await;
        let is_out = |left: &Part| {
            let went = went.as_ref().map(|it| it.editable_request());
            went.is_some_and(|went| left.is_out(&write.request, &went))
        };
        let (kept, rule) = match &plan.forged {
            Some(forged) => {
                let kept = went.is_some_and(|it| forged.is_as_made(&write.request, &it));
                (kept, forged::RULE)
            }
            None if plan.left.as_ref().is_some_and(|left| !is_out(left)) => (false, forged::RULE),
            None => {
                let kept = is_as_written || answer.as_ref().is_none_or(|it| is_as(&write, it));
                (kept, RULE)
            }
        };
        let is_accepted = answer.as_ref().is_some_and(|it| it.status == Some(202));
        let is_own = is_same_account(&looking.asks.request.headers, &write.request.headers);
        let (answer, write) = (Arc::new(answer), Arc::new(write.request));
        let also = Arc::new(self.also.clone());
        let wrote = forged::all_sent(&write).into_iter().map(|it| it.1);
        looking.wrote = wrote.collect();
        let had = text(before[1].response.as_ref());
        looking.had = had.unwrap_or_default().into_owned();
        // Somebody leaves one out after the write as it is, which set the values then.
        let stood = if plan.left.is_some() {
            let store = &looking.sender.session.store;
            let was = store.get(self.source_transaction_id.unwrap_or_default());
            let was = was.await.map(|it| it.editable_request());
            stood_by_name(&write, was.as_ref(), &before[1])
        } else {
            None
        };
        let judge = move |looks: [&TransactionRecord; 3], first: Option<&Judged>| {
            let (answer, has_token) = ((*answer).as_ref(), plan.has_others_token);
            match kept {
                false => Judged::unclear(rule),
                true if is_forged => forged::judge(looks, &write, first),
                true if also.is_empty() => judge(looks, answer, &write, has_token),
                true => also::judge(looks, answer, &write, has_token, &also, is_own),
            }
        };
        let again = judge.clone();
        let judged = looking
            .after(&before, move |looks| judge(looks, None))
            .await;
        let may_come = match judged.verdict {
            Outcome::Unchanged => true,
            // The page of the person who sent it can show once what it refused.
            Outcome::Changed => is_forged,
            Outcome::Unclear => is_accepted || judged.may_come,
            _ => judged.may_come,
        };
        if !may_come {
            return judged;
        }
        tokio::time::sleep(LATER).await;
        let (changes, more) = (judged.changes.clone(), judged.more);
        let mut last = looking
            .after(&before, move |looks| again(looks, Some(&judged)))
            .await;
        // Where this look says nothing, as one that was stopped, the one before it does.
        if last.verdict == Outcome::Unclear && last.changes.is_empty() {
            (last.changes, last.more) = (changes, more);
        }
        let is_nothing = last.verdict == Outcome::Unchanged && last.why.is_none();
        match stood.filter(|_| is_nothing) {
            Some(why) if is_forged => last.why = Some(why),
            Some(why) => last = Judged::unclear(why),
            None => {}
        }
        last
    }
}

/// Says what a check would send, or runs it and comes back with what it found.
pub async fn check(
    State(state): State<Arc<AppState>>,
    allowed: Allowed,
    headers: HeaderMap,
    Json(asked): Json<CheckChange>,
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
    asked: CheckChange,
) -> Result<Value, Response> {
    let refused = |why: String| (StatusCode::BAD_REQUEST, why).into_response();
    let session = state.session_context_for_id(asked.session_id).await;
    let session = session.map_err(|error| session_load_error(error).into_response())?;
    let by_agent = agent_token(headers).is_some();
    let plan = asked.plan(&session, &state, by_agent).await;
    let plan = plan.map_err(refused)?;
    if asked.preview {
        // Of what the agent typed, a name would tell it that its guess is right.
        let owner = match by_agent {
            true => None,
            false => state.sign_ins.carried(&asked.request.headers, &plan.place),
        };
        let shown = plan.also_look.as_ref().or(plan.looks.first());
        let shown = shown.map(|it| it.request);
        let shown = session.store.get(shown.unwrap_or_default()).await;
        let shown = shown.filter(|_| !asked.another_site);
        // As it is typed, and from whom it goes out.
        let mut write = asked.request.clone();
        write.headers = plan.write.request.headers.clone();
        let fields = shown.map(|look| also::fields(&write, &look));
        let can_leave_out = without::listed(&plan.parts, asked.another_site);
        let can_leave_out: Vec<_> = can_leave_out.take(without::MOST_LISTED).collect();
        return Ok(serde_json::json!({
            "preview": true,
            "session_id": session.id(),
            "host": plan.place,
            "accounts": state.sign_ins.names_for(&plan.place),
            "carries": owner,
            "another_site": forged::type_of(&asked.request).is_ok(),
            "goes": plan.goes(),
            "looks": plan.looks,
            "also_look": plan.also_look,
            "others": plan.others,
            "no_look": plan.no_look,
            "fields": fields.unwrap_or_default(),
            "also_at": plan.also_at,
            "can_leave_out": can_leave_out,
            "planned": SENDS,
        }));
    }
    let changed = |why: String| (StatusCode::CONFLICT, why).into_response();
    is_as_allowed(allowed, || plan.reads()).map_err(changed)?;
    wait_for(state, session, headers, CHANGE_NOTE, |sender| async move {
        let look = plan.looks.first().ok_or(NO_LOOK)?;
        let mut looking = Looking::at(look, &plan.place, sender).await?;
        let (forged, look) = (plan.forged.clone(), look.clone());
        let path = plan.write.request.path.clone();
        let left = plan.left_out().map(str::to_string);
        let mut judged = asked.go(plan, &mut looking).await;
        let write = looking.rows.iter().find(|row| row.does == "write");
        let write = write.and_then(|row| Some((row.request?, row.why.is_none())));
        let mut not_tried_without = Vec::new();
        let went = left.map(|name| format!("It went without {name}."));
        let mut went = went.filter(|_| write.is_some());
        if let (Some(forged), Some((write, has_answer))) = (forged, write) {
            let write = looking.sender.session.store.get(write).await;
            let write = write.filter(|_| has_answer);
            let (wrote, had) = (&looking.wrote, &looking.had);
            judged = forged.told(judged, write.as_ref(), &look, &path, wrote, had);
            went = Some(forged.went);
            not_tried_without = forged.not_tried_without;
        }
        let mut answer = serde_json::json!(judged);
        if let Some(went) = went {
            answer["went"] = went.into();
        }
        if !not_tried_without.is_empty() {
            answer["not_tried_without"] = not_tried_without.into();
        }
        if let Some(renewed) = looking.renewed.take() {
            answer["renewed"] = renewed.into();
        }
        answer["session_id"] = looking.sender.session.id().to_string().into();
        answer["sent"] = looking.rows();
        Ok(answer)
    })
    .await
}

#[cfg(test)]
#[path = "change_tests.rs"]
mod tests;
