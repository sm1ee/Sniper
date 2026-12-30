//! Requests of HTTP as a HAR file 1.2, which `import/har.rs` reads again. Rows
//! are read and written one after the other: a session can have more bodies
//! than there is memory.

use std::sync::Arc;

use axum::{
    body::{Body, Bytes},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::SecondsFormat;
use futures_util::StreamExt;
use serde_json::{json, Value};
use url::form_urlencoded;
use uuid::Uuid;

use crate::{
    access::inputs,
    event_log::count_of,
    model::{BodyEncoding, MessageRecord, TrafficKind, TransactionRecord},
    report, scanner,
    session::SessionContext,
    state::AppState,
};

/// Rows that are made ready while the one before them is written.
const AT_ONCE: usize = 4;

/// The file. Rows that are gone, and tunnels, are counted in its comment.
pub(crate) async fn answer(
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    ids: Vec<Uuid>,
    sign_ins: bool,
) -> Response {
    let ids: Vec<_> = ids.into_iter().map(Some).collect();
    let row = |it: &TransactionRecord| {
        let is_tunnel = matches!(it.kind, TrafficKind::Tunnel);
        Some((
            it.started_at,
            it.sequence,
            it.id,
            it.host.clone(),
            is_tunnel,
        ))
    };
    let rows = session.store.read_without_bodies(&ids, row).await;
    let mut rows: Vec<_> = rows.into_iter().flatten().collect();
    let mut left_out = LeftOut {
        gone: ids.len() - rows.len(),
        ..Default::default()
    };
    let found = rows.len();
    rows.retain(|(.., is_tunnel)| !is_tunnel);
    left_out.tunnels = found - rows.len();
    let Some((.., host, _)) = rows.first() else {
        let why = match found {
            0 => "HTTP has no such request.",
            _ => "A HAR file has no place for a CONNECT tunnel.",
        };
        return (StatusCode::NOT_FOUND, why).into_response();
    };
    let is_of_one = rows.iter().all(|(.., its, _)| its == host);
    let name = if is_of_one { host } else { "sniper" };
    let name = name.replace(
        |it: char| !(it.is_ascii_alphanumeric() || ".-_".contains(it)),
        "-",
    );
    let headers = [
        (header::CONTENT_TYPE, "application/json".to_string()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}.har\""),
        ),
    ];
    rows.sort_unstable();
    let ids = rows.into_iter().map(|(_, _, id, ..)| id).collect();
    let body = Body::from_stream(file(state, session, ids, sign_ins, left_out));
    (headers, body).into_response()
}

#[derive(Default)]
struct LeftOut {
    gone: usize,
    tunnels: usize,
    bodies: usize,
    web_sockets: usize,
}

fn file(
    state: Arc<AppState>,
    session: Arc<SessionContext>,
    ids: Vec<Uuid>,
    sign_ins: bool,
    mut left_out: LeftOut,
) -> impl futures_util::Stream<Item = std::io::Result<Bytes>> {
    async_stream::stream! {
        // Once for all of them: it reads every row of the session.
        let unseen = match sign_ins {
            true => None,
            false => Some(Arc::new((
                state.unseen(&session, |_| true).await,
                inputs::PasswordFields::of(&session, &ids).await,
            ))),
        };
        let creator = json!({ "name": "Sniper", "version": env!("CARGO_PKG_VERSION") });
        yield Ok(format!(r#"{{"log":{{"version":"1.2","creator":{creator},"entries":["#).into());
        let entries = futures_util::stream::iter(ids).map(|id| {
            let (session, unseen) = (Arc::clone(&session), unseen.clone());
            tokio::spawn(async move {
                let mut record = session.store.get(id).await?;
                let make = move || {
                    let secrets = unseen.as_ref().map(|it| {
                        inputs::secrets_to_hide(&record, &it.1.of_one(&record))
                    });
                    let is_changed = report::as_the_site_answered(&mut record);
                    let why = match (&unseen, secrets) {
                        (Some(it), Some(secrets)) => report::clean(&mut record, &secrets, &it.0),
                        _ => [None; 2],
                    };
                    let entry = entry(&record, is_changed, why).to_string();
                    (entry, why.iter().flatten().count(), record.is_websocket())
                };
                tokio::task::spawn_blocking(make).await.ok()
            })
        });
        let mut entries = entries.buffered(AT_ONCE);
        let mut saved = 0;
        while let Some(made) = entries.next().await {
            let Some((entry, bodies, is_web_socket)) = made.ok().flatten() else {
                left_out.gone += 1;
                continue;
            };
            left_out.bodies += bodies;
            left_out.web_sockets += usize::from(is_web_socket);
            let comma = if saved > 0 { ",\n" } else { "\n" };
            saved += 1;
            yield Ok(format!("{comma}{entry}").into());
        }
        // Last, as only then it is known.
        let comment = json!(comment(saved, sign_ins, &left_out));
        yield Ok(format!("\n],\"comment\":{comment}}}}}\n").into());
    }
}

fn comment(saved: usize, sign_ins: bool, left_out: &LeftOut) -> String {
    let mut says = count_of(saved, "request") + ".";
    says += match sign_ins {
        true => " With sign-ins.",
        false => " What Sniper knows for a sign-in is replaced with [hidden].",
    };
    let more = [
        (left_out.bodies, "body", "bodies", ""),
        (left_out.tunnels, "CONNECT tunnel", "CONNECT tunnels", ""),
        (
            left_out.web_sockets,
            "WebSocket",
            "WebSockets",
            "The messages of ",
        ),
        (left_out.gone, "request", "requests", ""),
    ];
    for (count, one, many, before) in more.into_iter().filter(|(count, ..)| *count > 0) {
        let what = if count == 1 { one } else { many };
        let are = if count == 1 && before.is_empty() {
            "is"
        } else {
            "are"
        };
        let why = if (one, before) == ("request", "") {
            "not there any more"
        } else {
            "left out"
        };
        says += &format!(" {before}{count} {what} {are} {why}.");
    }
    says
}

/// `why` says why the body of the request, and that of its answer, is left out.
fn entry(record: &TransactionRecord, is_changed: bool, why: [Option<&str>; 2]) -> Value {
    let version = |version: &Option<String>| version.clone().unwrap_or("unknown".into());
    let sent = &record.request;
    // Or what follows it is no part of the address.
    let path = record.path.replace('#', "%23");
    let slash = if path.starts_with('/') { "" } else { "/" };
    let query = path.split_once('?').map_or("", |(_, query)| query);
    let mut request = json!({
        "method": record.method,
        "url": format!("{}://{}{slash}{path}", record.scheme, record.host),
        "httpVersion": version(&record.http_version),
        "headers": sent.headers,
        "queryString": pairs(query.as_bytes()),
        "cookies": cookies(sent),
        "headersSize": -1,
        "bodySize": sent.body_size,
    });
    if sent.body_size > 0 || !sent.body_preview.is_empty() {
        let mut data = content(sent, why[0]);
        let kind = sent.content_type.as_deref().unwrap_or_default();
        let is_a_form = kind.to_ascii_lowercase().contains("x-www-form-urlencoded");
        data["params"] = match is_a_form && sent.body_encoding == BodyEncoding::Utf8 {
            true => pairs(sent.body_preview.as_bytes()),
            false => json!([]),
        };
        request["postData"] = data;
    }
    let mut response = match &record.response {
        Some(answer) => {
            let status = record.status.unwrap_or_default();
            let its_name = StatusCode::from_u16(status).ok();
            let size = answer.decoded_body_size.unwrap_or(answer.body_size);
            let mut content = content(answer, why[1]);
            content["size"] = json!(size);
            if answer.content_decoded && !answer.preview_truncated {
                content["compression"] = json!(size as i64 - answer.body_size as i64);
            }
            json!({
                "status": status,
                "statusText": its_name.and_then(|it| it.canonical_reason()).unwrap_or_default(),
                "httpVersion": version(&record.response_http_version),
                "headers": answer.headers,
                "cookies": set_cookies(answer),
                "content": content,
                "redirectURL": answer.header_value("location").unwrap_or_default(),
                "headersSize": -1,
                "bodySize": answer.body_size,
            })
        }
        // As a browser writes it.
        None => json!({
            "status": 0, "statusText": "", "httpVersion": "unknown", "headers": [], "cookies": [],
            "content": { "size": 0, "mimeType": "x-unknown" }, "redirectURL": "",
            "headersSize": -1, "bodySize": -1, "comment": "There is no answer.",
        }),
    };
    if is_changed {
        let says = "What the server answered. Sniper changed it on its way to the client.";
        response["comment"] = json!(says);
    }
    let mut entry = json!({
        "startedDateTime": record.started_at.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        "time": record.duration_ms,
        "request": request,
        "response": response,
        "cache": {},
        "timings": { "send": 0, "wait": record.duration_ms, "receive": 0 },
    });
    let server = record.observed_socket_peer.as_ref();
    if let Some(address) = server.and_then(|it| it.address) {
        entry["serverIPAddress"] = json!(address.ip);
    }
    if let Some(note) = &record.user_note {
        entry["comment"] = json!(note);
    }
    entry
}

/// A body, for `postData` and for `content`. The names that begin with `_` are
/// ours, for `import/har.rs`.
fn content(message: &MessageRecord, why: Option<&str>) -> Value {
    let kind = message.content_type.as_deref().unwrap_or("x-unknown");
    let mut content = json!({ "mimeType": kind, "text": message.body_preview });
    if let Some(why) = why {
        content["_truncated"] = json!(true);
        content["comment"] = json!(format!("Left out: {why}."));
        return content;
    }
    if message.body_encoding == BodyEncoding::Base64 {
        content["encoding"] = json!("base64");
    }
    if message.is_still_compressed() {
        content["_compressed"] = json!(true);
        content["comment"] = json!("Still compressed, as it came.");
    }
    if message.preview_truncated {
        content["_truncated"] = json!(true);
        content["comment"] = json!("This is not all of the body.");
    }
    content
}

fn pairs(form: &[u8]) -> Value {
    let pairs = form_urlencoded::parse(form);
    pairs
        .map(|(name, value)| json!({ "name": name, "value": value }))
        .collect()
}

fn cookies(request: &MessageRecord) -> Value {
    let is_one = |name: &str| name.eq_ignore_ascii_case("cookie");
    let headers = request.headers.iter().filter(|it| is_one(&it.name));
    let all = headers.flat_map(|it| it.value.split(';'));
    let all = all.map(str::trim).filter(|it| !it.is_empty());
    all.map(|it| {
        let (name, value) = it.split_once('=').unwrap_or((it, ""));
        json!({ "name": name, "value": value })
    })
    .collect()
}

fn set_cookies(answer: &MessageRecord) -> Value {
    let is_one = |name: &str| name.eq_ignore_ascii_case("set-cookie");
    let headers = answer.headers.iter().filter(|it| is_one(&it.name));
    headers.map(|it| set_cookie(&it.value)).collect()
}

fn set_cookie(header: &str) -> Value {
    let split = |part| str::split_once(part, '=').unwrap_or((part, ""));
    let mut parts = header.split(';').map(|part| split(part.trim()));
    let (name, value) = parts.next().unwrap_or_default();
    let mut cookie = json!({ "name": name, "value": value, "httpOnly": false, "secure": false });
    for (name, value) in parts {
        match name.to_ascii_lowercase().as_str() {
            "path" => cookie["path"] = json!(value),
            "domain" => cookie["domain"] = json!(value),
            "samesite" => cookie["sameSite"] = json!(value),
            "httponly" => cookie["httpOnly"] = json!(true),
            "secure" => cookie["secure"] = json!(true),
            "expires" => {
                if let Some(at) = scanner::parse_cookie_expires(value) {
                    cookie["expires"] = json!(at.to_rfc3339_opts(SecondsFormat::AutoSi, true));
                }
            }
            _ => {}
        }
    }
    cookie
}

#[cfg(test)]
#[path = "export_har_tests.rs"]
mod tests;
