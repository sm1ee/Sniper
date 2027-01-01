use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Utc};
use http::HeaderMap;
use regex::{bytes, Regex};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    io::Read,
    net::{IpAddr, SocketAddr},
    sync::LazyLock,
};
use uuid::Uuid;

const MAX_DECODED_CONTENT_BYTES: usize = 16 * 1024 * 1024;
const CLI_ANNOTATION_CLIENT_ID_PREFIX: &str = "sniper-cli:";

pub(crate) fn compact_annotation_client_versions_for_insert(
    versions: &mut BTreeMap<String, u64>,
    client_id: &str,
) {
    if client_id.starts_with(CLI_ANNOTATION_CLIENT_ID_PREFIX) {
        versions.retain(|stored_client_id, _| {
            !stored_client_id.starts_with(CLI_ANNOTATION_CLIENT_ID_PREFIX)
                || stored_client_id == client_id
        });
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrafficKind {
    #[default]
    Http,
    Tunnel,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyEncoding {
    #[default]
    Utf8,
    Base64,
}

#[derive(PartialEq, Clone, Debug, Serialize, Deserialize)]
pub struct HeaderRecord {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: String,
}

/// The places that the `unspaced` headers of `was` have in `now`, after a rule
/// or Sniper took one out. Of several with one name none is told from the others
/// once their number changed: those are left out.
pub fn places_in(now: &[HeaderRecord], was: &[HeaderRecord], unspaced: &[usize]) -> Vec<usize> {
    let of = |headers: &[HeaderRecord], name: &str| -> Vec<usize> {
        let is_it = |place: &usize| headers[*place].name == name;
        (0..headers.len()).filter(is_it).collect()
    };
    let place = |place: &usize| {
        let name = &was.get(*place)?.name;
        let (now, was) = (of(now, name), of(was, name));
        let nth = was.iter().position(|at| at == place)?;
        (now.len() == was.len()).then(|| now[nth])
    };
    unspaced.iter().filter_map(place).collect()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditableRequest {
    pub scheme: String,
    pub host: String,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub headers: Vec<HeaderRecord>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub body_encoding: BodyEncoding,
    #[serde(default)]
    pub preview_truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditableResponse {
    pub status: u16,
    /// The words beside the status, where they are not the usual ones. An edit
    /// that leaves this out says nothing of them, as an older version's does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub headers: Vec<HeaderRecord>,
    pub body: String,
    pub body_encoding: BodyEncoding,
}

impl EditableResponse {
    pub fn from_status_headers_body(status: u16, headers: &HeaderMap, body: &[u8]) -> Self {
        let content_type = headers
            .get(http::header::CONTENT_TYPE)
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned());

        // Decompress body based on Content-Encoding header (gzip, deflate, br)
        let decoded_body = decode_content_encoding(headers, body);
        let content_decoded = decoded_body.is_some();
        let body_ref = decoded_body.as_deref().unwrap_or(body);

        let body_encoding = if is_textual_body(content_type.as_deref(), body_ref) {
            BodyEncoding::Utf8
        } else {
            BodyEncoding::Base64
        };

        Self {
            status,
            reason: None,
            headers: header_records_for_decoded_body(headers, content_decoded),
            body: match body_encoding {
                BodyEncoding::Utf8 => String::from_utf8_lossy(body_ref).into_owned(),
                BodyEncoding::Base64 => STANDARD.encode(body_ref),
            },
            body_encoding,
        }
    }

    pub fn body_bytes(&self) -> Vec<u8> {
        self.try_body_bytes().unwrap_or_default()
    }

    pub fn try_body_bytes(&self) -> Result<Vec<u8>, base64::DecodeError> {
        match self.body_encoding {
            BodyEncoding::Utf8 => Ok(self.body.as_bytes().to_vec()),
            BodyEncoding::Base64 => STANDARD.decode(self.body.as_bytes()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RequestTargetOverride {
    pub scheme: String,
    pub host: String,
    pub port: String,
}

impl EditableRequest {
    /// Which headers have no space after the colon in the text that this was read
    /// from, by their place. No `HeaderRecord` says it, and it goes out as typed.
    pub fn unspaced_in(&self, text: &str) -> Vec<usize> {
        let lines = text.trim_start_matches(['\r', '\n']).lines().skip(1);
        let headers = lines.take_while(|line| !line.is_empty()).zip(&self.headers);
        let unspaced = headers.enumerate().filter(|(_, (line, header))| {
            let value = line.strip_prefix(&*header.name);
            let value = value.and_then(|rest| rest.strip_prefix(':'));
            value.is_some_and(|value| !value.starts_with(' '))
        });
        unspaced.map(|(place, _)| place).collect()
    }

    pub fn from_headers_and_body(
        scheme: impl Into<String>,
        host: impl Into<String>,
        method: impl Into<String>,
        path: impl Into<String>,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Self {
        let content_type = headers
            .get(http::header::CONTENT_TYPE)
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned());

        // Decompress body based on Content-Encoding header (gzip, deflate, br)
        let decoded_body = decode_content_encoding(headers, body);
        let content_decoded = decoded_body.is_some();
        let body_ref = decoded_body.as_deref().unwrap_or(body);

        let body_encoding = if is_textual_body(content_type.as_deref(), body_ref) {
            BodyEncoding::Utf8
        } else {
            BodyEncoding::Base64
        };

        let host = host.into();
        let mut headers = header_records_for_decoded_body(headers, content_decoded);
        // HTTP/2 sends the host as the :authority pseudo-header which hyper
        // places in the URI authority rather than in the headers map.  Ensure a
        // Host header is always present so match-replace rules and UI display
        // work consistently.
        if !headers.iter().any(|h| h.name.eq_ignore_ascii_case("host")) && !host.is_empty() {
            headers.insert(
                0,
                HeaderRecord {
                    name: "host".to_string(),
                    value: host.clone(),
                },
            );
        }

        Self {
            scheme: scheme.into(),
            host,
            method: method.into(),
            path: path.into(),
            headers,
            body: match body_encoding {
                BodyEncoding::Utf8 => String::from_utf8_lossy(body_ref).into_owned(),
                BodyEncoding::Base64 => STANDARD.encode(body_ref),
            },
            body_encoding,
            preview_truncated: false,
        }
    }

    pub fn from_message_record(
        scheme: impl Into<String>,
        host: impl Into<String>,
        method: impl Into<String>,
        path: impl Into<String>,
        message: &MessageRecord,
    ) -> Self {
        Self {
            scheme: scheme.into(),
            host: host.into(),
            method: method.into(),
            path: path.into(),
            headers: header_records_from_message(message),
            body: message.body_preview.clone(),
            body_encoding: message.body_encoding.clone(),
            preview_truncated: message.preview_truncated,
        }
    }

    pub fn body_bytes(&self) -> Vec<u8> {
        self.try_body_bytes().unwrap_or_default()
    }

    pub fn try_body_bytes(&self) -> Result<Vec<u8>, base64::DecodeError> {
        match self.body_encoding {
            BodyEncoding::Utf8 => Ok(self.body.as_bytes().to_vec()),
            BodyEncoding::Base64 => STANDARD.decode(self.body.as_bytes()),
        }
    }

    pub fn content_type(&self) -> Option<String> {
        self.headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case("content-type"))
            .map(|header| header.value.clone())
    }

    /// The request with its body as the text that it is in the charset its type
    /// names, which the editors of web/app.js show it in (`bodyCharset`). None
    /// for UTF-8, and for what would not come back byte for byte.
    pub(crate) fn text_in_charset(&self) -> Option<(Self, &'static encoding_rs::Encoding)> {
        let kind = self.content_type().unwrap_or_default();
        if self.body_encoding == BodyEncoding::Utf8 || !is_text_content_type(&kind) {
            return None;
        }
        let bytes = self.try_body_bytes().ok()?;
        let charset = charset_of(&kind, &bytes);
        let text = charset.decode_without_bom_handling_and_without_replacement(&bytes)?;
        if charset == encoding_rs::UTF_8 || bytes_in_charset(&text, charset) != bytes {
            return None;
        }
        let mut request = self.clone();
        request.body = text.into_owned();
        request.body_encoding = BodyEncoding::Utf8;
        Some((request, charset))
    }

    /// The inverse of `text_in_charset`.
    pub(crate) fn put_in_charset(&mut self, charset: &'static encoding_rs::Encoding) {
        self.body = STANDARD.encode(bytes_in_charset(&self.body, charset));
        self.body_encoding = BodyEncoding::Base64;
    }

    /// Whether the body is a form's `name=value` pairs. `curl -d` gives any body
    /// a form's type, and JSON is what it is given then as often.
    pub(crate) fn has_form_body(&self) -> bool {
        self.content_type().is_some_and(|content_type| {
            let media = content_type.split(';').next().unwrap_or_default();
            media
                .trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        }) && !self.body_begins_as_json()
    }

    pub(crate) fn has_json_body(&self) -> bool {
        let json_type = || {
            self.content_type()
                .is_some_and(|it| it.to_ascii_lowercase().contains("json"))
        };
        self.body_begins_as_json() || json_type()
    }

    /// `{{name}}` is a variable of a Sequence.
    fn body_begins_as_json(&self) -> bool {
        let body = match self.body_encoding {
            BodyEncoding::Utf8 => self.body_bytes(),
            // With positions of the Fuzzer it is Base64 piece by piece.
            BodyEncoding::Base64 => {
                crate::fuzzer::base64_body_originals(&self.body).unwrap_or_default()
            }
        };
        let body = body.trim_ascii_start();
        body.starts_with(b"[") || body.starts_with(b"{") && !body.starts_with(b"{{")
    }

    /// Each host a request names to the server: in `Host`, which some servers
    /// read with a space before the colon too, and in a target that is a URL.
    pub(crate) fn named_hosts(&self) -> impl Iterator<Item = &str> {
        let in_headers = self
            .headers
            .iter()
            .filter(|header| header.name.trim().eq_ignore_ascii_case("host"))
            .map(|header| header.value.trim());
        let target = self.path.trim_start();
        let in_target = target
            .split_once("://")
            .filter(|_| !target.starts_with('/'))
            .and_then(|(_, rest)| rest.split(['/', '\\', '?', '#']).next())
            .and_then(|authority| authority.rsplit('@').next());
        in_headers.chain(in_target)
    }

    pub fn normalize_content_length(&mut self) {
        if let Ok(body) = self.try_body_bytes() {
            normalize_content_length_records(&mut self.headers, body.len());
        }
    }
}

/// `text` with `%XX` for each byte that `keep` does not take.
pub(crate) fn percent_encode(text: &str, keep: impl Fn(u8) -> bool) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii() && keep(byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// A URL whose target is as it is written. One that is no path stands apart.
pub(crate) fn url_as_written(server: &str, target: &str) -> String {
    let apart = if target.starts_with('/') { "" } else { " " };
    format!("{server}{apart}{target}")
}

/// Sets each length where it stands: the order and the case of the headers are
/// part of what a tester writes.
pub(crate) fn normalize_content_length_records(headers: &mut [HeaderRecord], body_len: usize) {
    for header in headers {
        if header.name.eq_ignore_ascii_case("content-length") {
            header.value = body_len.to_string();
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MessageRecord {
    #[serde(default)]
    pub headers: Vec<HeaderRecord>,
    #[serde(default)]
    pub body_preview: String,
    #[serde(default)]
    pub body_encoding: BodyEncoding,
    #[serde(default)]
    pub body_size: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoded_body_size: Option<usize>,
    #[serde(default)]
    pub preview_truncated: bool,
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub content_decoded: bool,
}

impl MessageRecord {
    pub fn from_headers_and_body(headers: &HeaderMap, body: &[u8], max_preview: usize) -> Self {
        let decoded = decode_content_encoding(headers, body);
        Self::from_opened_body(headers, body, max_preview, decoded, true)
    }

    /// Build a record from a truncated wire prefix of a streamed body without
    /// attempting content decompression on incomplete compressed bytes.
    pub fn from_headers_and_body_truncated_wire(
        headers: &HeaderMap,
        preview: &[u8],
        body_size: usize,
        max_preview: usize,
    ) -> Self {
        let mut record = Self::from_opened_body(headers, preview, max_preview, None, false);
        record.body_size = body_size;
        record
    }

    /// An answer for its row: `body` is what there is of its `body_size` bytes.
    /// One that is compressed is opened as far as it goes, and the text says what
    /// is wrong with a `whole` one. A request stays as it came then: Replay sends
    /// it again.
    pub(crate) fn from_answer(
        headers: &HeaderMap,
        body: &[u8],
        body_size: usize,
        max_preview: usize,
        whole: bool,
    ) -> (Self, Option<String>) {
        // A whole one over the limit stays compressed, for the source map in it.
        let (decoded, flaw) = open_content_encoding(headers, body, MAX_DECODED_CONTENT_BYTES)
            .filter(|(_, flaw)| !whole || flaw.as_deref() != Some(OVER_THE_LIMIT))
            .map_or((None, None), |(decoded, flaw)| (Some(decoded), flaw));
        let all = whole && flaw.is_none();
        let mut record = Self::from_opened_body(headers, body, max_preview, decoded, all);
        record.body_size = body_size;
        (record, flaw.filter(|_| whole))
    }

    fn from_opened_body(
        headers: &HeaderMap,
        body: &[u8],
        max_preview: usize,
        decoded_body: Option<Vec<u8>>,
        whole: bool,
    ) -> Self {
        let content_type = headers
            .get(http::header::CONTENT_TYPE)
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned());

        let content_decoded = decoded_body.is_some();
        let body_ref = decoded_body.as_deref().unwrap_or(body);
        let original_size = body.len();
        let decoded_body_size = decoded_body.as_ref().map(|body| body.len());

        let preview_len = max_preview.min(body_ref.len());
        let preview_bytes = &body_ref[..preview_len];
        let preview_truncated = !whole || body_ref.len() > max_preview;
        let textual =
            is_textual_body_preview(content_type.as_deref(), preview_bytes, preview_truncated);
        let preview_bytes = if textual {
            &preview_bytes[..utf8_preview_len(preview_bytes)]
        } else {
            preview_bytes
        };
        let body_preview = if textual {
            String::from_utf8_lossy(preview_bytes).into_owned()
        } else {
            STANDARD.encode(preview_bytes)
        };

        Self {
            headers: header_records(headers),
            body_preview,
            body_encoding: if textual {
                BodyEncoding::Utf8
            } else {
                BodyEncoding::Base64
            },
            body_size: original_size,
            decoded_body_size,
            preview_truncated,
            content_type,
            content_decoded,
        }
    }

    pub fn body_bytes(&self) -> Vec<u8> {
        match self.body_encoding {
            BodyEncoding::Utf8 => self.body_preview.as_bytes().to_vec(),
            BodyEncoding::Base64 => STANDARD
                .decode(self.body_preview.as_bytes())
                .unwrap_or_default(),
        }
    }

    /// The body as text, in the charset that `readableMessage` in web/app.js
    /// shows it in: the one its type names, or else the page itself, or else
    /// UTF-8 with the bad bytes marked. None for what is no text by its type,
    /// what has a NUL, and what is still compressed.
    pub fn text(&self) -> Option<Cow<'_, str>> {
        if self.body_encoding == BodyEncoding::Utf8 {
            return Some(Cow::Borrowed(&self.body_preview));
        }
        let kind = self.content_type.as_deref().unwrap_or_default();
        if self.is_still_compressed()
            || is_binary_body_content_type(Some(kind))
            || !is_text_content_type(kind)
        {
            return None;
        }
        let bytes = self.body_bytes();
        let (text, _) = charset_of(kind, &bytes).decode_with_bom_removal(&bytes);
        (!text.contains('\0')).then(|| Cow::Owned(text.into_owned()))
    }

    /// The body to look for a text in. What is no text is read as UTF-8 as far
    /// as it is that.
    pub(crate) fn text_or_bytes(&self) -> Cow<'_, str> {
        self.text()
            .unwrap_or_else(|| Cow::Owned(String::from_utf8_lossy(&self.body_bytes()).into_owned()))
    }

    /// Whether the body is kept as it came because it could not be inflated.
    pub(crate) fn is_still_compressed(&self) -> bool {
        self.body_encoding == BodyEncoding::Base64
            && !self.content_decoded
            && self.headers.iter().any(|header| {
                header.name.eq_ignore_ascii_case("content-encoding")
                    && !header.value.trim().eq_ignore_ascii_case("identity")
            })
    }

    pub fn header_value(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case(name))
            .map(|header| header.value.as_str())
    }
}

/// What the client actually sent, kept when intercept or a match/replace rule
/// changed the request on its way upstream. The request line travels with the
/// message because a `MessageRecord` has no method or target of its own.
#[derive(Clone, Debug)]
pub struct OriginalRequest {
    pub message: MessageRecord,
    pub method: String,
    pub path: String,
}

/// A single socket-peer observation at upstream response headers. This is not
/// origin identity, a DNS result, or evidence of a new connection/handshake.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedSocketPeer {
    pub source: ObservedSocketPeerSource,
    pub observed_at: DateTime<Utc>,
    pub route: ObservedSocketPeerRoute,
    #[serde(default)]
    pub address: Option<ObservedSocketPeerAddress>,
    #[serde(default)]
    pub reason: Option<ObservedSocketPeerReason>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedSocketPeerSource {
    HttpResponseRemoteAddr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedSocketPeerRoute {
    Direct,
    HttpProxy,
    SocksProxy,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedSocketPeerAddress {
    pub ip: IpAddr,
    pub port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedSocketPeerReason {
    RemoteAddrUnavailable,
}

impl ObservedSocketPeer {
    pub fn is_valid(&self) -> bool {
        self.address.is_some() != self.reason.is_some()
            && serde_json::to_vec(self).is_ok_and(|bytes| bytes.len() <= 512)
    }

    pub fn from_remote_addr(
        observed_at: DateTime<Utc>,
        route: ObservedSocketPeerRoute,
        remote_addr: Option<SocketAddr>,
    ) -> Self {
        Self {
            source: ObservedSocketPeerSource::HttpResponseRemoteAddr,
            observed_at,
            route,
            address: remote_addr.map(|address| ObservedSocketPeerAddress {
                ip: address.ip(),
                port: address.port(),
            }),
            reason: remote_addr
                .is_none()
                .then_some(ObservedSocketPeerReason::RemoteAddrUnavailable),
        }
    }
}

/// Reject an unknown or malformed extension without losing the surrounding
/// historical transaction (or its session). No imported free-form fields survive.
fn deserialize_observed_socket_peer<'de, D>(
    deserializer: D,
) -> Result<Option<ObservedSocketPeer>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    if serde_json::to_vec(&value).map_or(true, |bytes| bytes.len() > 512) {
        return Ok(None);
    }
    Ok(serde_json::from_value::<ObservedSocketPeer>(value)
        .ok()
        .filter(ObservedSocketPeer::is_valid))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransactionRecord {
    pub id: Uuid,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub kind: TrafficKind,
    /// Stable capture sequence number (1-based, monotonically increasing).
    #[serde(default)]
    pub sequence: u64,
    pub method: String,
    pub scheme: String,
    pub host: String,
    pub path: String,
    pub status: Option<u16>,
    #[serde(default)]
    pub duration_ms: u64,
    pub request: MessageRecord,
    pub response: Option<MessageRecord>,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_note: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub annotation_revision: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub annotation_client_versions: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_request: Option<MessageRecord>,
    /// The request line before it was changed. A MessageRecord carries headers and
    /// a body but no method or target, so without these the original view showed
    /// the edited URL and a query-string change looked like no change at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_response: Option<MessageRecord>,
    /// The status the server sent, when Intercept changed it. A MessageRecord has
    /// no status, so without this the server's response was read with the
    /// operator's status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_http_version: Option<String>,
    /// The headers that came after the response's body: the status of a gRPC
    /// call, for one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub response_trailers: Vec<HeaderRecord>,
    /// Fixed when the record is first inserted; never refreshed from settings or
    /// a later network request when the record is read or its body completes.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_observed_socket_peer"
    )]
    pub observed_socket_peer: Option<ObservedSocketPeer>,
    /// The address of the client that sent this request to the proxy, as the
    /// proxy accepted its connection: a browser on this machine, a phone on
    /// the same network. Absent for what Sniper sent itself, and on records
    /// from before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_address: Option<std::net::IpAddr>,
    /// Why Sniper could not read this CONNECT tunnel's TLS, where it was to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread: Option<crate::unread::UnreadTls>,
    /// The GraphQL operations that it asks for. The store fills it in, and the
    /// rows of older versions have none.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::graphql::if_known"
    )]
    pub graphql: Option<crate::graphql::Operations>,
}

/// The note a row sent from Replay carries.
pub const REPLAY_NOTE: &str = "Sent from Replay.";

/// What a row says as well that went out at the same moment as others.
pub const AT_ONCE_NOTE: &str = "Sent at the same moment as others.";
/// The note of a look before and after those.
pub const AT_ONCE_LOOK_NOTE: &str = "Sent by Send at once, to look.";

/// The note a row Active Scan sent carries; only matched ones are kept.
pub const TEMPLATE_SCAN_NOTE: &str = "Sent by Active Scan.";
/// The same note on rows sent before the scans took the Active Scan name.
pub const LEGACY_TEMPLATE_SCAN_NOTE: &str = "Sent by Template Scan.";

/// How the note of a row begins that a script of a Replace rule answered. What
/// it says is no word of the server.
pub const REPLIED_NOTE: &str = "Answered by a Replace rule, and nothing was sent";

/// The note a row a Fuzzer attack sent carries.
pub const FUZZER_NOTE: &str = "Sent from Fuzzer.";

/// The note a row that a step of a sequence sent carries. Older ones have
/// that of Replay.
pub const SEQUENCE_NOTE: &str = "Sent from Sequence.";

/// The note a row that Check access sent carries.
pub const ACCESS_NOTE: &str = "Sent by Check access.";

/// The same for what Check inputs, Guess parameters, Try ways around, Check
/// change, Try as another site and Check token sent.
pub const INPUTS_NOTE: &str = "Sent by Check inputs.";
pub const PARAMS_NOTE: &str = "Sent by Guess parameters.";
pub const AROUND_NOTE: &str = "Sent by Try ways around.";
pub const CHANGE_NOTE: &str = "Sent by Check change.";
pub const OTHER_SITE_NOTE: &str = "Sent by Try as another site.";
pub const TOKEN_NOTE: &str = "Sent by Check token.";

/// The note a row carries of a script that Sniper got because another one names
/// it.
pub const SCRIPT_NOTE: &str = "Sent by Get scripts.";

/// The same for a source map. No page asks for one, and some are a guess.
pub const SOURCE_MAP_NOTE: &str = "Sent by Get scripts for a source map.";

/// The note a row carries that came in from a file. Sniper did not send it.
pub const IMPORTED_NOTE: &str = "Imported";

/// The note a row the agent beside the session sent carries. The event log
/// says which agent.
pub const AGENT_NOTE: &str = "Sent by the agent.";

/// How the note begins of a response that did not come whole: it was cut off,
/// or did not end in time. Its status, its headers and its part are the site's.
pub const CUT_OFF_NOTE: &str = "Failed to read upstream response body:";

/// The note of a CONNECT tunnel whose TLS was read and held no HTTP.
pub const DECRYPTED_TCP_NOTE: &str =
    "TLS without HTTP inside: decrypted, relayed and recorded in TCP history.";

impl TransactionRecord {
    /// Whether a Fuzzer attack, a scan or one of the checks sent it: its path is a
    /// guess, or one of another row, and no sign that the site has it.
    pub(crate) fn is_a_guess(&self) -> bool {
        self.notes.iter().any(|note| {
            [
                FUZZER_NOTE,
                TEMPLATE_SCAN_NOTE,
                LEGACY_TEMPLATE_SCAN_NOTE,
                ACCESS_NOTE,
                INPUTS_NOTE,
                PARAMS_NOTE,
                AROUND_NOTE,
                CHANGE_NOTE,
                AT_ONCE_LOOK_NOTE,
                OTHER_SITE_NOTE,
                TOKEN_NOTE,
                SOURCE_MAP_NOTE,
            ]
            .contains(&note.as_str())
        })
    }

    /// Whether a browser sent it by itself: for an update, its own sign-in
    /// state or autofill. A page cannot send these three together, nor set one
    /// of them: its requests name a site, and an address that a person typed is
    /// a navigation. A browser leaves them out over plain HTTP, so there it is
    /// not told. A copy that is sent from Sniper is somebody's, and so is what
    /// an Electron app sends: its own calls have the three as well.
    pub(crate) fn is_a_browser_request(&self) -> bool {
        let sent = self.original_request.as_ref().unwrap_or(&self.request);
        [
            ("sec-fetch-dest", "empty"),
            ("sec-fetch-site", "none"),
            ("sec-fetch-mode", "no-cors"),
        ]
        .iter()
        .all(|(name, value)| sent.header_value(name) == Some(value))
            && !(sent.header_value("user-agent")).is_some_and(|it| it.contains("Electron/"))
            && !self.is_sent_by_sniper()
    }

    /// Whether Sniper answered it itself, as the page with its certificate. No
    /// request to that name leaves Sniper, so only a file has a row of a site
    /// that is called so.
    pub(crate) fn is_the_page_of_sniper(&self) -> bool {
        crate::special_host::is_special_host(&self.host)
            && !self.notes.iter().any(|note| note == IMPORTED_NOTE)
    }

    /// Whether it says nothing about the target, in a session with this Scope:
    /// such a page, or a request that the browser sent by itself.
    pub(crate) fn is_not_of_the_target(&self, include: &[String], exclude: &[String]) -> bool {
        self.is_the_page_of_sniper()
            || crate::scope::is_the_browsers_own(self.is_a_browser_request(), include, || {
                crate::scope::is_host_in_scope(&self.host, include, exclude)
            })
    }

    /// Why the response did not come whole, if it did not.
    pub fn cut_off(&self) -> Option<&str> {
        let mut notes = self.notes.iter().map(String::as_str);
        notes.find(|note| note.starts_with(CUT_OFF_NOTE))
    }

    /// Whether Sniper made this request, and no client of the proxy.
    pub(crate) fn is_sent_by_sniper(&self) -> bool {
        self.notes.iter().any(|note| {
            [
                REPLAY_NOTE,
                TEMPLATE_SCAN_NOTE,
                LEGACY_TEMPLATE_SCAN_NOTE,
                FUZZER_NOTE,
                SEQUENCE_NOTE,
                ACCESS_NOTE,
                INPUTS_NOTE,
                PARAMS_NOTE,
                AROUND_NOTE,
                CHANGE_NOTE,
                AT_ONCE_LOOK_NOTE,
                OTHER_SITE_NOTE,
                TOKEN_NOTE,
                SCRIPT_NOTE,
                SOURCE_MAP_NOTE,
                AGENT_NOTE,
            ]
            .contains(&note.as_str())
        })
    }

    pub fn http(
        started_at: DateTime<Utc>,
        method: String,
        scheme: String,
        host: String,
        path: String,
        status: Option<u16>,
        duration_ms: u64,
        request: MessageRecord,
        response: Option<MessageRecord>,
        notes: Vec<String>,
        original_request: Option<OriginalRequest>,
        original_response: Option<MessageRecord>,
    ) -> Self {
        let (original_request, original_method, original_path) = match original_request {
            Some(original) => (
                Some(original.message),
                Some(original.method),
                Some(original.path),
            ),
            None => (None, None, None),
        };
        Self {
            id: Uuid::new_v4(),
            started_at,
            kind: TrafficKind::Http,
            sequence: 0,
            method,
            scheme,
            host,
            path,
            status,
            duration_ms,
            request,
            response,
            notes,
            color_tag: None,
            user_note: None,
            annotation_revision: 0,
            annotation_client_versions: BTreeMap::new(),
            original_request,
            original_method,
            original_path,
            original_response,
            original_status: None,
            http_version: None,
            response_http_version: None,
            response_trailers: Vec::new(),
            observed_socket_peer: None,
            client_address: None,
            unread: None,
            graphql: None,
        }
    }

    pub fn with_request_http_version(mut self, version: http::Version) -> Self {
        self.http_version = Some(format_http_version(version));
        self
    }

    pub(crate) fn with_observed_socket_peer(mut self, peer: Option<ObservedSocketPeer>) -> Self {
        self.observed_socket_peer = peer;
        self
    }

    pub(crate) fn with_client_address(mut self, address: Option<std::net::IpAddr>) -> Self {
        self.client_address = address;
        self
    }

    pub fn with_response_http_version(mut self, version: http::Version) -> Self {
        self.response_http_version = Some(format_http_version(version));
        self
    }

    pub fn with_response_trailers(mut self, trailers: &HeaderMap) -> Self {
        self.response_trailers = header_records(trailers);
        self
    }

    pub fn response_http_version(&self) -> Option<&str> {
        self.response_http_version
            .as_deref()
            .or(self.http_version.as_deref())
    }

    pub fn with_response(mut self, response: MessageRecord) -> Self {
        self.response = Some(response);
        self
    }

    pub fn tunnel(
        started_at: DateTime<Utc>,
        host: String,
        status: Option<u16>,
        duration_ms: u64,
        request: MessageRecord,
        notes: Vec<String>,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            started_at,
            kind: TrafficKind::Tunnel,
            sequence: 0,
            method: "CONNECT".to_string(),
            scheme: "tcp".to_string(),
            host,
            path: String::new(),
            status,
            duration_ms,
            request,
            response: None,
            notes,
            color_tag: None,
            user_note: None,
            annotation_revision: 0,
            annotation_client_versions: BTreeMap::new(),
            original_request: None,
            original_method: None,
            original_path: None,
            original_response: None,
            original_status: None,
            http_version: None,
            response_http_version: None,
            response_trailers: Vec::new(),
            observed_socket_peer: None,
            client_address: None,
            unread: None,
            graphql: None,
        }
    }

    pub fn summary(&self) -> TransactionSummary {
        TransactionSummary {
            id: self.id,
            started_at: self.started_at,
            kind: self.kind.clone(),
            sequence: self.sequence,
            method: self.method.clone(),
            scheme: self.scheme.clone(),
            host: self.host.clone(),
            path: self.path.clone(),
            status: self.status,
            duration_ms: self.duration_ms,
            request_bytes: self.request.body_size,
            response_bytes: self
                .response
                .as_ref()
                .map_or(0, |response| response.body_size),
            note_count: self.notes.len(),
            has_response: self.response.is_some(),
            content_type: self
                .response
                .as_ref()
                .and_then(|message| message.content_type.clone())
                .or_else(|| self.request.content_type.clone()),
            is_websocket: self.is_websocket(),
            has_match_replace: self.original_request.is_some() || self.original_response.is_some(),
            answer_open: (self.notes.iter()).any(|note| note == crate::session::STREAMING_NOTE),
            color_tag: self.color_tag.clone(),
            has_user_note: self.user_note.is_some(),
            note_preview: note_preview(self.user_note.as_ref(), &self.notes),
            annotation_revision: self.annotation_revision,
            browser_request: self.is_a_browser_request(),
            sent_by_check: self.is_a_guess(),
            has_jwt: crate::access::token::has_one(&self.request.headers),
            operation: self.graphql.as_ref().and_then(|it| it.title()),
            header_search_text: self.header_search_text(),
        }
    }

    fn header_search_text(&self) -> String {
        let mut text = String::new();
        self.add_header_search_text(&mut text);
        text
    }

    pub(crate) fn add_header_search_text(&self, text: &mut String) {
        for header in self.request.headers.iter().chain(
            self.response
                .iter()
                .flat_map(|response| response.headers.iter()),
        ) {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&header.name);
            text.push_str(": ");
            text.push_str(&header.value);
        }
    }

    pub fn editable_request(&self) -> EditableRequest {
        // The line of a CONNECT names its host, and the row has no path.
        let path = match self.kind {
            TrafficKind::Tunnel => &self.host,
            TrafficKind::Http => &self.path,
        };
        EditableRequest::from_message_record(
            self.scheme.clone(),
            self.host.clone(),
            self.method.clone(),
            path.clone(),
            &self.request,
        )
    }

    /// The row with the answer to its CONNECT, which was a status and nothing
    /// else where none is kept.
    pub(crate) fn with_answered_connect(mut self) -> Self {
        if matches!(self.kind, TrafficKind::Tunnel) && self.status.is_some() {
            let nothing = || MessageRecord::from_headers_and_body(&HeaderMap::new(), b"", 0);
            self.response.get_or_insert_with(nothing);
        }
        self
    }

    pub fn is_websocket(&self) -> bool {
        self.status == Some(101) && request_has_websocket_upgrade_headers(&self.request)
    }
}

fn request_has_websocket_upgrade_headers(request: &MessageRecord) -> bool {
    request_header_values_contain_token(request, "upgrade", "websocket")
        && request_header_values_contain_token(request, "connection", "upgrade")
}

fn request_header_values_contain_token(request: &MessageRecord, name: &str, token: &str) -> bool {
    request
        .headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case(name))
        .any(|header| header_value_contains_token(&header.value, token))
}

fn header_value_contains_token(value: &str, token: &str) -> bool {
    value
        .split(',')
        .any(|part| part.trim().eq_ignore_ascii_case(token))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransactionSummary {
    pub id: Uuid,
    pub started_at: DateTime<Utc>,
    pub kind: TrafficKind,
    #[serde(default)]
    pub sequence: u64,
    pub method: String,
    pub scheme: String,
    pub host: String,
    pub path: String,
    pub status: Option<u16>,
    pub duration_ms: u64,
    pub request_bytes: usize,
    pub response_bytes: usize,
    pub note_count: usize,
    pub has_response: bool,
    pub content_type: Option<String>,
    pub is_websocket: bool,
    #[serde(default)]
    pub has_match_replace: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_tag: Option<String>,
    #[serde(default)]
    pub has_user_note: bool,
    /// First line of the operator note, else the first recorded note, so the
    /// history table can show what a note says instead of only how many exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_preview: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub annotation_revision: u64,
    /// See `TransactionRecord::is_a_browser_request`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub browser_request: bool,
    /// See `TransactionRecord::is_a_guess`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub sent_by_check: bool,
    /// A JWT signs it in, which Check token can try.
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_jwt: bool,
    /// `query GetOrder +3`: what a GraphQL request asks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    /// The answer still comes, and `response_bytes` is not its size yet.
    #[serde(default, skip_serializing_if = "is_false")]
    pub answer_open: bool,
    /// Complete current request/response header lines for history filtering.
    /// This is derived from the record, never persisted as a second header copy.
    /// A preview cap would silently hide matches in long or later headers.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub header_search_text: String,
}

/// Longest note text carried in a summary. Summaries are sent for every row in
/// the history table, so the full note stays in the record and only a short
/// lead-in travels with the list.
const NOTE_PREVIEW_LIMIT: usize = 200;

fn note_preview(user_note: Option<&String>, notes: &[String]) -> Option<String> {
    let source = user_note
        .map(String::as_str)
        .filter(|note| !note.trim().is_empty())
        .or_else(|| {
            notes
                .iter()
                .map(String::as_str)
                .find(|note| !note.trim().is_empty())
        })?;
    let flattened = source.split_whitespace().collect::<Vec<_>>().join(" ");
    if flattened.is_empty() {
        return None;
    }
    Some(truncate_chars(&flattened, NOTE_PREVIEW_LIMIT))
}

fn truncate_chars(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_string();
    }
    let mut out: String = value.chars().take(limit).collect();
    out.push('…');
    out
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSocketFrameDirection {
    ClientToServer,
    ServerToClient,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSocketFrameKind {
    Text,
    Binary,
    Ping,
    Pong,
    Close,
    Other,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WebSocketFrameRecord {
    #[serde(default)]
    pub index: usize,
    pub captured_at: DateTime<Utc>,
    pub direction: WebSocketFrameDirection,
    pub kind: WebSocketFrameKind,
    #[serde(default)]
    pub body_preview: String,
    #[serde(default)]
    pub body_encoding: BodyEncoding,
    #[serde(default)]
    pub body_size: usize,
    #[serde(default)]
    pub preview_truncated: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WebSocketSessionRecord {
    pub id: Uuid,
    #[serde(default)]
    pub sequence: u64,
    pub started_at: DateTime<Utc>,
    pub closed_at: Option<DateTime<Utc>>,
    pub duration_ms: Option<u64>,
    pub scheme: String,
    pub host: String,
    pub path: String,
    pub status: Option<u16>,
    pub request: MessageRecord,
    pub response: Option<MessageRecord>,
    #[serde(default)]
    pub frames: Vec<WebSocketFrameRecord>,
    #[serde(default)]
    pub notes: Vec<String>,
}

impl WebSocketSessionRecord {
    pub fn summary(&self) -> WebSocketSessionSummary {
        WebSocketSessionSummary {
            id: self.id,
            sequence: self.sequence,
            started_at: self.started_at,
            closed_at: self.closed_at,
            duration_ms: self.duration_ms,
            scheme: self.scheme.clone(),
            host: self.host.clone(),
            path: self.path.clone(),
            status: self.status,
            frame_count: websocket_total_frame_count(&self.frames),
            retained_frame_count: self.frames.len(),
            last_frame_index: self.frames.last().map(|frame| frame.index),
            note_count: self.notes.len(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WebSocketSessionSummary {
    pub id: Uuid,
    #[serde(default)]
    pub sequence: u64,
    pub started_at: DateTime<Utc>,
    pub closed_at: Option<DateTime<Utc>>,
    pub duration_ms: Option<u64>,
    pub scheme: String,
    pub host: String,
    pub path: String,
    pub status: Option<u16>,
    pub frame_count: usize,
    #[serde(default)]
    pub retained_frame_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_frame_index: Option<usize>,
    pub note_count: usize,
}

pub fn websocket_total_frame_count(frames: &[WebSocketFrameRecord]) -> usize {
    frames
        .iter()
        .map(|frame| frame.index)
        .max()
        .map(|last_index| last_index.saturating_add(1).max(frames.len()))
        .unwrap_or(0)
}

pub fn format_http_version(version: http::Version) -> String {
    match version {
        http::Version::HTTP_09 => "HTTP/0.9".to_string(),
        http::Version::HTTP_10 => "HTTP/1.0".to_string(),
        http::Version::HTTP_11 => "HTTP/1.1".to_string(),
        http::Version::HTTP_2 => "HTTP/2".to_string(),
        http::Version::HTTP_3 => "HTTP/3".to_string(),
        _ => format!("{version:?}"),
    }
}

fn header_records(headers: &HeaderMap) -> Vec<HeaderRecord> {
    headers
        .iter()
        .map(|(name, value)| HeaderRecord {
            name: name.as_str().to_string(),
            value: String::from_utf8_lossy(value.as_bytes()).into_owned(),
        })
        .collect()
}

fn header_records_for_decoded_body(
    headers: &HeaderMap,
    content_decoded: bool,
) -> Vec<HeaderRecord> {
    let records = header_records(headers);
    if content_decoded {
        sanitize_decoded_body_headers(records)
    } else {
        records
    }
}

pub(crate) fn header_records_from_message(message: &MessageRecord) -> Vec<HeaderRecord> {
    if message.content_decoded {
        sanitize_decoded_body_headers(message.headers.clone())
    } else {
        message.headers.clone()
    }
}

fn sanitize_decoded_body_headers(headers: Vec<HeaderRecord>) -> Vec<HeaderRecord> {
    headers
        .into_iter()
        .filter(|header| {
            !header.name.eq_ignore_ascii_case("content-encoding")
                && !header.name.eq_ignore_ascii_case("content-length")
        })
        .collect()
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

pub(crate) fn decode_content_encoding(headers: &HeaderMap, body: &[u8]) -> Option<Vec<u8>> {
    decode_content_encoding_limited(headers, body, MAX_DECODED_CONTENT_BYTES)
}

/// A body that is not good to its end is not decoded.
pub(crate) fn decode_content_encoding_limited(
    headers: &HeaderMap,
    body: &[u8],
    max_decoded_bytes: usize,
) -> Option<Vec<u8>> {
    let (decoded, flaw) = open_content_encoding(headers, body, max_decoded_bytes)?;
    flaw.is_none().then_some(decoded)
}

/// What a compressed body gives, and what is wrong with it.
type OpenedBody = (Vec<u8>, Option<String>);

/// What is wrong with one that is opened up to the limit alone.
const OVER_THE_LIMIT: &str = "over the limit";

fn up_to(limit: usize, mut out: Vec<u8>) -> Option<OpenedBody> {
    out.truncate(limit);
    Some((out, Some(OVER_THE_LIMIT.to_string())))
}

/// Opens a compressed body as far as it goes, or to the limit. None if nothing
/// comes of it.
fn open_content_encoding(
    headers: &HeaderMap,
    body: &[u8],
    max_decoded_bytes: usize,
) -> Option<OpenedBody> {
    if body.is_empty() {
        return None;
    }
    let mut encodings = Vec::new();
    for header in headers.get_all(http::header::CONTENT_ENCODING) {
        let value = header.to_str().ok()?;
        encodings.extend(
            value
                .split(',')
                .map(|encoding| encoding.trim().to_ascii_lowercase())
                .filter(|encoding| !encoding.is_empty()),
        );
    }
    if encodings.is_empty() || encodings.iter().all(|encoding| encoding == "identity") {
        return None;
    }

    let (mut decoded, mut flaw) = (body.to_vec(), None);
    for encoding in encodings.iter().rev() {
        if encoding == "identity" {
            continue;
        }
        let (opened, why) = open_single_encoding(encoding, &decoded, max_decoded_bytes)?;
        decoded = opened;
        flaw = flaw.or(why);
    }

    (flaw.is_none() || !decoded.is_empty()).then_some((decoded, flaw))
}

fn ends_early() -> Option<String> {
    let note = "The response is compressed and ends early or is damaged: this is what came of it.";
    Some(note.to_string())
}

fn goes_on(bytes: usize) -> Option<String> {
    let (bytes, come) = match bytes {
        0 => return None,
        1 => ("1 byte".to_string(), "comes"),
        _ => (format!("{bytes} bytes"), "come"),
    };
    Some(format!(
        "{bytes} {come} after the end of the compressed response."
    ))
}

fn open_single_encoding(encoding: &str, body: &[u8], limit: usize) -> Option<OpenedBody> {
    match encoding {
        "gzip" | "x-gzip" => open_members(
            body,
            limit,
            |member| Ok(flate2::bufread::GzDecoder::new(member)),
            flate2::bufread::GzDecoder::into_inner,
        ),
        "zstd" | "zstandard" => open_members(
            body,
            limit,
            |frame| Ok(zstd::stream::read::Decoder::with_buffer(frame)?.single_frame()),
            zstd::stream::read::Decoder::finish,
        ),
        "deflate" => {
            let zlib = inflate(true, body, limit);
            // The label is wrong on many a text, which begins like a raw block.
            if matches!(zlib, Some((_, None))) || is_text(body) {
                return zlib.filter(|(_, flaw)| flaw.is_none());
            }
            // Some servers leave out its zlib head.
            let raw = inflate(false, body, limit).filter(is_sure);
            match &zlib {
                Some((out, _)) if !out.is_empty() && !matches!(raw, Some((_, None))) => zlib,
                _ => raw,
            }
        }
        "br" => {
            open_brotli(body, limit).filter(|it| it.1.is_none() || is_sure(it) && !is_text(body))
        }
        _ => None,
    }
}

/// Raw deflate and Brotli have no mark, so that anything can pass for their start.
/// What came of it takes the place of what the server sent: in doubt it does not.
fn is_sure((opened, flaw): &OpenedBody) -> bool {
    flaw.is_none() || is_text(opened)
}

fn is_text(bytes: &[u8]) -> bool {
    is_textual_body_preview(None, bytes, true)
}

/// Reads one member after the other: the first alone is not all of a body, and
/// they share the limit.
fn open_members<'a, R: std::io::Read>(
    body: &'a [u8],
    limit: usize,
    open: impl Fn(&'a [u8]) -> std::io::Result<R>,
    rest: impl Fn(R) -> &'a [u8],
) -> Option<OpenedBody> {
    let (mut out, mut left) = (Vec::new(), body);
    loop {
        let before = out.len();
        let mut member = open(left).ok()?;
        let room = (limit - before).saturating_add(1) as u64;
        let read = std::io::Read::take(&mut member, room).read_to_end(&mut out);
        if out.len() > limit {
            return up_to(limit, out);
        }
        if read.is_err() {
            // What does not begin as the first member did is none.
            let is_none = left.len() < body.len() && !left.starts_with(&body[..2]);
            let flaw = (is_none.then(|| goes_on(left.len()))).unwrap_or_else(ends_early);
            return Some((out, flaw));
        }
        left = rest(member);
        if left.is_empty() {
            return Some((out, None));
        }
    }
}

fn inflate(zlib: bool, body: &[u8], limit: usize) -> Option<OpenedBody> {
    let mut stream = flate2::Decompress::new(zlib);
    let mut out = Vec::new();
    loop {
        out.reserve(body.len().max(4096));
        let (at, before) = (stream.total_in() as usize, out.len());
        let status = stream.decompress_vec(&body[at..], &mut out, flate2::FlushDecompress::None);
        let read = stream.total_in() as usize;
        if out.len() > limit {
            return up_to(limit, out);
        }
        match status {
            Ok(flate2::Status::StreamEnd) => return Some((out, goes_on(body.len() - read))),
            Ok(_) if read > at || out.len() > before => {}
            _ => return Some((out, ends_early())),
        }
    }
}

fn open_brotli(body: &[u8], limit: usize) -> Option<OpenedBody> {
    let alloc = brotli::enc::StandardAlloc::default;
    let mut stream = brotli::BrotliState::new(alloc(), alloc(), alloc());
    let (mut left, mut at) = (body.len(), 0);
    let (mut out, mut part) = (Vec::new(), vec![0; 32 * 1024]);
    loop {
        let (mut room, mut written) = (part.len(), 0);
        let result = brotli::BrotliDecompressStream(
            &mut left,
            &mut at,
            body,
            &mut room,
            &mut written,
            &mut part,
            &mut 0,
            &mut stream,
        );
        out.extend_from_slice(&part[..written]);
        if out.len() > limit {
            return up_to(limit, out);
        }
        match result {
            brotli::BrotliResult::NeedsMoreOutput => {}
            // It can hold more of what came than `part` took.
            brotli::BrotliResult::NeedsMoreInput if room == 0 => {}
            brotli::BrotliResult::ResultSuccess => return Some((out, goes_on(left))),
            _ => return Some((out, ends_early())),
        }
    }
}

fn is_text_content_type(kind: &str) -> bool {
    static TEXT: LazyLock<Regex> = LazyLock::new(|| {
        let kinds = r"json|xml|(?:x-|ecma)?(?:java)?script|x-www-form-urlencoded";
        let text = format!(r"(?i)^\s*(?:text/|application/(?:[\w.-]+\+)?(?:{kinds})\b)");
        Regex::new(&text).expect("a valid pattern")
    });
    TEXT.is_match(kind)
}

/// `text` in `charset`. A character that it has not goes as UTF-8, as in the
/// editors of web/app.js.
fn bytes_in_charset(text: &str, charset: &'static encoding_rs::Encoding) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut buffer = [0; 4];
    for character in text.chars() {
        let character = &*character.encode_utf8(&mut buffer);
        match charset.encode(character) {
            (encoded, _, false) => bytes.extend_from_slice(&encoded),
            _ => bytes.extend_from_slice(character.as_bytes()),
        }
    }
    bytes
}

/// The charset that a type names, or that an HTML or XML text names of itself
/// at its start.
fn charset_of(content_type: &str, body: &[u8]) -> &'static encoding_rs::Encoding {
    static NAMED: LazyLock<bytes::Regex> = LazyLock::new(|| {
        bytes::Regex::new(r#"(?i-u)charset\s*=\s*["']?([\w.:-]+)"#).expect("a valid pattern")
    });
    static XML: LazyLock<bytes::Regex> = LazyLock::new(|| {
        bytes::Regex::new(r#"(?i-u)^<\?xml[^>]*\sencoding\s*=\s*["']([\w.:-]+)"#)
            .expect("a valid pattern")
    });
    let kind = content_type.to_ascii_lowercase();
    let head = match kind.contains("html") || kind.contains("xml") {
        true => &body[..body.len().min(1024)],
        false => &[],
    };
    NAMED
        .captures(content_type.as_bytes())
        .or_else(|| NAMED.captures(head))
        .or_else(|| XML.captures(head))
        .and_then(|named| encoding_rs::Encoding::for_label(&named[1]))
        .unwrap_or(encoding_rs::UTF_8)
}

/// Formats whose small messages are often valid UTF-8 yet never text. Not
/// `application/octet-stream`: nginx's default type, it is how a `.env`, a
/// `.git/config` or a dump comes back, and only a text body is scanned. The
/// editors still treat it as bytes.
pub(crate) fn is_binary_body_content_type(content_type: Option<&str>) -> bool {
    let mime = content_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        mime.as_str(),
        "application/protobuf"
            | "application/x-protobuf"
            | "application/msgpack"
            | "application/x-msgpack"
            | "application/cbor"
            | "application/grpc"
            | "application/grpc+proto"
            | "application/grpc+json"
            | "application/grpc-web"
            | "application/grpc-web+proto"
            | "application/grpc-web+json"
    )
}

fn is_textual_body(content_type: Option<&str>, sample: &[u8]) -> bool {
    if is_binary_body_content_type(content_type) {
        return false;
    }
    if sample.is_empty() {
        return true;
    }

    std::str::from_utf8(sample).is_ok() && !sample.contains(&0)
}

fn is_textual_body_preview(content_type: Option<&str>, sample: &[u8], truncated: bool) -> bool {
    if is_binary_body_content_type(content_type) {
        return false;
    }
    if sample.is_empty() {
        return true;
    }

    match std::str::from_utf8(sample) {
        Ok(_) => !sample.contains(&0),
        Err(error) if truncated && error.error_len().is_none() => !sample.contains(&0),
        Err(_) => false,
    }
}

fn utf8_preview_len(sample: &[u8]) -> usize {
    match std::str::from_utf8(sample) {
        Ok(_) => sample.len(),
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        Err(_) => sample.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_typed_without_a_space_is_counted() {
        let text = "\r\nGET / HTTP/1.1\r\nHost:a.example.com\r\nX-A: 1\r\nX-B:  2\r\nX-C:\t3\r\nX-D:\r\n\r\nX-E:4";
        let named = |names: &[&str]| -> Vec<HeaderRecord> {
            let header = |name: &&str| serde_json::json!({ "name": name });
            let headers = names.iter().map(header).collect::<Vec<_>>();
            serde_json::from_value(headers.into()).unwrap()
        };
        let typed = ["Host", "X-A", "X-B", "X-C", "X-D", "X-E"];
        let mut request: EditableRequest = serde_json::from_value(serde_json::json!({
            "scheme": "http", "host": "", "method": "GET", "path": "/",
        }))
        .unwrap();
        request.headers = named(&typed);
        assert_eq!(request.unspaced_in(text), [0, 3, 4]);
        // A text that is not of these headers says nothing of them.
        request.headers = named(&["Host", "X-A", "X-B", "X-New", "X-C"]);
        assert_eq!(request.unspaced_in(text), [0]);

        let was = named(&typed);
        let now = named(&["X-B", "Host", "X-D", "X-A"]);
        assert_eq!(places_in(&now, &was, &[0, 3, 4, 9]), [1, 2]);
        // Which of two was taken out is not known.
        let (two, one) = (named(&["X-A", "X-A", "X-B"]), named(&["X-A", "X-B"]));
        assert_eq!(places_in(&one, &two, &[0, 2]), [1]);
        assert_eq!(places_in(&two, &two, &[1]), [1]);
    }

    #[test]
    fn a_request_is_the_browsers_own_by_three_headers_together() {
        let row = |headers: &[(&str, &str)]| -> TransactionRecord {
            let headers: Vec<_> = headers
                .iter()
                .map(|(name, value)| serde_json::json!({"name": name, "value": value}))
                .collect();
            serde_json::from_value(serde_json::json!({
                "id": Uuid::from_u128(1), "started_at": "2026-01-01T00:00:00Z",
                "method": "POST", "scheme": "https", "host": "example.com", "path": "/",
                "request": {"headers": headers},
            }))
            .unwrap()
        };
        let of = |site, mode, dest| {
            row(&[
                ("sec-fetch-site", site),
                ("sec-fetch-mode", mode),
                ("sec-fetch-dest", dest),
            ])
        };
        let own = of("none", "no-cors", "empty");
        assert!(own.is_a_browser_request() && own.summary().browser_request);
        assert!(row(&[
            ("Sec-Fetch-Site", "none"),
            ("SEC-FETCH-MODE", "no-cors"),
            ("Sec-Fetch-Dest", "empty"),
        ])
        .is_a_browser_request());
        for (what, other) in [
            ("a fetch of a page", of("same-origin", "cors", "empty")),
            (
                "a beacon to another site",
                of("cross-site", "no-cors", "empty"),
            ),
            ("a typed address", of("none", "navigate", "document")),
            ("an extension's fetch", of("none", "cors", "empty")),
            ("the icon of a tab", of("none", "no-cors", "image")),
            (
                "two of the three",
                row(&[("sec-fetch-site", "none"), ("sec-fetch-mode", "no-cors")]),
            ),
            ("plain HTTP, and any other client", row(&[])),
            (
                "an Electron app, whose calls and downloads send the three too",
                row(&[
                    ("sec-fetch-site", "none"),
                    ("sec-fetch-mode", "no-cors"),
                    ("sec-fetch-dest", "empty"),
                    (
                        "User-Agent",
                        "Mozilla/5.0 ExampleApp/1.0 Chrome/140.0.0.0 Electron/38.0.0",
                    ),
                ]),
            ),
        ] {
            assert!(!other.is_a_browser_request(), "{what}");
            assert!(serde_json::to_value(other.summary())
                .unwrap()
                .get("browser_request")
                .is_none());
        }

        // What the browser sent, not what a rule or Intercept made of it.
        let mut changed = row(&[]);
        changed.original_request = Some(own.request.clone());
        assert!(changed.is_a_browser_request());
        // Somebody sent this copy, and looks for it in the list.
        let mut again = own.clone();
        again.notes = vec![REPLAY_NOTE.into()];
        assert!(!again.is_a_browser_request());
        // An answer cannot hide its own row.
        let mut answered = row(&[]);
        answered.response = Some(own.request);
        assert!(!answered.is_a_browser_request());
    }

    #[test]
    fn a_summary_says_that_an_answer_still_comes() {
        let mut row: TransactionRecord = serde_json::from_value(serde_json::json!({
            "id": Uuid::from_u128(1), "started_at": "2026-01-01T00:00:00Z",
            "method": "GET", "scheme": "https", "host": "example.com", "path": "/events",
            "request": {"headers": []}, "response": {"headers": []},
            // The preview of the notes has the first one alone.
            "notes": ["Sent from Replay.", crate::session::STREAMING_NOTE],
        }))
        .unwrap();
        assert!(row.summary().answer_open);
        row.notes.pop();
        let ended = serde_json::to_value(row.summary()).unwrap();
        assert!(ended.get("answer_open").is_none(), "{ended}");
    }

    #[test]
    fn a_text_is_read_in_the_charset_that_its_type_or_the_page_names() {
        let korean = encoding_rs::EUC_KR.encode("한글").0;
        let read = |headers: &[(&'static str, &str)], body: &[u8]| {
            let headers = headers
                .iter()
                .map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap()))
                .collect();
            let message = MessageRecord::from_headers_and_body(&headers, body, 1 << 20);
            message.text().map(Cow::into_owned)
        };
        let lossy = String::from_utf8_lossy(&korean);
        for (kind, before, text) in [
            ("text/html; charset=euc-kr", "", "한글"),
            ("text/html;charset=\"KS_C_5601-1987\"", "", "한글"),
            (
                "application/x-www-form-urlencoded; charset=EUC-KR",
                "q=",
                "한글",
            ),
            ("text/html", "<meta charset='euc-kr'>", "한글"),
            (
                "text/html",
                "<meta http-equiv=content-type content=\"text/html; charset=euc-kr\">",
                "한글",
            ),
            (
                "text/xml",
                "<?xml version=\"1.0\" encoding=\"euc-kr\"?>",
                "한글",
            ),
            // One that names none, a name that is none, and a script that only
            // speaks of one.
            ("text/plain", "", &lossy),
            ("text/html; charset=none", "", &lossy),
            ("text/javascript", "// charset=euc-kr ", &lossy),
        ] {
            let body = [before.as_bytes(), &korean].concat();
            assert_eq!(
                read(&[("content-type", kind)], &body),
                Some(format!("{before}{text}")),
                "{kind}"
            );
        }
        let utf16: Vec<u8> = "한글".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(
            read(&[("content-type", "text/plain; charset=utf-16")], &utf16).as_deref(),
            Some("한글")
        );
        let html = ("content-type", "text/html; charset=euc-kr");
        for headers in [
            &[("content-type", "image/png")][..],
            &[("content-type", "application/grpc-web+json")],
            &[],
            &[html, ("content-encoding", "gzip")],
        ] {
            assert_eq!(read(headers, &korean), None, "{headers:?}");
        }
        assert_eq!(read(&[html], &[&korean[..], b"\0"].concat()), None);
    }

    #[test]
    fn binary_mime_never_uses_text_even_for_valid_utf8() {
        for mime in [
            "application/protobuf",
            "Application/X-Protobuf; charset=utf-8",
            "application/msgpack",
            "application/cbor",
            "application/grpc+json",
        ] {
            let bytes = b"\x0a\x03A\r\n";
            assert!(!is_textual_body(Some(mime), bytes));
            assert!(!is_textual_body_preview(Some(mime), bytes, true));
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, mime.parse().unwrap());
            let record = MessageRecord::from_headers_and_body(&headers, bytes, 1024);
            assert_eq!(record.body_encoding, BodyEncoding::Base64);
            assert_eq!(record.body_bytes(), bytes);
        }
        assert!(is_textual_body(Some("application/json"), b"{}\r\n"));
        assert!(is_textual_body(Some("text/plain"), b"A\r\n"));
    }

    use flate2::{
        write::{GzEncoder, ZlibEncoder},
        Compression,
    };
    use http::header::{CONNECTION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, UPGRADE};
    use std::io::Write;

    fn peer_test_record() -> TransactionRecord {
        TransactionRecord::http(
            Utc::now(),
            "GET".into(),
            "https".into(),
            "example.com".into(),
            "/".into(),
            Some(200),
            0,
            MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 1024),
            None,
            Vec::new(),
            None,
            None,
        )
    }

    #[test]
    fn observed_socket_peer_is_bounded_typed_and_round_trips() {
        for remote_addr in [
            Some("192.0.2.1:65535".parse().unwrap()),
            Some(
                "[2001:db8:ffff:ffff:ffff:ffff:ffff:ffff]:65535"
                    .parse()
                    .unwrap(),
            ),
            None,
        ] {
            for route in [
                ObservedSocketPeerRoute::Direct,
                ObservedSocketPeerRoute::HttpProxy,
                ObservedSocketPeerRoute::SocksProxy,
                ObservedSocketPeerRoute::Unknown,
            ] {
                let peer = ObservedSocketPeer::from_remote_addr(
                    DateTime::<Utc>::MAX_UTC,
                    route,
                    remote_addr,
                );
                assert!(peer.is_valid());
                let json = serde_json::to_value(&peer).unwrap();
                assert_eq!(json.as_object().unwrap().len(), 5);
                assert!(json.get("address").is_some());
                assert!(json.get("reason").is_some());
                assert_eq!(json["address"].is_null(), remote_addr.is_none());
                assert_eq!(json["reason"].is_null(), remote_addr.is_some());
                assert!(serde_json::to_vec(&peer).unwrap().len() <= 512);
                let record = peer_test_record().with_observed_socket_peer(Some(peer.clone()));
                let loaded: TransactionRecord =
                    serde_json::from_value(serde_json::to_value(&record).unwrap()).unwrap();
                assert_eq!(loaded.observed_socket_peer, Some(peer));
                assert!(serde_json::to_value(record.summary())
                    .unwrap()
                    .get("observed_socket_peer")
                    .is_none());
            }
        }
    }

    #[test]
    fn client_address_round_trips_and_older_records_have_none() {
        let address: std::net::IpAddr = "192.168.0.12".parse().unwrap();
        let record = peer_test_record().with_client_address(Some(address));
        let json = serde_json::to_value(&record).unwrap();
        assert_eq!(json["client_address"], "192.168.0.12");
        let loaded: TransactionRecord = serde_json::from_value(json).unwrap();
        assert_eq!(loaded.client_address, Some(address));
        let mut legacy = serde_json::to_value(peer_test_record()).unwrap();
        assert!(legacy.get("client_address").is_none(), "absent, not null");
        legacy.as_object_mut().unwrap().remove("client_address");
        let loaded: TransactionRecord = serde_json::from_value(legacy).unwrap();
        assert_eq!(loaded.client_address, None);
    }

    #[test]
    fn legacy_record_and_tunnel_omit_observed_socket_peer() {
        let record = peer_test_record();
        let json = serde_json::to_value(&record).unwrap();
        assert!(json.get("observed_socket_peer").is_none());
        let loaded: TransactionRecord = serde_json::from_value(json).unwrap();
        assert!(loaded.observed_socket_peer.is_none());
        let tunnel = TransactionRecord::tunnel(
            Utc::now(),
            "example.com:443".into(),
            Some(200),
            0,
            record.request,
            Vec::new(),
        );
        assert!(tunnel.observed_socket_peer.is_none());
        assert!(serde_json::to_value(tunnel)
            .unwrap()
            .get("observed_socket_peer")
            .is_none());
    }

    #[test]
    fn observed_socket_peer_does_not_store_ipv6_scope_or_flow_information() {
        let socket = std::net::SocketAddrV6::new("2001:db8::1".parse().unwrap(), 443, 123, 7);
        let peer = ObservedSocketPeer::from_remote_addr(
            Utc::now(),
            ObservedSocketPeerRoute::Direct,
            Some(SocketAddr::V6(socket)),
        );
        let address = serde_json::to_value(peer).unwrap()["address"].clone();
        assert_eq!(address, serde_json::json!({"ip":"2001:db8::1", "port":443}));
    }

    #[test]
    fn malformed_peer_extension_does_not_discard_its_transaction() {
        let valid = serde_json::to_value(ObservedSocketPeer::from_remote_addr(
            Utc::now(),
            ObservedSocketPeerRoute::Direct,
            Some("192.0.2.2:443".parse().unwrap()),
        ))
        .unwrap();
        let mut cases = vec![
            serde_json::Value::Null,
            serde_json::json!("invalid"),
            serde_json::json!({}),
        ];
        for (key, value) in [
            ("source", serde_json::json!("tls_handshake")),
            ("route", serde_json::json!("origin")),
            ("reason", serde_json::json!("remote_addr_unavailable")),
            ("observed_at", serde_json::json!("not-a-time")),
            (
                "address",
                serde_json::json!({"ip":"example.com", "port":443}),
            ),
            (
                "address",
                serde_json::json!({"ip":"192.0.2.1", "port":65536}),
            ),
            (
                "address",
                serde_json::json!({"ip":"192.0.2.1", "port":443, "hostname":"example.com"}),
            ),
            ("address", serde_json::Value::Null),
            ("proxy_url", serde_json::json!("http://example.com:8080")),
            ("unbounded", serde_json::json!("x".repeat(513))),
        ] {
            let mut invalid = valid.clone();
            invalid[key] = value;
            cases.push(invalid);
        }
        for invalid in cases {
            let record = peer_test_record();
            let mut json = serde_json::to_value(&record).unwrap();
            json["observed_socket_peer"] = invalid;
            let loaded: TransactionRecord = serde_json::from_value(json).unwrap();
            assert_eq!(loaded.id, record.id);
            assert!(loaded.observed_socket_peer.is_none());
        }
    }

    fn gzip(body: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(body).unwrap();
        encoder.finish().unwrap()
    }

    fn zlib_deflate(body: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(body).unwrap();
        encoder.finish().unwrap()
    }

    fn compressed_headers(compressed_len: usize) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, "application/json".parse().unwrap());
        headers.insert(CONTENT_ENCODING, "gzip".parse().unwrap());
        headers.insert(CONTENT_LENGTH, compressed_len.to_string().parse().unwrap());
        headers
    }

    mod gzip_members {
        use super::*;

        fn members(parts: &[&[u8]]) -> Vec<u8> {
            parts.iter().flat_map(|part| gzip(part)).collect()
        }

        fn invalid_later_members() -> Vec<Vec<u8>> {
            let first = gzip(b"alpha=one;");
            let second = gzip(b"beta=two;");
            let mut bad_crc = second.clone();
            let crc = bad_crc.len() - 8;
            bad_crc[crc] ^= 1;
            vec![
                [first.clone(), bad_crc].concat(),
                [first.clone(), second[..second.len() - 1].to_vec()].concat(),
                [first.clone(), second.clone(), b"not a gzip member".to_vec()].concat(),
                [first, second, vec![0]].concat(),
            ]
        }

        #[test]
        fn text_and_alias_decode_every_member_including_empty_boundaries() {
            for encoding in ["gzip", "x-gzip"] {
                for parts in [
                    vec![b"alpha=one;".as_slice(), b"beta=two;".as_slice()],
                    vec![b"".as_slice(), b"alpha=one;", b"", b"beta=two;", b""],
                ] {
                    let compressed = members(&parts);
                    let mut headers = compressed_headers(compressed.len());
                    headers.insert(CONTENT_ENCODING, encoding.parse().unwrap());
                    assert_eq!(
                        decode_content_encoding(&headers, &compressed),
                        Some(b"alpha=one;beta=two;".to_vec()),
                        "{encoding} with {} members",
                        parts.len()
                    );
                }
            }
        }

        #[test]
        fn binary_capture_preserves_all_decoded_bytes_and_wire_size() {
            let compressed = members(&[&[0, 255], &[128, 10]]);
            let mut headers = compressed_headers(compressed.len());
            headers.insert(CONTENT_TYPE, "application/octet-stream".parse().unwrap());
            let record = MessageRecord::from_headers_and_body(&headers, &compressed, 1024);
            assert_eq!(record.body_bytes(), vec![0, 255, 128, 10]);
            assert_eq!(record.body_encoding, BodyEncoding::Base64);
            assert_eq!(record.body_size, compressed.len());
            assert_eq!(record.decoded_body_size, Some(4));
            assert!(record.content_decoded);
            assert!(!record.preview_truncated);
        }

        #[test]
        fn preview_cap_and_reuse_metadata_apply_to_the_full_decoded_body() {
            let compressed = members(&[b"abc", b"defghi"]);
            let headers = compressed_headers(compressed.len());
            let record = MessageRecord::from_headers_and_body(&headers, &compressed, 5);
            assert_eq!(record.body_preview, "abcde");
            assert_eq!(record.body_size, compressed.len());
            assert_eq!(record.decoded_body_size, Some(9));
            assert!(record.preview_truncated);
            assert!(record.content_decoded);
            let editable = EditableRequest::from_message_record(
                "http",
                "example.com",
                "POST",
                "/fixture",
                &record,
            );
            assert_eq!(editable.body, "abcde");
            assert!(editable.preview_truncated);
            assert!(editable.headers.iter().all(|header| {
                !header.name.eq_ignore_ascii_case("content-encoding")
                    && !header.name.eq_ignore_ascii_case("content-length")
            }));
        }

        #[test]
        fn stacked_encoding_decodes_members_at_each_stage() {
            let inner_members = members(&[b"alpha=one;", b"beta=two;"]);
            let inner = gzip(b"alpha=one;beta=two;");
            let split = inner.len() / 2;
            for compressed in [
                gzip(&inner_members),
                members(&[&inner[..split], &inner[split..]]),
            ] {
                let mut headers = compressed_headers(compressed.len());
                headers.insert(CONTENT_ENCODING, "gzip, gzip".parse().unwrap());
                assert_eq!(
                    decode_content_encoding(&headers, &compressed),
                    Some(b"alpha=one;beta=two;".to_vec())
                );
            }
        }

        #[test]
        fn aggregate_limit_rejects_later_member_output() {
            let compressed = members(&[b"alpha", b"beta"]);
            let headers = compressed_headers(compressed.len());
            for limit in [5, 8] {
                assert!(decode_content_encoding_limited(&headers, &compressed, limit).is_none());
            }
        }

        #[test]
        fn aggregate_limit_accepts_exact_total_and_empty_members() {
            let compressed = members(&[b"alpha", b"", b"beta", b""]);
            let headers = compressed_headers(compressed.len());
            assert_eq!(
                decode_content_encoding_limited(&headers, &compressed, 9),
                Some(b"alphabeta".to_vec())
            );
            let empty = members(&[b"", b""]);
            assert_eq!(
                decode_content_encoding_limited(&headers, &empty, 0),
                Some(Vec::new())
            );
        }

        #[test]
        fn aggregate_limit_applies_to_intermediate_stacked_stage() {
            let inner = members(&[b"alpha", b"beta"]);
            let split = inner.len() / 2;
            let compressed = members(&[&inner[..split], &inner[split..]]);
            let mut headers = compressed_headers(compressed.len());
            headers.insert(CONTENT_ENCODING, "gzip, gzip".parse().unwrap());
            assert!(
                decode_content_encoding_limited(&headers, &compressed, inner.len() - 1).is_none()
            );
            assert_eq!(
                decode_content_encoding_limited(&headers, &compressed, inner.len()),
                Some(b"alphabeta".to_vec())
            );
        }

        #[test]
        fn corrupt_truncated_or_trailing_later_member_never_publishes_a_prefix() {
            for compressed in invalid_later_members() {
                let headers = compressed_headers(compressed.len());
                assert!(decode_content_encoding(&headers, &compressed).is_none());
            }
        }

        #[test]
        fn invalid_later_member_preserves_opaque_body_and_entity_headers() {
            for compressed in invalid_later_members() {
                let headers = compressed_headers(compressed.len());
                let record = MessageRecord::from_headers_and_body(&headers, &compressed, 1024);
                assert!(!record.content_decoded);
                assert_eq!(record.decoded_body_size, None);
                assert_eq!(record.body_size, compressed.len());
                assert!(!record.preview_truncated);
                assert_eq!(record.body_bytes(), compressed);
                let request = EditableRequest::from_headers_and_body(
                    "http",
                    "example.com",
                    "POST",
                    "/fixture",
                    &headers,
                    &compressed,
                );
                let response =
                    EditableResponse::from_status_headers_body(200, &headers, &compressed);
                let reused = EditableRequest::from_message_record(
                    "http",
                    "example.com",
                    "POST",
                    "/fixture",
                    &record,
                );
                for (body, retained_headers) in [
                    (request.body_bytes(), request.headers),
                    (response.body_bytes(), response.headers),
                    (reused.body_bytes(), reused.headers),
                ] {
                    assert_eq!(body, compressed);
                    assert!(retained_headers.iter().any(|header| {
                        header.name.eq_ignore_ascii_case("content-encoding")
                            && header.value == "gzip"
                    }));
                    assert!(retained_headers.iter().any(|header| {
                        header.name.eq_ignore_ascii_case("content-length")
                            && header.value == compressed.len().to_string()
                    }));
                }
            }
        }

        // The row of such an answer had nothing but its compressed bytes.
        #[test]
        fn an_answer_is_opened_as_far_as_it_goes() {
            use std::io::Write;
            // Zstandard gives a block of 128 KiB or nothing.
            let text: String = (0..20_000)
                .map(|at| format!("{at}: {:x}\n", at * 7919))
                .collect();
            let raw = text.as_bytes();
            let written = |mut to: Box<dyn Write + '_>| to.write_all(raw).unwrap();
            let (mut zlib, mut deflate) = (Vec::new(), Vec::new());
            let level = flate2::Compression::default();
            written(Box::new(flate2::write::ZlibEncoder::new(&mut zlib, level)));
            written(Box::new(flate2::write::DeflateEncoder::new(
                &mut deflate,
                level,
            )));
            let mut brotli = Vec::new();
            written(Box::new(brotli::CompressorWriter::new(
                &mut brotli,
                4096,
                5,
                18,
            )));
            let zstd = zstd::stream::encode_all(raw, 3).unwrap();
            let half = raw.len() / 2;
            let two_frames = [&raw[..half], &raw[half..]]
                .map(|part| zstd::stream::encode_all(part, 3).unwrap())
                .concat();
            let twice = gzip(&gzip(raw));
            for (encoding, body) in [
                ("gzip", gzip(raw)),
                ("gzip", members(&[&raw[..half], &raw[half..]])),
                ("gzip, gzip", twice),
                ("deflate", zlib),
                ("deflate", deflate),
                ("br", brotli),
                ("zstd", zstd),
                ("zstd", two_frames),
            ] {
                let mut headers = compressed_headers(body.len());
                headers.insert(CONTENT_ENCODING, encoding.parse().unwrap());
                let opened = |body: &[u8], whole| {
                    MessageRecord::from_answer(&headers, body, body.len(), 1 << 20, whole)
                };
                let (good, note) = opened(&body, true);
                assert_eq!((good.body_preview.as_str(), note), (text.as_str(), None));
                assert!(
                    !good.preview_truncated && good.content_decoded,
                    "{encoding}"
                );

                let cut = &body[..body.len() * 3 / 4];
                let (part, note) = opened(cut, true);
                assert!(note.expect(encoding).contains("ends early"));
                let shown = part.body_preview.len();
                assert!(
                    shown > text.len() / 4,
                    "{encoding}: {shown} of {}",
                    text.len()
                );
                assert!(text.starts_with(&part.body_preview), "{encoding}");
                assert!(part.preview_truncated && part.content_decoded);
                assert_eq!(part.body_size, cut.len());
                // The row says already that the connection broke off.
                assert_eq!(opened(cut, false).1, None);
                assert!(decode_content_encoding(&headers, cut).is_none());

                let more = [&body[..], b"\0rest"].concat();
                let (all, note) = opened(&more, true);
                assert_eq!(all.body_preview, text, "{encoding}");
                assert!(note.expect(encoding).starts_with("5 bytes come after"));
                assert!(all.preview_truncated);
                assert!(decode_content_encoding(&headers, &more).is_none());

                // What is not compressed at all stays as it came. Deflate without
                // its head and Brotli have no mark: these can begin like one.
                for plain in [
                    "not compressed",
                    r#"{"user":{"id":17,"name":"Ann","email":"ann@example.com"}}"#,
                    r#"[{"id":1,"name":"Ann"},{"id":2,"name":"Bo"}]"#,
                    r#"callback({"id":1,"name":"Ann"})"#,
                    r#""a quoted text""#,
                    "body{color:#333}\n.menu{display:none}",
                    "\n\n<!doctype html><p>Two lines before it</p>",
                    "name,email\nAnn,ann@example.com\n",
                    "1\tfalse\nname\t1\n",
                ] {
                    for whole in [true, false] {
                        let (none, note) = opened(plain.as_bytes(), whole);
                        assert_eq!((none.body_preview.as_str(), note), (plain, None));
                        assert!(!none.content_decoded, "{encoding}: {plain}");
                    }
                }
                let korean = b"{\"name\":\"\xc7\xd1\xb1\xdb\",\"id\":1,\"role\":\"admin\"}";
                let (none, note) = opened(korean, true);
                assert_eq!((none.body_bytes(), note), (korean.to_vec(), None));
            }
        }

        // It showed text up to there, and then the compressed bytes.
        #[test]
        fn an_open_answer_keeps_its_text_past_the_limit() {
            let line = b"data: one more line of an event stream\n\n";
            let raw = line.repeat(MAX_DECODED_CONTENT_BYTES / line.len() + 10);
            let mut brotli = Vec::new();
            let mut writer = brotli::CompressorWriter::new(&mut brotli, 4096, 1, 18);
            std::io::Write::write_all(&mut writer, &raw).unwrap();
            drop(writer);
            for (encoding, body) in [
                ("gzip", gzip(&raw)),
                ("deflate", zlib_deflate(&raw)),
                ("br", brotli),
                ("zstd", zstd::stream::encode_all(&raw[..], 1).unwrap()),
            ] {
                let mut headers = compressed_headers(body.len());
                headers.insert(CONTENT_ENCODING, encoding.parse().unwrap());
                let opened =
                    |whole| MessageRecord::from_answer(&headers, &body, body.len(), 1000, whole);
                let (open, note) = opened(false);
                assert!(open.body_preview.as_bytes() == &raw[..1000], "{encoding}");
                assert!(note.is_none() && open.content_decoded && open.preview_truncated);
                // A source map of this size is read from its compressed bytes.
                let (whole, note) = opened(true);
                assert!(note.is_none() && !whole.content_decoded, "{encoding}");
                assert!(whole.body_bytes() == body[..body.len().min(1000)]);
            }
        }

        // The body comes from the server: a loop without an end would hold the proxy.
        #[test]
        fn a_damaged_answer_always_comes_to_an_end() {
            let raw = b"some text, some text and some more text";
            let zstd = zstd::stream::encode_all(&raw[..], 3).unwrap();
            // A frame that holds nothing for the reader.
            let skipped = [&[0x50, 0x2a, 0x4d, 0x18, 0, 0, 0, 0][..], &zstd].concat();
            let mut brotli = Vec::new();
            let mut writer = brotli::CompressorWriter::new(&mut brotli, 4096, 5, 18);
            std::io::Write::write_all(&mut writer, raw).unwrap();
            drop(writer);
            let mut zlib = Vec::new();
            let level = flate2::Compression::default();
            let mut writer = flate2::write::ZlibEncoder::new(&mut zlib, level);
            std::io::Write::write_all(&mut writer, raw).unwrap();
            drop(writer);
            for (encoding, body) in [
                ("gzip", members(&[raw, raw])),
                ("zstd", [&zstd[..], &zstd].concat()),
                ("zstd", skipped),
                ("br", brotli),
                ("deflate", zlib),
            ] {
                for at in 0..body.len() {
                    let _ = open_single_encoding(encoding, &body[..at], 4096);
                    for value in [0, 1, 0x7f, 0x80, 0xff] {
                        let mut damaged = body.clone();
                        damaged[at] = value;
                        let _ = open_single_encoding(encoding, &damaged, 4096);
                    }
                }
            }
        }

        #[test]
        fn ordinary_empty_and_invalid_first_member_controls_are_unchanged() {
            for raw in [b"ordinary".as_slice(), b"".as_slice()] {
                let compressed = gzip(raw);
                let headers = compressed_headers(compressed.len());
                assert_eq!(
                    decode_content_encoding(&headers, &compressed),
                    Some(raw.to_vec())
                );
            }
            let compressed = gzip(b"ordinary");
            let headers = compressed_headers(compressed.len());
            assert!(
                decode_content_encoding(&headers, &compressed[..compressed.len() - 1]).is_none()
            );
            assert!(decode_content_encoding(&headers, b"not gzip").is_none());
            assert!(decode_content_encoding(&headers, b"").is_none());
        }
    }

    #[test]
    fn message_record_decodes_gzip_preview_but_keeps_wire_size() {
        let raw = br#"{"ok":true}"#;
        let compressed = gzip(raw);
        let headers = compressed_headers(compressed.len());

        let record = MessageRecord::from_headers_and_body(&headers, &compressed, 1024);

        assert_eq!(record.body_preview, String::from_utf8_lossy(raw));
        assert_eq!(record.body_encoding, BodyEncoding::Utf8);
        assert_eq!(record.body_size, compressed.len());
        assert_eq!(record.decoded_body_size, Some(raw.len()));
        assert!(!record.preview_truncated);
        assert!(record.content_decoded);
    }

    #[test]
    fn content_encoding_decode_respects_decoded_size_limit() {
        let raw = b"hello";
        let compressed = gzip(raw);
        let headers = compressed_headers(compressed.len());

        assert!(decode_content_encoding_limited(&headers, &compressed, raw.len()).is_some());
        assert!(decode_content_encoding_limited(&headers, &compressed, raw.len() - 1).is_none());

        let record = MessageRecord::from_headers_and_body(&headers, &compressed, 8);
        assert!(record.content_decoded);
        assert_eq!(record.decoded_body_size, Some(raw.len()));
    }

    #[test]
    fn message_record_decodes_zlib_wrapped_deflate() {
        let raw = br#"{"ok":"deflate"}"#;
        let compressed = zlib_deflate(raw);
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, "application/json".parse().unwrap());
        headers.insert(CONTENT_ENCODING, "deflate".parse().unwrap());
        headers.insert(
            CONTENT_LENGTH,
            compressed.len().to_string().parse().unwrap(),
        );

        let record = MessageRecord::from_headers_and_body(&headers, &compressed, 1024);

        assert_eq!(record.body_preview, String::from_utf8_lossy(raw));
        assert_eq!(record.body_size, compressed.len());
        assert_eq!(record.decoded_body_size, Some(raw.len()));
        assert!(record.content_decoded);
    }

    #[test]
    fn message_record_decodes_stacked_content_encodings() {
        let raw = br#"{"ok":"stacked"}"#;
        let compressed = gzip(&gzip(raw));
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, "application/json".parse().unwrap());
        headers.insert(CONTENT_ENCODING, "gzip, gzip".parse().unwrap());
        headers.insert(
            CONTENT_LENGTH,
            compressed.len().to_string().parse().unwrap(),
        );

        let record = MessageRecord::from_headers_and_body(&headers, &compressed, 1024);

        assert_eq!(record.body_preview, String::from_utf8_lossy(raw));
        assert_eq!(record.body_size, compressed.len());
        assert_eq!(record.decoded_body_size, Some(raw.len()));
        assert!(record.content_decoded);
    }

    #[test]
    fn message_record_text_preview_does_not_split_utf8_codepoint() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, "text/plain".parse().unwrap());

        let record = MessageRecord::from_headers_and_body(&headers, "ab😀cd".as_bytes(), 4);

        assert_eq!(record.body_preview, "ab");
        assert_eq!(record.body_encoding, BodyEncoding::Utf8);
        assert!(record.preview_truncated);
    }

    #[test]
    fn message_record_accepts_legacy_missing_body_metadata() {
        let record: MessageRecord = serde_json::from_value(serde_json::json!({
            "headers": [{ "name": "host", "value": "example.com" }]
        }))
        .expect("legacy message record should deserialize");

        assert_eq!(record.body_preview, "");
        assert_eq!(record.body_encoding, BodyEncoding::Utf8);
        assert_eq!(record.body_size, 0);
        assert_eq!(record.decoded_body_size, None);
        assert!(!record.preview_truncated);
        assert_eq!(record.header_value("host"), Some("example.com"));
    }

    #[test]
    fn websocket_record_accepts_legacy_missing_collections_and_frame_metadata() {
        let record: WebSocketSessionRecord = serde_json::from_value(serde_json::json!({
            "id": "00000000-0000-0000-0000-00000000f001",
            "started_at": "2026-01-01T00:00:00Z",
            "scheme": "wss",
            "host": "socket.example.com",
            "path": "/stream",
            "request": { "headers": [] },
            "frames": [{
                "captured_at": "2026-01-01T00:00:01Z",
                "direction": "server_to_client",
                "kind": "text"
            }]
        }))
        .expect("legacy websocket session should deserialize");

        assert!(record.notes.is_empty());
        assert_eq!(record.summary().frame_count, 1);
        assert_eq!(record.summary().retained_frame_count, 1);
        let frame = &record.frames[0];
        assert_eq!(frame.index, 0);
        assert_eq!(frame.body_preview, "");
        assert_eq!(frame.body_encoding, BodyEncoding::Utf8);
        assert_eq!(frame.body_size, 0);
        assert!(!frame.preview_truncated);
    }

    #[test]
    fn websocket_summary_counts_zero_based_retained_tail_frames() {
        let mut record: WebSocketSessionRecord = serde_json::from_value(serde_json::json!({
            "id": "00000000-0000-0000-0000-00000000f002",
            "started_at": "2026-01-01T00:00:00Z",
            "scheme": "wss",
            "host": "socket.example.com",
            "path": "/stream",
            "request": { "headers": [] },
            "frames": []
        }))
        .expect("websocket session should deserialize");
        record.frames = [7usize, 8, 9]
            .into_iter()
            .map(|index| WebSocketFrameRecord {
                index,
                captured_at: Utc::now(),
                direction: WebSocketFrameDirection::ServerToClient,
                kind: WebSocketFrameKind::Text,
                body_preview: format!("frame-{index}"),
                body_encoding: BodyEncoding::Utf8,
                body_size: 0,
                preview_truncated: false,
            })
            .collect();

        let summary = record.summary();

        assert_eq!(summary.frame_count, 10);
        assert_eq!(summary.retained_frame_count, 3);
        assert_eq!(summary.last_frame_index, Some(9));
    }

    #[test]
    fn transaction_record_accepts_legacy_missing_kind_duration_and_notes() {
        let record: TransactionRecord = serde_json::from_value(serde_json::json!({
            "id": "00000000-0000-0000-0000-00000000b001",
            "started_at": "2026-01-01T00:00:00Z",
            "method": "GET",
            "scheme": "https",
            "host": "example.com",
            "path": "/legacy",
            "status": 200,
            "request": {
                "headers": [{ "name": "host" }],
                "body_preview": "",
                "body_encoding": "utf8"
            }
        }))
        .expect("legacy transaction record should deserialize");

        assert!(matches!(record.kind, TrafficKind::Http));
        assert_eq!(record.duration_ms, 0);
        assert!(record.notes.is_empty());
        assert_eq!(record.summary().note_count, 0);
        assert_eq!(record.request.header_value("host"), Some(""));
    }

    #[test]
    fn transaction_record_detects_websocket_upgrade_token_lists() {
        let mut headers = HeaderMap::new();
        headers.insert(UPGRADE, "h2c, websocket".parse().unwrap());
        headers.insert(CONNECTION, "keep-alive, upgrade".parse().unwrap());
        let request = MessageRecord::from_headers_and_body(&headers, &[], 1024);
        let record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "socket.example.com".to_string(),
            "/ws".to_string(),
            Some(101),
            1,
            request,
            None,
            Vec::new(),
            None,
            None,
        );

        assert!(record.is_websocket());
        assert!(record.summary().is_websocket);
    }

    #[test]
    fn transaction_record_detects_websocket_upgrade_split_connection_headers() {
        let request = MessageRecord {
            headers: vec![
                HeaderRecord {
                    name: "Upgrade".to_string(),
                    value: "websocket".to_string(),
                },
                HeaderRecord {
                    name: "Connection".to_string(),
                    value: "keep-alive".to_string(),
                },
                HeaderRecord {
                    name: "Connection".to_string(),
                    value: "Upgrade".to_string(),
                },
            ],
            body_preview: String::new(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 0,
            decoded_body_size: None,
            preview_truncated: false,
            content_type: None,
            content_decoded: false,
        };
        let record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "socket.example.com".to_string(),
            "/ws".to_string(),
            Some(101),
            1,
            request,
            None,
            Vec::new(),
            None,
            None,
        );

        assert!(record.is_websocket());
        assert!(record.summary().is_websocket);
    }

    #[test]
    fn transaction_record_does_not_treat_failed_upgrade_attempt_as_websocket() {
        let mut headers = HeaderMap::new();
        headers.insert(UPGRADE, "websocket".parse().unwrap());
        headers.insert(CONNECTION, "upgrade".parse().unwrap());
        let request = MessageRecord::from_headers_and_body(&headers, &[], 1024);
        let record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "socket.example.com".to_string(),
            "/ws".to_string(),
            Some(400),
            1,
            request,
            None,
            Vec::new(),
            None,
            None,
        );

        assert!(!record.is_websocket());
        assert!(!record.summary().is_websocket);
    }

    #[test]
    fn transaction_record_does_not_treat_status_101_alone_as_websocket() {
        let request = MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 1024);
        let record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "socket.example.com".to_string(),
            "/upgrade".to_string(),
            Some(101),
            1,
            request,
            None,
            Vec::new(),
            None,
            None,
        );

        assert!(!record.is_websocket());
        assert!(!record.summary().is_websocket);
    }

    #[test]
    fn editable_request_from_compressed_body_sanitizes_decoded_entity_headers() {
        let raw = br#"{"ok":true}"#;
        let compressed = gzip(raw);
        let headers = compressed_headers(compressed.len());

        let request = EditableRequest::from_headers_and_body(
            "https",
            "example.com",
            "POST",
            "/submit",
            &headers,
            &compressed,
        );

        assert_eq!(request.body, String::from_utf8_lossy(raw));
        assert!(request
            .headers
            .iter()
            .all(|h| !h.name.eq_ignore_ascii_case("content-encoding")));
        assert!(request
            .headers
            .iter()
            .all(|h| !h.name.eq_ignore_ascii_case("content-length")));
    }

    #[test]
    fn editable_request_from_decoded_message_sanitizes_entity_headers() {
        let raw = br#"{"ok":true}"#;
        let compressed = gzip(raw);
        let headers = compressed_headers(compressed.len());
        let message = MessageRecord::from_headers_and_body(&headers, &compressed, 1024);

        let request = EditableRequest::from_message_record(
            "https",
            "example.com",
            "POST",
            "/submit",
            &message,
        );

        assert_eq!(request.body, String::from_utf8_lossy(raw));
        assert!(request
            .headers
            .iter()
            .all(|h| !h.name.eq_ignore_ascii_case("content-encoding")));
        assert!(request
            .headers
            .iter()
            .all(|h| !h.name.eq_ignore_ascii_case("content-length")));
    }

    #[test]
    fn editable_request_preserves_invalid_utf8_text_body_as_base64() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, "text/plain".parse().unwrap());

        let request = EditableRequest::from_headers_and_body(
            "https",
            "example.com",
            "POST",
            "/upload",
            &headers,
            &[0xff],
        );

        assert_eq!(request.body_encoding, BodyEncoding::Base64);
        assert_eq!(request.try_body_bytes().unwrap(), vec![0xff]);
    }

    #[test]
    fn editable_response_preserves_invalid_utf8_text_body_as_base64() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, "text/plain".parse().unwrap());

        let response = EditableResponse::from_status_headers_body(200, &headers, &[0xff]);

        assert_eq!(response.body_encoding, BodyEncoding::Base64);
        assert_eq!(response.try_body_bytes().unwrap(), vec![0xff]);
    }

    #[test]
    fn editable_response_from_compressed_body_sanitizes_decoded_entity_headers() {
        let raw = br#"{"ok":true}"#;
        let compressed = gzip(raw);
        let headers = compressed_headers(compressed.len());

        let response = EditableResponse::from_status_headers_body(200, &headers, &compressed);

        assert_eq!(response.body, String::from_utf8_lossy(raw));
        assert!(response
            .headers
            .iter()
            .all(|h| !h.name.eq_ignore_ascii_case("content-encoding")));
        assert!(response
            .headers
            .iter()
            .all(|h| !h.name.eq_ignore_ascii_case("content-length")));
    }

    #[test]
    fn multiple_content_encoding_headers_and_identity_decode_in_order() {
        let mut inner = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut inner, b"layered payload").unwrap();
        let once = inner.finish().unwrap();

        let mut outer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut outer, &once).unwrap();
        let twice = outer.finish().unwrap();

        let mut headers = HeaderMap::new();
        headers.append(
            http::header::CONTENT_ENCODING,
            http::HeaderValue::from_static("gzip"),
        );
        headers.append(
            http::header::CONTENT_ENCODING,
            http::HeaderValue::from_static("gzip, identity"),
        );

        let record = MessageRecord::from_headers_and_body(&headers, &twice, 4096);
        assert!(record.content_decoded);
        assert_eq!(record.body_preview, "layered payload");

        let mut identity_only = HeaderMap::new();
        identity_only.insert(
            http::header::CONTENT_ENCODING,
            http::HeaderValue::from_static("identity"),
        );
        let plain = MessageRecord::from_headers_and_body(&identity_only, b"plain", 4096);
        assert!(!plain.content_decoded);
        assert_eq!(plain.body_preview, "plain");
    }

    #[test]
    fn nul_byte_and_grpc_web_json_bodies_stay_base64() {
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/octet-stream"),
        );
        let with_nul = MessageRecord::from_headers_and_body(&headers, b"abc\x00def", 4096);
        assert_eq!(with_nul.body_encoding, BodyEncoding::Base64);

        let mut grpc_headers = HeaderMap::new();
        grpc_headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/grpc-web+json"),
        );
        let grpc =
            MessageRecord::from_headers_and_body(&grpc_headers, b"\x00\x00\x00\x00\x02{}", 4096);
        assert_eq!(grpc.body_encoding, BodyEncoding::Base64);
    }
}
