//! Endpoints that a site's scripts, forms and API descriptions name and that no
//! request went to, and the operations of a GraphQL schema that none asked for. Read from what was captured and from the definitions that
//! were imported, when the list is opened. With them go the scripts that a
//! captured one names and that are not in HTTP.

mod requests;
pub(crate) mod schema;
pub(crate) mod scripts;

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ops::Bound::{Included, Unbounded},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc, Mutex,
    },
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;
use uuid::Uuid;

use crate::{
    graphql,
    model::{BodyEncoding, TrafficKind, TransactionRecord, SCRIPT_NOTE},
    recon_sources::{extract_named, is_javascript_document},
    scanner::{origin_is_same_site, percent_decode},
    scope::is_host_in_scope,
    service_map::{canonical_origin, has_unfilled_name, path_group, request_kind},
    service_map_openapi::static_path,
    session::SessionContext,
    source_maps::{self, is_map_path},
    store::ReadBodies,
};

pub use requests::Described;
use requests::{filled, Examples, MAX_ADDRESS};
pub use scripts::{first_to_get, NotLoaded};
pub(crate) use scripts::{reads, request_for};

pub const MAX_ROWS: usize = 2_000;
/// Of one description. The largest ones in public have about this many.
pub(crate) const MAX_ENDPOINTS: usize = 10_000;
/// Bodies read for one list, the newest first.
const MAX_BYTES: usize = 64 * 1024 * 1024;
/// What they may name together, about in bytes, and what the bodies of their
/// GraphQL may take: one text of 100 KB can come to 100 MB.
const MAX_NAMED: usize = if cfg!(test) { 1024 * 1024 } else { MAX_BYTES };
/// Parts of paths that are compared for one list, about a second of work: a
/// script can name a million paths with a value in them.
const MOST_COMPARED: usize = if cfg!(test) { 100_000 } else { 200_000_000 };
/// Of a captured description, about. One of 10 MB, which is the most that is
/// kept of an answer, has half as many.
const MAX_VALUES: usize = 1_000_000;
const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NotCalled {
    pub origin: String,
    /// A script can name a path without its method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// As it was named, with its query; `{id}` is where the script puts a value.
    pub path: String,
    /// `mutation ImpersonateUser`: one of GraphQL that a script or an imported
    /// file has the text of, or a field that a schema lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    /// The request that brought what names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub named_in: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub named_in_sequence: Option<u64>,
    /// Or the name of an imported file.
    pub named_in_url: String,
    /// The imported definition that lists it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<Uuid>,
    /// The newest request to the origin, whose headers a new one can have. An
    /// imported endpoint can be at an origin that no request went to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like: Option<Uuid>,
    /// What an API description has for it, or the text of an operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Described>,
}

/// An imported definition, as the list has it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Imported {
    pub id: Uuid,
    pub name: String,
    pub endpoints: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NotCalledList {
    pub schema_version: u32,
    pub session_id: Uuid,
    pub endpoints: Vec<NotCalled>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub definitions: Vec<Imported>,
    /// The scripts that captured scripts and pages name and HTTP does not have.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scripts: Vec<NotLoaded>,
    /// The source maps of the captured scripts that HTTP does not have.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub maps: Vec<NotLoaded>,
    /// How many are left of those that are being fetched now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub getting: Option<usize>,
    /// There are more than `MAX_ROWS`, or more to read than the limits let in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

/// One endpoint as a text names it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Named {
    pub(crate) origin: String,
    pub(crate) method: Option<String>,
    path: String,
    /// A form and an API description give a URL in whole. The text in a script
    /// can be a part of one: `/me`, with `/api/v2` in another place.
    whole: bool,
    /// All those of GraphQL have one path, so its name tells it from another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) operation: Option<String>,
    /// It is a field of a schema, which any operation can ask for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) by_field: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) request: Option<Described>,
}

impl Named {
    fn at(url: &str, method: Option<&str>, whole: bool) -> Option<Self> {
        let url = Url::parse(url).ok()?;
        let path = url.path().replace("%7B", "{").replace("%7D", "}");
        if static_path(&path) || !whole && !reads_as_a_path(&path) {
            return None;
        }
        Some(Self::of(&url, path, method, whole))
    }

    /// One that a file about an API lists below an address. It is an endpoint
    /// whatever its name ends with.
    pub(crate) fn described(address: &Url, path: &str, method: &str) -> Option<Self> {
        if method.is_empty()
            || !method
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return None;
        }
        let origin = address.origin().ascii_serialization();
        let base = address.path().trim_end_matches('/');
        let slash = if path.starts_with('/') { "" } else { "/" };
        let url = Url::parse(&format!("{origin}{base}{slash}{path}")).ok()?;
        let path = url.path().replace("%7B", "{").replace("%7D", "}");
        Some(Self::of(&url, path, Some(method), true))
    }

    fn of(url: &Url, path: String, method: Option<&str>, whole: bool) -> Self {
        let query = url.query().map(|query| format!("?{query}"));
        Self {
            origin: url.origin().ascii_serialization(),
            method: method.map(str::to_ascii_uppercase),
            path: path + &query.unwrap_or_default(),
            whole,
            operation: None,
            by_field: false,
            request: None,
        }
    }

    /// How `graphql::Operations` says that a request asked for it.
    fn asked_as(&self) -> Option<String> {
        let operation = self.operation.as_ref()?;
        if !self.by_field {
            return Some(operation.clone());
        }
        let (kind, field) = operation.split_once(' ')?;
        Some(format!("{kind} {{{}}}", graphql::cut(field)))
    }

    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    /// Its origin, and its path without the query.
    pub(crate) fn address(&self) -> (String, String) {
        let path = self.path.split('?').next().unwrap_or("");
        (self.origin.clone(), path.to_string())
    }

    /// About, in bytes.
    fn size(&self) -> usize {
        let request = self.request.as_ref().map_or(0, Described::size);
        std::mem::size_of::<Self>() + self.origin.len() + self.path.len() + request
    }

    /// The path in its parts, without the query. What follows a slash at the
    /// end is put there by the script.
    fn parts(&self) -> Vec<String> {
        let path = self.path.split('?').next().unwrap_or("");
        let mut parts = parts(path);
        if !self.whole && path.ends_with('/') {
            parts.push("{}".into());
        }
        parts
    }
}

fn parts(path: &str) -> Vec<String> {
    let path = path.trim_matches('/');
    let path = path_group(path).unwrap_or_else(|| path.to_string());
    path.split('/').map(str::to_string).collect()
}

/// Whether a string of a script that starts with a slash can be a path on the
/// server, and is not `/`, `/g` or `/^\d+$/`.
fn reads_as_a_path(path: &str) -> bool {
    let word = |part: &str| part.bytes().filter(u8::is_ascii_alphabetic).count() > 1;
    path.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"/{}-._~!$&+,;=:@".contains(&byte))
        // `/orders/:id` is a page of the app's own router.
        && !path.split('/').any(|part| part.starts_with(':'))
        && path.split('/').any(|part| !part.contains('{') && word(part))
}

/// What a captured text names, at an origin that is `known`. A schema says
/// nothing of where its GraphQL is.
fn named_in(
    page: &Url,
    graphql: Option<&Url>,
    content_type: &str,
    body: &str,
    known: impl Fn(&str) -> bool,
    cut: &Cell<bool>,
) -> Vec<Named> {
    let mut named = if content_type.contains("json") {
        described_in(page, graphql, body, &known, cut)
    } else {
        // A link is for the person, who sees it in the page.
        let read = extract_named(page, content_type, body).into_iter();
        read.filter_map(|found| match found.location.split(':').next() {
            Some("javascript") => {
                let method = Some(&*found.method).filter(|it| !it.is_empty());
                Named::at(&found.url, method, false)
            }
            Some("form") => Named::at(&found.url, Some(&found.method), true),
            _ => None,
        })
        .collect()
    };
    named.retain(|it| known(&it.origin));
    named
}

/// Whether a JSON text has more values than `most`, about. Seven bytes of it,
/// `{"":0},`, take six hundred in memory once it is read.
pub(crate) fn has_more_values(json: &[u8], most: usize) -> bool {
    let (mut count, mut in_text, mut is_escaped) = (0, false, false);
    for byte in json {
        match byte {
            _ if is_escaped => is_escaped = false,
            b'\\' => is_escaped = in_text,
            b'"' => in_text = !in_text,
            b',' | b'[' | b'{' if !in_text => count += 1,
            _ => {}
        }
    }
    count > most
}

/// What a captured OpenAPI or Swagger description lists, or a schema.
fn described_in(
    page: &Url,
    graphql: Option<&Url>,
    body: &str,
    known: impl Fn(&str) -> bool,
    cut: &Cell<bool>,
) -> Vec<Named> {
    if has_more_values(body.as_bytes(), MAX_VALUES) {
        cut.set(true);
        return Vec::new();
    }
    let Ok(document) = serde_json::from_str(body) else {
        return Vec::new();
    };
    if let Some(schema) = schema::of(&document) {
        let listed = graphql.map(|at| schema::listed(schema, at, cut).0);
        return listed.unwrap_or_default();
    }
    let place = |address: &str| {
        let address = page.join(address).unwrap_or_else(|_| page.clone());
        if known(&address.origin().ascii_serialization()) {
            return Some(address);
        }
        // Its authors' own host. The site has it where it has the description.
        page.join(address.path()).ok()
    };
    described(&document, place, cut).unwrap_or_default().0
}

/// What an OpenAPI or a Swagger description lists, each with a request made of
/// its examples, and how many it has besides: in another document, or over a
/// limit, and then it is `cut`. `place` makes a whole address of the one that it
/// says its API is at: `/` when it says none. `None` when it is no description.
pub(crate) fn described(
    document: &Value,
    place: impl Fn(&str) -> Option<Url>,
    cut: &Cell<bool>,
) -> Option<(Vec<Named>, usize)> {
    let text = |name: &str| document.get(name).and_then(Value::as_str);
    let root = if document.get("openapi").is_some() {
        server(document).unwrap_or_else(|| "/".into())
    } else {
        document.get("swagger")?;
        let schemes = document.get("schemes").and_then(Value::as_array);
        let schemes: Vec<_> = schemes
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let scheme = match schemes.first() {
            Some(_) if schemes.contains(&"https") => "https:",
            Some(_) if schemes.contains(&"http") => "http:",
            _ => "",
        };
        let host = text("host").map(|host| format!("{scheme}//{host}"));
        host.unwrap_or_default() + text("basePath").unwrap_or("/")
    };
    let mut examples = Examples::new(document);
    let (mut named, mut elsewhere) = (Vec::new(), 0);
    let paths = document.get("paths").and_then(Value::as_object);
    for (path, item) in paths.into_iter().flatten() {
        let item = examples.whole(item);
        elsewhere += usize::from(item.is_null());
        for method in METHODS {
            let Some(operation) = item.get(method) else {
                continue;
            };
            if named.len() >= MAX_ENDPOINTS {
                cut.set(true);
                elsewhere += 1;
                continue;
            }
            let address = server(operation).or_else(|| server(item));
            // It stands before each path, so a long one makes a text of many.
            let address = Some(address.as_deref().unwrap_or(&root))
                .filter(|it| it.len() <= MAX_ADDRESS)
                .and_then(&place)
                .filter(|it| it.as_str().len() <= MAX_ADDRESS);
            let Some(address) = address else {
                cut.set(true);
                elsewhere += 1;
                continue;
            };
            if let Some(mut it) = Named::described(&address, path, method) {
                it.request = examples.request(item, operation, &it.path);
                named.push(it);
            }
        }
    }
    Some((named, elsewhere))
}

/// The first server that a part of a description names. The default of one
/// variable names no other. YAML makes a number of a port.
fn server(of: &Value) -> Option<String> {
    let server = of.pointer("/servers/0")?;
    let default = |name: &str| match server.get("variables")?.get(name)?.get("default")? {
        Value::String(text) => Some(text.into()),
        Value::Number(number) => Some(number.to_string().into()),
        _ => None,
    };
    filled(server.get("url")?.as_str()?, default)
}

/// One of each that a file lists: a collection can have an endpoint many times.
pub(crate) fn distinct(named: Vec<Named>) -> Vec<Named> {
    let named = named.into_iter().map(|it| (it, ())).collect();
    let left = not_called(named, &Called::new()).0.into_iter();
    left.map(|(it, ())| it).collect()
}

/// What the paths of one API begin with: `/v1` is another version of `/v2`.
fn beginning(part: &str) -> String {
    let version = part.strip_prefix('v').filter(|it| !it.is_empty());
    match version.is_some_and(|it| it.bytes().all(|byte| byte.is_ascii_digit())) {
        true => "v{number}".to_string(),
        false => part.to_string(),
    }
}

/// The paths that requests went to, with their origin and methods.
type Called = BTreeMap<(String, Vec<String>), BTreeSet<String>>;

/// A method, and the parts of a path from its start or from its end.
type CalledBy<'a> = (Option<&'a String>, Vec<&'a String>);

fn starts_one<'a>(paths: &BTreeSet<CalledBy<'a>>, name: CalledBy<'a>) -> bool {
    let next = paths.range(&name..).next();
    next.is_some_and(|it| it.0 == name.0 && it.1.starts_with(&name.1))
}

/// Without what was called, what is only an address that called paths start
/// with, and what is there twice. The second is whether that is all: a name that
/// `MOST_COMPARED` leaves no room for is in no list. That a request went to its
/// path says nothing of an operation of GraphQL.
fn not_called<S>(named: Vec<(Named, S)>, called: &Called) -> (Vec<(Named, S)>, bool) {
    let key = |it: &Named, parts: &[String]| {
        let shape: Vec<_> = parts
            .iter()
            .map(|part| if part.contains('{') { "{}" } else { part })
            .collect();
        let shape = (it.origin.clone(), shape.join("/"));
        (shape, it.method.clone(), it.operation.clone())
    };
    let mut left = BTreeMap::new();
    let (valued, fixed): (Vec<_>, Vec<_>) = named
        .into_iter()
        .partition(|(it, _)| it.parts().iter().any(|part| part.contains('{')));

    // Next to a path without a value, in their order, are those that start with
    // it, so it is compared with one alone. From behind it is the same. Each is
    // there for its methods, and once for a name that has none.
    let by_method = |parts: fn(&[String]) -> Vec<&String>| -> BTreeSet<CalledBy> {
        let each = called.iter().flat_map(|((_, path), methods)| {
            let methods = methods.iter().map(Some).chain([None]);
            methods.map(move |method| (method, parts(path)))
        });
        each.collect()
    };
    let from_the_start = by_method(|path| path.iter().collect());
    let from_behind = by_method(|path| path.iter().rev().collect());
    // `/user/login` was called and is named: that call is none of `/user/{name}`.
    let mut taken: HashMap<String, HashMap<Vec<String>, BTreeSet<Option<String>>>> = HashMap::new();
    for (it, from) in fixed {
        let at = (it.origin.clone(), it.parts());
        let is_one = if it.operation.is_some() {
            false
        } else if it.whole {
            let method = it.method.as_ref();
            let methods = called.get(&at);
            methods.is_some_and(|all| method.is_none_or(|method| all.contains(method)))
        } else {
            let from_its_end = at.1.iter().rev().collect();
            starts_one(&from_behind, (it.method.as_ref(), from_its_end))
        };
        if is_one {
            let paths = taken.entry(at.0).or_default();
            paths.entry(at.1).or_default().insert(it.method);
        } else if it.whole
            || !starts_one(&from_the_start, (it.method.as_ref(), at.1.iter().collect()))
        {
            left.entry(key(&it, &at.1)).or_insert((it, from));
        }
    }
    let is_taken = |origin: &str, path: &[String], method: &String| {
        let methods = taken.get(origin).and_then(|paths| paths.get(path));
        methods.is_some_and(|all| {
            let mut all = all.iter();
            all.any(|it| it.as_ref().is_none_or(|it| it == method))
        })
    };

    let mut by_size: BTreeMap<(usize, &str), Vec<_>> = BTreeMap::new();
    for ((origin, path), methods) in called {
        let same = by_size.entry((path.len(), origin)).or_default();
        same.push((path.as_slice(), methods));
    }
    let budget = Cell::new(MOST_COMPARED);
    let fits = |named: &[String], called: &[String]| {
        let mut both = named.iter().zip(called);
        both.all(|(named, called)| {
            let has_budget = budget.get() > 0;
            budget.set(budget.get().saturating_sub(1));
            has_budget && (named.contains('{') || named == called)
        })
    };
    for (it, from) in valued {
        let parts = it.parts();
        let key = key(&it, &parts);
        if left.contains_key(&key) {
            continue;
        }
        let size = parts.len();
        let paths = match it.whole {
            true => ((size, &*it.origin), Included((size, &*it.origin))),
            false => ((size, ""), Unbounded),
        };
        let mut paths = by_size.range((Included(paths.0), paths.1));
        let is_path = it.operation.is_none();
        let was_called = is_path
            && paths.any(|((_, origin), paths)| {
                paths.iter().any(|(path, methods)| {
                    let before = path.len() - size;
                    let is_at = |at: usize| {
                        let mut methods = methods.iter();
                        fits(&parts, &path[at..])
                            && methods.any(|method| {
                                it.method.as_ref().is_none_or(|it| it == method)
                                    && (at < before
                                        || !is_taken(&it.origin, &path[at..], method)
                                            && !is_taken(origin, path, method))
                            })
                    };
                    // With a slash at its end it is a part from anywhere in a path.
                    let within = it.path.ends_with('/') && (0..before).any(is_at);
                    within || is_at(before) || is_at(0)
                })
            });
        if budget.get() == 0 {
            break;
        }
        if !was_called {
            left.insert(key, (it, from));
        }
    }
    let with_method: BTreeSet<_> = left
        .keys()
        .filter(|(_, method, _)| method.is_some())
        .map(|(shape, ..)| shape.clone())
        .collect();
    let left = left
        .into_iter()
        .filter(|((shape, method, _), _)| method.is_some() || !with_method.contains(shape))
        .map(|(_, it)| it)
        .collect();
    (left, budget.get() > 0)
}

/// A row of History, for what this list wants of it.
struct Row {
    origin: String,
    in_scope: bool,
    method: String,
    parts: Vec<String>,
    /// Whether its headers are those of a call or a page, and not of a file.
    is_file: bool,
    /// The path of a script that the server gave, or said that it has not.
    script: Option<String>,
    source: Option<Source>,
    path: String,
    /// What of the query belongs to the address, where it is GraphQL.
    query: String,
    is_by_sniper: bool,
    graphql: Option<graphql::Operations>,
    /// It has a body in JSON, and an older version did not say of what kind.
    is_untold: bool,
    /// It was sent with `{id}` as it is in the list.
    is_unfilled: bool,
}

/// A captured script, page or API description.
struct Source {
    url: Url,
    host: String,
    sequence: u64,
    referer: Option<Url>,
    script: bool,
    /// Whether it answers GraphQL that asked for the schema.
    is_schema: bool,
    /// Whether Get scripts brought it.
    is_got: bool,
    size: usize,
}

impl Row {
    /// Of a host in Scope, or of an origin that was `imported`.
    fn of(
        record: &TransactionRecord,
        include: &[String],
        exclude: &[String],
        imported: &BTreeSet<String>,
    ) -> Option<Self> {
        let in_scope = is_host_in_scope(&record.host, include, exclude);
        if !matches!(record.kind, TrafficKind::Http)
            || matches!(record.method.as_str(), "CONNECT" | "OPTIONS")
            || !in_scope && imported.is_empty()
            // The list of what was called leaves these out too.
            || record.is_a_guess()
            || record.is_not_of_the_target(include, exclude)
        {
            return None;
        }
        let origin = origin_of(record)?;
        if !in_scope && !imported.contains(&origin) {
            return None;
        }
        let path = record.path.split(['?', '#']).next().unwrap_or("");
        let query = record
            .path
            .split_once('?')
            .filter(|_| record.graphql.is_some());
        let query = query.map_or("", |(_, it)| it.split('#').next().unwrap_or(""));
        let is_answer = matches!(record.status, Some(200..=299 | 404 | 410));
        Some(Self {
            script: (is_answer && scripts::is_script(path)).then(|| percent_decode(path)),
            // A map has all that its script has once more.
            source: ((in_scope && !is_map_path(path)).then(|| Source::of(record, &origin)))
                .flatten(),
            in_scope,
            method: record.method.clone(),
            parts: parts(path),
            is_file: record.status == Some(101)
                || matches!(request_kind(record), "script" | "static"),
            path: path.to_string(),
            query: query_of_graphql(query),
            is_by_sniper: record.is_sent_by_sniper(),
            is_unfilled: has_unfilled_name(path),
            graphql: record.graphql.clone(),
            is_untold: record.graphql.is_none()
                && record.request.body_size > 0
                && (record.request.content_type.as_deref()).is_some_and(|it| it.contains("json")),
            origin,
        })
    }
}

/// Where a request for a source map went, and whether one was there, once the
/// server said so.
fn asked_for_a_map(record: &TransactionRecord) -> Option<((String, String), bool)> {
    let path = record.path.split(['?', '#']).next()?;
    let is_answer = matches!(record.status, Some(200..=407 | 409..=428 | 430..=499));
    if !is_answer || !is_map_path(path) {
        return None;
    }
    let kind = record.response.as_ref()?.content_type.as_deref();
    let is_page = kind.is_some_and(|it| it.to_ascii_lowercase().contains("html"));
    let is_there = matches!(record.status, Some(200..=299)) && !is_page;
    Some(((origin_of(record)?, percent_decode(path)), is_there))
}

fn host_of(origin: &str) -> &str {
    origin.split_once("://").map_or(origin, |(_, host)| host)
}

/// Whether a host is of the site of a page, whatever the scheme of each: a page on http
/// can have its API and its scripts on https.
fn is_of_the_site(page: &str, host: &str) -> bool {
    let scheme = page.split("://").next().unwrap_or_default();
    origin_is_same_site(page, scheme, host)
}

fn origin_of(record: &TransactionRecord) -> Option<String> {
    canonical_origin(&format!("{}://{}", record.scheme, record.host))
}

impl Source {
    fn of(record: &TransactionRecord, origin: &str) -> Option<Self> {
        let response = record.response.as_ref()?;
        if !matches!(record.status, Some(200..=299)) {
            return None;
        }
        let url = Url::parse(&format!("{origin}{}", record.path)).ok()?;
        let content_type = response.content_type.as_deref().unwrap_or("");
        let content_type = content_type.to_ascii_lowercase();
        let script = is_javascript_document(&url, &content_type);
        // A description is JSON among all the other JSON of an API: its URL
        // says what it is, and of a schema the request does.
        let is_json = content_type.contains("json");
        let graphql = record.graphql.as_ref();
        let is_schema = is_json && graphql.is_some_and(|it| it.asks_for_the_schema());
        let described = is_schema
            || is_json && {
                let path = url.path().to_ascii_lowercase();
                ["openapi", "swagger", "api-docs", "schema"]
                    .iter()
                    .any(|word| path.contains(word))
            };
        (script || described || content_type.contains("html")).then(|| Self {
            host: record.host.clone(),
            sequence: record.sequence,
            referer: (record.request.header_value("referer")).and_then(|it| Url::parse(it).ok()),
            script,
            is_schema,
            is_got: record.notes.iter().any(|note| note == SCRIPT_NOTE),
            size: response.body_size,
            url,
        })
    }
}

/// What each captured text names. The list is read again and again, and most of
/// its time goes into the same scripts.
#[derive(Default)]
pub(crate) struct TextsRead(Mutex<HashMap<Uuid, Arc<TextRead>>>);

/// Of all that is kept of them, about in bytes.
const MAX_KEPT: usize = MAX_BYTES / 4;

struct TextRead {
    /// The bodies that it was read in. None when it may not be used again.
    bodies: Option<Uuid>,
    /// What its addresses are of.
    page: Url,
    /// Where the operations of a schema go.
    graphql: Option<Url>,
    named: Vec<Named>,
    scripts: Vec<Url>,
    /// What a script says of its source map.
    map: Option<source_maps::Named>,
    size: usize,
    written: Vec<graphql::Written>,
    /// How much of `graphql::MOST_READ` it took.
    spent: usize,
    /// Whether it names more than was read of it.
    cut: bool,
}

impl TextRead {
    fn of(
        record: &TransactionRecord,
        bodies: Uuid,
        (page, script, graphql): &(Url, Option<Url>, Option<Url>),
        known: impl Fn(&str) -> bool,
        mut left: usize,
    ) -> Option<Self> {
        let response = record.response.as_ref()?;
        if response.body_encoding == BodyEncoding::Base64 {
            return None;
        }
        let content_type = response.content_type.as_deref().unwrap_or("");
        let content_type = content_type.to_ascii_lowercase();
        // A description is read for the hosts that are known by now.
        let is_json = content_type.contains("json");
        let (body, cut, before) = (&response.body_preview, Cell::new(false), left);
        let known = |origin: &str| !is_json || known(origin);
        let named = named_in(page, graphql.as_ref(), &content_type, body, known, &cut);
        // One of a schema goes to its own GraphQL, whatever else is known.
        let is_for_now = is_json && !named.first().is_some_and(|it| it.by_field);
        let (mut scripts, mut written) = (Vec::new(), Vec::new());
        if !is_json {
            scripts = scripts::named(script.as_ref(), page, body, &cut);
            written = graphql::in_script(body, &mut left);
        }
        Some(Self {
            // With nothing left, its GraphQL was not read to its end.
            bodies: (!is_for_now && left > 0).then_some(bodies),
            page: page.clone(),
            graphql: graphql.clone(),
            named,
            scripts,
            map: (script.as_ref()).map(|script| source_maps::named_by(script, response)),
            size: body.len(),
            written,
            spent: before - left,
            cut: cut.get(),
        })
    }

    fn size(&self) -> usize {
        let named = self.named.iter().map(Named::size).sum::<usize>();
        let scripts = self.scripts.iter();
        let scripts = scripts.map(|url| std::mem::size_of::<Url>() + url.as_str().len());
        std::mem::size_of::<Self>() + named + scripts.sum::<usize>() + self.spent
    }
}

impl TextsRead {
    fn all(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Arc<TextRead>>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// What was read of a text before, if it says the same today.
    fn kept(
        &self,
        id: &Uuid,
        bodies: Uuid,
        page: &Url,
        graphql: &Option<Url>,
    ) -> Option<Arc<TextRead>> {
        let kept = self.all().get(id).cloned();
        kept.filter(|it| it.bodies == Some(bodies) && (&it.page, &it.graphql) == (page, graphql))
    }

    /// Drops those that the list reads no more, and says how much room is left.
    fn room(&self, is_read: impl Fn(&Uuid) -> bool) -> usize {
        let mut texts = self.all();
        texts.retain(|id, _| is_read(id));
        MAX_KEPT.saturating_sub(texts.values().map(|text| text.size()).sum())
    }
}

/// What the captured requests asked GraphQL for.
#[derive(Default)]
struct Asked {
    /// Each origin with the name of an operation, or with what it asks for first.
    names: HashSet<(String, String)>,
    /// The paths that a field was asked for at.
    fields: HashMap<(String, String), BTreeSet<String>>,
}

impl Asked {
    fn add(&mut self, origin: &str, path: &str, graphql: graphql::Operations) {
        for field in &graphql.fields {
            let paths = self.fields.entry((origin.to_string(), field.clone()));
            paths.or_default().insert(path.to_string());
        }
        let names = graphql.names.into_iter().chain(graphql.fields);
        self.names.extend(names.map(|it| (origin.to_string(), it)));
    }

    /// Whether one was asked for. A field of a schema was not when that went to
    /// another GraphQL `of_a_schema`: two can have fields of one name.
    fn has(&self, it: &Named, of_a_schema: &HashSet<(String, String)>) -> bool {
        let Some(name) = it.asked_as() else {
            return false;
        };
        let one = (it.origin.clone(), name);
        if !it.by_field {
            return self.names.contains(&one);
        }
        let own = it.address();
        self.fields.get(&one).is_some_and(|paths| {
            let mut paths = paths.iter().map(|path| (it.origin.clone(), path.clone()));
            paths.any(|at| at == own || !of_a_schema.contains(&at))
        })
    }
}

/// What names an endpoint.
enum By<'a> {
    Request(Uuid),
    File(&'a Imported),
}

/// The endpoints that no request of the session went to: those that the hosts
/// in Scope name, and those that were imported.
///
/// It looks at every row and compares every path, which is no work for a thread
/// that the proxy needs: `read_aside` has one of its own.
pub async fn read(session: &SessionContext) -> NotCalledList {
    let (include, exclude) = session.runtime.scope_lists().await;
    let definitions = crate::import::definitions::of(session).await;
    let imported = definitions.iter().flat_map(|it| &it.endpoints);
    let operations = imported.clone().filter(|it| it.operation.is_some());
    let operations: HashSet<_> = operations.map(Named::address).collect();
    let imported: BTreeSet<_> = imported.map(|it| it.origin.clone()).collect();
    let ids: Vec<_> = session.store.ids().await.into_iter().map(Some).collect();
    let rows = session
        .store
        .read_without_bodies(&ids, |record| {
            let row = Row::of(record, &include, &exclude, &imported);
            Some((row, asked_for_a_map(record)))
        })
        .await;

    let mut called = Called::new();
    let mut known = BTreeSet::new();
    let mut newest: HashMap<String, (bool, Uuid)> = HashMap::new();
    let mut sources: HashMap<(String, String), (Uuid, Source)> = HashMap::new();
    // The path that GraphQL last went to at each origin in Scope, and the
    // operations of each origin.
    let mut asked_at: BTreeMap<String, (String, Uuid)> = BTreeMap::new();
    let mut asked_by_app = HashSet::new();
    let mut names = HashSet::new();
    let mut queries: HashMap<(String, String), BTreeSet<(bool, String)>> = HashMap::new();
    let (mut asked, mut untold) = (Asked::default(), Vec::new());
    // The newest request to each GraphQL.
    let mut graphql_at = HashMap::new();
    // Of an older version, which did not keep what an operation asks for.
    let mut older = Vec::new();
    let (mut loaded, mut maps) = (HashSet::new(), HashMap::new());
    for (id, row) in ids.into_iter().flatten().zip(rows) {
        let Some((row, map)) = row else { continue };
        if let Some((place, was_there)) = map {
            *maps.entry(place).or_default() |= was_there;
        }
        let Some(row) = row else { continue };
        if row.in_scope {
            known.insert(row.origin.clone());
        }
        let like = newest
            .entry(row.origin.clone())
            .or_insert((row.is_file, id));
        if like.0 || !row.is_file {
            *like = (row.is_file, id);
        }
        loaded.extend(row.script.map(|path| (row.origin.clone(), path)));
        if let Some(source) = row.source {
            // The newest of each, and one of a page that there are many of. GraphQL
            // can have a page at its path.
            let more = if source.is_schema { "?schema" } else { "" };
            let key = (row.origin.clone(), row.parts.join("/") + more);
            // An answer that refuses the schema, or has a part of it, is small.
            let held = sources.get(&key).filter(|_| source.is_schema);
            if held.is_none_or(|(_, held)| source.size >= held.size / 10) {
                sources.insert(key, (id, source));
            }
        }
        if let Some(graphql) = row.graphql {
            if graphql.fields.is_empty() && graphql.does != graphql::Kind::Unknown {
                older.push((row.origin.clone(), id));
            }
            names.extend(graphql.names.iter().map(|it| bare_name(it)));
            asked.add(&row.origin, &row.path, graphql);
            let at = (row.origin.clone(), row.path.clone());
            let query = (row.is_by_sniper, row.query);
            queries.entry(at.clone()).or_default().insert(query);
            graphql_at.insert(at, id);
            if row.in_scope && !row.is_by_sniper {
                asked_by_app.insert(row.origin.clone());
            }
            // Sniper can have gone to a path to see whether one is there.
            if row.in_scope && !(row.is_by_sniper && asked_by_app.contains(&row.origin)) {
                asked_at.insert(row.origin.clone(), (row.path, id));
            }
        } else if row.is_untold {
            untold.push((row.origin.clone(), row.path, id));
        }
        if !row.is_unfilled {
            let key = (row.origin, row.parts);
            called.entry(key).or_default().insert(row.method);
        }
    }

    for queries in queries.values_mut() {
        *queries = without_names(std::mem::take(queries), &names);
    }
    let with_query = |origin: &str, path: &str| {
        let queries = queries.get(&(origin.to_string(), path.to_string()));
        match queries.and_then(only_query) {
            Some(query) => format!("{path}?{query}"),
            None => path.to_string(),
        }
    };

    // A path in a script is one of the page that has it, whatever host the
    // script is from, and another script can have asked for it.
    let referers: HashMap<_, _> = sources
        .values()
        .filter(|(_, source)| source.script)
        .filter_map(|(_, source)| Some((source.url.as_str(), source.referer.as_ref()?)))
        .collect();
    let page_of = |source: &Source| {
        let mut page = &source.url;
        for _ in 0..4 {
            match referers.get(page.as_str()) {
                Some(referer) => page = referer,
                None => break,
            }
        }
        page.clone()
    };
    let mut chosen: Vec<_> = sources
        .values()
        .filter_map(|(id, source)| {
            let page = page_of(source);
            // Without a Scope each script that the pages have is here, and the
            // paths in one of another site are that site's.
            let site = page.origin().ascii_serialization();
            (is_of_the_site(&site, &source.host) || !include.is_empty()).then_some((
                source.sequence,
                *id,
                source,
                page,
            ))
        })
        .collect();
    // The scripts that Sniper got come last: they would push out the older one
    // that names the rest of them.
    chosen.sort_by_key(|(sequence, _, source, _)| (source.is_got, std::cmp::Reverse(*sequence)));
    let mut size = 0;
    let all = chosen.len();
    chosen.retain(|(.., source, _)| {
        size += source.size;
        size <= MAX_BYTES
    });
    let mut partial = chosen.len() < all;

    let pages: HashMap<_, _> = chosen
        .iter()
        .map(|(_, id, source, page)| {
            let script = source.script.then(|| source.url.clone());
            let mut graphql = source.url.clone();
            let query = query_of_graphql(source.url.query().unwrap_or_default());
            let query = without_name(&query, &names);
            graphql.set_query(Some(&*query).filter(|it| !it.is_empty()));
            // A schema in a file is that of the GraphQL beside it.
            let graphql = if source.is_schema {
                Some(graphql)
            } else {
                let origin = source.url.origin().ascii_serialization();
                let path = asked_at.get(&origin).filter(|_| !source.script);
                path.and_then(|(path, _)| source.url.join(&with_query(&origin, path)).ok())
            };
            (*id, (page.clone(), script, graphql))
        })
        .collect();
    let from: HashMap<Uuid, (u64, String, Url)> = chosen
        .into_iter()
        .map(|(sequence, id, source, page)| (id, (sequence, source.url.to_string(), page)))
        .collect();
    let mut ids: Vec<_> = from.keys().copied().collect();
    ids.sort_by_key(|id| std::cmp::Reverse(from[id].0));
    // A host that the Scope names is one to look at before anybody went there.
    // Of one that HTTP has, only its captured origins are the site's.
    let hosts: HashSet<String> = known.iter().map(|it| host_of(it).to_string()).collect();
    let (wanted, unwanted) = (include.clone(), exclude.clone());
    let known = Arc::new(move |origin: &str| {
        let host = host_of(origin);
        known.contains(origin)
            || !wanted.is_empty()
                && !hosts.contains(host)
                && is_host_in_scope(host, &wanted, &unwanted)
    });
    let has_scope = !include.is_empty();
    let missing = scripts::Missing::new(loaded, maps, include, exclude);
    let written = (Vec::new(), graphql::MOST_READ);
    let texts = session.texts_read.clone();
    let room = texts.room(|id| from.contains_key(id));
    let read = (Vec::new(), written, missing, 0, room);
    let pages = Arc::new(pages);
    // A full list takes nothing more, so nothing more is read for it.
    let full = Arc::new(AtomicBool::new(false));
    let ahead = {
        let (texts, pages, known) = (texts.clone(), pages.clone(), known.clone());
        let full = full.clone();
        move |id, bodies, read: ReadBodies| {
            let (page, _, graphql) = &pages[&id];
            if full.load(Relaxed) || texts.kept(&id, bodies, page, graphql).is_some() {
                return None;
            }
            let text = TextRead::of(&read()?, bodies, &pages[&id], &*known, graphql::MOST_READ);
            Some(text.map(Arc::new))
        }
    };
    let named = session
        .store
        .visit_with_bodies(ids, read, ahead, move |list, id, bodies, ahead, read| {
            let (named, (written, left), missing, size, room) = list;
            if *size > MAX_NAMED {
                full.store(true, Relaxed);
                return;
            }
            let (page, _, graphql) = &pages[&id];
            let kept = texts.kept(&id, bodies, page, graphql);
            let is_new = kept.is_none();
            // What was read with more left than there is now has more in it.
            let text = match kept.map_or(ahead, |it| Some(Some(it))) {
                Some(None) => None,
                Some(Some(text)) if text.spent < *left => Some(text),
                _ => read()
                    .and_then(|row| TextRead::of(&row, bodies, &pages[&id], &*known, *left))
                    .map(Arc::new),
            };
            let Some(text) = text else { return };
            if is_new && text.bodies.is_some() {
                if let Some(rest) = room.checked_sub(text.size()) {
                    *room = rest;
                    texts.all().insert(id, text.clone());
                }
            }
            for it in text.named.iter().filter(|it| known(&it.origin)) {
                *size += it.size();
                named.push((it.clone(), By::Request(id)));
            }
            missing.add(id, &text.page, &text.scripts);
            if let (Some(script), Some(map)) = (&pages[&id].1, &text.map) {
                missing.add_map(id, &text.page, script, text.size, map);
            }
            missing.partial |= text.cut;
            *left -= text.spent;
            written.extend(text.written.iter().map(|it| (it.clone(), id)));
        })
        .await;
    let ((named, (written, left), mut missing, size, _), unread) = named.unwrap_or_default();
    partial |= size > MAX_NAMED || missing.partial || left == 0;
    let is_graphql = |origin: &str, path: &str| asked_at.get(origin).is_some_and(|it| it.0 == path);
    let untold = untold.into_iter().filter_map(|(origin, path, id)| {
        let is_one = is_graphql(&origin, &path) || operations.contains(&(origin, path));
        is_one.then_some(id)
    });
    let imported = definitions.iter().flat_map(|it| &it.endpoints);
    let of_a_schema = imported.chain(named.iter().map(|(it, _)| it));
    let of_a_schema = of_a_schema.filter(|it| it.by_field);
    let of_a_schema: HashSet<_> = of_a_schema.map(Named::address).collect();
    let with_a_schema: HashSet<_> = of_a_schema.iter().map(|(origin, _)| origin).collect();
    let older = older.into_iter();
    let older = older.filter_map(|(origin, id)| with_a_schema.contains(&origin).then_some(id));
    let tell = |asked: &mut Asked, record: &TransactionRecord| {
        if let Some(graphql) = graphql::of_record(record) {
            let path = record.path.split(['?', '#']).next().unwrap_or("");
            asked.add(&origin_of(record).unwrap_or_default(), path, graphql);
        }
    };
    let untold = untold.chain(older).collect();
    let told = session.store.visit_these(untold, asked, tell);
    let asked = told.await.map(|(asked, _)| asked);
    let listed = definitions.iter().map(|it| Imported {
        id: it.id,
        name: it.name.clone(),
        endpoints: it.endpoints.len(),
    });
    let listed: Vec<_> = listed.collect();
    // The script puts the address of its API in front of such a path, somewhere
    // else. Where all paths that begin so went, this one goes too.
    let mut begun: HashMap<_, BTreeSet<&String>> = HashMap::new();
    for (origin, path) in called.keys() {
        let origins = begun
            .entry(path.first().map(|it| beginning(it)))
            .or_default();
        origins.insert(origin);
    }
    let named = named.into_iter().map(|(mut it, by): (Named, By)| {
        let By::Request(id) = &by else {
            return (it, by);
        };
        let page = from[id].2.origin().ascii_serialization();
        let origins = begun.get(&it.parts().first().map(|it| beginning(it)));
        let origin = origins
            .filter(|all| all.len() == 1)
            .and_then(|all| all.first());
        if let Some(origin) = origin.filter(|_| !it.whole && it.origin == page) {
            if has_scope || is_of_the_site(&page, host_of(origin)) {
                it.origin = origin.to_string();
            }
        }
        (it, by)
    });
    // What the person brought in stands before what a script says of the same.
    let all = definitions.into_iter().zip(&listed);
    let all = all.flat_map(|(of, it)| of.endpoints.into_iter().map(|one| (one, By::File(it))));
    // Nothing is said of an operation when it could have been called.
    let all = all.chain(named).filter(|(it, _)| {
        it.operation.is_none() || (asked.as_ref()).is_some_and(|asked| !asked.has(it, &of_a_schema))
    });
    let (left, is_all) = not_called(all.collect(), &called);
    partial |= !is_all;
    let mut maps = missing.maps();
    let mut scripts = missing.scripts;
    let endpoints = left.into_iter().map(|(it, by)| {
        let (named_in, definition) = match by {
            By::Request(id) => (Some(id), None),
            By::File(file) => (None, Some(file)),
        };
        let row = named_in.map(|id| &from[&id]);
        // It has the sign-in that this GraphQL takes, or another one there.
        let graphql = || asked_at.get(&it.origin).map(|(_, id)| *id);
        let graphql = || graphql_at.get(&it.address()).copied().or_else(graphql);
        let graphql = it.by_field.then(graphql).flatten();
        let newest = || newest.get(&it.origin).map(|newest| newest.1);
        NotCalled {
            like: graphql.or_else(newest),
            origin: it.origin,
            method: it.method,
            path: it.path,
            operation: it.operation,
            named_in,
            named_in_sequence: row.map(|row| row.0),
            named_in_url: match (row, definition) {
                (Some(row), _) => row.1.clone(),
                (_, file) => file.map(|it| it.name.clone()).unwrap_or_default(),
            },
            definition: definition.map(|it| it.id),
            request: it.request,
        }
    });
    let mut endpoints: Vec<_> = endpoints.collect();
    let of_a_file: HashSet<_> = endpoints
        .iter()
        .filter_map(|it| Some((it.origin.clone(), it.operation.clone()?)))
        .collect();
    // Nor of one in a script when no request says where GraphQL goes. One to a
    // host out of Scope does not.
    let left = asked.filter(|_| !asked_at.is_empty()).map(|asked| {
        let mut asked = asked.names;
        asked.retain(|(origin, _)| asked_at.contains_key(origin));
        graphql::not_called(written, &asked.into_iter().map(|(_, name)| name).collect())
    });
    let (paths, mut size) = (endpoints.len(), 0);
    for (operation, body, id) in left.into_iter().flatten() {
        size += body.as_ref().map_or(graphql::LONGEST_TEXT, String::len);
        if size > MAX_NAMED || endpoints.len() - paths >= MAX_ROWS {
            partial = true;
            break;
        }
        // The text says nothing of where it goes: to the GraphQL of its page.
        let page = from[&id].2.origin().ascii_serialization();
        let of_the_site = || {
            let mut others = asked_at.iter();
            others.find(|(origin, _)| is_of_the_site(&page, host_of(origin)))
        };
        let Some((origin, (path, like))) = asked_at.get_key_value(&page).or_else(of_the_site)
        else {
            continue;
        };
        if of_a_file.contains(&(origin.clone(), operation.clone())) {
            continue;
        }
        let Some(body) = body else {
            partial = true;
            continue;
        };
        let path = with_query(origin, path);
        let mut request = Described {
            path: path.clone(),
            body,
            ..Default::default()
        };
        request.push_header("Content-Type", "application/json");
        endpoints.push(NotCalled {
            origin: origin.clone(),
            method: Some("POST".to_string()),
            path,
            operation: Some(operation),
            named_in: Some(id),
            named_in_sequence: Some(from[&id].0),
            named_in_url: from[&id].1.clone(),
            definition: None,
            like: Some(*like),
            request: Some(request),
        });
    }
    // One of GraphQL stands behind the paths of its origin.
    endpoints.sort_by(|a, b| a.origin.cmp(&b.origin));
    let longest = endpoints.len().max(scripts.len()).max(maps.len());
    partial |= unread > 0 || longest > MAX_ROWS;
    endpoints.truncate(MAX_ROWS);
    scripts.truncate(MAX_ROWS);
    maps.truncate(MAX_ROWS);
    NotCalledList {
        schema_version: 1,
        session_id: session.id(),
        endpoints,
        definitions: listed,
        scripts,
        maps,
        getting: session.scripts_left.now(),
        partial,
    }
}

/// What of a query belongs to the address: `/index.php?graphql` is that of one,
/// and what was asked for is not.
pub(crate) fn query_of_graphql(query: &str) -> String {
    let is_of_it = |pair: &&str| {
        let asks = ["query", "variables", "operationName", "extensions"];
        !pair.is_empty() && !asks.contains(&pair.split('=').next().unwrap_or(""))
    };
    query
        .split('&')
        .filter(is_of_it)
        .collect::<Vec<_>>()
        .join("&")
}

/// `getorder` of `query GetOrder`: a request can have it in its address too.
fn bare_name(operation: &str) -> String {
    let name = operation.rsplit(' ').next().unwrap_or("");
    name.to_ascii_lowercase()
}

/// `?op=GetOrder` says what is asked for, like the names that GraphQL has for it.
fn without_name(query: &str, names: &HashSet<String>) -> String {
    let is_of_it = |pair: &&str| {
        let value = pair.split_once('=').map_or(*pair, |(_, value)| value);
        !names.contains(&value.to_ascii_lowercase())
    };
    let pairs: Vec<_> = query.split('&').filter(is_of_it).collect();
    pairs.join("&")
}

fn without_names(
    sent: BTreeSet<(bool, String)>,
    names: &HashSet<String>,
) -> BTreeSet<(bool, String)> {
    let sent = sent.into_iter();
    sent.map(|(is_by_sniper, query)| (is_by_sniper, without_name(&query, names)))
        .collect()
}

/// What of the query belongs to the address, by what went there: `/index.php?graphql`
/// is an address, and `/graphql?op=Me` one of its requests. Those that Sniper sent
/// count where there are no others: they can leave out a key to see what happens.
fn only_query(sent: &BTreeSet<(bool, String)>) -> Option<&str> {
    let (is_by_sniper, query) = sent.first()?;
    let is_only = sent.iter().filter(|it| it.0 == *is_by_sniper).count() == 1;
    (is_only && !query.is_empty()).then_some(query)
}

/// Where the GraphQL of a session is, if all of it in Scope went to one address.
pub(crate) async fn graphql_address(session: &SessionContext) -> Option<String> {
    let (include, exclude) = session.runtime.scope_lists().await;
    let ids: Vec<_> = session.store.ids().await.into_iter().map(Some).collect();
    let address = |record: &TransactionRecord| {
        let names = record.graphql.as_ref()?.names.iter();
        let names: Vec<_> = names.map(|it| bare_name(it)).collect();
        let path = record.path.split('#').next()?;
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let origin = origin_of(record).filter(|_| !record.is_a_guess())?;
        let is_in_scope = is_host_in_scope(&record.host, &include, &exclude);
        let query = (record.is_sent_by_sniper(), query_of_graphql(query));
        is_in_scope.then(|| (origin + path, query, names))
    };
    let rows = session.store.read_without_bodies(&ids, address).await;
    let mut all: BTreeMap<String, BTreeSet<_>> = BTreeMap::new();
    let mut names = HashSet::new();
    for (at, query, of_it) in rows.into_iter().flatten() {
        all.entry(at).or_default().insert(query);
        names.extend(of_it);
    }
    // What the app itself sent stands first. Where Sniper alone went says nothing
    // beside it.
    let is_by_app = |sent: &BTreeSet<(bool, String)>| sent.first().is_some_and(|it| !it.0);
    if all.values().any(is_by_app) {
        all.retain(|_, sent| is_by_app(sent));
    }
    let (at, sent) = all.pop_first().filter(|_| all.is_empty())?;
    let sent = without_names(sent, &names);
    Some(match only_query(&sent) {
        Some(query) => format!("{at}?{query}"),
        None => at,
    })
}

pub(crate) async fn read_aside(
    session: Arc<SessionContext>,
) -> Result<NotCalledList, tokio::task::JoinError> {
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || runtime.block_on(read(&session))).await
}

#[cfg(test)]
mod tests {
    use http::{header::CONTENT_TYPE, HeaderMap, HeaderValue};
    use serde_json::json;

    use super::*;
    use crate::model::MessageRecord;

    // Most strings in a bundle that start with a slash are no endpoint that
    // nobody called. One case for each reason to leave one out, and for each
    // that must stay.
    #[test]
    fn a_text_names_an_endpoint_that_no_request_went_to() {
        const JS: &str = "application/javascript";
        const HTML: &str = "text/html; charset=utf-8";
        const JSON: &str = "application/json";
        // The page is https://shop.example.com/cart, and these were called.
        let called = [
            "GET /cart",
            "GET /api/v2/me",
            "GET /api/v2/orders/1042",
            "PATCH /api/v2/me",
            "GET /api/v2/orders/1042/items",
            "GET /user/login",
            "GET /api/v2/team/all",
        ];
        for (why, kind, text, expected) in [
            // What must stay.
            (
                "a path of the server",
                JS,
                r#"get("/api/v2/admin/export")"#,
                "/api/v2/admin/export",
            ),
            (
                "a value in it",
                JS,
                "post(`/api/v2/admin/impersonate/${user.id}`)",
                "/api/v2/admin/impersonate/{id}",
            ),
            (
                "a call in it",
                JS,
                "get(`/api/v2/files/${encodeURIComponent(name)}/raw`)",
                "/api/v2/files/{name}/raw",
            ),
            (
                "a query",
                JS,
                r#""/api/v2/coupons/redeem?code=""#,
                "/api/v2/coupons/redeem?code=",
            ),
            (
                "its address in front",
                JS,
                "get(`${API}/coupons/redeem`)",
                "/coupons/redeem",
            ),
            (
                "twice",
                JS,
                r#"["/api/v2/a1b", "/api/v2/a1b?page=2"]"#,
                "/api/v2/a1b",
            ),
            (
                "another host of the site",
                JS,
                r#""https://api.example.com/v1/refunds""#,
                "https://api.example.com/v1/refunds",
            ),
            (
                "a form",
                HTML,
                r#"<form method="post" action="/cart"><input name="note"></form>"#,
                "POST /cart",
            ),
            (
                "a script in the page",
                HTML,
                "<script>fetch(`/api/v2/gifts/${id}`)</script>",
                "/api/v2/gifts/{id}",
            ),
            (
                "an API description",
                JSON,
                r#"{"openapi":"3.0.0","servers":[{"url":"/api/v2"}],"paths":{
                    "/me":{"get":{},"patch":{},"delete":{},"parameters":[]},
                    "/orders/{orderId}":{"get":{}}}}"#,
                "DELETE /api/v2/me",
            ),
            (
                "one that names a host of its authors",
                JSON,
                r#"{"swagger":"2.0","host":"localhost:8080","basePath":"/api/v2","paths":{"/refund":{"post":{}}}}"#,
                "POST /api/v2/refund",
            ),
            (
                "a description knows the method",
                HTML,
                r#"<form method="post" action="/api/v2/gift"></form><script>"/api/v2/gift"</script>"#,
                "POST /api/v2/gift",
            ),
            (
                "a value beside a fixed path that was called",
                JSON,
                r#"{"openapi":"3.0.0","paths":{
                    "/user/{name}":{"get":{},"delete":{}},"/user/login":{"get":{}}}}"#,
                "DELETE /user/{name} GET /user/{name}",
            ),
            (
                "the same in a script",
                JS,
                r#"get("/user/login") + get(`/user/${name}`)"#,
                "/user/{name}",
            ),
            (
                "the same with an address in front",
                JS,
                r#"get("/team/all") + get(`/team/${name}`)"#,
                "/team/{name}",
            ),
            // The method beside a path in a script.
            (
                "the argument before it",
                JS,
                r#"api("POST", "/api/v2/billing/checkout", { plan })"#,
                "POST /api/v2/billing/checkout",
            ),
            (
                "the argument after it",
                JS,
                r#"api("/api/v2/billing/checkout", "PUT", { plan })"#,
                "PUT /api/v2/billing/checkout",
            ),
            (
                "behind a base",
                JS,
                r#"fetch(BASE + "/api/v2/me", { method: "DELETE" })"#,
                "DELETE /api/v2/me",
            ),
            (
                "in the options of fetch",
                JS,
                "fetch(`/api/v2/keys/${key.id}`, { headers: { a: 1 }, method: 'DELETE' })",
                "DELETE /api/v2/keys/{id}",
            ),
            (
                "a path that was called with another method",
                JS,
                r#"api("DELETE", "/api/v2/me") + api("PATCH", "/api/v2/me")"#,
                "DELETE /api/v2/me",
            ),
            (
                "a path that others start with, of another method",
                JS,
                r#"api("POST", "/api/v2/orders") + api("GET", "/api/v2/orders")"#,
                "POST /api/v2/orders",
            ),
            (
                "the same with a value in it",
                JS,
                "api('DELETE', `/api/v2/orders/${id}`) + api('GET', `/api/v2/orders/${id}`)",
                "DELETE /api/v2/orders/{id}",
            ),
            (
                "its address in front",
                JS,
                r#"api("PATCH", "/me") + api("PUT", "/me")"#,
                "PUT /me",
            ),
            (
                "the same path by itself in another place",
                JS,
                r#"let at = "/api/v2/refund"; api("POST", "/api/v2/refund")"#,
                "POST /api/v2/refund",
            ),
            // What was called.
            (
                "a fixed path of another method",
                JSON,
                r#"{"openapi":"3.0.0","paths":{
                    "/user/{name}":{"get":{}},"/user/login":{"post":{}}}}"#,
                "POST /user/login",
            ),
            ("called", JS, r#""/api/v2/me""#, ""),
            (
                "called, by a protocol with methods of its own",
                JS,
                r#"rpc.call("/user/login", { method: "post" })"#,
                "",
            ),
            (
                "the end of a called path",
                JS,
                r#""/me" + "/orders/" + "/items""#,
                "",
            ),
            ("called with a value", JS, "`/api/v2/orders/${id}`", ""),
            ("a value before it", JS, "`${API}/orders/${id}`", ""),
            ("an address that others start with", JS, r#""/api/v2""#, ""),
            ("a value at the end of one", JS, "`/api/v2/${path}`", ""),
            (
                "a form that was sent",
                HTML,
                r#"<form action="/cart"></form>"#,
                "",
            ),
            // What is no endpoint of the server.
            (
                "a file",
                JS,
                r#""/img/logo.svg" + "/fonts/a.woff2?v=3""#,
                "",
            ),
            (
                "a page of the router",
                JS,
                r#""/products/:id" + "/:lang/about""#,
                "",
            ),
            (
                "no path",
                JS,
                r#"["/", "/g", "//", "/*", "/>", "/^api/", "/a b", "/(x)", "</p>"]"#,
                "",
            ),
            ("a value alone", JS, "`/${path}` + `/${a}/${b}`", ""),
            (
                "a comment",
                JS,
                "// see \"/api/v2/old\"\n/* '/api/v2/older' */",
                "",
            ),
            (
                "another site",
                JS,
                r#""https://example.org/docs/errors" + "//example.org/collect/it""#,
                "",
            ),
            ("a link", HTML, r#"<a href="/blog/a-post">A post</a>"#, ""),
            ("other JSON", JSON, r#"{"paths":{"/x":{"get":{}}}}"#, ""),
        ] {
            let page = Url::parse("https://shop.example.com/cart").unwrap();
            let mut paths = Called::new();
            for (method, path) in called.iter().filter_map(|it| it.split_once(' ')) {
                let key = ("https://shop.example.com".to_string(), parts(path));
                paths.entry(key).or_default().insert(method.to_string());
            }
            let known = |origin: &str| origin.ends_with(".example.com");
            let named = named_in(&page, None, kind, text, known, &Cell::default()).into_iter();
            let left: Vec<_> = not_called(named.map(|it| (it, ())).collect(), &paths)
                .0
                .into_iter()
                .map(|(it, ())| {
                    let method = it.method.map(|it| it + " ").unwrap_or_default();
                    let origin = it.origin.trim_start_matches("https://shop.example.com");
                    format!("{method}{origin}{}", it.path)
                })
                .collect();
            assert_eq!(left.join(" "), expected, "{why}: {text}");
        }
    }

    fn config() -> crate::config::AppConfig {
        crate::config::AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: std::env::temp_dir().join(format!("sniper-not-called-{}", Uuid::new_v4())),
        }
    }

    fn message(kind: &str, text: &str) -> MessageRecord {
        let kind = HeaderMap::from_iter([(CONTENT_TYPE, HeaderValue::from_str(kind).unwrap())]);
        MessageRecord::from_headers_and_body(&kind, text.as_bytes(), text.len())
    }

    fn answered(path: String, kind: &str, text: &str) -> TransactionRecord {
        let mut row = crate::store::tests::graphql_request("");
        (row.method, row.path) = ("GET".into(), path);
        row.request = MessageRecord::from_headers_and_body(&HeaderMap::new(), b"", 0);
        row.response = Some(message(kind, text));
        row
    }

    /// The list of a session that has these answers of https://shop.example.com,
    /// which GraphQL went to before.
    async fn list_of(answers: Vec<(String, &str, String)>) -> NotCalledList {
        let config = config();
        let state = crate::state::AppState::new(config.clone()).unwrap();
        let session = state.session().await;
        let asked = crate::store::tests::graphql_request("query Me { me }");
        let rows = answers.into_iter();
        let rows = rows.map(|(path, kind, text)| answered(path, kind, &text));
        for row in rows.chain([asked]) {
            session.store.insert(row).await;
        }
        let list = read(&session).await;
        // What is kept of the texts makes no other one.
        assert_eq!(json!(read(&session).await), json!(list));
        drop((session, state));
        let _ = std::fs::remove_dir_all(config.data_dir);
        list
    }

    #[tokio::test]
    async fn a_host_of_the_scope_that_no_request_went_to_is_in_the_list() {
        let config = config();
        let state = crate::state::AppState::new(config.clone()).unwrap();
        let session = state.session().await;
        let text = r#"get("https://ops.example.com/debug");get("https://old.example.com/debug");
            get("http://shop.example.com/api/me");get("https://ops.other.example/debug")"#;
        let script = answered("/js/app.js".into(), "text/javascript", text);
        session.store.insert(script).await;
        let list = || async {
            let list = read(&session).await.endpoints.into_iter();
            list.map(|it| (it.origin + &it.path, it.like))
                .collect::<Vec<_>>()
        };
        // Without a Scope nothing says that the host is one to look at.
        assert_eq!(list().await, []);
        let scope = crate::runtime::RuntimeSettingsUpdate {
            scope_patterns: Some(vec!["*.example.com".to_string()]),
            excluded_scope_patterns: Some(vec!["old.example.com".to_string()]),
            ..Default::default()
        };
        session.runtime.update(scope).await.unwrap();
        // Of a host that HTTP has, only the origin that requests went to.
        let debug = "https://ops.example.com/debug".to_string();
        assert_eq!(list().await, [(debug, None)]);
        drop((session, state));
        let _ = std::fs::remove_dir_all(config.data_dir);
    }

    // The script puts the address of its API in front, which stands elsewhere in
    // it. At the page's own origin the app answers `/v1/bills/7` with its start page.
    #[tokio::test]
    async fn a_path_of_a_script_is_where_the_paths_beside_it_went() {
        let script = "get(`/v2/orders/${id}`);get(`/v1/bills/${id}`);get('/v2/admin/users');\
            get('/settings/team');get('/api/export')";
        // Of these requests, `false` is one to the page's own origin.
        for (sent, expected) in [
            (
                &[(true, "/v2/orders/7")][..],
                &["api /v1/bills/{id}", "api /v2/admin/users"][..],
            ),
            // The page's own origin has such paths too, or another one has.
            (&[(true, "/v2/orders/7"), (false, "/v2/me")], &[]),
            (&[(false, "/v2/orders/7")], &[]),
            (&[(true, "/orders/7")], &[]),
        ] {
            let config = config();
            let state = crate::state::AppState::new(config.clone()).unwrap();
            let session = state.session().await;
            let js = answered("/app.js".into(), "text/javascript", script);
            session.store.insert(js).await;
            for (is_api, path) in sent {
                let mut row = answered(path.to_string(), "application/json", "{}");
                if *is_api {
                    row.host = "api.example.com".into();
                }
                session.store.insert(row).await;
            }
            let list = read(&session).await.endpoints.into_iter();
            let list: Vec<_> = list
                .filter(|it| it.origin == "https://api.example.com")
                .map(|it| format!("api {}", it.path))
                .collect();
            assert_eq!(list, expected, "{sent:?}");
            drop((session, state));
            let _ = std::fs::remove_dir_all(config.data_dir);
        }
    }

    // A browser takes the two for other sites, but the app is one.
    #[tokio::test]
    async fn a_page_on_http_can_have_its_api_and_scripts_on_https() {
        let script = "get('/v2/admin/users');gql`query Refunds { refunds { id } }`;\
            import('./admin-Ab12Cd34.js')";
        for (scheme, host) in [
            ("http", "shop.example.com"),
            ("https", "static.example.com"),
        ] {
            let config = config();
            let state = crate::state::AppState::new(config.clone()).unwrap();
            let session = state.session().await;
            let mut js = answered("/app.js".into(), "text/javascript", script);
            (js.scheme, js.host) = (scheme.into(), host.into());
            js.request.headers.push(crate::model::HeaderRecord {
                name: "referer".into(),
                value: "http://shop.example.com/cart".into(),
            });
            session.store.insert(js).await;
            let mut page = answered("/cart".into(), "text/html", "<h1>Cart</h1>");
            page.scheme = "http".into();
            session.store.insert(page).await;
            for mut row in [
                answered("/v2/orders/7".into(), "application/json", "{}"),
                crate::store::tests::graphql_request("query Me { me }"),
            ] {
                (row.scheme, row.host) = ("https".into(), "api.example.com".into());
                session.store.insert(row).await;
            }
            let NotCalledList {
                endpoints, scripts, ..
            } = read(&session).await;
            let shown = |it: &NotCalled| (it.origin.clone() + &it.path, it.operation.clone());
            let shown: Vec<_> = endpoints.iter().map(shown).collect();
            let api = |path: &str| format!("https://api.example.com{path}");
            let expected = [
                (api("/v2/admin/users"), None),
                (api("/graphql"), Some("query Refunds".to_string())),
            ];
            assert_eq!(shown, expected, "{host}");
            let scripts: Vec<_> = scripts.into_iter().map(|it| it.url).collect();
            let expected = format!("{scheme}://{host}/admin-Ab12Cd34.js");
            assert!(scripts.contains(&expected), "{scripts:?}");
            drop((session, state));
            let _ = std::fs::remove_dir_all(config.data_dir);
        }
    }

    // Its script has the same, and a tenth of its size.
    #[tokio::test]
    async fn a_captured_source_map_names_nothing() {
        let list = |end: &'static str| async move {
            let code = r#"get("/api/v0/debug/users")"#;
            let description = json!({ "openapi": "3.0.0", "paths": { "/v0/x": { "get": {} } } });
            let list = list_of(vec![
                (format!("/js/app.js{end}"), "text/javascript", code.into()),
                (
                    format!("/js/openapi.json{end}"),
                    "application/json",
                    description.to_string(),
                ),
            ]);
            list.await.endpoints.len()
        };
        assert_eq!((list("").await, list(".map").await), (2, 0));
    }

    // What a text names is kept, or a session with 60 MB of scripts is read whole
    // each time that the list is asked for.
    #[tokio::test]
    async fn a_text_is_read_again_when_it_or_its_page_is_another() {
        const JS: &str = "text/javascript";
        let config = config();
        let state = crate::state::AppState::new(config.clone()).unwrap();
        let session = state.session().await;
        let from = |mut row: TransactionRecord, page: &str| {
            let referer = HeaderMap::from_iter([("referer", page)].map(|(name, value)| {
                (
                    http::HeaderName::from_static(name),
                    HeaderValue::from_str(value).unwrap(),
                )
            }));
            row.request = MessageRecord::from_headers_and_body(&referer, b"", 0);
            row
        };
        let text = r#"get("/api/orders");import("./orders.js");`query Orders { a }`"#;
        let mut script = answered("/js/late.js".into(), JS, text);
        script.host = "cdn.shop.example.com".into();
        let script = from(script, "https://cdn.shop.example.com/js/app.js");
        let page = answered("/cart".into(), "text/html", "");
        let asked = crate::store::tests::graphql_request("query Me { me }");
        for row in [&script, &page, &asked] {
            session.store.insert(row.clone()).await;
        }
        let list = || async {
            let list = read(&session).await;
            let named = list.endpoints.into_iter().map(|it| {
                let name = it.operation.unwrap_or(it.path);
                name + " of " + &it.origin["https://".len()..]
            });
            let scripts = list.scripts.into_iter();
            let scripts = scripts.map(|it| it.url["https://".len()..].to_string());
            named.chain(scripts).collect::<Vec<_>>().join(", ")
        };
        let kept = || session.texts_read.all().get(&script.id).cloned().unwrap();

        let first = "/api/orders of cdn.shop.example.com, query Orders of shop.example.com, cdn.shop.example.com/js/orders.js";
        assert_eq!(list().await, first);
        let read_before = kept();
        assert_eq!(list().await, first);
        assert!(Arc::ptr_eq(&read_before, &kept()), "it was read again");

        // The script that loaded it comes in, with the page that it is of.
        let mut app = answered("/js/app.js".into(), JS, "");
        app.host = script.host.clone();
        let app = from(app, "https://shop.example.com/cart");
        session.store.insert(app).await;
        let moved = first.replacen("cdn.shop", "shop", 1);
        assert_eq!(list().await, moved);

        let edit = |row: &mut TransactionRecord| {
            row.response = Some(message(JS, r#"get("/api/refund");"#));
        };
        session.store.update_record(script.id, edit).await.unwrap();
        assert_eq!(list().await, "/api/refund of shop.example.com");

        // What the list no longer reads is not kept.
        session.store.replace_all(vec![page, asked]).await;
        assert_eq!(list().await, "");
        assert_eq!(session.texts_read.all().len(), 1);
        drop((session, state));
        let _ = std::fs::remove_dir_all(config.data_dir);
    }

    // It opens in Replay as the script has it, and a press on Send with the
    // braces still there took it off the list.
    #[tokio::test]
    async fn a_path_that_still_has_a_name_in_braces_was_not_called() {
        let script = "get(`/api/v2/orders/${id}`)";
        for (sent, is_left) in [
            ("/api/v2/orders/{id}", true),
            ("/api/v2/orders/{id}?page=2", true),
            ("/api/v2/orders/%7Bid%7D", true),
            ("/api/v2/orders/{{order_id}}", true),
            ("/api/v2/orders/7", false),
            ("/api/v2/orders/blue", false),
            // Some servers write an id so.
            (
                "/api/v2/orders/{0f8fad5b-d9cb-469f-a165-70867728950e}",
                false,
            ),
            ("/api/v2/orders/{}", false),
        ] {
            let list = list_of(vec![
                ("/app.js".into(), "text/javascript", script.into()),
                (sent.into(), "application/json", "{}".into()),
            ]);
            let left: Vec<_> = list.await.endpoints.into_iter().map(|it| it.path).collect();
            let expected: &[&str] = if is_left {
                &["/api/v2/orders/{id}"]
            } else {
                &[]
            };
            assert_eq!(left, expected, "{sent}");
        }
    }

    // Each of them is within the limits of one.
    #[tokio::test]
    async fn many_descriptions_together_stay_within_a_limit() {
        let paths = (0..100).map(|at| (format!("/p{at}"), json!({ "get": {} })));
        let paths = Value::Object(paths.collect());
        let one = |at: usize| {
            let address = format!("/{at}{}", "x".repeat(4_000));
            let text =
                json!({ "openapi": "3.0.0", "servers": [{ "url": address }], "paths": paths });
            let path = format!("/{}/openapi.json", "abcdefghij".split_at(at).1);
            (path, "application/json", text.to_string())
        };
        let list = list_of((0..10).map(one).collect()).await;
        let size = serde_json::to_string(&list).unwrap().len();
        assert!(size < 3 * MAX_NAMED, "{size}");
        assert!(list.partial && !list.endpoints.is_empty());
        let list = list_of((0..1).map(one).collect()).await;
        assert!(!list.partial && list.endpoints.len() == 100);
    }

    // The person sees that endpoints are missing for a limit. Those that the
    // description has in another document are none of these.
    #[tokio::test]
    async fn a_description_that_a_limit_cuts_says_so() {
        for (base, paths, partial) in [
            ("/api".to_string(), json!({ "/a": { "get": {} } }), false),
            (
                "/api".to_string(),
                json!({ "/a": { "get": {} }, "/b": { "$ref": "./b.json" } }),
                false,
            ),
            (
                format!("/{}", "x".repeat(MAX_ADDRESS)),
                json!({ "/a": { "get": {} } }),
                true,
            ),
        ] {
            let text = json!({ "swagger": "2.0", "basePath": base, "paths": paths }).to_string();
            let list = list_of(vec![("/openapi.json".into(), "application/json", text)]).await;
            assert_eq!(list.partial, partial, "{} {paths}", base.len());
        }
    }

    // Each name was compared with each called path: a crafted script kept the
    // list busy for minutes, and with it the exit of Sniper.
    #[tokio::test]
    async fn a_script_of_many_names_is_compared_within_a_limit() {
        let list = |name: fn(usize) -> String| {
            let script = (0..1_500).map(name).collect::<Vec<_>>().join(";");
            let mut answers = vec![("/app.js".to_string(), "text/javascript", script)];
            let called = (0..90).map(|at| format!("/shop/called{at}/page"));
            answers.extend(called.map(|path| (path, "text/plain", String::new())));
            list_of(answers)
        };
        // One without a value is looked up.
        let fixed = list(|at| format!("\"/api/name{at}\"")).await;
        assert_eq!((fixed.partial, fixed.endpoints.len()), (false, 1_500));
        let valued = list(|at| format!("`/api/${{id}}/name{at}`")).await;
        assert!(valued.partial && !valued.endpoints.is_empty());
    }

    // 10 MB of `{"":0}` took a gigabyte each time that the list was opened.
    #[tokio::test]
    async fn a_description_of_too_many_values_is_not_read() {
        for (count, partial, endpoints) in [(1_100_000, true, 0), (400_000, false, 1)] {
            let zeros = vec!["0"; count].join(",");
            let text = format!(
                "{{\"openapi\":\"3.0.0\",\"paths\":{{\"/a\":{{\"get\":{{}}}}}},\"x\":[{zeros}]}}"
            );
            let list = list_of(vec![("/openapi.json".into(), "application/json", text)]).await;
            assert_eq!((list.partial, list.endpoints.len()), (partial, endpoints));
        }
    }

    // The app calls its operations as it likes, so a field was called when a
    // request asked for it, under whatever name.
    #[tokio::test]
    async fn the_operations_of_a_schema_that_no_request_asked_for_are_listed() {
        const JSON: &str = "application/json";
        let config = config();
        let state = crate::state::AppState::new(config.clone()).unwrap();
        let session = state.session().await;
        let asks = crate::store::tests::graphql_request;
        let answers = |query: &str, body: Value| {
            let mut row = asks(query);
            row.response = Some(message(JSON, &body.to_string()));
            row
        };
        let list = || async {
            let list = read(&session).await;
            assert!(!list.partial);
            let named = list.endpoints.into_iter();
            named
                .map(|it| (it.operation.unwrap(), it.named_in, it.like))
                .collect::<Vec<_>>()
        };
        let names = |list: &[(String, Option<Uuid>, Option<Uuid>)]| {
            let names: Vec<_> = list.iter().map(|it| it.0.clone()).collect();
            names.join(", ")
        };
        // One of a version that did not keep what it asks for.
        let mut old = asks("query Shown { owner { __typename } }");
        old.graphql = graphql::of_record(&old).map(|it| graphql::Operations {
            fields: Vec::new(),
            ..it
        });
        session.store.replace_all(vec![old]).await;
        let schema = answers(
            "query Ask { __schema { types { name } } }",
            schema::tests::shop(),
        );
        session.store.insert(schema.clone()).await;
        // Its name is that of a mutation, and it asks for something else.
        session
            .store
            .insert(asks("mutation deleteUsers { logout }"))
            .await;
        let newest = asks("query Mine($n: Int!) { mine: orders(first: $n) { id } }");
        session.store.insert(newest.clone()).await;
        let all = "mutation deleteUsers, mutation resetAll, query oldOrders";
        let listed = list().await;
        assert_eq!(names(&listed), all);
        assert_eq!(
            (listed[0].1, listed[0].2),
            (Some(schema.id), Some(newest.id))
        );
        let kept = session.texts_read.all()[&schema.id].clone();

        // The page that asks for the schema is at the same path, and the server
        // refuses another account.
        session
            .store
            .insert(answered("/graphql".into(), "text/html", "<p>"))
            .await;
        let refused = json!({ "errors": [{ "message": "no" }] });
        session
            .store
            .insert(answers("{ __schema { types { name } } }", refused))
            .await;
        assert_eq!(names(&list().await), all);
        assert!(Arc::ptr_eq(&kept, &session.texts_read.all()[&schema.id]));

        session
            .store
            .insert(asks("mutation A { resetAll { name } }"))
            .await;
        assert_eq!(
            names(&list().await),
            "mutation deleteUsers, query oldOrders"
        );

        // A file with a schema is that of the GraphQL beside it.
        let file = answered(
            "/schema.json".into(),
            JSON,
            &schema::tests::shop().to_string(),
        );
        session.store.replace_all(vec![file.clone()]).await;
        assert_eq!(list().await, [], "nothing says where GraphQL goes");
        session.store.insert(newest.clone()).await;
        let listed = list().await;
        assert_eq!((listed.len(), listed[0].1), (4, Some(file.id)));

        // The same in a list, as a client that sends several at a time asks for it.
        let mut in_a_list = answers("", json!([{ "data": null }, schema::tests::shop()]));
        in_a_list.request.body_preview =
            json!([{ "query": "{ me }" }, { "query": "{ __schema { types { name } } }" }])
                .to_string();
        in_a_list.graphql = graphql::of_record(&in_a_list);
        let rows = [&newest, &in_a_list].map(Clone::clone).to_vec();
        session.store.replace_all(rows).await;
        assert_eq!(names(&list().await), format!("{all}, query owner"));
        drop((session, state));
        let _ = std::fs::remove_dir_all(config.data_dir);
    }

    // One of an admin's GraphQL was gone from the list when the app of a customer
    // had asked its own for the same field, and the rest of them opened with the
    // sign-in of a customer.
    #[tokio::test]
    async fn each_graphql_of_a_host_is_listed_by_what_it_was_asked_for() {
        let config = config();
        let state = crate::state::AppState::new(config.clone()).unwrap();
        let session = state.session().await;
        let asks = |path: &str, query: &str| {
            let mut row = crate::store::tests::graphql_request(query);
            row.path = path.into();
            row
        };
        let answers = |path: &str| {
            let mut row = asks(path, "{ __schema { types { name } } }");
            let fields = json!([{ "name": "me" }, { "name": "orders" }, { "name": "users" }]);
            let schema =
                json!({ "__schema": { "types": [{ "name": "Query", "fields": fields }] } });
            row.response = Some(message("application/json", &schema.to_string()));
            row
        };
        let admin = answers("/admin/graphql");
        let mine = asks("/graphql", "query Mine { me }");
        for row in [
            answers("/graphql"),
            admin.clone(),
            // No schema is known of this address, so it can be either of them.
            asks("/graphql/orders", "{ orders }"),
            mine.clone(),
        ] {
            session.store.insert(row).await;
        }
        let list = read(&session).await.endpoints.into_iter();
        let list: Vec<_> = list
            .map(|it| (it.path, it.operation.unwrap(), it.like))
            .collect();
        let row = |path: &str, name: &str, like: Uuid| (path.into(), name.into(), Some(like));
        assert_eq!(
            list,
            [
                row("/admin/graphql", "query me", admin.id),
                row("/admin/graphql", "query users", admin.id),
                row("/graphql", "query users", mine.id),
            ]
        );
        drop((session, state));
        let _ = std::fs::remove_dir_all(config.data_dir);
    }

    // PostGraphile names a mutation after the columns that it goes by.
    #[tokio::test]
    async fn an_operation_with_a_long_name_was_called_too() {
        let config = config();
        let state = crate::state::AppState::new(config.clone()).unwrap();
        let session = state.session().await;
        let long = format!("update{}", "ByUserId".repeat(11));
        let mut row = crate::store::tests::graphql_request("{ __schema { types { name } } }");
        let schema =
            json!({ "__schema": { "types": [{ "name": "Query", "fields": [{ "name": long }] }] } });
        row.response = Some(message("application/json", &schema.to_string()));
        session.store.insert(row).await;
        let list = || async { read(&session).await.endpoints };
        let name = format!("query {long}");
        assert_eq!(list().await[0].operation.as_deref(), Some(&*name));
        let asked = crate::store::tests::graphql_request(&format!("{{ {long} }}"));
        session.store.insert(asked).await;
        assert_eq!(list().await, []);
        drop((session, state));
        let _ = std::fs::remove_dir_all(config.data_dir);
    }

    // WordPress has its GraphQL at `/index.php?graphql`, and a gateway its key there.
    #[tokio::test]
    async fn a_graphql_keeps_the_query_of_its_address() {
        let config = config();
        let state = crate::state::AppState::new(config.clone()).unwrap();
        let session = state.session().await;
        let mut row = crate::store::tests::graphql_request("{ __schema { types { name } } }");
        row.path = "/index.php?graphql&operationName=Ask&key=a%2Fb&variables=%7B%7D".into();
        let schema =
            json!({ "__schema": { "types": [{ "name": "Query", "fields": [{ "name": "me" }] }] } });
        row.response = Some(message("application/json", &schema.to_string()));
        session.store.insert(row).await;
        let list = read(&session).await.endpoints;
        let at = "/index.php?graphql&key=a%2Fb";
        assert_eq!(list.len(), 1);
        assert_eq!(
            (&*list[0].path, &*list[0].request.as_ref().unwrap().path),
            (at, at)
        );
        // What a script asks for goes there too.
        let script = r#"const q = gql`query Orders { orders { id } }`;"#;
        let mut app = answered("/app.js".into(), "text/javascript", script);
        app.host = "shop.example.com".into();
        session.store.insert(app).await;
        let list = read(&session).await.endpoints;
        let paths: Vec<_> = list
            .iter()
            .map(|it| (&*it.path, &*it.request.as_ref().unwrap().path))
            .collect();
        assert_eq!(paths, [(at, at); 2]);
        // Import suggests it. A request that somebody sent to see what the server
        // does without the key says nothing of where the app sends its own.
        let mut tried = crate::store::tests::graphql_request("{ me }");
        tried.path = "/index.php?graphql".into();
        tried.notes = vec![crate::model::REPLAY_NOTE.into()];
        session.store.insert(tried).await;
        let list = read(&session).await.endpoints;
        assert!(!list.is_empty() && list.iter().all(|it| it.path == at));
        let suggested = graphql_address(&session).await.unwrap();
        assert_eq!(suggested, format!("{}{at}", list[0].origin));
        // Nor does one that somebody sent to another path, to see what is there.
        let mut tried = crate::store::tests::graphql_request("{ me }");
        tried.path = "/graphiql".into();
        tried.status = Some(404);
        tried.notes = vec![crate::model::REPLAY_NOTE.into()];
        session.store.insert(tried).await;
        let list = read(&session).await.endpoints;
        assert!(!list.is_empty() && list.iter().all(|it| it.path == at));
        let suggested = graphql_address(&session).await.unwrap();
        assert_eq!(suggested, format!("{}{at}", list[0].origin));
        // The path alone where each request of the app has its own.
        let mut other = crate::store::tests::graphql_request("{ me }");
        other.path = "/index.php?op=Me".into();
        session.store.insert(other).await;
        let suggested = graphql_address(&session).await.unwrap();
        assert_eq!(suggested, format!("{}/index.php", list[0].origin));
        drop((session, state));
        let _ = std::fs::remove_dir_all(config.data_dir);
    }

    // Some apps name each operation in the address too. That of the only one so
    // far is no part of where the others go.
    #[tokio::test]
    async fn the_name_of_an_operation_is_no_part_of_its_address() {
        let config = config();
        let state = crate::state::AppState::new(config.clone()).unwrap();
        let session = state.session().await;
        let mut row = crate::store::tests::graphql_request("query Me { me { id } }");
        row.path = "/graphql?op=Me&key=1".into();
        session.store.insert(row).await;
        let mut asked = crate::store::tests::graphql_request("{ __schema { types { name } } }");
        asked.path = "/graphql?op=me&key=1".into();
        let schema = json!({ "__schema": { "types": [{ "name": "Query", "fields": [{ "name": "orders" }] }] } });
        asked.response = Some(message("application/json", &schema.to_string()));
        session.store.insert(asked).await;
        let script = r#"const q = gql`mutation Pay { pay { id } }`;"#;
        let mut app = answered("/app.js".into(), "text/javascript", script);
        app.host = "shop.example.com".into();
        session.store.insert(app).await;

        let list = read(&session).await.endpoints;
        let paths: Vec<_> = list.iter().map(|it| &*it.path).collect();
        assert_eq!(paths, ["/graphql?key=1"; 2]);
        let suggested = graphql_address(&session).await.unwrap();
        assert_eq!(suggested, format!("{}/graphql?key=1", list[0].origin));
        drop((session, state));
        let _ = std::fs::remove_dir_all(config.data_dir);
    }

    // Each operation comes with the fragments that it uses, and many can use
    // the same long ones.
    #[tokio::test]
    async fn the_bodies_of_graphql_operations_stay_within_a_limit() {
        // Each fragment uses the next one.
        let script = |fragments: usize, operations: usize| {
            let long = "x".repeat(30_000);
            let fragment = |at| {
                format!(
                    "`fragment F{at} on T {{ a(b: \"{long}\") ...F{} }}`",
                    at + 1
                )
            };
            let operation = |at| format!("`query Q{at} {{ ...F0 }}`");
            let all = (0..fragments)
                .map(fragment)
                .chain((0..operations).map(operation));
            all.collect::<Vec<_>>().join(";")
        };
        let list = |text| list_of(vec![("/app.js".into(), "text/javascript", text)]);
        let many = list(script(16, 100)).await;
        let size = |list: &NotCalledList| serde_json::to_string(list).unwrap().len();
        assert!(size(&many) < 3 * MAX_NAMED, "{}", size(&many));
        assert!(many.partial && !many.endpoints.is_empty());
        // One that no request of its size is read of.
        let long = list(script(40, 1)).await;
        assert!(size(&long) < MAX_NAMED && long.partial);
        assert!(list("query A{\n".repeat(600)).await.partial);
        let few = list(script(1, 20)).await;
        assert!(!few.partial && few.endpoints.len() == 20);
    }
}
