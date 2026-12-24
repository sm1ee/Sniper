//! What Burp writes with Save items: XML, each message whole and in Base64 or
//! as it is.

use std::collections::HashMap;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};

use super::{http_version, message, Entry, Requests};
use crate::model::{HeaderRecord, TransactionRecord};

/// What stands in an item, by the name of its element, and whether as Base64.
type Item = HashMap<String, (bool, Vec<u8>)>;

/// `None` when it is not such a file.
pub(super) fn read(file: &[u8], max_preview: usize) -> Option<Requests> {
    let is_blank = |it: &Piece| matches!(it, Piece::Text(text) if text.trim_ascii().is_empty());
    let mut pieces = Pieces(file).skip_while(is_blank);
    let Piece::Open { name: b"items", .. } = pieces.next()? else {
        return None;
    };
    let mut requests = Requests::default();
    let mut item: Option<Item> = None;
    let mut open: Option<(String, bool, Vec<u8>)> = None;
    for piece in pieces {
        match piece {
            Piece::Open { name: b"item", .. } => {
                // One that did not end is counted.
                requests.unread += usize::from(item.replace(Item::new()).is_some());
                open = None;
            }
            Piece::Open { name, attributes } => {
                let is_base64 = [&b"base64=\"true\""[..], b"base64='true'"]
                    .iter()
                    .any(|it| cut(attributes, it).is_some());
                open = Some((String::from_utf8_lossy(name).into(), is_base64, Vec::new()));
            }
            Piece::Raw(bytes) => {
                if let Some((_, _, text)) = &mut open {
                    text.extend(bytes);
                }
            }
            Piece::Text(bytes) => {
                if let Some((_, _, text)) = &mut open {
                    push_text(text, bytes);
                }
            }
            Piece::Close(b"item") => {
                if let Some(item) = item.take() {
                    match record(item, max_preview) {
                        Some(record) => requests.records.push(record),
                        None => requests.unread += 1,
                    }
                }
            }
            Piece::Close(_) => {
                if let (Some((name, is_base64, text)), Some(item)) = (open.take(), &mut item) {
                    item.insert(name, (is_base64, text));
                }
            }
        }
    }
    requests.unread += usize::from(item.is_some());
    Some(requests)
}

fn record(mut item: Item, max_preview: usize) -> Option<TransactionRecord> {
    let mut take = |name: &str| {
        let (is_base64, bytes) = item.remove(name).unwrap_or_default();
        if !is_base64 {
            return Some(bytes);
        }
        let packed = bytes.into_iter().filter(|b| !b.is_ascii_whitespace());
        STANDARD.decode(packed.collect::<Vec<_>>()).ok()
    };
    let (request, response) = (take("request")?, take("response")?);
    let mut text = |name| take(name).map(|it| String::from_utf8_lossy(&it).trim().to_string());
    let mut url = text("url")?;
    if url.is_empty() {
        url = format!(
            "{}://{}:{}/",
            text("protocol")?,
            text("host")?,
            text("port")?
        );
    }
    let (line, headers, body) = parts_of(&request);
    let (method, rest) = line.split_once(' ').unwrap_or_default();
    let (target, version) = match rest.rsplit_once(' ') {
        Some((target, version)) if version.starts_with("HTTP/") => (target, version),
        _ => (rest, ""),
    };
    let (mut method, mut path) = (method.to_string(), target.to_string());
    if method.is_empty() {
        method = text("method")?;
    }
    // To a proxy the target is a whole URL, which a row has in its parts.
    if !path.starts_with(['/', '*']) {
        path = text("path")?;
    }
    let answer = (!response.is_empty()).then(|| {
        let (line, headers, body) = parts_of(&response);
        let (version, rest) = line.split_once(' ').unwrap_or_default();
        let status = rest.split(' ').next().unwrap_or_default();
        let version = http_version(version);
        let answer = message(headers, &body, max_preview, false);
        (status.parse().ok(), version, answer)
    });
    let response = match answer {
        Some((Some(status), version, answer)) => Some((status, version, answer)),
        Some((None, version, answer)) => Some((text("status")?.parse().ok()?, version, answer)),
        None => None,
    };
    Entry {
        at: time(&text("time")?),
        // Burp does not write it.
        duration_ms: 0,
        url: &url,
        method,
        path: (!path.is_empty()).then_some(path),
        http_version: http_version(version),
        request: message(headers, &body, max_preview, false),
        response,
        comment: text("comment")?,
    }
    .record()
}

/// The first line of a message, its headers and its body.
fn parts_of(raw: &[u8]) -> (String, Vec<HeaderRecord>, Vec<u8>) {
    let (mut rest, mut first, mut headers) = (raw, None, Vec::new());
    while let Some((line, after)) = cut(rest, b"\n").or((!rest.is_empty()).then_some((rest, b""))) {
        rest = after;
        let line = String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line));
        if first.is_none() {
            first = Some(line.into_owned());
        } else if line.is_empty() {
            break;
        } else if let Some((name, value)) = line.split_once(':') {
            let (name, value) = (name.to_string(), value.trim().to_string());
            headers.push(HeaderRecord { name, value });
        }
    }
    let is_chunked = headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case("transfer-encoding")
            && header.value.to_ascii_lowercase().contains("chunked")
    });
    // Burp can have taken the marks off already.
    let body = is_chunked.then(|| without_chunks(rest)).flatten();
    let body = body.unwrap_or_else(|| rest.to_vec());
    (first.unwrap_or_default(), headers, body)
}

/// `None` for what is not chunks up to the last one.
fn without_chunks(mut rest: &[u8]) -> Option<Vec<u8>> {
    let mut whole = Vec::new();
    loop {
        let (line, after) = cut(rest, b"\r\n")?;
        let size = std::str::from_utf8(line).ok()?.split(';').next()?.trim();
        let size = usize::from_str_radix(size, 16).ok()?;
        if size == 0 {
            return Some(whole);
        }
        whole.extend(after.get(..size)?);
        rest = after.get(size..)?.strip_prefix(b"\r\n")?;
    }
}

/// A time as Java writes it: `Thu Dec 24 22:30:11 KST 2026`.
fn time(text: &str) -> Option<DateTime<Utc>> {
    let words: Vec<_> = text.split_whitespace().collect();
    let [_, month, day, time, zone, year] = words[..] else {
        return None;
    };
    let at = format!("{day} {month} {year} {time}");
    let offset = match zone.strip_prefix("GMT") {
        Some(offset) if !offset.is_empty() => offset.replace(':', ""),
        _ => zone.replace("UTC", "GMT"),
    };
    if let Ok(at) = DateTime::parse_from_rfc2822(&format!("{at} {offset}")) {
        return Some(at.to_utc());
    }
    // shortcut: any other zone is taken for that of this computer, until a
    // file from another part of the world matters enough for a table of names.
    let at = NaiveDateTime::parse_from_str(&at, "%d %b %Y %H:%M:%S").ok()?;
    Some(Local.from_local_datetime(&at).earliest()?.to_utc())
}

/// A piece of XML. This reads the flat elements that Burp writes and is no
/// XML parser: a DTD is stepped over, so that nothing it declares has an effect.
enum Piece<'a> {
    Open {
        name: &'a [u8],
        attributes: &'a [u8],
    },
    Close(&'a [u8]),
    /// From a CDATA section, where `&` is an `&`.
    Raw(&'a [u8]),
    Text(&'a [u8]),
}

/// Ends where the file does or stops being XML.
struct Pieces<'a>(&'a [u8]);

impl<'a> Iterator for Pieces<'a> {
    type Item = Piece<'a>;

    fn next(&mut self) -> Option<Piece<'a>> {
        loop {
            let rest = self.0;
            if !rest.starts_with(b"<") {
                let end = rest.iter().position(|&b| b == b'<').unwrap_or(rest.len());
                self.0 = &rest[end..];
                return (end > 0).then_some(Piece::Text(&rest[..end]));
            }
            if let Some(rest) = rest.strip_prefix(b"<![CDATA[") {
                let (raw, rest) = cut(rest, b"]]>")?;
                self.0 = rest;
                return Some(Piece::Raw(raw));
            }
            let stepped_over = if rest.starts_with(b"<!--") {
                cut(rest, b"-->")
            } else if rest.starts_with(b"<!") {
                match cut(rest, b">")? {
                    (head, _) if head.contains(&b'[') => cut(cut(rest, b"]")?.1, b">"),
                    whole => Some(whole),
                }
            } else {
                let (tag, rest) = cut(&rest[1..], b">")?;
                self.0 = rest;
                if tag.starts_with(b"?") {
                    continue;
                }
                if let Some(name) = tag.strip_prefix(b"/") {
                    return Some(Piece::Close(name.trim_ascii_end()));
                }
                // `<request/>` has nothing in it, as if it were not there.
                if tag.ends_with(b"/") {
                    continue;
                }
                let end = tag.iter().position(u8::is_ascii_whitespace);
                let (name, attributes) = tag.split_at(end.unwrap_or(tag.len()));
                return Some(Piece::Open { name, attributes });
            };
            self.0 = stepped_over?.1;
        }
    }
}

/// What stands before a mark, and after it.
fn cut<'a>(bytes: &'a [u8], mark: &[u8]) -> Option<(&'a [u8], &'a [u8])> {
    let at = bytes.windows(mark.len()).position(|it| it == mark)?;
    Some((&bytes[..at], &bytes[at + mark.len()..]))
}

/// Puts a text in without its references. One that XML does not have by itself
/// stays as it is written.
fn push_text(text: &mut Vec<u8>, mut bytes: &[u8]) {
    while let Some((before, after)) = cut(bytes, b"&") {
        text.extend(before);
        let name = after.iter().take(12).position(|&b| b == b';');
        let name = name.and_then(|end| std::str::from_utf8(&after[..end]).ok());
        let letter = name.and_then(|name| match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => {
                let number = name.strip_prefix('#')?;
                char::from_u32(match number.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => number.parse().ok()?,
                })
            }
        });
        bytes = match (letter, name) {
            (Some(letter), Some(name)) => {
                text.extend(letter.encode_utf8(&mut [0; 4]).as_bytes());
                &after[name.len() + 1..]
            }
            _ => {
                text.push(b'&');
                after
            }
        };
    }
    text.extend(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = r#"<?xml version="1.0"?>
<!DOCTYPE items [
<!ELEMENT items (item*)>
<!ENTITY passwd SYSTEM "file:///etc/passwd">
<!ATTLIST items burpVersion CDATA "">
]>
<items burpVersion="2026.11" exportTime="Thu Dec 24 22:40:00 KST 2026">
"#;

    fn file(items: &str) -> Vec<u8> {
        format!("{HEAD}{items}</items>\n").into_bytes()
    }

    #[test]
    fn an_item_is_the_messages_that_burp_saw() {
        let request = "POST /a/../b?x=1 HTTP/1.1\r\nHost: example.com:8443\r\nX-Twice: 1\r\nX-Twice: 2\r\nContent-Length: 3\r\n\r\na&b";
        let answer = b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\n\r\n\x89PNG\r\n\x1a\n";
        let read = read(
            &file(&format!(
                r#"<item><time>Thu Dec 24 13:30:11 UTC 2026</time><url><![CDATA[https://example.com:8443/b?x=1]]></url>
<host ip="127.0.0.1">example.com</host><port>8443</port><protocol>https</protocol><method><![CDATA[POST]]></method>
<path><![CDATA[/b?x=1]]></path><extension>null</extension><request base64="true"><![CDATA[{}]]></request>
<status>200</status><responselength>10</responselength><mimetype>PNG</mimetype>
<response base64="true"><![CDATA[{}]]></response><comment>look &amp; see &#x41; &passwd;</comment></item>"#,
                STANDARD.encode(request),
                STANDARD.encode(answer),
            )),
            4096,
        )
        .unwrap();
        let row = &read.records[0];
        assert_eq!(
            (read.unread, row.method.as_str(), row.status),
            (0, "POST", Some(200))
        );
        assert_eq!(
            (row.scheme.as_str(), row.host.as_str()),
            ("https", "example.com:8443")
        );
        assert_eq!(row.path, "/a/../b?x=1", "as it was sent");
        assert_eq!(row.started_at.to_rfc3339(), "2026-12-24T13:30:11+00:00");
        let names: Vec<_> = row
            .request
            .headers
            .iter()
            .map(|it| it.name.as_str())
            .collect();
        assert_eq!(names, ["Host", "X-Twice", "X-Twice", "Content-Length"]);
        assert_eq!(row.request.body_preview, "a&b");
        assert_eq!(
            row.response.as_ref().unwrap().body_bytes(),
            b"\x89PNG\r\n\x1a\n"
        );
        // Nothing that the document declares is looked up.
        assert_eq!(row.user_note.as_deref(), Some("look & see A &passwd;"));
    }

    // Without Base64 a `]]>` in a body ends one CDATA and starts another, and
    // what is not UTF-8 stands there as it is.
    #[test]
    fn a_message_that_is_not_base64_is_read_too() {
        let mut item = b"<!-- a note --><item><url>http://example.com/x</url><request base64='false'><![CDATA[GET /x HTTP/2\nHost: example.com\n\n]]></request><response><![CDATA[HTTP/2 200 OK\nTransfer-Encoding: chunked\n\n6\r\na]]]]><![CDATA[>\xff\xfe\r\n0\r\n\r\n]]></response></item>".to_vec();
        item.extend(b"<item><url>http://example.com/y</url><method>PUT</method><path>/y</path><request/><response/></item>");
        item.extend(b"<item><url>mailto:someone</url></item><item><url>http://example.com/cut");
        let read = read(&[HEAD.as_bytes(), &item].concat(), 4096).unwrap();
        let [plain, bare] = &read.records[..] else {
            panic!("{}", read.records.len())
        };
        assert_eq!(read.unread, 2);
        assert_eq!(plain.http_version.as_deref(), Some("HTTP/2"));
        assert_eq!(
            plain.response.as_ref().unwrap().body_bytes(),
            b"a]]>\xff\xfe"
        );
        assert_eq!((bare.method.as_str(), bare.path.as_str()), ("PUT", "/y"));
        assert!(bare.response.is_none());
    }

    #[test]
    fn a_time_as_java_writes_it() {
        let at = |text| time(text).map(|at| at.to_rfc3339());
        for (text, expected) in [
            (
                "Thu Dec 24 22:30:11 GMT+09:00 2026",
                "2026-12-24T13:30:11+00:00",
            ),
            ("Thu Dec 24 08:30:11 EST 2026", "2026-12-24T13:30:11+00:00"),
            ("Thu Dec 24 13:30:11 Z 2026", "2026-12-24T13:30:11+00:00"),
        ] {
            assert_eq!(at(text).as_deref(), Some(expected), "{text}");
        }
        // A zone that only Java knows is that of this computer, as a rule.
        let here =
            NaiveDateTime::parse_from_str("2026-12-24 22:30:11", "%Y-%m-%d %H:%M:%S").unwrap();
        let here = Local.from_local_datetime(&here).unwrap().to_utc();
        assert_eq!(time("Thu Dec 24 22:30:11 KST 2026"), Some(here));
        assert_eq!(at("yesterday"), None);
    }
}
