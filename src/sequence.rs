use std::{
    collections::{HashMap, HashSet, VecDeque},
    error::Error as StdError,
    fmt,
    sync::{Arc, LazyLock, Weak},
};

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::{
    event_log::{count_of, EventLevel, EventLogEntry},
    model::{EditableRequest, RequestTargetOverride},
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
}

impl SequenceStore {
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries,
            definitions: RwLock::new(Vec::new()),
            runs: RwLock::new(VecDeque::new()),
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
        }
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
    }

    pub async fn replace_definitions(&self, definitions: Vec<SequenceDefinition>) {
        *self.definitions.write().await = bound_sequence_definitions(definitions, self.max_entries);
    }

    pub async fn delete_definition(&self, id: Uuid) -> bool {
        let mut defs = self.definitions.write().await;
        let before = defs.len();
        defs.retain(|d| d.id != id);
        defs.len() < before
    }

    pub async fn insert_run(&self, record: SequenceRunRecord) -> Vec<SequenceRunRecord> {
        let mut runs = self.runs.write().await;
        runs.push_front(record);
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

    pub async fn snapshot_definitions(&self) -> Vec<SequenceDefinition> {
        self.definitions.read().await.clone()
    }

    pub async fn snapshot_runs(&self, limit: Option<usize>) -> Vec<SequenceRunRecord> {
        self.runs
            .read()
            .await
            .iter()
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
        if !(100..=599).contains(&status) {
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

fn substitute_variables_bounded(
    text: &str,
    variables: &HashMap<String, String>,
    remaining: &mut usize,
) -> Result<String> {
    let mut output = String::with_capacity(text.len().min(*remaining));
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

        let replacement = variables
            .get(captures[1].trim())
            .map(String::as_str)
            .unwrap_or(whole.as_str());
        if replacement.len() > *remaining {
            anyhow::bail!(
                "expanded request exceeds the {MAX_SEQUENCE_EXPANDED_REQUEST_BYTES} byte limit"
            );
        }
        *remaining -= replacement.len();
        output.push_str(replacement);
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
    substitute_variables_bounded(text, variables, &mut remaining)
        .expect("test substitution within budget")
}

fn apply_variables_to_request(
    request: &EditableRequest,
    variables: &HashMap<String, String>,
) -> Result<EditableRequest> {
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

    let host = substitute_variables_bounded(&request.host, variables, &mut remaining)?;
    let path = substitute_variables_bounded(&request.path, variables, &mut remaining)?;
    let mut headers = Vec::with_capacity(request.headers.len());
    for h in &request.headers {
        headers.push(crate::model::HeaderRecord {
            name: h.name.clone(),
            value: substitute_variables_bounded(&h.value, variables, &mut remaining)?,
        });
    }
    let body = substitute_variables_bounded(&request.body, variables, &mut remaining)?;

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
        .map(|header| header.value.clone())
    {
        applied.host = host;
    }
    applied.normalize_content_length();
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

fn extract_from_response(
    rules: &[ExtractionRule],
    response_body: &str,
    response_headers: &[crate::model::HeaderRecord],
    response_preview_truncated: bool,
) -> Result<HashMap<String, String>> {
    let mut extracted = HashMap::new();
    for rule in rules {
        if matches!(rule.source, ExtractionSource::ResponseBody) && response_preview_truncated {
            return Err(anyhow!(
                "Extraction {} cannot read response body because the captured response preview is truncated",
                rule.variable_name
            ));
        }
        let taken = |pattern: &str, texts: &[&str], from: &str| {
            let regex = Regex::new(pattern).map_err(|error| {
                anyhow!(
                    "Extraction {} has invalid regex {pattern}: {error}",
                    rule.variable_name
                )
            })?;
            texts
                .iter()
                .find_map(|text| Some(regex.captures(text)?.get(rule.group)?.as_str().to_string()))
                .ok_or_else(|| {
                    anyhow!(
                        "Extraction {} did not match response {from}",
                        rule.variable_name
                    )
                })
        };
        let value = match rule.source {
            ExtractionSource::ResponseBody => taken(&rule.pattern, &[response_body], "body")?,
            ExtractionSource::ResponseHeader => {
                let (name, regex) = header_pattern(&rule.pattern);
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
                    (Some(value), None) => value.to_string(),
                    // Each cookie comes in a Set-Cookie header of its own.
                    (_, Some(regex)) => taken(regex, &values, &format!("header {name}"))?,
                }
            }
        };

        if value.is_empty() {
            return Err(anyhow!(
                "Extraction {} produced an empty value",
                rule.variable_name
            ));
        }
        extracted.insert(rule.variable_name.trim().to_string(), value);
    }
    Ok(extracted)
}

/// The names in `{{…}}` in every part of `request` that variables go into.
fn variables_used(request: &EditableRequest) -> impl Iterator<Item = &str> {
    let texts = [&request.host, &request.path, &request.body];
    let headers = request.headers.iter().map(|header| &header.value);
    texts
        .into_iter()
        .chain(headers)
        .flat_map(|text| SEQUENCE_VARIABLE_REGEX.captures_iter(text))
        .filter_map(|captures| Some(captures.get(1)?.as_str().trim()))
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
            .filter(|name| SEQUENCE_VARIABLE_NAME_REGEX.is_match(name))
            .filter(|name| !known.contains(name) && told.insert(*name))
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
fn unset_variable<'a>(
    request: &'a EditableRequest,
    definition: &SequenceDefinition,
    variables: &HashMap<String, String>,
) -> Option<&'a str> {
    variables_used(request).find(|name| {
        !variables.contains_key(*name)
            && definition
                .steps
                .iter()
                .flat_map(|step| &step.extractions)
                .any(|rule| rule.variable_name.trim() == *name)
    })
}

/// `agent` is the token of the run that asked. Each request stays where the
/// agent asked to send it then, and none follows once the run may not send.
pub async fn run_sequence(
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    definition: SequenceDefinition,
    agent: Option<&str>,
    caller: Option<Weak<()>>,
) -> Result<SequenceRunRecord> {
    if definition.steps.is_empty() {
        return Err(anyhow!("Sequence has no steps"));
    }
    ensure_sequence_requests_are_runnable(&definition)?;

    let started_at = Utc::now();
    let mut variables: HashMap<String, String> = HashMap::new();
    let mut step_results = Vec::with_capacity(definition.steps.len());
    let mut failed = false;

    let (started_event, started_evicted_events) = session
        .event_log
        .push_with_evicted(
            EventLevel::Info,
            "sequence",
            "Sequence started",
            format!(
                "Running \"{}\" with {}",
                definition.name,
                count_of(definition.steps.len(), "step")
            ),
            Some(("sequence", definition.id).into()),
        )
        .await;

    for step in &definition.steps {
        let stopped = if agent.is_some_and(|token| !state.agents.may_send(token)) {
            Some("The person stopped the agent.".to_string())
        } else if caller.as_ref().is_some_and(|it| it.strong_count() == 0) {
            Some("The run ended here: the program or window that started it went away.".to_string())
        } else {
            unset_variable(&step.request, &definition, &variables)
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
        let request = match apply_variables_to_request(&step.request, &variables) {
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
        if let Err(error) = crate::api::validate_runnable_editable_request(&request) {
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
            },
        )
        .await
        {
            Ok(record) => {
                let response_body = record
                    .response
                    .as_ref()
                    .map(|r| String::from_utf8_lossy(&r.body_bytes()).into_owned())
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
                match extract_from_response(
                    &step.extractions,
                    &response_body,
                    &response_headers,
                    response_preview_truncated,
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
        id: Uuid::new_v4(),
        sequence_id: definition.id,
        sequence_name: definition.name.clone(),
        started_at,
        completed_at,
        status,
        step_results,
        planned_steps: Some(definition.steps.len()),
    };

    let (level, title, message) = if failed {
        (
            EventLevel::Warn,
            "Sequence failed",
            format!(
                "\"{}\" stopped at step {} of {}",
                definition.name,
                record.step_results.len(),
                definition.steps.len()
            ),
        )
    } else {
        (
            EventLevel::Info,
            "Sequence completed",
            format!(
                "\"{}\" ran {}",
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

        let error = apply_variables_to_request(&request, &variables)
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
        let error = apply_variables_to_request(&request, &variables)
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

        let applied = apply_variables_to_request(&request, &variables).unwrap();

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

    #[test]
    fn spaces_around_a_variable_name_do_not_count() {
        let rule = ExtractionRule {
            variable_name: "token ".to_string(),
            source: ExtractionSource::ResponseBody,
            pattern: "token=(.+)".to_string(),
            group: 1,
        };
        let variables = extract_from_response(&[rule], "token=abc", &[], false).unwrap();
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

        let applied = apply_variables_to_request(&request, &variables).unwrap();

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
        };
        restored_run.step_results[0].label = "x".repeat(MAX_SEQUENCE_RESTORED_RUN_FIELD_BYTES + 1);
        restored_run.step_results[1].status = Some(700);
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
                    .is_some_and(|status| (100..=599).contains(&status))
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

        let extracted = extract_from_response(&rules, "csrf=abc", &[], false).unwrap();
        assert_eq!(extracted.get("token").map(String::as_str), Some("abc"));

        let error = extract_from_response(&rules, "no token here", &[], false).unwrap_err();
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

        let error = extract_from_response(&rules, "csrf=abc", &[], true).unwrap_err();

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

        let extracted = extract_from_response(&rules, "", &headers, false).unwrap();
        assert_eq!(extracted.get("session").map(String::as_str), Some("abc"));

        let error = extract_from_response(&rules, "", &[], false).unwrap_err();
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
        let extracted = extract_from_response(&rules, "", &headers, false).unwrap();
        assert_eq!(extracted["sid"], "abc");

        rules[0].pattern = "set-cookie: token=([^;]+)".to_string();
        let error = extract_from_response(&rules, "", &headers, false).unwrap_err();
        assert!(error.to_string().contains("did not match"), "{error}");
        // What the header holds stays out of the error, which the log keeps.
        assert!(!error.to_string().contains("abc"), "{error}");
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
            events.iter().any(|event| event.title == "Sequence failed"
                && event.message == "\"Wrong order\" stopped at step 1 of 2"),
            "{events:?}"
        );
        let about = serde_json::json!({ "screen": "sequence", "id": run.sequence_id });
        for event in &events {
            assert_eq!(serde_json::to_value(event).unwrap()["about"], about);
        }
        assert!(!events
            .iter()
            .any(|event| event.title == "Sequence completed"));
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
        assert!(received.contains("\r\nhost: 192.0.2.1\r\n"), "{received}");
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
