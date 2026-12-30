//! The template library: one release of the community templates, downloaded
//! or imported by the operator and kept under `<data_dir>/templates/` for
//! every session, like Burp's BCheck library.
//!
//! - `templates.json` — which release is installed, and which passive
//!   templates the operator turned on (none until they do).
//! - `bundle-<sha>.ndjson` — every template's text, written once per import
//!   and read back by offset. Archive paths are only labels: nothing from an
//!   archive ever becomes a file name.
//! - `index-<sha>-e<engine>.json` — what each template is and whether Sniper
//!   can run it. Derived, and rebuilt when the engine changes.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
    time::Duration,
};

use anyhow::{anyhow, bail, Context, Result};
use axum::{
    body::Bytes,
    extract::{Path as AxumPath, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::{
    active::{self, ActiveTemplate},
    engine::{self, CompiledTemplate, PassiveSet},
    model::{self, PassiveKind},
    ENGINE_VERSION,
};
use crate::state::AppState;

const REPOSITORY: &str = "https://github.com/projectdiscovery/nuclei-templates";
const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/projectdiscovery/nuclei-templates/releases/latest";
const MAIN_BRANCH_API: &str =
    "https://api.github.com/repos/projectdiscovery/nuclei-templates/branches/main";
pub const LICENSE: &str = "MIT";
/// The same cap as an API request body, so a download and an upload of the
/// same archive are held to the same size.
pub const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 100_000;
const MAX_TEMPLATES: usize = 30_000;
const MAX_SKIPPED_FILES: usize = 20;
/// The largest payload file in a release is about 2 MiB.
const MAX_HELPER_BYTES: usize = 8 * 1024 * 1024;
const MAX_HELPERS: usize = 10_000;
const MAX_CHECKSUMS_BYTES: usize = 64 * 1024;
/// Passive evaluations that may run at once. A capture burst beyond it skips
/// template evaluation rather than wait inside a proxy task, which would hold
/// the session busy.
const PASSIVE_PERMITS: usize = 4;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the daily update waits after it last asked GitHub, or after a
/// library arrived, before it asks again.
const DAILY_UPDATE_EVERY: chrono::Duration = chrono::Duration::hours(24);
/// How often the daily update looks whether it is due, and how long after
/// launch it first looks: once the library has loaded and startup is done.
const DAILY_UPDATE_LOOK: Duration = Duration::from_secs(60 * 60);
const DAILY_UPDATE_FIRST_LOOK: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LibraryInfo {
    /// The release tag, `main` for the newest commit on main, or `imported`
    /// for an archive the operator supplied.
    pub tag: String,
    /// `github` or `import`.
    pub source: String,
    pub sha256: String,
    /// The archive matched the SHA-256 the release publishes.
    pub verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// When main's commit was made, for a library taken from main.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed_at: Option<DateTime<Utc>>,
    pub imported_at: DateTime<Utc>,
    pub templates: usize,
    pub bundle: String,
}

impl LibraryInfo {
    /// What the library follows: main for a commit taken from main, else the
    /// releases (an imported archive is checked against the latest release).
    fn channel(&self) -> Channel {
        if self.tag == "main" {
            Channel::Main
        } else {
            Channel::Release
        }
    }

    /// Whether this is the release tag, or the main commit, GitHub names as
    /// the newest.
    fn is_current(&self, newest: &str) -> bool {
        match self.channel() {
            Channel::Main => self.commit.as_deref() == Some(newest),
            Channel::Release => self.tag == newest,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Manifest {
    #[serde(default)]
    library: Option<LibraryInfo>,
    #[serde(default)]
    passive_enabled: Vec<String>,
    /// Templates that must send requests, turned on for the auto scan.
    #[serde(default)]
    auto_enabled: Vec<String>,
    /// Whether a library GitHub served updates itself once a day. None, as in
    /// a manifest written before the switch existed, reads as on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_update: Option<bool>,
    /// When the daily update last asked GitHub, and why that failed if it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checked_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    check_error: Option<String>,
}

impl Manifest {
    fn auto_update(&self) -> bool {
        self.auto_update.unwrap_or(true)
    }

    /// Whether the daily update should ask GitHub now: for a library GitHub
    /// served, with the switch on, a day after it last asked or the library
    /// arrived. An imported archive is left alone: it may be pinned, or on a
    /// network without GitHub.
    fn update_due(&self, now: DateTime<Utc>) -> bool {
        let Some(info) = self.library.as_ref().filter(|info| info.source == "github") else {
            return false;
        };
        let last = self
            .checked_at
            .map_or(info.imported_at, |checked| checked.max(info.imported_at));
        self.auto_update() && now - last >= DAILY_UPDATE_EVERY
    }

    /// Whether a template is turned on: to check captured traffic when it
    /// can, else for the auto scan to send.
    fn is_on(&self, id: &str) -> bool {
        self.passive_enabled.iter().any(|on| on == id)
            || self.auto_enabled.iter().any(|on| on == id)
    }

    /// Lists each template turned on by what it is among `templates`, which a
    /// new release, or a Sniper that reads them differently, can change: in
    /// the other list it would show as on, do nothing, and not turn off. One
    /// that is gone or cannot run any more is off.
    fn keep_on(&mut self, templates: &[TemplateMeta]) {
        let on: HashSet<String> = self
            .passive_enabled
            .drain(..)
            .chain(self.auto_enabled.drain(..))
            .collect();
        for meta in templates.iter().filter(|meta| on.contains(&meta.id)) {
            if meta.passive_supported {
                self.passive_enabled.push(meta.id.clone());
            } else if auto_capable(meta) {
                self.auto_enabled.push(meta.id.clone());
            }
        }
        self.passive_enabled.sort();
        self.auto_enabled.sort();
    }
}

/// What the auto scan sends: a template that cannot judge captured traffic
/// and must send its own requests.
fn auto_capable(meta: &TemplateMeta) -> bool {
    meta.active_supported && !meta.passive_supported
}

/// One template in the index: enough to list and filter it. Its text stays
/// in the bundle until someone opens it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TemplateMeta {
    pub id: String,
    pub path: String,
    pub offset: u64,
    pub len: u64,
    pub name: String,
    pub severity: String,
    pub authors: Vec<String>,
    pub tags: Vec<String>,
    pub cve: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cvss_score: Option<f64>,
    pub protocol: String,
    /// `global` or `base_url_get` when the template can judge captured
    /// traffic without sending anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passive: Option<String>,
    pub passive_supported: bool,
    pub active_supported: bool,
    /// Requests one Template Scan run sends to a target, redirects aside;
    /// 0 when it cannot run actively.
    #[serde(default)]
    pub requests: usize,
    /// Why it cannot run: the passive reasons for a passive-shaped template,
    /// the active ones otherwise.
    pub reasons: Vec<String>,
    pub risks: Vec<String>,
    /// A scan sends it only where the session has an Interactsh server.
    #[serde(default)]
    pub oast: bool,
}

/// Where a payload file sits in the bundle.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct HelperRow {
    path: String,
    offset: u64,
    len: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct IndexFile {
    engine: u32,
    sha256: String,
    templates: Vec<TemplateMeta>,
    /// Each template's description and references, lowercase, in the
    /// templates' order.
    #[serde(default)]
    about: Vec<String>,
    #[serde(default)]
    helpers: Vec<HelperRow>,
    #[serde(default)]
    duplicates: usize,
    #[serde(flatten)]
    skipped: Skipped,
}

/// The template files that are not in the library.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Skipped {
    #[serde(rename = "skipped", default)]
    count: usize,
    /// The first of them, each with why. None in an index of an older version.
    #[serde(
        rename = "skipped_files",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    files: Vec<String>,
}

impl Skipped {
    fn add(&mut self, path: &str, why: &str) {
        self.count += 1;
        if self.files.len() < MAX_SKIPPED_FILES {
            // An ID that is none is quoted, however long it is.
            let file = format!("{path}: {why}");
            self.files.push(file.chars().take(300).collect());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Loading,
    Idle,
    Downloading,
    Importing,
    Failed,
}

#[derive(Clone, Debug)]
struct Task {
    state: TaskState,
    error: Option<String>,
    received_bytes: Option<u64>,
    /// While importing: templates checked so far, out of how many.
    checked: Option<(u64, u64)>,
    latest: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct LibraryStatus {
    pub state: TaskState,
    pub library: Option<LibraryInfo>,
    pub templates: usize,
    pub http: usize,
    pub passive_supported: usize,
    pub active_supported: usize,
    pub passive_enabled: usize,
    pub auto_enabled: usize,
    /// Responses whose template evaluation was skipped under load; Rescan
    /// covers them.
    pub passive_skipped_under_load: u64,
    pub duplicates: usize,
    #[serde(flatten)]
    pub skipped: Skipped,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub received_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
    /// Whether a library GitHub served updates itself once a day.
    pub auto_update: bool,
    /// When the daily update last asked GitHub, and why that failed if it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_error: Option<String>,
    pub repository: &'static str,
    pub license: &'static str,
}

#[derive(Default)]
struct Loaded {
    manifest: Manifest,
    index: Arc<Vec<TemplateMeta>>,
    /// What the search reads besides the index, in its order: a flaw known by
    /// a nickname (React2Shell, WP2Shell) may name it only in its description
    /// or a reference. Kept out of `TemplateMeta` so the list does not carry it.
    about: Vec<String>,
    /// The release's payload files by path, which scans compile with.
    helpers: Arc<HashMap<String, String>>,
    by_id: HashMap<String, usize>,
    duplicates: usize,
    skipped: Skipped,
}

pub struct TemplateLibrary {
    dir: PathBuf,
    loaded: RwLock<Loaded>,
    passive: RwLock<Option<Arc<PassiveSet>>>,
    /// Compiled passive templates by id, so turning one on does not compile
    /// the others again.
    compiled: Mutex<HashMap<String, Arc<CompiledTemplate>>>,
    task: Mutex<Task>,
    /// Serializes manifest writes: a passive toggle against an import.
    writer: Mutex<()>,
    permits: Arc<Semaphore>,
    skipped_under_load: AtomicU64,
}

pub enum Source {
    GitHub {
        tag: String,
        expected_sha256: String,
    },
    /// The newest commit on main. Templates land there weeks before a release,
    /// a critical CVE among them, but main publishes no checksum: the archive
    /// must be the commit GitHub named.
    Main {
        commit: String,
        committed_at: Option<DateTime<Utc>>,
    },
    Import,
}

/// What a download takes from GitHub.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    #[default]
    Release,
    Main,
}

fn index_file_name(sha256: &str) -> String {
    format!("index-{}-e{ENGINE_VERSION}.json", &sha256[..16])
}

fn bundle_file_name(sha256: &str) -> String {
    format!("bundle-{}.ndjson", &sha256[..16])
}

impl TemplateLibrary {
    /// Loads the library in the background: the index can take seconds to
    /// rebuild, and startup must not wait for it.
    pub fn load(data_dir: &Path) -> Arc<Self> {
        let library = Arc::new(Self::empty(data_dir));
        let background = Arc::clone(&library);
        let spawned = std::thread::Builder::new()
            .name("template-library".into())
            .spawn(move || background.load_blocking());
        if spawned.is_err() {
            library.set_task(TaskState::Failed, Some("could not start the loader".into()));
        }
        library
    }

    fn empty(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("templates"),
            loaded: RwLock::new(Loaded::default()),
            passive: RwLock::new(None),
            compiled: Mutex::new(HashMap::new()),
            task: Mutex::new(Task {
                state: TaskState::Loading,
                error: None,
                received_bytes: None,
                checked: None,
                latest: None,
            }),
            writer: Mutex::new(()),
            permits: Arc::new(Semaphore::new(PASSIVE_PERMITS)),
            skipped_under_load: AtomicU64::new(0),
        }
    }

    fn set_task(&self, state: TaskState, error: Option<String>) {
        let mut task = self.task.lock().unwrap();
        task.state = state;
        task.error = error;
        if state != TaskState::Downloading {
            task.received_bytes = None;
        }
        if state != TaskState::Importing {
            task.checked = None;
        }
    }

    fn manifest_path(&self) -> PathBuf {
        self.dir.join("templates.json")
    }

    fn load_blocking(&self) {
        match self.load_from_disk() {
            Ok(()) => self.set_task(TaskState::Idle, None),
            Err(error) => {
                tracing::warn!(%error, "template library could not be loaded");
                self.set_task(TaskState::Failed, Some(format!("{error:#}")));
            }
        }
    }

    fn load_from_disk(&self) -> Result<()> {
        let mut manifest = match fs::read(self.manifest_path()) {
            Ok(bytes) => match serde_json::from_slice::<Manifest>(&bytes) {
                Ok(manifest) => manifest,
                Err(_) => {
                    // A corrupt manifest must not take the library down for
                    // good; it is kept aside for a look and replaced.
                    let aside = self
                        .dir
                        .join(format!(".templates.corrupt-{}.json", uuid::Uuid::new_v4()));
                    let _ = crate::platform::rename(self.manifest_path(), aside);
                    Manifest::default()
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Manifest::default(),
            Err(error) => return Err(error).context("reading templates.json"),
        };
        let (built, helpers) = match &manifest.library {
            Some(info) => self.read_or_rebuild_index(info)?,
            None => (BuiltIndex::default(), HashMap::new()),
        };
        manifest.keep_on(&built.templates);
        self.install(manifest, built, helpers);
        self.rebuild_passive();
        self.remove_orphans();
        Ok(())
    }

    fn read_or_rebuild_index(
        &self,
        info: &LibraryInfo,
    ) -> Result<(BuiltIndex, HashMap<String, String>)> {
        let path = self.dir.join(index_file_name(&info.sha256));
        let bundle = self.dir.join(&info.bundle);
        if let Ok(bytes) = fs::read(&path) {
            if let Ok(index) = serde_json::from_slice::<IndexFile>(&bytes) {
                if index.engine == ENGINE_VERSION && index.sha256 == info.sha256 {
                    let helpers = read_helpers(&bundle, &index.helpers)?;
                    let built = BuiltIndex {
                        templates: index.templates,
                        about: index.about,
                        helpers: index.helpers,
                        duplicates: index.duplicates,
                        skipped: index.skipped,
                    };
                    return Ok((built, helpers));
                }
            }
        }
        // The engine changed, or the index is gone: classify the bundle again.
        let mut entries = Vec::new();
        let mut rows = Vec::new();
        let mut helpers = HashMap::new();
        let bundle = fs::read(bundle).context("reading the template bundle")?;
        let mut offset = 0u64;
        for line in bundle.split_inclusive(|byte| *byte == b'\n') {
            let length = line.len() as u64;
            let row: BundleRow =
                serde_json::from_slice(line).context("reading the template bundle")?;
            if row.path.ends_with(".yaml") {
                entries.push((row.path, row.yaml, offset, length));
            } else {
                rows.push(HelperRow {
                    path: row.path.clone(),
                    offset,
                    len: length,
                });
                helpers.insert(row.path, row.yaml);
            }
            offset += length;
        }
        let mut built = index_entries(entries, &helpers, Skipped::default(), &|_, _| {});
        built.helpers = rows;
        write_index(&self.dir, &info.sha256, &built)?;
        Ok((built, helpers))
    }

    fn install(&self, manifest: Manifest, built: BuiltIndex, helpers: HashMap<String, String>) {
        let by_id = built
            .templates
            .iter()
            .enumerate()
            .map(|(position, meta)| (meta.id.clone(), position))
            .collect();
        *self.loaded.write().unwrap() = Loaded {
            manifest,
            index: Arc::new(built.templates),
            about: built.about,
            helpers: Arc::new(helpers),
            by_id,
            duplicates: built.duplicates,
            skipped: built.skipped,
        };
    }

    /// Deletes bundles and indexes no manifest refers to: what a crash between
    /// writing a new release and committing it leaves behind.
    fn remove_orphans(&self) {
        let keep: HashSet<String> = {
            let loaded = self.loaded.read().unwrap();
            loaded
                .manifest
                .library
                .iter()
                .flat_map(|info| [info.bundle.clone(), index_file_name(&info.sha256)])
                .collect()
        };
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let ours = (name.starts_with("bundle-") && name.ends_with(".ndjson"))
                || (name.starts_with("index-") && name.ends_with(".json"))
                || name.contains(".tmp-");
            if ours && !keep.contains(&name) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    pub fn status(&self) -> LibraryStatus {
        let task = self.task.lock().unwrap().clone();
        let loaded = self.loaded.read().unwrap();
        let index = &loaded.index;
        LibraryStatus {
            state: task.state,
            library: loaded.manifest.library.clone(),
            templates: index.len(),
            http: index.iter().filter(|meta| meta.protocol == "http").count(),
            passive_supported: index.iter().filter(|meta| meta.passive_supported).count(),
            active_supported: index.iter().filter(|meta| meta.active_supported).count(),
            passive_enabled: loaded.manifest.passive_enabled.len(),
            auto_enabled: loaded.manifest.auto_enabled.len(),
            passive_skipped_under_load: self.skipped_under_load.load(Ordering::Relaxed),
            duplicates: loaded.duplicates,
            skipped: loaded.skipped.clone(),
            error: task.error,
            received_bytes: task.received_bytes,
            checked: task.checked.map(|(done, _)| done),
            check_total: task.checked.map(|(_, total)| total),
            latest: task.latest,
            auto_update: loaded.manifest.auto_update(),
            checked_at: loaded.manifest.checked_at,
            check_error: loaded.manifest.check_error.clone(),
            repository: REPOSITORY,
            license: LICENSE,
        }
    }

    /// Turns the daily update on or off.
    pub fn set_auto_update(&self, enabled: bool) -> Result<()> {
        self.change_manifest(|manifest| manifest.auto_update = Some(enabled))
    }

    /// Notes when the daily update asked GitHub, and why that failed if it did.
    fn record_check(&self, at: DateTime<Utc>, error: Option<String>) -> Result<()> {
        self.change_manifest(|manifest| {
            manifest.checked_at = Some(at);
            manifest.check_error = error;
        })
    }

    fn change_manifest(&self, change: impl FnOnce(&mut Manifest)) -> Result<()> {
        let _writer = self.writer.lock().unwrap();
        let mut manifest = self.loaded.read().unwrap().manifest.clone();
        change(&mut manifest);
        fs::create_dir_all(&self.dir).context("creating the templates directory")?;
        crate::session::write_json(&self.manifest_path(), &manifest)?;
        self.loaded.write().unwrap().manifest = manifest;
        Ok(())
    }

    /// The enabled passive templates, compiled; None when none are enabled.
    pub fn passive_set(&self) -> Option<Arc<PassiveSet>> {
        self.passive.read().unwrap().clone()
    }

    /// A permit for one passive evaluation, or None under load.
    pub fn try_passive_permit(&self) -> Option<OwnedSemaphorePermit> {
        let permit = Arc::clone(&self.permits).try_acquire_owned().ok();
        if permit.is_none() {
            self.skipped_under_load.fetch_add(1, Ordering::Relaxed);
        }
        permit
    }

    fn read_text(&self, meta: &TemplateMeta) -> Result<String> {
        let bundle = {
            let loaded = self.loaded.read().unwrap();
            let info = loaded
                .manifest
                .library
                .as_ref()
                .ok_or_else(|| anyhow!("no library"))?;
            self.dir.join(&info.bundle)
        };
        let mut file = fs::File::open(bundle).context("opening the template bundle")?;
        file.seek(SeekFrom::Start(meta.offset))?;
        let mut line = vec![0; meta.len as usize];
        file.read_exact(&mut line)?;
        let row: BundleRow =
            serde_json::from_slice(&line).context("reading the template bundle")?;
        if row.path != meta.path {
            bail!("the template bundle does not match its index");
        }
        Ok(row.yaml)
    }

    fn rebuild_passive(&self) {
        let (enabled, index, by_id) = {
            let loaded = self.loaded.read().unwrap();
            (
                loaded.manifest.passive_enabled.clone(),
                Arc::clone(&loaded.index),
                loaded.by_id.clone(),
            )
        };
        let mut templates = Vec::new();
        for id in &enabled {
            let Some(meta) = by_id.get(id).map(|position| &index[*position]) else {
                continue;
            };
            if !meta.passive_supported {
                continue;
            }
            if let Some(compiled) = self.compiled.lock().unwrap().get(id) {
                templates.push(Arc::clone(compiled));
                continue;
            }
            let compiled = self.read_text(meta).ok().and_then(|text| {
                let parsed = model::parse(&text).ok()?;
                let classification = model::classify(&parsed);
                engine::compile_passive(&parsed, &classification).ok()
            });
            if let Some(compiled) = compiled {
                let compiled = Arc::new(compiled);
                self.compiled
                    .lock()
                    .unwrap()
                    .insert(id.clone(), Arc::clone(&compiled));
                templates.push(compiled);
            }
        }
        *self.passive.write().unwrap() =
            (!templates.is_empty()).then(|| Arc::new(PassiveSet::new(templates)));
    }

    /// Turns passive templates on or off. Ids that are not passive-capable
    /// are ignored and counted. Returns how many are enabled afterwards.
    pub fn set_passive(&self, ids: &[String], enabled: bool) -> Result<(usize, usize)> {
        let outcome = self.set_on(
            ids,
            enabled,
            |meta| meta.passive_supported,
            |manifest| &mut manifest.passive_enabled,
        )?;
        self.rebuild_passive();
        Ok(outcome)
    }

    /// Turns templates on or off for the auto scan; ids it would not send
    /// are ignored and counted. Returns how many are on afterwards.
    pub fn set_auto(&self, ids: &[String], enabled: bool) -> Result<(usize, usize)> {
        self.set_on(ids, enabled, auto_capable, |manifest| {
            &mut manifest.auto_enabled
        })
    }

    /// The templates the auto scan sends, in the order they were turned on.
    pub fn auto_selection(&self) -> Vec<TemplateMeta> {
        let loaded = self.loaded.read().unwrap();
        loaded
            .manifest
            .auto_enabled
            .iter()
            .filter_map(|id| {
                loaded
                    .by_id
                    .get(id)
                    .map(|position| &loaded.index[*position])
            })
            .filter(|meta| auto_capable(meta))
            .cloned()
            .collect()
    }

    fn set_on(
        &self,
        ids: &[String],
        enabled: bool,
        capable: fn(&TemplateMeta) -> bool,
        list: fn(&mut Manifest) -> &mut Vec<String>,
    ) -> Result<(usize, usize)> {
        let _writer = self.writer.lock().unwrap();
        let (mut manifest, ignored) = {
            let loaded = self.loaded.read().unwrap();
            let mut manifest = loaded.manifest.clone();
            let current = list(&mut manifest);
            let mut ignored = 0;
            for id in ids {
                let able = loaded
                    .by_id
                    .get(id)
                    .is_some_and(|position| capable(&loaded.index[*position]));
                if !able {
                    ignored += 1;
                    continue;
                }
                if enabled {
                    if !current.contains(id) {
                        current.push(id.clone());
                    }
                } else {
                    current.retain(|existing| existing != id);
                }
            }
            current.sort();
            (manifest, ignored)
        };
        crate::session::write_json(&self.manifest_path(), &manifest)?;
        let count = list(&mut manifest).len();
        self.loaded.write().unwrap().manifest = std::mem::take(&mut manifest);
        Ok((count, ignored))
    }

    /// Unpacks, classifies and installs an archive. Runs on a blocking thread.
    pub fn import_blocking(&self, bytes: &[u8], source: Source) -> Result<()> {
        let sha256 = crate::skill_status::sha256(bytes);
        let (tag, verified) = match &source {
            Source::GitHub {
                tag,
                expected_sha256,
            } => {
                if !sha256.eq_ignore_ascii_case(expected_sha256) {
                    bail!(
                        "the downloaded archive does not match the SHA-256 the release publishes"
                    );
                }
                (tag.clone(), true)
            }
            Source::Main { .. } => ("main".to_string(), false),
            Source::Import => ("imported".to_string(), false),
        };
        let unpacked = unpack(bytes)?;
        let (commit, committed_at) = match &source {
            Source::Main {
                commit,
                committed_at,
            } => {
                if unpacked
                    .commit
                    .as_deref()
                    .is_some_and(|found| !found.eq_ignore_ascii_case(commit))
                {
                    bail!("the archive is not the commit GitHub named for main");
                }
                (Some(commit.clone()), *committed_at)
            }
            _ => (unpacked.commit.clone(), None),
        };
        let mut offset = 0u64;
        let mut lines = Vec::with_capacity(unpacked.files.len() + unpacked.helpers.len());
        let mut entries = Vec::with_capacity(unpacked.files.len());
        for (path, yaml) in unpacked.files {
            let mut line = serde_json::to_vec(&BundleRow {
                path: path.clone(),
                yaml: yaml.clone(),
            })?;
            line.push(b'\n');
            entries.push((path, yaml, offset, line.len() as u64));
            offset += line.len() as u64;
            lines.push(line);
        }
        // Payload files follow the templates in the same bundle.
        let mut rows = Vec::with_capacity(unpacked.helpers.len());
        let mut helpers = HashMap::with_capacity(unpacked.helpers.len());
        for (path, text) in unpacked.helpers {
            let mut line = serde_json::to_vec(&BundleRow {
                path: path.clone(),
                yaml: text.clone(),
            })?;
            line.push(b'\n');
            rows.push(HelperRow {
                path: path.clone(),
                offset,
                len: line.len() as u64,
            });
            offset += line.len() as u64;
            lines.push(line);
            helpers.insert(path, text);
        }
        let mut built = index_entries(entries, &helpers, unpacked.skipped, &|done, total| {
            self.task.lock().unwrap().checked = Some((done as u64, total as u64));
        });
        built.helpers = rows;
        fs::create_dir_all(&self.dir).context("creating the templates directory")?;
        let bundle = bundle_file_name(&sha256);
        write_atomically(&self.dir.join(&bundle), &lines.concat())?;
        write_index(&self.dir, &sha256, &built)?;
        let info = LibraryInfo {
            tag,
            source: match source {
                Source::GitHub { .. } | Source::Main { .. } => "github".into(),
                Source::Import => "import".into(),
            },
            sha256,
            verified,
            commit,
            committed_at,
            imported_at: Utc::now(),
            templates: built.templates.len(),
            bundle,
        };
        {
            let _writer = self.writer.lock().unwrap();
            let mut manifest = self.loaded.read().unwrap().manifest.clone();
            manifest.library = Some(info);
            manifest.keep_on(&built.templates);
            crate::session::write_json(&self.manifest_path(), &manifest)?;
            self.compiled.lock().unwrap().clear();
            self.install(manifest, built, helpers);
        }
        self.rebuild_passive();
        self.remove_orphans();
        Ok(())
    }

    pub fn list(&self, query: &ListQuery) -> ListPage {
        let loaded = self.loaded.read().unwrap();
        let enabled: HashSet<&str> = loaded
            .manifest
            .passive_enabled
            .iter()
            .chain(&loaded.manifest.auto_enabled)
            .map(String::as_str)
            .collect();
        let search = query
            .search
            .as_deref()
            .map(str::to_ascii_lowercase)
            .filter(|s| !s.is_empty());
        let severities: Vec<String> = split_list(query.severity.as_deref());
        let protocols: Vec<String> = split_list(query.protocol.as_deref());
        let tag = query
            .tag
            .as_deref()
            .map(str::to_ascii_lowercase)
            .filter(|s| !s.is_empty());
        let mut matching: Vec<&TemplateMeta> = loaded
            .index
            .iter()
            .enumerate()
            .filter(|(position, meta)| {
                search.as_ref().is_none_or(|needle| {
                    meta.id.to_ascii_lowercase().contains(needle)
                        || meta.name.to_ascii_lowercase().contains(needle)
                        || meta.path.to_ascii_lowercase().contains(needle)
                        || meta
                            .tags
                            .iter()
                            .any(|t| t.to_ascii_lowercase().contains(needle))
                        || meta
                            .cve
                            .iter()
                            .any(|c| c.to_ascii_lowercase().contains(needle))
                        || loaded
                            .about
                            .get(*position)
                            .is_some_and(|about| about.contains(needle))
                })
            })
            .map(|(_, meta)| meta)
            .filter(|meta| severities.is_empty() || severities.contains(&meta.severity))
            .filter(|meta| protocols.is_empty() || protocols.contains(&meta.protocol))
            .filter(|meta| {
                tag.as_ref()
                    .is_none_or(|tag| meta.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)))
            })
            .filter(|meta| match query.support.as_deref() {
                Some("passive") => meta.passive_supported,
                Some("active") => meta.active_supported,
                Some("unsupported") => !meta.passive_supported && !meta.active_supported,
                _ => true,
            })
            .filter(|meta| {
                query
                    .enabled
                    .is_none_or(|on| on == enabled.contains(meta.id.as_str()))
            })
            .collect();
        // Templates Sniper can run come first, so a list of everything does not
        // open on a page of code and flow templates it cannot.
        matching.sort_by_key(|meta| !(meta.passive_supported || meta.active_supported));
        if let Some(key) = query.sort.as_deref() {
            let descending = query.direction.as_deref() == Some("desc");
            let name = |meta: &TemplateMeta| {
                if meta.name.is_empty() {
                    &meta.id
                } else {
                    &meta.name
                }
                .to_lowercase()
            };
            let mode = |meta: &TemplateMeta| (!meta.passive_supported, !meta.active_supported);
            let tags = |meta: &TemplateMeta| meta.tags.join(", ").to_lowercase();
            // Stable, so templates that tie keep the default order.
            matching.sort_by(|a, b| {
                let order = match key {
                    "on" => enabled
                        .contains(b.id.as_str())
                        .cmp(&enabled.contains(a.id.as_str())),
                    "severity" => severity_rank(&a.severity).cmp(&severity_rank(&b.severity)),
                    "name" => name(a).cmp(&name(b)),
                    "mode" => mode(a).cmp(&mode(b)),
                    "tags" => tags(a).cmp(&tags(b)),
                    _ => std::cmp::Ordering::Equal,
                };
                if descending {
                    order.reverse()
                } else {
                    order
                }
            });
        }
        let total = matching.len();
        let offset = query.offset.unwrap_or(0);
        let limit = query.limit.unwrap_or(200).min(MAX_LIST_LIMIT);
        let items = matching
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|meta| ListItem {
                enabled: enabled.contains(meta.id.as_str()),
                meta: meta.clone(),
            })
            .collect();
        ListPage { total, items }
    }

    /// The templates a scan would send: those that can run actively among
    /// `ids`, or among what `filter` selects. The second value counts ids
    /// that are unknown or cannot run actively.
    pub fn active_selection(
        &self,
        ids: &[String],
        filter: Option<&ListQuery>,
    ) -> (Vec<TemplateMeta>, usize) {
        if let Some(filter) = filter {
            // `enabled` takes the templates turned on, as the list does.
            let query = ListQuery {
                support: Some("active".into()),
                limit: Some(MAX_LIST_LIMIT),
                offset: Some(0),
                ..filter.clone()
            };
            let metas = self.list(&query).items.into_iter().map(|item| item.meta);
            return (metas.collect(), 0);
        }
        let loaded = self.loaded.read().unwrap();
        let mut seen = HashSet::new();
        let mut metas = Vec::new();
        let mut ignored = 0;
        for id in ids {
            if !seen.insert(id.as_str()) {
                continue;
            }
            match loaded
                .by_id
                .get(id)
                .map(|position| &loaded.index[*position])
            {
                Some(meta) if meta.active_supported => metas.push(meta.clone()),
                _ => ignored += 1,
            }
        }
        (metas, ignored)
    }

    /// One template compiled for sending, read from the installed release. It
    /// fails when the release changed since `meta` was listed.
    pub fn compile_active(&self, meta: &TemplateMeta) -> Result<ActiveTemplate> {
        let text = self.read_text(meta)?;
        let parsed = model::parse(&text).map_err(|error| anyhow!("{}", error.code))?;
        let classification = model::classify(&parsed);
        let helpers = Arc::clone(&self.loaded.read().unwrap().helpers);
        active::compile_active(&parsed, &classification, &helpers)
            .map_err(|error| anyhow!("{}", error.0))
    }

    /// The installed release as a scan records it: tag and archive hash.
    pub fn release_label(&self) -> Option<String> {
        let loaded = self.loaded.read().unwrap();
        loaded
            .manifest
            .library
            .as_ref()
            .map(|info| format!("{} ({})", info.tag, &info.sha256[..12]))
    }

    /// Every id the query selects, for turning a filtered list on at once.
    pub fn select_ids(&self, query: &ListQuery) -> Vec<String> {
        let unlimited = ListQuery {
            limit: Some(MAX_LIST_LIMIT),
            offset: Some(0),
            ..query.clone()
        };
        self.list(&unlimited)
            .items
            .into_iter()
            .map(|item| item.meta.id)
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<TemplateDetail> {
        let (meta, enabled) = {
            let loaded = self.loaded.read().unwrap();
            let meta = loaded.index.get(*loaded.by_id.get(id)?)?.clone();
            let enabled = loaded.manifest.is_on(&meta.id);
            (meta, enabled)
        };
        let yaml = self.read_text(&meta).ok()?;
        let parsed = model::parse(&yaml).ok();
        Some(TemplateDetail {
            description: parsed
                .as_ref()
                .map(|parsed| parsed.info.description.clone())
                .unwrap_or_default(),
            references: parsed
                .as_ref()
                .map(|parsed| parsed.info.references.clone())
                .unwrap_or_default(),
            cwe: parsed.map(|parsed| parsed.info.cwe).unwrap_or_default(),
            enabled,
            meta,
            yaml,
        })
    }

    fn begin_task(&self, state: TaskState) -> bool {
        let mut task = self.task.lock().unwrap();
        if matches!(
            task.state,
            TaskState::Loading | TaskState::Downloading | TaskState::Importing
        ) {
            return false;
        }
        task.state = state;
        task.error = None;
        task.received_bytes = None;
        task.checked = None;
        true
    }

    /// The newest release tag, asked of GitHub once.
    pub async fn check_latest(&self) -> Result<String> {
        let client = github_client()?;
        let tag = latest_tag(&client).await?;
        self.task.lock().unwrap().latest = Some(tag.clone());
        Ok(tag)
    }

    /// The newest commit on main and when it was made, asked of GitHub once.
    pub async fn check_main(&self) -> Result<(String, Option<DateTime<Utc>>)> {
        latest_main(&github_client()?).await
    }

    async fn download(self: Arc<Self>, channel: Channel) -> Result<()> {
        let client = github_client()?;
        if channel == Channel::Main {
            let (commit, committed_at) = latest_main(&client).await?;
            // The commit names the archive, so it cannot move under the download.
            let archive = fetch_bytes(
                &client,
                &format!("{REPOSITORY}/archive/{commit}.tar.gz"),
                MAX_ARCHIVE_BYTES,
                Some(&*self),
            )
            .await
            .context("downloading the templates archive")?;
            self.set_task(TaskState::Importing, None);
            let library = Arc::clone(&self);
            return tokio::task::spawn_blocking(move || {
                library.import_blocking(
                    &archive,
                    Source::Main {
                        commit,
                        committed_at,
                    },
                )
            })
            .await
            .context("the import stopped")?;
        }
        let tag = latest_tag(&client).await?;
        self.task.lock().unwrap().latest = Some(tag.clone());
        let version = tag.trim_start_matches('v');
        let checksums = fetch_bytes(
            &client,
            &format!(
                "{REPOSITORY}/releases/download/{tag}/nuclei-templates-{version}_checksums.txt"
            ),
            MAX_CHECKSUMS_BYTES,
            None,
        )
        .await
        .context("downloading the release checksums")?;
        let expected = String::from_utf8_lossy(&checksums)
            .lines()
            .find_map(|line| {
                let (hash, name) = line.split_once(char::is_whitespace)?;
                (name.trim() == format!("nuclei-templates-{version}.tar.gz")
                    && hash.len() == 64
                    && hash.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| hash.to_ascii_lowercase())
            })
            .ok_or_else(|| anyhow!("the release publishes no checksum for its archive"))?;
        let archive = fetch_bytes(
            &client,
            &format!("{REPOSITORY}/archive/refs/tags/{tag}.tar.gz"),
            MAX_ARCHIVE_BYTES,
            Some(&*self),
        )
        .await
        .context("downloading the templates archive")?;
        self.set_task(TaskState::Importing, None);
        let library = Arc::clone(&self);
        tokio::task::spawn_blocking(move || {
            library.import_blocking(
                &archive,
                Source::GitHub {
                    tag,
                    expected_sha256: expected,
                },
            )
        })
        .await
        .context("the import stopped")?
    }

    /// Starts downloading the latest release, or main's newest commit. False
    /// when a load, download or import is already running.
    pub fn start_download(self: &Arc<Self>, channel: Channel) -> bool {
        if !self.begin_task(TaskState::Downloading) {
            return false;
        }
        let library = Arc::clone(self);
        tokio::spawn(async move {
            match Arc::clone(&library).download(channel).await {
                Ok(()) => library.set_task(TaskState::Idle, None),
                Err(error) => {
                    tracing::warn!(%error, "template download failed");
                    library.set_task(TaskState::Failed, Some(format!("{error:#}")));
                }
            }
        });
        true
    }

    /// Starts importing an archive the operator supplied.
    pub fn start_import(self: &Arc<Self>, bytes: Bytes) -> bool {
        if !self.begin_task(TaskState::Importing) {
            return false;
        }
        let library = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            match library.import_blocking(&bytes, Source::Import) {
                Ok(()) => library.set_task(TaskState::Idle, None),
                Err(error) => {
                    tracing::warn!(%error, "template import failed");
                    library.set_task(TaskState::Failed, Some(format!("{error:#}")));
                }
            }
        });
        true
    }

    /// The daily update. When it is due, asks GitHub for the newest release,
    /// or main's newest commit while main is installed, and installs it when
    /// it differs. Nobody waits on it, so a failure keeps the installed
    /// library and is only noted; the library's state stays idle.
    pub async fn update_if_due(self: &Arc<Self>) {
        let installed = {
            let loaded = self.loaded.read().unwrap();
            if !loaded.manifest.update_due(Utc::now()) {
                return;
            }
            loaded.manifest.library.clone()
        };
        let Some(installed) = installed else {
            return;
        };
        let channel = installed.channel();
        let newest = match channel {
            Channel::Main => self.check_main().await.map(|(commit, _)| commit),
            Channel::Release => self.check_latest().await,
        };
        let outcome = match newest {
            Ok(newest) if installed.is_current(&newest) => Ok(()),
            Ok(_) => {
                // A download or import the operator started goes first; the
                // next look asks again.
                if !self.begin_task(TaskState::Downloading) {
                    return;
                }
                let downloaded = Arc::clone(self).download(channel).await;
                self.set_task(TaskState::Idle, None);
                downloaded
            }
            Err(error) => Err(error),
        };
        let error = outcome.err().map(|error| {
            tracing::warn!(%error, "daily template update failed");
            format!("{error:#}")
        });
        let library = Arc::clone(self);
        let saved =
            tokio::task::spawn_blocking(move || library.record_check(Utc::now(), error)).await;
        if let Ok(Err(error)) = saved {
            tracing::warn!(%error, "saving the daily template check failed");
        }
    }
}

/// Runs the daily update while Sniper runs: it first looks a minute after
/// launch, then every hour.
pub async fn run_daily_update(library: Arc<TemplateLibrary>) {
    let first = tokio::time::Instant::now() + DAILY_UPDATE_FIRST_LOOK;
    let mut looks = tokio::time::interval_at(first, DAILY_UPDATE_LOOK);
    loop {
        looks.tick().await;
        library.update_if_due().await;
    }
}

const MAX_LIST_LIMIT: usize = 30_000;

fn split_list(value: Option<&str>) -> Vec<String> {
    value
        .unwrap_or("")
        .split(',')
        .map(|item| item.trim().to_ascii_lowercase())
        .filter(|item| !item.is_empty())
        .collect()
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListQuery {
    pub search: Option<String>,
    pub severity: Option<String>,
    pub protocol: Option<String>,
    pub support: Option<String>,
    pub tag: Option<String>,
    pub enabled: Option<bool>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    /// The column to sort by, one of [`SORT_KEYS`]. Without one, the
    /// templates Sniper can run come first.
    pub sort: Option<String>,
    /// `asc`, the default, or `desc`.
    pub direction: Option<String>,
}

pub const SORT_KEYS: &[&str] = &["on", "severity", "name", "mode", "tags"];

/// Those a template can have; `unknown` is one that gives none, or another.
const SEVERITIES: &[&str] = &["critical", "high", "medium", "low", "info", "unknown"];
const SUPPORT: &[&str] = &["passive", "active", "unsupported"];

/// Why a list query names a value the list does not have, if it does.
/// `protocol` is not asked: its values come from the template files.
pub fn query_error(query: &ListQuery) -> Option<String> {
    let given = |value: &Option<String>| value.iter().cloned().collect::<Vec<_>>();
    for (field, values, known) in [
        ("sort", given(&query.sort), SORT_KEYS),
        (
            "severity",
            split_list(query.severity.as_deref()),
            SEVERITIES,
        ),
        ("support", given(&query.support), SUPPORT),
    ] {
        let mut values = values.iter().filter(|value| !value.is_empty());
        if let Some(value) = values.find(|value| !known.contains(&value.as_str())) {
            return Some(format!(
                "unknown {field} `{value}`; use one of {}",
                known.join(", ")
            ));
        }
    }
    match query.direction.as_deref() {
        None | Some("" | "asc" | "desc") => None,
        Some(other) => Some(format!("unknown direction `{other}`; use asc or desc")),
    }
}

/// Severities in the order Findings sorts them, the most severe first.
fn severity_rank(severity: &str) -> u8 {
    match severity {
        "critical" => 0,
        "high" => 1,
        "medium" => 2,
        "low" => 3,
        "info" => 4,
        _ => 5,
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ListItem {
    #[serde(flatten)]
    pub meta: TemplateMeta,
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ListPage {
    pub total: usize,
    pub items: Vec<ListItem>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TemplateDetail {
    #[serde(flatten)]
    pub meta: TemplateMeta,
    pub enabled: bool,
    pub description: String,
    pub references: Vec<String>,
    pub cwe: Vec<String>,
    pub yaml: String,
}

/// One bundle line: a template, or a payload file whose path does not end in
/// `.yaml`.
#[derive(Serialize, Deserialize)]
struct BundleRow {
    path: String,
    yaml: String,
}

#[derive(Default)]
struct BuiltIndex {
    templates: Vec<TemplateMeta>,
    about: Vec<String>,
    helpers: Vec<HelperRow>,
    duplicates: usize,
    skipped: Skipped,
}

/// Reads the payload files an index lists back from the bundle.
fn read_helpers(bundle: &Path, rows: &[HelperRow]) -> Result<HashMap<String, String>> {
    let mut helpers = HashMap::with_capacity(rows.len());
    if rows.is_empty() {
        return Ok(helpers);
    }
    let mut file = fs::File::open(bundle).context("opening the template bundle")?;
    for row in rows {
        file.seek(SeekFrom::Start(row.offset))?;
        let mut line = vec![0; row.len as usize];
        file.read_exact(&mut line)?;
        let read: BundleRow =
            serde_json::from_slice(&line).context("reading the template bundle")?;
        if read.path != row.path {
            bail!("the template bundle does not match its index");
        }
        helpers.insert(read.path, read.yaml);
    }
    Ok(helpers)
}

/// Classifies every template. The first of a duplicated id wins, as in
/// Nuclei; files that do not parse go to `skipped`. `progress` hears how many
/// are checked, out of how many, every so often and at the end.
fn index_entries(
    entries: Vec<(String, String, u64, u64)>,
    helpers: &HashMap<String, String>,
    mut skipped: Skipped,
    progress: &dyn Fn(usize, usize),
) -> BuiltIndex {
    let mut seen = HashSet::new();
    let mut templates = Vec::new();
    let mut about = Vec::new();
    let mut duplicates = 0;
    let total = entries.len();
    for (checked, (path, yaml, offset, len)) in entries.into_iter().enumerate() {
        if checked % 250 == 0 {
            progress(checked, total);
        }
        let parsed = std::panic::catch_unwind(|| model::parse(&yaml)).unwrap_or_else(|_| {
            Err(model::ParseError {
                code: "panic",
                detail: String::new(),
            })
        });
        let parsed = match parsed {
            Ok(parsed) => parsed,
            Err(error) => {
                let mut why = error.code.replace('_', " ");
                if !error.detail.is_empty() {
                    why = format!("{why}: {}", error.detail);
                }
                skipped.add(&path, &why);
                continue;
            }
        };
        if !seen.insert(parsed.info.id.clone()) {
            duplicates += 1;
            continue;
        }
        let classification = model::classify(&parsed);
        let mut passive_supported = classification.passive_supported();
        let mut reasons: Vec<String> = if classification.passive.is_some() {
            classification.passive_reasons.iter().cloned().collect()
        } else {
            classification.active_reasons.iter().cloned().collect()
        };
        if passive_supported {
            // The classifier reads structure; compiling also checks every
            // pattern and expression.
            if let Err(error) = engine::compile_passive(&parsed, &classification) {
                passive_supported = false;
                reasons.push(error.0);
            }
        }
        let mut active_supported = classification.active_supported();
        let mut requests = 0;
        if active_supported {
            match active::compile_active(&parsed, &classification, helpers) {
                Ok(template) => requests = template.request_count(),
                Err(error) => {
                    active_supported = false;
                    if classification.passive.is_none() {
                        reasons.push(error.0);
                    }
                }
            }
        }
        let info = parsed.info;
        about.push(
            std::iter::once(info.description.as_str())
                .chain(info.references.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join("\n")
                .to_ascii_lowercase(),
        );
        templates.push(TemplateMeta {
            id: info.id,
            path,
            offset,
            len,
            name: info.name,
            severity: info.severity,
            authors: info.authors,
            tags: info.tags,
            cve: info.cve,
            cvss_score: info.cvss_score,
            protocol: classification.protocol.to_string(),
            passive: classification.passive.map(|kind| {
                match kind {
                    PassiveKind::Global => "global",
                    PassiveKind::BaseUrlGet => "base_url_get",
                }
                .to_string()
            }),
            passive_supported,
            active_supported,
            requests,
            reasons,
            risks: classification.risks.into_iter().collect(),
            oast: classification.oast,
        });
    }
    progress(total, total);
    BuiltIndex {
        templates,
        about,
        helpers: Vec::new(),
        duplicates,
        skipped,
    }
}

fn write_index(dir: &Path, sha256: &str, built: &BuiltIndex) -> Result<()> {
    crate::session::write_json(
        &dir.join(index_file_name(sha256)),
        &IndexFile {
            engine: ENGINE_VERSION,
            sha256: sha256.to_string(),
            templates: built.templates.clone(),
            about: built.about.clone(),
            helpers: built.helpers.clone(),
            duplicates: built.duplicates,
            skipped: built.skipped.clone(),
        },
    )
}

/// Temp file, fsync, rename, directory fsync: the bundle is either whole or
/// absent.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    let temp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut file = crate::session::create_private_file(&temp)
            .with_context(|| format!("writing {}", temp.display()))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        crate::platform::rename(&temp, path)?;
        if let Some(parent) = path.parent() {
            crate::platform::sync_directory(parent)?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

struct Unpacked {
    files: Vec<(String, String)>,
    /// Payload files: the text files under `helpers/`.
    helpers: Vec<(String, String)>,
    commit: Option<String>,
    skipped: Skipped,
}

/// Reads the YAML templates and the payload files out of a `.tar.gz`, in
/// memory. Each kept path is relative, made only of plain components,
/// outside dot-directories; the release's top directory is dropped. Nothing
/// is written as a file.
fn unpack(bytes: &[u8]) -> Result<Unpacked> {
    let decoder = flate2::read::GzDecoder::new(bytes).take(MAX_UNPACKED_BYTES);
    let mut archive = tar::Archive::new(decoder);
    let mut files = Vec::new();
    let mut helpers = Vec::new();
    let mut skipped = Skipped::default();
    let mut commit = None;
    for (count, entry) in archive
        .entries()
        .context("reading the archive")?
        .enumerate()
    {
        if count >= MAX_ARCHIVE_ENTRIES {
            bail!("the archive has more than {MAX_ARCHIVE_ENTRIES} entries");
        }
        let mut entry = entry.context("reading the archive")?;
        // git archive records the commit in a pax global header.
        if entry.header().entry_type() == tar::EntryType::XGlobalHeader {
            if let Ok(Some(extensions)) = entry.pax_extensions() {
                for extension in extensions.flatten() {
                    if extension.key() == Ok("comment") {
                        commit = extension
                            .value()
                            .ok()
                            .map(str::trim)
                            .filter(|value| {
                                value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
                            })
                            .map(str::to_string);
                    }
                }
            }
            continue;
        }
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .context("reading an archive path")?
            .into_owned();
        let mut parts = Vec::new();
        let mut plain = true;
        for component in path.components() {
            match component {
                Component::Normal(part) => match part.to_str() {
                    Some(part) if !part.is_empty() && !part.contains('\0') => {
                        parts.push(part.to_string())
                    }
                    _ => plain = false,
                },
                _ => plain = false,
            }
        }
        // Drop the single top-level directory a release archive wraps
        // everything in.
        if parts.len() > 1 {
            parts.remove(0);
        }
        let relative = parts.join("/");
        let helper = relative.starts_with("helpers/") && relative.ends_with(".txt");
        if !plain
            || !(relative.ends_with(".yaml") || helper)
            || parts.iter().any(|part| part.starts_with('.'))
        {
            continue;
        }
        let limit = if helper {
            MAX_HELPER_BYTES
        } else {
            model::MAX_TEMPLATE_BYTES
        } as u64;
        if entry.size() > limit {
            if !helper {
                skipped.add(&relative, &format!("too large: {} bytes", entry.size()));
            }
            continue;
        }
        let mut text = String::new();
        if entry
            .by_ref()
            .take(limit + 1)
            .read_to_string(&mut text)
            .is_err()
        {
            if !helper {
                skipped.add(&relative, "not UTF-8");
            }
            continue;
        }
        if helper {
            if helpers.len() >= MAX_HELPERS {
                bail!("the archive has more than {MAX_HELPERS} payload files");
            }
            helpers.push((relative, text));
            continue;
        }
        if files.len() >= MAX_TEMPLATES {
            bail!("the archive has more than {MAX_TEMPLATES} templates");
        }
        files.push((relative, text));
    }
    if files.is_empty() {
        bail!("the archive holds no templates");
    }
    Ok(Unpacked {
        files,
        helpers,
        commit,
        skipped,
    })
}

/// A client for GitHub only: the same proxy policy as the self-updater (the
/// environment's proxy, unless it points back at this machine), redirects
/// only to GitHub's own hosts over HTTPS.
fn github_client() -> Result<reqwest::Client> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        let url = attempt.url();
        let host = url.host_str().unwrap_or("");
        let allowed = url.scheme() == "https"
            && (matches!(
                host,
                "github.com" | "api.github.com" | "codeload.github.com"
            ) || host.ends_with(".githubusercontent.com"));
        if attempt.previous().len() >= 5 || !allowed {
            attempt.stop()
        } else {
            attempt.follow()
        }
    });
    let builder = reqwest::Client::builder()
        .use_rustls_tls()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(DOWNLOAD_TIMEOUT)
        .redirect(policy)
        .user_agent(format!(
            "Sniper/{} (+https://github.com/sm1ee/Sniper)",
            env!("CARGO_PKG_VERSION")
        ));
    let builder = if crate::state::release_proxy_env_targets_loopback() {
        builder.no_proxy()
    } else {
        builder
    };
    builder.build().context("building the GitHub client")
}

async fn latest_tag(client: &reqwest::Client) -> Result<String> {
    let body = fetch_bytes(client, LATEST_RELEASE_API, 1024 * 1024, None)
        .await
        .context("asking GitHub for the latest release")?;
    let value: serde_json::Value = serde_json::from_slice(&body).context("reading the release")?;
    let tag = value
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if !valid_tag(tag) {
        bail!("GitHub returned an unexpected release tag");
    }
    Ok(tag.to_string())
}

async fn latest_main(client: &reqwest::Client) -> Result<(String, Option<DateTime<Utc>>)> {
    let body = fetch_bytes(client, MAIN_BRANCH_API, 1024 * 1024, None)
        .await
        .context("asking GitHub for main's newest commit")?;
    let value: serde_json::Value = serde_json::from_slice(&body).context("reading the branch")?;
    main_head(&value)
}

/// The commit a branch answer names, and when it was made. Only a full SHA,
/// since it goes into the archive URL.
fn main_head(branch: &serde_json::Value) -> Result<(String, Option<DateTime<Utc>>)> {
    let commit = &branch["commit"];
    let sha = commit["sha"].as_str().unwrap_or("");
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("GitHub returned an unexpected commit for main");
    }
    let committed_at = commit["commit"]["committer"]["date"]
        .as_str()
        .and_then(|date| date.parse().ok());
    Ok((sha.to_ascii_lowercase(), committed_at))
}

/// `v10.5.0` and the like; anything else could steer the archive URL.
fn valid_tag(tag: &str) -> bool {
    let digits = tag.strip_prefix('v').unwrap_or(tag);
    let parts: Vec<&str> = digits.split('.').collect();
    (2..=4).contains(&parts.len())
        && parts.iter().all(|part| {
            !part.is_empty() && part.len() <= 6 && part.bytes().all(|b| b.is_ascii_digit())
        })
}

async fn fetch_bytes(
    client: &reqwest::Client,
    url: &str,
    limit: usize,
    progress: Option<&TemplateLibrary>,
) -> Result<Vec<u8>> {
    use futures_util::StreamExt;
    let response = client.get(url).send().await?;
    if !response.status().is_success() {
        bail!("GitHub answered {}", response.status());
    }
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        bail!("the download is larger than {} MiB", limit / (1024 * 1024));
    }
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if body.len() + chunk.len() > limit {
            bail!("the download is larger than {} MiB", limit / (1024 * 1024));
        }
        body.extend_from_slice(&chunk);
        if let Some(library) = progress {
            library.task.lock().unwrap().received_bytes = Some(body.len() as u64);
        }
    }
    Ok(body)
}

// ---- API ----

fn busy() -> Response {
    (
        StatusCode::CONFLICT,
        "The template library is busy loading, downloading or importing. Try again when it finishes.",
    )
        .into_response()
}

pub async fn get_status(State(state): State<Arc<AppState>>) -> Response {
    Json(state.templates.status()).into_response()
}

pub async fn check_latest(State(state): State<Arc<AppState>>) -> Response {
    let installed = state.templates.status().library;
    // A library taken from main is current while main has no newer commit.
    if let Some(info) = installed.filter(|info| info.tag == "main") {
        return match state.templates.check_main().await {
            Ok((commit, committed_at)) => Json(json!({
                "channel": "main",
                "latest": commit,
                "latest_at": committed_at,
                "current": info.commit,
                "update_available": info.commit.as_deref() != Some(commit.as_str()),
            }))
            .into_response(),
            Err(error) => (StatusCode::BAD_GATEWAY, format!("{error:#}")).into_response(),
        };
    }
    match state.templates.check_latest().await {
        Ok(latest) => {
            let current = state.templates.status().library.map(|info| info.tag);
            Json(json!({
                "channel": "release",
                "latest": latest,
                "current": current,
                "update_available": current.as_deref() != Some(latest.as_str()),
            }))
            .into_response()
        }
        Err(error) => (StatusCode::BAD_GATEWAY, format!("{error:#}")).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadRequest {
    #[serde(default)]
    acknowledged: bool,
    #[serde(default)]
    channel: Channel,
}

pub async fn start_download(
    State(state): State<Arc<AppState>>,
    Json(request): Json<DownloadRequest>,
) -> Response {
    if !request.acknowledged {
        return (
            StatusCode::BAD_REQUEST,
            "Downloading templates contacts GitHub; acknowledge it to continue.",
        )
            .into_response();
    }
    if !state.templates.start_download(request.channel) {
        return busy();
    }
    (StatusCode::ACCEPTED, Json(state.templates.status())).into_response()
}

pub async fn start_import(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    if body.is_empty() || body.len() > MAX_ARCHIVE_BYTES {
        return (
            StatusCode::BAD_REQUEST,
            "Send a templates .tar.gz of at most 64 MiB.",
        )
            .into_response();
    }
    if !state.templates.start_import(body) {
        return busy();
    }
    (StatusCode::ACCEPTED, Json(state.templates.status())).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoUpdateRequest {
    enabled: bool,
}

/// Turns the daily update on or off; answers with the library's status.
pub async fn set_auto_update(
    State(state): State<Arc<AppState>>,
    Json(request): Json<AutoUpdateRequest>,
) -> Response {
    let library = Arc::clone(&state.templates);
    match tokio::task::spawn_blocking(move || library.set_auto_update(request.enabled)).await {
        Ok(Ok(())) => Json(state.templates.status()).into_response(),
        Ok(Err(error)) => {
            tracing::warn!(%error, "saving the daily template update switch failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

pub async fn list(State(state): State<Arc<AppState>>, Query(query): Query<ListQuery>) -> Response {
    if let Some(error) = query_error(&query) {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }
    Json(state.templates.list(&query)).into_response()
}

pub async fn get(State(state): State<Arc<AppState>>, AxumPath(id): AxumPath<String>) -> Response {
    let library = Arc::clone(&state.templates);
    let error = format!("There is no template {id}.");
    match tokio::task::spawn_blocking(move || library.get(&id)).await {
        Ok(Some(detail)) => Json(detail).into_response(),
        _ => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": error })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PassiveRequest {
    #[serde(default)]
    ids: Vec<String>,
    /// Every template the list filter selects, instead of `ids`.
    #[serde(default)]
    filter: Option<ListQuery>,
    enabled: bool,
}

pub async fn set_passive(
    State(state): State<Arc<AppState>>,
    Json(request): Json<PassiveRequest>,
) -> Response {
    turn_on(
        &state,
        request,
        TemplateLibrary::set_passive,
        "passive_enabled",
    )
    .await
}

/// Turns templates on or off for the auto scan, which then starts on hosts
/// that waited for something to send, in each session that receives.
pub async fn set_auto(
    State(state): State<Arc<AppState>>,
    Json(request): Json<PassiveRequest>,
) -> Response {
    let response = turn_on(&state, request, TemplateLibrary::set_auto, "auto_enabled").await;
    let mut receiving = vec![state.session().await];
    let rows = state.sessions.activity_rows();
    receiving.extend(
        rows.iter()
            .filter_map(|row| state.session_port_context(row.id)),
    );
    for session in receiving {
        tokio::spawn(crate::templates::scan::pump(Arc::clone(&state), session));
    }
    response
}

async fn turn_on(
    state: &Arc<AppState>,
    request: PassiveRequest,
    set: fn(&TemplateLibrary, &[String], bool) -> Result<(usize, usize)>,
    count_field: &'static str,
) -> Response {
    if let Some(error) = request.filter.as_ref().and_then(query_error) {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }
    let library = Arc::clone(&state.templates);
    let outcome = tokio::task::spawn_blocking(move || {
        let ids = match &request.filter {
            Some(filter) => library.select_ids(filter),
            None => request.ids.clone(),
        };
        set(&library, &ids, request.enabled)
    })
    .await;
    match outcome {
        Ok(Ok((enabled, ignored))) => {
            let mut body = json!({ "ignored": ignored });
            body[count_field] = json!(enabled);
            Json(body).into_response()
        }
        Ok(Err(error)) => {
            tracing::warn!(%error, "saving the templates turned on failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSIVE: &str = "id: example-detect\ninfo:\n  name: Example Detect\n  severity: info\n  tags: tech,example\nhttp:\n  - method: GET\n    path: ['{{BaseURL}}']\n    matchers:\n      - type: word\n        words: ['Example Server']\n";
    const ACTIVE: &str = "id: example-exposure\ninfo:\n  name: Example Exposure\n  severity: medium\n  tags: exposure\nhttp:\n  - method: GET\n    path: ['{{BaseURL}}/.env']\n    matchers:\n      - type: word\n        words: ['APP_KEY=']\n";
    const DNS: &str = "id: example-dns\ninfo:\n  name: Example DNS\n  severity: info\ndns:\n  - name: '{{FQDN}}'\n";

    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, body) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_entry_type(tar::EntryType::Regular);
            // Written raw so a hostile path reaches the reader unchanged.
            let name = header.as_old_mut().name.as_mut();
            name[..path.len()].copy_from_slice(path.as_bytes());
            header.set_cksum();
            builder.append(&header, *body).unwrap();
        }
        let tar = builder.into_inner().unwrap();
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(&tar).unwrap();
        gzip.finish().unwrap()
    }

    fn release() -> Vec<u8> {
        archive(&[
            ("nuclei-templates-1.0/http/detect.yaml", PASSIVE.as_bytes()),
            ("nuclei-templates-1.0/http/exposure.yaml", ACTIVE.as_bytes()),
            ("nuclei-templates-1.0/dns/dns.yaml", DNS.as_bytes()),
            ("nuclei-templates-1.0/http/again.yaml", PASSIVE.as_bytes()),
            ("nuclei-templates-1.0/.github/ci.yaml", PASSIVE.as_bytes()),
            ("nuclei-templates-1.0/../escape.yaml", ACTIVE.as_bytes()),
            ("nuclei-templates-1.0/README.md", b"readme"),
            ("nuclei-templates-1.0/http/broken.yaml", b"id: [\n"),
        ])
    }

    fn library(dir: &Path) -> Arc<TemplateLibrary> {
        let library = Arc::new(TemplateLibrary::empty(dir));
        library.load_blocking();
        library
    }

    /// A .tar.gz as GitHub serves a commit: a pax global header naming it, then
    /// the files under one top directory.
    fn commit_archive(commit: &str, entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        let body = format!(" comment={commit}\n");
        let digits = (body.len() + 2).to_string().len();
        let record = format!("{}{body}", body.len() + digits);
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::XGlobalHeader);
        header.set_size(record.len() as u64);
        header.set_mode(0o644);
        builder
            .append_data(&mut header, "pax_global_header", record.as_bytes())
            .unwrap();
        for (path, body) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_entry_type(tar::EntryType::Regular);
            builder.append_data(&mut header, path, *body).unwrap();
        }
        let tar = builder.into_inner().unwrap();
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(&tar).unwrap();
        gzip.finish().unwrap()
    }

    // Templates reach main weeks before a release: a critical CVE can sit
    // there, unreleased. Main has no published checksum, so the commit is what
    // is recorded and checked.
    #[test]
    fn a_main_archive_installs_as_main_and_must_be_the_commit_asked_for() {
        let commit = "50852f5ce7".repeat(4);
        let committed_at: DateTime<Utc> = "2026-10-21T22:47:08Z".parse().unwrap();
        let archive = commit_archive(
            &commit,
            &[(
                &format!("nuclei-templates-{commit}/http/exposure.yaml"),
                ACTIVE.as_bytes(),
            )],
        );
        let dir = std::env::temp_dir().join(format!("sniper-templates-{}", uuid::Uuid::new_v4()));
        let library = library(&dir);
        let other = Source::Main {
            commit: "a".repeat(40),
            committed_at: None,
        };
        assert!(library.import_blocking(&archive, other).is_err());
        library
            .import_blocking(
                &archive,
                Source::Main {
                    commit: commit.clone(),
                    committed_at: Some(committed_at),
                },
            )
            .unwrap();
        let status = library.status();
        let info = status.library.unwrap();
        assert_eq!(info.tag, "main");
        assert_eq!(info.source, "github");
        assert!(!info.verified);
        assert_eq!(info.commit.as_deref(), Some(commit.as_str()));
        assert_eq!(info.committed_at, Some(committed_at));
        assert_eq!(status.templates, 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_download_is_the_latest_release_unless_main_is_named() {
        let release: DownloadRequest =
            serde_json::from_value(json!({ "acknowledged": true })).unwrap();
        assert_eq!(release.channel, Channel::Release);
        let main: DownloadRequest =
            serde_json::from_value(json!({ "acknowledged": true, "channel": "main" })).unwrap();
        assert_eq!(main.channel, Channel::Main);
        assert!(serde_json::from_value::<DownloadRequest>(
            json!({ "acknowledged": true, "channel": "beta" })
        )
        .is_err());
    }

    // The commit goes into the archive URL, so only a full SHA is taken.
    #[test]
    fn the_main_head_github_names_is_a_full_commit_sha() {
        let sha = "50852f5ce7".repeat(4);
        let branch = json!({ "commit": { "sha": sha, "commit": { "committer": { "date": "2026-10-21T22:47:08Z" } } } });
        let (commit, committed_at) = main_head(&branch).unwrap();
        assert_eq!(commit, sha);
        assert_eq!(
            committed_at,
            Some("2026-10-21T22:47:08Z".parse::<DateTime<Utc>>().unwrap())
        );
        for bad in ["../evil", "50852f5ce7", ""] {
            assert!(
                main_head(&json!({ "commit": { "sha": bad } })).is_err(),
                "{bad}"
            );
        }
    }

    // A flaw people know by a nickname (React2Shell, WP2Shell) may name it only
    // in its description or a reference.
    #[test]
    fn a_nickname_in_the_description_or_a_reference_finds_its_template() {
        const NICKNAMED: &str = "id: example-rce\ninfo:\n  name: Example Server - Remote Code Execution\n  severity: critical\n  description: An example flaw, widely called Example2Shell.\n  reference:\n    - https://example.com/research/wp2example-rce\nhttp:\n  - method: GET\n    path: ['{{BaseURL}}/status']\n    matchers:\n      - type: word\n        words: ['Example Server']\n";
        let dir = std::env::temp_dir().join(format!("sniper-templates-{}", uuid::Uuid::new_v4()));
        let first = library(&dir);
        first
            .import_blocking(
                &archive(&[("nuclei-templates-1.0/http/rce.yaml", NICKNAMED.as_bytes())]),
                Source::Import,
            )
            .unwrap();
        let reloaded = library(&dir);
        for loaded in [&first, &reloaded] {
            for needle in ["example2shell", "WP2EXAMPLE"] {
                let found = loaded.list(&ListQuery {
                    search: Some(needle.into()),
                    ..ListQuery::default()
                });
                assert_eq!(found.total, 1, "{needle}");
            }
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn imports_lists_and_survives_a_reload() {
        let dir = std::env::temp_dir().join(format!("sniper-templates-{}", uuid::Uuid::new_v4()));
        let first = library(&dir);
        assert_eq!(first.status().state, TaskState::Idle);
        first.import_blocking(&release(), Source::Import).unwrap();
        let status = first.status();
        assert_eq!(status.templates, 3, "{status:?}");
        assert_eq!(status.duplicates, 1);
        assert_eq!(status.skipped.count, 1);
        assert_eq!(status.passive_supported, 1);
        assert!(!status.library.as_ref().unwrap().verified);

        let passive = first.list(&ListQuery {
            support: Some("passive".into()),
            ..ListQuery::default()
        });
        assert_eq!(passive.total, 1);
        assert_eq!(passive.items[0].meta.id, "example-detect");
        let dns = first.get("example-dns").unwrap();
        assert_eq!(dns.meta.protocol, "dns");
        assert!(dns.meta.reasons.contains(&"protocol:dns".to_string()));
        assert!(dns.yaml.contains("{{FQDN}}"));
        let searched = first.list(&ListQuery {
            search: Some("EXPOSURE".into()),
            ..ListQuery::default()
        });
        assert_eq!(searched.total, 1);

        assert!(first.passive_set().is_none());
        assert_eq!(
            first
                .set_passive(&["example-detect".into(), "example-exposure".into()], true)
                .unwrap(),
            (1, 1)
        );
        assert_eq!(first.passive_set().unwrap().len(), 1);

        let second = library(&dir);
        assert_eq!(second.status().templates, 3);
        assert_eq!(second.status().passive_enabled, 1);
        assert_eq!(second.passive_set().unwrap().len(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    fn github_release(tag: &str, installed: DateTime<Utc>) -> LibraryInfo {
        LibraryInfo {
            tag: tag.into(),
            source: "github".into(),
            sha256: "0".repeat(64),
            verified: true,
            commit: None,
            committed_at: None,
            imported_at: installed,
            templates: 1,
            bundle: bundle_file_name(&"0".repeat(64)),
        }
    }

    // A library GitHub served asks again a day after it last asked, or after
    // it arrived. An imported archive is left alone: it may be pinned, or on a
    // network without GitHub.
    #[test]
    fn the_daily_update_is_due_a_day_after_the_last_check_or_install() {
        let installed: DateTime<Utc> = "2026-10-20T00:00:00Z".parse().unwrap();
        let hours = |n| installed + chrono::Duration::hours(n);
        let mut manifest = Manifest {
            library: Some(github_release("v10.5.0", installed)),
            ..Manifest::default()
        };
        assert!(!manifest.update_due(hours(23)));
        assert!(manifest.update_due(hours(24)));
        manifest.checked_at = Some(hours(30));
        assert!(!manifest.update_due(hours(53)));
        assert!(manifest.update_due(hours(54)));
        manifest.auto_update = Some(false);
        assert!(!manifest.update_due(hours(100)), "switched off");
        manifest.auto_update = None;
        manifest.library.as_mut().unwrap().source = "import".into();
        assert!(!manifest.update_due(hours(100)), "an imported archive");
        manifest.library = None;
        assert!(!manifest.update_due(hours(100)), "nothing installed");
    }

    #[test]
    fn a_library_is_current_when_github_names_its_release_or_main_commit() {
        let installed: DateTime<Utc> = "2026-10-20T00:00:00Z".parse().unwrap();
        let release = github_release("v10.5.0", installed);
        assert!(release.is_current("v10.5.0"));
        assert!(!release.is_current("v10.5.1"));
        let main = LibraryInfo {
            tag: "main".into(),
            commit: Some("50852f5ce7".repeat(4)),
            ..release
        };
        assert!(main.is_current(&"50852f5ce7".repeat(4)));
        assert!(!main.is_current(&"9a681fa000".repeat(4)));
    }

    #[test]
    fn the_daily_update_is_on_until_turned_off_and_stays_off() {
        let dir = std::env::temp_dir().join(format!("sniper-templates-{}", uuid::Uuid::new_v4()));
        let first = library(&dir);
        assert!(first.status().auto_update);
        first.import_blocking(&release(), Source::Import).unwrap();
        assert!(first.status().auto_update);
        first.set_auto_update(false).unwrap();
        assert!(!first.status().auto_update);

        let second = library(&dir);
        assert!(!second.status().auto_update);
        // A new release keeps the operator's choice.
        second.import_blocking(&release(), Source::Import).unwrap();
        assert!(!second.status().auto_update);
        let _ = fs::remove_dir_all(dir);
    }

    // Nobody waits on the daily update, so its failure is a note on the card:
    // the installed library stays, and so does the idle state.
    #[test]
    fn a_daily_check_is_kept_with_why_it_failed_until_one_works() {
        let dir = std::env::temp_dir().join(format!("sniper-templates-{}", uuid::Uuid::new_v4()));
        let first = library(&dir);
        first.import_blocking(&release(), Source::Import).unwrap();
        let failed: DateTime<Utc> = "2026-10-28T01:00:00Z".parse().unwrap();
        first
            .record_check(failed, Some("GitHub answered 503".into()))
            .unwrap();
        let status = first.status();
        assert_eq!(status.state, TaskState::Idle);
        assert_eq!(status.templates, 3);
        assert_eq!(status.checked_at, Some(failed));
        assert_eq!(status.check_error.as_deref(), Some("GitHub answered 503"));

        let second = library(&dir);
        assert_eq!(second.status().checked_at, Some(failed));
        let worked = failed + chrono::Duration::hours(24);
        second.record_check(worked, None).unwrap();
        assert_eq!(second.status().checked_at, Some(worked));
        assert_eq!(second.status().check_error, None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn templates_sniper_can_run_are_listed_first() {
        let dir = std::env::temp_dir().join(format!("sniper-templates-{}", uuid::Uuid::new_v4()));
        let library = library(&dir);
        let release = archive(&[
            ("nuclei-templates-1.0/dns/dns.yaml", DNS.as_bytes()),
            ("nuclei-templates-1.0/http/exposure.yaml", ACTIVE.as_bytes()),
        ]);
        library.import_blocking(&release, Source::Import).unwrap();
        let ids: Vec<String> = library
            .list(&ListQuery::default())
            .items
            .into_iter()
            .map(|item| item.meta.id)
            .collect();
        assert_eq!(ids, ["example-exposure", "example-dns"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn scan_templates_turn_on_for_the_auto_scan_and_list_as_on() {
        let dir = std::env::temp_dir().join(format!("sniper-templates-{}", uuid::Uuid::new_v4()));
        let first = library(&dir);
        first.import_blocking(&release(), Source::Import).unwrap();
        // A passive-capable template checks captured traffic instead, and an
        // unknown id is nothing to send.
        assert_eq!(
            first
                .set_auto(
                    &[
                        "example-exposure".into(),
                        "example-detect".into(),
                        "example-nope".into()
                    ],
                    true
                )
                .unwrap(),
            (1, 2)
        );
        let ids = |library: &TemplateLibrary| -> Vec<String> {
            library
                .auto_selection()
                .into_iter()
                .map(|meta| meta.id)
                .collect()
        };
        assert_eq!(ids(&first), ["example-exposure"]);
        assert_eq!(first.status().auto_enabled, 1);
        let on = first.list(&ListQuery {
            enabled: Some(true),
            ..ListQuery::default()
        });
        assert_eq!(on.total, 1);
        assert!(on.items[0].enabled);

        let second = library(&dir);
        assert_eq!(ids(&second), ["example-exposure"]);
        second
            .set_auto(&["example-exposure".into()], false)
            .unwrap();
        assert!(ids(&second).is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    // The list counts what is on from these: a template a new release drops
    // is no longer on, for the auto scan as for passive.
    #[test]
    fn a_release_that_drops_a_template_turned_on_no_longer_counts_it() {
        let dir = std::env::temp_dir().join(format!("sniper-templates-{}", uuid::Uuid::new_v4()));
        let library = library(&dir);
        library.import_blocking(&release(), Source::Import).unwrap();
        library
            .set_auto(&["example-exposure".into()], true)
            .unwrap();
        library
            .set_passive(&["example-detect".into()], true)
            .unwrap();
        let without = archive(&[("nuclei-templates-1.0/dns/dns.yaml", DNS.as_bytes())]);
        library.import_blocking(&without, Source::Import).unwrap();
        let status = library.status();
        assert_eq!((status.passive_enabled, status.auto_enabled), (0, 0));
        let _ = fs::remove_dir_all(dir);
    }

    // The box in the list turns a template off in the list of its kind, so one
    // left in the other list would stay on, and nothing would run it.
    #[test]
    fn a_template_whose_kind_changes_stays_on_as_its_new_kind() {
        let dir = std::env::temp_dir().join(format!("sniper-templates-{}", uuid::Uuid::new_v4()));
        let first = library(&dir);
        first.import_blocking(&release(), Source::Import).unwrap();
        first.set_passive(&["example-detect".into()], true).unwrap();
        first.set_auto(&["example-exposure".into()], true).unwrap();
        let on = |library: &TemplateLibrary| {
            let manifest = &library.loaded.read().unwrap().manifest;
            (
                manifest.passive_enabled.clone(),
                manifest.auto_enabled.clone(),
            )
        };

        // Each has the other's requests and matchers now.
        let passive = PASSIVE.replace("example-detect", "example-exposure");
        let active = ACTIVE.replace("example-exposure", "example-detect");
        let swapped = archive(&[
            ("nuclei-templates-1.1/http/detect.yaml", active.as_bytes()),
            (
                "nuclei-templates-1.1/http/exposure.yaml",
                passive.as_bytes(),
            ),
        ]);
        first.import_blocking(&swapped, Source::Import).unwrap();
        let changed = (
            vec!["example-exposure".to_string()],
            vec!["example-detect".to_string()],
        );
        assert_eq!(on(&first), changed);
        assert_eq!(first.passive_set().unwrap().len(), 1);

        // As a manifest written before a new Sniper read the templates
        // differently.
        let written = fs::read_to_string(first.manifest_path()).unwrap();
        let mut manifest: Manifest = serde_json::from_str(&written).unwrap();
        std::mem::swap(&mut manifest.passive_enabled, &mut manifest.auto_enabled);
        crate::session::write_json(&first.manifest_path(), &manifest).unwrap();
        let second = library(&dir);
        assert_eq!(on(&second), changed);

        second.set_auto(&["example-detect".into()], false).unwrap();
        let unsupported = DNS.replace("example-dns", "example-exposure");
        let dropped = archive(&[("nuclei-templates-1.2/dns/dns.yaml", unsupported.as_bytes())]);
        second.import_blocking(&dropped, Source::Import).unwrap();
        assert_eq!(on(&second), (Vec::new(), Vec::new()));
        let _ = fs::remove_dir_all(dir);
    }

    // No template has a value that does not exist, so a misspelt one gave an
    // empty list, as if there were no such templates.
    #[test]
    fn a_severity_or_support_that_does_not_exist_is_refused_with_those_that_do() {
        let ask = |query: serde_json::Value| -> Option<String> {
            query_error(&serde_json::from_value(query).unwrap())
        };
        for wrong in ["urgent", "high,urgent"] {
            assert_eq!(
                ask(json!({ "severity": wrong })).unwrap(),
                "unknown severity `urgent`; use one of critical, high, medium, low, info, unknown"
            );
        }
        assert_eq!(
            ask(json!({ "support": "scan" })).unwrap(),
            "unknown support `scan`; use one of passive, active, unsupported"
        );
        // What the window and older callers send.
        for right in ["", "critical", "High, medium,low,info", "unknown"] {
            assert_eq!(ask(json!({ "severity": right })), None, "{right}");
        }
        for right in ["", "passive", "active", "unsupported"] {
            assert_eq!(ask(json!({ "support": right })), None, "{right}");
        }
        // The protocols are those of the template files.
        assert_eq!(ask(json!({ "protocol": "example" })), None);
    }

    #[test]
    fn lists_sort_by_a_column_and_keep_the_default_order_for_ties() {
        let dir = std::env::temp_dir().join(format!("sniper-templates-{}", uuid::Uuid::new_v4()));
        let library = library(&dir);
        library.import_blocking(&release(), Source::Import).unwrap();
        library
            .set_passive(&["example-detect".into()], true)
            .unwrap();
        let ids = |sort: &str, direction: &str| -> Vec<String> {
            let query = ListQuery {
                sort: Some(sort.into()),
                direction: Some(direction.into()),
                ..ListQuery::default()
            };
            assert_eq!(query_error(&query), None);
            library
                .list(&query)
                .items
                .into_iter()
                .map(|item| item.meta.id)
                .collect()
        };
        // The most severe first, as Findings sorts.
        assert_eq!(
            ids("severity", "asc"),
            ["example-exposure", "example-detect", "example-dns"]
        );
        assert_eq!(
            ids("severity", "desc"),
            ["example-detect", "example-dns", "example-exposure"]
        );
        assert_eq!(
            ids("name", "asc"),
            ["example-detect", "example-dns", "example-exposure"]
        );
        assert_eq!(
            ids("on", "asc"),
            ["example-detect", "example-exposure", "example-dns"]
        );
        assert_eq!(
            ids("mode", "desc"),
            ["example-dns", "example-exposure", "example-detect"]
        );
        assert_eq!(
            ids("tags", "asc"),
            ["example-dns", "example-exposure", "example-detect"]
        );
        for (sort, direction) in [("size", "asc"), ("name", "up")] {
            let query = ListQuery {
                sort: Some(sort.into()),
                direction: Some(direction.into()),
                ..ListQuery::default()
            };
            assert!(query_error(&query).is_some(), "{sort} {direction}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    const WORDS: &str = "id: example-words\ninfo:\n  name: Example Words\n  severity: info\nhttp:\n  - method: GET\n    path: ['{{BaseURL}}/{{word}}']\n    payloads:\n      word: helpers/wordlists/words.txt\n    matchers:\n      - type: status\n        status: [200]\n";
    const MISSING: &str = "id: example-missing\ninfo: {}\nhttp:\n  - path: ['{{BaseURL}}/{{word}}']\n    payloads:\n      word: helpers/wordlists/missing.txt\n    matchers:\n      - type: status\n        status: [200]\n";

    #[test]
    fn payload_files_come_from_the_release() {
        let dir = std::env::temp_dir().join(format!("sniper-templates-{}", uuid::Uuid::new_v4()));
        let first = library(&dir);
        first
            .import_blocking(
                &archive(&[
                    ("nuclei-templates-1.0/http/words.yaml", WORDS.as_bytes()),
                    ("nuclei-templates-1.0/http/missing.yaml", MISSING.as_bytes()),
                    (
                        "nuclei-templates-1.0/helpers/wordlists/words.txt",
                        b"admin\n\nlogin\r\n",
                    ),
                    ("nuclei-templates-1.0/helpers/payloads/key.bin", b"\x00\x01"),
                ]),
                Source::Import,
            )
            .unwrap();
        let status = first.status();
        assert_eq!(
            (status.templates, status.skipped.count),
            (2, 0),
            "{status:?}"
        );
        let words = first.get("example-words").unwrap().meta;
        assert!(words.active_supported, "{:?}", words.reasons);
        assert_eq!(words.requests, 2);
        let missing = first.get("example-missing").unwrap().meta;
        assert_eq!(missing.reasons, ["req:payload_file"]);
        // A reload reads the files back for the scans it compiles.
        let second = library(&dir);
        let meta = second.get("example-words").unwrap().meta;
        assert_eq!(second.compile_active(&meta).unwrap().request_count(), 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_stale_index_is_rebuilt_and_orphans_removed() {
        let dir = std::env::temp_dir().join(format!("sniper-templates-{}", uuid::Uuid::new_v4()));
        let first = library(&dir);
        first.import_blocking(&release(), Source::Import).unwrap();
        let info = first.status().library.unwrap();
        let index = first.dir.join(index_file_name(&info.sha256));
        let mut stale: serde_json::Value =
            serde_json::from_slice(&fs::read(&index).unwrap()).unwrap();
        stale["engine"] = json!(0);
        stale["templates"] = json!([]);
        fs::write(&index, serde_json::to_vec(&stale).unwrap()).unwrap();
        fs::write(first.dir.join("bundle-0000000000000000.ndjson"), b"orphan").unwrap();
        let second = library(&dir);
        assert_eq!(second.status().templates, 3);
        assert!(!second.dir.join("bundle-0000000000000000.ndjson").exists());
        // A corrupt manifest is set aside, not fatal.
        fs::write(second.dir.join("templates.json"), b"{not json").unwrap();
        let third = library(&dir);
        assert_eq!(third.status().state, TaskState::Idle);
        assert_eq!(third.status().templates, 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_download_must_match_the_published_checksum() {
        let dir = std::env::temp_dir().join(format!("sniper-templates-{}", uuid::Uuid::new_v4()));
        let library = library(&dir);
        let error = library
            .import_blocking(
                &release(),
                Source::GitHub {
                    tag: "v1.0.0".into(),
                    expected_sha256: "0".repeat(64),
                },
            )
            .unwrap_err();
        assert!(error.to_string().contains("SHA-256"), "{error}");
        assert_eq!(library.status().templates, 0);
        let bytes = release();
        library
            .import_blocking(
                &bytes,
                Source::GitHub {
                    tag: "v1.0.0".into(),
                    expected_sha256: crate::skill_status::sha256(&bytes),
                },
            )
            .unwrap();
        let info = library.status().library.unwrap();
        assert!(info.verified);
        assert_eq!(info.tag, "v1.0.0");
        let _ = fs::remove_dir_all(dir);
    }

    // An import answered `skipped: 1`, and nothing named the file.
    #[test]
    fn an_import_names_the_files_it_left_out() {
        let dir = std::env::temp_dir().join(format!("sniper-templates-{}", uuid::Uuid::new_v4()));
        let named = |library: &TemplateLibrary| {
            let status = serde_json::to_value(library.status()).unwrap();
            let files = status["skipped_files"].as_array().cloned();
            (status["skipped"].as_u64().unwrap(), files)
        };
        let large = vec![b'#'; model::MAX_TEMPLATE_BYTES + 1];
        let long = format!("id: {}\n", "a b".repeat(400));
        let first = library(&dir);
        first
            .import_blocking(
                &archive(&[
                    ("top/http/broken.yaml", b"id: [\n"),
                    ("top/http/large.yaml", &large),
                    ("top/http/latin.yaml", b"id: caf\xe9\n"),
                    ("top/http/long.yaml", long.as_bytes()),
                    ("top/http/nameless.yaml", b"info: {}\n"),
                    ("top/http/ok.yaml", PASSIVE.as_bytes()),
                ]),
                Source::Import,
            )
            .unwrap();
        let (skipped, files) = named(&first);
        assert_eq!(skipped, 5);
        let files = files.expect("the files that were left out");
        for (at, start) in [
            "http/large.yaml: too large",
            "http/latin.yaml: not UTF-8",
            "http/broken.yaml: yaml: ",
            "http/long.yaml: invalid id: a b",
            "http/nameless.yaml: missing id",
        ]
        .iter()
        .enumerate()
        {
            let file = files[at].as_str().unwrap();
            assert!(file.starts_with(start), "{file}");
            assert!(file.len() < 400, "{} bytes", file.len());
        }
        assert_eq!(named(&library(&dir)), (5, Some(files)), "after a restart");

        // An index of an older version has the number alone, and still loads.
        let sha256 = first.status().library.unwrap().sha256;
        let index = first.dir.join(index_file_name(&sha256));
        let mut old: serde_json::Value =
            serde_json::from_slice(&fs::read(&index).unwrap()).unwrap();
        old.as_object_mut().unwrap().remove("skipped_files");
        fs::write(&index, serde_json::to_vec(&old).unwrap()).unwrap();
        assert_eq!(named(&library(&dir)), (5, None));

        let broken: Vec<_> = (0..30).map(|at| format!("top/{at}.yaml")).collect();
        let mut entries: Vec<(&str, &[u8])> = broken
            .iter()
            .map(|path| (path.as_str(), &b"[]"[..]))
            .collect();
        entries.push(("top/ok.yaml", PASSIVE.as_bytes()));
        first
            .import_blocking(&archive(&entries), Source::Import)
            .unwrap();
        let (skipped, files) = named(&first);
        assert_eq!((skipped, files.unwrap().len()), (30, 20));
        first
            .import_blocking(&archive(&entries[30..]), Source::Import)
            .unwrap();
        assert_eq!(named(&first), (0, None));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn checking_a_release_reports_how_far_it_got() {
        let entries = vec![
            ("http/a.yaml".to_string(), ACTIVE.to_string(), 0, 1),
            ("http/b.yaml".to_string(), PASSIVE.to_string(), 1, 1),
        ];
        let seen = std::cell::RefCell::new(Vec::new());
        index_entries(
            entries,
            &HashMap::new(),
            Skipped::default(),
            &|done, total| seen.borrow_mut().push((done, total)),
        );
        assert_eq!(seen.borrow().last(), Some(&(2, 2)));
    }

    #[test]
    fn hostile_archives_are_refused() {
        assert!(unpack(b"not gzip").is_err());
        assert!(unpack(&archive(&[("top/README.md", b"x")])).is_err());
        let large = vec![b'#'; model::MAX_TEMPLATE_BYTES + 1];
        let unpacked = unpack(&archive(&[
            ("top/http/large.yaml", &large),
            ("top/http/ok.yaml", PASSIVE.as_bytes()),
        ]))
        .unwrap();
        assert_eq!(unpacked.skipped.count, 1);
        assert_eq!(unpacked.files.len(), 1);
        assert_eq!(unpacked.files[0].0, "http/ok.yaml");
    }

    #[test]
    fn release_tags_are_plain_versions() {
        assert!(valid_tag("v10.5.0"));
        assert!(valid_tag("10.5"));
        assert!(!valid_tag("v10.5.0/../../x"));
        assert!(!valid_tag("v1"));
        assert!(!valid_tag(""));
    }
}
