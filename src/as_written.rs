//! A request that a person made, as the bytes they wrote.
//!
//! Over HTTP/1.x a request of Replay, the Fuzzer and Sequence, and one that was
//! edited in Intercept, goes out byte for byte: the case and order of its
//! headers, a length that is wrong, two of what there may be one of. An HTTP
//! client puts such a request right or refuses it, and what it puts right is
//! what the test was about. The client still connects, reads the answer and
//! keeps the time (`AsWrittenConn` in vendor/reqwest); only the bytes are these.

use std::sync::{Arc, Mutex};

use base64::{engine::general_purpose::STANDARD, Engine};
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Version};

use crate::{
    model::{BodyEncoding, EditableRequest, HeaderRecord},
    upstream_proxy::UpstreamProxy,
};

/// What an HTTP/1 connection carries for one request, and how its answer began.
#[derive(Clone)]
pub(crate) struct AsWritten {
    bytes: Bytes,
    answer: Arc<Mutex<Vec<u8>>>,
    /// Whether it says what only HTTP/1.1 has, see `is_for_http1`.
    pub(crate) for_http1: bool,
    /// Keeps back its end, for requests that go out at once: also in the retry
    /// over an older TLS, which makes a client of its own.
    pub(crate) holds: Option<reqwest::HoldsEach>,
}

impl AsWritten {
    /// `chain` is the HTTP proxy that is asked for a plain HTTP request itself,
    /// not for a tunnel, and the server: the request line names that, whatever
    /// `Host` says, and the headers sign in. `unspaced` is for `head`.
    pub(crate) fn new(
        request: &EditableRequest,
        version: Version,
        chain: Option<(&UpstreamProxy, &str)>,
        unspaced: &[usize],
    ) -> Self {
        let EditableRequest { method, path, .. } = request;
        let target = match chain.map(|(_, server)| format!("http://{server}")) {
            Some(server) if path.starts_with('/') => format!("{server}{path}"),
            Some(server) if path == "*" => server,
            _ => path.clone(),
        };
        let mut bytes = head(
            &format!("{method} {target} {version:?}"),
            &request.headers,
            unspaced,
            &HeaderMap::new(),
        );
        let signs_in = chain.map(|(chain, _)| chain).filter(|chain| {
            !chain.username.is_empty() && named(&request.headers, "proxy-authorization").is_none()
        });
        if let Some(chain) = signs_in {
            let user = STANDARD.encode(format!("{}:{}", chain.username, chain.password));
            bytes.extend(format!("Proxy-Authorization: Basic {user}\r\n").bytes());
        }
        bytes.extend_from_slice(b"\r\n");
        bytes.extend(request.body_bytes());
        Self {
            bytes: bytes.into(),
            answer: Arc::default(),
            for_http1: is_for_http1(request, unspaced),
            holds: None,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.bytes.len()
    }

    pub(crate) fn on(&self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        let builder = builder.http1_as_written(self.bytes.clone(), self.answer.clone());
        match &self.holds {
            Some(holds) => builder.hold_writes(Arc::clone(holds)),
            None => builder,
        }
    }

    /// What came back first, whatever it is.
    pub(crate) fn answer_began(&self) -> Option<Vec<u8>> {
        let answer = self.answer.lock().unwrap_or_else(|e| e.into_inner());
        (!answer.is_empty()).then(|| answer.clone())
    }
}

/// A request line and the headers after it as they are written, up to where more
/// of them or the empty line can follow. `unspaced` has the places of those that
/// were typed without a space after the colon, which no `HeaderRecord` says. Nor
/// does one say a byte that is not UTF-8, so a value that is still the one that
/// `came` from a client goes out as that.
pub(crate) fn head(
    line: &str,
    headers: &[HeaderRecord],
    unspaced: &[usize],
    came: &HeaderMap,
) -> Vec<u8> {
    let mut came: Vec<_> = came.iter().collect();
    let mut bytes = format!("{line}\r\n").into_bytes();
    for (place, HeaderRecord { name, value }) in headers.iter().enumerate() {
        let colon = match unspaced.contains(&place) {
            true => ":",
            false => ": ",
        };
        let is_it = |(its, raw): &(&HeaderName, &HeaderValue)| {
            name.eq_ignore_ascii_case(its.as_str())
                && String::from_utf8_lossy(raw.as_bytes()) == *value
        };
        // Two of one name can look the same here: each goes out once.
        let raw = came.iter().position(is_it).map(|at| came.remove(at).1);
        let value = raw.map_or(value.as_bytes(), HeaderValue::as_bytes);
        for part in [name.as_bytes(), colon.as_bytes(), value, b"\r\n"] {
            bytes.extend_from_slice(part);
        }
    }
    bytes
}

/// Names the headers that went out like that, since the row shows the space.
pub(crate) fn unspaced_note(headers: &[HeaderRecord], unspaced: &[usize]) -> Option<String> {
    let without = unspaced.iter().filter_map(|place| headers.get(*place));
    let mut names: Vec<_> = without.map(|header| header.name.trim()).collect();
    names.dedup();
    let names = names.join(", ");
    (!names.is_empty()).then(|| format!("Sent with no space after the colon: {names}."))
}

/// Makes what was written for an upgrade to a WebSocket one that Sniper can go
/// on from, and gives a note of each thing it changed. The rest goes out as it
/// is, a version that no server has too. `server` is for a caller who wrote no
/// header at all.
pub(crate) fn settle_upgrade(headers: &mut Vec<HeaderRecord>, server: &str) -> Vec<String> {
    let mut notes = Vec::new();
    let key = tokio_tungstenite::tungstenite::handshake::client::generate_key();
    let own = [
        ("Host", server),
        ("Connection", "Upgrade"),
        ("Upgrade", "websocket"),
        ("Sec-WebSocket-Version", "13"),
        ("Sec-WebSocket-Key", &key),
    ];
    let own = &own[usize::from(!headers.is_empty())..];
    let written = headers.len();
    let extension = "sec-websocket-extensions";
    headers.retain(|header| !header.name.trim().eq_ignore_ascii_case(extension));
    if headers.len() < written {
        notes.push(
            "Not sent: Sec-WebSocket-Extensions. Sniper reads frames that no extension changed."
                .to_string(),
        );
    }
    let mut added = Vec::new();
    for (name, value) in own {
        if named(headers, name).is_none() {
            added.push(*name);
            headers.push(HeaderRecord {
                name: name.to_string(),
                value: value.to_string(),
            });
        }
    }
    if !added.is_empty() {
        notes.push(format!("Sniper added {}.", added.join(", ")));
    }
    notes.extend(no_host_note(headers));
    notes
}

/// The header that a server may read as `name`: some take a space before the
/// colon.
pub(crate) fn named<'a>(headers: &'a [HeaderRecord], name: &str) -> Option<&'a HeaderRecord> {
    let mut headers = headers.iter();
    headers.find(|header| header.name.trim().eq_ignore_ascii_case(name))
}

/// Gives a body its length when no header says how long it is. A request from
/// the API or an agent often leaves that to Sniper, and a server that is not
/// told reads no body. The note is for whoever left it out on purpose.
pub(crate) fn say_length_of_body(request: &mut EditableRequest) -> Option<String> {
    let length = request.body_bytes().len();
    let framed = ["content-length", "transfer-encoding"]
        .iter()
        .any(|name| named(&request.headers, name).is_some());
    (length > 0 && !framed).then(|| {
        request.headers.push(HeaderRecord {
            name: "Content-Length".to_string(),
            value: length.to_string(),
        });
        format!("Sniper added Content-Length: {length}.")
    })
}

/// Whether every proxy finds one request in this, for the host that its `Host`
/// names, or what to change. Which host a target that is no path leads to, and
/// where a body ends that has no plain length, differs from proxy to proxy.
pub(crate) fn is_read_one_way(request: &EditableRequest) -> Result<(), String> {
    if named(&request.headers, "transfer-encoding").is_some() {
        return Err("take Transfer-Encoding out and write the body without chunks".to_string());
    }
    if request.path.contains(' ') {
        return Err("write the space in the address as %20".to_string());
    }
    crate::api::validate_editable_request(request)?;
    if !request.body_bytes().is_empty() && named(&request.headers, "content-length").is_none() {
        return Err("write a Content-Length for the body".to_string());
    }
    Ok(())
}

/// Whether the body of this can hold another request, for whoever reads it to end
/// somewhere else than Sniper does. Only a body can: no line of the head has a
/// break in it.
pub(crate) fn can_hold_another(request: &EditableRequest) -> bool {
    // Where it goes, and to how many hosts, is another matter.
    let mut framed = request.clone();
    framed.path = "/".to_string();
    framed
        .headers
        .retain(|header| !header.name.trim().eq_ignore_ascii_case("host"));
    !request.body_bytes().is_empty() && is_read_one_way(&framed).is_err()
}

/// The same of one that is still filled in, its body too if that `varies`.
pub(crate) fn can_hold_another_filled_in(
    request: &EditableRequest,
    varies: bool,
    sets_length: bool,
) -> bool {
    if request.body.is_empty() || !sets_length {
        return !request.body.is_empty() && (varies || can_hold_another(request));
    }
    // Any body will do, as Sniper says how long each one is.
    let mut request = request.clone();
    request.body = "x".to_string();
    request.body_encoding = BodyEncoding::Utf8;
    request.normalize_content_length();
    say_length_of_body(&mut request);
    can_hold_another(&request)
}

/// Says that a length is not the body's. A server that waits for the rest
/// answers nothing, and the row then shows a time that ran out.
pub(crate) fn wrong_length_note(request: &EditableRequest) -> Option<String> {
    let length = request.body_bytes().len();
    if named(&request.headers, "transfer-encoding").is_some() {
        return None;
    }
    let mut lengths = request
        .headers
        .iter()
        .filter(|header| header.name.trim().eq_ignore_ascii_case("content-length"))
        .peekable();
    if lengths.peek().is_none() && length > 0 {
        return Some(format!(
            "The body of {length} bytes went out without a Content-Length."
        ));
    }
    let wrong = lengths.find(|header| header.value.trim().parse() != Ok(length))?;
    Some(format!(
        "Content-Length: {} went out over a body of {length} bytes.",
        wrong.value.trim()
    ))
}

/// Says that no header names the host. It goes out like that from a caller of
/// the API who left it to Sniper too, and most servers answer 400.
pub(crate) fn no_host_note(headers: &[HeaderRecord]) -> Option<String> {
    let named = named(headers, "host").is_some();
    (!named).then(|| "No Host header went out.".to_string())
}

/// Whether HTTP/2 can say what a request says, or why it cannot. It has names
/// in lower case, one `:authority`, and lengths of its own.
pub(crate) fn fits_http2(request: &EditableRequest) -> Result<(), String> {
    crate::api::validate_editable_request(request)?;
    if request.path == "*" {
        return Err("its target is *".to_string());
    }
    for header in &request.headers {
        HeaderName::from_bytes(header.name.as_bytes())
            .map_err(|_| format!("invalid request header name: {}", header.name))?;
        HeaderValue::from_str(&header.value)
            .map_err(|_| format!("invalid request header value for {}", header.name))?;
    }
    Ok(())
}

/// What a server is offered when nobody chose a version: HTTP/2 too, unless
/// the request is about what only HTTP/1.1 has, as the places that `head` takes
/// are.
pub(crate) fn is_for_http1(request: &EditableRequest, unspaced: &[usize]) -> bool {
    !unspaced.is_empty()
        || named(&request.headers, "transfer-encoding").is_some()
        || fits_http2(request).is_err()
}
