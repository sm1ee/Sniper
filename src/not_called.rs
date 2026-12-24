//! Endpoints that a site's scripts, forms and API descriptions name and that no
//! request went to. Read from what was captured, when the list is opened.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use crate::{
    model::{BodyEncoding, TrafficKind, TransactionRecord},
    recon_sources::{extract_named, is_javascript_document},
    scanner::origin_is_same_site,
    scope::is_host_in_scope,
    service_map::{canonical_origin, path_group, request_kind},
    service_map_openapi::static_path,
    session::SessionContext,
};

pub const MAX_ROWS: usize = 500;
/// Bodies read for one list, the newest first.
const MAX_BYTES: usize = 64 * 1024 * 1024;
const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NotCalled {
    pub origin: String,
    /// A script names a path without its method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// As it was named, with its query; `{id}` is where the script puts a value.
    pub path: String,
    /// The request that brought what names it.
    pub named_in: Uuid,
    pub named_in_sequence: u64,
    pub named_in_url: String,
    /// The newest request to the origin, whose headers a new one can have.
    pub like: Uuid,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NotCalledList {
    pub schema_version: u32,
    pub session_id: Uuid,
    pub endpoints: Vec<NotCalled>,
    /// There are more than `MAX_ROWS`, or more to read than `MAX_BYTES`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

/// One endpoint as a text names it.
#[derive(Clone, Debug, PartialEq)]
struct Named {
    origin: String,
    method: Option<String>,
    path: String,
    /// A form and an API description give a URL in whole. The text in a script
    /// can be a part of one: `/me`, with `/api/v2` in another place.
    whole: bool,
}

impl Named {
    fn at(url: &str, method: Option<&str>, whole: bool) -> Option<Self> {
        let url = Url::parse(url).ok()?;
        let path = url.path().replace("%7B", "{").replace("%7D", "}");
        if static_path(&path) || !whole && !reads_as_a_path(&path) {
            return None;
        }
        let query = url.query().map(|query| format!("?{query}"));
        Some(Self {
            origin: url.origin().ascii_serialization(),
            method: method.map(str::to_ascii_uppercase),
            path: path + &query.unwrap_or_default(),
            whole,
        })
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

/// What a captured text names, at an origin that is `known`.
fn named_in(
    page: &Url,
    content_type: &str,
    body: &str,
    known: impl Fn(&str) -> bool,
) -> Vec<Named> {
    let mut named = if content_type.contains("json") {
        described_in(page, body, &known)
    } else {
        // A link is for the person, who sees it in the page.
        let read = extract_named(page, content_type, body).into_iter();
        read.filter_map(|found| match found.location.split(':').next() {
            Some("javascript") => Named::at(&found.url, None, false),
            Some("form") => Named::at(&found.url, Some(&found.method), true),
            _ => None,
        })
        .collect()
    };
    named.retain(|it| known(&it.origin));
    named
}

/// What an OpenAPI or a Swagger description lists.
fn described_in(page: &Url, body: &str, known: impl Fn(&str) -> bool) -> Vec<Named> {
    let Ok(described) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let text = |pointer: &str| described.pointer(pointer).and_then(|it| it.as_str());
    let address = match (text("/openapi"), text("/swagger")) {
        (Some(_), _) => text("/servers/0/url").unwrap_or("/").to_string(),
        (_, Some(_)) => {
            let host = text("/host").map(|host| format!("//{host}"));
            host.unwrap_or_default() + text("/basePath").unwrap_or("/")
        }
        _ => return Vec::new(),
    };
    let mut address = page.join(&address).unwrap_or_else(|_| page.clone());
    let mut origin = address.origin().ascii_serialization();
    if !known(&origin) {
        // Its authors' own host. The site has it where it has the description.
        origin = page.origin().ascii_serialization();
    }
    address.set_query(None);
    let base = address.path().trim_end_matches('/');
    let paths = described.get("paths").and_then(|it| it.as_object());
    let operations = paths.into_iter().flatten().flat_map(|(path, item)| {
        let methods = METHODS.iter().filter(|method| item.get(**method).is_some());
        methods.map(move |method| (path, method))
    });
    operations
        .filter_map(|(path, method)| {
            Named::at(&format!("{origin}{base}{path}"), Some(method), true)
        })
        .collect()
}

/// The paths that requests went to, with their origin and methods.
type Called = BTreeMap<(String, Vec<String>), BTreeSet<String>>;

/// Without what was called, what is only an address that called paths start
/// with, and what is there twice.
fn not_called<S>(named: Vec<(Named, S)>, called: &Called) -> Vec<(Named, S)> {
    let fits = |named: &[String], called: &[String]| {
        let mut both = named.iter().zip(called);
        both.all(|(named, called)| named.contains('{') || named == called)
    };
    let was_called = |it: &Named, parts: &[String]| {
        called.iter().any(|((origin, called), methods)| {
            if it.whole {
                let method = it.method.as_ref();
                return *origin == it.origin
                    && method.is_none_or(|method| methods.contains(method))
                    && called.len() == parts.len()
                    && fits(parts, called);
            }
            let Some(before) = called.len().checked_sub(parts.len()) else {
                return false;
            };
            // With a slash at its end it is a part from anywhere in a path.
            let within = it.path.ends_with('/') && (0..before).any(|at| fits(parts, &called[at..]));
            within || fits(parts, &called[before..]) || fits(parts, called)
        })
    };
    let mut left: BTreeMap<(String, String, Option<String>), (Named, S)> = BTreeMap::new();
    for (it, from) in named {
        let parts = it.parts();
        if was_called(&it, &parts) {
            continue;
        }
        let shape: Vec<_> = parts
            .iter()
            .map(|part| if part.contains('{') { "{}" } else { part })
            .collect();
        let key = (it.origin.clone(), shape.join("/"), it.method.clone());
        left.entry(key).or_insert((it, from));
    }
    let with_method: BTreeSet<_> = left
        .keys()
        .filter(|(.., method)| method.is_some())
        .map(|(origin, path, _)| (origin.clone(), path.clone()))
        .collect();
    left.into_iter()
        .filter(|((origin, path, method), _)| {
            method.is_some() || !with_method.contains(&(origin.clone(), path.clone()))
        })
        .map(|(_, it)| it)
        .collect()
}

/// A row of History, for what this list wants of it.
struct Row {
    origin: String,
    method: String,
    parts: Vec<String>,
    /// Whether its headers are those of a call or a page, and not of a file.
    is_file: bool,
    source: Option<Source>,
}

/// A captured script, page or API description.
struct Source {
    url: Url,
    host: String,
    sequence: u64,
    referer: Option<Url>,
    script: bool,
    size: usize,
}

impl Row {
    fn of(record: &TransactionRecord, include: &[String], exclude: &[String]) -> Option<Self> {
        if !matches!(record.kind, TrafficKind::Http)
            || matches!(record.method.as_str(), "CONNECT" | "OPTIONS")
            || !is_host_in_scope(&record.host, include, exclude)
            // The list of what was called leaves these out too.
            || record.is_a_guess()
            || record.is_the_browsers_own(include, exclude)
        {
            return None;
        }
        let origin = canonical_origin(&format!("{}://{}", record.scheme, record.host))?;
        let path = record.path.split(['?', '#']).next().unwrap_or("");
        Some(Self {
            source: Source::of(record, &origin),
            method: record.method.clone(),
            parts: parts(path),
            is_file: record.status == Some(101)
                || matches!(request_kind(record), "script" | "static"),
            origin,
        })
    }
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
        // says what it is.
        let described = content_type.contains("json") && {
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
            size: response.body_size,
            url,
        })
    }
}

/// The endpoints that no request of the session went to, on the hosts in Scope.
pub async fn read(session: &SessionContext) -> NotCalledList {
    let (include, exclude) = session.runtime.scope_lists().await;
    let ids: Vec<_> = session.store.ids().await.into_iter().map(Some).collect();
    let rows = session
        .store
        .read_without_bodies(&ids, |record| Row::of(record, &include, &exclude))
        .await;

    let mut called = Called::new();
    let mut newest: HashMap<String, (bool, Uuid)> = HashMap::new();
    let mut sources: HashMap<(String, String), (Uuid, Source)> = HashMap::new();
    for (id, row) in ids.into_iter().flatten().zip(rows) {
        let Some(row) = row else { continue };
        let like = newest
            .entry(row.origin.clone())
            .or_insert((row.is_file, id));
        if like.0 || !row.is_file {
            *like = (row.is_file, id);
        }
        if let Some(source) = row.source {
            // The newest of each, and one of a page that there are many of.
            let key = (row.origin.clone(), row.parts.join("/"));
            sources.insert(key, (id, source));
        }
        let key = (row.origin, row.parts);
        called.entry(key).or_default().insert(row.method);
    }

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
            let own = origin_is_same_site(&site, source.url.scheme(), &source.host);
            (own || !include.is_empty()).then_some((source.sequence, *id, source, page))
        })
        .collect();
    chosen.sort_by_key(|(sequence, ..)| std::cmp::Reverse(*sequence));
    let mut size = 0;
    let all = chosen.len();
    chosen.retain(|(.., source, _)| {
        size += source.size;
        size <= MAX_BYTES
    });
    let mut partial = chosen.len() < all;

    let from: HashMap<Uuid, (u64, String, Url)> = chosen
        .into_iter()
        .map(|(sequence, id, source, page)| (id, (sequence, source.url.to_string(), page)))
        .collect();
    let mut ids: Vec<_> = from.keys().copied().collect();
    ids.sort_by_key(|id| std::cmp::Reverse(from[id].0));
    let known: BTreeSet<String> = newest.keys().cloned().collect();
    let pages: HashMap<_, _> = from.iter().map(|(id, it)| (*id, it.2.clone())).collect();
    let named = session
        .store
        .visit_these(ids, Vec::new(), move |named, record| {
            let Some(response) = &record.response else {
                return;
            };
            if response.body_encoding == BodyEncoding::Base64 {
                return;
            }
            let content_type = response.content_type.as_deref().unwrap_or("");
            let content_type = content_type.to_ascii_lowercase();
            let known = |origin: &str| known.contains(origin);
            let found = named_in(
                &pages[&record.id],
                &content_type,
                &response.body_preview,
                known,
            );
            named.extend(found.into_iter().map(|it| (it, record.id)));
        })
        .await;
    let (named, unread) = named.unwrap_or_default();
    let mut left = not_called(named, &called);
    partial |= unread > 0 || left.len() > MAX_ROWS;
    left.truncate(MAX_ROWS);
    let endpoints = left.into_iter().map(|(it, id)| NotCalled {
        like: newest[&it.origin].1,
        origin: it.origin,
        method: it.method,
        path: it.path,
        named_in: id,
        named_in_sequence: from[&id].0,
        named_in_url: from[&id].1.clone(),
    });
    NotCalledList {
        schema_version: 1,
        session_id: session.id(),
        endpoints: endpoints.collect(),
        partial,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            // What was called.
            ("called", JS, r#""/api/v2/me""#, ""),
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
            let named = named_in(&page, kind, text, known).into_iter();
            let left: Vec<_> = not_called(named.map(|it| (it, ())).collect(), &paths)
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
}
