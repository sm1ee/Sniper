//! Source maps: the code of an app as it was written, with its names and its
//! comments. A browser asks for one only while its developer tools are open.

use std::borrow::Cow;

use url::Url;

use crate::{
    match_replace::header_map,
    model::{decode_content_encoding_limited, MessageRecord},
};

/// Of one that came compressed and is too long to be kept inflated.
const MAX_BYTES: usize = 128 * 1024 * 1024;
/// Of the name of a map in a script.
const MAX_ADDRESS: usize = 4 * 1024;

/// Whether an address is that of a map, by its name.
pub fn is_map_path(path: &str) -> bool {
    let path = path.split(['?', '#']).next().unwrap_or("");
    path.ends_with(".map")
}

/// What a script says of its map.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Named {
    Nowhere,
    /// The map is in the script.
    Inside,
    At(Url),
}

/// Where the script that this response brought says that its map is.
pub(crate) fn named_by(script: &Url, response: &MessageRecord) -> Named {
    let header = response.header_value("sourcemap");
    let header = header.or_else(|| response.header_value("x-sourcemap"));
    let header = header.map(str::trim).filter(|it| !it.is_empty());
    let Some(name) = header.or_else(|| comment(&response.body_preview)) else {
        return Named::Nowhere;
    };
    if name.starts_with("data:") {
        return Named::Inside;
    }
    // Sniper asks for it with the sign-in, so it is nothing but a map.
    let is_one = |url: &Url| {
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && is_map_path(url.path())
    };
    let url = Some(name).filter(|it| it.len() <= MAX_ADDRESS);
    let url = url.and_then(|it| script.join(it).ok()).filter(is_one);
    url.map_or(Named::Nowhere, Named::At)
}

/// What the last `//# sourceMappingURL=` of a script names. A bundler also has
/// one in a text of its own, where the line goes on after it.
fn comment(script: &str) -> Option<&str> {
    const NAME: &str = "sourceMappingURL=";
    let mut places = script.rmatch_indices(NAME).take(20);
    places.find_map(|(at, _)| {
        let before = script[..at].trim_end_matches([' ', '\t']);
        let line = script[at + NAME.len()..].lines().next()?.trim();
        let is_name = !line.is_empty() && !line.contains([' ', '\t', '"', '\'', '`']);
        let is_comment = before.ends_with("//#") || before.ends_with("//@");
        (is_comment && is_name).then_some(line)
    })
}

/// Whether a response is a map, and not what a server has for any address.
pub(crate) fn is_map(response: &MessageRecord) -> bool {
    text_of(response).is_some_and(|text| json_of(&text).is_some())
}

/// The body as text, whatever its type says.
fn text_of(response: &MessageRecord) -> Option<Cow<'_, str>> {
    if !response.is_still_compressed() {
        return Some(response.text_or_bytes());
    }
    let headers = header_map(response.headers.clone());
    let body = decode_content_encoding_limited(&headers, &response.body_bytes(), MAX_BYTES)?;
    Some(Cow::Owned(String::from_utf8_lossy(&body).into_owned()))
}

/// The JSON of a map, if the text is one. Some servers put `)]}'` before it, so
/// that no page can load it as a script.
fn json_of(text: &str) -> Option<&str> {
    let text = text.trim_start_matches('\u{feff}').trim_start();
    let json = match text.strip_prefix(")]}") {
        Some(rest) => &rest[rest.find('{')?..],
        None => text,
    };
    let has = |key: &&str| json.contains(key);
    let is_map = ["\"mappings\"", "\"sections\"", "\"sourcesContent\""];
    (json.starts_with('{') && is_map.iter().any(has)).then_some(json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(headers: &[(&str, &str)], body: &[u8]) -> MessageRecord {
        let headers = headers.iter().map(|(name, value)| {
            let name = http::HeaderName::from_bytes(name.as_bytes()).unwrap();
            (name, value.parse().unwrap())
        });
        MessageRecord::from_headers_and_body(&headers.collect(), body, body.len())
    }

    #[test]
    fn a_script_says_where_its_map_is() {
        const SCRIPT: &str = "https://shop.example.com/assets/index-DZbzHO6D.js?v=2";
        const NOWHERE: &str = "nowhere";
        const INSIDE: &str = "inside";
        for (why, header, text, expected) in [
            (
                "webpack, Vite and Next.js",
                "",
                "(()=>{})();\n//# sourceMappingURL=index-DZbzHO6D.js.map",
                "/assets/index-DZbzHO6D.js.map",
            ),
            (
                "esbuild, which ends the line",
                "",
                "export{a};\n//# sourceMappingURL=index-DZbzHO6D.js.map\n",
                "/assets/index-DZbzHO6D.js.map",
            ),
            (
                "a public path, with a query",
                "",
                "a();\r\n//# sourceMappingURL=/maps/index.js.map?4c1f\r\n",
                "/maps/index.js.map?4c1f",
            ),
            ("the old form", "", "a();\n//@ sourceMappingURL=a.min.map", "/assets/a.min.map"),
            (
                "the last one counts: a library brought its own along",
                "",
                "a();\n//# sourceMappingURL=popper.js.map\nb();\n//# sourceMappingURL=index.js.map",
                "/assets/index.js.map",
            ),
            (
                "a bundler that has the comment in a text",
                "",
                r#"n+="\n//# sourceMappingURL=data:application/json;base64,".concat(btoa(o));"#,
                NOWHERE,
            ),
            (
                "the module of a style, after the comment of the script",
                "",
                "eval(\"a\\n//# sourceMappingURL=a.css.map\\n//# sourceURL=x\");\n//# sourceMappingURL=index.js.map",
                "/assets/index.js.map",
            ),
            (
                "in the script itself",
                "",
                "a();\n//# sourceMappingURL=data:application/json;charset=utf-8;base64,eyJ2ZXJzaW9uIjozfQ==",
                INSIDE,
            ),
            ("in a header", "SourceMap", "a()", "/maps/1.js.map"),
            ("in the old header", "X-SourceMap", "a()\n//# sourceMappingURL=2.map", "/maps/1.js.map"),
            ("no word of it", "", "a()", NOWHERE),
            ("nothing after it", "", "a()\n//# sourceMappingURL=", NOWHERE),
            // It would go out with the sign-in.
            ("another path", "", "a()\n//# sourceMappingURL=/api/sign-out", NOWHERE),
            ("a file", "", "a()\n//# sourceMappingURL=file:///Users/a/index.js.map", NOWHERE),
            ("a name with a password", "", "a()\n//# sourceMappingURL=https://a:b@shop.example.com/1.map", NOWHERE),
        ] {
            let headers = [(header, "/maps/1.js.map")];
            let headers = headers.iter().filter(|it| !it.0.is_empty()).copied();
            let response = message(&headers.collect::<Vec<_>>(), text.as_bytes());
            let named = match named_by(&Url::parse(SCRIPT).unwrap(), &response) {
                Named::Nowhere => NOWHERE.to_string(),
                Named::Inside => INSIDE.to_string(),
                Named::At(url) => url.as_str().replace("https://shop.example.com", ""),
            };
            assert_eq!(named, expected, "{why}");
        }
    }

    #[test]
    fn a_map_is_told_from_what_a_server_has_for_any_address() {
        const MAP: &str = r#"{"version":3,"sources":["a.ts"],"names":[],"mappings":"AAAA"}"#;
        let gzip = |text: &str| {
            let mut to = flate2::write::GzEncoder::new(Vec::new(), Default::default());
            std::io::Write::write_all(&mut to, text.as_bytes()).unwrap();
            to.finish().unwrap()
        };
        for (why, headers, body, expected) in [
            (
                "JSON",
                &[("content-type", "application/json")][..],
                MAP.as_bytes().to_vec(),
                true,
            ),
            (
                "bytes",
                &[("content-type", "application/octet-stream")],
                MAP.as_bytes().to_vec(),
                true,
            ),
            (
                "text",
                &[("content-type", "text/plain")],
                MAP.as_bytes().to_vec(),
                true,
            ),
            ("no type", &[], format!("\u{feff}{MAP}").into_bytes(), true),
            (
                "a line against scripts",
                &[],
                format!(")]}}'\n{MAP}").into_bytes(),
                true,
            ),
            (
                "one of parts",
                &[],
                br#"{"version":3,"sections":[]}"#.to_vec(),
                true,
            ),
            ("gzip", &[("content-encoding", "gzip")], gzip(MAP), true),
            (
                // Longer than what is kept inflated.
                "gzip of 20 MB",
                &[("content-encoding", "gzip")],
                gzip(&MAP.replace("AAAA", &"AAAA;".repeat(4 << 20))),
                true,
            ),
            (
                "a page",
                &[("content-type", "text/html")],
                b"<title>Shop</title>".to_vec(),
                false,
            ),
            ("an error", &[], br#"{"error":"not found"}"#.to_vec(), false),
            ("nothing", &[], Vec::new(), false),
        ] {
            assert_eq!(is_map(&message(headers, &body)), expected, "{why}");
        }
    }
}
