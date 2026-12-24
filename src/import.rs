//! Files that others wrote about a target, and that a person brings into a
//! session: requests as rows of HTTP. What the file is, is told by what is in
//! it. Nothing here sends anything, and nothing that a file names is opened.

mod burp;
mod har;

use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Query, State},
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
    proxy::store_record_and_scan_unconditionally,
    state::AppState,
};

/// As the archive of templates.
const MAX_FILE_BYTES: usize = crate::templates::library::MAX_ARCHIVE_BYTES;
const MAX_URL_BYTES: usize = 64 * 1024;

/// What a file holds.
#[derive(Debug, Default)]
struct Requests {
    records: Vec<TransactionRecord>,
    /// Entries that are no request that can be read.
    unread: usize,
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

fn read(file: &[u8], max_preview: usize) -> Result<Requests, String> {
    let file = file.strip_prefix(b"\xef\xbb\xbf").unwrap_or(file);
    let mut requests = if file.trim_ascii_start().starts_with(b"<") {
        burp::read(file, max_preview).ok_or("This XML is not what Burp saves with Save items.")?
    } else {
        let value: Value = serde_json::from_slice(file)
            .map_err(|error| format!("This file is neither XML nor JSON: {error}."))?;
        har::read(value, max_preview).ok_or("This is no HAR file.")?
    };
    if requests.records.is_empty() {
        return Err(match requests.unread {
            0 => "There are no requests in this file.".into(),
            unread => format!("None of the {} could be read.", count_of(unread, "request")),
        });
    }
    // Rows are numbered as they come in.
    requests.records.sort_by_key(|record| record.started_at);
    Ok(requests)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportQuery {
    session_id: Option<Uuid>,
    #[serde(default)]
    expected_active_session_id: Option<Uuid>,
    /// Of the file, for the Logger.
    #[serde(default)]
    name: String,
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
    if body.is_empty() || body.len() > MAX_FILE_BYTES {
        return refuse("Send one file of at most 64 MiB.".into());
    }
    // Named before the wait for the file, during which another can become active.
    let session = query.session_id.or(query.expected_active_session_id);
    let session = match resolve_session_for_optional_id(&state, session).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let max_preview = state.config.body_preview_bytes;
    let read = tokio::task::spawn_blocking(move || read(&body, max_preview)).await;
    let requests = match read {
        Ok(Ok(requests)) => requests,
        Ok(Err(why)) => return refuse(why),
        Err(_) => return refuse("This file could not be read.".into()),
    };
    let (count, unread) = (requests.records.len(), requests.unread);
    let mut answer = json!({
        "session_id": session.id(), "kind": "requests", "count": count, "unread": unread,
        "dry_run": query.dry_run,
    });
    if query.dry_run {
        return Json(answer).into_response();
    }
    // The one that is on top of the list, for a window to go to.
    answer["last_id"] = json!(requests.records[count - 1].id);
    // In a task of its own: a file must not come in by half when the window
    // that sent it is closed.
    let work = tokio::spawn(async move {
        let expected = query.expected_active_session_id;
        let _busy = begin_session_proxy_operation(&state, &session, expected, None).await?;
        for record in requests.records {
            store_record_and_scan_unconditionally(&state, &session, record).await;
        }
        let mut message = count_of(count, "request");
        if unread > 0 {
            message = format!("{message}, {unread} could not be read");
        }
        if let Some(name) = file_name(&query.name) {
            message = format!("{name}: {message}");
        }
        let level = EventLevel::Info;
        let log = &session.event_log;
        log.push_about(level, "capture", "File imported", message, "history")
            .await;
        session.schedule_state_persist();
        Ok(Json(answer).into_response())
    });
    match work.await {
        Ok(Ok(response)) | Ok(Err(response)) => response,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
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

    #[test]
    fn a_bad_file_gets_one_sentence() {
        for (file, why) in [
            (
                "{\"log\":{\"entries\":[]}}",
                "There are no requests in this file.",
            ),
            ("{\"a\":1}", "This is no HAR file."),
            (
                "<html></html>",
                "This XML is not what Burp saves with Save items.",
            ),
            (
                "{\"log\":{\"entries\":[{}, 4]}}",
                "None of the 2 requests could be read.",
            ),
        ] {
            assert_eq!(read(file.as_bytes(), 4096).unwrap_err(), why);
        }
        let deep = "[".repeat(100_000);
        assert!(read(deep.as_bytes(), 4096)
            .unwrap_err()
            .contains("recursion limit"));
    }

    // It must behave as a captured one in every screen, and it is one that
    // Sniper did not send.
    #[tokio::test]
    async fn an_imported_request_is_a_row_as_a_captured_one() {
        let config = AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: std::env::temp_dir().join(format!("sniper-import-{}", Uuid::new_v4())),
        };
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
                dry_run,
            };
            import(State(state.clone()), Query(query), file.to_string().into())
        };
        let read = |response: Response| async move {
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 1 << 20).await;
            serde_json::from_slice::<Value>(&body.unwrap()).unwrap()
        };
        let answer = read(send(true).await).await;
        assert_eq!(
            (&answer["count"], &answer["unread"]),
            (&json!(2), &json!(1))
        );
        assert_eq!(session.store.len().await, 0, "a dry run takes nothing");

        let answer = read(send(false).await).await;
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
