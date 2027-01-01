//! The agent's tools for the rest of Sniper: its screens, a sequence, an
//! attack, and every other operation of this program.
//!
//! What the person has to let through is not decided here. The server reads
//! each call and asks (`src/agent/acts.rs`).

use std::process::Stdio;

use sniper::{
    agent::{
        acts,
        hidden::{tells, Unseen},
    },
    model::places_in,
    sequence::{ExtractionRule, ExtractionSource, SequenceStep},
    session::SessionListing,
    tcp_capture::{Direction, Protocol, TcpConnection, TcpSource},
};

use super::*;

/// What is not offered: another tool does it, or it is for the person.
const NOT_OFFERED: &[&str] = &[
    // For another agent to write to this one. It would wait for itself.
    "agent.",
    "manifest",
    "schema",
    "examples",
    "skills.",
    "saved.",
    "findings.list",
    "findings.get",
    "findings.count",
    "findings.add",
    "session.reveal",
    "templates.library.download",
    "templates.library.import",
    "templates.library.check",
    "templates.library.set_auto_update",
    "vulndata.update",
    "vulndata.import",
    "vulndata.set_auto_update",
    "capture.http.list",
    "capture.http.get",
    "capture.http.compare",
    "capture.http.search",
    // It names a file of this machine.
    "capture.http.import",
    "capture.http.replay",
    "capture.http.fuzzer",
    // One it opened could not be driven: browser_do opens its own.
    "capture.browser.open",
    "replay.open",
    "replay.send",
    "fuzzer.set_",
    "fuzzer.run",
    "fuzzer.status",
    "fuzzer.results",
    "sequence.create",
    "sign_in.save",
    "sign_in.update",
    "sign_in.remove",
    // Only the person can bring the file back.
    "target.service_map.definition.remove",
    "target.service_map.get",
    "tcp.raw",
    // The one names a file of this machine. The other shows what a script made of
    // a message, where a hidden value can stand in a form that `hide` cannot find.
    "capture.auto_replace.add_script",
    "capture.auto_replace.test",
];

/// Fields that lead out of the session or to files of this machine.
const NOT_TAKEN: &[&str] = &[
    "session_id",
    "file",
    "files",
    "request_file",
    "response_file",
    "output_file",
    "out",
    // The server refuses it too.
    "with_sign_ins",
    "stdin",
    "token",
    "token_stdin",
    "agent",
    // The server takes it from the person alone.
    "once",
    // The agent gets rows of the tabs as it is.
    "summary",
];

/// Operations that take a text of their own, and what it is.
const CONTENT: &[(&str, &str)] = &[
    (
        "capture.auto_replace.set",
        "The whole new list as JSON: what capture.auto_replace.list gives, with your change. A rule: \
         {id: a new UUID, enabled: true, description, scope: request or response, target: path, \
         header_name, header_value, body or any, search, replace, regex, case_sensitive}. It changes \
         text that is there. To add a header: target header_name, an empty search, and \
         “Name: value” as replace. For one place alone, add host_pattern (such as \
         *.example.com) and path_pattern (a part of the path), and used_in where not all of \
         proxy, replay, fuzzer and checks are meant. Such a rule is listed with enabled false, \
         and placed_enabled or else conditional_enabled is whether it is on: to change that, \
         write enabled and leave both out.\n\
         A script does what a search cannot: {id, enabled, description, scope: request, target: \
         any, search: empty, regex: false, case_sensitive: false, script: true, used_in, \
         host_pattern, path_pattern, replace: its JavaScript}. The code has one of these or \
         both, and an onResponse makes the answer wait for its end:\n\
         function onRequest(request) { request.headers[\"X-Sign\"] = hmacSha256(\"key\", request.body); }\n\
         function onResponse(response, request) { response.body = response.body.replace(\"a\", \"b\"); }\n\
         - request: method, path (with its query), headers, body (text), bytes (Uint8Array). \
         scheme, host and port are read only: no rule sends a request elsewhere.\n\
         - response: status, headers, body, bytes. Its request is the one that was sent, read only.\n\
         - headers[\"x-a\"] is the first of that name in any case, or null. A write replaces it \
         or adds it, and delete takes all of that name. headers.add(name, value), \
         headers.all(name), for (const [name, value] of headers).\n\
         - return reply({status: 200, headers: {}, body: \"\"}) in onRequest: Sniper answers and \
         sends nothing. return drop(): not sent.\n\
         - What stands outside the functions runs once and keeps its values, so a token of one \
         answer is there for the next request.\n\
         - There: md5, sha1, sha256, sha512 (data, as); hmacSha1, hmacSha256, hmacSha512 (key, \
         data, as), as: hex, base64 or bytes; aesEncrypt, aesDecrypt ({mode: cbc, ecb or gcm, \
         key, iv, data, as}); base64Encode, base64Decode, base64UrlEncode, base64UrlDecode, \
         hexEncode, hexDecode, toBytes, toText, URLSearchParams, uuid(), console.log. No files, \
         network, timers, imports or async.\n\
         - used_in: [proxy, replay, fuzzer] unless the person wants more: with checks, a check \
         takes what the script wrote for the answer of the server.\n\
         - An error in the code is told when the list is saved, with its line. A script that \
         fails on a message, or takes over a second, leaves it as it was. The notes of the row in \
         HTTP say why, with the line, and what console.log wrote: read them after the first \
         request. It leaves WebSocket, gRPC and answers without an end alone.",
    ),
    (
        "capture.proxy.configure",
        "{enabled, url, username, password, bypass_hosts} as JSON: what capture.proxy.get gives, with your change.",
    ),
    (
        "capture.intercept.forward",
        "The whole request as raw HTTP, to send it changed. Without it the request goes out as it is.",
    ),
    (
        "capture.response_intercept.forward",
        "The whole response as raw HTTP, to pass it on changed. Without it the response goes on as it is.",
    ),
];

/// Operations that print all they have: a tab with the bodies it holds, a
/// connection as pieces of base64. The agent reads them in parts, and these
/// fields, which the command line does not have, go on.
const READ_ON: &[(&str, &[(&str, &str)])] = &[
    ("session.list", ROW),
    ("replay.list", ROW),
    ("tcp.list", ROW),
    (
        "tcp.get",
        &[
            (
                "turn",
                "Read on from this turn, as the last line of an answer says.",
            ),
            (
                "from",
                "With `turn`: read on in it from this character, or byte of a binary one.",
            ),
        ],
    ),
];
const ROW: &[(&str, &str)] = &[(
    "from",
    "The row to read on from, as the last line of an answer says.",
)];
/// Rows of a list in one answer.
const LIST_ROWS: usize = 100;

/// Words of the command line in what an operation says of itself or refuses,
/// and what the agent reads instead.
const COMMAND_LINE_WORDS: &[(&str, &str)] = &[
    (" Requires --yes.", ""),
    (
        "goes out once and only with once",
        "is sent again by the person alone",
    ),
    (", separate from --yes", ""),
    ("; repeat --id in the legacy command", ""),
    ("`--page`", "`page`"),
    (", or write it with --out", ""),
    (
        " With `out` the file is written there, and the answer is its size and its comment.",
        "",
    ),
    (
        "choose requests by --request or by a filter such as --host",
        "choose requests by `requests` or by a filter such as `host`",
    ),
    (
        "name an account with --as, or use --signed-out",
        "name an account with `as`, or give `signed_out`",
    ),
    (
        "provide at least one of --color, --clear-color, --note, or --clear-note",
        "give at least one of `color`, `clear_color`, `note` and `clear_note`",
    ),
    ("--clear-color", "`clear_color`"),
    (
        "provide at least one of --title, --severity, or --note",
        "give at least one of `title`, `severity` and `note`",
    ),
    ("`scope service-map --all-rows`", "the service_map tool"),
    ("`capture http annotate`", "capture.http.annotate"),
    ("findings.get", "findings_read"),
    (" findings.list with hidden names them.", ""),
    (
        "its captured bytes as base64 chunks in the order they were read, each with its \
         direction and offset, and the reads intercept held",
        "what each side sent, in turns, as text or as hex, and what Intercept changed or dropped",
    ),
    (
        "the bytes as base64",
        "the bytes as text or the first as hex",
    ),
    // The agent's answer has it beside the list.
    (
        "List the browsers Sniper knows on this platform:",
        "Read whether browsers share their sign-ins (`share_sign_ins`) and which \
         browsers Sniper knows on this platform:",
    ),
];

/// Every screen: its name here and in the panel, and what the person calls it.
const SCREENS: &[(&str, &str)] = &[
    ("scope", "Scope"),
    ("intercept", "Intercept"),
    ("history", "HTTP"),
    ("websockets", "WebSocket"),
    ("tcp", "TCP"),
    ("replace", "Replace"),
    ("findings", "Findings"),
    ("oast", "OAST"),
    ("capture-settings", "Capture settings"),
    ("map", "Map"),
    ("scan", "Scan"),
    ("recon", "Recon"),
    ("access", "Access"),
    ("replay", "Replay"),
    ("fuzzer", "Fuzzer"),
    ("sequence", "Sequence"),
    ("tools", "Tools"),
    ("logger", "Logger"),
    ("sessions", "Sessions"),
];

/// What a read is about, and the screen that shows it.
const AREAS: &[(&str, &str, Option<&str>)] = &[
    ("session.", "the sessions", Some("sessions")),
    ("event_log.", "the Logger", Some("logger")),
    ("capture.browser.", "the browsers", None),
    ("templates.", "Scan", Some("scan")),
    ("vulndata.", "the vulnerability data", None),
    ("access.", "the checks of access", Some("access")),
    ("sign_in.", "the saved sign-ins", None),
    (
        "capture.http.unread",
        "which hosts were not read",
        Some("history"),
    ),
    (
        "capture.http.export",
        "requests as a HAR file",
        Some("history"),
    ),
    (
        "capture.http.",
        "the Capture settings",
        Some("capture-settings"),
    ),
    ("scope.", "Scope", Some("scope")),
    ("replay.", "the Replay tabs", Some("replay")),
    ("fuzzer.", "the Fuzzer", Some("fuzzer")),
    ("capture.intercept", "Intercept", Some("intercept")),
    ("capture.response_intercept", "Intercept", Some("intercept")),
    ("capture.websocket.", "WebSocket", Some("websockets")),
    ("capture.auto_replace.", "Replace", Some("replace")),
    ("sequence.", "Sequence", Some("sequence")),
    (
        "capture.proxy.",
        "the upstream proxy",
        Some("capture-settings"),
    ),
    (
        "capture.connect_elsewhere.",
        "Connect elsewhere",
        Some("capture-settings"),
    ),
    ("capture.oast.", "OAST", Some("oast")),
    ("target.service_map.", "the Map", Some("map")),
    ("recon.", "Recon", Some("recon")),
    ("tcp.", "TCP", Some("tcp")),
    ("scanner.", "the Findings rules", Some("findings")),
];

/// Rows of an attack in one answer.
const RESULTS: usize = 200;
/// How long an answer waits for an attack to end.
const ATTACK_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Show {
    screen: Option<String>,
    request: Option<u64>,
    tab: Option<usize>,
    sequence: Option<Uuid>,
    attack: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SequenceSave {
    id: Option<Uuid>,
    name: String,
    steps: Vec<StepSave>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StepSave {
    request: Option<u64>,
    tab: Option<usize>,
    step: Option<usize>,
    label: Option<String>,
    url: Option<String>,
    method: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, Option<HeaderTexts>>,
    body: Option<String>,
    extract: Option<Vec<Extract>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Extract {
    name: String,
    header: Option<String>,
    body: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FuzzerRun {
    request: Option<u64>,
    tab: Option<usize>,
    #[serde(default)]
    positions: Vec<String>,
    #[serde(default)]
    payloads: Vec<String>,
    #[serde(default)]
    payload_lists: Vec<Vec<String>>,
    #[serde(default)]
    one_at_a_time: bool,
    url_encode: Option<bool>,
    concurrency: Option<u8>,
    delay_ms: Option<u64>,
    stop_on: Option<String>,
    attack: Option<Uuid>,
    from: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Action {
    operation: String,
    #[serde(default)]
    input: serde_json::Map<String, Value>,
    content: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ActionHelp {
    operation: String,
}

/// The tools of this file, for the list the agent is given.
pub(super) fn tool_list() -> Vec<Value> {
    let text = |description: &str| json!({ "type": "string", "description": description });
    let number = |description: &str| json!({ "type": "integer", "description": description });
    let texts = |description: &str| json!({ "type": "array", "items": { "type": "string" }, "description": description });
    let screens: Vec<_> = SCREENS.iter().map(|(name, _)| *name).collect();
    vec![
        tool(
            "show",
            true,
            "Goes to a screen, a request in HTTP, a Replay tab, a sequence or the results of an \
             attack in the person's window. Use it when they ask to see or open something, and when you have made what \
             they asked for.",
            json!({
                "screen": { "type": "string", "enum": screens },
                "request": number("Select this request in HTTP."),
                "tab": number("Open this Replay tab."),
                "sequence": text("Open the sequence with this id."),
                "attack": text("Open the results of the Fuzzer attack with this id."),
            }),
            &[],
        ),
        tool(
            "sequence_save",
            false,
            "Saves requests as a sequence: they are sent in this order, and a value from one \
             response can go into a later request. Sends nothing; action sequence.run runs it.",
            json!({
                "id": text("Change this sequence instead of making a new one. `steps` are all its steps then."),
                "name": text("What the person sees in the list."),
                "steps": {
                    "type": "array",
                    "description": "Each starts from a captured request, a Replay tab or a step it has, with its headers and its sign-in. Name only what is different.",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "request": number("Start from this captured request."),
                            "tab": number("Start from this Replay tab."),
                            "step": number("Start from this step of the sequence `id`, counted from 1."),
                            "label": text("Such as: Log in."),
                            "url": text("An absolute URL, or a path to stay on the same host. {{name}} puts in a value taken before."),
                            "method": text("Such as POST."),
                            "headers": {
                                "type": "object",
                                "additionalProperties": { "type": ["string", "array", "null"], "items": { "type": "string" } },
                                "description": "Headers to set, {{name}} included. A text sets the header once, a list as many times as it has texts, and null removes it.",
                            },
                            "body": text("The new body, {{name}} included."),
                            "extract": {
                                "type": "array",
                                "description": "Values to take from the response of this step.",
                                "items": {
                                    "type": "object",
                                    "additionalProperties": false,
                                    "required": ["name"],
                                    "properties": {
                                        "name": text("Later steps write it as {{name}}. It goes in as its place needs it: percent-encoded in a URL or a form, escaped in a JSON string."),
                                        "header": text("The response header to take it from. The name alone takes the whole value, and a regex after it takes its first group: Set-Cookie: sid=([^;]+)."),
                                        "body": text("Or a regex on the body. Its first group is the value."),
                                    },
                                },
                            },
                        },
                    },
                },
            }),
            &["name", "steps"],
        ),
        tool(
            "fuzzer_run",
            false,
            "Sends one request many times with different values in the places you mark, and gives \
             the status and size of each response. With `attack` it reads an attack instead.",
            json!({
                "request": number("Use this captured request."),
                "tab": number("Use the request in this Replay tab."),
                "positions": texts("Text of the request with § around the value to replace, such as GET /orders/§1002§. Each must be in the request exactly once."),
                "payloads": texts("The values to put in."),
                "payload_lists": { "type": "array", "items": { "type": "array", "items": { "type": "string" } }, "description": "In place of payloads: a list for each position, in their order. The first request takes the first value of each list, and so on until the shortest list ends. For pairs, such as a user and the password that goes with it." },
                "one_at_a_time": { "type": "boolean", "description": "With several positions, change one and leave the others as they are. Otherwise all take the same value." },
                "url_encode": { "type": "boolean", "description": "Whether a value goes in as its place needs it: percent-encoded in the URL or a form body, escaped in a string of a JSON body. Elsewhere, headers and JSON outside a string too, it goes in as it is. On unless false: that is for a value that must end the string, or is escaped already." },
                "concurrency": number("Requests at the same time. 1 unless given."),
                "delay_ms": number("Wait this long before each request."),
                "stop_on": text("Stop when a response contains this text."),
                "attack": text("The id of an attack to read."),
                "from": number("Read on from this row."),
            }),
            &[],
        ),
        tool(
            "action",
            false,
            &action_text(),
            json!({
                "operation": text("One of the operations above."),
                "input": { "type": "object", "description": "Its fields." },
                "content": text("The text some operations take. action_help says which, and what it is."),
            }),
            &["operation"],
        ),
        tool(
            "action_help",
            true,
            "How to use an operation of `action`: what it does, its fields and examples. Of a \
             group, the fields of each.",
            json!({ "operation": text("Such as capture.auto_replace.set, or a group, such as tcp.") }),
            &["operation"],
        ),
    ]
}

/// Claude Code cuts what a tool says of itself after 2,048 characters, and what
/// stood behind the cut was not there for the agent. So the names stand here
/// alone, by the word they begin with, and `action_help` has the rest.
fn action_text() -> String {
    let mut text =
        "Uses the rest of Sniper as the person could. Sniper asks them before a change, \
         so do not ask in the chat first. It works on this session. A captured request goes by \
         its number in HTTP as its id, and a Replay tab by its number. Ask action_help for the \
         fields first: of one operation, or of a group, such as tcp. The operations, where \
         “tcp: list” is tcp.list:"
            .to_string();
    let mut before = "";
    for operation in all_offered() {
        let (group, name) = grouped(operation);
        if group != before {
            text += &format!("\n{group}:");
            before = group;
        }
        text += &format!(" {name}");
    }
    text
}

/// The names of the operations, those of a group beside each other.
fn all_offered() -> Vec<&'static str> {
    let names = manifest_operations().into_iter().map(|spec| spec.operation);
    let mut names: Vec<_> = names.filter(|name| is_offered(name)).collect();
    names.sort_by_key(|name| grouped(name).0);
    names
}

/// The group of an operation, and its name in it. `capture` and `target` have
/// groups of their own.
fn grouped(operation: &str) -> (&str, &str) {
    let dots = match operation.starts_with("capture.") || operation.starts_with("target.") {
        true => 1,
        false => 0,
    };
    let at = operation.match_indices('.').nth(dots);
    at.map_or(("", operation), |(at, _)| {
        (&operation[..at], &operation[at + 1..])
    })
}

fn is_offered(operation: &str) -> bool {
    !NOT_OFFERED.iter().any(|not| operation.starts_with(not))
}

fn offered(operation: &str) -> Result<CliOperationSpec> {
    operation_spec(operation.trim())
        .filter(|spec| is_offered(spec.operation))
        .with_context(|| {
            format!(
                "there is no operation {operation}. The nearest: {}",
                nearest(operation).join(", ")
            )
        })
}

/// The three operations whose names have the most in common with this one, by
/// the letters that stand beside each other.
fn nearest(asked: &str) -> Vec<&'static str> {
    let pairs = |name: &str| -> HashSet<(char, char)> {
        let name = name.trim().to_lowercase().replace(['_', '-', ' '], ".");
        name.chars().zip(name.chars().skip(1)).collect()
    };
    let asked = pairs(asked);
    let likeness = |name: &str| {
        let own = pairs(name);
        2_000 * own.intersection(&asked).count() / (own.len() + asked.len())
    };
    let mut names = all_offered();
    names.sort_by_cached_key(|name| Reverse(likeness(name)));
    names.truncate(3);
    names
}

/// The fields of an operation that the agent may give.
fn fields(spec: &CliOperationSpec) -> Vec<String> {
    let properties = spec.input_schema["properties"].as_object();
    let names = properties.into_iter().flatten().map(|(name, _)| name);
    names
        .filter(|name| !NOT_TAKEN.contains(&name.as_str()))
        // The tab can be the person's: its request stays theirs.
        .filter(|name| {
            spec.operation != "replay.update"
                || ["tab_id", "label", "group"].contains(&name.as_str())
        })
        .cloned()
        .chain(
            read_on(spec.operation)
                .iter()
                .map(|(name, _)| name.to_string()),
        )
        .collect()
}

fn read_on(operation: &str) -> &'static [(&'static str, &'static str)] {
    let found = READ_ON.iter().find(|(name, _)| *name == operation);
    found.map_or(&[], |(_, fields)| fields)
}

fn takes_content(operation: &str) -> Option<&'static str> {
    let found = CONTENT.iter().find(|(name, _)| *name == operation);
    found.map(|(_, what)| *what)
}

/// It is all that they change.
fn needs_content(operation: &str) -> bool {
    ["capture.auto_replace.set", "capture.proxy.configure"].contains(&operation)
}

/// What the command line says about the options of an operation, by field.
fn option_help(spec: &CliOperationSpec) -> HashMap<String, String> {
    let mut command = Cli::command();
    for word in spec.command.split(' ') {
        match command.find_subcommand(word) {
            Some(found) => command = found.clone(),
            None => break,
        }
    }
    let options = command.get_arguments().map(|option| {
        let help = option.get_help().map(ToString::to_string);
        let values = option.get_possible_values();
        let values: Vec<_> = values.iter().map(|value| value.get_name()).collect();
        let help = match values.as_slice() {
            [] | ["true", "false"] => help.unwrap_or_default(),
            values => format!(
                "{} One of: {}.",
                help.unwrap_or_default(),
                values.join(", ")
            ),
        };
        (option.get_id().to_string(), help.trim().to_string())
    });
    options.collect()
}

fn help_text(spec: &CliOperationSpec) -> String {
    let options = option_help(spec);
    let schema = &spec.input_schema;
    let required = schema["required"].as_array();
    let mut text = format!("{}\n\nFields:\n", spec.description);
    for name in fields(spec) {
        if let Some((_, what)) = read_on(spec.operation).iter().find(|(own, _)| *own == name) {
            text += &format!("- {name}: {what}\n");
            continue;
        }
        let property = &schema["properties"][&name];
        let own = property["description"].as_str().unwrap_or_default();
        // Most schemas name the field and say no more.
        let about = match own.starts_with("CLI argument") {
            true => options.get(&name).cloned().unwrap_or_default(),
            false => own.to_string(),
        };
        let mut shape = property.clone();
        if let Some(shape) = shape.as_object_mut() {
            shape.remove("description");
        }
        let shape = match shape.as_object().is_some_and(|shape| !shape.is_empty()) {
            true => format!(" {shape}"),
            false => String::new(),
        };
        let needed = required.is_some_and(|names| names.iter().any(|it| *it == name.as_str()));
        text += &format!(
            "- {name}{}: {about}{shape}\n",
            if needed { " (needed)" } else { "" }
        );
    }
    if let Some(what) = takes_content(spec.operation) {
        text += &format!("`content`: {what}\n");
    }
    let mut examples = Vec::new();
    for example in &spec.examples {
        let mut example = example.clone();
        let Some(given) = example.as_object_mut() else {
            continue;
        };
        given.retain(|name, _| !NOT_TAKEN.contains(&name.as_str()));
        given
            .iter_mut()
            .for_each(|(name, value)| name_example_id(name, value));
        // One about a field that is not offered shows nothing without it.
        let can_be_made =
            !needs_content(spec.operation) && given.keys().all(|name| fields(spec).contains(name));
        if can_be_made && !examples.contains(&example) {
            examples.push(example);
        }
    }
    for example in examples {
        text += &format!("Example `input`: {example}\n");
    }
    in_its_words(text)
}

fn in_its_words(mut text: String) -> String {
    for (words, instead) in COMMAND_LINE_WORDS {
        text = text.replace(words, instead);
    }
    text
}

/// Every operation whose name begins with these words, with its fields and the
/// first thing it says of itself.
fn group_help(start: &str) -> Option<String> {
    let within = |name: &&str| {
        let rest = name.strip_prefix(start);
        rest.is_some_and(|rest| rest.starts_with('.'))
    };
    let line = |name: &str| {
        let spec = operation_spec(name)?;
        let about = in_its_words(spec.description.to_string());
        let about = about.split(". ").next()?.trim_end_matches('.');
        Some(format!("{name}({}): {about}.\n", fields(&spec).join(", ")))
    };
    let names = all_offered().into_iter().filter(within);
    let text: String = names.filter_map(line).collect();
    (!text.is_empty()).then_some(text)
}

/// Writes `<id>` for an id in an example. It is nobody's, and one that a
/// header of the session has too would be hidden as what signs in.
fn name_example_id(name: &str, value: &mut Value) {
    match value {
        Value::Array(items) => {
            let name = name.trim_end_matches('s');
            items
                .iter_mut()
                .for_each(|item| name_example_id(name, item));
        }
        Value::String(text)
            if name == "tab_id" || text.split('.').any(|part| Uuid::parse_str(part).is_ok()) =>
        {
            *text = format!("<{name}>");
        }
        _ => {}
    }
}

/// Behind every refusal of a place, or it would tell a right guess. The value
/// is empty first: what is filled in would stand in front of the hidden one.
const FILL_IN: &str = "To fill in a value that signs in, open a tab in which it is empty, and \
                       give `password=§§`";

/// Puts the places to fill into a request: each is a text of it, with § around
/// the value to replace. `shown` is the request with zeros for what the agent
/// is not shown: a place that has some of it is as one that is not there.
fn mark(text: &str, shown: &str, positions: &[String]) -> Result<String> {
    if text.contains('§') {
        bail!("this request holds a § of its own: start from another one");
    }
    let mut places = Vec::new();
    for position in positions {
        if position.matches('§').count() != 2 {
            bail!("write § before and after the value: {position}");
        }
        let plain = position.replace('§', "");
        let found = text.match_indices(&plain);
        let found: Vec<_> = found
            .filter(|(at, _)| shown[*at..].starts_with(&plain))
            .collect();
        match found.as_slice() {
            [] => bail!("the request, as it is shown to you, has no `{plain}`. {FILL_IN}"),
            [(at, _)] => places.push((*at, plain.len(), position)),
            found => bail!(
                "the request has `{plain}` {} times: write more of the text around it",
                found.len()
            ),
        }
    }
    places.sort_by_key(|(at, ..)| *at);
    let (mut marked, mut end) = (String::new(), 0);
    for (at, length, position) in places {
        if at < end {
            bail!("two positions lie over each other: {position}");
        }
        marked += &text[end..at];
        marked += position;
        end = at + length;
    }
    Ok(marked + &text[end..])
}

impl Tools {
    async fn step_at(&self, text: &str, screen: Option<&str>) {
        self.say(json!({ "text": text, "screen": screen })).await;
    }

    pub(super) async fn show(&self, show: Show) -> Result<String> {
        let named = [
            show.screen.is_some(),
            show.request.is_some(),
            show.tab.is_some(),
            show.sequence.is_some(),
            show.attack.is_some(),
        ];
        if named.iter().filter(|named| **named).count() != 1 {
            bail!("give one of `screen`, `request`, `tab`, `sequence` and `attack`");
        }
        let (text, step) = if let Some(number) = show.request {
            let record = self.record(number).await?;
            (
                format!("{} {}", record.method, record.path),
                json!({ "record_id": record.id }),
            )
        } else if let Some(number) = show.tab {
            let (workspace, tab) = self
                .tab(|tab| tab.sequence == number)
                .await?
                .with_context(|| format!("there is no Replay tab {number}"))?;
            let label = replay_tab_label(&tab, &workspace.replay.tabs);
            (format!("Replay tab {label}"), json!({ "tab_id": tab.id }))
        } else if let Some(id) = show.sequence {
            let sequence = self.sequence(id).await?;
            (
                format!("the sequence “{}”", cut(&sequence.name, 80)),
                json!({ "screen": "sequence", "item_id": id }),
            )
        } else if let Some(id) = show.attack {
            self.attack(id).await?;
            (
                "the results of the Fuzzer".to_string(),
                json!({ "screen": "fuzzer", "item_id": id }),
            )
        } else {
            let screen = show.screen.unwrap_or_default();
            let (name, label) = SCREENS
                .iter()
                .find(|(name, _)| *name == screen)
                .with_context(|| format!("there is no screen {screen}"))?;
            (label.to_string(), json!({ "screen": name }))
        };
        let mut step = step;
        step["text"] = json!(format!("Went to {text}"));
        step["show"] = json!(true);
        Ok(match self.say(step).await {
            true => "The person sees it now.".to_string(),
            false => {
                format!("No window shows this session now, so name it in your answer: {text}.")
            }
        })
    }

    /// The request an attack or a step starts from.
    async fn start(
        &self,
        request: Option<u64>,
        tab: Option<usize>,
    ) -> Result<(Outgoing, Option<Uuid>)> {
        match (request, tab) {
            (Some(number), None) => {
                let record = self.record(number).await?;
                let mut request = record.editable_request();
                // None for the HTTP/3 of an imported row, which cannot be sent.
                let version = normalize_http_version(record.http_version.as_deref());
                let going = Outgoing {
                    target: keep_captured_target(&mut request)?,
                    request,
                    http_version: version.map(str::to_string),
                    unspaced: Vec::new(),
                };
                Ok((going, Some(record.id)))
            }
            (None, Some(number)) => {
                let (_, tab) = self
                    .tab(|tab| tab.sequence == number)
                    .await?
                    .with_context(|| format!("there is no Replay tab {number}"))?;
                Ok((outgoing(&tab)?, tab.source_transaction_id))
            }
            _ => bail!("give `request` or `tab`"),
        }
    }

    pub(super) async fn sequence_save(&self, save: SequenceSave) -> Result<String> {
        let had: Option<SequenceDefinition> = match save.id {
            Some(id) => Some(self.sequence(id).await?),
            None => None,
        };
        let mut steps = Vec::new();
        for (at, step) in save.steps.into_iter().enumerate() {
            let made = self.sequence_step(step, had.as_ref()).await;
            steps.push(made.with_context(|| format!("step {}", at + 1))?);
        }
        let definition = SequenceDefinition {
            id: save.id.unwrap_or_else(Uuid::new_v4),
            name: save.name,
            steps,
        };
        let payload = SequenceUpsertPayload {
            session_id: Some(self.session),
            expected_active_session_id: None,
            definition: &definition,
        };
        let _alone = self.sending.lock().await;
        self.api.post_status("/api/sequences", &payload).await?;
        let mut told = format!(
            "Saved. Its id is {}. Nothing is sent yet: action sequence.run runs it.",
            definition.id
        );
        for warning in sniper::sequence::unset_variable_warnings(&definition) {
            told += &format!("\n{warning}");
        }
        Ok(told)
    }

    async fn sequence(&self, id: Uuid) -> Result<SequenceDefinition> {
        let path = format!("/api/sequences/{id}");
        self.get(&session_query_path(&path, Some(self.session)))
            .await
    }

    async fn sequence_step(
        &self,
        step: StepSave,
        had: Option<&SequenceDefinition>,
    ) -> Result<SequenceStep> {
        let (mut made, unspaced) = match (step.step, step.request, step.tab) {
            (Some(number), None, None) => {
                let step = had
                    .context("`step` needs the `id` of a sequence")?
                    .steps
                    .get(number.wrapping_sub(1))
                    .cloned()
                    .with_context(|| format!("the sequence has no step {number}"))?;
                let unspaced = step.unspaced();
                (step, unspaced)
            }
            (None, request, tab) => {
                let (going, source) = self.start(request, tab).await?;
                let step = SequenceStep {
                    id: Uuid::new_v4(),
                    label: String::new(),
                    request: going.request,
                    source_transaction_id: source,
                    http_version: going.http_version,
                    target: going.target,
                    request_text: None,
                    request_parse_error: None,
                    extractions: Vec::new(),
                };
                (step, going.unspaced)
            }
            _ => bail!("give one of `request`, `tab` and `step`"),
        };
        let open = ReplayOpen {
            url: step.url,
            method: step.method,
            headers: step.headers,
            body: step.body,
            ..Default::default()
        };
        let host = made.request.host.clone();
        let typed = made.request.headers.clone();
        change(&mut made.request, &open, None, &self.secrets)?;
        // A step whose target is not its host can name that host in the URL.
        let whole = open.url.as_deref().map(str::trim);
        if made.request.host != host || whole.is_some_and(is_absolute_http_url) {
            made.target = None;
        }
        keep_step_server(&mut made)?;
        // The old one would win over the request that was just changed. It alone
        // says which headers have no space after the colon.
        let unspaced = places_in(&made.request.headers, &typed, &unspaced);
        let text =
            build_editable_raw_request_with_version(&made.request, made.http_version.as_deref());
        let text = without_space(&text, &made.request, &unspaced);
        made.request_text = Some(text).filter(|_| !unspaced.is_empty());
        made.request_parse_error = None;
        if let Some(label) = step.label {
            made.label = label;
        } else if made.label.is_empty() {
            let path = made.request.path.split('?').next().unwrap_or_default();
            made.label = format!("{} {}", made.request.method, cut(path, 60));
        }
        if let Some(extract) = step.extract {
            made.extractions = extract
                .into_iter()
                .map(|value| {
                    let (source, pattern) = match (value.header, value.body) {
                        (Some(header), None) => (ExtractionSource::ResponseHeader, header),
                        (None, Some(regex)) => (ExtractionSource::ResponseBody, regex),
                        _ => bail!("take {} from `header` or `body`", value.name),
                    };
                    Ok(ExtractionRule {
                        variable_name: value.name,
                        source,
                        pattern,
                        group: 1,
                    })
                })
                .collect::<Result<_>>()?;
        }
        Ok(made)
    }

    pub(super) async fn fuzzer_run(&self, mut run: FuzzerRun) -> Result<String> {
        if let Some(id) = run.attack {
            let record = self.attack(id).await?;
            self.step_at("Read the Fuzzer", Some("fuzzer")).await;
            return self.attack_text(&record, run.from.unwrap_or(0)).await;
        }
        if run.positions.is_empty() || run.payloads.is_empty() == run.payload_lists.is_empty() {
            bail!("give `positions`, and `payloads` or `payload_lists`");
        }
        if !run.payload_lists.is_empty() && run.payload_lists.len() != run.positions.len() {
            bail!("give `payload_lists` one list for each of `positions`");
        }
        if run.positions.iter().any(|text| text.contains(HIDDEN)) {
            bail!("a hidden value cannot be a position. {FILL_IN}");
        }
        let mut payloads = run.payload_lists.iter().flatten().chain(&run.payloads);
        if let Some(text) = payloads.find(|text| text.contains(HIDDEN)) {
            bail!("{text} would go out as this text: take a payload that you know");
        }
        let _alone = self.sending.lock().await;
        let (going, source) = self.start(run.request, run.tab).await?;
        let version = going.http_version.as_deref();
        let text = build_editable_raw_request_with_version(&going.request, version);
        let mut unseen = Unseen(self.values_in(&text).await?);
        unseen.0.extend(self.secrets.lock().unwrap().known());
        let head = text.find("\n\n").unwrap_or(text.len());
        let text = mark(&text, &unseen.blank(&text, head), &run.positions)?;
        // The server counts positions from the start of the request.
        let mut lists: Vec<_> = run.positions.iter().zip(run.payload_lists).collect();
        lists.sort_by_key(|(position, _)| text.find(position.as_str()));
        run.payload_lists = lists.into_iter().map(|(_, list)| list).collect();
        // Not before: the agent names its positions as it was shown the request.
        let text = without_space(&text, &going.request, &going.unspaced);
        let template = parse_fuzzer_template(&text, Some(&going.request))?;
        let payload = FuzzerRunPayload {
            session_id: Some(self.session),
            expected_active_session_id: None,
            expected_workspace_revision: None,
            template: template.request.clone(),
            unspaced: template.request.unspaced_in(&text),
            payloads: run.payloads.clone(),
            payload_lists: run.payload_lists.clone(),
            source_transaction_id: source,
            http_version: template.http_version,
            target: going.target.clone(),
            attack_type: match run.one_at_a_time {
                true => "sniper",
                false => "battering_ram",
            },
            url_encode: run.url_encode.unwrap_or(true),
            concurrency: run.concurrency.unwrap_or(1).max(1),
            delay: run.delay_ms.map(|ms| FuzzerDelay {
                min_ms: ms,
                max_ms: ms,
            }),
            stop_match: run
                .stop_on
                .map(|text| sniper::fuzzer::FuzzerStopMatch { text, regex: false }),
        };
        let options = sniper::workspace::FuzzerDraftOptions {
            attack_type: match run.one_at_a_time {
                true => sniper::fuzzer::FuzzerAttackType::Sniper,
                false => sniper::fuzzer::FuzzerAttackType::BatteringRam,
            },
            pitchfork: !run.payload_lists.is_empty(),
            url_encode: payload.url_encode,
            concurrency: payload.concurrency.into(),
            delay: run.delay_ms.map_or(String::new(), |ms| ms.to_string()),
            stop_match: payload
                .stop_match
                .as_ref()
                .map_or(String::new(), |stop| stop.text.clone()),
            stop_regex: false,
        };
        let mut record: FuzzerAttackRecord = self
            .api
            .post_json_long("/api/fuzzer/attacks", &payload)
            .await?;

        // A request the person prepared there stays. The attack is in the
        // list of attacks either way.
        let before = self.fuzzer_text.lock().unwrap().clone();
        let _ = self
            .change_workspace(|workspace| {
                let fuzzer = &mut workspace.fuzzer;
                if !fuzzer.request_text.trim().is_empty()
                    && Some(&fuzzer.request_text) != before.as_ref()
                {
                    return Ok(());
                }
                fuzzer.base_request = Some(going.request.clone());
                fuzzer.source_transaction_id = source;
                fuzzer.target = going.target.clone();
                fuzzer.target_request_authority = going
                    .target
                    .as_ref()
                    .map(|_| fuzzer_target_request_authority_for_request(&going.request));
                fuzzer.request_text = text.clone();
                fuzzer.sign_in = None;
                let lists: Vec<_> = run
                    .payload_lists
                    .iter()
                    .map(|it| payload_text(it))
                    .collect();
                fuzzer.payloads_text = match lists.is_empty() {
                    true => payload_text(&run.payloads),
                    false => sniper::fuzzer::join_payload_lists(&lists),
                };
                fuzzer.options = Some(options.clone());
                fuzzer.notice.clear();
                fuzzer.attack_record_id = Some(record.id);
                fuzzer.attack_record = None;
                *self.fuzzer_text.lock().unwrap() = Some(text.clone());
                Ok(())
            })
            .await;

        let until = tokio::time::Instant::now() + ATTACK_WAIT;
        while record.running && tokio::time::Instant::now() < until {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            record = self.attack(record.id).await?;
        }
        self.attack_text(&record, 0).await
    }

    async fn attack(&self, id: Uuid) -> Result<FuzzerAttackRecord> {
        let path = format!("/api/fuzzer/attacks/{id}");
        self.get(&session_query_path(&path, Some(self.session)))
            .await
    }

    async fn attack_text(&self, record: &FuzzerAttackRecord, from: usize) -> Result<String> {
        let total = record.results.len();
        // More than one answer holds begins with those that matter. Not while it
        // runs: each result that comes in would put `from` elsewhere.
        let mut odd = None;
        if total > RESULTS && !record.running {
            let path = format!("/api/fuzzer/attacks/{}?odd=true", record.id);
            let path = session_query_path(&path, Some(self.session));
            odd = Some(self.get::<FuzzerAttackView>(&path).await?);
        }
        let odd = odd.as_ref().and_then(FuzzerAttackView::oddest_first);
        let is_sorted = odd.is_some();
        let results = odd.unwrap_or_else(|| record.results.iter().map(|it| (0, it)).collect());
        let shown = &results[from.min(total)..(from + RESULTS).min(total)];
        let args = HistoryListArgs {
            limit: Some((total + 500).min(5_000)),
            page: true,
            ..Default::default()
        };
        let rows = self.rows(&args).await?;
        let numbers: HashMap<_, _> = rows.iter().map(|row| (row.id, row.sequence)).collect();
        let state = fuzzer_attack_shown(json!(record.summary()));
        let mut text = format!(
            "Attack {}: {}, {}{}.\n",
            record.id,
            state["status"].as_str().unwrap_or_default(),
            record.requests_sent(),
            if is_sorted {
                ", those that answered unlike the others first"
            } else {
                ""
            }
        );
        for (odd, result) in shown {
            // Its number is known only among the newest requests; request_read
            // takes the id as well.
            let request = result.transaction_id.map(|id| match numbers.get(&id) {
                Some(number) => format!("#{number}"),
                None => format!("id {id}"),
            });
            let status = result.status.map(|status| status.to_string());
            text += &format!(
                "{} {} → {} {} B {} ms{}{}{}\n",
                request.as_deref().unwrap_or("-"),
                match result.position {
                    Some(at) => format!("position {}: {}", at + 1, cut(&result.payload, 200)),
                    None if record.pitchfork => cut(&result.payload.replace('\n', " + "), 200),
                    None => cut(&result.payload, 200),
                },
                status.as_deref().unwrap_or("no response"),
                result.response_bytes,
                result.duration_ms.unwrap_or_default(),
                match odd {
                    0 => String::new(),
                    odd => format!(" odd {odd}"),
                },
                if result.matched {
                    " (stopped here)"
                } else {
                    ""
                },
                match result.note.as_ref().or(result.cut_off.as_ref()) {
                    Some(note) => format!(" {}", cut(note, 200)),
                    None => String::new(),
                }
            );
        }
        let end = from + shown.len();
        if record.running || end < total {
            text += &format!("`attack` with `from`: {end} reads on.");
            if record.running && record.planned > RESULTS {
                text += " Once it ends, read it from the start: the odd ones are first then.";
            }
            text += "\n";
        }
        Ok(text)
    }

    pub(super) fn action_help(&self, help: ActionHelp) -> Result<String> {
        let name = help.operation.trim().trim_end_matches(['.', ':', '*']);
        match group_help(name) {
            Some(group) if operation_spec(name).is_none() => Ok(group),
            _ => Ok(help_text(&offered(name)?)),
        }
    }

    pub(super) async fn action(&self, action: Action) -> Result<String> {
        let spec = offered(&action.operation)?;
        let operation = spec.operation;
        let mut input = action.input;
        let taken = fields(&spec);
        if let Some(name) = input.keys().find(|name| !taken.contains(name)) {
            if name == "content" && takes_content(operation).is_some() {
                bail!("give `content` beside `input`, not in it");
            }
            if taken.is_empty() {
                bail!("{operation} does not take `{name}`: it takes no fields");
            }
            bail!(
                "{operation} does not take `{name}` here. It takes: {}",
                taken.join(", ")
            );
        }
        if Value::Object(input.clone()).to_string().contains(HIDDEN) {
            bail!("a hidden value cannot be given here: leave the field out");
        }
        let mut places = HashMap::new();
        for (name, _) in read_on(operation) {
            if let Some(place) = input.remove(*name) {
                let place = place.as_u64();
                let place = place.with_context(|| format!("`{name}` is a number"))?;
                places.insert(*name, usize::try_from(place)?);
            }
        }
        let going_on = |name: &str| places.get(name).copied();
        // The id of a template is a name, which may be digits alone.
        if !operation.starts_with("templates.") {
            self.name_ids(operation, &mut input).await?;
        }
        let properties = &spec.input_schema["properties"];
        if properties.get("session_id").is_some() {
            input.insert("session_id".to_string(), json!(self.session));
        }
        let writes = spec.side_effect == CliSideEffect::Write;
        let _alone = match writes {
            true => Some(self.sending.lock().await),
            false => None,
        };
        let content = match action.content {
            Some(_) if takes_content(operation).is_none() => {
                bail!("{operation} takes no `content`")
            }
            Some(content) => {
                if properties.get("stdin").is_some() {
                    input.insert("stdin".to_string(), json!(true));
                }
                Some(self.put_back(operation, &input, content).await?)
            }
            None if needs_content(operation) => {
                bail!("{operation} needs `content`: action_help says what it is")
            }
            None => None,
        };
        let (from, turn) = (going_on("from"), going_on("turn"));
        if operation.starts_with("session.") {
            let sessions: Vec<Value> = self.get("/api/sessions/activity").await?;
            let ids = sessions.iter().filter_map(|session| session["id"].as_str());
            let mut secrets = self.secrets.lock().unwrap();
            secrets.sessions.extend(ids.map(str::to_string));
        }
        let mut data = match operation {
            "session.list" | "replay.list" | "tcp.list" => {
                json!(self.list(operation, input, from.unwrap_or(0)).await?)
            }
            _ => {
                self.operate(operation, &Value::Object(input), content)
                    .await?
            }
        };
        if let "tcp.get" | "tcp.replay" = operation {
            let connection = serde_json::from_value(data)?;
            let read = self.connection(&connection, turn.unwrap_or(1), from.unwrap_or(0));
            data = json!(read.await?);
        }
        if operation == "capture.browser.list" {
            let shared: Value = self.get("/api/browser/share-sign-ins").await?;
            data = json!({ "share_sign_ins": shared["enabled"], "browsers": data });
        }
        let mut binary = Vec::new();
        self.mask_all(&mut data, &mut binary);
        let bytes: Vec<_> = binary
            .iter()
            .map(|text| STANDARD.decode(&**text).unwrap_or_default())
            .collect();
        if !bytes.is_empty() {
            let shown = self.bytes_text(&bytes, 0).await?;
            binary
                .into_iter()
                .zip(shown)
                .for_each(|(text, shown)| *text = shown);
        }
        // The server says what a write did.
        if !writes {
            let area = AREAS
                .iter()
                .find(|(start, ..)| operation.starts_with(start));
            if let Some((_, words, screen)) = area {
                self.step_at(&format!("Read {words}"), *screen).await;
            }
        }
        Ok(match data {
            Value::Null => "Done.".to_string(),
            Value::String(text) => text,
            data => data.to_string(),
        })
    }

    /// The Replay tabs, the sessions or the relayed connections, one line each.
    async fn list(
        &self,
        operation: &str,
        input: serde_json::Map<String, Value>,
        from: usize,
    ) -> Result<String> {
        let mut note = "";
        let rows: Vec<String> = if operation == "tcp.list" {
            let mut found = self.operate(operation, &Value::Object(input), None).await?;
            if found["truncated"] == true {
                note = "\nThe search stopped at its limit: older connections were not searched.";
            }
            let found: Vec<TcpConnection> = serde_json::from_value(found["connections"].take())?;
            found.iter().map(connection_text).collect()
        } else if operation == "session.list" {
            let mut sessions: Vec<SessionListing> = self.get("/api/sessions").await?;
            let doing: Vec<Value> = self.get("/api/sessions/activity").await?;
            // What captured last, as the list in the window sorts by use.
            sessions.sort_by_key(|session| {
                Reverse((
                    session.overview.last_captured_at,
                    session.summary.created_at,
                ))
            });
            let row = |session: &SessionListing| {
                let id = json!(session.summary.id);
                let doing = doing.iter().find(|doing| doing["id"] == id);
                session_text(session, doing.unwrap_or(&Value::Null), self.session)
            };
            sessions.iter().map(row).collect()
        } else {
            let mut tabs = load_workspace_state(&self.api, Some(self.session))
                .await?
                .replay
                .tabs;
            tabs.sort_by_key(|tab| Reverse(tab.sequence));
            tabs.iter().map(tab_text).collect()
        };
        let total = rows.len();
        let shown: Vec<_> = rows.into_iter().skip(from).take(LIST_ROWS).collect();
        let end = from + shown.len();
        let text = match (total, shown.len()) {
            (0, _) => "There is none.".to_string(),
            (_, 0) => format!("There are {total}."),
            _ if end < total => format!(
                "{}\n{end} of {total}. `from`: {end} reads on.",
                shown.join("\n")
            ),
            _ => shown.join("\n"),
        };
        Ok(text + note)
    }

    /// What was relayed on one connection, in turns: all that one side sent
    /// until the other did. A value can lie across two reads, so a turn is
    /// looked at whole before a part of it is shown.
    async fn connection(
        &self,
        connection: &TcpConnection,
        turn: usize,
        from: usize,
    ) -> Result<String> {
        // No text has it, once it is taken out.
        const END: &str = "\n\u{e000}\n";
        let side = |direction| match direction {
            Direction::ClientToServer => "to the server",
            Direction::ServerToClient => "back",
        };
        let mut turns: Vec<(String, Vec<u8>)> = Vec::new();
        let mut last = None;
        for chunk in &connection.chunks {
            let bytes = STANDARD.decode(&chunk.data_base64)?;
            // A datagram is one by itself.
            let goes_on = last == Some(chunk.direction) && connection.protocol == Protocol::Tcp;
            match turns.last_mut().filter(|_| goes_on) {
                Some((_, sent)) => sent.extend(bytes),
                None => turns.push((side(chunk.direction).to_string(), bytes)),
            }
            last = Some(chunk.direction);
        }
        for event in &connection.intercept_events {
            let did = match event.edited {
                true => "changed",
                false if event.state == "dropped" => "dropped",
                false => continue,
            };
            let held = event.original_base64.as_deref().unwrap_or_default();
            let way = side(event.direction);
            let what = format!("{way}, {did} in Intercept, as it was before");
            turns.push((what, STANDARD.decode(held)?));
        }
        let mut text = connection_text(connection) + "\n";
        if turns.is_empty() {
            return Ok(text + "No bytes were recorded.");
        }
        let first = turn.max(1) - 1;
        if first >= turns.len() {
            bail!("it has {} turns", turns.len());
        }
        let (mut room, mut texts, mut binary) = (BODY_PART, Vec::new(), Vec::new());
        let mut page = Vec::new();
        for (at, (what, bytes)) in turns.iter().enumerate().skip(first) {
            if room == 0 || from > 0 && !page.is_empty() {
                break;
            }
            let plain = std::str::from_utf8(bytes).ok().filter(|text| {
                !text.contains(|it: char| it.is_control() && !matches!(it, '\t' | '\r' | '\n'))
            });
            let takes = match plain {
                Some(plain) => {
                    let plain = plain.replace('\u{e000}', "\u{fffd}");
                    let answer = plain.trim();
                    let asked = at
                        .checked_sub(1)
                        .and_then(|before| asks_for(&turns[before].1));
                    texts.push(match asked.is_some_and(|name| tells(&name, answer, true)) {
                        true => plain.replace(answer, &self.stand_in(answer)),
                        false => self.raw_text(&plain, true),
                    });
                    plain.chars().count()
                }
                None => {
                    binary.push(bytes.clone());
                    // A row of hex is about five times as long.
                    bytes.len().clamp(16, BYTES_PART) * 6
                }
            };
            page.push((what, bytes.len(), plain.is_some(), room));
            room = room.saturating_sub(takes);
        }
        let texts = self.hide(&texts.join(END)).await?;
        let mut texts = texts.split(END);
        let mut binary = self.bytes_text(&binary, from).await?.into_iter();
        for (at, (what, length, is_text, room)) in page.iter().enumerate() {
            let number = first + at + 1;
            let (part, end, total) = if *is_text {
                let whole = texts.next().unwrap_or_default();
                let part: String = whole.chars().skip(from).take(*room).collect();
                let end = from + part.chars().count();
                (part, end, whole.chars().count())
            } else {
                let part = binary.next().unwrap_or_default();
                (part, from.saturating_add(BYTES_PART).min(*length), *length)
            };
            text += &format!("\n{number}. {what}, {length} bytes:\n{part}\n");
            if end < total {
                text += &format!("[`turn`: {number} with `from`: {end} goes on in it.]\n");
            }
        }
        if connection.capture_truncated {
            text += "\nSniper recorded only the beginning of this connection.\n";
        }
        let end = first + page.len();
        if end < turns.len() {
            text += &format!(
                "\n[{end} of {} turns. `turn`: {} goes on.]",
                turns.len(),
                end + 1
            );
        }
        Ok(text)
    }

    /// Runs one operation of this program in a process of its own: it prints
    /// its answer, and here the output belongs to the agent.
    async fn operate(
        &self,
        operation: &str,
        input: &Value,
        content: Option<String>,
    ) -> Result<Value> {
        let program = env::current_exe().context("sniper-cli cannot find itself")?;
        let mut command = tokio::process::Command::new(program);
        let input = input.to_string();
        let call = Uuid::new_v4().simple().to_string();
        command
            .env(super::mcp::CALL_ENV, &call)
            .args(["--api", &self.api.base_url, "--yes", "--output", "compact"])
            .args(["call", operation, "--input"])
            .arg(match content.is_some() {
                true => input.as_str(),
                false => "-",
            })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // It would open a console window.
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let mut child = command.spawn().context("sniper-cli did not start")?;
        if let Some(mut stdin) = child.stdin.take() {
            // One that fails early does not read it, and says why.
            let _ = stdin.write_all(content.unwrap_or(input).as_bytes()).await;
        }
        let output = child.wait_with_output().await?;
        let mut answer = [&output.stdout, &output.stderr]
            .into_iter()
            .find_map(|text| serde_json::from_slice::<Value>(text).ok());
        if let Some(answer) = answer.as_mut().filter(|answer| answer["ok"] == true) {
            return Ok(answer["data"].take());
        }
        // Several operations say the status of the answer and not what it said.
        let refused = format!("/api/agent/refused/{call}");
        if let Ok(Some(why)) = self.api.get_json::<Option<String>>(&refused).await {
            bail!(why);
        }
        match answer {
            Some(answer) => {
                let why = answer["error"]["message"].as_str();
                bail!(in_its_words(why.unwrap_or("it did not work").to_string()))
            }
            None => bail!("{}", String::from_utf8_lossy(&output.stderr).trim()),
        }
    }

    /// The numbers the person sees, as the ids the operations take, and a
    /// finding by what findings_read says of its id.
    async fn name_ids(
        &self,
        operation: &str,
        input: &mut serde_json::Map<String, Value>,
    ) -> Result<()> {
        let number = |value: &Value| value.as_u64().or_else(|| value.as_str()?.parse().ok());
        for (name, value) in input {
            match name.as_str() {
                "id" | "ids" | "transaction_id" => {
                    let values = match value {
                        Value::Array(values) => values.as_mut_slice(),
                        value => std::slice::from_mut(value),
                    };
                    for value in values {
                        if operation.starts_with("findings.") {
                            *value = json!(self.finding_id(operation, value).await?);
                        } else if let Some(number) = number(value) {
                            *value = json!(self.record(number).await?.id);
                        }
                    }
                }
                "tab_id" => {
                    let number = number(value).map(usize::try_from);
                    if let Some(Ok(number)) = number {
                        let tab = self.tab(|tab| tab.sequence == number).await?;
                        let (_, tab) =
                            tab.with_context(|| format!("there is no Replay tab {number}"))?;
                        *value = json!(tab.id);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn finding_id(&self, operation: &str, given: &Value) -> Result<Uuid> {
        let given = given.as_str().map_or(given.to_string(), str::to_string);
        if let Ok(id) = Uuid::parse_str(given.trim()) {
            return Ok(id);
        }
        let hidden = operation == "findings.unhide";
        let path = format!("/api/findings?hidden={hidden}");
        let path = session_query_path(&path, Some(self.session));
        let findings: Vec<FindingSummary> = self.get(&path).await?;
        Ok(finding_of(&findings, &given)?.id)
    }

    /// `content` with the values that were not shown: only ones that what it
    /// changes holds already, each in the same field.
    async fn put_back(
        &self,
        operation: &str,
        input: &serde_json::Map<String, Value>,
        content: String,
    ) -> Result<String> {
        if !content.contains(HIDDEN) {
            return Ok(content);
        }
        let id = input.get("id").and_then(Value::as_str).unwrap_or_default();
        let (path, json) = match operation {
            "capture.auto_replace.set" => ("/api/match-replace".to_string(), true),
            "capture.proxy.configure" => ("/api/runtime".to_string(), true),
            "capture.intercept.forward" => (format!("/api/intercepts/{id}"), false),
            _ => (format!("/api/response-intercepts/{id}"), false),
        };
        let now: Value = self
            .get(&session_query_path(&path, Some(self.session)))
            .await?;
        // `mask` takes numbers for what it hides.
        let secrets = self.secrets.lock().unwrap().clone();
        if json {
            let content: Value = serde_json::from_str(&content).context("`content` is not JSON")?;
            let mask = |text: &str| {
                let mut value = serde_json::from_str(text).unwrap_or_default();
                self.mask_all(&mut value, &mut Vec::new());
                value.to_string()
            };
            return secrets.put_back(&content.to_string(), &[now.to_string()], [""; 2], &mask);
        }
        let message = now.get("request").unwrap_or(&now["response"]);
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        let mut held = format!("{} {}\n", text(&message["method"]), text(&message["path"]));
        for header in message["headers"].as_array().into_iter().flatten() {
            held += &format!("{}: {}\n", text(&header["name"]), text(&header["value"]));
        }
        held += &format!("\n{}", text(&message["body"]));
        secrets.put_back(&content, &[held], [""; 2], &|text| {
            self.raw_text(text, false)
        })
    }

    /// Hides what signs in where the shape of an answer shows it. The rest is
    /// found by its value, as in every answer. `binary` gets the base64 of what
    /// is no text.
    fn mask_all<'a>(&self, value: &'a mut Value, binary: &mut Vec<&'a mut String>) {
        let fields = match value {
            Value::Array(items) => {
                return items
                    .iter_mut()
                    .for_each(|item| self.mask_all(item, binary))
            }
            Value::Object(fields) => fields,
            _ => return,
        };
        // The name is a field of its own: a header, a parameter with a few of
        // the values it was sent with, a field that answers had.
        if let Some(name) = fields.get("name").and_then(Value::as_str) {
            let name = name.to_string();
            let is_header = fields.len() == 2;
            let place = fields.get("location").and_then(Value::as_str);
            let typed = place.is_some_and(|place| matches!(place, "query" | "form"));
            // A field that answers had has its value once more, as JSON.
            let its_json = fields.get("value").map(Value::to_string);
            let is_twice =
                its_json.is_some() && fields.get("text") == its_json.map(Value::from).as_ref();
            for field in ["value", "examples"] {
                if let Some(value) = fields.get_mut(field) {
                    self.mask_named(&name, value, is_header, typed);
                }
            }
            if is_twice {
                let shown = fields["value"].to_string();
                fields.insert("text".to_string(), json!(shown));
            }
        }
        leave_out_taken(fields);
        let encoded = fields.get("body_encoding").is_some_and(|it| it == "base64");
        for (name, value) in fields.iter_mut() {
            let Value::String(text) = value else {
                self.mask_all(value, binary);
                continue;
            };
            if text.is_empty() {
                continue;
            }
            if acts::secret(name) {
                *text = self.stand_in(text);
            } else if encoded && matches!(name.as_str(), "body" | "body_preview") {
                binary.push(text);
            } else if name.ends_with("base64") {
                let bytes = STANDARD.decode(&*text).unwrap_or_default();
                match String::from_utf8(bytes) {
                    Ok(plain) => *text = self.raw_text(&plain, true),
                    Err(_) => binary.push(text),
                }
            } else if matches!(name.as_str(), "request_text" | "raw_data" | "replace") {
                *text = self.raw_text(text, name == "raw_data");
            }
        }
    }

    /// A value, or each of a list, by a name that stands in another field.
    fn mask_named(&self, name: &str, value: &mut Value, is_header: bool, typed: bool) {
        let text = match value {
            Value::Array(items) => {
                return items
                    .iter_mut()
                    .for_each(|item| self.mask_named(name, item, is_header, typed))
            }
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            _ => return,
        };
        let shown = match !is_header && tells(name, &text, typed) {
            true => self.stand_in(&text),
            false => mask(name, &text, &|value| self.stand_in(value)),
        };
        if shown != text {
            *value = json!(shown);
        }
    }

    /// A raw request with its headers as the agent sees them. In a `stream`
    /// a head can begin at any line: what came on a connection is cut into
    /// reads, not into requests.
    pub(super) fn raw_text(&self, text: &str, stream: bool) -> String {
        let mut head = true;
        let lines = text.split('\n').map(|line| {
            head &= stream || !line.trim_end().is_empty();
            match line.split_once(':') {
                Some((name, value)) if head => {
                    let shown = mask(name, value, &|value| self.stand_in(value));
                    match shown == value.trim() {
                        true => line.to_string(),
                        false => format!("{name}: {shown}"),
                    }
                }
                _ => line.to_string(),
            }
        });
        lines.collect::<Vec<_>>().join("\n")
    }
}

/// A Replay tab in a list: what it sends, what came back, and whose it is.
fn tab_text(tab: &ReplayTabState) -> String {
    let mut text = tab.sequence.to_string();
    if !tab.custom_label.trim().is_empty() {
        text += &format!(" “{}”", cut(tab.custom_label.trim(), 80));
    }
    if let Some(group) = tab.group.as_deref().filter(|group| !group.is_empty()) {
        text += &format!(" [{group}]");
    }
    if tab.tab_type == "websocket" {
        let port = tab.ws_port.to_string();
        let port = match port.trim_matches('"') {
            "" | "null" => String::new(),
            port => format!(":{port}"),
        };
        let authority = format!("{}{port}", tab.ws_host.trim());
        let origin = origin_text(&tab.ws_scheme, &authority);
        text += &format!(" WS {origin}{}", cut(&tab.ws_path, 200));
    } else {
        let mut line = tab.request_text.split_whitespace();
        let (method, target) = (line.next().unwrap_or("-"), line.next().unwrap_or_default());
        let origin = match target.contains("://") {
            true => String::new(),
            false => origin_text(&tab.target_scheme, &replay_tab_authority(tab)),
        };
        text += &format!(" {} {origin}{}", cut(method, 20), cut(target, 200));
        text += &match &tab.response_record {
            None => ", not sent".to_string(),
            Some(record) => match record.status {
                Some(status) => format!(" → {status}"),
                None => " → no response".to_string(),
            },
        };
    }
    for (did, who) in [("opened", &tab.opened_by), ("changed", &tab.changed_by)] {
        if let Some(who) = who {
            text += &format!(", {did} by {who}");
        }
    }
    if tab.pinned {
        text += ", pinned";
    }
    text
}

/// What a prompt at the end of a turn asks for, as in `Password: `.
fn asks_for(turn: &[u8]) -> Option<String> {
    let end = &turn[turn.len().saturating_sub(80)..];
    let end = String::from_utf8_lossy(end);
    let words = end.trim_end().strip_suffix(':')?;
    words.split_whitespace().next_back().map(str::to_string)
}

/// A relayed connection in a list, without its bytes.
fn connection_text(of: &TcpConnection) -> String {
    let protocol = match of.protocol {
        Protocol::Tcp => "TCP",
        Protocol::Udp => "UDP",
    };
    let mut facts = Vec::new();
    match of.source {
        TcpSource::Listener if of.local_port != 0 => {
            facts.push(format!("listener port {}", of.local_port));
        }
        TcpSource::Listener | TcpSource::Unknown => {}
        TcpSource::Replay => facts.push("sent from Sniper".to_string()),
        TcpSource::Connect => facts.push("a CONNECT tunnel".to_string()),
        TcpSource::Passthrough => facts.push("a passthrough tunnel".to_string()),
    }
    if of.client_tls || of.server_tls {
        facts.push("TLS".to_string());
    }
    facts.push(match &of.failure {
        Some(why) => format!(
            "{} ({})",
            of.status,
            json!(why).as_str().unwrap_or_default()
        ),
        None => of.status.clone(),
    });
    let time = of.started_at.format("%Y-%m-%d %H:%M:%S UTC");
    let from = match of.source {
        TcpSource::Replay => String::new(),
        _ => format!(" from {}", of.peer),
    };
    format!(
        "{protocol} {}{from}: {}, {} bytes to the server, {} back, {time}, id {}",
        of.target,
        facts.join(", "),
        of.client_bytes,
        of.server_bytes,
        of.id
    )
}

/// An origin as History writes it, with no default port.
fn origin_text(scheme: &str, authority: &str) -> String {
    let authority = without_usual_port(scheme, authority);
    match scheme {
        "" => authority.to_string(),
        scheme => format!("{scheme}://{authority}"),
    }
}

/// A session in a list, with what the list in the window shows of it.
fn session_text(session: &SessionListing, doing: &Value, this: Uuid) -> String {
    let of = &session.summary;
    let mut text = format!("“{}”", cut(&of.name, 80));
    if let Some(group) = &session.group {
        text += &format!(" [{group}]");
    }
    let mut facts = Vec::new();
    if of.id == this {
        facts.push("this session".to_string());
    }
    let port = doing["proxy_port"].as_u64();
    let port = port.filter(|_| doing["proxy_port_open"] == true);
    if of.active {
        facts.push("active".to_string());
    }
    if let Some(port) = port {
        facts.push(format!("receives on port {port}"));
    }
    if !of.active && port.is_none() {
        facts.push("not receiving".to_string());
    }
    let running = doing["running"].as_array().into_iter().flatten();
    facts.extend(
        running
            .flat_map(Value::as_str)
            .map(|job| format!("{job} runs")),
    );
    facts.push(match of.request_count {
        1 => "1 request".to_string(),
        count => format!("{count} requests"),
    });
    let time = |time: chrono::DateTime<chrono::Utc>| time.format("%Y-%m-%d %H:%M UTC").to_string();
    facts.push(match session.overview.last_captured_at {
        Some(last) => format!("last captured {}", time(last)),
        None => format!("made {}", time(of.created_at)),
    });
    if let Some(who) = &session.created_by {
        facts.push(format!("made by {who}"));
    }
    format!("{text}: {}, id {}", facts.join(", "), of.id)
}

/// What a custom rule shows of its match, and what a check shows of a token.
/// The agent writes the pattern of a rule, so one can take a cookie a few
/// characters at a time, which nothing tells from another text.
pub fn shown_evidence(of_custom_rule: bool, in_header: bool, evidence: &str) -> String {
    if of_custom_rule && in_header {
        let count = evidence.chars().count();
        return format!("({count} characters of a header. Read the request to see it.)");
    }
    match evidence.strip_suffix("...") {
        // As a cut is marked elsewhere: the part of a token beside it is hidden.
        Some(part) => format!("{part}{CUT}"),
        None => evidence.to_string(),
    }
}

/// Leaves out what a sequence took from a response: the agent chose the part.
fn leave_out_taken(fields: &mut serde_json::Map<String, Value>) {
    if let Some(Value::Object(taken)) = fields.get_mut("extracted") {
        for value in taken.values_mut() {
            let count = value.as_str().unwrap_or_default().chars().count();
            *value = json!(format!(
                "({count} characters. Read the response to see it.)"
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_of_a_value_that_the_agent_chose_is_left_out() {
        let shown = |mut answer: Value| {
            leave_out_taken(answer.as_object_mut().unwrap());
            answer
        };
        let ran = shown(json!({ "status": 200, "extracted": { "a1": "0123456789ab" } }));
        assert_eq!(ran["status"], 200);
        let taken = ran["extracted"]["a1"].as_str().unwrap();
        assert!(taken.starts_with("(12 characters"), "{taken}");

        let shown = shown_evidence;
        assert!(!shown(true, true, "sid=0123").contains("sid"));
        assert_eq!(shown(true, false, "sid=0123"), "sid=0123");
        assert_eq!(shown(false, true, "nginx/1.18.0"), "nginx/1.18.0");
        // A token that a check cut is told by the mark of a cut.
        assert_eq!(shown(false, true, "eyJhbGciOi..."), "eyJhbGciOi…");
    }

    #[test]
    fn a_position_is_one_place_of_the_request() {
        let text = "GET /orders/1002?of=1002 HTTP/1.1\nHost: shop.example.com\n\n";
        let mark = |positions: &[&str]| {
            let positions: Vec<_> = positions.iter().map(ToString::to_string).collect();
            super::mark(text, text, &positions).map_err(|error| error.to_string())
        };
        assert_eq!(
            mark(&["of=§1002§", "orders/§1002§"]).unwrap(),
            "GET /orders/§1002§?of=§1002§ HTTP/1.1\nHost: shop.example.com\n\n"
        );
        // An empty place, before a text that is there once.
        assert_eq!(
            mark(&["§§ HTTP/1.1"]).unwrap(),
            "GET /orders/1002?of=1002§§ HTTP/1.1\nHost: shop.example.com\n\n"
        );
        // One of a hidden value and one that is not there get the same answer,
        // which says how such a value is filled in.
        let text = "POST /login HTTP/1.1\n\npassword=Vb7kQ2mZ";
        let shown = text.replace("Vb7kQ2mZ", "\0\0\0\0\0\0\0\0");
        let refused = |guess: &str| {
            let position = [format!("password=§{guess}§")];
            let refused = super::mark(text, &shown, &position).unwrap_err();
            refused.to_string().replace(guess, "<>")
        };
        assert_eq!(refused("Vb7kQ2mZ"), refused("Vb7kQ2mA"));
        assert!(refused("AAAA").contains("open a tab in which it is empty"));
        for (positions, why) in [
            (&["§1002§"][..], "2 times"),
            (&["of=§1003§"], "has no"),
            (&["of=1002"], "before and after"),
            (&["orders/§1002§?of", "§1002§?of="], "over each other"),
        ] {
            let error = mark(positions).unwrap_err();
            assert!(error.contains(why), "{positions:?}: {error}");
        }
    }

    // An example is what an agent copies: it has to be a call it can make.
    #[test]
    fn the_help_of_an_operation_is_written_for_the_agent() {
        let option = regex::Regex::new("--[a-z]").unwrap();
        let mut wrong = Vec::new();
        for spec in manifest_operations() {
            if !is_offered(spec.operation) {
                continue;
            }
            let (operation, help, taken) = (spec.operation, help_text(&spec), fields(&spec));
            let needed = spec.input_schema["required"].as_array();
            let needed: Vec<_> = needed
                .into_iter()
                .flatten()
                .flat_map(Value::as_str)
                .collect();
            if let Some(found) = option.find(&help) {
                wrong.push(format!(
                    "{operation}: {}",
                    &help[found.start()..].lines().next().unwrap()
                ));
            }
            let examples = help
                .lines()
                .filter_map(|line| line.strip_prefix("Example `input`: "));
            let mut seen = Vec::new();
            for text in examples {
                let example: Value = serde_json::from_str(text).unwrap();
                let example = example.as_object().unwrap();
                let its = |name: &str| example.contains_key(name) || name == "session_id";
                if !example.keys().all(|name| taken.contains(name))
                    || !needed.iter().all(|name| its(name))
                    || seen.contains(&text)
                    || needs_content(operation)
                {
                    wrong.push(format!("{operation}: {text}"));
                }
                // The zeros of an example stood in a header of the session,
                // and were hidden as what signs in.
                if text.contains("tab-1")
                    || text
                        .split(['"', '.'])
                        .any(|part| part.parse::<Uuid>().is_ok())
                {
                    wrong.push(format!("{operation}: {text}"));
                }
                seen.push(text);
            }
        }
        assert!(
            wrong.is_empty(),
            "{} are wrong:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
        let help = |operation| help_text(&offered(operation).unwrap());
        let update = help("replay.update");
        assert_eq!(update.matches("Example").count(), 1, "{update}");
        // It gets the bytes as text or as hex, not as the command line prints them.
        for operation in ["tcp.get", "tcp.pending"] {
            let text = help(operation);
            assert!(!text.contains("base64"), "{text}");
        }
        let delete = help("capture.http.delete");
        assert!(delete.contains(r#"{"ids":["<id>"]}"#), "{delete}");
        let evidence = help("target.service_map.packet.get");
        assert!(evidence.contains(r#"{"evidence_id":"<evidence_id>","variant":"current"}"#));
    }

    // It was cut in the middle: what stood after `capture.` was not there.
    #[test]
    fn the_list_of_operations_is_whole_and_leads_on() {
        for tool in super::super::tool_list() {
            let length = tool["description"].as_str().unwrap().chars().count();
            assert!(length <= 2_048, "{}: {length}", tool["name"]);
        }
        let text = action_text();
        let listed: Vec<String> = (text.lines().skip(1))
            .flat_map(|line| {
                let (group, names) = line.split_once(": ").unwrap();
                names.split(' ').map(move |name| format!("{group}.{name}"))
            })
            .collect();
        assert_eq!(listed, all_offered(), "{text}");
        assert!(listed.len() > 100);

        let group = group_help("tcp").unwrap();
        assert!(group.contains("tcp.list(contains, kind, from): List recorded connections"));
        assert!(group.contains("tcp.intercept.get("), "{group}");
        assert_eq!(group_help("tcp.intercept").unwrap().lines().count(), 2);
        // `capture.intercept_rule` is another one.
        let group = group_help("capture.intercept").unwrap();
        assert!(!group.contains("intercept_rule"), "{group}");
        assert!(group_help("tc").is_none() && group_help("tcp.list").is_none());

        for (asked, first) in [
            ("tcp.connections.list", "tcp.list"),
            ("tcp_get", "tcp.get"),
            ("websocket.get", "capture.websocket.get"),
            ("capture.auto-replace.set", "capture.auto_replace.set"),
            ("proxy.configure", "capture.proxy.configure"),
        ] {
            let error = offered(asked).map(|_| ()).unwrap_err().to_string();
            let near = error.split("The nearest: ").nth(1).unwrap();
            let near: Vec<_> = near.split(", ").collect();
            assert!(near.contains(&first) && near.len() == 3, "{error}");
        }
    }

    #[test]
    fn what_is_offered_leads_to_no_file_and_no_other_session() {
        for operation in [
            "scope.set",
            "capture.intercept.on",
            "capture.http.unread",
            "sequence.run",
            "session.create",
            "tcp.list",
        ] {
            assert!(offered(operation).is_ok(), "{operation}");
        }
        for operation in [
            "replay.send",
            "capture.browser.open",
            "capture.http.import",
            "target.service_map.definition.remove",
            "skills.install",
            "saved.v1",
            "schema",
        ] {
            assert!(offered(operation).is_err(), "{operation}");
        }
        for spec in manifest_operations() {
            for field in fields(&spec) {
                assert!(!NOT_TAKEN.contains(&field.as_str()), "{}", spec.operation);
                assert!(!field.contains("file"), "{}: {field}", spec.operation);
            }
        }
        for (name, _) in CONTENT {
            assert!(offered(name).is_ok(), "{name}");
        }
        for (area, _, screen) in AREAS {
            let is_one = |screen: &str| SCREENS.iter().any(|(name, _)| *name == screen);
            assert!(screen.is_none_or(is_one), "{area} leads to no screen");
        }
        let help = help_text(&offered("replay.update").unwrap());
        assert!(help.contains("- label"), "{help}");
        assert!(!help.contains("- host"), "{help}");
        let help = help_text(&offered("capture.http.export").unwrap());
        assert!(help.contains("- requests"), "{help}");
        assert!(!help.contains("out`") && !help.contains("- out"), "{help}");
        assert!(!help.contains("with_sign_ins"), "{help}");
        let help = help_text(&offered("capture.intercept_rule.create").unwrap());
        assert!(help.contains("One of: request, response, both."), "{help}");
    }
}
