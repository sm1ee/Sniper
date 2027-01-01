use std::{
    borrow::Borrow,
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, RwLock,
    },
    thread,
};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::{oneshot, Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard, OwnedMutexGuard};
use tracing::warn;
use uuid::Uuid;

use crate::{
    api::validate_workspace_state,
    event_log::{EventLevel, EventLogEntry, EventLogStore},
    fuzzer::{FuzzerAttackRecord, FuzzerStore},
    intercept::{InterceptQueue, ResponseInterceptQueue},
    match_replace::{MatchReplaceRule, MatchReplaceScope, MatchReplaceStore, MatchReplaceTarget},
    model::{
        compact_annotation_client_versions_for_insert, TransactionRecord, WebSocketFrameRecord,
        WebSocketSessionRecord,
    },
    runtime::{RuntimeSettings, RuntimeSettingsSnapshot},
    scanner::{ScannerConfig, ScannerFinding, ScannerStore, Severity},
    sequence::{SequenceDefinition, SequenceRunRecord, SequenceStore},
    store::{
        normalize_storage_sequences, transaction_journal_checkpoint_path, NullableStringPatch,
        TransactionJournalEntry, TransactionStore,
    },
    websocket::{
        saved_frame_count, sessions_with_live_preserved, trim_frame_overflow, WebSocketStore,
    },
    workspace::{
        transform_saved_replay_tab, validate_workspace_serialized_size, SavedReplayTabOperation,
        WorkspacePersistCommit, WorkspaceReplaceError, WorkspaceTransformError,
    },
    workspace::{WorkspaceStateSnapshot, WorkspaceStateStore},
};

pub(crate) const SESSIONS_DIR: &str = "sessions";
const REGISTRY_FILE: &str = "registry.json";
const SNAPSHOT_FILE: &str = "snapshot.json";
/// The workspace lives in its own file because it is the only high-frequency
/// writer: every replay tab rename or target edit persists it. Keeping it inside
/// snapshot.json meant rewriting the whole session document — 1.35 GB in a real
/// session, of which the workspace was 1 MB — for each of those edits.
const WORKSPACE_FILE: &str = "workspace.json";
/// Everything except transactions and websockets. Those two dominate the session
/// document (89.9% on a real 1.35 GB session) and are durable through their own
/// journals, so the small components get a file that can be rewritten cheaply.
const STATE_FILE: &str = "state.json";
/// The Fuzzer's attacks with their results, which are megabytes. They are
/// written when one changed, not with each setting and each line of the Logger.
const FUZZER_FILE: &str = "fuzzer.json";
/// Captured transactions, one compact JSON record per line. Newline-delimited so
/// the 100,000 records of a real session can be parsed across cores: 2,408 ms to
/// parse them inside snapshot.json, 331 ms as this file on 10 threads.
const TRANSACTIONS_FILE: &str = "transactions.ndjson";
/// Body-less copies of the same records plus where each one's bodies sit, so a
/// load can skip reading the bodies at all. About 1.5 KB per record against 12 KB
/// in transactions.ndjson. Rebuilt from that file whenever it does not match.
const TRANSACTIONS_META_FILE: &str = "transactions.meta.ndjson";
/// The same for a transactions.ndjson that a save is about to put in place. It
/// is written first, so that one of the two fits whenever Sniper ends.
const TRANSACTIONS_NEXT_META_FILE: &str = "transactions.meta.next.ndjson";
/// Batches state-only persists. Long enough to fold a burst of scanner findings
/// into one write, short enough that a crash loses little.
const STATE_PERSIST_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(750);
/// Parsing is CPU-bound and each line is independent, but splitting work costs
/// something, so stay single-threaded for small files.
const PARALLEL_TRANSACTION_PARSE_MIN_BYTES: usize = 8 * 1024 * 1024;
const TRANSACTION_JOURNAL_FILE: &str = "transactions.journal";
const WEBSOCKET_JOURNAL_FILE: &str = "websockets.journal";
const MAX_SESSION_NAME_BYTES: usize = 256;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub id: Uuid,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_opened_at: DateTime<Utc>,
    pub request_count: usize,
    pub websocket_count: usize,
    pub event_count: usize,
    #[serde(default, alias = "intruder_count")]
    pub fuzzer_count: usize,
    #[serde(default)]
    pub rule_count: usize,
    #[serde(default)]
    pub overview: SessionOverview,
    /// Who made the session, when its maker said so: an agent that drives
    /// sniper-cli. A person in the UI says nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// The group the session list shows it under. A group is the sessions
    /// that carry its name; nothing else is saved for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// How long the journals were whose traffic the counts include, if any. A
    /// start counts again where they are not as long. Whoever sets the counts
    /// sets this too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counted_journals: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: Uuid,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_opened_at: DateTime<Utc>,
    pub request_count: usize,
    pub websocket_count: usize,
    pub event_count: usize,
    #[serde(default, alias = "intruder_count")]
    pub fuzzer_count: usize,
    #[serde(default)]
    pub rule_count: usize,
    pub storage_path: String,
    pub active: bool,
}

/// A session as the Session screen lists it: its summary, what it holds, and
/// the bytes its files take on disk. Kept apart from `SessionSummary`, whose
/// fields the saved.v1 contract fixes and whose copies rename receipts keep.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionListing {
    #[serde(flatten)]
    pub summary: SessionSummary,
    pub overview: SessionOverview,
    pub storage_bytes: u64,
    /// Retained TCP records, or unknown if their storage cannot be summarized.
    #[serde(default)]
    pub tcp_connection_count: Option<usize>,
    /// As on `SessionMetadata`. Here and not on the summary, whose fields
    /// are fixed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// What a session is doing now, for the session list beside the workspace.
#[derive(Clone, Debug, Default, Serialize)]
pub struct SessionActivity {
    pub id: Uuid,
    pub name: String,
    /// Whether the main listener records into the session. A window that
    /// shows another session learns from this when the listener moves.
    pub active: bool,
    /// Jobs running in the session: `fuzzer`, `scan`, `recon`, `agent`.
    pub running: Vec<&'static str>,
    /// Requests, responses and TCP reads Intercept holds for a decision.
    pub held: usize,
    /// How many of these are TCP reads, which wait in the TCP tab.
    pub held_tcp: usize,
    /// Questions of the session's agent that wait for the person.
    pub agent_waits: usize,
    /// The proxy port the session keeps for itself until it is deleted.
    pub proxy_port: Option<u16>,
    /// Whether that port is open now. Nothing is open after a restart.
    pub proxy_port_open: bool,
    /// Whether a browser Sniper opened sends to the session and still runs:
    /// one wired to the port the session receives from. A browser a person
    /// pointed at the proxy by hand is not known here.
    pub browser: bool,
    /// The colour that browser's window wears, `#rrggbb`. None for one that
    /// wears none, such as a browser opened before Sniper gave colours.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_color: Option<String>,
    /// Its name, such as `green`, when Sniper gave it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_color_name: Option<&'static str>,
    /// The session's TCP and UDP listeners that are on, in the order it
    /// keeps them. None of a session nothing reaches is listed: it runs none.
    pub tcp: Vec<SessionTcpListener>,
    /// Whether HTTP capture is currently paused for this session.
    #[serde(default)]
    pub capture_paused: bool,
    /// Why what the session captures does not reach the disk, while it does not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsaved: Option<String>,
    /// The group the session is in, as in the list. A window reads the list
    /// again when a row differs from it, which is how it learns of a move
    /// that sniper-cli or an agent made.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// A relay listener of a session, for the session list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SessionTcpListener {
    pub local_port: u16,
    /// Where it relays to, as `host:port`.
    pub target: String,
    pub udp: bool,
    /// False for one that is on and did not start, such as on a port another
    /// session's listener holds.
    pub running: bool,
}

/// Findings counted by severity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SeverityCounts {
    pub critical: usize,
    pub high: usize,
    pub medium: usize,
    pub low: usize,
    pub info: usize,
}

impl SeverityCounts {
    pub fn count<'a>(findings: impl IntoIterator<Item = &'a ScannerFinding>) -> Self {
        let mut counts = Self::default();
        for finding in findings.into_iter().filter(|finding| !finding.hidden) {
            *match finding.severity_now() {
                Severity::Critical => &mut counts.critical,
                Severity::High => &mut counts.high,
                Severity::Medium => &mut counts.medium,
                Severity::Low => &mut counts.low,
                Severity::Info => &mut counts.info,
            } += 1;
        }
        counts
    }
}

/// A host and how many of a session's requests went to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostRequestCount {
    pub host: String,
    pub requests: usize,
}

/// A scan or Recon job as the overview names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityEntry {
    /// `manual scan`, `auto scan` or `recon`.
    pub kind: String,
    pub target: String,
    pub started_at: DateTime<Utc>,
    pub status: String,
    /// Templates that matched, for a scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched: Option<usize>,
}

/// What tells sessions apart without opening them: the scope set, where the
/// traffic went, what the operator marked, pinned, rewrote and scanned, and
/// what was found. Ordinary state-mutation saves refresh state-derived fields;
/// full saves also refresh the traffic fields. A loaded session reports live
/// values. Background state-only and workspace-only saves do not refresh this
/// registry overview. Labels are the operator's own (a pinned tab's name, a
/// rule's description) or a method, host and path without its query, so no
/// captured value or rule text is copied into the registry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionOverview {
    pub scope: Vec<String>,
    pub scope_count: usize,
    pub excluded_scope: Vec<String>,
    pub excluded_scope_count: usize,
    pub top_hosts: Vec<HostRequestCount>,
    pub last_captured_at: Option<DateTime<Utc>>,
    pub marked_requests: usize,
    pub pinned_replays: Vec<String>,
    pub pinned_replay_count: usize,
    pub replace_rules: Vec<String>,
    pub replace_rule_count: usize,
    pub activity: Vec<ActivityEntry>,
    pub activity_count: usize,
    pub findings: SeverityCounts,
}

/// How many of each list the overview keeps by name, and how long a name is.
const OVERVIEW_LIST_LIMIT: usize = 5;
const OVERVIEW_SCOPE_LIMIT: usize = 8;
const OVERVIEW_LABEL_CHARS: usize = 80;

/// What a session's records say about it.
#[derive(Debug, Default, PartialEq)]
pub struct TrafficOverview {
    pub top_hosts: Vec<HostRequestCount>,
    pub last_captured_at: Option<DateTime<Utc>>,
    pub marked_requests: usize,
}

impl TrafficOverview {
    /// CONNECT tunnels, records without a host, Sniper's own page and what the
    /// browser sent by itself stay out of the hosts, as the site map leaves them out. A mark is
    /// a colour or the operator's note, not a note Sniper adds itself.
    pub fn from_records<'a>(
        records: impl IntoIterator<Item = &'a TransactionRecord>,
        runtime: &RuntimeSettingsSnapshot,
    ) -> Self {
        // The session list asks for this for every loaded session, and parsing
        // each record's host for its port was nearly all of that list's time.
        // A session has few distinct hosts: count them as captured, then drop
        // the default port once per host.
        let mut captured: HashMap<(&str, &str, bool), usize> = HashMap::new();
        let mut overview = Self::default();
        for record in records {
            overview.last_captured_at = overview.last_captured_at.max(Some(record.started_at));
            if record.color_tag.is_some() || record.user_note.is_some() {
                overview.marked_requests += 1;
            }
            if record.method != "CONNECT"
                && !record.host.is_empty()
                && !record.is_the_page_of_sniper()
            {
                let (host, scheme) = (record.host.as_str(), record.scheme.as_str());
                *captured
                    .entry((host, scheme, record.is_a_browser_request()))
                    .or_default() += 1;
            }
        }
        let (include, exclude) = (&runtime.scope_patterns, &runtime.excluded_scope_patterns);
        let mut hosts: HashMap<&str, usize> = HashMap::new();
        for ((host, scheme, browser_request), requests) in captured {
            let in_scope = || crate::scope::is_host_in_scope(host, include, exclude);
            if crate::scope::is_the_browsers_own(browser_request, include, in_scope) {
                continue;
            }
            *hosts
                .entry(crate::store::host_without_default_port(host, scheme))
                .or_default() += requests;
        }
        let mut ranked: Vec<_> = hosts.into_iter().collect();
        ranked
            .sort_unstable_by(|(a_host, a), (b_host, b)| b.cmp(a).then_with(|| a_host.cmp(b_host)));
        overview.top_hosts = ranked
            .into_iter()
            .take(OVERVIEW_LIST_LIMIT)
            .map(|(host, requests)| HostRequestCount {
                host: host.to_string(),
                requests,
            })
            .collect();
        overview
    }
}

impl SessionOverview {
    fn new(traffic: TrafficOverview, state: &StoredSessionSnapshot) -> Self {
        let pinned: Vec<_> = state
            .workspace
            .replay
            .tabs
            .iter()
            .filter(|tab| tab.pinned)
            .collect();
        let rules: Vec<_> = state
            .match_replace_rules
            .iter()
            .filter(|rule| rule.is_enabled())
            .collect();
        let mut activity: Vec<_> = state
            .template_scans
            .jobs
            .iter()
            .map(|job| ActivityEntry {
                kind: if job.auto { "auto scan" } else { "manual scan" }.to_string(),
                target: list_label(&job.targets),
                started_at: job.started_at,
                status: job.status.clone(),
                matched: Some(job.matched),
            })
            .chain(state.recon.jobs.iter().map(|job| ActivityEntry {
                kind: "recon".to_string(),
                target: overview_label(&job.target_url),
                started_at: job.started_at,
                status: job.status.clone(),
                matched: None,
            }))
            .collect();
        activity.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        let activity_count = activity.len();
        activity.truncate(OVERVIEW_LIST_LIMIT);
        let runtime = &state.runtime;
        Self {
            scope: runtime
                .scope_patterns
                .iter()
                .take(OVERVIEW_SCOPE_LIMIT)
                .cloned()
                .collect(),
            scope_count: runtime.scope_patterns.len(),
            excluded_scope: runtime
                .excluded_scope_patterns
                .iter()
                .take(OVERVIEW_SCOPE_LIMIT)
                .cloned()
                .collect(),
            excluded_scope_count: runtime.excluded_scope_patterns.len(),
            top_hosts: traffic.top_hosts,
            last_captured_at: traffic.last_captured_at,
            marked_requests: traffic.marked_requests,
            pinned_replays: pinned
                .iter()
                .take(OVERVIEW_LIST_LIMIT)
                .map(|tab| replay_tab_label(tab))
                .collect(),
            pinned_replay_count: pinned.len(),
            replace_rules: rules
                .iter()
                .take(OVERVIEW_LIST_LIMIT)
                .map(|rule| replace_rule_label(rule))
                .collect(),
            replace_rule_count: rules.len(),
            activity,
            activity_count,
            findings: SeverityCounts::count(&state.scanner_findings),
        }
    }
}

fn overview_label(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= OVERVIEW_LABEL_CHARS {
        return text.to_string();
    }
    let mut short: String = text.chars().take(OVERVIEW_LABEL_CHARS - 1).collect();
    short.push('…');
    short
}

fn list_label(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => overview_label(one),
        [first, rest @ ..] => format!("{} +{}", overview_label(first), rest.len()),
    }
}

/// A pinned tab by the name the operator gave it, else by its method, host and
/// path without the query.
fn replay_tab_label(tab: &crate::workspace::ReplayTabState) -> String {
    if !tab.custom_label.trim().is_empty() {
        return overview_label(&tab.custom_label);
    }
    match &tab.base_request {
        Some(request) => {
            let path = request.path.split(['?', '#']).next().unwrap_or_default();
            overview_label(&format!("{} {}{}", request.method, request.host, path))
        }
        None => {
            let host = if tab.target_host.is_empty() {
                &tab.ws_host
            } else {
                &tab.target_host
            };
            overview_label(&format!("Replay {host}"))
        }
    }
}

/// A rule by the description the operator gave it, else by what it rewrites:
/// its search and replace text stay out of the registry.
fn replace_rule_label(rule: &MatchReplaceRule) -> String {
    if !rule.description.trim().is_empty() {
        return overview_label(&rule.description);
    }
    let scope = match rule.scope {
        MatchReplaceScope::Request => "Request",
        MatchReplaceScope::Response => "Response",
    };
    if rule.adds_header() {
        return format!("New {} header", scope.to_lowercase());
    }
    let target = match rule.target {
        MatchReplaceTarget::Any => "",
        MatchReplaceTarget::Path => " path",
        MatchReplaceTarget::HeaderName => " header name",
        MatchReplaceTarget::HeaderValue => " header value",
        MatchReplaceTarget::Body => " body",
    };
    format!("{scope}{target} rule")
}

/// Bytes the files under `dir` take. Links are not followed and unreadable
/// entries count as nothing.
pub fn directory_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => directory_bytes(&entry.path()),
            Ok(kind) if kind.is_file() => {
                entry.metadata().map(|metadata| metadata.len()).unwrap_or(0)
            }
            _ => 0,
        })
        .sum()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SessionRegistrySnapshot {
    active_session_id: Uuid,
    /// The session that should be the active one, but did not open at the last
    /// start. The next start tries it first, unless the person activates one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reopen_session_id: Option<Uuid>,
    sessions: Vec<SessionMetadata>,
    #[serde(default)]
    deleted_session_ids: Vec<Uuid>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct StoredSessionRegistrySnapshot {
    active_session_id: Option<Uuid>,
    #[serde(default)]
    reopen_session_id: Option<Uuid>,
    #[serde(default)]
    sessions: Vec<SessionMetadata>,
    #[serde(default)]
    deleted_session_ids: Vec<Uuid>,
}

impl StoredSessionRegistrySnapshot {
    fn into_snapshot(self) -> (SessionRegistrySnapshot, bool) {
        let repaired = self.active_session_id.is_none();
        let active_session_id = self
            .active_session_id
            .or_else(|| self.sessions.first().map(|session| session.id))
            .unwrap_or_else(Uuid::nil);
        (
            SessionRegistrySnapshot {
                active_session_id,
                reopen_session_id: self.reopen_session_id,
                sessions: self.sessions,
                deleted_session_ids: self.deleted_session_ids,
            },
            repaired,
        )
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct StoredSessionSnapshot {
    runtime: RuntimeSettingsSnapshot,
    transactions: Vec<TransactionRecord>,
    #[serde(default)]
    transaction_event_sequence: u64,
    /// Left out when empty, as in `state.json`: `write_snapshot` puts these and
    /// the attacks before the rest.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    websockets: Vec<WebSocketSessionRecord>,
    event_log: Vec<EventLogEntry>,
    #[serde(default, deserialize_with = "deserialize_restored_match_replace_rules")]
    match_replace_rules: Vec<MatchReplaceRule>,
    #[serde(alias = "intruder_attacks", skip_serializing_if = "Vec::is_empty")]
    fuzzer_attacks: Vec<FuzzerAttackRecord>,
    /// See `FuzzerStore::revision`. `fuzzer.json` alone has it.
    #[serde(skip)]
    fuzzer_revision: u64,
    #[serde(default)]
    scanner_findings: Vec<ScannerFinding>,
    /// See `ScannerStore::cleared_through`.
    #[serde(default)]
    findings_cleared_through: u64,
    #[serde(default)]
    scanner_config: ScannerConfig,
    #[serde(default)]
    intercept_rules: Vec<crate::intercept::InterceptRule>,
    #[serde(default)]
    sequence_definitions: Vec<SequenceDefinition>,
    #[serde(default)]
    sequence_runs: Vec<SequenceRunRecord>,
    #[serde(default)]
    recon: crate::recon::ReconSnapshot,
    #[serde(default)]
    template_scans: crate::templates::scan::TemplateScanSnapshot,
    #[serde(default)]
    access_checks: Vec<crate::access::AccessCheck>,
    #[serde(default, deserialize_with = "deserialize_tcp_listeners_lossy")]
    tcp_listeners: Vec<crate::tcp_capture::TcpListenerConfig>,
    #[serde(default)]
    oast_callbacks: Option<Vec<crate::oast::OastCallback>>,
    #[serde(default)]
    oast_cleared_callback_keys: Vec<crate::oast::OastCallbackDedupKey>,
    #[serde(default)]
    oast_registration: Option<crate::oast::StoredOastRegistration>,
    #[serde(default, deserialize_with = "deserialize_workspace_state_lossy")]
    workspace: WorkspaceStateSnapshot,
    /// Where each record's line sits in transactions.ndjson, for records whose
    /// bodies can therefore be dropped from memory. Never serialized: it describes
    /// the file we just read, not the session.
    #[serde(skip)]
    transaction_locators: HashMap<Uuid, BodyLocator>,
    /// That file has other rows than these besides those without a locator, or
    /// other numbers, or its metadata is of no use.
    #[serde(skip)]
    transaction_lines_differ: bool,
    #[serde(skip)]
    replayed_transaction_journal: bool,
    #[serde(skip)]
    replayed_transaction_deletion: bool,
    #[serde(skip)]
    replayed_transaction_ids: HashSet<Uuid>,
    #[serde(skip)]
    replayed_websocket_journal: bool,
    #[serde(skip)]
    compactable_websocket_journal: bool,
    #[serde(skip)]
    unresolved_websocket_journal: bool,
    #[serde(skip)]
    damaged_history: Option<DamagedHistory>,
}

/// What a load missed in a transactions.ndjson that is cut short, damaged or gone.
#[derive(Clone, Debug)]
struct DamagedHistory {
    lost: usize,
    of: usize,
    /// The metadata file still had them, so they are listed without bodies.
    listed: bool,
}

impl DamagedHistory {
    fn event(&self, copy: Option<String>) -> EventLogEntry {
        let what = if self.listed {
            "are listed without their bodies"
        } else {
            "are lost"
        };
        let copy = copy.map_or_else(String::new, |name| {
            format!(" What was left of it is kept as {name} in the session's folder.")
        });
        EventLogEntry::new(
            EventLevel::Warn,
            "session",
            "Part of the history could not be read",
            format!(
                "{} of {} requests {what}: {TRANSACTIONS_FILE} is damaged or gone.{copy}",
                self.lost, self.of
            ),
            Some("history".into()),
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SessionSnapshotLoadMode {
    Writable,
    ReadOnly,
}

struct TransactionJournalReplayResult {
    lines_differ: bool,
    replayed_transaction_ids: HashSet<Uuid>,
    replayed_deletion: bool,
    mutated_snapshot: bool,
    transaction_event_sequence: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct WebSocketJournalReplayResult {
    mutated_snapshot: bool,
    can_compact: bool,
    has_unresolved_delta: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WebSocketJournalApplyResult {
    Mutated,
    Noop,
    MissingParent,
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WebSocketJournalEntry {
    Open {
        record: WebSocketSessionRecord,
    },
    Frame {
        id: Uuid,
        frame: WebSocketFrameRecord,
    },
    Close {
        id: Uuid,
        closed_at: DateTime<Utc>,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

enum WebSocketJournalCommand {
    Append {
        line: Vec<u8>,
        ack: oneshot::Sender<io::Result<()>>,
    },
    Clear {
        ack: mpsc::Sender<io::Result<()>>,
    },
}

impl WebSocketJournalCommand {
    fn refuse(self, error: io::Error) {
        match self {
            Self::Append { ack, .. } => drop(ack.send(Err(error))),
            Self::Clear { ack } => drop(ack.send(Err(error))),
        }
    }
}

// Normalize raw saved contradictions before any snapshot serialization can
// mask legacy enabled and accidentally turn them into active annotation rules.
fn deserialize_restored_match_replace_rules<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<MatchReplaceRule>, D::Error>
where
    D: Deserializer<'de>,
{
    let mut rules = Vec::<MatchReplaceRule>::deserialize(deserializer)?;
    for rule in &mut rules {
        rule.normalize_restored_activation();
    }
    Ok(rules)
}

/// A listener this version cannot read, such as one a newer version saved with
/// options it does not know, is left out rather than run as something else.
fn deserialize_tcp_listeners_lossy<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<crate::tcp_capture::TcpListenerConfig>, D::Error>
where
    D: Deserializer<'de>,
{
    let values = Option::<Vec<serde_json::Value>>::deserialize(deserializer)?.unwrap_or_default();
    Ok(values
        .into_iter()
        .filter_map(|value| match serde_json::from_value(value) {
            Ok(listener) => Some(listener),
            Err(error) => {
                warn!(
                    ?error,
                    "leaving out a TCP listener this version cannot read"
                );
                None
            }
        })
        .take(crate::tcp_capture::MAX_LISTENERS)
        .collect())
}

fn deserialize_workspace_state_lossy<'de, D>(
    deserializer: D,
) -> std::result::Result<WorkspaceStateSnapshot, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(value) = Option::<serde_json::Value>::deserialize(deserializer)? else {
        return Ok(WorkspaceStateSnapshot::default());
    };
    match serde_json::from_value(value) {
        Ok(snapshot) => Ok(snapshot),
        Err(error) => {
            warn!(
                ?error,
                "discarding invalid workspace state from session snapshot"
            );
            Ok(WorkspaceStateSnapshot::default())
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum WorkspaceWriteFault {
    BeforeReplacement,
    AfterReplacement,
}

#[cfg(test)]
struct WorkspaceCommitGate {
    entered: oneshot::Sender<()>,
    resume: mpsc::Receiver<()>,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SnapshotTestPhase {
    Prepared,
    BeforeRename,
    Published,
    BeforeCleanup,
}

#[cfg(test)]
struct SnapshotTestGate {
    phase: SnapshotTestPhase,
    gate: WorkspaceCommitGate,
}

#[cfg(test)]
fn wait_snapshot_gate(gate: &mut Option<SnapshotTestGate>, phase: SnapshotTestPhase) {
    if gate.as_ref().is_some_and(|gate| gate.phase == phase) {
        let gate = gate.take().unwrap().gate;
        let _ = gate.entered.send(());
        gate.resume
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("snapshot test gate must be released");
    }
}

pub struct SessionContext {
    pub tcp_capture: Arc<crate::tcp_capture::TcpCapture>,
    pub(crate) upstream_peer_settings: crate::upstream_peer_settings::SessionPeerSettingsState,
    pub(crate) history_retention: crate::history_retention::SessionRetentionState,
    retention_writable: bool,
    id: Uuid,
    storage_dir: PathBuf,
    max_entries: usize,
    pub store: Arc<TransactionStore>,
    /// The refusals this run has listed in `store`; see `ListedRefusals`.
    pub listed_refusals: crate::proxy::ListedRefusals,
    pub runtime: Arc<RuntimeSettings>,
    pub intercepts: Arc<InterceptQueue>,
    pub response_intercepts: Arc<ResponseInterceptQueue>,
    pub intercept_rules: Arc<crate::intercept::InterceptRuleStore>,
    pub websockets: Arc<WebSocketStore>,
    pub event_log: Arc<EventLogStore>,
    pub match_replace: Arc<MatchReplaceStore>,
    pub fuzzer: Arc<FuzzerStore>,
    pub scanner: Arc<ScannerStore>,
    pub sequence: Arc<SequenceStore>,
    pub recon: Arc<crate::recon::ReconStore>,
    pub template_scans: Arc<crate::templates::scan::TemplateScanStore>,
    pub access: Arc<crate::access::AccessStore>,
    pub(crate) scripts_left: Arc<crate::not_called::scripts::Left>,
    pub(crate) texts_read: Arc<crate::not_called::TextsRead>,
    pub oast: Arc<crate::oast::OastStore>,
    pub workspace: Arc<WorkspaceStateStore>,
    websocket_journal_tx: Option<mpsc::Sender<WebSocketJournalCommand>>,
    metadata: Arc<RwLock<SessionMetadata>>,
    mutation_lock: Arc<AsyncMutex<()>>,
    persist_lock: Arc<AsyncMutex<()>>,
    /// Each full save holds a clone until the journals are empty, so the count
    /// says whether one is under way.
    full_save: Arc<()>,
    /// When the last full save began that rows waited for, and whether it worked.
    pub(crate) last_immediate_save: AsyncMutex<Option<(std::time::Instant, bool)>>,
    confirmed_transaction_compaction_sequence: Arc<AtomicU64>,
    /// Held through the write, not just the debounce: a slow disk must not
    /// accumulate a new context-owning task every debounce interval.
    state_persist_scheduled: AtomicBool,
    /// A change since the current worker started taking its snapshot.
    state_persist_dirty: AtomicBool,
    /// The journal did not take a frame, an open or a close. As `unsaved` of
    /// the store, for the WebSocket sessions.
    websockets_unsaved: AtomicBool,
    /// What the last full save wrote at the start of `snapshot.json`.
    snapshot_start: Arc<std::sync::Mutex<Option<SnapshotStart>>>,
    /// Why a full save could not make up for that either, while it cannot.
    unsaved_reason: std::sync::Mutex<Option<String>>,
    /// Used since the last look at it; see `drop_if_unread` and
    /// `drop_unused_session` in `state.rs`.
    pub(crate) was_read: AtomicBool,
    #[cfg(test)]
    workspace_write_fault: std::sync::Mutex<Option<WorkspaceWriteFault>>,
    #[cfg(test)]
    history_retention_write_fault: std::sync::Mutex<Option<WorkspaceWriteFault>>,
    #[cfg(test)]
    upstream_peer_write_fault:
        std::sync::Mutex<Option<crate::upstream_peer_settings::SettingsWriteFault>>,
    #[cfg(test)]
    workspace_commit_gate: std::sync::Mutex<Option<WorkspaceCommitGate>>,
    #[cfg(test)]
    snapshot_gate: std::sync::Mutex<Option<SnapshotTestGate>>,
    #[cfg(test)]
    state_persist_gate: std::sync::Mutex<Option<SnapshotTestGate>>,
    #[cfg(test)]
    state_persist_handoff_gate:
        std::sync::Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
    #[cfg(test)]
    snapshot_capture_gate: std::sync::Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
}

impl SessionContext {
    fn from_snapshot(
        metadata: SessionMetadata,
        storage_dir: PathBuf,
        max_entries: usize,
        max_transaction_entries: usize,
        max_frames_per_session: usize,
        snapshot: StoredSessionSnapshot,
        tcp_capture: crate::tcp_capture::TcpCapture,
    ) -> Self {
        Self::from_snapshot_with_journal_mode(
            metadata,
            storage_dir,
            max_entries,
            max_transaction_entries,
            max_frames_per_session,
            snapshot,
            tcp_capture,
            true,
        )
    }

    fn from_snapshot_read_only(
        metadata: SessionMetadata,
        storage_dir: PathBuf,
        max_entries: usize,
        max_transaction_entries: usize,
        max_frames_per_session: usize,
        snapshot: StoredSessionSnapshot,
    ) -> Self {
        let tcp_history = storage_dir.join("tcp-history");
        Self::from_snapshot_with_journal_mode(
            metadata,
            storage_dir,
            max_entries,
            max_transaction_entries,
            max_frames_per_session,
            snapshot,
            crate::tcp_capture::TcpCapture::load_read_only(tcp_history),
            false,
        )
    }

    fn from_snapshot_with_journal_mode(
        metadata: SessionMetadata,
        storage_dir: PathBuf,
        max_entries: usize,
        _max_transaction_entries: usize,
        max_frames_per_session: usize,
        snapshot: StoredSessionSnapshot,
        tcp_capture: crate::tcp_capture::TcpCapture,
        enable_journal: bool,
    ) -> Self {
        let journal_path = transaction_journal_path(&storage_dir);
        let runtime_snapshot = snapshot.runtime.clone();
        let scanner_config =
            crate::scanner::sanitize_scanner_config(snapshot.scanner_config.clone());
        let scanner_findings = if snapshot.replayed_transaction_journal {
            recover_missing_scanner_findings(
                metadata.id,
                snapshot.scanner_findings,
                &snapshot.transactions,
                &snapshot.replayed_transaction_ids,
                snapshot.findings_cleared_through,
                &scanner_config,
                max_entries,
                |id| read_transaction_at(&storage_dir, *snapshot.transaction_locators.get(&id)?),
            )
        } else {
            snapshot.scanner_findings
        };
        let transaction_event_sequence = snapshot.transaction_event_sequence;
        let mut websockets = snapshot.websockets;
        close_restored_open_websockets(&mut websockets);
        let mut transactions = snapshot.transactions;
        close_restored_open_responses(&mut transactions);
        let sequence_definitions = snapshot
            .sequence_definitions
            .into_iter()
            .filter(|definition| crate::api::validate_sequence_definition(definition).is_ok())
            .collect();
        let websocket_journal_tx = enable_journal
            .then(|| start_websocket_journal_writer(websocket_journal_path(&storage_dir)))
            .flatten();
        let store = Arc::new(if enable_journal {
            TransactionStore::from_located_records_with_journal(
                transactions,
                snapshot.transaction_locators,
                &snapshot.replayed_transaction_ids,
                journal_path,
                transaction_event_sequence,
            )
        } else {
            TransactionStore::from_located_records_read_only(
                transactions,
                snapshot.transaction_locators,
                &snapshot.replayed_transaction_ids,
                storage_dir.clone(),
                transaction_event_sequence,
            )
        });
        if snapshot.transaction_lines_differ {
            store.rewrite_at_next_save();
        }
        if !enable_journal && snapshot.replayed_transaction_deletion {
            store.mark_retention_compaction_pending(transaction_event_sequence);
        }
        tcp_capture.restore_listeners(snapshot.tcp_listeners);
        let runtime = Arc::new(RuntimeSettings::from_snapshot(runtime_snapshot.clone()));
        // Relayed connections follow the session's upstream proxy as it is now.
        tcp_capture.use_runtime(runtime.clone());
        Self {
            tcp_capture: Arc::new(tcp_capture),
            upstream_peer_settings: Default::default(),
            history_retention: Default::default(),
            retention_writable: enable_journal,
            id: metadata.id,
            storage_dir,
            max_entries,
            store,
            listed_refusals: Default::default(),
            scripts_left: Default::default(),
            texts_read: Default::default(),
            runtime,
            intercepts: Arc::new(InterceptQueue::new()),
            response_intercepts: Arc::new(ResponseInterceptQueue::new()),
            intercept_rules: Arc::new(crate::intercept::InterceptRuleStore::from_rules(
                snapshot.intercept_rules,
            )),
            websockets: Arc::new(WebSocketStore::from_sessions(
                max_entries,
                max_frames_per_session,
                websockets,
            )),
            event_log: Arc::new(EventLogStore::from_entries(max_entries, snapshot.event_log)),
            match_replace: Arc::new(MatchReplaceStore::from_rules(snapshot.match_replace_rules)),
            fuzzer: Arc::new(FuzzerStore::from_attacks(
                max_entries,
                snapshot.fuzzer_revision,
                snapshot.fuzzer_attacks,
            )),
            scanner: {
                let scanner = ScannerStore::from_findings_with_config(
                    max_entries,
                    scanner_findings,
                    scanner_config,
                );
                scanner.set_cleared_through(snapshot.findings_cleared_through);
                Arc::new(scanner)
            },
            sequence: Arc::new(SequenceStore::from_data(
                max_entries,
                sequence_definitions,
                snapshot.sequence_runs,
            )),
            recon: Arc::new(crate::recon::ReconStore::from_snapshot(snapshot.recon)),
            template_scans: Arc::new(crate::templates::scan::TemplateScanStore::from_snapshot(
                snapshot.template_scans,
            )),
            access: Arc::new(crate::access::AccessStore::from_snapshot(
                snapshot.access_checks,
            )),
            oast: {
                let store = Arc::new(crate::oast::OastStore::new_with_config(
                    max_entries,
                    crate::oast::OastConfig {
                        enabled: runtime_snapshot.oast_enabled,
                        server_url: runtime_snapshot.oast_server_url,
                        token: runtime_snapshot.oast_token,
                        polling_interval_secs: runtime_snapshot.oast_polling_interval_secs,
                        provider: runtime_snapshot.oast_provider,
                    },
                ));
                if let Some(callbacks) = snapshot.oast_callbacks {
                    store.restore_blocking(callbacks);
                }
                store.restore_cleared_keys_blocking(snapshot.oast_cleared_callback_keys);
                store.restore_registration_blocking(snapshot.oast_registration);
                store
            },
            workspace: Arc::new(WorkspaceStateStore::from_snapshot(snapshot.workspace)),
            websocket_journal_tx,
            metadata: Arc::new(RwLock::new(metadata)),
            mutation_lock: Arc::new(AsyncMutex::new(())),
            persist_lock: Arc::new(AsyncMutex::new(())),
            full_save: Arc::new(()),
            last_immediate_save: Default::default(),
            confirmed_transaction_compaction_sequence: Arc::new(AtomicU64::new(0)),
            state_persist_scheduled: AtomicBool::new(false),
            state_persist_dirty: AtomicBool::new(false),
            websockets_unsaved: AtomicBool::new(false),
            snapshot_start: Default::default(),
            unsaved_reason: Default::default(),
            was_read: AtomicBool::new(false),
            #[cfg(test)]
            workspace_write_fault: std::sync::Mutex::new(None),
            #[cfg(test)]
            history_retention_write_fault: std::sync::Mutex::new(None),
            #[cfg(test)]
            upstream_peer_write_fault: std::sync::Mutex::new(None),
            #[cfg(test)]
            workspace_commit_gate: std::sync::Mutex::new(None),
            #[cfg(test)]
            snapshot_gate: std::sync::Mutex::new(None),
            #[cfg(test)]
            state_persist_gate: std::sync::Mutex::new(None),
            #[cfg(test)]
            state_persist_handoff_gate: std::sync::Mutex::new(None),
            #[cfg(test)]
            snapshot_capture_gate: std::sync::Mutex::new(None),
        }
    }

    /// Whether a save `schedule_state_persist` queued is not written yet.
    pub(crate) fn state_persist_pending(&self) -> bool {
        self.state_persist_scheduled.load(Ordering::SeqCst)
            || self.state_persist_dirty.load(Ordering::SeqCst)
    }

    /// Queues a state-only persist and returns immediately.
    ///
    /// Callers are on the capture path — a scanner finding, an intercept enqueue —
    /// and some run inside tasks that count as active proxy work. Awaiting a
    /// multi-megabyte fsync there keeps the session marked busy, which blocks
    /// switching away from it. One write is queued at a time; it snapshots the
    /// state when it runs, so anything that changes meanwhile is either included
    /// or queues the next one.
    pub fn schedule_state_persist(self: &Arc<Self>) {
        self.state_persist_dirty.store(true, Ordering::SeqCst);
        if self.state_persist_scheduled.swap(true, Ordering::SeqCst) {
            return;
        }
        let session = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(STATE_PERSIST_DEBOUNCE).await;
                session.state_persist_dirty.store(false, Ordering::SeqCst);
                if let Err(error) = session.persist_state_only().await {
                    warn!(?error, session_id = %session.id, "failed to persist session state");
                }
                // Release ownership before checking for later changes. A caller
                // either leaves dirty work for this worker to reclaim, or owns
                // the next worker itself. Keeping the flag set while returning
                // would lose that caller's wakeup; clearing it before the write
                // would let blocked writers accumulate without a bound.
                session
                    .state_persist_scheduled
                    .store(false, Ordering::SeqCst);
                #[cfg(test)]
                {
                    let gate = session.state_persist_handoff_gate.lock().unwrap().take();
                    if let Some((entered, resume)) = gate {
                        let _ = entered.send(());
                        let _ = resume.await;
                    }
                }
                if !session.state_persist_dirty.load(Ordering::SeqCst)
                    || session.state_persist_scheduled.swap(true, Ordering::SeqCst)
                {
                    break;
                }
            }
        });
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn storage_dir(&self) -> &Path {
        &self.storage_dir
    }

    pub fn summary(&self, active: bool) -> SessionSummary {
        let metadata = self
            .metadata
            .read()
            .expect("session metadata lock poisoned")
            .clone();
        session_summary(&metadata, &self.storage_dir, active)
    }

    pub fn replace_metadata(&self, metadata: SessionMetadata) {
        *self
            .metadata
            .write()
            .expect("session metadata lock poisoned") = metadata;
    }

    pub(crate) fn refresh_metadata(&self, refresh: impl FnOnce(&mut SessionMetadata)) {
        refresh(
            &mut self
                .metadata
                .write()
                .expect("session metadata lock poisoned"),
        );
    }

    pub(crate) fn apply_renamed_metadata(&self, renamed: &SessionMetadata) {
        let mut metadata = self
            .metadata
            .write()
            .expect("session metadata lock poisoned");
        metadata.name.clone_from(&renamed.name);
        metadata.updated_at = metadata.updated_at.max(renamed.updated_at);
    }

    pub(crate) fn apply_group_metadata(&self, group: Option<String>) {
        let mut metadata = self
            .metadata
            .write()
            .expect("session metadata lock poisoned");
        metadata.group = group;
    }

    pub(crate) fn rename_group_metadata(&self, from: &str, to: Option<String>) {
        let mut metadata = self
            .metadata
            .write()
            .expect("session metadata lock poisoned");
        if metadata.group.as_deref() == Some(from) {
            metadata.group = to;
        }
    }

    /// Sample once before the first ordinary send, and carry the result through
    /// fallback and completion. No lock escapes this helper. An already eligible
    /// exchange may finish recording its observation after the user saves Off.
    pub async fn upstream_peer_capture_eligible(&self) -> bool {
        // Copy the coherent runtime inputs, then release its lock before reading
        // the durability gate, preserving the existing sampling order.
        let inputs = self.runtime.upstream_peer_capture_inputs().await;
        inputs
            .status(self.upstream_peer_settings.uncertain())
            .effective_enabled
    }

    /// Caller owns operation and mutation guards. Only this narrow explicit
    /// save can clear uncertainty; a broad runtime or session save cannot.
    pub(crate) async fn persist_upstream_peer_settings(
        &self,
        enabled: bool,
        revision: Option<u64>,
    ) -> std::result::Result<(), crate::upstream_peer_settings::SettingsWriteError> {
        use crate::upstream_peer_settings::SettingsWriteError;
        self.upstream_peer_settings.mark_uncertain(true);
        let persist_guard = self.persist_lock.clone().lock_owned().await;
        let mut state = self
            .build_state_snapshot(self.workspace.snapshot().await)
            .await;
        state.runtime.upstream_peer_capture_enabled = enabled && revision.is_some();
        state.runtime.upstream_peer_capture_revision = revision;
        let storage_dir = self.storage_dir.clone();
        let path = state_path(&storage_dir);
        #[cfg(test)]
        let fault = self.upstream_peer_write_fault.lock().unwrap().take();
        let result = tokio::task::spawn_blocking(move || {
            let written = (move || {
                if let Err(error) = ensure_existing_private_session_dir(&storage_dir) {
                    return Err(JsonWriteFailure {
                        error,
                        committed: false,
                    });
                }
                #[cfg(test)]
                match fault {
                    Some(crate::upstream_peer_settings::SettingsWriteFault::BeforeReplacement) => {
                        return Err(JsonWriteFailure {
                            error: anyhow!("synthetic peer settings write failure"),
                            committed: false,
                        });
                    }
                    Some(crate::upstream_peer_settings::SettingsWriteFault::AfterReplacement) => {
                        return write_json_finalizing(&path, &state, |_| {
                            bail!("synthetic peer settings finalization failure")
                        });
                    }
                    Some(crate::upstream_peer_settings::SettingsWriteFault::OutcomeUnknown) => {
                        let _ = write_json_with_commit_status(&path, &state);
                        panic!("synthetic peer settings writer outcome unknown");
                    }
                    None => (),
                }
                write_json_with_commit_status(&path, &state)
            })();
            // The lock comes back with the outcome and is kept until memory has
            // the value. A state save that waits for it copies the runtime
            // settings when it gets the lock: released here, it copied the old
            // value and wrote it over the file this save had just made durable.
            (written, persist_guard)
        })
        .await;
        let (result, _persist_guard) = match result {
            Ok(written) => written,
            Err(_) => {
                // The candidate may already be on disk. Reserve its revision
                // instead of reviving a previously issued CAS token. This is
                // explicitly an attempted value, never confirmed durability.
                self.runtime
                    .set_upstream_peer_capture_config(enabled, revision)
                    .await;
                return Err(SettingsWriteError::OutcomeUnknown);
            }
        };
        match result {
            Ok(()) => {
                self.runtime
                    .set_upstream_peer_capture_config(enabled, revision)
                    .await;
                self.upstream_peer_settings.mark_uncertain(false);
                Ok(())
            }
            Err(failure) if failure.committed => {
                // Visible replacement is known, but durability is not. Publish
                // that value honestly while leaving new exchanges gated Off.
                self.runtime
                    .set_upstream_peer_capture_config(enabled, revision)
                    .await;
                Err(SettingsWriteError::CommittedButUncertain)
            }
            Err(_) => Err(SettingsWriteError::NotCommitted),
        }
    }

    #[cfg(test)]
    pub(crate) fn fail_next_upstream_peer_write(
        &self,
        fault: crate::upstream_peer_settings::SettingsWriteFault,
    ) {
        *self.upstream_peer_write_fault.lock().unwrap() = Some(fault);
    }

    pub(crate) fn retention_writable(&self) -> bool {
        self.retention_writable
    }

    /// Called under the session mutation lock. Publish the new policy only
    /// after its state-only atomic write has confirmed durability.
    pub(crate) async fn persist_history_retention_policy(
        &self,
        policy: crate::history_retention::HistoryRetentionPolicy,
        revision: u64,
    ) -> std::result::Result<(), crate::history_retention::PolicyWriteError> {
        use crate::history_retention::PolicyWriteError;
        let persist_guard = self.persist_lock.clone().lock_owned().await;
        let mut state = self
            .build_state_snapshot(self.workspace.snapshot().await)
            .await;
        state.runtime.http_history_retention = policy.clone();
        state.runtime.http_history_retention_revision = Some(revision);
        let storage_dir = self.storage_dir.clone();
        let path = state_path(&storage_dir);
        #[cfg(test)]
        let fault = self.history_retention_write_fault.lock().unwrap().take();
        // The lock is kept until memory has the policy, as for the peer
        // address setting above: a state save that got it sooner wrote the old
        // policy back over this one.
        let (result, _persist_guard) = tokio::task::spawn_blocking(move || {
            let written = (move || {
                if let Err(error) = ensure_existing_private_session_dir(&storage_dir) {
                    return Err(JsonWriteFailure {
                        error,
                        committed: false,
                    });
                }
                #[cfg(test)]
                match fault {
                    Some(WorkspaceWriteFault::BeforeReplacement) => {
                        return Err(JsonWriteFailure {
                            error: anyhow!("synthetic retention write failure before replacement"),
                            committed: false,
                        })
                    }
                    Some(WorkspaceWriteFault::AfterReplacement) => {
                        return write_json_finalizing(&path, &state, |_| {
                            bail!("synthetic retention write finalization failure")
                        })
                    }
                    None => (),
                }
                write_json_with_commit_status(&path, &state)
            })();
            (written, persist_guard)
        })
        .await
        .map_err(|_| PolicyWriteError::OutcomeUnknown)?;
        match result {
            Ok(()) => {
                self.runtime
                    .set_history_retention_policy(policy, revision)
                    .await;
                Ok(())
            }
            Err(failure) if failure.committed => {
                // Keep memory aligned with the visible replacement, but the
                // caller gates destructive work until a durable retry succeeds.
                self.runtime
                    .set_history_retention_policy(policy, revision)
                    .await;
                Err(PolicyWriteError::CommittedButUncertain)
            }
            Err(_) => Err(PolicyWriteError::NotCommitted),
        }
    }

    #[cfg(test)]
    pub(crate) fn fail_next_history_retention_write(&self, fault: WorkspaceWriteFault) {
        *self.history_retention_write_fault.lock().unwrap() = Some(fault);
    }

    pub async fn persist(&self) -> Result<SessionMetadata> {
        // Ahead of the wait, or rows that come during it ask for a second save.
        let _full_save = Arc::clone(&self.full_save);
        let _mutation_guard = self.mutation_lock.lock().await;
        self.persist_mutation_locked().await
    }

    pub async fn mutation_guard(&self) -> AsyncMutexGuard<'_, ()> {
        self.mutation_lock.lock().await
    }

    pub(crate) async fn owned_mutation_guard(&self) -> OwnedMutexGuard<()> {
        self.mutation_lock.clone().lock_owned().await
    }

    pub(crate) async fn owned_persist_guard(&self) -> OwnedMutexGuard<()> {
        let guard = self.persist_lock.clone().lock_owned().await;
        // A canceled snapshot may still have an offline journal rotation queued
        // on the blocking pool. Its store permit is the remaining filesystem
        // lifetime guard; deletion/replacement must drain it before proceeding.
        drop(self.store.owned_persistence_mutation_guard().await);
        guard
    }

    /// The latest transaction boundary whose snapshot and journal cleanup both
    /// completed. A successful metadata save alone does not establish cleanup.
    pub fn transaction_compacted_event_sequence(&self) -> u64 {
        self.confirmed_transaction_compaction_sequence
            .load(Ordering::Acquire)
    }

    pub async fn persist_mutation_locked(&self) -> Result<SessionMetadata> {
        let saved = self.write_full_save().await;
        self.tell_unsaved_capture(saved.as_ref().err()).await;
        saved
    }

    /// Whoever finds that a journal cannot be written asks for a full save, again
    /// and again until one works. So what it leaves unsaved is lost in a crash:
    /// the event log says so once, and the window for as long as it lasts.
    async fn tell_unsaved_capture(&self, error: Option<&anyhow::Error>) {
        let unsaved = self.has_unsaved_capture().await;
        let first = {
            let mut reason = self.unsaved_reason.lock().unwrap();
            match error {
                _ if !unsaved => {
                    *reason = None;
                    None
                }
                Some(error) => {
                    let now = unsaved_reason(error);
                    reason.replace(now.clone()).is_none().then_some(now)
                }
                None => None,
            }
        };
        if let Some(reason) = first {
            self.event_log
                .push(
                    EventLevel::Error,
                    "capture",
                    format!("Capture is not being saved: {reason}"),
                    "If Sniper ends now, the newest requests are lost. It tries again every few seconds.",
                )
                .await;
        }
    }

    /// Whether a journal did not take a row or a frame, so that only a full save has it.
    async fn has_unsaved_capture(&self) -> bool {
        self.websockets_unsaved.load(Ordering::Acquire) || self.store.has_unsaved().await
    }

    /// Fails if the next load needs more than the files and the journals have.
    async fn journals_have_all(&self) -> Result<()> {
        self.settle_journals().await?;
        anyhow::ensure!(
            !self.has_unsaved_capture().await,
            "captured traffic is not in the journals"
        );
        anyhow::ensure!(
            !self.journals_stop_the_next_load().await,
            "a session with repeated record IDs loads only with empty journals"
        );
        Ok(())
    }

    /// Replayed by ID, a journal would change the wrong one of two rows, so the
    /// load of a session that has an ID twice refuses one that is not empty.
    pub(crate) async fn journals_stop_the_next_load(&self) -> bool {
        self.journal_replay_bytes() > 0 && self.store.has_repeated_ids().await
    }

    /// Whether the journals lack traffic, or deleted traffic is still in the
    /// files. It waits for a save that runs, which may leave nothing to do.
    pub(crate) async fn needs_full_save(&self) -> bool {
        let _mutation_guard = self.mutation_lock.lock().await;
        self.store.rewrites_at_next_save() || self.journals_have_all().await.is_err()
    }

    /// Saves what came since a full save, for whoever cannot wait for another.
    /// The journals have the traffic. Fails if they lack some of it.
    pub(crate) async fn persist_since_full_save(&self) -> Result<()> {
        let _mutation_guard = self.mutation_lock.lock().await;
        self.journals_have_all().await?;
        self.persist_state_only().await
    }

    pub fn unsaved_capture(&self) -> Option<String> {
        self.unsaved_reason.lock().unwrap().clone()
    }

    async fn write_full_save(&self) -> Result<SessionMetadata> {
        // Taken before the lock, which a WebSocket frame may hold: once that
        // frame is written, it looks for a save under way.
        let full_save = Arc::clone(&self.full_save);
        let persist_guard = self.owned_persist_guard().await;
        // A request queued behind session deletion must not recreate its root.
        ensure_existing_private_session_dir(&self.storage_dir)?;
        self.persist_with_workspace_snapshot_locked(
            self.workspace.snapshot().await,
            persist_guard,
            full_save,
        )
        .await
    }

    /// Whether a full save is waiting to start or running. The journals it is
    /// to empty still count in `journal_replay_bytes` until it ends.
    pub fn full_save_under_way(&self) -> bool {
        Arc::strong_count(&self.full_save) > 1
    }

    /// Like a frame and a close, recorded in memory even when it fails. What the
    /// journal did not take is saved by the next full save, which the caller
    /// asks for.
    pub async fn open_websocket_capture(&self, mut record: WebSocketSessionRecord) -> Result<()> {
        let _persist_guard = self.persist_lock.lock().await;
        // A load would number one without by its place among those that are left.
        self.websockets.number(&mut record);
        let journaled = self
            .append_websocket_journal_entries(&[WebSocketJournalEntry::Open {
                record: record.clone(),
            }])
            .await;
        self.websockets.open(record).await;
        journaled
    }

    /// In one write, however many they are.
    pub async fn append_websocket_capture_frames(
        &self,
        id: Uuid,
        frames: Vec<WebSocketFrameRecord>,
    ) -> Result<bool> {
        let _persist_guard = self.persist_lock.lock().await;
        if !self.websockets.contains(id).await {
            return Ok(false);
        }
        let entries: Vec<_> = frames
            .iter()
            .map(|frame| WebSocketJournalEntry::Frame {
                id,
                frame: frame.clone(),
            })
            .collect();
        let journaled = self.append_websocket_journal_entries(&entries).await;
        for frame in frames {
            self.websockets.append_frame(id, frame).await;
        }
        journaled.map(|()| true)
    }

    pub async fn close_websocket_capture(
        &self,
        id: Uuid,
        closed_at: DateTime<Utc>,
        duration_ms: u64,
        note: Option<String>,
    ) -> Result<bool> {
        let _persist_guard = self.persist_lock.lock().await;
        if !self.websockets.contains(id).await {
            return Ok(false);
        }
        let journaled = self
            .append_websocket_journal_entries(&[WebSocketJournalEntry::Close {
                id,
                closed_at,
                duration_ms,
                note: note.clone(),
            }])
            .await;
        let closed = self
            .websockets
            .close(id, closed_at, duration_ms, note)
            .await;
        journaled.map(|()| closed)
    }

    async fn append_websocket_journal_entries(
        &self,
        entries: &[WebSocketJournalEntry],
    ) -> Result<()> {
        let mut lines = Vec::new();
        for entry in entries {
            lines.extend(encode_websocket_journal_line(entry)?);
        }
        let tx = self
            .websocket_journal_tx
            .as_ref()
            .ok_or_else(|| anyhow!("websocket journal writer is not available"))?;
        let appended = append_websocket_journal(tx, lines).await;
        if appended.is_err() && !entries.is_empty() {
            self.websockets_unsaved.store(true, Ordering::Release);
        }
        appended.with_context(|| {
            format!(
                "failed to append websocket journal for {}",
                self.storage_dir.display()
            )
        })
    }

    /// Waits until the journals hold all that was given to them. Fails if one
    /// of them cannot be written.
    pub(crate) async fn settle_journals(&self) -> Result<()> {
        self.append_websocket_journal_entries(&[]).await?;
        self.store
            .settle_journal()
            .await
            .context("failed to write the transaction journal")
    }

    /// Whether anything but this context holds a part of it, as a TCP replay
    /// or a save that goes on without its caller does.
    pub(crate) fn parts_in_use(&self) -> bool {
        Arc::strong_count(&self.store) > 1
            || Arc::strong_count(&self.tcp_capture) > 1
            || Arc::strong_count(&self.scanner) > 1
            || Arc::strong_count(&self.oast) > 1
            || Arc::strong_count(&self.websockets) > 1
            || self.full_save_under_way()
    }

    /// Bytes the next load would have to replay: the transaction journal, its
    /// checkpoint, which holds rotated entries until a snapshot write discards
    /// them, and the WebSocket journal. Rewriting the session snapshot is what
    /// compacts them all, so this is the signal for when that rewrite is worth
    /// its cost.
    pub fn journal_replay_bytes(&self) -> u64 {
        journal_bytes(&self.storage_dir)
    }

    pub async fn replace_workspace_snapshot_checked_and_persist(
        &self,
        snapshot: WorkspaceStateSnapshot,
    ) -> std::result::Result<
        (WorkspaceStateSnapshot, Option<SessionMetadata>),
        WorkspaceReplaceError<anyhow::Error>,
    > {
        let _mutation_guard = self.mutation_lock.lock().await;
        let _persist_guard = self.persist_lock.lock().await;
        self.workspace
            .replace_snapshot_checked_persisting(snapshot, |workspace| async move {
                self.persist_workspace_snapshot_locked(workspace).await
            })
            .await
    }

    pub(crate) async fn mutate_saved_replay_tab_and_persist(
        &self,
        tab_id: &str,
        expected_revision: u64,
        operation: SavedReplayTabOperation,
        actor: &str,
    ) -> std::result::Result<WorkspaceStateSnapshot, WorkspaceTransformError<anyhow::Error>> {
        let _mutation_guard = self.mutation_lock.lock().await;
        let _persist_guard = self.persist_lock.lock().await;
        let path = workspace_path(&self.storage_dir);
        self.workspace
            .transform_snapshot_checked_persisting(
                expected_revision,
                |current| {
                    let mut next = transform_saved_replay_tab(current, tab_id, operation, actor)?;
                    next.session_id = Some(self.id());
                    next.revision = expected_revision + 1;
                    next.expected_active_session_id = None;
                    next.client_id = None;
                    next.client_version = 0;
                    validate_workspace_state(&next)?;
                    Ok(next)
                },
                |workspace| async move {
                    // Workspace-only persistence is also safe for a read-only
                    // inactive context. Do not hydrate its unrelated journals.
                    match tokio::task::spawn_blocking(move || {
                        ensure_existing_private_session_dir(
                            path.parent().expect("workspace has a session root"),
                        )
                        .map_err(|error| JsonWriteFailure {
                            error,
                            committed: false,
                        })?;
                        write_json_with_commit_status(&path, &workspace)
                    })
                    .await?
                    {
                        Ok(()) => Ok(None),
                        Err(failure) if failure.committed => Ok(Some(failure.error)),
                        Err(failure) => Err(failure.error),
                    }
                },
            )
            .await
    }

    async fn persist_workspace_snapshot_locked(
        &self,
        workspace: WorkspaceStateSnapshot,
    ) -> Result<WorkspacePersistCommit<Option<SessionMetadata>, anyhow::Error>> {
        self.persist_workspace_snapshot_locked_inner(workspace)
            .await
    }

    async fn persist_workspace_snapshot_locked_inner(
        &self,
        workspace: WorkspaceStateSnapshot,
    ) -> Result<WorkspacePersistCommit<Option<SessionMetadata>, anyhow::Error>> {
        validate_workspace_serialized_size(&workspace)
            .map_err(anyhow::Error::msg)
            .with_context(|| "workspace snapshot is too large to persist")?;
        validate_workspace_state(&workspace)
            .map_err(anyhow::Error::msg)
            .with_context(|| "workspace snapshot is invalid")?;
        // Write only the workspace file. This used to read snapshot.json, parse
        // it, swap the workspace field and rewrite the whole document, which
        // costs 1.35 GB of I/O and 3.3 s of CPU per edit on a real session for a
        // 1 MB payload. snapshot.json is left untouched; its embedded workspace
        // copy stays as the load-time fallback, and a corrupt snapshot.json is
        // repaired on the next load rather than here.
        // Keep replacement and the caller's in-memory publication in one poll:
        // yielding here would let cancellation leave memory behind disk. A slow
        // disk must not hold what else this worker has to do, so that moves on.
        let write = || self.write_workspace_snapshot(&workspace);
        let handle = tokio::runtime::Handle::current();
        let written = match handle.runtime_flavor() {
            // As in many tests: there is nothing that could move on.
            tokio::runtime::RuntimeFlavor::CurrentThread => write(),
            _ => tokio::task::block_in_place(write),
        };
        let finalization_error = match written {
            Ok(()) => None,
            Err(failure) if failure.committed => Some(failure.error),
            Err(failure) => return Err(failure.error),
        };
        Ok(WorkspacePersistCommit {
            value: None,
            finalization_error,
        })
    }

    fn write_workspace_snapshot(
        &self,
        workspace: &WorkspaceStateSnapshot,
    ) -> std::result::Result<(), JsonWriteFailure> {
        ensure_existing_private_session_dir(&self.storage_dir).map_err(|error| {
            JsonWriteFailure {
                error,
                committed: false,
            }
        })?;
        let path = workspace_path(&self.storage_dir);
        #[cfg(test)]
        {
            let fault = self.workspace_write_fault.lock().unwrap().take();
            let gate = self.workspace_commit_gate.lock().unwrap().take();
            if fault.is_some() || gate.is_some() {
                // Hooks affect only this context's workspace.json, once.
                let result = match fault {
                    Some(WorkspaceWriteFault::BeforeReplacement) => Err(JsonWriteFailure {
                        error: anyhow!("synthetic workspace failure before replacement"),
                        committed: false,
                    }),
                    Some(WorkspaceWriteFault::AfterReplacement) => {
                        write_json_finalizing(&path, workspace, |_| {
                            bail!("synthetic workspace finalization failure")
                        })
                    }
                    None => write_json_with_commit_status(&path, workspace),
                };
                if result
                    .as_ref()
                    .map_or_else(|failure| failure.committed, |_| true)
                {
                    if let Some(gate) = gate {
                        let _ = gate.entered.send(());
                        gate.resume
                            .recv_timeout(std::time::Duration::from_secs(30))
                            .expect("workspace commit test gate must be released");
                    }
                }
                return result;
            }
        }
        write_json_with_commit_status(&path, workspace)
    }

    #[cfg(test)]
    pub(crate) fn fail_next_workspace_write(&self, fault: WorkspaceWriteFault) {
        *self.workspace_write_fault.lock().unwrap() = Some(fault);
    }

    #[cfg(test)]
    pub(crate) fn pause_next_workspace_commit(&self) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (entered, ready) = oneshot::channel();
        let (resume, release) = mpsc::channel();
        *self.workspace_commit_gate.lock().unwrap() = Some(WorkspaceCommitGate {
            entered,
            resume: release,
        });
        (ready, resume)
    }

    #[cfg(test)]
    fn pause_next_snapshot_capture(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, ready) = oneshot::channel();
        let (resume, release) = oneshot::channel();
        *self.snapshot_capture_gate.lock().unwrap() = Some((entered, release));
        (ready, resume)
    }

    #[cfg(test)]
    fn pause_next_state_write(&self) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (entered, ready) = oneshot::channel();
        let (resume, release) = mpsc::channel();
        *self.state_persist_gate.lock().unwrap() = Some(SnapshotTestGate {
            phase: SnapshotTestPhase::Prepared,
            gate: WorkspaceCommitGate {
                entered,
                resume: release,
            },
        });
        (ready, resume)
    }

    #[cfg(test)]
    fn pause_next_state_handoff(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, ready) = oneshot::channel();
        let (resume, release) = oneshot::channel();
        *self.state_persist_handoff_gate.lock().unwrap() = Some((entered, release));
        (ready, resume)
    }

    #[cfg(test)]
    pub(crate) fn pause_next_snapshot(
        &self,
        phase: SnapshotTestPhase,
    ) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (entered, ready) = oneshot::channel();
        let (resume, release) = mpsc::channel();
        *self.snapshot_gate.lock().unwrap() = Some(SnapshotTestGate {
            phase,
            gate: WorkspaceCommitGate {
                entered,
                resume: release,
            },
        });
        (ready, resume)
    }

    /// Everything in the session document except the two big journal-backed
    /// sections, which are left empty. Written on its own to `state.json` so that
    /// changing a scanner finding, an intercept queue entry or a fuzzer attack
    /// does not rewrite the transactions — 89.9% of a real 1.35 GB session.
    async fn build_state_snapshot(
        &self,
        workspace: WorkspaceStateSnapshot,
    ) -> StoredSessionSnapshot {
        let fuzzer_revision = self.fuzzer.revision();
        StoredSessionSnapshot {
            fuzzer_revision,
            runtime: self.runtime.snapshot().await,
            transactions: Vec::new(),
            transaction_event_sequence: 0,
            websockets: Vec::new(),
            event_log: self.event_log.snapshot(Some(self.max_entries)).await,
            match_replace_rules: self.match_replace.snapshot().await,
            fuzzer_attacks: self.fuzzer.snapshot(Some(self.max_entries)).await,
            scanner_findings: self.scanner.snapshot(Some(self.max_entries)).await,
            findings_cleared_through: self.scanner.cleared_through(),
            scanner_config: self.scanner.get_config().await,
            intercept_rules: self.intercept_rules.snapshot().await,
            sequence_definitions: self.sequence.snapshot_definitions().await,
            sequence_runs: self.sequence.snapshot_runs(Some(self.max_entries)).await,
            recon: self.recon.snapshot(),
            template_scans: self.template_scans.snapshot(),
            access_checks: self.access.snapshot(),
            tcp_listeners: self.tcp_capture.listener_configs(),
            oast_callbacks: Some(self.oast.snapshot().await),
            oast_cleared_callback_keys: self.oast.snapshot_cleared_keys().await,
            oast_registration: self.oast.snapshot_registration().await,
            workspace,
            transaction_locators: HashMap::new(),
            transaction_lines_differ: false,
            replayed_transaction_journal: false,
            replayed_transaction_deletion: false,
            replayed_transaction_ids: HashSet::new(),
            replayed_websocket_journal: false,
            compactable_websocket_journal: false,
            unresolved_websocket_journal: false,
            damaged_history: None,
        }
    }

    /// The jobs running in this session, how much Intercept holds in it, and how
    /// much of that is TCP.
    pub async fn activity(&self) -> (Vec<&'static str>, usize, usize) {
        let running = [
            ("fuzzer", self.fuzzer.is_running()),
            ("scan", self.template_scans.is_running()),
            ("access", self.access.is_running()),
            ("recon", self.recon.is_running()),
        ]
        .into_iter()
        .filter_map(|(kind, running)| running.then_some(kind))
        .collect();
        let tcp = self.tcp_capture.policy().paused_count;
        let held = self.intercepts.held().await + self.response_intercepts.held().await + tcp;
        (running, held, tcp)
    }

    /// This session's overview from its live state. Only the parts it names are
    /// copied: the CLI lists sessions on most calls, and the event log or a
    /// fuzzer's results can be large.
    pub async fn overview(&self) -> SessionOverview {
        let state = StoredSessionSnapshot {
            runtime: self.runtime.snapshot().await,
            match_replace_rules: self.match_replace.snapshot().await,
            scanner_findings: self.scanner.snapshot(Some(self.max_entries)).await,
            recon: self.recon.snapshot(),
            template_scans: self.template_scans.snapshot(),
            workspace: self.workspace.snapshot().await,
            ..StoredSessionSnapshot::default()
        };
        SessionOverview::new(self.store.traffic_overview(&state.runtime).await, &state)
    }

    /// Lists a finding and returns its ID, or None when its issue is listed
    /// already. The listed one takes the new request when its own is gone, by
    /// Clear history or by retention: it could not be opened any more, and no
    /// row in History would show the issue.
    pub async fn list_finding(
        self: &Arc<Self>,
        finding: ScannerFinding,
        generation: u64,
    ) -> Option<Uuid> {
        if let Some(listed) = self.scanner.listed_request(&finding).await {
            if !self.store.contains(listed).await {
                return self
                    .scanner
                    .replace_listed(finding, listed, generation)
                    .await;
            }
        } else if self
            .scanner
            .push_if_generation(finding.clone(), generation)
            .await
        {
            return Some(finding.id);
        }
        // Listed before, or a moment ago by the answer of another host.
        if self.scanner.add_address(&finding, generation).await {
            self.schedule_state_persist();
        }
        None
    }

    /// Persists everything except transactions and websockets. Those two are
    /// durable through their own journals, so the callers that only changed a
    /// small component — an intercept enqueue, a scanner finding, a websocket
    /// open — can pay a few MB instead of the whole session document.
    pub async fn persist_state_only(&self) -> Result<()> {
        let persist_guard = self.persist_lock.clone().lock_owned().await;
        let state = self
            .build_state_snapshot(self.workspace.snapshot().await)
            .await;
        let storage_dir = self.storage_dir.clone();
        #[cfg(test)]
        let mut state_gate = self.state_persist_gate.lock().unwrap().take();
        // Recon inventories can be several MiB; keep fsync and serialization off
        // the async runtime, while retaining the permit through publication.
        tokio::task::spawn_blocking(move || {
            let _persist_guard = persist_guard;
            #[cfg(test)]
            wait_snapshot_gate(&mut state_gate, SnapshotTestPhase::Prepared);
            ensure_existing_private_session_dir(&storage_dir)?;
            write_state(&storage_dir, state)
        })
        .await
        .context("session state writer failed")?
    }

    /// What an API change to the small components needs: runtime settings,
    /// rules, the event log, OAST callbacks, sequence runs. They are all in
    /// state.json, and the session list's counts are refreshed with them. The
    /// full save copied the whole of transactions.ndjson for each, gigabytes on
    /// a large session for one intercept toggle; captured traffic is durable
    /// through its journal, and a full save still compacts that once it grows
    /// (JOURNAL_COMPACT_BYTES).
    pub async fn persist_state_mutation_locked(&self) -> Result<SessionMetadata> {
        let persist_guard = self.owned_persist_guard().await;
        // A request queued behind session deletion must not recreate its root.
        ensure_existing_private_session_dir(&self.storage_dir)?;
        let state = self
            .build_state_snapshot(self.workspace.snapshot().await)
            .await;
        let mut metadata = self
            .metadata
            .read()
            .expect("session metadata lock poisoned")
            .clone();
        // The request and websocket counts are the full save's to keep: these
        // changes leave captured traffic as it is.
        metadata.updated_at = Utc::now();
        metadata.event_count = state.event_log.len();
        metadata.fuzzer_count = state.fuzzer_attacks.len();
        metadata.rule_count = state.match_replace_rules.len();
        // Reuse the last full save's traffic summary rather than traversing
        // history for a small-component write. Derive the other fields from
        // the exact state being acknowledged, not a later live snapshot.
        metadata.overview = SessionOverview::new(
            TrafficOverview {
                top_hosts: metadata.overview.top_hosts.clone(),
                last_captured_at: metadata.overview.last_captured_at,
                marked_requests: metadata.overview.marked_requests,
            },
            &state,
        );
        let storage_dir = self.storage_dir.clone();
        tokio::task::spawn_blocking(move || {
            let _persist_guard = persist_guard;
            ensure_existing_private_session_dir(&storage_dir)?;
            write_state(&storage_dir, state)
        })
        .await
        .context("session state writer failed")??;
        // Registry-owned fields may have moved meanwhile, as in a full save.
        let mut current = self
            .metadata
            .write()
            .expect("session metadata lock poisoned");
        metadata.name.clone_from(&current.name);
        metadata.created_by.clone_from(&current.created_by);
        metadata.group.clone_from(&current.group);
        metadata.created_at = current.created_at;
        metadata.last_opened_at = current.last_opened_at;
        metadata.updated_at = metadata.updated_at.max(current.updated_at);
        *current = metadata.clone();
        Ok(metadata)
    }

    async fn persist_with_workspace_snapshot_locked(
        &self,
        workspace: WorkspaceStateSnapshot,
        persist_guard: OwnedMutexGuard<()>,
        full_save: Arc<()>,
    ) -> Result<SessionMetadata> {
        validate_workspace_serialized_size(&workspace)
            .map_err(anyhow::Error::msg)
            .with_context(|| "workspace snapshot is too large to persist")?;
        validate_workspace_state(&workspace)
            .map_err(anyhow::Error::msg)
            .with_context(|| "workspace snapshot is invalid")?;
        // Live HTTP history and journal replay are uncapped. Limiting only the
        // snapshot silently loses older records when the session next reloads.
        let mut transactions = self
            .store
            .snapshot_for_persistence(None)
            .await
            .with_context(|| {
                format!(
                    "failed to rotate transaction journal for {}",
                    self.storage_dir.display()
                )
            })?;
        #[cfg(test)]
        {
            let gate = self.snapshot_capture_gate.lock().unwrap().take();
            if let Some((entered, resume)) = gate {
                let _ = entered.send(());
                let _ = resume.await;
            }
        }
        let websocket_revision = self.websockets.revision();
        let websockets = self
            .websockets
            .snapshot_to_save(Some(self.max_entries))
            .await;
        let mut state = self.build_state_snapshot(workspace).await;
        // The two big sections are the only ones that need the full document
        // rewritten; everything else is a few MB and gets its own file. Cloning
        // `state` here copies only those small sections — the big ones are still
        // empty at this point.
        let mut snapshot = state.clone();
        snapshot.websockets = websockets;
        snapshot.transaction_event_sequence = transactions.latest_event_sequence;

        let mut metadata = self
            .metadata
            .read()
            .expect("session metadata lock poisoned")
            .clone();
        metadata.updated_at = Utc::now();
        metadata.request_count = transactions.len();
        metadata.websocket_count = snapshot.websockets.len();
        metadata.event_count = snapshot.event_log.len();
        metadata.fuzzer_count = snapshot.fuzzer_attacks.len();
        metadata.rule_count = snapshot.match_replace_rules.len();
        let records = transactions.iter().map(|(record, _)| &**record);
        metadata.overview = SessionOverview::new(
            TrafficOverview::from_records(records, &snapshot.runtime),
            &snapshot,
        );
        // This save empties the journals.
        metadata.counted_journals = None;

        let snapshot_file = snapshot_path(&self.storage_dir);
        let snapshot_start = Arc::clone(&self.snapshot_start);
        let transactions_file = transactions_path(&self.storage_dir);
        let storage_dir = self.storage_dir.clone();
        let store = Arc::clone(&self.store);
        let websocket_journal_tx = self.websocket_journal_tx.clone();
        let confirmed_compaction = Arc::clone(&self.confirmed_transaction_compaction_sequence);
        let session_id = self.id;
        let live_metadata = Arc::clone(&self.metadata);
        #[cfg(test)]
        let mut snapshot_gate = self.snapshot_gate.lock().unwrap().take();
        // Cancellation only drops the waiter. The owned permit stays with the
        // writer through publication and journal cleanup, so a second snapshot
        // cannot rotate its checkpoint or replace its source underneath it.
        let (metadata, _persist_guard) = tokio::task::spawn_blocking(move || -> Result<_> {
            let _persist_guard = persist_guard;
            let _full_save = full_save;
            ensure_existing_private_session_dir(&storage_dir)?;
            let mut prepared = prepare_transactions_save(
                &transactions_file,
                &transactions,
                transactions.annotated_since(),
                transactions.rows_are_gone,
            )?;
            #[cfg(test)]
            wait_snapshot_gate(&mut snapshot_gate, SnapshotTestPhase::Prepared);
            if prepared.metadata.is_some() {
                invalidate_transactions_meta(&storage_dir)?;
            }
            let locators = prepared.locators.clone();
            transactions.let_go_of_rows();
            store.publish_persistence_snapshot(&transactions, locators, || {
                #[cfg(test)]
                wait_snapshot_gate(&mut snapshot_gate, SnapshotTestPhase::BeforeRename);
                prepared.rename_into_place(&transactions_file)
            })?;
            #[cfg(test)]
            wait_snapshot_gate(&mut snapshot_gate, SnapshotTestPhase::Published);
            // No fallible finalization runs between replacement and publishing
            // its locators. Even a later failure must leave readers on this file.
            prepared.finalize(&transactions_file)?;
            // Before the copy in snapshot.json: a load takes an attack from
            // this file where both have it.
            write_fuzzer_attacks(&storage_dir, &mut state)?;
            write_snapshot(
                &snapshot_file,
                &mut snapshot,
                websocket_revision,
                &snapshot_start,
            )?;
            write_state(&storage_dir, state)?;
            #[cfg(test)]
            wait_snapshot_gate(&mut snapshot_gate, SnapshotTestPhase::BeforeCleanup);
            if transactions.journal_rotation_confirmed {
                match discard_transaction_journal_checkpoint(&storage_dir) {
                    Ok(()) => {
                        confirmed_compaction.fetch_max(
                            transactions.latest_event_sequence,
                            Ordering::Release,
                        );
                        store.mark_retention_compacted(transactions.latest_event_sequence);
                    }
                    Err(error) => warn!(
                        %error,
                        %session_id,
                        "failed to remove transaction journal checkpoint after writing session snapshot"
                    ),
                }
            }
            if let Some(tx) = &websocket_journal_tx {
                if let Err(error) = clear_websocket_journal(tx) {
                    warn!(%error, %session_id, "failed to clear websocket journal after writing session snapshot");
                }
            }
            // A canceled caller must not skip live bookkeeping. Registry-owned
            // fields may have advanced during a concurrent rename/activation.
            let mut current = live_metadata.write().expect("session metadata lock poisoned");
            metadata.name.clone_from(&current.name);
            metadata.created_by.clone_from(&current.created_by);
            metadata.group.clone_from(&current.group);
            metadata.created_at = current.created_at;
            metadata.last_opened_at = current.last_opened_at;
            metadata.updated_at = metadata.updated_at.max(current.updated_at);
            *current = metadata.clone();
            drop(current);
            Ok((metadata, _persist_guard))
        })
        .await
        .context("session snapshot writer panicked")??;
        // Still under the persist guard, which a frame waits for.
        self.websockets_unsaved.store(false, Ordering::Release);
        Ok(metadata)
    }
}

fn is_disk_full(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::StorageFull
}

fn io_cause(error: &anyhow::Error) -> Option<&io::Error> {
    error.chain().find_map(|cause| cause.downcast_ref())
}

fn unsaved_reason(error: &anyhow::Error) -> String {
    match io_cause(error) {
        Some(cause) if is_disk_full(cause) => "the disk is full".to_string(),
        Some(cause) => cause.to_string(),
        None => "the session's files cannot be written".to_string(),
    }
}

/// The note on a row whose response is still being read.
pub(crate) const STREAMING_NOTE: &str = "Streaming response capture is still in progress.";
const UNSAVED_RESPONSE_NOTE: &str = "The response was not saved before Sniper ended.";

/// Nothing goes on reading a response that Sniper stopped in, and its row said
/// for good that something did. It may have been read to its end: a full disk
/// can take the row and not the response.
fn close_restored_open_responses(records: &mut [TransactionRecord]) {
    for note in records.iter_mut().flat_map(|record| &mut record.notes) {
        if note == STREAMING_NOTE {
            *note = UNSAVED_RESPONSE_NOTE.to_string();
        }
    }
}

fn close_restored_open_websockets(records: &mut [WebSocketSessionRecord]) -> bool {
    let mut changed = false;
    for record in records {
        if record.closed_at.is_none() {
            // It ended while nothing ran here. Its last frame is the last that is
            // known of it, and one without a frame has no duration to show.
            let last = record.frames.last().map(|frame| frame.captured_at);
            if let Some(last) = last {
                record.duration_ms.get_or_insert_with(|| {
                    last.signed_duration_since(record.started_at)
                        .num_milliseconds()
                        .max(0) as u64
                });
            }
            record.closed_at = Some(last.unwrap_or(record.started_at));
            record
                .notes
                .push("Sniper restarted before this WebSocket session was closed.".to_string());
            changed = true;
        }
    }
    changed
}

/// What a load says of the TCP records that it could not read and renamed.
fn left_out_connections(set_aside: &[PathBuf]) -> Option<EventLogEntry> {
    let name = set_aside.first()?.file_name()?;
    let records = match set_aside.len() {
        1 => "1 connection is left out. Its record is".to_string(),
        count => format!("{count} connections are left out. The first record is"),
    };
    Some(EventLogEntry::new(
        EventLevel::Warn,
        "session",
        "Part of the TCP history could not be read",
        format!("{records} kept as tcp-history/{}.", name.to_string_lossy()),
        None,
    ))
}

/// Writes `state.json` without the workspace, which `workspace.json` holds:
/// Replay's answers are megabytes, and every held request wrote them again.
/// While that file is missing or older, the copy may be the newest there is.
fn write_state(storage_dir: &Path, mut state: StoredSessionSnapshot) -> Result<()> {
    if saved_revision(&workspace_path(storage_dir))
        .is_some_and(|saved| saved >= state.workspace.revision)
    {
        state.workspace = WorkspaceStateSnapshot::default();
    }
    write_fuzzer_attacks(storage_dir, &mut state)?;
    write_json(&state_path(storage_dir), &state)
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct StoredFuzzerAttacks {
    revision: u64,
    attacks: Vec<FuzzerAttackRecord>,
}

/// Takes the Fuzzer's attacks out of what goes to `state.json`, once
/// `fuzzer.json` has them as they are.
fn write_fuzzer_attacks(storage_dir: &Path, state: &mut StoredSessionSnapshot) -> Result<()> {
    let path = fuzzer_path(storage_dir);
    let fuzzer = StoredFuzzerAttacks {
        revision: state.fuzzer_revision,
        attacks: std::mem::take(&mut state.fuzzer_attacks),
    };
    // Most sessions have no attack, and get no file.
    if saved_revision(&path).map_or(fuzzer.attacks.is_empty(), |saved| saved == fuzzer.revision) {
        return Ok(());
    }
    write_json(&path, &fuzzer)
}

/// The revision is the first thing in `workspace.json` and `fuzzer.json`. Any
/// other start is no file of ours to rely on.
fn saved_revision(path: &Path) -> Option<u64> {
    let mut head = [0; 64];
    let mut file = fs::File::open(path).ok()?;
    let read = file.read(&mut head).ok()?;
    let head = std::str::from_utf8(&head[..read]).ok()?;
    let head = head.strip_prefix('{')?.trim_start();
    let revision = head.strip_prefix("\"revision\":")?.split_once(',')?.0;
    revision.trim().parse().ok()
}

/// Writes `state.json` for a snapshot whose transactions are taken out. The
/// WebSocket records are in `snapshot.json`.
fn write_state_without_traffic(storage_dir: &Path, snapshot: &StoredSessionSnapshot) -> Result<()> {
    let mut state_only = snapshot.clone();
    state_only.websockets.clear();
    state_only.transaction_event_sequence = 0;
    write_fuzzer_attacks(storage_dir, &mut state_only)?;
    write_json(&state_path(storage_dir), &state_only)
}

/// Scans the journal's rows that no saved finding names, for the findings a
/// crash took. Rows up to `cleared_through` had theirs cleared; 0 is no clear.
/// A saved finding stays the one of its issue. Where they are too many, the
/// oldest go, but not those that no scan makes again: an agent's and an Active
/// Scan's. `saved` reads a row with its bodies from the file, if it is there.
fn recover_missing_scanner_findings(
    session: Uuid,
    findings: Vec<ScannerFinding>,
    transactions: &[TransactionRecord],
    recovered_record_ids: &HashSet<Uuid>,
    cleared_through: u64,
    config: &ScannerConfig,
    max_entries: usize,
    saved: impl Fn(Uuid) -> Option<TransactionRecord>,
) -> Vec<ScannerFinding> {
    let covered_records: HashSet<Uuid> = findings.iter().map(|finding| finding.record_id).collect();
    let findings = crate::scanner::distinct_findings(findings);
    let mut told = crate::access::inputs::Retested::default();
    for finding in findings.iter().filter(|it| it.is_of_a_check()) {
        let id = finding.record_id;
        let replayed = || transactions.iter().find(|it| it.id == id).cloned();
        told.add(finding.clone(), saved(id).or_else(replayed));
    }
    let mut recovery = crate::scanner::Rescan::new(config.clone())
        .for_session(session)
        .without(told)
        .beside(&findings);
    for record in transactions {
        if (cleared_through == 0 || record.sequence > cleared_through)
            && recovered_record_ids.contains(&record.id)
            && !covered_records.contains(&record.id)
        {
            recovery.scan(record);
        }
    }
    let kept = findings
        .iter()
        .filter(|finding| finding.outlives_rescan())
        .count();
    let mut room = max_entries.saturating_sub(kept);
    let (mut recovered, _) = recovery.finish();
    recovered.extend(findings);
    recovered.retain(|finding| {
        if finding.outlives_rescan() {
            return true;
        }
        let fits = room > 0;
        room = room.saturating_sub(1);
        fits
    });
    recovered.truncate(max_entries);

    recovered
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum SessionRenameFault {
    BeforeReplacement,
    AfterReplacement,
}

pub(crate) struct SessionRenameCommit {
    pub metadata: SessionMetadata,
    pub finalization_error: Option<anyhow::Error>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionDeleteWrite {
    Commit,
    Prune,
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum SessionDeleteFault {
    BeforeReplacement,
    AfterReplacement,
}

pub(crate) struct SessionDeleteCommit {
    pub finalization_error: Option<anyhow::Error>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionMetadataWrite {
    Create,
    Update,
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum SessionMetadataFault {
    BeforeReplacement,
    AfterReplacement,
}

pub(crate) struct SessionActivationCommit {
    pub metadata: SessionMetadata,
    pub finalization_error: Option<anyhow::Error>,
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum SessionActivationFault {
    BeforeReplacement,
    AfterReplacement,
}

#[cfg(test)]
struct SessionActivationGate {
    entered: oneshot::Sender<()>,
    resume: mpsc::Receiver<()>,
}

pub struct SessionRegistry {
    root_dir: PathBuf,
    registry_path: PathBuf,
    max_entries: usize,
    max_transaction_entries: usize,
    max_frames_per_session: usize,
    inner: RwLock<SessionRegistrySnapshot>,
    /// The session that should be the active one and why it did not open.
    refused_at_start: Option<(Uuid, String)>,
    #[cfg(test)]
    rename_fault: std::sync::Mutex<Option<SessionRenameFault>>,
    #[cfg(test)]
    delete_fault: std::sync::Mutex<Option<(SessionDeleteWrite, SessionDeleteFault)>>,
    #[cfg(test)]
    metadata_fault: std::sync::Mutex<Option<(SessionMetadataWrite, SessionMetadataFault)>>,
    #[cfg(test)]
    activation_fault: std::sync::Mutex<Option<SessionActivationFault>>,
    #[cfg(test)]
    activation_gate: std::sync::Mutex<Option<SessionActivationGate>>,
    #[cfg(test)]
    activation_panic: AtomicBool,
    /// Holds the next context load, writable or read-only, where it starts.
    #[cfg(test)]
    context_load_gate: std::sync::Mutex<Option<SessionActivationGate>>,
}

impl SessionRegistry {
    pub fn load_or_create(
        data_dir: &Path,
        max_entries: usize,
        max_frames_per_session: usize,
    ) -> Result<(Self, Arc<SessionContext>)> {
        Self::load_or_create_with_transaction_limit(
            data_dir,
            max_entries,
            max_entries,
            max_frames_per_session,
        )
    }

    pub fn load_or_create_with_transaction_limit(
        data_dir: &Path,
        max_entries: usize,
        max_transaction_entries: usize,
        max_frames_per_session: usize,
    ) -> Result<(Self, Arc<SessionContext>)> {
        let root_dir = data_dir.join(SESSIONS_DIR);
        create_private_dir_all(&root_dir).with_context(|| {
            format!("failed to create sessions directory {}", root_dir.display())
        })?;
        let registry_path = root_dir.join(REGISTRY_FILE);
        // Inventory before registry recovery: rebuilding a missing/corrupt
        // registry must not turn uncertain deletion evidence into orphan data.
        let quarantines = inspect_quarantined_session_storage(&root_dir)?;

        let mut repair_registry = false;
        let mut registry = match fs::read(&registry_path) {
            Ok(bytes) => match serde_json::from_slice::<StoredSessionRegistrySnapshot>(&bytes) {
                Ok(snapshot) => {
                    if !quarantines.is_empty()
                        && serde_json::from_slice::<serde_json::Value>(&bytes)?
                            .get("sessions")
                            .is_none()
                    {
                        return Err(quarantine_recovery_required(
                            &root_dir,
                            &quarantines[0],
                            "the registry does not declare session membership",
                        ));
                    }
                    let (snapshot, repaired) = snapshot.into_snapshot();
                    restore_uncommitted_deletions(&root_dir, &snapshot, &quarantines)?;
                    repair_registry |= repaired;
                    snapshot
                }
                Err(error) => {
                    if let Some(path) = quarantines.first() {
                        return Err(quarantine_recovery_required(
                            &root_dir,
                            path,
                            "the registry is corrupt",
                        ));
                    }
                    warn!(
                        ?error,
                        path = %registry_path.display(),
                        "discarding corrupt session registry"
                    );
                    move_corrupt_session_file_aside(&registry_path, "registry")?;
                    repair_registry = true;
                    rebuild_registry_from_session_dirs(
                        &root_dir,
                        max_entries,
                        max_transaction_entries,
                    )?
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if let Some(path) = quarantines.first() {
                    return Err(quarantine_recovery_required(
                        &root_dir,
                        path,
                        "the registry is missing",
                    ));
                }
                let snapshot = rebuild_registry_from_session_dirs(
                    &root_dir,
                    max_entries,
                    max_transaction_entries,
                )?;
                write_json(&registry_path, &snapshot)?;
                snapshot
            }
            Err(error) if registry_path.is_dir() => {
                if let Some(path) = quarantines.first() {
                    return Err(quarantine_recovery_required(
                        &root_dir,
                        path,
                        "the registry path is not a file",
                    ));
                }
                warn!(
                    ?error,
                    path = %registry_path.display(),
                    "discarding invalid session registry path"
                );
                move_corrupt_session_file_aside(&registry_path, "registry")?;
                repair_registry = true;
                rebuild_registry_from_session_dirs(&root_dir, max_entries, max_transaction_entries)?
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "failed to read session registry {}",
                        registry_path.display()
                    )
                })
            }
        };

        remove_interrupted_saves(&root_dir);

        if remove_orphan_quarantined_deleted_session_storage(&root_dir) {
            repair_registry = true;
        }

        if normalize_registry_snapshot(&root_dir, &mut registry) {
            repair_registry = true;
        }

        if registry.sessions.is_empty() {
            registry = rebuild_registry_from_session_dirs_excluding(
                &root_dir,
                max_entries,
                max_transaction_entries,
                &registry
                    .deleted_session_ids
                    .iter()
                    .copied()
                    .collect::<HashSet<_>>(),
            )?;
            repair_registry = true;
        }

        if recover_unregistered_session_dirs(
            &root_dir,
            max_entries,
            max_transaction_entries,
            &mut registry,
        )? {
            repair_registry = true;
        }

        if normalize_registry_snapshot(&root_dir, &mut registry) {
            repair_registry = true;
        }

        if !registry
            .sessions
            .iter()
            .any(|session| session.id == registry.active_session_id)
        {
            registry.active_session_id = registry.sessions[0].id;
            repair_registry = true;
        }

        // The registry has the counts of each session's last full save. What it
        // took in after that is in its journals alone if Sniper was killed.
        let first_id = registry
            .reopen_session_id
            .filter(|id| registry.sessions.iter().any(|session| session.id == *id))
            .unwrap_or(registry.active_session_id);
        for session in &mut registry.sessions {
            // The one that is opened below says its counts itself.
            repair_registry |= session.id != first_id
                && count_journaled_traffic(
                    &root_dir,
                    session,
                    max_entries,
                    max_transaction_entries,
                );
        }

        if repair_registry {
            write_json(&registry_path, &registry)?;
        }

        let mut this = Self {
            root_dir,
            registry_path,
            max_entries,
            max_transaction_entries,
            max_frames_per_session,
            inner: RwLock::new(registry.clone()),
            refused_at_start: None,
            #[cfg(test)]
            rename_fault: std::sync::Mutex::new(None),
            #[cfg(test)]
            delete_fault: std::sync::Mutex::new(None),
            #[cfg(test)]
            metadata_fault: std::sync::Mutex::new(None),
            #[cfg(test)]
            activation_fault: std::sync::Mutex::new(None),
            #[cfg(test)]
            activation_gate: std::sync::Mutex::new(None),
            #[cfg(test)]
            activation_panic: AtomicBool::new(false),
            #[cfg(test)]
            context_load_gate: std::sync::Mutex::new(None),
        };
        // The active session, or else the one opened last before it: what is
        // wrong with one session must not keep the others out of reach.
        let mut candidates = this.ordered_sessions(|session, active| {
            (
                (session.id != first_id, !active),
                session.id,
                session.name.clone(),
            )
        });
        candidates.sort_by_key(|(order, ..)| *order);
        let mut refused: Option<(Uuid, String, anyhow::Error)> = None;
        for (_, id, name) in candidates {
            match this.load_context(id) {
                Ok(context) => {
                    let instead_of = refused.as_ref().map(|(id, ..)| *id);
                    // Not before it is open: a start that opens none must not
                    // leave another session active than the one it found.
                    context.replace_metadata(this.touch_active_session(id, instead_of)?);
                    if let Some((id, name, error)) = refused {
                        context.event_log.push_at_load(EventLogEntry::new(
                            EventLevel::Error,
                            "session",
                            "A session did not open",
                            format!("{name}: {error:#}"),
                            None,
                        ));
                        this.refused_at_start = Some((id, format!("{error:#}")));
                    }
                    return Ok((this, context));
                }
                Err(error) => {
                    warn!(?error, session_id = %id, "a session did not open at the start");
                    // The registry is written with the session that opens.
                    let mut registry = this.inner.write().expect("session registry lock poisoned");
                    if let Some(session) = registry.sessions.iter_mut().find(|it| it.id == id) {
                        count_journaled_traffic(
                            &this.root_dir,
                            session,
                            max_entries,
                            max_transaction_entries,
                        );
                    }
                    refused.get_or_insert((id, name, error));
                }
            }
        }
        Err(refused.map_or_else(
            || anyhow!("there is no session to open"),
            |(.., error)| error,
        ))
    }

    // Sort references so a poll never copies overviews or builds storage paths.
    fn ordered_sessions<T>(&self, project: impl Fn(&SessionMetadata, bool) -> T) -> Vec<T> {
        let registry = self.inner.read().expect("session registry lock poisoned");
        let mut sessions = registry.sessions.iter().collect::<Vec<_>>();
        sessions.sort_by_key(|session| std::cmp::Reverse(session.last_opened_at));
        sessions
            .into_iter()
            .map(|session| project(session, session.id == registry.active_session_id))
            .collect()
    }

    fn summary_for(&self, metadata: &SessionMetadata, active: bool) -> SessionSummary {
        session_summary(metadata, &session_dir(&self.root_dir, metadata.id), active)
    }

    pub(crate) fn summary(&self, id: Uuid) -> Option<SessionSummary> {
        let registry = self.inner.read().expect("session registry lock poisoned");
        let metadata = registry.sessions.iter().find(|session| session.id == id)?;
        Some(self.summary_for(metadata, id == registry.active_session_id))
    }

    pub fn summaries(&self) -> Vec<SessionSummary> {
        self.ordered_sessions(|metadata, active| self.summary_for(metadata, active))
    }

    pub(crate) fn activity_rows(&self) -> Vec<SessionActivity> {
        self.ordered_sessions(|metadata, active| SessionActivity {
            id: metadata.id,
            name: metadata.name.clone(),
            group: metadata.group.clone(),
            active,
            ..Default::default()
        })
    }

    pub fn listings(&self) -> Vec<SessionListing> {
        self.ordered_sessions(|metadata, active| SessionListing {
            summary: self.summary_for(metadata, active),
            overview: metadata.overview.clone(),
            storage_bytes: 0,
            tcp_connection_count: None,
            created_by: metadata.created_by.clone(),
            group: metadata.group.clone(),
        })
    }

    pub fn active_session_id(&self) -> Uuid {
        self.inner
            .read()
            .expect("session registry lock poisoned")
            .active_session_id
    }

    pub fn create_session(&self, name: Option<String>) -> Result<SessionMetadata> {
        self.create_session_as(name, None, None)
    }

    /// `create_session`, with who makes the session and the group it starts
    /// in.
    pub fn create_session_as(
        &self,
        name: Option<String>,
        created_by: Option<String>,
        group: Option<String>,
    ) -> Result<SessionMetadata> {
        let now = Utc::now();
        let metadata = SessionMetadata {
            id: Uuid::new_v4(),
            name: normalize_session_name(name.as_deref(), now)?,
            created_at: now,
            updated_at: now,
            last_opened_at: now,
            request_count: 0,
            websocket_count: 0,
            event_count: 0,
            fuzzer_count: 0,
            rule_count: 0,
            overview: SessionOverview::default(),
            created_by,
            group: session_group_name(group.as_deref())?,
            counted_journals: None,
        };

        persist_session_snapshot(&self.root_dir, &metadata, &StoredSessionSnapshot::default())?;
        let registry_result = {
            let mut registry = self.inner.write().expect("session registry lock poisoned");
            let mut next = registry.clone();
            next.sessions.push(metadata.clone());
            next.deleted_session_ids
                .retain(|deleted_id| *deleted_id != metadata.id);
            match self.write_registry_metadata(&next, SessionMetadataWrite::Create) {
                Ok(()) => {
                    *registry = next;
                    Ok(())
                }
                Err(failure) => {
                    if failure.committed {
                        *registry = next;
                    }
                    Err(failure)
                }
            }
        };
        if let Err(failure) = registry_result {
            // A visible registry entry must retain its storage even when the
            // write's durability could not be acknowledged to the caller.
            if !failure.committed {
                let _ = fs::remove_dir_all(session_dir(&self.root_dir, metadata.id));
            }
            return Err(failure.error);
        }
        Ok(metadata)
    }

    pub fn activate_session(&self, id: Uuid) -> Result<SessionMetadata> {
        self.touch_active_session(id, None)
    }

    /// Puts the session in a group, or takes it out when the name is blank
    /// or missing.
    pub fn set_session_group(&self, id: Uuid, group: Option<&str>) -> Result<SessionMetadata> {
        let group = session_group_name(group)?;
        let mut registry = self.inner.write().expect("session registry lock poisoned");
        let mut next = registry.clone();
        let metadata = next
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or_else(|| anyhow!("session {id} was not found"))?;
        metadata.group = group;
        let changed = metadata.clone();
        self.replace_registry(&mut registry, next)?;
        Ok(changed)
    }

    /// Gives every session of a group another name, or none, in one write:
    /// the group is renamed, joins one there is, or ends. Returns how many
    /// sessions it had.
    pub fn rename_session_group(&self, from: &str, to: Option<&str>) -> Result<usize> {
        let to = session_group_name(to)?;
        let mut registry = self.inner.write().expect("session registry lock poisoned");
        let mut next = registry.clone();
        let mut moved = 0;
        for session in &mut next.sessions {
            if session.group.as_deref() == Some(from) {
                session.group.clone_from(&to);
                moved += 1;
            }
        }
        if moved == 0 {
            bail!("session group {from} was not found");
        }
        self.replace_registry(&mut registry, next)?;
        Ok(moved)
    }

    /// Writes `next` and makes it the registry. One that reached the disk
    /// without its write being confirmed is the registry all the same.
    fn replace_registry(
        &self,
        registry: &mut SessionRegistrySnapshot,
        next: SessionRegistrySnapshot,
    ) -> Result<()> {
        match self.write_registry_metadata(&next, SessionMetadataWrite::Update) {
            Ok(()) => {
                *registry = next;
                Ok(())
            }
            Err(failure) => {
                if failure.committed {
                    *registry = next;
                }
                Err(failure.error)
            }
        }
    }

    pub fn rename_session(&self, id: Uuid, name: &str) -> Result<SessionMetadata> {
        let commit = self.rename_session_with_commit_status(id, name)?;
        match commit.finalization_error {
            Some(error) => Err(error),
            None => Ok(commit.metadata),
        }
    }

    pub(crate) fn rename_session_with_commit_status(
        &self,
        id: Uuid,
        name: &str,
    ) -> Result<SessionRenameCommit> {
        let name = name.trim();
        if name.is_empty() {
            bail!("session name cannot be blank");
        }
        if name.len() > MAX_SESSION_NAME_BYTES {
            bail!("session name cannot exceed {MAX_SESSION_NAME_BYTES} bytes");
        }
        if name.chars().any(char::is_control) {
            bail!("session name cannot contain control characters");
        }

        let mut registry = self.inner.write().expect("session registry lock poisoned");
        let mut next = registry.clone();
        let metadata = next
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or_else(|| anyhow!("session {id} was not found"))?;
        if metadata.name != name {
            metadata.name = name.to_owned();
            metadata.updated_at = metadata.updated_at.max(Utc::now());
        }
        // Even an unchanged name must persist: an earlier replacement may have
        // been visible without its finalization being acknowledged.
        let renamed = metadata.clone();
        let finalization_error = match self.write_renamed_registry(&next) {
            Ok(()) => None,
            Err(failure) if failure.committed => Some(failure.error),
            Err(failure) => return Err(failure.error),
        };
        // Replacement is already visible even when finalization fails. Publish
        // the same metadata so a later snapshot cannot restore the old name.
        // This does not establish crash durability; the caller still gets Err.
        *registry = next;
        Ok(SessionRenameCommit {
            metadata: renamed,
            finalization_error,
        })
    }

    #[cfg(test)]
    pub(crate) fn fail_next_rename(&self, fault: SessionRenameFault) {
        *self.rename_fault.lock().unwrap() = Some(fault);
    }

    fn write_renamed_registry(
        &self,
        next: &SessionRegistrySnapshot,
    ) -> std::result::Result<(), JsonWriteFailure> {
        #[cfg(test)]
        if let Some(fault) = self.rename_fault.lock().unwrap().take() {
            return match fault {
                SessionRenameFault::BeforeReplacement => Err(JsonWriteFailure {
                    error: anyhow!("synthetic rename failure before replacement"),
                    committed: false,
                }),
                SessionRenameFault::AfterReplacement => {
                    write_json_finalizing(&self.registry_path, next, |_| {
                        bail!("synthetic rename finalization failure")
                    })
                }
            };
        }
        write_json_with_commit_status(&self.registry_path, next)
    }

    pub fn update_metadata(&self, mut metadata: SessionMetadata) -> Result<()> {
        let mut registry = self.inner.write().expect("session registry lock poisoned");
        let mut next = registry.clone();
        let Some(existing) = next
            .sessions
            .iter_mut()
            .find(|session| session.id == metadata.id)
        else {
            return Err(anyhow!("session {} was not found", metadata.id));
        };
        // A snapshot writer can finish after a rename or activation. These
        // fields belong to the registry, not to the writer's earlier snapshot.
        metadata.name.clone_from(&existing.name);
        metadata.created_by.clone_from(&existing.created_by);
        metadata.group.clone_from(&existing.group);
        metadata.created_at = existing.created_at;
        metadata.last_opened_at = existing.last_opened_at;
        metadata.updated_at = metadata.updated_at.max(existing.updated_at);
        *existing = metadata;
        let finalization_error =
            match self.write_registry_metadata(&next, SessionMetadataWrite::Update) {
                Ok(()) => None,
                Err(failure) if failure.committed => Some(failure.error),
                Err(failure) => return Err(failure.error),
            };
        // Later registry writes clone this snapshot, so leaving it stale would
        // overwrite metadata whose replacement is already visible on disk.
        *registry = next;
        match finalization_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    #[cfg(test)]
    pub(crate) fn fail_next_metadata_write(
        &self,
        purpose: SessionMetadataWrite,
        fault: SessionMetadataFault,
    ) {
        *self.metadata_fault.lock().unwrap() = Some((purpose, fault));
    }

    fn write_registry_metadata(
        &self,
        next: &SessionRegistrySnapshot,
        _purpose: SessionMetadataWrite,
    ) -> std::result::Result<(), JsonWriteFailure> {
        #[cfg(test)]
        {
            let fault = {
                let mut fault = self.metadata_fault.lock().unwrap();
                if fault
                    .as_ref()
                    .is_some_and(|(purpose, _)| *purpose == _purpose)
                {
                    fault.take().map(|(_, fault)| fault)
                } else {
                    None
                }
            };
            if let Some(fault) = fault {
                return match fault {
                    SessionMetadataFault::BeforeReplacement => Err(JsonWriteFailure {
                        error: anyhow!("synthetic metadata failure before replacement"),
                        committed: false,
                    }),
                    SessionMetadataFault::AfterReplacement => {
                        write_json_finalizing(&self.registry_path, next, |_| {
                            bail!("synthetic metadata finalization failure")
                        })
                    }
                };
            }
        }
        write_json_with_commit_status(&self.registry_path, next)
    }

    pub fn contains_session(&self, id: Uuid) -> bool {
        let registry = self.inner.read().expect("session registry lock poisoned");
        registry.sessions.iter().any(|session| session.id == id)
    }

    /// Tells the registry what a session holds now without saving the session
    /// in full. A full save does this as it finishes, and a load does when it
    /// replays the journal. Between the two the session list shows the counts
    /// of the last full save, so whoever saves less than that says here what
    /// changed.
    pub(crate) fn refresh_metadata(
        &self,
        id: Uuid,
        refresh: impl FnOnce(&mut SessionMetadata),
    ) -> Result<()> {
        let mut metadata = self
            .inner
            .read()
            .expect("session registry lock poisoned")
            .sessions
            .iter()
            .find(|session| session.id == id)
            .cloned()
            .ok_or_else(|| anyhow!("session {id} was not found"))?;
        let before = metadata.clone();
        refresh(&mut metadata);
        // Nothing to tell: the registry is not written, and the session is
        // not said to have changed now.
        if metadata == before {
            return Ok(());
        }
        metadata.updated_at = Utc::now();
        self.update_metadata(metadata)
    }

    pub fn delete_session(&self, id: Uuid) -> Result<()> {
        let commit = self.delete_session_with_commit_status(id)?;
        match commit.finalization_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub(crate) fn delete_session_with_commit_status(
        &self,
        id: Uuid,
    ) -> Result<SessionDeleteCommit> {
        let mut registry = self.inner.write().expect("session registry lock poisoned");
        if registry.active_session_id == id {
            return Err(anyhow!("cannot delete the active session"));
        }
        let mut next = registry.clone();
        if !next.sessions.iter().any(|session| session.id == id) {
            return Err(anyhow!("session {id} was not found"));
        }

        let storage_dir = session_dir(&self.root_dir, id);
        let storage_metadata = session_storage_metadata(&storage_dir)?;
        let quarantined_storage = if storage_metadata.is_some() {
            let quarantine_dir = deleted_session_dir(&self.root_dir, id);
            crate::platform::rename(&storage_dir, &quarantine_dir).with_context(|| {
                format!(
                    "failed to quarantine session storage directory {}",
                    storage_dir.display()
                )
            })?;
            Some(quarantine_dir)
        } else {
            None
        };

        next.sessions.retain(|session| session.id != id);
        if !next.deleted_session_ids.contains(&id) {
            next.deleted_session_ids.push(id);
        }
        let finalization_error = match self
            .write_deleted_registry(&next, SessionDeleteWrite::Commit)
        {
            Ok(()) => None,
            Err(failure) if failure.committed => Some(failure.error),
            Err(failure) => {
                if let Some(quarantine_dir) = quarantined_storage.as_ref() {
                    if let Err(rollback_error) =
                        crate::platform::rename(quarantine_dir, &storage_dir)
                    {
                        warn!(
                            ?rollback_error,
                            session_id = %id,
                            source = %quarantine_dir.display(),
                            target = %storage_dir.display(),
                            "failed to restore quarantined session storage after registry delete failure"
                        );
                    }
                }
                return Err(failure.error);
            }
        };
        *registry = next;
        drop(registry);

        if finalization_error.is_some() {
            // Replacement is visible, but durability was not acknowledged. Keep
            // the quarantine and tombstone for recovery rather than restoring
            // a session that the next restart would silently delete again.
            return Ok(SessionDeleteCommit { finalization_error });
        }

        let storage_removed = quarantined_storage
            .as_deref()
            .is_none_or(|quarantine_dir| remove_quarantined_session_storage(id, quarantine_dir));
        let mut registry = self.inner.write().expect("session registry lock poisoned");
        if storage_removed && registry.deleted_session_ids.contains(&id) {
            let mut cleaned = registry.clone();
            cleaned
                .deleted_session_ids
                .retain(|deleted_id| *deleted_id != id);
            match self.write_deleted_registry(&cleaned, SessionDeleteWrite::Prune) {
                Ok(()) => {
                    *registry = cleaned;
                }
                Err(failure) => {
                    if failure.committed {
                        *registry = cleaned;
                    }
                    warn!(
                        error = %failure.error,
                        session_id = %id,
                        "failed to prune deleted session tombstone after storage removal"
                    );
                }
            }
        }
        Ok(SessionDeleteCommit {
            finalization_error: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn fail_next_delete_write(
        &self,
        purpose: SessionDeleteWrite,
        fault: SessionDeleteFault,
    ) {
        *self.delete_fault.lock().unwrap() = Some((purpose, fault));
    }

    fn write_deleted_registry(
        &self,
        next: &SessionRegistrySnapshot,
        _purpose: SessionDeleteWrite,
    ) -> std::result::Result<(), JsonWriteFailure> {
        #[cfg(test)]
        {
            let fault = {
                let mut fault = self.delete_fault.lock().unwrap();
                if fault
                    .as_ref()
                    .is_some_and(|(purpose, _)| *purpose == _purpose)
                {
                    fault.take().map(|(_, fault)| fault)
                } else {
                    None
                }
            };
            if let Some(fault) = fault {
                return match fault {
                    SessionDeleteFault::BeforeReplacement => Err(JsonWriteFailure {
                        error: anyhow!("synthetic delete failure before replacement"),
                        committed: false,
                    }),
                    SessionDeleteFault::AfterReplacement => {
                        write_json_finalizing(&self.registry_path, next, |_| {
                            bail!("synthetic delete finalization failure")
                        })
                    }
                };
            }
        }
        write_json_with_commit_status(&self.registry_path, next)
    }

    pub fn session_storage_path(&self, id: Uuid) -> Result<PathBuf> {
        let registry = self.inner.read().expect("session registry lock poisoned");
        if !registry.sessions.iter().any(|s| s.id == id) {
            return Err(anyhow!("session {id} was not found"));
        }
        let storage_dir = session_dir(&self.root_dir, id);
        ensure_existing_private_session_dir(&storage_dir)?;
        Ok(storage_dir)
    }

    pub fn load_context(&self, id: Uuid) -> Result<Arc<SessionContext>> {
        #[cfg(test)]
        self.wait_context_load_gate();
        let mut metadata = self
            .inner
            .read()
            .expect("session registry lock poisoned")
            .sessions
            .iter()
            .find(|session| session.id == id)
            .cloned()
            .ok_or_else(|| anyhow!("session {id} was not found"))?;
        let storage_dir = session_dir(&self.root_dir, id);
        let mut snapshot =
            load_session_snapshot(&storage_dir, self.max_entries, self.max_transaction_entries)?;
        let repaired_open_websockets = close_restored_open_websockets(&mut snapshot.websockets);
        let replayed_transaction_journal = snapshot.replayed_transaction_journal;
        // New rows go on from the number of the last one that is kept. Where a
        // clear of the findings was at a later one, that row is gone, and the new
        // rows up to its number must not pass for cleared.
        let last_row = snapshot
            .transactions
            .iter()
            .map(|record| record.sequence)
            .max()
            .unwrap_or(0);
        let cleared_row_is_gone = snapshot.findings_cleared_through > last_row;
        snapshot.findings_cleared_through = snapshot.findings_cleared_through.min(last_row);
        if replayed_transaction_journal && !snapshot.replayed_transaction_ids.is_empty() {
            snapshot.scanner_findings = recover_missing_scanner_findings(
                id,
                std::mem::take(&mut snapshot.scanner_findings),
                &snapshot.transactions,
                &snapshot.replayed_transaction_ids,
                snapshot.findings_cleared_through,
                &snapshot.scanner_config,
                self.max_entries,
                |id| read_transaction_at(&storage_dir, *snapshot.transaction_locators.get(&id)?),
            );
        }
        let replayed_websocket_journal = snapshot.replayed_websocket_journal;
        let compactable_websocket_journal = snapshot.compactable_websocket_journal;
        let unresolved_websocket_journal = snapshot.unresolved_websocket_journal;
        let tcp_capture = crate::tcp_capture::TcpCapture::load(storage_dir.join("tcp-history"));
        if let Some(event) = left_out_connections(&tcp_capture.set_aside) {
            snapshot.event_log.insert(0, event);
            // Under their new names no later load finds the records, so this is
            // on disk before anything else can fail. It must not keep a session
            // closed that opens on a full disk.
            let transactions = std::mem::take(&mut snapshot.transactions);
            if let Err(error) = write_state_without_traffic(&storage_dir, &snapshot) {
                warn!(?error, session_id = %id, "could not save which TCP records were set aside");
            }
            snapshot.transactions = transactions;
        }
        let damaged_history = snapshot.damaged_history.take();
        if let Some(damage) = &damaged_history {
            // Before the rewrite below, which drops what could not be read. The
            // next load then finds a whole file, so this is said once.
            let copy = keep_damaged_transactions_file_aside(&transactions_path(&storage_dir));
            let event = damage.event(copy);
            // A load that ended before the repaired file was in place said it
            // already, with the name of a copy that this one replaced.
            if (snapshot.event_log.first()).is_some_and(|last| last.title == event.title) {
                snapshot.event_log.remove(0);
            }
            snapshot.event_log.insert(0, event);
        }
        if repaired_open_websockets
            || replayed_transaction_journal
            || replayed_websocket_journal
            || damaged_history.is_some()
        {
            // Same split as a normal persist: transactions to their own file,
            // snapshot.json without them. Writing `snapshot` whole here would put
            // the ~1.2 GB of records back where they were just moved out of.
            let transactions = std::mem::take(&mut snapshot.transactions);
            let repeated_ids = repeated_transaction_ids(&transactions);
            let entries: Vec<_> = transactions
                .into_iter()
                .map(|record| {
                    let locator = snapshot.transaction_locators.get(&record.id).copied();
                    (record, locator)
                })
                .collect();
            if damaged_history.is_some() {
                // First, or an end after the rewrite would leave a whole file
                // and nothing that says what is missing from it.
                write_state_without_traffic(&storage_dir, &snapshot)?;
            }
            let path = transactions_path(&storage_dir);
            // Journal deletion can leave metadata-only survivors. Copy their
            // existing body lines and adopt the new offsets before truncating
            // the journal, rather than serializing empty bodies over the file.
            let same_lines =
                !snapshot.transaction_lines_differ && damaged_history.is_none() && !repeated_ids;
            // The replay read the bodies of annotated rows back.
            let annotated = HashMap::new();
            snapshot.transaction_locators = write_transactions_file_streaming(
                &path,
                &entries,
                same_lines.then_some(&annotated),
            )
            .map_err(|error| {
                if !io_cause(&error).is_some_and(is_disk_full) {
                    return error;
                }
                let journal = transaction_journal_path(&storage_dir);
                let checkpoint = transaction_journal_checkpoint_path(&journal);
                let bytes: u64 = [&path, &journal, &checkpoint]
                    .iter()
                    .filter_map(|path| fs::metadata(path).ok())
                    .map(|metadata| metadata.len())
                    .sum();
                // Without the path and the cause: a window shows this.
                warn!(?error, session_id = %id, "no room to open a session");
                anyhow!(
                    "opening the session needs about {} MB of free disk space",
                    bytes / 1_000_000 + 1
                )
            })?;
            write_json(&snapshot_path(&storage_dir), &snapshot)?;
            // Keep state.json at least as fresh as snapshot.json so recovered
            // scanner findings and closed websockets are not overwritten by a
            // stale state.json on the next load (even with equal mtimes).
            write_state_without_traffic(&storage_dir, &snapshot)?;
            snapshot.transaction_lines_differ = false;
            snapshot.transactions = entries.into_iter().map(|(record, _)| record).collect();
            if !repeated_ids {
                // What the journal held is in the file now. With its bodies still
                // here, the next save would take each of these rows for a new one.
                snapshot.replayed_transaction_ids.clear();
                for record in &mut snapshot.transactions {
                    crate::store::strip_transaction_bodies(record);
                }
            }
        } else if cleared_row_is_gone {
            let transactions = std::mem::take(&mut snapshot.transactions);
            write_state_without_traffic(&storage_dir, &snapshot)?;
            snapshot.transactions = transactions;
        }
        let mut retention_compaction_pending = false;
        if replayed_transaction_journal {
            if let Err(error) = compact_replayed_transaction_journal(&storage_dir) {
                retention_compaction_pending = snapshot.replayed_transaction_deletion;
                warn!(
                    %error,
                    session_id = %id,
                    "failed to compact replayed transaction journal after loading session"
                );
            }
        }
        if compactable_websocket_journal && !unresolved_websocket_journal {
            if let Err(error) = compact_replayed_websocket_journal(&storage_dir) {
                warn!(
                    %error,
                    session_id = %id,
                    "failed to compact replayed websocket journal after loading session"
                );
            }
        } else if unresolved_websocket_journal {
            warn!(
                session_id = %id,
                "preserving websocket journal because it contains frame or close deltas without a parent session"
            );
        }
        if update_metadata_counts_from_snapshot(
            &mut metadata,
            &snapshot,
            self.max_entries,
            self.max_transaction_entries,
        ) {
            if let Err(error) = self.update_metadata(metadata.clone()) {
                warn!(
                    ?error,
                    session_id = %id,
                    "failed to refresh session registry metadata from loaded snapshot"
                );
            }
        }
        let session = Arc::new(SessionContext::from_snapshot(
            metadata,
            storage_dir,
            self.max_entries,
            self.max_transaction_entries,
            self.max_frames_per_session,
            snapshot,
            tcp_capture,
        ));
        if retention_compaction_pending {
            session
                .store
                .mark_retention_compaction_pending(session.store.latest_event_sequence());
        }
        Ok(session)
    }

    pub fn load_context_read_only(&self, id: Uuid) -> Result<Arc<SessionContext>> {
        #[cfg(test)]
        self.wait_context_load_gate();
        let mut metadata = self
            .inner
            .read()
            .expect("session registry lock poisoned")
            .sessions
            .iter()
            .find(|session| session.id == id)
            .cloned()
            .ok_or_else(|| anyhow!("session {id} was not found"))?;
        let storage_dir = session_dir(&self.root_dir, id);
        let mut snapshot = load_session_snapshot_read_only(
            &storage_dir,
            self.max_entries,
            self.max_transaction_entries,
        )?;
        close_restored_open_websockets(&mut snapshot.websockets);
        update_metadata_counts_from_snapshot(
            &mut metadata,
            &snapshot,
            self.max_entries,
            self.max_transaction_entries,
        );
        Ok(Arc::new(SessionContext::from_snapshot_read_only(
            metadata,
            storage_dir,
            self.max_entries,
            self.max_transaction_entries,
            self.max_frames_per_session,
            snapshot,
        )))
    }

    fn touch_active_session(
        &self,
        id: Uuid,
        reopen_session_id: Option<Uuid>,
    ) -> Result<SessionMetadata> {
        let commit = self.activate_session_instead_of(id, reopen_session_id)?;
        match commit.finalization_error {
            Some(error) => Err(error),
            None => Ok(commit.metadata),
        }
    }

    /// What the window says of a start that went on with another session than
    /// the active one. A session that the person activates, or a deletion, ends it.
    pub(crate) fn refused_at_start(&self) -> Option<String> {
        let (id, reason) = self.refused_at_start.as_ref()?;
        let registry = self.inner.read().expect("session registry lock poisoned");
        let name = |id: Uuid| {
            let session = registry.sessions.iter().find(|session| session.id == id)?;
            Some(session.name.as_str())
        };
        (registry.reopen_session_id == Some(*id)).then_some(())?;
        Some(format!(
            "“{}” did not open: {reason}. Requests are recorded in “{}”.",
            name(*id)?,
            name(registry.active_session_id)?
        ))
    }

    pub(crate) fn activate_session_with_commit_status(
        &self,
        id: Uuid,
    ) -> Result<SessionActivationCommit> {
        self.activate_session_instead_of(id, None)
    }

    /// Activates `id` in the place of a session that did not open.
    fn activate_session_instead_of(
        &self,
        id: Uuid,
        reopen_session_id: Option<Uuid>,
    ) -> Result<SessionActivationCommit> {
        #[cfg(test)]
        {
            let gate = self.activation_gate.lock().unwrap().take();
            if let Some(gate) = gate {
                let _ = gate.entered.send(());
                let _ = gate.resume.recv();
            }
            // Simulate a genuine worker JoinError without poisoning the registry.
            if self.activation_panic.swap(false, Ordering::SeqCst) {
                panic!("synthetic activation writer panic");
            }
        }
        let mut registry = self.inner.write().expect("session registry lock poisoned");
        let mut next = registry.clone();
        let Some(index) = next.sessions.iter().position(|session| session.id == id) else {
            return Err(anyhow!("session {id} was not found"));
        };

        next.sessions[index].last_opened_at = Utc::now();
        next.active_session_id = id;
        next.reopen_session_id = reopen_session_id;
        let metadata = next.sessions[index].clone();
        let finalization_error = match self.write_activated_registry(&next) {
            Ok(()) => None,
            Err(failure) if failure.committed => Some(failure.error),
            Err(failure) => return Err(failure.error),
        };
        *registry = next;
        Ok(SessionActivationCommit {
            metadata,
            finalization_error,
        })
    }

    #[cfg(test)]
    pub(crate) fn fail_next_activation(&self, fault: SessionActivationFault) {
        *self.activation_fault.lock().unwrap() = Some(fault);
    }

    #[cfg(test)]
    pub(crate) fn pause_next_activation(&self) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (entered, ready) = oneshot::channel();
        let (resume, release) = mpsc::channel();
        *self.activation_gate.lock().unwrap() = Some(SessionActivationGate {
            entered,
            resume: release,
        });
        (ready, resume)
    }

    #[cfg(test)]
    pub(crate) fn panic_next_activation(&self) {
        self.activation_panic.store(true, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn pause_next_context_load(&self) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (entered, ready) = oneshot::channel();
        let (resume, release) = mpsc::channel();
        *self.context_load_gate.lock().unwrap() = Some(SessionActivationGate {
            entered,
            resume: release,
        });
        (ready, resume)
    }

    #[cfg(test)]
    fn wait_context_load_gate(&self) {
        let gate = self.context_load_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            let _ = gate.entered.send(());
            let _ = gate.resume.recv();
        }
    }

    fn write_activated_registry(
        &self,
        next: &SessionRegistrySnapshot,
    ) -> std::result::Result<(), JsonWriteFailure> {
        #[cfg(test)]
        {
            let fault = self.activation_fault.lock().unwrap().take();
            if let Some(fault) = fault {
                return match fault {
                    SessionActivationFault::BeforeReplacement => Err(JsonWriteFailure {
                        error: anyhow!("synthetic activation failure before replacement"),
                        committed: false,
                    }),
                    SessionActivationFault::AfterReplacement => {
                        write_json_finalizing(&self.registry_path, next, |_| {
                            bail!("synthetic activation finalization failure")
                        })
                    }
                };
            }
        }
        write_json_with_commit_status(&self.registry_path, next)
    }
}

fn update_metadata_counts_from_snapshot(
    metadata: &mut SessionMetadata,
    snapshot: &StoredSessionSnapshot,
    max_entries: usize,
    _max_transaction_entries: usize,
) -> bool {
    let next_request_count = snapshot.transactions.len();
    let next_websocket_count = snapshot.websockets.len();
    let next_event_count = snapshot.event_log.len().min(max_entries);
    let next_fuzzer_count = snapshot.fuzzer_attacks.len().min(max_entries);
    let next_rule_count = snapshot
        .match_replace_rules
        .len()
        .min(crate::match_replace::MAX_MATCH_REPLACE_RULES);

    let next_overview = SessionOverview::new(
        TrafficOverview::from_records(&snapshot.transactions, &snapshot.runtime),
        snapshot,
    );

    let changed = metadata.request_count != next_request_count
        || metadata.websocket_count != next_websocket_count
        || metadata.event_count != next_event_count
        || metadata.fuzzer_count != next_fuzzer_count
        || metadata.rule_count != next_rule_count
        || metadata.overview != next_overview
        // A load empties the journals.
        || metadata.counted_journals.is_some();

    metadata.request_count = next_request_count;
    metadata.websocket_count = next_websocket_count;
    metadata.event_count = next_event_count;
    metadata.fuzzer_count = next_fuzzer_count;
    metadata.rule_count = next_rule_count;
    metadata.overview = next_overview;
    metadata.counted_journals = None;

    changed
}

fn normalize_registry_snapshot(root_dir: &Path, registry: &mut SessionRegistrySnapshot) -> bool {
    let mut changed = false;

    let previous_deleted_len = registry.deleted_session_ids.len();
    let mut deleted_seen = HashSet::new();
    registry.deleted_session_ids.retain(|id| {
        deleted_seen.insert(*id) && deleted_session_storage_still_exists(root_dir, *id)
    });
    changed |= registry.deleted_session_ids.len() != previous_deleted_len;

    let deleted_ids = registry
        .deleted_session_ids
        .iter()
        .copied()
        .collect::<HashSet<_>>();
    let previous_sessions_len = registry.sessions.len();
    let mut session_seen = HashSet::new();
    registry.sessions.retain(|session| {
        if deleted_ids.contains(&session.id) {
            return false;
        }
        if !session_seen.insert(session.id) {
            return false;
        }
        registered_session_storage_is_valid(root_dir, session.id)
    });
    changed |= registry.sessions.len() != previous_sessions_len;

    changed
}

fn registered_session_storage_is_valid(root_dir: &Path, id: Uuid) -> bool {
    let storage_dir = session_dir(root_dir, id);
    match session_storage_metadata(&storage_dir) {
        Ok(Some(_)) => true,
        Ok(None) => {
            warn!(
                session_id = %id,
                path = %storage_dir.display(),
                "dropping registered session with missing storage directory"
            );
            false
        }
        Err(error) => {
            warn!(
                %error,
                session_id = %id,
                path = %storage_dir.display(),
                "dropping registered session with invalid storage directory"
            );
            false
        }
    }
}

fn remove_quarantined_session_storage(id: Uuid, quarantine_dir: &Path) -> bool {
    match fs::remove_dir_all(quarantine_dir) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(error) => {
            warn!(
                %error,
                session_id = %id,
                path = %quarantine_dir.display(),
                "session registry delete committed but quarantined storage cleanup failed"
            );
            false
        }
    }
}

fn deleted_session_storage_still_exists(root_dir: &Path, id: Uuid) -> bool {
    let mut still_exists = remove_deleted_session_storage_path(&session_dir(root_dir, id), id);
    still_exists |= remove_quarantined_deleted_session_storage(root_dir, id);
    still_exists
}

fn remove_quarantined_deleted_session_storage(root_dir: &Path, id: Uuid) -> bool {
    let entries = match fs::read_dir(root_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return false,
        Err(error) => {
            warn!(
                %error,
                session_id = %id,
                path = %root_dir.display(),
                "failed to inspect session root for quarantined tombstoned storage"
            );
            return true;
        }
    };
    let mut still_exists = false;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                warn!(
                    %error,
                    session_id = %id,
                    path = %root_dir.display(),
                    "failed to inspect quarantined tombstoned session storage entry"
                );
                still_exists = true;
                continue;
            }
        };
        let file_name = entry.file_name();
        if quarantined_deleted_session_id_from_name(&file_name.to_string_lossy()) != Some(id) {
            continue;
        }
        still_exists |= remove_deleted_session_storage_path(&entry.path(), id);
    }
    still_exists
}

fn inspect_quarantined_session_storage(root_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut quarantines = Vec::new();
    for entry in fs::read_dir(root_dir).with_context(|| {
        format!(
            "session recovery required: failed to inspect {}; startup stopped to preserve session data",
            root_dir.display()
        )
    })? {
        let entry = entry.with_context(|| {
            format!(
                "session recovery required: failed to inspect an entry in {}; startup stopped to preserve session data",
                root_dir.display()
            )
        })?;
        // Names alone are evidence. Following a symlink or requiring a directory
        // here would allow unusual storage paths to evade the preservation gate.
        if entry.file_name().to_string_lossy().starts_with(".deleted-") {
            quarantines.push(entry.path());
        }
    }
    quarantines.sort();
    Ok(quarantines)
}

fn quarantine_recovery_required(root_dir: &Path, path: &Path, reason: &str) -> anyhow::Error {
    let owner = path
        .file_name()
        .and_then(|name| quarantined_session_owner_from_name(&name.to_string_lossy()));
    let session = owner.map_or_else(String::new, |id| {
        format!(
            "session {id}, canonical storage {}; ",
            session_dir(root_dir, id).display()
        )
    });
    anyhow!(
        "session recovery required: {session}{reason}; quarantined path {}; automatic startup stopped. Preserve the entire sessions directory {} for recovery; no automatic restore was performed",
        path.display(),
        root_dir.display()
    )
}

/// Undoes each deletion that was never committed: the registry still lists the
/// session, so Sniper ended between the move of its folder and that write. A
/// session with a folder of its own again keeps it, and the one moved aside
/// comes back as a recovered session, so that neither is lost. What is not a
/// folder of a session stays where it is.
fn restore_uncommitted_deletions(
    root_dir: &Path,
    registry: &SessionRegistrySnapshot,
    quarantines: &[PathBuf],
) -> Result<()> {
    for path in quarantines {
        let name = path.file_name().unwrap().to_string_lossy();
        let owner = quarantined_session_owner_from_name(&name)
            .filter(|_| fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()));
        let Some(id) = owner else {
            warn!(path = %path.display(), "leaving an entry that no session deletion made");
            continue;
        };
        if registry.deleted_session_ids.contains(&id)
            || !registry.sessions.iter().any(|session| session.id == id)
        {
            continue;
        }
        let own = session_dir(root_dir, id);
        let target = match fs::symlink_metadata(&own) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => own,
            _ => session_dir(root_dir, Uuid::new_v4()),
        };
        // Going on without it would drop the session from the registry, and
        // the next start would take its folder for the rest of a deletion.
        crate::platform::rename(path, &target).map_err(|error| {
            quarantine_recovery_required(
                root_dir,
                path,
                &format!("its deletion could not be undone: {error}"),
            )
        })?;
        warn!(
            session_id = %id,
            path = %target.display(),
            "undid a session deletion that was never committed"
        );
    }
    Ok(())
}

fn remove_orphan_quarantined_deleted_session_storage(root_dir: &Path) -> bool {
    let entries = match fs::read_dir(root_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return false,
        Err(error) => {
            warn!(
                %error,
                path = %root_dir.display(),
                "failed to inspect session root for orphaned quarantined storage"
            );
            return false;
        }
    };
    let mut removed_any = false;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                warn!(
                    %error,
                    path = %root_dir.display(),
                    "failed to inspect orphaned quarantined session storage entry"
                );
                continue;
            }
        };
        // A deletion moves folders. A file or a link of that name is not its.
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let file_name = entry.file_name();
        let Some(id) =
            quarantined_deleted_session_id_from_name(file_name.to_string_lossy().as_ref())
        else {
            continue;
        };
        removed_any |= !remove_deleted_session_storage_path(&entry.path(), id);
    }
    removed_any
}

fn quarantined_deleted_session_id_from_name(name: &str) -> Option<Uuid> {
    let value = name.strip_prefix(".deleted-")?;
    if value.len() != 73 {
        return None;
    }
    let id = Uuid::parse_str(value.get(..36)?).ok()?;
    let nonce = Uuid::parse_str(value.get(37..)?).ok()?;
    (value == format!("{id}-{nonce}")).then_some(id)
}

fn quarantined_session_owner_from_name(name: &str) -> Option<Uuid> {
    let value = name.strip_prefix(".deleted-")?;
    let id_text = value.get(..36)?;
    let suffix = value.get(36..)?;
    if !suffix.is_empty() && !suffix.starts_with('-') {
        return None;
    }
    Uuid::parse_str(id_text).ok()
}

fn remove_deleted_session_storage_path(path: &Path, id: Uuid) -> bool {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return false,
        Err(error) => {
            warn!(
                %error,
                session_id = %id,
                path = %path.display(),
                "failed to inspect tombstoned session storage"
            );
            return true;
        }
    };

    let removal = if metadata.file_type().is_symlink() || metadata.is_file() {
        fs::remove_file(path)
    } else {
        fs::remove_dir_all(path)
    };

    match removal {
        Ok(()) => false,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            warn!(
                %error,
                session_id = %id,
                path = %path.display(),
                "failed to remove tombstoned session storage"
            );
            true
        }
    }
}

/// What a save was writing when Sniper was killed: whole copies of the traffic
/// that no clear and no delete reaches. For the start alone, under the lock of
/// the data directory, when no save can be at work.
fn remove_interrupted_saves(root_dir: &Path) {
    remove_temporary_files(root_dir, |name| name == "registry");
    for entry in fs::read_dir(root_dir).into_iter().flatten().flatten() {
        if !is_canonical_uuid(&entry.file_name().to_string_lossy())
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        remove_temporary_files(&entry.path(), |name| {
            matches!(
                name,
                "snapshot"
                    | "state"
                    | "workspace"
                    | "fuzzer"
                    | "agent"
                    | "sign-ins"
                    | "transactions"
                    | "transactions.meta"
                    | "transactions.meta.next"
                    | ".transactions.journal.checkpoint"
                    | "tcp-history"
            )
        });
        let history = entry.path().join("tcp-history");
        if fs::symlink_metadata(&history).is_ok_and(|metadata| metadata.is_dir()) {
            remove_temporary_files(&history, is_canonical_uuid);
        }
    }
}

/// Files alone: a link of such a name is not Sniper's, nor is what it leads to.
fn remove_temporary_files(dir: &Path, is_ours: impl Fn(&str) -> bool) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let file_name = entry.file_name();
        if !file_name
            .to_str()
            .and_then(|name| name.rsplit_once(".tmp-"))
            .is_some_and(|(name, id)| is_ours(name) && is_canonical_uuid(id))
            || !entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            continue;
        }
        let path = entry.path();
        match fs::remove_file(&path) {
            Ok(()) => warn!(path = %path.display(), "removed what an interrupted save left"),
            Err(error) => {
                warn!(%error, path = %path.display(), "failed to remove what an interrupted save left")
            }
        }
    }
}

fn is_canonical_uuid(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| id.to_string() == value)
}

fn rebuild_registry_from_session_dirs(
    root_dir: &Path,
    max_entries: usize,
    max_transaction_entries: usize,
) -> Result<SessionRegistrySnapshot> {
    rebuild_registry_from_session_dirs_excluding(
        root_dir,
        max_entries,
        max_transaction_entries,
        &HashSet::new(),
    )
}

fn rebuild_registry_from_session_dirs_excluding(
    root_dir: &Path,
    max_entries: usize,
    max_transaction_entries: usize,
    deleted_ids: &HashSet<Uuid>,
) -> Result<SessionRegistrySnapshot> {
    let mut sessions = Vec::new();
    for entry in fs::read_dir(root_dir)
        .with_context(|| format!("failed to read sessions directory {}", root_dir.display()))?
    {
        let entry = entry.with_context(|| {
            format!(
                "failed to read session directory entry in {}",
                root_dir.display()
            )
        })?;
        let path = entry.path();
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        let Ok(id) = Uuid::parse_str(name) else {
            continue;
        };
        if deleted_ids.contains(&id) {
            continue;
        }
        match load_session_snapshot(&path, max_entries, max_transaction_entries) {
            Ok(snapshot) => {
                sessions.push(recovered_session_metadata(
                    id,
                    &path,
                    &snapshot,
                    max_entries,
                    max_transaction_entries,
                ));
            }
            Err(error) => {
                warn!(
                    %error,
                    session_id = %id,
                    path = %path.display(),
                    "skipping unrecoverable session while rebuilding registry"
                );
            }
        }
    }

    if sessions.is_empty() {
        let default = default_session_metadata("Default session");
        persist_session_snapshot(root_dir, &default, &StoredSessionSnapshot::default())?;
        sessions.push(default);
    }

    sessions.sort_by_key(|session| std::cmp::Reverse(session.last_opened_at));
    Ok(SessionRegistrySnapshot {
        active_session_id: sessions[0].id,
        reopen_session_id: None,
        sessions,
        deleted_session_ids: deleted_ids
            .iter()
            .copied()
            .filter(|id| fs::symlink_metadata(session_dir(root_dir, *id)).is_ok())
            .collect(),
    })
}

fn recover_unregistered_session_dirs(
    root_dir: &Path,
    max_entries: usize,
    max_transaction_entries: usize,
    registry: &mut SessionRegistrySnapshot,
) -> Result<bool> {
    let mut known = registry
        .sessions
        .iter()
        .map(|session| session.id)
        .collect::<HashSet<_>>();
    let deleted = registry
        .deleted_session_ids
        .iter()
        .copied()
        .collect::<HashSet<_>>();
    let mut recovered = false;
    for entry in fs::read_dir(root_dir)
        .with_context(|| format!("failed to read sessions directory {}", root_dir.display()))?
    {
        let entry = entry.with_context(|| {
            format!(
                "failed to read session directory entry in {}",
                root_dir.display()
            )
        })?;
        let path = entry.path();
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        let Ok(id) = Uuid::parse_str(name) else {
            continue;
        };
        if known.contains(&id) || deleted.contains(&id) {
            continue;
        }
        match load_session_snapshot(&path, max_entries, max_transaction_entries) {
            Ok(snapshot) => {
                registry.sessions.push(recovered_session_metadata(
                    id,
                    &path,
                    &snapshot,
                    max_entries,
                    max_transaction_entries,
                ));
                known.insert(id);
                recovered = true;
            }
            Err(error) => {
                warn!(
                    %error,
                    session_id = %id,
                    path = %path.display(),
                    "skipping unrecoverable unregistered session"
                );
            }
        }
    }
    if recovered {
        registry
            .sessions
            .sort_by_key(|session| std::cmp::Reverse(session.last_opened_at));
    }
    Ok(recovered)
}

fn recovered_session_metadata(
    id: Uuid,
    storage_dir: &Path,
    snapshot: &StoredSessionSnapshot,
    max_entries: usize,
    max_transaction_entries: usize,
) -> SessionMetadata {
    let fallback_time = Utc::now();
    let updated_at = fs::metadata(storage_dir)
        .and_then(|metadata| metadata.modified())
        .map(DateTime::<Utc>::from)
        .unwrap_or(fallback_time);
    let mut metadata = SessionMetadata {
        id,
        name: format!("Recovered session {}", &id.to_string()[..8]),
        created_at: updated_at,
        updated_at,
        last_opened_at: updated_at,
        request_count: 0,
        websocket_count: 0,
        event_count: 0,
        fuzzer_count: 0,
        rule_count: 0,
        overview: SessionOverview::default(),
        created_by: None,
        group: None,
        counted_journals: None,
    };
    update_metadata_counts_from_snapshot(
        &mut metadata,
        snapshot,
        max_entries,
        max_transaction_entries,
    );
    metadata
}

fn default_session_metadata(name: &str) -> SessionMetadata {
    let now = Utc::now();
    SessionMetadata {
        id: Uuid::new_v4(),
        name: name.to_string(),
        created_at: now,
        updated_at: now,
        last_opened_at: now,
        request_count: 0,
        websocket_count: 0,
        event_count: 0,
        fuzzer_count: 0,
        rule_count: 0,
        overview: SessionOverview::default(),
        created_by: None,
        group: None,
        counted_journals: None,
    }
}

/// A group's name as it is kept, held to a session name's rules. None takes
/// the session out of its group.
fn session_group_name(group: Option<&str>) -> Result<Option<String>> {
    // Default is the session list's name for no group: one with that name would
    // stand beside it and look the same.
    let named = |group: &&str| !group.is_empty() && !group.eq_ignore_ascii_case("default");
    let Some(group) = group.map(str::trim).filter(named) else {
        return Ok(None);
    };
    if group.len() > MAX_SESSION_NAME_BYTES {
        bail!("session group name cannot exceed {MAX_SESSION_NAME_BYTES} bytes");
    }
    if group.chars().any(char::is_control) {
        bail!("session group name cannot contain control characters");
    }
    Ok(Some(group.to_owned()))
}

/// Validate creation names without changing the caller's raw value or choosing a timestamp.
pub fn validate_session_creation_name(name: Option<&str>) -> Result<()> {
    if name.is_some_and(|value| value.trim().len() > MAX_SESSION_NAME_BYTES) {
        bail!("session name cannot exceed {MAX_SESSION_NAME_BYTES} bytes");
    }
    Ok(())
}

fn normalize_session_name(name: Option<&str>, now: DateTime<Utc>) -> Result<String> {
    validate_session_creation_name(name)?;
    let normalized = name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            let local = now.with_timezone(&chrono::Local);
            format!("Session {}", local.format("%Y-%m-%d %H:%M"))
        });
    Ok(normalized)
}

fn session_summary(metadata: &SessionMetadata, storage_dir: &Path, active: bool) -> SessionSummary {
    SessionSummary {
        id: metadata.id,
        name: metadata.name.clone(),
        created_at: metadata.created_at,
        updated_at: metadata.updated_at,
        last_opened_at: metadata.last_opened_at,
        request_count: metadata.request_count,
        websocket_count: metadata.websocket_count,
        event_count: metadata.event_count,
        fuzzer_count: metadata.fuzzer_count,
        rule_count: metadata.rule_count,
        storage_path: storage_dir.display().to_string(),
        active,
    }
}

fn session_dir(root_dir: &Path, id: Uuid) -> PathBuf {
    root_dir.join(id.to_string())
}

fn deleted_session_dir(root_dir: &Path, id: Uuid) -> PathBuf {
    root_dir.join(format!(".deleted-{id}-{}", Uuid::new_v4()))
}

fn snapshot_path(storage_dir: &Path) -> PathBuf {
    storage_dir.join(SNAPSHOT_FILE)
}

fn workspace_path(storage_dir: &Path) -> PathBuf {
    storage_dir.join(WORKSPACE_FILE)
}

fn fuzzer_path(storage_dir: &Path) -> PathBuf {
    storage_dir.join(FUZZER_FILE)
}

fn state_path(storage_dir: &Path) -> PathBuf {
    storage_dir.join(STATE_FILE)
}

#[cfg(test)]
pub(crate) fn write_transactions_file_for_test(
    storage_dir: &Path,
    records: &[TransactionRecord],
) -> Result<()> {
    write_transactions_file(&transactions_path(storage_dir), records).map(|_| ())
}

#[cfg(test)]
pub(crate) fn rewrite_transactions_file_for_test(
    storage_dir: &Path,
    entries: &[(impl Borrow<TransactionRecord>, Option<BodyLocator>)],
) -> Result<HashMap<Uuid, BodyLocator>> {
    write_transactions_file_streaming(&transactions_path(storage_dir), entries, None)
}

#[cfg(test)]
pub(crate) fn write_transactions_file_for_test_returning_locators(
    storage_dir: &Path,
    records: &[impl Borrow<TransactionRecord>],
) -> Result<HashMap<Uuid, BodyLocator>> {
    write_transactions_file(&transactions_path(storage_dir), records)
}

#[cfg(test)]
pub(crate) fn read_transactions_file_for_test(
    storage_dir: &Path,
) -> Option<Vec<(TransactionRecord, BodyLocator)>> {
    read_transactions_file(storage_dir)
}

fn transactions_path(storage_dir: &Path) -> PathBuf {
    storage_dir.join(TRANSACTIONS_FILE)
}

fn transactions_meta_path(storage_dir: &Path) -> PathBuf {
    storage_dir.join(TRANSACTIONS_META_FILE)
}

/// At most one of them fits the transactions file: a save makes that longer
/// before it renames the second to the first, and removes both otherwise.
fn transactions_meta_paths(storage_dir: &Path) -> [PathBuf; 2] {
    [
        transactions_meta_path(storage_dir),
        storage_dir.join(TRANSACTIONS_NEXT_META_FILE),
    ]
}

/// First line of the metadata file: what it was written against. A load compares
/// this with the real transactions.ndjson and falls back to reading that file when
/// they disagree, so a metadata file can never describe the wrong bodies.
#[derive(Serialize, Deserialize)]
struct TransactionsMetaHeader {
    source_len: u64,
    records: usize,
    /// When the transactions file was written, in nanoseconds. A build that
    /// leaves this out can have left a line with another number than its row.
    #[serde(default)]
    source_written: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct TransactionsMetaLine {
    #[serde(rename = "r")]
    record: TransactionRecord,
    #[serde(rename = "o")]
    offset: u64,
    #[serde(rename = "l")]
    len: u32,
}

fn write_transactions_meta(
    storage_dir: &Path,
    source_len: u64,
    entries: &[(TransactionRecord, BodyLocator)],
) -> Result<()> {
    write_transactions_meta_of(
        &transactions_path(storage_dir),
        source_len,
        transactions_meta_path(storage_dir),
        entries.iter().map(|(record, locator)| (record, *locator)),
    )
}

/// Writes to `path` the metadata of the transactions file at `source`.
fn write_transactions_meta_of<'a>(
    source: &Path,
    source_len: u64,
    path: PathBuf,
    entries: impl ExactSizeIterator<Item = (&'a TransactionRecord, BodyLocator)>,
) -> Result<()> {
    let tmp_path = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
    let mut tmp_guard = TempJsonFile::new(tmp_path.clone());
    {
        let mut file = create_private_file(&tmp_path)
            .with_context(|| format!("failed to write {}", tmp_path.display()))?;
        {
            let mut writer = save_writer(&mut file);
            serde_json::to_writer(
                &mut writer,
                &TransactionsMetaHeader {
                    source_len,
                    records: entries.len(),
                    source_written: last_written(source),
                },
            )?;
            writer.write_all(b"\n")?;
            for (record, locator) in entries {
                let mut lean = record.clone();
                crate::store::strip_transaction_bodies(&mut lean);
                serde_json::to_writer(
                    &mut writer,
                    &TransactionsMetaLine {
                        record: lean,
                        offset: locator.offset,
                        len: locator.len,
                    },
                )?;
                writer.write_all(b"\n")?;
            }
            writer.flush()?;
        }
        file.sync_all()?;
    }
    crate::platform::rename(&tmp_path, &path)?;
    tmp_guard.commit();
    tighten_private_file(&path)?;
    if let Some(parent) = path.parent() {
        sync_directory(parent, "transactions metadata directory")?;
    }
    Ok(())
}

fn last_written(path: &Path) -> Option<u64> {
    let written = fs::metadata(path).ok()?.modified().ok()?;
    let since = written.duration_since(std::time::UNIX_EPOCH).ok()?;
    since.as_nanos().try_into().ok()
}

fn read_transactions_meta_header(path: &Path) -> Option<TransactionsMetaHeader> {
    let file = fs::File::open(path).ok()?;
    let mut line = String::new();
    BufReader::new(file).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// Whether there is metadata for a transactions file of this length.
fn has_transactions_meta_for(storage_dir: &Path, source_len: u64) -> bool {
    transactions_meta_paths(storage_dir)
        .iter()
        .filter_map(|path| read_transactions_meta_header(path))
        .any(|header| header.source_len == source_len)
}

/// The length of the transactions file if nobody wrote it since its metadata was
/// written. The length alone does not show that a line was damaged or replaced.
fn unchanged_transactions_file_len(storage_dir: &Path) -> Option<u64> {
    let path = transactions_path(storage_dir);
    let len = fs::metadata(&path).ok()?.len();
    let written = last_written(&path)?;
    transactions_meta_paths(storage_dir)
        .iter()
        .filter_map(|path| read_transactions_meta_header(path))
        .any(|header| header.source_len == len && header.source_written == Some(written))
        .then_some(len)
}

/// Reads the metadata file, or `None` when it is absent or does not describe the
/// transactions file that is actually there.
fn read_transactions_meta(storage_dir: &Path) -> Option<Vec<(TransactionRecord, BodyLocator)>> {
    let source_len = fs::metadata(transactions_path(storage_dir)).ok()?.len();
    transactions_meta_paths(storage_dir)
        .iter()
        .find_map(|path| read_transactions_meta_rows(path, Some(source_len)))
}

/// Without a `source_len` the rows are returned whatever became of the
/// transactions file, and their offsets mean nothing.
fn read_transactions_meta_rows(
    path: &Path,
    source_len: Option<u64>,
) -> Option<Vec<(TransactionRecord, BodyLocator)>> {
    let bytes = fs::read(path).ok()?;
    let (header, lines) = match bytes.iter().position(|byte| *byte == b'\n') {
        Some(end) => (&bytes[..end], &bytes[end + 1..]),
        None => (&bytes[..], &bytes[bytes.len()..]),
    };
    let header: TransactionsMetaHeader = serde_json::from_slice(header).ok()?;
    if source_len.is_some_and(|actual| header.source_len != actual) {
        warn!(
            expected = header.source_len,
            actual = source_len,
            "transaction metadata does not match the transactions file"
        );
        return None;
    }
    // Parsing these lines was half of opening a large session, and each line
    // stands alone: they are parsed on every core, in order, as the full file
    // is. One unreadable line still rejects the whole file.
    let threads = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1);
    let chunks = if threads < 2 || lines.len() < PARALLEL_TRANSACTION_PARSE_MIN_BYTES {
        vec![lines]
    } else {
        split_on_line_boundaries(lines, threads)
    };
    let parsed: Vec<Option<Vec<(TransactionRecord, BodyLocator)>>> = std::thread::scope(|scope| {
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|chunk| scope.spawn(move || parse_transaction_meta_lines(chunk)))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().ok().flatten())
            .collect()
    });
    let mut records = Vec::with_capacity(header.records);
    for chunk in parsed {
        records.extend(chunk?);
    }
    if records.len() != header.records {
        return None;
    }
    Some(records)
}

fn parse_transaction_meta_lines(bytes: &[u8]) -> Option<Vec<(TransactionRecord, BodyLocator)>> {
    let mut records = Vec::new();
    for line in bytes.split(|byte| *byte == b'\n') {
        if trim_ascii_whitespace(line).is_empty() {
            continue;
        }
        let parsed: TransactionsMetaLine = serde_json::from_slice(line).ok()?;
        records.push((
            parsed.record,
            BodyLocator {
                offset: parsed.offset,
                len: parsed.len,
            },
        ));
    }
    Some(records)
}

/// Splits `bytes` into `parts` slices that each end on a line boundary, so every
/// line lands wholly inside exactly one slice.
fn split_on_line_boundaries(bytes: &[u8], parts: usize) -> Vec<&[u8]> {
    let mut bounds = Vec::with_capacity(parts + 1);
    bounds.push(0);
    for part in 1..parts {
        let mut at = bytes.len() * part / parts;
        while at < bytes.len() && bytes[at] != b'\n' {
            at += 1;
        }
        if at < bytes.len() {
            at += 1;
        }
        bounds.push(at.min(bytes.len()));
    }
    bounds.push(bytes.len());
    bounds.dedup();
    bounds.windows(2).map(|w| &bytes[w[0]..w[1]]).collect()
}

/// A record's line in transactions.ndjson, so its bodies can be read back on
/// demand instead of being held in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodyLocator {
    pub offset: u64,
    pub len: u32,
}

/// Parses one chunk, recording where each line sits in the whole file.
/// `chunk_start` is the chunk's own offset, so locators are file-absolute.
fn parse_transaction_lines(bytes: &[u8], chunk_start: u64) -> TransactionLines {
    let mut parsed = TransactionLines::default();
    let mut line_start = 0usize;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'\n' {
            continue;
        }
        let line = &bytes[line_start..index];
        push_transaction_line(&mut parsed, line, chunk_start + line_start as u64);
        line_start = index + 1;
    }
    if line_start < bytes.len() {
        let line = &bytes[line_start..];
        push_transaction_line(&mut parsed, line, chunk_start + line_start as u64);
    }
    parsed
}

/// The records of a transactions file, and how many of its lines are none.
#[derive(Default)]
struct TransactionLines {
    records: Vec<(TransactionRecord, BodyLocator)>,
    skipped: usize,
    /// A blank line stands before the rows that a save appended.
    appended: bool,
}

impl TransactionLines {
    /// Appended rows are not in their place, and one that was finished after an
    /// earlier save is there twice, with one number: its last line counts. Rows
    /// with one ID and different numbers are different rows.
    fn in_order(mut self) -> Self {
        if self.appended {
            let last: HashMap<_, _> = (self.records.iter().enumerate())
                .map(|(index, (record, _))| ((record.id, record.sequence), index))
                .collect();
            let mut index = 0;
            self.records.retain(|(record, _)| {
                index += 1;
                last[&(record.id, record.sequence)] + 1 == index
            });
            self.records
                .sort_by_key(|(record, _)| std::cmp::Reverse(record.sequence));
        }
        self
    }
}

fn push_transaction_line(parsed: &mut TransactionLines, line: &[u8], offset: u64) {
    if trim_ascii_whitespace(line).is_empty() {
        parsed.appended = true;
        return;
    }
    match serde_json::from_slice::<TransactionRecord>(line) {
        Ok(record) => parsed.records.push((
            record,
            BodyLocator {
                offset,
                len: line.len() as u32,
            },
        )),
        Err(error) => {
            parsed.skipped += 1;
            warn!(?error, "skipping unreadable transaction record");
        }
    }
}

/// Reads one record straight out of transactions.ndjson. Used to put bodies back
/// on a record whose bodies were dropped after loading.
pub fn read_transaction_at(storage_dir: &Path, locator: BodyLocator) -> Option<TransactionRecord> {
    let path = transactions_path(storage_dir);
    let mut file = fs::File::open(&path).ok()?;
    let mut line = Vec::new();
    read_transaction_from_file(&mut file, &path, locator, &mut line)
}

pub(crate) fn read_transaction_from_file(
    file: &mut fs::File,
    path: &Path,
    locator: BodyLocator,
    line: &mut Vec<u8>,
) -> Option<TransactionRecord> {
    file.seek(std::io::SeekFrom::Start(locator.offset)).ok()?;
    line.resize(locator.len as usize, 0);
    file.read_exact(line).ok()?;
    match serde_json::from_slice(line) {
        Ok(record) => Some(record),
        Err(error) => {
            warn!(?error, path = %path.display(), "transaction line did not parse");
            None
        }
    }
}

/// Reads the transactions file. Returns `None` when it is absent, which is the
/// normal case for a session written before transactions moved out of
/// snapshot.json — the caller then keeps the copy embedded there.
fn read_transaction_lines(storage_dir: &Path) -> Result<Option<TransactionLines>> {
    let path = transactions_path(storage_dir);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        // Not proof of damage: going on would write over a file that may be whole.
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()))
        }
    };
    let threads = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1);
    if threads < 2 || bytes.len() < PARALLEL_TRANSACTION_PARSE_MIN_BYTES {
        return Ok(Some(parse_transaction_lines(&bytes, 0).in_order()));
    }
    let chunks = split_on_line_boundaries(&bytes, threads);
    let mut chunk_start = 0u64;
    let chunks: Vec<(&[u8], u64)> = chunks
        .into_iter()
        .map(|chunk| {
            let start = chunk_start;
            chunk_start += chunk.len() as u64;
            (chunk, start)
        })
        .collect();
    let parsed: Vec<TransactionLines> = std::thread::scope(|scope| {
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|(chunk, start)| scope.spawn(move || parse_transaction_lines(chunk, start)))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap_or_default())
            .collect()
    });
    let lines = TransactionLines {
        skipped: parsed.iter().map(|chunk| chunk.skipped).sum(),
        appended: parsed.iter().any(|chunk| chunk.appended),
        records: parsed.into_iter().flat_map(|chunk| chunk.records).collect(),
    };
    Ok(Some(lines.in_order()))
}

#[cfg(test)]
fn read_transactions_file(storage_dir: &Path) -> Option<Vec<(TransactionRecord, BodyLocator)>> {
    read_transaction_lines(storage_dir)
        .unwrap()
        .map(|lines| lines.records)
}

const LOST_BODIES_NOTE: &str = "The bodies could not be read from disk.";

fn bodies_are_lost(record: &TransactionRecord) -> bool {
    record.notes.iter().any(|note| note == LOST_BODIES_NOTE)
}

fn response_is_open(record: &TransactionRecord) -> bool {
    (record.notes.iter()).any(|note| note == STREAMING_NOTE || note == UNSAVED_RESPONSE_NOTE)
}

fn take_annotations(row: &mut TransactionRecord, from: &TransactionRecord) {
    row.notes.clone_from(&from.notes);
    row.color_tag.clone_from(&from.color_tag);
    row.user_note.clone_from(&from.user_note);
    row.annotation_revision = from.annotation_revision;
    (row.annotation_client_versions).clone_from(&from.annotation_client_versions);
}

/// `line` with the annotations of its row in the metadata, if it differs from
/// that in nothing else: its bodies are the row's then.
fn line_under_annotations(
    line: &TransactionRecord,
    row: &TransactionRecord,
) -> Option<TransactionRecord> {
    let mut annotated = line.clone();
    take_annotations(&mut annotated, row);
    crate::store::strip_transaction_bodies(&mut annotated);
    let [line, row] = [&annotated, row].map(|row| serde_json::to_vec(row).ok());
    (line.is_some() && line == row).then_some(annotated)
}

/// The rows the metadata file has and `read` does not: the transactions file
/// lost them. Their bodies are gone with it, the rest is not. For one that was
/// finished or changed after a save, `read` can still have the line of that save.
/// Where only its annotations changed, that line has its bodies, and `read` gets
/// the annotations.
fn rows_only_in_metadata(
    storage_dir: &Path,
    read: &mut TransactionLines,
) -> Option<(Vec<TransactionRecord>, usize)> {
    let len = fs::metadata(transactions_path(storage_dir)).map_or(0, |file| file.len());
    // The one of the longer file has the rows that were added last.
    let known = transactions_meta_paths(storage_dir)
        .iter()
        .filter_map(|path| read_transactions_meta_rows(path, None))
        .max_by_key(Vec::len)?;
    let of = known.len();
    // Only where a line was cut: metadata that a crash left beside a whole new
    // file can have offsets past its end too.
    let was_cut = read.skipped > 0;
    let cut_off = |at: &BodyLocator| was_cut && at.offset + u64::from(at.len) > len;
    let lines: HashMap<_, _> = (read.records.iter().enumerate())
        .map(|(index, (record, _))| (record.id, index))
        .collect();
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for (mut record, at) in known {
        if let Some(index) = lines.get(&record.id) {
            let line = &mut read.records[*index].0;
            let was_open = response_is_open(line) && !response_is_open(&record);
            let is_newer = record.annotation_revision > line.annotation_revision;
            // One ID with two numbers is two rows.
            let is_older_line = line.sequence == record.sequence && (cut_off(&at) || is_newer);
            if !was_open && !is_older_line {
                continue;
            }
            if let Some(annotated) = line_under_annotations(line, &record).filter(|_| !was_open) {
                if record.annotation_revision >= line.annotation_revision {
                    *line = annotated;
                }
                continue;
            }
        }
        if seen.insert(record.id) {
            record.notes.push(LOST_BODIES_NOTE.to_string());
            rows.push(record);
        }
    }
    Some((rows, of))
}

/// Writes the transactions file atomically, one compact record per line.
/// Writes the transactions file from records that may still have their bodies on
/// disk, copying those lines straight across instead of loading them.
///
/// Compaction used to materialize every record: with bodies on disk that meant
/// reopening the file once per record — 115,000 opens on a real session — and
/// holding the whole 1.2 GB in memory to write it straight back out. Records that
/// have not changed since the last rewrite are copied byte for byte.
struct PreparedTransactionsFile {
    /// None where the file stays as it is.
    temp: Option<TempJsonFile>,
    locators: HashMap<Uuid, BodyLocator>,
    /// None where it is on disk already, under its second name if the file is new.
    metadata: Option<Vec<(TransactionRecord, BodyLocator)>>,
    bytes: u64,
}

impl PreparedTransactionsFile {
    /// This is the only operation allowed inside the store publication barrier.
    /// Once rename succeeds, the caller must publish its locators before doing
    /// anything else that can fail or wait.
    fn rename_into_place(&mut self, path: &Path) -> io::Result<()> {
        if let Some(temp) = &mut self.temp {
            crate::platform::rename(&temp.path, path)?;
            temp.commit();
        }
        Ok(())
    }

    fn finalize(&self, path: &Path) -> Result<()> {
        if self.temp.is_none() {
            return Ok(());
        }
        // The private temporary file already had its permissions and contents
        // synced. Directory durability is deliberately outside the store lock.
        if let Some(storage_dir) = path.parent() {
            sync_directory(storage_dir, "transactions directory")?;
            let [current, next] = transactions_meta_paths(storage_dir);
            let written = match &self.metadata {
                Some(metadata) => {
                    // It can have rows that this file has not any more.
                    let _ = fs::remove_file(next);
                    write_transactions_meta(storage_dir, self.bytes, metadata)
                }
                None => crate::platform::rename(next, current)
                    .map_err(Into::into)
                    .and_then(|()| sync_directory(storage_dir, "transactions metadata directory")),
            };
            if let Err(error) = written {
                warn!(
                    ?error,
                    "failed to write transaction metadata; it will be rebuilt"
                );
            }
        }
        Ok(())
    }
}

/// Remove the old offset cache durably before replacing its body source. Length
/// alone cannot distinguish two different snapshots of equal serialized size.
fn invalidate_transactions_meta(storage_dir: &Path) -> Result<()> {
    for path in transactions_meta_paths(storage_dir) {
        match fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(error).context("failed to invalidate previous transaction metadata")
            }
            // A previous unlink may have succeeded while its directory sync
            // failed. A retry must establish durable absence before replacing.
            _ => {}
        }
    }
    sync_directory(storage_dir, "transaction metadata invalidation directory")
}

/// With `annotated`, the file lacks no more than the rows in it and those without a
/// locator. It stays as it is if there are none, as for most quits and new
/// sessions, and gets them at its end otherwise. A row that was finished or
/// annotated since the last save leaves its earlier line behind, and with
/// `rows_are_gone` the lines without a row are blanked: with too many of those the
/// file is written anew.
fn prepare_transactions_save(
    path: &Path,
    entries: &[(impl Borrow<TransactionRecord>, Option<BodyLocator>)],
    annotated: Option<&HashMap<Uuid, u64>>,
    rows_are_gone: bool,
) -> Result<PreparedTransactionsFile> {
    let len = path.parent().and_then(unchanged_transactions_file_len);
    if let Some((len, annotated)) = len.zip(annotated) {
        let located = || {
            entries
                .iter()
                .map(|(row, at)| (row.borrow(), at))
                .filter(|(row, _)| !annotated.contains_key(&row.id))
                .filter_map(|(row, at)| Some((row.id, (*at)?)))
        };
        let in_use: u64 = located().map(|(_, at)| u64::from(at.len) + 1).sum();
        if in_use * 4 >= len * 3 {
            let locators: HashMap<_, _> = located().collect();
            if locators.len() == entries.len() && !rows_are_gone {
                return Ok(PreparedTransactionsFile {
                    temp: None,
                    locators,
                    metadata: None,
                    bytes: len,
                });
            }
            match append_transactions(path, entries, len, locators, rows_are_gone) {
                Ok(prepared) => return Ok(prepared),
                Err(error) => warn!(
                    ?error,
                    "failed to append to the transactions file; writing it anew"
                ),
            }
        }
    }
    prepare_transactions_file_streaming(path, entries)
}

/// Adds the rows that `locators` lacks to a copy of the file, and writes the
/// metadata for it under its second name. Deleted traffic does not get into the
/// copy with `rows_are_gone`: to write the whole file for each row that an agent
/// deletes took hundreds of megabytes.
fn append_transactions(
    path: &Path,
    entries: &[(impl Borrow<TransactionRecord>, Option<BodyLocator>)],
    len: u64,
    mut locators: HashMap<Uuid, BodyLocator>,
    rows_are_gone: bool,
) -> Result<PreparedTransactionsFile> {
    #[cfg(test)]
    refuse_on_a_full_disk(path)?;
    let storage_dir = path
        .parent()
        .context("the transactions file has no directory")?;
    let only_deleted = locators.len() == entries.len();
    let tmp_path = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
    let temp = TempJsonFile::new(tmp_path.clone());
    // On APFS and some others the copy shares its blocks with the file.
    fs::copy(path, &tmp_path).context("failed to copy the transactions file")?;
    if rows_are_gone {
        blank_other_lines(&tmp_path, len, locators.values().copied().collect())
            .context("failed to take deleted rows out of the transactions file")?;
    }
    let mut file = open_private_append_file(&tmp_path)?;
    let mut bytes = len + 1;
    {
        let mut writer = save_writer(&mut file);
        writer.write_all(b"\n")?;
        let mut source = fs::File::open(path)?;
        let mut line = Vec::new();
        for (record, old_line) in entries {
            let record = record.borrow();
            if locators.contains_key(&record.id) {
                continue;
            }
            // An annotated row has its bodies in its old line alone.
            let annotated = match old_line {
                Some(at) => {
                    let mut row =
                        read_transaction_from_file(&mut source, path, *at, &mut Vec::new())
                            .filter(|row| row.id == record.id)
                            .context("the line of an annotated row could not be read")?;
                    take_annotations(&mut row, record);
                    Some(row)
                }
                None => None,
            };
            line.clear();
            serde_json::to_writer(&mut line, annotated.as_ref().unwrap_or(record))
                .context("failed to serialize transaction record")?;
            let locator = BodyLocator {
                offset: bytes,
                len: u32::try_from(line.len()).context("transaction line exceeds locator size")?,
            };
            line.push(b'\n');
            writer.write_all(&line)?;
            bytes += line.len() as u64;
            locators.insert(record.id, locator);
        }
        writer.flush()?;
    }
    file.sync_all()?;
    let copied = file.metadata()?.len();
    // Its time of writing, which goes in the metadata, may change until then.
    drop(file);
    if copied != bytes {
        bail!("the copy of the transactions file has another length");
    }
    let next_meta = storage_dir.join(TRANSACTIONS_NEXT_META_FILE);
    let header = TransactionsMetaHeader {
        source_len: bytes,
        records: entries.len(),
        source_written: last_written(&tmp_path),
    };
    let copied = only_deleted
        && copy_transactions_meta(storage_dir, len, &header, &next_meta, &locators)
            .inspect_err(|error| warn!(?error, "writing the transaction metadata anew"))
            .is_ok();
    if !copied {
        write_transactions_meta_of(
            &tmp_path,
            bytes,
            next_meta,
            entries
                .iter()
                .map(|(record, _)| record.borrow())
                .map(|record| (record, locators[&record.id])),
        )?;
    }
    Ok(PreparedTransactionsFile {
        temp: Some(temp),
        locators,
        metadata: None,
        bytes,
    })
}

/// Writes to `path` the metadata for a transactions file that only lost lines: a
/// copy of what there is for the file of `source_len` bytes, blanked as that file
/// is. It is a hundred megabytes for 100,000 rows.
fn copy_transactions_meta(
    storage_dir: &Path,
    source_len: u64,
    header: &TransactionsMetaHeader,
    path: &Path,
    locators: &HashMap<Uuid, BodyLocator>,
) -> Result<()> {
    let source_written = last_written(&transactions_path(storage_dir));
    let current = transactions_meta_paths(storage_dir)
        .into_iter()
        .find(|path| {
            read_transactions_meta_header(path).is_some_and(|it| {
                it.source_len == source_len && it.source_written == source_written
            })
        })
        .context("no metadata fits the transactions file")?;
    let offsets: HashSet<u64> = locators.values().map(|line| line.offset).collect();
    let mut reader = BufReader::with_capacity(1 << 20, fs::File::open(&current)?);
    let mut line = Vec::new();
    let mut len = reader.read_until(b'\n', &mut line)? as u64;
    let mut kept = vec![BodyLocator {
        offset: 0,
        len: u32::try_from(len)?.saturating_sub(1),
    }];
    let mut first = serde_json::to_vec(header)?;
    // Spaces after it are no part of the JSON.
    anyhow::ensure!(first.len() < line.len(), "a longer first line has no room");
    first.resize(line.len() - 1, b' ');
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        let row = trim_ascii_whitespace(&line);
        if !row.is_empty()
            && offsets.contains(&offset_in_meta_line(row).context("a line of another form")?)
        {
            kept.push(BodyLocator {
                offset: len,
                len: u32::try_from(read)? - 1,
            });
        }
        len += read as u64;
    }
    anyhow::ensure!(kept.len() == header.records + 1, "a row has no metadata");
    replace_file_finalizing(
        path,
        |tmp_path| {
            anyhow::ensure!(fs::copy(&current, tmp_path)? == len, "it was changed");
            blank_other_lines(tmp_path, len, kept)?;
            let mut file = fs::OpenOptions::new().write(true).open(tmp_path)?;
            file.write_all(&first)?;
            Ok(file)
        },
        finalize_json,
    )
    .map_err(|failure| failure.error)
}

/// Where a `TransactionsMetaLine` says that its row is. That stands at its end:
/// to read past the record before it took a third of the time of a delete.
fn offset_in_meta_line(line: &[u8]) -> Option<u64> {
    let end = &line[line.len().saturating_sub(64)..];
    let at = end.windows(6).rposition(|part| part == br#"},"o":"#)? + 6;
    let end = std::str::from_utf8(&end[at..]).ok()?;
    let (offset, len) = end.strip_suffix('}')?.split_once(r#","l":"#)?;
    len.parse::<u32>().ok()?;
    offset.parse().ok()
}

/// Puts spaces for all but the lines at `kept`, which stay where they are. A load
/// passes over a blank line. What is blank already is not written again.
fn blank_other_lines(path: &Path, len: u64, mut kept: Vec<BodyLocator>) -> io::Result<()> {
    let mut file = fs::OpenOptions::new().read(true).write(true).open(path)?;
    kept.sort_unstable_by_key(|line| line.offset);
    kept.push(BodyLocator {
        offset: len,
        len: 0,
    });
    let mut buffer = vec![0; 64 * 1024];
    let mut at = 0;
    for line in kept {
        while at < line.offset {
            let size = (line.offset - at).min(buffer.len() as u64);
            let part = &mut buffer[..size as usize];
            file.seek(io::SeekFrom::Start(at))?;
            file.read_exact(part)?;
            if !trim_ascii_whitespace(part).is_empty() {
                for byte in part.iter_mut().filter(|byte| **byte != b'\n') {
                    *byte = b' ';
                }
                file.seek(io::SeekFrom::Start(at))?;
                file.write_all(part)?;
            }
            at += size;
        }
        // With the end of the line.
        at = line.offset + u64::from(line.len) + 1;
    }
    Ok(())
}

#[cfg(test)]
fn refuse_on_a_full_disk(path: &Path) -> io::Result<()> {
    let full_disks = crate::store::FULL_DISKS.lock().unwrap();
    if full_disks.iter().any(|full| full == path) {
        return Err(io::ErrorKind::StorageFull.into());
    }
    Ok(())
}

fn prepare_transactions_file_streaming(
    path: &Path,
    entries: &[(impl Borrow<TransactionRecord>, Option<BodyLocator>)],
) -> Result<PreparedTransactionsFile> {
    if let Some(parent) = path.parent() {
        // A live session directory is created by the registry, never by a stale
        // snapshot writer that might have waited behind its deletion.
        ensure_existing_private_session_dir(parent)?;
    }
    let needs_source = entries.iter().any(|(_, locator)| locator.is_some());
    let mut reader = if needs_source {
        Some(BufReader::with_capacity(
            64 * 1024,
            fs::File::open(path)
                .context("failed to open stored transaction bodies for snapshot")?,
        ))
    } else {
        None
    };
    let mut reader_pos: Option<u64> = Some(0);
    #[cfg(test)]
    refuse_on_a_full_disk(path)?;
    let tmp_path = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
    let temp = TempJsonFile::new(tmp_path.clone());
    let mut locators = HashMap::with_capacity(entries.len());
    let mut metadata = Vec::with_capacity(entries.len());
    let mut offset = 0u64;
    let mut kept_aside = false;
    {
        let mut file = create_private_file(&tmp_path)
            .with_context(|| format!("failed to write {}", tmp_path.display()))?;
        {
            let mut writer = save_writer(&mut file);
            let mut line = Vec::new();
            for (record, locator) in entries {
                let record: &TransactionRecord = record.borrow();
                line.clear();
                if let Some(locator) = locator {
                    let reader = reader
                        .as_mut()
                        .expect("located rows require a source reader");
                    line.resize(locator.len as usize, 0);
                    // Avoid discarding BufReader's buffer when consecutive
                    // locators sit adjacent in the source file (e.g. +1 byte `\n`).
                    let read_result = if reader_pos == Some(locator.offset) {
                        reader.read_exact(&mut line)
                    } else if reader_pos.is_some_and(|pos| pos + 1 == locator.offset) {
                        let mut sep = [0u8; 1];
                        reader
                            .read_exact(&mut sep)
                            .and_then(|_| reader.read_exact(&mut line))
                    } else {
                        reader
                            .seek(std::io::SeekFrom::Start(locator.offset))
                            .and_then(|_| reader.read_exact(&mut line))
                    };
                    read_result.context("failed to copy stored transaction bodies for snapshot")?;
                    reader_pos = locator.offset.checked_add(locator.len as u64);
                    // Validate the full `TransactionRecord` schema so a line
                    // that is syntactically valid JSON but structurally corrupt
                    // is still quarantined and replaced with the metadata copy.
                    if let Ok(mut stored) = serde_json::from_slice::<TransactionRecord>(&line) {
                        // A whole line of another record means stale offsets,
                        // not damage: emptying the row would drop a body that
                        // is still in the file.
                        if stored.id != record.id {
                            bail!("stored transaction locator does not match its record");
                        }
                        // An annotation changes without materializing the body. Its
                        // durable line must still carry the snapshot's annotations:
                        // the optional metadata cache cannot be their sole copy.
                        // Nor of the number, if a load gave the row another one.
                        let row_changed = stored.sequence != record.sequence
                            || stored.notes != record.notes
                            || stored.color_tag != record.color_tag
                            || stored.user_note != record.user_note
                            || stored.annotation_revision != record.annotation_revision
                            || stored.annotation_client_versions
                                != record.annotation_client_versions;
                        if row_changed {
                            stored.sequence = record.sequence;
                            stored.notes.clone_from(&record.notes);
                            stored.color_tag.clone_from(&record.color_tag);
                            stored.user_note.clone_from(&record.user_note);
                            stored.annotation_revision = record.annotation_revision;
                            stored
                                .annotation_client_versions
                                .clone_from(&record.annotation_client_versions);
                            line = serde_json::to_vec(&stored)
                                .context("failed to serialize annotated transaction record")?;
                        }
                    } else {
                        // A torn write or structurally invalid line. Refusing
                        // would refuse every later save and load, so the row
                        // keeps its metadata without bodies, and the file as
                        // it was goes aside first: nothing this rewrite drops
                        // is lost.
                        if !kept_aside {
                            keep_damaged_transactions_file_aside(path);
                            kept_aside = true;
                        }
                        warn!(
                            record_id = %record.id,
                            offset = locator.offset,
                            "stored transaction line is damaged; keeping the record without bodies"
                        );
                        line = serde_json::to_vec(record)
                            .context("failed to serialize transaction record")?;
                    }
                } else {
                    serde_json::to_writer(&mut line, record)
                        .context("failed to serialize transaction record")?;
                }
                let locator = BodyLocator {
                    offset,
                    len: u32::try_from(line.len())
                        .context("transaction line exceeds locator size")?,
                };
                // Entries are newest-first, matching by_id's authoritative row
                // when old data contains repeated UUIDs.
                locators.entry(record.id).or_insert(locator);
                let mut lean = record.clone();
                crate::store::strip_transaction_bodies(&mut lean);
                metadata.push((lean, locator));
                offset = offset
                    .checked_add(line.len() as u64 + 1)
                    .context("transaction snapshot size overflow")?;
                writer
                    .write_all(&line)
                    .and_then(|()| writer.write_all(b"\n"))
                    .with_context(|| format!("failed to write {}", tmp_path.display()))?;
            }
            writer
                .flush()
                .with_context(|| format!("failed to flush {}", tmp_path.display()))?;
        }
        file.sync_all()
            .with_context(|| format!("failed to sync {}", tmp_path.display()))?;
    }
    // Close the old source before publication on every platform.
    drop(reader);
    Ok(PreparedTransactionsFile {
        temp: Some(temp),
        locators,
        metadata: Some(metadata),
        bytes: offset,
    })
}

fn write_transactions_file_streaming(
    path: &Path,
    entries: &[(impl Borrow<TransactionRecord>, Option<BodyLocator>)],
    annotated: Option<&HashMap<Uuid, u64>>,
) -> Result<HashMap<Uuid, BodyLocator>> {
    let mut prepared = prepare_transactions_save(path, entries, annotated, false)?;
    if prepared.temp.is_none() {
        return Ok(prepared.locators);
    }
    let storage_dir = path
        .parent()
        .context("the transactions file has no directory")?;
    // Until the new file is in place, the old metadata may be all that is left
    // of a row that the old file lost. It goes first only where its length would
    // let it pass for the new file's.
    if prepared.metadata.is_some() && has_transactions_meta_for(storage_dir, prepared.bytes) {
        invalidate_transactions_meta(storage_dir)?;
    }
    prepared.rename_into_place(path)?;
    prepared.finalize(path)?;
    if !has_transactions_meta_for(storage_dir, prepared.bytes) {
        invalidate_transactions_meta(storage_dir)?;
    }
    Ok(prepared.locators)
}

/// Writes the transactions file and returns where each record landed. Compaction
/// changes every offset after the first record whose serialized form changed, so
/// the caller must replace its locators with these — a stale locator does not
/// error, it hands back a different request's traffic.
#[cfg(test)]
fn write_transactions_file(
    path: &Path,
    records: &[impl Borrow<TransactionRecord>],
) -> Result<HashMap<Uuid, BodyLocator>> {
    if let Some(parent) = path.parent() {
        create_private_dir_all(parent)
            .with_context(|| format!("failed to create parent directory {}", parent.display()))?;
    }
    let tmp_path = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
    let mut tmp_guard = TempJsonFile::new(tmp_path.clone());
    let mut locators = HashMap::with_capacity(records.len());
    let mut offset = 0u64;
    {
        let mut file = create_private_file(&tmp_path)
            .with_context(|| format!("failed to write {}", tmp_path.display()))?;
        {
            let mut writer = save_writer(&mut file);
            for record in records {
                let record = record.borrow();
                let line =
                    serde_json::to_vec(record).context("failed to serialize transaction record")?;
                locators.insert(
                    record.id,
                    BodyLocator {
                        offset,
                        len: line.len() as u32,
                    },
                );
                offset += line.len() as u64 + 1;
                writer.write_all(&line)?;
                writer.write_all(b"\n")?;
            }
            writer
                .flush()
                .with_context(|| format!("failed to flush {}", tmp_path.display()))?;
        }
        file.sync_all()
            .with_context(|| format!("failed to sync {}", tmp_path.display()))?;
    }
    crate::platform::rename(&tmp_path, path).with_context(|| {
        format!(
            "failed to rename {} to {}",
            tmp_path.display(),
            path.display()
        )
    })?;
    tmp_guard.commit();
    tighten_private_file(path)
        .with_context(|| format!("failed to set private permissions on {}", path.display()))?;
    if let Some(parent) = path.parent() {
        sync_directory(parent, "transactions directory")?;
    }
    Ok(locators)
}

/// A read failure is not proof of corruption. Falling back on an I/O error
/// could replace a perfectly good file with defaults on the next save.
fn read_session_json<T: serde::de::DeserializeOwned>(
    path: &Path,
    label: &str,
    mode: SessionSnapshotLoadMode,
) -> Result<Option<T>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) if path.is_dir() => None,
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to read session {label} {}", path.display()))
        }
    };
    if let Some(bytes) = bytes {
        match serde_json::from_slice(&bytes) {
            Ok(value) => return Ok(Some(value)),
            Err(error) => warn!(
                path = %path.display(), line = error.line(), column = error.column(),
                "ignoring corrupt session JSON"
            ),
        }
    } else {
        warn!(path = %path.display(), "ignoring directory in place of session JSON");
    }
    if mode == SessionSnapshotLoadMode::Writable {
        move_corrupt_session_file_aside(path, label)?;
    }
    Ok(None)
}

/// A full save writes snapshot.json first and state.json second. An older
/// build writes only snapshot.json, so after a downgrade it may be newer.
fn read_state_file(
    storage_dir: &Path,
    mode: SessionSnapshotLoadMode,
) -> Result<Option<StoredSessionSnapshot>> {
    let path = state_path(storage_dir);
    let modified = |path: &Path| match fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata.modified()?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    let Some(state) = modified(&path).context("failed to inspect session state")? else {
        return Ok(None);
    };
    if modified(&snapshot_path(storage_dir))
        .context("failed to inspect session snapshot")?
        .is_some_and(|snapshot| state < snapshot)
    {
        warn!(path = %path.display(), "ignoring state file older than the session snapshot");
        return Ok(None);
    }
    read_session_json(&path, "state", mode)
}

/// An invalid edit in one file must not erase the usable copies in the others.
/// Resolve ties in write order: standalone workspace, then state, then snapshot.
/// Validate lazily since a large workspace is expensive to serialize.
fn recover_workspace(
    storage_dir: &Path,
    mode: SessionSnapshotLoadMode,
    snapshot: WorkspaceStateSnapshot,
    state: Option<WorkspaceStateSnapshot>,
) -> Result<WorkspaceStateSnapshot> {
    let path = workspace_path(storage_dir);
    let mut copies = vec![(SNAPSHOT_FILE, snapshot)];
    // What `state.json` leaves out reads as an empty workspace of revision 0,
    // and a copy of an older build with tabs in it can have that revision too.
    let empty = serde_json::to_value(WorkspaceStateSnapshot::default())?;
    if let Some(state) = state {
        if state.revision > 0 || serde_json::to_value(&state)? != empty {
            copies.push((STATE_FILE, state));
        }
    }
    if let Some(workspace) = read_session_json(&path, "workspace", mode)? {
        copies.push((WORKSPACE_FILE, workspace));
    }
    copies.sort_by_key(|(_, workspace)| workspace.revision);
    for (source, mut workspace) in copies.into_iter().rev() {
        workspace.fuzzer.migrate_attack_record_to_id();
        if validate_workspace_state(&workspace).is_ok() {
            return Ok(workspace);
        }
        warn!(
            source,
            revision = workspace.revision,
            "ignoring invalid stored workspace"
        );
        // A standalone file can be kept aside intact. Embedded copies share
        // their files with unrelated, valid state that must stay in place.
        if source == WORKSPACE_FILE && mode == SessionSnapshotLoadMode::Writable {
            move_corrupt_session_file_aside(&path, "workspace")?;
        }
    }
    Ok(WorkspaceStateSnapshot::default())
}

/// Puts the attacks of `fuzzer.json` in `snapshot`, and those that only another
/// file has: `state.json`, where a version before 0.5.2 saved what it ran, and
/// `snapshot.json` (`embedded`), for when `fuzzer.json` is damaged. Nothing but
/// the limit deletes an attack, so none of them comes back by mistake.
fn recover_fuzzer_attacks(
    storage_dir: &Path,
    mode: SessionSnapshotLoadMode,
    snapshot: &mut StoredSessionSnapshot,
    embedded: Vec<FuzzerAttackRecord>,
) -> Result<()> {
    let StoredFuzzerAttacks {
        mut revision,
        mut attacks,
    } = read_session_json(&fuzzer_path(storage_dir), "fuzzer", mode)?.unwrap_or_default();
    let saved = attacks.len();
    let mut known: HashSet<Uuid> = attacks.iter().map(|attack| attack.id).collect();
    let others = std::mem::take(&mut snapshot.fuzzer_attacks);
    attacks.extend((others.into_iter().chain(embedded)).filter(|attack| known.insert(attack.id)));
    if attacks.len() > saved {
        // The file has not got these, so the next save writes it.
        revision = revision.saturating_add(1);
        attacks.sort_by_key(|attack| std::cmp::Reverse(attack.started_at));
    }
    snapshot.fuzzer_attacks = attacks;
    snapshot.fuzzer_revision = revision;
    Ok(())
}

fn transaction_journal_path(storage_dir: &Path) -> PathBuf {
    storage_dir.join(TRANSACTION_JOURNAL_FILE)
}

fn websocket_journal_path(storage_dir: &Path) -> PathBuf {
    storage_dir.join(WEBSOCKET_JOURNAL_FILE)
}

fn session_storage_metadata(storage_dir: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(storage_dir) {
        Ok(metadata) => {
            let file_type = metadata.file_type();
            if file_type.is_symlink() || !file_type.is_dir() {
                return Err(anyhow!(
                    "failed to access session storage directory {}",
                    storage_dir.display()
                ));
            }
            Ok(Some(metadata))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| {
            format!(
                "failed to access session storage directory {}",
                storage_dir.display()
            )
        }),
    }
}

fn create_private_session_dir(storage_dir: &Path) -> Result<()> {
    if session_storage_metadata(storage_dir)?.is_none() {
        fs::create_dir_all(storage_dir).with_context(|| {
            format!(
                "failed to create session directory {}",
                storage_dir.display()
            )
        })?;
        session_storage_metadata(storage_dir)?;
    }
    tighten_private_dir(storage_dir).with_context(|| {
        format!(
            "failed to set private permissions on session directory {}",
            storage_dir.display()
        )
    })
}

fn ensure_existing_private_session_dir(storage_dir: &Path) -> Result<()> {
    match session_storage_metadata(storage_dir)? {
        Some(_) => tighten_private_dir(storage_dir).with_context(|| {
            format!(
                "failed to set private permissions on session directory {}",
                storage_dir.display()
            )
        }),
        None => Err(anyhow!(
            "session storage directory {} was not found",
            storage_dir.display()
        )),
    }
}

pub(crate) use crate::platform::{
    create_private_dir_all, create_private_file, sync_directory_with_context as sync_directory,
    tighten_private_dir, tighten_private_file,
};

fn open_private_append_file(path: &Path) -> io::Result<fs::File> {
    crate::platform::open_private_append_file(path, false)
}

fn load_session_snapshot(
    storage_dir: &Path,
    max_entries: usize,
    max_transaction_entries: usize,
) -> Result<StoredSessionSnapshot> {
    load_session_snapshot_with_mode(
        storage_dir,
        max_entries,
        max_transaction_entries,
        SessionSnapshotLoadMode::Writable,
    )
}

fn load_session_snapshot_read_only(
    storage_dir: &Path,
    max_entries: usize,
    max_transaction_entries: usize,
) -> Result<StoredSessionSnapshot> {
    load_session_snapshot_with_mode(
        storage_dir,
        max_entries,
        max_transaction_entries,
        SessionSnapshotLoadMode::ReadOnly,
    )
}

fn load_session_snapshot_with_mode(
    storage_dir: &Path,
    max_entries: usize,
    max_transaction_entries: usize,
    mode: SessionSnapshotLoadMode,
) -> Result<StoredSessionSnapshot> {
    // Validate the storage root without changing its permissions before reading
    // preflight files; symlink/non-directory roots must still be rejected.
    if session_storage_metadata(storage_dir)?.is_none() {
        bail!(
            "session storage directory {} was not found",
            storage_dir.display()
        );
    }
    // Prepare duplicate rows and reject ambiguous journals before any writable
    // load repairs. A rejected saved history must retain every original file.
    let mut damaged_history = None;
    let mut without_bodies = Vec::new();
    let mut lost_ids = HashSet::new();
    let known = read_transactions_meta(storage_dir);
    let without_metadata = known.is_none();
    let located = match known {
        Some(located) => Some(located),
        None => {
            let mut lines = read_transaction_lines(storage_dir)?;
            let mut none = TransactionLines::default();
            let read = lines.as_mut().unwrap_or(&mut none);
            let (lost, of, listed) = match rows_only_in_metadata(storage_dir, read) {
                Some((rows, of)) => {
                    without_bodies = rows;
                    lost_ids = without_bodies.iter().map(|record| record.id).collect();
                    (without_bodies.len(), of, true)
                }
                None => (read.skipped, read.records.len() + read.skipped, false),
            };
            if lost > 0 {
                damaged_history = Some(DamagedHistory { lost, of, listed });
                let lines = lines.get_or_insert_with(Default::default);
                (lines.records).retain(|(record, _)| !lost_ids.contains(&record.id));
            }
            lines.map(|lines| lines.records)
        }
    };
    let prepared_transactions = if let Some(located) = located {
        let mut occurrences = HashMap::<Uuid, usize>::new();
        for (record, _) in &located {
            *occurrences.entry(record.id).or_default() += 1;
        }
        if occurrences.values().any(|count| *count > 1) {
            ensure_empty_duplicate_recovery_journals(storage_dir)?;
        }
        let mut records = Vec::with_capacity(located.len());
        let mut locators = HashMap::with_capacity(located.len());
        for (record, locator) in located {
            if occurrences[&record.id] > 1 {
                // A by-ID locator cannot represent two different body lines.
                // Preserve each repeated row from its own offset, without
                // changing its identity or order. Unique IDs remain lazy.
                let mut full = read_transaction_at(storage_dir, locator)
                    .filter(|full| full.id == record.id)
                    .ok_or_else(|| {
                        anyhow!("failed to read a repeated transaction row from its stored offset")
                    })?;
                take_annotations(&mut full, &record);
                records.push(full);
            } else {
                let mut record = record;
                crate::store::strip_transaction_bodies(&mut record);
                locators.insert(record.id, locator);
                records.push(record);
            }
        }
        if !without_bodies.is_empty() {
            records.append(&mut without_bodies);
            records.sort_by_key(|record| std::cmp::Reverse(record.sequence));
        }
        Some((records, locators))
    } else {
        // Legacy inline histories need the same read-only preflight. Parse only
        // when no standalone body file was loaded, before any repair can rename
        // an unrelated corrupt session component.
        if let Ok(bytes) = fs::read(snapshot_path(storage_dir)) {
            if let Ok(legacy) = serde_json::from_slice::<StoredSessionSnapshot>(&bytes) {
                if repeated_transaction_ids(&legacy.transactions) {
                    ensure_empty_duplicate_recovery_journals(storage_dir)?;
                }
            }
        }
        None
    };
    match mode {
        SessionSnapshotLoadMode::Writable => ensure_existing_private_session_dir(storage_dir)?,
        SessionSnapshotLoadMode::ReadOnly => {
            if session_storage_metadata(storage_dir)?.is_none() {
                bail!(
                    "session storage directory {} was not found",
                    storage_dir.display()
                );
            }
        }
    }
    let mut snapshot: StoredSessionSnapshot =
        read_session_json(&snapshot_path(storage_dir), "snapshot", mode)?.unwrap_or_default();
    if let Some((records, locators)) = prepared_transactions {
        snapshot.transactions = records;
        snapshot.transaction_locators = locators;
    }
    // Take the small components from state.json when it is present, keeping the
    // two big journal-backed sections from snapshot.json. Using the state file as
    // the base means a component added later is read from the file that actually
    // writes it, rather than being silently dropped.
    let embedded_workspace = std::mem::take(&mut snapshot.workspace);
    let embedded_attacks = std::mem::take(&mut snapshot.fuzzer_attacks);
    let mut state_workspace = None;
    if let Some(mut state) = read_state_file(storage_dir, mode)? {
        state_workspace = Some(std::mem::take(&mut state.workspace));
        state.transactions = std::mem::take(&mut snapshot.transactions);
        state.websockets = std::mem::take(&mut snapshot.websockets);
        state.transaction_event_sequence = snapshot.transaction_event_sequence;
        // Carried across with the transactions they describe. Dropping them here
        // left the store with no way to read bodies back, so every record loaded
        // from disk showed an empty body.
        state.transaction_locators = std::mem::take(&mut snapshot.transaction_locators);
        snapshot = state;
    }
    snapshot.damaged_history = damaged_history;
    snapshot.workspace = recover_workspace(storage_dir, mode, embedded_workspace, state_workspace)?;
    recover_fuzzer_attacks(storage_dir, mode, &mut snapshot, embedded_attacks)?;
    // Captured traffic is not discarded any more, so replay keeps every record it
    // finds. Memory is bounded by dropping bodies in the store, not by dropping
    // records here.
    let _ = max_transaction_entries;
    let replay_result = replay_transaction_journal(
        storage_dir,
        usize::MAX,
        &mut snapshot,
        mode == SessionSnapshotLoadMode::Writable,
    )?;
    snapshot.transaction_lines_differ = without_metadata || replay_result.lines_differ;
    snapshot.transaction_event_sequence = replay_result.transaction_event_sequence;
    snapshot.replayed_transaction_ids = replay_result.replayed_transaction_ids;
    snapshot.replayed_transaction_journal = replay_result.mutated_snapshot;
    snapshot.replayed_transaction_deletion = replay_result.replayed_deletion;
    // The journal may have deleted some of them since, or still have them whole.
    if let Some(damage) = snapshot.damaged_history.as_mut().filter(|it| it.listed) {
        damage.of = snapshot.transactions.len();
        damage.lost = snapshot
            .transactions
            .iter()
            .filter(|record| lost_ids.contains(&record.id) && bodies_are_lost(record))
            .count();
        if damage.lost == 0 {
            snapshot.damaged_history = None;
        }
    }
    let websocket_replay_result = replay_websocket_journal(
        storage_dir,
        max_entries,
        &mut snapshot,
        mode == SessionSnapshotLoadMode::Writable,
    )?;
    snapshot.replayed_websocket_journal = websocket_replay_result.mutated_snapshot;
    snapshot.compactable_websocket_journal = websocket_replay_result.can_compact;
    snapshot.unresolved_websocket_journal = websocket_replay_result.has_unresolved_delta;
    Ok(snapshot)
}

/// Counts a session whose journals have more than its counts include, and says
/// whether it did. The session's files stay as they are.
fn count_journaled_traffic(
    root_dir: &Path,
    session: &mut SessionMetadata,
    max_entries: usize,
    max_transaction_entries: usize,
) -> bool {
    let storage_dir = session_dir(root_dir, session.id);
    let journals = journal_bytes(&storage_dir);
    if journals == 0 || session.counted_journals == Some(journals) {
        return false;
    }
    match load_session_snapshot_read_only(&storage_dir, max_entries, max_transaction_entries) {
        Ok(snapshot) => {
            update_metadata_counts_from_snapshot(
                session,
                &snapshot,
                max_entries,
                max_transaction_entries,
            );
            session.counted_journals = Some(journals);
            true
        }
        Err(error) => {
            warn!(
                ?error,
                session_id = %session.id,
                "could not count what a session took in after its last save"
            );
            false
        }
    }
}

fn journal_bytes(storage_dir: &Path) -> u64 {
    let journal = transaction_journal_path(storage_dir);
    [
        transaction_journal_checkpoint_path(&journal),
        journal,
        websocket_journal_path(storage_dir),
    ]
    .iter()
    .filter_map(|path| fs::metadata(path).ok())
    .map(|metadata| metadata.len())
    .sum()
}

pub(crate) fn move_corrupt_session_file_aside(path: &Path, label: &str) -> Result<()> {
    let parent = path
        .parent()
        .context("session file has no parent directory")?;
    let corrupt_path = parent.join(format!(".{label}.corrupt-{}.json", Uuid::new_v4()));
    // A subsequent save can overwrite the only copy if recovery continues
    // after a failed backup.
    crate::platform::rename(path, &corrupt_path).with_context(|| {
        format!(
            "failed to preserve corrupt session {label} {}",
            path.display()
        )
    })?;
    sync_directory(parent, "session recovery directory")
}

/// Keeps the transactions file as it was before a rewrite drops a damaged line
/// from it, and returns the name it has now. A hard link costs no space until
/// the rewrite replaces the file; a copy stands in where links are unsupported.
/// One is kept: each is as large as the history.
fn keep_damaged_transactions_file_aside(source: &Path) -> Option<String> {
    let parent_dir = source.parent()?;
    let earlier = damaged_history_copies(parent_dir, &[DAMAGED_TRANSACTIONS_PREFIX]);
    let name = format!("{DAMAGED_TRANSACTIONS_PREFIX}{}", Uuid::new_v4());
    let aside = parent_dir.join(&name);
    if let Err(error) =
        fs::hard_link(source, &aside).or_else(|_| fs::copy(source, &aside).map(drop))
    {
        warn!(
            ?error,
            path = %aside.display(),
            "failed to keep the damaged transactions file aside"
        );
        return None;
    }
    for path in earlier.unwrap_or_default() {
        let _ = fs::remove_file(path);
    }
    Some(name)
}

const DAMAGED_TRANSACTIONS_PREFIX: &str = ".transactions.ndjson.corrupt-";

fn damaged_history_copies(storage_dir: &Path, prefixes: &[&str]) -> io::Result<Vec<PathBuf>> {
    let mut copies = Vec::new();
    for entry in fs::read_dir(storage_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let ours = name.to_str().is_some_and(|name| {
            prefixes
                .iter()
                .filter_map(|prefix| name.strip_prefix(prefix))
                .any(is_canonical_uuid)
        });
        if ours && entry.file_type()?.is_file() {
            copies.push(entry.path());
        }
    }
    Ok(copies)
}

/// Removes the captured requests that a load or a save set aside because they
/// could not be read. Clearing the history is how somebody gets rid of them.
pub(crate) fn remove_damaged_history_copies(storage_dir: &Path) -> io::Result<()> {
    let prefixes = [
        DAMAGED_TRANSACTIONS_PREFIX,
        ".transactions.journal.corrupt-",
    ];
    for path in damaged_history_copies(storage_dir, &prefixes)? {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn repeated_transaction_ids(records: &[TransactionRecord]) -> bool {
    let mut ids = HashSet::with_capacity(records.len());
    records.iter().any(|record| !ids.insert(record.id))
}

fn ensure_empty_duplicate_recovery_journals(storage_dir: &Path) -> Result<()> {
    let journal = transaction_journal_path(storage_dir);
    let checkpoint = transaction_journal_checkpoint_path(&journal);
    for path in [&checkpoint, &journal] {
        let mut file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error)
                    .context("failed to inspect duplicate transaction recovery journal")
            }
        };
        let mut byte = [0u8; 1];
        if file
            .read(&mut byte)
            .context("failed to inspect duplicate transaction recovery journal")?
            != 0
        {
            bail!("ambiguous transaction recovery: repeated record IDs with nonempty journal data; original files were preserved for review");
        }
    }
    Ok(())
}

fn replay_transaction_journal(
    storage_dir: &Path,
    max_entries: usize,
    snapshot: &mut StoredSessionSnapshot,
    repair_files: bool,
) -> Result<TransactionJournalReplayResult> {
    let journal_path = transaction_journal_path(storage_dir);
    let checkpoint_path = transaction_journal_checkpoint_path(&journal_path);
    let checkpoint_consumed = checkpoint_path.exists();
    let repeated_ids = repeated_transaction_ids(&snapshot.transactions);
    if repeated_ids {
        // A by-ID replay map would silently discard older repeated rows.
        ensure_empty_duplicate_recovery_journals(storage_dir)?;
    }
    let mut lines_differ = normalize_snapshot_transaction_sequences(&mut snapshot.transactions);

    if repeated_ids {
        return Ok(TransactionJournalReplayResult {
            lines_differ,
            replayed_transaction_ids: HashSet::new(),
            replayed_deletion: false,
            mutated_snapshot: false,
            transaction_event_sequence: snapshot.transaction_event_sequence.max(
                snapshot
                    .transactions
                    .iter()
                    .map(|record| record.sequence)
                    .max()
                    .unwrap_or(0),
            ),
        });
    }

    // Fast path for a cleanly saved session: when neither checkpoint nor active
    // journal carries any bytes, skip building replay maps over the whole history.
    let journal_is_empty = match fs::metadata(&journal_path) {
        Ok(meta) => meta.len() == 0,
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(_) => false,
    };
    if !checkpoint_consumed && journal_is_empty {
        snapshot.transactions.truncate(max_entries);
        let max_seq = snapshot
            .transactions
            .iter()
            .map(|record| record.sequence)
            .max()
            .unwrap_or(0);
        return Ok(TransactionJournalReplayResult {
            lines_differ,
            replayed_transaction_ids: HashSet::new(),
            replayed_deletion: false,
            mutated_snapshot: false,
            transaction_event_sequence: snapshot.transaction_event_sequence.max(max_seq),
        });
    }

    let mut order = Vec::with_capacity(snapshot.transactions.len());
    let mut records = HashMap::with_capacity(snapshot.transactions.len());
    let mut seen = HashSet::with_capacity(snapshot.transactions.len());
    for record in snapshot.transactions.drain(..) {
        if seen.insert(record.id) {
            order.push(record.id);
            records.insert(record.id, record);
        }
    }
    let mut replayed_transaction_ids = HashSet::new();
    let mut inserted_order = VecDeque::new();
    trim_transaction_replay_state(
        max_entries,
        &mut order,
        &mut inserted_order,
        &mut records,
        &mut replayed_transaction_ids,
    );
    let snapshot_record_ids = seen.clone();
    let mut backfill_order = VecDeque::new();
    let mut backfill_records = HashMap::new();
    let snapshot_fills_retention_window = max_entries > 0 && records.len() >= max_entries;
    let replay_insert_after_sequence = (snapshot_fills_retention_window && !records.is_empty())
        .then(|| {
            records
                .values()
                .map(|record| record.sequence)
                .max()
                .unwrap_or(0)
        });
    let mut transaction_event_sequence = snapshot.transaction_event_sequence.max(
        records
            .values()
            .map(|record| record.sequence)
            .max()
            .unwrap_or(0),
    );

    let mut annotation_mutated_record_ids = HashSet::new();
    let mut replayed_deletion = false;
    annotation_mutated_record_ids.extend(replay_transaction_journal_file(
        &checkpoint_path,
        replay_insert_after_sequence,
        &mut order,
        &mut records,
        &mut seen,
        &mut replayed_transaction_ids,
        &mut backfill_order,
        &mut backfill_records,
        Some(&snapshot_record_ids),
        max_entries,
        repair_files,
        &mut transaction_event_sequence,
        &mut snapshot.transaction_locators,
        &mut replayed_deletion,
    )?);
    annotation_mutated_record_ids.extend(replay_transaction_journal_file(
        &journal_path,
        replay_insert_after_sequence,
        &mut order,
        &mut records,
        &mut seen,
        &mut replayed_transaction_ids,
        &mut backfill_order,
        &mut backfill_records,
        None,
        max_entries,
        repair_files,
        &mut transaction_event_sequence,
        &mut snapshot.transaction_locators,
        &mut replayed_deletion,
    )?);
    apply_transaction_journal_backfill(
        max_entries,
        &snapshot_record_ids,
        &mut order,
        &mut records,
        &mut replayed_transaction_ids,
        &mut backfill_order,
        &mut backfill_records,
    );

    // An annotation replay changes metadata while its bodies may still exist
    // only in the old transaction file. Materialize just those changed records
    // so journal compaction cannot copy stale annotations into the durable line.
    for id in &annotation_mutated_record_ids {
        let Some(record) = records.get_mut(id) else {
            continue;
        };
        let Some(locator) = snapshot.transaction_locators.remove(id) else {
            continue;
        };
        let Some(mut full) =
            read_transaction_at(storage_dir, locator).filter(|full| full.id == *id)
        else {
            // The record keeps its replayed annotations, and the rewrite this
            // replay leads to judges the line as it judges any other.
            snapshot.transaction_locators.insert(*id, locator);
            lines_differ = true;
            continue;
        };
        full.notes = std::mem::take(&mut record.notes);
        full.color_tag = record.color_tag.take();
        full.user_note = record.user_note.take();
        full.annotation_revision = record.annotation_revision;
        full.annotation_client_versions = std::mem::take(&mut record.annotation_client_versions);
        *record = full;
    }

    snapshot.transactions = order
        .into_iter()
        .filter_map(|id| records.remove(&id))
        .take(max_entries)
        .collect();
    // As the store will number them: the lines that this load writes have the
    // numbers of the rows.
    lines_differ |= normalize_snapshot_transaction_sequences(&mut snapshot.transactions);
    let retained_ids: HashSet<Uuid> = snapshot
        .transactions
        .iter()
        .map(|record| record.id)
        .collect();
    replayed_transaction_ids.retain(|id| retained_ids.contains(id));
    let mutated_snapshot = checkpoint_consumed
        || replayed_deletion
        || !replayed_transaction_ids.is_empty()
        || annotation_mutated_record_ids
            .iter()
            .any(|id| retained_ids.contains(id));
    Ok(TransactionJournalReplayResult {
        lines_differ: lines_differ || replayed_deletion,
        replayed_transaction_ids,
        replayed_deletion,
        mutated_snapshot,
        transaction_event_sequence,
    })
}

fn start_websocket_journal_writer(
    journal_path: PathBuf,
) -> Option<mpsc::Sender<WebSocketJournalCommand>> {
    let (tx, rx) = mpsc::channel::<WebSocketJournalCommand>();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<()>(1);
    let spawn_result = thread::Builder::new()
        .name("sniper-websocket-journal".to_string())
        .spawn(move || {
            if let Some(parent) = journal_path.parent() {
                if let Err(error) = create_private_dir_all(parent) {
                    warn!(?error, path = %parent.display(), "failed to create websocket journal directory");
                }
            }

            // Each command tries again where this fails, as for the transactions.
            let mut kept = open_private_append_file(&journal_path)
                .inspect_err(|error| warn!(?error, path = %journal_path.display(), "failed to open websocket journal"))
                .ok();
            // An idle open child file prevents renaming its session directory
            // on Windows. Close before acknowledging every queued write too.
            if cfg!(windows) {
                kept = None;
            }
            let _ = ready_tx.send(());

            // Set while the file ends in half a line that could not be cut off.
            let mut whole_len = None;
            while let Ok(command) = rx.recv() {
                let file = kept
                    .take()
                    .map_or_else(|| open_private_append_file(&journal_path), Ok);
                let mut file = match file {
                    Ok(file) => file,
                    Err(error) => {
                        warn!(?error, path = %journal_path.display(), "failed to open websocket journal");
                        command.refuse(error);
                        continue;
                    }
                };
                match command {
                    WebSocketJournalCommand::Append { line, ack } => {
                        let result = crate::store::append_journal(
                            &mut file,
                            &journal_path,
                            &line,
                            &mut whole_len,
                            true,
                        );
                        if let Err(error) = &result {
                            warn!(?error, path = %journal_path.display(), "failed to append websocket journal entry");
                        }
                        #[cfg(windows)]
                        drop(file);
                        let _ = ack.send(result);
                    }
                    WebSocketJournalCommand::Clear { ack } => {
                        let result = crate::platform::truncate_journal(&file, &journal_path);
                        match &result {
                            Ok(()) => whole_len = None,
                            Err(error) => {
                                warn!(?error, path = %journal_path.display(), "failed to clear websocket journal");
                            }
                        }
                        #[cfg(windows)]
                        drop(file);
                        let _ = ack.send(result);
                    }
                }
                #[cfg(not(windows))]
                {
                    kept = Some(file);
                }
            }
        });

    match spawn_result {
        Ok(_) => match ready_rx.recv() {
            Ok(()) => Some(tx),
            Err(error) => {
                warn!(
                    ?error,
                    "websocket journal writer stopped before startup completed"
                );
                None
            }
        },
        Err(error) => {
            warn!(?error, "failed to spawn websocket journal writer");
            None
        }
    }
}

async fn append_websocket_journal(
    tx: &mpsc::Sender<WebSocketJournalCommand>,
    line: Vec<u8>,
) -> io::Result<()> {
    let (ack, rx) = oneshot::channel();
    tx.send(WebSocketJournalCommand::Append { line, ack })
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                "websocket journal writer stopped",
            )
        })?;
    rx.await.map_err(|_| {
        io::Error::new(
            io::ErrorKind::BrokenPipe,
            "websocket journal writer stopped",
        )
    })?
}

fn clear_websocket_journal(tx: &mpsc::Sender<WebSocketJournalCommand>) -> io::Result<()> {
    let (ack, rx) = mpsc::channel();
    tx.send(WebSocketJournalCommand::Clear { ack })
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                "websocket journal writer stopped",
            )
        })?;
    rx.recv().map_err(|_| {
        io::Error::new(
            io::ErrorKind::BrokenPipe,
            "websocket journal writer stopped",
        )
    })?
}

fn encode_websocket_journal_line(entry: &WebSocketJournalEntry) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(entry).context("failed to encode websocket journal entry")?;
    line.push(b'\n');
    Ok(line)
}

fn replay_websocket_journal(
    storage_dir: &Path,
    max_entries: usize,
    snapshot: &mut StoredSessionSnapshot,
    repair_files: bool,
) -> Result<WebSocketJournalReplayResult> {
    let journal_path = websocket_journal_path(storage_dir);
    let file = match fs::File::open(&journal_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WebSocketJournalReplayResult::default());
        }
        // Windows opens no directory. Any other error can pass, such as that of
        // too many open files: a journal set aside for it is traffic lost.
        Err(error) if journal_path.is_dir() => {
            warn!(
                ?error,
                path = %journal_path.display(),
                "discarding directory websocket journal"
            );
            if repair_files {
                move_unreadable_websocket_journal_aside(&journal_path);
            }
            return Ok(WebSocketJournalReplayResult::default());
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "failed to read websocket journal {}",
                    journal_path.display()
                )
            })
        }
    };
    if file
        .metadata()
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false)
    {
        warn!(
            path = %journal_path.display(),
            "discarding directory websocket journal"
        );
        if repair_files {
            move_unreadable_websocket_journal_aside(&journal_path);
        }
        return Ok(WebSocketJournalReplayResult::default());
    }

    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut offset = 0u64;
    let mut valid_prefix_len = 0u64;
    let mut line_number = 0usize;
    let mut replay_result = WebSocketJournalReplayResult::default();
    loop {
        line.clear();
        let bytes = reader.read_until(b'\n', &mut line).with_context(|| {
            format!(
                "failed to read websocket journal {}",
                journal_path.display()
            )
        })?;
        if bytes == 0 {
            break;
        }
        let line_start_offset = offset;
        offset = offset.saturating_add(bytes as u64);
        line_number += 1;
        let line_has_newline = line.ends_with(b"\n");
        let trimmed = trim_ascii_whitespace(&line);
        if trimmed.is_empty() {
            if line_has_newline {
                valid_prefix_len = offset;
            }
            continue;
        }
        if !line_has_newline {
            warn!(
                path = %journal_path.display(),
                line = line_number,
                "ignoring trailing partial websocket journal line"
            );
            if repair_files {
                repair_corrupt_websocket_journal_tail(&journal_path, valid_prefix_len);
            }
            break;
        }
        let entry: WebSocketJournalEntry = match serde_json::from_slice(trimmed) {
            Ok(entry) => entry,
            Err(error) => {
                warn!(
                    ?error,
                    path = %journal_path.display(),
                    line = line_number,
                    "stopping websocket journal replay at corrupt line"
                );
                if repair_files {
                    repair_corrupt_websocket_journal_tail(&journal_path, line_start_offset);
                }
                break;
            }
        };
        match apply_websocket_journal_entry(&mut snapshot.websockets, entry) {
            WebSocketJournalApplyResult::Mutated => {
                replay_result.mutated_snapshot = true;
            }
            WebSocketJournalApplyResult::Noop => {}
            WebSocketJournalApplyResult::MissingParent => {
                replay_result.has_unresolved_delta = true;
                warn!(
                    path = %journal_path.display(),
                    line = line_number,
                    "preserving websocket journal line with missing parent session"
                );
            }
        }
        valid_prefix_len = offset;
    }
    replay_result.can_compact = valid_prefix_len > 0 && !replay_result.has_unresolved_delta;
    if replay_result.mutated_snapshot {
        for record in &mut snapshot.websockets {
            let kept = saved_frame_count(record.frames.iter());
            trim_frame_overflow(&mut record.frames, kept);
        }
        snapshot.websockets = sessions_with_live_preserved(
            std::mem::take(&mut snapshot.websockets),
            max_entries,
            usize::MAX,
        );
    }
    Ok(replay_result)
}

fn apply_websocket_journal_entry(
    records: &mut Vec<WebSocketSessionRecord>,
    entry: WebSocketJournalEntry,
) -> WebSocketJournalApplyResult {
    match entry {
        WebSocketJournalEntry::Open { record } => {
            if records.iter().any(|existing| existing.id == record.id) {
                return WebSocketJournalApplyResult::Noop;
            }
            records.insert(0, record);
            WebSocketJournalApplyResult::Mutated
        }
        WebSocketJournalEntry::Frame { id, frame } => {
            let Some(record) = records.iter_mut().find(|record| record.id == id) else {
                return WebSocketJournalApplyResult::MissingParent;
            };
            if record
                .frames
                .last()
                .is_some_and(|latest| frame.index <= latest.index)
            {
                return WebSocketJournalApplyResult::Noop;
            }
            record.frames.push(frame);
            WebSocketJournalApplyResult::Mutated
        }
        WebSocketJournalEntry::Close {
            id,
            closed_at,
            duration_ms,
            note,
        } => {
            let Some(record) = records.iter_mut().find(|record| record.id == id) else {
                return WebSocketJournalApplyResult::MissingParent;
            };
            let mut mutated =
                record.closed_at != Some(closed_at) || record.duration_ms != Some(duration_ms);
            record.closed_at = Some(closed_at);
            record.duration_ms = Some(duration_ms);
            if let Some(note) = note {
                if !record.notes.iter().any(|existing| existing == &note) {
                    record.notes.push(note);
                    mutated = true;
                }
            }
            if mutated {
                WebSocketJournalApplyResult::Mutated
            } else {
                WebSocketJournalApplyResult::Noop
            }
        }
    }
}

fn compact_replayed_websocket_journal(storage_dir: &Path) -> Result<()> {
    let journal_path = websocket_journal_path(storage_dir);
    match create_private_file(&journal_path) {
        Ok(file) => {
            file.sync_all()
                .with_context(|| format!("failed to sync {}", journal_path.display()))?;
            if let Some(parent) = journal_path.parent() {
                sync_directory(parent, "websocket journal directory")?;
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| {
            format!(
                "failed to compact websocket journal {}",
                journal_path.display()
            )
        }),
    }
}

fn repair_corrupt_websocket_journal_tail(journal_path: &Path, valid_prefix_len: u64) {
    preserve_corrupt_websocket_journal(journal_path);
    match fs::OpenOptions::new().write(true).open(journal_path) {
        Ok(file) => {
            if let Err(error) = file.set_len(valid_prefix_len).and_then(|_| file.sync_all()) {
                warn!(
                    ?error,
                    path = %journal_path.display(),
                    valid_prefix_len,
                    "failed to truncate corrupt websocket journal tail"
                );
                return;
            }
            if let Some(parent) = journal_path.parent() {
                if let Err(error) = sync_directory(parent, "websocket journal directory") {
                    warn!(
                        ?error,
                        path = %journal_path.display(),
                        "failed to sync repaired websocket journal directory"
                    );
                }
            }
        }
        Err(error) => warn!(
            ?error,
            path = %journal_path.display(),
            "failed to open corrupt websocket journal for repair"
        ),
    }
}

fn preserve_corrupt_websocket_journal(journal_path: &Path) {
    let Some(parent) = journal_path.parent() else {
        return;
    };
    let corrupt_path = parent.join(format!(".websockets.journal.corrupt-{}", Uuid::new_v4()));
    if let Err(error) = fs::copy(journal_path, &corrupt_path) {
        warn!(
            ?error,
            path = %journal_path.display(),
            corrupt_path = %corrupt_path.display(),
            "failed to preserve corrupt websocket journal"
        );
    }
}

fn move_unreadable_websocket_journal_aside(journal_path: &Path) {
    let parent = journal_path.parent().unwrap_or_else(|| Path::new("."));
    let corrupt_path = parent.join(format!(".websockets.journal.corrupt-{}", Uuid::new_v4()));
    if let Err(error) = crate::platform::rename(journal_path, &corrupt_path) {
        warn!(
            ?error,
            source = %journal_path.display(),
            corrupt_path = %corrupt_path.display(),
            "failed to move unreadable websocket journal aside"
        );
    }
}

fn normalize_snapshot_transaction_sequences(records: &mut [TransactionRecord]) -> bool {
    records.reverse();
    let renumbered = normalize_storage_sequences(records);
    records.reverse();
    renumbered
}

fn replay_transaction_journal_file(
    journal_path: &Path,
    insert_after_sequence: Option<u64>,
    order: &mut Vec<Uuid>,
    records: &mut HashMap<Uuid, TransactionRecord>,
    seen: &mut HashSet<Uuid>,
    replayed_transaction_ids: &mut HashSet<Uuid>,
    backfill_order: &mut VecDeque<Uuid>,
    backfill_records: &mut HashMap<Uuid, TransactionRecord>,
    skip_annotations_for: Option<&HashSet<Uuid>>,
    max_entries: usize,
    repair_files: bool,
    transaction_event_sequence: &mut u64,
    transaction_locators: &mut HashMap<Uuid, BodyLocator>,
    replayed_deletion: &mut bool,
) -> Result<HashSet<Uuid>> {
    let file = match fs::File::open(journal_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
        // Windows opens no directory. Any other error can pass, such as that of
        // too many open files: a journal set aside for it is traffic lost.
        Err(error) if journal_path.is_dir() => {
            warn!(
                ?error,
                path = %journal_path.display(),
                "discarding directory transaction journal"
            );
            if repair_files {
                move_unreadable_transaction_journal_aside(journal_path);
            }
            return Ok(HashSet::new());
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "failed to read transaction journal {}",
                    journal_path.display()
                )
            })
        }
    };
    if file
        .metadata()
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false)
    {
        warn!(
            path = %journal_path.display(),
            "discarding directory transaction journal"
        );
        if repair_files {
            move_unreadable_transaction_journal_aside(journal_path);
        }
        return Ok(HashSet::new());
    }

    let mut reader = BufReader::new(file);
    let mut inserted_order = VecDeque::new();
    let mut annotation_mutated_record_ids = HashSet::new();
    let mut had_delete = false;
    let mut line = Vec::new();
    let mut line_number = 0usize;
    let mut offset = 0u64;
    let mut valid_prefix_len = 0u64;
    loop {
        line.clear();
        let bytes = reader.read_until(b'\n', &mut line).with_context(|| {
            format!(
                "failed to read transaction journal {}",
                journal_path.display()
            )
        })?;
        if bytes == 0 {
            break;
        }
        let line_start_offset = offset;
        offset = offset.saturating_add(bytes as u64);
        line_number += 1;
        let line_has_newline = line.ends_with(b"\n");
        let trimmed = trim_ascii_whitespace(&line);
        if trimmed.is_empty() {
            if line_has_newline {
                valid_prefix_len = offset;
            }
            continue;
        }
        if !line_has_newline {
            warn!(
                path = %journal_path.display(),
                line = line_number,
                "ignoring trailing partial transaction journal line"
            );
            if repair_files {
                repair_corrupt_transaction_journal_tail(journal_path, valid_prefix_len);
            }
            break;
        }
        let entry: TransactionJournalEntry = match serde_json::from_slice(trimmed) {
            Ok(entry) => entry,
            Err(error) => {
                warn!(
                    ?error,
                    path = %journal_path.display(),
                    line = line_number,
                    "stopping transaction journal replay at corrupt line"
                );
                if repair_files {
                    repair_corrupt_transaction_journal_tail(journal_path, line_start_offset);
                }
                break;
            }
        };
        // Advance before any early `continue` for skipped backfill/annotation
        // entries so a trailing torn line only truncates itself, never valid
        // complete entries before it.
        valid_prefix_len = offset;
        *transaction_event_sequence = transaction_event_sequence.saturating_add(1);
        match entry {
            TransactionJournalEntry::Insert { record } => {
                if insert_after_sequence.is_some_and(|sequence| record.sequence <= sequence) {
                    if seen.insert(record.id) {
                        backfill_order.push_back(record.id);
                        backfill_records.insert(record.id, record);
                    }
                    continue;
                }
                // The file lost its bodies, and this line still has them. What
                // came after it is in the lines that follow.
                if let Some(existing) = records
                    .get_mut(&record.id)
                    .filter(|existing| bodies_are_lost(existing))
                {
                    transaction_locators.remove(&record.id);
                    annotation_mutated_record_ids.insert(record.id);
                    *existing = record;
                    continue;
                }
                if seen.insert(record.id) {
                    replayed_transaction_ids.insert(record.id);
                    inserted_order.push_back(record.id);
                    records.insert(record.id, record);
                    trim_transaction_replay_state(
                        max_entries,
                        order,
                        &mut inserted_order,
                        records,
                        replayed_transaction_ids,
                    );
                }
            }
            TransactionJournalEntry::Update { record } => {
                let id = record.id;
                if let Some(existing) = records.get_mut(&id) {
                    *existing = record;
                    transaction_locators.remove(&id);
                    annotation_mutated_record_ids.insert(id);
                } else if let Some(existing) = backfill_records.get_mut(&id) {
                    *existing = record;
                    transaction_locators.remove(&id);
                    annotation_mutated_record_ids.insert(id);
                }
            }
            TransactionJournalEntry::Delete { ids } => {
                if !ids.is_empty() {
                    *replayed_deletion = true;
                    had_delete = true;
                }
                // Keep the ids in `seen`: a duplicate insert in an overlapping
                // checkpoint or active journal must not resurrect a tombstone.
                // Defer pruning the order vectors to one O(N) pass at EOF so
                // many single-row deletes stay O(D + N) instead of O(D * N).
                for id in ids {
                    seen.insert(id);
                    records.remove(&id);
                    backfill_records.remove(&id);
                    replayed_transaction_ids.remove(&id);
                    transaction_locators.remove(&id);
                }
            }
            TransactionJournalEntry::Annotation {
                id,
                color_tag,
                user_note,
                annotation_revision,
                previous_annotation_revision: _,
                annotation_client_id,
                annotation_client_version,
                previous_color_tag,
                previous_user_note,
            } => {
                if let Some(record) = records
                    .get_mut(&id)
                    .or_else(|| backfill_records.get_mut(&id))
                {
                    if annotation_client_version_is_stale(
                        record,
                        annotation_client_id.as_deref(),
                        annotation_client_version,
                    ) {
                        continue;
                    }
                    // The row had this line and a later one before: a crash can
                    // leave the journal under two names, or beside the file that
                    // its rows are in. An equal number is no sign of that: an edit
                    // that nobody waited for leaves its line, not its number.
                    if annotation_revision.is_some_and(|it| it < record.annotation_revision) {
                        continue;
                    }
                    if skip_annotations_for.is_some_and(|ids| ids.contains(&id))
                        && !annotation_previous_values_match(
                            record,
                            previous_color_tag.as_ref(),
                            previous_user_note.as_ref(),
                        )
                    {
                        continue;
                    }
                    let has_annotation_patch = color_tag.is_some() || user_note.is_some();
                    apply_nullable_string_patch(&mut record.color_tag, color_tag);
                    apply_nullable_string_patch(&mut record.user_note, user_note);
                    if has_annotation_patch {
                        annotation_mutated_record_ids.insert(id);
                        record.annotation_revision = annotation_revision
                            .unwrap_or_else(|| record.annotation_revision.saturating_add(1).max(1));
                        if let (Some(client_id), Some(client_version)) =
                            (annotation_client_id, annotation_client_version)
                        {
                            if !client_id.is_empty() && client_version > 0 {
                                compact_annotation_client_versions_for_insert(
                                    &mut record.annotation_client_versions,
                                    &client_id,
                                );
                                record
                                    .annotation_client_versions
                                    .insert(client_id, client_version);
                            }
                        }
                    }
                }
            }
        }
        valid_prefix_len = offset;
    }
    if had_delete {
        order.retain(|id| records.contains_key(id));
        inserted_order.retain(|id| records.contains_key(id));
        backfill_order.retain(|id| backfill_records.contains_key(id));
    }
    if !inserted_order.is_empty() {
        let mut replayed_order = Vec::with_capacity(inserted_order.len() + order.len());
        replayed_order.extend(inserted_order.into_iter().rev());
        replayed_order.append(order);
        *order = replayed_order;
    }
    Ok(annotation_mutated_record_ids)
}

fn apply_transaction_journal_backfill(
    max_entries: usize,
    snapshot_record_ids: &HashSet<Uuid>,
    order: &mut Vec<Uuid>,
    records: &mut HashMap<Uuid, TransactionRecord>,
    replayed_transaction_ids: &mut HashSet<Uuid>,
    backfill_order: &mut VecDeque<Uuid>,
    backfill_records: &mut HashMap<Uuid, TransactionRecord>,
) {
    if max_entries == 0 || records.len() >= max_entries {
        return;
    }

    let mut replayed_backfill_order = Vec::new();
    while records.len() < max_entries {
        let Some(id) = backfill_order.pop_back() else {
            break;
        };
        let Some(record) = backfill_records.remove(&id) else {
            continue;
        };
        replayed_transaction_ids.insert(id);
        records.insert(id, record);
        replayed_backfill_order.push(id);
    }
    if replayed_backfill_order.is_empty() {
        return;
    }

    let snapshot_start = order
        .iter()
        .position(|id| snapshot_record_ids.contains(id))
        .unwrap_or(order.len());
    let mut replayed_order = Vec::with_capacity(order.len() + replayed_backfill_order.len());
    replayed_order.extend_from_slice(&order[..snapshot_start]);
    replayed_order.extend(replayed_backfill_order);
    replayed_order.extend_from_slice(&order[snapshot_start..]);
    *order = replayed_order;
}

fn trim_transaction_replay_state(
    max_entries: usize,
    order: &mut Vec<Uuid>,
    inserted_order: &mut VecDeque<Uuid>,
    records: &mut HashMap<Uuid, TransactionRecord>,
    replayed_transaction_ids: &mut HashSet<Uuid>,
) {
    while records.len() > max_entries {
        let evicted = order.pop().or_else(|| inserted_order.pop_front());
        let Some(evicted) = evicted else {
            break;
        };
        records.remove(&evicted);
        replayed_transaction_ids.remove(&evicted);
    }
}

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map(|index| index + 1)
        .unwrap_or(start);
    &bytes[start..end]
}

fn preserve_corrupt_transaction_journal(journal_path: &Path) {
    let Some(parent) = journal_path.parent() else {
        return;
    };
    let corrupt_path = parent.join(format!(".transactions.journal.corrupt-{}", Uuid::new_v4()));
    if let Err(error) = fs::copy(journal_path, &corrupt_path) {
        warn!(
            ?error,
            path = %journal_path.display(),
            corrupt_path = %corrupt_path.display(),
            "failed to preserve corrupt transaction journal"
        );
    }
}

fn repair_corrupt_transaction_journal_tail(journal_path: &Path, valid_prefix_len: u64) {
    preserve_corrupt_transaction_journal(journal_path);
    match fs::OpenOptions::new().write(true).open(journal_path) {
        Ok(file) => {
            if let Err(error) = file.set_len(valid_prefix_len).and_then(|_| file.sync_all()) {
                warn!(
                    ?error,
                    path = %journal_path.display(),
                    valid_prefix_len,
                    "failed to truncate corrupt transaction journal tail"
                );
                return;
            }
            if let Some(parent) = journal_path.parent() {
                if let Err(error) = sync_directory(parent, "transaction journal directory") {
                    warn!(
                        ?error,
                        path = %journal_path.display(),
                        "failed to sync repaired transaction journal directory"
                    );
                }
            }
        }
        Err(error) => warn!(
            ?error,
            path = %journal_path.display(),
            "failed to open corrupt transaction journal for repair"
        ),
    }
}

fn move_unreadable_transaction_journal_aside(journal_path: &Path) {
    let parent = journal_path.parent().unwrap_or_else(|| Path::new("."));
    let corrupt_path = parent.join(format!(".transactions.journal.corrupt-{}", Uuid::new_v4()));
    if let Err(error) = crate::platform::rename(journal_path, &corrupt_path) {
        warn!(
            ?error,
            source = %journal_path.display(),
            corrupt_path = %corrupt_path.display(),
            "failed to move unreadable transaction journal aside"
        );
    }
}

fn annotation_previous_values_match(
    record: &TransactionRecord,
    previous_color_tag: Option<&NullableStringPatch>,
    previous_user_note: Option<&NullableStringPatch>,
) -> bool {
    let (Some(previous_color_tag), Some(previous_user_note)) =
        (previous_color_tag, previous_user_note)
    else {
        return false;
    };
    nullable_string_patch_matches(&record.color_tag, previous_color_tag)
        && nullable_string_patch_matches(&record.user_note, previous_user_note)
}

fn annotation_client_version_is_stale(
    record: &TransactionRecord,
    client_id: Option<&str>,
    client_version: Option<u64>,
) -> bool {
    let (Some(client_id), Some(client_version)) = (client_id, client_version) else {
        return false;
    };
    if client_id.is_empty() || client_version == 0 {
        return false;
    }
    record
        .annotation_client_versions
        .get(client_id)
        .is_some_and(|seen_version| client_version <= *seen_version)
}

fn nullable_string_patch_matches(value: &Option<String>, patch: &NullableStringPatch) -> bool {
    match patch {
        NullableStringPatch::Set(expected) => value.as_deref() == Some(expected.as_str()),
        NullableStringPatch::Clear => value.is_none(),
    }
}

fn apply_nullable_string_patch(target: &mut Option<String>, patch: Option<NullableStringPatch>) {
    match patch {
        Some(NullableStringPatch::Set(value)) => *target = Some(value),
        Some(NullableStringPatch::Clear) => *target = None,
        None => {}
    }
}

fn discard_transaction_journal_checkpoint(storage_dir: &Path) -> Result<()> {
    let checkpoint_path =
        transaction_journal_checkpoint_path(&transaction_journal_path(storage_dir));
    match fs::remove_file(&checkpoint_path) {
        Ok(()) => {
            if let Some(parent) = checkpoint_path.parent() {
                sync_directory(parent, "transaction journal checkpoint directory")?;
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            sync_directory(storage_dir, "transaction journal checkpoint directory")
        }
        Err(error) => Err(error).with_context(|| {
            format!(
                "failed to remove transaction journal checkpoint {}",
                checkpoint_path.display()
            )
        }),
    }
}

fn compact_replayed_transaction_journal(storage_dir: &Path) -> Result<()> {
    discard_transaction_journal_checkpoint(storage_dir)?;
    let journal_path = transaction_journal_path(storage_dir);
    match create_private_file(&journal_path) {
        Ok(file) => {
            file.sync_all()
                .with_context(|| format!("failed to sync {}", journal_path.display()))?;
            if let Some(parent) = journal_path.parent() {
                sync_directory(parent, "transaction journal directory")?;
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| {
            format!(
                "failed to compact transaction journal {}",
                journal_path.display()
            )
        }),
    }
}

fn persist_session_snapshot(
    root_dir: &Path,
    metadata: &SessionMetadata,
    snapshot: &StoredSessionSnapshot,
) -> Result<()> {
    let storage_dir = session_dir(root_dir, metadata.id);
    create_private_session_dir(&storage_dir)?;
    write_json(&snapshot_path(&storage_dir), snapshot)
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    write_json_with_commit_status(path, value).map_err(|failure| failure.error)
}

/// The WebSocket records and the Fuzzer's attacks stand before the rest in a
/// `snapshot.json`, up to `end`.
struct SnapshotStart {
    websocket_revision: u64,
    fuzzer_revision: u64,
    end: u64,
    /// The file as it was then: its length, and when it was written.
    file: (u64, Option<u64>),
}

/// Writes `snapshot.json` with what is large in it first. While that is as in the
/// last save, a copy of the file, which shares its blocks where the disk can do
/// that, only gets a new end: hundreds of megabytes of frames were written again
/// by each full save. Any version reads the file, whatever the order in it.
fn write_snapshot(
    path: &Path,
    snapshot: &mut StoredSessionSnapshot,
    websocket_revision: u64,
    last: &std::sync::Mutex<Option<SnapshotStart>>,
) -> Result<()> {
    let websockets = std::mem::take(&mut snapshot.websockets);
    let attacks = std::mem::take(&mut snapshot.fuzzer_attacks);
    let rest = serde_json::to_vec_pretty(snapshot).context("failed to serialize JSON file")?;
    let written = |path: &Path| Some((fs::metadata(path).ok()?.len(), last_written(path)));
    // Taken: after a failure the next save writes it all.
    let start = last.lock().unwrap().take().filter(|start| {
        start.websocket_revision == websocket_revision
            && start.fuzzer_revision == snapshot.fuzzer_revision
            && written(path) == Some(start.file)
    });
    let mut end = 0;
    replace_file_finalizing(
        path,
        |tmp_path| {
            let copied = start.as_ref().and_then(|start| {
                let copied = copy_start(path, tmp_path, start);
                copied
                    .inspect_err(|error| warn!(?error, "failed to copy a session snapshot"))
                    .ok()
            });
            let mut file = match copied {
                Some(file) => file,
                None => {
                    let mut file = create_private_file(tmp_path)?;
                    let mut writer = save_writer(&mut file);
                    writer.write_all(b"{\n  \"websockets\": ")?;
                    serde_json::to_writer(&mut writer, &websockets)?;
                    writer.write_all(b",\n  \"fuzzer_attacks\": ")?;
                    serde_json::to_writer(&mut writer, &attacks)?;
                    writer.flush()?;
                    drop(writer);
                    file
                }
            };
            end = file.stream_position()?;
            // Without its opening brace.
            file.write_all(b",")?;
            file.write_all(&rest[1..])?;
            Ok(file)
        },
        finalize_json,
    )
    .map_err(|failure| failure.error)?;
    *last.lock().unwrap() = written(path).map(|file| SnapshotStart {
        websocket_revision,
        fuzzer_revision: snapshot.fuzzer_revision,
        end,
        file,
    });
    Ok(())
}

fn copy_start(path: &Path, tmp_path: &Path, start: &SnapshotStart) -> io::Result<fs::File> {
    let copied = fs::copy(path, tmp_path)?;
    if copied != start.file.0 {
        return Err(io::Error::other("the copy has another length"));
    }
    let mut file = fs::OpenOptions::new().write(true).open(tmp_path)?;
    file.set_len(start.end)?;
    file.seek(io::SeekFrom::End(0))?;
    Ok(file)
}

/// How much of a save goes to the disk at once. While another program syncs
/// files a write can take 10 ms whatever its size. In pieces of 8 KB a save of
/// 50,000 rows, and a start that makes one, took half a minute then.
const SAVED_AT_ONCE: usize = 1024 * 1024;

pub(crate) fn save_writer(file: &mut fs::File) -> BufWriter<impl Write + '_> {
    #[cfg(test)]
    let file = CountedWrites(file);
    BufWriter::with_capacity(SAVED_AT_ONCE, file)
}

#[cfg(test)]
thread_local! {
    static SAVE_WRITES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
struct CountedWrites<'a>(&'a mut fs::File);

#[cfg(test)]
impl Write for CountedWrites<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        SAVE_WRITES.set(SAVE_WRITES.get() + 1);
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

struct JsonWriteFailure {
    error: anyhow::Error,
    committed: bool,
}

fn write_json_with_commit_status(
    path: &Path,
    value: &impl Serialize,
) -> std::result::Result<(), JsonWriteFailure> {
    write_json_finalizing(path, value, finalize_json)
}

fn finalize_json(path: &Path) -> Result<()> {
    tighten_private_file(path).with_context(|| {
        format!(
            "failed to set private permissions on session JSON {}",
            path.display()
        )
    })?;
    if let Some(parent) = path.parent() {
        sync_directory(parent, "session JSON directory")?;
    }
    Ok(())
}

fn write_json_finalizing(
    path: &Path,
    value: &impl Serialize,
    finalize: impl FnOnce(&Path) -> Result<()>,
) -> std::result::Result<(), JsonWriteFailure> {
    let write = |tmp_path: &Path| {
        let mut file = create_private_file(tmp_path)?;
        let mut writer = save_writer(&mut file);
        serde_json::to_writer_pretty(&mut writer, value)
            .context("failed to serialize JSON file")?;
        writer.flush()?;
        drop(writer);
        Ok(file)
    };
    replace_file_finalizing(path, write, finalize)
}

/// Puts what `write` leaves at the path that it is given in place of `path`.
fn replace_file_finalizing(
    path: &Path,
    write: impl FnOnce(&Path) -> Result<fs::File>,
    finalize: impl FnOnce(&Path) -> Result<()>,
) -> std::result::Result<(), JsonWriteFailure> {
    let mut committed = false;
    let result = (|| -> Result<()> {
        if let Some(parent) = path.parent() {
            create_private_dir_all(parent).with_context(|| {
                format!("failed to create parent directory {}", parent.display())
            })?;
        }
        let tmp_path = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
        let mut tmp_guard = TempJsonFile::new(tmp_path.clone());
        {
            let file = write(&tmp_path)
                .with_context(|| format!("failed to write {}", tmp_path.display()))?;
            file.sync_all()
                .with_context(|| format!("failed to sync {}", tmp_path.display()))?;
        }
        crate::platform::rename(&tmp_path, path).with_context(|| {
            format!(
                "failed to rename {} to {}",
                tmp_path.display(),
                path.display()
            )
        })?;
        tmp_guard.commit();
        committed = true;
        finalize(path)
    })();
    result.map_err(|error| JsonWriteFailure { error, committed })
}

struct TempJsonFile {
    path: PathBuf,
    committed: bool,
}

impl TempJsonFile {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            committed: false,
        }
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for TempJsonFile {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn restored_annotation_rules_normalize_raw_before_snapshot_serialization() {
        for mode in [serde_json::Value::Null, false.into(), true.into()] {
            for legacy_enabled in [false, true] {
                let raw = serde_json::json!({
                    "match_replace_rules": [{"id": uuid::Uuid::new_v4(), "enabled": legacy_enabled,
                        "annotation_only_enabled": mode, "annotation_note": "literal", "annotation_color": "yellow",
                        "description": "", "scope": "response", "target": "body", "search": "flag",
                        "replace": "", "regex": false, "case_sensitive": true}],
                    "runtime": {"scope_patterns": ["example.com"]}
                });
                let restored: super::StoredSessionSnapshot = serde_json::from_value(raw).unwrap();
                let rule = &restored.match_replace_rules[0];
                let expected = if mode.is_null() {
                    legacy_enabled
                } else {
                    !legacy_enabled && mode == true
                };
                assert_eq!(rule.is_enabled(), expected);
                if !mode.is_null() && legacy_enabled {
                    assert_eq!(rule.annotation_only_enabled, Some(false));
                }
                assert_eq!(restored.runtime.scope_patterns, ["example.com"]);
                let reloaded: super::StoredSessionSnapshot =
                    serde_json::from_value(serde_json::to_value(&restored).unwrap()).unwrap();
                assert_eq!(reloaded.match_replace_rules[0].is_enabled(), expected);
                let overview = super::SessionOverview::new(Default::default(), &restored);
                assert_eq!(overview.replace_rule_count, usize::from(expected));
            }
        }
    }

    use std::collections::{HashMap, HashSet, VecDeque};

    use chrono::{DateTime, Duration as ChronoDuration, Utc};
    use uuid::Uuid;

    use super::SessionRegistry;
    use crate::{
        fuzzer::FuzzerAttackRecord,
        match_replace::{MatchReplaceRule, MatchReplaceScope, MatchReplaceTarget},
        model::{
            BodyEncoding, EditableRequest, HeaderRecord, MessageRecord, TransactionRecord,
            WebSocketFrameDirection, WebSocketFrameKind, WebSocketFrameRecord,
            WebSocketSessionRecord,
        },
        oast::OastProvider,
        runtime::RuntimeSettingsUpdate,
        scanner::{CustomRule, ScannerConfig, ScannerFinding, Severity, BUILTIN_RULES},
        sequence::{ExtractionRule, ExtractionSource, SequenceDefinition, SequenceStep},
        store::{
            transaction_journal_checkpoint_path, NullableStringPatch, TransactionJournalEntry,
        },
        workspace::{
            FuzzerWorkspaceState, ReplayHistoryEntryState, ReplayTabState, ReplayWorkspaceState,
            WorkspaceStateSnapshot,
        },
        ws_replay::WsReplayFrame,
    };

    #[tokio::test]
    async fn scheduled_state_writes_stay_bounded_behind_a_blocked_writer() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let references = std::sync::Arc::strong_count(&session);
        let writer = session.persist_lock.clone().lock_owned().await;
        let mut pending_references = Vec::new();
        for step in 0..4 {
            session
                .runtime
                .update(RuntimeSettingsUpdate {
                    scope_patterns: Some(vec![format!("step-{step}.example.com")]),
                    ..Default::default()
                })
                .await
                .unwrap();
            session.schedule_state_persist();
            // The writer lock is the barrier; this only advances the existing
            // debounce, not a disk-speed or scheduler-throughput assertion.
            tokio::time::sleep(
                super::STATE_PERSIST_DEBOUNCE + std::time::Duration::from_millis(50),
            )
            .await;
            pending_references.push(std::sync::Arc::strong_count(&session) - references);
        }
        drop(writer);
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let state = std::fs::read(super::state_path(session.storage_dir()))
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
                if state.is_some_and(|state| {
                    state["runtime"]["scope_patterns"] == serde_json::json!(["step-3.example.com"])
                }) && std::sync::Arc::strong_count(&session) == references
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the latest state did not persist after releasing the writer");
        drop(session);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
        assert!(
            pending_references.iter().all(|count| *count <= 2),
            "at most one writer and one coalesced pending task, not an accumulating queue: {pending_references:?}"
        );
    }

    #[tokio::test]
    async fn scheduled_state_write_keeps_changes_after_its_snapshot_was_captured() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let references = std::sync::Arc::strong_count(&session);
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                scope_patterns: Some(vec!["before.example.com".into()]),
                ..Default::default()
            })
            .await
            .unwrap();
        let (entered, resume) = session.pause_next_state_write();
        session.schedule_state_persist();
        tokio::time::timeout(std::time::Duration::from_secs(30), entered)
            .await
            .expect("the state-only writer did not reach its capture barrier")
            .unwrap();
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                scope_patterns: Some(vec!["late.example.com".into()]),
                ..Default::default()
            })
            .await
            .unwrap();
        session.schedule_state_persist();
        resume.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let state = std::fs::read(super::state_path(session.storage_dir()))
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
                if state.is_some_and(|state| {
                    state["runtime"]["scope_patterns"] == serde_json::json!(["late.example.com"])
                }) && std::sync::Arc::strong_count(&session) == references
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a state change during the prior write was not checkpointed");
        drop(session);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Runs a settings save with a state save waiting behind it for the persist
    /// lock, and gives back what state.json holds once both are done. The lock
    /// is held first so that the two wait in that order: the state save then
    /// takes the lock at the moment the settings file has been written.
    async fn state_written_with_a_state_save_waiting_behind(
        session: &std::sync::Arc<super::SessionContext>,
        settings_save: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> serde_json::Value {
        let held = session.persist_lock.clone().lock_owned().await;
        let settings_save = tokio::spawn(settings_save);
        tokio::task::yield_now().await;
        let state_save = tokio::spawn({
            let session = session.clone();
            async move { session.persist_state_only().await }
        });
        tokio::task::yield_now().await;
        drop(held);
        settings_save.await.unwrap();
        state_save.await.unwrap().unwrap();
        serde_json::from_slice(&std::fs::read(super::state_path(session.storage_dir())).unwrap())
            .unwrap()
    }

    #[tokio::test]
    async fn a_state_save_waiting_behind_a_retention_save_writes_the_new_policy() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let policy = crate::history_retention::HistoryRetentionPolicy::KeepNewest {
            max_entries: std::num::NonZeroU32::new(500).unwrap(),
        };
        let state = state_written_with_a_state_save_waiting_behind(&session, {
            let (session, policy) = (session.clone(), policy.clone());
            async move {
                session
                    .persist_history_retention_policy(policy, 7)
                    .await
                    .unwrap();
            }
        })
        .await;
        assert_eq!(
            state["runtime"]["http_history_retention"],
            serde_json::to_value(&policy).unwrap(),
            "the save that was answered as durable is not what the file holds"
        );
        assert_eq!(state["runtime"]["http_history_retention_revision"], 7);
        drop(session);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_state_save_waiting_behind_a_peer_address_save_writes_the_new_setting() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let state = state_written_with_a_state_save_waiting_behind(&session, {
            let session = session.clone();
            async move {
                session
                    .persist_upstream_peer_settings(true, Some(3))
                    .await
                    .unwrap();
            }
        })
        .await;
        assert_eq!(
            state["runtime"]["upstream_peer_capture_enabled"], true,
            "the save that was answered as durable is not what the file holds"
        );
        assert_eq!(state["runtime"]["upstream_peer_capture_revision"], 3);
        drop(session);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn scheduled_state_write_hands_off_to_a_new_caller_without_losing_its_change() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let references = std::sync::Arc::strong_count(&session);
        let (entered, resume) = session.pause_next_state_handoff();
        session.schedule_state_persist();
        tokio::time::timeout(std::time::Duration::from_secs(30), entered)
            .await
            .expect("the first writer did not release its scheduler ownership")
            .unwrap();
        assert!(!session
            .state_persist_scheduled
            .load(std::sync::atomic::Ordering::SeqCst));
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                scope_patterns: Some(vec!["handoff.example.com".into()]),
                ..Default::default()
            })
            .await
            .unwrap();
        session.schedule_state_persist();
        assert_eq!(std::sync::Arc::strong_count(&session) - references, 2);
        resume.send(()).unwrap();
        wait_scheduled_scope(&session, references, "handoff.example.com").await;
        drop(session);
        drop(registry);
        let (registry, session) = SessionRegistry::load_or_create(&root, 32, 32).unwrap();
        assert_eq!(
            session.runtime.snapshot().await.scope_patterns,
            vec!["handoff.example.com"]
        );
        drop(session);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn scheduled_state_write_releases_ownership_after_error_and_retries_a_later_change() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let references = std::sync::Arc::strong_count(&session);
        let path = super::state_path(session.storage_dir());
        // An owned fixture directory at the destination makes atomic rename
        // fail, without changing permissions or depending on disk capacity.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let (entered, resume) = session.pause_next_state_handoff();
        session.schedule_state_persist();
        tokio::time::timeout(std::time::Duration::from_secs(30), entered)
            .await
            .expect("the failed writer did not release its scheduler ownership")
            .unwrap();
        assert!(
            path.is_dir(),
            "the deliberately failing destination remains"
        );
        assert!(!session
            .state_persist_scheduled
            .load(std::sync::atomic::Ordering::SeqCst));
        resume.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while std::sync::Arc::strong_count(&session) != references {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("an unchanged failed write must not spin or retain a worker");
        std::fs::remove_dir(&path).unwrap();
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                scope_patterns: Some(vec!["retry.example.com".into()]),
                ..Default::default()
            })
            .await
            .unwrap();
        session.schedule_state_persist();
        wait_scheduled_scope(&session, references, "retry.example.com").await;
        drop(session);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    async fn wait_scheduled_scope(
        session: &std::sync::Arc<super::SessionContext>,
        references: usize,
        scope: &str,
    ) {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let state = std::fs::read(super::state_path(session.storage_dir()))
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
                if state.is_some_and(|state| {
                    state["runtime"]["scope_patterns"] == serde_json::json!([scope])
                }) && std::sync::Arc::strong_count(session) == references
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the latest scheduled state did not persist and release its worker");
    }

    #[tokio::test]
    async fn peer_capture_eligibility_matches_status_after_runtime_and_gate_changes() {
        // An in-memory read-only context avoids journal workers and storage I/O.
        let session = super::SessionContext::from_snapshot_read_only(
            super::default_session_metadata("peer eligibility"),
            std::env::temp_dir().join(format!("sniper-peer-eligibility-{}", Uuid::new_v4())),
            32,
            32,
            32,
            super::StoredSessionSnapshot {
                scanner_config: ScannerConfig {
                    enabled: false,
                    ..ScannerConfig::default()
                },
                ..super::StoredSessionSnapshot::default()
            },
        );
        assert!(!session.upstream_peer_capture_eligible().await);
        for enabled in [false, true] {
            for http_capture_enabled in [false, true] {
                for revision in [None, Some(0), Some(1), Some(u64::MAX - 1), Some(u64::MAX)] {
                    session
                        .runtime
                        .set_upstream_peer_capture_config(enabled, revision)
                        .await;
                    session
                        .runtime
                        .update(RuntimeSettingsUpdate {
                            http_capture_enabled: Some(http_capture_enabled),
                            ..RuntimeSettingsUpdate::default()
                        })
                        .await
                        .unwrap();
                    let full = session.runtime.snapshot().await;
                    for uncertain in [false, true] {
                        session.upstream_peer_settings.mark_uncertain(uncertain);
                        assert_eq!(
                            session.upstream_peer_capture_eligible().await,
                            crate::upstream_peer_settings::status(&full, uncertain)
                                .effective_enabled
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn saved_http_workspace_write_distinguishes_precommit_and_postrename_failures() {
        let root =
            std::env::temp_dir().join(format!("sniper-json-commit-status-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("workspace.json");
        std::fs::create_dir(&path).unwrap();
        let error = super::write_json_with_commit_status(&path, &serde_json::json!({"revision":1}))
            .err()
            .unwrap();
        assert!(!error.committed);
        assert!(path.is_dir());
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, b"{\"revision\":1}").unwrap();
        let error = super::write_json_finalizing(&path, &serde_json::json!({"revision":2}), |_| {
            anyhow::bail!("injected directory sync failure")
        })
        .err()
        .unwrap();
        assert!(error.committed);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap(),
            serde_json::json!({"revision":2})
        );
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn write_json_syncs_and_replaces_without_leaving_temp_files() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-write-json-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&data_dir).unwrap();
        let path = data_dir.join("snapshot.json");

        super::write_json(&path, &serde_json::json!({ "version": 1 })).unwrap();
        super::write_json(&path, &serde_json::json!({ "version": 2 })).unwrap();

        let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap())
            .expect("snapshot should be valid json");
        assert_eq!(saved["version"], 2);
        let temp_files = std::fs::read_dir(&data_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .count();
        assert_eq!(temp_files, 0);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn load_session_snapshot_migrates_legacy_workspace_fuzzer_attack_record() {
        let storage_dir = std::env::temp_dir().join(format!(
            "sniper-load-legacy-fuzzer-workspace-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&storage_dir).unwrap();
        let attack_id = Uuid::new_v4();
        super::write_json(
            &super::snapshot_path(&storage_dir),
            &serde_json::json!({
                "workspace": {
                    "fuzzer": {
                        "attack_record": {
                            "id": attack_id,
                            "started_at": "2026-01-01T00:00:00Z",
                            "completed_at": "2026-01-01T00:00:01Z",
                            "status": "completed",
                            "template": {
                                "scheme": "https",
                                "host": "fuzzer.example",
                                "method": "GET",
                                "path": "/",
                                "headers": [],
                                "body": "",
                                "body_encoding": "utf8",
                                "preview_truncated": false
                            },
                            "payload_count": 1,
                            "marker_count": 0,
                            "results": [],
                            "notes": []
                        }
                    }
                }
            }),
        )
        .unwrap();

        let loaded = super::load_session_snapshot(&storage_dir, 100, 100).unwrap();

        assert_eq!(loaded.workspace.fuzzer.attack_record_id, Some(attack_id));
        assert!(loaded.workspace.fuzzer.attack_record.is_none());

        let _ = std::fs::remove_dir_all(storage_dir);
    }

    #[test]
    fn load_session_snapshot_discards_oversized_workspace_only() {
        let storage_dir = std::env::temp_dir().join(format!(
            "sniper-load-oversized-workspace-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&storage_dir).unwrap();
        let request = MessageRecord {
            headers: vec![HeaderRecord {
                name: "Host".to_string(),
                value: "example.test".to_string(),
            }],
            body_preview: String::new(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 0,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: None,
            content_decoded: false,
        };
        let transaction = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "example.test".to_string(),
            "/kept".to_string(),
            Some(200),
            1,
            request,
            None,
            Vec::new(),
            None,
            None,
        );
        let snapshot = super::StoredSessionSnapshot {
            transactions: vec![transaction.clone()],
            workspace: WorkspaceStateSnapshot {
                fuzzer: FuzzerWorkspaceState {
                    target_request_authority: Some(
                        "x".repeat(crate::workspace::MAX_WORKSPACE_SERIALIZED_BYTES),
                    ),
                    ..FuzzerWorkspaceState::default()
                },
                ..WorkspaceStateSnapshot::default()
            },
            ..super::StoredSessionSnapshot::default()
        };
        super::write_json(&super::snapshot_path(&storage_dir), &snapshot).unwrap();

        let loaded = super::load_session_snapshot(&storage_dir, 100, 100).unwrap();

        assert_eq!(loaded.transactions.len(), 1);
        assert_eq!(loaded.transactions[0].id, transaction.id);
        assert!(loaded.workspace.fuzzer.target_request_authority.is_none());

        let _ = std::fs::remove_dir_all(storage_dir);
    }

    #[test]
    fn load_session_snapshot_takes_small_components_from_the_state_file() {
        // "state file is newer" is the normal case: a full persist writes
        // snapshot.json first, and persist_state_only writes only state.json.
        // "snapshot is newer" only happens after a build from before the split
        // wrote the whole document, and then the embedded copy has to win.
        for state_file_is_newer in [true, false] {
            let storage_dir =
                std::env::temp_dir().join(format!("sniper-state-file-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&storage_dir).unwrap();

            // write_json fsyncs and renames, so write order is mtime order.
            let write_snapshot = || {
                super::write_json(
                    &super::snapshot_path(&storage_dir),
                    &serde_json::json!({
                        "runtime": { "scope_patterns": ["from-snapshot"] },
                        "transactions": [],
                        "transaction_event_sequence": 42,
                    }),
                )
                .unwrap()
            };
            let write_state = || {
                super::write_json(
                    &super::state_path(&storage_dir),
                    &serde_json::json!({
                        "runtime": { "scope_patterns": ["from-state-file"] },
                        "transaction_event_sequence": 0,
                    }),
                )
                .unwrap()
            };
            if state_file_is_newer {
                write_snapshot();
                write_state();
            } else {
                write_state();
                write_snapshot();
            }

            let loaded = super::load_session_snapshot(&storage_dir, 32, 32).unwrap();
            let expected = if state_file_is_newer {
                "from-state-file"
            } else {
                "from-snapshot"
            };
            assert_eq!(
                loaded.runtime.scope_patterns,
                vec![expected.to_string()],
                "state file newer = {state_file_is_newer}"
            );
            // The big journal-backed sections always come from snapshot.json,
            // never from the state file's empty placeholders.
            assert_eq!(loaded.transaction_event_sequence, 42);

            let _ = std::fs::remove_dir_all(storage_dir);
        }
    }

    #[test]
    fn split_on_line_boundaries_never_cuts_a_record_in_half() {
        // The parallel parse hands each thread a slice of the file. If a boundary
        // landed mid-line, that record would be dropped by one thread and produce
        // a parse error in the other — silently losing captured traffic.
        let bytes = b"aaaa\nbb\ncccccccccc\nd\n\nee\n";
        for parts in 1..=9 {
            let chunks = super::split_on_line_boundaries(bytes, parts);
            assert_eq!(
                chunks.concat(),
                bytes.to_vec(),
                "parts = {parts}: chunks must cover the input exactly once"
            );
            for chunk in &chunks {
                assert!(
                    chunk.is_empty() || chunk.ends_with(b"\n"),
                    "parts = {parts}: every chunk must end on a line boundary"
                );
            }
        }
    }

    #[test]
    fn stale_transaction_metadata_is_ignored_rather_than_trusted() {
        // The metadata file describes bodies by byte offset. If it is allowed to
        // describe a transactions file it was not written against, every offset is
        // wrong and reads return other requests' traffic. It must be checked, not
        // trusted.
        let storage_dir =
            std::env::temp_dir().join(format!("sniper-stale-meta-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&storage_dir).unwrap();
        let make = |path: &str, body: &str| {
            TransactionRecord::http(
                Utc::now(),
                "GET".to_string(),
                "https".to_string(),
                "meta.example:443".to_string(),
                path.to_string(),
                Some(200),
                1,
                MessageRecord {
                    headers: vec![],
                    body_preview: body.to_string(),
                    body_encoding: BodyEncoding::Utf8,
                    body_size: body.len(),
                    decoded_body_size: None,
                    preview_truncated: false,
                    content_type: None,
                    content_decoded: false,
                },
                None,
                vec![],
                None,
                None,
            )
        };

        // A write produces both files, and the metadata is used.
        let first = make("/first", "one");
        super::write_transactions_file_for_test(&storage_dir, &[first.clone()]).unwrap();
        let entries: Vec<_> = super::read_transactions_file_for_test(&storage_dir)
            .unwrap()
            .into_iter()
            .map(|(record, locator)| (record, locator))
            .collect();
        super::write_transactions_meta(
            &storage_dir,
            std::fs::metadata(super::transactions_path(&storage_dir))
                .unwrap()
                .len(),
            &entries,
        )
        .unwrap();
        let from_meta = super::read_transactions_meta(&storage_dir).unwrap();
        assert_eq!(from_meta.len(), 1);
        assert_eq!(from_meta[0].0.path, "/first");

        // Rewriting the transactions file without refreshing the metadata must make
        // the metadata unusable, not silently wrong.
        super::write_transactions_file_for_test(
            &storage_dir,
            &[make("/second", &"y".repeat(500)), first],
        )
        .unwrap();
        std::fs::write(
            super::transactions_meta_path(&storage_dir),
            std::fs::read(super::transactions_meta_path(&storage_dir)).unwrap(),
        )
        .unwrap();
        assert!(
            super::read_transactions_meta(&storage_dir).is_none(),
            "metadata written against a different file must be rejected"
        );

        let _ = std::fs::remove_dir_all(storage_dir);
    }

    #[test]
    fn transaction_locators_point_at_the_right_line_across_parallel_chunks() {
        // Each record is read back by seeking to its recorded offset, so an offset
        // that is off by one line silently returns someone else's traffic. The
        // parallel path hands each thread a slice, and its locators must still be
        // absolute within the whole file.
        let storage_dir =
            std::env::temp_dir().join(format!("sniper-locators-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&storage_dir).unwrap();
        let records: Vec<_> = (0..600)
            .map(|i| {
                TransactionRecord::http(
                    Utc::now(),
                    "GET".to_string(),
                    "https".to_string(),
                    "locators.example:443".to_string(),
                    format!("/record-{i}"),
                    Some(200),
                    1,
                    MessageRecord {
                        headers: vec![],
                        // Vary the length so lines are not uniform.
                        body_preview: "x".repeat(i * 80),
                        body_encoding: BodyEncoding::Utf8,
                        body_size: i * 80,
                        decoded_body_size: None,
                        preview_truncated: false,
                        content_type: None,
                        content_decoded: false,
                    },
                    None,
                    vec![],
                    None,
                    None,
                )
            })
            .collect();
        super::write_transactions_file(&super::transactions_path(&storage_dir), &records).unwrap();

        // Must exceed PARALLEL_TRANSACTION_PARSE_MIN_BYTES so the chunked path runs.
        let file_len = std::fs::metadata(super::transactions_path(&storage_dir))
            .unwrap()
            .len() as usize;
        assert!(
            file_len > super::PARALLEL_TRANSACTION_PARSE_MIN_BYTES,
            "fixture must be big enough to take the parallel path, was {file_len} bytes"
        );

        let located = super::read_transactions_file(&storage_dir).unwrap();
        assert_eq!(located.len(), records.len());
        for (index, (record, locator)) in located.iter().enumerate() {
            assert_eq!(record.path, format!("/record-{index}"));
            let reread = super::read_transaction_at(&storage_dir, *locator)
                .unwrap_or_else(|| panic!("record {index} did not read back at its locator"));
            assert_eq!(reread.id, record.id);
            assert_eq!(reread.path, record.path);
            assert_eq!(reread.request.body_preview, record.request.body_preview);
        }

        let _ = std::fs::remove_dir_all(storage_dir);
    }

    #[test]
    fn transactions_round_trip_through_their_own_file_and_fall_back_to_the_snapshot() {
        let storage_dir =
            std::env::temp_dir().join(format!("sniper-transactions-file-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&storage_dir).unwrap();
        let record = |path: &str| {
            TransactionRecord::http(
                Utc::now(),
                "GET".to_string(),
                "https".to_string(),
                "records.example:443".to_string(),
                path.to_string(),
                Some(200),
                1,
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
                None,
                vec![],
                None,
                None,
            )
        };

        // A session written before the move keeps its records in snapshot.json.
        let legacy = record("/legacy");
        super::write_json(
            &super::snapshot_path(&storage_dir),
            &serde_json::json!({ "transactions": [legacy] }),
        )
        .unwrap();
        assert!(super::read_transactions_file(&storage_dir).is_none());
        let loaded = super::load_session_snapshot(&storage_dir, 32, 32).unwrap();
        assert_eq!(loaded.transactions.len(), 1);
        assert_eq!(loaded.transactions[0].path, "/legacy");

        // Once the file exists it is authoritative, and survives a round trip.
        let moved: Vec<_> = (0..3).map(|i| record(&format!("/moved-{i}"))).collect();
        super::write_transactions_file(&super::transactions_path(&storage_dir), &moved).unwrap();
        let loaded = super::load_session_snapshot(&storage_dir, 32, 32).unwrap();
        let paths: Vec<_> = loaded
            .transactions
            .iter()
            .map(|record| record.path.clone())
            .collect();
        assert_eq!(paths, vec!["/moved-0", "/moved-1", "/moved-2"]);

        let _ = std::fs::remove_dir_all(storage_dir);
    }

    #[test]
    fn journal_replay_bytes_counts_every_journal_a_load_replays() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-journal-replay-bytes-{}",
            uuid::Uuid::new_v4()
        ));
        let (_registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let journal = super::transaction_journal_path(active.storage_dir());
        let checkpoint = transaction_journal_checkpoint_path(&journal);

        // Both files are replayed on load, so both count toward the compaction
        // threshold — a checkpoint holds rotated entries until a snapshot write
        // discards it, so counting only the active file understates the load cost.
        std::fs::write(&journal, vec![b'a'; 300]).unwrap();
        assert_eq!(active.journal_replay_bytes(), 300);
        std::fs::write(&checkpoint, vec![b'b'; 45]).unwrap();
        assert_eq!(active.journal_replay_bytes(), 345);
        std::fs::remove_file(&journal).unwrap();
        assert_eq!(active.journal_replay_bytes(), 45);
        // WebSocket frames are replayed too, and the same full save empties
        // their journal.
        std::fs::write(
            super::websocket_journal_path(active.storage_dir()),
            vec![b'c'; 7],
        )
        .unwrap();
        assert_eq!(active.journal_replay_bytes(), 52);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn load_session_snapshot_prefers_the_workspace_file_but_not_over_a_newer_snapshot_copy() {
        for (workspace_file_revision, snapshot_revision, expected_tab) in [
            (7u64, 3u64, "from-workspace-file"),
            (7, 7, "from-workspace-file"),
            // An older build writes the workspace only into snapshot.json, so
            // after a downgrade and back the embedded copy can be the newer one.
            (3, 7, "from-snapshot-copy"),
        ] {
            let storage_dir = std::env::temp_dir().join(format!(
                "sniper-workspace-precedence-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&storage_dir).unwrap();
            let tab = |id: &str| {
                serde_json::json!({
                    "replay": { "tabs": [{ "id": id, "sequence": 1 }], "active_tab_id": id }
                })
            };

            let mut snapshot_workspace = tab("from-snapshot-copy");
            snapshot_workspace["revision"] = snapshot_revision.into();
            super::write_json(
                &super::snapshot_path(&storage_dir),
                &serde_json::json!({ "workspace": snapshot_workspace }),
            )
            .unwrap();

            let mut file_workspace = tab("from-workspace-file");
            file_workspace["revision"] = workspace_file_revision.into();
            super::write_json(&super::workspace_path(&storage_dir), &file_workspace).unwrap();

            let loaded = super::load_session_snapshot(&storage_dir, 32, 32).unwrap();
            assert_eq!(
                loaded.workspace.replay.active_tab_id.as_deref(),
                Some(expected_tab),
                "workspace file revision {workspace_file_revision} vs snapshot revision {snapshot_revision}"
            );

            let _ = std::fs::remove_dir_all(storage_dir);
        }
    }

    fn workspace_with_tab(revision: u64, id: &str) -> serde_json::Value {
        serde_json::json!({
            "revision": revision,
            "replay": {"tabs": [{"id": id, "sequence": 1, "pinned": true}], "active_tab_id": id, "tab_sequence": 1}
        })
    }

    /// `state.json` as it stands, with whether a Replay tab is in it.
    fn stored_state(session: &super::SessionContext) -> (serde_json::Value, bool) {
        let bytes = std::fs::read(super::state_path(session.storage_dir())).unwrap();
        let state: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let has_tab = state["workspace"]["replay"]["tabs"]
            .as_array()
            .is_some_and(|tabs| !tabs.is_empty());
        (state, has_tab)
    }

    /// Replay's tabs hold whole answers, and every switch of Intercept, every
    /// held request and every finding wrote them all again.
    #[tokio::test]
    async fn state_saves_leave_the_workspace_to_its_own_file() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let workspace = serde_json::from_value(workspace_with_tab(0, "kept")).unwrap();
        session
            .replace_workspace_snapshot_checked_and_persist(workspace)
            .await
            .unwrap();

        session.persist_state_only().await.unwrap();
        assert!(!stored_state(&session).1, "a small save");
        let metadata = session.persist_state_mutation_locked().await.unwrap();
        assert!(!stored_state(&session).1, "a settings change");
        assert_eq!(
            metadata.overview.pinned_replay_count, 1,
            "the list still counts it"
        );
        session.persist().await.unwrap();
        assert!(!stored_state(&session).1, "a full save");

        // One more copy than the file itself, for the day that it is damaged.
        let id = session.id();
        let dir = session.storage_dir().to_path_buf();
        drop(session);
        for damaged in [false, true] {
            if damaged {
                std::fs::write(super::workspace_path(&dir), b"{incomplete").unwrap();
            }
            let loaded = registry
                .load_context(id)
                .unwrap()
                .workspace
                .snapshot()
                .await;
            assert_eq!(loaded.replay.tabs.len(), 1, "damaged: {damaged}");
            assert_eq!(loaded.replay.tabs[0].id, "kept", "damaged: {damaged}");
        }
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A session of an older build has no workspace.json before its first edit,
    /// and after a downgrade it has an old one. Then the copy in state.json may
    /// be the only one of the newest.
    #[tokio::test]
    async fn workspace_recovery_keeps_the_copy_in_state_until_its_file_is_as_new() {
        for file_revision in [None, Some(3), Some(8)] {
            let (root, registry, session) = snapshot_correction_fixture().await;
            let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
            drop(session);
            let _ = std::fs::remove_file(super::workspace_path(&dir));
            if let Some(revision) = file_revision {
                let file: crate::workspace::WorkspaceStateSnapshot =
                    serde_json::from_value(workspace_with_tab(revision, "file")).unwrap();
                super::write_json(&super::workspace_path(&dir), &file).unwrap();
            }
            for (path, revision, tab) in [
                (super::snapshot_path(&dir), 5, "snapshot"),
                (super::state_path(&dir), 7, "state"),
            ] {
                let bytes = std::fs::read(&path).unwrap_or(b"{}".to_vec());
                let mut stored: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                stored["workspace"] = workspace_with_tab(revision, tab);
                super::write_json(&path, &stored).unwrap();
            }

            let expected = if file_revision == Some(8) {
                "file"
            } else {
                "state"
            };
            for start in 0..2 {
                let session = registry.load_context(id).unwrap();
                let tabs = session.workspace.snapshot().await.replay.tabs;
                assert_eq!(
                    tabs[0].id, expected,
                    "file {file_revision:?}, start {start}"
                );
                session.persist_state_only().await.unwrap();
                session.persist_state_mutation_locked().await.unwrap();
                assert_eq!(stored_state(&session).1, file_revision != Some(8));
            }
            drop(registry);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    /// What `state.json` leaves out reads as an empty workspace of revision 0,
    /// and so may a copy with tabs in it: older builds counted no revisions.
    #[test]
    fn workspace_recovery_does_not_take_what_state_leaves_out_for_an_empty_workspace() {
        for snapshot_revision in [0, 6] {
            let dir =
                std::env::temp_dir().join(format!("sniper-workspace-left-out-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            super::write_json(
                &super::snapshot_path(&dir),
                &serde_json::json!({"workspace": workspace_with_tab(snapshot_revision, "kept")}),
            )
            .unwrap();
            super::write_json(
                &super::state_path(&dir),
                &super::StoredSessionSnapshot::default(),
            )
            .unwrap();
            std::fs::write(super::workspace_path(&dir), b"{incomplete").unwrap();
            for loaded in [
                super::load_session_snapshot_read_only(&dir, 32, 32).unwrap(),
                super::load_session_snapshot(&dir, 32, 32).unwrap(),
                super::load_session_snapshot(&dir, 32, 32).unwrap(),
            ] {
                assert_eq!(loaded.workspace.revision, snapshot_revision);
                assert_eq!(
                    loaded.workspace.replay.active_tab_id.as_deref(),
                    Some("kept"),
                    "revision {snapshot_revision}"
                );
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn workspace_recovery_uses_the_newest_valid_copy_without_changing_read_only_files() {
        for (state_revision, file_revision, expected) in
            [(3, 4, "snapshot"), (8, 9, "state"), (8, 8, "state")]
        {
            let dir =
                std::env::temp_dir().join(format!("sniper-workspace-recovery-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let workspace = |revision: u64, id: &str| {
                serde_json::json!({
                    "revision": revision,
                    "replay": { "tabs": [{ "id": id, "sequence": 1 }], "active_tab_id": id }
                })
            };
            super::write_json(
                &super::snapshot_path(&dir),
                &serde_json::json!({
                    "workspace": workspace(6, "snapshot"), "transaction_event_sequence": 42
                }),
            )
            .unwrap();
            super::write_json(
                &super::state_path(&dir),
                &serde_json::json!({
                    "workspace": workspace(state_revision, "state")
                }),
            )
            .unwrap();
            let path = super::workspace_path(&dir);
            let mut invalid = workspace(file_revision, "file");
            invalid["replay"]["active_tab_id"] = "missing".into();
            super::write_json(&path, &invalid).unwrap();
            let original = std::fs::read(&path).unwrap();
            let before = quarantine_fixture_tree(&dir);
            let read_only = super::load_session_snapshot_read_only(&dir, 32, 32).unwrap();
            assert_eq!(quarantine_fixture_tree(&dir), before);
            for restored in [
                read_only,
                super::load_session_snapshot(&dir, 32, 32).unwrap(),
                super::load_session_snapshot(&dir, 32, 32).unwrap(),
            ] {
                assert_eq!(
                    restored.workspace.replay.active_tab_id.as_deref(),
                    Some(expected)
                );
                assert_eq!(restored.workspace.revision, state_revision.max(6));
                assert_eq!(restored.transaction_event_sequence, 42);
            }
            if file_revision >= state_revision.max(6) {
                let backups: Vec<_> = std::fs::read_dir(&dir)
                    .unwrap()
                    .flatten()
                    .filter(|entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with(".workspace.corrupt-")
                    })
                    .collect();
                assert_eq!(backups.len(), 1);
                assert_eq!(std::fs::read(backups[0].path()).unwrap(), original);
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    fn attack(second: u32, results: usize) -> FuzzerAttackRecord {
        let results: Vec<_> = (0..results)
            .map(|index| serde_json::json!({ "index": index, "payload": format!("p{index}") }))
            .collect();
        serde_json::from_value(serde_json::json!({
            "id": Uuid::from_u128(second.into()),
            "started_at": format!("2026-01-01T00:00:{second:02}Z"),
            "completed_at": "2026-01-01T00:01:00Z",
            "status": "completed",
            "template": {
                "scheme": "https", "host": "example.com", "method": "GET", "path": "/$payload$"
            },
            "results": results
        }))
        .unwrap()
    }

    fn attacks_of(attacks: &[FuzzerAttackRecord]) -> Vec<(u128, usize)> {
        let of = |attack: &FuzzerAttackRecord| (attack.id.as_u128(), attack.results.len());
        attacks.iter().map(of).collect()
    }

    // Each setting and each line of the Logger wrote the results of every
    // attack again: 30 MB in a session that had fuzzed a lot.
    #[tokio::test]
    async fn a_small_change_does_not_write_the_fuzzers_results_again() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let dir = session.storage_dir().to_path_buf();
        session.persist_state_only().await.unwrap();
        assert!(!super::fuzzer_path(&dir).exists(), "no attack, no file");
        session.fuzzer.insert(attack(1, 2_000)).await;
        session.persist_state_only().await.unwrap();
        let state_bytes = || std::fs::metadata(super::state_path(&dir)).unwrap().len();
        assert!(state_bytes() < 20_000, "{} bytes", state_bytes());

        // A write would put another file in place of this one.
        let mark = |path: &std::path::Path| {
            let mut text = std::fs::read_to_string(path).unwrap();
            text.push_str(" \n ");
            std::fs::write(path, &text).unwrap();
            text
        };
        let fuzzer = super::fuzzer_path(&dir);
        let marked = mark(&fuzzer);
        session
            .event_log
            .push(crate::event_log::EventLevel::Info, "test", "a line", "")
            .await;
        session.persist_state_only().await.unwrap();
        session.persist_state_mutation_locked().await.unwrap();
        assert_eq!(std::fs::read_to_string(&fuzzer).unwrap(), marked);
        assert!(state_bytes() < 20_000);

        // What changed is written, and a load has it all.
        session.fuzzer.insert(attack(2, 3)).await;
        session.persist_state_only().await.unwrap();
        assert_ne!(std::fs::read_to_string(&fuzzer).unwrap(), marked);
        let expected = [(2, 3), (1, 2_000)];
        for loaded in [
            super::load_session_snapshot_read_only(&dir, 32, 32).unwrap(),
            super::load_session_snapshot(&dir, 32, 32).unwrap(),
        ] {
            assert_eq!(attacks_of(&loaded.fuzzer_attacks), expected);
        }
        drop((session, registry));

        // After a restart it is still not written without a change.
        let (registry, session) = SessionRegistry::load_or_create(&root, 32, 32).unwrap();
        let marked = mark(&fuzzer);
        session.persist_state_only().await.unwrap();
        assert_eq!(std::fs::read_to_string(&fuzzer).unwrap(), marked);
        assert_eq!(attacks_of(&session.fuzzer.snapshot(None).await), expected);
        drop((session, registry));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Whatever file an attack is in alone, a load has it: an older version
    /// writes its own to `state.json`, and a save can end between two files.
    #[test]
    fn no_attack_of_the_fuzzer_is_lost_between_the_files() {
        let file = |revision: u64, attacks: &[FuzzerAttackRecord]| serde_json::json!({ "revision": revision, "attacks": attacks });
        let state =
            |attacks: &[FuzzerAttackRecord]| serde_json::json!({ "fuzzer_attacks": attacks });
        let cut = Some(serde_json::Value::Null);
        for (name, fuzzer, in_state, in_snapshot, expected, revision) in [
            // As 0.5.1 left it, and before the first save by this version.
            (
                "no file",
                None,
                vec![attack(1, 9)],
                vec![attack(1, 5)],
                vec![(1, 9)],
                1,
            ),
            // Ended after fuzzer.json, before state.json.
            (
                "both have it",
                Some(file(4, &[attack(1, 9)])),
                vec![attack(1, 5)],
                vec![attack(1, 5)],
                vec![(1, 9)],
                4,
            ),
            // An older version ran attack 2 and saved the session.
            (
                "an older version ran one",
                Some(file(4, &[attack(3, 9), attack(1, 9)])),
                vec![attack(2, 7)],
                vec![attack(2, 7)],
                vec![(3, 9), (2, 7), (1, 9)],
                5,
            ),
            ("damaged", cut, vec![], vec![attack(1, 5)], vec![(1, 5)], 1),
        ] {
            let dir = std::env::temp_dir().join(format!("sniper-fuzzer-file-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            super::write_json(&super::snapshot_path(&dir), &state(&in_snapshot)).unwrap();
            if let Some(fuzzer) = fuzzer {
                super::write_json(&super::fuzzer_path(&dir), &fuzzer).unwrap();
                if fuzzer.is_null() {
                    std::fs::write(super::fuzzer_path(&dir), b"{ \"revision\": 1, \"att").unwrap();
                }
            }
            super::write_json(&super::state_path(&dir), &state(&in_state)).unwrap();
            let before = quarantine_fixture_tree(&dir);
            let loaded = super::load_session_snapshot_read_only(&dir, 32, 32).unwrap();
            assert_eq!(attacks_of(&loaded.fuzzer_attacks), expected, "{name}");
            assert_eq!(quarantine_fixture_tree(&dir), before, "{name}");
            let loaded = super::load_session_snapshot(&dir, 32, 32).unwrap();
            assert_eq!(attacks_of(&loaded.fuzzer_attacks), expected, "{name}");
            assert_eq!(loaded.fuzzer_revision, revision, "{name}");
            // The next save has them in the one file, wherever they were.
            super::write_state(&dir, loaded).unwrap();
            let saved: super::StoredFuzzerAttacks =
                serde_json::from_slice(&std::fs::read(super::fuzzer_path(&dir)).unwrap()).unwrap();
            assert_eq!(attacks_of(&saved.attacks), expected, "{name}");
            let loaded = super::load_session_snapshot(&dir, 32, 32).unwrap();
            assert_eq!(attacks_of(&loaded.fuzzer_attacks), expected, "{name}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn workspace_recovery_does_not_let_invalid_state_hide_other_copies() {
        let dir = std::env::temp_dir().join(format!("sniper-workspace-state-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        super::write_json(
            &super::snapshot_path(&dir),
            &serde_json::json!({
                "workspace": {"revision": 5, "replay": {"tabs": [{"id": "retained"}]}}
            }),
        )
        .unwrap();
        super::write_json(
            &super::state_path(&dir),
            &serde_json::json!({
                "workspace": {"revision": 7, "replay": {"active_tab_id": "absent"}}
            }),
        )
        .unwrap();
        let loaded = super::load_session_snapshot(&dir, 32, 32).unwrap();
        assert_eq!(loaded.workspace.revision, 5);
        assert_eq!(loaded.workspace.replay.tabs[0].id, "retained");
        // A deliberate close at a later revision must not resurrect the tab.
        super::write_json(
            &super::workspace_path(&dir),
            &serde_json::json!({
                "revision": 6, "replay": {"tabs": [], "tab_sequence": 1}
            }),
        )
        .unwrap();
        let loaded = super::load_session_snapshot(&dir, 32, 32).unwrap();
        assert_eq!(loaded.workspace.revision, 6);
        assert!(loaded.workspace.replay.tabs.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn workspace_recovery_does_not_treat_io_errors_as_missing_files() {
        for name in [super::STATE_FILE, super::WORKSPACE_FILE, super::FUZZER_FILE] {
            let dir = std::env::temp_dir().join(format!("sniper-workspace-io-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            // Make metadata/read fail reliably even under an elevated test account.
            std::os::unix::fs::symlink(name, dir.join(name)).unwrap();
            let before = quarantine_fixture_tree(&dir);
            assert!(super::load_session_snapshot_read_only(&dir, 32, 32).is_err());
            assert!(super::load_session_snapshot(&dir, 32, 32).is_err());
            assert_eq!(quarantine_fixture_tree(&dir), before);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn workspace_recovery_stops_if_the_original_cannot_be_preserved() {
        let dir = std::env::temp_dir().join(format!("sniper-workspace-backup-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = super::workspace_path(&dir);
        std::fs::write(&path, b"{incomplete").unwrap();
        let before = quarantine_fixture_tree(&dir);
        // A nonexistent parent in the backup name makes rename fail without
        // relying on platform-specific file permissions or a global fault hook.
        let result = super::read_session_json::<WorkspaceStateSnapshot>(
            &path,
            "missing/workspace",
            super::SessionSnapshotLoadMode::Writable,
        );
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("failed to preserve"));
        assert_eq!(quarantine_fixture_tree(&dir), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn load_session_snapshot_discards_malformed_workspace_only() {
        let storage_dir = std::env::temp_dir().join(format!(
            "sniper-load-malformed-workspace-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&storage_dir).unwrap();
        let request = MessageRecord {
            headers: vec![HeaderRecord {
                name: "Host".to_string(),
                value: "example.test".to_string(),
            }],
            body_preview: String::new(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 0,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: None,
            content_decoded: false,
        };
        let transaction = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "example.test".to_string(),
            "/kept".to_string(),
            Some(200),
            1,
            request,
            None,
            Vec::new(),
            None,
            None,
        );
        let transaction_id = transaction.id;
        super::write_json(
            &super::snapshot_path(&storage_dir),
            &serde_json::json!({
                "transactions": [transaction],
                "workspace": {
                    "replay": {
                        "tabs": [{
                            "type": "websocket",
                            "ws_selected_frame_index": -1
                        }]
                    }
                }
            }),
        )
        .unwrap();

        let loaded = super::load_session_snapshot(&storage_dir, 100, 100).unwrap();

        assert_eq!(loaded.transactions.len(), 1);
        assert_eq!(loaded.transactions[0].id, transaction_id);
        assert!(loaded.workspace.replay.tabs.is_empty());
        assert!(super::snapshot_path(&storage_dir).exists());

        let _ = std::fs::remove_dir_all(storage_dir);
    }

    #[test]
    fn load_session_snapshot_discards_semantically_invalid_workspace_only() {
        let storage_dir = std::env::temp_dir().join(format!(
            "sniper-load-invalid-workspace-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&storage_dir).unwrap();
        let request = MessageRecord {
            headers: vec![HeaderRecord {
                name: "Host".to_string(),
                value: "example.test".to_string(),
            }],
            body_preview: String::new(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 0,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: None,
            content_decoded: false,
        };
        let transaction = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "example.test".to_string(),
            "/kept".to_string(),
            Some(200),
            1,
            request,
            None,
            Vec::new(),
            None,
            None,
        );
        let transaction_id = transaction.id;
        let snapshot = super::StoredSessionSnapshot {
            transactions: vec![transaction],
            workspace: WorkspaceStateSnapshot {
                replay: ReplayWorkspaceState {
                    active_tab_id: Some("bad-tab".to_string()),
                    tabs: vec![ReplayTabState {
                        id: "bad-tab".to_string(),
                        sequence: 1,
                        base_request: Some(EditableRequest {
                            scheme: "https".to_string(),
                            host: "bad.example".to_string(),
                            method: "GET".to_string(),
                            path: "/".to_string(),
                            headers: Vec::new(),
                            body: "!!! not base64 !!!".to_string(),
                            body_encoding: BodyEncoding::Base64,
                            preview_truncated: false,
                        }),
                        ..ReplayTabState::default()
                    }],
                    ..ReplayWorkspaceState::default()
                },
                ..WorkspaceStateSnapshot::default()
            },
            ..super::StoredSessionSnapshot::default()
        };
        super::write_json(&super::snapshot_path(&storage_dir), &snapshot).unwrap();

        let loaded = super::load_session_snapshot(&storage_dir, 100, 100).unwrap();

        assert_eq!(loaded.transactions.len(), 1);
        assert_eq!(loaded.transactions[0].id, transaction_id);
        assert!(loaded.workspace.replay.tabs.is_empty());
        assert!(loaded.workspace.replay.active_tab_id.is_none());
        assert!(super::snapshot_path(&storage_dir).exists());

        let _ = std::fs::remove_dir_all(storage_dir);
    }

    #[test]
    fn restored_open_websockets_are_marked_closed_after_restart() {
        let started_at = Utc::now() - ChronoDuration::seconds(5);
        let mut records = vec![WebSocketSessionRecord {
            id: Uuid::new_v4(),
            sequence: 0,
            started_at,
            closed_at: None,
            duration_ms: None,
            scheme: "wss".to_string(),
            host: "example.test".to_string(),
            path: "/ws".to_string(),
            status: Some(101),
            request: MessageRecord::from_headers_and_body(&http::HeaderMap::new(), &[], 1024),
            response: None,
            frames: Vec::new(),
            notes: Vec::new(),
        }];
        assert!(super::close_restored_open_websockets(&mut records));

        let restored = &records[0];
        assert!(restored.closed_at.is_some());
        assert!(restored
            .notes
            .iter()
            .any(|note| note.contains("restarted before this WebSocket session was closed")));
    }

    // Sniper can be started again days after it was killed.
    #[test]
    fn a_websocket_that_a_restart_closed_ended_with_its_last_frame() {
        let started_at = Utc::now() - ChronoDuration::days(1);
        let frame = |seconds: i64| {
            serde_json::json!({
                "captured_at": started_at + ChronoDuration::seconds(seconds),
                "direction": "server_to_client", "kind": "text",
            })
        };
        let open = |frames: serde_json::Value| {
            serde_json::from_value::<WebSocketSessionRecord>(serde_json::json!({
                "id": Uuid::new_v4(), "started_at": started_at, "closed_at": null,
                "duration_ms": null, "scheme": "wss", "host": "example.com",
                "path": "/ws", "status": 101, "response": null, "frames": frames, "notes": [],
                "request": MessageRecord::from_headers_and_body(&http::HeaderMap::new(), &[], 1024),
            }))
            .unwrap()
        };
        let mut records = [
            open(serde_json::json!([frame(1), frame(6)])),
            open(serde_json::json!([])),
        ];
        assert!(super::close_restored_open_websockets(&mut records));
        let [spoke, silent] = records;
        let end = started_at + ChronoDuration::seconds(6);
        assert_eq!(
            (spoke.closed_at, spoke.duration_ms),
            (Some(end), Some(6_000))
        );
        assert_eq!(
            (silent.closed_at, silent.duration_ms),
            (Some(started_at), None)
        );
        assert!(!super::close_restored_open_websockets(&mut [spoke, silent]));
    }

    #[tokio::test]
    async fn load_context_persists_restored_websocket_close_marker() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-websocket-close-repair-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let websocket_id = Uuid::new_v4();
        let snapshot = super::StoredSessionSnapshot {
            websockets: vec![WebSocketSessionRecord {
                id: websocket_id,
                sequence: 0,
                started_at: Utc::now() - ChronoDuration::seconds(5),
                closed_at: None,
                duration_ms: None,
                scheme: "wss".to_string(),
                host: "example.test".to_string(),
                path: "/ws".to_string(),
                status: Some(101),
                request: MessageRecord::from_headers_and_body(&http::HeaderMap::new(), &[], 1024),
                response: None,
                frames: Vec::new(),
                notes: Vec::new(),
            }],
            ..Default::default()
        };
        super::write_json(&super::snapshot_path(&storage_dir), &snapshot).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.websockets.get(websocket_id).await.unwrap();
        assert!(restored.closed_at.is_some());

        let disk_snapshot: super::StoredSessionSnapshot =
            serde_json::from_slice(&std::fs::read(super::snapshot_path(&storage_dir)).unwrap())
                .unwrap();
        assert!(disk_snapshot.websockets[0].closed_at.is_some());
        assert_eq!(disk_snapshot.websockets[0].notes.len(), 1);

        let reloaded = registry.load_context(active.id()).unwrap();
        let restored_again = reloaded.websockets.get(websocket_id).await.unwrap();
        assert_eq!(restored_again.notes.len(), 1);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn load_context_recovers_websocket_capture_from_journal() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-websocket-journal-recovery-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let websocket_id = Uuid::new_v4();

        active
            .open_websocket_capture(WebSocketSessionRecord {
                id: websocket_id,
                sequence: 0,
                started_at: Utc::now() - ChronoDuration::seconds(1),
                closed_at: None,
                duration_ms: None,
                scheme: "wss".to_string(),
                host: "journal-ws.example.test".to_string(),
                path: "/socket".to_string(),
                status: Some(101),
                request: MessageRecord::from_headers_and_body(&http::HeaderMap::new(), &[], 1024),
                response: None,
                frames: Vec::new(),
                notes: Vec::new(),
            })
            .await
            .unwrap();
        active
            .append_websocket_capture_frames(
                websocket_id,
                vec![WebSocketFrameRecord {
                    index: 0,
                    captured_at: Utc::now(),
                    direction: WebSocketFrameDirection::ClientToServer,
                    kind: WebSocketFrameKind::Text,
                    body_preview: "hello".to_string(),
                    body_encoding: BodyEncoding::Utf8,
                    body_size: 5,
                    preview_truncated: false,
                }],
            )
            .await
            .unwrap();

        let journal_path = super::websocket_journal_path(&storage_dir);
        assert!(std::fs::metadata(&journal_path).unwrap().len() > 0);

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.websockets.get(websocket_id).await.unwrap();

        assert_eq!(restored.host, "journal-ws.example.test");
        assert_eq!(restored.frames.len(), 1);
        assert_eq!(restored.frames[0].body_preview, "hello");
        assert!(restored.closed_at.is_some());
        assert!(restored
            .notes
            .iter()
            .any(|note| note.contains("restarted before this WebSocket session was closed")));
        assert_eq!(std::fs::metadata(&journal_path).unwrap().len(), 0);

        let disk_snapshot: super::StoredSessionSnapshot =
            serde_json::from_slice(&std::fs::read(super::snapshot_path(&storage_dir)).unwrap())
                .unwrap();
        assert_eq!(disk_snapshot.websockets.len(), 1);
        assert_eq!(disk_snapshot.websockets[0].frames.len(), 1);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    // The disk was full for a moment. The writer stopped for good then, and
    // until a restart no WebSocket was recorded, in memory or on disk.
    #[tokio::test]
    async fn websocket_capture_goes_on_after_a_full_disk() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-websocket-full-disk-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let journal = super::websocket_journal_path(active.storage_dir());
        let frame = |index: usize| WebSocketFrameRecord {
            index,
            captured_at: Utc::now(),
            direction: WebSocketFrameDirection::ClientToServer,
            kind: WebSocketFrameKind::Text,
            body_preview: format!("frame-{index}"),
            body_encoding: BodyEncoding::Utf8,
            body_size: 7,
            preview_truncated: false,
        };
        let id = Uuid::new_v4();
        let full_disks = || crate::store::FULL_DISKS.lock().unwrap();

        full_disks().push(journal.clone());
        // Not journaled, which the caller has to know, but recorded.
        assert!(active
            .open_websocket_capture(WebSocketSessionRecord {
                id,
                sequence: 0,
                started_at: Utc::now(),
                closed_at: None,
                duration_ms: None,
                scheme: "wss".to_string(),
                host: "example.com".to_string(),
                path: "/socket".to_string(),
                status: Some(101),
                request: MessageRecord::from_headers_and_body(&http::HeaderMap::new(), &[], 1024),
                response: None,
                frames: Vec::new(),
                notes: Vec::new(),
            })
            .await
            .is_err());
        assert!(active
            .append_websocket_capture_frames(id, vec![frame(0)])
            .await
            .is_err());
        full_disks().retain(|full| *full != journal);
        assert!(active
            .append_websocket_capture_frames(id, vec![frame(1)])
            .await
            .unwrap());
        assert!(active
            .close_websocket_capture(id, Utc::now(), 1, None)
            .await
            .unwrap());

        let live = active.websockets.get(id).await.unwrap();
        assert_eq!(live.frames.len(), 2);
        assert!(live.closed_at.is_some());
        active.persist().await.unwrap();
        assert_eq!(std::fs::metadata(&journal).unwrap().len(), 0);
        let saved = registry.load_context(active.id()).unwrap();
        let saved = saved.websockets.get(id).await.unwrap();
        assert_eq!(saved.frames.len(), 2);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn websocket_capture_does_not_journal_missing_parent_deltas() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-websocket-orphan-write-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let websocket_id = Uuid::new_v4();

        let appended = active
            .append_websocket_capture_frames(
                websocket_id,
                vec![WebSocketFrameRecord {
                    index: 0,
                    captured_at: Utc::now(),
                    direction: WebSocketFrameDirection::ClientToServer,
                    kind: WebSocketFrameKind::Text,
                    body_preview: "late".to_string(),
                    body_encoding: BodyEncoding::Utf8,
                    body_size: 4,
                    preview_truncated: false,
                }],
            )
            .await
            .unwrap();
        let closed = active
            .close_websocket_capture(websocket_id, Utc::now(), 1, Some("late close".to_string()))
            .await
            .unwrap();

        assert!(!appended);
        assert!(!closed);
        let journal_path = super::websocket_journal_path(&storage_dir);
        let journal_len = std::fs::metadata(&journal_path)
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        assert_eq!(journal_len, 0);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn load_context_preserves_websocket_journal_with_missing_parent_delta() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-websocket-orphan-replay-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let websocket_id = Uuid::new_v4();
        let journal = super::encode_websocket_journal_line(&super::WebSocketJournalEntry::Frame {
            id: websocket_id,
            frame: WebSocketFrameRecord {
                index: 0,
                captured_at: Utc::now(),
                direction: WebSocketFrameDirection::ServerToClient,
                kind: WebSocketFrameKind::Text,
                body_preview: "orphan".to_string(),
                body_encoding: BodyEncoding::Utf8,
                body_size: 6,
                preview_truncated: false,
            },
        })
        .unwrap();
        let journal_path = super::websocket_journal_path(&storage_dir);
        std::fs::write(&journal_path, &journal).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();

        assert!(loaded.websockets.get(websocket_id).await.is_none());
        assert_eq!(std::fs::read(&journal_path).unwrap(), journal);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn load_context_repairs_websocket_count_with_preserved_orphan_journal() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-websocket-mixed-orphan-replay-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let websocket_id = Uuid::new_v4();
        let orphan_id = Uuid::new_v4();
        let open = super::encode_websocket_journal_line(&super::WebSocketJournalEntry::Open {
            record: WebSocketSessionRecord {
                id: websocket_id,
                sequence: 0,
                started_at: Utc::now() - ChronoDuration::seconds(1),
                closed_at: None,
                duration_ms: None,
                scheme: "wss".to_string(),
                host: "valid.example.test".to_string(),
                path: "/socket".to_string(),
                status: Some(101),
                request: MessageRecord::from_headers_and_body(&http::HeaderMap::new(), &[], 1024),
                response: None,
                frames: Vec::new(),
                notes: Vec::new(),
            },
        })
        .unwrap();
        let orphan = super::encode_websocket_journal_line(&super::WebSocketJournalEntry::Frame {
            id: orphan_id,
            frame: WebSocketFrameRecord {
                index: 0,
                captured_at: Utc::now(),
                direction: WebSocketFrameDirection::ServerToClient,
                kind: WebSocketFrameKind::Text,
                body_preview: "orphan".to_string(),
                body_encoding: BodyEncoding::Utf8,
                body_size: 6,
                preview_truncated: false,
            },
        })
        .unwrap();
        let journal_path = super::websocket_journal_path(&storage_dir);
        let mut journal = open.clone();
        journal.extend_from_slice(&orphan);
        std::fs::write(&journal_path, &journal).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.websockets.get(websocket_id).await.unwrap();
        assert_eq!(restored.host, "valid.example.test");
        assert_eq!(std::fs::read(&journal_path).unwrap(), journal);
        let summary = registry
            .summaries()
            .into_iter()
            .find(|summary| summary.id == active.id())
            .unwrap();
        assert_eq!(summary.websocket_count, 1);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    // `history get --session-id` and search read a session without activating
    // it; its store must read bodies back from disk like an active one.
    #[tokio::test]
    async fn a_session_read_without_activation_serves_its_bodies() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-read-only-bodies-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let empty = MessageRecord::from_headers_and_body(&http::HeaderMap::new(), &[], 1024);
        let answer =
            MessageRecord::from_headers_and_body(&http::HeaderMap::new(), b"retained body", 1024);
        let record = TransactionRecord::http(
            Utc::now(),
            "GET".into(),
            "https".into(),
            "example.com".into(),
            "/page".into(),
            Some(200),
            1,
            empty,
            Some(answer),
            Vec::new(),
            None,
            None,
        );
        let id = record.id;
        active.store.insert(record).await;
        active.persist().await.unwrap();

        let read = registry.load_context_read_only(active.id()).unwrap();
        let loaded = read.store.get(id).await.unwrap();
        assert_eq!(
            loaded.response.as_ref().unwrap().body_preview,
            "retained body"
        );

        // A capture that lands in it is persisted at once; the older row keeps
        // its body rather than being written back without one.
        let mut later = loaded.clone();
        later.id = Uuid::new_v4();
        read.store.insert(later).await;
        read.persist().await.unwrap();
        let reloaded = registry.load_context(active.id()).unwrap();
        let kept = reloaded.store.get(id).await.unwrap();
        assert_eq!(kept.response.unwrap().body_preview, "retained body");

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn load_context_read_only_does_not_create_transaction_journal() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-read-only-no-journal-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, _active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let inactive = registry
            .create_session(Some("Inactive".to_string()))
            .unwrap();
        let storage_dir = super::session_dir(&data_dir.join(super::SESSIONS_DIR), inactive.id);
        let journal_path = super::transaction_journal_path(&storage_dir);
        assert!(!journal_path.exists());

        let loaded = registry.load_context_read_only(inactive.id).unwrap();

        assert_eq!(loaded.id(), inactive.id);
        assert!(!journal_path.exists());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn load_context_read_only_does_not_repair_corrupt_session_files() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-read-only-no-repair-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, _active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let inactive = registry
            .create_session(Some("Inactive".to_string()))
            .unwrap();
        let storage_dir = super::session_dir(&data_dir.join(super::SESSIONS_DIR), inactive.id);
        let snapshot_path = super::snapshot_path(&storage_dir);
        let journal_path = super::transaction_journal_path(&storage_dir);
        let corrupt_snapshot = b"{not-json";
        let corrupt_journal = b"{\"type\":\"insert\"}\n{not-json}\n";
        std::fs::write(&snapshot_path, corrupt_snapshot).unwrap();
        std::fs::write(&journal_path, corrupt_journal).unwrap();

        let loaded = registry.load_context_read_only(inactive.id).unwrap();

        assert_eq!(loaded.id(), inactive.id);
        assert_eq!(std::fs::read(&snapshot_path).unwrap(), corrupt_snapshot);
        assert_eq!(std::fs::read(&journal_path).unwrap(), corrupt_journal);
        let has_repair_artifact = std::fs::read_dir(&storage_dir).unwrap().any(|entry| {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            name.starts_with(".snapshot.corrupt-")
                || name.starts_with(".transactions.journal.corrupt-")
        });
        assert!(!has_repair_artifact);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn a_full_save_keeps_every_frame_a_websocket_holds() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-websocket-persist-cap-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 2_000).unwrap();
        let websocket_id = Uuid::new_v4();
        let total_frames = 1_507;
        let frames = (0..total_frames)
            .map(|index| WebSocketFrameRecord {
                index,
                captured_at: Utc::now(),
                direction: WebSocketFrameDirection::ClientToServer,
                kind: WebSocketFrameKind::Binary,
                body_preview: "AAECAwQFBgcICQ==".to_string(),
                body_encoding: BodyEncoding::Base64,
                body_size: 10,
                preview_truncated: false,
            })
            .collect::<Vec<_>>();

        active
            .websockets
            .open(WebSocketSessionRecord {
                id: websocket_id,
                sequence: 0,
                started_at: Utc::now(),
                closed_at: Some(Utc::now()),
                duration_ms: Some(1),
                scheme: "wss".to_string(),
                host: "socket.example.test".to_string(),
                path: "/stream".to_string(),
                status: Some(101),
                request: MessageRecord::from_headers_and_body(&http::HeaderMap::new(), &[], 1024),
                response: None,
                frames,
                notes: Vec::new(),
            })
            .await;
        assert_eq!(
            active
                .websockets
                .get(websocket_id)
                .await
                .unwrap()
                .frames
                .len(),
            total_frames
        );

        active.persist().await.unwrap();
        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.websockets.get(websocket_id).await.unwrap();

        assert_eq!(restored.frames.len(), total_frames);
        assert_eq!(restored.frames[0].index, 0);
        let summary = restored.summary();
        assert_eq!(summary.frame_count, total_frames);
        assert_eq!(summary.retained_frame_count, total_frames);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn websocket_journal_replay_does_not_repeat_or_reorder_what_was_saved() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-websocket-journal-tail-order-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 2_000).unwrap();
        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let websocket_id = Uuid::new_v4();
        let total_frames = 1_507;
        let frames = (0..total_frames)
            .map(|index| WebSocketFrameRecord {
                index,
                captured_at: Utc::now(),
                direction: WebSocketFrameDirection::ClientToServer,
                kind: WebSocketFrameKind::Binary,
                body_preview: "AAECAwQFBgcICQ==".to_string(),
                body_encoding: BodyEncoding::Base64,
                body_size: 10,
                preview_truncated: false,
            })
            .collect::<Vec<_>>();
        let tail_start = 507;
        let snapshot_record = WebSocketSessionRecord {
            id: websocket_id,
            sequence: 0,
            started_at: Utc::now(),
            closed_at: Some(Utc::now()),
            duration_ms: Some(1),
            scheme: "wss".to_string(),
            host: "socket.example.test".to_string(),
            path: "/stream".to_string(),
            status: Some(101),
            request: MessageRecord::from_headers_and_body(&http::HeaderMap::new(), &[], 1024),
            response: None,
            frames: frames[tail_start..].to_vec(),
            notes: Vec::new(),
        };
        super::write_json(
            &super::snapshot_path(&storage_dir),
            &super::StoredSessionSnapshot {
                websockets: vec![snapshot_record.clone()],
                ..Default::default()
            },
        )
        .unwrap();

        let mut journal =
            super::encode_websocket_journal_line(&super::WebSocketJournalEntry::Open {
                record: WebSocketSessionRecord {
                    frames: Vec::new(),
                    ..snapshot_record
                },
            })
            .unwrap();
        for frame in frames {
            journal.extend(
                super::encode_websocket_journal_line(&super::WebSocketJournalEntry::Frame {
                    id: websocket_id,
                    frame,
                })
                .unwrap(),
            );
        }
        std::fs::write(super::websocket_journal_path(&storage_dir), journal).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.websockets.get(websocket_id).await.unwrap();

        assert_eq!(restored.frames.len(), 1_000);
        assert_eq!(restored.frames[0].index, tail_start);
        assert_eq!(restored.frames.last().unwrap().index, total_frames - 1);
        assert!(restored
            .frames
            .windows(2)
            .all(|frames| frames[0].index < frames[1].index));
        assert_eq!(
            std::fs::metadata(super::websocket_journal_path(&storage_dir))
                .unwrap()
                .len(),
            0
        );

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[cfg(unix)]
    #[test]
    fn write_json_creates_private_file_and_parent_directory() {
        use std::os::unix::fs::PermissionsExt as _;

        let data_dir = std::env::temp_dir()
            .join(format!(
                "sniper-write-json-private-{}",
                uuid::Uuid::new_v4()
            ))
            .join("session");
        let path = data_dir.join("snapshot.json");

        super::write_json(&path, &serde_json::json!({ "version": 1 })).unwrap();

        let dir_mode = std::fs::metadata(&data_dir).unwrap().permissions().mode() & 0o777;
        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);

        let _ = std::fs::remove_dir_all(data_dir.parent().unwrap());
    }

    #[tokio::test]
    async fn registry_persists_created_session_and_active_context() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-session-test-{}", uuid::Uuid::new_v4()));
        let (registry, _active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let created = registry.create_session(Some("Review".to_string())).unwrap();
        let active = registry.activate_session(created.id).unwrap();
        let loaded = registry.load_context(active.id).unwrap();

        assert_eq!(loaded.summary(true).name, "Review");
        assert!(registry
            .summaries()
            .iter()
            .any(|session| session.id == created.id));
    }

    #[test]
    fn session_creation_name_validates_trimmed_utf8_bytes() {
        let now = DateTime::parse_from_rfc3339("2026-10-10T12:34:56Z")
            .unwrap()
            .with_timezone(&Utc);
        for name in ["x".repeat(256), "é".repeat(128), "😀".repeat(64)] {
            for raw in [name.clone(), format!(" \t\u{2003}{name}\n ")] {
                super::validate_session_creation_name(Some(&raw)).unwrap();
                assert_eq!(
                    super::normalize_session_name(Some(&raw), now).unwrap(),
                    name
                );
            }
        }
        for name in ["x".repeat(257), "é".repeat(129), "😀".repeat(65)] {
            for raw in [name.clone(), format!(" \t\u{2003}{name}\n ")] {
                let error = super::validate_session_creation_name(Some(&raw)).unwrap_err();
                assert_eq!(error.to_string(), "session name cannot exceed 256 bytes");
                assert!(super::normalize_session_name(Some(&raw), now).is_err());
            }
        }
    }

    #[test]
    fn session_creation_name_preserves_defaults_and_embedded_controls() {
        let now = DateTime::parse_from_rfc3339("2026-10-10T12:34:56Z")
            .unwrap()
            .with_timezone(&Utc);
        let long_blank = " \t\n\u{2003}".repeat(100);
        // The hour of the person, as in the Created column of the same row.
        let local = now.with_timezone(&chrono::Local);
        let expected = local.format("Session %Y-%m-%d %H:%M").to_string();
        for name in [
            None,
            Some(""),
            Some(" \t\n\u{2003}"),
            Some(long_blank.as_str()),
        ] {
            super::validate_session_creation_name(name).unwrap();
            assert_eq!(super::normalize_session_name(name, now).unwrap(), expected);
        }
        for name in ["a\nb", "a\0b", "Review"] {
            let raw = format!(" \u{2003}{name}\t ");
            super::validate_session_creation_name(Some(&raw)).unwrap();
            assert_eq!(
                super::normalize_session_name(Some(&raw), now).unwrap(),
                name
            );
        }
    }

    #[tokio::test]
    async fn registry_rejects_oversized_session_names() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-session-name-cap-{}", uuid::Uuid::new_v4()));
        let (registry, _active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let error = registry
            .create_session(Some("x".repeat(super::MAX_SESSION_NAME_BYTES + 1)))
            .unwrap_err();
        assert!(error.to_string().contains("session name"));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn registry_rename_finalization_failure_keeps_visible_metadata_coherent() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-rename-finalize-{}", Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let stale = registry.create_session(Some("Before".to_owned())).unwrap();
        let storage = registry.session_storage_path(stale.id).unwrap();
        registry.fail_next_rename(super::SessionRenameFault::AfterReplacement);
        assert!(registry
            .rename_session(stale.id, "After")
            .unwrap_err()
            .to_string()
            .contains("finalization"));
        let disk: super::SessionRegistrySnapshot =
            serde_json::from_slice(&std::fs::read(&registry.registry_path).unwrap()).unwrap();
        assert_eq!(
            disk.sessions
                .iter()
                .find(|s| s.id == stale.id)
                .unwrap()
                .name,
            "After"
        );
        assert_eq!(
            registry
                .summaries()
                .iter()
                .find(|s| s.id == stale.id)
                .unwrap()
                .name,
            "After"
        );
        registry.update_metadata(stale.clone()).unwrap();
        drop(active);
        drop(registry);
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let summary = registry
            .summaries()
            .into_iter()
            .find(|s| s.id == stale.id)
            .unwrap();
        assert_eq!(summary.name, "After");
        assert_eq!(summary.created_at, stale.created_at);
        assert_eq!(registry.session_storage_path(stale.id).unwrap(), storage);
        drop(active);
        drop(registry);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[tokio::test]
    async fn registry_same_name_rename_retries_persistence_after_finalization_failure() {
        let data_dir = std::env::temp_dir().join(format!("sniper-rename-retry-{}", Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        registry.fail_next_rename(super::SessionRenameFault::AfterReplacement);
        assert!(registry.rename_session(active.id(), "After").is_err());
        let updated_at = registry.summaries()[0].updated_at;
        registry.fail_next_rename(super::SessionRenameFault::BeforeReplacement);
        assert!(registry
            .rename_session(active.id(), "After")
            .unwrap_err()
            .to_string()
            .contains("before replacement"));
        assert_eq!(registry.summaries()[0].name, "After");
        assert_eq!(registry.summaries()[0].updated_at, updated_at);
        let metadata = registry.rename_session(active.id(), "After").unwrap();
        assert_eq!(metadata.updated_at, updated_at);
        drop(active);
        drop(registry);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[tokio::test]
    async fn registry_rename_session_preserves_storage_and_survives_restart() {
        let data_dir = std::env::temp_dir().join(format!("sniper-rename-{}", Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let before = registry.create_session(Some("Before".to_owned())).unwrap();
        let storage = registry.session_storage_path(before.id).unwrap();
        let snapshot = std::fs::read(storage.join("snapshot.json")).unwrap();

        let renamed = registry
            .rename_session(before.id, "  Review / ../ example.com  ")
            .unwrap();
        assert_eq!(renamed.name, "Review / ../ example.com");
        assert_eq!(renamed.id, before.id);
        assert_eq!(renamed.created_at, before.created_at);
        assert_eq!(renamed.last_opened_at, before.last_opened_at);
        assert!(renamed.updated_at >= before.updated_at);
        assert_eq!(registry.active_session_id(), active.id());
        assert_eq!(registry.session_storage_path(before.id).unwrap(), storage);
        assert_eq!(
            std::fs::read(storage.join("snapshot.json")).unwrap(),
            snapshot
        );
        assert_eq!(std::fs::read_dir(&registry.root_dir).unwrap().count(), 3);
        let unchanged = registry.rename_session(before.id, &renamed.name).unwrap();
        assert_eq!(unchanged.updated_at, renamed.updated_at);
        drop(active);
        drop(registry);

        let (reloaded, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let summary = reloaded
            .summaries()
            .into_iter()
            .find(|session| session.id == before.id)
            .unwrap();
        assert_eq!(summary.name, renamed.name);
        assert_eq!(summary.created_at, before.created_at);
        assert_eq!(summary.last_opened_at, before.last_opened_at);
        assert_eq!(summary.updated_at, renamed.updated_at);
        assert!(!summary.active);
        assert_eq!(reloaded.session_storage_path(before.id).unwrap(), storage);
        drop(active);
        drop(reloaded);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn registry_rename_session_validates_trimmed_utf8_names() {
        let data_dir = std::env::temp_dir().join(format!("sniper-rename-name-{}", Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let before = serde_json::to_value(registry.summaries()).unwrap();
        for name in [
            "",
            " \t\n ",
            "embedded\nnewline",
            "nul\0byte",
            "tab\there",
            "del\u{7f}",
        ] {
            let error = registry.rename_session(active.id(), name).unwrap_err();
            assert!(error.to_string().contains("session name"));
        }
        for name in [
            "x".repeat(super::MAX_SESSION_NAME_BYTES + 1),
            "é".repeat(129),
        ] {
            let error = registry.rename_session(active.id(), &name).unwrap_err();
            assert!(error.to_string().contains("256 bytes"));
        }
        assert_eq!(serde_json::to_value(registry.summaries()).unwrap(), before);
        let boundary = "é".repeat(128);
        assert_eq!(
            registry
                .rename_session(active.id(), &format!("  {boundary}  "))
                .unwrap()
                .name,
            boundary
        );
        let error = registry
            .rename_session(Uuid::new_v4(), "Missing")
            .unwrap_err();
        assert!(error.to_string().contains("was not found"));
        drop(active);
        drop(registry);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn registry_views_agree_on_order_identity_and_groups() {
        let dir = std::env::temp_dir().join(format!("sniper-session-views-{}", Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&dir, 32, 32).unwrap();
        let a = registry.create_session(Some("A".into())).unwrap();
        let b = registry.create_session(Some("B".into())).unwrap();
        registry.set_session_group(a.id, Some("Team")).unwrap();
        {
            let mut data = registry.inner.write().unwrap();
            let now = Utc::now();
            for row in &mut data.sessions {
                row.last_opened_at = if row.id == active.id() {
                    now - ChronoDuration::days(1)
                } else {
                    now
                };
            }
        }
        let listings = registry.listings();
        let summaries = registry.summaries();
        let activity = registry.activity_rows();
        let expected = [a.id, b.id, active.id()];
        assert_eq!(listings.len(), expected.len());
        assert_eq!(summaries.len(), expected.len());
        assert_eq!(activity.len(), expected.len());
        for (i, id) in expected.into_iter().enumerate() {
            let summary = registry.summary(id).unwrap();
            assert_eq!(summary.id, id);
            assert_eq!(summary.active, id == active.id());
            let value = serde_json::to_value(&summary).unwrap();
            assert_eq!(serde_json::to_value(&summaries[i]).unwrap(), value);
            assert_eq!(serde_json::to_value(&listings[i].summary).unwrap(), value);
            assert_eq!(activity[i].id, id);
            assert_eq!(activity[i].active, summary.active);
            assert_eq!(activity[i].name, summary.name);
            assert_eq!(activity[i].group, listings[i].group);
        }
        assert_eq!(activity[0].group.as_deref(), Some("Team"));
        assert!(registry.summary(Uuid::new_v4()).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    // Who made a session and the group it is in belong to the registry, as
    // its name does. A save of the session carries its own copy of the
    // record, taken before either was set, and must not put that back.
    #[tokio::test]
    async fn a_session_keeps_who_made_it_and_its_group() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-session-group-{}", Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let made = registry
            .create_session_as(
                Some("agent".into()),
                Some("Claude".into()),
                Some(" acme ".into()),
            )
            .unwrap();
        assert_eq!(made.created_by.as_deref(), Some("Claude"));
        assert_eq!(made.group.as_deref(), Some("acme"));
        let plain = registry.create_session(Some("mine".into())).unwrap();
        assert_eq!(
            (plain.created_by.clone(), plain.group.clone()),
            (None, None)
        );

        registry.set_session_group(plain.id, Some("acme")).unwrap();
        let mut stale = made.clone();
        stale.group = None;
        stale.created_by = None;
        stale.request_count = 7;
        registry.update_metadata(stale).unwrap();
        let listed = |registry: &SessionRegistry, id: Uuid| {
            registry
                .listings()
                .into_iter()
                .find(|listing| listing.summary.id == id)
                .unwrap()
        };
        let agent = listed(&registry, made.id);
        assert_eq!(agent.summary.request_count, 7);
        assert_eq!(agent.created_by.as_deref(), Some("Claude"));
        assert_eq!(agent.group.as_deref(), Some("acme"));
        assert_eq!(listed(&registry, plain.id).group.as_deref(), Some("acme"));

        // A group is renamed for all its sessions at once, and ends with no name.
        assert_eq!(
            registry.rename_session_group("acme", Some("beta")).unwrap(),
            2
        );
        assert_eq!(listed(&registry, plain.id).group.as_deref(), Some("beta"));
        assert!(registry
            .rename_session_group("acme", Some("beta"))
            .unwrap_err()
            .to_string()
            .contains("was not found"));
        assert!(registry.rename_session_group("beta", Some("a\nb")).is_err());
        assert_eq!(
            registry.rename_session_group("beta", Some("acme")).unwrap(),
            2
        );

        // A blank name takes the session out of its group, and so does the one
        // that the list has for no group.
        for none in ["  ", " default "] {
            registry.set_session_group(plain.id, Some("acme")).unwrap();
            registry.set_session_group(plain.id, Some(none)).unwrap();
            assert_eq!(listed(&registry, plain.id).group, None, "{none:?}");
        }
        assert!(registry.set_session_group(made.id, Some("a\nb")).is_err());
        assert!(registry
            .set_session_group(
                made.id,
                Some(&"g".repeat(super::MAX_SESSION_NAME_BYTES + 1))
            )
            .is_err());
        assert!(registry
            .set_session_group(Uuid::new_v4(), Some("acme"))
            .unwrap_err()
            .to_string()
            .contains("was not found"));
        drop(active);
        drop(registry);

        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let agent = listed(&registry, made.id);
        assert_eq!(agent.created_by.as_deref(), Some("Claude"));
        assert_eq!(agent.group.as_deref(), Some("acme"));
        // A session with neither says neither, where a client reads the list.
        let plain = serde_json::to_value(listed(&registry, plain.id)).unwrap();
        assert!(plain.get("group").is_none() && plain.get("created_by").is_none());
        drop(active);
        drop(registry);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn registry_rename_session_failed_write_keeps_live_and_saved_metadata() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-rename-failure-{}", Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let before = serde_json::to_value(registry.summaries()).unwrap();
        let backup = registry.registry_path.with_extension("saved");
        std::fs::rename(&registry.registry_path, &backup).unwrap();
        std::fs::create_dir(&registry.registry_path).unwrap();

        let error = registry.rename_session(active.id(), "After").unwrap_err();
        assert!(error.to_string().contains("failed to rename"));
        assert_eq!(serde_json::to_value(registry.summaries()).unwrap(), before);
        assert!(
            !std::fs::read_dir(&registry.root_dir).unwrap().any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".tmp-")
            })
        );
        std::fs::remove_dir(&registry.registry_path).unwrap();
        std::fs::rename(backup, &registry.registry_path).unwrap();
        let id = active.id();
        let name = active.summary(true).name;
        drop(active);
        drop(registry);

        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        assert_eq!(active.id(), id);
        assert_eq!(active.summary(true).name, name);
        drop(active);
        drop(registry);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn registry_rename_session_is_not_reverted_by_stale_snapshot_metadata() {
        let data_dir = std::env::temp_dir().join(format!("sniper-rename-stale-{}", Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let mut stale = registry.create_session(Some("Before".to_owned())).unwrap();
        let renamed = registry.rename_session(stale.id, "After").unwrap();
        let activated = registry.activate_session(stale.id).unwrap();
        stale.request_count = 7;
        registry.update_metadata(stale.clone()).unwrap();
        let summary = registry
            .summaries()
            .into_iter()
            .find(|s| s.id == stale.id)
            .unwrap();
        assert_eq!(summary.name, "After");
        assert_eq!(summary.created_at, stale.created_at);
        assert_eq!(summary.last_opened_at, activated.last_opened_at);
        assert_eq!(summary.updated_at, renamed.updated_at);
        assert_eq!(summary.request_count, 7);
        drop(active);
        drop(registry);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn workspace_only_persist_keeps_transaction_journal_active() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-workspace-only-{}", uuid::Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "journal.example:443".to_string(),
            "/kept-in-journal".to_string(),
            Some(200),
            1,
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
            None,
            vec![],
            None,
            None,
        );
        let record_id = record.id;
        active.store.insert(record).await;

        let journal_path = super::transaction_journal_path(active.storage_dir());
        let checkpoint_path = transaction_journal_checkpoint_path(&journal_path);
        assert!(std::fs::metadata(&journal_path).unwrap().len() > 0);
        assert!(!checkpoint_path.exists());

        let mut workspace = active.workspace.snapshot().await;
        workspace.client_id = Some("test-ui".to_string());
        workspace.client_version = 1;
        workspace.replay = ReplayWorkspaceState {
            active_tab_id: Some("workspace-only-tab".to_string()),
            tabs: vec![ReplayTabState {
                id: "workspace-only-tab".to_string(),
                sequence: 1,
                ..ReplayTabState::default()
            }],
            ..ReplayWorkspaceState::default()
        };

        let (committed, fallback_metadata) = active
            .replace_workspace_snapshot_checked_and_persist(workspace)
            .await
            .unwrap();

        assert!(fallback_metadata.is_none());
        assert_eq!(
            committed.replay.active_tab_id.as_deref(),
            Some("workspace-only-tab")
        );
        assert!(!checkpoint_path.exists());
        assert!(std::fs::metadata(&journal_path).unwrap().len() > 0);

        let loaded = registry.load_context(active.id()).unwrap();
        let durable_workspace = loaded.workspace.snapshot().await;
        assert_eq!(
            durable_workspace.replay.active_tab_id.as_deref(),
            Some("workspace-only-tab")
        );
        let records = loaded.store.snapshot(Some(10)).await;
        assert!(records.iter().any(|restored| restored.id == record_id));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn workspace_only_persist_recovers_snapshot_directory_path() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-workspace-snapshot-directory-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let snapshot_path = super::snapshot_path(active.storage_dir());
        std::fs::remove_file(&snapshot_path).unwrap();
        std::fs::create_dir(&snapshot_path).expect("snapshot directory should be created");

        let mut workspace = active.workspace.snapshot().await;
        workspace.client_id = Some("test-ui".to_string());
        workspace.client_version = 1;
        workspace.replay = ReplayWorkspaceState {
            active_tab_id: Some("recovered-workspace-tab".to_string()),
            tabs: vec![ReplayTabState {
                id: "recovered-workspace-tab".to_string(),
                sequence: 1,
                ..ReplayTabState::default()
            }],
            ..ReplayWorkspaceState::default()
        };

        let (committed, fallback_metadata) = active
            .replace_workspace_snapshot_checked_and_persist(workspace)
            .await
            .unwrap();

        // The workspace now has its own file, so saving it neither reads nor
        // rewrites snapshot.json: an unusable snapshot.json no longer forces a
        // full-session persist, and no longer blocks the save at all.
        assert!(fallback_metadata.is_none());
        assert_eq!(
            committed.replay.active_tab_id.as_deref(),
            Some("recovered-workspace-tab")
        );
        assert!(super::workspace_path(active.storage_dir()).is_file());
        assert!(
            snapshot_path.is_dir(),
            "the workspace save must not touch snapshot.json"
        );

        // The unusable snapshot.json is cleared out of the way on the next load
        // instead, and the workspace still restores — from its own file.
        let loaded = registry.load_context(active.id()).unwrap();
        assert!(
            !snapshot_path.is_dir(),
            "loading must move the unusable snapshot.json aside"
        );
        let has_corrupt_backup = std::fs::read_dir(active.storage_dir())
            .unwrap()
            .any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".snapshot.corrupt-")
            });
        assert!(has_corrupt_backup);

        let durable_workspace = loaded.workspace.snapshot().await;
        assert_eq!(
            durable_workspace.replay.active_tab_id.as_deref(),
            Some("recovered-workspace-tab")
        );

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn registry_delete_session_preserves_metadata_when_storage_delete_fails() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-delete-failure-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, _active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let created = registry
            .create_session(Some("delete me".to_string()))
            .unwrap();
        let storage_path = registry.session_storage_path(created.id).unwrap();

        std::fs::remove_dir_all(&storage_path).unwrap();
        std::fs::write(&storage_path, b"not a directory").unwrap();

        let error = registry
            .delete_session(created.id)
            .expect_err("file in place of session dir should fail deletion");

        assert!(error.to_string().contains("session storage directory"));
        assert!(registry.contains_session(created.id));

        let _ = std::fs::remove_file(storage_path);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn quarantined_session_cleanup_failure_is_nonfatal() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-quarantine-cleanup-failure-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&data_dir).unwrap();
        let quarantine_path = data_dir.join(".deleted-session");
        std::fs::write(&quarantine_path, b"not a directory").unwrap();

        assert!(!super::remove_quarantined_session_storage(
            uuid::Uuid::new_v4(),
            &quarantine_path
        ));

        assert!(quarantine_path.is_file());
        let _ = std::fs::remove_file(quarantine_path);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn registry_normalization_removes_quarantined_tombstoned_storage() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-quarantine-normalize-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        std::fs::create_dir_all(&root_dir).unwrap();
        let deleted_id = uuid::Uuid::new_v4();
        let quarantine_path =
            root_dir.join(format!(".deleted-{deleted_id}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&quarantine_path).unwrap();
        std::fs::write(quarantine_path.join("snapshot.json"), b"{}").unwrap();
        let mut snapshot = super::SessionRegistrySnapshot {
            active_session_id: uuid::Uuid::new_v4(),
            reopen_session_id: None,
            sessions: Vec::new(),
            deleted_session_ids: vec![deleted_id],
        };

        assert!(super::normalize_registry_snapshot(&root_dir, &mut snapshot));

        assert!(snapshot.deleted_session_ids.is_empty());
        assert!(!quarantine_path.exists());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    fn quarantine_fixture_tree(
        root: &std::path::Path,
    ) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
        fn visit(
            root: &std::path::Path,
            path: &std::path::Path,
            tree: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>,
        ) {
            let metadata = std::fs::symlink_metadata(path).unwrap();
            let relative = path.strip_prefix(root).unwrap().to_owned();
            if metadata.file_type().is_symlink() {
                let target = std::fs::read_link(path).unwrap();
                tree.insert(
                    relative,
                    format!("symlink:{}", target.display()).into_bytes(),
                );
            } else if metadata.is_dir() {
                tree.insert(relative, b"directory".to_vec());
                for entry in std::fs::read_dir(path).unwrap() {
                    visit(root, &entry.unwrap().path(), tree);
                }
            } else {
                let mut bytes = b"file:".to_vec();
                bytes.extend(std::fs::read(path).unwrap());
                tree.insert(relative, bytes);
            }
        }
        let mut tree = std::collections::BTreeMap::new();
        visit(root, root, &mut tree);
        tree
    }

    fn quarantined_names(root_dir: &std::path::Path) -> Vec<String> {
        let mut names = std::fs::read_dir(root_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with(".deleted-"))
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    fn assert_quarantine_startup_refused_without_changes(data_dir: &std::path::Path) -> String {
        let before = quarantine_fixture_tree(data_dir);
        let mut last_error = String::new();
        for _ in 0..2 {
            let error = SessionRegistry::load_or_create(data_dir, 32, 32)
                .err()
                .expect("uncertain quarantine must stop startup");
            last_error = format!("{error:#}");
            assert!(
                last_error.contains("session recovery required"),
                "{last_error}"
            );
            assert!(last_error.contains("startup stopped"), "{last_error}");
            assert!(
                last_error.contains("Preserve the entire sessions directory"),
                "{last_error}"
            );
            assert_eq!(quarantine_fixture_tree(data_dir), before);
        }
        last_error
    }

    #[test]
    fn an_interrupted_deletion_is_undone_at_the_start() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-live-quarantine-{}", Uuid::new_v4()));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let active = super::default_session_metadata("Active");
        let target = super::default_session_metadata("Interrupted deletion");
        for metadata in [&active, &target] {
            super::persist_session_snapshot(
                &root_dir,
                metadata,
                &super::StoredSessionSnapshot::default(),
            )
            .unwrap();
        }
        let canonical = super::session_dir(&root_dir, target.id);
        let quarantine = super::deleted_session_dir(&root_dir, target.id);
        std::fs::write(
            canonical.join("synthetic-original"),
            b"preserve original bytes",
        )
        .unwrap();
        crate::platform::rename(&canonical, &quarantine).unwrap();
        // Deletions that were committed are finished in the same start.
        let tombstoned = super::default_session_metadata("Committed deletion");
        let orphan = super::default_session_metadata("Unreferenced deletion");
        for metadata in [&tombstoned, &orphan] {
            super::persist_session_snapshot(
                &root_dir,
                metadata,
                &super::StoredSessionSnapshot::default(),
            )
            .unwrap();
            crate::platform::rename(
                &super::session_dir(&root_dir, metadata.id),
                &super::deleted_session_dir(&root_dir, metadata.id),
            )
            .unwrap();
        }
        let tombstoned_canonical = super::session_dir(&root_dir, tombstoned.id);
        std::fs::create_dir(&tombstoned_canonical).unwrap();
        std::fs::write(
            tombstoned_canonical.join("synthetic-stale"),
            b"preserve before cleanup",
        )
        .unwrap();
        // Missing active_session_id is supported legacy input.
        super::write_json(
            &root_dir.join(super::REGISTRY_FILE),
            &serde_json::json!({
                "sessions": [active, target.clone()],
                "deleted_session_ids": [tombstoned.id]
            }),
        )
        .unwrap();
        for _ in 0..2 {
            let (registry, loaded) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
            let mut names = registry
                .summaries()
                .into_iter()
                .map(|session| session.name)
                .collect::<Vec<_>>();
            names.sort();
            assert_eq!(names, ["Active", "Interrupted deletion"]);
            assert_eq!(
                std::fs::read(canonical.join("synthetic-original")).unwrap(),
                b"preserve original bytes"
            );
            assert!(quarantined_names(&root_dir).is_empty());
            assert!(!tombstoned_canonical.exists());
            drop(loaded);
        }
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[tokio::test]
    async fn an_undone_deletion_keeps_both_copies_that_differ() {
        for mode in ["none", "unrelated", "workspace", "state", "full"] {
            let data_dir = std::env::temp_dir().join(format!(
                "sniper-quarantine-cached-{mode}-{}",
                Uuid::new_v4()
            ));
            let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
            let target = registry
                .create_session(Some("Synthetic target".into()))
                .unwrap();
            let canonical = registry.session_storage_path(target.id).unwrap();
            let record = deletion_test_record(37);
            super::write_transactions_file_for_test(&canonical, &[record.clone()]).unwrap();
            let cached = registry.load_context(target.id).unwrap();
            let original_snapshot = std::fs::read(canonical.join("snapshot.json")).unwrap();
            let original_transactions =
                std::fs::read(canonical.join("transactions.ndjson")).unwrap();
            let quarantine = super::deleted_session_dir(&registry.root_dir, target.id);
            // This is the exact on-disk boundary after a precommit registry
            // error and failed restore; no physical filesystem fault is needed.
            crate::platform::rename(&canonical, &quarantine).unwrap();
            let original_quarantine = quarantine_fixture_tree(&quarantine);
            let save_error = match mode {
                "none" => None,
                "unrelated" => {
                    registry
                        .update_metadata(active.metadata.read().unwrap().clone())
                        .unwrap();
                    None
                }
                "workspace" => cached
                    .persist_workspace_snapshot_locked(WorkspaceStateSnapshot::default())
                    .await
                    .err(),
                "state" => cached.persist_state_only().await.err(),
                "full" => cached.persist().await.err(),
                _ => unreachable!(),
            };
            if matches!(mode, "workspace" | "state" | "full") {
                let error = save_error.expect("cached saves must refuse a missing session root");
                let message = error.to_string();
                assert!(message.contains("was not found"), "{message}");
                assert!(
                    message.contains(&canonical.display().to_string()),
                    "{message}"
                );
            }
            assert!(!canonical.exists());
            assert_eq!(quarantine_fixture_tree(&quarantine), original_quarantine);
            assert_eq!(
                std::fs::read(quarantine.join("snapshot.json")).unwrap(),
                original_snapshot
            );
            assert_eq!(
                std::fs::read(quarantine.join("transactions.ndjson")).unwrap(),
                original_transactions
            );
            assert_eq!(
                super::read_transactions_file_for_test(&quarantine).unwrap()[0]
                    .0
                    .request
                    .body_preview,
                record.request.body_preview
            );
            drop(cached);
            drop(active);
            drop(registry);
            if matches!(mode, "workspace" | "state" | "full") {
                // Older builds or external writers can still leave divergent
                // canonical files. Construct that evidence explicitly instead
                // of requiring current cached saves to resurrect the root.
                std::fs::create_dir(&canonical).unwrap();
                let workspace = WorkspaceStateSnapshot {
                    revision: 7,
                    client_id: Some("synthetic-external-writer".into()),
                    ..WorkspaceStateSnapshot::default()
                };
                if mode == "workspace" {
                    super::write_json(&super::workspace_path(&canonical), &workspace).unwrap();
                } else {
                    let snapshot = super::StoredSessionSnapshot {
                        workspace,
                        scanner_config: crate::scanner::ScannerConfig {
                            enabled: false,
                            ..crate::scanner::ScannerConfig::default()
                        },
                        ..super::StoredSessionSnapshot::default()
                    };
                    let path = if mode == "state" {
                        super::state_path(&canonical)
                    } else {
                        super::write_transactions_file_for_test(
                            &canonical,
                            &[deletion_test_record(38)],
                        )
                        .unwrap();
                        super::snapshot_path(&canonical)
                    };
                    super::write_json(&path, &snapshot).unwrap();
                }
            }
            let own = canonical
                .exists()
                .then(|| quarantine_fixture_tree(&canonical));
            for _ in 0..2 {
                let (registry, loaded) =
                    SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
                assert!(registry.contains_session(target.id));
                assert!(quarantined_names(&registry.root_dir).is_empty());
                let recovered = registry
                    .summaries()
                    .into_iter()
                    .filter(|session| session.name.starts_with("Recovered session"))
                    .collect::<Vec<_>>();
                let original = match &own {
                    // The folder that was made since stays the session's own.
                    Some(own) => {
                        assert_eq!(&quarantine_fixture_tree(&canonical), own);
                        assert_eq!(recovered.len(), 1);
                        registry.session_storage_path(recovered[0].id).unwrap()
                    }
                    None => {
                        assert!(recovered.is_empty());
                        canonical.clone()
                    }
                };
                assert_eq!(
                    std::fs::read(original.join("snapshot.json")).unwrap(),
                    original_snapshot
                );
                assert_eq!(
                    std::fs::read(original.join("transactions.ndjson")).unwrap(),
                    original_transactions
                );
                drop(loaded);
            }
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[test]
    fn unusual_deletion_leftovers_are_kept_and_stop_no_start() {
        for kind in [
            "multiple",
            "file",
            "bare",
            "empty_nonce",
            "bad_nonce",
            "unknown_owner",
            "partial_owner",
            "malformed_tombstoned",
        ] {
            let data_dir = std::env::temp_dir().join(format!(
                "sniper-quarantine-evidence-{kind}-{}",
                Uuid::new_v4()
            ));
            let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
            let target = registry
                .create_session(Some("Synthetic target".into()))
                .unwrap();
            let canonical = registry.session_storage_path(target.id).unwrap();
            std::fs::write(canonical.join("synthetic-canonical"), b"keep canonical").unwrap();
            let name = match kind {
                "bare" => format!(".deleted-{}", target.id),
                "empty_nonce" => format!(".deleted-{}-", target.id),
                "bad_nonce" | "malformed_tombstoned" => {
                    format!(".deleted-{}-not-a-uuid", target.id)
                }
                "unknown_owner" => ".deleted-not-a-session".into(),
                "partial_owner" => format!(".deleted-{}x-{}", target.id, Uuid::new_v4()),
                _ => format!(".deleted-{}-{}", target.id, Uuid::new_v4()),
            };
            let evidence = registry.root_dir.join(name);
            if kind == "file" {
                std::fs::write(&evidence, b"quarantine file bytes").unwrap();
            } else {
                std::fs::create_dir(&evidence).unwrap();
                std::fs::write(
                    evidence.join("synthetic-original"),
                    b"quarantine original bytes",
                )
                .unwrap();
            }
            if kind == "multiple" {
                let second = super::deleted_session_dir(&registry.root_dir, target.id);
                std::fs::create_dir(&second).unwrap();
                std::fs::write(second.join("synthetic-other"), b"keep second candidate").unwrap();
            }
            if kind == "malformed_tombstoned" {
                let mut snapshot = registry.inner.read().unwrap().clone();
                snapshot.deleted_session_ids.push(target.id);
                super::write_json(&registry.registry_path, &snapshot).unwrap();
            }
            drop(active);
            drop(registry);
            for _ in 0..2 {
                let (registry, loaded) =
                    SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
                assert_eq!(
                    registry.contains_session(target.id),
                    kind != "malformed_tombstoned"
                );
                drop(loaded);
            }
            let root = data_dir.join(super::SESSIONS_DIR);
            let left = quarantined_names(&root);
            match kind {
                // Not a folder that Sniper moved: left where it is.
                "file" | "unknown_owner" | "partial_owner" | "malformed_tombstoned" => {
                    assert_eq!(left.len(), 1, "{kind}");
                    assert!(evidence.exists(), "{kind}");
                }
                _ => assert!(left.is_empty(), "{kind}: {left:?}"),
            }
            let kept = quarantine_fixture_tree(&root);
            let holds = |bytes: &[u8]| kept.values().any(|file| file.ends_with(bytes));
            assert!(holds(b"quarantine file bytes") || holds(b"quarantine original bytes"));
            assert_eq!(holds(b"keep canonical"), kind != "malformed_tombstoned");
            assert_eq!(holds(b"keep second candidate"), kind == "multiple");
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn registry_quarantine_preserves_symlink_evidence_without_following_it() {
        for dangling in [false, true] {
            let data_dir =
                std::env::temp_dir().join(format!("sniper-quarantine-symlink-{}", Uuid::new_v4()));
            let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
            let target = registry
                .create_session(Some("Synthetic target".into()))
                .unwrap();
            let link_target = data_dir.join("synthetic-link-target");
            if !dangling {
                std::fs::create_dir(&link_target).unwrap();
                std::fs::write(link_target.join("marker"), b"do not follow or remove").unwrap();
            }
            let evidence = super::deleted_session_dir(&registry.root_dir, target.id);
            std::os::unix::fs::symlink(&link_target, &evidence).unwrap();
            drop(active);
            drop(registry);
            for _ in 0..2 {
                let (registry, loaded) =
                    SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
                assert!(registry.contains_session(target.id));
                drop(loaded);
            }
            assert_eq!(std::fs::read_link(&evidence).unwrap(), link_target);
            assert_eq!(link_target.join("marker").exists(), !dangling);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    // Killed in the middle of a save, Sniper left whole copies of the traffic
    // beside the session, which no clear reached.
    #[test]
    fn a_start_removes_what_interrupted_saves_left() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-session-cut-saves-{}", Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let other = registry.create_session(Some("Not open".into())).unwrap();
        let other_dir = registry.session_storage_path(other.id).unwrap();
        let root = registry.root_dir.clone();
        let id = Uuid::new_v4();
        let mut left = vec![root.join(format!("registry.tmp-{id}"))];
        let mut kept = vec![
            root.join(format!("notes.tmp-{id}")),
            root.join("registry.tmp-mine"),
            other_dir.join("transactions.ndjson"),
            other_dir.join(format!("other.tmp-{id}")),
            other_dir.join("state.tmp-1"),
            other_dir.join(format!("state.tmp-{}", id.simple())),
            other_dir.join(format!(".transactions.ndjson.corrupt-{id}")),
        ];
        for dir in [active.storage_dir(), &other_dir] {
            let history = dir.join("tcp-history");
            std::fs::create_dir_all(&history).unwrap();
            for name in [
                "snapshot",
                "state",
                "workspace",
                "fuzzer",
                "agent",
                "sign-ins",
                "transactions",
                "transactions.meta",
                "transactions.meta.next",
                ".transactions.journal.checkpoint",
                "tcp-history",
            ] {
                left.push(dir.join(format!("{name}.tmp-{id}")));
            }
            left.push(history.join(format!("{id}.tmp-{id}")));
        }
        kept.push(other_dir.join("tcp-history").join(format!("mine.tmp-{id}")));
        for path in left.iter().chain(&kept) {
            std::fs::write(path, b"synthetic traffic").unwrap();
        }
        // A name of Sniper's own that is not a file it wrote.
        let folder = other_dir.join(format!("workspace.tmp-{}", Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        kept.push(folder);
        #[cfg(unix)]
        {
            let target = data_dir.join("synthetic-target");
            std::fs::write(&target, b"not Sniper's").unwrap();
            let link = other_dir.join(format!("transactions.tmp-{}", Uuid::new_v4()));
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let elsewhere = data_dir.join("synthetic-elsewhere");
            std::fs::create_dir(&elsewhere).unwrap();
            let inside = elsewhere.join(format!("transactions.tmp-{id}"));
            std::fs::write(&inside, b"not Sniper's").unwrap();
            std::os::unix::fs::symlink(&elsewhere, root.join(Uuid::new_v4().to_string())).unwrap();
            kept.extend([target, link, inside]);
        }
        drop(active);
        drop(registry);

        drop(SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap());

        for path in &left {
            assert!(!path.exists(), "{} is still there", path.display());
        }
        for path in &kept {
            assert!(path.exists(), "{} is gone", path.display());
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn a_session_that_does_not_open_leaves_the_others_open() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-active-does-not-open-{}",
            Uuid::new_v4()
        ));
        let (registry, broken) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let older = registry.create_session(Some("Older".into())).unwrap();
        let newer = registry.create_session(Some("Newer".into())).unwrap();
        // A history no load takes: the same id twice, and a journal beside it.
        let record = deletion_test_record(1);
        super::write_transactions_file_for_test(broken.storage_dir(), &[record.clone(), record])
            .unwrap();
        let journal = super::transaction_journal_path(broken.storage_dir());
        std::fs::write(&journal, b"synthetic journal").unwrap();
        let broken_id = broken.id();
        drop(broken);
        drop(registry);

        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        assert_eq!(active.id(), newer.id);
        assert_eq!(registry.active_session_id(), newer.id);
        assert!(registry.contains_session(broken_id));
        assert!(registry.contains_session(older.id));
        assert_eq!(std::fs::read(&journal).unwrap(), b"synthetic journal");
        let events = active.event_log.list(None).await;
        assert_eq!(events[0].title, "A session did not open");
        assert!(events[0].message.contains("ambiguous transaction recovery"));
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Each session that was tried became the active one, so a start that opened
    // none left the oldest active, and the next one recorded into it.
    #[tokio::test]
    async fn a_start_that_opens_no_session_leaves_the_registry_as_it_was() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-session-none-opens-{}", Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let older = registry.create_session(Some("Older".into())).unwrap();
        let newer = registry.create_session(Some("Newer".into())).unwrap();
        registry.activate_session(newer.id).unwrap();
        registry.activate_session(active.id()).unwrap();
        let mut full = Vec::new();
        for id in [older.id, newer.id, active.id()] {
            let session = registry.load_context(id).unwrap();
            session.store.insert(deletion_test_record(1)).await;
            full.push(session.storage_dir().join("transactions.ndjson"));
        }
        let active_id = active.id();
        drop((registry, active));
        let opened = || {
            let bytes = std::fs::read(
                data_dir
                    .join(super::SESSIONS_DIR)
                    .join(super::REGISTRY_FILE),
            );
            let registry: super::SessionRegistrySnapshot =
                serde_json::from_slice(&bytes.unwrap()).unwrap();
            let sessions = registry.sessions.iter();
            let opened: Vec<_> = sessions
                .map(|item| (item.id, item.last_opened_at))
                .collect();
            (registry.active_session_id, opened)
        };
        let before = opened();
        let full_disks = || crate::store::FULL_DISKS.lock().unwrap();
        full_disks().extend(full.clone());

        let refused = SessionRegistry::load_or_create(&data_dir, 32, 32);
        full_disks().retain(|path| !full.contains(path));

        assert!(format!("{:#}", refused.err().unwrap()).contains("free disk space"));
        assert_eq!(opened(), before);
        let (_, now) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        assert_eq!(now.id(), active_id);
        // The next save writes what the session holds over the registry's.
        let held = now.metadata.read().unwrap().last_opened_at;
        assert!(opened().1.contains(&(active_id, held)) && !before.1.contains(&(active_id, held)));
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // The session that took its place stayed the active one for good, so the
    // proxy went on recording into it with the cause long gone.
    #[tokio::test]
    async fn the_session_that_did_not_open_is_opened_at_the_next_start() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-session-reopened-{}", Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let other = registry.create_session(Some("Other".into())).unwrap();
        active.store.insert(deletion_test_record(1)).await;
        let file = active.storage_dir().join("transactions.ndjson");
        let refused_id = active.id();
        drop((registry, active));
        let start = || SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let full_disks = || crate::store::FULL_DISKS.lock().unwrap();

        full_disks().push(file.clone());
        for _ in 0..2 {
            let (registry, active) = start();
            assert_eq!(active.id(), other.id);
            assert_eq!(registry.active_session_id(), other.id);
            // Its requests are there: the list must not say that it has none.
            assert_eq!(registry.summary(refused_id).unwrap().request_count, 1);
            let told = registry.refused_at_start().unwrap();
            let event = &active.event_log.list(None).await[0];
            let (name, reason) = event.message.split_once(": ").unwrap();
            assert_eq!(
                reason,
                "opening the session needs about 1 MB of free disk space"
            );
            assert_eq!(
                told,
                format!("“{name}” did not open: {reason}. Requests are recorded in “Other”.")
            );
            // Another write of the registry, and a session that is newer.
            registry.create_session(None).unwrap();
        }
        full_disks().retain(|path| *path != file);
        let (registry, active) = start();
        assert_eq!(active.id(), refused_id);
        assert_eq!(registry.refused_at_start(), None);
        registry.activate_session(other.id).unwrap();
        drop((registry, active));
        assert_eq!(start().1.id(), other.id);

        // The person made another one active meanwhile, or deleted it.
        for deleted in [false, true] {
            let (registry, active) = start();
            registry.activate_session(refused_id).unwrap();
            let session = registry.load_context(refused_id).unwrap();
            session.store.insert(deletion_test_record(2)).await;
            drop((registry, active, session));
            full_disks().push(file.clone());
            let (registry, active) = start();
            full_disks().retain(|path| *path != file);
            assert!(registry.refused_at_start().is_some());
            let chosen = registry.create_session(Some("Chosen".into())).unwrap();
            if deleted {
                registry.delete_session(refused_id).unwrap();
            } else {
                registry.activate_session(chosen.id).unwrap();
            }
            assert_eq!(registry.refused_at_start(), None);
            let expected = registry.active_session_id();
            drop((registry, active));
            assert_eq!(start().1.id(), expected);
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn registry_quarantine_refuses_missing_corrupt_and_incomplete_registry_before_repair() {
        for kind in ["missing", "corrupt", "incomplete", "directory"] {
            let data_dir = std::env::temp_dir().join(format!(
                "sniper-quarantine-registry-{kind}-{}",
                Uuid::new_v4()
            ));
            let root = data_dir.join(super::SESSIONS_DIR);
            std::fs::create_dir_all(&root).unwrap();
            let id = Uuid::new_v4();
            let evidence = super::deleted_session_dir(&root, id);
            std::fs::create_dir(&evidence).unwrap();
            std::fs::write(evidence.join("synthetic-original"), b"recoverable bytes").unwrap();
            let path = root.join(super::REGISTRY_FILE);
            match kind {
                "missing" => (),
                "corrupt" => std::fs::write(&path, b"{not json").unwrap(),
                "incomplete" => std::fs::write(&path, b"{}").unwrap(),
                "directory" => {
                    std::fs::create_dir(&path).unwrap();
                    std::fs::write(path.join("marker"), b"keep invalid registry directory")
                        .unwrap();
                }
                _ => unreachable!(),
            }
            assert_quarantine_startup_refused_without_changes(&data_dir);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[test]
    fn registry_quarantine_keeps_exact_unreferenced_and_tombstoned_cleanup() {
        for kind in [
            "unreferenced",
            "tombstoned",
            "live_tombstoned",
            "empty_tombstoned",
        ] {
            let data_dir = std::env::temp_dir().join(format!(
                "sniper-quarantine-cleanup-{kind}-{}",
                Uuid::new_v4()
            ));
            let root = data_dir.join(super::SESSIONS_DIR);
            let active = super::default_session_metadata("Active");
            let target = super::default_session_metadata("Deleted");
            super::persist_session_snapshot(
                &root,
                &active,
                &super::StoredSessionSnapshot::default(),
            )
            .unwrap();
            super::persist_session_snapshot(
                &root,
                &target,
                &super::StoredSessionSnapshot::default(),
            )
            .unwrap();
            let canonical = super::session_dir(&root, target.id);
            let evidence = super::deleted_session_dir(&root, target.id);
            crate::platform::rename(&canonical, &evidence).unwrap();
            let mut sessions = if kind == "empty_tombstoned" {
                vec![]
            } else {
                vec![active.clone()]
            };
            if kind == "live_tombstoned" {
                sessions.push(target.clone());
                std::fs::create_dir(&canonical).unwrap();
                std::fs::write(canonical.join("synthetic-stale"), b"committed deletion").unwrap();
            }
            let deleted = if kind == "unreferenced" {
                vec![]
            } else {
                vec![target.id]
            };
            super::write_json(&root.join(super::REGISTRY_FILE), &serde_json::json!({
                "active_session_id": active.id, "sessions": sessions, "deleted_session_ids": deleted
            })).unwrap();
            let (registry, loaded) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
            assert!(registry.contains_session(active.id));
            assert!(!registry.contains_session(target.id));
            assert!(!canonical.exists());
            assert!(!evidence.exists());
            assert!(!registry
                .inner
                .read()
                .unwrap()
                .deleted_session_ids
                .contains(&target.id));
            drop(loaded);
            drop(registry);
            let (registry, loaded) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
            assert!(!registry.contains_session(target.id));
            drop(loaded);
            drop(registry);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    // The list said 0 requests for a session whose rows were all in its
    // journal, until somebody opened it.
    #[tokio::test]
    async fn after_a_crash_the_list_counts_what_the_journals_hold() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-session-crash-counts-{}", Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let shop = registry.create_session(Some("shop".into())).unwrap();
        let session = registry.load_context(shop.id).unwrap();
        let saved: Vec<_> = (0..3).map(deletion_test_record).collect();
        for record in &saved {
            session.store.insert(record.clone()).await;
        }
        registry
            .update_metadata(session.persist().await.unwrap())
            .unwrap();
        // Since the last save: four more, one of them deleted, and one of the
        // saved ones changed.
        let later: Vec<_> = (3..7).map(deletion_test_record).collect();
        for record in &later {
            session.store.insert(record.clone()).await;
        }
        session
            .store
            .delete_ids(&[later[0].id, saved[0].id])
            .await
            .unwrap();
        session
            .store
            .update_annotations_durable(saved[1].id, None, Some(Some("note".into())))
            .await
            .unwrap();
        session
            .open_websocket_capture(WebSocketSessionRecord {
                id: Uuid::new_v4(),
                sequence: 0,
                started_at: Utc::now(),
                closed_at: None,
                duration_ms: None,
                scheme: "wss".to_string(),
                host: "example.com".to_string(),
                path: "/socket".to_string(),
                status: Some(101),
                request: MessageRecord::from_headers_and_body(&http::HeaderMap::new(), &[], 1024),
                response: None,
                frames: Vec::new(),
                notes: Vec::new(),
            })
            .await
            .unwrap();
        // Killed here: nothing else is written.
        std::mem::forget(session);
        drop(active);
        drop(registry);

        let (registry, _active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let listed = |registry: &SessionRegistry| registry.summary(shop.id).unwrap();
        assert_eq!(listed(&registry).request_count, 5);
        assert_eq!(listed(&registry).websocket_count, 1);
        let opened = registry.load_context(shop.id).unwrap();
        assert_eq!(opened.store.len().await, 5);
        assert_eq!(listed(&registry).request_count, 5);
        assert_eq!(listed(&registry).websocket_count, 1);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn registry_tombstone_prevents_deleted_session_resurrection() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-delete-tombstone-test-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let active = super::default_session_metadata("Active");
        let deleted = super::default_session_metadata("Deleted");
        super::persist_session_snapshot(
            &root_dir,
            &active,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("active snapshot should be written");
        super::persist_session_snapshot(
            &root_dir,
            &deleted,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("deleted snapshot should be left behind");
        super::write_json(
            &root_dir.join(super::REGISTRY_FILE),
            &serde_json::json!({
                "active_session_id": active.id,
                "sessions": [active.clone()],
                "deleted_session_ids": [deleted.id]
            }),
        )
        .expect("registry with tombstone should be written");

        let (registry, loaded_active) = SessionRegistry::load_or_create(&data_dir, 32, 32)
            .expect("registry with deleted tombstone should load");

        assert_eq!(loaded_active.id(), active.id);
        assert!(registry.contains_session(active.id));
        assert!(!registry.contains_session(deleted.id));
        assert!(!super::session_dir(&root_dir, deleted.id).exists());
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root_dir.join(super::REGISTRY_FILE)).unwrap())
                .unwrap();
        assert!(saved
            .get("deleted_session_ids")
            .and_then(|value| value.as_array())
            .is_none_or(|ids| ids.is_empty()));

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn registry_rebuilds_when_only_registered_session_is_tombstoned() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-active-tombstone-test-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let tombstoned = super::default_session_metadata("Tombstoned");
        super::persist_session_snapshot(
            &root_dir,
            &tombstoned,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("tombstoned snapshot should be left behind");
        super::write_json(
            &root_dir.join(super::REGISTRY_FILE),
            &serde_json::json!({
                "active_session_id": tombstoned.id,
                "sessions": [tombstoned.clone()],
                "deleted_session_ids": [tombstoned.id]
            }),
        )
        .expect("registry should be written");

        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32)
            .expect("tombstoned active registry should repair without panicking");

        assert_ne!(active.id(), tombstoned.id);
        assert!(!registry.contains_session(tombstoned.id));
        assert_eq!(registry.summaries().len(), 1);
        assert!(!super::session_dir(&root_dir, tombstoned.id).exists());

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn registry_empty_rebuild_removes_tombstoned_storage() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-empty-tombstone-test-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let tombstoned = super::default_session_metadata("Tombstoned");
        super::persist_session_snapshot(
            &root_dir,
            &tombstoned,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("tombstoned snapshot should be left behind");
        super::write_json(
            &root_dir.join(super::REGISTRY_FILE),
            &serde_json::json!({
                "active_session_id": tombstoned.id,
                "sessions": [],
                "deleted_session_ids": [tombstoned.id]
            }),
        )
        .expect("empty registry with tombstone should be written");

        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32)
            .expect("empty registry should repair without resurrecting tombstones");

        assert_ne!(active.id(), tombstoned.id);
        assert!(!registry.contains_session(tombstoned.id));
        assert_eq!(registry.summaries().len(), 1);
        assert!(!super::session_dir(&root_dir, tombstoned.id).exists());

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn registry_prunes_registered_session_with_missing_storage() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-missing-storage-test-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let active = super::default_session_metadata("Active");
        let missing = super::default_session_metadata("Missing");
        super::persist_session_snapshot(
            &root_dir,
            &active,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("active snapshot should be written");
        super::write_json(
            &root_dir.join(super::REGISTRY_FILE),
            &serde_json::json!({
                "active_session_id": active.id,
                "sessions": [active.clone(), missing.clone()]
            }),
        )
        .expect("registry with missing storage should be written");

        let (registry, loaded_active) = SessionRegistry::load_or_create(&data_dir, 32, 32)
            .expect("registry should repair missing storage");

        assert_eq!(loaded_active.id(), active.id);
        assert!(registry.contains_session(active.id));
        assert!(!registry.contains_session(missing.id));
        assert!(!super::session_dir(&root_dir, missing.id).exists());

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn registry_rebuilds_when_active_session_storage_is_missing() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-missing-active-storage-test-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let missing = super::default_session_metadata("Missing active");
        super::write_json(
            &root_dir.join(super::REGISTRY_FILE),
            &serde_json::json!({
                "active_session_id": missing.id,
                "sessions": [missing.clone()]
            }),
        )
        .expect("registry with missing active storage should be written");

        let (registry, loaded_active) = SessionRegistry::load_or_create(&data_dir, 32, 32)
            .expect("registry should rebuild missing active storage");

        assert_ne!(loaded_active.id(), missing.id);
        assert_eq!(registry.summaries().len(), 1);
        assert!(!registry.contains_session(missing.id));
        assert!(!super::session_dir(&root_dir, missing.id).exists());

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn delete_commit_failure_preserves_registry_storage_boundary_across_restart() {
        for after_replacement in [false, true] {
            let data_dir =
                std::env::temp_dir().join(format!("sniper-delete-commit-{}", Uuid::new_v4()));
            let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
            let created = registry
                .create_session(Some("Synthetic target".to_owned()))
                .unwrap();
            let storage = registry.session_storage_path(created.id).unwrap();
            let marker_bytes = b"synthetic session data";
            std::fs::write(storage.join("synthetic-marker"), marker_bytes).unwrap();
            let survivor_marker = active.storage_dir().join("synthetic-survivor");
            std::fs::write(&survivor_marker, b"keep").unwrap();
            let disk_before = std::fs::read(&registry.registry_path).unwrap();
            registry.fail_next_delete_write(
                super::SessionDeleteWrite::Commit,
                if after_replacement {
                    super::SessionDeleteFault::AfterReplacement
                } else {
                    super::SessionDeleteFault::BeforeReplacement
                },
            );
            let error = registry.delete_session(created.id).unwrap_err();
            assert!(error.to_string().contains(if after_replacement {
                "finalization"
            } else {
                "before replacement"
            }));
            let quarantines = std::fs::read_dir(&registry.root_dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| {
                    path.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(&format!(".deleted-{}-", created.id))
                })
                .collect::<Vec<_>>();
            assert_eq!(registry.contains_session(created.id), !after_replacement);
            if after_replacement {
                assert!(!storage.exists());
                assert_eq!(quarantines.len(), 1);
                assert_eq!(
                    std::fs::read(quarantines[0].join("synthetic-marker")).unwrap(),
                    marker_bytes
                );
                assert!(registry.session_storage_path(created.id).is_err());
                assert!(registry.load_context(created.id).is_err());
                let disk: super::SessionRegistrySnapshot =
                    serde_json::from_slice(&std::fs::read(&registry.registry_path).unwrap())
                        .unwrap();
                assert!(!disk.sessions.iter().any(|session| session.id == created.id));
                assert!(disk.deleted_session_ids.contains(&created.id));
                // A successful unrelated write must not resurrect the target or
                // erase the tombstone while its quarantined data still exists.
                registry
                    .update_metadata(active.metadata.read().unwrap().clone())
                    .unwrap();
                let disk: super::SessionRegistrySnapshot =
                    serde_json::from_slice(&std::fs::read(&registry.registry_path).unwrap())
                        .unwrap();
                assert!(!disk.sessions.iter().any(|session| session.id == created.id));
                assert!(disk.deleted_session_ids.contains(&created.id));
            } else {
                assert_eq!(std::fs::read(&registry.registry_path).unwrap(), disk_before);
                assert_eq!(
                    std::fs::read(storage.join("synthetic-marker")).unwrap(),
                    marker_bytes
                );
                assert!(quarantines.is_empty());
            }
            drop(active);
            drop(registry);
            let (reopened, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
            assert_eq!(reopened.contains_session(created.id), !after_replacement);
            assert_eq!(storage.exists(), !after_replacement);
            assert!(quarantines.iter().all(|path| !path.exists()));
            assert_eq!(std::fs::read(survivor_marker).unwrap(), b"keep");
            drop(active);
            drop(reopened);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[test]
    fn delete_commit_prune_failure_keeps_success_and_visible_snapshot_coherent() {
        for after_replacement in [false, true] {
            let data_dir =
                std::env::temp_dir().join(format!("sniper-delete-prune-fault-{}", Uuid::new_v4()));
            let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
            let created = registry
                .create_session(Some("Synthetic target".to_owned()))
                .unwrap();
            let storage = registry.session_storage_path(created.id).unwrap();
            registry.fail_next_delete_write(
                super::SessionDeleteWrite::Prune,
                if after_replacement {
                    super::SessionDeleteFault::AfterReplacement
                } else {
                    super::SessionDeleteFault::BeforeReplacement
                },
            );
            registry.delete_session(created.id).unwrap();
            assert!(!registry.contains_session(created.id));
            assert!(!storage.exists());
            assert_eq!(
                registry
                    .inner
                    .read()
                    .unwrap()
                    .deleted_session_ids
                    .contains(&created.id),
                !after_replacement
            );
            let disk: super::SessionRegistrySnapshot =
                serde_json::from_slice(&std::fs::read(&registry.registry_path).unwrap()).unwrap();
            assert_eq!(
                disk.deleted_session_ids.contains(&created.id),
                !after_replacement
            );
            registry
                .update_metadata(active.metadata.read().unwrap().clone())
                .unwrap();
            let disk: super::SessionRegistrySnapshot =
                serde_json::from_slice(&std::fs::read(&registry.registry_path).unwrap()).unwrap();
            assert_eq!(
                disk.deleted_session_ids.contains(&created.id),
                !after_replacement
            );
            drop(active);
            drop(registry);
            let (reopened, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
            assert!(!reopened.contains_session(created.id));
            assert!(reopened
                .inner
                .read()
                .unwrap()
                .deleted_session_ids
                .is_empty());
            drop(active);
            drop(reopened);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[test]
    fn registry_delete_prunes_tombstone_after_storage_removal() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-delete-prune-test-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let (registry, _active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let created = registry
            .create_session(Some("delete me".to_string()))
            .unwrap();

        registry.delete_session(created.id).unwrap();

        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root_dir.join(super::REGISTRY_FILE)).unwrap())
                .unwrap();
        let deleted = saved
            .get("deleted_session_ids")
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default();
        let created_id = created.id.to_string();
        assert!(!deleted
            .iter()
            .any(|value| value.as_str() == Some(created_id.as_str())));

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn registry_normalizes_duplicate_ids_before_delete() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-duplicate-registry-test-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let active = super::default_session_metadata("Active");
        let duplicate = super::default_session_metadata("Duplicate");
        let mut duplicate_stale = duplicate.clone();
        duplicate_stale.name = "Duplicate stale".to_string();
        duplicate_stale.request_count = 999;
        super::persist_session_snapshot(
            &root_dir,
            &active,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("active snapshot should be written");
        super::persist_session_snapshot(
            &root_dir,
            &duplicate,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("duplicate snapshot should be written");
        super::write_json(
            &root_dir.join(super::REGISTRY_FILE),
            &serde_json::json!({
                "active_session_id": active.id,
                "sessions": [active.clone(), duplicate.clone(), duplicate_stale]
            }),
        )
        .expect("duplicate registry should be written");

        let (registry, _active) = SessionRegistry::load_or_create(&data_dir, 32, 32)
            .expect("duplicate registry should be normalized");
        registry
            .delete_session(duplicate.id)
            .expect("deleting duplicate id should remove every duplicate entry");

        assert!(!registry.contains_session(duplicate.id));
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root_dir.join(super::REGISTRY_FILE)).unwrap())
                .unwrap();
        let duplicate_id = duplicate.id.to_string();
        let occurrences = saved
            .get("sessions")
            .and_then(|value| value.as_array())
            .unwrap()
            .iter()
            .filter(|session| {
                session.get("id").and_then(|id| id.as_str()) == Some(duplicate_id.as_str())
            })
            .count();
        assert_eq!(occurrences, 0);

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[cfg(unix)]
    #[test]
    fn registry_rejects_uuid_symlink_session_dir() {
        use std::os::unix::fs::symlink;

        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-symlink-registry-test-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let external_dir = std::env::temp_dir().join(format!(
            "sniper-session-symlink-target-{}",
            uuid::Uuid::new_v4()
        ));
        let active = super::default_session_metadata("Active");
        let linked = super::default_session_metadata("Linked");
        super::persist_session_snapshot(
            &root_dir,
            &active,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("active snapshot should be written");
        std::fs::create_dir_all(&external_dir).expect("external dir should be created");
        symlink(&external_dir, root_dir.join(linked.id.to_string()))
            .expect("uuid symlink should be created");

        let rebuilt = super::rebuild_registry_from_session_dirs(&root_dir, 32, 32)
            .expect("registry rebuild should skip uuid symlink dirs");
        assert!(rebuilt
            .sessions
            .iter()
            .any(|session| session.id == active.id));
        assert!(!rebuilt
            .sessions
            .iter()
            .any(|session| session.id == linked.id));

        super::write_json(
            &root_dir.join(super::REGISTRY_FILE),
            &serde_json::json!({
                "active_session_id": linked.id,
                "sessions": [linked.clone()]
            }),
        )
        .expect("registry pointing at symlink should be written");
        let (registry, repaired_active) = SessionRegistry::load_or_create(&data_dir, 32, 32)
            .expect("registered uuid symlink should be pruned and repaired");
        assert_ne!(repaired_active.id(), linked.id);
        assert!(!registry.contains_session(linked.id));

        let _ = std::fs::remove_dir_all(&data_dir);
        let _ = std::fs::remove_dir_all(&external_dir);
    }

    #[cfg(unix)]
    #[test]
    fn registry_prunes_inactive_uuid_symlink_session_dir() {
        use std::os::unix::fs::symlink;

        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-inactive-symlink-registry-test-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let external_dir = std::env::temp_dir().join(format!(
            "sniper-session-inactive-symlink-target-{}",
            uuid::Uuid::new_v4()
        ));
        let active = super::default_session_metadata("Active");
        let linked = super::default_session_metadata("Linked");
        super::persist_session_snapshot(
            &root_dir,
            &active,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("active snapshot should be written");
        std::fs::create_dir_all(&external_dir).expect("external dir should be created");
        symlink(&external_dir, root_dir.join(linked.id.to_string()))
            .expect("uuid symlink should be created");
        super::write_json(
            &root_dir.join(super::REGISTRY_FILE),
            &serde_json::json!({
                "active_session_id": active.id,
                "sessions": [active.clone(), linked.clone()]
            }),
        )
        .expect("registry pointing at inactive symlink should be written");

        let (registry, loaded_active) = SessionRegistry::load_or_create(&data_dir, 32, 32)
            .expect("inactive uuid symlink should be pruned");

        assert_eq!(loaded_active.id(), active.id);
        assert!(registry.contains_session(active.id));
        assert!(!registry.contains_session(linked.id));
        assert!(registry.session_storage_path(linked.id).is_err());

        let _ = std::fs::remove_dir_all(&data_dir);
        let _ = std::fs::remove_dir_all(&external_dir);
    }

    #[test]
    fn registry_accepts_missing_active_session_id() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-registry-legacy-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let metadata = super::default_session_metadata("Imported");
        super::persist_session_snapshot(
            &root_dir,
            &metadata,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("session snapshot should be written");
        super::write_json(
            &root_dir.join(super::REGISTRY_FILE),
            &serde_json::json!({ "sessions": [metadata.clone()] }),
        )
        .expect("legacy registry should be written");

        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32)
            .expect("legacy registry should be repaired");

        assert_eq!(registry.active_session_id(), metadata.id);
        assert_eq!(active.id(), metadata.id);
        let expected_active_id = metadata.id.to_string();
        let repaired: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root_dir.join(super::REGISTRY_FILE)).unwrap())
                .unwrap();
        assert_eq!(
            repaired
                .get("active_session_id")
                .and_then(|value| value.as_str()),
            Some(expected_active_id.as_str())
        );

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn registry_recovers_from_corrupt_json_by_scanning_session_dirs() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-registry-corrupt-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let metadata = super::default_session_metadata("Recoverable");
        super::persist_session_snapshot(
            &root_dir,
            &metadata,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("session snapshot should be written");
        std::fs::write(root_dir.join(super::REGISTRY_FILE), b"{not json")
            .expect("corrupt registry should be written");

        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32)
            .expect("corrupt registry should recover");

        assert_eq!(active.id(), metadata.id);
        assert!(registry.contains_session(metadata.id));
        let repaired: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root_dir.join(super::REGISTRY_FILE)).unwrap())
                .unwrap();
        let expected_active_id = metadata.id.to_string();
        assert_eq!(
            repaired
                .get("active_session_id")
                .and_then(|value| value.as_str()),
            Some(expected_active_id.as_str())
        );
        let has_corrupt_backup = std::fs::read_dir(&root_dir).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".registry.corrupt-")
        });
        assert!(has_corrupt_backup);

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn registry_quarantine_preserves_corrupt_registry_and_legacy_evidence() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-quarantine-corrupt-legacy-{}",
            Uuid::new_v4()
        ));
        let root = data_dir.join(super::SESSIONS_DIR);
        let active = super::default_session_metadata("Active");
        let target = super::default_session_metadata("Interrupted deletion");
        for metadata in [&active, &target] {
            super::persist_session_snapshot(
                &root,
                metadata,
                &super::StoredSessionSnapshot::default(),
            )
            .unwrap();
        }
        let canonical = super::session_dir(&root, target.id);
        let evidence = root.join(format!(".deleted-{}", target.id));
        crate::platform::rename(&canonical, &evidence).unwrap();
        std::fs::write(root.join(super::REGISTRY_FILE), b"{not json").unwrap();
        assert_quarantine_startup_refused_without_changes(&data_dir);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[tokio::test]
    async fn registry_recovers_missing_json_by_scanning_session_dirs() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-registry-missing-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let metadata = super::default_session_metadata("Recoverable");
        super::persist_session_snapshot(
            &root_dir,
            &metadata,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("session snapshot should be written");

        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32)
            .expect("missing registry should recover from session dirs");

        assert_eq!(active.id(), metadata.id);
        assert!(registry.contains_session(metadata.id));

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn registry_recovers_empty_json_by_scanning_session_dirs() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-registry-empty-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let metadata = super::default_session_metadata("Recoverable");
        super::persist_session_snapshot(
            &root_dir,
            &metadata,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("session snapshot should be written");
        super::write_json(
            &root_dir.join(super::REGISTRY_FILE),
            &serde_json::json!({ "active_session_id": metadata.id, "sessions": [] }),
        )
        .expect("empty registry should be written");

        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32)
            .expect("empty registry should recover from session dirs");

        assert_eq!(active.id(), metadata.id);
        assert!(registry.contains_session(metadata.id));

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn registry_recovers_unregistered_session_dir_from_valid_registry() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-registry-orphan-{}",
            uuid::Uuid::new_v4()
        ));
        let root_dir = data_dir.join(super::SESSIONS_DIR);
        let active = super::default_session_metadata("Active");
        let orphan = super::default_session_metadata("Orphan");
        super::persist_session_snapshot(
            &root_dir,
            &active,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("active snapshot should be written");
        super::persist_session_snapshot(
            &root_dir,
            &orphan,
            &super::StoredSessionSnapshot::default(),
        )
        .expect("orphan snapshot should be written");
        super::write_json(
            &root_dir.join(super::REGISTRY_FILE),
            &serde_json::json!({
                "active_session_id": active.id,
                "sessions": [active.clone()]
            }),
        )
        .expect("valid partial registry should be written");

        let (registry, loaded_active) = SessionRegistry::load_or_create(&data_dir, 32, 32)
            .expect("valid registry should recover unregistered session dirs");

        assert_eq!(loaded_active.id(), active.id);
        assert!(registry.contains_session(active.id));
        assert!(registry.contains_session(orphan.id));
        let repaired: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root_dir.join(super::REGISTRY_FILE)).unwrap())
                .unwrap();
        let sessions = repaired
            .get("sessions")
            .and_then(|value| value.as_array())
            .expect("repaired registry should contain sessions");
        let expected_orphan_id = orphan.id.to_string();
        assert!(sessions.iter().any(|session| {
            session.get("id").and_then(|id| id.as_str()) == Some(expected_orphan_id.as_str())
        }));

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn activation_commit_registry_matches_visible_switch_and_same_active_timestamp() {
        for switch in [false, true] {
            for after_replacement in [false, true] {
                let data_dir = std::env::temp_dir()
                    .join(format!("sniper-activation-commit-{}", Uuid::new_v4()));
                let (registry, active) =
                    SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
                let original_id = active.id();
                let target = if switch {
                    registry
                        .create_session(Some("Synthetic target".to_owned()))
                        .unwrap()
                } else {
                    active.metadata.read().unwrap().clone()
                };
                let before = metadata_commit_disk(&registry);
                registry.fail_next_activation(if after_replacement {
                    super::SessionActivationFault::AfterReplacement
                } else {
                    super::SessionActivationFault::BeforeReplacement
                });
                let error = registry.activate_session(target.id).unwrap_err();
                assert!(error.to_string().contains(if after_replacement {
                    "finalization"
                } else {
                    "before replacement"
                }));
                let expected_id = if after_replacement {
                    target.id
                } else {
                    original_id
                };
                let disk = metadata_commit_disk(&registry);
                assert_eq!(disk.active_session_id, expected_id);
                assert_eq!(registry.active_session_id(), expected_id);
                assert_eq!(
                    serde_json::to_value(&*registry.inner.read().unwrap()).unwrap(),
                    serde_json::to_value(&disk).unwrap()
                );
                let last_opened = disk
                    .sessions
                    .iter()
                    .find(|entry| entry.id == target.id)
                    .unwrap()
                    .last_opened_at;
                if after_replacement {
                    assert!(last_opened >= target.last_opened_at);
                } else {
                    assert_eq!(
                        serde_json::to_value(&disk).unwrap(),
                        serde_json::to_value(&before).unwrap()
                    );
                }
                registry
                    .update_metadata(active.metadata.read().unwrap().clone())
                    .unwrap();
                assert_eq!(
                    metadata_commit_disk(&registry).active_session_id,
                    expected_id
                );
                assert_eq!(
                    metadata_commit_disk(&registry)
                        .sessions
                        .iter()
                        .find(|entry| entry.id == target.id)
                        .unwrap()
                        .last_opened_at,
                    last_opened
                );
                drop(active);
                drop(registry);
                let (reopened, active) =
                    SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
                assert_eq!(active.id(), expected_id);
                assert_eq!(reopened.active_session_id(), expected_id);
                drop(active);
                drop(reopened);
                std::fs::remove_dir_all(data_dir).unwrap();
            }
        }
    }

    fn metadata_commit_fault(after_replacement: bool) -> super::SessionMetadataFault {
        if after_replacement {
            super::SessionMetadataFault::AfterReplacement
        } else {
            super::SessionMetadataFault::BeforeReplacement
        }
    }

    fn metadata_commit_disk(registry: &SessionRegistry) -> super::SessionRegistrySnapshot {
        serde_json::from_slice(&std::fs::read(&registry.registry_path).unwrap()).unwrap()
    }

    fn metadata_commit_entry(
        snapshot: &super::SessionRegistrySnapshot,
        id: Uuid,
    ) -> serde_json::Value {
        serde_json::to_value(
            snapshot
                .sessions
                .iter()
                .find(|entry| entry.id == id)
                .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn metadata_commit_create_preserves_visible_entry_storage_and_names() {
        for after_replacement in [false, true] {
            for name in [None, Some(" \tSynthetic name\n ".to_owned())] {
                let data_dir =
                    std::env::temp_dir().join(format!("sniper-create-commit-{}", Uuid::new_v4()));
                let (registry, active) =
                    SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
                let before = std::fs::read(&registry.registry_path).unwrap();
                registry.fail_next_metadata_write(
                    super::SessionMetadataWrite::Create,
                    metadata_commit_fault(after_replacement),
                );
                let error = registry.create_session(name.clone()).unwrap_err();
                assert!(error.to_string().contains(if after_replacement {
                    "finalization"
                } else {
                    "before replacement"
                }));
                assert_eq!(registry.active_session_id(), active.id());
                let disk = metadata_commit_disk(&registry);
                let created = disk
                    .sessions
                    .iter()
                    .find(|entry| entry.id != active.id())
                    .cloned();
                assert_eq!(created.is_some(), after_replacement);
                assert_eq!(
                    registry.inner.read().unwrap().sessions.len(),
                    1 + usize::from(after_replacement)
                );
                if let Some(created) = created.as_ref() {
                    assert!(registry.contains_session(created.id));
                    assert_eq!(
                        created.name,
                        name.as_deref()
                            .map(str::trim)
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!(
                                "Session {}",
                                created
                                    .created_at
                                    .with_timezone(&chrono::Local)
                                    .format("%Y-%m-%d %H:%M")
                            ))
                    );
                    assert_eq!(created.created_at, created.updated_at);
                    assert_eq!(created.created_at, created.last_opened_at);
                    assert_eq!(
                        metadata_commit_entry(&registry.inner.read().unwrap(), created.id),
                        serde_json::to_value(created).unwrap()
                    );
                    let storage = registry.session_storage_path(created.id).unwrap();
                    assert!(super::snapshot_path(&storage).is_file());
                    std::fs::write(storage.join("synthetic-retained-marker"), b"kept").unwrap();
                    registry
                        .update_metadata(active.metadata.read().unwrap().clone())
                        .unwrap();
                    assert_eq!(
                        metadata_commit_entry(&metadata_commit_disk(&registry), created.id),
                        serde_json::to_value(created).unwrap()
                    );
                } else {
                    assert_eq!(std::fs::read(&registry.registry_path).unwrap(), before);
                    let storage_ids = std::fs::read_dir(&registry.root_dir)
                        .unwrap()
                        .filter_map(|entry| Uuid::parse_str(entry.ok()?.file_name().to_str()?).ok())
                        .collect::<Vec<_>>();
                    assert_eq!(storage_ids, vec![active.id()]);
                }
                assert!(!std::fs::read_dir(&registry.root_dir)
                    .unwrap()
                    .any(|entry| entry
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .contains(".tmp-")));
                let active_id = active.id();
                drop(active);
                drop(registry);
                let (reopened, active) =
                    SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
                assert_eq!(active.id(), active_id);
                assert_eq!(
                    reopened.inner.read().unwrap().sessions.len(),
                    1 + usize::from(after_replacement)
                );
                if let Some(created) = created {
                    assert_eq!(
                        metadata_commit_entry(&reopened.inner.read().unwrap(), created.id),
                        serde_json::to_value(&created).unwrap()
                    );
                    let storage = reopened.session_storage_path(created.id).unwrap();
                    assert_eq!(
                        std::fs::read(storage.join("synthetic-retained-marker")).unwrap(),
                        b"kept"
                    );
                }
                drop(active);
                drop(reopened);
                std::fs::remove_dir_all(data_dir).unwrap();
            }
        }
    }

    #[test]
    fn metadata_commit_update_preserves_visible_fields_across_writes_and_restart() {
        for after_replacement in [false, true] {
            for incoming_is_newer in [false, true] {
                let data_dir =
                    std::env::temp_dir().join(format!("sniper-update-commit-{}", Uuid::new_v4()));
                let (registry, active) =
                    SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
                let mut incoming = registry.create_session(Some("Before".to_owned())).unwrap();
                registry
                    .rename_session(incoming.id, "Registry-owned name")
                    .unwrap();
                registry.activate_session(incoming.id).unwrap();
                registry.activate_session(active.id()).unwrap();
                let existing = registry
                    .inner
                    .read()
                    .unwrap()
                    .sessions
                    .iter()
                    .find(|entry| entry.id == incoming.id)
                    .unwrap()
                    .clone();
                incoming.name = "Stale name".to_owned();
                incoming.created_at -= ChronoDuration::days(1);
                incoming.last_opened_at -= ChronoDuration::days(1);
                incoming.updated_at = existing.updated_at
                    + if incoming_is_newer {
                        ChronoDuration::hours(1)
                    } else {
                        -ChronoDuration::hours(1)
                    };
                incoming.request_count = 42;
                incoming.event_count = 7;
                let mut expected = existing.clone();
                if after_replacement {
                    expected.request_count = incoming.request_count;
                    expected.event_count = incoming.event_count;
                    expected.updated_at = existing.updated_at.max(incoming.updated_at);
                }
                let before = std::fs::read(&registry.registry_path).unwrap();
                registry.fail_next_metadata_write(
                    super::SessionMetadataWrite::Update,
                    metadata_commit_fault(after_replacement),
                );
                let error = registry.update_metadata(incoming).unwrap_err();
                assert!(error.to_string().contains(if after_replacement {
                    "finalization"
                } else {
                    "before replacement"
                }));
                let expected_value = serde_json::to_value(&expected).unwrap();
                assert_eq!(
                    metadata_commit_entry(&registry.inner.read().unwrap(), existing.id),
                    expected_value
                );
                assert_eq!(
                    metadata_commit_entry(&metadata_commit_disk(&registry), existing.id),
                    expected_value
                );
                if !after_replacement {
                    assert_eq!(std::fs::read(&registry.registry_path).unwrap(), before);
                }
                registry
                    .update_metadata(active.metadata.read().unwrap().clone())
                    .unwrap();
                assert_eq!(
                    metadata_commit_entry(&metadata_commit_disk(&registry), existing.id),
                    expected_value
                );
                let active_id = active.id();
                drop(active);
                drop(registry);
                let (reopened, active) =
                    SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
                assert_eq!(active.id(), active_id);
                // The target stays inactive: loading it would legitimately
                // recompute these synthetic counts from its empty snapshot.
                assert_eq!(
                    metadata_commit_entry(&reopened.inner.read().unwrap(), existing.id),
                    expected_value
                );
                drop(active);
                drop(reopened);
                std::fs::remove_dir_all(data_dir).unwrap();
            }
        }
    }

    fn metadata_commit_test_state() -> (std::path::PathBuf, crate::state::AppState) {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-state-metadata-commit-{}", Uuid::new_v4()));
        let state = crate::state::AppState::new(crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 32,
            max_transaction_entries: 32,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        (data_dir, state)
    }

    #[tokio::test]
    async fn metadata_commit_app_create_keeps_active_identity_on_registry_error() {
        for after_replacement in [false, true] {
            let (data_dir, state) = metadata_commit_test_state();
            let original = state.session().await;
            state.sessions.fail_next_metadata_write(
                super::SessionMetadataWrite::Create,
                metadata_commit_fault(after_replacement),
            );
            let error = state
                .create_session(Some("Synthetic inactive".to_owned()))
                .await
                .unwrap_err();
            assert!(error.to_string().contains(if after_replacement {
                "finalization"
            } else {
                "before replacement"
            }));
            assert!(std::sync::Arc::ptr_eq(&original, &state.session().await));
            assert_eq!(state.sessions.active_session_id(), original.id());
            let sessions = state.list_sessions().await;
            assert_eq!(sessions.len(), 1 + usize::from(after_replacement));
            let created = sessions
                .into_iter()
                .find(|session| session.id != original.id());
            if let Some(created) = created.as_ref() {
                assert!(!created.active);
                assert_eq!(created.name, "Synthetic inactive");
                let loaded = state.session_context_for_id(created.id).await.unwrap();
                assert_eq!(loaded.id(), created.id);
                assert!(super::snapshot_path(loaded.storage_dir()).is_file());
            }
            state.persist_active_session().await.unwrap();
            let config = state.config.clone();
            let active_id = original.id();
            drop(original);
            drop(state);
            let reopened = crate::state::AppState::new(config).unwrap();
            assert_eq!(reopened.active_session_summary().await.id, active_id);
            assert_eq!(
                reopened.sessions.summaries().len(),
                1 + usize::from(after_replacement)
            );
            if let Some(created) = created {
                assert!(reopened.sessions.contains_session(created.id));
                assert_eq!(
                    reopened
                        .session_context_for_id(created.id)
                        .await
                        .unwrap()
                        .summary(false)
                        .name,
                    "Synthetic inactive"
                );
            }
            drop(reopened);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[tokio::test]
    async fn metadata_commit_app_persist_keeps_snapshot_and_reports_registry_error() {
        for after_replacement in [false, true] {
            let (data_dir, state) = metadata_commit_test_state();
            let original = state.session().await;
            original
                .event_log
                .push(
                    crate::event_log::EventLevel::Info,
                    "synthetic",
                    "Saved event",
                    "Synthetic persisted data",
                )
                .await;
            state.sessions.fail_next_metadata_write(
                super::SessionMetadataWrite::Update,
                metadata_commit_fault(after_replacement),
            );
            let error = state.persist_active_session().await.unwrap_err();
            assert!(error.to_string().contains(if after_replacement {
                "finalization"
            } else {
                "before replacement"
            }));
            let expected_count = usize::from(after_replacement);
            assert_eq!(
                metadata_commit_entry(&state.sessions.inner.read().unwrap(), original.id())
                    ["event_count"],
                expected_count
            );
            assert_eq!(
                metadata_commit_entry(&metadata_commit_disk(&state.sessions), original.id())
                    ["event_count"],
                expected_count
            );
            // Snapshot persistence precedes the registry update, so even its
            // precommit failure cannot establish that the whole save was undone.
            let snapshot = super::load_session_snapshot(original.storage_dir(), 32, 32).unwrap();
            assert_eq!(snapshot.event_log.len(), 1);
            state
                .sessions
                .create_session(Some("Unrelated write".to_owned()))
                .unwrap();
            assert_eq!(
                metadata_commit_entry(&metadata_commit_disk(&state.sessions), original.id())
                    ["event_count"],
                expected_count
            );
            let config = state.config.clone();
            let active_id = original.id();
            drop(original);
            drop(state);
            let reopened = crate::state::AppState::new(config).unwrap();
            let active = reopened.session().await;
            assert_eq!(active.id(), active_id);
            let events = active.event_log.snapshot(None).await;
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].message, "Synthetic persisted data");
            assert_eq!(
                metadata_commit_entry(&reopened.sessions.inner.read().unwrap(), active_id)
                    ["event_count"],
                1
            );
            drop(active);
            drop(reopened);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[tokio::test]
    async fn create_session_does_not_publish_when_registry_write_fails() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-create-failure-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, _) = SessionRegistry::load_or_create(&data_dir, 100, 100).unwrap();
        let before_ids = registry
            .summaries()
            .into_iter()
            .map(|session| session.id)
            .collect::<HashSet<_>>();

        std::fs::remove_file(&registry.registry_path).unwrap();
        std::fs::create_dir(&registry.registry_path).unwrap();

        let error = registry
            .create_session(Some("Broken registry".to_string()))
            .unwrap_err();

        assert!(error.to_string().contains("failed to rename"));
        let after_ids = registry
            .summaries()
            .into_iter()
            .map(|session| session.id)
            .collect::<HashSet<_>>();
        assert_eq!(after_ids, before_ids);

        let session_dir_ids = std::fs::read_dir(&registry.root_dir)
            .unwrap()
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                if !path.is_dir() {
                    return None;
                }
                let name = path.file_name()?.to_str()?;
                uuid::Uuid::parse_str(name).ok()
            })
            .collect::<HashSet<_>>();
        assert_eq!(session_dir_ids, before_ids);
        let temp_files = std::fs::read_dir(&registry.root_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .count();
        assert_eq!(temp_files, 0);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn load_context_recovers_corrupt_snapshot_by_replaying_transaction_journal() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-snapshot-corrupt-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        active
            .store
            .insert(TransactionRecord::http(
                Utc::now(),
                "GET".to_string(),
                "https".to_string(),
                "journal.example:443".to_string(),
                "/from-journal".to_string(),
                Some(200),
                1,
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
                None,
                vec![],
                None,
                None,
            ))
            .await;
        std::fs::write(super::snapshot_path(active.storage_dir()), b"{not json")
            .expect("corrupt snapshot should be written");

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].host, "journal.example:443");
        let has_corrupt_backup = std::fs::read_dir(active.storage_dir())
            .unwrap()
            .any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".snapshot.corrupt-")
            });
        assert!(has_corrupt_backup);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn load_context_recovers_snapshot_directory_by_replaying_transaction_journal() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-snapshot-directory-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        active
            .store
            .insert(TransactionRecord::http(
                Utc::now(),
                "GET".to_string(),
                "https".to_string(),
                "snapshot-dir.example:443".to_string(),
                "/from-journal".to_string(),
                Some(200),
                1,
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
                None,
                vec![],
                None,
                None,
            ))
            .await;
        let snapshot_path = super::snapshot_path(active.storage_dir());
        let _ = std::fs::remove_file(&snapshot_path);
        std::fs::create_dir(&snapshot_path).expect("snapshot directory should be created");

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].host, "snapshot-dir.example:443");
        assert!(!snapshot_path.is_dir());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn load_context_stops_at_corrupt_complete_transaction_journal_line() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-corrupt-line-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let storage_dir = active.storage_dir().to_path_buf();
        let journal_path = super::transaction_journal_path(&storage_dir);
        let mut journal = Vec::new();
        serde_json::to_writer(
            &mut journal,
            &TransactionJournalEntry::Insert {
                record: TransactionRecord::http(
                    Utc::now(),
                    "GET".to_string(),
                    "https".to_string(),
                    "valid-journal.example:443".to_string(),
                    "/valid".to_string(),
                    Some(200),
                    1,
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
                    None,
                    vec![],
                    None,
                    None,
                ),
            },
        )
        .unwrap();
        journal.extend_from_slice(b"\n{not json}\n");
        std::fs::write(&journal_path, journal).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].host, "valid-journal.example:443");
        let has_corrupt_backup = std::fs::read_dir(&storage_dir).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".transactions.journal.corrupt-")
        });
        assert!(has_corrupt_backup);
        assert_eq!(std::fs::metadata(&journal_path).unwrap().len(), 0);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Of 25,000 connections the newest 20,000 are kept, and after a load the last
    // was number 20,000, which another has.
    #[tokio::test]
    async fn websockets_keep_their_numbers_after_a_load_from_the_journal() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-ws-numbers-{}", uuid::Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 2, 2).unwrap();
        for _ in 0..3 {
            let record = WebSocketSessionRecord {
                id: Uuid::new_v4(),
                sequence: 0,
                started_at: Utc::now(),
                closed_at: Some(Utc::now()),
                duration_ms: None,
                scheme: "wss".to_string(),
                host: "example.com".to_string(),
                path: "/socket".to_string(),
                status: Some(101),
                request: MessageRecord::from_headers_and_body(&http::HeaderMap::new(), &[], 1024),
                response: None,
                frames: Vec::new(),
                notes: Vec::new(),
            };
            active.open_websocket_capture(record).await.unwrap();
        }
        active.settle_journals().await.unwrap();
        let numbers = |rows: Vec<WebSocketSessionRecord>| {
            rows.iter().map(|row| row.sequence).collect::<Vec<_>>()
        };
        let before = numbers(active.websockets.snapshot(None).await);
        assert_eq!(before, [3, 2]);
        let loaded = registry.load_context(active.id()).unwrap();
        assert_eq!(numbers(loaded.websockets.snapshot(None).await), before);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Each full save wrote every WebSocket frame again, hundreds of megabytes,
    // also when none had come since the last.
    #[tokio::test]
    async fn a_full_save_writes_the_frames_only_when_one_came() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let (id, path) = (session.id(), super::snapshot_path(session.storage_dir()));
        let socket = Uuid::new_v4();
        let record: WebSocketSessionRecord = serde_json::from_value(serde_json::json!({
            "id": socket, "started_at": "2026-01-01T00:00:00Z", "scheme": "wss",
            "host": "example.com", "path": "/socket", "request": { "headers": [] }
        }))
        .unwrap();
        session.open_websocket_capture(record).await.unwrap();
        let send = async |body: &str| {
            let frame = WebSocketFrameRecord {
                index: 0,
                captured_at: Utc::now(),
                direction: WebSocketFrameDirection::ServerToClient,
                kind: WebSocketFrameKind::Text,
                body_preview: body.into(),
                body_encoding: BodyEncoding::Utf8,
                body_size: body.len(),
                preview_truncated: false,
            };
            let appended = session
                .append_websocket_capture_frames(socket, vec![frame])
                .await;
            assert!(appended.unwrap());
        };
        send("the frame AAAA").await;
        session.fuzzer.insert(attack(1, 3)).await;
        // Puts other bytes in the file, which a save must have written since if
        // they are gone. The time of writing would tell on them.
        let swap = |from: &str, to: &str| {
            let written = std::fs::metadata(&path).unwrap().modified().unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(text.contains(from), "{from}");
            std::fs::write(&path, text.replace(from, to)).unwrap();
            let file = std::fs::OpenOptions::new().write(true).open(&path);
            file.unwrap().set_modified(written).unwrap();
        };
        let has = |text: &str| std::fs::read_to_string(&path).unwrap().contains(text);
        session.persist().await.unwrap();
        swap("AAAA", "BBBB");
        for title in ["a long title of a line that comes first", "short"] {
            let level = crate::event_log::EventLevel::Info;
            session.event_log.push(level, "test", title, "").await;
            session.persist().await.unwrap();
            assert!(has("BBBB") && has(title), "the frames were written again");
            let saved: super::StoredSessionSnapshot =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved.websockets[0].frames.len(), 1);
            assert_eq!(attacks_of(&saved.fuzzer_attacks), [(1, 3)]);
        }

        // Whatever is new or not as it was left is written whole.
        send("the frame CCCC").await;
        session.persist().await.unwrap();
        assert!(has("AAAA") && has("CCCC") && !has("BBBB"));
        swap("AAAA", "BBBB");
        session.fuzzer.insert(attack(2, 1)).await;
        session.persist().await.unwrap();
        assert!(has("AAAA") && has(&Uuid::from_u128(2).to_string()));
        std::fs::write(&path, b"{}").unwrap();
        session.persist().await.unwrap();
        assert!(has("AAAA") && has("CCCC"));
        std::fs::remove_file(&path).unwrap();
        session.persist().await.unwrap();

        let loaded = registry.load_context(id).unwrap();
        let loaded = loaded.websockets.get(socket).await.unwrap();
        let bodies: Vec<_> = loaded
            .frames
            .iter()
            .map(|frame| &frame.body_preview[..])
            .collect();
        assert_eq!(bodies, ["the frame AAAA", "the frame CCCC"]);
        drop((session, registry));
        std::fs::remove_dir_all(root).unwrap();
    }

    // Each row that came during the wait asked for a save of its own, and got the
    // whole file written a second time right behind the first.
    #[tokio::test]
    async fn a_full_save_is_under_way_while_it_waits_for_its_turn() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-save-turn-{}", uuid::Uuid::new_v4()));
        let (_registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let busy = active.mutation_guard().await;
        let save = active.persist();
        tokio::pin!(save);
        let soon = std::time::Duration::from_millis(20);
        assert!(tokio::time::timeout(soon, &mut save).await.is_err());
        assert!(active.full_save_under_way());
        drop(busy);
        save.await.unwrap();
        assert!(!active.full_save_under_way());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Too many open files stopped the load of a journal, for one. What it had was
    // gone from the history, though it was all there a moment later.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_journal_that_cannot_be_read_now_is_not_set_aside() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-journal-now-{}", uuid::Uuid::new_v4()));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let row = overview_record("GET", "journaled.example.com", "/", 0);
        active.store.insert(row).await;
        active.settle_journals().await.unwrap();
        let dir = active.storage_dir().to_path_buf();
        // A load passes by a journal of no length, as a socket is, unless a
        // checkpoint is beside it.
        std::fs::write(dir.join("transactions.journal.checkpoint"), "").unwrap();
        for name in ["transactions.journal", "websockets.journal"] {
            let (journal, away) = (dir.join(name), dir.join("away"));
            std::fs::rename(&journal, &away).unwrap();
            // Whoever runs the test may read any file, but nobody opens a socket.
            let socket = std::env::temp_dir().join(format!("s{:x}", std::process::id()));
            drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
            std::fs::rename(&socket, &journal).unwrap();
            let refused = registry.load_context(active.id()).err().unwrap();
            assert!(format!("{refused:#}").contains(name), "{refused:#}");
            std::fs::remove_file(&journal).unwrap();
            std::fs::rename(&away, &journal).unwrap();
        }
        let loaded = registry.load_context(active.id()).unwrap();
        assert_eq!(loaded.store.len().await, 1);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn transaction_journal_replay_moves_directory_aside() {
        let storage_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-directory-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&storage_dir).unwrap();
        let journal_path = super::transaction_journal_path(&storage_dir);
        std::fs::create_dir(&journal_path).unwrap();

        let mut order = Vec::new();
        let mut records = HashMap::new();
        let mut seen = HashSet::new();
        let mut replayed = HashSet::new();
        let mut backfill_order = VecDeque::new();
        let mut backfill_records = HashMap::new();
        let mut transaction_event_sequence = 0;
        super::replay_transaction_journal_file(
            &journal_path,
            None,
            &mut order,
            &mut records,
            &mut seen,
            &mut replayed,
            &mut backfill_order,
            &mut backfill_records,
            None,
            100,
            true,
            &mut transaction_event_sequence,
            &mut HashMap::new(),
            &mut false,
        )
        .expect("directory journal should be moved aside");

        assert!(order.is_empty());
        assert_eq!(transaction_event_sequence, 0);
        assert!(!journal_path.exists());
        let has_corrupt_backup = std::fs::read_dir(&storage_dir).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".transactions.journal.corrupt-")
        });
        assert!(has_corrupt_backup);

        let _ = std::fs::remove_dir_all(storage_dir);
    }

    #[tokio::test]
    async fn registry_persists_workspace_state() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-workspace-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let request = EditableRequest {
            scheme: "https".to_string(),
            host: "example.com".to_string(),
            method: "POST".to_string(),
            path: "/login".to_string(),
            headers: vec![],
            body: "{\"name\":\"demo\"}".to_string(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };

        active
            .workspace
            .replace_snapshot(WorkspaceStateSnapshot {
                revision: 0,
                replay: ReplayWorkspaceState {
                    tabs: vec![
                        ReplayTabState {
                            id: "tab-1".to_string(),
                            sequence: 1,
                            custom_label: "Login replay".to_string(),
                            base_request: Some(request.clone()),
                            source_transaction_id: None,
                            notice: "Saved".to_string(),
                            request_text: "POST /login HTTP/1.1".to_string(),
                            response_record: None,
                            target_scheme: "https".to_string(),
                            target_host: "example.com".to_string(),
                            target_port: "443".to_string(),
                            history_entries: vec![ReplayHistoryEntryState {
                                request: Some(request.clone()),
                                request_text: "POST /login HTTP/1.1".to_string(),
                                http_version_mode: "HTTP/2".to_string(),
                                response_record: None,
                                response_record_id: None,
                                notice: "Saved".to_string(),
                                target_scheme: "https".to_string(),
                                target_host: "example.com".to_string(),
                                target_port: "443".to_string(),
                            }],
                            history_index: Some(0),
                            ..Default::default()
                        },
                        ReplayTabState {
                            id: "11111111-1111-4111-8111-111111111111".to_string(),
                            tab_type: "websocket".to_string(),
                            sequence: 2,
                            custom_label: "Chat socket".to_string(),
                            ws_scheme: "wss".to_string(),
                            ws_host: "socket.example.com".to_string(),
                            ws_port: serde_json::json!(443),
                            ws_path: "/stream".to_string(),
                            ws_handshake_text: "Authorization: Bearer test".to_string(),
                            ws_editor_text: "{\"type\":\"ping\"}".to_string(),
                            ws_message_type: "binary".to_string(),
                            ws_editor_body_encoded: true,
                            ws_setup_queue: vec![serde_json::json!({
                                "label": "subscribe",
                                "body": "{\"op\":\"subscribe\"}",
                                "autoSend": true,
                                "sent": true
                            })],
                            ws_frames: vec![WsReplayFrame {
                                index: 0,
                                captured_at: Utc::now().to_rfc3339(),
                                direction: WebSocketFrameDirection::ClientToServer,
                                kind: WebSocketFrameKind::Text,
                                body: "{\"op\":\"subscribe\"}".to_string(),
                                body_encoding: BodyEncoding::Utf8,
                                body_size: 18,
                                preview_truncated: false,
                                connected_at: None,
                            }],
                            ..Default::default()
                        },
                    ],
                    active_tab_id: Some("tab-1".to_string()),
                    tab_sequence: 2,
                    ..ReplayWorkspaceState::default()
                },
                fuzzer: FuzzerWorkspaceState {
                    base_request: Some(request.clone()),
                    source_transaction_id: None,
                    target: Some(crate::model::RequestTargetOverride {
                        scheme: "https".to_string(),
                        host: "override.example.com".to_string(),
                        port: "8443".to_string(),
                    }),
                    target_request_authority: Some("https://example.com".to_string()),
                    notice: "Ready".to_string(),
                    request_text: "POST /login HTTP/1.1".to_string(),
                    payloads_text: "admin\nuser".to_string(),
                    ..FuzzerWorkspaceState::default()
                },
                ..Default::default()
            })
            .await;

        active.persist().await.unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let workspace = loaded.workspace.snapshot().await;
        assert_eq!(workspace.replay.tabs.len(), 2);
        assert_eq!(workspace.replay.active_tab_id.as_deref(), Some("tab-1"));
        assert_eq!(
            workspace
                .replay
                .tabs
                .first()
                .map(|tab| tab.custom_label.as_str()),
            Some("Login replay")
        );
        assert_eq!(workspace.fuzzer.notice, "Ready");
        assert_eq!(workspace.fuzzer.payloads_text, "admin\nuser");
        assert_eq!(
            workspace.fuzzer.target.as_ref().map(|target| (
                target.scheme.as_str(),
                target.host.as_str(),
                target.port.as_str()
            )),
            Some(("https", "override.example.com", "8443"))
        );
        assert_eq!(
            workspace
                .replay
                .tabs
                .first()
                .and_then(|tab| tab.history_index),
            Some(0)
        );
        assert_eq!(
            workspace
                .replay
                .tabs
                .first()
                .and_then(|tab| tab.base_request.as_ref())
                .map(|value| value.host.as_str()),
            Some("example.com")
        );
        assert_eq!(
            workspace
                .replay
                .tabs
                .first()
                .and_then(|tab| tab.history_entries.first())
                .map(|entry| entry.target_port.as_str()),
            Some("443")
        );
        assert_eq!(
            workspace
                .replay
                .tabs
                .first()
                .and_then(|tab| tab.history_entries.first())
                .map(|entry| entry.http_version_mode.as_str()),
            Some("HTTP/2")
        );
        let ws_tab = workspace
            .replay
            .tabs
            .iter()
            .find(|tab| tab.id == "11111111-1111-4111-8111-111111111111")
            .expect("websocket replay tab should persist");
        assert_eq!(ws_tab.tab_type, "websocket");
        assert_eq!(ws_tab.ws_editor_text, "{\"type\":\"ping\"}");
        assert_eq!(ws_tab.ws_message_type, "binary");
        assert!(ws_tab.ws_editor_body_encoded);
        assert_eq!(
            ws_tab
                .ws_setup_queue
                .first()
                .and_then(|item| item.get("sent"))
                .and_then(|value| value.as_bool()),
            Some(true)
        );
        assert_eq!(ws_tab.ws_frames.len(), 1);
        assert_eq!(ws_tab.ws_frames[0].body, "{\"op\":\"subscribe\"}");
    }

    #[test]
    fn stored_snapshot_accepts_legacy_replay_history_without_request() {
        let snapshot: super::StoredSessionSnapshot = serde_json::from_value(serde_json::json!({
            "workspace": {
                "replay": {
                    "tabs": [{
                        "id": "tab-legacy",
                        "sequence": 1,
                        "base_request": {
                            "scheme": "https",
                            "host": "example.com",
                            "method": "GET",
                            "path": "/",
                            "headers": [],
                            "body": "",
                            "body_encoding": "utf8",
                            "preview_truncated": false
                        },
                        "history_entries": [{
                            "request_text": "GET /legacy HTTP/1.1",
                            "notice": "saved before request snapshots"
                        }]
                    }],
                    "active_tab_id": "tab-legacy",
                    "tab_sequence": 1
                }
            }
        }))
        .expect("legacy workspace snapshot should deserialize");

        let entry = snapshot.workspace.replay.tabs[0]
            .history_entries
            .first()
            .expect("history entry should survive");
        assert!(entry.request.is_none());
        assert_eq!(entry.request_text, "GET /legacy HTTP/1.1");
    }

    #[test]
    fn stored_snapshot_accepts_replay_base_request_missing_body_metadata() {
        let snapshot: super::StoredSessionSnapshot = serde_json::from_value(serde_json::json!({
            "workspace": {
                "replay": {
                    "tabs": [{
                        "id": "tab-partial",
                        "sequence": 1,
                        "base_request": {
                            "scheme": "https",
                            "host": "example.com",
                            "method": "GET",
                            "path": "/",
                            "headers": [{ "name": "host", "value": "example.com" }]
                        }
                    }],
                    "active_tab_id": "tab-partial",
                    "tab_sequence": 1
                }
            }
        }))
        .expect("partial replay base request should not break snapshot parsing");

        let request = snapshot.workspace.replay.tabs[0]
            .base_request
            .as_ref()
            .expect("base request should survive");
        assert_eq!(request.body, "");
        assert_eq!(request.body_encoding, BodyEncoding::Utf8);
        assert!(!request.preview_truncated);
    }

    #[tokio::test]
    async fn registry_restores_oast_store_config_from_runtime_snapshot() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-oast-config-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        active
            .runtime
            .update(RuntimeSettingsUpdate {
                oast_enabled: Some(true),
                oast_server_url: Some("https://oast.example.test".to_string()),
                oast_token: Some("token-a".to_string()),
                oast_polling_interval_secs: Some(11),
                oast_provider: Some(OastProvider::Interactsh),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        active.persist().await.unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let config = loaded.oast.get_config().await;

        assert!(config.enabled);
        assert_eq!(config.server_url, "https://oast.example.test");
        assert_eq!(config.token, "token-a");
        assert_eq!(config.polling_interval_secs, 11);
        assert_eq!(config.provider, OastProvider::Interactsh);
    }

    #[tokio::test]
    async fn registry_persists_scanner_config() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-scanner-config-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let mut config = ScannerConfig {
            enabled: false,
            ..ScannerConfig::default()
        };
        config.rules.insert("jwt".to_string(), false);
        active.scanner.update_config(config).await;
        active.persist().await.unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.scanner.get_config().await;
        assert!(!restored.enabled);
        assert_eq!(restored.rules.get("jwt"), Some(&false));
    }

    #[test]
    fn stored_snapshot_accepts_partial_scanner_config() {
        let snapshot: super::StoredSessionSnapshot = serde_json::from_value(serde_json::json!({
            "scanner_config": {
                "enabled": false
            }
        }))
        .expect("legacy scanner config should not break session snapshot parsing");

        assert!(!snapshot.scanner_config.enabled);
        assert!(snapshot.scanner_config.custom_rules.is_empty());
        assert_eq!(snapshot.scanner_config.rules.get("jwt"), Some(&true));
    }

    #[test]
    fn missing_scanner_findings_are_recovered_from_restored_transactions() {
        let request = MessageRecord {
            headers: vec![],
            body_preview: String::new(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 0,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: None,
            content_decoded: false,
        };
        let response = MessageRecord {
            headers: vec![HeaderRecord {
                name: "content-type".to_string(),
                value: "text/html".to_string(),
            }],
            body_preview: "<html><body>ok</body></html>".to_string(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 28,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: Some("text/html".to_string()),
            content_decoded: false,
        };
        let record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "example.test".to_string(),
            "/".to_string(),
            Some(200),
            1,
            request,
            Some(response),
            Vec::new(),
            None,
            None,
        );

        let recovered_record_ids = HashSet::from([record.id]);
        let findings = super::recover_missing_scanner_findings(
            Uuid::nil(),
            Vec::new(),
            &[record],
            &recovered_record_ids,
            0,
            &ScannerConfig::default(),
            100,
            |_| None,
        );

        assert!(findings
            .iter()
            .any(|finding| finding.title == "Missing Content-Security-Policy"));
    }

    #[tokio::test]
    async fn journal_scanner_recovery_does_not_resurrect_cleared_snapshot_findings() {
        fn html_record(host: &str, sequence: u64) -> TransactionRecord {
            let request = MessageRecord {
                headers: vec![],
                body_preview: String::new(),
                body_encoding: BodyEncoding::Utf8,
                body_size: 0,
                decoded_body_size: None,
                preview_truncated: false,
                content_type: None,
                content_decoded: false,
            };
            let response = MessageRecord {
                headers: vec![HeaderRecord {
                    name: "content-type".to_string(),
                    value: "text/html".to_string(),
                }],
                body_preview: "<html><body>journal</body></html>".to_string(),
                body_encoding: BodyEncoding::Utf8,
                body_size: 33,
                decoded_body_size: None,
                preview_truncated: false,
                content_type: Some("text/html".to_string()),
                content_decoded: false,
            };
            let mut record = TransactionRecord::http(
                Utc::now(),
                "GET".to_string(),
                "https".to_string(),
                host.to_string(),
                "/".to_string(),
                Some(200),
                sequence,
                request,
                Some(response),
                Vec::new(),
                None,
                None,
            );
            record.sequence = sequence;
            record
        }

        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-scanner-journal-recovery-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let storage_dir = registry.session_storage_path(active.id()).unwrap();

        let cleared_record = html_record("cleared.example", 1);
        let cleared_record_id = cleared_record.id;
        let journal_record = html_record("journal.example", 2);
        let journal_record_id = journal_record.id;

        let snapshot = super::StoredSessionSnapshot {
            transactions: vec![cleared_record],
            scanner_findings: Vec::new(),
            scanner_config: ScannerConfig {
                custom_rules: vec![CustomRule {
                    id: "journal-body".to_string(),
                    name: "Journal body".to_string(),
                    enabled: true,
                    target: "response_body".to_string(),
                    header_name: String::new(),
                    pattern: "journal".to_string(),
                    severity: Severity::Info,
                    category: "custom".to_string(),
                    description: String::new(),
                }],
                ..ScannerConfig::default()
            },
            ..Default::default()
        };
        super::write_json(&super::snapshot_path(&storage_dir), &snapshot).unwrap();

        let journal_path = super::transaction_journal_path(&storage_dir);
        let mut lines = Vec::new();
        serde_json::to_writer(
            &mut lines,
            &TransactionJournalEntry::Insert {
                record: journal_record,
            },
        )
        .unwrap();
        lines.push(b'\n');
        std::fs::write(&journal_path, lines).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let records = loaded.store.snapshot(Some(32)).await;
        assert!(records.iter().any(|record| record.id == journal_record_id));
        assert!(records.iter().any(|record| record.id == cleared_record_id));

        let findings = loaded.scanner.snapshot(Some(32)).await;

        assert!(findings
            .iter()
            .any(|finding| finding.record_id == journal_record_id));
        assert!(!findings
            .iter()
            .any(|finding| finding.record_id == cleared_record_id));
        assert_eq!(std::fs::metadata(&journal_path).unwrap().len(), 0);

        let reloaded = registry.load_context(active.id()).unwrap();
        let reloaded_findings = reloaded.scanner.snapshot(Some(32)).await;
        assert!(reloaded_findings
            .iter()
            .any(|finding| finding.record_id == journal_record_id));
        assert!(!reloaded_findings
            .iter()
            .any(|finding| finding.record_id == cleared_record_id));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    fn html_page(host: &str) -> TransactionRecord {
        let mut headers = http::HeaderMap::new();
        headers.insert("content-type", "text/html".parse().unwrap());
        TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            host.to_string(),
            "/".to_string(),
            Some(200),
            1,
            MessageRecord::from_headers_and_body(&http::HeaderMap::new(), &[], 1024),
            Some(MessageRecord::from_headers_and_body(
                &headers,
                b"<html><body>page</body></html>",
                1024,
            )),
            Vec::new(),
            None,
            None,
        )
    }

    #[test]
    fn copies_of_one_recovered_issue_do_not_push_out_saved_findings() {
        let config = ScannerConfig::default();
        let pages: Vec<_> = (0..50).map(|_| html_page("example.com")).collect();
        let ids: HashSet<_> = pages.iter().map(|page| page.id).collect();
        let issues = crate::scanner::scan_transaction(&pages[0], &config);
        assert!(issues.len() > 1);
        // The first page's findings are saved, with one of each kind that no
        // scan of the journal makes again.
        let saved = |rule_id: String, title: &str| ScannerFinding {
            id: Uuid::new_v4(),
            record_id: Uuid::new_v4(),
            rule_id,
            title: title.to_string(),
            ..issues[0].clone()
        };
        let agent = saved(
            format!("{}codex", crate::scanner::AGENT_RULE_PREFIX),
            "agent",
        );
        let active = saved(
            format!("{}cve", crate::templates::ACTIVE_RULE_PREFIX),
            "active",
        );
        let old = saved(String::new(), "old");
        let mut findings = issues.clone();
        findings.extend([agent.clone(), old.clone(), active.clone()]);
        let recover = |max_entries| -> Vec<Uuid> {
            super::recover_missing_scanner_findings(
                Uuid::nil(),
                findings.clone(),
                &pages,
                &ids,
                0,
                &config,
                max_entries,
                |_| None,
            )
            .iter()
            .map(|finding| finding.id)
            .collect()
        };
        // Every other page has the issues that are listed, so nothing changes.
        let all: Vec<_> = findings.iter().map(|finding| finding.id).collect();
        assert_eq!(recover(all.len()), all);

        // Issues of another site come first, and the cap takes from the end what
        // the scanner can find again.
        let mut pages = pages;
        pages.push(html_page("example.org"));
        let ids: HashSet<_> = pages.iter().map(|page| page.id).collect();
        let cut = super::recover_missing_scanner_findings(
            Uuid::nil(),
            findings.clone(),
            &pages,
            &ids,
            0,
            &config,
            issues.len() + 2,
            |_| None,
        );
        assert_eq!(cut.len(), issues.len() + 2);
        assert!(cut[..issues.len()]
            .iter()
            .all(|finding| finding.host == "example.org"));
        assert_eq!(
            [cut[issues.len()].id, cut[issues.len() + 1].id],
            [agent.id, active.id]
        );
    }

    #[test]
    fn recovered_scanner_findings_evict_older_persisted_findings_at_capacity() {
        let request = MessageRecord {
            headers: vec![],
            body_preview: String::new(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 0,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: None,
            content_decoded: false,
        };
        let response = MessageRecord {
            headers: vec![HeaderRecord {
                name: "content-type".to_string(),
                value: "text/html".to_string(),
            }],
            body_preview: "<html><body>restored</body></html>".to_string(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 34,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: Some("text/html".to_string()),
            content_decoded: false,
        };
        let restored_record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "new.example".to_string(),
            "/".to_string(),
            Some(200),
            2,
            request,
            Some(response),
            Vec::new(),
            None,
            None,
        );
        let old_finding = ScannerFinding {
            id: Uuid::new_v4(),
            record_id: Uuid::new_v4(),
            found_at: Utc::now(),
            rule_id: String::new(),
            severity: crate::scanner::Severity::Low,
            category: "old".to_string(),
            title: "Old persisted finding".to_string(),
            detail: String::new(),
            evidence: String::new(),
            scheme: String::new(),
            host: "old.example".to_string(),
            path: "/".to_string(),
            location: None,
            check: None,
            steps: None,
            hidden: false,
            also_at: Vec::new(),
            digest: String::new(),
            edit: None,
        };

        let recovered_record_ids = HashSet::from([restored_record.id]);
        let findings = super::recover_missing_scanner_findings(
            Uuid::nil(),
            vec![old_finding],
            &[restored_record],
            &recovered_record_ids,
            0,
            &ScannerConfig::default(),
            1,
            |_| None,
        );

        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].host, "new.example");
        assert_ne!(findings[0].title, "Old persisted finding");
    }

    #[test]
    fn stored_snapshot_accepts_legacy_websocket_without_collections() {
        let snapshot: super::StoredSessionSnapshot = serde_json::from_value(serde_json::json!({
            "websockets": [{
                "id": "00000000-0000-0000-0000-00000000a001",
                "started_at": "2026-01-01T00:00:00Z",
                "scheme": "wss",
                "host": "socket.example.com",
                "path": "/events",
                "request": {
                    "headers": [{ "name": "host", "value": "socket.example.com" }]
                }
            }]
        }))
        .expect("legacy websocket session should not break snapshot parsing");

        let websocket = snapshot
            .websockets
            .first()
            .expect("websocket should survive");
        assert!(websocket.frames.is_empty());
        assert!(websocket.notes.is_empty());
        assert_eq!(websocket.request.body_encoding, BodyEncoding::Utf8);
        assert_eq!(websocket.summary().frame_count, 0);
    }

    #[test]
    fn metadata_count_repair_respects_max_entries_for_capped_stores() {
        let mut snapshot: super::StoredSessionSnapshot =
            serde_json::from_value(serde_json::json!({
                "transactions": [
                    {
                        "id": "00000000-0000-0000-0000-00000000c101",
                        "started_at": "2026-01-01T00:00:00Z",
                        "method": "GET",
                        "scheme": "https",
                        "host": "one.example",
                        "path": "/one",
                        "status": 200,
                        "request": { "headers": [] }
                    },
                    {
                        "id": "00000000-0000-0000-0000-00000000c102",
                        "started_at": "2026-01-01T00:00:01Z",
                        "method": "GET",
                        "scheme": "https",
                        "host": "two.example",
                        "path": "/two",
                        "status": 200,
                        "request": { "headers": [] }
                    }
                ],
                "websockets": [
                    {
                        "id": "00000000-0000-0000-0000-00000000c201",
                        "started_at": "2026-01-01T00:00:00Z",
                        "scheme": "wss",
                        "host": "socket-one.example",
                        "path": "/ws",
                        "request": { "headers": [] }
                    },
                    {
                        "id": "00000000-0000-0000-0000-00000000c202",
                        "started_at": "2026-01-01T00:00:01Z",
                        "scheme": "wss",
                        "host": "socket-two.example",
                        "path": "/ws",
                        "request": { "headers": [] }
                    }
                ],
                "event_log": [
                    {
                        "id": "00000000-0000-0000-0000-00000000c301",
                        "captured_at": "2026-01-01T00:00:00Z",
                        "level": "info",
                        "source": "test",
                        "title": "one",
                        "message": "one"
                    },
                    {
                        "id": "00000000-0000-0000-0000-00000000c302",
                        "captured_at": "2026-01-01T00:00:01Z",
                        "level": "info",
                        "source": "test",
                        "title": "two",
                        "message": "two"
                    }
                ],
                "fuzzer_attacks": [
                    {
                        "id": "00000000-0000-0000-0000-00000000c401",
                        "started_at": "2026-01-01T00:00:00Z",
                        "completed_at": "2026-01-01T00:00:01Z",
                        "status": "completed",
                        "template": {
                            "scheme": "https",
                            "host": "one.example",
                            "method": "GET",
                            "path": "/"
                        }
                    },
                    {
                        "id": "00000000-0000-0000-0000-00000000c402",
                        "started_at": "2026-01-01T00:00:01Z",
                        "completed_at": "2026-01-01T00:00:02Z",
                        "status": "completed",
                        "template": {
                            "scheme": "https",
                            "host": "two.example",
                            "method": "GET",
                            "path": "/"
                        }
                    }
                ]
            }))
            .expect("snapshot should deserialize");
        snapshot.match_replace_rules = (0..=crate::match_replace::MAX_MATCH_REPLACE_RULES)
            .map(|index| MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                id: Uuid::new_v4(),
                enabled: true,
                description: format!("rule {index}"),
                scope: MatchReplaceScope::Request,
                target: MatchReplaceTarget::Path,
                search: "/old".to_string(),
                replace: "/new".to_string(),
                regex: false,
                case_sensitive: false,
                host_pattern: String::new(),
                path_pattern: String::new(),
                script: None,
                used_in: None,
            })
            .collect();
        let mut metadata = super::default_session_metadata("counts");

        assert!(super::update_metadata_counts_from_snapshot(
            &mut metadata,
            &snapshot,
            1,
            1
        ));

        assert_eq!(metadata.request_count, 2);
        assert_eq!(metadata.websocket_count, 2);
        assert_eq!(metadata.event_count, 1);
        assert_eq!(metadata.fuzzer_count, 1);
        assert_eq!(
            metadata.rule_count,
            crate::match_replace::MAX_MATCH_REPLACE_RULES
        );
    }

    #[tokio::test]
    async fn session_restore_drops_invalid_sequence_definitions() {
        let storage_dir = std::env::temp_dir().join(format!(
            "sniper-invalid-sequence-restore-{}",
            uuid::Uuid::new_v4()
        ));
        let invalid = SequenceDefinition {
            id: Uuid::new_v4(),
            name: "Invalid restored sequence".to_string(),
            steps: vec![SequenceStep {
                id: Uuid::new_v4(),
                label: "extract".to_string(),
                request: EditableRequest {
                    scheme: "https".to_string(),
                    host: "example.com".to_string(),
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
                    pattern: "(".to_string(),
                    group: 1,
                }],
            }],
        };
        let valid_id = Uuid::new_v4();
        let valid = SequenceDefinition {
            id: valid_id,
            name: "Valid restored sequence".to_string(),
            steps: Vec::new(),
        };
        let snapshot = super::StoredSessionSnapshot {
            sequence_definitions: vec![invalid, valid],
            ..super::StoredSessionSnapshot::default()
        };

        let session = super::SessionContext::from_snapshot_read_only(
            super::default_session_metadata("sequence restore"),
            storage_dir.clone(),
            100,
            100,
            100,
            snapshot,
        );

        let definitions = session.sequence.list_definitions().await;
        assert_eq!(definitions.len(), 1);
        assert_eq!(definitions[0].id, valid_id);

        let _ = std::fs::remove_dir_all(storage_dir);
    }

    #[test]
    fn stored_snapshot_accepts_legacy_transaction_without_optional_metadata() {
        let snapshot: super::StoredSessionSnapshot = serde_json::from_value(serde_json::json!({
            "transactions": [{
                "id": "00000000-0000-0000-0000-00000000b101",
                "started_at": "2026-01-01T00:00:00Z",
                "method": "GET",
                "scheme": "https",
                "host": "example.com",
                "path": "/legacy",
                "status": 200,
                "request": {
                    "headers": [{ "name": "host", "value": "example.com" }]
                }
            }]
        }))
        .expect("legacy transaction should not break snapshot parsing");

        let transaction = snapshot
            .transactions
            .first()
            .expect("transaction should survive");
        assert!(matches!(transaction.kind, crate::model::TrafficKind::Http));
        assert_eq!(transaction.duration_ms, 0);
        assert!(transaction.notes.is_empty());
        assert_eq!(transaction.summary().note_count, 0);
    }

    #[tokio::test]
    async fn registry_persists_http_history_transactions() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-transactions-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let request = MessageRecord {
            headers: vec![HeaderRecord {
                name: "host".to_string(),
                value: "example.com".to_string(),
            }],
            body_preview: "{\"hello\":\"world\"}".to_string(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 17,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: Some("application/json".to_string()),
            content_decoded: false,
        };
        let response = MessageRecord {
            headers: vec![HeaderRecord {
                name: "content-type".to_string(),
                value: "application/json".to_string(),
            }],
            body_preview: "{\"ok\":true}".to_string(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 11,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: Some("application/json".to_string()),
            content_decoded: false,
        };

        active
            .store
            .insert(TransactionRecord::http(
                Utc::now(),
                "POST".to_string(),
                "https".to_string(),
                "example.com:443".to_string(),
                "/api/login".to_string(),
                Some(201),
                42,
                request,
                Some(response),
                vec!["persisted".to_string()],
                None,
                None,
            ))
            .await;

        let metadata = active.persist().await.unwrap();
        registry.update_metadata(metadata).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].method, "POST");
        assert_eq!(restored[0].scheme, "https");
        assert_eq!(restored[0].host, "example.com:443");
        assert_eq!(restored[0].path, "/api/login");
        assert_eq!(restored[0].status, Some(201));
        assert_eq!(restored[0].duration_ms, 42);
        assert_eq!(
            restored[0].request.header_value("host"),
            Some("example.com")
        );
        assert_eq!(
            restored[0]
                .response
                .as_ref()
                .and_then(|message| message.header_value("content-type")),
            Some("application/json")
        );
    }

    #[tokio::test]
    async fn registry_replays_transaction_journal_entries_after_snapshot() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let request = MessageRecord {
            headers: vec![HeaderRecord {
                name: "host".to_string(),
                value: "journal.example".to_string(),
            }],
            body_preview: String::new(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 0,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: None,
            content_decoded: false,
        };
        let record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "journal.example:443".to_string(),
            "/from-journal".to_string(),
            Some(200),
            7,
            request,
            None,
            vec!["journaled".to_string()],
            None,
            None,
        );
        let record_id = record.id;

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let journal_path = super::transaction_journal_path(&storage_dir);
        let mut lines = Vec::new();
        serde_json::to_writer(&mut lines, &TransactionJournalEntry::Insert { record }).unwrap();
        lines.push(b'\n');
        serde_json::to_writer(
            &mut lines,
            &TransactionJournalEntry::Annotation {
                id: record_id,
                color_tag: Some(NullableStringPatch::Set("red".to_string())),
                user_note: Some(NullableStringPatch::Set("remember me".to_string())),
                annotation_revision: Some(1),
                previous_annotation_revision: Some(0),
                annotation_client_id: None,
                annotation_client_version: None,
                previous_color_tag: None,
                previous_user_note: None,
            },
        )
        .unwrap();
        lines.push(b'\n');
        std::fs::write(&journal_path, lines).unwrap();
        let registry_path = data_dir
            .join(super::SESSIONS_DIR)
            .join(super::REGISTRY_FILE);
        let registry_before = std::fs::read(&registry_path).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].method, "GET");
        assert_eq!(restored[0].host, "journal.example:443");
        assert_eq!(restored[0].path, "/from-journal");
        assert_eq!(restored[0].notes, vec!["journaled".to_string()]);
        assert_eq!(restored[0].color_tag.as_deref(), Some("red"));
        assert_eq!(restored[0].user_note.as_deref(), Some("remember me"));
        assert_eq!(loaded.summary(true).request_count, 1);
        assert_ne!(std::fs::read(&registry_path).unwrap(), registry_before);
        let summary = registry
            .summaries()
            .into_iter()
            .find(|summary| summary.id == active.id())
            .unwrap();
        assert_eq!(summary.request_count, 1);
        assert_eq!(std::fs::metadata(&journal_path).unwrap().len(), 0);
    }

    #[tokio::test]
    async fn a_response_sniper_stopped_in_is_not_called_in_progress() {
        let name = format!("sniper-session-open-response-test-{}", Uuid::new_v4());
        let data_dir = std::env::temp_dir().join(name);
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let record = |path: &str, note: &str| {
            TransactionRecord::http(
                Utc::now(),
                "GET".to_string(),
                "https".to_string(),
                "streamed.example:443".to_string(),
                path.to_string(),
                Some(200),
                0,
                MessageRecord::from_headers_and_body(&http::HeaderMap::new(), b"", 64),
                None,
                vec!["first".to_string(), note.to_string()],
                None,
                None,
            )
        };
        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let mut lines = Vec::new();
        for record in [
            record("/open", super::STREAMING_NOTE),
            record("/done", "done"),
        ] {
            serde_json::to_writer(&mut lines, &TransactionJournalEntry::Insert { record }).unwrap();
            lines.push(b'\n');
        }
        std::fs::write(super::transaction_journal_path(&storage_dir), lines).unwrap();

        for _ in 0..2 {
            let loaded = registry.load_context(active.id()).unwrap();
            for record in loaded.store.snapshot(None).await {
                let stopped = "The response was not saved before Sniper ended.";
                let note = if record.path == "/open" {
                    stopped
                } else {
                    "done"
                };
                assert_eq!(record.notes, ["first", note], "{}", record.path);
            }
        }
    }

    #[tokio::test]
    async fn registry_replays_transaction_journal_update_after_insert() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-update-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let request = MessageRecord {
            headers: vec![HeaderRecord {
                name: "host".to_string(),
                value: "streamed.example".to_string(),
            }],
            body_preview: String::new(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 0,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: None,
            content_decoded: false,
        };
        let provisional = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "streamed.example:443".to_string(),
            "/events".to_string(),
            None,
            0,
            request,
            None,
            vec!["Streaming response capture is still in progress.".to_string()],
            None,
            None,
        );
        let record_id = provisional.id;
        let mut completed = provisional.clone();
        completed.status = Some(200);
        completed.duration_ms = 42;
        completed.response = Some(MessageRecord {
            headers: vec![HeaderRecord {
                name: "content-type".to_string(),
                value: "text/event-stream".to_string(),
            }],
            body_preview: "done".to_string(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 4,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: Some("text/event-stream".to_string()),
            content_decoded: false,
        });
        completed.notes = vec!["stream complete".to_string()];

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let journal_path = super::transaction_journal_path(&storage_dir);
        let mut lines = Vec::new();
        serde_json::to_writer(
            &mut lines,
            &TransactionJournalEntry::Insert {
                record: provisional,
            },
        )
        .unwrap();
        lines.push(b'\n');
        serde_json::to_writer(
            &mut lines,
            &TransactionJournalEntry::Update { record: completed },
        )
        .unwrap();
        lines.push(b'\n');
        std::fs::write(&journal_path, lines).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        assert_eq!(loaded.store.len().await, 1);
        // The load has written the row, so its body is read from the file.
        let restored = [loaded.store.get(record_id).await.unwrap()];

        assert_eq!(restored[0].id, record_id);
        assert_eq!(restored[0].status, Some(200));
        assert_eq!(restored[0].duration_ms, 42);
        assert_eq!(restored[0].notes, vec!["stream complete".to_string()]);
        assert_eq!(
            restored[0]
                .response
                .as_ref()
                .map(|response| response.body_preview.as_str()),
            Some("done")
        );
        assert_eq!(std::fs::metadata(&journal_path).unwrap().len(), 0);
    }

    #[tokio::test]
    async fn registry_replay_advances_transaction_event_sequence_for_annotations() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-event-sequence-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let storage_dir = registry.session_storage_path(active.id()).unwrap();

        let mut record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "event-sequence.example:443".to_string(),
            "/snapshot".to_string(),
            Some(200),
            1,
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
            None,
            vec![],
            None,
            None,
        );
        record.sequence = 1;
        let record_id = record.id;
        super::write_json(
            &super::snapshot_path(&storage_dir),
            &super::StoredSessionSnapshot {
                transactions: vec![record],
                transaction_event_sequence: 1,
                ..Default::default()
            },
        )
        .unwrap();

        let mut journal = Vec::new();
        serde_json::to_writer(
            &mut journal,
            &TransactionJournalEntry::Annotation {
                id: record_id,
                color_tag: Some(NullableStringPatch::Set("green".to_string())),
                user_note: None,
                annotation_revision: Some(1),
                previous_annotation_revision: Some(0),
                annotation_client_id: None,
                annotation_client_version: None,
                previous_color_tag: None,
                previous_user_note: None,
            },
        )
        .unwrap();
        journal.push(b'\n');
        std::fs::write(super::transaction_journal_path(&storage_dir), journal).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(loaded.store.latest_sequence(), 1);
        assert_eq!(loaded.store.latest_event_sequence(), 2);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].color_tag.as_deref(), Some("green"));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn registry_replays_journal_after_repairing_unadvanceable_snapshot_sequence() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-sequence-repair-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let storage_dir = registry.session_storage_path(active.id()).unwrap();

        let mut snapshot_record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "snapshot-max.example:443".to_string(),
            "/snapshot-max".to_string(),
            Some(200),
            1,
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
            None,
            vec![],
            None,
            None,
        );
        snapshot_record.sequence = u64::MAX;
        super::write_json(
            &super::snapshot_path(&storage_dir),
            &super::StoredSessionSnapshot {
                transactions: vec![snapshot_record],
                ..Default::default()
            },
        )
        .unwrap();

        let mut journal_record = TransactionRecord::http(
            Utc::now(),
            "POST".to_string(),
            "https".to_string(),
            "journal-after-max.example:443".to_string(),
            "/journal-after-max".to_string(),
            Some(201),
            1,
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
            None,
            vec![],
            None,
            None,
        );
        journal_record.sequence = 2;
        let mut journal = Vec::new();
        serde_json::to_writer(
            &mut journal,
            &TransactionJournalEntry::Insert {
                record: journal_record,
            },
        )
        .unwrap();
        journal.push(b'\n');
        std::fs::write(super::transaction_journal_path(&storage_dir), journal).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(
            restored
                .iter()
                .map(|record| (record.host.as_str(), record.sequence))
                .collect::<Vec<_>>(),
            vec![
                ("journal-after-max.example:443", 2),
                ("snapshot-max.example:443", 1),
            ]
        );

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn registry_replays_low_sequence_journal_when_snapshot_window_is_not_full() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-low-sequence-replay-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let storage_dir = registry.session_storage_path(active.id()).unwrap();

        let mut snapshot_record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "snapshot-high.example:443".to_string(),
            "/snapshot-high".to_string(),
            Some(200),
            1,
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
            None,
            vec![],
            None,
            None,
        );
        snapshot_record.sequence = 1_000_000;
        let scanner_config = ScannerConfig {
            enabled: true,
            rules: BUILTIN_RULES
                .iter()
                .map(|(id, _)| ((*id).to_string(), false))
                .collect(),
            custom_rules: vec![CustomRule {
                id: "journal-secret".to_string(),
                name: "Journal secret".to_string(),
                enabled: true,
                target: "response_body".to_string(),
                header_name: String::new(),
                pattern: "journal-secret-token".to_string(),
                severity: Severity::High,
                category: "custom".to_string(),
                description: "journal replay scanner recovery".to_string(),
            }],
        };
        super::write_json(
            &super::snapshot_path(&storage_dir),
            &super::StoredSessionSnapshot {
                transactions: vec![snapshot_record],
                scanner_config,
                ..Default::default()
            },
        )
        .unwrap();

        let mut journal_record = TransactionRecord::http(
            Utc::now(),
            "POST".to_string(),
            "https".to_string(),
            "journal-low.example:443".to_string(),
            "/journal-low".to_string(),
            Some(201),
            1,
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
                body_preview: "journal-secret-token".to_string(),
                body_encoding: BodyEncoding::Utf8,
                body_size: "journal-secret-token".len(),
                decoded_body_size: None,
                preview_truncated: false,
                content_type: Some("text/plain".to_string()),
                content_decoded: false,
            }),
            vec![],
            None,
            None,
        );
        journal_record.sequence = 2;
        let journal_record_id = journal_record.id;
        let mut journal = Vec::new();
        serde_json::to_writer(
            &mut journal,
            &TransactionJournalEntry::Insert {
                record: journal_record,
            },
        )
        .unwrap();
        journal.push(b'\n');
        std::fs::write(super::transaction_journal_path(&storage_dir), journal).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;
        let findings = loaded.scanner.list(None).await;

        assert_eq!(
            restored
                .iter()
                .map(|record| record.host.as_str())
                .collect::<Vec<_>>(),
            vec!["journal-low.example:443", "snapshot-high.example:443"]
        );
        assert!(findings.iter().any(|finding| {
            finding.record_id == journal_record_id && finding.rule_id == "journal-secret"
        }));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn registry_ignores_trailing_partial_transaction_journal_line() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-partial-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let request = MessageRecord {
            headers: vec![HeaderRecord {
                name: "host".to_string(),
                value: "partial.example".to_string(),
            }],
            body_preview: String::new(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 0,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: None,
            content_decoded: false,
        };
        let record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "partial.example:443".to_string(),
            "/before-partial".to_string(),
            Some(200),
            5,
            request,
            None,
            vec![],
            None,
            None,
        );

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let journal_path = super::transaction_journal_path(&storage_dir);
        let mut lines = Vec::new();
        serde_json::to_writer(&mut lines, &TransactionJournalEntry::Insert { record }).unwrap();
        lines.push(b'\n');
        lines.extend_from_slice(br#"{"type":"insert""#);
        std::fs::write(journal_path, lines).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].host, "partial.example:443");
        assert_eq!(restored[0].path, "/before-partial");
    }

    #[tokio::test]
    async fn registry_repairs_partial_transaction_journal_tail_before_future_appends() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-partial-append-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let first = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "partial-before.example:443".to_string(),
            "/before-partial".to_string(),
            Some(200),
            1,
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
            None,
            vec![],
            None,
            None,
        );

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let journal_path = super::transaction_journal_path(&storage_dir);
        let mut lines = Vec::new();
        serde_json::to_writer(
            &mut lines,
            &TransactionJournalEntry::Insert { record: first },
        )
        .unwrap();
        lines.push(b'\n');
        lines.extend_from_slice(br#"{"type":"insert""#);
        std::fs::write(&journal_path, lines).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        loaded
            .store
            .insert(TransactionRecord::http(
                Utc::now(),
                "POST".to_string(),
                "https".to_string(),
                "partial-after.example:443".to_string(),
                "/after-partial".to_string(),
                Some(201),
                2,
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
                None,
                vec![],
                None,
                None,
            ))
            .await;

        let reloaded = registry.load_context(active.id()).unwrap();
        let restored = reloaded.store.snapshot(Some(10)).await;
        assert!(restored
            .iter()
            .any(|record| record.host == "partial-before.example:443"));
        assert!(restored
            .iter()
            .any(|record| record.host == "partial-after.example:443"));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn registry_ignores_trailing_partial_utf8_transaction_journal_line() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-partial-utf8-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "partial-utf8.example:443".to_string(),
            "/before-partial-utf8".to_string(),
            Some(200),
            6,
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
            None,
            vec![],
            None,
            None,
        );

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let journal_path = super::transaction_journal_path(&storage_dir);
        let mut lines = Vec::new();
        serde_json::to_writer(&mut lines, &TransactionJournalEntry::Insert { record }).unwrap();
        lines.push(b'\n');
        lines.extend_from_slice(b"{\"type\":\"insert\",\"record\":{\"body\":\"");
        lines.extend_from_slice(&[0xF0, 0x9F]);
        std::fs::write(journal_path, lines).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].host, "partial-utf8.example:443");
        assert_eq!(restored[0].path, "/before-partial-utf8");
    }

    fn deletion_test_record(sequence: u64) -> TransactionRecord {
        let message = |side: &str| {
            let body = format!("fixture {side} body {sequence}");
            MessageRecord::from_headers_and_body(&http::HeaderMap::new(), body.as_bytes(), 1024)
        };
        let mut record = TransactionRecord::http(
            Utc::now(),
            "POST".into(),
            "https".into(),
            "example.com".into(),
            format!("/{sequence}"),
            Some(200),
            1,
            message("request"),
            Some(message("response")),
            vec![],
            None,
            Some(message("original response")),
        );
        record.original_request = Some(message("original request"));
        record.sequence = sequence;
        record
    }

    fn deletion_journal_bytes(entries: &[TransactionJournalEntry]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for entry in entries {
            serde_json::to_writer(&mut bytes, entry).unwrap();
            bytes.push(b'\n');
        }
        bytes
    }

    // A history file cut to half its size opened with the rows that were left,
    // and the next save wrote those over it, without a word.
    #[tokio::test]
    async fn a_history_file_cut_short_keeps_its_rows_and_a_copy() {
        for without in ["half the file", "the file", "the file and its metadata"] {
            let data_dir =
                std::env::temp_dir().join(format!("sniper-session-cut-file-{}", Uuid::new_v4()));
            let (registry, _active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
            let target = registry.create_session(Some("Cut".into())).unwrap();
            let session = registry.load_context(target.id).unwrap();
            for sequence in 0..6 {
                session.store.insert(deletion_test_record(sequence)).await;
            }
            registry
                .update_metadata(session.persist().await.unwrap())
                .unwrap();
            let before: Vec<_> = session
                .store
                .snapshot(None)
                .await
                .into_iter()
                .map(|record| record.id)
                .collect();
            drop(session);
            let dir = registry.session_storage_path(target.id).unwrap();
            let path = super::transactions_path(&dir);
            let whole = std::fs::read(&path).unwrap();
            let left = if without == "half the file" {
                whole.len() / 2
            } else {
                0
            };
            if left > 0 {
                std::fs::write(&path, &whole[..left]).unwrap();
            } else {
                std::fs::remove_file(&path).unwrap();
            }
            if without == "the file and its metadata" {
                // As a session that never saved any: there is nothing to say.
                std::fs::remove_file(super::transactions_meta_path(&dir)).unwrap();
                let opened = registry.load_context(target.id).unwrap();
                assert_eq!(opened.store.len().await, 0);
                assert!(opened.event_log.list(None).await.is_empty());
                let _ = std::fs::remove_dir_all(data_dir);
                continue;
            }
            let copies = || -> Vec<std::path::PathBuf> {
                std::fs::read_dir(&dir)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .filter(|path| {
                        let name = path.file_name().unwrap().to_string_lossy();
                        name.starts_with(".transactions.ndjson.corrupt-")
                    })
                    .collect()
            };
            let kept = usize::from(left > 0);

            // Who only reads the session changes nothing on disk.
            let read = registry.load_context_read_only(target.id).unwrap();
            assert_eq!(read.store.len().await, 6);
            assert!(copies().is_empty());
            drop(read);

            for _ in 0..2 {
                let opened = registry.load_context(target.id).unwrap();
                let rows = opened.store.snapshot(None).await;
                let ids: Vec<_> = rows.iter().map(|record| record.id).collect();
                assert_eq!(ids, before);
                let mut with_bodies = 0;
                for row in &rows {
                    let full = opened.store.get(row.id).await.unwrap();
                    let lost = full
                        .notes
                        .iter()
                        .any(|note| note.contains("could not be read"));
                    assert_eq!(full.request.body_preview.is_empty(), lost);
                    with_bodies += usize::from(!lost);
                }
                // Three whole lines or fewer fit into half the file.
                assert_eq!(with_bodies > 0, left > 0, "{with_bodies}");
                assert!(with_bodies < 4, "{with_bodies}");

                let copies = copies();
                assert_eq!(copies.len(), kept);
                let events = opened.event_log.list(None).await;
                assert_eq!(events.len(), 1, "{events:?}");
                assert_eq!(events[0].title, "Part of the history could not be read");
                assert!(
                    events[0]
                        .message
                        .starts_with(&format!("{} of 6 requests", 6 - with_bodies)),
                    "{}",
                    events[0].message
                );
                if let Some(copy) = copies.first() {
                    assert_eq!(std::fs::read(copy).unwrap(), whole[..left]);
                    let name = copy.file_name().unwrap().to_string_lossy();
                    assert!(events[0].message.contains(&*name));
                }
            }
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    /// A session with six saved rows, the newest first in its file.
    async fn six_saved_rows() -> (
        std::path::PathBuf,
        SessionRegistry,
        std::sync::Arc<super::SessionContext>,
        Vec<Uuid>,
    ) {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-session-six-rows-{}", Uuid::new_v4()));
        let (registry, _active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let target = registry.create_session(Some("Cut".into())).unwrap();
        let session = registry.load_context(target.id).unwrap();
        for sequence in 1..=6 {
            session.store.insert(deletion_test_record(sequence)).await;
        }
        registry
            .update_metadata(session.persist().await.unwrap())
            .unwrap();
        let rows = session.store.snapshot(None).await;
        let ids = rows.into_iter().map(|record| record.id).collect();
        (data_dir, registry, session, ids)
    }

    fn cut_history_file(dir: &std::path::Path, tenths: usize) {
        let path = super::transactions_path(dir);
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, &whole[..whole.len() * tenths / 10]).unwrap();
    }

    /// The rows that opening the session lists, those of them that have their
    /// bodies, what it says of the history, and the copies it left.
    async fn opened_history(
        registry: &SessionRegistry,
        id: Uuid,
    ) -> (Vec<Uuid>, usize, Vec<String>, usize) {
        let opened = registry.load_context(id).unwrap();
        let mut ids = Vec::new();
        let mut whole = 0;
        for row in opened.store.snapshot(None).await {
            let full = opened.store.get(row.id).await.unwrap();
            let body = format!("fixture request body {}", &full.path[1..]);
            assert!([body.as_str(), ""].contains(&full.request.body_preview.as_str()));
            whole += usize::from(!full.request.body_preview.is_empty());
            ids.push(row.id);
        }
        let events = opened.event_log.list(None).await;
        let events = events.into_iter().map(|event| event.message).collect();
        let copies = super::damaged_history_copies(
            opened.storage_dir(),
            &[super::DAMAGED_TRANSACTIONS_PREFIX],
        );
        (ids, whole, events, copies.unwrap().len())
    }

    /// Every row with its number in the list and as it opens, bodies and all,
    /// newest first.
    async fn whole_rows(session: &super::SessionContext) -> Vec<String> {
        let mut rows = Vec::new();
        for row in session.store.snapshot(None).await {
            let whole = session.store.get(row.id).await.unwrap();
            let whole = serde_json::to_string(&whole).unwrap();
            rows.push(format!("{} {whole}", row.sequence));
        }
        rows
    }

    /// The history file and its metadata, with the times they were written.
    fn history_files(dir: &std::path::Path) -> Vec<(std::time::SystemTime, Vec<u8>)> {
        // What is written next has another time also where that ticks slowly.
        std::thread::sleep(std::time::Duration::from_millis(20));
        [
            super::transactions_path(dir),
            super::transactions_meta_path(dir),
        ]
        .iter()
        .map(|path| {
            let written = std::fs::metadata(path).unwrap().modified().unwrap();
            (written, std::fs::read(path).unwrap())
        })
        .collect()
    }

    // A quit and a new session save everything, and wrote the whole history again
    // for it: 540 MB and three seconds with 10,000 requests, and nothing new.
    #[tokio::test]
    async fn a_save_with_nothing_new_leaves_the_history_files_alone() {
        let (data_dir, registry, session, _) = six_saved_rows().await;
        let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
        let rows = whole_rows(&session).await;
        let saved = history_files(&dir);
        session.persist().await.unwrap();
        assert!(history_files(&dir) == saved);
        assert_eq!(whole_rows(&session).await, rows);
        drop(session);

        let session = registry.load_context(id).unwrap();
        session.persist().await.unwrap();
        assert!(history_files(&dir) == saved, "after a restart");
        assert_eq!(whole_rows(&session).await, rows);

        // What a load took from the journal is in the file with that load.
        session.store.insert(deletion_test_record(7)).await;
        let rows = whole_rows(&session).await;
        drop(session);
        let session = registry.load_context(id).unwrap();
        let saved = history_files(&dir);
        session.persist().await.unwrap();
        assert!(history_files(&dir) == saved, "after a replay");
        assert_eq!(whole_rows(&session).await, rows);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    /// Opens the session with its metadata and without: the rows are the same.
    async fn assert_opens_with(registry: &SessionRegistry, id: Uuid, rows: &[String], what: &str) {
        for without_metadata in [false, true] {
            let opened = registry.load_context(id).unwrap();
            if without_metadata {
                let dir = opened.storage_dir().to_path_buf();
                drop(opened);
                std::fs::remove_file(super::transactions_meta_path(&dir)).unwrap();
                let opened = registry.load_context(id).unwrap();
                assert_eq!(whole_rows(&opened).await, rows, "{what}, without metadata");
            } else {
                assert_eq!(whole_rows(&opened).await, rows, "{what}");
            }
        }
    }

    // The metadata may go at any time, so the file alone has to give the rows too.
    #[tokio::test]
    async fn a_save_writes_each_change_to_the_history_file() {
        for change in [
            "add",
            "finish",
            "annotate",
            "take a note back",
            "delete",
            "replace",
            "purge",
            "renumber",
            "no metadata",
        ] {
            let (data_dir, registry, session, ids) = six_saved_rows().await;
            let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
            let note = Some("a note".to_string());
            if change == "take a note back" {
                let noted = session
                    .store
                    .update_annotations(ids[2], None, Some(note.clone()));
                noted.await.unwrap();
                session.persist().await.unwrap();
            }
            let saved = history_files(&dir);
            match change {
                "add" => {
                    session.store.insert(deletion_test_record(7)).await;
                }
                "finish" => {
                    let finish = session.store.update_record(ids[2], |row| {
                        row.status = Some(201);
                        row.response = row.original_response.take();
                    });
                    finish.await.unwrap();
                }
                "annotate" => {
                    let noted = session.store.update_annotations(ids[2], None, Some(note));
                    noted.await.unwrap();
                }
                "take a note back" => {
                    let back = session.store.update_annotations(ids[2], None, Some(None));
                    back.await.unwrap();
                }
                "delete" => {
                    session.store.delete_ids(&ids[2..3]).await.unwrap();
                }
                "replace" => {
                    let mut rows = vec![session.store.get(ids[2]).await.unwrap()];
                    rows.push(session.store.get(ids[4]).await.unwrap());
                    session.store.replace_all(rows).await;
                }
                "purge" => session.store.purge_at_next_save(),
                "renumber" => session.store.rewrite_at_next_save(),
                "no metadata" => std::fs::remove_file(super::transactions_meta_path(&dir)).unwrap(),
                _ => unreachable!(),
            }
            let rows = whole_rows(&session).await;
            session.persist().await.unwrap();
            assert!(history_files(&dir)[0] != saved[0], "{change}");
            assert_eq!(whole_rows(&session).await, rows, "{change}");
            drop(session);
            assert_opens_with(&registry, id, &rows, change).await;
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    #[test]
    fn a_save_goes_to_the_disk_in_large_pieces() {
        let dir = std::env::temp_dir().join(format!("sniper-pieces-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = super::transactions_path(&dir);
        let row = |sequence: u64| {
            let mut row = deletion_test_record(sequence);
            row.notes = vec!["n".repeat(1_000)];
            row
        };
        let mut rows: Vec<_> = (0..3_000).map(|sequence| (row(sequence), None)).collect();
        let written = |what: &str, bytes: u64| {
            let writes = super::SAVE_WRITES.take();
            assert!(bytes > 3_000_000, "{what}: {bytes} bytes");
            // A piece can be cut short by a row, and the last is what is left.
            assert!(
                writes <= bytes / (1024 * 1024) + 3,
                "{what}: {writes} writes for {bytes} bytes"
            );
        };
        let len = |path: &std::path::Path| std::fs::metadata(path).unwrap().len();

        let mut new = super::prepare_transactions_file_streaming(&path, &rows).unwrap();
        written("a new file", new.bytes);
        let located: Vec<_> = (rows.iter())
            .map(|(row, _)| (row.clone(), new.locators[&row.id]))
            .collect();
        new.rename_into_place(&path).unwrap();
        super::write_transactions_meta(&dir, new.bytes, &located).unwrap();
        written("the metadata", len(&super::transactions_meta_path(&dir)));

        rows = located
            .into_iter()
            .map(|(row, at)| (row, Some(at)))
            .collect();
        rows.extend((3_000..6_000).map(|sequence| (row(sequence), None)));
        let none = std::collections::HashMap::new();
        let more = super::prepare_transactions_save(&path, &rows, Some(&none), false).unwrap();
        assert!(more.metadata.is_none(), "the file was written anew");
        let next_meta = len(&dir.join(super::TRANSACTIONS_NEXT_META_FILE));
        written("added rows", more.bytes - new.bytes + next_meta);

        let value = vec!["v".repeat(1_000); 4_000];
        super::write_json(&dir.join("value.json"), &value).unwrap();
        written("a JSON file", len(&dir.join("value.json")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_end_of_a_line_of_the_metadata_says_where_its_row_is() {
        let mut record = deletion_test_record(1);
        for note in ["", r#"},"o":7,"l":8}"#, "\u{d55c}\u{ae00}"] {
            record.notes = vec![note.repeat(9)];
            for offset in [0, 6_133_040_000, u64::MAX] {
                let line = super::TransactionsMetaLine {
                    record: record.clone(),
                    offset,
                    len: u32::MAX,
                };
                let line = serde_json::to_vec(&line).unwrap();
                assert_eq!(super::offset_in_meta_line(&line), Some(offset), "{note}");
                assert_eq!(super::offset_in_meta_line(&line[..line.len() - 1]), None);
            }
        }
        for other in [
            "",
            "{}",
            r#"{"o":1,"l":2,"r":{}}"#,
            r#"{"r":{},"o":1,"l":2,"x":3}"#,
        ] {
            assert_eq!(
                super::offset_in_meta_line(other.as_bytes()),
                None,
                "{other}"
            );
        }
    }

    // Each delete wrote the whole history again, so an agent that deleted 100
    // rows one by one from 500 MB of it wrote 50 GB.
    #[tokio::test]
    async fn a_delete_takes_its_rows_out_and_leaves_the_others_where_they_are() {
        let (data_dir, registry, session, _) = six_saved_rows().await;
        let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
        // One that a later save finished has an earlier line in the file.
        let mut open = deletion_test_record(7);
        let (open_id, response) = (open.id, open.response.take());
        open.notes = vec![super::STREAMING_NOTE.into()];
        session.store.insert(open).await;
        for sequence in 8..=40 {
            session.store.insert(deletion_test_record(sequence)).await;
        }
        session.persist().await.unwrap();
        let finish = session.store.update_record(open_id, |row| {
            row.response = response;
            row.notes.clear();
        });
        finish.await.unwrap();
        session.persist().await.unwrap();
        let file = || std::fs::read(super::transactions_path(&dir)).unwrap();
        let has =
            |bytes: &[u8], text: &str| bytes.windows(text.len()).any(|at| at == text.as_bytes());
        let bodies = |sequence: u64| {
            ["request", "original request", "original response"]
                .map(|side| format!("fixture {side} body {sequence}\""))
        };
        assert!(bodies(7).iter().all(|body| has(&file(), body)));

        for (round, deleted) in [7, 40, 1, 20].into_iter().enumerate() {
            let before = file();
            let row = session.store.snapshot(None).await;
            let row = row
                .iter()
                .find(|row| row.path == format!("/{deleted}"))
                .unwrap();
            // One more came since the last save, and one has a note.
            let added = deletion_test_record(100 + round as u64);
            let (added_id, noted) = (added.id, round == 2);
            session.store.insert(added).await;
            if noted {
                let note = Some(Some("a note".to_string()));
                let noted = session.store.update_annotations(added_id, None, note);
                noted.await.unwrap();
            }
            session.store.delete_ids(&[row.id]).await.unwrap();
            session.store.purge_at_next_save();
            let rows = whole_rows(&session).await;
            session.persist().await.unwrap();
            assert!(!session.store.rewrites_at_next_save());

            let after = file();
            assert!(after.len() > before.len(), "{deleted}: written anew");
            let moved = |line: &&[u8]| {
                let at = line.as_ptr() as usize - before.as_ptr() as usize;
                after[at..at + line.len()] != **line
                    && !after[at..at + line.len()].iter().all(|byte| *byte == b' ')
            };
            assert_eq!(before.split(|byte| *byte == b'\n').filter(moved).count(), 0);
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                if entry.path().is_file() {
                    let bytes = std::fs::read(entry.path()).unwrap();
                    let left = bodies(deleted).iter().any(|body| has(&bytes, body));
                    let left = left || has(&bytes, &row.id.to_string());
                    assert!(!left, "{deleted} is in {:?}", entry.file_name());
                }
            }
            assert_eq!(whole_rows(&session).await, rows);
            let read = super::read_transactions_file(&dir).unwrap();
            assert_eq!(read.len(), rows.len());
        }

        // Where nothing but deletes came, the metadata is a copy as well.
        let meta = || std::fs::read(super::transactions_meta_path(&dir)).unwrap();
        for deleted in [35, 9] {
            let before = meta().len();
            let rows = session.store.snapshot(None).await;
            let row = rows.iter().find(|row| row.path == format!("/{deleted}"));
            let row_id = row.unwrap().id;
            session.store.delete_ids(&[row_id]).await.unwrap();
            session.persist().await.unwrap();
            assert_eq!(meta().len(), before, "the metadata was written anew");
            assert!(!has(&meta(), &row_id.to_string()));
            let listed = |rows: Vec<(TransactionRecord, super::BodyLocator)>| {
                rows.into_iter()
                    .map(|(mut row, at)| {
                        crate::store::strip_transaction_bodies(&mut row);
                        (serde_json::to_string(&row).unwrap(), at)
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                listed(super::read_transactions_meta(&dir).unwrap()),
                listed(super::read_transactions_file(&dir).unwrap())
            );
        }

        // With more than a quarter of it blank, the file is written anew.
        let before = file().len();
        let ids: Vec<_> = (session.store.snapshot(None).await.iter().take(12))
            .map(|row| row.id)
            .collect();
        session.store.delete_ids(&ids).await.unwrap();
        session.persist().await.unwrap();
        assert!(file().len() < before * 3 / 4);
        assert!(!file().windows(2).any(|at| at == b"  "));
        let rows = whole_rows(&session).await;
        drop(session);
        assert_opens_with(&registry, id, &rows, "deleted").await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    /// Six saved rows and one more whose response was open at that save, and what
    /// came after: it was finished, and two more rows were captured.
    async fn rows_since_a_save() -> (
        std::path::PathBuf,
        SessionRegistry,
        std::sync::Arc<super::SessionContext>,
    ) {
        let (data_dir, registry, session, _) = six_saved_rows().await;
        let mut open = deletion_test_record(7);
        let (id, response) = (open.id, open.response.take());
        open.notes = vec![super::STREAMING_NOTE.into()];
        session.store.insert(open).await;
        session.persist().await.unwrap();
        session.store.insert(deletion_test_record(8)).await;
        let finish = session.store.update_record(id, |row| {
            row.response = response;
            row.duration_ms = 42;
            row.notes.clear();
        });
        finish.await.unwrap();
        session.store.insert(deletion_test_record(9)).await;
        (data_dir, registry, session)
    }

    // 100 new requests in a session of 540 MB wrote 540 MB.
    #[tokio::test]
    async fn a_save_and_a_load_add_new_rows_at_the_end_of_the_history_file() {
        for by_a_load in [false, true] {
            let (data_dir, registry, session) = rows_since_a_save().await;
            let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
            let rows = whole_rows(&session).await;
            assert_eq!(rows.len(), 9);
            let saved = history_files(&dir)[0].1.clone();
            let session = if by_a_load {
                session.store.settle_journal().await.unwrap();
                drop(session);
                registry.load_context(id).unwrap()
            } else {
                session.persist().await.unwrap();
                session
            };
            let file = history_files(&dir)[0].1.clone();
            assert!(file.starts_with(&saved), "by a load: {by_a_load}");
            let added = file[saved.len()..].split(|byte| *byte == b'\n');
            assert_eq!(added.filter(|line| !line.is_empty()).count(), 3);
            assert_eq!(whole_rows(&session).await, rows);

            // That leaves nothing to do for the next one.
            let written = history_files(&dir);
            session.persist().await.unwrap();
            assert!(history_files(&dir) == written);
            drop(session);
            assert_opens_with(&registry, id, &rows, "added").await;
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    // One note on a saved row had the next save write all of the file again.
    #[tokio::test]
    async fn a_save_adds_an_annotated_row_at_the_end_of_the_history_file() {
        let (data_dir, registry, session, ids) = six_saved_rows().await;
        let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
        let note = |note: &str| {
            let note = Some(Some(note.to_string()));
            session.store.update_annotations(ids[2], None, note)
        };
        let saved = history_files(&dir)[0].1.clone();
        note("before").await.unwrap();
        let (ready, resume) = session.pause_next_snapshot(super::SnapshotTestPhase::Prepared);
        let save = tokio::spawn({
            let session = session.clone();
            async move { session.persist().await }
        });
        ready.await.unwrap();
        // That save has the first note, and the next one is to have this.
        note("during").await.unwrap();
        resume.send(()).unwrap();
        save.await.unwrap().unwrap();
        let file = history_files(&dir)[0].1.clone();
        assert!(file.starts_with(&saved));
        let added = String::from_utf8(file[saved.len()..].to_vec()).unwrap();
        assert_eq!(added.trim().lines().count(), 1);
        assert!(added.contains("before"), "{added}");

        let rows = whole_rows(&session).await;
        session.persist().await.unwrap();
        assert_eq!(whole_rows(&session).await, rows);
        // Nothing is left to do for one after that.
        let written = history_files(&dir);
        session.persist().await.unwrap();
        assert!(history_files(&dir) == written);
        drop(session);
        assert_opens_with(&registry, id, &rows, "annotated").await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // The metadata was removed before the file was replaced and written after it.
    // A file with a row twice and no metadata kept Sniper from starting.
    #[tokio::test]
    async fn a_crash_while_a_save_or_a_load_adds_rows_loses_none() {
        for (by_a_load, change) in [false, true]
            .into_iter()
            .flat_map(|by_a_load| ["add", "annotate", "delete"].map(|change| (by_a_load, change)))
        {
            let only_added = change != "delete";
            let (data_dir, registry, session) = if change == "annotate" {
                let (data_dir, registry, session, ids) = six_saved_rows().await;
                let note = Some(Some("a note".to_string()));
                let noted = session.store.update_annotations(ids[2], None, note);
                noted.await.unwrap();
                (data_dir, registry, session)
            } else {
                rows_since_a_save().await
            };
            let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
            if !only_added {
                let ids: Vec<_> = session.store.snapshot(None).await;
                for (row, note) in [(1, "one"), (1, "two"), (2, "one"), (4, "one"), (4, "two")] {
                    let note = Some(Some(note.to_string()));
                    let noted = session.store.update_annotations(ids[row].id, None, note);
                    noted.await.unwrap();
                }
                session.store.delete_ids(&[ids[5].id]).await.unwrap();
            }
            let rows = whole_rows(&session).await;
            session.store.settle_journal().await.unwrap();
            let copies_dir = data_dir.join("crashes");
            let watched = (dir.clone(), copies_dir.clone());
            let watch = || crate::platform::CRASHES_DURING.lock().unwrap();
            if by_a_load {
                drop(session);
                watch().push(watched.clone());
                drop(registry.load_context(id).unwrap());
            } else {
                watch().push(watched.clone());
                session.persist().await.unwrap();
            }
            watch().retain(|other| *other != watched);

            let mut crashes: Vec<_> = std::fs::read_dir(&copies_dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            crashes.sort();
            if only_added {
                let step = |file: &str| crashes.iter().position(|name| name.ends_with(file));
                assert!(step("-transactions.meta.next.ndjson") < step("-transactions.ndjson"));
                assert!(step("-transactions.ndjson") < step("-transactions.meta.ndjson"));
                assert!(step("-transactions.meta.next.ndjson").is_some());
            }
            for at in &crashes {
                for without_metadata in [false, true] {
                    std::fs::remove_dir_all(&dir).unwrap();
                    std::fs::create_dir(&dir).unwrap();
                    for file in std::fs::read_dir(copies_dir.join(at)).unwrap() {
                        let file = file.unwrap();
                        let back = dir.join(file.file_name());
                        crate::platform::copy_with_its_time(&file.path(), &back);
                    }
                    if without_metadata {
                        for path in super::transactions_meta_paths(&dir) {
                            let _ = std::fs::remove_file(path);
                        }
                    } else if only_added {
                        assert!(super::read_transactions_meta(&dir).is_some(), "{at}");
                    }
                    for _ in 0..2 {
                        let opened = registry.load_context(id).unwrap();
                        assert_eq!(whole_rows(&opened).await, rows, "a crash before {at}");
                        assert!(opened.event_log.list(None).await.is_empty(), "{at}");
                    }
                    assert_opens_with(&registry, id, &rows, at).await;
                }
            }
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    // Lines that no row uses any more would stay for good.
    #[tokio::test]
    async fn a_save_writes_the_history_file_anew_when_it_cannot_add_to_it() {
        for reason in ["old lines", "no room for the metadata"] {
            let (data_dir, registry, session) = rows_since_a_save().await;
            let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
            let mut rows = whole_rows(&session).await;
            let next = dir.join(super::TRANSACTIONS_NEXT_META_FILE);
            let full_disks = || crate::store::FULL_DISKS.lock().unwrap();
            match reason {
                "old lines" => {
                    for row in session.store.snapshot(None).await.iter().take(4) {
                        let finish = session.store.update_record(row.id, |row| {
                            row.duration_ms = 7;
                        });
                        finish.await.unwrap();
                    }
                    rows = whole_rows(&session).await;
                }
                "no room for the metadata" => full_disks().push(next.clone()),
                _ => unreachable!(),
            }
            session.persist().await.unwrap();
            full_disks().retain(|full| *full != next);
            let file = history_files(&dir)[0].1.clone();
            let lines = file.split(|byte| *byte == b'\n').count() - 1;
            assert_eq!(lines, rows.len(), "{reason}");
            assert_eq!(whole_rows(&session).await, rows, "{reason}");
            drop(session);
            assert_opens_with(&registry, id, &rows, reason).await;
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    // The line of the save before is no sign that the row is whole.
    #[tokio::test]
    async fn a_finished_row_that_the_history_file_lost_is_not_shown_as_open() {
        let (data_dir, registry, session) = rows_since_a_save().await;
        let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
        session.persist().await.unwrap();
        let row = session.store.snapshot(None).await[2].clone();
        drop(session);
        let path = super::transactions_path(&dir);
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, &whole[..whole.len() - 20]).unwrap();
        for _ in 0..2 {
            let opened = registry.load_context(id).unwrap();
            assert_eq!(opened.store.len().await, 9);
            let read = opened.store.get(row.id).await.unwrap();
            assert_eq!((read.path.as_str(), read.duration_ms), ("/7", 42));
            assert!(super::bodies_are_lost(&read), "{:?}", read.notes);
            let events = opened.event_log.list(None).await;
            assert_eq!(events.len(), 1);
            assert!(events[0].message.starts_with("1 of 9 requests"));
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Its line of an earlier save passed for the row, and the next save wrote that
    // over the metadata, which was the last place with the note.
    #[tokio::test]
    async fn a_row_whose_newer_line_the_history_file_lost_is_not_shown_as_it_was() {
        for (change, at_a_line_end) in [("a note", false), ("a note", true), ("an update", false)] {
            let what = format!("{change}, at a line end: {at_a_line_end}");
            let (data_dir, registry, session, ids) = six_saved_rows().await;
            let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
            if change == "a note" {
                let note = Some(Some("a note".to_string()));
                let noted = session.store.update_annotations(ids[2], None, note);
                noted.await.unwrap();
                session.store.settle_journal().await.unwrap();
                drop(session);
                // A load adds the row at the end, as a save does with an update.
                drop(registry.load_context(id).unwrap());
            } else {
                let update = session.store.update_record(ids[2], |row| {
                    row.duration_ms = 42;
                });
                update.await.unwrap();
                session.persist().await.unwrap();
                drop(session);
            }
            let path = super::transactions_path(&dir);
            let whole = std::fs::read(&path).unwrap();
            let added = whole.windows(2).position(|pair| pair == b"\n\n").unwrap() + 2;
            let left = if at_a_line_end {
                added
            } else {
                whole.len() - 20
            };
            std::fs::write(&path, &whole[..left]).unwrap();
            for _ in 0..2 {
                let opened = registry.load_context(id).unwrap();
                let row = opened.store.get(ids[2]).await.unwrap();
                if change == "a note" {
                    assert_eq!(row.user_note.as_deref(), Some("a note"), "{what}");
                } else {
                    assert_eq!(row.duration_ms, 42, "{what}");
                }
                // The line of the save before has the bodies that a note is on,
                // and of an update nobody knows what it changed.
                let lost = usize::from(change == "an update");
                assert_eq!(super::bodies_are_lost(&row), lost == 1, "{what}");
                drop(opened);
                let (rows, with_bodies, events, copies) = opened_history(&registry, id).await;
                assert_eq!((rows, with_bodies), (ids.clone(), 6 - lost), "{what}");
                assert_eq!((events.len(), copies), (lost, lost), "{what}");
                assert!(events.iter().all(|it| it.starts_with("1 of 6 requests")));
            }
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    // The note was in the metadata and the bodies in the line of the save before,
    // and the row had lost its bodies.
    #[tokio::test]
    async fn a_history_file_cut_short_keeps_the_bodies_under_a_note() {
        let changes = [
            (None, Some("one")),
            (Some("red"), None),
            (Some("blue"), Some("two")),
        ];
        for (tenths, (color, note)) in (1..10).flat_map(|at| changes.map(|change| (at, change))) {
            let (data_dir, registry, session, ids) = six_saved_rows().await;
            let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
            let own = |text: Option<&str>| text.map(|text| Some(text.to_string()));
            let noted = (session.store).update_annotations(ids[1], own(color), own(note));
            noted.await.unwrap();
            session.store.settle_journal().await.unwrap();
            drop(session);
            // A load adds the row at the end, and leaves the line it had.
            drop(registry.load_context(id).unwrap());
            cut_history_file(&dir, tenths);
            let left = std::fs::read(super::transactions_path(&dir)).unwrap();
            let left: HashSet<_> = (left.split(|byte| *byte == b'\n'))
                .filter_map(|line| serde_json::from_slice::<TransactionRecord>(line).ok())
                .map(|row| row.id)
                .collect();
            let lost = 6 - left.len();
            for time in ["opened", "opened again"] {
                let what = format!("{tenths} tenths left, {time}");
                let (rows, with_bodies, events, copies) = opened_history(&registry, id).await;
                assert_eq!((rows, with_bodies), (ids.clone(), left.len()), "{what}");
                let damaged = usize::from(lost > 0);
                assert_eq!((events.len(), copies), (damaged, damaged), "{what}");
                let says = format!("{lost} of 6 requests");
                assert!(events.iter().all(|it| it.starts_with(&says)), "{events:?}");
                let opened = registry.load_context(id).unwrap();
                let row = opened.store.get(ids[1]).await.unwrap();
                let has = (row.color_tag.as_deref(), row.user_note.as_deref());
                assert_eq!((has, row.annotation_revision), ((color, note), 1), "{what}");
                // What a save makes of it has all that the load had.
                opened.persist().await.unwrap();
                let rows = whole_rows(&opened).await;
                drop(opened);
                assert_opens_with(&registry, id, &rows, &what).await;
            }
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    // What the line of the one has is not missing from the other.
    #[tokio::test]
    async fn a_row_that_the_history_file_lost_takes_no_two_rows_with_one_id_along() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-session-cut-twins-{}", Uuid::new_v4()));
        let (registry, _active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let id = registry.create_session(Some("Cut".into())).unwrap().id;
        let session = registry.load_context(id).unwrap();
        let mut rows = [1, 2, 3].map(deletion_test_record);
        rows[2].id = rows[1].id;
        rows[2].annotation_revision = 1;
        let ids: Vec<_> = rows.iter().rev().map(|row| row.id).collect();
        for row in rows {
            session.store.insert(row).await;
        }
        session.persist().await.unwrap();
        let path = super::transactions_path(session.storage_dir());
        drop(session);
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, &whole[..whole.len() - 20]).unwrap();

        let opened = registry.load_context(id).unwrap();
        let rows = opened.store.snapshot(None).await;
        assert_eq!(rows.iter().map(|row| row.id).collect::<Vec<_>>(), ids);
        let lost: Vec<_> = rows.iter().map(super::bodies_are_lost).collect();
        assert_eq!(lost, [false, false, true]);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // One ID with two numbers is two rows, however the lines came to be there.
    #[test]
    fn of_an_added_line_the_last_with_its_number_counts() {
        let dir = std::env::temp_dir().join(format!("sniper-added-lines-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut rows: Vec<_> = [3, 2, 1, 2, 4].map(deletion_test_record).into();
        rows[2].id = rows[0].id;
        rows[3].id = rows[1].id;
        rows[3].duration_ms = 9;
        let mut lines: Vec<String> = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            if index == 3 {
                lines.push(String::new());
            }
            lines.push(serde_json::to_string(row).unwrap());
        }
        let path = super::transactions_path(&dir);
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let read = super::read_transaction_lines(&dir).unwrap().unwrap();
        let read: Vec<_> = (read.records.iter())
            .map(|(row, at)| {
                let line = super::read_transaction_at(&dir, *at).unwrap();
                assert_eq!((line.id, line.sequence), (row.id, row.sequence));
                (row.id, row.sequence, line.duration_ms)
            })
            .collect();
        let expected = [&rows[4], &rows[0], &rows[3], &rows[2]]
            .map(|row| (row.id, row.sequence, row.duration_ms));
        assert_eq!(read, expected);
        let _ = std::fs::remove_dir_all(dir);
    }

    // A load can find that the file does not hold the rows as it lists them.
    #[tokio::test]
    async fn a_save_puts_right_what_the_load_found_in_the_history_files() {
        for found in [
            "metadata of no use",
            "lines of an older build",
            "a second load",
        ] {
            let (data_dir, registry, session, ids) = six_saved_rows().await;
            let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
            // A gap, which no count of the lines gives.
            session.store.delete_ids(&ids[2..3]).await.unwrap();
            session.persist().await.unwrap();
            drop(session);
            let saved = history_files(&dir);
            let meta = super::transactions_meta_path(&dir);
            if found == "metadata of no use" {
                let header = String::from_utf8(saved[1].1.clone()).unwrap();
                let header = header.lines().next().unwrap().to_string();
                std::fs::write(&meta, header + "\n{damaged\n").unwrap();
            } else {
                // Such a build gave the rows other numbers, and only the metadata
                // had them.
                let known = super::read_transactions_meta(&dir).unwrap();
                let lines: Vec<_> = known
                    .iter()
                    .map(|(_, locator)| super::read_transaction_at(&dir, *locator).unwrap())
                    .map(|line| TransactionRecord {
                        sequence: 9,
                        ..line
                    })
                    .collect();
                let locators =
                    super::write_transactions_file(&super::transactions_path(&dir), &lines);
                let locators = locators.unwrap();
                let known: Vec<_> = known
                    .into_iter()
                    .map(|(row, _)| (row.clone(), locators[&row.id]))
                    .collect();
                let len = std::fs::metadata(super::transactions_path(&dir))
                    .unwrap()
                    .len();
                super::write_transactions_meta(&dir, len, &known).unwrap();
                let written = std::fs::read_to_string(&meta).unwrap();
                let (header, rows) = written.split_once('\n').unwrap();
                let header = header.split_once(",\"source_written\"").unwrap().0;
                std::fs::write(&meta, format!("{header}}}\n{rows}")).unwrap();
            }
            if found == "a second load" {
                // The numbers are the metadata's until a save has written them.
                drop(registry.load_context(id).unwrap());
            }
            let session = registry.load_context(id).unwrap();
            session.persist().await.unwrap();
            let listed = session.store.snapshot(None).await;
            let numbers: Vec<_> = listed.iter().map(|row| row.sequence).collect();
            assert_eq!(numbers, [6, 5, 3, 2, 1], "{found}");
            let rows = whole_rows(&session).await;
            assert!(super::read_transactions_meta(&dir).is_some(), "{found}");
            drop(session);
            assert_opens_with(&registry, id, &rows, found).await;
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    // Rows that were cleared since the save counted as lost, and one that the
    // journal has whole as one without its bodies.
    #[tokio::test]
    async fn the_journal_counts_before_a_row_is_called_damaged() {
        for since in ["cleared", "the lost rows deleted", "a lost row updated"] {
            let (data_dir, registry, session, ids) = six_saved_rows().await;
            let left = match since {
                "cleared" => {
                    session.store.delete_all().await.unwrap();
                    vec![]
                }
                "the lost rows deleted" => {
                    session.store.delete_ids(&ids[2..]).await.unwrap();
                    ids[..2].to_vec()
                }
                _ => {
                    let update = session.store.update_record_durable(ids[5], |record| {
                        record.status = Some(201);
                    });
                    update.await.unwrap().unwrap();
                    ids.clone()
                }
            };
            session.store.settle_journal().await.unwrap();
            let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
            drop(session);
            cut_history_file(&dir, 4);
            for _ in 0..2 {
                let (rows, whole, events, copies) = opened_history(&registry, id).await;
                assert_eq!(rows, left, "{since}");
                if since == "a lost row updated" {
                    assert_eq!((whole, copies), (3, 1));
                    assert_eq!(events.len(), 1);
                    assert!(events[0].starts_with("3 of 6 requests"), "{}", events[0]);
                } else {
                    assert_eq!((whole, copies), (left.len(), 0), "{since}");
                    assert!(events.is_empty(), "{since}: {events:?}");
                }
            }
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    // A save that a crash stopped at its end leaves the checkpoint, with every
    // row whole. The metadata named those rows, so the replay passed them over.
    #[tokio::test]
    async fn bodies_that_the_journal_still_has_are_kept() {
        for tenths in [0, 5, 9] {
            let (data_dir, registry, session, ids) = six_saved_rows().await;
            let note = Some(Some("after the insert".to_string()));
            let rows = [deletion_test_record(7), deletion_test_record(8)];
            for row in &rows {
                session.store.insert(row.clone()).await;
            }
            let noted = session
                .store
                .update_annotations_durable(rows[0].id, None, note);
            noted.await.unwrap().unwrap();
            session.store.delete_ids(&[ids[0]]).await.unwrap();
            // The first six at the end of the file, where the cut is.
            session.store.rewrite_at_next_save();
            let (entered, resume) =
                session.pause_next_snapshot(super::SnapshotTestPhase::BeforeCleanup);
            let save = tokio::spawn({
                let session = session.clone();
                async move { session.persist().await }
            });
            entered.await.unwrap();
            let checkpoint = super::transaction_journal_checkpoint_path(
                &super::transaction_journal_path(session.storage_dir()),
            );
            let journaled = std::fs::read(&checkpoint).unwrap();
            resume.send(()).unwrap();
            save.await.unwrap().unwrap();
            std::fs::write(&checkpoint, journaled).unwrap();
            let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
            drop(session);
            cut_history_file(&dir, tenths);

            // The first six are in no journal any more.
            let saved = |count: usize| count.saturating_sub(2);
            let mut first = None;
            for _ in 0..2 {
                let (listed, whole, events, copies) = opened_history(&registry, id).await;
                let expected: Vec<_> = [rows[1].id, rows[0].id]
                    .into_iter()
                    .chain(ids[1..].iter().copied())
                    .collect();
                assert_eq!(listed, expected);
                assert!(whole >= 2, "cut to {tenths}: {whole} whole");
                assert_eq!((events.len(), copies), (1, 1));
                let lost = format!("{} of 7 requests", 5 - saved(whole));
                assert!(events[0].starts_with(&lost), "{lost}: {}", events[0]);
                assert_eq!(*first.get_or_insert(whole), whole);
            }
            let opened = registry.load_context(id).unwrap();
            let noted = opened.store.get(rows[0].id).await.unwrap();
            assert_eq!(noted.user_note.as_deref(), Some("after the insert"));
            assert!(!super::bodies_are_lost(&noted));
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    // The repair removed the metadata first, which was all that was left of the
    // lost rows, and said what it did last.
    #[tokio::test]
    async fn a_crash_during_the_repair_of_a_history_loses_nothing_more() {
        for whole_lines in [false, true] {
            let (data_dir, registry, session, ids) = six_saved_rows().await;
            // Neither may a row come back that the journal deletes.
            session.store.delete_ids(&ids[5..]).await.unwrap();
            session.store.settle_journal().await.unwrap();
            let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
            drop(session);
            cut_history_file(&dir, 5);
            if whole_lines {
                let path = super::transactions_path(&dir);
                let left = std::fs::read(&path).unwrap();
                let end = left.iter().rposition(|byte| *byte == b'\n').unwrap() + 1;
                std::fs::write(&path, &left[..end]).unwrap();
            }
            let copies_dir = data_dir.join("crashes");
            let watched = (dir.clone(), copies_dir.clone());
            let watch = || crate::platform::CRASHES_DURING.lock().unwrap();
            watch().push(watched.clone());
            let (_, whole, ..) = opened_history(&registry, id).await;
            watch().retain(|other| *other != watched);

            let mut crashes: Vec<_> = std::fs::read_dir(&copies_dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            crashes.sort();
            assert!(crashes.len() >= 4, "{crashes:?}");
            for crash in crashes {
                let at = crash.file_name().unwrap().to_string_lossy().into_owned();
                std::fs::remove_dir_all(&dir).unwrap();
                crate::platform::rename(&crash, &dir).unwrap();
                for _ in 0..2 {
                    let (rows, bodies, events, copies) = opened_history(&registry, id).await;
                    assert_eq!(rows, ids[..5], "a crash before {at}");
                    assert_eq!(bodies, whole, "a crash before {at}");
                    assert_eq!((events.len(), copies), (1, 1), "a crash before {at}");
                    let lost = format!("{} of 5 requests", 5 - whole);
                    assert!(events[0].starts_with(&lost), "{lost}: {}", events[0]);
                }
            }
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    // One record cut to half stopped the relay of its session for good, and
    // nothing named the file.
    #[tokio::test]
    async fn an_unreadable_tcp_record_is_set_aside_and_named() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-session-tcp-record-{}", Uuid::new_v4()));
        let (registry, _active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let target = registry.create_session(Some("Relay".into())).unwrap();
        let history = registry
            .session_storage_path(target.id)
            .unwrap()
            .join("tcp-history");
        std::fs::create_dir_all(&history).unwrap();
        let path = history.join(format!("{}.json", Uuid::new_v4()));
        std::fs::write(&path, b"{\"id\":").unwrap();

        // Who only reads the session changes nothing on disk.
        drop(registry.load_context_read_only(target.id).unwrap());
        assert!(path.exists());

        let session = registry.load_context(target.id).unwrap();
        assert!(!session.tcp_capture.status().await.load_error);
        assert!(!path.exists());
        let aside = std::fs::read_dir(&history)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .file_name()
            .into_string()
            .unwrap();
        let events = session.event_log.list(None).await;
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].title, "Part of the TCP history could not be read");
        assert!(events[0].message.contains(&aside), "{}", events[0].message);
        drop(session);

        // The record has another name now: no later load finds it again.
        let session = registry.load_context(target.id).unwrap();
        assert_eq!(session.event_log.list(None).await.len(), 1);
        let state = super::state_path(session.storage_dir());
        drop(session);

        // A session that needs no room opens on a full disk too.
        std::fs::write(&path, b"{\"id\":").unwrap();
        let full_disks = || crate::store::FULL_DISKS.lock().unwrap();
        full_disks().push(state.clone());
        let opened = registry.load_context(target.id);
        full_disks().retain(|full| *full != state);
        assert_eq!(opened.unwrap().event_log.list(None).await.len(), 2);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn deletion_survives_restart_rotation_and_compaction_with_survivor_bodies() {
        for mode in ["active", "rotated", "compacted"] {
            let data_dir = std::env::temp_dir()
                .join(format!("sniper-delete-restart-{mode}-{}", Uuid::new_v4()));
            let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
            let removed = deletion_test_record(1);
            let survivor = deletion_test_record(2);
            let removed_id = removed.id;
            let survivor_id = survivor.id;
            active.store.insert(removed).await;
            active.store.insert(survivor.clone()).await;
            active.persist().await.unwrap();
            let session_id = active.id();
            drop(active);
            let loaded = registry.load_context(session_id).unwrap();
            assert_eq!(loaded.store.delete_ids(&[removed_id]).await.unwrap(), 1);
            if mode == "rotated" {
                let entries = loaded.store.snapshot_for_persistence(None).await.unwrap();
                assert_eq!(entries.len(), 1);
            } else if mode == "compacted" {
                loaded.persist().await.unwrap();
            }
            drop(loaded);
            drop(registry);
            let (registry, loaded) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
            assert_eq!(loaded.store.len().await, 1, "{mode}");
            assert!(loaded.store.get(removed_id).await.is_none(), "{mode}");
            let restored = loaded.store.get(survivor_id).await.unwrap();
            assert_eq!(
                serde_json::to_value(restored).unwrap(),
                serde_json::to_value(&survivor).unwrap(),
                "{mode}"
            );
            let storage_dir = registry.session_storage_path(session_id).unwrap();
            drop(loaded);
            std::fs::remove_file(super::transactions_meta_path(&storage_dir)).unwrap();
            let reloaded = registry.load_context(session_id).unwrap();
            assert!(reloaded.store.get(removed_id).await.is_none(), "{mode}");
            assert_eq!(
                serde_json::to_value(reloaded.store.get(survivor_id).await.unwrap()).unwrap(),
                serde_json::to_value(&survivor).unwrap(),
                "{mode}"
            );
            drop(reloaded);
            drop(registry);
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    #[tokio::test]
    async fn deletion_replay_preserves_survivor_annotations_when_metadata_is_rebuilt() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-delete-annotation-restart-{}",
            Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let removed = deletion_test_record(1);
        let survivor = deletion_test_record(2);
        let removed_id = removed.id;
        let survivor_id = survivor.id;
        active.store.insert(removed).await;
        active.store.insert(survivor).await;
        active.persist().await.unwrap();
        let session_id = active.id();
        drop(active);
        let loaded = registry.load_context(session_id).unwrap();
        loaded
            .store
            .update_annotations_durable(
                survivor_id,
                Some(Some("green".into())),
                Some(Some("keep this fixture".into())),
            )
            .await
            .unwrap()
            .unwrap();
        let expected = loaded.store.get(survivor_id).await.unwrap();
        loaded.store.delete_ids(&[removed_id]).await.unwrap();
        drop(loaded);
        let loaded = registry.load_context(session_id).unwrap();
        assert_eq!(
            serde_json::to_value(loaded.store.get(survivor_id).await.unwrap()).unwrap(),
            serde_json::to_value(&expected).unwrap()
        );
        let storage_dir = registry.session_storage_path(session_id).unwrap();
        drop(loaded);
        std::fs::remove_file(super::transactions_meta_path(&storage_dir)).unwrap();
        let rebuilt = registry.load_context(session_id).unwrap();
        assert!(rebuilt.store.get(removed_id).await.is_none());
        assert_eq!(
            serde_json::to_value(rebuilt.store.get(survivor_id).await.unwrap()).unwrap(),
            serde_json::to_value(&expected).unwrap()
        );
        drop(rebuilt);
        drop(registry);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn deletion_replay_blocks_checkpoint_duplicates_and_backfill_resurrection() {
        let storage_dir =
            std::env::temp_dir().join(format!("sniper-delete-replay-backfill-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&storage_dir).unwrap();
        let deleted_snapshot = deletion_test_record(3);
        let survivor = deletion_test_record(4);
        let deleted_backfill = deletion_test_record(1);
        let retained_backfill = deletion_test_record(2);
        let unseen_deleted = deletion_test_record(5);
        let deleted_ids = vec![deleted_snapshot.id, deleted_backfill.id, unseen_deleted.id];
        let journal = super::transaction_journal_path(&storage_dir);
        let checkpoint = transaction_journal_checkpoint_path(&journal);
        std::fs::write(
            checkpoint,
            deletion_journal_bytes(&[
                TransactionJournalEntry::Insert {
                    record: deleted_backfill.clone(),
                },
                TransactionJournalEntry::Insert {
                    record: retained_backfill.clone(),
                },
                TransactionJournalEntry::Delete {
                    ids: deleted_ids.clone(),
                },
            ]),
        )
        .unwrap();
        std::fs::write(
            &journal,
            deletion_journal_bytes(&[
                TransactionJournalEntry::Insert {
                    record: deleted_snapshot.clone(),
                },
                TransactionJournalEntry::Insert {
                    record: deleted_backfill,
                },
                TransactionJournalEntry::Insert {
                    record: unseen_deleted,
                },
                TransactionJournalEntry::Update {
                    record: deleted_snapshot.clone(),
                },
            ]),
        )
        .unwrap();
        let mut snapshot = super::StoredSessionSnapshot {
            transactions: vec![survivor.clone(), deleted_snapshot],
            ..Default::default()
        };
        let result =
            super::replay_transaction_journal(&storage_dir, 2, &mut snapshot, false).unwrap();
        assert!(result.mutated_snapshot);
        let retained: HashSet<_> = snapshot
            .transactions
            .iter()
            .map(|record| record.id)
            .collect();
        assert_eq!(retained, HashSet::from([survivor.id, retained_backfill.id]));
        assert!(deleted_ids
            .iter()
            .all(|id| !result.replayed_transaction_ids.contains(id)));
        let _ = std::fs::remove_dir_all(storage_dir);
    }

    #[test]
    fn deletion_replay_ignores_partial_tombstone_without_removing_records() {
        let storage_dir =
            std::env::temp_dir().join(format!("sniper-delete-partial-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&storage_dir).unwrap();
        let record = deletion_test_record(1);
        let mut tombstone = deletion_journal_bytes(&[TransactionJournalEntry::Delete {
            ids: vec![record.id],
        }]);
        tombstone.pop();
        std::fs::write(super::transaction_journal_path(&storage_dir), tombstone).unwrap();
        let mut snapshot = super::StoredSessionSnapshot {
            transactions: vec![record.clone()],
            ..Default::default()
        };
        let result =
            super::replay_transaction_journal(&storage_dir, usize::MAX, &mut snapshot, false)
                .unwrap();
        assert!(!result.mutated_snapshot);
        assert_eq!(snapshot.transactions.len(), 1);
        assert_eq!(snapshot.transactions[0].id, record.id);
        let _ = std::fs::remove_dir_all(storage_dir);
    }

    #[tokio::test]
    async fn registry_replays_transaction_journal_checkpoint_before_active_journal() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-checkpoint-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let old_record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "checkpoint.example:443".to_string(),
            "/checkpoint".to_string(),
            Some(200),
            1,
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
            None,
            vec![],
            None,
            None,
        );
        let new_record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "active.example:443".to_string(),
            "/active".to_string(),
            Some(200),
            1,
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
            None,
            vec![],
            None,
            None,
        );

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let journal_path = super::transaction_journal_path(&storage_dir);
        let checkpoint_path = transaction_journal_checkpoint_path(&journal_path);

        let mut checkpoint = Vec::new();
        serde_json::to_writer(
            &mut checkpoint,
            &TransactionJournalEntry::Insert { record: old_record },
        )
        .unwrap();
        checkpoint.push(b'\n');
        std::fs::write(&checkpoint_path, checkpoint).unwrap();

        let mut active_journal = Vec::new();
        serde_json::to_writer(
            &mut active_journal,
            &TransactionJournalEntry::Insert { record: new_record },
        )
        .unwrap();
        active_journal.push(b'\n');
        std::fs::write(&journal_path, active_journal).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(restored.len(), 2);
        assert_eq!(restored[0].host, "active.example:443");
        assert_eq!(restored[1].host, "checkpoint.example:443");
        assert_eq!(std::fs::metadata(&journal_path).unwrap().len(), 0);
        assert!(!checkpoint_path.exists());
    }

    #[tokio::test]
    async fn registry_compacts_duplicate_checkpoint_without_repeated_event_gap() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-duplicate-checkpoint-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();
        let storage_dir = registry.session_storage_path(active.id()).unwrap();

        let mut record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "duplicate-checkpoint.example:443".to_string(),
            "/snapshot".to_string(),
            Some(200),
            1,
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
            None,
            vec![],
            None,
            None,
        );
        record.sequence = 1;
        super::write_json(
            &super::snapshot_path(&storage_dir),
            &super::StoredSessionSnapshot {
                transactions: vec![record.clone()],
                transaction_event_sequence: 1,
                ..Default::default()
            },
        )
        .unwrap();

        let journal_path = super::transaction_journal_path(&storage_dir);
        let checkpoint_path = transaction_journal_checkpoint_path(&journal_path);
        let mut checkpoint = Vec::new();
        serde_json::to_writer(&mut checkpoint, &TransactionJournalEntry::Insert { record })
            .unwrap();
        checkpoint.push(b'\n');
        std::fs::write(&checkpoint_path, checkpoint).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].host, "duplicate-checkpoint.example:443");
        assert_eq!(loaded.store.latest_event_sequence(), 2);
        assert!(!checkpoint_path.exists());

        let persisted: super::StoredSessionSnapshot =
            serde_json::from_slice(&std::fs::read(super::snapshot_path(&storage_dir)).unwrap())
                .unwrap();
        assert_eq!(persisted.transaction_event_sequence, 2);
        // Records live in transactions.ndjson, not inside snapshot.json.
        assert!(persisted.transactions.is_empty());
        assert_eq!(
            super::read_transactions_file(&storage_dir).unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn registry_keeps_replayed_checkpoint_entries_when_journal_rotates_before_snapshot() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-merge-checkpoint-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let old_record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "checkpoint.example:443".to_string(),
            "/checkpoint".to_string(),
            Some(200),
            1,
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
            None,
            vec![],
            None,
            None,
        );
        let new_record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "active.example:443".to_string(),
            "/active".to_string(),
            Some(200),
            1,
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
            None,
            vec![],
            None,
            None,
        );

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let journal_path = super::transaction_journal_path(&storage_dir);
        let checkpoint_path = transaction_journal_checkpoint_path(&journal_path);
        let mut checkpoint = Vec::new();
        serde_json::to_writer(
            &mut checkpoint,
            &TransactionJournalEntry::Insert { record: old_record },
        )
        .unwrap();
        checkpoint.push(b'\n');
        std::fs::write(&checkpoint_path, checkpoint).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        loaded.store.insert(new_record).await;
        loaded
            .store
            .snapshot_for_persistence(Some(32))
            .await
            .unwrap();

        let reloaded = registry.load_context(active.id()).unwrap();
        let restored = reloaded.store.snapshot(Some(10)).await;

        assert_eq!(restored.len(), 2);
        assert!(restored
            .iter()
            .any(|record| record.host == "active.example:443"));
        assert!(restored
            .iter()
            .any(|record| record.host == "checkpoint.example:443"));
    }

    #[tokio::test]
    async fn registry_checkpoint_annotations_do_not_overwrite_snapshot_records() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-checkpoint-annotation-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let mut record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "checkpoint-annotation.example:443".to_string(),
            "/checkpoint-annotation".to_string(),
            Some(200),
            1,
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
            None,
            vec![],
            None,
            None,
        );
        record.sequence = 9;
        record.color_tag = Some("blue".to_string());
        let record_id = record.id;

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let snapshot = super::StoredSessionSnapshot {
            transactions: vec![record],
            ..Default::default()
        };
        super::write_json(&super::snapshot_path(&storage_dir), &snapshot).unwrap();

        let journal_path = super::transaction_journal_path(&storage_dir);
        let checkpoint_path = transaction_journal_checkpoint_path(&journal_path);
        let mut checkpoint = Vec::new();
        serde_json::to_writer(
            &mut checkpoint,
            &TransactionJournalEntry::Annotation {
                id: record_id,
                color_tag: Some(NullableStringPatch::Set("red".to_string())),
                user_note: None,
                annotation_revision: Some(1),
                previous_annotation_revision: Some(0),
                annotation_client_id: None,
                annotation_client_version: None,
                previous_color_tag: None,
                previous_user_note: None,
            },
        )
        .unwrap();
        checkpoint.push(b'\n');
        std::fs::write(checkpoint_path, checkpoint).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].color_tag.as_deref(), Some("blue"));
    }

    #[tokio::test]
    async fn registry_checkpoint_annotation_with_previous_updates_old_snapshot_record() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-checkpoint-annotation-previous-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let mut record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "checkpoint-annotation-previous.example:443".to_string(),
            "/checkpoint-annotation-previous".to_string(),
            Some(200),
            1,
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
            None,
            vec![],
            None,
            None,
        );
        record.sequence = 9;
        record.color_tag = Some("blue".to_string());
        let record_id = record.id;

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let snapshot = super::StoredSessionSnapshot {
            transactions: vec![record],
            ..Default::default()
        };
        super::write_json(&super::snapshot_path(&storage_dir), &snapshot).unwrap();

        let journal_path = super::transaction_journal_path(&storage_dir);
        let checkpoint_path = transaction_journal_checkpoint_path(&journal_path);
        let mut checkpoint = Vec::new();
        serde_json::to_writer(
            &mut checkpoint,
            &TransactionJournalEntry::Annotation {
                id: record_id,
                color_tag: Some(NullableStringPatch::Set("red".to_string())),
                user_note: None,
                annotation_revision: Some(1),
                previous_annotation_revision: Some(0),
                annotation_client_id: None,
                annotation_client_version: None,
                previous_color_tag: Some(NullableStringPatch::Set("blue".to_string())),
                previous_user_note: Some(NullableStringPatch::Clear),
            },
        )
        .unwrap();
        checkpoint.push(b'\n');
        std::fs::write(checkpoint_path, checkpoint).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].color_tag.as_deref(), Some("red"));
    }

    #[tokio::test]
    async fn registry_active_journal_annotations_still_update_snapshot_records() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-active-annotation-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        let mut record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "active-annotation.example:443".to_string(),
            "/active-annotation".to_string(),
            Some(200),
            1,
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
            None,
            vec![],
            None,
            None,
        );
        record.sequence = 11;
        record.color_tag = Some("blue".to_string());
        let record_id = record.id;

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let snapshot = super::StoredSessionSnapshot {
            transactions: vec![record],
            ..Default::default()
        };
        super::write_json(&super::snapshot_path(&storage_dir), &snapshot).unwrap();

        let journal_path = super::transaction_journal_path(&storage_dir);
        let mut journal = Vec::new();
        serde_json::to_writer(
            &mut journal,
            &TransactionJournalEntry::Annotation {
                id: record_id,
                color_tag: Some(NullableStringPatch::Set("green".to_string())),
                user_note: None,
                annotation_revision: Some(1),
                previous_annotation_revision: Some(0),
                annotation_client_id: None,
                annotation_client_version: None,
                previous_color_tag: None,
                previous_user_note: None,
            },
        )
        .unwrap();
        journal.push(b'\n');
        std::fs::write(&journal_path, journal).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].color_tag.as_deref(), Some("green"));
        assert_eq!(std::fs::metadata(&journal_path).unwrap().len(), 0);

        // Records live in transactions.ndjson, not inside snapshot.json.
        let disk_transactions = super::read_transactions_file(&storage_dir).unwrap();
        assert_eq!(disk_transactions[0].0.color_tag.as_deref(), Some("green"));

        let reloaded = registry.load_context(active.id()).unwrap();
        let reloaded_records = reloaded.store.snapshot(Some(10)).await;
        assert_eq!(reloaded_records[0].color_tag.as_deref(), Some("green"));
    }

    // The row keeps the clock of the last sniper-cli call alone, so the line of an
    // earlier one passed for new and its note came back.
    #[tokio::test]
    async fn a_second_replay_of_the_journal_brings_no_older_note_back() {
        for twice in ["one file by both names", "a load that ended before it"] {
            let (data_dir, registry, session, ids) = six_saved_rows().await;
            let (id, dir) = (session.id(), session.storage_dir().to_path_buf());
            let set = |value: &str| Some(Some(value.to_string()));
            for (color, note, client, version) in [
                (None, set("older"), "sniper-cli:1", 1),
                (None, set("newer"), "window", 5),
                (set("red"), None, "sniper-cli:2", 1),
            ] {
                let (client, version) = (Some(client.to_string()), Some(version));
                let noted = session
                    .store
                    .update_annotations_durable_with_client(ids[2], color, note, client, version);
                noted.await.unwrap().unwrap();
            }
            let rows = whole_rows(&session).await;
            drop(session);
            let journal = super::transaction_journal_path(&dir);
            if twice == "one file by both names" {
                let checkpoint = transaction_journal_checkpoint_path(&journal);
                std::fs::hard_link(&journal, checkpoint).unwrap();
            } else {
                let lines = std::fs::read(&journal).unwrap();
                drop(registry.load_context(id).unwrap());
                std::fs::write(&journal, lines).unwrap();
            }
            assert_opens_with(&registry, id, &rows, twice).await;
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    // That one left its line in the journal and not its number in the row, so the
    // next edit has the same number.
    #[tokio::test]
    async fn an_edit_after_one_that_nobody_waited_for_is_there_after_a_restart() {
        let (data_dir, registry, session, ids) = six_saved_rows().await;
        let note = |note: &str| {
            let note = Some(Some(note.to_string()));
            session.store.update_annotations_durable(ids[2], None, note)
        };
        let _ = tokio::time::timeout(std::time::Duration::ZERO, note("dropped")).await;
        note("kept").await.unwrap().unwrap();
        let (id, rows) = (session.id(), whole_rows(&session).await);
        drop(session);
        assert_opens_with(&registry, id, &rows, "an equal number").await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn registry_replays_every_journal_entry_into_the_snapshot() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-trim-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 2, 32).unwrap();

        let mut records = Vec::new();
        for sequence in 1..=4 {
            let mut record = TransactionRecord::http(
                Utc::now(),
                "GET".to_string(),
                "https".to_string(),
                format!("{sequence}.example:443"),
                format!("/{sequence}"),
                Some(200),
                1,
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
                None,
                vec![],
                None,
                None,
            );
            record.sequence = sequence;
            records.push(record);
        }

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let snapshot = super::StoredSessionSnapshot {
            transactions: vec![records[3].clone(), records[2].clone()],
            ..Default::default()
        };
        super::write_json(&super::snapshot_path(&storage_dir), &snapshot).unwrap();

        let journal_path = super::transaction_journal_path(&storage_dir);
        let mut journal = Vec::new();
        for record in records {
            serde_json::to_writer(&mut journal, &TransactionJournalEntry::Insert { record })
                .unwrap();
            journal.push(b'\n');
        }
        std::fs::write(journal_path, journal).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        // Nothing is dropped any more, so every journalled record comes back.
        // Order is not the point here — survival is.
        assert_eq!(restored.len(), 4);
        let mut hosts: Vec<_> = restored.iter().map(|r| r.host.as_str()).collect();
        hosts.sort_unstable();
        assert_eq!(
            hosts,
            vec![
                "1.example:443",
                "2.example:443",
                "3.example:443",
                "4.example:443"
            ]
        );
    }

    #[tokio::test]
    async fn registry_backfill_keeps_every_record_in_the_snapshot() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-backfill-full-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 2, 32).unwrap();

        let mut records = Vec::new();
        for sequence in 1..=4 {
            let mut record = TransactionRecord::http(
                Utc::now(),
                "GET".to_string(),
                "https".to_string(),
                format!("{sequence}.example:443"),
                format!("/{sequence}"),
                Some(200),
                1,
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
                None,
                vec![],
                None,
                None,
            );
            record.sequence = sequence;
            records.push(record);
        }

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let snapshot = super::StoredSessionSnapshot {
            transactions: vec![records[3].clone(), records[2].clone()],
            ..Default::default()
        };
        super::write_json(&super::snapshot_path(&storage_dir), &snapshot).unwrap();

        let mut journal = Vec::new();
        for record in [records[0].clone(), records[1].clone()] {
            serde_json::to_writer(&mut journal, &TransactionJournalEntry::Insert { record })
                .unwrap();
            journal.push(b'\n');
        }
        std::fs::write(super::transaction_journal_path(&storage_dir), journal).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(
            restored
                .iter()
                .map(|record| record.host.as_str())
                .collect::<Vec<_>>(),
            vec![
                "2.example:443",
                "1.example:443",
                "4.example:443",
                "3.example:443"
            ]
        );
    }

    #[tokio::test]
    async fn registry_applies_a_backfill_annotation_to_the_record_it_names() {
        fn record(sequence: u64) -> TransactionRecord {
            let mut record = TransactionRecord::http(
                Utc::now(),
                "GET".to_string(),
                "https".to_string(),
                format!("{sequence}.example:443"),
                format!("/{sequence}"),
                Some(200),
                1,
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
                None,
                vec![],
                None,
                None,
            );
            record.sequence = sequence;
            record
        }

        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-backfill-annotation-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 1, 32).unwrap();
        let retained_record = record(2);
        let backfill_record = record(1);
        let backfill_record_id = backfill_record.id;

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let snapshot = super::StoredSessionSnapshot {
            transactions: vec![retained_record],
            ..Default::default()
        };
        super::write_json(&super::snapshot_path(&storage_dir), &snapshot).unwrap();

        let journal_path = super::transaction_journal_path(&storage_dir);
        let mut journal = Vec::new();
        serde_json::to_writer(
            &mut journal,
            &TransactionJournalEntry::Insert {
                record: backfill_record,
            },
        )
        .unwrap();
        journal.push(b'\n');
        serde_json::to_writer(
            &mut journal,
            &TransactionJournalEntry::Annotation {
                id: backfill_record_id,
                color_tag: Some(NullableStringPatch::Set("red".to_string())),
                user_note: None,
                annotation_revision: Some(1),
                previous_annotation_revision: Some(0),
                annotation_client_id: None,
                annotation_client_version: None,
                previous_color_tag: None,
                previous_user_note: None,
            },
        )
        .unwrap();
        journal.push(b'\n');
        std::fs::write(&journal_path, journal).unwrap();
        let journal_len_before = std::fs::metadata(&journal_path).unwrap().len();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        // The record this annotation targets used to be trimmed away, so replay
        // changed nothing and the journal was kept. Nothing is trimmed now: the
        // annotation lands on a live record, the snapshot changes, and the journal
        // is compacted into it.
        assert!(journal_len_before > 0);
        assert_eq!(restored.len(), 2);
        let mut hosts: Vec<_> = restored.iter().map(|r| r.host.as_str()).collect();
        hosts.sort_unstable();
        assert_eq!(hosts, vec!["1.example:443", "2.example:443"]);
        assert_eq!(std::fs::metadata(&journal_path).unwrap().len(), 0);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn registry_replays_the_whole_active_journal() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-replay-bound-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 2, 32).unwrap();

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        super::write_json(
            &super::snapshot_path(&storage_dir),
            &super::StoredSessionSnapshot::default(),
        )
        .unwrap();

        let journal_path = super::transaction_journal_path(&storage_dir);
        let mut journal = Vec::new();
        for sequence in 1..=32 {
            let mut record = TransactionRecord::http(
                Utc::now(),
                "GET".to_string(),
                "https".to_string(),
                format!("{sequence}.example:443"),
                format!("/{sequence}"),
                Some(200),
                1,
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
                None,
                vec![],
                None,
                None,
            );
            record.sequence = sequence;
            serde_json::to_writer(&mut journal, &TransactionJournalEntry::Insert { record })
                .unwrap();
            journal.push(b'\n');
        }
        std::fs::write(journal_path, journal).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        // Replay is no longer bounded by a retention cap.
        assert_eq!(restored.len(), 10);
        assert_eq!(restored[0].host, "32.example:443");
        assert_eq!(restored[1].host, "31.example:443");
    }

    #[tokio::test]
    async fn registry_keeps_transactions_beyond_the_old_retention_limit() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-transaction-retention-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) =
            SessionRegistry::load_or_create_with_transaction_limit(&data_dir, 2, 5, 32).unwrap();

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        super::write_json(
            &super::snapshot_path(&storage_dir),
            &super::StoredSessionSnapshot::default(),
        )
        .unwrap();

        let journal_path = super::transaction_journal_path(&storage_dir);
        let mut journal = Vec::new();
        for sequence in 1..=8 {
            let mut record = TransactionRecord::http(
                Utc::now(),
                "GET".to_string(),
                "https".to_string(),
                format!("{sequence}.example:443"),
                format!("/{sequence}"),
                Some(200),
                1,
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
                None,
                vec![],
                None,
                None,
            );
            record.sequence = sequence;
            serde_json::to_writer(&mut journal, &TransactionJournalEntry::Insert { record })
                .unwrap();
            journal.push(b'\n');
        }
        std::fs::write(journal_path, journal).unwrap();

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;

        assert_eq!(restored.len(), 8);
        assert_eq!(
            restored
                .iter()
                .map(|record| record.host.as_str())
                .collect::<Vec<_>>(),
            vec![
                "8.example:443",
                "7.example:443",
                "6.example:443",
                "5.example:443",
                "4.example:443",
                "3.example:443",
                "2.example:443",
                "1.example:443"
            ]
        );

        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Passive storage fixtures only: insert synthetic records directly, with no
    // proxy, scanner, listener or network work. The first persist gives the older
    // rows disk locators; the second must copy them alongside the new journal row.
    #[tokio::test]
    async fn legacy_http_limit_does_not_truncate_persistence_or_restart() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-legacy-http-persist-{}", Uuid::new_v4()));
        let (registry, active) =
            SessionRegistry::load_or_create_with_transaction_limit(&data_dir, 2, 2, 2).unwrap();
        let mut expected = Vec::new();
        for sequence in 1..=2 {
            let record = deletion_test_record(sequence);
            let id = record.id;
            active.store.insert(record).await;
            active
                .store
                .update_annotations_durable(
                    id,
                    Some(Some("blue".into())),
                    Some(Some(format!("synthetic note {sequence}"))),
                )
                .await
                .unwrap()
                .unwrap();
            expected.push(active.store.get(id).await.unwrap());
        }
        active.persist().await.unwrap();
        assert!(active.store.snapshot(None).await.iter().all(|record| {
            record.request.body_preview.is_empty()
                && record.response.as_ref().unwrap().body_preview.is_empty()
        }));

        let newest = deletion_test_record(3);
        let newest_id = newest.id;
        active.store.insert(newest).await;
        expected.push(active.store.get(newest_id).await.unwrap());
        let metadata = active.persist().await.unwrap();
        let storage_dir = active.storage_dir().to_path_buf();
        let session_id = active.id();
        assert_eq!(active.store.len().await, 3);
        assert_eq!(active.journal_replay_bytes(), 0);
        drop(active);
        drop(registry);

        let (registry, loaded) =
            SessionRegistry::load_or_create_with_transaction_limit(&data_dir, 2, 2, 2).unwrap();
        assert_eq!(
            loaded.store.len().await,
            3,
            "restart must keep every HTTP record"
        );
        assert_eq!(metadata.request_count, 3);
        assert_eq!(
            super::read_transactions_file(&storage_dir).unwrap().len(),
            3
        );
        for record in &expected {
            assert_eq!(
                serde_json::to_value(loaded.store.get(record.id).await.unwrap()).unwrap(),
                serde_json::to_value(record).unwrap(),
                "rewritten locators must preserve every body and annotation"
            );
        }
        drop(loaded);
        // Also rebuild the metadata index from the durable body file, rather
        // than letting a correct index hide a truncated or stale body line.
        std::fs::remove_file(super::transactions_meta_path(&storage_dir)).unwrap();
        let rebuilt = registry.load_context(session_id).unwrap();
        assert_eq!(rebuilt.store.len().await, 3);
        for record in &expected {
            assert_eq!(
                serde_json::to_value(rebuilt.store.get(record.id).await.unwrap()).unwrap(),
                serde_json::to_value(record).unwrap()
            );
        }
        drop(rebuilt);
        drop(registry);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[tokio::test]
    async fn legacy_http_limit_does_not_cap_loaded_or_recovered_metadata_counts() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-legacy-http-counts-{}", Uuid::new_v4()));
        // Seed more than the later legacy limit without relying on the fixed
        // persist path, so this independently detects the metadata repair bug.
        let (registry, active) =
            SessionRegistry::load_or_create_with_transaction_limit(&data_dir, 2, 8, 2).unwrap();
        for sequence in 1..=3 {
            active.store.insert(deletion_test_record(sequence)).await;
        }
        active.persist().await.unwrap();
        let session_id = active.id();
        assert_eq!(active.journal_replay_bytes(), 0);
        drop(active);
        drop(registry);

        let (registry, loaded) =
            SessionRegistry::load_or_create_with_transaction_limit(&data_dir, 2, 2, 2).unwrap();
        assert_eq!(loaded.store.len().await, 3);
        assert_eq!(registry.summaries()[0].request_count, 3);
        let read_only = registry.load_context_read_only(session_id).unwrap();
        assert_eq!(read_only.summary(false).request_count, 3);
        drop(read_only);
        drop(loaded);
        drop(registry);

        // Registry recovery uses the same count helper as ordinary loading.
        std::fs::remove_file(
            data_dir
                .join(super::SESSIONS_DIR)
                .join(super::REGISTRY_FILE),
        )
        .unwrap();
        let (recovered_registry, recovered) =
            SessionRegistry::load_or_create_with_transaction_limit(&data_dir, 2, 2, 2).unwrap();
        assert_eq!(recovered.id(), session_id);
        assert_eq!(recovered.store.len().await, 3);
        assert_eq!(recovered_registry.summaries()[0].request_count, 3);
        drop(recovered);
        drop(recovered_registry);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[tokio::test]
    async fn legacy_http_limit_fix_keeps_websocket_and_event_limits() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-legacy-http-bounded-stores-{}",
            Uuid::new_v4()
        ));
        let (registry, active) =
            SessionRegistry::load_or_create_with_transaction_limit(&data_dir, 2, 1, 2).unwrap();
        for sequence in 1..=3 {
            active
                .websockets
                .open(WebSocketSessionRecord {
                    id: Uuid::new_v4(),
                    sequence,
                    started_at: Utc::now(),
                    closed_at: Some(Utc::now()),
                    duration_ms: Some(0),
                    scheme: "wss".into(),
                    host: "example.com".into(),
                    path: format!("/synthetic-{sequence}"),
                    status: Some(101),
                    request: deletion_test_record(sequence).request,
                    response: None,
                    frames: Vec::new(),
                    notes: Vec::new(),
                })
                .await;
            active
                .event_log
                .push(
                    crate::event_log::EventLevel::Info,
                    "test",
                    "synthetic event",
                    sequence.to_string(),
                )
                .await;
        }
        let metadata = active.persist().await.unwrap();
        assert_eq!(metadata.websocket_count, 2);
        assert_eq!(metadata.event_count, 2);
        drop(active);
        drop(registry);
        let (registry, loaded) =
            SessionRegistry::load_or_create_with_transaction_limit(&data_dir, 2, 1, 2).unwrap();
        let websockets = loaded.websockets.snapshot(None).await;
        assert_eq!(websockets.len(), 2);
        assert_eq!(websockets[0].sequence, 3);
        assert_eq!(websockets[1].sequence, 2);
        assert_eq!(loaded.event_log.snapshot(None).await.len(), 2);
        drop(loaded);
        drop(registry);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[tokio::test]
    async fn registry_persist_compacts_transaction_journal_after_snapshot() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-journal-compact-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (registry, active) = SessionRegistry::load_or_create(&data_dir, 32, 32).unwrap();

        active
            .store
            .insert(TransactionRecord::http(
                Utc::now(),
                "GET".to_string(),
                "https".to_string(),
                "compact.example:443".to_string(),
                "/compact".to_string(),
                Some(200),
                1,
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
                None,
                vec![],
                None,
                None,
            ))
            .await;

        active.persist().await.unwrap();

        let storage_dir = registry.session_storage_path(active.id()).unwrap();
        let journal_path = super::transaction_journal_path(&storage_dir);
        let checkpoint_path = transaction_journal_checkpoint_path(&journal_path);
        let journal_len = std::fs::metadata(&journal_path)
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        assert_eq!(journal_len, 0);
        assert!(!checkpoint_path.exists());

        let loaded = registry.load_context(active.id()).unwrap();
        let restored = loaded.store.snapshot(Some(10)).await;
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].host, "compact.example:443");
    }
    async fn snapshot_correction_fixture() -> (
        std::path::PathBuf,
        SessionRegistry,
        std::sync::Arc<super::SessionContext>,
    ) {
        let root =
            std::env::temp_dir().join(format!("sniper-snapshot-correction-{}", Uuid::new_v4()));
        let (registry, session) = SessionRegistry::load_or_create(&root, 32, 32).unwrap();
        // Restart fixtures exercise persistence only. Replayed synthetic records
        // must bypass the existing optional passive scanner recovery path.
        session
            .scanner
            .update_config(ScannerConfig {
                enabled: false,
                ..ScannerConfig::default()
            })
            .await;
        session.persist_state_only().await.unwrap();
        (root, registry, session)
    }

    // A save had a copy of each body that it was to write, beside the row's.
    #[tokio::test]
    async fn a_save_shares_its_rows_and_has_no_later_change_of_them() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let (noted, updated) = (deletion_test_record(1), deletion_test_record(2));
        let ids = [updated.id, noted.id];
        let bodies = [&updated, &noted].map(|row| row.request.body_preview.as_ptr());
        session.store.insert(noted).await;
        session.store.insert(updated).await;
        let save = session.store.snapshot_for_persistence(None).await.unwrap();
        let shared: Vec<_> = (save.iter())
            .map(|(row, _)| row.request.body_preview.as_ptr())
            .collect();
        assert_eq!(shared, bodies);

        let note = Some(Some("late".to_string()));
        let store = &session.store;
        store.update_annotations(ids[1], None, note).await.unwrap();
        let update = |row: &mut TransactionRecord| row.request.body_preview = "late".into();
        store.update_record(ids[0], update).await.unwrap();
        assert_eq!(save[1].0.user_note, None);
        assert_eq!(save[0].0.request.body_preview, "fixture request body 2");
        drop(save);

        session.persist().await.unwrap();
        drop(session);
        drop(registry);
        let (registry, loaded) = SessionRegistry::load_or_create(&root, 32, 32).unwrap();
        let rows = [ids[0], ids[1]].map(|id| loaded.store.get(id));
        let rows = futures_util::future::join_all(rows).await;
        let [updated, noted] = [&rows[0], &rows[1]].map(|row| row.as_ref().unwrap());
        assert_eq!(updated.request.body_preview, "late");
        assert_eq!(noted.request.body_preview, "fixture request body 1");
        assert_eq!(noted.user_note.as_deref(), Some("late"));
        drop(loaded);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn snapshot_publication_preserves_late_mutations_through_second_save_and_restart() {
        for change in [
            "insert",
            "update",
            "annotation",
            "delete",
            "clear",
            "same_id",
            "replace",
        ] {
            let (root, registry, session) = snapshot_correction_fixture().await;
            let record = deletion_test_record(1);
            let id = record.id;
            session.store.insert(record).await;
            session.persist().await.unwrap();
            let (entered, resume) = session.pause_next_snapshot(super::SnapshotTestPhase::Prepared);
            let save = tokio::spawn({
                let session = session.clone();
                async move { session.persist().await }
            });
            entered.await.unwrap();
            let mut expected_id = id;
            let mut expected_body = "fixture request body 1".to_owned();
            match change {
                "insert" => {
                    let next = deletion_test_record(2);
                    expected_id = next.id;
                    expected_body = next.request.body_preview.clone();
                    tokio::time::timeout(
                        std::time::Duration::from_secs(30),
                        session.store.insert(next),
                    )
                    .await
                    .expect("bulk snapshot preparation must not hold the mutation lock");
                }
                "update" => {
                    session
                        .store
                        .update_record_durable(id, |record| {
                            record.request.body_preview = "latest full body".into();
                            record.request.body_size = "latest full body".len();
                            record.duration_ms = 77;
                        })
                        .await
                        .unwrap()
                        .unwrap();
                    expected_body = "latest full body".into();
                }
                "annotation" => {
                    session
                        .store
                        .update_annotations_durable_with_client(
                            id,
                            Some(Some("yellow".into())),
                            Some(Some("new note".into())),
                            Some("synthetic-client".into()),
                            Some(3),
                        )
                        .await
                        .unwrap()
                        .unwrap();
                }
                "delete" => {
                    session.store.delete_ids(&[id]).await.unwrap();
                }
                "clear" => {
                    session.store.delete_all().await.unwrap();
                }
                "same_id" => {
                    let mut next = session.store.get(id).await.unwrap();
                    next.request.body_preview = "same ID latest body".into();
                    next.request.body_size = next.request.body_preview.len();
                    expected_body = next.request.body_preview.clone();
                    session.store.insert(next).await;
                }
                "replace" => {
                    let mut next = session.store.get(id).await.unwrap();
                    next.request.body_preview = "replacement body".into();
                    next.request.body_size = next.request.body_preview.len();
                    expected_body = next.request.body_preview.clone();
                    session.store.replace_all(vec![next]).await;
                }
                _ => unreachable!(),
            }
            resume.send(()).unwrap();
            save.await.unwrap().unwrap();
            if change == "delete" || change == "clear" {
                assert!(session.store.get(id).await.is_none(), "{change}");
            } else {
                let current = session.store.get(expected_id).await.unwrap();
                assert_eq!(current.request.body_preview, expected_body, "{change}");
                if change == "update" {
                    assert_eq!(current.duration_ms, 77);
                }
                if change == "annotation" {
                    assert_eq!(current.user_note.as_deref(), Some("new note"));
                }
            }
            session.persist().await.unwrap();
            let storage = session.storage_dir().to_path_buf();
            drop(session);
            drop(registry);
            // The body file is authoritative even when the optional cache is rebuilt.
            std::fs::remove_file(super::transactions_meta_path(&storage)).unwrap();
            let (registry, loaded) = SessionRegistry::load_or_create(&root, 32, 32).unwrap();
            if change == "delete" || change == "clear" {
                assert!(loaded.store.get(id).await.is_none(), "{change}");
            } else {
                let current = loaded.store.get(expected_id).await.unwrap();
                assert_eq!(
                    current.request.body_preview, expected_body,
                    "restart {change}"
                );
                if change == "update" {
                    assert_eq!(current.duration_ms, 77);
                }
                if change == "annotation" {
                    assert_eq!(current.user_note.as_deref(), Some("new note"));
                    assert_eq!(current.color_tag.as_deref(), Some("yellow"));
                    assert_eq!(
                        current.annotation_client_versions.get("synthetic-client"),
                        Some(&3)
                    );
                    assert_eq!(current.annotation_revision, 1);
                }
            }
            drop(loaded);
            drop(registry);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn snapshot_failure_after_publication_keeps_live_locators_and_restart_bodies() {
        for failed_file in ["snapshot.json", "state.json"] {
            let (root, registry, session) = snapshot_correction_fixture().await;
            let first = deletion_test_record(1);
            let first_id = first.id;
            session.store.insert(first).await;
            session.persist().await.unwrap();
            let newest = deletion_test_record(2);
            let newest_id = newest.id;
            session.store.insert(newest).await;
            let failed_path = session.storage_dir().join(failed_file);
            std::fs::remove_file(&failed_path).unwrap();
            std::fs::create_dir(&failed_path).unwrap();
            assert!(session.persist().await.is_err());
            assert_eq!(
                session
                    .store
                    .get(first_id)
                    .await
                    .unwrap()
                    .request
                    .body_preview,
                "fixture request body 1"
            );
            assert_eq!(
                session
                    .store
                    .get(newest_id)
                    .await
                    .unwrap()
                    .request
                    .body_preview,
                "fixture request body 2"
            );
            assert!(session.journal_replay_bytes() > 0);
            std::fs::remove_dir(failed_path).unwrap();
            drop(session);
            drop(registry);
            let (registry, loaded) = SessionRegistry::load_or_create(&root, 32, 32).unwrap();
            assert_eq!(
                loaded
                    .store
                    .get(first_id)
                    .await
                    .unwrap()
                    .request
                    .body_preview,
                "fixture request body 1"
            );
            assert_eq!(
                loaded
                    .store
                    .get(newest_id)
                    .await
                    .unwrap()
                    .request
                    .body_preview,
                "fixture request body 2"
            );
            drop(loaded);
            drop(registry);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn snapshot_canceled_waiter_keeps_serialization_and_live_metadata() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        session.store.insert(deletion_test_record(1)).await;
        let (entered, resume) = session.pause_next_snapshot(super::SnapshotTestPhase::Prepared);
        let save = tokio::spawn({
            let session = session.clone();
            async move { session.persist().await }
        });
        entered.await.unwrap();
        save.abort();
        assert!(save.await.unwrap_err().is_cancelled());
        session.store.insert(deletion_test_record(2)).await;
        let (next_entered, next_resume) =
            session.pause_next_snapshot(super::SnapshotTestPhase::Prepared);
        let mut next = tokio::spawn({
            let session = session.clone();
            async move { session.persist().await }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), &mut next)
                .await
                .is_err()
        );
        resume.send(()).unwrap();
        next_entered.await.unwrap();
        assert_eq!(
            session.summary(true).request_count,
            1,
            "the canceled first save must publish its own metadata"
        );
        next_resume.send(()).unwrap();
        next.await.unwrap().unwrap();
        assert_eq!(session.summary(true).request_count, 2);
        assert_eq!(
            session.transaction_compacted_event_sequence(),
            session.store.latest_event_sequence()
        );
        drop(session);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn snapshot_publication_blocks_lazy_reads_until_new_offsets_are_installed() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let first = deletion_test_record(1);
        let id = first.id;
        session.store.insert(first).await;
        session.persist().await.unwrap();
        session.store.insert(deletion_test_record(2)).await;
        let (entered, resume) = session.pause_next_snapshot(super::SnapshotTestPhase::BeforeRename);
        let save = tokio::spawn({
            let session = session.clone();
            async move { session.persist().await }
        });
        entered.await.unwrap();
        let mut read = tokio::spawn({
            let session = session.clone();
            async move { session.store.get(id).await }
        });
        let mut update = tokio::spawn({
            let session = session.clone();
            async move {
                session
                    .store
                    .update_record_durable(id, |row| {
                        row.request.body_preview = "fixture latest body".into();
                        row.request.body_size = row.request.body_preview.len();
                    })
                    .await
            }
        });
        let mut search = tokio::spawn({
            let session = session.clone();
            async move {
                session
                    .store
                    .search_bodies(
                        &crate::store::ListFilters::default(),
                        &crate::store::BodySearchRequest {
                            value: "fixture".into(),
                            sides: crate::store::BodySearchSides::default(),
                            case_sensitive: true,
                            max_matches: 100,
                            byte_budget: 100_000,
                            context_bytes: 20,
                        },
                    )
                    .await
            }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), &mut read)
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), &mut update)
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), &mut search)
                .await
                .is_err()
        );
        resume.send(()).unwrap();
        save.await.unwrap().unwrap();
        let body = read.await.unwrap().unwrap().request.body_preview;
        assert!(body == "fixture request body 1" || body == "fixture latest body");
        update.await.unwrap().unwrap().unwrap();
        let scanned = search.await.unwrap();
        if scanned.complete {
            assert_eq!(scanned.unsearchable, 0);
            assert!(scanned.transactions.iter().any(|hit| hit.id == id));
        } else {
            // A full edit after candidate capture makes that candidate partial;
            // it must never silently substitute another row's body.
            assert_eq!(scanned.unsearchable, 1);
        }
        let latest = session
            .store
            .search_bodies(
                &crate::store::ListFilters::default(),
                &crate::store::BodySearchRequest {
                    value: "fixture latest body".into(),
                    sides: crate::store::BodySearchSides::default(),
                    case_sensitive: true,
                    max_matches: 100,
                    byte_budget: 100_000,
                    context_bytes: 20,
                },
            )
            .await;
        assert!(latest.complete);
        assert_eq!(latest.unsearchable, 0);
        assert!(latest.transactions.iter().any(|hit| hit.id == id));
        assert_eq!(
            session.store.get(id).await.unwrap().request.body_preview,
            "fixture latest body"
        );
        drop(session);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn snapshot_missing_or_mismatched_source_fails_without_publishing_empty_bodies() {
        for missing in [true, false] {
            let (root, registry, session) = snapshot_correction_fixture().await;
            let first = deletion_test_record(1);
            let id = first.id;
            session.store.insert(first).await;
            session.persist().await.unwrap();
            let path = super::transactions_path(session.storage_dir());
            let original = std::fs::read(&path).unwrap();
            if missing {
                std::fs::remove_file(&path).unwrap();
            } else {
                let mut wrong: TransactionRecord =
                    serde_json::from_slice(original.strip_suffix(b"\n").unwrap()).unwrap();
                wrong.id = Uuid::new_v4();
                let mut bytes = serde_json::to_vec(&wrong).unwrap();
                bytes.push(b'\n');
                std::fs::write(&path, bytes).unwrap();
            }
            assert!(session.persist().await.is_err());
            if missing {
                assert!(!path.exists());
            }
            std::fs::write(&path, original).unwrap();
            assert_eq!(
                session.store.get(id).await.unwrap().request.body_preview,
                "fixture request body 1"
            );
            drop(session);
            drop(registry);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn snapshot_unreadable_same_id_insert_blocks_save_without_overwriting_source() {
        for prepared_first in [false, true] {
            for missing in [false, true] {
                let (root, registry, session) = snapshot_correction_fixture().await;
                let original = deletion_test_record(1);
                let id = original.id;
                session.store.insert(original).await;
                session.persist().await.unwrap();
                let pending = if prepared_first {
                    let (entered, resume) =
                        session.pause_next_snapshot(super::SnapshotTestPhase::Prepared);
                    let save = tokio::spawn({
                        let session = session.clone();
                        async move { session.persist().await }
                    });
                    entered.await.unwrap();
                    Some((save, resume))
                } else {
                    None
                };
                let path = super::transactions_path(session.storage_dir());
                let damaged = if missing {
                    std::fs::remove_file(&path).unwrap();
                    None
                } else {
                    let unrelated = deletion_test_record(3);
                    let mut bytes = serde_json::to_vec(&unrelated).unwrap();
                    bytes.push(b'\n');
                    std::fs::write(&path, &bytes).unwrap();
                    Some(bytes)
                };
                let mut replacement = deletion_test_record(2);
                replacement.id = id;
                session.store.insert(replacement).await;
                let result = if let Some((save, resume)) = pending {
                    resume.send(()).unwrap();
                    save.await.unwrap()
                } else {
                    session.persist().await
                };
                assert!(
                    result.is_err(),
                    "unresolved older body must prevent publication"
                );
                assert_eq!(session.store.len().await, 2);
                assert_eq!(
                    session.store.get(id).await.unwrap().request.body_preview,
                    "fixture request body 2"
                );
                match damaged {
                    Some(bytes) => assert_eq!(std::fs::read(&path).unwrap(), bytes),
                    None => assert!(!path.exists()),
                }
                drop(session);
                drop(registry);
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn snapshot_equal_length_rewrite_has_no_stale_metadata_window() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let first = deletion_test_record(1);
        let id = first.id;
        session.store.insert(first).await;
        session.persist().await.unwrap();
        let before = std::fs::metadata(super::transactions_path(session.storage_dir()))
            .unwrap()
            .len();
        session
            .store
            .update_record_durable(id, |row| {
                row.request.body_preview = "fixture request body 2".into();
            })
            .await
            .unwrap();
        let (entered, resume) = session.pause_next_snapshot(super::SnapshotTestPhase::Published);
        let save = tokio::spawn({
            let session = session.clone();
            async move { session.persist().await }
        });
        entered.await.unwrap();
        assert_eq!(
            std::fs::metadata(super::transactions_path(session.storage_dir()))
                .unwrap()
                .len(),
            before
        );
        assert!(!super::transactions_meta_path(session.storage_dir()).exists());
        assert_eq!(
            session.store.get(id).await.unwrap().request.body_preview,
            "fixture request body 2"
        );
        let recovered =
            super::load_session_snapshot_read_only(session.storage_dir(), 32, 32).unwrap();
        let row = recovered
            .transactions
            .iter()
            .find(|row| row.id == id)
            .unwrap();
        assert_eq!(
            row.request.body_preview, "fixture request body 2",
            "crash-window load must rebuild from the published body file"
        );
        resume.send(()).unwrap();
        save.await.unwrap().unwrap();
        drop(session);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn snapshot_cleanup_failure_does_not_confirm_compaction_or_change_save_contract() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        session.store.insert(deletion_test_record(1)).await;
        session.persist().await.unwrap();
        let old_boundary = session.transaction_compacted_event_sequence();
        session.store.insert(deletion_test_record(2)).await;
        let (entered, resume) =
            session.pause_next_snapshot(super::SnapshotTestPhase::BeforeCleanup);
        let save = tokio::spawn({
            let session = session.clone();
            async move { session.persist().await }
        });
        entered.await.unwrap();
        let checkpoint = transaction_journal_checkpoint_path(&super::transaction_journal_path(
            session.storage_dir(),
        ));
        std::fs::remove_file(&checkpoint).unwrap();
        std::fs::create_dir(&checkpoint).unwrap();
        resume.send(()).unwrap();
        assert!(save.await.unwrap().is_ok());
        assert_eq!(session.transaction_compacted_event_sequence(), old_boundary);
        assert_eq!(session.summary(true).request_count, 2);
        std::fs::remove_dir(checkpoint).unwrap();
        session.persist().await.unwrap();
        assert_eq!(
            session.transaction_compacted_event_sequence(),
            session.store.latest_event_sequence()
        );
        drop(session);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn retention_snapshot_cancellation_late_trim_and_cleanup_failure_keep_exact_boundary() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let mut ids = Vec::new();
        for index in 1..=5 {
            let record = deletion_test_record(index);
            ids.push(record.id);
            session.store.insert(record).await;
        }
        session.persist().await.unwrap();

        // A canceled waiter must not strand an already-persisted trim as pending.
        let first_trim = session
            .store
            .trim_retention(4, &HashSet::new(), 256)
            .await
            .unwrap();
        assert_eq!(first_trim.deleted_ids, vec![ids[0]]);
        assert!(session.store.retention_compaction_pending());
        let (entered, resume) = session.pause_next_snapshot(super::SnapshotTestPhase::Prepared);
        let save = tokio::spawn({
            let session = session.clone();
            async move { session.persist().await }
        });
        entered.await.unwrap();
        save.abort();
        assert!(save.await.unwrap_err().is_cancelled());
        resume.send(()).unwrap();
        drop(session.owned_persist_guard().await);
        assert_eq!(
            session.transaction_compacted_event_sequence(),
            first_trim.event_sequence
        );
        assert!(!session.store.retention_compaction_pending());
        assert!(
            !crate::history_retention::snapshot(&session, false, false, None)
                .await
                .status
                .disk_cleanup_pending
        );

        // The next canceled writer may cover only the trim in its captured plan.
        let captured_trim = session
            .store
            .trim_retention(3, &HashSet::new(), 256)
            .await
            .unwrap();
        assert_eq!(captured_trim.deleted_ids, vec![ids[1]]);
        let (entered, resume) = session.pause_next_snapshot(super::SnapshotTestPhase::Prepared);
        let save = tokio::spawn({
            let session = session.clone();
            async move { session.persist().await }
        });
        entered.await.unwrap();
        save.abort();
        assert!(save.await.unwrap_err().is_cancelled());
        let late_trim = session
            .store
            .trim_retention(2, &HashSet::new(), 256)
            .await
            .unwrap();
        assert_eq!(late_trim.deleted_ids, vec![ids[2]]);
        assert!(late_trim.event_sequence > captured_trim.event_sequence);
        resume.send(()).unwrap();
        drop(session.owned_persist_guard().await);
        assert_eq!(
            session.transaction_compacted_event_sequence(),
            captured_trim.event_sequence
        );
        assert!(session.store.retention_compaction_pending());
        let persisted: super::StoredSessionSnapshot = serde_json::from_slice(
            &std::fs::read(super::snapshot_path(session.storage_dir())).unwrap(),
        )
        .unwrap();
        assert_eq!(
            persisted.transaction_event_sequence,
            captured_trim.event_sequence
        );
        let readonly = registry.load_context_read_only(session.id()).unwrap();
        assert!(!readonly.scanner.get_config().await.enabled);
        assert_eq!(readonly.store.len().await, 2);
        assert!(readonly.store.retention_compaction_pending());
        assert!(
            crate::history_retention::snapshot(&readonly, false, false, None)
                .await
                .status
                .disk_cleanup_pending
        );
        drop(readonly);

        // Body/state publication succeeds, but a failed purge cannot advance
        // either cleanup boundary or claim the retained tombstone was compacted.
        let (entered, resume) =
            session.pause_next_snapshot(super::SnapshotTestPhase::BeforeCleanup);
        let save = tokio::spawn({
            let session = session.clone();
            async move { session.persist().await }
        });
        entered.await.unwrap();
        let checkpoint = transaction_journal_checkpoint_path(&super::transaction_journal_path(
            session.storage_dir(),
        ));
        std::fs::remove_file(&checkpoint).unwrap();
        std::fs::create_dir(&checkpoint).unwrap();
        resume.send(()).unwrap();
        assert!(
            save.await.unwrap().is_ok(),
            "cleanup warnings preserve the save contract"
        );
        assert_eq!(
            session.transaction_compacted_event_sequence(),
            captured_trim.event_sequence
        );
        assert!(session.store.retention_compaction_pending());
        let status = crate::history_retention::snapshot(&session, false, false, None).await;
        assert!(status.status.disk_cleanup_pending);
        assert!(status.status.pending);
        for (index, id) in ids.iter().enumerate() {
            if index < 3 {
                assert!(session.store.get(*id).await.is_none());
            } else {
                assert_eq!(
                    session.store.get(*id).await.unwrap().request.body_preview,
                    format!("fixture request body {}", index + 1)
                );
            }
        }

        std::fs::remove_dir(checkpoint).unwrap();
        session.persist().await.unwrap();
        assert_eq!(
            session.transaction_compacted_event_sequence(),
            late_trim.event_sequence
        );
        assert!(!session.store.retention_compaction_pending());
        drop(session);
        drop(registry);
        let (registry, reloaded) = SessionRegistry::load_or_create(&root, 32, 32).unwrap();
        assert!(!reloaded.scanner.get_config().await.enabled);
        assert_eq!(reloaded.store.len().await, 2);
        assert!(!reloaded.store.retention_compaction_pending());
        for (index, id) in ids.iter().enumerate().skip(3) {
            assert_eq!(
                reloaded.store.get(*id).await.unwrap().request.body_preview,
                format!("fixture request body {}", index + 1)
            );
        }
        drop(reloaded);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn snapshot_cancellation_after_rotation_before_dispatch_preserves_checkpoint() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let record = deletion_test_record(1);
        let id = record.id;
        session.store.insert(record).await;
        let (entered, _resume) = session.pause_next_snapshot_capture();
        let save = tokio::spawn({
            let session = session.clone();
            async move { session.persist().await }
        });
        entered.await.unwrap();
        save.abort();
        assert!(save.await.unwrap_err().is_cancelled());
        assert!(session.journal_replay_bytes() > 0);
        let next = deletion_test_record(2);
        let next_id = next.id;
        session.store.insert(next).await;
        session.persist().await.unwrap();
        drop(session);
        drop(registry);
        let (registry, loaded) = SessionRegistry::load_or_create(&root, 32, 32).unwrap();
        assert_eq!(
            loaded.store.get(id).await.unwrap().request.body_preview,
            "fixture request body 1"
        );
        assert_eq!(
            loaded
                .store
                .get(next_id)
                .await
                .unwrap()
                .request
                .body_preview,
            "fixture request body 2"
        );
        drop(loaded);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[tokio::test]
    async fn snapshot_duplicate_rows_keep_order_and_distinct_bodies_across_restarts() {
        let (root, mut registry, mut session) = snapshot_correction_fixture().await;
        let mut first = deletion_test_record(1);
        first.user_note = Some("older duplicate note".into());
        first.color_tag = Some("blue".into());
        first.annotation_revision = 8;
        first
            .annotation_client_versions
            .insert("older-client".into(), 4);
        let duplicate_id = first.id;
        let mut second = deletion_test_record(2);
        second.id = duplicate_id;
        let unique = deletion_test_record(3);
        let unique_id = unique.id;
        session.store.insert(first).await;
        session.store.insert(second).await;
        session.store.insert(unique).await;
        session
            .store
            .update_annotations_durable_with_client(
                duplicate_id,
                Some(Some("yellow".into())),
                Some(Some("newest duplicate note".into())),
                Some("newest-client".into()),
                Some(7),
            )
            .await
            .unwrap()
            .unwrap();
        session.persist().await.unwrap();
        let storage = session.storage_dir().to_path_buf();
        let checkpoint =
            transaction_journal_checkpoint_path(&super::transaction_journal_path(&storage));
        std::fs::write(checkpoint, b"").unwrap();
        for _ in 0..3 {
            drop(session);
            drop(registry);
            (registry, session) = SessionRegistry::load_or_create(&root, 32, 32).unwrap();
            let rows = session.store.snapshot(None).await;
            assert_eq!(rows.len(), 3);
            assert_eq!(
                rows.iter().map(|row| row.id).collect::<Vec<_>>(),
                vec![unique_id, duplicate_id, duplicate_id]
            );
            assert_eq!(rows[1].request.body_preview, "fixture request body 2");
            assert_eq!(rows[2].request.body_preview, "fixture request body 1");
            assert_eq!(rows[1].user_note.as_deref(), Some("newest duplicate note"));
            assert_eq!(rows[1].color_tag.as_deref(), Some("yellow"));
            assert_eq!(rows[1].annotation_revision, 1);
            assert_eq!(
                rows[1].annotation_client_versions.get("newest-client"),
                Some(&7)
            );
            assert_eq!(rows[2].user_note.as_deref(), Some("older duplicate note"));
            assert_eq!(rows[2].color_tag.as_deref(), Some("blue"));
            assert_eq!(rows[2].annotation_revision, 8);
            assert_eq!(
                rows[2].annotation_client_versions.get("older-client"),
                Some(&4)
            );
            assert!(!rows[2]
                .annotation_client_versions
                .contains_key("newest-client"));
            assert!(
                rows[0].request.body_preview.is_empty(),
                "unique rows remain lazy"
            );
            assert_eq!(
                session
                    .store
                    .get(duplicate_id)
                    .await
                    .unwrap()
                    .request
                    .body_preview,
                "fixture request body 2"
            );
            session.persist().await.unwrap();
            let disk = super::read_transactions_file(&storage).unwrap();
            assert_eq!(
                disk.iter()
                    .map(|(row, _)| row.request.body_preview.as_str())
                    .collect::<Vec<_>>(),
                vec![
                    "fixture request body 3",
                    "fixture request body 2",
                    "fixture request body 1"
                ]
            );
        }
        drop(session);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn snapshot_duplicate_rows_with_nonempty_journals_fail_closed_without_rewriting() {
        for checkpoint in [false, true] {
            let (root, registry, session) = snapshot_correction_fixture().await;
            let first = deletion_test_record(1);
            let id = first.id;
            let mut second = deletion_test_record(2);
            second.id = id;
            session.store.insert(first).await;
            session.store.insert(second).await;
            session.persist().await.unwrap();
            let session_id = session.id();
            let storage = session.storage_dir().to_path_buf();
            drop(session);
            let journal = super::transaction_journal_path(&storage);
            let delta = if checkpoint {
                transaction_journal_checkpoint_path(&journal)
            } else {
                journal
            };
            let bytes =
                deletion_journal_bytes(&[TransactionJournalEntry::Delete { ids: vec![id] }]);
            std::fs::write(&delta, &bytes).unwrap();
            let original = std::fs::read(super::transactions_path(&storage)).unwrap();
            let error = registry
                .load_context(session_id)
                .err()
                .expect("ambiguous journal must be rejected");
            assert!(error.to_string().contains("ambiguous transaction recovery"));
            assert_eq!(
                std::fs::read(super::transactions_path(&storage)).unwrap(),
                original
            );
            assert_eq!(std::fs::read(&delta).unwrap(), bytes);
            drop(registry);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn snapshot_duplicate_row_source_mismatch_fails_without_rewriting() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let first = deletion_test_record(1);
        let id = first.id;
        let mut second = deletion_test_record(2);
        second.id = id;
        session.store.insert(first).await;
        session.store.insert(second).await;
        session.store.insert(deletion_test_record(3)).await;
        session.persist().await.unwrap();
        let session_id = session.id();
        let storage = session.storage_dir().to_path_buf();
        drop(session);
        let original = std::fs::read(super::transactions_path(&storage)).unwrap();
        let mut meta = super::read_transactions_meta(&storage).unwrap();
        meta[1].1 = meta[0].1;
        super::write_transactions_meta(&storage, original.len() as u64, &meta).unwrap();
        let meta_bytes = std::fs::read(super::transactions_meta_path(&storage)).unwrap();
        assert!(registry.load_context(session_id).is_err());
        assert_eq!(
            std::fs::read(super::transactions_path(&storage)).unwrap(),
            original
        );
        assert_eq!(
            std::fs::read(super::transactions_meta_path(&storage)).unwrap(),
            meta_bytes
        );
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_damaged_body_line_keeps_its_row_without_bodies_and_the_old_file_aside() {
        // A torn write after power loss leaves the file its size; the damaged
        // line is read when a journal replay rewrites the file on load, when
        // the next save does, or when a replayed annotation needs its body.
        // A whole line of another record still aborts the save: see
        // snapshot_missing_or_mismatched_source_fails_without_publishing_empty_bodies.
        for damage in [
            "torn-on-load",
            "torn-on-save",
            "torn-annotated",
            "schema-corrupt-json",
        ] {
            let (root, registry, session) = snapshot_correction_fixture().await;
            let mut ids = Vec::new();
            for sequence in 1..=3 {
                let record = deletion_test_record(sequence);
                ids.push(record.id);
                session.store.insert(record).await;
            }
            session.persist().await.unwrap();
            match damage {
                "torn-on-load" => {
                    session.store.insert(deletion_test_record(4)).await;
                }
                "torn-annotated" => {
                    session
                        .store
                        .update_annotations_durable_with_client(
                            ids[1],
                            None,
                            Some(Some("kept note".into())),
                            Some("client".into()),
                            Some(1),
                        )
                        .await
                        .unwrap()
                        .unwrap();
                }
                _ => {}
            }
            let session_id = session.id();
            let storage = session.storage_dir().to_path_buf();
            drop(session);
            let path = super::transactions_path(&storage);
            let meta = super::read_transactions_meta(&storage).unwrap();
            let locator = meta.iter().find(|(row, _)| row.id == ids[1]).unwrap().1;
            let mut before = std::fs::read(&path).unwrap();
            let start = locator.offset as usize;
            if damage == "schema-corrupt-json" {
                // Syntactically valid JSON with matching id, but missing
                // required TransactionRecord fields: compaction must still
                // quarantine the file and fall back to the metadata copy.
                let end = start + locator.len as usize;
                let stub = format!(r#"{{"id":"{}","corrupt":true}}"#, ids[1]);
                assert!(stub.len() <= locator.len as usize);
                before[start..end].fill(b' ');
                before[start..start + stub.len()].copy_from_slice(stub.as_bytes());
            } else {
                before[start..start + 8].copy_from_slice(&[0; 8]);
            }
            std::fs::write(&path, &before).unwrap();

            let session = registry.load_context(session_id).unwrap();
            if damage.ends_with("-on-save") || damage == "schema-corrupt-json" {
                session.persist().await.unwrap();
            }
            let aside: Vec<Vec<u8>> = std::fs::read_dir(&storage)
                .unwrap()
                .map(|entry| entry.unwrap())
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".transactions.ndjson.corrupt-")
                })
                .map(|entry| std::fs::read(entry.path()).unwrap())
                .collect();
            assert_eq!(aside, vec![before], "{damage}");
            drop(session);
            drop(registry);

            let (registry, session) = SessionRegistry::load_or_create(&root, 32, 32).unwrap();
            let kept = session.store.get(ids[1]).await.unwrap();
            assert_eq!(kept.path, "/2", "{damage}");
            assert!(kept.request.body_preview.is_empty(), "{damage}");
            if damage == "torn-annotated" {
                assert_eq!(kept.user_note.as_deref(), Some("kept note"));
            }
            for (index, sequence) in [(0, 1), (2, 3)] {
                assert_eq!(
                    session
                        .store
                        .get(ids[index])
                        .await
                        .unwrap()
                        .request
                        .body_preview,
                    format!("fixture request body {sequence}"),
                    "{damage}"
                );
            }
            drop(session);
            drop(registry);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn snapshot_ambiguous_duplicate_preflight_preserves_all_session_files() {
        fn files(root: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
            std::fs::read_dir(root)
                .unwrap()
                .map(|entry| {
                    let entry = entry.unwrap();
                    (
                        entry.file_name().to_string_lossy().into_owned(),
                        std::fs::read(entry.path()).unwrap(),
                    )
                })
                .collect()
        }
        let (root, registry, session) = snapshot_correction_fixture().await;
        let first = deletion_test_record(1);
        let id = first.id;
        let mut second = deletion_test_record(2);
        second.id = id;
        session.store.insert(first).await;
        session.store.insert(second).await;
        session.persist().await.unwrap();
        let session_id = session.id();
        let storage = session.storage_dir().to_path_buf();
        drop(session);
        std::fs::write(
            super::transaction_journal_path(&storage),
            deletion_journal_bytes(&[TransactionJournalEntry::Delete { ids: vec![id] }]),
        )
        .unwrap();
        for path in [
            super::snapshot_path(&storage),
            super::state_path(&storage),
            super::workspace_path(&storage),
        ] {
            std::fs::write(path, b"synthetic invalid JSON").unwrap();
        }
        let before = files(&storage);
        let error = registry.load_context(session_id).err().unwrap();
        assert!(error.to_string().contains("ambiguous transaction recovery"));
        assert_eq!(
            files(&storage),
            before,
            "preflight must precede every writable repair"
        );
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn overview_record(method: &str, host: &str, path: &str, seconds: i64) -> TransactionRecord {
        let message = MessageRecord {
            headers: Vec::new(),
            body_preview: String::new(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 0,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: None,
            content_decoded: false,
        };
        TransactionRecord::http(
            DateTime::<Utc>::from_timestamp(1_800_000_000 + seconds, 0).unwrap(),
            method.into(),
            "https".into(),
            host.into(),
            path.into(),
            Some(200),
            1,
            message.clone(),
            Some(message),
            Vec::new(),
            None,
            None,
        )
    }

    fn overview_finding(severity: Severity) -> ScannerFinding {
        ScannerFinding {
            id: Uuid::new_v4(),
            record_id: Uuid::new_v4(),
            found_at: Utc::now(),
            rule_id: String::new(),
            severity,
            category: "test".into(),
            title: "synthetic".into(),
            detail: String::new(),
            evidence: String::new(),
            scheme: String::new(),
            host: "example.com".into(),
            path: "/".into(),
            location: None,
            check: None,
            steps: None,
            hidden: false,
            also_at: Vec::new(),
            digest: String::new(),
            edit: None,
        }
    }

    #[test]
    fn traffic_overview_ranks_hosts_skips_tunnels_and_counts_what_the_operator_marked() {
        let mut records = vec![
            overview_record("GET", "b.example.com", "/", 1),
            overview_record("GET", "a.example.com", "/", 2),
            overview_record("GET", "b.example.com", "/", 3),
            overview_record("CONNECT", "c.example.com", "", 9),
            overview_record("GET", "", "/", 4),
        ];
        for host in [
            "d.example.com",
            "e.example.com",
            "f.example.com",
            "g.example.com",
        ] {
            records.push(overview_record("GET", host, "/", 5));
        }
        records[0].color_tag = Some("red".into());
        records[1].user_note = Some("token reuse".into());
        // A note Sniper adds itself is not the operator's mark.
        records[2].notes.push("Sent by Active Scan.".into());
        // No page asked for these.
        records.extend([(); 3].map(|_| crate::store::tests::browser_request("/")));

        let overview = super::TrafficOverview::from_records(&records, &Default::default());

        let hosts: Vec<_> = overview
            .top_hosts
            .iter()
            .map(|host| (host.host.as_str(), host.requests))
            .collect();
        assert_eq!(
            hosts,
            [
                ("b.example.com", 2),
                ("a.example.com", 1),
                ("d.example.com", 1),
                ("e.example.com", 1),
                ("f.example.com", 1)
            ]
        );
        assert_eq!(
            overview.last_captured_at,
            DateTime::<Utc>::from_timestamp(1_800_000_009, 0)
        );
        assert_eq!(overview.marked_requests, 2);

        // The Scope may name the host of the browser's own requests.
        let mut runtime = super::RuntimeSettingsSnapshot {
            scope_patterns: vec!["accounts.example.com".into()],
            ..Default::default()
        };
        let first = |runtime: &_| {
            let overview = super::TrafficOverview::from_records(&records, runtime);
            (
                overview.top_hosts[0].host.clone(),
                overview.top_hosts[0].requests,
            )
        };
        assert_eq!(first(&runtime), ("accounts.example.com".into(), 3));
        runtime.scope_patterns = vec!["b.example.com".into()];
        assert_eq!(first(&runtime), ("b.example.com".into(), 2));
    }

    // HTTPS captured through CONNECT keeps the tunnel's "host:443" while Replay
    // and scans store the bare host, so one origin was counted, and listed, twice.
    #[test]
    fn traffic_overview_counts_a_host_once_with_or_without_its_default_port() {
        let mut records = vec![
            overview_record("GET", "api.example.com:443", "/", 1),
            overview_record("GET", "api.example.com", "/", 2),
            overview_record("GET", "api.example.com:443", "/", 3),
            overview_record("GET", "api.example.com:8443", "/", 4),
            overview_record("GET", "[2001:db8::1]:443", "/", 5),
            overview_record("GET", "plain.example.com:443", "/", 6),
        ];
        records[5].scheme = "http".into();

        let overview = super::TrafficOverview::from_records(&records, &Default::default());

        let hosts: Vec<_> = overview
            .top_hosts
            .iter()
            .map(|host| (host.host.as_str(), host.requests))
            .collect();
        assert_eq!(
            hosts,
            [
                ("api.example.com", 3),
                ("[2001:db8::1]", 1),
                ("api.example.com:8443", 1),
                ("plain.example.com:443", 1)
            ]
        );
    }

    #[test]
    fn session_overview_names_scope_pins_rules_scans_and_findings_without_copying_values() {
        let mut snapshot = super::StoredSessionSnapshot::default();
        snapshot.runtime.scope_patterns = vec!["*.example.com".into(), "api.example.net".into()];
        snapshot.runtime.excluded_scope_patterns = vec!["static.example.com".into()];
        let tab = |label: &str, pinned: bool, path: &str| ReplayTabState {
            custom_label: label.into(),
            pinned,
            base_request: Some(EditableRequest {
                scheme: "https".into(),
                host: "api.example.com".into(),
                method: "POST".into(),
                path: path.into(),
                headers: Vec::new(),
                body: "secret=value".into(),
                body_encoding: BodyEncoding::Utf8,
                preview_truncated: false,
            }),
            ..Default::default()
        };
        snapshot.workspace.replay.tabs = vec![
            tab("Login bypass", true, "/login"),
            tab("", true, "/v1/orders?token=abc#top"),
            tab("Scratch", false, "/"),
        ];
        let rule =
            |description: &str, enabled: bool, target: MatchReplaceTarget| MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                id: Uuid::new_v4(),
                enabled,
                description: description.into(),
                scope: MatchReplaceScope::Request,
                target,
                search: "Bearer secret".into(),
                replace: "Bearer other".into(),
                regex: false,
                case_sensitive: false,
                host_pattern: String::new(),
                path_pattern: String::new(),
                script: None,
                used_in: None,
            };
        snapshot.match_replace_rules = vec![
            rule("Strip CSP", true, MatchReplaceTarget::HeaderName),
            rule("", true, MatchReplaceTarget::HeaderValue),
            rule("Off", false, MatchReplaceTarget::Body),
            MatchReplaceRule {
                search: String::new(),
                replace: "X-Test: 1".into(),
                ..rule("", true, MatchReplaceTarget::HeaderName)
            },
        ];
        let at =
            |seconds: i64| DateTime::<Utc>::from_timestamp(1_800_000_000 + seconds, 0).unwrap();
        snapshot.template_scans.jobs = vec![
            crate::templates::scan::ScanJob {
                status: "completed".into(),
                started_at: at(10),
                targets: vec![
                    "https://app.example.com".into(),
                    "https://api.example.com".into(),
                ],
                matched: 2,
                ..Default::default()
            },
            crate::templates::scan::ScanJob {
                status: "completed".into(),
                auto: true,
                started_at: at(30),
                targets: vec!["https://www.example.com".into()],
                ..Default::default()
            },
        ];
        snapshot.recon.jobs = vec![crate::recon::ReconJob {
            id: Uuid::new_v4(),
            target_url: "https://app.example.com/".into(),
            status: "completed".into(),
            started_at: at(20),
            finished_at: None,
            sources: Vec::new(),
            error: None,
        }];
        snapshot.scanner_findings = vec![
            overview_finding(Severity::High),
            overview_finding(Severity::Low),
            overview_finding(Severity::Low),
        ];

        let overview = super::SessionOverview::new(super::TrafficOverview::default(), &snapshot);

        assert_eq!(overview.scope, ["*.example.com", "api.example.net"]);
        assert_eq!(overview.excluded_scope, ["static.example.com"]);
        assert_eq!(
            overview.pinned_replays,
            ["Login bypass", "POST api.example.com/v1/orders"]
        );
        assert_eq!(overview.pinned_replay_count, 2);
        assert_eq!(
            overview.replace_rules,
            [
                "Strip CSP",
                "Request header value rule",
                // As Replace names it.
                "New request header"
            ]
        );
        assert_eq!(overview.replace_rule_count, 3);
        let activity: Vec<_> = overview
            .activity
            .iter()
            .map(|entry| (entry.kind.as_str(), entry.target.as_str(), entry.matched))
            .collect();
        assert_eq!(
            activity,
            [
                ("auto scan", "https://www.example.com", Some(0)),
                ("recon", "https://app.example.com/", None),
                ("manual scan", "https://app.example.com +1", Some(2)),
            ]
        );
        assert_eq!(
            overview.findings,
            super::SeverityCounts {
                high: 1,
                low: 2,
                ..Default::default()
            }
        );
        // Nothing from a request or a rule's text reaches the registry.
        let stored = serde_json::to_string(&overview).unwrap();
        for value in ["token=abc", "secret=value", "Bearer"] {
            assert!(!stored.contains(value), "{value} leaked into the overview");
        }

        let mut metadata = super::default_session_metadata("overview");
        assert!(super::update_metadata_counts_from_snapshot(
            &mut metadata,
            &snapshot,
            10,
            10
        ));
        assert_eq!(metadata.overview, overview);
        assert!(!super::update_metadata_counts_from_snapshot(
            &mut metadata,
            &snapshot,
            10,
            10
        ));
    }

    #[tokio::test]
    async fn ordinary_state_save_keeps_inactive_scope_overview_after_restart() {
        let (root, state) = metadata_commit_test_state();
        let session = state.session().await;
        let id = session.id();
        let other = state
            .create_session(Some("Scope control".into()))
            .await
            .unwrap();
        assert_ne!(id, other.id);
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                scope_patterns: Some(vec!["example.com".into()]),
                excluded_scope_patterns: Some(vec!["static.example.com".into()]),
                ..Default::default()
            })
            .await
            .unwrap();
        {
            let _guard = session.mutation_guard().await;
            state
                .persist_session_state_mutation_locked(&session)
                .await
                .unwrap();
        }
        let saved: super::StoredSessionSnapshot = serde_json::from_slice(
            &std::fs::read(super::state_path(session.storage_dir())).unwrap(),
        )
        .unwrap();
        assert_eq!(saved.runtime.scope_patterns, ["example.com"]);
        let config = state.config.clone();
        drop(session);
        drop(state);
        let restarted = crate::state::AppState::new(config).unwrap();
        // List before opening/reading the inactive context; a loaded overlay
        // would conceal stale registry metadata.
        let listed = restarted.list_session_listings().await;
        let inactive = listed.iter().find(|item| item.summary.id == id).unwrap();
        assert!(!inactive.summary.active);
        assert_eq!(inactive.overview.scope, ["example.com"]);
        assert_eq!(inactive.overview.excluded_scope, ["static.example.com"]);
        assert_eq!(inactive.summary.request_count, 0);
        assert_eq!(restarted.active_session_summary().await.id, other.id);
        let loaded = restarted.read_session_context_for_id(id).await.unwrap();
        assert_eq!(loaded.overview().await, inactive.overview);
        drop(loaded);
        drop(restarted);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn ordinary_state_save_keeps_cleared_findings_overview_after_restart() {
        let (root, state) = metadata_commit_test_state();
        let session = state.session().await;
        session
            .scanner
            .update_config(ScannerConfig {
                enabled: false,
                ..ScannerConfig::default()
            })
            .await;
        // Stored synthetic findings only: never invoke a scanner or capture.
        session
            .scanner
            .replace_all(vec![overview_finding(Severity::High)])
            .await;
        state.persist_active_session().await.unwrap();
        let id = session.id();
        let other = state
            .create_session(Some("Finding control".into()))
            .await
            .unwrap();
        assert_eq!(session.overview().await.findings.high, 1);
        session.scanner.clear().await;
        {
            let _guard = session.mutation_guard().await;
            state
                .persist_session_state_mutation_locked(&session)
                .await
                .unwrap();
        }
        let saved: super::StoredSessionSnapshot = serde_json::from_slice(
            &std::fs::read(super::state_path(session.storage_dir())).unwrap(),
        )
        .unwrap();
        assert!(saved.scanner_findings.is_empty());
        let config = state.config.clone();
        drop(session);
        drop(state);
        let restarted = crate::state::AppState::new(config).unwrap();
        let listed = restarted.list_session_listings().await;
        let inactive = listed.iter().find(|item| item.summary.id == id).unwrap();
        assert!(!inactive.summary.active);
        assert_eq!(inactive.overview.findings, super::SeverityCounts::default());
        assert_eq!(inactive.summary.request_count, 0);
        assert_eq!(restarted.active_session_summary().await.id, other.id);
        let loaded = restarted.read_session_context_for_id(id).await.unwrap();
        assert_eq!(loaded.scanner.count().await, 0);
        drop(loaded);
        drop(restarted);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn ordinary_state_save_traffic_files(
        storage: &std::path::Path,
    ) -> Vec<Option<(Vec<u8>, std::time::SystemTime)>> {
        [
            "snapshot.json",
            "transactions.ndjson",
            "transactions.meta.ndjson",
            "transactions.journal",
            "transactions.journal.checkpoint",
            "websockets.journal",
        ]
        .iter()
        .map(|name| match std::fs::read(storage.join(name)) {
            Ok(bytes) => Some((
                bytes,
                std::fs::metadata(storage.join(name))
                    .unwrap()
                    .modified()
                    .unwrap(),
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => panic!("cannot read synthetic traffic file {name}: {error}"),
        })
        .collect()
    }

    #[tokio::test]
    async fn ordinary_state_save_preserves_full_save_traffic_without_reading_bodies() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        let mut first = overview_record("GET", "first.example.com", "/", 1);
        first.user_note = Some("Synthetic marked row".into());
        first.request.body_preview = "synthetic retained body".into();
        first.request.body_size = first.request.body_preview.len();
        session.store.insert(first).await;
        let mut before = session.persist().await.unwrap();
        // A nonzero cached WebSocket count must survive without starting a
        // transport or replacing the count from this empty state-only snapshot.
        before.websocket_count = 3;
        session.replace_metadata(before.clone());
        registry.update_metadata(before.clone()).unwrap();
        // Later live traffic must not become a partial new traffic snapshot
        // just because an unrelated state component was saved.
        session
            .store
            .insert(overview_record("GET", "later.example.com", "/", 2))
            .await;
        assert_eq!(session.store.len().await, 2);
        let files = ordinary_state_save_traffic_files(session.storage_dir());
        assert!(files[0].is_some() && files[1].is_some());
        let body_path = super::transactions_path(session.storage_dir());
        let held_body = session
            .storage_dir()
            .join("synthetic-held-transactions.ndjson");
        std::fs::rename(&body_path, &held_body).unwrap();
        // A full rewrite or lazy body read cannot use this path. The state-only
        // save must succeed without touching it, not fall back to empty bodies.
        std::fs::create_dir(&body_path).unwrap();
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                scope_patterns: Some(vec!["example.com".into()]),
                ..Default::default()
            })
            .await
            .unwrap();
        let after = {
            let _guard = session.mutation_guard().await;
            session.persist_state_mutation_locked().await.unwrap()
        };
        assert!(body_path.is_dir());
        assert_eq!(
            std::fs::read(&held_body).unwrap(),
            files[1].as_ref().unwrap().0.clone()
        );
        std::fs::remove_dir(&body_path).unwrap();
        std::fs::rename(&held_body, &body_path).unwrap();
        assert_eq!(
            ordinary_state_save_traffic_files(session.storage_dir()),
            files
        );
        assert_eq!(after.request_count, before.request_count);
        assert_eq!(after.websocket_count, before.websocket_count);
        assert_eq!(after.overview.top_hosts, before.overview.top_hosts);
        assert_eq!(
            after.overview.last_captured_at,
            before.overview.last_captured_at
        );
        assert_eq!(
            after.overview.marked_requests,
            before.overview.marked_requests
        );
        assert_eq!(after.overview.scope, ["example.com"]);
        assert_eq!(after.name, before.name);
        assert_eq!(after.created_at, before.created_at);
        assert_eq!(after.last_opened_at, before.last_opened_at);
        drop(session);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn ordinary_state_save_failed_write_does_not_publish_overview() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        session
            .store
            .insert(overview_record("GET", "example.com", "/", 1))
            .await;
        registry
            .update_metadata(session.persist().await.unwrap())
            .unwrap();
        let before = session.metadata.read().unwrap().clone();
        let registry_before = std::fs::read(&registry.registry_path).unwrap();
        let files = ordinary_state_save_traffic_files(session.storage_dir());
        let path = super::state_path(session.storage_dir());
        let held_state = session.storage_dir().join("synthetic-held-state.json");
        let bytes = std::fs::read(&path).unwrap();
        std::fs::rename(&path, &held_state).unwrap();
        std::fs::create_dir(&path).unwrap();
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                scope_patterns: Some(vec!["example.com".into()]),
                ..Default::default()
            })
            .await
            .unwrap();
        {
            let _guard = session.mutation_guard().await;
            assert!(session.persist_state_mutation_locked().await.is_err());
        }
        assert_eq!(
            serde_json::to_value(&*session.metadata.read().unwrap()).unwrap(),
            serde_json::to_value(&before).unwrap()
        );
        assert_eq!(
            std::fs::read(&registry.registry_path).unwrap(),
            registry_before
        );
        assert_eq!(std::fs::read(&held_state).unwrap(), bytes);
        assert_eq!(
            ordinary_state_save_traffic_files(session.storage_dir()),
            files
        );
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&held_state, &path).unwrap();
        let retry = {
            let _guard = session.mutation_guard().await;
            session.persist_state_mutation_locked().await.unwrap()
        };
        assert_eq!(retry.overview.scope, ["example.com"]);
        registry.update_metadata(retry).unwrap();
        drop(session);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn ordinary_state_save_reports_registry_failures_after_state_publication() {
        for after_replacement in [false, true] {
            let (root, state) = metadata_commit_test_state();
            let session = state.session().await;
            session
                .runtime
                .update(RuntimeSettingsUpdate {
                    scope_patterns: Some(vec!["example.com".into()]),
                    ..Default::default()
                })
                .await
                .unwrap();
            state.sessions.fail_next_metadata_write(
                super::SessionMetadataWrite::Update,
                metadata_commit_fault(after_replacement),
            );
            let error = {
                let _guard = session.mutation_guard().await;
                state
                    .persist_session_state_mutation_locked(&session)
                    .await
                    .unwrap_err()
            };
            assert!(error.to_string().contains(if after_replacement {
                "finalization"
            } else {
                "before replacement"
            }));
            // State persistence precedes registry publication; an error must
            // not be reported as success or misrepresented as a full rollback.
            let saved: super::StoredSessionSnapshot = serde_json::from_slice(
                &std::fs::read(super::state_path(session.storage_dir())).unwrap(),
            )
            .unwrap();
            assert_eq!(saved.runtime.scope_patterns, ["example.com"]);
            assert_eq!(
                session.metadata.read().unwrap().overview.scope,
                ["example.com"]
            );
            let expected = if after_replacement {
                vec!["example.com"]
            } else {
                Vec::new()
            };
            let listed = state.sessions.listings();
            assert_eq!(listed[0].overview.scope, expected);
            let disk = metadata_commit_disk(&state.sessions);
            assert_eq!(
                metadata_commit_entry(&disk, session.id())["overview"]["scope"],
                serde_json::json!(expected)
            );
            drop(session);
            drop(state);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn ordinary_state_save_bounds_state_overview_and_omits_request_values() {
        let (root, registry, session) = snapshot_correction_fixture().await;
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                scope_patterns: Some((0..10).map(|n| format!("host-{n}.example.com")).collect()),
                excluded_scope_patterns: Some(
                    (0..10).map(|n| format!("skip-{n}.example.com")).collect(),
                ),
                ..Default::default()
            })
            .await
            .unwrap();
        let mut workspace = session.workspace.snapshot().await;
        workspace.replay.tabs = (0..7)
            .map(|n| ReplayTabState {
                id: format!("synthetic-{n}"),
                pinned: true,
                base_request: Some(EditableRequest {
                    scheme: "https".into(),
                    host: "example.com".into(),
                    method: "GET".into(),
                    path: format!("/{}?synthetic-query-value", "x".repeat(100)),
                    headers: Vec::new(),
                    body: "synthetic-body-value".into(),
                    body_encoding: BodyEncoding::Utf8,
                    preview_truncated: false,
                }),
                ..Default::default()
            })
            .collect();
        session.workspace.replace_snapshot(workspace).await;
        session
            .match_replace
            .replace_all(
                (0..7)
                    .map(|_| MatchReplaceRule {
                        annotation_only_enabled: None,
                        annotation_note: None,
                        annotation_color: None,
                        id: Uuid::new_v4(),
                        enabled: true,
                        description: "Rule ".repeat(30),
                        scope: MatchReplaceScope::Request,
                        target: MatchReplaceTarget::Body,
                        search: "synthetic-search-value".into(),
                        replace: "synthetic-replacement-value".into(),
                        regex: false,
                        case_sensitive: false,
                        host_pattern: String::new(),
                        path_pattern: String::new(),
                        script: None,
                        used_in: None,
                    })
                    .collect(),
            )
            .await;
        // The store groups by issue, not UUID or severity. Seed two distinct
        // synthetic issues so both severity assertions exercise saved metadata.
        let mut high = overview_finding(Severity::High);
        high.rule_id = "overview-fixture-high".into();
        high.title = "Synthetic high issue".into();
        let mut low = overview_finding(Severity::Low);
        low.rule_id = "overview-fixture-low".into();
        low.title = "Synthetic low issue".into();
        session.scanner.replace_all(vec![high, low]).await;
        assert_eq!(session.scanner.count().await, 2);
        let seeded = super::SeverityCounts::count(&session.scanner.snapshot(None).await);
        assert_eq!(seeded.high, 1);
        assert_eq!(seeded.low, 1);
        let metadata = {
            let _guard = session.mutation_guard().await;
            session.persist_state_mutation_locked().await.unwrap()
        };
        let overview = &metadata.overview;
        assert_eq!((overview.scope.len(), overview.scope_count), (8, 10));
        assert_eq!(
            (overview.excluded_scope.len(), overview.excluded_scope_count),
            (8, 10)
        );
        assert_eq!(
            (overview.pinned_replays.len(), overview.pinned_replay_count),
            (5, 7)
        );
        assert_eq!(
            (overview.replace_rules.len(), overview.replace_rule_count),
            (5, 7)
        );
        assert!(overview
            .pinned_replays
            .iter()
            .chain(&overview.replace_rules)
            .all(|label| label.chars().count() <= 80));
        assert_eq!(overview.findings.high, 1);
        assert_eq!(overview.findings.low, 1);
        let json = serde_json::to_string(&metadata).unwrap();
        for omitted in [
            "synthetic-query-value",
            "synthetic-body-value",
            "synthetic-search-value",
            "synthetic-replacement-value",
        ] {
            assert!(
                !json.contains(omitted),
                "request/rule value entered registry metadata"
            );
        }
        registry.update_metadata(metadata).unwrap();
        drop(session);
        drop(registry);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn directory_bytes_adds_up_files_below_a_session_folder() {
        let root = std::env::temp_dir().join(format!("sniper-overview-size-{}", Uuid::new_v4()));
        std::fs::create_dir_all(root.join("nested")).unwrap();
        std::fs::write(root.join("a"), [0u8; 100]).unwrap();
        std::fs::write(root.join("nested").join("b"), [0u8; 23]).unwrap();
        assert_eq!(super::directory_bytes(&root), 123);
        assert_eq!(super::directory_bytes(&root.join("missing")), 0);
        std::fs::remove_dir_all(root).unwrap();
    }
}
