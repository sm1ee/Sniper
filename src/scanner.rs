use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::{hash_map::Entry, HashMap, HashSet, VecDeque},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        LazyLock, Mutex,
    },
};

use aho_corasick::AhoCorasick;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Utc};
use regex::Regex;
use rsa::sha2::{Digest, Sha256};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, RwLock};
use uuid::Uuid;

use crate::{
    access::{
        inputs::{leads_to_made_up_site, Retested},
        other_site::OTHER_SITE,
        token::TOKEN,
    },
    model::{BodyEncoding, MessageRecord, TransactionRecord, INPUTS_NOTE, REPLIED_NOTE},
    recheck::{Checked, FindingCheck, FindingSteps, Outcome},
    recon_sources::entity_decode,
    source_maps::is_map_path,
};

mod credentials;
mod debug_pages;
mod failures;
pub(crate) mod jwt_secrets;
mod leaks;
mod opened_entity;
mod opened_socket;
mod quoted;
pub(crate) mod returned_input;
mod script_flows;
mod sent_host;
pub(crate) mod sent_links;
mod served;
mod sign_in_flow;
mod signed;
mod source_code;
mod unsigned;
mod words;

pub(crate) use credentials::named;
use quoted::Answer;
pub(crate) use source_code::given_to;
use words::{FirstWords, Of};

/// A pattern of a rule that asks for other words first, built once an answer
/// has them. All of them together take 50 MB, and most sessions need a few.
type Late<T> = LazyLock<T, Box<dyn FnOnce() -> T + Send>>;

fn late<T: std::str::FromStr<Err = regex::Error>>(pattern: String) -> Late<T> {
    LazyLock::new(Box::new(move || pattern.parse().expect("valid pattern")))
}

const MAX_SCANNER_BROADCAST_CAPACITY: usize = 4096;
/// How many other addresses a finding keeps.
const MAX_ADDRESSES: usize = 200;
/// Rule ids and category of the findings that an agent wrote.
pub const AGENT_RULE_PREFIX: &str = "agent:";
pub const AGENT_CATEGORY: &str = "agent";
/// Who wrote a finding of the person, in its rule and as its category. An older
/// version takes the rule for an agent's, and so keeps it over a rescan.
pub const YOU: &str = "you";
/// The same of what Check inputs found.
pub const INPUTS: &str = "inputs";
/// And of what Guess parameters found.
pub const PARAMS: &str = "params";
pub const MAX_SCANNER_CUSTOM_RULES: usize = 250;
pub const MAX_SCANNER_FIELD_BYTES: usize = 64 * 1024;
pub const MAX_SCANNER_CONFIG_BYTES: usize = 4 * 1024 * 1024;

pub(crate) const OPEN_REDIRECT: &str = "Possible open redirect";

/// What Check inputs proves with a control, and has a finding of its own for, or
/// what an address that it made up looks like.
pub(crate) fn is_proved_by_inputs(finding: &ScannerFinding, record: &TransactionRecord) -> bool {
    let is_its_own = match &*finding.title {
        // `origin:port@host` reads as a password.
        "/etc/passwd in response"
        | "win.ini in response"
        | source_code::SYSTEM_FILE
        // The check has tried what that one says to try.
        | opened_entity::TITLE
        | "Credentials in URL" => true,
        OPEN_REDIRECT => leads_to_made_up_site(record),
        _ => false,
    };
    is_its_own && finding.rule_id.is_empty()
}

// ── Scanner config ──

/// Built-in rule identifiers.
pub const BUILTIN_RULES: &[(&str, &str)] = &[
    ("jwt", "JWT analysis"),
    ("header", "Security headers"),
    ("cookie", "Cookie flags"),
    ("disclosure", "Sensitive data exposure"),
    ("cors", "CORS misconfiguration"),
    ("server", "Server disclosure"),
    ("error", "Error messages"),
    ("misconfig", "Security misconfiguration"),
    ("info", "Information disclosure"),
    ("auth", "Authentication issues"),
    ("known_cve", "Known vulnerabilities"),
    ("input", "Unescaped input"),
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CustomRule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// Where to search: "response_body", "response_header", "request_header"
    pub target: String,
    /// For header targets, the header name to check.
    #[serde(default)]
    pub header_name: String,
    pub pattern: String,
    pub severity: Severity,
    pub category: String,
    pub description: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScannerConfig {
    #[serde(default = "default_scanner_enabled")]
    pub enabled: bool,
    /// Per-rule toggle. Key = rule id (e.g. "jwt", "header"), value = enabled.
    #[serde(default = "default_rule_toggles")]
    pub rules: HashMap<String, bool>,
    #[serde(default)]
    pub custom_rules: Vec<CustomRule>,
}

impl Default for ScannerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            rules: default_rule_toggles(),
            custom_rules: Vec::new(),
        }
    }
}

/// A read snapshot and compare-and-swap precondition for one session's settings.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScannerConfigSnapshot {
    pub session_id: Uuid,
    pub config_token: String,
    #[serde(flatten)]
    pub config: ScannerConfig,
}

impl ScannerConfigSnapshot {
    pub fn new(session_id: Uuid, config: ScannerConfig) -> Self {
        Self {
            session_id,
            config_token: scanner_config_token(session_id, &config),
            config,
        }
    }
}

pub fn scanner_config_token(session_id: Uuid, config: &ScannerConfig) -> String {
    // Value sorts object keys; custom-rule order remains significant. Binding the
    // content to the session prevents a copied token from authorizing another one.
    let value = serde_json::to_value(config).expect("scanner config is serializable");
    let bytes = serde_json::to_vec(&(session_id, value)).expect("scanner snapshot is serializable");
    let mut hash = Sha256::new();
    hash.update(b"sniper-scanner-config-v1\0");
    hash.update(bytes);
    format!("{:x}", hash.finalize())
}

pub fn validate_scanner_config(config: &ScannerConfig) -> Result<(), String> {
    let bytes =
        serde_json::to_vec(config).map_err(|_| "failed to measure scanner config".to_string())?;
    if bytes.len() > MAX_SCANNER_CONFIG_BYTES {
        return Err(format!(
            "scanner config cannot exceed {MAX_SCANNER_CONFIG_BYTES} stored bytes"
        ));
    }
    if config.custom_rules.len() > MAX_SCANNER_CUSTOM_RULES {
        return Err(format!(
            "scanner config cannot contain more than {MAX_SCANNER_CUSTOM_RULES} custom rules"
        ));
    }
    let mut ids = HashSet::new();
    for rule in &config.custom_rules {
        validate_custom_rule(rule)?;
        if !ids.insert(rule.id.trim()) {
            return Err(format!(
                "custom scanner rule {} id is duplicated",
                rule.id.trim()
            ));
        }
    }
    Ok(())
}

pub fn validate_custom_rule(rule: &CustomRule) -> Result<(), String> {
    for (label, value) in [
        ("id", &rule.id),
        ("name", &rule.name),
        ("target", &rule.target),
        ("header name", &rule.header_name),
        ("pattern", &rule.pattern),
        ("category", &rule.category),
        ("description", &rule.description),
    ] {
        if value.len() > MAX_SCANNER_FIELD_BYTES {
            return Err(format!(
                "custom scanner rule {label} cannot exceed {MAX_SCANNER_FIELD_BYTES} bytes"
            ));
        }
    }
    if rule.id.trim().is_empty() {
        return Err("custom scanner rule id is required".to_string());
    }
    if rule.name.trim().is_empty() {
        return Err(format!("custom scanner rule {} name is required", rule.id));
    }
    if rule.pattern.trim().is_empty() {
        return Err(format!(
            "custom scanner rule {} pattern is required",
            rule.id
        ));
    }
    if !matches!(
        rule.target.as_str(),
        "response_body" | "response_header" | "request_header"
    ) {
        return Err(format!(
            "custom scanner rule {} has invalid target",
            rule.id
        ));
    }
    // Regex's diagnostic includes the source pattern. Keep it out of API errors,
    // since patterns can contain private captured values.
    Regex::new(&rule.pattern)
        .map_err(|_| format!("custom scanner rule {} has invalid regex", rule.id))?;
    Ok(())
}

pub fn sanitize_scanner_config(mut config: ScannerConfig) -> ScannerConfig {
    let mut seen_rule_ids = HashSet::new();
    config.custom_rules = config
        .custom_rules
        .into_iter()
        .filter(|rule| valid_restored_custom_rule(rule, &mut seen_rule_ids))
        .take(MAX_SCANNER_CUSTOM_RULES)
        .collect();
    while serde_json::to_vec(&config)
        .map(|bytes| bytes.len() > MAX_SCANNER_CONFIG_BYTES)
        .unwrap_or(true)
    {
        if config.custom_rules.pop().is_none() {
            config = ScannerConfig::default();
            break;
        }
    }
    config
}

fn valid_restored_custom_rule(rule: &CustomRule, seen_rule_ids: &mut HashSet<String>) -> bool {
    if rule.id.len() > MAX_SCANNER_FIELD_BYTES
        || rule.name.len() > MAX_SCANNER_FIELD_BYTES
        || rule.target.len() > MAX_SCANNER_FIELD_BYTES
        || rule.header_name.len() > MAX_SCANNER_FIELD_BYTES
        || rule.pattern.len() > MAX_SCANNER_FIELD_BYTES
        || rule.category.len() > MAX_SCANNER_FIELD_BYTES
        || rule.description.len() > MAX_SCANNER_FIELD_BYTES
    {
        return false;
    }
    let id = rule.id.trim();
    if id.is_empty() || !seen_rule_ids.insert(id.to_string()) {
        return false;
    }
    if rule.name.trim().is_empty() || rule.pattern.trim().is_empty() {
        return false;
    }
    if !matches!(
        rule.target.as_str(),
        "response_body" | "response_header" | "request_header"
    ) {
        return false;
    }
    Regex::new(&rule.pattern).is_ok()
}

fn default_scanner_enabled() -> bool {
    true
}

fn default_rule_toggles() -> HashMap<String, bool> {
    let mut rules = HashMap::new();
    for &(id, _) in BUILTIN_RULES {
        rules.insert(id.to_string(), true);
    }
    rules
}

impl ScannerConfig {
    pub fn is_rule_enabled(&self, rule_id: &str) -> bool {
        self.enabled && *self.rules.get(rule_id).unwrap_or(&true)
    }
}

// ── Finding model ──

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScannerFinding {
    pub id: Uuid,
    pub record_id: Uuid,
    pub found_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rule_id: String,
    pub severity: Severity,
    pub category: String,
    pub title: String,
    pub detail: String,
    pub evidence: String,
    /// The record's scheme, which says whether the host's port is the default.
    /// Empty on findings saved before it was kept.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scheme: String,
    pub host: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<FindingLocation>,
    /// How it is looked at again. The agent gives it, and a rule has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<FindingCheck>,
    /// The Sequence that led to it, in place of `check`, for one that needs the
    /// requests before its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<FindingSteps>,
    /// The person has put it away. It stays in the store, so that the next scan
    /// does not list its issue again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// Where else the same document, key or token was seen.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_at: Vec<String>,
    /// Which passwords it is about, for its key alone: `ScannerStore::get`
    /// leaves it out.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub digest: String,
    /// What was changed of it by hand. The rest stays as it was found, since
    /// that tells the same one when it is found again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<FindingEdit>,
}

/// What a person or an agent put in place of what a finding says.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FindingEdit {
    /// Only one that was added has a title of somebody's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
    /// Beside what a rule says. One that was added has it as its detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A finding as it is read: as it is now, and as it was found where that is not
/// the same.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadFinding {
    #[serde(flatten)]
    pub finding: ScannerFinding,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<FindingEdit>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FindingSummary {
    pub id: Uuid,
    pub record_id: Uuid,
    pub found_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rule_id: String,
    pub severity: Severity,
    pub category: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scheme: String,
    pub host: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<FindingLocation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_at: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FindingLocation {
    pub side: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub section: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

impl ScannerFinding {
    /// A rescan sends nothing and asks nobody, so it cannot find again what an
    /// Active Scan or the agent found.
    pub fn outlives_rescan(&self) -> bool {
        [crate::templates::ACTIVE_RULE_PREFIX, AGENT_RULE_PREFIX]
            .iter()
            .any(|prefix| self.rule_id.starts_with(prefix))
    }

    /// Whether the person or an agent wrote it, and no rule or check of Sniper.
    pub fn is_added(&self) -> bool {
        self.rule_id.starts_with(AGENT_RULE_PREFIX)
            && [AGENT_CATEGORY, YOU].contains(&&*self.category)
    }

    pub fn title_now(&self) -> &str {
        let edited = self.edit.as_ref().and_then(|it| it.title.as_deref());
        edited.unwrap_or(&self.title)
    }

    pub fn severity_now(&self) -> &Severity {
        let edited = self.edit.as_ref().and_then(|it| it.severity.as_ref());
        edited.unwrap_or(&self.severity)
    }

    /// What its detail says now, and the note beside that.
    pub fn detail_now(&self) -> (&str, &str) {
        let note = self.edit.as_ref().and_then(|it| it.note.as_deref());
        match note {
            Some(note) if self.is_added() => (note, ""),
            _ => (&self.detail, note.unwrap_or_default()),
        }
    }

    pub fn read(mut self) -> ReadFinding {
        let Some(edit) = self.edit.clone() else {
            return ReadFinding {
                finding: self,
                note: String::new(),
                original: None,
            };
        };
        let (detail, note) = self.detail_now();
        let (detail, note) = (detail.to_string(), note.to_string());
        let (title, severity) = (self.title_now().to_string(), self.severity_now().clone());
        let title = std::mem::replace(&mut self.title, title);
        let severity = std::mem::replace(&mut self.severity, severity);
        let detail = std::mem::replace(&mut self.detail, detail);
        self.edit = None;
        let original = FindingEdit {
            title: edit.title.map(|_| title),
            severity: edit.severity.map(|_| severity),
            note: edit.note.filter(|_| self.is_added()).map(|_| detail),
        };
        ReadFinding {
            finding: self,
            note,
            original: Some(original).filter(|it| *it != FindingEdit::default()),
        }
    }

    /// Its edit once `change` is made too. What is said as it was found is none.
    pub(crate) fn edit_with(&self, change: FindingEdit) -> Result<Option<FindingEdit>, String> {
        let mut edit = self.edit.clone().unwrap_or_default();
        let trimmed = |text: Option<String>| text.map(|it| it.trim().to_string());
        let (title, note) = (trimmed(change.title), trimmed(change.note));
        if [&title, &note]
            .into_iter()
            .flatten()
            .any(|text| text.len() > MAX_SCANNER_FIELD_BYTES)
        {
            return Err("A text is too long.".to_string());
        }
        if let Some(title) = title {
            if !self.is_added() {
                return Err("The title of a rule stays. Change the severity or the note.".into());
            }
            if title.is_empty() {
                return Err("The title is empty.".to_string());
            }
            edit.title = Some(title).filter(|it| *it != self.title);
        }
        if let Some(severity) = change.severity {
            edit.severity = Some(severity).filter(|it| *it != self.severity);
        }
        if let Some(note) = note {
            let found = if self.is_added() { &*self.detail } else { "" };
            edit.note = Some(note).filter(|it| it != found);
        }
        Ok(Some(edit).filter(|it| *it != FindingEdit::default()))
    }

    /// What of its edit holds for `newer`, the same one as it was found since. A
    /// severity was set in view of the one that it had, and what somebody has just
    /// written has no older words over it.
    fn edit_for(&self, newer: &ScannerFinding) -> Option<FindingEdit> {
        let mut edit = self.edit.clone().filter(|_| !newer.is_added())?;
        if newer.severity != self.severity {
            edit.severity = None;
        }
        Some(edit).filter(|it| *it != FindingEdit::default())
    }

    /// Whether a check of Sniper wrote it that sends what the passive scan can see.
    pub(crate) fn is_of_a_check(&self) -> bool {
        [INPUTS, OTHER_SITE, TOKEN].contains(&&*self.category)
    }

    /// What the agent reads in place of the evidence. No name tells a password
    /// in a line of code or of a log.
    pub fn kind_of_text(&self) -> Option<&str> {
        let evidence = &self.evidence;
        match self.title.as_str() {
            _ if !self.rule_id.is_empty() => None,
            "SQL query in HTML comment" => Some("SQL"),
            "Server-side code in HTML comment" => Some("code of a server"),
            "Log file exposed" if evidence.contains("] PHP ") => Some("log of PHP"),
            "Log file exposed" if evidence.contains("] \"") => Some("access log"),
            "Log file exposed" => Some("log of an app or a server"),
            title => title.strip_suffix(" source code in response"),
        }
    }

    /// Where the finding is, as `also_at` has it: the host, and for a document
    /// and a password its path.
    fn address(&self) -> String {
        let host = crate::store::host_without_default_port(&self.host, &self.scheme);
        let path = match self.title.as_str() {
            API_DESCRIPTION => plain_path(&self.path),
            title if PASSWORDS_BY_NAME.contains(&title) => plain_path(&self.path),
            _ => String::new(),
        };
        format!("{}{path}", host.to_ascii_lowercase())
    }

    /// Adds the addresses of `other`, which has the same cause. False when it
    /// has none that is new, or there are enough.
    fn seen_also_at(&mut self, other: &ScannerFinding) -> bool {
        let (own, before) = (self.address(), self.also_at.len());
        for address in std::iter::once(&other.address()).chain(&other.also_at) {
            if self.also_at.len() < MAX_ADDRESSES
                && *address != own
                && !self.also_at.contains(address)
            {
                self.also_at.push(address.clone());
            }
        }
        self.also_at.len() > before
    }

    pub fn summary(&self) -> FindingSummary {
        FindingSummary {
            id: self.id,
            record_id: self.record_id,
            found_at: self.found_at,
            rule_id: self.rule_id.clone(),
            severity: self.severity_now().clone(),
            category: self.category.clone(),
            title: self.title_now().to_string(),
            scheme: self.scheme.clone(),
            host: self.host.clone(),
            path: self.path.clone(),
            location: self.location.clone(),
            also_at: self.also_at.clone(),
        }
    }
}

// ── Finding store ──

pub struct ScannerStore {
    max_entries: usize,
    entries: RwLock<VecDeque<ScannerFinding>>,
    events: broadcast::Sender<FindingSummary>,
    config: RwLock<ScannerConfig>,
    /// Each issue that is listed, and the request its finding points at.
    seen: RwLock<HashMap<FindingDedupKey, Uuid>>,
    clear_generation: AtomicU64,
    cleared_through: AtomicU64,
    revision: AtomicU64,
    rescanning: AtomicBool,
    /// Whose JWTs were tried with the known secrets.
    pub(crate) jwt_secrets: jwt_secrets::Tried,
}

/// A number no list of findings had before, not even in an earlier run: a
/// window that is still open compares the new list with the one it has.
fn next_revision() -> u64 {
    static LAST: LazyLock<AtomicU64> =
        LazyLock::new(|| AtomicU64::new(chrono::Utc::now().timestamp_micros().max(0) as u64));
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

/// Held while a rescan runs; dropping it lets the next one start.
pub struct RescanSlot<'a>(&'a AtomicBool);

impl Drop for RescanSlot<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl ScannerStore {
    pub fn new(max_entries: usize) -> Self {
        let (events, _) = broadcast::channel(max_entries.clamp(64, MAX_SCANNER_BROADCAST_CAPACITY));
        Self {
            max_entries,
            entries: RwLock::new(VecDeque::new()),
            events,
            config: RwLock::new(ScannerConfig::default()),
            seen: RwLock::new(HashMap::new()),
            clear_generation: AtomicU64::new(0),
            cleared_through: AtomicU64::new(0),
            revision: AtomicU64::new(next_revision()),
            rescanning: AtomicBool::new(false),
            jwt_secrets: Default::default(),
        }
    }

    /// One rescan per session at a time.
    pub fn begin_rescan(&self) -> Option<RescanSlot<'_>> {
        (!self.rescanning.swap(true, Ordering::AcqRel)).then_some(RescanSlot(&self.rescanning))
    }

    /// Push a finding unless the same issue is already listed (see `finding_scope`).
    pub async fn push(&self, finding: ScannerFinding) -> bool {
        self.push_inner(finding, None).await
    }

    pub fn clear_generation(&self) -> u64 {
        self.clear_generation.load(Ordering::Acquire)
    }

    pub fn restore_clear_generation(&self, generation: u64) {
        self.clear_generation.store(generation, Ordering::Release);
    }

    /// The number of the last History row when the findings were cleared. A load
    /// does not scan the journal's rows up to it for findings that are missing.
    pub fn cleared_through(&self) -> u64 {
        self.cleared_through.load(Ordering::Acquire)
    }

    pub fn set_cleared_through(&self, row: u64) {
        self.cleared_through.store(row, Ordering::Release);
    }

    pub async fn push_if_generation(&self, finding: ScannerFinding, generation: u64) -> bool {
        self.push_inner(finding, Some(generation)).await
    }

    async fn push_inner(&self, finding: ScannerFinding, generation: Option<u64>) -> bool {
        let summary = finding.summary();
        let mut entries = self.entries.write().await;
        let mut seen = self.seen.write().await;
        let dedup_key = listed_key(&seen, &finding);
        if generation.is_some_and(|expected| self.clear_generation() != expected) {
            return false;
        }
        if seen.contains_key(&dedup_key) || has_its_most(entries.iter(), &finding) {
            return false; // duplicate — skip
        }
        seen.insert(dedup_key, finding.record_id);
        entries.push_front(finding);
        while entries.len() > self.max_entries {
            if let Some(evicted) = entries.pop_back() {
                seen.remove(&finding_dedup_key(&evicted));
            }
        }
        self.revision.store(next_revision(), Ordering::Relaxed);
        let _ = self.events.send(summary);
        true
    }

    /// Whether the same issue is listed, with a request that is still kept.
    /// Blocks.
    pub(crate) fn is_listed(
        &self,
        finding: &ScannerFinding,
        store: &crate::store::TransactionStore,
    ) -> bool {
        let seen = self.seen.blocking_read();
        let request = seen.get(&listed_key(&seen, finding)).copied();
        drop(seen);
        request.is_some_and(|request| store.holds(request))
    }

    /// The request that the listed finding of the same issue points at.
    pub async fn listed_request(&self, finding: &ScannerFinding) -> Option<Uuid> {
        let seen = self.seen.read().await;
        seen.get(&listed_key(&seen, finding)).copied()
    }

    /// The listed finding of the same issue.
    pub async fn listed_as(&self, finding: &ScannerFinding) -> Option<Uuid> {
        let key = finding_dedup_key(finding);
        let entries = self.entries.read().await;
        let listed = entries.iter().find(|it| finding_dedup_key(it) == key);
        listed.map(|it| it.id)
    }

    /// Notes on the listed finding of the same cause that `finding` is about
    /// another address. False when that says nothing new.
    pub async fn add_address(&self, finding: &ScannerFinding, generation: u64) -> bool {
        if !lists_addresses(finding) {
            return false;
        }
        let mut entries = self.entries.write().await;
        let seen = self.seen.read().await;
        let key = listed_key(&seen, finding);
        let Some(listed) = seen.get(&key).copied() else {
            return false;
        };
        let added = self.clear_generation() == generation
            && entries
                .iter_mut()
                .find(|it| it.record_id == listed && finding_dedup_key(it) == key)
                .is_some_and(|it| it.seen_also_at(finding));
        if added {
            self.revision.store(next_revision(), Ordering::Relaxed);
        }
        added
    }

    /// Puts `finding` in the place of the listed one of the same issue, whose
    /// request `gone` is no longer kept, and returns the ID it stays under.
    /// It goes to the front with its own time, as what was just found: a rescan
    /// under way keeps it by that.
    pub async fn replace_listed(
        &self,
        mut finding: ScannerFinding,
        gone: Uuid,
        generation: u64,
    ) -> Option<Uuid> {
        let mut entries = self.entries.write().await;
        let mut seen = self.seen.write().await;
        if self.clear_generation() != generation {
            return None;
        }
        let dedup_key = listed_key(&seen, &finding);
        let index = entries.iter().position(|listed| {
            listed.record_id == gone && finding_dedup_key(listed) == dedup_key
        })?;
        let listed = entries.remove(index)?;
        (finding.id, finding.hidden) = (listed.id, listed.hidden);
        finding.edit = listed.edit_for(&finding);
        finding.seen_also_at(&listed);
        let id = finding.id;
        seen.remove(&dedup_key);
        seen.insert(finding_dedup_key(&finding), finding.record_id);
        entries.push_front(finding);
        self.revision.store(next_revision(), Ordering::Relaxed);
        Some(id)
    }

    pub async fn list(&self, limit: Option<usize>) -> Vec<FindingSummary> {
        self.summaries(limit, false).await
    }

    /// What the person has put away.
    pub async fn list_hidden(&self, limit: Option<usize>) -> Vec<FindingSummary> {
        self.summaries(limit, true).await
    }

    async fn summaries(&self, limit: Option<usize>, hidden: bool) -> Vec<FindingSummary> {
        let entries = self.entries.read().await;
        entries
            .iter()
            .filter(|finding| finding.hidden == hidden)
            .take(limit.unwrap_or(self.max_entries).min(self.max_entries))
            .map(ScannerFinding::summary)
            .collect()
    }

    /// Hides findings or shows them again, and returns those that changed.
    pub async fn set_hidden(&self, ids: &[Uuid], hidden: bool) -> Vec<Uuid> {
        let mut entries = self.entries.write().await;
        let changed: Vec<Uuid> = entries
            .iter_mut()
            .filter(|finding| finding.hidden != hidden && ids.contains(&finding.id))
            .map(|finding| {
                finding.hidden = hidden;
                finding.id
            })
            .collect();
        self.revision.store(next_revision(), Ordering::Relaxed);
        changed
    }

    /// Puts `edit` in the place of the one that a finding has. False when the
    /// finding is gone.
    pub async fn set_edit(&self, id: Uuid, edit: Option<FindingEdit>) -> bool {
        let mut entries = self.entries.write().await;
        let Some(finding) = entries.iter_mut().find(|it| it.id == id) else {
            return false;
        };
        finding.edit = edit;
        self.revision.store(next_revision(), Ordering::Relaxed);
        true
    }

    pub async fn get(&self, id: Uuid) -> Option<ScannerFinding> {
        let entries = self.entries.read().await;
        let mut finding = entries.iter().find(|f| f.id == id).cloned();
        if let Some(finding) = &mut finding {
            finding.digest.clear();
        }
        finding
    }

    /// Keeps what a check of `finding` has shown. False when the finding is gone
    /// or is about another request now.
    pub async fn set_checked(&self, finding: &ScannerFinding, checked: Checked) -> bool {
        let mut entries = self.entries.write().await;
        let mut listed = entries.iter_mut();
        let listed = listed.find(|it| it.id == finding.id && it.record_id == finding.record_id);
        match listed.map(|it| (&mut it.check, &mut it.steps)) {
            Some((_, Some(steps))) => steps.last = Some(checked),
            Some((Some(check), _)) => {
                check.was_there |= checked.each_time || checked.result == Outcome::Gone;
                check.last = Some(checked);
            }
            _ => return false,
        }
        self.revision.store(next_revision(), Ordering::Relaxed);
        true
    }

    /// The requests that the findings with a check are sent and compared by, those of
    /// the steps before one, and those of the findings that a person or an agent added: no rescan finds one
    /// of these again.
    pub async fn needed_requests(&self) -> HashSet<Uuid> {
        let entries = self.entries.read().await;
        let needed =
            |it: &&ScannerFinding| it.check.is_some() || it.rule_id.starts_with(AGENT_RULE_PREFIX);
        let requests = |it: &ScannerFinding| {
            let checked = it.check.iter().flat_map(|check| check.requests());
            let steps = it.steps.iter().flat_map(|steps| steps.requests());
            std::iter::once(it.record_id)
                .chain(checked)
                .chain(steps)
                .collect::<Vec<_>>()
        };
        entries.iter().filter(needed).flat_map(requests).collect()
    }

    /// Each record's most severe finding, which is what HTTP history tints it by.
    pub async fn worst_severity_by_record(&self) -> HashMap<Uuid, Severity> {
        let entries = self.entries.read().await;
        let mut worst: HashMap<Uuid, Severity> = HashMap::new();
        for finding in entries.iter().filter(|finding| !finding.hidden) {
            worst
                .entry(finding.record_id)
                .and_modify(|severity| {
                    if finding.severity_now() > severity {
                        *severity = finding.severity_now().clone();
                    }
                })
                .or_insert_with(|| finding.severity_now().clone());
        }
        worst
    }

    pub async fn clear(&self) {
        let mut entries = self.entries.write().await;
        let mut seen = self.seen.write().await;
        self.clear_generation.fetch_add(1, Ordering::AcqRel);
        self.revision.store(next_revision(), Ordering::Relaxed);
        entries.clear();
        seen.clear();
    }

    pub async fn replace_all(&self, findings: Vec<ScannerFinding>) {
        let mut entries = self.entries.write().await;
        let mut seen = self.seen.write().await;
        self.revision.store(next_revision(), Ordering::Relaxed);
        entries.clear();
        seen.clear();
        for finding in distinct_findings(findings)
            .into_iter()
            .take(self.max_entries)
        {
            seen.insert(finding_dedup_key(&finding), finding.record_id);
            entries.push_back(finding);
        }
    }

    pub async fn count(&self) -> usize {
        self.count_and_revision().await.0
    }

    pub async fn hidden_count(&self) -> usize {
        let entries = self.entries.read().await;
        entries.iter().filter(|finding| finding.hidden).count()
    }

    /// The count, and a number that changes whenever the list does.
    pub async fn count_and_revision(&self) -> (usize, u64) {
        let entries = self.entries.read().await;
        let count = entries.iter().filter(|finding| !finding.hidden).count();
        (count, self.revision.load(Ordering::Relaxed))
    }

    pub async fn severe_count(&self) -> usize {
        let entries = self.entries.read().await;
        entries
            .iter()
            .filter(|finding| {
                !finding.hidden
                    && matches!(finding.severity_now(), Severity::Critical | Severity::High)
            })
            .count()
    }

    /// The request of each finding that a rescan makes again from that request.
    pub async fn rescannable_requests(&self) -> Vec<Uuid> {
        let entries = self.entries.read().await;
        entries
            .iter()
            .filter(|finding| !finding.hidden && !finding.outlives_rescan())
            .map(|finding| finding.record_id)
            .collect()
    }

    /// How many findings a rescan makes again without what was changed in them.
    pub async fn edited_count(&self) -> usize {
        let entries = self.entries.read().await;
        let is_lost =
            |it: &&ScannerFinding| it.edit.is_some() && !it.hidden && !it.outlives_rescan();
        entries.iter().filter(is_lost).count()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<FindingSummary> {
        self.events.subscribe()
    }

    pub async fn get_config(&self) -> ScannerConfig {
        self.config.read().await.clone()
    }

    pub async fn update_config(&self, new_config: ScannerConfig) {
        *self.config.write().await = sanitize_scanner_config(new_config);
    }

    /// Create a store pre-populated with persisted findings.
    pub fn from_findings(max_entries: usize, findings: Vec<ScannerFinding>) -> Self {
        Self::from_findings_with_config(max_entries, findings, ScannerConfig::default())
    }

    pub fn from_findings_with_config(
        max_entries: usize,
        findings: Vec<ScannerFinding>,
        config: ScannerConfig,
    ) -> Self {
        let (events, _) = broadcast::channel(max_entries.clamp(64, MAX_SCANNER_BROADCAST_CAPACITY));
        let findings: Vec<_> = distinct_findings(findings)
            .into_iter()
            .take(max_entries)
            .collect();
        let seen = findings
            .iter()
            .map(|finding| (finding_dedup_key(finding), finding.record_id))
            .collect();
        Self {
            max_entries,
            entries: RwLock::new(VecDeque::from(findings)),
            events,
            config: RwLock::new(sanitize_scanner_config(config)),
            seen: RwLock::new(seen),
            clear_generation: AtomicU64::new(0),
            cleared_through: AtomicU64::new(0),
            revision: AtomicU64::new(next_revision()),
            rescanning: AtomicBool::new(false),
            jwt_secrets: Default::default(),
        }
    }

    /// Take a snapshot of all findings for persistence.
    pub async fn snapshot(&self, limit: Option<usize>) -> Vec<ScannerFinding> {
        let entries = self.entries.read().await;
        entries
            .iter()
            .take(limit.unwrap_or(self.max_entries).min(self.max_entries))
            .cloned()
            .collect()
    }

    /// What the checks found that the passive scan can see too. The live scan asks
    /// for it, and a list can have 20,000 findings, too many to copy for a row.
    pub(crate) async fn of_checks(&self) -> Vec<ScannerFinding> {
        let entries = self.entries.read().await;
        let its = entries.iter().filter(|it| it.is_of_a_check());
        its.cloned().collect()
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct FindingDedupKey {
    host: String,
    rule_id: String,
    category: String,
    title: String,
    scope: String,
}

const API_DESCRIPTION: &str = "Swagger/OpenAPI spec exposed";
const INTERNAL_IP: &str = "Internal IP address detected in response";
const EMAIL_ADDRESS: &str = "Email address in response";
const API_KEY_PATTERN: &str = "API Key/Secret pattern detected in response";
const TOKEN_PATTERN: &str = "Secret/Token pattern detected in response";
/// Its evidence has the password, so each is a finding of its own.
const PASSWORD: &str = "Password detected in response";
/// Findings of a password whose evidence is the name before it alone. Its digest
/// tells it from another one.
const PASSWORDS_BY_NAME: &[&str] = &[
    credentials::IN_XML,
    credentials::IN_A_TABLE,
    credentials::IN_A_SETTING,
    credentials::IN_A_FORM,
    credentials::OF_A_COMMAND,
    credentials::IN_BASE64,
    credentials::IN_A_MAP,
];

/// Whether the finding is about one thing that a site's hosts share: a token
/// goes to each of them in a cookie, a script with a key in it is served by
/// two, and an API is described by its test host as well. What a proxy or a
/// framework adds to each answer, or leaves out, is one line of a configuration.
fn is_one_cause_for_a_site(finding: &ScannerFinding) -> bool {
    finding.rule_id.is_empty()
        && match (finding.category.as_str(), finding.title.as_str()) {
            (
                "disclosure",
                INTERNAL_IP | API_KEY_PATTERN | leaks::TEMPORARY_AWS_KEY | leaks::RESIDENT_NUMBER,
            ) => false,
            ("disclosure", title) if PASSWORDS_BY_NAME.contains(&title) => false,
            ("disclosure" | "jwt" | "header" | "cookie", _) | ("info", API_DESCRIPTION) => true,
            ("server", title) => title.ends_with("version disclosure"),
            (returned_input::CATEGORY, title) => script_flows::TITLES.contains(&title),
            ("misconfig", title) => {
                title.starts_with("CSP allows ") || title.starts_with("Missing Cache-Control")
            }
            _ => false,
        }
}

/// Whether the finding says where else the same was seen.
fn lists_addresses(finding: &ScannerFinding) -> bool {
    is_one_cause_for_a_site(finding) || !finding.digest.is_empty()
}

/// Whether an address has as many findings of this title as it gets. What it
/// answers can have another password each time.
fn has_its_most<'a>(
    listed: impl Iterator<Item = &'a ScannerFinding>,
    finding: &ScannerFinding,
) -> bool {
    let place = |it: &ScannerFinding| (it.host.clone(), plain_path(&it.path));
    let is_one = |it: &&ScannerFinding| it.title == finding.title && place(it) == place(finding);
    let can_be_another = !finding.digest.is_empty() || finding.title == PASSWORD;
    can_be_another && listed.filter(is_one).nth(2).is_some()
}

/// Tells the passwords of an answer from others without a word of them. Each
/// session has another one for the same password.
fn digest(session: Uuid, text: &str) -> String {
    let digest = Sha256::new_with_prefix(session)
        .chain_update(text)
        .finalize();
    digest[..8].iter().map(|it| format!("{it:02x}")).collect()
}

/// A path as a server reads it: decoded, without parameters of a segment, `.`,
/// `..` and empty segments. A person tries `//admin`, `/%61dmin` and `/x/../admin`,
/// and each reaches the same endpoint.
fn plain_path(path: &str) -> String {
    let path = percent_decode(path.split(['?', '#']).next().unwrap_or(""));
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment.split(';').next().unwrap_or("") {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            segment => segments.push(segment),
        }
    }
    format!("/{}", segments.join("/"))
}

fn finding_dedup_key(finding: &ScannerFinding) -> FindingDedupKey {
    // A finding saved before it kept its scheme has none, and keeps its host as
    // it is until a rescan.
    let host = crate::store::host_without_default_port(&finding.host, &finding.scheme)
        .to_ascii_lowercase();
    FindingDedupKey {
        host: match is_one_cause_for_a_site(finding) {
            true => site_of(crate::scope::host_without_port(&host)).to_string(),
            false => host,
        },
        rule_id: finding.rule_id.clone(),
        category: finding.category.clone(),
        // The same password in a form and in a setting is one, and in a source
        // map it is worth less.
        title: match finding.digest.is_empty() {
            true => finding.title.clone(),
            false => format!("{:?}", finding.severity),
        },
        scope: finding_scope(finding),
    }
}

/// In the evidence of a private key, on a line of its own behind its first
/// letters: what tells it from others. Those letters say what kind of key it
/// is, and most keys of a kind have the same.
const KEY_DIGEST: &str = "\nsha256:";

/// The digest of the private key that `body` has at `span`, however its lines
/// are broken there. Nothing for what is no such key, or has no end.
fn key_digest(body: &str, span: std::ops::Range<usize>) -> String {
    let Some(key) = body[span.start..].strip_prefix("-----BEGIN ") else {
        return String::new();
    };
    let mut parts = key.splitn(3, "-----").skip(1);
    let (Some(key), Some(_)) = (parts.next(), parts.next()) else {
        return String::new();
    };
    let mut key = key.replace("\\n", "").replace("\\r", "").into_bytes();
    key.retain(|byte| is_base64_char(*byte));
    let digest = Sha256::digest(&key);
    let digest = digest[..4].iter().map(|byte| format!("{byte:02x}"));
    KEY_DIGEST.to_string() + &digest.collect::<String>()
}

/// The key that `seen` has the issue of `finding` under. An earlier version saved
/// a private key by its first letters alone, and a password by its name. Such a
/// one stands for each key that begins with them, or what a person hid would
/// come back.
fn listed_key<T>(seen: &HashMap<FindingDedupKey, T>, finding: &ScannerFinding) -> FindingDedupKey {
    let mut key = finding_dedup_key(finding);
    if let Some((letters, _)) = finding.evidence.rsplit_once(KEY_DIGEST) {
        let digest = std::mem::replace(&mut key.scope, letters.to_string());
        if !seen.contains_key(&key) {
            key.scope = digest;
        }
    } else if !finding.digest.is_empty() && !seen.contains_key(&key) {
        let mut earlier = finding.clone();
        earlier.digest.clear();
        let earlier = finding_dedup_key(&earlier);
        if seen.contains_key(&earlier) {
            return earlier;
        }
    } else if finding.title == ALG_NONE && finding.detail.ends_with(IN_A_TEXT) {
        // An earlier version saved this one as High.
        let scope = std::mem::replace(&mut key.scope, finding.evidence.clone());
        if !seen.contains_key(&key) {
            key.scope = scope;
        }
    }
    key
}

/// One finding per issue, not per request. A missing header or a cookie's
/// flags belong to the site; an open redirect, an error page, an exposed
/// document or endpoint, or a caching policy to one endpoint, with ID segments
/// grouped as the map groups them; a secret, a token, an address, a version
/// banner, a CORS policy or a comment to its own value. Each request used to
/// add a finding, on every path the host served.
fn finding_scope(finding: &ScannerFinding) -> String {
    let endpoint = || {
        let path = plain_path(&finding.path);
        crate::service_map::path_group(&path).unwrap_or(path)
    };
    // A scan's evidence can be a random value it sent and saw reflected; the
    // template and the endpoint it matched are the issue. An agent quotes
    // another part of the response each time.
    if finding.outlives_rescan() {
        return endpoint();
    }
    if !finding.digest.is_empty() {
        return finding.digest.clone();
    }
    if !finding.rule_id.is_empty() {
        return finding.evidence.clone();
    }
    match (finding.category.as_str(), finding.title.as_str()) {
        // Each page of a list has other values.
        (
            "disclosure",
            INTERNAL_IP
            | API_KEY_PATTERN
            | leaks::TEMPORARY_AWS_KEY
            | leaks::RESIDENT_NUMBER
            | credentials::PASSWORD_HASH
            | credentials::ONE_TIME,
        )
        | ("info", EMAIL_ADDRESS) => endpoint(),
        // Each answer signs another link.
        ("disclosure", title) if signed::TITLES.contains(&title) => endpoint(),
        // As an earlier version saved it. Its detail names the file in the map too.
        ("disclosure", credentials::IN_A_MAP) => format!("{}\n{}", endpoint(), finding.detail),
        ("disclosure", title) if PASSWORDS_BY_NAME.contains(&title) => {
            format!("{}\n{}", endpoint(), finding.evidence)
        }
        // Each sign-in makes another token; its detail names the claims.
        ("jwt", NO_EXPIRATION | leaks::SECRET_CLAIM) => finding.detail.clone(),
        // One that was sent must not hide that the server gives it out.
        ("jwt", ALG_NONE) if finding.severity == Severity::Low => {
            format!("sent\n{}", finding.evidence)
        }
        // Nor the sample of a page that an API gives the same one out.
        ("disclosure", PASSWORD) if finding.severity == Severity::Low => {
            format!("sample\n{}", finding.evidence)
        }
        ("disclosure" | "jwt", _) => match finding.evidence.rsplit_once(KEY_DIGEST) {
            Some((_, digest)) => digest.to_string(),
            None => finding.evidence.clone(),
        },
        // Its detail names the API and a path of it. The title alone can be the
        // framework's own.
        ("info", API_DESCRIPTION) => finding.detail.clone(),
        // A host may run more than one stack, one behind each path; a CORS
        // policy may trust more than one origin, and a site may leave more
        // than one comment.
        ("server", title) if title.ends_with("version disclosure") => finding.evidence.clone(),
        ("cors", _) | ("auth", sent_links::TITLE | sign_in_flow::CODE_SENT) => {
            finding.evidence.clone()
        }
        ("info", title) if title.starts_with("HTML comment") || is_comment_finding(title) => {
            finding.evidence.clone()
        }
        // The page for a path the server does not have is one page, whichever
        // path was asked: a stack trace in it is the host's.
        ("error", title) if not_found_stack_trace(title, &finding.detail) => String::new(),
        // One handler writes them all.
        ("error", "Internal server error detail in error response") => String::new(),
        ("error", title) if debug_pages::is_of_the_host(title) => String::new(),
        // Each file of a repository says the same: all of it is there.
        ("info", served::REPOSITORY | served::PACKAGES) => String::new(),
        // One host signs people in to many apps.
        ("auth", title) if sign_in_flow::TITLES.contains(&title) => finding.evidence.clone(),
        ("auth", served::COUNTED | served::SHARED_CACHE | served::AS_A_SCRIPT) => endpoint(),
        // A SQL error or a stack trace on `/search` and on `/login` are two leads.
        ("error", _) => endpoint(),
        // One script stands in every page of an app.
        (returned_input::CATEGORY, title) if script_flows::TITLES.contains(&title) => {
            finding.evidence.clone()
        }
        ("auth", OPEN_REDIRECT) | (returned_input::CATEGORY, _) => endpoint(),
        // A public policy is an endpoint's own mistake. A missing one is the
        // host's, as a missing security header is: an API has hundreds of
        // endpoints and one cache policy.
        ("misconfig", title) if title.starts_with("Cache-Control: public") => endpoint(),
        // Source code, and a file of the system.
        ("info", title) if title.ends_with(" in response") => endpoint(),
        ("info", title) if ENDPOINT_INFO_TITLES.contains(&title) => endpoint(),
        // A page the map names as exposed is at its path; what it names from a
        // header or a cookie is on every answer of the host.
        ("info", title) if title.ends_with(" exposed") && !title.ends_with("header exposed") => {
            endpoint()
        }
        _ => String::new(),
    }
}

/// Whether an error finding is a stack trace in a 404. The detail that
/// `check_error_messages` gives a finding begins with the status.
fn not_found_stack_trace(title: &str, detail: &str) -> bool {
    let title = title.to_ascii_lowercase();
    detail.starts_with("HTTP 404 ")
        && ["stack trace", "traceback", "java exception"]
            .iter()
            .any(|kind| title.contains(kind))
}

/// Information findings an endpoint gives away by answering, not the host.
const ENDPOINT_INFO_TITLES: &[&str] = &[
    "Directory listing enabled",
    "Git commit metadata exposed",
    "GraphQL introspection enabled",
    "GraphQL suggests the names of fields",
    "WSDL service definition exposed",
    "Database dump exposed",
    "Storage bucket listing exposed",
    served::OPEN_BUCKET,
    "Password hash file exposed",
    "Log file exposed",
];

/// Whether a rule found what can stand beside passwords that nobody tells for
/// one: a report of it has nothing of the body.
pub(crate) fn can_have_passwords(finding: &ScannerFinding) -> bool {
    finding.rule_id.is_empty()
        && (["disclosure", "error", "info"].contains(&finding.category.as_str())
            // A login for a test can stand beside the form.
            || finding.title.starts_with("Password form "))
}

/// Whether the rest of that answer is one of them too, whatever else is found in
/// it: a file, a secret, code of the server, or an error. An address stands in
/// any page.
pub(crate) fn is_of_all_of_an_answer(finding: &ScannerFinding) -> bool {
    let title = finding.title.as_str();
    can_have_passwords(finding)
        && ![INTERNAL_IP, EMAIL_ADDRESS].contains(&title)
        && (finding.category != "info"
            || title.ends_with(" exposed") && !title.ends_with("header exposed")
            || [" in response", " in HTML comment", " original source"]
                .iter()
                .any(|it| title.ends_with(it))
            || title.starts_with("Firebase database"))
}

/// Whether a finding is of a comment in a page: an include directive, or
/// the code or the query a comment holds. A comment in a shared template is
/// on every page of a site. It is one issue wherever it is seen, as a comment
/// the keyword rule reports is, so the finding's evidence is the comment and
/// nothing of the page after it.
fn is_comment_finding(title: &str) -> bool {
    title.ends_with("in HTML comment") || title == "Server-side include directive in response"
}

/// Scans retained records again with the current rules, for a session whose
/// findings came from older ones. Keeps the first finding of each issue in the
/// order the records come, oldest first, as live capture keeps the first it sees.
pub struct Rescan {
    rules: RescanRules,
    /// Each issue, and where in `findings` it is. None for one listed before.
    seen: HashMap<FindingDedupKey, Option<usize>>,
    findings: Vec<ScannerFinding>,
    scanned: HashSet<Uuid>,
    jwt_secrets: jwt_secrets::Tried,
    history: Option<std::sync::Arc<crate::store::TransactionStore>>,
    told: Retested,
}

/// What a rescan asks of a record by itself, so that several are looked at at
/// the same time.
#[derive(Clone)]
pub struct RescanRules {
    session: Uuid,
    config: ScannerConfig,
    templates: Option<RescanTemplates>,
    known: Option<std::sync::Arc<crate::vulndata::index::VulnIndex>>,
    scope: Option<(Vec<String>, Vec<String>)>,
}

/// The passive Nuclei templates a rescan runs, with the scope they apply to,
/// read once when it starts.
#[derive(Clone)]
pub struct RescanTemplates {
    pub set: std::sync::Arc<crate::templates::engine::PassiveSet>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

impl Rescan {
    pub fn new(config: ScannerConfig) -> Self {
        Self {
            rules: RescanRules {
                session: Uuid::nil(),
                config,
                templates: None,
                known: None,
                scope: None,
            },
            seen: HashMap::new(),
            findings: Vec::new(),
            scanned: HashSet::new(),
            jwt_secrets: Default::default(),
            history: None,
            told: Default::default(),
        }
    }

    /// Whose findings these are, see `scan_for_session`.
    pub fn for_session(mut self, session: Uuid) -> Self {
        self.rules.session = session;
        self
    }

    /// Leaves out the issues that `listed` has.
    pub fn beside(mut self, listed: &[ScannerFinding]) -> Self {
        self.seen
            .extend(listed.iter().map(|it| (finding_dedup_key(it), None)));
        self
    }

    pub fn with_templates(mut self, templates: Option<RescanTemplates>) -> Self {
        self.rules.templates = templates;
        self
    }

    /// The vulnerability data, read once when the rescan starts; None until
    /// it has loaded.
    pub fn with_known_vulnerabilities(
        mut self,
        index: Option<std::sync::Arc<crate::vulndata::index::VulnIndex>>,
    ) -> Self {
        self.rules.known = index;
        self
    }

    /// Where the records are from, for what only their neighbours can tell.
    pub fn with_history(
        mut self,
        history: Option<std::sync::Arc<crate::store::TransactionStore>>,
    ) -> Self {
        self.history = history;
        self
    }

    /// Leaves out what the checks say of their own requests.
    pub(crate) fn without(mut self, told: Retested) -> Self {
        self.told = told;
        self
    }

    /// What is in Scope and what is excluded from it.
    pub fn with_scope(mut self, scope: (Vec<String>, Vec<String>)) -> Self {
        self.rules.scope = Some(scope);
        self
    }

    pub fn rules(&self) -> RescanRules {
        self.rules.clone()
    }

    pub fn scan(&mut self, record: &TransactionRecord) {
        let found = self.rules.look(record);
        self.add(record, found);
    }
}

impl RescanRules {
    /// What a record shows by itself; None for one that is not to be scanned.
    pub fn look(&self, record: &TransactionRecord) -> Option<Vec<ScannerFinding>> {
        let own = match &self.scope {
            Some((include, exclude)) => record.is_not_of_the_target(include, exclude),
            None => record.is_a_browser_request(),
        };
        if own {
            return None;
        }
        // A rule that panics on one row must not end the rescan; that row just
        // gets no findings.
        let Ok(mut found) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scan_for_session(self.session, record, &self.config)
        })) else {
            return None;
        };
        if let Some(templates) = self.templates.as_ref().filter(|_| self.config.enabled) {
            if crate::templates::passive_applies(record, &templates.include, &templates.exclude) {
                if let Ok(more) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::templates::passive_findings(&templates.set, record)
                })) {
                    found.extend(more);
                }
            }
        }
        if let Some(index) = self.known.as_ref().filter(|_| {
            self.config
                .is_rule_enabled(crate::vulndata::findings::CATEGORY)
        }) {
            if let Ok(more) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::vulndata::findings::for_record(index, record)
            })) {
                found.extend(more);
            }
        }
        Some(found)
    }
}

impl Rescan {
    /// Takes what `RescanRules::look` found in a record, and looks for what
    /// depends on the records before it. They come here oldest first.
    pub fn add(&mut self, record: &TransactionRecord, found: Option<Vec<ScannerFinding>>) {
        self.scanned.insert(record.id);
        let Some(mut found) = found else {
            return;
        };
        let config = &self.rules.config;
        if config.is_rule_enabled("jwt") && jwt_secrets::may_have_a_token(record) {
            if let Ok(more) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.jwt_secrets.findings(record)
            })) {
                found.extend(more);
            }
        }
        if let Some(history) = (self.history.as_ref()).filter(|_| asks_history(record, config)) {
            let listed =
                |finding: &ScannerFinding| self.seen.contains_key(&finding_dedup_key(finding));
            if let Ok(more) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let scope = self.rules.scope.as_ref();
                let scope = scope.map_or((&[][..], &[][..]), |it| (&it.0, &it.1));
                find_in_history(history, record, config, scope, listed)
            })) {
                add_from_history(&mut found, more);
            }
        }
        if let Some((include, exclude)) =
            (self.rules.scope.as_ref()).filter(|_| config.is_rule_enabled("auth"))
        {
            if let Ok(more) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                sent_links::finding(record, include, exclude)
            })) {
                found.extend(more);
            }
        }
        self.told.leave_out(record, &mut found);
        for finding in found {
            let key = listed_key(&self.seen, &finding);
            match self.seen.entry(key) {
                Entry::Vacant(_) if has_its_most(self.findings.iter(), &finding) => {}
                Entry::Vacant(new) => {
                    new.insert(Some(self.findings.len()));
                    self.findings.push(finding);
                }
                Entry::Occupied(listed) => {
                    if let Some(at) = listed.get().filter(|_| lists_addresses(&finding)) {
                        self.findings[at].seen_also_at(&finding);
                    }
                }
            }
        }
    }

    /// The findings newest first, as the store lists them, and the records scanned.
    pub fn finish(self) -> (Vec<ScannerFinding>, HashSet<Uuid>) {
        let mut findings = self.findings;
        findings.reverse();
        (findings, self.scanned)
    }
}

/// Whether the rows before a record can tell something of it.
pub(crate) fn asks_history(record: &TransactionRecord, config: &ScannerConfig) -> bool {
    config.is_rule_enabled(returned_input::CATEGORY) && returned_input::may_come_back(record)
        || config.is_rule_enabled("jwt") && unsigned::may_be_accepted(record)
        || config.is_rule_enabled("auth") && sign_in_flow::may_take_a_code(record)
}

/// What they tell of one that `asks_history`, less what `listed` knows. Reads them
/// from the disk: not for the proxy's own threads.
pub(crate) fn find_in_history(
    store: &crate::store::TransactionStore,
    record: &TransactionRecord,
    config: &ScannerConfig,
    scope: (&[String], &[String]),
    listed: impl Fn(&ScannerFinding) -> bool,
) -> Vec<ScannerFinding> {
    let mut found = Vec::new();
    if config.is_rule_enabled(returned_input::CATEGORY) {
        found.extend(returned_input::findings(store, record, listed));
    }
    if config.is_rule_enabled("jwt") && unsigned::may_be_accepted(record) {
        found.extend(unsigned::finding(store, record));
    }
    if config.is_rule_enabled("auth") && sign_in_flow::may_take_a_code(record) {
        found.extend(sign_in_flow::code_sent(store, record, scope));
    }
    found
}

/// Adds that to what the record shows by itself.
pub(crate) fn add_from_history(found: &mut Vec<ScannerFinding>, more: Vec<ScannerFinding>) {
    // It says more of the same token.
    if more.iter().any(|it| it.category == "jwt") {
        found.retain(|it| it.title != ALG_NONE || it.severity != Severity::Low);
    }
    found.extend(more);
}

/// Keeps the first of each issue, newest first, as a store built before
/// findings were grouped by issue may hold one per request.
pub(crate) fn distinct_findings(findings: Vec<ScannerFinding>) -> Vec<ScannerFinding> {
    let mut seen = HashMap::new();
    let mut distinct: Vec<ScannerFinding> = Vec::new();
    // An answer has one finding about its error. A new version can give it
    // another title, and what the person put away must not come back with that.
    let is_an_error = |it: &ScannerFinding| it.category == "error" && it.rule_id.is_empty();
    let put_away: HashSet<Uuid> = findings
        .iter()
        .filter(|it| it.hidden && is_an_error(it))
        .map(|it| it.record_id)
        .collect();
    for finding in findings {
        if !finding.hidden && is_an_error(&finding) && put_away.contains(&finding.record_id) {
            continue;
        }
        let key = listed_key(&seen, &finding);
        // A private key of an earlier version that was found again.
        let is_found_again = |it: &ScannerFinding| {
            let rest = it.evidence.strip_prefix(&finding.evidence);
            rest.is_some_and(|rest| rest.starts_with(KEY_DIGEST))
                && finding_dedup_key(it).host == key.host
        };
        if finding.evidence.starts_with("-----BEGIN ") && distinct.iter().any(is_found_again) {
            continue;
        }
        match seen.entry(key) {
            Entry::Vacant(new) => {
                new.insert(distinct.len());
                distinct.push(finding);
            }
            Entry::Occupied(first) => {
                let first = &mut distinct[*first.get()];
                // A rescan has what was edited first, then as it is found today.
                if first.edit.is_some() && finding.edit.is_none() {
                    let edited = std::mem::replace(first, finding);
                    (first.id, first.hidden) = (edited.id, edited.hidden);
                    first.edit = edited.edit_for(first);
                    if lists_addresses(&edited) {
                        first.seen_also_at(&edited);
                    }
                    continue;
                }
                // An earlier version listed it for each host: what the person
                // put away on one of them must not come back with another.
                first.hidden |= finding.hidden;
                if first.edit.is_none() {
                    first.edit = finding.edit_for(first);
                }
                if lists_addresses(&finding) {
                    first.seen_also_at(&finding);
                }
            }
        }
    }
    distinct
}

// ── Scanner engine ──

/// Returns true when the message body is binary (base64-encoded).
/// Binary bodies (images, fonts, wasm, etc.) should be skipped by pattern-matching
/// rules because regex hits on raw base64 are almost always false positives.
fn is_binary_body(msg: &MessageRecord) -> bool {
    msg.body_encoding == BodyEncoding::Base64
}

/// Whether a type, in lowercase and without its parameters, is one of text.
pub(crate) fn is_text_mime(essence: &str) -> bool {
    (essence.starts_with("text/")
        || essence.ends_with("/xml")
        || essence.ends_with("+xml")
        || essence.contains("json")
        || essence.contains("javascript"))
        && !crate::model::is_binary_body_content_type(Some(essence))
}

/// A text answer that is kept as Base64 because it is not UTF-8, such as a
/// page in EUC-KR, as text in its charset, or read lossily when it has a NUL.
/// None for a body that is UTF-8 already, for one whose type is not text (an
/// image, a download, an Office file, gRPC's framed JSON), and for one that is
/// still compressed.
fn non_utf8_text_response(response: &MessageRecord) -> Option<MessageRecord> {
    if response.body_encoding != BodyEncoding::Base64 {
        return None;
    }
    if response.is_still_compressed() || !is_text_mime(&response_mime_essence(response)) {
        return None;
    }
    let mut text = response.clone();
    text.body_preview = response.text_or_bytes().into_owned();
    text.body_encoding = BodyEncoding::Utf8;
    Some(text)
}

/// Returns true if the regex match appears to be embedded inside a larger base64
/// string (e.g., base64-encoded ad payloads in JSON responses). Such matches are
/// almost always false positives — the token pattern coincidentally appears within
/// base64-encoded binary data.
fn is_embedded_in_base64(body: &str, m: &regex::Match) -> bool {
    is_span_embedded_in_base64(body, m.start(), m.end())
}

fn is_span_embedded_in_base64(body: &str, start: usize, end: usize) -> bool {
    let bytes = body.as_bytes();

    // With 20 Base64 chars on each side, the match is embedded in Base64 data.
    // No more are read: the data can hold any number of matches.
    let pre = (0..start)
        .rev()
        .take(20)
        .take_while(|&i| is_base64_char(bytes[i]))
        .count();
    let post = (end..bytes.len())
        .take(20)
        .take_while(|&i| is_base64_char(bytes[i]))
        .count();
    pre == 20 && post == 20
}

#[inline]
fn is_base64_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'='
}

/// Whether the answer is one Sniper wrote itself: a refusal, or its answer for
/// an upstream that failed. Such an answer is a line of plain text with no
/// header but its type and length, and a note of the record says what its body
/// says. It names the request's URL and the address Sniper tried; nothing in
/// it is the target's. One record in twenty of thirteen sessions of real use
/// was such an answer, read as a server with an internal address, a key and no
/// cache policy.
pub fn response_is_snipers_own(record: &TransactionRecord) -> bool {
    let Some(response) = &record.response else {
        return false;
    };
    if record.notes.iter().any(|it| it.starts_with(REPLIED_NOTE)) {
        return true;
    }
    let has_plain_text = response.headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case("content-type")
            && header.value == "text/plain; charset=utf-8"
    });
    if !has_plain_text
        || !response.headers.iter().all(|header| {
            (header.name.eq_ignore_ascii_case("content-type")
                && header.value == "text/plain; charset=utf-8")
                || header.name.eq_ignore_ascii_case("content-length")
        })
    {
        return false;
    }
    let body = response.body_preview.split(crate::proxy::WHAT_CAME).next();
    let body = body.unwrap_or_default().trim();
    if body.is_empty() {
        return false;
    }
    // Whatever the note begins with. The proxy writes such an answer in a
    // dozen places, each in its own words: a dropped response, a WebSocket
    // handshake it refused, a method or an encoding it cannot pass on.
    record.notes.iter().any(|note| note.contains(body))
}

/// The findings of a record as a session keeps them.
pub fn scan_for_session(
    session: Uuid,
    record: &TransactionRecord,
    config: &ScannerConfig,
) -> Vec<ScannerFinding> {
    let mut findings = scan_transaction(record, config);
    for finding in findings.iter_mut().filter(|it| !it.digest.is_empty()) {
        finding.digest = digest(session, &finding.digest);
    }
    findings
}

/// Run all passive scan rules against a transaction record, respecting config.
pub fn scan_transaction(record: &TransactionRecord, config: &ScannerConfig) -> Vec<ScannerFinding> {
    let mut findings = scan(record, config, true);
    if record.notes.iter().any(|it| it == INPUTS_NOTE) {
        findings.retain(|it| !is_proved_by_inputs(it, record));
    }
    findings
}

/// What the rules find, with a location only where a rule gave one itself. The
/// others get the first line that has a name of the evidence, which can be
/// another one than that of the bug.
pub(crate) fn scan_for_report(record: &TransactionRecord) -> Vec<ScannerFinding> {
    scan(record, &ScannerConfig::default(), false)
}

fn scan(
    record: &TransactionRecord,
    config: &ScannerConfig,
    infer_locations: bool,
) -> Vec<ScannerFinding> {
    if !config.enabled {
        return Vec::new();
    }
    // What Sniper answered itself is read for its request alone. For proxied
    // responses modified locally via Match & Replace or Intercept, scan the
    // upstream's original response (matching `templates::engine::ResponseView`)
    // so local mutations do not generate false-positive server findings.
    let normalized_record;
    let record = if response_is_snipers_own(record) {
        normalized_record = TransactionRecord {
            response: None,
            ..record.clone()
        };
        &normalized_record
    } else if let Some(original_response) = record.original_response.as_ref() {
        normalized_record = TransactionRecord {
            response: Some(original_response.clone()),
            // With the status the server sent, where Intercept changed it.
            status: record.original_status.or(record.status),
            ..record.clone()
        };
        &normalized_record
    } else {
        record
    };
    // Every body rule passes over Base64, which is how a text body that is
    // not UTF-8 is kept: a page in EUC-KR was read no more than an image.
    let text_record;
    let record = match record.response.as_ref().and_then(non_utf8_text_response) {
        Some(response) => {
            text_record = TransactionRecord {
                response: Some(response),
                ..record.clone()
            };
            &text_record
        }
        None => record,
    };

    let mut findings = Vec::new();
    let json = OnceCell::new();
    let body = record.response.as_ref();
    let words = &FirstWords::new(body.map_or("", |it| it.body_preview.as_str()));

    if config.is_rule_enabled("jwt") {
        check_jwt(record, &mut findings);
    }
    if config.is_rule_enabled("header") {
        check_security_headers(record, &mut findings);
    }
    if config.is_rule_enabled("cookie") {
        check_cookie_flags(record, &mut findings);
    }
    if config.is_rule_enabled("disclosure") {
        check_sensitive_data(record, words, &mut findings);
        credentials::check(record, words, &mut findings);
        signed::check(record, words, &mut findings);
    }
    if config.is_rule_enabled("cors") {
        check_cors(record, &json, &mut findings);
        findings.extend(opened_socket::finding(record));
    }
    if config.is_rule_enabled("server") {
        check_server_disclosure(record, &mut findings);
    }
    if config.is_rule_enabled("error") {
        check_error_messages(record, words, &mut findings);
        findings.extend(opened_entity::finding(record));
    }
    if config.is_rule_enabled("misconfig") {
        check_security_misconfig(record, &json, &mut findings);
        check_cross_domain_policy(record, &mut findings);
    }
    if config.is_rule_enabled("info") {
        check_info_disclosure(record, &json, words, &mut findings);
        check_exposed_data_files(record, words, &mut findings);
        source_code::check(record, words, &mut findings);
        check_exposures(record, &mut findings);
        check_actuator(record, &mut findings);
        served::check(record, words, &mut findings);
    }
    if config.is_rule_enabled("auth") {
        check_auth_issues(record, &mut findings);
        served::check_who_gets_it(record, &json, &mut findings);
        findings.extend(sign_in_flow::finding(record));
        findings.extend(script_flows::leads_elsewhere(record));
        // It came out of a cache: that one may keep it says less.
        if findings.iter().any(|it| it.title == served::SHARED_CACHE) {
            findings.retain(|it| !it.title.starts_with("Cache-Control: public"));
        }
    }

    if config.is_rule_enabled(returned_input::CATEGORY) {
        script_flows::check(record, &mut findings);
        findings.extend(sent_host::finding(record));
    }

    // Run enabled custom rules
    for rule in &config.custom_rules {
        if rule.enabled {
            check_custom_rule(record, rule, &mut findings);
        }
    }

    for finding in &mut findings {
        if infer_locations && finding.location.is_none() {
            finding.location = infer_finding_location(record, finding);
        }
    }

    findings
}

/// The body of an answer as JSON, once a rule asked for it. Reading it is most of
/// what a scan of an API's answer costs, so no rule reads it again.
type AnswerAsJson = OnceCell<Option<serde_json::Value>>;

fn answer_as_json<'a>(json: &'a AnswerAsJson, body: &str) -> Option<&'a serde_json::Value> {
    json.get_or_init(|| {
        #[cfg(test)]
        ANSWERS_READ.with(|read| read.set(read.get() + 1));
        serde_json::from_str(body.trim_start()).ok()
    })
    .as_ref()
}

#[cfg(test)]
thread_local! {
    /// How many answers were read as JSON.
    static ANSWERS_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A custom rule's pattern, compiled the first time a record meets it. Rules
/// change rarely and every captured record is checked against each of them.
fn custom_rule_regex(pattern: &str) -> Option<Regex> {
    static CACHE: LazyLock<Mutex<HashMap<String, Option<Regex>>>> = LazyLock::new(Default::default);
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(compiled) = cache.get(pattern) {
        return compiled.clone();
    }
    // Edited rules leave their old patterns behind; start over rather than
    // keep every pattern a session ever had.
    if cache.len() >= 2 * MAX_SCANNER_CUSTOM_RULES {
        cache.clear();
    }
    let compiled = Regex::new(pattern).ok();
    cache.insert(pattern.to_string(), compiled.clone());
    compiled
}

/// Execute a single custom regex rule against the transaction.
fn check_custom_rule(
    record: &TransactionRecord,
    rule: &CustomRule,
    findings: &mut Vec<ScannerFinding>,
) {
    let Some(re) = custom_rule_regex(&rule.pattern) else {
        return; // invalid pattern — skip silently
    };

    let targets: Vec<(&str, Option<FindingLocation>)> = match rule.target.as_str() {
        "response_body" => {
            if let Some(response) = &record.response {
                if is_binary_body(response) {
                    vec![]
                } else {
                    vec![(response.body_preview.as_str(), None)]
                }
            } else {
                vec![]
            }
        }
        "response_header" => {
            if let Some(response) = &record.response {
                response
                    .headers
                    .iter()
                    .enumerate()
                    .filter(|h| {
                        let header = h.1;
                        rule.header_name.is_empty()
                            || header.name.eq_ignore_ascii_case(&rule.header_name)
                    })
                    .map(|(index, header)| {
                        (
                            header.value.as_str(),
                            Some(FindingLocation {
                                side: "response".to_string(),
                                section: "header".to_string(),
                                line: Some(index + 2),
                            }),
                        )
                    })
                    .collect::<Vec<_>>()
            } else {
                vec![]
            }
        }
        "request_header" => record
            .request
            .headers
            .iter()
            .enumerate()
            .filter(|h| {
                let header = h.1;
                rule.header_name.is_empty() || header.name.eq_ignore_ascii_case(&rule.header_name)
            })
            .map(|(index, header)| {
                (
                    header.value.as_str(),
                    Some(FindingLocation {
                        side: "request".to_string(),
                        section: "header".to_string(),
                        line: Some(
                            index + 2 + usize::from(request_finding_synthesizes_host(record)),
                        ),
                    }),
                )
            })
            .collect(),
        _ => vec![],
    };

    for (text, location) in targets {
        if let Some(m) = re.find(text) {
            let mut finding = make_finding(
                record,
                rule.severity.clone(),
                &rule.category,
                &rule.name,
                &rule.description,
                truncate_evidence(m.as_str(), 120),
            );
            finding.rule_id = rule.id.clone();
            finding.location = location;
            findings.push(finding);
            break; // one match per rule per request is enough
        }
    }
}

fn make_finding(
    record: &TransactionRecord,
    severity: Severity,
    category: &str,
    title: impl Into<String>,
    detail: impl Into<String>,
    evidence: impl Into<String>,
) -> ScannerFinding {
    ScannerFinding {
        id: Uuid::new_v4(),
        record_id: record.id,
        found_at: Utc::now(),
        rule_id: String::new(),
        severity,
        category: category.to_string(),
        title: title.into(),
        detail: detail.into(),
        evidence: evidence.into(),
        scheme: record.scheme.clone(),
        host: record.host.clone(),
        path: record.path.clone(),
        location: None,
        check: None,
        steps: None,
        hidden: false,
        also_at: Vec::new(),
        digest: String::new(),
        edit: None,
    }
}

/// Zero-allocation ASCII case-insensitive byte search, semantically identical
/// to `haystack.to_ascii_lowercase().find(&needle.to_ascii_lowercase())`.
fn find_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> Option<usize> {
    let nlen = needle_lower.len();
    if nlen == 0 {
        return Some(0);
    }
    if nlen > haystack.len() {
        return None;
    }
    let (first, rest) = (needle_lower[0], &needle_lower[1..]);
    let begins = &haystack[..=haystack.len() - nlen];
    memchr::memchr2_iter(first, first.to_ascii_uppercase(), begins)
        .find(|at| haystack[at + 1..at + nlen].eq_ignore_ascii_case(rest))
}

fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    find_ascii_ci(haystack.as_bytes(), needle_lower.as_bytes()).is_some()
}

pub(crate) fn infer_finding_location(
    record: &TransactionRecord,
    finding: &ScannerFinding,
) -> Option<FindingLocation> {
    let prefer_request = finding.category == "auth"
        || finding.evidence.len() >= 14
            && finding.evidence.as_bytes()[..14].eq_ignore_ascii_case(b"authorization:");

    let side_order = if prefer_request {
        ["request", "response"]
    } else {
        ["response", "request"]
    };

    if let Some(query) = finding_evidence_query(&finding.evidence, finding) {
        for side in side_order {
            if let Some(line) = line_number_for_record_side(record, side, &query) {
                return Some(location_for_line(record, side, line));
            }
        }
    }

    for keyword in finding_location_keywords(finding) {
        for side in side_order {
            if let Some(line) = line_number_for_record_side(record, side, keyword) {
                return Some(location_for_line(record, side, line));
            }
        }
    }

    if finding.title.starts_with("Missing ")
        && matches!(finding.category.as_str(), "header" | "misconfig")
    {
        return Some(FindingLocation {
            side: "response".to_string(),
            section: "headers".to_string(),
            line: None,
        });
    }

    None
}

/// Locates `query` on the given side (`"request"` or `"response"`) without
/// assembling or lowercasing a full raw message string for single-line needles.
fn line_number_for_record_side(
    record: &TransactionRecord,
    side: &str,
    query: &str,
) -> Option<usize> {
    let needle = query.trim();
    if needle.len() < 3 {
        return None;
    }
    if needle.as_bytes().contains(&b'\n') {
        let text = if side == "request" {
            Some(raw_request_text_for_finding(record))
        } else {
            raw_response_text_for_finding(record)
        };
        return text
            .as_deref()
            .and_then(|t| line_number_for_query(t, needle));
    }
    let needle_lower = needle.to_ascii_lowercase();
    let needle_bytes = needle_lower.as_bytes();
    let mut scratch = String::new();

    if side == "request" {
        let version = record.http_version.as_deref().unwrap_or("HTTP/1.1");
        if matches!(record.kind, crate::model::TrafficKind::Tunnel) {
            scratch.push_str("CONNECT ");
            scratch.push_str(&record.host);
            scratch.push(' ');
            scratch.push_str(version);
        } else {
            scratch.push_str(&record.method);
            scratch.push(' ');
            scratch.push_str(if record.path.is_empty() {
                "/"
            } else {
                &record.path
            });
            scratch.push(' ');
            scratch.push_str(version);
        }
        if find_ascii_ci(scratch.as_bytes(), needle_bytes).is_some() {
            return Some(1);
        }
        let mut line = 2usize;
        if request_finding_synthesizes_host(record) {
            scratch.clear();
            scratch.push_str("Host: ");
            scratch.push_str(&record.host);
            if find_ascii_ci(scratch.as_bytes(), needle_bytes).is_some() {
                return Some(line);
            }
            line += 1;
        }
        for header in &record.request.headers {
            scratch.clear();
            scratch.push_str(&header.name);
            scratch.push_str(": ");
            scratch.push_str(&header.value);
            if find_ascii_ci(scratch.as_bytes(), needle_bytes).is_some() {
                return Some(line);
            }
            line += 1;
        }
        if !record.request.body_preview.is_empty() {
            if let Some(idx) = find_ascii_ci(record.request.body_preview.as_bytes(), needle_bytes) {
                let body_newlines = record.request.body_preview.as_bytes()[..idx]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count();
                return Some(line + 1 + body_newlines);
            }
        }
        None
    } else {
        let response = record.response.as_ref()?;
        let version = record
            .response_http_version
            .as_deref()
            .or(record.http_version.as_deref())
            .unwrap_or("HTTP/1.1");
        use std::fmt::Write as _;
        let _ = write!(scratch, "{version} {}", record.status.unwrap_or(0));
        if find_ascii_ci(scratch.as_bytes(), needle_bytes).is_some() {
            return Some(1);
        }
        let mut line = 2usize;
        for header in &response.headers {
            scratch.clear();
            scratch.push_str(&header.name);
            scratch.push_str(": ");
            scratch.push_str(&header.value);
            if find_ascii_ci(scratch.as_bytes(), needle_bytes).is_some() {
                return Some(line);
            }
            line += 1;
        }
        if !response.body_preview.is_empty() {
            if let Some(idx) = find_ascii_ci(response.body_preview.as_bytes(), needle_bytes) {
                let body_newlines = response.body_preview.as_bytes()[..idx]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count();
                return Some(line + 1 + body_newlines);
            }
        }
        None
    }
}

pub(crate) fn raw_request_text_for_finding(record: &TransactionRecord) -> String {
    let start_line = if matches!(&record.kind, &crate::model::TrafficKind::Tunnel) {
        format!(
            "CONNECT {} {}",
            record.host,
            record.http_version.as_deref().unwrap_or("HTTP/1.1")
        )
    } else {
        format!(
            "{} {} {}",
            record.method,
            if record.path.is_empty() {
                "/"
            } else {
                &record.path
            },
            record.http_version.as_deref().unwrap_or("HTTP/1.1")
        )
    };
    let headers = request_headers_for_finding(record);
    raw_message_text(start_line, &headers, &record.request.body_preview)
}

fn request_headers_for_finding(record: &TransactionRecord) -> Vec<crate::model::HeaderRecord> {
    let mut headers = Vec::new();
    if request_finding_synthesizes_host(record) {
        headers.push(crate::model::HeaderRecord {
            name: "Host".to_string(),
            value: record.host.clone(),
        });
    }
    headers.extend(record.request.headers.iter().cloned());
    headers
}

fn request_finding_synthesizes_host(record: &TransactionRecord) -> bool {
    !record.host.trim().is_empty()
        && !record
            .request
            .headers
            .iter()
            .any(|header| header.name.eq_ignore_ascii_case("host"))
}

pub(crate) fn raw_response_text_for_finding(record: &TransactionRecord) -> Option<String> {
    let response = record.response.as_ref()?;
    let start_line = format!(
        "{} {}",
        record
            .response_http_version
            .as_deref()
            .or(record.http_version.as_deref())
            .unwrap_or("HTTP/1.1"),
        record.status.unwrap_or(0)
    );
    Some(raw_message_text(
        start_line,
        &response.headers,
        &response.body_preview,
    ))
}

fn raw_message_text(
    start_line: String,
    headers: &[crate::model::HeaderRecord],
    body: &str,
) -> String {
    let mut text = start_line;
    for header in headers {
        text.push('\n');
        text.push_str(&header.name);
        text.push_str(": ");
        text.push_str(&header.value);
    }
    if !body.is_empty() {
        text.push_str("\n\n");
        text.push_str(body);
    }
    text
}

fn finding_evidence_query(evidence: &str, finding: &ScannerFinding) -> Option<String> {
    let keywords = finding_location_keywords(finding);
    let line = evidence
        .lines()
        .map(str::trim)
        .find(|line| {
            let line_lower = line.to_ascii_lowercase();
            line.len() >= 3
                && keywords
                    .iter()
                    .any(|keyword| line_lower.contains(keyword.trim_end_matches(':')))
        })
        .or_else(|| evidence.lines().map(str::trim).find(|line| line.len() >= 3))?;
    let line = line.trim_end_matches("...").trim();
    (line.len() >= 3).then(|| line.to_string())
}

/// Where in its line a finding shows, or 0.
pub(crate) fn column_of_finding(line: &str, finding: &ScannerFinding) -> usize {
    let query = finding_evidence_query(&finding.evidence, finding);
    let keywords = finding_location_keywords(finding);
    let mut texts = query.as_deref().into_iter().chain(keywords);
    texts
        .find_map(|text| find_ascii_ci(line.as_bytes(), text.to_ascii_lowercase().as_bytes()))
        .unwrap_or_default()
}

fn line_number_for_query(text: &str, query: &str) -> Option<usize> {
    let needle = query.trim();
    if needle.len() < 3 {
        return None;
    }
    let haystack = text.to_ascii_lowercase();
    let needle = needle.to_ascii_lowercase();
    let index = haystack.find(&needle)?;
    Some(text[..index].bytes().filter(|byte| *byte == b'\n').count() + 1)
}

fn location_for_line(record: &TransactionRecord, side: &str, line: usize) -> FindingLocation {
    let header_count = if side == "request" {
        record.request.headers.len() + usize::from(request_finding_synthesizes_host(record))
    } else {
        record
            .response
            .as_ref()
            .map(|response| response.headers.len())
            .unwrap_or(0)
    };
    let section = if line == 1 {
        "start_line"
    } else if line <= header_count + 1 {
        "header"
    } else {
        "body"
    };
    FindingLocation {
        side: side.to_string(),
        section: section.to_string(),
        line: Some(line),
    }
}

fn finding_location_keywords(finding: &ScannerFinding) -> Vec<&'static str> {
    let title = finding.title.to_ascii_lowercase();
    let mut keywords = Vec::new();
    if title.contains("content-security-policy") {
        keywords.push("content-security-policy:");
    }
    if title.contains("strict-transport-security") {
        keywords.push("strict-transport-security:");
    }
    if title.contains("x-content-type-options") {
        keywords.push("x-content-type-options:");
    }
    if title.contains("x-frame-options") {
        keywords.push("x-frame-options:");
        keywords.push("frame-ancestors");
    }
    if title.contains("httponly") || title.contains("secure flag") || title.contains("samesite") {
        keywords.push("set-cookie:");
    }
    if title.contains("cors") {
        keywords.push("access-control-allow-origin:");
        keywords.push("access-control-allow-credentials:");
        keywords.push("access-control-allow-methods:");
    }
    if title.contains("server version") || title.contains("header exposed") {
        keywords.push("server:");
        keywords.push("x-powered-by:");
    }
    if title.contains("jwt") || title.contains("basic authentication") {
        keywords.push("authorization:");
        keywords.push("bearer");
    }
    if title.contains("open redirect") {
        keywords.push("location:");
    }
    if title.contains("cache-control") {
        keywords.push("cache-control:");
    }
    if title.contains("source map header") {
        keywords.push("sourcemap:");
        keywords.push("x-sourcemap:");
    }
    if title.contains("sql") {
        keywords.push("sql syntax");
        keywords.push("mysql");
        keywords.push("postgresql");
    }
    if title.contains("syntax error") {
        keywords.push("syntax error");
    }
    keywords
}

// ── Rule 1: JWT Analysis ──

fn check_jwt(record: &TransactionRecord, findings: &mut Vec<ScannerFinding>) {
    let tokens = jwt_tokens(Some(&record.request), record.response.as_ref());
    // Of one that the server gives out as well, that copy says more. A refusal can
    // have it too, and gives nothing out.
    let is_refused = unsigned::is_refused(record);
    let is_known = |token: &str, sent: bool| {
        let mut tokens = tokens.iter();
        tokens.any(|(source, it)| it == token && is_sent(source) == sent)
    };
    // One for all of them, as it reads the body once.
    let answer = (record.response.as_ref()).map(|response| Answer::new(record, response));
    for (source, token) in &tokens {
        if is_sent(source) == is_refused || !is_known(token, is_refused) {
            analyze_jwt(record, answer.as_ref(), findings, source, token);
        }
    }
}

/// Whether a token was found in the request.
fn is_sent(source: &str) -> bool {
    matches!(source, "Authorization header" | "Cookie")
}

/// The JWTs of a request and its response, with where each stands.
fn jwt_tokens(
    request: Option<&MessageRecord>,
    response: Option<&MessageRecord>,
) -> Vec<(&'static str, String)> {
    let mut jwt_sources: Vec<(&str, String)> = Vec::new();

    // Check Authorization header in request
    if let Some(auth) = request.and_then(|request| request.header_value("authorization")) {
        if let Some(token) = authorization_bearer_token(auth) {
            let token = normalize_jwt_token_candidate(token);
            if looks_like_jwt(&token) {
                jwt_sources.push(("Authorization header", token));
            }
        }
    }

    // Check cookies for JWTs
    for header in request.iter().flat_map(|request| &request.headers) {
        if header.name.eq_ignore_ascii_case("cookie") {
            for part in header.value.split(';') {
                let part = part.trim();
                if let Some((_name, value)) = part.split_once('=') {
                    let token = normalize_jwt_token_candidate(value);
                    if looks_like_jwt(&token) {
                        jwt_sources.push(("Cookie", token));
                    }
                }
            }
        }
    }

    // Check response Set-Cookie for JWTs
    if let Some(response) = response {
        for header in &response.headers {
            if header.name.eq_ignore_ascii_case("set-cookie") {
                if let Some(value) = header.value.split(';').next() {
                    if let Some((_name, val)) = value.split_once('=') {
                        let token = normalize_jwt_token_candidate(val);
                        if looks_like_jwt(&token) {
                            jwt_sources.push(("Set-Cookie", token));
                        }
                    }
                }
            }
        }
    }

    // Check response body for JWTs (skip binary bodies)
    if let Some(response) = response {
        if !is_binary_body(response) {
            let body = &response.body_preview;
            for token in extract_jwt_from_text(body) {
                jwt_sources.push(("Response body", token));
            }
        }
    }

    jwt_sources
}

fn looks_like_jwt(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    if parts.len() != 3 {
        return false;
    }
    // Each part should be valid base64url, and the first a JOSE header: any
    // three dotted words passed before, so a BIG-IP cookie
    // (`1677787402.20480.0000`) read as a session token.
    parts[0..2].iter().all(|part| is_non_empty_base64url(part))
        && parts[2]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '=')
        && jwt_alg(parts[0]).is_some()
}

fn normalize_jwt_token_candidate(value: &str) -> String {
    let trimmed = value.trim().trim_matches(|ch| ch == '"' || ch == '\'');
    percent_decode(trimmed)
        .trim()
        .trim_matches(|ch| ch == '"' || ch == '\'')
        .to_string()
}

fn authorization_bearer_token(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    let (scheme, token) = trimmed.split_once(char::is_whitespace)?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then_some(token.trim())
        .filter(|token| !token.is_empty())
}

fn is_non_empty_base64url(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '=')
}

fn extract_jwt_from_text(text: &str) -> Vec<String> {
    // Simple pattern: JWT-looking base64url segments with a JSON-looking header.
    static JWT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"eyJ[A-Za-z0-9_-]*(?:\.|%2[eE])[A-Za-z0-9_-]+(?:\.|%2[eE])[A-Za-z0-9_-]*")
            .unwrap()
    });
    JWT.find_iter(text)
        .filter(|m| jwt_body_match_has_token_context(text, m))
        .map(|m| normalize_jwt_token_candidate(m.as_str()))
        .filter(|token| looks_like_jwt(token) && !is_the_sample_of_jwt_io(token))
        .collect()
}

/// The token that jwt.io opens with, which half of all manuals show.
fn is_the_sample_of_jwt_io(token: &str) -> bool {
    let claims = token.split('.').nth(1).and_then(decode_jwt_part);
    claims.is_some_and(|claims| claims.contains("1234567890") && claims.contains("1516239022"))
}

fn jwt_body_match_has_token_context(text: &str, m: &regex::Match<'_>) -> bool {
    let start = previous_char_boundary(text, m.start().saturating_sub(96));
    let context = text[start..m.start()].to_ascii_lowercase();
    [
        "token",
        "jwt",
        "authorization",
        "bearer",
        "session",
        "access",
        "refresh",
        "id_token",
        "auth",
    ]
    .iter()
    .any(|needle| context.contains(needle))
}

fn decode_jwt_part(part: &str) -> Option<String> {
    // JWT uses base64url encoding (no padding)
    let padded = match part.len() % 4 {
        2 => format!("{part}=="),
        3 => format!("{part}="),
        _ => part.to_string(),
    };
    let decoded = STANDARD
        .decode(padded.replace('-', "+").replace('_', "/"))
        .ok()?;
    String::from_utf8(decoded).ok()
}

fn analyze_jwt(
    record: &TransactionRecord,
    answer: Option<&Answer>,
    findings: &mut Vec<ScannerFinding>,
    source: &str,
    token: &str,
) {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return;
    }

    let Some(payload_json) = decode_jwt_part(parts[1]) else {
        return;
    };

    let Some(jwt_alg) = jwt_alg(parts[0]) else {
        return;
    };
    let Ok(payload) = serde_json::from_str::<serde_json::Value>(&payload_json) else {
        return;
    };

    // Check alg:none. In a request it says little by itself: `unsigned` asks the rows
    // before it whether the server took the token.
    let is_sent = is_sent(source);
    if jwt_alg == "none" && !(is_sent && unsigned::is_refused(record)) {
        let (severity, says) = if is_sent {
            (
                Severity::Low,
                "Check token of a request with a signed one tells whether the server takes it.",
            )
        } else if source == "Response body" && !gives_out(record, answer, token) {
            (Severity::Low, IN_A_TEXT)
        } else {
            (
                Severity::High,
                "This is a critical vulnerability if the server accepts this token.",
            )
        };
        findings.push(make_finding(
            record,
            severity,
            "jwt",
            ALG_NONE,
            format!("JWT token in {source} uses algorithm \"none\", which means no signature verification. {says}"),
            truncate_evidence(token, 120),
        ));
    }

    let claims = leaks::secret_claims(&payload);
    if !claims.is_empty() {
        findings.push(leaks::secret_claims_finding(record, token, &claims));
    }

    // Check expiration
    if payload.get("exp").is_none() {
        let mut claims: Vec<&str> = payload
            .as_object()
            .map(|claims| claims.keys().map(String::as_str).collect())
            .unwrap_or_default();
        claims.sort_unstable();
        findings.push(make_finding(
            record,
            Severity::Info,
            "jwt",
            NO_EXPIRATION,
            format!(
                "The token has no exp claim, only {}. The server may still end it itself.",
                truncate_evidence(&claims.join(", "), 200)
            ),
            truncate_evidence(token, 120),
        ));
    }
}

/// Whether an answer hands a token over: it stands alone in its quotes, in a text of JSON
/// too, and not in one that somebody reads. The example of an RFC is no fault of a server.
fn gives_out(record: &TransactionRecord, answer: Option<&Answer>, token: &str) -> bool {
    let (Some(response), Some(answer)) = (&record.response, answer) else {
        return false;
    };
    let body = &response.body_preview;
    let is_for_a_reader =
        |at| !javascript_or_css_response(record, response) && answer.is_for_a_reader(at);
    body.match_indices(token).any(|(at, _)| {
        let rest = body[at + token.len()..].trim_start_matches('\\');
        let quote = body[..at].chars().next_back();
        let is_alone = quote.is_some_and(|it| matches!(it, '"' | '\'') && rest.starts_with(it));
        is_alone && !is_for_a_reader(at)
    })
}

const ALG_NONE: &str = "JWT with alg:none";
const IN_A_TEXT: &str = "The answer has it in a text, where it can be an example.";
const NO_EXPIRATION: &str = "JWT without expiration";

/// The algorithm that the first part of a token names.
fn jwt_alg(part: &str) -> Option<String> {
    thread_local! {
        /// The part that was read last, and its algorithm. Three rules ask for it, some
        /// twice, and one client sends the same token with all of its requests.
        static LAST: RefCell<(String, Option<String>)> = RefCell::default();
    }
    if let Some(alg) = LAST.with_borrow(|(last, alg)| (last == part).then(|| alg.clone())) {
        return alg;
    }
    let header = serde_json::from_str::<serde_json::Value>(&decode_jwt_part(part)?).ok()?;
    let alg = header.get("alg")?.as_str()?.to_ascii_lowercase();
    LAST.set((part.to_string(), Some(alg.clone())));
    Some(alg)
}

// ── Rule 2: Security Headers ──

fn check_security_headers(record: &TransactionRecord, findings: &mut Vec<ScannerFinding>) {
    let response = match &record.response {
        Some(r) => r,
        None => return,
    };

    let header_value = |name: &str| -> Option<&str> {
        response
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    };

    if !is_a_document(record, response) {
        return;
    }

    // Redirects too: an apex that only redirects to `www` still needs HSTS, or
    // the first visit to it can be downgraded. RFC 6797 excludes IP literals
    // from HSTS hosts; their missing header is not an actionable HSTS finding.
    if record.scheme.eq_ignore_ascii_case("https")
        && !host_is_ip_literal(&record.host)
        && matches!(record.status, Some(200..=399))
        && !header_value("strict-transport-security").is_some_and(valid_hsts_header_value)
    {
        findings.push(make_finding(
            record,
            Severity::Info,
            "header",
            "Missing Strict-Transport-Security",
            "HTTPS response lacks HSTS header. Browsers may allow HTTP downgrade attacks.",
            "",
        ));
    }

    // Error pages and fallback HTML snippets create noisy checklist findings.
    if !is_success_html_page_response(record, response) {
        return;
    }

    if header_value("content-security-policy").is_none_or(|value| value.trim().is_empty()) {
        findings.push(make_finding(
            record,
            Severity::Info,
            "header",
            "Missing Content-Security-Policy",
            "No CSP header found. CSP helps prevent XSS and data injection attacks.",
            "",
        ));
    }

    if !header_value("x-content-type-options")
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("nosniff"))
    {
        findings.push(make_finding(
            record,
            Severity::Info,
            "header",
            "Missing X-Content-Type-Options",
            "No X-Content-Type-Options: nosniff header. Browsers may MIME-sniff the response.",
            "",
        ));
    }

    if !header_value("x-frame-options").is_some_and(valid_x_frame_options_value)
        && !has_csp_frame_ancestors(response)
    {
        findings.push(make_finding(
            record,
            Severity::Info,
            "header",
            "Missing X-Frame-Options",
            "No X-Frame-Options or CSP frame-ancestors. Page may be framed for clickjacking.",
            "",
        ));
    }
}

/// Whether the answer is a document that a browser navigates to or frames.
/// Browsers act on these headers there, not on the scripts, images, API answers
/// and fragments a page loads. Checking every HTTPS answer for HSTS listed every
/// CDN, API and tracker host the pages used.
fn is_a_document(record: &TransactionRecord, response: &MessageRecord) -> bool {
    match crate::service_map::request_kind(record) {
        "navigation" | "frame" => true,
        // Neither Sec-Fetch-Dest nor a type to go by.
        "other" => is_html_page_response(response),
        _ => false,
    }
}

fn host_is_ip_literal(host: &str) -> bool {
    // Stored hosts can also retain an authority's explicit port.
    host.parse::<std::net::IpAddr>().is_ok()
        || host.parse::<std::net::SocketAddr>().is_ok()
        || host
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
            .is_some_and(|value| value.parse::<std::net::Ipv6Addr>().is_ok())
}

fn valid_hsts_header_value(value: &str) -> bool {
    value.split(';').any(|directive| {
        let Some((name, value)) = directive.trim().split_once('=') else {
            return false;
        };
        name.trim().eq_ignore_ascii_case("max-age")
            && value.trim().parse::<u64>().is_ok_and(|max_age| max_age > 0)
    })
}

fn valid_x_frame_options_value(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "deny" | "sameorigin"
    )
}

fn has_csp_frame_ancestors(response: &crate::model::MessageRecord) -> bool {
    response.headers.iter().any(|h| {
        if !h.name.eq_ignore_ascii_case("content-security-policy") {
            return false;
        }
        h.value.split(';').any(|directive| {
            let mut tokens = directive.split_whitespace();
            matches!(tokens.next(), Some(name) if name.eq_ignore_ascii_case("frame-ancestors"))
                && tokens.next().is_some()
        })
    })
}

fn response_mime_essence(response: &crate::model::MessageRecord) -> String {
    response
        .header_value("content-type")
        .or(response.content_type.as_deref())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn is_html_page_response(response: &crate::model::MessageRecord) -> bool {
    let essence = response_mime_essence(response);
    if !essence.is_empty() {
        return matches!(essence.as_str(), "text/html" | "application/xhtml+xml");
    }

    if !matches!(response.body_encoding, BodyEncoding::Utf8) {
        return false;
    }

    let body = response.body_preview.trim_start().to_ascii_lowercase();
    body.starts_with("<!doctype html")
        || body.starts_with("<html")
        || body.contains("<head")
        || body.contains("<body")
}

fn is_success_html_page_response(
    record: &TransactionRecord,
    response: &crate::model::MessageRecord,
) -> bool {
    matches!(record.status, Some(200..=299)) && is_html_page_response(response)
}

// ── Rule 3: Cookie Flags ──

fn check_cookie_flags(record: &TransactionRecord, findings: &mut Vec<ScannerFinding>) {
    let response = match &record.response {
        Some(r) => r,
        None => return,
    };

    for header in &response.headers {
        if !header.name.eq_ignore_ascii_case("set-cookie") {
            continue;
        }

        if set_cookie_is_deletion(&header.value, record.started_at) {
            continue;
        }

        let Some((cookie_name, cookie_value)) = set_cookie_name_value(&header.value) else {
            continue;
        };
        if !cookie_requires_security_flags(cookie_name, cookie_value) {
            continue;
        }
        let attributes = cookie_attribute_names(&header.value);

        if !attributes.contains("httponly") {
            findings.push(make_finding(
                record,
                Severity::Low,
                "cookie",
                format!("Cookie '{cookie_name}' missing HttpOnly flag"),
                "Cookie accessible via JavaScript. If XSS exists, attacker can steal this cookie.",
                &header.value,
            ));
        }

        if !attributes.contains("secure") && record.scheme == "https" {
            findings.push(make_finding(
                record,
                Severity::Low,
                "cookie",
                format!("Cookie '{cookie_name}' missing Secure flag"),
                "Cookie may be sent over unencrypted HTTP connections, exposing it to interception.",
                &header.value,
            ));
        }

        if !attributes.contains("samesite") {
            findings.push(make_finding(
                record,
                Severity::Info,
                "cookie",
                format!("Cookie '{cookie_name}' missing SameSite attribute"),
                "No SameSite attribute. Cookie may be sent in cross-site requests (CSRF risk).",
                &header.value,
            ));
        }
    }
}

fn cookie_attribute_names(value: &str) -> HashSet<String> {
    value
        .split(';')
        .skip(1)
        .filter_map(|attribute| attribute.trim().split('=').next())
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect()
}

fn set_cookie_name_value(value: &str) -> Option<(&str, &str)> {
    let pair = value.split(';').next()?.trim();
    let (name, value) = pair.split_once('=')?;
    let name = name.trim();
    let value = value.trim().trim_matches('"');
    if name.is_empty()
        || name.eq_ignore_ascii_case("null")
        || value.is_empty()
        || value.eq_ignore_ascii_case("null")
    {
        return None;
    }
    Some((name, value))
}

fn cookie_requires_security_flags(name: &str, value: &str) -> bool {
    cookie_looks_auth_sensitive(name, value)
}

fn cookie_looks_auth_sensitive(name: &str, value: &str) -> bool {
    let value = value.trim().trim_matches('"');
    // A flag or a time says of a session that there is one: `session_viewed=1`.
    let is_a_flag = ["null", "none", "true", "false", "yes", "no", "on", "off"]
        .iter()
        .any(|flag| value.eq_ignore_ascii_case(flag));
    let is_a_time = value.len() <= 13 && value.bytes().all(|digit| digit.is_ascii_digit());
    if is_a_flag || is_a_time {
        return false;
    }
    if !is_auth_cookie_name(name) && !looks_like_jwt(&normalize_jwt_token_candidate(value)) {
        return false;
    }
    // Use the same known analytics-cookie exclusion for cache checks as for
    // cookie flags. Their session identifiers do not authenticate this user.
    if crate::service_map_servers::detect_header("set-cookie", &format!("{name}={value}"))
        .iter()
        .any(|detection| detection.category == crate::service_map_libraries::ANALYTICS)
    {
        return false;
    }
    true
}

fn set_cookie_is_deletion(value: &str, reference_time: DateTime<Utc>) -> bool {
    if set_cookie_attribute_value(value, "max-age")
        .and_then(|max_age| max_age.trim().parse::<i64>().ok())
        .is_some_and(|max_age| max_age <= 0)
    {
        return true;
    }

    set_cookie_attribute_value(value, "expires")
        .and_then(parse_cookie_expires)
        .is_some_and(|expires| expires <= reference_time)
}

pub(crate) fn parse_cookie_expires(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    // Netscape / RFC 850 hyphenated GMT/UTC timestamps (e.g.
    // "Thu, 01-Jan-1970 00:00:00 GMT" emitted by PHP, IIS, and Java servlets).
    let without_tz = trimmed
        .strip_suffix(" GMT")
        .or_else(|| trimmed.strip_suffix(" UTC"))
        .or_else(|| trimmed.strip_suffix(" gmt"))
        .or_else(|| trimmed.strip_suffix(" utc"))?
        .trim_end();
    // The two-digit year first: `%Y` takes two digits as well, and reads "30"
    // as the year 30. A four-digit year does not fit `%y`, so it falls through.
    for fmt in [
        "%a, %d-%b-%y %H:%M:%S",
        "%A, %d-%b-%y %H:%M:%S",
        "%a, %d-%b-%Y %H:%M:%S",
        "%A, %d-%b-%Y %H:%M:%S",
        "%a, %d %b %Y %H:%M:%S",
    ] {
        if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(without_tz, fmt) {
            return Some(DateTime::from_naive_utc_and_offset(naive, Utc));
        }
    }
    None
}

fn set_cookie_attribute_value<'a>(value: &'a str, name: &str) -> Option<&'a str> {
    value.split(';').skip(1).find_map(|attribute| {
        let (attribute_name, attribute_value) = attribute.trim().split_once('=')?;
        attribute_name
            .trim()
            .eq_ignore_ascii_case(name)
            .then_some(attribute_value.trim())
    })
}

// ── Rule 4: Sensitive Data Exposure ──

/// How many values of one kind of secret one response can list. A dump holds
/// thousands, and twenty say what it is.
const MAX_SECRETS_OF_A_KIND: usize = 20;

/// Lists the secret at `span` of the response's body, unless its value is
/// among those of its kind already, which begin at `listed`. Says whether the
/// kind has room for another.
fn list_secret(
    record: &TransactionRecord,
    findings: &mut Vec<ScannerFinding>,
    listed: usize,
    severity: &Severity,
    title: &str,
    detail: &str,
    span: std::ops::Range<usize>,
) -> bool {
    let Some(response) = &record.response else {
        return false;
    };
    let body = &response.body_preview;
    let start = span.start;
    let evidence = truncate_evidence(&body[span.clone()], 80) + &key_digest(body, span);
    if !findings[listed..]
        .iter()
        .any(|secret| secret.evidence == evidence)
    {
        let mut secret = make_finding(
            record,
            severity.clone(),
            "disclosure",
            title,
            detail,
            evidence,
        );
        // The same text may occur earlier, in a header or as a part of a longer
        // value. Navigate to this accepted match.
        let newlines = body[..start].bytes().filter(|byte| *byte == b'\n').count();
        let line = response.headers.len() + 3 + newlines;
        secret.location = Some(location_for_line(record, "response", line));
        findings.push(secret);
    }
    findings.len() - listed < MAX_SECRETS_OF_A_KIND
}

/// The secrets that a pattern tells: it, what it finds, and how bad that is.
/// Where the pattern has a group, that is the secret.
type SecretPattern = (&'static str, &'static str, Severity);

/// These, and each of them as it is looked for.
fn secret_patterns() -> (&'static [SecretPattern], &'static [Option<Regex>]) {
    static PATTERNS: &[SecretPattern] = &[
        // ── Cloud provider secrets ──
        (
            r#"(?i)\b(?:aws_secret_access_key|aws_secret|secretAccessKey)\b\\*["']?\s*[:=]\s*\\*["']?([A-Za-z0-9/+=]{40})"#,
            "AWS Secret Access Key",
            Severity::High,
        ),
        // ── AI / ML tokens ──
        (
            r"sk-proj-[A-Za-z0-9_-]{74,}",
            "OpenAI Project API Key",
            Severity::Critical,
        ),
        (
            r"sk-svcacct-[A-Za-z0-9_-]{74,}",
            "OpenAI Service Account Key",
            Severity::Critical,
        ),
        (
            r"sk-ant-api03-[a-zA-Z0-9_\-]{93}",
            "Anthropic API Key",
            Severity::Critical,
        ),
        (
            r"sk-ant-admin01-[a-zA-Z0-9_\-]{80,}",
            "Anthropic Admin Key",
            Severity::Critical,
        ),
        (
            r"\bhf_[a-zA-Z0-9]{34}\b",
            "HuggingFace Token",
            Severity::High,
        ),
        (r"gsk_[a-zA-Z0-9]{48}", "Groq API Key", Severity::Critical),
        (
            r"pplx-[a-zA-Z0-9]{48}",
            "Perplexity API Key",
            Severity::Critical,
        ),
        (
            r"xai-[a-zA-Z0-9]{20,}",
            "xAI (Grok) API Key",
            Severity::Critical,
        ),
        (r"r8_[a-zA-Z0-9]{38}", "Replicate API Token", Severity::High),
        // ── VCS / DevOps tokens ──
        (
            r"ghp_[A-Za-z0-9]{36}",
            "GitHub Personal Access Token",
            Severity::High,
        ),
        (r"gho_[A-Za-z0-9]{36}", "GitHub OAuth Token", Severity::High),
        (r"ghs_[A-Za-z0-9]{36}", "GitHub App Token", Severity::High),
        (
            r"ghr_[A-Za-z0-9]{36}",
            "GitHub Refresh Token",
            Severity::High,
        ),
        (
            r"github_pat_[A-Za-z0-9]{22}_[A-Za-z0-9]{59}",
            "GitHub Fine-Grained PAT",
            Severity::High,
        ),
        (
            r"glpat-[A-Za-z0-9\-]{20,}",
            "GitLab Personal Access Token",
            Severity::High,
        ),
        (
            r"\b(?:glrt|glrtr|gloas|gldt|glcbt|glptt|glft|glimt|glagent|glwt|glsoat|glffct)-[A-Za-z0-9_\-]{20,}",
            "GitLab Token",
            Severity::High,
        ),
        (
            r"ATATT3[A-Za-z0-9_\-=]{100,}",
            "Atlassian/Jira API Token",
            Severity::High,
        ),
        (r"dop_v1_[a-f0-9]{64}", "DigitalOcean PAT", Severity::High),
        (r"dapi[a-f0-9]{32}", "Databricks API Token", Severity::High),
        (
            r"LTAI[a-z0-9]{20}",
            "Alibaba Cloud Access Key",
            Severity::High,
        ),
        (
            r"dckr_pat_[a-zA-Z0-9_-]{20,}",
            "Docker Hub PAT",
            Severity::High,
        ),
        (
            r"pscale_tkn_[a-zA-Z0-9_=-]{32,}",
            "PlanetScale Token",
            Severity::High,
        ),
        (r"sbp_[a-f0-9]{40,}", "Supabase PAT", Severity::High),
        (
            r"dt0c01\.[a-z0-9]{24}\.[a-z0-9]{64}",
            "Dynatrace API Token",
            Severity::High,
        ),
        (r"pul-[a-f0-9]{40}", "Pulumi API Token", Severity::High),
        (
            r"AKCp[A-Za-z0-9]{69}",
            "JFrog Artifactory Token",
            Severity::High,
        ),
        (r"ntn_[a-zA-Z0-9]{40,}", "Notion API Token", Severity::High),
        (r"figd_[a-zA-Z0-9_-]{40,}", "Figma PAT", Severity::High),
        (
            r"EAA[MC][a-zA-Z0-9]{100,}",
            "Facebook Page Access Token",
            Severity::High,
        ),
        // ── Chat / SaaS tokens ──
        (
            r"xox[bpras]-[A-Za-z0-9\-]{10,}",
            "Slack Token",
            Severity::High,
        ),
        (
            r"https://hooks\.slack\.com/services/T[A-Za-z0-9]+/B[A-Za-z0-9]+/[A-Za-z0-9]+",
            "Slack Webhook URL",
            Severity::High,
        ),
        (
            r"xapp-\d-[A-Z0-9]{9,}-\d{10,}-[a-f0-9]{64}",
            "Slack app token",
            Severity::High,
        ),
        // ── Other keys with a form of their own ──
        (
            r"GOCSPX-[A-Za-z0-9_-]{28}",
            "Google OAuth client secret",
            Severity::High,
        ),
        (
            r"\bwhsec_[A-Za-z0-9+/]{32,}",
            "Stripe webhook secret",
            Severity::High,
        ),
        (
            r"\bsk-(?:admin-[A-Za-z0-9_-]{20,}|[A-Za-z0-9]{20})T3BlbkFJ[A-Za-z0-9_-]{20,}",
            "OpenAI API Key",
            Severity::Critical,
        ),
        (
            r"\bsk\.eyJ[A-Za-z0-9_-]{40,}\.[A-Za-z0-9_-]{22}",
            "Mapbox secret token",
            Severity::High,
        ),
        (
            r"sntry(?:u_[a-f0-9]{64}|s_eyJ[A-Za-z0-9+/=_-]{60,})",
            "Sentry auth token",
            Severity::High,
        ),
        (
            r"PMAK-[a-f0-9]{24}-[a-f0-9]{34}",
            "Postman API Key",
            Severity::High,
        ),
        (
            r"pat[A-Za-z0-9]{14}\.[a-f0-9]{64}",
            "Airtable token",
            Severity::High,
        ),
        (
            r"xkeysib-[a-f0-9]{64}-[A-Za-z0-9]{16}",
            "Brevo API Key",
            Severity::High,
        ),
        (
            r"[0-9a-f]{32}-us[0-9]{1,2}",
            "Mailchimp API Key",
            Severity::High,
        ),
        (
            r"[A-Za-z0-9]{14}\.atlasv1\.[A-Za-z0-9_-]{60,}",
            "Terraform Cloud token",
            Severity::High,
        ),
        (
            r"cloudinary://[0-9]{15}:[A-Za-z0-9_-]{27}@[a-z0-9_-]+",
            "Cloudinary URL",
            Severity::High,
        ),
        // ── Generic secrets ──
        (
            r#"(?i)\b(?:api[_-]?key|apikey|api[_-]?secret)\b["']?\s*[:=]\s*["']?([A-Za-z0-9_\-]{20,})"#,
            "API Key/Secret pattern",
            Severity::Medium,
        ),
        // Only with key material after the header, as the map reads it: a PEM
        // parser in a script carries the bare header as a constant.
        (
            r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |ENCRYPTED |PGP )?PRIVATE KEY(?: BLOCK)?-----(?:\\[rn]|\s)*([A-Za-z0-9+/]{40})",
            "Private Key",
            Severity::High,
        ),
        (
            r#"(?i)(?:\b|[_-])(?:password|passwd|pwd)\b\s*["']?\s*[:=]\s*(?:"([^"]{4,})"|'([^']{4,})'|([^\s"'<>{}]{4,}))"#,
            "Password",
            Severity::High,
        ),
        (
            r#"(?i)\b(?:secret[_-]?key|client[_-]?secret|auth[_-]?token|access[_-]?token)\b["']?\s*[:=]\s*["']?([A-Za-z0-9_\-/+=]{16,})"#,
            "Secret/Token pattern",
            Severity::Medium,
        ),
        // ── Payment / SaaS tokens ──
        (
            r"sk_live_[0-9a-zA-Z]{24,}",
            "Stripe Secret Key",
            Severity::Critical,
        ),
        (
            r"rk_live_[0-9a-zA-Z]{24,}",
            "Stripe Restricted Key",
            Severity::High,
        ),
        // Not `sq0idp-`, the ID of an application, which its pages have.
        (
            r"sq0(?:atp|csp)-[0-9A-Za-z\-_]{22,}",
            "Square Access Token",
            Severity::High,
        ),
        (
            r"shpat_[a-fA-F0-9]{32}",
            "Shopify Admin Token",
            Severity::High,
        ),
        (
            r"shpss_[a-fA-F0-9]{32}",
            "Shopify Shared Secret",
            Severity::High,
        ),
        // ── Communication / Messaging tokens ──
        (
            r"SG\.[A-Za-z0-9_-]{22}\.[A-Za-z0-9_-]{43}",
            "SendGrid API Key",
            Severity::High,
        ),
        (r"key-[0-9a-zA-Z]{32}", "Mailgun API Key", Severity::High),
        (
            r"[0-9]+:AA[A-Za-z0-9_-]{33}",
            "Telegram Bot Token",
            Severity::High,
        ),
        (
            r"[MN][A-Za-z0-9]{23}\.[a-zA-Z0-9_-]{6}\.[a-zA-Z0-9_-]{27}",
            "Discord Bot Token",
            Severity::High,
        ),
        (
            r"https://discord(?:app)?\.com/api/webhooks/[0-9]+/[a-zA-Z0-9_-]+",
            "Discord Webhook URL",
            Severity::High,
        ),
        // ── Infrastructure / DevOps secrets ──
        (
            r"hvs\.[a-zA-Z0-9_-]{90,}",
            "Hashicorp Vault Token",
            Severity::High,
        ),
        (r"dp\.pt\.[a-z0-9]{43}", "Doppler API Token", Severity::High),
        (r"lin_api_[a-zA-Z0-9]{40}", "Linear API Key", Severity::High),
        // ── Monitoring / Observability ──
        (
            r"NRAK-[A-Z0-9]{27}",
            "New Relic User API Key",
            Severity::High,
        ),
        (
            r"NRII-[a-zA-Z0-9]{32}",
            "New Relic Insert Key",
            Severity::High,
        ),
        (
            r"glc_[A-Za-z0-9+/]{32,}",
            "Grafana Cloud Token",
            Severity::High,
        ),
        (
            r"glsa_[A-Za-z0-9]{32}_[A-Fa-f0-9]{8}",
            "Grafana Service Account Token",
            Severity::High,
        ),
        // ── Database connection strings ──
        (
            r#"mongodb(?:\+srv)?://[^\s'"]{10,}"#,
            "MongoDB connection string",
            Severity::High,
        ),
        (
            r#"postgres(?:ql)?://[^\s'"]{10,}"#,
            "PostgreSQL connection string",
            Severity::High,
        ),
        (
            r#"mysql://[^\s'"]{10,}"#,
            "MySQL connection string",
            Severity::High,
        ),
        (
            r#"redis://[^\s'"]{10,}"#,
            "Redis connection string",
            Severity::High,
        ),
        (
            r#"amqps?://[^\s'"]{10,}"#,
            "AMQP connection string",
            Severity::High,
        ),
        // ── Package registry tokens ──
        (r"npm_[A-Za-z0-9]{36}", "npm Access Token", Severity::High),
        (r"pypi-[A-Za-z0-9_-]{50,}", "PyPI API Token", Severity::High),
        // ── Cloud / Infrastructure ──
        (
            r"(?i)heroku[a-z0-9_ .\-,]{0,25}[=:]\s*([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})",
            "Heroku API Key",
            Severity::High,
        ),
        (
            r"(?i)(?:AccountKey|SharedAccessKey)\s*=\s*([A-Za-z0-9+/=]{40,})",
            "Azure Storage/SAS Key",
            Severity::High,
        ),
        // ── Sensitive file paths ──
        (
            r"(?i)/\.(?:env|git|svn|htpasswd|htaccess|DS_Store|aws/credentials|npmrc|dockerenv)\b",
            "Sensitive file path",
            Severity::Info,
        ),
        // ── Credit card patterns (basic) ──
        (
            r"\b4[0-9]{3}[\s-]?[0-9]{4}[\s-]?[0-9]{4}[\s-]?[0-9]{4}\b",
            "Possible Visa card number",
            Severity::High,
        ),
        (
            r"\b5[1-5][0-9]{2}[\s-]?[0-9]{4}[\s-]?[0-9]{4}[\s-]?[0-9]{4}\b",
            "Possible Mastercard number",
            Severity::High,
        ),
    ];

    static COMPILED: LazyLock<Vec<Option<Regex>>> = LazyLock::new(|| {
        PATTERNS
            .iter()
            .map(|&(pattern, _, _)| Regex::new(pattern).ok())
            .collect()
    });
    (PATTERNS, &COMPILED)
}

/// Where a text has a secret, by its form, but for the first four letters, which
/// tell its kind: for a report, whose reader has to know that it is there. One
/// that only its name tells is among them where the finding with this `title` is
/// about that kind. Whether a match can be a secret at all is not asked here.
pub(crate) fn secrets_in(text: &str, title: &str) -> Vec<std::ops::Range<usize>> {
    static JWT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"eyJ[A-Za-z0-9_-]{10,}(?:\.|%2[eE])[A-Za-z0-9_-]+(?:\.|%2[eE])[A-Za-z0-9_-]*")
            .expect("valid JWT pattern")
    });
    static RESIDENT_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b([0-9]{6})-([0-9]{7})\b").expect("valid resident number pattern")
    });
    let (mut found, mut whole) = (Vec::new(), Vec::new());
    let (patterns, compiled) = secret_patterns();
    for (&(_, label, _), pattern) in patterns.iter().zip(compiled) {
        let by_name =
            label == "Password" || is_generic_secret_label(label) || is_card_number_label(label);
        if label == "Sensitive file path" || by_name && !title.starts_with(label) {
            continue;
        }
        for captures in pattern.iter().flat_map(|it| it.captures_iter(text)) {
            let mut groups = captures.iter().skip(1).flatten();
            let secret = groups.next().or(captures.get(0)).expect("whole match");
            let (start, rest) = (secret.start(), &text[secret.end()..]);
            // `const password: string = `
            if ["String", "str", "string"].contains(&secret.as_str()) {
                continue;
            }
            if label == "Private Key" {
                let end = rest.find("-----END").unwrap_or(rest.len());
                let key = text[start..secret.end() + end].trim_end();
                let key = key.trim_end_matches("\\n").trim_end_matches("\\r");
                whole.push(start..start + key.len());
                continue;
            }
            let goes_on = |letter: char| letter.is_ascii_alphanumeric() || "_-+/=".contains(letter);
            let more = rest.find(|letter| !goes_on(letter)).unwrap_or(rest.len());
            // The beginning of a password tells no kind, and helps to guess it.
            let to = if label == "Password" {
                &mut whole
            } else {
                &mut found
            };
            to.push(start..secret.end() + more);
        }
    }
    let passwords = CONNECTION_STRING_PASSWORD.captures_iter(text);
    whole.extend(passwords.map(|it| it.name("value").expect("a password").range()));
    found.extend(JWT.find_iter(text).map(|it| it.range()));
    found.extend(leaks::aws_key(text).map(|(_, secret)| secret));
    if title == leaks::RESIDENT_NUMBER {
        let numbers = RESIDENT_NUMBER.captures_iter(text);
        whole.extend(numbers.flat_map(|it| [1, 2].map(|half| it.get(half).expect("half").range())));
    }
    for secret in &mut found {
        // The beginning of a short one is too much of it.
        if secret.len() >= 16 {
            let mut letters = text[secret.clone()].char_indices();
            secret.start += letters.nth(4).map_or(0, |(at, _)| at);
        }
    }
    found.extend(whole);
    // Whatever a comment says about a password can be one.
    if let Some(word) = title.strip_prefix("HTML comment contains '") {
        let word = word.trim_end_matches('\'').as_bytes();
        for (open, _) in text.match_indices("<!--") {
            let start = open + 4;
            let end = text[start..].find("-->");
            let end = end.map_or(text.len(), |end| start + end);
            if let Some(at) = find_ascii_ci(&text.as_bytes()[start..end], word) {
                found.extend([start..start + at, start + at + word.len()..end]);
            }
        }
    }
    // A name and its password in the header of a request, or in a call of curl.
    static BASIC: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\bbasic +([a-z0-9+/]{6,}={0,2})").expect("valid header"));
    let of_a_name = |it: &str| STANDARD.decode(it).is_ok_and(|it| it.contains(&b':'));
    let pairs = BASIC.captures_iter(text).filter_map(|it| it.get(1));
    found.extend(
        pairs
            .filter(|it| of_a_name(it.as_str()))
            .map(|it| it.range()),
    );
    found
}

/// The words that each of the 64 secret patterns, a connection string's password
/// and an internal IP need, as they are and in any case, with the pattern of each.
/// Patterns without one (Discord Bot Token, Visa, Mastercard) are looked for by
/// their bytes, so a body with none of all this runs no pattern.
struct SensitivePrefilter {
    exact: (Vec<String>, Vec<usize>),
    folded: (Vec<String>, Vec<usize>),
    discord_idx: Option<usize>,
    visa_idx: Option<usize>,
    mastercard_idx: Option<usize>,
    unanchored: Vec<usize>,
    unicode_ci_fallback: Vec<usize>,
    total: usize,
}
static SENSITIVE_PREFILTER: LazyLock<SensitivePrefilter> = LazyLock::new(|| {
    let (patterns, _) = secret_patterns();
    let conn_idx = patterns.len();
    let ip_idx = patterns.len() + 1;
    let total = patterns.len() + 2;
    let mut exact_lits: Vec<String> = Vec::new();
    let mut exact_owners: Vec<usize> = Vec::new();
    let mut folded_lits: Vec<String> = Vec::new();
    let mut folded_owners: Vec<usize> = Vec::new();
    let mut unanchored: Vec<usize> = Vec::new();
    let mut unicode_ci_fallback: Vec<usize> = Vec::new();
    let mut discord_idx = None;
    let mut visa_idx = None;
    let mut mastercard_idx = None;

    for (idx, &(pattern, label, _)) in patterns.iter().enumerate() {
        match label {
            "Discord Bot Token" => {
                discord_idx = Some(idx);
                continue;
            }
            "Possible Visa card number" => {
                visa_idx = Some(idx);
                continue;
            }
            "Possible Mastercard number" => {
                mastercard_idx = Some(idx);
                continue;
            }
            "AWS Secret Access Key" => {
                for lit in ["aws_secret", "secretaccesskey"] {
                    folded_lits.push(lit.to_string());
                    folded_owners.push(idx);
                }
                unicode_ci_fallback.push(idx);
                continue;
            }
            "GitLab Token" => {
                for lit in [
                    "glrt-", "glrtr-", "gloas-", "gldt-", "glcbt-", "glptt-", "glft-", "glimt-",
                    "glagent-", "glwt-", "glsoat-", "glffct-",
                ] {
                    exact_lits.push(lit.to_string());
                    exact_owners.push(idx);
                }
                continue;
            }
            "API Key/Secret pattern" => {
                for lit in [
                    "api_key",
                    "api-key",
                    "apikey",
                    "api_secret",
                    "api-secret",
                    "apisecret",
                ] {
                    folded_lits.push(lit.to_string());
                    folded_owners.push(idx);
                }
                unicode_ci_fallback.push(idx);
                continue;
            }
            "Password" => {
                for lit in ["password", "passwd", "pwd"] {
                    folded_lits.push(lit.to_string());
                    folded_owners.push(idx);
                }
                unicode_ci_fallback.push(idx);
                continue;
            }
            "Secret/Token pattern" => {
                for lit in [
                    "secret_key",
                    "secret-key",
                    "secretkey",
                    "client_secret",
                    "client-secret",
                    "clientsecret",
                    "auth_token",
                    "auth-token",
                    "authtoken",
                    "access_token",
                    "access-token",
                    "accesstoken",
                ] {
                    folded_lits.push(lit.to_string());
                    folded_owners.push(idx);
                }
                unicode_ci_fallback.push(idx);
                continue;
            }
            "Azure Storage/SAS Key" => {
                for lit in ["accountkey", "sharedaccesskey"] {
                    folded_lits.push(lit.to_string());
                    folded_owners.push(idx);
                }
                unicode_ci_fallback.push(idx);
                continue;
            }
            "Sensitive file path" => {
                for lit in [
                    "/.env",
                    "/.git",
                    "/.svn",
                    "/.htpasswd",
                    "/.htaccess",
                    "/.ds_store",
                    "/.aws/credentials",
                    "/.npmrc",
                    "/.dockerenv",
                ] {
                    folded_lits.push(lit.to_string());
                    folded_owners.push(idx);
                }
                unicode_ci_fallback.push(idx);
                continue;
            }
            _ => {}
        }
        match crate::service_map_servers::extract_required_ascii_literals(pattern) {
            Some((lits, false, _)) => {
                for lit in lits {
                    exact_lits.push(lit);
                    exact_owners.push(idx);
                }
            }
            Some((lits, true, unicode_fold)) => {
                for lit in lits {
                    folded_lits.push(lit);
                    folded_owners.push(idx);
                }
                if unicode_fold {
                    unicode_ci_fallback.push(idx);
                }
            }
            None => unanchored.push(idx),
        }
    }
    // Connection string password requires `password` or `pwd` (ASCII-CI) AND `;`.
    for lit in ["password", "pwd"] {
        folded_lits.push(lit.to_string());
        folded_owners.push(conn_idx);
    }
    unicode_ci_fallback.push(conn_idx);
    // Internal IP requires `10.`, `172.`, or `192.168.`.
    for lit in ["10.", "172.", "192.168."] {
        exact_lits.push(lit.to_string());
        exact_owners.push(ip_idx);
    }

    SensitivePrefilter {
        exact: (exact_lits, exact_owners),
        folded: (folded_lits, folded_owners),
        discord_idx,
        visa_idx,
        mastercard_idx,
        unanchored,
        unicode_ci_fallback,
        total,
    }
});

fn check_sensitive_data(
    record: &TransactionRecord,
    words: &FirstWords,
    findings: &mut Vec<ScannerFinding>,
) {
    let response = match &record.response {
        Some(r) => r,
        None => return,
    };

    // Skip binary bodies — regex hits on base64-encoded images/fonts are false positives
    if is_binary_body(response) {
        return;
    }

    let body = &response.body_preview;
    if body.is_empty() {
        return;
    }
    let script = javascript_or_css_response(record, response);
    let essence = response_mime_essence(response);
    let page = matches!(essence.as_str(), "text/html" | "application/xhtml+xml");
    let answer = Answer::new(record, response);
    // A file for the browser is code, whatever a fence looks like in it.
    let is_for_a_reader = |at: usize| !script && answer.is_for_a_reader(at);

    let (patterns, compiled) = secret_patterns();
    let pf = &*SENSITIVE_PREFILTER;
    let conn_idx = patterns.len();
    let ip_idx = patterns.len() + 1;
    let mut candidate = vec![false; pf.total];
    let exact = pf.exact.1.iter().zip(words.which(Of::Secrets));
    let folded = pf.folded.1.iter().zip(words.which(Of::SecretsInAnyCase));
    for (&idx, &seen) in exact.chain(folded) {
        candidate[idx] |= seen;
    }
    // Unicode `(?i)` only folds two non-ASCII code points into ASCII letters:
    // U+017F (`ſ` -> s) and U+212A (`K` -> k). Other non-ASCII text (Hangul,
    // CJK, emoji, punctuation) never needs the Unicode case-fold fallback.
    if !body.is_ascii() && (body.contains('\u{017f}') || body.contains('\u{212a}')) {
        for &idx in &pf.unicode_ci_fallback {
            candidate[idx] = true;
        }
    }
    for &idx in &pf.unanchored {
        candidate[idx] = true;
    }
    // Fast structural byte precheck for Discord Bot Token:
    // `[MN][A-Za-z0-9]{23}\.[a-zA-Z0-9_-]{6}\.[a-zA-Z0-9_-]{27}`.
    if let Some(d_idx) = pf.discord_idx {
        let bytes = body.as_bytes();
        if bytes.len() >= 59 {
            let mut i = 24;
            let limit = bytes.len() - 34;
            while i < limit {
                if bytes[i] == b'.' && bytes[i + 7] == b'.' && matches!(bytes[i - 24], b'M' | b'N')
                {
                    candidate[d_idx] = true;
                    break;
                }
                i += 1;
            }
        }
    }
    // Fast 4-digit prefix precheck for Visa (4ddd) and Mastercard (5[1-5]dd),
    // skipped entirely on scripts where card findings are suppressed anyway.
    if !script && body.len() >= 16 {
        let bytes = body.as_bytes();
        let mut need_visa = pf.visa_idx.is_some();
        let mut need_mc = pf.mastercard_idx.is_some();
        let mut i = 0;
        let limit = bytes.len().saturating_sub(15);
        while i < limit && (need_visa || need_mc) {
            let b = bytes[i];
            if need_visa
                && b == b'4'
                && bytes[i + 1].is_ascii_digit()
                && bytes[i + 2].is_ascii_digit()
                && bytes[i + 3].is_ascii_digit()
            {
                if let Some(v_idx) = pf.visa_idx {
                    candidate[v_idx] = true;
                }
                need_visa = false;
            } else if need_mc
                && b == b'5'
                && matches!(bytes[i + 1], b'1'..=b'5')
                && bytes[i + 2].is_ascii_digit()
                && bytes[i + 3].is_ascii_digit()
            {
                if let Some(m_idx) = pf.mastercard_idx {
                    candidate[m_idx] = true;
                }
                need_mc = false;
            }
            i += 1;
        }
    }

    let mut without_target = None;
    let mut token_grant = None;
    let has_one = words.has(Of::AwsKeys);
    let aws_key = has_one.then(|| leaks::aws_key(body)).flatten();
    // A connection string's password is reported with the string it opens.
    let connections = if candidate[conn_idx] && body.as_bytes().contains(&b';') {
        connection_string_password_matches(body)
    } else {
        Vec::new()
    };
    for (idx, &is_cand) in candidate[..patterns.len()].iter().enumerate() {
        if !is_cand {
            continue;
        }
        let &(_, label, ref severity) = &patterns[idx];
        if script && is_card_number_label(label) {
            continue;
        }
        if let Some(re) = &compiled[idx] {
            let listed = findings.len();
            let of_an_account = label == "Private Key"
                && re
                    .find(body)
                    .is_some_and(|m| leaks::is_a_service_account(body, m.start()));
            let label = match of_an_account {
                true => "Google Cloud service account key",
                false => label,
            };
            let title = format!("{label} detected in response");
            let detail = format!(
                "{label} found in response body. This may expose sensitive information to clients."
            );
            if label == "Password" {
                let (mut refused, mut left) = (None, MOST_SEARCHED);
                for span in password_response_matches(body, script, re, &connections) {
                    let text = &body[span.clone()];
                    // `"password":` of a user, and no setting in a string.
                    let is_a_field = text.split_once('"').is_some_and(|(key, after)| {
                        !key.contains([':', '=', '\\']) && after.trim_start().starts_with(':')
                    });
                    // Most are samples, but a manual inside has real ones.
                    let shown = is_api_description(body)
                        || ((page || !is_a_field) && is_for_a_reader(span.start));
                    let value = text.split_once([':', '=']).map_or(text, |it| it.1);
                    let value = value.trim_matches([' ', '\t', '"', '\'', '\\']);
                    let value = value.split('\\').next().unwrap_or(value);
                    let sent = refused.get_or_insert_with(|| refused_with_a_password(record));
                    if let Some(sent) = sent {
                        left = left.saturating_sub(sent.len());
                        // `password=…&next=/` of an address that comes back.
                        if left > 0 && !sent.contains(value.split('&').next().unwrap_or(value)) {
                            continue;
                        }
                    }
                    // An assistant streams what it writes, and a sample has a
                    // word that nobody uses. A note of a person can have one.
                    if !is_a_field && answer.is_a_stream_of_an_assistant()
                        || shown
                            && (page || answer.is_in_a_fence(span.start))
                            && (reads_as_words(value)
                                || value.bytes().all(|it| it.is_ascii_lowercase()))
                    {
                        continue;
                    }
                    let (severity, detail) = match shown {
                        true => (
                            &Severity::Low,
                            format!("{detail} It stands in a sample, so it may be made up."),
                        ),
                        false => (severity, detail.clone()),
                    };
                    if !list_secret(record, findings, listed, severity, &title, &detail, span) {
                        break;
                    }
                }
                continue;
            }
            let mut more = HashSet::new();
            let mut granted = Vec::new();
            for captures in re.captures_iter(body) {
                let Some(m) = captures.get(0) else {
                    continue;
                };
                if !is_database_connection_label(label)
                    && !is_card_number_label(label)
                    && stands_in_for_a_secret(m.as_str())
                {
                    continue;
                }
                // Reported with its ID.
                if aws_key
                    .as_ref()
                    .is_some_and(|(_, secret)| m.range().contains(&secret.start))
                {
                    continue;
                }
                if is_generic_secret_label(label)
                    && !generic_secret_candidate_looks_like_secret(&captures)
                {
                    continue;
                }
                // An answer that grants the client a token is how token
                // sign-in works: that token is the client's own, as a session
                // cookie is. A secret is never the client's.
                if label == "Secret/Token pattern"
                    && ["access", "auth"]
                        .iter()
                        .any(|key| m.as_str().to_ascii_lowercase().starts_with(key))
                {
                    if *token_grant.get_or_insert_with(|| grants_a_token(body)) {
                        continue;
                    }
                    // The one in a configuration is the service's.
                    let before = previous_char_boundary(body, m.start().saturating_sub(80));
                    let before = &body[before..m.start()];
                    // The one of a shop opens what the shop shows to anybody.
                    if before.contains("shopify-features") {
                        continue;
                    }
                    // Farther away stand the settings of a person.
                    let near = previous_char_boundary(body, m.start().saturating_sub(40));
                    let near = &body[near..m.start()];
                    let of_a_config = ["config", "setting", "env"]
                        .iter()
                        .any(|name| contains_ascii_ci(near, name));
                    if !script && !page && !of_a_config {
                        granted.push(m);
                        continue;
                    }
                }
                // A page or a script hands its SDK keys to every visitor; there
                // only a key named a secret is worth a finding.
                if label == "API Key/Secret pattern"
                    && (script || page)
                    && !body[m.start()..captures.get(1).map_or(m.end(), |value| value.start())]
                        .to_ascii_lowercase()
                        .contains("secret")
                {
                    continue;
                }
                // A script's sixteen digits are an ID or a test number.
                if is_card_number_label(label)
                    && (script
                        || !luhn_valid(m.as_str())
                        || card_number_is_known_test(m.as_str())
                        || !card_number_match_has_payment_context(body, &m)
                        // The head of a UUID: `41234567-1234-1234-…`.
                        || body[m.end()..].starts_with('-')
                        || body[..m.start()].ends_with('-'))
                {
                    continue;
                }
                if is_database_connection_label(label)
                    && !database_connection_string_has_credentials(m.as_str())
                {
                    continue;
                }
                // A real token mixes cases and digits; a run of letters after
                // `EAA` is a minified identifier or part of a blob.
                if label == "Facebook Page Access Token"
                    && (!token_mixes_cases_and_digits(m.as_str()) || has_a_long_run(m.as_str()))
                {
                    continue;
                }
                // GitLab writes the token of the reader's own feed, and of mail to a
                // project, in each page of issues.
                if label == "GitLab Token"
                    && ["glft-", "glimt-"]
                        .iter()
                        .any(|it| m.as_str().starts_with(it))
                {
                    continue;
                }
                // As the documentation of AWS writes its samples.
                if label == "AWS Secret Access Key" && m.as_str().contains("EXAMPLE") {
                    continue;
                }
                if label.starts_with("GitHub ") && !github_checksum_holds(body, &m) {
                    continue;
                }
                if label == "Mailgun API Key" && !mailgun_key_match_has_context(body, &m) {
                    continue;
                }
                if matches!(
                    label,
                    "Replicate API Token" | "Airtable token" | "Mailchimp API Key"
                ) && !token_has_boundaries(body, &m)
                {
                    continue;
                }
                // A 404 that names the path it could not find repeats `/.svn`.
                if label == "Sensitive file path"
                    && (sensitive_file_path_match_is_template(body, &m)
                        || !leads_to_a_file(body, m.start())
                        || (record.status.unwrap_or(0) < 400 && is_for_a_reader(m.start()))
                        || without_target
                            .get_or_insert_with(|| {
                                without_request_target(record, body.to_ascii_lowercase())
                            })
                            .as_bytes()[m.range()]
                        .iter()
                        .all(|byte| *byte == b' '))
                {
                    continue;
                }
                // Skip matches embedded inside base64 strings (false positives from
                // base64-encoded ad payloads, tracking pixels, etc. in JSON responses)
                if is_embedded_in_base64(body, &m) {
                    continue;
                }
                // A list with a key in each row is one thing to look at.
                if is_generic_secret_label(label) && findings.len() > listed {
                    more.insert(m.as_str());
                    continue;
                }
                if !list_secret(
                    record,
                    findings,
                    listed,
                    severity,
                    &title,
                    &detail,
                    m.range(),
                ) {
                    break;
                }
            }
            // One or two are the client's own, however the API names them.
            // More are other clients'.
            let distinct: HashSet<&str> = granted.iter().map(|m| m.as_str()).collect();
            if distinct.len() > 2 {
                if findings.len() == listed {
                    let first = granted[0].range();
                    list_secret(record, findings, listed, severity, &title, &detail, first);
                }
                more.extend(distinct);
            }
            count_the_others(&mut findings[listed..], more, "");
        }
    }

    let listed = findings.len();
    for span in connections {
        if !list_secret(
            record,
            findings,
            listed,
            &Severity::High,
            "Connection string with password detected in response",
            "A database connection string with its password was found in the response body. Anyone who reads it can log in to the database it names.",
            span,
        ) {
            break;
        }
    }
    if candidate[ip_idx] {
        check_internal_ip_disclosure(record, body, findings);
    }
    if let Some((id, _)) = aws_key {
        findings.push(leaks::aws_key_finding(record, body, id));
    }
    if !script {
        findings.extend(leaks::resident_numbers(record, response));
    }
}

/// Says in the finding that stands for them how many more values there are, with
/// the word of `at_least` before the number.
fn count_the_others(listed: &mut [ScannerFinding], mut values: HashSet<&str>, word: &str) {
    let Some(finding) = listed.first_mut() else {
        return;
    };
    values.retain(|value| truncate_evidence(value, 80) != finding.evidence);
    if !values.is_empty() {
        finding.detail += &format!(" The answer has {word}{} more.", values.len());
    }
}

/// The last six characters of a token of GitHub's are the checksum of the
/// thirty before them. A longer one is of another form.
fn github_checksum_holds(body: &str, m: &regex::Match<'_>) -> bool {
    let Some(token) = m.as_str().get(4..).filter(|token| token.len() == 36) else {
        return true;
    };
    let goes_on = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_';
    body.as_bytes().get(m.end()).is_some_and(goes_on)
        || token[30..] == github_checksum(&token[..30])
}

/// CRC-32 in six digits of base 62.
fn github_checksum(text: &str) -> String {
    const DIGITS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut crc = flate2::Crc::new();
    crc.update(text.as_bytes());
    let digit = |place: u32| DIGITS[(crc.sum() / 62u32.pow(place) % 62) as usize] as char;
    (0..6).rev().map(digit).collect()
}

/// Whether a key shows only how one looks: a run of `x`, the digits in their
/// order to the end, or a value that RFC 6749 prints.
fn stands_in_for_a_secret(value: &str) -> bool {
    const PRINTED: [&str; 4] = [
        "2YotnFZFEjr1zCsicMWpAA",
        "tGzv3JOkF0XG5Qx2TlKWIA",
        "7Fjfp0ZBr1KtDRbnfVdmIw",
        "gX1fBat3bV",
    ];
    let mut plain = value.to_ascii_lowercase();
    plain.retain(|letter| letter.is_ascii_alphanumeric());
    plain.contains("xxxxxxxxxx")
        || plain.ends_with("0123456789abcdef")
        || PRINTED.iter().any(|sample| value.ends_with(sample))
}

/// Whether a body describes an API: OpenAPI and Swagger say so first.
fn is_api_description(body: &str) -> bool {
    static NAMES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?m)(?:^|[{,\s])"?(?:openapi|swagger)"?\s*:\s*["']?[23]\."#)
            .expect("valid description pattern")
    });
    NAMES.is_match(&body[..next_char_boundary(body, body.len().min(400))])
}

/// Ten times the same character: zero bytes in Base64, or a stand-in.
fn has_a_long_run(token: &str) -> bool {
    token
        .as_bytes()
        .chunk_by(|a, b| a == b)
        .any(|run| run.len() >= 10)
}

const CONNECTION_STRING_PASSWORD_PATTERN: &str = r#"(?i)\b(?:data source|server|address|addr|network address|host)\s*=\s*[^;"'<>\r\n]{1,200};(?:[^"'<>\r\n;]{1,120};){0,12}\s*(?P<key>password|pwd)\s*=\s*(?P<value>[^;"'<>\s]{3,})"#;

/// An ADO.NET or ODBC connection string with its password, as `web.config`
/// and `appsettings.json` hold them: `Server=db;User ID=sa;Password=…`. The
/// URI forms (`mysql://user:pass@host`) are the patterns above.
static CONNECTION_STRING_PASSWORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(CONNECTION_STRING_PASSWORD_PATTERN).unwrap());

/// The connection strings in `body` with a real password.
fn connection_string_password_matches(body: &str) -> Vec<std::ops::Range<usize>> {
    CONNECTION_STRING_PASSWORD
        .captures_iter(body)
        .filter(|captures| {
            // A key of a connection string is nothing's property. In a script
            // `t.host=e.host,…;…t.password=e.password` is a run of assignments.
            let of_an_object = |at: usize| body[..at].ends_with('.');
            let whole = captures.get(0).expect("whole match");
            let value = captures["value"].trim_matches(['"', '\'']);
            // A page that shows how to write the string puts a stand-in where
            // the password goes: a value that names the field (`myPassword`),
            // a template's variable (`${DB_PASS}`), or `<password>`, which a
            // page escapes. The Password rule passes over the same values.
            let lower = value.to_ascii_lowercase();
            let stands_in = lower.contains("password")
                || lower.contains("passwd")
                || lower.starts_with("&lt")
                || value.starts_with("${");
            !of_an_object(whole.start())
                && !of_an_object(captures.name("key").expect("password key").start())
                && !stands_in
                && !secret_candidate_is_masked(value)
                && !secret_candidate_is_placeholder(value)
        })
        .map(|captures| captures.get(0).expect("whole match").range())
        .collect()
}

// A supported token can occur inside a longer URL-safe opaque identifier.
// Inspect adjacent bytes without consuming delimiters or slicing UTF-8. Unicode
// prose remains a delimiter; ASCII hyphens conservatively count as continuation,
// even when a genuine token happens to touch hyphen punctuation.
fn token_has_boundaries(body: &str, m: &regex::Match<'_>) -> bool {
    let bytes = body.as_bytes();
    let adjacent = [
        m.start().checked_sub(1).and_then(|index| bytes.get(index)),
        bytes.get(m.end()),
    ];
    !adjacent
        .into_iter()
        .flatten()
        .any(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'_' | b'-'))
}

const INTERNAL_IP_PATTERN: &str = r"\b(?:10\.(?:25[0-5]|2[0-4]\d|1?\d?\d)\.(?:25[0-5]|2[0-4]\d|1?\d?\d)\.(?:25[0-5]|2[0-4]\d|1?\d?\d)|172\.(?:1[6-9]|2\d|3[01])\.(?:25[0-5]|2[0-4]\d|1?\d?\d)\.(?:25[0-5]|2[0-4]\d|1?\d?\d)|192\.168\.(?:25[0-5]|2[0-4]\d|1?\d?\d)\.(?:25[0-5]|2[0-4]\d|1?\d?\d))\b";

fn check_internal_ip_disclosure(
    record: &TransactionRecord,
    body: &str,
    findings: &mut Vec<ScannerFinding>,
) {
    static INTERNAL_ADDRESS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(INTERNAL_IP_PATTERN).unwrap());
    // A server that is itself inside names its neighbours.
    if INTERNAL_ADDRESS.is_match(&record.host) {
        return;
    }
    let listed = findings.len();
    let (mut seen, mut left) = (HashSet::new(), MOST_SEARCHED);
    let mut more = HashSet::new();
    for m in INTERNAL_ADDRESS.find_iter(body) {
        if is_embedded_in_base64(body, &m)
            || !internal_ip_match_has_network_context(body, &m)
            || !seen.insert(m.as_str())
            || request_names(record, m.as_str(), &mut left)
        {
            continue;
        }
        if findings.len() > listed {
            more.insert(m.as_str());
            continue;
        }
        list_secret(
            record,
            findings,
            listed,
            &Severity::Info,
            INTERNAL_IP,
            "The answer names an address of the internal network.",
            m.range(),
        );
    }
    count_the_others(&mut findings[listed..], more, at_least(left));
}

/// What stands before a number of values when nothing was `left` to look the
/// rest of them up.
fn at_least(left: usize) -> &'static str {
    if left == 0 {
        "at least "
    } else {
        ""
    }
}

/// How much of a request one rule searches for the values of the answer, all of
/// them together: 25 values in a request of 10 MB, 26,000 in one of 10 KB.
const MOST_SEARCHED: usize = 1 << 28;

/// Whether the client sent this itself, in the address, a header or the body.
/// True too when nothing is `left` to look for it: a value that nobody looked
/// up is no finding.
fn request_names(record: &TransactionRecord, value: &str, left: &mut usize) -> bool {
    let request = &record.request;
    let headers = request.headers.iter().map(|header| &header.value);
    let mut sent = [&record.path, &request.body_preview]
        .into_iter()
        .chain(headers);
    sent.any(|text| {
        *left = left.saturating_sub(text.len() + 1);
        *left == 0 || text.contains(value)
    })
}

fn internal_ip_match_has_network_context(body: &str, m: &regex::Match<'_>) -> bool {
    let before_start = previous_char_boundary(body, m.start().saturating_sub(96));
    let after_end = next_char_boundary(body, (m.end() + 32).min(body.len()));
    let before = body[before_start..m.start()].to_ascii_lowercase();
    let after = body[m.end()..after_end].to_ascii_lowercase();

    internal_ip_looks_like_url_endpoint(&before, &after)
        || internal_ip_has_labeled_network_context(&before)
}

fn internal_ip_looks_like_url_endpoint(before: &str, after: &str) -> bool {
    let before =
        before.trim_end_matches(|ch: char| ch.is_ascii_whitespace() || ch == '"' || ch == '\'');
    let after = after.trim_start();
    let has_url_prefix = ["http://", "https://", "ws://", "wss://", "ftp://", "//"]
        .iter()
        .any(|prefix| before.ends_with(prefix));
    if has_url_prefix {
        return true;
    }

    if let Some(rest) = after.strip_prefix(':') {
        return rest.chars().next().is_some_and(|ch| ch.is_ascii_digit());
    }
    after.starts_with('/') || after.starts_with('?')
}

fn internal_ip_has_labeled_network_context(before: &str) -> bool {
    let tokens = before
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'))
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    let recent = tokens.iter().rev().take(8).copied().collect::<Vec<_>>();
    if recent.iter().any(|token| {
        matches!(
            *token,
            "ip" | "addr"
                | "address"
                | "host"
                | "hostname"
                | "upstream"
                | "backend"
                | "proxy"
                | "gateway"
                | "endpoint"
                | "origin"
                | "dns"
                | "resolver"
                | "forwarded"
                | "remote"
                | "local"
                | "internal"
                | "private"
                | "intranet"
                | "listen"
                | "bind"
                | "target"
        )
    }) {
        return true;
    }

    let compact = recent
        .iter()
        .rev()
        .flat_map(|token| token.chars().filter(|ch| ch.is_ascii_alphanumeric()))
        .collect::<String>();
    [
        "internalip",
        "privateip",
        "ipaddress",
        "hostaddress",
        "serverip",
        "proxyip",
        "backendip",
        "upstreamip",
        "gatewayip",
        "remoteaddr",
        "localaddr",
    ]
    .iter()
    .any(|needle| compact.contains(needle))
}

fn captured_secret_value<'a>(captures: &regex::Captures<'a>) -> Option<&'a str> {
    captures
        .iter()
        .skip(1)
        .flatten()
        .map(|capture| capture.as_str().trim())
        .find(|value| !value.is_empty())
}

fn token_mixes_cases_and_digits(token: &str) -> bool {
    let body = token.get(4..).unwrap_or("");
    body.bytes().filter(u8::is_ascii_digit).count() >= 4
        && body.bytes().any(|byte| byte.is_ascii_uppercase())
        && body.bytes().any(|byte| byte.is_ascii_lowercase())
}

// Keep the old accepted candidates as a compatibility floor. Completing a
// quoted prefix can expose a suffix rejected by existing heuristics; that must
// improve evidence, not silently remove an already reported finding.
fn password_response_matches(
    body: &str,
    script: bool,
    legacy: &Regex,
    excluded: &[std::ops::Range<usize>],
) -> Vec<std::ops::Range<usize>> {
    // The name of a variable in `${DB_PASSWORD:postgres}`, and what stands in
    // for its value.
    let is_a_variable = |start: usize| {
        let before = &body[previous_char_boundary(body, start.saturating_sub(64))..start];
        let name = |it: char| it.is_ascii_alphanumeric() || matches!(it, '_' | '.' | '-');
        before.trim_end_matches(name).ends_with("${")
    };
    // A key inside the connection string is the string's own. Where its
    // value ends says nothing: the string's password stops at a `;`, and
    // this pattern reads on through `;Encrypt=True`, past the string's end.
    let is_excluded = |start: usize| {
        let next = excluded.partition_point(|range| range.end <= start);
        excluded.get(next).is_some_and(|range| range.start <= start) || is_a_variable(start)
    };
    let legacy_matches = legacy.captures_iter(body).filter_map(|captures| {
        let m = captures.get(0)?;
        // `DB_PASSWORD=` has none, and the next line is another setting.
        let is_of_the_next_line = captures.get(3).is_some_and(|value| {
            body[m.start()..value.start()].contains('\n') && value.as_str().contains(['=', ':'])
        });
        if is_of_the_next_line
            || !password_candidate_looks_like_secret(&captures, script)
            || is_embedded_in_base64(body, &m)
            || password_key_names_a_package(body, m.start())
        {
            return None;
        }
        let end = captures
            .get(1)
            .or(captures.get(2))
            .and_then(|value| password_quoted_end(body, value.start() - 1))
            .unwrap_or(m.end());
        // The fields of a line by their names: `name:password:UID:GID`.
        let is_a_field = body[..m.start()].ends_with(':')
            && body[..m.start() - 1].ends_with(|it: char| it.is_ascii_alphanumeric())
            && captures
                .get(3)
                .is_some_and(|value| value.as_str().contains(':'));
        if is_a_field || is_excluded(m.start()) {
            return None;
        }
        Some(m.start()..end)
    });

    // Discover keys independently: a rejected or malformed earlier literal
    // must not consume a later key. Only quoted candidates are supplemented;
    // the unquoted signature and its filtering remain on the legacy path.
    static HEADS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:\b|[_-])(?:password|passwd|pwd)\b\s*["']?\s*[:=]\s*["']"#)
            .expect("valid password key pattern")
    });
    let mut spans: Vec<_> = legacy_matches.collect();
    for head in HEADS.find_iter(body) {
        if password_key_names_a_package(body, head.start()) {
            continue;
        }
        let Some(end) = password_quoted_end(body, head.end() - 1) else {
            continue;
        };
        if is_excluded(head.start()) {
            continue;
        }
        let value = &body[head.end()..end - 1];
        // Preserve the regex's four raw Unicode scalars, then the existing
        // heuristic's eight raw UTF-8 bytes. Do not decode any escape spelling.
        if value.chars().take(4).count() == 4
            && password_value_looks_like_secret(value, true, script)
            && !is_span_embedded_in_base64(body, head.start(), end)
        {
            spans.push(head.start()..end);
        }
    }
    // `"input-password": "2015-07-29"`: when something was made or changed.
    static DAY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^[_-].*[:=]\s*["']?\d{4}-\d\d-\d\d(?:[T"'\s]|$)"#).expect("valid day")
    });
    spans.retain(|span| {
        !password_is_a_label_among_labels(body, span) && !DAY.is_match(&body[span.clone()])
    });
    // The sort is stable, so a legacy match goes before the literal at the same
    // key. A key inside a value that is listed is a part of that value.
    spans.sort_by_key(|span| span.start);
    let mut listed_to = 0;
    spans.retain(|span| {
        let apart = span.start >= listed_to;
        if apart {
            listed_to = span.end;
        }
        apart
    });
    spans
}

/// Whether the value is one word, `"password":"Passwort"`, in an object of
/// labels: at least three more, each beginning as a word that is shown does,
/// and nothing that a record of a user has, such as a number or an address.
fn password_is_a_label_among_labels(body: &str, span: &std::ops::Range<usize>) -> bool {
    static PAIR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""[^"\\]{1,80}"\s*:\s*(?:"((?:[^"\\]|\\.)*)"|[^\s"])"#)
            .expect("valid label pattern")
    });
    // The labels next to it are enough: a table can have thousands.
    const AROUND: usize = 1000;
    let value = body[span.clone()].trim_end_matches('"');
    let word = value.rsplit('"').next().unwrap_or(value);
    let mut letters = word.chars();
    if !letters
        .next()
        .is_some_and(|first| first.is_ascii_uppercase())
        || !letters.all(|letter| letter.is_ascii_lowercase())
    {
        return false;
    }
    let is_label = |label: &str| {
        let shown = |first: char| first.is_uppercase() || !first.is_ascii() || first == '\\';
        label.starts_with(shown)
            && !label.contains('@')
            && (label.contains('\\') || !label.contains(|letter: char| letter.is_ascii_digit()))
    };
    let from = previous_char_boundary(body, span.start.saturating_sub(AROUND));
    let to = next_char_boundary(body, (span.end + AROUND).min(body.len()));
    let before = &body[from..span.start];
    let before = &before[before.rfind(['{', '}']).map_or(0, |at| at + 1)..];
    let after = &body[span.end..to];
    let after = &after[..after.find(['{', '}']).unwrap_or(after.len())];
    let mut labels = 0;
    for pair in PAIR.captures_iter(before).chain(PAIR.captures_iter(after)) {
        match pair.get(1) {
            Some(label) if is_label(label.as_str()) => labels += 1,
            _ => return false,
        }
    }
    labels >= 3
}

// ASCII quote/backslash offsets are always UTF-8 boundaries. Each discovered
// opening quote follows ':'/'='/whitespace and is therefore unescaped. For
// either quote kind its next closing quote is no later than the next opener of
// that kind, so scans (including rejected/unterminated candidates) total O(n),
// rather than repeatedly scanning an unclosed suffix. No source is decoded.
fn password_quoted_end(body: &str, opening: usize) -> Option<usize> {
    let quote = body.as_bytes()[opening];
    let mut escaped = false;
    for (offset, &byte) in body.as_bytes()[opening + 1..].iter().enumerate() {
        if byte == quote && !escaped {
            return Some(opening + offset + 2);
        }
        escaped = byte == b'\\' && !escaped;
    }
    None
}

fn password_candidate_looks_like_secret(captures: &regex::Captures<'_>, script: bool) -> bool {
    let Some(value) = captured_secret_value(captures) else {
        return false;
    };
    let quoted = captures.get(1).or(captures.get(2)).is_some();
    // In a query string or a form the value ends at the next field: `pwd=1`
    // is a flag, whatever follows the `&`.
    let value = if quoted {
        value
    } else {
        value.split('&').next().unwrap_or(value)
    };
    password_value_looks_like_secret(value, quoted, script)
}

/// What a request sent, as it is and decoded, if a password was in it and the
/// server refused it. `"password":"too_short"` of such an answer says what is
/// wrong with it, but for a value that was sent.
fn refused_with_a_password(record: &TransactionRecord) -> Option<String> {
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        // In a query, a form of either kind, JSON and XML.
        Regex::new(r#"(?i)(?:password|passwd|pwd)[\w.%\]-]*["']?\s*[=:>\r\n]"#)
            .expect("valid name of a field")
    });
    if !matches!(record.status, Some(400..=499)) {
        return None;
    }
    let query = record.path.split_once('?').map_or("", |it| it.1);
    let mut sent = format!("{query}\n{}", record.request.body_preview);
    if !FIELD.is_match(&sent) {
        return None;
    }
    for (_, value) in returned_input::values(&record.path, &record.request) {
        sent = sent + "\n" + &value;
    }
    Some(sent)
}

/// `A,strength:E` and `null;const`: the scripts that stand in a page. And `string):`, the
/// type of an argument, which has letters alone.
fn is_minified_code(value: &str) -> bool {
    static CODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:[A-Za-z_$][\w$]{0,2},[A-Za-z_$][\w$]*[:,}]|(?:null|undefined|void 0)[;,})]|[A-Za-z_][A-Za-z_.\[\]]*\)(?:[^A-Za-z0-9]|$))",
        )
        .expect("valid code")
    });
    CODE.is_match(value)
}

/// `login(password: String!, email: String!)`, and the end of a line in a text of
/// JSON. A `!` at the end alone is no sign: `Welcome2024!` is a password.
fn is_an_argument_of_graphql(value: &str) -> bool {
    static TYPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:\[?[A-Z][A-Za-z_]*!\]?!?[,)]|String!\\[rn])")
            .expect("valid type of GraphQL")
    });
    TYPE.is_match(value)
}

/// Whether a setting says where its value is: a variable of the shell, or a
/// reference such as Terraform's `data.vault_secret.db.data["pw"]`.
fn names_the_place_of_a_value(value: &str) -> bool {
    static PLACE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:\$[A-Z][A-Z0-9_]+$|os\.(?:environ|getenv)\b|ENV(?:\[|\.fetch\b)|(?:config|data|env|local|params|process|secrets|self|settings|values|var|vars)\.[A-Za-z_]|(?:[A-Za-z_]\w*\.){2,}[A-Za-z_]\w*(?:\[|$))",
        )
        .expect("valid reference")
    });
    PLACE.is_match(value)
}

fn password_value_looks_like_secret(value: &str, quoted: bool, script: bool) -> bool {
    let value = value.trim();
    if value.len() < 8 {
        return false;
    }
    // Code, not a value: in a script anything unquoted (`e.password,text:…`);
    // anywhere an unquoted flag, comparison or call (`!0`, `==e.type`, `f(x)`),
    // or a quote closing a string before a concatenation (`"pw: "+e.pw`).
    if value.starts_with('+')
        || (!quoted
            && (script
                || names_the_place_of_a_value(value)
                || value.starts_with(['!', '='])
                || value.contains('(')
                || is_an_argument_of_graphql(value)
                || is_minified_code(value)))
    {
        return false;
    }
    // In a script a quote after the colon can close a string, and what runs
    // to the next quote is code: `…("password:"),a?t.format("…`.
    if script && quoted && value.starts_with([')', ',', ';', ']', '}']) {
        return false;
    }
    // A label shown to users: words with spaces, or another script's letters
    // ("비밀번호"); a template variable (`%pass%`, `{{pass}}`, `${pass}`), a
    // selector (`[name=pw]`), a regex, a path or a URL; and a value naming the
    // field (`user_password`, the autocomplete token `new-password`).
    let lower = value.to_ascii_lowercase();
    let wrapped = |open: &str, close: &str| value.starts_with(open) && value.ends_with(close);
    if value.contains(char::is_whitespace)
        || has_letters_of_another_script(value)
        // An escaped line break: the label ended its line.
        || [r"\n", r"\r", r"\t"].iter().any(|escape| value.starts_with(escape))
        || wrapped("%", "%")
        || wrapped("{{", "}}")
        // Where a vault or an app has it.
        || ["${", "$__", "vault:", "arn:", "projects/", "@string/"].iter().any(|it| value.starts_with(it))
        || wrapped("<", ">")
        || wrapped("[", "]")
        || wrapped("![", "]")
        || wrapped("(", ")")
        || wrapped("--", "--")
        || value.starts_with('/')
        || value.contains("://")
        || lower.contains("password")
        || lower.contains("passwd")
        || is_a_word_for_a_password(&lower)
    {
        return false;
    }
    // Composer's `conflict` map gives each package the versions it rules out:
    // `"derhansen/fe_change_pwd": "<2.0.5|>=3,<3.0.3"`.
    if is_version_constraint(value) || is_a_rule_for_a_value(value) {
        return false;
    }
    // What n8n and Ansible show in its place: `__n8n_BLANK_VALUE_e5362baf`,
    // `VALUE_SPECIFIED_IN_NO_LOG_PARAMETER`.
    if value.starts_with("__")
        || value.contains('_')
            && value
                .bytes()
                .all(|it| it.is_ascii_uppercase() || it == b'_')
    {
        return false;
    }
    // The label of a field that has to be filled in: `Adgangskode*`.
    if value.ends_with('*') && !value.contains(|it: char| it.is_ascii_digit()) {
        return false;
    }
    // A script's word is an identifier or a message key, not a password.
    if script
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphabetic() || ch == '_' || ch == '-')
    {
        return false;
    }

    if secret_candidate_is_masked(value)
        || secret_candidate_is_placeholder(value)
        || is_an_encrypted_value(value)
    {
        return false;
    }

    let normalized = normalize_secret_candidate(value);
    if normalized.is_empty() {
        return false;
    }
    if normalized == "password" || normalized == "passwd" {
        return false;
    }

    let collapsed = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    let validation_phrases = [
        "password is ",
        "password must ",
        "password cannot ",
        "password should ",
        "password do ",
        "password does ",
        "please ",
        "enter ",
        "confirm ",
        "at least ",
        "at most ",
        "minimum ",
        "maximum ",
        "min ",
        "max ",
        "too short",
        "too long",
        "required ",
        "invalid ",
        "missing ",
        "incorrect ",
        "wrong ",
        "authentication ",
        "login ",
        "failed ",
        "must ",
        "cannot ",
        "should ",
        "do not ",
        "don't ",
        "don’t ",
        "match ",
        "matches ",
    ];
    if validation_phrases
        .iter()
        .any(|phrase| collapsed.starts_with(phrase))
    {
        return false;
    }
    !matches!(
        collapsed.as_str(),
        "password required" | "confirm password" | "password confirmation"
    )
}

/// Whether a value is what a form checks a field by, or the package that does:
/// `required|min:8|max:64`, `^(?=.*[A-Z]).{8,}$`, `zxcvbn@4.4.2`.
fn is_a_rule_for_a_value(value: &str) -> bool {
    static RULES: LazyLock<Regex> = LazyLock::new(|| {
        let known = "(?:between|len|length|max|maxlength|min|minlength|regex|size)";
        Regex::new(&format!(
            r"^(?:(?:[a-z_]+\|)*{known}:[0-9,]+(?:\|[a-z_]+(?::[^|]*)?)*|@?[a-z][a-z0-9/_-]*@[~^]?[0-9]+(?:\.[0-9]+)+)$"
        ))
        .expect("valid rules")
    });
    let is_a_pattern = ["(?", "[A-Z", "[a-z", "[0-9", "[^", ".{", ".*", r"\d", r"\w"]
        .iter()
        .filter(|it| value.contains(**it))
        .count()
        > 1
        || value.starts_with('^') && value.ends_with('$')
        || value.ends_with(['}', '+', '*']) && value.starts_with(['[', '^']);
    is_a_pattern || RULES.is_match(value)
}

/// Whether a value, in lowercase, is the name of the field in another language,
/// as a language file has it, or what a form says of the field. With a digit it
/// can be a person's choice: `Passwort123`.
fn is_a_word_for_a_password(lower: &str) -> bool {
    const NAMES: &[&str] = &[
        "passwort",
        "kennwort",
        "motdepasse",
        "contrase",
        "wachtwoord",
        "adgangskode",
        "salasana",
        "losenord",
        "katasandi",
    ];
    const SAID_OF_IT: &[&str] = &[
        "required",
        "optional",
        "disabled",
        "enabled",
        "encrypted",
        "protected",
        "unchanged",
    ];
    let word: String = lower.split(['-', '_']).collect();
    word.bytes().all(|letter| letter.is_ascii_alphabetic())
        && (NAMES.iter().any(|name| word.contains(name)) || SAID_OF_IT.contains(&word.as_str()))
}

/// Whether a value is words, as a label or a name is: two or more of letters
/// alone, each in one case but for its first. A key has digits, or its cases
/// mixed.
fn reads_as_words(value: &str) -> bool {
    let words: Vec<_> = value.split(['-', '_']).collect();
    let is_word = |word: &&str| {
        let bytes = word.as_bytes();
        let is_of = |case: fn(&u8) -> bool, bytes: &[u8]| bytes.iter().all(case);
        !bytes.is_empty()
            && bytes[0].is_ascii_alphabetic()
            && (is_of(u8::is_ascii_lowercase, &bytes[1..]) || is_of(u8::is_ascii_uppercase, bytes))
    };
    words.len() >= 2 && words.iter().all(is_word)
}

/// Whether a value spells letters of another script as JSON does: a backslash,
/// `u` and four hex digits. A translation file names its fields, and the word
/// for a password written in escapes is ASCII, as a password is.
pub(crate) fn spells_letters_of_another_script(value: &str) -> bool {
    let bytes = value.as_bytes();
    (0..bytes.len().saturating_sub(5)).any(|at| {
        bytes[at] == b'\\'
            && bytes[at + 1] == b'u'
            && value
                .get(at + 2..at + 6)
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .and_then(char::from_u32)
                .is_some_and(|letter| !letter.is_ascii() && letter.is_alphabetic())
    })
}

/// Whether a value has letters of another script, as they are or as a page, a
/// script or an address writes them: `&#48708;`, `\xEB\xB9\x84`, `%EB%B9%84`. A
/// page in an unknown charset has U+FFFD where they were.
fn has_letters_of_another_script(value: &str) -> bool {
    let foreign = |text: &str| {
        let of_a_script = |ch: char| !ch.is_ascii() && (ch.is_alphabetic() || ch == '\u{fffd}');
        text.contains(of_a_script)
    };
    let entity = |part: &str| {
        let digits = part.split_once(';')?.0;
        let code = match digits.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => digits.parse().ok()?,
        };
        char::from_u32(code).map(|ch| ch.to_string())
    };
    foreign(value)
        || spells_letters_of_another_script(value)
        || (value.contains(['%', '\\']) && {
            // One byte alone is a sign of a password: `Birch%Canoe17`.
            let decoded = percent_decode(&value.replace("\\x", "%"));
            foreign(&decoded.replacen('\u{fffd}', "", 1))
        })
        || value
            .split("&#")
            .skip(1)
            .any(|part| entity(part).is_some_and(|ch| foreign(&ch)))
}

/// Whether a body is an answer that grants a token, by a field OAuth 2 puts
/// beside one (RFC 6749 §5.1), however the API spells it: `expires_in`,
/// `expiresIn`, `ExpiresIn`.
fn grants_a_token(body: &str) -> bool {
    let fields: String = body
        .chars()
        .filter(|ch| !matches!(ch, '_' | '-'))
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    ["\"tokentype\"", "\"expiresin\"", "\"refreshtoken\""]
        .iter()
        .any(|field| fields.contains(field))
}

fn is_generic_secret_label(label: &str) -> bool {
    matches!(label, "API Key/Secret pattern" | "Secret/Token pattern")
}

fn generic_secret_candidate_looks_like_secret(captures: &regex::Captures<'_>) -> bool {
    captured_secret_value(captures).is_some_and(generic_secret_value_looks_like_secret)
}

fn generic_secret_value_looks_like_secret(value: &str) -> bool {
    // A comparison in a script: Base64 has the sign at its end alone.
    if value.trim_end_matches('=').contains("==") {
        return false;
    }
    // Guess parameters sent it, under a name such as `client_secret`.
    if crate::access::has_random_name(value) {
        return false;
    }
    let normalized = normalize_secret_candidate(value);
    if normalized.len() < 16 {
        return false;
    }
    if secret_candidate_is_masked(&normalized) || secret_candidate_is_placeholder(&normalized) {
        return false;
    }
    if secret_candidate_is_public_identifier(value) || reads_as_words(value) {
        return false;
    }
    if generic_secret_candidate_is_header_value_copy(&normalized) {
        return false;
    }
    if normalized.chars().collect::<HashSet<_>>().len() < 6 {
        return false;
    }

    let has_lower = normalized.chars().any(|ch| ch.is_ascii_lowercase());
    let has_upper = normalized.chars().any(|ch| ch.is_ascii_uppercase());
    let has_digit = normalized.chars().any(|ch| ch.is_ascii_digit());
    let has_symbol = normalized
        .chars()
        .any(|ch| matches!(ch, '_' | '-' | '/' | '+' | '='));
    let class_count = [has_lower, has_upper, has_digit, has_symbol]
        .into_iter()
        .filter(|present| *present)
        .count();

    class_count >= 2 && (has_digit || has_symbol)
}

fn generic_secret_candidate_is_header_value_copy(value: &str) -> bool {
    let compact = value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();
    if compact.is_empty() {
        return false;
    }

    let header_marker = compact.contains("header")
        || compact.contains("authorization")
        || compact.contains("contenttype")
        || compact.contains("cookie");
    let metadata_marker = compact.contains("value")
        || compact.contains("request")
        || compact.contains("response")
        || compact.contains("example");

    header_marker && metadata_marker
}

fn normalize_secret_candidate(value: &str) -> String {
    value
        .trim()
        .trim_matches(|ch: char| matches!(ch, '"' | '\'' | '`'))
        .trim_matches(|ch: char| {
            ch.is_ascii_punctuation() && !matches!(ch, '_' | '-' | '/' | '+' | '=')
        })
        .trim()
        .to_ascii_lowercase()
}

fn secret_candidate_is_masked(value: &str) -> bool {
    // Razor writes the dots of a mask as `&#x2022;`, and PHP in JSON as `\u2022`.
    let mut value = entity_decode(value);
    if value.contains("\\u") {
        value = serde_json::from_str(&format!("\"{value}\"")).unwrap_or(value);
    }
    let trimmed = value.trim();
    !trimmed.is_empty()
        && trimmed.len() >= 4
        && trimmed
            .chars()
            .all(|ch| matches!(ch, '*' | 'x' | 'X' | '•' | '●' | '·' | '-' | '_' | '.'))
        // `Gr****77`, and what CircleCI shows: `xxxx7Kd9`.
        || ["***", "•••"].iter().any(|it| trimmed.contains(it))
        || trimmed
            .strip_prefix("xxxx")
            .is_some_and(|it| it.chars().count() <= 4)
}

/// Whether a value is a password as a vault or a framework has encrypted it, or
/// names the place where it is.
fn is_an_encrypted_value(value: &str) -> bool {
    // Jasypt, SOPS, ejson, the KMS of AWS, .NET, and a parameter of AWS.
    ["ENC(", "ENC[", "EJ[", "AQICAH", "CfDJ8", "ssm:"]
        .iter()
        .any(|it| value.starts_with(it))
        // AWX, and Splunk.
        || value == "$encrypted$"
        || value.starts_with("$7$")
        // Bitwarden: `2.<iv>|<data>|<mac>`.
        || value.strip_prefix("2.").is_some_and(|it| {
            it.split('|').count() == 3
                && it.bytes().all(|it| it.is_ascii_alphanumeric() || b"+/=|".contains(&it))
        })
        // Sealed Secrets, and the KMS of Google.
        || value.len() > 60 && ["AgA", "AgB", "CiQ"].iter().any(|it| value.starts_with(it))
        // WebLogic, Jenkins and Spring: `{AES}...`.
        || value
            .strip_prefix('{')
            .and_then(|it| it.split_once('}'))
            .is_some_and(|(kind, rest)| {
                let is_a_kind = |it: char| it.is_ascii_alphanumeric() || it == '-';
                !kind.is_empty() && !rest.is_empty() && kind.chars().all(is_a_kind)
            })
}

fn secret_candidate_is_placeholder(value: &str) -> bool {
    let normalized = normalize_secret_candidate(value);
    if normalized.is_empty() {
        return true;
    }
    if normalized
        .chars()
        .all(|ch| ch == normalized.chars().next().unwrap_or_default())
    {
        return true;
    }

    let collapsed = normalized
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    let placeholder_exact = [
        "api_key",
        "apikey",
        "access_token",
        "auth_token",
        "client_secret",
        "secret_key",
        "secret_token",
        "password",
        "passwd",
        "pass",
        "pwd",
        "null",
        "none",
        "undefined",
        "true",
        "false",
        "secret",
        "token",
    ];
    let placeholder_fragments = [
        "placeholder",
        "changeme",
        "change_me",
        "replace_me",
        "example",
        "sample",
        "dummy",
        "redacted",
        "masked",
        "todo",
        "your_",
        "_here",
        // What Easy WP SMTP shows in place of the password.
        "gagpass",
    ];
    // `web_client_secret`: the name of a setting, not its value.
    let names_a_key = [
        "api_key",
        "access_token",
        "auth_token",
        "client_secret",
        "secret_key",
    ]
    .iter()
    .any(|name| collapsed.ends_with(name));
    names_a_key
        || placeholder_exact.contains(&collapsed.as_str())
        || placeholder_fragments
            .iter()
            .any(|fragment| collapsed.contains(fragment))
}

fn secret_candidate_is_public_identifier(value: &str) -> bool {
    let trimmed = value.trim().trim_matches(|ch: char| {
        matches!(ch, '"' | '\'' | '`') || (ch.is_ascii_punctuation() && ch != '_')
    });
    let lower = trimmed.to_ascii_lowercase();
    (trimmed.starts_with("AIza")
        && trimmed.len() == 39
        && trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'))
        || lower.starts_with("pk_live_")
        || lower.starts_with("pk_test_")
        // The `client_secret` of a payment, which Stripe makes for the browser.
        || (["pi_", "seti_"].iter().any(|of| lower.starts_with(of)) && lower.contains("_secret_"))
}

fn is_card_number_label(label: &str) -> bool {
    matches!(
        label,
        "Possible Visa card number" | "Possible Mastercard number"
    )
}

fn is_database_connection_label(label: &str) -> bool {
    matches!(
        label,
        "MongoDB connection string"
            | "PostgreSQL connection string"
            | "MySQL connection string"
            | "Redis connection string"
            | "AMQP connection string"
    )
}

fn database_connection_string_has_credentials(candidate: &str) -> bool {
    let Ok(url) = url::Url::parse(candidate) else {
        return false;
    };
    // The parser writes the `<password>` of a page as `%3Cpassword%3E`, and a
    // page can have it escaped.
    let password = percent_decode(url.password().unwrap_or_default());
    !password.is_empty()
        && !password.starts_with("&lt")
        && !(password.starts_with('<') && password.ends_with('>'))
        // `${DB_PASSWORD}`, `$DB_PASSWORD` and `$(DB_PASSWORD)` of a file for a tool.
        && !["${", "$(", "{"].iter().any(|it| password.starts_with(it))
        && !names_the_place_of_a_value(&password)
        // As an image comes, on the reader's own machine: `guest:guest`.
        && !(password == url.username()
            && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
        && !secret_candidate_is_masked(&password)
        && !secret_candidate_is_placeholder(&password)
}

fn mailgun_key_match_has_context(body: &str, m: &regex::Match<'_>) -> bool {
    let start = previous_char_boundary(body, m.start().saturating_sub(96));
    let end = next_char_boundary(body, (m.end() + 64).min(body.len()));
    let context = body[start..end].to_ascii_lowercase();
    ["mailgun", "api.mailgun.net", "mg_api", "mailgun_api"]
        .iter()
        .any(|needle| context.contains(needle))
}

fn sensitive_file_path_match_is_template(body: &str, m: &regex::Match<'_>) -> bool {
    let end = next_char_boundary(body, (m.end() + 16).min(body.len()));
    let suffix = body[m.end()..end].to_ascii_lowercase();
    [".example", ".sample", ".template", ".dist"]
        .iter()
        .any(|template_suffix| suffix.starts_with(template_suffix))
}

/// Whether a path has a folder or a host before it, or is that of a link. The
/// rule of a firewall and a sentence name `/.env` alone.
fn leads_to_a_file(body: &str, at: usize) -> bool {
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\b(?:href|src|action)\s{0,3}=\s{0,3}["']?$"#).expect("valid link")
    });
    let before = &body[previous_char_boundary(body, at.saturating_sub(20))..at];
    let folder = before.trim_end_matches('\\');
    folder.ends_with(|it: char| it.is_alphanumeric() || matches!(it, '_' | '-' | '.' | '~'))
        || LINK.is_match(before)
}

/// Whether a word about cards stands near the number, as a word of its own:
/// `card_number`, `cardNumber`, "Visa". `span`, `company` and `discarded` have
/// one in them and are none, and the name of a class or a tag says how a page
/// looks: `<div class="card">` is a box.
fn card_number_match_has_payment_context(body: &str, m: &regex::Match<'_>) -> bool {
    static LOOKS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?i)\bclass(?:name)?(?:\\*["'])?\s*[=:]\s*(?:\\*"[^"]*|\\*'[^']*|[^\s>]+)|</?[a-z][\w:-]*"#,
        )
        .expect("valid class pattern")
    });
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("[A-Z]+[a-z]*|[a-z]+").expect("valid word pattern"));
    let start = previous_char_boundary(body, m.start().saturating_sub(96));
    let end = next_char_boundary(body, (m.end() + 48).min(body.len()));
    // A list of classes can begin long before the number.
    let from = previous_char_boundary(body, start.saturating_sub(512));
    let looks: Vec<_> = LOOKS.find_iter(&body[from..end]).collect();
    let words: Vec<_> = WORD
        .find_iter(&body[start..end])
        .filter(|word| {
            let at = start - from + word.start();
            !looks.iter().any(|it| it.range().contains(&at))
        })
        .map(|word| word.as_str().to_ascii_lowercase())
        .collect();
    let words = format!(" {} ", words.join(" "));
    [
        " card ",
        " cardnumber ",
        " cardno ",
        " creditcard ",
        " debitcard ",
        " cc number ",
        " ccnumber ",
        " pan ",
        " visa ",
        " mastercard ",
    ]
    .iter()
    .any(|word| words.contains(word))
        || ["카드번호", "카드 번호", "신용카드", "체크카드"]
            .iter()
            .any(|word| body[start..end].contains(word))
}

fn luhn_valid(candidate: &str) -> bool {
    let digits: Vec<u32> = candidate
        .chars()
        .filter(|ch| ch.is_ascii_digit())
        .filter_map(|ch| ch.to_digit(10))
        .collect();
    if digits.len() < 12 {
        return false;
    }

    let mut sum = 0u32;
    let mut double = false;
    for digit in digits.iter().rev() {
        let mut value = *digit;
        if double {
            value *= 2;
            if value > 9 {
                value -= 9;
            }
        }
        sum += value;
        double = !double;
    }
    sum.is_multiple_of(10)
}

fn card_number_is_known_test(candidate: &str) -> bool {
    let digits = candidate
        .chars()
        .filter(|ch| ch.is_ascii_digit())
        .collect::<String>();
    // Stripe has one of these for each country and each way a payment ends.
    digits.starts_with("400000")
        || matches!(
            digits.as_str(),
            "4111111111111111"
                | "4242424242424242"
                | "4000056655665556"
                | "4100000000000019"
                | "5200828282828210"
                | "5555555555554444"
                | "5105105105105100"
                | "2223003122003222"
        )
}

// ── Rule 5: CORS ──

fn check_cors(record: &TransactionRecord, json: &AnswerAsJson, findings: &mut Vec<ScannerFinding>) {
    let response = match &record.response {
        Some(r) => r,
        None => return,
    };

    // Fetch combines duplicate field lines, which cannot yield a singleton
    // ACAO origin or the exact ACAC token. Reading only the first line would
    // report browser access that the CORS check actually rejects.
    let Some(origin) = cors_single_header_value(response, "access-control-allow-origin") else {
        return;
    };
    if cors_single_header_value(response, "access-control-allow-credentials") != Some("true") {
        return;
    }
    // The other site gets to read what the cookies fetched. A tracker that a
    // page loads answers every site like this, with nothing of the user's.
    let signed_in =
        request_has_auth_cookie(record) || record.request.header_value("authorization").is_some();
    if !(signed_in || record.request.header_value("cookie").is_some())
        || !served_a_page_or_data(record, response)
    {
        return;
    }

    if origin == "null" {
        findings.push(make_finding(
            record,
            Severity::Medium,
            "cors",
            "CORS: null origin with credentials",
            "Access-Control-Allow-Origin: null with Access-Control-Allow-Credentials: true can expose credentialed responses to sandboxed or file-origin contexts.",
            "ACAO: null, ACAC: true",
        ));
    } else if origin != "*" && is_serialized_cors_origin(origin) {
        let req_origin = cors_single_header_value(&record.request, "origin").unwrap_or("");
        if origin == req_origin && !origin_is_same_site(origin, &record.scheme, &record.host) {
            // An app that has its API at another site sends its own Origin. A
            // browser says so in these too, and nobody changed them.
            let is_its_page = match record.request.header_value("referer") {
                Some(from) => from
                    .strip_prefix(origin)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/')),
                None => record.request.header_value("sec-fetch-site") == Some("cross-site"),
            };
            let personal = (!is_its_page && request_has_auth_cookie(record))
                .then(|| served::personal_in(response, json))
                .flatten();
            if let Some(has) = personal {
                findings.push(make_finding(
                    record,
                    Severity::Medium,
                    "cors",
                    "CORS: another site may read personal data",
                    format!("The answer has {has}, and it lets {origin} read it with credentials. The request did not come from a page of that site, so the server seems to allow any Origin. A browser sends the cookies where their SameSite lets it."),
                    format!("ACAO: {origin}, ACAC: true"),
                ));
                return;
            }
            // One answer cannot show reflection: an allowlist answers its
            // own origins the same way. A site trusting its own hosts is
            // the usual setup and is left out above.
            findings.push(make_finding(
                record,
                if signed_in {
                    Severity::Low
                } else {
                    Severity::Info
                },
                "cors",
                "CORS: another site allowed with credentials",
                format!("{origin}, the Origin of the request, may read this answer with credentials, if the browser agrees. It may be allowed on purpose: a made-up Origin shows whether any is."),
                format!("ACAO: {origin}, ACAC: true"),
            ));
        }
    }
}

fn cors_single_header_value<'a>(message: &'a MessageRecord, name: &str) -> Option<&'a str> {
    let mut values = message
        .headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case(name));
    let value = &values.next()?.value;
    if values.next().is_some() {
        return None;
    }
    // HTTP optional whitespace, not arbitrary Unicode whitespace.
    Some(value.trim_matches([' ', '\t']))
}

fn is_serialized_cors_origin(origin: &str) -> bool {
    url::Url::parse(origin).is_ok_and(|url| {
        let serialized = url.origin().ascii_serialization();
        serialized != "null" && serialized == origin
    })
}

/// Whether an origin is on the same site as the request, as browsers judge
/// it for cookies: the same scheme and registrable domain. `www.example.com`
/// and `api.example.com` are one site; an `http:` page on it is not, since
/// anyone on the network can write into it.
pub(crate) fn origin_is_same_site(origin: &str, request_scheme: &str, request_host: &str) -> bool {
    let parse = |url: &str| {
        let url = url::Url::parse(url).ok()?;
        Some((
            url.scheme().to_string(),
            url.host_str()?.to_ascii_lowercase(),
        ))
    };
    let (Some((origin_scheme, origin_host)), Some((scheme, host))) = (
        parse(origin),
        parse(&format!("{request_scheme}://{request_host}")),
    ) else {
        return false;
    };
    origin_scheme == scheme && site_of(&origin_host) == site_of(&host)
}

/// A host's registrable domain: its last two labels, or three under a suffix
/// whose names belong to different owners, a ccTLD's own second level
/// (`co.kr`, `com.mx`, `co.za`) or an app host that gives each customer a
/// subdomain (`herokuapp.com`). An address or a single label is its own site.
// ponytail: a heuristic and a short list, not the public suffix list; a
// missing shared host reads as one site and hides that host's CORS findings.
fn site_of(host: &str) -> &str {
    const COUNTRY_SECOND_LEVELS: &[&str] = &[
        "com", "net", "org", "edu", "gov", "mil", "co", "ac", "or", "ne", "go", "re", "pe", "gob",
    ];
    const SHARED_HOSTS: &[&str] = &[
        "herokuapp.com",
        "vercel.app",
        "netlify.app",
        "github.io",
        "gitlab.io",
        "pages.dev",
        "workers.dev",
        "web.app",
        "firebaseapp.com",
        "appspot.com",
        "azurewebsites.net",
        "cloudfront.net",
        "onrender.com",
        "fly.dev",
        "myshopify.com",
        "blogspot.com",
    ];
    // Of somebody else each, however many labels deep they are.
    const OWN_HOSTS: &[&str] = &[
        ".run.app",
        ".amazonaws.com",
        ".windows.net",
        ".azurecontainerapps.io",
        ".railway.app",
        ".supabase.co",
        ".ngrok-free.app",
        ".ngrok.app",
        ".ngrok.io",
        ".trycloudflare.com",
        ".web-security-academy.net",
    ];
    let host = host.trim_end_matches('.');
    if host.starts_with('[')
        || host.parse::<std::net::Ipv4Addr>().is_ok()
        || OWN_HOSTS.iter().any(|it| host.ends_with(it))
    {
        return host;
    }
    // Where the last two labels start, then the last three.
    let mut starts = host.rmatch_indices('.').map(|(dot, _)| dot + 1).skip(1);
    let Some(two) = starts.next() else {
        return host;
    };
    let suffix = &host[two..];
    let shared = SHARED_HOSTS.contains(&suffix)
        || suffix
            .split_once('.')
            .is_some_and(|(second, top)| top.len() == 2 && COUNTRY_SECOND_LEVELS.contains(&second));
    if shared {
        return starts.next().map_or(host, |three| &host[three..]);
    }
    suffix
}

// ── Rule 6: Server / Version Disclosure ──

fn check_server_disclosure(record: &TransactionRecord, findings: &mut Vec<ScannerFinding>) {
    let response = match &record.response {
        Some(r) => r,
        None => return,
    };

    for (header_name, label) in &[
        ("server", "Server"),
        ("x-powered-by", "X-Powered-By"),
        ("x-aspnet-version", "X-AspNet-Version"),
    ] {
        if let Some(value) = response.header_value(header_name) {
            if header_discloses_stack_version(header_name, value) {
                findings.push(make_finding(
                    record,
                    Severity::Info,
                    "server",
                    format!("{label} version disclosure"),
                    format!("The {label} header names the server software."),
                    format!("{header_name}: {value}"),
                ));
            }
        }
    }

    // Debug / infrastructure headers that should not be in production
    for (header_name, label, severity) in &[
        (
            "x-backend-server",
            "X-Backend-Server header",
            Severity::Medium,
        ),
        (
            "x-chromelogger-data",
            "ChromeLogger debug data",
            Severity::Medium,
        ),
        ("x-chromephp-data", "ChromePHP debug data", Severity::Medium),
        (
            "x-debug-token-link",
            "Symfony debug profiler link",
            Severity::Medium,
        ),
    ] {
        if let Some(value) = response.header_value(header_name) {
            findings.push(make_finding(
                record,
                severity.clone(),
                "server",
                format!("{label} exposed"),
                format!("{label} found in response. This debug/infrastructure header should not be present in production."),
                format!("{header_name}: {}", truncate_evidence(value, 80)),
            ));
        }
    }
}

/// A dotted version of the target's own stack: `nginx/1.25.3`, `PHP/8.2.12`,
/// `4.0.30319`. Any digit used to count, so a CDN node (`BunnyCDN-KR1-1192`),
/// a build hash (`Fly/42494bfe9c`) or `AmazonS3` read as a version, and a bare
/// `PHP` as one. A banner the map names as an edge, a gateway or a host is
/// theirs, not the target's stack.
fn header_discloses_stack_version(header_name: &str, value: &str) -> bool {
    use crate::service_map_servers::{EDGE, GATEWAY, PLATFORM};
    let dotted = value.as_bytes().windows(3).any(|window| {
        window[0].is_ascii_digit() && window[1] == b'.' && window[2].is_ascii_digit()
    });
    dotted
        // Windows' own HTTP listener has said 2.0 since 2003.
        && !value.contains("Microsoft-HTTPAPI/")
        && !crate::service_map_servers::detect_header(header_name, value)
            .iter()
            .any(|detection| {
                [EDGE, GATEWAY, PLATFORM].contains(&detection.category)
                    || detection.product_id == "google_web_server"
            })
}

// ── Rule 7: Error Messages ──

fn check_error_messages(
    record: &TransactionRecord,
    words: &FirstWords,
    findings: &mut Vec<ScannerFinding>,
) {
    let response = match &record.response {
        Some(r) => r,
        None => return,
    };

    if is_binary_body(response) {
        return;
    }

    // Only check 4xx/5xx responses
    let status = record.status.unwrap_or(0);
    let answer = Answer::new(record, response);
    let shown = failures::finding(record, response, &answer, words);
    if status < 400 {
        match shown {
            Some(shown) => findings.push(shown),
            None => check_success_error_signatures(record, response, &answer, words, findings),
        }
        return;
    }

    let body = &response.body_preview;
    if body.is_empty() {
        return;
    }

    // A health check that is down names what is down, and is a finding as that.
    if ACTUATOR_ENDPOINTS
        .iter()
        .any(|(_, _, begins, _)| begins.is_match(body))
    {
        return;
    }
    // The errors below are of more databases, and say which.
    let shown = match shown {
        Some(shown)
            if !matches!(&*shown.title, failures::DATABASE | failures::QUERY)
                && shown.severity != Severity::Low =>
        {
            findings.push(shown);
            return;
        }
        shown => shown,
    };
    // An error page that names the URL it could not serve repeats the words in
    // it: `/error_mysql` is the client's word, not the server's.
    let mut body_lower = without_request_target(record, body.to_ascii_lowercase());
    // So does a page of the site itself, in its scripts and in its menu.
    if is_html_page_response(response) {
        let mut menu = element_spans(&body_lower, &["script", "nav", "a"]);
        // An anchor that is never closed runs on to the end of the next link.
        menu.retain(|it| it.len() < 500 || !body_lower[it.start..].starts_with("<a"));
        body_lower = blanked(body_lower, menu);
    }

    static ERROR_PATTERNS: &[(&str, &str, Severity)] = &[
        // ── SQL / Database ──
        ("sql syntax", "SQL error message", Severity::Medium),
        ("mysql", "MySQL error disclosure", Severity::Medium),
        (
            "postgresql",
            "PostgreSQL error disclosure",
            Severity::Medium,
        ),
        ("ora-", "Oracle DB error disclosure", Severity::Medium),
        ("sqlite", "SQLite error disclosure", Severity::Medium),
        ("mongodb", "MongoDB error disclosure", Severity::Medium),
        ("mongoose", "Mongoose (MongoDB) error", Severity::Medium),
        ("redis", "Redis error disclosure", Severity::Low),
        ("mariadb", "MariaDB error disclosure", Severity::Medium),
        (
            "microsoft sql server",
            "MSSQL error disclosure",
            Severity::Medium,
        ),
        (
            "unclosed quotation mark",
            "SQL injection indicator",
            Severity::High,
        ),
        (
            "unterminated string",
            "SQL injection indicator",
            Severity::High,
        ),
        (
            "column count doesn't match",
            "SQL column mismatch error",
            Severity::Medium,
        ),
        (
            "incorrect column name",
            "SQL column error",
            Severity::Medium,
        ),
        ("unknown table", "SQL unknown table error", Severity::Medium),
        // ── DB2 / Informix / Access / JDBC (ZAP) ──
        ("db2 driver", "DB2 error disclosure", Severity::Medium),
        ("db2 error", "DB2 error disclosure", Severity::Medium),
        ("odbc db2", "DB2 ODBC error", Severity::Medium),
        ("[cli driver][db2", "DB2 CLI error", Severity::Medium),
        ("[informix]", "Informix DB error", Severity::Medium),
        (
            "odbc microsoft access",
            "MS Access ODBC error",
            Severity::Medium,
        ),
        ("jdbc driver", "JDBC driver error", Severity::Medium),
        ("jdbc error", "JDBC error disclosure", Severity::Medium),
        ("ole db provider", "OLE DB error", Severity::Medium),
        // ── Generic errors ──
        ("syntax error", "Syntax error", Severity::Low),
        ("stack trace", "Stack trace disclosure", Severity::Medium),
        (
            "internal server error",
            "Internal server error detail",
            Severity::Info,
        ),
        // ── Language-specific stack traces ──
        (
            "traceback (most recent",
            "Python traceback",
            Severity::Medium,
        ),
        ("at java.", "Java stack trace", Severity::Medium),
        ("at system.", ".NET stack trace", Severity::Medium),
        ("exception in thread", "Java exception", Severity::Medium),
        ("runtime error", "Runtime error disclosure", Severity::Low),
        ("fatal error", "Fatal error disclosure", Severity::Medium),
        // ── PHP ──
        ("parse error:", "PHP parse error", Severity::Medium),
        ("fatal error:", "PHP fatal error", Severity::Medium),
        ("warning:</b>", "PHP warning (HTML)", Severity::Medium),
        ("notice:</b>", "PHP notice (HTML)", Severity::Low),
        (
            "warning: mysql_query()",
            "PHP MySQL warning",
            Severity::Medium,
        ),
        (
            "warning: pg_connect()",
            "PHP PostgreSQL warning",
            Severity::Medium,
        ),
        (
            "warning: cannot modify header information",
            "PHP header warning",
            Severity::Low,
        ),
        // ── Node.js / JavaScript ──
        ("syntaxerror:", "JavaScript SyntaxError", Severity::Medium),
        (
            "referenceerror:",
            "JavaScript ReferenceError",
            Severity::Medium,
        ),
        ("typeerror:", "JavaScript TypeError", Severity::Low),
        ("node_modules/", "Node.js path disclosure", Severity::Low),
        // ── ASP / VBScript / ColdFusion ──
        ("microsoft vbscript", "VBScript error", Severity::Medium),
        (
            "active server pages error",
            "Classic ASP error",
            Severity::Medium,
        ),
        ("adodb.field error", "ASP ADODB error", Severity::Medium),
        (
            "server error in '/' application",
            "ASP.NET application error",
            Severity::Medium,
        ),
        (
            "error occurred while processing request",
            "ColdFusion error",
            Severity::Medium,
        ),
        ("jrun servlet error", "JRun servlet error", Severity::Medium),
        ("disallowed parent path", "IIS path error", Severity::Medium),
        // ── Framework debug ──
        ("debug mode", "Debug mode enabled", Severity::Medium),
        ("django.core", "Django debug info", Severity::Medium),
        ("laravel", "Laravel framework error", Severity::Medium),
        ("spring boot", "Spring Boot error page", Severity::Low),
        (
            "whitelabel error page",
            "Spring Boot default error page",
            Severity::Low,
        ),
        (
            "werkzeug debugger",
            "Flask/Werkzeug debugger exposed",
            Severity::High,
        ),
        ("x-debug-token", "Symfony debug token", Severity::Medium),
        ("size=2>error '", "Classic ASP error", Severity::Medium),
    ];

    static ERROR_AC: LazyLock<AhoCorasick> = LazyLock::new(|| {
        AhoCorasick::new(ERROR_PATTERNS.iter().map(|&(p, _, _)| p))
            .expect("valid error-message automaton")
    });
    let mut first_pos = vec![usize::MAX; ERROR_PATTERNS.len()];
    for m in ERROR_AC.find_overlapping_iter(&body_lower) {
        let id = m.pattern().as_usize();
        if first_pos[id] == usize::MAX {
            first_pos[id] = m.start();
        }
    }

    let mut names_a_database = true;
    for (idx, &(pattern, label, ref severity)) in ERROR_PATTERNS.iter().enumerate() {
        // From here on a pattern names no database, and says less than `shown`.
        if pattern == "syntax error" {
            names_a_database = false;
            if shown
                .as_ref()
                .is_some_and(|it| it.severity != Severity::Low)
            {
                break;
            }
            // It says more than the words around it, "Internal server error".
            let sent = Cell::new(false);
            let trace = stack_trace(body, |m| {
                let was_sent = answer.was_sent(m.as_str());
                sent.set(sent.get() || was_sent);
                !was_sent
            });
            // It gives back the one that the request sent.
            if trace.is_none() && sent.get() {
                return;
            }
            if let Some((label, m)) = trace {
                let mut finding = make_finding(
                    record,
                    Severity::Medium,
                    "error",
                    format!("{label} in error response"),
                    format!("HTTP {status} shows {label}."),
                    truncate_evidence(evidence_window(body, m.start(), m.len(), 0, 0), 160),
                );
                let line = response.headers.len()
                    + 3
                    + body[..m.start()]
                        .bytes()
                        .filter(|byte| *byte == b'\n')
                        .count();
                finding.location = Some(location_for_line(record, "response", line));
                findings.push(finding);
                return;
            }
        }
        let pos = first_pos[idx];
        // One hint for a host says that all of its errors have a detail.
        let says_less = !names_a_database && shown.is_some() && pattern != "internal server error";
        if pos == usize::MAX || says_less {
            continue;
        }
        let matched = match pattern {
            "ora-" => {
                oracle_error_code_match(&body_lower).map(|(index, length)| (index, length, None))
            }
            "error occurred while processing request" => coldfusion_error_phrase_match(&body_lower)
                .map(|(index, marker_start, marker_len)| {
                    (index, pattern.len(), Some((marker_start, marker_len)))
                }),
            _ => (!error_pattern_is_too_generic(pattern, &body_lower)).then_some((
                pos,
                pattern.len(),
                None,
            )),
        };
        if let Some((evidence_start, evidence_len, corroborator)) = matched {
            let evidence = error_match_evidence(body, evidence_start, evidence_len, corroborator);
            let mut finding = make_finding(
                record,
                severity.clone(),
                "error",
                format!("{label} in error response"),
                format!("HTTP {status} shows {label}."),
                evidence,
            );
            if pattern == "ora-" || corroborator.is_some() {
                // Searching the excerpt again can jump to an earlier repeated
                // prefix or a lookalike that failed the contextual predicate.
                let offset = corroborator.map_or(evidence_start, |(start, _)| start);
                let line = response.headers.len()
                    + 3
                    + body[..offset].bytes().filter(|byte| *byte == b'\n').count();
                finding.location = Some(location_for_line(record, "response", line));
            }
            findings.push(finding);
            return; // One finding per response is enough
        }
    }
    findings.extend(
        shown
            .or_else(|| php_error(record, response, &answer))
            .or_else(|| failures::place_in_code(record, response, &answer)),
    );
}

/// An error that PHP prints into an answer: in its own markup, or as text at
/// the start of a page or in an answer that is none.
fn php_error(
    record: &TransactionRecord,
    response: &MessageRecord,
    answer: &Answer,
) -> Option<ScannerFinding> {
    let failed = record.status.unwrap_or(0) >= 400;
    // Its own markup is no data, wherever an answer has it.
    let shows = |m: &regex::Match, in_markup: bool| match (failed, in_markup) {
        (true, _) => !answer.was_sent(m.as_str()),
        (_, true) => !answer.is_quoted(m.range()),
        (_, false) => !answer.is_quoted_or_data(m.range()),
    };
    // The name of the file is any, as of one that is included. A long trace
    // stands between the message and the last line.
    static HTML: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"<b>(Fatal error|Parse error|Catchable fatal error|Warning|Notice|Deprecated)</b>:\s+(?:Uncaught [^\n]{1,400}? in (?:/|[A-Za-z]:\\)[^\n:<]{1,300}:\d+|(?s:.{1,400}?) in <b>(?:[^<\n]{1,300}\.php|(?:/|[A-Za-z]:\\)[^<\n]{1,300})</b> on line <b>\d+</b>)")
            .expect("valid form of PHP's errors")
    });
    static TEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:^|[\n>"]|\\n|<!-- *)(?:PHP )?(Fatal error|Parse error|Catchable fatal error|Warning|Notice|Deprecated): ?[^\n]{1,400}? in (?:\\?/|[A-Za-z]:\\{1,2})[^\s"<]{1,300}\.\w{2,5}(?::\d+(?:\n|\\n)Stack trace:| on line \d+)"#)
            .expect("valid form of PHP's errors")
    });
    let body = &response.body_preview;
    let begins = |m: &regex::Match| body[..m.start()].trim().is_empty();
    // PHP puts two blanks before what it says. Whoever copies it from a page
    // into a forum has one. A hundred that do not count are a list of others.
    let html = body.contains("</b>:").then(|| {
        HTML.captures_iter(body).take(100).find(|captures| {
            let m = captures.get(0).expect("whole match");
            (m.as_str().contains("</b>:  ") || begins(&m)) && shows(&m, true)
        })
    });
    let page = is_html_page_response(response);
    let text = || {
        let has_one = body.contains(" on line ") || body.contains("Stack trace:");
        has_one.then(|| {
            let around = page.then(|| failures::around_the_page(response)).flatten();
            let is_around = |m: &regex::Match| {
                (around.as_ref()).is_some_and(|text| !text[m.range()].trim().is_empty())
            };
            TEXT.captures_iter(body).take(100).find(|captures| {
                let m = captures.get(0).expect("whole match");
                // The command line of PHP puts its name first: it can have run
                // the code of a visitor.
                let by_itself =
                    !body[..captures.get(1).map_or(0, |it| it.start())].ends_with("PHP ");
                (!page && by_itself || begins(&m) || is_around(&m)) && shows(&m, false)
            })
        })
    };
    let captures = html.flatten().or_else(|| text()?)?;
    let m = captures.get(0).expect("whole match");
    let mut severity = match &captures[1] {
        "Fatal error" | "Parse error" | "Catchable fatal error" => Severity::Medium,
        _ => Severity::Low,
    };
    let mut detail = "The answer carries an error of PHP. It shows file paths, code structure and the stack the application runs on.".to_string();
    if let Some(note) = failures::named_by_the_request(record, body, m.start()) {
        severity = Severity::Medium;
        detail.push_str(&note);
    }
    let mut finding = make_finding(
        record,
        severity,
        "error",
        failures::PHP_ERROR,
        detail,
        truncate_evidence(m.as_str().trim_start(), 160),
    );
    let line = body[..m.start()].matches('\n').count() + response.headers.len() + 3;
    finding.location = Some(location_for_line(record, "response", line));
    Some(finding)
}

// A JSON string escapes the newline and tab before a frame: `\n\tat com.…`.
static JAVA_STACK_FRAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:\\[nt]|\b)at\s+(?:[A-Za-z_$][\w$]*\.)+[\w$<>]+\((?:[\w$]+\.(?:java|kt|scala|groovy|clj):\d+|Unknown Source)\)")
        .unwrap()
});
/// What a frame of Java has: the name of its file, or that it is not known.
const JAVA_FILES: [&str; 6] = [
    ".java:",
    ".kt:",
    ".scala:",
    ".groovy:",
    ".clj:",
    "(Unknown Source)",
];
// The words of a frame follow the language of the server, and the name of the
// file does not: `위치: Shop.Orders.Find(Int32 id) 파일 C:\shop\Orders.cs:줄 12`.
static DOTNET_STACK_FRAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"\bat [\w.`<>\[\]]+\([^)\n]{0,300}\) in [^\n"]{1,300}:line \d+|[\w.`<>\[\]]+\([^)\n]{0,300}\) \w+ [^\n"]{1,300}\.(?:cs|vb|fs|cshtml):[^\s\d:]{1,12} \d+"#,
    )
    .unwrap()
});
// Without the file of symbols a frame has no line. It has three blanks then,
// and JavaScript's has four.
static DOTNET_BARE_FRAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:^|[^ ])   at (?:[\w`+<>\[\]|]|&lt;|&gt;)+(?:\.(?:[\w`+<>\[\],|]|&lt;|&gt;)+)+\([^)\n]{0,300}\)",
    )
    .unwrap()
});
// In the field for it one frame is enough: the rest can be of .NET itself.
static DOTNET_TRACE_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)stack_?trace(?:"\s*:\s*"|>)\s*at [\w`+<>\[\]|]+(?:\.[\w`+<>\[\],|]+)+\([^)\n]{0,300}\)"#)
        .unwrap()
});
static PYTHON_TRACEBACK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"Traceback \(most recent call last\):(?:\\n|[\s|]|",|")+File (?:\\?"|&quot;|&#34;)[^"\n]{1,300}?(?:\\?"|&quot;|&#34;), line \d+"#,
    )
    .unwrap()
});

/// The trace of an error page, and its first frame. Tomcat prints the frames
/// of Java without the `at`.
fn stack_trace(
    body: &str,
    shows: impl Fn(&regex::Match) -> bool,
) -> Option<(&'static str, regex::Match<'_>)> {
    static JAVA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:[A-Za-z_$][\w$]*\.)+[\w$<>]+\((?:[\w$]+\.(?:java|kt|scala|groovy|clj):\d+|Unknown Source)\)")
            .expect("valid frame")
    });
    let java = JAVA_FILES.iter().any(|file| body.contains(file));
    if let Some(first) = java.then(|| first_of_two(&JAVA, body, &shows)).flatten() {
        return Some(("Java stack trace", first));
    }
    if let Some(first) = dotnet_frame(body, &shows) {
        return Some((".NET stack trace", first));
    }
    // A manual shows what an interpreter says to whoever types into it.
    let typed = |m: &regex::Match| {
        ["<stdin>", "<console>", "<ipython", "<pyshell"]
            .iter()
            .any(|file| m.as_str().contains(file))
    };
    let first = PYTHON_TRACEBACK
        .find_iter(body.contains("Traceback (most").then_some(body)?)
        .find(|m| !typed(m) && shows(m))?;
    Some(("Python traceback", first))
}

/// The first frame, where there are two.
fn first_of_two<'a>(
    frame: &Regex,
    body: &'a str,
    shows: impl Fn(&regex::Match) -> bool,
) -> Option<regex::Match<'a>> {
    let mut frames = frame.find_iter(body).filter(|m| shows(m));
    let first = frames.next()?;
    frames.next().map(|_| first)
}

const DOTNET_LINES: [&str; 5] = [":line ", ".cs:", ".vb:", ".fs:", ".cshtml:"];

/// `stack_trace` finds nothing without one of these, nor `php_error` without one of
/// the others.
fn near_a_trace() -> impl Iterator<Item = &'static str> {
    let files = JAVA_FILES.into_iter().chain(DOTNET_LINES);
    files.chain(["   at ", "Traceback (most"])
}
const PHP_ERRORS: &[&str] = &["</b>:", " on line ", "Stack trace:"];

fn dotnet_frame(body: &str, shows: impl Fn(&regex::Match) -> bool) -> Option<regex::Match<'_>> {
    let with_its_line = (DOTNET_LINES.iter().any(|text| body.contains(text)))
        .then(|| DOTNET_STACK_FRAME.find_iter(body).find(|m| shows(m)));
    let bare = || {
        let field = DOTNET_TRACE_FIELD.find_iter(body).find(|m| shows(m));
        field.or_else(|| first_of_two(&DOTNET_BARE_FRAME, body, &shows))
    };
    (with_its_line.flatten()).or_else(|| body.contains("   at ").then(bare)?)
}

/// What an answer that succeeded still gives away. PHP prints its warnings
/// into the page with the script's path, and an API can return a stack trace
/// with a 200. In a page only PHP's own markup counts: a page about
/// programming quotes errors and traces in its text, so a trace counts in
/// data and text responses alone.
fn check_success_error_signatures(
    record: &TransactionRecord,
    response: &MessageRecord,
    answer: &Answer,
    words: &FirstWords,
    findings: &mut Vec<ScannerFinding>,
) {
    let may_be_php = words.has(Of::PhpErrors);
    if is_binary_body(response) || !(may_be_php || words.has(Of::Traces)) || answer.is_of_others() {
        return;
    }
    let body = &response.body_preview;
    let mut push = |title: &str, start: usize, len: usize| {
        let (severity, note) = match answer.is_in_doubt(start) {
            true => (Severity::Low, failures::IN_DOUBT),
            false => (Severity::Medium, ""),
        };
        let mut finding = make_finding(
            record,
            severity,
            "error",
            title,
            format!("A successful response carries an error message or a stack trace. It shows file paths, code structure and the stack the application runs on.{note}"),
            truncate_evidence(evidence_window(body, start, len, 0, 0), 160),
        );
        let line = response.headers.len()
            + 3
            + body[..start].bytes().filter(|byte| *byte == b'\n').count();
        finding.location = Some(location_for_line(record, "response", line));
        findings.push(finding);
    };
    let shows = |m: &regex::Match| !answer.is_quoted_or_data(m.range());
    let php = may_be_php.then(|| php_error(record, response, answer));
    if let Some(error) = php.flatten() {
        findings.push(error);
        return;
    }
    if !words.has(Of::Traces) {
        return;
    }
    let mut around = None;
    if is_html_page_response(response) {
        around = failures::around_the_page(response);
        if around.is_none() {
            return;
        }
    }
    let body = around.as_ref().unwrap_or(body);
    let java = JAVA_FILES.iter().any(|file| body.contains(file));
    let trace = match java.then(|| first_of_two(&JAVA_STACK_FRAME, body, shows)) {
        Some(Some(first)) => Some(("Java stack trace", first)),
        // Java's own frame says `at`.
        _ => stack_trace(body, shows).filter(|(label, _)| *label != "Java stack trace"),
    };
    if let Some((label, m)) = trace {
        push(&format!("{label} in response"), m.start(), m.len());
    }
}

fn oracle_error_code_match(body_lower: &str) -> Option<(usize, usize)> {
    // Oracle's displayed ORA code is five digits. Bare prefixes also occur in
    // ordinary words such as "flora-guide"; an excerpt must use the qualifying
    // occurrence, not an earlier prefix that failed these checks.
    body_lower.match_indices("ora-").find_map(|(index, _)| {
        let end = index + 9;
        let digits = body_lower.as_bytes().get(index + 4..end)?;
        let before = body_lower[..index].chars().next_back();
        let after = body_lower.get(end..)?.chars().next();
        (digits.iter().all(u8::is_ascii_digit)
            && before.is_none_or(|ch| !ch.is_alphanumeric() && ch != '_')
            && after.is_none_or(|ch| !ch.is_alphanumeric() && ch != '_'))
        .then_some((index, 9))
    })
}

fn coldfusion_error_phrase_match(body_lower: &str) -> Option<(usize, usize, usize)> {
    const PHRASE: &str = "error occurred while processing request";
    // The heading is generic. Return its offset plus the corroborator's offset
    // and length so the bounded excerpt can display both pieces of evidence.
    body_lower.match_indices(PHRASE).find_map(|(index, _)| {
        let context_start = previous_char_boundary(body_lower, index.saturating_sub(512));
        let context_end = next_char_boundary(
            body_lower,
            (index + PHRASE.len() + 512).min(body_lower.len()),
        );
        let context = &body_lower[context_start..context_end];
        [
            "coldfusion.runtime.",
            "coldfusion.tagext.",
            "coldfusion.filter.",
            "coldfusion.sql.",
            "coldfusion.compiler.",
            "check the coldfusion documentation",
            "enable robust exception information",
        ]
        .iter()
        .find_map(|marker| {
            context.match_indices(marker).find_map(|(start, _)| {
                let marker_start = context_start + start;
                // A cropped window must not invent a boundary inside a word.
                body_lower[..marker_start]
                    .chars()
                    .next_back()
                    .is_none_or(|ch| !ch.is_alphanumeric() && ch != '_')
                    .then_some((index, marker_start, marker.len()))
            })
        })
    })
}

fn error_match_evidence(
    body: &str,
    match_start: usize,
    match_len: usize,
    corroborator: Option<(usize, usize)>,
) -> String {
    if let Some((marker_start, marker_len)) = corroborator {
        // A generic heading alone cannot explain vendor attribution. Keep both
        // matches visible even when their local context is too far apart for
        // one excerpt. Put the real marker excerpt on its own first line so
        // finding-location lookup can still locate the corroborating text.
        truncate_evidence(
            &format!(
                "{}\n{}",
                evidence_window(body, marker_start, marker_len, 0, 32),
                &body[match_start..match_start + match_len],
            ),
            120,
        )
    } else {
        truncate_evidence(evidence_window(body, match_start, match_len, 20, 60), 120)
    }
}

fn error_pattern_is_too_generic(pattern: &str, body_lower: &str) -> bool {
    match pattern {
        "syntax error" => ![
            "sql", "mysql", "postgres", "sqlite", "oracle", "mariadb", "odbc", "jdbc", "database",
            "sqlstate",
        ]
        .iter()
        .any(|marker| body_lower.contains(marker)),
        "unclosed quotation mark" | "unterminated string" => {
            !sql_error_indicator_has_database_context(body_lower)
        }
        // An address that is not there, or a page with the details turned off.
        "server error in '/' application" => {
            body_lower.contains("the resource cannot be found.")
                || aspnet_hides_the_error(body_lower)
        }
        "stack trace" => stack_trace_pattern_is_suppressed(body_lower),
        // A firewall says that it saw some.
        "sql syntax" => !body_lower.match_indices(pattern).any(|(at, _)| {
            let from = previous_char_boundary(body_lower, at.saturating_sub(24));
            let to = next_char_boundary(body_lower, (at + 40).min(body_lower.len()));
            [
                "error",
                "invalid",
                "bad ",
                "incorrect",
                "wrong",
                "near",
                "manual",
            ]
            .iter()
            .any(|word| body_lower[from..to].contains(word))
        }),
        "internal server error" => !internal_server_error_has_details(body_lower),
        "mysql"
        | "postgresql"
        | "sqlite"
        | "mongodb"
        | "mongoose"
        | "redis"
        | "mariadb"
        | "microsoft sql server" => {
            !error_pattern_has_token_boundary(pattern, body_lower)
                || !database_error_pattern_has_context(pattern, body_lower)
        }
        "runtime error" if aspnet_hides_the_error(body_lower) => true,
        "runtime error" | "fatal error" | "node_modules/" | "debug mode" | "django.core"
        | "laravel" | "spring boot" | "parse error:" => {
            !framework_error_pattern_has_context(pattern, body_lower)
        }
        _ => false,
    }
}

fn aspnet_hides_the_error(body_lower: &str) -> bool {
    body_lower.contains("prevent the details of the application error from being viewed remotely")
}

fn error_pattern_has_token_boundary(pattern: &str, body_lower: &str) -> bool {
    let Some(index) = body_lower.find(pattern) else {
        return false;
    };
    let before = body_lower[..index].chars().next_back();
    let after = body_lower[index + pattern.len()..].chars().next();
    before.is_none_or(|ch| !ch.is_ascii_alphanumeric())
        && after.is_none_or(|ch| !ch.is_ascii_alphanumeric())
}

/// Whether only the words "stack trace" are there, as in the title of an
/// article, and nothing that a trace has.
fn stack_trace_pattern_is_suppressed(body_lower: &str) -> bool {
    let Some(index) = body_lower.find("stack trace") else {
        return false;
    };
    let start = previous_char_boundary(body_lower, index.saturating_sub(32));
    let end = next_char_boundary(body_lower, (index + 96).min(body_lower.len()));
    let context = &body_lower[start..end];
    let is_shown = body_lower[index + "stack trace".len()..]
        .trim_start_matches('"')
        .starts_with(':')
        || TRACE_MARKERS.iter().any(|marker| context.contains(marker));
    !is_shown
        || [
            "no stack trace",
            "stack trace disabled",
            "stack trace unavailable",
            "stack trace not available",
            "stack trace suppressed",
            "stack trace hidden",
            "stack trace omitted",
            "stack trace redacted",
        ]
        .iter()
        .any(|marker| context.contains(marker))
}

const TRACE_MARKERS: &[&str] = &[
    "exception",
    "traceback",
    "caused by",
    "\n    at ",
    "\n at ",
    " in /",
    ".php on line",
    ".js:",
    ".py:",
    ".rb:",
    ".java:",
];

fn internal_server_error_has_details(body_lower: &str) -> bool {
    body_lower.contains("stack trace")
        || TRACE_MARKERS
            .iter()
            .any(|marker| body_lower.contains(marker))
}

fn sql_error_indicator_has_database_context(body_lower: &str) -> bool {
    [
        "sql",
        "sqlstate",
        "database",
        "mysql",
        "postgres",
        "sqlite",
        "oracle",
        "mariadb",
        "odbc",
        "jdbc",
        "microsoft sql server",
    ]
    .iter()
    .any(|marker| body_lower.contains(marker))
}

/// Whether something is said of the database that a page names. An error page
/// has "error" and "table" in it by itself, and a menu has "Connect", so those
/// count beside the name alone.
fn database_error_pattern_has_context(pattern: &str, body_lower: &str) -> bool {
    let Some(index) = body_lower.find(pattern) else {
        return false;
    };
    let start = previous_char_boundary(body_lower, index.saturating_sub(96));
    let end = next_char_boundary(
        body_lower,
        (index + pattern.len() + 128).min(body_lower.len()),
    );
    let context = &body_lower[start..end];
    let (before, after) = (
        &body_lower[start..index],
        &body_lower[index + pattern.len()..end],
    );
    // `mysql_connect()`, or `SQLITE_CANTOPEN:`.
    let is_of_its_api = after.starts_with('_')
        && after
            .trim_start_matches(|ch: char| ch.is_ascii_alphanumeric() || ch == '_')
            .starts_with(['(', ':']);
    is_of_its_api
        || [
            "exception",
            "syntax",
            "driver",
            "odbc",
            "jdbc",
            "sqlstate",
            "constraint",
        ]
        .iter()
        .any(|marker| context.contains(marker))
        || [
            " error",
            " query failed",
            " connection error",
            " connection failed",
            " connection refused",
            " connection to ",
            " native client",
            " server has gone away",
            " server during query",
            " server on '",
            " server through socket",
        ]
        .iter()
        .any(|marker| after.starts_with(marker))
        || [
            "failed to connect to ",
            "unable to connect to ",
            "not connect to ",
            // "can't" and "couldn't", also with the quote as HTML writes it.
            "t connect to ",
            "error connecting to ",
        ]
        .iter()
        .any(|marker| before.ends_with(marker))
}

fn framework_error_pattern_has_context(pattern: &str, body_lower: &str) -> bool {
    let Some(index) = body_lower.find(pattern) else {
        return false;
    };
    let start = previous_char_boundary(body_lower, index.saturating_sub(128));
    let end = next_char_boundary(
        body_lower,
        (index + pattern.len() + 192).min(body_lower.len()),
    );
    let context = &body_lower[start..end];

    match pattern {
        "debug mode" => {
            if context.contains("disabled") || context.contains("disable debug mode") {
                return false;
            }
            let tokens = context
                .split(|ch: char| !ch.is_ascii_alphanumeric())
                .filter(|token| !token.is_empty())
                .collect::<Vec<_>>();
            tokens
                .iter()
                .any(|token| matches!(*token, "enabled" | "true" | "on"))
                || ["traceback", "stack trace", "debugger", "exception", "error"]
                    .iter()
                    .any(|marker| context.contains(marker))
        }
        "laravel" => [
            "whoops",
            "illuminate\\",
            "laravel/framework",
            "vendor/laravel",
            "queryexception",
            "stack trace",
            "exception",
            " in /",
            ".php on line",
        ]
        .iter()
        .any(|marker| context.contains(marker)),
        // `JSON parse error:` is a client's bad request.
        "parse error:" => context.contains(".php"),
        "spring boot" => [
            "whitelabel error page",
            "exception",
            "stack trace",
            "trace",
            "org.springframework",
            "java.lang.",
        ]
        .iter()
        .any(|marker| context.contains(marker)),
        "django.core" => [
            "traceback",
            "exception",
            "settings.py",
            "urls.py",
            "wsgi.py",
            "django.views",
        ]
        .iter()
        .any(|marker| context.contains(marker)),
        "node_modules/" => [
            "typeerror:",
            "referenceerror:",
            "syntaxerror:",
            "stack",
            "trace",
            "\n    at ",
            "\n at ",
            ".js:",
        ]
        .iter()
        .any(|marker| context.contains(marker)),
        "runtime error" | "fatal error" => {
            [
                "exception",
                "stack trace",
                "traceback",
                " in /",
                ".php on line",
                ".js:",
                ".rb:",
                ".py:",
                ".java:",
                " at /",
            ]
            .iter()
            .any(|marker| context.contains(marker))
                || context
                    .split("line ")
                    .skip(1)
                    .any(|after| after.starts_with(|digit: char| digit.is_ascii_digit()))
        }
        _ => true,
    }
}

// ── Rule 8: Security Misconfiguration ──

fn check_security_misconfig(
    record: &TransactionRecord,
    json: &AnswerAsJson,
    findings: &mut Vec<ScannerFinding>,
) {
    let response = match &record.response {
        Some(r) => r,
        None => return,
    };

    let has_header = |name: &str| -> bool {
        response
            .headers
            .iter()
            .any(|h| h.name.eq_ignore_ascii_case(name))
    };

    // All enforced policies apply independently. A permissive policy cannot
    // override a restrictive one, and report-only headers impose no limit.
    // They govern the scripts of a document: on an image or an API's answer a
    // policy does nothing.
    let document = is_a_document(record, response);
    let policies: Vec<_> = response
        .headers
        .iter()
        .enumerate()
        .filter(|(_, header)| {
            document && header.name.eq_ignore_ascii_case("content-security-policy")
        })
        .flat_map(|(index, header)| {
            header
                .value
                .split(',')
                .map(move |policy| CspScriptPolicy::parse(policy, index + 2))
        })
        .collect();
    if let Some((evidence, location)) = [CspScriptContext::Element, CspScriptContext::Attribute]
        .into_iter()
        .find_map(|context| csp_finding_evidence(&policies, context))
    {
        let mut finding = make_finding(
            record,
            Severity::Info,
            "misconfig",
            "CSP allows unsafe-inline",
            "Content-Security-Policy contains 'unsafe-inline', which undermines XSS protection by allowing inline scripts.",
            evidence,
        );
        finding.location = Some(location);
        findings.push(finding);
    }
    if let Some((evidence, location)) = csp_finding_evidence(&policies, CspScriptContext::Eval) {
        let mut finding = make_finding(
            record,
            Severity::Info,
            "misconfig",
            "CSP allows unsafe-eval",
            "Content-Security-Policy contains 'unsafe-eval', which allows eval() and similar dynamic code execution.",
            evidence,
        );
        finding.location = Some(location);
        findings.push(finding);
    }

    // Session or authorization indicators need not mean an authenticated user.
    // Browsers send cookies with images, styles and scripts too, whose public
    // caching is right.
    let has_auth = has_authenticated_cache_context(record, response)
        && !matches!(
            crate::service_map::request_kind(record),
            "script" | "static"
        )
        && served_a_page_or_data(record, response)
        && !is_a_public_key_set(json, &response.body_preview);
    if has_auth && !has_header("cache-control") && a_cache_would_guess(record, response) {
        findings.push(make_finding(
            record,
            Severity::Low,
            "misconfig",
            "Missing Cache-Control with session or authorization indicators",
            "A session cookie or Authorization was seen, and the answer has no Cache-Control. A browser or proxy may keep it.",
            "",
        ));
    }

    // A directive name is significant, not a substring inside an extension
    // or a quoted field-name list. Multiple field lines form one policy.
    if has_auth {
        let cache_control: Vec<_> = response
            .headers
            .iter()
            .filter(|header| header.name.eq_ignore_ascii_case("cache-control"))
            .map(|header| header.value.as_str())
            .collect();
        let directives: Vec<_> = cache_control
            .iter()
            .flat_map(|value| header_list_members(value))
            .map(str::trim)
            .collect();
        if directives
            .iter()
            .any(|value| value.eq_ignore_ascii_case("public"))
            && !directives.iter().any(|value| {
                value.eq_ignore_ascii_case("no-store") || value.eq_ignore_ascii_case("private")
            })
        {
            findings.push(make_finding(
                record,
                Severity::Medium,
                "misconfig",
                "Cache-Control: public with session or authorization indicators",
                "A session cookie or Authorization was seen, and the answer has Cache-Control: public. A shared cache may keep it.",
                format!("Cache-Control: {}", cache_control.join(", ")),
            ));
        }
    }
}

/// Whether a cache would keep an answer without Cache-Control. It needs to know
/// for how long: Expires says it, and from Last-Modified it guesses.
fn a_cache_would_guess(record: &TransactionRecord, response: &MessageRecord) -> bool {
    let no_cache = response
        .header_value("pragma")
        .is_some_and(|value| contains_ascii_ci(value, "no-cache"));
    !no_cache
        && match response.header_value("expires") {
            Some(until) => {
                parse_cookie_expires(until).is_some_and(|until| until > record.started_at)
            }
            None => response.header_value("last-modified").is_some(),
        }
}

/// Whether the answer is a page or data that was served: what a cache could
/// hand to the next user. A redirect, an error and an answer with nothing in
/// it carry nothing of the user's. A script, a style, an image or another
/// file is the same for everyone, whatever asked for it: a service worker
/// fetches a script with `Sec-Fetch-Dest: empty`, as an API is called.
fn served_a_page_or_data(record: &TransactionRecord, response: &MessageRecord) -> bool {
    if !matches!(record.status, Some(200..=299)) || response.body_size == 0 {
        return false;
    }
    let mime = response_mime_essence(response);
    // An answer that names no type is judged by what it holds.
    if mime.is_empty() {
        return is_html_page_response(response);
    }
    matches!(
        mime.as_str(),
        "text/html"
            | "application/xhtml+xml"
            | "text/plain"
            | "text/csv"
            | "application/pdf"
            | "application/x-www-form-urlencoded"
    ) || mime.contains("json")
        || (mime.ends_with("xml") && mime != "image/svg+xml")
        || ["protobuf", "grpc", "graphql"]
            .iter()
            .any(|kind| mime.contains(kind))
}

/// A JSON Web Key Set without a private part, which a site shows to everybody.
fn is_a_public_key_set(json: &AnswerAsJson, body: &str) -> bool {
    const PRIVATE: [&str; 8] = ["d", "p", "q", "dp", "dq", "qi", "oth", "k"];
    let is_public = |key: &serde_json::Value| {
        key["kty"].is_string() && PRIVATE.iter().all(|part| key.get(part).is_none())
    };
    body.contains("\"kty\"")
        && answer_as_json(json, body)
            .and_then(|set| set.as_object())
            .filter(|set| set.len() == 1)
            .and_then(|set| set.get("keys")?.as_array())
            .is_some_and(|keys| keys.iter().all(is_public))
}

#[derive(Clone, Copy)]
enum CspScriptContext {
    Element,
    Attribute,
    Eval,
}

struct CspScriptDirective {
    raw: String,
    sources: Vec<String>,
}

impl CspScriptDirective {
    fn evidence(&self, context: CspScriptContext) -> String {
        if self.raw.len() <= 120 {
            return self.raw.clone();
        }
        // A long source list can hide the unsafe keyword even after selecting
        // the operative directive. Keep both visible; location retains the
        // exact original header when this abbreviated excerpt is not contiguous.
        let keyword = match context {
            CspScriptContext::Eval => "'unsafe-eval'",
            CspScriptContext::Element | CspScriptContext::Attribute => "'unsafe-inline'",
        };
        let name = self.raw.split_ascii_whitespace().next().unwrap_or_default();
        let source = self
            .raw
            .split_ascii_whitespace()
            .find(|source| source.eq_ignore_ascii_case(keyword))
            .unwrap_or(keyword);
        format!("{name} ... {source}")
    }
}

#[derive(Default)]
struct CspScriptPolicy {
    header_line: usize,
    default: Option<CspScriptDirective>,
    script: Option<CspScriptDirective>,
    element: Option<CspScriptDirective>,
    attribute: Option<CspScriptDirective>,
}

impl CspScriptPolicy {
    fn parse(policy: &str, header_line: usize) -> Self {
        let mut parsed = Self {
            header_line,
            ..Self::default()
        };
        for directive in policy.split(';') {
            // CSP parsing discards non-ASCII directives rather than allowing
            // Unicode whitespace to create a browser-inert source restriction.
            if !directive.is_ascii() {
                continue;
            }
            let mut parts = directive.split_ascii_whitespace();
            let Some(name) = parts.next() else {
                continue;
            };
            let slot = match name.to_ascii_lowercase().as_str() {
                "default-src" => &mut parsed.default,
                "script-src" => &mut parsed.script,
                "script-src-elem" => &mut parsed.element,
                "script-src-attr" => &mut parsed.attribute,
                _ => continue,
            };
            // Browsers ignore a repeated directive after its first occurrence.
            if slot.is_none() {
                *slot = Some(CspScriptDirective {
                    raw: directive.trim().to_string(),
                    sources: parts.map(str::to_ascii_lowercase).collect(),
                });
            }
        }
        parsed
    }

    fn directive(&self, context: CspScriptContext) -> Option<&CspScriptDirective> {
        let script = self.script.as_ref().or(self.default.as_ref());
        match context {
            CspScriptContext::Element => self.element.as_ref().or(script),
            CspScriptContext::Attribute => self.attribute.as_ref().or(script),
            // script-src-elem/attr do not govern eval(), even when present.
            CspScriptContext::Eval => script,
        }
    }

    fn sources(&self, context: CspScriptContext) -> Option<&[String]> {
        self.directive(context)
            .map(|directive| directive.sources.as_slice())
    }
}

fn csp_finding_evidence(
    policies: &[CspScriptPolicy],
    context: CspScriptContext,
) -> Option<(String, FindingLocation)> {
    if !csp_policies_allow(policies, context) {
        return None;
    }
    // Select a representative directive only after every enforced policy has
    // allowed this same context, preserving intersection and fallback semantics.
    policies.iter().find_map(|policy| {
        let directive = policy.directive(context)?;
        Some((
            directive.evidence(context),
            FindingLocation {
                side: "response".to_string(),
                section: "header".to_string(),
                line: Some(policy.header_line),
            },
        ))
    })
}

fn csp_policies_allow(policies: &[CspScriptPolicy], context: CspScriptContext) -> bool {
    let mut explicitly_allowed = false;
    for policy in policies {
        let Some(sources) = policy.sources(context) else {
            continue; // This policy does not constrain this script context.
        };
        let allowed = match context {
            CspScriptContext::Eval => csp_sources_contain(sources, "'unsafe-eval'"),
            CspScriptContext::Element | CspScriptContext::Attribute => {
                csp_sources_contain(sources, "'unsafe-inline'")
                    && !csp_sources_have_nonce_or_hash(sources)
                    && !csp_sources_contain(sources, "'strict-dynamic'")
            }
        };
        if !allowed {
            return false;
        }
        explicitly_allowed = true;
    }
    explicitly_allowed
}

fn csp_sources_contain(sources: &[String], token: &str) -> bool {
    sources.iter().any(|source| source == token)
}

fn csp_sources_have_nonce_or_hash(sources: &[String]) -> bool {
    sources.iter().any(|source| {
        let Some(source) = source.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) else {
            return false;
        };
        let Some((kind, value)) = source.split_once('-') else {
            return false;
        };
        let unpadded = value.trim_end_matches('=');
        matches!(kind, "nonce" | "sha256" | "sha384" | "sha512")
            && !unpadded.is_empty()
            && value.len() - unpadded.len() <= 2
            && unpadded.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'-' | b'_')
            })
    })
}

fn has_authenticated_cache_context(
    record: &TransactionRecord,
    response: &crate::model::MessageRecord,
) -> bool {
    record.request.headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case("authorization") && !header.value.trim().is_empty()
    }) || request_has_auth_cookie(record)
        || response_sets_auth_cookie(response, record.started_at)
}

fn request_has_auth_cookie(record: &TransactionRecord) -> bool {
    record.request.headers.iter().any(|header| {
        if !header.name.eq_ignore_ascii_case("cookie") {
            return false;
        }
        header.value.split(';').any(|part| {
            part.split_once('=')
                .is_some_and(|(name, value)| cookie_looks_auth_sensitive(name, value))
        })
    })
}

fn response_sets_auth_cookie(
    response: &crate::model::MessageRecord,
    reference_time: DateTime<Utc>,
) -> bool {
    response.headers.iter().any(|header| {
        if !header.name.eq_ignore_ascii_case("set-cookie") {
            return false;
        }
        if set_cookie_is_deletion(&header.value, reference_time) {
            return false;
        }
        header
            .value
            .split(';')
            .next()
            .and_then(|pair| pair.split_once('='))
            .is_some_and(|(name, value)| cookie_looks_auth_sensitive(name, value))
    })
}

fn is_auth_cookie_name(name: &str) -> bool {
    let normalized = name.trim().trim_start_matches('$').to_ascii_lowercase();
    let compact = normalized
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();
    if compact.contains("csrf") || compact.contains("xsrf") {
        return false;
    }
    if matches!(
        compact.as_str(),
        "sid"
            | "jwt"
            | "token"
            | "access"
            | "refresh"
            | "auth"
            | "session"
            | "sessionid"
            | "phpsessid"
            | "jsessionid"
            | "aspsessionid"
            | "authtoken"
            | "accesstoken"
            | "refreshtoken"
            | "idtoken"
            | "sessiontoken"
            | "rememberme"
            | "remembertoken"
            | "logintoken"
            | "aspxauth"
    ) {
        return true;
    }
    // Frameworks whose cookies have more behind the name, or before it.
    if [
        "aspnetsessionid",
        "aspsessionid",
        "aspnetcorecookies",
        "aspnetcoreidentity",
        "wordpressloggedin",
        "rememberweb",
    ]
    .iter()
    .any(|name| compact.starts_with(name))
    {
        return true;
    }

    let tokens = normalized
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    if tokens
        .iter()
        .any(|token| matches!(*token, "sid" | "jwt" | "auth" | "session"))
    {
        return true;
    }
    matches!(
        tokens.as_slice(),
        ["access", "token"]
            | ["refresh", "token"]
            | ["id", "token"]
            | ["auth", "token"]
            | ["session", "token"]
    )
}

// ── Rule 9: Information Disclosure ──

/// Whether a page is a listing that a server made of a directory. Each has the
/// path in its title or its heading, and then what that server alone writes: an
/// article that speaks of "Index of /" has one of the two at most.
fn is_directory_listing(body: &str) -> bool {
    static HEADING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)<(?:title|h[1-6])>\s*(?:index of|directory listing for)\s*\[?/").unwrap()
    });
    // Python's list, and IIS's, whose heading is the host and the path.
    static WHOLE: LazyLock<Regex> = LazyLock::new(|| {
        let python = r"directory listing for /[^<]*</h1>\s*<hr>\s*<ul>";
        let iis = r"[^<]* - /[^<]*</h1><hr>\s*<pre>";
        // nginx and Caddy can write one as data.
        let nginx = r#"\[\s*\{ "name":"[^"]*", "type":"[a-z]+", "mtime":""#;
        let caddy = r#"\[\{"name":"[^"]*","size":\d+,"url":"\./"#;
        let xml = r#"<\?xml[^>]*>\s*<list>\s*<(?:directory|file) mtime=""#;
        Regex::new(&format!(
            r"(?i)<h1>(?:{python}|{iis})|\A\s*(?:{nginx}|{caddy}|{xml})"
        ))
        .unwrap()
    });
    // nginx has only the link in place of Apache's words.
    [
        "parent directory",
        "last modified",
        r#"<a href="../">../</a>"#,
    ]
    .iter()
    .any(|row| contains_ascii_ci(body, row))
        && HEADING.is_match(body)
        || WHOLE.is_match(body)
        // Of Express.
        || body.contains(SERVE_INDEX) && body.contains("<ul id=\"files\"")
}

/// How the listing of Express begins.
const SERVE_INDEX: &str = "<title>listing directory /";

/// The marks of a directory listing, and of a WSDL from the eighth on.
const INFO_MARKERS: &[&str] = &[
    "index of /",
    "directory listing for",
    // IIS names neither.
    "</h1><hr>",
    SERVE_INDEX,
    "\", \"mtime\":\"",
    "\",\"mod_time\":\"",
    "<list>",
    "<wsdl:definitions",
    "<definitions",
];

fn check_info_disclosure(
    record: &TransactionRecord,
    json: &AnswerAsJson,
    words: &FirstWords,
    findings: &mut Vec<ScannerFinding>,
) {
    let response = match &record.response {
        Some(r) => r,
        None => return,
    };

    push_source_map_header_finding(record, response, findings);

    if is_binary_body(response) {
        return;
    }

    let body = &response.body_preview;
    if body.is_empty() {
        return;
    }

    let (listing, wsdl) = words.which(Of::Info).split_at(7);
    let may_dir_listing = listing.contains(&true);
    let may_wsdl = wsdl.contains(&true);

    if may_dir_listing && is_directory_listing(body) {
        findings.push(make_finding(
            record,
            Severity::Medium,
            "info",
            "Directory listing enabled",
            "Server is exposing directory contents. This reveals file structure and may expose sensitive files.",
            truncate_evidence(evidence_prefix(body, 120), 120),
        ));
    }

    if body.starts_with("pool: ") && body.contains("\nprocess manager: ") {
        findings.push(make_finding(
            record,
            Severity::Medium,
            "info",
            "PHP-FPM status exposed",
            "The page counts the requests that PHP runs. With `?full` it lists each one, with its address, its parameters, its user and the path of the script.",
            truncate_evidence(evidence_prefix(body, 120), 120),
        ));
    }

    // Source map references
    let is_map = is_map_path(&record.path);
    if !is_map && javascript_or_css_response(record, response) && body.contains("sourceMappingURL")
    {
        static SOURCE_MAP: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?m)(?://[#@]|/\*[#@])\s*sourceMappingURL\s*=\s*[^\s*]+\.map\s*(?:\*/)?")
                .unwrap()
        });
        // That it stands beside the script says nothing: every build names it.
        let file = record.path.split(['?', '#']).next().unwrap_or("");
        let file = percent_decode(file.rsplit('/').next().unwrap_or(""));
        let named = SOURCE_MAP.find(body).filter(|m| {
            let map = m.as_str().split('=').nth(1).unwrap_or("").trim();
            let map = map.trim_end_matches("*/").trim();
            percent_decode(map).strip_suffix(".map") != Some(file.as_str())
        });
        if let Some(m) = named {
            findings.push(make_finding(
                record,
                Severity::Info,
                "info",
                "JavaScript source map reference",
                "The answer names a source map, which can hold the original source code.",
                truncate_evidence(m.as_str(), 120),
            ));
        }
    }

    // Parse JSON at most once across all four JSON-based disclosure checks, and
    // skip JSON parsing altogether when none of their required markers appear.
    let trimmed = body.trim_start();
    let looks_json = !is_map && matches!(trimmed.as_bytes().first(), Some(b'{' | b'['));
    let has_unicode_escape = looks_json && body.contains("\\u");
    let maybe_graphql = looks_json && (has_unicode_escape || body.contains("__schema"));
    let maybe_email = looks_json && (has_unicode_escape || body.as_bytes().contains(&b'@'));
    let maybe_git = looks_json
        && (has_unicode_escape || (body.contains("\"sha\"") && body.contains("\"commit\"")));
    let maybe_openapi = looks_json
        && (has_unicode_escape || body.contains("\"openapi\"") || body.contains("\"swagger\""));
    let parsed_json = (maybe_graphql || maybe_email || maybe_git || maybe_openapi)
        .then(|| answer_as_json(json, body))
        .flatten();

    // GraphQL Introspection enabled
    if maybe_graphql && parsed_json.is_some_and(graphql_introspection_value_detected) {
        findings.push(make_finding(
            record,
            Severity::Medium,
            "info",
            "GraphQL introspection enabled",
            "The server answers GraphQL introspection.",
            "__schema { ... }",
        ));
    }

    // HTML comments with sensitive keywords
    if response_can_contain_html_comments(record, response) && body.contains("<!--") {
        static COMMENT: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"<!--[\s\S]{0,500}?-->").unwrap());
        let (mut line, mut read) = (response.headers.len() + 3, 0);
        for m in COMMENT.find_iter(body) {
            let comment = m.as_str().to_ascii_lowercase();
            if let Some(keyword) = sensitive_html_comment_keyword(&comment) {
                let mut finding = make_finding(
                    record,
                    Severity::Info,
                    "info",
                    format!("HTML comment contains '{keyword}'"),
                    "HTML comments may reveal developer notes, internal paths, or sensitive information to users.",
                    truncate_evidence(m.as_str(), 120),
                );
                // That of the word: the first line of a comment can be `<!--`.
                let at = m.start() + comment.find(keyword).unwrap_or(0);
                line += body[read..at].matches('\n').count();
                read = at;
                finding.location = Some(location_for_line(record, "response", line));
                findings.push(finding);
            }
        }
    }

    if maybe_email {
        let people = parsed_json.map(addresses_of_people).unwrap_or_default();
        // One is most often the reader's own.
        if let [first, _, ..] = people.as_slice() {
            findings.push(make_finding(
                record,
                Severity::Low,
                "info",
                EMAIL_ADDRESS,
                format!(
                    "The answer has the email addresses of {} people.",
                    people.len()
                ),
                truncate_evidence(first, 80),
            ));
        }
    }

    // Version control metadata exposure
    if maybe_git
        // The API of a host for code gives them to whoever may read the code.
        && !record.path.contains("/repos/")
        && parsed_json.is_some_and(git_commit_metadata_value_detected)
    {
        findings.push(make_finding(
            record,
            Severity::Low,
            "info",
            "Git commit metadata exposed",
            "Response contains git commit metadata (sha, author). This may reveal internal development details.",
            parsed_json
                .and_then(|json| {
                    let sha = json.get("sha").or_else(|| json.pointer("/0/sha"))?;
                    sha.as_str()
                })
                .unwrap_or_default(),
        ));
    }

    // Swagger/OpenAPI exposure
    let described = match parsed_json.filter(|_| maybe_openapi) {
        Some(json) => api_described(json),
        None => api_described_in_yaml(body),
    };
    if let Some((name, path)) = described {
        findings.push(make_finding(
            record,
            Severity::Low,
            "info",
            API_DESCRIPTION,
            format!("The server gives out the description of its API “{name}”, with paths such as {path}."),
            truncate_evidence(if name.is_empty() { &path } else { &name }, 80),
        ));
    }

    // WSDL exposure (zero-alloc ASCII-CI search)
    if may_wsdl && wsdl_definition_response_detected(body) {
        findings.push(make_finding(
            record,
            Severity::Low,
            "info",
            "WSDL service definition exposed",
            "WSDL document found in response. This reveals web service endpoints and data types.",
            truncate_evidence(
                body[body
                    .find("<wsdl:definitions")
                    .or(body.find("<definitions"))
                    .unwrap_or(0)..]
                    .split_inclusive('>')
                    .next()
                    .unwrap_or_default(),
                120,
            ),
        ));
    }
}

fn graphql_introspection_value_detected(json: &serde_json::Value) -> bool {
    if let Some(answers) = json.as_array() {
        return answers.iter().any(graphql_introspection_value_detected);
    }
    json.pointer("/data/__schema").is_some_and(|schema| {
        schema["queryType"].is_object()
            || schema["types"]
                .as_array()
                .is_some_and(|types| !types.is_empty())
    })
}

fn javascript_or_css_response(
    record: &TransactionRecord,
    response: &crate::model::MessageRecord,
) -> bool {
    let essence = response_mime_essence(response);
    if essence.contains("javascript") || essence.contains("ecmascript") || essence == "text/css" {
        return true;
    }
    // A source map is JSON by its type, and all of it is code.
    if is_map_path(&record.path) && !essence.contains("html") {
        return true;
    }
    // A type that says what the body is settles it: an HTML error page at a
    // `.js` path is not a script. A type that says nothing leaves the name,
    // which is how object storage serves scripts and how History labels them.
    if !matches!(
        essence.as_str(),
        "" | "application/octet-stream" | "binary/octet-stream" | "text/plain"
    ) {
        return false;
    }
    let clean_path = record
        .path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    clean_path.ends_with(".js")
        || clean_path.ends_with(".mjs")
        || clean_path.ends_with(".cjs")
        || clean_path.ends_with(".css")
}

fn git_commit_metadata_value_detected(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Array(items) => items.iter().any(json_value_looks_like_git_commit),
        item => json_value_looks_like_git_commit(item),
    }
}

fn json_value_looks_like_git_commit(value: &serde_json::Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    let sha = object
        .get("sha")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let plausible_sha =
        (7..=64).contains(&sha.len()) && sha.chars().all(|ch| ch.is_ascii_hexdigit());
    plausible_sha
        && object
            .get("commit")
            .is_some_and(|commit| commit.is_object())
        && (object.get("author").is_some() || value.pointer("/commit/author").is_some())
}

/// The name of the API that a specification in YAML describes, and its first
/// path. One begins with its version, after comments at most; a manual that
/// quotes one does not.
fn api_described_in_yaml(body: &str) -> Option<(String, String)> {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\A(?:\s*(?:#|---)[^\n]*\n)*\s*(?:openapi|swagger)\s*:\s*["']?[23]\."#)
            .expect("valid specification pattern")
    });
    static TITLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\n[ \t]+title:[ \t]*["']?([^\n"']+)"#).unwrap());
    static PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\A[^\n]*(?:\n[ \t]*(?:#[^\n]*)?)*\n[ \t]+["']?(/[^\n:"']*)"#).unwrap()
    });
    if !VERSION.is_match(body) {
        return None;
    }
    let info = &body[body.find("\ninfo:")?..];
    let paths = &body[body.find("\npaths:")? + 1..];
    let path = PATH.captures(paths)?[1].to_string();
    let title = TITLE.captures(info);
    Some((
        title.map_or(String::new(), |it| it[1].trim().to_string()),
        path,
    ))
}

/// The same of one in JSON. One without a path describes nothing.
fn api_described(json: &serde_json::Value) -> Option<(String, String)> {
    let version = json.get("openapi").or_else(|| json.get("swagger"))?;
    let (info, paths) = (json.get("info")?, json.get("paths")?.as_object()?);
    if !version.is_string() || !info.is_object() {
        return None;
    }
    let title = info.get("title").and_then(|title| title.as_str());
    Some((
        title.unwrap_or_default().trim().to_string(),
        paths.keys().next()?.clone(),
    ))
}

fn wsdl_definition_response_detected(body: &str) -> bool {
    (contains_ascii_ci(body, "<wsdl:definitions") || contains_ascii_ci(body, "<definitions"))
        && contains_ascii_ci(body, "xmlns")
        && contains_ascii_ci(body, "wsdl")
}

/// The addresses in the fields for one, each once, without those of a role.
fn addresses_of_people(json: &serde_json::Value) -> Vec<String> {
    static EMAIL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}").unwrap());
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut rest = vec![(None, json)];
    while let Some((key, value)) = rest.pop() {
        match value {
            serde_json::Value::String(text) if text.contains('@') => {
                let email = EMAIL.find(text).map(|m| m.as_str());
                let email = email.filter(|email| {
                    key.is_some_and(json_key_has_email_context)
                        && !should_ignore_structured_email(email)
                });
                if let Some(email) = email {
                    if seen.insert(email.to_ascii_lowercase()) {
                        found.push(email.to_string());
                    }
                }
            }
            serde_json::Value::Array(items) => {
                rest.extend(items.iter().rev().map(|item| (key, item)));
            }
            serde_json::Value::Object(object) => {
                let fields = object.iter().rev();
                rest.extend(fields.map(|(key, child)| (Some(key.as_str()), child)));
            }
            _ => {}
        }
    }
    found
}

fn json_key_has_email_context(key: &str) -> bool {
    let normalized = key
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    if !normalized.contains("email") && !normalized.contains("mail") {
        return false;
    }
    ![
        "support",
        "contact",
        "sales",
        "marketing",
        "help",
        "abuse",
        "privacy",
        "noreply",
        "replyto",
        "from",
        "sender",
    ]
    .iter()
    .any(|marker| normalized.contains(marker))
}

fn should_ignore_structured_email(email: &str) -> bool {
    let Some((local, domain)) = email.rsplit_once('@') else {
        return true;
    };
    let local = local.to_ascii_lowercase();
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    if matches!(
        domain.as_str(),
        "example.com" | "example.org" | "example.net" | "schema.org" | "w3.org"
    ) || domain.ends_with(".example.com")
        || domain.ends_with(".example.org")
        || domain.ends_with(".example.net")
        || domain.ends_with(".schema.org")
        || domain.ends_with(".w3.org")
    {
        return true;
    }
    matches!(
        local.as_str(),
        "support"
            | "contact"
            | "security"
            | "sales"
            | "help"
            | "info"
            | "noreply"
            | "no-reply"
            | "abuse"
            | "privacy"
            | "postmaster"
            | "webmaster"
            | "admin"
    )
}

fn push_source_map_header_finding(
    record: &TransactionRecord,
    response: &crate::model::MessageRecord,
    findings: &mut Vec<ScannerFinding>,
) {
    if !javascript_or_css_response(record, response) {
        return;
    }
    if let Some(sm) = response
        .header_value("sourcemap")
        .or_else(|| response.header_value("x-sourcemap"))
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        findings.push(make_finding(
            record,
            Severity::Info,
            "info",
            "Source map header present",
            "SourceMap HTTP header found. Source maps can expose original source code.",
            format!("SourceMap: {sm}"),
        ));
    }
}

fn response_can_contain_html_comments(
    record: &TransactionRecord,
    response: &MessageRecord,
) -> bool {
    if let Some(content_type) = response
        .header_value("content-type")
        .or(response.content_type.as_deref())
        .filter(|value| !value.trim().is_empty())
    {
        let essence = content_type.split(';').next().unwrap_or("").trim();
        // An HTML error page can be served at a .js path; conversely a MIME
        // parameter containing "text/html" does not make JSON into HTML.
        return essence.eq_ignore_ascii_case("text/html")
            || essence.eq_ignore_ascii_case("application/xhtml+xml");
    }
    !javascript_or_css_response(record, response) && is_html_page_response(response)
}

fn sensitive_html_comment_keyword(comment_lower: &str) -> Option<&'static str> {
    // The name of a part of the page, as `admin menu` or the class that ends
    // there, and the blocks of WordPress.
    let text = comment_lower
        .trim_start_matches("<!--")
        .trim_end_matches("-->")
        .trim();
    let says_more = text.contains([':', '=', '@'])
        || text.bytes().any(|byte| byte.is_ascii_digit())
        || text.matches('/').count() > 1;
    if (text.split_whitespace().count() <= 2 && !says_more)
        || text.trim_start_matches('/').starts_with("wp:")
    {
        return None;
    }
    const SENSITIVE_KEYWORDS: &[&str] = &[
        "password",
        "secret",
        "credential",
        "token",
        "api_key",
        "apikey",
        "admin",
        "internal",
        "debug",
    ];
    for keyword in SENSITIVE_KEYWORDS {
        if contains_comment_keyword(comment_lower, keyword) {
            return Some(*keyword);
        }
    }

    const DEV_NOTE_KEYWORDS: &[&str] =
        &["todo", "fixme", "hack", "bug", "temporary", "remove before"];
    DEV_NOTE_KEYWORDS
        .iter()
        .find(|keyword| contains_comment_keyword(comment_lower, keyword))
        .copied()
        .filter(|_| {
            ["auth", "login", "session", "role", "permission", "prod"]
                .iter()
                .any(|context| contains_comment_keyword(comment_lower, context))
        })
}

fn contains_comment_keyword(comment: &str, keyword: &str) -> bool {
    let aliases: &[&str] = match keyword {
        "password" => &["password", "passwords"],
        "secret" => &["secret", "secrets"],
        "credential" => &["credential", "credentials"],
        "token" => &["token", "tokens"],
        "auth" => &["auth", "authentication", "authorization"],
        "role" => &["role", "roles"],
        "permission" => &["permission", "permissions"],
        "prod" => &["prod", "production"],
        _ => &[keyword],
    };
    aliases.iter().any(|keyword| {
        comment.match_indices(keyword).any(|(index, _)| {
            // Underscores delimit names such as access_token or db_password.
            let is_word = |ch: char| ch.is_alphanumeric();
            comment[..index]
                .chars()
                .next_back()
                .is_none_or(|ch| !is_word(ch))
                && comment[index + keyword.len()..]
                    .chars()
                    .next()
                    .is_none_or(|ch| !is_word(ch))
        })
    })
}

/// A Flash or Silverlight cross-domain policy that lets every site read this
/// host with its visitors' cookies. Browsers no longer run either plug-in, but
/// other clients still honour the files.
fn check_cross_domain_policy(record: &TransactionRecord, findings: &mut Vec<ScannerFinding>) {
    static FLASH_ALLOW: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<allow-access-from\b[^>]*\bdomain\s*=\s*["']\*["']"#).unwrap()
    });
    static SILVERLIGHT_ALLOW: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?is)<domain\b[^>]*\buri\s*=\s*["']\*["']"#).unwrap());
    let Some(response) = &record.response else {
        return;
    };
    if is_binary_body(response) || !(200..300).contains(&record.status.unwrap_or(0)) {
        return;
    }
    let essence = response_mime_essence(response);
    let path_lower = record
        .path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_policy_path = path_lower.ends_with("/crossdomain.xml")
        || path_lower == "crossdomain.xml"
        || path_lower.ends_with("/clientaccesspolicy.xml")
        || path_lower == "clientaccesspolicy.xml";
    let is_policy_mime = essence.is_empty()
        || essence == "application/xml"
        || essence == "text/xml"
        || essence == "text/plain"
        || essence == "text/x-cross-domain-policy"
        || essence.ends_with("+xml");
    if !is_policy_path && !is_policy_mime {
        return;
    }
    let body = &response.body_preview;
    for (root_tag, allow_re, title) in [
        (
            "cross-domain-policy",
            &*FLASH_ALLOW,
            "Permissive Flash cross-domain policy",
        ),
        (
            "access-policy",
            &*SILVERLIGHT_ALLOW,
            "Permissive Silverlight cross-domain policy",
        ),
    ] {
        let hit = element_spans(body, &[root_tag])
            .into_iter()
            .find_map(|span| {
                allow_re
                    .find(&body[span.clone()])
                    .map(|m| (span.start + m.start(), m.len()))
            });
        if let Some((start, len)) = hit {
            findings.push(make_finding(
                record,
                Severity::Low,
                "misconfig",
                title,
                "The cross-domain policy admits every domain, so a plug-in on any site can read this host's responses with its visitors' cookies.",
                truncate_evidence(evidence_window(body, start, len, 0, 20), 80),
            ));
        }
    }
}

// ── Data files ──

/// Returns byte ranges of `<tag ...>...</tag>` elements (or `<tag ...>` to EOF
/// when unclosed) for any ASCII tag name in `tags`, respecting tag-name boundaries.
fn element_spans(body: &str, tags: &[&str]) -> Vec<std::ops::Range<usize>> {
    let bytes = body.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else {
            break;
        };
        let open = i + rel;
        let Some(&tag) = tags
            .iter()
            .find(|tag| matches_tag_at(bytes, open + 1, tag.as_bytes()))
        else {
            i = open + 1;
            continue;
        };
        // Find the matching `>` of the opening tag, skipping self-closing `<tag/>`.
        let after_name = open + 1 + tag.len();
        let Some(gt_rel) = bytes[after_name..].iter().position(|&b| b == b'>') else {
            spans.push(open..bytes.len());
            break;
        };
        let open_end = after_name + gt_rel;
        if bytes[open_end.saturating_sub(1)] == b'/' {
            i = open_end + 1;
            continue;
        }
        let content_start = open_end + 1;
        // Scan forward for the matching `</tag` close tag.
        let mut search = content_start;
        let mut close_end = bytes.len();
        while search < bytes.len() {
            let Some(close_rel) = bytes[search..].iter().position(|&b| b == b'<') else {
                break;
            };
            let pos = search + close_rel;
            if bytes.get(pos + 1) == Some(&b'/') && matches_tag_at(bytes, pos + 2, tag.as_bytes()) {
                let after_close_name = pos + 2 + tag.len();
                close_end = bytes[after_close_name..]
                    .iter()
                    .position(|&b| b == b'>')
                    .map_or(bytes.len(), |r| after_close_name + r + 1);
                break;
            }
            search = pos + 1;
        }
        spans.push(open..close_end);
        i = close_end;
    }
    spans
}

fn matches_tag_at(bytes: &[u8], start: usize, tag: &[u8]) -> bool {
    let end = start + tag.len();
    if end > bytes.len() || !bytes[start..end].eq_ignore_ascii_case(tag) {
        return false;
    }
    match bytes.get(end) {
        None => true,
        Some(&next) => next.is_ascii_whitespace() || next == b'>' || next == b'/',
    }
}

/// A database dump announces itself in its first lines.
static DATABASE_DUMP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^--\s+(?:MySQL dump \d|MariaDB dump \d|PostgreSQL database dump|phpMyAdmin SQL Dump)",
    )
    .unwrap()
});

/// A storage service listing a bucket's objects to anyone who asks: S3 and
/// the services that speak its API, Google Cloud Storage's XML and JSON APIs,
/// and Azure Blob Storage. Google's XML writes its attributes in single
/// quotes.
static BUCKET_LISTING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<ListBucketResult\s+xmlns=["']https?://(?:s3\.amazonaws\.com/doc|doc\.s3\.amazonaws\.com)/2006-03-01/?["']|<EnumerationResults\s+ServiceEndpoint="https?://[^"\s]+\.blob\.core\.windows\.net/|"kind"\s*:\s*"storage#objects""#)
        .unwrap()
});

/// A user and a password hash, as `.htpasswd` and `/etc/shadow` hold them.
static PASSWORD_HASH_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^[A-Za-z0-9._@-]{1,64}:(?:\$(?:apr1|2[abxy]?|1|5|6|y)\$[./A-Za-z0-9$=]{8,}|\{SHA\}[A-Za-z0-9+/]{27}=)(?:\s*$|:\d*:)")
        .unwrap()
});

/// A line of an access log, an Apache error log, a Laravel or Monolog log, or
/// PHP's error log. Three of them make a log, when the first is in the head
/// of a text answer.
static LOG_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?m)^(?:\S+ \S+ \S+ \[\d{2}/[A-Z][a-z]{2}/\d{4}:\d{2}:\d{2}:\d{2} [+-]\d{4}\] "[A-Z]+ \S+ HTTP/[\d.]+" \d{3} "#,
        r"|\[(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun) [A-Z][a-z]{2} \d{2} \d{2}:\d{2}:\d{2}(?:\.\d+)? \d{4}\] \[[a-z_]+(?::[a-z]+)?\]",
        r"|\[\d{4}-\d{2}-\d{2}[ T]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:[+-]\d{2}:?\d{2}|Z)?\] [A-Za-z0-9_-]+\.(?:DEBUG|INFO|NOTICE|WARNING|ERROR|CRITICAL|ALERT|EMERGENCY):",
        r"|\[\d{2}-[A-Z][a-z]{2}-\d{4} \d{2}:\d{2}:\d{2}(?: [A-Za-z/_]+)?\] PHP (?:Fatal error|Warning|Notice|Parse error|Deprecated):)"
    ))
    .unwrap()
});

const DATA_FILE_HEAD_BYTES: usize = 4 * 1024;

/// Each regex of `check_exposed_data_files` needs one of these literals: a dump
/// header starts with `--`, a hash line holds `:$` or `:{SHA}`, and a listing names
/// its format.
const DATA_FILES: &[&str] = &[
    "--",
    ":$",
    ":{SHA}",
    "<ListBucketResult",
    "<EnumerationResults",
    "storage#objects",
];

fn check_exposed_data_files(
    record: &TransactionRecord,
    words: &FirstWords,
    findings: &mut Vec<ScannerFinding>,
) {
    let Some(response) = &record.response else {
        return;
    };
    if !(200..300).contains(&record.status.unwrap_or(0))
        || is_binary_body(response)
        || response.body_preview.is_empty()
        || javascript_or_css_response(record, response)
    {
        return;
    }
    let body = &response.body_preview;
    let head = &body[..previous_char_boundary(body, body.len().min(DATA_FILE_HEAD_BYTES))];
    // A dump or a listing is exposed when anyone who asks is given it. One
    // that was asked for with credentials, or by a signed URL, shows no such
    // thing, and a dump that came by POST is an export an operator ran from
    // an admin tool, such as phpMyAdmin.
    let anonymous =
        record.request.header_value("authorization").is_none() && !request_url_is_signed(record);
    // A page about databases or storage quotes a dump's header or bucket XML
    // in its text; the files and bucket listings themselves are served as data.
    if !is_html_page_response(response) {
        let has = words.which(Of::DataFiles);
        let (may_dump, may_hash) = (has[0], has[1] || has[2]);
        let may_bucket = has[3..].contains(&true);
        if may_dump {
            if let Some(m) = DATABASE_DUMP
                .find(head)
                .filter(|_| anonymous && record.method.eq_ignore_ascii_case("GET"))
                .filter(|_| !served::is_a_sample_of_data(record, body))
            {
                findings.push(make_finding(
                    record,
                    Severity::High,
                    "info",
                    "Database dump exposed",
                    "A database dump is served at this path. It can hold every table's rows, including users and their password hashes.",
                    truncate_evidence(evidence_window(head, m.start(), m.len(), 0, 60), 100),
                ));
            }
        }
        if may_hash {
            if let Some(m) = PASSWORD_HASH_LINE.find(head) {
                findings.push(make_finding(
                    record,
                    Severity::High,
                    "info",
                    "Password hash file exposed",
                    "A file of users and their password hashes, such as .htpasswd or a shadow file, is served at this path. The hashes can be cracked offline.",
                    truncate_evidence(m.as_str().split(':').next().unwrap_or(""), 60),
                ));
            }
        }
        // A log begins in the head, but its next entries may not: an entry
        // with a stack trace, as Laravel logs an exception, runs to some
        // ten kilobytes. Every log line holds a `]`.
        let entries = &body[..previous_char_boundary(body, body.len().min(EXPOSURE_BODY_BYTES))];
        if head.as_bytes().contains(&b']')
            && LOG_LINE.is_match(head)
            && LOG_LINE.find_iter(entries).take(3).count() == 3
        {
            findings.push(make_finding(
                record,
                Severity::Medium,
                "info",
                "Log file exposed",
                "A server or application log is served at this path. Logs hold client addresses, requested URLs, errors and often tokens.",
                truncate_evidence(evidence_prefix(head, 120), 120),
            ));
        }
        if may_bucket {
            if let Some(m) = BUCKET_LISTING.find(head).filter(|_| anonymous) {
                findings.push(make_finding(
                    record,
                    Severity::Medium,
                    "info",
                    "Storage bucket listing exposed",
                    "A storage bucket lists its objects to anyone who asks, so every file in it can be found and fetched.",
                    truncate_evidence(m.as_str(), 100),
                ));
            }
        }
    }
}

/// Whether the request's URL carries a signature: a presigned URL of S3 or
/// Google Cloud Storage, or an Azure shared access signature.
fn request_url_is_signed(record: &TransactionRecord) -> bool {
    let Some((_, query)) = record.path.split_once('?') else {
        return false;
    };
    query.split('&').any(|pair| {
        let name = pair.split('=').next().unwrap_or(pair);
        matches!(
            percent_decode(name).to_ascii_lowercase().as_str(),
            "x-amz-signature" | "x-goog-signature" | "sig"
        )
    })
}

// ── Exposures the Service Map names ──

/// What the map names as exposed (`service_map_servers`) that no rule above
/// reads: a management or debug endpoint answering, a configuration file
/// served, a backend address in a load balancer's cookie or in a header. Error
/// pages, stack traces, SQL errors, source maps and secrets are the rules above.
fn check_exposures(record: &TransactionRecord, findings: &mut Vec<ScannerFinding>) {
    let Some(response) = &record.response else {
        return;
    };
    let mut push = |detection: &crate::service_map_libraries::Detection,
                    evidence: String,
                    in_body: bool| {
        let Some(severity) = map_exposure_severity(&detection.product_id) else {
            return;
        };
        let title = if detection.product_id == "backend_address" {
            detection.name.clone()
        } else {
            format!("{} exposed", detection.name)
        };
        if findings.iter().any(|finding| finding.title == title) {
            return;
        }
        let detail = if in_body {
            format!("Found {} at this path. It shows how the server is run or configured, and should not be reachable from outside.", detection.name)
        } else {
            format!("{evidence} gives away the name or address of a server behind the one that answered.")
        };
        findings.push(make_finding(
            record, severity, "info", title, detail, evidence,
        ));
    };
    // A management page or a configuration file is text, never a script.
    if !response.body_preview.is_empty()
        && !is_binary_body(response)
        && !javascript_or_css_response(record, response)
    {
        let html = is_html_page_response(response);
        // These pages say what they are at the top, and this runs on every
        // captured response: the rules' long bounded gaps cost time on
        // megabytes of text.
        let body = &response.body_preview;
        let head = &body[..previous_char_boundary(body, body.len().min(EXPOSURE_BODY_BYTES))];
        for detection in crate::service_map_servers::detect_body(head) {
            // A page about a project quotes these files in its code blocks; the
            // files themselves are served as text.
            if html && matches!(detection.product_id.as_str(), "git_config" | "dotenv")
                || detection.product_id == "dotenv" && !has_settings(record, head)
                || detection.product_id == "spring_actuator"
                    && (record.status != Some(200) || !actuator_index_says_more(head))
            {
                continue;
            }
            let shown = crate::service_map_servers::shown_in_body(&detection.product_id, head);
            push(&detection, truncate_evidence(shown, 120), true);
        }
    }
    for header in &response.headers {
        let name = header.name.to_ascii_lowercase();
        // The server rule reports this header with its value.
        if name == "x-backend-server" {
            continue;
        }
        for detection in crate::service_map_servers::detect_header(&name, &header.value) {
            // Only the cookie's or the header's name: the map never reports the
            // address or the host either.
            let evidence = match name.as_str() {
                "set-cookie" => format!(
                    "Set-Cookie: {}",
                    header.value.split(['=', ';']).next().unwrap_or("").trim()
                ),
                _ => header.name.clone(),
            };
            push(&detection, evidence, false);
        }
    }
}

/// Whether variables of an app have a value there. `.env.example` is what a
/// person fills in, and what stands in it was made up. A README that shows one
/// begins with other lines.
fn has_settings(record: &TransactionRecord, body: &str) -> bool {
    static VALUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?m)^\w*(?:KEY|PASSWORD|SECRET|URL)=["']?([^\s"'#]+)"#)
            .expect("valid setting")
    });
    let path = record.path.split(['?', '#']).next().unwrap_or("");
    let is_an_example = [".dist", ".example", ".sample", ".template"]
        .iter()
        .any(|end| path.ends_with(end));
    let mut lines = body.trim_start_matches('\u{feff}').lines().map(str::trim);
    let begins = lines.find(|line| !line.is_empty() && !line.starts_with('#'));
    let is_a_file = begins
        .and_then(|line| line.split_once('='))
        .is_some_and(|(name, _)| {
            name.bytes()
                .all(|it| it.is_ascii_alphanumeric() || matches!(it, b'_' | b'.' | b' '))
        });
    // One that SOPS has encrypted is for whoever has its key.
    let has_a_value = || {
        let mut values = VALUE.captures_iter(body);
        values.any(|it| !it[1].starts_with("ENC[AES256_GCM,"))
    };
    !is_an_example && is_a_file && has_a_value()
}

/// Spring Boot Actuator's endpoints by how their answers begin, how much each
/// gives away, and what. The server chooses the path (`/shop/manage/env`), so
/// a path tells nothing.
static ACTUATOR_ENDPOINTS: LazyLock<Vec<(&str, Severity, Regex, &str)>> = LazyLock::new(|| {
    let first_bean =
        r#""contexts"\s*:\s*\{\s*"[^"]*"\s*:\s*\{\s*"beans"\s*:\s*\{\s*"[^"]*"\s*:\s*\{\s*"#;
    [
        (
            "env",
            Severity::High,
            r#""activeProfiles"\s*:\s*\[[^\]]*\]\s*,\s*(?:"defaultProfiles"\s*:\s*\[[^\]]*\]\s*,\s*)?"propertySources"\s*:\s*\[|\A\s*\{\s*"property"\s*:\s*\{\s*"source"\s*:"#.into(),
            "the server's properties and environment, which can hold passwords and keys",
        ),
        (
            "configprops",
            Severity::High,
            format!(r#"{first_bean}"prefix"\s*:"#),
            "the application's settings, which can hold passwords and keys",
        ),
        (
            "beans",
            Severity::Medium,
            format!(r#"{first_bean}"aliases"\s*:"#),
            "the classes the application is made of",
        ),
        (
            "mappings",
            Severity::Medium,
            r#""contexts"\s*:\s*\{\s*"[^"]*"\s*:\s*\{\s*"mappings"\s*:\s*\{"#.into(),
            "every route of the application",
        ),
        (
            "threaddump",
            Severity::Medium,
            r#""threads"\s*:\s*\[\s*\{\s*"threadName"\s*:"#.into(),
            "what each thread of the application is doing",
        ),
        (
            "loggers",
            Severity::Low,
            r#""levels"\s*:\s*\[[^\]]*\]\s*,\s*"loggers"\s*:\s*\{"#.into(),
            "the application's packages and their log levels",
        ),
        (
            "health",
            Severity::Low,
            r#""status"\s*:\s*"[A-Z_]+"\s*,\s*"(?:components|details)"\s*:\s*\{\s*"[^"]*"\s*:\s*\{\s*"status"\s*:"#.into(),
            "the services the application depends on",
        ),
        // The index at a path of its own; at `/actuator` the map names it.
        (
            "",
            Severity::Medium,
            r#""_links"\s*:\s*\{\s*"self"\s*:\s*\{\s*"href"\s*:\s*"[^"]*"\s*,\s*"templated"\s*:\s*false\s*\}\s*,\s*"(?:auditevents|beans|caches|conditions|configprops|env|flyway|health|heapdump|httpexchanges|httptrace|info|integrationgraph|liquibase|logfile|loggers|mappings|metrics|prometheus|quartz|sbom|scheduledtasks|shutdown|startup|threaddump)(?:-[^"]*)?"\s*:"#.into(),
            "which of its endpoints answer",
        ),
    ]
    .map(|(name, severity, body, shows)| {
        let body = Regex::new(&format!(r"\A\s*\{{\s*{body}")).expect("valid actuator pattern");
        (name, severity, body, shows)
    })
    .into()
});

/// Whether the index of Actuator has more than its links to `health` and
/// `info`. It has those by default, and they say that the server is up.
fn actuator_index_says_more(index: &str) -> bool {
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""([A-Za-z][\w.]*)(?:-[^"]*)?"\s*:\s*\{\s*"href""#)
            .expect("valid link of an index")
    });
    LINK.captures_iter(index)
        .any(|link| !matches!(&link[1], "self" | "health" | "info"))
}

/// Whether each value of `/env` is stars, as Spring Boot 3 gives them by default.
fn each_value_is_masked(response: &MessageRecord) -> bool {
    let mut values = response.body_preview.split("\"value\"").skip(1).peekable();
    let is_stars = |it: &str| {
        let value = it.trim_start().strip_prefix(':').map(str::trim_start);
        let value = value.and_then(|it| it.strip_prefix('"')?.split('"').next());
        value.is_some_and(|it| !it.is_empty() && it.bytes().all(|it| it == b'*'))
    };
    !response.preview_truncated && values.peek().is_some() && values.all(is_stars)
}

fn check_actuator(record: &TransactionRecord, findings: &mut Vec<ScannerFinding>) {
    let Some(response) = &record.response else {
        return;
    };
    if !matches!(record.status, Some(200 | 503)) {
        return;
    }
    let body = &response.body_preview;
    if is_binary_body(response) {
        // `JAVA PROFILE 1.`, which a heap dump begins with, in Base64.
        if body.starts_with("SkFWQSBQUk9GSUxFIDEu") {
            findings.push(make_finding(
                record,
                Severity::High,
                "info",
                "Java heap dump exposed",
                "The memory of a Java application is served at this path. It holds what the application had in memory: passwords, keys, sessions and users' data.",
                "JAVA PROFILE 1.",
            ));
        }
        return;
    }
    if is_html_page_response(response) || javascript_or_css_response(record, response) {
        return;
    }
    let head = &body[..previous_char_boundary(body, body.len().min(EXPOSURE_BODY_BYTES))];
    let found = ACTUATOR_ENDPOINTS
        .iter()
        .find_map(|(name, severity, begins, shows)| {
            Some((name, severity, begins.find(head)?, shows))
        });
    let Some((name, severity, shown, shows)) = found else {
        return;
    };
    // A health check that is down answers 503, and nothing else does.
    if record.status == Some(503) && *name != "health"
        || name.is_empty() && !actuator_index_says_more(head)
    {
        return;
    }
    let (severity, shows) = match *name == "env" && each_value_is_masked(response) {
        true => (
            &Severity::Low,
            &"the names of the server's properties and environment, with each value masked",
        ),
        false => (severity, shows),
    };
    let title = format!("Spring Boot Actuator {name} exposed").replace("  ", " ");
    if findings.iter().any(|finding| finding.title == title) {
        return;
    }
    findings.push(make_finding(
        record,
        severity.clone(),
        "info",
        title,
        format!("Spring Boot Actuator answers at this path. It shows {shows}, and should not be reachable from outside."),
        truncate_evidence(shown.as_str().trim_start(), 120),
    ));
}

const EXPOSURE_BODY_BYTES: usize = 64 * 1024;

/// The map's exposures this rule reports, by how much each gives away.
fn map_exposure_severity(product_id: &str) -> Option<Severity> {
    Some(match product_id {
        "git_config" | "dotenv" | "h2_console" | "jolokia" => Severity::High,
        "spring_actuator"
        | "phpinfo"
        | "go_pprof"
        | "go_expvar"
        | "apache_server_status"
        | "apache_server_info"
        | "elasticsearch_root"
        | "backend_address"
        | "backend_host_header" => Severity::Medium,
        "nginx_status" | "prometheus_metrics" | "graphql_ide" => Severity::Low,
        _ => return None,
    })
}

// ── Rule 10: Authentication Issues ──

static PASSWORD_INPUT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)<input\b[^>]{0,300}?\btype\s*=\s*["']?password\b"#).unwrap()
});
static FORM_ACTION_HTTP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)^<form\b[^>]{0,1000}?\baction\s*=\s*["']?\s*http://"#).unwrap()
});

/// A password goes as its form is sent: in clear text when the page came over
/// HTTP, or when an HTTPS page posts it to an `http://` URL. A page on this
/// machine is a developer's own.
fn check_password_form_transport(record: &TransactionRecord, findings: &mut Vec<ScannerFinding>) {
    let Some(response) = &record.response else {
        return;
    };
    if !(200..300).contains(&record.status.unwrap_or(0))
        || is_binary_body(response)
        || !is_html_page_response(response)
        || host_is_loopback(&record.host)
    {
        return;
    }
    let body = &response.body_preview;
    static PASSWORD_INPUT_PREFILTER: LazyLock<AhoCorasick> = LazyLock::new(|| {
        aho_corasick::AhoCorasickBuilder::new()
            .ascii_case_insensitive(true)
            .build(["<input"])
            .expect("valid password-input prefilter")
    });
    if !PASSWORD_INPUT_PREFILTER.is_match(body) {
        return;
    }
    let bytes = body.as_bytes();
    // The form that is open, and up to where it was looked for.
    let (mut open, mut from) = (None, 0);
    for input in PASSWORD_INPUT.find_iter(body) {
        if record.scheme == "http" {
            findings.push(make_finding(
                record,
                Severity::Medium,
                "auth",
                "Password form served over HTTP",
                "A page with a password field was served over HTTP. The password is sent in clear text and can be read by anyone on the network.",
                truncate_evidence(input.as_str(), 120),
            ));
            return;
        }
        open = last_open_tag_before(bytes, from, input.start(), b"form").or(open);
        let since = open.map_or(from, |form| form.max(from));
        if has_close_tag_between(bytes, since, input.start(), b"form") {
            open = None;
        }
        from = input.start();
        let Some(form) = open else {
            continue;
        };
        if let Some(action) = FORM_ACTION_HTTP.find(&body[form..input.start()]) {
            findings.push(make_finding(
                record,
                Severity::Medium,
                "auth",
                "Password form submits over HTTP",
                "An HTTPS page sends its password field to an http:// URL. The password leaves the browser in clear text.",
                truncate_evidence(action.as_str(), 120),
            ));
            return;
        }
    }
}

fn last_open_tag_before(bytes: &[u8], from: usize, limit: usize, tag: &[u8]) -> Option<usize> {
    let mut pos = limit;
    while pos > from {
        let lt = from + bytes[from..pos].iter().rposition(|&b| b == b'<')?;
        if matches_tag_at(bytes, lt + 1, tag) {
            return Some(lt);
        }
        pos = lt;
    }
    None
}

fn has_close_tag_between(bytes: &[u8], start: usize, end: usize, tag: &[u8]) -> bool {
    let mut pos = start;
    while pos < end {
        let Some(rel) = bytes[pos..end].iter().position(|&b| b == b'<') else {
            return false;
        };
        let lt = pos + rel;
        if bytes.get(lt + 1) == Some(&b'/') && matches_tag_at(bytes, lt + 2, tag) {
            return true;
        }
        pos = lt + 1;
    }
    false
}

fn host_is_loopback(host: &str) -> bool {
    let host = host.trim();
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(rest),
        None => host.rsplit_once(':').map_or(host, |(name, port)| {
            if port.bytes().all(|byte| byte.is_ascii_digit()) {
                name
            } else {
                host
            }
        }),
    };
    name.eq_ignore_ascii_case("localhost")
        || name.to_ascii_lowercase().ends_with(".localhost")
        || name == "::1"
        || name.starts_with("127.")
}

fn check_auth_issues(record: &TransactionRecord, findings: &mut Vec<ScannerFinding>) {
    check_password_form_transport(record, findings);
    // Session token in URL
    if let Some(param) = session_token_parameter_in_url(record) {
        findings.push(make_finding(
                record,
                Severity::Medium,
                "auth",
            format!("Session/token parameter in URL: {param}"),
                "Session token or credentials found in URL. URLs are logged in browser history, server logs, and referer headers, exposing the token.",
                address_without_a_sign_in(&record.path),
            ));
    }

    // Basic authentication over HTTP (not HTTPS)
    if record.scheme == "http" {
        if let Some(auth) = record.request.header_value("authorization") {
            if auth.to_ascii_lowercase().starts_with("basic ") {
                findings.push(make_finding(
                    record,
                    Severity::High,
                    "auth",
                    "Basic authentication over HTTP",
                    "HTTP Basic authentication is used over unencrypted HTTP. Credentials are Base64-encoded (not encrypted) and can be intercepted.",
                    "Authorization: Basic ***",
                ));
            }
        }
    }

    // Credentials in URL (userinfo component)
    {
        // Check request path / referer for credentials
        if url_text_carries_credentials(&record.path, &record.host) {
            findings.push(make_finding(
                record,
                Severity::High,
                "auth",
                "Credentials in URL",
                "URL contains user:password credentials. This exposes credentials in logs, browser history, and referer headers.",
                "https://user:pass@...",
            ));
        }
        // Also check Referer header
        for h in &record.request.headers {
            if h.name.eq_ignore_ascii_case("referer")
                && url_text_carries_credentials(&h.value, &record.host)
            {
                findings.push(make_finding(
                    record,
                    Severity::High,
                    "auth",
                    "Credentials in Referer header",
                    "Referer header contains URL with embedded credentials, leaking authentication data to third parties.",
                    truncate_evidence(&h.value, 80),
                ));
            }
        }
    }

    // Weak authentication: no Secure flag on session cookies over HTTPS
    // (Handled in cookie rule, skip here)

    // Open redirect indicators in response headers
    if let Some(response) = &record.response {
        let status = record.status.unwrap_or(0);
        if (300..=399).contains(&status) {
            if let Some(loc) = response.header_value("location") {
                // Check if Location contains user-controlled input (common open redirect patterns)
                if let Some((_, raw_query)) = record.path.split_once('?') {
                    let query = raw_query.split('#').next().unwrap_or(raw_query);
                    // Without `_` and `-`, so that `returnUrl` is `return_url`.
                    let redirect_params = [
                        "redirect",
                        "url",
                        "next",
                        "return",
                        "goto",
                        "redir",
                        "redirecturi",
                        "redirecturl",
                        "redirectto",
                        "returnurl",
                        "returnuri",
                        "returnto",
                        "relaystate",
                        "callback",
                        "callbackurl",
                        "continue",
                        "continueurl",
                        "dest",
                        "destination",
                        "target",
                        "forward",
                        "to",
                    ];
                    let matched_param = query.split('&').find_map(|pair| {
                        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                        let key = key.replace('+', " ");
                        let decoded_key = percent_decode(&key).to_ascii_lowercase();
                        if !redirect_params.contains(&decoded_key.replace(['_', '-'], "").as_str())
                        {
                            return None;
                        }
                        let value = value.replace('+', " ");
                        let decoded_value = percent_decode(&value);
                        redirect_parameter_controls_location(
                            &decoded_value,
                            loc,
                            &record.scheme,
                            &record.host,
                        )
                        .then_some(decoded_key)
                    });
                    if let Some(param) = matched_param {
                        // To another host of the site is how a sign-in goes back.
                        if is_external_redirect_location(loc, &record.scheme, &record.host)
                            && !redirect_stays_on_the_site(loc, record)
                        {
                            findings.push(make_finding(
                                record,
                                Severity::Medium,
                                "auth",
                                OPEN_REDIRECT,
                                format!("Redirect to external URL based on user-controlled parameter. Query contains '{param}' and Location points to a different host."),
                                format!("Location: {}", truncate_evidence(loc, 80)),
                            ));
                        }
                    }
                }
            }
        }
    }

    if record.scheme == "http" {
        if let Some(response) = &record.response {
            for header in &response.headers {
                if !header.name.eq_ignore_ascii_case("www-authenticate")
                    || !header_list_members(&header.value).iter().any(|member| {
                        let (scheme, rest) = member
                            .split_once(char::is_whitespace)
                            .unwrap_or((member, ""));
                        scheme.eq_ignore_ascii_case("basic") && !rest.trim_start().starts_with('=')
                    })
                {
                    continue;
                }
                findings.push(make_finding(
                    record,
                    Severity::Medium,
                    "auth",
                    "Server requests Basic auth over HTTP",
                    "WWW-Authenticate header requests Basic authentication over unencrypted HTTP.",
                    format!("WWW-Authenticate: {}", header.value),
                ));
                break;
            }
        }
    }
}

/// Commas in quoted header parameters belong to that value, not to a new
/// challenge or directive (for example Digest realm="basic, account").
fn header_list_members(value: &str) -> Vec<&str> {
    let mut members = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (index, ch) in value.char_indices() {
        if escaped {
            escaped = false;
        } else if quoted && ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        } else if ch == ',' && !quoted {
            members.push(value[start..index].trim());
            start = index + 1;
        }
    }
    members.push(value[start..].trim());
    members
}

/// Over HTTPS at least where the request came so: a downgrade can be read.
fn redirect_stays_on_the_site(location: &str, record: &TransactionRecord) -> bool {
    origin_is_same_site(location, &record.scheme, &record.host)
        || origin_is_same_site(location, "https", &record.host)
}

fn is_external_redirect_location(location: &str, request_scheme: &str, request_host: &str) -> bool {
    let base = match url::Url::parse(&format!("{request_scheme}://{request_host}")) {
        Ok(base) => base,
        Err(_) => return false,
    };
    let redirect = match url::Url::parse(location).or_else(|_| base.join(location)) {
        Ok(redirect) => redirect,
        Err(_) => return false,
    };
    if !matches!(redirect.scheme(), "http" | "https") {
        return false;
    }
    let Some(base_host) = base.host_str() else {
        return false;
    };
    let Some(redirect_host) = redirect.host_str() else {
        return false;
    };
    !base.scheme().eq_ignore_ascii_case(redirect.scheme())
        || !base_host.eq_ignore_ascii_case(redirect_host)
        || base.port_or_known_default() != redirect.port_or_known_default()
}

fn redirect_parameter_controls_location(
    value: &str,
    location: &str,
    request_scheme: &str,
    request_host: &str,
) -> bool {
    let value = value.trim();
    if value.is_empty() {
        return false;
    }
    let base = match url::Url::parse(&format!("{request_scheme}://{request_host}")) {
        Ok(base) => base,
        Err(_) => return false,
    };
    let parameter_url = match url::Url::parse(value).or_else(|_| base.join(value)) {
        Ok(url) => url,
        Err(_) => return false,
    };
    if !is_external_redirect_location(parameter_url.as_str(), request_scheme, request_host) {
        return false;
    }
    let location_url = match url::Url::parse(location).or_else(|_| base.join(location)) {
        Ok(url) => url,
        Err(_) => return false,
    };
    parameter_url == location_url
}

// ── Utilities ──

pub(crate) fn percent_decode(value: &str) -> String {
    if !value.contains('%') {
        return value.to_string();
    }
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                decoded.push((high << 4) | low);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// What a response can repeat of the request's own target. A 404 page names
/// the URL it could not serve, in its text or in a breadcrumb's JSON
/// (`\/error_mysql`), and the rules read it as the server's words: the path
/// `/error_mysql` became a MySQL error and `/.svn/entries` an exposed file.
/// Lower-cased, as sent and decoded, with JSON's escaped slashes and HTML's
/// escaped ampersands, and without the slash it begins with.
fn request_target_forms(record: &TransactionRecord) -> Vec<String> {
    let target = record.path.split('#').next().unwrap_or(&record.path);
    let path = target.split('?').next().unwrap_or(target);
    let mut forms = Vec::new();
    for value in [target, path] {
        // A framework names the path it could not route without its leading
        // slash: "The route database.sqlite could not be found." A path of
        // one word (`/mysql`) keeps its slash: without it the path is that
        // word alone, and a real error says the word too.
        let bare = Some(value.trim_start_matches('/'))
            .filter(|bare| bare.bytes().any(|byte| !byte.is_ascii_alphanumeric()));
        for value in std::iter::once(value).chain(bare) {
            for form in [value.to_string(), percent_decode(value)] {
                let form = form.to_ascii_lowercase();
                forms.push(form.replace('/', "\\/"));
                forms.push(form.replace('&', "&amp;"));
                forms.push(form);
            }
        }
    }
    // `/` or `/a` is all over a page; a target that short cannot tell a
    // repetition from the page's own words.
    forms.retain(|form| form.len() >= 5);
    forms.sort_unstable();
    forms.dedup();
    forms
}

/// The byte ranges of `text_lower` that repeat the request's target.
fn request_target_repetitions(
    record: &TransactionRecord,
    text_lower: &str,
) -> Vec<std::ops::Range<usize>> {
    request_target_forms(record)
        .iter()
        .flat_map(|form| {
            text_lower
                .match_indices(form.as_str())
                .map(|(start, found)| start..start + found.len())
        })
        .collect()
}

/// `text_lower` with each repetition of the request's target blanked byte for
/// byte, so that an offset into it still indexes the original text.
fn without_request_target(record: &TransactionRecord, text_lower: String) -> String {
    let repetitions = request_target_repetitions(record, &text_lower);
    blanked(text_lower, repetitions)
}

/// The text with blanks in these ranges. Each is a whole string or element, so
/// it starts and ends on a character boundary and the text stays valid.
fn blanked(text: String, ranges: Vec<std::ops::Range<usize>>) -> String {
    if ranges.is_empty() {
        return text;
    }
    let mut bytes = text.into_bytes();
    for range in ranges {
        bytes[range].fill(b' ');
    }
    String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

/// A package manager's version constraint: `<2.0.5|>=3,<3.0.3`, `^1.2`,
/// `<=2.1.3.0-beta`, `1.0.0|2.0.0`. The comparison or the alternative is what
/// tells it from a dotted value.
fn is_version_constraint(value: &str) -> bool {
    if !value.contains(['<', '>', '=', '^', '~', '|']) {
        return false;
    }
    let clauses: Vec<&str> = value
        .split(['|', ',', ' '])
        .filter(|clause| !clause.is_empty())
        .collect();
    !clauses.is_empty()
        && clauses.iter().all(|clause| {
            let version = clause.trim_start_matches(['<', '>', '=', '!', '^', '~']);
            let version = version.strip_prefix('v').unwrap_or(version);
            let (number, suffix) = version.split_once(['-', '@']).unwrap_or((version, ""));
            !number.is_empty()
                && number.split('.').all(|part| {
                    part == "*"
                        || part == "x"
                        || (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
                })
                && suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.')
        })
}

/// `"derhansen/fe_change_pwd"` is a Composer package whose name ends in `pwd`.
/// A key with a slash before the word names a package or a path, not a field.
fn password_key_names_a_package(body: &str, word_start: usize) -> bool {
    body.as_bytes()[..word_start]
        .iter()
        .rev()
        .take_while(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/' | b'@')
        })
        .any(|byte| *byte == b'/')
}

/// Whether some URL in `text`, as sent or decoded once or twice, names a user
/// and a password before its host. A URL's authority ends at its first `/`,
/// `?` or `#`, and one inside a query value ends with the value at `&`, so an
/// encoded URL in a parameter (`goto=https://host%252Fpath:1&mail=a@b`) names
/// none. Matching `user:pass@` across the whole text read those as one.
fn url_text_carries_credentials(text: &str, own_host: &str) -> bool {
    if url_authority_carries_credentials(text, own_host) {
        return true;
    }
    let once = percent_decode(text);
    url_authority_carries_credentials(&once, own_host)
        || url_authority_carries_credentials(&percent_decode(&once), own_host)
}

fn url_authority_carries_credentials(text: &str, own_host: &str) -> bool {
    let own_host = crate::scope::host_without_port(own_host);
    text.match_indices("://").any(|(index, _)| {
        let before = &text.as_bytes()[..index];
        let ends_with = |scheme: &[u8]| {
            before.len() >= scheme.len()
                && before[before.len() - scheme.len()..].eq_ignore_ascii_case(scheme)
        };
        if !(ends_with(b"http") || ends_with(b"https")) {
            return false;
        }
        let rest = &text[index + 3..];
        let end = rest
            .find(|ch: char| {
                matches!(ch, '/' | '?' | '#' | '&' | '"' | '\'' | '<' | '>' | '\\')
                    || ch.is_whitespace()
            })
            .unwrap_or(rest.len());
        let authority = &rest[..end];
        // A nested URL can keep its scheme and encode the rest:
        // `https://host%252Fview%253Ft%253D12:30%2526mail%253Da@example.com`.
        // Decoded, its authority ends at the first `/`, `?` or `#`. When that
        // much is a host, with or without a port, the rest is its path and
        // the text names no password. `admin:pa%2Fss@host` does name one:
        // `pa` is no port.
        let decoded = percent_decode(&percent_decode(authority));
        if let Some(cut) = decoded.find(['/', '?', '#']) {
            let port = decoded[..cut].split_once(':').map_or("", |(_, port)| port);
            if port.bytes().all(|byte| byte.is_ascii_digit()) {
                return false;
            }
        }
        let Some((userinfo, host)) = authority.rsplit_once('@') else {
            return false;
        };
        let Some((user, password)) = userinfo.split_once(':') else {
            return false;
        };
        // The site and a port before the `@` pass for its own address where
        // only the beginning is checked.
        if user.eq_ignore_ascii_case(own_host) && password.parse::<u16>().is_ok() {
            return false;
        }
        // A name on an internal network may carry an underscore (`db_server`).
        !user.is_empty()
            && !password.is_empty()
            && !host.is_empty()
            && host.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(byte, b'.' | b'-' | b'_' | b':' | b'[' | b']')
            })
    })
}

fn session_token_parameter_in_url(record: &TransactionRecord) -> Option<String> {
    let path = &record.path;
    let path_only = path.split(['?', '#']).next().unwrap_or(path);
    let lower_path = path_only.to_ascii_lowercase();
    if lower_path.contains(";jsessionid=") || lower_path.contains(";phpsessid=") {
        if let Some(key) = path_only.split(';').skip(1).find_map(|segment| {
            let (key, value) = segment.split_once('=').unwrap_or((segment, ""));
            let key = percent_decode(&key.replace('+', " ")).to_ascii_lowercase();
            (matches!(key.as_str(), "jsessionid" | "phpsessid")
                && session_token_value_looks_sensitive(&key, value))
            .then_some(key)
        }) {
            return Some(key);
        }
    }

    let raw_query = path.split_once('?')?.1;
    let query = raw_query.split('#').next().unwrap_or(raw_query);
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = key.replace('+', " ");
        let decoded = percent_decode(&key).to_ascii_lowercase();
        (is_session_token_parameter_name(&decoded)
            && (!session_token_name_needs_cookie(&decoded)
                || request_cookie_carries(record, value))
            && session_token_value_looks_sensitive(&decoded, value))
        .then_some(decoded)
    })
}

// Analytics, ad and bot beacons send their own ids as `sid`, `token` or
// `api_key`. Under these names only the request's own cookie copied into the
// URL is a session leaking.
fn session_token_name_needs_cookie(name: &str) -> bool {
    matches!(
        name,
        "sessionid" | "session_id" | "sid" | "token" | "api_key"
    )
}

fn request_cookie_carries(record: &TransactionRecord, value: &str) -> bool {
    let value = percent_decode(value);
    record
        .request
        .headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case("cookie"))
        .flat_map(|header| header.value.split(';'))
        .filter_map(|pair| pair.split_once('='))
        .any(|(_, cookie)| percent_decode(cookie.trim()) == value)
}

/// What signs a person or an app in, and has no place in an address at all.
const SIGN_IN_PARAMETERS: [&str; 6] = [
    "password",
    "passwd",
    "pwd",
    "id_token",
    "refresh_token",
    "client_secret",
];

/// The address up to the first value of one of them, whichever is listed: a
/// name can be a part of another (`old_password`), encoded, or in an address
/// that a parameter has.
fn address_without_a_sign_in(path: &str) -> String {
    let mut from = 0;
    for part in path.split_inclusive(['?', '&', ';', '#']) {
        let said = percent_decode(part).to_ascii_lowercase();
        if (SIGN_IN_PARAMETERS.iter()).any(|name| said.contains(&format!("{name}="))) {
            let end = from + part.find('=').map_or(0, |at| at + 1);
            return path[previous_char_boundary(path, end.saturating_sub(120))..end].to_string();
        }
        from += part.len();
    }
    truncate_evidence(path, 120)
}

fn is_session_token_parameter_name(name: &str) -> bool {
    matches!(
        name,
        "jsessionid"
            | "phpsessid"
            | "sessionid"
            | "session_id"
            | "sid"
            | "aspsessionid"
            | "token"
            | "access_token"
            | "auth_token"
            | "api_key"
    ) || SIGN_IN_PARAMETERS.contains(&name)
}

fn session_token_value_looks_sensitive(name: &str, value: &str) -> bool {
    let decoded = percent_decode(&value.replace('+', " "));
    let trimmed = decoded.trim();
    if name == "api_key" && session_api_key_value_is_public_identifier(trimmed) {
        return false;
    }
    // A short number is a timestamp or a counter: analytics beacons send their
    // session start as `sid=1760000000`.
    if trimmed.len() < 16 && trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    // A person's password can be short, and a flag (`pwd=1`) is shorter.
    let is_a_password = matches!(name, "password" | "passwd" | "pwd") && trimmed.len() >= 6;
    !trimmed.is_empty()
        && !secret_candidate_is_masked(trimmed)
        && !secret_candidate_is_placeholder(trimmed)
        && !secret_candidate_is_public_identifier(trimmed)
        && !trimmed.starts_with(['{', '<', '$'])
        && (is_a_password || session_token_value_has_enough_signal(trimmed))
        // Guess parameters sent it.
        && !crate::access::has_random_name(trimmed)
}

fn session_api_key_value_is_public_identifier(value: &str) -> bool {
    (value.starts_with("AIza")
        && value.len() == 39
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'))
        || value.starts_with("pk_live_")
        || value.starts_with("pk_test_")
}

fn session_token_value_has_enough_signal(value: &str) -> bool {
    let compact = value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();
    compact.len() >= 8 && compact.chars().collect::<HashSet<_>>().len() >= 4
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn truncate_evidence(value: &str, max: usize) -> String {
    if value.len() <= max {
        value.to_string()
    } else {
        let end = value
            .char_indices()
            .map(|(idx, _)| idx)
            .take_while(|idx| *idx <= max)
            .last()
            .unwrap_or(0);
        format!("{}...", &value[..end])
    }
}

fn evidence_window(
    value: &str,
    match_start: usize,
    match_len: usize,
    before: usize,
    after: usize,
) -> &str {
    let start = previous_char_boundary(value, match_start.saturating_sub(before));
    let end = next_char_boundary(value, (match_start + match_len + after).min(value.len()));
    &value[start..end]
}

fn evidence_prefix(value: &str, max: usize) -> &str {
    &value[..previous_char_boundary(value, value.len().min(max))]
}

fn previous_char_boundary(value: &str, mut index: usize) -> usize {
    while index > 0 && !value.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn next_char_boundary(value: &str, mut index: usize) -> usize {
    while index < value.len() && !value.is_char_boundary(index) {
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BodyEncoding, HeaderRecord, MessageRecord, TransactionRecord};
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use chrono::Utc;

    fn make_record(
        req_headers: Vec<(&str, &str)>,
        res_headers: Vec<(&str, &str)>,
        res_body: &str,
        status: u16,
    ) -> TransactionRecord {
        TransactionRecord::http(
            Utc::now(),
            "GET".into(),
            "https".into(),
            "example.com".into(),
            "/test".into(),
            Some(status),
            10,
            MessageRecord {
                headers: req_headers
                    .into_iter()
                    .map(|(n, v)| HeaderRecord {
                        name: n.into(),
                        value: v.into(),
                    })
                    .collect(),
                body_preview: String::new(),
                body_encoding: BodyEncoding::Utf8,
                body_size: 0,
                decoded_body_size: None,
                preview_truncated: false,
                content_type: None,
                content_decoded: false,
            },
            Some(MessageRecord {
                headers: res_headers
                    .into_iter()
                    .map(|(n, v)| HeaderRecord {
                        name: n.into(),
                        value: v.into(),
                    })
                    .collect(),
                body_preview: res_body.into(),
                body_encoding: BodyEncoding::Utf8,
                body_size: res_body.len(),
                decoded_body_size: None,
                preview_truncated: false,
                content_decoded: false,
                content_type: Some("text/html".into()),
            }),
            Vec::new(),
            None,
            None,
        )
    }

    /// Made of `part`, with the checksum that a real one has.
    fn github_token(part: &str) -> String {
        let text: String = part.chars().cycle().take(30).collect();
        format!("ghp_{text}{}", github_checksum(&text))
    }

    // What a browser or a proxy guesses from how long it may keep an answer.
    const MODIFIED: (&str, &str) = ("last-modified", "Wed, 21 Oct 2015 07:28:00 GMT");

    fn finding(title: &str) -> ScannerFinding {
        ScannerFinding {
            id: Uuid::new_v4(),
            record_id: Uuid::new_v4(),
            found_at: Utc::now(),
            rule_id: String::new(),
            severity: Severity::Low,
            category: "test".to_string(),
            title: title.to_string(),
            detail: String::new(),
            evidence: String::new(),
            scheme: String::new(),
            host: "example.com".to_string(),
            path: "/".to_string(),
            location: None,
            check: None,
            steps: None,
            hidden: false,
            also_at: Vec::new(),
            digest: String::new(),
            edit: None,
        }
    }

    // Review focus 4 and 5: a library two pages of one host load is one
    // finding, on the page's host, and the rule switch turns it off.
    #[test]
    fn rescan_keeps_one_known_vulnerability_finding_per_page_library() {
        use crate::vulndata::findings::tests::{jquery_index, script};
        let index = std::sync::Arc::new(jquery_index(false));
        let records = [
            script(
                "/npm/jquery@3.4.1/dist/jquery.min.js",
                Some("https://app.example.com/shop"),
            ),
            script(
                "/npm/jquery@3.4.1/dist/jquery.js",
                Some("https://app.example.com/cart"),
            ),
        ];
        let run = |config: ScannerConfig| {
            let mut rescan = Rescan::new(config).with_known_vulnerabilities(Some(index.clone()));
            for record in &records {
                rescan.scan(record);
            }
            rescan
                .finish()
                .0
                .into_iter()
                .filter(|finding| finding.category == "known_cve")
                .collect::<Vec<_>>()
        };
        let found = run(ScannerConfig::default());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].host, "app.example.com");
        let mut off = ScannerConfig::default();
        off.rules.insert("known_cve".into(), false);
        assert!(run(off).is_empty());
    }

    // The Findings Host column hides the scheme's default port. A finding had
    // only "host:443", so the column took every :443 as HTTPS.
    #[test]
    fn a_finding_keeps_its_records_scheme_and_old_ones_still_read() {
        let mut record = make_record(vec![], vec![], "", 200);
        record.scheme = "http".into();
        record.host = "example.com:443".into();
        let finding = make_finding(&record, Severity::Low, "test", "title", "", "");
        assert_eq!(finding.scheme, "http");
        assert_eq!(
            serde_json::to_value(finding.summary()).unwrap()["scheme"],
            "http"
        );

        let mut saved = serde_json::to_value(&finding).unwrap();
        saved.as_object_mut().unwrap().remove("scheme");
        let old: ScannerFinding = serde_json::from_value(saved).unwrap();
        assert_eq!(old.scheme, "");
        assert!(serde_json::to_value(old.summary())
            .unwrap()
            .get("scheme")
            .is_none());
    }

    fn custom_rule(id: String) -> CustomRule {
        CustomRule {
            id,
            name: "Custom token".to_string(),
            enabled: true,
            target: "response_body".to_string(),
            header_name: String::new(),
            pattern: "token".to_string(),
            severity: Severity::Medium,
            category: "custom".to_string(),
            description: "custom token rule".to_string(),
        }
    }

    fn jwt_token(header: serde_json::Value, payload: serde_json::Value) -> String {
        format!(
            "{}.{}.signature",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(payload.to_string())
        )
    }

    #[tokio::test]
    async fn scanner_store_from_findings_trims_to_max_entries() {
        let store = ScannerStore::from_findings(
            2,
            vec![finding("first"), finding("second"), finding("third")],
        );

        let findings = store.list(None).await;

        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].title, "first");
        assert_eq!(findings[1].title, "second");
    }

    #[tokio::test]
    async fn scanner_store_trims_restored_custom_rules_to_config_limit() {
        let config = ScannerConfig {
            custom_rules: (0..=MAX_SCANNER_CUSTOM_RULES)
                .map(|index| custom_rule(format!("custom-{index}")))
                .collect(),
            ..ScannerConfig::default()
        };

        let store = ScannerStore::from_findings_with_config(10, Vec::new(), config);

        assert_eq!(
            store.get_config().await.custom_rules.len(),
            MAX_SCANNER_CUSTOM_RULES
        );
    }

    #[tokio::test]
    async fn scanner_store_drops_restored_invalid_custom_rules() {
        let valid = custom_rule("valid".to_string());
        let mut invalid_regex = custom_rule("invalid-regex".to_string());
        invalid_regex.pattern = "(".to_string();
        let mut duplicate = custom_rule("valid".to_string());
        duplicate.name = "Duplicate".to_string();
        let mut oversized = custom_rule("oversized".to_string());
        oversized.description = "x".repeat(MAX_SCANNER_FIELD_BYTES + 1);
        let config = ScannerConfig {
            custom_rules: vec![invalid_regex, valid.clone(), duplicate, oversized],
            ..ScannerConfig::default()
        };

        let store = ScannerStore::from_findings_with_config(10, Vec::new(), config);
        let rules = store.get_config().await.custom_rules;

        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].id, valid.id);
    }

    #[tokio::test]
    async fn scanner_store_lists_a_host_issue_once_across_paths_and_records() {
        let store = ScannerStore::new(10);
        let mut first = finding("Missing CSP");
        first.path = "/login".to_string();
        let mut second = finding("Missing CSP");
        second.path = "/admin".to_string();
        let mut other_host = finding("Missing CSP");
        other_host.host = "api.example.com".to_string();

        assert!(store.push(first).await);
        assert!(!store.push(second).await);
        assert!(store.push(other_host).await);

        let findings = store.list(None).await;
        assert_eq!(findings.len(), 2);
    }

    #[tokio::test]
    async fn scanner_store_lists_endpoint_issues_per_path_group_and_values_per_value() {
        let store = ScannerStore::new(10);
        let redirect = |path: &str| {
            let mut finding = finding("Possible open redirect");
            finding.category = "auth".to_string();
            finding.path = path.to_string();
            finding
        };
        let secret = |path: &str, evidence: &str| {
            let mut finding = finding("AWS Access Key ID");
            finding.category = "disclosure".to_string();
            finding.path = path.to_string();
            finding.evidence = evidence.to_string();
            finding
        };

        assert!(store.push(redirect("/users/1/go?to=a")).await);
        assert!(!store.push(redirect("/users/2/go?to=b")).await);
        assert!(store.push(redirect("/login")).await);
        assert!(store.push(secret("/a.js", "AKIA-one")).await);
        assert!(!store.push(secret("/b.js", "AKIA-one")).await);
        assert!(store.push(secret("/a.js", "AKIA-two")).await);

        let error = |path: &str| {
            let mut finding = finding("SQL error in error response");
            finding.category = "error".to_string();
            finding.path = path.to_string();
            finding
        };
        assert!(store.push(error("/search?q='")).await);
        assert!(!store.push(error("/search?q=%27")).await);
        assert!(store.push(error("/login")).await);
        let cors = |origin: &str| {
            let mut finding = finding("CORS: another site allowed with credentials");
            finding.category = "cors".to_string();
            finding.evidence = format!("ACAO: {origin}, ACAC: true");
            finding
        };
        assert!(store.push(cors("https://partner.example")).await);
        assert!(store.push(cors("https://evil.example")).await);

        assert_eq!(store.list(None).await.len(), 8);
    }

    #[tokio::test]
    async fn scanner_store_collapses_findings_restored_one_per_request() {
        let newest = finding("Missing CSP");
        let mut older = finding("Missing CSP");
        older.path = "/other".to_string();

        let store = ScannerStore::from_findings_with_config(
            10,
            vec![newest.clone(), older.clone()],
            Default::default(),
        );
        let findings = store.list(None).await;
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].id, newest.id);

        store.replace_all(vec![older.clone(), newest]).await;
        let findings = store.list(None).await;
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].id, older.id);
    }

    #[tokio::test]
    async fn scanner_store_removes_dedup_key_when_finding_is_evicted() {
        let store = ScannerStore::new(1);
        let first = finding("Missing CSP");
        let second = finding("Missing HSTS");

        store.push(first.clone()).await;
        store.push(second).await;
        store.push(first).await;

        let findings = store.list(None).await;
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].title, "Missing CSP");
    }

    #[tokio::test]
    async fn the_revision_changes_with_the_list_and_only_then() {
        let store = ScannerStore::new(10);
        let first = finding("Missing CSP");
        let mut seen = vec![store.count_and_revision().await];
        store.push(first.clone()).await;
        seen.push(store.count_and_revision().await);
        assert!(!store.push(first.clone()).await);
        assert_eq!(store.count_and_revision().await, seen[1]);
        store.replace_all(vec![finding("Another")]).await;
        seen.push(store.count_and_revision().await);
        store.clear().await;
        seen.push(store.count_and_revision().await);
        // Another load of the session, or another run.
        let loaded = ScannerStore::from_findings(10, vec![first]);
        seen.push(loaded.count_and_revision().await);
        let counts: Vec<_> = seen.iter().map(|(count, _)| *count).collect();
        assert_eq!(counts, [0, 1, 1, 0, 1]);
        let revisions: HashSet<_> = seen.iter().map(|(_, revision)| *revision).collect();
        assert_eq!(revisions.len(), seen.len());
        // A window reads it as a JavaScript number.
        assert!(seen.iter().all(|(_, revision)| *revision < 1 << 53));
    }

    #[tokio::test]
    async fn scanner_store_clear_resets_dedup_state() {
        let store = ScannerStore::new(10);
        let finding = finding("Missing CSP");

        store.push(finding.clone()).await;
        store.clear().await;
        store.push(finding).await;

        let findings = store.list(None).await;
        assert_eq!(findings.len(), 1);
    }

    #[tokio::test]
    async fn scanner_store_dedup_key_preserves_field_boundaries() {
        let store = ScannerStore::new(10);
        let record_id = Uuid::new_v4();
        let mut first = finding("c");
        first.record_id = record_id;
        first.category = "a:b".to_string();
        let mut second = finding("b:c");
        second.record_id = record_id;
        second.category = "a".to_string();

        assert!(store.push(first).await);
        assert!(store.push(second).await);

        let findings = store.list(None).await;
        assert_eq!(findings.len(), 2);
    }

    #[tokio::test]
    async fn scanner_store_keeps_distinct_custom_rule_ids() {
        let store = ScannerStore::new(10);
        let record_id = Uuid::new_v4();
        let mut first = finding("Custom Secret");
        first.record_id = record_id;
        first.category = "custom".to_string();
        first.rule_id = "custom-rule-a".to_string();
        let mut second = finding("Custom Secret");
        second.record_id = record_id;
        second.category = "custom".to_string();
        second.rule_id = "custom-rule-b".to_string();

        assert!(store.push(first).await);
        assert!(store.push(second).await);

        let findings = store.list(None).await;
        assert_eq!(findings.len(), 2);
    }

    #[test]
    fn custom_rules_with_same_display_fields_keep_distinct_findings() {
        let record = make_record(vec![], vec![], "token-one token-two", 200);
        let rules = BUILTIN_RULES
            .iter()
            .map(|(id, _)| ((*id).to_string(), false))
            .collect();
        let config = ScannerConfig {
            enabled: true,
            rules,
            custom_rules: vec![
                CustomRule {
                    id: "custom-token-one".to_string(),
                    name: "Token Leak".to_string(),
                    enabled: true,
                    target: "response_body".to_string(),
                    header_name: String::new(),
                    pattern: "token-one".to_string(),
                    severity: Severity::Medium,
                    category: "custom".to_string(),
                    description: "first custom token".to_string(),
                },
                CustomRule {
                    id: "custom-token-two".to_string(),
                    name: "Token Leak".to_string(),
                    enabled: true,
                    target: "response_body".to_string(),
                    header_name: String::new(),
                    pattern: "token-two".to_string(),
                    severity: Severity::Medium,
                    category: "custom".to_string(),
                    description: "second custom token".to_string(),
                },
            ],
        };

        let findings = scan_transaction(&record, &config);

        assert_eq!(findings.len(), 2);
        assert!(findings
            .iter()
            .any(|finding| finding.rule_id == "custom-token-one"));
        assert!(findings
            .iter()
            .any(|finding| finding.rule_id == "custom-token-two"));
    }

    #[test]
    fn custom_request_header_rule_keeps_request_location_when_response_also_matches() {
        let record = make_record(
            vec![("x-api-secret", "shared-custom-secret")],
            vec![],
            "shared-custom-secret",
            200,
        );
        let rules = BUILTIN_RULES
            .iter()
            .map(|(id, _)| ((*id).to_string(), false))
            .collect();
        let config = ScannerConfig {
            enabled: true,
            rules,
            custom_rules: vec![CustomRule {
                id: "request-secret".to_string(),
                name: "Request secret".to_string(),
                enabled: true,
                target: "request_header".to_string(),
                header_name: "x-api-secret".to_string(),
                pattern: "shared-custom-secret".to_string(),
                severity: Severity::Medium,
                category: "custom".to_string(),
                description: "request secret".to_string(),
            }],
        };

        let findings = scan_transaction(&record, &config);
        let finding = findings
            .iter()
            .find(|finding| finding.rule_id == "request-secret")
            .expect("custom request-header finding should be present");

        assert_eq!(
            finding.location,
            Some(FindingLocation {
                side: "request".to_string(),
                section: "header".to_string(),
                line: Some(3),
            })
        );
    }

    #[tokio::test]
    async fn scanner_store_rejects_pre_clear_generation_findings() {
        let store = ScannerStore::new(10);
        let generation = store.clear_generation();
        let finding = finding("Missing CSP");

        store.clear().await;

        assert!(!store.push_if_generation(finding, generation).await);
        assert_eq!(store.count().await, 0);
    }

    #[tokio::test]
    async fn scanner_store_can_restore_clear_generation_after_failed_clear() {
        let store = ScannerStore::new(10);
        let generation = store.clear_generation();

        store.clear().await;
        store.restore_clear_generation(generation);

        assert!(
            store
                .push_if_generation(finding("Missing CSP"), generation)
                .await
        );
        assert_eq!(store.count().await, 1);
    }

    #[test]
    fn truncate_evidence_does_not_split_utf8_codepoints() {
        assert_eq!(truncate_evidence("😀😀", 5), "😀...");
    }

    #[test]
    fn scanner_config_token_is_canonical_session_bound_and_order_sensitive() {
        let session_id = Uuid::new_v4();
        let mut first = ScannerConfig::default();
        first.rules.clear();
        first.rules.insert("header".into(), false);
        first.rules.insert("cookie".into(), true);
        first.custom_rules = vec![custom_rule("one".into()), custom_rule("two".into())];
        let mut reordered_map = first.clone();
        reordered_map.rules.clear();
        reordered_map.rules.insert("cookie".into(), true);
        reordered_map.rules.insert("header".into(), false);
        let token = scanner_config_token(session_id, &first);
        assert_eq!(token, scanner_config_token(session_id, &reordered_map));
        assert_ne!(token, scanner_config_token(Uuid::new_v4(), &first));
        reordered_map.custom_rules.reverse();
        assert_ne!(token, scanner_config_token(session_id, &reordered_map));
        reordered_map = first.clone();
        reordered_map.enabled = false;
        assert_ne!(token, scanner_config_token(session_id, &reordered_map));
        reordered_map = first.clone();
        reordered_map.custom_rules[0].description = "changed".into();
        assert_ne!(token, scanner_config_token(session_id, &reordered_map));
    }

    #[test]
    fn scanner_config_validation_preserves_optional_empty_values_and_false() {
        let mut rule = custom_rule("stable-id".into());
        rule.enabled = false;
        rule.header_name.clear();
        rule.category.clear();
        rule.description.clear();
        for target in ["response_body", "response_header", "request_header"] {
            rule.target = target.into();
            validate_custom_rule(&rule).unwrap();
        }
        let config = ScannerConfig {
            enabled: false,
            custom_rules: vec![rule],
            ..ScannerConfig::default()
        };
        validate_scanner_config(&config).unwrap();
    }

    #[test]
    fn scanner_config_validation_rejects_invalid_rules_without_echoing_pattern() {
        let good = custom_rule("stable-id".into());
        for field in ["id", "name", "pattern"] {
            let mut rule = good.clone();
            match field {
                "id" => rule.id = "  ".into(),
                "name" => rule.name = "  ".into(),
                _ => rule.pattern = "  ".into(),
            }
            assert!(validate_custom_rule(&rule).is_err());
        }
        let mut rule = good.clone();
        rule.target = "url".into();
        assert!(validate_custom_rule(&rule).is_err());
        rule = good.clone();
        rule.pattern = "private-synthetic-value[".into();
        let error = validate_custom_rule(&rule).unwrap_err();
        assert!(error.contains("invalid regex"));
        assert!(!error.contains("private-synthetic-value"));
        for field in [
            "id",
            "name",
            "target",
            "header_name",
            "pattern",
            "category",
            "description",
        ] {
            let mut value = serde_json::to_value(&good).unwrap();
            value[field] = serde_json::json!("x".repeat(MAX_SCANNER_FIELD_BYTES + 1));
            let rule: CustomRule = serde_json::from_value(value).unwrap();
            assert!(validate_custom_rule(&rule)
                .unwrap_err()
                .contains("cannot exceed"));
        }
        let config = ScannerConfig {
            custom_rules: vec![good.clone(), custom_rule(" stable-id ".into())],
            ..ScannerConfig::default()
        };
        assert!(validate_scanner_config(&config)
            .unwrap_err()
            .contains("duplicated"));
    }

    #[test]
    fn scanner_config_validation_checks_total_size_and_count() {
        let rule = custom_rule("one".into());
        let mut config = ScannerConfig {
            custom_rules: vec![rule; MAX_SCANNER_CUSTOM_RULES + 1],
            ..ScannerConfig::default()
        };
        assert!(validate_scanner_config(&config)
            .unwrap_err()
            .contains("custom rules"));
        config.custom_rules = (0..MAX_SCANNER_CUSTOM_RULES)
            .map(|index| {
                let mut rule = custom_rule(format!("rule-{index}"));
                rule.description = "x".repeat(MAX_SCANNER_FIELD_BYTES);
                rule
            })
            .collect();
        assert!(validate_scanner_config(&config)
            .unwrap_err()
            .contains("stored bytes"));
    }

    #[test]
    fn scanner_config_accepts_legacy_empty_object() {
        let config: ScannerConfig =
            serde_json::from_value(serde_json::json!({})).expect("config should deserialize");

        assert!(config.enabled);
        assert!(config.custom_rules.is_empty());
        assert_eq!(config.rules.get("jwt"), Some(&true));
        assert_eq!(config.rules.get("header"), Some(&true));
    }

    #[test]
    fn scanner_config_accepts_partial_legacy_object() {
        let config: ScannerConfig = serde_json::from_value(serde_json::json!({
            "enabled": false
        }))
        .expect("partial config should deserialize");

        assert!(!config.enabled);
        assert!(config.custom_rules.is_empty());
        assert_eq!(config.rules.get("jwt"), Some(&true));
    }

    #[test]
    fn sensitive_scanner_ignores_css_property_that_looks_like_gitlab_token() {
        let record = make_record(
            vec![],
            vec![],
            r#".icon { glyph-orientation-horizontal: 0deg; }"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "GitLab Token detected in response"),
            "CSS glyph-* properties should not be reported as GitLab tokens"
        );
    }

    #[test]
    fn sensitive_scanner_detects_documented_gitlab_token_prefixes() {
        let record = make_record(
            vec![],
            vec![],
            r#"runner_token = "glrt-ABCDEFGHIJKLMNOPQRSTUV123456";"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "GitLab Token detected in response"),
            "documented GitLab token prefixes should still be reported"
        );
    }

    // All token-shaped test values are synthetic, not usable credentials.
    const SYNTHETIC_REPLICATE_TOKEN: &str = "r8_Ab1Cd2Ab1Cd2Ab1Cd2Ab1Cd2Ab1Cd2Ab1Cd2Xy";

    fn replicate_findings_for_body(
        body: &str,
        content_type: &str,
        status: u16,
    ) -> Vec<ScannerFinding> {
        let mut record = make_record(vec![], vec![("Content-Type", content_type)], body, status);
        record.response.as_mut().unwrap().content_type = Some(content_type.into());
        findings_for_rule(&record, "disclosure")
            .into_iter()
            .filter(|finding| finding.title == "Replicate API Token detected in response")
            .collect()
    }

    #[test]
    fn replicate_token_boundary_rejects_opaque_ascii_identifiers() {
        let token = SYNTHETIC_REPLICATE_TOKEN;
        assert_eq!(token.len(), 41);
        let challenge = format!(
            "<!doctype html><script>window.challenge={{mdrd:'prefix.ABCDE{token}WXYZ.suffix'}};</script>"
        );
        assert!(replicate_findings_for_body(&challenge, "text/html", 403).is_empty());
        assert!(replicate_findings_for_body(
            &format!(r#"{{"blob":"ABCDE{token}WXYZ"}}"#),
            "application/json",
            200,
        )
        .is_empty());
        for adjacent in ["A", "z", "0", "_", "-"] {
            for body in [
                format!("{adjacent}{token}"),
                format!("{token}{adjacent}"),
                format!("{adjacent}{token}{adjacent}"),
            ] {
                assert!(
                    replicate_findings_for_body(&body, "text/plain", 200).is_empty(),
                    "{body}"
                );
            }
        }
    }

    #[test]
    fn replicate_token_boundary_preserves_delimiters_and_exact_evidence() {
        let token = SYNTHETIC_REPLICATE_TOKEN;
        for (content_type, body) in [
            ("text/plain", token.to_string()),
            ("text/plain", format!("'{token}'")),
            ("text/plain", format!("\"{token}\"")),
            ("text/plain", format!("\n{token}\n")),
            ("text/plain", format!("({token});")),
            ("application/json", format!(r#"{{"token":"{token}"}}"#)),
            (
                "text/html",
                format!("<!doctype html><script>const replicateToken=\"{token}\";</script>"),
            ),
            ("text/plain", format!("Authorization: Bearer {token}\r\n")),
            (
                "text/plain",
                format!("https://example.com/?token={token}&view=1"),
            ),
        ] {
            // A challenge/error status does not suppress a separately delimited
            // supported token. Header-shaped text is still response body text.
            for status in [200, 403] {
                let findings = replicate_findings_for_body(&body, content_type, status);
                assert_eq!(findings.len(), 1, "{content_type} / {status} / {body}");
                let finding = &findings[0];
                assert_eq!(finding.severity, Severity::High);
                assert_eq!(finding.category, "disclosure");
                assert!(finding.rule_id.is_empty());
                assert_eq!(finding.evidence, token);
                assert_eq!(finding.evidence.len(), 41);
                assert_eq!(finding_scope(finding), token);
                let body_line = body[..body.find(token).unwrap()]
                    .bytes()
                    .filter(|byte| *byte == b'\n')
                    .count();
                assert_eq!(
                    finding.location,
                    Some(FindingLocation {
                        side: "response".into(),
                        section: "body".into(),
                        line: Some(body_line + 4),
                    })
                );
            }
        }
    }

    #[test]
    fn replicate_token_boundary_preserves_unicode_prose_adjacency() {
        let token = SYNTHETIC_REPLICATE_TOKEN;
        for (prefix, suffix) in [
            ("é", ""),
            ("", "é"),
            ("前", "後"),
            ("\u{301}", ""),
            ("", "\u{301}"),
            ("“", "”"),
        ] {
            let body = format!("{prefix}{token}{suffix}");
            let findings = replicate_findings_for_body(&body, "text/plain; charset=utf-8", 200);
            assert_eq!(findings.len(), 1, "{body}");
            assert_eq!(findings[0].evidence, token);
            assert_eq!(findings[0].severity, Severity::High);
            assert_eq!(
                findings[0].location,
                Some(FindingLocation {
                    side: "response".into(),
                    section: "body".into(),
                    line: Some(4),
                })
            );
        }
    }

    #[test]
    fn replicate_token_boundary_continues_after_rejected_candidate() {
        let rejected = SYNTHETIC_REPLICATE_TOKEN;
        for accepted in [rejected.to_string(), format!("r8_{}Xy", "Ef3Gh4".repeat(6))] {
            assert_eq!(accepted.len(), 41);
            let body = format!("前ABCDE{rejected}WXYZ\n中\n後\"{accepted}\"");
            let record = make_record(
                vec![],
                vec![
                    ("Content-Type", "text/plain; charset=utf-8"),
                    ("X-Example-Note", rejected),
                ],
                &body,
                200,
            );
            let findings: Vec<_> = findings_for_rule(&record, "disclosure")
                .into_iter()
                .filter(|finding| finding.title == "Replicate API Token detected in response")
                .collect();
            assert_eq!(findings.len(), 1);
            assert_eq!(findings[0].evidence, accepted);
            assert_eq!(findings[0].evidence.len(), 41);
            assert_eq!(findings[0].severity, Severity::High);
            assert_eq!(finding_scope(&findings[0]), accepted);
            assert_eq!(
                findings[0].location,
                Some(FindingLocation {
                    side: "response".into(),
                    section: "body".into(),
                    line: Some(7),
                })
            );
            let raw = raw_response_text_for_finding(&record).unwrap();
            assert_eq!(raw.lines().nth(6).unwrap(), format!("後\"{accepted}\""));
        }
    }

    #[test]
    fn replicate_token_boundary_keeps_existing_supported_format() {
        for body in [
            format!("r8_{}", "A".repeat(37)),
            format!("r8_{}", "A".repeat(39)),
            format!("R8_{}", "A".repeat(38)),
            format!("r8_{}-Z", "A".repeat(36)),
            format!("r8_{}_Z", "A".repeat(36)),
        ] {
            assert!(
                replicate_findings_for_body(&body, "text/plain", 200).is_empty(),
                "{body}"
            );
        }
    }

    #[test]
    fn replicate_token_boundary_does_not_suppress_other_provider_findings() {
        let github = github_token("Ab1Cd2");
        let body = format!(
            "<script>window.challenge={{mdrd:'ABCDE{}WXYZ'}};const credential=\"{github}\";</script>",
            SYNTHETIC_REPLICATE_TOKEN
        );
        let record = make_record(vec![], vec![("Content-Type", "text/html")], &body, 403);
        let findings = findings_for_rule(&record, "disclosure");
        assert!(!findings
            .iter()
            .any(|finding| finding.title == "Replicate API Token detected in response"));
        let github_finding = findings
            .iter()
            .find(|finding| finding.title == "GitHub Personal Access Token detected in response")
            .expect("the Replicate boundary check must not suppress another provider");
        assert_eq!(github_finding.evidence, github);
        assert_eq!(github_finding.severity, Severity::High);
    }

    #[test]
    fn sensitive_scanner_ignores_password_validation_copy() {
        let record = make_record(
            vec![],
            vec![],
            r#"{ "password": "Password is required", "confirmPassword": "Confirm password" }"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Password detected in response"),
            "validation copy should not be reported as a password leak"
        );
    }

    #[test]
    fn sensitive_scanner_ignores_password_policy_copy() {
        let record = make_record(
            vec![],
            vec![],
            r#"{ "password": "At least 8 characters", "password_hint": "Minimum length required" }"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Password detected in response"),
            "password policy text should not be reported as a leaked password value"
        );
    }

    #[test]
    fn sensitive_scanner_ignores_password_failure_copy() {
        let record = make_record(
            vec![],
            vec![],
            r#"{ "password": "Authentication failed", "password_error": "Incorrect password" }"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Password detected in response"),
            "password failure text should not be reported as a leaked password value"
        );
    }

    #[test]
    fn sensitive_scanner_detects_likely_hardcoded_password() {
        let record = make_record(
            vec![],
            vec![],
            r#"{ "password": "CorrectHorseBattery99" }"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "Password detected in response"),
            "likely hardcoded passwords should still be reported"
        );
    }

    #[test]
    fn sensitive_scanner_ignores_masked_password_values() {
        let of_dots = [
            "*", "\u{25cf}", "&#x2022;", "&#8226;", "&bull;",
            // As PHP and Python write them in JSON.
            r"\u2022", r"\u25cf", r"\u25CF", r"\u002a",
        ];
        let of_dots = of_dots.map(|it| it.repeat(8));
        // CircleCI shows the last four letters.
        for dot in of_dots
            .iter()
            .map(String::as_str)
            .chain(["xxxx7Kd9", "xxxxQ2!z"])
        {
            let body = format!(r#"{{ "password": "{dot}" }}"#);
            let record = make_record(vec![], vec![], &body, 200);
            let findings = scan_transaction(&record, &ScannerConfig::default());

            assert!(
                !findings
                    .iter()
                    .any(|finding| finding.title == "Password detected in response"),
                "masked password placeholders should not be reported as leaked passwords: {dot}"
            );
        }
    }

    #[test]
    fn sensitive_scanner_ignores_placeholder_api_key_values() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"api_key":"your_api_key_here","access_token":"redacted"}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| {
                finding.title.contains("API Key/Secret pattern")
                    || finding.title.contains("Secret/Token pattern")
            }),
            "placeholder generic secrets should not create Findings"
        );
    }

    #[test]
    fn sensitive_scanner_ignores_public_identifiers_in_generic_api_key_fields() {
        for body in [
            r#"{"api_key":"AIzaabcdefghijklmnopqrstuvwxyz123456789"}"#,
            r#"{"api_key":"pk_live_1234567890abcdefghijklmnop"}"#,
        ] {
            let record = make_record(
                vec![],
                vec![("content-type", "application/json")],
                body,
                200,
            );
            let findings = scan_transaction(&record, &ScannerConfig::default());

            assert!(
                !findings
                    .iter()
                    .any(|finding| finding.title.contains("API Key/Secret pattern")),
                "{body} should not create generic secret Findings for public client identifiers"
            );
        }
    }

    #[test]
    fn sensitive_scanner_ignores_header_value_copy_as_generic_secret() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "Required request header: X-Api-Key: HeaderValueForRequests12345",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| {
                finding.title.contains("API Key/Secret pattern")
                    || finding.title.contains("Secret/Token pattern")
            }),
            "header documentation values should not create generic secret Findings"
        );
    }

    #[test]
    fn sensitive_scanner_ignores_generic_key_prefix_without_mailgun_context() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"cache_key":"cache-key-1234567890abcdefghijklmnopqrstuv"}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("Mailgun API Key")),
            "generic key-* identifiers should not be treated as Mailgun keys without context"
        );
    }

    #[test]
    fn sensitive_scanner_reports_mailgun_key_with_mailgun_context() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"mailgun_api_key":"key-1234567890abcdefghijklmnopqrstuv"}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title.contains("Mailgun API Key")),
            "Mailgun key-shaped values with Mailgun context should still be reported"
        );
    }

    #[test]
    fn sensitive_scanner_ignores_google_oauth_client_id() {
        let body = r#"{"client_id":"123456789012-abcdefghijklmnopqrstuvwxyz123456.apps.googleusercontent.com"}"#;
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            body,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("Google OAuth Client ID")),
            "OAuth client IDs are public identifiers and should not create secret findings"
        );
    }

    #[test]
    fn sensitive_scanner_ignores_public_sentry_dsn() {
        let body = r#"{"dsn":"https://abc123@o123456.ingest.sentry.io/78910"}"#;
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            body,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("Sentry DSN")),
            "Sentry browser DSNs are public project identifiers and should not create secret findings"
        );
    }

    #[test]
    fn sensitive_scanner_ignores_firebase_app_url() {
        let body = r#"{"authDomain":"demo-project.firebaseapp.com"}"#;
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            body,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("Firebase app URL")),
            "Firebase app URLs are public auth domains and should not create disclosure findings"
        );
    }

    #[test]
    fn sensitive_scanner_ignores_public_google_api_key() {
        let body = r#"{"googleMapsApiKey":"AIzaabcdefghijklmnopqrstuvwxyz123456789"}"#;
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            body,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("Google API Key")),
            "browser Google API keys are commonly public identifiers and should not create default Findings"
        );
    }

    #[test]
    fn every_secret_of_one_kind_is_listed_once_and_twenty_at_most() {
        let key = |n: usize| format!("npm_{n:036}");
        let secrets = |body: &str, title: &str| -> Vec<(String, Option<usize>)> {
            let record = make_record(vec![], vec![("content-type", "text/plain")], body, 200);
            scan_transaction(&record, &ScannerConfig::default())
                .into_iter()
                .filter(|finding| finding.title == title)
                .map(|finding| {
                    let line = finding.location.and_then(|location| location.line);
                    (finding.evidence, line)
                })
                .collect()
        };
        let npm = "npm Access Token detected in response";
        // One header, so the body begins on line 4.
        assert_eq!(
            secrets(&format!("{}\n{}\n{}", key(1), key(2), key(1)), npm),
            [(key(1), Some(4)), (key(2), Some(5))]
        );
        let many = (0..25).map(key).collect::<Vec<_>>().join("\n");
        let listed = secrets(&many, npm);
        assert_eq!(listed.len(), 20);
        assert_eq!(listed[19], (key(19), Some(23)));
        assert_eq!(
            secrets(
                "db.password=Xk29pLm7Qw\nx=1\nsmtp.password=\"Rt5\\\"8vBn2Zq\"\nftp.password=Xk29pLm7Qw",
                "Password detected in response"
            ),
            [
                ("password=Xk29pLm7Qw".to_string(), Some(4)),
                ("password=\"Rt5\\\"8vBn2Zq\"".to_string(), Some(6))
            ]
        );
        let connection = |db: &str| format!("Server={db};User ID=sa;Password=Xk29pLm7{db}");
        let two = format!("{}\n{}", connection("one"), connection("two"));
        assert_eq!(
            secrets(&two, "Connection string with password detected in response"),
            [(connection("one"), Some(4)), (connection("two"), Some(5))]
        );
        // The password of a string is reported with the string.
        assert!(secrets(&two, "Password detected in response").is_empty());
    }

    #[tokio::test]
    async fn a_secret_beside_a_listed_one_is_listed_live_and_by_a_rescan() {
        let page =
            |body: String| make_record(vec![], vec![("content-type", "text/plain")], &body, 200);
        let key = |n: usize| format!("npm_{n:036}");
        let records = [page(key(1)), page(format!("{} {}", key(1), key(2)))];
        let config = ScannerConfig::default();
        let store = ScannerStore::new(100);
        let mut rescan = Rescan::new(config.clone());
        for record in &records {
            for finding in scan_transaction(record, &config) {
                store.push(finding).await;
            }
            rescan.scan(record);
        }
        let keys = |findings: Vec<ScannerFinding>| -> HashSet<_> {
            findings.iter().map(finding_dedup_key).collect()
        };
        let live = store.snapshot(None).await;
        for key in [key(1), key(2)] {
            assert!(live.iter().any(|finding| finding.evidence == key));
        }
        assert_eq!(keys(live), keys(rescan.finish().0));
    }

    #[test]
    fn sensitive_scanner_ignores_standalone_aws_access_key_id() {
        let body = r#"{"aws_access_key_id":"AKIA1234567890ABCDEF"}"#;
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            body,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("AWS Access Key ID")),
            "an AWS access key id without the secret half is not enough for a high-confidence secret finding"
        );
    }

    #[test]
    fn sensitive_scanner_ignores_twilio_key_sid_without_secret() {
        let key_sid = format!("SK{}", "1".repeat(32));
        let body = format!(r#"{{"twilio_key_sid":"{key_sid}"}}"#);
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            body.as_str(),
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("Twilio API Key")),
            "Twilio SK identifiers are not enough to prove a leaked secret"
        );
    }

    #[test]
    fn sensitive_scanner_ignores_firebase_database_url_without_secret() {
        let body = r#"{"databaseURL":"https://demo-project.firebaseio.com"}"#;
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            body,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("Firebase database URL")),
            "Firebase database URLs alone are not high-confidence secret disclosure"
        );
    }

    #[test]
    fn sensitive_scanner_ignores_database_urls_without_credentials() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"database":"postgres://db.internal:5432/app"}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("PostgreSQL connection string")),
            "database endpoints without embedded credentials should not create secret Findings"
        );
    }

    #[test]
    fn sensitive_scanner_ignores_database_urls_with_placeholder_passwords() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"database":"postgres://user:password@db.internal:5432/app"}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("PostgreSQL connection string")),
            "database URI template passwords should not create secret Findings"
        );
    }

    #[test]
    fn sensitive_scanner_detects_database_urls_with_passwords() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"database":"postgres://app:secretpass@db.internal:5432/app"}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title.contains("PostgreSQL connection string")),
            "database URLs with embedded passwords should still be reported"
        );
    }

    #[test]
    fn open_redirect_detection_compares_location_host_not_substrings() {
        let mut record = make_record(
            vec![],
            vec![("location", "HTTPS://example.com.evil/landing")],
            "",
            302,
        );
        record.path = "/login?next=https://example.com.evil/landing".to_string();
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "Possible open redirect"),
            "external suffix host should be reported"
        );
    }

    // Check inputs proves them with a control, and has a finding of its own.
    #[test]
    fn what_check_inputs_tells_is_not_told_of_its_rows_again() {
        use crate::model::{
            AGENT_NOTE, CHANGE_NOTE, FUZZER_NOTE, IMPORTED_NOTE, INPUTS_NOTE, PARAMS_NOTE,
            REPLAY_NOTE,
        };
        let accounts = "root:x:0:0:root:/root:/bin/bash\ndaemon:x:1:1:daemon:/usr/sbin:/bin/sh\n";
        let text = vec![("content-type", "text/plain")];
        let site = "https://k3f9a8b7c6d5e4f3.example.com/";
        let to = |site| vec![("location", site)];
        let signed = "/go?next=http://app.example.com:8080@k3f9a8b7c6d5e4f3.example.com/";
        let page = vec![("content-type", "text/html")];
        let script = "<script>location='https://k3f9a8b7c6d5e4f3.example.com/'</script>";
        let redirect = "Possible open redirect";
        // Whether the check has a finding of its own for it.
        let rows = [
            (
                "/etc/passwd in response",
                true,
                "/file?f=../../etc/passwd",
                text.clone(),
                accounts,
                200,
            ),
            (
                "win.ini in response",
                true,
                "/file?f=../../Windows/win.ini",
                text.clone(),
                "; for 16-bit app support\r\n[fonts]\r\n",
                200,
            ),
            (
                redirect,
                true,
                "/go?next=https://k3f9a8b7c6d5e4f3.example.com/",
                to(site),
                "",
                302,
            ),
            (
                redirect,
                true,
                "/go?next=http://127.0.0.1.k3f9a8b7c6d5e4f3.example.com/",
                to("http://127.0.0.1.k3f9a8b7c6d5e4f3.example.com/"),
                "",
                302,
            ),
            // The port of a host reads as a password where its server has another name.
            ("Credentials in URL", true, signed, vec![], "no", 400),
            // The address of the OAST server, of which only the calls count.
            (
                redirect,
                false,
                "/out?url=https://k3f9a8b7c6d5e4f3.oast.example.net/",
                to("https://k3f9a8b7c6d5e4f3.oast.example.net/"),
                "",
                302,
            ),
            (
                redirect,
                false,
                "/out?url=https://c3f9a8b7c6d5e4f3.example.com/",
                to("https://c3f9a8b7c6d5e4f3.example.com/"),
                "",
                302,
            ),
            // It reads no script.
            (
                redirect,
                false,
                "/go?next=https://k3f9a8b7c6d5e4f3.example.com/",
                page,
                script,
                200,
            ),
            (
                "Password hash file exposed",
                false,
                "/file?f=../../etc/shadow",
                text,
                "root:*:19000:0:99999:7:::\n",
                200,
            ),
        ];
        let titles = |row: usize, note: Option<&str>| {
            let (_, _, path, headers, body, status) = rows[row].clone();
            let mut record = make_record(vec![], headers, body, status);
            (record.host, record.path) = ("127.0.0.1".to_string(), path.to_string());
            record.notes = note.into_iter().map(str::to_string).collect();
            let found = scan_transaction(&record, &ScannerConfig::default());
            found.into_iter().map(|it| it.title).collect::<Vec<_>>()
        };
        for (row, (title, is_told, path, ..)) in rows.iter().enumerate() {
            let has = |note| titles(row, note).iter().any(|it| it == title);
            assert_eq!(has(Some(INPUTS_NOTE)), !is_told, "{title} {path}");
            // Of a person, of the agent, and of the others that send.
            for note in [
                None,
                Some(REPLAY_NOTE),
                Some(AGENT_NOTE),
                Some(FUZZER_NOTE),
                Some(IMPORTED_NOTE),
                Some(PARAMS_NOTE),
                Some(CHANGE_NOTE),
                Some("Sent by Check inputs"),
            ] {
                assert!(has(note), "{title} {note:?}: {:?}", titles(row, note));
            }
        }
        // A rule of the person has any name.
        let mut config = ScannerConfig::default();
        config.custom_rules = serde_json::from_value(serde_json::json!([{
            "id": "own", "name": "Possible open redirect", "description": "", "enabled": true,
            "severity": "low", "category": "auth", "target": "response_body", "pattern": "root:x:",
        }]))
        .unwrap();
        let mut record = make_record(vec![], rows[0].3.clone(), accounts, 200);
        record.notes = vec![INPUTS_NOTE.to_string()];
        let found = scan_transaction(&record, &config);
        let named = found
            .iter()
            .filter(|it| it.title == "Possible open redirect");
        assert_eq!(named.count(), 1);
    }

    #[test]
    fn open_redirect_detection_allows_same_host_default_port() {
        let mut record = make_record(
            vec![],
            vec![("location", "https://example.com:443/landing")],
            "",
            302,
        );
        record.path = "/login?next=https://example.com/landing".to_string();
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Possible open redirect"),
            "same host with default port should not be reported"
        );
    }

    #[test]
    fn open_redirect_detection_ignores_unrelated_external_sso_location() {
        let mut record = make_record(
            vec![],
            vec![("location", "https://idp.example/login")],
            "",
            302,
        );
        record.path = "/login?next=/dashboard".to_string();
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Possible open redirect"),
            "external SSO redirects should not be reported unless the redirect parameter controls the Location"
        );
    }

    #[test]
    fn open_redirect_detection_ignores_external_sso_location_with_nested_return_url() {
        let mut record = make_record(
            vec![],
            vec![(
                "location",
                "https://idp.example/login?return=https://evil.example/landing",
            )],
            "",
            302,
        );
        record.path = "/login?next=https://evil.example/landing".to_string();
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Possible open redirect"),
            "nested URLs inside an unrelated IdP Location should not count as controlled redirects"
        );
    }

    #[test]
    fn open_redirect_detection_requires_exact_query_parameter_name() {
        let mut record = make_record(
            vec![],
            vec![("location", "https://evil.example/landing")],
            "",
            302,
        );
        record.path = "/login?curl=https://evil.example/landing".to_string();
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Possible open redirect"),
            "substring matches like curl should not be treated as url parameters"
        );
    }

    #[test]
    fn open_redirect_detection_knows_the_usual_names_however_they_are_written() {
        for (name, expected) in [
            ("returnUrl", true),
            ("return-url", true),
            ("redirect_url", true),
            ("redirectUrl", true),
            ("redirect_to", true),
            ("return_to", true),
            ("RelayState", true),
            ("callback", true),
            ("callbackUrl", true),
            ("continue_url", true),
            ("target", true),
            ("to", true),
            ("curl", false),
            ("photo", false),
            ("my_url", false),
            ("callback_id", false),
        ] {
            let mut record = make_record(
                vec![],
                vec![("location", "https://evil.example/landing")],
                "",
                302,
            );
            record.path = format!("/login?{name}=https://evil.example/landing");
            let found = findings_for_rule(&record, "auth");
            let titles: Vec<_> = found.iter().map(|it| it.title.as_str()).collect();
            let expected = if expected {
                vec!["Possible open redirect"]
            } else {
                vec![]
            };
            assert_eq!(titles, expected, "{name}");
        }
    }

    #[test]
    fn open_redirect_detection_decodes_query_parameter_names() {
        let mut record = make_record(
            vec![],
            vec![("location", "https://evil.example/landing")],
            "",
            302,
        );
        record.path = "/login?redirect%5Furi=https://evil.example/landing".to_string();
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "Possible open redirect"),
            "percent-encoded redirect parameter names should still be detected"
        );
    }

    #[test]
    fn open_redirect_detection_treats_scheme_downgrade_as_external() {
        let mut record = make_record(
            vec![],
            vec![("location", "http://example.com:8443/callback")],
            "",
            302,
        );
        record.host = "example.com:8443".to_string();
        record.path = "/login?next=http%3A%2F%2Fexample.com%3A8443%2Fcallback".to_string();
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "Possible open redirect"),
            "same host and port with a different scheme is still a cross-origin redirect"
        );
    }

    #[test]
    fn jwt_algorithm_checks_only_use_alg_claim() {
        let token = jwt_token(
            serde_json::json!({ "alg": "RS256", "kid": "none", "hint": "HS256" }),
            serde_json::json!({ "sub": "1234", "exp": 4_102_444_800_i64 }),
        );
        let record = make_record(
            vec![("authorization", &format!("Bearer {token}"))],
            vec![("content-type", "text/html")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "JWT with alg:none"),
            "only the alg claim should trigger alg:none"
        );
        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("symmetric algorithm")),
            "symmetric JWT algorithms are not findings by themselves"
        );
    }

    #[test]
    fn jwt_scanner_does_not_report_inventory_only_findings() {
        let token = jwt_token(
            serde_json::json!({ "alg": "RS256", "typ": "JWT" }),
            serde_json::json!({ "sub": "1234", "exp": 4_102_444_800_i64 }),
        );
        let record = make_record(
            vec![("authorization", &format!("Bearer {token}"))],
            vec![("content-type", "text/html")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "jwt"),
            "a normal expiring JWT should not create inventory-only Findings"
        );
    }

    #[test]
    fn jwt_scanner_ignores_expired_token_as_noise() {
        let token = jwt_token(
            serde_json::json!({ "alg": "RS256", "typ": "JWT" }),
            serde_json::json!({ "sub": "1234", "exp": 1_i64 }),
        );
        let record = make_record(
            vec![("authorization", &format!("Bearer {token}"))],
            vec![("content-type", "text/html")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Expired JWT token"),
            "expired tokens alone are not actionable vulnerability findings"
        );
    }

    #[test]
    fn security_header_checks_treat_content_type_case_insensitively() {
        let mut record = make_record(
            vec![],
            vec![("content-type", "TEXT/HTML; Charset=UTF-8")],
            "<html></html>",
            200,
        );
        if let Some(response) = &mut record.response {
            response.content_type = Some("TEXT/HTML; Charset=UTF-8".to_string());
        }
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "Missing Content-Security-Policy"),
            "HTML content-type checks should be case-insensitive"
        );
    }

    #[test]
    fn test_jwt_detection() {
        // JWT with no expiration (header: {"alg":"HS256","typ":"JWT"}, payload: {"sub":"1234"})
        let token = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0In0.abc123";
        let record = make_record(
            vec![("authorization", &format!("Bearer {token}"))],
            vec![("content-type", "text/html")],
            "",
            200,
        );
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);
        assert!(
            findings
                .iter()
                .any(|f| f.category == "jwt" && f.title.contains("without expiration")),
            "Should detect JWT without expiration"
        );
    }

    #[test]
    fn jwt_detection_accepts_uppercase_bearer_scheme_and_empty_signature() {
        let token = jwt_token(
            serde_json::json!({ "alg": "none", "typ": "JWT" }),
            serde_json::json!({ "sub": "1234", "exp": 4_102_444_800_i64 }),
        );
        let token = token.trim_end_matches("signature").to_string();
        let record = make_record(
            vec![("authorization", &format!("BEARER   {token}"))],
            vec![("content-type", "text/html")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "JWT with alg:none"),
            "case-insensitive bearer schemes and empty signatures should be analyzed"
        );
    }

    #[test]
    fn jwt_detection_decodes_url_encoded_cookie_values() {
        let token = jwt_token(
            serde_json::json!({ "alg": "HS256", "typ": "JWT" }),
            serde_json::json!({ "sub": "1234" }),
        );
        let encoded_token = token.replace('.', "%2E");
        let record = make_record(
            vec![("cookie", &format!("session=\"{encoded_token}\""))],
            vec![("content-type", "text/html")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "JWT without expiration"),
            "percent-encoded JWT cookie values should still be analyzed"
        );
    }

    #[test]
    fn jwt_detection_decodes_url_encoded_bearer_tokens() {
        let token = jwt_token(
            serde_json::json!({ "alg": "HS256", "typ": "JWT" }),
            serde_json::json!({ "sub": "1234" }),
        );
        let encoded_token = token.replace('.', "%2E");
        let record = make_record(
            vec![("authorization", &format!("Bearer {encoded_token}"))],
            vec![("content-type", "text/html")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "JWT without expiration"),
            "percent-encoded bearer JWTs should still be analyzed"
        );
    }

    // It answers from memory where the last part was the same.
    #[test]
    fn the_algorithm_of_a_token_is_its_own_whatever_came_before() {
        let parts = [
            (r#"{"alg":"HS256"}"#, Some("hs256")),
            (r#"{"alg":"none"}"#, Some("none")),
            (r#"{"typ":"JWT"}"#, None),
            ("not-json", None),
            ("", None),
        ];
        for before in ["", parts[0].0, parts[1].0] {
            for (header, alg) in parts {
                jwt_alg(&URL_SAFE_NO_PAD.encode(before));
                let read = jwt_alg(&URL_SAFE_NO_PAD.encode(header));
                assert_eq!(read.as_deref(), alg, "{header} after {before}");
            }
        }
    }

    #[test]
    fn jwt_detection_ignores_three_part_non_json_bearer_tokens() {
        let token = format!(
            "{}.{}.signature",
            URL_SAFE_NO_PAD.encode("not-json"),
            URL_SAFE_NO_PAD.encode("also-not-json")
        );
        let record = make_record(
            vec![("authorization", &format!("Bearer {token}"))],
            vec![("content-type", "text/html")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "jwt"),
            "opaque three-part bearer tokens should not be reported as JWT findings"
        );
    }

    #[test]
    fn jwt_detection_requires_actual_exp_claim() {
        let token = jwt_token(
            serde_json::json!({ "alg": "HS256", "typ": "JWT" }),
            serde_json::json!({ "message": "missing \"exp\" claim" }),
        );
        let record = make_record(
            vec![("authorization", &format!("Bearer {token}"))],
            vec![("content-type", "text/html")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "JWT without expiration"),
            "expiration detection should inspect JSON claims, not substring text"
        );
    }

    #[test]
    fn jwt_detection_decodes_url_encoded_body_tokens() {
        let token = jwt_token(
            serde_json::json!({ "alg": "HS256", "typ": "JWT" }),
            serde_json::json!({ "sub": "1234" }),
        );
        let encoded_token = token.replace('.', "%2E");
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            &format!(r#"{{"token":"{encoded_token}"}}"#),
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "JWT without expiration"),
            "percent-encoded JWTs in response bodies should still be analyzed"
        );
    }

    #[test]
    fn jwt_detection_ignores_body_tokens_without_token_context() {
        let token = jwt_token(
            serde_json::json!({ "alg": "HS256", "typ": "JWT" }),
            serde_json::json!({ "sub": "1234" }),
        );
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            &format!(r#"<pre>{token}</pre>"#),
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "jwt"),
            "body JWT-looking strings need token/auth context before creating Findings"
        );
    }

    #[test]
    fn jwt_detection_accepts_non_object_payload_prefix_in_body_tokens() {
        let token = jwt_token(
            serde_json::json!({ "alg": "none", "typ": "JWT" }),
            serde_json::json!({}),
        );
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            &format!(r#"{{"token":"{token}"}}"#),
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings
            .iter()
            .any(|finding| finding.title == "JWT with alg:none"));
    }

    // An RFC, an article and an API description were High, as if the server gave the
    // token of their example out.
    #[test]
    fn an_unsigned_token_is_high_only_where_it_is_given_out() {
        let token = jwt_token(
            serde_json::json!({ "alg": "none", "typ": "JWT" }),
            serde_json::json!({ "sub": "anna", "exp": 4_102_444_800_i64 }),
        );
        let token = token.trim_end_matches("signature");
        let (json, html) = ("application/json", "text/html");
        let string = |text: String| serde_json::Value::from(text).to_string();
        let given = format!(r#"{{"access_token":"{token}"}}"#);
        for (kind, body, expected) in [
            (json, given.clone(), Severity::High),
            // In a text of JSON, as an app of one page gets its state.
            (
                json,
                format!(r#"{{"state":{}}}"#, string(given.clone())),
                Severity::High,
            ),
            (
                html,
                format!(r#"<input name="token" value="{token}">"#),
                Severity::High,
            ),
            (
                html,
                format!("<script>var token='{token}';</script>"),
                Severity::High,
            ),
            (
                "application/javascript",
                format!(r#"var token="{token}""#),
                Severity::High,
            ),
            // The example first, and then one that is given out.
            (
                html,
                format!("<p>A token is {token}</p><script>x={given}</script>"),
                Severity::High,
            ),
            (
                "text/plain",
                format!("An unsecured JWT, a token such as\n\n     {token}\n"),
                Severity::Low,
            ),
            (
                html,
                format!("<p>A forged token:</p><pre>{token}</pre>"),
                Severity::Low,
            ),
            (
                html,
                format!("<p>A token: <code>\"{token}\"</code></p>"),
                Severity::Low,
            ),
            (
                json,
                format!(r#"{{"id":7,"body":"Change the token to {token} and send it."}}"#),
                Severity::Low,
            ),
            (
                json,
                format!(r#"{{"openapi":"3.0.3","token":{{"example":"{token}"}}}}"#),
                Severity::Low,
            ),
            (
                "text/markdown",
                format!("The token:\n\n```json\n{given}\n```\n"),
                Severity::Low,
            ),
        ] {
            let record = make_record(vec![], vec![("content-type", kind)], &body, 200);
            let found = findings_for_rule(&record, "jwt");
            let mut told: Vec<_> = found.iter().map(|it| (&*it.title, &it.severity)).collect();
            told.dedup();
            assert_eq!(told, [(ALG_NONE, &expected)], "{body}");
            let is_a_text = found[0].detail.contains("has it in a text");
            assert_eq!(is_a_text, expected == Severity::Low, "{}", found[0].detail);
        }
        let cookie = format!("session={token}; Path=/");
        let record = make_record(vec![], vec![("set-cookie", &cookie)], "", 200);
        assert_eq!(
            findings_for_rule(&record, "jwt")[0].severity,
            Severity::High
        );
    }

    // An earlier version called the example High, and the person has put it away.
    #[tokio::test]
    async fn an_example_that_was_hidden_as_high_does_not_come_back_as_low() {
        let none = serde_json::json!({ "alg": "none" });
        let token = jwt_token(none, serde_json::json!({ "exp": 4_102_444_800_i64 }));
        let page = format!("<p>A token: <pre>{token}</pre>");
        let html = vec![("content-type", "text/html")];
        let example = make_record(vec![], html, &page, 200);
        let found = |record: &TransactionRecord| findings_for_rule(record, "jwt").remove(0);
        let mut earlier = found(&example);
        (earlier.severity, earlier.hidden) = (Severity::High, true);
        let store = ScannerStore::from_findings(100, vec![earlier.clone()]);
        assert!(!store.push(found(&example)).await);
        // And after a rescan.
        store.replace_all(vec![earlier, found(&example)]).await;
        assert_eq!((store.count().await, store.hidden_count().await), (0, 1));
        // One that is given out is another matter, whichever came first.
        let store = ScannerStore::new(100);
        assert!(store.push(found(&example)).await);
        assert!(
            store
                .push(found(&json_of(&format!(r#"{{"token":"{token}"}}"#))))
                .await
        );
    }

    #[test]
    fn test_missing_security_headers() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            "<html></html>",
            200,
        );
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);
        assert!(
            findings
                .iter()
                .any(|f| f.title.contains("Content-Security-Policy")),
            "Should detect missing CSP"
        );
    }

    #[test]
    fn security_header_checks_reject_invalid_hsts_values() {
        let record = make_record(
            vec![],
            vec![
                ("content-security-policy", "default-src 'self'"),
                ("strict-transport-security", "max-age=0"),
                ("x-content-type-options", "nosniff"),
                ("x-frame-options", "DENY"),
            ],
            "<html></html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings
            .iter()
            .any(|finding| finding.title == "Missing Strict-Transport-Security"));
    }

    #[test]
    fn hsts_is_checked_on_navigations_and_their_redirects_only() {
        let mut redirect = make_record(
            vec![("sec-fetch-dest", "document")],
            vec![("location", "https://www.example.com/")],
            "",
            301,
        );
        if let Some(response) = &mut redirect.response {
            response.content_type = None;
        }
        let findings = scan_transaction(&redirect, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "Missing Strict-Transport-Security"),
            "an apex that only redirects still needs HSTS"
        );
        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Missing Content-Security-Policy"),
            "page-only header checks should still skip non-HTML redirects"
        );

        let mut script = make_record(vec![("sec-fetch-dest", "script")], vec![], "let a;", 200);
        if let Some(response) = &mut script.response {
            response.content_type = Some("application/javascript".into());
        }
        let fragment = make_record(
            vec![("sec-fetch-dest", "empty")],
            vec![],
            "<div>row</div>",
            200,
        );
        for record in [script, fragment] {
            assert!(
                !scan_transaction(&record, &ScannerConfig::default())
                    .iter()
                    .any(|finding| finding.category == "header"),
                "a script or a fragment a page loads is not a document"
            );
        }
    }

    #[test]
    fn security_header_checks_reject_invalid_content_type_options() {
        let record = make_record(
            vec![],
            vec![
                ("content-security-policy", "default-src 'self'"),
                ("strict-transport-security", "max-age=31536000"),
                ("x-content-type-options", "sniff"),
                ("x-frame-options", "DENY"),
            ],
            "<html></html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings
            .iter()
            .any(|finding| finding.title == "Missing X-Content-Type-Options"));
    }

    #[test]
    fn security_header_checks_reject_invalid_frame_protection() {
        let record = make_record(
            vec![],
            vec![
                ("content-security-policy", "default-src 'self'"),
                ("strict-transport-security", "max-age=31536000"),
                ("x-content-type-options", "nosniff"),
                ("x-frame-options", "ALLOWALL"),
            ],
            "<html></html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings
            .iter()
            .any(|finding| finding.title == "Missing X-Frame-Options"));
    }

    #[test]
    fn security_header_checks_reject_empty_frame_ancestors_directive() {
        let record = make_record(
            vec![],
            vec![
                ("content-security-policy", "frame-ancestors"),
                ("strict-transport-security", "max-age=31536000"),
                ("x-content-type-options", "nosniff"),
            ],
            "<html></html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings
            .iter()
            .any(|finding| finding.title == "Missing X-Frame-Options"));
    }

    #[test]
    fn page_header_checks_skip_binary_response_without_content_type() {
        let mut record = make_record(vec![], vec![], "", 200);
        if let Some(response) = &mut record.response {
            response.body_preview = STANDARD.encode([0x89, b'P', b'N', b'G']);
            response.body_encoding = BodyEncoding::Base64;
            response.body_size = 4;
            response.content_type = None;
        }
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Missing Content-Security-Policy"),
            "binary responses without content-type should not be treated as HTML pages"
        );
        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Missing Referrer-Policy header"),
            "binary responses without content-type should not get page-only misconfig findings"
        );
    }

    #[test]
    fn security_header_checks_skip_error_html_pages() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            "<html><body>Not found</body></html>",
            404,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| {
                finding.title == "Missing Content-Security-Policy"
                    || finding.title == "Missing Strict-Transport-Security"
                    || finding.title == "Missing X-Content-Type-Options"
                    || finding.title == "Missing X-Frame-Options"
            }),
            "missing security headers on error HTML pages are too noisy for passive findings"
        );
    }

    #[test]
    fn session_token_detection_requires_exact_query_parameter_name() {
        let mut record = make_record(vec![], vec![("content-type", "text/html")], "", 200);
        record.path = "/search?notoken=1&xapi_key=2".to_string();
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.starts_with("Session/token parameter")),
            "token-like substrings inside unrelated parameter names should not be reported"
        );
    }

    #[test]
    fn session_token_detection_decodes_exact_query_parameter_name() {
        let mut record = make_record(vec![], vec![("content-type", "text/html")], "", 200);
        record.path = "/search?access%5Ftoken=abc123def456".to_string();
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "Session/token parameter in URL: access_token"),
            "percent-encoded token parameter names should be reported"
        );
    }

    #[test]
    fn session_token_detection_ignores_empty_or_placeholder_values() {
        for path in [
            "/search?token=",
            "/search?access_token=your_token_here",
            "/search?api_key=********",
        ] {
            let mut record = make_record(vec![], vec![("content-type", "text/html")], "", 200);
            record.path = path.to_string();
            let findings = scan_transaction(&record, &ScannerConfig::default());

            assert!(
                !findings
                    .iter()
                    .any(|finding| finding.title.starts_with("Session/token parameter")),
                "{path} should not report empty or placeholder token values"
            );
        }
    }

    #[test]
    fn session_token_detection_ignores_public_api_key_identifiers() {
        for key in [
            "AIzaabcdefghijklmnopqrstuvwxyz123456789",
            "pk_live_1234567890abcdefghijklmnop",
        ] {
            let cookie = format!("api_key={key}");
            let mut record = make_record(
                vec![("cookie", cookie.as_str())],
                vec![("content-type", "text/html")],
                "",
                200,
            );
            let path = format!("/maps?api_key={key}");
            record.path = path.clone();
            let findings = scan_transaction(&record, &ScannerConfig::default());

            assert!(
                !findings
                    .iter()
                    .any(|finding| finding.title.starts_with("Session/token parameter")),
                "{path} should not report public client identifiers as session tokens"
            );
        }
    }

    #[test]
    fn session_token_detection_still_reports_random_api_key_parameter() {
        let mut record = make_record(
            vec![("cookie", "api_key=Ab3dEf6hIj9kLm2nOp5qRs8t")],
            vec![("content-type", "text/html")],
            "",
            200,
        );
        record.path = "/api?api_key=Ab3dEf6hIj9kLm2nOp5qRs8t".to_string();
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "Session/token parameter in URL: api_key"),
            "non-public API key-looking query values should still be reported"
        );
    }

    #[test]
    fn session_token_detection_reports_actual_matrix_parameter_name() {
        let mut record = make_record(vec![], vec![("content-type", "text/html")], "", 200);
        record.path = "/app;foo=bar;jsessionid=abc123def456".to_string();
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "Session/token parameter in URL: jsessionid"),
            "matrix path scanning should report the actual session parameter"
        );
        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Session/token parameter in URL: foo"),
            "unrelated matrix parameters should not be reported as session tokens"
        );
    }

    #[test]
    fn session_token_detection_needs_the_cookie_value_for_generic_names() {
        let reported = |path: &str, cookie: Option<&str>| {
            let headers = cookie.map(|cookie| vec![("cookie", cookie)]);
            let mut record = make_record(
                headers.unwrap_or_default(),
                vec![("content-type", "text/html")],
                "",
                200,
            );
            record.path = path.to_string();
            scan_transaction(&record, &ScannerConfig::default())
                .iter()
                .any(|finding| finding.title.starts_with("Session/token parameter in URL"))
        };

        assert!(!reported("/b?sid=abcdef1234567890", None));
        assert!(!reported(
            "/b?token=abcdef1234567890",
            Some("token=other1234567890")
        ));
        assert!(reported(
            "/b?sid=abcdef1234567890",
            Some("lang=en; sid=abcdef1234567890")
        ));
        assert!(reported(
            "/b?token=Ab3d%2BEf6hIj9kLm2n",
            Some("t=Ab3d+Ef6hIj9kLm2n")
        ));
        assert!(reported("/b?access_token=abcdef1234567890", None));
        assert!(reported("/app;jsessionid=abcdef1234567890", None));
    }

    #[test]
    fn internal_ip_pattern_reports_full_private_ipv4_address() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"upstream":"10.1.2.3"}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| {
                finding.title.contains("Internal IP address")
                    && finding.evidence.contains("10.1.2.3")
            }),
            "10/8 addresses should include all four octets in evidence"
        );
    }

    #[test]
    fn internal_ip_pattern_detects_private_ip_url_endpoint() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/javascript")],
            r#"const apiBase = "http://192.168.10.25:8080/status";"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| {
                finding.title.contains("Internal IP address")
                    && finding.evidence.contains("192.168.10.25")
            }),
            "private IP URL endpoints should still be reported"
        );
    }

    #[test]
    fn internal_ip_pattern_detects_camel_case_network_field() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"internalIp":"172.16.4.9"}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| {
                finding.title.contains("Internal IP address")
                    && finding.evidence.contains("172.16.4.9")
            }),
            "labeled network fields should still be reported"
        );
    }

    #[test]
    fn internal_ip_pattern_ignores_version_table_values() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/javascript")],
            r#"const TALK_VERSION = {"10.1.0.0":"10.1.0","10.2.0.0":"10.2.0"};"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("Internal IP address")),
            "version tables in bundled JavaScript should not be reported as internal IP disclosure"
        );
    }

    #[test]
    fn test_cookie_flags() {
        let record = make_record(
            vec![],
            vec![("set-cookie", "session=abc123; Path=/")],
            "",
            200,
        );
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);
        assert!(
            findings.iter().any(|f| f.title.contains("HttpOnly")),
            "Should detect missing HttpOnly"
        );
    }

    #[test]
    fn cookie_flags_are_detected_from_attributes_not_cookie_name_or_value() {
        let record = make_record(
            vec![],
            vec![(
                "set-cookie",
                "session_secure_samesite=httponly_value; Path=/",
            )],
            "",
            200,
        );
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);

        assert!(
            findings.iter().any(|f| f.title.contains("HttpOnly")),
            "Should detect missing HttpOnly when only the value contains httponly"
        );
        assert!(
            findings.iter().any(|f| f.title.contains("Secure")),
            "Should detect missing Secure when only the name contains secure"
        );
        assert!(
            findings.iter().any(|f| f.title.contains("SameSite")),
            "Should detect missing SameSite when only the name contains samesite"
        );
    }

    #[test]
    fn cookie_flags_ignore_deletion_cookies() {
        let record = make_record(
            vec![],
            vec![("set-cookie", "session=; Path=/; Max-Age=0")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "cookie"),
            "cookie deletion responses should not be reported as missing cookie flags"
        );
    }

    #[test]
    fn cookie_flags_ignore_non_auth_preference_cookies() {
        let record = make_record(vec![], vec![("set-cookie", "theme=dark; Path=/")], "", 200);
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "cookie"),
            "non-auth preference cookies should not create cookie flag Findings"
        );
    }

    #[test]
    fn cookie_flags_ignore_auth_substrings_inside_unrelated_names() {
        for cookie in [
            "accessibility=large; Path=/",
            "refreshRate=60; Path=/",
            "assessment_id=abc123; Path=/",
        ] {
            let record = make_record(vec![], vec![("set-cookie", cookie)], "", 200);
            let findings = scan_transaction(&record, &ScannerConfig::default());

            assert!(
                !findings.iter().any(|finding| finding.category == "cookie"),
                "{cookie} should not be treated as an auth/session cookie"
            );
        }
    }

    #[test]
    fn cookie_flags_still_detect_access_token_cookie() {
        let record = make_record(
            vec![],
            vec![("set-cookie", "access_token=abc123; Path=/")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| finding.category == "cookie"),
            "access_token cookies should still require security flags"
        );
    }

    #[test]
    fn cookie_flags_detect_remember_token_cookie() {
        let record = make_record(
            vec![],
            vec![("set-cookie", "remember_token=Ab3dEf6hIj9kLm2nOp5q; Path=/")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| finding.category == "cookie"),
            "persistent-login remember_token cookies should require security flags"
        );
    }

    #[test]
    fn cookie_flags_ignore_malformed_null_cookie() {
        let record = make_record(vec![], vec![("set-cookie", "null")], "", 200);
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "cookie"),
            "malformed/null Set-Cookie values should not create cookie flag Findings"
        );
    }

    #[test]
    fn cache_context_wording_qualifies_observed_indicators() {
        for (request_headers, session_headers) in [
            (
                vec![],
                vec![(
                    "Set-Cookie",
                    "JSESSIONID=synthetic-session; Path=/; Secure; HttpOnly",
                )],
            ),
            (vec![("Cookie", "JSESSIONID=synthetic-session")], vec![]),
            (
                vec![("Authorization", "Bearer synthetic-credential")],
                vec![],
            ),
        ] {
            for public in [false, true] {
                let mut response_headers = vec![("Content-Type", "text/html"), MODIFIED];
                response_headers.extend(session_headers.clone());
                if public {
                    response_headers.push(("Cache-Control", "public, max-age=60"));
                }
                let cache_header_line = response_headers.len() + 1;
                let record = make_record(
                    request_headers.clone(),
                    response_headers,
                    "<html>Example content</html>",
                    200,
                );
                let findings = findings_for_rule(&record, "misconfig");
                assert_eq!(findings.len(), 1);
                let finding = &findings[0];
                let (title, detail, severity, evidence, section, line) = if public {
                    (
                        "Cache-Control: public with session or authorization indicators",
                        "A session cookie or Authorization was seen, and the answer has Cache-Control: public. A shared cache may keep it.",
                        Severity::Medium,
                        "Cache-Control: public, max-age=60",
                        "header",
                        Some(cache_header_line),
                    )
                } else {
                    (
                        "Missing Cache-Control with session or authorization indicators",
                        "A session cookie or Authorization was seen, and the answer has no Cache-Control. A browser or proxy may keep it.",
                        Severity::Low,
                        "",
                        "headers",
                        None,
                    )
                };
                assert_eq!(finding.title, title);
                assert_eq!(finding.detail, detail);
                assert_eq!(finding.severity, severity);
                assert_eq!(finding.category, "misconfig");
                assert!(finding.rule_id.is_empty());
                assert_eq!(finding.evidence, evidence);
                assert_eq!(
                    finding.location,
                    Some(FindingLocation {
                        side: "response".into(),
                        section: section.into(),
                        line,
                    })
                );
            }
        }
    }

    #[test]
    fn cache_context_wording_preserves_no_indicator_controls() {
        for (request_headers, session_headers) in [
            (vec![], vec![]),
            (vec![("Authorization", " ")], vec![]),
            (
                vec![("Cookie", "csrf_token=synthetic-token; theme=dark")],
                vec![],
            ),
            (
                vec![],
                vec![("Set-Cookie", "JSESSIONID=deleted; Max-Age=0; Path=/")],
            ),
            (
                vec![("Cookie", "everest_session_v2=synthetic-session")],
                vec![],
            ),
        ] {
            for public in [false, true] {
                let mut response_headers = vec![("Content-Type", "text/html")];
                response_headers.extend(session_headers.clone());
                if public {
                    response_headers.push(("Cache-Control", "public, max-age=60"));
                }
                let record = make_record(
                    request_headers.clone(),
                    response_headers,
                    "<html>Example content</html>",
                    200,
                );
                assert!(findings_for_rule(&record, "misconfig").is_empty());
            }
        }
    }

    #[tokio::test]
    async fn cache_context_title_change_keeps_its_scope_and_legacy_until_rescan() {
        // A missing policy is the host's; a public one is its endpoint's.
        for (response_headers, legacy_title, scope) in [
            (
                vec![MODIFIED],
                "Missing Cache-Control on authenticated response",
                "",
            ),
            (
                vec![("Cache-Control", "public, max-age=60")],
                "Cache-Control: public on authenticated response",
                "/test",
            ),
        ] {
            let record = make_record(
                vec![("Authorization", "Bearer synthetic-credential")],
                response_headers,
                "<html>Example content</html>",
                200,
            );
            let current = findings_for_rule(&record, "misconfig").remove(0);
            let mut legacy = current.clone();
            legacy.id = Uuid::new_v4();
            legacy.title = legacy_title.into();
            assert_eq!(finding_scope(&current), scope);
            assert_eq!(finding_scope(&legacy), finding_scope(&current));
            assert_ne!(finding_dedup_key(&legacy), finding_dedup_key(&current));
            let mut same_endpoint = current.clone();
            same_endpoint.path = "/test?view=next".into();
            assert_eq!(
                finding_dedup_key(&current),
                finding_dedup_key(&same_endpoint)
            );
            let mut different_endpoint = current.clone();
            different_endpoint.path = "/another".into();
            assert_eq!(
                finding_dedup_key(&current) == finding_dedup_key(&different_endpoint),
                scope.is_empty()
            );

            // A title change does not migrate saved findings: live capture can
            // coexist with the legacy title until an explicit successful Rescan.
            let store = ScannerStore::from_findings(10, vec![legacy]);
            assert!(store.push(current.clone()).await);
            assert!(!store.push(same_endpoint).await);
            assert_eq!(store.count().await, 2);
            let restored = ScannerStore::from_findings(10, store.snapshot(None).await);
            assert_eq!(restored.count().await, 2);
        }
    }

    // What thirteen sessions of real use showed: seven in ten of the findings
    // listed were "Missing Cache-Control", raised on redirects, errors and
    // answers with nothing in them, and on Sniper's own 502s.
    #[test]
    fn the_cache_rules_judge_a_page_or_data_that_was_served() {
        let titles =
            |mut response_headers: Vec<(&str, &str)>, body: &str, status: u16| -> Vec<String> {
                response_headers.push(MODIFIED);
                // As a browser's script asks: `Sec-Fetch-Dest: empty`, signed in.
                let record = make_record(
                    vec![
                        ("Authorization", "Bearer synthetic-credential"),
                        ("Sec-Fetch-Dest", "empty"),
                    ],
                    response_headers,
                    body,
                    status,
                );
                findings_for_rule(&record, "misconfig")
                    .into_iter()
                    .map(|finding| finding.title)
                    .collect()
            };
        let missing = "Missing Cache-Control with session or authorization indicators";
        let public = "Cache-Control: public with session or authorization indicators";
        let cached = ("Cache-Control", "public, max-age=31536000, immutable");

        // A page or data that was served is judged, as before.
        for content_type in [
            "application/json",
            "application/problem+json",
            "text/html; charset=utf-8",
            "application/xml",
            "text/plain",
            "application/x-protobuf",
        ] {
            let served = r#"{"private":true}"#;
            assert_eq!(
                titles(vec![("Content-Type", content_type)], served, 200),
                [missing],
                "{content_type}"
            );
            assert_eq!(
                titles(vec![("Content-Type", content_type), cached], served, 201),
                [public],
                "{content_type}"
            );
        }
        // A redirect, an error and an answer with nothing in it give a cache
        // nothing of the user's.
        for (status, body) in [
            (101, ""),
            (204, ""),
            (200, ""),
            (302, ""),
            (304, ""),
            (404, r#"{"error":"not found"}"#),
            (500, r#"{"error":"synthetic"}"#),
        ] {
            let json = ("Content-Type", "application/json");
            assert!(titles(vec![json], body, status).is_empty(), "{status}");
            assert!(
                titles(vec![json, cached], body, status).is_empty(),
                "{status} public"
            );
        }
        // A script, a style or another file is the same for everyone, whatever
        // asked for it: a service worker fetches a script as an API is called.
        for content_type in [
            "application/javascript",
            "text/javascript; charset=utf-8",
            "text/css",
            "application/wasm",
            "image/svg+xml",
            "font/woff2",
            "application/octet-stream",
            "application/vnd.example.asset",
        ] {
            let file = "synthetic file content";
            assert!(
                titles(vec![("Content-Type", content_type), cached], file, 200).is_empty(),
                "{content_type} public"
            );
            assert!(
                titles(vec![("Content-Type", content_type)], file, 200).is_empty(),
                "{content_type}"
            );
        }
        // A set of public keys is there for everyone to read, and one with a
        // private part, or with more beside the keys, is not.
        let rsa = r#"{"kty":"RSA","kid":"a","use":"sig","alg":"RS256","n":"0vx7","e":"AQAB"}"#;
        let ec = r#"{"kty":"EC","crv":"P-256","x":"MKBC","y":"4Etl"}"#;
        for (keys, is_public) in [
            (format!(r#"{{"keys":[{rsa}]}}"#), true),
            (format!(r#"{{ "keys" : [ {rsa} , {ec} ] }}"#), true),
            (
                format!(
                    r#"{{"keys":[{rsa},{}]}}"#,
                    ec.replace("\"x\"", "\"d\":\"870M\",\"x\"")
                ),
                false,
            ),
            (r#"{"keys":[{"kty":"oct","k":"AyM1"}]}"#.to_string(), false),
            (r#"{"keys":[{"id":7,"name":"laptop"}]}"#.to_string(), false),
            (r#"{"keys":[]}"#.to_string(), false),
            (format!(r#"{{"user":"ann","keys":[{ec}]}}"#), false),
        ] {
            for (headers, title) in [(vec![], missing), (vec![cached], public)] {
                let mut headers = headers.clone();
                headers.push(("Content-Type", "application/jwk-set+json"));
                let found = titles(headers, &keys, 200);
                assert_eq!(found.is_empty(), is_public, "{keys}: {found:?}");
                assert!(is_public || found == [title], "{keys}: {found:?}");
            }
        }
    }

    // An API has hundreds of endpoints and one cache policy: the finding is the
    // host's, as a missing security header is.
    #[tokio::test]
    async fn a_missing_cache_control_is_listed_once_for_a_host() {
        let at = |path: &str, cached: bool| {
            let mut headers = vec![("Content-Type", "application/json"), MODIFIED];
            if cached {
                headers.push(("Cache-Control", "public, max-age=60"));
            }
            let mut record = make_record(
                vec![("Authorization", "Bearer synthetic-credential")],
                headers,
                r#"{"private":true}"#,
                200,
            );
            record.path = path.to_string();
            findings_for_rule(&record, "misconfig").remove(0)
        };
        let store = ScannerStore::new(10);
        assert!(store.push(at("/v1/orders", false)).await);
        assert!(!store.push(at("/v1/profile", false)).await);
        // A public policy is an endpoint's own mistake, and each one is a lead.
        assert!(store.push(at("/v1/orders", true)).await);
        assert!(store.push(at("/v1/profile", true)).await);
        assert_eq!(store.count().await, 3);
    }

    // HTTPS captured through CONNECT keeps the tunnel's "host:443", and Replay
    // and scans store the bare host. One issue was listed for each, and the
    // Host column shows both the same.
    #[tokio::test]
    async fn a_host_with_its_default_port_is_the_same_host() {
        let on = |scheme: &str, host: &str| {
            let mut record = make_record(vec![], vec![], "", 200);
            record.scheme = scheme.into();
            record.host = host.into();
            make_finding(&record, Severity::Low, "test", "title", "", "")
        };
        let store = ScannerStore::new(10);
        assert!(store.push(on("https", "api.example.com:443")).await);
        assert!(!store.push(on("https", "api.example.com")).await);
        assert!(!store.push(on("https", "API.example.com:443")).await);
        // Another port is another server, and 443 is not HTTP's own port.
        assert!(store.push(on("https", "api.example.com:8443")).await);
        assert!(store.push(on("http", "api.example.com:443")).await);
        assert_eq!(store.count().await, 3);
    }

    // Sniper answers for an upstream that failed with a line of text that
    // names the request's URL and the address it tried. The scanner read that
    // line as the target's: an internal address, a key in the URL, no
    // Cache-Control.
    #[test]
    fn an_answer_sniper_wrote_itself_is_not_judged() {
        let key = concat!("api", "_key=Zx81QmPl04TnVb62KsWd93HrYc75JuEa");
        let message = format!(
            "Upstream request failed: error sending request for url (https://api.example.com/v1/items?{key}): tcp connect error to 10.20.30.40:8443"
        );
        let own = |notes: Vec<String>| {
            let mut record = make_record(
                vec![("Authorization", "Bearer synthetic-credential")],
                vec![
                    ("content-type", "text/plain; charset=utf-8"),
                    ("content-length", "170"),
                ],
                &message,
                502,
            );
            record.notes = notes;
            scan_transaction(&record, &ScannerConfig::default())
                .into_iter()
                .map(|finding| finding.title)
                .collect::<Vec<_>>()
        };
        // The record's note says what the body says: Sniper wrote both.
        assert_eq!(own(vec![message.clone()]), Vec::<String>::new());
        assert_eq!(
            own(vec![format!(
                "Proxy rejected request: {message} Repeats of it are not listed."
            )]),
            Vec::<String>::new()
        );
        // The same line from the target is the target's, and is read.
        let theirs = own(Vec::new());
        assert!(
            theirs
                .iter()
                .any(|title| title.starts_with("Internal IP address")),
            "{theirs:?}"
        );
        assert!(own(vec!["Rule (response): synthetic".to_string()])
            .iter()
            .any(|title| title.starts_with("Internal IP address")));
    }

    // A passive template judges an answer, and this one is not the target's:
    // a key in the URL that the line names would be a key the server leaked.
    #[test]
    fn a_passive_template_does_not_judge_an_answer_sniper_wrote() {
        let message = "Upstream request failed: connection refused";
        let mut record = make_record(
            vec![],
            vec![("content-type", "text/plain; charset=utf-8")],
            message,
            502,
        );
        let scope = ["example.com".to_string()];
        assert!(crate::templates::passive_applies(&record, &scope, &[]));
        record.notes = vec![message.to_string()];
        assert!(!crate::templates::passive_applies(&record, &scope, &[]));
    }

    // What the request itself carries is still read when Sniper answered.
    #[test]
    fn a_request_sniper_answered_itself_is_still_read() {
        let token = jwt_token(
            serde_json::json!({ "alg": "none", "typ": "JWT" }),
            serde_json::json!({ "sub": "1234" }),
        );
        let message = "Upstream request failed: connection refused";
        let mut record = make_record(
            vec![("Authorization", &format!("Bearer {token}"))],
            vec![("content-type", "text/plain; charset=utf-8")],
            message,
            502,
        );
        record.notes = vec![message.to_string()];
        let titles: Vec<_> = scan_transaction(&record, &ScannerConfig::default())
            .into_iter()
            .map(|finding| finding.title)
            .collect();
        assert!(
            titles.iter().any(|title| title.starts_with("JWT")),
            "{titles:?}"
        );
    }

    // A translation file names its fields: `"password":"비밀번호"`. Written as
    // JSON escapes the word is ASCII, and read as a password of 24 characters.
    #[test]
    fn a_label_in_another_script_written_as_escapes_is_not_a_password() {
        let titles = |body: &str, content_type: &str| -> Vec<String> {
            let record = make_record(vec![], vec![("content-type", content_type)], body, 200);
            findings_for_rule(&record, "disclosure")
                .into_iter()
                .map(|finding| finding.title)
                .collect()
        };
        // A word as JSON spells it outside ASCII: a backslash, `u` and four
        // hex digits for each UTF-16 unit.
        let escaped = |word: &str| -> String {
            word.encode_utf16()
                .map(|unit| format!("{}u{unit:04x}", '\\'))
                .collect()
        };
        for word in ["비밀번호", "パスワード", "비밀번호확인", "Passwörter"] {
            for key in ["password", "new_password"] {
                let body = format!(r#"{{"{key}":"{}"}}"#, escaped(word));
                assert!(body.is_ascii(), "{body}");
                assert_eq!(
                    titles(&body, "application/json"),
                    Vec::<String>::new(),
                    "{body}"
                );
                assert_eq!(
                    titles(&body, "application/javascript"),
                    Vec::<String>::new(),
                    "{body}"
                );
            }
        }
        // Escapes that spell ASCII, or none, are a value as before.
        let secret = format!(r#"{{"password":"Tr0ub4dor{}Horse9"}}"#, escaped("&"));
        assert_eq!(
            titles(&secret, "application/json"),
            ["Password detected in response"]
        );
    }

    // `pwd=1&t_ms=…` is a flag in a query string. The value ran on to the end
    // of the query and was read as a password.
    #[test]
    fn a_password_field_of_a_query_ends_at_the_next_field() {
        let titles = |body: &str| -> Vec<String> {
            let record = make_record(
                vec![],
                vec![("content-type", "application/json")],
                body,
                200,
            );
            findings_for_rule(&record, "disclosure")
                .into_iter()
                .map(|finding| finding.title)
                .collect()
        };
        assert_eq!(
            titles(r#"{"next":"https://www.example.com/login?pwd=1&t_ms=1732600000000&mode=2"}"#),
            Vec::<String>::new()
        );
        // A field that holds one is still read, and its evidence is the field.
        let body = concat!(
            r#"{"next":"https://www.example.com/login?password=Tr0ub"#,
            r#"4dor9Horse&mode=2"}"#
        );
        assert_eq!(titles(body), ["Password detected in response"]);
    }

    // In a minified script a quote after `password:` can close a string, and
    // what runs to the next quote is code.
    #[test]
    fn code_between_two_strings_of_a_script_is_not_a_password() {
        let titles = |body: &str| -> Vec<String> {
            let record = make_record(
                vec![],
                vec![("content-type", "application/javascript")],
                body,
                200,
            );
            findings_for_rule(&record, "disclosure")
                .into_iter()
                .map(|finding| finding.title)
                .collect()
        };
        for body in [
            r#"r.push(n("label.password:"),a?t.formatMessage("x"):null)"#,
            r#"x=["user:","password:"],y.concat("z")"#,
            r#"m={password:"};function check(){return q("ok")}"#,
        ] {
            assert_eq!(titles(body), Vec::<String>::new(), "{body}");
        }
        let real = concat!(r#"const cfg={password:"Tr0ub"#, r#"4dor9Horse"}"#);
        assert_eq!(titles(real), ["Password detected in response"]);
    }

    // `postgresql://user:pass@localhost:5432/db` is what a manual prints.
    #[test]
    fn a_connection_string_from_a_manual_is_not_a_secret() {
        let titles = |body: &str| -> Vec<String> {
            let record = make_record(vec![], vec![("content-type", "text/javascript")], body, 200);
            findings_for_rule(&record, "disclosure")
                .into_iter()
                .map(|finding| finding.title)
                .collect()
        };
        for body in [
            r#"const example = "postgresql://user:pass@localhost:5432/db";"#,
            r#"const example = "mysql://root:pwd@localhost:3306/app";"#,
            // A file for Compose or Terraform says where the value is.
            "DATABASE_URL: postgres://notes:${POSTGRES_PASSWORD}@db/notes",
            "DATABASE_URL=mysql://notes:$DB_PASSWORD@db.example.com/notes",
            "url = redis://:${var.redis_auth}@cache.example.com:6379/0",
            "url = amqp://app:$(RABBIT_PW)@queue.example.com:5672/app",
        ] {
            assert_eq!(titles(body), Vec::<String>::new(), "{body}");
        }
        let real = concat!(
            r#"const url = "postgresql://app:"#,
            r#"Vq7mK2xP9wLs@db.example.com:5432/app";"#
        );
        assert_eq!(
            titles(real),
            ["PostgreSQL connection string detected in response"]
        );
    }

    #[test]
    fn cache_control_check_treats_auth_cookies_as_authenticated() {
        let record = make_record(
            vec![("cookie", "session=abc123; theme=dark")],
            vec![("content-type", "application/json"), MODIFIED],
            r#"{"private":true}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings.iter().any(|finding| finding.title
            == "Missing Cache-Control with session or authorization indicators"));
    }

    #[test]
    fn cache_control_check_treats_remember_token_cookie_as_authenticated() {
        let record = make_record(
            vec![("cookie", "remember_me=Ab3dEf6hIj9kLm2nOp5q; theme=dark")],
            vec![("content-type", "application/json"), MODIFIED],
            r#"{"private":true}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings.iter().any(|finding| finding.title
            == "Missing Cache-Control with session or authorization indicators"));
    }

    #[test]
    fn cache_control_check_treats_jwt_cookie_values_as_authenticated() {
        let token = jwt_token(
            serde_json::json!({ "alg": "HS256", "typ": "JWT" }),
            serde_json::json!({ "sub": "1234", "exp": 4_102_444_800_i64 }),
        );
        let record = make_record(
            vec![("cookie", &format!("identity={token}; theme=dark"))],
            vec![("content-type", "application/json"), MODIFIED],
            r#"{"private":true}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title == "Missing Cache-Control with session or authorization indicators"),
            "JWT-valued cookies should establish authenticated cache-control context even with generic names"
        );
    }

    #[test]
    fn cache_control_check_treats_jwt_set_cookie_values_as_authenticated() {
        let token = jwt_token(
            serde_json::json!({ "alg": "HS256", "typ": "JWT" }),
            serde_json::json!({ "sub": "1234", "exp": 4_102_444_800_i64 }),
        );
        let record = make_record(
            vec![],
            vec![
                ("content-type", "application/json"),
                MODIFIED,
                ("set-cookie", &format!("identity={token}; Path=/")),
            ],
            r#"{"private":true}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| finding.title
                == "Missing Cache-Control with session or authorization indicators"),
            "JWT-valued Set-Cookie headers should establish authenticated cache-control context"
        );
    }

    #[test]
    fn cache_control_public_check_treats_auth_cookies_as_authenticated() {
        let record = make_record(
            vec![("cookie", "access_token=abc123")],
            vec![
                ("content-type", "application/json"),
                ("cache-control", "public, max-age=60"),
            ],
            r#"{"private":true}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings.iter().any(|finding| finding.title
            == "Cache-Control: public with session or authorization indicators"));
    }

    #[test]
    fn cache_control_check_ignores_csrf_only_cookies() {
        let record = make_record(
            vec![("cookie", "csrf_token=abc123; theme=dark")],
            vec![("content-type", "application/json")],
            r#"{"private":false}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.title
                == "Missing Cache-Control with session or authorization indicators"),
            "CSRF-only cookies do not establish an authenticated response context"
        );
    }

    #[test]
    fn cache_control_check_ignores_deleted_auth_cookie() {
        let record = make_record(
            vec![],
            vec![
                ("content-type", "application/json"),
                (
                    "set-cookie",
                    "session=deleted; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
                ),
            ],
            r#"{"logged_out":true}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.title
                == "Missing Cache-Control with session or authorization indicators"),
            "deleting an auth cookie should not establish an authenticated response context"
        );
    }

    #[test]
    fn cors_wildcard_without_credentials_on_public_response_is_ignored() {
        let record = make_record(vec![], vec![("access-control-allow-origin", "*")], "", 200);
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);
        assert!(
            !findings.iter().any(|f| f.category == "cors"),
            "public wildcard CORS without credentials should not be noisy"
        );
    }

    #[test]
    fn cors_wildcard_with_credentials_is_not_reported_as_exploitable() {
        let record = make_record(
            vec![],
            vec![
                ("access-control-allow-origin", " * "),
                ("access-control-allow-credentials", " true "),
            ],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|f| f.title == "CORS: wildcard origin with credentials"),
            "browsers block wildcard ACAO with credentials, so it should not create an exploitable CORS finding"
        );
    }

    #[test]
    fn cors_null_origin_with_credentials_is_reported() {
        let record = make_record(
            vec![("origin", "null"), ("cookie", "session=Ab19Cd28Ef37Gh46")],
            vec![
                ("access-control-allow-origin", "null"),
                ("access-control-allow-credentials", "true"),
            ],
            r#"{"name":"Kim"}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings
            .iter()
            .any(|finding| finding.title == "CORS: null origin with credentials"));
    }

    fn credentialed_cors_finding(origin: &str) -> Option<ScannerFinding> {
        let record = make_record(
            vec![("origin", origin), ("cookie", "session=Ab19Cd28Ef37Gh46")],
            vec![
                ("access-control-allow-origin", origin),
                ("access-control-allow-credentials", "true"),
            ],
            r#"{"private":true}"#,
            200,
        );
        scan_transaction(&record, &ScannerConfig::default())
            .into_iter()
            .find(|finding| finding.title == "CORS: another site allowed with credentials")
    }

    // The page of a partner sends the same Origin, and is let in on purpose.
    #[test]
    fn an_origin_that_was_put_in_counts_more_where_the_answer_has_personal_data() {
        let listed = |cookie: &str, more: &[(&str, &str)], body: &str| {
            let origin = "https://evil.example";
            let mut request = vec![("origin", origin), ("cookie", cookie)];
            request.extend(more);
            let response = vec![
                ("content-type", "application/json"),
                ("access-control-allow-origin", origin),
                ("access-control-allow-credentials", "true"),
            ];
            let record = make_record(request, response, body, 200);
            let found = findings_for_rule(&record, "cors").remove(0);
            (found.title, found.severity)
        };
        let session = "session=Ab19Cd28Ef37Gh46";
        let person = r#"{"id":7,"email":"ann@corp.test"}"#;
        let own = ("referer", "https://example.com/me");
        let partner = ("referer", "https://evil.example/");
        let (cross, same) = (
            ("sec-fetch-site", "cross-site"),
            ("sec-fetch-site", "same-origin"),
        );
        let more = (
            "CORS: another site may read personal data",
            Severity::Medium,
        );
        for request in [&[own, same][..], &[own], &[same], &[], &[own, cross]] {
            let (title, severity) = listed(session, request, person);
            assert_eq!((title.as_str(), severity), more, "{request:?}");
        }
        let less = "CORS: another site allowed with credentials";
        for (cookie, request, body, severity) in [
            (session, &[partner, cross][..], person, Severity::Low),
            (session, &[cross], person, Severity::Low),
            (session, &[own, same], r#"{"items":[]}"#, Severity::Low),
            ("theme=dark", &[own, same], person, Severity::Info),
        ] {
            let found = listed(cookie, request, body);
            assert_eq!(found, (less.to_string(), severity), "{request:?} {body}");
        }
    }

    #[test]
    fn cors_credentials_for_the_same_site_are_ignored() {
        for origin in ["https://example.com", "https://app.example.com"] {
            assert!(
                credentialed_cors_finding(origin).is_none(),
                "a site trusting its own hosts is the usual setup: {origin}"
            );
        }
    }

    #[test]
    fn cors_credentials_for_another_site_or_an_http_page_are_reported() {
        for origin in ["https://evil.example", "http://app.example.com"] {
            let finding = credentialed_cors_finding(origin).expect(origin);
            assert_eq!(finding.severity, Severity::Low);
        }
    }

    #[test]
    fn site_of_keeps_two_level_suffixes_and_addresses_whole() {
        assert_eq!(site_of("victim.herokuapp.com"), "victim.herokuapp.com");
        assert_eq!(site_of("shop.example.com.mx"), "example.com.mx");
        assert_eq!(site_of("a.example.co.za"), "example.co.za");
        assert_eq!(site_of("www.example.com"), "example.com");
        assert_eq!(site_of("example.com."), "example.com");
        // Each host there is of somebody else.
        for under in [
            "a.run.app",
            "execute-api.us-east-1.amazonaws.com",
            "s3.amazonaws.com",
            "blob.core.windows.net",
            "up.railway.app",
            "eastus.azurecontainerapps.io",
            "ngrok-free.app",
            "trycloudflare.com",
            "web-security-academy.net",
            "supabase.co",
        ] {
            let host = format!("example.{under}");
            assert_eq!(site_of(&host), host);
        }
        assert_eq!(site_of("www.amazonaws.com.example.com"), "example.com");
        assert_eq!(site_of("a.b.example.co.uk"), "example.co.uk");
        assert_eq!(site_of("example.co.kr"), "example.co.kr");
        assert_eq!(site_of("127.0.0.1"), "127.0.0.1");
        assert_eq!(site_of("[::1]"), "[::1]");
        assert_eq!(site_of("localhost"), "localhost");
    }

    #[test]
    fn cors_allowed_methods_match_exact_method_tokens() {
        let record = make_record(
            vec![],
            vec![("access-control-allow-methods", "GET, OPTIONS, COMPUTE")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|f| f.title == "CORS allows PUT"),
            "method names embedded in other tokens should not count as allowed CORS methods"
        );
    }

    #[test]
    fn cors_allowed_methods_without_origin_risk_are_ignored() {
        let record = make_record(
            vec![],
            vec![("access-control-allow-methods", "GET, PATCH")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|f| f.title == "CORS allows PATCH"),
            "allowed method inventory is too noisy without a risky CORS origin/credentials policy"
        );
    }

    #[test]
    fn test_server_disclosure() {
        let record = make_record(vec![], vec![("server", "Apache/2.4.51")], "", 200);
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);
        assert!(
            findings
                .iter()
                .any(|f| f.category == "server" && f.title.contains("Server version")),
            "Should detect server version disclosure"
        );
    }

    #[test]
    fn server_disclosure_ignores_asp_substrings_inside_words() {
        let record = make_record(vec![], vec![("server", "Raspbian")], "", 200);
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Server version disclosure"),
            "ASP detection should use token boundaries instead of matching inside unrelated words"
        );
    }

    #[test]
    fn server_disclosure_needs_a_dotted_version_of_the_targets_own_stack() {
        let disclosed = |name: &str, value: &str| {
            let record = make_record(vec![], vec![(name, value)], "", 200);
            scan_transaction(&record, &ScannerConfig::default())
                .iter()
                .any(|finding| finding.title.ends_with("version disclosure"))
        };

        assert!(disclosed("x-powered-by", "PHP/8.2.12"));
        assert!(disclosed("server", "nginx/1.25.3"));
        assert!(!disclosed("x-powered-by", "PHP"), "a name is no version");
        assert!(!disclosed("server", "BunnyCDN-KR1-1192"), "a CDN node id");
        assert!(
            !disclosed("server", "awselb/2.0"),
            "the load balancer's, not the target's"
        );
    }

    #[test]
    fn scanner_findings_include_response_header_line_location() {
        let record = make_record(vec![], vec![("server", "Apache/2.4.51")], "", 200);
        let findings = scan_transaction(&record, &ScannerConfig::default());
        let finding = findings
            .iter()
            .find(|finding| finding.title == "Server version disclosure")
            .expect("server finding");

        assert_eq!(
            finding.location,
            Some(FindingLocation {
                side: "response".to_string(),
                section: "header".to_string(),
                line: Some(2),
            })
        );
    }

    #[test]
    fn scanner_request_locations_account_for_synthesized_host_header() {
        let token = jwt_token(
            serde_json::json!({ "alg": "HS256", "typ": "JWT" }),
            serde_json::json!({ "sub": "1234" }),
        );
        let record = make_record(
            vec![("Authorization", &format!("Bearer {token}"))],
            vec![("content-type", "text/html")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());
        let finding = findings
            .iter()
            .find(|finding| finding.title == "JWT without expiration")
            .expect("jwt finding");

        assert_eq!(
            finding.location,
            Some(FindingLocation {
                side: "request".to_string(),
                section: "header".to_string(),
                line: Some(3),
            }),
            "UI inserts Host before captured headers, so scanner locations must use the same line map"
        );
    }

    #[test]
    fn test_sql_error() {
        let record = make_record(
            vec![],
            vec![],
            "You have an error in your SQL syntax; check the manual",
            500,
        );
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);
        assert!(
            findings.iter().any(|f| f.category == "error"),
            "Should detect SQL error message"
        );
    }

    #[test]
    fn scanner_findings_include_response_body_line_location() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "first line\nsecond line\nSQL syntax error near SELECT",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());
        let finding = findings
            .iter()
            .find(|finding| finding.category == "error")
            .expect("error finding");

        assert_eq!(
            finding.location,
            Some(FindingLocation {
                side: "response".to_string(),
                section: "body".to_string(),
                line: Some(6),
            })
        );
    }

    #[test]
    fn error_scanner_ignores_json_validation_syntax_error() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"message":"Syntax error: expected string at line 1"}"#,
            400,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "error"),
            "client-side JSON validation copy should not be treated as backend error disclosure"
        );
    }

    #[test]
    fn error_scanner_ignores_query_parameter_syntax_error() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"message":"Syntax error in query parameter 'filter'"}"#,
            400,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "error"),
            "query-parameter validation copy should not be treated as SQL error disclosure"
        );
    }

    #[test]
    fn error_scanner_ignores_json_unterminated_string_error() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"message":"Unterminated string in JSON at position 12"}"#,
            400,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "error"),
            "JSON parser string errors should not be treated as SQL injection indicators"
        );
    }

    #[test]
    fn error_scanner_reports_sql_unterminated_string_error() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "SQL error: unterminated string literal at or near \"admin\"",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| finding.category == "error"),
            "SQL string literal errors should still be reported"
        );
    }

    #[test]
    fn error_scanner_ignores_plain_internal_server_error() {
        let record = make_record(vec![], vec![], "Internal Server Error", 500);
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "error"),
            "bare 500 title does not reveal backend implementation details"
        );
    }

    #[test]
    fn error_scanner_ignores_generic_json_internal_server_error() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"error":"Internal Server Error"}"#,
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "error"),
            "generic JSON 500 messages without stack/file detail should not be reported"
        );
    }

    #[test]
    fn error_scanner_reports_internal_server_error_with_file_detail() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "Internal Server Error in /srv/app/index.js:10:3",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| finding.category == "error"),
            "internal server errors with implementation detail should still be reported"
        );
    }

    #[test]
    fn error_scanner_still_reports_sql_syntax_error() {
        let record = make_record(vec![], vec![], "syntax error near SELECT in SQL query", 500);
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| finding.category == "error"),
            "database-oriented syntax errors should still be reported"
        );
    }

    #[test]
    fn error_scanner_ignores_database_product_name_without_error_context() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "This service supports MySQL and PostgreSQL backends.",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "error"),
            "database product names without error context should not create error Findings"
        );
    }

    #[test]
    fn error_scanner_reports_database_product_name_with_error_context() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "MySQL driver error: unknown table users",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| finding.category == "error"),
            "database product names with driver/error context should still be reported"
        );
    }

    #[test]
    fn error_scanner_ignores_database_product_substrings() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "Application error while rediscovering cached settings.",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "error"),
            "database product names should require token boundaries"
        );
    }

    #[test]
    fn error_scanner_reports_database_product_with_token_boundary() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "Redis connection error: failed to connect to cache backend",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| finding.category == "error"),
            "database product names with token boundaries and error context should still be reported"
        );
    }

    #[test]
    fn error_scanner_ignores_suppressed_stack_trace_copy() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "Internal error. Stack trace disabled in production.",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "error"),
            "suppressed stack trace copy should not be reported as stack trace disclosure"
        );
    }

    #[test]
    fn error_scanner_reports_actual_stack_trace_copy() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "Stack trace:\n    at app.render (/srv/app/index.js:10:3)",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| finding.category == "error"),
            "actual stack trace text should still be reported"
        );
    }

    #[test]
    fn error_scanner_ignores_framework_names_without_error_context() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "This integration supports Laravel and Spring Boot services.",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "error"),
            "framework names alone should not be treated as backend error disclosure"
        );
    }

    #[test]
    fn error_scanner_reports_laravel_stack_context() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            r#"Whoops! Illuminate\Routing\Exception in /srv/app/vendor/laravel/framework/src/Routing/Router.php on line 42"#,
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| finding.category == "error"),
            "Laravel stack/debug context should still be reported"
        );
    }

    #[test]
    fn error_scanner_ignores_debug_mode_disabled_copy() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "Debug mode disabled for production.",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "error"),
            "disabled debug-mode copy should not create an error Finding"
        );
    }

    #[test]
    fn error_scanner_ignores_debug_mode_configuration_copy() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "Debug mode configuration is documented for production deployments.",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "error"),
            "debug mode copy should not be reported just because another word contains 'on'"
        );
    }

    #[test]
    fn error_scanner_reports_debug_mode_enabled_context() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "Debug mode: enabled\nException detail: template rendering failed",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| finding.category == "error"),
            "enabled debug mode with exception context should still be reported"
        );
    }

    #[test]
    fn error_scanner_ignores_node_modules_documentation_path() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "Install dependencies into node_modules/ before build.",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "error"),
            "documentation paths should not be treated as Node.js path disclosure"
        );
    }

    #[test]
    fn error_scanner_reports_node_modules_stack_path() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/plain")],
            "Error\n    at render (/srv/app/node_modules/pkg/index.js:10:3)",
            500,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|finding| finding.category == "error"),
            "node_modules paths in stack frames should still be reported"
        );
    }

    #[test]
    fn sql_error_evidence_window_does_not_split_utf8_padding() {
        let body = format!("a{}sql syntax near select", "語".repeat(7));
        let record = make_record(vec![], vec![], &body, 500);
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);

        assert!(
            findings.iter().any(|f| f.category == "error"),
            "Should detect SQL error without panicking on UTF-8 evidence window"
        );
    }

    #[test]
    fn test_csp_unsafe_inline() {
        let record = make_record(
            vec![],
            vec![
                ("content-type", "text/html"),
                (
                    "content-security-policy",
                    "default-src 'self' 'unsafe-inline'",
                ),
            ],
            "<html></html>",
            200,
        );
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);
        assert!(
            findings
                .iter()
                .any(|f| f.category == "misconfig" && f.title.contains("unsafe-inline")),
            "Should detect CSP unsafe-inline"
        );
    }

    #[test]
    fn csp_unsafe_inline_with_nonce_is_ignored() {
        let record = make_record(
            vec![],
            vec![
                ("content-type", "text/html"),
                (
                    "content-security-policy",
                    "default-src 'self'; script-src 'nonce-abc123' 'unsafe-inline'",
                ),
            ],
            "<html></html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|f| f.category == "misconfig" && f.title.contains("unsafe-inline")),
            "unsafe-inline alongside script nonce/hash should not create a high-confidence finding"
        );
    }

    #[test]
    fn csp_unsafe_inline_with_hash_is_ignored() {
        let record = make_record(
            vec![],
            vec![
                ("content-type", "text/html"),
                (
                    "content-security-policy",
                    "script-src 'sha256-abc123' 'unsafe-inline'",
                ),
            ],
            "<html></html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|f| f.category == "misconfig" && f.title.contains("unsafe-inline")),
            "unsafe-inline alongside script hash should not create a high-confidence finding"
        );
    }

    #[test]
    fn csp_unsafe_inline_in_attr_is_not_suppressed_by_elem_nonce() {
        let record = make_record(
            vec![],
            vec![
                ("content-type", "text/html"),
                (
                    "content-security-policy",
                    "script-src-attr 'unsafe-inline'; script-src-elem 'nonce-abc123'",
                ),
            ],
            "<html></html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|f| f.category == "misconfig" && f.title.contains("unsafe-inline")),
            "nonce/hash suppression must be scoped to the directive containing unsafe-inline"
        );
    }

    #[test]
    fn csp_unsafe_inline_in_script_src_is_not_suppressed_by_elem_nonce() {
        let record = make_record(
            vec![],
            vec![
                ("content-type", "text/html"),
                (
                    "content-security-policy",
                    "script-src 'unsafe-inline'; script-src-elem 'nonce-abc123'",
                ),
            ],
            "<html></html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|f| f.category == "misconfig" && f.title.contains("unsafe-inline")),
            "a nonce in script-src-elem should not suppress unsafe-inline in script-src"
        );
    }

    #[test]
    fn csp_default_src_unsafe_inline_still_applies_to_attrs_when_elem_has_nonce() {
        let record = make_record(
            vec![],
            vec![
                ("content-type", "text/html"),
                (
                    "content-security-policy",
                    "default-src 'self' 'unsafe-inline'; script-src-elem 'nonce-abc123'",
                ),
            ],
            "<html></html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|f| f.category == "misconfig" && f.title.contains("unsafe-inline")),
            "script-src-attr should fall back through script-src to default-src independently of script-src-elem"
        );
    }

    #[test]
    fn csp_unsafe_inline_check_ignores_style_only_directive() {
        let record = make_record(
            vec![],
            vec![
                ("content-type", "text/html"),
                (
                    "content-security-policy",
                    "default-src 'self'; script-src 'self'; style-src 'unsafe-inline' 'unsafe-eval'",
                ),
            ],
            "<html></html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|f| {
                f.category == "misconfig"
                    && (f.title.contains("unsafe-inline") || f.title.contains("unsafe-eval"))
            }),
            "style-only unsafe tokens should not be reported as script CSP risks"
        );
    }

    #[test]
    fn csp_unsafe_inline_uses_default_src_only_without_script_directive() {
        let record = make_record(
            vec![],
            vec![
                ("content-type", "text/html"),
                (
                    "content-security-policy",
                    "default-src 'self' 'unsafe-inline'; style-src 'self'",
                ),
            ],
            "<html></html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|f| f.category == "misconfig" && f.title.contains("unsafe-inline")),
            "default-src should be checked when no script directive is present"
        );
    }

    #[test]
    fn test_directory_listing() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            "<html><body><h1>Index of /uploads</h1><a href=\"../\">Parent Directory</a><br>Last modified</body></html>",
            200,
        );
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);
        assert!(
            findings
                .iter()
                .any(|f| f.category == "info" && f.title.contains("Directory listing")),
            "Should detect directory listing"
        );
    }

    // nginx writes no "Parent Directory", and Python and IIS have headings of
    // their own: only Apache's listing was found.
    #[test]
    fn a_directory_listing_is_told_by_what_its_server_writes() {
        let is_listing = |body: &str| {
            let record = make_record(vec![], vec![("content-type", "text/html")], body, 200);
            findings_for_rule(&record, "info")
                .iter()
                .any(|found| found.title == "Directory listing enabled")
        };
        for (server, body) in [
            (
                "nginx",
                "<html>\r\n<head><title>Index of /files/</title></head>\r\n<body>\r\n<h1>Index of /files/</h1><hr><pre><a href=\"../\">../</a>\r\n<a href=\"a.txt\">a.txt</a>      01-Jan-2026 00:00      12\r\n</pre><hr></body>\r\n</html>",
            ),
            (
                "Apache",
                "<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 3.2 Final//EN\">\n<html>\n <head>\n  <title>Index of /files</title>\n </head>\n <body>\n<h1>Index of /files</h1>\n  <table>\n   <tr><th><a href=\"?C=N;O=D\">Name</a></th><th><a href=\"?C=M;O=A\">Last modified</a></th></tr>\n",
            ),
            (
                "Apache without FancyIndexing",
                "<html>\n <head>\n  <title>Index of /files</title>\n </head>\n <body>\n<h1>Index of /files</h1>\n<ul><li><a href=\"/\"> Parent Directory</a></li>\n<li><a href=\"a.txt\"> a.txt</a></li>\n</ul>",
            ),
            (
                "lighttpd",
                "<title>Index of /files/</title>\n</head>\n<body>\n<h2>Index of /files/</h2>\n<div class=\"list\">\n<table><thead><tr><th class=\"n\">Name</th><th class=\"m\">Last Modified</th>",
            ),
            (
                "Tomcat",
                "<html><head><title>Directory Listing For [/files/]</title></head><body><h1>Directory Listing For [/files/]</h1><td><strong>Last Modified</strong></td>",
            ),
            (
                "Python",
                "<!DOCTYPE HTML>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>Directory listing for /files/</title>\n</head>\n<body>\n<h1>Directory listing for /files/</h1>\n<hr>\n<ul>\n<li><a href=\"a.txt\">a.txt</a></li>\n</ul>\n<hr>\n</body>\n</html>\n",
            ),
            (
                "IIS",
                "<html><head><title>shop.example.com - /files/</title></head><body><H1>shop.example.com - /files/</H1><hr>\r\n\r\n<pre><A HREF=\"/\">[To Parent Directory]</A><br><br> 1/1/2026 10:00 AM &lt;dir&gt; <A HREF=\"/files/old/\">old</A><br></pre><hr></body></html>",
            ),
            (
                "IIS at the root",
                "<html><head><title>shop.example.com - /</title></head><body><H1>shop.example.com - /</H1><hr>\r\n\r\n<pre> 1/1/2026 10:00 AM 12 <A HREF=\"/a.txt\">a.txt</A><br></pre><hr></body></html>",
            ),
        ] {
            assert!(is_listing(body), "{server}");
        }
        for body in [
            "[\r\n{ \"name\":\"2026\", \"type\":\"directory\", \"mtime\":\"Sun, 01 Mar 2026 15:01:00 GMT\" }\r\n]",
            "<?xml version=\"1.0\"?>\r\n<list>\r\n<file mtime=\"2026-03-01T15:01:00Z\" size=\"12\">a.txt</file>\r\n</list>",
            r#"[{"name":"a.txt","size":12,"url":"./a.txt","mod_time":"2026-03-01T15:01:00Z","mode":420,"is_dir":false}]"#,
        ] {
            assert!(is_listing(body), "{body}");
        }
        for (page, body) in [
            (
                "an article on listings",
                "<title>Turn off directory listings</title><h1>Turn off directory listings</h1><p>A page that says \"Index of /files\" with a link to the Parent Directory shows your files.</p><footer>Last modified: 2026-01-01</footer>",
            ),
            (
                "an article that quotes one",
                "<h1>nginx autoindex</h1><pre>&lt;h1&gt;Index of /files/&lt;/h1&gt;&lt;hr&gt;&lt;pre&gt;&lt;a href=\"../\"&gt;../&lt;/a&gt;</pre><p>Last modified 1 January</p><a href=\"../\">Up</a>",
            ),
            (
                "the index of a book",
                "<title>Index of terms</title><h1>Index of terms</h1><hr><ul><li><a href=\"a.html\">A</a></li></ul><a href=\"../\">Parent directory</a>",
            ),
            (
                "a manual of a command",
                "<h1>ls</h1><hr><p>Prints a directory listing for /var/www, for one.</p><ul><li><a href=\"-l\">-l</a> shows when a file was last modified</li></ul>",
            ),
            (
                "a heading with a dash",
                "<h1>Prices - /month</h1><hr><p>Last modified today</p><pre>12</pre>",
            ),
        ] {
            assert!(!is_listing(body), "{page}");
        }
    }

    #[test]
    fn directory_listing_evidence_prefix_does_not_split_utf8() {
        let body = format!(
            "a{}<html><body><h1>Index of /uploads</h1>Parent Directory Last modified</body></html>",
            "語".repeat(40)
        );
        let record = make_record(vec![], vec![("content-type", "text/html")], &body, 200);
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);

        assert!(
            findings
                .iter()
                .any(|f| f.category == "info" && f.title.contains("Directory listing")),
            "Should detect directory listing without panicking on UTF-8 prefix"
        );
    }

    #[test]
    fn test_graphql_introspection() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"data":{"__schema":{"queryType":{"name":"Query"}}}}"#,
            200,
        );
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);
        assert!(
            findings
                .iter()
                .any(|f| f.category == "info" && f.title.contains("GraphQL introspection")),
            "Should detect GraphQL introspection"
        );
    }

    // `{__schema{types{name}}}`, which people write by hand, asks for no root.
    #[test]
    fn graphql_introspection_is_told_by_the_types_too() {
        for (body, found) in [
            (r#"{"data":{"__schema":{"types":[{"name":"User"}]}}}"#, 1),
            (
                r#"{"data":{"__schema":{"mutationType":{"name":"M"},"types":[{"name":"M"}]}}}"#,
                1,
            ),
            // Several questions in one request are answered by a list.
            (
                r#"[{"data":{"me":7}},{"data":{"__schema":{"types":[{"name":"A"}]}}}]"#,
                1,
            ),
            (r#"[{"data":{"me":7}},{"data":{"__schema":null}}]"#, 0),
            (r#"{"data":{"__schema":{"types":[]}}}"#, 0),
            (r#"{"data":{"__schema":null}}"#, 0),
            (r#"{"data":{"types":[{"name":"User"}]}}"#, 0),
        ] {
            let kind = vec![("content-type", "application/json")];
            let findings = findings_for_rule(&make_record(vec![], kind, body, 200), "info");
            let listed = findings
                .iter()
                .filter(|it| it.title == "GraphQL introspection enabled")
                .count();
            assert_eq!(listed, found, "{body}");
        }
    }

    #[test]
    fn graphql_introspection_ignores_error_response_that_mentions_schema_querytype() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"errors":[{"message":"Cannot query field \"__schema\" on type \"queryType\""}]}"#,
            400,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "GraphQL introspection enabled"),
            "GraphQL error text mentioning __schema/queryType is not an introspection response"
        );
    }

    #[test]
    fn test_session_token_in_url() {
        let record = TransactionRecord::http(
            Utc::now(),
            "GET".into(),
            "https".into(),
            "example.com".into(),
            "/app?JSESSIONID=abc123def456".into(),
            Some(200),
            10,
            MessageRecord {
                headers: vec![],
                body_preview: String::new(),
                body_encoding: BodyEncoding::Utf8,
                body_size: 0,
                decoded_body_size: None,
                preview_truncated: false,
                content_type: None,
                content_decoded: false,
            },
            Some(MessageRecord {
                headers: vec![],
                body_preview: String::new(),
                body_encoding: BodyEncoding::Utf8,
                body_size: 0,
                decoded_body_size: None,
                preview_truncated: false,
                content_type: Some("text/html".into()),
                content_decoded: false,
            }),
            Vec::new(),
            None,
            None,
        );
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);
        assert!(
            findings
                .iter()
                .any(|f| f.category == "auth" && f.title.contains("Session/token")),
            "Should detect session token in URL"
        );
    }

    #[test]
    fn session_token_url_check_ignores_short_low_signal_values() {
        let mut record = make_record(
            vec![("cookie", "token=1; sid=abc")],
            vec![("content-type", "text/html")],
            "",
            200,
        );
        record.path = "/app?token=1&sid=abc".to_string();
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.starts_with("Session/token parameter in URL")),
            "short low-signal token parameters should not create auth Findings"
        );
    }

    #[test]
    fn test_basic_auth_over_http() {
        let record = TransactionRecord::http(
            Utc::now(),
            "GET".into(),
            "http".into(),
            "example.com".into(),
            "/admin".into(),
            Some(200),
            10,
            MessageRecord {
                headers: vec![HeaderRecord {
                    name: "Authorization".into(),
                    value: "Basic dXNlcjpwYXNz".into(),
                }],
                body_preview: String::new(),
                body_encoding: BodyEncoding::Utf8,
                body_size: 0,
                decoded_body_size: None,
                preview_truncated: false,
                content_type: None,
                content_decoded: false,
            },
            Some(MessageRecord {
                headers: vec![],
                body_preview: String::new(),
                body_encoding: BodyEncoding::Utf8,
                body_size: 0,
                decoded_body_size: None,
                preview_truncated: false,
                content_type: Some("text/html".into()),
                content_decoded: false,
            }),
            Vec::new(),
            None,
            None,
        );
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);
        assert!(
            findings.iter().any(|f| f.category == "auth" && f.title.contains("Basic authentication over HTTP")),
            "Should detect Basic auth over HTTP"
        );
    }

    #[test]
    fn test_stripe_key_detection() {
        // Build test key at runtime to avoid GitHub push protection false positive
        let fake_key = format!("sk_{}_{}a", "live", "TESTKEY000000000000000000");
        let body = format!(r#"<script>var key = "{fake_key}";</script>"#);
        let record = make_record(vec![], vec![("content-type", "text/html")], &body, 200);
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);
        assert!(
            findings
                .iter()
                .any(|f| f.title.contains("Stripe Secret Key")),
            "Should detect Stripe secret key"
        );
    }

    #[test]
    fn sensitive_scanner_detects_json_api_key() {
        let fake_key = "Ab3dEf6hIj9kLm2nOp5qRs8t";
        let body = format!(r#"{{"api_key":"{fake_key}"}}"#);
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            &body,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings
            .iter()
            .any(|f| f.title.contains("API Key/Secret pattern")));
    }

    #[test]
    fn sensitive_scanner_reports_api_keys_in_browser_code_only_when_named_secret() {
        let key = "Ab3dEf6hIj9kLm2nOp5qRs8t";
        let reported = |content_type: &str, body: String| {
            let record = make_record(vec![], vec![("content-type", content_type)], &body, 200);
            scan_transaction(&record, &ScannerConfig::default())
                .iter()
                .any(|finding| finding.title.contains("API Key/Secret pattern"))
        };

        assert!(!reported(
            "application/javascript",
            format!(r#"analytics.init({{apiKey:"{key}"}})"#)
        ));
        assert!(!reported(
            "text/html; charset=utf-8",
            format!(r#"<script>var api_key = "{key}";</script>"#)
        ));
        assert!(reported(
            "application/javascript",
            format!(r#"var api_secret = "{key}";"#)
        ));
        assert!(reported(
            "application/json",
            format!(r#"{{"apiKey":"{key}"}}"#)
        ));
    }

    #[test]
    fn sensitive_scanner_ignores_stripe_publishable_key() {
        let publishable_key = format!("pk_{}_{}a", "live", "TESTKEY000000000000000000");
        let body = format!(r#"<script>const stripeKey = "{publishable_key}";</script>"#);
        let record = make_record(vec![], vec![("content-type", "text/html")], &body, 200);
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("Stripe Publishable Key")),
            "Stripe publishable keys are client identifiers and should not create secret findings"
        );
    }

    // An answer that grants a token is how token sign-in works, and the token
    // is the client's own: a finding for each sign-in, on every such site.
    #[test]
    fn a_token_an_answer_grants_to_its_client_is_not_a_disclosure() {
        let reported = |body: &str| {
            let record = make_record(
                vec![],
                vec![("content-type", "application/json")],
                body,
                200,
            );
            scan_transaction(&record, &ScannerConfig::default())
                .iter()
                .any(|finding| finding.title.contains("Secret/Token pattern"))
        };
        for granted in [
            r#"{"access_token":"2YotnFZFEjr1zCsicMWpAA8fj3","token_type":"Bearer","expires_in":3600}"#,
            r#"{"data":{"accessToken":"2YotnFZFEjr1zCsicMWpAA8fj3","refreshToken":"tGzv3JOkF0XG5Qx2TlKWIA9d"}}"#,
            r#"{"AuthenticationResult":{"AccessToken":"2YotnFZFEjr1zCsicMWpAA8fj3","ExpiresIn":3600}}"#,
        ] {
            assert!(!reported(granted), "{granted}");
        }
        // The person's own settings, and the answer's, are no configuration
        // that has the token.
        for granted in [
            r#"{"id":7,"settings":{"theme":"dark","language":"en-US"},"accessToken":"2YotnFZFEjr1zCsicMWpAA8fj3"}"#,
            r#"{"environment":"production","user":{"id":7,"name":"kim"},"accessToken":"2YotnFZFEjr1zCsicMWpAA8fj3"}"#,
        ] {
            assert!(!reported(granted), "{granted}");
        }
        // A token with nothing of a grant beside it, and a secret that no
        // client is given.
        for leaked in [
            r#"{"config":{"access_token":"2YotnFZFEjr1zCsicMWpAA8fj3"}}"#,
            r#"{"client_secret":"2YotnFZFEjr1zCsicMWpAA8fj3","token_type":"Bearer"}"#,
        ] {
            assert!(reported(leaked), "{leaked}");
        }
    }

    // The page for a path the server does not have is one page, whichever
    // path was asked. A framework that puts a stack trace in it gave a finding
    // for each path that a scan asked for.
    #[test]
    fn a_stack_trace_in_a_not_found_page_is_one_finding_for_the_host() {
        let key = |body: &str, status: u16, path: &str| {
            let mut record = make_record(
                vec![],
                vec![("content-type", "application/json")],
                body,
                status,
            );
            record.path = path.into();
            finding_dedup_key(&findings_for_rule(&record, "error").remove(0))
        };
        let trace = r#"{"status":404,"trace":"NoHandlerFound\n\tat java.base/java.lang.Thread.run(Thread.java:840)"}"#;
        assert_eq!(
            key(trace, 404, "/swagger.json"),
            key(trace, 404, "/openapi.yaml")
        );
        // An endpoint that fails is a lead of its own, and so is a database
        // error wherever it shows.
        assert_ne!(key(trace, 500, "/search"), key(trace, 500, "/login"));
        let sql = "You have an error in your SQL syntax near 'x' at line 1";
        assert_ne!(key(sql, 404, "/item"), key(sql, 404, "/search"));
    }

    #[test]
    fn sensitive_scanner_detects_quoted_secret_token_assignment() {
        let fake_token = "z9Yx7-Wv5Ut3Sr1Qp0Nm8Lk6";
        let body = format!(r#"const auth_token = "{fake_token}";"#);
        let record = make_record(vec![], vec![("content-type", "text/html")], &body, 200);
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings
            .iter()
            .any(|f| f.title.contains("Secret/Token pattern")));
    }

    #[test]
    fn sensitive_scanner_detects_json_aws_secret_access_key() {
        let fake_secret = "c".repeat(40);
        let body = format!(r#"{{"aws_secret_access_key":"{fake_secret}"}}"#);
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            &body,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings
            .iter()
            .any(|f| f.title.contains("AWS Secret Access Key")));

        // As the SDK for JavaScript takes it, with no key ID in sight.
        for (kind, body) in [
            (
                "application/json",
                format!(r#"{{"secretAccessKey":"{fake_secret}"}}"#),
            ),
            (
                "application/javascript",
                format!("AWS.config.update({{accessKeyId:e.id,secretAccessKey:'{fake_secret}'}})"),
            ),
            // What a webhook got, in a text of the answer.
            (
                "application/json",
                format!(r#"{{"body":"{{\"SecretAccessKey\" : \"{fake_secret}\"}}"}}"#),
            ),
            // And in a text within that one, as a log keeps a webhook.
            (
                "application/json",
                format!(
                    r#"{{"log":"{{\"body\":\"{{\\\"SecretAccessKey\\\":\\\"{fake_secret}\\\"}}\"}}"}}"#
                ),
            ),
        ] {
            let titles = titles_for("/aws", kind, &body);
            assert_eq!(
                titles,
                ["AWS Secret Access Key detected in response"],
                "{body}"
            );
        }
        for body in [
            "AWS.config.update({secretAccessKey:process.env.AWS_SECRET})",
            r#"{"secretAccessKey":"********"}"#,
        ] {
            assert!(
                titles_for("/aws", "application/javascript", body).is_empty(),
                "{body}"
            );
        }
    }

    #[test]
    fn a_value_that_ends_with_the_name_of_its_key_is_no_secret() {
        for (value, expected) in [
            ("web_client_secret", 0),
            ("LOGIN-CLIENT-SECRET", 0),
            ("web_Xk29pLm7QwRt58vB", 1),
        ] {
            let body = format!("var options = {{ client_secret: \"{value}\" }};");
            let found = titles_for("/a.js", "application/javascript", &body);
            assert_eq!(found.len(), expected, "{value}: {found:?}");
        }
    }

    #[test]
    fn sensitive_scanner_detects_huggingface_token_with_digits() {
        let body = format!("token=hf_{}", "a1".repeat(17));
        let record = make_record(vec![], vec![("content-type", "text/html")], &body, 200);
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings
            .iter()
            .any(|f| f.title.contains("HuggingFace Token")));
    }

    #[test]
    fn sensitive_scanner_requires_huggingface_token_boundaries() {
        let token = format!("hf_{}", "a1".repeat(17));
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            &format!("prefix{token} {token}suffix"),
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(!findings
            .iter()
            .any(|f| f.title.contains("HuggingFace Token")));
    }

    #[test]
    fn sensitive_scanner_rejects_invalid_luhn_card_number() {
        let invalid_card = format!("{}{}", "411111111111111", "2");
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            &invalid_card,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(!findings
            .iter()
            .any(|f| f.title.contains("Possible Visa card number")));
    }

    #[test]
    fn sensitive_scanner_detects_luhn_valid_visa_card_number() {
        let valid_card = "4929123456789015";
        let body = format!(r#"{{"card_number":"{valid_card}"}}"#);
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            &body,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings
            .iter()
            .any(|f| f.title.contains("Possible Visa card number")));
    }

    #[test]
    fn sensitive_scanner_ignores_luhn_number_without_payment_context() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"build":"4929123456789015"}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("Possible Visa card number")),
            "Luhn-valid numbers need payment/card context before creating Findings"
        );
    }

    #[test]
    fn a_card_number_needs_a_word_about_cards_near_it() {
        let titles = |body: &str| -> Vec<String> {
            let kind = if body.starts_with('{') {
                "application/json"
            } else {
                "text/html"
            };
            let record = make_record(vec![], vec![("content-type", kind)], body, 200);
            let found = findings_for_rule(&record, "disclosure").into_iter();
            found.map(|finding| finding.title).collect()
        };
        // The number of a parcel, a post, a company or an order.
        let long = format!(
            r#"<div class="card {}" data-post-id="4539148803436467">"#,
            "shadow ".repeat(30)
        );
        for body in [
            "<p>Parcel <span>4539148803436467</span></p>",
            r#"<div class="card" data-post-id="4539148803436467">"#,
            "<div class=card data-post-id=4539148803436467>",
            long.as_str(),
            r#"<mat-card data-post-id="4539148803436467"></mat-card>"#,
            r#"{"className":"card","children":"4539148803436467"}"#,
            r#"{"html":"<li class=\"card\" data-id=\"4539148803436467\">"}"#,
            r#"{"company":"Acme","reg_no":"4539148803436467"}"#,
            r#"{"expanded":true,"orders":[{"id":"4539148803436467"}]}"#,
            r#"{"discarded":false,"id":"4539148803436467"}"#,
            r#"{"panel":"left","cardinality":3,"id":"4539148803436467"}"#,
            r#"{"paymentId":"4539148803436467"}"#,
            "<p>Order 4539148803436467</p><h2>Billing address</h2>",
            "<h2>카드뉴스</h2><p>4539148803436467</p>",
        ] {
            assert_eq!(titles(body), Vec::<String>::new(), "{body}");
        }
        for body in [
            r#"{"card_number":"4539148803436467"}"#,
            r#"{"cardNumber":"4539148803436467"}"#,
            r#"{"creditcard":"4539148803436467"}"#,
            r#"{"card":{"holder":"A. Person","number":"4539148803436467"}}"#,
            r#"{"maskedPan":null,"pan":"4539148803436467"}"#,
            r#"{"accountPAN":"4539148803436467"}"#,
            r#"<input name="cc-number" value="4539148803436467">"#,
            "<p>Credit card: 4539 1488 0343 6467</p>",
            "<dt>카드 번호</dt><dd>4539-1488-0343-6467</dd>",
            "<td>Visa</td><td>4539148803436467</td>",
            r#"<div class="card"><b>Card number</b> <span>4539148803436467</span></div>"#,
        ] {
            assert_eq!(
                titles(body),
                ["Possible Visa card number detected in response"],
                "{body}"
            );
        }
    }

    #[test]
    fn what_a_page_shows_as_an_example_or_hands_to_the_browser_is_no_secret() {
        let titles = |body: &str| -> Vec<String> {
            let record = make_record(vec![], vec![("content-type", "text/html")], body, 200);
            let found = findings_for_rule(&record, "disclosure").into_iter();
            found.map(|finding| finding.title).collect()
        };
        let stripe = "3MtwBwLkdIwHu7ix28a3tqPa_secret_YrKJUKribcBjcG8HVhfZluoGH";
        for body in [
            "<p>mysql://root:<password>@localhost/db</p>",
            "<p>mysql://root:&lt;password&gt;@localhost/db</p>",
            "<p>postgres://app:&lt;your-pass&gt;@localhost/db</p>",
            "<p>Visa card 4000 0025 0000 3155, or 4000 0566 5566 5556 for debit</p>",
            "<p>Brazil: Visa card 4000000760000002</p>",
            &format!(r#"{{"client_secret":"pi_{stripe}"}}"#),
            &format!(r#"{{"client_secret":"seti_{stripe}"}}"#),
            // What Guess parameters sent, in a page that repeats its query.
            "<a href='?client_secret=7-k7596b93b46a441e'>2</a>",
            "<a href='?api_secret=7-k8f862fc6a454797&amp;q=1'>2</a>",
        ] {
            assert_eq!(titles(body), Vec::<String>::new(), "{body}");
        }
        for (body, title) in [
            (
                "<p>mysql://root:Tr0ub4dor%263@localhost/db</p>",
                "MySQL connection string detected in response",
            ),
            (
                &format!(r#"{{"client_secret":"{stripe}"}}"#),
                "Secret/Token pattern detected in response",
            ),
        ] {
            assert_eq!(titles(body), [title], "{body}");
        }
    }

    #[test]
    fn sensitive_scanner_ignores_known_test_card_numbers() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            "Use 4242 4242 4242 4242 or 5555 5555 5555 4444 in test mode.",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| {
                finding.title.contains("Possible Visa card number")
                    || finding.title.contains("Possible Mastercard number")
            }),
            "well-known payment test cards should not be reported as leaked card data"
        );
    }

    #[test]
    fn sensitive_scanner_ignores_env_template_file_references() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            r#"<a href="/.env.example">environment template</a>"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.contains("Sensitive file path")),
            ".env.example template references should not be reported as exposed secret files"
        );
    }

    #[test]
    fn sensitive_scanner_still_reports_env_file_reference() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            r#"<a href="/.env">environment file</a>"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings
                .iter()
                .any(|finding| finding.title.contains("Sensitive file path")),
            "direct .env references should still be reported"
        );
    }

    /// A rule of a firewall, a sentence and the example of a configuration name
    /// these files too, and none of them is on this server.
    #[test]
    fn a_path_is_listed_where_it_leads_to_a_file_of_the_server() {
        let titles = |kind: &str, body: &str| {
            let mut titles = scan_titles("/a", kind, body, 200);
            titles.retain(|title| title.starts_with("Sensitive file path"));
            titles.len()
        };
        for (kind, body) in [
            (
                "application/json",
                r#"{"rules":[{"id":7,"samples":["/etc/passwd","/.git/config","/.env"]}]}"#,
            ),
            ("application/json", r#"{"blocked":["/.git","/.svn"]}"#),
            (
                "application/json",
                r#"{"id":7,"body":"Somebody asks for https://example.com/shop/.env each hour."}"#,
            ),
            (
                "text/html",
                "<p>Keep /.env and /.git/ out of the web root.</p>",
            ),
            (
                "text/html",
                "<pre><code>auth_basic_user_file /etc/nginx/.htpasswd;</code></pre>",
            ),
            ("text/plain", "User-agent: *\nDisallow: /.git/\n"),
        ] {
            assert_eq!(titles(kind, body), 0, "{body}");
        }
        for (kind, body) in [
            ("text/html", r#"<a href="/.git/config">config</a>"#),
            ("text/html", "<li><a href='/.env'>.env</a>"),
            ("text/plain", "open /srv/shop/.env: permission denied"),
            ("application/json", r#"{"config":"/var/www/shop/.env"}"#),
            ("application/json", r#"{"loaded":"C:\\shop/.env"}"#),
            (
                "application/json",
                r#"{"repository":"https://example.com/shop/.git"}"#,
            ),
        ] {
            assert_eq!(titles(kind, body), 1, "{body}");
        }
    }

    /// A stream of an assistant, a guide and a policy have passwords that were
    /// made up, and a setting can name the place of its value.
    #[test]
    fn a_password_that_a_text_shows_is_not_one_that_the_answer_gives() {
        let listed = |path: &str, kind: &str, body: &str| -> Vec<Severity> {
            let mut record = make_record(vec![], vec![("content-type", kind)], body, 200);
            record.path = path.into();
            scan_transaction(&record, &ScannerConfig::default())
                .into_iter()
                .filter(|it| it.title.contains("Password") || it.title.contains("assword in"))
                .map(|it| it.severity)
                .collect()
        };
        for (kind, body) in [
            // The place of a value.
            ("text/plain", "# db_password = data.vault_secret.db.data[\"pw\"]"),
            ("text/plain", "  admin_password = module.db.admin_pw\n"),
            ("text/plain", "password: values.smtp.secret\n"),
            ("text/plain", "password = os.environ[\"SHOP_PASSWORD\"]\n"),
            ("application/json", r#"{"patch":"+password = os.environ[\"SHOP_PASSWORD\"]\n"}"#),
            ("text/plain", "password: ENV[\"SHOP_PASSWORD\"]\n"),
            // The fields of a line.
            ("text/html", "<pre>name:password:UID:GID:GECOS:directory:shell</pre>"),
            ("text/plain", "DB_PASSWORD=$DB_PASS_PROD\n"),
            // A template of the settings, and none of a value.
            ("text/plain", "DB_PASSWORD=\nMAIL_FROM=shop@example.com\n"),
            ("text/plain", "SMTP_PASSWORD: \nSMTP_FROM: shop@example.com\n"),
            ("text/plain", "password: !vault_or_env\n"),
            ("text/plain", "password: ENC(G6N718UuyPE5bHyWKyuLQSm02auQPUtm)\n"),
            ("text/plain", "password=${DB_PW:-secret-word}\n"),
            ("text/plain", "password: op://shop/db/pw\n"),
            ("text/plain", "db.url=${DB_URL}\ndb.pw=${DB_PASSWORD:postgres77}\n"),
            ("text/plain", "password: ${env.SMTP_PASSWORD:-postgres77}\n"),
            // What an assistant writes a few letters at a time.
            ("text/event-stream", "data: {\"delta\":{\"content\":\"MYSQL_PASSWORD=made-up-\"}}\n\ndata: {\"delta\":{\"content\":\"7\\n\"}}\n"),
            ("application/x-ndjson", "{\"response\":\"POSTGRES_PASSWORD: Tr0ub4dor\"}\n{\"response\":\"\\n\"}\n"),
            // Words that a rule shows as bad.
            ("text/html", "<h1>Rules</h1><p>Never so:</p><pre>password = made-up-word</pre>"),
            ("text/html", "<code>export DB_PASSWORD='correct-horse'</code>"),
            ("application/json", r#"{"id":7,"body":"Set it:\n\n```\nDB_PASSWORD = made-up-word\n```"}"#),
        ] {
            assert_eq!(listed("/a", kind, body), [], "{body}");
        }
        // A sample can hold a real one all the same, and a note of a person has
        // the word that they use.
        for (kind, body) in [
            (
                "application/json",
                r#"{"id":7,"description":"Sign in as shop, password: bluehorse"}"#,
            ),
            ("text/html", "<pre>password = Tr0ub4dor&3</pre>"),
            (
                "application/json",
                r#"{"id":7,"body":"Set it:\n\n```\nDB_PASSWORD = Tr0ub4dor&3\n```"}"#,
            ),
        ] {
            assert_eq!(listed("/a", kind, body), [Severity::Low], "{body}");
        }
        for (kind, body) in [
            ("text/plain", "db_password = \"Tr0ub4dor&3\"\n"),
            ("text/plain", "password: made-up-word\n"),
            ("text/plain", "Your password:\n  Tr0ub4dor&3\n"),
            ("text/plain", "DB_PASSWORD=s3cret.word\n"),
            ("text/plain", "DB_PASSWORD=pa$$w0rd77\n"),
            (
                "application/json",
                r#"{"user":"ann","password":"Tr0ub4dor&3"}"#,
            ),
            (
                "application/json",
                r#"{"hits":[{"user":"ann","password":"Tr0ub4dor&3"}]}"#,
            ),
            (
                "text/event-stream",
                "event: user\ndata: {\"user\":\"ann\",\"password\":\"Tr0ub4dor&3\"}\n\n",
            ),
            (
                "text/html",
                "<script>var a = {password: \"Tr0ub4dor&3\"};</script>",
            ),
            // The log of a container, an object in each line.
            (
                "application/x-ndjson",
                "{\"level\":\"info\",\"msg\":\"start DB_PASSWORD=Tr0ub4dor&3\"}\n{\"level\":\"info\",\"msg\":\"ready\"}\n",
            ),
            (
                "application/json",
                "{\"msg\":\"start DB_PASSWORD=Tr0ub4dor&3\"}\n{\"msg\":\"ready\"}\n",
            ),
            ("text/event-stream", "data: {\"line\":\"DB_PASSWORD=Tr0ub4dor&3\"}\n\n"),
        ] {
            assert_eq!(listed("/a", kind, body), [Severity::High], "{body}");
        }
    }

    // A 404 page names the URL it could not find: in its text, and in a
    // breadcrumb's JSON with escaped slashes.
    fn not_found_page(path: &str) -> String {
        format!(
            r#"<p>The requested URL {path} was not found on this server.</p><script type="application/ld+json">{{"@id":"https:\/\/news.example.com{}#breadcrumblist","name":"404 - Page Not Found"}}</script>"#,
            path.replace('/', "\\/")
        )
    }

    #[test]
    fn rules_do_not_read_the_url_a_not_found_page_repeats() {
        for path in [
            "/error_mysql",
            "/database.sqlite",
            "/.svn/entries",
            "/.DS_Store",
        ] {
            let mut record = make_record(
                vec![],
                vec![("content-type", "text/html")],
                &not_found_page(path),
                404,
            );
            record.path = path.into();
            let titles = scan_transaction(&record, &ScannerConfig::default())
                .into_iter()
                .filter(|finding| {
                    finding.category == "error" || finding.title.starts_with("Sensitive file path")
                })
                .map(|finding| finding.title)
                .collect::<Vec<_>>();
            assert!(titles.is_empty(), "{path}: {titles:?}");
        }
    }

    #[test]
    fn what_a_not_found_page_says_besides_the_url_is_still_read() {
        let body = format!(
            r#"{}<p>Warning: mysql_connect(): Access denied for user 'app'@'localhost'</p><a href="/.git/config">config</a>"#,
            not_found_page("/error_mysql")
        );
        let mut record = make_record(vec![], vec![("content-type", "text/html")], &body, 500);
        record.path = "/error_mysql".into();
        let titles = scan_transaction(&record, &ScannerConfig::default())
            .into_iter()
            .map(|finding| finding.title)
            .collect::<Vec<_>>();
        for title in [
            "MySQL error disclosure in error response",
            "Sensitive file path detected in response",
        ] {
            assert!(titles.iter().any(|found| found == title), "{titles:?}");
        }
    }

    #[test]
    fn titles_name_the_issue_once() {
        let record = make_record(
            vec![],
            vec![],
            "Syntax error near 'x' in the SQL query",
            500,
        );
        assert_eq!(
            findings_for_rule(&record, "error")[0].title,
            "Syntax error in error response"
        );
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            r#"<a href="/.env">environment file</a>"#,
            200,
        );
        assert!(findings_for_rule(&record, "disclosure")
            .iter()
            .any(|finding| finding.title == "Sensitive file path detected in response"));
    }

    fn scan_titles(path: &str, content_type: &str, body: &str, status: u16) -> Vec<String> {
        let mut record = make_record(vec![], vec![("content-type", content_type)], body, status);
        record.path = path.into();
        scan_transaction(&record, &ScannerConfig::default())
            .into_iter()
            .map(|finding| finding.title)
            .collect()
    }

    #[test]
    fn server_side_source_code_sent_as_text_is_reported() {
        for (content_type, body, title) in [
            (
                "text/html",
                "<p>Hi</p><!-- <?php echo $config['db_password']; ?> -->",
                "PHP source code in response",
            ),
            (
                "text/plain",
                "<?php\n$db = new PDO('mysql:host=localhost', 'app', 'secret');\n",
                "PHP source code in response",
            ),
            (
                "text/html",
                r#"<%@ Page Language="C#" AutoEventWireup="true" CodeBehind="Login.aspx.cs" %>"#,
                "ASP source code in response",
            ),
            (
                "text/html",
                r#"<% Dim user : user = Request.Form("user") : Response.Write(user) %>"#,
                "ASP source code in response",
            ),
            (
                "text/html",
                r#"<%@ page contentType="text/html; charset=UTF-8" %><html></html>"#,
                "JSP source code in response",
            ),
            (
                "text/html",
                r#"<cfquery name="users" datasource="main">SELECT * FROM users</cfquery>"#,
                "ColdFusion source code in response",
            ),
            (
                "text/html",
                r#"<!--#include virtual="/includes/header.html" --><p>Hi</p>"#,
                "Server-side include directive in response",
            ),
        ] {
            let titles = scan_titles("/index", content_type, body, 200);
            assert!(
                titles.iter().any(|found| found == title),
                "{body}: {titles:?}"
            );
        }
    }

    #[test]
    fn code_shown_templated_or_quoted_as_data_is_not_source_disclosure() {
        for (content_type, body) in [
            ("text/html", "<pre>&lt;?php echo 'hello'; ?&gt;</pre>"),
            (
                "text/html",
                r#"<?xml version="1.0" encoding="UTF-8"?><html></html>"#,
            ),
            (
                "text/html",
                r#"<script type="text/template"><% _.each(items, function(item) { %><li><%= item.name %></li><% }); %></script>"#,
            ),
            (
                "text/html",
                "<textarea name=\"theme\"><?php get_header(); ?></textarea>",
            ),
            ("application/json", r#"{"snippet":"<?php echo 1; ?>"}"#),
            ("application/javascript", "var tpl = '<?php echo 1; ?>';"),
            (
                "text/html",
                "<!--#region Header --><header></header><!--#endregion -->",
            ),
        ] {
            let titles = scan_titles("/index", content_type, body, 200);
            assert!(
                !titles
                    .iter()
                    .any(|title| title.contains("source code") || title.starts_with("Server-side")),
                "{body}: {titles:?}"
            );
        }
    }

    #[test]
    fn documentation_that_quotes_code_is_not_source_disclosure() {
        for path in [
            "/wp-content/plugins/members/readme.md",
            "/wp-content/plugins/slider/readme.txt",
            "/docs/CHANGELOG",
        ] {
            let titles = scan_titles(
                path,
                "text/plain",
                "## Usage\n\n<?php echo do_shortcode('[x]'); ?>\n",
                200,
            );
            assert!(
                !titles.iter().any(|title| title.contains("source code")),
                "{path}: {titles:?}"
            );
        }
        let titles = scan_titles(
            "/config.php.bak",
            "text/plain",
            "<?php\n$password = 'x';\n",
            200,
        );
        assert!(
            titles
                .iter()
                .any(|title| title == "PHP source code in response"),
            "{titles:?}"
        );
    }

    #[test]
    fn code_left_in_an_html_comment_is_reported() {
        let body = format!(
            "<p>Hi</p><!-- {} $id = $_GET['id']; $rows = mysql_query(\"SELECT id, name FROM users WHERE id=$id\"); -->",
            "old listing code, kept for reference. ".repeat(20)
        );
        let titles = scan_titles("/users", "text/html", &body, 200);
        for title in [
            "Server-side code in HTML comment",
            "SQL query in HTML comment",
        ] {
            assert!(titles.iter().any(|found| found == title), "{titles:?}");
        }
        for comment in [
            "<!-- var $menu = $('.menu'); $menu.show(); -->",
            "<!-- Please select an option from the list below -->",
            "<!-- include the footer partial here -->",
        ] {
            let titles = scan_titles("/users", "text/html", comment, 200);
            assert!(
                !titles
                    .iter()
                    .any(|title| title.ends_with("in HTML comment")),
                "{comment}: {titles:?}"
            );
        }
    }

    #[test]
    fn successful_answers_report_php_errors_and_data_stack_traces() {
        let php = "<br />\n<b>Warning</b>:  Undefined variable $user in <b>/var/www/html/profile.php</b> on line <b>12</b><br />\n<html></html>";
        let record = make_record(vec![], vec![("content-type", "text/html")], php, 200);
        let found = findings_for_rule(&record, "error");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "PHP error message in response");
        assert_eq!(found[0].severity, Severity::Low);
        let java = r#"{"error":"lookup failed","trace":"java.lang.NullPointerException\n\tat com.example.app.UserService.find(UserService.java:42)\n\tat com.example.app.UserController.get(UserController.java:17)"}"#;
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            java,
            200,
        );
        let found = findings_for_rule(&record, "error");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Java stack trace in response");
        let python = "Traceback (most recent call last):\n  File \"/srv/app/views.py\", line 31, in index\n    user = User.objects.get(id=uid)\n";
        let record = make_record(vec![], vec![("content-type", "text/plain")], python, 200);
        assert_eq!(
            findings_for_rule(&record, "error")[0].title,
            "Python traceback in response"
        );
        // A page about programming quotes them in its text.
        for page in [
            "<pre>at com.example.app.UserService.find(UserService.java:42)\nat com.example.app.UserController.get(UserController.java:17)</pre>",
            "<p>PHP Warning: Undefined variable $x in /var/www/a.php on line 3</p>",
            "<pre>Traceback (most recent call last):\n  File \"app.py\", line 3, in main</pre>",
        ] {
            let record = make_record(vec![], vec![("content-type", "text/html")], page, 200);
            assert!(findings_for_rule(&record, "error").is_empty(), "{page}");
        }
    }

    #[test]
    fn database_dumps_and_bucket_listings_are_reported() {
        let dump = "-- MySQL dump 10.13  Distrib 5.7.33, for Linux (x86_64)\n--\n-- Host: localhost    Database: app\n";
        let titles = scan_titles("/backup.sql", "application/octet-stream", dump, 200);
        assert!(
            titles.iter().any(|title| title == "Database dump exposed"),
            "{titles:?}"
        );
        let quoted = format!("<html><body><pre>{dump}</pre></body></html>");
        let titles = scan_titles("/docs/backups", "text/html", &quoted, 200);
        assert!(
            !titles.iter().any(|title| title == "Database dump exposed"),
            "{titles:?}"
        );
        for listing in [
            r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Name>assets</Name><Contents><Key>a.txt</Key></Contents></ListBucketResult>"#,
            r#"<?xml version="1.0" encoding="utf-8"?><EnumerationResults ServiceEndpoint="https://example.blob.core.windows.net/" ContainerName="files"><Blobs></Blobs></EnumerationResults>"#,
            r#"{"kind": "storage#objects", "items": [{"kind": "storage#object", "name": "a.txt"}]}"#,
        ] {
            let titles = scan_titles("/", "application/xml", listing, 200);
            assert!(
                titles
                    .iter()
                    .any(|title| title == "Storage bucket listing exposed"),
                "{listing}: {titles:?}"
            );
        }
    }

    #[test]
    fn password_forms_sent_in_clear_text_are_reported() {
        let form = r#"<html><body><form method="post" action="/login"><input name="user"><input type="password" name="pw"></form></body></html>"#;
        let titles = |scheme: &str, host: &str, body: &str| -> Vec<String> {
            let mut record = make_record(vec![], vec![("content-type", "text/html")], body, 200);
            record.scheme = scheme.into();
            record.host = host.into();
            findings_for_rule(&record, "auth")
                .into_iter()
                .map(|finding| finding.title)
                .collect()
        };
        assert_eq!(
            titles("http", "example.com", form),
            ["Password form served over HTTP"]
        );
        assert!(titles("https", "example.com", form).is_empty());
        assert!(titles("http", "127.0.0.1:8080", form).is_empty());
        assert!(titles("http", "localhost", form).is_empty());
        let posts_out = form.replace(r#"action="/login""#, r#"action="http://example.com/login""#);
        assert_eq!(
            titles("https", "example.com", &posts_out),
            ["Password form submits over HTTP"]
        );
        // Another form's action is not the password's.
        let other =
            format!(r#"<form action="http://example.com/search"><input name="q"></form>{form}"#);
        assert!(titles("https", "example.com", &other).is_empty());
    }

    #[test]
    fn password_hash_files_logs_and_connection_strings_are_reported() {
        for (path, body, title) in [
            ("/.htpasswd", "admin:$apr1$Jx8.4Hu1$3cGxOxrXcGcBWQ0aT1rN9/\n", "Password hash file exposed"),
            ("/backup/shadow", "root:$6$rounds=5000$abcdefgh$0123456789abcdefghij:19000:0:99999:7:::\n", "Password hash file exposed"),
            (
                "/logs/access.log",
                "203.0.113.5 - - [26/Nov/2026:10:00:01 +0900] \"GET / HTTP/1.1\" 200 512\n203.0.113.5 - - [26/Nov/2026:10:00:02 +0900] \"GET /login HTTP/1.1\" 200 811\n203.0.113.9 - - [26/Nov/2026:10:00:03 +0900] \"POST /login HTTP/1.1\" 302 0\n",
                "Log file exposed",
            ),
            (
                "/storage/logs/laravel.log",
                "[2026-11-26 10:00:01] production.ERROR: SQLSTATE[HY000] [2002] Connection refused\n[2026-11-26 10:00:02] production.INFO: retry\n[2026-11-26 10:00:03] production.ERROR: giving up\n",
                "Log file exposed",
            ),
            (
                "/web.config",
                r#"<connectionStrings><add name="Main" connectionString="Server=db01;Database=app;User ID=sa;Password=Pr0d-Passw0rd!" /></connectionStrings>"#,
                "Connection string with password detected in response",
            ),
        ] {
            let titles = scan_titles(path, "text/plain", body, 200);
            assert!(titles.iter().any(|found| found == title), "{path}: {titles:?}");
        }
        // The string's password is one finding, not also the generic one.
        let titles = scan_titles(
            "/web.config",
            "text/plain",
            r#"connectionString="Server=db01;Database=app;User ID=sa;Password=Pr0d-Passw0rd!""#,
            200,
        );
        assert!(
            !titles
                .iter()
                .any(|title| title == "Password detected in response"),
            "{titles:?}"
        );
        for (path, content_type, body) in [
            ("/docs/htpasswd", "text/html", "<pre>admin:$apr1$Jx8.4Hu1$3cGxOxrXcGcBWQ0aT1rN9/\n</pre>"),
            ("/notes.txt", "text/plain", "203.0.113.5 - - [26/Nov/2026:10:00:01 +0900] \"GET / HTTP/1.1\" 200 512\nsee above\n"),
            ("/web.config", "text/plain", r#"connectionString="Server=db01;Database=app;User ID=sa;Password=********""#),
            ("/web.config", "text/plain", r#"connectionString="Server=db01;Database=app;User ID=sa;Password=your_password_here""#),
        ] {
            let titles = scan_titles(path, content_type, body, 200);
            assert!(
                !titles.iter().any(|title| title == "Password hash file exposed"
                    || title == "Log file exposed"
                    || title.starts_with("Connection string with password")),
                "{path}: {titles:?}"
            );
        }
    }

    // A URL parser sets one object's parts from another's, and minified that
    // is `t.host=e.host,…;…t.password=e.password`: assignments, with a `;`
    // between them as a connection string has. Every such finding in thirteen
    // sessions of real use, seventeen of them, was this code.
    #[test]
    fn assignments_in_a_script_are_not_a_connection_string() {
        let parser = concat!(
            "t.username=e.username,t.password=e.password,t.host=e.host,t.port=e.port,",
            "t.path=c(e.path),t.path.length--,l=ke;continue}break;case 9:",
            "if(q(t)&&(n===a||n===b))l=Ae;else{if(n!==a){t.username=e.username,",
            "t.password=e.password,t.host=e.host,t.port=e.port,l=ke;continue}l=xe}break;"
        );
        for content_type in ["text/javascript", "application/javascript"] {
            let titles = scan_titles("/static/vendor.js", content_type, parser, 200);
            assert!(
                !titles
                    .iter()
                    .any(|title| title.starts_with("Connection string")),
                "{content_type}: {titles:?}"
            );
        }
        // A string that a script holds is still one.
        let config = r#"const db={connectionString:"Server=db01;Database=app;User ID=sa;Password=Pr0d-Passw0rd!"};"#;
        let titles = scan_titles("/config.js", "text/javascript", config, 200);
        assert!(
            titles
                .iter()
                .any(|title| title == "Connection string with password detected in response"),
            "{titles:?}"
        );
    }

    // A page that shows how to write a connection string puts a stand-in
    // where the password goes.
    #[test]
    fn a_stand_in_for_a_connection_strings_password_is_not_a_password() {
        for body in [
            "<pre>Server=myServerAddress;Database=myDataBase;User Id=myUsername;Password=myPassword;</pre>",
            "<pre>Server=db01;Database=app;User Id=sa;Password=&lt;password&gt;;</pre>",
            "<pre>Server=db01;Database=app;User Id=sa;Password=${DB_PASS}</pre>",
            r#"<input placeholder="Server=localhost;Database=master;User Id=sa;Password=yourStrong(!)Password">"#,
        ] {
            let titles = scan_titles("/docs/database", "text/html", body, 200);
            assert!(
                !titles.iter().any(|title| title.starts_with("Connection string")
                    || title == "Password detected in response"),
                "{body}: {titles:?}"
            );
        }
        // A real password on such a page is still one, and may begin with `$`
        // or be quoted in braces, as ODBC quotes a value.
        for password in ["Pr0d-Passw0rd!", "$7kQ-vT2p9Lm", "{Pr0d-Passw0rd!}"] {
            let body =
                format!("<pre>Server=db01;Database=app;User Id=sa;Password={password};</pre>");
            let titles = scan_titles("/docs/database", "text/html", &body, 200);
            assert!(
                titles
                    .iter()
                    .any(|title| title == "Connection string with password detected in response"),
                "{body}: {titles:?}"
            );
        }
    }

    #[test]
    fn cross_domain_policies_that_admit_every_site_are_reported() {
        let flash = r#"<?xml version="1.0"?><cross-domain-policy><allow-access-from domain="*" /></cross-domain-policy>"#;
        let titles = scan_titles("/crossdomain.xml", "text/xml", flash, 200);
        assert!(
            titles
                .iter()
                .any(|title| title == "Permissive Flash cross-domain policy"),
            "{titles:?}"
        );
        let silverlight = r#"<access-policy><cross-domain-access><policy><allow-from><domain uri="*"/></allow-from></policy></cross-domain-access></access-policy>"#;
        let titles = scan_titles("/clientaccesspolicy.xml", "text/xml", silverlight, 200);
        assert!(
            titles
                .iter()
                .any(|title| title == "Permissive Silverlight cross-domain policy"),
            "{titles:?}"
        );
        let narrow = r#"<cross-domain-policy><allow-access-from domain="*.example.com" /></cross-domain-policy>"#;
        let titles = scan_titles("/crossdomain.xml", "text/xml", narrow, 200);
        assert!(
            !titles.iter().any(|title| title.starts_with("Permissive")),
            "{titles:?}"
        );
    }

    #[test]
    fn credentials_in_a_url_need_a_user_and_a_password_before_its_host() {
        let titles = |path: &str, referer: Option<&str>| -> Vec<String> {
            let headers = referer
                .map(|value| vec![("referer", value)])
                .unwrap_or_default();
            let mut record = make_record(headers, vec![], "", 200);
            record.path = path.into();
            findings_for_rule(&record, "auth")
                .into_iter()
                .map(|finding| finding.title)
                .collect()
        };
        // An encoded URL in a parameter has no authority of its own to carry them.
        for path in [
            "/bitrix/redirect.php?goto=https://news.example.com%252Fnews%252Fview%253Ftime%253D12:30&mail=a@example.com",
            "/r?url=https://example.com/a:b@c",
            "/r?next=https://example.com?x=1:2&y=z@w",
            // The site itself, as a check that looks at the beginning wants it.
            "/r?next=https://example.com:443@evil.example.org/",
            "/r?next=https%3A%2F%2FEXAMPLE.com%3A8443%40evil.example.org%2F",
        ] {
            assert!(!titles(path, None).iter().any(|title| title == "Credentials in URL"), "{path}");
        }
        for path in [
            "/proxy?u=https://admin:s3cret@internal.example.com/",
            "/proxy?u=https%3A%2F%2Fadmin%3As3cret%40internal.example.com%2F",
            "/proxy?u=https://example.com:s3cret@internal.example.com/",
            "/proxy?u=https://example.com:99999@internal.example.com/",
            "/proxy?u=https://shop:4430@internal.example.com/",
        ] {
            assert!(
                titles(path, None)
                    .iter()
                    .any(|title| title == "Credentials in URL"),
                "{path}"
            );
        }
        assert!(titles("/", Some("https://user:pw@example.com/login"))
            .iter()
            .any(|title| title == "Credentials in Referer header"));
    }

    // Composer's `conflict` map names packages and the versions it rules out:
    // `fe_change_pwd` is a package, `<2.0.5|>=3,<3.0.3` its versions.
    #[test]
    fn composer_version_constraints_are_not_passwords() {
        let titles = |body: &str| -> Vec<String> {
            let record = make_record(
                vec![],
                vec![("content-type", "application/json")],
                body,
                200,
            );
            findings_for_rule(&record, "disclosure")
                .into_iter()
                .map(|finding| finding.title)
                .collect()
        };
        let installed = r#"{"packages":[{"name":"roave/security-advisories","conflict":{"derhansen/fe_change_pwd":"<2.0.5|>=3,<3.0.3","derhansen/sf_event_mgt":"<4.3.1|>=5,<5.1.1|>=7,<7.4","dcat/laravel-admin":"<=2.1.3.0-beta"}}]}"#;
        assert_eq!(titles(installed), Vec::<String>::new());
        // A package named by its key alone, whatever version it pins.
        assert_eq!(
            titles(r#"{"replace":{"acme/reset_pwd":"self.version"}}"#),
            Vec::<String>::new()
        );
        // A field whose name ends in `pwd` is still read.
        let real = concat!(r#"{"db_pwd":"Tr0ub"#, r#"4dor9Horse"}"#);
        assert_eq!(titles(real), ["Password detected in response"]);

        for value in [
            "<2.0.5|>=3,<3.0.3",
            "<=2.1.3.0-beta",
            "^1.2.3",
            ">=7,<7.0.3|>=8,<9.5.2",
            "1.0.0|2.0.0",
            "<2020.09.14-dev",
        ] {
            assert!(is_version_constraint(value), "{value}");
        }
        for value in [
            "Tr0ub4dor9Horse",
            "<Passw0rd>",
            "2.0.5",
            "pa$$|word99",
            "s3cr3t=value",
        ] {
            assert!(!is_version_constraint(value), "{value}");
        }
    }

    #[test]
    fn test_html_comment_sensitive() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            "<html><!-- TODO: remove admin password check --><body>Hello</body></html>",
            200,
        );
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);
        assert!(
            findings
                .iter()
                .any(|f| f.category == "info" && f.title.contains("HTML comment")),
            "Should detect sensitive HTML comment"
        );
    }

    #[test]
    fn html_comment_ignores_plain_todo_copy() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            "<html><!-- TODO: update footer copy --><body>Hello</body></html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title.starts_with("HTML comment contains")),
            "plain TODO comments without sensitive context should not create Findings"
        );
    }

    #[test]
    fn test_swagger_exposure() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"swagger":"2.0","info":{"title":"API"},"paths":{"/users":{"get":{}}}}"#,
            200,
        );
        let config = ScannerConfig::default();
        let findings = scan_transaction(&record, &config);
        assert!(
            findings
                .iter()
                .any(|f| f.category == "info" && f.title.contains("Swagger")),
            "Should detect Swagger/OpenAPI spec exposure"
        );
    }

    // Only the JSON form was found.
    #[test]
    fn a_specification_in_yaml_is_found() {
        let spec = "openapi: 3.0.1\ninfo:\n  title: Shop\npaths:\n  /orders:\n    get: {}\n";
        let title = "Swagger/OpenAPI spec exposed".to_string();
        for (kind, body) in [
            ("application/yaml", spec.to_string()),
            ("text/plain", format!("# Shop\n---\n{spec}")),
            (
                "text/plain",
                spec.replace("openapi: 3.0.1", "swagger: \"2.0\"")
                    .replace('\n', "\r\n"),
            ),
        ] {
            assert!(titles_for("/docs", kind, &body).contains(&title), "{body}");
        }
        for (kind, body) in [
            (
                "text/markdown",
                format!("# Write one\n\nBegin with:\n\n{spec}"),
            ),
            ("text/html", format!("<pre>\n{spec}</pre>")),
            (
                "text/plain",
                "openapi: 3.0.1\nSee paths: and info: in it.\n".into(),
            ),
        ] {
            assert!(!titles_for("/docs", kind, &body).contains(&title), "{body}");
        }
    }

    #[test]
    fn swagger_words_without_spec_shape_are_ignored() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            "<html>Our docs mention swagger, openapi, paths, and info.</html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Swagger/OpenAPI spec exposed"),
            "OpenAPI findings should require a parseable spec shape"
        );
    }

    #[test]
    fn block_comment_source_map_reference_is_reported() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/css")],
            "body{color:#111}/*# sourceMappingURL=app.css.map */",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings
            .iter()
            .any(|finding| finding.title == "JavaScript source map reference"));
    }

    // Every build names the map beside its script.
    #[test]
    fn a_source_map_beside_its_script_is_no_finding() {
        let is_listed = |path: &str, map: &str| {
            let body = format!("f();\n//# sourceMappingURL={map}\n");
            scan_titles(path, "application/javascript", &body, 200)
                .contains(&"JavaScript source map reference".to_string())
        };
        for (path, map) in [
            ("/js/shop~pay.4c81.js", "shop~pay.4c81.js.map"),
            ("/js/a%20b.js?v=2", "a%20b.js.map"),
        ] {
            assert!(!is_listed(path, map), "{path}");
        }
        for map in ["main.js.map", "https://maps.example.com/app.js.map"] {
            assert!(is_listed("/js/app.js", map), "{map}");
        }
    }

    #[test]
    fn source_map_reference_in_html_copy_is_ignored() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            "<html><body>//# sourceMappingURL=example.js.map</body></html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "JavaScript source map reference"),
            "sourceMappingURL text outside JS/CSS responses should not create source map Findings"
        );
    }

    // The map is a text with a password beside its name too, so it was listed twice.
    #[test]
    fn a_password_in_a_source_map_is_listed_once() {
        for (code, names, severity) in [
            (
                "export const cfg = { host: 'db1', password: 'Hy72!mmQxz' };",
                "password",
                Severity::High,
            ),
            (
                "const cfg = { password: 'Hy72!mmQxz', smtpPassword: 'Gr33n-Kettle-77' };",
                "password smtpPassword",
                Severity::High,
            ),
            (
                "const smtpPassword = 'Gr33n-Kettle-77';",
                "smtpPassword",
                Severity::Medium,
            ),
        ] {
            let map = serde_json::json!({
                "version": 3, "sources": ["webpack:///src/config.js"],
                "sourcesContent": [code], "names": [], "mappings": "AAAA",
            });
            let kind = ("content-type", "application/json");
            let mut record = make_record(vec![], vec![kind], &map.to_string(), 200);
            record.path = "/assets/app.js.map".into();
            let mut found = scan_transaction(&record, &ScannerConfig::default());
            found.retain(|it| it.category == "disclosure");
            let titles: Vec<_> = found.iter().map(|it| it.title.as_str()).collect();
            assert_eq!(titles, [credentials::IN_A_MAP], "{code}");
            assert_eq!(found[0].severity, severity, "{code}");
            for name in names.split(' ') {
                let says = format!("gives {name} a value");
                assert!(found[0].detail.contains(&says), "{}", found[0].detail);
            }
        }
        // Of a library, only the text says it.
        let library = serde_json::json!({
            "version": 3, "sources": ["webpack:///node_modules/a/i.js", "webpack:///src/a.js"],
            "sourcesContent": ["const cfg = { password: 'Hy72!mmQxz' };", "a();"],
            "names": [], "mappings": "AAAA",
        });
        let kind = ("content-type", "application/json");
        let mut record = make_record(vec![], vec![kind], &library.to_string(), 200);
        record.path = "/assets/app.js.map".into();
        let found = scan_transaction(&record, &ScannerConfig::default());
        assert!(found.iter().any(|it| it.title == PASSWORD));
    }

    // The rules that go by the name of a secret, or by the form of a key, read the
    // map as any text too.
    #[test]
    fn a_secret_in_a_source_map_is_listed_once() {
        let stripe = concat!("sk", "_live_4eC39HqLyjWDarjtT1zdp7dc");
        let key = "Stripe Secret Key detected in response";
        let map = credentials::IN_A_MAP;
        for (code, titles) in [
            (
                "const cfg = { clientSecret: 'Zk3vQ9pLx7Rt2WmN8sYb' };".to_string(),
                vec![map],
            ),
            (
                "const access_token = \"Zk3vQ9pL+x7Rt2WmN8sYb.a1\";".to_string(),
                vec![map],
            ),
            (
                "const cfg = { \"jwtSecret\": \"Zk3vQ9pLx7Rt2WmN8sYb\" };".to_string(),
                vec![map],
            ),
            (
                "const c = {\n  apiKey: 'Zk3vQ9pLx7Rt2WmN8sYb',\n};".to_string(),
                vec![map],
            ),
            // What says whose key it is says more.
            (
                format!("const cfg = {{ setupToken: '{stripe}' }};"),
                vec![key],
            ),
            (
                format!(
                    "const c = {{ secretKey: '{stripe}', jwtSecret: 'Zk3vQ9pLx7Rt2WmN8sYb' }};"
                ),
                vec![key, map],
            ),
        ] {
            let map = serde_json::json!({
                "version": 3, "sources": ["webpack:///src/config.js"],
                "sourcesContent": [code], "names": [], "mappings": "AAAA",
            });
            let kind = ("content-type", "application/json");
            let mut record = make_record(vec![], vec![kind], &map.to_string(), 200);
            record.path = "/assets/app.js.map".into();
            let mut found = scan_transaction(&record, &ScannerConfig::default());
            found.retain(|it| it.category == "disclosure");
            let its: Vec<_> = found.iter().map(|it| it.title.as_str()).collect();
            assert_eq!(its, titles, "{code}");
            let of_the_map = found.iter().find(|it| it.title == credentials::IN_A_MAP);
            assert!(
                of_the_map.is_none_or(|it| !it.detail.contains("It has ")),
                "{code}"
            );
        }
        // Another one of a library, with the same name.
        let map = serde_json::json!({
            "version": 3, "sources": ["webpack:///node_modules/a/i.js", "webpack:///src/a.js"],
            "sourcesContent": [
                "const a = { jwtSecret: 'Nq72kLm0xZNq72kLm0xZ' };",
                "const a = { jwtSecret: 'Zk3vQ9pLx7Rt2WmN8sYb' };",
            ],
            "names": [], "mappings": "AAAA",
        });
        let kind = ("content-type", "application/json");
        let mut record = make_record(vec![], vec![kind], &map.to_string(), 200);
        record.path = "/assets/app.js.map".into();
        let mut found = scan_transaction(&record, &ScannerConfig::default());
        found.retain(|it| it.category == "disclosure");
        assert_eq!(found.len(), 2, "{found:?}");
    }

    // It has the code of libraries, with their authors and their error texts.
    #[test]
    fn a_source_map_is_read_as_the_code_that_it_has() {
        let code = [
            "/** @author ann@example.net, bob@example.org */ export const a = 1;\n",
            "throw new Error('You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version');\n",
            "module.exports = c;\n//# sourceMappingURL=c.js.map",
        ];
        let map = serde_json::json!({
            "version": 3, "sources": ["src/a.ts", "src/b.ts", "src/c.js"],
            "sourcesContent": code, "names": [], "mappings": "AAAA",
        });
        for kind in ["application/json", "application/javascript", "text/plain"] {
            let mut record =
                make_record(vec![], vec![("content-type", kind)], &map.to_string(), 200);
            record.path = "/assets/main.js.map".into();
            let findings = scan_transaction(&record, &ScannerConfig::default());
            let of_text = findings
                .iter()
                .filter(|it| matches!(&*it.category, "info" | "error" | "disclosure"));
            let titles: Vec<_> = of_text.map(|it| it.title.as_str()).collect();
            assert_eq!(titles, ["Source map with the original source"], "{kind}");
        }
    }

    #[test]
    fn source_map_header_is_reported_even_when_body_is_empty() {
        let record = make_record(
            vec![],
            vec![
                ("content-type", "application/javascript"),
                ("sourcemap", "/static/app.js.map"),
            ],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(findings
            .iter()
            .any(|finding| finding.title == "Source map header present"));
    }

    #[test]
    fn source_map_header_on_html_response_is_ignored() {
        let record = make_record(
            vec![],
            vec![
                ("content-type", "text/html"),
                ("sourcemap", "/static/app.js.map"),
            ],
            "<html></html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|finding| finding.title == "Source map header present"),
            "SourceMap headers outside JS/CSS responses should not create Findings"
        );
    }

    #[test]
    fn blank_source_map_header_is_ignored() {
        let record = make_record(vec![], vec![("sourcemap", "   ")], "", 200);
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(!findings
            .iter()
            .any(|finding| finding.title == "Source map header present"));
    }

    #[test]
    fn email_disclosure_is_not_reported_for_public_contact_copy() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            "<html>Contact ADMIN@EXAMPLE.COM for docs.</html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(!findings
            .iter()
            .any(|f| f.title == "Email address in response"));
    }

    #[test]
    fn email_disclosure_is_not_reported_for_non_example_contact_copy() {
        let record = make_record(
            vec![],
            vec![("content-type", "text/html")],
            "<html>Contact security@notexample.com for help.</html>",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(!findings
            .iter()
            .any(|f| f.title == "Email address in response"));
    }

    #[test]
    fn email_disclosure_reports_structured_user_email() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"user":{"id":12,"email":"alice.smith@corp.test"},"watcher":{"email":"bob@corp.test"}}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            findings.iter().any(|f| {
                f.title == "Email address in response"
                    && f.evidence.contains("alice.smith@corp.test")
            }),
            "structured user/account email fields should still be reported"
        );
    }

    #[test]
    fn email_disclosure_ignores_role_account_json() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"support_email":"security@corp.test"}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|f| f.title == "Email address in response"),
            "role/contact mailbox fields should not create email Findings"
        );
    }

    #[test]
    fn email_disclosure_ignores_example_json_values() {
        let record = make_record(
            vec![],
            vec![("content-type", "application/json")],
            r#"{"user":{"email":"alice@example.com"}}"#,
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings
                .iter()
                .any(|f| f.title == "Email address in response"),
            "example domains should not create email Findings"
        );
    }

    fn titles_for(path: &str, content_type: &str, body: &str) -> Vec<String> {
        let mut record = make_record(vec![], vec![], body, 200);
        record.path = path.to_string();
        if let Some(response) = &mut record.response {
            response.content_type = Some(content_type.into());
        }
        scan_transaction(&record, &ScannerConfig::default())
            .into_iter()
            .map(|finding| finding.title)
            .collect()
    }

    #[test]
    fn a_text_file_served_as_octet_stream_is_still_scanned() {
        // nginx's default_type answers a .env, a .git/config or a dump this way.
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http::header::CONTENT_TYPE,
            "application/octet-stream".parse().unwrap(),
        );
        let body = b"APP_NAME=Shop\nAPP_KEY=base64:x\n";
        let mut record = make_record(vec![], vec![], "", 200);
        record.path = "/.env".into();
        record.response = Some(MessageRecord::from_headers_and_body(&headers, body, 1024));
        let titles: Vec<String> = scan_transaction(&record, &ScannerConfig::default())
            .into_iter()
            .map(|finding| finding.title)
            .collect();
        assert!(
            titles.contains(&".env file exposed".to_string()),
            "{titles:?}"
        );
    }

    #[test]
    fn password_rule_ignores_code_labels_templates_and_field_names() {
        let password = "Password detected in response".to_string();
        let json = |body: &str| titles_for("/api/user", "application/json", body);
        let script = |body: &str| titles_for("/static/app.js", "application/javascript", body);

        assert!(json(r#"{"password":"CorrectHorseBattery99"}"#).contains(&password));
        assert!(script(r#"cfg={password:"Xk29pLm7Qw"}"#).contains(&password));
        for body in [
            r#"{"password":"{{user_pw}}"}"#,
            r#"{"password":"%PW_VALUE%"}"#,
            r#"{"password":"${DB_PASS}"}"#,
            r#"{"pwd":"[name=pw1234]"}"#,
            r#"{"password":"/account/reset"}"#,
            r#"{"pwd":"https://example.com/reset"}"#,
            r#"{"password":"Type it here"}"#,
            r#"{"password":"비밀번호를입력"}"#,
            r#"{"pwd":"user_password"}"#,
            r#"{"password":"new-password"}"#,
        ] {
            assert!(!json(body).contains(&password), "{body}");
        }
        for body in [
            "a={password:e.password,text:t}",
            "if(password=!0){}",
            r#"t.password="ConfirmMsg""#,
            r#"m="Your password: "+user.pin+"!""#,
        ] {
            assert!(!script(body).contains(&password), "{body}");
        }
        let page = titles_for(
            "/",
            "text/html",
            r#"<script>if("password"===e.type||x)</script>"#,
        );
        assert!(!page.contains(&password), "a comparison in a page's script");
    }

    // The scripts of a page are code as those of a file are: a minified
    // `{password:A,strength:E}` was a password there. The rest is of two
    // bundles that many apps have.
    #[test]
    fn code_in_a_page_and_a_date_are_no_secrets() {
        let secrets = |kind: &str, body: &str| {
            let mut titles = titles_for("/a", kind, body);
            titles.retain(|it| it.contains("Password") || it.contains("pattern detected"));
            titles
        };
        for (kind, body) in [
            (
                "text/html",
                "<script>const{password:A,strength:E,ready:w}=y;</script>",
            ),
            (
                "text/html",
                "<script>u.password=null;const r=await R8(h8,c)</script>",
            ),
            (
                "text/html",
                "<script>x={ERR_PASSWORD:tr,ERR_INVALID_SIGNATURE:er}</script>",
            ),
            (
                "application/javascript",
                "d={\"input-number\":\"2015-07-29\",\"input-password\":\"2015-07-29\"}",
            ),
            (
                "application/javascript",
                "this.accessToken=null==mrsLoginResult?void 0:mrsLoginResult.jwt",
            ),
            ("application/json", r#"{"last_password": "2026-11-02"}"#),
        ] {
            assert_eq!(secrets(kind, body), Vec::<String>::new(), "{body}");
        }
        for (kind, body) in [
            (
                "text/html",
                "<p>user=kim password=Nq72kLm0xZ,role:admin</p>",
            ),
            ("text/plain", "password: Nq72kLm0,xZ"),
            // The first password of an account, by the day of birth.
            ("application/json", r#"{"password": "1990-01-02"}"#),
            (
                "application/json",
                concat!(
                    r#"{"clientSecret":"Zk3vQ9pLx7Rt2WmN8"#,
                    r#"sYbZk3vQ9pL=="}"#
                ),
            ),
        ] {
            assert_eq!(secrets(kind, body).len(), 1, "{body}");
        }
    }

    // `"password":"Passwort"` in a table of labels was a high finding.
    #[test]
    fn a_word_in_a_table_of_labels_is_not_a_password() {
        let found = |body: &str| -> Vec<String> {
            let record = make_record(
                vec![],
                vec![("content-type", "application/json")],
                body,
                200,
            );
            findings_for_rule(&record, "disclosure")
                .into_iter()
                .map(|finding| finding.evidence)
                .collect()
        };
        for body in [
            r#"{"login":"Anmelden","username":"Benutzername","password":"Passwort","remember":"Angemeldet bleiben"}"#,
            r#"{"de":{"hello":"Hallo {name}","password":"Passwort","send":"Senden","back":"Zurück","close":"Schließen"}}"#,
        ] {
            assert_eq!(found(body), Vec::<String>::new(), "{body}");
        }
        // The secret beside the labels, and a word that nothing tells to be one.
        for (body, evidence) in [
            (
                concat!(
                    r#"{"login":"Anmelden","user":"Name","password":"Passwort","send":"Senden","#,
                    r#""db_password":"Tr0ub4dor9Horse"}"#
                ),
                r#"password":"Tr0ub4dor9Horse""#,
            ),
            (r#"{"password":"Sunshine"}"#, r#"password":"Sunshine""#),
            (
                r#"{"id":7,"name":"Alice","city":"Berlin","country":"Germany","password":"Sunshine"}"#,
                r#"password":"Sunshine""#,
            ),
            (
                r#"{"name":"Alice","mail":"alice@example.com","city":"Berlin","country":"Germany","password":"Sunshine"}"#,
                r#"password":"Sunshine""#,
            ),
        ] {
            let found = found(body);
            let listed = found.iter().any(|shown| shown.ends_with(evidence));
            assert!(listed, "{body}: {found:?}");
        }
    }

    // The form of Square and the pages of GitLab have these for whoever looks at them.
    #[test]
    fn what_a_page_has_for_its_own_reader_is_no_leaked_token() {
        let value = "A1b2C3d4E5f6G7h8I9j0Kl";
        for (before, title) in [
            ("sq0idp-", ""),
            ("sandbox-sq0idb-", ""),
            ("sq0atp-", "Square Access Token detected in response"),
            ("sq0csp-", "Square Access Token detected in response"),
            ("glft-", ""),
            ("glimt-", ""),
            ("glrt-", "GitLab Token detected in response"),
        ] {
            let body = format!("<a href=\"/pay?key={before}{value}&amp;a=1\">a</a>");
            let record = make_record(vec![], vec![("content-type", "text/html")], &body, 200);
            let found = findings_for_rule(&record, "disclosure");
            let titles: Vec<_> = found.iter().map(|it| &*it.title).collect();
            let due: &[&str] = if title.is_empty() { &[] } else { &[title] };
            assert_eq!(titles, due, "{body}");
            // A report hides one all the same, but for an ID that anybody may know.
            let is_hidden = secrets_in(&body, "")
                .iter()
                .any(|it| body[it.clone()].contains("b2C3"));
            assert_eq!(is_hidden, !before.contains("sq0id"), "{body}");
        }
    }

    // One rule knew the ARN of a secret, and the other one said that it is a password.
    #[test]
    fn the_place_where_a_password_is_kept_is_none() {
        for place in [
            "arn:aws:secretsmanager:eu-central-1:111122223333:secret:prod/shop/db-AbCdEf",
            "arn:aws:ssm:eu-central-1:111122223333:parameter/prod/shop/db",
            "vault:secret/data/shop#db",
            "projects/shop/secrets/db/versions/1",
            "@string/db_pw_of_the_shop",
            "${DB_PW:-from-the-vault-7}",
        ] {
            for (kind, body) in [
                (
                    "application/json",
                    format!(r#"{{"user":"shop","password":"{place}"}}"#),
                ),
                (
                    "text/yaml",
                    format!("db:\n  user: shop\n  password: {place}\n"),
                ),
            ] {
                let titles = scan_titles("/api/settings", kind, &body, 200);
                assert!(
                    !titles.iter().any(|it| it.starts_with("Password ")),
                    "{body}"
                );
            }
        }
        let body = r#"{"user":"shop","password":"Varn:aws4us"}"#;
        assert_eq!(findings_for_rule(&json_of(body), "disclosure").len(), 1);
    }

    fn json_of(body: &str) -> TransactionRecord {
        make_record(
            vec![],
            vec![("content-type", "application/json")],
            body,
            200,
        )
    }

    // n8n, Ansible, Budibase, MuleSoft and Grafana show these in place of a password.
    #[test]
    fn what_an_app_shows_in_place_of_a_password_is_none() {
        for (value, is_one) in [
            (
                "__n8n_BLANK_VALUE_e5362baf-c777-4d57-a609-6eaf1f9e87f6",
                false,
            ),
            ("VALUE_SPECIFIED_IN_NO_LOG_PARAMETER", false),
            ("--secret-value--", false),
            ("(unchanged)", false),
            ("![nHWo3JTWcXS4LVWsvqVzMg==]", false),
            ("$__file{/etc/secrets/db_password}", false),
            ("$__env{DB_PASS}", false),
            // Each can be one that a person chose.
            ("blue_house_cat", true),
            ("too_short", true),
            ("SUNSHINE", true),
            ("SUMMER_2026", true),
            ("_Tr0ub4dor9", true),
            ("$ummer2024!", true),
            ("$_ummer2024", true),
            ("-Sommer2024-", true),
            ("--Sommer2024", true),
            ("!Sommer2024!", true),
            ("![Sommer2024", true),
            ("(Sommer2024", true),
            ("correct-horse-battery", true),
        ] {
            let body = format!(r#"{{"id":7,"password":"{value}"}}"#);
            let found = findings_for_rule(&json_of(&body), "disclosure");
            assert_eq!(found.len(), usize::from(is_one), "{body}");
        }
    }

    // Spring and Apollo print it so: `login(password: String!): Session!`.
    #[test]
    fn the_type_of_an_argument_is_no_password() {
        let schema = "type Mutation {\n  login(email: String!, password: String!): Session!\n  signup(password: String!, email: String!): Session!\n  reset(password: [Pass_Word!]!, email: String!): Session!\n}\ninput Login {\n  password: String!\n  email: String!\n}\n";
        let in_json = serde_json::json!({ "data": { "_service": { "sdl": schema } } });
        let titles = |kind: &str, body: &str| {
            let mut titles = scan_titles("/graphql/schema", kind, body, 200);
            titles.retain(|it| it.starts_with("Password "));
            titles
        };
        assert!(titles("text/plain", schema).is_empty());
        assert!(titles("application/json", &in_json.to_string()).is_empty());
        // The same of TypeScript, Python, Kotlin, Scala and Pascal, as a page of plain
        // text has them.
        for code in [
            "function connect(host: string, password: string): Client {",
            "connect(user: string, password: string): Promise<void>",
            "declare function login(email: string, password: string);",
            "async def login(email: str, password: SecretStr) -> User:",
            "fun change(id: Long, password: CharArray) {",
            "def login(user: String, password: String): Future[User]",
            "function Login(const User, Password: string): Boolean;",
            "def login(self, password: pydantic.SecretStr) -> None:",
        ] {
            assert!(titles("text/plain", code).is_empty(), "{code}");
            let file = serde_json::json!({ "path": "a.ts", "content": code });
            assert!(titles("application/json", &file.to_string()).is_empty());
        }
        for text in [
            "Sommer2024x)",
            "Sommer2024x):",
            "Sommer)2024",
            "Sommer-wind)",
        ] {
            let body = format!("Test login (user: anna, password: {text} for the demo\n");
            assert_eq!(titles("text/plain", &body).len(), 1, "{body}");
        }
        for value in ["Welcome2024!", "Welcome2024!,", "Welcome-Home!)"] {
            let body = format!("db:\n  user: shop\n  password: {value}\n");
            assert_eq!(titles("text/yaml", &body).len(), 1, "{body}");
            let body = serde_json::json!({ "file": body }).to_string();
            assert_eq!(titles("application/json", &body).len(), 1, "{body}");
        }
    }

    // `"password":"too_short"` was a high finding at the first weak password that
    // somebody tried.
    #[test]
    fn what_is_wrong_with_the_password_that_was_sent_is_none() {
        const JSON: &str = "application/json";
        const FORM: &str = "application/x-www-form-urlencoded";
        const PARTS: &str = "multipart/form-data; boundary=x";
        let part =
            "--x\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nabc\r\n--x--\r\n";
        let (short, own) = (r#"{"email":"a","password":"abc"}"#, "Tr0ub4dor9Horse");
        for (status, kind, sent, value, is_one) in [
            (422, JSON, short, "too_short", false),
            (400, JSON, short, "NotBlank", false),
            (409, JSON, short, "compromised", false),
            (400, FORM, "email=a&password=abc", "min-8-chars", false),
            (422, FORM, "user%5Bpassword%5D=abc", "minlength", false),
            (422, PARTS, part, "string.min", false),
            (
                400,
                "text/xml",
                "<a><password>abc</password></a>",
                "min-8-chars",
                false,
            ),
            // The one that was sent comes back, as it is or decoded.
            (422, JSON, r#"{"password":"Tr0ub4dor9Horse"}"#, own, true),
            (
                422,
                FORM,
                "password=Tr0ub4dor%219Horse",
                "Tr0ub4dor!9Horse",
                true,
            ),
            (
                422,
                JSON,
                r#"{"password":"Tr0ub4dor\"9"}"#,
                r#"Tr0ub4dor\"9"#,
                true,
            ),
            // Nothing was refused, or no password was sent.
            (200, JSON, short, "too_short", true),
            (500, JSON, short, own, true),
            (404, JSON, r#"{"email":"a"}"#, own, true),
            (404, "", "", own, true),
            (400, FORM, "grant_type=password&code=1", own, true),
            (
                404,
                FORM,
                "password=Tr0ub4dor9Horse&a=1",
                "Tr0ub4dor9Horse&amp;a=1",
                true,
            ),
        ] {
            let body = format!(r#"{{"message":"no","errors":{{"password":"{value}"}}}}"#);
            let headers = vec![("content-type", kind)];
            let mut record = make_record(headers, vec![("content-type", JSON)], &body, status);
            record.request.body_preview = sent.into();
            let found = findings_for_rule(&record, "disclosure");
            assert_eq!(found.len(), usize::from(is_one), "{status} {sent}: {body}");
        }
    }

    fn password_match_for_test(body: &str, script: bool, corrected: bool) -> Option<String> {
        let legacy = Regex::new(r#"(?i)(?:\b|[_-])(?:password|passwd|pwd)\b\s*["']?\s*[:=]\s*(?:"([^"]{4,})"|'([^']{4,})'|([^\s"'<>{}]{4,}))"#).unwrap();
        if corrected {
            password_response_matches(body, script, &legacy, &[])
                .into_iter()
                .next()
                .map(|span| body[span].to_string())
        } else {
            legacy.captures_iter(body).find_map(|captures| {
                let m = captures.get(0)?;
                (password_candidate_looks_like_secret(&captures, script)
                    && !is_embedded_in_base64(body, &m))
                .then(|| m.as_str().to_string())
            })
        }
    }

    #[test]
    fn password_quotes_recover_matching_escapes_and_preserve_opposite_quotes() {
        for (body, legacy_found) in [
            (r#"password:"Ab12\"Cd34""#, false),
            (r#"password:'Ab12\'Cd34'"#, false),
            (r#"password:"Ab12'Cd34""#, true),
            (r#"password:'Ab12"Cd34'"#, true),
            (r#"password:"Ab12\\Cd34""#, true),
            (r#"password:"\u0041b12Cd34""#, true),
            (r#"password:"Enter\npasscode""#, true),
            (r#"password:"Ab12🔐Cd34""#, true),
        ] {
            assert_eq!(
                password_match_for_test(body, true, false).is_some(),
                legacy_found,
                "{body}"
            );
            assert_eq!(
                password_match_for_test(body, true, true).as_deref(),
                Some(body),
                "{body}"
            );
        }
        // Letters of another script spelled as escapes are a label, as the
        // letters themselves are: a translation file's word for the field.
        let escaped = format!(r#"password:"{0}u5BC6{0}u78BCAb12Cd34""#, '\\');
        assert_eq!(password_match_for_test(&escaped, true, false), None);
        assert_eq!(password_match_for_test(&escaped, true, true), None);
    }

    #[test]
    fn password_quotes_respect_odd_and_even_backslash_runs() {
        for quote in ['"', '\''] {
            for count in 0..=8 {
                let slashes = "\\".repeat(count);
                let body = format!("password:{quote}Ab12Cd34{slashes}{quote}Ef56Gh78{quote}");
                let expected = if count % 2 == 0 {
                    format!("password:{quote}Ab12Cd34{slashes}{quote}")
                } else {
                    body.clone()
                };
                assert!(password_match_for_test(&body, true, false).is_some());
                assert_eq!(password_match_for_test(&body, true, true), Some(expected));
            }
        }
    }

    #[test]
    fn password_quotes_preserve_legacy_acceptance_when_complete_suffix_is_rejected() {
        for suffix in [
            " human label",
            "password",
            "passwd",
            "://host",
            "密碼",
            "placeholder",
        ] {
            let body = format!(r#"password:"Ab12Cd34\"{suffix}""#);
            assert!(
                password_match_for_test(&body, true, false).is_some(),
                "{body}"
            );
            assert!(
                !password_value_looks_like_secret(&body[10..body.len() - 1], true, true),
                "{body}"
            );
            assert_eq!(password_match_for_test(&body, true, true), Some(body));
        }
        // Extending evidence must not add a new base64 veto to a legacy hit.
        let body = format!(
            r#"{}_password:"Ab12Cd34\"Ef56Gh78"{}"#,
            "A".repeat(21),
            "B".repeat(21)
        );
        assert!(password_match_for_test(&body, true, false).is_some());
        assert_eq!(
            password_match_for_test(&body, true, true).as_deref(),
            Some(r#"_password:"Ab12Cd34\"Ef56Gh78""#)
        );
        // Newly recognized candidates still use the complete-span base64 guard.
        let body = format!(
            r#"{}_password:"Ab12\"Cd34"{};password:"Ef56Gh78""#,
            "A".repeat(21),
            "B".repeat(21)
        );
        assert_eq!(
            password_match_for_test(&body, true, true).as_deref(),
            Some(r#"password:"Ef56Gh78""#)
        );
    }

    #[test]
    fn password_quotes_keep_raw_scalar_and_byte_floors() {
        for (body, accepted) in [
            (r#"password:"Ab12Cd3""#, false),
            (r#"password:"Ab12Cd34""#, true),
            (r#"password:"Ab1\"Cd2""#, true),
            (r#"password:"Ab1\"Cd23""#, true),
            (r#"password:"🔐🌙✨""#, false),
            (r#"password:"🔐🌙✨🗝""#, true),
            (r#"password:"密碼Ab12Cd34""#, false),
        ] {
            assert_eq!(
                password_match_for_test(body, true, true).is_some(),
                accepted,
                "{body}"
            );
        }
    }

    #[test]
    fn password_quotes_find_later_candidates_independently() {
        for rejected in [
            "password:\"Enter passcode\";\n",
            "password:\"unterminated\n",
            "password:'unterminated\\\n",
        ] {
            let body = format!("{rejected}password:\"Ab12\\\"Cd34\";");
            assert_eq!(password_match_for_test(&body, true, false), None, "{body}");
            assert_eq!(
                password_match_for_test(&body, true, true).as_deref(),
                Some(r#"password:"Ab12\"Cd34""#),
                "{body}"
            );
        }
        let body = "password:\"unterminated\npassword:\"Ef56Gh78\";";
        assert_eq!(password_match_for_test(body, true, false), None);
        assert_eq!(
            password_match_for_test(body, true, true).as_deref(),
            Some(r#"password:"Ef56Gh78""#)
        );
        let body = r#"password:"Ab12\"Cd34";password:"Ef56Gh78""#;
        assert_eq!(
            password_match_for_test(body, true, false).as_deref(),
            Some(r#"password:"Ef56Gh78""#)
        );
        assert_eq!(
            password_match_for_test(body, true, true).as_deref(),
            Some(r#"password:"Ab12\"Cd34""#)
        );
    }

    #[test]
    fn password_quotes_do_not_invent_closing_delimiters() {
        for body in [
            "password:\"Ab12Cd34",
            "password:'Ab12Cd34\\",
            r#"password:"Ab1\"Cd2"#,
        ] {
            assert_eq!(password_match_for_test(body, true, false), None);
            assert_eq!(password_match_for_test(body, true, true), None);
        }
        // A legacy accepted prefix in malformed input is retained verbatim.
        let body = r#"password:"Ab12Cd34\""#;
        assert_eq!(password_quoted_end(body, 9), None);
        assert_eq!(
            password_match_for_test(body, true, false).as_deref(),
            Some(body)
        );
        assert_eq!(
            password_match_for_test(body, true, true).as_deref(),
            Some(body)
        );
    }

    #[test]
    fn password_quotes_leave_unquoted_behavior_unchanged() {
        for script in [false, true] {
            for body in [
                "db_password=Rj62Zk91Mn",
                "password=Ab12Cd3",
                "password=state.passcode",
                "password=!0;password=Ab12Cd34",
                "password=f(Ab12Cd34)",
                "password=Enter passcode;pwd=Ef56Gh78",
            ] {
                assert_eq!(
                    password_match_for_test(body, script, true),
                    password_match_for_test(body, script, false),
                    "{body}, script={script}"
                );
            }
        }
    }

    #[test]
    fn password_quotes_keep_ui_shaped_values_and_one_finding() {
        for value in ["#login-pw", "login_form_2", "string(64)"] {
            for context in ["labels", "credentials"] {
                let body =
                    format!(r#"const {context}={{password:"{value}"}};password:"Ef56Gh78";"#);
                let expected = format!(r#"password:"{value}""#);
                assert_eq!(
                    password_match_for_test(&body, true, false),
                    Some(expected.clone())
                );
                assert_eq!(password_match_for_test(&body, true, true), Some(expected));
            }
        }
    }

    #[test]
    fn password_quotes_handle_many_malformed_heads_and_large_values() {
        let body = format!(
            "{}password:\"Ab12\\\"Cd34\"",
            "password:\"unterminated\n".repeat(10_000)
        );
        assert_eq!(
            password_match_for_test(&body, true, true).as_deref(),
            Some(r#"password:"Ab12\"Cd34""#)
        );
        let body = format!(
            "{}password:'Ab12\\'Cd34'",
            "pwd:\"Enter passcode\npwd:'Enter passcode\n".repeat(10_000)
        );
        assert_eq!(
            password_match_for_test(&body, true, true).as_deref(),
            Some("password:'Ab12\\'Cd34'")
        );
        let body = format!(r#"password:"Ab12\"{}""#, "🔐".repeat(64 * 1024));
        assert_eq!(password_match_for_test(&body, true, false), None);
        assert_eq!(password_match_for_test(&body, true, true), Some(body));
    }

    #[test]
    fn password_quotes_use_exact_raw_evidence_and_accepted_body_location() {
        let evidence = r#"password:"Ab12\"Cd34""#;
        let body =
            format!("🔐 introductory text\nconst cfg={{{evidence}}};\npassword:\"Ef56Gh78\";");
        let mut record = make_record(vec![], vec![("x-copy", evidence)], &body, 200);
        record.response.as_mut().unwrap().content_type = Some("application/javascript".into());
        let findings = scan_transaction(&record, &ScannerConfig::default());
        let passwords: Vec<_> = findings
            .iter()
            .filter(|f| f.title == "Password detected in response")
            .collect();
        assert_eq!(passwords.len(), 2);
        assert_eq!(passwords[1].evidence, r#"password:"Ef56Gh78""#);
        assert_eq!(passwords[0].evidence, evidence);
        assert_eq!(passwords[0].severity, Severity::High);
        assert_eq!(passwords[0].category, "disclosure");
        assert_eq!(
            passwords[0].location,
            Some(location_for_line(&record, "response", 5))
        );
    }

    #[test]
    fn password_quotes_preserve_display_truncation_and_provider_findings() {
        let raw = format!(r#"password:"Ab12\"{}""#, "🔐".repeat(30));
        let body = format!("{raw};const token='{}';", github_token("Ab12Cd"));
        let mut record = make_record(vec![], vec![], &body, 200);
        record.response.as_mut().unwrap().content_type = Some("application/javascript".into());
        let findings = scan_transaction(&record, &ScannerConfig::default());
        let passwords: Vec<_> = findings
            .iter()
            .filter(|f| f.title == "Password detected in response")
            .collect();
        assert_eq!(passwords.len(), 1);
        assert_eq!(passwords[0].evidence, truncate_evidence(&raw, 80));
        assert!(passwords[0].evidence.ends_with("..."));
        assert_eq!(
            findings
                .iter()
                .filter(
                    |f| f.title == "GitHub Personal Access Token detected in response"
                        && f.severity == Severity::High
                )
                .count(),
            1
        );
    }

    #[test]
    fn card_rule_ignores_uuid_heads_and_scripts() {
        let visa = |path: &str, content_type: &str, body: &str| {
            titles_for(path, content_type, body)
                .iter()
                .any(|title| title.contains("Possible Visa card number"))
        };

        assert!(visa(
            "/pay",
            "application/json",
            r#"{"card_number":"4929123456789015"}"#
        ));
        assert!(!visa(
            "/pay",
            "application/json",
            r#"{"card_id":"49291234-5678-9015-1234-123456789abc"}"#
        ));
        assert!(!visa(
            "/checkout.js",
            "application/javascript",
            r#"var card_number="4929123456789015";"#
        ));
    }

    #[test]
    fn facebook_token_rule_needs_mixed_cases_and_digits() {
        let token = |tail: &str| {
            let body = format!(r#"{{"token":"EAAC{}"}}"#, tail.repeat(13));
            titles_for("/api", "application/json", &body)
                .iter()
                .any(|title| title.contains("Facebook Page Access Token"))
        };

        assert!(token("Ab1cD2eF"));
        assert!(!token("abcdEFGH"), "a run of letters is a minified name");
    }

    #[test]
    fn private_key_rule_needs_key_material_after_the_header() {
        let header = concat!("-----BEGIN RSA ", "PRIVATE KEY-----");
        let key = |body: String| {
            titles_for("/static/app.js", "application/javascript", &body)
                .iter()
                .any(|title| title.starts_with("Private Key"))
        };

        assert!(key(format!("{header}\n{}", "MIIEowIBAAKCAQEA".repeat(4))));
        assert!(
            !key(format!(r#"const H="{header}";"#)),
            "a PEM parser's constant"
        );
    }

    #[test]
    fn session_token_rule_ignores_short_numbers() {
        let reported = |sid: &str| {
            let cookie = format!("sid={sid}");
            let mut record = make_record(
                vec![("cookie", cookie.as_str())],
                vec![("content-type", "text/html")],
                "",
                200,
            );
            record.path = format!("/collect?sid={sid}");
            scan_transaction(&record, &ScannerConfig::default())
                .iter()
                .any(|finding| finding.title.starts_with("Session/token parameter"))
        };

        assert!(!reported("1760000000"), "a session start time");
        assert!(reported("Zm9vYmFyYmF6cXV4MTIz"));
    }

    #[test]
    fn cache_control_check_skips_what_a_page_loads_with_its_cookies() {
        let missing = |dest: &str, content_type: &str| {
            let mut record = make_record(
                vec![("cookie", "session=abc123"), ("sec-fetch-dest", dest)],
                vec![MODIFIED],
                "x",
                200,
            );
            if let Some(response) = &mut record.response {
                response.content_type = Some(content_type.into());
            }
            scan_transaction(&record, &ScannerConfig::default())
                .iter()
                .any(|finding| {
                    finding.title
                        == "Missing Cache-Control with session or authorization indicators"
                })
        };

        assert!(missing("empty", "application/json"));
        assert!(!missing("image", "image/png"));
        assert!(!missing("script", "application/javascript"));
    }

    #[test]
    fn cookie_flags_ignore_an_analytics_service_cookie() {
        let record = make_record(
            vec![],
            vec![("set-cookie", "everest_session_v2=abc123; Path=/")],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());

        assert!(
            !findings.iter().any(|finding| finding.category == "cookie"),
            "the map names this cookie as Adobe Advertising's"
        );
    }

    #[test]
    fn the_settings_of_an_app_without_a_value_are_a_template() {
        for (path, body, counts) in [
            ("/.env", "APP_KEY=\nDB_PASSWORD=\n", false),
            ("/.env", "APP_KEY=\nDB_PASSWORD=\"\"\n", false),
            ("/.env.example", "APP_KEY=\nDB_PASSWORD=secret\n", false),
            ("/shop/env.txt", "APP_KEY=\nDB_PASSWORD='x'\n", true),
            ("/shop/env", "# Shop\n\nAPP_KEY=x\n", true),
            // SOPS encrypts each value, or those that it was told to.
            (
                "/secrets.enc.env",
                "DB_PASSWORD=ENC[AES256_GCM,data:8f2k,iv:3bT7,tag:x9mZ,type:str]\nsops_version=3.9.0\n",
                false,
            ),
            (
                "/secrets.enc.env",
                "DB_PASSWORD=ENC[AES256_GCM,data:8f2k,iv:3bT7,tag:x9mZ,type:str]\nAPP_KEY=x\n",
                true,
            ),
            // A page that tells how to fill one in.
            (
                "/raw/README.md",
                "# Garden\n\nFill in `.env`:\n\nAPP_KEY=\nAPP_URL=http://localhost\n",
                false,
            ),
        ] {
            let mut record = make_record(vec![], vec![("content-type", "text/plain")], body, 200);
            record.path = path.into();
            let found = scan_transaction(&record, &ScannerConfig::default());
            let listed = found
                .iter()
                .any(|it| it.title == ".env file exposed" && it.severity == Severity::High);
            assert_eq!(listed, counts, "{path} {body}");
        }
    }

    // The finding said only that something was there.
    #[test]
    fn an_exposed_page_is_shown_by_its_own_words() {
        for (path, kind, body, title, evidence) in [
            (
                "/actuator",
                "application/json",
                r#"{"_links":{"self":{"href":"https://example.com/actuator","templated":false},"env":{"href":"https://example.com/actuator/env","templated":false}}}"#,
                "Spring Boot Actuator exposed",
                r#""_links":{"self":{"href":"https://example.com/actuator""#,
            ),
            (
                "/.env",
                "text/plain",
                "APP_NAME=Shop\nDB_PASSWORD=x\n",
                ".env file exposed",
                "DB_PASSWORD=",
            ),
        ] {
            let scan = |path: &str| {
                let mut record = make_record(vec![], vec![("content-type", kind)], body, 200);
                record.path = path.into();
                scan_transaction(&record, &ScannerConfig::default())
                    .into_iter()
                    .find(|finding| finding.title == title)
                    .unwrap_or_else(|| panic!("{title}"))
            };
            let finding = scan(path);
            assert_eq!(finding.evidence, evidence);
            assert!(finding.detail.starts_with("Found "), "{}", finding.detail);
            // Two services behind one host are two findings, as before.
            assert_ne!(
                finding_dedup_key(&finding),
                finding_dedup_key(&scan(&format!("/shop{path}")))
            );
        }
    }

    // Only `/actuator` itself was found. The server chooses its path, so
    // `/shop/manage/env` is told by its answer.
    #[test]
    fn actuator_endpoints_are_told_by_their_answers() {
        let scan = |status: u16, kind: &str, body: &str| -> Vec<(String, Severity, String)> {
            let mut record = make_record(vec![], vec![("content-type", kind)], body, status);
            record.path = "/shop/manage/x".into();
            scan_transaction(&record, &ScannerConfig::default())
                .into_iter()
                .filter(|finding| finding.title.ends_with(" exposed"))
                .map(|finding| (finding.title, finding.severity, finding.evidence))
                .collect()
        };
        let json = "application/vnd.spring-boot.actuator.v3+json";
        let env = r#"{"activeProfiles":["prod"],"propertySources":[{"name":"server.ports","properties":{}}]}"#;
        for (endpoint, severity, body) in [
            ("env", Severity::High, env),
            (
                "env",
                Severity::High,
                "{\n  \"activeProfiles\" : [ ],\n  \"defaultProfiles\" : [ \"default\" ],\n  \"propertySources\" : [ ]\n}",
            ),
            (
                "env",
                Severity::High,
                r#"{"property":{"source":"systemEnvironment","value":"made-up"},"activeProfiles":["prod"]}"#,
            ),
            // As Spring Boot 3 gives it: each value is masked.
            (
                "env",
                Severity::Low,
                r#"{"activeProfiles":["prod"],"propertySources":[{"name":"systemEnvironment","properties":{"DB_PASSWORD":{"value":"******","origin":"System Environment Property \"DB_PASSWORD\""},"PORT":{ "value" : "******" }}}]}"#,
            ),
            (
                "env",
                Severity::High,
                r#"{"activeProfiles":["prod"],"propertySources":[{"name":"systemEnvironment","properties":{"DB_PASSWORD":{"value":"******"},"PORT":{"value":8080}}}]}"#,
            ),
            (
                "env",
                Severity::High,
                r#"{"activeProfiles":["prod"],"propertySources":[{"name":"systemEnvironment","properties":{"DB_PASSWORD":{"value":"******"},"DB_HOST":{"value":"db01"}}}]}"#,
            ),
            (
                "configprops",
                Severity::High,
                r#"{"contexts":{"shop":{"beans":{"a.b-c":{"prefix":"spring.mail","properties":{}}}}}}"#,
            ),
            (
                "beans",
                Severity::Medium,
                r#"{"contexts":{"shop":{"beans":{"orders":{"aliases":[],"scope":"singleton"}}}}}"#,
            ),
            (
                "mappings",
                Severity::Medium,
                r#"{"contexts":{"shop":{"mappings":{"dispatcherServlets":{}}}}}"#,
            ),
            (
                "threaddump",
                Severity::Medium,
                r#"{"threads":[{"threadName":"main","threadId":1}]}"#,
            ),
            (
                "loggers",
                Severity::Low,
                r#"{"levels":["OFF","INFO"],"loggers":{"ROOT":{"effectiveLevel":"INFO"}}}"#,
            ),
            (
                "health",
                Severity::Low,
                r#"{"status":"UP","components":{"db":{"status":"UP","details":{"database":"H2"}}}}"#,
            ),
        ] {
            let found = scan(200, json, body);
            assert_eq!(found.len(), 1, "{endpoint}: {found:?}");
            let (title, how_bad, evidence) = &found[0];
            assert_eq!(title, &format!("Spring Boot Actuator {endpoint} exposed"));
            assert_eq!(how_bad, &severity, "{endpoint}");
            assert!(!evidence.is_empty(), "{endpoint}");
            assert!(body.contains(evidence.trim_end_matches("...")), "{evidence}");
        }
        let index = r#"{"_links":{"self":{"href":"https://example.com/shop/manage","templated":false},"health-path":{"href":"https://example.com/shop/manage/health/{*path}","templated":true},"info":{"href":"https://example.com/shop/manage/info","templated":false},"loggers":{"href":"https://example.com/shop/manage/loggers","templated":false}}}"#;
        let found = scan(200, json, index);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "Spring Boot Actuator exposed");
        let index = index.replace("/shop/manage", "/actuator");
        assert_eq!(scan(200, json, &index).len(), 1, "named once");
        // By default it has these two alone, which say nothing.
        for at in ["/shop/manage", "/actuator"] {
            let index = format!(
                r#"{{"_links":{{"self":{{"href":"https://example.com{at}","templated":false}},"health":{{"href":"https://example.com{at}/health","templated":false}},"health-path":{{"href":"https://example.com{at}/health/{{*path}}","templated":true}},"info":{{"href":"https://example.com{at}/info","templated":false}}}}}}"#
            );
            assert_eq!(scan(200, json, &index), [], "{at}");
            // One of the app's own, whatever it is called.
            for own in ["featureFlags", "log4j2", "shop.jobs"] {
                let index = index.replace("\"info\":", &format!("\"{own}\":"));
                assert_eq!(scan(200, json, &index).len(), 1, "{own}");
            }
        }

        let mut headers = http::HeaderMap::new();
        let kind = http::header::CONTENT_TYPE;
        headers.insert(kind, "application/octet-stream".parse().unwrap());
        let dump = b"JAVA PROFILE 1.0.2\0\0\0\0\x08\0\0\x01\x9a\xff\xfe\x01";
        let mut record = make_record(vec![], vec![], "", 200);
        record.response = Some(MessageRecord::from_headers_and_body(&headers, dump, 1024));
        let found = scan_transaction(&record, &ScannerConfig::default());
        let dump = found
            .iter()
            .find(|finding| finding.title == "Java heap dump exposed")
            .unwrap_or_else(|| panic!("{found:?}"));
        assert_eq!(dump.severity, Severity::High);

        for (status, kind, body) in [
            (404, json, env),
            (503, json, index.as_str()),
            (200, "text/html", env),
            (200, "application/javascript", env),
            (200, json, r#"{"status":"UP"}"#),
            (
                200,
                json,
                r#"{"status":"UP","groups":["liveness","readiness"]}"#,
            ),
            // A page that quotes one, its schema, and answers that are like one.
            (
                200,
                json,
                r#"{"text":"{\"activeProfiles\":[],\"propertySources\":[]}"}"#,
            ),
            (
                200,
                json,
                r#"{"activeProfiles":{"type":"array"},"propertySources":{"type":"array"}}"#,
            ),
            (
                200,
                json,
                r#"{"name":"shop","profiles":["prod"],"propertySources":[]}"#,
            ),
            (200, json, r#"{"levels":["easy","hard"],"scores":{}}"#),
            (200, json, r#"{"contexts":{"shop":{"title":"Orders"}}}"#),
            (200, json, r#"{"threads":[{"id":1,"title":"Hello"}]}"#),
            (200, json, r#"{"status":"UP","details":{"count":3}}"#),
            (
                200,
                json,
                r#"{"_links":{"self":{"href":"https://example.com/api","templated":false},"orders":{"href":"https://example.com/api/orders","templated":false}}}"#,
            ),
        ] {
            assert_eq!(scan(status, kind, body), vec![], "{status} {kind} {body}");
        }
    }

    #[test]
    fn exposures_the_map_names_are_findings() {
        let git = "[core]\n\trepositoryformatversion = 0\n\tbare = false\n";
        let found = titles_for("/.git/config", "text/plain", git);
        assert!(found.contains(&"Git repository exposed".to_string()));
        assert!(
            !titles_for("/docs/setup", "text/html", &format!("<pre>{git}</pre>"))
                .iter()
                .any(|title| title == "Git repository exposed"),
            "a page quoting the file is not the file"
        );
        // Each file of it is open for the same reason.
        let open = |path: &str, body: &str| {
            let mut record = make_record(vec![], vec![("content-type", "text/plain")], body, 200);
            record.path = path.to_string();
            findings_for_rule(&record, "info")
        };
        let both = [
            open("/.git/config", git),
            open("/.git/HEAD", "ref: refs/heads/main\n"),
        ];
        assert_eq!(distinct_findings(both.concat()).len(), 1);

        let record = make_record(
            vec![],
            vec![
                ("x-upstream", "app-07.internal"),
                (
                    "set-cookie",
                    "BIGipServerpool_web=1677787402.20480.0000; Path=/",
                ),
            ],
            "",
            200,
        );
        let findings = scan_transaction(&record, &ScannerConfig::default());
        let finding = |title: &str| {
            findings
                .iter()
                .find(|finding| finding.title == title)
                .unwrap_or_else(|| panic!("{title}"))
        };
        assert_eq!(
            finding("Backend host header exposed").evidence,
            "x-upstream"
        );
        assert_eq!(
            finding("Backend address in a BIG-IP cookie").evidence,
            "Set-Cookie: BIGipServerpool_web"
        );
        assert!(
            !findings.iter().any(|finding| finding.category == "cookie"),
            "a load balancer's cookie is not a session token"
        );
    }

    fn findings_for_rule(record: &TransactionRecord, rule_id: &str) -> Vec<ScannerFinding> {
        let mut config = ScannerConfig::default();
        for &(id, _) in BUILTIN_RULES {
            config.rules.insert(id.to_string(), id == rule_id);
        }
        scan_transaction(record, &config)
    }

    #[test]
    fn comment_keywords_require_word_boundaries_in_html() {
        for comment in [
            "tokenization component",
            "secretary contact section",
            "internalization notes",
            "debugger display label",
            "TODO: update product badge",
            "FIXME: repair author biography",
        ] {
            let body = format!("<html><!-- {comment} --></html>");
            let record = make_record(vec![], vec![], &body, 200);
            assert!(findings_for_rule(&record, "info").is_empty(), "{comment}");
        }
        for comment in [
            "TODO: remove admin password check",
            "internal: /admin/recovery",
            "api_key: Ab19Cd28Ef37Gh46Ij55",
            "FIXME: auth bypass remains enabled",
            "token = Ab19Cd28Ef37Gh46Ij55",
            "access_token = Ab19Cd28Ef37Gh46Ij55",
            "client_secret = Ab19Cd28Ef37Gh46Ij55",
            "db_password = Ab19Cd28Ef37Gh46Ij55",
            "credentials for recovery",
            "TODO: verify authorization rules",
            "TODO: remove before production",
        ] {
            let body = format!("<html><!-- {comment} --></html>");
            let record = make_record(vec![], vec![], &body, 200);
            let found = findings_for_rule(&record, "info");
            assert!(
                found
                    .iter()
                    .any(|finding| finding.title.starts_with("HTML comment contains")),
                "{comment}"
            );
        }
    }

    #[test]
    fn html_comment_markers_in_non_html_content_are_not_comments() {
        for content_type in [
            "application/javascript",
            "text/css",
            "application/json",
            "text/plain",
            "application/json; profile=\"text/html\"",
        ] {
            let mut record = make_record(
                vec![],
                vec![("content-type", content_type)],
                r#"const template = "<!-- password field -->";"#,
                200,
            );
            record.response.as_mut().unwrap().content_type = Some(content_type.into());
            assert!(
                findings_for_rule(&record, "info").is_empty(),
                "{content_type}"
            );
        }
    }

    #[test]
    fn html_comments_follow_mime_essence_before_path_or_parameters() {
        for content_type in [
            "text/html",
            "application/xhtml+xml",
            "text/html; note=\"javascript\"",
        ] {
            let mut record = make_record(
                vec![],
                vec![("content-type", content_type)],
                "<html><!-- credentials for recovery --></html>",
                200,
            );
            record.path = "/bundle.js".into();
            let findings = findings_for_rule(&record, "info");
            assert!(
                findings
                    .iter()
                    .any(|finding| finding.title.starts_with("HTML comment contains")),
                "{content_type}"
            );
        }
    }

    #[test]
    fn basic_auth_challenge_requires_an_actual_scheme_not_parameter_copy() {
        for challenge in [
            r#"Digest realm="basic account", nonce="abc123""#,
            r#"Bearer error_description="basic authentication is disabled""#,
            r#"Digest realm="member, Basic account", nonce="abc123""#,
            r#"Digest realm="member\", Basic account", nonce="abc123""#,
            r#"Digest realm="member", basic=enabled"#,
            r#"Digest realm="member", basic = enabled"#,
            "Digest realm=member, basic\t=enabled",
            r#"NotBasic realm="member""#,
        ] {
            let mut record = make_record(vec![], vec![("www-authenticate", challenge)], "", 401);
            record.scheme = "http".into();
            assert!(findings_for_rule(&record, "auth").is_empty(), "{challenge}");
        }
        for challenge in [
            r#"Basic realm="member""#,
            r#"bAsIc realm="member""#,
            "Basic\trealm=member",
            r#"Digest realm="member\\", Basic realm="fallback""#,
            r#"Digest realm="member, account", nonce="abc123", Basic realm="fallback""#,
        ] {
            let mut record = make_record(vec![], vec![("www-authenticate", challenge)], "", 401);
            record.scheme = "http".into();
            assert!(
                findings_for_rule(&record, "auth")
                    .iter()
                    .any(|finding| finding.title == "Server requests Basic auth over HTTP"),
                "{challenge}"
            );
        }
    }

    #[test]
    fn basic_auth_challenge_checks_multiple_fields_and_transport() {
        let mut record = make_record(
            vec![],
            vec![
                ("www-authenticate", r#"Bearer realm="member""#),
                ("www-authenticate", r#"Basic realm="fallback""#),
            ],
            "",
            401,
        );
        assert!(
            findings_for_rule(&record, "auth").is_empty(),
            "HTTPS is not cleartext"
        );
        record.scheme = "http".into();
        let findings = findings_for_rule(&record, "auth");
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].title, "Server requests Basic auth over HTTP");
        assert!(findings[0].evidence.contains("fallback"));
    }

    #[test]
    fn cache_public_requires_exact_directives_and_honors_restrictions() {
        for cache_control in [
            "x-public-cache=enabled, max-age=60",
            "private=\"x-public-id\", max-age=60",
            "public, no-store",
            "public, private",
            "public=false, max-age=60",
        ] {
            let record = make_record(
                vec![("cookie", "session=Ab19Cd28Ef37Gh46")],
                vec![("cache-control", cache_control)],
                r#"{"private":true}"#,
                200,
            );
            assert!(
                findings_for_rule(&record, "misconfig").is_empty(),
                "{cache_control}"
            );
        }
        for cache_control in [
            "public, max-age=60",
            "PUBLIC, MAX-AGE=60",
            "public, x-no-store=disabled",
            "public, private=\"x-no-store, x-public-id\"",
        ] {
            let record = make_record(
                vec![("cookie", "session=Ab19Cd28Ef37Gh46")],
                vec![("cache-control", cache_control)],
                r#"{"private":true}"#,
                200,
            );
            assert!(
                findings_for_rule(&record, "misconfig")
                    .iter()
                    .any(|finding| finding.title
                        == "Cache-Control: public with session or authorization indicators"),
                "{cache_control}"
            );
        }
        let record = make_record(
            vec![("cookie", "session=Ab19Cd28Ef37Gh46")],
            vec![("cache-control", "public"), ("cache-control", "no-store")],
            r#"{"private":true}"#,
            200,
        );
        assert!(
            findings_for_rule(&record, "misconfig").is_empty(),
            "multiple Cache-Control fields share restrictions"
        );
    }

    #[test]
    fn cache_auth_context_excludes_empty_and_known_analytics_cookies() {
        for cookie in [
            "session=",
            "session=null",
            "session=\"\"",
            "everest_session_v2=Ab19Cd28Ef37Gh46",
        ] {
            let record = make_record(
                vec![("cookie", cookie)],
                vec![MODIFIED],
                r#"{"ok":true}"#,
                200,
            );
            assert!(
                findings_for_rule(&record, "misconfig").is_empty(),
                "{cookie}"
            );
            let record = make_record(
                vec![],
                vec![("set-cookie", cookie), MODIFIED],
                r#"{"ok":true}"#,
                200,
            );
            assert!(
                findings_for_rule(&record, "misconfig").is_empty(),
                "Set-Cookie: {cookie}"
            );
        }
        for cookie in [
            "session=Ab19Cd28Ef37Gh46",
            "session=Ab19Cd28Ef37Gh46; everest_session_v2=Ab19Cd28Ef37Gh46",
        ] {
            let record = make_record(
                vec![("cookie", cookie)],
                vec![MODIFIED],
                r#"{"private":true}"#,
                200,
            );
            assert!(
                findings_for_rule(&record, "misconfig")
                    .iter()
                    .any(|finding| finding.title
                        == "Missing Cache-Control with session or authorization indicators"),
                "{cookie}"
            );
        }
    }
    #[test]
    fn mixed_cookie_and_cache_fields_keep_real_auth_context() {
        let record = make_record(
            vec![],
            vec![
                ("set-cookie", "everest_session_v2=Ab19Cd28Ef37Gh46"),
                ("set-cookie", "session=Ab19Cd28Ef37Gh46"),
                MODIFIED,
            ],
            r#"{"private":true}"#,
            200,
        );
        assert!(findings_for_rule(&record, "misconfig")
            .iter()
            .any(|finding| finding.title
                == "Missing Cache-Control with session or authorization indicators"));
        let record = make_record(
            vec![("cookie", "session=Ab19Cd28Ef37Gh46")],
            vec![("cache-control", "public"), ("cache-control", "private")],
            r#"{"private":true}"#,
            200,
        );
        assert!(findings_for_rule(&record, "misconfig").is_empty());
    }

    fn csp_titles(headers: Vec<(&str, &str)>) -> Vec<String> {
        let record = make_record(vec![], headers, "<html></html>", 200);
        findings_for_rule(&record, "misconfig")
            .into_iter()
            .map(|finding| finding.title)
            .collect()
    }

    #[test]
    fn csp_evidence_selects_unsafe_attribute_after_protected_script_prefix() {
        for protection in [
            "'nonce-Zml4dHVyZQ=='",
            "'sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='",
        ] {
            let policy = format!(
                "default-src 'self' https://example.com/default-source-padding-to-keep-the-operative-script-directive-after-the-truncation-boundary; script-src 'self' 'unsafe-inline' {protection}; script-src-attr 'unsafe-inline'; style-src 'self' 'unsafe-inline'"
            );
            assert!(policy.find("script-src-attr").unwrap() > 120);
            let record = make_record(
                vec![],
                vec![("content-security-policy", &policy)],
                "<html><button onclick=\"void 0\">Example</button></html>",
                200,
            );
            let findings = findings_for_rule(&record, "misconfig");
            assert_eq!(findings.len(), 1);
            assert_eq!(findings[0].title, "CSP allows unsafe-inline");
            assert_eq!(findings[0].severity, Severity::Info);
            assert_eq!(findings[0].evidence, "script-src-attr 'unsafe-inline'");
            assert_eq!(
                findings[0].location,
                Some(FindingLocation {
                    side: "response".into(),
                    section: "header".into(),
                    line: Some(2),
                })
            );
            let restricted =
                policy.replace("script-src-attr 'unsafe-inline'", "script-src-attr 'none'");
            assert!(csp_titles(vec![("content-security-policy", &restricted)]).is_empty());
        }
    }

    #[test]
    fn csp_evidence_targets_enforced_header_despite_identical_decoys() {
        let directive = "ScRiPt-SrC-AtTr\t'UNSAFE-INLINE'";
        let record = make_record(
            vec![("x-example-copy", directive)],
            vec![
                ("x-example-copy", directive),
                ("Content-Security-Policy-Report-Only", directive),
                ("Content-Security-Policy", "img-src 'none'"),
                ("Content-Security-Policy", directive),
            ],
            directive,
            200,
        );
        let findings = findings_for_rule(&record, "misconfig");
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].evidence, directive);
        let location = findings[0].location.as_ref().unwrap();
        assert_eq!(location.side, "response");
        assert_eq!(location.section, "header");
        assert_eq!(location.line, Some(5));
        assert_eq!(
            raw_response_text_for_finding(&record)
                .unwrap()
                .lines()
                .nth(location.line.unwrap() - 1)
                .unwrap(),
            format!("Content-Security-Policy: {directive}")
        );
    }

    #[test]
    fn csp_evidence_preserves_first_duplicate_and_effective_fallback() {
        for (policy, expected) in [
            (
                "default-src 'unsafe-inline'; default-src 'none'",
                "default-src 'unsafe-inline'",
            ),
            (
                "script-src 'unsafe-inline'; script-src 'none'",
                "script-src 'unsafe-inline'",
            ),
            (
                "script-src-elem 'unsafe-inline'; script-src-elem 'none'",
                "script-src-elem 'unsafe-inline'",
            ),
            (
                "script-src-attr 'unsafe-inline'; script-src-attr 'none'",
                "script-src-attr 'unsafe-inline'",
            ),
            (
                "default-src 'unsafe-inline'; script-src-elem 'none'",
                "default-src 'unsafe-inline'",
            ),
            (
                "script-src 'unsafe-inline'; script-src-elem 'nonce-Zml4dHVyZQ=='",
                "script-src 'unsafe-inline'",
            ),
            (
                "script-src\u{a0}'none'; script-src 'unsafe-inline'",
                "script-src 'unsafe-inline'",
            ),
            (
                "script-src-attr; script-src-attr 'unsafe-inline'; script-src-elem 'unsafe-inline'",
                "script-src-elem 'unsafe-inline'",
            ),
        ] {
            let record = make_record(vec![], vec![("content-security-policy", policy)], "", 200);
            let findings = findings_for_rule(&record, "misconfig");
            assert_eq!(findings.len(), 1, "{policy}");
            assert_eq!(findings[0].evidence, expected, "{policy}");
        }
    }

    #[test]
    fn csp_evidence_uses_context_allowed_across_all_enforced_policies() {
        let element = "script-src-elem 'unsafe-inline'";
        let attribute = "script-src-elem 'none'; script-src-attr 'unsafe-inline'";
        let combined = format!("{element}, {attribute}");
        for (headers, line) in [
            (
                vec![
                    ("content-security-policy", element),
                    ("content-security-policy", attribute),
                ],
                3,
            ),
            (vec![("content-security-policy", combined.as_str())], 2),
        ] {
            let record = make_record(vec![], headers, "", 200);
            let findings = findings_for_rule(&record, "misconfig");
            assert_eq!(findings.len(), 1);
            assert_eq!(findings[0].evidence, "script-src-attr 'unsafe-inline'");
            assert_eq!(findings[0].location.as_ref().unwrap().line, Some(line));
        }
        let restricted_element = "script-src-elem 'unsafe-inline'; script-src-attr 'none'";
        let blocked = format!("{restricted_element}, {attribute}");
        for headers in [
            vec![
                ("content-security-policy", restricted_element),
                ("content-security-policy", attribute),
            ],
            vec![("content-security-policy", blocked.as_str())],
        ] {
            assert!(csp_titles(headers).is_empty());
        }
    }

    #[test]
    fn csp_eval_evidence_uses_script_or_default_instead_of_element_decoy() {
        for directive in ["script-src", "default-src"] {
            let policy = format!(
                "script-src-elem 'unsafe-eval'; script-src-attr 'none'; {directive} 'nonce-Zml4dHVyZQ==' 'unsafe-eval'"
            );
            let record = make_record(vec![], vec![("content-security-policy", &policy)], "", 200);
            let findings = findings_for_rule(&record, "misconfig");
            assert_eq!(findings.len(), 1);
            assert_eq!(findings[0].title, "CSP allows unsafe-eval");
            assert_eq!(
                findings[0].evidence,
                format!("{directive} 'nonce-Zml4dHVyZQ==' 'unsafe-eval'")
            );
        }
    }

    #[test]
    fn csp_evidence_bounds_long_directives_without_hiding_unsafe_keyword() {
        let policy = format!(
            "SCRIPT-SRC https://example.com/{} 'UNSAFE-INLINE' 'UNSAFE-EVAL'",
            "x".repeat(160)
        );
        let record = make_record(
            vec![],
            vec![
                ("content-security-policy-report-only", &policy),
                ("content-security-policy", &policy),
            ],
            "",
            200,
        );
        let findings = findings_for_rule(&record, "misconfig");
        assert_eq!(findings.len(), 2);
        for (finding, keyword) in findings.iter().zip(["'UNSAFE-INLINE'", "'UNSAFE-EVAL'"]) {
            assert_eq!(finding.evidence, format!("SCRIPT-SRC ... {keyword}"));
            assert!(finding.evidence.len() <= 120);
            assert_eq!(finding.location.as_ref().unwrap().line, Some(3));
        }
        for length in [120, 121] {
            let prefix = "script-src https://example.com/";
            let suffix = " 'unsafe-inline'";
            let policy = format!(
                "{prefix}{}{suffix}",
                "x".repeat(length - prefix.len() - suffix.len())
            );
            assert_eq!(policy.len(), length);
            let record = make_record(vec![], vec![("content-security-policy", &policy)], "", 200);
            let findings = findings_for_rule(&record, "misconfig");
            assert_eq!(findings.len(), 1);
            let expected = if length == 120 {
                policy.as_str()
            } else {
                "script-src ... 'unsafe-inline'"
            };
            assert_eq!(findings[0].evidence, expected);
            assert!(findings[0].evidence.len() <= 120);
        }
    }

    #[test]
    fn csp_evidence_keeps_host_dedup_and_rescan_first_record() {
        let first = make_record(
            vec![],
            vec![("content-security-policy", "script-src-attr 'unsafe-inline'")],
            "",
            200,
        );
        let mut later = make_record(
            vec![],
            vec![("content-security-policy", "script-src 'unsafe-inline'")],
            "",
            200,
        );
        later.path = "/another".into();
        let first_finding = findings_for_rule(&first, "misconfig").remove(0);
        let later_finding = findings_for_rule(&later, "misconfig").remove(0);
        assert_ne!(first_finding.evidence, later_finding.evidence);
        assert_eq!(
            finding_dedup_key(&first_finding),
            finding_dedup_key(&later_finding)
        );
        let mut legacy_preview = first_finding.clone();
        legacy_preview.evidence = "default-src 'self'; script-src 'nonce-Zml4dHVyZQ=='...".into();
        assert_eq!(
            finding_dedup_key(&legacy_preview),
            finding_dedup_key(&first_finding)
        );
        let mut config = ScannerConfig::default();
        for &(id, _) in BUILTIN_RULES {
            config.rules.insert(id.into(), id == "misconfig");
        }
        let mut rescan = Rescan::new(config);
        rescan.scan(&first);
        rescan.scan(&later);
        let (findings, scanned) = rescan.finish();
        assert_eq!(scanned.len(), 2);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].record_id, first.id);
        assert_eq!(findings[0].evidence, first_finding.evidence);
        assert_eq!(findings[0].location, first_finding.location);
    }

    #[test]
    fn csp_eval_uses_script_default_fallback_not_element_or_attribute() {
        for policy in [
            "script-src 'self'; script-src-elem 'unsafe-eval'",
            "default-src 'self'; script-src-attr 'unsafe-eval'",
            "script-src-elem 'unsafe-eval'",
        ] {
            assert!(
                !csp_titles(vec![("content-security-policy", policy)])
                    .contains(&"CSP allows unsafe-eval".into()),
                "{policy}"
            );
        }
        for policy in [
            "script-src 'unsafe-eval'; script-src-elem 'none'",
            "default-src 'unsafe-eval'; script-src-attr 'none'",
            "script-src 'unsafe-eval'; default-src 'none'",
        ] {
            assert!(
                csp_titles(vec![("content-security-policy", policy)])
                    .contains(&"CSP allows unsafe-eval".into()),
                "{policy}"
            );
        }
    }

    #[test]
    fn csp_inline_uses_only_effective_element_and_attribute_sources() {
        for policy in [
            "script-src 'unsafe-inline'; script-src-elem 'self'; script-src-attr 'none'",
            "default-src 'unsafe-inline'; script-src-elem 'self'; script-src-attr 'none'",
        ] {
            assert!(
                csp_titles(vec![("content-security-policy", policy)]).is_empty(),
                "{policy}"
            );
        }
        for policy in [
            "script-src 'unsafe-inline'; script-src-elem 'self'",
            "default-src 'unsafe-inline'; script-src-attr 'none'",
            "script-src-elem 'unsafe-inline'; script-src-attr 'none'",
            "script-src-elem 'none'; script-src-attr 'unsafe-inline'",
            "script-src 'nonce-abc123'; script-src-attr 'unsafe-inline'",
        ] {
            assert!(
                csp_titles(vec![("content-security-policy", policy)])
                    .contains(&"CSP allows unsafe-inline".into()),
                "{policy}"
            );
        }
    }

    #[test]
    fn csp_first_duplicate_directive_wins_in_both_orders() {
        for directive in [
            "default-src",
            "script-src",
            "script-src-elem",
            "script-src-attr",
        ] {
            let safe_first =
                format!("{directive} 'none'; {directive} 'unsafe-inline' 'unsafe-eval'");
            assert!(
                csp_titles(vec![("content-security-policy", &safe_first)]).is_empty(),
                "{safe_first}"
            );
            let empty_first = format!("{directive}; {directive} 'unsafe-inline' 'unsafe-eval'");
            assert!(
                csp_titles(vec![("content-security-policy", &empty_first)]).is_empty(),
                "{empty_first}"
            );
            let unsafe_first =
                format!("{directive} 'unsafe-inline' 'unsafe-eval'; {directive} 'none'");
            assert!(
                csp_titles(vec![("content-security-policy", &unsafe_first)])
                    .contains(&"CSP allows unsafe-inline".into()),
                "{unsafe_first}"
            );
        }
    }

    #[test]
    fn csp_intersects_multiple_enforced_headers_and_comma_policies() {
        let permissive = "script-src 'unsafe-inline' 'unsafe-eval'";
        let restrictive = "script-src 'none'";
        for headers in [
            vec![
                ("content-security-policy", permissive),
                ("content-security-policy", restrictive),
            ],
            vec![
                ("content-security-policy", restrictive),
                ("content-security-policy", permissive),
            ],
            vec![(
                "content-security-policy",
                "script-src 'unsafe-inline' 'unsafe-eval', script-src 'none'",
            )],
            vec![
                (
                    "content-security-policy",
                    "script-src-elem 'unsafe-inline'; script-src-attr 'none'",
                ),
                (
                    "content-security-policy",
                    "script-src-elem 'none'; script-src-attr 'unsafe-inline'",
                ),
            ],
        ] {
            assert!(csp_titles(headers.clone()).is_empty(), "{headers:?}");
        }
        for headers in [
            vec![
                ("content-security-policy", permissive),
                ("content-security-policy", permissive),
            ],
            vec![
                ("content-security-policy", permissive),
                ("content-security-policy", "img-src 'none'"),
            ],
            vec![
                ("content-security-policy", permissive),
                ("content-security-policy-report-only", restrictive),
            ],
        ] {
            let titles = csp_titles(headers.clone());
            assert!(
                titles.contains(&"CSP allows unsafe-inline".into()),
                "{headers:?}"
            );
            assert!(
                titles.contains(&"CSP allows unsafe-eval".into()),
                "{headers:?}"
            );
        }
        assert!(csp_titles(vec![("content-security-policy-report-only", permissive)]).is_empty());
    }

    #[test]
    fn csp_inline_overrides_require_valid_source_syntax() {
        for source in ["'nonce-abc123'", "'sha256-abc123'", "'strict-dynamic'"] {
            let policy = format!("script-src 'unsafe-inline' {source}");
            assert!(
                csp_titles(vec![("content-security-policy", &policy)]).is_empty(),
                "{policy}"
            );
        }
        for source in [
            "nonce-abc123",
            "'nonce-'",
            "'sha256-'",
            "'nonce-???'",
            "'nonce-abc==='",
            "'sha256-ab=c'",
        ] {
            let policy = format!("script-src 'unsafe-inline' {source}");
            assert!(
                csp_titles(vec![("content-security-policy", &policy)])
                    .contains(&"CSP allows unsafe-inline".into()),
                "{policy}"
            );
        }
        let policy = "script-src 'unsafe-inline'; script-src 'none'";
        assert!(csp_titles(vec![("content-security-policy", policy)])
            .contains(&"CSP allows unsafe-inline".into()));
    }

    #[test]
    fn comment_context_preserves_sniffed_html_and_metadata_xhtml() {
        let mut record = make_record(
            vec![],
            vec![],
            "<html><!-- internal route /admin --></html>",
            200,
        );
        record.response.as_mut().unwrap().content_type = None;
        assert!(findings_for_rule(&record, "info")
            .iter()
            .any(|finding| finding.title.starts_with("HTML comment contains")));
        record.response.as_mut().unwrap().content_type = Some("application/xhtml+xml".into());
        assert!(findings_for_rule(&record, "info")
            .iter()
            .any(|finding| finding.title.starts_with("HTML comment contains")));
        let record = make_record(
            vec![(
                "cookie",
                "everest_session_v2=Ab19Cd28Ef37Gh46; session=Ab19Cd28Ef37Gh46",
            )],
            vec![MODIFIED],
            r#"{"private":true}"#,
            200,
        );
        assert!(findings_for_rule(&record, "misconfig")
            .iter()
            .any(|finding| finding.title
                == "Missing Cache-Control with session or authorization indicators"));
    }

    #[test]
    fn refined_rules_keep_rescan_filtering_and_issue_deduplication() {
        let mut config = ScannerConfig::default();
        for &(id, _) in BUILTIN_RULES {
            config.rules.insert(id.to_string(), id == "auth");
        }
        let mut benign = make_record(
            vec![],
            vec![("www-authenticate", r#"Digest realm="basic account""#)],
            "",
            401,
        );
        benign.scheme = "http".into();
        let mut positive = make_record(
            vec![],
            vec![("www-authenticate", r#"Basic realm="member""#)],
            "",
            401,
        );
        positive.scheme = "http".into();
        let mut repeated = positive.clone();
        repeated.id = Uuid::new_v4();
        repeated.path = "/another".into();
        let mut rescan = Rescan::new(config);
        rescan.scan(&benign);
        rescan.scan(&positive);
        rescan.scan(&repeated);
        let (findings, scanned) = rescan.finish();
        assert_eq!(scanned.len(), 3);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].record_id, positive.id);
        assert_eq!(findings[0].title, "Server requests Basic auth over HTTP");
    }

    #[test]
    fn csp_empty_or_non_ascii_first_directives_follow_browser_parsing() {
        for directive in [
            "default-src",
            "script-src",
            "script-src-elem",
            "script-src-attr",
        ] {
            let policy = format!("{directive}; {directive} 'unsafe-inline' 'unsafe-eval'");
            assert!(
                csp_titles(vec![("content-security-policy", &policy)]).is_empty(),
                "{policy}"
            );
        }
        for directive in ["default-src", "script-src"] {
            for policy in [
                format!("{directive} 'unsafe-inline' 'unsafe-eval'; {directive} 'none'"),
                format!("{directive} 'none'; {directive} 'unsafe-inline' 'unsafe-eval'"),
            ] {
                let titles = csp_titles(vec![("content-security-policy", &policy)]);
                assert!(
                    titles.contains(&"CSP allows unsafe-inline".into()),
                    "{policy}"
                );
                assert!(
                    titles.contains(&"CSP allows unsafe-eval".into()),
                    "{policy}"
                );
            }
        }
    }

    fn cors_value_fixture(origin: &str, credentials: &str) -> TransactionRecord {
        let mut record = make_record(
            vec![("origin", origin), ("cookie", "session=Ab19Cd28Ef37Gh46")],
            vec![
                ("access-control-allow-origin", origin),
                ("access-control-allow-credentials", credentials),
            ],
            r#"{"private":true}"#,
            200,
        );
        // Synthetic distinct-site target; no network request is made.
        record.host = "127.0.0.1".into();
        record
    }

    #[test]
    fn cors_credentials_value_is_case_sensitive() {
        for origin in ["null", "https://example.com"] {
            for credentials in [
                "True",
                "TRUE",
                "false",
                "true, true",
                "true\u{a0}",
                "\u{a0}true",
            ] {
                let record = cors_value_fixture(origin, credentials);
                assert!(
                    findings_for_rule(&record, "cors").is_empty(),
                    "{origin} / {credentials:?}"
                );
            }
            for credentials in ["true", " \ttrue\t "] {
                let record = cors_value_fixture(origin, credentials);
                assert_eq!(
                    findings_for_rule(&record, "cors").len(),
                    1,
                    "{origin} / {credentials:?}"
                );
            }
        }
    }

    #[test]
    fn cors_origin_requires_exact_null_or_serialized_tuple_origin() {
        for origin in [
            "Null",
            "NULL",
            "*",
            "https://example.com/",
            "https://example.com/path",
            "https://example.com?query=1",
            "https://example.com#fragment",
            "https://user:pass@example.com",
            "https://example.com:443",
            "http://example.com:80",
            "https://192.000.002.001",
            "https://[2001:db8:0:0:0:0:0:1]",
            "file:///example",
            "data:text/plain,example",
            "blob:https://example.com/id",
            "HTTPS://EXAMPLE.COM",
            "https://example.com, https://example.com",
            "not-an-origin",
            "null\u{a0}",
        ] {
            let record = cors_value_fixture(origin, "true");
            assert!(findings_for_rule(&record, "cors").is_empty(), "{origin:?}");
        }
        for origin in [
            "null",
            "https://example.com",
            "https://example.com:8443",
            "http://example.com",
            "ftp://example.com",
            "ws://example.com",
            "wss://example.com",
            "https://192.0.2.1",
            "https://[2001:db8::1]",
            "https://xn--bcher-kva.example.com",
            "https://example.com.",
            "https://example.com:0",
        ] {
            let record = cors_value_fixture(origin, "true");
            let found = findings_for_rule(&record, "cors");
            assert_eq!(found.len(), 1, "{origin}");
            if origin == "null" {
                assert_eq!(found[0].title, "CORS: null origin with credentials");
                assert_eq!(found[0].severity, Severity::Medium);
            } else {
                assert_eq!(
                    found[0].title,
                    "CORS: another site allowed with credentials"
                );
                assert_eq!(found[0].severity, Severity::Low);
            }
        }
        for origin in ["null", "https://example.com"] {
            for (request, response) in [
                (format!(" \t{origin}\t "), origin.to_string()),
                (origin.to_string(), format!(" \t{origin}\t ")),
            ] {
                let mut record = cors_value_fixture(origin, "true");
                record.request.headers[0].value = request;
                record.response.as_mut().unwrap().headers[0].value = response;
                assert_eq!(findings_for_rule(&record, "cors").len(), 1);
            }
        }
        // This is a policy observation, not proof the captured request passed CORS.
        for request_origin in [None, Some("https://example.com")] {
            let mut record = cors_value_fixture("null", "true");
            record.request.headers.remove(0);
            if let Some(value) = request_origin {
                record.request.headers.push(HeaderRecord {
                    name: "origin".into(),
                    value: value.into(),
                });
            }
            let found = findings_for_rule(&record, "cors");
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].severity, Severity::Medium);
        }
    }

    #[test]
    fn cors_duplicate_response_fields_do_not_imply_browser_access() {
        for origin in ["null", "https://example.com"] {
            for (name, value) in [
                ("Access-Control-Allow-Origin", origin),
                ("Access-Control-Allow-Origin", ""),
                ("Access-Control-Allow-Credentials", "true"),
                ("Access-Control-Allow-Credentials", "false"),
            ] {
                let mut record = cors_value_fixture(origin, "true");
                record
                    .response
                    .as_mut()
                    .unwrap()
                    .headers
                    .push(HeaderRecord {
                        name: name.into(),
                        value: value.into(),
                    });
                assert!(
                    findings_for_rule(&record, "cors").is_empty(),
                    "{origin} / {name}: {value}"
                );
            }
        }
        let mut record = cors_value_fixture("https://example.com", "true");
        record.request.headers.push(HeaderRecord {
            name: "Origin".into(),
            value: "https://example.com".into(),
        });
        assert!(findings_for_rule(&record, "cors").is_empty());
        let mut record = cors_value_fixture("https://example.com", "true");
        record
            .response
            .as_mut()
            .unwrap()
            .headers
            .push(HeaderRecord {
                name: "Vary".into(),
                value: "Origin".into(),
            });
        assert_eq!(findings_for_rule(&record, "cors").len(), 1);
    }
    #[test]
    fn oracle_errors_require_a_complete_numeric_code_token() {
        for body in [
            "The flora-guide page was not found.",
            "flora-00942 guide unavailable",
            "ORA-",
            "ORA-code",
            "ORA-0094",
            "ORA-942: abbreviated code",
            "ORA-009420",
            "ORA-00942x",
            "error_ORA-00942",
            "ORA-00942_suffix",
            "éORA-00942",
            "ORA-00942é",
            "ORA-１２３４５",
        ] {
            let record = make_record(vec![], vec![], body, 404);
            assert!(findings_for_rule(&record, "error").is_empty(), "{body}");
        }
        for body in [
            "ORA-00942: table or view does not exist",
            "ora-01017: invalid username/password; logon denied",
            "[ORA-00600] internal error code",
            "ORA-06502: PL/SQL: numeric or value error\nORA-06512: at line 1",
            "ORA-00942",
        ] {
            let record = make_record(vec![], vec![], body, 500);
            let found = findings_for_rule(&record, "error");
            assert_eq!(found.len(), 1, "{body}");
            assert_eq!(
                found[0].title,
                "Oracle DB error disclosure in error response"
            );
            assert_eq!(found[0].severity, Severity::Medium);
        }
        let record = make_record(vec![], vec![], "ORA-00942", 200);
        assert!(findings_for_rule(&record, "error").is_empty());
    }

    #[test]
    fn oracle_error_evidence_uses_the_qualifying_occurrence() {
        let body = format!(
            "flora-guide ORA-short {}\nORA-00942: table or view does not exist",
            "가".repeat(80)
        );
        let record = make_record(vec![], vec![], &body, 500);
        let found = findings_for_rule(&record, "error");
        assert_eq!(found.len(), 1);
        assert!(found[0].evidence.contains("ORA-00942"));
        assert!(!found[0].evidence.contains("flora-guide"));
        assert!(!found[0].evidence.contains("ORA-short"));
        assert_eq!(found[0].location.as_ref().unwrap().line, Some(4));

        let body = format!(
            "flora-00942: table or view does not exist\n{}\nORA-00942: table or view does not exist",
            "가".repeat(80)
        );
        let record = make_record(vec![], vec![], &body, 500);
        let found = findings_for_rule(&record, "error");
        assert_eq!(found.len(), 1);
        assert!(found[0].evidence.contains("ORA-00942"));
        let location = found[0].location.as_ref().unwrap();
        assert_eq!(location.side, "response");
        assert_eq!(location.section, "body");
        assert_eq!(location.line, Some(5), "skip the identical code in a word");
    }

    #[test]
    fn coldfusion_heading_needs_local_diagnostic_context() {
        const HEADING: &str = "Error Occurred While Processing Request";
        for body in [
            HEADING.to_string(),
            format!(r#"{{"message":"{HEADING}","retry":true}}"#),
            format!("{HEADING}. ColdFusion guide is unavailable."),
            format!("{HEADING}. notcoldfusion.runtime.Example"),
            format!(
                "{HEADING} {} coldfusion.runtime.TemplateNotFoundException",
                "x".repeat(1100)
            ),
        ] {
            let record = make_record(vec![], vec![], &body, 500);
            assert!(findings_for_rule(&record, "error").is_empty(), "{body}");
        }
        let embedded_marker = "coldfusion.runtime.Example";
        let body = format!(
            "not{embedded_marker}{}{HEADING}",
            " ".repeat(512 - embedded_marker.len())
        );
        let record = make_record(vec![], vec![], &body, 500);
        assert!(findings_for_rule(&record, "error").is_empty());
        for marker in [
            "coldfusion.runtime.TemplateNotFoundException",
            "coldfusion.tagext.sql.QueryTag",
            "coldfusion.filter.FormValidationException",
            "coldfusion.sql.QueryTable",
            "coldfusion.compiler.ParseException",
            "Check the ColdFusion documentation to verify the syntax.",
            "Enable Robust Exception Information to provide greater detail.",
        ] {
            let body = format!("{HEADING}\n{marker}");
            let record = make_record(vec![], vec![], &body, 500);
            let found = findings_for_rule(&record, "error");
            assert_eq!(found.len(), 1, "{marker}");
            assert_eq!(found[0].title, "ColdFusion error in error response");
            assert_eq!(found[0].severity, Severity::Medium);
        }
        let body = format!("{HEADING}\ncoldfusion.filter.FormValidationException");
        let record = make_record(vec![], vec![], &body, 200);
        assert!(findings_for_rule(&record, "error").is_empty());
    }

    #[test]
    fn coldfusion_error_evidence_uses_the_corroborated_occurrence() {
        let body = format!(
            "FIRST Error Occurred While Processing Request {}\nError Occurred While Processing Request\ncoldfusion.runtime.TemplateNotFoundException",
            "가".repeat(400)
        );
        let record = make_record(vec![], vec![], &body, 500);
        let found = findings_for_rule(&record, "error");
        assert_eq!(found.len(), 1);
        assert!(found[0].evidence.contains("coldfusion.runtime."));
        assert!(!found[0].evidence.contains("FIRST"));
        let location = found[0].location.as_ref().unwrap();
        assert_eq!(location.side, "response");
        assert_eq!(location.section, "body");
        assert_eq!(location.line, Some(5), "locate the later vendor diagnostic");
        let duplicate_marker = "coldfusion.runtime.TemplateNotFoundException";
        let body = format!(
            "{duplicate_marker}\n{}\nError Occurred While Processing Request\n{duplicate_marker}",
            "가".repeat(400)
        );
        let record = make_record(vec![], vec![], &body, 500);
        let found = findings_for_rule(&record, "error");
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].location.as_ref().unwrap().line,
            Some(6),
            "skip an identical unassociated marker"
        );
        for body in [
            format!("Error Occurred While Processing Request {} coldfusion.runtime.TemplateNotFoundException", "가".repeat(66)),
            format!("coldfusion.runtime.TemplateNotFoundException {} Error Occurred While Processing Request", "가".repeat(66)),
        ] {
            let record = make_record(vec![], vec![], &body, 500);
            let found = findings_for_rule(&record, "error");
            assert_eq!(found.len(), 1);
            assert!(found[0].evidence.contains("Error Occurred While Processing Request"));
            assert!(found[0].evidence.contains("coldfusion.runtime."));
            assert!(found[0].evidence.len() <= 123);
            assert!(found[0].evidence.lines().next().unwrap().contains("coldfusion.runtime."));
            let location = found[0].location.as_ref().unwrap();
            assert_eq!(location.side, "response");
            assert_eq!(location.section, "body");
            assert_eq!(location.line, Some(3));
        }
    }

    #[test]
    fn hsts_missing_header_excludes_only_parsed_ip_literals() {
        for host in [
            "192.0.2.1",
            "127.0.0.1",
            "2001:db8::1",
            "[2001:db8::1]",
            "[::1]",
            "192.0.2.1:443",
            "192.0.2.1:8443",
            "[2001:db8::1]:8443",
            "[::1]:443",
        ] {
            let mut record = make_record(
                vec![("sec-fetch-dest", "document")],
                vec![],
                "<html></html>",
                200,
            );
            record.host = host.into();
            let found = findings_for_rule(&record, "header");
            assert!(
                !found
                    .iter()
                    .any(|f| f.title == "Missing Strict-Transport-Security"),
                "{host}"
            );
            assert!(
                found
                    .iter()
                    .any(|f| f.title == "Missing Content-Security-Policy"),
                "other header rules remain active for {host}"
            );
        }
        for host in [
            "example.com",
            "localhost",
            "192.0.2.1.example.com",
            "[example.com]",
            "[192.0.2.1]",
            "example.com:443",
            "192.0.2.1.example.com:8443",
            "192.0.2.1:",
            "192.0.2.1:invalid",
            "192.0.2.1:65536",
            "[2001:db8::1]:invalid",
            "[2001:db8::1]:65536",
            "[192.0.2.1]:443",
            "[2001:db8::1]suffix:443",
        ] {
            let mut record = make_record(
                vec![("sec-fetch-dest", "document")],
                vec![],
                "<html></html>",
                200,
            );
            record.host = host.into();
            let found = findings_for_rule(&record, "header");
            assert!(
                found
                    .iter()
                    .any(|f| f.title == "Missing Strict-Transport-Security"),
                "{host}"
            );
        }
        for (host, expected) in [
            ("example.com", true),
            ("example.com:8443", true),
            ("192.0.2.1", false),
            ("192.0.2.1:443", false),
            ("[2001:db8::1]:8443", false),
        ] {
            let mut record = make_record(
                vec![("sec-fetch-dest", "document")],
                vec![("location", "https://example.com/")],
                "",
                301,
            );
            record.host = host.into();
            assert_eq!(
                findings_for_rule(&record, "header")
                    .iter()
                    .any(|f| f.title == "Missing Strict-Transport-Security"),
                expected
            );
        }
    }

    #[test]
    fn jwt_and_cors_details_distinguish_observation_from_proven_impact() {
        let token = jwt_token(
            serde_json::json!({"alg": "HS256", "typ": "JWT"}),
            serde_json::json!({"sub": "synthetic"}),
        );
        let authorization = format!("Bearer {token}");
        let record = make_record(vec![("authorization", &authorization)], vec![], "", 200);
        let found = findings_for_rule(&record, "jwt");
        let jwt = found
            .iter()
            .find(|f| f.title == "JWT without expiration")
            .unwrap();
        assert_eq!(jwt.severity, Severity::Info);
        assert!(jwt.detail.contains("may still end it"));
        assert!(!jwt.detail.contains("never expire"));

        let record = cors_value_fixture("https://example.com", "true");
        let found = findings_for_rule(&record, "cors");
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].title,
            "CORS: another site allowed with credentials"
        );
        assert_eq!(found[0].severity, Severity::Low);
        assert!(!found[0].detail.contains("Not tested"));
        assert!(found[0].detail.contains("allowed on purpose"));
        assert!(!found[0].detail.contains("read it with credentials"));
    }

    #[test]
    fn cookie_deletion_uses_capture_time_and_netscape_hyphenated_expires() {
        let captured_at = DateTime::parse_from_rfc3339("2026-01-01T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        // Live cookie at capture time (15 minutes later), even if rescanned far in the future.
        assert!(!set_cookie_is_deletion(
            "session_id=abc123; Expires=Thu, 01 Jan 2026 12:15:00 GMT; Path=/",
            captured_at,
        ));
        // Netscape hyphenated deletion date emitted by PHP / IIS / Java servlets.
        assert!(set_cookie_is_deletion(
            "PHPSESSID=deleted; expires=Thu, 01-Jan-1970 00:00:01 GMT; path=/",
            captured_at,
        ));
    }

    // Object storage serves scripts as application/octet-stream, and History
    // calls such a file a script by its name. The scanner must too. A type that
    // says what the body is still wins: an HTML error page at a `.js` path is
    // not a script.
    #[test]
    fn a_script_served_with_a_generic_type_is_still_a_script() {
        let script = |content_type: &str, path: &str| {
            let headers = if content_type.is_empty() {
                vec![]
            } else {
                vec![("content-type", content_type)]
            };
            let mut record = make_record(vec![], headers, "x", 200);
            record.path = path.to_string();
            // The builder's own type would stand in for a header that is absent.
            let mut response = record.response.clone().unwrap();
            response.content_type = (!content_type.is_empty()).then(|| content_type.to_string());
            javascript_or_css_response(&record, &response)
        };
        for generic in [
            "",
            "application/octet-stream",
            "binary/octet-stream",
            "text/plain; charset=utf-8",
        ] {
            assert!(script(generic, "/static/app.js?v=3"), "{generic:?}");
            assert!(script(generic, "/static/site.css"), "{generic:?}");
            assert!(!script(generic, "/static/readme.txt"), "{generic:?}");
        }
        assert!(script("text/javascript", "/bundle"));
        assert!(!script("text/html; charset=utf-8", "/static/app.js"));
        assert!(!script("application/json", "/static/app.js"));
    }

    // A two-digit year is this century's: "01-Jan-30" is 2030, not the year 30,
    // which would read as a cookie being deleted.
    #[test]
    fn a_two_digit_year_in_a_cookie_expiry_is_not_long_past() {
        let captured_at = DateTime::parse_from_rfc3339("2026-01-01T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(!set_cookie_is_deletion(
            "session=abc; Expires=Tue, 01-Jan-30 00:00:00 GMT; Path=/",
            captured_at,
        ));
        // And one that is past in this century still deletes.
        assert!(set_cookie_is_deletion(
            "session=abc; Expires=Wed, 01-Jan-20 00:00:00 GMT; Path=/",
            captured_at,
        ));
    }

    #[test]
    fn open_redirect_and_matrix_session_token_handle_embedded_query_strings() {
        let mut redirect = make_record(
            vec![],
            vec![("location", "https://evil.example/cb?foo=1")],
            "",
            302,
        );
        redirect.path = "/login?next=https://evil.example/cb?foo=1".to_string();
        let redirect_findings = findings_for_rule(&redirect, "auth");
        assert!(
            redirect_findings
                .iter()
                .any(|f| f.title == "Possible open redirect"),
            "open redirect with '?' in target URL should be detected"
        );

        let mut matrix_false_positive = make_record(vec![], vec![], "", 200);
        matrix_false_positive.path = "/app;jsessionid=123?page=dashboard_overview".to_string();
        assert_eq!(session_token_parameter_in_url(&matrix_false_positive), None);

        let mut matrix_and_query_leak = make_record(vec![], vec![], "", 200);
        matrix_and_query_leak.path =
            "/app;jsessionid=123?access_token=liveSecretToken98765".to_string();
        assert_eq!(
            session_token_parameter_in_url(&matrix_and_query_leak).as_deref(),
            Some("access_token")
        );
    }

    #[test]
    fn connection_string_skips_scripts_and_does_not_mask_later_passwords() {
        let js_titles = scan_titles(
            "/app.js",
            "application/javascript",
            "this.host=e;this.password=t.value;",
            200,
        );
        assert!(
            !js_titles
                .iter()
                .any(|title| title == "Connection string with password detected in response"),
            "minified JS property assignment must not trigger connection string finding: {js_titles:?}"
        );

        let cfg_titles = scan_titles(
            "/appsettings.json",
            "application/json",
            r#"{"conn":"Server=db.example.com;User ID=sa;Password=Pr0d-ConnPass99!","password":"Pr0d-LaterPass42!"}"#,
            200,
        );
        assert!(
            cfg_titles
                .iter()
                .any(|title| title == "Connection string with password detected in response"),
            "missing connection string finding: {cfg_titles:?}"
        );
        assert!(
            cfg_titles
                .iter()
                .any(|title| title == "Password detected in response"),
            "later password should not be masked by connection string: {cfg_titles:?}"
        );
    }

    #[test]
    fn source_code_skips_inline_script_and_password_form_checks_all_forms() {
        let ssr = make_record(
            vec![],
            vec![("content-type", "text/html; charset=utf-8")],
            r#"<html><body><script id="__NEXT_DATA__" type="application/json">{"snippet":"<?php echo $x; ?>"}</script></body></html>"#,
            200,
        );
        assert!(
            findings_for_rule(&ssr, "info")
                .iter()
                .all(|f| !f.title.contains("source code in response")),
            "SSR JSON inside <script> must not report server source disclosure"
        );

        let mut two_forms = make_record(
            vec![],
            vec![("content-type", "text/html; charset=utf-8")],
            r#"<form action="https://example.com/safe"><input type="password" name="a"></form><form action="http://example.com/login"><form-group><input type="password" name="b"></form-group></form>"#,
            200,
        );
        two_forms.scheme = "https".to_string();
        let auth_findings = findings_for_rule(&two_forms, "auth");
        assert!(
            auth_findings
                .iter()
                .any(|f| f.title == "Password form submits over HTTP"),
            "second form with <form-group> custom element must still be detected"
        );
    }

    #[test]
    fn empty_body_response_is_not_treated_as_snipers_own_and_bucket_crossdomain_check_mime() {
        let mut empty_200 = make_record(
            vec![],
            vec![("content-type", "text/plain; charset=utf-8")],
            "",
            200,
        );
        empty_200.notes.push("Operator note".to_string());
        assert!(!response_is_snipers_own(&empty_200));

        let html_bucket = make_record(
            vec![],
            vec![("content-type", "text/html; charset=utf-8")],
            r#"<pre><ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"></ListBucketResult></pre>"#,
            200,
        );
        assert!(findings_for_rule(&html_bucket, "info")
            .iter()
            .all(|f| f.title != "Storage bucket listing exposed"));

        let html_crossdomain = make_record(
            vec![],
            vec![("content-type", "text/html; charset=utf-8")],
            r#"<cross-domain-policy></cross-domain-policy><allow-access-from domain="*"/>"#,
            200,
        );
        assert!(findings_for_rule(&html_crossdomain, "misconfig")
            .iter()
            .all(|f| f.title != "Permissive Flash cross-domain policy"));
    }

    #[test]
    fn passive_scanner_evaluates_original_response_when_locally_modified() {
        let mut record = make_record(
            vec![],
            vec![("content-type", "text/html; charset=utf-8")],
            "<html><body>modified</body></html>",
            200,
        );
        let original = make_record(
            vec![],
            vec![
                ("content-type", "text/html; charset=utf-8"),
                ("content-security-policy", "default-src 'self'"),
                ("x-frame-options", "DENY"),
                ("x-content-type-options", "nosniff"),
                (
                    "strict-transport-security",
                    "max-age=31536000; includeSubDomains",
                ),
            ],
            "<html><body>original</body></html>",
            200,
        );
        record.original_response = original.response;

        let header_findings = findings_for_rule(&record, "header");
        assert!(
            header_findings.is_empty(),
            "local Match/Replace or Intercept edits stripping security headers must not trigger server findings: {:?}",
            header_findings
        );
    }

    // The operator changed a held response's status in Intercept. What is
    // judged is what the server sent, its status too. With the operator's
    // status a 403 page was given findings for headers that an error page
    // need not carry, and a 500 with a database error in it lost its finding.
    #[test]
    fn a_response_whose_status_was_edited_is_judged_by_the_status_the_server_sent() {
        let titles = |record: &TransactionRecord| {
            let mut titles: Vec<String> = scan_transaction(record, &ScannerConfig::default())
                .into_iter()
                .map(|finding| finding.title)
                .collect();
            titles.sort();
            titles
        };
        let html = || vec![("content-type", "text/html; charset=utf-8")];
        for (served_status, served_body) in [
            (403, "<html><body>Forbidden</body></html>"),
            (
                500,
                "<html><body>You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version</body></html>",
            ),
        ] {
            let served = make_record(vec![], html(), served_body, served_status);
            // The status decides what this page is given, or the case shows nothing.
            let as_ok = make_record(vec![], html(), served_body, 200);
            assert_ne!(titles(&as_ok), titles(&served), "{served_status}");

            let mut edited = make_record(vec![], html(), "<html><body>edited</body></html>", 200);
            edited.original_response = served.response.clone();
            edited.original_status = Some(served_status);
            assert_eq!(titles(&edited), titles(&served), "{served_status}");
        }
    }

    // A connection string says more after its password: `…;Encrypt=True`.
    // The Password rule read on to there, past the string's own end, and so
    // reported the same password a second time.
    #[test]
    fn a_connection_strings_password_is_one_finding_wherever_its_key_is() {
        let connection = "Connection string with password detected in response";
        let password = "Password detected in response";
        let titles = scan_titles(
            "/web.config",
            "text/plain",
            r#"connectionString="Server=db01;User ID=sa;Password=Pr0d-Passw0rd!;Encrypt=True""#,
            200,
        );
        assert!(titles.iter().any(|title| title == connection), "{titles:?}");
        assert!(!titles.iter().any(|title| title == password), "{titles:?}");
        // A password after the string is another one, and is still reported.
        let titles = scan_titles(
            "/appsettings.json",
            "application/json",
            r#"{"conn":"Server=db01;User ID=sa;Password=Pr0d-ConnPass99!;Encrypt=True","password":"Pr0d-LaterPass42!"}"#,
            200,
        );
        for title in [connection, password] {
            assert!(titles.iter().any(|found| found == title), "{titles:?}");
        }
    }

    // A framework names the path it could not route without its leading
    // slash: Laravel's JSON 404 and Django's debug 404 do.
    #[test]
    fn rules_do_not_read_a_target_repeated_without_its_slash() {
        let errors = |path: &str, content_type: &str, body: &str, status: u16| -> Vec<String> {
            let mut record =
                make_record(vec![], vec![("content-type", content_type)], body, status);
            record.path = path.into();
            findings_for_rule(&record, "error")
                .into_iter()
                .map(|finding| finding.title)
                .collect()
        };
        for (path, content_type, body) in [
            (
                "/database.sqlite",
                "application/json",
                r#"{"message":"The route database.sqlite could not be found."}"#,
            ),
            (
                "/error_mysql",
                "text/html",
                "<h1>Page not found <span>(404)</span></h1><p>The current path, <code>error_mysql</code>, didn't match any of these.</p>",
            ),
        ] {
            assert_eq!(
                errors(path, content_type, body, 404),
                Vec::<String>::new(),
                "{path}"
            );
        }
        // What the server says of its own is still read: at the same path,
        // and at a path of one word, which a real error says as well.
        assert_eq!(
            errors(
                "/database.sqlite",
                "application/json",
                r#"{"message":"SQLSTATE[HY000]: General error: 1 no such table: users (Connection: sqlite, SQL: select * from users)"}"#,
                500
            ),
            ["SQLite error disclosure in error response"]
        );
        assert_eq!(
            errors(
                "/mysql",
                "text/html",
                "<b>Warning</b>: mysql_connect(): Access denied for user 'app'@'localhost'",
                500
            ),
            ["MySQL error disclosure in error response"]
        );
    }

    #[test]
    fn credentials_in_a_url_know_an_underscore_host_and_an_encoded_path() {
        let reported = |path: &str| -> bool {
            let mut record = make_record(vec![], vec![], "", 200);
            record.path = path.into();
            findings_for_rule(&record, "auth")
                .iter()
                .any(|finding| finding.title == "Credentials in URL")
        };
        // A host on an internal network may carry an underscore.
        assert!(reported("/proxy?u=http://admin:s3cret@db_server:8080/"));
        assert!(!reported("/r?url=https://example.com/a:b@c_d"));
        // A nested URL that kept its scheme and encoded the rest has a host,
        // with or without a port, and then a path: it names no password.
        for path in [
            "/r?goto=https://news.example.com%252Fview%253Ft%253D12:30%2526mail%253Da@example.com",
            "/r?goto=https://news.example.com%2Fview%3Ft%3D12:30%26mail%3Da@example.com",
            "/r?goto=https://news.example.com:8443%252Fview%253Ft%253D12:30%2526mail%253Da@example.com",
        ] {
            assert!(!reported(path), "{path}");
        }
        // A password with an encoded slash in it is still a password.
        assert!(reported("/proxy?u=http://admin:pa%2Fss@db.example.com/"));
    }

    // Sniper answers in its own words for more than an upstream that failed:
    // a response dropped in intercept, a WebSocket handshake it refused, a
    // method or a transfer encoding it cannot pass on. Each time a note of
    // the record says what the body says. Only three kinds of note counted,
    // so a custom rule or a passive template judged the others as the
    // target's.
    #[test]
    fn every_answer_sniper_writes_is_known_as_its_own() {
        let own = |body: &str, notes: Vec<String>| {
            let mut record = make_record(
                vec![],
                vec![
                    ("content-type", "text/plain; charset=utf-8"),
                    ("content-length", "64"),
                ],
                body,
                502,
            );
            record.notes = notes;
            response_is_snipers_own(&record)
        };
        // The body, and the note the proxy writes with it.
        for (body, note) in [
            (
                "Response dropped in intercept.",
                "Response dropped in intercept.",
            ),
            (
                "Request dropped in intercept.",
                "Request dropped in intercept.",
            ),
            (
                "WebSocket connect failed: tcp connect error",
                "WebSocket connect failed: tcp connect error",
            ),
            (
                "WebSocket upgrade requests must use GET",
                "Invalid WebSocket handshake: WebSocket upgrade requests must use GET",
            ),
            (
                "Invalid WebSocket handshake: missing Sec-WebSocket-Key",
                "Invalid WebSocket handshake: missing Sec-WebSocket-Key",
            ),
            (
                "Invalid WebSocket handshake response: Sec-WebSocket-Accept does not match",
                "Invalid WebSocket handshake response: Sec-WebSocket-Accept does not match",
            ),
            (
                "Invalid HTTP method: invalid HTTP method",
                "Invalid HTTP method: invalid HTTP method",
            ),
            (
                "failed to build upstream URI: invalid uri character",
                "failed to build upstream URI: invalid uri character",
            ),
            (
                "Unsupported upstream response transfer encoding: unsupported Transfer-Encoding chain: gzip, chunked",
                "Unsupported upstream response transfer encoding: unsupported Transfer-Encoding chain: gzip, chunked",
            ),
            (
                "Failed to read upstream response body: error decoding response body",
                "Failed to read upstream response body: error decoding response body",
            ),
            (
                "Upstream request failed: connection refused",
                "Upstream request failed: connection refused",
            ),
            (
                "Refusing to forward to avoid a proxy loop.",
                "Proxy rejected request: Refusing to forward to avoid a proxy loop. Repeats of it are not listed.",
            ),
        ] {
            assert!(own(body, vec![note.to_string()]), "{note}");
            // The same line from the target has no such note with it.
            assert!(!own(body, Vec::new()), "{body}");
            assert!(
                !own(body, vec!["Rule (response): synthetic".to_string()]),
                "{body}"
            );
        }
    }

    // A page in EUC-KR is not UTF-8, so its body is kept as Base64, and every
    // body rule passed over it as over an image.
    #[test]
    fn a_text_body_in_another_charset_is_still_read() {
        let titles = |content_type: &str, coding: Option<&str>, body: &[u8]| -> Vec<String> {
            let mut headers = http::HeaderMap::new();
            headers.insert(http::header::CONTENT_TYPE, content_type.parse().unwrap());
            if let Some(coding) = coding {
                headers.insert(http::header::CONTENT_ENCODING, coding.parse().unwrap());
            }
            let response = MessageRecord::from_headers_and_body(&headers, body, 1024);
            assert_eq!(
                response.body_encoding,
                BodyEncoding::Base64,
                "{content_type}"
            );
            let mut record = make_record(vec![], vec![], "", 200);
            record.scheme = "http".into();
            record.response = Some(response);
            scan_transaction(&record, &ScannerConfig::default())
                .into_iter()
                .map(|finding| finding.title)
                .collect()
        };
        // `\xb0\xa1` is a syllable in EUC-KR and `\xe9` a letter in Latin-1:
        // neither is UTF-8.
        let secret: &[u8] = b"{\"note\":\"\xb0\xa1\",\"password\":\"CorrectHorseBattery99\"}";
        let samples: [(&str, &[u8], &str); 4] = [
            (
                "text/html; charset=euc-kr",
                b"<html><body>\xb0\xa1<form method=\"post\" action=\"/login\"><input type=\"password\" name=\"pw\"></form></body></html>",
                "Password form served over HTTP",
            ),
            (
                "text/html; charset=euc-kr",
                b"\xb0\xa1<br />\n<b>Warning</b>:  Undefined variable $user in <b>/var/www/html/profile.php</b> on line <b>12</b><br />",
                "PHP error message in response",
            ),
            (
                "text/plain; charset=iso-8859-1",
                b"-- MySQL dump 10.13  Distrib 5.7.33, for Linux (x86_64)\n--\n-- Host: localhost    Database: caf\xe9\n",
                "Database dump exposed",
            ),
            (
                "application/json; charset=euc-kr",
                secret,
                "Password detected in response",
            ),
        ];
        for (content_type, body, title) in samples {
            let found = titles(content_type, None, body);
            assert!(
                found.iter().any(|found| found == title),
                "{content_type}: {found:?}"
            );
        }
        // A person's own rule is in the language of the page.
        let mut headers = http::HeaderMap::new();
        headers.insert("content-type", "text/html; charset=euc-kr".parse().unwrap());
        let (page, _, _) = encoding_rs::EUC_KR.encode("<p>주민등록번호 900101</p>");
        let mut record = make_record(vec![], vec![], "", 200);
        record.response = Some(MessageRecord::from_headers_and_body(&headers, &page, 1024));
        let mut rule = custom_rule("korean".to_string());
        rule.pattern = r"주민등록번호 \d+".to_string();
        let config = ScannerConfig {
            custom_rules: vec![rule],
            ..Default::default()
        };
        let found = scan_transaction(&record, &config);
        assert!(found.iter().any(|it| it.category == "custom"), "{found:?}");
        // The same bytes as an image, a download, an Office file or a gRPC
        // frame are not text, and neither is a body that is still compressed.
        for (content_type, coding) in [
            ("image/png", None),
            ("application/octet-stream", None),
            (
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                None,
            ),
            ("application/grpc-web+json", None),
            ("application/json", Some("gzip")),
        ] {
            let found = titles(content_type, coding, secret);
            assert!(
                !found
                    .iter()
                    .any(|found| found == "Password detected in response"),
                "{content_type}: {found:?}"
            );
        }
    }

    // "Exposed" says that anyone who asks is answered. A listing or a dump
    // that was asked for with credentials, or by a signed URL, shows no such
    // thing, and neither does an export an operator ran from an admin tool.
    #[test]
    fn a_listing_or_a_dump_asked_for_with_credentials_is_not_exposed() {
        let titles =
            |method: &str, path: &str, authorized: bool, content_type: &str, body: &str| {
                let request = if authorized {
                    vec![("Authorization", "Bearer synthetic-credential")]
                } else {
                    vec![]
                };
                let mut record =
                    make_record(request, vec![("content-type", content_type)], body, 200);
                record.method = method.into();
                record.path = path.into();
                findings_for_rule(&record, "info")
                    .into_iter()
                    .map(|finding| finding.title)
                    .collect::<Vec<_>>()
            };
        let listing = "Storage bucket listing exposed";
        let dumped = "Database dump exposed";
        let s3 = r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Name>assets</Name><Contents><Key>a.txt</Key></Contents></ListBucketResult>"#;
        let azure = r#"<?xml version="1.0" encoding="utf-8"?><EnumerationResults ServiceEndpoint="https://example.blob.core.windows.net/" ContainerName="files"><Blobs></Blobs></EnumerationResults>"#;
        let gcs = r#"{"kind": "storage#objects", "items": [{"kind": "storage#object", "name": "a.txt"}]}"#;
        let dump = "-- phpMyAdmin SQL Dump\n-- version 5.2.1\n--\n-- Host: localhost\n";
        for (method, path, authorized, content_type, body) in [
            (
                "GET",
                "/storage/v1/b/assets/o",
                true,
                "application/json",
                gcs,
            ),
            (
                "GET",
                "/?list-type=2&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Signature=0123abcd",
                false,
                "application/xml",
                s3,
            ),
            (
                "GET",
                "/assets?X-Goog-Algorithm=GOOG4-RSA-SHA256&X-Goog-Signature=0123abcd",
                false,
                "application/xml",
                s3,
            ),
            (
                "GET",
                "/files?restype=container&comp=list&sv=2022-11-02&sp=rl&sig=0123abcd",
                false,
                "application/xml",
                azure,
            ),
            (
                "GET",
                "/api/backups/7",
                true,
                "application/octet-stream",
                dump,
            ),
            (
                "POST",
                "/index.php?route=/export",
                false,
                "text/x-sql",
                dump,
            ),
        ] {
            let found = titles(method, path, authorized, content_type, body);
            assert!(
                !found
                    .iter()
                    .any(|title| title == listing || title == dumped),
                "{method} {path}: {found:?}"
            );
        }
        // Asked for with nothing, each is exposed.
        for (path, content_type, body, title) in [
            ("/storage/v1/b/assets/o", "application/json", gcs, listing),
            ("/?list-type=2", "application/xml", s3, listing),
            (
                "/files?restype=container&comp=list",
                "application/xml",
                azure,
                listing,
            ),
            ("/backup.sql", "text/x-sql", dump, dumped),
        ] {
            let found = titles("GET", path, false, content_type, body);
            assert!(
                found.iter().any(|found| found == title),
                "{path}: {found:?}"
            );
        }
    }

    // Google Cloud Storage's XML API writes its attributes in single quotes.
    #[test]
    fn a_google_cloud_storage_listing_is_reported() {
        let listing = "<?xml version='1.0' encoding='UTF-8'?><ListBucketResult xmlns='http://doc.s3.amazonaws.com/2006-03-01'><Name>assets</Name><Prefix></Prefix><Marker></Marker><IsTruncated>false</IsTruncated><Contents><Key>a.txt</Key></Contents></ListBucketResult>";
        let exposed = |content_type: &str, body: &str| {
            scan_titles("/", content_type, body, 200)
                .iter()
                .any(|title| title == "Storage bucket listing exposed")
        };
        assert!(exposed("application/xml", listing));
        // A page that quotes the listing is not one.
        assert!(!exposed(
            "text/html",
            &format!("<html><body><pre>{listing}</pre></body></html>")
        ));
    }

    // Laravel logs an exception with its stack trace, a frame to a line, so
    // one entry runs to some ten kilobytes and the head of the file holds the
    // first entry's line alone.
    #[test]
    fn a_log_whose_entries_carry_stack_traces_is_reported() {
        let entry = |second: u32| {
            let mut entry = format!(
                "[2026-11-26 10:00:{second:02}] production.ERROR: SQLSTATE[HY000] [2002] Connection refused (Connection: mysql, SQL: select * from `users`) {{\"exception\":\"[object] (Illuminate\\\\Database\\\\QueryException(code: 2002): SQLSTATE[HY000] [2002] Connection refused (Connection: mysql, SQL: select * from `users`) at /var/www/html/vendor/laravel/framework/src/Illuminate/Database/Connection.php:829)\n[stacktrace]\n"
            );
            // A request passes some twenty middleware, two frames for each.
            for pair in 0..22 {
                entry.push_str(&format!(
                    "#{} /var/www/html/vendor/laravel/framework/src/Illuminate/Pipeline/Pipeline.php(183): Illuminate\\\\Foundation\\\\Http\\\\Middleware\\\\TransformsRequest->handle(Object(Illuminate\\\\Http\\\\Request), Object(Closure))\n#{} /var/www/html/vendor/laravel/framework/src/Illuminate/Foundation/Http/Middleware/TransformsRequest.php(21): Illuminate\\\\Pipeline\\\\Pipeline->Illuminate\\\\Pipeline\\\\{{closure}}(Object(Illuminate\\\\Http\\\\Request))\n",
                    pair * 2,
                    pair * 2 + 1
                ));
            }
            entry.push_str("#44 {main}\n\"} \n");
            entry
        };
        assert!(entry(1).len() > DATA_FILE_HEAD_BYTES);
        let logged = |path: &str, body: &str| {
            scan_titles(path, "text/plain", body, 200)
                .iter()
                .any(|title| title == "Log file exposed")
        };
        let log: String = (1..=3).map(entry).collect();
        assert!(logged("/storage/logs/laravel.log", &log));
        // A text that quotes three log lines further down does not begin as
        // a log does.
        let notes = format!(
            "{}\n[2026-11-26 10:00:01] production.ERROR: one\n[2026-11-26 10:00:02] production.ERROR: two\n[2026-11-26 10:00:03] production.ERROR: three\n",
            "Notes on reading a log. ".repeat(250)
        );
        assert!(!logged("/notes.txt", &notes));
    }

    // `upgrade.php.bak` is the backup of a script, not the document
    // `UPGRADE.txt`: a name that only begins as a document's does was passed
    // over with it.
    #[test]
    fn a_script_named_like_a_document_is_still_read() {
        let source = |path: &str| {
            scan_titles(path, "text/plain", "<?php\n$db_pass = 'x';\n", 200)
                .iter()
                .any(|title| title == "PHP source code in response")
        };
        for path in ["/install/upgrade.php.bak", "/license.php~", "/changes.inc"] {
            assert!(source(path), "{path}");
        }
        for path in [
            "/docs/UPGRADE.txt",
            "/readme.html",
            "/readme-ja.txt",
            "/LICENSE-MIT",
            "/CHANGELOG",
        ] {
            assert!(!source(path), "{path}");
        }
    }

    // A page that shows a request what it sent shows the client's code, and
    // data holds code as a value whatever type it is served with. Neither is
    // code of the server's that was sent instead of run.
    #[test]
    fn code_the_request_sent_or_that_data_carries_is_not_the_servers() {
        let titles =
            |method: &str, path: &str, sent: &str, content_type: &str, body: &str| -> Vec<String> {
                let mut record =
                    make_record(vec![], vec![("content-type", content_type)], body, 200);
                record.method = method.into();
                record.path = path.into();
                record.request.body_preview = sent.into();
                findings_for_rule(&record, "info")
                    .into_iter()
                    .map(|finding| finding.title)
                    .filter(|title| {
                        title.contains("source code")
                            || title.starts_with("Server-side")
                            || title.ends_with("in HTML comment")
                    })
                    .collect()
            };
        let none = Vec::<String>::new();
        // A search page repeats what was searched for, sent in the URL or in
        // a form.
        let php = "<p>No results for <?php echo 1;?></p>";
        let include = r#"<p>No results for <!--#exec cmd="id"--></p>"#;
        assert_eq!(
            titles(
                "GET",
                "/search?q=%3C%3Fphp%20echo%201%3B%3F%3E",
                "",
                "text/html",
                php
            ),
            none
        );
        assert_eq!(
            titles(
                "POST",
                "/search",
                "q=%3C%3Fphp+echo+1%3B%3F%3E",
                "text/html",
                php
            ),
            none
        );
        assert_eq!(
            titles(
                "GET",
                "/search?q=%3C!--%23exec%20cmd%3D%22id%22--%3E",
                "",
                "text/html",
                include
            ),
            none
        );
        // The same pages for a request that sent no code show the server's.
        assert_eq!(
            titles("GET", "/search?q=shoes", "", "text/html", php),
            ["PHP source code in response"]
        );
        assert_eq!(
            titles("GET", "/search?q=shoes", "", "text/html", include),
            ["Server-side include directive in response"]
        );

        // JSON served as a page, and a source map served as a download.
        assert_eq!(
            titles(
                "GET",
                "/api/snippets/3",
                "",
                "text/html",
                r#"{"snippet":"<?php echo $x; ?>"}"#
            ),
            none
        );
        assert_eq!(
            titles(
                "GET",
                "/static/main.js.map",
                "",
                "application/octet-stream",
                r#"{"version":3,"sources":["webpack:///./src/editor.js"],"sourcesContent":["export const sample = '<?php echo $x; ?>';"],"mappings":"AAAA"}"#
            ),
            none
        );
        // Data in a page's script element, and the code an editor holds.
        assert_eq!(
            titles(
                "GET",
                "/",
                "",
                "text/html",
                r#"<script type="application/json">{"html":"<!-- $_GET['id'] -->"}</script>"#
            ),
            none
        );
        assert_eq!(
            titles(
                "GET",
                "/",
                "",
                "text/html",
                r#"<textarea name="tpl"><!--#include virtual="/includes/header.html" --></textarea>"#
            ),
            none
        );
        // A script's backup sent as text is the server's code, and so are a
        // comment and a directive in the page itself.
        assert_eq!(
            titles(
                "GET",
                "/config.php.bak",
                "",
                "text/plain",
                "<?php\n$db_pass = 'x';\n"
            ),
            ["PHP source code in response"]
        );
        assert_eq!(
            titles(
                "GET",
                "/",
                "",
                "text/html",
                r#"<!--#include virtual="/includes/header.html" --><p>Hi</p><!-- $id = $_GET['id']; -->"#
            ),
            [
                "Server-side include directive in response",
                "Server-side code in HTML comment"
            ]
        );
    }

    // A template's comment tells its editor what to do, in capitals: "SELECT
    // COUNTRY FROM LIST". Two capital words made a query of it.
    #[test]
    fn capitals_that_tell_a_reader_what_to_do_are_not_a_query() {
        let query = |comment: &str| {
            scan_titles("/", "text/html", comment, 200)
                .iter()
                .any(|title| title == "SQL query in HTML comment")
        };
        for comment in [
            "<!-- SELECT COUNTRY FROM LIST -->",
            "<!-- DELETE FROM CART BUTTON -->",
            "<!-- SELECT OPTION FROM LIST. -->",
        ] {
            assert!(!query(comment), "{comment}");
        }
        // A query shows a `*`, a list, or a name written as code is.
        for comment in [
            "<!-- SELECT * FROM USERS -->",
            "<!-- SELECT ID, NAME FROM USERS -->",
            "<!-- SELECT NAME FROM HR.EMPLOYEES -->",
            "<!-- SELECT id FROM users -->",
            "<!-- DELETE FROM sessions WHERE id = 1 -->",
        ] {
            assert!(query(comment), "{comment}");
        }
    }

    // A comment in a shared template is on every page of a site. It is one
    // issue, as a comment the keyword rule reports is, and was a finding for
    // each page.
    #[test]
    fn a_comment_every_page_carries_is_one_finding() {
        let page = |text: &str, table: &str| {
            format!(
                r#"<html><body><h1>{text}</h1><!--#include virtual="/includes/menu.html" --><p>{text} again</p><footer><!-- $rows = mysql_query("SELECT * FROM {table}") --></footer><p>{text} once more</p></body></html>"#
            )
        };
        let counts = |pages: [(&str, String); 2]| {
            let mut rescan = Rescan::new(ScannerConfig::default());
            for (path, body) in pages {
                let mut record =
                    make_record(vec![], vec![("content-type", "text/html")], &body, 200);
                record.path = path.into();
                rescan.scan(&record);
            }
            let found = rescan.finish().0;
            [
                "Server-side include directive in response",
                "Server-side code in HTML comment",
                "SQL query in HTML comment",
            ]
            .map(|title| {
                found
                    .iter()
                    .filter(|finding| finding.title == title)
                    .count()
            })
        };
        assert_eq!(
            counts([
                ("/products", page("Shoes", "users")),
                ("/contact", page("Write to us", "users")),
            ]),
            [1, 1, 1]
        );
        // Another comment is another issue.
        assert_eq!(
            counts([
                ("/products", page("Shoes", "users")),
                ("/contact", page("Write to us", "orders")),
            ]),
            [1, 2, 2]
        );
    }

    #[test]
    fn sensitive_prefilter_and_gates_never_drop_synthetic_matches() {
        // Synthetic responses exercising sensitive data patterns, Unicode
        // case-folding (U+017F 'ſ', U+212A 'K'), error/stack/PHP/WSDL gates,
        // credit card prefix gates, and Discord token structural precheck.
        let discord_token = format!("M{}.{}.{}", "A".repeat(23), "abc123", "B".repeat(27));
        let github_pat = &github_token("0123ab");
        let stripe_live = concat!("sk", "_live_0123456789abcdefghijklmnop");
        let jwt = concat!(
            "Bearer eyJhbGciOiJIUzI1NiJ9.",
            "eyJzdWIiOiIxMjM0NTY3ODkwIn0.",
            "dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U"
        );
        let pem = concat!(
            "-----BEGIN RSA PRIVATE",
            " KEY-----\nMIIEowIBAAKCAQEAu1SU1LfVLPHCozMxH2Mo4lgOEePzNm0tRgeLezV6ffAt0gun"
        );
        let samples: &[(&str, &str, &str)] = &[
            ("text/plain", github_pat, "GitHub Personal Access Token"),
            ("text/plain", stripe_live, "Stripe"),
            ("text/plain", jwt, "JWT"),
            ("text/plain", pem, "Private Key"),
            ("text/plain", &discord_token, "Discord"),
            (
                "text/plain",
                "postgres://admin:supersecret@db.internal.example.com:5432/prod",
                "Connection string",
            ),
            (
                "text/plain",
                // Unicode long-s ('ſ' -> s) and Kelvin ('K' -> k) fold under (?i)
                "aw\u{017f}_\u{017f}ecret_acce\u{017f}\u{017f}_\u{212a}ey = \"0123456789abcdef0123456789abcdef01234567\"",
                "AWS Secret Access Key",
            ),
            (
                "text/html",
                "<b>Fatal error</b>: Uncaught Error in <b>/var/www/index.php</b> on line <b>42</b>",
                "PHP",
            ),
            (
                "text/plain",
                "Traceback (most recent call last):\n  File \"/app/main.py\", line 12, in <module>",
                "Python traceback",
            ),
            (
                "application/xml",
                "<wsdl:definitions xmlns:wsdl=\"http://schemas.xmlsoap.org/wsdl/\"></wsdl:definitions>",
                "WSDL",
            ),
        ];

        let config = ScannerConfig::default();
        for &(ct, body, expected_title_substr) in samples {
            let record = make_record(vec![], vec![("content-type", ct)], body, 200);
            let findings = scan_transaction(&record, &config);
            if !expected_title_substr.is_empty() {
                assert!(
                    findings
                        .iter()
                        .any(|f| f.title.to_ascii_lowercase().contains(&expected_title_substr.to_ascii_lowercase())),
                    "scanner prefilter/gate missed expected finding {expected_title_substr:?} for body {body:?}; got: {:?}",
                    findings.iter().map(|f| &f.title).collect::<Vec<_>>()
                );
            }
        }
    }

    fn at(host: &str, path: &str, mut record: TransactionRecord) -> TransactionRecord {
        (record.host, record.path) = (host.into(), path.into());
        record
    }

    fn json_answer(body: &str) -> TransactionRecord {
        make_record(
            vec![],
            vec![("content-type", "application/json")],
            body,
            200,
        )
    }

    fn found(records: &[TransactionRecord], title: &str) -> Vec<ScannerFinding> {
        let mut rescan = Rescan::new(ScannerConfig::default());
        for record in records {
            rescan.scan(record);
        }
        let (mut findings, _) = rescan.finish();
        findings.retain(|finding| finding.title == title);
        findings
    }

    // The word for a password in Korean was a high finding wherever its letters
    // came as something other than letters.
    #[test]
    fn a_label_is_no_password_however_its_letters_are_written() {
        let title = "Password detected in response";
        let word = "비밀번호";
        let percent: String = word.bytes().map(|byte| format!("%{byte:02X}")).collect();
        let hex: String = word.bytes().map(|byte| format!("\\x{byte:02X}")).collect();
        let decimal: String = word.chars().map(|it| format!("&#{};", it as u32)).collect();
        let entity: String = word
            .chars()
            .map(|it| format!("&#x{:X};", it as u32))
            .collect();
        for label in [
            word.to_string(),
            percent,
            hex,
            decimal,
            entity,
            // The label of a page in EUC-KR that was read as UTF-8.
            "\u{fffd}\u{fffd}\u{23}\u{fffd}8\u{fffd}\u{fffd}".to_string(),
            // An escaped line break after the label, and what follows it.
            r"\n\n999a99".to_string(),
        ] {
            for body in [
                format!(r#"{{"password":"{label}"}}"#),
                format!(r#"{{"text":"password: {label}"}}"#),
            ] {
                assert!(found(&[json_answer(&body)], title).is_empty(), "{body}");
            }
        }
        for value in [
            "Tr0ub4dor9Horse",
            "100%Tr0ub4dor",
            r"Tr0ub4dor\nx",
            "a&#b9Horse",
        ] {
            let body = format!(r#"{{"password":"{value}"}}"#);
            assert_eq!(found(&[json_answer(&body)], title).len(), 1, "{body}");
        }
    }

    // The words of a language file under `password`, `apiKey` and `accessToken`
    // were high and medium findings, one for each format and language.
    #[test]
    fn the_words_of_a_language_file_are_no_secrets() {
        let answer =
            |kind: &str, body: &str| make_record(vec![], vec![("content-type", kind)], body, 200);
        let listed = |kind: &str, body: &str| findings_for_rule(&answer(kind, body), "disclosure");
        for word in [
            "Passwort",
            "Kennwort",
            "NeuesPasswort",
            "Motdepasse",
            "Mot-de-passe",
            "Contrasena",
            "Wachtwoord",
            "Adgangskode",
            "required",
        ] {
            for (kind, body) in [
                (
                    "application/json",
                    format!(r#"{{"password":"{word}","email":"E-mail"}}"#),
                ),
                (
                    "text/plain",
                    format!("auth.password={word}\nauth.email=E-mail\n"),
                ),
                ("text/yaml", format!("auth:\n  password: \"{word}\"\n")),
            ] {
                assert!(listed(kind, &body).is_empty(), "{body}");
            }
        }
        for label in [
            "Clave-de-API-privada",
            "Toegangstoken-vernieuwen",
            "API-sleutel-van-de-organisatie",
            "Geheime-sleutel-invoeren",
            "enter_the_key_of_the_shop",
        ] {
            for name in ["apiKey", "clientSecret", "accessToken"] {
                for (kind, body) in [
                    (
                        "application/json",
                        format!(r#"{{"config":{{"{name}":"{label}"}}}}"#),
                    ),
                    (
                        "application/javascript",
                        format!(r#"const e={{{name}:"{label}"}};"#),
                    ),
                ] {
                    assert!(listed(kind, &body).is_empty(), "{body}");
                }
            }
        }
        for (name, value) in [
            ("password", "Passwort123"),
            ("password", "correcthorse"),
            ("password", "required4Life"),
            ("clientSecret", "Zk3vQ-pLx7Rt-WmN8sYb"),
            ("clientSecret", "ZkQvp-LxRtWm-NsYbTe"),
        ] {
            let body = format!(r#"{{"{name}":"{value}"}}"#);
            assert_eq!(listed("application/json", &body).len(), 1, "{body}");
        }
    }

    // A form that shows how a token looks, the values of RFC 6749 and jwt.io,
    // and a database on the reader's own machine were findings, some high.
    #[test]
    fn what_stands_in_for_a_secret_is_none() {
        let listed = |kind: &str, body: &str| {
            let record = make_record(vec![], vec![("content-type", kind)], body, 200);
            scan_transaction(&record, &ScannerConfig::default())
                .into_iter()
                .filter(|finding| matches!(finding.category.as_str(), "disclosure" | "jwt"))
                .map(|finding| (finding.title, finding.severity))
                .collect::<Vec<_>>()
        };
        let (html, json) = ("text/html", "application/json");
        let sample = concat!(
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.",
            "eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.",
            "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"
        );
        for (kind, body) in [
            (html, r#"<input placeholder="glpat-xxxxxxxxxxxxxxxxxxxx">"#),
            (
                html,
                "<pre>HEROKU_API_KEY=01234567-89ab-cdef-0123-456789abcdef</pre>",
            ),
            (json, r#"{"apiKey":"mk_live_xxxxxxxxxxxxxxxxxxxx"}"#),
            (
                json,
                r#"{"clientSecret":"0123456789abcdef0123456789abcdef"}"#,
            ),
            (html, "<code>client_secret=7Fjfp0ZBr1KtDRbnfVdmIw</code>"),
            (
                html,
                r#"<code>access_token: "2YotnFZFEjr1zCsicMWpAA"</code>"#,
            ),
            (html, &format!("<pre>Authorization: Bearer {sample}</pre>")),
            (
                html,
                "<pre>postgres://postgres:postgres@localhost:5432/app</pre>",
            ),
            (html, "<pre>amqp://guest:guest@127.0.0.1:5672</pre>"),
            // Every visitor of a shop has it: it opens what the shop shows.
            (
                html,
                r#"<script id="shopify-features" type="application/json">{"accessToken":"0f3c41437441147ed6230ca66acb766d","shopId":7}</script>"#,
            ),
        ] {
            assert!(
                listed(kind, body).is_empty(),
                "{body}: {:?}",
                listed(kind, body)
            );
        }
        for (kind, body, severity) in [
            (
                html,
                "<pre>HEROKU_API_KEY=01a3f567-8bab-cdef-0123-4567c9abcdef</pre>",
                Severity::High,
            ),
            (
                json,
                r#"{"apiKey":"mk_live_9d2f41c7b8e05a63f1d4"}"#,
                Severity::Medium,
            ),
            (
                html,
                "<pre>postgres://postgres:postgres@db.example.com/app</pre>",
                Severity::High,
            ),
            (
                html,
                "<pre>postgres://shop:Nq72kLm0xZ@localhost/app</pre>",
                Severity::High,
            ),
            (html, r#"<p>password: "Nq72kLm0xZ"</p>"#, Severity::High),
            // It can be a sample, and it can be the one of a manual inside.
            (
                html,
                "<pre>{\n  \"password\": \"S3cur3P@ss!\"\n}</pre>",
                Severity::Low,
            ),
            (
                html,
                r#"<p>Then: <code class="sh">password=Nq72kLm0xZ</code></p>"#,
                Severity::Low,
            ),
            (
                json,
                r#"{"openapi":"3.0.1","paths":{"/login":{"post":{"example":{"password":"P@ssw0rd!23"}}}}}"#,
                Severity::Low,
            ),
        ] {
            let found = listed(kind, body);
            assert_eq!(found.len(), 1, "{body}: {found:?}");
            assert_eq!(found[0].1, severity, "{body}");
        }
    }

    #[test]
    fn a_cookie_is_a_session_by_its_name_and_a_value_that_can_be_one() {
        let has_findings = |cookie: &str| {
            let headers = vec![("set-cookie", cookie)];
            let record = make_record(vec![], headers, "", 200);
            !findings_for_rule(&record, "cookie").is_empty()
        };
        for cookie in [
            "sessionid=Zk3vQ9pLx7Rt2WmN8sYb",
            "ASP.NET_SessionId=ta1xnnqkzbd4w3qhvs2m5f0r",
            "ASPSESSIONIDQABBCDRT=KDJFHGOPLKMNBVCXZASDFGHJ",
            ".ASPXAUTH=9F2D41C7B8E05A63F1D4",
            ".AspNetCore.Cookies=CfDJ8Nq72kLm0xZ",
            ".AspNetCore.Identity.Application=CfDJ8Nq72kLm0xZ",
            "wordpress_logged_in_5f1a=kim%7C1734680000%7CNq72kLm0xZ",
            "remember_web_59ba36=eyJpdiI6Ik5xNzJrTG0weFoifQ",
        ] {
            assert!(has_findings(cookie), "{cookie}");
        }
        // It says whether there is one, or when.
        for cookie in [
            "session_viewed=1",
            "auth_hint=0",
            "auth-checked=true",
            "has_session=false",
            "visitor_session=1734680000",
            "session_started=1734680000123",
            "auth=none",
            "aspnet_theme=dark-blue-7f3a",
        ] {
            assert!(!has_findings(cookie), "{cookie}");
        }
    }

    // `<!-- admin menu -->` and the blocks of WordPress say nothing of the site.
    #[test]
    fn a_comment_that_only_names_a_part_of_the_page_is_none() {
        let listed = |comment: &str| {
            let body = format!("<html><!-- {comment} --><p>Hello</p></html>");
            let record = make_record(vec![], vec![("content-type", "text/html")], &body, 200);
            !findings_for_rule(&record, "info").is_empty()
        };
        for comment in [
            "admin menu",
            "/.token",
            "#admin-wrapper",
            "debug",
            "End Token",
            "hide-admin-bar-based-on-user-roles",
            r#"wp:group {"className":"admin-notice internal"}"#,
            "/wp:group internal",
        ] {
            assert!(!listed(comment), "{comment}");
        }
        for comment in [
            "admin: kim",
            "password hunter2",
            "internal route /admin",
            "/internal/debug.php",
            "token=abc",
            "debug@example.com",
            "TODO: admin",
        ] {
            assert!(listed(comment), "{comment}");
        }
    }

    // The same header was behind both, on each address of the API.
    #[test]
    fn an_answer_out_of_a_cache_is_one_finding() {
        let listed = |cache: &str, rule_off: &str| -> Vec<String> {
            let headers = vec![
                ("content-type", "application/json"),
                ("cache-control", "public, max-age=600"),
                ("x-cache", cache),
            ];
            let sent = vec![("cookie", "sessionid=Zk3vQ9pLx7Rt2WmN8sYb")];
            let body = r#"{"email":"alice@corp.test","phone":"010-0000-0000"}"#;
            let record = at(
                "example.com",
                "/api/me",
                make_record(sent, headers, body, 200),
            );
            let mut config = ScannerConfig::default();
            config.rules.insert(rule_off.to_string(), false);
            let found = scan_transaction(&record, &config).into_iter();
            found
                .map(|finding| finding.title)
                .filter(|title| title.contains("ache"))
                .collect()
        };
        let public = "Cache-Control: public with session or authorization indicators";
        assert_eq!(listed("HIT", "jwt"), [served::SHARED_CACHE]);
        assert_eq!(listed("HIT", "auth"), [public]);
        assert_eq!(listed("MISS", "jwt"), [public]);
    }

    // The API of a host for code answers with commits, as it should.
    #[test]
    fn the_commits_of_a_repository_that_an_api_serves_are_none() {
        let commit = r#"[{"sha":"9f86d081884c7d659a2f","commit":{"author":{"name":"kim"},"message":"x"},"author":{}}]"#;
        let listed = |path: &str| {
            let record = make_record(
                vec![],
                vec![("content-type", "application/json")],
                commit,
                200,
            );
            let record = at("example.com", path, record);
            findings_for_rule(&record, "info")
                .iter()
                .any(|it| it.title.starts_with("Git commit"))
        };
        assert!(!listed("/repos/a/b/commits?per_page=30"));
        assert!(!listed("/api/v3/repos/a/b/commits/main"));
        assert!(!listed("/api/v1/repos/a/b/git/commits"));
        assert!(listed("/version.json"));
        assert!(listed("/api/build"));
    }

    // One endpoint asked for in five spellings was five findings.
    #[test]
    fn an_endpoint_has_one_finding_however_its_path_is_written() {
        let title = "Spring Boot Actuator exposed";
        let index = |path: &str| {
            let body = format!(
                r#"{{"_links":{{"self":{{"href":"https://example.com{path}","templated":false}},"env":{{"href":"https://example.com{path}/env","templated":false}}}}}}"#
            );
            at("example.com", path, json_answer(&body))
        };
        let same = [
            "/shop/manage",
            "//shop/manage/",
            "/shop/%6danage",
            "/x/../shop/./manage",
            "/shop;v=1/manage;a=b",
        ];
        assert_eq!(found(&same.map(index), title).len(), 1);
        assert_eq!(
            found(&["/shop/manage", "/pay/manage"].map(index), title).len(),
            2
        );
    }

    #[test]
    fn an_api_description_is_one_finding_with_its_addresses() {
        let title = "Swagger/OpenAPI spec exposed";
        let spec = |host: &str, path: &str, name: &str, route: &str| {
            let body = format!(
                r#"{{"openapi":"3.0.1","info":{{"title":"{name}","version":"1.2"}},"servers":[{{"url":"https://{host}"}}],"paths":{{"{route}":{{}}}}}}"#
            );
            at(host, path, json_answer(&body))
        };
        let listed = found(
            &[
                spec("api.example.com", "/v3/api-docs", "Shop", "/orders/{id}"),
                spec(
                    "api.example.com",
                    "/v3/api-docs?group=a",
                    "Shop",
                    "/orders/{id}",
                ),
                spec(
                    "api.example.com",
                    "/docs/openapi.json",
                    "Shop",
                    "/orders/{id}",
                ),
                spec(
                    "api-dev.example.com",
                    "/v3/api-docs",
                    "Shop",
                    "/orders/{id}",
                ),
            ],
            title,
        );
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].evidence, "Shop");
        assert!(
            listed[0].detail.contains("/orders/{id}"),
            "{}",
            listed[0].detail
        );
        assert_eq!(
            listed[0].also_at,
            [
                "api.example.com/docs/openapi.json",
                "api-dev.example.com/v3/api-docs"
            ]
        );
        // Another API with the same default title, another site, and one that
        // describes nothing.
        let others = [
            spec(
                "api.example.com",
                "/v3/api-docs",
                "OpenAPI definition",
                "/a",
            ),
            spec(
                "api.example.com",
                "/v3/api-docs",
                "OpenAPI definition",
                "/b",
            ),
            spec(
                "api.example.org",
                "/v3/api-docs",
                "OpenAPI definition",
                "/b",
            ),
        ];
        assert_eq!(found(&others, title).len(), 3);
        let empty = r#"{"openapi":"3.0.1","info":{"title":"Shop"},"paths":{}}"#;
        assert!(found(&[json_answer(empty)], title).is_empty());
        let yaml = "openapi: 3.0.0\ninfo:\n  title: Shop\npaths:\n  /orders:\n    get:\n";
        let yaml = found(
            &[make_record(
                vec![],
                vec![("content-type", "text/plain")],
                yaml,
                200,
            )],
            title,
        );
        assert_eq!(yaml[0].evidence, "Shop");
    }

    // The same cause on another host goes to the finding that is listed, live
    // as in a rescan, and a load of an older list folds it.
    #[tokio::test]
    async fn a_listed_finding_takes_the_other_hosts_of_its_site() {
        let key = |host: &str| {
            let body = concat!(r#"{"clientSecret":"Zk3vQ9pLx7Rt2WmN"#, r#"8sYb"}"#);
            let title = "Secret/Token pattern detected in response";
            let mut it = found(&[at(host, "/config", json_answer(body))], title);
            it.pop().expect("a secret")
        };
        let store = ScannerStore::new(100);
        assert!(store.push(key("www.example.com")).await);
        assert!(store.push(key("m.example.org")).await, "another site");
        let generation = store.clear_generation();
        assert!(store.add_address(&key("m.example.com"), generation).await);
        assert!(!store.add_address(&key("m.example.com"), generation).await);
        assert!(!store.add_address(&key("www.example.com"), generation).await);
        assert!(
            !store
                .add_address(&key("api.example.com"), generation + 1)
                .await
        );
        let list = store.snapshot(None).await;
        assert_eq!(list[1].also_at, ["m.example.com"]);
        assert_eq!(store.list(None).await[1].also_at, ["m.example.com"]);

        let mut hidden = key("www.example.com");
        hidden.hidden = true;
        let older = vec![hidden, key("m.example.com"), key("api.example.com")];
        let store = ScannerStore::from_findings(100, older);
        let list = store.snapshot(None).await;
        assert_eq!(list.len(), 1);
        assert!(list[0].hidden);
        assert_eq!(list[0].also_at, ["m.example.com", "api.example.com"]);
        // One host in Scope must be found among those of a large site.
        for number in 0..MAX_ADDRESSES + 10 {
            let host = format!("s{number}.example.com");
            let added = store.add_address(&key(&host), 0).await;
            assert_eq!(added, number < MAX_ADDRESSES - 2, "{number}");
            assert!(added || number >= 100, "{number}");
        }
        assert_eq!(store.snapshot(None).await[0].also_at.len(), MAX_ADDRESSES);
    }

    // A version before listed a missing header for each host. The person hid it
    // on one of them, and another host's was found later.
    #[tokio::test]
    async fn what_was_hidden_on_one_host_stays_hidden_for_the_site() {
        let title = "Missing Strict-Transport-Security";
        let page = |host: &str| {
            let page = make_record(vec![], vec![("content-type", "text/html")], "<p>", 200);
            at(host, "/", page)
        };
        let of = |host: &str| found(&[page(host)], title).remove(0);
        let mut hidden = of("www.example.com");
        hidden.hidden = true;
        let saved = vec![
            of("api.example.com"),
            of("shop.example.org"),
            hidden.clone(),
            of("m.example.com"),
        ];
        let store = ScannerStore::from_findings(100, saved);
        let counts = (store.count().await, store.hidden_count().await);
        assert_eq!(counts, (1, 1), "after the start");
        assert_eq!(store.list(None).await[0].host, "shop.example.org");
        let put_away = store.list_hidden(None).await;
        let mut hosts = put_away[0].also_at.clone();
        hosts.push(put_away[0].host.clone());
        hosts.sort();
        assert_eq!(
            hosts,
            ["api.example.com", "m.example.com", "www.example.com"]
        );

        // Found again by a live scan and by a rescan.
        assert!(!store.push(of("api.example.com")).await);
        let sites = ["api.example.com", "www.example.com", "shop.example.org"];
        let again = found(&sites.map(page), title);
        let kept = store.snapshot(None).await;
        let kept = kept.into_iter().filter(|it| it.hidden);
        store.replace_all(kept.chain(again).collect()).await;
        assert_eq!((store.count().await, store.hidden_count().await), (1, 1));
        assert_eq!(store.list(None).await[0].host, "shop.example.org");
    }

    // Forty pages with one password are one finding, and two at one address two.
    #[tokio::test]
    async fn a_password_is_one_finding_of_a_host_wherever_it_stands() {
        let field =
            |value: &str| format!(r#"<input type="password" name="password" value="{value}">"#);
        let setting = |value: &str| format!(r#"[{{"name":"DB_PASSWORD","value":"{value}"}}]"#);
        let page = |host: &str, path: &str, kind: &str, body: &str| {
            let mut record = at(
                host,
                path,
                make_record(vec![], vec![("content-type", kind)], body, 200),
            );
            record.id = Uuid::new_v4();
            record
        };
        let html =
            |path: &str, value: &str| page("a.example.com", path, "text/html", &field(value));
        let json = |path: &str, value: &str| {
            page("a.example.com", path, "application/json", &setting(value))
        };
        let (one, two, three) = ("Gr33n-Kettle-77", "Blue.Teapot.88", "Red&Spoon-99");
        let mut records = vec![
            json("/api/config?env=dev", one),
            json("/api/config?env=prod", two),
            json("/projects/1/env", three),
            // The same ones on more pages, by another rule too, and as HTML
            // writes a sign.
            json("/projects/2/env", two),
            html("/ftp", "Red&amp;Spoon-99"),
            page("b.example.com", "/ftp", "text/html", &field(one)),
        ];
        records.extend((0..40).map(|it| html(&format!("/blog/post-{it}"), one)));
        let session = Uuid::new_v4();
        let of_a_password = |it: &ScannerFinding| PASSWORDS_BY_NAME.contains(&&*it.title);
        let mut rescan = Rescan::new(ScannerConfig::default()).for_session(session);
        let live = ScannerStore::new(100);
        for record in &records {
            rescan.scan(record);
            for finding in scan_for_session(session, record, &ScannerConfig::default()) {
                if of_a_password(&finding) && !live.push(finding.clone()).await {
                    live.add_address(&finding, 0).await;
                }
            }
        }
        let (mut again, _) = rescan.finish();
        again.retain(of_a_password);
        let kept = live.snapshot(None).await;
        for found in [&again, &kept] {
            let told: Vec<_> = found
                .iter()
                .map(|it| (&*it.host, &*it.path, it.also_at.len()))
                .collect();
            assert_eq!(
                told,
                [
                    ("b.example.com", "/ftp", 0),
                    ("a.example.com", "/projects/1/env", 1),
                    ("a.example.com", "/api/config?env=prod", 1),
                    ("a.example.com", "/api/config?env=dev", 40),
                ]
            );
            assert_eq!(found[1].also_at, ["a.example.com/ftp"]);
        }

        // Hidden, it stays so after a rescan and a restart. The other one with
        // the same name does not go with it.
        let hidden = kept.last().unwrap().id;
        live.set_hidden(&[hidden], true).await;
        let mut all: Vec<_> = live.snapshot(None).await;
        all.retain(|it| it.hidden);
        all.extend(again);
        live.replace_all(all).await;
        assert_eq!((live.count().await, live.hidden_count().await), (3, 1));
        let saved = serde_json::to_string(&live.snapshot(None).await).unwrap();
        let loaded = ScannerStore::from_findings(100, serde_json::from_str(&saved).unwrap());
        assert_eq!((loaded.count().await, loaded.hidden_count().await), (3, 1));
        let push = |record: &TransactionRecord| {
            let mut found = scan_for_session(session, record, &ScannerConfig::default());
            found.retain(of_a_password);
            loaded.push(found.remove(0))
        };
        assert!(!push(&records[0]).await);
        assert!(push(&json("/api/config?env=dev", "White-Fork-66")).await);

        // Nobody reads a word of one, nor what tells it from others.
        let read = serde_json::to_string(&loaded.get(hidden).await).unwrap();
        assert!(!read.contains("digest"), "{read}");
        for password in [one, two, three] {
            assert!(!saved.contains(password) && !saved.contains(&digest(Uuid::nil(), password)));
        }
        // Another session has another one.
        let digest_in = |session| {
            let found = scan_for_session(session, &records[0], &ScannerConfig::default());
            found.into_iter().find(of_a_password).unwrap().digest
        };
        assert_ne!(digest_in(session), digest_in(Uuid::new_v4()));

        // What an earlier version hid, without a digest, stays hidden.
        let mut earlier = kept.last().unwrap().clone();
        (earlier.digest, earlier.hidden) = (String::new(), true);
        let store = ScannerStore::from_findings(100, vec![earlier]);
        assert!(!store.push(kept.last().unwrap().clone()).await);
    }

    // A page that shows the login of its first administrator, and an API that gives it
    // out: the sample hid the other one.
    #[tokio::test]
    async fn the_sample_of_a_page_hides_no_password_that_is_given_out() {
        let login = r#""username":"admin","password":"Gr33n-Kettle-77""#;
        let page = format!("<h1>Set up</h1><pre><code>{{{login}}}</code></pre>");
        let html = vec![("content-type", "text/html")];
        let of = |path: &str, answer: TransactionRecord| {
            let found = found(&[at("www.example.com", path, answer)], PASSWORD);
            assert_eq!(found.len(), 1, "{path}");
            found.into_iter().next().unwrap()
        };
        let sample = of("/docs/setup", make_record(vec![], html.clone(), &page, 200));
        let more = of("/docs/more", make_record(vec![], html, &page, 200));
        let given = of("/api/settings", json_of(&format!("{{{login}}}")));
        assert_eq!(
            (&sample.severity, &given.severity),
            (&Severity::Low, &Severity::High)
        );
        assert_eq!(sample.evidence, given.evidence);
        let store = ScannerStore::new(100);
        assert!(store.push(sample.clone()).await);
        assert!(store.push(given.clone()).await);
        assert!(!store.push(more.clone()).await);
        // Put away by the person, in a session of an earlier version too, whose findings
        // are the same but for this.
        let hidden = ScannerFinding {
            hidden: true,
            ..sample
        };
        let store = ScannerStore::from_findings(100, vec![hidden]);
        assert!(!store.push(more).await);
        assert!(store.push(given).await);
        assert_eq!((store.count().await, store.hidden_count().await), (1, 1));
    }

    // What came first must not hide what is worse, nor one password another.
    #[tokio::test]
    async fn a_password_that_is_listed_hides_no_other_finding() {
        let settings = |values: &[&str]| {
            let of = |it: (usize, &&str)| serde_json::json!({ "name": format!("DB{}_PASSWORD", it.0), "value": it.1 });
            let all: Vec<_> = values.iter().enumerate().map(of).collect();
            serde_json::to_string(&all).unwrap()
        };
        let map = serde_json::json!({ "version": 3, "sources": ["webpack://shop/./src/db.ts"],
                "sourcesContent": ["export const smtpPassword = 'Gr33n-Kettle-77';"],
                "names": [], "mappings": "AAAA" })
        .to_string();
        let log = |values: &[&str]| {
            let of = |it: &&str| format!("+ sshpass -p {it} ssh a\n");
            values.iter().map(of).collect::<String>()
        };
        let form = |values: &[&str]| {
            let of =
                |it: &&str| format!("<input type=\"password\" name=\"password\" value=\"{it}\">");
            values.iter().map(of).collect::<String>()
        };
        let table = |values: &[&str]| {
            let of = |it: &&str| format!("7,ann@example.com,{it}\n");
            "id,email,password\n".to_string() + &values.iter().map(of).collect::<String>()
        };
        let (json, text, html, csv) = ("application/json", "text/plain", "text/html", "text/csv");
        let (one, two) = ("Gr33n-Kettle-77", "Blue.Teapot.88");
        let users =
            |page: usize| table(&[&format!("Red{page}Spoon!9"), &format!("{page}Fork*White")]);
        let rows = |path: &str, kind: &'static str, body: String| (path.to_string(), kind, body);
        // The first finding is put away, and `left` are listed.
        for (says, answers, left) in [
            (
                "a setting after the Medium of a map",
                vec![
                    rows("/a.js.map", json, map),
                    rows("/env", json, settings(&[one])),
                ],
                1,
            ),
            (
                "a second setting",
                vec![
                    rows("/1/env", json, settings(&[one])),
                    rows("/2/env", json, settings(&[one, two])),
                ],
                1,
            ),
            (
                "a second command",
                vec![
                    rows("/1/log", text, log(&[one])),
                    rows("/2/log", text, log(&[one, two])),
                ],
                1,
            ),
            (
                "a second field",
                vec![
                    rows("/1", html, form(&[one])),
                    rows("/2", html, form(&[one, two])),
                ],
                1,
            ),
            (
                "the same two in another order",
                vec![
                    rows("/1/env", json, settings(&[one, two])),
                    rows("/2/env", json, settings(&[two, one])),
                ],
                0,
            ),
            (
                "the pages of a table",
                (0..12)
                    .map(|it| rows(&format!("/users.csv?page={it}"), csv, users(it)))
                    .collect(),
                0,
            ),
            (
                "an answer that has another password each time",
                (0..12)
                    .map(|it| rows("/env", json, settings(&[&format!("Red{it}Spoon!9")])))
                    .collect(),
                2,
            ),
            (
                "the pages of a list with three of them on each",
                (0..8)
                    .map(|page| {
                        let of = |it: usize| {
                            serde_json::json!({ "id": it, "password": format!("Red{page}Spoon{it}") })
                        };
                        let path = format!("/users?page={page}");
                        rows(&path, json, serde_json::json!([of(1), of(2), of(3)]).to_string())
                    })
                    .collect(),
                2,
            ),
        ] {
            let session = Uuid::new_v4();
            let of_a_password = |it: &ScannerFinding| {
                PASSWORDS_BY_NAME.contains(&&*it.title) || it.title == PASSWORD
            };
            let live = ScannerStore::new(100);
            let mut rescan = Rescan::new(ScannerConfig::default()).for_session(session);
            for (path, kind, body) in answers {
                let answer = make_record(vec![], vec![("content-type", kind)], &body, 200);
                let mut record = at("a.example.com", &path, answer);
                record.id = Uuid::new_v4();
                rescan.scan(&record);
                for finding in scan_for_session(session, &record, &ScannerConfig::default()) {
                    if of_a_password(&finding) {
                        let id = finding.id;
                        live.push(finding).await;
                        if live.hidden_count().await == 0 {
                            live.set_hidden(&[id], true).await;
                        }
                    }
                }
            }
            assert_eq!(live.count().await, left, "{says}");
            let (mut again, _) = rescan.finish();
            again.retain(of_a_password);
            assert_eq!(again.len(), left + 1, "{says}, after a rescan");
        }
    }

    // The evidence is the name before a password, so it says nothing of whether
    // two are the same one. What a person hides is the one that they saw.
    #[tokio::test]
    async fn two_passwords_under_one_name_are_two_findings() {
        let map = |value: &str| {
            serde_json::json!({ "version": 3, "sources": ["webpack://shop/./src/db.ts"],
                    "sourcesContent": [format!("export const dbPassword = '{value}';")],
                    "names": [], "mappings": "AAAA" })
            .to_string()
        };
        let key = |value: &str| {
            let key = format!("-----BEGIN PRIVATE KEY-----\n{}", value.repeat(30));
            serde_json::json!({ "tls.key": STANDARD.encode(key) }).to_string()
        };
        let table = |value: &str| format!("id,email,password\n1,ann@example.com,{value}\n");
        let of = |form: &'static str| move |value: &str| form.replace("VALUE", value);
        type Body = Box<dyn Fn(&str) -> String>;
        let kinds: [(&str, &str, Body); 7] = [
            (credentials::IN_A_TABLE, "text/csv", Box::new(table)),
            (
                credentials::IN_A_SETTING,
                "application/json",
                Box::new(of(r#"[{"name":"DB_PASSWORD","value":"VALUE"}]"#)),
            ),
            (
                credentials::IN_A_FORM,
                "text/html",
                Box::new(of(
                    r#"<input type="password" name="password" value="VALUE">"#,
                )),
            ),
            (
                credentials::OF_A_COMMAND,
                "text/plain",
                Box::new(of("+ mysql -h db -u root -pVALUE shop\n")),
            ),
            (
                credentials::IN_XML,
                "text/xml",
                Box::new(of("<config><password>VALUE</password></config>")),
            ),
            (credentials::IN_BASE64, "application/json", Box::new(key)),
            (credentials::IN_A_MAP, "application/json", Box::new(map)),
        ];
        for (title, kind, body) in kinds {
            let one = |host: &str, path: &str, value: &str| {
                let answer = make_record(vec![], vec![("content-type", kind)], &body(value), 200);
                let mut found = found(&[at(host, path, answer)], title);
                assert_eq!(found.len(), 1, "{title}");
                found.remove(0)
            };
            let first = one("a.example.com", "/conf/shop", "Gr33n-Kettle-77");
            let store = ScannerStore::new(100);
            let id = first.id;
            assert!(store.push(first).await);
            store.set_hidden(&[id], true).await;
            // Another file, and another host of the site.
            let other = one("a.example.com", "/conf/admin", "Blue.Teapot.88");
            assert!(store.push(other).await, "{title}");
            let other = one("b.example.com", "/conf/shop", "Blue.Teapot.88");
            assert!(store.push(other).await, "{title}");
            // The same one again.
            let again = one("a.example.com", "/conf/shop?a=1", "Gr33n-Kettle-77");
            assert!(!store.push(again).await, "{title}");
            assert_eq!(store.count().await, 2, "{title}");
        }
    }

    #[tokio::test]
    async fn answers_of_two_hosts_that_come_at_once_are_one_finding_with_both() {
        let key = |host: &str| {
            let body = concat!(r#"{"clientSecret":"Zk3vQ9pLx7Rt2WmN"#, r#"8sYb"}"#);
            let title = "Secret/Token pattern detected in response";
            let mut it = found(&[at(host, "/config", json_answer(body))], title);
            it.pop().expect("a secret")
        };
        let data_dir = std::env::temp_dir().join(format!("sniper-two-hosts-{}", Uuid::new_v4()));
        let state = crate::state::AppState::new(crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let session = state.session().await;
        let generation = session.scanner.clear_generation();
        // Neither is listed when the other is looked for.
        let held = session.scanner.entries.write().await;
        let one = session.list_finding(key("www.example.com"), generation);
        let two = session.list_finding(key("m.example.com"), generation);
        let release = async {
            tokio::task::yield_now().await;
            drop(held);
        };
        let (one, two, ()) = tokio::join!(one, two, release);
        assert!(one.is_some() && two.is_none());
        let listed = session.scanner.list(None).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].also_at, ["m.example.com"]);
        drop((session, state));
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // One cookie of a site goes to each of its hosts, and each sign-in makes
    // another: that a kind of token does not expire is one thing.
    #[test]
    fn a_token_without_expiration_is_one_hint_for_a_site() {
        let token = |claims: &str| {
            let part = |text: &str| URL_SAFE_NO_PAD.encode(text);
            format!("{}.{}.c2ln", part(r#"{"alg":"HS256"}"#), part(claims))
        };
        let sent = |host: &str, claims: &str| {
            let cookie = format!("sid={}", token(claims));
            at(
                host,
                "/",
                make_record(vec![("cookie", &cookie)], vec![], "", 200),
            )
        };
        let title = "JWT without expiration";
        let same = [
            sent("a.example.com", r#"{"uid":1,"iat":1}"#),
            sent("b.example.com", r#"{"uid":1,"iat":1}"#),
            sent("b.example.com", r#"{"uid":1,"iat":2}"#),
        ];
        let listed = found(&same, title);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].severity, Severity::Info);
        let others = [
            sent("a.example.com", r#"{"uid":1}"#),
            sent("a.example.com", r#"{"uid":1,"role":"x"}"#),
            sent("a.example.org", r#"{"uid":1}"#),
        ];
        assert_eq!(found(&others, title).len(), 3);
    }

    // A header that is not there is a hint; a list of them is no finding.
    #[test]
    fn missing_headers_and_weak_policies_are_hints() {
        let page = make_record(
            vec![("sec-fetch-dest", "document")],
            vec![("set-cookie", "sessionid=Zk3vQ9pLx7Rt2WmN8sYb; Path=/")],
            "<html><body>hello</body></html>",
            200,
        );
        let severity: Vec<_> = scan_transaction(&page, &ScannerConfig::default())
            .into_iter()
            .map(|finding| (finding.title, finding.severity))
            .collect();
        for (title, expected) in [
            ("Missing Content-Security-Policy", Severity::Info),
            ("Missing Strict-Transport-Security", Severity::Info),
            ("Missing X-Frame-Options", Severity::Info),
            ("Cookie 'sessionid' missing HttpOnly flag", Severity::Low),
            ("Cookie 'sessionid' missing Secure flag", Severity::Low),
            (
                "Cookie 'sessionid' missing SameSite attribute",
                Severity::Info,
            ),
        ] {
            let of = severity.iter().find(|(it, _)| it == title);
            assert_eq!(of.map(|it| &it.1), Some(&expected), "{title}");
        }

        // A policy governs the scripts of a page, not of an image or an API.
        let policy = "script-src 'self' 'unsafe-inline' 'unsafe-eval'";
        for (sent_for, count) in [("document", 2), ("iframe", 2), ("empty", 0), ("image", 0)] {
            let record = make_record(
                vec![("sec-fetch-dest", sent_for)],
                vec![("content-security-policy", policy)],
                "<html></html>",
                200,
            );
            let weak = findings_for_rule(&record, "misconfig");
            assert_eq!(weak.len(), count, "{sent_for}: {weak:?}");
            assert!(weak.iter().all(|it| it.severity == Severity::Info));
        }
    }

    // An offset that fell into a letter of several bytes ended the scan of the
    // row: whoever runs the site could keep a row out of the scan.
    #[test]
    fn a_letter_of_several_bytes_beside_any_sign_ends_no_scan() {
        const JSON: &str = "application/json";
        const JS: &str = "application/javascript";
        const HTML: &str = "text/html";
        let setting = "Secret in a setting in response";
        let hash = "Password hash in response";
        let code = "One-time code or reset link in the answer";
        let secret = "Zk3vQ9pLx7Rt2WmN8sYb";
        let long = secret.repeat(3);
        let part = |text: &str| URL_SAFE_NO_PAD.encode(text);
        let supabase = format!(
            "{}.{}.{long}",
            part(r#"{"alg":"HS256"}"#),
            part(r#"{"iss":"supabase","ref":"a","role":"service_role"}"#)
        );
        let bcrypt = format!("$2y$10$N9qo8uLOickgx2ZMRZoMye{}", &long[..31]);
        let bodies = [
            (200, setting, JSON, format!(r#"{{"userSecret":"{secret}"}}"#)),
            (200, setting, JS, format!("a={{user_secret:'{secret}'}}")),
            (200, setting, JS, format!("var JWT_SECRET=`{secret}`;")),
            (200, setting, JS, format!("a={{appPrivateKey: \"{secret}\"}}")),
            (200, setting, JS, format!("a={{APP_PRIVATE_KEY:\"{secret}\"}}")),
            (200, setting, HTML, format!("<script>app_private_key=\"{secret}\"</script>")),
            (
                200,
                "Supabase service_role key in response",
                JS,
                format!("k=\"{supabase}\";"),
            ),
            (
                200,
                "Basic credentials in response",
                JS,
                format!("h={{Authorization:\"Basic {}\"}}", STANDARD.encode("svc:Nq72kLm0xZ")),
            ),
            (
                200,
                "Basic credentials in response",
                JS,
                "a=btoa(\"svc:Nq72kLm0xZ\")".to_string(),
            ),
            (200, hash, JSON, format!(r#"{{"passwordHash":"{bcrypt}"}}"#)),
            (200, hash, JSON, format!(r#"{{"hash":"$argon2id$v=19$m=65536,t=3,p=4${long}"}}"#)),
            (200, hash, JSON, format!(r#"{{"hash":"pbkdf2:sha256:600000${long}"}}"#)),
            (200, hash, JSON, format!(r#"{{"hash":"scrypt:32768:8:1${long}"}}"#)),
            (200, hash, JSON, format!(r#"{{"hash":"$P$B{}"}}"#, &long[..31])),
            (200, hash, JSON, format!(r#"{{"password_digest":"{}"}}"#, "9f86d081".repeat(8))),
            (200, code, JSON, r#"{"otp":"482913"}"#.to_string()),
            (200, code, JSON, r#"{"smsCode":482913}"#.to_string()),
            (200, code, JSON, format!(r#"{{"resetToken":"{secret}"}}"#)),
            (
                200,
                code,
                JSON,
                format!(r#"{{"resetUrl":"https://example.com/r?t={secret}"}}"#),
            ),
            (
                200,
                "Private key of a JWK in response",
                JSON,
                format!(r#"{{"keys":[{{"kty":"EC","d":"{long}"}}]}}"#),
            ),
            (
                200,
                "Private key of a JWK in response",
                JSON,
                format!(r#"{{"k":"{long}","kty":"oct"}}"#),
            ),
            (
                200,
                "Password detected in response",
                HTML,
                r#"<pre><code>{"password": "S3cur3P@ss!"}</code></pre>"#.to_string(),
            ),
            (
                200,
                "HTML comment contains 'password'",
                HTML,
                "<p>a</p><!-- password: hunter2 -->".to_string(),
            ),
            (
                200,
                "",
                HTML,
                "<!-- wp:group {\"a\":1} --><!-- /.admin-token -->".to_string(),
            ),
            (
                500,
                failures::QUERY,
                JSON,
                r#"{"error":"MongoServerError: unknown operator: $foo"}"#.to_string(),
            ),
            (
                200,
                "",
                JSON,
                r#"{"a":"It says\n\n`MongoServerError: x` and \"b\""}"#.to_string(),
            ),
            (
                500,
                "SQL error message in error response",
                "text/plain",
                "You have an error in your SQL syntax; check the manual that".to_string(),
            ),
            (
                500,
                "Python traceback in error response",
                "text/plain",
                "Traceback (most recent call last):\n  File \"/a.py\", line 3, in b\n    c()\nKeyError: 1"
                    .to_string(),
            ),
            (
                500,
                "PHP stack trace in response",
                JSON,
                r#"{"trace":[{"file":"/srv/a.php","line":31},{"file":"/srv/b.php","line":3}]}"#
                    .to_string(),
            ),
            (
                200,
                "Azure link can change a whole container",
                JS,
                format!("u='https://example.com/a?sv=1&sp=rwdl&sr=c&se=2027-01-01&sig={secret}'"),
            ),
            (
                200,
                "Signed link is good for years",
                JSON,
                format!(
                    r#"{{"u":"https://example.com/a?AWSAccessKeyId=A&Expires=4090000000&Signature={secret}"}}"#
                ),
            ),
            (
                200,
                "Upload policy allows any file name",
                JSON,
                format!(
                    r#"{{"policy":"{}"}}"#,
                    STANDARD.encode(r#"{"expiration":"2027","conditions":[["starts-with","$key",""]]}"#)
                ),
            ),
            (
                200,
                "Script writes a part of the address into the page",
                JS,
                "var q=new URLSearchParams(location.search).get('q');if(q){a.innerHTML='<b>'+q}"
                    .to_string(),
            ),
            (
                200,
                "Script trusts a message from any site",
                HTML,
                "<script>addEventListener('message',e=>{var d=e.data;a.innerHTML=d.b})</script>"
                    .to_string(),
            ),
            (
                200,
                "X-Forwarded-Host leads the links of the answer",
                HTML,
                "<a href=\"https://other.example.org/a\">a</a>".to_string(),
            ),
        ];
        let scan = |status: u16, kind: &str, body: &str| {
            let sent = vec![("X-Forwarded-Host", "other.example.org")];
            let record = make_record(sent, vec![("content-type", kind)], body, status);
            scan_transaction(&record, &ScannerConfig::default())
        };
        for (status, title, kind, body) in &bodies {
            let titles: Vec<_> = scan(*status, kind, body)
                .into_iter()
                .map(|it| it.title)
                .collect();
            assert!(
                title.is_empty() || titles.iter().any(|it| it == title),
                "{body}: {titles:?}"
            );
            for letter in [
                "비",
                "🔑",
                "\u{3000}\u{3000}",
                "\u{a0}\u{3000}",
                "\u{2003}",
                "\u{200b}",
            ] {
                for (at, _) in body.char_indices().chain([(body.len(), ' ')]) {
                    scan(
                        *status,
                        kind,
                        &format!("{}{letter}{}", &body[..at], &body[at..]),
                    );
                }
                // As far as a rule looks before and after a sign.
                for shift in 0..4 {
                    let (far, shift) = (letter.repeat(1600), &"abc"[..shift]);
                    scan(*status, kind, &format!("{far}{shift}{body}{shift}{far}"));
                }
            }
        }
        let paths = [
            "/login?password=Nq72kLm0xZ&old_password=Zk3vQ9pLx7",
            "/t?access_token=Zk3vQ9pLx7Rt2WmN8sYb&client_secret=Zk3vQ9pLx7Rt2WmN8sYb",
            "/a;jsessionid=Zk3vQ9pLx7Rt2WmN8sYb?pwd=Nq72kLm0xZ#id_token=Zk3vQ9pLx7",
        ];
        let scan = |path: &str| {
            let record = make_record(vec![], vec![], "", 200);
            scan_transaction(&at("example.com", path, record), &ScannerConfig::default());
        };
        for path in paths {
            for letter in [
                "비",
                "🔑",
                "\u{3000}\u{3000}",
                "\u{a0}\u{3000}",
                "\u{2003}",
                "\u{200b}",
            ] {
                for (at, _) in path.char_indices().chain([(path.len(), ' ')]) {
                    scan(&format!("{}{letter}{}", &path[..at], &path[at..]));
                }
                let far = letter.repeat(60);
                scan(&format!("/{far}{path}{far}"));
            }
        }
    }

    #[test]
    fn a_password_or_a_token_of_a_sign_in_counts_in_the_address() {
        let listed = |path: &str| {
            let record = at("example.com", path, make_record(vec![], vec![], "", 200));
            let mut found = findings_for_rule(&record, "auth");
            found.retain(|it| it.title.starts_with("Session/token parameter in URL"));
            found.pop()
        };
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiI3In0.Nq72kLm0xZNq72kLm0xZ";
        for (path, name, secret) in [
            (
                "/login?user=kim&password=Nq72kLm0xZ".to_string(),
                "password",
                "Nq72kLm0xZ",
            ),
            (
                "/login?userPw=1&passwd=Nq72%21m".to_string(),
                "passwd",
                "Nq72",
            ),
            (format!("/cb?id_token={jwt}"), "id_token", jwt),
            (
                "/t?refresh_token=Zk3vQ9pLx7Rt2WmN8sYb&x=1".to_string(),
                "refresh_token",
                "Zk3vQ9",
            ),
            (
                "/t?client_secret=Zk3vQ9pLx7Rt2WmN8sYb".to_string(),
                "client_secret",
                "Zk3vQ9",
            ),
        ] {
            let found = listed(&path).unwrap_or_else(|| panic!("{path}"));
            assert_eq!(
                found.title,
                format!("Session/token parameter in URL: {name}")
            );
            assert!(!found.evidence.contains(secret), "{}", found.evidence);
        }
        // The first secret ends it, whichever of them is listed.
        for (path, evidence) in [
            (
                "/login?password=first-Nq72&old_password=second-Zk3v",
                "/login?password=",
            ),
            (
                "/login?old_password=second-Zk3v&password=first-Nq72",
                "/login?old_password=",
            ),
            (
                "/t?refresh_token=Zk3vQ9pLx7Rt2WmN8sYb&client_secret=Nq72kLm0xZNq72kLm0xZ",
                "/t?refresh_token=",
            ),
            (
                "/t?x=1&Client_Secret=Nq72kLm0xZNq72kLm0xZ&id_token=Zk3vQ9pLx7Rt2WmN8sYb",
                "/t?x=1&Client_Secret=",
            ),
            (
                "/t?pass%77ord=Nq72kLm0xZ&client%5Fsecret=Zk3vQ9pLx7Rt2WmN8sYb",
                "/t?pass%77ord=",
            ),
            (
                "/t?next=%2Fa%3Fpassword%3DZk3vQ9&password=Nq72kLm0xZ",
                "/t?next=",
            ),
            (
                "/a;pwd=Zk3vQ9pLx7?access_token=abcDEF123456ghiJKL&password=Nq72kLm0xZ",
                "/a;pwd=",
            ),
            (
                "/a?access_token=abcDEF123456ghiJKL&password=Nq72kLm0xZ",
                "/a?access_token=abcDEF123456ghiJKL&password=",
            ),
        ] {
            let found = listed(path).unwrap_or_else(|| panic!("{path}"));
            assert_eq!(found.evidence, evidence, "{path}");
        }
        for path in [
            "/login?password=",
            "/login?password=1",
            "/login?password=********",
            "/login?password=password",
            "/help?topic=password",
            "/logout?id_token_hint=Zk3vQ9pLx7Rt2WmN8sYb",
            "/t?client_secret={client_secret}",
            "/t?client_secret=your_client_secret",
            // Guess parameters made it up.
            "/t?client_secret=7-k0123456789abcde",
            "/pay?client_secret=pi_3MtwBwLkdIwHu7ix28a3tqPa_secret_YrKJUKribcBj",
        ] {
            assert!(listed(path).is_none(), "{path}");
        }
    }

    // Four headers on each of eight hosts were 32 findings for one line in the
    // configuration of a proxy.
    #[test]
    fn what_each_host_of_a_site_leaves_out_is_one_finding_with_the_hosts() {
        let headers = vec![
            ("content-type", "text/html"),
            ("server", "nginx/1.22.1"),
            ("content-security-policy", "script-src 'unsafe-inline'"),
            ("set-cookie", "sessionid=Zk3vQ9pLx7Rt2WmN8sYb; Path=/"),
        ];
        let page = |host: &str, headers: Vec<(&str, &str)>| {
            let record = make_record(vec![], headers, "<html><body>hello</body></html>", 200);
            at(host, "/", record)
        };
        let hosts = ["www.example.com", "m.example.com", "shop.example.com"];
        let rows = hosts.map(|host| page(host, headers.clone()));
        for title in [
            "Missing Strict-Transport-Security",
            "Missing X-Content-Type-Options",
            "Missing X-Frame-Options",
            "Server version disclosure",
            "CSP allows unsafe-inline",
            "Cookie 'sessionid' missing HttpOnly flag",
            "Cookie 'sessionid' missing Secure flag",
            "Cookie 'sessionid' missing SameSite attribute",
        ] {
            let listed = found(&rows, title);
            assert_eq!(listed.len(), 1, "{title}");
            assert_eq!(listed[0].host, "www.example.com", "{title}");
            assert_eq!(
                listed[0].also_at,
                ["m.example.com", "shop.example.com"],
                "{title}"
            );
        }
        // Another site, another version, another cookie.
        let title = "Missing X-Frame-Options";
        let two = ["a.example.com", "a.example.org"].map(|host| page(host, vec![]));
        assert_eq!(found(&two, title).len(), 2);
        let two =
            ["nginx/1.22.1", "nginx/1.18.0"].map(|it| page("example.com", vec![("server", it)]));
        assert_eq!(found(&two, "Server version disclosure").len(), 2);
        // What only one host sends stays with it.
        let backend = ["a.example.com", "b.example.com"]
            .map(|host| page(host, vec![("x-backend-server", "web-1")]));
        assert_eq!(found(&backend, "X-Backend-Server header exposed").len(), 2);
    }

    // Without Cache-Control a cache keeps what tells it for how long.
    #[test]
    fn a_missing_cache_policy_counts_where_a_cache_would_keep_the_answer() {
        let listed = |more: &[(&str, &str)]| {
            let mut headers = vec![("content-type", "application/json")];
            headers.extend(more);
            let request = vec![("cookie", "sessionid=Zk3vQ9pLx7Rt2WmN8sYb")];
            let record = make_record(request, headers, r#"{"name":"Kim"}"#, 200);
            let findings = findings_for_rule(&record, "misconfig");
            findings
                .iter()
                .any(|it| it.title.starts_with("Missing Cache-Control"))
        };
        let (old, later) = (
            "Wed, 21 Oct 2015 07:28:00 GMT",
            "Wed, 21 Oct 2099 07:28:00 GMT",
        );
        assert!(listed(&[("last-modified", old)]));
        assert!(listed(&[("expires", later)]));
        assert!(!listed(&[]));
        assert!(!listed(&[("etag", "\"a\"")]));
        assert!(!listed(&[("last-modified", old), ("pragma", "no-cache")]));
        assert!(!listed(&[("last-modified", old), ("expires", "0")]));
        assert!(!listed(&[("last-modified", old), ("expires", old)]));
        assert!(!listed(&[
            ("last-modified", old),
            ("cache-control", "no-store")
        ]));
    }

    // Most answers with one address had the reader's own.
    #[test]
    fn addresses_of_several_people_are_a_finding_and_one_is_not() {
        let title = "Email address in response";
        let list = |path: &str, mails: &[&str]| {
            let users: Vec<_> = mails
                .iter()
                .map(|it| serde_json::json!({ "email": it }))
                .collect();
            at(
                "example.com",
                path,
                json_answer(&serde_json::json!({ "users": users }).to_string()),
            )
        };
        let (kim, lee) = ("kim@shop.test", "lee@shop.test");
        assert!(found(&[list("/me", &[kim])], title).is_empty());
        assert!(found(&[list("/me", &[kim, "KIM@shop.test", kim])], title).is_empty());
        assert!(found(&[list("/me", &[kim, "support@shop.test"])], title).is_empty());
        let pages = [
            list("/users?page=1", &[kim, lee]),
            list("/users?page=2", &["han@shop.test", "yoon@shop.test"]),
        ];
        let listed = found(&pages, title);
        assert_eq!(listed.len(), 1, "one endpoint");
        assert_eq!(listed[0].evidence, kim);
        assert!(listed[0].detail.contains('2'), "{}", listed[0].detail);
    }

    // Another site may read an answer only as far as it holds something: the
    // finding was on each tracker that a page used.
    #[test]
    fn a_cors_policy_counts_where_a_signed_in_answer_was_read() {
        let listed = |cookie: &str, body: &str, origin: &str| {
            let mut request = vec![("origin", origin)];
            if !cookie.is_empty() {
                request.push(("cookie", cookie));
            }
            let record = make_record(
                request,
                vec![
                    ("content-type", "application/json"),
                    ("access-control-allow-origin", origin),
                    ("access-control-allow-credentials", "true"),
                ],
                body,
                200,
            );
            findings_for_rule(&record, "cors")
                .pop()
                .map(|it| it.severity)
        };
        let (session, other) = (
            "sessionid=Zk3vQ9pLx7Rt2WmN8sYb",
            "https://partner.example.org",
        );
        let body = r#"{"name":"Kim"}"#;
        assert_eq!(listed(session, body, other), Some(Severity::Low));
        assert_eq!(listed("lang=ko", body, other), Some(Severity::Info));
        assert_eq!(listed("", body, other), None);
        assert_eq!(listed(session, "", other), None);
        assert_eq!(listed(session, body, "https://www.example.com"), None);
        // Any page can make a frame whose origin is null.
        assert_eq!(listed(session, body, "null"), Some(Severity::Medium));
        assert_eq!(listed("", body, "null"), None);
    }

    #[test]
    fn internal_addresses_of_an_answer_are_one_hint() {
        let title = "Internal IP address detected in response";
        let hosts = |path: &str, from: u8| {
            let nodes: Vec<_> = (from..from + 5)
                .map(|it| serde_json::json!({ "ip": format!("10.1.2.{it}") }))
                .collect();
            at(
                "example.com",
                path,
                json_answer(&serde_json::json!(nodes).to_string()),
            )
        };
        let listed = found(
            &[hosts("/nodes?page=1", 1), hosts("/nodes?page=2", 6)],
            title,
        );
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].severity, Severity::Info);
        assert_eq!(listed[0].evidence, "10.1.2.1");
        assert!(listed[0].detail.contains("4 more"), "{}", listed[0].detail);
        // What the client named, and a server that is itself inside.
        let mut asked = json_answer(r#"{"ip":"10.1.2.3"}"#);
        asked.path = "/lookup?ip=10.1.2.3".into();
        assert!(found(&[asked], title).is_empty());
        let inside = at("10.1.2.4:8080", "/", json_answer(r#"{"ip":"10.1.2.3"}"#));
        assert!(found(&[inside], title).is_empty());
    }

    // A list of monitors with a key each was forty findings.
    #[test]
    fn keys_of_one_kind_in_an_answer_are_one_finding() {
        let title = "API Key/Secret pattern detected in response";
        let keys: Vec<_> = (0..5)
            .map(|it| serde_json::json!({ "apiKey": format!("3f9a1c7e5b2d8f4a6c0e1b3d5f7a9c{it:02x}") }))
            .collect();
        let record = json_answer(&serde_json::json!(keys).to_string());
        let listed = found(&[record], title);
        assert_eq!(listed.len(), 1);
        assert!(listed[0].detail.contains("4 more"), "{}", listed[0].detail);

        // The token in an answer to an API call is the client's own; those of
        // several clients are not, and a secret is nobody's.
        let title = "Secret/Token pattern detected in response";
        let token = |it: u32| format!(r#"{{"accessToken":"Zk3vQ9pLx7Rt2WmN8sY{it}"}}"#);
        assert!(found(&[json_answer(&token(1))], title).is_empty());
        let several = format!("[{},{},{}]", token(1), token(2), token(3));
        assert_eq!(found(&[json_answer(&several)], title).len(), 1);
        let secret = concat!(r#"{"clientSecret":"Zk3vQ9pLx7Rt2WmN"#, r#"8sYb"}"#);
        assert_eq!(found(&[json_answer(secret)], title).len(), 1);
    }

    #[test]
    fn a_token_must_be_whole() {
        let titles = |body: &str| -> Vec<String> {
            let mut listed = findings_for_rule(&json_answer(body), "disclosure");
            listed.drain(..).map(|it| it.title).collect()
        };
        // The last six characters are the checksum of the thirty before them.
        let pat = concat!("ghp_", "zQWBuTSOoRi4A9spHcVY5ncnsDkxkJ0mLq17");
        assert_eq!(
            titles(pat),
            ["GitHub Personal Access Token detected in response"]
        );
        assert!(titles(&pat.replace("mLq17", "mLq18")).is_empty());
        // A longer one is of a form that has no such checksum.
        assert_eq!(titles(&format!("{pat}Ab")).len(), 1);
        // A run of zero bytes in Base64.
        let blob = format!("EAAC{}Zk3vQ9pLx7Rt2WmN8sYb", "A".repeat(100));
        assert!(titles(&blob).is_empty());
    }

    #[test]
    fn an_error_page_names_only_what_failed_there() {
        let titles = |body: &str, status: u16| -> Vec<String> {
            let mut record = json_answer(body);
            record.status = Some(status);
            let findings = scan_transaction(&record, &ScannerConfig::default());
            findings.into_iter().map(|it| it.title).collect()
        };
        for body in [
            r#"{"message":"JSON parse error: Unexpected character"}"#,
            r#"{"error":"Internal Server Error","message":"Fill in each line of the file."}"#,
        ] {
            assert_eq!(titles(body, 500), Vec::<String>::new(), "{body}");
        }
        let php = "Parse error: syntax error, unexpected '}' in /var/www/a.php on line 3";
        assert!(titles(php, 500)[0].contains("error"));
        // A health check that says what is down is that, not a database's error.
        let health = r#"{"status":"DOWN","components":{"redis":{"status":"DOWN","details":{"error":"RedisConnectionException"}}}}"#;
        assert_eq!(titles(health, 503), ["Spring Boot Actuator health exposed"]);
    }

    #[test]
    fn an_error_page_that_names_a_database_or_a_trace_shows_neither() {
        let titles = |kind: &str, body: &str| -> Vec<String> {
            let record = make_record(vec![], vec![("content-type", kind)], body, 404);
            let found = findings_for_rule(&record, "error").into_iter();
            found.map(|finding| finding.title).collect()
        };
        const HTML: &str = "text/html";
        const JSON: &str = "application/json";
        for (kind, body) in [
            (
                HTML,
                "<nav><a>Connect a database</a><a>MySQL</a><a>MongoDB</a></nav><h1>Error 404</h1>",
            ),
            (HTML, "<li>PostgreSQL</li><li>Tables</li><li>Queries</li>"),
            (
                HTML,
                "<li>SQLite</li><li>Redis connections</li><p>The page failed to load</p>",
            ),
            (HTML, "<p>Recent posts: How to connect to MySQL</p>"),
            (
                HTML,
                "<p>Recent posts: <a>Understanding a stack trace</a></p>",
            ),
            (
                JSON,
                r#"{"status":404,"error":"Not Found","message":"No plugin named mysql"}"#,
            ),
            (JSON, r#"{"error":"not_found","table":"redis"}"#),
        ] {
            assert_eq!(titles(kind, body), Vec::<String>::new(), "{body}");
        }
        for (body, title) in [
            ("MySQL error 1045 (28000)", "MySQL error disclosure"),
            ("MySQL server has gone away", "MySQL error disclosure"),
            (
                "Warning: mysql_fetch_array() expects parameter 1",
                "MySQL error disclosure",
            ),
            (
                "Failed to connect to MySQL: (2002)",
                "MySQL error disclosure",
            ),
            (
                "Can't connect to local MySQL server through socket",
                "MySQL error disclosure",
            ),
            ("SQLITE_ERROR: no such column: x", "SQLite error disclosure"),
            (
                "Could not connect to Redis at 127.0.0.1:6379",
                "Redis error disclosure",
            ),
            (
                "Redis connection to 127.0.0.1:6379 failed",
                "Redis error disclosure",
            ),
            (
                "org.postgresql.util.PSQLException: no such relation",
                "PostgreSQL error disclosure",
            ),
            ("Stack trace:\n#0 main", "Stack trace disclosure"),
            (
                "<h2>Stack trace</h2><pre>NullPointerException",
                "Stack trace disclosure",
            ),
        ] {
            let title = format!("{title} in error response");
            assert_eq!(titles("text/plain", body), [title], "{body}");
        }
    }

    #[test]
    fn an_internal_error_with_its_exception_is_one_hint_for_a_host() {
        let title = "Internal server error detail in error response";
        let failed = |path: &str| {
            let body =
                r#"{"error":"Internal Server Error","exception":"java.lang.NullPointerException"}"#;
            let mut record = at("example.com", path, json_answer(body));
            record.status = Some(500);
            record
        };
        let listed = found(&[failed("/a"), failed("/b")], title);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].severity, Severity::Info);
    }

    // Each has a mark that a rule looks at, at every few bytes, and none may
    // make it read the rest of the exchange again.
    #[test]
    fn a_rule_reads_an_answer_in_a_time_that_grows_with_its_size() {
        const CODE: &str = "<?php echo 1; ?>";
        let sent = "x".repeat(4 << 20) + CODE;
        let marks = |mark: &str| mark.repeat(100_000);
        let cases = [
            (
                "a key in Base64",
                "/",
                "",
                marks("LTAIabcdefghijklmnopqrst"),
            ),
            (
                "the address that was asked for",
                "/.git/",
                "",
                marks(" /.git/"),
            ),
            ("the code that was sent", "/", &sent, marks(CODE)),
            (
                "code in a script",
                "/",
                "",
                marks(&format!("<script>{CODE}</script>")),
            ),
            (
                "a password in no form",
                "/",
                "",
                marks("<input type=password>"),
            ),
            (
                "a password in a form",
                "/",
                "",
                "<form action=/in>".to_string() + &marks("<input type=password>"),
            ),
        ];
        let (send, came) = std::sync::mpsc::channel();
        let mut late: HashSet<&str> = cases.iter().map(|it| it.0).collect();
        for (why, path, sent, body) in cases {
            let mut record = make_record(vec![], vec![("content-type", "text/html")], &body, 200);
            record.path = path.into();
            record.request.body_preview = sent.into();
            record.request.body_size = sent.len();
            let send = send.clone();
            std::thread::spawn(move || {
                scan_transaction(&record, &ScannerConfig::default());
                let _ = send.send(why);
            });
        }
        drop(send);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while let Ok(why) =
            came.recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
        {
            late.remove(why);
        }
        assert!(late.is_empty(), "these take too long: {late:?}");
    }

    #[test]
    fn a_second_token_or_bucket_with_a_fault_of_its_own_is_a_second_finding() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        let sent = |host: &str, claims: serde_json::Value| {
            let part = |it: serde_json::Value| URL_SAFE_NO_PAD.encode(it.to_string());
            let header = part(serde_json::json!({ "alg": "HS256", "typ": "JWT" }));
            let token = format!(
                "Bearer {header}.{}.c2lnbmF0dXJlLW9mLXNhbXBsZQ",
                part(claims)
            );
            at(
                host,
                "/me",
                make_record(vec![("authorization", &token)], vec![], "", 200),
            )
        };
        let password = |id: u32| serde_json::json!({ "id": id, "password": "Rt58vBn2Zq" });
        let listed = found(
            &[
                sent("www.example.com", password(1)),
                sent(
                    "api.example.com",
                    serde_json::json!({ "apiKey": "Xk29pLm7Qw" }),
                ),
                // Another person's, with the same fault.
                sent("m.example.com", password(2)),
            ],
            leaks::SECRET_CLAIM,
        );
        assert_eq!(listed.len(), 2);
        assert!(listed[0].detail.ends_with("reads its apiKey."));
        assert_eq!(listed[1].also_at, ["m.example.com"]);

        let open = |path: &str| {
            let list = r#"<AccessControlPolicy><Grant><Grantee><URI>http://acs.example.com/groups/global/AllUsers</URI></Grantee><Permission>WRITE</Permission></Grant></AccessControlPolicy>"#;
            let kind = vec![("content-type", "application/xml")];
            at("s3.example.com", path, make_record(vec![], kind, list, 200))
        };
        let buckets = [open("/one?acl"), open("/two?acl"), open("/two?acl=")];
        assert_eq!(found(&buckets, served::OPEN_BUCKET).len(), 2);
    }

    // The first letters of a key in PKCS#8 say that it is one of RSA, and are
    // the same in most of them.
    fn private_key(rest: &str) -> String {
        format!(
            "{}\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSj\nAgEAAoIBAQ{rest}\n{}\n",
            concat!("-----BEGIN ", "PRIVATE KEY-----"),
            concat!("-----END ", "PRIVATE KEY-----"),
        )
    }

    #[test]
    fn two_private_keys_are_two_findings() {
        let title = "Private Key detected in response";
        let (one, two) = (private_key("C7sample"), private_key("Dq9sample"));
        let of = |host: &str, body: &str| {
            at(
                host,
                "/backup",
                make_record(vec![], vec![("content-type", "text/plain")], body, 200),
            )
        };
        let both = of("www.example.com", &format!("{one}{two}"));
        assert_eq!(found(&[both.clone()], title).len(), 2);
        // The same key on another host, as text and in JSON.
        let in_json = serde_json::json!({ "key": one }).to_string();
        let listed = found(&[both, of("api.example.com", &in_json)], title);
        assert_eq!(listed.len(), 2);
        let also_at: Vec<_> = listed.iter().map(|it| it.also_at.len()).collect();
        assert_eq!(also_at, [0, 1]);
        // It is shown where the key begins, and not with a part of it that only
        // this one has.
        let line = one.lines().next().unwrap();
        assert_eq!(listed[0].evidence.lines().next(), Some(line));
        assert_eq!(column_of_finding(&format!("  {line}"), &listed[0]), 2);
        assert!(!listed.iter().any(|it| it.evidence.contains("sample")));

        let account = |key: &str| {
            let account = serde_json::json!({ "type": "service_account", "private_key": key });
            json_answer(&account.to_string())
        };
        let title = "Google Cloud service account key detected in response";
        assert_eq!(found(&[account(&one), account(&two)], title).len(), 2);
    }

    // A session of an earlier version has it without what tells it from others.
    #[tokio::test]
    async fn a_private_key_that_was_listed_before_is_listed_once() {
        let title = "Private Key detected in response";
        let new = |rest: &str| {
            let answer = vec![("content-type", "text/plain")];
            let record = make_record(vec![], answer, &private_key(rest), 200);
            found(&[record], title).remove(0)
        };
        let old = || {
            let mut old = new("C7sample");
            let evidence: Vec<_> = old.evidence.lines().take(2).collect();
            old.evidence = evidence.join("\n");
            old.id = Uuid::new_v4();
            old
        };
        // One that is hidden stays so when it is found again.
        let mut hidden = old();
        hidden.hidden = true;
        let store = ScannerStore::from_findings(10, vec![hidden.clone()]);
        assert!(!store.push(new("C7sample")).await);
        store
            .replace_all(vec![hidden.clone(), new("C7sample")])
            .await;
        assert_eq!((store.count().await, store.hidden_count().await), (0, 1));
        let mut again = Rescan::new(ScannerConfig::default()).beside(&[hidden]);
        let answer = vec![("content-type", "text/plain")];
        again.scan(&make_record(vec![], answer, &private_key("C7sample"), 200));
        assert!(!again.finish().0.iter().any(|it| it.title == title));

        // The one that is found again is the one that a rescan keeps.
        let (found, listed) = (new("C7sample"), old());
        store
            .replace_all(vec![found.clone(), new("Dq9sample"), listed])
            .await;
        assert_eq!(store.count().await, 2);
        assert_eq!(store.snapshot(None).await[0].id, found.id);

        // It takes the place of one whose request is gone.
        let listed = old();
        let store = ScannerStore::from_findings(10, vec![listed.clone()]);
        let found = new("C7sample");
        assert_eq!(store.listed_request(&found).await, Some(listed.record_id));
        let generation = store.clear_generation();
        let id = store
            .replace_listed(found.clone(), listed.record_id, generation)
            .await;
        assert_eq!(id, Some(listed.id));
        assert_eq!(store.listed_request(&found).await, Some(found.record_id));
        assert!(store.push(new("Dq9sample")).await);
        assert!(!store.push(found).await);
        assert_eq!(store.count().await, 2);
    }

    // Somebody called a Low one no bug. What is found since is not what they saw.
    #[tokio::test]
    async fn an_edit_holds_only_for_the_severity_that_it_was_made_for() {
        let mut low = finding("Any site can read this answer");
        (low.rule_id, low.category) = ("agent:other_site".into(), "other_site".into());
        low.edit = Some(FindingEdit {
            severity: Some(Severity::Info),
            note: Some("Not a bug.".into()),
            ..Default::default()
        });
        let again = |severity| {
            let mut again = low.clone();
            (again.id, again.record_id) = (Uuid::new_v4(), Uuid::new_v4());
            (again.severity, again.edit) = (severity, None);
            again
        };
        let store = ScannerStore::from_findings(10, vec![low.clone()]);
        let found = |finding: ScannerFinding| {
            let store = &store;
            async move {
                let gone = store.listed_request(&finding).await.unwrap();
                let id = store
                    .replace_listed(finding, gone, store.clear_generation())
                    .await;
                store.get(id.unwrap()).await.unwrap().read()
            }
        };
        let same = found(again(Severity::Low)).await;
        assert_eq!(
            (same.finding.id, same.finding.severity),
            (low.id, Severity::Info)
        );
        assert_eq!(same.original.unwrap().severity, Some(Severity::Low));
        let worse = found(again(Severity::High)).await;
        assert_eq!(worse.finding.severity, Severity::High);
        assert_eq!((&*worse.note, worse.original), ("Not a bug.", None));

        // As a rescan puts them together: what was edited, what is found today,
        // and once more the edited one where its request is gone.
        let one = |all: Vec<ScannerFinding>| {
            let mut all = distinct_findings(all);
            assert_eq!(all.len(), 1);
            all.remove(0)
        };
        let today = one(vec![low.clone(), again(Severity::High), low.clone()]);
        assert_eq!((today.id, today.severity_now()), (low.id, &Severity::High));
        let today = one(vec![low.clone(), again(Severity::Low)]);
        assert_eq!((today.id, today.severity_now()), (low.id, &Severity::Info));
        assert_ne!(today.record_id, low.record_id);

        // What somebody has just written is what the list says.
        let mut guess = finding("Idor");
        (guess.rule_id, guess.category) = ("agent:you".into(), YOU.into());
        let mut written = guess.clone();
        guess.edit = Some(FindingEdit {
            title: Some("Orders of others".into()),
            severity: Some(Severity::Info),
            note: Some("Test data.".into()),
        });
        (written.record_id, written.detail) = (Uuid::new_v4(), "Alice reads Bob's.".into());
        store.replace_all(vec![guess]).await;
        let read = found(written).await;
        assert_eq!(
            (&*read.finding.title, &*read.finding.detail),
            ("Idor", "Alice reads Bob's.")
        );
        assert_eq!(
            (read.finding.severity, read.original),
            (Severity::Low, None)
        );
    }

    #[test]
    fn a_redirect_within_the_site_is_not_open() {
        let title = "Possible open redirect";
        let sent = |host: &str, to: &str| {
            let mut record = make_record(vec![], vec![("location", to)], "", 302);
            record.path = format!("/go?continue={to}");
            at(host, &record.path.clone(), record)
        };
        let within = sent("accounts.example.com", "https://mail.example.com/");
        assert!(found(&[within], title).is_empty());
        let out = sent("accounts.example.com", "https://example.org/");
        assert_eq!(found(&[out], title).len(), 1);
    }

    #[test]
    fn a_banner_of_a_vendor_or_one_that_never_changes_is_no_version() {
        for (banner, count) in [
            ("nginx/1.24.0", 1),
            ("gvs 1.0", 0),
            ("Microsoft-HTTPAPI/2.0", 0),
            ("Microsoft-IIS/10.0", 1),
        ] {
            let record = make_record(vec![], vec![("server", banner)], "", 200);
            assert_eq!(
                findings_for_rule(&record, "server").len(),
                count,
                "{banner}"
            );
        }
    }

    #[test]
    fn a_document_that_is_exposed_shows_what_it_is() {
        let commit = r#"{"sha":"3f9a1c7e5b2d8f4a6c0e1b3d5f7a9c0d1e2f3a4b","commit":{"author":{"name":"Kim"}},"author":{}}"#;
        let wsdl = r#"<wsdl:definitions name="Orders" xmlns:wsdl="http://schemas.xmlsoap.org/wsdl/"></wsdl:definitions>"#;
        for (body, title, evidence) in [
            (
                commit,
                "Git commit metadata exposed",
                "3f9a1c7e5b2d8f4a6c0e1b3d5f7a9c0d1e2f3a4b",
            ),
            (
                wsdl,
                "WSDL service definition exposed",
                r#"<wsdl:definitions name="Orders""#,
            ),
        ] {
            let listed = found(&[json_answer(body)], title);
            assert!(listed[0].evidence.starts_with(evidence), "{:?}", listed[0]);
        }
    }

    // Version 0.5.1 gave the same page another title.
    #[tokio::test]
    async fn an_error_that_was_hidden_stays_so_under_another_title() {
        let body = "<title>KeyError: 'id' // Werkzeug Debugger</title><script>EVALEX = true,";
        let mut page = at("example.com", "/orders/7", json_answer(body));
        page.status = Some(500);
        page.response.as_mut().unwrap().headers[0].value = "text/html".into();
        let mut rescan = Rescan::new(ScannerConfig::default());
        rescan.scan(&page);
        let is_an_error = |it: &ScannerFinding| it.category == "error";
        let found: Vec<_> = (rescan.finish().0.into_iter())
            .filter(is_an_error)
            .collect();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Werkzeug console exposed");
        let mut older = found[0].clone();
        older.id = Uuid::new_v4();
        older.title = "Flask/Werkzeug debugger exposed in error response".into();
        older.hidden = true;
        let store = ScannerStore::from_findings(10, vec![older.clone()]);
        // A rescan puts what is hidden before what it found.
        store
            .replace_all(vec![older.clone(), found[0].clone()])
            .await;
        assert_eq!((store.count().await, store.hidden_count().await), (0, 1));
        // One of another page is another matter.
        let mut other = found[0].clone();
        other.record_id = Uuid::new_v4();
        store.replace_all(vec![older, other]).await;
        assert_eq!((store.count().await, store.hidden_count().await), (1, 1));
    }

    #[test]
    fn a_listing_of_express_and_a_status_of_php_fpm_are_listed() {
        let listing =
            "<title>listing directory /files/</title><ul id=\"files\" class=\"view-tiles\"><li>";
        let pool = "pool:                 www\nprocess manager:      dynamic\nstart since:          5289\n";
        for (body, title) in [
            (listing, "Directory listing enabled"),
            (pool, "PHP-FPM status exposed"),
        ] {
            let record = at("example.com", "/x", json_answer(body));
            assert_eq!(found(&[record], title).len(), 1, "{title}");
        }
        for body in [
            "<title>listing directory services</title><ul id=\"files\">",
            "<p>The page begins with pool: www\nprocess manager: dynamic",
        ] {
            let record = at("example.com", "/x", json_answer(body));
            for title in ["Directory listing enabled", "PHP-FPM status exposed"] {
                assert!(
                    found(std::slice::from_ref(&record), title).is_empty(),
                    "{body}"
                );
            }
        }
    }
}
