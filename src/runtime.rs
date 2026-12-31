use std::{collections::HashSet, net::IpAddr, sync::LazyLock};

use anyhow::{bail, Result};
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::RwLock;

use crate::upstream_proxy::{authority_of, ConnectElsewhere};

pub const OAST_TOKEN_REDACTION: &str = "********";
pub const MIN_OAST_POLLING_INTERVAL_SECS: u64 = 1;
pub const MAX_OAST_POLLING_INTERVAL_SECS: u64 = 300;
const MAX_RUNTIME_PATTERN_ENTRIES: usize = 500;
const MAX_RUNTIME_PATTERN_BYTES: usize = 512;
const MAX_RUNTIME_TEXT_FIELD_BYTES: usize = 8 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuntimeSettingsSnapshot {
    #[serde(default)]
    pub upstream_proxy: crate::upstream_proxy::UpstreamProxy,
    /// Hosts that skip `upstream_proxy` and are dialled directly. Beside the proxy
    /// rather than inside it; see `UpstreamProxy::bypass_hosts`.
    #[serde(default)]
    pub upstream_bypass_hosts: Vec<String>,
    /// Hosts whose connections go to another server; the first entry for one
    /// decides. See `UpstreamProxy::connect_elsewhere`.
    #[serde(default)]
    pub connect_elsewhere: Vec<ConnectElsewhere>,
    #[serde(default)]
    pub intercept_enabled: bool,
    #[serde(default = "default_true")]
    pub websocket_capture_enabled: bool,
    /// Whether proxied HTTP traffic is recorded. Pausing leaves the proxy
    /// forwarding exactly as before; only the history stops filling.
    #[serde(default = "default_true")]
    pub http_capture_enabled: bool,
    /// Saved preference for newly eligible ordinary HTTP exchanges. Call
    /// SessionContext::upstream_peer_capture_eligible for the effective decision;
    /// an invalid/exhausted revision or uncertain write can still force it Off.
    #[serde(
        default,
        deserialize_with = "deserialize_upstream_peer_enabled_for_load"
    )]
    pub upstream_peer_capture_enabled: bool,
    #[serde(
        default = "default_upstream_peer_revision",
        deserialize_with = "deserialize_upstream_peer_revision_for_load"
    )]
    pub upstream_peer_capture_revision: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_history_retention_for_load")]
    pub http_history_retention: crate::history_retention::HistoryRetentionPolicy,
    #[serde(
        default = "default_history_retention_revision",
        deserialize_with = "deserialize_history_retention_revision_for_load"
    )]
    pub http_history_retention_revision: Option<u64>,
    #[serde(default)]
    pub scope_patterns: Vec<String>,
    /// Hosts taken back out of scope. Applied after the include list, and on their
    /// own when that list is empty, so excluding works without first including.
    #[serde(default)]
    pub excluded_scope_patterns: Vec<String>,
    /// Whether Sniper sends nothing to a host outside Scope; see
    /// `UpstreamProxy::check_destination`.
    #[serde(default)]
    pub block_out_of_scope: bool,
    #[serde(default)]
    pub passthrough_hosts: Vec<String>,
    #[serde(default = "default_upstream_insecure")]
    pub upstream_insecure: bool,
    #[serde(default = "default_true")]
    pub intercept_scope_only: bool,
    #[serde(default)]
    pub oast_enabled: bool,
    #[serde(default)]
    pub oast_server_url: String,
    #[serde(default)]
    pub oast_token: String,
    #[serde(default = "default_oast_interval")]
    pub oast_polling_interval_secs: u64,
    #[serde(default, deserialize_with = "deserialize_oast_provider_for_load")]
    pub oast_provider: crate::oast::OastProvider,
}

fn default_upstream_peer_revision() -> Option<u64> {
    Some(0)
}

fn deserialize_upstream_peer_enabled_for_load<'de, D>(
    deserializer: D,
) -> std::result::Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    // Do not let a malformed saved value opt into retaining extra metadata.
    Ok(value.as_bool().unwrap_or(false))
}

fn deserialize_upstream_peer_revision_for_load<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    // None stays distinct from both legacy zero and an exhausted valid marker.
    Ok(value.as_u64())
}

fn default_history_retention_revision() -> Option<u64> {
    Some(0)
}

fn deserialize_history_retention_revision_for_load<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    // An invalid marker is kept distinct from a valid exhausted revision. It
    // disables retention without reviving an old legacy CAS token.
    let revision = value.as_u64();
    if revision.is_none() {
        tracing::warn!(
            "invalid saved HTTP history retention revision; automatic retention disabled"
        );
    }
    Ok(revision)
}

fn deserialize_history_retention_for_load<'de, D>(
    deserializer: D,
) -> std::result::Result<crate::history_retention::HistoryRetentionPolicy, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match serde_json::from_value(value) {
        Ok(policy) => policy,
        Err(_) => {
            tracing::warn!("invalid saved HTTP history retention policy; using off");
            Default::default()
        }
    })
}

fn deserialize_oast_provider_for_load<'de, D>(
    deserializer: D,
) -> std::result::Result<crate::oast::OastProvider, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(value) = Option::<String>::deserialize(deserializer)? else {
        return Ok(crate::oast::OastProvider::default());
    };
    Ok(match value.as_str() {
        "interactsh" => crate::oast::OastProvider::Interactsh,
        "boast" => crate::oast::OastProvider::Boast,
        "custom" => crate::oast::OastProvider::Custom,
        _ => crate::oast::OastProvider::default(),
    })
}

fn default_oast_interval() -> u64 {
    5
}

fn default_true() -> bool {
    true
}

fn default_upstream_insecure() -> bool {
    true
}

impl Default for RuntimeSettingsSnapshot {
    fn default() -> Self {
        Self {
            upstream_proxy: Default::default(),
            upstream_bypass_hosts: Vec::new(),
            connect_elsewhere: Vec::new(),
            intercept_enabled: false,
            websocket_capture_enabled: true,
            http_capture_enabled: true,
            upstream_peer_capture_enabled: false,
            upstream_peer_capture_revision: Some(0),
            http_history_retention: Default::default(),
            http_history_retention_revision: Some(0),
            scope_patterns: Vec::new(),
            excluded_scope_patterns: Vec::new(),
            block_out_of_scope: false,
            passthrough_hosts: Vec::new(),
            upstream_insecure: true,
            intercept_scope_only: true,
            oast_enabled: false,
            oast_server_url: String::new(),
            oast_token: String::new(),
            oast_polling_interval_secs: 5,
            oast_provider: crate::oast::OastProvider::default(),
        }
    }
}

/// What came to a list and what went from it: "+ new", "− old".
fn list_changes(old: &serde_json::Value, new: &serde_json::Value, note: &str) -> Vec<String> {
    let not_in = |list: &serde_json::Value, other: &serde_json::Value, sign: &str| {
        let list = list.as_array().into_iter().flatten();
        let other = other.as_array().cloned().unwrap_or_default();
        list.filter(|item| !other.contains(item))
            .filter_map(|item| Some(format!("{sign} {}{note}", item.as_str()?)))
            .collect::<Vec<_>>()
    };
    [not_in(new, old, "+"), not_in(old, new, "−")].concat()
}

fn at_most_three(mut changes: Vec<String>) -> String {
    let more = changes.len().saturating_sub(3);
    changes.truncate(3);
    if more > 0 {
        changes.push(format!("+{more} more"));
    }
    match changes.is_empty() {
        true => "Another order".to_string(),
        false => changes.join(" · "),
    }
}

impl RuntimeSettingsSnapshot {
    /// The event of a change from `previous`: whose setting it is, a title and
    /// what differs, in the words of the settings screen. One change is its own
    /// title. Only a switch's side, the hosts of the scope and another list's
    /// length: the values can hold a password. None where nothing differs.
    pub fn change_event(&self, previous: &Self) -> Option<(&'static str, String, String)> {
        const SAID: [(&str, &str); 17] = [
            ("intercept_enabled", "Intercept requests"),
            ("intercept_scope_only", "Intercept in scope only"),
            ("http_capture_enabled", "Capture HTTP"),
            ("websocket_capture_enabled", "Capture WebSocket frames"),
            ("scope_patterns", "In scope"),
            ("excluded_scope_patterns", "Out of scope"),
            ("block_out_of_scope", "Block out-of-scope requests"),
            ("passthrough_hosts", "TLS passthrough"),
            (
                "upstream_insecure",
                "Accept invalid upstream TLS certificates",
            ),
            ("upstream_proxy", "Proxy chain"),
            ("upstream_bypass_hosts", "Proxy chain bypass"),
            ("connect_elsewhere", "Connect elsewhere"),
            ("oast_enabled", "OAST"),
            ("oast_provider", "OAST provider"),
            ("oast_server_url", "OAST server"),
            ("oast_token", "OAST token"),
            ("oast_polling_interval_secs", "OAST polling interval"),
        ];
        let values = |runtime: &Self| serde_json::to_value(runtime).unwrap_or_default();
        let (old, new) = (values(previous), values(self));
        let changed: Vec<_> = SAID
            .iter()
            .filter(|(field, _)| old[field] != new[field])
            .collect();
        if changed.is_empty() {
            return None;
        }
        let all = |of: fn(&str) -> bool| changed.iter().all(|(field, _)| of(field));
        if all(|field| field.starts_with("intercept_"))
            && self.intercept_enabled != previous.intercept_enabled
        {
            let (title, does) = match (self.intercept_enabled, self.intercept_scope_only) {
                (true, true) => ("Intercept turned on", "Holds what is in scope"),
                (true, false) => ("Intercept turned on", "Holds all traffic"),
                (false, _) => ("Intercept turned off", "Traffic passes"),
            };
            return Some(("intercept", title.to_string(), does.to_string()));
        }
        let hosts = |field: &str, note: &str| list_changes(&old[field], &new[field], note);
        if all(|field| field.ends_with("scope_patterns")) {
            let mut changes = hosts("scope_patterns", "");
            changes.extend(hosts("excluded_scope_patterns", " (out)"));
            return Some(("scope", "Changed".to_string(), at_most_three(changes)));
        }
        let said: Vec<String> = changed
            .iter()
            .map(|(field, name)| match &new[field] {
                serde_json::Value::Bool(on) => {
                    format!("{name}: {}", if *on { "on" } else { "off" })
                }
                serde_json::Value::Array(_) if field.ends_with("scope_patterns") => {
                    format!("{name}: {}", at_most_three(hosts(field, "")))
                }
                serde_json::Value::Array(list) => format!("{name}: {} listed", list.len()),
                _ => format!("{name} changed"),
            })
            .collect();
        let source = if all(|field| field.contains("scope") && field != "intercept_scope_only") {
            "scope"
        } else if all(|field| field.starts_with("intercept_")) {
            "intercept"
        } else if all(|field| field.starts_with("oast_")) {
            "oast"
        } else {
            "settings"
        };
        match <[String; 1]>::try_from(said) {
            Ok([only]) => Some((source, only, String::new())),
            Err(said) => Some((source, "Settings changed".to_string(), said.join(" · "))),
        }
    }

    pub fn redacted_for_read(mut self) -> Self {
        if !self.upstream_proxy.password.is_empty() {
            self.upstream_proxy.password = OAST_TOKEN_REDACTION.to_string();
        }
        if !self.oast_token.is_empty() {
            self.oast_token = OAST_TOKEN_REDACTION.to_string();
        }
        self
    }

    pub fn sanitized_for_load(mut self) -> Self {
        if self.upstream_peer_capture_revision.is_none() {
            self.upstream_peer_capture_enabled = false;
        }
        if self.http_history_retention_revision.is_none() {
            self.http_history_retention = Default::default();
        }
        self.excluded_scope_patterns =
            load_scope_patterns("excluded scope pattern", self.excluded_scope_patterns);
        self.scope_patterns = load_scope_patterns("scope pattern", self.scope_patterns);
        self.passthrough_hosts = load_scope_patterns("passthrough host", self.passthrough_hosts);
        self.upstream_bypass_hosts =
            load_scope_patterns("upstream bypass host", self.upstream_bypass_hosts);
        self.connect_elsewhere
            .retain(|entry| entry.server().is_some());
        if validate_runtime_text_field("OAST server URL", &self.oast_server_url).is_err()
            || crate::oast::validate_oast_server_url(&self.oast_server_url).is_err()
        {
            self.oast_server_url.clear();
        }
        if validate_runtime_text_field("OAST token", &self.oast_token).is_err() {
            self.oast_token.clear();
        }
        if self.oast_provider == crate::oast::OastProvider::Boast {
            self.oast_token.clear();
        }
        if !(MIN_OAST_POLLING_INTERVAL_SECS..=MAX_OAST_POLLING_INTERVAL_SECS)
            .contains(&self.oast_polling_interval_secs)
        {
            self.oast_polling_interval_secs = default_oast_interval();
        }
        self
    }
}

/// A list that is left out is not looked at.
#[derive(Clone, Debug, Deserialize)]
pub struct ExpectedScope {
    scope_patterns: Option<Vec<String>>,
    excluded_scope_patterns: Option<Vec<String>>,
}

impl ExpectedScope {
    pub fn is(&self, now: &RuntimeSettingsSnapshot) -> bool {
        let same = |expected: &Option<Vec<String>>, now: &Vec<String>| {
            expected.as_ref().is_none_or(|expected| expected == now)
        };
        same(&self.scope_patterns, &now.scope_patterns)
            && same(&self.excluded_scope_patterns, &now.excluded_scope_patterns)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct RuntimeSettingsUpdate {
    pub upstream_proxy: Option<crate::upstream_proxy::UpstreamProxy>,
    #[serde(default)]
    pub upstream_bypass_hosts: Option<Vec<String>>,
    #[serde(default)]
    pub connect_elsewhere: Option<Vec<ConnectElsewhere>>,
    pub session_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub expected_active_session_id: Option<uuid::Uuid>,
    pub intercept_enabled: Option<bool>,
    pub websocket_capture_enabled: Option<bool>,
    #[serde(default)]
    pub http_capture_enabled: Option<bool>,
    pub scope_patterns: Option<Vec<String>>,
    #[serde(default)]
    pub excluded_scope_patterns: Option<Vec<String>>,
    /// The Scopes this one may take the place of: the one a window read, and
    /// those of its own saves that are under way. A writer that names none, as
    /// sniper-cli, replaces whatever is there.
    #[serde(default)]
    pub expected_scopes: Option<Vec<ExpectedScope>>,
    #[serde(default)]
    pub block_out_of_scope: Option<bool>,
    pub passthrough_hosts: Option<Vec<String>>,
    pub upstream_insecure: Option<bool>,
    pub intercept_scope_only: Option<bool>,
    pub oast_enabled: Option<bool>,
    pub oast_server_url: Option<String>,
    pub oast_token: Option<String>,
    pub oast_polling_interval_secs: Option<u64>,
    pub oast_provider: Option<crate::oast::OastProvider>,
}

pub struct RuntimeSettings {
    inner: RwLock<RuntimeSettingsSnapshot>,
    /// Sniper's own listeners, for the checks a session makes without the
    /// state at hand: its upstream proxy when used, and its TCP relay. Absent
    /// for a context nothing serves.
    own_listeners: std::sync::OnceLock<crate::session_ports::OwnListeners>,
}

impl RuntimeSettings {
    pub fn new() -> Self {
        Self::from_snapshot(RuntimeSettingsSnapshot::default())
    }

    pub fn from_snapshot(snapshot: RuntimeSettingsSnapshot) -> Self {
        Self {
            inner: RwLock::new(snapshot.sanitized_for_load()),
            own_listeners: std::sync::OnceLock::new(),
        }
    }

    pub fn use_own_listeners(&self, listeners: crate::session_ports::OwnListeners) {
        let _ = self.own_listeners.set(listeners);
    }

    pub fn own_listeners(&self) -> crate::session_ports::OwnListeners {
        self.own_listeners.get().cloned().unwrap_or_default()
    }

    pub async fn snapshot(&self) -> RuntimeSettingsSnapshot {
        self.inner.read().await.clone()
    }

    pub(crate) async fn upstream_peer_capture_inputs(
        &self,
    ) -> crate::upstream_peer_settings::CaptureEligibilityInputs {
        let current = self.inner.read().await;
        crate::upstream_peer_settings::CaptureEligibilityInputs::from(&*current)
    }

    pub async fn update(&self, update: RuntimeSettingsUpdate) -> Result<RuntimeSettingsSnapshot> {
        if let Some(oast_polling_interval_secs) = update.oast_polling_interval_secs {
            if !(MIN_OAST_POLLING_INTERVAL_SECS..=MAX_OAST_POLLING_INTERVAL_SECS)
                .contains(&oast_polling_interval_secs)
            {
                bail!(
                    "OAST polling interval must be between {} and {} seconds",
                    MIN_OAST_POLLING_INTERVAL_SECS,
                    MAX_OAST_POLLING_INTERVAL_SECS
                );
            }
        }
        let mut current = self.inner.write().await;
        let mut candidate = current.clone();
        if let Some(mut proxy) = update.upstream_proxy {
            if proxy.password == OAST_TOKEN_REDACTION {
                proxy.password = candidate.upstream_proxy.password.clone();
            }
            proxy.validate()?;
            candidate.upstream_proxy = proxy;
        }
        let requested_oast_provider = update.oast_provider.clone();
        let requested_oast_token = update.oast_token.clone();
        let target_oast_provider = requested_oast_provider
            .clone()
            .unwrap_or_else(|| candidate.oast_provider.clone());
        let requested_real_oast_token = requested_oast_token
            .as_deref()
            .is_some_and(|token| token != OAST_TOKEN_REDACTION && !token.is_empty());
        if target_oast_provider == crate::oast::OastProvider::Boast && requested_real_oast_token {
            bail!("BOAST provider does not use an OAST token");
        }

        if let Some(intercept_enabled) = update.intercept_enabled {
            candidate.intercept_enabled = intercept_enabled;
        }

        if let Some(http_capture_enabled) = update.http_capture_enabled {
            candidate.http_capture_enabled = http_capture_enabled;
        }
        if let Some(websocket_capture_enabled) = update.websocket_capture_enabled {
            candidate.websocket_capture_enabled = websocket_capture_enabled;
        }

        if let Some(excluded) = update.excluded_scope_patterns {
            candidate.excluded_scope_patterns =
                bounded_scope_patterns("excluded scope pattern", scope_hosts(&excluded)?)?;
        }
        if let Some(scope_patterns) = update.scope_patterns {
            candidate.scope_patterns =
                bounded_scope_patterns("scope pattern", scope_hosts(&scope_patterns)?)?;
        }

        if let Some(block_out_of_scope) = update.block_out_of_scope {
            candidate.block_out_of_scope = block_out_of_scope;
        }

        if let Some(passthrough_hosts) = update.passthrough_hosts {
            candidate.passthrough_hosts =
                bounded_scope_patterns("passthrough host", scope_hosts(&passthrough_hosts)?)?;
        }

        if let Some(bypass_hosts) = update.upstream_bypass_hosts {
            candidate.upstream_bypass_hosts =
                bounded_scope_patterns("upstream bypass host", scope_hosts(&bypass_hosts)?)?;
        }

        if let Some(entries) = update.connect_elsewhere {
            candidate.connect_elsewhere = elsewhere_entries(entries)?;
        }

        if let Some(upstream_insecure) = update.upstream_insecure {
            candidate.upstream_insecure = upstream_insecure;
        }

        if let Some(intercept_scope_only) = update.intercept_scope_only {
            candidate.intercept_scope_only = intercept_scope_only;
        }

        if let Some(oast_enabled) = update.oast_enabled {
            candidate.oast_enabled = oast_enabled;
        }
        if let Some(oast_server_url) = update.oast_server_url {
            validate_runtime_text_field("OAST server URL", &oast_server_url)?;
            crate::oast::validate_oast_server_url(&oast_server_url)
                .map_err(|error| anyhow::anyhow!(error))?;
            candidate.oast_server_url = oast_server_url;
        }
        if let Some(oast_token) = requested_oast_token.as_deref() {
            if oast_token != OAST_TOKEN_REDACTION {
                validate_runtime_text_field("OAST token", oast_token)?;
                candidate.oast_token = oast_token.to_string();
            }
        }
        if let Some(oast_polling_interval_secs) = update.oast_polling_interval_secs {
            candidate.oast_polling_interval_secs = oast_polling_interval_secs;
        }
        if let Some(oast_provider) = requested_oast_provider {
            let provider_changed = oast_provider != candidate.oast_provider;
            if provider_changed && !requested_real_oast_token {
                candidate.oast_token.clear();
            }
            candidate.oast_provider = oast_provider;
        }
        if candidate.oast_provider == crate::oast::OastProvider::Boast {
            candidate.oast_token.clear();
        }

        *current = candidate.clone();
        Ok(candidate)
    }

    pub async fn replace_snapshot(
        &self,
        snapshot: RuntimeSettingsSnapshot,
    ) -> RuntimeSettingsSnapshot {
        let mut current = self.inner.write().await;
        *current = snapshot.sanitized_for_load();
        current.clone()
    }

    pub async fn history_retention_policy(
        &self,
    ) -> crate::history_retention::HistoryRetentionPolicy {
        self.inner.read().await.http_history_retention.clone()
    }

    pub async fn history_retention_config(
        &self,
    ) -> (crate::history_retention::HistoryRetentionPolicy, u64) {
        let current = self.inner.read().await;
        (
            current.http_history_retention.clone(),
            current.http_history_retention_revision.unwrap_or(u64::MAX),
        )
    }

    pub(crate) async fn set_history_retention_policy(
        &self,
        policy: crate::history_retention::HistoryRetentionPolicy,
        revision: u64,
    ) {
        let mut current = self.inner.write().await;
        current.http_history_retention = policy;
        current.http_history_retention_revision = Some(revision);
    }

    pub(crate) async fn set_upstream_peer_capture_config(
        &self,
        enabled: bool,
        revision: Option<u64>,
    ) {
        let mut current = self.inner.write().await;
        current.upstream_peer_capture_enabled = enabled && revision.is_some();
        current.upstream_peer_capture_revision = revision;
    }

    pub async fn intercept_enabled(&self) -> bool {
        self.inner.read().await.intercept_enabled
    }

    pub async fn websocket_capture_enabled(&self) -> bool {
        self.inner.read().await.websocket_capture_enabled
    }

    pub async fn http_capture_enabled(&self) -> bool {
        self.inner.read().await.http_capture_enabled
    }

    pub async fn upstream_insecure(&self) -> bool {
        self.inner.read().await.upstream_insecure
    }

    /// The chain with its bypass list and what Scope blocks attached, ready for
    /// `check_destination`, `apply` and `connect`.
    pub async fn upstream_proxy(&self) -> crate::upstream_proxy::UpstreamProxy {
        let current = self.inner.read().await;
        crate::upstream_proxy::UpstreamProxy {
            bypass_hosts: current.upstream_bypass_hosts.clone(),
            connect_elsewhere: current.connect_elsewhere.clone(),
            own_listeners: self.own_listeners(),
            blocks_outside: current.block_out_of_scope.then(|| {
                (
                    current.scope_patterns.clone(),
                    current.excluded_scope_patterns.clone(),
                )
            }),
            ..current.upstream_proxy.clone()
        }
    }

    /// `uri` with the server that Connect elsewhere leads it to, if it does.
    pub(crate) async fn led_elsewhere(&self, uri: &http::Uri) -> Option<http::Uri> {
        let current = self.inner.read().await;
        crate::upstream_proxy::led_elsewhere(&current.connect_elsewhere, uri)
    }

    pub async fn intercept_scope_only(&self) -> bool {
        self.inner.read().await.intercept_scope_only
    }

    pub async fn is_in_scope(&self, host: &str) -> bool {
        let current = self.inner.read().await;
        crate::scope::is_host_in_scope(
            host,
            &current.scope_patterns,
            &current.excluded_scope_patterns,
        )
    }

    pub async fn scope_lists(&self) -> (Vec<String>, Vec<String>) {
        let current = self.inner.read().await;
        (
            current.scope_patterns.clone(),
            current.excluded_scope_patterns.clone(),
        )
    }

    pub async fn is_passthrough(&self, host: &str) -> bool {
        let current = self.inner.read().await;
        matches_passthrough(host, &current.passthrough_hosts)
    }
}

impl Default for RuntimeSettings {
    fn default() -> Self {
        Self::new()
    }
}

/// The hosts an entry of a list holds: commas and white space part them. The
/// user in a URL goes first, because a password may hold a comma and is not to
/// be repeated in an error.
fn scope_entry_parts(entry: &str) -> Vec<String> {
    static USER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(://)[^/?#\s]*@|[^/?#\s,]*@").expect("valid URL user pattern")
    });
    USER.replace_all(entry, "$1")
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

/// The hosts a scope list names, as a settings update stores them. An entry that
/// names none is an error: left out, an Out of scope list ends up empty and
/// the host is in scope again.
pub fn scope_hosts(entries: &[String]) -> Result<Vec<String>> {
    let (mut hosts, mut refused) = (Vec::new(), Vec::new());
    for entry in entries {
        let parts = scope_entry_parts(entry);
        if parts.is_empty() {
            refused.push("an empty entry".to_string());
        }
        for part in parts {
            match usable_scope_host(&part) {
                Some(host) => hosts.push(host),
                None => refused.push(part),
            }
        }
    }
    if !refused.is_empty() {
        bail!(
            "Not a host: {}. Give host names, addresses or patterns such as *.example.com.",
            refused.join(", ")
        );
    }
    Ok(hosts)
}

/// The entries of Connect elsewhere as an update stores them. One for several
/// hosts is an entry for each, as in the lists of hosts.
fn elsewhere_entries(entries: Vec<ConnectElsewhere>) -> Result<Vec<ConnectElsewhere>> {
    let mut kept = Vec::new();
    for entry in entries {
        for host in scope_hosts(std::slice::from_ref(&entry.host))? {
            // Not the text itself, which can have a password in it.
            let Some((server, port)) = entry.server() else {
                bail!("The server for {host} is not one. Give a name or an address, with a port if it has its own, such as staging.example.com or 192.0.2.10:8443.");
            };
            let server = port.map_or(server.clone(), |port| authority_of(&server, port));
            kept.push(ConnectElsewhere { host, server });
        }
    }
    bounded_scope_patterns(
        "connect elsewhere",
        kept.iter().map(|e| e.host.clone()).collect(),
    )?;
    Ok(kept)
}

fn usable_scope_host(part: &str) -> Option<String> {
    // `192.0.2.0/24` is a network. Its path cut off, it would be one address.
    if let Some((address, prefix)) = part.split_once('/') {
        let address = address.trim_matches(['[', ']']);
        if address.parse::<IpAddr>().is_ok()
            && prefix.starts_with(|c: char| c.is_ascii_digit())
            && prefix
                .bytes()
                .all(|b| b.is_ascii_digit() || b".:".contains(&b))
        {
            return None;
        }
    }
    let host = crate::scope::ascii_host(&normalize_scope_pattern(part)?).into_owned();
    let usable = if host.contains(':') && !host.contains('*') {
        host.parse::<IpAddr>().is_ok()
    } else {
        host.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"*.:-_".contains(&b))
            && !host.trim_matches('.').is_empty()
    };
    usable.then_some(host)
}

/// The hosts that were given with a port, and those with a path: a list of hosts
/// keeps neither.
pub fn hosts_given_with_more(entries: &[String]) -> [Vec<String>; 2] {
    let mut given = [Vec::new(), Vec::new()];
    for part in entries.iter().flat_map(|entry| scope_entry_parts(entry)) {
        let whole = part.split_once("//").map_or(&*part, |it| it.1);
        let (authority, path) = whole.split_at(whole.find(['/', '?', '#']).unwrap_or(whole.len()));
        let has_port = host_without_port(authority) != authority && !authority.ends_with(']');
        let has_path = !matches!(path, "" | "/" | "/*");
        for (hosts, has) in given.iter_mut().zip([has_port, has_path]) {
            let host = normalize_scope_pattern(&part);
            hosts.extend(host.filter(|it| has && !hosts.contains(it)));
        }
    }
    given
}

/// The host a scope pattern comes down to, or `None` when it has none: a blank,
/// a path with no host, or a URL that carries a user.
fn normalize_scope_pattern(pattern: &str) -> Option<String> {
    let mut value = pattern.trim().to_ascii_lowercase();
    if value.is_empty() {
        return None;
    }
    if let Some((_, rest)) = value.split_once("://") {
        value = rest.to_string();
    } else if let Some(rest) = value.strip_prefix("//") {
        value = rest.to_string();
    }
    let host = value.split(['/', '?', '#']).next().unwrap_or("").trim();
    if host.contains('@') {
        return None;
    }
    let host = host_without_port(host).to_string();
    (!host.is_empty()).then_some(host)
}

/// A saved list as it loads. What a settings update refuses stays in it, and an
/// entry that holds several hosts is parted, since it matched none of them.
fn load_scope_patterns(label: &str, saved: Vec<String>) -> Vec<String> {
    let read = |entries: &[String]| {
        let hosts = entries.iter().filter_map(|e| normalize_scope_pattern(e));
        bounded_scope_patterns(label, hosts.collect())
    };
    let parted: Vec<String> = saved.iter().flat_map(|e| scope_entry_parts(e)).collect();
    // Parted, a long list can pass the limit. It loads as it was saved then: an
    // empty one puts every host in scope.
    read(&parted).or_else(|_| read(&saved)).unwrap_or_default()
}

fn bounded_scope_patterns(label: &str, mut patterns: Vec<String>) -> Result<Vec<String>> {
    if patterns.len() > MAX_RUNTIME_PATTERN_ENTRIES {
        bail!("{label} list cannot exceed {MAX_RUNTIME_PATTERN_ENTRIES} entries");
    }
    for pattern in &patterns {
        if pattern.len() > MAX_RUNTIME_PATTERN_BYTES {
            bail!("{label} cannot exceed {MAX_RUNTIME_PATTERN_BYTES} bytes");
        }
    }
    // Without their ports, several entries can be of one host.
    let mut seen = HashSet::new();
    patterns.retain(|it| seen.insert(it.clone()));
    Ok(patterns)
}

fn validate_runtime_text_field(label: &str, value: &str) -> Result<()> {
    if value.len() > MAX_RUNTIME_TEXT_FIELD_BYTES {
        bail!("{label} cannot exceed {MAX_RUNTIME_TEXT_FIELD_BYTES} bytes");
    }
    Ok(())
}

fn matches_passthrough(host: &str, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return false;
    }

    crate::scope::host_matches_any(host, patterns)
}

fn host_without_port(host: &str) -> &str {
    let trimmed = host.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return &rest[..end];
        }
    }
    if trimmed.matches(':').count() == 1 {
        return trimmed
            .split_once(':')
            .map(|(value, _)| value)
            .unwrap_or(trimmed);
    }
    trimmed
}

#[cfg(test)]
mod tests {
    use super::{
        ConnectElsewhere, RuntimeSettings, RuntimeSettingsSnapshot, RuntimeSettingsUpdate,
        OAST_TOKEN_REDACTION,
    };

    #[test]
    fn a_change_is_told_in_the_words_of_the_screen_and_without_its_values() {
        let before = RuntimeSettingsSnapshot::default();
        assert_eq!(before.change_event(&before), None);
        let mut after = before.clone();
        after.intercept_enabled = !before.intercept_enabled;
        after.scope_patterns = vec!["app.example.com".into(), "api.example.com".into()];
        after.upstream_proxy.password = "hunter2".into();
        let told = |after: &RuntimeSettingsSnapshot| after.change_event(&before).unwrap();
        let (source, title, said) = told(&after);
        assert_eq!((source, title.as_str()), ("settings", "Settings changed"));
        assert_eq!(
            said,
            "Intercept requests: on · In scope: + app.example.com · + api.example.com · Proxy chain changed"
        );
        // One change is its own title.
        let mut after = before.clone();
        after.upstream_proxy.password = "hunter2".into();
        assert_eq!(
            told(&after),
            ("settings", "Proxy chain changed".into(), String::new())
        );
        let mut after = before.clone();
        after.oast_token = "hunter2".into();
        after.oast_polling_interval_secs += 1;
        let (source, _, said) = told(&after);
        assert_eq!(source, "oast");
        assert_eq!(said, "OAST token changed · OAST polling interval changed");
        // What one screen has is said there, and its switch is the title.
        let mut after = before.clone();
        after.block_out_of_scope = true;
        assert_eq!(
            told(&after),
            (
                "scope",
                "Block out-of-scope requests: on".into(),
                String::new()
            )
        );
        after.intercept_scope_only = false;
        assert_eq!(told(&after).0, "settings");
        after.block_out_of_scope = false;
        assert_eq!(
            told(&after),
            (
                "intercept",
                "Intercept in scope only: off".into(),
                String::new()
            )
        );
        after.intercept_enabled = true;
        assert_eq!(
            told(&after),
            (
                "intercept",
                "Intercept turned on".into(),
                "Holds all traffic".to_string()
            )
        );
    }

    // "In scope: 1 listed" did not tell when a host was put there.
    #[test]
    fn a_change_of_the_scope_names_the_hosts_that_came_and_went() {
        let mut before = RuntimeSettingsSnapshot::default();
        before.scope_patterns = vec!["old.example.com".into(), "app.example.com".into()];
        before.excluded_scope_patterns = vec!["cdn.example.com".into()];
        let mut after = before.clone();
        after.scope_patterns = vec!["app.example.com".into(), "*.example.com".into()];
        after.excluded_scope_patterns.clear();
        let told = |after: &RuntimeSettingsSnapshot| after.change_event(&before).unwrap();
        assert_eq!(
            told(&after),
            (
                "scope",
                "Changed".into(),
                "+ *.example.com · − old.example.com · − cdn.example.com (out)".into()
            )
        );
        after.excluded_scope_patterns = ["a.example.com", "b.example.com"].map(String::from).into();
        assert_eq!(
            told(&after).2,
            "+ *.example.com · − old.example.com · + a.example.com (out) · +2 more"
        );
        // The same hosts in another order.
        let mut after = before.clone();
        after.scope_patterns.reverse();
        assert_eq!(told(&after).2, "Another order");
    }

    #[tokio::test]
    async fn peer_capture_inputs_match_full_status_with_large_unrelated_settings() {
        use crate::upstream_peer_settings::{
            status, CaptureEligibilityInputs, SessionPeerSettingsState, UpstreamPeerBlockedReason,
        };

        fn require_copy<T: Copy>() {}
        require_copy::<CaptureEligibilityInputs>();

        for large_settings in [false, true] {
            let mut snapshot = RuntimeSettingsSnapshot::default();
            if large_settings {
                let patterns = |label: &str| {
                    (0..super::MAX_RUNTIME_PATTERN_ENTRIES)
                        .map(|i| {
                            format!(
                                "{label}-{i}.{}.{}.example.com",
                                "a".repeat(50),
                                "b".repeat(50)
                            )
                        })
                        .collect()
                };
                snapshot.scope_patterns = patterns("scope");
                snapshot.excluded_scope_patterns = patterns("excluded");
                snapshot.passthrough_hosts = patterns("passthrough");
                snapshot.upstream_bypass_hosts = patterns("bypass");
                snapshot.upstream_proxy.url = "http://proxy.example.com:8080".into();
                snapshot.upstream_proxy.username = "synthetic-user".into();
                snapshot.upstream_proxy.password = "synthetic-password".into();
                snapshot.oast_server_url = "https://oast.example.com".into();
                snapshot.oast_token = "t".repeat(super::MAX_RUNTIME_TEXT_FIELD_BYTES);
            }
            let settings = RuntimeSettings::from_snapshot(snapshot);
            let gate = SessionPeerSettingsState::default();

            for enabled in [false, true] {
                for http_capture_enabled in [false, true] {
                    for revision in [None, Some(0), Some(1), Some(u64::MAX - 1), Some(u64::MAX)] {
                        {
                            // Include malformed combinations even though the load
                            // sanitizer already disables an enabled None revision.
                            let mut current = settings.inner.write().await;
                            current.upstream_peer_capture_enabled = enabled;
                            current.upstream_peer_capture_revision = revision;
                            current.http_capture_enabled = http_capture_enabled;
                        }
                        let full = settings.snapshot().await;
                        let inputs = settings.upstream_peer_capture_inputs().await;
                        assert!(settings.inner.try_write().is_ok(), "read lock escaped");
                        assert_eq!(
                            full.scope_patterns.len(),
                            if large_settings {
                                super::MAX_RUNTIME_PATTERN_ENTRIES
                            } else {
                                0
                            }
                        );
                        for uncertain in [false, true] {
                            gate.mark_uncertain(uncertain);
                            let expected = status(&full, gate.uncertain());
                            let actual = inputs.status(gate.uncertain());
                            assert_eq!(actual.effective_enabled, expected.effective_enabled);
                            assert_eq!(actual.blocked_reason, expected.blocked_reason);
                            let reason = if uncertain {
                                Some(UpstreamPeerBlockedReason::PersistenceUncertain)
                            } else if revision.is_none_or(|value| value == u64::MAX) {
                                Some(UpstreamPeerBlockedReason::InvalidConfiguration)
                            } else if enabled && !http_capture_enabled {
                                Some(UpstreamPeerBlockedReason::HttpCapturePaused)
                            } else {
                                None
                            };
                            assert_eq!(actual.blocked_reason, reason);
                            assert_eq!(actual.effective_enabled, enabled && reason.is_none());
                        }
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn peer_settings_legacy_and_malformed_loads_fail_closed_without_losing_other_settings() {
        let legacy: RuntimeSettingsSnapshot =
            serde_json::from_value(serde_json::json!({"intercept_enabled":true})).unwrap();
        assert!(!legacy.upstream_peer_capture_enabled);
        assert_eq!(legacy.upstream_peer_capture_revision, Some(0));
        for invalid in [
            serde_json::Value::Null,
            serde_json::json!("true"),
            serde_json::json!(1),
            serde_json::json!({}),
        ] {
            let loaded: RuntimeSettingsSnapshot = serde_json::from_value(serde_json::json!({"intercept_enabled":true,"upstream_peer_capture_enabled":invalid})).unwrap();
            assert!(!loaded.upstream_peer_capture_enabled);
            assert!(loaded.intercept_enabled);
        }
        for invalid in [
            serde_json::Value::Null,
            serde_json::json!("1"),
            serde_json::json!(-1),
            serde_json::json!(1.5),
            serde_json::json!({}),
        ] {
            let loaded: RuntimeSettingsSnapshot = serde_json::from_value(serde_json::json!({"http_capture_enabled":false,"upstream_peer_capture_enabled":true,"upstream_peer_capture_revision":invalid})).unwrap();
            let restored = RuntimeSettings::from_snapshot(loaded).snapshot().await;
            assert!(!restored.upstream_peer_capture_enabled);
            assert!(restored.upstream_peer_capture_revision.is_none());
            assert!(!restored.http_capture_enabled);
        }
    }

    #[tokio::test]
    async fn peer_settings_are_excluded_from_generic_runtime_updates() {
        let settings = RuntimeSettings::new();
        let update: RuntimeSettingsUpdate = serde_json::from_value(serde_json::json!({"upstream_peer_capture_enabled":true,"upstream_peer_capture_revision":999,"upstream_insecure":false})).unwrap();
        let updated = settings.update(update).await.unwrap();
        assert!(!updated.upstream_peer_capture_enabled);
        assert_eq!(updated.upstream_peer_capture_revision, Some(0));
        assert!(!updated.upstream_insecure);
        settings
            .set_upstream_peer_capture_config(true, Some(7))
            .await;
        let update: RuntimeSettingsUpdate = serde_json::from_value(serde_json::json!({"upstream_peer_capture_enabled":false,"upstream_peer_capture_revision":0,"http_capture_enabled":false})).unwrap();
        let updated = settings.update(update).await.unwrap();
        assert!(updated.upstream_peer_capture_enabled);
        assert_eq!(updated.upstream_peer_capture_revision, Some(7));
        assert!(!updated.http_capture_enabled);
    }

    #[test]
    fn runtime_settings_accepts_legacy_partial_snapshot() {
        let snapshot: RuntimeSettingsSnapshot =
            serde_json::from_value(serde_json::json!({ "intercept_enabled": true }))
                .expect("legacy runtime settings should deserialize");

        assert!(snapshot.intercept_enabled);
        assert!(snapshot.websocket_capture_enabled);
        assert!(snapshot.scope_patterns.is_empty());
        assert!(snapshot.passthrough_hosts.is_empty());
        assert!(snapshot.upstream_insecure);
        assert!(snapshot.intercept_scope_only);
    }

    #[test]
    fn runtime_settings_defaults_unknown_oast_provider_on_load() {
        let snapshot: RuntimeSettingsSnapshot = serde_json::from_value(serde_json::json!({
            "oast_provider": "retired-provider",
            "oast_token": "stale-token"
        }))
        .expect("unknown durable OAST providers should not corrupt runtime settings");

        assert_eq!(snapshot.oast_provider, crate::oast::OastProvider::Custom);
        assert_eq!(snapshot.oast_token, "stale-token");
    }

    #[test]
    fn runtime_settings_read_view_redacts_oast_token() {
        let snapshot = RuntimeSettingsSnapshot {
            oast_token: "secret-token".to_string(),
            ..RuntimeSettingsSnapshot::default()
        };

        let redacted = snapshot.clone().redacted_for_read();

        assert_eq!(snapshot.oast_token, "secret-token");
        assert_eq!(redacted.oast_token, OAST_TOKEN_REDACTION);
    }

    #[tokio::test]
    async fn runtime_settings_from_snapshot_sanitizes_durable_fields() {
        let settings = RuntimeSettings::from_snapshot(RuntimeSettingsSnapshot {
            intercept_enabled: true,
            scope_patterns: vec![" Example.COM ".to_string()],
            passthrough_hosts: vec![
                "example.test".to_string();
                super::MAX_RUNTIME_PATTERN_ENTRIES + 1
            ],
            oast_server_url: "u".repeat(super::MAX_RUNTIME_TEXT_FIELD_BYTES + 1),
            oast_token: "t".repeat(super::MAX_RUNTIME_TEXT_FIELD_BYTES + 1),
            oast_polling_interval_secs: 0,
            ..RuntimeSettingsSnapshot::default()
        });
        let snapshot = settings.snapshot().await;

        assert!(snapshot.intercept_enabled);
        assert_eq!(snapshot.scope_patterns, vec!["example.com"]);
        assert!(snapshot.passthrough_hosts.is_empty());
        assert!(snapshot.oast_server_url.is_empty());
        assert!(snapshot.oast_token.is_empty());
        assert_eq!(
            snapshot.oast_polling_interval_secs,
            super::default_oast_interval()
        );
    }

    #[tokio::test]
    async fn runtime_settings_rejects_oast_server_url_with_request_components() {
        let settings = RuntimeSettings::new();
        for server_url in [
            "http://127.0.0.1/admin?x=1",
            "http://user@example.test",
            "file:///tmp/oast",
            "https://oast.example.test/#frag",
            " oast.example.test ",
        ] {
            let error = settings
                .update(RuntimeSettingsUpdate {
                    oast_server_url: Some(server_url.to_string()),
                    ..RuntimeSettingsUpdate::default()
                })
                .await
                .unwrap_err();

            assert!(
                error.to_string().contains("OAST server URL"),
                "{server_url} should be rejected"
            );
        }

        settings
            .update(RuntimeSettingsUpdate {
                oast_server_url: Some("https://oast.example.test:8443".to_string()),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        assert_eq!(
            settings.snapshot().await.oast_server_url,
            "https://oast.example.test:8443"
        );
    }

    #[tokio::test]
    async fn runtime_settings_normalizes_scope_url_patterns_to_hosts() {
        let settings = RuntimeSettings::new();
        let snapshot = settings
            .update(RuntimeSettingsUpdate {
                scope_patterns: Some(vec![
                    " HTTPS://Example.COM:443/api?x=1#frag ".to_string(),
                    "example.org/path".to_string(),
                    "wss://*.Example.NET/socket".to_string(),
                ]),
                passthrough_hosts: Some(vec!["https://PassThrough.TEST/tunnel".to_string()]),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();

        assert_eq!(
            snapshot.scope_patterns,
            vec!["example.com", "example.org", "*.example.net"]
        );
        assert_eq!(snapshot.passthrough_hosts, vec!["passthrough.test"]);
        assert!(settings.is_in_scope("api.example.net").await);
        assert!(settings.is_in_scope("api.example.net.").await);
        assert!(settings.is_in_scope("example.org:9443").await);
        assert!(settings.is_in_scope("example.org.:9443").await);
        assert!(settings.is_passthrough("passthrough.test:443").await);
        assert!(settings.is_passthrough("passthrough.test.:443").await);
    }

    // An agent gave three ports of one host, and the host stood there three times.
    #[tokio::test]
    async fn a_scope_list_has_a_host_once() {
        let of =
            |entries: &[&str]| -> Vec<String> { entries.iter().map(|it| it.to_string()).collect() };
        let ports = of(&[
            "127.0.0.1:16560",
            "127.0.0.1:16561",
            "*.example.com",
            "127.0.0.1",
        ]);
        let settings = RuntimeSettings::new();
        let snapshot = settings
            .update(RuntimeSettingsUpdate {
                scope_patterns: Some(ports.clone()),
                excluded_scope_patterns: Some(of(&["a.example.com", "A.example.com"])),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        assert_eq!(snapshot.scope_patterns, ["127.0.0.1", "*.example.com"]);
        assert_eq!(snapshot.excluded_scope_patterns, ["a.example.com"]);
        let saved = RuntimeSettingsSnapshot {
            scope_patterns: of(&["127.0.0.1", "127.0.0.1"]),
            ..RuntimeSettingsSnapshot::default()
        };
        assert_eq!(saved.sanitized_for_load().scope_patterns, ["127.0.0.1"]);
        for (entries, hosts) in [
            (&ports[..], &["127.0.0.1"][..]),
            (
                &of(&[
                    "https://b.example.com:8443/x, [::1]:80",
                    "https://a:1@c.example.com/y:2",
                ]),
                &["b.example.com", "::1"],
            ),
            (&of(&["*.example.com", "::1", "[::1]", "2001:db8::1"]), &[]),
        ] {
            assert_eq!(
                super::hosts_given_with_more(entries)[0],
                hosts,
                "{entries:?}"
            );
        }
        // Whoever typed a path got the whole host without a word.
        let entries = [
            "https://b.example.com:8443/x, c.example.com/",
            "a.example.com/api/*",
            "*.example.com/*",
            "http://192.0.2.1/24",
        ];
        assert_eq!(
            super::hosts_given_with_more(&of(&entries)),
            [
                &["b.example.com"][..],
                &["b.example.com", "a.example.com", "192.0.2.1"],
            ]
        );
    }

    // A line with a user in it was dropped and the save answered ok: alone in
    // the list, it left every host in scope.
    #[tokio::test]
    async fn a_scope_url_with_a_user_in_it_is_its_host() {
        let settings = RuntimeSettings::new();
        let snapshot = settings
            .update(RuntimeSettingsUpdate {
                scope_patterns: Some(vec![
                    "https://user:pass@example.com/path".to_string(),
                    "//user@example.org".to_string(),
                    "https://user:pa,ss@safe.example.test:8443/@me".to_string(),
                ]),
                passthrough_hosts: Some(
                    vec!["https://user:pass@passthrough.test/path".to_string()],
                ),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();

        assert_eq!(
            snapshot.scope_patterns,
            ["example.com", "example.org", "safe.example.test"]
        );
        assert_eq!(snapshot.passthrough_hosts, ["passthrough.test"]);
    }

    // `a.example.com, b.example.com` was stored as one pattern, which matches
    // no host.
    #[tokio::test]
    async fn an_entry_can_hold_several_hosts() {
        let settings = RuntimeSettings::new();
        let snapshot = settings
            .update(RuntimeSettingsUpdate {
                scope_patterns: Some(vec![
                    "a.example.com, https://b.example.com:8443/path".to_string(),
                    "*.example.net\t[2001:db8::1]:443,".to_string(),
                ]),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();

        assert_eq!(
            snapshot.scope_patterns,
            [
                "a.example.com",
                "b.example.com",
                "*.example.net",
                "2001:db8::1"
            ]
        );
        assert!(settings.is_in_scope("b.example.com").await);
    }

    // `192.0.2.0/24` was stored as `192.0.2.0`, and an entry with no host in it
    // was left out. Both saves answered ok.
    #[tokio::test]
    async fn an_entry_that_is_no_host_is_refused_and_changes_nothing() {
        let settings = RuntimeSettings::new();
        let before = settings
            .update(RuntimeSettingsUpdate {
                excluded_scope_patterns: Some(vec!["old.example.com".to_string()]),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        for (entry, named) in [
            ("192.0.2.0/24", "192.0.2.0/24"),
            ("a.example.com 192.0.2.0/24", "192.0.2.0/24"),
            ("192.0.2.0/255.255.255.0", "192.0.2.0/255.255.255.0"),
            ("[2001:db8::]/32", "[2001:db8::]/32"),
            ("2001:db8::/32", "2001:db8::/32"),
            ("/admin", "/admin"),
            ("https://user:pass@/admin", "https:///admin"),
            ("https://user:pass@192.0.2.0 192.0.2.0/24", "192.0.2.0/24"),
            ("a.example.com;b.example.com", "a.example.com;b.example.com"),
            ("example.com:443:80", "example.com:443:80"),
            (".", "."),
            (" , ", "an empty entry"),
            ("", "an empty entry"),
        ] {
            let error = settings
                .update(RuntimeSettingsUpdate {
                    scope_patterns: Some(vec!["*.example.com".to_string()]),
                    excluded_scope_patterns: Some(vec![entry.to_string()]),
                    ..RuntimeSettingsUpdate::default()
                })
                .await
                .expect_err(entry)
                .to_string();
            assert_eq!(
                error,
                format!(
                    "Not a host: {named}. Give host names, addresses or patterns such as *.example.com."
                )
            );
        }
        let error = super::scope_hosts(&["192.0.2.0/24".to_string(), "/admin".to_string()])
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("Not a host: 192.0.2.0/24, /admin. "),
            "{error}"
        );
        let after = settings.snapshot().await;
        assert_eq!(after.scope_patterns, before.scope_patterns);
        assert_eq!(after.excluded_scope_patterns, ["old.example.com"]);

        // An address in a URL has a path, not a prefix length.
        for entry in ["http://192.0.2.1/24", "192.0.2.1/", "192.0.2.1:8080/api/*"] {
            assert_eq!(
                super::scope_hosts(&[entry.to_string()]).unwrap(),
                [entry
                    .trim_start_matches("http://")
                    .split(['/', ':'])
                    .next()
                    .unwrap()]
            );
        }
    }

    // Out of scope with block on, `bücher.example.com` was still reached: a
    // browser asks for it by its xn-- name.
    #[tokio::test]
    async fn a_name_that_is_not_ascii_is_the_host_a_browser_asks_for() {
        let settings = RuntimeSettings::new();
        let snapshot = settings
            .update(RuntimeSettingsUpdate {
                excluded_scope_patterns: Some(vec![
                    "https://Bücher.example.com/a, *.한글.example.com".to_string(),
                ]),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        assert_eq!(
            snapshot.excluded_scope_patterns,
            ["xn--bcher-kva.example.com", "*.xn--bj0bj06e.example.com"]
        );
        assert!(!settings.is_in_scope("xn--bcher-kva.example.com:443").await);
        // Such letters beside a `*` have no xn-- form, so no host could match.
        assert!(super::scope_hosts(&["bü*.example.com".to_string()]).is_err());

        // A list saved before this holds the name as it was typed.
        let settings = RuntimeSettings::from_snapshot(RuntimeSettingsSnapshot {
            excluded_scope_patterns: vec!["bücher.example.com".to_string()],
            ..RuntimeSettingsSnapshot::default()
        });
        assert!(!settings.is_in_scope("xn--bcher-kva.example.com").await);
    }

    // An empty Scope lets every host in, so a saved list loads whatever is in it.
    #[tokio::test]
    async fn a_saved_scope_list_loads_whatever_is_in_it() {
        let load = |saved: Vec<String>| {
            RuntimeSettingsSnapshot {
                excluded_scope_patterns: saved,
                ..RuntimeSettingsSnapshot::default()
            }
            .sanitized_for_load()
            .excluded_scope_patterns
        };
        assert_eq!(
            load(vec![
                "a.example.com, b.example.com".to_string(),
                "a;b.example.com".to_string(),
                "*.example.net".to_string(),
            ]),
            [
                "a.example.com",
                "b.example.com",
                "a;b.example.com",
                "*.example.net"
            ]
        );
        // Split, this one is past the limit. It stays as it was saved.
        let mut full: Vec<String> = (1..super::MAX_RUNTIME_PATTERN_ENTRIES)
            .map(|index| format!("host-{index}.example.com"))
            .collect();
        full.push("a.example.com, b.example.com".to_string());
        assert_eq!(load(full.clone()), full);
    }

    #[tokio::test]
    async fn runtime_settings_clears_boast_token_on_load() {
        let settings = RuntimeSettings::from_snapshot(RuntimeSettingsSnapshot {
            oast_provider: crate::oast::OastProvider::Boast,
            oast_token: "unused-token".to_string(),
            ..RuntimeSettingsSnapshot::default()
        });

        assert!(settings.snapshot().await.oast_token.is_empty());
    }

    #[tokio::test]
    async fn runtime_settings_rejects_boast_token_updates() {
        let settings = RuntimeSettings::new();
        let error = settings
            .update(RuntimeSettingsUpdate {
                oast_provider: Some(crate::oast::OastProvider::Boast),
                oast_token: Some("manual-token".to_string()),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap_err();

        assert!(error.to_string().contains("BOAST provider"));
        let snapshot = settings.snapshot().await;
        assert_eq!(snapshot.oast_provider, crate::oast::OastProvider::Custom);
        assert!(snapshot.oast_token.is_empty());
    }

    #[tokio::test]
    async fn runtime_settings_accepts_empty_boast_token_update() {
        let settings = RuntimeSettings::new();
        let snapshot = settings
            .update(RuntimeSettingsUpdate {
                oast_provider: Some(crate::oast::OastProvider::Boast),
                oast_token: Some(String::new()),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();

        assert_eq!(snapshot.oast_provider, crate::oast::OastProvider::Boast);
        assert!(snapshot.oast_token.is_empty());
    }

    #[tokio::test]
    async fn runtime_settings_clears_stale_oast_token_on_provider_change() {
        let settings = RuntimeSettings::from_snapshot(RuntimeSettingsSnapshot {
            oast_provider: crate::oast::OastProvider::Custom,
            oast_token: "stale-token".to_string(),
            ..RuntimeSettingsSnapshot::default()
        });
        let snapshot = settings
            .update(RuntimeSettingsUpdate {
                oast_provider: Some(crate::oast::OastProvider::Interactsh),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();

        assert_eq!(
            snapshot.oast_provider,
            crate::oast::OastProvider::Interactsh
        );
        assert!(snapshot.oast_token.is_empty());
    }

    #[tokio::test]
    async fn runtime_settings_keeps_real_oast_token_on_provider_change() {
        let settings = RuntimeSettings::from_snapshot(RuntimeSettingsSnapshot {
            oast_provider: crate::oast::OastProvider::Custom,
            oast_token: "old-token".to_string(),
            ..RuntimeSettingsSnapshot::default()
        });
        let snapshot = settings
            .update(RuntimeSettingsUpdate {
                oast_provider: Some(crate::oast::OastProvider::Interactsh),
                oast_token: Some("new-token".to_string()),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();

        assert_eq!(
            snapshot.oast_provider,
            crate::oast::OastProvider::Interactsh
        );
        assert_eq!(snapshot.oast_token, "new-token");
    }

    #[tokio::test]
    async fn runtime_settings_rejects_out_of_range_oast_polling_interval() {
        let settings = RuntimeSettings::new();
        let error = settings
            .update(RuntimeSettingsUpdate {
                oast_polling_interval_secs: Some(0),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap_err();

        assert!(error.to_string().contains("OAST polling interval"));
        assert_eq!(settings.snapshot().await.oast_polling_interval_secs, 5);

        let error = settings
            .update(RuntimeSettingsUpdate {
                oast_polling_interval_secs: Some(u64::MAX),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("OAST polling interval"));
        assert_eq!(settings.snapshot().await.oast_polling_interval_secs, 5);
    }

    #[tokio::test]
    async fn runtime_settings_rejects_oversized_durable_fields() {
        let settings = RuntimeSettings::new();
        let error = settings
            .update(RuntimeSettingsUpdate {
                scope_patterns: Some(vec!["x".repeat(super::MAX_RUNTIME_PATTERN_BYTES + 1)]),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("scope pattern"));

        let error = settings
            .update(RuntimeSettingsUpdate {
                passthrough_hosts: Some(vec![
                    "example.test".to_string();
                    super::MAX_RUNTIME_PATTERN_ENTRIES + 1
                ]),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("passthrough host list"));

        let error = settings
            .update(RuntimeSettingsUpdate {
                intercept_enabled: Some(true),
                oast_server_url: Some("x".repeat(super::MAX_RUNTIME_TEXT_FIELD_BYTES + 1)),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("OAST server URL"));
        assert!(!settings.snapshot().await.intercept_enabled);
    }

    #[tokio::test]
    async fn runtime_settings_keeps_oast_token_on_redaction_sentinel() {
        let settings = RuntimeSettings::new();
        settings
            .update(RuntimeSettingsUpdate {
                oast_token: Some("real-secret".to_string()),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        let snapshot = settings
            .update(RuntimeSettingsUpdate {
                oast_token: Some(OAST_TOKEN_REDACTION.to_string()),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();

        assert_eq!(snapshot.oast_token, "real-secret");
    }

    #[tokio::test]
    async fn upstream_bypass_hosts_ride_on_the_proxy_and_survive_its_replacement() {
        let settings = RuntimeSettings::new();
        settings
            .update(RuntimeSettingsUpdate {
                upstream_bypass_hosts: Some(vec![
                    "https://Direct.TEST:8443/path".to_string(),
                    "*.lan.test".to_string(),
                ]),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();
        // The UI and the CLI replace the whole proxy object; the list must stay.
        settings
            .update(RuntimeSettingsUpdate {
                upstream_proxy: Some(crate::upstream_proxy::UpstreamProxy {
                    enabled: true,
                    url: "http://127.0.0.1:8081".to_string(),
                    ..Default::default()
                }),
                ..RuntimeSettingsUpdate::default()
            })
            .await
            .unwrap();

        let proxy = settings.upstream_proxy().await;
        assert_eq!(proxy.bypass_hosts, vec!["direct.test", "*.lan.test"]);
        assert!(proxy.bypasses("direct.test:443"));
        assert!(proxy.bypasses("api.lan.test"));
        assert!(!proxy.bypasses("example.com"));

        // Kept out of the proxy's own JSON, which an older Sniper reads with
        // deny_unknown_fields.
        let json = serde_json::to_value(settings.snapshot().await).unwrap();
        assert_eq!(
            json["upstream_bypass_hosts"],
            serde_json::json!(["direct.test", "*.lan.test"])
        );
        assert!(json["upstream_proxy"].get("bypass_hosts").is_none());
    }

    #[tokio::test]
    async fn connect_elsewhere_is_kept_beside_the_proxy_and_checked() {
        let settings = RuntimeSettings::new();
        let set = |entries: &[(&str, &str)]| {
            let entry = |(host, server): &(&str, &str)| ConnectElsewhere {
                host: host.to_string(),
                server: server.to_string(),
            };
            settings.update(RuntimeSettingsUpdate {
                connect_elsewhere: Some(entries.iter().map(entry).collect()),
                ..RuntimeSettingsUpdate::default()
            })
        };
        let entries = [
            ("https://App.example.com:8443/path", " 192.0.2.10 "),
            ("*.example.com", "Staging.example.com:08443"),
            ("six.example.com", "[2001:DB8::1]:443"),
        ];
        set(&entries).await.unwrap();
        // The UI and the CLI replace the whole proxy object; the list must stay.
        let update = RuntimeSettingsUpdate {
            upstream_proxy: Some(crate::upstream_proxy::UpstreamProxy::default()),
            ..RuntimeSettingsUpdate::default()
        };
        settings.update(update).await.unwrap();
        for refused in [
            ("app.example.com", ""),
            ("app.example.com", "https://staging.example.com"),
            ("app.example.com", "user:secret@staging.example.com"),
            ("app.example.com", "*.example.com"),
            ("app.example.com", "192.0.2.10:0"),
            ("app.example.com", "192.0.2.10:99999"),
            ("", "192.0.2.10"),
        ] {
            let error = set(&[refused]).await.unwrap_err().to_string();
            assert!(!error.contains("secret"), "{error}");
        }

        // Kept out of the proxy's own JSON, which an older Sniper reads with
        // deny_unknown_fields.
        let snapshot = settings.snapshot().await;
        let json = serde_json::to_value(&snapshot).unwrap();
        let kept = serde_json::json!([
            { "host": "app.example.com", "server": "192.0.2.10" },
            { "host": "*.example.com", "server": "staging.example.com:8443" },
            { "host": "six.example.com", "server": "[2001:db8::1]:443" },
        ]);
        assert_eq!(json["connect_elsewhere"], kept);
        assert!(json["upstream_proxy"].get("connect_elsewhere").is_none());
        let proxy = settings.upstream_proxy().await;
        assert_eq!(proxy.connect_elsewhere, snapshot.connect_elsewhere);

        // A file without the list has none, and an entry that a later Sniper
        // wrote in its own way does not lead anywhere here.
        let mut saved = json;
        saved["connect_elsewhere"][0]["server"] = "tls://192.0.2.10".into();
        let load = |saved: serde_json::Value| {
            let read: RuntimeSettingsSnapshot = serde_json::from_value(saved).unwrap();
            read.sanitized_for_load().connect_elsewhere.len()
        };
        assert_eq!(load(saved.clone()), 2);
        saved.as_object_mut().unwrap().remove("connect_elsewhere");
        assert_eq!(load(saved), 0);
    }

    #[tokio::test]
    async fn scope_decides_the_destination_only_while_it_blocks() {
        let settings = RuntimeSettings::new();
        let set = |include: &[&str], exclude: &[&str], block: Option<bool>| {
            let list = |hosts: &[&str]| Some(hosts.iter().map(|host| host.to_string()).collect());
            settings.update(RuntimeSettingsUpdate {
                scope_patterns: list(include),
                excluded_scope_patterns: list(exclude),
                block_out_of_scope: block,
                ..RuntimeSettingsUpdate::default()
            })
        };
        let blocked = |host: &'static str| {
            let settings = &settings;
            async move {
                let proxy = settings.upstream_proxy().await;
                proxy.check_destination(host).is_err()
            }
        };
        set(&["*.example.com"], &[], None).await.unwrap();
        assert!(!blocked("other.test").await, "off until it is turned on");
        set(&[], &[], Some(true)).await.unwrap();
        assert!(!blocked("other.test").await, "no Scope, no outside");

        set(&["*.example.com"], &["log.example.com"], None)
            .await
            .unwrap();
        for host in ["other.test", "other.test:8443", "log.example.com", ""] {
            assert!(blocked(host).await, "{host}");
        }
        for host in ["example.com", "API.example.com:8443", "sniper", "sniper:80"] {
            assert!(!blocked(host).await, "{host}");
        }
        let proxy = settings.upstream_proxy().await;
        let error = proxy.connect("other.test", 443).await.unwrap_err();
        assert!(error.is::<crate::upstream_proxy::OutsideScope>());

        // Beside the chain and not in its JSON, like the bypass list.
        let json = serde_json::to_value(settings.snapshot().await).unwrap();
        assert_eq!(json["block_out_of_scope"], true);
        assert!(json["upstream_proxy"].get("blocks_outside").is_none());
    }
}
