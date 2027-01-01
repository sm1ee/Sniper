//! Check access: sends the chosen requests again as other accounts and signed
//! out, and says where the answer is the same. The owner's request goes out
//! twice, so that what changes by itself counts for nothing. The sends go the
//! way every Replay send goes, a few endpoints at a time, and each has its row
//! in HTTP history.

use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, Weak,
    },
    time::Duration,
};

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{watch, Mutex as AsyncMutex, Notify},
    task::AbortHandle,
    time::Instant,
};
use uuid::Uuid;

use crate::{
    agent::acts::{is_as_allowed, Allowed},
    api::{agent_token, begin_session_proxy_operation},
    at_once::AtOnceRequest,
    event_log::{count_of, requests_sent, EventLevel},
    fuzzer::FuzzerDelay,
    model::{EditableRequest, HeaderRecord, TransactionRecord, OTHER_SITE_NOTE},
    proxy::{
        is_websocket_upgrade_editable, send_handshake, try_send_replay_request_for_session,
        SentFrom,
    },
    scanner::percent_decode,
    session::SessionContext,
    sign_ins::{looks_signed_out, newer_one, of, put_as, renewed},
    state::AppState,
};

pub(crate) mod around;
pub(crate) mod cache;
pub(crate) mod change;
pub(crate) mod inputs;
pub(crate) mod other_site;
pub(crate) mod params;
pub(crate) mod plan;
pub(crate) mod token;
pub mod verdict;

use cache::{Caches, Learned};
use plan::{told, Endpoint, LeftOut, Plan};
use verdict::{graphql_error, judge, may_be_the_token, Verdict, CUT_OFF, OWNERS_TOKEN, SIGNED_OUT};

const MOST_CHECKS: usize = 20;
/// Rows of all checks of a session. Every save of its state writes them again.
const MOST_ROWS: usize = 5_000;
const MOST_ENDPOINTS: usize = 2_000;
/// Endpoints that are asked at one time. The requests to one of them go out one
/// after the other.
const AT_ONCE: usize = 4;
const STOP_GRACE: Duration = Duration::from_secs(5);
/// The least time between two saves of the rows that come in: each writes those
/// of every check again. The end of a check is saved at once.
const ROWS_SAVE_INTERVAL: Duration = Duration::from_secs(10);

/// A check without its rows, as the list has it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccessSummary {
    pub id: Uuid,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    pub running: bool,
    /// Stopped before every endpoint was asked.
    pub stopped: bool,
    /// The names of the sign-ins it sends as, and whether it sends signed out.
    pub accounts: Vec<String>,
    pub signed_out: bool,
    /// Whether it asks for what a cache gives away.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub through_cache: bool,
    /// The requests that were chosen, and why some of them do not go out.
    pub chosen: usize,
    pub left_out: BTreeMap<LeftOut, usize>,
    pub endpoints: usize,
    /// The most requests it sends, those it has sent, and those that got no
    /// answer. An older check counts these as sent.
    pub planned: usize,
    pub sent: usize,
    #[serde(default)]
    pub failed: usize,
    pub stand_out: usize,
    /// The accounts that looked signed out, and were given no more than that.
    pub ended: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccessCheck {
    #[serde(flatten)]
    pub summary: AccessSummary,
    pub rows: Vec<AccessRow>,
}

/// One endpoint, and what each was given there.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccessRow {
    pub method: String,
    /// `scheme://host[:port]`
    pub host: String,
    pub path: String,
    /// `query GetOrder`: what of GraphQL it asks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    /// The request of History that stands for the endpoint.
    pub request: Uuid,
    pub number: u64,
    /// An account was given what the owner is given, and nobody is not, or a
    /// cache gives it to anybody.
    pub stands_out: bool,
    /// Why nothing is said of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_judged: Option<String>,
    /// The saved sign-in that the request itself carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_answer: Option<AccessAnswer>,
    /// By the name of the account.
    #[serde(default)]
    pub accounts: BTreeMap<String, AccessAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_out: Option<AccessAnswer>,
    /// What a cache gives anybody of it. None when nothing was asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<AccessAnswer>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AccessAnswer {
    /// None for the owner, and in a row that is not judged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    pub response_bytes: usize,
    /// Its row in History, and the number of that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
}

impl AccessCheck {
    fn end(&mut self, stopped: bool) {
        if self.summary.running {
            self.summary.running = false;
            self.summary.stopped = stopped;
            self.summary.finished_at = Some(Utc::now());
        }
    }

    fn add(&mut self, row: AccessRow) {
        let Self { summary, rows } = self;
        summary.stand_out += usize::from(row.stands_out);
        rows.push(row);
        // A colleague is given most of what the owner is, and that says little. What an
        // account is seldom given comes first, or it stands among the rest. None is the
        // cache, which gives it to anybody.
        let whom = summary.accounts.iter().map(Some).chain([None]);
        let is_given = |row: &AccessRow, who: Option<&String>| {
            let answer = who.map_or(row.cache.as_ref(), |name| row.accounts.get(name));
            row.stands_out && answer.is_some_and(|it| it.verdict == Some(Verdict::Same))
        };
        let often = |who| rows.iter().filter(|row| is_given(row, who)).count();
        let often: Vec<_> = whom.map(|who| (who, often(who))).collect();
        rows.sort_by_cached_key(|row| {
            let given = often.iter().filter(|(who, _)| is_given(row, *who));
            let seldom = given.map(|(_, count)| *count).min();
            (!row.stands_out, seldom, row.number, row.request)
        });
        // An account that has gone still gets the public pages. What shows that
        // it is there is an answer that signed out did not get.
        let as_nobody = |it: &AccessAnswer, row: &AccessRow| {
            let Some(nobody) = row.signed_out.as_ref().filter(|_| it.status.is_some()) else {
                return true;
            };
            let same = Some(Verdict::Same);
            it.status == nobody.status && (it.verdict != same || nobody.verdict == same)
        };
        let ended = |name: &&String| {
            let answers = rows
                .iter()
                .filter_map(|row| Some((row.accounts.get(*name)?, row)));
            let (gone, rest): (Vec<_>, Vec<_>) =
                answers.partition(|(it, _)| it.why.as_deref() == Some(SIGNED_OUT));
            match summary.signed_out {
                true => !gone.is_empty() && rest.iter().all(|(it, row)| as_nobody(it, row)),
                false => gone.len() > rest.len(),
            }
        };
        summary.ended = summary.accounts.iter().filter(ended).cloned().collect();
    }
}

#[derive(Clone)]
struct Running {
    id: Uuid,
    cancel: Arc<watch::Sender<bool>>,
    /// Closed once the worker is gone.
    ended: watch::Receiver<()>,
    task: AbortHandle,
}

/// The checks of a session, the oldest first.
#[derive(Default)]
pub struct AccessStore {
    checks: Mutex<Vec<AccessCheck>>,
    running: Mutex<Option<Running>>,
}

impl AccessStore {
    /// A restart sends nothing: a check that was running then is a stopped one.
    pub fn from_snapshot(mut checks: Vec<AccessCheck>) -> Self {
        checks.iter_mut().for_each(|check| check.end(true));
        Self {
            checks: Mutex::new(checks),
            running: Mutex::default(),
        }
    }

    /// What is written to disk. An older version could not read a reason that
    /// it does not know, nor the rest of the file then.
    pub fn snapshot(&self) -> Vec<AccessCheck> {
        let mut checks = self.checks.lock().unwrap().clone();
        for AccessCheck { summary, .. } in &mut checks {
            for (new, known) in [
                (LeftOut::NoText, LeftOut::Method),
                (LeftOut::Guess, LeftOut::Duplicate),
            ] {
                if let Some(count) = summary.left_out.remove(&new) {
                    *summary.left_out.entry(known).or_default() += count;
                }
            }
        }
        checks
    }

    /// The newest first.
    pub fn list(&self) -> Vec<AccessSummary> {
        let checks = self.checks.lock().unwrap();
        checks.iter().rev().map(|it| it.summary.clone()).collect()
    }

    pub fn get(&self, id: Uuid) -> Option<AccessCheck> {
        let checks = self.checks.lock().unwrap();
        checks.iter().find(|it| it.summary.id == id).cloned()
    }

    pub fn is_running(&self) -> bool {
        let running = self.running.lock().unwrap();
        running
            .as_ref()
            .is_some_and(|it| it.ended.has_changed().is_ok())
    }

    fn update(&self, id: Uuid, change: impl FnOnce(&mut AccessCheck)) {
        let mut checks = self.checks.lock().unwrap();
        checks.iter_mut().find(|it| it.summary.id == id).map(change);
    }

    /// Stops the check that runs, that one only when `id` is given, and comes
    /// back when it sends no more. True when one was running.
    pub async fn stop(&self, id: Option<Uuid>) -> bool {
        let running = self.running.lock().unwrap().clone();
        let running = running.filter(|it| id.is_none_or(|id| it.id == id));
        let Some(mut running) = running.filter(|it| it.ended.has_changed().is_ok()) else {
            return false;
        };
        running.cancel.send_replace(true);
        // Nothing is ever sent on it: it only closes.
        let ended = tokio::time::timeout(STOP_GRACE, running.ended.changed());
        if ended.await.is_err() {
            running.task.abort();
            let _ = running.ended.changed().await;
        }
        true
    }
}

// ── Routes ──

type ApiError = (StatusCode, String);

fn session_load_error(error: anyhow::Error) -> ApiError {
    if error.to_string().contains("was not found") {
        return (StatusCode::NOT_FOUND, "Session not found.".to_string());
    }
    tracing::warn!(%error, "failed to load session for Check access");
    let why = "Session could not be loaded.".to_string();
    (StatusCode::INTERNAL_SERVER_ERROR, why)
}

/// The request of History with this id or number.
pub(crate) async fn named(session: &SessionContext, request: &str) -> Result<Uuid, String> {
    let request = request.trim().trim_start_matches('#');
    match (Uuid::parse_str(request), request.parse()) {
        (Ok(id), _) => Ok(id),
        (_, Ok(number)) => match session.store.numbered(number).await {
            Some(record) => Ok(record.id),
            None => Err(format!("History does not have request {number}.")),
        },
        _ => Err("A request is named by its id or its number.".to_string()),
    }
}

/// The number of a request, which comes with its place in History.
pub(crate) async fn number_of(session: &SessionContext, id: Option<Uuid>) -> Option<u64> {
    let number = |record: &TransactionRecord| Some(record.sequence);
    let numbers = session.store.read_without_bodies(&[id], number).await;
    numbers.into_iter().next().flatten()
}

/// A name that nobody can guess, and that no site has.
fn random_name() -> String {
    format!("k{}", &Uuid::new_v4().simple().to_string()[..15])
}

/// Whether such a name stands in a path.
pub(crate) fn has_random_name(path: &str) -> bool {
    let is_one = |part: &str| {
        let digits = part.strip_prefix('k').unwrap_or_default();
        digits.len() == 15 && digits.bytes().all(|it| it.is_ascii_hexdigit())
    };
    // `%3bk3f9…`: what is written in numbers ends before the name.
    let path = percent_decode(path);
    path.split(|letter: char| !letter.is_ascii_alphanumeric())
        .any(is_one)
}

#[derive(Deserialize)]
pub struct SessionQuery {
    pub session_id: Uuid,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartCheck {
    pub session_id: Uuid,
    /// Requests of History, each by its id or its number.
    pub requests: Vec<String>,
    /// The names of saved sign-ins to send them as.
    #[serde(default, rename = "as")]
    pub accounts: Vec<String>,
    #[serde(default)]
    pub signed_out: bool,
    /// Whether a cache gives the owner's page away: with `signed_out` only.
    #[serde(default)]
    pub through_cache: bool,
    #[serde(default)]
    pub delay: Option<FuzzerDelay>,
    /// Counts, and sends nothing.
    #[serde(default)]
    pub preview: bool,
}

/// What a check would send, as the accounts that were asked for.
#[derive(Debug, Serialize, Deserialize)]
pub struct AccessPreview {
    pub preview: bool,
    pub session_id: Uuid,
    pub chosen: usize,
    pub left_out: BTreeMap<LeftOut, usize>,
    pub endpoints: usize,
    pub planned: usize,
    /// How many more it can take to ask through a cache: 0 where HTTP shows none.
    pub cache_requests: usize,
    pub hosts: Vec<String>,
    /// The saved sign-ins that fit those hosts, without the owner's.
    pub accounts: Vec<String>,
}

impl StartCheck {
    /// The most requests that go out.
    pub(crate) fn planned(&self, plan: &Plan) -> usize {
        let cache = match self.through_cache {
            true => plan.sends_through_cache(),
            false => 0,
        };
        plan.sends(self.signed_out) + cache
    }

    /// The error is a sentence for whoever asked.
    pub(crate) async fn plan(
        &self,
        session: &SessionContext,
        state: &AppState,
    ) -> Result<Plan, String> {
        if let Some(delay) = self.delay {
            delay.check()?;
        }
        let mut ids = Vec::with_capacity(self.requests.len());
        for request in &self.requests {
            ids.push(named(session, request).await?);
        }
        let mut plan = Plan::of(session, &state.sign_ins, &ids).await;
        if self.preview || self.through_cache {
            plan.caches = Caches::of(session, &plan.places()).await;
        }
        if self.preview && self.accounts.is_empty() {
            return Ok(plan);
        }
        plan.only(&self.accounts, self.signed_out, &state.sign_ins)?;
        if plan.endpoints.is_empty() {
            let left_out = match told(&plan.left_out) {
                none if none.is_empty() => "no request was chosen".to_string(),
                left_out => format!("left out {left_out}"),
            };
            return Err(format!("There is nothing to check: {left_out}."));
        }
        if plan.endpoints.len() > MOST_ENDPOINTS {
            let found = plan.endpoints.len();
            return Err(format!(
                "These are {found} endpoints. Choose at most {MOST_ENDPOINTS}."
            ));
        }
        if self.accounts.is_empty() && !self.signed_out {
            return Err("Choose an account, or signed out.".to_string());
        }
        if self.through_cache && !self.signed_out {
            return Err("What a cache gives away is asked for signed out.".to_string());
        }
        if self.through_cache && plan.sends_through_cache() == 0 {
            return Err("HTTP shows no cache before these GET requests.".to_string());
        }
        Ok(plan)
    }
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SessionQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session = state.read_session_context_for_id(query.session_id).await;
    let session = session.map_err(session_load_error)?;
    let checks = session.access.list();
    let answer = serde_json::json!({ "session_id": session.id(), "checks": checks });
    Ok(Json(answer))
}

pub async fn get(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Query(query): Query<SessionQuery>,
) -> Result<Json<AccessCheck>, ApiError> {
    let session = state.read_session_context_for_id(query.session_id).await;
    let check = session.map_err(session_load_error)?.access.get(id);
    let none = || (StatusCode::NOT_FOUND, "There is no such check.".to_string());
    check.map(Json).ok_or_else(none)
}

pub async fn start(
    State(state): State<Arc<AppState>>,
    allowed: Allowed,
    headers: HeaderMap,
    Json(asked): Json<StartCheck>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session = state.session_context_for_id(asked.session_id).await;
    let session = session.map_err(session_load_error)?;
    let plan = asked.plan(&session, &state).await;
    let refused = |why| (StatusCode::BAD_REQUEST, why);
    let mut plan = plan.map_err(refused)?;
    if asked.preview {
        let accounts = plan.accounts();
        let only = plan.only(&asked.accounts, asked.signed_out, &state.sign_ins);
        only.map_err(refused)?;
        return Ok(Json(serde_json::json!(AccessPreview {
            preview: true,
            session_id: session.id(),
            chosen: plan.chosen,
            endpoints: plan.endpoints.len(),
            planned: asked.planned(&plan),
            cache_requests: plan.sends_through_cache(),
            hosts: plan.places(),
            accounts,
            left_out: plan.left_out,
        })));
    }
    let by_agent = crate::agent::is_from_agent(&headers);
    let changed = |why: &str| (StatusCode::CONFLICT, why.to_string());
    is_as_allowed(&allowed, || plan.reads()).map_err(|why| changed(&why))?;
    let operation_lock = state.session_operation_lock(session.id()).await;
    let _operation_guard = operation_lock.lock_owned().await;
    if !state.sessions.contains_session(session.id())
        || !state.is_current_session_context(&session).await
    {
        return Err(changed("The session changed or was deleted."));
    }
    let _guard = session.owned_mutation_guard().await;
    if session.access.is_running() {
        return Err(changed("A check of access runs in this session already."));
    }
    let summary = AccessSummary {
        id: Uuid::new_v4(),
        started_at: Utc::now(),
        finished_at: None,
        running: true,
        stopped: false,
        planned: asked.planned(&plan),
        accounts: asked.accounts,
        signed_out: asked.signed_out,
        through_cache: asked.through_cache,
        chosen: plan.chosen,
        left_out: plan.left_out,
        endpoints: plan.endpoints.len(),
        sent: 0,
        failed: 0,
        stand_out: 0,
        ended: Vec::new(),
    };
    let (cancel, cancelled) = watch::channel(false);
    let (gone, ended) = watch::channel(());
    let run = Arc::new(Run {
        state: Arc::clone(&state),
        session: Arc::clone(&session),
        id: summary.id,
        signed_out: asked.signed_out,
        delay: asked.delay,
        next_start: AsyncMutex::new(Instant::now()),
        unsaved: Notify::new(),
        by_agent,
        caches: asked.through_cache.then_some(plan.caches),
        learned: Learned::default(),
    });
    let ends = Ends {
        run: Arc::clone(&run),
        finished: false,
        _gone: gone,
    };
    {
        let mut checks = session.access.checks.lock().unwrap();
        let rows = |it: &[AccessCheck]| it.iter().map(|it| it.rows.len()).sum::<usize>();
        while !checks.is_empty()
            && (checks.len() >= MOST_CHECKS || rows(&checks) + summary.endpoints > MOST_ROWS)
        {
            checks.remove(0);
        }
        checks.push(AccessCheck {
            summary: summary.clone(),
            rows: Vec::new(),
        });
    }
    // The worker waits for the slot, so that a stop finds it from the start.
    let mut slot = session.access.running.lock().unwrap();
    let task = tokio::spawn(run.execute(plan.endpoints, cancelled, ends));
    *slot = Some(Running {
        id: summary.id,
        cancel: Arc::new(cancel),
        ended,
        task: task.abort_handle(),
    });
    drop(slot);
    session.schedule_state_persist();
    Ok(Json(serde_json::json!(summary)))
}

pub async fn stop(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(query): Json<SessionQuery>,
) -> Result<Json<AccessCheck>, ApiError> {
    let session = state.session_context_for_id(query.session_id).await;
    let session = session.map_err(session_load_error)?;
    let operation_lock = state.session_operation_lock(session.id()).await;
    let _operation_guard = operation_lock.lock_owned().await;
    // Not under the mutation guard: storing an exchange persists the session,
    // which takes it.
    let none = || {
        (
            StatusCode::NOT_FOUND,
            "No check with that id is running.".to_string(),
        )
    };
    if !session.access.stop(Some(id)).await {
        return Err(none());
    }
    session.schedule_state_persist();
    session.access.get(id).map(Json).ok_or_else(none)
}

// ── The run ──

struct Run {
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    id: Uuid,
    signed_out: bool,
    delay: Option<FuzzerDelay>,
    /// When the next request may go out, under `delay`.
    next_start: AsyncMutex<Instant>,
    /// A row came that no save was asked for yet.
    unsaved: Notify,
    by_agent: bool,
    /// None when it was not asked for them.
    caches: Option<Caches>,
    learned: Learned,
}

/// Ends the record with its worker, however the worker goes.
struct Ends {
    run: Arc<Run>,
    /// Every endpoint was asked.
    finished: bool,
    /// Dropped after the record has ended.
    _gone: watch::Sender<()>,
}

impl Drop for Ends {
    fn drop(&mut self) {
        let Run { session, id, .. } = &*self.run;
        let stopped = !self.finished;
        session.access.update(*id, |check| check.end(stopped));
        session.schedule_state_persist();
    }
}

/// What came of one request.
struct Sent {
    answer: AccessAnswer,
    /// None when it says nothing: `answer` has why.
    record: Option<TransactionRecord>,
}

impl Sent {
    fn nothing(why: String) -> Self {
        let why = Some(why);
        Self {
            answer: AccessAnswer {
                why,
                ..AccessAnswer::default()
            },
            record: None,
        }
    }

    /// Why nothing can be said by an answer of the owner's.
    fn no_measure(&self) -> Option<String> {
        let Some(record) = &self.record else {
            return self.answer.why.clone();
        };
        match record.status {
            _ if looks_signed_out(record) => Some(SIGNED_OUT.to_string()),
            Some(200..=299) if graphql_error(record).is_some() => {
                Some("The owner gets an error".to_string())
            }
            Some(200..=299) => None,
            Some(status) => Some(format!("The owner gets {status}")),
            None => Some("No answer".to_string()),
        }
    }
}

/// Whether a request that signs nobody in was not given the data. A visitor who
/// is sent home, or told that the request is wrong, was not given it either. A
/// 5xx can be an outage.
fn is_kept(it: &AccessAnswer) -> bool {
    let turned = |status| (300..500).contains(&status) && status != 429;
    let is_turned_away = it.why.is_none() && it.status.is_some_and(turned);
    is_turned_away || matches!(it.verdict, Some(Verdict::Refused | Verdict::Different))
}

/// "Not sent: …." of a check. A refusal is a sentence already.
fn with_why(what: &str, why: &str) -> String {
    format!("{what}: {}.", why.trim_end_matches('.'))
}

/// Why nothing can be said, of a request that went out as the sign-in `who`: with the
/// newer one in HTTP, where that one looks signed out.
async fn with_newer(
    state: &AppState,
    session: &SessionContext,
    who: Option<Uuid>,
    place: &str,
    why: String,
) -> String {
    let who = who.filter(|_| why == SIGNED_OUT);
    let Some((name, _)) = who.and_then(|who| state.sign_ins.by_id(who)) else {
        return why;
    };
    match newer_one(state, session, &name, place).await {
        Some(newer) => format!("{why}. {newer}"),
        None => why,
    }
}

/// How the result of a check begins that ended early: "Stopped after 8 of 23
/// ways: the server answers 429". `done` is empty where it had only begun.
fn ended_early(done: &str, why: &str, sent: usize) -> String {
    let why = why.trim_end_matches('.');
    match done {
        _ if why == STOPPED => format!("Stopped after {}", count_of(sent, "request")),
        "" => format!("Stopped: {why}"),
        _ => format!("Stopped after {done}: {why}"),
    }
}

/// Without these the server would say that nothing has changed, and no more.
pub(crate) fn is_conditional(header: &HeaderRecord) -> bool {
    let name = header.name.to_ascii_lowercase();
    matches!(name.as_str(), "if-none-match" | "if-modified-since")
}

fn credentials(headers: &[HeaderRecord]) -> Vec<(String, String)> {
    let plain = |it: HeaderRecord| (it.name.to_ascii_lowercase(), it.value.trim().to_string());
    of(headers).into_iter().map(plain).collect()
}

impl Run {
    async fn execute(
        self: Arc<Self>,
        endpoints: Vec<Endpoint>,
        mut cancelled: watch::Receiver<bool>,
        mut ends: Ends,
    ) {
        let asking = futures_util::stream::iter(endpoints)
            .for_each_concurrent(AT_ONCE, |endpoint| self.ask_and_keep(endpoint));
        let saving = async {
            loop {
                self.unsaved.notified().await;
                self.session.schedule_state_persist();
                tokio::time::sleep(ROWS_SAVE_INTERVAL).await;
            }
        };
        tokio::select! {
            () = asking => ends.finished = true,
            () = saving => {}
            _ = cancelled.wait_for(|stop| *stop) => {}
        }
        let check = self.session.access.get(self.id);
        if let Some(AccessCheck { summary, rows }) = check {
            let title = match ends.finished {
                true => "Access check finished",
                false => "Access check stopped",
            };
            let mut message = format!(
                "{}, {} of {} stand out",
                // What was planned is the most it can take, not what it took.
                requests_sent(summary.sent, summary.failed, 0),
                summary.stand_out,
                count_of(summary.endpoints, "endpoint"),
            );
            // Without it nothing that was judged reads as nothing that was found.
            let not_judged = rows.iter().filter(|row| row.not_judged.is_some()).count();
            if not_judged > 0 {
                message += &format!(", {not_judged} not judged");
            }
            let log = &self.session.event_log;
            log.push_about(
                EventLevel::Info,
                "access",
                title,
                message,
                ("access", self.id),
            )
            .await;
        }
        drop(ends);
    }

    async fn ask_and_keep(&self, endpoint: Endpoint) {
        let row = self.ask(endpoint).await;
        self.session.access.update(self.id, |check| check.add(row));
        self.unsaved.notify_one();
    }

    /// Asks one endpoint as everybody. The owner is asked first and last: what
    /// changed between the two can have changed for the others in the meantime.
    async fn ask(&self, endpoint: Endpoint) -> AccessRow {
        let Endpoint { asks, place, .. } = &endpoint;
        let mut row = AccessRow {
            method: asks.method.clone(),
            host: place.clone(),
            path: asks.path.clone(),
            operation: endpoint.operation.clone(),
            request: endpoint.request,
            number: endpoint.number,
            stands_out: false,
            not_judged: None,
            owner: endpoint.owner.clone(),
            owner_answer: None,
            accounts: BTreeMap::new(),
            signed_out: None,
            cache: None,
        };
        let Some(record) = self.session.store.get(endpoint.request).await else {
            row.not_judged = Some("No longer in HTTP".to_string());
            return row;
        };
        let mut request = EditableRequest::from_message_record(
            &record.scheme,
            &record.host,
            &record.method,
            &record.path,
            &record.request,
        );
        request.headers.retain(|header| !is_conditional(header));

        // A token can be renewed while a request waits for its turn.
        let as_owner = || async {
            self.turn().await;
            renewed(&self.state, endpoint.who, place, &request).await
        };
        let no_measure = |why: Option<String>| async {
            let (state, session) = (&self.state, &self.session);
            Some(with_newer(state, session, endpoint.who, place, why?).await)
        };
        let owner = self.send(&as_owner().await, record.id).await;
        row.not_judged = no_measure(owner.no_measure()).await;
        row.owner_answer = Some(owner.answer.clone());
        if row.not_judged.is_some() {
            return row;
        }
        let nobody = self.signed_out.then_some(None);
        let whom = endpoint.others.iter().map(Some).chain(nobody);
        let mut others = Vec::new();
        for who in whom {
            let (state, mut request) = (&self.state, request.clone());
            self.turn().await;
            // By the name that the account has now. Its values are read by that
            // after a wait, so it has to be the same account's still.
            let named = || Some(state.sign_ins.by_id(*endpoint.ids.get(who?)?)?.0);
            let name = named();
            let put = put_as(state, &self.session, &mut request, name.as_deref(), place).await;
            let gone = who.filter(|_| name.is_none() || named() != name);
            let put = match gone {
                Some(who) => Err(format!("{who} was saved again or removed")),
                None => put,
            };
            let (sent, token) = match put {
                Ok(token) => (self.send(&request, record.id).await, token),
                Err(why) => (Sent::nothing(why), false),
            };
            others.push((who.cloned(), sent, token));
        }
        let own_request = as_owner().await;
        let again = self.send(&own_request, record.id).await;
        row.not_judged = no_measure(again.no_measure()).await;
        let own = owner.record.zip(again.record);
        let own = own.filter(|_| row.not_judged.is_none()).map(Arc::new);
        let measure = own.clone();
        // A long body takes a while to compare.
        let judging = tokio::task::spawn_blocking(move || {
            if let Some((owner, again)) = measure.as_deref() {
                for (who, Sent { answer, record }, token) in &mut others {
                    let (verdict, why) = match record {
                        Some(it) if may_be_the_token(*token, it) => {
                            (Verdict::Unclear, Some(OWNERS_TOKEN.to_string()))
                        }
                        Some(record) => judge(owner, again, record, who.is_none()),
                        None => (Verdict::Unclear, None),
                    };
                    answer.verdict = Some(verdict);
                    answer.why = why.or(answer.why.take());
                }
            }
            others
        });
        for (who, Sent { answer, .. }, _) in judging.await.unwrap_or_default() {
            match who {
                Some(name) => {
                    row.accounts.insert(name, answer);
                }
                None => row.signed_out = Some(answer),
            }
        }
        let is_given = |it: &AccessAnswer| it.verdict == Some(Verdict::Same);
        row.stands_out =
            row.accounts.values().any(is_given) && row.signed_out.as_ref().is_none_or(is_kept);
        if let Some(own) = own.filter(|_| row.signed_out.as_ref().is_some_and(is_kept)) {
            row.cache = self.ask_the_cache(&endpoint, &own_request, &own).await;
            row.stands_out |= row.cache.as_ref().is_some_and(is_given);
        }
        row
    }

    /// Waits until the next request may go out. One starts at a time, the delay
    /// after the one before it.
    async fn turn(&self) {
        if let Some(delay) = self.delay {
            let mut next = self.next_start.lock().await;
            tokio::time::sleep_until(*next).await;
            *next = Instant::now() + delay.sample();
        }
    }

    async fn send(&self, request: &EditableRequest, source: Uuid) -> Sent {
        let by_agent = self.by_agent;
        let sent = try_send_replay_request_for_session(
            Arc::clone(&self.state),
            Arc::clone(&self.session),
            request.clone(),
            None,
            Some(source),
            None,
            SentFrom::Access {
                by_agent,
                note: crate::model::ACCESS_NOTE,
            },
            &[],
        );
        // Counted before the answer: a stop leaves a row of what is out then.
        let access = &self.session.access;
        access.update(self.id, |check| check.summary.sent += 1);
        let sent = sent.await;
        if let Err(error) = &sent {
            access.update(self.id, |check| {
                check.summary.sent -= 1;
                // Without a row it never left.
                check.summary.failed += usize::from(error.record().is_some());
            });
        }
        let id = match &sent {
            Ok(record) => Some(record.id),
            Err(error) => error.record().map(|record| record.id),
        };
        let number = number_of(&self.session, id).await;
        let record = match sent {
            Ok(record) => record,
            Err(error) => {
                let mut nothing = Sent::nothing(error.to_string());
                nothing.answer.request = id;
                nothing.answer.number = number;
                return nothing;
            }
        };
        let why = if record.cut_off().is_some() {
            Some(CUT_OFF)
        } else if credentials(&record.request.headers) != credentials(&request.headers) {
            Some("A Replace rule changed the sign-in")
        } else {
            None
        };
        Sent {
            answer: AccessAnswer {
                verdict: None,
                why: why.map(str::to_string),
                status: record.status,
                response_bytes: response_bytes(&record),
                request: id,
                number,
            },
            record: why.is_none().then_some(record),
        }
    }
}

// ── A check that its caller waits for ──

/// The id that a window gives its run, to ask how far it is and to stop it.
const RUN_HEADER: &str = "x-sniper-run";
/// Why a run ends that the person stopped.
const STOPPED: &str = "it was stopped";

/// How far a run is.
#[derive(Default)]
pub(crate) struct Progress {
    sent: AtomicUsize,
    /// All of it went out, and it waits for callbacks.
    waits: AtomicBool,
    stopped: AtomicBool,
}

/// The runs that a window follows.
pub(crate) type Runs = Mutex<HashMap<Uuid, Arc<Progress>>>;

/// A run while it goes on. Nobody can ask for it once this is gone.
pub(crate) struct Going {
    state: Arc<AppState>,
    id: Option<Uuid>,
    progress: Arc<Progress>,
}

impl Going {
    /// An id is of one run: by one that goes on already, a window would stop the
    /// run of another.
    pub(crate) fn begin(state: &Arc<AppState>, headers: &HeaderMap) -> Result<Self, Response> {
        let id = headers.get(RUN_HEADER).and_then(|it| it.to_str().ok());
        let id = id.and_then(|it| it.parse().ok());
        let progress = Arc::<Progress>::default();
        if let Some(id) = id {
            let mut runs = state.runs.lock().unwrap();
            if runs.contains_key(&id) {
                let why = "This run is still going.";
                return Err((StatusCode::CONFLICT, why).into_response());
            }
            runs.insert(id, Arc::clone(&progress));
        }
        Ok(Self {
            state: Arc::clone(state),
            id,
            progress,
        })
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.progress.stopped.load(Ordering::Relaxed)
    }

    /// Ends when the person stops the run.
    pub(crate) async fn stopped(&self) {
        while !self.is_stopped() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// One more request went out, and is over.
    pub(crate) fn has_sent_one(&self) {
        self.progress.sent.fetch_add(1, Ordering::Relaxed);
    }
}

impl Drop for Going {
    fn drop(&mut self) {
        if let Some(id) = &self.id {
            self.state.runs.lock().unwrap().remove(id);
        }
    }
}

/// How far a run is. A POST stops it first: whoever started it then gets what
/// was found by then.
pub async fn follow(
    State(state): State<Arc<AppState>>,
    method: Method,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let run = state.runs.lock().unwrap().get(&id).cloned();
    let run = run.ok_or_else(|| (StatusCode::NOT_FOUND, "This run has ended.".to_string()))?;
    if method == Method::POST {
        run.stopped.store(true, Ordering::Relaxed);
    }
    Ok(Json(serde_json::json!({
        "sent": run.sent.load(Ordering::Relaxed),
        "waits": run.waits.load(Ordering::Relaxed),
    })))
}

/// Sends the requests of such a check, one after the other.
struct Sender {
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    /// The run of the agent that asked for it.
    agent: Option<String>,
    /// Nothing more goes out once it is gone.
    caller: Weak<()>,
    /// Says on each row which check sent it.
    note: &'static str,
    going: Going,
}

impl Sender {
    /// Why nothing more goes out: the person stopped it, or nobody waits for it
    /// any more.
    fn is_over(&self) -> Option<String> {
        if self.going.is_stopped() {
            return Some(STOPPED.to_string());
        }
        let agents = &self.state.agents;
        if self.agent.as_ref().is_some_and(|it| !agents.may_send(it)) {
            return Some("the person stopped the agent".to_string());
        }
        let why = "the program or window that started the check went away";
        (self.caller.strong_count() == 0).then(|| why.to_string())
    }

    /// Sends one request, once. The answer has a row in History if it left.
    async fn send(&self, sent: &AtOnceRequest) -> Sent {
        if let Some(why) = self.is_over() {
            return Sent::nothing(why);
        }
        let from = SentFrom::Access {
            by_agent: self.agent.is_some(),
            note: self.note,
        };
        let (state, session) = (&self.state, &self.session);
        // The other checks read an answer, and a WebSocket has none.
        let is_other_site = self.note == OTHER_SITE_NOTE;
        let sent = if is_other_site && is_websocket_upgrade_editable(&sent.request) {
            send_handshake(state, session, sent.request.clone(), from, self.note).await
        } else {
            let sent = try_send_replay_request_for_session(
                Arc::clone(state),
                Arc::clone(session),
                sent.request.clone(),
                sent.target.clone(),
                sent.source_transaction_id,
                sent.http_version.clone(),
                from,
                &[],
            );
            sent.await
        };
        let (record, why) = match sent {
            Ok(record) => (Some(record), None),
            Err(error) => (error.record().cloned(), Some(error.to_string())),
        };
        let request = record.as_ref().map(|it| it.id);
        let count = &self.going.progress.sent;
        count.fetch_add(usize::from(request.is_some()), Ordering::Relaxed);
        Sent {
            answer: AccessAnswer {
                verdict: None,
                status: record.as_ref().and_then(|it| it.status),
                response_bytes: record.as_ref().map_or(0, response_bytes),
                request,
                number: number_of(&self.session, request).await,
                why: why.clone(),
            },
            record: record.filter(|_| why.is_none()),
        }
    }
}

fn response_bytes(record: &TransactionRecord) -> usize {
    let response = record.response.as_ref();
    response.map_or(0, |it| it.decoded_body_size.unwrap_or(it.body_size))
}

/// Runs a check and gives what it found. It outlives its caller: a request that
/// the server has got would otherwise be written down nowhere, and be sent
/// again. An error of the check is one from before it sent anything.
async fn wait_for<F>(
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    headers: &HeaderMap,
    note: &'static str,
    check: impl FnOnce(Sender) -> F,
) -> Result<serde_json::Value, Response>
where
    F: Future<Output = Result<serde_json::Value, String>> + Send + 'static,
{
    let going = Going::begin(&state, headers)?;
    let owner = begin_session_proxy_operation(&state, &session, None, None).await?;
    // It can have ended while the session was waited for. Without its run a call
    // of the agent would count as one of the person.
    let agent = agent_token(headers).map(str::to_string);
    if agent
        .as_ref()
        .is_some_and(|it| state.agents.run_of(it).is_none())
    {
        let why = "This agent run has ended.";
        return Err((StatusCode::CONFLICT, why).into_response());
    }
    let waits = Arc::new(());
    let check = check(Sender {
        state,
        session,
        agent,
        caller: Arc::downgrade(&waits),
        note,
        going,
    });
    let went = tokio::spawn(async move {
        let _owner = owner;
        check.await
    });
    match went.await {
        Ok(went) => went.map_err(|why| (StatusCode::CONFLICT, why).into_response()),
        Err(_) => {
            let why = "The check broke off. Look at HTTP before it is sent again.";
            Err((StatusCode::INTERNAL_SERVER_ERROR, why).into_response())
        }
    }
}

#[cfg(test)]
#[path = "access_tests.rs"]
mod tests;
