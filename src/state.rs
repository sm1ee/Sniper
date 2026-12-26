use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::Write,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Weak,
    },
    time::{Duration, Instant},
};

use anyhow::Context;
use anyhow::Result;
use reqwest::StatusCode;
use semver::Version;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, OwnedSemaphorePermit, RwLock, Semaphore};
use tokio::task::JoinHandle;

use crate::{
    agent::hidden::{encoded, Text, Unseen, SHORTEST},
    certificate::{CertificateAuthority, CertificateExport},
    config::{AppConfig, StartupSettingsStore, StartupSettingsView},
    event_log::{EventAbout, EventLevel},
    saved_operations::SavedOperationLedger,
    session::{SessionContext, SessionRegistry, SessionSummary},
    ui_settings::AppUiSettingsStore,
    ws_replay::WsReplayStore,
};

const MAX_WEBSOCKET_FRAMES_PER_SESSION: usize = 50_000;
const APP_RELEASES_URL: &str = "https://github.com/sm1ee/Sniper/releases";
const APP_LATEST_RELEASE_API_URL: &str =
    "https://api.github.com/repos/sm1ee/Sniper/releases/latest";
/// How long a session switch waits for in-flight proxy work before giving up. Long
/// enough for a request that is nearly done, short enough not to feel like a hang.
const SESSION_SWITCH_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a forced switch waits before it cuts what waits for an answer.
const SESSION_SWITCH_FORCE_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a task that stores or scans an exchange may take before a forced
/// switch cuts it. Its client has the answer, and the row is in no session then.
const SESSION_SWITCH_CAPTURE_LIMIT: Duration = Duration::from_secs(6);
/// When a forced switch gives up on work that it cannot cut.
const SESSION_SWITCH_FORCE_LIMIT: Duration = Duration::from_secs(9);
/// How long a switch keeps new requests waiting at a time. Work in the session
/// that is left can need one: a server that is asked asks through Sniper too.
const SESSION_SWITCH_HOLD: Duration = Duration::from_millis(300);
/// How long they go on before it tries again.
const SESSION_SWITCH_PAUSE: Duration = Duration::from_millis(200);
/// How often a loaded session that does not receive is looked at, and dropped if
/// nobody has used it since. It holds all the session's records in memory, and
/// loading it again takes a fraction of a second.
const UNREAD_SESSION_CHECK: Duration = Duration::from_secs(10 * 60);
const APP_VERSION_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const APP_VERSION_FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const APP_RELEASE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const APP_RELEASE_READ_TIMEOUT: Duration = Duration::from_secs(30);
const EXPECTED_APP_BUNDLE_IDENTIFIER: &str = "com.sm1ee.sniper";
const EXPECTED_APP_EXECUTABLE: &str = "Sniper";
const EXPECTED_BUNDLED_CLI_EXECUTABLE: &str = "sniper-cli";
const HDIUTIL_PATH: &str = "/usr/bin/hdiutil";
const DITTO_PATH: &str = "/usr/bin/ditto";
const CODESIGN_PATH: &str = "/usr/bin/codesign";
const SPCTL_PATH: &str = "/usr/sbin/spctl";
const PLIST_BUDDY_PATH: &str = "/usr/libexec/PlistBuddy";
const LIPO_PATH: &str = "/usr/bin/lipo";
const SH_PATH: &str = "/bin/sh";
const SELF_UPDATE_INSTALLER_LOG_FILE: &str = "self-update-installer.log";

/// Drops the sessions that no longer receive and that nobody uses, for as long
/// as Sniper runs; see `AppState::drop_unused_session`.
pub async fn run_unused_session_checks(state: Arc<AppState>) {
    loop {
        tokio::time::sleep(UNREAD_SESSION_CHECK).await;
        let loaded: Vec<_> = state
            .session_contexts
            .lock()
            .await
            .keys()
            .copied()
            .collect();
        for id in loaded {
            if state.drop_unused_session(id).await {
                tracing::info!(session_id = %id, "dropped an unused session from memory");
            }
        }
    }
}

/// Drops a session loaded for reading from the cache, and says whether it is out
/// of it. One that was read since the last call stays, and so does one somebody
/// holds, as the event stream of a window that shows it does.
async fn drop_if_unread(
    contexts: &AsyncMutex<HashMap<uuid::Uuid, Arc<SessionContext>>>,
    session: &Weak<SessionContext>,
) -> bool {
    let mut contexts = contexts.lock().await;
    let Some(session) = session.upgrade() else {
        return true;
    };
    let id = session.id();
    if !contexts
        .get(&id)
        .is_some_and(|cached| Arc::ptr_eq(cached, &session))
    {
        return true;
    }
    // Two holds are the cache's and this one.
    if session.was_read.swap(false, Ordering::Relaxed) || Arc::strong_count(&session) > 2 {
        return false;
    }
    contexts.remove(&id);
    // Freeing every record of a large session takes a while.
    tokio::task::spawn_blocking(move || drop(session));
    true
}

fn validate_self_update_app_bundle_path(app_bundle: &Path) -> Result<()> {
    if app_bundle.file_name().and_then(|value| value.to_str()) != Some("Sniper.app")
        || app_bundle.extension().and_then(|value| value.to_str()) != Some("app")
        || !app_bundle.join("Contents/MacOS").is_dir()
    {
        anyhow::bail!("self-update is only supported when running from Sniper.app");
    }
    Ok(())
}

fn proxy_listener_status_word(generation: u64, online: bool) -> u64 {
    (generation << 1) | u64::from(online)
}

fn proxy_listener_generation(status: u64) -> u64 {
    status >> 1
}

fn proxy_listener_online(status: u64) -> bool {
    status & 1 == 1
}

enum SessionActivationOutcome {
    BeforeActivationReplacement {
        error: anyhow::Error,
    },
    Replaced {
        summary: SessionSummary,
        finalization_error: Option<anyhow::Error>,
    },
    Uncertain {
        error: anyhow::Error,
    },
}

/// See `AppState::workspace_update_guard`. The session is taken off the list
/// before the lock goes, so whoever is on it has the lock.
pub(crate) struct WorkspaceUpdateGuard {
    updates: Arc<std::sync::Mutex<HashSet<uuid::Uuid>>>,
    id: uuid::Uuid,
    _lock: OwnedMutexGuard<()>,
}

impl Drop for WorkspaceUpdateGuard {
    fn drop(&mut self) {
        self.updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.id);
    }
}

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub certificates: Arc<CertificateAuthority>,
    pub startup: Arc<StartupSettingsStore>,
    pub ui_settings: Arc<AppUiSettingsStore>,
    /// The Nuclei template library, shared by every session.
    pub templates: Arc<crate::templates::library::TemplateLibrary>,
    /// Public vulnerability data for detected versions, shared by every session.
    pub vulndata: Arc<crate::vulndata::VulnData>,
    pub sessions: Arc<SessionRegistry>,
    /// Durable receipts for explicitly identified saved-data mutations.
    pub saved_operations: Arc<SavedOperationLedger>,
    pub proxy_online: Arc<AtomicBool>,
    proxy_listener_status: Arc<AtomicU64>,
    active_session: Arc<RwLock<Arc<SessionContext>>>,
    /// A switch has it to itself while the session it leaves ends its work. A
    /// request to the main listener takes it to ask which session is active, so
    /// a new one waits, and goes to the next session. It comes before
    /// `active_session`, which the UI and the API ask all the time.
    main_listener_gate: Arc<RwLock<()>>,
    app_version_cache: Arc<RwLock<Option<CachedAppVersionInfo>>>,
    /// Why the update that ended the run before this one failed.
    update_failure: Option<String>,
    update_in_progress: Arc<AtomicBool>,
    /// Checked under session_activation_lock so no TCP listener can start after
    /// shutdown takes its final snapshot, including on existing API keep-alives.
    tcp_shutdown: Arc<AtomicBool>,
    /// The currently active proxy listener address (mutable — updated on rebind).
    pub active_proxy_addr: Arc<RwLock<SocketAddr>>,
    /// The currently bound UI listener address (mutable because port 0 is resolved at bind time).
    active_ui_addr: Arc<RwLock<SocketAddr>>,
    /// Whether the UI listener is bound somewhere other than loopback, so the UI can
    /// say so. Kept separately from `active_ui_addr` because that one holds the
    /// *advertised* address, where a wildcard bind is rewritten to 127.0.0.1 — reading
    /// exposure from it would report "local" for exactly the bind that is not.
    remote_ui_exposed: Arc<AtomicBool>,
    /// Handle for the running proxy task so it can be aborted on rebind.
    proxy_task: Arc<RwLock<Option<JoinHandle<()>>>>,
    /// Serializes runtime proxy rebinds so reported state cannot race the actual listener.
    /// Lock order across runtime locks:
    /// `startup_settings_lock` -> `proxy_rebind_lock` -> `session_activation_lock`.
    pub proxy_rebind_lock: Arc<AsyncMutex<()>>,
    /// Serializes persisted startup settings with the hot-rebound listener state.
    pub startup_settings_lock: Arc<AsyncMutex<()>>,
    /// Serializes session operations so inactive writes and deletion cannot race each other.
    session_operation_locks: Arc<AsyncMutex<HashMap<uuid::Uuid, Arc<AsyncMutex<()>>>>>,
    /// The sessions whose operation lock a save of the workspace has.
    workspace_updates: Arc<std::sync::Mutex<HashSet<uuid::Uuid>>>,
    /// One load of a session's files at a time, held by the load and not by
    /// its caller; see `load_session_files`.
    session_load_locks: Arc<std::sync::Mutex<HashMap<uuid::Uuid, Arc<AsyncMutex<()>>>>>,
    /// Serializes session activation so old/new session operation locks cannot deadlock.
    /// Always acquired after `proxy_rebind_lock` when both are needed.
    session_activation_lock: Arc<AsyncMutex<()>>,
    /// Canonical contexts for inactive sessions loaded through the API.
    session_contexts: Arc<AsyncMutex<HashMap<uuid::Uuid, Arc<SessionContext>>>>,
    /// Cached read-only inactive sessions for repeated pinned history/detail reads.
    read_only_session_contexts: Arc<AsyncMutex<HashMap<uuid::Uuid, Arc<SessionContext>>>>,
    /// The proxy ports that each record into one session. Opened and closed
    /// under `session_activation_lock`.
    session_ports: Arc<crate::session_ports::SessionPorts>,
    /// Every address Sniper listens on, for the guards against a connection
    /// that leads back into it.
    own_listeners: crate::session_ports::OwnListeners,
    /// WebSocket replay connections.
    pub ws_replay: Arc<WsReplayStore>,
    /// The agent beside each session.
    pub agents: Arc<crate::agent::Agents>,
    /// The browser that each session's agent uses.
    pub drives: Arc<crate::browser::drive::Drives>,
    /// The sign-ins that have a name, of every session.
    pub sign_ins: Arc<crate::sign_ins::SignIns>,
    /// Stable owner token for runtime-state writes from this app process.
    pub runtime_instance_id: uuid::Uuid,
    /// Before any session was loaded.
    started_at: chrono::DateTime<chrono::Utc>,
    /// Session-keyed so an uncertain read-only workspace commit remains gated
    /// when that context is promoted to a writable one.
    workspace_retention_uncertain: Arc<crate::history_retention::WorkspaceDurabilityGate>,
    retention_persistence_uncertain: Arc<crate::history_retention::WorkspaceDurabilityGate>,
    upstream_peer_durability_gates: Arc<crate::upstream_peer_settings::DurabilityGates>,
    /// Bounds queued plus running ordinary Service Map jobs across all sessions.
    /// Other API reads and proxy work never acquire this permit.
    service_map_read_slot: Arc<Semaphore>,
}

/// The listeners of a session that receives which are on: those that run,
/// and those that did not start.
async fn session_tcp_listeners(
    session: &SessionContext,
) -> Vec<crate::session::SessionTcpListener> {
    let listeners = session.tcp_capture.status().await.listeners;
    listeners
        .into_iter()
        .filter(|listener| listener.running || listener.error.is_some())
        .map(|listener| crate::session::SessionTcpListener {
            local_port: listener.config.settings.local_port,
            target: listener.config.settings.target_label(),
            udp: listener.config.settings.protocol == crate::tcp_capture::Protocol::Udp,
            running: listener.running,
        })
        .collect()
}

#[derive(Clone, Copy, Debug)]
struct LiveSessionCounts {
    request_count: usize,
    websocket_count: usize,
    event_count: usize,
    fuzzer_count: usize,
    rule_count: usize,
}

async fn session_live_counts(session: &Arc<SessionContext>) -> LiveSessionCounts {
    LiveSessionCounts {
        request_count: session.store.len().await,
        websocket_count: session.websockets.len().await,
        event_count: session.event_log.len().await,
        fuzzer_count: session.fuzzer.len().await,
        rule_count: session.match_replace.len().await,
    }
}

fn apply_live_session_counts(summary: &mut SessionSummary, counts: LiveSessionCounts) {
    summary.request_count = counts.request_count;
    summary.websocket_count = counts.websocket_count;
    summary.event_count = counts.event_count;
    summary.fuzzer_count = counts.fuzzer_count;
    summary.rule_count = counts.rule_count;
}

/// The answer to a TCP change from a caller that expected another session to
/// be the default one.
const TCP_SESSION_CHANGED: &str = "active session changed; reload TCP settings";

async fn session_summary_with_live_counts(
    session: &Arc<SessionContext>,
    active: bool,
) -> SessionSummary {
    let mut summary = session.summary(active);
    apply_live_session_counts(&mut summary, session_live_counts(session).await);
    summary
}

/// The port one of the browsers Sniper opened sends a session's traffic
/// through, if one does. A browser is wired to one proxy port: the main
/// listener's reaches the session that listener records into, and a
/// session's own reaches it while it is open.
fn browser_sends_to(
    records_main: bool,
    port: &crate::session_ports::SessionPortStatus,
    main_port: u16,
    browser_ports: &[u16],
) -> Option<u16> {
    let receives_from = if records_main {
        Some(main_port)
    } else {
        port.proxy_port.filter(|_| port.open)
    };
    receives_from.filter(|port| browser_ports.contains(port))
}

impl AppState {
    pub fn new(config: AppConfig) -> Result<Self> {
        let started_at = chrono::Utc::now();
        // Before any listener answers: a browser an earlier run opened may still
        // have its DevTools port, which the proxy refuses to another machine.
        crate::browser::recover_driver_ports(&config.data_dir);
        let certificates = Arc::new(CertificateAuthority::load_or_create(&config.data_dir)?);
        let startup = Arc::new(StartupSettingsStore::load_or_create(
            &config.data_dir,
            config.proxy_addr,
        )?);
        let ui_settings = Arc::new(AppUiSettingsStore::load_or_create(&config.data_dir)?);
        let templates = crate::templates::library::TemplateLibrary::load(&config.data_dir);
        let vulndata = crate::vulndata::VulnData::load(&config.data_dir);
        let (sessions, active_session) = SessionRegistry::load_or_create_with_transaction_limit(
            &config.data_dir,
            config.max_entries,
            config.max_transaction_entries,
            MAX_WEBSOCKET_FRAMES_PER_SESSION,
        )?;
        // The browser profiles of sessions deleted while Sniper was not running,
        // or deleted while a browser still held them.
        crate::browser::sweep_session_profiles(&config.data_dir, |id| {
            sessions.contains_session(id)
        });

        // What an agent program wrote for a Sniper that did not end by itself.
        let _ = std::fs::remove_dir_all(config.data_dir.join(crate::agent::KEPT));
        let agents = Arc::new(crate::agent::Agents::kept_in(
            config.data_dir.join(crate::session::SESSIONS_DIR),
        ));

        let sign_ins = Arc::new(crate::sign_ins::SignIns::load(
            config.data_dir.join(crate::session::SESSIONS_DIR),
            sessions.summaries().into_iter().map(|session| session.id),
        ));

        let update_failure = take_update_failure(&config.data_dir);
        let saved_operations = Arc::new(SavedOperationLedger::new(&config.data_dir));
        let own_listeners = crate::session_ports::OwnListeners::default();
        own_listeners.set_main(config.proxy_addr);
        own_listeners.set_ui(config.ui_addr);
        let session_ports = Arc::new(crate::session_ports::SessionPorts::load(
            &config.data_dir,
            own_listeners.clone(),
        ));
        let active_proxy_addr = config.proxy_addr;
        let active_ui_addr = config.ui_addr;
        let runtime_instance_id = uuid::Uuid::new_v4();
        let initial_session = active_session.clone();
        let state = Self {
            config,
            certificates,
            startup,
            ui_settings,
            templates,
            vulndata,
            sessions: Arc::new(sessions),
            saved_operations,
            proxy_online: Arc::new(AtomicBool::new(false)),
            proxy_listener_status: Arc::new(AtomicU64::new(proxy_listener_status_word(0, false))),
            active_session: Arc::new(RwLock::new(active_session)),
            main_listener_gate: Arc::default(),
            app_version_cache: Arc::new(RwLock::new(None)),
            update_failure,
            update_in_progress: Arc::new(AtomicBool::new(false)),
            tcp_shutdown: Arc::new(AtomicBool::new(false)),
            active_proxy_addr: Arc::new(RwLock::new(active_proxy_addr)),
            active_ui_addr: Arc::new(RwLock::new(active_ui_addr)),
            remote_ui_exposed: Arc::new(AtomicBool::new(!active_ui_addr.ip().is_loopback())),
            proxy_task: Arc::new(RwLock::new(None)),
            proxy_rebind_lock: Arc::new(AsyncMutex::new(())),
            startup_settings_lock: Arc::new(AsyncMutex::new(())),
            session_operation_locks: Arc::new(AsyncMutex::new(HashMap::new())),
            workspace_updates: Arc::default(),
            session_load_locks: Arc::default(),
            session_activation_lock: Arc::new(AsyncMutex::new(())),
            session_contexts: Arc::new(AsyncMutex::new(HashMap::new())),
            read_only_session_contexts: Arc::new(AsyncMutex::new(HashMap::new())),
            session_ports,
            own_listeners,
            ws_replay: Arc::new(WsReplayStore::new()),
            agents,
            drives: Arc::default(),
            sign_ins,
            runtime_instance_id,
            started_at,
            workspace_retention_uncertain: Arc::new(Default::default()),
            retention_persistence_uncertain: Arc::new(Default::default()),
            upstream_peer_durability_gates: Arc::new(Default::default()),
            service_map_read_slot: Arc::new(Semaphore::new(1)),
        };
        state.bind_upstream_peer_durability(&initial_session);
        state.start_history_retention_worker(&initial_session);
        Ok(state)
    }

    /// Takes the map slot only if free: tests hold it to stage a running read.
    #[cfg(test)]
    pub(crate) fn try_service_map_read(&self) -> Option<OwnedSemaphorePermit> {
        self.service_map_read_slot.clone().try_acquire_owned().ok()
    }

    /// Waits a bounded time for the map read already running. A filter
    /// change, Reload or history invalidation aborts the read it replaces, but
    /// that read's worker keeps the slot until it finishes; refusing at once
    /// failed the new read as busy. Once it finishes, an unchanged history
    /// answers the same request from its cache.
    pub(crate) async fn service_map_read(&self) -> Option<OwnedSemaphorePermit> {
        #[cfg(not(test))]
        const WAIT: Duration = Duration::from_secs(20);
        #[cfg(test)]
        const WAIT: Duration = Duration::from_millis(200);
        tokio::time::timeout(WAIT, self.service_map_read_slot.clone().acquire_owned())
            .await
            .ok()?
            .ok()
    }

    pub fn set_proxy_online(&self, online: bool) {
        loop {
            let current = self.proxy_listener_status.load(Ordering::Acquire);
            let generation = proxy_listener_generation(current);
            let next = proxy_listener_status_word(generation, online);
            if self
                .proxy_listener_status
                .compare_exchange(current, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                break;
            }
        }
        self.proxy_online.store(online, Ordering::Relaxed);
        self.own_listeners.set_main_listening(online);
    }

    pub fn is_proxy_online(&self) -> bool {
        proxy_listener_online(self.proxy_listener_status.load(Ordering::Acquire))
    }

    pub fn mark_proxy_listener_online(&self) -> u64 {
        loop {
            let current = self.proxy_listener_status.load(Ordering::Acquire);
            let next_generation = proxy_listener_generation(current).saturating_add(1);
            let next = proxy_listener_status_word(next_generation, true);
            if self
                .proxy_listener_status
                .compare_exchange(current, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                self.proxy_online.store(true, Ordering::Relaxed);
                self.own_listeners.set_main_listening(true);
                return next_generation;
            }
        }
    }

    pub fn mark_proxy_listener_offline_if_current(&self, expected_generation: u64) -> bool {
        let current_online = proxy_listener_status_word(expected_generation, true);
        let current_offline = proxy_listener_status_word(expected_generation, false);
        if self
            .proxy_listener_status
            .compare_exchange(
                current_online,
                current_offline,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            self.proxy_online.store(false, Ordering::Relaxed);
            self.own_listeners.set_main_listening(false);
            true
        } else {
            false
        }
    }

    /// The writable context of the session a write names, or the default
    /// session's when it names none.
    ///
    /// A write is not refused because its session has work in flight: a session
    /// the UI shows, and one with a port of its own, are written while a Replay or
    /// a capture runs in them. What keeps that safe is the one writable context
    /// each session has, which every branch below returns.
    pub async fn writable_session_context(
        &self,
        id: Option<uuid::Uuid>,
    ) -> Result<Arc<SessionContext>> {
        let active = self.session().await;
        let Some(id) = id.filter(|id| *id != active.id()) else {
            return Ok(active);
        };
        // The context its port records into, so a write never loads another.
        if let Some(session) = self.session_port_context(id) {
            return Ok(session);
        }
        if let Some(session) = crate::proxy::live_websocket_session_context(id) {
            return Ok(session);
        }
        if let Some(session) = crate::proxy::pending_session_context(id) {
            return Ok(session);
        }
        if !self.sessions.contains_session(id) {
            anyhow::bail!("session {id} was not found");
        }
        self.session_context_for_id(id).await
    }

    /// The session a TCP change names, as that session's one writable
    /// context, with the activation lock. While the caller holds the lock no
    /// session starts or stops receiving, so a change cannot cross a session
    /// switch or the closing of a port.
    async fn tcp_session(
        &self,
        session_id: Option<uuid::Uuid>,
        expected_active_session_id: Option<uuid::Uuid>,
    ) -> Result<(tokio::sync::MutexGuard<'_, ()>, Arc<SessionContext>)> {
        // Loaded before the lock is taken: activation, shutdown and the
        // desktop's quit all wait on it, and a load can take seconds.
        let named = match session_id {
            Some(id) => Some(self.writable_session_context(Some(id)).await?),
            None => None,
        };
        let guard = self.session_activation_lock.lock().await;
        let active = self.session().await;
        anyhow::ensure!(
            expected_active_session_id
                .map(|id| id == active.id())
                .unwrap_or(true),
            TCP_SESSION_CHANGED
        );
        let session = match named {
            Some(session) if session.id() != active.id() => {
                anyhow::ensure!(
                    self.sessions.contains_session(session.id()),
                    "session {} was not found",
                    session.id()
                );
                // A port opened since the load holds the context it records
                // into, which is the one to change.
                self.session_ports.context(session.id()).unwrap_or(session)
            }
            _ => active,
        };
        Ok((guard, session))
    }

    /// `tcp_session` for the calls that answer with an intercept error.
    async fn tcp_intercept_session(
        &self,
        session_id: Option<uuid::Uuid>,
        expected_active_session_id: Option<uuid::Uuid>,
    ) -> std::result::Result<
        (tokio::sync::MutexGuard<'_, ()>, Arc<SessionContext>),
        crate::tcp_capture::InterceptError,
    > {
        self.tcp_session(session_id, expected_active_session_id)
            .await
            .map_err(|error| {
                let message = error.to_string();
                if message.contains("was not found") {
                    crate::tcp_capture::InterceptError::NotFound(message)
                } else {
                    crate::tcp_capture::InterceptError::Conflict(message)
                }
            })
    }

    /// Adds, changes or removes a listener of the session the change names,
    /// the default session when it names none, and saves the list with the
    /// session's small state.
    ///
    /// A session's listeners run while it receives. One that starts in a
    /// session nothing reaches opens that session's port first, as a browser
    /// opened for the session does.
    pub async fn change_tcp_listeners(
        &self,
        change: crate::tcp_capture::ListenerChange,
        session_id: Option<uuid::Uuid>,
        expected_active_session_id: Option<uuid::Uuid>,
    ) -> Result<crate::tcp_capture::TcpStatus> {
        // Both asked before a port is opened for the listener: a change that
        // could never start would leave the session a number it keeps for good.
        change.validate()?;
        let default = self.sessions.active_session_id();
        anyhow::ensure!(
            expected_active_session_id
                .map(|id| id == default)
                .unwrap_or(true),
            TCP_SESSION_CHANGED
        );
        let opened = match session_id {
            Some(id) if change.starts() && id != default => self
                .open_session_port_as(id)
                .await?
                .1
                .map(|opening| (id, opening)),
            _ => None,
        };
        let changed = self
            .change_tcp_listeners_locked(change, session_id, expected_active_session_id)
            .await;
        if let (Err(_), Some((id, opening))) = (&changed, opened) {
            // The port was opened for this listener, which did not start.
            // Whoever else asked for the port meanwhile keeps it.
            if let Err(error) = self.close_session_port_opened_as(id, opening).await {
                tracing::warn!(
                    ?error,
                    session_id = %id,
                    "failed to close the port opened for a TCP listener that did not start"
                );
            }
        }
        changed
    }

    async fn change_tcp_listeners_locked(
        &self,
        change: crate::tcp_capture::ListenerChange,
        session_id: Option<uuid::Uuid>,
        expected_active_session_id: Option<uuid::Uuid>,
    ) -> Result<crate::tcp_capture::TcpStatus> {
        let (_guard, session) = self
            .tcp_session(session_id, expected_active_session_id)
            .await?;
        if change.starts() {
            anyhow::ensure!(
                !self.tcp_shutdown.load(Ordering::Acquire),
                "TCP capture cannot start while Sniper is shutting down"
            );
            // A listener runs only while its session receives: closing the
            // port is what stops it. The port opened for this one can have
            // been closed again before the lock was taken.
            if session.id() != self.session().await.id()
                && !self.session_ports.is_open(session.id())
            {
                return Err(crate::session_ports::refused(
                    "the session's port closed before its listener started; try again",
                ));
            }
        }
        let operation_lock = self.session_operation_lock(session.id()).await;
        let _operation_guard = operation_lock.lock_owned().await;
        // A delete takes the operation lock and not the activation lock.
        anyhow::ensure!(
            self.sessions.contains_session(session.id()),
            "session {} was not found",
            session.id()
        );
        self.arm_tcp_capture(&session).await;
        let changed = session.tcp_capture.apply(change).await;
        // Saved even when the change failed part way, as turning every listener
        // off does before reporting unsaved records: what runs is what is kept.
        let saved = {
            let _mutation_guard = session.mutation_guard().await;
            self.persist_session_state_mutation_locked(&session).await
        };
        changed?;
        saved?;
        Ok(session.tcp_capture.status().await)
    }

    /// Removes the ended TCP records of the session the call names.
    pub async fn clear_tcp_history(
        &self,
        session_id: Option<uuid::Uuid>,
        expected_active_session_id: Option<uuid::Uuid>,
    ) -> Result<usize> {
        let (_guard, session) = self
            .tcp_session(session_id, expected_active_session_id)
            .await?;
        let operation_lock = self.session_operation_lock(session.id()).await;
        let _operation_guard = operation_lock.lock_owned().await;
        anyhow::ensure!(
            self.sessions.contains_session(session.id()),
            "session {} was not found",
            session.id()
        );
        session.tcp_capture.clear().await
    }

    /// What a session's TCP listeners need from Sniper: its CA to decrypt TLS.
    /// Sniper's own listeners, which a client on another device must not
    /// reach, come to it through the session's runtime settings.
    async fn arm_tcp_capture(&self, session: &SessionContext) {
        session
            .tcp_capture
            .use_certificates(self.certificates.clone());
    }

    /// Starts the active session's saved listeners once Sniper is up.
    pub async fn start_saved_tcp_listeners(&self) {
        let _guard = self.session_activation_lock.lock().await;
        if !self.tcp_shutdown.load(Ordering::Acquire) {
            let session = self.session().await;
            self.arm_tcp_capture(&session).await;
            session.tcp_capture.start_saved().await;
        }
    }

    // Keep the activation guard through owner acknowledgement, so a decision
    // cannot cross a committed session switch. The owner never waits on socket
    // writes before acknowledging a decision.
    pub async fn configure_tcp_intercept(
        &self,
        update: crate::tcp_capture::PolicyUpdate,
        session_id: Option<uuid::Uuid>,
        expected_active_session_id: Option<uuid::Uuid>,
    ) -> std::result::Result<crate::tcp_capture::InterceptPolicy, crate::tcp_capture::InterceptError>
    {
        let (_guard, session) = self
            .tcp_intercept_session(session_id, expected_active_session_id)
            .await?;
        session.tcp_capture.update_policy(update).await
    }

    pub async fn release_tcp_intercepts(
        &self,
        action: crate::tcp_capture::DecisionAction,
        session_id: Option<uuid::Uuid>,
        expected_active_session_id: Option<uuid::Uuid>,
    ) -> std::result::Result<usize, crate::tcp_capture::InterceptError> {
        let (_guard, session) = self
            .tcp_intercept_session(session_id, expected_active_session_id)
            .await?;
        Ok(session.tcp_capture.release_all(action).await)
    }

    /// Replays in the session the call names. The session is checked, then
    /// let go of: a replay can take two minutes and must not hold up a session
    /// switch, and one that outlasts a switch stays in the session it was
    /// started from.
    pub async fn replay_tcp(
        &self,
        request: crate::tcp_capture::ReplayRequest,
        session_id: Option<uuid::Uuid>,
        expected_active_session_id: Option<uuid::Uuid>,
    ) -> std::result::Result<crate::tcp_capture::TcpConnection, crate::tcp_capture::InterceptError>
    {
        let session = {
            let (_guard, session) = self
                .tcp_intercept_session(session_id, expected_active_session_id)
                .await?;
            session
        };
        session.tcp_capture.replay(request).await
    }

    pub async fn decide_tcp_intercept(
        &self,
        connection_id: uuid::Uuid,
        pending_id: uuid::Uuid,
        decision: crate::tcp_capture::DecisionRequest,
        session_id: Option<uuid::Uuid>,
        expected_active_session_id: Option<uuid::Uuid>,
    ) -> std::result::Result<crate::tcp_capture::DecisionReceipt, crate::tcp_capture::InterceptError>
    {
        let (_guard, session) = self
            .tcp_intercept_session(session_id, expected_active_session_id)
            .await?;
        session
            .tcp_capture
            .decide(connection_id, pending_id, decision)
            .await
    }

    pub async fn close_tcp_connection(
        &self,
        connection_id: uuid::Uuid,
        session_id: Option<uuid::Uuid>,
        expected_active_session_id: Option<uuid::Uuid>,
    ) -> std::result::Result<(), crate::tcp_capture::InterceptError> {
        let (_guard, session) = self
            .tcp_intercept_session(session_id, expected_active_session_id)
            .await?;
        session.tcp_capture.close(connection_id)
    }

    /// The values that sign in which are `wanted` and which the session's agent
    /// is not shown, as they are and encoded. One of another session can be in
    /// this one's answers too.
    pub async fn unseen(&self, session: &SessionContext, wanted: impl Fn(&str) -> bool) -> Unseen {
        let either = |value: &str| wanted(value) || wanted(&encoded(value));
        let mut values = session.store.sign_in_values(either).await;
        values.extend(self.sign_ins.values(either));
        // One that is held has no record yet.
        for held in session.intercepts.list().await {
            if let Some(held) = session.intercepts.get(held.id).await {
                let request = &held.request;
                let unnamed = crate::service_map_auth::unnamed(&request.path, &request.headers);
                values.extend(unnamed.into_iter().filter(|value| either(value)));
            }
        }
        // The encoded form of a short one can be guessed as well as itself.
        values.retain(|value| value.len() >= SHORTEST);
        let written: Vec<_> = values.iter().map(|value| encoded(value)).collect();
        values.extend(written);
        Unseen(values)
    }

    /// Those that a text has.
    pub async fn unseen_in(&self, session: &SessionContext, text: &str) -> Unseen {
        let text = Text::new(text);
        self.unseen(session, |value| text.may_have(value)).await
    }

    pub async fn session(&self) -> Arc<SessionContext> {
        let session = self.active_session.read().await.clone();
        self.start_history_retention_worker(&session);
        session
    }

    /// Inspect the already-active context without starting retention work or
    /// resolving a saved session. Bounded passive reads must not load history.
    pub(crate) async fn active_session_for_read(&self) -> Arc<SessionContext> {
        self.active_session.read().await.clone()
    }

    fn bind_upstream_peer_durability(&self, session: &Arc<SessionContext>) {
        // Every context this state loads passes through here, so each checks
        // its upstream proxy and its TCP relay against Sniper's own listeners.
        session
            .runtime
            .use_own_listeners(self.own_listeners.clone());
        let gate = self
            .upstream_peer_durability_gates
            .lock()
            .unwrap()
            .entry(session.id())
            .or_default()
            .clone();
        session.upstream_peer_settings.bind(gate);
    }

    pub(crate) fn start_history_retention_worker(&self, session: &Arc<SessionContext>) {
        crate::history_retention::start_worker(
            session,
            crate::history_retention::RetentionEnvironment {
                sessions: Arc::downgrade(&self.sessions),
                active: Arc::downgrade(&self.active_session),
                contexts: Arc::downgrade(&self.session_contexts),
                operations: Arc::downgrade(&self.session_operation_locks),
                workspace_uncertain: Arc::downgrade(&self.workspace_retention_uncertain),
                persistence_uncertain: Arc::downgrade(&self.retention_persistence_uncertain),
            },
        );
    }

    pub(crate) fn retention_persistence_is_uncertain(&self, id: uuid::Uuid) -> bool {
        self.retention_persistence_uncertain
            .lock()
            .unwrap()
            .contains(&id)
    }

    pub(crate) fn mark_retention_policy_durability(
        &self,
        session: &Arc<SessionContext>,
        durable: bool,
    ) {
        let mut gate = self.retention_persistence_uncertain.lock().unwrap();
        if durable {
            gate.remove(&session.id());
        } else {
            gate.insert(session.id());
        }
        session
            .history_retention
            .persistence_error
            .store(!durable, Ordering::Release);
        drop(gate);
        session.store.notify_retention_work();
    }

    pub(crate) fn workspace_retention_is_uncertain(&self, id: uuid::Uuid) -> bool {
        self.workspace_retention_uncertain
            .lock()
            .unwrap()
            .contains(&id)
    }

    pub(crate) fn mark_workspace_retention_durability(
        &self,
        session: &Arc<SessionContext>,
        durable: bool,
    ) {
        let mut gate = self.workspace_retention_uncertain.lock().unwrap();
        if durable {
            gate.remove(&session.id());
        } else {
            gate.insert(session.id());
        }
        drop(gate);
        session.store.notify_retention_work();
    }

    pub(crate) async fn session_with_proxy_owner(
        &self,
    ) -> (Arc<SessionContext>, crate::proxy::ActiveProxySessionGuard) {
        // Until the work is announced: a switch must not miss it.
        let _gate = self.main_listener_gate.read().await;
        let session = self.active_session_for_read().await;
        let owner = crate::proxy::remember_active_proxy_session_owner(
            session.id(),
            crate::proxy::PROXY_WORK_HTTP_REQUEST,
        );
        (session, owner)
    }

    pub async fn session_operation_lock(&self, id: uuid::Uuid) -> Arc<AsyncMutex<()>> {
        let mut locks = self.session_operation_locks.lock().await;
        locks
            .entry(id)
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    /// The session's operation lock for a save of its workspace, which can take
    /// as long as the disk is busy.
    pub(crate) async fn workspace_update_guard(&self, id: uuid::Uuid) -> WorkspaceUpdateGuard {
        let lock = self.session_operation_lock(id).await.lock_owned().await;
        self.workspace_updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id);
        WorkspaceUpdateGuard {
            updates: self.workspace_updates.clone(),
            id,
            _lock: lock,
        }
    }

    /// Whether a save of the session's workspace has its operation lock. Then
    /// no delete and no switch has it, and the next one looks for work first.
    pub(crate) fn workspace_is_updated(&self, id: uuid::Uuid) -> bool {
        self.workspace_updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&id)
    }

    #[cfg(test)]
    async fn session_operation_lock_count(&self) -> usize {
        self.session_operation_locks.lock().await.len()
    }

    async fn remove_session_operation_lock(&self, id: uuid::Uuid) {
        self.session_operation_locks.lock().await.remove(&id);
    }

    fn session_load_lock(&self, id: uuid::Uuid) -> Arc<AsyncMutex<()>> {
        // ponytail: one small entry for each session ever loaded, kept until
        // the process ends; sessions are few.
        self.session_load_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(id)
            .or_default()
            .clone()
    }

    /// Loads a session's context from its files, one load of a session at a
    /// time. The lock is the load's own, not its caller's: a caller that goes
    /// away, as a client that disconnects does, leaves the load running on the
    /// blocking pool, and the session's operation lock is released with the
    /// caller. A writable load writes the session's files again, so a load
    /// that started then read files that were being replaced. A read-only one
    /// kept offsets the first load moved and showed empty bodies; a second
    /// writable one could drop those bodies for good.
    ///
    /// The lock comes back with the context, for the caller to keep until the
    /// context is cached.
    async fn load_session_files(
        &self,
        id: uuid::Uuid,
        read_only: bool,
    ) -> Result<(Arc<SessionContext>, tokio::sync::OwnedMutexGuard<()>)> {
        let loading = self.session_load_lock(id).lock_owned().await;
        let sessions = self.sessions.clone();
        let (session, loading) = tokio::task::spawn_blocking(move || {
            let session = if read_only {
                sessions.load_context_read_only(id)
            } else {
                sessions.load_context(id)
            };
            (session, loading)
        })
        .await
        .context("session context loader panicked")?;
        Ok((session?, loading))
    }

    pub async fn session_context_for_id(&self, id: uuid::Uuid) -> Result<Arc<SessionContext>> {
        let active = self.session().await;
        if id == active.id() {
            return Ok(active);
        }

        if !self.sessions.contains_session(id) {
            anyhow::bail!("session {id} was not found");
        }
        let operation_lock = self.session_operation_lock(id).await;
        let operation_guard = operation_lock.lock().await;
        if !self.sessions.contains_session(id) {
            drop(operation_guard);
            self.remove_session_operation_lock(id).await;
            anyhow::bail!("session {id} was not found");
        }
        self.session_context_for_id_operation_locked(id).await
    }

    pub async fn read_session_context_for_id(&self, id: uuid::Uuid) -> Result<Arc<SessionContext>> {
        let active = self.session().await;
        if id == active.id() {
            return Ok(active);
        }

        if !self.sessions.contains_session(id) {
            anyhow::bail!("session {id} was not found");
        }
        let operation_lock = self.session_operation_lock(id).await;
        let operation_guard = operation_lock.lock().await;
        if !self.sessions.contains_session(id) {
            drop(operation_guard);
            self.remove_session_operation_lock(id).await;
            anyhow::bail!("session {id} was not found");
        }
        {
            let mut contexts = self.session_contexts.lock().await;
            if let Some(session) = contexts.get(&id) {
                if self.sessions.contains_session(id) {
                    session.was_read.store(true, Ordering::Relaxed);
                    return Ok(session.clone());
                }
                contexts.remove(&id);
            }
        }
        if !self.sessions.contains_session(id) {
            anyhow::bail!("session {id} was not found");
        }
        {
            let mut read_only_contexts = self.read_only_session_contexts.lock().await;
            if let Some(session) = read_only_contexts.get(&id) {
                if self.sessions.contains_session(id) {
                    session.was_read.store(true, Ordering::Relaxed);
                    return Ok(session.clone());
                }
                read_only_contexts.remove(&id);
            }
        }
        if !self.sessions.contains_session(id) {
            anyhow::bail!("session {id} was not found");
        }
        let (session, _loading) = self.load_session_files(id, true).await?;
        {
            let contexts = self.session_contexts.lock().await;
            if let Some(writable) = contexts.get(&id) {
                if self.sessions.contains_session(id) {
                    return Ok(writable.clone());
                }
            }
        }
        let mut read_only_contexts = self.read_only_session_contexts.lock().await;
        if !self.sessions.contains_session(id) {
            anyhow::bail!("session {id} was not found");
        }
        if let Some(existing) = read_only_contexts.get(&id) {
            return Ok(existing.clone());
        }
        self.bind_upstream_peer_durability(&session);
        read_only_contexts.insert(id, session.clone());
        let contexts = Arc::downgrade(&self.read_only_session_contexts);
        let loaded = Arc::downgrade(&session);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(UNREAD_SESSION_CHECK).await;
                let Some(contexts) = contexts.upgrade() else {
                    return;
                };
                if drop_if_unread(&contexts, &loaded).await {
                    return;
                }
            }
        });
        Ok(session)
    }

    /// A session as it is in memory, or None where it is not. It is not loaded,
    /// and no operation of the session is waited for.
    pub(crate) async fn session_in_memory(&self, id: uuid::Uuid) -> Option<Arc<SessionContext>> {
        let active = self.session().await;
        if active.id() == id {
            return Some(active);
        }
        for contexts in [&self.session_contexts, &self.read_only_session_contexts] {
            if let Some(session) = contexts.lock().await.get(&id) {
                return Some(session.clone());
            }
        }
        None
    }

    pub async fn is_current_session_context(&self, session: &Arc<SessionContext>) -> bool {
        let id = session.id();
        let active = self.session().await;
        if id == active.id() {
            return Arc::ptr_eq(&active, session);
        }
        {
            let contexts = self.session_contexts.lock().await;
            if let Some(current) = contexts.get(&id) {
                return Arc::ptr_eq(current, session);
            }
        }
        let read_only_contexts = self.read_only_session_contexts.lock().await;
        read_only_contexts
            .get(&id)
            .is_some_and(|current| Arc::ptr_eq(current, session))
    }

    pub async fn session_context_for_id_operation_locked(
        &self,
        id: uuid::Uuid,
    ) -> Result<Arc<SessionContext>> {
        // Enforce the single-writable-context invariant directly inside the
        // shared resolver: the initial active session lives in `active_session`,
        // not `session_contexts`, so never load a second context on its dir.
        let active = self.active_session.read().await.clone();
        if active.id() == id {
            return Ok(active);
        }
        self.read_only_session_contexts.lock().await.remove(&id);
        {
            let mut contexts = self.session_contexts.lock().await;
            if let Some(session) = contexts.get(&id) {
                if self.sessions.contains_session(id) {
                    session.was_read.store(true, Ordering::Relaxed);
                    return Ok(session.clone());
                }
                contexts.remove(&id);
            }
        }
        if !self.sessions.contains_session(id) {
            self.remove_session_operation_lock(id).await;
            anyhow::bail!("session {id} was not found");
        }
        let (session, _loading) = self.load_session_files(id, false).await?;
        let mut contexts = self.session_contexts.lock().await;
        if !self.sessions.contains_session(id) {
            drop(contexts);
            self.remove_session_operation_lock(id).await;
            anyhow::bail!("session {id} was not found");
        }
        if let Some(existing) = contexts.get(&id) {
            return Ok(existing.clone());
        }
        self.bind_upstream_peer_durability(&session);
        session.was_read.store(true, Ordering::Relaxed);
        contexts.insert(id, session.clone());
        self.start_history_retention_worker(&session);
        Ok(session)
    }

    pub async fn list_sessions(&self) -> Vec<SessionSummary> {
        let loaded = self.loaded_sessions().await;
        let mut summaries = self.sessions.summaries();
        for summary in &mut summaries {
            if let Some(session) = loaded.get(&summary.id) {
                apply_live_session_counts(summary, session_live_counts(session).await);
            }
        }
        summaries
    }

    /// Sessions as the Session screen lists them: a loaded session's counts
    /// and overview come from its live state, and every size from disk.
    pub async fn list_session_listings(&self) -> Vec<crate::session::SessionListing> {
        let loaded = self.loaded_sessions().await;
        let mut listings = self.sessions.listings();
        for listing in &mut listings {
            if let Some(session) = loaded.get(&listing.summary.id) {
                apply_live_session_counts(&mut listing.summary, session_live_counts(session).await);
                listing.overview = session.overview().await;
                listing.tcp_connection_count = session.tcp_capture.connection_count();
            }
        }
        let dirs: Vec<(std::path::PathBuf, bool)> = listings
            .iter()
            .map(|listing| {
                (
                    std::path::PathBuf::from(&listing.summary.storage_path),
                    loaded.contains_key(&listing.summary.id),
                )
            })
            .collect();
        if let Ok(sizes) = tokio::task::spawn_blocking(move || {
            let mut tcp_budget = crate::tcp_capture::SUMMARY_READ_BUDGET;
            dirs.iter()
                .map(|(dir, loaded)| {
                    (
                        crate::session::directory_bytes(dir),
                        if *loaded {
                            None
                        } else {
                            crate::tcp_capture::stored_connection_count(
                                &dir.join("tcp-history"),
                                &mut tcp_budget,
                            )
                        },
                    )
                })
                .collect::<Vec<_>>()
        })
        .await
        {
            for (listing, (bytes, tcp_count)) in listings.iter_mut().zip(sizes) {
                listing.storage_bytes = bytes;
                if !loaded.contains_key(&listing.summary.id) {
                    listing.tcp_connection_count = tcp_count;
                }
            }
        }
        listings
    }

    /// Every session with what it is doing now. Only a loaded session can be
    /// doing anything, and asking one takes a few locks, so the session list
    /// can ask every few seconds, unlike `list_session_listings`.
    pub async fn session_activity(&self) -> Vec<crate::session::SessionActivity> {
        // Reads each profile's record and asks whether its process runs: off
        // the runtime, as the list asks every few seconds.
        let browsers = {
            let data_dir = self.config.data_dir.clone();
            tokio::task::spawn_blocking(move || crate::browser::live_browsers(&data_dir))
                .await
                .unwrap_or_default()
        };
        let browser_ports: Vec<u16> = browsers.iter().map(|browser| browser.proxy_port).collect();
        let main_port = self.get_active_proxy_addr().await.port();
        let loaded = self.loaded_sessions().await;
        let mut activity = self.sessions.activity_rows();
        for row in &mut activity {
            let port = self.session_ports.status(row.id);
            if let Some(session) = loaded.get(&row.id) {
                (row.running, row.held) = session.activity().await;
                if row.active || port.open {
                    row.tcp = session_tcp_listeners(session).await;
                }
                row.capture_paused = !session.runtime.http_capture_enabled().await;
                row.unsaved = session.unsaved_capture();
            }
            let working;
            (working, row.agent_waits) = self.agents.activity(row.id);
            if working {
                row.running.push("agent");
            }
            let browser = browser_sends_to(row.active, &port, main_port, &browser_ports);
            row.browser = browser.is_some();
            let color = browser.and_then(|port| crate::browser::port_color(&browsers, port));
            row.browser_color = color.map(crate::browser::color_css);
            row.browser_color_name = color.and_then(crate::browser::color_name);
            row.proxy_port = port.proxy_port;
            row.proxy_port_open = port.open;
        }
        activity
    }

    // Callers iterate the registry and look up live counts here. Checking
    // registry membership again for every context made this quadratic.
    async fn loaded_sessions(&self) -> HashMap<uuid::Uuid, Arc<SessionContext>> {
        let active = self.session().await;
        let mut loaded = HashMap::from([(active.id(), active)]);
        for contexts in [&self.session_contexts, &self.read_only_session_contexts] {
            for (id, session) in contexts.lock().await.iter() {
                loaded.entry(*id).or_insert_with(|| session.clone());
            }
        }
        loaded
    }

    pub async fn active_session_summary(&self) -> SessionSummary {
        let active_id = self.sessions.active_session_id();
        let session = self.session().await;
        session_summary_with_live_counts(&session, session.id() == active_id).await
    }

    pub async fn create_session(&self, name: Option<String>) -> Result<SessionSummary> {
        self.create_session_as(name, None, None, true).await
    }

    /// Creates a session and leaves the main listener where it is. An agent
    /// that makes a session of its own must not move everyone else's capture.
    pub async fn create_inactive_session(&self, name: Option<String>) -> Result<SessionSummary> {
        self.create_session_as(name, None, None, false).await
    }

    /// Creates a session as the API is asked to: who makes it, the group it
    /// starts in, and whether the main listener moves to it.
    pub async fn create_session_as(
        &self,
        name: Option<String>,
        created_by: Option<String>,
        group: Option<String>,
        activate: bool,
    ) -> Result<SessionSummary> {
        if activate {
            let metadata = self.sessions.create_session_as(name, created_by, group)?;
            return self.activate_session_inner(metadata.id, false, true).await;
        }
        let sessions = self.sessions.clone();
        let metadata = tokio::task::spawn_blocking(move || {
            sessions.create_session_as(name, created_by, group)
        })
        .await
        .context("session create writer panicked")??;
        self.sessions
            .summary(metadata.id)
            .ok_or_else(|| anyhow::anyhow!("session {} was not found", metadata.id))
    }

    /// Renames a group, or ends it with no name, and returns how many
    /// sessions it had.
    pub async fn rename_session_group(&self, from: String, to: Option<String>) -> Result<usize> {
        let sessions = self.sessions.clone();
        let from_match = from.clone();
        let to_update = to.clone();
        let updated = tokio::task::spawn_blocking(move || {
            sessions.rename_session_group(&from, to.as_deref())
        })
        .await
        .context("session group writer panicked")??;
        let normalized_to = to_update
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        let from_trimmed = from_match.trim();
        let active = self.session().await;
        active.rename_group_metadata(from_trimmed, normalized_to.clone());
        for cache in [&self.session_contexts, &self.read_only_session_contexts] {
            let contexts: Vec<_> = cache.lock().await.values().cloned().collect();
            for context in contexts {
                context.rename_group_metadata(from_trimmed, normalized_to.clone());
            }
        }
        Ok(updated)
    }

    /// Puts the session in a group, or takes it out, and returns the group it
    /// is in now. Only the registry keeps a group, so no session is loaded.
    pub async fn set_session_group(
        &self,
        id: uuid::Uuid,
        group: Option<String>,
    ) -> Result<Option<String>> {
        let sessions = self.sessions.clone();
        let metadata =
            tokio::task::spawn_blocking(move || sessions.set_session_group(id, group.as_deref()))
                .await
                .context("session group writer panicked")??;
        let active = self.session().await;
        if active.id() == id {
            active.apply_group_metadata(metadata.group.clone());
        }
        for cache in [&self.session_contexts, &self.read_only_session_contexts] {
            if let Some(context) = cache.lock().await.get(&id).cloned() {
                context.apply_group_metadata(metadata.group.clone());
            }
        }
        Ok(metadata.group)
    }

    /// The session's port as the API reports it: the number it holds, and
    /// the address while the port is open.
    pub fn session_port_status(&self, id: uuid::Uuid) -> crate::session_ports::SessionPortStatus {
        self.session_ports.status(id)
    }

    /// The context an open session port records into, which is the session's
    /// one writable context.
    pub fn session_port_context(&self, id: uuid::Uuid) -> Option<Arc<SessionContext>> {
        self.session_ports.context(id)
    }

    /// The proxy address that records into the session: its own port while
    /// one is open, else the main listener.
    pub async fn proxy_addr_for_session(&self, id: uuid::Uuid) -> SocketAddr {
        match self.session_ports.addr(id) {
            Some(addr) => addr,
            None => self.get_active_proxy_addr().await,
        }
    }

    /// Opens the session's own proxy port, or returns it when it is open.
    pub async fn open_session_port(
        &self,
        id: uuid::Uuid,
    ) -> Result<crate::session_ports::SessionPortStatus> {
        Ok(self.open_session_port_as(id).await?.0)
    }

    /// `open_session_port`, and which opening this call made when it was the
    /// one that opened the port. A caller that opens the port for something
    /// that then falls through closes it with that
    /// (`close_session_port_opened_as`).
    pub(crate) async fn open_session_port_as(
        &self,
        id: uuid::Uuid,
    ) -> Result<(crate::session_ports::SessionPortStatus, Option<u64>)> {
        use crate::session_ports::{bind_announced, loopback, refused, MAX_OPEN};
        // Loaded before any lock is taken: activation, shutdown and the
        // desktop's quit all wait on the activation lock, and a load can take
        // seconds.
        let session = self.session_context_for_id(id).await?;
        let _activation_guard = self.session_activation_lock.lock().await;
        let operation_lock = self.session_operation_lock(id).await;
        let _operation_guard = operation_lock.lock().await;
        if !self.sessions.contains_session(id) {
            anyhow::bail!("session {id} was not found");
        }
        if self.tcp_shutdown.load(Ordering::Acquire) {
            return Err(refused("Sniper is shutting down"));
        }
        if self.session_ports.is_open(id) {
            self.session_ports.share(id);
            return Ok((self.session_ports.status(id), None));
        }
        let main = self.get_active_proxy_addr().await;
        // One feed for each session: the session the main listener records
        // into has that listener, and a switch never touches a session port.
        if self.sessions.active_session_id() == id
            || self.active_session_for_read().await.id() == id
        {
            return Err(refused(format!(
                "the proxy on {main} records into this session already; a session port is for a session it does not record into"
            )));
        }
        // The port must hold the session's one writable context. If it was
        // replaced since the load above, holding this one would make a second.
        if !self.is_current_session_context(&session).await {
            return Err(refused(
                "the session was reloaded while its port was opening; try again",
            ));
        }
        if self.session_ports.open_count() >= MAX_OPEN {
            return Err(refused(format!(
                "{MAX_OPEN} session ports are open, which is the most; close one first"
            )));
        }
        let numbers = self.session_ports.numbers()?;
        // Each bind is announced to the guards first, and the announcement is
        // kept until the port is in the registry.
        let (listener, announced, port) = match numbers.of(id) {
            // A client set to this number gains nothing from another one, so
            // the session is not given a second.
            Some(port) => match bind_announced(&self.own_listeners, loopback(port)).await {
                Ok((listener, announced)) => (listener, announced, port),
                Err(error) => {
                    return Err(refused(format!(
                        "port {port}, which this session keeps, did not open ({error}); free it and try again"
                    )))
                }
            },
            None => {
                let avoid = [
                    main.port(),
                    self.get_active_ui_addr().await.port(),
                    self.startup.snapshot().await.proxy_port,
                ];
                let mut bound = None;
                // ponytail: gives up after 64 taken numbers in a row.
                for port in numbers
                    .candidates(self.session_ports.first_port())
                    .filter(|port| !avoid.contains(port))
                    .take(64)
                {
                    match bind_announced(&self.own_listeners, loopback(port)).await {
                        Ok((listener, announced)) => {
                            bound = Some((listener, announced, port));
                            break;
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {}
                        Err(error) => {
                            return Err(anyhow::Error::new(error)
                                .context(format!("failed to open a session port on {port}")))
                        }
                    }
                }
                let Some((listener, announced, port)) = bound else {
                    return Err(refused(
                        "the next 64 port numbers are all in use; free one and try again",
                    ));
                };
                // Saved before anything is accepted, so no request arrives on
                // a number that a restart would give to another session.
                self.session_ports.give(id, port).await?;
                (listener, announced, port)
            }
        };
        let addr = listener.local_addr().unwrap_or_else(|_| loopback(port));
        // A tunnel on this port that is neither TLS nor HTTP is relayed
        // through the session's TCP capture.
        self.arm_tcp_capture(&session).await;
        let opening = self.start_session_port(session.clone(), listener, addr);
        drop(announced);
        // The session receives now, so the listeners it kept on run again,
        // as the default session's do when Sniper starts.
        session.tcp_capture.start_saved().await;
        tracing::info!(session_id = %id, %addr, "session port opened");
        Ok((self.session_ports.status(id), Some(opening)))
    }

    /// Starts serving a bound session port and enters it in the registry.
    /// The caller holds `session_activation_lock`.
    fn start_session_port(
        &self,
        session: Arc<SessionContext>,
        listener: tokio::net::TcpListener,
        addr: SocketAddr,
    ) -> u64 {
        let state = Arc::new(self.clone());
        let served = session.clone();
        let accept = tokio::spawn(async move {
            if let Err(error) = crate::proxy::serve_session_port(listener, state, served).await {
                tracing::error!(?error, %addr, "session port stopped");
            }
        });
        self.session_ports.register(session, addr, accept)
    }

    /// Stops every proxy listener from accepting: each session port, then
    /// the main listener. A shutdown calls this before it drains what they
    /// carried, and `resume_after_cancelled_shutdown` undoes it.
    pub async fn stop_proxy_listeners(&self) {
        {
            let _activation_guard = self.session_activation_lock.lock().await;
            self.session_ports.suspend_all().await;
        }
        self.abort_proxy_task().await;
    }

    /// For a shutdown, the sessions the main listener does not record into.
    /// Saves the small components of each one a port fed until the shutdown
    /// stopped it, and tells the registry what every loaded one holds. Their
    /// traffic is in the journals already, and a full save of each would hold
    /// the desktop's event loop for all of them. Only one that its journals
    /// would not bring back gets it, or one with trimmed traffic in its files.
    pub async fn persist_other_loaded_sessions(&self) -> Result<()> {
        let mut failures = Vec::new();
        let fed = self.session_ports.suspended_sessions();
        // A session the API wrote to has no port: a window showed it, and a
        // Replay was sent or a rule added there.
        let mut sessions = fed.clone();
        for session in self.session_contexts.lock().await.values() {
            if !sessions.iter().any(|known| known.id() == session.id()) {
                sessions.push(session.clone());
            }
        }
        let default = self.sessions.active_session_id();
        for (index, session) in sessions.into_iter().enumerate() {
            // The default session was saved in full just before.
            if session.id() == default || !self.sessions.contains_session(session.id()) {
                continue;
            }
            // Rows whose sync failed after they were acknowledged are known to
            // the store alone, and those of the last moment only once it is
            // settled. A journal that cannot be written loses nothing by itself.
            let _ = session.store.settle_journal().await;
            let needed =
                session.store.late_sync_failed() || session.journals_stop_the_next_load().await;
            if needed || session.store.retention_compaction_pending() {
                match self.persist_session_context(&session).await {
                    Ok(_) => continue,
                    Err(error) if needed => {
                        failures.push(format!("{}: {error:#}", session.id()));
                        continue;
                    }
                    // The next load trims the files too, so this stops no quit.
                    Err(error) => tracing::warn!(
                        ?error,
                        session_id = %session.id(),
                        "trimmed traffic stays in the files of a session"
                    ),
                }
            }
            // A port's work changes the small components with no save, and
            // the exit does not wait for a save that is still queued. What
            // else the API changed was saved as it changed.
            if index < fed.len() || session.state_persist_pending() {
                if let Err(error) = session.persist_state_only().await {
                    failures.push(format!("{}: {error:#}", session.id()));
                    continue;
                }
            }
            if let Err(error) = self.register_live_counts(&session).await {
                failures.push(format!("{}: {error:#}", session.id()));
            }
        }
        anyhow::ensure!(
            failures.is_empty(),
            "failed to save {} session(s) beside the one the proxy records into: {}",
            failures.len(),
            failures.join("; ")
        );
        Ok(())
    }

    /// Saves a session that stops receiving. Its journals have the traffic, so
    /// the files with it are written again only where they lack some.
    pub(crate) async fn persist_what_journals_lack(
        &self,
        session: &Arc<SessionContext>,
    ) -> Result<()> {
        if session.persist_since_full_save().await.is_err() {
            return self.persist_session_context(session).await.map(drop);
        }
        self.register_live_counts(session).await
    }

    /// Tells the registry how much a session holds before its context goes.
    /// Otherwise only a full save does, and the session list would show the
    /// counts of the last one until the session is loaded again.
    async fn register_live_counts(&self, session: &Arc<SessionContext>) -> Result<()> {
        let journals = {
            // Whatever a journal has by now is in memory too, and no save is
            // about to empty it. What comes later makes the next start count.
            let _persist_guard = session.owned_persist_guard().await;
            session.journal_replay_bytes()
        };
        let counts = session_live_counts(session).await;
        let overview = session.overview().await;
        let refresh = move |metadata: &mut crate::session::SessionMetadata| {
            metadata.request_count = counts.request_count;
            metadata.websocket_count = counts.websocket_count;
            metadata.event_count = counts.event_count;
            metadata.fuzzer_count = counts.fuzzer_count;
            metadata.rule_count = counts.rule_count;
            metadata.overview = overview;
            metadata.counted_journals = (journals > 0).then_some(journals);
        };
        // A setting that is changed later registers what the context says.
        session.refresh_metadata(refresh.clone());
        let sessions = self.sessions.clone();
        let id = session.id();
        tokio::task::spawn_blocking(move || sessions.refresh_metadata(id, refresh)).await?
    }

    /// Whether only the cache and the caller hold a session. Traffic, a port,
    /// a job, a window that shows it and a queued save each hold its context,
    /// or a part of it.
    fn session_is_unused(&self, session: &Arc<SessionContext>) -> bool {
        let id = session.id();
        Arc::strong_count(session) == 2
            && !session.parts_in_use()
            // Not in the session's files.
            && !session.tcp_capture.policy_is_set()
            && !crate::proxy::session_has_active_proxy_work(id)
            && !crate::proxy::session_has_pending_persist(id)
            // Memory has what a failed save could not write.
            && !self.retention_persistence_is_uncertain(id)
            && !self.workspace_retention_is_uncertain(id)
    }

    /// Saves a session that no longer receives and drops it from memory, where
    /// it holds all its records. One that was used since the last call stays.
    /// Says whether it is dropped.
    async fn drop_unused_session(&self, id: uuid::Uuid) -> bool {
        // Nothing loads, activates or deletes the session meanwhile, and no
        // port opens for it.
        let operation_lock = self.session_operation_lock(id).await;
        let _operation_guard = operation_lock.lock().await;
        let Some(session) = self.session_contexts.lock().await.get(&id).cloned() else {
            return false;
        };
        if session.was_read.swap(false, Ordering::Relaxed) || !self.session_is_unused(&session) {
            return false;
        }
        let saved: Result<()> = async {
            // What "Keep newest" trimmed waits for a full save, and no traffic
            // comes that would ask for one.
            if session.store.retention_compaction_pending()
                || session.journals_stop_the_next_load().await
            {
                self.persist_session_context(&session).await?;
            }
            let _mutation_guard = session.mutation_guard().await;
            session.tcp_capture.stop().await?;
            // A journal's writer must be done with the file before the session
            // is loaded again.
            session.settle_journals().await?;
            session.persist_state_only().await?;
            self.register_live_counts(&session).await
        }
        .await;
        if let Err(error) = saved {
            tracing::warn!(?error, session_id = %id, "an unused session stays in memory: it could not be saved");
            return false;
        }
        let mut contexts = self.session_contexts.lock().await;
        if session.was_read.load(Ordering::Relaxed) || !self.session_is_unused(&session) {
            return false;
        }
        contexts.remove(&id);
        drop(contexts);
        // Its cleanup worker sees that the session is gone, and ends.
        session.store.notify_retention_work();
        // Freeing every record of a large session takes a while.
        let _ = tokio::task::spawn_blocking(move || drop(session)).await;
        true
    }

    /// Brings back what a shutdown stopped when the shutdown does not go
    /// through: the main listener, the TCP relay and the session ports.
    /// Sniper then carries on, and must carry on as it was.
    pub async fn resume_after_cancelled_shutdown(&self) {
        // Obey global lock order (`proxy_rebind_lock` -> `session_activation_lock`)
        // so a concurrent `update_startup_settings` / `rebind_proxy_locked` cannot
        // ABBA-deadlock with cancelled-shutdown recovery. Restore the main proxy
        // listener before acquiring `session_activation_lock` (because
        // `rebind_proxy_locked` may acquire `session_activation_lock` if the
        // address changed), then hold `session_activation_lock` across clearing
        // `tcp_shutdown` and draining `suspended` so a concurrent open/close
        // cannot race in between and cause a double-bind or ghost-reopen.
        let _rebind_guard = self.proxy_rebind_lock.lock().await;
        let state = Arc::new(self.clone());
        // The accept task is gone once the shutdown got as far as stopping
        // it, whatever the status still says.
        if self.proxy_task.read().await.is_none() {
            self.set_proxy_online(false);
            let proxy_addr = self.get_active_proxy_addr().await;
            match crate::proxy::rebind_proxy_locked(state, proxy_addr).await {
                Ok(()) => {
                    tracing::warn!(
                        %proxy_addr,
                        "restored proxy listener after a cancelled shutdown"
                    );
                }
                Err(error) => {
                    self.set_proxy_online(false);
                    let ui_addr = self.get_active_ui_addr().await;
                    if let Err(persist_error) = crate::runtime_state::persist_runtime_state(
                        &self.config.data_dir,
                        &crate::runtime_state::RuntimeStateSnapshot::with_proxy_status_and_instance(
                            proxy_addr,
                            ui_addr,
                            false,
                            self.runtime_instance_id,
                        ),
                    ) {
                        tracing::warn!(
                            ?persist_error,
                            "failed to persist offline runtime state after a cancelled shutdown"
                        );
                    }
                    tracing::warn!(
                        %error,
                        %proxy_addr,
                        "failed to restore proxy listener after a cancelled shutdown"
                    );
                }
            }
        }
        let _activation_guard = self.session_activation_lock.lock().await;
        self.cancel_tcp_shutdown();
        if !self.tcp_shutdown.load(Ordering::Acquire) {
            let active = self.session().await;
            self.arm_tcp_capture(&active).await;
            active.tcp_capture.start_saved().await;
        }
        // If shutdown failed in `stop_background_jobs()` before proxy listeners
        // were suspended, open session ports still hold their proxy sockets
        // while their TCP/UDP capture listeners were stopped; restart them too.
        for session in self.session_ports.open_sessions() {
            let id = session.id();
            if !self.sessions.contains_session(id)
                || self.sessions.active_session_id() == id
                || !self.is_current_session_context(&session).await
            {
                continue;
            }
            self.arm_tcp_capture(&session).await;
            session.tcp_capture.start_saved().await;
        }
        for (session, addr) in self.session_ports.take_suspended() {
            let id = session.id();
            // Deleted, reloaded, reopened, or made the default while its port
            // was stopped: then the port stays closed (or keeps its new open).
            if !self.sessions.contains_session(id)
                || self.sessions.active_session_id() == id
                || self.session_ports.is_open(id)
                || !self.is_current_session_context(&session).await
            {
                continue;
            }
            match crate::session_ports::bind_announced(&self.own_listeners, addr).await {
                Ok((listener, announced)) => {
                    let _ = self.start_session_port(session.clone(), listener, addr);
                    drop(announced);
                    // The shutdown stopped its relay too.
                    session.tcp_capture.start_saved().await;
                }
                Err(error) => {
                    tracing::warn!(%error, session_id = %id, %addr, "session port did not reopen");
                    self.log_warn(
                        "runtime",
                        "Session port did not reopen",
                        format!(
                            "Port {} of session {} did not open again after the shutdown was cancelled ({error}). Open it again from the session.",
                            addr.port(),
                            self.session_named(id)
                        ),
                    )
                    .await;
                }
            }
        }
    }

    /// Closes the session's port. The number stays the session's.
    pub async fn close_session_port(
        &self,
        id: uuid::Uuid,
    ) -> Result<crate::session_ports::SessionPortStatus> {
        if !self.sessions.contains_session(id) {
            anyhow::bail!("session {id} was not found");
        }
        let state = self.clone();
        // A close that has begun is finished even when its caller goes away.
        // The API drops a request's future when the client disconnects, and a
        // port left half closed would be closed in the registry and still
        // serve the connections it had.
        tokio::spawn(async move { state.finish_closing_session_port(id, None).await })
            .await
            .context("session port close task failed")?
    }

    /// Closes the port for the caller that opened it and has no use for it
    /// after all, as a browser launch does when its browser does not start.
    /// The port stays open when someone else asked for it since, or when it
    /// is a later opening: that caller's connections must not be cut.
    pub(crate) async fn close_session_port_opened_as(
        &self,
        id: uuid::Uuid,
        opening: u64,
    ) -> Result<crate::session_ports::SessionPortStatus> {
        let state = self.clone();
        tokio::spawn(async move { state.finish_closing_session_port(id, Some(opening)).await })
            .await
            .context("session port close task failed")?
    }

    async fn finish_closing_session_port(
        &self,
        id: uuid::Uuid,
        opening: Option<u64>,
    ) -> Result<crate::session_ports::SessionPortStatus> {
        let activation_guard = self.session_activation_lock.lock().await;
        // A delete or a switch that follows waits here until the port is
        // fully closed.
        let operation_lock = self.session_operation_lock(id).await;
        let _operation_guard = operation_lock.lock().await;
        // Asked under the lock a port opens under, so the answer holds.
        if opening.is_some_and(|opening| !self.session_ports.opened_alone(id, opening)) {
            return Ok(self.session_ports.status(id));
        }
        let Some(session) = self.session_ports.context(id) else {
            // An explicit close while ports are suspended must also drop any
            // pending resume entry so cancelling shutdown cannot reopen it.
            self.session_ports.clear_suspended(id);
            return Ok(self.session_ports.status(id));
        };
        let addr = self.session_ports.unregister(id).await;
        // The registry is settled. What is left concerns this session alone,
        // and can take seconds, so nothing else waits for it.
        drop(activation_guard);
        // Nothing reaches the session now, so its relay stops with the port.
        // No listener is turned off: they run again when it receives again.
        let stopped = session.tcp_capture.stop().await;
        let mut ended = crate::proxy::end_session_port_work(self, &session)
            .await
            .and(stopped.map_err(anyhow::Error::from));
        if ended.is_ok() {
            // What the port logged is in memory alone, and a quit saves only a
            // session whose port is open.
            ended = self.persist_what_journals_lack(&session).await;
        }
        tracing::info!(session_id = %id, ?addr, "session port closed");
        // The port is closed, which is what was asked, so a save that failed
        // is not answered as a failed close. It stays pending, a delete says
        // so, and the session's event log has why.
        if let Err(error) = ended {
            tracing::warn!(?error, session_id = %id, "session port closed, but its session was not saved");
            session
                .event_log
                .push(
                    crate::event_log::EventLevel::Warn,
                    "runtime",
                    "Session port closed, session not saved",
                    format!("The port is closed. Saving the session failed and is still pending: {error:#}"),
                )
                .await;
        }
        Ok(self.session_ports.status(id))
    }

    /// Held by a rebind of the main listener, so that the session it records
    /// into does not change, and no session port opens, while the rebind
    /// closes and drains what that listener carried.
    pub(crate) async fn hold_session_activation(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.session_activation_lock.clone().lock_owned().await
    }

    pub async fn rename_session(&self, id: uuid::Uuid, name: String) -> Result<SessionSummary> {
        let state = self.clone();
        // Once disk persistence starts, a disconnected requester must not cancel
        // the cache update or release the session locks before the write finishes.
        tokio::spawn(async move {
            if !state.sessions.contains_session(id) {
                anyhow::bail!("session {id} was not found");
            }
            let operation_lock = state.session_operation_lock(id).await;
            let operation_guard = operation_lock.lock().await;
            if !state.sessions.contains_session(id) {
                drop(operation_guard);
                state.remove_session_operation_lock(id).await;
                anyhow::bail!("session {id} was not found");
            }

            let mut contexts = Vec::new();
            let active = state.session().await;
            if active.id() == id {
                contexts.push(active);
            }
            for cache in [&state.session_contexts, &state.read_only_session_contexts] {
                if let Some(context) = cache.lock().await.get(&id).cloned() {
                    if !contexts
                        .iter()
                        .any(|current| Arc::ptr_eq(current, &context))
                    {
                        contexts.push(context);
                    }
                }
            }
            let mut mutation_guards = Vec::with_capacity(contexts.len());
            for context in &contexts {
                mutation_guards.push(context.mutation_guard().await);
            }

            let sessions = state.sessions.clone();
            let renamed_contexts = contexts.clone();
            tokio::task::spawn_blocking(move || -> Result<()> {
                let commit = sessions.rename_session_with_commit_status(id, &name)?;
                for context in renamed_contexts {
                    context.apply_renamed_metadata(&commit.metadata);
                }
                match commit.finalization_error {
                    Some(error) => Err(error),
                    None => Ok(()),
                }
            })
            .await
            .context("session rename writer panicked")??;

            let mut summary = state
                .sessions
                .summary(id)
                .ok_or_else(|| anyhow::anyhow!("session {id} was not found"))?;
            if let Some(context) = contexts.first() {
                apply_live_session_counts(&mut summary, session_live_counts(context).await);
            }
            Ok(summary)
        })
        .await
        .context("session rename task failed")?
    }

    pub async fn activate_session(&self, id: uuid::Uuid) -> Result<SessionSummary> {
        self.activate_session_with_options(id, false).await
    }

    /// `force` cuts in-flight proxy connections instead of refusing the switch.
    /// Needed because a streamed response — a server-sent event stream, a long
    /// poll, a download — holds its session for as long as it stays open, and a
    /// browser pointed at the proxy keeps one open indefinitely.
    pub async fn activate_session_with_options(
        &self,
        id: uuid::Uuid,
        force: bool,
    ) -> Result<SessionSummary> {
        self.activate_session_inner(id, force, false).await
    }

    async fn activate_session_inner(
        &self,
        id: uuid::Uuid,
        force: bool,
        newly_created: bool,
    ) -> Result<SessionSummary> {
        let prepared = async {
            let _activation_guard = self.session_activation_lock.clone().lock_owned().await;
            if !self.sessions.contains_session(id) {
                anyhow::bail!("session {id} was not found");
            }
            // One feed for each session. A port opens under this lock, so
            // what follows never has a session port's work to wait for or cut.
            if let Some(port) = self.session_ports.addr(id) {
                return Err(crate::session_ports::refused(format!(
                    "this session records from its own port {port}; close that port before the proxy records into it"
                )));
            }
            // The journals have the traffic of the session that is left, so a move
            // saves its small components alone, under the lock. Agents that share
            // the proxy move it every few seconds, and a full save for each wrote
            // hundreds of megabytes. One that is needed all the same goes first:
            // whatever asks for the active session waits while it is locked, each
            // request to the main port too, and a large session takes seconds.
            // Ahead of the operation locks, which a read of the next session takes,
            // and of the wait for proxy work: a request that came during the save
            // would refuse the switch.
            let current = self.session().await;
            if current.id() != id && current.needs_full_save().await {
                self.persist_session_context(&current).await?;
            }
            let mut first_look = None;
            let mut closing = None;
            let (operation_guard, _current_operation_guard, gate) = loop {
                let operation_lock = self.session_operation_lock(id).await;
                let operation_guard = operation_lock.lock_owned().await;
                if !self.sessions.contains_session(id) {
                    drop(operation_guard);
                    self.remove_session_operation_lock(id).await;
                    anyhow::bail!("session {id} was not found");
                }
                let current_id = self.sessions.active_session_id();
                let current_operation_guard = if current_id != id {
                    Some(
                        self.session_operation_lock(current_id)
                            .await
                            .lock_owned()
                            .await,
                    )
                } else {
                    None
                };
                // Its files are read ahead of the lock as well. Not for a session with
                // work and no context: that one is refused below.
                if !crate::proxy::session_has_active_proxy_work(id) {
                    self.session_context_for_id_operation_locked(id).await?;
                }
                // Only the session the main listener leaves is asked: its capture
                // stops being recorded there, so all of its work has to end. The
                // session it moves to has only work the API started in it, such
                // as a Replay or a Fuzzer attack from a window that shows it. That
                // work goes on in the same context, so it is neither waited for
                // nor cut.
                //
                // From here a new request to the main port waits, and is recorded in
                // the next session. Without that a client that sends one after
                // another always had one under way.
                let gate = self.main_listener_gate.clone().write_owned().await;
                let first_look = *first_look.get_or_insert_with(Instant::now);
                let limit = if force {
                    SESSION_SWITCH_FORCE_LIMIT
                } else {
                    SESSION_SWITCH_DRAIN_TIMEOUT
                };
                if current_id == id
                    || self
                        .left_session_is_quiet(current_id, force, first_look, &mut closing)
                        .await
                    || first_look.elapsed() >= limit
                {
                    break (operation_guard, current_operation_guard, gate);
                }
                // What is left takes longer. Whoever waits for one of the locks goes
                // on meanwhile, and the main listener records where it did.
                drop((gate, current_operation_guard, operation_guard));
                if let Some(closing) = closing.take() {
                    let _ = closing.await;
                }
                tokio::time::sleep(SESSION_SWITCH_PAUSE).await;
            };
            let current = self.active_session_for_read().await;
            let current_id = current.id();
            let session = if current_id != id {
                if crate::proxy::session_has_active_proxy_work(current_id) {
                    let busy = Some(crate::proxy::describe_session_proxy_work(current_id))
                        .filter(|description| !description.is_empty())
                        .unwrap_or_else(|| "proxy work".to_string());
                    anyhow::bail!(
                        "cannot switch sessions while proxy activity is still running ({busy})"
                    );
                }
                if current.full_save_under_way() {
                    // It began since the wait above, and has all but what came
                    // during it. Nothing that asks for the active session is to
                    // wait for the end of it.
                    current.schedule_state_persist();
                } else {
                    self.persist_what_journals_lack(&current).await?;
                }
                {
                    let mut contexts = self.session_contexts.lock().await;
                    current.was_read.store(true, Ordering::Relaxed);
                    contexts.insert(current_id, current.clone());
                }
                self.read_only_session_contexts
                    .lock()
                    .await
                    .remove(&current_id);
                self.read_only_session_contexts.lock().await.remove(&id);
                let cached = {
                    let contexts = self.session_contexts.lock().await;
                    contexts.get(&id).cloned()
                };
                if let Some(session) = cached {
                    session
                } else {
                    // Work in a session runs in its context, which is
                    // cached from then on. Should it ever not be, loading
                    // one here would put a second writable context on the
                    // session's directory.
                    if crate::proxy::session_has_active_proxy_work(id) {
                        anyhow::bail!(
                            "cannot record into a session that has work in flight and no loaded context ({})",
                            crate::proxy::describe_session_proxy_work(id)
                        );
                    }
                    let (session, _loading) = self.load_session_files(id, false).await?;
                    // Bound here and not only once the switch is
                    // committed: it stays cached when that fails.
                    self.bind_upstream_peer_durability(&session);
                    let mut contexts = self.session_contexts.lock().await;
                    contexts.insert(id, session.clone());
                    session
                }
            } else {
                current.clone()
            };
            Ok::<_, anyhow::Error>((
                _activation_guard,
                operation_guard,
                _current_operation_guard,
                gate,
                self.active_session.clone().write_owned().await,
                current,
                session,
            ))
        }
        .await;
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                if newly_created {
                    self.cleanup_failed_session_activation(id).await;
                }
                return Err(error);
            }
        };
        let state = self.clone();
        // Preparation waits remain cancellable. After dispatch, the same owner
        // must reconcile visible activation and any proven-before cleanup.
        let outcome = tokio::spawn(async move {
            let outcome = {
                let (
                    _activation_guard,
                    _operation_guard,
                    _current_operation_guard,
                    _gate,
                    mut active_session,
                    current,
                    session,
                ) = prepared;
                let sessions = state.sessions.clone();
                match tokio::task::spawn_blocking(move || {
                    sessions.activate_session_with_commit_status(id)
                })
                .await
                {
                    Ok(Ok(commit)) => {
                        session.replace_metadata(commit.metadata.clone());
                        let current_id = current.id();
                        let mut finalization_error = commit.finalization_error;
                        if current_id != id {
                            // Only stop after activation committed, inside its
                            // cancellation-independent owner, not during preflight.
                            if let Err(error) = current.tcp_capture.stop().await {
                                // Activation already committed. Keep both contexts
                                // owned, reconcile the active pointer, and report
                                // the unsaved old captures rather than hiding them.
                                finalization_error = Some(match finalization_error {
                                    Some(previous) => anyhow::Error::new(error).context(previous),
                                    None => error.into(),
                                });
                            }
                            let dropped_requests = current.intercepts.drop_all().await;
                            let dropped_responses = current.response_intercepts.drop_all().await;
                            if dropped_requests > 0 || dropped_responses > 0 {
                                tracing::info!(
                                    session_id = %current_id,
                                    dropped_requests,
                                    dropped_responses,
                                    "dropped pending intercepts before switching sessions"
                                );
                            }
                            state.bind_upstream_peer_durability(&session);
                            *active_session = session.clone();
                        }
                        state.start_history_retention_worker(&session);
                        // The old session's listeners stopped above; this one's
                        // saved listeners take over.
                        if !state.tcp_shutdown.load(Ordering::Acquire) {
                            state.arm_tcp_capture(&session).await;
                            session.tcp_capture.start_saved().await;
                        }
                        SessionActivationOutcome::Replaced {
                            summary: session
                                .summary(commit.metadata.id == state.sessions.active_session_id()),
                            finalization_error,
                        }
                    }
                    Ok(Err(error)) => {
                        SessionActivationOutcome::BeforeActivationReplacement { error }
                    }
                    Err(error) => SessionActivationOutcome::Uncertain {
                        error: anyhow::Error::new(error)
                            .context("session activation writer panicked"),
                    },
                }
            };
            // Activation owns both session-operation guards. Release them before
            // deletion reacquires the new session's guard and mutation lock.
            if newly_created
                && matches!(
                    &outcome,
                    SessionActivationOutcome::BeforeActivationReplacement { .. }
                )
            {
                state.cleanup_failed_session_activation(id).await;
            }
            outcome
        })
        .await
        .unwrap_or_else(|error| SessionActivationOutcome::Uncertain {
            error: anyhow::Error::new(error).context("session activation task failed"),
        });
        match outcome {
            SessionActivationOutcome::Replaced {
                summary,
                finalization_error: None,
            } => Ok(summary),
            SessionActivationOutcome::Replaced {
                finalization_error: Some(error),
                ..
            }
            | SessionActivationOutcome::BeforeActivationReplacement { error }
            | SessionActivationOutcome::Uncertain { error } => Err(error),
        }
    }

    /// Waits up to `SESSION_SWITCH_HOLD` for the session that a switch leaves to
    /// have no work, and says whether it has none. The caller holds the gate, so
    /// nothing new comes from the main listener. `closing` gets a close of relays
    /// that takes longer.
    async fn left_session_is_quiet(
        &self,
        session_id: uuid::Uuid,
        force: bool,
        first_look: Instant,
        closing: &mut Option<tokio::task::JoinHandle<()>>,
    ) -> bool {
        use crate::proxy;
        let until = Instant::now() + SESSION_SWITCH_HOLD;
        let overdue = force && first_look.elapsed() >= SESSION_SWITCH_FORCE_TIMEOUT;
        if overdue {
            proxy::signal_streamed_response_pumps(session_id);
        }
        loop {
            let has_work = proxy::session_has_active_proxy_work(session_id);
            if !has_work && !(force && proxy::session_has_live_websocket_relays(session_id)) {
                return true;
            }
            if force {
                // Relays, and tunnels between requests, end only when they are cut.
                // What waits for an answer gets its time first, and then keeps a row
                // with no answer. A stream stores what came of it before that.
                if proxy::session_only_has_carriers(session_id)
                    || overdue && !proxy::session_has_streamed_responses(session_id)
                    || first_look.elapsed() >= SESSION_SWITCH_FORCE_TIMEOUT * 2
                {
                    let cut = closing.get_or_insert_with(|| self.cut_session_carriers(session_id));
                    let left = until.saturating_duration_since(Instant::now());
                    if tokio::time::timeout(left, cut).await.is_ok() {
                        *closing = None;
                    }
                }
                if overdue {
                    let cut = proxy::abort_session_capture_tasks(
                        session_id,
                        SESSION_SWITCH_CAPTURE_LIMIT,
                    );
                    if cut > 0 {
                        tracing::warn!(
                            %session_id,
                            cut,
                            "cut tasks that took too long to store or scan an exchange for a forced session switch"
                        );
                    }
                }
            } else if proxy::session_only_has_idle_tunnels(session_id) {
                // A browser keeps an idle HTTPS tunnel open between requests. That
                // carries nothing: a request inside one registers its own work and
                // would still be holding the session here. So close them rather
                // than making the user confirm on every single switch. The client
                // reconnects.
                let closed = proxy::abort_session_idle_tunnels(session_id);
                if closed > 0 {
                    tracing::info!(
                        %session_id,
                        closed,
                        "closed idle HTTPS tunnels to switch sessions"
                    );
                }
            } else if has_work && proxy::session_only_has_carriers(session_id) {
                // A relay lasts longer than anybody should wait here.
                return false;
            }
            if Instant::now() >= until {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Cuts the relays and tunnels of a session for a forced switch, with the
    /// requests that wait for an answer in them. In a task of its own: this part
    /// of a switch is dropped when its caller goes away, and a relay that was
    /// closed half way stays registered.
    fn cut_session_carriers(&self, session_id: uuid::Uuid) -> tokio::task::JoinHandle<()> {
        let state = self.clone();
        tokio::spawn(async move {
            // Relays first, through their own handles: one cut with its outer
            // task stays registered and refuses every later delete of the session.
            let closed = crate::proxy::close_session_websocket_relays(
                &state,
                session_id,
                "A forced session switch closed the live WebSocket relay.",
            )
            .await;
            if let Err(error) = closed {
                tracing::warn!(
                    ?error,
                    %session_id,
                    "failed to save WebSocket relays closed for a forced session switch"
                );
            }
            let aborted = crate::proxy::abort_session_carriers(session_id);
            if aborted > 0 {
                tracing::warn!(
                    %session_id,
                    aborted,
                    "cut long-running proxy tasks for a forced session switch"
                );
            }
        })
    }

    async fn cleanup_failed_session_activation(&self, id: uuid::Uuid) {
        if let Err(cleanup_error) = self.delete_session(id).await {
            tracing::warn!(
                ?cleanup_error,
                session_id = %id,
                "failed to remove session created before activation failure"
            );
        }
    }

    pub async fn delete_session(&self, id: uuid::Uuid) -> Result<()> {
        if !self.sessions.contains_session(id) {
            anyhow::bail!("session {id} was not found");
        }
        let operation_lock = self.session_operation_lock(id).await;
        let operation_guard = operation_lock.lock_owned().await;
        if !self.sessions.contains_session(id) {
            drop(operation_guard);
            self.remove_session_operation_lock(id).await;
            anyhow::bail!("session {id} was not found");
        }
        // A load its caller left can still be running: it makes the session's
        // directory when that is not there, and would put a deleted one back.
        drop(self.session_load_lock(id).lock_owned().await);
        // Refuse deleting the active session before tearing down its background
        // workers (Fuzzer, TCP/UDP capture listeners, Template Scan, Recon).
        if self.sessions.active_session_id() == id
            || self.active_session_for_read().await.id() == id
        {
            anyhow::bail!("cannot delete the active session");
        }
        // Before anything is stopped: closing the port here would leave it
        // closed when a later check refuses the delete. A port opens under
        // this session's operation lock, so none opens from here on.
        if let Some(port) = self.session_ports.addr(id) {
            return Err(crate::session_ports::refused(format!(
                "this session's port {port} is open; close its port first"
            )));
        }
        if crate::proxy::session_has_live_websocket_relays(id) {
            anyhow::bail!("cannot delete a session while live captures are active");
        }
        let cached_session = {
            let contexts = self.session_contexts.lock().await;
            contexts.get(&id).cloned()
        };
        // Other work refuses the delete, before anything is stopped for it.
        if crate::proxy::session_has_work_where(id, |reason| {
            reason != crate::proxy::PROXY_WORK_CAPTURE_TASK
        }) {
            anyhow::bail!("cannot delete a session while proxy activity is still running");
        }
        // The Fuzzer and Check access store every exchange, each with a brief
        // tracked scan, so they end before the session is checked for proxy work.
        if let Some(session) = cached_session.as_ref() {
            let attacked = session.fuzzer.stop(None).await;
            if session.access.stop(None).await || attacked {
                crate::proxy::wait_for_session_proxy_work_to_finish(
                    id,
                    std::time::Duration::from_secs(2),
                )
                .await;
            }
        }
        if crate::proxy::session_has_active_proxy_work(id) {
            anyhow::bail!("cannot delete a session while proxy activity is still running");
        }
        if crate::proxy::session_has_pending_persist(id) {
            anyhow::bail!("cannot delete a session while capture persistence is pending");
        }
        // A TCP replay sent from a window that shows the session can still be
        // waiting for its target. It ends before the storage goes, where its
        // record would otherwise be written. What it could not save goes with
        // the session.
        if let Some(session) = cached_session.as_ref() {
            let _ = session.tcp_capture.stop().await;
        }
        // Before the mutation guard: a scan storing a match persists the
        // session, which takes it.
        if let Some(session) = cached_session.as_ref() {
            session.template_scans.stop(None).await;
        }
        let mutation_guard = match cached_session.as_ref() {
            Some(session) => Some(session.owned_mutation_guard().await),
            None => None,
        };
        if let Some(session) = cached_session.as_ref() {
            session.recon.stop(None).await;
        }
        // A canceled full-save waiter may have released its mutation guard while
        // its blocking writer still owns persistence. Drain it before quarantine.
        let persist_guard = match cached_session.as_ref() {
            Some(session) => Some(session.owned_persist_guard().await),
            None => None,
        };
        let state = self.clone();
        // Waiting for either guard remains cancellable. Once persistence starts,
        // finish cache teardown before releasing them even if the caller leaves.
        tokio::spawn(async move {
            let _operation_guard = operation_guard;
            let _mutation_guard = mutation_guard;
            let _persist_guard = persist_guard;
            let sessions = state.sessions.clone();
            let commit =
                tokio::task::spawn_blocking(move || sessions.delete_session_with_commit_status(id))
                    .await
                    .context("session delete writer panicked")??;
            state.ws_replay.remove_session(id).await;
            state.agents.forget(id);
            state.drives.forget(id);
            state.sign_ins.forget(id).await;
            // The number goes with the session and is given to no other. A
            // failed save leaves it held, which only keeps it unused.
            if let Err(error) = state.session_ports.forget(id).await {
                tracing::warn!(?error, session_id = %id, "failed to forget a deleted session's port number");
            }
            // Its browsers' profiles hold logged-in sessions and nothing opens
            // them again. One a browser still holds is swept once it has quit.
            let data_dir = state.config.data_dir.clone();
            let _ = tokio::task::spawn_blocking(move || {
                crate::browser::remove_session_profiles(&data_dir, id)
            })
            .await;
            if let Some(removed) = state.session_contexts.lock().await.remove(&id) {
                removed.store.notify_retention_work();
            }
            state.read_only_session_contexts.lock().await.remove(&id);
            state
                .workspace_retention_uncertain
                .lock()
                .unwrap()
                .remove(&id);
            state
                .retention_persistence_uncertain
                .lock()
                .unwrap()
                .remove(&id);
            state
                .upstream_peer_durability_gates
                .lock()
                .unwrap()
                .remove(&id);
            state.remove_session_operation_lock(id).await;
            match commit.finalization_error {
                Some(error) => Err(error),
                None => Ok(()),
            }
        })
        .await
        .context("session delete task failed")?
    }

    pub fn session_storage_path(&self, id: uuid::Uuid) -> Result<std::path::PathBuf> {
        self.sessions.session_storage_path(id)
    }

    pub(crate) async fn stop_tcp_captures_for_shutdown(
        &self,
    ) -> Result<(), crate::tcp_capture::TcpPersistenceError> {
        let _activation_guard = self.session_activation_lock.lock().await;
        self.tcp_shutdown.store(true, Ordering::Release);
        let mut contexts: Vec<_> = self
            .session_contexts
            .lock()
            .await
            .values()
            .cloned()
            .collect();
        let active = self.session().await;
        if !contexts.iter().any(|session| session.id() == active.id()) {
            contexts.push(active);
        }
        let mut pending_records = 0;
        // Attempt every cached session even if one fails. Switched-away captures
        // must neither be forgotten nor prevent healthy sessions from saving.
        for session in contexts {
            let operation_lock = self.session_operation_lock(session.id()).await;
            let _operation_guard = operation_lock.lock_owned().await;
            // Deletion can run through an existing API connection while shutdown
            // retries. Never recreate storage for a session it already removed.
            if self.sessions.contains_session(session.id()) {
                if let Err(error) = session.tcp_capture.stop().await {
                    pending_records += error.pending_records;
                }
            }
        }
        if pending_records == 0 {
            Ok(())
        } else {
            Err(crate::tcp_capture::TcpPersistenceError { pending_records })
        }
    }

    pub fn cancel_tcp_shutdown(&self) {
        self.tcp_shutdown.store(false, Ordering::Release);
    }

    /// Stop every cached session's Recon and Template Scan jobs before
    /// shutdown. A switched-away session may still own a job, so persisting
    /// only the active one loses it.
    pub async fn stop_background_jobs(&self) -> Result<()> {
        self.agents.stop_all();
        self.agents.save().await;
        self.agents.forgotten().await;
        self.stop_tcp_captures_for_shutdown().await?;
        let mut contexts: Vec<_> = self
            .session_contexts
            .lock()
            .await
            .values()
            .cloned()
            .collect();
        let active = self.session().await;
        if !contexts.iter().any(|session| session.id() == active.id()) {
            contexts.push(active);
        }
        for session in contexts {
            let operation_lock = self.session_operation_lock(session.id()).await;
            let _operation_guard = operation_lock.lock_owned().await;
            // A scan storing a match, or the Fuzzer or Check access storing an
            // exchange, persists the session under the mutation guard, so they
            // stop before the guard is taken.
            let scanned = session.template_scans.stop(None).await;
            let fuzzed = session.fuzzer.stop(None).await;
            let checked = session.access.stop(None).await;
            let _guard = session.owned_mutation_guard().await;
            let reconned = session.recon.stop(None).await;
            if (scanned || fuzzed || checked || reconned)
                && self.sessions.contains_session(session.id())
            {
                session.persist_state_only().await?;
            }
        }
        Ok(())
    }

    pub async fn persist_active_session(&self) -> Result<SessionSummary> {
        let session = self.session().await;
        self.persist_session_context(&session).await
    }

    pub async fn persist_session_context(
        &self,
        session: &Arc<SessionContext>,
    ) -> Result<SessionSummary> {
        self.read_only_session_contexts
            .lock()
            .await
            .remove(&session.id());
        if !self.sessions.contains_session(session.id()) {
            anyhow::bail!("session {} was deleted", session.id());
        }
        let metadata = session.persist().await?;
        self.finalize_session_persist(session, metadata)
    }

    /// Saves a change to the small components (runtime settings, rules, the
    /// event log and the like) without rewriting captured traffic; see
    /// `SessionContext::persist_state_mutation_locked`. Deleting traffic is
    /// `purge_deleted_transactions_mutation_locked`.
    pub async fn persist_session_state_mutation_locked(
        &self,
        session: &Arc<SessionContext>,
    ) -> Result<SessionSummary> {
        self.read_only_session_contexts
            .lock()
            .await
            .remove(&session.id());
        if !self.sessions.contains_session(session.id()) {
            anyhow::bail!("session {} was deleted", session.id());
        }
        let metadata = session.persist_state_mutation_locked().await?;
        self.finalize_session_persist(session, metadata)
    }

    /// Deleting HTTP records is made durable by a journal tombstone, but their
    /// bodies, headers and cookies stay in the session files, and a recent capture
    /// in the journal, until those are rewritten. Clearing history is how someone
    /// gets rid of captured credentials, so the rewrite happens now rather than at
    /// the next save. If it fails the deletion still stands and the next save
    /// purges the files; the event log says so instead of leaving it unseen.
    /// With no row left, the copies of a history that could not be read go too.
    pub async fn purge_deleted_transactions_mutation_locked(
        &self,
        session: &Arc<SessionContext>,
        no_row_is_left: bool,
    ) -> bool {
        self.read_only_session_contexts
            .lock()
            .await
            .remove(&session.id());
        if !self.sessions.contains_session(session.id()) {
            // Deleted meanwhile: its files go with it, and writing them now would
            // bring them back.
            return true;
        }
        // A purge that is tried again finds nothing left to delete.
        session.store.purge_at_next_save();
        let metadata = match session.persist_mutation_locked().await {
            Ok(metadata) => metadata,
            Err(error) => {
                tracing::warn!(
                    ?error,
                    session_id = %session.id(),
                    "deleted HTTP records are still in the session files until the next save"
                );
                // So that a drop from memory and a quit make that save.
                let deleted = session.store.latest_event_sequence();
                session.store.mark_retention_compaction_pending(deleted);
                session
                    .event_log
                    .push(
                        EventLevel::Warn,
                        "capture",
                        "Deleted traffic still on disk",
                        "The deleted records are gone from the history, but their data stays in the session files until the next save.",
                    )
                    .await;
                return false;
            }
        };
        // The traffic is off disk at this point. The session list's counts live in a
        // separate file, so failing to update them must not be reported as the
        // traffic still being there.
        if let Err(error) = self.finalize_session_persist(session, metadata) {
            tracing::warn!(
                ?error,
                session_id = %session.id(),
                "deleted HTTP records were purged but the session list was not updated"
            );
        }
        if no_row_is_left {
            if let Err(error) = crate::session::remove_damaged_history_copies(session.storage_dir())
            {
                tracing::warn!(?error, "failed to remove damaged copies of the history");
                return false;
            }
        }
        true
    }

    pub async fn replace_workspace_state_and_persist(
        &self,
        session: &Arc<SessionContext>,
        snapshot: crate::workspace::WorkspaceStateSnapshot,
    ) -> std::result::Result<
        crate::workspace::WorkspaceStateSnapshot,
        crate::workspace::WorkspaceReplaceError<String>,
    > {
        if !self.sessions.contains_session(session.id()) {
            return Err(crate::workspace::WorkspaceReplaceError::Persist(format!(
                "session {} was deleted",
                session.id()
            )));
        }
        // A session port records into the cached context. Replacing that one
        // for a caller that holds another would leave two writable contexts
        // on one session, so such a caller is refused instead.
        if self
            .session_ports
            .context(session.id())
            .is_some_and(|held| !Arc::ptr_eq(&held, session))
        {
            return Err(crate::workspace::WorkspaceReplaceError::Persist(format!(
                "session {} is recording through its own port; reload it and save again",
                session.id()
            )));
        }
        self.read_only_session_contexts
            .lock()
            .await
            .remove(&session.id());
        let old_context = self
            .session_contexts
            .lock()
            .await
            .get(&session.id())
            .filter(|current| !Arc::ptr_eq(current, session))
            .cloned();
        // Operation-serialized replacement must wait for an old context's
        // detached snapshot writer before another context uses the same files.
        let _old_persist_guard = match old_context.as_ref() {
            Some(current) => Some(current.owned_persist_guard().await),
            None => None,
        };
        if old_context.is_some() {
            let mut contexts = self.session_contexts.lock().await;
            if contexts.get(&session.id()).is_some_and(|current| {
                old_context
                    .as_ref()
                    .is_some_and(|old| Arc::ptr_eq(current, old))
            }) {
                contexts.remove(&session.id());
            }
        }
        let (snapshot, fallback_metadata) = session
            .replace_workspace_snapshot_checked_and_persist(snapshot)
            .await
            .map_err(|error| match error {
                crate::workspace::WorkspaceReplaceError::Conflict(current) => {
                    crate::workspace::WorkspaceReplaceError::Conflict(current)
                }
                crate::workspace::WorkspaceReplaceError::Persist(error) => {
                    crate::workspace::WorkspaceReplaceError::Persist(error.to_string())
                }
                crate::workspace::WorkspaceReplaceError::CommittedButUncertain(error) => {
                    self.mark_workspace_retention_durability(session, false);
                    crate::workspace::WorkspaceReplaceError::CommittedButUncertain(
                        error.to_string(),
                    )
                }
            })?;
        self.mark_workspace_retention_durability(session, true);
        if let Some(metadata) = fallback_metadata {
            self.finalize_session_persist(session, metadata)
                .map_err(|error| {
                    crate::workspace::WorkspaceReplaceError::Persist(error.to_string())
                })?;
        }
        Ok(snapshot)
    }

    fn finalize_session_persist(
        &self,
        session: &Arc<SessionContext>,
        metadata: crate::session::SessionMetadata,
    ) -> Result<SessionSummary> {
        let active = session.id() == self.sessions.active_session_id();
        if let Err(error) = self.sessions.update_metadata(metadata) {
            if !self.sessions.contains_session(session.id()) {
                if let Err(cleanup_error) = std::fs::remove_dir_all(session.storage_dir()) {
                    if cleanup_error.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!(
                            ?cleanup_error,
                            session_id = %session.id(),
                            "failed to remove deleted session snapshot directory"
                        );
                    }
                }
                return Err(error);
            }
            tracing::warn!(
                ?error,
                session_id = %session.id(),
                "session snapshot persisted but registry metadata update failed"
            );
            return Err(error);
        }
        Ok(session.summary(active))
    }

    pub async fn get_active_proxy_addr(&self) -> SocketAddr {
        *self.active_proxy_addr.read().await
    }

    pub async fn set_active_proxy_addr(&self, addr: SocketAddr) {
        *self.active_proxy_addr.write().await = addr;
        self.own_listeners.set_main(addr);
    }

    /// Every address Sniper listens on now: the UI, the main proxy listener
    /// and each open session port.
    pub fn own_listeners(&self) -> &crate::session_ports::OwnListeners {
        &self.own_listeners
    }

    /// As the event log names it: its name, or its id once it is deleted.
    fn session_named(&self, id: uuid::Uuid) -> String {
        let sessions = self.sessions.summaries();
        let named = sessions.into_iter().find(|session| session.id == id);
        named.map_or(id.to_string(), |session| format!("\"{}\"", session.name))
    }

    /// The main listener is where the operator put it, the environment
    /// included. A session that kept that number for a port of its own loses
    /// it and gets another when its port is opened next.
    pub async fn claim_main_listener_port(&self) {
        let port = self.get_active_proxy_addr().await.port();
        match self.session_ports.release(port).await {
            Ok(Some(session)) => {
                self.log_warn(
                    "runtime",
                    "Session port number released",
                    format!(
                        "The proxy listener started on {port}, the number session {} kept for its own port. That session gets another number when its port is opened.",
                        self.session_named(session)
                    ),
                )
                .await;
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(?error, port, "failed to release a session's port number")
            }
        }
    }

    pub async fn get_active_ui_addr(&self) -> SocketAddr {
        *self.active_ui_addr.read().await
    }

    pub fn remote_ui_exposed(&self) -> bool {
        self.remote_ui_exposed.load(Ordering::Relaxed)
    }

    /// Record the address the UI listener actually bound to, before it is rewritten
    /// for display.
    pub fn set_remote_ui_exposed_from_bound_addr(&self, bound: SocketAddr) {
        self.remote_ui_exposed
            .store(!bound.ip().is_loopback(), Ordering::Relaxed);
    }

    pub async fn set_active_ui_addr(&self, addr: SocketAddr) {
        self.set_active_ui_addrs(addr, addr).await;
    }

    pub async fn set_active_ui_addrs(&self, bound: SocketAddr, advertised: SocketAddr) {
        *self.active_ui_addr.write().await = advertised;
        self.own_listeners.set_ui(bound);
    }

    pub async fn set_proxy_task(&self, handle: JoinHandle<()>) {
        let mut guard = self.proxy_task.write().await;
        if let Some(old) = guard.take() {
            old.abort();
        }
        *guard = Some(handle);
    }

    pub async fn abort_proxy_task(&self) {
        let mut guard = self.proxy_task.write().await;
        if let Some(old) = guard.take() {
            old.abort();
            // Wait for the task to actually finish so its TcpListener is dropped
            // and the OS releases the socket before we try to rebind.
            let _ = old.await;
        }
    }

    pub async fn runtime_info(&self) -> RuntimeInfo {
        let session = self.session().await;
        self.runtime_info_for(&session).await
    }

    /// The settings as a window that shows `session` reads them: Sniper's
    /// own, and that session's runtime and summary. `active_session` keeps
    /// its name from when the two were always the same session; its `active`
    /// says whether the main listener records into it.
    pub async fn runtime_info_for(&self, session: &Arc<SessionContext>) -> RuntimeInfo {
        let active_session = session_summary_with_live_counts(
            session,
            session.id() == self.sessions.active_session_id(),
        )
        .await;
        let active_addr = self.get_active_proxy_addr().await;
        let ui_addr = self.get_active_ui_addr().await;
        RuntimeInfo {
            runtime_instance_id: self.runtime_instance_id,
            started_at: self.started_at,
            proxy_addr: active_addr.to_string(),
            ui_addr: ui_addr.to_string(),
            max_entries: self.config.max_entries,
            max_transaction_entries: self.config.max_transaction_entries,
            body_preview_bytes: self.config.body_preview_bytes,
            data_dir: self.config.data_dir.display().to_string(),
            proxy_online: self.is_proxy_online(),
            remote_ui_exposed: self.remote_ui_exposed(),
            features: vec![
                "http_capture".to_string(),
                "connect_tunnel".to_string(),
                "https_mitm".to_string(),
                "special_https_host".to_string(),
                "root_ca_export".to_string(),
                "live_history".to_string(),
                "desktop_capture_ui".to_string(),
                "intercept_queue".to_string(),
                "replay".to_string(),
                "websocket_history".to_string(),
                "runtime_settings".to_string(),
                "event_log".to_string(),
                "match_and_replace".to_string(),
                "fuzzer".to_string(),
                "target_site_map".to_string(),
                "session_storage".to_string(),
            ],
            notes: vec![
                "A persistent Sniper root CA is generated locally and reused across restarts."
                    .to_string(),
                "https://sniper and http://sniper expose the root CA download portal.".to_string(),
                "CONNECT tunnels for HTTPS are terminated locally and forwarded through MITM."
                    .to_string(),
                "Intercept can pause requests before forwarding, and websocket sessions are captured separately."
                    .to_string(),
                "Traffic, runtime settings, rules, and logs are stored per session under the local data directory."
                    .to_string(),
                "Bodies are preview-captured in-memory to keep the first version simple."
                    .to_string(),
            ],
            certificate: self.certificates.export().clone(),
            runtime: session.runtime.snapshot().await.redacted_for_read(),
            startup: self.startup.view(active_addr).await,
            active_session,
            start_refusal: self.sessions.refused_at_start(),
        }
    }

    pub async fn app_version_info(&self) -> AppVersionInfo {
        let cached = self.app_version_cache.read().await.clone();
        let fresh = cached
            .as_ref()
            .is_some_and(|cached| cached.checked_at.elapsed() < APP_VERSION_CACHE_TTL);
        let mut info = cached.map(|cached| cached.info);
        if !fresh {
            info = self.check_app_version_now().await.ok().or(info);
        }
        AppVersionInfo {
            update_failure: self.update_failure.clone(),
            ..info.unwrap_or_else(AppVersionInfo::current_only)
        }
    }

    /// Asks GitHub now, past the cache, and returns a failure instead of reading
    /// it as "no update". Check for Updates… calls this directly: an answer up to
    /// half an hour old is not a check, and a failure reported as no update is
    /// what hid a release until the app restarted.
    pub async fn check_app_version_now(&self) -> Result<AppVersionInfo> {
        let info =
            tokio::time::timeout(APP_VERSION_FETCH_TIMEOUT, self.fetch_latest_release_info())
                .await
                .map_err(|_| anyhow::anyhow!("GitHub did not answer in time."))??;
        *self.app_version_cache.write().await = Some(CachedAppVersionInfo::new(info.clone()));
        Ok(info)
    }

    // The error messages are shown to the operator who asked, so they name the
    // cause and nothing else: no URL, and no proxy address from the environment.
    async fn fetch_latest_release_info(&self) -> Result<AppVersionInfo> {
        let client = app_release_http_client("Sniper could not set up a connection to GitHub.")?;

        let response = client
            .get(APP_LATEST_RELEASE_API_URL)
            .send()
            .await
            .context("Could not reach GitHub.")?;

        if response.status() == StatusCode::NOT_FOUND {
            return Ok(AppVersionInfo::current_only());
        }

        let remaining = response
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|value| value.to_str().ok());
        if let Some(reason) = release_query_failure(response.status(), remaining) {
            anyhow::bail!(reason);
        }
        let release = response
            .json::<GitHubRelease>()
            .await
            .context("GitHub's answer could not be read.")?;

        let mut info = AppVersionInfo::current_only();
        let update_available = release_update_available(&info.current_version, &release);
        info.latest_version = Some(release.tag_name.clone());
        info.latest_release_url = Some(release.html_url);
        info.update_available = update_available;
        Ok(info)
    }

    /// Download the latest DMG from GitHub releases, mount it, copy the new
    /// app bundle over the current one, then restart the process.
    /// Sends progress events through the provided sender.
    pub async fn self_update(
        self: &Arc<Self>,
        tx: tokio::sync::mpsc::Sender<UpdateProgress>,
    ) -> Result<()> {
        use tokio::io::AsyncWriteExt;

        let mut update_guard = self.begin_self_update()?;
        let app_bundle = self.app_bundle_path()?;
        verify_app_identity(&app_bundle, env!("CARGO_PKG_VERSION"), "current app")
            .context("current app bundle identity check failed")?;
        ensure_self_update_bundle_is_writable(&app_bundle)?;

        // An ad-hoc-signed install (no Developer ID team) was distributed unsigned,
        // so it cannot enforce Gatekeeper/team pinning on its own updates. Rather
        // than brick self-update, such installs accept ad-hoc updates from the same
        // release line. Developer-ID-signed installs keep the strict checks below.
        // ponytail: only relaxed for already-unsigned installs; sign the app to
        // restore Gatekeeper + team-pin enforcement.
        let allow_adhoc_update = allow_ad_hoc_self_update()
            || app_signing_team_identifier(&app_bundle, "current app")?.is_none();

        tx.send(UpdateProgress::step("Checking for updates..."))
            .await
            .ok();

        let client = app_release_http_client("failed to build HTTP client")?;

        let release: GitHubRelease = client
            .get(APP_LATEST_RELEASE_API_URL)
            .send()
            .await
            .context("failed to query GitHub latest release")?
            .error_for_status()
            .context("GitHub API error")?
            .json()
            .await
            .context("failed to decode release JSON")?;

        ensure_release_is_newer(env!("CARGO_PKG_VERSION"), &release.tag_name)?;

        let dmg_asset = select_release_dmg_asset(&release.assets, &release.tag_name)
            .context("no native-compatible DMG asset found in the latest release")?;

        let total_size = dmg_asset.size;
        tx.send(UpdateProgress::step("Downloading update..."))
            .await
            .ok();

        // Stream-download DMG with progress
        let tmp_dir = std::env::temp_dir().join(format!("sniper-update-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&tmp_dir).await?;
        let mut artifact_guard = UpdateArtifactGuard::new(tmp_dir.clone());
        let dmg_path = tmp_dir.join(&dmg_asset.name);

        let response = client
            .get(&dmg_asset.browser_download_url)
            .send()
            .await
            .context("failed to download DMG")?
            .error_for_status()
            .context("DMG download failed")?;

        let response_content_length = response.content_length();
        let progress_total = response_content_length.or(total_size).unwrap_or(0);

        let mut file = tokio::fs::File::create(&dmg_path).await?;
        let mut stream = response.bytes_stream();
        let mut downloaded: u64 = 0;

        use futures_util::StreamExt;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("download interrupted")?;
            file.write_all(&chunk).await?;
            downloaded += chunk.len() as u64;
            if progress_total > 0 {
                let pct = (((downloaded as f64 / progress_total as f64) * 100.0).round() as u64)
                    .min(100) as u8;
                tx.send(UpdateProgress::download(pct, downloaded, progress_total))
                    .await
                    .ok();
            }
        }
        file.flush().await?;
        drop(file);
        validate_downloaded_update_size(downloaded, response_content_length, total_size)?;

        // Mount the DMG and ask hdiutil for machine-readable output.
        tx.send(UpdateProgress::step("Installing update..."))
            .await
            .ok();

        let mount_output = tokio::process::Command::new(HDIUTIL_PATH)
            .args(["attach", "-nobrowse", "-plist"])
            .arg(&dmg_path)
            .output()
            .await
            .context("failed to mount DMG")?;

        if !mount_output.status.success() {
            anyhow::bail!(
                "hdiutil attach failed: {}",
                String::from_utf8_lossy(&mount_output.stderr)
            );
        }

        let attach_info = match parse_hdiutil_attach_output(&mount_output.stdout) {
            Ok(attach_info) => attach_info,
            Err(error) => {
                cleanup_update_artifacts(&[], &tmp_dir).await;
                artifact_guard.disarm();
                return Err(error);
            }
        };
        let detach_targets = attach_info.detach_targets.clone();
        artifact_guard.set_detach_targets(detach_targets.clone());

        let new_app_path = match find_update_app_bundle_in_mounts(&attach_info.mount_points) {
            Ok((_mount_point, app_path)) => app_path,
            Err(error) => {
                cleanup_update_artifacts(&detach_targets, &tmp_dir).await;
                artifact_guard.disarm();
                return Err(error);
            }
        };
        if !new_app_path.exists() {
            cleanup_update_artifacts(&detach_targets, &tmp_dir).await;
            artifact_guard.disarm();
            anyhow::bail!("downloaded app bundle disappeared from mounted DMG");
        }

        tx.send(UpdateProgress::step("Verifying signature..."))
            .await
            .ok();
        let verify_downloaded = {
            let new_app_path = new_app_path.clone();
            let tag_name = release.tag_name.clone();
            let asset_name = dmg_asset.name.clone();
            let app_bundle = app_bundle.clone();
            tokio::task::spawn_blocking(move || -> Result<()> {
                verify_app_signature(&new_app_path, "downloaded app")?;
                if allow_adhoc_update {
                    tracing::warn!(
                        "skipping Gatekeeper assessment for downloaded app (ad-hoc self-update)"
                    );
                } else {
                    assess_app_gatekeeper(&new_app_path, "downloaded app")?;
                }
                verify_app_identity(&new_app_path, &tag_name, "downloaded app")?;
                verify_app_executable_arch_for_release_asset(
                    &new_app_path,
                    &asset_name,
                    "downloaded app",
                )?;
                verify_app_signing_team_matches(&new_app_path, &app_bundle)?;
                Ok(())
            })
            .await
            .context("downloaded app verification task failed")?
        };
        if let Err(error) = verify_downloaded {
            cleanup_update_artifacts(&detach_targets, &tmp_dir).await;
            artifact_guard.disarm();
            return Err(error);
        }

        let staged_app = tmp_dir.join("staged").join("Sniper.app");
        if let Some(parent) = staged_app.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let stage_output = tokio::process::Command::new(DITTO_PATH)
            .arg(&new_app_path)
            .arg(&staged_app)
            .output()
            .await
            .context("failed to stage new app bundle")?;

        if !stage_output.status.success() {
            cleanup_update_artifacts(&detach_targets, &tmp_dir).await;
            artifact_guard.disarm();
            anyhow::bail!(
                "staging ditto failed: {}",
                String::from_utf8_lossy(&stage_output.stderr)
            );
        }

        tx.send(UpdateProgress::step("Verifying signature..."))
            .await
            .ok();
        let verify_staged = {
            let staged_app = staged_app.clone();
            let tag_name = release.tag_name.clone();
            let asset_name = dmg_asset.name.clone();
            let app_bundle = app_bundle.clone();
            tokio::task::spawn_blocking(move || -> Result<String> {
                verify_app_signature(&staged_app, "staged app")?;
                verify_app_identity(&staged_app, &tag_name, "staged app")?;
                verify_app_executable_arch_for_release_asset(
                    &staged_app,
                    &asset_name,
                    "staged app",
                )?;
                let team = app_signing_team_identifier(&app_bundle, "current app")?;
                Ok(team.unwrap_or_default())
            })
            .await
            .context("staged app verification task failed")?
        };
        let expected_team = match verify_staged {
            Ok(team) => team,
            Err(error) => {
                cleanup_update_artifacts(&detach_targets, &tmp_dir).await;
                artifact_guard.disarm();
                return Err(error);
            }
        };
        let installer_log_path = self_update_installer_log_path(&self.config.data_dir);
        let installer_log = match open_self_update_installer_log(&installer_log_path) {
            Ok(file) => file,
            Err(error) => {
                cleanup_update_artifacts(&detach_targets, &tmp_dir).await;
                artifact_guard.disarm();
                return Err(error);
            }
        };
        // Where the log is belongs in the application log, not in the window: the
        // person watching the update has no use for a path.
        tracing::info!(
            log = %installer_log_path.display(),
            "starting the self-update installer"
        );

        detach_update_targets(&detach_targets).await;
        artifact_guard.clear_detach_targets();

        if let Err(error) = self.prepare_for_self_update_shutdown().await {
            self.resume_after_cancelled_shutdown().await;
            cleanup_update_artifacts(&[], &tmp_dir).await;
            artifact_guard.disarm();
            return Err(error);
        }

        if let Err(error) = spawn_update_installer_after_exit(
            std::process::id(),
            &staged_app,
            &app_bundle,
            &tmp_dir,
            &release.tag_name,
            &expected_team,
            installer_log,
        ) {
            cleanup_update_artifacts(&[], &tmp_dir).await;
            artifact_guard.disarm();
            self.resume_after_cancelled_shutdown().await;
            return Err(error);
        }

        artifact_guard.disarm();
        update_guard.keep_latched();
        tx.send(UpdateProgress::step("Restarting...")).await.ok();
        self.remove_runtime_state_for_self_update_restart();

        tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            std::process::exit(0);
        });

        Ok(())
    }

    fn begin_self_update(&self) -> Result<SelfUpdateGuard> {
        self.update_in_progress
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| anyhow::anyhow!("self-update is already in progress"))?;
        Ok(SelfUpdateGuard {
            in_progress: self.update_in_progress.clone(),
            keep_latched: false,
        })
    }

    async fn prepare_for_self_update_shutdown(&self) -> Result<()> {
        self.stop_background_jobs().await?;
        self.ws_replay.disconnect_all().await;
        let relay_result = crate::proxy::close_live_websocket_relays(
            self,
            "Sniper self-update restart closed the live WebSocket relay.",
        )
        .await
        .context("failed to persist closed live WebSocket relays before self-update restart");
        self.stop_proxy_listeners().await;
        self.set_proxy_online(false);
        crate::proxy::drain_proxy_connections(Duration::from_secs(1)).await;
        crate::proxy::flush_pending_session_persists(self)
            .await
            .context("failed to flush pending session snapshots before self-update restart")?;
        self.persist_active_session()
            .await
            .context("failed to persist active session before self-update restart")?;
        self.persist_other_loaded_sessions().await?;
        relay_result?;
        Ok(())
    }

    fn remove_runtime_state_for_self_update_restart(&self) {
        match crate::runtime_state::remove_runtime_state_if_owner(
            &self.config.data_dir,
            self.runtime_instance_id,
        ) {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(
                    "runtime state was replaced before self-update restart; leaving it intact"
                );
            }
            Err(error) => {
                tracing::warn!(
                    ?error,
                    "failed to remove runtime state before self-update restart"
                );
            }
        }
    }

    /// Resolve the `.app` bundle directory from the current executable path.
    /// Expects layout: `Sniper.app/Contents/MacOS/<binary>`.
    fn app_bundle_path(&self) -> Result<std::path::PathBuf> {
        if !cfg!(target_os = "macos") {
            anyhow::bail!("automatic installation is available only on macOS; download the update from the releases page");
        }
        let exe = std::env::current_exe().context("cannot determine executable path")?;
        // exe → Contents/MacOS/<binary>
        let contents = exe
            .parent() // MacOS/
            .and_then(|p| p.parent()) // Contents/
            .and_then(|p| p.parent()) // Sniper.app/
            .context("executable is not inside a .app bundle")?;
        validate_self_update_app_bundle_path(contents)?;
        Ok(contents.to_path_buf())
    }

    pub async fn log_info(
        &self,
        source: impl Into<String>,
        title: impl Into<String>,
        message: impl Into<String>,
    ) {
        let session = self.session().await;
        session
            .event_log
            .push(EventLevel::Info, source, title, message)
            .await;
    }

    pub async fn log_warn(
        &self,
        source: impl Into<String>,
        title: impl Into<String>,
        message: impl Into<String>,
    ) {
        let session = self.session().await;
        session
            .event_log
            .push(EventLevel::Warn, source, title, message)
            .await;
    }

    pub async fn log_error(
        &self,
        source: impl Into<String>,
        title: impl Into<String>,
        message: impl Into<String>,
        about: impl Into<EventAbout>,
    ) {
        let session = self.session().await;
        session
            .event_log
            .push_about(EventLevel::Error, source, title, message, about)
            .await;
    }
}

struct SelfUpdateGuard {
    in_progress: Arc<AtomicBool>,
    keep_latched: bool,
}

impl SelfUpdateGuard {
    fn keep_latched(&mut self) {
        self.keep_latched = true;
    }
}

impl Drop for SelfUpdateGuard {
    fn drop(&mut self) {
        if !self.keep_latched {
            self.in_progress.store(false, Ordering::Release);
        }
    }
}

struct UpdateArtifactGuard {
    tmp_dir: std::path::PathBuf,
    detach_targets: Vec<String>,
    disarmed: bool,
}

impl UpdateArtifactGuard {
    fn new(tmp_dir: std::path::PathBuf) -> Self {
        Self {
            tmp_dir,
            detach_targets: Vec::new(),
            disarmed: false,
        }
    }

    fn set_detach_targets(&mut self, detach_targets: Vec<String>) {
        self.detach_targets = detach_targets;
    }

    fn clear_detach_targets(&mut self) {
        self.detach_targets.clear();
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for UpdateArtifactGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        let detach_targets = std::mem::take(&mut self.detach_targets);
        let tmp_dir = self.tmp_dir.clone();
        let cleanup = move || {
            for target in &detach_targets {
                let _ = std::process::Command::new(HDIUTIL_PATH)
                    .args(["detach", "-quiet", target])
                    .status();
            }
            let _ = std::fs::remove_dir_all(&tmp_dir);
        };
        // Offload fallback cleanup when dropped on a Tokio worker so blocking
        // hdiutil/fs calls never stall the async runtime.
        if tokio::runtime::Handle::try_current().is_ok() {
            let _ = std::thread::Builder::new()
                .name("sniper-update-cleanup".to_string())
                .spawn(cleanup);
        } else {
            cleanup();
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct RuntimeInfo {
    pub runtime_instance_id: uuid::Uuid,
    /// What a session's event log has from this time on is of this run.
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub proxy_addr: String,
    pub ui_addr: String,
    pub max_entries: usize,
    pub max_transaction_entries: usize,
    pub body_preview_bytes: usize,
    pub data_dir: String,
    pub proxy_online: bool,
    /// True when the UI listener is reachable from outside this machine.
    pub remote_ui_exposed: bool,
    pub features: Vec<String>,
    pub notes: Vec<String>,
    pub certificate: CertificateExport,
    pub runtime: crate::runtime::RuntimeSettingsSnapshot,
    pub startup: StartupSettingsView,
    pub active_session: SessionSummary,
    /// Why the session that should be the active one did not open, and which
    /// one records in its place.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_refusal: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AppVersionInfo {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub self_update_supported: bool,
    pub releases_url: String,
    pub latest_release_url: Option<String>,
    /// Why the update before this start failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_failure: Option<String>,
}

impl AppVersionInfo {
    fn current_only() -> Self {
        Self {
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            latest_version: None,
            update_available: false,
            self_update_supported: cfg!(target_os = "macos"),
            releases_url: APP_RELEASES_URL.to_string(),
            latest_release_url: None,
            update_failure: None,
        }
    }
}

#[derive(Clone, Debug)]
struct CachedAppVersionInfo {
    checked_at: Instant,
    info: AppVersionInfo,
}

impl CachedAppVersionInfo {
    fn new(info: AppVersionInfo) -> Self {
        Self {
            checked_at: Instant::now(),
            info,
        }
    }
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    size: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct HdiutilAttachOutput {
    #[serde(rename = "system-entities", default)]
    system_entities: Vec<HdiutilSystemEntity>,
}

#[derive(Debug, Deserialize)]
struct HdiutilSystemEntity {
    #[serde(rename = "dev-entry")]
    dev_entry: Option<String>,
    #[serde(rename = "mount-point")]
    mount_point: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HdiutilAttachInfo {
    mount_points: Vec<String>,
    detach_targets: Vec<String>,
}

fn parse_hdiutil_attach_output(output: &[u8]) -> Result<HdiutilAttachInfo> {
    let attach_output: HdiutilAttachOutput =
        plist::from_bytes(output).context("failed to parse hdiutil attach plist output")?;

    let mut mount_points = Vec::new();
    let mut detach_targets = Vec::new();
    for entity in attach_output.system_entities {
        if let Some(mount_point) = entity
            .mount_point
            .filter(|mount_point| mount_point.starts_with("/Volumes/"))
        {
            push_unique(&mut detach_targets, mount_point.clone());
            mount_points.push(mount_point);
        }
        if let Some(dev_entry) = entity
            .dev_entry
            .filter(|dev_entry| dev_entry.starts_with("/dev/"))
        {
            push_unique(&mut detach_targets, dev_entry);
        }
    }

    Ok(HdiutilAttachInfo {
        mount_points,
        detach_targets,
    })
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.iter().any(|existing| existing == &value) {
        values.push(value);
    }
}

fn select_release_dmg_asset<'a>(
    assets: &'a [GitHubAsset],
    release_tag: &str,
) -> Option<&'a GitHubAsset> {
    let native_arch = native_release_asset_arch();
    assets
        .iter()
        .filter(|asset| is_dmg_asset(&asset.name))
        .filter(|asset| release_asset_version_matches(&asset.name, release_tag))
        .find(|asset| release_asset_matches_arch(&asset.name, native_arch))
        .or_else(|| {
            assets
                .iter()
                .filter(|asset| is_dmg_asset(&asset.name))
                .filter(|asset| release_asset_version_matches(&asset.name, release_tag))
                .find(|asset| is_universal_dmg(&asset.name))
        })
}

/// Why GitHub's answer to the latest-release query is not a release. Without a
/// token the API allows 60 requests an hour per address, which a shared office
/// address can use up; GitHub then answers 403 with none remaining, or 429.
fn release_query_failure(status: StatusCode, rate_limit_remaining: Option<&str>) -> Option<String> {
    if status.is_success() {
        return None;
    }
    if status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN && rate_limit_remaining == Some("0"))
    {
        return Some("GitHub's request limit was reached. Try again later.".to_string());
    }
    Some(format!("GitHub answered {status}."))
}

fn release_update_available(current_version: &str, release: &GitHubRelease) -> bool {
    is_newer_version(current_version, &release.tag_name)
        && select_release_dmg_asset(&release.assets, &release.tag_name).is_some()
}

fn validate_downloaded_update_size(
    downloaded: u64,
    response_content_length: Option<u64>,
    asset_size: Option<u64>,
) -> Result<()> {
    if let Some(expected) = response_content_length {
        if downloaded != expected {
            anyhow::bail!(
                "downloaded DMG size mismatch: expected {expected} bytes from Content-Length, got {downloaded}"
            );
        }
    }
    if let Some(expected) = asset_size {
        if downloaded != expected {
            anyhow::bail!(
                "downloaded DMG size mismatch: expected {expected} bytes from release metadata, got {downloaded}"
            );
        }
    }
    Ok(())
}

fn find_update_app_bundle_in_mounts(mount_points: &[String]) -> Result<(String, PathBuf)> {
    if mount_points.is_empty() {
        anyhow::bail!("could not find DMG mount point");
    }

    let mut errors = Vec::new();
    for mount_point in mount_points {
        match find_update_app_bundle(Path::new(mount_point)) {
            Ok(app_path) => return Ok((mount_point.clone(), app_path)),
            Err(error) => errors.push(format!("{mount_point}: {error}")),
        }
    }

    anyhow::bail!(
        "could not find Sniper.app in mounted DMG volume(s): {}",
        errors.join("; ")
    )
}

fn find_update_app_bundle(mount_point: &Path) -> Result<PathBuf> {
    let mut app_entries = Vec::new();
    for entry in std::fs::read_dir(mount_point).context("failed to read mounted DMG")? {
        let entry = entry.context("failed to inspect mounted DMG")?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".app") {
            app_entries.push((name.into_owned(), entry.path()));
        }
    }

    if app_entries.len() != 1 || app_entries[0].0 != "Sniper.app" {
        anyhow::bail!("DMG must contain exactly one top-level app named Sniper.app");
    }

    let app_path = app_entries.remove(0).1;
    let metadata = std::fs::symlink_metadata(&app_path)
        .with_context(|| format!("failed to inspect downloaded app {}", app_path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        anyhow::bail!(
            "downloaded app must be a real app directory: {}",
            app_path.display()
        );
    }
    Ok(app_path)
}

fn native_release_asset_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => other,
    }
}

fn is_dmg_asset(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".dmg")
}

fn release_asset_matches_arch(name: &str, arch: &str) -> bool {
    match (
        release_asset_arch_tag(name),
        release_asset_arch_tag_from_alias(arch),
    ) {
        (Some(asset_arch), Some(native_arch)) => asset_arch == native_arch,
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReleaseAssetArchTag {
    Arm64,
    X86_64,
    Universal,
}

fn release_asset_arch_tag(name: &str) -> Option<ReleaseAssetArchTag> {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".dmg")?;
    let (prefix, arch_tag) = stem.rsplit_once('-')?;
    let version = prefix.strip_prefix("sniper-")?;
    if !is_stable_release_version_tag(version) {
        return None;
    }
    release_asset_arch_tag_from_alias(arch_tag)
}

fn release_asset_version_matches(name: &str, release_tag: &str) -> bool {
    let Some(asset_version) = release_asset_version(name) else {
        return false;
    };
    let Some(release_version) = parse_version(release_tag) else {
        return false;
    };
    asset_version == release_version
}

fn release_asset_version(name: &str) -> Option<Version> {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".dmg")?;
    let (prefix, _arch_tag) = stem.rsplit_once('-')?;
    let version = prefix.strip_prefix("sniper-")?;
    if !is_stable_release_version_tag(version) {
        return None;
    }
    parse_version(version)
}

fn ensure_self_update_bundle_is_writable(app_bundle: &Path) -> Result<()> {
    if !self_update_bundle_is_writable(app_bundle) {
        anyhow::bail!(
            "move Sniper.app to /Applications or another writable folder before updating"
        );
    }
    Ok(())
}

fn self_update_bundle_is_writable(app_bundle: &Path) -> bool {
    if app_bundle.starts_with("/Volumes") {
        return false;
    }
    if app_bundle
        .components()
        .any(|component| component.as_os_str() == "AppTranslocation")
    {
        return false;
    }
    let Some(parent) = app_bundle.parent() else {
        return false;
    };
    std::fs::metadata(parent)
        .map(|metadata| !metadata.permissions().readonly())
        .unwrap_or(false)
        && self_update_parent_write_preflight(parent).is_ok()
}

fn self_update_parent_write_preflight(parent: &Path) -> std::io::Result<()> {
    let nonce = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    );
    let probe = parent.join(format!(".sniper-update-write-test-{nonce}"));
    let renamed = parent.join(format!(".sniper-update-write-test-{nonce}.renamed"));
    let _ = std::fs::remove_dir_all(&probe);
    let _ = std::fs::remove_dir_all(&renamed);
    std::fs::create_dir(&probe)?;
    match std::fs::rename(&probe, &renamed) {
        Ok(()) => {
            std::fs::remove_dir(&renamed)?;
            Ok(())
        }
        Err(error) => {
            let _ = std::fs::remove_dir_all(&probe);
            let _ = std::fs::remove_dir_all(&renamed);
            Err(error)
        }
    }
}

fn release_asset_arch_tag_from_alias(arch: &str) -> Option<ReleaseAssetArchTag> {
    match arch.to_ascii_lowercase().as_str() {
        "arm64" | "aarch64" => Some(ReleaseAssetArchTag::Arm64),
        "x86_64" | "x64" | "amd64" => Some(ReleaseAssetArchTag::X86_64),
        "universal" => Some(ReleaseAssetArchTag::Universal),
        _ => None,
    }
}

fn is_stable_release_version_tag(value: &str) -> bool {
    match parse_version(value) {
        Some(version) => version.pre.is_empty() && version.build.is_empty(),
        None => false,
    }
}

fn is_universal_dmg(name: &str) -> bool {
    release_asset_arch_tag(name) == Some(ReleaseAssetArchTag::Universal)
}

#[derive(Clone, Debug, Serialize)]
pub struct UpdateProgress {
    pub step: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloaded: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
}

impl UpdateProgress {
    fn step(msg: &str) -> Self {
        Self {
            step: msg.to_string(),
            percent: None,
            downloaded: None,
            total: None,
        }
    }
    fn download(pct: u8, downloaded: u64, total: u64) -> Self {
        Self {
            step: "Downloading update...".to_string(),
            percent: Some(pct),
            downloaded: Some(downloaded),
            total: Some(total),
        }
    }
}

async fn cleanup_update_artifacts(detach_targets: &[String], tmp_dir: &Path) {
    detach_update_targets(detach_targets).await;
    let _ = tokio::fs::remove_dir_all(tmp_dir).await;
}

async fn detach_update_targets(detach_targets: &[String]) {
    for target in detach_targets {
        detach_update_dmg(target).await;
    }
}

async fn detach_update_dmg(target: &str) {
    let _ = tokio::process::Command::new(HDIUTIL_PATH)
        .args(["detach", "-quiet"])
        .arg(target)
        .output()
        .await;
}

fn self_update_installer_log_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SELF_UPDATE_INSTALLER_LOG_FILE)
}

fn open_self_update_installer_log(path: &Path) -> Result<fs::File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create self-update installer log directory {}",
                parent.display()
            )
        })?;
    }
    let mut options = fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
        options.mode(0o600);
    }
    let mut file = options.open(path).with_context(|| {
        format!(
            "failed to open self-update installer log {}",
            path.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).with_context(|| {
            format!(
                "failed to set private permissions on self-update installer log {}",
                path.display()
            )
        })?;
    }
    writeln!(
        file,
        "--- Sniper self-update installer {} ---",
        chrono::Utc::now().to_rfc3339()
    )
    .with_context(|| {
        format!(
            "failed to write self-update installer log marker {}",
            path.display()
        )
    })?;
    file.flush().with_context(|| {
        format!(
            "failed to flush self-update installer log marker {}",
            path.display()
        )
    })?;
    Ok(file)
}

fn spawn_update_installer_after_exit(
    pid: u32,
    staged_app: &Path,
    app_bundle: &Path,
    tmp_dir: &Path,
    expected_version: &str,
    expected_team: &str,
    installer_log: fs::File,
) -> Result<()> {
    let installer_err_log = installer_log
        .try_clone()
        .context("failed to clone self-update installer log handle")?;
    std::process::Command::new(SH_PATH)
        .args([
            "-c",
            update_installer_script(),
            "sniper-installer",
            &pid.to_string(),
            &staged_app.display().to_string(),
            &app_bundle.display().to_string(),
            &tmp_dir.display().to_string(),
            expected_version,
            expected_team,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(installer_log))
        .stderr(std::process::Stdio::from(installer_err_log))
        .spawn()
        .context("failed to spawn self-update installer")?;
    Ok(())
}

fn update_installer_script() -> &'static str {
    r#"pid="$1"
staged="$2"
bundle="$3"
tmp="$4"
expected_version="$5"
case "$expected_version" in
  v*|V*) expected_version="${expected_version#?}" ;;
esac
expected_team="$6"
# Without a UTF-8 locale, as after a start from Finder, ps writes every letter
# that is not ASCII as an escape, and the path below is never found in it.
LC_ALL=en_US.UTF-8
export LC_ALL
backup="${bundle}.previous.$$"
bundle_parent="$(/usr/bin/dirname "$bundle")"
backup_name="$(/usr/bin/basename "$backup")"
log_installer() {
  echo "sniper-installer: $1"
}
# The last line is what the next start tells the person.
give_up() {
  log_installer "update failed: $1"
  rm -rf "$tmp"
  if [ -d "$bundle" ]; then
    /usr/bin/open "$bundle"
  fi
  exit 1
}
sniper_app_path_shape_ok() {
  candidate="$1"
  candidate_name="$(/usr/bin/basename "$candidate")"
  candidate_parent="$(/usr/bin/dirname "$candidate")"
  [ -d "$candidate" ] && \
    [ ! -L "$candidate" ] && \
    [ "$candidate_name" = "Sniper.app" ] && \
    [ "$candidate_parent" = "$bundle_parent" ]
}
sniper_app_identity_ok_if_present() {
  candidate="$1"
  info_plist="$candidate/Contents/Info.plist"
  # One that cannot be read is that of a copy cut short, not of another program.
  if [ ! -f "$info_plist" ] || ! /usr/bin/plutil -lint -s "$info_plist"; then
    return 0
  fi
  candidate_bundle_id="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$info_plist" 2>/dev/null || true)"
  candidate_executable="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$info_plist" 2>/dev/null || true)"
  [ "$candidate_bundle_id" = "com.sm1ee.sniper" ] && [ "$candidate_executable" = "Sniper" ]
}
sniper_backup_path_ok() {
  candidate="$1"
  candidate_name="$(/usr/bin/basename "$candidate")"
  candidate_parent="$(/usr/bin/dirname "$candidate")"
  [ -d "$candidate" ] && \
    [ ! -L "$candidate" ] && \
    [ "$candidate_name" = "$backup_name" ] && \
    [ "$candidate_parent" = "$bundle_parent" ] && \
    sniper_app_identity_ok_if_present "$candidate"
}
remove_sniper_app_dir() {
  candidate="$1"
  if sniper_app_path_shape_ok "$candidate" && sniper_app_identity_ok_if_present "$candidate"; then
    rm -rf "$candidate"
    return $?
  fi
  log_installer "refusing to remove unexpected app path $candidate"
  return 1
}
remove_sniper_backup_dir() {
  candidate="$1"
  if sniper_backup_path_ok "$candidate"; then
    rm -rf "$candidate"
    return $?
  fi
  log_installer "refusing to remove unexpected backup path $candidate"
  return 1
}
matching_sniper_pids() {
  sniper_executable="$bundle/Contents/MacOS/Sniper"
  # Through the environment: awk -v reads a backslash as an escape.
  /bin/ps -axww -o pid= -o command= | SNIPER_EXECUTABLE="$sniper_executable" /usr/bin/awk '
    BEGIN { exe=ENVIRON["SNIPER_EXECUTABLE"] }
    {
      pid=$1
      sub(/^[[:space:]]*[0-9]+[[:space:]]+/, "", $0)
      if (pid ~ /^[0-9]+$/ && index($0, exe) == 1) print pid
    }
  '
}
launch_health_check() {
  before_pids="$(matching_sniper_pids)"
  if ! /usr/bin/open -n "$bundle"; then
    return 1
  fi
  launch_attempts=0
  while [ "$launch_attempts" -lt 50 ]; do
    after_pids="$(matching_sniper_pids)"
    for candidate_pid in $after_pids; do
      found_before=0
      for before_pid in $before_pids; do
        if [ "$candidate_pid" = "$before_pid" ]; then
          found_before=1
          break
        fi
      done
      if [ "$found_before" -eq 0 ]; then
        sleep 2
        matching_sniper_pids | /usr/bin/grep -qx "$candidate_pid"
        return $?
      fi
    done
    launch_attempts=$((launch_attempts + 1))
    sleep 0.2
  done
  log_installer "launch health check timed out"
  return 1
}
log_installer "waiting for old process $pid to exit"
wait_attempts=0
while kill -0 "$pid" 2>/dev/null; do
  wait_attempts=$((wait_attempts + 1))
  if [ "$wait_attempts" -ge 150 ]; then
    log_installer "timed out waiting for old process $pid"
    log_installer "update failed: Sniper did not quit in time."
    rm -rf "$tmp"
    exit 1
  fi
  sleep 0.2
done
sleep 0.5
if [ -e "$backup" ]; then
  if ! remove_sniper_backup_dir "$backup"; then
    give_up "$backup is in the way."
  fi
fi
if [ -e "$bundle" ]; then
  if ! mv "$bundle" "$backup"; then
    log_installer "failed to move existing app bundle to backup"
    give_up "Sniper.app could not be replaced. It may be locked."
  fi
fi
log_installer "installing staged app"
reason="The new version could not be copied."
if /usr/bin/ditto "$staged" "$bundle" && /usr/bin/codesign --verify --deep --strict "$bundle"; then
  installed_bundle_id="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$bundle/Contents/Info.plist" 2>/dev/null || true)"
  installed_executable="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$bundle/Contents/Info.plist" 2>/dev/null || true)"
  installed_version="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$bundle/Contents/Info.plist" 2>/dev/null || true)"
  case "$installed_version" in
    v*|V*) installed_version="${installed_version#?}" ;;
  esac
  installed_team=""
  if [ -n "$expected_team" ]; then
    installed_team="$(/usr/bin/codesign -dv --verbose=4 "$bundle" 2>&1 | /usr/bin/awk -F= '/^TeamIdentifier=/{print $2; exit}')"
  fi
  if [ "$installed_bundle_id" = "com.sm1ee.sniper" ] && \
    [ "$installed_executable" = "Sniper" ] && \
    [ "$installed_version" = "$expected_version" ] && \
    { [ -z "$expected_team" ] || [ "$installed_team" = "$expected_team" ]; } && \
    { [ -z "$expected_team" ] || /usr/sbin/spctl --assess --type execute "$bundle"; }; then
    if launch_health_check; then
      log_installer "update installed and launched successfully"
      remove_sniper_backup_dir "$backup" || log_installer "leaving previous app backup at $backup"
      rm -rf "$tmp"
      exit 0
    fi
    log_installer "launch health check failed"
    reason="The new version did not start."
  else
    log_installer "installed app validation failed"
    reason="The new version did not pass its check."
  fi
else
  log_installer "failed to copy or verify staged app"
fi
if [ -e "$bundle" ]; then
  if ! remove_sniper_app_dir "$bundle"; then
    give_up "$reason The version before it is in $backup."
  fi
fi
if [ -e "$backup" ]; then
  if mv "$backup" "$bundle"; then
    log_installer "restored previous app bundle after update failure"
  else
    log_installer "failed to restore previous app bundle"
    give_up "$reason The version before it is in $backup."
  fi
fi
log_installer "self-update installer failed"
give_up "$reason"
"#
}

/// Whether the installer of an update opened this app and still looks whether
/// it stays open. The version before it is then beside it, under the
/// installer's process number, and comes back only if this one ends.
#[cfg(target_os = "macos")]
pub fn update_installer_is_watching() -> bool {
    std::env::current_exe()
        .is_ok_and(|exe| exe.ancestors().nth(3).is_some_and(installer_watches_bundle))
}

#[cfg(target_os = "macos")]
fn installer_watches_bundle(bundle: &Path) -> bool {
    let (Some(folder), Some(name)) = (bundle.parent(), bundle.file_name()) else {
        return false;
    };
    let backup = format!("{}.previous.", name.to_string_lossy());
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix(&backup)?.parse::<libc::pid_t>().ok())
                // SAFETY: signal 0 only asks whether the process is there.
                .is_some_and(|pid| pid > 0 && unsafe { libc::kill(pid, 0) } == 0)
        })
}

/// Why the last update failed, from the installer's log, when its last line
/// says so. Installers before this one ended without a reason.
fn failed_update_reason(log: &str) -> Option<&str> {
    log.trim_end()
        .lines()
        .last()?
        .strip_prefix("sniper-installer: update failed: ")
}

/// The same once: the log then says that it was told.
fn take_update_failure(data_dir: &Path) -> Option<String> {
    let path = self_update_installer_log_path(data_dir);
    let log = fs::read(&path).ok()?;
    let reason = failed_update_reason(&String::from_utf8_lossy(&log))?.to_owned();
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .and_then(|mut log| writeln!(log, "told"))
        .ok()?;
    Some(reason)
}

fn verify_app_signature(app_path: &Path, label: &str) -> Result<()> {
    let output = std::process::Command::new(CODESIGN_PATH)
        .args(["--verify", "--deep", "--strict"])
        .arg(app_path)
        .output()
        .with_context(|| format!("failed to verify {label} signature"))?;
    if output.status.success() {
        return Ok(());
    }
    anyhow::bail!(
        "{label} signature verification failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assess_app_gatekeeper(app_path: &Path, label: &str) -> Result<()> {
    let output = std::process::Command::new(SPCTL_PATH)
        .args(["--assess", "--type", "execute"])
        .arg(app_path)
        .output()
        .with_context(|| format!("failed to assess {label} with Gatekeeper"))?;
    if output.status.success() {
        return Ok(());
    }
    anyhow::bail!(
        "{label} Gatekeeper assessment failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn verify_app_identity(app_path: &Path, expected_version: &str, label: &str) -> Result<()> {
    let plist_path = app_path.join("Contents/Info.plist");
    let bundle_id = read_info_plist_value(&plist_path, "CFBundleIdentifier")?;
    if bundle_id != EXPECTED_APP_BUNDLE_IDENTIFIER {
        anyhow::bail!(
            "{label} bundle identifier mismatch: expected {}, got {}",
            EXPECTED_APP_BUNDLE_IDENTIFIER,
            bundle_id
        );
    }

    let executable = read_info_plist_value(&plist_path, "CFBundleExecutable")?;
    if executable != EXPECTED_APP_EXECUTABLE {
        anyhow::bail!(
            "{label} executable mismatch: expected {}, got {}",
            EXPECTED_APP_EXECUTABLE,
            executable
        );
    }

    let version = normalize_version_text(&read_info_plist_value(
        &plist_path,
        "CFBundleShortVersionString",
    )?);
    let expected_version = normalize_version_text(expected_version);
    if version != expected_version {
        anyhow::bail!(
            "{label} version mismatch: expected {}, got {}",
            expected_version,
            version
        );
    }

    Ok(())
}

fn verify_app_executable_arch_for_release_asset(
    app_path: &Path,
    asset_name: &str,
    label: &str,
) -> Result<()> {
    for executable in [EXPECTED_APP_EXECUTABLE, EXPECTED_BUNDLED_CLI_EXECUTABLE] {
        let executable_path = app_path.join("Contents/MacOS").join(executable);
        let output = std::process::Command::new(LIPO_PATH)
            .args(["-archs"])
            .arg(&executable_path)
            .output()
            .with_context(|| {
                format!(
                    "failed to inspect {label} {executable} architecture at {}",
                    executable_path.display()
                )
            })?;
        if !output.status.success() {
            anyhow::bail!(
                "failed to inspect {label} {executable} architecture: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let archs = String::from_utf8_lossy(&output.stdout);
        let archs: Vec<&str> = archs.split_whitespace().collect();
        if !release_asset_archs_match_binary_archs(asset_name, &archs) {
            anyhow::bail!(
                "{label} {executable} architecture {:?} does not match release asset {}",
                archs,
                asset_name
            );
        }
    }
    Ok(())
}

fn release_asset_archs_match_binary_archs(asset_name: &str, binary_archs: &[&str]) -> bool {
    let Some(asset_arch) = release_asset_arch_tag(asset_name) else {
        return false;
    };
    let has_arm64 = binary_archs
        .iter()
        .any(|arch| release_asset_arch_tag_from_alias(arch) == Some(ReleaseAssetArchTag::Arm64));
    let has_x86_64 = binary_archs
        .iter()
        .any(|arch| release_asset_arch_tag_from_alias(arch) == Some(ReleaseAssetArchTag::X86_64));
    match asset_arch {
        ReleaseAssetArchTag::Arm64 => has_arm64,
        ReleaseAssetArchTag::X86_64 => has_x86_64,
        ReleaseAssetArchTag::Universal => has_arm64 && has_x86_64,
    }
}

fn verify_app_signing_team_matches(downloaded_app: &Path, current_app: &Path) -> Result<()> {
    let current_team = app_signing_team_identifier(current_app, "current app")?;
    let downloaded_team = app_signing_team_identifier(downloaded_app, "downloaded app")?;
    signing_team_update_verdict(current_team, downloaded_team)
}

/// Decide whether a self-update is allowed based on the current and downloaded
/// app signing teams. A Developer-ID install (Some team) must receive a matching
/// signed update. An ad-hoc install (None team) cannot pin a team on its updates,
/// so it accepts ad-hoc updates instead of bricking self-update.
fn signing_team_update_verdict(
    current_team: Option<String>,
    downloaded_team: Option<String>,
) -> Result<()> {
    match (current_team, downloaded_team) {
        (Some(current), Some(downloaded)) if current == downloaded => Ok(()),
        (Some(current), Some(downloaded)) => {
            anyhow::bail!(
                "downloaded app signing team mismatch: expected {current}, got {downloaded}"
            )
        }
        (Some(current), None) => {
            anyhow::bail!("downloaded app is missing signing team identifier {current}")
        }
        (None, _) => {
            tracing::warn!(
                "current app has no signing team identifier (ad-hoc install); accepting ad-hoc self-update"
            );
            Ok(())
        }
    }
}

fn allow_ad_hoc_self_update() -> bool {
    std::env::var("SNIPER_ALLOW_ADHOC_SELF_UPDATE").as_deref() == Ok("1")
}

fn app_signing_team_identifier(app_path: &Path, label: &str) -> Result<Option<String>> {
    let output = std::process::Command::new(CODESIGN_PATH)
        .args(["-dv", "--verbose=4"])
        .arg(app_path)
        .output()
        .with_context(|| format!("failed to inspect {label} signature"))?;
    if !output.status.success() {
        anyhow::bail!(
            "failed to inspect {label} signature: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(parse_codesign_team_identifier(&String::from_utf8_lossy(
        &output.stderr,
    )))
}

fn parse_codesign_team_identifier(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        line.strip_prefix("TeamIdentifier=")
            .map(str::trim)
            .filter(|value| !value.is_empty() && *value != "not set")
            .map(ToOwned::to_owned)
    })
}

fn read_info_plist_value(plist_path: &Path, key: &str) -> Result<String> {
    let command = format!("Print :{key}");
    let output = std::process::Command::new(PLIST_BUDDY_PATH)
        .args(["-c", command.as_str()])
        .arg(plist_path)
        .output()
        .with_context(|| format!("failed to read {key} from {}", plist_path.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "failed to read {key} from {}: {}",
            plist_path.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn normalize_version_text(value: &str) -> String {
    value.trim().trim_start_matches(['v', 'V']).to_string()
}

fn parse_version(value: &str) -> Option<Version> {
    Version::parse(&normalize_version_text(value)).ok()
}

fn ensure_release_is_newer(current: &str, latest: &str) -> Result<()> {
    if is_newer_version(current, latest) {
        return Ok(());
    }
    anyhow::bail!("latest release {latest} is not newer than current version {current}");
}

fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_version(current), parse_version(latest)) {
        (Some(current), Some(latest)) => latest > current,
        _ => false,
    }
}

fn app_release_http_client(error_context: &'static str) -> Result<reqwest::Client> {
    let builder = reqwest::Client::builder()
        .use_rustls_tls()
        .connect_timeout(APP_RELEASE_CONNECT_TIMEOUT)
        .read_timeout(APP_RELEASE_READ_TIMEOUT)
        .user_agent(format!(
            "Sniper/{} (+{})",
            env!("CARGO_PKG_VERSION"),
            APP_RELEASES_URL
        ));
    let builder = if release_proxy_env_targets_loopback() {
        builder.no_proxy()
    } else {
        builder
    };
    builder.build().context(error_context)
}

pub(crate) fn release_proxy_env_targets_loopback() -> bool {
    ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .filter_map(|key| env::var(key).ok())
        .any(|value| proxy_url_targets_loopback(&value))
}

fn proxy_url_targets_loopback(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() {
        return false;
    }
    let parsed = if value.contains("://") {
        url::Url::parse(value)
    } else {
        url::Url::parse(&format!("http://{value}"))
    };
    let Ok(parsed) = parsed else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .map(|addr| addr.is_loopback())
            .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::{
        browser_sends_to, ensure_release_is_newer, find_update_app_bundle,
        find_update_app_bundle_in_mounts, native_release_asset_arch,
        open_self_update_installer_log, parse_codesign_team_identifier,
        parse_hdiutil_attach_output, proxy_url_targets_loopback,
        release_asset_archs_match_binary_archs, release_asset_matches_arch,
        release_proxy_env_targets_loopback, release_query_failure, release_update_available,
        select_release_dmg_asset, self_update_bundle_is_writable, self_update_installer_log_path,
        signing_team_update_verdict, take_update_failure, update_installer_script,
        validate_downloaded_update_size, validate_self_update_app_bundle_path, AppState,
        GitHubAsset, GitHubRelease, UpdateArtifactGuard, CODESIGN_PATH, DITTO_PATH, HDIUTIL_PATH,
        LIPO_PATH, PLIST_BUDDY_PATH, SH_PATH, SPCTL_PATH,
    };
    #[cfg(target_os = "macos")]
    use super::{verify_app_identity, EXPECTED_APP_BUNDLE_IDENTIFIER, EXPECTED_APP_EXECUTABLE};
    use crate::config::AppConfig;
    use crate::event_log::EventLevel;
    use crate::fuzzer::{FuzzerAttackRecord, FuzzerAttackStatus};
    use crate::match_replace::{MatchReplaceRule, MatchReplaceScope, MatchReplaceTarget};
    use crate::model::WebSocketSessionRecord;
    use crate::model::{BodyEncoding, EditableRequest, MessageRecord, TransactionRecord};
    use crate::workspace::{
        ReplayTabState, ReplayWorkspaceState, WorkspaceReplaceError, WorkspaceStateSnapshot,
    };
    use std::fs;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn asset(name: &str) -> GitHubAsset {
        GitHubAsset {
            name: name.to_string(),
            browser_download_url: format!("https://example.test/{name}"),
            size: Some(1),
        }
    }

    fn release(tag_name: &str, assets: Vec<GitHubAsset>) -> GitHubRelease {
        GitHubRelease {
            tag_name: tag_name.to_string(),
            html_url: format!("https://example.test/releases/{tag_name}"),
            assets,
        }
    }

    #[test]
    fn update_asset_selection_prefers_native_arch_dmg() {
        let native = native_release_asset_arch();
        let other = if native == "arm64" { "x86_64" } else { "arm64" };
        let assets = vec![
            asset(&format!("Sniper-0.2.4-{other}.dmg")),
            asset(&format!("Sniper-0.2.4-{native}.dmg")),
        ];

        let selected = select_release_dmg_asset(&assets, "v0.2.4").unwrap();

        assert!(selected.name.contains(native));
    }

    #[test]
    fn release_asset_arch_matching_accepts_common_aliases() {
        assert!(release_asset_matches_arch("Sniper-0.2.4-x64.dmg", "x86_64"));
        assert!(release_asset_matches_arch(
            "Sniper-0.2.4-amd64.dmg",
            "x86_64"
        ));
        assert!(release_asset_matches_arch(
            "Sniper-0.2.4-aarch64.dmg",
            "arm64"
        ));
        assert!(!release_asset_matches_arch(
            "Sniper-0.2.4-arm64.dmg",
            "x86_64"
        ));
    }

    #[test]
    fn release_asset_arch_matching_rejects_misleading_tokens() {
        assert!(!release_asset_matches_arch(
            "Sniper-0.2.4-not-arm64.dmg",
            "arm64"
        ));
        assert!(!release_asset_matches_arch(
            "Sniper-0.2.4-arm64-copy.dmg",
            "arm64"
        ));
        assert!(!release_asset_matches_arch(
            "Other-0.2.4-arm64.dmg",
            "arm64"
        ));
        assert!(!release_asset_matches_arch(
            "Sniper-0.2.4+build-arm64.dmg",
            "arm64"
        ));
    }

    #[test]
    fn self_update_system_tool_paths_are_absolute() {
        for path in [
            HDIUTIL_PATH,
            DITTO_PATH,
            CODESIGN_PATH,
            SPCTL_PATH,
            PLIST_BUDDY_PATH,
            LIPO_PATH,
            SH_PATH,
        ] {
            assert!(path.starts_with('/'), "{path} should be absolute");
        }
    }

    #[test]
    fn self_update_parses_hdiutil_attach_plist_mounts_and_detach_targets() {
        let output = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>system-entities</key>
  <array>
    <dict>
      <key>dev-entry</key>
      <string>/dev/disk4</string>
    </dict>
    <dict>
      <key>dev-entry</key>
      <string>/dev/disk4s1</string>
      <key>mount-point</key>
      <string>/Volumes/Sniper 0.2.5</string>
    </dict>
  </array>
</dict>
</plist>
"#;

        let info = parse_hdiutil_attach_output(output).unwrap();

        assert_eq!(info.mount_points, vec!["/Volumes/Sniper 0.2.5"]);
        assert_eq!(
            info.detach_targets,
            vec!["/dev/disk4", "/Volumes/Sniper 0.2.5", "/dev/disk4s1"]
        );
    }

    #[test]
    fn self_update_tracks_detach_targets_without_mount_point() {
        let output = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>system-entities</key>
  <array>
    <dict>
      <key>dev-entry</key>
      <string>/dev/disk4s1</string>
    </dict>
  </array>
</dict>
</plist>
"#;

        let info = parse_hdiutil_attach_output(output).unwrap();

        assert!(info.mount_points.is_empty());
        assert_eq!(info.detach_targets, vec!["/dev/disk4s1"]);
        assert!(find_update_app_bundle_in_mounts(&info.mount_points)
            .unwrap_err()
            .to_string()
            .contains("could not find DMG mount point"));
    }

    #[test]
    fn release_asset_arch_matching_requires_binary_arch_compatibility() {
        assert!(release_asset_archs_match_binary_archs(
            "Sniper-0.2.5-arm64.dmg",
            &["arm64"]
        ));
        assert!(release_asset_archs_match_binary_archs(
            "Sniper-0.2.5-arm64.dmg",
            &["x86_64", "arm64"]
        ));
        assert!(!release_asset_archs_match_binary_archs(
            "Sniper-0.2.5-arm64.dmg",
            &["x86_64"]
        ));
        assert!(release_asset_archs_match_binary_archs(
            "Sniper-0.2.5-universal.dmg",
            &["x86_64", "arm64"]
        ));
        assert!(!release_asset_archs_match_binary_archs(
            "Sniper-0.2.5-universal.dmg",
            &["arm64"]
        ));
        assert!(!release_asset_archs_match_binary_archs(
            "Sniper-0.2.5.dmg",
            &["x86_64", "arm64"]
        ));
    }

    #[test]
    fn update_asset_selection_falls_back_to_universal_dmg() {
        let assets = vec![
            asset("Sniper-0.2.4.zip"),
            asset("Sniper-0.2.4-universal.dmg"),
        ];

        let selected = select_release_dmg_asset(&assets, "v0.2.4").unwrap();

        assert_eq!(selected.name, "Sniper-0.2.4-universal.dmg");
    }

    #[test]
    fn update_asset_selection_ignores_stale_native_asset_for_latest_tag() {
        let native = native_release_asset_arch();
        let assets = vec![
            asset(&format!("Sniper-0.2.4-{native}.dmg")),
            asset("Sniper-0.2.5-universal.dmg"),
        ];

        let selected = select_release_dmg_asset(&assets, "v0.2.5").unwrap();

        assert_eq!(selected.name, "Sniper-0.2.5-universal.dmg");
    }

    #[test]
    fn update_asset_selection_prefers_current_native_over_current_universal() {
        let native = native_release_asset_arch();
        let assets = vec![
            asset("Sniper-0.2.5-universal.dmg"),
            asset(&format!("Sniper-0.2.5-{native}.dmg")),
        ];

        let selected = select_release_dmg_asset(&assets, "v0.2.5").unwrap();

        assert_eq!(selected.name, format!("Sniper-0.2.5-{native}.dmg"));
    }

    #[test]
    fn update_asset_selection_rejects_misleading_universal_dmg() {
        let assets = vec![
            asset("Sniper-0.2.4.zip"),
            asset("Sniper-0.2.4-not-universal.dmg"),
        ];

        assert!(select_release_dmg_asset(&assets, "v0.2.4").is_none());
    }

    #[test]
    fn self_update_bundle_eligibility_rejects_dmg_and_translocation_paths() {
        assert!(!self_update_bundle_is_writable(Path::new(
            "/Volumes/Sniper/Sniper.app"
        )));
        assert!(!self_update_bundle_is_writable(Path::new(
            "/private/var/folders/xx/AppTranslocation/123/Sniper.app"
        )));
    }

    #[test]
    fn self_update_bundle_eligibility_accepts_writable_parent() {
        let root = std::env::temp_dir().join(format!(
            "sniper-self-update-eligibility-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let app = root.join("Sniper.app");

        assert!(self_update_bundle_is_writable(&app));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn update_asset_selection_rejects_explicit_non_native_arch_dmg() {
        let native = native_release_asset_arch();
        let other = if native == "arm64" { "x86_64" } else { "arm64" };
        let assets = vec![
            asset("Sniper-0.2.4.zip"),
            asset(&format!("Sniper-0.2.4-{other}.dmg")),
        ];

        assert!(select_release_dmg_asset(&assets, "v0.2.4").is_none());
    }

    #[test]
    fn update_asset_selection_rejects_unsuffixed_dmg_fallback() {
        let native = native_release_asset_arch();
        let other = if native == "arm64" { "x86_64" } else { "arm64" };
        let assets = vec![
            asset("Sniper-0.2.4.dmg"),
            asset(&format!("Sniper-0.2.4-{other}.dmg")),
        ];

        assert!(select_release_dmg_asset(&assets, "v0.2.4").is_none());
    }

    #[test]
    fn self_update_release_gate_requires_newer_version() {
        assert!(ensure_release_is_newer("0.2.4", "v0.2.5").is_ok());
        assert!(ensure_release_is_newer("0.2.4", "0.2.4").is_err());
        assert!(ensure_release_is_newer("0.2.4", "v0.2.3").is_err());
    }

    #[test]
    fn signing_team_verdict_allows_adhoc_and_pins_developer_id() {
        let team = |s: &str| Some(s.to_string());
        // Developer-ID install: update must carry the same team.
        assert!(signing_team_update_verdict(team("ABC123"), team("ABC123")).is_ok());
        assert!(signing_team_update_verdict(team("ABC123"), team("XYZ789")).is_err());
        assert!(signing_team_update_verdict(team("ABC123"), None).is_err());
        // Ad-hoc install (no team): accepts ad-hoc updates so self-update is not bricked.
        assert!(signing_team_update_verdict(None, None).is_ok());
        assert!(signing_team_update_verdict(None, team("ABC123")).is_ok());
    }

    #[test]
    fn update_available_requires_newer_native_compatible_dmg() {
        let native = native_release_asset_arch();
        let other = if native == "arm64" { "x86_64" } else { "arm64" };

        assert!(!release_update_available(
            "0.2.4",
            &release("v0.2.5", vec![asset(&format!("Sniper-0.2.5-{other}.dmg"))])
        ));
        assert!(!release_update_available(
            "0.2.4",
            &release("v0.2.5", vec![asset("Sniper-0.2.5.zip")])
        ));
        assert!(!release_update_available(
            "0.2.4",
            &release("v0.2.4", vec![asset(&format!("Sniper-0.2.4-{native}.dmg"))])
        ));
        assert!(release_update_available(
            "0.2.4",
            &release("v0.2.5", vec![asset(&format!("Sniper-0.2.5-{native}.dmg"))])
        ));
        assert!(release_update_available(
            "0.2.4",
            &release("v0.2.5", vec![asset("Sniper-0.2.5-universal.dmg")])
        ));
    }

    #[test]
    fn a_release_check_github_refused_says_why() {
        use reqwest::StatusCode;

        let limit = Some("GitHub's request limit was reached. Try again later.".to_string());
        assert_eq!(release_query_failure(StatusCode::OK, Some("59")), None);
        assert_eq!(
            release_query_failure(StatusCode::FORBIDDEN, Some("0")),
            limit
        );
        assert_eq!(
            release_query_failure(StatusCode::TOO_MANY_REQUESTS, None),
            limit
        );
        // A 403 with requests left is a refusal for some other reason.
        assert_eq!(
            release_query_failure(StatusCode::FORBIDDEN, Some("12")).as_deref(),
            Some("GitHub answered 403 Forbidden.")
        );
        assert_eq!(
            release_query_failure(StatusCode::BAD_GATEWAY, None).as_deref(),
            Some("GitHub answered 502 Bad Gateway.")
        );
    }

    #[test]
    fn self_update_download_size_validation_rejects_mismatches() {
        validate_downloaded_update_size(100, Some(100), Some(100)).unwrap();
        validate_downloaded_update_size(100, None, Some(100)).unwrap();

        assert!(validate_downloaded_update_size(99, Some(100), Some(99))
            .unwrap_err()
            .to_string()
            .contains("Content-Length"));
        assert!(validate_downloaded_update_size(101, Some(100), Some(101))
            .unwrap_err()
            .to_string()
            .contains("Content-Length"));
        assert!(validate_downloaded_update_size(100, None, Some(101))
            .unwrap_err()
            .to_string()
            .contains("release metadata"));
    }

    #[test]
    fn self_update_app_discovery_requires_exactly_one_sniper_app() {
        let root = std::env::temp_dir().join(format!(
            "sniper-update-app-discovery-{}",
            uuid::Uuid::new_v4()
        ));
        let sniper_app = root.join("Sniper.app");
        fs::create_dir_all(&sniper_app).unwrap();

        assert_eq!(find_update_app_bundle(&root).unwrap(), sniper_app);

        fs::create_dir_all(root.join("Other.app")).unwrap();
        assert!(find_update_app_bundle(&root)
            .unwrap_err()
            .to_string()
            .contains("exactly one"));

        fs::remove_dir_all(root.join("Other.app")).unwrap();
        fs::rename(&sniper_app, root.join("Other.app")).unwrap();
        assert!(find_update_app_bundle(&root)
            .unwrap_err()
            .to_string()
            .contains("Sniper.app"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn self_update_requires_current_app_bundle_named_sniper_app() {
        let root = std::env::temp_dir().join(format!(
            "sniper-current-app-bundle-{}",
            uuid::Uuid::new_v4()
        ));
        let sniper_app = root.join("Sniper.app");
        let renamed_app = root.join("Sniper Beta.app");
        fs::create_dir_all(sniper_app.join("Contents/MacOS")).unwrap();
        fs::create_dir_all(renamed_app.join("Contents/MacOS")).unwrap();

        validate_self_update_app_bundle_path(&sniper_app).unwrap();
        assert!(validate_self_update_app_bundle_path(&renamed_app)
            .unwrap_err()
            .to_string()
            .contains("Sniper.app"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn updater_proxy_loopback_detection_accepts_common_local_forms() {
        assert!(proxy_url_targets_loopback("http://127.0.0.1:8080"));
        assert!(proxy_url_targets_loopback("localhost:8080"));
        assert!(proxy_url_targets_loopback("http://[::1]:8080"));
        assert!(!proxy_url_targets_loopback(
            "http://proxy.example.test:8080"
        ));
        assert!(!proxy_url_targets_loopback(""));
    }

    #[test]
    fn release_proxy_loopback_detection_uses_https_relevant_proxy_env() {
        let _guard = ENV_LOCK.lock().unwrap();
        let keys = [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ];
        let previous = keys
            .iter()
            .map(|key| (*key, std::env::var_os(key)))
            .collect::<Vec<_>>();
        for key in keys {
            std::env::remove_var(key);
        }

        std::env::set_var("HTTP_PROXY", "http://127.0.0.1:8080");
        std::env::set_var("HTTPS_PROXY", "http://corp.proxy.example:3128");
        assert!(!release_proxy_env_targets_loopback());

        std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:8443");
        assert!(release_proxy_env_targets_loopback());

        std::env::remove_var("HTTPS_PROXY");
        std::env::set_var("ALL_PROXY", "localhost:9000");
        assert!(release_proxy_env_targets_loopback());

        for (key, value) in previous {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }

    #[tokio::test]
    async fn creating_a_session_without_activating_moves_nothing() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-create-inactive-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let before = state.session().await;

        let created = state
            .create_inactive_session(Some("agent".to_string()))
            .await
            .unwrap();

        assert!(!created.active);
        assert_eq!(created.name, "agent");
        assert_eq!(state.sessions.active_session_id(), before.id());
        assert!(Arc::ptr_eq(&state.session().await, &before));
        let listed = state.list_sessions().await;
        assert!(listed.iter().any(|s| s.id == created.id && !s.active));
        assert!(listed.iter().any(|s| s.id == before.id() && s.active));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn self_update_guard_rejects_concurrent_updates() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-update-guard-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();

        let first = state.begin_self_update().unwrap();
        assert!(state.begin_self_update().is_err());
        drop(first);
        assert!(state.begin_self_update().is_ok());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn self_update_guard_stays_latched_after_restart_is_pending() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-update-latched-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();

        let mut first = state.begin_self_update().unwrap();
        first.keep_latched();
        drop(first);

        assert!(state.begin_self_update().is_err());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn self_update_prepare_failure_restore_restarts_proxy_listener() {
        let _global_proxy_work = crate::proxy::GLOBAL_PROXY_WORK_TEST_LOCK.lock().await;
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-update-restore-proxy-{}",
            uuid::Uuid::new_v4()
        ));
        let state = std::sync::Arc::new(
            AppState::new(AppConfig {
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 100,
                max_transaction_entries: 100,
                body_preview_bytes: 4096,
                data_dir: data_dir.clone(),
            })
            .unwrap(),
        );

        crate::proxy::rebind_proxy(
            std::sync::Arc::clone(&state),
            state.get_active_proxy_addr().await,
        )
        .await
        .unwrap();
        let proxy_addr = state.get_active_proxy_addr().await;
        assert!(state.is_proxy_online());

        state.prepare_for_self_update_shutdown().await.unwrap();
        assert!(!state.is_proxy_online());

        state.resume_after_cancelled_shutdown().await;
        assert!(state.is_proxy_online());
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            tokio::net::TcpStream::connect(proxy_addr),
        )
        .await
        .expect("proxy listener should accept connections after restore")
        .expect("proxy listener should be reachable after restore");

        state.abort_proxy_task().await;
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn activating_session_updates_active_context_metadata_before_persist() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-activate-session-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let created = state
            .create_session(Some("Review".to_string()))
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;

        let activated = state.activate_session(created.id).await.unwrap();
        let touched_last_opened_at = activated.last_opened_at;
        state.persist_active_session().await.unwrap();
        let summary = state
            .list_sessions()
            .await
            .into_iter()
            .find(|session| session.id == created.id)
            .unwrap();

        assert_eq!(summary.last_opened_at, touched_last_opened_at);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    fn rename_session_test_state() -> (std::path::PathBuf, AppState) {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-state-rename-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        (data_dir, state)
    }

    // A session's journals stay after a quit, so each start read its whole
    // history again, and the window waited for that.
    #[tokio::test]
    async fn a_start_counts_a_session_again_only_when_its_journals_have_more() {
        let listed = |state: &AppState, id| state.sessions.summary(id).unwrap().request_count;
        for before in ["a quit", "a crash", "a load", "a save"] {
            let (data_dir, state) = rename_session_test_state();
            let config = state.config.clone();
            let first = state.sessions.active_session_id();
            let id = state.sessions.create_session(None).unwrap().id;
            let session = state.session_context_for_id(id).await.unwrap();
            let message = MessageRecord::from_headers_and_body(&Default::default(), b"", 16);
            let record = TransactionRecord::http(
                chrono::Utc::now(),
                "GET".into(),
                "http".into(),
                "example.com".into(),
                "/".into(),
                Some(200),
                1,
                message,
                None,
                Vec::new(),
                None,
                None,
            );
            let other = uuid::Uuid::new_v4().to_string();
            let own = record.id.to_string();
            session.store.insert(record).await;
            session.store.settle_journal().await.unwrap();
            let journal = session.storage_dir().join("transactions.journal");
            let line = fs::read_to_string(&journal).unwrap();
            if before != "a crash" {
                state.persist_other_loaded_sessions().await.unwrap();
            }
            if before == "a save" {
                // As when the quit is cancelled.
                state.activate_session(id).await.unwrap();
                state.persist_active_session().await.unwrap();
                state.activate_session(first).await.unwrap();
            }
            drop((session, state));

            if ["a quit", "a crash"].contains(&before) {
                if before == "a crash" {
                    assert_eq!(listed(&AppState::new(config.clone()).unwrap(), id), 1);
                }
                // No start reads this session, or it would put the number right.
                let registry = data_dir.join("sessions/registry.json");
                let mut held: serde_json::Value =
                    serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
                for session in held["sessions"].as_array_mut().unwrap() {
                    if session["id"] == id.to_string() {
                        session["request_count"] = serde_json::json!(77);
                    }
                }
                fs::write(&registry, serde_json::to_vec(&held).unwrap()).unwrap();
                assert_eq!(
                    listed(&AppState::new(config.clone()).unwrap(), id),
                    77,
                    "{before}"
                );
                fs::write(&journal, format!("{line}{}", line.replace(&own, &other))).unwrap();
            } else {
                if before == "a load" {
                    let state = AppState::new(config.clone()).unwrap();
                    state.session_context_for_id(id).await.unwrap();
                }
                // Emptied, and then as long again with another request.
                assert_eq!(fs::metadata(&journal).unwrap().len(), 0, "{before}");
                fs::write(&journal, line.replace(&own, &other)).unwrap();
            }
            assert_eq!(listed(&AppState::new(config).unwrap(), id), 2, "{before}");
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    // A window tells by this time what the start of Sniper said itself.
    #[tokio::test]
    async fn what_a_start_says_is_later_than_its_time() {
        let (data_dir, state) = rename_session_test_state();
        let config = state.config.clone();
        let history = state.session().await.storage_dir().join("tcp-history");
        fs::create_dir_all(&history).unwrap();
        fs::write(history.join(format!("{}.json", uuid::Uuid::new_v4())), b"{").unwrap();
        drop(state);
        let before = chrono::Utc::now();
        let state = AppState::new(config).unwrap();
        let said = state.session().await.event_log.list(None).await[0].captured_at;
        let info = serde_json::to_value(state.runtime_info().await).unwrap();
        let started: chrono::DateTime<chrono::Utc> =
            serde_json::from_value(info["started_at"].clone()).unwrap();
        assert!(before <= started && started <= said, "{started} {said}");
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn rename_finalization_failure_updates_active_context_before_error() {
        let (data_dir, state) = rename_session_test_state();
        let context = state.session().await;
        let before = context.summary(true);
        state
            .sessions
            .fail_next_rename(crate::session::SessionRenameFault::AfterReplacement);
        assert!(state
            .rename_session(before.id, "After".to_owned())
            .await
            .unwrap_err()
            .to_string()
            .contains("finalization"));
        assert_eq!(context.summary(true).name, "After");
        assert_eq!(state.active_session_summary().await.name, "After");
        state.persist_active_session().await.unwrap();
        let config = state.config.clone();
        drop(context);
        drop(state);
        let restarted = AppState::new(config).unwrap();
        let summary = restarted.active_session_summary().await;
        assert_eq!(summary.id, before.id);
        assert_eq!(summary.name, "After");
        assert_eq!(summary.storage_path, before.storage_path);
        drop(restarted);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[tokio::test]
    async fn rename_failure_keeps_all_inactive_caches_coherent() {
        for after_replacement in [false, true] {
            let (data_dir, state) = rename_session_test_state();
            let original = state.session().await;
            let before = original.summary(true);
            let second = state
                .create_session(Some("Second".to_owned()))
                .await
                .unwrap();
            // Keep distinct writable and read-only contexts cached together.
            state.session_contexts.lock().await.remove(&before.id);
            let read_only = state.read_session_context_for_id(before.id).await.unwrap();
            state
                .session_contexts
                .lock()
                .await
                .insert(before.id, original.clone());
            assert!(!std::sync::Arc::ptr_eq(&original, &read_only));
            let fault = if after_replacement {
                crate::session::SessionRenameFault::AfterReplacement
            } else {
                crate::session::SessionRenameFault::BeforeReplacement
            };
            let registry_path = data_dir.join("sessions/registry.json");
            let disk_before = std::fs::read(&registry_path).unwrap();
            state.sessions.fail_next_rename(fault);
            assert!(state
                .rename_session(before.id, "After".to_owned())
                .await
                .is_err());
            let expected = if after_replacement {
                "After"
            } else {
                &before.name
            };
            assert_eq!(original.summary(false).name, expected);
            assert_eq!(read_only.summary(false).name, expected);
            assert_eq!(
                state
                    .list_sessions()
                    .await
                    .iter()
                    .find(|s| s.id == before.id)
                    .unwrap()
                    .name,
                expected
            );
            if !after_replacement {
                assert_eq!(std::fs::read(&registry_path).unwrap(), disk_before);
            }
            let disk: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
            assert_eq!(
                disk["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|s| s["id"] == before.id.to_string())
                    .unwrap()["name"],
                expected
            );
            state.persist_session_context(&original).await.unwrap();
            assert_eq!(state.active_session_summary().await.id, second.id);
            let config = state.config.clone();
            drop(original);
            drop(read_only);
            drop(state);
            let restarted = AppState::new(config).unwrap();
            let summary = restarted
                .list_sessions()
                .await
                .into_iter()
                .find(|s| s.id == before.id)
                .unwrap();
            assert_eq!(summary.name, expected);
            assert_eq!(summary.storage_path, before.storage_path);
            assert_eq!(summary.created_at, before.created_at);
            // Faults are one-shot and normal persistence remains available.
            restarted
                .rename_session(before.id, "Retry".to_owned())
                .await
                .unwrap();
            drop(restarted);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[tokio::test]
    async fn listed_sessions_report_their_size_and_the_loaded_one_its_live_overview() {
        let (data_dir, state) = rename_session_test_state();
        let context = state.session().await;
        let message = crate::model::MessageRecord {
            headers: Vec::new(),
            body_preview: String::new(),
            body_encoding: crate::model::BodyEncoding::Utf8,
            body_size: 0,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: None,
            content_decoded: false,
        };
        let mut record = crate::model::TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            "app.example.com".into(),
            "/".into(),
            Some(200),
            1,
            message.clone(),
            Some(message),
            Vec::new(),
            None,
            None,
        );
        record.color_tag = Some("red".into());
        context.store.insert(record).await;
        state.persist_active_session().await.unwrap();
        // Set after the save, so only the live state holds it.
        context
            .runtime
            .update(crate::runtime::RuntimeSettingsUpdate {
                scope_patterns: Some(vec!["*.example.com".into()]),
                ..Default::default()
            })
            .await
            .unwrap();

        let listed = state.list_session_listings().await;
        let listing = listed
            .iter()
            .find(|listing| listing.summary.active)
            .unwrap();
        assert!(listing.storage_bytes > 0);
        assert_eq!(listing.overview.top_hosts[0].host, "app.example.com");
        assert_eq!(listing.overview.marked_requests, 1);
        assert_eq!(listing.overview.scope, ["*.example.com"]);
        // The saved.v1 contract fixes a summary's fields; the overview stays out.
        let summary = serde_json::to_value(&state.list_sessions().await[0]).unwrap();
        assert!(summary.get("overview").is_none() && summary.get("storage_bytes").is_none());
        drop(context);
        drop(state);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[tokio::test]
    async fn session_activity_reports_each_session_running_jobs_and_held_intercepts() {
        let (data_dir, state) = rename_session_test_state();
        let first = state.session().await;
        first.recon.push_running_job_for_test();
        // Opening another session leaves the first loaded, its job running.
        let second = state.create_session(Some("Second".into())).await.unwrap();
        let unopened = state
            .sessions
            .create_session(Some("Unopened".into()))
            .unwrap();
        let active = state.session().await;
        let held = tokio::spawn({
            let active = active.clone();
            async move {
                active
                    .intercepts
                    .enqueue(crate::intercept::InterceptRecord {
                        id: uuid::Uuid::new_v4(),
                        started_at: chrono::Utc::now(),
                        peer_addr: "127.0.0.1:1".into(),
                        request: EditableRequest {
                            scheme: "https".into(),
                            host: "example.com".into(),
                            method: "GET".into(),
                            path: "/".into(),
                            headers: Vec::new(),
                            body: String::new(),
                            body_encoding: BodyEncoding::Utf8,
                            preview_truncated: false,
                        },
                        is_websocket: false,
                    })
                    .await
            }
        });
        while active.intercepts.held().await == 0 {
            tokio::task::yield_now().await;
        }

        let activity = state.session_activity().await;
        assert_eq!(activity.len(), 3);
        let entry = |id| activity.iter().find(|entry| entry.id == id).unwrap();
        assert_eq!(entry(first.id()).running, ["recon"]);
        assert_eq!(entry(first.id()).held, 0);
        assert_eq!(entry(second.id).name, "Second");
        assert!(entry(second.id).running.is_empty());
        assert_eq!(entry(second.id).held, 1);
        assert!(entry(unopened.id).running.is_empty());
        assert_eq!(entry(unopened.id).held, 0);

        active.intercepts.drop_all().await;
        held.await.unwrap();
        drop((first, active));
        drop(state);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    // A browser is wired to the port a session receives from: the main
    // listener's for the session it records into, or the session's own while
    // that port is open.
    #[test]
    fn a_browser_is_a_sessions_when_it_sends_to_the_port_the_session_receives_from() {
        let port = |proxy_port, open| crate::session_ports::SessionPortStatus {
            session_id: uuid::Uuid::nil(),
            proxy_port,
            open,
            proxy_addr: None,
        };
        let browsers = [8080, 18081];
        // The session the main listener records into.
        assert_eq!(
            browser_sends_to(true, &port(None, false), 8080, &browsers),
            Some(8080)
        );
        assert_eq!(
            browser_sends_to(true, &port(None, false), 9090, &browsers),
            None
        );
        // A session with its own port open.
        assert_eq!(
            browser_sends_to(false, &port(Some(18081), true), 8080, &browsers),
            Some(18081)
        );
        assert_eq!(
            browser_sends_to(false, &port(Some(18082), true), 8080, &browsers),
            None
        );
        // A port that is kept but closed receives nothing, whatever sends to it.
        assert_eq!(
            browser_sends_to(false, &port(Some(18081), false), 8080, &browsers),
            None
        );
        assert_eq!(
            browser_sends_to(false, &port(None, false), 8080, &browsers),
            None
        );
    }

    #[tokio::test]
    async fn session_activity_says_which_session_a_browser_sniper_opened_sends_to() {
        let (data_dir, state) = rename_session_test_state();
        let recording = state.session().await.id();
        let other = state.sessions.create_session(Some("Other".into())).unwrap();
        let browser = |activity: &[crate::session::SessionActivity], id| {
            activity
                .iter()
                .find(|entry| entry.id == id)
                .unwrap()
                .browser
        };
        let before = state.session_activity().await;
        assert!(!browser(&before, recording) && !browser(&before, other.id));

        let main = state.get_active_proxy_addr().await;
        crate::browser::stand_in_for_a_running_browser(
            &data_dir,
            &main.to_string(),
            Some(0x9a5cd0),
        );
        let after = state.session_activity().await;
        assert!(browser(&after, recording));
        assert!(!browser(&after, other.id));
        // The globe wears the colour the browser's window wears.
        let color = |activity: &[crate::session::SessionActivity], id| {
            activity
                .iter()
                .find(|entry| entry.id == id)
                .unwrap()
                .browser_color
                .clone()
        };
        assert_eq!(color(&after, recording).as_deref(), Some("#9a5cd0"));
        assert_eq!(color(&after, other.id), None);
        // Said by name too, for an agent to tell the person which window.
        let named = |activity: &[crate::session::SessionActivity], id| {
            activity
                .iter()
                .find(|entry| entry.id == id)
                .unwrap()
                .browser_color_name
        };
        assert_eq!(named(&after, recording), Some("purple"));
        // A browser opened before there were colours wears none.
        crate::browser::stand_in_for_a_running_browser(&data_dir, &main.to_string(), None);
        let unpainted = state.session_activity().await;
        assert!(browser(&unpainted, recording));
        assert_eq!(color(&unpainted, recording), None);

        drop(state);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[tokio::test]
    async fn rename_session_updates_active_context_and_survives_persist_and_restart() {
        let (data_dir, state) = rename_session_test_state();
        let context = state.session().await;
        let before = state.active_session_summary().await;
        let renamed = state
            .rename_session(before.id, "  Renamed  ".to_owned())
            .await
            .unwrap();
        assert!(renamed.active);
        assert_eq!(renamed.name, "Renamed");
        assert_eq!(renamed.storage_path, before.storage_path);
        assert_eq!(renamed.created_at, before.created_at);
        assert_eq!(renamed.last_opened_at, before.last_opened_at);
        assert_eq!(context.summary(true).name, "Renamed");
        assert_eq!(state.active_session_summary().await.name, "Renamed");
        state.persist_active_session().await.unwrap();
        assert_eq!(state.list_sessions().await[0].name, "Renamed");
        let config = state.config.clone();
        drop(context);
        drop(state);

        let reloaded = AppState::new(config).unwrap();
        let summary = reloaded.active_session_summary().await;
        assert_eq!(summary.id, before.id);
        assert_eq!(summary.name, "Renamed");
        assert_eq!(summary.storage_path, before.storage_path);
        drop(reloaded);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn rename_session_updates_inactive_writable_and_read_only_caches() {
        let (data_dir, state) = rename_session_test_state();
        let original = state.session().await;
        let second = state
            .create_session(Some("Second".to_owned()))
            .await
            .unwrap();
        let renamed = state
            .rename_session(original.id(), "Writable".to_owned())
            .await
            .unwrap();
        assert!(!renamed.active);
        assert_eq!(original.summary(false).name, "Writable");
        assert!(std::sync::Arc::ptr_eq(
            &original,
            &state.session_context_for_id(original.id()).await.unwrap()
        ));
        state.persist_session_context(&original).await.unwrap();
        state.session_contexts.lock().await.remove(&original.id());
        let read_only = state
            .read_session_context_for_id(original.id())
            .await
            .unwrap();
        state
            .rename_session(original.id(), "Read only".to_owned())
            .await
            .unwrap();
        assert_eq!(read_only.summary(false).name, "Read only");
        assert!(std::sync::Arc::ptr_eq(
            &read_only,
            &state
                .read_session_context_for_id(original.id())
                .await
                .unwrap()
        ));
        assert_eq!(state.active_session_summary().await.id, second.id);
        assert_eq!(
            state.activate_session(original.id()).await.unwrap().name,
            "Read only"
        );
        state.persist_active_session().await.unwrap();
        assert_eq!(state.active_session_summary().await.name, "Read only");
        drop(original);
        drop(read_only);
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn rename_session_does_not_load_uncached_inactive_storage() {
        let (data_dir, state) = rename_session_test_state();
        let active_id = state.active_session_summary().await.id;
        let inactive = state
            .sessions
            .create_session(Some("Inactive".to_owned()))
            .unwrap();
        let storage = state.session_storage_path(inactive.id).unwrap();
        let snapshot = std::fs::read(storage.join("snapshot.json")).unwrap();
        let renamed = state
            .rename_session(inactive.id, "Saved".to_owned())
            .await
            .unwrap();
        assert!(!renamed.active);
        assert_eq!(renamed.name, "Saved");
        assert_eq!(renamed.last_opened_at, inactive.last_opened_at);
        assert!(!state
            .session_contexts
            .lock()
            .await
            .contains_key(&inactive.id));
        assert!(!state
            .read_only_session_contexts
            .lock()
            .await
            .contains_key(&inactive.id));
        assert_eq!(
            std::fs::read(storage.join("snapshot.json")).unwrap(),
            snapshot
        );
        assert_eq!(std::fs::read_dir(&storage).unwrap().count(), 1);
        assert_eq!(state.active_session_summary().await.id, active_id);
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn rename_session_failed_persist_does_not_change_cached_metadata() {
        let (data_dir, state) = rename_session_test_state();
        let active = state.session().await;
        let before = serde_json::to_value(active.summary(true)).unwrap();
        let registry_path = data_dir.join("sessions/registry.json");
        let backup = registry_path.with_extension("saved");
        std::fs::rename(&registry_path, &backup).unwrap();
        std::fs::create_dir(&registry_path).unwrap();
        let error = state
            .rename_session(active.id(), "Failed".to_owned())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("failed to rename"));
        assert_eq!(serde_json::to_value(active.summary(true)).unwrap(), before);
        assert_eq!(
            serde_json::to_value(state.sessions.summaries()[0].clone()).unwrap(),
            before
        );
        std::fs::remove_dir(&registry_path).unwrap();
        std::fs::rename(backup, registry_path).unwrap();
        assert_eq!(
            state
                .rename_session(active.id(), "Retried".to_owned())
                .await
                .unwrap()
                .name,
            "Retried"
        );
        drop(active);
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn rename_session_waits_for_operation_and_context_mutation_locks() {
        let (data_dir, state) = rename_session_test_state();
        let active = state.session().await;
        let operation_lock = state.session_operation_lock(active.id()).await;
        let operation_guard = operation_lock.lock().await;
        let mutation_guard = active.mutation_guard().await;
        let mut rename = tokio::spawn({
            let state = state.clone();
            let id = active.id();
            async move { state.rename_session(id, "After locks".to_owned()).await }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut rename)
                .await
                .is_err()
        );
        drop(operation_guard);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut rename)
                .await
                .is_err()
        );
        drop(mutation_guard);
        let renamed = tokio::time::timeout(std::time::Duration::from_secs(30), rename)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(renamed.name, "After locks");
        drop(active);
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn rename_session_missing_id_does_not_create_operation_lock() {
        let (data_dir, state) = rename_session_test_state();
        let before = state.session_operation_lock_count().await;
        let error = state
            .rename_session(uuid::Uuid::new_v4(), "Missing".to_owned())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("was not found"));
        assert_eq!(state.session_operation_lock_count().await, before);
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn rename_session_finishes_coherently_after_request_cancellation() {
        let (data_dir, state) = rename_session_test_state();
        let active = state.session().await;
        let operation_lock = state.session_operation_lock(active.id()).await;
        let operation_guard = operation_lock.lock().await;
        let mut request = tokio::spawn({
            let state = state.clone();
            let id = active.id();
            async move {
                state
                    .rename_session(id, "After cancellation".to_owned())
                    .await
            }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut request)
                .await
                .is_err()
        );
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        drop(operation_guard);
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                if active.summary(true).name == "After cancellation" {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(state.list_sessions().await[0].name, "After cancellation");
        state.persist_active_session().await.unwrap();
        let config = state.config.clone();
        drop(active);
        drop(state);
        let reloaded = AppState::new(config).unwrap();
        assert_eq!(
            reloaded.active_session_summary().await.name,
            "After cancellation"
        );
        drop(reloaded);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn rename_session_prunes_lock_when_session_is_deleted_while_waiting() {
        let (data_dir, state) = rename_session_test_state();
        let inactive = state
            .sessions
            .create_session(Some("Inactive".to_owned()))
            .unwrap();
        let before = state.session_operation_lock_count().await;
        let operation_lock = state.session_operation_lock(inactive.id).await;
        let operation_guard = operation_lock.lock().await;
        let mut rename = tokio::spawn({
            let state = state.clone();
            async move { state.rename_session(inactive.id, "Gone".to_owned()).await }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut rename)
                .await
                .is_err()
        );
        state.sessions.delete_session(inactive.id).unwrap();
        drop(operation_guard);
        assert!(rename
            .await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("was not found"));
        assert_eq!(state.session_operation_lock_count().await, before);
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn workspace_snapshot_fallback_updates_registry_metadata() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-workspace-fallback-registry-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let session = state.session().await;
        session
            .store
            .insert(TransactionRecord::http(
                chrono::Utc::now(),
                "GET".to_string(),
                "https".to_string(),
                "registry.example".to_string(),
                "/fallback".to_string(),
                Some(200),
                1,
                MessageRecord {
                    headers: Vec::new(),
                    body_preview: String::new(),
                    body_encoding: BodyEncoding::Utf8,
                    body_size: 0,
                    decoded_body_size: None,
                    preview_truncated: false,
                    content_type: None,
                    content_decoded: false,
                },
                None,
                Vec::new(),
                None,
                None,
            ))
            .await;
        let snapshot_path = session.storage_dir().join("snapshot.json");
        std::fs::remove_file(&snapshot_path).unwrap();

        let mut workspace = session.workspace.snapshot().await;
        workspace.replay = ReplayWorkspaceState {
            active_tab_id: Some("fallback-tab".to_string()),
            tabs: vec![ReplayTabState {
                id: "fallback-tab".to_string(),
                sequence: 1,
                ..ReplayTabState::default()
            }],
            ..ReplayWorkspaceState::default()
        };

        let committed = state
            .replace_workspace_state_and_persist(&session, workspace)
            .await
            .unwrap();

        assert_eq!(
            committed.replay.active_tab_id.as_deref(),
            Some("fallback-tab")
        );
        let summary = state
            .list_sessions()
            .await
            .into_iter()
            .find(|summary| summary.id == session.id())
            .unwrap();
        assert_eq!(summary.request_count, 1);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn workspace_persist_rejects_invalid_snapshot_without_clobbering_current() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-test-workspace-invalid-persist-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let session = state.session().await;

        let mut workspace = session.workspace.snapshot().await;
        workspace.replay = ReplayWorkspaceState {
            active_tab_id: Some("valid-tab".to_string()),
            tabs: vec![ReplayTabState {
                id: "valid-tab".to_string(),
                sequence: 1,
                ..ReplayTabState::default()
            }],
            ..ReplayWorkspaceState::default()
        };
        state
            .replace_workspace_state_and_persist(&session, workspace)
            .await
            .unwrap();

        let mut invalid = session.workspace.snapshot().await;
        invalid.replay.active_tab_id = Some("missing-tab".to_string());
        let error = state
            .replace_workspace_state_and_persist(&session, invalid)
            .await
            .unwrap_err();
        match error {
            WorkspaceReplaceError::Persist(message) => {
                assert!(message.contains("workspace snapshot is invalid"));
            }
            WorkspaceReplaceError::Conflict(_) => panic!("invalid snapshot should fail validation"),
            WorkspaceReplaceError::CommittedButUncertain(_) => {
                panic!("invalid snapshot must not be committed")
            }
        }

        let current = session.workspace.snapshot().await;
        assert_eq!(current.replay.active_tab_id.as_deref(), Some("valid-tab"));
        let reloaded = state.sessions.load_context(session.id()).unwrap();
        let durable = reloaded.workspace.snapshot().await;
        assert_eq!(durable.replay.active_tab_id.as_deref(), Some("valid-tab"));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn session_list_counts_every_captured_record() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-list-live-count-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 2,
            max_transaction_entries: 2,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let session = state.session().await;

        for path in ["/first", "/second", "/third"] {
            session
                .store
                .insert(TransactionRecord::http(
                    chrono::Utc::now(),
                    "GET".to_string(),
                    "https".to_string(),
                    "live-count.example".to_string(),
                    path.to_string(),
                    Some(200),
                    1,
                    MessageRecord {
                        headers: Vec::new(),
                        body_preview: String::new(),
                        body_encoding: BodyEncoding::Utf8,
                        body_size: 0,
                        decoded_body_size: None,
                        preview_truncated: false,
                        content_type: None,
                        content_decoded: false,
                    },
                    None,
                    Vec::new(),
                    None,
                    None,
                ))
                .await;
        }
        session
            .websockets
            .open(WebSocketSessionRecord {
                id: uuid::Uuid::new_v4(),
                sequence: 0,
                started_at: chrono::Utc::now(),
                closed_at: None,
                duration_ms: None,
                scheme: "wss".to_string(),
                host: "live-count.example".to_string(),
                path: "/ws".to_string(),
                status: Some(101),
                request: MessageRecord {
                    headers: Vec::new(),
                    body_preview: String::new(),
                    body_encoding: BodyEncoding::Utf8,
                    body_size: 0,
                    decoded_body_size: None,
                    preview_truncated: false,
                    content_type: None,
                    content_decoded: false,
                },
                response: None,
                frames: Vec::new(),
                notes: Vec::new(),
            })
            .await;
        session
            .event_log
            .push(
                EventLevel::Info,
                "test",
                "Live event",
                "Event count should be live",
            )
            .await;
        session
            .fuzzer
            .insert(FuzzerAttackRecord {
                shown_value: None,
                pitchfork: false,
                attack_type: Default::default(),
                url_encode: false,
                planned: 0,
                concurrency: 1,
                running: false,
                stopped: false,
                id: uuid::Uuid::new_v4(),
                started_at: chrono::Utc::now(),
                completed_at: chrono::Utc::now(),
                status: FuzzerAttackStatus::Completed,
                template: EditableRequest {
                    scheme: "https".to_string(),
                    host: "live-count.example".to_string(),
                    method: "GET".to_string(),
                    path: "/FUZZ".to_string(),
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
            })
            .await;
        session
            .match_replace
            .replace_all(vec![MatchReplaceRule {
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                id: uuid::Uuid::new_v4(),
                enabled: true,
                description: "count me".to_string(),
                scope: MatchReplaceScope::Request,
                target: MatchReplaceTarget::Path,
                search: "/old".to_string(),
                replace: "/new".to_string(),
                regex: false,
                case_sensitive: false,
                host_pattern: String::new(),
                path_pattern: String::new(),
            }])
            .await;

        let summary = state
            .list_sessions()
            .await
            .into_iter()
            .find(|summary| summary.id == session.id())
            .unwrap();
        // Captured traffic is not discarded, so all three inserts are counted even
        // though max_transaction_entries is 2.
        assert_eq!(summary.request_count, 3);
        assert_eq!(summary.websocket_count, 1);
        assert_eq!(summary.event_count, 1);
        assert_eq!(summary.fuzzer_count, 1);
        assert_eq!(summary.rule_count, 1);

        let active_summary = state.active_session_summary().await;
        assert_eq!(active_summary.request_count, 3);
        assert_eq!(active_summary.websocket_count, 1);
        assert_eq!(active_summary.event_count, 1);
        assert_eq!(active_summary.fuzzer_count, 1);
        assert_eq!(active_summary.rule_count, 1);

        let runtime_info = state.runtime_info().await;
        assert_eq!(runtime_info.active_session.request_count, 3);
        assert_eq!(runtime_info.active_session.websocket_count, 1);
        assert_eq!(runtime_info.active_session.event_count, 1);
        assert_eq!(runtime_info.active_session.fuzzer_count, 1);
        assert_eq!(runtime_info.active_session.rule_count, 1);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn inactive_session_contexts_are_canonical_until_activation() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-canonical-session-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let original_id = state.active_session_summary().await.id;
        state
            .create_session(Some("Second".to_string()))
            .await
            .unwrap();

        let first = state.session_context_for_id(original_id).await.unwrap();
        let second = state.session_context_for_id(original_id).await.unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &second));

        state.activate_session(original_id).await.unwrap();
        let active = state.session().await;
        assert!(std::sync::Arc::ptr_eq(&first, &active));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn inactive_read_only_session_contexts_are_cached_until_write_path_loads() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-read-only-session-cache-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let original_id = state.active_session_summary().await.id;
        state
            .create_session(Some("Second".to_string()))
            .await
            .unwrap();
        state.session_contexts.lock().await.remove(&original_id);
        state
            .read_only_session_contexts
            .lock()
            .await
            .remove(&original_id);

        let first_read = state
            .read_session_context_for_id(original_id)
            .await
            .unwrap();
        let second_read = state
            .read_session_context_for_id(original_id)
            .await
            .unwrap();
        assert!(std::sync::Arc::ptr_eq(&first_read, &second_read));
        assert!(state.is_current_session_context(&first_read).await);
        assert!(state
            .read_only_session_contexts
            .lock()
            .await
            .contains_key(&original_id));

        let writable = state.session_context_for_id(original_id).await.unwrap();
        assert!(!state.is_current_session_context(&first_read).await);
        assert!(state.is_current_session_context(&writable).await);
        assert!(state
            .session_contexts
            .lock()
            .await
            .contains_key(&original_id));
        assert!(!state
            .read_only_session_contexts
            .lock()
            .await
            .contains_key(&original_id));
        let read_after_write_load = state
            .read_session_context_for_id(original_id)
            .await
            .unwrap();
        assert!(std::sync::Arc::ptr_eq(&writable, &read_after_write_load));

        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A search across the sessions loads each of them for reading, with all its
    // records. They stayed in memory until Sniper quit.
    #[tokio::test]
    async fn a_session_loaded_for_reading_is_dropped_once_nobody_reads_it() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-unread-session-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let read = state.active_session_summary().await.id;
        state
            .create_session(Some("Second".to_string()))
            .await
            .unwrap();
        state.session_contexts.lock().await.remove(&read);

        let shown = state.read_session_context_for_id(read).await.unwrap();
        let loaded = std::sync::Arc::downgrade(&shown);
        let contexts = state.read_only_session_contexts.clone();
        for _ in 0..3 {
            assert!(
                !super::drop_if_unread(&contexts, &loaded).await,
                "dropped under a window that shows it"
            );
        }
        drop(shown);
        drop(state.read_session_context_for_id(read).await.unwrap());
        assert!(
            !super::drop_if_unread(&contexts, &loaded).await,
            "dropped although it was read since the last look"
        );
        assert!(contexts.lock().await.contains_key(&read));

        assert!(super::drop_if_unread(&contexts, &loaded).await);
        assert!(!contexts.lock().await.contains_key(&read));
        // Its records are freed off the runtime.
        for _ in 0..3_000 {
            if loaded.upgrade().is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(loaded.upgrade().is_none(), "still in memory");

        let again = state.read_session_context_for_id(read).await.unwrap();
        assert!(state.is_current_session_context(&again).await);
        // The look that began for the first load ends with it.
        assert!(super::drop_if_unread(&contexts, &loaded).await);
        assert!(contexts.lock().await.contains_key(&read));
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // One that received once, or that the API changed once, kept all its
    // records in memory until Sniper quit.
    #[tokio::test]
    async fn a_session_that_no_longer_receives_is_saved_and_dropped_once_unused() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-unused-session-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let first = state.session().await;
        let id = first.id();
        let loaded = std::sync::Arc::downgrade(&first);
        assert!(!state.drop_unused_session(id).await, "it receives");
        state
            .create_session(Some("Second".to_string()))
            .await
            .unwrap();
        assert!(state.session_contexts.lock().await.contains_key(&id));
        // In its journal and in memory, which no save has written since.
        let record = crate::model::TransactionRecord::http(
            chrono::Utc::now(),
            "GET".to_string(),
            "http".to_string(),
            "example.com".to_string(),
            "/kept".to_string(),
            Some(200),
            1,
            crate::model::MessageRecord::from_headers_and_body(&http::HeaderMap::new(), &[], 64),
            None,
            Vec::new(),
            None,
            None,
        );
        first.store.insert(record.clone()).await;
        first
            .event_log
            .push(crate::event_log::EventLevel::Info, "test", "Said once", "")
            .await;

        for _ in 0..2 {
            assert!(!state.drop_unused_session(id).await, "somebody holds it");
        }
        let replaying = first.tcp_capture.clone();
        drop(first);
        drop(state.read_session_context_for_id(id).await.unwrap());
        assert!(!state.drop_unused_session(id).await, "it was read since");
        assert!(!state.drop_unused_session(id).await, "a TCP replay runs");
        drop(replaying);
        // No file has what TCP Intercept is set to.
        for enabled in [true, false] {
            let session = state.writable_session_context(Some(id)).await.unwrap();
            let policy = crate::tcp_capture::PolicyUpdate {
                enabled,
                direction: crate::tcp_capture::PolicyDirection::Both,
                expected_revision: session.tcp_capture.policy().revision,
                filter: None,
            };
            session.tcp_capture.set_policy(policy).unwrap();
            drop(session);
            assert!(!state.drop_unused_session(id).await, "it was changed since");
            assert_eq!(state.drop_unused_session(id).await, !enabled);
        }
        assert!(!state.session_contexts.lock().await.contains_key(&id));
        for _ in 0..3_000 {
            if loaded.upgrade().is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(loaded.upgrade().is_none(), "still in memory");

        let listed = state.list_session_listings().await;
        let listed = listed.iter().find(|session| session.summary.id == id);
        assert_eq!(listed.unwrap().summary.request_count, 1);
        for again in [
            state.read_session_context_for_id(id).await.unwrap(),
            state.writable_session_context(Some(id)).await.unwrap(),
        ] {
            assert!(again.store.get(record.id).await.is_some());
            let events = again.event_log.snapshot(None).await;
            assert!(events.iter().any(|event| event.title == "Said once"));
        }
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A caller that goes away, as a client that disconnects does, leaves its
    // load running on the blocking pool, and the session's operation lock is
    // released with the caller. A writable load writes the session's files
    // again. A load that started then read files that were being replaced: a
    // read-only one kept offsets the first load moved and showed empty bodies,
    // and a second writable one could drop those bodies for good.
    #[tokio::test]
    async fn a_load_its_caller_left_holds_back_the_next_load_of_that_session() {
        for read_only in [false, true] {
            let data_dir =
                std::env::temp_dir().join(format!("sniper-left-load-{}", uuid::Uuid::new_v4()));
            let state = AppState::new(AppConfig {
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 100,
                max_transaction_entries: 100,
                body_preview_bytes: 4096,
                data_dir: data_dir.clone(),
            })
            .unwrap();
            let id = state.active_session_summary().await.id;
            state
                .create_session(Some("Second".to_string()))
                .await
                .unwrap();
            state.session_contexts.lock().await.remove(&id);

            let (entered, resume) = state.sessions.pause_next_context_load();
            let left = tokio::spawn({
                let state = state.clone();
                async move { state.session_context_for_id(id).await }
            });
            entered.await.unwrap();
            left.abort();
            assert!(left.await.is_err_and(|error| error.is_cancelled()));

            let (mut next_entered, next_resume) = state.sessions.pause_next_context_load();
            let next = tokio::spawn({
                let state = state.clone();
                async move {
                    if read_only {
                        state.read_session_context_for_id(id).await
                    } else {
                        state.session_context_for_id(id).await
                    }
                }
            });
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(100), &mut next_entered)
                    .await
                    .is_err(),
                "a load started while the one its caller left still ran (read_only: {read_only})"
            );
            resume.send(()).unwrap();
            next_entered.await.unwrap();
            next_resume.send(()).unwrap();
            let loaded = next.await.unwrap().unwrap();
            assert!(state.is_current_session_context(&loaded).await);
            drop(loaded);
            drop(state);
            let _ = std::fs::remove_dir_all(data_dir);
        }
    }

    // The load makes the session's directory if it is not there, so one that
    // went on after the delete would put a deleted session's directory back.
    #[tokio::test]
    async fn a_delete_waits_for_a_load_its_caller_left() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-left-load-delete-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let id = state.active_session_summary().await.id;
        state
            .create_session(Some("Second".to_string()))
            .await
            .unwrap();
        state.session_contexts.lock().await.remove(&id);

        let (entered, resume) = state.sessions.pause_next_context_load();
        let left = tokio::spawn({
            let state = state.clone();
            async move { state.session_context_for_id(id).await }
        });
        entered.await.unwrap();
        left.abort();
        assert!(left.await.is_err_and(|error| error.is_cancelled()));

        let mut deletion = tokio::spawn({
            let state = state.clone();
            async move { state.delete_session(id).await }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut deletion)
                .await
                .is_err(),
            "the session was deleted while a load of it still ran"
        );
        resume.send(()).unwrap();
        deletion.await.unwrap().unwrap();
        assert!(!state.sessions.contains_session(id));
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn workspace_persist_invalidates_stale_read_only_session_context() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-workspace-read-only-cache-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let original = state.session().await;
        let original_id = original.id();
        state
            .create_session(Some("Second".to_string()))
            .await
            .unwrap();
        state.session_contexts.lock().await.remove(&original_id);
        state
            .read_only_session_contexts
            .lock()
            .await
            .remove(&original_id);

        let cached_read = state
            .read_session_context_for_id(original_id)
            .await
            .unwrap();
        assert!(state
            .read_only_session_contexts
            .lock()
            .await
            .contains_key(&original_id));

        let mut workspace = WorkspaceStateSnapshot {
            session_id: Some(original_id),
            client_id: Some("test-ui".to_string()),
            client_version: 1,
            ..WorkspaceStateSnapshot::default()
        };
        workspace.replay.active_tab_id = Some("fresh-workspace".to_string());
        workspace.replay.tabs.push(ReplayTabState {
            id: "fresh-workspace".to_string(),
            sequence: 1,
            ..ReplayTabState::default()
        });

        state
            .replace_workspace_state_and_persist(&original, workspace)
            .await
            .unwrap();

        let read_after_write = state
            .read_session_context_for_id(original_id)
            .await
            .unwrap();
        assert!(!std::sync::Arc::ptr_eq(&cached_read, &read_after_write));
        assert_eq!(
            read_after_write
                .workspace
                .snapshot()
                .await
                .replay
                .active_tab_id
                .as_deref(),
            Some("fresh-workspace")
        );

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn activating_session_preserves_unrelated_session_ws_replay_state() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-activate-preserve-ws-replay-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let original_id = state.active_session_summary().await.id;
        state
            .create_session(Some("Second".to_string()))
            .await
            .unwrap();
        let ws_id = uuid::Uuid::new_v4();
        state
            .ws_replay
            .remember_disconnected_connection_for_test(ws_id, original_id)
            .await;

        state
            .create_session(Some("Third".to_string()))
            .await
            .unwrap();

        assert_eq!(
            state.ws_replay.belongs_to_session(ws_id, original_id).await,
            Some(true)
        );
        assert!(state.ws_replay.snapshot(ws_id).await.is_some());

        let _ = std::fs::remove_dir_all(data_dir);
    }

    fn activation_commit_test_state() -> (std::path::PathBuf, AppState) {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-state-activation-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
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
    async fn resume_after_cancelled_shutdown_does_not_deadlock_with_startup_rebind() {
        let (data_dir, state) = activation_commit_test_state();
        assert!(state.proxy_task.read().await.is_none());
        // Simulate `update_startup_settings`: acquire `proxy_rebind_lock` first...
        let rebind_guard = state.proxy_rebind_lock.clone().lock_owned().await;
        let resumer = {
            let copy = state.clone();
            tokio::spawn(async move { copy.resume_after_cancelled_shutdown().await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        // ...then `rebind_proxy_locked` to a different address acquires
        // `session_activation_lock`. Because `resume_after_cancelled_shutdown`
        // obeys `proxy_rebind_lock` -> `session_activation_lock`, this must not
        // ABBA-deadlock.
        let rebind = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            crate::proxy::rebind_proxy_locked(Arc::new(state.clone()), "[::1]:0".parse().unwrap()),
        )
        .await;
        assert!(
            rebind.is_ok(),
            "ABBA deadlock: resume_after_cancelled_shutdown held session_activation_lock while waiting on proxy_rebind_lock"
        );
        drop(rebind_guard);
        let resumed = tokio::time::timeout(std::time::Duration::from_secs(30), resumer).await;
        assert!(
            resumed.is_ok(),
            "resume_after_cancelled_shutdown did not complete after releasing proxy_rebind_lock"
        );
        state.abort_proxy_task().await;
        drop(state);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn tcp_shutdown_waits_for_inactive_session_operation_guard() {
        let (data_dir, state) = activation_commit_test_state();
        let old = state.session().await;
        let target = state
            .sessions
            .create_session(Some("TCP shutdown lock".into()))
            .unwrap();
        state.activate_session(target.id).await.unwrap();
        let operation_lock = state.session_operation_lock(old.id()).await;
        let operation_guard = operation_lock.lock_owned().await;
        let copy = state.clone();
        let mut shutdown = tokio::spawn(async move { copy.stop_tcp_captures_for_shutdown().await });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), &mut shutdown)
                .await
                .is_err()
        );
        drop(operation_guard);
        tokio::time::timeout(std::time::Duration::from_secs(30), shutdown)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn tcp_shutdown_gate_serializes_with_start_and_can_be_cancelled() {
        let (data_dir, state) = activation_commit_test_state();
        let reservation = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let settings = crate::tcp_capture::TcpSettings {
            local_port: reservation.local_addr().unwrap().port(),
            target_host: "127.0.0.1".into(),
            target_port: 1,
            ..Default::default()
        };
        drop(reservation);
        let (_start, stop) = tokio::join!(
            state.change_tcp_listeners(
                crate::tcp_capture::ListenerChange::Start(settings.clone()),
                None,
                None
            ),
            state.stop_background_jobs()
        );
        stop.unwrap();
        assert!(!state.session().await.tcp_capture.status().await.enabled);
        let error = state
            .change_tcp_listeners(
                crate::tcp_capture::ListenerChange::Start(settings.clone()),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "TCP capture cannot start while Sniper is shutting down"
        );
        state
            .change_tcp_listeners(crate::tcp_capture::ListenerChange::StopAll, None, None)
            .await
            .unwrap();
        state.cancel_tcp_shutdown();
        state
            .change_tcp_listeners(
                crate::tcp_capture::ListenerChange::Start(settings),
                None,
                None,
            )
            .await
            .unwrap();
        state
            .change_tcp_listeners(crate::tcp_capture::ListenerChange::StopAll, None, None)
            .await
            .unwrap();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A context that an activation loaded stays cached when the activation
    // does not go through, and a later write or a session port uses it. It
    // must check its upstream proxy and its TCP relay against Sniper's own
    // listeners like every other context.
    #[tokio::test]
    async fn a_context_loaded_by_a_failed_activation_knows_sniper_s_listeners() {
        let (data_dir, state) = activation_commit_test_state();
        let target = state
            .sessions
            .create_session(Some("target".to_owned()))
            .unwrap();
        state
            .sessions
            .fail_next_activation(crate::session::SessionActivationFault::BeforeReplacement);
        assert!(state.activate_session(target.id).await.is_err());

        let cached = state
            .session_contexts
            .lock()
            .await
            .get(&target.id)
            .cloned()
            .expect("the loaded context stays cached");
        assert!(!cached.runtime.own_listeners().all().is_empty());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A window can show a session the main listener does not record into,
    // and its TCP controls then name that session. They reach it, and a
    // caller whose guard is stale is still told so.
    #[tokio::test]
    async fn a_tcp_relay_change_reaches_the_session_it_names() {
        let (data_dir, state) = activation_commit_test_state();
        let active = state.session().await.id();
        let other = state
            .create_inactive_session(Some("other".into()))
            .await
            .unwrap()
            .id;
        let stop = || crate::tcp_capture::ListenerChange::StopAll;

        assert!(state
            .change_tcp_listeners(stop(), Some(other), None)
            .await
            .is_ok());
        assert_eq!(state.clear_tcp_history(Some(other), None).await.unwrap(), 0);
        // The session was asked, and has no such connection.
        let error = state
            .close_tcp_connection(uuid::Uuid::new_v4(), Some(other), None)
            .await
            .unwrap_err();
        assert!(
            matches!(error, crate::tcp_capture::InterceptError::NotFound(_)),
            "{error}"
        );
        // A session that is gone is not found, in either kind of answer.
        let gone = uuid::Uuid::new_v4();
        let error = state
            .change_tcp_listeners(stop(), Some(gone), None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("was not found"), "{error}");
        let error = state
            .close_tcp_connection(uuid::Uuid::new_v4(), Some(gone), None)
            .await
            .unwrap_err();
        assert!(
            matches!(error, crate::tcp_capture::InterceptError::NotFound(_)),
            "{error}"
        );

        let error = state
            .change_tcp_listeners(stop(), Some(active), Some(other))
            .await
            .unwrap_err();
        assert!(error.to_string().starts_with("active session changed"));
        assert!(state
            .change_tcp_listeners(stop(), Some(active), None)
            .await
            .is_ok());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Closing a session's port is what stops its listeners, so none starts
    // in a session that has no port and is not the default one.
    #[tokio::test]
    async fn a_tcp_listener_does_not_start_in_a_session_nothing_reaches() {
        let (data_dir, state) = activation_commit_test_state();
        let other = state
            .create_inactive_session(Some("other".into()))
            .await
            .unwrap()
            .id;
        let reservation = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = reservation.local_addr().unwrap().port();
        drop(reservation);

        let error = state
            .change_tcp_listeners_locked(
                crate::tcp_capture::ListenerChange::Start(crate::tcp_capture::TcpSettings {
                    local_port: port,
                    target_host: "127.0.0.1".into(),
                    target_port: 1,
                    ..Default::default()
                }),
                Some(other),
                None,
            )
            .await
            .unwrap_err();

        assert!(error.is::<crate::session_ports::Refused>(), "{error:#}");
        let session = state.session_context_for_id(other).await.unwrap();
        assert!(session.tcp_capture.listener_configs().is_empty());
        assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_ok());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A replay can be sent in any session a window shows, and can wait half
    // a minute for its target. It ends with its session: one left running
    // would write its record into storage the delete took away.
    #[tokio::test]
    async fn deleting_a_session_ends_the_tcp_replay_sent_in_it() {
        use base64::Engine;
        let (data_dir, state) = activation_commit_test_state();
        let other = state
            .create_inactive_session(Some("other".into()))
            .await
            .unwrap()
            .id;
        // A target that takes the bytes and never answers.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = silent.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = silent.accept().await {
                held.push(stream);
            }
        });
        let replaying = state.clone();
        let replay = tokio::spawn(async move {
            replaying
                .replay_tcp(
                    crate::tcp_capture::ReplayRequest {
                        target_host: "127.0.0.1".into(),
                        target_port: port,
                        tls: false,
                        messages: vec![base64::engine::general_purpose::STANDARD.encode("ping")],
                        wait_ms: 30_000,
                        from: None,
                    },
                    Some(other),
                    None,
                )
                .await
        });
        let session = state.session_context_for_id(other).await.unwrap();
        for _ in 0..1_500 {
            if session.tcp_capture.connection_count() == Some(1) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(session.tcp_capture.connection_count(), Some(1));
        let storage = state.session_storage_path(other).unwrap();

        state.delete_session(other).await.unwrap();

        // Shorter than its own wait for an answer.
        tokio::time::timeout(std::time::Duration::from_secs(15), replay)
            .await
            .expect("the replay ended with its session")
            .unwrap()
            .ok();
        assert!(!storage.exists());
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn tcp_listener_survives_failed_activation_but_stops_after_commit() {
        let (data_dir, state) = activation_commit_test_state();
        let original = state.session().await;
        let target = state
            .sessions
            .create_session(Some("TCP target".to_owned()))
            .unwrap();
        let reservation = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = reservation.local_addr().unwrap().port();
        drop(reservation);
        state
            .change_tcp_listeners(
                crate::tcp_capture::ListenerChange::Start(crate::tcp_capture::TcpSettings {
                    local_port: port,
                    target_host: "127.0.0.1".into(),
                    target_port: 1,
                    ..Default::default()
                }),
                Some(original.id()),
                Some(original.id()),
            )
            .await
            .unwrap();
        // A change that names the other session leaves this one's alone.
        assert!(state
            .change_tcp_listeners(
                crate::tcp_capture::ListenerChange::StopAll,
                Some(target.id),
                Some(original.id())
            )
            .await
            .is_ok());
        assert!(original.tcp_capture.status().await.enabled);
        state
            .sessions
            .fail_next_activation(crate::session::SessionActivationFault::BeforeReplacement);
        assert!(state.activate_session(target.id).await.is_err());
        assert_eq!(state.session().await.id(), original.id());
        assert!(original.tcp_capture.status().await.enabled);
        state.activate_session(target.id).await.unwrap();
        assert!(!original.tcp_capture.status().await.enabled);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn tcp_listeners_are_saved_and_follow_the_active_session() {
        let (data_dir, state) = activation_commit_test_state();
        let original = state.session().await;
        let target = state
            .sessions
            .create_session(Some("TCP target".to_owned()))
            .unwrap();
        let reservation = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = reservation.local_addr().unwrap().port();
        drop(reservation);
        let status = state
            .change_tcp_listeners(
                crate::tcp_capture::ListenerChange::Add(crate::tcp_capture::TcpListenerInput {
                    enabled: true,
                    settings: crate::tcp_capture::TcpSettings {
                        local_port: port,
                        target_host: "127.0.0.1".into(),
                        target_port: 1,
                        ..Default::default()
                    },
                }),
                Some(original.id()),
                Some(original.id()),
            )
            .await
            .unwrap();
        let id = status.listeners[0].config.id;
        assert!(status.listeners[0].running);
        let saved = std::fs::read_to_string(
            state
                .session_storage_path(original.id())
                .unwrap()
                .join("state.json"),
        )
        .unwrap();
        assert!(saved.contains(&id.to_string()));
        state.activate_session(target.id).await.unwrap();
        assert!(!original.tcp_capture.status().await.enabled);
        assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_ok());
        state.activate_session(original.id()).await.unwrap();
        let back = state.session().await.tcp_capture.status().await;
        assert_eq!(back.listeners[0].config.id, id);
        assert!(back.listeners[0].running);
        state.session().await.tcp_capture.stop().await.unwrap();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    fn activation_commit_fault(after: bool) -> crate::session::SessionActivationFault {
        if after {
            crate::session::SessionActivationFault::AfterReplacement
        } else {
            crate::session::SessionActivationFault::BeforeReplacement
        }
    }

    fn activation_commit_disk_metadata(
        state: &AppState,
        id: uuid::Uuid,
    ) -> crate::session::SessionMetadata {
        let disk: serde_json::Value = serde_json::from_slice(
            &std::fs::read(state.config.data_dir.join("sessions/registry.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            disk["active_session_id"],
            state.sessions.active_session_id().to_string()
        );
        serde_json::from_value(
            disk["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["id"] == id.to_string())
                .unwrap()
                .clone(),
        )
        .unwrap()
    }

    async fn activation_commit_ready(ready: tokio::sync::oneshot::Receiver<()>) {
        // As every limit in these tests, it ends a hang and nothing else: a busy
        // machine takes more than 2 s to get here.
        tokio::time::timeout(std::time::Duration::from_secs(30), ready)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn activation_commit_reconciles_cached_and_uncached_targets_before_error() {
        for cached in [false, true] {
            for after in [false, true] {
                let (data_dir, state) = activation_commit_test_state();
                let original = state.session().await;
                let target = state
                    .sessions
                    .create_session(Some("Synthetic target".to_owned()))
                    .unwrap();
                let cached_target = if cached {
                    Some(state.session_context_for_id(target.id).await.unwrap())
                } else {
                    None
                };
                state
                    .sessions
                    .fail_next_activation(activation_commit_fault(after));
                let error = state.activate_session(target.id).await.unwrap_err();
                assert!(error.to_string().contains(if after {
                    "finalization"
                } else {
                    "before replacement"
                }));
                let current = state.session().await;
                let expected_id = if after { target.id } else { original.id() };
                assert_eq!(current.id(), expected_id);
                assert_eq!(state.sessions.active_session_id(), expected_id);
                let target_context = state
                    .session_contexts
                    .lock()
                    .await
                    .get(&target.id)
                    .unwrap()
                    .clone();
                if let Some(cached_target) = cached_target.as_ref() {
                    assert!(Arc::ptr_eq(&target_context, cached_target));
                }
                assert!(Arc::ptr_eq(
                    &original,
                    state
                        .session_contexts
                        .lock()
                        .await
                        .get(&original.id())
                        .unwrap()
                ));
                assert!(state.is_current_session_context(&original).await);
                if after {
                    assert!(Arc::ptr_eq(&current, &target_context));
                } else {
                    assert!(Arc::ptr_eq(&current, &original));
                }
                let registered = state
                    .sessions
                    .summaries()
                    .into_iter()
                    .find(|entry| entry.id == target.id)
                    .unwrap();
                assert_eq!(
                    target_context.summary(after).last_opened_at,
                    registered.last_opened_at
                );
                assert_eq!(
                    registered.last_opened_at,
                    activation_commit_disk_metadata(&state, target.id).last_opened_at
                );
                if after {
                    assert!(registered.last_opened_at >= target.last_opened_at);
                } else {
                    assert_eq!(registered.last_opened_at, target.last_opened_at);
                }
                state.persist_active_session().await.unwrap();
                let config = state.config.clone();
                drop(current);
                drop(target_context);
                drop(cached_target);
                drop(original);
                drop(state);
                let reopened = AppState::new(config).unwrap();
                assert_eq!(reopened.active_session_summary().await.id, expected_id);
                drop(reopened);
                std::fs::remove_dir_all(data_dir).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn activation_commit_same_active_reconciles_only_visible_timestamp() {
        for after in [false, true] {
            let (data_dir, state) = activation_commit_test_state();
            let original = state.session().await;
            let before = original.summary(true);
            state
                .sessions
                .fail_next_activation(activation_commit_fault(after));
            let error = state.activate_session(original.id()).await.unwrap_err();
            assert!(error.to_string().contains(if after {
                "finalization"
            } else {
                "before replacement"
            }));
            assert!(Arc::ptr_eq(&original, &state.session().await));
            let registered = state
                .sessions
                .summaries()
                .into_iter()
                .find(|entry| entry.id == original.id())
                .unwrap();
            assert_eq!(
                original.summary(true).last_opened_at,
                registered.last_opened_at
            );
            assert_eq!(
                registered.last_opened_at,
                activation_commit_disk_metadata(&state, original.id()).last_opened_at
            );
            if after {
                assert!(registered.last_opened_at >= before.last_opened_at);
            } else {
                assert_eq!(registered.last_opened_at, before.last_opened_at);
            }
            state.persist_active_session().await.unwrap();
            let config = state.config.clone();
            drop(original);
            drop(state);
            let reopened = AppState::new(config).unwrap();
            assert_eq!(reopened.active_session_summary().await.id, before.id);
            drop(reopened);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    fn posted(path: &str, body: &str) -> TransactionRecord {
        TransactionRecord::http(
            chrono::Utc::now(),
            "POST".into(),
            "http".into(),
            "example.com".into(),
            path.into(),
            Some(200),
            1,
            MessageRecord::from_headers_and_body(&Default::default(), body.as_bytes(), 200),
            None,
            Vec::new(),
            None,
            None,
        )
    }

    // Two agents that shared the proxy moved it every few seconds, and with one
    // note on a saved row each move wrote the whole file of a session again.
    #[tokio::test]
    async fn a_move_writes_no_captured_traffic_again() {
        let (data_dir, state) = activation_commit_test_state();
        let original = state.session().await;
        let target = state
            .sessions
            .create_session(Some("Synthetic target".to_owned()))
            .unwrap();
        let saved = posted("/saved", "/saved");
        original.store.insert(saved.clone()).await;
        state.persist_active_session().await.unwrap();
        let file = original.storage_dir().join("transactions.ndjson");
        let written = || std::fs::metadata(&file).unwrap().modified().unwrap();
        let before = written();

        for (at, id) in [target.id, original.id(), target.id]
            .into_iter()
            .enumerate()
        {
            let note = Some(Some(format!("note {at}")));
            let noted = original
                .store
                .update_annotations_durable(saved.id, None, note);
            noted.await.unwrap();
            let late = posted(&format!("/late/{at}"), "late");
            original.store.insert(late).await;
            state.activate_session(id).await.unwrap();
        }
        assert_eq!(written(), before);
        // As a start after a crash finds it, and as the session list shows it.
        let restarted = state
            .sessions
            .load_context_read_only(original.id())
            .unwrap();
        assert_eq!(restarted.store.len().await, 4);
        let kept = restarted.store.get(saved.id).await.unwrap();
        assert_eq!(kept.request.body_preview, saved.request.body_preview);
        assert_eq!(kept.user_note.as_deref(), Some("note 2"));
        // Changed in a window that still shows the session.
        let _guard = original.mutation_guard().await;
        let saved = state.persist_session_state_mutation_locked(&original).await;
        saved.unwrap();
        let listed = state.sessions.summaries();
        let listed = listed.iter().find(|it| it.id == original.id()).unwrap();
        assert_eq!(listed.request_count, 4);
        drop((_guard, state));
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    // The journals of a session that is captured into get full, and the save that
    // empties them holds the session for as long as a large one takes.
    #[tokio::test]
    async fn a_move_during_a_full_save_leaves_the_active_session_free() {
        for save_comes_first in [true, false] {
            let (data_dir, state) = activation_commit_test_state();
            let original = state.session().await;
            let target = state
                .sessions
                .create_session(Some("Synthetic target".to_owned()))
                .unwrap();
            state.persist_active_session().await.unwrap();
            original.store.insert(posted("/row", "row")).await;
            let (entered, resume) =
                original.pause_next_snapshot(crate::session::SnapshotTestPhase::Prepared);
            // A move that has seen no reason to save waits here for the sessions.
            let operation_lock = state.session_operation_lock(target.id).await;
            let mut operation = Some(operation_lock.lock().await);
            let save = || {
                let (state, session) = (state.clone(), original.clone());
                tokio::spawn(async move { state.persist_session_context(&session).await })
            };
            let switch = || {
                let state = state.clone();
                tokio::spawn(async move { state.activate_session(target.id).await })
            };
            let wait = |entered| tokio::time::timeout(std::time::Duration::from_secs(30), entered);
            let soon = std::time::Duration::from_millis(100);
            let (saving, switch) = if save_comes_first {
                let saving = save();
                wait(entered).await.unwrap().unwrap();
                operation.take();
                let switch = switch();
                tokio::time::sleep(soon).await;
                assert!(!switch.is_finished(), "the save is waited for");
                (saving, switch)
            } else {
                let switch = switch();
                // The map, this test and the switch, once it asks for it.
                let asks = async {
                    while Arc::strong_count(&operation_lock) < 3 {
                        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                    }
                };
                tokio::time::timeout(std::time::Duration::from_secs(15), asks)
                    .await
                    .unwrap();
                let saving = save();
                wait(entered).await.unwrap().unwrap();
                operation.take();
                (saving, switch)
            };
            // Shorter than the save is held.
            let while_it_saves = std::time::Duration::from_secs(15);
            if !save_comes_first {
                tokio::time::timeout(while_it_saves, switch)
                    .await
                    .expect("the move waits for the save")
                    .unwrap()
                    .unwrap();
                assert_eq!(state.session().await.id(), target.id);
                resume.send(()).unwrap();
            } else {
                let session = tokio::time::timeout(while_it_saves, state.session()).await;
                assert_eq!(session.expect("requests wait").id(), original.id());
                resume.send(()).unwrap();
                switch.await.unwrap().unwrap();
            }
            saving.await.unwrap().unwrap();
            let restarted = state.sessions.load_context_read_only(original.id());
            assert_eq!(restarted.unwrap().store.len().await, 1);
            drop(operation);
            drop(state);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    // A load refuses such a session beside a journal that has something.
    #[tokio::test]
    async fn a_move_empties_the_journal_of_a_session_with_repeated_ids() {
        let (data_dir, state) = activation_commit_test_state();
        let original = state.session().await;
        let target = state
            .sessions
            .create_session(Some("Synthetic target".to_owned()))
            .unwrap();
        // A session that was never saved gets a full save anyway.
        state.persist_active_session().await.unwrap();
        let twice = posted("/twice", "one");
        for body in ["one", "two"] {
            let mut row = posted("/twice", body);
            row.id = twice.id;
            original.store.insert(row).await;
        }
        let prepared = crate::session::SnapshotTestPhase::Prepared;
        let (entered, resume) = original.pause_next_snapshot(prepared);
        let switch = tokio::spawn({
            let state = state.clone();
            async move { state.activate_session(target.id).await }
        });
        let limit = std::time::Duration::from_secs(30);
        tokio::time::timeout(limit, entered).await.unwrap().unwrap();
        // One more save would be under the lock that requests wait for.
        let (mut again, _) = original.pause_next_snapshot(prepared);
        resume.send(()).unwrap();
        switch.await.unwrap().unwrap();
        assert!(again.try_recv().is_err());
        assert_eq!(original.journal_replay_bytes(), 0);
        let restarted = state.sessions.load_context(original.id()).unwrap();
        assert_eq!(restarted.store.len().await, 2);
        drop(state);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    // "Keep newest" leaves the files to the save that a full journal asks for,
    // which never comes in a session that receives nothing. Nor does the one
    // after a delete that could not write them.
    #[tokio::test]
    async fn deleted_traffic_is_off_the_disk_once_its_session_is_dropped_or_sniper_quits() {
        for (quits, trimmed) in [(false, true), (true, true), (false, false), (true, false)] {
            let (data_dir, state) = activation_commit_test_state();
            let summary = state.create_inactive_session(None).await.unwrap();
            let session = state.session_context_for_id(summary.id).await.unwrap();
            for body in ["trimmed-body", "kept-body"] {
                session.store.insert(posted("/row", body)).await;
            }
            state.persist_session_context(&session).await.unwrap();
            let dir = session.storage_dir().to_path_buf();
            if trimmed {
                let none = std::collections::HashSet::new();
                let trimmed = session.store.trim_retention(1, &none, 256).await.unwrap();
                assert_eq!(trimmed.deleted_ids.len(), 1);
            } else {
                let oldest = session.store.snapshot(None).await[1].id;
                session.store.delete_ids(&[oldest]).await.unwrap();
                let full = dir.join("transactions.ndjson");
                crate::store::FULL_DISKS.lock().unwrap().push(full.clone());
                let guard = session.mutation_guard().await;
                let purged = state.purge_deleted_transactions_mutation_locked(&session, false);
                assert!(!purged.await);
                drop(guard);
                // Nothing is lost by it, so it stops no quit.
                state.persist_other_loaded_sessions().await.unwrap();
                let mut disks = crate::store::FULL_DISKS.lock().unwrap();
                disks.retain(|disk| *disk != full);
            }
            let holds = |body: &str| {
                let files = std::fs::read_dir(&dir).unwrap();
                files.flatten().any(|file| {
                    let bytes = std::fs::read(file.path()).unwrap_or_default();
                    String::from_utf8_lossy(&bytes).contains(body)
                })
            };
            assert!(holds("trimmed-body"));
            if quits {
                state.persist_other_loaded_sessions().await.unwrap();
            } else {
                drop(session);
                state.drop_unused_session(summary.id).await;
                assert!(state.drop_unused_session(summary.id).await);
            }
            assert!(!holds("trimmed-body"), "quits: {quits}, trimmed: {trimmed}");
            assert!(holds("kept-body"));
            drop(state);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[tokio::test]
    async fn a_session_with_repeated_ids_opens_after_it_was_dropped_or_sniper_quit() {
        for quits in [false, true] {
            let (data_dir, state) = activation_commit_test_state();
            let summary = state.create_inactive_session(None).await.unwrap();
            let session = state.session_context_for_id(summary.id).await.unwrap();
            let twice = posted("/twice", "one");
            for body in ["one", "two"] {
                let mut row = posted("/twice", body);
                row.id = twice.id;
                session.store.insert(row).await;
            }
            if quits {
                state.persist_other_loaded_sessions().await.unwrap();
            } else {
                drop(session);
                state.drop_unused_session(summary.id).await;
                assert!(state.drop_unused_session(summary.id).await);
            }
            let restarted = state.sessions.load_context(summary.id).unwrap();
            assert_eq!(restarted.store.len().await, 2, "it quits: {quits}");
            drop(state);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    // A request to the main port waits for whoever holds the active session, and
    // a move held it for as long as a large session takes to save.
    #[tokio::test]
    async fn a_move_saves_the_old_session_before_it_locks_the_active_one() {
        for journal_is_full in [false, true] {
            let (data_dir, state) = activation_commit_test_state();
            let original = state.session().await;
            let target = state
                .sessions
                .create_session(Some("Synthetic target".to_owned()))
                .unwrap();
            let [before, meanwhile] =
                ["/before", "/meanwhile"].map(|path| posted(path, &path.repeat(20)));
            original.store.insert(before.clone()).await;
            // As a purge of deleted traffic that failed leaves it.
            original.store.rewrite_at_next_save();
            let (entered, resume) =
                original.pause_next_snapshot(crate::session::SnapshotTestPhase::Prepared);
            let switch = tokio::spawn({
                let state = state.clone();
                async move { state.activate_session(target.id).await }
            });
            tokio::time::timeout(std::time::Duration::from_secs(30), entered)
                .await
                .unwrap()
                .unwrap();
            assert!(
                state.active_session.try_read().is_ok(),
                "the active session is locked while its file is written"
            );

            let journal = original.storage_dir().join("transactions.journal");
            let full_disks = || crate::store::FULL_DISKS.lock().unwrap();
            if journal_is_full {
                full_disks().push(journal.clone());
            }
            original.store.insert(meanwhile.clone()).await;
            full_disks().retain(|full| *full != journal);
            original
                .store
                .update_annotations(before.id, None, Some(Some("a note".into())))
                .await
                .unwrap();
            original
                .event_log
                .push(crate::event_log::EventLevel::Info, "synthetic", "Late", "")
                .await;
            resume.send(()).unwrap();
            switch.await.unwrap().unwrap();
            assert_eq!(state.session().await.id(), target.id);

            // Another full save only for what the journal did not take.
            assert_eq!(original.journal_replay_bytes() == 0, journal_is_full);
            // As it is here, and as a start after a crash finds it.
            let restarted = state.sessions.load_context_read_only(original.id());
            for session in [original, restarted.unwrap()] {
                assert_eq!(session.event_log.list(None).await[0].title, "Late");
                assert_eq!(session.store.len().await, 2);
                for sent in [&before, &meanwhile] {
                    let kept = session.store.get(sent.id).await.unwrap();
                    assert_eq!(kept.request.body_preview, sent.request.body_preview);
                    let note = (sent.id == before.id).then_some("a note");
                    assert_eq!(kept.user_note.as_deref(), note);
                }
            }
            drop(state);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[tokio::test]
    async fn a_move_reads_the_next_session_before_it_locks_the_active_one() {
        let (data_dir, state) = activation_commit_test_state();
        let target = state
            .sessions
            .create_session(Some("Synthetic target".to_owned()))
            .unwrap();
        let (entered, resume) = state.sessions.pause_next_context_load();
        let switch = tokio::spawn({
            let state = state.clone();
            async move { state.activate_session(target.id).await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(30), entered)
            .await
            .unwrap()
            .unwrap();
        let is_free = state.active_session.try_read().is_ok();
        resume.send(()).unwrap();
        switch.await.unwrap().unwrap();
        assert!(is_free, "the active session is locked while files are read");
        assert_eq!(state.session().await.id(), target.id);
        drop(state);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[tokio::test]
    async fn activation_commit_old_snapshot_error_never_switches_target() {
        for after in [false, true] {
            let (data_dir, state) = activation_commit_test_state();
            let original = state.session().await;
            let target = state
                .sessions
                .create_session(Some("Synthetic target".to_owned()))
                .unwrap();
            original
                .event_log
                .push(
                    crate::event_log::EventLevel::Info,
                    "synthetic",
                    "Saved",
                    "Synthetic preparation data",
                )
                .await;
            state.sessions.fail_next_metadata_write(
                crate::session::SessionMetadataWrite::Update,
                if after {
                    crate::session::SessionMetadataFault::AfterReplacement
                } else {
                    crate::session::SessionMetadataFault::BeforeReplacement
                },
            );
            let error = state.activate_session(target.id).await.unwrap_err();
            assert!(error.to_string().contains("synthetic metadata"));
            assert!(Arc::ptr_eq(&original, &state.session().await));
            assert_eq!(state.sessions.active_session_id(), original.id());
            let stored = state
                .sessions
                .summaries()
                .into_iter()
                .find(|entry| entry.id == original.id())
                .unwrap();
            assert_eq!(stored.event_count, usize::from(after));
            assert!(state.sessions.contains_session(target.id));
            let active_id = original.id();
            let config = state.config.clone();
            drop(original);
            drop(state);
            let reopened = AppState::new(config).unwrap();
            let active = reopened.session().await;
            assert_eq!(active.id(), active_id);
            assert_eq!(
                active.event_log.snapshot(None).await[0].message,
                "Synthetic preparation data"
            );
            assert!(reopened.sessions.contains_session(target.id));
            drop(active);
            drop(reopened);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[tokio::test]
    async fn activation_commit_wait_cancellation_leaves_no_latent_switch() {
        for wait_on in 0..4 {
            let (data_dir, state) = activation_commit_test_state();
            let original = state.session().await;
            let target = state
                .sessions
                .create_session(Some("Synthetic target".to_owned()))
                .unwrap();
            let held_mutex = match wait_on {
                0 => Some(state.session_activation_lock.clone().lock_owned().await),
                1 => Some(
                    state
                        .session_operation_lock(target.id)
                        .await
                        .lock_owned()
                        .await,
                ),
                2 => Some(
                    state
                        .session_operation_lock(original.id())
                        .await
                        .lock_owned()
                        .await,
                ),
                _ => None,
            };
            let held_active = if wait_on == 3 {
                Some(state.active_session.clone().write_owned().await)
            } else {
                None
            };
            assert!(tokio::time::timeout(
                std::time::Duration::from_millis(25),
                state.activate_session(target.id)
            )
            .await
            .is_err());
            assert_eq!(state.sessions.active_session_id(), original.id());
            drop(held_active);
            drop(held_mutex);
            let activation_guard = tokio::time::timeout(
                std::time::Duration::from_secs(30),
                state.session_activation_lock.lock(),
            )
            .await
            .unwrap();
            assert_eq!(state.sessions.active_session_id(), original.id());
            assert!(Arc::ptr_eq(&original, &state.session().await));
            drop(activation_guard);
            // The save of the old session goes on without its caller.
            drop(original.owned_persist_guard().await);
            drop(original);
            drop(state);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[tokio::test]
    async fn activation_commit_create_wait_cancellation_retains_inactive_storage() {
        let (data_dir, state) = activation_commit_test_state();
        let original = state.session().await;
        let activation_guard = state.session_activation_lock.lock().await;
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(25),
            state.create_session(Some("Synthetic canceled create".to_owned()))
        )
        .await
        .is_err());
        let created = state
            .sessions
            .summaries()
            .into_iter()
            .find(|entry| entry.id != original.id())
            .unwrap();
        drop(activation_guard);
        let activation_guard = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            state.session_activation_lock.lock(),
        )
        .await
        .unwrap();
        assert!(Arc::ptr_eq(&original, &state.session().await));
        assert!(!created.active);
        assert!(state
            .sessions
            .session_storage_path(created.id)
            .unwrap()
            .is_dir());
        drop(activation_guard);
        drop(original);
        drop(state);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn activation_commit_caller_abort_after_dispatch_keeps_all_guards_until_reconciled() {
        for fault in [None, Some(false), Some(true)] {
            let (data_dir, state) = activation_commit_test_state();
            let original = state.session().await;
            let target = state
                .sessions
                .create_session(Some("Synthetic target".to_owned()))
                .unwrap();
            let target_lock = state.session_operation_lock(target.id).await;
            let current_lock = state.session_operation_lock(original.id()).await;
            if let Some(after) = fault {
                state
                    .sessions
                    .fail_next_activation(activation_commit_fault(after));
            }
            let (ready, resume) = state.sessions.pause_next_activation();
            let request = tokio::spawn({
                let state = state.clone();
                async move { state.activate_session(target.id).await }
            });
            activation_commit_ready(ready).await;
            assert!(state.session_activation_lock.try_lock().is_err());
            assert!(target_lock.try_lock().is_err());
            assert!(current_lock.try_lock().is_err());
            assert!(state.active_session.try_write().is_err());
            request.abort();
            assert!(
                tokio::time::timeout(std::time::Duration::from_secs(30), request)
                    .await
                    .unwrap()
                    .unwrap_err()
                    .is_cancelled()
            );
            assert!(state.session_activation_lock.try_lock().is_err());
            assert!(target_lock.try_lock().is_err());
            assert!(current_lock.try_lock().is_err());
            assert!(state.active_session.try_write().is_err());
            resume.send(()).unwrap();
            let guard = tokio::time::timeout(
                std::time::Duration::from_secs(30),
                state.session_activation_lock.lock(),
            )
            .await
            .unwrap();
            let expected_id = if fault == Some(false) {
                original.id()
            } else {
                target.id
            };
            assert_eq!(state.sessions.active_session_id(), expected_id);
            assert_eq!(state.session().await.id(), expected_id);
            assert!(target_lock.try_lock().is_ok());
            assert!(current_lock.try_lock().is_ok());
            drop(guard);
            state.persist_active_session().await.unwrap();
            let config = state.config.clone();
            drop(original);
            drop(state);
            let reopened = AppState::new(config).unwrap();
            assert_eq!(reopened.active_session_summary().await.id, expected_id);
            drop(reopened);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn activation_commit_create_cleanup_follows_delete_commit_and_preserves_primary_error() {
        for cleanup_fault in [None, Some(false), Some(true)] {
            let (data_dir, state) = activation_commit_test_state();
            let original = state.session().await;
            state
                .sessions
                .fail_next_activation(activation_commit_fault(false));
            if let Some(after) = cleanup_fault {
                state.sessions.fail_next_delete_write(
                    crate::session::SessionDeleteWrite::Commit,
                    if after {
                        crate::session::SessionDeleteFault::AfterReplacement
                    } else {
                        crate::session::SessionDeleteFault::BeforeReplacement
                    },
                );
            }
            let (ready, resume) = state.sessions.pause_next_activation();
            let request = tokio::spawn({
                let state = state.clone();
                async move {
                    state
                        .create_session(Some("Synthetic create".to_owned()))
                        .await
                }
            });
            activation_commit_ready(ready).await;
            let created = state
                .sessions
                .summaries()
                .into_iter()
                .find(|entry| entry.id != original.id())
                .unwrap();
            let target_context = state
                .session_contexts
                .lock()
                .await
                .get(&created.id)
                .unwrap()
                .clone();
            let target_lock = state.session_operation_lock(created.id).await;
            let ws_id = uuid::Uuid::new_v4();
            state
                .ws_replay
                .remember_disconnected_connection_for_test(ws_id, created.id)
                .await;
            resume.send(()).unwrap();
            let error = tokio::time::timeout(std::time::Duration::from_secs(30), request)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert_eq!(
                error.to_string(),
                "synthetic activation failure before replacement"
            );
            assert!(Arc::ptr_eq(&original, &state.session().await));
            let retained = cleanup_fault == Some(false);
            assert_eq!(state.sessions.contains_session(created.id), retained);
            assert_eq!(
                std::path::Path::new(&created.storage_path).exists(),
                retained
            );
            if retained {
                assert!(Arc::ptr_eq(
                    &target_context,
                    state
                        .session_contexts
                        .lock()
                        .await
                        .get(&created.id)
                        .unwrap()
                ));
                assert!(Arc::ptr_eq(
                    &target_lock,
                    state
                        .session_operation_locks
                        .lock()
                        .await
                        .get(&created.id)
                        .unwrap()
                ));
                assert!(state.ws_replay.snapshot(ws_id).await.is_some());
            } else {
                assert!(!state
                    .session_contexts
                    .lock()
                    .await
                    .contains_key(&created.id));
                assert!(!state
                    .session_operation_locks
                    .lock()
                    .await
                    .contains_key(&created.id));
                assert!(state.ws_replay.snapshot(ws_id).await.is_none());
            }
            let active_id = original.id();
            let config = state.config.clone();
            drop(target_context);
            drop(original);
            drop(state);
            let reopened = AppState::new(config).unwrap();
            assert_eq!(reopened.active_session_summary().await.id, active_id);
            assert_eq!(reopened.sessions.contains_session(created.id), retained);
            drop(reopened);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn activation_commit_create_retains_storage_after_visible_or_uncertain_result() {
        for panic_writer in [false, true] {
            let (data_dir, state) = activation_commit_test_state();
            let original = state.session().await;
            if panic_writer {
                state.sessions.panic_next_activation();
            } else {
                state
                    .sessions
                    .fail_next_activation(activation_commit_fault(true));
            }
            let (ready, resume) = state.sessions.pause_next_activation();
            let request = tokio::spawn({
                let state = state.clone();
                async move {
                    state
                        .create_session(Some("Synthetic retained create".to_owned()))
                        .await
                }
            });
            activation_commit_ready(ready).await;
            let created = state
                .sessions
                .summaries()
                .into_iter()
                .find(|entry| entry.id != original.id())
                .unwrap();
            let target_context = state
                .session_contexts
                .lock()
                .await
                .get(&created.id)
                .unwrap()
                .clone();
            resume.send(()).unwrap();
            let error = tokio::time::timeout(std::time::Duration::from_secs(30), request)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert!(error.to_string().contains(if panic_writer {
                "writer panicked"
            } else {
                "finalization"
            }));
            let expected_id = if panic_writer {
                original.id()
            } else {
                created.id
            };
            assert_eq!(state.sessions.active_session_id(), expected_id);
            let current = state.session().await;
            assert!(Arc::ptr_eq(
                &current,
                if panic_writer {
                    &original
                } else {
                    &target_context
                }
            ));
            assert!(state.sessions.contains_session(created.id));
            assert!(state
                .sessions
                .session_storage_path(created.id)
                .unwrap()
                .is_dir());
            assert!(Arc::ptr_eq(
                &target_context,
                state
                    .session_contexts
                    .lock()
                    .await
                    .get(&created.id)
                    .unwrap()
            ));
            state.persist_active_session().await.unwrap();
            let config = state.config.clone();
            drop(current);
            drop(target_context);
            drop(original);
            drop(state);
            let reopened = AppState::new(config).unwrap();
            assert_eq!(reopened.active_session_summary().await.id, expected_id);
            assert!(reopened.sessions.contains_session(created.id));
            drop(reopened);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn activation_commit_aborted_create_still_finishes_proven_before_cleanup() {
        let (data_dir, state) = activation_commit_test_state();
        let original = state.session().await;
        state
            .sessions
            .fail_next_activation(activation_commit_fault(false));
        let (ready, resume) = state.sessions.pause_next_activation();
        let request = tokio::spawn({
            let state = state.clone();
            async move {
                state
                    .create_session(Some("Synthetic canceled create".to_owned()))
                    .await
            }
        });
        activation_commit_ready(ready).await;
        let created = state
            .sessions
            .summaries()
            .into_iter()
            .find(|entry| entry.id != original.id())
            .unwrap();
        let target_context = state
            .session_contexts
            .lock()
            .await
            .get(&created.id)
            .unwrap()
            .clone();
        let target_lock = state.session_operation_lock(created.id).await;
        let cleanup_guard = state.read_only_session_contexts.lock().await;
        request.abort();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(30), request)
                .await
                .unwrap()
                .unwrap_err()
                .is_cancelled()
        );
        resume.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while state.sessions.contains_session(created.id) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(target_lock.try_lock().is_err());
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(20),
            target_context.mutation_guard()
        )
        .await
        .is_err());
        drop(cleanup_guard);
        let guard = tokio::time::timeout(std::time::Duration::from_secs(30), target_lock.lock())
            .await
            .unwrap();
        assert!(!state
            .session_contexts
            .lock()
            .await
            .contains_key(&created.id));
        assert!(!state
            .session_operation_locks
            .lock()
            .await
            .contains_key(&created.id));
        assert!(!std::path::Path::new(&created.storage_path).exists());
        assert!(Arc::ptr_eq(&original, &state.session().await));
        drop(guard);
        let config = state.config.clone();
        let active_id = original.id();
        drop(target_context);
        drop(original);
        drop(state);
        let reopened = AppState::new(config).unwrap();
        assert_eq!(reopened.active_session_summary().await.id, active_id);
        assert!(!reopened.sessions.contains_session(created.id));
        drop(reopened);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[tokio::test]
    async fn activation_commit_intercepts_drop_only_for_visible_session_switch() {
        for switch in [false, true] {
            for after in [false, true] {
                let (data_dir, state) = activation_commit_test_state();
                let original = state.session().await;
                let target_id = if switch {
                    state
                        .sessions
                        .create_session(Some("Synthetic target".to_owned()))
                        .unwrap()
                        .id
                } else {
                    original.id()
                };
                let request_task = tokio::spawn({
                    let context = original.clone();
                    async move {
                        context
                            .intercepts
                            .enqueue(crate::intercept::InterceptRecord {
                                id: uuid::Uuid::new_v4(),
                                started_at: chrono::Utc::now(),
                                peer_addr: "127.0.0.1:1".to_owned(),
                                is_websocket: false,
                                request: crate::model::EditableRequest {
                                    scheme: "https".to_owned(),
                                    host: "example.com".to_owned(),
                                    method: "GET".to_owned(),
                                    path: "/synthetic".to_owned(),
                                    headers: vec![],
                                    body: String::new(),
                                    body_encoding: crate::model::BodyEncoding::Utf8,
                                    preview_truncated: false,
                                },
                            })
                            .await
                    }
                });
                let response_task = tokio::spawn({
                    let context = original.clone();
                    async move {
                        context
                            .response_intercepts
                            .enqueue(crate::intercept::ResponseInterceptRecord {
                                id: uuid::Uuid::new_v4(),
                                started_at: chrono::Utc::now(),
                                scheme: "https".to_owned(),
                                host: "example.com".to_owned(),
                                method: "GET".to_owned(),
                                path: "/synthetic".to_owned(),
                                status: 200,
                                response: crate::model::EditableResponse {
                                    status: 200,
                                    headers: vec![],
                                    body: String::new(),
                                    body_encoding: crate::model::BodyEncoding::Utf8,
                                },
                            })
                            .await
                    }
                });
                tokio::time::timeout(std::time::Duration::from_secs(30), async {
                    while original.intercepts.list().await.len() != 1
                        || original.response_intercepts.list().await.len() != 1
                    {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
                state
                    .sessions
                    .fail_next_activation(activation_commit_fault(after));
                assert!(state.activate_session(target_id).await.is_err());
                let remaining = usize::from(!(switch && after));
                assert_eq!(original.intercepts.list().await.len(), remaining);
                assert_eq!(original.response_intercepts.list().await.len(), remaining);
                original.intercepts.drop_all().await;
                original.response_intercepts.drop_all().await;
                assert!(matches!(
                    request_task.await.unwrap(),
                    crate::intercept::InterceptResolution::Drop
                ));
                assert!(matches!(
                    response_task.await.unwrap(),
                    crate::intercept::ResponseInterceptResolution::Drop
                ));
                drop(original);
                drop(state);
                std::fs::remove_dir_all(data_dir).unwrap();
            }
        }
    }

    fn delete_commit_test_state() -> (std::path::PathBuf, AppState) {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-state-delete-commit-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        (data_dir, state)
    }

    #[tokio::test]
    async fn delete_commit_failure_reconciles_only_committed_contexts() {
        for after_replacement in [false, true] {
            let (data_dir, state) = delete_commit_test_state();
            let original = state.session().await;
            let id = original.id();
            let second = state
                .create_session(Some("Synthetic survivor".to_owned()))
                .await
                .unwrap();
            state.session_contexts.lock().await.remove(&id);
            let read_only = state.read_session_context_for_id(id).await.unwrap();
            state
                .session_contexts
                .lock()
                .await
                .insert(id, original.clone());
            assert!(!std::sync::Arc::ptr_eq(&original, &read_only));
            let ws_id = uuid::Uuid::new_v4();
            state
                .ws_replay
                .remember_disconnected_connection_for_test(ws_id, id)
                .await;
            let operation_lock = state.session_operation_lock(id).await;
            state.sessions.fail_next_delete_write(
                crate::session::SessionDeleteWrite::Commit,
                if after_replacement {
                    crate::session::SessionDeleteFault::AfterReplacement
                } else {
                    crate::session::SessionDeleteFault::BeforeReplacement
                },
            );
            let error = state.delete_session(id).await.unwrap_err();
            assert!(error.to_string().contains(if after_replacement {
                "finalization"
            } else {
                "before replacement"
            }));
            assert_eq!(state.sessions.contains_session(id), !after_replacement);
            assert_eq!(
                state
                    .list_sessions()
                    .await
                    .iter()
                    .any(|session| session.id == id),
                !after_replacement
            );
            assert_eq!(state.active_session_summary().await.id, second.id);
            if after_replacement {
                assert!(!state.session_contexts.lock().await.contains_key(&id));
                assert!(!state
                    .read_only_session_contexts
                    .lock()
                    .await
                    .contains_key(&id));
                assert!(!state.session_operation_locks.lock().await.contains_key(&id));
                assert!(state.ws_replay.snapshot(ws_id).await.is_none());
                assert!(state.session_context_for_id(id).await.is_err());
                assert!(state.read_session_context_for_id(id).await.is_err());
                assert!(state.persist_session_context(&original).await.is_err());
            } else {
                assert!(std::sync::Arc::ptr_eq(
                    &original,
                    state.session_contexts.lock().await.get(&id).unwrap()
                ));
                assert!(std::sync::Arc::ptr_eq(
                    &read_only,
                    state
                        .read_only_session_contexts
                        .lock()
                        .await
                        .get(&id)
                        .unwrap()
                ));
                assert!(std::sync::Arc::ptr_eq(
                    &operation_lock,
                    state.session_operation_locks.lock().await.get(&id).unwrap()
                ));
                assert!(state.ws_replay.snapshot(ws_id).await.is_some());
            }
            state.persist_active_session().await.unwrap();
            let config = state.config.clone();
            drop(original);
            drop(read_only);
            drop(state);
            let reopened = AppState::new(config).unwrap();
            assert_eq!(reopened.sessions.contains_session(id), !after_replacement);
            assert_eq!(reopened.active_session_summary().await.id, second.id);
            drop(reopened);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[tokio::test]
    async fn delete_commit_finishes_teardown_under_guards_after_caller_cancellation() {
        for fail_finalization in [false, true] {
            let (data_dir, state) = delete_commit_test_state();
            let original = state.session().await;
            let id = original.id();
            state
                .create_session(Some("Synthetic survivor".to_owned()))
                .await
                .unwrap();
            let ws_id = uuid::Uuid::new_v4();
            state
                .ws_replay
                .remember_disconnected_connection_for_test(ws_id, id)
                .await;
            let operation_lock = state.session_operation_lock(id).await;
            // Deletion can publish, but cannot finish teardown until released.
            let read_only_guard = state.read_only_session_contexts.lock().await;
            if fail_finalization {
                state.sessions.fail_next_delete_write(
                    crate::session::SessionDeleteWrite::Commit,
                    crate::session::SessionDeleteFault::AfterReplacement,
                );
            }
            let request = tokio::spawn({
                let state = state.clone();
                async move { state.delete_session(id).await }
            });
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while state.sessions.contains_session(id) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            request.abort();
            assert!(request.await.unwrap_err().is_cancelled());
            assert!(operation_lock.try_lock().is_err());
            assert!(tokio::time::timeout(
                std::time::Duration::from_millis(20),
                original.mutation_guard()
            )
            .await
            .is_err());
            drop(read_only_guard);
            let operation_guard =
                tokio::time::timeout(std::time::Duration::from_secs(30), operation_lock.lock())
                    .await
                    .unwrap();
            assert!(!state.session_contexts.lock().await.contains_key(&id));
            assert!(!state
                .read_only_session_contexts
                .lock()
                .await
                .contains_key(&id));
            assert!(!state.session_operation_locks.lock().await.contains_key(&id));
            assert!(state.ws_replay.snapshot(ws_id).await.is_none());
            assert!(state.persist_session_context(&original).await.is_err());
            let mutation_guard = original.mutation_guard().await;
            drop(mutation_guard);
            drop(operation_guard);
            let config = state.config.clone();
            drop(original);
            drop(state);
            let reopened = AppState::new(config).unwrap();
            assert!(!reopened.sessions.contains_session(id));
            drop(reopened);
            std::fs::remove_dir_all(data_dir).unwrap();
        }
    }

    #[tokio::test]
    async fn session_operation_lock_blocks_delete_until_released() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-session-op-lock-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let original_id = state.active_session_summary().await.id;
        state
            .create_session(Some("Second".to_string()))
            .await
            .unwrap();
        let operation_lock = state.session_operation_lock(original_id).await;
        let operation_guard = operation_lock.lock().await;

        let delete_result = tokio::time::timeout(
            std::time::Duration::from_millis(30),
            state.delete_session(original_id),
        )
        .await;
        assert!(delete_result.is_err());

        drop(operation_guard);
        let operation_guard = operation_lock.lock().await;
        assert!(state.sessions.contains_session(original_id));
        drop(operation_guard);
        state.delete_session(original_id).await.unwrap();

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn delete_missing_session_does_not_create_operation_lock() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-session-missing-delete-lock-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let before = state.session_operation_lock_count().await;

        let error = state
            .delete_session(uuid::Uuid::new_v4())
            .await
            .unwrap_err();

        assert!(error.to_string().contains("was not found"));
        assert_eq!(state.session_operation_lock_count().await, before);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn session_context_for_id_waits_for_session_operation_lock() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-session-load-lock-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let original_id = state.active_session_summary().await.id;
        state
            .create_session(Some("Second".to_string()))
            .await
            .unwrap();
        let operation_lock = state.session_operation_lock(original_id).await;
        let operation_guard = operation_lock.lock().await;

        let load_result = tokio::time::timeout(
            std::time::Duration::from_millis(30),
            state.session_context_for_id(original_id),
        )
        .await;
        assert!(load_result.is_err());

        drop(operation_guard);
        assert_eq!(
            state
                .session_context_for_id(original_id)
                .await
                .unwrap()
                .id(),
            original_id
        );

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn activate_session_waits_for_target_session_operation_lock() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-activate-session-op-lock-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let original_id = state.active_session_summary().await.id;
        state
            .create_session(Some("Second".to_string()))
            .await
            .unwrap();
        let operation_lock = state.session_operation_lock(original_id).await;
        let operation_guard = operation_lock.lock().await;

        let activate_result = tokio::time::timeout(
            std::time::Duration::from_millis(30),
            state.activate_session(original_id),
        )
        .await;
        assert!(activate_result.is_err());

        drop(operation_guard);
        assert_eq!(
            state.activate_session(original_id).await.unwrap().id,
            original_id
        );

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn activate_session_prunes_target_lock_when_session_is_deleted_while_waiting() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-activate-delete-race-lock-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let target = state
            .sessions
            .create_session(Some("Deleted during activation".to_string()))
            .unwrap();
        let target_id = target.id;
        let before = state.session_operation_lock_count().await;
        let operation_lock = state.session_operation_lock(target_id).await;
        let operation_guard = operation_lock.lock().await;
        assert_eq!(state.session_operation_lock_count().await, before + 1);

        let mut activate_task = {
            let state = state.clone();
            tokio::spawn(async move { state.activate_session(target_id).await })
        };
        tokio::time::timeout(std::time::Duration::from_millis(30), &mut activate_task)
            .await
            .expect_err("activation should wait on the target session operation lock");

        state.sessions.delete_session(target_id).unwrap();
        drop(operation_guard);
        let error = activate_task.await.unwrap().unwrap_err();

        assert!(error.to_string().contains("was not found"));
        assert_eq!(state.session_operation_lock_count().await, before);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn activate_session_waits_for_current_session_operation_lock() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-activate-current-session-op-lock-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let original_id = state.active_session_summary().await.id;
        let next = state
            .sessions
            .create_session(Some("Second".to_string()))
            .unwrap();
        let operation_lock = state.session_operation_lock(original_id).await;
        let operation_guard = operation_lock.lock().await;

        let activate_result = tokio::time::timeout(
            std::time::Duration::from_millis(30),
            state.activate_session(next.id),
        )
        .await;
        assert!(activate_result.is_err());
        assert_eq!(state.active_session_summary().await.id, original_id);

        drop(operation_guard);
        assert_eq!(state.activate_session(next.id).await.unwrap().id, next.id);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn activate_session_with_force_still_reports_work_it_cannot_stop() {
        // Forcing stops the session's streamed-response pumps, which is what
        // normally never drains. An owner guard held by something else — a replay
        // in flight — is not a stream, so forcing must not pretend it succeeded.
        let data_dir =
            std::env::temp_dir().join(format!("sniper-activate-force-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let original_id = state.active_session_summary().await.id;
        let next = state
            .sessions
            .create_session(Some("Second".to_string()))
            .unwrap();

        let owner = crate::proxy::remember_active_proxy_session_owner(
            original_id,
            crate::proxy::PROXY_WORK_STREAMED_RESPONSE,
        );
        let error = state
            .activate_session_with_options(next.id, true)
            .await
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("proxy activity is still running"));
        assert_eq!(state.active_session_summary().await.id, original_id);

        drop(owner);
        assert_eq!(
            state
                .activate_session_with_options(next.id, true)
                .await
                .unwrap()
                .id,
            next.id
        );

        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A move that waited for a slow server had the locks of both sessions for
    // seconds, and a note on a row or a Replay in either waited for it.
    #[tokio::test]
    async fn a_move_that_waits_lets_others_work_in_both_sessions() {
        let (data_dir, state) = activation_commit_test_state();
        let original = state.session().await.id();
        let next = state
            .create_inactive_session(Some("next".to_owned()))
            .await
            .unwrap()
            .id;
        let request = crate::proxy::remember_active_proxy_session_owner(
            original,
            crate::proxy::PROXY_WORK_HTTP_REQUEST,
        );
        let moving = tokio::spawn({
            let state = state.clone();
            async move { state.activate_session_with_options(next, true).await }
        });
        while state.session_activation_lock.try_lock().is_ok() {
            tokio::task::yield_now().await;
        }

        for id in [original, next, original, next] {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            drop(state.session_operation_lock(id).await.lock_owned().await);
            assert_eq!(state.session().await.id(), original);
        }
        assert!(!moving.is_finished(), "they waited for the end of the move");

        drop(request);
        assert_eq!(moving.await.unwrap().unwrap().id, next);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn activate_session_rejects_current_active_proxy_work_until_owner_dropped() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-activate-current-active-proxy-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let original_id = state.active_session_summary().await.id;
        let next = state
            .sessions
            .create_session(Some("Second".to_string()))
            .unwrap();

        let owner = crate::proxy::remember_active_proxy_session_owner(
            original_id,
            crate::proxy::PROXY_WORK_STREAMED_RESPONSE,
        );
        let error = state.activate_session(next.id).await.unwrap_err();
        assert!(error
            .to_string()
            .contains("proxy activity is still running"));
        assert_eq!(state.active_session_summary().await.id, original_id);

        drop(owner);
        assert_eq!(state.activate_session(next.id).await.unwrap().id, next.id);

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn create_session_activation_failure_removes_transient_operation_lock() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-create-session-active-proxy-cleanup-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let original_id = state.active_session_summary().await.id;
        let _current_operation_lock = state.session_operation_lock(original_id).await;
        let before = state.session_operation_lock_count().await;

        let owner = crate::proxy::remember_active_proxy_session_owner(
            original_id,
            crate::proxy::PROXY_WORK_STREAMED_RESPONSE,
        );
        for index in 0..3 {
            let error = state
                .create_session(Some(format!("Blocked {index}")))
                .await
                .unwrap_err();
            assert!(error
                .to_string()
                .contains("proxy activity is still running"));
            assert_eq!(state.session_operation_lock_count().await, before);
        }
        assert_eq!(state.active_session_summary().await.id, original_id);

        drop(owner);
        state
            .create_session(Some("Second".to_string()))
            .await
            .unwrap();

        let _ = std::fs::remove_dir_all(data_dir);
    }

    // Work in a session always runs in its cached context. If that ever
    // failed to hold, an activation must not load a second context beside it.
    #[tokio::test]
    async fn a_session_with_work_and_no_loaded_context_is_not_loaded_again() {
        let (data_dir, state) = activation_commit_test_state();
        let target = state
            .sessions
            .create_session(Some("never loaded".to_owned()))
            .unwrap();
        let owner = crate::proxy::remember_active_proxy_session_owner(
            target.id,
            crate::proxy::PROXY_WORK_REPLAY,
        );

        let error = state.activate_session(target.id).await.unwrap_err();
        assert!(error.to_string().contains("no loaded context"), "{error}");
        assert!(!state.session_contexts.lock().await.contains_key(&target.id));

        drop(owner);
        assert_eq!(
            state.activate_session(target.id).await.unwrap().id,
            target.id
        );
        let _ = std::fs::remove_dir_all(data_dir);
    }

    // A window that shows a session runs a Replay or a Fuzzer in it while the
    // main listener records into another. Moving the listener there must not
    // be refused by that work, and the work goes on in the one context the
    // session has.
    #[tokio::test]
    async fn the_main_listener_moves_to_a_session_the_api_works_in() {
        let data_dir = std::env::temp_dir().join(format!(
            "sniper-activate-target-active-proxy-{}",
            uuid::Uuid::new_v4()
        ));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let original = state.session().await;
        let original_id = original.id();
        state
            .create_session(Some("Second".to_string()))
            .await
            .unwrap();

        let owner = crate::proxy::remember_active_proxy_session_owner(
            original_id,
            crate::proxy::PROXY_WORK_REPLAY,
        );
        assert_eq!(
            state.activate_session(original_id).await.unwrap().id,
            original_id
        );
        assert!(crate::proxy::session_has_active_proxy_work(original_id));
        assert!(Arc::ptr_eq(&state.session().await, &original));

        drop(owner);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn session_delete_waits_for_cached_context_mutation_guard() {
        let data_dir =
            std::env::temp_dir().join(format!("sniper-delete-mutation-{}", uuid::Uuid::new_v4()));
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        })
        .unwrap();
        let original_id = state.active_session_summary().await.id;
        state
            .create_session(Some("Second".to_string()))
            .await
            .unwrap();
        let original = state.session_context_for_id(original_id).await.unwrap();
        let mutation_guard = original.mutation_guard().await;

        let delete_result = tokio::time::timeout(
            std::time::Duration::from_millis(30),
            state.delete_session(original_id),
        )
        .await;
        assert!(delete_result.is_err());

        drop(mutation_guard);
        let mutation_guard = original.mutation_guard().await;
        assert!(state.sessions.contains_session(original_id));
        drop(mutation_guard);
        state.delete_session(original_id).await.unwrap();

        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn self_update_artifact_guard_removes_tmp_dir_on_drop() {
        let tmp_dir =
            std::env::temp_dir().join(format!("sniper-update-artifacts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        std::fs::write(tmp_dir.join("download.dmg"), b"partial").unwrap();

        {
            let _guard = UpdateArtifactGuard::new(tmp_dir.clone());
        }

        assert!(!tmp_dir.exists());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn self_update_identity_check_pins_bundle_executable_and_version() {
        let temp_dir =
            std::env::temp_dir().join(format!("sniper-identity-{}", uuid::Uuid::new_v4()));
        let app_dir = temp_dir.join("Sniper.app");
        write_test_info_plist(
            &app_dir,
            EXPECTED_APP_BUNDLE_IDENTIFIER,
            EXPECTED_APP_EXECUTABLE,
            "0.2.5",
        );

        verify_app_identity(&app_dir, "v0.2.5", "test app").unwrap();

        write_test_info_plist(
            &app_dir,
            "com.example.other",
            EXPECTED_APP_EXECUTABLE,
            "0.2.5",
        );
        assert!(verify_app_identity(&app_dir, "v0.2.5", "test app").is_err());

        write_test_info_plist(
            &app_dir,
            EXPECTED_APP_BUNDLE_IDENTIFIER,
            "OtherExecutable",
            "0.2.5",
        );
        assert!(verify_app_identity(&app_dir, "v0.2.5", "test app").is_err());

        write_test_info_plist(
            &app_dir,
            EXPECTED_APP_BUNDLE_IDENTIFIER,
            EXPECTED_APP_EXECUTABLE,
            "0.2.4",
        );
        assert!(verify_app_identity(&app_dir, "v0.2.5", "test app").is_err());

        let _ = std::fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn self_update_installer_waits_then_replaces_with_rollback() {
        let script = update_installer_script();
        let wait_pos = script
            .find("while kill -0 \"$pid\"")
            .expect("installer should wait for the old process");
        let ditto_pos = script
            .find("/usr/bin/ditto \"$staged\" \"$bundle\"")
            .expect("installer should copy the staged app");
        assert!(wait_pos < ditto_pos);
        assert!(script.contains("wait_attempts=$((wait_attempts + 1))"));
        assert!(script.contains("[ \"$wait_attempts\" -ge 150 ]"));
        assert!(script.contains("mv \"$bundle\" \"$backup\""));
        assert!(script.contains("if ! mv \"$bundle\" \"$backup\""));
        assert!(script.contains("if mv \"$backup\" \"$bundle\"; then"));
        assert!(script.contains("sniper_app_path_shape_ok()"));
        assert!(script.contains("sniper_app_identity_ok_if_present()"));
        assert!(script.contains("remove_sniper_app_dir()"));
        assert!(script.contains("remove_sniper_backup_dir()"));
        assert!(script.contains("[ ! -L \"$candidate\" ]"));
        assert!(script.contains("[ \"$candidate_name\" = \"Sniper.app\" ]"));
        assert!(script.contains("[ \"$candidate_parent\" = \"$bundle_parent\" ]"));
        assert!(script.contains("remove_sniper_backup_dir \"$backup\""));
        assert!(script.contains("remove_sniper_app_dir \"$bundle\""));
        assert!(!script.contains("rm -rf \"$bundle\""));
        assert!(!script.contains("rm -rf \"$backup\""));
        assert!(script.contains("log_installer()"));
        assert!(script.contains("sniper-installer: $1"));
        assert!(script.contains("log_installer \"waiting for old process $pid to exit\""));
        assert!(script.contains("log_installer \"timed out waiting for old process $pid\""));
        assert!(script.contains("log_installer \"installing staged app\""));
        assert!(script.contains("log_installer \"launch health check timed out\""));
        assert!(script.contains("log_installer \"launch health check failed\""));
        assert!(script.contains("log_installer \"installed app validation failed\""));
        assert!(script.contains("log_installer \"failed to copy or verify staged app\""));
        assert!(
            script.contains("log_installer \"restored previous app bundle after update failure\"")
        );
        assert!(script.contains("log_installer \"failed to restore previous app bundle\""));
        assert!(script.contains("log_installer \"self-update installer failed\""));
        assert!(script.contains("/usr/bin/codesign --verify --deep --strict \"$bundle\""));
        assert!(script.contains("sniper_executable=\"$bundle/Contents/MacOS/Sniper\""));
        assert!(script.contains("/bin/ps -axww -o pid= -o command="));
        assert!(script.contains("sub(/^[[:space:]]*[0-9]+[[:space:]]+/, \"\", $0)"));
        assert!(script.contains("index($0, exe) == 1"));
        assert!(!script.contains("pgrep -f \"$bundle/Contents/MacOS/Sniper\""));
        let health_check_pos = script
            .find("launch_health_check()")
            .expect("installer should define a launch health check");
        let before_pids_pos = script
            .find("before_pids=\"$(matching_sniper_pids)\"")
            .expect("installer should capture already-running app processes");
        let open_pos = script
            .find("if ! /usr/bin/open -n \"$bundle\"; then")
            .expect("installer should launch a new app instance inside the health check");
        let pgrep_pos = script
            .find("matching_sniper_pids | /usr/bin/grep -qx \"$candidate_pid\"")
            .expect("installer should verify the launched Sniper pid stays alive");
        let launch_pos = script
            .find("if launch_health_check; then")
            .expect("installer should require the launch health check before cleanup");
        let cleanup_pos = script
            .rfind("remove_sniper_backup_dir \"$backup\"")
            .expect("installer should clean up after a successful launch");
        assert!(health_check_pos < ditto_pos);
        assert!(before_pids_pos < open_pos);
        assert!(open_pos < pgrep_pos);
        assert!(pgrep_pos < launch_pos);
        assert!(launch_pos < cleanup_pos);
        assert!(script.contains("[ \"$launch_attempts\" -lt 50 ]"));
        assert!(script.contains("sleep 2"));
        assert!(script.contains("v*|V*) expected_version="));
        assert!(script.contains("v*|V*) installed_version="));
    }

    /// Runs the installer over made-up bundles in a folder with a Korean name,
    /// without a locale, as after a start from Finder. `open` only notes what
    /// it was given. Returns the log, the opened path and the folder.
    #[cfg(target_os = "macos")]
    fn run_update_installer(
        prepare: impl FnOnce(&std::path::Path, &std::path::Path),
    ) -> (String, String, std::path::PathBuf) {
        let folder =
            std::env::temp_dir().join(format!("sniper-installer-보안-{}", uuid::Uuid::new_v4()));
        let app = |place: &str, version: &str| {
            let bundle = folder.join(place).join("Sniper.app");
            let contents = bundle.join("Contents");
            std::fs::create_dir_all(contents.join("MacOS")).unwrap();
            std::fs::copy("/usr/bin/true", contents.join("MacOS/Sniper")).unwrap();
            write_test_info_plist(&bundle, "com.sm1ee.sniper", "Sniper", version);
            bundle
        };
        let (bundle, staged) = (app("installed", "0.1.0"), app("tmp/staged", "0.2.0"));
        prepare(&bundle, &staged);
        let open = folder.join("open");
        std::fs::write(
            &open,
            format!(
                "#!/bin/sh\nfor last; do :; done\necho \"$last\" > '{}'\n",
                folder.join("opened").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&open, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let output = std::process::Command::new(super::SH_PATH)
            .env_clear()
            .arg("-c")
            .arg(update_installer_script().replace("/usr/bin/open", &open.display().to_string()))
            // No process has this number, so there is none to wait for.
            .args(["sniper-installer", "99999999"])
            .args([&staged, &bundle, &folder.join("tmp")])
            .args(["v0.2.0", ""])
            .output()
            .unwrap();
        let opened = std::fs::read_to_string(folder.join("opened")).unwrap_or_default();
        (
            String::from_utf8_lossy(&output.stdout).into_owned(),
            opened.trim_end().to_owned(),
            folder,
        )
    }

    // `ps` writes the letters of such a path as escapes without a UTF-8
    // locale, so the new version was never found and always taken back.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_installer_finds_a_process_under_any_path() {
        use std::os::unix::process::CommandExt as _;

        let bundle = format!("/tmp/보안 도구\\n{}/Sniper.app", uuid::Uuid::new_v4());
        let mut running = std::process::Command::new("/bin/sleep")
            .arg0(format!("{bundle}/Contents/MacOS/Sniper"))
            .arg("60")
            .spawn()
            .unwrap();
        let script = update_installer_script();
        let functions = &script[..script.find("log_installer \"waiting for").unwrap()];
        let output = std::process::Command::new(super::SH_PATH)
            .env_clear()
            .arg("-c")
            .arg(format!("{functions}\nmatching_sniper_pids"))
            .args(["sniper-installer", "1", "/staged", &bundle, "/tmp", "1", ""])
            .output()
            .unwrap();
        running.kill().unwrap();
        running.wait().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            running.id().to_string(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // An update that failed left nothing on the screen, and after some
    // failures no Sniper either.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_update_opens_the_old_version_and_says_why() {
        let version = |bundle: &std::path::Path| {
            std::fs::read_to_string(bundle.join("Contents/Info.plist")).unwrap_or_default()
        };
        for (case, prepare) in [
            (
                "a copy cut short",
                (|_: &std::path::Path, staged: &std::path::Path| {
                    std::fs::write(staged.join("Contents/Info.plist"), "<?xml").unwrap()
                }) as fn(&std::path::Path, &std::path::Path),
            ),
            ("a locked app", |bundle, _| {
                assert!(std::process::Command::new("/usr/bin/chflags")
                    .arg("uchg")
                    .arg(bundle)
                    .status()
                    .unwrap()
                    .success())
            }),
        ] {
            let (log, opened, folder) = run_update_installer(prepare);
            let bundle = folder.join("installed/Sniper.app");
            let _ = std::process::Command::new("/usr/bin/chflags")
                .arg("nouchg")
                .arg(&bundle)
                .status();
            assert!(version(&bundle).contains("0.1.0"), "{case}: {log}");
            assert_eq!(opened, bundle.display().to_string(), "{case}: {log}");
            assert_eq!(
                std::fs::read_dir(folder.join("installed")).unwrap().count(),
                1,
                "{case}: {log}"
            );
            assert!(super::failed_update_reason(&log).is_some(), "{case}: {log}");
            let _ = std::fs::remove_dir_all(folder);
        }
    }

    // The installer takes the new version for started when it is still open
    // after two seconds. An alert kept it open, and the version before it,
    // which worked, was deleted.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_start_knows_that_an_installer_waits_for_it() {
        use super::installer_watches_bundle;

        let folder =
            std::env::temp_dir().join(format!("sniper-installer-watch-{}", uuid::Uuid::new_v4()));
        let bundle = folder.join("Sniper.app");
        std::fs::create_dir_all(&bundle).unwrap();
        assert!(!installer_watches_bundle(&bundle));

        let mut ended = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        ended.wait().unwrap();
        std::fs::create_dir(folder.join(format!("Sniper.app.previous.{}", ended.id()))).unwrap();
        std::fs::create_dir(folder.join("Sniper.app.previous.old")).unwrap();
        assert!(
            !installer_watches_bundle(&bundle),
            "one that was left behind"
        );

        std::fs::create_dir(folder.join(format!("Sniper.app.previous.{}", std::process::id())))
            .unwrap();
        assert!(installer_watches_bundle(&bundle));
        std::fs::remove_dir_all(folder).unwrap();
        assert!(update_installer_script().contains("backup=\"${bundle}.previous.$$\""));
    }

    #[test]
    fn a_failed_update_is_told_once() {
        use std::io::Write as _;

        let data_dir =
            std::env::temp_dir().join(format!("sniper-update-failure-{}", uuid::Uuid::new_v4()));
        assert_eq!(take_update_failure(&data_dir), None);
        let path = self_update_installer_log_path(&data_dir);
        let mut log = open_self_update_installer_log(&path).unwrap();
        writeln!(
            log,
            "sniper-installer: update failed: The new version did not start."
        )
        .unwrap();
        assert_eq!(
            take_update_failure(&data_dir).as_deref(),
            Some("The new version did not start.")
        );
        assert_eq!(take_update_failure(&data_dir), None);
        // The next update that works says nothing of the one before it.
        writeln!(log, "sniper-installer: update failed: Again.").unwrap();
        writeln!(
            log,
            "sniper-installer: update installed and launched successfully"
        )
        .unwrap();
        assert_eq!(take_update_failure(&data_dir), None);
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn self_update_installer_log_is_private_and_rejects_symlink() {
        use std::io::Write as _;

        let temp_dir =
            std::env::temp_dir().join(format!("sniper-self-update-log-{}", uuid::Uuid::new_v4()));
        let log_path = self_update_installer_log_path(&temp_dir);
        {
            let mut log = open_self_update_installer_log(&log_path).unwrap();
            writeln!(log, "child output").unwrap();
        }

        let body = std::fs::read_to_string(&log_path).unwrap();
        assert!(body.contains("--- Sniper self-update installer "));
        assert!(body.contains("child output"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::{symlink, PermissionsExt as _};

            assert_eq!(
                std::fs::metadata(&log_path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let symlink_path = temp_dir.join("symlink.log");
            symlink(&log_path, &symlink_path).unwrap();
            assert!(open_self_update_installer_log(&symlink_path).is_err());
        }

        let _ = std::fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn self_update_team_identifier_parser_rejects_missing_or_wrong_team() {
        assert_eq!(
            parse_codesign_team_identifier(
                "Executable=/Applications/Sniper.app/Contents/MacOS/Sniper\nTeamIdentifier=ABCDE12345\n"
            ),
            Some("ABCDE12345".to_string())
        );
        assert_eq!(
            parse_codesign_team_identifier("TeamIdentifier=not set\n"),
            None
        );
        assert_eq!(parse_codesign_team_identifier("Authority=Ad Hoc\n"), None);
    }

    #[cfg(target_os = "macos")]
    fn write_test_info_plist(
        app_dir: &std::path::Path,
        bundle_id: &str,
        executable: &str,
        version: &str,
    ) {
        let contents_dir = app_dir.join("Contents");
        std::fs::create_dir_all(&contents_dir).unwrap();
        std::fs::write(
            contents_dir.join("Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>{bundle_id}</string>
  <key>CFBundleExecutable</key>
  <string>{executable}</string>
  <key>CFBundleShortVersionString</key>
  <string>{version}</string>
</dict>
</plist>
"#
            ),
        )
        .unwrap();
    }
    #[tokio::test]
    async fn snapshot_canceled_writer_blocks_session_deletion_and_cannot_recreate_root() {
        let (root, state) = delete_commit_test_state();
        let session = state.session().await;
        let id = session.id();
        state
            .create_session(Some("Synthetic survivor".into()))
            .await
            .unwrap();
        let (entered, resume) =
            session.pause_next_snapshot(crate::session::SnapshotTestPhase::Prepared);
        let save = tokio::spawn({
            let session = session.clone();
            async move { session.persist().await }
        });
        entered.await.unwrap();
        save.abort();
        assert!(save.await.unwrap_err().is_cancelled());
        let mut deletion = tokio::spawn({
            let state = state.clone();
            async move { state.delete_session(id).await }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), &mut deletion)
                .await
                .is_err()
        );
        assert!(session.storage_dir().is_dir());
        resume.send(()).unwrap();
        deletion.await.unwrap().unwrap();
        assert!(!session.storage_dir().exists());
        assert!(session.persist().await.is_err());
        assert!(session.persist_state_only().await.is_err());
        assert!(
            !session.storage_dir().exists(),
            "queued stale persistence must not recreate deleted storage"
        );
        drop(session);
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn snapshot_canceled_writer_blocks_different_context_eviction() {
        let (root, state) = delete_commit_test_state();
        let original = state.session().await;
        let id = original.id();
        state
            .create_session(Some("Synthetic active".into()))
            .await
            .unwrap();
        let replacement = state.sessions.load_context_read_only(id).unwrap();
        let workspace = replacement.workspace.snapshot().await;
        let (entered, resume) =
            original.pause_next_snapshot(crate::session::SnapshotTestPhase::Prepared);
        let save = tokio::spawn({
            let original = original.clone();
            async move { original.persist().await }
        });
        entered.await.unwrap();
        save.abort();
        assert!(save.await.unwrap_err().is_cancelled());
        let mut replace = tokio::spawn({
            let state = state.clone();
            let replacement = replacement.clone();
            async move {
                let operation = state.session_operation_lock(id).await;
                let _operation = operation.lock().await;
                state
                    .replace_workspace_state_and_persist(&replacement, workspace)
                    .await
            }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), &mut replace)
                .await
                .is_err()
        );
        assert!(std::sync::Arc::ptr_eq(
            state.session_contexts.lock().await.get(&id).unwrap(),
            &original
        ));
        resume.send(()).unwrap();
        replace.await.unwrap().unwrap();
        assert!(!state.session_contexts.lock().await.contains_key(&id));
        assert!(replacement.storage_dir().is_dir());
        drop(replacement);
        drop(original);
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn snapshot_canceled_offline_rotation_blocks_deletion_until_its_worker_finishes() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (root, state) = delete_commit_test_state();
            let metadata = state
                .sessions
                .create_session(Some("Synthetic offline journal".into()))
                .unwrap();
            let id = metadata.id;
            let mut session = state.sessions.load_context(id).unwrap();
            std::sync::Arc::get_mut(&mut std::sync::Arc::get_mut(&mut session).unwrap().store)
                .unwrap()
                .disconnect_journal_writer_for_test()
                .unwrap();
            state
                .session_contexts
                .lock()
                .await
                .insert(id, session.clone());
            let (blocked, ready) = tokio::sync::oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let occupied = tokio::task::spawn_blocking(move || {
                let _ = blocked.send(());
                wait.recv().unwrap();
            });
            ready.await.unwrap();
            let save = tokio::spawn({
                let session = session.clone();
                async move { session.persist().await }
            });
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while !session.store.persistence_mutation_locked_for_test() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            save.abort();
            assert!(save.await.unwrap_err().is_cancelled());
            let mut deletion = tokio::spawn({
                let state = state.clone();
                async move { state.delete_session(id).await }
            });
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(30), &mut deletion)
                    .await
                    .is_err()
            );
            assert!(session.storage_dir().is_dir());
            release.send(()).unwrap();
            occupied.await.unwrap();
            deletion.await.unwrap().unwrap();
            assert!(!session.storage_dir().exists());
            assert!(session.persist().await.is_err());
            assert!(!session.storage_dir().exists());
            drop(session);
            drop(state);
            std::fs::remove_dir_all(root).unwrap();
        });
    }
}
