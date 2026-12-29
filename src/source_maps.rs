//! Source maps: the code of an app as it was written, with its names and its
//! comments. A browser asks for one only while its developer tools are open.
//! Nothing else reads one: the page, `sniper-cli`, the agent and the scanner
//! have it from here.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    fmt,
    hash::{DefaultHasher, Hash, Hasher},
};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{
    de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor},
    Serialize,
};
use url::Url;

use crate::{
    match_replace::header_map,
    model::{decode_content_encoding_limited, MessageRecord},
    scanner::percent_decode,
};

/// Of one that came compressed and is too long to be kept inflated.
const MAX_BYTES: usize = 128 * 1024 * 1024;
/// Files of one map. The largest apps have a third of it.
const MAX_FILES: usize = 50_000;
/// Of the names of all its files.
const MAX_NAMES: usize = 16 * 1024 * 1024;
const NO_NAME: &str = "(no name)";
/// Of the name of a map in a script.
const MAX_ADDRESS: usize = 4 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct SourceMap {
    /// Those of the app, then the libraries, each part by name.
    pub files: Vec<File>,
    /// The body ends before the map does, or the map has more than is read of
    /// one, so files can be missing.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    /// Files that it names and has no text of.
    #[serde(skip_serializing_if = "is_zero")]
    pub without_text: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct File {
    /// Its path in the app. No two of a map have the same.
    pub name: String,
    /// What the map calls it: `webpack://shop/./src/pay.ts?4c1f`.
    pub source: String,
    /// In bytes.
    pub size: usize,
    /// It is of a package or of the bundler.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub library: bool,
    /// A list leaves it out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

impl SourceMap {
    /// The map with the text of the file `name` alone, or of none of them.
    pub fn only(mut self, name: Option<&str>) -> Result<Self, String> {
        let Some(name) = name else {
            self.files.iter_mut().for_each(|file| file.text = None);
            return Ok(self);
        };
        self.files.retain(|file| file.name == name);
        match self.files.is_empty() {
            true => Err(format!("The source map has no file {name}.")),
            false => Ok(self),
        }
    }
}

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
/// one in a text of its own, where the line goes on after it. `hasTexts` in
/// web/sources.js has the same rule for the tab that shows the files.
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
pub fn is_map(response: &MessageRecord) -> bool {
    text_of(response).is_some_and(|text| json_of(&text).is_some())
}

/// The files of the map that a response is, or that the script in it has inside.
pub fn of(response: &MessageRecord) -> Option<SourceMap> {
    let text = text_of(response)?;
    let mut map = match json_of(&text) {
        Some(json) => read(json),
        None => {
            let (kind, data) = comment(&text)?.strip_prefix("data:")?.split_once(',')?;
            let map = match kind.ends_with(";base64") {
                true => String::from_utf8(STANDARD.decode(data).ok()?).ok()?,
                false => percent_decode(data),
            };
            read(json_of(&map)?)
        }
    };
    map.partial |= response.preview_truncated;
    Some(map)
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

/// One map, or one of the `sections` of a map.
#[derive(Default)]
struct Part {
    root: Option<String>,
    sources: Vec<Option<String>>,
    texts: Vec<Option<String>>,
}

fn read(json: &str) -> SourceMap {
    let mut parts = Vec::new();
    // What was read of one that is cut off stays in `parts`.
    let whole = Read(&mut parts, &mut 0).deserialize(&mut serde_json::Deserializer::from_str(json));
    let mut map = SourceMap {
        partial: whole.is_err(),
        ..Default::default()
    };
    let (mut names, mut seen) = (HashSet::new(), HashSet::new());
    let mut counts = HashMap::<String, usize>::new();
    // A root is in the map once and in the name of each file, so 100 KB could
    // make gigabytes. A real map has the texts too, and is longer than its names.
    let mut room = MAX_NAMES.min(json.len() + (1 << 20));
    'parts: for part in parts {
        let root = part.root.as_deref().unwrap_or_default();
        let root = root.trim_end_matches('/');
        let mut texts = part.texts.into_iter();
        for source in part.sources {
            let Some(text) = texts.next().flatten() else {
                map.without_text += 1;
                continue;
            };
            let source = joined(root, source.unwrap_or_default());
            let Some(left) = room.checked_sub(source.len()) else {
                map.partial = true;
                break 'parts;
            };
            room = left;
            let mut name = name_of(&source);
            let library = is_library(&source, &name);
            // A module of webpack can be there many times: the parts of a Vue
            // file differ, and two builds of one do not.
            let mut hasher = DefaultHasher::new();
            text.hash(&mut hasher);
            if !seen.insert((name.clone(), hasher.finish())) {
                continue;
            }
            let first = name.clone();
            let count = counts.entry(name.clone()).or_insert(1);
            while !names.insert(name.clone()) {
                *count += 1;
                name = format!("{first} ({count})");
            }
            map.files.push(File {
                name,
                source,
                size: text.len(),
                library,
                text: Some(text),
            });
        }
    }
    map.files
        .sort_by(|a, b| (a.library, &a.name).cmp(&(b.library, &b.name)));
    map
}

fn joined(root: &str, source: String) -> String {
    match root.is_empty() || source.starts_with('/') || source.contains("://") {
        true => source,
        false => format!("{root}/{source}"),
    }
}

/// The path that a person knows the file by.
fn name_of(source: &str) -> String {
    // The name of a package can have a slash in it: `webpack://@acme/shop/./src`.
    let path = match source.split_once("://") {
        Some((_, rest)) => {
            let starts = ["/./", "/../"].iter().filter_map(|dots| rest.find(dots));
            &rest[starts.min().or(rest.find('/')).unwrap_or(0)..]
        }
        None => source,
    };
    let path = path.split('?').next().unwrap_or(path);
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." | "[project]" => {}
            ".." => drop(parts.pop()),
            _ => parts.push(part),
        }
    }
    let name = parts.join("/").replace(char::is_control, "");
    match name.is_empty() {
        true => NO_NAME.to_string(),
        false => name,
    }
}

fn is_library(source: &str, name: &str) -> bool {
    let is_a_part = |folder: &str| name.split('/').any(|part| part == folder);
    // Up to webpack 3 a package was in `./~/react/`.
    ["node_modules", "bower_components", "~"].map(is_a_part) != [false; 3]
        || ["webpack/", "(webpack)", "external ", "ignored|", "vite/", "[turbopack]"]
            .iter()
            .any(|start| name.starts_with(start))
        // What a plugin of Rollup adds, and a module that webpack makes itself.
        || source.contains('\0')
        || name == NO_NAME && source.contains("://")
}

/// Reads a map into `Part`s as it goes along, and counts their names and texts.
struct Read<'a>(&'a mut Vec<Part>, &'a mut usize);

impl<'de> DeserializeSeed<'de> for Read<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, from: D) -> Result<(), D::Error> {
        from.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Read<'_> {
    type Value = ();

    fn expecting(&self, to: &mut fmt::Formatter) -> fmt::Result {
        to.write_str("a source map")
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sections: A) -> Result<(), A::Error> {
        while sections.next_element_seed(Read(self.0, self.1))?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut part = Part::default();
        let read = loop {
            let key = match map.next_key::<Cow<str>>() {
                Ok(Some(key)) => key,
                Ok(None) => break Ok(()),
                Err(error) => break Err(error),
            };
            let read = match &*key {
                "sources" => map.next_value_seed(Texts(&mut part.sources, self.1)),
                "sourcesContent" => map.next_value_seed(Texts(&mut part.texts, self.1)),
                "sourceRoot" => map.next_value().map(|root| part.root = root),
                "sections" | "map" => map.next_value_seed(Read(self.0, self.1)),
                _ => map.next_value::<IgnoredAny>().map(drop),
            };
            if read.is_err() {
                break read;
            }
        };
        if !part.sources.is_empty() {
            self.0.push(part);
        }
        read
    }
}

struct Texts<'a>(&'a mut Vec<Option<String>>, &'a mut usize);

impl<'de> DeserializeSeed<'de> for Texts<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, from: D) -> Result<(), D::Error> {
        from.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Texts<'_> {
    type Value = ();

    fn expecting(&self, to: &mut fmt::Formatter) -> fmt::Result {
        to.write_str("a list of texts")
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut texts: A) -> Result<(), A::Error> {
        while let Some(text) = texts.next_element()? {
            // A file has a name and a text.
            if *self.1 >= 2 * MAX_FILES {
                return Err(serde::de::Error::custom("too many files"));
            }
            *self.1 += 1;
            self.0.push(text);
        }
        Ok(())
    }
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

    // Each as its tool writes it, with the mappings where they stand there. The
    // files of the app are before the bar, the libraries after it.
    #[test]
    fn the_files_of_a_map_have_the_names_that_the_app_knows() {
        for (why, map, expected) in [
            (
                "webpack 5",
                r#"{"version":3,"file":"static/js/main.4c1f0a2b.js","mappings":"mBACA,MAAMA","sources":["webpack://shop/./node_modules/react/index.js","webpack://shop/./src/api/orders.ts?9d1c","webpack://shop/external var \"React\"","webpack://shop/webpack/bootstrap","webpack://shop/webpack/runtime/load script"],"sourcesContent":["a","b","c","d","e"],"names":["orders"],"sourceRoot":""}"#,
                "src/api/orders.ts=b | external var \"React\"=c node_modules/react/index.js=a webpack/bootstrap=d webpack/runtime/load script=e",
            ),
            (
                "a name with a scope, and a package beside the app",
                r#"{"version":3,"mappings":"","sources":["webpack://@acme/shop/./src/a.ts","webpack://@acme/shop/../../packages/ui/src/Button.tsx","webpack://shop/src/app/app.component.ts"],"sourcesContent":["a","b","c"]}"#,
                "packages/ui/src/Button.tsx=b src/a.ts=a src/app/app.component.ts=c |",
            ),
            (
                "the parts of a Vue file, one of them twice",
                r#"{"version":3,"mappings":"","sources":["webpack://shop/./src/App.vue?3dfd","webpack://shop/./src/App.vue","webpack://shop/src/App.vue","webpack://shop/./src/App.vue?vue&type=script&lang=js"],"sourcesContent":["a","b","b","c"]}"#,
                "src/App.vue=a src/App.vue (2)=b src/App.vue (3)=c |",
            ),
            (
                "webpack 3",
                r#"{"version":3,"sources":["webpack:///webpack/bootstrap d1f94c1f","webpack:///./~/react/react.js","webpack:///./src/index.js"],"names":[],"mappings":"AAAA","file":"main.js","sourcesContent":["a","b","c"],"sourceRoot":""}"#,
                "src/index.js=c | webpack/bootstrap d1f94c1f=a ~/react/react.js=b",
            ),
            (
                "Create React App",
                r#"{"version":3,"sources":["../node_modules/ms/index.js","../webpack/bootstrap","api/orders.js"],"names":[],"mappings":"AAAA","sourceRoot":"","sourcesContent":["a","b","c"]}"#,
                "api/orders.js=c | node_modules/ms/index.js=a webpack/bootstrap=b",
            ),
            (
                "Vite",
                r#"{"version":3,"file":"index-DZbzHO6D.js","sources":["../../vite/modulepreload-polyfill","../../\u0000vite/preload-helper.js","../../node_modules/.pnpm/react@18.3.1/node_modules/react/index.js","../../src/pages/Orders.tsx"],"sourcesContent":["a","b","c","d"],"names":["o"],"mappings":"0BAAA"}"#,
                "src/pages/Orders.tsx=d | node_modules/.pnpm/react@18.3.1/node_modules/react/index.js=c vite/modulepreload-polyfill=a vite/preload-helper.js=b",
            ),
            (
                "Next.js, whose first module is of webpack",
                r#"{"version":3,"file":"static/chunks/pages/orders-1f2e.js","mappings":"","sources":["webpack://_N_E/?d3f4","webpack://_N_E/./pages/orders/[id].tsx?ab12","webpack://_N_E/./node_modules/next/dist/client/link.js"],"sourcesContent":["a","b","c"],"names":[],"sourceRoot":""}"#,
                "pages/orders/[id].tsx=b | (no name)=a node_modules/next/dist/client/link.js=c",
            ),
            (
                "Next.js with Turbopack, in sections",
                r#"{"version":3,"sources":[],"sections":[{"offset":{"line":2,"column":0},"map":{"version":3,"sources":["turbopack:///[project]/app/orders/page.tsx"],"sourcesContent":["a"],"names":[],"mappings":""}},{"offset":{"line":9,"column":0},"map":{"version":3,"sources":["turbopack:///[turbopack]/browser/runtime/base/runtime-base.ts"],"sourcesContent":["b"],"names":[],"mappings":""}},{"offset":{"line":12,"column":0},"map":null}]}"#,
                "app/orders/page.tsx=a | [turbopack]/browser/runtime/base/runtime-base.ts=b",
            ),
            (
                "esbuild",
                "{\n  \"version\": 3,\n  \"sources\": [\"../src/api.ts\", \"../node_modules/ms/index.js\", \"<stdin>\"],\n  \"sourcesContent\": [\"a\", \"b\", \"c\"],\n  \"mappings\": \";AAAA\",\n  \"names\": []\n}\n",
                "<stdin>=c src/api.ts=a | node_modules/ms/index.js=b",
            ),
            (
                "tsc, with a root",
                r#"{"version":3,"file":"a.js","sourceRoot":"https://shop.example.com/src/","sources":["a.ts","/b.ts"],"sourcesContent":["a","b"],"names":[],"mappings":""}"#,
                "b.ts=b src/a.ts=a |",
            ),
            (
                "files without a name or without a text",
                r#"{"version":3,"sources":[null,"a.ts","b.ts","c.ts","a\nb.ts"],"sourcesContent":["a",null,"b"],"mappings":""}"#,
                "(no name)=a b.ts=b | 3 without text",
            ),
            (
                "no text at all",
                r#"{"version":3,"sources":["a.ts"],"names":[],"mappings":""}"#,
                "| 1 without text",
            ),
            (
                "a line against scripts",
                ")]}'\n{\"version\":3,\"sources\":[\"a.ts\"],\"sourcesContent\":[\"a\"],\"mappings\":\"\"}",
                "a.ts=a |",
            ),
            (
                "cut off in a text",
                r#"{"version":3,"mappings":"AAAA","sources":["a.ts","b.ts"],"sourcesContent":["a","the first li"#,
                "a.ts=a | 1 without text, cut off",
            ),
            (
                "cut off in the second section",
                r#"{"version":3,"sections":[{"map":{"sources":["a.ts"],"sourcesContent":["a"],"mappings":""}},{"map":{"sources":["b.ts"],"sourc"#,
                "a.ts=a | 1 without text, cut off",
            ),
            (
                "cut off in its mappings",
                r#"{"version":3,"mappings":"AAAA;AAAA"#,
                "| cut off",
            ),
        ] {
            let map = of(&message(&[], map.as_bytes())).expect(why);
            let named = |library: bool| {
                let files = map.files.iter().filter(|file| file.library == library);
                let of_file = |file: &File| {
                    assert_eq!(file.size, file.text.as_ref().unwrap().len());
                    format!("{}={}", file.name, file.text.as_ref().unwrap())
                };
                files.map(of_file).collect::<Vec<_>>().join(" ")
            };
            let mut said = Vec::new();
            if map.without_text > 0 {
                said.push(format!("{} without text", map.without_text));
            }
            said.extend(map.partial.then(|| "cut off".to_string()));
            let parts = [&named(false), "|", &named(true), &said.join(", ")];
            let parts: Vec<_> = parts.into_iter().filter(|it| !it.is_empty()).collect();
            assert_eq!(parts.join(" "), expected, "{why}");
        }
    }

    #[test]
    fn a_script_has_its_map_inside() {
        let map = r#"{"version":3,"sources":["src/a.ts"],"sourcesContent":["a"],"mappings":""}"#;
        let coded = url::form_urlencoded::byte_serialize(map.as_bytes()).collect::<String>();
        for named in [
            format!(
                "application/json;charset=utf-8;base64,{}",
                STANDARD.encode(map)
            ),
            format!("application/json,{coded}"),
        ] {
            let script = format!("a();\n//# sourceMappingURL=data:{named}\n");
            let map = of(&message(&[], script.as_bytes())).expect(&script);
            assert_eq!(map.files[0].name, "src/a.ts");
            assert_eq!(map.clone().only(None).unwrap().files[0].text, None);
            let file = map.clone().only(Some("src/a.ts")).unwrap();
            assert_eq!(file.files[0].text.as_deref(), Some("a"));
            assert!(map.only(Some("a.ts")).is_err());
        }
        for other in [
            "a()",
            "a()\n//# sourceMappingURL=a.js.map",
            "{\"items\":[]}",
            "",
        ] {
            assert_eq!(of(&message(&[], other.as_bytes())), None, "{other}");
        }
    }

    // A server chooses the root, the names, how many there are and how many are
    // the same. None of it may make much more than it sent: a scan reads each map.
    #[test]
    fn a_map_makes_no_more_than_its_size_allows() {
        // One part of a map for each root. No two files have the same text.
        let map = |roots: Vec<String>, names: Vec<String>| {
            let part = |(at, root): (usize, &String)| {
                let texts: Vec<_> = (0..names.len()).map(|of| format!("{at} {of}")).collect();
                let part = serde_json::json!({
                    "sourceRoot": root, "sources": names, "sourcesContent": texts,
                });
                format!(r#"{{"map":{part}}}"#)
            };
            let parts: Vec<_> = roots.iter().enumerate().map(part).collect();
            format!(r#"{{"version":3,"sections":[{}]}}"#, parts.join(","))
        };
        let numbers = |count: usize| (0..count).map(|at| at.to_string()).collect::<Vec<_>>();
        let same = |count: usize| vec!["a".to_string(); count];
        let mut taken: Vec<_> = (2..25_000).map(|at| format!("a ({at})")).collect();
        taken.extend(same(25_000));
        let mut wrong = Vec::new();
        for (why, map) in [
            ("a long root", map(vec!["a".repeat(40_000)], numbers(5_000))),
            (
                "a root of slashes",
                map(vec!["/".repeat(1 << 20)], numbers(40_000)),
            ),
            (
                "a root for each section",
                map(vec!["a".repeat(4_000); 100], numbers(500)),
            ),
            (
                "many files in each section",
                map(vec![String::new(); 10], numbers(40_000)),
            ),
            (
                "a long name for all",
                map(vec!["b/".repeat(2_000)], same(5_000)),
            ),
            (
                "one name, and its numbers are taken",
                map(vec![String::new()], taken),
            ),
        ] {
            let body = message(&[], map.as_bytes());
            let start = std::time::Instant::now();
            let list = of(&body).expect(why).only(None).unwrap();
            let took = start.elapsed();
            // Each file has its name twice there, and what JSON puts beside it.
            let longest = 2 * (map.len() + (1 << 20)) + 100 * MAX_FILES;
            let (count, bytes) = (
                list.files.len(),
                serde_json::to_string(&list).unwrap().len(),
            );
            if !(1..=MAX_FILES).contains(&count) || bytes > longest || took.as_secs() >= 30 {
                let sent = map.len();
                wrong.push(format!(
                    "{why}: {count} files, {bytes} bytes of {sent}, {took:?}"
                ));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
