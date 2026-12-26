//! A request for an endpoint of an API description, made of the values that
//! the description has for it.

use std::{borrow::Cow, collections::HashMap};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use url::form_urlencoded;

use crate::model::HeaderRecord;

/// How many `$ref` and schemas can stand in each other: one can have itself in it.
const MAX_DEPTH: usize = 8;
/// What the values of one request may take, about in bytes, and those of a
/// whole description: one long example can stand behind every endpoint.
pub(super) const MAX_REQUEST: usize = 64 * 1024;
pub(super) const MAX_DOCUMENT: usize = 16 * 1024 * 1024;
/// Of a path or an operation, and how many types a body can have.
pub(super) const MAX_PARAMETERS: usize = 200;
/// An address or a path with its values: a server takes none that is longer.
pub(super) const MAX_ADDRESS: usize = 8 * 1024;
/// No text of a form has it.
const BOUNDARY: &str = "sniper-3f1c9d27";

/// A request that a description or a collection has, or has the values for.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Described {
    /// With its values, where there are any, and its query.
    pub path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<HeaderRecord>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
}

impl Described {
    /// About, in bytes.
    pub(crate) fn size(&self) -> usize {
        let headers = self.headers.iter();
        let headers =
            headers.map(|it| std::mem::size_of::<HeaderRecord>() + it.name.len() + it.value.len());
        self.path.len() + self.body.len() + headers.sum::<usize>()
    }

    /// Nothing that a file says can end the line.
    pub(crate) fn push_header(&mut self, name: &str, value: &str) {
        let is_name = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
        if name.is_empty() || !name.bytes().all(is_name) || value.chars().any(char::is_control) {
            return;
        }
        let (name, value) = (name.to_string(), value.trim().to_string());
        self.headers.push(HeaderRecord { name, value });
    }

    /// The fields of a form, and the type it is sent as. A field without a
    /// value is a file, which the person has to choose.
    pub(crate) fn set_form(&mut self, is_multipart: bool, fields: &[(String, Option<String>)]) {
        if is_multipart {
            for (name, value) in fields {
                let name = name.replace(['"', '\r', '\n'], "_");
                let file = if value.is_none() {
                    "; filename=\"file\""
                } else {
                    ""
                };
                let value = value.as_deref().unwrap_or_default();
                self.body += &format!(
                    "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"{file}\r\n\r\n{value}\r\n"
                );
            }
            self.body += &format!("--{BOUNDARY}--\r\n");
            let kind = format!("multipart/form-data; boundary={BOUNDARY}");
            return self.push_header("Content-Type", &kind);
        }
        let mut form = form_urlencoded::Serializer::new(String::new());
        for (name, value) in fields {
            form.append_pair(name, value.as_deref().unwrap_or_default());
        }
        self.body = form.finish();
        self.push_header("Content-Type", "application/x-www-form-urlencoded");
    }
}

/// `text` with the value of each `{name}` that has one, or None where it gets
/// too long: one value can stand in it a hundred thousand times.
pub(super) fn filled<'a>(
    text: &str,
    value: impl Fn(&str) -> Option<Cow<'a, str>>,
) -> Option<String> {
    let mut parts = text.split('{');
    let mut whole = parts.next()?.to_string();
    for part in parts {
        let named = part.split_once('}');
        match named.and_then(|(name, rest)| Some((value(name)?, rest))) {
            Some((value, rest)) => whole.extend([&*value, rest]),
            None => whole.extend(["{", part]),
        }
        if whole.len() > MAX_ADDRESS {
            return None;
        }
    }
    (whole.len() <= MAX_ADDRESS).then_some(whole)
}

/// Makes the requests of one description.
pub(super) struct Examples<'a> {
    document: &'a Value,
    left_of_request: usize,
    left: usize,
}

impl<'a> Examples<'a> {
    pub(super) fn new(document: &'a Value) -> Self {
        Self {
            document,
            left_of_request: 0,
            left: MAX_DOCUMENT,
        }
    }

    /// `path` has a `{name}` for each value in it. One that the description
    /// has no value for stays.
    pub(super) fn request(
        &mut self,
        item: &'a Value,
        operation: &'a Value,
        path: &str,
    ) -> Option<Described> {
        self.left_of_request = MAX_REQUEST.min(self.left);
        let before = self.left_of_request;
        let made = self.request_within(item, operation, path);
        self.left -= before - self.left_of_request;
        made
    }

    fn request_within(
        &mut self,
        item: &'a Value,
        operation: &'a Value,
        path: &str,
    ) -> Option<Described> {
        let mut parameters: Vec<&Value> = Vec::new();
        for of in [item, operation] {
            let of = of.get("parameters").and_then(Value::as_array);
            for parameter in of.into_iter().flatten().take(MAX_PARAMETERS) {
                let parameter = self.whole(parameter);
                // Its name is written again for each operation that has it.
                if !self.spend(parameter["name"].as_str().map_or(0, str::len)) {
                    return None;
                }
                // One of the operation takes the place of the path's.
                let is_same =
                    |it: &&Value| ["name", "in"].iter().all(|key| it[key] == parameter[key]);
                parameters.retain(|it| !is_same(it));
                parameters.push(parameter);
            }
        }
        let mut request = Described::default();
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let mut in_path = HashMap::new();
        let mut query: Vec<_> = (!query.is_empty())
            .then(|| query.to_string())
            .into_iter()
            .collect();
        let (mut cookies, mut form) = (Vec::new(), Vec::new());
        let mut body = None;
        for parameter in parameters {
            let name = parameter["name"].as_str().unwrap_or_default();
            // Swagger 2.0 has the type beside the name.
            let schema = self.whole(parameter.get("schema").unwrap_or(parameter));
            let given = self.given(parameter).or_else(|| self.given(schema));
            let is_wanted = given.is_some() || parameter["required"] == true;
            let place = parameter["in"].as_str().unwrap_or_default();
            if !is_wanted && !matches!(place, "path" | "body" | "formData") {
                continue;
            }
            let is_file = parameter["type"] == "file";
            let value = given.or_else(|| self.sample(schema, 0));
            match place {
                "path" => {
                    // A word that only says "string" says less than the name.
                    if let Some(value) = value.filter(|it| it != "string") {
                        in_path.insert(name, crate::agent::hidden::encoded(&plain(&value)));
                    }
                }
                "query" => {
                    let mut pairs = form_urlencoded::Serializer::new(String::new());
                    let values = match (value.unwrap_or_default(), joined_by(parameter)) {
                        (Value::Array(all), Some(by)) if !all.is_empty() => {
                            let all = all.iter().map(plain).collect::<Vec<_>>();
                            vec![Value::String(all.join(by))]
                        }
                        (value, _) => each(value),
                    };
                    for value in values {
                        if !self.spend(name.len()) {
                            return None;
                        }
                        pairs.append_pair(name, &plain(&value));
                    }
                    query.push(pairs.finish());
                }
                "header" => {
                    // OpenAPI has other places for these.
                    let elsewhere = ["accept", "content-type", "authorization"];
                    if !elsewhere.contains(&name.to_ascii_lowercase().as_str()) {
                        request.push_header(name, &plain(&value.unwrap_or_default()));
                    }
                }
                "cookie" => {
                    cookies.push(format!("{name}={}", plain(&value.unwrap_or_default())));
                }
                "formData" => {
                    let value = (!is_file).then(|| plain(&value.unwrap_or_default()));
                    form.push((name.to_string(), value));
                }
                "body" => body = value,
                _ => {}
            }
        }
        let filled = filled(path, |name| in_path.get(name).map(|it| it.as_str().into()))?;
        self.spend(filled.len().saturating_sub(path.len()));
        if !cookies.is_empty() {
            request.push_header("Cookie", &cookies.join("; "));
        }
        query.retain(|it| !it.is_empty());
        let query = query.join("&");
        request.path = if query.is_empty() {
            filled
        } else {
            format!("{filled}?{query}")
        };

        let described = operation.get("requestBody").map(|it| self.whole(it));
        let kinds = described
            .and_then(|it| it.get("content"))
            .and_then(Value::as_object);
        let kinds = kinds.into_iter().flatten().take(MAX_PARAMETERS);
        let best = kinds
            .take_while(|(kind, _)| self.spend(kind.len()))
            .min_by_key(|(kind, _)| rank(kind));
        if let Some((kind, media)) = best {
            let schema = media.get("schema").unwrap_or(&Value::Null);
            let value = self.given(media).or_else(|| self.sample(schema, 0));
            set_body(&mut request, kind, value);
        } else if !form.is_empty() {
            let consumes = operation.get("consumes").or(self.document.get("consumes"));
            let is_multipart = form.iter().any(|(_, value)| value.is_none())
                || consumes.is_some_and(|it| it[0] == "multipart/form-data");
            request.set_form(is_multipart, &form);
        } else if body.is_some() {
            let consumes = operation.get("consumes").or(self.document.get("consumes"));
            let kinds = consumes.and_then(Value::as_array).into_iter().flatten();
            let kind = kinds
                .filter_map(Value::as_str)
                .take(MAX_PARAMETERS)
                .take_while(|kind| self.spend(kind.len()))
                .min_by_key(|kind| rank(kind));
            set_body(&mut request, kind.unwrap_or("application/json"), body);
        }
        // One with a part of its values is no request that the description has.
        (self.left_of_request > 0).then_some(request)
    }

    /// What a `$ref` stands for. One that leads out of the document is left
    /// out: nothing is asked for, and no file is opened.
    pub(super) fn whole(&self, mut value: &'a Value) -> &'a Value {
        for _ in 0..MAX_DEPTH {
            let Some(target) = value.get("$ref").and_then(Value::as_str) else {
                return value;
            };
            let pointer = target
                .strip_prefix('#')
                .filter(|it| it.len() <= MAX_ADDRESS)
                .map(|it| it.replace("%7B", "{").replace("%7D", "}"));
            let found = pointer.and_then(|it| self.document.pointer(&it));
            value = found.unwrap_or(&Value::Null);
        }
        &Value::Null
    }

    /// The value that the description gives itself.
    fn given(&mut self, of: &'a Value) -> Option<Value> {
        let first = match of.get("examples") {
            Some(Value::Array(all)) => all.first(),
            Some(Value::Object(all)) => all
                .values()
                .next()
                .and_then(|it| self.whole(it).get("value")),
            _ => None,
        };
        let value = of.get("example").or(first);
        let value = value
            .or_else(|| of.get("x-example"))
            .or_else(|| of.get("default"));
        self.copied(value.or_else(|| of.get("const"))?)
    }

    /// A value that fits a schema.
    fn sample(&mut self, schema: &'a Value, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH || !self.spend(8) {
            return None;
        }
        let schema = self.whole(schema);
        if let Some(given) = self.given(schema) {
            return Some(given);
        }
        if let Some(first) = schema.pointer("/enum/0") {
            return self.copied(first);
        }
        let mut object = Map::new();
        for part in schema
            .get("allOf")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            match self.sample(part, depth + 1) {
                Some(Value::Object(part)) => object.extend(part),
                Some(whole) if object.is_empty() => return Some(whole),
                _ => {}
            }
        }
        for (name, property) in schema
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if !self.spend(name.len()) || self.whole(property)["readOnly"] == true {
                continue;
            }
            if let Some(value) = self.sample(property, depth + 1) {
                object.insert(name.clone(), value);
            }
        }
        if !object.is_empty() {
            return Some(Value::Object(object));
        }
        for either in ["oneOf", "anyOf"] {
            if let Some(first) = schema.get(either).and_then(|it| it.get(0)) {
                return self.sample(first, depth + 1);
            }
        }
        let kind = match schema.get("type") {
            // `null` beside the type, in OpenAPI 3.1.
            Some(Value::Array(kinds)) => kinds
                .iter()
                .filter_map(Value::as_str)
                .find(|it| *it != "null"),
            Some(kind) => kind.as_str(),
            None => schema.get("items").map(|_| "array"),
        };
        Some(match kind? {
            "object" => json!({}),
            "array" => {
                let item = schema
                    .get("items")
                    .and_then(|it| self.sample(it, depth + 1));
                Value::Array(item.into_iter().collect())
            }
            "integer" | "number" => schema
                .get("minimum")
                .filter(|it| it.is_number())
                .cloned()
                .unwrap_or(json!(1)),
            "boolean" => json!(true),
            "string" => match schema["format"].as_str().unwrap_or_default() {
                // A file.
                "binary" => Value::Null,
                format => json!(text_of(format)),
            },
            _ => return None,
        })
    }

    fn copied(&mut self, value: &Value) -> Option<Value> {
        if !self.spend(8 + value.as_str().map_or(0, str::len)) {
            return None;
        }
        Some(match value {
            Value::Array(all) => all
                .iter()
                .map(|it| self.copied(it))
                .collect::<Option<_>>()?,
            Value::Object(all) => {
                let mut copy = Map::new();
                for (name, value) in all {
                    if !self.spend(name.len()) {
                        return None;
                    }
                    copy.insert(name.clone(), self.copied(value)?);
                }
                Value::Object(copy)
            }
            other => other.clone(),
        })
    }

    fn spend(&mut self, bytes: usize) -> bool {
        self.left_of_request = self.left_of_request.saturating_sub(bytes);
        self.left_of_request > 0
    }
}

/// A text of a format, as OpenAPI or a scalar of GraphQL names it.
pub(super) fn text_of(format: &str) -> &'static str {
    match format {
        "date" => "2026-01-01",
        "date-time" | "datetime" => "2026-01-01T00:00:00Z",
        "uuid" => "00000000-0000-0000-0000-000000000000",
        "email" => "user@example.com",
        "uri" | "url" => "https://example.com/",
        _ => "string",
    }
}

/// The type of a body to choose first.
fn rank(kind: &str) -> usize {
    let kind = kind.to_ascii_lowercase();
    // `*/*` is what a framework writes that did not say.
    let kinds = [
        "json",
        "*/*",
        "x-www-form-urlencoded",
        "multipart/form-data",
    ];
    kinds
        .iter()
        .position(|it| kind.contains(it))
        .unwrap_or(kinds.len())
}

fn set_body(request: &mut Described, kind: &str, value: Option<Value>) {
    let fields = |value: Option<Value>| match value {
        Some(Value::Object(fields)) => fields
            .into_iter()
            .map(|(name, value)| (name, (!value.is_null()).then(|| plain(&value))))
            .collect(),
        _ => Vec::new(),
    };
    match rank(kind) {
        0 | 1 => {
            let kind = if kind.contains('*') {
                "application/json"
            } else {
                kind
            };
            request.push_header("Content-Type", kind);
            request.body = match value {
                None => String::new(),
                // An example can be the text of the JSON.
                Some(Value::String(text)) if serde_json::from_str::<Value>(&text).is_ok() => text,
                Some(value) => serde_json::to_string_pretty(&value).unwrap_or_default(),
            };
        }
        rank @ (2 | 3) => request.set_form(rank == 3, &fields(value)),
        _ => {
            request.push_header("Content-Type", kind);
            if let Some(Value::String(text)) = value.filter(|it| it != "string") {
                request.body = text;
            }
        }
    }
}

/// What stands between the values of a list that is one pair in the query. None
/// where each value has a pair of its own.
fn joined_by(parameter: &Value) -> Option<&'static str> {
    // Swagger 2.0 has the type beside the name, and a word for it.
    if parameter["type"] == "array" {
        return match parameter["collectionFormat"].as_str() {
            Some("multi") => None,
            Some("pipes") => Some("|"),
            Some("ssv") => Some(" "),
            Some("tsv") => Some("\t"),
            _ => Some(","),
        };
    }
    let (by, explode) = match parameter["style"].as_str() {
        Some("pipeDelimited") => ("|", false),
        Some("spaceDelimited") => (" ", false),
        _ => (",", true),
    };
    let explode = parameter["explode"].as_bool().unwrap_or(explode);
    (!explode).then_some(by)
}

fn each(value: Value) -> Vec<Value> {
    match value {
        Value::Array(all) => all,
        one => vec![one],
    }
}

/// A value as it stands in a URL, a header or a form.
fn plain(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Array(all) => all.iter().map(plain).collect::<Vec<_>>().join(","),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::super::described;
    use super::*;

    /// Each endpoint of a description with the request that its values make.
    fn shown(document: Value) -> Vec<String> {
        let base = url::Url::parse("https://example.com/").unwrap();
        let (named, _) = described(
            &document,
            |address| base.join(address).ok(),
            &Cell::default(),
        )
        .unwrap();
        let shown = named.iter().map(|it| {
            let sent = it.request.as_ref().expect("a request");
            let headers = sent
                .headers
                .iter()
                .map(|it| format!(" {}={}", it.name, it.value));
            let headers = headers.collect::<String>();
            // JSON is written over more lines, for the editor.
            let body = match serde_json::from_str::<Value>(&sent.body) {
                Ok(body) => body.to_string(),
                Err(_) => sent.body.clone(),
            };
            let (method, path) = (it.method.as_deref().unwrap(), it.path());
            format!(
                "{method} {}{path} -> {}{headers} {body}",
                it.origin, sent.path
            )
        });
        shown.collect()
    }

    #[test]
    fn openapi_3_gives_a_request_of_its_examples() {
        let document = json!({
            "openapi": "3.1.0",
            "servers": [{ "url": "https://{zone}.example.com/v2", "variables": { "zone": { "default": "eu" } } }],
            "components": {
                "parameters": { "Page": { "name": "page", "in": "query", "schema": { "type": "integer", "default": 2 } } },
            },
            "paths": {
                "/orders/{orderId}": {
                    "parameters": [{ "name": "orderId", "in": "path", "required": true, "schema": { "type": "integer" }, "example": 1042 }],
                    "get": { "parameters": [
                        { "$ref": "#/components/parameters/Page" },
                        { "name": "sort", "in": "query", "schema": { "type": "string" } },
                        { "name": "q", "in": "query", "required": true, "example": "a b&c" },
                        { "name": "X-Shop", "in": "header", "required": true, "schema": { "type": "string", "enum": ["eu"] } },
                        { "name": "Authorization", "in": "header", "required": true, "schema": { "type": "string" } },
                    ] },
                },
                "/users/{name}/files/{id}": { "get": { "parameters": [
                    { "name": "name", "in": "path", "schema": { "type": "string" } },
                    { "name": "id", "in": "path", "schema": { "type": "string", "examples": ["a/b"] } },
                ] } },
                "/login": { "post": { "requestBody": { "content": {
                    "application/xml": {},
                    "application/x-www-form-urlencoded": { "schema": { "properties": { "user": { "type": "string", "example": "a b" } } } },
                } } } },
                "/raw": { "servers": [{ "url": "/inner" }], "put": { "requestBody": { "content": { "text/plain": { "example": "hi" } } } } },
                "/elsewhere": { "post": { "requestBody": { "content": { "application/json": { "schema": { "$ref": "https://example.org/x.json#/A" } } } } } },
            },
        });
        let shown = shown(document);
        assert_eq!(
            shown[..5],
            [
                "POST https://eu.example.com/v2/elsewhere -> /v2/elsewhere Content-Type=application/json ",
                "POST https://eu.example.com/v2/login -> /v2/login Content-Type=application/x-www-form-urlencoded user=a+b",
                "GET https://eu.example.com/v2/orders/{orderId} -> /v2/orders/1042?page=2&q=a+b%26c X-Shop=eu ",
                "PUT https://example.com/inner/raw -> /inner/raw Content-Type=text/plain hi",
                "GET https://eu.example.com/v2/users/{name}/files/{id} -> /v2/users/{name}/files/a%2Fb ",
            ]
        );
    }

    // csv is what Swagger 2.0 says of a list that says nothing.
    #[test]
    fn a_list_in_the_query_is_written_as_the_description_says() {
        let ids = |more: Value| {
            let mut it = json!({ "name": "ids", "in": "query", "example": [1, 2] });
            let more = more.as_object().unwrap().clone();
            it.as_object_mut().unwrap().extend(more);
            it
        };
        let list = json!({ "type": "array", "items": { "type": "integer" } });
        let v2 = |format: Option<&str>| {
            let mut it = ids(list.clone());
            if let Some(format) = format {
                it["collectionFormat"] = json!(format);
            }
            json!({ "swagger": "2.0", "host": "example.com",
                    "paths": { "/v2": { "get": { "parameters": [it] } } } })
        };
        let v3 = |mut more: Value| {
            more["schema"] = list.clone();
            json!({ "openapi": "3.0.0", "paths": { "/v3": { "get": { "parameters": [ids(more)] } } } })
        };
        for (document, query) in [
            (v2(None), "ids=1%2C2"),
            (v2(Some("csv")), "ids=1%2C2"),
            (v2(Some("pipes")), "ids=1%7C2"),
            (v2(Some("ssv")), "ids=1+2"),
            (v2(Some("tsv")), "ids=1%092"),
            (v2(Some("multi")), "ids=1&ids=2"),
            (v3(json!({})), "ids=1&ids=2"),
            (
                v3(json!({ "style": "form", "explode": true })),
                "ids=1&ids=2",
            ),
            (
                v3(json!({ "style": "form", "explode": false })),
                "ids=1%2C2",
            ),
            (v3(json!({ "style": "pipeDelimited" })), "ids=1%7C2"),
            (
                v3(json!({ "style": "spaceDelimited", "explode": false })),
                "ids=1+2",
            ),
            (
                v3(json!({ "style": "pipeDelimited", "explode": true })),
                "ids=1&ids=2",
            ),
        ] {
            let shown = shown(document.clone());
            assert!(
                shown[0].ends_with(&format!("?{query} ")),
                "{shown:?} {document}"
            );
        }
    }

    // YAML makes a number of a port without quotes. The import then said that
    // the file names no host.
    #[test]
    fn a_cookie_and_a_port_that_is_a_number_are_read() {
        let cookie = |name: &str, more: Value| {
            let mut it = json!({ "name": name, "in": "cookie", "schema": { "type": "string" } });
            it.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            it
        };
        let document = json!({
            "openapi": "3.0.0",
            "servers": [{ "url": "https://api.example.com:{port}/v1", "variables": { "port": { "default": 8443 } } }],
            "paths": { "/orders": {
                "get": { "parameters": [
                    cookie("tenant", json!({ "required": true, "example": "acme" })),
                    cookie("debug", json!({})),
                    cookie("lang", json!({ "example": "en" })),
                ] },
                "head": {}, "options": {},
            } },
        });
        assert_eq!(
            shown(document.clone()),
            ["GET https://api.example.com:8443/v1/orders -> /v1/orders Cookie=tenant=acme; lang=en "]
        );
        let place = |address: &str| url::Url::parse(address).ok();
        let (_, unread) = described(&document, place, &Cell::default()).unwrap();
        // A gateway writes `options` at each path, for CORS: nobody misses them.
        assert_eq!(unread, 0);
    }

    // A schema can have itself in it, and one long example can stand behind
    // each of ten thousand endpoints.
    #[test]
    fn a_body_is_made_of_its_schema_within_a_limit() {
        let order = json!({ "type": "object", "properties": {
            "id": { "type": "integer", "readOnly": true },
            "sku": { "type": "string", "example": "A-1" },
            "state": { "enum": ["open", "paid"] },
            "count": { "type": ["null", "integer"], "minimum": 3 },
            "to": { "allOf": [{ "$ref": "#/definitions/Address" }, { "properties": { "zip": { "default": "1000" } } }] },
            "tags": { "type": "array", "items": { "type": "string", "format": "uuid" } },
        } });
        let node = json!({ "type": "object", "properties": {
            "a": { "$ref": "#/definitions/Node" }, "b": { "$ref": "#/definitions/Node" },
            "c": { "$ref": "#/definitions/Node" }, "d": { "$ref": "#/definitions/Node" },
        } });
        let body = |of: &str| json!([{ "in": "body", "name": "it", "schema": { "$ref": format!("#/definitions/{of}") } }]);
        let mut document = json!({
            "swagger": "2.0", "host": "api.example.com", "basePath": "/v1", "schemes": ["http", "https"],
            "definitions": {
                "Order": order, "Node": node,
                "Address": { "properties": { "mail": { "type": "string", "format": "email" } } },
            },
            "paths": {
                "/orders": { "post": { "parameters": body("Order") } },
                "/pictures": { "post": { "parameters": [
                    { "in": "formData", "name": "title", "type": "string", "default": "x" },
                    { "in": "formData", "name": "file", "type": "file" },
                ] } },
            },
        });
        let made = shown(document.clone());
        assert_eq!(
            made[0],
            "POST https://api.example.com/v1/orders -> /v1/orders Content-Type=application/json \
             {\"count\":3,\"sku\":\"A-1\",\"state\":\"open\",\"tags\":[\"00000000-0000-0000-0000-000000000000\"],\
             \"to\":{\"mail\":\"user@example.com\",\"zip\":\"1000\"}}"
        );
        assert!(made[1].contains("Content-Type=multipart/form-data; boundary="));
        assert!(made[1].contains("name=\"title\"\r\n\r\nx\r\n"));
        assert!(made[1].contains("name=\"file\"; filename=\"file\"\r\n\r\n\r\n"));

        document["paths"] = json!({});
        document["definitions"]["Long"] = json!({ "example": "x".repeat(MAX_REQUEST / 2) });
        for at in 0..2_000 {
            let of = if at % 2 == 0 { "Long" } else { "Node" };
            document["paths"][format!("/p{at}")] = json!({ "post": { "parameters": body(of) } });
        }
        let base = url::Url::parse("https://example.com/").unwrap();
        let (named, _) = described(&document, |_| Some(base.clone()), &Cell::default()).unwrap();
        assert_eq!(
            named.len(),
            2_000,
            "each is listed, with a request or without"
        );
        let sizes = named
            .iter()
            .filter_map(|it| Some(it.request.as_ref()?.body.len()));
        assert!(sizes.sum::<usize>() < 2 * MAX_DOCUMENT);
    }

    // What a description says once can stand in each of its endpoints, many
    // times in one of them, and in what it says elsewhere.
    #[test]
    fn a_description_makes_no_more_text_than_its_limits() {
        let named = |name: &str| json!({ "default": format!("{{{name}}}").repeat(10) });
        let chain = json!({ "url": "https://example.com/{a}", "variables": {
            "a": named("b"), "b": named("c"), "c": named("d"), "d": named("e"), "e": named("f"),
            "f": { "default": "x".repeat(100) },
        } });
        let often = json!({
            "url": format!("/{}", "{v}".repeat(1_000)),
            "variables": { "v": { "default": "x".repeat(10_000) } },
        });
        let one = json!({ "/one": { "get": {} } });
        let shared = |count: usize| {
            let paths = (0..count).map(|at| (format!("/p{at}"), json!({ "$ref": "#/shared" })));
            Value::Object(paths.collect())
        };
        let parameters = |place: &str, name: usize, example: Value| {
            let all = (0..100).map(|at| {
                let name = format!("{at}{}", "n".repeat(name));
                json!({ "name": name, "in": place, "required": true, "example": example })
            });
            json!({ "get": { "parameters": all.collect::<Vec<_>>() } })
        };
        let long = "x".repeat(100_000);
        let body = json!({ "content": { format!("text/{long}"): { "example": "a" } } });
        let mut over = Vec::new();
        for (why, document) in [
            (
                "variables that name each other",
                json!({ "servers": [chain], "paths": one }),
            ),
            (
                "a variable that is there a thousand times",
                json!({ "servers": [often], "paths": one }),
            ),
            (
                "a value that is in one path a thousand times",
                json!({ "paths": { (format!("/{}", "{v}".repeat(1_000))): { "get": { "parameters": [
                    { "name": "v", "in": "path", "example": "x".repeat(50_000) },
                ] } } } }),
            ),
            (
                "a long address before each path",
                json!({ "servers": [{ "url": format!("/{long}") }], "paths": shared(1_000), "shared": { "get": {} } }),
            ),
            (
                "long names of headers in each endpoint",
                json!({ "paths": shared(1_000), "shared": parameters("header", 1_000, json!("a")) }),
            ),
            (
                "a long name before each value of a list",
                json!({ "paths": shared(5), "shared": parameters("query", 1_000, json!(vec!["a"; 50])) }),
            ),
            (
                "a long type of a body in each endpoint",
                json!({ "paths": shared(1_000), "shared": { "post": { "requestBody": body } } }),
            ),
            (
                "more endpoints than a list has room for",
                json!({ "paths": shared(100_000), "shared": { "get": {}, "put": {}, "post": {} } }),
            ),
        ] {
            let mut document = document;
            document["openapi"] = json!("3.0.0");
            let base = url::Url::parse("https://example.com/").unwrap();
            let (named, _) = described(
                &document,
                |address| base.join(address).ok(),
                &Cell::default(),
            )
            .unwrap();
            let size = serde_json::to_string(&named).unwrap().len();
            if size > 2 * 1024 * 1024 {
                over.push((why, size));
            }
        }
        assert!(over.is_empty(), "{over:?}");
    }
}
