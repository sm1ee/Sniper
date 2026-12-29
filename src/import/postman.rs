//! A Postman collection, 2.0 or 2.1. Its scripts are not run, its files are not
//! opened, and its Authorization tab is not read.

use std::{cell::Cell, collections::HashMap};

use serde_json::{json, Value};
use url::Url;

use crate::{
    graphql,
    not_called::{Described, Named},
};

/// How long a text can get by its variables, each of which can name others.
const MAX_TEXT_BYTES: usize = 256 * 1024;
/// And all texts of a file together, with each step on the way to them. One
/// without a letter takes some room too.
const MAX_BYTES: usize = 32 * 1024 * 1024;
const TEXT_BYTES: usize = 32;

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
    let (mut named, mut unread, left) = (Vec::new(), 0, Cell::new(MAX_BYTES));
    let mut items: Vec<_> = list(&file["item"]).collect();
    items.reverse();
    while let Some(item) = items.pop() {
        if item["item"].is_array() {
            let at = items.len();
            items.extend(list(&item["item"]));
            items[at..].reverse();
        } else {
            match endpoint(&item["request"], &variables, &left, &place) {
                Some(it) => named.push(it),
                None => unread += 1,
            }
        }
    }
    (named, unread)
}

/// None too when its texts are longer than what is `left` for the file.
fn endpoint(
    request: &Value,
    variables: &Variables,
    left: &Cell<usize>,
    place: &impl Fn(&str) -> Option<Url>,
) -> Option<Named> {
    let fill = |value: &Value| filled(plain(value), variables, left);
    // A request can be its URL alone, and a URL its text.
    let url = if request.is_string() {
        request
    } else {
        &request["url"]
    };
    let whole = url.as_str().or(url["raw"].as_str()).unwrap_or_default();
    let text = match whole {
        "" => of_its_parts(url),
        whole => whole.to_string(),
    };
    let text = filled(text, variables, left)?;
    let text = text.trim().split('#').next().unwrap_or_default();
    if text.is_empty() {
        return None;
    }
    // One in the path or the query is a value, such as where a sign-in goes back to.
    let scheme = text.find("://");
    let scheme = scheme.filter(|at| !text[..*at].contains(['/', '?']));
    let after_scheme = scheme.map_or(text, |at| &text[at + 3..]);
    let at = after_scheme.find(['/', '?']).unwrap_or(after_scheme.len());
    let (host, rest) = after_scheme.split_at(at);
    let address = if host.is_empty() || host.contains("{{") {
        // Its host is in an environment, which is another file.
        place("")?
    } else if scheme.is_some() {
        Url::parse(&text[..text.len() - rest.len()]).ok()?
    } else {
        // As Postman takes it.
        Url::parse(&format!("http://{host}")).ok()?
    };
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    // `:id` is a value that the collection can have.
    let mut own: HashMap<&str, &Value> = HashMap::new();
    for it in list(&url["variable"]) {
        own.entry(it["key"].as_str().unwrap_or_default())
            .or_insert(&it["value"]);
    }
    let values = |part: &str, or: &dyn Fn(&str) -> String| {
        let Some(name) = part.strip_prefix(':').filter(|name| !name.is_empty()) else {
            return Some(part.to_string());
        };
        let value = match own.get(name) {
            Some(value) => fill(value)?,
            None => String::new(),
        };
        Some(if value.is_empty() {
            format!("{{{name}}}")
        } else {
            or(&value)
        })
    };
    let shape = |part: &str| values(part, &|_| format!("{{{}}}", &part[1..]));
    let value = |part: &str| values(part, &str::to_string);
    let join = |of: &dyn Fn(&str) -> Option<String>| {
        Some(
            path.split('/')
                .map(of)
                .collect::<Option<Vec<_>>>()?
                .join("/"),
        )
    };

    let method = request["method"].as_str().filter(|it| !it.is_empty());
    let method = fill(&json!(method.unwrap_or("GET")))?;
    let mut named = Named::described(&address, &join(&shape)?, &method)?;
    let mut sent = Described {
        path: Named::described(&address, &join(&value)?, &method)?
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
            let value = filled(value.to_string(), variables, left)?;
            sent.push_header(name.trim(), &value);
        }
    }
    for header in list(&request["header"]).filter(is_on) {
        sent.push_header(&fill(&header["key"])?, &fill(&header["value"])?);
    }
    let body = &request["body"];
    let mode = body["mode"].as_str().unwrap_or_default();
    let mut asks = None;
    let has_kind = sent
        .headers
        .iter()
        .any(|it| it.name.eq_ignore_ascii_case("content-type"));
    match mode {
        "raw" => {
            sent.body = fill(&body["raw"])?;
            let language = body.pointer("/options/raw/language");
            let kind = match language.and_then(Value::as_str) {
                Some("json") => Some("application/json"),
                Some("xml") => Some("application/xml"),
                Some("html") => Some("text/html"),
                Some("javascript") => Some("application/javascript"),
                Some("text") => Some("text/plain"),
                _ => None,
            };
            if let Some(kind) = kind.filter(|_| !has_kind) {
                sent.push_header("Content-Type", kind);
            }
        }
        "graphql" => {
            // A value that the file does not have makes them no JSON, and stays
            // to be seen, as in a raw body.
            let variables = fill(&body["graphql"]["variables"])?;
            let variables = Some(variables.trim()).filter(|it| !it.is_empty());
            let query = json!(fill(&body["graphql"]["query"])?);
            asks = Some(json!({ "query": query }).to_string());
            let variables = variables.unwrap_or("{}");
            sent.body = format!("{{\"query\":{query},\"variables\":{variables}}}");
            if !has_kind {
                sent.push_header("Content-Type", "application/json");
            }
        }
        "urlencoded" | "formdata" => {
            let fields = list(&body[mode]).filter(is_on).map(|it| {
                let value = match it["type"] == "file" {
                    true => None,
                    false => Some(fill(&it["value"])?),
                };
                Some((fill(&it["key"])?, value))
            });
            let fields: Vec<_> = fields.collect::<Option<_>>()?;
            sent.headers
                .retain(|it| !it.name.eq_ignore_ascii_case("content-type"));
            sent.set_form(mode == "formdata", &fields);
        }
        _ => {}
    }
    let operations = graphql::of(&sent.path, asks.as_ref().unwrap_or(&sent.body));
    named.operation = operations.and_then(|it| it.names.into_iter().next());
    named.request = Some(sent);
    Some(named)
}

/// The text of a URL that has its parts alone, as the schema lets a tool write it.
fn of_its_parts(url: &Value) -> String {
    let joined = |of: &Value, by: &str| {
        let parts = list(of).map(|it| plain(it.get("value").unwrap_or(it)));
        let parts = parts.collect::<Vec<_>>().join(by);
        of.as_str().map_or(parts, str::to_string)
    };
    let query = list(&url["query"]).filter(|it| it["disabled"] != true);
    let query = query.map(|it| match &it["value"] {
        Value::Null => plain(&it["key"]),
        value => format!("{}={}", plain(&it["key"]), plain(value)),
    });
    let path = joined(&url["path"], "/");
    let mut text = joined(&url["host"], ".");
    for (before, part) in [
        (":", plain(&url["port"])),
        ("/", path.trim_start_matches('/').to_string()),
        ("?", query.collect::<Vec<_>>().join("&")),
    ] {
        if !part.is_empty() {
            text = text + before + &part;
        }
    }
    match url["protocol"].as_str() {
        Some(protocol) if !text.is_empty() => format!("{protocol}://{text}"),
        _ => text,
    }
}

/// With the variables that the collection has. Any other stays as it is.
fn filled(mut text: String, variables: &Variables, left: &Cell<usize>) -> Option<String> {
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
        let Some(rest) = left.get().checked_sub(whole.len() + TEXT_BYTES) else {
            // A shorter one may still find room, but not after any number.
            left.set(left.get().saturating_sub(MAX_TEXT_BYTES));
            return None;
        };
        left.set(rest);
        text = whole;
        if is_done {
            break;
        }
    }
    Some(text)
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

    // Postman adds the type that the person picked for the text.
    #[test]
    fn a_raw_body_has_the_type_of_its_language() {
        let raw = |language: Value, headers: Value| {
            json!({ "request": { "method": "POST", "url": "https://api.example.com/x", "header": headers,
                "body": { "mode": "raw", "raw": "<a/>", "options": { "raw": { "language": language } } } } })
        };
        for (language, headers, kind) in [
            (json!("json"), json!([]), " Content-Type=application/json"),
            (json!("xml"), json!([]), " Content-Type=application/xml"),
            (json!("html"), json!([]), " Content-Type=text/html"),
            (json!("text"), json!([]), " Content-Type=text/plain"),
            (
                json!("javascript"),
                json!([]),
                " Content-Type=application/javascript",
            ),
            (json!("other"), json!([]), ""),
            (Value::Null, json!([]), ""),
            (
                json!("xml"),
                json!([{ "key": "content-type", "value": "application/soap+xml" }]),
                " content-type=application/soap+xml",
            ),
        ] {
            let (shown, _) = shown(json!([raw(language, headers)]), None);
            assert_eq!(
                shown,
                [format!("POST https://api.example.com/x -> /x{kind} <a/>")]
            );
        }
    }

    // The value can be in an environment, which is another file. What was made
    // of such variables was `{}`, with no sign that there was one.
    #[test]
    fn the_variables_of_graphql_stay_as_the_person_wrote_them() {
        let query = "query Get($id: ID!) { order(id: $id) { id } }";
        for (variables, expected) in [
            (json!("{\"id\": {{orderId}}}"), "{\"id\": {{orderId}}}"),
            (
                json!("{\"host\": \"{{host}}\"}"),
                "{\"host\": \"api.example.com\"}",
            ),
            (json!({ "id": 7 }), "{\"id\":7}"),
            (json!(" "), "{}"),
            (json!(null), "{}"),
        ] {
            let body = json!({ "mode": "graphql",
                "graphql": { "query": query, "variables": variables } });
            let url = "https://example.com/graphql";
            let one = json!([{ "request": { "method": "POST", "url": url, "body": body } }]);
            let (named, _) = read(&collection(one), |_| None);
            let sent = &named[0].request.as_ref().unwrap().body;
            let query = json!(query);
            assert_eq!(
                *sent,
                format!("{{\"query\":{query},\"variables\":{expected}}}")
            );
            assert_eq!(named[0].operation.as_deref(), Some("query Get"));
        }
    }

    // The schema lets a tool write the parts alone. Such a request was one that
    // could not be read.
    #[test]
    fn a_url_without_its_text_is_made_of_its_parts() {
        for (url, expected) in [
            (
                json!({ "protocol": "https", "host": ["api", "example", "com"], "port": "8443",
                    "path": ["v2", "orders", ":id"],
                    "query": [{ "key": "page", "value": "2" }, { "key": "off", "value": "1", "disabled": true },
                              { "key": "all" }],
                    "variable": [{ "key": "id", "value": "1042" }] }),
                "https://api.example.com:8443/v2/orders/{id} -> /v2/orders/1042?page=2&all",
            ),
            (
                json!({ "host": ["{{root}}"], "path": ["orders"] }),
                "https://api.example.com/v2/orders -> /v2/orders",
            ),
            (
                json!({ "host": "example.com", "path": "/plain/one" }),
                "http://example.com/plain/one -> /plain/one",
            ),
            (
                json!({ "host": ["{{baseUrl}}"] }),
                "https://shop.example.com/api/ -> /api/",
            ),
            (
                json!({ "protocol": "https", "host": ["example", "com"],
                    "path": ["a", { "type": "string", "value": "b" }] }),
                "https://example.com/a/b -> /a/b",
            ),
        ] {
            let one = json!([{ "request": { "url": url } }]);
            let (shown, unread) = shown(one, Some("https://shop.example.com/api/"));
            assert_eq!(shown, [format!("GET {expected} ")], "{url}");
            assert_eq!(unread, 0);
        }
        // One without either has no address.
        let none = json!([{ "request": { "url": { "path": [] } } }, { "request": { "url": {} } }]);
        assert_eq!(shown(none, Some("https://shop.example.com/")).1, 2);
    }

    // Those that sign in have the address to go back to in their query.
    #[test]
    fn a_url_in_the_query_is_not_the_address() {
        for (url, expected) in [
            (
                "{{baseUrl}}/authorize?client_id=1&redirect_uri=https://app.example.com/cb",
                "GET https://shop.example.com/api/authorize -> /api/authorize?client_id=1&redirect_uri=https://app.example.com/cb ",
            ),
            (
                "localhost:3000/login?next=https://app.example.com/",
                "GET http://localhost:3000/login -> /login?next=https://app.example.com/ ",
            ),
            (
                "example.com?next=https://app.example.com",
                "GET http://example.com/ -> /?next=https://app.example.com ",
            ),
            (
                "https://example.com/go/http://app.example.com/",
                "GET https://example.com/go/http://app.example.com/ -> /go/http://app.example.com/ ",
            ),
        ] {
            let (shown, unread) = shown(
                json!([{ "request": { "url": url } }]),
                Some("https://shop.example.com/api/"),
            );
            assert_eq!((shown, unread), (vec![expected.to_string()], 0), "{url}");
        }
    }

    // One long variable can stand in any number of places of a request.
    #[test]
    fn a_collection_makes_no_more_text_than_its_limit() {
        let variables = HashMap::from([("v".to_string(), "x".repeat(200_000))]);
        let fields = |mode: &str| {
            let fields = vec![json!({ "key": "a", "value": "{{v}}" }); 500];
            json!({ "url": "http://example.com/", "body": { "mode": mode, mode: fields } })
        };
        for (why, request) in [
            (
                "its headers",
                json!({ "url": "http://example.com/", "header": vec![json!({ "key": "a", "value": "{{v}}" }); 500] }),
            ),
            (
                "its headers as text",
                json!({ "url": "http://example.com/", "header": "a: {{v}}\n".repeat(500) }),
            ),
            (
                "its path",
                json!({ "url": {
                    "raw": format!("http://example.com{}", "/:a".repeat(500)),
                    "variable": [{ "key": "a", "value": "{{v}}" }],
                } }),
            ),
            ("its form", fields("urlencoded")),
            ("its form in parts", fields("formdata")),
            (
                "fields without a text",
                json!({ "url": "http://example.com/", "body": {
                    "mode": "formdata", "formdata": vec![json!({}); 1_000_000],
                } }),
            ),
        ] {
            let left = Cell::new(MAX_BYTES);
            let made = endpoint(&request, &variables, &left, &|_| None);
            let size = made.map_or(0, |it| it.request.unwrap().size());
            assert!(size < 2 * MAX_BYTES, "{why}: {size}");
            assert!(left.get() < MAX_BYTES / 2, "{why}");
        }
        // One that has no room leaves it to the others.
        let raw = "x".repeat(MAX_BYTES);
        let (shown, unread) = shown(
            json!([
                { "request": { "url": "http://example.com/", "body": { "mode": "raw", "raw": raw } } },
                { "request": "http://example.com/plain" },
            ]),
            None,
        );
        assert_eq!((shown.len(), unread), (1, 1));
    }

    #[test]
    fn the_values_of_a_path_are_found_without_reading_all_for_each() {
        let all = |one: &dyn Fn(usize) -> String| (0..60_000).map(one).collect::<String>();
        let variables: Vec<_> = (0..60_000)
            .map(|at| json!({ "key": format!("a{at}"), "value": "1" }))
            .collect();
        let raw = format!("http://example.com{}", all(&|at| format!("/:a{at}")));
        let request = json!({ "url": { "raw": raw, "variable": variables } });
        let (send, came) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (shown, _) = shown(json!([{ "request": request }]), None);
            let _ = send.send(shown[0].ends_with("/1/1/1 "));
        });
        let wait = std::time::Duration::from_secs(30);
        assert!(came.recv_timeout(wait).expect("it takes too long"));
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
