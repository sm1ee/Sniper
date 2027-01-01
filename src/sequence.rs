use std::{
    borrow::Cow,
    collections::{HashMap, HashSet, VecDeque},
    error::Error as StdError,
    fmt,
    ops::Range,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, LazyLock, Weak,
    },
};

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::{
    access::Going,
    agent::hidden::Unseen,
    event_log::{count_of, EventLevel, EventLogEntry},
    fuzzer::response_text,
    match_replace::UsedIn,
    model::{percent_encode, BodyEncoding, EditableRequest, RequestTargetOverride},
    proxy,
    session::SessionContext,
    state::AppState,
};

const MAX_SEQUENCE_EXPANDED_REQUEST_BYTES: usize = 4 * 1024 * 1024;
const MAX_SEQUENCE_VARIABLE_VALUE_BYTES: usize = 1024 * 1024;
const MAX_SEQUENCE_VARIABLES_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const MAX_SEQUENCE_RESTORED_RUN_STEP_RESULTS: usize = 250;
const MAX_SEQUENCE_RESTORED_RUN_EXTRACTED_VALUES: usize = 50;
const MAX_SEQUENCE_RESTORED_RUN_FIELD_BYTES: usize = 64 * 1024;
const MAX_SEQUENCE_RESTORED_RUN_RECORD_BYTES: usize = 8 * 1024 * 1024;

static SEQUENCE_VARIABLE_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{([^{}]+)\}\}").expect("valid sequence variable regex"));

/// What a step's card takes for a name: `{{7*7}}` can be what is tested.
static SEQUENCE_VARIABLE_NAME_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][\w.-]*$").expect("valid variable name regex"));

#[derive(Debug)]
pub struct SequencePersistenceError {
    source: anyhow::Error,
}

impl SequencePersistenceError {
    pub(crate) fn new(source: anyhow::Error) -> Self {
        Self { source }
    }
}

impl fmt::Display for SequencePersistenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "failed to persist sequence run")
    }
}

impl StdError for SequencePersistenceError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(self.source.as_ref())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtractionSource {
    ResponseBody,
    ResponseHeader,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractionRule {
    pub variable_name: String,
    pub source: ExtractionSource,
    pub pattern: String,
    #[serde(default = "default_group")]
    pub group: usize,
}

/// The header a rule names, and the regex after its colon. Without one the
/// rule takes the whole value.
pub fn header_pattern(pattern: &str) -> (&str, Option<&str>) {
    match pattern.split_once(':') {
        Some((name, regex)) => (name, Some(regex.trim_start())),
        None => (pattern, None),
    }
}

fn default_group() -> usize {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SequenceStep {
    pub id: Uuid,
    pub label: String,
    pub request: EditableRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_transaction_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<RequestTargetOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_parse_error: Option<String>,
    #[serde(default)]
    pub extractions: Vec<ExtractionRule>,
}

impl SequenceStep {
    /// The headers that were typed without a space after the colon, by their
    /// place. Only the text of the step says it.
    pub fn unspaced(&self) -> Vec<usize> {
        let text = self.request_text.as_deref().unwrap_or_default();
        self.request.unspaced_in(text)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SequenceDefinition {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub steps: Vec<SequenceStep>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SequenceRunStatus {
    Completed,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StepResult {
    pub step_id: Uuid,
    pub label: String,
    pub transaction_id: Option<Uuid>,
    pub status: Option<u16>,
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub extracted: HashMap<String, String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SequenceRunRecord {
    pub id: Uuid,
    pub sequence_id: Uuid,
    pub sequence_name: String,
    pub started_at: DateTime<Utc>,
    pub completed_at: DateTime<Utc>,
    pub status: SequenceRunStatus,
    #[serde(default)]
    pub step_results: Vec<StepResult>,
    /// Steps the sequence had. A run ends at the first one that fails, so it
    /// can have fewer results; records from before this was kept lack it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned_steps: Option<usize>,
    /// The person stopped it. A status of its own would keep an older version
    /// from reading the session, so it is one that failed there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SequenceRunSummary {
    pub id: Uuid,
    pub sequence_id: Uuid,
    pub sequence_name: String,
    pub started_at: DateTime<Utc>,
    pub completed_at: DateTime<Utc>,
    pub status: SequenceRunStatus,
    /// Steps that ran, the one that failed included.
    pub step_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned_steps: Option<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// Which step failed, and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl SequenceRunRecord {
    pub fn summary(&self) -> SequenceRunSummary {
        SequenceRunSummary {
            id: self.id,
            sequence_id: self.sequence_id,
            sequence_name: self.sequence_name.clone(),
            started_at: self.started_at,
            completed_at: self.completed_at,
            status: self.status.clone(),
            step_count: self.step_results.len(),
            planned_steps: self.planned_steps,
            stopped: self.stopped,
            error: self.failure(),
        }
    }

    /// The step that ended a failed run, and its reason.
    pub fn failure(&self) -> Option<String> {
        let (index, step) = self
            .step_results
            .iter()
            .enumerate()
            .find(|(_, step)| step.error.is_some())?;
        let planned = self
            .planned_steps
            .map(|steps| format!(" of {steps}"))
            .unwrap_or_default();
        Some(format!(
            "step {}{planned}{}: {}",
            index + 1,
            in_quotes(&step.label),
            step.error.as_deref().unwrap_or_default()
        ))
    }
}

/// A step's label behind its number; a step can have none.
fn in_quotes(label: &str) -> String {
    match label.trim() {
        "" => String::new(),
        label => format!(" (\"{label}\")"),
    }
}

pub struct SequenceStore {
    max_entries: usize,
    definitions: RwLock<Vec<SequenceDefinition>>,
    runs: RwLock<VecDeque<SequenceRunRecord>>,
    /// What a save says of the runs at work, for the case that a crash makes
    /// it the last word on them. The lists have a run when it ends.
    cut_runs: RwLock<Vec<SequenceRunRecord>>,
    /// Goes up with each change of the two lists, for the windows.
    changes: AtomicU64,
}

impl SequenceStore {
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries,
            definitions: RwLock::new(Vec::new()),
            runs: RwLock::new(VecDeque::new()),
            cut_runs: RwLock::default(),
            changes: AtomicU64::default(),
        }
    }

    pub fn from_data(
        max_entries: usize,
        definitions: Vec<SequenceDefinition>,
        runs: Vec<SequenceRunRecord>,
    ) -> Self {
        let run_deque = sanitize_sequence_runs(runs, max_entries);
        Self {
            max_entries,
            definitions: RwLock::new(bound_sequence_definitions(definitions, max_entries)),
            runs: RwLock::new(run_deque),
            cut_runs: RwLock::default(),
            changes: AtomicU64::default(),
        }
    }

    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::Relaxed)
    }

    fn changed(&self) {
        self.changes.fetch_add(1, Ordering::Relaxed);
    }

    pub async fn list_definitions(&self) -> Vec<SequenceDefinition> {
        self.definitions.read().await.clone()
    }

    pub async fn get_definition(&self, id: Uuid) -> Option<SequenceDefinition> {
        self.definitions
            .read()
            .await
            .iter()
            .find(|d| d.id == id)
            .cloned()
    }

    pub async fn upsert_definition(&self, def: SequenceDefinition) {
        let mut defs = self.definitions.write().await;
        if let Some(existing) = defs.iter_mut().find(|d| d.id == def.id) {
            *existing = def;
        } else {
            defs.push(def);
            while defs.len() > self.max_entries {
                defs.remove(0);
            }
        }
        self.changed();
    }

    pub async fn replace_definitions(&self, definitions: Vec<SequenceDefinition>) {
        *self.definitions.write().await = bound_sequence_definitions(definitions, self.max_entries);
        self.changed();
    }

    pub async fn delete_definition(&self, id: Uuid) -> bool {
        let mut defs = self.definitions.write().await;
        let before = defs.len();
        defs.retain(|d| d.id != id);
        self.changed();
        defs.len() < before
    }

    async fn set_cut_run(&self, record: SequenceRunRecord) {
        let mut cut = self.cut_runs.write().await;
        cut.retain(|run| run.id != record.id);
        cut.push(record);
    }

    pub async fn insert_run(&self, record: SequenceRunRecord) -> Vec<SequenceRunRecord> {
        let mut runs = self.runs.write().await;
        self.cut_runs
            .write()
            .await
            .retain(|run| run.id != record.id);
        runs.push_front(record);
        self.changed();
        let mut evicted = Vec::new();
        while runs.len() > self.max_entries {
            if let Some(record) = runs.pop_back() {
                evicted.push(record);
            }
        }
        evicted
    }

    pub async fn remove_run_and_restore(&self, id: Uuid, restore: Vec<SequenceRunRecord>) -> bool {
        let mut runs = self.runs.write().await;
        let before = runs.len();
        runs.retain(|run| run.id != id);
        self.changed();
        let removed = runs.len() < before;
        if removed {
            for record in restore {
                if runs.len() >= self.max_entries {
                    break;
                }
                runs.push_back(record);
            }
        }
        removed
    }

    pub async fn list_runs(&self, limit: Option<usize>) -> Vec<SequenceRunSummary> {
        self.runs
            .read()
            .await
            .iter()
            .take(limit.unwrap_or(self.max_entries).min(self.max_entries))
            .map(SequenceRunRecord::summary)
            .collect()
    }

    pub async fn get_run(&self, id: Uuid) -> Option<SequenceRunRecord> {
        self.runs.read().await.iter().find(|r| r.id == id).cloned()
    }

    /// The newest run that sent this request behind another one, and the place of its
    /// step there.
    pub(crate) async fn newest_run_with(&self, record: Uuid) -> Option<(SequenceRunRecord, usize)> {
        let runs = self.runs.read().await;
        runs.iter().find_map(|run| {
            let mut steps = run.step_results.iter();
            let at = steps.position(|it| it.transaction_id == Some(record))?;
            (at > 0).then(|| (run.clone(), at))
        })
    }

    pub async fn snapshot_definitions(&self) -> Vec<SequenceDefinition> {
        self.definitions.read().await.clone()
    }

    pub async fn snapshot_runs(&self, limit: Option<usize>) -> Vec<SequenceRunRecord> {
        let runs = self.runs.read().await;
        let cut = self.cut_runs.read().await;
        cut.iter()
            .rev()
            .chain(runs.iter())
            .take(limit.unwrap_or(self.max_entries).min(self.max_entries))
            .cloned()
            .collect()
    }
}

fn bound_sequence_definitions(
    mut definitions: Vec<SequenceDefinition>,
    max_entries: usize,
) -> Vec<SequenceDefinition> {
    if definitions.len() > max_entries {
        let remove = definitions.len() - max_entries;
        definitions.drain(0..remove);
    }
    definitions
}

fn sanitize_sequence_runs(
    runs: Vec<SequenceRunRecord>,
    max_entries: usize,
) -> VecDeque<SequenceRunRecord> {
    let mut sanitized = VecDeque::with_capacity(runs.len().min(max_entries));
    for run in runs
        .into_iter()
        .filter_map(sanitize_sequence_run_record)
        .take(max_entries)
    {
        sanitized.push_back(run);
    }
    sanitized
}

fn sanitize_sequence_run_record(mut run: SequenceRunRecord) -> Option<SequenceRunRecord> {
    if run.sequence_name.len() > MAX_SEQUENCE_RESTORED_RUN_FIELD_BYTES {
        return None;
    }
    run.step_results = run
        .step_results
        .into_iter()
        .filter_map(sanitize_sequence_step_result)
        .take(MAX_SEQUENCE_RESTORED_RUN_STEP_RESULTS)
        .collect();
    while serde_json::to_vec(&run)
        .map(|bytes| bytes.len() > MAX_SEQUENCE_RESTORED_RUN_RECORD_BYTES)
        .unwrap_or(true)
    {
        run.step_results.pop()?;
    }
    Some(run)
}

fn sanitize_sequence_step_result(mut result: StepResult) -> Option<StepResult> {
    if result.label.len() > MAX_SEQUENCE_RESTORED_RUN_FIELD_BYTES {
        return None;
    }
    if let Some(error) = &result.error {
        if error.len() > MAX_SEQUENCE_RESTORED_RUN_FIELD_BYTES {
            return None;
        }
    }
    if let Some(status) = result.status {
        if !(100..=999).contains(&status) {
            return None;
        }
    }
    let mut total_extracted_bytes = 0usize;
    let mut extracted = HashMap::with_capacity(
        result
            .extracted
            .len()
            .min(MAX_SEQUENCE_RESTORED_RUN_EXTRACTED_VALUES),
    );
    for (name, value) in result.extracted {
        if extracted.len() >= MAX_SEQUENCE_RESTORED_RUN_EXTRACTED_VALUES {
            break;
        }
        if name.is_empty()
            || name.len() > MAX_SEQUENCE_RESTORED_RUN_FIELD_BYTES
            || value.len() > MAX_SEQUENCE_VARIABLE_VALUE_BYTES
        {
            continue;
        }
        total_extracted_bytes = total_extracted_bytes
            .saturating_add(name.len())
            .saturating_add(value.len());
        if total_extracted_bytes > MAX_SEQUENCE_VARIABLES_TOTAL_BYTES {
            break;
        }
        extracted.insert(name, value);
    }
    result.extracted = extracted;
    Some(result)
}

/// What a `{{variable}}`, or a position of the Fuzzer, stands in, which decides
/// how its value is written.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    /// The host, a header, or a body that is no form and no JSON.
    AsItIs,
    Target,
    Form,
    Json,
}

impl Place {
    fn of_body(request: &EditableRequest) -> Self {
        if request.body_encoding == BodyEncoding::Base64 {
            Self::AsItIs
        } else if request.has_form_body() {
            Self::Form
        } else if request.has_json_body() {
            Self::Json
        } else {
            Self::AsItIs
        }
    }
}

/// Reads what is written of a request so far, to know if the next value is one
/// of `name=value`, or the text of a JSON string. What stands for a whole link,
/// a query or a JSON value is neither, and keeps its form.
pub(crate) struct PlaceReader {
    place: Place,
    in_query: bool,
    in_value: bool,
    escaped: bool,
}

impl PlaceReader {
    pub(crate) fn new(place: Place) -> Self {
        Self {
            place,
            in_query: matches!(place, Place::Form),
            in_value: false,
            escaped: false,
        }
    }

    pub(crate) fn read(&mut self, text: &[u8]) {
        for byte in text {
            match (self.place, byte) {
                (Place::AsItIs, _) => return,
                (Place::Json, _) if self.escaped => self.escaped = false,
                (Place::Json, b'\\') => self.escaped = self.in_value,
                (Place::Json, b'"') => self.in_value = !self.in_value,
                (Place::Json, _) => {}
                (_, b'?') if !self.in_query => self.in_query = true,
                (_, b'=') => self.in_value = self.in_query,
                (_, b'&') => self.in_value = false,
                _ => {}
            }
        }
    }

    pub(crate) fn write<'a>(&self, value: &'a str, url_encoded: bool) -> Cow<'a, str> {
        match self.place {
            Place::Json if self.in_value => {
                let quoted = serde_json::Value::from(value).to_string();
                quoted[1..quoted.len() - 1].to_string().into()
            }
            Place::Target | Place::Form if self.in_value && !url_encoded => {
                percent_encode(value, |byte| {
                    byte.is_ascii_alphanumeric() || b"-._~".contains(&byte)
                })
                .into()
            }
            // What a request line cannot carry.
            Place::Target => {
                percent_encode(value, |byte| byte.is_ascii_graphic() && byte != b'#').into()
            }
            _ => value.into(),
        }
    }
}

/// `url_encoded` names the variables that were percent-encoded where they were
/// taken.
fn substitute_variables_bounded(
    text: &str,
    place: Place,
    variables: &HashMap<String, String>,
    url_encoded: &HashSet<String>,
    remaining: &mut usize,
) -> Result<String> {
    let mut output = String::with_capacity(text.len().min(*remaining));
    let mut reader = PlaceReader::new(place);
    let mut last_end = 0usize;
    for captures in SEQUENCE_VARIABLE_REGEX.captures_iter(text) {
        let whole = captures.get(0).expect("full regex match");
        let literal = &text[last_end..whole.start()];
        if literal.len() > *remaining {
            anyhow::bail!(
                "expanded request exceeds the {MAX_SEQUENCE_EXPANDED_REQUEST_BYTES} byte limit"
            );
        }
        *remaining -= literal.len();
        output.push_str(literal);
        reader.read(literal.as_bytes());

        let name = captures[1].trim();
        let replacement = match variables.get(name) {
            Some(value) => reader.write(value, url_encoded.contains(name)),
            None => whole.as_str().into(),
        };
        if replacement.len() > *remaining {
            anyhow::bail!(
                "expanded request exceeds the {MAX_SEQUENCE_EXPANDED_REQUEST_BYTES} byte limit"
            );
        }
        *remaining -= replacement.len();
        output.push_str(&replacement);
        reader.read(replacement.as_bytes());
        last_end = whole.end();
    }
    let tail = &text[last_end..];
    if tail.len() > *remaining {
        anyhow::bail!(
            "expanded request exceeds the {MAX_SEQUENCE_EXPANDED_REQUEST_BYTES} byte limit"
        );
    }
    *remaining -= tail.len();
    output.push_str(tail);
    Ok(output)
}

#[cfg(test)]
fn substitute_variables(text: &str, variables: &HashMap<String, String>) -> String {
    let mut remaining = MAX_SEQUENCE_EXPANDED_REQUEST_BYTES;
    let none = HashSet::new();
    substitute_variables_bounded(text, Place::AsItIs, variables, &none, &mut remaining)
        .expect("test substitution within budget")
}

fn apply_variables_to_request(
    request: &EditableRequest,
    variables: &HashMap<String, String>,
    url_encoded: &HashSet<String>,
    sets_length: bool,
) -> Result<EditableRequest> {
    let in_charset = request.text_in_charset();
    let request = in_charset.as_ref().map_or(request, |(text, _)| text);
    // Bound expansion while building strings so repeated large placeholders
    // cannot OOM before `validate_sequence_expanded_request_budget` runs.
    // Base64 bodies expand ~4/3 on the wire text before decoding, so scale the
    // text cap generously for base64 while still keeping a hard memory ceiling.
    let mut remaining = match request.body_encoding {
        crate::model::BodyEncoding::Base64 => MAX_SEQUENCE_EXPANDED_REQUEST_BYTES
            .saturating_mul(4)
            .saturating_div(3)
            .saturating_add(1024),
        crate::model::BodyEncoding::Utf8 => MAX_SEQUENCE_EXPANDED_REQUEST_BYTES,
    };
    let fixed = request
        .scheme
        .len()
        .saturating_add(request.method.len())
        .saturating_add(
            request
                .headers
                .iter()
                .map(|header| header.name.len())
                .sum::<usize>(),
        );
    if fixed > remaining {
        anyhow::bail!(
            "expanded request exceeds the {MAX_SEQUENCE_EXPANDED_REQUEST_BYTES} byte limit"
        );
    }
    remaining -= fixed;

    let mut fill = |text: &str, place: Place| {
        substitute_variables_bounded(text, place, variables, url_encoded, &mut remaining)
    };
    let host = fill(&request.host, Place::AsItIs)?;
    let path = fill(&request.path, Place::Target)?;
    let mut headers = Vec::with_capacity(request.headers.len());
    for h in &request.headers {
        headers.push(crate::model::HeaderRecord {
            name: h.name.clone(),
            value: fill(&h.value, Place::AsItIs)?,
        });
    }
    let body = fill(&request.body, Place::of_body(request))?;

    let mut applied = EditableRequest {
        scheme: request.scheme.clone(),
        host,
        method: request.method.clone(),
        path,
        headers,
        body,
        body_encoding: request.body_encoding.clone(),
        preview_truncated: request.preview_truncated,
    };
    if let Some(host) = applied
        .headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case("host"))
        .map(|header| header.value.trim())
        .filter(|host| crate::api::names_a_server(host))
    {
        applied.host = host.to_string();
    }
    if let Some((_, charset)) = in_charset {
        applied.put_in_charset(charset);
    }
    if sets_length {
        applied.normalize_content_length();
    }
    Ok(applied)
}

fn expanded_sequence_request_bytes(request: &EditableRequest) -> Result<usize> {
    let body_len = request
        .try_body_bytes()
        .map_err(|_| anyhow!("request body is not valid base64"))?
        .len();
    let mut bytes = request
        .scheme
        .len()
        .saturating_add(request.host.len())
        .saturating_add(request.method.len())
        .saturating_add(request.path.len())
        .saturating_add(body_len);
    for header in &request.headers {
        bytes = bytes
            .saturating_add(header.name.len())
            .saturating_add(header.value.len());
    }
    Ok(bytes)
}

fn validate_sequence_expanded_request_budget(label: &str, request: &EditableRequest) -> Result<()> {
    let request_bytes = expanded_sequence_request_bytes(request)?;
    if request_bytes > MAX_SEQUENCE_EXPANDED_REQUEST_BYTES {
        return Err(anyhow!(
            "Sequence step {label} expanded request to {request_bytes} bytes, above the {MAX_SEQUENCE_EXPANDED_REQUEST_BYTES} byte limit"
        ));
    }
    Ok(())
}

fn validate_sequence_variable_budget(
    current: &HashMap<String, String>,
    extracted: &HashMap<String, String>,
) -> Result<()> {
    for (name, value) in extracted {
        if value.len() > MAX_SEQUENCE_VARIABLE_VALUE_BYTES {
            return Err(anyhow!(
                "Extraction {name} produced {} bytes, above the {MAX_SEQUENCE_VARIABLE_VALUE_BYTES} byte limit",
                value.len()
            ));
        }
    }

    let mut combined = current.clone();
    combined.extend(extracted.clone());
    let total_bytes = combined.iter().fold(0usize, |total, (name, value)| {
        total.saturating_add(name.len()).saturating_add(value.len())
    });
    if total_bytes > MAX_SEQUENCE_VARIABLES_TOTAL_BYTES {
        return Err(anyhow!(
            "Sequence variables total {total_bytes} bytes, above the {MAX_SEQUENCE_VARIABLES_TOTAL_BYTES} byte limit"
        ));
    }
    Ok(())
}

/// Whether the text around a value shows that it is percent-encoded there: it
/// is a parameter of a link or a form, such as `/reset?token=a%2Bb`.
fn is_url_encoded(text: &str, value: Range<usize>) -> bool {
    let ends = |c: char| c.is_whitespace() || "\"'<>".contains(c);
    if text[value.clone()].contains(ends) {
        return false;
    }
    let before = &text[text[..value.start].rfind(ends).map_or(0, |at| at + 1)..value.start];
    match before.rfind(['?', '&', '#']) {
        Some(at) => before[at + 1..].contains('='),
        None => before.contains('=') && text[value.end..].starts_with('&'),
    }
}

/// Whether a cookie's value is one a server percent-encoded, as many do.
fn is_url_encoded_cookie(value: &str) -> bool {
    let mut parts = value.split('%');
    let plain = |part: &str| !part.contains(|c: char| c.is_whitespace() || "&#\"".contains(c));
    let is_plain = parts.next().is_some_and(plain);
    let mut escapes = parts.peekable();
    is_plain
        && escapes.peek().is_some()
        && escapes.all(|part| {
            plain(part)
                && part
                    .get(..2)
                    .is_some_and(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        })
}

/// The value again of a JSON string's text, such as `a\/b`. In a page only
/// what a quoted name stands before is one: `value="C:\temp"` is none.
fn unescaped_json(text: &str, value: Range<usize>) -> Option<String> {
    let taken = &text[value.clone()];
    if !taken.contains('\\') {
        return None;
    }
    let after_name = || {
        let string = text[..value.start].rfind('"')?;
        let name = text[..string].trim_end().strip_suffix(':')?;
        name.trim_end().ends_with('"').then_some(())
    };
    if !text.trim_start().starts_with(['{', '[']) {
        after_name()?;
    }
    serde_json::from_str(&format!("\"{taken}\"")).ok()
}

/// The value that a browser reads in an attribute or the text of a page, where
/// `&#43;` is a `+`. The code of a script has no such references.
fn unescaped_html(
    headers: &[crate::model::HeaderRecord],
    text: &str,
    value: Range<usize>,
) -> Option<String> {
    let kind = headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case("content-type"))?;
    let kind = kind.value.trim_start().to_ascii_lowercase();
    if !kind.starts_with("text/html") && !kind.starts_with("application/xhtml+xml") {
        return None;
    }
    let taken = &text[value.clone()];
    if !taken.contains('&') {
        return None;
    }
    let before = text[..value.start].to_ascii_lowercase();
    let is_code = before.rfind("<script") > before.rfind("</script");
    (!is_code).then(|| crate::recon_sources::entity_decode(taken))
}

/// The value each rule takes, by its name. `url_encoded` is told which of them
/// are percent-encoded. The agent, with what is `unseen` by it, takes no part of
/// a hidden value: a later request would show it as any other text.
fn extract_from_response<'a>(
    rules: &[ExtractionRule],
    response_body: &'a str,
    response_headers: &'a [crate::model::HeaderRecord],
    response_preview_truncated: bool,
    url_encoded: &mut HashSet<String>,
    unseen: Option<&Unseen>,
) -> Result<HashMap<String, String>> {
    let mut extracted = HashMap::new();
    for rule in rules {
        if matches!(rule.source, ExtractionSource::ResponseBody) && response_preview_truncated {
            return Err(anyhow!(
                "Extraction {} cannot read response body because the captured response preview is truncated",
                rule.variable_name
            ));
        }
        let taken = |pattern: &str, texts: &[&'a str], from: &str| {
            let regex = Regex::new(pattern).map_err(|error| {
                anyhow!(
                    "Extraction {} has invalid regex {pattern}: {error}",
                    rule.variable_name
                )
            })?;
            texts
                .iter()
                .find_map(|text| Some((*text, regex.captures(text)?.get(rule.group)?.range())))
                .ok_or_else(|| {
                    anyhow!(
                        "Extraction {} did not match response {from}",
                        rule.variable_name
                    )
                })
        };
        let mut is_cookie = false;
        let (text, range) = match rule.source {
            ExtractionSource::ResponseBody => taken(&rule.pattern, &[response_body], "body")?,
            ExtractionSource::ResponseHeader => {
                let (name, regex) = header_pattern(&rule.pattern);
                is_cookie = name.eq_ignore_ascii_case("set-cookie");
                let values: Vec<_> = response_headers
                    .iter()
                    .filter(|header| header.name.eq_ignore_ascii_case(name))
                    .map(|header| header.value.as_str())
                    .collect();
                match (values.first(), regex) {
                    (None, _) => {
                        return Err(anyhow!(
                            "Extraction {} could not find response header {name}",
                            rule.variable_name
                        ))
                    }
                    (Some(value), None) => (*value, 0..value.len()),
                    // Each cookie comes in a Set-Cookie header of its own.
                    (_, Some(regex)) => taken(regex, &values, &format!("header {name}"))?,
                }
            }
        };
        let head = match rule.source {
            ExtractionSource::ResponseBody => String::new(),
            ExtractionSource::ResponseHeader => format!("{}: ", header_pattern(&rule.pattern).0),
        };
        let is_cut = |unseen: &Unseen| {
            let (line, at) = (format!("{head}{text}"), head.len());
            let head = if at > 0 { line.len() } else { 0 };
            unseen.cuts(&line, head, at + range.start..at + range.end)
        };
        if unseen.is_some_and(is_cut) {
            return Err(anyhow!(
                "Extraction {} takes a part of a value that is hidden from the agent. Take the whole value.",
                rule.variable_name
            ));
        }
        let value = match rule.source {
            ExtractionSource::ResponseBody => unescaped_json(text, range.clone())
                .or_else(|| unescaped_html(response_headers, text, range.clone())),
            ExtractionSource::ResponseHeader => None,
        }
        .unwrap_or_else(|| text[range.clone()].to_string());

        if value.is_empty() {
            return Err(anyhow!(
                "Extraction {} produced an empty value",
                rule.variable_name
            ));
        }
        let name = rule.variable_name.trim().to_string();
        if is_url_encoded(text, range) || is_cookie && is_url_encoded_cookie(&value) {
            url_encoded.insert(name.clone());
        } else {
            url_encoded.remove(&name);
        }
        extracted.insert(name, value);
    }
    Ok(extracted)
}

/// What one rule takes out of a response, for the Fuzzer's column of values.
/// None where the rule finds nothing.
pub(crate) fn value_taken(
    rule: &ExtractionRule,
    response: &crate::model::MessageRecord,
    unseen: Option<&Unseen>,
) -> Option<String> {
    let taken = extract_from_response(
        std::slice::from_ref(rule),
        &response.text_or_bytes(),
        &response.headers,
        response.preview_truncated,
        &mut HashSet::new(),
        unseen,
    );
    taken.ok()?.into_values().next()
}

/// The names in `{{…}}` in every part of `request` that variables go into.
fn variables_used(request: &EditableRequest) -> Vec<String> {
    let in_charset = request.text_in_charset();
    let request = in_charset.as_ref().map_or(request, |(text, _)| text);
    let texts = [&request.host, &request.path, &request.body];
    let headers = request.headers.iter().map(|header| &header.value);
    texts
        .into_iter()
        .chain(headers)
        .flat_map(|text| SEQUENCE_VARIABLE_REGEX.captures_iter(text))
        .filter_map(|captures| Some(captures.get(1)?.as_str().trim().to_string()))
        .collect()
}

/// What a save says of steps that use a variable no earlier step sets, as the
/// step's card does. The sequence is saved all the same: a step may be meant to
/// send `{{name}}` as written.
pub fn unset_variable_warnings(definition: &SequenceDefinition) -> Vec<String> {
    let mut known = HashSet::new();
    let mut warnings = Vec::new();
    for (index, step) in definition.steps.iter().enumerate() {
        let mut told = HashSet::new();
        let unset: Vec<_> = variables_used(&step.request)
            .into_iter()
            .filter(|name| SEQUENCE_VARIABLE_NAME_REGEX.is_match(name))
            .filter(|name| !known.contains(name.as_str()) && told.insert(name.clone()))
            .map(|name| format!("{{{{{name}}}}}"))
            .collect();
        if !unset.is_empty() {
            warnings.push(format!(
                "Step {}{}: no earlier step sets {}.",
                index + 1,
                in_quotes(&step.label),
                unset.join(", ")
            ));
        }
        known.extend(step.extractions.iter().map(|it| it.variable_name.trim()));
    }
    warnings
}

/// A variable of this sequence that `request` uses and no step has set yet. A
/// name that no step takes stays as written: `{{7*7}}` can be what is tested.
fn unset_variable(
    request: &EditableRequest,
    definition: &SequenceDefinition,
    is_set: impl Fn(&str) -> bool,
) -> Option<String> {
    variables_used(request).into_iter().find(|name| {
        !is_set(name)
            && definition
                .steps
                .iter()
                .flat_map(|step| &step.extractions)
                .any(|rule| rule.variable_name.trim() == name)
    })
}

/// The variable that a step would lack in a run, whatever is answered.
pub(crate) fn unset_in(definition: &SequenceDefinition, at: usize) -> Option<String> {
    let before = definition.steps[..at].iter();
    let set: HashSet<_> = before
        .flat_map(|step| &step.extractions)
        .map(|rule| rule.variable_name.trim())
        .collect();
    unset_variable(&definition.steps[at].request, definition, |name| {
        set.contains(name)
    })
}

/// Who waits for a run. It sends no further step once they are gone, or once
/// they stopped it.
pub struct Caller {
    pub(crate) waits: Weak<()>,
    pub(crate) going: Going,
    /// Whose requests those of the run are, for the rules of Replace.
    pub(crate) used_in: UsedIn,
}

/// `agent` is the token of the run that asked. Each request stays where the
/// agent asked to send it then, and none follows once the run may not send.
pub async fn run_sequence(
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    definition: SequenceDefinition,
    agent: Option<&str>,
    caller: Option<Caller>,
) -> Result<SequenceRunRecord> {
    if definition.steps.is_empty() {
        return Err(anyhow!("Sequence has no steps"));
    }
    ensure_sequence_requests_are_runnable(&definition)?;

    let run_id = Uuid::new_v4();
    let started_at = Utc::now();
    let mut variables: HashMap<String, String> = HashMap::new();
    let mut url_encoded = HashSet::new();
    let mut step_results = Vec::with_capacity(definition.steps.len());
    let mut failed = false;
    let sets_length = state.ui_settings.snapshot().await.auto_content_length;

    let (started_event, started_evicted_events) = session
        .event_log
        .push_with_evicted(
            EventLevel::Info,
            "sequence",
            "Started",
            format!(
                "{} · {}",
                definition.name,
                count_of(definition.steps.len(), "step")
            ),
            Some(("sequence", definition.id).into()),
        )
        .await;

    let mut is_stopped = false;
    for step in &definition.steps {
        is_stopped = caller.as_ref().is_some_and(|it| it.going.is_stopped());
        let stopped = if is_stopped {
            Some("Not sent: the run was stopped.".to_string())
        } else if agent.is_some_and(|token| !state.agents.may_send(token)) {
            Some("The person stopped the agent.".to_string())
        } else if caller
            .as_ref()
            .is_some_and(|it| it.waits.strong_count() == 0)
        {
            Some("The run ended here: the program or window that started it went away.".to_string())
        } else {
            unset_variable(&step.request, &definition, |name| {
                variables.contains_key(name)
            })
            .map(|name| format!("Not sent: no earlier step sets {{{{{name}}}}}."))
        };
        if let Some(reason) = stopped {
            step_results.push(StepResult {
                step_id: step.id,
                label: step.label.clone(),
                transaction_id: None,
                status: None,
                duration_ms: None,
                extracted: HashMap::new(),
                error: Some(reason),
            });
            failed = true;
            break;
        }
        let mut cut_results = step_results.clone();
        cut_results.push(StepResult {
            step_id: step.id,
            label: step.label.clone(),
            transaction_id: None,
            status: None,
            duration_ms: None,
            extracted: HashMap::new(),
            error: Some("Sniper ended during this step. History has what was sent.".to_string()),
        });
        session
            .sequence
            .set_cut_run(SequenceRunRecord {
                id: run_id,
                sequence_id: definition.id,
                sequence_name: definition.name.clone(),
                started_at,
                completed_at: Utc::now(),
                status: SequenceRunStatus::Failed,
                step_results: cut_results,
                planned_steps: Some(definition.steps.len()),
                stopped: false,
            })
            .await;
        session.schedule_state_persist();
        let request = match apply_variables_to_request(
            &step.request,
            &variables,
            &url_encoded,
            sets_length,
        ) {
            Ok(request) => request,
            Err(error) => {
                let message = format!("Sequence step {} {error}", step.label);
                step_results.push(StepResult {
                    step_id: step.id,
                    label: step.label.clone(),
                    transaction_id: None,
                    status: None,
                    duration_ms: None,
                    extracted: HashMap::new(),
                    error: Some(message),
                });
                failed = true;
                break;
            }
        };
        // The person let the agent send to the hosts that the step names. A value
        // can make its target a URL, which names another.
        let elsewhere = agent.is_some() && request.named_hosts().ne(step.request.named_hosts());
        let checked = match elsewhere {
            true => Err("a value makes it go to another host".to_string()),
            false => crate::api::validate_runnable_editable_request(&request),
        };
        if let Err(error) = checked {
            let message = format!(
                "Sequence step {} produced an invalid request after variable substitution: {error}",
                step.label
            );
            step_results.push(StepResult {
                step_id: step.id,
                label: step.label.clone(),
                transaction_id: None,
                status: None,
                duration_ms: None,
                extracted: HashMap::new(),
                error: Some(message),
            });
            failed = true;
            break;
        }
        if let Some(target) = &step.target {
            if let Err(error) =
                crate::api::validate_request_target_override_for_request(&request, target)
            {
                let message = format!(
                    "Sequence step {} produced an invalid replay target after variable substitution: {error}",
                    step.label
                );
                step_results.push(StepResult {
                    step_id: step.id,
                    label: step.label.clone(),
                    transaction_id: None,
                    status: None,
                    duration_ms: None,
                    extracted: HashMap::new(),
                    error: Some(message),
                });
                failed = true;
                break;
            }
        }
        if let Err(error) = validate_sequence_expanded_request_budget(&step.label, &request) {
            step_results.push(StepResult {
                step_id: step.id,
                label: step.label.clone(),
                transaction_id: None,
                status: None,
                duration_ms: None,
                extracted: HashMap::new(),
                error: Some(error.to_string()),
            });
            failed = true;
            break;
        }

        match proxy::try_send_replay_request_for_session(
            state.clone(),
            session.clone(),
            request,
            step.target.clone(),
            step.source_transaction_id,
            step.http_version.clone(),
            proxy::SentFrom::Sequence {
                by_agent: agent.is_some(),
                used_in: (caller.as_ref()).map_or(UsedIn::Replay, |caller| caller.used_in),
            },
            &step.unspaced(),
        )
        .await
        // The next step must not send half a value.
        .and_then(|record| match record.cut_off().map(str::to_string) {
            Some(why) => Err(proxy::ReplaySendError::with_record(why, record)),
            None => Ok(record),
        }) {
            Ok(record) => {
                if let Some(caller) = &caller {
                    caller.going.has_sent_one();
                }
                let response_body = record
                    .response
                    .as_ref()
                    .map(|r| r.text_or_bytes().into_owned())
                    .unwrap_or_default();
                let response_headers = record
                    .response
                    .as_ref()
                    .map(|r| r.headers.clone())
                    .unwrap_or_default();
                let response_preview_truncated = record
                    .response
                    .as_ref()
                    .is_some_and(|r| r.preview_truncated);
                let unseen = match (agent, &record.response) {
                    (Some(_), Some(response)) if !step.extractions.is_empty() => {
                        let (text, _) = response_text(response);
                        Some(state.unseen_in(&session, &text).await)
                    }
                    _ => None,
                };
                match extract_from_response(
                    &step.extractions,
                    &response_body,
                    &response_headers,
                    response_preview_truncated,
                    &mut url_encoded,
                    unseen.as_ref(),
                ) {
                    Ok(extracted) => {
                        if let Err(error) =
                            validate_sequence_variable_budget(&variables, &extracted)
                        {
                            step_results.push(StepResult {
                                step_id: step.id,
                                label: step.label.clone(),
                                transaction_id: Some(record.id),
                                status: record.status,
                                duration_ms: Some(record.duration_ms),
                                extracted: HashMap::new(),
                                error: Some(error.to_string()),
                            });
                            failed = true;
                            break;
                        }
                        variables.extend(extracted.clone());

                        step_results.push(StepResult {
                            step_id: step.id,
                            label: step.label.clone(),
                            transaction_id: Some(record.id),
                            status: record.status,
                            duration_ms: Some(record.duration_ms),
                            extracted,
                            error: None,
                        });
                    }
                    Err(error) => {
                        step_results.push(StepResult {
                            step_id: step.id,
                            label: step.label.clone(),
                            transaction_id: Some(record.id),
                            status: record.status,
                            duration_ms: Some(record.duration_ms),
                            extracted: HashMap::new(),
                            error: Some(error.to_string()),
                        });
                        failed = true;
                        break;
                    }
                }
            }
            Err(error) => {
                let record = error.record();
                step_results.push(StepResult {
                    step_id: step.id,
                    label: step.label.clone(),
                    transaction_id: record.map(|record| record.id),
                    status: record.and_then(|record| record.status),
                    duration_ms: record.map(|record| record.duration_ms),
                    extracted: HashMap::new(),
                    error: Some(error.to_string()),
                });
                failed = true;
                break;
            }
        }
    }

    let completed_at = Utc::now();
    let status = if failed {
        SequenceRunStatus::Failed
    } else {
        SequenceRunStatus::Completed
    };

    let record = SequenceRunRecord {
        id: run_id,
        sequence_id: definition.id,
        sequence_name: definition.name.clone(),
        started_at,
        completed_at,
        status,
        step_results,
        planned_steps: Some(definition.steps.len()),
        stopped: is_stopped,
    };

    let (level, title, message) = if is_stopped {
        (
            EventLevel::Info,
            "Stopped",
            format!(
                "{} · before step {} of {}",
                definition.name,
                record.step_results.len(),
                definition.steps.len()
            ),
        )
    } else if failed {
        (
            EventLevel::Warn,
            "Failed",
            format!(
                "{} · stopped at step {} of {}",
                definition.name,
                record.step_results.len(),
                definition.steps.len()
            ),
        )
    } else {
        (
            EventLevel::Info,
            "Completed",
            format!(
                "{} · {}",
                definition.name,
                count_of(definition.steps.len(), "step")
            ),
        )
    };
    let _mutation_guard = session.mutation_guard().await;
    let (completed_event, evicted_events) = session
        .event_log
        .push_with_evicted(
            level,
            "sequence",
            title,
            message,
            Some(("sequence", definition.id).into()),
        )
        .await;
    let evicted_runs = session.sequence.insert_run(record.clone()).await;
    if let Err(error) = state.persist_session_state_mutation_locked(&session).await {
        rollback_failed_sequence_persist(
            &session,
            record.id,
            evicted_runs,
            completed_event.id,
            evicted_events,
            started_event.id,
            started_evicted_events,
        )
        .await;
        if let Err(rollback_error) = state.persist_session_state_mutation_locked(&session).await {
            tracing::warn!(
                ?rollback_error,
                session_id = %session.id(),
                "failed to persist rolled back sequence state after run persist failure"
            );
        }
        return Err(SequencePersistenceError::new(error).into());
    }

    Ok(record)
}

async fn rollback_failed_sequence_persist(
    session: &Arc<SessionContext>,
    run_id: Uuid,
    evicted_runs: Vec<SequenceRunRecord>,
    completed_event_id: Uuid,
    evicted_events: Vec<EventLogEntry>,
    started_event_id: Uuid,
    started_evicted_events: Vec<EventLogEntry>,
) {
    session
        .sequence
        .remove_run_and_restore(run_id, evicted_runs)
        .await;
    session
        .event_log
        .remove_and_restore(completed_event_id, evicted_events)
        .await;
    session
        .event_log
        .remove_and_restore(started_event_id, started_evicted_events)
        .await;
}

fn ensure_sequence_requests_are_runnable(definition: &SequenceDefinition) -> Result<()> {
    for step in &definition.steps {
        if let Some(error) = step
            .request_parse_error
            .as_deref()
            .map(str::trim)
            .filter(|error| !error.is_empty())
        {
            return Err(anyhow!(
                "Sequence step {} has an invalid request draft: {error}",
                step.label
            ));
        }
        if let Err(error) = crate::api::validate_editable_request_draft(&step.request) {
            return Err(anyhow!(
                "Sequence step {} has an unsafe request draft: {error}",
                step.label
            ));
        }
        if step.request.preview_truncated {
            return Err(anyhow!(
                "Sequence step {} has an unsafe request draft: request body preview is truncated and cannot be replayed safely",
                step.label
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::AppConfig,
        model::{BodyEncoding, HeaderRecord},
    };
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[test]
    fn sequence_definition_accepts_legacy_missing_steps() {
        let definition: SequenceDefinition = serde_json::from_value(serde_json::json!({
            "id": "00000000-0000-0000-0000-000000000101",
            "name": "Legacy sequence"
        }))
        .expect("legacy sequence definition should deserialize");

        assert!(definition.steps.is_empty());
    }

    #[tokio::test]
    async fn sequence_store_limits_definition_count() {
        let store = SequenceStore::new(2);
        for name in ["first", "second", "third"] {
            store
                .upsert_definition(SequenceDefinition {
                    id: Uuid::new_v4(),
                    name: name.to_string(),
                    steps: Vec::new(),
                })
                .await;
        }

        let definitions = store.list_definitions().await;

        assert_eq!(definitions.len(), 2);
        assert_eq!(definitions[0].name, "second");
        assert_eq!(definitions[1].name, "third");
    }

    #[test]
    fn sequence_step_preserves_raw_request_draft_fields() {
        let definition: SequenceDefinition = serde_json::from_value(serde_json::json!({
            "id": "00000000-0000-0000-0000-000000000111",
            "name": "Draft sequence",
            "steps": [{
                "id": "00000000-0000-0000-0000-000000000112",
                "label": "draft",
                "request": {
                    "scheme": "https",
                    "host": "example.test",
                    "method": "GET",
                    "path": "/",
                    "headers": [],
                    "body": "",
                    "body_encoding": "utf8",
                    "preview_truncated": false
                },
                "request_text": "GET http://example.test/raw HTTP/2\nHost: example.test\nX-Bad-Header",
                "request_parse_error": "Invalid header line: X-Bad-Header"
            }]
        }))
        .expect("sequence draft fields should deserialize");

        let step = &definition.steps[0];
        assert_eq!(
            step.request_text.as_deref(),
            Some("GET http://example.test/raw HTTP/2\nHost: example.test\nX-Bad-Header")
        );
        assert_eq!(
            step.request_parse_error.as_deref(),
            Some("Invalid header line: X-Bad-Header")
        );

        let serialized = serde_json::to_value(&definition).unwrap();
        assert_eq!(
            serialized["steps"][0]["request_text"],
            "GET http://example.test/raw HTTP/2\nHost: example.test\nX-Bad-Header"
        );
    }

    #[test]
    fn runnable_sequence_rejects_invalid_request_draft() {
        let definition: SequenceDefinition = serde_json::from_value(serde_json::json!({
            "id": "00000000-0000-0000-0000-000000000121",
            "name": "Draft sequence",
            "steps": [{
                "id": "00000000-0000-0000-0000-000000000122",
                "label": "draft",
                "request": {
                    "scheme": "https",
                    "host": "example.test",
                    "method": "GET",
                    "path": "/previous",
                    "headers": [],
                    "body": "",
                    "body_encoding": "utf8",
                    "preview_truncated": false
                },
                "request_text": "GET /new HTTP/1.1\nHost: example.test\nX-Bad-Header",
                "request_parse_error": "Invalid header line: X-Bad-Header"
            }]
        }))
        .expect("sequence should deserialize");

        let error = ensure_sequence_requests_are_runnable(&definition).unwrap_err();
        assert!(error.to_string().contains("invalid request draft"));
    }

    #[test]
    fn runnable_sequence_rejects_preview_truncated_request() {
        let definition = SequenceDefinition {
            id: Uuid::new_v4(),
            name: "Truncated sequence".to_string(),
            steps: vec![SequenceStep {
                id: Uuid::new_v4(),
                label: "partial".to_string(),
                request: EditableRequest {
                    scheme: "https".to_string(),
                    host: "example.test".to_string(),
                    method: "POST".to_string(),
                    path: "/".to_string(),
                    headers: Vec::new(),
                    body: "partial".to_string(),
                    body_encoding: BodyEncoding::Utf8,
                    preview_truncated: true,
                },
                request_text: None,
                request_parse_error: None,
                source_transaction_id: None,
                http_version: None,
                target: None,
                extractions: Vec::new(),
            }],
        };

        let error = ensure_sequence_requests_are_runnable(&definition).unwrap_err();

        assert!(error.to_string().contains("preview is truncated"));
    }

    #[test]
    fn sequence_expanded_request_budget_rejects_large_substitution() {
        let request = EditableRequest {
            scheme: "https".to_string(),
            host: "example.test".to_string(),
            method: "POST".to_string(),
            path: "/upload".to_string(),
            headers: Vec::new(),
            body: "{{blob}}{{blob}}".to_string(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let variables = HashMap::from([(
            "blob".to_string(),
            "x".repeat((MAX_SEQUENCE_EXPANDED_REQUEST_BYTES / 2) + 1),
        )]);

        let error = apply_variables_to_request(&request, &variables, &HashSet::new(), true)
            .and_then(|applied| validate_sequence_expanded_request_budget("send", &applied))
            .unwrap_err();

        assert!(error.to_string().contains("expanded request"));
        assert!(error.to_string().contains("byte limit"));
    }

    #[test]
    fn sequence_variable_substitution_enforces_budget_before_allocating_repeated_values() {
        let request = EditableRequest {
            scheme: "https".to_string(),
            host: "example.com".to_string(),
            method: "POST".to_string(),
            path: "/".to_string(),
            headers: vec![],
            body: "{{big}}".repeat(10),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let variables = HashMap::from([(
            "big".to_string(),
            "a".repeat(MAX_SEQUENCE_EXPANDED_REQUEST_BYTES / 2),
        )]);
        let error = apply_variables_to_request(&request, &variables, &HashSet::new(), true)
            .expect_err("bounded substitution must fail as soon as budget is exceeded");
        assert!(error.to_string().contains("expanded request"));
    }

    #[test]
    fn sequence_variable_budget_rejects_large_extraction_values() {
        let current = HashMap::new();
        let extracted = HashMap::from([(
            "blob".to_string(),
            "x".repeat(MAX_SEQUENCE_VARIABLE_VALUE_BYTES + 1),
        )]);

        let error = validate_sequence_variable_budget(&current, &extracted).unwrap_err();

        assert!(error.to_string().contains("Extraction blob produced"));
        assert!(error.to_string().contains("byte limit"));
    }

    #[test]
    fn sequence_variable_host_header_updates_request_authority() {
        let request = EditableRequest {
            scheme: "https".to_string(),
            host: "old.example".to_string(),
            method: "GET".to_string(),
            path: "/".to_string(),
            headers: vec![HeaderRecord {
                name: "Host".to_string(),
                value: "{{host}}".to_string(),
            }],
            body: String::new(),
            body_encoding: crate::model::BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let variables = HashMap::from([("host".to_string(), "new.example".to_string())]);

        let applied =
            apply_variables_to_request(&request, &variables, &HashSet::new(), true).unwrap();

        assert_eq!(applied.host, "new.example");
        assert_eq!(
            applied.headers.first().map(|header| header.value.as_str()),
            Some("new.example")
        );
    }

    #[test]
    fn sequence_variable_substitution_does_not_recursively_expand_values() {
        let variables = HashMap::from([
            ("token".to_string(), "{{secret}}".to_string()),
            ("secret".to_string(), "leaked".to_string()),
        ]);

        let substituted = substitute_variables("Bearer {{token}} / {{secret}}", &variables);

        assert_eq!(substituted, "Bearer {{secret}} / leaked");
    }

    /// The request a later step sends with the `{{v}}` that `pattern` took out
    /// of a response with these headers and this body.
    fn sent_with(
        pattern: &str,
        response_headers: &[HeaderRecord],
        response_body: &str,
        path: &str,
        content_type: &str,
        body: &str,
    ) -> EditableRequest {
        let rule = ExtractionRule {
            variable_name: "v".to_string(),
            source: match pattern.starts_with("set-cookie:") || pattern.starts_with("location:") {
                true => ExtractionSource::ResponseHeader,
                false => ExtractionSource::ResponseBody,
            },
            pattern: pattern.to_string(),
            group: 1,
        };
        let mut url_encoded = HashSet::new();
        let variables = extract_from_response(
            &[rule],
            response_body,
            response_headers,
            false,
            &mut url_encoded,
            None,
        )
        .unwrap();
        let header = |name: &str, value: &str| HeaderRecord {
            name: name.to_string(),
            value: value.to_string(),
        };
        let request = EditableRequest {
            scheme: "http".to_string(),
            host: "example.com".to_string(),
            method: "POST".to_string(),
            path: path.to_string(),
            headers: vec![
                header("Content-Type", content_type),
                header("X-Token", "{{v}}"),
            ],
            body: body.to_string(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let sent = apply_variables_to_request(&request, &variables, &url_encoded, true).unwrap();
        crate::api::validate_runnable_editable_request(&sent).unwrap();
        sent
    }

    // Go's html/template writes a `+` as `&#43;`, and a browser sends the `+`.
    #[test]
    fn a_value_out_of_a_page_is_what_its_references_stand_for() {
        let taken = |kind: &str, body: &str| {
            let headers = [HeaderRecord {
                name: "Content-Type".to_string(),
                value: kind.to_string(),
            }];
            let form = "application/x-www-form-urlencoded";
            let sent = sent_with("v=\"([^\"]*)", &headers, body, "/", form, "v={{v}}");
            url::form_urlencoded::parse(sent.body.as_bytes())
                .next()
                .unwrap()
                .1
                .into_owned()
        };
        const HTML: &str = "text/html; charset=utf-8";
        let token = r#"<input name="csrf" v="Qx7&#43;9a/Z&#43;k==">"#;
        for (kind, body, value) in [
            (HTML, token, "Qx7+9a/Z+k=="),
            (
                HTML,
                r#"<script>x</script><input v="https://sp.example.com/acs?a=1&amp;b=&quot;2&quot;">"#,
                r#"https://sp.example.com/acs?a=1&b="2""#,
            ),
            (HTML, r#"<input v="50% &amp;#43;">"#, "50% &#43;"),
            // Code is no text of the page, and JSON and plain text have none.
            (HTML, r#"<script>v="a&amp;b"</script>"#, "a&amp;b"),
            ("application/json", r#"{"html":"","v="a&#43;b"}"#, "a&#43;b"),
            ("text/plain", r#"v="a&#43;b""#, "a&#43;b"),
        ] {
            assert_eq!(taken(kind, body), value, "{body}");
        }
        // A header is no page, whatever the body is.
        let headers =
            [("Content-Type", HTML), ("Location", "/next?v=a&#43;b")].map(|it| HeaderRecord {
                name: it.0.to_string(),
                value: it.1.to_string(),
            });
        let sent = sent_with("location: v=(.*)", &headers, "", "/", "text/plain", "{{v}}");
        assert_eq!(sent.body, "a&#43;b");
    }

    /// The window shows such a step as text, so its variables have to work.
    #[test]
    fn a_variable_goes_into_a_body_in_the_charset_of_the_body() {
        let korean = |text| encoding_rs::EUC_KR.encode(text).0.into_owned();
        let mut step = sent_with("x(.*)", &[], "x-", "/", "text/plain; charset=euc-kr", "");
        step.headers.push(HeaderRecord {
            name: "Content-Length".to_string(),
            value: "1".to_string(),
        });
        step.body_encoding = BodyEncoding::Base64;
        step.body = STANDARD.encode(korean("이름={{name}}&{{7*7}}"));
        assert_eq!(super::variables_used(&step), ["name", "7*7"]);
        let filled = |value: &str, step: &EditableRequest| {
            let variables = HashMap::from([("name".to_string(), value.to_string())]);
            apply_variables_to_request(step, &variables, &HashSet::new(), true).unwrap()
        };
        let sent = filled("한글", &step);
        assert_eq!(sent.body_bytes(), korean("이름=한글&{{7*7}}"));
        assert_eq!(sent.headers.last().unwrap().value, "17");
        // What the charset has not goes as UTF-8.
        let odd = [korean("이름="), "😀".into(), korean("&{{7*7}}")].concat();
        assert_eq!(filled("😀", &step).body_bytes(), odd);
        // A file stays as it is, whatever its bytes spell.
        step.headers[0].value = "image/png".to_string();
        assert_eq!(filled("x", &step).body, step.body);
        assert!(super::variables_used(&step).is_empty());
    }

    const FORM: &str = "application/x-www-form-urlencoded; charset=UTF-8";

    #[test]
    fn a_value_goes_into_a_request_in_the_form_of_its_place() {
        let hidden = r#"value="([^"]+)""#;
        let page = r#"<input name="token" value="Zk+9/aB+c1d==">"#;
        let sent = |path: &str, content_type: &str, body: &str| {
            sent_with(hidden, &[], page, path, content_type, body)
        };
        let form = sent(
            "/edit?a=1&token={{v}}&b=2",
            FORM,
            "token={{v}}&mail=a&back={{v}}",
        );
        assert_eq!(
            form.body,
            "token=Zk%2B9%2FaB%2Bc1d%3D%3D&mail=a&back=Zk%2B9%2FaB%2Bc1d%3D%3D"
        );
        assert_eq!(form.path, "/edit?a=1&token=Zk%2B9%2FaB%2Bc1d%3D%3D&b=2");
        assert_eq!(form.headers[1].value, "Zk+9/aB+c1d==");
        // A body that is no form, and JSON that has nothing to escape.
        assert_eq!(sent("/", "text/plain", "t={{v}}").body, "t=Zk+9/aB+c1d==");
        assert_eq!(
            sent("/", "application/json", r#"{"t":"{{v}}"}"#).body,
            r#"{"t":"Zk+9/aB+c1d=="}"#
        );

        // What cannot stand in a URL, a form or a JSON string as it is.
        let odd = r#"value=<a "b" \ 100% &한>"#;
        let sent = |path: &str, content_type: &str, body: &str| {
            sent_with("value=<([^>]+)>", &[], odd, path, content_type, body)
        };
        let encoded = "a%20%22b%22%20%5C%20100%25%20%26%ED%95%9C";
        assert_eq!(
            sent("/a?q={{v}}", FORM, "q={{v}}").body,
            format!("q={encoded}")
        );
        assert_eq!(sent("/a?q={{v}}", "", "").path, format!("/a?q={encoded}"));
        // In JSON: a string's text inside quotes, and outside them as it is.
        for content_type in ["application/json", "application/vnd.api+json", FORM, ""] {
            assert_eq!(
                sent("/", content_type, r#"{"a\"":"x {{v}}","b":{{v}}}"#).body,
                r#"{"a\"":"x a \"b\" \\ 100% &한","b":a "b" \ 100% &한}"#,
                "{content_type}"
            );
        }
    }

    #[test]
    fn a_value_that_is_a_part_of_an_address_or_a_form_stays_one() {
        // A link's end in the path, a whole query, a whole body.
        let page = r#"<a href="/orders?id=5&amp;t=a%2Fb">next</a><i>x=1&y=a b</i>"#;
        let link = sent_with(r#"href="/([^"]+)""#, &[], page, "/{{v}}", "", "");
        assert_eq!(link.path, "/orders?id=5&amp;t=a%2Fb");
        let pairs = sent_with("<i>([^<]+)", &[], page, "/a?{{v}}", FORM, "{{v}}");
        assert_eq!(pairs.path, "/a?x=1&y=a%20b");
        assert_eq!(pairs.body, "x=1&y=a b");
    }

    #[test]
    fn a_value_that_was_encoded_where_it_was_taken_is_not_encoded_again() {
        let header = |name: &str, value: &str| HeaderRecord {
            name: name.to_string(),
            value: value.to_string(),
        };
        let headers = [
            header("Location", "https://example.com/cb?state=1&code=4%2F0Ab%3D"),
            header("Set-Cookie", "XSRF-TOKEN=eyJ%2Bx%3D; Path=/"),
            header("Set-Cookie", "raw=Zk+9/aB==; Path=/"),
        ];
        let body = |pattern: &str, response: &str| {
            sent_with(pattern, &headers, response, "/?v={{v}}", FORM, "v={{v}}")
        };
        for (pattern, response, expected) in [
            ("location: code=([^&]+)", "", "4%2F0Ab%3D"),
            ("set-cookie: XSRF-TOKEN=([^;]+)", "", "eyJ%2Bx%3D"),
            // A cookie's value without an escape is that value.
            ("set-cookie: raw=([^;]+)", "", "Zk%2B9%2FaB%3D%3D"),
            // In a link, in one of a JSON text, and in a form.
            (
                "token=([^\"&]+)",
                r#"<a href="/x?a=1&amp;token=a%2Bb+c">"#,
                "a%2Bb+c",
            ),
            (
                "code=([^\"]+)",
                r#"{"next":"https:\/\/example.com\/cb?code=a%2Bb"}"#,
                "a%2Bb",
            ),
            (
                "access_token=([^&]+)",
                "access_token=a%2Bb&scope=all",
                "a%2Bb",
            ),
            // A field that holds an escape: a browser encodes it again.
            ("value=\"([^\"]+)", r#"<input value="a%2Bb">"#, "a%252Bb"),
        ] {
            let sent = body(pattern, response);
            assert_eq!(sent.body, format!("v={expected}"), "{pattern}");
            assert_eq!(sent.path, format!("/?v={expected}"), "{pattern}");
        }

        // What JSON escapes is the value again, wherever it goes.
        let taken = |content_type: &str, body: &str| {
            sent_with(
                r#""t":"((?:[^"\\]|\\.)+)""#,
                &[],
                r#"{"t":"a\/b\"c\u002b"}"#,
                "/",
                content_type,
                body,
            )
        };
        assert_eq!(taken(FORM, "t={{v}}").body, "t=a%2Fb%22c%2B");
        assert_eq!(taken(FORM, "").headers[1].value, r#"a/b"c+"#);
        assert_eq!(
            taken("application/json", r#"{"t":"{{v}}"}"#).body,
            r#"{"t":"a/b\"c+"}"#
        );
    }

    #[test]
    fn spaces_around_a_variable_name_do_not_count() {
        let rule = ExtractionRule {
            variable_name: "token ".to_string(),
            source: ExtractionSource::ResponseBody,
            pattern: "token=(.+)".to_string(),
            group: 1,
        };
        let variables =
            extract_from_response(&[rule], "token=abc", &[], false, &mut HashSet::new(), None)
                .unwrap();
        assert_eq!(
            substitute_variables("{{token}} {{ token }} {{7*7}}", &variables),
            "abc abc {{7*7}}"
        );
    }

    #[test]
    fn sequence_variables_normalize_content_length_after_body_expansion() {
        let request = EditableRequest {
            scheme: "https".to_string(),
            host: "example.test".to_string(),
            method: "POST".to_string(),
            path: "/login".to_string(),
            headers: vec![HeaderRecord {
                name: "Content-Length".to_string(),
                value: "11".to_string(),
            }],
            body: "q={{token}}".to_string(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let variables = HashMap::from([("token".to_string(), "abcd".to_string())]);

        let applied =
            apply_variables_to_request(&request, &variables, &HashSet::new(), true).unwrap();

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
    fn sequence_run_record_accepts_legacy_missing_step_results() {
        let run: SequenceRunRecord = serde_json::from_value(serde_json::json!({
            "id": "00000000-0000-0000-0000-000000000201",
            "sequence_id": "00000000-0000-0000-0000-000000000202",
            "sequence_name": "Legacy sequence",
            "started_at": "2026-01-01T00:00:00Z",
            "completed_at": "2026-01-01T00:00:01Z",
            "status": "completed"
        }))
        .expect("legacy sequence run should deserialize");

        assert!(run.step_results.is_empty());
        assert_eq!(run.summary().step_count, 0);
    }

    #[tokio::test]
    async fn from_data_does_not_preallocate_full_retention_for_empty_restore() {
        let store = SequenceStore::from_data(500_000, Vec::new(), Vec::new());

        assert_eq!(store.runs.read().await.capacity(), 0);
    }

    #[tokio::test]
    async fn from_data_sanitizes_restored_run_records() {
        fn step_result(label: &str) -> StepResult {
            StepResult {
                step_id: Uuid::new_v4(),
                label: label.to_string(),
                transaction_id: None,
                status: Some(200),
                duration_ms: None,
                extracted: HashMap::from([("token".to_string(), "abc".to_string())]),
                error: None,
            }
        }

        let oversized_run = SequenceRunRecord {
            id: Uuid::new_v4(),
            sequence_id: Uuid::new_v4(),
            sequence_name: "x".repeat(MAX_SEQUENCE_RESTORED_RUN_FIELD_BYTES + 1),
            started_at: Utc::now(),
            completed_at: Utc::now(),
            status: SequenceRunStatus::Completed,
            step_results: Vec::new(),
            planned_steps: None,
            stopped: false,
        };
        let mut restored_run = SequenceRunRecord {
            id: Uuid::new_v4(),
            sequence_id: Uuid::new_v4(),
            sequence_name: "Restored".to_string(),
            started_at: Utc::now(),
            completed_at: Utc::now(),
            status: SequenceRunStatus::Completed,
            step_results: (0..=MAX_SEQUENCE_RESTORED_RUN_STEP_RESULTS)
                .map(|index| step_result(&format!("step-{index}")))
                .collect(),
            planned_steps: None,
            stopped: false,
        };
        restored_run.step_results[0].label = "x".repeat(MAX_SEQUENCE_RESTORED_RUN_FIELD_BYTES + 1);
        restored_run.step_results[1].status = Some(1000);
        restored_run.step_results[3].status = Some(999);
        restored_run.step_results[2].extracted = HashMap::from([(
            "token".to_string(),
            "x".repeat(MAX_SEQUENCE_VARIABLE_VALUE_BYTES + 1),
        )]);
        let restored_run_id = restored_run.id;

        let store = SequenceStore::from_data(10, Vec::new(), vec![oversized_run, restored_run]);
        let runs = store.snapshot_runs(None).await;

        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, restored_run_id);
        assert_eq!(
            runs[0].step_results.len(),
            MAX_SEQUENCE_RESTORED_RUN_STEP_RESULTS - 1
        );
        assert!(runs[0].step_results.iter().all(|result| {
            result.label.len() <= MAX_SEQUENCE_RESTORED_RUN_FIELD_BYTES
                && result
                    .status
                    .is_some_and(|status| (100..=999).contains(&status))
        }));
        assert!(runs[0].step_results.iter().all(|result| result
            .extracted
            .values()
            .all(|value| { value.len() <= MAX_SEQUENCE_VARIABLE_VALUE_BYTES })));
    }

    #[test]
    fn step_result_accepts_legacy_missing_extracted_map() {
        let result: StepResult = serde_json::from_value(serde_json::json!({
            "step_id": "00000000-0000-0000-0000-000000000301",
            "label": "Login",
            "status": 200
        }))
        .expect("legacy step result should deserialize");

        assert!(result.extracted.is_empty());
        assert_eq!(result.status, Some(200));
    }

    #[test]
    fn response_body_extraction_requires_a_match() {
        let rules = vec![ExtractionRule {
            variable_name: "token".to_string(),
            source: ExtractionSource::ResponseBody,
            pattern: "csrf=([a-z]+)".to_string(),
            group: 1,
        }];

        let extracted =
            extract_from_response(&rules, "csrf=abc", &[], false, &mut HashSet::new(), None)
                .unwrap();
        assert_eq!(extracted.get("token").map(String::as_str), Some("abc"));

        let error = extract_from_response(
            &rules,
            "no token here",
            &[],
            false,
            &mut HashSet::new(),
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("did not match response body"));
    }

    #[test]
    fn response_body_extraction_fails_on_truncated_preview() {
        let rules = vec![ExtractionRule {
            variable_name: "token".to_string(),
            source: ExtractionSource::ResponseBody,
            pattern: "csrf=([a-z]+)".to_string(),
            group: 1,
        }];

        let error = extract_from_response(&rules, "csrf=abc", &[], true, &mut HashSet::new(), None)
            .unwrap_err();

        assert!(error.to_string().contains("response preview is truncated"));
    }

    #[test]
    fn response_header_extraction_requires_header() {
        let rules = vec![ExtractionRule {
            variable_name: "session".to_string(),
            source: ExtractionSource::ResponseHeader,
            pattern: "x-session".to_string(),
            group: 1,
        }];
        let headers = vec![HeaderRecord {
            name: "X-Session".to_string(),
            value: "abc".to_string(),
        }];

        let extracted =
            extract_from_response(&rules, "", &headers, false, &mut HashSet::new(), None).unwrap();
        assert_eq!(extracted.get("session").map(String::as_str), Some("abc"));

        let error =
            extract_from_response(&rules, "", &[], false, &mut HashSet::new(), None).unwrap_err();
        assert!(error.to_string().contains("could not find response header"));
    }

    #[test]
    fn a_regex_takes_one_cookie_out_of_the_set_cookie_headers() {
        let mut rules = vec![ExtractionRule {
            variable_name: "sid".to_string(),
            source: ExtractionSource::ResponseHeader,
            pattern: "set-cookie: sid=([^;]+)".to_string(),
            group: 1,
        }];
        let cookie = |value: &str| HeaderRecord {
            name: "Set-Cookie".to_string(),
            value: value.to_string(),
        };
        let headers = [
            cookie("theme=dark; Path=/"),
            cookie("sid=abc; HttpOnly; Path=/"),
        ];
        let extracted =
            extract_from_response(&rules, "", &headers, false, &mut HashSet::new(), None).unwrap();
        assert_eq!(extracted["sid"], "abc");

        rules[0].pattern = "set-cookie: token=([^;]+)".to_string();
        let error = extract_from_response(&rules, "", &headers, false, &mut HashSet::new(), None)
            .unwrap_err();
        assert!(error.to_string().contains("did not match"), "{error}");
        // What the header holds stays out of the error, which the log keeps.
        assert!(!error.to_string().contains("abc"), "{error}");
    }

    #[tokio::test]
    async fn a_value_is_taken_from_a_page_in_another_charset() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let _ = stream.read(&mut [0u8; 1024]).await.unwrap();
            let (page, _, _) = encoding_rs::EUC_KR.encode("<b>주문번호: 가-1002</b>");
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=euc-kr\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                page.len()
            );
            let response = [head.as_bytes(), &page].concat();
            stream.write_all(&response).await.unwrap();
        });
        let data_dir =
            std::env::temp_dir().join(format!("sniper-sequence-charset-{}", Uuid::new_v4()));
        let state = Arc::new(
            AppState::new(AppConfig {
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 32,
                max_transaction_entries: 32,
                body_preview_bytes: 4096,
                data_dir: data_dir.clone(),
            })
            .unwrap(),
        );
        let session = state.session().await;
        let definition: SequenceDefinition = serde_json::from_value(serde_json::json!({
            "id": Uuid::new_v4(),
            "name": "Charset",
            "steps": [{
                "id": Uuid::new_v4(),
                "label": "extract",
                "request": {
                    "scheme": "http",
                    "host": upstream_addr.to_string(),
                    "method": "GET",
                    "path": "/",
                    "headers": [],
                    "body": "",
                    "body_encoding": "utf8",
                },
                "extractions": [{
                    "variable_name": "order",
                    "source": "response_body",
                    "pattern": "주문번호: ([^<]+)",
                    "group": 1,
                }],
            }],
        }))
        .unwrap();

        let run = run_sequence(state, session.clone(), definition, None, None)
            .await
            .unwrap();

        assert_eq!(run.status, SequenceRunStatus::Completed, "{run:?}");
        assert_eq!(run.step_results[0].extracted["order"], "가-1002");
        // Its row and its line in the Logger said Replay.
        let sent = run.step_results[0].transaction_id.unwrap();
        let row = session.store.get(sent).await.unwrap();
        assert_eq!(row.notes.last().unwrap(), "Sent from Sequence.");
        assert!(row.is_sent_by_sniper() && !row.is_a_guess());
        let events = session.event_log.snapshot(None).await;
        assert!(events.iter().all(|event| event.source == "sequence"));
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn variable_substitution_revalidates_request_before_replay() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let upstream_handle = tokio::spawn(async move {
            let (mut stream, _) = upstream.accept().await.unwrap();
            let mut buffer = [0u8; 1024];
            let _ = stream.read(&mut buffer).await.unwrap();
            let body = b"token=abc\ndef";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                String::from_utf8_lossy(body)
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        let config = AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 4096,
            data_dir: std::env::temp_dir().join(format!(
                "sniper-sequence-invalid-variable-{}",
                Uuid::new_v4()
            )),
        };
        let data_dir = config.data_dir.clone();
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let definition = SequenceDefinition {
            id: Uuid::new_v4(),
            name: "Invalid variable".to_string(),
            steps: vec![
                SequenceStep {
                    id: Uuid::new_v4(),
                    label: "extract".to_string(),
                    request: EditableRequest {
                        scheme: "http".to_string(),
                        host: upstream_addr.to_string(),
                        method: "GET".to_string(),
                        path: "/".to_string(),
                        headers: Vec::new(),
                        body: String::new(),
                        body_encoding: BodyEncoding::Utf8,
                        preview_truncated: false,
                    },
                    source_transaction_id: None,
                    http_version: None,
                    target: None,
                    request_text: None,
                    request_parse_error: None,
                    extractions: vec![ExtractionRule {
                        variable_name: "token".to_string(),
                        source: ExtractionSource::ResponseBody,
                        pattern: "(?s)token=(.+)".to_string(),
                        group: 1,
                    }],
                },
                SequenceStep {
                    id: Uuid::new_v4(),
                    label: "revalidated".to_string(),
                    request: EditableRequest {
                        scheme: "http".to_string(),
                        host: upstream_addr.to_string(),
                        method: "GET".to_string(),
                        path: "/".to_string(),
                        headers: vec![HeaderRecord {
                            name: "X-Token".to_string(),
                            value: "{{token}}".to_string(),
                        }],
                        body: String::new(),
                        body_encoding: BodyEncoding::Utf8,
                        preview_truncated: false,
                    },
                    source_transaction_id: None,
                    http_version: None,
                    target: None,
                    request_text: None,
                    request_parse_error: None,
                    extractions: Vec::new(),
                },
            ],
        };

        let run = run_sequence(state, session.clone(), definition, None, None)
            .await
            .unwrap();

        assert_eq!(run.status, SequenceRunStatus::Failed);
        assert_eq!(run.step_results.len(), 2);
        assert!(run.step_results[1]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("invalid request after variable substitution"));
        assert_eq!(session.store.snapshot(Some(10)).await.len(), 1);

        upstream_handle.await.unwrap();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn a_step_whose_variable_a_later_step_takes_is_not_sent() {
        let config = AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 4096,
            data_dir: std::env::temp_dir()
                .join(format!("sniper-sequence-variable-order-{}", Uuid::new_v4())),
        };
        let data_dir = config.data_dir.clone();
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let step = |label: &str, path: &str, extractions| SequenceStep {
            id: Uuid::new_v4(),
            label: label.to_string(),
            request: EditableRequest {
                scheme: "http".to_string(),
                host: "127.0.0.1:9".to_string(),
                method: "GET".to_string(),
                path: path.to_string(),
                headers: Vec::new(),
                body: String::new(),
                body_encoding: BodyEncoding::Utf8,
                preview_truncated: false,
            },
            source_transaction_id: None,
            http_version: None,
            target: None,
            request_text: None,
            request_parse_error: None,
            extractions,
        };
        let definition = SequenceDefinition {
            id: Uuid::new_v4(),
            name: "Wrong order".to_string(),
            steps: vec![
                step("account", "/account?t={{token}}", Vec::new()),
                step(
                    "login",
                    "/login",
                    vec![ExtractionRule {
                        variable_name: "token".to_string(),
                        source: ExtractionSource::ResponseBody,
                        pattern: "token=(.+)".to_string(),
                        group: 1,
                    }],
                ),
            ],
        };

        let run = run_sequence(state, session.clone(), definition, None, None)
            .await
            .unwrap();

        assert_eq!(run.status, SequenceRunStatus::Failed);
        assert_eq!(run.step_results.len(), 1);
        assert_eq!(
            run.step_results[0].error.as_deref(),
            Some("Not sent: no earlier step sets {{token}}.")
        );
        assert!(session.store.snapshot(Some(10)).await.is_empty());
        let events = session.event_log.snapshot(None).await;
        assert!(
            events.iter().any(|event| event.title == "Failed"
                && event.message == "Wrong order · stopped at step 1 of 2"),
            "{events:?}"
        );
        let about = serde_json::json!({ "screen": "sequence", "id": run.sequence_id });
        for event in &events {
            assert_eq!(serde_json::to_value(event).unwrap()["about"], about);
        }
        assert!(!events.iter().any(|event| event.title == "Completed"));
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn a_value_does_not_send_an_agents_step_to_another_host() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = upstream.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = upstream.accept().await.unwrap();
                let _ = stream.read(&mut [0u8; 1024]).await;
                let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 28\r\nConnection: close\r\n\r\nto=http://other.example.com/a";
                let _ = stream.write_all(answer).await;
            }
        });
        let data_dir = std::env::temp_dir().join(format!("sniper-sequence-to-{}", Uuid::new_v4()));
        let state = Arc::new(
            AppState::new(AppConfig {
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 32,
                max_transaction_entries: 32,
                body_preview_bytes: 4096,
                data_dir: data_dir.clone(),
            })
            .unwrap(),
        );
        let session = state.session().await;
        let step = |path: &str, extractions: serde_json::Value| {
            serde_json::json!({
                "id": Uuid::new_v4(), "label": path, "extractions": extractions,
                "request": {
                    "scheme": "http", "host": address, "method": "GET", "path": path, "body": "",
                    "headers": [{"name": "Host", "value": address}],
                    "body_encoding": "utf8", "preview_truncated": false,
                },
            })
        };
        let takes = serde_json::json!([{
            "variable_name": "to", "source": "response_body", "pattern": "to=(.+)", "group": 1,
        }]);
        let definition: SequenceDefinition = serde_json::from_value(serde_json::json!({
            "id": Uuid::new_v4(), "name": "Follow",
            "steps": [step("/", takes), step("{{to}}", serde_json::json!([]))],
        }))
        .unwrap();
        let (token, _turns) = state.agents.begin(session.id(), crate::agent::Kind::Claude);
        // The person may.
        for (agent, sent) in [(Some(&*token), 1), (None, 3)] {
            let run = run_sequence(
                state.clone(),
                session.clone(),
                definition.clone(),
                agent,
                None,
            )
            .await
            .unwrap();
            assert_eq!(
                session.store.snapshot(Some(10)).await.len(),
                sent,
                "{run:?}"
            );
            let error = run.step_results[1].error.as_deref().unwrap_or_default();
            assert_eq!(
                error.contains("to another host"),
                agent.is_some(),
                "{error}"
            );
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn a_variable_can_make_the_host_an_address_the_target_is_not() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let upstream_handle = tokio::spawn(async move {
            let mut received = String::new();
            for _ in 0..2 {
                let (mut stream, _) = upstream.accept().await.unwrap();
                let mut buffer = [0u8; 1024];
                let read = stream.read(&mut buffer).await.unwrap();
                received = String::from_utf8_lossy(&buffer[..read]).into_owned();
                let body = "host=192.0.2.1";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            received
        });
        let config = AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 4096,
            data_dir: std::env::temp_dir().join(format!(
                "sniper-sequence-target-variable-{}",
                Uuid::new_v4()
            )),
        };
        let data_dir = config.data_dir.clone();
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let definition = SequenceDefinition {
            id: Uuid::new_v4(),
            name: "Target variable".to_string(),
            steps: vec![
                SequenceStep {
                    id: Uuid::new_v4(),
                    label: "extract".to_string(),
                    request: EditableRequest {
                        scheme: "http".to_string(),
                        host: upstream_addr.to_string(),
                        method: "GET".to_string(),
                        path: "/".to_string(),
                        headers: Vec::new(),
                        body: String::new(),
                        body_encoding: BodyEncoding::Utf8,
                        preview_truncated: false,
                    },
                    source_transaction_id: None,
                    http_version: None,
                    target: None,
                    request_text: None,
                    request_parse_error: None,
                    extractions: vec![ExtractionRule {
                        variable_name: "host".to_string(),
                        source: ExtractionSource::ResponseBody,
                        pattern: "host=(.+)".to_string(),
                        group: 1,
                    }],
                },
                SequenceStep {
                    id: Uuid::new_v4(),
                    label: "target revalidated".to_string(),
                    request: EditableRequest {
                        scheme: "http".to_string(),
                        host: "example.test".to_string(),
                        method: "GET".to_string(),
                        path: "/".to_string(),
                        headers: vec![HeaderRecord {
                            name: "Host".to_string(),
                            value: "{{host}}".to_string(),
                        }],
                        body: String::new(),
                        body_encoding: BodyEncoding::Utf8,
                        preview_truncated: false,
                    },
                    source_transaction_id: None,
                    http_version: None,
                    target: Some(crate::model::RequestTargetOverride {
                        scheme: "http".to_string(),
                        host: upstream_addr.ip().to_string(),
                        port: upstream_addr.port().to_string(),
                    }),
                    request_text: None,
                    request_parse_error: None,
                    extractions: Vec::new(),
                },
            ],
        };

        let run = run_sequence(state, session.clone(), definition, None, None)
            .await
            .unwrap();

        assert_eq!(run.status, SequenceRunStatus::Completed, "{run:?}");
        assert_eq!(session.store.snapshot(Some(10)).await.len(), 2);

        let received = upstream_handle.await.unwrap();
        assert!(received.contains("\r\nHost: 192.0.2.1\r\n"), "{received}");
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn forced_http2_failure_step_keeps_history_transaction_id() {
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
                .join(format!("sniper-sequence-http2-failure-{}", Uuid::new_v4())),
        };
        let data_dir = config.data_dir.clone();
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let request = EditableRequest {
            scheme: "http".to_string(),
            host: upstream_addr.to_string(),
            method: "GET".to_string(),
            path: "/".to_string(),
            headers: Vec::new(),
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let definition = SequenceDefinition {
            id: Uuid::new_v4(),
            name: "HTTP2 mismatch".to_string(),
            steps: vec![SequenceStep {
                id: Uuid::new_v4(),
                label: "forced h2".to_string(),
                request,
                source_transaction_id: None,
                http_version: Some("HTTP/2".to_string()),
                target: None,
                request_text: None,
                request_parse_error: None,
                extractions: Vec::new(),
            }],
        };

        let run = run_sequence(state, session.clone(), definition, None, None)
            .await
            .unwrap();
        assert_eq!(run.status, SequenceRunStatus::Failed);
        let step = run.step_results.first().unwrap();
        let transaction_id = step
            .transaction_id
            .expect("failed replay step should keep transaction id");
        assert_eq!(step.status, Some(502));
        assert!(step.error.as_deref().unwrap_or_default().contains("HTTP/2"));

        let records = session.store.snapshot(Some(10)).await;
        assert!(records.iter().any(|record| record.id == transaction_id));

        upstream_handle.abort();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn upstream_connection_failure_marks_sequence_step_failed_with_transaction_record() {
        let config = AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 4096,
            data_dir: std::env::temp_dir().join(format!(
                "sniper-sequence-upstream-failure-{}",
                Uuid::new_v4()
            )),
        };
        let data_dir = config.data_dir.clone();
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let request = EditableRequest {
            scheme: "http".to_string(),
            host: "127.0.0.1:1".to_string(),
            method: "GET".to_string(),
            path: "/".to_string(),
            headers: Vec::new(),
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let definition = SequenceDefinition {
            id: Uuid::new_v4(),
            name: "Upstream failure".to_string(),
            steps: vec![SequenceStep {
                id: Uuid::new_v4(),
                label: "connection refused".to_string(),
                request,
                source_transaction_id: None,
                http_version: None,
                target: None,
                request_text: None,
                request_parse_error: None,
                extractions: Vec::new(),
            }],
        };

        let run = run_sequence(state, session.clone(), definition, None, None)
            .await
            .unwrap();

        assert_eq!(run.status, SequenceRunStatus::Failed);
        let step = run.step_results.first().unwrap();
        let transaction_id = step
            .transaction_id
            .expect("failed replay step should keep transaction id");
        assert_eq!(step.status, Some(502));
        assert!(step
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("Upstream request failed"));

        let records = session.store.snapshot(Some(10)).await;
        assert!(records.iter().any(|record| record.id == transaction_id));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A value was taken from half an answer once what came of one is kept.
    #[tokio::test]
    async fn a_step_whose_answer_was_cut_off_ends_the_run_with_its_status() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.read(&mut [0u8; 4096]).await;
                let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\ntoken=abc";
                let _ = stream.write_all(answer).await;
            }
        });
        let config = AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 4096,
            data_dir: std::env::temp_dir().join(format!("sniper-sequence-cut-{}", Uuid::new_v4())),
        };
        let data_dir = config.data_dir.clone();
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let definition = serde_json::from_value(serde_json::json!({
            "id": Uuid::new_v4(), "name": "Cut", "steps": [{
                "id": Uuid::new_v4(), "label": "token",
                "request": {
                    "scheme": "http", "host": address.to_string(), "method": "GET", "path": "/",
                    "headers": [], "body": "", "body_encoding": "utf8", "preview_truncated": false,
                },
                "extractions": [{
                    "variable_name": "token", "source": "response_body", "pattern": "token=(\\w+)", "group": 1,
                }],
            }],
        }))
        .unwrap();
        let run = run_sequence(state, session, definition, None, None)
            .await
            .unwrap();
        assert_eq!(run.status, SequenceRunStatus::Failed);
        let step = &run.step_results[0];
        assert_eq!((step.status, step.extracted.len()), (Some(200), 0));
        assert!(step.transaction_id.is_some());
        let error = step.error.as_deref().unwrap();
        assert!(error.contains("end of file"), "{error}");
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Killed during a run, Sniper had its requests in History and nothing that
    // said they came from a sequence, or that it did not end.
    #[tokio::test]
    async fn a_run_that_a_crash_cuts_is_listed_with_where_it_was() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = upstream.local_addr().unwrap();
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let upstream = tokio::spawn(async move {
            let mut released = Some(released);
            for answered in 0..2 {
                let (mut socket, _) = upstream.accept().await.unwrap();
                let mut request = [0; 4096];
                let _ = socket.read(&mut request).await.unwrap();
                if answered == 1 {
                    let _ = released.take().unwrap().await;
                }
                let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                socket.write_all(answer).await.unwrap();
            }
        });
        let data_dir =
            std::env::temp_dir().join(format!("sniper-sequence-cut-run-{}", Uuid::new_v4()));
        let state = Arc::new(
            AppState::new(AppConfig {
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 32,
                max_transaction_entries: 32,
                body_preview_bytes: 4096,
                data_dir: data_dir.clone(),
            })
            .unwrap(),
        );
        let session = state.session().await;
        let step = |label: &str| SequenceStep {
            id: Uuid::new_v4(),
            label: label.to_string(),
            request: EditableRequest {
                scheme: "http".to_string(),
                host: addr.to_string(),
                method: "GET".to_string(),
                path: "/".to_string(),
                headers: Vec::new(),
                body: String::new(),
                body_encoding: BodyEncoding::Utf8,
                preview_truncated: false,
            },
            source_transaction_id: None,
            http_version: None,
            target: None,
            request_text: None,
            request_parse_error: None,
            extractions: Vec::new(),
        };
        let definition = SequenceDefinition {
            id: Uuid::new_v4(),
            name: "Checkout".to_string(),
            steps: vec![step("cart"), step("pay"), step("receipt")],
        };
        let run = tokio::spawn(run_sequence(
            state.clone(),
            session.clone(),
            definition,
            None,
            None,
        ));

        // What a crash would leave now.
        let saved = || async {
            let bytes = std::fs::read(session.storage_dir().join("state.json")).ok()?;
            let state: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
            let runs = serde_json::from_value(state["sequence_runs"].clone()).ok()?;
            let runs = SequenceStore::from_data(32, Vec::new(), runs)
                .list_runs(None)
                .await;
            runs.into_iter().find(|run| run.step_count == 2)
        };
        let mut cut = None;
        for _ in 0..200 {
            cut = saved().await;
            if cut.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let cut = cut.expect("a run at work is saved as one that was cut");
        assert_eq!(cut.status, SequenceRunStatus::Failed);
        assert_eq!(cut.planned_steps, Some(3));
        assert_eq!(
            cut.error.as_deref(),
            Some(
                "step 2 of 3 (\"pay\"): Sniper ended during this step. History has what was sent."
            )
        );
        // The run itself goes on, and is listed once, when it ends.
        assert!(session.sequence.list_runs(None).await.is_empty());
        let _ = release.send(());
        // The third step finds nobody: the upstream took two.
        let ended = run.await.unwrap().unwrap();
        assert_eq!(ended.step_results.len(), 3);
        let listed = session.sequence.snapshot_runs(None).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, ended.id);
        upstream.abort();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn registry_metadata_failure_persists_rolled_back_sequence_snapshot() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-sequence-registry-rollback-{}",
            Uuid::new_v4()
        ));
        let state = Arc::new(
            AppState::new(AppConfig {
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 32,
                max_transaction_entries: 32,
                body_preview_bytes: 4096,
                data_dir: data_dir.clone(),
            })
            .unwrap(),
        );
        let session = state.session().await;
        let request = EditableRequest {
            scheme: "http".to_string(),
            host: "127.0.0.1:1".to_string(),
            method: "GET".to_string(),
            path: "/".to_string(),
            headers: Vec::new(),
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let definition = SequenceDefinition {
            id: Uuid::new_v4(),
            name: "Registry rollback".to_string(),
            steps: vec![SequenceStep {
                id: Uuid::new_v4(),
                label: "connection refused".to_string(),
                request,
                source_transaction_id: None,
                http_version: None,
                target: None,
                request_text: None,
                request_parse_error: None,
                extractions: Vec::new(),
            }],
        };
        let registry_path = session
            .storage_dir()
            .parent()
            .expect("session dir should have registry parent")
            .join("registry.json");
        std::fs::remove_file(&registry_path).unwrap();
        std::fs::create_dir(&registry_path).unwrap();

        let error = run_sequence(state.clone(), session.clone(), definition, None, None)
            .await
            .unwrap_err();

        assert!(error.to_string().contains("failed to persist sequence run"));
        assert!(session.sequence.snapshot_runs(None).await.is_empty());
        assert!(session
            .event_log
            .snapshot(None)
            .await
            .iter()
            .all(|entry| entry.source != "sequence"));

        let reloaded = state.sessions.load_context(session.id()).unwrap();
        assert!(reloaded.sequence.snapshot_runs(None).await.is_empty());
        assert!(reloaded
            .event_log
            .snapshot(None)
            .await
            .iter()
            .all(|entry| entry.source != "sequence"));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn sequence_store_remove_and_restore_recovers_evicted_run() {
        fn run(id: &str) -> SequenceRunRecord {
            SequenceRunRecord {
                id: Uuid::parse_str(id).unwrap(),
                sequence_id: Uuid::parse_str("00000000-0000-0000-0000-000000000401").unwrap(),
                sequence_name: "Smoke".to_string(),
                started_at: Utc::now(),
                completed_at: Utc::now(),
                status: SequenceRunStatus::Completed,
                step_results: Vec::new(),
                planned_steps: None,
                stopped: false,
            }
        }

        let store = SequenceStore::new(1);
        let old = run("00000000-0000-0000-0000-000000000411");
        let new = run("00000000-0000-0000-0000-000000000412");

        assert!(store.insert_run(old.clone()).await.is_empty());
        let evicted = store.insert_run(new.clone()).await;
        assert_eq!(
            evicted.iter().map(|run| run.id).collect::<Vec<_>>(),
            vec![old.id]
        );

        assert!(store.remove_run_and_restore(new.id, evicted).await);
        assert_eq!(store.get_run(old.id).await.map(|run| run.id), Some(old.id));
        assert!(store.get_run(new.id).await.is_none());
    }

    #[test]
    fn runnable_sequence_allows_template_content_length_and_host_placeholders() {
        let definition = SequenceDefinition {
            id: Uuid::new_v4(),
            name: "Templated sequence".to_string(),
            steps: vec![SequenceStep {
                id: Uuid::new_v4(),
                label: "submit".to_string(),
                request: EditableRequest {
                    scheme: "https".to_string(),
                    host: "app.example.com:{{port}}".to_string(),
                    method: "POST".to_string(),
                    path: "/submit/{{id}}".to_string(),
                    headers: vec![HeaderRecord {
                        name: "Content-Length".to_string(),
                        value: "99".to_string(),
                    }],
                    body: "{\"csrf\":\"{{csrf}}\"}".to_string(),
                    body_encoding: BodyEncoding::Utf8,
                    preview_truncated: false,
                },
                request_text: None,
                request_parse_error: None,
                source_transaction_id: None,
                http_version: None,
                target: None,
                extractions: Vec::new(),
            }],
        };

        assert!(crate::api::validate_sequence_definition(&definition).is_ok());
        assert!(ensure_sequence_requests_are_runnable(&definition).is_ok());
    }
}
