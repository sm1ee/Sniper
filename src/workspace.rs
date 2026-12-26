use std::future::Future;

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, RwLock};
use uuid::Uuid;

use crate::{
    fuzzer::{FuzzerAttackRecord, FuzzerAttackType},
    model::{EditableRequest, RequestTargetOverride, TransactionRecord},
    ws_replay::WsReplayFrame,
};

// Kept comfortably below the 64 MB HTTP body limit (see DefaultBodyLimit in
// src/api.rs). The whole workspace is rewritten to disk on every edit, so this
// bounds both the POST and the per-edit file write.
pub const MAX_WORKSPACE_SERIALIZED_BYTES: usize = 48 * 1024 * 1024;

/// Upper bound on replay tabs a workspace may hold. Bounds the serialized
/// workspace size; shared by the UI API validator and the CLI so `replay open`
/// refuses to push past it instead of creating a workspace the server rejects.
pub const MAX_WORKSPACE_REPLAY_TABS: usize = 512;

/// Small: subscribers only need to learn that a newer revision exists, and a
/// lagged receiver simply refetches the snapshot.
const WORKSPACE_EVENT_CAPACITY: usize = 64;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceStateSnapshot {
    #[serde(default)]
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_active_session_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub client_version: u64,
    #[serde(alias = "repeater")]
    pub replay: ReplayWorkspaceState,
    #[serde(alias = "intruder")]
    pub fuzzer: FuzzerWorkspaceState,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

pub fn validate_workspace_serialized_size(
    snapshot: &WorkspaceStateSnapshot,
) -> std::result::Result<(), String> {
    let bytes = serde_json::to_vec(snapshot)
        .map_err(|error| format!("failed to measure workspace state: {error}"))?
        .len();
    if bytes > MAX_WORKSPACE_SERIALIZED_BYTES {
        return Err(format!(
            "workspace state cannot exceed {MAX_WORKSPACE_SERIALIZED_BYTES} serialized bytes"
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplayWorkspaceState {
    pub tabs: Vec<ReplayTabState>,
    pub active_tab_id: Option<String>,
    pub tab_sequence: usize,
    /// The groups of tabs that are folded to their name on the strip.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub folded_groups: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplayHistoryEntryState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<EditableRequest>,
    pub request_text: String,
    #[serde(default)]
    pub http_version_mode: String,
    pub response_record: Option<TransactionRecord>,
    /// See the same field of `ReplayTabState`.
    #[serde(default, skip_serializing)]
    pub response_record_id: Option<Uuid>,
    pub notice: String,
    pub target_scheme: String,
    pub target_host: String,
    pub target_port: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplayTabState {
    pub id: String,
    #[serde(rename = "type", default)]
    pub tab_type: String,
    pub sequence: usize,
    pub custom_label: String,
    pub base_request: Option<EditableRequest>,
    pub source_transaction_id: Option<Uuid>,
    pub notice: String,
    pub request_text: String,
    #[serde(default)]
    pub http_version_mode: String,
    pub response_record: Option<TransactionRecord>,
    /// Stands for the answer in a window's save where the one before left it
    /// here. `fill_in_named_answers` puts it back, so it is never stored.
    #[serde(default, skip_serializing)]
    pub response_record_id: Option<Uuid>,
    #[serde(default, skip_serializing)]
    pub response_record_complete: Option<bool>,
    pub target_scheme: String,
    pub target_host: String,
    pub target_port: String,
    #[serde(default)]
    pub target_manually_edited: bool,
    pub history_entries: Vec<ReplayHistoryEntryState>,
    pub history_index: Option<usize>,
    #[serde(default, skip_serializing)]
    pub history_entries_complete: Option<bool>,
    #[serde(default)]
    pub pinned: bool,
    /// Who opened it with sniper-cli (Claude, Codex, or CLI when nothing said):
    /// Replay keeps it in its own row, under that name, until a person drags
    /// it out or pins it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_by: Option<String>,
    /// Who changed, with sniper-cli, a tab a person opened; Replay marks it
    /// until viewed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_by: Option<String>,
    /// The name of the group it is in: a group is the tabs that carry one
    /// name. Empty is none. Absent is a writer that knows of no groups, and
    /// such a CLI must not end them all with its next save.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    // WebSocket tab fields
    #[serde(default)]
    pub ws_scheme: String,
    #[serde(default)]
    pub ws_host: String,
    #[serde(default)]
    pub ws_port: serde_json::Value,
    #[serde(default)]
    pub ws_path: String,
    #[serde(default)]
    pub ws_headers: Vec<serde_json::Value>,
    #[serde(default)]
    pub ws_handshake_text: String,
    #[serde(default)]
    pub ws_handshake_edited: bool,
    #[serde(default)]
    pub ws_editor_text: String,
    #[serde(default)]
    pub ws_message_type: String,
    #[serde(default)]
    pub ws_editor_body_encoded: bool,
    #[serde(default)]
    pub ws_setup_notice: String,
    #[serde(default)]
    pub ws_setup_queue: Vec<serde_json::Value>,
    #[serde(default, skip_serializing)]
    pub ws_setup_queue_complete: Option<bool>,
    #[serde(default)]
    pub ws_frames: Vec<WsReplayFrame>,
    #[serde(default, skip_serializing)]
    pub ws_frames_complete: Option<bool>,
    #[serde(default)]
    pub ws_frames_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_selected_frame_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_frame_window_start: Option<usize>,
}

/// How the draft's next attack sends, as its controls hold it: `delay` is the
/// text of the field. The record of each attack keeps what that attack used.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FuzzerDraftOptions {
    pub attack_type: FuzzerAttackType,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pitchfork: bool,
    pub url_encode: bool,
    pub concurrency: usize,
    pub delay: String,
    pub stop_match: String,
    pub stop_regex: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FuzzerWorkspaceState {
    pub base_request: Option<EditableRequest>,
    pub source_transaction_id: Option<Uuid>,
    pub target: Option<RequestTargetOverride>,
    pub target_request_authority: Option<String>,
    pub notice: String,
    pub request_text: String,
    /// The saved sign-in whose values the request was given. An attack takes
    /// the newer ones of that name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<String>,
    pub payloads_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<FuzzerDraftOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attack_record_id: Option<Uuid>,
    #[serde(default, skip_serializing)]
    pub attack_record: Option<FuzzerAttackRecord>,
}

impl FuzzerWorkspaceState {
    pub fn clear_attack_record_reference(&mut self) {
        self.attack_record_id = None;
        self.attack_record = None;
    }

    pub fn migrate_attack_record_to_id(&mut self) {
        if self.attack_record_id.is_none() {
            self.attack_record_id = self.attack_record.as_ref().map(|record| record.id);
        }
        self.attack_record = None;
    }
}

pub struct WorkspaceStateStore {
    inner: RwLock<WorkspaceStateSnapshot>,
    /// Announces committed snapshots so other clients (the desktop UI) can pick
    /// up replay tabs created out-of-band, e.g. by `sniper-cli replay open`.
    events: broadcast::Sender<WorkspaceStateEvent>,
}

/// Broadcast when a workspace snapshot is committed. `client_id` is the writer,
/// so a client can ignore the echo of its own save.
#[derive(Clone, Debug, Serialize)]
pub struct WorkspaceStateEvent {
    pub session_id: Option<Uuid>,
    pub revision: u64,
    pub client_id: Option<String>,
}

#[derive(Debug)]
pub enum WorkspaceReplaceError<E> {
    Conflict(Box<WorkspaceStateSnapshot>),
    Persist(E),
    CommittedButUncertain(E),
}

#[derive(Debug)]
pub struct WorkspacePersistCommit<T, E> {
    pub value: T,
    pub finalization_error: Option<E>,
}

#[derive(Clone, Debug)]
pub(crate) enum SavedReplayTabOperation {
    Close,
    Duplicate,
    SetPinned(bool),
    SetLabel(String),
}

#[derive(Debug)]
pub(crate) enum WorkspaceTransformError<E> {
    Conflict { revision: u64 },
    Invalid(String),
    Persist(E),
    CommittedButUncertain(E),
}

/// What sniper-cli sends as its workspace `client_id`.
pub const CLI_WORKSPACE_CLIENT_ID: &str = "sniper-cli";

/// Replay's rows, top to bottom: pinned, the CLI's, then the rest. A group is
/// the CLI's until a person's tab is in it.
fn replay_row(tab: &ReplayTabState, tabs: &[ReplayTabState]) -> u8 {
    let group = tab.group.as_deref().unwrap_or_default();
    let persons_group = || {
        !group.is_empty()
            && tabs.iter().any(|other| {
                other.group.as_deref() == Some(group) && !other.pinned && other.opened_by.is_none()
            })
    };
    if tab.pinned {
        0
    } else if tab.opened_by.is_some() && !persons_group() {
        1
    } else {
        2
    }
}

/// Marks a workspace save by sniper-cli: a tab it adds is opened by `actor`,
/// and a person's tab it changes is changed by `actor`. A CLI that predates
/// the marks saves the tabs without them, so a CLI save keeps every mark
/// already stored; only the app clears one, when a person takes or views the
/// tab. The same goes for a tab's group, which a CLI that knows of groups
/// clears by an empty name, and for what is folded, which is the app's alone.
pub(crate) fn mark_cli_replay_tabs(
    next: &mut WorkspaceStateSnapshot,
    current: &WorkspaceStateSnapshot,
    actor: &str,
) {
    let stored: std::collections::HashMap<_, _> = current
        .replay
        .tabs
        .iter()
        .map(|tab| (tab.id.as_str(), tab))
        .collect();
    next.replay
        .folded_groups
        .clone_from(&current.replay.folded_groups);
    for tab in &mut next.replay.tabs {
        let Some(before) = stored.get(tab.id.as_str()) else {
            tab.opened_by = Some(actor.to_string());
            tab.changed_by = None;
            continue;
        };
        if tab.opened_by.is_none() {
            tab.opened_by.clone_from(&before.opened_by);
        }
        if tab.changed_by.is_none() {
            tab.changed_by.clone_from(&before.changed_by);
        }
        if tab.group.is_none() {
            tab.group.clone_from(&before.group);
        }
        // ponytail: serializes each stored tab once per CLI save; CLI saves
        // are one per command, so a field-wise comparison is not worth it.
        if tab.opened_by.is_none()
            && serde_json::to_value(&*tab).ok() != serde_json::to_value(before).ok()
        {
            tab.changed_by = Some(actor.to_string());
        }
    }
}

/// Puts back the answers that a window's save only names, from the workspace in
/// memory. False when one of them is not there: sniper-cli may have taken it
/// out since, and the window then sends them all.
pub(crate) fn fill_in_named_answers(
    next: &mut WorkspaceStateSnapshot,
    current: &WorkspaceStateSnapshot,
) -> bool {
    // Its own tab first. A copy of a tab finds it in the one it was made from.
    let find = |tab_id: &str, id: Uuid| {
        let own = current.replay.tabs.iter().filter(|tab| tab.id == tab_id);
        own.chain(&current.replay.tabs)
            .flat_map(|tab| {
                let past = tab.history_entries.iter();
                past.map(|entry| &entry.response_record)
                    .chain([&tab.response_record])
            })
            .flatten()
            .find(|record| record.id == id)
    };
    for tab in &mut next.replay.tabs {
        let past = tab.history_entries.iter_mut();
        let places = past
            .map(|entry| (&mut entry.response_record, entry.response_record_id.take()))
            .chain([(&mut tab.response_record, tab.response_record_id.take())]);
        for (answer, named) in places {
            if let (None, Some(id)) = (&answer, named) {
                let Some(record) = find(&tab.id, id) else {
                    return false;
                };
                *answer = Some(record.clone());
            }
        }
    }
    true
}

/// Transform saved state only: draft text, embedded bodies and transaction
/// references must never pass through the request parser or body hydrator here.
pub(crate) fn transform_saved_replay_tab(
    current: &WorkspaceStateSnapshot,
    tab_id: &str,
    operation: SavedReplayTabOperation,
    actor: &str,
) -> Result<WorkspaceStateSnapshot, String> {
    let index = current
        .replay
        .tabs
        .iter()
        .position(|tab| tab.id == tab_id)
        .ok_or_else(|| "saved Replay tab was not found".to_string())?;
    let source = &current.replay.tabs[index];
    let label_only = matches!(&operation, SavedReplayTabOperation::SetLabel(_));
    if !matches!(source.tab_type.as_str(), "" | "http")
        && !(label_only && source.tab_type == "websocket")
    {
        return Err(if label_only {
            "saved Replay tab must be an HTTP or WebSocket tab"
        } else {
            "saved Replay tab must be an HTTP tab"
        }
        .to_string());
    }
    let mut next = current.clone();
    // These calls are sniper-cli's: what it changes on a tab a person opened
    // is marked for that person.
    if source.opened_by.is_none()
        && matches!(
            &operation,
            SavedReplayTabOperation::SetLabel(_) | SavedReplayTabOperation::SetPinned(_)
        )
    {
        next.replay.tabs[index].changed_by = Some(actor.to_string());
    }
    match operation {
        SavedReplayTabOperation::SetLabel(label) => {
            next.replay.tabs[index].custom_label = label;
        }
        SavedReplayTabOperation::SetPinned(pinned) => {
            // This is desired-state assignment, never a toggle or reorder.
            next.replay.tabs[index].pinned = pinned;
        }
        SavedReplayTabOperation::Close => {
            // Legacy counters can lag the saved tabs. Closing the last/highest
            // tab must not make its sequence available for reuse.
            next.replay.tab_sequence = current
                .replay
                .tabs
                .iter()
                .map(|tab| tab.sequence)
                .fold(current.replay.tab_sequence, usize::max);
            if current.replay.active_tab_id.as_deref() == Some(tab_id) {
                let mut visual: Vec<_> = current.replay.tabs.iter().collect();
                visual.sort_by_cached_key(|tab| replay_row(tab, &current.replay.tabs));
                let position = visual.iter().position(|tab| tab.id == tab_id).unwrap();
                next.replay.active_tab_id = position
                    .checked_sub(1)
                    .and_then(|previous| visual.get(previous))
                    .or_else(|| visual.get(position + 1))
                    .map(|tab| tab.id.clone());
            }
            next.replay.tabs.remove(index);
            if next.replay.tabs.is_empty() {
                next.replay.active_tab_id = None;
            }
        }
        SavedReplayTabOperation::Duplicate => {
            if current.replay.tabs.len() >= MAX_WORKSPACE_REPLAY_TABS {
                return Err("workspace has reached the saved Replay tab limit".to_string());
            }
            let sequence = current
                .replay
                .tabs
                .iter()
                .map(|tab| tab.sequence)
                .fold(current.replay.tab_sequence, usize::max)
                .checked_add(1)
                .filter(|sequence| *sequence < usize::MAX)
                .ok_or_else(|| "replay tab sequence is too large".to_string())?;
            let mut duplicate = source.clone();
            loop {
                duplicate.id = Uuid::new_v4().to_string();
                if current.replay.tabs.iter().all(|tab| tab.id != duplicate.id) {
                    break;
                }
            }
            duplicate.sequence = sequence;
            duplicate.pinned = false;
            duplicate.opened_by = Some(actor.to_string());
            duplicate.changed_by = None;
            next.replay.tabs.push(duplicate);
            next.replay.tab_sequence = sequence;
        }
    }
    Ok(next)
}

impl WorkspaceStateStore {
    pub fn new() -> Self {
        Self::from_snapshot(WorkspaceStateSnapshot::default())
    }

    pub fn from_snapshot(snapshot: WorkspaceStateSnapshot) -> Self {
        let (events, _) = broadcast::channel(WORKSPACE_EVENT_CAPACITY);
        Self {
            inner: RwLock::new(snapshot),
            events,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<WorkspaceStateEvent> {
        self.events.subscribe()
    }

    /// Whether a window shows the session: each one listens to its changes.
    pub fn is_shown(&self) -> bool {
        self.events.receiver_count() > 0
    }

    fn announce(&self, snapshot: &WorkspaceStateSnapshot) {
        // Ignore send errors: no subscribers is the normal headless case.
        let _ = self.events.send(WorkspaceStateEvent {
            session_id: snapshot.session_id,
            revision: snapshot.revision,
            client_id: snapshot.client_id.clone(),
        });
    }

    /// Retention reads references without cloning request/response bodies.
    pub async fn http_replay_source_ids(&self) -> std::collections::HashSet<Uuid> {
        self.inner
            .read()
            .await
            .replay
            .tabs
            .iter()
            .filter(|tab| tab.tab_type.is_empty() || tab.tab_type == "http")
            .filter_map(|tab| tab.source_transaction_id)
            .collect()
    }

    pub async fn snapshot(&self) -> WorkspaceStateSnapshot {
        self.inner.read().await.clone()
    }

    pub async fn replace_snapshot(
        &self,
        snapshot: WorkspaceStateSnapshot,
    ) -> WorkspaceStateSnapshot {
        let mut current = self.inner.write().await;
        let mut snapshot = snapshot;
        snapshot.revision = current.revision.saturating_add(1);
        *current = snapshot;
        let committed = current.clone();
        drop(current);
        self.announce(&committed);
        committed
    }

    pub async fn replace_snapshot_checked(
        &self,
        snapshot: WorkspaceStateSnapshot,
    ) -> Result<WorkspaceStateSnapshot, WorkspaceStateSnapshot> {
        let mut current = self.inner.write().await;
        if !can_replace_snapshot(&snapshot, &current) {
            return Err(current.clone());
        }
        let Some(next_revision) = current.revision.checked_add(1) else {
            return Err(current.clone());
        };
        let mut snapshot = snapshot;
        snapshot.revision = next_revision;
        *current = snapshot;
        let committed = current.clone();
        drop(current);
        self.announce(&committed);
        Ok(committed)
    }

    pub async fn replace_snapshot_checked_persisting<F, Fut, T, E>(
        &self,
        snapshot: WorkspaceStateSnapshot,
        persist: F,
    ) -> Result<(WorkspaceStateSnapshot, T), WorkspaceReplaceError<E>>
    where
        F: FnOnce(WorkspaceStateSnapshot) -> Fut,
        Fut: Future<Output = Result<WorkspacePersistCommit<T, E>, E>>,
    {
        let mut current = self.inner.write().await;
        if !can_replace_snapshot(&snapshot, &current) {
            return Err(WorkspaceReplaceError::Conflict(Box::new(current.clone())));
        }
        let Some(next_revision) = current.revision.checked_add(1) else {
            return Err(WorkspaceReplaceError::Conflict(Box::new(current.clone())));
        };
        let mut next = snapshot;
        next.revision = next_revision;

        let persist_result = persist(next.clone())
            .await
            .map_err(WorkspaceReplaceError::Persist)?;

        *current = next.clone();
        drop(current);
        self.announce(&next);
        if let Some(error) = persist_result.finalization_error {
            // Replacement already made this revision visible on disk. Keep
            // memory and subscribers current even when durability is uncertain.
            return Err(WorkspaceReplaceError::CommittedButUncertain(error));
        }
        Ok((next, persist_result.value))
    }

    pub(crate) async fn transform_snapshot_checked_persisting<F, P, Fut, E>(
        &self,
        expected_revision: u64,
        transform: F,
        persist: P,
    ) -> Result<WorkspaceStateSnapshot, WorkspaceTransformError<E>>
    where
        F: FnOnce(&WorkspaceStateSnapshot) -> Result<WorkspaceStateSnapshot, String>,
        P: FnOnce(WorkspaceStateSnapshot) -> Fut,
        Fut: Future<Output = Result<Option<E>, E>>,
    {
        let mut current = self.inner.write().await;
        if current.revision != expected_revision {
            return Err(WorkspaceTransformError::Conflict {
                revision: current.revision,
            });
        }
        let revision = current.revision.checked_add(1).ok_or_else(|| {
            WorkspaceTransformError::Invalid("workspace revision is exhausted".to_string())
        })?;
        let mut next = transform(&current).map_err(WorkspaceTransformError::Invalid)?;
        next.revision = revision;
        next.expected_active_session_id = None;
        // A queued save from the previous writer must not use the legacy
        // same-client version bypass to resurrect a tab this operation closed.
        next.client_id = None;
        next.client_version = 0;
        let uncertainty = persist(next.clone())
            .await
            .map_err(WorkspaceTransformError::Persist)?;
        *current = next.clone();
        drop(current);
        self.announce(&next);
        if let Some(error) = uncertainty {
            // The rename happened, so exposing the old in-memory revision
            // would let a stale writer overwrite the committed disk snapshot.
            return Err(WorkspaceTransformError::CommittedButUncertain(error));
        }
        Ok(next)
    }
}

/// A client that has reset its state but has not yet loaded the session's
/// workspace looks exactly like this: no replay tabs, and the tab sequence back
/// at zero. Committing it would drop every stored tab, which is what happened
/// when switching sessions — the reset runs several round trips before the load
/// finishes, and any save in that window wrote an empty workspace.
///
/// Closing tabs by hand does not look like this: the sequence only ever counts
/// up, so a deliberate "close everything" still carries the sequence it reached.
fn fuzzer_has_state(fuzzer: &FuzzerWorkspaceState) -> bool {
    fuzzer.base_request.is_some()
        || !fuzzer.request_text.is_empty()
        || !fuzzer.payloads_text.is_empty()
        || fuzzer.attack_record_id.is_some()
        || fuzzer.attack_record.is_some()
}

fn discards_stored_replay_tabs(
    snapshot: &WorkspaceStateSnapshot,
    current: &WorkspaceStateSnapshot,
) -> bool {
    if current.replay.tabs.is_empty() || !snapshot.replay.tabs.is_empty() {
        return false;
    }
    // An unloaded client resets `tab_sequence` to 0. Reject it whenever the
    // stored workspace already had `tab_sequence > 0` or the revision is stale,
    // while allowing both a deliberate close-all by a loaded client
    // (`tab_sequence > 0`, including same-client in-flight keepalive saves) and
    // a matching-revision close-all on a legacy snapshot with `tab_sequence == 0`.
    snapshot.replay.tab_sequence == 0
        && (current.replay.tab_sequence > 0 || snapshot.revision != current.revision)
}

fn discards_stored_fuzzer(
    snapshot: &WorkspaceStateSnapshot,
    current: &WorkspaceStateSnapshot,
) -> bool {
    fuzzer_has_state(&current.fuzzer)
        && !fuzzer_has_state(&snapshot.fuzzer)
        && snapshot.replay.tabs.is_empty()
        && snapshot.replay.tab_sequence == 0
        && snapshot.revision != current.revision
}

pub fn can_replace_snapshot(
    snapshot: &WorkspaceStateSnapshot,
    current: &WorkspaceStateSnapshot,
) -> bool {
    if discards_stored_replay_tabs(snapshot, current) || discards_stored_fuzzer(snapshot, current) {
        return false;
    }
    if snapshot.revision == current.revision {
        return true;
    }
    snapshot.client_id.is_some()
        && snapshot.client_id == current.client_id
        && snapshot.client_version > current.client_version
}

impl Default for WorkspaceStateStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FuzzerWorkspaceState, ReplayHistoryEntryState, ReplayTabState, ReplayWorkspaceState,
        WorkspaceStateSnapshot, WorkspaceStateStore,
    };
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn a_draft_without_a_sign_in_is_written_as_before() {
        let written = serde_json::to_value(FuzzerWorkspaceState::default()).unwrap();
        assert_eq!(written.get("sign_in"), None);
        let read: FuzzerWorkspaceState = serde_json::from_value(written).unwrap();
        assert_eq!(read.sign_in, None);
    }

    #[test]
    fn a_fuzzer_draft_keeps_how_it_sends() {
        let sent = json!({"attack_type": "battering_ram", "url_encode": false, "concurrency": 1,
            "delay": "500-900", "stop_match": "locked", "stop_regex": true});
        let fuzzer: FuzzerWorkspaceState =
            serde_json::from_value(json!({"request_text": "x", "options": sent})).unwrap();
        assert_eq!(serde_json::to_value(&fuzzer).unwrap()["options"], sent);
        // A draft saved before there were any says nothing.
        let older: FuzzerWorkspaceState = serde_json::from_value(json!({})).unwrap();
        assert!(serde_json::to_value(&older)
            .unwrap()
            .get("options")
            .is_none());
    }

    #[test]
    fn fuzzer_workspace_migrates_legacy_attack_record_and_serializes_id_only() {
        let attack_id = Uuid::new_v4();
        let mut fuzzer: FuzzerWorkspaceState = serde_json::from_value(json!({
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
        }))
        .unwrap();

        fuzzer.migrate_attack_record_to_id();

        assert_eq!(fuzzer.attack_record_id, Some(attack_id));
        assert!(fuzzer.attack_record.is_none());
        let serialized = serde_json::to_value(&fuzzer).unwrap();
        assert_eq!(serialized["attack_record_id"], attack_id.to_string());
        assert!(serialized.get("attack_record").is_none());
    }

    #[tokio::test]
    async fn workspace_replace_refuses_to_drop_stored_tabs_for_an_unloaded_client() {
        let store = WorkspaceStateStore::new();
        let with_tabs = |sequence: usize, tabs: Vec<ReplayTabState>| WorkspaceStateSnapshot {
            client_id: Some("ui".to_string()),
            replay: ReplayWorkspaceState {
                tabs,
                tab_sequence: sequence,
                ..ReplayWorkspaceState::default()
            },
            ..WorkspaceStateSnapshot::default()
        };
        let stored = store
            .replace_snapshot_checked(with_tabs(
                3,
                vec![ReplayTabState {
                    id: "keep-me".to_string(),
                    sequence: 1,
                    ..ReplayTabState::default()
                }],
            ))
            .await
            .unwrap();
        assert_eq!(stored.revision, 1);

        // A client that reset but has not loaded yet: no tabs, sequence back to 0.
        let mut unloaded = with_tabs(0, Vec::new());
        unloaded.revision = stored.revision;
        let rejected = store.replace_snapshot_checked(unloaded).await.unwrap_err();
        assert_eq!(rejected.replay.tabs.len(), 1, "stored tabs must survive");

        // Closing every tab by hand keeps the sequence, and is still accepted.
        let mut closed_by_user = with_tabs(3, Vec::new());
        closed_by_user.revision = stored.revision;
        let committed = store
            .replace_snapshot_checked(closed_by_user)
            .await
            .unwrap();
        assert!(committed.replay.tabs.is_empty());
    }

    #[tokio::test]
    async fn workspace_replace_rejects_stale_revision_zero_after_first_write() {
        let store = WorkspaceStateStore::new();
        let first = store
            .replace_snapshot_checked(WorkspaceStateSnapshot::default())
            .await
            .unwrap();
        assert_eq!(first.revision, 1);

        let stale = store
            .replace_snapshot_checked(WorkspaceStateSnapshot::default())
            .await
            .unwrap_err();
        assert_eq!(stale.revision, 1);
    }

    #[tokio::test]
    async fn workspace_replace_accepts_stale_revision_with_newer_same_client_version() {
        let store = WorkspaceStateStore::new();
        let first = store
            .replace_snapshot_checked(WorkspaceStateSnapshot {
                client_id: Some("client-a".to_string()),
                client_version: 1,
                ..WorkspaceStateSnapshot::default()
            })
            .await
            .unwrap();
        assert_eq!(first.revision, 1);

        let committed = store
            .replace_snapshot_checked(WorkspaceStateSnapshot {
                revision: 0,
                client_id: Some("client-a".to_string()),
                client_version: 2,
                replay: super::ReplayWorkspaceState {
                    active_tab_id: Some("latest-client-edit".to_string()),
                    ..super::ReplayWorkspaceState::default()
                },
                ..WorkspaceStateSnapshot::default()
            })
            .await
            .unwrap();

        assert_eq!(committed.revision, 2);
        assert_eq!(committed.client_id.as_deref(), Some("client-a"));
        assert_eq!(committed.client_version, 2);
        assert_eq!(
            committed.replay.active_tab_id.as_deref(),
            Some("latest-client-edit")
        );
    }

    #[tokio::test]
    async fn workspace_replace_rejects_stale_revision_from_different_client() {
        let store = WorkspaceStateStore::new();
        store
            .replace_snapshot_checked(WorkspaceStateSnapshot {
                client_id: Some("client-a".to_string()),
                client_version: 1,
                ..WorkspaceStateSnapshot::default()
            })
            .await
            .unwrap();

        let stale = store
            .replace_snapshot_checked(WorkspaceStateSnapshot {
                revision: 0,
                client_id: Some("client-b".to_string()),
                client_version: 2,
                ..WorkspaceStateSnapshot::default()
            })
            .await
            .unwrap_err();

        assert_eq!(stale.revision, 1);
        assert_eq!(stale.client_id.as_deref(), Some("client-a"));
    }

    #[tokio::test]
    async fn workspace_replace_rejects_stale_revision_even_with_older_client_version() {
        let store = WorkspaceStateStore::new();
        store
            .replace_snapshot_checked(WorkspaceStateSnapshot {
                client_id: Some("client-a".to_string()),
                client_version: 3,
                ..WorkspaceStateSnapshot::default()
            })
            .await
            .unwrap();

        let stale = store
            .replace_snapshot_checked(WorkspaceStateSnapshot {
                revision: 0,
                client_id: Some("client-a".to_string()),
                client_version: 2,
                ..WorkspaceStateSnapshot::default()
            })
            .await
            .unwrap_err();

        assert_eq!(stale.revision, 1);
        assert_eq!(stale.client_version, 3);
    }

    #[tokio::test]
    async fn workspace_replace_persisting_keeps_current_snapshot_on_persist_failure() {
        let store = WorkspaceStateStore::new();
        let current = store
            .replace_snapshot_checked(WorkspaceStateSnapshot {
                client_id: Some("client-a".to_string()),
                client_version: 1,
                ..WorkspaceStateSnapshot::default()
            })
            .await
            .unwrap();
        assert_eq!(current.revision, 1);
        let mut events = store.subscribe();

        let result = store
            .replace_snapshot_checked_persisting(
                WorkspaceStateSnapshot {
                    revision: 1,
                    client_id: Some("client-a".to_string()),
                    client_version: 2,
                    replay: super::ReplayWorkspaceState {
                        active_tab_id: Some("lost-if-committed".to_string()),
                        ..super::ReplayWorkspaceState::default()
                    },
                    ..WorkspaceStateSnapshot::default()
                },
                |_candidate| async {
                    Err::<super::WorkspacePersistCommit<(), _>, _>("disk failed")
                },
            )
            .await;

        assert!(matches!(
            result,
            Err(super::WorkspaceReplaceError::Persist("disk failed"))
        ));
        let after = store.snapshot().await;
        assert_eq!(after.revision, 1);
        assert_eq!(after.client_version, 1);
        assert!(after.replay.active_tab_id.is_none());
        assert!(events.try_recv().is_err());
    }

    #[tokio::test]
    async fn workspace_replace_persisting_publishes_committed_uncertainty() {
        let store = WorkspaceStateStore::new();
        let mut events = store.subscribe();
        let result = store
            .replace_snapshot_checked_persisting(
                WorkspaceStateSnapshot {
                    client_id: Some("client-a".to_string()),
                    client_version: 1,
                    ..WorkspaceStateSnapshot::default()
                },
                |candidate| async move {
                    assert_eq!(candidate.revision, 1);
                    Ok::<_, &str>(super::WorkspacePersistCommit {
                        value: (),
                        finalization_error: Some("directory sync failed"),
                    })
                },
            )
            .await;
        assert!(matches!(
            result,
            Err(super::WorkspaceReplaceError::CommittedButUncertain(
                "directory sync failed"
            ))
        ));
        let current = store.snapshot().await;
        assert_eq!(current.revision, 1);
        assert_eq!(current.client_id.as_deref(), Some("client-a"));
        assert_eq!(current.client_version, 1);
        assert_eq!(events.try_recv().unwrap().revision, 1);
        assert!(events.try_recv().is_err());
    }

    #[tokio::test]
    async fn workspace_replace_persisting_accepts_stale_newer_same_client_snapshot() {
        let store = WorkspaceStateStore::new();
        store
            .replace_snapshot_checked(WorkspaceStateSnapshot {
                client_id: Some("client-a".to_string()),
                client_version: 1,
                ..WorkspaceStateSnapshot::default()
            })
            .await
            .unwrap();

        let result = store
            .replace_snapshot_checked_persisting(
                WorkspaceStateSnapshot {
                    revision: 0,
                    client_id: Some("client-a".to_string()),
                    client_version: 2,
                    replay: super::ReplayWorkspaceState {
                        active_tab_id: Some("beacon-edit".to_string()),
                        ..super::ReplayWorkspaceState::default()
                    },
                    ..WorkspaceStateSnapshot::default()
                },
                |candidate| async move {
                    Ok::<_, ()>(super::WorkspacePersistCommit {
                        value: candidate.revision,
                        finalization_error: None,
                    })
                },
            )
            .await
            .unwrap();

        let (committed, persisted_revision) = result;
        assert_eq!(persisted_revision, 2);
        assert_eq!(committed.revision, 2);
        assert_eq!(committed.client_id.as_deref(), Some("client-a"));
        assert_eq!(committed.client_version, 2);
        assert_eq!(
            committed.replay.active_tab_id.as_deref(),
            Some("beacon-edit")
        );
    }

    #[test]
    fn replay_history_entry_accepts_legacy_missing_request() {
        let entry: ReplayHistoryEntryState = serde_json::from_value(json!({
            "request_text": "GET /legacy HTTP/1.1",
            "notice": "old entry"
        }))
        .expect("legacy replay history entry should deserialize");

        assert!(entry.request.is_none());
        assert_eq!(entry.request_text, "GET /legacy HTTP/1.1");
        assert_eq!(entry.notice, "old entry");

        let serialized = serde_json::to_value(&entry).expect("entry should serialize");
        assert!(serialized.get("request").is_none());
    }

    #[test]
    fn websocket_replay_selection_state_round_trips() {
        let snapshot = WorkspaceStateSnapshot {
            replay: ReplayWorkspaceState {
                tabs: vec![ReplayTabState {
                    tab_type: "websocket".to_string(),
                    ws_selected_frame_index: Some(42),
                    ws_frame_window_start: Some(10),
                    ..ReplayTabState::default()
                }],
                ..ReplayWorkspaceState::default()
            },
            ..WorkspaceStateSnapshot::default()
        };

        let encoded = serde_json::to_value(&snapshot).expect("workspace should serialize");
        assert_eq!(
            encoded["replay"]["tabs"][0]["ws_selected_frame_index"],
            json!(42)
        );
        assert_eq!(
            encoded["replay"]["tabs"][0]["ws_frame_window_start"],
            json!(10)
        );

        let decoded: WorkspaceStateSnapshot =
            serde_json::from_value(encoded).expect("workspace should deserialize");
        let tab = &decoded.replay.tabs[0];
        assert_eq!(tab.ws_selected_frame_index, Some(42));
        assert_eq!(tab.ws_frame_window_start, Some(10));
    }
}

#[cfg(test)]
mod saved_http_tab_tests {
    use super::*;
    use serde_json::{json, Value};

    fn fixture() -> WorkspaceStateSnapshot {
        serde_json::from_value(json!({
            "revision": 8, "client_id": "desktop", "client_version": 100,
            "replay": {
                "tab_sequence": 20, "active_tab_id": "middle",
                "tabs": [
                    {"id":"first","type":"http","sequence":1},
                    {"id":"middle","type":"","sequence":5,"pinned":true,
                     "custom_label":"saved label","request_text":"unfinished request\r\nraw \u{0000} text",
                     "http_version_mode":"HTTP/2","target_scheme":"https","target_host":"example.com","target_port":"443",
                     "target_manually_edited":true,"notice":"saved notice",
                     "source_transaction_id":"11111111-1111-4111-8111-111111111111",
                     "history_entries":[{"request_text":"first draft","http_version_mode":"HTTP/1.1","notice":"history notice"}],
                     "history_index":0},
                    {"id":"last","type":"http","sequence":3},
                    {"id":"pinned","type":"http","sequence":4,"pinned":true}
                ]
            }, "fuzzer":{"request_text":"other saved draft","payloads_text":"one\ntwo"}
        })).unwrap()
    }

    fn value(snapshot: &WorkspaceStateSnapshot) -> Value {
        serde_json::to_value(snapshot).unwrap()
    }

    const COMPLETENESS_FIELDS: [&str; 4] = [
        "response_record_complete",
        "history_entries_complete",
        "ws_setup_queue_complete",
        "ws_frames_complete",
    ];

    fn completeness_flags(tab: &ReplayTabState) -> [Option<bool>; 4] {
        [
            tab.response_record_complete,
            tab.history_entries_complete,
            tab.ws_setup_queue_complete,
            tab.ws_frames_complete,
        ]
    }

    #[test]
    fn saved_http_close_uses_stable_visual_order_and_retains_monotonic_sequence() {
        let current = fixture();
        let next =
            transform_saved_replay_tab(&current, "middle", SavedReplayTabOperation::Close, "CLI")
                .unwrap();
        assert_eq!(next.replay.active_tab_id.as_deref(), Some("pinned"));
        assert_eq!(next.replay.tab_sequence, 20);
        assert_eq!(
            next.replay
                .tabs
                .iter()
                .map(|tab| tab.id.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "last", "pinned"]
        );
        assert_eq!(value(&current)["fuzzer"], value(&next)["fuzzer"]);
        for (selected, expected) in [("first", "pinned"), ("last", "first"), ("pinned", "middle")] {
            let mut selected_state = current.clone();
            selected_state.replay.active_tab_id = Some(selected.into());
            let closed = transform_saved_replay_tab(
                &selected_state,
                selected,
                SavedReplayTabOperation::Close,
                "CLI",
            )
            .unwrap();
            assert_eq!(closed.replay.active_tab_id.as_deref(), Some(expected));
        }
        let nonselected =
            transform_saved_replay_tab(&current, "last", SavedReplayTabOperation::Close, "CLI")
                .unwrap();
        assert_eq!(
            nonselected.replay.active_tab_id,
            current.replay.active_tab_id
        );
        let mut single = current.clone();
        single.replay.tabs.retain(|tab| tab.id == "middle");
        let empty =
            transform_saved_replay_tab(&single, "middle", SavedReplayTabOperation::Close, "CLI")
                .unwrap();
        assert!(empty.replay.tabs.is_empty());
        assert!(empty.replay.active_tab_id.is_none());
        assert_eq!(empty.replay.tab_sequence, 20);
        single.replay.tab_sequence = 0;
        let empty =
            transform_saved_replay_tab(&single, "middle", SavedReplayTabOperation::Close, "CLI")
                .unwrap();
        assert_eq!(empty.replay.tab_sequence, 5);
    }

    #[test]
    fn what_the_cli_does_to_a_tab_is_marked_with_who_did_it() {
        let current = fixture();
        // "middle" is a tab a person opened.
        let labelled = transform_saved_replay_tab(
            &current,
            "middle",
            SavedReplayTabOperation::SetLabel("Found".into()),
            "Claude",
        )
        .unwrap();
        assert_eq!(
            labelled.replay.tabs[1].changed_by.as_deref(),
            Some("Claude")
        );
        let pinned = transform_saved_replay_tab(
            &current,
            "middle",
            SavedReplayTabOperation::SetPinned(true),
            "Codex",
        )
        .unwrap();
        assert_eq!(pinned.replay.tabs[1].changed_by.as_deref(), Some("Codex"));
        let duplicated = transform_saved_replay_tab(
            &current,
            "middle",
            SavedReplayTabOperation::Duplicate,
            "CLI",
        )
        .unwrap();
        let copy = duplicated.replay.tabs.last().unwrap();
        assert_eq!(copy.opened_by.as_deref(), Some("CLI"));
        assert_eq!(copy.changed_by, None);
        // The CLI changing a tab it opened marks nothing.
        let mut own = current.clone();
        own.replay.tabs[1].opened_by = Some("Claude".into());
        let relabelled = transform_saved_replay_tab(
            &own,
            "middle",
            SavedReplayTabOperation::SetLabel("Again".into()),
            "Claude",
        )
        .unwrap();
        assert_eq!(relabelled.replay.tabs[1].changed_by, None);
        // Neither mark is written while unset.
        assert!(value(&current)["replay"]["tabs"][1]
            .get("opened_by")
            .is_none());
        assert!(value(&current)["replay"]["tabs"][1]
            .get("changed_by")
            .is_none());
    }

    #[test]
    fn a_cli_save_names_who_opened_or_changed_a_tab_and_never_clears_a_mark() {
        let mut current = fixture();
        current.replay.tabs[0].opened_by = Some("Claude".into());
        current.replay.tabs[2].changed_by = Some("Codex".into());
        // An older CLI saves without the marks, having changed "middle" and
        // opened a tab of its own.
        let mut next = current.clone();
        for tab in &mut next.replay.tabs {
            tab.opened_by = None;
            tab.changed_by = None;
        }
        next.replay.tabs[1].request_text = "GET /changed HTTP/1.1\r\n\r\n".into();
        let mut added = next.replay.tabs[3].clone();
        added.id = "added".into();
        next.replay.tabs.push(added);
        mark_cli_replay_tabs(&mut next, &current, "CLI");
        let marks = next
            .replay
            .tabs
            .iter()
            .map(|tab| (tab.opened_by.as_deref(), tab.changed_by.as_deref()))
            .collect::<Vec<_>>();
        assert_eq!(
            marks,
            [
                (Some("Claude"), None),
                (None, Some("CLI")),
                (None, Some("Codex")),
                (None, None),
                (Some("CLI"), None),
            ]
        );
    }

    #[test]
    fn closing_the_active_tab_follows_the_rows_pinned_then_agent_then_the_rest() {
        let mut current = fixture();
        // Rows: pinned | last (an agent's) | first, middle.
        current.replay.tabs[2].opened_by = Some("Claude".into());
        current.replay.active_tab_id = Some("first".into());
        let closed =
            transform_saved_replay_tab(&current, "first", SavedReplayTabOperation::Close, "CLI")
                .unwrap();
        assert_eq!(closed.replay.active_tab_id.as_deref(), Some("last"));
    }

    #[test]
    fn a_group_is_on_the_agents_row_until_a_persons_tab_is_in_it() {
        let mut current = fixture();
        // Rows: pinned | first, middle, last (an agent's, in middle's group).
        current.replay.tabs[2].opened_by = Some("Claude".into());
        current.replay.tabs[2].group = Some("login".into());
        current.replay.tabs[1].group = Some("login".into());
        current.replay.tabs[1].pinned = false;
        current.replay.active_tab_id = Some("first".into());
        let close = |current: &WorkspaceStateSnapshot| {
            transform_saved_replay_tab(current, "first", SavedReplayTabOperation::Close, "CLI")
                .unwrap()
                .replay
                .active_tab_id
        };
        assert_eq!(close(&current).as_deref(), Some("pinned"));
        // A pinned tab of the group is on its own row, and does not count.
        current.replay.tabs[1].pinned = true;
        assert_eq!(close(&current).as_deref(), Some("last"));
        // Taken out of it, an agent's tab is on the agent's row as well.
        current.replay.tabs[1].pinned = false;
        current.replay.tabs[2].group = Some(String::new());
        assert_eq!(close(&current).as_deref(), Some("last"));
    }

    #[test]
    fn a_cli_save_that_leaves_groups_out_keeps_them() {
        let mut current = fixture();
        current.replay.folded_groups = vec!["login".into()];
        current.replay.tabs[0].group = Some("login".into());
        current.replay.tabs[2].group = Some("login".into());
        // An older CLI knows of no groups. This one takes a tab out of its
        // group by an empty name.
        let mut next = current.clone();
        next.replay.folded_groups.clear();
        next.replay.tabs[0].group = None;
        next.replay.tabs[2].group = Some(String::new());
        mark_cli_replay_tabs(&mut next, &current, "CLI");
        assert_eq!(next.replay.tabs[0].group.as_deref(), Some("login"));
        assert_eq!(next.replay.tabs[0].changed_by, None);
        assert_eq!(next.replay.tabs[2].group.as_deref(), Some(""));
        assert_eq!(next.replay.tabs[2].changed_by.as_deref(), Some("CLI"));
        assert_eq!(next.replay.folded_groups, ["login"]);
    }

    #[test]
    fn saved_http_duplicate_keeps_raw_saved_state_and_focus_with_fresh_unpinned_identity() {
        let current = fixture();
        let next = transform_saved_replay_tab(
            &current,
            "middle",
            SavedReplayTabOperation::Duplicate,
            "CLI",
        )
        .unwrap();
        assert_eq!(next.replay.active_tab_id, current.replay.active_tab_id);
        assert_eq!(next.replay.tab_sequence, 21);
        let mut duplicate = next.replay.tabs.last().unwrap().clone();
        assert!(Uuid::parse_str(&duplicate.id).is_ok());
        assert!(current.replay.tabs.iter().all(|tab| tab.id != duplicate.id));
        assert_eq!(duplicate.sequence, 21);
        assert!(!duplicate.pinned);
        duplicate.id = current.replay.tabs[1].id.clone();
        duplicate.sequence = current.replay.tabs[1].sequence;
        duplicate.pinned = current.replay.tabs[1].pinned;
        duplicate.opened_by = current.replay.tabs[1].opened_by.clone();
        assert_eq!(
            serde_json::to_value(duplicate).unwrap(),
            value(&current)["replay"]["tabs"][1]
        );
        assert_eq!(
            &next.replay.tabs[..4]
                .iter()
                .map(|t| serde_json::to_value(t).unwrap())
                .collect::<Vec<_>>(),
            value(&current)["replay"]["tabs"].as_array().unwrap()
        );
        assert_eq!(value(&next)["fuzzer"], value(&current)["fuzzer"]);
        let mut behind = current.clone();
        behind.replay.tab_sequence = 0;
        assert_eq!(
            transform_saved_replay_tab(
                &behind,
                "middle",
                SavedReplayTabOperation::Duplicate,
                "CLI"
            )
            .unwrap()
            .replay
            .tab_sequence,
            6
        );
    }

    #[test]
    fn saved_metadata_transforms_preserve_durable_state_and_all_completeness_combinations() {
        let mut source = value(&fixture());
        let tab = &mut source["replay"]["tabs"][1];
        tab["base_request"] = json!({
            "scheme":"https", "host":"example.com", "method":"GET", "path":"/saved",
            "headers":[{"name":"X-Synthetic", "value":"exact whitespace  "}]
        });
        tab["response_record"] = json!({
            "id":"22222222-2222-4222-8222-222222222222", "started_at":"2026-01-01T00:00:00Z",
            "method":"GET", "scheme":"https", "host":"example.com", "path":"/saved",
            "status":204, "request":{}, "response":{"body_preview":"saved response"},
            "user_note":"保存", "annotation_revision":4
        });
        tab["history_entries"][0]["request"] = tab["base_request"].clone();
        tab["history_entries"][0]["response_record"] = tab["response_record"].clone();
        tab["ws_editor_text"] = json!("AAEC");
        tab["ws_editor_body_encoded"] = json!(true);
        tab["ws_setup_queue"] = json!([{
            "kind":"binary", "body":"AAEC", "bodyEncoded":true,
            "extra_saved_metadata":{"label":"retained"}
        }]);
        tab["ws_frames"] = json!([{
            "index":7, "captured_at":"2026-01-01T00:00:00Z", "direction":"server_to_client",
            "kind":"binary", "body":"", "body_encoding":"base64", "body_size":8,
            "preview_truncated":true
        }]);
        tab["ws_frames_truncated"] = json!(true);
        tab["ws_selected_frame_index"] = json!(7);
        tab["ws_frame_window_start"] = json!(7);
        source["replay"]["tabs"][0]["history_entries_complete"] = json!(false);

        for kind in ["", "http", "websocket"] {
            // Base three covers independent None/false/true values, including
            // mixed completeness, rather than only all-clear or all-complete.
            for combination in 0..3usize.pow(COMPLETENESS_FIELDS.len() as u32) {
                let mut input = source.clone();
                input["replay"]["tabs"][1]["type"] = json!(kind);
                let mut digits = combination;
                let flags = std::array::from_fn::<_, 4, _>(|_| {
                    let flag = [None, Some(false), Some(true)][digits % 3];
                    digits /= 3;
                    flag
                });
                for (field, flag) in COMPLETENESS_FIELDS.iter().zip(flags) {
                    input["replay"]["tabs"][1][*field] = json!(flag);
                }
                let current: WorkspaceStateSnapshot = serde_json::from_value(input).unwrap();
                assert_eq!(completeness_flags(&current.replay.tabs[1]), flags);
                let durable = value(&current);
                let reloaded: WorkspaceStateSnapshot =
                    serde_json::from_slice(&serde_json::to_vec(&current).unwrap()).unwrap();
                assert_eq!(value(&reloaded), durable, "kind={kind:?}, flags={flags:?}");
                for (index, tab) in reloaded.replay.tabs.iter().enumerate() {
                    // Completeness belongs to an incoming update, not the saved
                    // projection. A reload must not resurrect those hints.
                    assert_eq!(completeness_flags(tab), [None; 4]);
                    for field in COMPLETENESS_FIELDS {
                        assert!(durable["replay"]["tabs"][index].get(field).is_none());
                    }
                }
                for operation in [
                    SavedReplayTabOperation::SetLabel("Saved é".into()),
                    SavedReplayTabOperation::SetLabel(String::new()),
                    SavedReplayTabOperation::SetPinned(false),
                    SavedReplayTabOperation::SetPinned(true),
                ] {
                    let mut expected = durable.clone();
                    match &operation {
                        SavedReplayTabOperation::SetLabel(label) => {
                            expected["replay"]["tabs"][1]["custom_label"] = json!(label);
                        }
                        SavedReplayTabOperation::SetPinned(pinned) if kind != "websocket" => {
                            expected["replay"]["tabs"][1]["pinned"] = json!(pinned);
                        }
                        _ => continue,
                    }
                    // These operations are sniper-cli's, so the person's tab is flagged.
                    expected["replay"]["tabs"][1]["changed_by"] = json!("CLI");
                    let next =
                        transform_saved_replay_tab(&current, "middle", operation.clone(), "CLI")
                            .unwrap();
                    let repeated =
                        transform_saved_replay_tab(&next, "middle", operation.clone(), "CLI")
                            .unwrap();
                    for transformed in [&next, &repeated] {
                        assert_eq!(
                            value(transformed),
                            expected,
                            "kind={kind:?}, flags={flags:?}, operation={operation:?}"
                        );
                        for (actual, original) in
                            transformed.replay.tabs.iter().zip(&current.replay.tabs)
                        {
                            assert_eq!(completeness_flags(actual), completeness_flags(original));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn saved_workspace_legacy_aliases_and_null_optionals_keep_the_canonical_projection() {
        let omitted = json!({
            "repeater": {"tabs":[{"id":"legacy", "history_entries":[{"request_text":"draft"}]}]},
            "intruder": {"request_text":"unrelated draft"}
        });
        let mut explicit_null = omitted.clone();
        for field in ["session_id", "expected_active_session_id", "client_id"] {
            explicit_null[field] = Value::Null;
        }
        explicit_null["repeater"]["active_tab_id"] = Value::Null;
        for field in [
            "base_request",
            "source_transaction_id",
            "response_record",
            "history_index",
            "ws_port",
            "ws_selected_frame_index",
            "ws_frame_window_start",
        ]
        .into_iter()
        .chain(COMPLETENESS_FIELDS)
        {
            explicit_null["repeater"]["tabs"][0][field] = Value::Null;
        }
        for field in ["request", "response_record"] {
            explicit_null["repeater"]["tabs"][0]["history_entries"][0][field] = Value::Null;
        }
        for field in [
            "base_request",
            "source_transaction_id",
            "target",
            "target_request_authority",
            "attack_record_id",
            "attack_record",
        ] {
            explicit_null["intruder"][field] = Value::Null;
        }
        let omitted: WorkspaceStateSnapshot = serde_json::from_value(omitted).unwrap();
        let explicit_null: WorkspaceStateSnapshot = serde_json::from_value(explicit_null).unwrap();
        let canonical = value(&omitted);
        assert_eq!(value(&explicit_null), canonical);
        assert!(canonical.get("repeater").is_none());
        assert!(canonical.get("intruder").is_none());
        assert_eq!(canonical["replay"]["tabs"][0]["id"], "legacy");
        assert_eq!(canonical["replay"]["tabs"][0]["type"], "");
        assert_eq!(canonical["fuzzer"]["request_text"], "unrelated draft");
        assert!(canonical["replay"]["tabs"][0]["history_entries"][0]
            .get("request")
            .is_none());
        assert_eq!(completeness_flags(&explicit_null.replay.tabs[0]), [None; 4]);
        let reloaded: WorkspaceStateSnapshot = serde_json::from_value(canonical.clone()).unwrap();
        assert_eq!(value(&reloaded), canonical);
    }

    #[test]
    fn saved_label_transform_rejects_missing_or_unknown_tabs() {
        let mut current = fixture();
        current.replay.tabs[1].tab_type = "unknown".into();
        assert!(transform_saved_replay_tab(
            &current,
            "middle",
            SavedReplayTabOperation::SetLabel("name".into()),
            "CLI"
        )
        .is_err());
        assert!(transform_saved_replay_tab(
            &current,
            "missing",
            SavedReplayTabOperation::SetLabel("name".into()),
            "CLI"
        )
        .is_err());
    }

    #[test]
    fn saved_http_transform_rejects_missing_wrong_kind_cap_and_sequence_overflow() {
        let current = fixture();
        for operation in [
            SavedReplayTabOperation::Close,
            SavedReplayTabOperation::Duplicate,
            SavedReplayTabOperation::SetPinned(true),
            SavedReplayTabOperation::SetPinned(false),
        ] {
            assert!(
                transform_saved_replay_tab(&current, " middle ", operation.clone(), "CLI").is_err()
            );
            for kind in ["websocket", "unknown", "HTTP"] {
                let mut wrong = current.clone();
                wrong.replay.tabs[1].tab_type = kind.into();
                assert!(
                    transform_saved_replay_tab(&wrong, "middle", operation.clone(), "CLI").is_err()
                );
            }
        }
        let mut full = current.clone();
        full.replay
            .tabs
            .resize(MAX_WORKSPACE_REPLAY_TABS, current.replay.tabs[0].clone());
        assert!(transform_saved_replay_tab(
            &full,
            "middle",
            SavedReplayTabOperation::Duplicate,
            "CLI"
        )
        .is_err());
        for sequence in [usize::MAX, usize::MAX - 1] {
            let mut exhausted = current.clone();
            exhausted.replay.tab_sequence = sequence;
            assert!(transform_saved_replay_tab(
                &exhausted,
                "middle",
                SavedReplayTabOperation::Duplicate,
                "CLI"
            )
            .is_err());
            exhausted.replay.tab_sequence = 0;
            exhausted.replay.tabs[0].sequence = sequence;
            assert!(transform_saved_replay_tab(
                &exhausted,
                "middle",
                SavedReplayTabOperation::Duplicate,
                "CLI"
            )
            .is_err());
        }
    }

    #[tokio::test]
    async fn saved_http_strict_cas_clears_writer_and_blocks_queued_same_client_snapshot() {
        let current = fixture();
        let store = WorkspaceStateStore::from_snapshot(current.clone());
        let mut events = store.subscribe();
        let committed = store
            .transform_snapshot_checked_persisting(
                8,
                |current| {
                    transform_saved_replay_tab(
                        current,
                        "middle",
                        SavedReplayTabOperation::Close,
                        "CLI",
                    )
                },
                |_| async { Ok::<_, String>(None) },
            )
            .await
            .unwrap();
        assert_eq!(committed.revision, 9);
        assert_eq!(events.try_recv().unwrap().revision, 9);
        assert!(committed.client_id.is_none());
        assert_eq!(committed.client_version, 0);
        let mut queued = current;
        queued.client_version = 999;
        assert!(store.replace_snapshot_checked(queued).await.is_err());
        let stale = store
            .transform_snapshot_checked_persisting(
                8,
                |_| panic!("stale CAS must not call transform"),
                |_| async {
                    panic!("stale CAS must not persist");
                    #[allow(unreachable_code)]
                    Ok::<_, String>(None)
                },
            )
            .await;
        assert!(matches!(
            stale,
            Err(WorkspaceTransformError::Conflict { revision: 9 })
        ));
        assert!(events.try_recv().is_err());
    }

    #[tokio::test]
    async fn saved_http_failed_persistence_is_not_published_but_postrename_uncertainty_is() {
        for operation in [
            SavedReplayTabOperation::Close,
            SavedReplayTabOperation::SetPinned(false),
            SavedReplayTabOperation::SetLabel("saved name".into()),
        ] {
            let current = fixture();
            let store = WorkspaceStateStore::from_snapshot(current.clone());
            let mut events = store.subscribe();
            let failure = store
                .transform_snapshot_checked_persisting(
                    8,
                    |current| {
                        transform_saved_replay_tab(current, "middle", operation.clone(), "CLI")
                    },
                    |_| async { Err::<Option<String>, _>("before rename".into()) },
                )
                .await;
            assert!(matches!(failure, Err(WorkspaceTransformError::Persist(_))));
            assert_eq!(value(&store.snapshot().await), value(&current));
            assert!(events.try_recv().is_err());
            let uncertainty = store
                .transform_snapshot_checked_persisting(
                    8,
                    |current| {
                        transform_saved_replay_tab(current, "middle", operation.clone(), "CLI")
                    },
                    |_| async {
                        Ok::<_, String>(Some("directory sync failed after rename".into()))
                    },
                )
                .await;
            assert!(matches!(
                uncertainty,
                Err(WorkspaceTransformError::CommittedButUncertain(_))
            ));
            let mut expected =
                transform_saved_replay_tab(&current, "middle", operation, "CLI").unwrap();
            expected.revision = 9;
            expected.client_id = None;
            expected.client_version = 0;
            assert_eq!(value(&store.snapshot().await), value(&expected));
            assert_eq!(store.snapshot().await.revision, 9);
            assert!(store.snapshot().await.client_id.is_none());
            assert_eq!(events.try_recv().unwrap().revision, 9);
        }
    }

    #[tokio::test]
    async fn saved_http_revision_exhaustion_and_invalid_transform_do_not_persist_or_announce() {
        for (revision, invalid) in [(u64::MAX, false), (8, true)] {
            let mut current = fixture();
            current.revision = revision;
            let store = WorkspaceStateStore::from_snapshot(current.clone());
            let mut events = store.subscribe();
            let result = store
                .transform_snapshot_checked_persisting(
                    revision,
                    |current| {
                        if invalid {
                            Err("invalid tab".into())
                        } else {
                            Ok(current.clone())
                        }
                    },
                    |_| async {
                        panic!("invalid transform must not persist");
                        #[allow(unreachable_code)]
                        Ok::<_, String>(None)
                    },
                )
                .await;
            assert!(matches!(result, Err(WorkspaceTransformError::Invalid(_))));
            assert_eq!(value(&store.snapshot().await), value(&current));
            assert!(events.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn same_client_keepalive_close_all_succeeds_and_u64_max_replace_does_not_panic() {
        let mut current = fixture();
        current.revision = 10;
        current.client_id = Some("tab-client".into());
        current.client_version = 4;
        current.replay.tab_sequence = 3;

        // Loaded client closing all tabs during an in-flight save (stale revision,
        // same client_id, higher client_version, non-zero tab_sequence) must succeed.
        let mut keepalive_close_all = current.clone();
        keepalive_close_all.revision = 9;
        keepalive_close_all.client_version = 5;
        keepalive_close_all.replay.tabs.clear();
        assert!(
            super::can_replace_snapshot(&keepalive_close_all, &current),
            "same-client loaded keepalive close-all must not be rejected with 409"
        );

        // Unloaded client reset (tab_sequence == 0) must still be rejected even with
        // matching client_id and higher client_version.
        let mut unloaded_reset = keepalive_close_all.clone();
        unloaded_reset.replay.tab_sequence = 0;
        assert!(
            !super::can_replace_snapshot(&unloaded_reset, &current),
            "unloaded reset with tab_sequence == 0 must still be blocked"
        );

        // Direct unchecked replace_snapshot at u64::MAX must saturate instead of panicking,
        // while replace_snapshot_checked still refuses revision exhaustion.
        let mut maxed = WorkspaceStateSnapshot::default();
        maxed.revision = u64::MAX;
        let store = WorkspaceStateStore::from_snapshot(maxed.clone());
        assert!(store.replace_snapshot_checked(maxed.clone()).await.is_err());
        let replaced = store.replace_snapshot(maxed).await;
        assert_eq!(replaced.revision, u64::MAX);
    }
}
