use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::Duration;

use aes::cipher::{BlockEncrypt, KeyInit};
use aes::{Aes128, Aes192, Aes256};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use rand::Rng;
use rsa::pkcs1::{DecodeRsaPrivateKey, EncodeRsaPrivateKey};
use rsa::pkcs8::EncodePublicKey;
use rsa::sha2::Sha256;
use rsa::Oaep;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{broadcast, RwLock};
use tracing::{debug, info, warn};
use url::{form_urlencoded, Url};
use uuid::Uuid;

use crate::{event_log::EventLevel, session::SessionContext, state::AppState};

const MAX_OAST_BROADCAST_CAPACITY: usize = 4096;
const MAX_OAST_POLL_BODY_BYTES: usize = 1_048_576;
// Larger than for the servers that list the same callbacks at each poll: what
// Interactsh hands over is gone from the server, and one answer can hold all
// that came while Sniper was closed.
const MAX_INTERACTSH_POLL_BODY_BYTES: usize = 32 * 1_048_576;
const MAX_OAST_POLL_CALLBACKS: usize = 4096;
const MAX_OAST_CALLBACK_FIELD_BYTES: usize = 64 * 1024;
const NOT_A_POLL_ANSWER: &str = "the answer was not one of such a server";

// ── Provider enum ──

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum OastProvider {
    Interactsh,
    Boast,
    #[default]
    Custom,
}

impl std::fmt::Display for OastProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Interactsh => write!(f, "interactsh"),
            Self::Boast => write!(f, "boast"),
            Self::Custom => write!(f, "custom"),
        }
    }
}

// ── Configuration ──

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OastConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub server_url: String,
    #[serde(default)]
    pub token: String,
    #[serde(default = "default_polling_interval")]
    pub polling_interval_secs: u64,
    #[serde(default)]
    pub provider: OastProvider,
}

fn default_polling_interval() -> u64 {
    5
}

impl Default for OastConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            server_url: String::new(),
            token: String::new(),
            polling_interval_secs: 5,
            provider: OastProvider::default(),
        }
    }
}

// ── Callback types (backward compatible) ──

/// A single OAST callback received from the polling server.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OastCallback {
    pub id: Uuid,
    pub received_at: DateTime<Utc>,
    pub protocol: String,
    pub remote_addr: String,
    pub raw_data: String,
    pub correlation_id: String,
    /// The server hands over each callback once, as Interactsh does, so one
    /// that looks like an earlier one is a second call of the target.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delivered_once: bool,
    /// For a server that lists its callbacks at each poll: its id or time of
    /// this one, and how many equal ones it listed before it. `None` in what an
    /// older version saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listing: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OastCallbackSummary {
    pub id: Uuid,
    pub received_at: DateTime<Utc>,
    pub protocol: String,
    pub remote_addr: String,
    pub correlation_id: String,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct OastCallbackDedupKey {
    protocol: String,
    remote_addr: String,
    correlation_id: String,
    raw_data: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    listing: Option<String>,
}

impl OastCallback {
    pub fn summary(&self) -> OastCallbackSummary {
        OastCallbackSummary {
            id: self.id,
            received_at: self.received_at,
            protocol: self.protocol.clone(),
            remote_addr: self.remote_addr.clone(),
            correlation_id: self.correlation_id.clone(),
        }
    }
}

// ── Registration state for Interactsh and BOAST ──

#[allow(clippy::large_enum_variant)]
enum RegistrationState {
    None,
    Interactsh {
        server_url: String,
        token: String,
        correlation_id: String,
        secret_key: String,
        private_key: rsa::RsaPrivateKey,
    },
    /// The id is what the server makes of the secret, the same each time.
    Boast {
        server_url: String,
        secret: String,
        id: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredOastRegistration {
    #[serde(default)]
    pub server_url: String,
    #[serde(default)]
    pub token: String,
    pub correlation_id: String,
    pub secret_key: String,
    /// Empty for BOAST, which has none. An older version drops such a one.
    pub private_key_pkcs1_pem: String,
}

// ── Interactsh registration result ──

struct InteractshRegistration {
    correlation_id: String,
    secret_key: String,
    private_key: rsa::RsaPrivateKey,
}

struct PendingInteractshDeregistration {
    base_url: String,
    correlation_id: String,
    secret_key: String,
    token: String,
}

/// What a poll of an OAST server brought.
#[derive(Default)]
struct OastPoll {
    callbacks: Vec<OastCallback>,
    /// The server no longer has the registration it was polled with, and the
    /// store has dropped it.
    unregistered: bool,
    /// The store has a new registration, which is to be saved.
    registered: bool,
    /// What the server handed over and nobody will see, for the event log.
    lost: Option<String>,
    /// Why nothing was read, for the status and the event log: never the token,
    /// a URL or what the server wrote.
    failed: Option<String>,
}

impl From<Vec<OastCallback>> for OastPoll {
    fn from(callbacks: Vec<OastCallback>) -> Self {
        Self {
            callbacks,
            ..Self::default()
        }
    }
}

impl OastPoll {
    fn failed(reason: impl std::fmt::Display) -> Self {
        Self {
            failed: Some(format!("Polling failed: {reason}")),
            ..Self::default()
        }
    }
}

// ── OastStore ──

/// Store for OAST callbacks. Mirrors ScannerStore pattern.
pub struct OastStore {
    max_entries: usize,
    entries: RwLock<VecDeque<OastCallback>>,
    events: broadcast::Sender<OastCallbackSummary>,
    config: RwLock<OastConfig>,
    registration: RwLock<RegistrationState>,
    /// Why the last poll or registration failed, and what it was sent with.
    failure: RwLock<Option<(OastConfig, String)>>,
    cleared_keys: RwLock<VecDeque<OastCallbackDedupKey>>,
    clear_generation: AtomicU64,
}

impl OastStore {
    pub fn new(max_entries: usize) -> Self {
        Self::new_with_config(max_entries, OastConfig::default())
    }

    pub fn new_with_config(max_entries: usize, config: OastConfig) -> Self {
        let (events, _) = broadcast::channel(max_entries.clamp(64, MAX_OAST_BROADCAST_CAPACITY));
        Self {
            max_entries,
            entries: RwLock::new(VecDeque::new()),
            events,
            config: RwLock::new(config),
            registration: RwLock::new(RegistrationState::None),
            failure: RwLock::new(None),
            cleared_keys: RwLock::new(VecDeque::new()),
            clear_generation: AtomicU64::new(0),
        }
    }

    pub async fn push(&self, callback: OastCallback) -> bool {
        self.push_inner(callback, None).await
    }

    pub async fn push_if_generation(&self, callback: OastCallback, generation: u64) -> bool {
        self.push_inner(callback, Some(generation)).await
    }

    async fn push_inner(&self, callback: OastCallback, generation: Option<u64>) -> bool {
        // A list read before a Clear brings back what was cleared. One that is
        // handed over once was never in the list.
        let generation = generation.filter(|_| !callback.delivered_once);
        if generation.is_some_and(|expected| self.clear_generation() != expected) {
            return false;
        }
        let dedup_key = callback_dedup_key(&callback);
        let summary = callback.summary();
        let cleared_keys = self.cleared_keys.read().await;
        if cleared_keys
            .iter()
            .any(|cleared| Some(cleared) == dedup_key.as_ref())
        {
            return false;
        }
        let mut entries = self.entries.write().await;
        if generation.is_some_and(|expected| self.clear_generation() != expected) {
            return false;
        }
        if dedup_key.is_some()
            && entries
                .iter()
                .any(|existing| callback_dedup_key(existing) == dedup_key)
        {
            return false;
        }
        entries.push_front(callback);
        while entries.len() > self.max_entries {
            entries.pop_back();
        }
        let _ = self.events.send(summary);
        true
    }

    /// Files what one poll brought, and tells whether that changed anything.
    async fn push_poll(&self, callbacks: Vec<OastCallback>, generation: u64) -> bool {
        let mut changed = self.adopt_saved(&callbacks).await;
        for callback in callbacks {
            changed |= self.push_if_generation(callback, generation).await;
        }
        changed
    }

    /// An older version kept no `listing`, and dropped each entry that looked
    /// like one it had. What it saved gets the listing of the first such entry,
    /// and the others stay out, or they would all come back once.
    async fn adopt_saved(&self, listed: &[OastCallback]) -> bool {
        let mut cleared_keys = self.cleared_keys.write().await;
        let mut entries = self.entries.write().await;
        let cleared = cleared_keys.iter().filter(|key| key.listing.is_none());
        let mut saved: HashMap<_, _> = cleared.map(|key| (key.clone(), None)).collect();
        let rows = entries.iter().enumerate();
        saved.extend(
            rows.filter(|(_, row)| row.listing.is_none())
                .filter_map(|(index, row)| Some((callback_dedup_key(row)?, Some(index)))),
        );
        let mut adopted = HashSet::new();
        for mut key in listed.iter().filter_map(callback_dedup_key) {
            let listing = key.listing.take();
            let Some(row) = saved.get_mut(&key) else {
                continue;
            };
            adopted.insert(key.clone());
            if let Some(index) = row.take() {
                entries[index].listing = listing;
            } else {
                let key = OastCallbackDedupKey { listing, ..key };
                push_cleared_key(&mut cleared_keys, key, self.max_entries);
            }
        }
        cleared_keys.retain(|key| !adopted.contains(key));
        !adopted.is_empty()
    }

    pub fn clear_generation(&self) -> u64 {
        self.clear_generation.load(Ordering::Acquire)
    }

    pub fn restore_clear_generation(&self, generation: u64) {
        self.clear_generation.store(generation, Ordering::Release);
    }

    pub async fn list(&self, limit: Option<usize>) -> Vec<OastCallbackSummary> {
        let entries = self.entries.read().await;
        entries
            .iter()
            .take(limit.unwrap_or(self.max_entries).min(self.max_entries))
            .map(OastCallback::summary)
            .collect()
    }

    pub async fn get(&self, id: Uuid) -> Option<OastCallback> {
        let entries = self.entries.read().await;
        entries.iter().find(|c| c.id == id).cloned()
    }

    pub async fn clear(&self) {
        self.clear_generation.fetch_add(1, Ordering::AcqRel);
        let mut cleared_keys = self.cleared_keys.write().await;
        let mut entries = self.entries.write().await;
        for key in entries.iter().filter_map(callback_dedup_key) {
            push_cleared_key(&mut cleared_keys, key, self.max_entries);
        }
        entries.clear();
    }

    pub async fn count(&self) -> usize {
        self.entries.read().await.len()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<OastCallbackSummary> {
        self.events.subscribe()
    }

    pub async fn get_config(&self) -> OastConfig {
        self.config.read().await.clone()
    }

    pub async fn update_config(&self, new_config: OastConfig) {
        *self.config.write().await = new_config;
    }

    pub async fn snapshot(&self) -> Vec<OastCallback> {
        self.entries.read().await.iter().cloned().collect()
    }

    pub async fn snapshot_cleared_keys(&self) -> Vec<OastCallbackDedupKey> {
        self.cleared_keys.read().await.iter().cloned().collect()
    }

    pub async fn snapshot_registration(&self) -> Option<StoredOastRegistration> {
        let registration = self.registration.read().await;
        match &*registration {
            RegistrationState::Interactsh {
                server_url,
                token,
                correlation_id,
                secret_key,
                private_key,
            } => private_key
                .to_pkcs1_pem(rsa::pkcs1::LineEnding::LF)
                .ok()
                .map(|pem| StoredOastRegistration {
                    server_url: server_url.clone(),
                    token: token.clone(),
                    correlation_id: correlation_id.clone(),
                    secret_key: secret_key.clone(),
                    private_key_pkcs1_pem: pem.to_string(),
                }),
            RegistrationState::Boast {
                server_url,
                secret,
                id,
            } => Some(StoredOastRegistration {
                server_url: server_url.clone(),
                token: String::new(),
                correlation_id: id.clone(),
                secret_key: secret.clone(),
                private_key_pkcs1_pem: String::new(),
            }),
            RegistrationState::None => None,
        }
    }

    pub fn restore_registration_blocking(&self, registration: Option<StoredOastRegistration>) {
        let restored = registration
            .and_then(|stored| {
                if stored.private_key_pkcs1_pem.is_empty() {
                    return Some(RegistrationState::Boast {
                        server_url: stored.server_url,
                        secret: stored.secret_key,
                        id: stored.correlation_id,
                    });
                }
                let private_key =
                    rsa::RsaPrivateKey::from_pkcs1_pem(&stored.private_key_pkcs1_pem).ok()?;
                Some(RegistrationState::Interactsh {
                    server_url: stored.server_url,
                    token: stored.token,
                    correlation_id: stored.correlation_id,
                    secret_key: stored.secret_key,
                    private_key,
                })
            })
            .unwrap_or(RegistrationState::None);
        *self.registration_mut_blocking() = restored;
    }

    pub async fn restore(&self, callbacks: Vec<OastCallback>) {
        let mut entries = self.entries.write().await;
        *entries = callbacks_to_entries(callbacks, self.max_entries);
    }

    pub fn restore_blocking(&self, callbacks: Vec<OastCallback>) {
        *self.entries_mut_blocking() = callbacks_to_entries(callbacks, self.max_entries);
    }

    pub async fn restore_cleared_keys(&self, keys: Vec<OastCallbackDedupKey>) {
        *self.cleared_keys.write().await = cleared_keys_to_entries(keys, self.max_entries);
    }

    pub fn restore_cleared_keys_blocking(&self, keys: Vec<OastCallbackDedupKey>) {
        *self.cleared_keys_mut_blocking() = cleared_keys_to_entries(keys, self.max_entries);
    }

    /// Blocking mutable access to entries — for use outside async context (e.g. session restore).
    pub fn entries_mut_blocking(
        &self,
    ) -> tokio::sync::RwLockWriteGuard<'_, VecDeque<OastCallback>> {
        // tokio::sync::RwLock doesn't have blocking_write, so use try_write in a spin.
        // At init time there's no contention so this succeeds immediately.
        loop {
            if let Ok(guard) = self.entries.try_write() {
                return guard;
            }
            std::thread::yield_now();
        }
    }

    fn registration_mut_blocking(&self) -> tokio::sync::RwLockWriteGuard<'_, RegistrationState> {
        loop {
            if let Ok(guard) = self.registration.try_write() {
                return guard;
            }
            std::thread::yield_now();
        }
    }

    fn cleared_keys_mut_blocking(
        &self,
    ) -> tokio::sync::RwLockWriteGuard<'_, VecDeque<OastCallbackDedupKey>> {
        loop {
            if let Ok(guard) = self.cleared_keys.try_write() {
                return guard;
            }
            std::thread::yield_now();
        }
    }

    /// The id and the payloads' domain of an Interactsh registration. The
    /// payloads that a Template Scan makes of them are Interactsh's alone.
    pub async fn get_registration_info(&self) -> Option<(String, String)> {
        let registration = self.registration_status().await?;
        let config = self.config.read().await;
        (config.provider == OastProvider::Interactsh).then_some(registration)
    }

    /// The id and the payloads' domain, if the session is registered with the
    /// server of its settings.
    pub async fn registration_status(&self) -> Option<(String, String)> {
        let config = self.config.read().await;
        if !config.enabled || !self.registration_matches_config(&config).await {
            return None;
        }
        match &*self.registration.read().await {
            RegistrationState::Interactsh {
                correlation_id: id, ..
            }
            | RegistrationState::Boast { id, .. } => {
                Some((id.clone(), extract_domain(&config.server_url)))
            }
            RegistrationState::None => None,
        }
    }

    /// Why the last poll or registration failed, if it did and the server and
    /// token are still the ones it was sent with.
    pub async fn last_failure(&self) -> Option<String> {
        let config = self.config.read().await;
        let failure = self.failure.read().await;
        failure
            .as_ref()
            .filter(|(failed, _)| oast_poll_target_still_current(&config, failed))
            .map(|(_, reason)| reason.clone())
    }

    /// Keeps how a poll ended, and tells whether that is news: polling has
    /// begun to fail, or works again.
    async fn note_outcome(&self, config: &OastConfig, failed: Option<String>) -> bool {
        let mut failure = self.failure.write().await;
        let news = match (&*failure, &failed) {
            (Some((before, _)), Some(_)) => !oast_poll_target_still_current(config, before),
            (before, now) => before.is_some() != now.is_some(),
        };
        *failure = failed.map(|reason| (config.clone(), reason));
        news
    }

    pub async fn registration_matches_config(&self, config: &OastConfig) -> bool {
        let reg = self.registration.read().await;
        match (&*reg, &config.provider) {
            (
                RegistrationState::Interactsh {
                    server_url, token, ..
                },
                OastProvider::Interactsh,
            ) => server_url == &config.server_url && token == &config.token,
            (RegistrationState::Boast { server_url, .. }, OastProvider::Boast) => {
                server_url == &config.server_url
            }
            _ => false,
        }
    }

    async fn set_registration(&self, state: RegistrationState) {
        *self.registration.write().await = state;
    }

    async fn clear_registration(&self) {
        *self.registration.write().await = RegistrationState::None;
    }

    /// Clears the registration with this id, and not one made meanwhile.
    async fn forget_registration(&self, id: &str) -> bool {
        let mut registration = self.registration.write().await;
        let found = matches!(
            &*registration,
            RegistrationState::Interactsh { correlation_id, .. } if correlation_id == id
        );
        if found {
            *registration = RegistrationState::None;
        }
        found
    }
}

fn callbacks_to_entries(
    callbacks: Vec<OastCallback>,
    max_entries: usize,
) -> VecDeque<OastCallback> {
    let mut seen = HashSet::new();
    callbacks
        .into_iter()
        .filter(callback_fields_within_oast_limits)
        .filter(|callback| callback_dedup_key(callback).is_none_or(|key| seen.insert(key)))
        .take(max_entries)
        .collect()
}

fn cleared_keys_to_entries(
    keys: Vec<OastCallbackDedupKey>,
    max_entries: usize,
) -> VecDeque<OastCallbackDedupKey> {
    let mut seen = HashSet::new();
    keys.into_iter()
        .filter(|key| seen.insert(key.clone()))
        .take(max_entries)
        .collect()
}

fn push_cleared_key(
    cleared_keys: &mut VecDeque<OastCallbackDedupKey>,
    key: OastCallbackDedupKey,
    max_entries: usize,
) {
    if cleared_keys.iter().any(|cleared| cleared == &key) {
        return;
    }
    cleared_keys.push_front(key);
    while cleared_keys.len() > max_entries {
        cleared_keys.pop_back();
    }
}

/// What tells that a server lists a callback again; `None` for one that is
/// never listed twice.
fn callback_dedup_key(callback: &OastCallback) -> Option<OastCallbackDedupKey> {
    (!callback.delivered_once).then(|| OastCallbackDedupKey {
        protocol: callback.protocol.trim().to_ascii_lowercase(),
        remote_addr: callback.remote_addr.trim().to_string(),
        correlation_id: callback.correlation_id.trim().to_string(),
        raw_data: callback.raw_data.clone(),
        listing: callback.listing.clone(),
    })
}

/// The callbacks a server lists at each poll. Equal entries of one answer are
/// as many calls, and what is past the limits is told.
fn listed_poll(mut callbacks: Vec<OastCallback>) -> OastPoll {
    let mut listed = HashMap::new();
    for callback in &mut callbacks {
        cut_raw_data(&mut callback.raw_data);
        let before: &mut usize = listed.entry(callback_dedup_key(callback)).or_default();
        if let Some(listing) = &mut callback.listing {
            listing.push_str(&format!(" {before}"));
        }
        *before += 1;
    }
    let total = callbacks.len();
    // An entry without a time has that of its reading, so that such a list
    // keeps its order.
    callbacks.sort_by_key(|callback| callback.received_at);
    callbacks.drain(..total.saturating_sub(MAX_OAST_POLL_CALLBACKS));
    callbacks.retain(callback_fields_within_oast_limits);
    let read = callbacks.len();
    OastPoll {
        lost: (read < total).then(|| {
            format!(
                "The OAST server lists {total} callbacks, and Sniper read {read} of them. It reads the last {MAX_OAST_POLL_CALLBACKS} of a list, and none with an address or an id over {} KB.",
                MAX_OAST_CALLBACK_FIELD_BYTES / 1024
            )
        }),
        ..callbacks.into()
    }
}

// ── Helper: extract domain from URL ──

fn extract_domain(url: &str) -> String {
    if let Ok(domain) = oast_payload_domain(url) {
        return domain;
    }
    let base = url.trim_end_matches('/');
    base.strip_prefix("https://")
        .or_else(|| base.strip_prefix("http://"))
        .unwrap_or(base)
        .to_string()
}

// ── Helper: generate random hex string ──

fn random_hex(len: usize) -> String {
    let mut rng = rand::thread_rng();
    (0..len)
        .map(|_| format!("{:x}", rng.gen::<u8>() & 0x0f))
        .collect()
}

// ── Public utility functions (backward compatible) ──

/// Generate a unique correlation ID for OAST payloads.
pub fn generate_correlation_id() -> String {
    let id = Uuid::new_v4();
    let hex = id.as_simple().to_string();
    hex[..12].to_string()
}

/// Build an OAST payload, rejecting server URLs that cannot produce a valid DNS payload.
pub fn build_oast_payload_checked(
    server_url: &str,
    correlation_id: &str,
) -> Result<String, String> {
    let trimmed = server_url.trim();
    if trimmed.is_empty() {
        return Err("OAST server URL is required before generating a payload.".to_string());
    }

    match Url::parse(trimmed) {
        Ok(url) => {
            let scheme = url.scheme();
            if scheme != "http" && scheme != "https" {
                return Err("OAST server URL must use http or https.".to_string());
            }
            if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
                return Err(
                    "OAST server URL cannot include a path, query, or fragment.".to_string()
                );
            }
            let domain = oast_payload_domain(trimmed)?;
            Ok(format!("{correlation_id}.{domain}"))
        }
        Err(_) => {
            let base = trimmed.trim_end_matches('/');
            if base.is_empty() {
                return Err("OAST server URL is required before generating a payload.".to_string());
            }
            if base.contains('/')
                || base.contains('?')
                || base.contains('#')
                || base.chars().any(char::is_whitespace)
            {
                return Err(
                    "OAST server URL must be a host or http/https URL without path, query, or fragment."
                        .to_string(),
                );
            }
            Ok(format!("{base}/{correlation_id}"))
        }
    }
}

fn oast_payload_domain(server_url: &str) -> Result<String, String> {
    let url =
        Url::parse(server_url.trim()).map_err(|_| "OAST server URL is invalid.".to_string())?;
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err("OAST server URL must use http or https.".to_string());
    }
    let domain = url
        .host_str()
        .map(str::trim)
        .map(|host| host.trim_end_matches('.'))
        .filter(|host| !host.is_empty())
        .ok_or_else(|| "OAST server URL must include a host.".to_string())?;
    Ok(domain.to_string())
}

pub fn validate_oast_server_url(server_url: &str) -> Result<(), String> {
    let trimmed = server_url.trim();
    if trimmed != server_url {
        return Err("OAST server URL must not include surrounding whitespace.".to_string());
    }
    if trimmed.is_empty() {
        return Ok(());
    }

    let url = Url::parse(trimmed).map_err(|_| "OAST server URL is invalid.".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("OAST server URL must use http or https.".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("OAST server URL must not include credentials.".to_string());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("OAST server URL must include a host.".to_string());
    }
    if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
        return Err("OAST server URL must not include a path, query, or fragment.".to_string());
    }
    Ok(())
}

fn oast_endpoint_url(base_url: &str, path: &str, query: &[(&str, &str)]) -> String {
    let base = base_url.trim_end_matches('/');
    let path = path.trim_start_matches('/');
    let endpoint = format!("{base}/{path}");
    if query.is_empty() {
        return endpoint;
    }

    if let Ok(mut url) = Url::parse(&endpoint) {
        {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
        }
        return url.to_string();
    }

    let mut encoded = form_urlencoded::Serializer::new(String::new());
    for (key, value) in query {
        encoded.append_pair(key, value);
    }
    format!("{endpoint}?{}", encoded.finish())
}

/// Why an OAST server gave no answer. The error itself names the URL, whose
/// query carries the token or the registration's secret.
fn request_failure(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "the server did not answer in time"
    } else if error.is_connect() {
        "could not connect to the server"
    } else {
        "the request broke off"
    }
}

/// The body, or the poll that ends without one.
async fn read_limited_oast_poll_body(
    response: reqwest::Response,
    provider: &'static str,
    max: usize,
) -> Result<Vec<u8>, OastPoll> {
    let too_long = || {
        let mb = max / 1_048_576;
        OastPoll {
            lost: Some(format!(
                "The answer of the OAST server was over {mb} MB, and Sniper read none of the callbacks in it."
            )),
            ..OastPoll::failed(format_args!("the answer was over {mb} MB"))
        }
    };
    if let Some(length) = response.content_length() {
        if length > max as u64 {
            debug!(
                provider,
                length, max, "OAST poll body rejected by content length"
            );
            return Err(too_long());
        }
    }

    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(error) => {
                debug!(provider, error = %error.without_url(), "OAST poll body read failed");
                return Err(OastPoll::failed("the answer broke off"));
            }
        };
        if body.len().saturating_add(chunk.len()) > max {
            debug!(
                provider,
                max, "OAST poll body rejected after streaming limit"
            );
            return Err(too_long());
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

/// Cuts raw data to the limit and says so in it: that the target called is
/// worth more than the end of a file it posted.
fn cut_raw_data(raw_data: &mut String) {
    if raw_data.len() <= MAX_OAST_CALLBACK_FIELD_BYTES {
        return;
    }
    let mark = format!("\n[Cut. {} bytes in all]", raw_data.len());
    let end = raw_data.floor_char_boundary(MAX_OAST_CALLBACK_FIELD_BYTES - mark.len());
    // A new string, since a cut one would hold on to the memory of the whole.
    *raw_data = format!("{}{mark}", &raw_data[..end]);
}

fn callback_fields_within_oast_limits(callback: &OastCallback) -> bool {
    callback.protocol.len() <= MAX_OAST_CALLBACK_FIELD_BYTES
        && callback.remote_addr.len() <= MAX_OAST_CALLBACK_FIELD_BYTES
        && callback.raw_data.len() <= MAX_OAST_CALLBACK_FIELD_BYTES
        && callback.correlation_id.len() <= MAX_OAST_CALLBACK_FIELD_BYTES
        && callback.listing.as_ref().map_or(0, String::len) <= MAX_OAST_CALLBACK_FIELD_BYTES
}

// ── Generate payload (multi-backend aware) ──

/// Generate an OAST payload. Returns (correlation_id, full_payload).
///
/// - Interactsh: uses registered correlation_id + random nonce + server domain
/// - BOAST: the id that the server gave + server domain, the same each time
/// - Custom: uses a fresh UUID-based correlation_id + server URL
pub async fn generate_payload(store: &OastStore) -> Option<(String, String)> {
    let config = store.get_config().await;
    if !config.enabled || config.server_url.is_empty() {
        return None;
    }

    match config.provider {
        OastProvider::Interactsh => {
            let reg = store.registration.read().await;
            match &*reg {
                RegistrationState::Interactsh {
                    server_url,
                    token,
                    correlation_id,
                    ..
                } => {
                    if server_url != &config.server_url || token != &config.token {
                        debug!("Interactsh registration does not match current config");
                        return None;
                    }
                    let payload = build_interactsh_payload(correlation_id, &config.server_url);
                    Some((correlation_id.clone(), payload))
                }
                RegistrationState::Boast { .. } | RegistrationState::None => {
                    debug!("Interactsh not registered, refusing unrecoverable payload generation");
                    None
                }
            }
        }
        OastProvider::Boast => {
            let (id, domain) = store.registration_status().await?;
            let payload = format!("{id}.{domain}");
            Some((id, payload))
        }
        OastProvider::Custom => {
            let cid = generate_correlation_id();
            match build_oast_payload_checked(&config.server_url, &cid) {
                Ok(payload) => Some((cid, payload)),
                Err(error) => {
                    warn!("Refusing to generate OAST payload: {error}");
                    None
                }
            }
        }
    }
}

// ══════════════════════════════════════════════════════════════════════
// Interactsh backend
// ══════════════════════════════════════════════════════════════════════

/// Register with an Interactsh server.
async fn register_interactsh(
    base_url: &str,
    token: &str,
    client: &reqwest::Client,
) -> Result<InteractshRegistration, String> {
    // 1. Generate RSA-2048 keypair, which holds a thread for a while
    let keys = tokio::task::spawn_blocking(|| {
        let mut rng = rand::thread_rng();
        let priv_key = rsa::RsaPrivateKey::new(&mut rng, 2048)
            .map_err(|e| format!("RSA keygen failed: {e}"))?;
        let pub_key = rsa::RsaPublicKey::from(&priv_key);

        // 2. Export the public key as the server reads it, with Go's
        // x509.ParsePKIXPublicKey, which refuses a PKCS1 key.
        let pem_doc = pub_key
            .to_public_key_pem(rsa::pkcs8::LineEnding::LF)
            .map_err(|e| format!("public key PEM export failed: {e}"))?;
        let pem_b64 = BASE64.encode(pem_doc.as_bytes());

        // 3. Generate correlation_id (20 hex chars) and random secret_key
        let cid = random_hex(20);
        let sk = random_hex(20);
        Ok::<_, String>((priv_key, pem_b64, cid, sk))
    });
    let (private_key, pem_b64, correlation_id, secret_key) =
        keys.await.map_err(|error| error.to_string())??;

    // 4. Build registration URL
    let url = oast_endpoint_url(base_url, "register", &[]);

    // 5. POST registration
    let body = serde_json::json!({
        "public-key": pem_b64,
        "secret-key": secret_key,
        "correlation-id": correlation_id,
    });

    let mut req = client
        .post(&url)
        .json(&body)
        .timeout(Duration::from_secs(15));
    if !token.is_empty() {
        req = req.header("Authorization", token);
    }

    let resp = req.send().await.map_err(|error| request_failure(&error))?;
    if !resp.status().is_success() {
        return Err(format!("the server answered {}", resp.status()));
    }

    info!(correlation_id = %correlation_id, "Interactsh registration successful");

    Ok(InteractshRegistration {
        correlation_id,
        secret_key,
        private_key,
    })
}

/// Deregister from an Interactsh server.
async fn deregister_interactsh(
    base_url: &str,
    correlation_id: &str,
    secret_key: &str,
    token: &str,
    client: &reqwest::Client,
) {
    let url = oast_endpoint_url(base_url, "deregister", &[]);

    let body = serde_json::json!({
        "correlation-id": correlation_id,
        "secret-key": secret_key,
    });

    let mut req = client
        .post(&url)
        .json(&body)
        .timeout(Duration::from_secs(10));
    if !token.is_empty() {
        req = req.header("Authorization", token);
    }

    match req.send().await {
        Ok(r) if r.status().is_success() => {
            info!(correlation_id = %correlation_id, "Interactsh deregistration successful");
        }
        Ok(r) => {
            debug!(status = %r.status(), "Interactsh deregister non-200");
        }
        Err(e) => {
            debug!(error = %e, "Interactsh deregister failed");
        }
    }
}

async fn pending_interactsh_deregistration(
    store: &OastStore,
    prev_url: &Option<String>,
) -> Option<PendingInteractshDeregistration> {
    let registration = {
        let reg = store.registration.read().await;
        match &*reg {
            RegistrationState::Interactsh {
                server_url,
                correlation_id,
                secret_key,
                token,
                ..
            } => Some((
                server_url.clone(),
                correlation_id.clone(),
                secret_key.clone(),
                token.clone(),
            )),
            RegistrationState::Boast { .. } | RegistrationState::None => None,
        }
    };

    let (stored_base_url, correlation_id, secret_key, stored_token) = registration?;
    let base_url = if stored_base_url.is_empty() {
        prev_url.as_ref()?.clone()
    } else {
        stored_base_url
    };
    let token = if stored_token.is_empty() {
        store.get_config().await.token
    } else {
        stored_token
    };
    Some(PendingInteractshDeregistration {
        base_url,
        correlation_id,
        secret_key,
        token,
    })
}

fn spawn_interactsh_deregistration(
    pending: Option<PendingInteractshDeregistration>,
    client: reqwest::Client,
) {
    let Some(pending) = pending else {
        return;
    };
    tokio::spawn(async move {
        deregister_interactsh(
            &pending.base_url,
            &pending.correlation_id,
            &pending.secret_key,
            &pending.token,
            &client,
        )
        .await;
    });
}

fn spawn_interactsh_registration_cleanup(
    config: &OastConfig,
    registration: InteractshRegistration,
    client: reqwest::Client,
) {
    spawn_interactsh_deregistration(
        Some(PendingInteractshDeregistration {
            base_url: config.server_url.clone(),
            correlation_id: registration.correlation_id,
            secret_key: registration.secret_key,
            token: config.token.clone(),
        }),
        client,
    );
}

/// Poll an Interactsh server for new interactions.
async fn poll_interactsh(
    base_url: &str,
    correlation_id: &str,
    secret_key: &str,
    private_key: &rsa::RsaPrivateKey,
    token: &str,
    client: &reqwest::Client,
) -> OastPoll {
    let url = oast_endpoint_url(
        base_url,
        "poll",
        &[("id", correlation_id), ("secret", secret_key)],
    );

    let mut req = client.get(&url).timeout(Duration::from_secs(15));
    if !token.is_empty() {
        req = req.header("Authorization", token);
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            let failed = OastPoll::failed(request_failure(&e));
            // The error names the URL it was sent to, and this one carries the
            // registration's secret in its query.
            debug!(error = %e.without_url(), "Interactsh poll request failed");
            return failed;
        }
    };

    // What the server says to an id it does not have: it forgets the ones
    // nobody polls for a while, and all of them when it restarts. Any other
    // refusal, such as 401 for the token or a proxy's 404, may pass, and the
    // key that reads the callbacks of this registration must outlive it.
    if resp.status() == reqwest::StatusCode::BAD_REQUEST {
        return OastPoll {
            unregistered: true,
            ..OastPoll::default()
        };
    }
    if !resp.status().is_success() {
        debug!(status = %resp.status(), "Interactsh poll non-200");
        return OastPoll::failed(format_args!("the server answered {}", resp.status()));
    }

    let body = match read_limited_oast_poll_body(
        resp,
        "interactsh",
        MAX_INTERACTSH_POLL_BODY_BYTES,
    )
    .await
    {
        Ok(body) => body,
        Err(poll) => {
            return OastPoll {
                lost: Some(format!(
                    "An answer of the Interactsh server was over {} MB or broke off. The server does not send the callbacks in it again.",
                    MAX_INTERACTSH_POLL_BODY_BYTES / 1_048_576
                )),
                ..poll
            }
        }
    };

    #[derive(Deserialize)]
    struct InteractshPollResponse {
        data: Option<Vec<String>>,
        #[allow(dead_code)]
        extra: Option<Vec<String>>,
        aes_key: Option<String>,
    }

    let poll_resp: InteractshPollResponse = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(e) => {
            debug!(error = %e, "Interactsh poll response parse failed");
            return OastPoll::failed(NOT_A_POLL_ANSWER);
        }
    };

    let data = match poll_resp.data {
        Some(d) if !d.is_empty() => d,
        _ => return OastPoll::default(),
    };
    let unread = |count: usize| {
        (count > 0).then(|| {
            format!(
                "{count} callback{} from the Interactsh server could not be read. The server does not send them again.",
                if count == 1 { "" } else { "s" }
            )
        })
    };
    let nothing_read = || OastPoll {
        lost: unread(data.len()),
        ..OastPoll::default()
    };

    let aes_key_b64 = match poll_resp.aes_key {
        Some(k) if !k.is_empty() => k,
        _ => {
            debug!("Interactsh poll: no aes_key in response");
            return nothing_read();
        }
    };

    // Decrypt AES key: base64 decode -> RSA-OAEP-SHA256 decrypt
    let encrypted_aes_key = match BASE64.decode(&aes_key_b64) {
        Ok(b) => b,
        Err(e) => {
            debug!(error = %e, "Interactsh: failed to base64-decode aes_key");
            return nothing_read();
        }
    };

    let padding = Oaep::new::<Sha256>();
    let aes_key_bytes = match private_key.decrypt(padding, &encrypted_aes_key) {
        Ok(k) => k,
        Err(e) => {
            debug!(error = %e, "Interactsh: RSA-OAEP decrypt of aes_key failed");
            return nothing_read();
        }
    };

    let callbacks: Vec<_> = data
        .iter()
        .filter_map(|entry| decrypt_interactsh_entry(entry, &aes_key_bytes))
        .filter(callback_fields_within_oast_limits)
        .collect();

    OastPoll {
        lost: unread(data.len() - callbacks.len()),
        callbacks,
        ..OastPoll::default()
    }
}

/// Decrypts and reads one entry of a poll: base64 of a 16-byte IV and the
/// ciphertext. The key's length tells which AES the server took.
fn decrypt_interactsh_entry(entry: &str, aes_key: &[u8]) -> Option<OastCallback> {
    let encrypted = match BASE64.decode(entry) {
        Ok(b) => b,
        Err(e) => {
            debug!(error = %e, "Interactsh: failed to base64-decode data entry");
            return None;
        }
    };
    if encrypted.len() < 16 {
        debug!("Interactsh: encrypted data entry too short for IV");
        return None;
    }
    let (iv, ciphertext) = encrypted.split_at(16);
    let plaintexts = match aes_key.len() {
        16 => interactsh_plaintexts::<Aes128>(aes_key, iv, ciphertext),
        24 => interactsh_plaintexts::<Aes192>(aes_key, iv, ciphertext),
        32 => interactsh_plaintexts::<Aes256>(aes_key, iv, ciphertext),
        other => {
            debug!(key_len = other, "Interactsh: unsupported AES key length");
            return None;
        }
    }?;
    plaintexts
        .iter()
        .find_map(|plaintext| parse_interactsh_interaction(plaintext))
}

/// The text by AES-CTR, as servers encrypt since v1.3.0, and by AES-CFB, as
/// they did before. Nothing in an answer says which; the wrong one is not JSON.
fn interactsh_plaintexts<C: BlockEncrypt + KeyInit>(
    key: &[u8],
    iv: &[u8],
    ciphertext: &[u8],
) -> Option<[Vec<u8>; 2]> {
    let cipher = C::new_from_slice(key).ok()?;
    let mut counter = u128::from_be_bytes(iv.try_into().ok()?);
    let mut before = iv;
    let [mut ctr, mut cfb] = [(); 2].map(|()| Vec::with_capacity(ciphertext.len()));
    // Both XOR the text with encrypted blocks: of a counter that starts at the
    // IV, or of the ciphertext one block back.
    for chunk in ciphertext.chunks(16) {
        for (text, input) in [(&mut ctr, &counter.to_be_bytes()[..]), (&mut cfb, before)] {
            let mut block = aes::cipher::Block::<C>::clone_from_slice(input);
            cipher.encrypt_block(&mut block);
            text.extend(chunk.iter().zip(block).map(|(byte, key)| byte ^ key));
        }
        counter = counter.wrapping_add(1);
        before = chunk;
    }
    Some([ctr, cfb])
}

fn parse_interactsh_interaction(json: &[u8]) -> Option<OastCallback> {
    // Parse the interaction JSON
    #[derive(Deserialize)]
    struct Interaction {
        #[serde(default)]
        protocol: String,
        #[serde(default, alias = "unique-id")]
        unique_id: String,
        #[serde(default, alias = "full-id")]
        #[allow(dead_code)]
        full_id: String,
        #[serde(default, alias = "raw-request")]
        raw_request: String,
        #[serde(default, alias = "raw-response")]
        #[allow(dead_code)]
        raw_response: String,
        #[serde(default, alias = "remote-address")]
        remote_address: String,
        #[serde(default)]
        timestamp: String,
    }

    let mut interaction: Interaction = match serde_json::from_slice(json) {
        Ok(i) => i,
        Err(e) => {
            debug!(error = %e, "Interactsh: interaction JSON parse failed");
            return None;
        }
    };

    cut_raw_data(&mut interaction.raw_request);
    Some(OastCallback {
        id: Uuid::new_v4(),
        // The call may be hours older than this poll: Sniper was closed, or
        // another session was polled.
        received_at: DateTime::parse_from_rfc3339(&interaction.timestamp)
            .map_or_else(|_| Utc::now(), |at| at.with_timezone(&Utc)),
        protocol: interaction.protocol,
        remote_addr: interaction.remote_address,
        raw_data: interaction.raw_request,
        correlation_id: interaction.unique_id,
        delivered_once: true,
        listing: None,
    })
}

/// Build an Interactsh-style subdomain payload.
/// Format: `{correlation_id}{nonce}.{domain}` where nonce is 13 random hex chars.
fn build_interactsh_payload(correlation_id: &str, server_url: &str) -> String {
    interactsh_payload(correlation_id, &extract_domain(server_url))
}

/// A fresh payload on `domain`; its first label is the id the server files
/// the callback under.
pub(crate) fn interactsh_payload(correlation_id: &str, domain: &str) -> String {
    let nonce = random_hex(13);
    format!("{correlation_id}{nonce}.{domain}")
}

// ══════════════════════════════════════════════════════════════════════
// BOAST backend
// ══════════════════════════════════════════════════════════════════════

/// Poll a BOAST server for events, which registers the session as well: the
/// server makes an id of the secret, and files calls under it.
async fn poll_boast(store: &OastStore, config: &OastConfig, client: &reqwest::Client) -> OastPoll {
    let known = match &*store.registration.read().await {
        RegistrationState::Boast {
            server_url,
            secret,
            id,
        } if server_url == &config.server_url => Some((secret.clone(), id.clone())),
        _ => None,
    };
    let (secret, known_id) = match known {
        Some((secret, id)) => (secret, Some(id)),
        None => (BASE64.encode(rand::thread_rng().gen::<[u8; 32]>()), None),
    };

    let resp = match client
        .get(oast_endpoint_url(&config.server_url, "events", &[]))
        .header("Authorization", format!("Secret {secret}"))
        .timeout(Duration::from_secs(10))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            debug!(error = %e, "BOAST poll failed");
            return OastPoll::failed(request_failure(&e));
        }
    };

    if !resp.status().is_success() {
        debug!(status = %resp.status(), "BOAST poll non-200");
        return OastPoll::failed(format_args!("the server answered {}", resp.status()));
    }

    let body = match read_limited_oast_poll_body(resp, "boast", MAX_OAST_POLL_BODY_BYTES).await {
        Ok(body) => body,
        Err(poll) => return poll,
    };

    // The second names are of a bare list, whose `id` is the payload's.
    #[derive(Deserialize)]
    struct BoastEvent {
        #[serde(default, alias = "protocol")]
        receiver: String,
        #[serde(default, rename = "remoteAddress", alias = "remote_address")]
        remote_address: String,
        #[serde(default, alias = "data")]
        dump: String,
        #[serde(default)]
        id: String,
        #[serde(default)]
        time: String,
        #[serde(rename = "testID")]
        test_id: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum BoastAnswer {
        Test {
            id: String,
            events: Option<Vec<BoastEvent>>,
        },
        List(Vec<BoastEvent>),
    }

    let (id, events) = match serde_json::from_slice(&body) {
        Ok(BoastAnswer::Test { id, events }) => (Some(id), events.unwrap_or_default()),
        Ok(BoastAnswer::List(events)) => (known_id.clone(), events),
        Err(e) => {
            debug!(error = %e, "BOAST events parse failed");
            return OastPoll::failed(NOT_A_POLL_ANSWER);
        }
    };
    let id = id.unwrap_or_else(generate_correlation_id);
    let registered = known_id.as_ref() != Some(&id);
    if registered {
        store
            .set_registration(RegistrationState::Boast {
                server_url: config.server_url.clone(),
                secret,
                id,
            })
            .await;
    }

    let callbacks = events
        .into_iter()
        .map(|ev| {
            let (correlation_id, listing) = match ev.test_id {
                Some(test_id) => (test_id, ev.id),
                None => (ev.id, ev.time.clone()),
            };
            OastCallback {
                id: Uuid::new_v4(),
                received_at: ev.time.parse().unwrap_or_else(|_| Utc::now()),
                protocol: ev.receiver,
                remote_addr: ev.remote_address,
                raw_data: ev.dump,
                correlation_id,
                delivered_once: false,
                listing: Some(listing),
            }
        })
        .collect();
    OastPoll {
        // The server has another key now, and the old id is of no use.
        unregistered: registered && known_id.is_some(),
        registered,
        ..listed_poll(callbacks)
    }
}

// ══════════════════════════════════════════════════════════════════════
// Custom backend (original polling logic preserved)
// ══════════════════════════════════════════════════════════════════════

/// Poll a custom/generic OAST server for callbacks.
/// Supports both JSON array and `{ data: [...] }` envelope formats.
async fn poll_custom(config: &OastConfig, client: &reqwest::Client) -> OastPoll {
    if config.server_url.is_empty() {
        return OastPoll::default();
    }

    let poll_url = if config.token.is_empty() {
        oast_endpoint_url(&config.server_url, "poll", &[])
    } else {
        oast_endpoint_url(&config.server_url, "poll", &[("token", &config.token)])
    };

    let response = match client
        .get(&poll_url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            let failed = OastPoll::failed(request_failure(&e));
            // The error names the URL it was sent to, and this one carries the
            // token in its query.
            debug!(error = %e.without_url(), "OAST poll failed");
            return failed;
        }
    };

    if !response.status().is_success() {
        debug!(status = %response.status(), "OAST poll non-200");
        return OastPoll::failed(format_args!("the server answered {}", response.status()));
    }

    #[derive(Deserialize)]
    struct RawCallback {
        #[serde(default)]
        protocol: String,
        #[serde(default, alias = "remote-address", alias = "remote_address")]
        remote_addr: String,
        #[serde(default, alias = "raw-request", alias = "raw_request")]
        raw_data: String,
        #[serde(
            default,
            alias = "unique-id",
            alias = "unique_id",
            alias = "correlation_id"
        )]
        correlation_id: String,
        /// What tells the call from an equal one, of whatever type.
        #[serde(default)]
        id: Value,
        #[serde(default)]
        received_at: Value,
        #[serde(default)]
        timestamp: Value,
        #[serde(default)]
        time: Value,
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum PollResponse {
        Array(Vec<RawCallback>),
        Object {
            #[serde(default)]
            data: Vec<RawCallback>,
        },
    }

    let body = match read_limited_oast_poll_body(response, "custom", MAX_OAST_POLL_BODY_BYTES).await
    {
        Ok(body) => body,
        Err(poll) => return poll,
    };

    let raw_callbacks: Vec<RawCallback> = match serde_json::from_slice::<PollResponse>(&body) {
        Ok(PollResponse::Array(arr)) => arr,
        Ok(PollResponse::Object { data }) => data,
        Err(e) => {
            debug!(error = %e, "OAST poll response parse failed");
            return OastPoll::failed(NOT_A_POLL_ANSWER);
        }
    };

    let callbacks = raw_callbacks
        .into_iter()
        .map(|raw| {
            let given = [raw.id, raw.received_at, raw.timestamp, raw.time];
            let at = given[1..].iter().filter_map(Value::as_str);
            let at = at.filter_map(|at| at.parse().ok()).next();
            let listing = given.iter().find_map(|value| match value {
                Value::String(text) if !text.is_empty() => Some(text.clone()),
                Value::Number(number) => Some(number.to_string()),
                _ => None,
            });
            OastCallback {
                id: Uuid::new_v4(),
                received_at: at.unwrap_or_else(Utc::now),
                protocol: raw.protocol,
                remote_addr: raw.remote_addr,
                raw_data: raw.raw_data,
                correlation_id: raw.correlation_id,
                delivered_once: false,
                listing: Some(listing.unwrap_or_default()),
            }
        })
        .collect();
    listed_poll(callbacks)
}

// ══════════════════════════════════════════════════════════════════════
// Polling loop
// ══════════════════════════════════════════════════════════════════════

/// Start the OAST polling background task.
///
/// The poller tracks configuration changes and handles:
/// - Auto-registering with Interactsh when the provider is first set
/// - Deregistering from Interactsh when switching providers or disabling
/// - Dispatching polls to the correct backend
pub fn start_oast_poller(store: Arc<OastStore>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_default();

        let mut prev_provider: Option<OastProvider> = None;
        let mut prev_url: Option<String> = None;
        let mut prev_token: Option<String> = None;

        loop {
            let config = store.get_config().await;

            if !config.enabled || config.server_url.is_empty() {
                // If we were previously registered with Interactsh, deregister
                if prev_provider.as_ref() == Some(&OastProvider::Interactsh) {
                    deregister_current_interactsh(&store, &prev_url, &client).await;
                    prev_provider = None;
                    prev_url = None;
                    prev_token = None;
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }

            let interval = Duration::from_secs(config.polling_interval_secs.max(1));

            // Detect config change (provider or URL changed)
            let registration_missing = config.provider == OastProvider::Interactsh
                && !store.registration_matches_config(&config).await;
            let config_identity_changed = prev_provider.as_ref() != Some(&config.provider)
                || prev_url.as_deref() != Some(&config.server_url)
                || prev_token.as_deref() != Some(&config.token);
            let config_changed = config_identity_changed || registration_missing;

            if config_changed {
                // Deregister old Interactsh session if switching away
                if prev_provider.as_ref() == Some(&OastProvider::Interactsh)
                    && config_identity_changed
                {
                    deregister_current_interactsh(&store, &prev_url, &client).await;
                }

                // Register new Interactsh session if switching to it
                if config.provider == OastProvider::Interactsh {
                    match register_interactsh(&config.server_url, &config.token, &client).await {
                        Ok(reg) => {
                            info!(
                                correlation_id = %reg.correlation_id,
                                "Interactsh auto-registration complete"
                            );
                            store
                                .set_registration(RegistrationState::Interactsh {
                                    server_url: config.server_url.clone(),
                                    token: config.token.clone(),
                                    correlation_id: reg.correlation_id,
                                    secret_key: reg.secret_key,
                                    private_key: reg.private_key,
                                })
                                .await;
                        }
                        Err(e) => {
                            warn!(error = %e, "Interactsh auto-registration failed");
                            store.clear_registration().await;
                        }
                    }
                } else {
                    store.clear_registration().await;
                }

                prev_provider = Some(config.provider.clone());
                prev_url = Some(config.server_url.clone());
                prev_token = Some(config.token.clone());
            }

            // Dispatch poll to correct backend
            let clear_generation = store.clear_generation();
            let callbacks = match config.provider {
                OastProvider::Interactsh => {
                    poll_interactsh_from_store(&store, &config, &client).await
                }
                OastProvider::Boast => poll_boast(&store, &config, &client).await,
                OastProvider::Custom => poll_custom(&config, &client).await,
            }
            .callbacks;

            if !callbacks.is_empty() {
                info!(count = callbacks.len(), provider = %config.provider, "OAST callbacks received");
                let mut inserted = 0usize;
                for cb in callbacks {
                    if store.push_if_generation(cb, clear_generation).await {
                        inserted += 1;
                    }
                }
                if inserted == 0 {
                    debug!(provider = %config.provider, "OAST poll returned only duplicate callbacks");
                }
            }

            tokio::time::sleep(interval).await;
        }
    })
}

/// Start an OAST poller that follows the active session.
///
/// Desktop and headless modes can switch sessions while the app keeps running.
/// This poller reads the active session on each tick, syncs OAST runtime config
/// into that session's store, and persists callbacks into the same session that
/// received them.
pub fn start_oast_poller_for_state(state: Arc<AppState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run_oast_poller_for_state(state))
}

pub async fn run_oast_poller_for_state(state: Arc<AppState>) {
    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_default();

    let mut prev_session_id: Option<Uuid> = None;
    let mut prev_provider: Option<OastProvider> = None;
    let mut prev_url: Option<String> = None;
    let mut prev_token: Option<String> = None;
    let mut prev_store: Option<Arc<OastStore>> = None;
    let mut unregistered_session: Option<Uuid> = None;
    let mut lost_session: Option<Uuid> = None;

    loop {
        let session = state.session().await;
        let operation_lock = state.session_operation_lock(session.id()).await;
        let mut operation_guard = Some(operation_lock.lock().await);
        if !state.sessions.contains_session(session.id()) {
            prev_session_id = None;
            prev_provider = None;
            prev_url = None;
            prev_token = None;
            prev_store = None;
            drop(operation_guard.take());
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        let config = oast_config_from_session_runtime(&session).await;
        session.oast.update_config(config.clone()).await;

        let session_changed = prev_session_id != Some(session.id());
        let same_session_as_previous = !session_changed;

        if !config.enabled || config.server_url.is_empty() {
            // Clear and deregister any stored Interactsh registration on this
            // session even when OAST was disabled while another session was
            // active or before a restart. `prev_url` is the server of the
            // session polled last, so only that session's registration may
            // fall back on it: another session's would take its secret and
            // token to a server that is not its own.
            let fallback_url = if same_session_as_previous {
                &prev_url
            } else {
                &None
            };
            let pending_deregistration =
                pending_interactsh_deregistration(&session.oast, fallback_url).await;
            if pending_deregistration.is_some()
                || (same_session_as_previous
                    && prev_provider.as_ref() == Some(&OastProvider::Interactsh))
            {
                let _mutation_guard = session.mutation_guard().await;
                session.oast.clear_registration().await;
                if let Err(error) = state.persist_session_state_mutation_locked(&session).await {
                    warn!(?error, session_id = %session.id(), "failed to persist OAST registration clear");
                }
                spawn_interactsh_deregistration(pending_deregistration, client.clone());
            }
            prev_session_id = None;
            prev_provider = None;
            prev_url = None;
            prev_token = None;
            prev_store = None;
            drop(operation_guard.take());
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }

        let registration_missing = config.provider == OastProvider::Interactsh
            && !session.oast.registration_matches_config(&config).await;
        let config_changed = session_changed
            || prev_provider.as_ref() != Some(&config.provider)
            || prev_url.as_deref() != Some(&config.server_url)
            || prev_token.as_deref() != Some(&config.token)
            || registration_missing;
        let mut registration_failure = None;

        if config_changed {
            let registration_config_changed = prev_provider.as_ref() != Some(&config.provider)
                || prev_url.as_deref() != Some(&config.server_url)
                || prev_token.as_deref() != Some(&config.token);
            if same_session_as_previous
                && registration_config_changed
                && prev_provider.as_ref() == Some(&OastProvider::Interactsh)
            {
                if let Some(store) = prev_store.as_deref() {
                    let pending_deregistration =
                        pending_interactsh_deregistration(store, &prev_url).await;
                    let _mutation_guard = session.mutation_guard().await;
                    store.clear_registration().await;
                    spawn_interactsh_deregistration(pending_deregistration, client.clone());
                }
            }

            let mut registration_changed = false;
            if config.provider == OastProvider::Interactsh {
                let has_existing_registration =
                    session.oast.registration_matches_config(&config).await;
                if has_existing_registration && session_changed {
                    debug!(
                        session_id = %session.id(),
                        "Reusing persisted Interactsh registration"
                    );
                } else {
                    drop(operation_guard.take());
                    let registration_result =
                        register_interactsh(&config.server_url, &config.token, &client).await;
                    operation_guard = Some(operation_lock.lock().await);
                    if !state.sessions.contains_session(session.id()) {
                        if let Ok(registration) = registration_result {
                            spawn_interactsh_registration_cleanup(
                                &config,
                                registration,
                                client.clone(),
                            );
                        }
                        prev_session_id = None;
                        prev_provider = None;
                        prev_url = None;
                        prev_token = None;
                        prev_store = None;
                        drop(operation_guard.take());
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    let latest_config = oast_config_from_session_runtime(&session).await;
                    session.oast.update_config(latest_config.clone()).await;
                    if !oast_poll_target_still_current(&latest_config, &config) {
                        debug!(
                            session_id = %session.id(),
                            previous_provider = %config.provider,
                            latest_provider = %latest_config.provider,
                            "discarding stale Interactsh registration after config changed"
                        );
                        if let Ok(registration) = registration_result {
                            spawn_interactsh_registration_cleanup(
                                &config,
                                registration,
                                client.clone(),
                            );
                        }
                        drop(operation_guard.take());
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    match registration_result {
                        Ok(reg) => {
                            info!(
                                session_id = %session.id(),
                                correlation_id = %reg.correlation_id,
                                "Interactsh auto-registration complete"
                            );
                            let _mutation_guard = session.mutation_guard().await;
                            session
                                .oast
                                .set_registration(RegistrationState::Interactsh {
                                    server_url: config.server_url.clone(),
                                    token: config.token.clone(),
                                    correlation_id: reg.correlation_id,
                                    secret_key: reg.secret_key,
                                    private_key: reg.private_key,
                                })
                                .await;
                            registration_changed = true;
                        }
                        Err(error) => {
                            warn!(%error, "Interactsh auto-registration failed");
                            let _mutation_guard = session.mutation_guard().await;
                            session.oast.clear_registration().await;
                            registration_changed = true;
                            registration_failure = Some(format!(
                                "Registration failed: {}",
                                error.trim_end_matches('.')
                            ));
                        }
                    }
                }
            } else if !session.oast.registration_matches_config(&config).await {
                let _mutation_guard = session.mutation_guard().await;
                session.oast.clear_registration().await;
                registration_changed = true;
            }

            prev_session_id = Some(session.id());
            prev_provider = Some(config.provider.clone());
            prev_url = Some(config.server_url.clone());
            prev_token = Some(config.token.clone());
            prev_store = Some(session.oast.clone());

            if registration_changed {
                let _mutation_guard = session.mutation_guard().await;
                if let Err(error) = state.persist_session_state_mutation_locked(&session).await {
                    warn!(?error, session_id = %session.id(), "failed to persist OAST registration");
                }
            }
        }

        drop(operation_guard.take());
        let clear_generation = session.oast.clear_generation();
        let mut poll = match config.provider {
            OastProvider::Interactsh => {
                poll_interactsh_from_store(&session.oast, &config, &client).await
            }
            OastProvider::Boast => poll_boast(&session.oast, &config, &client).await,
            OastProvider::Custom => poll_custom(&config, &client).await,
        };
        if registration_failure.is_some() {
            poll.failed = registration_failure;
        }
        let operation_guard = operation_lock.lock().await;
        if !state.sessions.contains_session(session.id()) {
            prev_session_id = None;
            prev_provider = None;
            prev_url = None;
            prev_token = None;
            prev_store = None;
            drop(operation_guard);
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        let latest_config = oast_config_from_session_runtime(&session).await;
        session.oast.update_config(latest_config.clone()).await;
        if !oast_poll_target_still_current(&latest_config, &config) {
            debug!(
                session_id = %session.id(),
                previous_provider = %config.provider,
                latest_provider = %latest_config.provider,
                "discarding stale OAST poll result after config changed"
            );
            poll.unregistered = false;
            // No later poll brings these again.
            poll.callbacks.retain(|callback| callback.delivered_once);
            if poll.callbacks.is_empty() && poll.lost.is_none() {
                drop(operation_guard);
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        } else {
            note_poll(&session, &config, &poll).await;
        }
        let interval = Duration::from_secs(latest_config.polling_interval_secs.max(1));

        if poll.registered {
            let _mutation_guard = session.mutation_guard().await;
            if let Err(error) = state.persist_session_state_mutation_locked(&session).await {
                warn!(?error, session_id = %session.id(), "failed to persist OAST registration");
            }
        }
        // A server that refuses each new registration too gets one line, not
        // one a round.
        if poll.unregistered && unregistered_session != Some(session.id()) {
            log_unregistered(&session, "so Sniper makes a new one").await;
        }
        unregistered_session = poll.unregistered.then(|| session.id());
        // A list stays too long at each poll until one answer fits. Interactsh
        // does not send again what was lost.
        let told =
            config.provider != OastProvider::Interactsh && lost_session == Some(session.id());
        if poll.lost.is_some() || poll.failed.is_none() {
            lost_session = poll.lost.is_some().then(|| session.id());
        }
        if let Some(lost) = poll.lost.filter(|_| !told) {
            log_oast_warning(&session, "OAST callbacks lost", lost).await;
        }

        let callbacks = poll.callbacks;
        if !callbacks.is_empty() {
            info!(
                count = callbacks.len(),
                provider = %config.provider,
                session_id = %session.id(),
                "OAST callbacks received"
            );
            let mutation_guard = session.mutation_guard().await;
            if !session.oast.push_poll(callbacks, clear_generation).await {
                debug!(
                    provider = %config.provider,
                    session_id = %session.id(),
                    "OAST poll returned only duplicate callbacks"
                );
                drop(mutation_guard);
                drop(operation_guard);
                tokio::time::sleep(interval).await;
                continue;
            }
            if let Err(error) = state.persist_session_state_mutation_locked(&session).await {
                warn!(?error, session_id = %session.id(), "failed to persist OAST callbacks");
            }
        }

        drop(operation_guard);
        tokio::time::sleep(interval).await;
    }
}

async fn log_unregistered(session: &Arc<SessionContext>, then: &str) {
    let message = format!(
        "The OAST server no longer has this session's registration, {then}. Payloads generated before bring no more callbacks; generate them again."
    );
    log_oast_warning(session, "OAST registration lost", message).await;
}

/// Keeps how a poll ended for the status, and says in the event log when
/// polling begins to fail and when it works again, not at each poll.
async fn note_poll(session: &Arc<SessionContext>, config: &OastConfig, poll: &OastPoll) {
    // `log_unregistered` says this one, and the next round registers again.
    if poll.unregistered {
        return;
    }
    // "OAST callbacks lost" says why, and more.
    let said = poll.failed.is_some() && poll.lost.is_some();
    if !session.oast.note_outcome(config, poll.failed.clone()).await || said {
        return;
    }
    let (level, title, message) = match &poll.failed {
        Some(failed) => (
            EventLevel::Warn,
            "OAST polling failed",
            format!("{failed}. Callbacks are not listed until it works again."),
        ),
        None => (
            EventLevel::Info,
            "OAST polling works again",
            "The OAST server answers.".to_string(),
        ),
    };
    log_oast(session, level, title, message).await;
}

async fn log_oast_warning(session: &Arc<SessionContext>, title: &str, message: String) {
    log_oast(session, EventLevel::Warn, title, message).await;
}

async fn log_oast(session: &Arc<SessionContext>, level: EventLevel, title: &str, message: String) {
    session
        .event_log
        .push_about(level, "oast", title, message, "oast")
        .await;
    session.schedule_state_persist();
}

async fn oast_config_from_session_runtime(session: &SessionContext) -> OastConfig {
    let runtime = session.runtime.snapshot().await;
    OastConfig {
        enabled: runtime.oast_enabled,
        server_url: runtime.oast_server_url.clone(),
        token: runtime.oast_token.clone(),
        polling_interval_secs: runtime.oast_polling_interval_secs,
        provider: runtime.oast_provider.clone(),
    }
}

fn oast_poll_target_still_current(latest: &OastConfig, polled: &OastConfig) -> bool {
    latest.enabled
        && !latest.server_url.is_empty()
        && latest.provider == polled.provider
        && latest.server_url == polled.server_url
        && latest.token == polled.token
}

/// Polls a session's own Interactsh registration once and files what came
/// in its store. The shared poller polls only the active session; a Template
/// Scan still waiting on callbacks in another one calls this itself.
pub(crate) async fn poll_session_interactsh(
    session: &Arc<SessionContext>,
    client: &reqwest::Client,
) {
    let config = session.oast.get_config().await;
    if !config.enabled
        || config.provider != OastProvider::Interactsh
        || !session.oast.registration_matches_config(&config).await
    {
        return;
    }
    let generation = session.oast.clear_generation();
    let poll = poll_interactsh_from_store(&session.oast, &config, client).await;
    note_poll(session, &config, &poll).await;
    if poll.unregistered {
        let then = "and gets a new one when the proxy records into it again";
        log_unregistered(session, then).await;
    }
    if let Some(lost) = poll.lost {
        log_oast_warning(session, "OAST callbacks lost", lost).await;
    }
    let callbacks = poll.callbacks;
    if callbacks.is_empty() {
        return;
    }
    let _mutation_guard = session.mutation_guard().await;
    if session.oast.push_poll(callbacks, generation).await {
        session.schedule_state_persist();
    }
}

#[cfg(test)]
impl OastStore {
    /// Answers as a store registered with an Interactsh server would.
    pub(crate) async fn pretend_interactsh(&self, server_url: &str, correlation_id: &str) {
        self.update_config(OastConfig {
            enabled: true,
            server_url: server_url.to_string(),
            token: String::new(),
            polling_interval_secs: 1,
            provider: OastProvider::Interactsh,
        })
        .await;
        self.set_registration(RegistrationState::Interactsh {
            server_url: server_url.to_string(),
            token: String::new(),
            correlation_id: correlation_id.to_string(),
            secret_key: "secret".to_string(),
            private_key: rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 1024).unwrap(),
        })
        .await;
    }
}

/// Poll Interactsh using the registration state stored in OastStore,
/// which goes when the server no longer has it.
async fn poll_interactsh_from_store(
    store: &OastStore,
    config: &OastConfig,
    client: &reqwest::Client,
) -> OastPoll {
    // Snapshot matching registration state and release the read lock before the
    // network request so concurrent config updates cannot block for 15s.
    let snapshot = {
        let reg = store.registration.read().await;
        match &*reg {
            RegistrationState::Interactsh {
                server_url,
                token,
                correlation_id,
                secret_key,
                private_key,
            } if server_url == &config.server_url && token == &config.token => Some((
                correlation_id.clone(),
                secret_key.clone(),
                private_key.clone(),
            )),
            RegistrationState::Interactsh { .. } => {
                debug!("Interactsh registration does not match current OAST server/token, skipping poll");
                None
            }
            RegistrationState::Boast { .. } | RegistrationState::None => {
                debug!("Interactsh provider selected but not registered, skipping poll");
                None
            }
        }
    };
    let Some((correlation_id, secret_key, private_key)) = snapshot else {
        return OastPoll::failed("this session is not registered with the server");
    };
    let mut poll = poll_interactsh(
        &config.server_url,
        &correlation_id,
        &secret_key,
        &private_key,
        &config.token,
        client,
    )
    .await;
    if poll.unregistered {
        poll.unregistered = store.forget_registration(&correlation_id).await;
    }
    poll
}

/// Deregister the current Interactsh session (if any) from the store.
async fn deregister_current_interactsh(
    store: &OastStore,
    prev_url: &Option<String>,
    client: &reqwest::Client,
) {
    let registration = {
        let reg = store.registration.read().await;
        match &*reg {
            RegistrationState::Interactsh {
                correlation_id,
                secret_key,
                token,
                ..
            } => Some((correlation_id.clone(), secret_key.clone(), token.clone())),
            RegistrationState::Boast { .. } | RegistrationState::None => None,
        }
    };

    if let (Some(url), Some((correlation_id, secret_key, stored_token))) =
        (prev_url.as_ref(), registration)
    {
        let token = if stored_token.is_empty() {
            store.get_config().await.token
        } else {
            stored_token
        };
        deregister_interactsh(url, &correlation_id, &secret_key, &token, client).await;
    }
    store.clear_registration().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::AppConfig, runtime::RuntimeSettingsUpdate};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn interactsh_config(token: &str) -> OastConfig {
        OastConfig {
            enabled: true,
            server_url: "https://interact.example.test".to_string(),
            token: token.to_string(),
            polling_interval_secs: 1,
            provider: OastProvider::Interactsh,
        }
    }

    fn callback(protocol: &str) -> OastCallback {
        OastCallback {
            id: Uuid::new_v4(),
            received_at: Utc::now(),
            protocol: protocol.to_string(),
            remote_addr: "127.0.0.1:1".to_string(),
            raw_data: String::new(),
            correlation_id: protocol.to_string(),
            delivered_once: false,
            listing: None,
        }
    }

    async fn serve_single_oast_response(response: String) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = [0_u8; 1024];
            let _ = socket.read(&mut buffer).await;
            let _ = socket.write_all(response.as_bytes()).await;
        });
        format!("http://{addr}")
    }

    /// An Interactsh server on loopback. `answer` gives the status line and
    /// the body for a request.
    async fn serve_interactsh(
        answer: impl Fn(&str) -> (&'static str, String) + Send + 'static,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut request = String::new();
                let mut buffer = [0_u8; 8192];
                // A request with a body is JSON, whose end is its brace.
                while !(request.contains("\r\n\r\n")
                    && (request.starts_with("GET ") || request.ends_with('}')))
                {
                    match socket.read(&mut buffer).await {
                        Ok(read) if read > 0 => {
                            request.push_str(&String::from_utf8_lossy(&buffer[..read]))
                        }
                        _ => break,
                    }
                }
                let (status, body) = answer(&request);
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(body.as_bytes()).await;
            }
        });
        (format!("http://{addr}"), server)
    }

    /// A state whose session uses the Interactsh server at `server_url` and
    /// has the registration `cid-old` with it.
    async fn state_with_interactsh(server_url: &str) -> (Arc<AppState>, rsa::RsaPrivateKey) {
        let state = Arc::new(
            AppState::new(AppConfig {
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 10_000,
                max_transaction_entries: 100,
                body_preview_bytes: 4096,
                data_dir: std::env::temp_dir()
                    .join(format!("sniper-test-oast-interactsh-{}", Uuid::new_v4())),
            })
            .unwrap(),
        );
        let session = state.session().await;
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                oast_enabled: Some(true),
                oast_server_url: Some(server_url.to_string()),
                oast_provider: Some(OastProvider::Interactsh),
                oast_polling_interval_secs: Some(1),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        session
            .oast
            .update_config(oast_config_from_session_runtime(&session).await)
            .await;
        let private_key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 1024).unwrap();
        session
            .oast
            .set_registration(RegistrationState::Interactsh {
                server_url: server_url.to_string(),
                token: String::new(),
                correlation_id: "cid-old".to_string(),
                secret_key: "secret".to_string(),
                private_key: private_key.clone(),
            })
            .await;
        (state, private_key)
    }

    /// What an Interactsh server answers a poll with: each interaction
    /// encrypted with an AES key that only the registration's key opens.
    fn interactsh_answer(
        private_key: &rsa::RsaPrivateKey,
        interactions: &[serde_json::Value],
    ) -> serde_json::Value {
        use aes::cipher::{AsyncStreamCipher, KeyIvInit};

        let aes_key = [0x44_u8; 32];
        let iv = [0x11_u8; 16];
        let data: Vec<String> = interactions
            .iter()
            .map(|interaction| {
                let mut text = interaction.to_string().into_bytes();
                cfb_mode::Encryptor::<Aes256>::new_from_slices(&aes_key, &iv)
                    .unwrap()
                    .encrypt(&mut text);
                BASE64.encode([iv.to_vec(), text].concat())
            })
            .collect();
        let sealed = rsa::RsaPublicKey::from(private_key)
            .encrypt(&mut rand::thread_rng(), Oaep::new::<Sha256>(), &aes_key)
            .unwrap();
        serde_json::json!({ "data": data, "extra": null, "aes_key": BASE64.encode(sealed) })
    }

    fn interaction(raw_request: &str, timestamp: &str) -> serde_json::Value {
        serde_json::json!({
            "protocol": "http",
            "unique-id": "cid-oldnonce",
            "full-id": "cid-oldnonce.oast.example.com",
            "raw-request": raw_request,
            "remote-address": "127.0.0.1",
            "timestamp": timestamp,
        })
    }

    async fn oast_events(session: &SessionContext) -> Vec<String> {
        let events = session.event_log.list(None).await;
        events
            .into_iter()
            .filter(|event| event.source == "oast")
            .map(|event| format!("{}: {}", event.title, event.message))
            .collect()
    }

    #[tokio::test]
    async fn only_a_refusal_of_the_registration_itself_drops_it() {
        for (status, kept) in [
            ("200 OK", true),
            ("400 Bad Request", false),
            ("401 Unauthorized", true),
            ("403 Forbidden", true),
            ("404 Not Found", true),
            ("429 Too Many Requests", true),
            ("500 Internal Server Error", true),
            ("502 Bad Gateway", true),
        ] {
            let (url, server) =
                serve_interactsh(move |_| (status, r#"{"data":null}"#.to_string())).await;
            let store = OastStore::new(16);
            store.pretend_interactsh(&url, "cid").await;
            let config = store.get_config().await;

            let _ = poll_interactsh_from_store(&store, &config, &reqwest::Client::new()).await;

            assert_eq!(
                store.get_registration_info().await.is_some(),
                kept,
                "after a poll answered {status}"
            );
            server.abort();
        }
    }

    /// The server's own reading of what a client sends: it parses the key with
    /// Go's `x509.ParsePKIXPublicKey` and compares the header with its token.
    #[tokio::test]
    async fn a_real_interactsh_server_takes_the_registration_and_its_token() {
        use rsa::pkcs8::DecodePublicKey;

        let (url, server) = serve_interactsh(|request| {
            let (head, body) = request.split_once("\r\n\r\n").unwrap();
            if !head
                .to_ascii_lowercase()
                .contains("authorization: token\r\n")
            {
                return ("401 Unauthorized", "{}".to_string());
            }
            if !request.starts_with("POST /register ") {
                return ("200 OK", r#"{"data":null}"#.to_string());
            }
            let body: serde_json::Value = serde_json::from_str(body).unwrap();
            let pem = BASE64.decode(body["public-key"].as_str().unwrap()).unwrap();
            match rsa::RsaPublicKey::from_public_key_pem(std::str::from_utf8(&pem).unwrap()) {
                Ok(_) => ("200 OK", "{}".to_string()),
                Err(error) => ("400 Bad Request", error.to_string()),
            }
        })
        .await;

        let client = reqwest::Client::new();
        let registration = register_interactsh(&url, "token", &client).await;
        assert!(registration.is_ok(), "{:?}", registration.err());
        server.abort();
    }

    #[tokio::test]
    async fn state_poller_registers_again_once_the_server_forgot_the_registration() {
        let (url, server) = serve_interactsh(|request| {
            if request.starts_with("GET /poll?id=cid-old&") {
                (
                    "400 Bad Request",
                    r#"{"error":"could not get interactions: could not get correlation-id from cache"}"#
                        .to_string(),
                )
            } else {
                ("200 OK", r#"{"data":null}"#.to_string())
            }
        })
        .await;
        let (state, _) = state_with_interactsh(&url).await;
        let session = state.session().await;
        let poller = start_oast_poller_for_state(state.clone());

        tokio::time::timeout(Duration::from_secs(45), async {
            loop {
                let registration = session.oast.get_registration_info().await;
                if registration.is_some_and(|(id, _)| id != "cid-old") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("a session whose registration the server forgot should register again");

        let events = oast_events(&session).await;
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(events[0].contains("Payloads"), "{events:?}");
        poller.abort();
        server.abort();
        let _ = std::fs::remove_dir_all(&state.config.data_dir);
    }

    #[tokio::test]
    async fn state_poller_keeps_its_pace_when_the_server_refuses_every_poll() {
        let registered = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = registered.clone();
        let (url, server) = serve_interactsh(move |request| {
            if request.starts_with("POST /register ") {
                seen.lock().unwrap().push(std::time::Instant::now());
                ("200 OK", "{}".to_string())
            } else {
                ("400 Bad Request", "{}".to_string())
            }
        })
        .await;
        let (state, _) = state_with_interactsh(&url).await;
        let session = state.session().await;
        let poller = start_oast_poller_for_state(state.clone());

        tokio::time::timeout(Duration::from_secs(90), async {
            while registered.lock().unwrap().len() < 3 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("a refused registration should be tried again");

        for pair in registered.lock().unwrap().windows(2) {
            let between = pair[1] - pair[0];
            assert!(between >= Duration::from_millis(900), "{between:?}");
        }
        let events = oast_events(&session).await;
        assert_eq!(events.len(), 1, "one line, not one a round: {events:?}");
        poller.abort();
        server.abort();
        let _ = std::fs::remove_dir_all(&state.config.data_dir);
    }

    /// A state that polls a server which gives `answer`, and how many requests
    /// have reached the server.
    async fn polled_by_state(
        provider: OastProvider,
        answer: impl Fn(&str) -> (&'static str, String) + Send + 'static,
    ) -> (
        Arc<AppState>,
        Arc<std::sync::atomic::AtomicUsize>,
        [tokio::task::JoinHandle<()>; 2],
    ) {
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = polls.clone();
        let (url, server) = serve_interactsh(move |request| {
            seen.fetch_add(1, Ordering::SeqCst);
            answer(request)
        })
        .await;
        let (state, _) = state_with_interactsh(&url).await;
        let session = state.session().await;
        session.oast.clear_registration().await;
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                oast_token: (provider == OastProvider::Custom).then(|| "hidden".to_string()),
                oast_provider: Some(provider),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        let poller = start_oast_poller_for_state(state.clone());
        (state, polls, [server, poller])
    }

    /// What `held` holds, at each request.
    fn answers(
        held: &Arc<std::sync::Mutex<(&'static str, String)>>,
    ) -> impl Fn(&str) -> (&'static str, String) + Send + 'static {
        let held = held.clone();
        move |_| held.lock().unwrap().clone()
    }

    /// Waits for `more` polls that began after this call to be done with.
    async fn wait_for_polls(polls: &std::sync::atomic::AtomicUsize, more: usize) {
        // The one after the last has begun once the last is done with.
        let until = polls.load(Ordering::SeqCst) + more + 1;
        tokio::time::timeout(Duration::from_secs(60), async {
            while polls.load(Ordering::SeqCst) < until {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the server should be polled");
    }

    // A tester read the silence of a poll that failed as "the target made no
    // call".
    #[tokio::test]
    async fn a_poll_that_fails_is_told_once_and_so_is_the_one_that_works_again() {
        let answer = Arc::new(std::sync::Mutex::new((
            "401 Unauthorized",
            r#"{"error":"hidden in a body"}"#.to_string(),
        )));
        let (state, polls, tasks) = polled_by_state(OastProvider::Custom, answers(&answer)).await;
        let session = state.session().await;

        wait_for_polls(&polls, 2).await;
        let events = oast_events(&session).await;
        assert_eq!(events.len(), 1, "one line, not one a poll: {events:?}");
        assert!(events[0].contains("401 Unauthorized"), "{events:?}");
        assert!(!events[0].contains("hidden"), "{events:?}");
        assert_eq!(
            session.oast.last_failure().await.as_deref(),
            Some("Polling failed: the server answered 401 Unauthorized")
        );

        *answer.lock().unwrap() = ("200 OK", "[]".to_string());
        wait_for_polls(&polls, 2).await;
        assert_eq!(session.oast.last_failure().await, None);
        let events = oast_events(&session).await;
        assert_eq!(events.len(), 2, "{events:?}");
        assert!(events[0].contains("works again"), "{events:?}");

        for task in tasks {
            task.abort();
        }
        let _ = std::fs::remove_dir_all(&state.config.data_dir);
    }

    #[tokio::test]
    async fn a_registration_that_fails_is_told_without_what_the_server_said() {
        let answer = Arc::new(std::sync::Mutex::new((
            "500 Internal Server Error",
            "hidden in a body".to_string(),
        )));
        let (state, polls, tasks) =
            polled_by_state(OastProvider::Interactsh, answers(&answer)).await;
        let session = state.session().await;

        wait_for_polls(&polls, 2).await;
        let events = oast_events(&session).await;
        assert_eq!(events.len(), 1, "one line, not one a round: {events:?}");
        assert!(events[0].contains("Registration failed"), "{events:?}");
        assert!(events[0].contains("500 Internal"), "{events:?}");
        assert!(!events[0].contains("hidden"), "{events:?}");
        assert_eq!(
            session.oast.last_failure().await.as_deref(),
            Some("Registration failed: the server answered 500 Internal Server Error")
        );

        for task in tasks {
            task.abort();
        }
        let _ = std::fs::remove_dir_all(&state.config.data_dir);
    }

    /// A session polled at a server that hands over what `next` holds.
    async fn polled_interactsh() -> (
        Arc<AppState>,
        Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let next = Arc::new(std::sync::Mutex::new(Vec::new()));
        let key = Arc::new(std::sync::OnceLock::new());
        let (handed, opened) = (next.clone(), key.clone());
        let (url, server) = serve_interactsh(move |_| {
            let interactions = std::mem::take(&mut *handed.lock().unwrap());
            let answer = interactsh_answer(opened.get().unwrap(), &interactions);
            ("200 OK", answer.to_string())
        })
        .await;
        let (state, private_key) = state_with_interactsh(&url).await;
        key.set(private_key).unwrap();
        (state, next, server)
    }

    #[tokio::test]
    async fn an_interactsh_callback_that_looks_like_an_earlier_one_is_a_second_call() {
        let (state, next, server) = polled_interactsh().await;
        let session = state.session().await;
        let client = reqwest::Client::new();
        let request = "GET /x HTTP/1.1\r\nHost: cid-oldnonce.oast.example.com\r\n\r\n";

        for (second, listed) in [(1, 1), (2, 2)] {
            let at = format!("2026-01-02T03:04:0{second}.5Z");
            next.lock().unwrap().push(interaction(request, &at));
            poll_session_interactsh(&session, &client).await;
            assert_eq!(session.oast.count().await, listed, "after call {second}");
        }
        let restored = OastStore::new(16);
        restored.restore(session.oast.snapshot().await).await;
        assert_eq!(restored.count().await, 2, "after a restart");

        session.oast.clear().await;
        next.lock()
            .unwrap()
            .push(interaction(request, "2026-01-02T03:04:07Z"));
        poll_session_interactsh(&session, &client).await;
        assert_eq!(session.oast.count().await, 1, "after Clear");

        server.abort();
        let _ = std::fs::remove_dir_all(&state.config.data_dir);
    }

    #[tokio::test]
    async fn an_interactsh_callback_has_the_time_of_the_call_not_of_the_poll() {
        let (state, next, server) = polled_interactsh().await;
        let session = state.session().await;
        let before = Utc::now();
        next.lock().unwrap().extend([
            interaction("GET /1 HTTP/1.1", "2026-01-02T03:04:05.123456789Z"),
            interaction("GET /2 HTTP/1.1", "2026-01-02T03:04:05+09:00"),
            interaction("GET /3 HTTP/1.1", "yesterday"),
        ]);

        poll_session_interactsh(&session, &reqwest::Client::new()).await;

        let received: Vec<_> = session.oast.list(None).await;
        assert_eq!(received.len(), 3);
        assert!(received[0].received_at >= before, "{:?}", received[0]);
        assert_eq!(
            received[1].received_at.to_rfc3339(),
            "2026-01-01T18:04:05+00:00"
        );
        assert_eq!(
            received[2].received_at.to_rfc3339(),
            "2026-01-02T03:04:05.123456789+00:00"
        );

        server.abort();
        let _ = std::fs::remove_dir_all(&state.config.data_dir);
    }

    #[tokio::test]
    async fn an_interactsh_callback_that_is_too_long_is_cut_and_kept() {
        let (state, next, server) = polled_interactsh().await;
        let session = state.session().await;
        // An odd number of bytes before two-byte letters, so that a cut by
        // bytes alone would fall inside one.
        let posted = format!("P{}", "é".repeat(MAX_OAST_CALLBACK_FIELD_BYTES));
        next.lock()
            .unwrap()
            .push(interaction(&posted, "2026-01-02T03:04:05Z"));

        poll_session_interactsh(&session, &reqwest::Client::new()).await;

        let restored = OastStore::new(16);
        restored.restore(session.oast.snapshot().await).await;
        let kept = restored.snapshot().await;
        assert_eq!(kept.len(), 1);
        let raw_data = &kept[0].raw_data;
        assert!(raw_data.starts_with("Pééé"));
        assert!(raw_data.len() > MAX_OAST_CALLBACK_FIELD_BYTES - 100);
        assert!(raw_data.ends_with(&format!("\n[Cut. {} bytes in all]", posted.len())));
        assert_eq!(oast_events(&session).await, Vec::<String>::new());

        server.abort();
        let _ = std::fs::remove_dir_all(&state.config.data_dir);
    }

    #[tokio::test]
    async fn an_interactsh_answer_with_many_callbacks_is_kept_whole() {
        let (state, next, server) = polled_interactsh().await;
        let session = state.session().await;
        next.lock().unwrap().extend((0..5_000).map(|number| {
            interaction(
                &format!("GET /{number} HTTP/1.1\r\nX-Pad: {}", "x".repeat(200)),
                "2026-01-02T03:04:05Z",
            )
        }));

        poll_session_interactsh(&session, &reqwest::Client::new()).await;

        assert_eq!(session.oast.count().await, 5_000);

        server.abort();
        let _ = std::fs::remove_dir_all(&state.config.data_dir);
    }

    #[tokio::test]
    async fn interactsh_callbacks_that_are_lost_are_counted_in_the_event_log() {
        let (url, server) = serve_interactsh(|_| {
            let key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 1024).unwrap();
            let secret = interaction("Cookie: hidden", "2026-01-02T03:04:05Z");
            let answer = interactsh_answer(&key, &[secret.clone(), secret]);
            ("200 OK", answer.to_string())
        })
        .await;
        let (state, _) = state_with_interactsh(&url).await;
        let session = state.session().await;
        poll_session_interactsh(&session, &reqwest::Client::new()).await;
        server.abort();

        let events = oast_events(&session).await;
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(events[0].contains("2 callbacks"), "{events:?}");
        assert!(!events[0].contains("hidden"), "{events:?}");
        let _ = std::fs::remove_dir_all(&state.config.data_dir);

        let url = serve_single_oast_response(format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{{",
            1_u64 << 40
        ))
        .await;
        let (state, _) = state_with_interactsh(&url).await;
        let session = state.session().await;
        poll_session_interactsh(&session, &reqwest::Client::new()).await;

        let events = oast_events(&session).await;
        assert_eq!(events.len(), 1, "{events:?}");
        let _ = std::fs::remove_dir_all(&state.config.data_dir);
    }

    #[test]
    fn oast_endpoint_url_encodes_query_values() {
        let url = oast_endpoint_url(
            "https://oast.example.test/",
            "/poll",
            &[("token", "a b&c=d")],
        );

        assert_eq!(url, "https://oast.example.test/poll?token=a+b%26c%3Dd");
    }

    #[test]
    fn interactsh_endpoint_urls_do_not_include_token_query() {
        assert_eq!(
            oast_endpoint_url("https://interact.example.test", "register", &[]),
            "https://interact.example.test/register"
        );
        assert!(
            !oast_endpoint_url("https://interact.example.test", "deregister", &[])
                .contains("token=")
        );
    }

    #[test]
    fn oast_payload_builder_uses_url_host_for_dns_payloads() {
        let payload =
            build_oast_payload_checked("https://oast.example.test:8443/", "abc123").unwrap();

        assert_eq!(payload, "abc123.oast.example.test");
    }

    #[test]
    fn oast_payload_builder_rejects_url_paths_queries_and_fragments() {
        assert!(build_oast_payload_checked("https://oast.example.test/api", "abc123").is_err());
        assert!(build_oast_payload_checked("https://oast.example.test?x=1", "abc123").is_err());
        assert!(build_oast_payload_checked("https://oast.example.test/#frag", "abc123").is_err());
    }

    #[test]
    fn oast_payload_builder_preserves_legacy_bare_host_payloads() {
        let payload = build_oast_payload_checked("oast.example.test", "abc123").unwrap();

        assert_eq!(payload, "oast.example.test/abc123");
    }

    // It sent no secret, read a bare list alone, and made ids the server did
    // not know, so that no callback of a BOAST server ever showed.
    #[tokio::test]
    async fn boast_registers_with_a_secret_and_lists_what_comes_under_its_id() {
        const ID: &str = "4aq3bdmxcy5kzrwhp7fgnutj2e";
        let secrets = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let id = Arc::new(std::sync::Mutex::new(ID));
        let (seen, given) = (secrets.clone(), id.clone());
        let answer = move |request: &str| {
            let secret = request.lines().find_map(|line| {
                let (name, value) = line.split_once(": ")?;
                name.eq_ignore_ascii_case("authorization")
                    .then(|| value.strip_prefix("Secret "))?
            });
            let known = secret.filter(|secret| BASE64.decode(secret).is_ok_and(|s| s.len() == 32));
            let (Some(secret), true) = (known, request.starts_with("GET /events ")) else {
                return ("401 Unauthorized", r#"{"status":"Unauthorized"}"#.into());
            };
            seen.lock().unwrap().push(secret.to_string());
            let id = *given.lock().unwrap();
            let event = |number: usize, second: usize| {
                serde_json::json!({
                    "id": format!("event{number}"),
                    "time": format!("2026-01-02T03:04:0{second}.123456789Z"),
                    "testID": id,
                    "receiver": "DNS",
                    "remoteAddress": "192.0.2.10:53",
                    "dump": "same query",
                    "queryType": "A",
                })
            };
            let events = [event(2, 6), event(1, 5)];
            let answer = serde_json::json!({ "id": id, "canary": "c", "events": events });
            ("200 OK", answer.to_string())
        };
        let (state, polls, tasks) = polled_by_state(OastProvider::Boast, answer).await;
        let session = state.session().await;

        wait_for_polls(&polls, 2).await;
        let rows = session.oast.snapshot().await;
        assert_eq!(rows.len(), 2, "two calls, listed at each poll");
        assert_eq!(rows[0].protocol, "DNS");
        assert_eq!(rows[0].remote_addr, "192.0.2.10:53");
        assert_eq!(rows[0].raw_data, "same query");
        assert_eq!(rows[0].correlation_id, ID);
        assert!(rows[0]
            .received_at
            .to_rfc3339()
            .starts_with("2026-01-02T03:04:06"));
        let payload = generate_payload(&session.oast).await;
        assert_eq!(payload, Some((ID.to_string(), format!("{ID}.127.0.0.1"))));
        assert_eq!(session.oast.last_failure().await, None);
        assert_eq!(oast_events(&session).await, Vec::<String>::new());

        // The id goes with the secret, so a restart takes the saved one.
        let [server, poller] = tasks;
        poller.abort();
        let saved = state.sessions.load_context(session.id()).unwrap();
        let saved = saved.oast.snapshot_registration().await.unwrap();
        let poller = start_oast_poller_for_state(state.clone());
        wait_for_polls(&polls, 1).await;
        let mut sent = secrets.lock().unwrap().clone();
        sent.dedup();
        assert_eq!(sent, [saved.secret_key]);

        // A server with another key gives another id for the same secret.
        *id.lock().unwrap() = "other";
        wait_for_polls(&polls, 2).await;
        let payload = generate_payload(&session.oast).await.unwrap().1;
        assert_eq!(payload, "other.127.0.0.1");
        let events = oast_events(&session).await;
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(events[0].contains("OAST registration lost"), "{events:?}");

        server.abort();
        poller.abort();
        let _ = std::fs::remove_dir_all(&state.config.data_dir);
    }

    // What Sniper read before; such a server takes any id.
    #[tokio::test]
    async fn boast_reads_a_bare_list_too() {
        let list =
            r#"[{"id":"abc","protocol":"http","remoteAddress":"127.0.0.1:9","data":"GET /"}]"#;
        let (url, server) = serve_interactsh(move |_| ("200 OK", list.to_string())).await;
        let config = OastConfig {
            provider: OastProvider::Boast,
            ..custom_config(url)
        };
        let store = OastStore::new_with_config(16, config.clone());

        assert_eq!(generate_payload(&store).await, None, "not registered yet");
        for _ in 0..2 {
            let poll = poll_boast(&store, &config, &reqwest::Client::new()).await;
            assert_eq!(poll.failed, None);
            store.push_poll(poll.callbacks, 0).await;
        }
        server.abort();

        let rows = store.snapshot().await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].correlation_id, "abc");
        assert_eq!(rows[0].raw_data, "GET /");
        assert!(generate_payload(&store).await.is_some());
    }

    #[tokio::test]
    async fn boast_poll_rejects_oversized_content_length() {
        let base = serve_single_oast_response(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n[]",
            MAX_OAST_POLL_BODY_BYTES + 1
        ))
        .await;

        let config = custom_config(base);
        let poll = poll_boast(&OastStore::new(1), &config, &reqwest::Client::new()).await;

        assert!(poll.callbacks.is_empty());
        assert!(poll.lost.is_some());
    }

    fn custom_config(server_url: String) -> OastConfig {
        OastConfig {
            enabled: true,
            server_url,
            token: String::new(),
            polling_interval_secs: 1,
            provider: OastProvider::Custom,
        }
    }

    /// Files what a Custom server that answers with `list` gives, as the poller
    /// does.
    async fn poll_custom_into(store: &OastStore, list: serde_json::Value) {
        let body = list.to_string();
        let (url, server) = serve_interactsh(move |_| ("200 OK", body.clone())).await;
        let config = custom_config(url);
        let generation = store.clear_generation();
        let poll = poll_custom(&config, &reqwest::Client::new()).await;
        server.abort();
        store.push_poll(poll.callbacks, generation).await;
    }

    /// One DNS call as a Custom server gives it, with what `more` adds.
    fn listed(more: serde_json::Value) -> serde_json::Value {
        let mut entry = serde_json::json!({
            "protocol": "dns",
            "remote_address": "127.0.0.1:53",
            "correlation_id": "abc",
        });
        let more = more.as_object().unwrap().clone();
        entry.as_object_mut().unwrap().extend(more);
        entry
    }

    #[tokio::test]
    async fn a_call_made_twice_is_two_rows_when_the_server_lists_it_twice() {
        let store = OastStore::new(16);
        let same = || listed(serde_json::json!({}));

        poll_custom_into(&store, serde_json::json!([same()])).await;
        poll_custom_into(&store, serde_json::json!([same()])).await;
        assert_eq!(store.count().await, 1, "the entry is only listed again");
        for _ in 0..2 {
            poll_custom_into(&store, serde_json::json!([same(), same()])).await;
            assert_eq!(store.count().await, 2);
        }

        store.clear().await;
        poll_custom_into(&store, serde_json::json!([same(), same()])).await;
        assert_eq!(store.count().await, 0, "these two were cleared");
        poll_custom_into(&store, serde_json::json!([same(), same(), same()])).await;
        assert_eq!(store.count().await, 1, "the third is a call made since");
    }

    // A server that gives only what is new, or drops what is old, never lists
    // two equal entries at once.
    #[tokio::test]
    async fn an_id_or_a_time_of_the_server_tells_a_call_from_an_equal_one() {
        for (name, first, second) in [
            ("id", "one", "two"),
            ("id", "7", "8"),
            ("timestamp", "2026-01-02T03:04:05Z", "2026-01-02T03:04:06Z"),
            (
                "received_at",
                "2026-01-02T03:04:05Z",
                "2026-01-02T03:04:06Z",
            ),
            ("time", "2026-01-02T03:04:05Z", "2026-01-02T03:04:06Z"),
        ] {
            let store = OastStore::new(16);
            let call = |value: &str| {
                let value = value
                    .parse::<u64>()
                    .map_or_else(|_| serde_json::json!(value), |number| number.into());
                listed(serde_json::json!({ name: value }))
            };

            poll_custom_into(&store, serde_json::json!([call(first)])).await;
            poll_custom_into(&store, serde_json::json!([call(first)])).await;
            assert_eq!(store.count().await, 1, "{name}: only listed again");
            store.clear().await;
            poll_custom_into(&store, serde_json::json!([call(first)])).await;
            assert_eq!(store.count().await, 0, "{name}: this one was cleared");
            poll_custom_into(&store, serde_json::json!([call(second)])).await;
            assert_eq!(store.count().await, 1, "{name}: a call made since");

            if name != "id" {
                let at: DateTime<Utc> = second.parse().unwrap();
                assert_eq!(store.snapshot().await[0].received_at, at, "{name}");
            }
        }
    }

    // It kept no id and no count, and dropped what looked the same.
    #[tokio::test]
    async fn callbacks_saved_by_an_older_version_do_not_come_back() {
        let entry = |protocol: &str, id: &str| {
            listed(serde_json::json!({ "protocol": protocol, "id": id }))
        };
        let old = serde_json::json!({
            "id": Uuid::new_v4(),
            "received_at": Utc::now(),
            "protocol": "dns",
            "remote_addr": "127.0.0.1:53",
            "raw_data": "",
            "correlation_id": "abc",
        });
        let mut cleared = old.clone();
        cleared["protocol"] = "http".into();
        let store = OastStore::new(16);
        store
            .restore(vec![serde_json::from_value(old).unwrap()])
            .await;
        store
            .restore_cleared_keys(vec![serde_json::from_value(cleared).unwrap()])
            .await;

        let known = [
            entry("dns", "1"),
            entry("dns", "2"),
            entry("http", "3"),
            entry("http", "4"),
        ];
        poll_custom_into(&store, serde_json::json!(known)).await;
        assert_eq!(store.count().await, 1);

        // What is saved now tells them apart, across a restart too.
        let restored = OastStore::new(16);
        restored.restore(store.snapshot().await).await;
        restored
            .restore_cleared_keys(store.snapshot_cleared_keys().await)
            .await;
        poll_custom_into(&restored, serde_json::json!(known)).await;
        assert_eq!(restored.count().await, 1);
        let mut listed = known.to_vec();
        listed.extend([entry("dns", "5"), entry("http", "6")]);
        poll_custom_into(&restored, serde_json::json!(listed)).await;
        assert_eq!(restored.count().await, 3, "two calls made since");
    }

    #[tokio::test]
    async fn custom_poll_cuts_long_raw_data_and_says_so_in_it() {
        let raw_data = "x".repeat(MAX_OAST_CALLBACK_FIELD_BYTES + 1);
        let body = serde_json::json!([{
            "protocol": "http",
            "remote_address": "127.0.0.1:53",
            "raw_request": raw_data,
            "correlation_id": "oversized"
        }])
        .to_string();
        let base = serve_single_oast_response(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        ))
        .await;
        let config = custom_config(base);

        let callbacks = poll_custom(&config, &reqwest::Client::new())
            .await
            .callbacks;

        assert_eq!(callbacks.len(), 1);
        assert!(callbacks[0].raw_data.len() <= MAX_OAST_CALLBACK_FIELD_BYTES);
        assert!(callbacks[0]
            .raw_data
            .ends_with("x\n[Cut. 65537 bytes in all]"));
    }

    // Such a list only grows, and each callback after the limit was left out
    // without a word.
    #[tokio::test]
    async fn a_list_over_the_limit_keeps_the_newest_and_says_so() {
        let total = MAX_OAST_POLL_CALLBACKS + 2;
        for timed in [false, true] {
            let mut entries: Vec<_> = (0..total)
                .map(|number| {
                    let at = DateTime::from_timestamp(number as i64, 0).unwrap();
                    let time = timed.then(|| at.to_rfc3339());
                    listed(
                        serde_json::json!({ "correlation_id": number.to_string(), "time": time }),
                    )
                })
                .collect();
            // Newest first, which only the times tell.
            if timed {
                entries.reverse();
            }
            let body = serde_json::json!(entries).to_string();
            let (url, server) = serve_interactsh(move |_| ("200 OK", body.clone())).await;
            let config = custom_config(url);

            let poll = poll_custom(&config, &reqwest::Client::new()).await;
            server.abort();

            assert!(poll.lost.unwrap().contains("4098 callbacks"));
            assert_eq!(poll.failed, None);
            let ids: Vec<_> = poll
                .callbacks
                .iter()
                .map(|row| &row.correlation_id)
                .collect();
            assert_eq!(ids.len(), MAX_OAST_POLL_CALLBACKS);
            assert_eq!(
                (ids[0].as_str(), ids[ids.len() - 1].as_str()),
                ("2", "4097")
            );
        }
    }

    #[tokio::test]
    async fn an_answer_over_the_limit_is_told_once_until_one_fits() {
        let too_long = ("200 OK", " ".repeat(MAX_OAST_POLL_BODY_BYTES + 1));
        let answer = Arc::new(std::sync::Mutex::new(too_long.clone()));
        let (state, polls, tasks) = polled_by_state(OastProvider::Custom, answers(&answer)).await;
        let session = state.session().await;

        wait_for_polls(&polls, 2).await;
        let events = oast_events(&session).await;
        assert_eq!(events.len(), 1, "one line, not one a poll: {events:?}");
        assert!(events[0].contains("OAST callbacks lost"), "{events:?}");
        assert!(events[0].contains("over 1 MB"), "{events:?}");
        assert!(session.oast.last_failure().await.is_some());

        *answer.lock().unwrap() = ("200 OK", "[]".to_string());
        wait_for_polls(&polls, 1).await;
        assert_eq!(session.oast.last_failure().await, None);
        *answer.lock().unwrap() = too_long;
        wait_for_polls(&polls, 2).await;
        let events = oast_events(&session).await;
        assert_eq!(events.len(), 3, "{events:?}");
        assert!(events[0].contains("OAST callbacks lost"), "{events:?}");
        assert!(events[1].contains("works again"), "{events:?}");

        for task in tasks {
            task.abort();
        }
        let _ = std::fs::remove_dir_all(&state.config.data_dir);
    }

    #[tokio::test]
    async fn restore_trims_callbacks_to_max_entries() {
        let store = OastStore::new(2);
        store
            .restore(vec![
                callback("first"),
                callback("second"),
                callback("third"),
            ])
            .await;

        let callbacks = store.list(None).await;

        assert_eq!(callbacks.len(), 2);
        assert_eq!(callbacks[0].protocol, "first");
        assert_eq!(callbacks[1].protocol, "second");
    }

    #[tokio::test]
    async fn restore_drops_oversized_callback_fields() {
        let store = OastStore::new(4);
        let mut oversized = callback("oversized");
        oversized.raw_data = "x".repeat(MAX_OAST_CALLBACK_FIELD_BYTES + 1);
        store.restore(vec![oversized, callback("kept")]).await;

        let callbacks = store.list(None).await;

        assert_eq!(callbacks.len(), 1);
        assert_eq!(callbacks[0].protocol, "kept");
    }

    #[tokio::test]
    async fn push_skips_duplicate_callbacks_without_broadcasting() {
        let store = OastStore::new(16);
        let mut receiver = store.subscribe();
        let first = callback("dns");
        let duplicate = OastCallback {
            id: Uuid::new_v4(),
            received_at: Utc::now(),
            ..first.clone()
        };

        assert!(store.push(first).await);
        assert!(!store.push(duplicate).await);

        let first_event = receiver.recv().await.unwrap();
        assert_eq!(first_event.protocol, "dns");
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), receiver.recv())
                .await
                .is_err()
        );
        assert_eq!(store.count().await, 1);
    }

    #[tokio::test]
    async fn clear_suppresses_previously_seen_callbacks() {
        let store = OastStore::new(16);
        let first = callback("dns");
        let duplicate = OastCallback {
            id: Uuid::new_v4(),
            received_at: Utc::now(),
            ..first.clone()
        };

        assert!(store.push(first).await);
        store.clear().await;

        assert!(!store.push(duplicate).await);
        assert_eq!(store.count().await, 0);
    }

    #[tokio::test]
    async fn clear_generation_rejects_callbacks_from_stale_poll() {
        let store = OastStore::new(16);
        let generation = store.clear_generation();

        store.clear().await;

        assert!(!store.push_if_generation(callback("dns"), generation).await);
        assert_eq!(store.count().await, 0);

        // The server does not hand this one over again.
        let mut once = callback("dns");
        once.delivered_once = true;
        assert!(store.push_if_generation(once, generation).await);
    }

    #[tokio::test]
    async fn clear_generation_can_be_restored_after_failed_clear() {
        let store = OastStore::new(16);
        let generation = store.clear_generation();

        store.clear().await;
        store.restore_clear_generation(generation);

        assert!(store.push_if_generation(callback("dns"), generation).await);
        assert_eq!(store.count().await, 1);
    }

    #[tokio::test]
    async fn restored_cleared_keys_suppress_old_callbacks() {
        let store = OastStore::new(16);
        let first = callback("dns");
        let duplicate = OastCallback {
            id: Uuid::new_v4(),
            received_at: Utc::now(),
            ..first.clone()
        };

        assert!(store.push(first).await);
        store.clear().await;
        let cleared_keys = store.snapshot_cleared_keys().await;

        let restored = OastStore::new(16);
        restored.restore_cleared_keys(cleared_keys).await;

        assert!(!restored.push(duplicate).await);
        assert_eq!(restored.count().await, 0);
    }

    #[tokio::test]
    async fn restore_deduplicates_callbacks_with_fresh_local_ids() {
        let first = callback("http");
        let duplicate = OastCallback {
            id: Uuid::new_v4(),
            received_at: Utc::now(),
            ..first.clone()
        };
        let store = OastStore::new(16);

        store.restore(vec![first, duplicate]).await;

        let callbacks = store.list(None).await;
        assert_eq!(callbacks.len(), 1);
        assert_eq!(callbacks[0].protocol, "http");
    }

    #[tokio::test]
    async fn registration_config_match_checks_token_and_url() {
        let store = OastStore::new(16);
        let config = interactsh_config("token-a");
        let private_key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();

        store
            .set_registration(RegistrationState::Interactsh {
                server_url: config.server_url.clone(),
                token: config.token.clone(),
                correlation_id: "cid".to_string(),
                secret_key: "secret".to_string(),
                private_key,
            })
            .await;

        assert!(store.registration_matches_config(&config).await);

        let mut changed_token = config.clone();
        changed_token.token = "token-b".to_string();
        assert!(!store.registration_matches_config(&changed_token).await);

        let mut changed_url = config;
        changed_url.server_url = "https://other.example.test".to_string();
        assert!(!store.registration_matches_config(&changed_url).await);
    }

    #[tokio::test]
    async fn registration_info_requires_interactsh_provider() {
        let store = OastStore::new(16);
        let mut config = interactsh_config("token-a");
        let private_key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();

        store.update_config(config.clone()).await;
        store
            .set_registration(RegistrationState::Interactsh {
                server_url: config.server_url.clone(),
                token: config.token.clone(),
                correlation_id: "cid".to_string(),
                secret_key: "secret".to_string(),
                private_key,
            })
            .await;
        assert!(store.get_registration_info().await.is_some());

        config.provider = OastProvider::Custom;
        store.update_config(config).await;
        assert!(store.get_registration_info().await.is_none());
    }

    #[tokio::test]
    async fn interactsh_registration_retries_after_initial_failure() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let register_attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let server_attempts = register_attempts.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut buffer = [0_u8; 8192];
                let read = socket.read(&mut buffer).await;
                let Ok(read) = read else {
                    continue;
                };
                let request = String::from_utf8_lossy(&buffer[..read]);
                let response = if request.starts_with("POST /register ") {
                    let attempt = server_attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if attempt == 0 {
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfail"
                            .to_string()
                    } else {
                        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
                            .to_string()
                    }
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"data\":[]}"
                        .to_string()
                };
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        let store = Arc::new(OastStore::new_with_config(
            16,
            OastConfig {
                enabled: true,
                server_url: format!("http://{addr}"),
                token: String::new(),
                polling_interval_secs: 1,
                provider: OastProvider::Interactsh,
            },
        ));
        let poller = start_oast_poller(store.clone());

        tokio::time::timeout(std::time::Duration::from_secs(45), async {
            loop {
                if store.get_registration_info().await.is_some() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("registration should retry after a transient failure");

        assert!(register_attempts.load(std::sync::atomic::Ordering::SeqCst) >= 2);
        poller.abort();
        server.abort();
    }

    #[tokio::test]
    async fn state_poller_releases_session_operation_lock_while_registering_interactsh() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (register_started_tx, register_started_rx) = tokio::sync::oneshot::channel();
        let (release_response_tx, release_response_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0_u8; 8192];
            let read = socket.read(&mut buffer).await.unwrap();
            let request = String::from_utf8_lossy(&buffer[..read]);
            assert!(request.starts_with("POST /register "));
            let _ = register_started_tx.send(());
            let _ = release_response_rx.await;
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await;
        });

        let data_dir = std::env::temp_dir().join(format!(
            "sniper-test-oast-state-poller-register-lock-{}",
            Uuid::new_v4()
        ));
        let state = Arc::new(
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
        let session = state.session().await;
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                oast_enabled: Some(true),
                oast_server_url: Some(format!("http://{addr}")),
                oast_provider: Some(OastProvider::Interactsh),
                oast_polling_interval_secs: Some(1),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        let poller = start_oast_poller_for_state(state.clone());

        tokio::time::timeout(Duration::from_secs(30), register_started_rx)
            .await
            .expect("registration request should start")
            .expect("registration signal should be delivered");
        let operation_lock = state.session_operation_lock(session.id()).await;
        // Shorter than the 10 s after which the held request itself gives up.
        let guard = tokio::time::timeout(Duration::from_secs(5), operation_lock.lock())
            .await
            .expect("OAST registration must not hold the session operation lock");
        drop(guard);

        let _ = release_response_tx.send(());
        poller.abort();
        server.abort();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn state_poller_deregisters_registration_that_becomes_stale_before_persist() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (register_started_tx, register_started_rx) = tokio::sync::oneshot::channel();
        let (release_register_tx, release_register_rx) = tokio::sync::oneshot::channel();
        let (deregister_seen_tx, deregister_seen_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let mut register_started_tx = Some(register_started_tx);
            let mut release_register_rx = Some(release_register_rx);
            let mut deregister_seen_tx = Some(deregister_seen_tx);
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut buffer = [0_u8; 8192];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]);
                if request.starts_with("POST /register ") {
                    if let Some(tx) = register_started_tx.take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = release_register_rx.take() {
                        let _ = rx.await;
                    }
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                        )
                        .await;
                } else if request.starts_with("POST /deregister ") {
                    if let Some(tx) = deregister_seen_tx.take() {
                        let _ = tx.send(());
                    }
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                        )
                        .await;
                    return;
                } else {
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"data\":[]}",
                        )
                        .await;
                }
            }
        });

        let data_dir = std::env::temp_dir().join(format!(
            "sniper-test-oast-state-poller-stale-register-{}",
            Uuid::new_v4()
        ));
        let state = Arc::new(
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
        let session = state.session().await;
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                oast_enabled: Some(true),
                oast_server_url: Some(format!("http://{addr}")),
                oast_provider: Some(OastProvider::Interactsh),
                oast_polling_interval_secs: Some(1),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        let poller = start_oast_poller_for_state(state.clone());

        tokio::time::timeout(Duration::from_secs(30), register_started_rx)
            .await
            .expect("registration request should start")
            .expect("registration signal should be delivered");
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                oast_enabled: Some(false),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        let _ = release_register_tx.send(());

        tokio::time::timeout(Duration::from_secs(30), deregister_seen_rx)
            .await
            .expect("stale registration should be deregistered")
            .expect("deregistration signal should be delivered");
        assert!(session.oast.snapshot_registration().await.is_none());

        poller.abort();
        server.abort();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn state_poller_releases_session_operation_lock_while_deregistering_interactsh() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (poll_seen_tx, poll_seen_rx) = tokio::sync::oneshot::channel();
        let (deregister_started_tx, deregister_started_rx) = tokio::sync::oneshot::channel();
        let (release_deregister_tx, release_deregister_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let mut poll_seen_tx = Some(poll_seen_tx);
            let mut deregister_started_tx = Some(deregister_started_tx);
            let mut release_deregister_rx = Some(release_deregister_rx);
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut buffer = [0_u8; 8192];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]);
                if request.starts_with("GET /poll?") {
                    if let Some(tx) = poll_seen_tx.take() {
                        let _ = tx.send(());
                    }
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"data\":[]}",
                        )
                        .await;
                } else if request.starts_with("POST /deregister ") {
                    if let Some(tx) = deregister_started_tx.take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = release_deregister_rx.take() {
                        let _ = rx.await;
                    }
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                        )
                        .await;
                    return;
                } else {
                    panic!("unexpected OAST request: {request}");
                }
            }
        });

        let data_dir = std::env::temp_dir().join(format!(
            "sniper-test-oast-state-poller-deregister-lock-{}",
            Uuid::new_v4()
        ));
        let state = Arc::new(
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
        let session = state.session().await;
        let server_url = format!("http://{addr}");
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                oast_enabled: Some(true),
                oast_server_url: Some(server_url.clone()),
                oast_provider: Some(OastProvider::Interactsh),
                oast_polling_interval_secs: Some(1),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        session
            .oast
            .set_registration(RegistrationState::Interactsh {
                server_url,
                token: String::new(),
                correlation_id: "cid".to_string(),
                secret_key: "secret".to_string(),
                private_key: rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap(),
            })
            .await;
        let poller = start_oast_poller_for_state(state.clone());

        tokio::time::timeout(Duration::from_secs(30), poll_seen_rx)
            .await
            .expect("persisted registration should be polled")
            .expect("poll signal should be delivered");
        session
            .runtime
            .update(RuntimeSettingsUpdate {
                oast_enabled: Some(false),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(30), deregister_started_rx)
            .await
            .expect("deregistration request should start")
            .expect("deregistration signal should be delivered");

        let operation_lock = state.session_operation_lock(session.id()).await;
        // Shorter than the 10 s after which the held request itself gives up.
        let guard = tokio::time::timeout(Duration::from_secs(5), operation_lock.lock())
            .await
            .expect("OAST deregistration must not hold the session operation lock");
        drop(guard);
        assert!(session.oast.snapshot_registration().await.is_none());

        let _ = release_deregister_tx.send(());
        poller.abort();
        server.abort();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[tokio::test]
    async fn registration_snapshot_round_trips_config_fingerprint() {
        let store = OastStore::new(16);
        let config = interactsh_config("round-trip-token");
        let private_key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();

        store
            .set_registration(RegistrationState::Interactsh {
                server_url: config.server_url.clone(),
                token: config.token.clone(),
                correlation_id: "cid".to_string(),
                secret_key: "secret".to_string(),
                private_key,
            })
            .await;

        let snapshot = store.snapshot_registration().await;
        let restored = OastStore::new(16);
        restored.restore_registration_blocking(snapshot);

        assert!(restored.registration_matches_config(&config).await);
    }

    #[tokio::test]
    async fn pending_deregistration_uses_stored_registration_url_without_prev_url() {
        let store = OastStore::new(16);
        let private_key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
        store
            .set_registration(RegistrationState::Interactsh {
                server_url: "https://stored.example.test".to_string(),
                token: "stored-token".to_string(),
                correlation_id: "cid".to_string(),
                secret_key: "secret".to_string(),
                private_key,
            })
            .await;

        let pending = pending_interactsh_deregistration(&store, &None)
            .await
            .expect("stored registration URL should be enough to deregister");

        assert_eq!(pending.base_url, "https://stored.example.test");
        assert_eq!(pending.token, "stored-token");
        assert_eq!(pending.correlation_id, "cid");
        assert_eq!(pending.secret_key, "secret");
    }

    #[tokio::test]
    async fn state_poller_does_not_deregister_at_the_server_of_another_session() {
        // Stands in for the OAST server of the session that is polled, and
        // passes on what it is sent.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (requests_tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut buffer = [0_u8; 8192];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                let _ = requests_tx.send(String::from_utf8_lossy(&buffer[..read]).into_owned());
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]",
                    )
                    .await;
            }
        });
        async fn next_request(
            requests: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
            start: &str,
        ) -> String {
            loop {
                let request = requests.recv().await.expect("the OAST server ended");
                if request.starts_with(start) {
                    return request;
                }
            }
        }

        let data_dir = std::env::temp_dir().join(format!(
            "sniper-test-oast-state-poller-other-session-{}",
            Uuid::new_v4()
        ));
        let state = Arc::new(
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
        // OAST is off in this session, and its registration is an old record
        // that does not say which server it was made with.
        let old = state.session().await;
        old.oast
            .set_registration(RegistrationState::Interactsh {
                server_url: String::new(),
                token: "old-session-token".to_string(),
                correlation_id: "cid-old".to_string(),
                secret_key: "secret-old".to_string(),
                private_key: rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 1024).unwrap(),
            })
            .await;
        // The poller copies a session's settings into its store when it comes
        // to the session, so this value tells that it has.
        old.runtime
            .update(RuntimeSettingsUpdate {
                oast_polling_interval_secs: Some(7),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();

        state
            .create_session(Some("polled".to_string()))
            .await
            .unwrap();
        state
            .session()
            .await
            .runtime
            .update(RuntimeSettingsUpdate {
                oast_enabled: Some(true),
                oast_server_url: Some(format!("http://{addr}")),
                oast_provider: Some(OastProvider::Custom),
                oast_polling_interval_secs: Some(1),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        let poller = start_oast_poller_for_state(state.clone());
        tokio::time::timeout(
            Duration::from_secs(30),
            next_request(&mut requests, "GET /poll"),
        )
        .await
        .expect("the session with OAST on should be polled");

        state.activate_session(old.id()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            while old.oast.get_config().await.polling_interval_secs != 7 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the poller should come to the session that is active now");
        // It holds the session's operation lock until it is done with the
        // session, so past this line what it had to send is on its way, and
        // half a second is long for a request on loopback.
        drop(state.session_operation_lock(old.id()).await.lock().await);

        let deregistration = tokio::time::timeout(
            Duration::from_millis(500),
            next_request(&mut requests, "POST /deregister "),
        )
        .await;
        assert!(
            deregistration.is_err(),
            "the registration was sent to the server of another session: {deregistration:?}"
        );

        poller.abort();
        server.abort();
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn oast_poll_target_matches_only_same_enabled_endpoint() {
        let config = interactsh_config("token-a");
        assert!(oast_poll_target_still_current(&config, &config));

        let mut interval_changed = config.clone();
        interval_changed.polling_interval_secs += 1;
        assert!(oast_poll_target_still_current(&interval_changed, &config));

        let mut disabled = config.clone();
        disabled.enabled = false;
        assert!(!oast_poll_target_still_current(&disabled, &config));

        let mut changed_provider = config.clone();
        changed_provider.provider = OastProvider::Boast;
        assert!(!oast_poll_target_still_current(&changed_provider, &config));

        let mut changed_url = config.clone();
        changed_url.server_url = "https://other.example.test".to_string();
        assert!(!oast_poll_target_still_current(&changed_url, &config));

        let mut changed_token = config.clone();
        changed_token.token = "token-b".to_string();
        assert!(!oast_poll_target_still_current(&changed_token, &config));
    }

    #[tokio::test]
    async fn stale_interactsh_registration_is_not_reported_or_used_for_payloads() {
        let store = OastStore::new(16);
        let config = interactsh_config("token-a");
        store.update_config(config.clone()).await;
        let private_key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();

        store
            .set_registration(RegistrationState::Interactsh {
                server_url: config.server_url.clone(),
                token: config.token.clone(),
                correlation_id: "cid".to_string(),
                secret_key: "secret".to_string(),
                private_key,
            })
            .await;

        assert!(store.get_registration_info().await.is_some());
        assert!(generate_payload(&store).await.is_some());

        let mut disabled = config.clone();
        disabled.enabled = false;
        store.update_config(disabled).await;
        assert!(store.get_registration_info().await.is_none());
        assert!(generate_payload(&store).await.is_none());

        let mut changed = config;
        changed.token = "token-b".to_string();
        store.update_config(changed).await;

        assert!(store.get_registration_info().await.is_none());
        assert!(generate_payload(&store).await.is_none());
    }

    // Servers encrypt with AES-CTR since v1.3.0. The sample is of `openssl enc
    // -aes-256-ctr`, with an IV whose counter wraps at the second block.
    #[test]
    fn decrypt_interactsh_entry_reads_what_a_current_server_sends() {
        let entry = concat!(
            "/////////////////////2y6iC9y9tJUx8sgobKSM6z3A+9/Kpgt/eZwg2t2FmbJ8EcNmwj2",
            "lWJTjXGTsCuRMRUfGPCDOy13jfBtCr+NGjs0vvlecJ2o9cf8oWWI99kZZdZms1wGZjWyZ3lf",
            "9wOmsCR+OormlTvhJkwbpRFd8NQRibmeBEWgcEdIB/7YNUEsoXJaqOYl1qsNWRuzSO396nBa",
            "U0xCLZvyf4ruGzoFLmFf390=",
        );
        let callback = decrypt_interactsh_entry(entry, &[0x44; 32]).unwrap();
        assert_eq!(callback.protocol, "dns");
        assert_eq!(callback.raw_data, "longer than one block of the cipher");
        assert_eq!(callback.remote_addr, "192.0.2.10");
    }

    #[test]
    fn decrypt_interactsh_entry_supports_aes_128_192_and_256_keys() {
        use aes::cipher::{AsyncStreamCipher, KeyIvInit};
        use cfb_mode::Encryptor as CfbEncryptor;

        let iv = [0x11u8; 16];
        let payload = br#"{"protocol":"http","unique-id":"uid123","full-id":"uid123.oast.example.test","remote-address":"127.0.0.1","raw-request":"GET / HTTP/1.1"}"#;

        let mut ct128 = payload.to_vec();
        let key128 = [0x22u8; 16];
        CfbEncryptor::<Aes128>::new_from_slices(&key128, &iv)
            .unwrap()
            .encrypt(&mut ct128);
        let mut blob128 = iv.to_vec();
        blob128.extend_from_slice(&ct128);
        let cb128 = decrypt_interactsh_entry(&BASE64.encode(&blob128), &key128).unwrap();
        assert_eq!(cb128.correlation_id, "uid123");

        let mut ct192 = payload.to_vec();
        let key192 = [0x33u8; 24];
        CfbEncryptor::<Aes192>::new_from_slices(&key192, &iv)
            .unwrap()
            .encrypt(&mut ct192);
        let mut blob192 = iv.to_vec();
        blob192.extend_from_slice(&ct192);
        let cb192 = decrypt_interactsh_entry(&BASE64.encode(&blob192), &key192).unwrap();
        assert_eq!(cb192.correlation_id, "uid123");

        let mut ct256 = payload.to_vec();
        let key256 = [0x44u8; 32];
        CfbEncryptor::<Aes256>::new_from_slices(&key256, &iv)
            .unwrap()
            .encrypt(&mut ct256);
        let mut blob256 = iv.to_vec();
        blob256.extend_from_slice(&ct256);
        let cb256 = decrypt_interactsh_entry(&BASE64.encode(&blob256), &key256).unwrap();
        assert_eq!(cb256.correlation_id, "uid123");

        assert!(decrypt_interactsh_entry(&BASE64.encode(&blob256), &[0x55u8; 10]).is_none());
    }

    #[tokio::test]
    async fn poll_interactsh_from_store_skips_mismatched_server_registration() {
        // A poll that goes out is counted where it arrives. What the poll
        // returns cannot tell: it is as empty for a poll that failed as for
        // one that was skipped.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_url = format!("http://{}", listener.local_addr().unwrap());
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let server_polls = polls.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                server_polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut buffer = [0_u8; 1024];
                let _ = socket.read(&mut buffer).await;
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"data\":[]}",
                    )
                    .await;
            }
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let store = OastStore::new(16);
        let mut config = OastConfig {
            enabled: true,
            server_url: server_url.clone(),
            token: String::new(),
            polling_interval_secs: 5,
            provider: OastProvider::Interactsh,
        };

        store
            .pretend_interactsh("https://old.oast.example.test", "cid-old")
            .await;
        poll_interactsh_from_store(&store, &config, &client).await;
        assert_eq!(
            polls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "must never poll a new server using an older server's Interactsh registration"
        );

        store.pretend_interactsh(&server_url, "cid-old").await;
        config.token = "new-token".to_string();
        poll_interactsh_from_store(&store, &config, &client).await;
        assert_eq!(
            polls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "must never poll with an Interactsh registration made under another token"
        );
        server.abort();
    }
}
