//! Scripts that a captured script names and that nobody loaded. An app loads the
//! code of a screen when the screen is opened, so the endpoints of a screen
//! that the account does not have are in a file that no request went to. With
//! them go their source maps, which have the code as it was written.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::Instant;
use url::Url;
use uuid::Uuid;

use super::{read_aside, requests::MAX_ADDRESS, NotCalledList, MAX_ROWS};
use crate::{
    access::{is_conditional, Going},
    agent::acts::{is_as_allowed, Allowed},
    api::{
        agent_token, begin_session_proxy_operation, resolve_read_session_for_optional_id,
        resolve_session_for_optional_id,
    },
    event_log::{count_of, EventLevel},
    model::{EditableRequest, HeaderRecord, TransactionRecord},
    proxy::{try_send_replay_request_for_session, SentFrom},
    recon_sources::{inline_scripts, is_javascript_document, js_literals},
    scanner::{origin_is_same_site, percent_decode},
    scope::is_host_in_scope,
    session::SessionContext,
    sign_ins,
    source_maps::{is_map, is_map_path, Named},
    state::AppState,
};

/// What one press gets, and the least time between two requests.
const AT_MOST: usize = 300;
const BETWEEN: Duration = Duration::from_millis(500);
/// So many answers without a script, before the first script, end it. It is the
/// same for maps, and an origin that had none so often is not asked again.
const IN_VAIN: usize = 5;
/// Where no map of a folder is named, so many of its scripts are tried.
const TRIED: usize = 2;
/// What the answers to one press for maps may come to, about in bytes.
const MOST_OF_MAPS: usize = if cfg!(test) { 1 << 20 } else { 256 << 20 };

/// What is read of one text: the names in it, and webpack's functions that make
/// some, for each of which the text is searched again.
const MAX_NAMES: usize = 20_000;
const MAX_FUNCTIONS: usize = 200;
/// The first names of Vite's list, one of which tells the base of all.
const MAX_TRIED: usize = 1_000;
/// Of the name of a chunk. A build writes less than ten.
const MAX_PARTS: usize = 100;

/// A script that a captured one names, or a source map.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NotLoaded {
    pub url: String,
    /// The request that brought the script that names it.
    pub named_in: Uuid,
    /// The script names no map, and this is where most builds put it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guessed: bool,
}

impl NotLoaded {
    pub fn is_map(&self) -> bool {
        is_map_path(&self.url)
    }
}

/// The scripts and the maps that HTTP does not have, as the captured scripts
/// are read.
#[derive(Default)]
pub(super) struct Missing {
    /// The origin and the path of each one that it has. The query is mostly a
    /// version of the same file.
    known: HashSet<(String, String)>,
    /// The same for the maps that were asked for, and whether one was there.
    asked: HashMap<(String, String), bool>,
    include: Vec<String>,
    exclude: Vec<String>,
    pub(super) scripts: Vec<NotLoaded>,
    maps: Vec<NotLoaded>,
    /// The scripts that say nothing of a map, with their size.
    silent: Vec<(usize, Url, Uuid)>,
    /// Whether a text named more than was read of it.
    pub(super) partial: bool,
}

impl Missing {
    pub(super) fn new(
        mut known: HashSet<(String, String)>,
        asked: HashMap<(String, String), bool>,
        include: Vec<String>,
        exclude: Vec<String>,
    ) -> Self {
        known.extend(asked.keys().cloned());
        Self {
            known,
            asked,
            include,
            exclude,
            ..Self::default()
        }
    }

    pub(super) fn add(&mut self, named_by: Uuid, page: &Url, named: &[Url]) {
        // The list has no room for more.
        if self.scripts.len() > MAX_ROWS {
            return;
        }
        for url in named {
            if self.is_wanted(page, url) && self.known.insert(place_of(url)) {
                self.scripts.push(NotLoaded {
                    url: url.to_string(),
                    named_in: named_by,
                    guessed: false,
                });
            }
        }
    }

    fn is_wanted(&self, page: &Url, url: &Url) -> bool {
        let (host, site) = (host_of(url), page.origin().ascii_serialization());
        // Without a Scope they are those of the page's own site.
        is_host_in_scope(&host, &self.include, &self.exclude)
            && (!self.include.is_empty() || origin_is_same_site(&site, url.scheme(), &host))
    }

    /// What `script`, of `size` bytes, says of its map.
    pub(super) fn add_map(
        &mut self,
        id: Uuid,
        page: &Url,
        script: &Url,
        size: usize,
        named: &Named,
    ) {
        match named {
            Named::At(url) if self.is_wanted(page, url) && self.known.insert(place_of(url)) => {
                self.maps.push(NotLoaded {
                    url: url.to_string(),
                    named_in: id,
                    guessed: false,
                });
            }
            Named::Nowhere if is_script(script.path()) && self.is_wanted(page, script) => {
                self.silent.push((size, script.clone(), id));
            }
            _ => {}
        }
    }

    /// The maps to ask for: those that are named, and a few that may be beside
    /// a script. A build has the maps of all its scripts or of none, so a folder
    /// goes on where one was there, and is left alone where `TRIED` were not.
    pub(super) fn maps(&mut self) -> Vec<NotLoaded> {
        let folder = |path: &str| path[..path.rfind('/').map_or(0, |at| at + 1)].to_string();
        // Whether one was there, and how many were not, of a folder and of a
        // whole origin, which is the folder "".
        let mut had: HashMap<(String, String), (bool, usize)> = HashMap::new();
        for ((origin, path), was_there) in &self.asked {
            for folder in [folder(path), String::new()] {
                let had = had.entry((origin.clone(), folder)).or_default();
                had.0 |= was_there;
                had.1 += usize::from(!was_there);
            }
        }
        let is_in_vain = |had: &HashMap<_, (bool, usize)>, origin: &str| {
            let of_all = had.get(&(origin.to_string(), String::new()));
            of_all.is_some_and(|(is_one, missed)| !is_one && *missed >= IN_VAIN)
        };
        let mut maps = std::mem::take(&mut self.maps);
        maps.retain(|map| {
            let origin = Url::parse(&map.url).map(|it| place_of(&it).0);
            origin.is_ok_and(|it| !is_in_vain(&had, &it))
        });
        // The code of the app itself is in the largest ones.
        let mut silent = std::mem::take(&mut self.silent);
        silent.sort_by(|a, b| (b.0, &a.1).cmp(&(a.0, &b.1)));
        for (_, mut url, named_in) in silent {
            url.set_path(&format!("{}.map", url.path()));
            url.set_query(None);
            url.set_fragment(None);
            let (origin, path) = place_of(&url);
            let folder = (origin.clone(), folder(&path));
            let (is_one, tried) = had.get(&folder).copied().unwrap_or_default();
            if !is_one && (tried >= TRIED || is_in_vain(&had, &origin))
                || !self.known.insert((origin.clone(), path))
            {
                continue;
            }
            had.entry(folder).or_default().1 += 1;
            had.entry((origin, String::new())).or_default().1 += 1;
            maps.push(NotLoaded {
                url: url.to_string(),
                named_in,
                guessed: true,
            });
        }
        maps
    }
}

/// The origin and the path that tell one file from another.
fn place_of(url: &Url) -> (String, String) {
    let origin = url.origin().ascii_serialization();
    (origin, percent_decode(url.path()))
}

/// The scripts that a captured one, or a page, names, had or not.
pub(super) fn named(script: Option<&Url>, page: &Url, body: &str, cut: &Cell<bool>) -> Vec<Url> {
    let mut found = Vec::new();
    if script.is_some() {
        named_in(script, page, body, &mut found, cut);
    } else {
        let (base, texts) = inline_scripts(page, body);
        for text in texts {
            named_in(None, &base, text, &mut found, cut);
        }
    }
    found
}

fn host_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    }
}

/// Whether the name of a file is that of a script.
pub(super) fn is_script(path: &str) -> bool {
    [".js", ".mjs"].iter().any(|end| path.ends_with(end))
}

fn regex<'a>(kept: &'a OnceLock<Regex>, pattern: &str) -> &'a Regex {
    kept.get_or_init(|| Regex::new(pattern).expect("a valid pattern"))
}

/// The scripts that the one at `script`, or one in the page itself, loads, as
/// Vite, Next.js and webpack write them down. What is not read to the letter
/// gives none: a name that was made up is a request to nothing. It is `cut` when
/// it names more than is read.
fn named_in(script: Option<&Url>, page: &Url, body: &str, found: &mut Vec<Url>, cut: &Cell<bool>) {
    static IMPORT: OnceLock<Regex> = OnceLock::new();
    static LIST: OnceLock<Regex> = OnceLock::new();
    // What stands before the text. `a.import(` is a method of the app's own.
    let import = regex(&IMPORT, r"(?:^|[^\w$.])(?:import\s*\(?|from)\s*$");
    let list = regex(&LIST, r"__vite__(?:mapDeps|fileDeps)\b[^\[\]]*\[\s*$");
    let at = script.unwrap_or(page);
    let is_manifest = at.path().ends_with("/_buildManifest.js");
    // It is in `/_next/static/<build>/`, and its names are below `/_next/`.
    let next = is_manifest.then(|| at.join("../../").ok()).flatten();

    let (before_it, mut listed) = (found.len(), Vec::new());
    let (mut end, mut in_list) = (0, false);
    for literal in js_literals(body) {
        if found.len() + listed.len() >= MAX_NAMES {
            cut.set(true);
            break;
        }
        // Where its quote is.
        let start = literal.as_ptr() as usize - body.as_ptr() as usize - 1;
        let before = &body[end..start];
        end = start + literal.len() + 2;
        in_list = in_list && before.trim() == ","
            || before.trim_end().ends_with('[') && list.is_match(before);
        // Most texts name nothing, and a copy of each takes the longest.
        if !in_list && next.is_none() && !literal.starts_with(['.', '/', 'h', '\\']) {
            continue;
        }
        let name = literal.replace("\\u002F", "/").replace("\\u002f", "/");
        if in_list {
            listed.push(name);
        } else if let Some(next) = &next {
            let is_file = name.starts_with("static/");
            found.extend(is_file.then(|| script_at(next, &name, cut)).flatten());
        } else if is_address(&name) && import.is_match(before) {
            found.extend(script_at(at, &name, cut));
        }
    }
    // The list has names below the base of the app, which no text says. One of
    // them is also imported from beside the script, and that tells it.
    let own = &found[before_it..];
    let base = listed.iter().take(MAX_TRIED).find_map(|name| {
        let base = own.iter().find_map(|url| {
            let base = url.as_str().strip_suffix(name.as_str());
            base.filter(|it| it.ends_with('/'))
        });
        Url::parse(base?).ok()
    });
    if base.is_none() && listed.len() > MAX_TRIED {
        cut.set(true);
    }
    let listed = listed.iter().filter_map(|name| {
        let base = if is_address(name) {
            Some(at)
        } else {
            base.as_ref()
        };
        script_at(base?, name, cut)
    });
    found.extend(listed.collect::<Vec<_>>());
    chunks(script, page, body, found, cut);
}

/// Whether a name is an address, and not that of a package or below a base.
fn is_address(name: &str) -> bool {
    ["./", "../", "/", "https://", "http://"]
        .iter()
        .any(|start| name.starts_with(start))
}

fn script_at(base: &Url, name: &str, cut: &Cell<bool>) -> Option<Url> {
    // A long base makes a long text of many short names.
    if base.path().len() + name.len() > MAX_ADDRESS {
        cut.set(true);
        return None;
    }
    // A value, or a place that the server fills in, is in it.
    if name.contains(|it: char| it.is_whitespace() || "\\{}<>".contains(it)) {
        return None;
    }
    // As a browser asks for it. `Url` leaves the brackets of `[id]` alone.
    let url = base
        .join(&name.replace('[', "%5B").replace(']', "%5D"))
        .ok()?;
    let is_plain = matches!(url.scheme(), "http" | "https") && url.username().is_empty();
    (is_plain && is_script(url.path())).then_some(url)
}

/// A text of a script, in any of its quotes and with nothing in it to work out.
const TEXT: &str = r#"(?:"[^"\\\n]*"|'[^'\\\n]*'|`[^`\\$]*`)"#;
const WORD: &str = "[A-Za-z0-9_$]+";

/// A part of the name of a chunk.
enum Part<'a> {
    Text(&'a str),
    Number,
    /// What a table has for the number, and whether the number stands for what
    /// is not in it.
    Table(HashMap<String, &'a str>, bool),
}

/// The files of webpack's function that makes a name of a chunk's number:
/// `n.u=e=>"js/"+({12:"admin"}[e]||e)+"."+{12:"4c1f",40:"9d0c"}[e]+".js"`. The
/// tables have the numbers. In webpack 4 `n.p+` stands before the name.
fn chunks(script: Option<&Url>, page: &Url, body: &str, found: &mut Vec<Url>, cut: &Cell<bool>) {
    static NAME: OnceLock<Regex> = OnceLock::new();
    static PART: OnceLock<Regex> = OnceLock::new();
    static ENTRY: OnceLock<Regex> = OnceLock::new();
    let entry = format!(r"(?<key>{WORD}|{TEXT})\s*:\s*(?<value>{TEXT})");
    let entries = entry.replace("?<key>", "?:").replace("?<value>", "?:");
    // With no name for any number, webpack writes `({}[e]||e)`.
    let table = format!(r"\{{\s*(?:{entries}\s*,?\s*)*\}}");
    let looked_up = format!(r"(?:{table}|\(\s*{table}\s*\))\s*\[\s*{WORD}\s*\]");
    let part = format!(r"(?:{TEXT}|{looked_up}|\(\s*{looked_up}\s*\|\|\s*{WORD}\s*\)|{WORD})");
    let name = regex(
        &NAME,
        // Next.js has the whole name of some, one after the other, in front.
        // The boundary is of ASCII alone: with one of Unicode the regex crate goes on
        // ten times as slow from the first letter that is not, in the whole script.
        &format!(
            r"(?<of>{WORD})(?:\.p\s*\+\s*|\.u\s*=\s*(?:function\s*\(\s*{WORD}\s*\)|\(?\s*{WORD}\s*\)?\s*=>)\s*(?:\{{\s*(?://[^\n]*\s*)*return(?-u:\b))?\s*(?<whole>(?:{WORD}\s*===\s*{WORD}\s*\?\s*{TEXT}\s*:\s*)*))(?<name>(?:{part}\s*\+\s*)+{TEXT})\s*(?<more>\+?)"
        ),
    );
    let part = regex(
        &PART,
        &format!(
            r"(?<table>{table})\s*\)?\s*\[\s*(?<by>{WORD})\s*\](?<or>\s*\|\|\s*{WORD})?|(?<text>{TEXT})|(?<number>{WORD})"
        ),
    );
    let entry = regex(&ENTRY, &entry);

    let mut publics = None;
    for (at, function) in name.captures_iter(body).enumerate() {
        if at >= MAX_FUNCTIONS {
            return cut.set(true);
        }
        if !function["more"].is_empty() {
            continue;
        }
        let publics = publics.get_or_insert_with(|| public_paths(body));
        let public = publics.get(&function["of"]).copied();
        let public = public.unwrap_or(Some(Public::FromScript("")));
        let Some(public) = public else {
            continue;
        };
        let mut by = None;
        let mut is_one = true;
        let mut parts = Vec::new();
        let name = function.name("name").map_or("", |it| it.as_str());
        for it in part.captures_iter(name) {
            if let Some(word) = it.name("by").or(it.name("number")) {
                is_one &= *by.get_or_insert(word.as_str()) == word.as_str();
            }
            parts.push(match (it.name("table"), it.name("text")) {
                (Some(table), _) => {
                    let of = entry.captures_iter(table.as_str());
                    let of = of.map(|it| (key(&it["key"]), it.name("value")));
                    let of =
                        of.map(|(key, value)| (key, value.map_or("", |it| inner(it.as_str()))));
                    Part::Table(of.collect(), it.name("or").is_some())
                }
                (_, Some(text)) => Part::Text(inner(text.as_str())),
                _ => Part::Number,
            });
        }
        // The table without a way around it has every number.
        let tables = parts.iter().filter_map(|it| match it {
            Part::Table(of, or) => Some((or, of)),
            _ => None,
        });
        let numbers = tables.min_by_key(|(or, _)| **or).filter(|_| is_one);
        let Some((_, numbers)) = numbers else {
            continue;
        };
        // Each name would be as long.
        if parts.len() > MAX_PARTS || public.path().len() > MAX_ADDRESS {
            cut.set(true);
            continue;
        }
        let mut numbers: Vec<_> = numbers.keys().collect();
        numbers.sort_by_key(|number| (number.len(), *number));
        if numbers.len() > MAX_NAMES {
            cut.set(true);
            numbers.truncate(MAX_NAMES);
        }
        let made = numbers.into_iter().filter_map(|number| {
            parts.iter().try_fold(String::new(), |name, part| {
                let part = match part {
                    Part::Text(text) => text,
                    Part::Number => number.as_str(),
                    Part::Table(of, or) => match of.get(number) {
                        Some(value) => value,
                        None => or.then_some(number.as_str())?,
                    },
                };
                if name.len() + part.len() > MAX_ADDRESS {
                    cut.set(true);
                    return None;
                }
                Some(name + part)
            })
        });
        let whole = function.name("whole").map_or("", |it| it.as_str());
        let whole = part.captures_iter(whole).filter_map(|it| it.name("text"));
        let whole = whole.map(|it| inner(it.as_str()).to_string());
        for name in whole.chain(made) {
            if found.len() >= MAX_NAMES {
                return cut.set(true);
            }
            found.extend(match public {
                Public::Path(path) => script_at(page, &format!("{path}{name}"), cut),
                Public::FromScript(path) => {
                    script.and_then(|script| script_at(script, &format!("{path}{name}"), cut))
                }
            });
        }
    }
}

/// Where webpack's files are: a path of the page, or one from the folder of the
/// script, which is where they are too when nothing is said. One in a page has
/// no folder.
#[derive(Clone, Copy)]
enum Public<'a> {
    Path(&'a str),
    FromScript(&'a str),
}

impl<'a> Public<'a> {
    fn path(self) -> &'a str {
        match self {
            Self::Path(path) | Self::FromScript(path) => path,
        }
    }
}

/// What each `n.p` is set to, by the `n` whose function names the chunks, or
/// `None` where only the running page knows it. Read once for all functions, as
/// a text can have a hundred thousand. The minifier calls other things `n` as
/// well, so one that is not understood counts only where no other is.
fn public_paths(body: &str) -> HashMap<&str, Option<Public<'_>>> {
    static SET: OnceLock<Regex> = OnceLock::new();
    let set = regex(
        &SET,
        &format!(
            r"(?<of>{WORD})\.p\s*=\s*(?:(?<asks>(?:window|self|globalThis)\b)|(?<path>{TEXT})|(?<from>{WORD})(?:\s*\+\s*(?<more>{TEXT}))?)?\s*(?<end>[,;)}}]|$)?"
        ),
    );
    // How much each says: a path over one from the script, over one that is not
    // understood. Of two that say as much the last one counts.
    let mut said: HashMap<&str, (u8, Option<Public>)> = HashMap::new();
    for it in set.captures_iter(body) {
        let text = |name: &str| it.name(name).map(|it| inner(it.as_str()));
        let new = match (
            it.name("asks"),
            it.name("end"),
            text("path"),
            it.name("from"),
        ) {
            (Some(_), ..) => (3, None),
            (_, Some(_), Some(text), _) => (2, Some(Public::Path(text))),
            (_, Some(_), _, Some(_)) => {
                let more = text("more").unwrap_or_default();
                (1, Some(Public::FromScript(more)))
            }
            _ => (0, None),
        };
        let of = it.name("of").map_or("", |it| it.as_str());
        let old = said.entry(of).or_insert(new);
        if new.0 >= old.0 {
            *old = new;
        }
    }
    said.into_iter().map(|(of, (_, it))| (of, it)).collect()
}

fn inner(text: &str) -> &str {
    &text[1..text.len() - 1]
}

/// A key of a table. The minifier writes 1000 as `1e3`.
fn key(written: &str) -> String {
    match written.parse::<f64>() {
        Ok(number) if written.starts_with(|it: char| it.is_ascii_digit()) => number.to_string(),
        _ if written.starts_with(['"', '\'', '`']) => inner(written).to_string(),
        _ => written.to_string(),
    }
}

/// How many scripts are left of those that a session gets now.
#[derive(Default)]
pub(crate) struct Left(Mutex<Option<usize>>);

impl Left {
    fn at(&self) -> std::sync::MutexGuard<'_, Option<usize>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn now(&self) -> Option<usize> {
        *self.at()
    }

    /// `None` while the session gets others.
    fn begin(self: &Arc<Self>) -> Option<Getting> {
        let mut left = self.at();
        left.is_none().then(|| {
            *left = Some(0);
            Getting(self.clone())
        })
    }
}

struct Getting(Arc<Left>);

impl Drop for Getting {
    fn drop(&mut self) {
        *self.0.at() = None;
    }
}

/// What came of it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Got {
    /// In the words that everybody reads.
    pub says: String,
    pub planned: usize,
    pub sent: usize,
    /// How many of them were scripts.
    pub read: usize,
    /// And how many were source maps.
    #[serde(default)]
    pub maps: usize,
    /// How many endpoints the list has more.
    pub endpoints: usize,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(
        "/api/target/service-map/get-scripts",
        post(get_scripts).get(left),
    )
}

/// What one press gets of the scripts and the maps that a list names.
pub fn first_to_get(list: NotCalledList) -> Vec<NotLoaded> {
    let all = list.scripts.into_iter().chain(list.maps);
    all.take(AT_MOST).collect()
}

/// What the person lets through: each script, and who asks for it. Not which
/// request names it: an app that loads itself again would never be let through.
pub(crate) async fn reads(session: &SessionContext, scripts: &[NotLoaded]) -> serde_json::Value {
    let ids: HashSet<_> = scripts.iter().map(|script| Some(script.named_in)).collect();
    let ids: Vec<_> = ids.into_iter().collect();
    let read = |record: &TransactionRecord| Some((record.id, record.clone()));
    let named_by = session.store.read_without_bodies(&ids, read).await;
    let named_by: HashMap<_, _> = named_by.into_iter().flatten().collect();
    let each = scripts.iter().map(|script| {
        let request = named_by
            .get(&script.named_in)
            .zip(Url::parse(&script.url).ok());
        let who = request.map(|(it, url)| sign_ins::who(&request_for(it, &url).headers));
        json!((&script.url, who))
    });
    each.collect()
}

#[derive(Deserialize)]
struct GetScripts {
    #[serde(default)]
    session_id: Option<Uuid>,
}

/// How many are left. The list says it too, but takes a second for 60 MB of
/// scripts.
async fn left(State(state): State<Arc<AppState>>, Query(asked): Query<GetScripts>) -> Response {
    match resolve_read_session_for_optional_id(&state, asked.session_id).await {
        Ok(session) => Json(json!({ "getting": session.scripts_left.now() })).into_response(),
        Err(response) => response,
    }
}

async fn get_scripts(
    State(state): State<Arc<AppState>>,
    allowed: Allowed,
    headers: HeaderMap,
    Json(asked): Json<GetScripts>,
) -> Response {
    match got(&state, &allowed, &headers, asked.session_id).await {
        Ok(got) => Json(got).into_response(),
        Err(response) => response,
    }
}

async fn got(
    state: &Arc<AppState>,
    allowed: &Allowed,
    headers: &HeaderMap,
    session: Option<Uuid>,
) -> Result<Got, Response> {
    let refuse = |why: &'static str| (StatusCode::CONFLICT, why).into_response();
    let broke_off = |_| {
        let why = "It broke off. HTTP has the scripts that came.";
        (StatusCode::INTERNAL_SERVER_ERROR, why).into_response()
    };
    let going = Going::begin(state, headers)?;
    let session = resolve_session_for_optional_id(state, session).await?;
    let getting = session.scripts_left.begin();
    let getting = getting.ok_or_else(|| refuse("The scripts are being fetched already."))?;
    let list = read_aside(session.clone()).await.map_err(broke_off)?;
    let (before, scripts) = (list.endpoints.len(), first_to_get(list));
    if scripts.is_empty() {
        return Err(refuse("No script is named that HTTP does not have."));
    }
    let changed = |why| (StatusCode::CONFLICT, why).into_response();
    let reads = reads(&session, &scripts).await;
    is_as_allowed(allowed, || reads).map_err(changed)?;
    let agent = agent_token(headers).map(str::to_string);
    // It outlives its caller by the request that is out, which gets its row.
    let waits = Arc::new(());
    let caller = Arc::downgrade(&waits);
    let state = state.clone();
    let run = tokio::spawn(async move {
        let may_go_on = || {
            let agent = agent.as_ref();
            !going.is_stopped()
                && caller.strong_count() > 0
                && agent.is_none_or(|it| state.agents.may_send(it))
        };
        let mut came = get(&state, &session, &scripts, &getting, may_go_on).await;
        if going.is_stopped() && came.got.sent < came.got.planned {
            came.stopped = Some(format!("after {}", count_of(came.got.sent, "request")));
        }
        let after = read_aside(session.clone()).await;
        came.is_part = after.as_ref().is_ok_and(|it| it.partial);
        came.got.endpoints = after.map_or(0, |it| it.endpoints.len().saturating_sub(before));
        came.got.says = came.says();
        if came.got.sent > 0 {
            let (log, says) = (&session.event_log, came.got.says.clone());
            log.push_about(EventLevel::Info, "map", "Scripts fetched", says, "map")
                .await;
        }
        came.got
    });
    run.await.map_err(broke_off)
}

/// A run, as its answers come in.
#[derive(Default)]
struct Came {
    got: Got,
    scripts: Missed,
    maps: Missed,
    sent_for_maps: usize,
    size_of_maps: usize,
    /// "at 429" where the server wants fewer requests, "at 64 MB" where the maps
    /// are enough, or "after 2 requests" where the person stopped it.
    stopped: Option<String>,
    /// The list has no room for all endpoints, so a few more says little.
    is_part: bool,
}

/// The ones that did not come.
#[derive(Default)]
struct Missed {
    all: usize,
    /// Answers with a page, which is what an app gives for any path.
    pages: usize,
    unanswered: usize,
    /// Why the first one that was not sent, or not answered, was not.
    why: Option<String>,
}

impl Missed {
    fn why(&self) -> String {
        // It can be a sentence of its own, and stands in one.
        let why = self.why.as_ref();
        let why = why.map(|why| format!(": {}", why.trim_end_matches('.')));
        why.unwrap_or_default()
    }
}

impl Came {
    fn says(&self) -> String {
        let Got {
            sent,
            read,
            maps,
            endpoints,
            ..
        } = self.got;
        if sent > 0 && self.scripts.pages == sent && self.stopped.is_none() {
            return "These names lead to no scripts.".to_string();
        }
        let mut says = Vec::new();
        if read > 0 {
            let read = count_of(read, "script");
            says.push(format!(
                "{read} read, {} more",
                count_of(endpoints, "endpoint")
            ));
            if self.is_part {
                says.push("Not all endpoints are listed".to_string());
            }
        }
        let Missed { all: missing, .. } = self.scripts;
        if missing > 0 {
            let (sent, why) = (sent - self.sent_for_maps, self.scripts.why());
            says.push(format!("{missing} of {sent} did not come{why}"));
        }
        match (maps, self.maps.all) {
            (0, 0) => {}
            (0, _) if self.maps.why.is_none() => says.push("No source maps are there".to_string()),
            (_, 0) => says.push(format!("{} read", count_of(maps, "source map"))),
            (_, missing) => says.push(format!(
                "{maps} of {} read{}",
                count_of(maps + missing, "source map"),
                self.maps.why()
            )),
        }
        let stopped = self.stopped.as_ref();
        says.extend(stopped.map(|when| format!("Stopped {when}")));
        says.iter()
            .map(|it| format!("{it}."))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Asks for one after the other.
async fn get(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    scripts: &[NotLoaded],
    getting: &Getting,
    may_go_on: impl Fn() -> bool,
) -> Came {
    let mut came = Came::default();
    came.got.planned = scripts.len();
    let mut next = Instant::now();
    for (at, script) in scripts.iter().enumerate() {
        *getting.0.at() = Some(scripts.len() - at);
        tokio::time::sleep_until(next).await;
        next = Instant::now() + BETWEEN;
        // Held for one request at a time: a switch or a delete of the session
        // would wait minutes for all of them.
        let held = begin_session_proxy_operation(state, session, None, None).await;
        let (true, Ok(_held)) = (may_go_on(), held) else {
            break;
        };
        // The Scope can be another one by now.
        let (include, exclude) = session.runtime.scope_lists().await;
        let Ok(url) = Url::parse(&script.url) else {
            continue;
        };
        if !is_host_in_scope(&host_of(&url), &include, &exclude) {
            continue;
        }
        let Some(named_by) = session.store.get(script.named_in).await else {
            continue;
        };
        let request = request_for(&named_by, &url);
        let for_map = script.is_map();
        let sent = try_send_replay_request_for_session(
            state.clone(),
            session.clone(),
            request,
            None,
            None,
            None,
            if for_map {
                SentFrom::SourceMap
            } else {
                SentFrom::Script
            },
            &[],
        );
        came.got.sent += 1;
        came.sent_for_maps += usize::from(for_map);
        let missed = if for_map {
            &mut came.maps
        } else {
            &mut came.scripts
        };
        match sent.await {
            Err(error) => {
                missed.all += 1;
                missed.unanswered += 1;
                missed.why.get_or_insert(error.to_string());
            }
            Ok(record) => {
                let response = record.response.as_ref();
                let kind = response.and_then(|it| it.content_type.as_deref());
                let kind = kind.unwrap_or_default().to_ascii_lowercase();
                let is_there = matches!(record.status, Some(200..=299));
                let busy = record.status.filter(|status| matches!(status, 429 | 503));
                came.stopped = busy.map(|status| format!("at {status}"));
                if for_map {
                    // Kept as whole as a map, whatever it is.
                    came.size_of_maps += response.map_or(0, |it| it.body_preview.len());
                }
                if for_map && is_there && response.is_some_and(is_map) {
                    came.got.maps += 1;
                } else if !for_map && is_there && is_javascript_document(&url, &kind) {
                    came.got.read += 1;
                } else {
                    missed.all += usize::from(busy.is_none());
                    missed.pages += usize::from(kind.contains("html"));
                }
            }
        }
        if came.size_of_maps >= MOST_OF_MAPS {
            came.stopped = Some(format!("at {} MB", MOST_OF_MAPS >> 20));
        }
        let is_in_vain = came.got.read == 0
            && came.scripts.pages + came.scripts.unanswered >= IN_VAIN
            || came.got.maps == 0 && came.maps.all >= IN_VAIN;
        if came.stopped.is_some() || is_in_vain {
            break;
        }
    }
    came
}

/// The request for a script, as a browser makes it for the page that has the
/// script which names it.
pub(crate) fn request_for(named_by: &TransactionRecord, url: &Url) -> EditableRequest {
    let mut request = named_by.editable_request();
    request.method = "GET".to_string();
    request.body.clear();
    request.preview_truncated = false;
    let is_of_that_one = |header: &HeaderRecord| {
        let name = header.name.trim().to_ascii_lowercase();
        is_conditional(header)
            || name.starts_with("content-")
            || matches!(&*name, "range" | "if-range" | "transfer-encoding")
    };
    request.headers.retain(|header| !is_of_that_one(header));
    let address = format!("{}://{}{}", named_by.scheme, named_by.host, named_by.path);
    let kind = named_by.response.as_ref();
    let kind = kind.and_then(|it| it.content_type.as_deref());
    if kind.is_some_and(|it| it.to_ascii_lowercase().contains("html")) {
        // It asked for a page, and from another one.
        request.headers.retain(|header| {
            let name = header.name.trim().to_ascii_lowercase();
            let is_of_a_page = ["accept", "origin", "referer", "upgrade-insecure-requests"];
            !is_of_a_page.contains(&&*name) && !name.starts_with("sec-fetch-")
        });
        let own = [("Accept", "*/*"), ("Referer", &*address)];
        request
            .headers
            .extend(own.map(|(name, value)| HeaderRecord {
                name: name.to_string(),
                value: value.to_string(),
            }));
    }
    if Url::parse(&address).map(|it| it.origin()) != Ok(url.origin()) {
        request.scheme = url.scheme().to_string();
        request.host = host_of(url);
        sign_ins::put(&mut request.headers, &[]);
        for header in &mut request.headers {
            match &*header.name.trim().to_ascii_lowercase() {
                "host" => header.value = host_of(url),
                // A browser tells another origin no more than this.
                "referer" => {
                    if let Ok(referer) = Url::parse(&header.value) {
                        header.value = format!("{}/", referer.origin().ascii_serialization());
                    }
                }
                _ => {}
            }
        }
    }
    let query = url.query().map(|query| format!("?{query}"));
    request.path = format!("{}{}", url.path(), query.unwrap_or_default());
    request
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_map_is_asked_for_where_one_is_named_and_a_few_where_none_is() {
        const JS: &str = "https://shop.example.com/js";
        // Each script with its size: `a.js 9 > a.js.map` names a map, `a.js 9 =`
        // has it inside and `a.js 9` says nothing.
        for (why, scripts, asked, expected) in [
            (
                "named",
                "a.js 9 > a.js.map, b.js 9 > /maps/b.js.map?1",
                "",
                "a.js.map /maps/b.js.map?1",
            ),
            ("inside", "a.js 9 =", "", ""),
            ("named and here", "a.js 9 > a.js.map", "+a.js.map", ""),
            ("named and not there", "a.js 9 > a.js.map", "-a.js.map", ""),
            (
                "another site",
                "a.js 9 > https://maps.example.org/a.js.map",
                "",
                "",
            ),
            (
                "two of a folder, the largest",
                "a.js 1, b.js?v=2 3, c.js 2",
                "",
                "b.js.map? c.js.map?",
            ),
            (
                "each folder",
                "a.js 1, b/b.js 1, b/c.js 1",
                "",
                "a.js.map? b/b.js.map? b/c.js.map?",
            ),
            (
                "none was there",
                "a.js 1, b.js 1, c.js 1",
                "-a.js.map, -b.js.map",
                "",
            ),
            (
                "one was there",
                "a.js 1, b.js 1, c.js 1",
                "-a.js.map, +b.js.map",
                "c.js.map?",
            ),
            ("one of a style", "a.js 1", "+a.css.map", "a.js.map?"),
            (
                "one was there, in another folder",
                "a.js 1, b.js 1, c.js 1, d.js 1",
                "+b/b.js.map, -a.js.map",
                "b.js.map?",
            ),
            (
                "an origin with many folders",
                "a/1.js 1, b/1.js 1, c/1.js 1, d/1.js 1, e/1.js 1, f/1.js 1, g/1.js 1",
                "",
                "a/1.js.map? b/1.js.map? c/1.js.map? d/1.js.map? e/1.js.map?",
            ),
            (
                "an origin that had none of five has none",
                "a/1.js 1, b/1.js 1 > 1.js.map",
                "-1.map, -2.map, -3.map, -4.map, -5.map",
                "",
            ),
            (
                "and one that had one among more has the rest",
                "a/1.js 1, b/1.js 1 > 1.js.map",
                "-1.map, -2.map, -3.map, -4.map, -5.map, +6.map",
                "b/1.js.map a/1.js.map?",
            ),
            ("a name that is not a script's", "app 9", "", ""),
        ] {
            let list = |text: &'static str| text.split(", ").filter(|it| !it.is_empty());
            let base = Url::parse(&format!("{JS}/")).unwrap();
            let asked = list(asked).map(|it| {
                let url = base.join(&it[1..]).unwrap();
                (place_of(&url), it.starts_with('+'))
            });
            let mut missing = Missing::new(HashSet::new(), asked.collect(), vec![], vec![]);
            for script in list(scripts) {
                let mut words = script.split(' ');
                let url = base.join(words.next().unwrap()).unwrap();
                let size = words.next().unwrap().parse().unwrap();
                let named = match (words.next(), words.next()) {
                    (_, Some(name)) => Named::At(url.join(name).unwrap()),
                    (Some(_), _) => Named::Inside,
                    _ => Named::Nowhere,
                };
                let page = Url::parse("https://www.example.com/").unwrap();
                missing.add_map(Uuid::new_v4(), &page, &url, size, &named);
            }
            let maps = missing.maps().into_iter().map(|it| {
                let url = it.url.replace(&format!("{JS}/"), "");
                let url = url.replace("https://shop.example.com", "");
                url + if it.guessed { "?" } else { "" }
            });
            assert_eq!(maps.collect::<Vec<_>>().join(" "), expected, "{why}");
        }
    }

    // Each form is cut from the output of a real build, with other names in it.
    #[test]
    fn a_script_names_the_scripts_that_it_loads_later() {
        const VITE: &str = "https://shop.example.com/assets/index-DZbzHO6D.js";
        const NEXT: &str = "https://shop.example.com/_next/static/PTkD1cDfNF/_buildManifest.js";
        const PACK: &str = "https://shop.example.com/static/js/main.17485d78.js";
        // The text is that of the page itself.
        const PAGE: &str = "";
        for (why, script, text, expected) in [
            // Vite
            (
                "the list of Vite, whose files are below its base",
                VITE,
                r#"const __vite__mapDeps=(i,m=__vite__mapDeps,d=(m.f||(m.f=["assets/OrdersView-CWKFGpT3.js","assets/labels-BWmpVB0-.js","assets/OrdersView-D1ex.css"])))=>i.map(i=>d[i]);
const t=[{path:"/orders",component:()=>Et(()=>import("./OrdersView-CWKFGpT3.js"),__vite__mapDeps([0,1,2])),meta:{title:"Orders"}}];"#,
                "/assets/OrdersView-CWKFGpT3.js /assets/labels-BWmpVB0-.js",
            ),
            (
                "the same with a base that is not /",
                "https://shop.example.com/admin/assets/index-DZbzHO6D.js",
                r#"const __vite__mapDeps=(i,m=__vite__mapDeps,d=(m.f||(m.f=["assets/UsersView-CWKFGpT3.js","assets/labels-BWmpVB0-.js"])))=>i.map(i=>d[i]);x(()=>import("./UsersView-CWKFGpT3.js"),__vite__mapDeps([0,1]))"#,
                "/admin/assets/UsersView-CWKFGpT3.js /admin/assets/labels-BWmpVB0-.js",
            ),
            (
                "the list with paths from the script",
                "https://shop.example.com/ui/viewer.CP3tkUeX.js",
                "const __vite__mapDeps=(i,m=__vite__mapDeps,d=(m.f||(m.f=[\"./assets/billing-kP3bSZpN.js\",\"./assets/settings-BpYForMh.js\",\"./settings.-tCPC-qy.css\"])))=>i.map(i=>d[i]);import{$ as e}from\"./assets/settings-BpYForMh.js\";import\"./assets/polyfill-Dezn_h7o.js\";C.useState(()=>qe(()=>import(`./assets/billing-kP3bSZpN.js`).then(e=>e.default),__vite__mapDeps([0,1,2]),import.meta.url))",
                "/ui/assets/settings-BpYForMh.js /ui/assets/polyfill-Dezn_h7o.js /ui/assets/billing-kP3bSZpN.js",
            ),
            (
                "the list of Vite 5.0, by SvelteKit",
                "https://shop.example.com/_app/immutable/entry/app.l2Cb5rQC.js",
                r#"const __vite__fileDeps=["../nodes/0.DDIBiaKw.js","../chunks/scheduler.DNLc2kpi.js","../assets/0.B9BC.css"],__vite__mapDeps=i=>i.map(i=>__vite__fileDeps[i]);
import{s as N}from"../chunks/scheduler.DNLc2kpi.js";const re=[()=>L(()=>import("../nodes/0.DDIBiaKw.js"),__vite__mapDeps([0,1,2]),import.meta.url)];"#,
                "/_app/immutable/chunks/scheduler.DNLc2kpi.js /_app/immutable/nodes/0.DDIBiaKw.js",
            ),
            (
                "the list of Vite 4",
                VITE,
                r#"function __vite__mapDeps(indexes) {
  if (!__vite__mapDeps.viteFileDeps) {
    __vite__mapDeps.viteFileDeps = ["assets/Billing-4c1f0a2b.js","assets/Billing-9d0c.css"]
  }
  return indexes.map((i) => __vite__mapDeps.viteFileDeps[i])
}
u(()=>import("./Billing-4c1f0a2b.js"),__vite__mapDeps([0,1]))"#,
                "/assets/Billing-4c1f0a2b.js",
            ),
            (
                "a list whose base nothing tells",
                VITE,
                r#"const __vite__mapDeps=(i,m=__vite__mapDeps,d=(m.f||(m.f=["assets/OrdersView-CWKFGpT3.js"])))=>i.map(i=>d[i]);"#,
                "",
            ),
            (
                "a file of another host, and what is no file",
                VITE,
                r#"import("https://cdn.example.net/lib/pay.js");import("react");import(`./${name}.js`);import("./theme.css");import("./logo.svg?url")"#,
                "https://cdn.example.net/lib/pay.js",
            ),
            (
                "import( in a comment and in a text",
                VITE,
                "// import(\"./old.js\")\n/* import('./older.js') */ x=\"import('./text.js')\";reimport(\"./own.js\");a.import(\"./method.js\")",
                "",
            ),
            // Next.js
            (
                "the manifest of Next.js",
                NEXT,
                r#"self.__BUILD_MANIFEST=function(e,s){return{__rewrites:{beforeFiles:[],afterFiles:[{has:s,source:"/api/:path*",destination:s}],fallback:[]},"/":[e,"static/chunks/pages/index-237af052d8e072e8.js"],"/_error":["static\u002Fchunks\u002Fpages\u002F_error-54de1933a164a1ff.js"],"/admin/[id]":[e,"static/css/4c1f.css","static/chunks/pages/admin/[id]-98a1342b9d4f6526.js"],sortedPages:["/","/_app","/_error","/admin/[id]"]}}("static/chunks/520-a62fc15b159fdb4c.js",void 0),self.__BUILD_MANIFEST_CB&&self.__BUILD_MANIFEST_CB();"#,
                "/_next/static/chunks/pages/index-237af052d8e072e8.js /_next/static/chunks/pages/_error-54de1933a164a1ff.js /_next/static/chunks/pages/admin/%5Bid%5D-98a1342b9d4f6526.js /_next/static/chunks/520-a62fc15b159fdb4c.js",
            ),
            (
                "the same names in another file",
                PACK,
                r#"["static/chunks/pages/index-237af052d8e072e8.js"]"#,
                "",
            ),
            // webpack
            (
                "webpack 5, with names and without",
                PACK,
                r#"!function(){n.u=function(e){return"js/"+({36:"admin-overview",633:"billing"}[e]||e)+"."+{36:"d84819f0",127:"978d0861",633:"f9ed709f"}[e]+".js"}}(),function(){n.miniCssF=function(e){return"css/"+({36:"admin-overview"}[e]||e)+"."+{36:"bab9a2e5"}[e]+".css"}}(),function(){n.p="/shop/"}()"#,
                "/shop/js/admin-overview.d84819f0.js /shop/js/127.978d0861.js /shop/js/billing.f9ed709f.js",
            ),
            (
                "behind and before letters that are not ASCII",
                PACK,
                r#"t("Lädt …");n.u=function(e){// é
return"js/"+{36:"d84819f0"}[e]+".js"};n.p="/shop/";t("é")"#,
                "/shop/js/d84819f0.js",
            ),
            (
                "its number as the minifier writes it, below the page",
                PACK,
                r#"n.u=e=>"static/js/"+e+"."+{1e3:"4c1f",12:"9d0c"}[e]+".chunk.js",n.g=1,n.p="""#,
                "/account/static/js/12.9d0c.chunk.js /account/static/js/1000.4c1f.chunk.js",
            ),
            (
                "webpack 4",
                "https://shop.example.com/js/app.000a89e3.js",
                r#"function s(e){return l.p+"js/"+({"admin-users":"admin-users"}[e]||e)+"."+{"admin-users":"4c1f0a2b","chunk-2d0b":"9d0c1e2f"}[e]+".js"}l.p="https://static.example.com/v7/","#,
                "https://static.example.com/v7/js/chunk-2d0b.9d0c1e2f.js https://static.example.com/v7/js/admin-users.4c1f0a2b.js",
            ),
            (
                "the runtime of Next.js",
                "https://shop.example.com/_next/static/chunks/webpack-0a1b.js",
                r#"r.u=function(e){return 523===e?"static/chunks/523-0c1d2e3f.js":"static/chunks/"+(({21:"75fc9c18"})[e]||e)+"."+({21:"4c1f0a2b",88:"9d0c1e2f"})[e]+".js"},r.p="/_next/""#,
                "/_next/static/chunks/523-0c1d2e3f.js /_next/static/chunks/75fc9c18.4c1f0a2b.js /_next/static/chunks/88.9d0c1e2f.js",
            ),
            (
                "webpack in development, whose path is the one of the script",
                "https://shop.example.com/build/js/runtime.js",
                "__webpack_require__.u = (chunkId) => {\n\t// return url for filenames based on template\n\treturn \"js/\" + chunkId + \".\" + {\"src_admin_js\":\"4c1f\"}[chunkId] + \".js\";\n};\n__webpack_require__.p = scriptUrl + \"../\";",
                "/build/js/src_admin_js.4c1f.js",
            ),
            (
                "no public path: the folder of the script",
                PACK,
                r#"n.u=e=>e+"."+{12:"4c1f"}[e]+".js""#,
                "/static/js/12.4c1f.js",
            ),
            (
                "names without a hash",
                PACK,
                r#"n.u=e=>({12:"admin"}[e]||e)+".js",n.p="/""#,
                "/admin.js",
            ),
            (
                "a public path that only the page knows",
                PACK,
                r#"n.u=e=>"js/"+e+"."+{12:"4c1f"}[e]+".js",n.p="/";n.p=window.baseUrl"#,
                "",
            ),
            (
                "a public path that is worked out",
                PACK,
                r#"n.u=e=>"js/"+e+"."+{12:"4c1f"}[e]+".js";n.p=c.cdn+"/""#,
                "",
            ),
            (
                "one hash for all, so that no number is known",
                PACK,
                r#"n.u=e=>"static/js/"+e+".1fdd5ab8.chunk.js",n.p="/""#,
                "",
            ),
            ("no .js after it", PACK, r#"n.u=e=>"js/"+{1:"a"}[e];x={1:"a"}[e]"#, ""),
            (
                "a part that is not understood",
                PACK,
                r#"n.p="/",n.u=e=>"js/"+f(e)+{1:"a"}[e]+".js",n.u=e=>"js/"+{1:"a"}[e]+".js"+v,n.u=e=>"js/"+{1:"a"}[t]+{1:"b"}[e]+".js",n.u=e=>{1:a}[e]+".js""#,
                "",
            ),
            (
                "webpack 4 with no name for a number",
                PACK,
                r#"a.src=function(e){return o.p+"static/js/"+({}[e]||e)+"."+{3:"dffad2bf",4:"1c2d3e4f"}[e]+".chunk.js"}(e);o.p="/""#,
                "/static/js/3.dffad2bf.chunk.js /static/js/4.1c2d3e4f.chunk.js",
            ),
            (
                "no name and no table that has the numbers",
                PACK,
                r#"n.p="/",n.u=e=>"js/"+({}[e]||e)+".js",n.u=e=>"js/"+{}[e]+".js""#,
                "",
            ),
            (
                "a page of react-scripts 4",
                PAGE,
                r#"<!doctype html><html lang="en"><head><link rel="icon" href="/favicon.ico"/><script defer="defer" src="/config.js">import("/not-run.js")</script></head><body><div id="root"></div><script>!function(e){function t(t){for(var n,a,i=t[0],c=t[1],s=0,l=[];s<i.length;s++)a=i[s],Object.prototype.hasOwnProperty.call(o,a)&&o[a]&&l.push(o[a][0]),o[a]=0;for(;l.length;)l.shift()()}var n={},r={2:0},o={2:0};function i(t){if(n[t])return n[t].exports;var r=n[t]={i:t,l:!1,exports:{}};return e[t].call(r.exports,r,r.exports,i),r.l=!0,r.exports}i.e=function(e){var t=[];r[e]?t.push(r[e]):0!==r[e]&&{4:1}[e]&&t.push(r[e]=new Promise((function(t,n){for(var o="static/css/"+({}[e]||e)+"."+{3:"31d6cfe0",4:"c1f2b3a4"}[e]+".chunk.css",a=i.p+o;;);})));var n=o[e];if(0!==n){var c,s=document.createElement("script");s.charset="utf-8",s.timeout=120,i.nc&&s.setAttribute("nonce",i.nc),s.src=function(e){return i.p+"static/js/"+({}[e]||e)+"."+{3:"dffad2bf",4:"1c2d3e4f"}[e]+".chunk.js"}(e)}return Promise.all(t)},i.m=e,i.c=n,i.o=function(e,t){return Object.prototype.hasOwnProperty.call(e,t)},i.p="/",i.oe=function(e){throw console.error(e),e};var c=this["webpackJsonpshop"]=this["webpackJsonpshop"]||[],s=c.push.bind(c);c.push=t,c=c.slice()}([])</script><script src="/static/js/2.4c1f0a2b.chunk.js"></script><script src="/static/js/main.9d0c1e2f.chunk.js"></script></body></html>"#,
                "/static/js/3.dffad2bf.chunk.js /static/js/4.1c2d3e4f.chunk.js",
            ),
            (
                "a page that says where its addresses start",
                PAGE,
                r#"<base href="/app/"><script type="module">import("./entry/start.4c1f0a2b.js")</script><SCRIPT type="text/javascript">o.p="./";x=o.p+"js/"+{3:"dffad2bf"}[e]+".js"</SCRIPT>"#,
                "/app/entry/start.4c1f0a2b.js /app/js/dffad2bf.js",
            ),
            (
                "a page whose files are beside a script that it does not say",
                PAGE,
                r#"<script>n.u=e=>e+"."+{12:"4c1f"}[e]+".js"</script><script>o.u=e=>e+"."+{12:"4c1f"}[e]+".js",o.p=t+"../"</script>"#,
                "",
            ),
            (
                "the tag of an ad, and one that counts visits",
                PAGE,
                r#"<script>(function(w,d,s,l,i){w[l]=w[l]||[];var f=d.getElementsByTagName(s)[0],j=d.createElement(s);j.async=true;j.src="https://tags.example.net/gtm.js?id="+i;f.parentNode.insertBefore(j,f)})(window,document,"script","dataLayer","ID-1");</script><script>var ad=ad||{};ad.p="https://ads.example.net/";ad.slots={1:"banner",2:"side"};s.src=ad.p+"tag/"+ad.slots[1]+".js";s.src="https://ads.example.net/show.js"</script>"#,
                "",
            ),
            (
                "data in a page, and code that a browser does not run",
                PAGE,
                r#"<script type="application/json">{"next":"import(\"/a.js\")","code":"import('/b.js')"}</script><script type="importmap">import("/c.js")</script><script type="text/x-template">import("/d.js")</script><!--<script>import("/e.js")</script>--><template><script>import("/g.js")</script></template><p>import("/f.js")</p>"#,
                "",
            ),
            (
                "a table that is no name of a file",
                PACK,
                r#"n.p="/",t="js/"+{1:"a"}[e]+".js""#,
                "",
            ),
        ] {
            let page = Url::parse("https://shop.example.com/account/orders").unwrap();
            // A Scope with every host in it.
            let mut missing = Missing::new(HashSet::new(), HashMap::new(), vec!["*".into()], Vec::new());
            let script = Url::parse(script).ok();
            let cut = Cell::new(false);
            let urls = super::named(script.as_ref(), &page, text, &cut);
            missing.add(Uuid::nil(), &page, &urls);
            let named: Vec<_> = missing.scripts.iter().map(|it| &*it.url).collect();
            let named = named.join(" ").replace("https://shop.example.com", "");
            assert_eq!(named, expected, "{why}: {text}");
            assert!(!cut.get(), "{why}");
        }
    }

    /// How many scripts one names, the length of their addresses together, and
    /// whether it names more.
    fn named_by(script: &str, text: String) -> (usize, usize, bool) {
        let (send, came) = std::sync::mpsc::channel();
        let script = Url::parse(script).unwrap();
        std::thread::spawn(move || {
            let page = Url::parse("https://shop.example.com/").unwrap();
            let mut missing =
                Missing::new(HashSet::new(), HashMap::new(), vec!["*".into()], Vec::new());
            let cut = Cell::new(false);
            let urls = super::named(Some(&script), &page, &text, &cut);
            missing.add(Uuid::nil(), &page, &urls);
            let urls = missing.scripts.iter().map(|it| it.url.len());
            let named = (urls.len(), urls.sum(), cut.get());
            send.send(named).unwrap();
        });
        let wait = Duration::from_secs(30);
        came.recv_timeout(wait).expect("it takes too long")
    }

    // Each can be read once and not once more for each of the others.
    #[test]
    fn a_script_is_read_in_a_time_that_grows_with_its_size() {
        const SCRIPT: &str = "https://shop.example.com/js/app.js";
        let many = |count: usize, one: &dyn Fn(usize) -> String| -> String {
            (0..count).map(one).collect()
        };
        for (why, text) in [
            (
                "a name without a table",
                many(50_000, &|_| r#"n.p+b+"x";"#.into()),
            ),
            (
                "a table for another function each time",
                many(50_000, &|at| format!(r#"n{at}.p+{{1:"a"}}[b]+"x";"#)),
            ),
            (
                "a comment that has the next ones in it",
                many(50_000, &|_| r#"n.u=e=>{//n.p+b+"x";"#.into()),
            ),
            (
                "a list and imports that have nothing of each other",
                format!(
                    "{}__vite__mapDeps=[{}]",
                    many(10_000, &|at| format!(r#"import("./a{at}.js");"#)),
                    many(10_000, &|at| format!(r#""b{at}.js","#)),
                ),
            ),
        ] {
            let (.., partial) = named_by(SCRIPT, text);
            assert!(partial, "{why}");
        }
    }

    #[test]
    fn a_script_names_no_more_than_its_limits() {
        let table = |count: usize| {
            let entries = (0..count).map(|at| format!(r#"{at}:"c{at}","#));
            format!("{{{}}}", entries.collect::<String>())
        };
        let imports: String = (0..30_000)
            .map(|at| format!("import('./{at}.js');"))
            .collect();
        let long = "x".repeat(3_000);
        let mut over = Vec::new();
        for (why, script, text) in [
            (
                "a long public path before each name",
                "/js/app.js".to_string(),
                format!(
                    r#"n.p="/{long}{long}{long}/";n.u=e=>{}[e]+".js""#,
                    table(2_000)
                ),
            ),
            (
                "a long part of each name",
                "/js/app.js".to_string(),
                format!(
                    r#"n.u=e=>"{long}"+"{long}"+"{long}"+{}[e]+".js""#,
                    table(2_000)
                ),
            ),
            (
                "a long folder of the script",
                format!("/{long}{long}{long}/app.js"),
                imports.clone(),
            ),
            ("too many names", "/js/app.js".to_string(), imports),
            (
                "too many parts of a name",
                "/js/app.js".to_string(),
                format!(r#"n.u=e=>{}{}[e]+".js""#, r#""x"+"#.repeat(100), table(10)),
            ),
        ] {
            let script = format!("https://shop.example.com{script}");
            let (count, size, partial) = named_by(&script, text);
            // What is left out is said.
            if count > 20_000 || size > 4 * 1024 * 1024 || !partial {
                over.push((why, count, size));
            }
        }
        assert!(over.is_empty(), "{over:?}");
    }

    // Each answer to such a request is kept whole, whatever it is.
    #[tokio::test]
    async fn answers_that_are_no_maps_end_a_run_by_their_size_too() {
        const MAP: &str = r#"{"version":3,"sources":[],"mappings":""}"#;
        let shop = axum::Router::new()
            .route("/0.js.map", axum::routing::get(|| async { MAP }))
            .fallback(|| async { "x".repeat(600_000) });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let shop = tokio::spawn(async move { axum::serve(listener, shop).await.unwrap() });
        let dir = std::env::temp_dir().join(format!("sniper-maps-{}", Uuid::new_v4()));
        let config = crate::config::AppConfig {
            data_dir: dir.clone(),
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 1 << 10,
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let session = state.session().await;
        let empty = crate::model::MessageRecord::from_headers_and_body(&HeaderMap::new(), b"", 0);
        let script = TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "http".into(),
            host.clone(),
            "/a.js".into(),
            Some(200),
            1,
            empty,
            None,
            vec![],
            None,
            None,
        );
        let named_in = script.id;
        session.store.insert(script).await;
        let maps: Vec<_> = (0..6)
            .map(|at| NotLoaded {
                url: format!("http://{host}/{at}.js.map"),
                named_in,
                guessed: false,
            })
            .collect();
        let getting = session.scripts_left.begin().unwrap();
        let came = get(&state, &session, &maps, &getting, || true).await;
        assert_eq!(came.says(), "1 of 3 source maps read. Stopped at 1 MB.");
        shop.abort();
        let _ = std::fs::remove_dir_all(dir);
    }
}
