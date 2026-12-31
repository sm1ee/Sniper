//! The queries and mutations that a GraphQL schema lists, as an introspection
//! answers it: each with a text that asks for it. Subscriptions are left out.

use std::{cell::Cell, collections::HashMap};

use serde_json::{json, Map, Value};
use url::Url;

use super::{
    requests::{text_of, MAX_DOCUMENT, MAX_PARAMETERS, MAX_REQUEST},
    Described, Named, MAX_ENDPOINTS,
};
use crate::graphql::{name_of, Kind};

/// How many types can stand in each other in the example of a value.
const MAX_DEPTH: usize = 4;
/// Fields of one type that are looked at for a text.
const MAX_FIELDS: usize = 500;
/// Of what one text asks for, about in bytes.
const MAX_SELECTION: usize = 16 * 1024;

/// The schema of an answer, or of a file that has what stands in its `data`.
/// Several questions in one request have a list of answers.
pub(crate) fn of(document: &Value) -> Option<&Value> {
    if let Some(answers) = document.as_array() {
        return answers.iter().find_map(of);
    }
    let schema = document.pointer("/data/__schema");
    let schema = schema.or_else(|| document.get("__schema"));
    schema.filter(|it| it.is_object())
}

/// Its operations, for the GraphQL that is `at` an address, and how many it has
/// besides: with a name that is none, or over a limit, and then it is `cut`.
pub(crate) fn listed(schema: &Value, at: &Url, cut: &Cell<bool>) -> (Vec<Named>, usize) {
    let types = schema["types"].as_array().into_iter().flatten();
    let types = types.filter_map(|it| Some((it["name"].as_str()?, it)));
    let mut schema_of = Schema {
        types: types.collect(),
        selections: HashMap::new(),
        left: MAX_DOCUMENT,
    };
    let (mut named, mut besides) = (Vec::new(), 0);
    for (kind, key, usual) in [
        (Kind::Query, "queryType", "Query"),
        (Kind::Mutation, "mutationType", "Mutation"),
    ] {
        // A question can leave out what the type is called.
        let root = match schema.get(key) {
            Some(root) => root["name"].as_str(),
            None => Some(usual),
        };
        let fields = root.and_then(|it| schema_of.types.get(it)?["fields"].as_array());
        for field in fields.into_iter().flatten() {
            let name = field["name"].as_str().and_then(name_of);
            if named.len() >= MAX_ENDPOINTS {
                cut.set(true);
            }
            let Some(name) = name.filter(|_| named.len() < MAX_ENDPOINTS) else {
                besides += 1;
                continue;
            };
            let mut it = Named::of(at, at.path().to_string(), Some("POST"), true);
            it.operation = Some(format!("{} {name}", kind.word()));
            it.by_field = true;
            it.request = schema_of.request(kind, &name, field).map(|body| {
                let mut request = Described {
                    path: it.path.clone(),
                    body,
                    ..Described::default()
                };
                request.push_header("Content-Type", "application/json");
                request
            });
            named.push(it);
        }
    }
    (named, besides)
}

struct Schema<'a> {
    types: HashMap<&'a str, &'a Value>,
    /// What is asked of a type: many operations can answer with the same one.
    selections: HashMap<&'a str, String>,
    /// For all texts, in bytes.
    left: usize,
}

impl<'a> Schema<'a> {
    /// The body that asks for a field. A mutation has no value for its
    /// variables, so a server refuses it until the person gives them. One that
    /// needs none would run, so it gets a variable that turns it on.
    fn request(&mut self, kind: Kind, name: &str, field: &'a Value) -> Option<String> {
        let changes = kind == Kind::Mutation;
        let (mut declared, mut given, mut variables) = (Vec::new(), Vec::new(), Map::new());
        let most = MAX_REQUEST.min(self.left);
        let mut room = most;
        for argument in needed(&field["args"]).take(MAX_PARAMETERS) {
            let name = argument["name"].as_str().and_then(name_of)?;
            declared.push(format!("${name}: {}", written(&argument["type"])?));
            given.push(format!("{name}: ${name}"));
            let value = match changes {
                true => Value::Null,
                false => self.example(&argument["type"], 0, &mut room),
            };
            variables.insert(name, value);
        }
        self.left -= most - room;
        let mut only_if = "";
        if changes && declared.is_empty() {
            declared.push("$run: Boolean!".to_string());
            variables.insert("run".into(), Value::Null);
            only_if = " @include(if: $run)";
        }
        let within = |all: Vec<String>| match all.is_empty() {
            true => String::new(),
            false => format!("({})", all.join(", ")),
        };
        let (declared, given) = (within(declared), within(given));
        let asked = match inner(&field["type"]) {
            Some((kind, _)) if is_plain(kind) => String::new(),
            Some((_, of)) => format!(" {{\n{}  }}", self.selection(of)),
            None => String::new(),
        };
        let query = format!(
            "{} {name}{declared} {{\n  {name}{given}{only_if}{asked}\n}}",
            kind.word()
        );
        let body = json!({ "operationName": name, "query": query, "variables": variables });
        let body = body.to_string();
        self.left = self.left.saturating_sub(body.len());
        Some(body)
    }

    /// The plain fields of a type, and those of the objects in it. A field that
    /// needs a value is left out, and so is the type itself in its own fields.
    fn selection(&mut self, of: &'a str) -> &str {
        if self.left == 0 {
            return "    __typename\n";
        }
        if !self.selections.contains_key(of) {
            let mut text = String::new();
            for (name, kind, inner) in self.fields(of) {
                if text.len() > MAX_SELECTION {
                    break;
                }
                if is_plain(kind) {
                    text += &format!("    {name}\n");
                } else if inner != of {
                    let plain = self.fields(inner).filter(|(_, kind, _)| is_plain(kind));
                    let plain: String = plain.map(|(name, ..)| format!("      {name}\n")).collect();
                    if !plain.is_empty() {
                        text += &format!("    {name} {{\n{plain}    }}\n");
                    }
                }
            }
            if text.is_empty() {
                text += "    __typename\n";
            }
            self.selections.insert(of, text);
        }
        &self.selections[of]
    }

    /// The fields of a type that need no value: the name of each, and the kind
    /// and the name of its type.
    fn fields(&self, of: &str) -> impl Iterator<Item = (String, &'a str, &'a str)> {
        let fields = self.types.get(of).and_then(|it| it["fields"].as_array());
        let fields = fields.into_iter().flatten().take(MAX_FIELDS);
        fields.filter_map(|it| {
            let (kind, inner) = inner(&it["type"])?;
            let name = it["name"].as_str().and_then(name_of)?;
            let is_free = needed(&it["args"]).next().is_none();
            is_free.then_some((name, kind, inner))
        })
    }

    /// A value of a type, with those of its fields that it cannot be without.
    fn example(&self, of: &'a Value, depth: usize, room: &mut usize) -> Value {
        *room = room.saturating_sub(8);
        if depth > MAX_DEPTH || *room == 0 {
            return Value::Null;
        }
        let name = of["name"].as_str().unwrap_or_default();
        let itself = self.types.get(name).copied().unwrap_or(&Value::Null);
        match of["kind"].as_str().unwrap_or_default() {
            "NON_NULL" => self.example(&of["ofType"], depth, room),
            "LIST" => match self.example(&of["ofType"], depth + 1, room) {
                Value::Null => json!([]),
                value => json!([value]),
            },
            "ENUM" => itself["enumValues"][0]["name"].clone(),
            "INPUT_OBJECT" => {
                let mut object = Map::new();
                for field in needed(&itself["inputFields"]) {
                    let name = field["name"].as_str().unwrap_or_default();
                    *room = room.saturating_sub(name.len());
                    if *room == 0 {
                        break;
                    }
                    let value = self.example(&field["type"], depth + 1, room);
                    object.insert(name.to_string(), value);
                }
                Value::Object(object)
            }
            _ => match name.to_ascii_lowercase().as_str() {
                "int" | "float" | "long" | "bigint" | "decimal" => json!(1),
                "boolean" => json!(true),
                "id" => json!("1"),
                format => json!(text_of(format)),
            },
        }
    }
}

/// The arguments, or the fields of an input, that a request has to give.
fn needed(of: &Value) -> impl Iterator<Item = &Value> {
    let all = of.as_array().into_iter().flatten();
    all.filter(|it| it["type"]["kind"] == "NON_NULL" && it["defaultValue"].is_null())
}

fn is_plain(kind: &str) -> bool {
    matches!(kind, "SCALAR" | "ENUM")
}

/// The kind and the name of what a list or a type that is never null holds. A
/// question that does not go deep enough leaves the name out.
fn inner(mut of: &Value) -> Option<(&str, &str)> {
    while of["ofType"].is_object() {
        of = &of["ofType"];
    }
    Some((of["kind"].as_str()?, of["name"].as_str()?))
}

/// A type as a text has it: `[ID!]!`.
fn written(of: &Value) -> Option<String> {
    match of["kind"].as_str()? {
        "NON_NULL" => Some(format!("{}!", written(&of["ofType"])?)),
        "LIST" => Some(format!("[{}]", written(&of["ofType"])?)),
        _ => name_of(of["name"].as_str()?),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn not_null(of: Value) -> Value {
        json!({ "kind": "NON_NULL", "name": null, "ofType": of })
    }

    fn list(of: Value) -> Value {
        json!({ "kind": "LIST", "name": null, "ofType": of })
    }

    fn is(kind: &str, name: &str) -> Value {
        json!({ "kind": kind, "name": name, "ofType": null })
    }

    fn field(name: &str, of: Value, args: Value) -> Value {
        json!({ "name": name, "type": of, "args": args, "isDeprecated": false })
    }

    fn argument(name: &str, of: Value, default: Value) -> Value {
        json!({ "name": name, "type": of, "defaultValue": default })
    }

    /// A shop, as its server answers the question for the schema.
    pub(crate) fn shop() -> Value {
        let scalar = |name: &str| is("SCALAR", name);
        let of = |kind: &str, name: &str, fields: Value| json!({ "kind": kind, "name": name, "fields": fields });
        let id = || not_null(scalar("ID"));
        let filter = json!({ "kind": "INPUT_OBJECT", "name": "Filter", "inputFields": [
            argument("state", not_null(is("ENUM", "State")), Value::Null),
            argument("since", not_null(scalar("DateTime")), Value::Null),
            argument("among", not_null(list(not_null(is("INPUT_OBJECT", "Filter")))), Value::Null),
            argument("page", not_null(scalar("Int")), json!("1")),
            argument("text", scalar("String"), Value::Null),
        ] });
        let order = json!([
            field("id", id(), json!([])),
            field("total", scalar("Float"), json!([])),
            field(
                "price",
                scalar("Float"),
                json!([argument("in", not_null(scalar("String")), Value::Null)])
            ),
            field("customer", not_null(is("OBJECT", "User")), json!([])),
            field("next", is("OBJECT", "Order"), json!([])),
            field("owner", is("UNION", "Owner"), json!([])),
        ]);
        let user = json!([
            field("name", scalar("String"), json!([])),
            field("orders", list(is("OBJECT", "Order")), json!([])),
        ]);
        let mut old = field("oldOrders", scalar("Int"), json!([]));
        old["isDeprecated"] = json!(true);
        let types = json!([
            of("OBJECT", "Root", json!([
                field("orders", not_null(list(not_null(is("OBJECT", "Order")))), json!([
                    argument("first", not_null(scalar("Int")), Value::Null),
                    argument("where", not_null(is("INPUT_OBJECT", "Filter")), Value::Null),
                    argument("after", scalar("String"), Value::Null),
                    argument("size", not_null(scalar("Int")), json!("20")),
                ])),
                old,
                field("owner", is("UNION", "Owner"), json!([])),
                field("no good {", scalar("Int"), json!([])),
            ])),
            of("OBJECT", "Changes", json!([
                field("deleteUsers", scalar("Boolean"), json!([argument("ids", not_null(list(id())), Value::Null)])),
                field("resetAll", is("OBJECT", "User"), json!([argument("why", scalar("String"), Value::Null)])),
            ])),
            of("OBJECT", "News", json!([field("news", scalar("String"), json!([]))])),
            of("OBJECT", "Order", order), of("OBJECT", "User", user), filter,
            { "kind": "ENUM", "name": "State", "enumValues": [{ "name": "OPEN" }, { "name": "PAID" }] },
            { "kind": "UNION", "name": "Owner", "possibleTypes": [is("OBJECT", "User")] },
        ]);
        json!({ "data": { "__schema": {
            "queryType": { "name": "Root" }, "mutationType": { "name": "Changes" },
            "subscriptionType": { "name": "News" }, "types": types,
        } } })
    }

    fn read(document: &Value) -> (Vec<Named>, usize) {
        let at = Url::parse("https://api.example.com/v1/graphql").unwrap();
        listed(of(document).unwrap(), &at, &Cell::default())
    }

    fn body(named: &Named) -> Value {
        serde_json::from_str(&named.request.as_ref().unwrap().body).unwrap()
    }

    #[test]
    fn each_operation_of_a_schema_has_a_text_that_asks_for_it() {
        let (named, besides) = read(&shop());
        assert_eq!(besides, 1, "a name that is none");
        let order = "    id\n    total\n    customer {\n      name\n    }\n";
        let expected = [
            (
                "query orders",
                format!("query orders($first: Int!, $where: Filter!) {{\n  orders(first: $first, where: $where) {{\n{order}  }}\n}}"),
                json!({ "first": 1, "where": {
                    "state": "OPEN", "since": "2026-01-01T00:00:00Z",
                    "among": [{ "state": "OPEN", "since": "2026-01-01T00:00:00Z", "among": [] }],
                } }),
            ),
            ("query oldOrders", "query oldOrders {\n  oldOrders\n}".into(), json!({})),
            ("query owner", "query owner {\n  owner {\n    __typename\n  }\n}".into(), json!({})),
            (
                "mutation deleteUsers",
                "mutation deleteUsers($ids: [ID!]!) {\n  deleteUsers(ids: $ids)\n}".into(),
                json!({ "ids": null }),
            ),
            (
                "mutation resetAll",
                "mutation resetAll($run: Boolean!) {\n  resetAll @include(if: $run) {\n    name\n    orders {\n      id\n      total\n    }\n  }\n}".into(),
                json!({ "run": null }),
            ),
        ];
        assert_eq!(named.len(), expected.len());
        for (it, (name, query, mut variables)) in named.iter().zip(expected) {
            assert_eq!(it.operation.as_deref(), Some(name));
            let mut body = body(it);
            assert_eq!(body["query"], query);
            // How deep an input stands in itself is no matter of this table.
            let within = "/where/among/0/among";
            for of in [
                body.pointer_mut(&format!("/variables{within}")),
                variables.pointer_mut(within),
            ] {
                of.into_iter().for_each(|it| *it = Value::Null);
            }
            assert_eq!(body["variables"], variables, "{name}");
            // What History will say of the request is what the list looks for.
            let asked = crate::graphql::of("/v1/graphql", &body.to_string()).unwrap();
            assert_eq!(asked.names, [name]);
            assert_eq!(asked.fields, [it.asked_as().unwrap()]);
            assert_eq!(
                (it.origin.as_str(), it.path()),
                ("https://api.example.com", "/v1/graphql")
            );
        }
    }

    // A file can be what stands in `data`, and a question can leave out much.
    #[test]
    fn a_part_of_a_schema_is_read_too() {
        let whole = shop();
        assert_eq!(read(&whole["data"]).0, read(&whole).0);
        // Several questions in one request are answered by a list.
        let among = json!([{ "data": { "me": null } }, whole, { "data": null }]);
        assert_eq!(read(&among).0, read(&whole).0);
        let bare = json!({ "__schema": { "types": [
            { "name": "Query", "fields": [{ "name": "me" }] },
            { "name": "Mutation", "fields": [{ "name": "wipe" }] },
        ] } });
        let named = read(&bare).0;
        assert_eq!(body(&named[0])["query"], "query me {\n  me\n}");
        assert_eq!(body(&named[1])["variables"], json!({ "run": null }));
        for none in [
            json!({ "__schema": null }),
            json!({ "data": null }),
            json!([]),
            json!([{ "data": { "__schema": null } }, 7]),
        ] {
            assert!(of(&none).is_none());
        }
        assert!(
            read(&json!({ "__schema": { "queryType": { "name": "A" } } }))
                .0
                .is_empty()
        );
    }

    // Types can name each other in rings, and each can answer every operation.
    #[test]
    fn the_texts_of_a_schema_stay_within_a_limit() {
        let name = |at: usize, of: usize| format!("{}{at}_{of}", "n".repeat(60));
        let types = (0..300).map(|at| {
            let all = (0..300).map(|of| match of % 2 {
                0 => field(&name(at, of), is("SCALAR", "Int"), json!([])),
                _ => field(&name(at, of), is("OBJECT", &format!("T{of}")), json!([])),
            });
            json!({ "kind": "OBJECT", "name": format!("T{at}"), "fields": all.collect::<Vec<_>>() })
        });
        let mut types: Vec<_> = types.collect();
        let itself = argument(
            "in",
            not_null(list(not_null(is("INPUT_OBJECT", "In")))),
            Value::Null,
        );
        let itself: Vec<_> = (0..100)
            .map(|at| {
                let mut it = itself.clone();
                it["name"] = json!(format!("in{at}"));
                it
            })
            .collect();
        types.push(json!({ "kind": "INPUT_OBJECT", "name": "In", "inputFields": itself }));
        let all = (0..11_000).map(|at| {
            field(
                &format!("f{at}"),
                is("OBJECT", &format!("T{}", at % 300)),
                json!([argument(
                    "in",
                    not_null(is("INPUT_OBJECT", "In")),
                    Value::Null
                ),]),
            )
        });
        types.push(json!({ "kind": "OBJECT", "name": "Query", "fields": all.collect::<Vec<_>>() }));
        let schema = json!({ "__schema": { "types": types } });
        let cut = Cell::new(false);
        let at = Url::parse("https://example.com/graphql").unwrap();
        let (named, besides) = listed(of(&schema).unwrap(), &at, &cut);
        assert_eq!(
            (named.len(), besides, cut.get()),
            (MAX_ENDPOINTS, 1_000, true)
        );
        let size: usize = named
            .iter()
            .map(|it| it.request.as_ref().unwrap().body.len())
            .sum();
        assert!(size < 3 * MAX_DOCUMENT, "{size}");
    }
}
