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
use http::{HeaderName, HeaderValue, Version};

use crate::{
    model::{EditableRequest, HeaderRecord},
    upstream_proxy::UpstreamProxy,
};

/// What an HTTP/1 connection carries for one request, and how its answer began.
#[derive(Clone)]
pub(crate) struct AsWritten {
    bytes: Bytes,
    answer: Arc<Mutex<Vec<u8>>>,
    /// Keeps back its end, for requests that go out at once: also in the retry
    /// over an older TLS, which makes a client of its own.
    pub(crate) holds: Option<reqwest::HoldsEach>,
}

impl AsWritten {
    /// `chain` is the HTTP proxy that is asked for a plain HTTP request itself,
    /// not for a tunnel: its line names the server, and its headers sign in.
    pub(crate) fn new(
        request: &EditableRequest,
        version: Version,
        chain: Option<&UpstreamProxy>,
    ) -> Self {
        let EditableRequest { method, path, .. } = request;
        let target = match chain.map(|_| format!("http://{}", request.host)) {
            Some(server) if path.starts_with('/') => format!("{server}{path}"),
            Some(server) if path == "*" => server,
            _ => path.clone(),
        };
        let mut bytes = format!("{method} {target} {version:?}\r\n").into_bytes();
        let mut write = |name: &str, value: &str| {
            for part in [name, ": ", value, "\r\n"] {
                bytes.extend_from_slice(part.as_bytes());
            }
        };
        for header in &request.headers {
            write(&header.name, &header.value);
        }
        let signs_in = chain.filter(|chain| {
            !chain.username.is_empty() && named(&request.headers, "proxy-authorization").is_none()
        });
        if let Some(chain) = signs_in {
            let user = STANDARD.encode(format!("{}:{}", chain.username, chain.password));
            write("Proxy-Authorization", &format!("Basic {user}"));
        }
        bytes.extend_from_slice(b"\r\n");
        bytes.extend(request.body_bytes());
        Self {
            bytes: bytes.into(),
            answer: Arc::default(),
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

    /// The first line that came back, whatever it is. For the row alone: it is
    /// captured traffic, which no log and no error text holds.
    pub(crate) fn answer_began(&self) -> Option<String> {
        let answer = self.answer.lock().unwrap_or_else(|e| e.into_inner());
        let line = answer.split(|byte| matches!(byte, b'\r' | b'\n')).next()?;
        (!line.is_empty()).then(|| String::from_utf8_lossy(line).into_owned())
    }
}

/// The header that a server may read as `name`: some take a space before the
/// colon.
fn named<'a>(headers: &'a [HeaderRecord], name: &str) -> Option<&'a HeaderRecord> {
    let mut headers = headers.iter();
    headers.find(|header| header.name.trim().eq_ignore_ascii_case(name))
}

/// Gives a body its length when no header says how long it is. A request from
/// the API or an agent often leaves that to Sniper, and a server that is not
/// told reads no body.
pub(crate) fn say_length_of_body(request: &mut EditableRequest) {
    let length = request.body_bytes().len();
    let framed = ["content-length", "transfer-encoding"]
        .iter()
        .any(|name| named(&request.headers, name).is_some());
    if length > 0 && !framed {
        request.headers.push(HeaderRecord {
            name: "Content-Length".to_string(),
            value: length.to_string(),
        });
    }
}

/// Whether every proxy finds one request in this, for the host that its `Host`
/// names, or what to change. Which host a target that is no path leads to, and
/// where a body ends that has no plain length, differs from proxy to proxy.
pub(crate) fn is_read_one_way(request: &EditableRequest) -> Result<(), String> {
    if named(&request.headers, "transfer-encoding").is_some() {
        return Err("take Transfer-Encoding out and write the body without chunks".to_string());
    }
    crate::api::validate_editable_request(request)?;
    if !request.body_bytes().is_empty() && named(&request.headers, "content-length").is_none() {
        return Err("write a Content-Length for the body".to_string());
    }
    Ok(())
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
pub(crate) fn no_host_note(request: &EditableRequest) -> Option<String> {
    let named = named(&request.headers, "host").is_some();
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
/// the request is about what only HTTP/1.1 has.
pub(crate) fn is_for_http1(request: &EditableRequest) -> bool {
    named(&request.headers, "transfer-encoding").is_some() || fits_http2(request).is_err()
}
