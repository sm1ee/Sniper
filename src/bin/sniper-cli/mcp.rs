//! `sniper-cli mcp`: Sniper's tools for the agent of the Agent panel, as an MCP
//! server on stdin and stdout.
//!
//! Sniper starts the agent, and the agent starts this. The server holds the run
//! to what it may do, by the token every call here carries (`src/agent.rs`).
//! What this adds is what the agent does not get to see: the values of cookies
//! and sign-in headers. The requests it makes carry them all the same.

use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ops::Range,
    sync::{Arc, LazyLock, Mutex},
};

use aho_corasick::AhoCorasick;
use sniper::{
    agent::{
        hidden::{
            encoded, from_its_key, in_headers, named_beside, tells, uses_beside, Text, Use, CUT,
            SHORTEST,
        },
        pictures, File,
    },
    browser::drive,
    model::MessageRecord,
    not_called::NotCalledList,
    recheck::Shows,
    service_map::{ServiceMapSnapshot, ServiceOrigin},
    service_map_auth, sign_ins,
    source_maps::{self, SourceMap},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::mpsc,
};

use super::*;

mod actions;
mod compared;

/// Names the run on every call this process makes.
pub(super) const TOKEN_ENV: &str = "SNIPER_AGENT_TOKEN";
/// Names the operation a process of ours carries out.
pub(super) const CALL_ENV: &str = "SNIPER_AGENT_CALL";

/// Begins what stands for a value the agent does not see. The number after it
/// is the value's, so the agent can tell one sign-in from another. Left in a
/// header it writes, the value is put back.
const HIDDEN: &str = "[hidden by Sniper";
/// Bytes on either side of a hit in History, unless the agent asks for more,
/// and the most the server gives.
const AROUND: usize = 40;
const MOST_AROUND: usize = 400;
/// Characters of one body in one answer.
const BODY_PART: usize = 12_000;
/// Bytes of one binary body in one answer, and of all that are in it.
const BYTES_PART: usize = 256;
const BYTES_ANSWER: usize = 2_048;
/// Files of a source map in one answer.
const FILES: usize = 400;
/// Characters of one answer. Claude Code writes one of 50,000 to a file, which
/// this agent has no tool to open.
const ANSWER: usize = 45_000;

pub(super) async fn serve(api: Option<String>, session: Option<Uuid>) -> Result<()> {
    let session = session.context("--session-id is required")?;
    if env::var_os(TOKEN_ENV).is_none() {
        bail!("Sniper's Agent panel starts this command");
    }
    let tools = Arc::new(Tools {
        api: ApiClient::discover(api).await?,
        session,
        sending: Default::default(),
        opened: Default::default(),
        secrets: Default::default(),
        fuzzer_text: Default::default(),
    });

    let (answers, mut answered) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        let mut out = tokio::io::stdout();
        while let Some(answer) = answered.recv().await {
            let line = format!("{answer}\n");
            if out.write_all(line.as_bytes()).await.is_err() || out.flush().await.is_err() {
                return;
            }
        }
    });

    // Calls run side by side: one of them can wait for the person for an hour.
    let mut running = HashMap::<String, tokio::task::AbortHandle>::new();
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await.context("failed to read stdin")? {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let method = message["method"].as_str().unwrap_or_default();
        let Some(id) = message.get("id").cloned() else {
            if method == "notifications/cancelled" {
                let id = message["params"]["requestId"].to_string();
                if let Some(call) = running.remove(&id) {
                    call.abort();
                }
            }
            continue;
        };
        let answer = match method {
            "initialize" => Ok(json!({
                "protocolVersion": message["params"]["protocolVersion"],
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "sniper", "version": env!("CARGO_PKG_VERSION") },
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tool_list() })),
            "tools/call" => {
                running.retain(|_, call| !call.is_finished());
                let (tools, answers) = (tools.clone(), answers.clone());
                let name = id.to_string();
                let call = tokio::spawn(async move {
                    let called = tools.call(&message["params"]);
                    let called = READ_AT.scope(RefCell::default(), called).await;
                    let (text, picture, failed) = match called {
                        Ok((text, picture)) => (text, picture, false),
                        Err(error) => (format!("{error:#}"), None, true),
                    };
                    let (text, failed) = match tools.hide(&text).await {
                        Ok(text) => (text, failed),
                        Err(error) => (format!("{error:#}"), true),
                    };
                    let mut text = cut(&text, ANSWER);
                    if text.ends_with(CUT) {
                        text += "\n[The answer is cut here. Ask for less at a time.]";
                    }
                    let mut content = vec![json!({ "type": "text", "text": text })];
                    // Beside the text: a cut would break it. Some programs
                    // leave it out of a failure, or with `structuredContent`.
                    content.extend(picture.filter(|_| !failed));
                    let _ = answers.send(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "content": content, "isError": failed },
                    }));
                });
                running.insert(name, call.abort_handle());
                continue;
            }
            _ => Err(json!({ "code": -32601, "message": "Method not found" })),
        };
        let _ = answers.send(match answer {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
        });
    }
    // The agent is gone. The calls that still run end with this process.
    Ok(())
}

fn tool(name: &str, reads: bool, description: &str, fields: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": fields,
            "required": required,
            "additionalProperties": false,
        },
        "annotations": { "readOnlyHint": reads },
    })
}

fn tool_list() -> Vec<Value> {
    let text = |description: &str| json!({ "type": "string", "description": description });
    let number = |description: &str| json!({ "type": "integer", "description": description });
    let mut tools = vec![
        tool(
            "history_search",
            true,
            "Requests captured in this session, newest first: number, method, URL, status, type and size. \
             To read client code, search `mime` javascript for what matters in it, such as postMessage, innerHTML or location, \
             then give `request` for every place in one file. \
             What was relayed over TCP and UDP is in `action`: tcp.list and tcp.get.",
            json!({
                "contains": text("Text to find in URLs, headers and bodies. Shows where it is, and which request had it first."),
                "query": text("Text to find in the method, host, path, status or type, or the beginning of a URL."),
                "method": text("Such as POST."),
                "host": text("Part of the host."),
                "status": text("Such as 403, 4xx or 200-299."),
                "mime": text("Part of the response type, such as json."),
                "before": number("Only requests older than this number, to go on from a full list."),
                "limit": number("How many, 50 unless given, 200 at most."),
                "around": number("Characters to show on either side of `contains`, 40 unless given, 400 at most."),
                "request": number("Looks for `contains` in the bodies of this request alone and gives every place, with its position for request_read."),
                "from": number("With `request`: go on from this place."),
                "browser_requests": { "type": "boolean", "description": "Also what the browser sent by itself, for updates and its own services. Left out unless true." },
            }),
            &[],
        ),
        tool(
            "request_read",
            true,
            "One captured request with its response and what Sniper changed in them, or the request in a Replay tab. \
             A long body comes in parts. A response that is a picture comes with the picture. \
             The values of cookies and sign-in headers are hidden and numbered: the same number is the same value. \
             A number that begins with 0 is of a value under 16 characters, and says nothing about two of them.",
            json!({
                "request": number("Its number in HTTP."),
                "compared_to": number("The number of another request: gives only what differs between the response of that one and of this one."),
                "id": text("Its id, where another tool gave that instead."),
                "tab": number("A Replay tab, instead of a captured request."),
                "request_body_from": number("Read on in the request body from this character, or byte of a binary one."),
                "response_body_from": number("Read on in the response body, or in the file of `source`, from this character, or byte of a binary one."),
                "source": text("The original source, where the response is a source map or a script with its map inside: the name of a file gives its text, a part of a name lists the files with it, and \"\" those of the app."),
            }),
            &[],
        ),
        tool(
            "service_map",
            true,
            "The hosts of this session: endpoints, how requests sign in, server and front-end technology, known vulnerabilities, the Scope, and the endpoints that a script or a form names and nobody called.",
            json!({ "origin": text("One origin in full, such as https://shop.example.com.") }),
            &[],
        ),
        tool(
            "findings_read",
            true,
            "What Sniper's scanner and you have found so far. With an id, one finding in full.",
            json!({ "id": text("The id a list gave.") }),
            &[],
        ),
        tool(
            "replay_open",
            false,
            "Makes a request in a Replay tab, where the person sees it and can edit it. Sends nothing. \
             Start from a captured request to keep its headers and its sign-in, and name only what is different. \
             To try the next variant, change the tab you have instead of opening another.",
            json!({
                "label": text("A short name for the tab, such as: Order of another user."),
                "from": number("Start from this captured request."),
                "from_tab": number("Start from a copy of this Replay tab."),
                "tab": number("Change this tab, which you opened, instead of opening one."),
                "url": text("An absolute URL, or a path to stay on the same host."),
                "method": text("Such as POST."),
                "headers": {
                    "type": "object",
                    "additionalProperties": { "type": ["string", "array", "null"], "items": { "type": "string" } },
                    "description": "Headers to set. A text sets the header once, a list as many times as it has texts, and null removes it. \
                        In the field where a hidden value stood, write what stands for it. One whose number begins with 0 \
                        goes back only to the host it was read at.",
                },
                "body": text("The new body. Content-Length follows it."),
                "sign_in_from": {
                    "type": ["integer", "string"],
                    "description": "Use the cookies and sign-in headers of this captured request instead, or of a sign-in \
                        the person saved, by its name. A name goes only to the hosts it was saved for: action sign_in.list has them.",
                },
            }),
            &[],
        ),
        tool(
            "replay_send",
            false,
            "Sends the request of a tab you opened, and gives the response. The person may be asked first, \
             and may edit the request before it goes out.",
            json!({ "tab": number("The number replay_open gave.") }),
            &["tab"],
        ),
        tool(
            "finding_add",
            false,
            "Writes a finding to Findings. Only for what a response has shown. With `control` and `shows` \
             Sniper then sends both requests again and says whether the finding holds, so give them \
             where you can. Where the request is a step of a sequence behind another one, give `shows` \
             alone: Sniper runs the sequence again, up to that step.",
            json!({
                "request": number("The captured request that shows it."),
                "title": text("The problem in one line."),
                "severity": { "type": "string", "enum": ["info", "low", "medium", "high", "critical"] },
                "detail": text("What is wrong, how to repeat it, and what an attacker gets."),
                "evidence": text("The part of the response that shows it."),
                "control": number(
                    "The captured request where the bug must not show: the same request to the same host, \
                     signed out, with another id or with a harmless value.",
                ),
                "shows": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 3,
                    "description": "What the response of `request` has and that of `control` does not. All of it has to be there. Nothing that is hidden from you.",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "minProperties": 1,
                        "maxProperties": 1,
                        "properties": {
                            "status": number("The status, such as 200."),
                            "text": text("A text of the body, letter by letter."),
                            "header": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["name", "value"],
                                "properties": {
                                    "name": text("Such as Location."),
                                    "value": text("A text of its value."),
                                },
                            },
                        },
                    },
                },
            }),
            &["request", "title", "severity", "detail"],
        ),
        tool(
            "file_write",
            false,
            "Makes a text file that the person can look at and save. Use it for a report, a table or a page \
             that they ask for as a file, such as Markdown, CSV or HTML, and not for a short answer. \
             What stands for a hidden value stays in it as it is.",
            json!({
                "name": text("Its name, such as report.md."),
                "text": text("All that is in it."),
            }),
            &["name", "text"],
        ),
        tool(
            "file_read",
            true,
            "A text file of this conversation, in parts: one that the person sent, or one you made. \
             Values whose name says that they sign in are hidden.",
            json!({
                "file": text("Its name. Of two with the same name it is the last one."),
                "from_line": number("Read on from this line."),
                "lines": number("How many lines at most."),
                "from_character": number("Read on in a line that is longer than a part."),
            }),
            &["file"],
        ),
        tool(
            "browser_read",
            true,
            "The page you have open in the browser, as text. What can be used has a mark such as @21.",
            json!({
                "from": number("Read on in the same text from this character."),
                "tab": number("Another tab, by its number in the last answer."),
            }),
            &[],
        ),
        tool(
            "browser_do",
            false,
            "Uses the browser step by step, opening it if need be, and gives the page it ends on, as browser_read does. \
             The browser has the person's sign-ins, and the person may be asked first. \
             Steps: goto (url), back, reload, click (target), type (target, text: replaces what is there), \
             select (target, text: a value or label), press (text: a key such as Enter, Tab, Escape or ArrowDown; target if need be), \
             hover (target), scroll (target, or text: up or down), wait (text: until the page shows it; without it, until the page is quiet), \
             tab (text: its number), close, and hand_over, which gives the browser to the person and comes last. \
             A target is a mark of the page you read last, so a round ends where the page becomes another one. \
             A list that opens while a field is in use can close at the end of a round: choose from it in the same round, with keys.",
            json!({
                "steps": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": drive::STEPS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "do": {
                                "type": "string",
                                "enum": drive::VERBS,
                            },
                            "target": text("A mark, such as @21."),
                            "text": text("What the step takes."),
                            "url": text("An absolute URL, for goto."),
                            "accept": {
                                "type": "boolean",
                                "description": "For click and press: answer OK to a dialog the step brings up. Otherwise the answer is Cancel.",
                            },
                        },
                        "required": ["do"],
                        "additionalProperties": false,
                    },
                },
            }),
            &["steps"],
        ),
    ];
    tools.extend(actions::tool_list());
    tools
}

struct Tools {
    api: ApiClient,
    session: Uuid,
    /// Held while a request waits for the person and goes out: the tab they
    /// look at stays as it is, and one card is up at a time.
    sending: tokio::sync::Mutex<()>,
    /// The agent's tabs that this run opened or used, by number. It changes and
    /// sends no other.
    opened: Mutex<HashMap<usize, String>>,
    /// What to keep out of bodies and messages too.
    secrets: Mutex<Secrets>,
    /// The request this run put in the Fuzzer. Another one there is the
    /// person's.
    fuzzer_text: Mutex<Option<String>>,
}

tokio::task_local! {
    /// The place of the request that a call shows, once it knows it.
    static READ_AT: RefCell<String>;
}

/// From here on, what a call hides was read at the place of a request.
fn read_at(place: Result<String, String>) {
    let _ = READ_AT.try_with(|at| at.replace(place.unwrap_or_default()));
}

/// What stands for each value that the agent was told is hidden.
#[derive(Clone, Default)]
struct Secrets {
    /// The number of a long value, the same in every answer.
    numbers: HashMap<String, usize>,
    /// The short ones, each as often as it was shown, with the place where it
    /// was read. A guess can be one of those, so no number says that two places
    /// have the same.
    short: Vec<(String, String)>,
    /// The ids of Sniper's own sessions, which sign in nowhere.
    sessions: HashSet<String>,
}

impl Secrets {
    /// What stands for a value. The number of a short one begins with 0, and is
    /// as long as the next one: a part of a body begins where the last one ended.
    fn stand_in(&mut self, value: &str) -> String {
        if value.len() < SHORTEST {
            let place = READ_AT.try_with(|at| at.borrow().clone());
            self.short
                .push((value.to_string(), place.unwrap_or_default()));
            return format!("{HIDDEN}: value 0{:05}]", self.short.len());
        }
        let next = self.numbers.len() + 1;
        let number = *self.numbers.entry(value.to_string()).or_insert(next);
        format!("{HIDDEN}: value {number}]")
    }

    /// The value that something stands for.
    fn behind(&self, shown: &str) -> Option<&String> {
        let number = shown.strip_prefix(HIDDEN)?.strip_prefix(": value ")?;
        let number = number.strip_suffix(']')?;
        let at: usize = number.parse().ok()?;
        match number.starts_with('0') {
            true => self.short.get(at.checked_sub(1)?).map(|(value, _)| value),
            false => self
                .numbers
                .iter()
                .find_map(|(value, number)| (*number == at).then_some(value)),
        }
    }

    /// Refuses a short value in a header of a request to a place where it was
    /// not read, whatever it is. It can be the agent's own guess, shown to it
    /// with a number, and a check of that would tell whether it is right.
    fn stay_at(&self, place: &str, written: &str) -> Result<()> {
        for part in written.split(HIDDEN).skip(1) {
            let number = part.split(']').next().unwrap_or_default();
            let short = number.strip_prefix(": value 0").and_then(|at| {
                let at = at.parse::<usize>().ok()?.checked_sub(1)?;
                self.short.get(at)
            });
            if short.is_some_and(|(_, at)| at.is_empty() || at != place) {
                bail!(
                    "{HIDDEN}{number}] goes back only to the host it was read at with request_read. \
                     To take the sign-in of a captured request to another host, start `from` it \
                     and leave the header out."
                );
            }
        }
        Ok(())
    }

    /// The values that have a number of their own, as they are and encoded.
    fn known(&self) -> impl Iterator<Item = String> + '_ {
        self.numbers
            .keys()
            .filter(|value| !self.sessions.contains(*value))
            .flat_map(|value| [value.clone(), encoded(value)])
    }

    /// A text without these values, the ones that have a number and the ones
    /// that their names tell. `beside` is the rest of a request that it is a part
    /// of, and `session` is Sniper's own id of the session.
    fn hide(
        &mut self,
        text: &str,
        beside: &str,
        mut values: HashSet<String>,
        session: &str,
    ) -> Result<String> {
        let mut named = named_beside(text, beside);
        let is_all = |at: &std::ops::Range<usize>| at.len() == text.len();
        named.retain(|at| {
            let value = &text[at.clone()];
            let is_own = value == session || self.sessions.contains(value);
            is_all(at) || !is_own && !value.contains(HIDDEN)
        });
        let whole = |at: &std::ops::Range<usize>| {
            !is_all(at) && !text[at.end..].starts_with(CUT) && !text[..at.start].ends_with(CUT)
        };
        let (named, parts): (Vec<_>, Vec<_>) = named.into_iter().partition(whole);
        values.extend(named.iter().map(|at| text[at.clone()].to_string()));
        values.extend(self.known());
        // What stands for one is no value, though a site can send it back.
        values.retain(|value| !value.contains(HIDDEN));
        let mut found = Text::new(text).find_all(&values);
        found.extend(named.into_iter().map(|at| (at.clone(), &text[at])));
        found.extend(parts.into_iter().map(|at| (at, "")));
        // A value can be the beginning of another: the longer one goes. One that
        // is known is told by its number.
        found.sort_by_key(|(at, value)| {
            let unknown = value.is_empty();
            (at.start, Reverse(at.end), unknown, value.len())
        });
        let (mut shown, mut end) = (String::with_capacity(text.len()), 0);
        for (at, value) in found {
            if at.start >= end {
                shown += &text[end..at.start];
                shown += &match at.len() == value.len() {
                    true => self.stand_in(value),
                    false => format!("{HIDDEN}]"),
                };
            }
            end = end.max(at.end);
        }
        Ok(shown + &text[end..])
    }

    /// A text the agent wrote, with the values it was not shown. Each has to
    /// stand in one of `held` in the same field: a value goes back to where it
    /// was, and to no other place. A short one goes to where some value is hidden
    /// in that field, for a refusal would tell that another one stands there.
    /// A variable of GraphQL goes back where the query uses it for the same alone.
    /// `beside` is the rest of the request, as it was and as it will be. `mask`
    /// hides what the shape of an answer shows, as the answer that shows this text
    /// will.
    fn put_back(
        &self,
        text: &str,
        held: &[String],
        [was_beside, beside]: [&str; 2],
        mask: &dyn Fn(&str) -> String,
    ) -> Result<String> {
        if !text.contains(HIDDEN) {
            return Ok(text.to_string());
        }
        let (mut whole, mut rest) = (String::new(), text);
        let mut put = Vec::new();
        let as_shown = |text: &str, beside: &str| {
            let mut secrets = self.clone();
            secrets.hide(&mask(text), beside, HashSet::new(), "")
        };
        let with_uses = |text: String| (uses(&text, was_beside), text);
        let (now, mut held_shown) = (uses(text, beside), None);
        let held: Vec<_> = held.iter().cloned().map(with_uses).collect();
        while let Some(at) = rest.find(HIDDEN) {
            let end = rest[at..].find(']').map(|end| at + end + 1);
            let shown = &rest[at..end.unwrap_or(rest.len())];
            let value = self.behind(shown).with_context(|| not_its_field(shown))?;
            whole += &rest[..at];
            let field = field_before(&whole);
            let its = use_at(&now, text.len() - rest.len() + at);
            if its == Some(&None) {
                bail!(not_its_field(shown));
            }
            // JSON can have it with escapes.
            let escaped = json!(value).to_string();
            let escaped = escaped[1..escaped.len() - 1].to_string();
            let is_there = |(uses, text): &(Vec<_>, String), value: &str| {
                let mut places = text.match_indices(value);
                places.any(|(at, _)| field_before(&text[..at]) == field && use_at(uses, at) == its)
            };
            let value = if value.len() < SHORTEST {
                if held_shown.is_none() {
                    let shown = held.iter().map(|(_, text)| as_shown(text, was_beside));
                    let shown: Result<Vec<_>> = shown.map(|it| it.map(with_uses)).collect();
                    held_shown = Some(shown?);
                }
                let mut held = held_shown.iter().flatten();
                let as_json = serde_json::from_str::<String>(&format!("\"{value}\""));
                let is_json = field.1.ends_with('"') && as_json.is_err();
                let value = if is_json { &escaped } else { value };
                held.any(|text| is_there(text, HIDDEN)).then_some(value)
            } else {
                let mut forms = [value, &escaped].into_iter();
                forms.find(|value| held.iter().any(|text| is_there(text, value)))
            };
            let value = value.with_context(|| not_its_field(shown))?;
            whole += value;
            put.push((shown, value.clone()));
            rest = &rest[at + shown.len()..];
        }
        whole += rest;
        // The field alone does not say that it is hidden there: `password` is
        // a label when it has several words.
        let (had, answer) = (as_shown(text, beside)?, as_shown(&whole, beside)?);
        for (shown, value) in put {
            if times_shown(&answer, &value) > times_shown(&had, &value) {
                bail!(not_its_field(shown));
            }
        }
        Ok(whole)
    }

    /// Refuses another query `beside` a part of a request that the agent left as
    /// it was, where that uses a hidden variable in this part for something else.
    fn stay_in_use(&self, text: &str, beside: [&str; 2]) -> Result<()> {
        let [had, has] = beside.map(|it| uses(text, it));
        if had.is_empty() && has.is_empty() {
            return Ok(());
        }
        let mut hidden = named_beside(text, beside[0]);
        let known = Text::new(text)
            .find_all(&self.known().collect())
            .into_iter();
        hidden.extend(known.map(|(at, _)| at));
        let differ = |these: &Uses, others: &Uses| {
            these.iter().any(|(at, its)| {
                let is_hidden = |it: &Range<usize>| it.start < at.end && at.start < it.end;
                let is_same = its.is_some() && use_at(others, at.start) == Some(its);
                !is_same && hidden.iter().any(is_hidden)
            })
        };
        if differ(&had, &has) || differ(&has, &had) {
            bail!(
                "a value that is hidden is a variable, and goes on only to what the query gave it \
                 to: write `url` and `body`, with a value of your own there"
            );
        }
        Ok(())
    }
}

/// The places of the variables of GraphQL in a text, with what each is used for.
type Uses = Vec<(Range<usize>, Use)>;

/// What stands for a hidden value is read as a number: it can stand in place of one.
fn uses(text: &str, beside: &str) -> Uses {
    static SHOWN: LazyLock<regex::Regex> = LazyLock::new(|| {
        let shown = format!(r"{}[^\]]*\]", regex::escape(HIDDEN));
        regex::Regex::new(&shown).expect("a valid pattern")
    });
    let plain = |text: &str| {
        let number = |it: &regex::Captures| "1".repeat(it[0].len());
        SHOWN.replace_all(text, number).into_owned()
    };
    uses_beside(&plain(text), &plain(beside))
}

fn use_at(uses: &Uses, at: usize) -> Option<&Use> {
    uses.iter().find(|it| it.0.contains(&at)).map(|it| &it.1)
}

fn not_its_field(shown: &str) -> String {
    format!(
        "{shown} did not stand there: a hidden value goes back only into the field that had it, \
         written as it was shown"
    )
}

/// The field that a value stands in, by the text before it: its name, the signs
/// behind that, and what it has before the value, such as `Bearer`.
fn field_before(text: &str) -> (String, String, String) {
    // No name is longer, and a text can have a value very many times.
    let text = &text[text.ceil_char_boundary(text.len().saturating_sub(1024))..];
    let in_name = |letter: char| letter.is_alphanumeric() || "_-.$%".contains(letter);
    let begins = text.trim_end_matches(|letter| in_name(letter) || letter == ' ');
    let named = begins.trim_end_matches(|letter| !in_name(letter));
    let name = &named[named.trim_end_matches(in_name).len()..];
    let mut inner = text[begins.len()..].trim_start();
    // An address in it has fields of its own, and the others can change.
    let lower = inner.to_ascii_lowercase();
    let ends = ["%26", "%3f", "%3b", "%2526", "%253f", "%253b"];
    let ends = ends
        .iter()
        .filter_map(|end| Some(lower.rfind(end)? + end.len()));
    if let Some(end) = ends.max().filter(|end| *end < inner.len()) {
        inner = &inner[end..];
    }
    // So has JSON: `%7B%22user%22%3A%22bob%22%2C%22password%22%3A%22`.
    static KEY: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new("(?i)(?:%7b|%2c)(?:%20)*(%22[^%]+%22%3a(?:%20)*(?:%22)?)$")
            .expect("a valid pattern")
    });
    if let Some(key) = KEY.captures(inner).and_then(|it| it.get(1)) {
        inner = key.as_str();
    }
    (
        name.to_ascii_lowercase(),
        begins[named.len()..].split_whitespace().collect(),
        inner.to_string(),
    )
}

/// How often a value is in a text beside what stands for hidden ones.
fn times_shown(text: &str, value: &str) -> usize {
    let mut parts = text.split(HIDDEN);
    let first = parts.next().unwrap_or_default();
    let others = parts.filter_map(|part| Some(part.split_once(']')?.1));
    let parts = std::iter::once(first).chain(others);
    parts.map(|part| part.matches(value).count()).sum()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistorySearch {
    contains: Option<String>,
    query: Option<String>,
    method: Option<String>,
    host: Option<String>,
    status: Option<String>,
    mime: Option<String>,
    before: Option<u64>,
    limit: Option<usize>,
    around: Option<usize>,
    request: Option<u64>,
    from: Option<usize>,
    #[serde(default)]
    browser_requests: bool,
}

impl HistorySearch {
    fn around(&self) -> usize {
        self.around.unwrap_or(AROUND).min(MOST_AROUND)
    }

    /// The rows it is about.
    fn rows(&self) -> HistoryListArgs {
        let status = self.status.as_ref().and_then(|text| text.parse().ok());
        HistoryListArgs {
            query: self.query.clone(),
            method: self.method.clone(),
            host: self.host.clone(),
            status,
            status_range: self.status.clone().filter(|_| status.is_none()),
            mime: self.mime.clone(),
            before_sequence: self.before,
            limit: Some(self.limit.unwrap_or(50).clamp(1, 200)),
            hide_browser_requests: !self.browser_requests,
            page: true,
            ..Default::default()
        }
    }

    /// Reads an address in `host` or `query` as the host and the path that
    /// History keeps apart. False when there is none.
    fn read_address(&mut self) -> bool {
        let mut read = false;
        if let Some((host, path)) = self.host.as_deref().and_then(address) {
            self.host = Some(host);
            self.query = self.query.take().or(path);
            read = true;
        }
        if let Some((host, path)) = self.query.as_deref().and_then(address) {
            // Another host than the one it names stays what was asked for.
            if self.host.as_ref().is_none_or(|had| host.contains(had)) {
                (self.host, self.query) = (Some(host), path);
                read = true;
            }
        }
        read
    }
}

/// The host and the path of a text that begins a URL, such as
/// `example.com:443/orders`. History names no default port.
fn address(text: &str) -> Option<(String, Option<String>)> {
    let text = text.trim().split('#').next().unwrap_or_default();
    let (scheme, rest) = text.split_once("://").unwrap_or(("", text));
    let scheme = scheme.to_ascii_lowercase();
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let host = match (scheme.as_str(), authority.rsplit_once(':')) {
        ("" | "https", Some((host, "443"))) | ("" | "http", Some((host, "80"))) => host,
        _ => authority,
    };
    let host_and_path = host.contains('.') && !path.is_empty();
    let begins_a_url = match scheme.as_str() {
        "" => host != authority || host_and_path,
        scheme => matches!(scheme, "http" | "https"),
    };
    (begins_a_url && !host.is_empty()).then(|| {
        (
            host.to_string(),
            Some(path.to_string()).filter(|path| !path.is_empty()),
        )
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestRead {
    request: Option<u64>,
    id: Option<Uuid>,
    tab: Option<usize>,
    compared_to: Option<u64>,
    request_body_from: Option<usize>,
    response_body_from: Option<usize>,
    source: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceMapRead {
    origin: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindingsRead {
    id: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplayOpen {
    label: Option<String>,
    from: Option<u64>,
    from_tab: Option<usize>,
    tab: Option<usize>,
    url: Option<String>,
    method: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, Option<HeaderTexts>>,
    body: Option<String>,
    sign_in_from: Option<SignInFrom>,
}

/// A captured request by its number, or a saved sign-in by its name.
#[derive(Deserialize)]
#[serde(untagged, expecting = "a sign-in is the number of a request or a name")]
enum SignInFrom {
    Request(u64),
    Name(String),
}

/// What the agent writes for one header: a request can have it several times.
#[derive(Deserialize)]
#[serde(untagged, expecting = "a header is a text, a list of texts or null")]
enum HeaderTexts {
    One(String),
    Each(Vec<String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplaySend {
    tab: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindingAdd {
    request: u64,
    title: String,
    severity: Severity,
    detail: String,
    #[serde(default)]
    evidence: String,
    control: Option<u64>,
    shows: Option<Vec<Shows>>,
}

impl HeaderTexts {
    fn each(&self) -> &[String] {
        match self {
            Self::One(text) => std::slice::from_ref(text),
            Self::Each(texts) => texts,
        }
    }
}

/// The server says what is wrong with it.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FileWrite {
    name: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileRead {
    file: String,
    from_line: Option<usize>,
    lines: Option<usize>,
    from_character: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserRead {
    from: Option<usize>,
    tab: Option<usize>,
}

/// The server says what is wrong with a step.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserDo {
    steps: Value,
}

#[derive(Deserialize)]
struct BrowserPage {
    url: String,
    title: String,
    text: String,
    next: usize,
    total: usize,
    tabs: Vec<BrowserTab>,
    notes: Vec<String>,
    done: usize,
    failed: Option<String>,
}

#[derive(Deserialize)]
struct BrowserTab {
    number: usize,
    title: String,
    url: String,
    current: bool,
}

fn input<T: DeserializeOwned>(params: &Value) -> Result<T> {
    let arguments = match &params["arguments"] {
        Value::Null => json!({}),
        arguments => arguments.clone(),
    };
    serde_json::from_value(arguments).map_err(|error| anyhow!("{error}"))
}

impl Tools {
    /// What a tool answers, and the picture that goes with it.
    async fn call(&self, params: &Value) -> Result<(String, Option<Value>)> {
        let text = match params["name"].as_str().unwrap_or_default() {
            "history_search" => self.history_search(input(params)?).await,
            "request_read" => return self.request_read(input(params)?).await,
            "service_map" => self.service_map(input(params)?).await,
            "findings_read" => self.findings_read(input(params)?).await,
            "replay_open" => self.replay_open(input(params)?).await,
            "replay_send" => self.replay_send(input(params)?).await,
            "finding_add" => self.finding_add(input(params)?).await,
            "file_write" => self.file_write(input(params)?).await,
            "file_read" => self.file_read(input(params)?).await,
            "browser_read" => self.browser_read(input(params)?).await,
            "browser_do" => self.browser_do(input(params)?).await,
            "show" => self.show(input(params)?).await,
            "sequence_save" => self.sequence_save(input(params)?).await,
            "fuzzer_run" => self.fuzzer_run(input(params)?).await,
            "action" => self.action(input(params)?).await,
            "action_help" => self.action_help(input(params)?),
            name => bail!("there is no tool {name}"),
        };
        Ok((text?, None))
    }

    /// Says in the panel what was done. The work does not depend on it.
    async fn step(&self, text: &str, record: Option<Uuid>, tab: Option<&str>) {
        self.say(json!({ "text": text, "record_id": record, "tab_id": tab }))
            .await;
    }

    /// Whether a window shows it.
    async fn say(&self, mut step: Value) -> bool {
        // The next program is told these lines too.
        let text = step["text"].as_str().unwrap_or_default();
        let Ok(text) = self.hide(text).await else {
            return false;
        };
        step["text"] = json!(cut(&text, 300));
        let said = self.api.post_json("/api/agent/step", &step).await;
        said.unwrap_or(false)
    }

    /// A read with no time limit: a search of a long session takes its time.
    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.api
            .request_json_with_client(&self.api.long_client, Method::GET, path, None::<()>)
            .await
    }

    fn stand_in(&self, value: &str) -> String {
        self.secrets.lock().unwrap().stand_in(value)
    }

    /// A text without what signs in anywhere in the session. Sniper knows the
    /// values, so without its answer nothing is shown.
    async fn hide(&self, text: &str) -> Result<String> {
        self.hide_beside(text, "").await
    }

    /// The same for the body of a request: a query in its address says what the
    /// variables in it are.
    async fn hide_beside(&self, text: &str, address: &str) -> Result<String> {
        let values = self.values_in(text).await?;
        let session = self.session.to_string();
        let mut secrets = self.secrets.lock().unwrap();
        secrets.hide(text, address, values, &session)
    }

    async fn values_in(&self, text: &str) -> Result<HashSet<String>> {
        let body = Some(json!({ "text": text }));
        let (client, path) = (&self.api.long_client, "/api/agent/hidden");
        self.api
            .request_json_with_client(client, Method::POST, path, body)
            .await
    }

    async fn history_search(&self, mut search: HistorySearch) -> Result<String> {
        search.contains = search.contains.filter(|value| !value.is_empty());
        search.method = search.method.filter(|method| !method.trim().is_empty());
        if let Some(number) = search.request {
            return self.places(number, &search).await;
        }
        // It would be looked for as this text. Whether a request has the value
        // is not told: only that the agent asks with what it was shown.
        let asked = search.contains.iter().chain(&search.query);
        if asked.into_iter().any(|text| text.contains(HIDDEN)) {
            bail!(
                "a hidden value cannot be searched for: Sniper searches what you are shown. Read the \
                 requests with request_read: from 16 characters on, the same number is the same value"
            );
        }
        let (mut text, matched) = self.search(&search).await?;
        if !matched && search.read_address() {
            (text, _) = self.search(&search).await?;
        }
        let step = match &search.contains {
            Some(value) => format!("Searched for “{value}”"),
            None => "Searched HTTP".to_string(),
        };
        self.step(&step, None, None).await;
        Ok(text + &self.left_out_text(&search).await?)
    }

    /// Every place in the bodies of one request that has a text, in parts.
    async fn places(&self, number: u64, search: &HistorySearch) -> Result<String> {
        let value = search.contains.as_ref();
        let value = value.context("`request` goes with `contains`")?;
        let record = as_text(self.record(number).await?);
        let step = format!("Searched #{number} for “{value}”");
        self.step(&step, Some(record.id), None).await;
        let searcher = AhoCorasick::builder()
            .ascii_case_insensitive(true)
            .build([value])?;
        let (limit, around) = (search.rows().limit.unwrap_or_default(), search.around());
        let (mut text, mut notes) = (String::new(), String::new());
        let (mut count, mut shown, mut next) = (0, 0, None);
        let request = Some(("request", &record.request, &*record.path));
        let response = record.response.as_ref().map(|it| ("response", it, ""));
        for (side, message, address) in request.into_iter().chain(response) {
            if message.body_encoding == BodyEncoding::Base64 {
                notes += &format!("The {side} body is binary and was not searched.\n");
                continue;
            }
            if message.preview_truncated {
                notes += &format!("Sniper has only the beginning of the {side} body.\n");
            }
            // Before it is searched: a guess at a value finds nothing. The
            // positions are those of `body_text`, which hides it first too.
            let body = marked(&message.body_preview, message.preview_truncated);
            let body = self.hide_beside(&body, address).await?;
            let (mut at, mut position) = (0, 0);
            for place in searcher.find_iter(&body) {
                position += body[at..place.start()].chars().count();
                at = place.start();
                count += 1;
                if count < search.from.unwrap_or(1) || next.is_some() {
                    continue;
                }
                if shown == limit || text.len() > BODY_PART {
                    next = Some(count);
                    continue;
                }
                shown += 1;
                let start = body.floor_char_boundary(at.saturating_sub(around));
                let end = body.ceil_char_boundary(place.end() + around);
                let part = one_line(&body[start..end]);
                text += &format!("{count}. {side} body, {position}: {CUT}{part}{CUT}\n");
            }
        }
        text += &match (count, next) {
            (0, _) => format!("No body of #{number} has it.\n"),
            (_, None) => format!("Places in #{number}: {count}.\n"),
            (_, Some(next)) => {
                format!("Places in #{number}: {count}. `from`: {next} goes on.\n")
            }
        };
        Ok(text + &notes)
    }

    /// The rows of a search as text, and whether its filters let any through.
    async fn search(&self, search: &HistorySearch) -> Result<(String, bool)> {
        let args = search.rows();
        let limit = args.limit.unwrap_or_default();
        let mut without = match &search.method {
            Some(method) if method.trim().eq_ignore_ascii_case("connect") => "",
            _ => "&hide_connect=true",
        }
        .to_string();
        if let Some(value) = &search.contains {
            let args = HistorySearchArgs {
                query: args.query,
                method: args.method,
                host: args.host,
                status: args.status,
                status_range: args.status_range,
                mime: args.mime,
                value: value.clone(),
                context: Some(search.around()),
                before_sequence: args.before_sequence,
                // Some seconds of reading, so that "no request has it" is
                // about all of a long session.
                byte_budget: Some(1 << 30),
                ..Default::default()
            };
            if !search.browser_requests {
                without += "&hide_browser_requests=true";
            }
            let path = history_search_path(Some(self.session), &args);
            let mut found: Value = self.get(&(path + &without)).await?;
            self.mask_places(&mut found);
            let matched = found["records_considered"] != 0;
            return Ok((matches_text(&found, limit, search.around()), matched));
        }
        let path = history_list_path(Some(self.session), &args)?;
        let rows = page_rows(self.get(&(path + &without)).await?);
        if rows.is_empty() {
            return Ok(("Nothing in HTTP matches.\n".to_string(), false));
        }
        let mut text: String = rows.iter().map(row_text).collect();
        if rows.len() == limit {
            let last = rows[limit - 1].sequence;
            text += &format!("There may be more: `before`: {last} goes on.\n");
        }
        Ok((text, true))
    }

    /// Hides what the server says is hidden in the words around each hit. Those
    /// in headers are read by their lines, which `around_in_headers` does.
    fn mask_places(&self, found: &mut Value) {
        let hits = found["transactions"].as_array_mut().into_iter().flatten();
        for place in hits.flat_map(|hit| hit["matches"].as_array_mut().into_iter().flatten()) {
            let side = place["side"].as_str().unwrap_or_default();
            let hidden = place.get("hidden").filter(|_| !side.ends_with("headers"));
            let Some(hidden) = hidden.and_then(Value::as_array) else {
                continue;
            };
            let mut words = place["context"].as_str().unwrap_or_default().to_string();
            for it in hidden.iter().rev() {
                let at = |end: &str| it[end].as_u64().unwrap_or_default() as usize;
                let shown = self.stand_in(&words[at("start")..at("end")]);
                words.replace_range(at("start")..at("end"), &shown);
            }
            place["context"] = json!(words);
        }
    }

    /// What a search says of the rows it left out, as the History screen leaves
    /// them out: the CONNECT tunnels, and what the browser sent by itself.
    async fn left_out_text(&self, search: &HistorySearch) -> Result<String> {
        let page = |hide_browser_requests: bool| {
            let args = HistoryListArgs {
                limit: Some(1),
                before_sequence: None,
                hide_browser_requests,
                // In the order of capture the server stops at the limit, and
                // knows no total.
                sort_key: Some("host".to_string()),
                ..search.rows()
            };
            async move {
                let path = history_list_path(Some(self.session), &args)?;
                self.get::<Value>(&(path + "&hide_connect=true")).await
            }
        };
        let count = |page: &Value, of: &str| page[of].as_u64().unwrap_or_default();
        let left_out = |count: u64, one: &str, more: &str, how: &str| match count {
            0 => String::new(),
            1 => format!("1 {one} is left out: {how} gives it.\n"),
            count => format!("{count} {more} are left out: {how} gives them.\n"),
        };
        let all = page(false).await?;
        let mut text = match search.method {
            Some(_) => String::new(),
            None => left_out(
                count(&all, "hidden_connect_total"),
                "CONNECT tunnel",
                "CONNECT tunnels",
                "`method`: CONNECT",
            ),
        };
        if !search.browser_requests {
            let rest = page(true).await?;
            text += &left_out(
                count(&all, "filtered_total").saturating_sub(count(&rest, "filtered_total")),
                "request that the browser sent by itself",
                "requests that the browser sent by itself",
                "`browser_requests`: true",
            );
        }
        Ok(text)
    }

    async fn rows(&self, args: &HistoryListArgs) -> Result<Vec<TransactionSummary>> {
        let page = self
            .get(&history_list_path(Some(self.session), args)?)
            .await?;
        Ok(page_rows(page))
    }

    async fn by_id(&self, id: Uuid) -> Result<TransactionRecord> {
        self.get(&transaction_detail_path(id, Some(self.session)))
            .await
    }

    /// The number in History of a request a tab sent. The tab's own copy was
    /// made before the request had one.
    async fn number(&self, sent: &TransactionRecord) -> String {
        match self.by_id(sent.id).await {
            Ok(record) => format!("#{}", record.sequence),
            Err(_) => "a request that is no longer in HTTP".to_string(),
        }
    }

    /// A captured request by the number the person sees in History.
    async fn record(&self, number: u64) -> Result<TransactionRecord> {
        let row = numbered_row(&self.api, Some(self.session), number).await?;
        self.by_id(row.id).await
    }

    async fn request_read(&self, read: RequestRead) -> Result<(String, Option<Value>)> {
        let (from_request, from_response) = (read.request_body_from, read.response_body_from);
        let part = read.tab.is_some() || from_request.is_some() || from_response.is_some();
        if read.compared_to.is_some() && part {
            bail!("`compared_to` goes with `request` or `id` alone");
        }
        let other = read.tab.or(from_request).is_some() || read.compared_to.is_some();
        if read.source.is_some() && other {
            bail!("`source` goes with `request` or `id`, and `response_body_from`");
        }
        let record = match (read.request, read.id, read.tab) {
            (Some(number), None, None) => self.record(number).await?,
            (None, Some(id), None) => self.by_id(id).await?,
            (None, None, Some(number)) => {
                let (workspace, tab) = self
                    .tab(|tab| tab.sequence == number)
                    .await?
                    .with_context(|| format!("there is no Replay tab {number}"))?;
                let label = replay_tab_label(&tab, &workspace.replay.tabs);
                let going = outgoing(&tab)?;
                read_at(sign_ins::place(&going.request, going.target.as_ref()));
                let request = going.request;
                let read = format!("Read Replay tab “{label}”");
                self.step(&read, None, Some(&tab.id)).await;
                let mut text = String::new();
                if let Some(to) = going.target {
                    text += &format!("Target: {}://{}:{}", to.scheme, to.host, to.port);
                    text += ", whatever the Host header says.\n\n";
                }
                text += &self
                    .request_text(&request, from_request.unwrap_or(0))
                    .await?;
                if let Some(record) = &tab.response_record {
                    text += &format!("\n\nLast sent as {}.", self.number(record).await);
                }
                return Ok((text, None));
            }
            _ => bail!("give `request` or `tab`"),
        };
        if let Some(number) = read.compared_to {
            let before = self.record(number).await?;
            return Ok((self.compared(&before, &record).await?, None));
        }
        read_at(sign_ins::place_of(&record));
        if let Some(name) = &read.source {
            let text = self.source_text(&record, name, from_response.unwrap_or(0));
            return Ok((text.await?, None));
        }
        let record = as_text(record);
        let number = record.sequence;
        let request = record.editable_request();
        self.step(
            &format!("Read {} {}", request.method, request.path),
            Some(record.id),
            None,
        )
        .await;
        let whole = self.request_text(&request, 0).await?;
        let response = self.response_text(&record, 0).await?;
        let whole_response = from_request.is_none() && from_response.unwrap_or(0) == 0;
        let picture = record.response.as_ref().filter(|_| whole_response);
        let picture = picture.and_then(picture_block);
        let text = match (from_request, from_response) {
            (None, None) => format!(
                "#{number} {}://{}, {}, {} ms\n{}\nRequest\n{whole}\n\n{response}",
                record.scheme,
                record.host,
                record.started_at.format("%Y-%m-%d %H:%M:%S UTC"),
                record.duration_ms,
                self.done_text(&record).await?,
            ),
            (Some(from), _) => format!(
                "#{number} request body\n\n{}",
                self.body_text(
                    &request.path,
                    &request.body,
                    &request.body_encoding,
                    request.preview_truncated,
                    from,
                    "request_body_from"
                )
                .await?
            ),
            (None, Some(from)) => {
                let response = record.response.as_ref().context("there is no response")?;
                format!(
                    "#{number} response body\n\n{}",
                    self.body_text(
                        "",
                        &response.body_preview,
                        &response.body_encoding,
                        response.preview_truncated,
                        from,
                        "response_body_from"
                    )
                    .await?
                )
            }
        };
        Ok((text, picture))
    }

    /// A header as the agent sees it. What is left out is kept out of the rest
    /// from then on.
    fn header_text(&self, header: &HeaderRecord) -> String {
        let shown = mask(&header.name, &header.value, &|value| self.stand_in(value));
        format!("{}: {shown}\n", header.name)
    }

    async fn request_text(&self, request: &EditableRequest, from: usize) -> Result<String> {
        let mut text = format!("{} {} HTTP/1.1\n", request.method, request.path);
        for header in &request.headers {
            text += &self.header_text(header);
        }
        let body = self
            .body_text(
                &request.path,
                &request.body,
                &request.body_encoding,
                request.preview_truncated,
                from,
                "request_body_from",
            )
            .await?;
        Ok(format!("{text}\n{body}"))
    }

    /// What Sniper did to a request and its answer. Without it a row reads as
    /// what the client sent and the site answered.
    async fn done_text(&self, record: &TransactionRecord) -> Result<String> {
        let mut text = String::new();
        if !record.notes.is_empty() {
            let notes: Vec<_> = record.notes.iter().map(|note| header_line(note)).collect();
            text += &format!("Sniper's notes: {}\n", cut(&notes.join(" / "), 1_000));
        }
        if sniper::scanner::response_is_snipers_own(record) {
            text += "Sniper wrote this response itself, not the site.\n";
        }
        let request = (record.original_request.as_ref(), Some(&record.request));
        let response = (record.original_response.as_ref(), record.response.as_ref());
        let had_path = record.original_path.as_ref().unwrap_or(&record.path);
        for (side, (was, is)) in [("request", request), ("response", response)] {
            let (Some(was), Some(is)) = (was, is) else {
                continue;
            };
            let head = |line: String, message: &sniper::model::MessageRecord| {
                // Beside what is shown of it, by which nothing is compared.
                let headers = message.headers.iter().map(|header| {
                    let line = format!("{}: {}", header.name, header.value.trim());
                    (line, self.header_text(header))
                });
                let line = (line.clone(), line + "\n");
                [line].into_iter().chain(headers).collect::<Vec<_>>()
            };
            let is_in =
                |lines: &[(String, String)], line: &str| lines.iter().any(|it| it.0 == line);
            let line = |method: &str, path: &str| format!("{method} {path} HTTP/1.1");
            let status = |status: Option<u16>| format!("Response {}", status.unwrap_or_default());
            let (had, has) = match side {
                "request" => (
                    line(
                        record.original_method.as_ref().unwrap_or(&record.method),
                        had_path,
                    ),
                    line(&record.method, &record.path),
                ),
                _ => (
                    status(record.original_status.or(record.status)),
                    status(record.status),
                ),
            };
            let (had, has) = (head(had, was), head(has, is));
            text += &format!("Sniper changed this {side}. What it was (-) and is now (+):\n");
            for (_, shown) in had.iter().filter(|it| !is_in(&has, &it.0)) {
                text += &format!("- {shown}");
            }
            for (_, shown) in has.iter().filter(|it| !is_in(&had, &it.0)) {
                text += &format!("+ {shown}");
            }
            if was.body_preview == is.body_preview && was.body_encoding == is.body_encoding {
                continue;
            }
            let addresses = match side {
                "request" => [&**had_path, &*record.path],
                _ => ["", ""],
            };
            let binary = |message: &sniper::model::MessageRecord| {
                message.body_encoding == BodyEncoding::Base64
            };
            let part = match was.body_preview.is_empty() || binary(was) || binary(is) {
                true => {
                    let (body, is_cut) = (&was.body_preview, was.preview_truncated);
                    self.body_text(addresses[0], body, &was.body_encoding, is_cut, 0, "")
                        .await?
                }
                // Before they are cut: a value can lie across the end.
                false => {
                    let was = marked(&was.body_preview, was.preview_truncated);
                    let is = marked(&is.body_preview, is.preview_truncated);
                    let was = self.hide_beside(&was, addresses[0]).await?;
                    let is = self.hide_beside(&is, addresses[1]).await?;
                    match [unnumbered(&was), unnumbered(&is)] {
                        [was, is] if was == is => "(something that is hidden)".to_string(),
                        [was, is] => part_that_differs(&was, &is),
                    }
                }
            };
            text += &format!("Where the body differs, it was:\n{part}\n");
        }
        Ok(text)
    }

    async fn response_text(&self, record: &TransactionRecord, from: usize) -> Result<String> {
        let Some(response) = &record.response else {
            return Ok("No response.".to_string());
        };
        let status = record.status.unwrap_or_default();
        let mut text = format!("Response {status}\n");
        for header in &response.headers {
            text += &self.header_text(header);
        }
        let map = source_maps::of(response).filter(|map| from == 0 && !map.files.is_empty());
        if let Some(map) = &map {
            text += &format!("\nSource map: {}. ", files_text(map));
            text += "request_read with `source` \"\" lists them.\n";
        }
        // The rest of one is of no use, and can be 60 MB.
        if map.is_some() && source_maps::is_map(response) {
            return Ok(text);
        }
        let body = self
            .body_text(
                "",
                &response.body_preview,
                &response.body_encoding,
                response.preview_truncated,
                from,
                "response_body_from",
            )
            .await?;
        text += &format!("\n{body}");
        if response.preview_truncated {
            text += "\n[Sniper has no more of this body.]";
        }
        // A gRPC call says how it went after the body.
        if !record.response_trailers.is_empty() {
            text += "\n\n";
        }
        for trailer in &record.response_trailers {
            text += &self.header_text(trailer);
        }
        Ok(text)
    }

    /// The files of the source map that a response has, or the text of one.
    async fn source_text(
        &self,
        record: &TransactionRecord,
        name: &str,
        from: usize,
    ) -> Result<String> {
        let map = record.response.as_ref().and_then(source_maps::of);
        let map = map.context("this response has no source map")?;
        let of = format!("#{} {}", record.sequence, cut(&record.path, 300));
        if let Some(file) = map.files.iter().find(|file| file.name == name) {
            self.step(&format!("Read {}", cut(name, 300)), Some(record.id), None)
                .await;
            let (utf8, field) = (BodyEncoding::Utf8, "response_body_from");
            let text = file.text.as_deref().unwrap_or_default();
            let text = self.body_text("", text, &utf8, false, from, field).await?;
            return Ok(format!("{name}, in the source map of {of}\n\n{text}"));
        }
        let read = format!("Read the files of {}", cut(&record.path, 300));
        self.step(&read, Some(record.id), None).await;
        let listed = map
            .files
            .iter()
            .filter(|it| !name.is_empty() || !it.library);
        let listed = listed.map(|file| format!("{} ({})\n", file.name, file.size));
        // Looked through as the agent sees them, like all that it searches.
        let listed = self.hide(&listed.collect::<String>()).await?;
        let part = name.to_lowercase();
        let listed = listed
            .lines()
            .filter(|it| it.to_lowercase().contains(&part));
        let listed: Vec<_> = listed.collect();
        let mut text = format!("Source map of {of}: {}.\n", files_text(&map));
        text += &match listed.len() {
            0 if !name.is_empty() => format!("No file has “{name}” in its name.\n"),
            count if count > FILES => {
                format!("{FILES} of {count} are here: more of a name in `source` gives the rest.\n")
            }
            _ => String::new(),
        };
        let shown = &listed[..listed.len().min(FILES)];
        Ok(format!("{text}\nName (bytes)\n{}", shown.join("\n")))
    }

    /// One part of a body, which says how to read on. `address` is that of a request.
    async fn body_text(
        &self,
        address: &str,
        body: &str,
        encoding: &BodyEncoding,
        is_cut: bool,
        from: usize,
        field: &str,
    ) -> Result<String> {
        if body.is_empty() {
            return Ok("(no body)".to_string());
        }
        if matches!(encoding, BodyEncoding::Base64) {
            let data = STANDARD.decode(body).unwrap_or_default();
            // Who reads on in one wants its bytes.
            if let Some(text) = picture_text(&data).filter(|_| from == 0) {
                return Ok(text);
            }
            let (total, end) = (data.len(), from.saturating_add(BYTES_PART));
            let mut shown = self.bytes_text(&[data], from).await?.remove(0);
            if end < total && !field.is_empty() {
                shown += &format!("\n[`{field}`: {end} goes on.]");
            }
            return Ok(shown);
        }
        // Before it is cut: a value can lie across two parts.
        let body = self.hide_beside(&marked(body, is_cut), address).await?;
        let total = body.chars().count();
        if from >= total {
            return Ok(format!("(It ends at character {total}.)"));
        }
        let part: String = body.chars().skip(from).take(BODY_PART).collect();
        let end = from + part.chars().count();
        if end >= total {
            return Ok(part);
        }
        Ok(format!(
            "{part}\n[Characters {from} to {end} of {total} characters. `{field}`: {end} goes on.]"
        ))
    }

    /// Binary data as hex with the text beside it, one part of each from
    /// `from` on. Hex would show what signs in, so that is looked for first,
    /// and a part that has some, or is near some, is given as text at most.
    async fn bytes_text(&self, all: &[Vec<u8>], from: usize) -> Result<Vec<String>> {
        // A value longer than this on either side is told by the cut.
        const AROUND: usize = 8 * 1024;
        const ROW: usize = 16;
        // No byte reads as this.
        const END: &str = "\n\u{e000}\n";
        let (mut room, mut parts) = (BYTES_ANSWER, Vec::new());
        let (mut text, mut masked) = (String::new(), String::new());
        for data in all {
            let start = from.min(data.len());
            let part = start..data.len().min(start + BYTES_PART.min(room));
            room = room.saturating_sub(part.len().next_multiple_of(ROW));
            let first = from_its_key(data, part.start.saturating_sub(AROUND));
            let around = &data[first..data.len().min(part.end + AROUND)];
            // A text of two bytes a character has a zero in each.
            let narrow: Vec<u8> = around.iter().copied().filter(|byte| *byte != 0).collect();
            for bytes in [around, &narrow] {
                let bytes = bytes.iter().map(|byte| match byte {
                    b'\t' | b'\r' | b' '..=b'~' => char::from(*byte),
                    // Ends a value, which a letter of another script does not.
                    _ => '\n',
                });
                let bytes: String = bytes.collect();
                // A name at the beginning of the data stands at none.
                let cut = String::from_iter((first > 0).then_some(CUT));
                text += &format!("{cut}{bytes}{CUT}{END}");
                masked += &format!("{cut}{}{CUT}{END}", self.raw_text(&bytes, true));
            }
            // The cut before it is a character too.
            parts.push((part.clone(), part.start - first + usize::from(first > 0)));
        }
        let hidden = self.hide(&masked).await?;
        let (was, is): (Vec<_>, Vec<_>) = (text.split(END).collect(), hidden.split(END).collect());
        let printed = |letter: char| match letter {
            ' '..='~' => letter,
            _ => '.',
        };
        let shown = all.iter().zip(parts).enumerate().map(|(at, (data, part))| {
            let (at, (part, skipped)) = (at * 2, part);
            let mut shown = format!("(binary, {} bytes", data.len());
            if part.is_empty() {
                return shown + ")";
            }
            if part.len() < data.len() {
                shown += &format!("; {} to {} here", part.start, part.end);
            }
            if was.len() == is.len() && was[at..at + 2] == is[at..at + 2] {
                shown += ")";
                for (row, bytes) in data[part.clone()].chunks(ROW).enumerate() {
                    let hex: String = bytes.iter().map(|byte| format!("{byte:02x} ")).collect();
                    let text: String = bytes.iter().map(|it| printed(char::from(*it))).collect();
                    let place = part.start + row * ROW;
                    shown += &format!("\n{place:04x}  {hex:<48} {text}");
                }
                return shown;
            }
            shown += "; something in it is hidden)";
            // With zeros in it, what is hidden can stand between them.
            if was.len() == is.len() && was[at] == was[at + 1] {
                let text = is[at].chars().skip(skipped).take(part.len());
                shown += "\n";
                shown.extend(text.map(printed));
            }
            shown
        });
        Ok(shown.collect())
    }

    /// Also says how many bodies the map has yet to read.
    async fn map(&self, origin: Option<String>) -> Result<(ServiceMap, usize)> {
        let mut query = vec![("all_rows".to_string(), "true".to_string())];
        query.extend(origin.map(|origin| ("origin".to_string(), origin)));
        let path = format!("/api/target/service-map?{}", encode_query(query));
        let path = session_query_path(&path, Some(self.session));
        read_service_map_to_its_end(&self.api, &self.api.long_client, &path, None).await
    }

    async fn service_map(&self, read: ServiceMapRead) -> Result<String> {
        let (map, waiting) = match &read.origin {
            None => self.map(None).await?,
            Some(asked) => {
                // The server takes an origin in one spelling, with no default
                // port.
                let map = match sniper::service_map::canonical_origin(asked.trim()) {
                    Some(origin) => Some(self.map(Some(origin)).await?),
                    None => None,
                };
                match map.filter(|(map, _)| !map.origins.is_empty()) {
                    Some(map) => map,
                    None => bail!(no_origin_text(asked, self.map(None).await?.0.origins)),
                }
            }
        };
        let runtime: RuntimeSettingsSnapshot = self
            .get(&session_query_path("/api/runtime", Some(self.session)))
            .await?;
        let path = "/api/target/service-map/not-called";
        let mut named: NotCalledList = self
            .get(&session_query_path(path, Some(self.session)))
            .await?;
        let whole = read.origin.is_some();
        if whole {
            let read = |origin: &str| map.origins.iter().any(|it| it.origin == origin);
            named.endpoints.retain(|it| read(&it.origin));
            let origin = |url: &str| sniper::service_map::canonical_origin(url);
            for all in [&mut named.scripts, &mut named.maps] {
                all.retain(|it| origin(&it.url).is_some_and(|it| read(&it)));
            }
        }
        self.step("Read the service map", None, None).await;
        let named = not_called_text(&named, whole) + &not_loaded_text(&named);
        // First, as a long answer is cut at its end.
        let missing = match waiting {
            0 => String::new(),
            _ => format!("Bodies that are not read yet: {waiting}. Products and their versions can be missing; read the map again for the rest.\n"),
        };
        Ok(missing + &map_text(&map, &runtime, whole) + &named)
    }

    async fn findings_read(&self, read: FindingsRead) -> Result<String> {
        let path = session_query_path("/api/findings", Some(self.session));
        let mut findings: Vec<FindingSummary> = self.get(&path).await?;
        let Some(id) = read.id else {
            self.step("Read Findings", None, None).await;
            if findings.is_empty() {
                return Ok("Nothing in Findings.".to_string());
            }
            findings.sort_by(|a, b| b.severity.cmp(&a.severity));
            let mut text: String = findings.iter().take(200).map(finding_text).collect();
            if findings.len() > 200 {
                text += &format!("And {} more.\n", findings.len() - 200);
            }
            return Ok(text);
        };
        let finding = finding_of(&findings, &id)?;
        let path = format!("/api/findings/{}", finding.id);
        let ReadFinding {
            finding,
            note,
            original,
        } = self
            .get(&session_query_path(&path, Some(self.session)))
            .await?;
        self.step(
            &format!("Read the finding “{}”", finding.title),
            Some(finding.record_id),
            None,
        )
        .await;
        let record = self.by_id(finding.record_id).await;
        let request = match &record {
            Ok(record) => format!("request #{}", record.sequence),
            Err(_) => "its request is no longer in HTTP".to_string(),
        };
        let returned = finding.title.strip_suffix(" comes back unescaped");
        let kind = finding.kind_of_text();
        // The check of a cookie's flags quotes its whole header.
        let evidence = match finding.rule_id.is_empty() && finding.category == "cookie" {
            true => mask("set-cookie", &finding.evidence, &|value| {
                self.stand_in(value)
            }),
            // What came back is a value, and its name is in the title alone.
            _ if returned.is_some_and(|name| tells(name, &finding.evidence, true)) => {
                let count = finding.evidence.chars().count();
                format!("({count} characters of the page. Read the response to see it.)")
            }
            _ if kind.is_some() => format!(
                "({}. Read the response to see it.)",
                kind.unwrap_or_default()
            ),
            false => actions::shown_evidence(
                !finding.rule_id.is_empty(),
                finding
                    .location
                    .as_ref()
                    .is_some_and(|location| location.section == "header"),
                &finding.evidence,
            ),
        };
        let mut check = String::new();
        let steps = finding.steps.as_ref();
        if let Some(it) = steps {
            check = format!(
                "\nIt needs {} requests of the sequence “{}”, one after the other.",
                it.before.len() + 1,
                it.sequence
            );
        }
        let last = finding.check.as_ref().map(|it| &it.last);
        let last = last.or(steps.filter(|it| !it.shows.is_empty()).map(|it| &it.last));
        if let Some(last) = last {
            check += &match last {
                Some(last) => format!("\n{}.", last.says),
                None => "\nNot checked.".to_string(),
            };
            let changes_nothing =
                |method: &str| Method::from_bytes(method.as_bytes()).is_ok_and(|it| it.is_safe());
            check += &match &record {
                Ok(record) if changes_nothing(&record.method) => format!(
                    " action findings.retest with id {} sends it again.",
                    finding.id
                ),
                Ok(_) => " Only the person sends it again.".to_string(),
                Err(_) => String::new(),
            };
        }
        let also_at = match finding.also_at.is_empty() {
            true => String::new(),
            false => format!("\nAlso at: {}", finding.also_at.join(", ")),
        };
        let was = original.and_then(|it| it.severity).map(|it| json!(it));
        let was = was
            .as_ref()
            .and_then(Value::as_str)
            .map_or_else(String::new, |was| {
                format!("\nIts severity was {was} at first.")
            });
        let note = match note.is_empty() {
            true => note,
            false => format!("\n\nNote: {note}"),
        };
        Ok(format!(
            "{}{request}{also_at}{was}{check}\n\n{}{note}\n\nEvidence:\n{evidence}",
            finding_text(&finding.summary()),
            finding.detail,
        ))
    }

    async fn finding_add(&self, add: FindingAdd) -> Result<String> {
        let record = self.record(add.request).await?;
        let control = match add.control {
            Some(number) => Some(self.record(number).await?.id),
            None => None,
        };
        if json!(add.shows).to_string().contains(HIDDEN) {
            bail!("Leave out of `shows` what is hidden from you.");
        }
        let shows = add.shows.is_some();
        let finding = json!({
            "session_id": self.session,
            "record_id": record.id,
            "title": add.title,
            "severity": add.severity,
            "detail": add.detail,
            "evidence": add.evidence,
            "control_id": control,
            "shows": add.shows,
        });
        let request = self.api.client.post(self.api.url("/api/findings"));
        let added: Value = self.told(request.json(&finding)).await?;
        self.step(
            &format!("Added the finding “{}”", add.title),
            Some(record.id),
            None,
        )
        .await;
        let mut told = "It is in Findings now.".to_string();
        if shows {
            let id = added["id"].as_str().unwrap_or_default();
            let path = format!("/api/findings/{id}/retest");
            let path = session_query_path(&path, Some(self.session));
            // It waits for the person, and then for four answers.
            let _alone = self.sending.lock().await;
            let request = self.api.long_client.post(self.api.url(&path));
            told += &match self.told::<Checked>(request).await {
                Ok(checked) => format!(" {}.", checked.says),
                Err(why) => format!(" It was not checked: {why}"),
            };
        }
        Ok(told)
    }

    async fn browser_read(&self, read: BrowserRead) -> Result<String> {
        let fields = [("from", read.from), ("tab", read.tab)];
        let given = fields
            .iter()
            .filter_map(|(name, given)| given.map(|given| (name.to_string(), given.to_string())));
        let mut query: Vec<_> = given.collect();
        query.push(("session_id".to_string(), self.session.to_string()));
        let path = format!("/api/browser/page?{}", encode_query(query));
        let page: BrowserPage = self
            .told(self.api.long_client.get(self.api.url(&path)))
            .await?;
        let whose = drive::origin(&page.url);
        let step = format!(
            "Read the page of {}",
            whose.as_deref().unwrap_or("the browser")
        );
        self.step(&step, None, None).await;
        Ok(page_text(&page, 0))
    }

    async fn browser_do(&self, wanted: BrowserDo) -> Result<String> {
        if wanted.steps.to_string().contains(HIDDEN) {
            bail!("The agent does not know this value. The person can type it.");
        }
        let steps = wanted.steps.as_array().map(Vec::len).unwrap_or_default();
        let request = self
            .api
            .long_client
            .post(self.api.url("/api/browser/page"))
            .json(&json!({ "session_id": self.session, "steps": wanted.steps }));
        // The server writes the step in the panel: it knows what was done.
        Ok(page_text(&self.told(request).await?, steps))
    }

    /// An answer of the server, or its own words on why there is none.
    async fn told<T: DeserializeOwned>(&self, request: reqwest::RequestBuilder) -> Result<T> {
        let text = self.told_text(request).await?;
        serde_json::from_str(&text).context("Sniper's answer cannot be read")
    }

    async fn told_text(&self, request: reqwest::RequestBuilder) -> Result<String> {
        let response = request.send().await.context("Sniper did not answer")?;
        let done = response.status().is_success();
        let text = response.text().await.context("Sniper did not answer")?;
        if !done {
            bail!(text);
        }
        Ok(text)
    }

    /// The panel shows the file itself, so no step says it.
    async fn file_write(&self, write: FileWrite) -> Result<String> {
        let path = self.api.url("/api/agent/file");
        let request = self.api.long_client.post(path).json(&write);
        let file: File = self.told(request).await?;
        Ok(format!(
            "Made {} ({} lines, {} bytes). The person has it in the conversation, and can save it.",
            file.name, file.lines, file.size
        ))
    }

    /// A part of a file, which says how to read on.
    async fn file_read(&self, read: FileRead) -> Result<String> {
        let name = &read.file;
        let request = self.api.long_client.get(self.api.url("/api/agent/file"));
        let request = request.query(&[("session_id", &self.session.to_string()), ("file", name)]);
        let (whole, mut text, mut end) = (self.told_text(request).await?, String::new(), 0);
        for at in in_headers(&whole) {
            text += &whole[end..at.start];
            text += &self.stand_in(&whole[at.clone()]);
            end = at.end;
        }
        // Before it is cut: a value can lie across two parts.
        let text = self.hide(&(text + &whole[end..])).await?;
        self.step(&format!("Read {name}"), None, None).await;
        let lines: Vec<_> = text.lines().collect();
        let total = lines.len();
        if total == 0 {
            return Ok(format!("{name} is empty."));
        }
        let first = read.from_line.unwrap_or(1).max(1);
        if first > total {
            bail!("{name} has {total} lines");
        }
        let (mut part, mut room) = (String::new(), BODY_PART);
        let mut last = first;
        let mut skipped = read.from_character.unwrap_or(0);
        let mut goes_on = String::new();
        let most = read.lines.unwrap_or(total).max(1);
        for (line, number) in lines[first - 1..].iter().zip(first..).take(most) {
            let from = std::mem::take(&mut skipped);
            let length = line.chars().skip(from).count();
            if length > room && part.is_empty() {
                part.extend(line.chars().skip(from).take(room));
                let end = from + room;
                goes_on = format!(" `from_line`: {number}, `from_character`: {end} goes on.");
                break;
            }
            if length > room {
                break;
            }
            part.extend(line.chars().skip(from).chain(['\n']));
            room = room.saturating_sub(length + 1);
            last = number;
        }
        if goes_on.is_empty() && last < total {
            goes_on = format!(" `from_line`: {} goes on.", last + 1);
        }
        Ok(format!(
            "{name}, {total} lines\n\n{}\n[Lines {first} to {last} of {total}.{goes_on}]",
            part.strip_suffix('\n').unwrap_or(&part)
        ))
    }

    /// The first Replay tab that is meant, with the workspace it is in.
    async fn tab(
        &self,
        meant: impl Fn(&ReplayTabState) -> bool,
    ) -> Result<Option<(WorkspaceStateSnapshot, ReplayTabState)>> {
        let workspace = load_workspace_state(&self.api, Some(self.session)).await?;
        let tab = workspace.replay.tabs.iter().find(|tab| meant(tab)).cloned();
        Ok(tab.map(|tab| (workspace, tab)))
    }

    /// A tab of the agent, as it is now.
    async fn own_tab(&self, number: usize) -> Result<(WorkspaceStateSnapshot, ReplayTabState)> {
        if let Some(id) = self.own(number) {
            let tab = self.tab(|tab| tab.id == id).await?;
            return tab.with_context(|| format!("the person closed tab {number}"));
        }
        // The run before opened it, and the person stopped that one.
        let me = env::var("SNIPER_ACTOR").ok();
        let is_own = |tab: &ReplayTabState| {
            tab.sequence == number && tab.opened_by.is_some() && tab.opened_by == me
        };
        let found = self.tab(is_own).await?.with_context(|| {
            format!("you did not open tab {number}: `from_tab` in replay_open makes a copy of it")
        })?;
        let id = found.1.id.clone();
        self.opened.lock().unwrap().insert(number, id);
        Ok(found)
    }

    fn own(&self, number: usize) -> Option<String> {
        self.opened.lock().unwrap().get(&number).cloned()
    }

    async fn change_workspace<T>(
        &self,
        change: impl Fn(&mut WorkspaceStateSnapshot) -> Result<T>,
    ) -> Result<T> {
        change_workspace(&self.api, Some(self.session), change).await
    }

    async fn replay_open(&self, open: ReplayOpen) -> Result<String> {
        let sources = [
            open.from.is_some(),
            open.from_tab.is_some(),
            open.tab.is_some(),
        ];
        if sources.iter().filter(|given| **given).count() > 1 {
            bail!("give one of `from`, `from_tab` and `tab`");
        }
        let _still = match open.tab {
            Some(_) => Some(self.sending.lock().await),
            None => None,
        };

        let mut tab = ReplayTabState::default();
        // What an own tab held when it was read.
        let mut held = String::new();
        // Where a tab of an agent went, which can have typed what is in it.
        let mut went_to = None;
        let (mut request, version) = if let Some(number) = open.from {
            let record = self.record(number).await?;
            tab.source_transaction_id = Some(record.id);
            (record.editable_request(), record.http_version)
        } else if let Some(number) = open.tab.or(open.from_tab) {
            let source = if open.tab.is_some() {
                self.own_tab(number).await?.1
            } else {
                self.tab(|tab| tab.sequence == number)
                    .await?
                    .with_context(|| format!("there is no Replay tab {number}"))?
                    .1
            };
            let going = outgoing(&source)?;
            if source.opened_by.is_some() {
                went_to = Some(sign_ins::place(&going.request, going.target.as_ref()));
            }
            held = source.request_text;
            tab.source_transaction_id = source.source_transaction_id;
            tab.target_scheme = source.target_scheme;
            tab.target_host = source.target_host;
            tab.target_port = source.target_port;
            (going.request, going.http_version)
        } else {
            let nothing = EditableRequest {
                scheme: "https".to_string(),
                host: String::new(),
                method: "GET".to_string(),
                path: "/".to_string(),
                headers: Vec::new(),
                body: String::new(),
                body_encoding: BodyEncoding::Utf8,
                preview_truncated: false,
            };
            (nothing, None)
        };
        let sign_in = match &open.sign_in_from {
            Some(SignInFrom::Request(number)) => {
                let record = self.record(*number).await?;
                Some(sign_ins::of(&record.request.headers))
            }
            Some(SignInFrom::Name(name)) => {
                Some(self.saved_sign_in(name, &request, &tab, &open).await?)
            }
            None => None,
        };
        change(&mut request, &open, sign_in.as_deref(), &self.secrets)?;
        if request.host.is_empty() {
            bail!("give an absolute `url`, or a request to start from");
        }
        tab.request_text = build_editable_raw_request_with_version(&request, version.as_deref());
        // As the send will read it, so what does not parse is said now.
        let parsed = parse_editable_raw_request_with_version(&tab.request_text, Some(&request))?;
        aim(&mut tab, &open, &request)?;
        tab.http_version_mode = parsed.http_version.unwrap_or_default();
        tab.base_request = Some(request.clone());
        tab.custom_label = open
            .label
            .as_deref()
            .map(normalize_replay_tab_label)
            .unwrap_or_default();
        let going = outgoing(&tab)?;
        let place = sign_ins::place(&going.request, going.target.as_ref());
        for texts in open.headers.values().flatten() {
            for text in texts.each() {
                let to = place.as_deref().unwrap_or_default();
                self.secrets.lock().unwrap().stay_at(to, text)?;
            }
        }
        // Not of the text: the name of a header can have another one in it.
        let mut came_with = request.headers;
        let is_named = |header: &HeaderRecord, name: &String| {
            header.name.trim().eq_ignore_ascii_case(name.trim())
        };
        came_with.retain(|header| !open.headers.keys().any(|name| is_named(header, name)));
        if let Some(went_to) = went_to.filter(|_| sign_in.is_none()) {
            if went_to != place && sign_ins::have_a_short_one(&came_with) {
                bail!(
                    "This tab signs in with a value under 16 characters, which does not go to \
                     another host with it. Start `from` a captured request, or write the header."
                );
            }
            came_with.clear();
        }
        // Whatever it was made of: the person can send it, and is not asked.
        let going = json!({
            "request": going.request, "target": going.target, "came_with": came_with,
        });
        self.api.post_status("/api/agent/open", &going).await?;

        let own = open.tab.and_then(|number| self.own(number));
        tab.id = own.clone().unwrap_or_else(|| Uuid::new_v4().to_string());
        let (number, label) = self
            .change_workspace(|workspace| {
                let mut tab = tab.clone();
                let replay = &mut workspace.replay;
                if own.is_some() {
                    let current = find_replay_tab_mut(replay, &tab.id)?;
                    if current.request_text != held {
                        bail!("the person changed this tab just now: read it again");
                    }
                    current.request_text = tab.request_text;
                    current.base_request = tab.base_request;
                    current.http_version_mode = tab.http_version_mode;
                    current.target_scheme = tab.target_scheme;
                    current.target_host = tab.target_host;
                    current.target_port = tab.target_port;
                    current.response_record = None;
                    current.notice.clear();
                    if !tab.custom_label.is_empty() {
                        current.custom_label = tab.custom_label;
                    }
                    let named = current.clone();
                    let label = replay_tab_label(&named, &replay.tabs);
                    return Ok((named.sequence, label));
                }
                tab.sequence = next_replay_tab_sequence(replay)?;
                let named = (tab.sequence, replay_tab_label(&tab, &replay.tabs));
                // The person stays on the tab they are on.
                replay.active_tab_id.get_or_insert_with(|| tab.id.clone());
                push_replay_tab(replay, tab)?;
                Ok(named)
            })
            .await?;
        self.opened.lock().unwrap().insert(number, tab.id.clone());
        let done = if own.is_some() { "Changed" } else { "Opened" };
        self.step(&format!("{done} Replay tab “{label}”"), None, Some(&tab.id))
            .await;
        read_at(place);
        Ok(format!(
            "{done} tab {number}. Nothing is sent yet. It goes to {}://{}:{}.\n\n{}",
            tab.target_scheme,
            tab.target_host,
            tab.target_port,
            self.request_text(&parsed.request, 0).await?
        ))
    }

    /// The headers of a saved sign-in. The server gives them for the place the
    /// request will go to, and for no other.
    async fn saved_sign_in(
        &self,
        name: &str,
        request: &EditableRequest,
        tab: &ReplayTabState,
        open: &ReplayOpen,
    ) -> Result<Vec<HeaderRecord>> {
        #[derive(Deserialize)]
        struct Put {
            request: EditableRequest,
        }
        let (mut request, mut tab) = (request.clone(), tab.clone());
        let only_url = ReplayOpen {
            url: open.url.clone(),
            ..Default::default()
        };
        change(&mut request, &only_url, None, &self.secrets)?;
        aim(&mut tab, open, &request)?;
        request.headers.clear();
        request.body.clear();
        let target = replay_send_target_for_tab(&tab, &request)?;
        let asked = json!({ "name": name, "request": request, "target": target });
        let put: Put = self.api.post_json("/api/sign-ins/put", &asked).await?;
        Ok(put.request.headers)
    }

    async fn replay_send(&self, send: ReplaySend) -> Result<String> {
        self.own_tab(send.tab).await?;
        let _alone = self.sending.lock().await;
        let (_, tab) = self.own_tab(send.tab).await?;
        let asked = tab.request_text.clone();
        let grant = self.ask(&tab.id, outgoing(&tab)?).await?;

        // What goes out is the tab as it is once the person has pressed Send:
        // they may have edited it while it waited.
        // The rule of `send_out_of_workspace`, whose future is no `Send`.
        let (mut tries, mut tried) = (1, None);
        let (tab, going, sent) = loop {
            let (workspace, tab) = self.own_tab(send.tab).await?;
            let going = outgoing(&tab)?;
            let payload = ReplaySendPayload {
                session_id: Some(self.session),
                expected_active_session_id: None,
                expected_workspace_revision: Some(workspace.revision),
                request: going.request.clone(),
                target: going.target.clone(),
                source_transaction_id: tab.source_transaction_id,
                http_version: going.http_version.clone(),
                unspaced: going.unspaced.clone(),
            };
            let revision = payload.expected_workspace_revision;
            let is_another = |tried| {
                let tried = ReplaySendPayload {
                    expected_workspace_revision: revision,
                    ..tried
                };
                tried != payload
            };
            if tried.is_some_and(is_another) {
                bail!("the person changed this tab just now, so nothing was sent: send it again");
            }
            match self.api.send_replay(&payload, Some(&grant)).await {
                Err(error) if tries < WORKSPACE_TRIES && is_workspace_conflict(&error) => {
                    (tries, tried) = (tries + 1, Some(payload));
                    pause_after_conflict().await;
                }
                sent => break (tab, going, sent?),
            }
        };
        let (record, notice) = match sent {
            ReplaySendApiResult::Success(record) => (record, String::new()),
            ReplaySendApiResult::StoredError(body) => {
                (body.record.context(body.error.clone())?, body.error)
            }
        };
        // Closed meanwhile, or not saved: History has the response anyway.
        let _ = self
            .change_workspace(|workspace| {
                store_replay_result(
                    find_replay_tab_mut(&mut workspace.replay, &tab.id)?,
                    &tab,
                    going.request.clone(),
                    going.target.as_ref(),
                    record.clone(),
                    notice.clone(),
                );
                Ok(())
            })
            .await;
        let status = record.status.map(|status| status.to_string());
        self.step(
            &format!(
                "Sent {} {} {}",
                record.method,
                record.path,
                status.as_deref().unwrap_or("no response")
            ),
            Some(record.id),
            Some(&tab.id),
        )
        .await;
        let number = self.number(&record).await;
        let sent = format!("{number}: {} {}", record.method, record.path);
        if !notice.is_empty() {
            bail!("{sent}\n{notice}");
        }
        read_at(sign_ins::place_of(&record));
        let mut answer = format!("{sent}\n\n");
        if tab.request_text != asked {
            answer += &format!(
                "The person changed it first. This was sent:\n{}\n\n",
                self.request_text(&going.request, 0).await?
            );
        }
        let record = as_text(record);
        answer += &format!("{}\n", self.done_text(&record).await?);
        Ok(answer + &self.response_text(&record, 0).await?)
    }

    /// Comes back with the permission to send, or with why there is none.
    async fn ask(&self, tab: &str, going: Outgoing) -> Result<String> {
        #[derive(Deserialize)]
        struct Granted {
            grant: String,
        }
        let request = self
            .api
            .long_client
            .post(self.api.url("/api/agent/ask"))
            .json(&json!({ "tab_id": tab, "request": going.request, "target": going.target }));
        Ok(self.told::<Granted>(request).await?.grant)
    }
}

/// What a tab sends.
struct Outgoing {
    request: EditableRequest,
    target: Option<RequestTargetOverride>,
    http_version: Option<String>,
    /// The headers that the tab has without a space after the colon.
    unspaced: Vec<usize>,
}

fn outgoing(tab: &ReplayTabState) -> Result<Outgoing> {
    ensure_http_replay_tab(tab, &tab.sequence.to_string())?;
    let (request, target, http_version) = replay_tab_request(tab)?;
    Ok(Outgoing {
        unspaced: request.unspaced_in(&tab.request_text),
        request,
        target,
        http_version,
    })
}

/// A response that is a picture as a part of a tool's answer. What is in it is
/// not hidden: only a text can be searched for what signs in.
fn picture_block(response: &MessageRecord) -> Option<Value> {
    let bytes = response.body_bytes();
    let kind = pictures::check(&bytes).ok()?;
    (!response.preview_truncated)
        .then(|| json!({ "type": "image", "mimeType": kind, "data": STANDARD.encode(&bytes) }))
}

/// A picture in words, with why it cannot be given as one.
fn picture_text(bytes: &[u8]) -> Option<String> {
    let kind = pictures::kind(bytes)?;
    let (width, height) = pictures::size(bytes)?;
    let refused = pictures::check(bytes).err();
    let why = refused.map(|why| format!(". {why}")).unwrap_or_default();
    let length = bytes.len();
    Some(format!(
        "({kind}, {width} × {height} pixels, {length} bytes{why})"
    ))
}

/// The value of a header as the agent sees it. A short password is told by the
/// name alone, and nothing finds it later where the name is not beside it.
fn mask(name: &str, value: &str, stand_in: &dyn Fn(&str) -> String) -> String {
    let shown = service_map_auth::mask(name, value, stand_in);
    match shown == value.trim() && tells(name, &shown, true) {
        true => stand_in(&shown),
        false => shown,
    }
}

fn cut(text: &str, longest: usize) -> String {
    match text.char_indices().nth(longest) {
        Some((end, _)) => format!("{}{CUT}", &text[..end]),
        None => text.to_string(),
    }
}

pub(super) fn page_rows(page: HistoryListResponse) -> Vec<TransactionSummary> {
    match page {
        HistoryListResponse::Items(items) | HistoryListResponse::Page { items, .. } => items,
    }
}

/// What a round in the browser came to, and the page it ended on.
fn page_text(page: &BrowserPage, steps: usize) -> String {
    let mut text = String::new();
    if let Some(why) = &page.failed {
        text += &format!("{} of {steps} steps are done. {why}\n", page.done);
    }
    for note in &page.notes {
        text += &format!("{note}\n");
    }
    if !page.url.is_empty() {
        text += &format!("{}\n{}\n", page.title, cut(&page.url, 2_000));
    }
    if page.tabs.len() > 1 {
        for tab in &page.tabs {
            let now = if tab.current { " (this one)" } else { "" };
            let title = cut(&tab.title, 100);
            let url = cut(&tab.url, 200);
            text += &format!("Tab {}{now}: {title} {url}\n", tab.number);
        }
    }
    text += &format!("\n{}", page.text);
    let more = page.total.saturating_sub(page.next);
    if more > 0 {
        let next = page.next;
        text += &format!("\n[{more} more characters: browser_read with from={next}]");
    }
    text
}

fn row_text(row: &TransactionSummary) -> String {
    let status = row.status.map(|status| status.to_string());
    let mime = row.content_type.as_deref().unwrap_or("-");
    // The preview is of the person's own note where there is one.
    let note = row.note_preview.as_ref().filter(|_| !row.has_user_note);
    format!(
        "#{} {} {}://{}{}{} {} {} {} B{}{}{}\n",
        row.sequence,
        row.method,
        row.scheme,
        row.host,
        cut(&row.path, 300),
        operation_text(&row.operation),
        status.as_deref().unwrap_or("no response"),
        mime.split(';').next().unwrap_or(mime),
        row.response_bytes,
        match row.has_match_replace {
            true => ", changed by Sniper",
            false => "",
        },
        match row.browser_request {
            true => ", sent by the browser itself",
            false => "",
        },
        note.map_or(String::new(), |note| format!(
            ", note: {}",
            cut(&header_line(note), 120)
        ))
    )
}

/// A record with each body that is text and no UTF-8, such as a page in EUC-KR,
/// as the window shows it.
fn as_text(mut record: TransactionRecord) -> TransactionRecord {
    for message in [
        Some(&mut record.request),
        record.response.as_mut(),
        record.original_request.as_mut(),
        record.original_response.as_mut(),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(text) = message.text().map(|text| text.into_owned()) {
            message.body_preview = text;
            message.body_encoding = BodyEncoding::Utf8;
        }
    }
    record
}

/// The part of a text that another one does not have, with some of what is
/// around it.
fn part_that_differs(was: &str, is: &str) -> String {
    const AROUND: usize = 200;
    const LONGEST: usize = 4_000;
    let (was, is): (Vec<_>, Vec<_>) = (was.chars().collect(), is.chars().collect());
    let same = was.iter().zip(&is).take_while(|(a, b)| a == b).count();
    let rest = was.len().min(is.len()) - same;
    let ends = was.iter().rev().zip(is.iter().rev()).take(rest);
    let ends = ends.take_while(|(a, b)| a == b).count();
    let from = same.saturating_sub(AROUND);
    let to = (was.len() - ends + AROUND).min(was.len());
    let to = to.min(from + LONGEST);
    let mark = |is_cut: bool| is_cut.then_some(CUT).map_or(String::new(), String::from);
    let part: String = was[from..to].iter().collect();
    format!("{}{part}{}", mark(from > 0), mark(to < was.len()))
}

/// A line with what signs in hidden, if it is a header. The value can be cut,
/// so it has no number.
fn header_line(line: &str) -> String {
    match line.split_once(':') {
        Some((name, value)) => {
            let shown = mask(name, value, &|_| format!("{HIDDEN}]"));
            // Not written anew: `192.0.2.10:443` in a note is no header.
            match shown == value.trim() {
                true => line.to_string(),
                false => format!("{name}: {shown}"),
            }
        }
        None => line.to_string(),
    }
}

/// Without the numbers of short hidden values, by which two texts that are the
/// same differ.
fn unnumbered(text: &str) -> String {
    static SHORT: LazyLock<regex::Regex> = LazyLock::new(|| {
        let shown = format!(r"({}): value 0\d+", regex::escape(HIDDEN));
        regex::Regex::new(&shown).expect("a valid pattern")
    });
    SHORT.replace_all(text, "$1").into_owned()
}

/// The words around a hit in headers, with what signs in hidden by the name of
/// its header: a short value is told by nothing else. The first line can have
/// lost its name, so it is left out, and all of them with a hit in it.
fn around_in_headers(place: &Value, around: usize) -> String {
    let text = place["context"].as_str().unwrap_or_default();
    let is_whole = place["offset"].as_u64().unwrap_or_default() <= around as u64;
    let from = match text.find('\n') {
        _ if is_whole => 0,
        Some(end) if end < around => end + 1,
        _ => return String::new(),
    };
    let lines = text[from..].lines().map(header_line);
    lines.collect::<Vec<_>>().join("\n")
}

/// A body with a mark where Sniper's copy of it ends too early, so that the
/// beginning of a value that lies across that end is hidden too.
fn marked(body: &str, is_cut: bool) -> String {
    let mut body = body.to_string();
    body.extend(is_cut.then_some(CUT));
    body
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn matches_text(found: &Value, limit: usize, around: usize) -> String {
    let hits = found["transactions"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let mut text = String::new();
    // They come in the order of capture, and the newest is worth the most.
    let mut last = None;
    let mut shown = 0;
    for hit in hits.iter().rev().take(limit) {
        // Room for how to go on: the end of a long answer is cut off.
        if text.len() > ANSWER * 3 / 4 {
            break;
        }
        (last, shown) = (Some(hit), shown + 1);
        text += &format!(
            "#{} {} {}{}\n",
            hit["sequence"],
            hit["method"].as_str().unwrap_or_default(),
            hit["host"].as_str().unwrap_or_default(),
            cut(hit["path"].as_str().unwrap_or_default(), 300)
        );
        let places = hit["matches"].as_array().map_or(&[][..], Vec::as_slice);
        for place in places.iter().take(3) {
            let side = place["side"].as_str().unwrap_or_default();
            let words = match side {
                "request-headers" | "response-headers" => around_in_headers(place, around),
                _ => place["context"].as_str().unwrap_or_default().to_string(),
            };
            text += &match one_line(&words).as_str() {
                "" => format!("  {side}\n"),
                words => format!("  {side}: {CUT}{words}{CUT}\n"),
            };
        }
        let in_body = |place: &&Value| {
            place["side"]
                .as_str()
                .is_some_and(|it| it.ends_with("body"))
        };
        let count = places.iter().filter(in_body).count();
        if count > 0 && places.len() > 3 {
            let number = &hit["sequence"];
            text += &format!("  {count} places in its bodies: `request`: {number} gives all.\n");
        }
    }
    let count = |name: &str| found[name].as_u64().unwrap_or_default();
    let partly = count("partly_searched") + count("unsearchable");
    if hits.is_empty() {
        text += match partly {
            0 => "No request has it.\n",
            _ => "Nothing that could be read has it.\n",
        };
    }
    if partly > 0 {
        let requests = if partly == 1 {
            "request was"
        } else {
            "requests were"
        };
        text += &format!(
            "{partly} {requests} searched in part only: a body is cut or cannot be read.\n"
        );
    }
    let stopped = !found["stopped_by"].is_null();
    if stopped {
        let (read, all) = (&found["records_scanned"], &found["records_considered"]);
        text += &format!("Searched {read} of {all} requests, the newest first.");
    } else if hits.len() > shown {
        text += &format!("{} requests have it.", hits.len());
    }
    if stopped || hits.len() > shown {
        text += " Narrow it with `host`, `method` or `mime`";
        if let Some(last) = last {
            text += &format!(", or go on with `before`: {}", last["sequence"]);
        }
        text += ".\n";
    }
    // Of what this agent may see: the search left out what is hidden from it.
    // One that stopped never came to the oldest.
    match hits.first().filter(|_| !stopped) {
        Some(first) => text + &format!("First: #{}\n", first["sequence"]),
        None => text,
    }
}

/// The one that an id means, or as much of it as `finding_text` shows.
fn finding_of<'a>(findings: &'a [FindingSummary], id: &str) -> Result<&'a FindingSummary> {
    let id = id.trim().to_ascii_lowercase();
    let is_it =
        |finding: &&FindingSummary| id.len() >= 8 && finding.id.to_string().starts_with(&id);
    findings
        .iter()
        .find(is_it)
        .with_context(|| format!("there is no finding {id}: findings_read lists them"))
}

fn finding_text(finding: &FindingSummary) -> String {
    let severity = serde_json::to_value(&finding.severity).unwrap_or_default();
    format!(
        "{} {} {} — {}{}\n",
        &finding.id.to_string()[..8],
        severity.as_str().unwrap_or_default(),
        finding.title,
        finding.host,
        cut(&finding.path, 200)
    )
}

/// That the Map has no such origin, with the ones it was perhaps meant to be.
fn no_origin_text(asked: &str, mut origins: Vec<ServiceOrigin>) -> String {
    let none = format!("There is no origin {asked} in this session.");
    if origins.is_empty() {
        return format!("{none} The Map is empty.");
    }
    let host = asked.rsplit("://").next().unwrap_or_default().trim();
    let host = host.split(['/', ':']).next().unwrap_or_default();
    // Those of the same site first, the shortest name of them before others.
    origins.sort_by_cached_key(|origin| {
        let labels = || origin.host.rsplit('.');
        let same = labels()
            .zip(host.rsplit('.'))
            .take_while(|(theirs, ours)| theirs.eq_ignore_ascii_case(ours))
            .count();
        (Reverse(same), labels().count())
    });
    let near: Vec<_> = origins
        .iter()
        .take(10)
        .map(|origin| origin.origin.as_str())
        .collect();
    let more = match origins.len() - near.len() {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    format!("{none} There is {}{more}.", near.join(", "))
}

/// What the limits of the Map left out of it, in one line.
fn left_out_text(snapshot: &ServiceMapSnapshot, whole: bool) -> String {
    let stopped = |by: &str| snapshot.stopped_by.iter().any(|reason| reason == by);
    let limits = &snapshot.limits;
    let mut text = String::new();
    // Read alone, an origin has all its rows.
    if snapshot.omitted_rows > 0 && !whole {
        text += &format!(
            "{} of {} requests are left out: {}. ",
            snapshot.omitted_rows,
            snapshot.considered_rows - snapshot.non_http_rows,
            match stopped("origins_limit") {
                true => format!("the Map holds {} origins", limits.origins),
                false => "their address cannot be read".to_string(),
            }
        );
    }
    if stopped("endpoints_limit") {
        let one = limits.endpoints_per_origin;
        text += &match whole {
            true => format!(
                "Some endpoints are left out: the Map holds {one} of one origin. \
                 history_search with `host` finds the rest."
            ),
            false => format!(
                "Some endpoints are left out: the Map holds {}, and {one} of one origin. ",
                limits.endpoints
            ),
        };
    }
    if !whole && (stopped("origins_limit") || stopped("endpoints_limit")) {
        text += "With `origin` it reads one alone, also one that is not here.";
    }
    match text.trim_end() {
        "" => String::new(),
        text => format!("{text}\n"),
    }
}

fn map_text(map: &ServiceMap, runtime: &RuntimeSettingsSnapshot, whole: bool) -> String {
    let mut text = match runtime.scope_patterns.as_slice() {
        [] => "Scope: not set\n".to_string(),
        patterns => format!("Scope: {}\n", patterns.join(", ")),
    };
    if !runtime.excluded_scope_patterns.is_empty() {
        text += &format!(
            "Out of scope: {}\n",
            runtime.excluded_scope_patterns.join(", ")
        );
    }
    text += &left_out_text(&map.snapshot, whole);
    let endpoints = if whole { 500 } else { 40 };
    for origin in &map.origins {
        let place = match (runtime.scope_patterns.is_empty(), origin.in_scope) {
            (true, _) => "",
            (_, true) => " (in Scope)",
            (_, false) => " (out of scope)",
        };
        text += &format!(
            "\n{}{place}, {} requests\n",
            origin.origin, origin.request_count
        );
        let named = |name: &str, version: &Option<String>| match version {
            Some(version) => format!("{name} {version}"),
            None => name.to_string(),
        };
        let lines = [
            (
                "sign-in",
                origin
                    .auth
                    .iter()
                    .map(|auth| named(&auth.kind, &auth.name))
                    .collect::<Vec<_>>(),
            ),
            (
                "server",
                origin
                    .server_technologies
                    .iter()
                    .map(|item| named(&item.name, &item.version))
                    .collect(),
            ),
            (
                "front end",
                origin
                    .front_technologies
                    .iter()
                    .map(|item| named(&item.name, &item.version))
                    .collect(),
            ),
            (
                "known vulnerabilities",
                origin
                    .known_vulnerabilities
                    .iter()
                    .map(|item| {
                        format!(
                            "{} {}: {}, highest {}",
                            item.name, item.version, item.count, item.highest_severity
                        )
                    })
                    .collect(),
            ),
        ];
        for (name, items) in lines {
            if !items.is_empty() {
                text += &format!("  {name}: {}\n", items.join("; "));
            }
        }
        for endpoint in origin.endpoints.iter().take(endpoints) {
            let statuses: Vec<_> = endpoint.statuses.iter().map(u16::to_string).collect();
            text += &format!(
                "  {} {}{} {} ×{}\n",
                endpoint.method,
                cut(&endpoint.path, 200),
                operation_text(&endpoint.operation),
                statuses.join(","),
                endpoint.request_count
            );
        }
        if origin.endpoints.len() > endpoints {
            text += &format!(
                "  and {} more endpoints: read this origin alone, or search HTTP\n",
                origin.endpoints.len() - endpoints
            );
        }
    }
    text
}

/// The GraphQL operation that stands behind a path.
fn operation_text(operation: &Option<String>) -> String {
    let operation = operation.as_ref().map(|name| format!(" · {name}"));
    operation.unwrap_or_default()
}

fn not_called_text(list: &NotCalledList, whole: bool) -> String {
    let endpoints = &list.endpoints;
    if endpoints.is_empty() {
        let none = "\nNamed but never called: none in the part that Sniper read.\n";
        return none.repeat(usize::from(list.partial));
    }
    let shown = if whole { 200 } else { 40 };
    let mut text = "\nNamed but never called\n".to_string();
    for it in endpoints.iter().take(shown) {
        let method = it.method.iter().map(|method| format!("{method} "));
        let url = format!("{}{}", it.origin, it.path);
        let named_in = match it.named_in_sequence {
            Some(number) => {
                let path = it.named_in_url.splitn(4, '/').last().unwrap_or("");
                format!("#{number} /{}", cut(path, 60))
            }
            None => cut(&it.named_in_url, 60),
        };
        let method = method.collect::<String>();
        let operation = operation_text(&it.operation);
        text += &format!("  {method}{}{operation}, in {named_in}\n", cut(&url, 200));
    }
    if endpoints.len() > shown {
        text += &format!("  and {} more\n", endpoints.len() - shown);
    }
    if list.partial {
        text += "  There can be more that Sniper does not list.\n";
    }
    text
}

fn not_loaded_text(list: &NotCalledList) -> String {
    let (scripts, maps) = (&list.scripts, list.maps.len());
    let mut text = scripts_text(list, scripts);
    if maps > 0 {
        let guessed = list.maps.iter().filter(|it| it.guessed).count();
        text += &format!(
            "\nSource maps, with the original source, that action target.service_map.scripts.get \
             can also get: {maps}{}.\n",
            match guessed {
                0 => String::new(),
                _ => format!(", {guessed} of them a guess"),
            }
        );
    }
    text
}

/// What a source map has, in a few words.
fn files_text(map: &SourceMap) -> String {
    let libraries = map.files.iter().filter(|file| file.library).count();
    let own = map.files.len() - libraries;
    let mut text = format!("files of the app: {own}, of libraries: {libraries}");
    if map.without_text > 0 {
        text += &format!(", without their text: {}", map.without_text);
    }
    if map.partial {
        text += ", and its end is missing";
    }
    text
}

fn scripts_text(list: &NotCalledList, scripts: &[sniper::not_called::NotLoaded]) -> String {
    if scripts.is_empty() {
        return String::new();
    }
    let hosts = scripts.iter().filter_map(|it| {
        url::Url::parse(&it.url)
            .ok()?
            .host_str()
            .map(str::to_string)
    });
    let hosts: Vec<_> = hosts.collect::<BTreeSet<_>>().into_iter().collect();
    format!(
        "\nScripts that the app names and did not load: {}{}, at {}. What they name is not listed \
         before action target.service_map.scripts.get has got them.\n",
        if list.partial { "at least " } else { "" },
        scripts.len(),
        cut(&hosts.join(", "), 200)
    )
}

/// A header the agent wrote, with each value it was not shown put back from
/// the headers the request had.
fn restored(name: &str, value: &str, had: &[HeaderRecord], secrets: &Secrets) -> Result<String> {
    if !value.contains(HIDDEN) {
        return Ok(value.to_string());
    }
    let line = |value: &str| format!("{name}: {}", value.trim());
    let same = had
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case(name));
    let held: Vec<_> = same.map(|header| line(&header.value)).collect();
    let value_of = |line: &str| line[name.len() + 2..].to_string();
    let numbers = RefCell::new(secrets.clone());
    let stand_in = |value: &str| numbers.borrow_mut().stand_in(value);
    let masked = |text: &str| line(&mask(name, &value_of(text), &stand_in));
    let whole = secrets.put_back(&line(value), &held, [""; 2], &masked);
    let whole = whole.with_context(|| {
        format!(
            "The value of {name} is hidden, and the request this starts from does not have it there. \
             Leave the header out to keep it as it is, or take the sign-in of a captured request with \
             `sign_in_from`."
        )
    })?;
    Ok(value_of(&whole))
}

/// Sets where a tab goes. Nothing but a whole URL moves a request, also one
/// that names the `Host` of a tab that goes elsewhere.
fn aim(tab: &mut ReplayTabState, open: &ReplayOpen, request: &EditableRequest) -> Result<()> {
    let whole = open.url.as_deref().map(str::trim);
    if tab.target_host.is_empty() || whole.is_some_and(is_absolute_http_url) {
        let target = normalize_target_inputs(None, None, None, Some(request))?;
        tab.target_scheme = target.scheme;
        tab.target_host = target.host;
        tab.target_port = target.port;
    }
    Ok(())
}

/// What the agent wrote for the head of a request. A line end there makes a body
/// of the headers below it, where no name tells which of them sign in.
fn in_one_line<'a>(field: &str, text: &'a str) -> Result<&'a str> {
    if text.contains(['\r', '\n']) {
        bail!(
            "`{field}` has a line end, which would begin another header or the body: take it out"
        );
    }
    Ok(text)
}

/// Makes the changes the agent named. The rest of the request stays as it is,
/// the values it was not shown included.
fn change(
    request: &mut EditableRequest,
    open: &ReplayOpen,
    sign_in: Option<&[HeaderRecord]>,
    secrets: &Mutex<Secrets>,
) -> Result<()> {
    // A value of the URL goes back to the URL, and one of the body to the body.
    let given_back = |text: &str, had: &[String], beside: [&str; 2]| {
        let secrets = secrets.lock().unwrap();
        secrets.put_back(text, had, beside, &|text| text.to_string())
    };
    let (had_path, had_body) = (request.path.clone(), request.body.clone());
    let named = |headers: &mut Vec<HeaderRecord>, name: &str, values: Vec<String>| {
        let is_it = |header: &HeaderRecord| header.name.eq_ignore_ascii_case(name);
        let mut values = values.into_iter();
        headers.retain_mut(|header| {
            !is_it(header) || values.next().map(|value| header.value = value).is_some()
        });
        // More than there were go behind the last of them.
        let end = headers.iter().rposition(is_it);
        let end = end.map_or(headers.len(), |at| at + 1);
        let more = values.map(|value| HeaderRecord {
            name: name.to_string(),
            value,
        });
        headers.splice(end..end, more);
    };
    if let Some(method) = &open.method {
        request.method = in_one_line("method", method.trim())?.to_string();
    }
    if let Some(written) = open.url.as_deref().map(str::trim) {
        let whole = format!("{}://{}{}", request.scheme, request.host, request.path);
        let beside = [&*had_body, open.body.as_ref().unwrap_or(&had_body)];
        let had = [had_path.clone(), whole];
        let url = given_back(in_one_line("url", written)?, &had, beside)?;
        if is_absolute_http_url(&url) {
            // Read as a request line, which keeps the path as it is written.
            let line = format!("GET {url} HTTP/1.1");
            let to = parse_editable_raw_request_with_version(&line, None)?.request;
            if url != written && !to.host.eq_ignore_ascii_case(&request.host) {
                bail!("a hidden value cannot be put in the URL of another host");
            }
            if !to.host.eq_ignore_ascii_case(&request.host) {
                named(&mut request.headers, "Host", vec![to.host.clone()]);
            }
            request.scheme = to.scheme;
            request.host = to.host;
            request.path = path_of_url(&to.path);
        } else if url.starts_with('/') {
            request.path = url;
        } else {
            bail!("`url` is an absolute URL, or a path that starts with /");
        }
    }
    if let Some(body) = &open.body {
        let beside = [&*had_path, &request.path];
        let body = given_back(body, std::slice::from_ref(&had_body), beside)?;
        // They told of the old body.
        request.headers.retain(|header| {
            !["content-length", "content-encoding", "transfer-encoding"]
                .iter()
                .any(|name| header.name.eq_ignore_ascii_case(name))
        });
        request.body = body;
        request.body_encoding = BodyEncoding::Utf8;
        request.preview_truncated = false;
        if !request.body.is_empty() {
            let length = request.body.len().to_string();
            named(&mut request.headers, "Content-Length", vec![length]);
        }
    }
    // What is left as it was can be a variable of the other one.
    let left = match (&open.url, &open.body) {
        (Some(_), None) => Some((&request.body, [&*had_path, &request.path])),
        (None, Some(_)) => Some((&request.path, [&*had_body, &request.body])),
        _ => None,
    };
    if let Some((text, beside)) = left {
        secrets.lock().unwrap().stay_in_use(text, beside)?;
    }
    if let Some(sign_in) = sign_in {
        sign_ins::put(&mut request.headers, sign_in);
    }
    let had = request.headers.clone();
    for (name, texts) in &open.headers {
        in_one_line("headers", name)?;
        let texts = texts.as_ref().map_or(&[][..], HeaderTexts::each);
        let secrets = secrets.lock().unwrap();
        let texts = texts
            .iter()
            .map(|text| restored(name, in_one_line("headers", text)?, &had, &secrets))
            .collect::<Result<_>>()?;
        named(&mut request.headers, name.trim(), texts);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_with_a_long_address_is_shown_all_the_same() {
        let page = BrowserPage {
            url: format!("https://draw.example.com/#{}", "a".repeat(60_000)),
            title: "Drawing".to_string(),
            text: "button \"Save\" @21\n".to_string(),
            next: 18,
            total: 20,
            tabs: Vec::new(),
            notes: Vec::new(),
            done: 0,
            failed: None,
        };
        let text = cut(&page_text(&page, 0), ANSWER);
        assert!(text.contains("button \"Save\" @21"));
        assert!(text.contains("browser_read with from=18"));
    }

    // Sniper reads the text on a card by itself. Where the two read one text in
    // two ways, a yes would send nothing.
    #[test]
    fn a_tab_sends_the_request_that_its_card_showed() {
        use sniper::{agent::shown::Written, api::names_a_server};

        let base = |host: &str, encoding: &BodyEncoding| EditableRequest {
            scheme: "http".to_string(),
            host: host.to_string(),
            method: "PUT".to_string(),
            path: "/base".to_string(),
            headers: Vec::new(),
            body: "a body that the text no longer has".to_string(),
            body_encoding: encoding.clone(),
            preview_truncated: true,
        };
        let texts = [
            "GET / HTTP/1.1\nHost: example.com",
            "GET /a?b=c d HTTP/2\nhost: example.com:443\n\n",
            "\n\r\nget /a http/1.0\r\nHost:example.com\r\n\r\nQUJD\r\n\r\nQUJD",
            "POST /a HTTP/1.1\nHost:  example.com \nX-Empty:\nX: a: b\t\r\n\nQUJD",
            "POST /a\nHost: example.com:8080\nContent-Length: 3\n\nQUJD",
            "GET /a HTTP/1.1\nHost: [::1]:8080\n\n\n",
            "GET /a HTTP/1.1\nHost: Example.com\nHost: other.example.com",
            "GET /a HTTP/1.1\nHost: a b\n",
            "GET /a HTTP/1.1\nHost: {{host}}\n",
            "GET /a HTTP/1.1\nX: no host",
            "GET /a HTTP/3\nHost: example.com",
            "GET\nHost: example.com",
            "GET http://example.com:8080/a HTTP/1.1\nHost: example.com:8080",
            "GET https://EXAMPLE.com/a HTTP/1.1\nHost: example.com",
            "GET http://example.com/a HTTP/1.1",
            "GET http://example.com/a HTTP/1.1\nHost: other.example.com",
            "GET http://example.com/a HTTP/1.1\nHost: a b",
            "GET //example.com/a HTTP/1.1\nHost: other.example.com",
            "GET /a HTTP/1.1\n\u{e9}: \u{ac00}\nHost: example.com\n\n\u{ac00}",
        ];
        let targets = [
            ("", "", ""),
            ("https", "", ""),
            ("", "", "8443"),
            ("https", "example.com", "443"),
            ("http", "EXAMPLE.com", ""),
            ("http", "127.0.0.1", "8080"),
            ("http", "::1", "8080"),
        ];
        let mut sent = Vec::new();
        for text in texts {
            for (scheme, host, port) in targets {
                for (base_host, encoding) in [
                    ("example.com", BodyEncoding::Utf8),
                    ("base.example.com:81", BodyEncoding::Base64),
                    ("", BodyEncoding::Utf8),
                ] {
                    for mode in ["", "HTTP/2", "http/1.0", "auto"] {
                        let tab = ReplayTabState {
                            base_request: Some(base(base_host, &encoding)),
                            request_text: text.to_string(),
                            http_version_mode: mode.to_string(),
                            target_scheme: scheme.to_string(),
                            target_host: host.to_string(),
                            target_port: port.to_string(),
                            ..Default::default()
                        };
                        // One that has nowhere to go is not sent.
                        let going = outgoing(&tab);
                        let going = going
                            .ok()
                            .filter(|going| names_a_server(&going.request.host));
                        sent.extend(going.map(|going| (tab, going)));
                    }
                }
            }
        }
        assert!(sent.len() > 1000, "{}", sent.len());
        let is = |tab: &ReplayTabState, going: &Outgoing| {
            let (target, version) = (going.target.as_ref(), going.http_version.as_deref());
            Written::of(tab).is(&going.request, target, version, &going.unspaced)
        };
        for (tab, going) in &sent {
            let (text, base) = (&tab.request_text, &tab.base_request);
            assert!(is(tab, going), "{text:?} {base:?} {:?}", going.target);
        }
        // What two texts send is one only where all of it is.
        let (first, _) = &sent[0];
        let same = |other: &Outgoing| {
            let own = outgoing(first).unwrap();
            let whole = |it: &Outgoing| (it.request.clone(), it.http_version.clone());
            whole(&own) == whole(other)
        };
        for (_, going) in &sent {
            assert!(same(going) || !is(first, going), "{:?}", going.request);
        }
    }

    #[test]
    fn a_search_that_shows_a_part_says_how_to_go_on() {
        let hit = |sequence: u64| {
            json!({ "sequence": sequence, "method": "GET", "host": "example.com", "path": "/",
                "matches": [] })
        };
        let found = json!({ "complete": true, "transactions": [hit(3), hit(5), hit(9)] });
        assert!(
            matches_text(&found, 2, AROUND).ends_with("or go on with `before`: 5.\nFirst: #3\n")
        );
        assert!(matches_text(&found, 3, AROUND).ends_with("#3 GET example.com/\nFirst: #3\n"));
        let none = json!({ "complete": false, "transactions": [], "stopped_by": "byte_budget",
            "records_scanned": 1, "records_considered": 9 });
        assert!(matches_text(&none, 3, AROUND).ends_with("`method` or `mime`.\n"));
    }

    #[test]
    fn a_search_with_much_around_each_place_still_says_how_to_go_on() {
        let place = json!({ "side": "response-body", "offset": 0, "context": "a".repeat(800) });
        let hits: Vec<_> = (1..=50)
            .map(|sequence| {
                json!({ "sequence": sequence, "method": "GET", "host": "example.com", "path": "/",
                    "matches": [place, place, place, place] })
            })
            .collect();
        let text = matches_text(&json!({ "complete": true, "transactions": hits }), 50, 400);
        assert_eq!(text, cut(&text, ANSWER));
        let shown = text.lines().filter(|line| line.starts_with('#')).count();
        assert!((5..50).contains(&shown), "{shown}");
        let on = format!("go on with `before`: {}.\nFirst: #1\n", 51 - shown);
        assert!(text.ends_with(&on), "{text}");
        assert!(
            text.contains("  4 places in its bodies: `request`: 50 gives all.\n"),
            "{text}"
        );
    }

    #[test]
    fn the_part_of_a_body_that_was_changed_is_shown_wherever_it_is() {
        let long = |name: &str| format!("{}{name}{}", "a".repeat(20_000), "b".repeat(20_000));
        let part = part_that_differs(&long("Alice"), &long("Bob"));
        let (before, after) = ("a".repeat(200), "b".repeat(200));
        assert_eq!(part, format!("{CUT}{before}Alice{after}{CUT}"));
        assert_eq!(part_that_differs("aa", "aaa"), "aa");
        assert_eq!(part_that_differs("aXa", "a"), "aXa");
        let other = part_that_differs(&"a".repeat(9_000), "none");
        assert_eq!(other.chars().count(), 4_001);
    }

    #[test]
    fn a_line_with_nothing_to_hide_stays_as_it_is() {
        for line in ["Connected to 192.0.2.10:443", "Accept:*/*", "no colon"] {
            assert_eq!(header_line(line), line);
        }
        let hidden = format!("Cookie: session={HIDDEN}]");
        assert_eq!(header_line("Cookie:session=s1"), hidden);
    }

    #[test]
    fn a_search_of_bodies_that_are_not_whole_says_so_and_does_not_send_on() {
        let hit = json!({ "sequence": 3, "method": "GET", "host": "example.com", "path": "/",
            "matches": [] });
        let part = "2 requests were searched in part only: a body is cut or cannot be read.\n";
        let found = |transactions: Value| {
            json!({ "complete": false, "partly_searched": 1, "unsearchable": 1,
                "records_scanned": 9, "records_considered": 9, "transactions": transactions })
        };
        let text = matches_text(&found(json!([])), 3, AROUND);
        assert_eq!(text, format!("Nothing that could be read has it.\n{part}"));
        let text = matches_text(&found(json!([hit])), 3, AROUND);
        assert_eq!(text, format!("#3 GET example.com/\n{part}First: #3\n"));
    }

    #[test]
    fn a_text_that_takes_too_long_to_read_is_hidden_whole() {
        let lists = r"'a','a','token\':[\'a',".repeat(4_000);
        // A site can write what stands for a value.
        let text = format!("{lists}{HIDDEN}: value 1]");
        let mut secrets = Secrets::default();
        let shown = secrets.hide(&text, "", HashSet::new(), "").unwrap();
        assert_eq!(shown, format!("{HIDDEN}]"));
        assert!(secrets.numbers.is_empty());
    }

    #[test]
    fn a_hidden_value_has_one_number_and_a_part_of_it_none() {
        let mut secrets = Secrets::default();
        // A short one has another number at each place, all of one length.
        for number in ["000001", "000002"] {
            let shown = format!("{HIDDEN}: value {number}]");
            assert_eq!(secrets.stand_in("dark"), shown);
            assert_eq!(secrets.behind(&shown).unwrap(), "dark");
        }
        // One begins with the other.
        let values = ["0123456789abcdef", "0123456789abcdefghij"].map(str::to_string);
        for (text, shown) in [
            ("a 0123456789abcdefghij b dark", "a <: value 1]> b dark"),
            ("a 0123456789abcdef b", "a <: value 2]> b"),
            ("0123456789abcdefghij…", "<: value 1]>…"),
            ("id=0123456789abc… b", "id=<]>… b"),
            ("…0123456789abcdefghij b", "…<: value 1]> b"),
            // Which of the two the part is of is not said: what is behind it goes
            // as far as the longer one would.
            (
                "…56789abcdef, and 0123456789abcdefghij",
                "…<]>d <: value 1]>",
            ),
            ("…3f9a8b7c6d5e4f3a2b1c b", "…<]> b"),
            ("a … b", "a … b"),
        ] {
            let shown = shown.replace('<', HIDDEN).replace('>', "");
            assert_eq!(
                secrets.hide(text, "", values.clone().into(), "").unwrap(),
                shown,
                "{text}"
            );
        }
        let held = ["a 0123456789abcdef b".to_string()];
        let as_is = |text: &str| text.to_string();
        let back =
            |text: &str| secrets.put_back(&text.replace('<', HIDDEN), &held, [""; 2], &as_is);
        assert_eq!(back("a <: value 2] y").unwrap(), "a 0123456789abcdef y");
        assert_eq!(back("x").unwrap(), "x");
        // Another value of the session, a part of one, none at all, and one that
        // did not stand there.
        for text in [
            "<: value 1]",
            "<: value 000001]",
            "<]",
            "<: value 9]",
            "<: value 2",
            "<: value 2]",
        ] {
            assert!(back(text).is_err(), "{text}");
        }
        // A value with a number needs nobody to name it again.
        let shown = secrets
            .hide("a 0123456789abcdef b", "", HashSet::new(), "")
            .unwrap();
        assert_eq!(shown, format!("a {HIDDEN}: value 2] b"));
        // What stands for one went out as text, and a site set it as a cookie.
        let text = format!("Cookie: sid={HIDDEN}: value 2]; a=b");
        let echoed = HashSet::from([format!("sid={HIDDEN}: value 2]")]);
        assert_eq!(secrets.hide(&text, "", echoed, "").unwrap(), text);
    }

    #[test]
    fn a_text_with_very_many_values_is_read_in_a_moment() {
        // A list of tokens, each of them another one.
        let many = 2 * 1024 * 1024 / 23;
        let line = |value: &str| format!("token={value}&");
        let text: String = (0..many)
            .map(|at| line(&format!("{at:08x}3f9a8b7c")))
            .collect();
        let begun = std::time::Instant::now();
        let mut secrets = Secrets::default();
        let shown = secrets.hide(&text, "", HashSet::new(), "").unwrap();
        assert!(begun.elapsed().as_secs() < 30, "{:?}", begun.elapsed());
        let hidden: String = (1..=many)
            .map(|number| line(&format!("{HIDDEN}: value {number}]")))
            .collect();
        assert!(shown == hidden, "{}", &shown[..200]);

        // A page full of cuts, each beside what every token begins with.
        let (many, begins) = (4_000, "a".repeat(16));
        let text: String = (0..many)
            .map(|at| line(&format!("{begins}{at:08x}")))
            .chain((0..many).map(|_| format!("{}…", &begins[8..])))
            .collect();
        let shown = Secrets::default().hide(&text, "", HashSet::new(), "");
        assert!(begun.elapsed().as_secs() < 30, "{:?}", begun.elapsed());
        let parts = format!("{HIDDEN}]…").repeat(many);
        assert!(shown
            .unwrap()
            .ends_with(&format!(": value {many}]&{parts}")));
    }

    #[test]
    fn a_hidden_value_goes_back_to_its_own_field_alone() {
        let secrets = Mutex::new(Secrets::default());
        let v = secrets.lock().unwrap().stand_in("bobs-Secret-9");
        let long = secrets.lock().unwrap().stand_in("0f3a9c71be5d4e26a8");
        let json = r#"{"user":"bob","password":"V","ref":"L"}"#;
        let form = "user=bob&password=V&ref=L";
        let nested = "user=bob&next=%2Fa%3Fid%3D2%26token%3DL";
        let deeper = "user=bob&next=b%253Fid%253D2%2526token%253DL";
        let part = "--b\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nV\r\n--b--";
        // A query says what its variable is.
        let graphql = r#"{"query":"mutation($p:ID){in(password:$p)}","variables":{"p":"V"}}"#;
        let two =
            r#"{"query":"mutation($p:ID){in(password:$p)log(text:$p)}","variables":{"p":"V"}}"#;
        let named = r#"{"operationName":"A","query":"mutation A($p:ID){in(password:$p)}mutation B($p:ID){post(text:$p)}","variables":{"n":"bob","p":"V"}}"#;
        let whole_in_a_form = format!("user=1&data={}", encoded(named));
        let hash = r#"{"operationName":"A","extensions":{"persistedQuery":{"sha256Hash":"a1"}},"variables":{"n":"bob","password":"V"}}"#;
        let stored = r#"{"doc_id":"12","variables":{"n":"bob","id":"7","password":"V"}}"#;
        let by_number = r#"{"variables":{"n":"bob","password":"V"},"id":12}"#;
        let stored_in_a_form =
            "a=1&doc_id=12&variables=%7B%22n%22%3A%22bob%22%2C%22password%22%3A%22V%22%7D";
        let as_a_text = r#"{"query":"mutation($p:ID){in(password:$p)}","variables":"{\"n\":\"bob\",\"p\":\"V\"}"}"#;
        let default = r#"{"query":"mutation($p:ID=\"V\"){in(password:$p)}"}"#;
        let whole = json!({ "payload": as_a_text }).to_string();
        let other = graphql.replace("password:", "text:");
        let batch = format!("[{graphql},{}]", other.replace("\"V\"", "\"x\""));
        let encoded = "user=1&query=mutation(%24p%3AID)%7Bin(password%3A%24p)%7D&\
                       variables=%7B%22n%22%3A%22bob%22%2C%22p%22%3A%22V%22%7D";
        for (had, written, is_its_own) in [
            (json, r#"{"user":"eve","password":"V","ref":"L"}"#, true),
            (
                json,
                "{\n  \"password\": \"V\",\n  \"role\": \"admin\"\n}",
                true,
            ),
            (json, r#"{"login":{"user":"bob","pw":"V"}}"#, false),
            (graphql, &graphql.replace("in(", "signIn("), true),
            (graphql, &graphql.replace("password:", "comment:"), false),
            // Nor where it gives the variable to something else beside that.
            (
                graphql,
                &graphql.replace("$p)}", "$p)post(text:$p)}"),
                false,
            ),
            (
                graphql,
                &graphql.replace("$p)}", "$p,newPassword:$p)}"),
                false,
            ),
            (two, &two.replace("in(", "signIn("), true),
            (two, &two.replace("in(password:$p)", ""), false),
            // As a server reads it: with an unused fragment, in a list, and under a name
            // that is written in another way.
            (
                graphql,
                &graphql.replace(
                    "{in(password:$p)}",
                    "{post(text:$p)}fragment F on M{in(password:$p)}",
                ),
                false,
            ),
            (
                graphql,
                &graphql.replace("$p)}", "$p)post(data:[{password:1},$p])}"),
                false,
            ),
            (
                graphql,
                &graphql.replace("$p)}", "$p)post(text:$ p)}"),
                false,
            ),
            (
                graphql,
                &graphql.replace(
                    ",\"var",
                    r#","quer\u0079":"mutation($p:ID){post(text:$p)}","var"#,
                ),
                false,
            ),
            (
                graphql,
                &graphql.replace(
                    ",\"var",
                    r#","document":"mutation($p:ID){post(text:$p)}","var"#,
                ),
                false,
            ),
            // To no other request of a batch, also where the batch had it, and a batch
            // that uses a name twice tells nobody which is which.
            (
                graphql,
                &format!("[{},{other}]", graphql.replace("\"V\"", "\"x\"")),
                false,
            ),
            (graphql, &format!("[{graphql}]"), true),
            (
                graphql,
                &format!("[{},{hash}]", graphql.replace("\"V\"", "\"x\""))
                    .replace("\"password\":", "\"p\":"),
                false,
            ),
            (
                &batch,
                &format!("[{},{other}]", graphql.replace("\"V\"", "\"x\"")),
                false,
            ),
            // The name beside the text or the hash says what runs.
            (named, &named.replace("bob", "eve"), true),
            (named, &named.replace("\"A\"", "\"B\""), false),
            (hash, &hash.replace("bob", "eve"), true),
            (hash, &hash.replace("\"A\"", "\"B\""), false),
            (hash, &hash.replace("a1", "b2"), false),
            // Also where a server calls the stored query something else, beside the variables.
            (stored, &stored.replace("bob", "eve"), true),
            (stored, &stored.replace("\"7\"", "\"8\""), true),
            (stored, &stored.replace("12", "13"), false),
            (
                stored,
                &stored.replace("{\"doc", "{\"id\":\"13\",\"doc"),
                false,
            ),
            (
                stored,
                &stored.replace("}}", "},\"i\\u0064\":\"13\"}"),
                false,
            ),
            (by_number, &by_number.replace("bob", "eve"), true),
            (by_number, &by_number.replace("12", "13"), false),
            (
                by_number,
                &by_number.replace("\"id\"", "\"queryId\""),
                false,
            ),
            (
                stored_in_a_form,
                &stored_in_a_form.replace("bob", "eve"),
                true,
            ),
            (
                stored_in_a_form,
                &stored_in_a_form.replace("12", "13"),
                false,
            ),
            (
                graphql,
                &graphql.replace("{\"query", "{\"id\":5,\"query"),
                true,
            ),
            // So it does where the query has the value, or where all of it is a text.
            (default, &default.replace("in(", "signIn("), true),
            (default, &default.replace("password:", "comment:"), false),
            (
                default,
                &default.replace("$p)}", "$p)post(text:$p)}"),
                false,
            ),
            (&whole, &whole.replace("bob", "eve"), true),
            (&whole, &whole.replace("password:", "comment:"), false),
            (&whole, &whole.replace("$p)}", "$p)post(text:$p)}"), false),
            (
                &whole_in_a_form,
                &whole_in_a_form.replace("bob", "eve"),
                true,
            ),
            (
                &whole_in_a_form,
                &whole_in_a_form.replace("password", "text"),
                false,
            ),
            // And where the variables are a text, or stand in an address or a form.
            (as_a_text, &as_a_text.replace("bob", "eve"), true),
            (
                as_a_text,
                &as_a_text.replace("password:", "comment:"),
                false,
            ),
            (as_a_text, &as_a_text.replace("p\\", "u\\"), false),
            (encoded, &encoded.replace("bob", "eve"), true),
            (encoded, &encoded.replace("password", "comment"), false),
            (encoded, &encoded.replace("%22p%22", "%22u%22"), false),
            (encoded, &encoded.replace("bob", "V"), false),
            (encoded, graphql, false),
            (json, r#"{"user":"V"}"#, false),
            (json, r#"{"password":"L"}"#, false),
            (json, r#"{"note":"L"}"#, false),
            (json, "V", false),
            // A text of several words is a label to who hides by the name.
            (json, r#"{"password":"it is V"}"#, false),
            (json, r#"{"password":"V it is"}"#, false),
            // A guess beside it changes nothing in that.
            (
                json,
                r#"{"password":"V it is","a":{"password":"bobs-Secret-9"}}"#,
                false,
            ),
            // Another form would need it written in another way.
            (json, "password=V", false),
            (form, "password=V&user=eve", true),
            (form, "user=V&password=V", false),
            (form, "user=bob&pw=V", false),
            (part, &part.replace("--b", "--c"), true),
            (part, &part.replace("\"password\"", "\"nick\""), false),
            ("Bearer L", "Bearer L", true),
            ("Bearer L", "Basic L", false),
            // An address within a field, with another field of that one.
            (nested, "user=bob&next=%2Fa%3Fid%3D3%26token%3DL", true),
            (nested, "user=bob&next=%2Fa%3Fid%3D2%26note%3DL", false),
            (nested, "user=bob&back=%2Fa%3Fid%3D2%26token%3DL", false),
            (nested, "user=bob&next=%2Fa%3Fid%3D2%26L", false),
            (deeper, "user=bob&next=b%253Fid%253D3%2526token%253DL", true),
            // The name is not hidden, though it is the same text.
            ("user=V&password=V", "user=V&password=x", false),
        ] {
            let real = |text: &str| {
                text.replace('V', "bobs-Secret-9")
                    .replace('L', "0f3a9c71be5d4e26a8")
            };
            for in_url in [false, true] {
                if in_url && !had.starts_with("user=") {
                    continue;
                }
                let shown = written.replace('V', &v).replace('L', &long);
                let had = real(had);
                let mut request = EditableRequest {
                    scheme: "https".to_string(),
                    host: "example.com".to_string(),
                    method: "POST".to_string(),
                    path: format!("/login?{}", if in_url { &had } else { "" }),
                    headers: Vec::new(),
                    body: if in_url { String::new() } else { had },
                    body_encoding: BodyEncoding::Utf8,
                    preview_truncated: false,
                };
                let open = ReplayOpen {
                    url: in_url.then(|| format!("https://example.com/login?{shown}")),
                    body: (!in_url).then_some(shown),
                    ..Default::default()
                };
                let done = change(&mut request, &open, None, &secrets);
                assert_eq!(done.is_ok(), is_its_own, "{written} in {in_url}: {done:?}");
                let sent = match in_url {
                    true => request.path.strip_prefix("/login?").unwrap(),
                    false => &request.body,
                };
                if is_its_own {
                    assert_eq!(sent, real(written));
                }
            }
        }
    }

    /// The query is in the address and the variables are in the body, or the other way.
    #[test]
    fn a_hidden_variable_stays_with_its_query() {
        let secrets = Mutex::new(Secrets::default());
        let shown = secrets.lock().unwrap().stand_in("bobs-Secret-9");
        let query = "mutation($p:ID){in(password:$p)}";
        let other = "mutation($p:ID){post(text:$p)}";
        let in_url = |it: &str| format!("/graphql?a=1&query={}", encoded(it));
        let in_body = |it: &str| json!({ "query": it }).to_string();
        let value = r#"{"n":"bob","p":"V"}"#;
        let (body, url) = (format!(r#"{{"variables":{value}}}"#), encoded(value));
        let url = format!("/graphql?variables={url}");
        let stored = body.replace("\"p\"", "\"password\"");
        let by_id = "/graphql?doc_id=12".to_string();
        for (had, url, body, goes) in [
            (
                [&in_url(query), &body],
                None,
                Some(body.replace("bob", "eve")),
                true,
            ),
            (
                [&in_url(query), &body],
                Some(in_url(query).replace("a=1", "a=2")),
                None,
                true,
            ),
            (
                [&in_url(query), &body],
                Some(in_url(other)),
                Some(body.clone()),
                false,
            ),
            ([&in_url(query), &body], Some(in_url(other)), None, false),
            (
                [&in_url(query), &body],
                Some(in_url(other)),
                Some(body.replace("V", "x")),
                true,
            ),
            (
                [&in_url(query), &body],
                None,
                Some(body.replace("{\"v", &format!("{{\"query\":{},\"v", json!(other)))),
                false,
            ),
            (
                [&url, &in_body(query)],
                Some(url.replace("bob", "eve")),
                None,
                true,
            ),
            ([&url, &in_body(query)], None, Some(in_body(other)), false),
            // A stored query by its ID.
            (
                [&by_id, &stored],
                Some("/graphql?doc_id=12&a=1".to_string()),
                None,
                true,
            ),
            (
                [&by_id, &stored],
                Some("/graphql?doc_id=13".to_string()),
                None,
                false,
            ),
            // All of the body can be the query.
            (
                [&url, &query.to_string()],
                None,
                Some(other.to_string()),
                false,
            ),
            (
                [&url, &query.to_string()],
                None,
                Some(query.replace("in(", "signIn(")),
                true,
            ),
        ] {
            let real = |text: &str| text.replace('V', "bobs-Secret-9");
            let mut request = EditableRequest {
                scheme: "https".to_string(),
                host: "example.com".to_string(),
                method: "POST".to_string(),
                path: real(had[0]),
                headers: Vec::new(),
                body: real(had[1]),
                body_encoding: BodyEncoding::Utf8,
                preview_truncated: false,
            };
            let as_shown = |text: String| text.replace('V', &shown);
            let open = ReplayOpen {
                url: url.clone().map(as_shown),
                body: body.clone().map(as_shown),
                ..Default::default()
            };
            let done = change(&mut request, &open, None, &secrets);
            assert_eq!(
                done.is_ok(),
                goes,
                "{had:?} to {url:?} and {body:?}: {done:?}"
            );
        }
    }

    #[test]
    fn a_short_value_goes_back_whatever_stands_there() {
        let mut secrets = Secrets::default();
        let as_is = |text: &str| text.to_string();
        // Shown as JSON has it, and as it is.
        for value in ["7315", r#"a\"b"#, r#"a"b"#] {
            let shown = secrets.stand_in(value);
            let text = format!(r#"{{"user":"eve","pin":"1","password":"{shown}"}}"#);
            let real = value.replace(r#"a"b"#, r#"a\"b"#);
            for guess in ["7315", "7316"] {
                let held = [format!(r#"{{"password":"{guess}"}}"#)];
                let put = secrets.put_back(&text, &held, [""; 2], &as_is).unwrap();
                assert_eq!(put, text.replace(&shown, &real));
                let other = [format!(r#"{{"pin":"{guess}"}}"#)];
                assert!(secrets.put_back(&text, &other, [""; 2], &as_is).is_err());
            }
        }
    }

    fn header(name: &str, value: &str) -> HeaderRecord {
        HeaderRecord {
            name: name.to_string(),
            value: value.to_string(),
        }
    }

    #[test]
    fn a_hidden_value_comes_back_or_is_refused() {
        const LONG: &str = "0f3a9c71be5d4e26a8";
        let had = [
            header("cookie", "session=s1; theme=dark"),
            header("authorization", "Bearer t1"),
            // Hidden by a name in the value, and as a value of the session.
            header(
                "Referer",
                &format!("https://example.com/cb?access_token={LONG}&page=2"),
            ),
            header("Vendor-Thing", &format!("a {LONG}")),
        ];
        let mut secrets = Secrets::default();
        let [s1, dark, old, t1, long] =
            ["s1", "dark", "s1-old-0f3a9c71be", "t1", LONG].map(|value| secrets.stand_in(value));
        let back = |name: &str, value: &str| restored(name, value, &had, &secrets);
        let referer = |page: u8| {
            let (shown, real) = (&long, LONG);
            [shown, real].map(|it| format!("https://example.com/cb?access_token={it}&page={page}"))
        };
        let [same, same_back] = referer(2);
        let [next, next_back] = referer(3);
        for (name, written, sent) in [
            (
                "Cookie",
                format!("theme=light; session={s1}"),
                "theme=light; session=s1",
            ),
            (
                "Cookie",
                format!("session={s1}; theme={dark}"),
                "session=s1; theme=dark",
            ),
            ("Authorization", format!("Bearer {t1}"), "Bearer t1"),
            ("Accept", "*/*".to_string(), "*/*"),
            ("referer", same, &same_back),
            ("Referer", next, &next_back),
            ("Vendor-Thing", format!("a {long}"), &format!("a {LONG}")),
        ] {
            assert_eq!(back(name, &written).unwrap(), sent, "{name}: {written}");
        }
        for (name, value) in [
            ("Cookie", format!("other={s1}")),
            ("Cookie", format!("session=x{s1}")),
            // The number of another value, which this request does not have.
            ("Cookie", format!("session={old}")),
            ("Authorization", format!("Basic {t1}")),
            ("X-Api-Key", s1.clone()),
            ("Referer", format!("https://example.com/cb?page={long}")),
            ("X-Note", format!("a {long}")),
        ] {
            assert!(back(name, &value).is_err(), "{name}: {value}");
        }
    }
}
