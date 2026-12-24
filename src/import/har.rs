//! A HAR file, 1.1 or 1.2: what a browser's network panel and most proxies save.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::DateTime;
use serde::Deserialize;
use serde_json::Value;
use url::form_urlencoded;

use super::{http_version, message, Entry, Requests};
use crate::model::{HeaderRecord, MessageRecord, TransactionRecord};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HarEntry {
    started_date_time: Option<String>,
    time: Option<f64>,
    request: HarRequest,
    response: Option<HarResponse>,
    comment: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HarRequest {
    method: String,
    url: String,
    http_version: Option<String>,
    headers: Option<Vec<Pair>>,
    post_data: Option<Content>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HarResponse {
    status: i64,
    http_version: Option<String>,
    headers: Option<Vec<Pair>>,
    body_size: Option<i64>,
    content: Option<Content>,
}

#[derive(Default, Deserialize)]
struct Content {
    size: Option<i64>,
    text: Option<String>,
    encoding: Option<String>,
    params: Option<Vec<Pair>>,
}

#[derive(Deserialize)]
struct Pair {
    name: String,
    value: Option<String>,
}

/// `None` when it is no HAR file.
pub(super) fn read(mut file: Value, max_preview: usize) -> Option<Requests> {
    let Value::Array(entries) = file.get_mut("log")?.get_mut("entries")?.take() else {
        return None;
    };
    let mut requests = Requests::default();
    for entry in entries {
        let url = entry["request"]["url"].as_str().unwrap_or_default();
        // A page's own pictures and downloads: no request went out for them.
        if url.starts_with("data:") || url.starts_with("blob:") {
            continue;
        }
        let entry = serde_json::from_value(entry).ok();
        match entry.and_then(|entry| record(entry, max_preview)) {
            Some(record) => requests.records.push(record),
            None => requests.unread += 1,
        }
    }
    Some(requests)
}

fn record(entry: HarEntry, max_preview: usize) -> Option<TransactionRecord> {
    let sent = entry.request;
    let request = body_of(sent.headers, sent.post_data, None, max_preview)?;
    let response = match entry.response {
        // 0 is what a browser writes when no answer came.
        Some(response) if (100..1000).contains(&response.status) => {
            let content = Some(response.content.unwrap_or_default());
            let version = response.http_version.as_deref().and_then(http_version);
            let body = body_of(response.headers, content, response.body_size, max_preview)?;
            Some((response.status as u16, version, body))
        }
        _ => None,
    };
    let at = entry.started_date_time.unwrap_or_default();
    Entry {
        at: DateTime::parse_from_rfc3339(&at).ok().map(Into::into),
        duration_ms: entry.time.unwrap_or_default().max(0.0).round() as u64,
        url: &sent.url,
        method: sent.method,
        path: None,
        http_version: sent.http_version.as_deref().and_then(http_version),
        request,
        response,
        comment: entry.comment.unwrap_or_default(),
    }
    .record()
}

/// `on_the_wire` is the size of the body before it was decompressed.
fn body_of(
    headers: Option<Vec<Pair>>,
    content: Option<Content>,
    on_the_wire: Option<i64>,
    max_preview: usize,
) -> Option<MessageRecord> {
    let mut kept = Vec::new();
    for Pair { name, value } in headers.unwrap_or_default() {
        // `:authority` and its kind are in the URL and the method already.
        if name.is_empty() || name.starts_with(':') {
            continue;
        }
        // Chrome writes several of one name as one with line breaks.
        for value in value.unwrap_or_default().split('\n') {
            let (name, value) = (name.clone(), value.trim_end_matches('\r').to_string());
            kept.push(HeaderRecord { name, value });
        }
    }
    let content = content.unwrap_or_default();
    let is_base64 = (content.encoding).is_some_and(|it| it.eq_ignore_ascii_case("base64"));
    let body = match (content.text, content.params) {
        (Some(text), _) if is_base64 => STANDARD.decode(text.trim()).ok()?,
        (Some(text), _) if !text.is_empty() => text.into_bytes(),
        // A form that the file has in parts alone.
        (_, Some(params)) if !params.is_empty() => {
            let mut form = form_urlencoded::Serializer::new(String::new());
            for Pair { name, value } in params {
                form.append_pair(&name, &value.unwrap_or_default());
            }
            form.finish().into_bytes()
        }
        _ => Vec::new(),
    };
    let mut message = message(kept, &body, max_preview, true);
    let size = |size: Option<i64>| size.and_then(|it| usize::try_from(it).ok()).unwrap_or(0);
    if body.is_empty() && size(content.size) > 0 {
        // Saved without its bodies. The row says that this one is missing.
        (message.body_size, message.preview_truncated) = (size(content.size), true);
    } else if message.content_decoded && size(on_the_wire) > 0 {
        message.body_size = size(on_the_wire);
    }
    Some(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rows(entries: Value) -> Requests {
        read(
            json!({ "log": { "version": "1.2", "entries": entries } }),
            4096,
        )
        .unwrap()
    }

    fn entry(request: Value, response: Value) -> Value {
        json!({ "startedDateTime": "2026-12-24T10:00:00.123Z", "time": 8, "request": request, "response": response })
    }

    // Chrome writes the pseudo-headers of HTTP/2 beside the others, and
    // several `Set-Cookie` as one with line breaks.
    #[test]
    fn a_browser_s_entry_is_what_it_sent() {
        let read = rows(json!([entry(
            json!({
                "method": "POST", "url": "https://example.com/api/items?x=1", "httpVersion": "http/2.0",
                "headers": [
                    { "name": ":authority", "value": "example.com" }, { "name": ":method", "value": "POST" },
                    { "name": "content-type", "value": "application/json" },
                ],
                "postData": { "mimeType": "application/json", "text": "{\"id\":1}" },
            }),
            json!({
                "status": 201, "httpVersion": "h2",
                "headers": [
                    { "name": "set-cookie", "value": "a=1\nb=2" },
                    { "name": "content-encoding", "value": "gzip" },
                    { "name": "content-type", "value": "application/json" },
                ],
                "bodySize": 30, "content": { "size": 11, "text": "{\"ok\":true}" },
            }),
        )]));
        let row = &read.records[0];
        assert_eq!(
            (read.unread, row.method.as_str(), row.status),
            (0, "POST", Some(201))
        );
        assert_eq!(
            (row.scheme.as_str(), row.host.as_str()),
            ("https", "example.com")
        );
        assert_eq!(row.path, "/api/items?x=1");
        assert_eq!(row.started_at.timestamp_subsec_millis(), 123);
        assert_eq!(row.http_version.as_deref(), Some("HTTP/2"));
        assert_eq!(row.request.headers.len(), 1);
        assert_eq!(row.request.body_preview, "{\"id\":1}");
        let answer = row.response.as_ref().unwrap();
        let cookies: Vec<_> = answer
            .headers
            .iter()
            .take(2)
            .map(|it| it.value.as_str())
            .collect();
        assert_eq!(cookies, ["a=1", "b=2"]);
        assert!(answer.content_decoded && !answer.is_still_compressed());
        assert_eq!(answer.text().unwrap(), "{\"ok\":true}");
        assert_eq!((answer.body_size, answer.decoded_body_size), (30, Some(11)));
    }

    #[test]
    fn a_form_a_picture_and_a_body_that_is_not_there() {
        let picture = STANDARD.encode(b"\x89PNG\r\n\x1a\n");
        let get = json!({ "method": "GET", "url": "https://example.com/a.png", "headers": [] });
        let png = json!([{ "name": "Content-Type", "value": "image/png" }]);
        let read = rows(json!([
            entry(
                json!({ "method": "POST", "url": "http://example.com/login", "headers": [],
                        "postData": { "mimeType": "application/x-www-form-urlencoded",
                                      "params": [{ "name": "q", "value": "a b" }, { "name": "n" }] } }),
                json!({ "status": 0, "headers": [], "content": {} }),
            ),
            entry(
                get.clone(),
                json!({ "status": 200, "headers": png, "content": { "text": picture, "encoding": "base64" } })
            ),
            entry(
                get.clone(),
                json!({ "status": 200, "headers": png, "content": { "size": 700 } })
            ),
            entry(get.clone(), json!(null)),
            entry(
                get,
                json!({ "status": 200, "headers": [], "content": { "text": "%%%", "encoding": "base64" } })
            ),
        ]));
        let [form, shown, left_out, alone] = &read.records[..] else {
            panic!("{:?}", read.records.len())
        };
        assert_eq!(read.unread, 1);
        assert_eq!(form.request.body_preview, "q=a+b&n=");
        assert_eq!((form.status, form.response.is_none()), (None, true));
        assert_eq!(form.request.headers[0].value, "example.com");
        assert_eq!(
            shown.response.as_ref().unwrap().body_bytes(),
            b"\x89PNG\r\n\x1a\n"
        );
        // The file says that there was one, so the row does too.
        let cut = left_out.response.as_ref().unwrap();
        assert_eq!((cut.body_size, cut.preview_truncated), (700, true));
        assert!(alone.response.is_none());
    }
}
