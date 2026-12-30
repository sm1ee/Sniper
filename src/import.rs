//! Files that others wrote about a target, and that a person brings into a
//! session: requests as rows of HTTP, and API definitions as endpoints that
//! nobody called. What the file is, is told by what is in it. Nothing here
//! sends anything, and nothing that a file names is opened.

mod burp;
pub(crate) mod definitions;
mod har;
mod postman;

use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use http::{header::CONTENT_ENCODING, HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::{json, Value};
use url::Url;
use uuid::Uuid;

use crate::{
    api::{begin_session_proxy_operation, resolve_session_for_optional_id},
    event_log::{count_of, EventLevel},
    model::{HeaderRecord, MessageRecord, TransactionRecord, IMPORTED_NOTE},
    not_called::{graphql_address, has_more_values, Named},
    proxy::store_record_and_scan_unconditionally,
    state::AppState,
};

/// As the archive of templates.
const MAX_FILE_BYTES: usize = crate::templates::library::MAX_ARCHIVE_BYTES;
const MAX_URL_BYTES: usize = 64 * 1024;
/// Of a definition in JSON, about: as many as one in YAML may have. One of
/// 64 MB has a million and a half.
const MAX_VALUES: usize = 2_000_000;
/// What its rows may take together, with their bodies decompressed: eight times
/// the largest file, which text in gzip seldom comes to.
const MAX_ROW_BYTES: usize = if cfg!(test) { 16 << 20 } else { 512 << 20 };

/// What a file holds.
#[derive(Debug)]
enum File {
    Requests(Requests),
    /// Those of an API definition, how many are not in it whole, and how many
    /// are left out because one of the same method and path is there.
    Endpoints(Vec<Named>, usize, usize),
    /// A definition that does not say at which host its API is. A schema of
    /// GraphQL never does, and wants the whole address.
    NoHost {
        is_schema: bool,
    },
}

#[derive(Debug, Default)]
struct Requests {
    records: Vec<TransactionRecord>,
    /// Entries that are no request that can be read.
    unread: usize,
    /// About, in bytes.
    size: usize,
}

impl Requests {
    /// Takes one more entry of a file, or counts one that cannot be read. False
    /// when the file is too large to go on.
    fn add(&mut self, entry: Option<TransactionRecord>) -> bool {
        let Some(record) = entry else {
            self.unread += 1;
            return true;
        };
        let answer = record.response.as_ref();
        let bodies =
            record.request.body_preview.len() + answer.map_or(0, |it| it.body_preview.len());
        // A row without bodies takes some room too.
        self.size += 2_048 + bodies;
        self.records.push(record);
        self.size <= MAX_ROW_BYTES
    }
}

/// One entry of a file, before it is a row.
struct Entry<'a> {
    at: Option<DateTime<Utc>>,
    duration_ms: u64,
    url: &'a str,
    method: String,
    /// The target as it was sent, where the file has it beside the URL.
    path: Option<String>,
    http_version: Option<String>,
    request: MessageRecord,
    response: Option<(u16, Option<String>, MessageRecord)>,
    comment: String,
}

impl Entry<'_> {
    /// `None` for what no row can stand for.
    fn record(self) -> Option<TransactionRecord> {
        let (scheme, host, path) = target_of(self.url)?;
        let path = self.path.unwrap_or(path);
        let is_token = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
        if self.method.is_empty()
            || self.method.len() > 64
            || !self.method.bytes().all(is_token)
            || path.len() > MAX_URL_BYTES
            || path.chars().any(char::is_control)
        {
            return None;
        }
        let mut request = self.request;
        // A file can leave it out. HTTP/1.1 cannot, and Replay sends what is here.
        let is_later = matches!(self.http_version.as_deref(), Some("HTTP/2" | "HTTP/3"));
        if !is_later && request.header_value("host").is_none() {
            let (name, value) = ("Host".into(), host.clone());
            request.headers.insert(0, HeaderRecord { name, value });
        }
        let (status, response_http_version, response) = match self.response {
            Some((status, version, response)) => (Some(status), version, Some(response)),
            None => (None, None, None),
        };
        let mut record = TransactionRecord::http(
            self.at.unwrap_or_else(Utc::now),
            self.method,
            scheme,
            host,
            path,
            status,
            self.duration_ms,
            request,
            response,
            vec![IMPORTED_NOTE.to_string()],
            None,
            None,
        );
        record.http_version = self.http_version;
        record.response_http_version = response_http_version;
        let comment = self.comment.trim();
        record.user_note = (!comment.is_empty()).then(|| comment.chars().take(8_000).collect());
        Some(record)
    }
}

/// The scheme, the host as a row has it, and the path as the URL spells it:
/// parsing alone would take a `/../` away that was sent.
fn target_of(url: &str) -> Option<(String, String, String)> {
    if url.len() > MAX_URL_BYTES {
        return None;
    }
    let parsed = Url::parse(url).ok()?;
    let scheme = match parsed.scheme() {
        "http" | "ws" => "http",
        "https" | "wss" => "https",
        _ => return None,
    };
    let mut host = parsed.host_str()?.to_string();
    if let Some(port) = parsed.port() {
        host = format!("{host}:{port}");
    }
    let rest = url.trim().split_once("://")?.1;
    let rest = &rest[rest.find(['/', '?', '#']).unwrap_or(rest.len())..];
    let path = rest.split('#').next().unwrap_or_default();
    let slash = if path.starts_with('/') { "" } else { "/" };
    Some((scheme.into(), host, format!("{slash}{path}")))
}

/// A message as a capture would have recorded it, but with the names of its
/// headers as the file has them. `opened` is of a file that holds a body after
/// it was decompressed, while the header that says so still stands there.
fn message(
    headers: Vec<HeaderRecord>,
    body: &[u8],
    max_preview: usize,
    opened: bool,
) -> MessageRecord {
    let mut map = HeaderMap::new();
    for header in &headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(header.name.as_bytes()),
            HeaderValue::from_bytes(header.value.as_bytes()),
        ) {
            map.append(name, value);
        }
    }
    let mut message = MessageRecord::from_headers_and_body(&map, body, max_preview);
    let packed = map.remove(CONTENT_ENCODING);
    if opened && !message.content_decoded && !body.is_empty() && packed.is_some() {
        message = MessageRecord::from_headers_and_body(&map, body, max_preview);
        message.content_decoded = true;
        message.decoded_body_size = Some(body.len());
    }
    message.headers = headers;
    message
}

/// The version as a captured row names it.
fn http_version(text: &str) -> Option<String> {
    let text = text.trim().to_ascii_lowercase();
    let version = match text.strip_prefix("http/").unwrap_or(&text) {
        "1.0" => "HTTP/1.0",
        "1.1" => "HTTP/1.1",
        "2" | "2.0" | "h2" => "HTTP/2",
        "3" | "3.0" | "h3" => "HTTP/3",
        _ => return None,
    };
    Some(version.to_string())
}

/// `base` is the address of an API whose definition names no host.
fn read(file: &[u8], max_preview: usize, base: Option<&Url>) -> Result<File, String> {
    let file = file.strip_prefix(b"\xef\xbb\xbf").unwrap_or(file);
    let mut requests = if file.trim_ascii_start().starts_with(b"<") {
        burp::read(file, max_preview).ok_or("This XML is not what Burp saves with Save items.")?
    } else if let Some(requests) = har::read(file, max_preview).map_err(damaged)? {
        requests
    } else {
        let value = value_of(file)?;
        if let Some(definition) = definitions::read(&value, base) {
            return match definition {
                File::Endpoints(all, unread, _) if all.is_empty() => {
                    Err(none_of(unread, "endpoint"))
                }
                definition => Ok(definition),
            };
        }
        return Err(
            "This is no HAR file, Burp XML, API definition, GraphQL schema or Postman collection."
                .into(),
        );
    };
    if requests.size > MAX_ROW_BYTES {
        return Err(format!(
            "This file is too large: its requests take more than {} MiB when they are decompressed.",
            MAX_ROW_BYTES >> 20
        ));
    }
    if requests.records.is_empty() {
        return Err(none_of(requests.unread, "request"));
    }
    // Rows are numbered as they come in.
    requests.records.sort_by_key(|record| record.started_at);
    Ok(File::Requests(requests))
}

/// The requests of a file, for the test of what writes one.
#[cfg(test)]
pub(crate) fn requests_in(file: &[u8]) -> Vec<TransactionRecord> {
    match read(file, 1 << 20, None) {
        Ok(File::Requests(all)) if all.unread == 0 => all.records,
        other => panic!("{other:?}"),
    }
}

fn none_of(unread: usize, what: &str) -> String {
    match unread {
        0 => format!("There are no {what}s in this file."),
        unread => format!("None of the {} could be read.", count_of(unread, what)),
    }
}

fn damaged(error: serde_json::Error) -> String {
    format!("The JSON of this file is damaged: {error}.")
}

/// The JSON or the YAML of a file.
fn value_of(file: &[u8]) -> Result<Value, String> {
    if let Some(b'{' | b'[') = file.trim_ascii_start().first() {
        if has_more_values(file, MAX_VALUES) {
            return Err("This file is too large: it has more than 2 million values.".into());
        }
        return serde_json::from_slice(file).map_err(damaged);
    }
    let text = std::str::from_utf8(file).map_err(|_| "This file is not text.")?;
    // A description of a large API has a million of them. How deep they stand
    // in each other, and what an alias can stand for, stay limited.
    // `no` and `y` are the names of parameters, not flags.
    let options = serde_saphyr::options! {
        with_snippet: false,
        strict_booleans: true,
        budget: serde_saphyr::budget! { max_nodes: 4_000_000, max_events: 16_000_000 },
    };
    serde_saphyr::from_str_with_options(text, options).map_err(|error| {
        let error = error.to_string();
        let error: String = error
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(200)
            .collect();
        format!("This file is neither XML, JSON nor YAML: {error}.")
    })
}

/// The address that a person gives for an API: a host, or a URL.
fn base_address(text: &str) -> Option<Url> {
    let scheme = if text.contains("://") { "" } else { "https://" };
    let mut url = Url::parse(&format!("{scheme}{}", text.trim())).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return None;
    }
    let query = crate::not_called::query_of_graphql(url.query().unwrap_or_default());
    url.set_query(Some(&*query).filter(|it| !it.is_empty()));
    url.set_fragment(None);
    Some(url)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportQuery {
    session_id: Option<Uuid>,
    #[serde(default)]
    expected_active_session_id: Option<Uuid>,
    /// Of the file, for the Logger and the list of definitions.
    #[serde(default)]
    name: String,
    /// The address of an API whose definition names no host.
    #[serde(default)]
    base: String,
    /// Says what would come in, and takes nothing.
    #[serde(default)]
    dry_run: bool,
}

/// The body is the file.
pub async fn import(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ImportQuery>,
    body: Bytes,
) -> Response {
    let refuse = |why: String| (StatusCode::BAD_REQUEST, why).into_response();
    if body.is_empty() {
        return refuse("This file is empty.".into());
    }
    if body.len() > MAX_FILE_BYTES {
        return refuse("Send one file of at most 64 MiB.".into());
    }
    // Named before the wait for the file, during which another can become active.
    let session = query.session_id.or(query.expected_active_session_id);
    let session = match resolve_session_for_optional_id(&state, session).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let base = base_address(&query.base);
    if base.is_none() && !query.base.is_empty() {
        return refuse("The base address must be one like https://example.com/api.".into());
    }
    let max_preview = state.config.body_preview_bytes;
    let read = move || read(&body, max_preview, base.as_ref());
    let file = match tokio::task::spawn_blocking(read).await {
        Ok(Ok(file)) => file,
        Ok(Err(why)) => return refuse(why),
        Err(_) => return refuse("This file could not be read.".into()),
    };
    let (what, count, unread, repeated) = match &file {
        File::Requests(all) => ("request", all.records.len(), all.unread, 0),
        File::Endpoints(all, unread, repeated) => ("endpoint", all.len(), *unread, *repeated),
        File::NoHost { is_schema } => {
            // Only a host that stands there alone is surely the one that is meant.
            let (scope, _) = session.runtime.scope_lists().await;
            let host = scope
                .first()
                .filter(|it| scope.len() == 1 && !it.contains('*'));
            let path = if *is_schema { "/graphql" } else { "" };
            let mut suggested = host.map(|host| format!("https://{host}{path}"));
            if *is_schema {
                suggested = graphql_address(&session).await.or(suggested);
            }
            return Json(json!({
                "session_id": session.id(), "kind": "endpoints", "needs_base": true,
                "suggested_base": suggested, "is_schema": is_schema,
            }))
            .into_response();
        }
    };
    let mut answer = json!({
        "session_id": session.id(), "kind": format!("{what}s"), "count": count, "unread": unread,
        "repeated": repeated, "dry_run": query.dry_run,
    });
    if query.dry_run {
        return Json(answer).into_response();
    }
    // In a task of its own: a file must not come in by half when the window
    // that sent it is closed.
    let work = tokio::spawn(async move {
        let expected = query.expected_active_session_id;
        let _busy = begin_session_proxy_operation(&state, &session, expected, None).await?;
        let name = file_name(&query.name);
        let screen = match file {
            File::Requests(requests) => {
                for record in requests.records {
                    // The one that is on top of the list, for a window to go to.
                    answer["last_id"] = json!(record.id);
                    store_record_and_scan_unconditionally(&state, &session, record).await;
                }
                "history"
            }
            File::Endpoints(endpoints, ..) => {
                let new = definitions::Definition {
                    id: Uuid::new_v4(),
                    name: name.clone().unwrap_or_else(|| "API definition".into()),
                    imported_at: Utc::now(),
                    endpoints,
                };
                answer["definition"] = json!(new.id);
                definitions::add(&session, new).await.map_err(not_saved)?;
                "map"
            }
            File::NoHost { .. } => return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        };
        let mut message = count_of(count, what);
        if unread > 0 {
            message = format!("{message}, {unread} could not be read");
        }
        if repeated > 0 {
            message = format!("{message}, {repeated} more at an address listed already");
        }
        if let Some(name) = name {
            message = format!("{name}: {message}");
        }
        let level = EventLevel::Info;
        let log = &session.event_log;
        log.push_about(level, "capture", "File imported", message, screen)
            .await;
        session.schedule_state_persist();
        Ok(Json(answer).into_response())
    });
    match work.await {
        Ok(Ok(response)) | Ok(Err(response)) => response,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn not_saved(error: anyhow::Error) -> Response {
    tracing::warn!(?error, "failed to keep the API definitions of a session");
    let why = "The API definitions of this session could not be saved.";
    (StatusCode::INTERNAL_SERVER_ERROR, why).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveQuery {
    session_id: Option<Uuid>,
    #[serde(default)]
    expected_active_session_id: Option<Uuid>,
}

/// Takes an API definition away again. What was sent to its endpoints stays.
pub async fn remove(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Query(query): Query<RemoveQuery>,
) -> Response {
    let session = query.session_id.or(query.expected_active_session_id);
    let session = match resolve_session_for_optional_id(&state, session).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    match definitions::remove(&session, id).await {
        Ok(true) => Json(json!({ "session_id": session.id(), "removed": id })).into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, "This API definition is gone.").into_response(),
        Err(error) => not_saved(error),
    }
}

/// The last part of a name that a client gave, as one line.
fn file_name(name: &str) -> Option<String> {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = name.chars().filter(|c| !c.is_control()).take(120).collect();
    (!name.trim().is_empty()).then(|| name.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::AppConfig, model::BodyEncoding, store::ListFilters};

    #[test]
    fn a_url_of_a_file_is_the_target_that_was_sent() {
        let target =
            |url| target_of(url).map(|(scheme, host, path)| format!("{scheme} {host} {path}"));
        for (url, expected) in [
            (
                "https://example.com/a/../b?x=%2F#top",
                "https example.com /a/../b?x=%2F",
            ),
            ("https://EXAMPLE.com:443", "https example.com /"),
            ("http://example.com:8080?q=1", "http example.com:8080 /?q=1"),
            ("wss://example.com/live", "https example.com /live"),
            ("http://[::1]:81/", "http [::1]:81 /"),
        ] {
            assert_eq!(target(url).as_deref(), Some(expected), "{url}");
        }
        for url in [
            "data:text/plain,hi",
            "blob:https://example.com/1",
            "/only/a/path",
            "file:///etc/passwd",
        ] {
            assert_eq!(target(url), None, "{url}");
        }
    }

    #[tokio::test]
    async fn an_empty_file_is_told_as_one() {
        let state = Arc::new(AppState::new(config()).unwrap());
        let query = || ImportQuery {
            session_id: None,
            expected_active_session_id: None,
            name: String::new(),
            base: String::new(),
            dry_run: true,
        };
        let send = |body| import(State(state.clone()), Query(query()), body);
        let said = |why: &str| (StatusCode::BAD_REQUEST, Value::from(why));
        let told = answer_of(send(Bytes::new()).await).await;
        assert_eq!(told, said("This file is empty."));
        let large = Bytes::from(vec![b' '; MAX_FILE_BYTES + 1]);
        let told = answer_of(send(large).await).await;
        assert_eq!(told, said("Send one file of at most 64 MiB."));
        let _ = std::fs::remove_dir_all(&state.config.data_dir);
    }

    // `y` is the row of a map tile, and `NO` is Norway.
    #[test]
    fn yes_no_on_and_off_are_words_in_yaml() {
        let words = "[y, Y, n, N, yes, Yes, YES, no, No, NO, on, On, ON, off, Off, OFF]";
        let read = value_of(format!("a: {words}").as_bytes()).unwrap();
        let read: Vec<_> = read["a"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::as_str)
            .collect();
        let asked: Vec<_> = words
            .trim_matches(['[', ']'])
            .split(", ")
            .map(Some)
            .collect();
        assert_eq!(read, asked);
        let read =
            value_of(b"a: [true, True, TRUE, false, False, FALSE, null, Null, NULL, ~]").unwrap();
        let (t, f, n) = (json!(true), json!(false), Value::Null);
        let asked = [&t, &t, &t, &f, &f, &f, &n, &n, &n, &n];
        assert!(read["a"].as_array().unwrap().iter().eq(asked));
    }

    #[test]
    fn a_bad_file_gets_one_sentence() {
        for (file, why) in [
            (
                "{\"log\":{\"entries\":[]}}",
                "There are no requests in this file.",
            ),
            (
                "{\"a\":1}",
                "This is no HAR file, Burp XML, API definition, GraphQL schema or Postman collection.",
            ),
            (
                "Some notes.",
                "This is no HAR file, Burp XML, API definition, GraphQL schema or Postman collection.",
            ),
            ("\u{1}\0", "This file is neither XML, JSON nor YAML: "),
            (
                "{\"openapi\":\"3.0.0\",\"paths\":{}}",
                "There are no endpoints in this file.",
            ),
            (
                "{\"log\":{\"entries\":[]}} and more",
                "The JSON of this file is damaged: trailing characters",
            ),
            (
                "{\"log\":{\"entries\":[{}",
                "The JSON of this file is damaged: EOF while parsing",
            ),
            (
                "<html></html>",
                "This XML is not what Burp saves with Save items.",
            ),
            (
                "{\"log\":{\"entries\":[{}, 4]}}",
                "None of the 2 requests could be read.",
            ),
        ] {
            let said = read(file.as_bytes(), 4096, None).unwrap_err();
            assert!(said.starts_with(why) && said.ends_with('.'), "{said}");
            assert!(!said.contains('\n'), "{said}");
        }
        for deep in [
            "{\"a\":".repeat(100_000),
            "[".repeat(100_000),
            "- ".repeat(100_000),
        ] {
            assert!(read(deep.as_bytes(), 4096, None).is_err());
        }
        // Each line stands for ten of the one before.
        let mut bomb = "a0: &a0 [x, x, x, x, x, x, x, x, x, x]\n".to_string();
        for at in 1..12 {
            let before = vec![format!("*a{}", at - 1); 10].join(", ");
            bomb += &format!("a{at}: &a{at} [{before}]\n");
        }
        assert!(read(bomb.as_bytes(), 4096, None).is_err());
    }

    // Seven bytes of JSON can take six hundred in memory. A definition is read
    // whole, and a HAR has as many values as its person browsed.
    #[test]
    fn a_definition_of_too_many_values_is_refused_and_a_har_is_not() {
        let many = |one: &str| vec![one; 2_100_000].join(",");
        for file in [
            format!("{{\"openapi\":\"3.0.0\",\"x\":[{}]}}", many("0")),
            format!("{{\"info\":{{}},\"item\":[{}]}}", many("0")),
        ] {
            let said = read(file.as_bytes(), 4096, None).unwrap_err();
            assert_eq!(
                said,
                "This file is too large: it has more than 2 million values."
            );
        }
        // What stands in a text is no value.
        let text = many("[");
        let file = format!("{{\"openapi\":\"3.0.0\",\"x\":\"\\\"{text}\"}}");
        let said = read(file.as_bytes(), 4096, None).unwrap_err();
        assert_eq!(said, "There are no endpoints in this file.");
        let one = r#"{"request":{"method":"GET","url":"https://example.com/"}}"#;
        let file = format!("{{\"log\":{{\"entries\":[{},{one}]}}}}", many("0"));
        let Ok(File::Requests(all)) = read(file.as_bytes(), 4096, None) else {
            panic!("it is a HAR file");
        };
        assert_eq!((all.records.len(), all.unread), (1, 2_100_000));
    }

    // 10 MB of zeros are 10 KB in gzip, and a file can have thousands of them.
    #[test]
    fn a_file_whose_bodies_are_large_when_decompressed_is_refused() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let mut packed = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        std::io::Write::write_all(&mut packed, &vec![0; 1 << 20]).unwrap();
        let packed = packed.finish().unwrap();
        let har = |count: usize| {
            let entry = json!({
                "request": { "method": "GET", "url": "https://example.com/" },
                "response": {
                    "status": 200,
                    "headers": [{ "name": "Content-Encoding", "value": "gzip" }],
                    "content": { "text": STANDARD.encode(&packed), "encoding": "base64" },
                },
            });
            json!({ "log": { "entries": vec![entry; count] } }).to_string()
        };
        let burp = |count: usize| {
            let answer = [
                b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n\r\n",
                &packed[..],
            ];
            let item = format!(
                "<item><time></time><url>https://example.com/</url><request>GET / HTTP/1.1\r\n\r\n\
                 </request><response base64=\"true\">{}</response><comment></comment></item>",
                STANDARD.encode(answer.concat())
            );
            format!("<items>{}</items>", item.repeat(count))
        };
        for file in [har(20), burp(20)] {
            assert!(file.len() < 60_000);
            let said = read(file.as_bytes(), 10 << 20, None)
                .map(|_| "it is read")
                .unwrap_err();
            assert!(said.starts_with("This file is too large: "), "{said}");
        }
        for file in [har(5), burp(5)] {
            let Ok(File::Requests(all)) = read(file.as_bytes(), 10 << 20, None) else {
                panic!("it is not read");
            };
            assert_eq!((all.records.len(), all.unread), (5, 0));
        }
    }

    fn config() -> AppConfig {
        AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: std::env::temp_dir().join(format!("sniper-import-{}", Uuid::new_v4())),
        }
    }

    async fn answer_of(response: Response) -> (StatusCode, Value) {
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1 << 20).await;
        let body = body.unwrap();
        let text = || json!(String::from_utf8_lossy(&body));
        (
            status,
            serde_json::from_slice(&body).unwrap_or_else(|_| text()),
        )
    }

    // The schema says nothing of its address. Another one of the same GraphQL is
    // what the server has now, whatever its file is called.
    #[tokio::test]
    async fn an_imported_schema_takes_the_place_of_the_older_one_of_its_graphql() {
        let config = config();
        let state = Arc::new(AppState::new(config.clone()).unwrap());
        let session = state.session().await;
        let send = |name: &str, file: &Value, base: &str| {
            let query = ImportQuery {
                session_id: Some(session.id()),
                expected_active_session_id: None,
                name: name.into(),
                base: base.into(),
                dry_run: false,
            };
            let response = import(State(state.clone()), Query(query), file.to_string().into());
            async move { answer_of(response.await).await }
        };
        let shop = crate::not_called::schema::tests::shop();
        let (_, asks) = send("shop.json", &shop, "").await;
        assert_eq!(
            (&asks["needs_base"], &asks["is_schema"]),
            (&json!(true), &json!(true))
        );
        assert_eq!(asks["suggested_base"], Value::Null);
        let asked = crate::store::tests::graphql_request("query Me { me }");
        session.store.insert(asked).await;
        let (_, asks) = send("shop.json", &shop, "").await;
        let at = "https://shop.example.com/graphql";
        assert_eq!(asks["suggested_base"], at);

        let (_, answer) = send("shop.json", &shop, at).await;
        assert_eq!(
            (&answer["count"], &answer["unread"]),
            (&json!(5), &json!(1))
        );
        send("shop.json", &shop, "https://shop.example.com/admin/graphql").await;
        let api = json!({ "openapi": "3.0.0", "paths": { "/a": { "get": {} } } });
        send("shop.json", &api, "https://shop.example.com").await;
        let newer = json!({ "__schema": { "types": [
            { "name": "Query", "fields": [{ "name": "news" }, { "name": "me" }] },
        ] } });
        send("newer.json", &newer, at).await;
        let list = crate::not_called::read(&session).await;
        let names: Vec<_> = list
            .definitions
            .iter()
            .map(|it| (&*it.name, it.endpoints))
            .collect();
        assert_eq!(
            names,
            [("shop.json", 5), ("shop.json", 1), ("newer.json", 2)]
        );
        let here = list.endpoints.iter().filter(|it| it.path == "/graphql");
        let here: Vec<_> = here.map(|it| it.operation.as_deref().unwrap()).collect();
        assert_eq!(here, ["query news"]);
        let at = "https://shop.example.com/index.php?graphql";
        send("shop.json", &shop, at).await;
        let list = crate::not_called::read(&session).await.endpoints;
        assert!(list.iter().any(|it| it.path == "/index.php?graphql"));
        // One that was given a wrong address first is put right by the next, and
        // what somebody asked for there is no part of an address.
        let at = "https://shop.example.com/index.php?tenant=7&query=%7Bme%7D&operationName=Me";
        send("shop.json", &shop, at).await;
        let list = crate::not_called::read(&session).await;
        let there = list.endpoints.iter().map(|it| &*it.path);
        let there: std::collections::BTreeSet<_> =
            there.filter(|it| it.starts_with("/index")).collect();
        assert_eq!(
            there.into_iter().collect::<Vec<_>>(),
            ["/index.php?tenant=7"]
        );
        assert_eq!(list.definitions.len(), 4);
        drop((session, state));
        let _ = std::fs::remove_dir_all(config.data_dir);
    }

    // Not called is where they are read, and it has to have them after a
    // restart, on a host that no request went to and that Scope does not name.
    #[tokio::test]
    async fn an_imported_definition_lists_what_nobody_called_until_it_is_taken_away() {
        let config = config();
        let state = Arc::new(AppState::new(config.clone()).unwrap());
        let session = state.session().await;
        let id = session.id();
        let send = |name: &str, file: &str, base: &str| {
            let query = ImportQuery {
                session_id: Some(id),
                expected_active_session_id: None,
                name: name.into(),
                base: base.into(),
                dry_run: false,
            };
            let file = file.to_string().into();
            let response = import(State(state.clone()), Query(query), file);
            async move { answer_of(response.await).await }
        };
        let rows = |list: &crate::not_called::NotCalledList| {
            let rows = list.endpoints.iter().map(|it| {
                let method = it.method.as_deref().unwrap_or("-");
                format!("{method} {}{} in {}", it.origin, it.path, it.named_in_url)
            });
            rows.collect::<Vec<_>>()
        };

        let file = "openapi: 3.1.0\npaths:\n  /orders/{id}:\n    get: {responses: {200: {}}}\n    delete: {}\n";
        let (status, asks) = send("shop.yaml", file, "").await;
        assert_eq!(
            (status, &asks["needs_base"]),
            (StatusCode::OK, &json!(true))
        );
        assert_eq!(asks["suggested_base"], Value::Null);
        assert!(!session.storage_dir().join("definitions.json").exists());
        let scope = ["shop.example.com".to_string()];
        let scope = crate::runtime::RuntimeSettingsUpdate {
            scope_patterns: Some(scope.to_vec()),
            ..Default::default()
        };
        session.runtime.update(scope).await.unwrap();
        let (_, asks) = send("shop.yaml", file, "").await;
        assert_eq!(asks["suggested_base"], "https://shop.example.com");
        assert_eq!(
            send("shop.yaml", file, "ftp://x").await.0,
            StatusCode::BAD_REQUEST
        );

        let (_, answer) = send("shop.yaml", file, "api.example.com/v1").await;
        assert_eq!(
            (&answer["kind"], &answer["count"]),
            (&json!("endpoints"), &json!(2))
        );
        let message = &session.event_log.list(None).await[0].message;
        assert_eq!(message, "shop.yaml: 2 endpoints");
        // Again, as when the file was made anew: it is there once.
        let (_, answer) = send("shop.yaml", file, "api.example.com/v1").await;
        let list = crate::not_called::read(&session).await;
        assert_eq!(
            rows(&list),
            [
                "DELETE https://api.example.com/v1/orders/{id} in shop.yaml",
                "GET https://api.example.com/v1/orders/{id} in shop.yaml",
            ]
        );
        assert_eq!(list.definitions.len(), 1);
        assert_eq!(json!(list.endpoints[0].definition), answer["definition"]);
        assert_eq!(list.endpoints[0].like, None);

        // One of them is called, on the host that is out of Scope.
        let har = json!({ "log": { "entries": [{ "request": {
            "method": "GET", "url": "https://api.example.com/v1/orders/7", "headers": [],
        } }] } });
        assert_eq!(send("a.har", &har.to_string(), "").await.0, StatusCode::OK);
        let list = crate::not_called::read(&session).await;
        assert_eq!(rows(&list).len(), 1);
        assert!(
            list.endpoints[0].like.is_some(),
            "whose headers it can have"
        );

        drop(session);
        state.session().await.persist_state_only().await.unwrap();
        drop(state);
        let state = Arc::new(AppState::new(config.clone()).unwrap());
        let session = state.session().await;
        let list = crate::not_called::read(&session).await;
        assert_eq!(rows(&list).len(), 1, "after a restart");
        let take = |definition| {
            let query = RemoveQuery {
                session_id: Some(id),
                expected_active_session_id: None,
            };
            remove(State(state.clone()), Path(definition), Query(query))
        };
        let definition = list.definitions[0].id;
        assert_eq!(take(definition).await.status(), StatusCode::OK);
        assert_eq!(take(definition).await.status(), StatusCode::NOT_FOUND);
        let list = crate::not_called::read(&session).await;
        assert!(list.endpoints.is_empty() && list.definitions.is_empty());

        // A file that is damaged is no reason for a list that does not open.
        let path = session.storage_dir().join("definitions.json");
        std::fs::write(&path, "[{").unwrap();
        assert!(crate::not_called::read(&session)
            .await
            .definitions
            .is_empty());
        assert!(!path.exists(), "it is set aside, not written over");
        drop((session, state));
        let _ = std::fs::remove_dir_all(config.data_dir);
    }

    // Both can name GraphQL: the file its endpoint, and a script an operation.
    #[tokio::test]
    async fn an_imported_graphql_endpoint_stands_beside_the_operations_of_a_script() {
        let config = config();
        let state = Arc::new(AppState::new(config.clone()).unwrap());
        let session = state.session().await;
        let scope = crate::runtime::RuntimeSettingsUpdate {
            scope_patterns: Some(vec!["shop.example.com".to_string()]),
            ..Default::default()
        };
        session.runtime.update(scope).await.unwrap();
        let asks = |name: &str, host: &str| {
            json!({ "name": name, "request": {
                "method": "POST", "url": format!("https://{host}/graphql"),
                "body": { "mode": "graphql", "graphql": { "query": "query Me { me }" } },
            } })
        };
        let collection = json!({
            "info": {
                "name": "Shop",
                "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json",
            },
            "item": [asks("Shop", "shop.example.com"), asks("API", "api.example.com")],
        });
        let query = ImportQuery {
            session_id: Some(session.id()),
            expected_active_session_id: None,
            name: "shop.json".into(),
            base: String::new(),
            dry_run: false,
        };
        let sent = import(
            State(state.clone()),
            Query(query),
            collection.to_string().into(),
        );
        assert_eq!(answer_of(sent.await).await.0, StatusCode::OK);

        let mut script = crate::store::tests::graphql_request("");
        script.method = "GET".into();
        script.path = "/app.js".into();
        let kind = HeaderMap::from_iter([(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("text/javascript"),
        )]);
        let text = b"a=`mutation ImpersonateUser { act }`";
        script.request = MessageRecord::from_headers_and_body(&HeaderMap::new(), b"", 0);
        script.response = Some(MessageRecord::from_headers_and_body(&kind, text, 4096));
        session.store.insert(script).await;
        let rows = || async {
            let list = crate::not_called::read(&session).await;
            let row = |it: crate::not_called::NotCalled| {
                let body: Value = serde_json::from_str(&it.request.unwrap().body).unwrap();
                let query = body["query"].as_str().unwrap().to_string();
                format!("{}{} in {}: {query}", it.origin, it.path, it.named_in_url)
            };
            list.endpoints.into_iter().map(row).collect::<Vec<_>>()
        };
        let shop = "https://shop.example.com/graphql in shop.json: query Me { me }";
        let api = "https://api.example.com/graphql in shop.json: query Me { me }";
        assert_eq!(rows().await, [api, shop]);

        // An answer from out of Scope says nothing of where the script asks.
        let mut called = crate::store::tests::graphql_request("query Me { me }");
        called.host = "api.example.com".into();
        session.store.insert(called).await;
        assert_eq!(rows().await, [shop]);
        let called = crate::store::tests::graphql_request("query Me { me }");
        session.store.insert(called).await;
        let named = "https://shop.example.com/graphql in https://shop.example.com/app.js: \
                     mutation ImpersonateUser { act }";
        assert_eq!(rows().await, [named]);
        drop(session);
        drop(state);
        let _ = std::fs::remove_dir_all(config.data_dir);
    }

    // Only the first of a file stayed, and one request to the address, whatever
    // it asked for, took that away as well.
    #[tokio::test]
    async fn each_graphql_operation_of_a_file_is_an_endpoint() {
        let config = config();
        let state = Arc::new(AppState::new(config.clone()).unwrap());
        let session = state.session().await;
        let scope = crate::runtime::RuntimeSettingsUpdate {
            scope_patterns: Some(vec!["shop.example.com".to_string()]),
            ..Default::default()
        };
        session.runtime.update(scope).await.unwrap();
        let asks = |host: &str, body: Value| {
            let url = format!("https://{host}/graphql");
            json!({ "request": { "method": "POST", "url": url, "body": body } })
        };
        let graphql = |query: &str| json!({ "mode": "graphql", "graphql": { "query": query, "variables": "{\"id\": {{id}}}" } });
        let raw = json!({ "query": "mutation DeleteUser { gone }" }).to_string();
        let order = |body: &str| {
            json!({ "request": { "method": "POST", "url": "https://shop.example.com/orders",
                "body": { "mode": "raw", "raw": body } } })
        };
        let collection = json!({ "info": { "name": "Shop" }, "item": [
            asks("shop.example.com", graphql("query GetOrder($id: ID!) { order(id: $id) { id } }")),
            asks("shop.example.com", graphql("query Me { me }")),
            asks("shop.example.com", json!({ "mode": "raw", "raw": raw })),
            asks("api.example.com", graphql("query Me { me }")),
            asks("api.example.com", graphql("query Me { me { id } }")),
            order("{}"),
            order("{\"gift\":true}"),
        ] });
        let query = ImportQuery {
            session_id: Some(session.id()),
            expected_active_session_id: None,
            name: "shop.json".into(),
            base: String::new(),
            dry_run: false,
        };
        let sent = import(
            State(state.clone()),
            Query(query),
            collection.to_string().into(),
        );
        let answer = answer_of(sent.await).await.1;
        let counts = [&answer["count"], &answer["unread"], &answer["repeated"]];
        assert_eq!(counts, [5, 0, 2], "{answer}");
        assert_eq!(
            session.event_log.list(None).await[0].message,
            "shop.json: 5 endpoints, 2 more at an address listed already"
        );

        let rows = || async {
            let list = crate::not_called::read(&session).await;
            let row = |it: crate::not_called::NotCalled| {
                let host = it.origin.trim_start_matches("https://");
                format!("{host}{} {}", it.path, it.operation.unwrap_or_default())
            };
            list.endpoints.into_iter().map(row).collect::<Vec<_>>()
        };
        let api = "api.example.com/graphql query Me";
        let own = [
            "shop.example.com/graphql mutation DeleteUser",
            "shop.example.com/graphql query GetOrder",
            "shop.example.com/graphql query Me",
            "shop.example.com/orders ",
        ];
        assert_eq!(rows().await, [&[api], &own[..]].concat());
        // One that is not in the file takes none away, and `Me` its own.
        let called = crate::store::tests::graphql_request("query Other { me }");
        session.store.insert(called).await;
        assert_eq!(rows().await, [&[api], &own[..]].concat());
        let called = crate::store::tests::graphql_request("query Me { me }");
        session.store.insert(called).await;
        assert_eq!(rows().await, [api, own[0], own[1], own[3]]);
        let mut called = crate::store::tests::graphql_request("query Me { me }");
        called.host = "api.example.com".into();
        session.store.insert(called).await;
        assert_eq!(rows().await, [own[0], own[1], own[3]]);

        // A script that has the text of one too adds no second row.
        let mut script = crate::store::tests::graphql_request("");
        (script.method, script.path) = ("GET".into(), "/app.js".into());
        let kind = HeaderMap::from_iter([(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("text/javascript"),
        )]);
        let text = b"a=`mutation DeleteUser { gone }`";
        script.request = MessageRecord::from_headers_and_body(&HeaderMap::new(), b"", 0);
        script.response = Some(MessageRecord::from_headers_and_body(&kind, text, 4096));
        session.store.insert(script).await;
        assert_eq!(rows().await, [own[0], own[1], own[3]]);
        drop((session, state));
        let _ = std::fs::remove_dir_all(config.data_dir);
    }

    // It must behave as a captured one in every screen, and it is one that
    // Sniper did not send.
    #[tokio::test]
    async fn an_imported_request_is_a_row_as_a_captured_one() {
        let config = config();
        let state = Arc::new(AppState::new(config.clone()).unwrap());
        let session = state.session().await;
        let entry = |time: &str, path: &str| {
            json!({
                "startedDateTime": time, "time": 12.6,
                "request": { "method": "GET", "url": format!("https://example.com{path}"),
                             "httpVersion": "HTTP/1.1", "headers": [], "cookies": [] },
                "response": { "status": 200, "httpVersion": "HTTP/1.1",
                              "headers": [{ "name": "Content-Type", "value": "application/json" }],
                              "content": { "size": 2, "mimeType": "application/json", "text": "{}" } }
            })
        };
        let file = json!({ "log": { "version": "1.2", "entries": [
            entry("2026-12-24T10:00:02.000Z", "/second"),
            entry("2026-12-24T19:00:01.500+09:00", "/first"),
            { "request": { "url": "https://example.com/" } },
        ] } });
        let send = |dry_run| {
            let query = ImportQuery {
                session_id: Some(session.id()),
                expected_active_session_id: None,
                name: "C:\\work\\shop.har".into(),
                base: String::new(),
                dry_run,
            };
            import(State(state.clone()), Query(query), file.to_string().into())
        };
        let (_, answer) = answer_of(send(true).await).await;
        assert_eq!(
            (&answer["count"], &answer["unread"]),
            (&json!(2), &json!(1))
        );
        assert_eq!(session.store.len().await, 0, "a dry run takes nothing");

        let (_, answer) = answer_of(send(false).await).await;
        let rows = session.store.list(&ListFilters::default()).await;
        let shown: Vec<_> = rows
            .iter()
            .map(|it| (it.path.as_str(), it.duration_ms))
            .collect();
        assert_eq!(shown, [("/second", 13), ("/first", 13)], "the newest first");
        assert_eq!(answer["last_id"], json!(rows[0].id));
        let row = session.store.get(rows[0].id).await.unwrap();
        assert_eq!(row.notes, ["Imported"]);
        assert_eq!(
            rows[1].started_at.to_rfc3339(),
            "2026-12-24T10:00:01.500+00:00"
        );
        let entries = session.event_log.list(None).await;
        assert_eq!(
            entries[0].message,
            "shop.har: 2 requests, 1 could not be read"
        );

        // It is on disk without a full save.
        drop(session);
        state.session().await.persist_state_only().await.unwrap();
        drop(state);
        let again = AppState::new(config.clone()).unwrap();
        assert_eq!(again.session().await.store.len().await, 2);
        drop(again);
        let _ = std::fs::remove_dir_all(config.data_dir);
    }

    #[test]
    fn a_body_that_was_opened_already_opens_right() {
        let header = |name: &str, value: &str| HeaderRecord {
            name: name.into(),
            value: value.into(),
        };
        let headers = vec![
            header("Content-Encoding", "br"),
            header("Content-Type", "image/png"),
        ];
        let opened = message(headers.clone(), b"\x89PNG\r\n\x1a\n", 4096, true);
        assert!(opened.content_decoded && !opened.is_still_compressed());
        assert_eq!(opened.body_encoding, BodyEncoding::Base64);
        assert_eq!(opened.body_bytes(), b"\x89PNG\r\n\x1a\n");
        assert_eq!(opened.headers[0].name, "Content-Encoding");
        let raw = message(headers, b"\x89PNG\r\n\x1a\n", 4096, false);
        assert!(!raw.content_decoded);
    }
}
