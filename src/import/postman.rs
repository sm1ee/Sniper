//! A Postman collection, 2.0 or 2.1. Its scripts are not run, its files are not
//! opened, and its Authorization tab is not read.

use std::collections::HashMap;

use serde_json::{json, Value};
use url::Url;

use crate::not_called::{Described, Named};

/// How long a text can get by its variables, each of which can name others,
/// and all the requests of a file together.
const MAX_TEXT_BYTES: usize = 256 * 1024;
const MAX_BYTES: usize = 8 * 1024 * 1024;

/// The variables that the collection itself has.
type Variables = HashMap<String, String>;

pub(super) fn is_one(file: &Value) -> bool {
    file["item"].is_array() && file["info"].is_object()
}

/// The requests, and how many have no address. `place` gives an address that
/// starts at no host one, as for a description.
pub(super) fn read(file: &Value, place: impl Fn(&str) -> Option<Url>) -> (Vec<Named>, usize) {
    let variables: Variables = list(&file["variable"])
        .filter_map(|it| {
            let name = it["key"].as_str().or(it["id"].as_str())?;
            Some((name.to_string(), plain(&it["value"])))
        })
        .collect();
    let (mut named, mut unread, mut left) = (Vec::new(), 0, MAX_BYTES);
    let mut items: Vec<_> = list(&file["item"]).collect();
    items.reverse();
    while let Some(item) = items.pop() {
        if item["item"].is_array() {
            let at = items.len();
            items.extend(list(&item["item"]));
            items[at..].reverse();
        } else {
            let read = endpoint(&item["request"], &variables, &place);
            let size = |it: &Named| {
                it.request
                    .as_ref()
                    .map_or(0, |it| it.path.len() + it.body.len())
            };
            match read.filter(|it| size(it) <= left) {
                Some(it) => {
                    left -= size(&it);
                    named.push(it);
                }
                None => unread += 1,
            }
        }
    }
    (named, unread)
}

fn endpoint(
    request: &Value,
    variables: &Variables,
    place: &impl Fn(&str) -> Option<Url>,
) -> Option<Named> {
    let fill = |value: &Value| filled(plain(value), variables);
    // A request can be its URL alone, and a URL its text.
    let url = if request.is_string() {
        request
    } else {
        &request["url"]
    };
    let text = fill(if url.is_string() { url } else { &url["raw"] });
    let text = text.trim().split('#').next().unwrap_or_default();
    if text.is_empty() {
        return None;
    }
    let after_scheme = text.split_once("://").map_or(text, |(_, rest)| rest);
    let at = after_scheme.find(['/', '?']).unwrap_or(after_scheme.len());
    let (host, rest) = after_scheme.split_at(at);
    let address = if host.is_empty() || host.contains("{{") {
        // Its host is in an environment, which is another file.
        place("")?
    } else if text.contains("://") {
        Url::parse(&text[..text.len() - rest.len()]).ok()?
    } else {
        // As Postman takes it.
        Url::parse(&format!("http://{host}")).ok()?
    };
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    // `:id` is a value that the collection can have.
    let values = |part: &str, or: &dyn Fn(&str) -> String| {
        let Some(name) = part.strip_prefix(':').filter(|name| !name.is_empty()) else {
            return part.to_string();
        };
        let value = list(&url["variable"]).find(|it| it["key"] == name);
        let value = value.map(|it| fill(&it["value"])).unwrap_or_default();
        if value.is_empty() {
            format!("{{{name}}}")
        } else {
            or(&value)
        }
    };
    let shape = |part: &str| values(part, &|_| format!("{{{}}}", &part[1..]));
    let value = |part: &str| values(part, &str::to_string);
    let join = |of: &dyn Fn(&str) -> String| path.split('/').map(of).collect::<Vec<_>>().join("/");

    let method = request["method"].as_str().filter(|it| !it.is_empty());
    let method = fill(&json!(method.unwrap_or("GET")));
    let mut named = Named::described(&address, &join(&shape), &method)?;
    let mut sent = Described {
        path: Named::described(&address, &join(&value), &method)?
            .path()
            .to_string(),
        ..Described::default()
    };
    if !query.is_empty() {
        let query = query.replace(' ', "%20").replace(char::is_control, "");
        sent.path += &format!("?{query}");
    }
    let is_on = |it: &&Value| it["disabled"] != true;
    if let Some(lines) = request["header"].as_str() {
        for (name, value) in lines.lines().filter_map(|line| line.split_once(':')) {
            sent.push_header(name.trim(), &filled(value.to_string(), variables));
        }
    }
    for header in list(&request["header"]).filter(is_on) {
        sent.push_header(&fill(&header["key"]), &fill(&header["value"]));
    }
    let body = &request["body"];
    let mode = body["mode"].as_str().unwrap_or_default();
    let has_kind = sent
        .headers
        .iter()
        .any(|it| it.name.eq_ignore_ascii_case("content-type"));
    match mode {
        "raw" => {
            sent.body = fill(&body["raw"]);
            if !has_kind && body.pointer("/options/raw/language") == Some(&json!("json")) {
                sent.push_header("Content-Type", "application/json");
            }
        }
        "graphql" => {
            let variables = fill(&body["graphql"]["variables"]);
            let variables: Value = serde_json::from_str(&variables).unwrap_or(json!({}));
            let body = json!({ "query": fill(&body["graphql"]["query"]), "variables": variables });
            sent.body = body.to_string();
            if !has_kind {
                sent.push_header("Content-Type", "application/json");
            }
        }
        "urlencoded" | "formdata" => {
            let fields: Vec<_> = list(&body[mode])
                .filter(is_on)
                .map(|it| {
                    (
                        fill(&it["key"]),
                        (it["type"] != "file").then(|| fill(&it["value"])),
                    )
                })
                .collect();
            sent.headers
                .retain(|it| !it.name.eq_ignore_ascii_case("content-type"));
            sent.set_form(mode == "formdata", &fields);
        }
        _ => {}
    }
    named.request = Some(sent);
    Some(named)
}

/// With the variables that the collection has. Any other stays as it is.
fn filled(mut text: String, variables: &Variables) -> String {
    // A value can name another.
    for _ in 0..5 {
        let (mut whole, mut rest, mut is_done) = (String::new(), text.as_str(), true);
        while let Some(at) = rest.find("{{") {
            let Some(end) = rest[at..].find("}}").map(|end| at + end) else {
                break;
            };
            whole += &rest[..at];
            match variables.get(rest[at + 2..end].trim()) {
                Some(value) if whole.len() + value.len() <= MAX_TEXT_BYTES => {
                    whole += value;
                    is_done = false;
                }
                _ => whole += &rest[at..end + 2],
            }
            rest = &rest[end + 2..];
        }
        whole += rest;
        text = whole;
        if is_done {
            break;
        }
    }
    text
}

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn plain(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collection(items: Value) -> Value {
        json!({
            "info": { "name": "Shop", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json" },
            "variable": [
                { "key": "host", "value": "api.example.com" }, { "key": "root", "value": "https://{{host}}/v2" },
                { "key": "loop", "value": "{{loop}}{{loop}}" },
            ],
            "item": items,
        })
    }

    fn shown(items: Value, base: Option<&str>) -> (Vec<String>, usize) {
        let base = base.map(|it| Url::parse(it).unwrap());
        let (named, unread) = read(&collection(items), |_| base.clone());
        let shown = named.iter().map(|it| {
            let sent = it.request.as_ref().unwrap();
            let headers = sent
                .headers
                .iter()
                .map(|it| format!(" {}={}", it.name, it.value));
            let headers = headers.collect::<String>();
            let method = it.method.as_ref().unwrap();
            format!(
                "{method} {}{} -> {}{headers} {}",
                it.origin,
                it.path(),
                sent.path,
                sent.body
            )
        });
        (shown.collect(), unread)
    }

    // What the file has no value for stays as the person wrote it, to be seen.
    #[test]
    fn a_collection_is_read_with_its_own_variables() {
        let (shown, unread) = shown(
            json!([
                { "name": "Orders", "item": [{ "request": {
                    "method": "GET",
                    "header": [{ "key": "X-Shop", "value": "{{shop}}" }, { "key": "X-Off", "value": "1", "disabled": true }],
                    "url": { "raw": "{{root}}/orders/:id?page={{page}}&of=1", "variable": [{ "key": "id", "value": "1042" }] },
                } }] },
                { "request": { "method": "POST", "url": "{{root}}/orders",
                    "body": { "mode": "raw", "raw": "{\"sku\":\"{{sku}}\"}", "options": { "raw": { "language": "json" } } } } },
                { "request": { "method": "POST", "url": "{{baseUrl}}/login/:tenant",
                    "body": { "mode": "urlencoded", "urlencoded": [{ "key": "user", "value": "a b" }, { "key": "x", "disabled": true }] } } },
                { "request": { "method": "PUT", "url": "https://{{elsewhere}}/pic",
                    "body": { "mode": "formdata", "formdata": [{ "key": "f", "type": "file", "src": "/etc/passwd" }] } } },
                { "request": "localhost:3000/plain" },
                { "request": { "url": { "raw": "" } } },
            ]),
            Some("https://shop.example.com/api/"),
        );
        assert_eq!(unread, 1);
        assert_eq!(
            shown[..3],
            [
                "GET https://api.example.com/v2/orders/{id} -> /v2/orders/1042?page={{page}}&of=1 X-Shop={{shop}} ",
                "POST https://api.example.com/v2/orders -> /v2/orders Content-Type=application/json {\"sku\":\"{{sku}}\"}",
                "POST https://shop.example.com/api/login/{tenant} -> /api/login/{tenant} Content-Type=application/x-www-form-urlencoded user=a+b",
            ]
        );
        assert!(shown[3].starts_with(
            "PUT https://shop.example.com/api/pic -> /api/pic Content-Type=multipart/form-data"
        ));
        assert!(!shown[3].contains("passwd") && shown[3].contains("filename=\"file\""));
        assert_eq!(shown[4], "GET http://localhost:3000/plain -> /plain ");
    }

    #[test]
    fn a_variable_that_names_itself_comes_to_an_end() {
        let raw = "{{loop}}".repeat(2_000);
        let (shown, _) = shown(
            json!([{ "request": { "method": "POST", "url": "{{root}}/", "body": { "mode": "raw", "raw": raw } } }]),
            None,
        );
        assert!(shown[0].len() < 2 * MAX_TEXT_BYTES, "{}", shown[0].len());
    }
}
