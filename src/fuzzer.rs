use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, LazyLock, Mutex as StdMutex,
    },
    time::Duration,
};

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use rand::Rng;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{watch, Mutex as AsyncMutex, Notify, RwLock, RwLockWriteGuard},
    task::JoinHandle,
    time::Instant,
};
use uuid::Uuid;

/// Every code of four digits.
const MAX_FUZZER_PAYLOADS: usize = 10_000;
const MAX_FUZZER_PAYLOAD_BYTES: usize = 64 * 1024;
const MAX_FUZZER_TOTAL_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
const MAX_FUZZER_MARKERS_PER_REQUEST: usize = 128;
const MAX_FUZZER_EXPANDED_REQUEST_BYTES: usize = 4 * 1024 * 1024;
/// Sniper multiplies payloads by positions; one attack sends no more than this.
const MAX_FUZZER_REQUESTS: usize = 50_000;
const MAX_FUZZER_CONCURRENCY: usize = 16;
/// The window knows a cut attack by the first two words (`web/app.js`).
const CUT_ATTACK_NOTE: &str = "Sniper ended during this attack. Results of the last seconds may be missing; History has the requests.";
/// Distinct errors an ended attack keeps as notes; each result keeps its own.
const MAX_FUZZER_NOTES: usize = 20;
/// The least time between two saves of the results that come in: each writes
/// the results of every attack again. The end of an attack is saved at once.
const RESULTS_SAVE_INTERVAL: Duration = Duration::from_secs(10);
/// How long a stop waits for requests in flight before abandoning them.
const STOP_GRACE: Duration = Duration::from_secs(5);
/// The longest wait between requests.
const MAX_FUZZER_DELAY_MS: u64 = 60_000;
const MAX_FUZZER_STOP_MATCH_BYTES: usize = 1024;
/// The most characters of a value that a cell of the results is given.
const MAX_FUZZER_SHOWN_VALUE_CHARS: usize = 1_000;

/// A position is `§original§`, as Burp marks one, or `$payload$`, whose
/// original is empty. Sniper leaves every other position at its original.
static MARKER_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$payload\$|§([^§]*)§").expect("valid marker regex"));

mod odd;

use base64::{engine::general_purpose::STANDARD, Engine as _};

use crate::{
    as_written,
    event_log::{count_of, requests_sent, EventLevel},
    model::{
        percent_encode, BodyEncoding, EditableRequest, HeaderRecord, MessageRecord,
        RequestTargetOverride,
    },
    proxy,
    sequence::{value_taken, ExtractionRule, Place, PlaceReader},
    session::SessionContext,
    sign_ins,
    state::AppState,
    store::TransactionStore,
};

/// Part of a body that is not text: its bytes, or a position's original.
enum BodyPart {
    Bytes(Vec<u8>),
    Position(Vec<u8>),
}

/// A body that is not text keeps its positions between Base64 pieces, each
/// piece and each original Base64 by itself. `§` and `$` are not Base64, so no
/// byte of the body pairs up into a position, as byte A7 (`§`) does in Burp.
fn base64_body_parts(body: &str) -> Result<Vec<BodyPart>> {
    let decode = |piece: &str| {
        STANDARD
            .decode(piece)
            .map_err(|_| anyhow!("The request body is not valid Base64 around its positions."))
    };
    let mut parts = Vec::new();
    let mut cursor = 0;
    for captures in MARKER_REGEX.captures_iter(body) {
        let found = captures.get(0).expect("the whole match");
        parts.push(BodyPart::Bytes(decode(&body[cursor..found.start()])?));
        let original = captures.get(1).map_or("", |original| original.as_str());
        parts.push(BodyPart::Position(decode(original)?));
        cursor = found.end();
    }
    parts.push(BodyPart::Bytes(decode(&body[cursor..])?));
    Ok(parts)
}

/// A Base64 body's bytes with every position at its original, which is what
/// the CLI checks a template's framing against.
pub fn base64_body_originals(body: &str) -> Result<Vec<u8>> {
    Ok(base64_body_parts(body)?
        .into_iter()
        .flat_map(|part| match part {
            BodyPart::Bytes(bytes) | BodyPart::Position(bytes) => bytes,
        })
        .collect())
}

fn has_base64_body_positions(request: &EditableRequest) -> bool {
    request.body_encoding == BodyEncoding::Base64 && MARKER_REGEX.is_match(&request.body)
}

/// How payloads fill the positions, as Burp Intruder and Caido Automate name it.
/// Pitchfork is no variant: a build that predates it would set aside a file
/// with one. It is `BatteringRam` with `pitchfork` beside it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FuzzerAttackType {
    /// Each position in turn takes every payload; the others keep their original.
    Sniper,
    /// Every position takes the same payload at once.
    #[default]
    BatteringRam,
}

/// The payloads of an attack: one list for every position, or Pitchfork's, a
/// list for each position. Request 1 takes the first of each, and the attack
/// ends with the shortest list.
pub enum FuzzerPayloads {
    One(Vec<String>),
    PerPosition(Vec<Vec<String>>),
}

impl From<Vec<String>> for FuzzerPayloads {
    fn from(payloads: Vec<String>) -> Self {
        Self::One(payloads)
    }
}

/// The line between two lists in the draft's text of payloads. The other ways to
/// attack take the first list. A build that predates Pitchfork shows this line
/// among the payloads, and keeps it.
pub const NEXT_LIST: &str = "§ next position §";

/// The lists in the draft's text of payloads, each a text of lines.
pub fn payload_lists(text: &str) -> impl Iterator<Item = &str> {
    static DIVIDER: LazyLock<String> = LazyLock::new(|| format!("\n{NEXT_LIST}\n"));
    text.split(DIVIDER.as_str())
}

pub fn join_payload_lists<T: AsRef<str>>(lists: &[T]) -> String {
    let lists: Vec<&str> = lists.iter().map(AsRef::as_ref).collect();
    lists.join(&format!("\n{NEXT_LIST}\n"))
}

/// Which list ends a Pitchfork attack before the others do, in words.
pub fn shortest_list(lists: &[Vec<String>]) -> Option<String> {
    let (at, shortest) = (lists.iter().enumerate()).min_by_key(|(_, list)| list.len())?;
    lists
        .iter()
        .any(|list| list.len() > shortest.len())
        .then(|| {
            let payloads = count_of(shortest.len(), "payload");
            format!(
                "The list of position {} ends first, after {payloads}.",
                at + 1
            )
        })
}

/// The requests of an attack in sending order: for Sniper the position and
/// the payload index, for Battering ram the payload index alone.
pub(crate) fn plan_requests(
    attack_type: FuzzerAttackType,
    positions: usize,
    payloads: usize,
) -> Vec<(Option<usize>, usize)> {
    match attack_type {
        FuzzerAttackType::BatteringRam => (0..payloads).map(|payload| (None, payload)).collect(),
        FuzzerAttackType::Sniper => (0..positions)
            .flat_map(|position| (0..payloads).map(move |payload| (Some(position), payload)))
            .collect(),
    }
}

/// `Completed` and `Failed` only: a build that predates running and stopped
/// attacks reads session state written by this one, and an unknown status
/// would make it set the whole file aside. `running` and `stopped` say the rest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FuzzerAttackStatus {
    Completed,
    /// At least one request was not sent or got no answer.
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FuzzerAttackResult {
    #[serde(default)]
    pub index: usize,
    /// Pitchfork's, one for each position, are lines of it.
    #[serde(default)]
    pub payload: String,
    pub transaction_id: Option<Uuid>,
    pub status: Option<u16>,
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub response_bytes: usize,
    pub note: Option<String>,
    /// Why the response did not come whole. It is an answer all the same, so
    /// `note`, which says that there was none, stays empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut_off: Option<String>,
    /// The position Sniper put the payload in; none for Battering ram.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<usize>,
    /// Its response matched the attack's stop pattern, which stopped it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub matched: bool,
}

/// The wait before each request but the first: `min_ms`, or a random time up
/// to `max_ms`, as Burp's random variations and ffuf's `-p 0.2-0.8` do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FuzzerDelay {
    pub min_ms: u64,
    pub max_ms: u64,
}

impl FuzzerDelay {
    /// Template scans take the same delay, under the same limits.
    pub(crate) fn check(&self) -> Result<(), String> {
        if self.min_ms > self.max_ms || self.max_ms > MAX_FUZZER_DELAY_MS {
            return Err(format!(
                "The delay is 0–{MAX_FUZZER_DELAY_MS} ms, its shortest no longer than its longest."
            ));
        }
        Ok(())
    }

    pub(crate) fn sample(&self) -> Duration {
        let ms = if self.max_ms > self.min_ms {
            rand::thread_rng().gen_range(self.min_ms..=self.max_ms)
        } else {
            self.min_ms
        };
        Duration::from_millis(ms)
    }
}

/// The attack stops at the first response whose headers or body contain
/// `text`, in any case, or match it as a regex.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FuzzerStopMatch {
    pub text: String,
    #[serde(default)]
    pub regex: bool,
}

enum StopMatcher {
    /// Lowercased, for the lowercased response.
    Text(String),
    Regex(Regex),
}

impl StopMatcher {
    fn new(stop: &FuzzerStopMatch) -> std::result::Result<Self, String> {
        if stop.text.is_empty() {
            return Err("The text to stop at is empty.".to_string());
        }
        if stop.text.len() > MAX_FUZZER_STOP_MATCH_BYTES {
            return Err(format!(
                "The text to stop at is over {MAX_FUZZER_STOP_MATCH_BYTES} bytes."
            ));
        }
        if !stop.regex {
            return Ok(Self::Text(stop.text.to_lowercase()));
        }
        // A response reads as lines, so `^` and `$` hold one, CRLF included.
        RegexBuilder::new(&stop.text)
            .multi_line(true)
            .crlf(true)
            .size_limit(1 << 20)
            .build()
            .map(Self::Regex)
            .map_err(|error| {
                // A syntax error draws the pattern with a caret over lines; its
                // last line says what is wrong.
                let detail = error.to_string();
                let reason = detail.lines().last().unwrap_or_default();
                format!(
                    "The stop pattern is not a valid regex: {}",
                    reason.trim().trim_start_matches("error: ")
                )
            })
    }

    fn matches(&self, response: &str) -> bool {
        match self {
            Self::Text(needle) => response.to_lowercase().contains(needle.as_str()),
            Self::Regex(regex) => regex.is_match(response),
        }
    }
}

/// The response as its headers, one `name: value` a line, a blank line, then
/// the body, and how long the headers are.
pub(crate) fn response_text(response: &MessageRecord) -> (String, usize) {
    let mut text = String::new();
    for header in &response.headers {
        text.push_str(&header.name);
        text.push_str(": ");
        text.push_str(&header.value);
        text.push_str("\r\n");
    }
    let head = text.len();
    text.push_str("\r\n");
    text.push_str(&response.text_or_bytes());
    (text, head)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FuzzerAttackRecord {
    pub id: Uuid,
    pub started_at: DateTime<Utc>,
    pub completed_at: DateTime<Utc>,
    pub status: FuzzerAttackStatus,
    pub template: EditableRequest,
    /// The server the requests went to, where it was chosen beside the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<RequestTargetOverride>,
    #[serde(default)]
    pub payload_count: usize,
    #[serde(default)]
    pub marker_count: usize,
    #[serde(default)]
    pub results: Vec<FuzzerAttackResult>,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub attack_type: FuzzerAttackType,
    #[serde(default, skip_serializing_if = "is_false")]
    pub pitchfork: bool,
    #[serde(default)]
    pub url_encode: bool,
    /// Requests the attack sends; records from before it was kept say 0.
    #[serde(default)]
    pub planned: usize,
    #[serde(default = "one")]
    pub concurrency: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay: Option<FuzzerDelay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_match: Option<FuzzerStopMatch>,
    /// Still sending. Checkpoints keep its results as a stopped attack: a
    /// restart must neither discard completed work nor resume network traffic.
    #[serde(default, skip_serializing_if = "is_false")]
    pub running: bool,
    /// Stopped before every request was sent.
    #[serde(default, skip_serializing_if = "is_false")]
    pub stopped: bool,
    /// The value that a column of the results takes out of each response. The
    /// values are read from the responses each time and never saved here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown_value: Option<ExtractionRule>,
}

/// An attack as it is read, with what is not saved of it.
#[derive(Debug, Serialize, Deserialize)]
pub struct FuzzerAttackView {
    #[serde(flatten)]
    pub record: FuzzerAttackRecord,
    /// How odd each result is, when that was asked for: one number for each
    /// from the first on, also those the reader has already, since every result
    /// that comes in changes them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub odd: Option<Vec<u32>>,
}

impl FuzzerAttackView {
    /// The results with their numbers, the oddest first and like ones in the
    /// attack's order. None from a Sniper that does not know the question.
    pub fn oddest_first(&self) -> Option<Vec<(u32, &FuzzerAttackResult)>> {
        let odd = self.odd.as_ref()?.iter().copied();
        let mut results: Vec<_> = odd.zip(&self.record.results).collect();
        results.sort_by_key(|(odd, _)| std::cmp::Reverse(*odd));
        Some(results)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FuzzerAttackSummary {
    pub id: Uuid,
    pub started_at: DateTime<Utc>,
    pub completed_at: DateTime<Utc>,
    pub status: FuzzerAttackStatus,
    pub host: String,
    pub path: String,
    pub payload_count: usize,
    pub result_count: usize,
    /// How many of the results are requests that were not sent or got no answer.
    #[serde(default)]
    pub failed_count: usize,
    #[serde(default)]
    pub planned: usize,
    #[serde(default, skip_serializing_if = "is_false")]
    pub running: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub stopped: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct FuzzerAttackPayload {
    pub session_id: Option<Uuid>,
    #[serde(default)]
    pub expected_active_session_id: Option<Uuid>,
    #[serde(default)]
    pub expected_workspace_revision: Option<u64>,
    pub template: EditableRequest,
    /// The places of the template's headers that were typed without a space after
    /// the colon.
    #[serde(default)]
    pub unspaced: Vec<usize>,
    #[serde(default)]
    pub payloads: Vec<String>,
    /// Pitchfork: a list for each position, in place of `payloads`.
    #[serde(default)]
    pub payload_lists: Vec<Vec<String>>,
    pub source_transaction_id: Option<Uuid>,
    pub http_version: Option<String>,
    pub target: Option<RequestTargetOverride>,
    /// Battering ram when left out, which is what this API did before Sniper.
    #[serde(default)]
    pub attack_type: FuzzerAttackType,
    #[serde(default = "yes")]
    pub url_encode: bool,
    #[serde(default = "one")]
    pub concurrency: usize,
    #[serde(default)]
    pub delay: Option<FuzzerDelay>,
    #[serde(default)]
    pub stop_match: Option<FuzzerStopMatch>,
}

impl FuzzerAttackPayload {
    /// Its payloads, taken out of it.
    pub fn take_payloads(&mut self) -> std::result::Result<FuzzerPayloads, String> {
        let lists = std::mem::take(&mut self.payload_lists);
        let payloads = std::mem::take(&mut self.payloads);
        if lists.is_empty() {
            return Ok(FuzzerPayloads::One(payloads));
        }
        if !payloads.is_empty() || self.attack_type == FuzzerAttackType::Sniper {
            return Err("payload_lists is Pitchfork: it goes without payloads and without attack_type sniper.".to_string());
        }
        Ok(FuzzerPayloads::PerPosition(lists))
    }
}

fn one() -> usize {
    1
}

fn yes() -> bool {
    true
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// How an attack sends, besides its request and payloads.
#[derive(Clone, Debug)]
pub struct FuzzerAttackOptions {
    pub attack_type: FuzzerAttackType,
    pub url_encode: bool,
    pub concurrency: usize,
    pub delay: Option<FuzzerDelay>,
    pub stop_match: Option<FuzzerStopMatch>,
    /// Whether the agent started it, which may send only where it asked to.
    pub by_agent: bool,
    /// The headers of the template that go out without a space after the colon,
    /// by their place. A payload moves none: a line end in one is refused.
    pub unspaced: Vec<usize>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FuzzerStartError {
    /// No attack could run as asked; the text says why.
    Invalid(String),
    /// The session already runs one; it has to finish or be stopped first.
    Busy,
}

struct RunningAttack {
    id: Uuid,
    cancel: watch::Sender<bool>,
    task: JoinHandle<()>,
}

enum RunningSlot {
    Starting(Uuid),
    Active(RunningAttack),
}

impl RunningSlot {
    fn id(&self) -> Uuid {
        match self {
            Self::Starting(id) => *id,
            Self::Active(attack) => attack.id,
        }
    }
}

struct StartingSlotGuard<'a> {
    store: &'a FuzzerStore,
    id: Uuid,
    armed: bool,
}

impl Drop for StartingSlotGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.store.clear_running(self.id);
        }
    }
}

pub struct FuzzerStore {
    max_entries: usize,
    attacks: RwLock<VecDeque<FuzzerAttackRecord>>,
    /// Another number for each change of `attacks`: `fuzzer.json` is written
    /// when it has not the number of the store.
    revision: AtomicU64,
    running: StdMutex<Option<RunningSlot>>,
    /// Serializes `stop()` calls so a concurrent shutdown or session deletion
    /// waits until the running worker has actually joined instead of seeing an
    /// already-emptied `running` slot.
    stop_lock: tokio::sync::Mutex<()>,
}

impl FuzzerStore {
    pub fn new(max_entries: usize) -> Self {
        Self::from_attacks(max_entries, 0, Vec::new())
    }

    pub fn from_attacks(
        max_entries: usize,
        revision: u64,
        records: Vec<FuzzerAttackRecord>,
    ) -> Self {
        let mut attacks = VecDeque::with_capacity(records.len().min(max_entries));
        attacks.extend(records.into_iter().take(max_entries));
        Self {
            max_entries,
            attacks: RwLock::new(attacks),
            revision: AtomicU64::new(revision),
            running: StdMutex::new(None),
            stop_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Read it before the attacks: a change in between is then saved again,
    /// not taken for saved.
    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    async fn attacks_to_change(&self) -> RwLockWriteGuard<'_, VecDeque<FuzzerAttackRecord>> {
        let attacks = self.attacks.write().await;
        self.revision.fetch_add(1, Ordering::Release);
        attacks
    }

    pub async fn insert(&self, record: FuzzerAttackRecord) -> Vec<FuzzerAttackRecord> {
        let mut attacks = self.attacks_to_change().await;
        attacks.push_front(record);
        let mut evicted = Vec::new();
        while attacks.len() > self.max_entries {
            if let Some(record) = attacks.pop_back() {
                evicted.push(record);
            }
        }
        evicted
    }

    pub async fn list(&self, limit: Option<usize>) -> Vec<FuzzerAttackSummary> {
        self.attacks
            .read()
            .await
            .iter()
            .take(limit.unwrap_or(self.max_entries).min(self.max_entries))
            .map(FuzzerAttackRecord::summary)
            .collect()
    }

    pub async fn get(&self, id: Uuid) -> Option<FuzzerAttackRecord> {
        self.attacks
            .read()
            .await
            .iter()
            .find(|attack| attack.id == id)
            .cloned()
    }

    /// Checkpoint running attacks without changing the live worker. Restoring
    /// this snapshot keeps completed results but never resumes the requests.
    pub async fn snapshot(&self, limit: Option<usize>) -> Vec<FuzzerAttackRecord> {
        let records: Vec<_> = self
            .attacks
            .read()
            .await
            .iter()
            .take(limit.unwrap_or(self.max_entries).min(self.max_entries))
            .cloned()
            .collect();
        records
            .into_iter()
            .map(|mut attack| {
                if attack.running {
                    end_record(&mut attack, true);
                    // Only a crash leaves this copy as the last one: the end of
                    // the attack is saved over it.
                    attack.notes.insert(0, CUT_ATTACK_NOTE.to_string());
                }
                attack
            })
            .collect()
    }

    pub async fn len(&self) -> usize {
        self.attacks.read().await.len()
    }

    pub async fn is_empty(&self) -> bool {
        self.attacks.read().await.is_empty()
    }

    pub async fn replace_all(&self, records: Vec<FuzzerAttackRecord>) {
        let mut attacks = self.attacks_to_change().await;
        attacks.clear();
        attacks.extend(records.into_iter().take(self.max_entries));
    }

    pub async fn remove_and_restore(&self, id: Uuid, restore: Vec<FuzzerAttackRecord>) -> bool {
        let mut attacks = self.attacks_to_change().await;
        let before = attacks.len();
        attacks.retain(|attack| attack.id != id);
        let removed = attacks.len() < before;
        if removed {
            for record in restore {
                if attacks.len() >= self.max_entries {
                    break;
                }
                attacks.push_back(record);
            }
        }
        removed
    }

    async fn update(&self, id: Uuid, change: impl FnOnce(&mut FuzzerAttackRecord)) {
        if let Some(record) = self
            .attacks_to_change()
            .await
            .iter_mut()
            .find(|attack| attack.id == id)
        {
            change(record);
        }
    }

    /// Sets the value a column of the attack's results shows, or takes the
    /// column away. False when the attack is not there.
    pub async fn show_value(&self, id: Uuid, rule: Option<ExtractionRule>) -> bool {
        let mut found = false;
        self.update(id, |record| {
            record.shown_value = rule;
            found = true;
        })
        .await;
        found
    }

    /// The attack's column, and which of these requests are answered ones of
    /// its results: the record of one without an answer holds Sniper's words.
    async fn shown_rows(&self, id: Uuid, asked: &[Uuid]) -> Option<(ExtractionRule, Vec<Uuid>)> {
        let attacks = self.attacks.read().await;
        let attack = attacks.iter().find(|attack| attack.id == id)?;
        let answered = attack.results.iter().filter(|result| result.note.is_none());
        let rows = answered.filter_map(|result| result.transaction_id);
        Some((
            attack.shown_value.clone()?,
            rows.filter(|row| asked.contains(row)).collect(),
        ))
    }

    pub fn is_running(&self) -> bool {
        let active = self.running.lock().unwrap().as_ref().is_some_and(
            |slot| !matches!(slot, RunningSlot::Active(running) if running.task.is_finished()),
        );
        active || self.stop_lock.try_lock().is_err()
    }

    fn clear_running(&self, id: Uuid) {
        let mut running = self.running.lock().unwrap();
        if running.as_ref().is_some_and(|slot| slot.id() == id) {
            *running = None;
        }
    }

    /// Stops the running attack (that one only, when `id` is given): requests
    /// in flight are dropped and listed as such, and one being stored is finished unless that
    /// takes longer than the grace period. True when an attack was running.
    /// Not under the session's mutation guard: storing an exchange persists
    /// the session, which takes it.
    pub async fn stop(&self, id: Option<Uuid>) -> bool {
        let _stop_guard = self.stop_lock.lock().await;
        let slot = {
            let mut guard = self.running.lock().unwrap();
            if id.is_some_and(|id| guard.as_ref().is_none_or(|slot| slot.id() != id)) {
                return false;
            }
            guard.take()
        };
        let Some(slot) = slot else {
            return false;
        };
        let running = match slot {
            RunningSlot::Starting(starting_id) => {
                self.update(starting_id, |record| {
                    if record.running {
                        end_record(record, true);
                    }
                })
                .await;
                return true;
            }
            RunningSlot::Active(running) => running,
        };
        struct RestoreRunningOnCancel<'a> {
            slot: &'a StdMutex<Option<RunningSlot>>,
            running: Option<RunningAttack>,
        }
        impl Drop for RestoreRunningOnCancel<'_> {
            fn drop(&mut self) {
                if let Some(running) = self.running.take() {
                    running.task.abort();
                    let mut guard = self.slot.lock().unwrap();
                    if guard.is_none() {
                        *guard = Some(RunningSlot::Active(running));
                    }
                }
            }
        }
        let running_id = running.id;
        let mut guard = RestoreRunningOnCancel {
            slot: &self.running,
            running: Some(running),
        };
        let active = guard.running.as_mut().expect("running slot set");
        let _ = active.cancel.send(true);
        if tokio::time::timeout(STOP_GRACE, &mut active.task)
            .await
            .is_err()
        {
            active.task.abort();
            let _ = (&mut active.task).await;
        }
        guard.running.take();
        // An aborted worker could not end its record.
        self.update(running_id, |record| {
            if record.running {
                end_record(record, true);
            }
        })
        .await;
        true
    }
}

/// The values of an attack's column, for the results a reader has on screen.
#[derive(Debug, Serialize)]
pub struct FuzzerShownValues {
    pub rule: ExtractionRule,
    /// By `transaction_id`; none where the rule finds nothing.
    pub values: HashMap<Uuid, Option<String>>,
}

/// Reads the values of these results out of their responses, one body at a
/// time. None when the attack or its column is gone.
pub async fn shown_values(
    state: &AppState,
    session: &SessionContext,
    id: Uuid,
    asked: &[Uuid],
    by_agent: bool,
) -> Option<FuzzerShownValues> {
    let (rule, rows) = session.fuzzer.shown_rows(id, asked).await?;
    let mut values = HashMap::with_capacity(rows.len());
    for row in rows {
        let record = session.store.get(row).await;
        let mut value = None;
        if let Some(response) = record.and_then(|record| record.response) {
            let unseen = match by_agent {
                true => {
                    let (text, _) = response_text(&response);
                    Some(state.unseen_in(session, &text).await)
                }
                false => None,
            };
            let rule = rule.clone();
            // On a large body a pattern can take long.
            let taken = move || value_taken(&rule, &response, unseen.as_ref());
            value = tokio::task::spawn_blocking(taken).await.ok().flatten();
        }
        if let Some(value) = &mut value {
            if let Some((end, _)) = value.char_indices().nth(MAX_FUZZER_SHOWN_VALUE_CHARS) {
                value.truncate(end);
                value.push('…');
            }
        }
        values.insert(row, value);
    }
    Some(FuzzerShownValues { rule, values })
}

impl FuzzerAttackRecord {
    pub fn failed_count(&self) -> usize {
        let failed = self.results.iter().filter(|result| result.note.is_some());
        failed.count()
    }

    /// Of a running attack only the results after the first `after`, for who has
    /// those. An ended one keeps them all: ending sorts them.
    pub fn keep_after(&mut self, after: usize) {
        if self.running {
            self.results.drain(..after.min(self.results.len()));
        }
    }

    /// How odd each result is among the others, in their order. Read from the
    /// responses in History each time and never saved: the next result that
    /// comes in changes it, and so does a request that is deleted there.
    pub async fn odd(&self, store: &TransactionStore) -> Vec<u32> {
        let ids: Vec<_> = self.results.iter().map(|it| it.transaction_id).collect();
        let heads = store
            .read_without_bodies(&ids, |record| {
                record.response.as_ref().map(odd::ResponseHead::of)
            })
            .await;
        let results = self.results.clone();
        tokio::task::spawn_blocking(move || odd::oddness(&results, &heads))
            .await
            .unwrap_or_default()
    }

    /// "8 of 11 requests sent, 3 failed": a request that failed has a result
    /// too, so the number of results alone does not say what was sent.
    pub fn requests_sent(&self) -> String {
        let failed = self.failed_count();
        requests_sent(self.results.len() - failed, failed, self.planned)
    }

    /// Where it goes. The `Host` in the template can name another place.
    fn destination(&self) -> String {
        let chosen = self.target.as_ref().map(|target| {
            let place = crate::agent::acts::origin(&self.template, Some(target));
            place.split_once("://").map(|(_, host)| host.to_string())
        });
        chosen.flatten().unwrap_or(self.template.host.clone())
    }

    fn url_for_the_log(&self) -> String {
        let target = proxy::target_for_the_log(&self.template.path);
        crate::model::url_as_written(&self.destination(), &target)
    }

    pub fn summary(&self) -> FuzzerAttackSummary {
        FuzzerAttackSummary {
            id: self.id,
            started_at: self.started_at,
            completed_at: self.completed_at,
            status: self.status.clone(),
            host: self.destination(),
            path: self.template.path.clone(),
            payload_count: self.payload_count,
            result_count: self.results.len(),
            failed_count: self.failed_count(),
            planned: self.planned,
            running: self.running,
            stopped: self.stopped,
        }
    }
}

/// What an attack sends, checked before anything goes out: at least one
/// position, the payload limits, and at most `MAX_FUZZER_REQUESTS` requests.
pub(crate) struct AttackPlan {
    pub positions: usize,
    /// What goes into a request: one payload, or one for each position.
    pub payloads: Vec<Vec<String>>,
    pub requests: Vec<(Option<usize>, usize)>,
    /// Which list of Pitchfork's ends the attack before the others do.
    pub shortest: Option<String>,
}

impl AttackPlan {
    /// The template without a payload, and the first request, as they go out.
    pub(crate) fn samples(
        &self,
        template: &EditableRequest,
        url_encode: bool,
        sets_length: bool,
    ) -> Result<[EditableRequest; 2]> {
        let (position, payload) = self.requests[0];
        let payloads: Vec<_> = self.payloads[payload].iter().map(String::as_str).collect();
        let build = |payloads: &[&str], position| {
            build_request_with(template, payloads, position, url_encode, sets_length)
        };
        Ok([build(&[""], Some(usize::MAX))?, build(&payloads, position)?])
    }

    /// Whether the body of a request of this can hold another. A payload can be
    /// its length, or the name of a header that says where it ends.
    pub(crate) fn can_hold_another(&self, template: &EditableRequest, sets_length: bool) -> bool {
        let says_the_end = |name: &str| {
            ["content-length", "transfer-encoding"]
                .iter()
                .any(|it| name.trim().eq_ignore_ascii_case(it))
        };
        let names_the_end = |name: &str| {
            let mut marks = MARKER_REGEX.find_iter(name);
            let Some(mark) = marks.next() else {
                return false;
            };
            let (before, after) = (&name[..mark.start()], &name[mark.end()..]);
            let payloads = || self.payloads.iter().flatten();
            marks.next().is_some()
                || before.trim().len() + after.trim().len() <= "transfer-encoding".len()
                    && payloads().any(|it| says_the_end(&format!("{before}{it}{after}")))
        };
        let is_filled_in = |header: &HeaderRecord| {
            names_the_end(&header.name)
                || says_the_end(&header.name) && MARKER_REGEX.is_match(&header.value)
        };
        let varies = MARKER_REGEX.is_match(&template.body);
        let without_payload =
            build_request_with(template, &[""], Some(usize::MAX), false, sets_length);
        !template.body.is_empty() && template.headers.iter().any(is_filled_in)
            || without_payload.is_ok_and(|mut request| {
                request.body = template.body.clone();
                as_written::can_hold_another_filled_in(&request, varies, sets_length)
            })
    }
}

pub(crate) fn plan_attack(
    template: &EditableRequest,
    payloads: impl Into<FuzzerPayloads>,
    options: &FuzzerAttackOptions,
) -> Result<AttackPlan> {
    let positions = count_positions(template);
    if positions == 0 {
        return Err(anyhow!(
            "Mark at least one position: choose a value and mark it, or write §value§ or $payload$ in the request."
        ));
    }
    validate_marker_count(positions)?;
    // No payload makes such a body decode, so nothing is sent.
    if has_base64_body_positions(template) {
        base64_body_parts(&template.body)?;
    }
    let mut shortest = None;
    let payloads: Vec<Vec<String>> = match payloads.into() {
        FuzzerPayloads::One(payloads) => {
            let payloads = normalize_payloads(payloads);
            validate_fuzzer_payloads(&payloads)?;
            payloads.into_iter().map(|payload| vec![payload]).collect()
        }
        FuzzerPayloads::PerPosition(lists) => {
            if lists.len() != positions {
                return Err(anyhow!(
                    "Pitchfork takes one list for each position: {}, {}.",
                    count_of(positions, "position"),
                    count_of(lists.len(), "list")
                ));
            }
            let lists: Vec<_> = lists.into_iter().map(normalize_payloads).collect();
            if let Some(at) = lists.iter().position(Vec::is_empty) {
                return Err(anyhow!("Position {} has no payloads", at + 1));
            }
            validate_fuzzer_payloads(&lists.concat())?;
            shortest = shortest_list(&lists);
            let rows = lists.iter().map(Vec::len).min().unwrap_or_default();
            let row = |at: usize| lists.iter().map(|list| list[at].clone()).collect();
            (0..rows).map(row).collect()
        }
    };
    if payloads.is_empty() {
        return Err(anyhow!("Fuzzer needs at least one payload"));
    }
    validate_fuzzer_expanded_request_budget(
        template,
        &payloads,
        options.attack_type,
        options.url_encode,
    )?;
    let requests = plan_requests(options.attack_type, positions, payloads.len());
    if requests.len() > MAX_FUZZER_REQUESTS {
        return Err(anyhow!(
            "This attack would send {} requests; an attack sends at most {MAX_FUZZER_REQUESTS}. Use fewer payloads or positions.",
            requests.len()
        ));
    }
    Ok(AttackPlan {
        positions,
        payloads,
        requests,
        shortest,
    })
}

/// Whether a built request can be sent, by the checks Replay applies.
fn sendable(
    request: &EditableRequest,
    target: Option<&RequestTargetOverride>,
) -> std::result::Result<(), String> {
    crate::api::validate_runnable_editable_request(request)?;
    if let Some(target) = target {
        crate::api::validate_request_target_override_for_request(request, target)?;
    }
    Ok(())
}

/// Starts an attack in the background and returns its running record. A
/// request that cannot be sent becomes a result that says why; whether a
/// request is valid can depend on its payload (a base64 body, a host), so the
/// only request check up front is one no payload changes: a truncated body.
#[allow(clippy::too_many_arguments)]
pub async fn start_attack(
    state: Arc<AppState>,
    session: Arc<crate::session::SessionContext>,
    template: EditableRequest,
    payloads: impl Into<FuzzerPayloads>,
    source_transaction_id: Option<Uuid>,
    http_version: Option<String>,
    target: Option<RequestTargetOverride>,
    options: FuzzerAttackOptions,
) -> std::result::Result<FuzzerAttackRecord, FuzzerStartError> {
    let payloads = payloads.into();
    let pitchfork = matches!(payloads, FuzzerPayloads::PerPosition(_));
    if !(1..=MAX_FUZZER_CONCURRENCY).contains(&options.concurrency) {
        return Err(FuzzerStartError::Invalid(format!(
            "Concurrency is 1–{MAX_FUZZER_CONCURRENCY} requests at once."
        )));
    }
    if let Some(delay) = options.delay {
        delay.check().map_err(FuzzerStartError::Invalid)?;
    }
    let stop_matcher = options
        .stop_match
        .as_ref()
        .map(StopMatcher::new)
        .transpose()
        .map_err(FuzzerStartError::Invalid)?;
    if template.preview_truncated {
        return Err(FuzzerStartError::Invalid(
            "request body preview is truncated and cannot be replayed safely".to_string(),
        ));
    }
    let plan = plan_attack(&template, payloads, &options)
        .map_err(|error| FuzzerStartError::Invalid(error.to_string()))?;
    let attack_id = Uuid::new_v4();
    let stale_finished_id = {
        let mut slot = session.fuzzer.running.lock().unwrap();
        let stale = if matches!(
            slot.as_ref(),
            Some(RunningSlot::Active(running)) if running.task.is_finished()
        ) {
            slot.take().map(|finished| finished.id())
        } else {
            None
        };
        if slot.is_some() {
            return Err(FuzzerStartError::Busy);
        }
        *slot = Some(RunningSlot::Starting(attack_id));
        stale
    };
    // Before the first await: a caller that goes away there must not leave
    // the slot taken, under an id nobody was told and so nobody can stop.
    let mut starting_guard = StartingSlotGuard {
        store: &session.fuzzer,
        id: attack_id,
        armed: true,
    };
    if let Some(finished_id) = stale_finished_id {
        session
            .fuzzer
            .update(finished_id, |record| {
                if record.running {
                    end_record(record, true);
                }
            })
            .await;
    }

    let started_at = Utc::now();
    let mut record = FuzzerAttackRecord {
        id: attack_id,
        started_at,
        completed_at: started_at,
        status: FuzzerAttackStatus::Completed,
        template: template.clone(),
        target: target.clone(),
        payload_count: plan.payloads.len(),
        marker_count: plan.positions,
        results: Vec::new(),
        notes: Vec::new(),
        attack_type: options.attack_type,
        pitchfork,
        url_encode: options.url_encode,
        planned: plan.requests.len(),
        concurrency: options.concurrency,
        delay: options.delay,
        stop_match: options.stop_match.clone(),
        running: true,
        stopped: false,
        shown_value: None,
    };
    session.fuzzer.insert(record.clone()).await;
    session
        .event_log
        .push_about(
            EventLevel::Info,
            "fuzzer",
            "Started",
            format!(
                "{} · {}",
                count_of(record.planned, "request"),
                record.url_for_the_log()
            ),
            ("fuzzer", record.id),
        )
        .await;
    let (cancel, cancelled) = watch::channel(false);
    let sets_length = state.ui_settings.snapshot().await.auto_content_length;
    let sign_in = sign_in_of(&state, &session, &template, target.as_ref()).await;
    let run = Arc::new(AttackRun {
        state,
        session: Arc::clone(&session),
        id: record.id,
        template,
        payloads: plan.payloads,
        source_transaction_id,
        http_version,
        target,
        url_encode: options.url_encode,
        sets_length,
        delay: options.delay,
        next_start: AsyncMutex::new(Instant::now()),
        stop_matcher,
        stop: cancel.clone(),
        unsaved: Notify::new(),
        by_agent: options.by_agent,
        unspaced: options.unspaced,
        sign_in,
    });
    let spawned = {
        // Hold the slot mutex across spawn + store so a fast-finishing worker
        // cannot call clear_running() before RunningSlot::Active is recorded.
        let mut slot = session.fuzzer.running.lock().unwrap();
        if matches!(&*slot, Some(RunningSlot::Starting(id)) if *id == record.id) {
            let ends = EndsAttack {
                run: Arc::clone(&run),
                armed: true,
            };
            let task =
                tokio::spawn(run.execute(plan.requests, options.concurrency, cancelled, ends));
            *slot = Some(RunningSlot::Active(RunningAttack {
                id: record.id,
                cancel,
                task,
            }));
            starting_guard.armed = false;
            true
        } else {
            starting_guard.armed = false;
            false
        }
    };
    if !spawned {
        session
            .fuzzer
            .update(record.id, |stored| {
                if stored.running {
                    end_record(stored, true);
                }
            })
            .await;
        end_record(&mut record, true);
    }
    session.schedule_state_persist();
    Ok(record)
}

struct AttackRun {
    state: Arc<AppState>,
    session: Arc<crate::session::SessionContext>,
    id: Uuid,
    template: EditableRequest,
    payloads: Vec<Vec<String>>,
    source_transaction_id: Option<Uuid>,
    http_version: Option<String>,
    target: Option<RequestTargetOverride>,
    url_encode: bool,
    sets_length: bool,
    delay: Option<FuzzerDelay>,
    /// When the next request may start, under `delay`.
    next_start: AsyncMutex<Instant>,
    stop_matcher: Option<StopMatcher>,
    /// The attack's own Stop, for a response that matches.
    stop: watch::Sender<bool>,
    /// A result came that no save was asked for yet.
    unsaved: Notify,
    by_agent: bool,
    unspaced: Vec<usize>,
    /// The saved sign-in that the template has, and the place it goes to.
    sign_in: Option<(Uuid, String)>,
}

/// The saved sign-in whose newest values the requests of an attack get: the one
/// that the template has the values of, or had when its draft was given them
/// under that name. What was typed over one is no sign-in's.
pub(crate) async fn sign_in_of(
    state: &AppState,
    session: &SessionContext,
    template: &EditableRequest,
    target: Option<&RequestTargetOverride>,
) -> Option<(Uuid, String)> {
    let place = sign_ins::place(template, target).ok()?;
    let carried = state.sign_ins.carried(&template.headers, &place);
    let name = match carried {
        Some(name) => name,
        None => {
            let named = session.workspace.snapshot().await.fuzzer.sign_in;
            let had = state.sign_ins.had(&template.headers, &place);
            had.filter(|name| named.as_ref() == Some(name))?
        }
    };
    Some((state.sign_ins.id(&name, &place)?, place))
}

/// Ends an attack's record with its worker, however the worker goes. One that
/// a stop cuts off never reaches the end of `execute`, and the stop's caller
/// may be gone by then, leaving a record that says it is sending for ever.
struct EndsAttack {
    run: Arc<AttackRun>,
    armed: bool,
}

impl Drop for EndsAttack {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // The records are behind an async lock, which a drop cannot wait for.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let run = Arc::clone(&self.run);
        runtime.spawn(async move {
            run.session
                .fuzzer
                .update(run.id, |record| {
                    if record.running {
                        end_record(record, true);
                    }
                })
                .await;
        });
    }
}

impl AttackRun {
    /// `ends` is an argument so that it is the future's from the start: a
    /// worker cut off before it first runs has run none of this.
    async fn execute(
        self: Arc<Self>,
        requests: Vec<(Option<usize>, usize)>,
        concurrency: usize,
        cancel: watch::Receiver<bool>,
        mut ends: EndsAttack,
    ) {
        let sending = futures_util::stream::iter(requests.into_iter().enumerate())
            .for_each_concurrent(concurrency, |(index, (position, payload))| {
                let run = Arc::clone(&self);
                let mut cancel = cancel.clone();
                async move {
                    if *cancel.borrow() {
                        return;
                    }
                    if let Some(delay) = run.delay {
                        // One request starts at a time, the delay after the
                        // one before it, however many may be in flight.
                        let mut next = run.next_start.lock().await;
                        tokio::select! {
                            _ = tokio::time::sleep_until(*next) => {}
                            _ = cancel.wait_for(|stop| *stop) => return,
                        }
                        *next = Instant::now() + delay.sample();
                    }
                    if let Some(result) = run.send(index, position, payload, &mut cancel).await {
                        let matched = result.matched;
                        run.session
                            .fuzzer
                            .update(run.id, |record| record.results.push(result))
                            .await;
                        run.unsaved.notify_one();
                        if matched {
                            // As Stop does: requests still in flight are dropped.
                            let _ = run.stop.send(true);
                        }
                    }
                }
            });
        let saving = async {
            loop {
                self.unsaved.notified().await;
                self.session.schedule_state_persist();
                tokio::time::sleep(RESULTS_SAVE_INTERVAL).await;
            }
        };
        tokio::select! {
            () = sending => {}
            () = saving => {}
        }
        let stopped = *cancel.borrow();
        let mut ended = None;
        self.session
            .fuzzer
            .update(self.id, |record| {
                if record.running {
                    end_record(record, stopped);
                }
                // The words the list of attacks has for the same record.
                let (level, title) = if record.stopped {
                    (EventLevel::Info, "Stopped")
                } else if record.status == FuzzerAttackStatus::Failed {
                    (EventLevel::Warn, "Failed")
                } else {
                    (EventLevel::Info, "Completed")
                };
                let message = format!("{} · {}", record.requests_sent(), record.url_for_the_log());
                ended = Some((level, title, message));
            })
            .await;
        ends.armed = false;
        self.session.fuzzer.clear_running(self.id);
        if let Some((level, title, message)) = ended {
            self.session
                .event_log
                .push_about(level, "fuzzer", title, message, ("fuzzer", self.id))
                .await;
        }
        self.session.schedule_state_persist();
    }

    /// Whether a payload changed where a request goes: in the name of a header
    /// it can make that a Host header.
    fn goes_elsewhere(&self, request: &EditableRequest) -> bool {
        // No position has this number, so each keeps its original.
        build_request(&self.template, "", Some(usize::MAX), false).map_or(true, |original| {
            proxy::destination(request) != proxy::destination(&original)
        })
    }

    /// One request: its result, or none when the attack stopped before it went.
    async fn send(
        &self,
        index: usize,
        position: Option<usize>,
        payload: usize,
        cancel: &mut watch::Receiver<bool>,
    ) -> Option<FuzzerAttackResult> {
        let payloads: Vec<&str> = self.payloads[payload].iter().map(String::as_str).collect();
        let mut result = FuzzerAttackResult {
            index,
            payload: payloads.join("\n"),
            transaction_id: None,
            status: None,
            duration_ms: None,
            response_bytes: 0,
            note: None,
            cut_off: None,
            position,
            matched: false,
        };
        let mut template = Cow::Borrowed(&self.template);
        if let Some((who, place)) = &self.sign_in {
            let now = sign_ins::renewed(&self.state, Some(*who), place, &template).await;
            template = Cow::Owned(now);
        }
        let request = match build_request_with(
            &template,
            &payloads,
            position,
            self.url_encode,
            self.sets_length,
        )
        .map_err(|error| error.to_string())
        .map(|mut request| {
            // The payload was the whole `Host`, and names no server.
            if let Some(target) = self.target.as_ref().filter(|_| request.host.is_empty()) {
                request.host = proxy::host_of_target(target, &request.scheme).unwrap_or_default();
            }
            request
        })
        .and_then(|request| sendable(&request, self.target.as_ref()).map(|()| request))
        .and_then(
            |request| match self.by_agent && self.goes_elsewhere(&request) {
                true => Err("the payload makes it go to another host".to_string()),
                false => Ok(request),
            },
        ) {
            Ok(request) => request,
            Err(error) => {
                result.note = Some(format!("Not sent: {error}"));
                return Some(result);
            }
        };
        if *cancel.borrow() {
            return None;
        }
        let sent = tokio::select! {
            sent = proxy::try_send_replay_request_for_session(
                Arc::clone(&self.state),
                Arc::clone(&self.session),
                request,
                self.target.clone(),
                self.source_transaction_id,
                self.http_version.clone(),
                proxy::SentFrom::Fuzzer {
                    by_agent: self.by_agent,
                },
                &self.unspaced,
            ) => sent,
            _ = cancel.wait_for(|stop| *stop) => {
                result.note = Some(STOPPED_BEFORE_ANSWER_NOTE.to_string());
                return Some(result);
            }
        };
        let record = match &sent {
            Ok(record) => {
                result.cut_off = record.cut_off().map(str::to_string);
                Some(record)
            }
            Err(error) => {
                result.note = Some(error.to_string());
                error.record()
            }
        };
        if let Some(record) = record {
            result.transaction_id = Some(record.id);
            result.status = record.status;
            result.duration_ms = Some(record.duration_ms);
            result.response_bytes = record
                .response
                .as_ref()
                .map_or(0, |response| response.body_size);
            // The record of a request that got no answer holds Sniper's own
            // words, such as "Upstream request failed", as its response.
            result.matched = match (&self.stop_matcher, &record.response) {
                (Some(matcher), Some(response)) if sent.is_ok() => {
                    let (mut text, head) = response_text(response);
                    if self.by_agent {
                        let unseen = self.state.unseen_in(&self.session, &text).await;
                        text = unseen.blank(&text, head);
                    }
                    matcher.matches(&text)
                }
                _ => false,
            };
        }
        Some(result)
    }
}

/// On a request that was on its way when the attack stopped. The server may have
/// acted on it, so it is listed, but it is no error of the attack.
const STOPPED_BEFORE_ANSWER_NOTE: &str = "Stopped before the answer came.";

/// Ends a running record: results in sending order, the first few distinct
/// errors as its notes, and Failed if any request was not sent or failed. One
/// that Stop cut off is neither.
fn end_record(record: &mut FuzzerAttackRecord, stopped: bool) {
    record.results.sort_by_key(|result| result.index);
    record.running = false;
    record.stopped = stopped;
    record.completed_at = Utc::now();
    record.notes.clear();
    let notes = record.results.iter().filter_map(|it| it.note.as_ref());
    for note in notes.filter(|note| *note != STOPPED_BEFORE_ANSWER_NOTE) {
        if record.notes.len() >= MAX_FUZZER_NOTES {
            break;
        }
        if !record.notes.contains(note) {
            record.notes.push(note.clone());
        }
    }
    record.status = match record.notes.is_empty() {
        true => FuzzerAttackStatus::Completed,
        false => FuzzerAttackStatus::Failed,
    };
}

pub fn count_positions(request: &EditableRequest) -> usize {
    let mut count = count_markers(&request.method)
        + count_markers(&request.path)
        + count_markers(&request.body);
    if !has_literal_host_header(request) {
        count += count_markers(&request.host);
    }
    for header in &request.headers {
        count += count_markers(&header.name);
        count += count_markers(&header.value);
    }
    count
}

fn has_literal_host_header(request: &EditableRequest) -> bool {
    request
        .headers
        .iter()
        .any(|header| header.name.eq_ignore_ascii_case("host"))
}

fn validate_marker_count(marker_count: usize) -> Result<()> {
    if marker_count > MAX_FUZZER_MARKERS_PER_REQUEST {
        return Err(anyhow!(
            "Fuzzer request templates cannot contain more than {MAX_FUZZER_MARKERS_PER_REQUEST} positions"
        ));
    }
    Ok(())
}

fn validate_fuzzer_payloads(payloads: &[String]) -> Result<()> {
    if payloads.len() > MAX_FUZZER_PAYLOADS {
        return Err(anyhow!(
            "Fuzzer payload count cannot exceed {MAX_FUZZER_PAYLOADS}"
        ));
    }

    let mut total_bytes = 0usize;
    for (index, payload) in payloads.iter().enumerate() {
        let payload_bytes = payload.len();
        if payload_bytes > MAX_FUZZER_PAYLOAD_BYTES {
            return Err(anyhow!(
                "Fuzzer payload {index} cannot exceed {MAX_FUZZER_PAYLOAD_BYTES} bytes"
            ));
        }
        total_bytes = total_bytes.saturating_add(payload_bytes);
        if total_bytes > MAX_FUZZER_TOTAL_PAYLOAD_BYTES {
            return Err(anyhow!(
                "Fuzzer payloads cannot exceed {MAX_FUZZER_TOTAL_PAYLOAD_BYTES} total bytes"
            ));
        }
    }
    Ok(())
}

fn validate_fuzzer_expanded_request_budget(
    template: &EditableRequest,
    payloads: &[Vec<String>],
    attack_type: FuzzerAttackType,
    url_encode: bool,
) -> Result<()> {
    let budget = RequestExpansionBudget::new(template, url_encode);
    for (index, payloads) in payloads.iter().enumerate() {
        let request_bytes = match payloads.as_slice() {
            [payload] => budget.max_size(payload.len(), attack_type),
            payloads => budget.size_of_each(payloads),
        };
        if request_bytes > MAX_FUZZER_EXPANDED_REQUEST_BYTES {
            return Err(anyhow!(
                "Fuzzer payload {index} expands the request to an estimated {request_bytes} bytes, above the {MAX_FUZZER_EXPANDED_REQUEST_BYTES} byte limit"
            ));
        }
    }
    Ok(())
}

// Admission estimates keep the legacy pre-normalization field accounting and
// conservative 3x URL allowance. Host/Content-Length normalization can change
// that size; build_request checks the actual normalized fields before sending.
struct RequestExpansionBudget {
    unmarked: usize,
    originals: usize,
    positions: Vec<(usize, usize)>, // original UTF-8 bytes, payload multiplier
}

impl RequestExpansionBudget {
    fn new(template: &EditableRequest, url_encode: bool) -> Self {
        let mut budget = Self {
            // Scheme is literal: the renderer never fills its markers.
            unmarked: template.scheme.len(),
            originals: 0,
            positions: Vec::new(),
        };
        let mut field = |value: &str, multiplier| {
            let mut unmarked = value.len();
            for captures in MARKER_REGEX.captures_iter(value) {
                unmarked -= captures.get(0).unwrap().len();
                let original = captures.get(1).map_or(0, |found| found.len());
                budget.originals = budget.originals.saturating_add(original);
                budget.positions.push((original, multiplier));
            }
            budget.unmarked = budget.unmarked.saturating_add(unmarked);
        };
        // Keep the renderer's position order, excluding authority positions
        // when a literal Host header takes precedence.
        field(&template.method, 1);
        field(&template.path, if url_encode { 3 } else { 1 });
        let literal_host = has_literal_host_header(template);
        if !literal_host {
            field(&template.host, 1);
        }
        for header in &template.headers {
            field(&header.name, 1);
            field(&header.value, 1);
        }
        let encoded = match template {
            _ if !url_encode => 1,
            form if form.has_form_body() => 3,
            // `\u0001` for one byte.
            json if json.has_json_body() => 6,
            _ => 1,
        };
        // Base64 sends 4 bytes for every 3 a payload puts in the body.
        field(
            &template.body,
            match template.body_encoding {
                BodyEncoding::Base64 => (encoded * 4usize).div_ceil(3),
                BodyEncoding::Utf8 => encoded,
            },
        );
        if literal_host {
            budget.unmarked = budget.unmarked.saturating_add(template.host.len());
        }
        budget
    }

    fn size(&self, payload_len: usize, position: Option<usize>) -> usize {
        if let Some(position) = position {
            let (original, multiplier) = self.positions[position];
            self.unmarked
                .saturating_add(self.originals.saturating_sub(original))
                .saturating_add(payload_len.saturating_mul(multiplier))
        } else {
            self.positions
                .iter()
                .fold(self.unmarked, |bytes, (_, multiplier)| {
                    bytes.saturating_add(payload_len.saturating_mul(*multiplier))
                })
        }
    }

    /// With a payload of its own in each position.
    fn size_of_each(&self, payloads: &[String]) -> usize {
        let each = self.positions.iter().zip(payloads);
        each.fold(self.unmarked, |bytes, ((_, multiplier), payload)| {
            bytes.saturating_add(payload.len().saturating_mul(*multiplier))
        })
    }

    fn max_size(&self, payload_len: usize, attack_type: FuzzerAttackType) -> usize {
        match attack_type {
            FuzzerAttackType::BatteringRam => self.size(payload_len, None),
            // A replacement can shrink every original. Do not clamp this max
            // to the unchanged template or a valid shrink-to-fit attack fails.
            FuzzerAttackType::Sniper => (0..self.positions.len())
                .map(|position| self.size(payload_len, Some(position)))
                .max()
                .unwrap_or(self.unmarked),
        }
    }
}

fn rendered_request_size(request: &EditableRequest) -> usize {
    request.headers.iter().fold(
        request
            .scheme
            .len()
            .saturating_add(request.host.len())
            .saturating_add(request.method.len())
            .saturating_add(request.path.len())
            .saturating_add(request.body.len()),
        |bytes, header| {
            bytes
                .saturating_add(header.name.len())
                .saturating_add(header.value.len())
        },
    )
}

#[cfg(test)]
fn apply_payload_to_request(template: &EditableRequest, payload: &str) -> Result<EditableRequest> {
    build_request(template, payload, None, false)
}

/// One request of an attack: the payload goes into `position`, or into every
/// position for Battering ram (`None`), and the other positions keep their
/// originals. Positions count in request order: method, path, the authority
/// when no Host header names it, headers, body.
pub(crate) fn build_request(
    template: &EditableRequest,
    payload: &str,
    position: Option<usize>,
    url_encode: bool,
) -> Result<EditableRequest> {
    build_request_with(template, &[payload], position, url_encode, true)
}

/// `payloads` is one payload, or Pitchfork's, one for each position.
/// `sets_length`: whether Content-Length follows the body, as in the editors.
fn build_request_with(
    template: &EditableRequest,
    payloads: &[&str],
    position: Option<usize>,
    url_encode: bool,
    sets_length: bool,
) -> Result<EditableRequest> {
    let encoded = |encode: fn(&str) -> String, encodes: bool| -> Vec<Cow<'_, str>> {
        let payloads = payloads.iter().copied();
        let payloads = payloads.map(|payload| match encodes {
            true => encode(payload).into(),
            false => payload.into(),
        });
        payloads.collect()
    };
    let as_it_is = encoded(str::to_string, false);
    let in_url = encoded(encode_url_payload, url_encode);
    let in_body = encoded(encode_form_payload, url_encode && template.has_form_body());
    let body_place = match url_encode && !template.has_form_body() && template.has_json_body() {
        true => Place::Json,
        false => Place::AsItIs,
    };
    fn at<'a>(payloads: &'a [Cow<'_, str>], position: usize) -> &'a str {
        payloads.get(position).unwrap_or(&payloads[0])
    }
    let mut next = 0usize;
    let mut fill = |value: &str, payloads: &[Cow<'_, str>], place: Place| -> String {
        let (mut reader, mut read) = (PlaceReader::new(place), 0);
        MARKER_REGEX
            .replace_all(value, |captures: &regex::Captures<'_>| {
                let here = next;
                next += 1;
                let whole = captures.get(0).unwrap();
                let original = captures.get(1).map_or("", |original| original.as_str());
                reader.read(value[read..whole.start()].as_bytes());
                read = whole.end();
                let filled = match position.is_none_or(|position| position == here) {
                    true => reader.write(at(payloads, here), false).into_owned(),
                    false => original.to_string(),
                };
                // The original, also where a payload went: the quote of one
                // payload must not turn the next position inside out.
                reader.read(original.as_bytes());
                filled
            })
            .into_owned()
    };
    let mut request = template.clone();
    request.method = fill(&request.method, &as_it_is, Place::AsItIs);
    request.path = fill(&request.path, &in_url, Place::AsItIs);
    if !has_literal_host_header(&request) {
        request.host = fill(&request.host, &as_it_is, Place::AsItIs);
    }
    for header in &mut request.headers {
        header.name = fill(&header.name, &as_it_is, Place::AsItIs);
        header.value = fill(&header.value, &as_it_is, Place::AsItIs);
    }
    request.body = if has_base64_body_positions(template) {
        // The payload goes into the bytes, and the whole body back to Base64.
        let mut bytes = Vec::new();
        let mut reader = PlaceReader::new(body_place);
        for part in base64_body_parts(&template.body)? {
            match part {
                BodyPart::Bytes(piece) => {
                    reader.read(&piece);
                    bytes.extend(piece);
                }
                BodyPart::Position(original) => {
                    let here = next;
                    next += 1;
                    let payload = reader.write(at(&in_body, here), false);
                    reader.read(&original);
                    if position.is_none_or(|position| position == here) {
                        bytes.extend_from_slice(payload.as_bytes());
                    } else {
                        bytes.extend(original);
                    }
                }
            }
        }
        STANDARD.encode(bytes)
    } else {
        fill(&request.body, &in_body, body_place)
    };
    if let Some(host) = request
        .headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case("host"))
        .map(|header| header.value.trim().to_string())
    {
        // A `Host` that names no server is what the payload tests, and goes
        // where the template does.
        request.host = if crate::api::names_a_server(&host) {
            host
        } else {
            MARKER_REGEX.replace_all(&template.host, "$1").into_owned()
        };
    }
    // A length that is a position is the payload's.
    let length_is_position = template.headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case("content-length") && MARKER_REGEX.is_match(&header.value)
    });
    if sets_length && !length_is_position {
        request.normalize_content_length();
    }
    // Count the UTF-8 model fields, including encoded body text, not decoded
    // body or wire bytes. Match and Replace runs later in the proxy.
    let request_bytes = rendered_request_size(&request);
    if request_bytes > MAX_FUZZER_EXPANDED_REQUEST_BYTES {
        return Err(anyhow!(
            "Rendered Fuzzer request is {request_bytes} bytes, above the {MAX_FUZZER_EXPANDED_REQUEST_BYTES} byte field limit"
        ));
    }
    Ok(request)
}

fn normalize_payloads(payloads: Vec<String>) -> Vec<String> {
    payloads
        .into_iter()
        .map(|payload| payload.strip_suffix('\r').unwrap_or(&payload).to_string())
        .collect()
}

fn count_markers(value: &str) -> usize {
    MARKER_REGEX.find_iter(value).count()
}

/// What a payload cannot carry raw in a request target, or what would end its
/// value early, is percent-encoded, as Burp does by default. `%` stays, so a
/// list of payloads encoded already still works, and so do `/` and `.`.
fn encode_url_payload(payload: &str) -> String {
    percent_encode(payload, |byte| {
        byte.is_ascii_alphanumeric() || b"-._~!$'()*,/:@%".contains(&byte)
    })
}

/// In a form also a `%` that begins no escape is encoded: a password in a list
/// can have one. In the URL `%%32%65` can be what is tested.
fn encode_form_payload(payload: &str) -> String {
    let encoded = encode_url_payload(payload);
    let mut parts = encoded.split('%');
    let mut form = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let hex = part.as_bytes().get(..2);
        let is_escape = hex.is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit));
        form += if is_escape { "%" } else { "%25" };
        form += part;
    }
    form
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::AppConfig,
        model::{BodyEncoding, TransactionRecord},
        state::AppState,
    };
    use std::sync::Arc;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[test]
    fn counts_and_replaces_payload_markers() {
        let request = EditableRequest {
            scheme: "https".to_string(),
            host: "example.com".to_string(),
            method: "$payload$".to_string(),
            path: "/items/$payload$".to_string(),
            headers: vec![HeaderRecord {
                name: "x-test".to_string(),
                value: "$payload$".to_string(),
            }],
            body: "{\"id\":\"$payload$\"}".to_string(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };

        assert_eq!(count_positions(&request), 4);
        let applied = apply_payload_to_request(&request, "abc").unwrap();
        assert_eq!(applied.method, "abc");
        assert_eq!(applied.path, "/items/abc");
        assert_eq!(applied.headers[0].value, "abc");
        assert_eq!(applied.body, "{\"id\":\"abc\"}");

        let applied = apply_payload_to_request(&request, " admin ").unwrap();
        assert_eq!(applied.path, "/items/ admin ");
        assert_eq!(applied.headers[0].value, " admin ");
    }

    #[test]
    fn fuzzer_normalizes_content_length_after_body_payload_expansion() {
        let request = EditableRequest {
            scheme: "https".to_string(),
            host: "example.com".to_string(),
            method: "POST".to_string(),
            path: "/search".to_string(),
            headers: vec![HeaderRecord {
                name: "Content-Length".to_string(),
                value: "11".to_string(),
            }],
            body: "q=$payload$".to_string(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };

        let applied = apply_payload_to_request(&request, "abcd").unwrap();

        assert_eq!(applied.body, "q=abcd");
        assert_eq!(
            applied
                .headers
                .iter()
                .find(|header| header.name.eq_ignore_ascii_case("content-length"))
                .map(|header| header.value.as_str()),
            Some("6")
        );
        crate::api::validate_editable_request(&applied).unwrap();
    }

    #[test]
    fn replaces_payload_markers_without_expanding_dollar_syntax() {
        let request = EditableRequest {
            scheme: "https".to_string(),
            host: "$payload$.example.com".to_string(),
            method: "POST".to_string(),
            path: "/search/$payload$".to_string(),
            headers: vec![HeaderRecord {
                name: "x-payload".to_string(),
                value: "$payload$".to_string(),
            }],
            body: "{\"q\":\"$payload$\"}".to_string(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let payload = "$1-${jndi:ldap://x}-$ne";

        assert_eq!(count_positions(&request), 4);
        let applied = apply_payload_to_request(&request, payload).unwrap();

        assert_eq!(applied.host, format!("{payload}.example.com"));
        assert_eq!(applied.path, format!("/search/{payload}"));
        assert_eq!(applied.headers[0].value, payload);
        assert_eq!(applied.body, format!("{{\"q\":\"{payload}\"}}"));
    }

    fn query_template(path: &str) -> EditableRequest {
        EditableRequest {
            scheme: "https".to_string(),
            host: "example.com".to_string(),
            method: "GET".to_string(),
            path: path.to_string(),
            headers: vec![HeaderRecord {
                name: "Host".to_string(),
                value: "example.com".to_string(),
            }],
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        }
    }

    #[test]
    fn sniper_fills_one_position_and_keeps_every_other_original() {
        let template = query_template("/search?q=§test§&page=§1§");
        assert_eq!(count_positions(&template), 2);
        let first = build_request(&template, "x", Some(0), false).unwrap();
        assert_eq!(first.path, "/search?q=x&page=1");
        let second = build_request(&template, "x", Some(1), false).unwrap();
        assert_eq!(second.path, "/search?q=test&page=x");
        let every = build_request(&template, "x", None, false).unwrap();
        assert_eq!(every.path, "/search?q=x&page=x", "Battering ram");
    }

    #[test]
    fn a_payload_marker_is_a_position_with_no_original() {
        let template = query_template("/a/$payload$?q=§test§");
        assert_eq!(
            build_request(&template, "x", Some(1), false).unwrap().path,
            "/a/?q=x"
        );
        assert_eq!(
            build_request(&template, "x", None, false).unwrap().path,
            "/a/x?q=x"
        );
    }

    #[test]
    fn encoding_keeps_a_payload_one_value_where_it_goes() {
        let mut template = query_template("/p?q=§§&n=1");
        template.method = "POST".to_string();
        template.body = "{\"v\":\"§§\"}".to_string();
        let payload = "../a b&c=d%27\"<x>#";
        let built = build_request(&template, payload, None, true).unwrap();
        assert_eq!(built.path, "/p?q=../a%20b%26c%3Dd%27%22%3Cx%3E%23&n=1");
        assert_eq!(built.body, r#"{"v":"../a b&c=d%27\"<x>#"}"#);
        assert_eq!(
            build_request(&template, "a b", None, false).unwrap().path,
            "/p?q=a b&n=1"
        );
        assert_eq!(
            build_request(&template, "é", None, true).unwrap().path,
            "/p?q=%C3%A9&n=1"
        );
    }

    #[test]
    fn url_encoding_keeps_a_payload_one_value_in_a_form_too() {
        let mut template = query_template("/login");
        template.method = "POST".to_string();
        template.headers.push(HeaderRecord {
            name: "content-type".to_string(),
            value: "Application/X-WWW-Form-Urlencoded; charset=utf-8".to_string(),
        });
        template.body = "user=§admin§&password=§x§&go=1".to_string();
        let body = |template: &EditableRequest, payload: &str, url_encode: bool| {
            let sent = build_request(template, payload, Some(1), url_encode).unwrap();
            String::from_utf8(sent.body_bytes()).unwrap()
        };
        for (payload, sent) in [
            ("sun shine&1", "sun%20shine%261"),
            ("a+b=c é", "a%2Bb%3Dc%20%C3%A9"),
            // What is encoded already stays, and a `%` that is only one does not.
            ("%27%20or", "%27%20or"),
            ("100%", "100%25"),
            ("50%off%4", "50%25off%254"),
        ] {
            let expected = format!("user=admin&password={sent}&go=1");
            assert_eq!(body(&template, payload, true), expected);
            let mut bytes = template.clone();
            bytes.body_encoding = BodyEncoding::Base64;
            bytes.body = format!(
                "{}§{}§{}§{}§{}",
                STANDARD.encode("user="),
                STANDARD.encode("admin"),
                STANDARD.encode("&password="),
                STANDARD.encode("x"),
                STANDARD.encode("&go=1"),
            );
            assert_eq!(body(&bytes, payload, true), expected);
            assert_eq!(
                body(&template, payload, false),
                format!("user=admin&password={payload}&go=1")
            );
            let payload = payload.repeat(300);
            for template in [&template, &bytes] {
                let budget = RequestExpansionBudget::new(template, true);
                let sent = build_request(template, &payload, Some(1), true).unwrap();
                assert!(budget.size(payload.len(), Some(1)) >= rendered_request_size(&sent));
            }
        }
        // `curl -d` calls JSON a form.
        template.body = r#"{"user":"§admin§","password":"§x§"}"#.to_string();
        assert_eq!(
            body(&template, "a b&c", true),
            r#"{"user":"admin","password":"a b&c"}"#
        );
    }

    #[test]
    fn a_payload_in_a_json_string_stays_one_value() {
        let mut template = query_template("/login");
        template.method = "POST".to_string();
        let payload = "a\"b\\c\n\u{1}é/";
        let escaped = r#"a\"b\\c\n\u0001é/"#;
        let quote = r#"{"id":§1§,"it\"s":"§x§"}"#;
        for (body, position, sent) in [
            (quote, Some(1), format!(r#"{{"id":1,"it\"s":"{escaped}"}}"#)),
            // A number, or a whole value, is not in a string. What goes in there
            // does not change what the next position is in.
            (quote, Some(0), format!(r#"{{"id":{payload},"it\"s":"x"}}"#)),
            (
                quote,
                None,
                format!(r#"{{"id":{payload},"it\"s":"{escaped}"}}"#),
            ),
            (
                r#"[§"x"§,"$payload$"]"#,
                Some(1),
                format!(r#"["x","{escaped}"]"#),
            ),
            // `{{` begins a template, and this is no JSON.
            (r#"{{"§x§"}}"#, None, format!(r#"{{{{"{payload}"}}}}"#)),
            (r#"say "§x§""#, None, format!(r#"say "{payload}""#)),
        ] {
            template.body = body.to_string();
            let built = |encodes| build_request(&template, payload, position, encodes).unwrap();
            assert_eq!(built(true).body, sent, "{body}");
            let budget = RequestExpansionBudget::new(&template, true);
            assert!(budget.size(payload.len(), position) >= rendered_request_size(&built(true)));
            assert_eq!(built(false).body, sent.replace(escaped, payload), "{body}");
        }
        // One whose bytes are not all text.
        template.body = format!(
            "{}§{}§{}",
            STANDARD.encode(b"{\"n\":\"\xff"),
            STANDARD.encode("x"),
            STANDARD.encode("\"}"),
        );
        template.body_encoding = BodyEncoding::Base64;
        let built = build_request(&template, payload, None, true).unwrap();
        let expected = [b"{\"n\":\"\xff", escaped.as_bytes(), b"\"}"].concat();
        assert_eq!(built.body_bytes(), expected);
        let budget = RequestExpansionBudget::new(&template, true);
        assert!(budget.size(payload.len(), None) >= rendered_request_size(&built));
    }

    fn binary_template(body: String) -> EditableRequest {
        let mut template = query_template("/upload");
        template.method = "POST".to_string();
        template.body = body;
        template.body_encoding = BodyEncoding::Base64;
        template.headers.push(HeaderRecord {
            name: "Content-Length".to_string(),
            value: "1".to_string(),
        });
        template
    }

    #[test]
    fn a_binary_body_takes_the_payload_in_its_bytes_and_keeps_every_other_byte() {
        // Byte A7 is `§`: around and inside a position it stays a byte.
        let before: &[u8] = &[0x89, 0xA7, 0x00, 0x0D, 0x0A];
        let original: &[u8] = &[0xA7, 0xFF];
        let after: &[u8] = &[0xA7, 0x01];
        let template = binary_template(format!(
            "{}§{}§{}$payload$",
            STANDARD.encode(before),
            STANDARD.encode(original),
            STANDARD.encode(after),
        ));
        assert_eq!(count_positions(&template), 2);

        let first = build_request(&template, "é", Some(0), false).unwrap();
        assert_eq!(
            first.body_bytes(),
            [before, "é".as_bytes(), after].concat(),
            "a payload goes in as its UTF-8 bytes"
        );
        let second = build_request(&template, "x", Some(1), false).unwrap();
        assert_eq!(
            second.body_bytes(),
            [before, original, after, b"x"].concat()
        );
        let every = build_request(&template, "x", None, false).unwrap();
        assert_eq!(every.body_bytes(), [before, b"x", after, b"x"].concat());
        assert_eq!(
            every.headers.last().unwrap().value,
            (before.len() + 1 + after.len() + 1).to_string()
        );
    }

    #[test]
    fn a_binary_body_that_is_not_base64_around_its_positions_is_refused_before_sending() {
        let options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::Sniper,
            url_encode: true,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        for body in ["QUJD§not base64§", "QUJ§QQ==§", "QUJD§QQ==§x"] {
            let error = plan_attack(
                &binary_template(body.to_string()),
                vec!["x".into()],
                &options,
            )
            .err()
            .unwrap_or_else(|| panic!("{body} was accepted"))
            .to_string();
            assert!(error.contains("Base64"), "{body}: {error}");
        }
    }

    #[test]
    fn a_binary_body_position_counts_the_payload_as_base64() {
        let template = binary_template("§§".to_string());
        let budget = RequestExpansionBudget::new(&template, false);
        let payload = "x".repeat(300);
        let sent = build_request(&template, &payload, Some(0), false).unwrap();
        assert!(budget.size(payload.len(), Some(0)) >= rendered_request_size(&sent));
    }

    #[test]
    fn the_cli_reads_a_binary_body_with_every_position_at_its_original() {
        assert_eq!(
            base64_body_originals("QUJD§RA==§$payload$RQ==").unwrap(),
            b"ABCDE"
        );
        assert!(base64_body_originals("QUJD§RA=§").is_err());
    }

    #[test]
    fn sniper_plans_each_position_in_turn_with_every_payload() {
        assert_eq!(
            plan_requests(FuzzerAttackType::Sniper, 2, 3),
            vec![
                (Some(0), 0),
                (Some(0), 1),
                (Some(0), 2),
                (Some(1), 0),
                (Some(1), 1),
                (Some(1), 2)
            ]
        );
        assert_eq!(
            plan_requests(FuzzerAttackType::BatteringRam, 2, 3),
            vec![(None, 0), (None, 1), (None, 2)]
        );
    }

    #[test]
    fn normalize_payloads_preserves_empty_string_payloads() {
        let payloads = normalize_payloads(vec!["".to_string(), "admin\r".to_string()]);

        assert_eq!(payloads, vec!["".to_string(), "admin".to_string()]);
    }

    #[test]
    fn fuzzer_rejects_oversized_payload_sets() {
        let too_many = vec!["x".to_string(); MAX_FUZZER_PAYLOADS + 1];
        assert!(validate_fuzzer_payloads(&too_many)
            .unwrap_err()
            .to_string()
            .contains("payload count"));

        let too_large = vec!["x".repeat(MAX_FUZZER_PAYLOAD_BYTES + 1)];
        assert!(validate_fuzzer_payloads(&too_large)
            .unwrap_err()
            .to_string()
            .contains("cannot exceed"));

        let too_many_bytes = vec!["x".repeat(MAX_FUZZER_PAYLOAD_BYTES); 65];
        assert!(validate_fuzzer_payloads(&too_many_bytes)
            .unwrap_err()
            .to_string()
            .contains("total bytes"));
    }

    #[test]
    fn fuzzer_rejects_marker_and_expansion_amplification() {
        let mut request = EditableRequest {
            scheme: "https".to_string(),
            host: "example.com".to_string(),
            method: "GET".to_string(),
            path: "/".to_string(),
            headers: Vec::new(),
            body: "$payload$".repeat(MAX_FUZZER_MARKERS_PER_REQUEST + 1),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        assert!(validate_marker_count(count_positions(&request))
            .unwrap_err()
            .to_string()
            .contains("positions"));

        let marker_count = (MAX_FUZZER_EXPANDED_REQUEST_BYTES / MAX_FUZZER_PAYLOAD_BYTES) + 1;
        assert!(marker_count <= MAX_FUZZER_MARKERS_PER_REQUEST);
        request.body = "$payload$".repeat(marker_count);
        let payloads = vec![vec!["x".repeat(MAX_FUZZER_PAYLOAD_BYTES)]];
        assert!(validate_fuzzer_expanded_request_budget(
            &request,
            &payloads,
            FuzzerAttackType::BatteringRam,
            false
        )
        .unwrap_err()
        .to_string()
        .contains("expands the request"));
    }

    #[tokio::test]
    async fn from_attacks_does_not_preallocate_full_retention_for_empty_restore() {
        let store = FuzzerStore::from_attacks(500_000, 0, Vec::new());

        assert_eq!(store.attacks.read().await.capacity(), 0);
    }

    #[test]
    fn host_header_marker_takes_precedence_over_authority_marker() {
        let request = EditableRequest {
            scheme: "https".to_string(),
            host: "authority-$payload$.example.com".to_string(),
            method: "GET".to_string(),
            path: "/".to_string(),
            headers: vec![HeaderRecord {
                name: "Host".to_string(),
                value: "header-$payload$.example.com".to_string(),
            }],
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };

        assert_eq!(count_positions(&request), 1);
        let applied = apply_payload_to_request(&request, "demo").unwrap();

        assert_eq!(applied.headers[0].value, "header-demo.example.com");
        assert_eq!(applied.host, "header-demo.example.com");
    }

    #[test]
    fn fixed_host_header_rejects_authority_only_payload_marker() {
        let request = EditableRequest {
            scheme: "https".to_string(),
            host: "authority-$payload$.example.com".to_string(),
            method: "GET".to_string(),
            path: "/".to_string(),
            headers: vec![HeaderRecord {
                name: "Host".to_string(),
                value: "fixed.example.com".to_string(),
            }],
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };

        assert_eq!(count_positions(&request), 0);
        let options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::BatteringRam,
            url_encode: true,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        let error = plan_attack(&request, vec!["demo".to_string()], &options)
            .err()
            .expect("authority-only marker should be ignored by the fixed Host header");

        assert!(error.to_string().contains("Mark at least one position"));
    }

    #[test]
    fn host_header_override_excludes_authority_markers_from_expansion_budget() {
        let request = EditableRequest {
            scheme: "https".to_string(),
            host: "$payload$".repeat(MAX_FUZZER_MARKERS_PER_REQUEST),
            method: "GET".to_string(),
            path: "/".to_string(),
            headers: vec![HeaderRecord {
                name: "Host".to_string(),
                value: "header-$payload$.example.com".to_string(),
            }],
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };

        let payload = "d".repeat(MAX_FUZZER_PAYLOAD_BYTES);
        validate_fuzzer_expanded_request_budget(
            &request,
            &[vec![payload.clone()]],
            FuzzerAttackType::BatteringRam,
            false,
        )
        .unwrap();
        let applied = apply_payload_to_request(&request, &payload).unwrap();

        assert!(applied.host.starts_with("header-dddd"));
        assert!(applied.host.ends_with(".example.com"));
    }

    /// Starts an attack as the Fuzzer used to send one (every position at
    /// once, payloads as they are, one request at a time) and waits for it.
    async fn run_to_end(
        state: Arc<AppState>,
        session: Arc<crate::session::SessionContext>,
        template: EditableRequest,
        payloads: Vec<String>,
        http_version: Option<String>,
    ) -> FuzzerAttackRecord {
        let options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::BatteringRam,
            url_encode: false,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        let started = start_attack(
            state,
            Arc::clone(&session),
            template,
            payloads,
            None,
            http_version,
            None,
            options,
        )
        .await
        .unwrap();
        wait_for_end(&session, started.id).await
    }

    async fn wait_for_end(
        session: &crate::session::SessionContext,
        id: Uuid,
    ) -> FuzzerAttackRecord {
        for _ in 0..3_000 {
            let record = session.fuzzer.get(id).await.unwrap();
            if !record.running {
                return record;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the attack did not end");
    }

    /// A loopback upstream that answers every request with 200 after `delay`.
    async fn upstream(delay: Duration) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    let _ = stream.read(&mut buffer).await;
                    tokio::time::sleep(delay).await;
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                        )
                        .await;
                });
            }
        });
        addr
    }

    async fn scratch_state(
        name: &str,
    ) -> (
        Arc<AppState>,
        Arc<crate::session::SessionContext>,
        std::path::PathBuf,
    ) {
        let config = AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 4096,
            data_dir: std::env::temp_dir().join(format!("sniper-fuzzer-{name}-{}", Uuid::new_v4())),
        };
        let data_dir = config.data_dir.clone();
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        (state, session, data_dir)
    }

    fn local_template(addr: std::net::SocketAddr, path: &str) -> EditableRequest {
        EditableRequest {
            scheme: "http".to_string(),
            host: addr.to_string(),
            method: "GET".to_string(),
            path: path.to_string(),
            headers: Vec::new(),
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        }
    }

    #[tokio::test]
    async fn running_attack_checkpoint_keeps_partial_results_without_stopping_the_worker() {
        let store = FuzzerStore::new(4);
        let started_at = Utc::now();
        let id = Uuid::new_v4();
        let transaction_id = Uuid::new_v4();
        let record = FuzzerAttackRecord {
            shown_value: None,
            pitchfork: false,
            id,
            started_at,
            completed_at: started_at,
            status: FuzzerAttackStatus::Completed,
            template: local_template("127.0.0.1:1".parse().unwrap(), "/$payload$"),
            target: None,
            payload_count: 3,
            marker_count: 1,
            results: vec![
                FuzzerAttackResult {
                    index: 1,
                    payload: "invalid".to_string(),
                    transaction_id: None,
                    status: None,
                    duration_ms: None,
                    response_bytes: 0,
                    note: Some("Not sent: synthetic invalid request".to_string()),
                    cut_off: None,
                    position: None,
                    matched: false,
                },
                FuzzerAttackResult {
                    index: 0,
                    payload: "ok".to_string(),
                    transaction_id: Some(transaction_id),
                    status: Some(200),
                    duration_ms: Some(1),
                    response_bytes: 2,
                    note: None,
                    cut_off: None,
                    position: None,
                    matched: false,
                },
            ],
            notes: Vec::new(),
            attack_type: FuzzerAttackType::BatteringRam,
            url_encode: true,
            planned: 3,
            concurrency: 2,
            running: true,
            stopped: false,
            delay: None,
            stop_match: None,
        };
        store.insert(record).await;
        assert!(store.snapshot(Some(0)).await.is_empty());
        let checkpoint = store.snapshot(None).await;
        assert_eq!(
            checkpoint.len(),
            1,
            "completed partial work must not be omitted"
        );
        let saved = &checkpoint[0];
        assert_eq!(saved.id, id);
        assert!(!saved.running);
        assert!(saved.stopped);
        assert_eq!(saved.planned, 3);
        assert_eq!(saved.results.len(), 2);
        assert_eq!(saved.results[0].transaction_id, Some(transaction_id));
        assert_eq!(saved.results[1].index, 1);
        assert_eq!(saved.status, FuzzerAttackStatus::Failed);
        // Who reads it after a crash must not take its count for exact.
        assert_eq!(
            saved.notes,
            [
                "Sniper ended during this attack. Results of the last seconds may be missing; History has the requests.",
                "Not sent: synthetic invalid request",
            ]
        );

        let live = store.get(id).await.unwrap();
        assert!(live.running, "checkpointing must not cancel a live attack");
        assert!(!live.stopped);
        assert_eq!(live.results[0].index, 1, "only the checkpoint is sorted");
        assert!(live.notes.is_empty());

        let bytes = serde_json::to_vec(&checkpoint).unwrap();
        let restored = FuzzerStore::from_attacks(4, 0, serde_json::from_slice(&bytes).unwrap());
        assert!(!restored.is_running());
        let restored = restored.get(id).await.unwrap();
        assert!(!restored.running);
        assert!(restored.stopped);
        assert_eq!(restored.results[0].transaction_id, Some(transaction_id));
    }

    #[tokio::test]
    #[ignore = "synthetic checkpoint allocation and timing qualification"]
    async fn large_running_attack_checkpoint_qualification() {
        let count = 16_384;
        let mut record: FuzzerAttackRecord = serde_json::from_value(serde_json::json!({
            "id": Uuid::new_v4(),
            "started_at": Utc::now(),
            "completed_at": Utc::now(),
            "status": "completed",
            "template": local_template("127.0.0.1:1".parse().unwrap(), "/$payload$"),
            "running": true,
            "planned": count + 1
        }))
        .unwrap();
        record.results = (0..count)
            .rev()
            .map(|index| FuzzerAttackResult {
                index,
                payload: "x".repeat(1024),
                transaction_id: None,
                status: Some(200),
                duration_ms: Some(1),
                response_bytes: 2,
                note: None,
                cut_off: None,
                position: None,
                matched: false,
            })
            .collect();
        let store = FuzzerStore::new(1);
        store.insert(record).await;
        let start = std::time::Instant::now();
        let checkpoint = store.snapshot(None).await;
        let snapshot_ms = start.elapsed().as_millis();
        let start = std::time::Instant::now();
        let bytes = serde_json::to_vec(&checkpoint).unwrap();
        println!(
            "checkpoint results={count} payload_bytes={} serialized_bytes={} snapshot_ms={snapshot_ms} serialize_ms={}",
            count * 1024,
            bytes.len(),
            start.elapsed().as_millis()
        );
        assert_eq!(checkpoint[0].results.len(), count);
        assert_eq!(checkpoint[0].results[0].index, 0);
        assert!(checkpoint[0].stopped);
        assert!(store.get(checkpoint[0].id).await.unwrap().running);
    }

    #[tokio::test]
    async fn completed_fuzzer_results_are_checkpointed_before_the_next_request_finishes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (second_started, second_waiting) = tokio::sync::oneshot::channel();
        let upstream = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 1024];
            first.read(&mut buffer).await.unwrap();
            first
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                .await
                .unwrap();
            drop(first);
            let (mut second, _) = listener.accept().await.unwrap();
            second.read(&mut buffer).await.unwrap();
            second_started.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        let (state, session, data_dir) = scratch_state("checkpoint-restart").await;
        let config = state.config.clone();
        let started = start_attack(
            Arc::clone(&state),
            Arc::clone(&session),
            local_template(addr, "/$payload$"),
            vec!["completed".to_string(), "waiting".to_string()],
            None,
            None,
            None,
            FuzzerAttackOptions {
                attack_type: FuzzerAttackType::BatteringRam,
                url_encode: true,
                concurrency: 1,
                delay: None,
                stop_match: None,
                by_agent: false,
                unspaced: Vec::new(),
            },
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(30), second_waiting)
            .await
            .unwrap()
            .unwrap();
        let fuzzer_path = session.storage_dir().join("fuzzer.json");
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Ok(bytes) = std::fs::read(&fuzzer_path) {
                    let saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                    if saved["attacks"][0]["results"]
                        .as_array()
                        .is_some_and(|results| results.len() == 1)
                    {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the completed result should be saved while the next request is waiting");
        assert!(session.fuzzer.get(started.id).await.unwrap().running);

        // No graceful stop/final save: model a worker lost after its checkpoint.
        let RunningSlot::Active(running) = session.fuzzer.running.lock().unwrap().take().unwrap()
        else {
            panic!("expected an active fuzzer attack");
        };
        running.task.abort();
        let _ = running.task.await;
        upstream.abort();
        let _ = upstream.await;
        drop(session);
        drop(state);
        let reopened = AppState::new(config).unwrap();
        let restored_session = reopened.session().await;
        let restored = restored_session.fuzzer.get(started.id).await.unwrap();
        assert!(!restored.running);
        assert!(restored.stopped);
        assert_eq!(restored.planned, 2);
        assert_eq!(restored.results.len(), 1);
        assert_eq!(restored.results[0].payload, "completed");
        let transaction_id = restored.results[0].transaction_id.unwrap();
        assert!(restored_session.store.get(transaction_id).await.is_some());
        assert!(!restored_session.fuzzer.is_running());
        drop(restored_session);
        drop(reopened);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // The save after a result rewrites the results of every attack in the
    // session, megabytes on a large one, and one was made every 750 ms.
    #[tokio::test]
    async fn results_that_come_fast_do_not_each_ask_for_a_save() {
        let addr = upstream(Duration::ZERO).await;
        let (state, session, data_dir) = scratch_state("few-checkpoints").await;
        let started = start_attack(
            Arc::clone(&state),
            Arc::clone(&session),
            local_template(addr, "/$payload$"),
            (0..40).map(|index| index.to_string()).collect::<Vec<_>>(),
            None,
            None,
            None,
            FuzzerAttackOptions {
                attack_type: FuzzerAttackType::BatteringRam,
                url_encode: true,
                concurrency: 1,
                delay: Some(FuzzerDelay {
                    min_ms: 50,
                    max_ms: 50,
                }),
                stop_match: None,
                by_agent: false,
                unspaced: Vec::new(),
            },
        )
        .await
        .unwrap();
        let fuzzer_path = session.storage_dir().join("fuzzer.json");
        let mut saved = Vec::new();
        while session.fuzzer.is_running() {
            if let Ok(bytes) = std::fs::read(&fuzzer_path) {
                let state: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                if let Some(results) = state["attacks"][0]["results"].as_array() {
                    saved.push(results.len());
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        saved.dedup();
        // On a busy disk the one that is due can end after the attack.
        assert!(matches!(saved[..], [] | [(1..)]), "{saved:?}");
        while session.state_persist_pending() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&fuzzer_path).unwrap()).unwrap();
        assert_eq!(state["attacks"][0]["id"], started.id.to_string());
        assert_eq!(state["attacks"][0]["results"].as_array().unwrap().len(), 40);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    /// Pitchfork: request N has payload N of each list, each in its own place
    /// and encoded for it, and the shortest list ends the attack.
    #[tokio::test]
    async fn pitchfork_sends_a_payload_of_each_list_until_the_shortest_ends() {
        let addr = upstream(Duration::ZERO).await;
        let (state, session, data_dir) = scratch_state("pitchfork").await;
        let list = |words: &[&str]| {
            words
                .iter()
                .map(|word| word.to_string())
                .collect::<Vec<_>>()
        };
        let options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::BatteringRam,
            url_encode: true,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        let template = local_template(addr, "/login?user=§a§&password=$payload$&again=1");
        let lists = vec![list(&["ann", "ben", "zoe"]), list(&["p&w", ""])];
        let started = start_attack(
            Arc::clone(&state),
            Arc::clone(&session),
            template.clone(),
            FuzzerPayloads::PerPosition(lists),
            None,
            None,
            None,
            options.clone(),
        )
        .await
        .unwrap();
        assert_eq!((started.planned, started.payload_count), (2, 2));
        let record = wait_for_end(&session, started.id).await;
        let mut sent = Vec::new();
        for result in &record.results {
            let row = session.store.get(result.transaction_id.unwrap()).await;
            sent.push((result.payload.clone(), row.unwrap().path.clone()));
        }
        sent.sort();
        let row = |payload: &str, path: &str| (payload.to_string(), path.to_string());
        assert_eq!(
            sent,
            [
                row("ann\np&w", "/login?user=ann&password=p%26w&again=1"),
                row("ben\n", "/login?user=ben&password=&again=1"),
            ]
        );
        // An older Sniper reads the session: it knows the type, not the flag.
        let kept = serde_json::to_value(&record).unwrap();
        assert_eq!(
            (&kept["attack_type"], &kept["pitchfork"]),
            (
                &serde_json::json!("battering_ram"),
                &serde_json::json!(true)
            )
        );

        let refused = |lists: Vec<Vec<String>>| {
            let lists = FuzzerPayloads::PerPosition(lists);
            plan_attack(&template, lists, &options)
                .err()
                .unwrap()
                .to_string()
        };
        assert_eq!(
            refused(vec![list(&["ann"])]),
            "Pitchfork takes one list for each position: 2 positions, 1 list."
        );
        assert_eq!(
            refused(vec![list(&["ann"]), Vec::new()]),
            "Position 2 has no payloads"
        );
        let even = FuzzerPayloads::PerPosition(vec![list(&["ann"]), list(&["pw"])]);
        assert_eq!(
            plan_attack(&template, even, &options).unwrap().shortest,
            None
        );
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn a_draft_keeps_its_lists_in_one_text() {
        let lists = ["ann\nben\n", "", "pw"];
        let text = join_payload_lists(&lists);
        assert_eq!(payload_lists(&text).collect::<Vec<_>>(), lists);
        assert_eq!(payload_lists("ann\nben").collect::<Vec<_>>(), ["ann\nben"]);
        assert_eq!(join_payload_lists(&["ann\nben"]), "ann\nben");
    }

    // Who follows an attack has the results before this one already.
    #[tokio::test]
    async fn a_running_attack_gives_the_results_that_came_since() {
        let record = |running| {
            let mut record: FuzzerAttackRecord = serde_json::from_value(serde_json::json!({
                "id": Uuid::new_v4(),
                "started_at": Utc::now(),
                "completed_at": Utc::now(),
                "status": "completed",
                "template": local_template("127.0.0.1:1".parse().unwrap(), "/$payload$"),
                "planned": 9
            }))
            .unwrap();
            record.running = running;
            record.results = [2, 0, 1]
                .map(|index| {
                    serde_json::from_value(serde_json::json!({
                        "index": index, "transaction_id": null, "status": 200,
                        "duration_ms": 1, "note": null
                    }))
                    .unwrap()
                })
                .to_vec();
            record
        };
        let store = FuzzerStore::new(9);
        for (running, after, given) in [
            (true, 0, vec![2, 0, 1]),
            (true, 2, vec![1]),
            (true, 3, vec![]),
            (true, 50, vec![]),
            // They are in their final order now, which the follower's are not.
            (false, 2, vec![2, 0, 1]),
        ] {
            let record = record(running);
            let id = record.id;
            store.insert(record).await;
            let mut found = store.get(id).await.unwrap();
            found.keep_after(after);
            let indexes: Vec<_> = found.results.iter().map(|result| result.index).collect();
            assert_eq!(indexes, given, "running {running}, after {after}");
            assert_eq!(found.planned, 9);
            assert_eq!(store.get(id).await.unwrap().results.len(), 3);
        }
        assert!(store.get(Uuid::new_v4()).await.is_none());
    }

    #[tokio::test]
    async fn sniper_runs_in_the_background_and_ends_with_each_position_in_order() {
        let addr = upstream(Duration::ZERO).await;
        let (state, session, data_dir) = scratch_state("sniper").await;
        let options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::Sniper,
            url_encode: true,
            concurrency: 2,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        let started = start_attack(
            state,
            Arc::clone(&session),
            local_template(addr, "/search?q=§test§&page=§1§"),
            vec!["a b".to_string(), "x".to_string()],
            None,
            None,
            None,
            options,
        )
        .await
        .unwrap();
        assert!(started.running);
        assert_eq!(started.planned, 4);
        let checkpoint = session.fuzzer.snapshot(None).await;
        assert_eq!(checkpoint.len(), 1);
        assert!(!checkpoint[0].running);
        assert!(checkpoint[0].stopped);

        let attack = wait_for_end(&session, started.id).await;
        assert_eq!(attack.status, FuzzerAttackStatus::Completed);
        let order: Vec<_> = attack
            .results
            .iter()
            .map(|result| (result.index, result.position))
            .collect();
        assert_eq!(
            order,
            [(0, Some(0)), (1, Some(0)), (2, Some(1)), (3, Some(1))]
        );
        let records = session.store.snapshot(Some(10)).await;
        let paths: std::collections::BTreeSet<_> =
            records.iter().map(|record| record.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/search?q=a%20b&page=1",
                "/search?q=test&page=a%20b",
                "/search?q=test&page=x",
                "/search?q=x&page=1",
            ]
            .into_iter()
            .collect()
        );
        assert!(records.iter().all(|record| record
            .notes
            .iter()
            .any(|note| note == crate::model::FUZZER_NOTE)));
        assert!(
            session
                .event_log
                .snapshot(None)
                .await
                .iter()
                .all(|entry| entry.source != "replay"),
            "the attack logs itself, not each of its requests"
        );
        assert_eq!(session.fuzzer.snapshot(None).await.len(), 1);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn a_payload_that_breaks_the_request_is_a_result_and_the_rest_are_sent() {
        let addr = upstream(Duration::ZERO).await;
        let (state, session, data_dir) = scratch_state("unsendable").await;
        let options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::BatteringRam,
            url_encode: false,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        let started = start_attack(
            state,
            Arc::clone(&session),
            local_template(addr, "/$payload$"),
            vec![
                "ok".to_string(),
                "bad\nbreak".to_string(),
                "fine".to_string(),
            ],
            None,
            None,
            None,
            options,
        )
        .await
        .unwrap();

        let attack = wait_for_end(&session, started.id).await;
        assert_eq!(attack.status, FuzzerAttackStatus::Failed);
        let broken = &attack.results[1];
        assert_eq!(broken.transaction_id, None);
        assert!(broken.note.as_deref().unwrap().starts_with("Not sent:"));
        assert_eq!(
            [attack.results[0].status, attack.results[2].status],
            [Some(200), Some(200)]
        );
        assert_eq!(attack.notes.len(), 1);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn a_delete_that_is_refused_leaves_the_attack_running() {
        let addr = upstream(Duration::from_millis(50)).await;
        let (state, _active, data_dir) = scratch_state("delete-refused").await;
        let beside = state.sessions.create_session(None).unwrap().id;
        let session = state.session_context_for_id(beside).await.unwrap();
        let options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::BatteringRam,
            url_encode: false,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        let payloads: Vec<_> = (0..2000).map(|n| n.to_string()).collect();
        let template = local_template(addr, "/$payload$");
        let sending = state.clone();
        let started = start_attack(
            sending,
            Arc::clone(&session),
            template,
            payloads,
            None,
            None,
            None,
            options,
        )
        .await
        .unwrap();

        let work = crate::proxy::PROXY_WORK_REPLAY;
        let replay = crate::proxy::remember_active_proxy_session_owner(beside, work);
        let refused = state.delete_session(beside).await.unwrap_err().to_string();
        assert!(refused.contains("still running"), "{refused}");
        let attack = session.fuzzer.get(started.id).await.unwrap();
        assert!(attack.running, "{:?}", attack.status);

        // The attack alone does not keep the session.
        drop(replay);
        state.delete_session(beside).await.unwrap();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // The payload that breaks a server in the middle of its answer is the one
    // looked for, and its row had a 502 of Sniper's own.
    #[tokio::test]
    async fn an_answer_that_was_cut_off_keeps_its_status_and_size() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.read(&mut [0u8; 4096]).await;
                let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\nonly this";
                let _ = stream.write_all(answer).await;
            }
        });
        let (state, session, data_dir) = scratch_state("cut-off").await;
        let template = local_template(addr, "/$payload$");
        let payloads = vec!["a".to_string()];
        let attack = run_to_end(state, Arc::clone(&session), template, payloads, None).await;
        let result = &attack.results[0];
        assert_eq!((result.status, result.response_bytes), (Some(200), 9));
        assert_eq!(result.note, None);
        assert!(result.cut_off.as_deref().unwrap().contains("end of file"));
        assert_eq!(attack.status, FuzzerAttackStatus::Completed);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // The event log said "completed" of an attack that the list of
    // attacks called failed.
    #[tokio::test]
    async fn the_event_log_ends_an_attack_with_the_word_the_list_has() {
        let addr = upstream(Duration::ZERO).await;
        let refused = "127.0.0.1:1".parse().unwrap();
        let (state, session, data_dir) = scratch_state("event-word").await;
        for (addr, payloads, status, title, counts) in [
            (
                addr,
                ["a", "b"],
                "completed",
                "Completed",
                "2 of 2 requests sent",
            ),
            (
                addr,
                ["a", "b\nc"],
                "failed",
                "Failed",
                "1 of 2 requests sent, 1 failed",
            ),
            (
                refused,
                ["a", "b"],
                "failed",
                "Failed",
                "0 of 2 requests sent, 2 failed",
            ),
        ] {
            session.event_log.clear().await;
            let attack = run_to_end(
                Arc::clone(&state),
                Arc::clone(&session),
                local_template(addr, "/$payload$"),
                payloads.map(str::to_string).to_vec(),
                None,
            )
            .await;
            let listed = &session.fuzzer.list(None).await[0];
            assert_eq!(listed.id, attack.id);
            assert_eq!(serde_json::to_value(&listed.status).unwrap(), status);
            let failed = attack.results.iter().filter(|it| it.note.is_some()).count();
            let listed = serde_json::to_value(listed).unwrap();
            assert_eq!(listed["result_count"], 2);
            assert_eq!(listed["failed_count"], failed);
            // The event comes just after the record has ended.
            let mut ended = None;
            for _ in 0..3_000 {
                ended = session
                    .event_log
                    .snapshot(None)
                    .await
                    .into_iter()
                    .find(|event| event.source == "fuzzer" && event.title != "Started");
                if ended.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let ended = ended.expect("the attack's end is logged");
            assert_eq!(ended.title, title, "{}", ended.message);
            let place = format!("{addr}/$payload$");
            assert_eq!(ended.message, format!("{counts} · {place}"));
            let about = serde_json::json!({ "screen": "fuzzer", "id": attack.id });
            for event in session.event_log.snapshot(None).await {
                if event.source == "fuzzer" {
                    assert_eq!(serde_json::to_value(&event).unwrap()["about"], about);
                }
            }
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn a_stopped_attack_ends_at_once_and_a_session_runs_one_at_a_time() {
        let addr = upstream(Duration::from_millis(200)).await;
        let (state, session, data_dir) = scratch_state("stop").await;
        let options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::BatteringRam,
            url_encode: true,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        let payloads: Vec<String> = (0..20).map(|index| format!("p{index}")).collect();
        let template = local_template(addr, "/$payload$");
        let started = start_attack(
            Arc::clone(&state),
            Arc::clone(&session),
            template.clone(),
            payloads.clone(),
            None,
            None,
            None,
            options.clone(),
        )
        .await
        .unwrap();
        let second = start_attack(
            state,
            Arc::clone(&session),
            template,
            payloads,
            None,
            None,
            None,
            options,
        )
        .await;
        assert_eq!(second.unwrap_err(), FuzzerStartError::Busy);

        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(session.fuzzer.stop(Some(started.id)).await);
        let attack = session.fuzzer.get(started.id).await.unwrap();
        assert!(!attack.running);
        assert!(attack.stopped);
        assert!(attack.results.len() < 20);
        assert!(!session.fuzzer.is_running());
        assert!(
            !session.fuzzer.stop(Some(started.id)).await,
            "nothing left to stop"
        );
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // The server has these, and may have done what they ask: the results left
    // them out, so nobody could tell which payloads had run.
    #[tokio::test]
    async fn a_stopped_attack_lists_the_requests_that_waited_for_their_answers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (arrived, mut arrives) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let arrived = arrived.clone();
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    let read = stream.read(&mut buffer).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buffer[..read]);
                    let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let _ = arrived.send(path.clone());
                    if !["/p0", "/p1"].contains(&path.as_str()) {
                        std::future::pending::<()>().await;
                    }
                    let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
                    let _ = stream.write_all(answer).await;
                });
            }
        });
        let (state, session, data_dir) = scratch_state("stop-in-flight").await;
        let started = start_attack(
            state,
            Arc::clone(&session),
            local_template(addr, "/$payload$"),
            (0..20).map(|index| format!("p{index}")).collect::<Vec<_>>(),
            None,
            None,
            None,
            options_with(4, None, None),
        )
        .await
        .unwrap();
        let mut paths = Vec::new();
        while paths.len() < 6 {
            let next = tokio::time::timeout(Duration::from_secs(30), arrives.recv()).await;
            paths.push(next.unwrap().unwrap());
        }
        paths.sort();

        assert!(session.fuzzer.stop(Some(started.id)).await);

        let attack = session.fuzzer.get(started.id).await.unwrap();
        let listed: Vec<_> = attack
            .results
            .iter()
            .map(|result| format!("/{}", result.payload))
            .collect();
        assert_eq!(listed, paths);
        assert!(attack.results[2..]
            .iter()
            .all(|result| result.note.as_deref() == Some(STOPPED_BEFORE_ANSWER_NOTE)));
        assert_eq!(attack.requests_sent(), "2 of 20 requests sent, 4 failed");
        // Stop is no failure of the attack: `fuzzer run --stop-on-match` ends well.
        assert!(attack.stopped);
        assert_eq!(attack.status, FuzzerAttackStatus::Completed);
        assert!(attack.notes.is_empty());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A stop waits out its grace period for a worker that is writing its
    // record. A caller that goes away meanwhile takes the stop with it, and
    // the worker is cut off short of the end where it would close the record.
    #[tokio::test]
    async fn a_stop_whose_caller_goes_away_still_ends_the_attack() {
        let addr = upstream(Duration::from_millis(200)).await;
        let (state, session, data_dir) = scratch_state("stop-dropped").await;
        let options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::BatteringRam,
            url_encode: true,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        let payloads: Vec<String> = (0..20).map(|index| format!("p{index}")).collect();
        let template = local_template(addr, "/$payload$");
        let started = start_attack(
            Arc::clone(&state),
            Arc::clone(&session),
            template.clone(),
            payloads.clone(),
            None,
            None,
            None,
            options.clone(),
        )
        .await
        .unwrap();
        // The worker can neither record a result nor end its record while
        // this is held, so the stop finds it still at work.
        let reading = session.fuzzer.attacks.read().await;
        let stop = session.fuzzer.stop(Some(started.id));
        assert!(
            tokio::time::timeout(Duration::from_millis(50), stop)
                .await
                .is_err(),
            "the stop should still be waiting for the worker"
        );
        drop(reading);
        let attack = wait_for_end(&session, started.id).await;
        assert!(attack.stopped);
        assert!(!session.fuzzer.is_running());
        // The session takes its next attack.
        let next = start_attack(
            state,
            Arc::clone(&session),
            template,
            payloads,
            None,
            None,
            None,
            options,
        )
        .await
        .unwrap();
        assert!(session.fuzzer.stop(Some(next.id)).await);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    /// A loopback upstream that answers each request with its path, in the
    /// body and in an `X-Seen` header.
    async fn echo_upstream() -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    let read = stream.read(&mut buffer).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buffer[..read]);
                    let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                    // Mixed case, so a match in any case is put to the test.
                    let body = format!("Body {path}");
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nX-Seen: {path}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        addr
    }

    fn options_with(
        concurrency: usize,
        delay: Option<FuzzerDelay>,
        stop_match: Option<FuzzerStopMatch>,
    ) -> FuzzerAttackOptions {
        FuzzerAttackOptions {
            attack_type: FuzzerAttackType::BatteringRam,
            url_encode: false,
            concurrency,
            delay,
            stop_match,
            by_agent: false,
            unspaced: Vec::new(),
        }
    }

    /// A token of an account, as a browser gets a new one every few minutes.
    fn bearer(account: &str, at: u32) -> HeaderRecord {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        let claims = serde_json::json!({ "sub": account, "iat": at, "exp": at + 300 });
        let claims = URL_SAFE_NO_PAD.encode(claims.to_string());
        HeaderRecord {
            name: "Authorization".to_string(),
            value: format!("Bearer eyJhbGciOiJIUzI1NiJ9.{claims}.{claims}"),
        }
    }

    fn sent_by_a_browser(template: &EditableRequest, header: HeaderRecord) -> TransactionRecord {
        let mut asked = MessageRecord::from_headers_and_body(&Default::default(), &[], 0);
        asked.headers = vec![header];
        TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            template.scheme.clone(),
            template.host.clone(),
            "/api/me".to_string(),
            Some(200),
            1,
            asked,
            Some(MessageRecord::from_headers_and_body(
                &Default::default(),
                &[],
                0,
            )),
            Vec::new(),
            None,
            None,
        )
    }

    #[tokio::test]
    async fn an_attack_follows_the_sign_in_that_its_draft_has() {
        let old = bearer("17", 1_760_000_000);
        let saved = bearer("17", 1_760_000_300);
        let newer = bearer("17", 1_760_000_600);
        let typed = bearer("18", 1_760_000_300);
        let marked = HeaderRecord {
            value: format!("{}$payload$", saved.value),
            ..saved.clone()
        };
        let named = Some("user A");
        // What the draft has and the name beside it, and what goes out before
        // and after the browser has a newer token.
        for (draft, name, first, then) in [
            (&saved, named, &saved, &newer),
            // An agent sends its template, and writes the draft afterwards.
            (&saved, None, &saved, &newer),
            (&old, named, &saved, &newer),
            // What an older draft has, and what the person typed.
            (&old, None, &old, &old),
            (&typed, named, &typed, &typed),
            (&marked, named, &marked, &marked),
        ] {
            let (state, session, data_dir) = scratch_state("sign-in").await;
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut template = local_template(listener.local_addr().unwrap(), "/$payload$");
            for header in [&old, &saved] {
                let row = sent_by_a_browser(&template, header.clone());
                let id = row.id;
                session.store.insert(row).await;
                let row = session.store.get(id).await.unwrap();
                let sign_ins = &state.sign_ins;
                sign_ins.save(session.id(), "user A", &row).await.unwrap();
            }
            let refreshed = sent_by_a_browser(&template, newer.clone());
            let browser = Arc::clone(&session);
            tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let mut buffer = [0u8; 4096];
                    let _ = stream.read(&mut buffer).await;
                    if browser.store.get(refreshed.id).await.is_none() {
                        browser.store.insert(refreshed.clone()).await;
                    }
                    let _ = stream
                        .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                        .await;
                }
            });
            let mut workspace = session.workspace.snapshot().await;
            workspace.fuzzer.sign_in = name.map(String::from);
            session.workspace.replace_snapshot(workspace).await;
            template.headers = vec![draft.clone()];
            let payloads = vec!["1".to_string(), "2".to_string(), "3".to_string()];
            let attack = run_to_end(state, Arc::clone(&session), template, payloads, None).await;
            let mut sent = Vec::new();
            for result in &attack.results {
                let row = session.store.get(result.transaction_id.unwrap()).await;
                let headers = row.unwrap().request.headers;
                let is_it = |it: &HeaderRecord| it.name.eq_ignore_ascii_case("authorization");
                sent.push(headers.into_iter().find(is_it).unwrap().value);
            }
            let as_sent = |it: &HeaderRecord, payload| it.value.replace("$payload$", payload);
            let expected = [as_sent(first, "1"), as_sent(then, "2"), as_sent(then, "3")];
            assert_eq!(sent, expected, "{name:?} {}", draft.value);
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    #[tokio::test]
    async fn a_delay_spaces_out_the_requests_even_with_several_allowed_at_once() {
        let addr = upstream(Duration::ZERO).await;
        let (state, session, data_dir) = scratch_state("delay").await;
        let delay = FuzzerDelay {
            min_ms: 150,
            max_ms: 150,
        };
        let begun = std::time::Instant::now();
        let started = start_attack(
            state,
            Arc::clone(&session),
            local_template(addr, "/$payload$"),
            (0..4).map(|index| format!("p{index}")).collect::<Vec<_>>(),
            None,
            None,
            None,
            options_with(4, Some(delay), None),
        )
        .await
        .unwrap();
        let attack = wait_for_end(&session, started.id).await;
        // The first goes at once; each of the other three waits its turn.
        assert!(
            begun.elapsed() >= Duration::from_millis(450),
            "{:?}",
            begun.elapsed()
        );
        assert_eq!(attack.results.len(), 4);
        assert!(!attack.stopped);
        assert_eq!(attack.delay, Some(delay), "kept for Reuse");
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn a_delay_range_waits_a_random_time_inside_it() {
        let range = FuzzerDelay {
            min_ms: 200,
            max_ms: 800,
        };
        let waits: Vec<Duration> = (0..200).map(|_| range.sample()).collect();
        let inside = Duration::from_millis(200)..=Duration::from_millis(800);
        assert!(waits.iter().all(|wait| inside.contains(wait)));
        assert!(
            waits.iter().any(|wait| *wait != waits[0]),
            "not one fixed wait"
        );
        let fixed = FuzzerDelay {
            min_ms: 500,
            max_ms: 500,
        };
        assert_eq!(fixed.sample(), Duration::from_millis(500));
    }

    #[test]
    fn a_page_in_another_charset_is_read_for_the_text_to_stop_at() {
        let mut headers = http::HeaderMap::new();
        headers.insert("content-type", "text/html; charset=euc-kr".parse().unwrap());
        let (page, _, _) = encoding_rs::EUC_KR.encode("<p>로그인 실패: 비밀번호</p>");
        let response = MessageRecord::from_headers_and_body(&headers, &page, 1024);
        let stops_at = |text: &str, regex: bool| {
            let text = text.to_string();
            let matcher = StopMatcher::new(&FuzzerStopMatch { text, regex }).unwrap();
            matcher.matches(&response_text(&response).0)
        };
        assert!(stops_at("로그인 실패", false));
        assert!(stops_at("실패: .+번호", true));
        assert!(!stops_at("로그인 성공", false));
    }

    #[tokio::test]
    async fn the_attack_stops_at_the_first_response_that_matches() {
        let addr = echo_upstream().await;
        let (state, session, data_dir) = scratch_state("stop-match").await;
        let payloads: Vec<String> = (0..20).map(|index| format!("p{index}")).collect();
        let run = |stop_match: FuzzerStopMatch| {
            let state = Arc::clone(&state);
            let session = Arc::clone(&session);
            let payloads = payloads.clone();
            async move {
                let started = start_attack(
                    state,
                    Arc::clone(&session),
                    local_template(addr, "/$payload$"),
                    payloads,
                    None,
                    None,
                    None,
                    options_with(1, None, Some(stop_match)),
                )
                .await
                .unwrap();
                wait_for_end(&session, started.id).await
            }
        };
        let matched = |attack: &FuzzerAttackRecord| -> Vec<usize> {
            attack
                .results
                .iter()
                .filter(|result| result.matched)
                .map(|result| result.index)
                .collect()
        };

        // Plain text, in any case, in the body.
        let attack = run(FuzzerStopMatch {
            text: "BODY /P3".into(),
            regex: false,
        })
        .await;
        assert!(attack.stopped);
        assert_eq!(attack.results.len(), 4, "nothing sent after the match");
        assert_eq!(matched(&attack), [3]);
        assert_eq!(
            attack.stop_match.as_ref().map(|stop| stop.text.as_str()),
            Some("BODY /P3"),
            "kept for Reuse"
        );

        // A regex, in a header.
        let attack = run(FuzzerStopMatch {
            text: r"seen: /p1[2-9]\b".into(),
            regex: true,
        })
        .await;
        assert!(attack.stopped);
        assert_eq!(matched(&attack), [12]);

        // Line by line, as a response reads: `^` and `$` hold a header line.
        let attack = run(FuzzerStopMatch {
            text: r"(?i)^x-seen: /p5$".into(),
            regex: true,
        })
        .await;
        assert_eq!(matched(&attack), [5]);

        // Nothing matches: every request is sent.
        let attack = run(FuzzerStopMatch {
            text: "never there".into(),
            regex: false,
        })
        .await;
        assert!(!attack.stopped);
        assert_eq!(attack.results.len(), 20);
        assert!(matched(&attack).is_empty());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn a_request_that_got_no_answer_does_not_stop_the_attack() {
        // Nothing listens there any more.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let (state, session, data_dir) = scratch_state("stop-no-answer").await;
        let started = start_attack(
            state,
            Arc::clone(&session),
            local_template(addr, "/$payload$"),
            vec!["a".into(), "b".into(), "c".into()],
            None,
            None,
            None,
            options_with(
                1,
                None,
                Some(FuzzerStopMatch {
                    text: "failed".into(),
                    regex: false,
                }),
            ),
        )
        .await
        .unwrap();
        let attack = wait_for_end(&session, started.id).await;
        assert!(!attack.stopped);
        assert_eq!(attack.results.len(), 3);
        assert!(attack
            .results
            .iter()
            .all(|result| !result.matched && result.note.is_some()));
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn a_delay_or_stop_pattern_that_cannot_work_is_refused_before_anything_is_sent() {
        let (state, session, data_dir) = scratch_state("controls").await;
        let template = local_template("127.0.0.1:1".parse().unwrap(), "/$payload$");
        let stop = |text: &str, regex: bool| {
            Some(FuzzerStopMatch {
                text: text.into(),
                regex,
            })
        };
        for (delay, stop_match) in [
            (
                Some(FuzzerDelay {
                    min_ms: 800,
                    max_ms: 200,
                }),
                None,
            ),
            (
                Some(FuzzerDelay {
                    min_ms: 0,
                    max_ms: MAX_FUZZER_DELAY_MS + 1,
                }),
                None,
            ),
            (None, stop("(", true)),
            (None, stop("", false)),
            (
                None,
                stop(&"x".repeat(MAX_FUZZER_STOP_MATCH_BYTES + 1), false),
            ),
        ] {
            let error = start_attack(
                Arc::clone(&state),
                Arc::clone(&session),
                template.clone(),
                vec!["a".to_string()],
                None,
                None,
                None,
                options_with(1, delay, stop_match.clone()),
            )
            .await
            .unwrap_err();
            let FuzzerStartError::Invalid(message) = &error else {
                panic!("{delay:?} {stop_match:?}: {error:?}");
            };
            // Shown beside Start, so one line.
            assert!(!message.contains('\n'), "{message:?}");
        }
        assert!(
            session.fuzzer.snapshot(None).await.is_empty(),
            "nothing started"
        );
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn forced_http2_failure_result_keeps_history_transaction_id() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let upstream_handle = tokio::spawn(async move {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let mut buffer = [0u8; 1024];
            let _ = stream.read(&mut buffer).await.unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                .await
                .unwrap();
        });

        let config = AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 4096,
            data_dir: std::env::temp_dir()
                .join(format!("sniper-fuzzer-http2-failure-{}", Uuid::new_v4())),
        };
        let data_dir = config.data_dir.clone();
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let request = EditableRequest {
            scheme: "http".to_string(),
            host: upstream_addr.to_string(),
            method: "GET".to_string(),
            path: "/$payload$".to_string(),
            headers: Vec::new(),
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };

        let attack = run_to_end(
            state,
            session.clone(),
            request,
            vec!["forced".to_string()],
            Some("HTTP/2".to_string()),
        )
        .await;
        assert!(matches!(attack.status, FuzzerAttackStatus::Failed));
        let result = attack.results.first().unwrap();
        let transaction_id = result
            .transaction_id
            .expect("failed replay result should keep transaction id");
        assert_eq!(result.status, Some(502));
        assert!(result
            .note
            .as_deref()
            .unwrap_or_default()
            .contains("HTTP/2"));

        let records = session.store.snapshot(Some(10)).await;
        assert!(records.iter().any(|record| record.id == transaction_id));

        upstream_handle.abort();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn upstream_connection_failure_marks_fuzzer_result_failed_with_transaction_record() {
        let config = AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 4096,
            data_dir: std::env::temp_dir()
                .join(format!("sniper-fuzzer-upstream-failure-{}", Uuid::new_v4())),
        };
        let data_dir = config.data_dir.clone();
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let request = EditableRequest {
            scheme: "http".to_string(),
            host: "127.0.0.1:1".to_string(),
            method: "GET".to_string(),
            path: "/$payload$".to_string(),
            headers: Vec::new(),
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };

        let attack = run_to_end(
            state,
            session.clone(),
            request,
            vec!["payload".to_string()],
            None,
        )
        .await;

        assert!(matches!(attack.status, FuzzerAttackStatus::Failed));
        let result = attack.results.first().unwrap();
        let transaction_id = result
            .transaction_id
            .expect("failed replay result should keep transaction id");
        assert_eq!(result.status, Some(502));
        assert!(result
            .note
            .as_deref()
            .unwrap_or_default()
            .contains("Upstream request failed"));

        let records = session.store.snapshot(Some(10)).await;
        assert!(records.iter().any(|record| record.id == transaction_id));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    /// The log and the list named the Host header, a server that got nothing.
    #[tokio::test]
    async fn a_run_says_where_it_went_not_what_its_host_header_says() {
        let addr = upstream(Duration::ZERO).await;
        let (state, session, data_dir) = scratch_state("destination").await;
        let mut template = local_template(addr, "/api/orders/$payload$");
        template.host = "shop.example.com".to_string();
        let options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::Sniper,
            url_encode: false,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        let target = RequestTargetOverride {
            scheme: "http".to_string(),
            host: addr.ip().to_string(),
            port: addr.port().to_string(),
        };
        let started = start_attack(
            state,
            Arc::clone(&session),
            template,
            vec!["1".to_string()],
            None,
            None,
            Some(target),
            options,
        )
        .await
        .unwrap();
        wait_for_end(&session, started.id).await;

        assert_eq!(session.fuzzer.list(None).await[0].host, addr.to_string());
        let place = format!("{addr}/api/orders/$payload$");
        let mut said = Vec::new();
        for _ in 0..3_000 {
            said = session.event_log.snapshot(None).await;
            said.retain(|entry| entry.source == "fuzzer");
            if said.len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(said.len(), 2);
        for entry in said {
            assert!(entry.message.ends_with(&place), "{}", entry.message);
        }
        // Kept for Reuse setup, over a restart too.
        let kept = serde_json::to_value(session.fuzzer.get(started.id).await.unwrap()).unwrap();
        assert_eq!(kept["target"]["port"], addr.port().to_string());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn fuzzer_attack_record_accepts_legacy_missing_collections() {
        let record: FuzzerAttackRecord = serde_json::from_value(serde_json::json!({
            "id": "00000000-0000-0000-0000-000000000001",
            "started_at": "2026-01-01T00:00:00Z",
            "completed_at": "2026-01-01T00:00:01Z",
            "status": "completed",
            "template": {
                "scheme": "https",
                "host": "example.com",
                "method": "GET",
                "path": "/",
                "headers": [],
                "body": "",
                "body_encoding": "utf8",
                "preview_truncated": false
            }
        }))
        .expect("legacy fuzzer attack record should deserialize");

        assert_eq!(record.payload_count, 0);
        assert_eq!(record.marker_count, 0);
        assert!(record.results.is_empty());
        assert!(record.notes.is_empty());
    }

    #[test]
    fn fuzzer_attack_result_accepts_legacy_missing_counts() {
        let result: FuzzerAttackResult = serde_json::from_value(serde_json::json!({
            "payload": "admin",
            "status": 200
        }))
        .expect("legacy fuzzer attack result should deserialize");

        assert_eq!(result.index, 0);
        assert_eq!(result.payload, "admin");
        assert_eq!(result.response_bytes, 0);
        assert_eq!(result.status, Some(200));
    }

    #[tokio::test]
    async fn fuzzer_store_remove_and_restore_recovers_evicted_attack() {
        fn attack(id: &str) -> FuzzerAttackRecord {
            FuzzerAttackRecord {
                shown_value: None,
                pitchfork: false,
                attack_type: Default::default(),
                url_encode: false,
                planned: 0,
                concurrency: 1,
                running: false,
                stopped: false,
                id: Uuid::parse_str(id).unwrap(),
                started_at: Utc::now(),
                completed_at: Utc::now(),
                status: FuzzerAttackStatus::Completed,
                template: EditableRequest {
                    scheme: "https".to_string(),
                    host: "example.test".to_string(),
                    method: "GET".to_string(),
                    path: "/".to_string(),
                    headers: Vec::new(),
                    body: String::new(),
                    body_encoding: BodyEncoding::Utf8,
                    preview_truncated: false,
                },
                target: None,
                payload_count: 1,
                marker_count: 1,
                results: Vec::new(),
                notes: Vec::new(),
                delay: None,
                stop_match: None,
            }
        }

        let store = FuzzerStore::new(1);
        let old = attack("00000000-0000-0000-0000-000000000011");
        let new = attack("00000000-0000-0000-0000-000000000012");

        assert!(store.insert(old.clone()).await.is_empty());
        let evicted = store.insert(new.clone()).await;
        assert_eq!(
            evicted.iter().map(|attack| attack.id).collect::<Vec<_>>(),
            vec![old.id]
        );

        assert!(store.remove_and_restore(new.id, evicted).await);
        assert_eq!(
            store.get(old.id).await.map(|attack| attack.id),
            Some(old.id)
        );
        assert!(store.get(new.id).await.is_none());
    }

    fn sizing_fields(request: &EditableRequest) -> usize {
        [
            &request.scheme,
            &request.host,
            &request.method,
            &request.path,
            &request.body,
        ]
        .into_iter()
        .map(|field| field.len())
        .sum::<usize>()
            + request
                .headers
                .iter()
                .map(|header| header.name.len() + header.value.len())
                .sum::<usize>()
    }

    fn sizing_template(body: String) -> EditableRequest {
        EditableRequest {
            scheme: "http".into(),
            host: "example.com".into(),
            method: "POST".into(),
            path: "/".into(),
            headers: Vec::new(),
            body,
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        }
    }

    #[test]
    fn sizing_sniper_does_not_charge_every_empty_position_at_once() {
        let template = sizing_template("$payload$".repeat(65));
        let payload = "x".repeat(MAX_FUZZER_PAYLOAD_BYTES);
        let rendered = build_request(&template, &payload, Some(0), false).unwrap();
        assert_eq!(sizing_fields(&rendered), 65_556);
        let options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::Sniper,
            url_encode: false,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        let plan = plan_attack(&template, vec![payload.clone()], &options)
            .expect("each selected-position request fits the existing limit");
        assert_eq!(plan.requests.len(), 65);
        assert!(
            plan_attack(
                &template,
                vec![payload],
                &FuzzerAttackOptions {
                    attack_type: FuzzerAttackType::BatteringRam,
                    ..options
                }
            )
            .is_err(),
            "Battering ram still expands every position"
        );
    }

    #[test]
    fn sizing_sniper_estimate_keeps_distinct_utf8_originals() {
        let mut template = sizing_template(format!("§{}§", "body😀".repeat(128)));
        template.path = "/§a§/§éé§".into();
        template.headers.push(HeaderRecord {
            name: "X-Value".into(),
            value: "§original-header§".into(),
        });
        for encoded in [false, true] {
            let payload = "é😀";
            let actual_max = (0..count_positions(&template))
                .map(|position| {
                    sizing_fields(
                        &build_request(&template, payload, Some(position), encoded).unwrap(),
                    )
                })
                .max()
                .unwrap();
            // Distinct retained originals must be counted for each selected
            // position; the all-position estimate misses this rendered bound.
            let estimate = RequestExpansionBudget::new(&template, encoded)
                .max_size(payload.len(), FuzzerAttackType::Sniper);
            assert!(
                estimate >= actual_max,
                "estimated {estimate}, rendered {actual_max}, encoded={encoded}"
            );
        }
    }

    #[test]
    fn sizing_scheme_is_literal_and_never_a_position() {
        let mut template = sizing_template("$payload$".into());
        template.scheme = "http§literal§".into();
        let rendered = build_request(&template, "x", Some(0), false).unwrap();
        assert_eq!(rendered.scheme, template.scheme);
        assert_eq!(count_positions(&template), 1);
        assert!(
            RequestExpansionBudget::new(&template, false).max_size(1, FuzzerAttackType::Sniper)
                >= sizing_fields(&rendered)
        );
    }

    #[test]
    fn sizing_final_guard_accepts_exact_field_cap_and_rejects_one_more_byte() {
        let payload = "x".repeat(MAX_FUZZER_PAYLOAD_BYTES - 1);
        let mut template = sizing_template("$payload$".repeat(64));
        let overhead = sizing_fields(&sizing_template(String::new()));
        let padding = MAX_FUZZER_EXPANDED_REQUEST_BYTES - overhead - 64 * payload.len();
        template.body.push_str(&"p".repeat(padding));
        plan_attack(
            &template,
            vec![payload.clone()],
            &FuzzerAttackOptions {
                attack_type: FuzzerAttackType::BatteringRam,
                url_encode: false,
                concurrency: 1,
                delay: None,
                stop_match: None,
                by_agent: false,
                unspaced: Vec::new(),
            },
        )
        .unwrap();
        let rendered = build_request(&template, &payload, None, false).unwrap();
        assert_eq!(sizing_fields(&rendered), MAX_FUZZER_EXPANDED_REQUEST_BYTES);
        drop(rendered);
        template.body.push('p');
        assert!(
            build_request(&template, &payload, None, false).is_err(),
            "the final rendered request must not exceed the field-byte cap"
        );
    }

    #[test]
    fn sizing_normalization_controls_preserve_host_content_length_and_base64_text() {
        let mut host = sizing_template(String::new());
        host.headers.push(HeaderRecord {
            name: "$payload$".into(),
            value: "other.example.com".into(),
        });
        let rendered = build_request(&host, "Host", Some(0), false).unwrap();
        assert_eq!(rendered.host, "other.example.com");
        assert_eq!(sizing_fields(&rendered), 4 + 17 + 4 + 1 + 4 + 17);
        let mut length = sizing_template("é😀".into());
        length.headers.push(HeaderRecord {
            name: "$payload$".into(),
            value: "99999".into(),
        });
        let rendered = build_request(&length, "Content-Length", Some(0), false).unwrap();
        assert_eq!(rendered.headers[0].name, "Content-Length");
        assert_eq!(rendered.headers[0].value, "6");
        let mut encoded = sizing_template("YQ==$payload$".into());
        encoded.body_encoding = BodyEncoding::Base64;
        encoded.headers.push(HeaderRecord {
            name: "Content-Length".into(),
            value: "999".into(),
        });
        let rendered = build_request(&encoded, "", Some(0), false).unwrap();
        assert_eq!(rendered.body, "YQ==");
        assert_eq!(rendered.body_bytes(), b"a");
        assert_eq!(rendered.headers[0].value, "1");
        assert_eq!(
            sizing_fields(&rendered),
            20 + 4 + "Content-Length".len() + 1
        );
    }

    #[test]
    fn sizing_selected_positions_follow_renderer_order_and_allow_shrinking() {
        let mut template = sizing_template("§body©§".to_string());
        template.method = "§GET§".to_string();
        template.path = "/§pathé§".to_string();
        template.host = "§example.com§".to_string();
        template.headers.push(HeaderRecord {
            name: "§X-Test§".to_string(),
            value: "§value😀§".to_string(),
        });
        for encoded in [false, true] {
            let budget = RequestExpansionBudget::new(&template, encoded);
            for position in 0..6 {
                let rendered = build_request(&template, "x", Some(position), encoded).unwrap();
                // The encoded estimate deliberately charges 3 bytes for "x".
                let extra = if encoded && position == 1 { 2 } else { 0 };
                assert_eq!(
                    budget.size(1, Some(position)),
                    sizing_fields(&rendered) + extra,
                    "position {position}"
                );
            }
        }
        // Every replacement shrinks. A max initialized to the originals would
        // over-reject this exact-limit request despite its only position fitting.
        let mut template = sizing_template(format!(
            "{}§long-original§",
            "x".repeat(MAX_FUZZER_EXPANDED_REQUEST_BYTES - 21)
        ));
        let options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::Sniper,
            url_encode: false,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        plan_attack(&template, vec!["x".to_string()], &options).unwrap();
        let rendered = build_request(&template, "x", Some(0), false).unwrap();
        assert_eq!(sizing_fields(&rendered), MAX_FUZZER_EXPANDED_REQUEST_BYTES);
        drop(rendered);
        template.body.push('x');
        assert!(plan_attack(&template, vec!["x".to_string()], &options).is_err());
        assert!(build_request(&template, "x", Some(0), false).is_err());
    }

    #[test]
    fn sizing_preserved_originals_reject_overlimit_sniper_but_not_battering_ram() {
        let template = sizing_template(format!(
            "$payload$§{}§",
            "r".repeat(MAX_FUZZER_EXPANDED_REQUEST_BYTES)
        ));
        let mut options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::Sniper,
            url_encode: false,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        assert!(plan_attack(&template, vec!["x".to_string()], &options).is_err());
        options.attack_type = FuzzerAttackType::BatteringRam;
        plan_attack(&template, vec!["x".to_string()], &options).unwrap();
        assert_eq!(
            sizing_fields(&build_request(&template, "x", None, false).unwrap()),
            22
        );
    }

    #[test]
    fn sizing_dynamic_host_is_checked_after_legacy_admission_accounting() {
        let mut template = sizing_template(String::new());
        template.headers.push(HeaderRecord {
            name: "$payload$".to_string(),
            value: "other.example.com".to_string(),
        });
        let budget = RequestExpansionBudget::new(&template, false)
            .max_size(4, FuzzerAttackType::BatteringRam);
        template.body = "x".repeat(MAX_FUZZER_EXPANDED_REQUEST_BYTES - budget);
        plan_attack(
            &template,
            vec!["Host".to_string()],
            &FuzzerAttackOptions {
                attack_type: FuzzerAttackType::BatteringRam,
                url_encode: false,
                concurrency: 1,
                delay: None,
                stop_match: None,
                by_agent: false,
                unspaced: Vec::new(),
            },
        )
        .unwrap();
        let error = build_request(&template, "Host", None, false).unwrap_err();
        assert!(error.to_string().contains("byte field limit"));
    }

    #[tokio::test]
    async fn sizing_final_guard_returns_not_sent_without_connecting_then_allows_valid_control() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (state, session, data_dir) = scratch_state("sizing-final-guard").await;
        let mut template = local_template(addr, "/");
        template.method = "POST".to_string();
        template.headers.push(HeaderRecord {
            name: "$payload$".to_string(),
            value: "0".to_string(),
        });
        let payload = "Content-Length".to_string();
        let budget = RequestExpansionBudget::new(&template, false)
            .max_size(payload.len(), FuzzerAttackType::BatteringRam);
        template.body = "x".repeat(MAX_FUZZER_EXPANDED_REQUEST_BYTES - budget);
        let options = FuzzerAttackOptions {
            attack_type: FuzzerAttackType::BatteringRam,
            url_encode: false,
            concurrency: 1,
            delay: None,
            stop_match: None,
            by_agent: false,
            unspaced: Vec::new(),
        };
        plan_attack(&template, vec![payload.clone()], &options)
            .expect("legacy pre-normalization admission fits exactly");
        // Content-Length normalization adds six digits. The complete request is
        // otherwise runnable; only the final field-byte cap must stop this send.
        let mut normalized = template.clone();
        normalized.headers[0].name = payload.clone();
        normalized.normalize_content_length();
        assert_eq!(
            sizing_fields(&normalized),
            MAX_FUZZER_EXPANDED_REQUEST_BYTES + 6
        );
        sendable(&normalized, None).unwrap();
        drop(normalized);
        let (cancel, mut cancellation) = watch::channel(false);
        let mut run = AttackRun {
            state,
            session: Arc::clone(&session),
            id: Uuid::new_v4(),
            template,
            payloads: vec![vec![payload]],
            source_transaction_id: None,
            http_version: None,
            target: None,
            url_encode: false,
            sets_length: true,
            delay: None,
            next_start: AsyncMutex::new(Instant::now()),
            stop_matcher: None,
            stop: cancel,
            unsaved: Notify::new(),
            by_agent: false,
            unspaced: Vec::new(),
            sign_in: None,
        };
        let result = tokio::time::timeout(
            Duration::from_secs(30),
            run.send(0, None, 0, &mut cancellation),
        )
        .await
        .expect("the rendered-size guard must reject before waiting on the upstream")
        .unwrap();
        assert!(!*cancellation.borrow());
        assert_eq!(result.transaction_id, None);
        assert_eq!(result.status, None);
        assert_eq!(result.note.as_deref(), Some("Not sent: Rendered Fuzzer request is 4194310 bytes, above the 4194304 byte field limit"));
        assert_eq!(session.store.len().await, 0);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err(),
            "oversized request must never connect"
        );

        run.template.body = "small".to_string();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 1024];
            let n = stream.read(&mut buffer).await.unwrap();
            assert!(n > 0);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                .await
                .unwrap();
        });
        let result = tokio::time::timeout(
            Duration::from_secs(30),
            run.send(1, None, 0, &mut cancellation),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result.status, Some(200));
        assert!(result.transaction_id.is_some());
        assert_eq!(session.store.len().await, 1);
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A start that finds a finished worker's handle in the slot ends that
    // worker's record before it goes on. It had taken the slot by then and
    // did not yet guard it: a caller that went away at that await left the
    // session unable to start an attack again.
    #[tokio::test]
    async fn a_start_whose_caller_goes_away_gives_the_slot_back() {
        use futures_util::FutureExt as _;
        let (state, session, data_dir) = scratch_state("start-dropped").await;
        let (cancel, _cancelled) = watch::channel(false);
        let task = tokio::spawn(async {});
        while !task.is_finished() {
            tokio::task::yield_now().await;
        }
        *session.fuzzer.running.lock().unwrap() = Some(RunningSlot::Active(RunningAttack {
            id: Uuid::new_v4(),
            cancel,
            task,
        }));
        // The start waits for this to end the finished worker's record.
        let writing = session.fuzzer.attacks.write().await;
        let starting = start_attack(
            state,
            Arc::clone(&session),
            local_template("127.0.0.1:9".parse().unwrap(), "/$payload$"),
            vec!["a".to_string()],
            None,
            None,
            None,
            FuzzerAttackOptions {
                attack_type: FuzzerAttackType::BatteringRam,
                url_encode: true,
                concurrency: 1,
                delay: None,
                stop_match: None,
                by_agent: false,
                unspaced: Vec::new(),
            },
        );
        assert!(starting.now_or_never().is_none());
        drop(writing);
        assert!(!session.fuzzer.is_running());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn finished_aborted_task_in_running_slot_does_not_wedge_is_running() {
        let store = FuzzerStore::new(8);
        let (cancel_tx, _cancel_rx) = watch::channel(false);
        let task = tokio::spawn(async {});
        let deadline = Instant::now() + Duration::from_secs(30);
        while !task.is_finished() && Instant::now() < deadline {
            tokio::task::yield_now().await;
        }
        assert!(task.is_finished());
        *store.running.lock().unwrap() = Some(RunningSlot::Active(RunningAttack {
            id: Uuid::new_v4(),
            cancel: cancel_tx,
            task,
        }));
        assert!(
            !store.is_running(),
            "finished aborted handle must not permanently report running"
        );
    }
}
