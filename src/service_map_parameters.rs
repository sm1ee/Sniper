//! The parameters one endpoint was called with, read on request from its newest
//! retained rows: query string pairs, and form, JSON or multipart body fields.
//! Burp's Analyze target lists parameters the same way, by name with the values
//! it saw.
use std::collections::{BTreeMap, BTreeSet};

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{model::BodyEncoding, session::BodyLocator};

/// Newest matching rows read per request.
pub const MAX_ROWS: usize = 200;
pub const MAX_PARAMETERS: usize = 200;
pub const MAX_EXAMPLES: usize = 3;
pub const MAX_EXAMPLE_CHARS: usize = 80;
/// Body bytes parsed per row; a longer body is parsed from its start.
pub const MAX_BODY_BYTES: usize = 64 * 1024;

/// Newest rows of the endpoint's path whose answers are read for what no
/// request sends.
pub const MAX_ANSWERS: usize = 50;
pub const MAX_RETURNED: usize = 50;
/// A longer value is a part of the page's data, and no field to set.
const MAX_RETURNED_VALUE_BYTES: usize = 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct EndpointParameter {
    pub name: String,
    /// `query`, `form`, `json` or `multipart`.
    pub location: String,
    /// Rows that carried it, counted once per row.
    pub rows: usize,
    /// Distinct values as seen. One longer than `MAX_EXAMPLE_CHARS` is cut
    /// there and ends with an ellipsis.
    pub examples: Vec<String>,
    /// The type every value read of a query or form field fits, for the API
    /// docs. The examples are the newest few and say nothing of the rest.
    #[serde(skip)]
    pub text_type: Option<&'static str>,
}

/// The type one text value reads as. A leading zero (`007`) marks a code rather
/// than a number.
pub(crate) fn text_type(value: &str) -> &'static str {
    let coded = value.len() > 1 && value.starts_with('0') && value.as_bytes()[1].is_ascii_digit();
    if !coded && value.parse::<i64>().is_ok() {
        "integer"
    } else if !coded && value.parse::<f64>().is_ok_and(f64::is_finite) {
        "number"
    } else if value == "true" || value == "false" {
        "boolean"
    } else {
        "string"
    }
}

/// The type the values of both fit.
pub(crate) fn wider_type(a: &'static str, b: &'static str) -> &'static str {
    match (a, b) {
        _ if a == b => a,
        ("integer", "number") | ("number", "integer") => "number",
        _ => "string",
    }
}

/// A field that the JSON answers for a path have and no request to it sent.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ReturnedField {
    pub name: String,
    /// Answers that had it.
    pub rows: usize,
    /// As the newest of them had it.
    pub value: serde_json::Value,
    /// The same as JSON text. The window reads a number as a double, and an ID
    /// of 64 bits comes out as another one.
    #[serde(default)]
    pub text: String,
    /// It stood beside an object that the requests send, as `user` in
    /// `{"user": {…}}`, and not in it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub beside_wrapper: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EndpointParameters {
    pub schema_version: u32,
    pub session_id: Uuid,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    pub origin: String,
    pub method: String,
    pub path: String,
    /// Matching rows read, newest first.
    pub rows: usize,
    /// More rows matched than were read.
    pub more_rows: bool,
    pub parameters: Vec<EndpointParameter>,
    pub omitted_parameters: usize,
    /// Retained rows whose body was not read once `MAX_TOTAL_BODY_BYTES` were;
    /// their query strings still count.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unread_bodies: usize,
    /// For a POST, PUT or PATCH: what its server may take although no request
    /// of the session sends it, the most often returned first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub returned: Vec<ReturnedField>,
    /// The newest request to the endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest: Option<Uuid>,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl EndpointParameters {
    pub fn new(session_id: Uuid, origin: String, method: String, path: String) -> Self {
        Self {
            schema_version: 1,
            session_id,
            available: true,
            reasons: Vec::new(),
            origin,
            method,
            path,
            rows: 0,
            more_rows: false,
            parameters: Vec::new(),
            omitted_parameters: 0,
            unread_bodies: 0,
            returned: Vec::new(),
            newest: None,
        }
    }

    pub fn unavailable(
        session_id: Uuid,
        origin: String,
        method: String,
        path: String,
        reason: &str,
    ) -> Self {
        Self {
            available: false,
            reasons: vec![reason.into()],
            ..Self::new(session_id, origin, method, path)
        }
    }
}

/// A serialized row larger than this is not read.
pub const MAX_ROW_BYTES: usize = 2 * 1024 * 1024;
/// Serialized retained rows read per request, so an upload endpoint's newest
/// 200 rows cannot mean hundreds of megabytes.
pub const MAX_TOTAL_BODY_BYTES: usize = 32 * 1024 * 1024;

// Only the request body is kept; serde skips every other field of the row.
#[derive(Deserialize)]
struct DiskRequestRow {
    id: Uuid,
    #[serde(default)]
    request: Option<DiskRequest>,
}

#[derive(Deserialize)]
struct DiskRow {
    id: Uuid,
    #[serde(default)]
    request: Option<DiskRequest>,
    #[serde(default)]
    response: Option<DiskRequest>,
}

#[derive(Deserialize)]
struct DiskRequest {
    #[serde(default)]
    body_preview: String,
    #[serde(default)]
    body_encoding: BodyEncoding,
    #[serde(default)]
    content_type: Option<String>,
}

/// Extracts a bounded UTF-8 view of a request body for parameter discovery.
/// UTF-8 bodies are sliced directly; `multipart/form-data` bodies stored as
/// Base64 (e.g. file uploads with binary parts) decode a bounded prefix lossily
/// so multipart field names are still discovered.
pub(crate) fn decode_parameter_body(
    body_preview: &str,
    body_encoding: &BodyEncoding,
    content_type: Option<&str>,
) -> Option<String> {
    match body_encoding {
        BodyEncoding::Utf8 => {
            let mut end = body_preview.len().min(MAX_BODY_BYTES);
            while !body_preview.is_char_boundary(end) {
                end -= 1;
            }
            Some(body_preview[..end].to_string())
        }
        BodyEncoding::Base64 => {
            let is_multipart = content_type.is_some_and(|ct| {
                ct.trim()
                    .to_ascii_lowercase()
                    .starts_with("multipart/form-data")
            });
            if !is_multipart {
                return None;
            }
            use base64::Engine;
            // Decode a bounded base64 prefix (4 base64 chars -> 3 raw bytes).
            let max_b64_chars = (MAX_BODY_BYTES / 3 + 1) * 4;
            // Bytes, not text: as text a damaged body's byte past ASCII took
            // two, and the cut to whole quanta below could fall inside it and
            // panic.
            let cleaned: Vec<u8> = body_preview
                .bytes()
                .filter(|b| !b.is_ascii_whitespace())
                .take(max_b64_chars)
                .collect();
            let usable_len = (cleaned.len() / 4) * 4;
            if usable_len == 0 {
                return Some(String::new());
            }
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(&cleaned[..usable_len])
                .ok()?;
            let len = decoded.len().min(MAX_BODY_BYTES);
            // One byte for each unreadable sequence. A lossy read's U+FFFD
            // takes three, so a binary part grew past the 64 KiB that
            // `ParameterTally::add_row` parses and hid the fields after it.
            // ponytail: a U+FFFD the body really holds becomes `?` too.
            Some(String::from_utf8_lossy(&decoded[..len]).replace('\u{FFFD}', "?"))
        }
    }
}

/// One retained row's request body, or None when it cannot be shown to be this
/// record's readable body.
pub(crate) fn read_request_body(
    file: &mut File,
    locator: BodyLocator,
    record_id: Uuid,
) -> Option<String> {
    let row: DiskRequestRow = read_row(file, locator)?;
    let request = row.request?;
    if row.id != record_id {
        return None;
    }
    Some(
        decode_parameter_body(
            &request.body_preview,
            &request.body_encoding,
            request.content_type.as_deref(),
        )
        .unwrap_or_default(),
    )
}

fn read_row<T: serde::de::DeserializeOwned>(file: &mut File, locator: BodyLocator) -> Option<T> {
    let len = locator.len as usize;
    if len == 0 || len > MAX_ROW_BYTES {
        return None;
    }
    file.seek(SeekFrom::Start(locator.offset)).ok()?;
    let mut bytes = vec![0u8; len];
    file.read_exact(&mut bytes).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// One retained row's request body, and its response body as it is.
pub(crate) fn read_bodies(
    file: &mut File,
    locator: BodyLocator,
    record_id: Uuid,
) -> Option<(String, String)> {
    let row: DiskRow = read_row(file, locator)?;
    let request = row.request.filter(|_| row.id == record_id)?;
    let sent = decode_parameter_body(
        &request.body_preview,
        &request.body_encoding,
        request.content_type.as_deref(),
    );
    let answered = row.response.map(|response| response.body_preview);
    Some((sent.unwrap_or_default(), answered.unwrap_or_default()))
}

/// One matching row: its query, and its body or where to read it.
pub(crate) struct ParameterRow {
    pub key: crate::service_map::EvidenceKey,
    pub query: Option<String>,
    pub content_type: Option<String>,
    pub body: Option<String>,
    pub locator: Option<BodyLocator>,
}

#[derive(Default)]
pub(crate) struct ParameterTally {
    by_key: BTreeMap<(&'static str, String), (usize, Vec<String>, Option<&'static str>)>,
    // Keep parsed JSON types separately from the bounded, unquoted UI examples.
    // A numeric-looking string and a number can have identical display text.
    json_types: BTreeMap<String, BTreeSet<&'static str>>,
    named_only: bool,
}

impl ParameterTally {
    /// For a document that leaves the session (OpenAPI): a query or form
    /// segment with no `=` is a bare value, and `?eyJhbGciOi…` would make a
    /// session token a parameter name.
    pub(crate) fn named_only() -> Self {
        Self {
            named_only: true,
            ..Self::default()
        }
    }

    /// One row's parameters. A name counts once per row and location.
    pub(crate) fn add_row(&mut self, query: Option<&str>, content_type: Option<&str>, body: &str) {
        let named_only = self.named_only;
        let parse = |text: &str| {
            text.split('&')
                .filter(|segment| !named_only || segment.contains('='))
                .flat_map(|segment| url::form_urlencoded::parse(segment.as_bytes()))
                .map(|(name, value)| (name.into_owned(), value.into_owned()))
                .collect::<Vec<_>>()
        };
        let mut pairs: Vec<(&'static str, String, Option<String>)> = Vec::new();
        if let Some(query) = query.filter(|query| !query.is_empty()) {
            for (name, value) in parse(query) {
                pairs.push(("query", name, Some(value)));
            }
        }
        let content_type = content_type.unwrap_or("");
        let location = body_parameter_location(content_type);
        let mut end = body.len().min(MAX_BODY_BYTES);
        while !body.is_char_boundary(end) {
            end -= 1;
        }
        let body = &body[..end];
        if !body.is_empty() {
            if location == Some("form") {
                for (name, value) in parse(body) {
                    pairs.push(("form", name, Some(value)));
                }
            } else if location == Some("json") {
                if let Ok(serde_json::Value::Object(fields)) = serde_json::from_str(body) {
                    for (name, value) in fields {
                        let kind = match &value {
                            serde_json::Value::Null => "null",
                            serde_json::Value::Bool(_) => "boolean",
                            serde_json::Value::Number(number)
                                if number.is_i64() || number.is_u64() =>
                            {
                                "integer"
                            }
                            serde_json::Value::Number(_) => "number",
                            serde_json::Value::String(_) => "string",
                            serde_json::Value::Array(_) => "array",
                            serde_json::Value::Object(_) => "object",
                        };
                        self.json_types
                            .entry(name.clone())
                            .or_default()
                            .insert(kind);
                        let value = match value {
                            serde_json::Value::String(text) => text,
                            other => other.to_string(),
                        };
                        pairs.push(("json", name, Some(value)));
                    }
                }
            } else if location == Some("multipart") {
                for name in multipart_field_names(content_type, body) {
                    pairs.push(("multipart", name, None));
                }
            }
        }
        let mut seen = BTreeSet::new();
        for (location, name, value) in pairs {
            let entry = self.by_key.entry((location, name.clone())).or_default();
            if seen.insert((location, name)) {
                entry.0 += 1;
            }
            if let Some(value) = value {
                if location != "json" {
                    let kind = text_type(&value);
                    entry.2 = Some(entry.2.map_or(kind, |known| wider_type(known, kind)));
                }
                let value = match value.char_indices().nth(MAX_EXAMPLE_CHARS) {
                    Some((end, _)) => format!("{}…", &value[..end]),
                    None => value,
                };
                if entry.1.len() < MAX_EXAMPLES && !entry.1.contains(&value) {
                    entry.1.push(value);
                }
            }
        }
    }

    pub(crate) fn json_types(&self) -> BTreeMap<String, BTreeSet<&'static str>> {
        self.json_types.clone()
    }

    /// Query first, then bodies; the most frequent first within each.
    pub(crate) fn finish(self) -> (Vec<EndpointParameter>, usize) {
        let order = |location: &str| {
            ["query", "form", "json", "multipart"]
                .iter()
                .position(|item| *item == location)
        };
        let mut parameters: Vec<_> = self
            .by_key
            .into_iter()
            .map(
                |((location, name), (rows, examples, text_type))| EndpointParameter {
                    name,
                    location: location.into(),
                    rows,
                    examples,
                    text_type,
                },
            )
            .collect();
        parameters.sort_by(|a, b| {
            (order(&a.location), std::cmp::Reverse(a.rows), &a.name).cmp(&(
                order(&b.location),
                std::cmp::Reverse(b.rows),
                &b.name,
            ))
        });
        let omitted = parameters.len().saturating_sub(MAX_PARAMETERS);
        parameters.truncate(MAX_PARAMETERS);
        (parameters, omitted)
    }
}

/// The names that the requests to a path sent, and its JSON answers.
#[derive(Default)]
pub(crate) struct ReturnedTally {
    sent: BTreeSet<String>,
    /// Those of them that were sent with an object.
    wrappers: BTreeSet<String>,
    answers: Vec<serde_json::Value>,
}

impl ReturnedTally {
    pub(crate) fn sent(&mut self, query: Option<&str>, content_type: Option<&str>, body: &str) {
        let mut tally = ParameterTally::default();
        tally.add_row(query, content_type, body);
        self.sent.extend(tally.by_key.into_keys().map(|key| key.1));
        // `{"user": {"name": …}}` sends the name too.
        if let Ok(serde_json::Value::Object(fields)) = serde_json::from_str(body) {
            for (name, value) in fields {
                if let serde_json::Value::Object(fields) = value {
                    self.sent.extend(fields.into_iter().map(|field| field.0));
                    self.wrappers.insert(name);
                }
            }
        }
    }

    /// The newest first.
    pub(crate) fn answered(&mut self, body: &str) {
        self.answers.extend(serde_json::from_str(body));
    }

    pub(crate) fn finish(self) -> Vec<ReturnedField> {
        use serde_json::{Map, Value};
        fn objects(value: &Value) -> Vec<&Map<String, Value>> {
            match value {
                Value::Object(fields) => vec![fields],
                Value::Array(items) => items.iter().take(20).filter_map(Value::as_object).collect(),
                _ => Vec::new(),
            }
        }
        let read = |value| {
            let mut fields: BTreeMap<&str, &Value> = BTreeMap::new();
            for object in objects(value) {
                for (name, value) in object {
                    fields.entry(name).or_insert(value);
                }
            }
            let known = fields.keys().filter(|name| self.sent.contains(**name));
            (known.count(), fields)
        };
        let is_wrapper = |name: &str| self.wrappers.contains(name);
        let mut found: BTreeMap<&str, (usize, &Value, bool)> = BTreeMap::new();
        for answer in &self.answers {
            // What was asked about is the object with the most of the names
            // that were sent: the answer, or what a wrapper of it has.
            let whole = read(answer);
            let parts: Vec<_> = (answer.as_object().into_iter().flatten())
                .map(|(name, value)| (name, read(value)))
                .collect();
            let most = (parts.iter().map(|part| part.1 .0)).fold(whole.0, usize::max);
            if most == 0 {
                continue;
            }
            // `{"user": {"name": …}}` has one name of each. That is about the
            // user, and about what stands beside it.
            let mut known = whole.1.keys().filter(|name| self.sent.contains(**name));
            let both = known.all(|name| is_wrapper(name));
            let part = (parts.into_iter()).find(|(name, (known, _))| {
                *known == most && (whole.0 < most || both && is_wrapper(name))
            });
            let about = part.map(|part| part.1).into_iter().chain([whole]);
            let mut fields = BTreeMap::new();
            for (_, object) in about.filter(|it| it.0 == most) {
                let beside = object.keys().any(|name| is_wrapper(name));
                for (name, value) in object {
                    fields.entry(name).or_insert((value, beside));
                }
            }
            for (name, (value, beside)) in fields {
                found.entry(name).or_insert((0, value, beside)).0 += 1;
            }
        }
        let mut returned: Vec<_> = found
            .into_iter()
            .filter(|(name, (_, value, _))| {
                !self.sent.contains(*name) && value.to_string().len() <= MAX_RETURNED_VALUE_BYTES
            })
            .map(|(name, (rows, value, beside_wrapper))| ReturnedField {
                name: name.into(),
                rows,
                value: value.clone(),
                text: value.to_string(),
                beside_wrapper,
            })
            .collect();
        returned.sort_by_key(|field| std::cmp::Reverse(field.rows));
        returned.truncate(MAX_RETURNED);
        returned
    }
}

fn is_header_token(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

/// One classifier for both extraction and the schemas that describe its fields.
/// Parameters such as a boundary or profile never select the body format.
pub(crate) fn body_parameter_location(content_type: &str) -> Option<&'static str> {
    let media = content_type.split(';').next()?.trim();
    if media.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
        Some("form")
    } else if media.eq_ignore_ascii_case("multipart/form-data") {
        Some("multipart")
    } else if media.split_once('/').is_some_and(|(kind, subtype)| {
        is_header_token(kind)
            && is_header_token(subtype)
            && (subtype.eq_ignore_ascii_case("json")
                || (subtype.len() > 5 && subtype.to_ascii_lowercase().ends_with("+json")))
    }) {
        Some("json")
    } else {
        None
    }
}

// Split parameters at their syntax boundaries, not semicolons inside quoted
// filenames. Reject incomplete/ambiguous headers rather than invent a name.
pub(crate) fn header_parameter(value: &str, wanted: &str) -> Option<String> {
    let (_, mut rest) = value.split_once(';')?;
    let mut found = None;
    loop {
        let (key, tail) = rest.trim_start_matches([' ', '\t']).split_once('=')?;
        let key = key.trim_end_matches([' ', '\t']);
        if !is_header_token(key) {
            return None;
        }
        rest = tail.trim_start_matches([' ', '\t']);
        let parameter = if let Some(quoted) = rest.strip_prefix('"') {
            let mut text = String::new();
            let mut escaped = false;
            let mut closing = None;
            for (index, ch) in quoted.char_indices() {
                if ch.is_control() {
                    return None;
                }
                if escaped {
                    text.push(ch);
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    closing = Some(index);
                    break;
                } else {
                    text.push(ch);
                }
            }
            rest = &quoted[closing? + 1..];
            text
        } else {
            let end = rest.find(';').unwrap_or(rest.len());
            let text = rest[..end].trim_end_matches([' ', '\t']);
            if !is_header_token(text) {
                return None;
            }
            let text = text.to_string();
            rest = &rest[end..];
            text
        };
        if key.eq_ignore_ascii_case(wanted) {
            if found.is_some() {
                return None;
            }
            found = Some(parameter);
        }
        rest = rest.trim_start_matches([' ', '\t']);
        if rest.is_empty() {
            return found;
        }
        rest = rest.strip_prefix(';')?;
    }
}

fn multipart_field_names(content_type: &str, body: &str) -> Vec<String> {
    let Some(boundary) = header_parameter(content_type, "boundary") else {
        return Vec::new();
    };
    // MIME boundary grammar is bounded and case-sensitive, even when quoted.
    if boundary.is_empty()
        || boundary.len() > 70
        || boundary.ends_with(' ')
        || !boundary
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"'()+_,-./:=? ".contains(&byte))
    {
        return Vec::new();
    }
    let delimiter = format!("--{boundary}");
    let closing = format!("{delimiter}--");
    let mut names = Vec::new();
    let mut in_headers = false;
    let mut headers: Vec<String> = Vec::new();
    let mut valid_headers = true;
    for line in body.split_inclusive("\r\n") {
        let Some(line) = line.strip_suffix("\r\n") else {
            break;
        };
        let boundary_line = line.trim_end_matches([' ', '\t']);
        if boundary_line == closing {
            break;
        }
        if boundary_line == delimiter {
            in_headers = true;
            headers.clear();
            valid_headers = true;
        } else if in_headers {
            if line.is_empty() {
                if valid_headers {
                    names.extend(multipart_header_name(&headers));
                }
                headers.clear();
                in_headers = false;
            } else if line.starts_with([' ', '\t']) {
                // MIME headers may fold. Unfold only while in a real part's
                // header block, never header-looking text in its payload.
                if let Some(header) = headers.last_mut() {
                    header.push(' ');
                    header.push_str(line.trim_start_matches([' ', '\t']));
                } else {
                    valid_headers = false;
                }
            } else {
                headers.push(line.to_string());
            }
        }
    }
    names
}

fn multipart_header_name(headers: &[String]) -> Option<String> {
    let mut disposition = None;
    for line in headers {
        let (header, value) = line.split_once(':')?;
        if !is_header_token(header) {
            return None;
        }
        if header.eq_ignore_ascii_case("content-disposition") {
            if disposition.is_some() {
                return None;
            }
            disposition = Some(value);
        }
    }
    let value = disposition?;
    if !value
        .split(';')
        .next()?
        .trim()
        .eq_ignore_ascii_case("form-data")
    {
        return None;
    }
    header_parameter(value, "name").filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_document_leaves_bare_values_out_of_the_parameter_names() {
        let names = |mut tally: ParameterTally| {
            tally.add_row(Some("eyJhbGciOiJub25lIn0&page=2&debug"), None, "");
            tally
                .finish()
                .0
                .into_iter()
                .map(|parameter| parameter.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(ParameterTally::named_only()), ["page"]);
        assert_eq!(
            names(ParameterTally::default()).len(),
            3,
            "the panel still lists them"
        );
    }

    // A server that binds what it gets to the object it answers with takes
    // more than the page sends.
    #[test]
    fn a_field_that_is_returned_and_never_sent_is_found() {
        let json = Some("application/json");
        let form = Some("application/x-www-form-urlencoded");
        for (why, sent, answers, expected) in [
            (
                "the object itself",
                vec![(json, r#"{"name":"A","email":"a@example.com"}"#)],
                vec![r#"{"name":"A","email":"a@example.com","role":"member","is_admin":false}"#],
                r#"is_admin=false role="member""#,
            ),
            (
                "in a wrapper, beside something else",
                vec![(json, r#"{"name":"A"}"#)],
                vec![r#"{"ok":true,"user":{"name":"A","credit":0},"links":{"self":"/me"}}"#],
                "credit=0",
            ),
            (
                "in a list",
                vec![(json, r#"{"item":7,"count":1}"#)],
                vec![r#"{"orders":[{"item":7,"count":1,"total":4200},{"item":8,"paid":true}]}"#],
                "paid=true total=4200",
            ),
            (
                "the most often returned first, as the newest had it",
                vec![(form, "name=A")],
                vec![
                    r#"{"name":"A","plan":"pro"}"#,
                    r#"{"name":"A","plan":"free","beta":true}"#,
                ],
                r#"plan="pro" beta=true"#,
            ),
            (
                "one request sent it",
                vec![
                    (json, r#"{"name":"A"}"#),
                    (json, r#"{"name":"A","plan":"pro"}"#),
                ],
                vec![r#"{"name":"A","plan":"pro"}"#],
                "",
            ),
            (
                "sent in a wrapper",
                vec![(json, r#"{"user":{"name":"A","plan":"pro"}}"#)],
                vec![r#"{"user":{"name":"A","plan":"pro","role":"member"}}"#],
                r#"role="member""#,
            ),
            (
                "the one field of a wrapper",
                vec![(json, r#"{"user":{"name":"B"}}"#)],
                vec![r#"{"user":{"id":7,"name":"B","admin":false}}"#],
                "admin=false id=7",
            ),
            (
                "beside an object that was sent, and in it",
                vec![(json, r#"{"preferences":{"theme":"dark"}}"#)],
                vec![r#"{"name":"A","preferences":{"theme":"dark","beta":1},"role":"member"}"#],
                r#"beta=1 +name="A" +role="member""#,
            ),
            (
                "that object is one name of many",
                vec![
                    (json, r#"{"preferences":{"theme":"dark"}}"#),
                    (json, r#"{"name":"A"}"#),
                ],
                vec![r#"{"name":"A","preferences":{"theme":"dark"},"role":"member"}"#],
                r#"+role="member""#,
            ),
            // The server takes `{"user": {…}}` and answers with the user.
            (
                "without the wrapper",
                vec![(json, r#"{"user":{"name":"B"}}"#)],
                vec![r#"{"id":7,"name":"B","admin":false}"#],
                "admin=false id=7",
            ),
            (
                "one name in both, and another object with the name that was sent",
                vec![(json, r#"{"user":{"name":"B"}}"#)],
                vec![r#"{"id":1,"team":{"name":"C","size":3},"user":{"id":7,"name":"B"}}"#],
                r#"id=7 +team={"name":"C","size":3}"#,
            ),
            // The answer is about something else than what was sent.
            (
                "a sign-in",
                vec![(json, r#"{"user":"a","password":"b"}"#)],
                vec![r#"{"token":"c","expires":3600}"#],
                "",
            ),
            (
                "numbers of 64 bits",
                vec![(json, r#"{"name":"A"}"#)],
                vec![r#"{"name":"A","id":1766580123456789013,"rate":1.0}"#],
                "id=1766580123456789013 rate=1.0",
            ),
            (
                "no JSON",
                vec![(json, r#"{"name":"A"}"#)],
                vec!["<p>name</p>", "", r#""name""#, r#"["name"]"#],
                "",
            ),
        ] {
            let mut tally = ReturnedTally::default();
            for (kind, body) in sent {
                tally.sent(None, kind, body);
            }
            for answer in answers {
                tally.answered(answer);
            }
            let found: Vec<_> = (tally.finish().iter())
                .map(|it| {
                    let beside = if it.beside_wrapper { "+" } else { "" };
                    format!("{beside}{}={}", it.name, it.text)
                })
                .collect();
            assert_eq!(found.join(" "), expected, "{why}");
        }
        // A list of the account's orders is no field that a request would set.
        let mut tally = ReturnedTally::default();
        tally.sent(Some("name=A"), None, "");
        let orders = vec![1; 2_000];
        tally.answered(&serde_json::json!({"name": "A", "orders": orders}).to_string());
        assert!(tally.finish().is_empty());
    }

    #[test]
    fn rows_add_up_by_name_and_location_with_a_few_values() {
        let mut tally = ParameterTally::default();
        tally.add_row(Some("q=shoes&page=1&page=2"), None, "");
        tally.add_row(
            Some("q=hats"),
            Some("application/json; charset=utf-8"),
            r#"{"id":7,"tags":["a"],"q":"in body"}"#,
        );
        tally.add_row(
            None,
            Some("application/x-www-form-urlencoded"),
            "user=kim&token=abc%20def",
        );
        tally.add_row(
            None,
            Some("multipart/form-data; boundary=x"),
            "--x\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.png\"\r\n\r\n...",
        );
        let (parameters, omitted) = tally.finish();
        let view: Vec<_> = parameters
            .iter()
            .map(|item| {
                (
                    item.location.as_str(),
                    item.name.as_str(),
                    item.rows,
                    item.examples.join("|"),
                )
            })
            .collect();
        assert_eq!(
            view,
            [
                ("query", "q", 2, "shoes|hats".to_string()),
                ("query", "page", 1, "1|2".to_string()),
                ("form", "token", 1, "abc def".to_string()),
                ("form", "user", 1, "kim".to_string()),
                ("json", "id", 1, "7".to_string()),
                ("json", "q", 1, "in body".to_string()),
                ("json", "tags", 1, "[\"a\"]".to_string()),
                ("multipart", "file", 1, String::new()),
            ]
        );
        assert_eq!(omitted, 0);
    }

    #[test]
    fn a_long_value_is_cut_and_a_long_body_parsed_from_its_start() {
        let mut tally = ParameterTally::default();
        let long = "x".repeat(500);
        tally.add_row(Some(&format!("a={long}")), None, "");
        let body = format!("b=1&c={}", "y".repeat(MAX_BODY_BYTES));
        tally.add_row(None, Some("application/x-www-form-urlencoded"), &body);
        let (parameters, _) = tally.finish();
        let cut = format!("{}…", "x".repeat(MAX_EXAMPLE_CHARS));
        assert_eq!(parameters[0].examples, [cut]);
        let mut tally = ParameterTally::default();
        let whole = "x".repeat(MAX_EXAMPLE_CHARS);
        tally.add_row(Some(&format!("a={whole}")), None, "");
        assert_eq!(tally.finish().0[0].examples, [whole]);
        assert!(parameters.iter().any(|item| item.name == "b"));
    }

    #[test]
    fn native_json_types_survive_identical_and_capped_display_examples() {
        let mut tally = ParameterTally::default();
        for body in [
            r#"{"value":"42","other":"false"}"#,
            r#"{"value":42,"other":false}"#,
            r#"{"value":null}"#,
            r#"{"value":[],"other":"[draft"}"#,
            r#"{"value":{},"other":"{draft"}"#,
            r#"{"value":true}"#,
            r#"{"value":1.5}"#,
        ] {
            tally.add_row(None, Some("application/json"), body);
        }
        assert_eq!(
            tally.json_types()["value"],
            BTreeSet::from(["string", "integer", "null", "array", "object", "boolean", "number"])
        );
        assert_eq!(
            tally.json_types()["other"],
            BTreeSet::from(["string", "boolean"])
        );
        let (parameters, _) = tally.finish();
        let value = parameters
            .iter()
            .find(|parameter| parameter.name == "value")
            .unwrap();
        assert_eq!(value.examples, ["42", "null", "[]"]);
        assert_eq!(value.rows, 7);
        let serialized = serde_json::to_value(value).unwrap();
        assert_eq!(
            serialized.as_object().unwrap().len(),
            4,
            "parameter display wire shape stays unchanged"
        );
    }

    fn body_parameters(content_type: &str, body: &str) -> Vec<EndpointParameter> {
        let mut tally = ParameterTally::default();
        tally.add_row(None, Some(content_type), body);
        tally.finish().0
    }

    fn multipart(boundary: &str, disposition: &str, body: &str) -> String {
        format!("--{boundary}\r\nContent-Disposition: {disposition}\r\nContent-Type: text/plain\r\n\r\n{body}\r\n--{boundary}--\r\n")
    }

    #[test]
    fn multipart_names_come_only_from_part_dispositions() {
        let body = multipart(
            "control",
            r#"form-data; name="file"; filename="fixture; name=\"filename_fake\".txt""#,
            "literal ; name=\"invented\"\r\nContent-Disposition: form-data; name=\"header_fake\"\r\n\r\nSYNTHETIC_PRIVATE_UPLOAD",
        );
        let parameters = body_parameters("multipart/form-data; boundary=control", &body);
        assert_eq!(parameters.len(), 1);
        assert_eq!(parameters[0].name, "file");
        assert_eq!(parameters[0].location, "multipart");
        assert!(parameters[0].examples.is_empty());
    }

    #[test]
    fn media_type_parameters_do_not_choose_the_body_parser() {
        let body = multipart(
            "json-boundary",
            r#"form-data; name="file""#,
            "plain content",
        );
        let parameters = body_parameters("multipart/form-data; boundary=json-boundary", &body);
        assert_eq!(parameters.len(), 1);
        assert_eq!(parameters[0].name, "file");
        assert_eq!(parameters[0].location, "multipart");
        for mime in [
            "APPLICATION/JSON; charset=utf-8",
            "application/problem+json; profile=x-www-form-urlencoded",
            "application/vnd.example+json",
            "text/json",
        ] {
            let parameters = body_parameters(mime, r#"{"field":42}"#);
            assert_eq!(parameters.len(), 1, "{mime}");
            assert_eq!(parameters[0].location, "json", "{mime}");
        }
        for mime in [
            "text/plain; profile=application/json",
            "application/notjson",
            "application/json-seq",
            "application/x-www-form-urlencoded-fake",
            "text/plain; profile=multipart/form-data; boundary=x",
        ] {
            assert!(
                body_parameters(mime, r#"{"field":42}"#).is_empty(),
                "{mime}"
            );
        }
    }

    #[test]
    fn multipart_preserves_named_fields_and_case_sensitive_quoted_boundaries() {
        let body = concat!(
            "preamble ; name=\"preamble_fake\"\r\n",
            "--AbC\r\ncOnTeNt-DiSpOsItIoN: FoRm-DaTa; NAME=\"café items[]\"\r\n\r\nvalue\r\n",
            "--AbC\r\nContent-Disposition: form-data; name=token_name\r\n\r\nvalue\r\n",
            "--AbC\r\nContent-Disposition: form-data; name=\"café items[]\"\r\n\r\nvalue\r\n",
            "--AbC--\r\nContent-Disposition: form-data; name=\"epilogue_fake\"\r\n\r\n"
        );
        let mut tally = ParameterTally::default();
        for _ in 0..2 {
            tally.add_row(None, Some("Multipart/Form-Data; boundary=\"AbC\""), body);
        }
        let parameters = tally.finish().0;
        assert_eq!(
            parameters
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["café items[]", "token_name"]
        );
        assert!(parameters
            .iter()
            .all(|p| p.rows == 2 && p.examples.is_empty()));
        assert!(body_parameters("multipart/form-data; boundary=abc", body).is_empty());
    }

    #[test]
    fn multipart_unfolds_disposition_and_other_mime_headers() {
        for headers in [
            "Content-Disposition: form-data; name=\"file\";\r\n filename=\"fixture.txt\"",
            "Content-Disposition: form-data;\r\n\tname=\"file\"",
            "Content-Disposition: form-data; name=\"file\"\r\nContent-Type: text/plain;\r\n charset=utf-8",
        ] {
            let body = format!("--x\r\n{headers}\r\n\r\nbody\r\n--x--\r\n");
            let parameters = body_parameters("multipart/form-data; boundary=x", &body);
            assert_eq!(parameters.len(), 1, "{headers:?}");
            assert_eq!(parameters[0].name, "file");
        }
    }

    #[test]
    fn malformed_or_unrelated_dispositions_do_not_invent_names() {
        for disposition in [
            r#"form-data; name="""#,
            r#"form-data; name="unterminated"#,
            "form-data; name=\"broken\r\nname\"",
            r#"form-data; filename="fixture; name=\"invented\".txt""#,
            r#"form-data; x-name="invented""#,
            r#"attachment; name="invented""#,
            r#"form-data; name="first"; name="second""#,
            r#"form-data; name="first"junk"#,
        ] {
            assert!(
                body_parameters(
                    "multipart/form-data; boundary=x",
                    &multipart("x", disposition, "")
                )
                .is_empty(),
                "{disposition:?}"
            );
        }
        let body = "--x\r\nX-Note: form-data; name=\"invented\"\r\n\r\nbody\r\n--x--\r\n";
        assert!(body_parameters("multipart/form-data; boundary=x", body).is_empty());
    }

    #[test]
    fn multipart_requires_complete_headers_within_the_body_budget() {
        for body in [
            "--x\r\nContent-Disposition: form-data; name=\"truncated",
            "--x\r\nContent-Disposition: form-data; name=\"truncated\"\r\n",
            "--x-extra\r\nContent-Disposition: form-data; name=\"fake\"\r\n\r\nbody",
        ] {
            assert!(body_parameters("multipart/form-data; boundary=x", body).is_empty());
        }
        let body = format!("--x\r\nContent-Disposition: form-data; name=\"file\"\r\n\r\n{}\r\n--x\r\nContent-Disposition: form-data; name=\"past_budget\"\r\n\r\nvalue", "é".repeat(MAX_BODY_BYTES));
        let parameters = body_parameters("multipart/form-data; boundary=x", &body);
        assert_eq!(parameters.len(), 1);
        assert_eq!(parameters[0].name, "file");
        assert!(parameters[0].examples.is_empty());
    }

    #[test]
    fn nested_multipart_and_empty_or_unsupported_bodies_stay_unexpanded() {
        let nested = multipart("inner", r#"form-data; name="nested""#, "value");
        let body = multipart("outer", r#"form-data; name="container""#, &nested);
        let parameters = body_parameters("multipart/form-data; boundary=outer", &body);
        assert_eq!(parameters.len(), 1);
        assert_eq!(parameters[0].name, "container");
        for mime in [
            "multipart/form-data",
            "multipart/form-data; boundary=",
            "multipart/mixed; boundary=outer",
            "text/plain",
        ] {
            assert!(body_parameters(mime, &body).is_empty(), "{mime}");
        }
        assert!(body_parameters("multipart/form-data; boundary=outer", "").is_empty());
        assert!(body_parameters("application/json", "[]").is_empty());
    }

    #[test]
    fn binary_base64_multipart_upload_still_extracts_field_names() {
        let mut raw = Vec::new();
        raw.extend_from_slice(
            b"--binbound\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n",
        );
        raw.extend_from_slice(&[0x89, 0x50, 0x4e, 0x47, 0xff, 0xfe, 0x00, 0x01]);
        // Under the 64 KiB parsed, and three times that as lossy text.
        raw.extend_from_slice(&[0xff; 40_000]);
        raw.extend_from_slice(
            b"\r\n--binbound\r\nContent-Disposition: form-data; name=\"caption\"\r\n\r\nhello\r\n--binbound--\r\n",
        );
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&raw);
        let decoded = decode_parameter_body(
            &encoded,
            &BodyEncoding::Base64,
            Some("multipart/form-data; boundary=binbound"),
        )
        .expect("multipart base64 body should decode lossily");
        let names: Vec<String> =
            body_parameters("multipart/form-data; boundary=binbound", &decoded)
                .into_iter()
                .map(|p| p.name)
                .collect();
        assert_eq!(names, vec!["avatar", "caption"]);
        // Non-multipart base64 bodies stay skipped.
        assert!(decode_parameter_body(
            &encoded,
            &BodyEncoding::Base64,
            Some("application/octet-stream")
        )
        .is_none());
    }

    #[test]
    fn a_damaged_base64_body_is_unreadable_without_a_panic() {
        // Not base64: the cut to whole quanta falls after the first byte of `é`.
        assert!(decode_parameter_body(
            "AAAé",
            &BodyEncoding::Base64,
            Some("multipart/form-data; boundary=x")
        )
        .is_none());
    }
}
