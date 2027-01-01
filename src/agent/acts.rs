//! What a write of the agent does, in the words its card shows.
//!
//! Read from the call itself and not from what the agent says about it, and
//! read by the server: the bridge that makes the call is a part of the agent's
//! run. A call that is not here is refused, so a new route is closed to the
//! agent until somebody has decided what it needs.

use std::{collections::BTreeSet, sync::Arc};

use axum::{http::Method, Extension};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use super::Outgoing;
use crate::{
    access::{
        around::TryAround,
        change::{at_once::LookAtOnce, CheckChange, NO_LOOK},
        has_random_name,
        inputs::CheckInputs,
        other_site::TryOtherSite,
        params::{GuessParameters, Part},
        token::CheckToken,
        StartCheck,
    },
    api::{keep_held_destination, names_a_server},
    as_written::{can_hold_another_filled_in, wrong_length_note},
    at_once::{AtOncePayload, AtOnceRequest},
    browser::{
        drive::{self, Drive, Found, Page},
        BrowserKind, Driver,
    },
    event_log::count_of,
    fuzzer::{plan_attack, FuzzerAttackOptions, FuzzerAttackPayload},
    intercept::{InterceptRule, InterceptScope},
    match_replace::{MatchReplaceRule, UsedIn},
    model::{
        url_as_written, BodyEncoding, EditableRequest, EditableResponse, HeaderRecord,
        RequestTargetOverride, TransactionRecord,
    },
    proxy::{check_agent_ask, goes_to, leads_to_this_machine},
    recheck::{Going, Plan},
    recon::StartRecon,
    report::printable,
    runtime::RuntimeSettingsSnapshot,
    scanner::ScannerFinding,
    sequence::{SequenceDefinition, SequenceStep},
    session::SessionContext,
    sign_ins::{self, says_who, SignIns},
    state::AppState,
    tcp_capture::{Direction, Protocol, TcpListenerInput},
    templates::scan::StartScan,
    upstream_proxy::ConnectElsewhere,
};

/// Characters of the detail on a card.
const DETAIL: usize = 4_000;
/// Characters of one value in it.
const VALUE: usize = 300;
/// Characters of a line that says what is different.
const LINE: usize = 600;

#[derive(Clone, Debug, Default)]
pub struct Act {
    /// The question on the card. Empty for what needs no asking: it stays in
    /// the session, sends nothing and can be put back.
    pub title: String,
    /// What it changes, line by line.
    pub detail: String,
    /// The button that lets it through.
    pub button: &'static str,
    /// What the card's "don't ask again" is about. None where every change is
    /// one of its own.
    pub again: Option<&'static str>,
    /// Said in the panel when it is done. Empty for what is not worth a line.
    pub done: String,
    /// The screen that shows it.
    pub screen: Option<&'static str>,
    pub record_id: Option<Uuid>,
    pub item_id: Option<Uuid>,
    /// What the browser calls the page and the tabs that a round is about. Two
    /// of one site can have the same names in them.
    pub pages: Vec<String>,
    /// Where its requests go. None for a change that sends nothing itself.
    pub sends: Vec<Destination>,
    /// What every request goes through from now on, and the server that Sniper
    /// asks for OAST callbacks. Kept from Sniper itself like `sends`, and not
    /// held to Scope: neither is a target.
    pub through: Vec<Destination>,
    /// The saved sign-ins that Sniper itself puts on its requests. One that has
    /// a value more by now is not known by what they carry.
    pub signed_in: BTreeSet<String>,
    /// Its detail says of each request as whom it goes, so no line above does.
    pub says_whom: bool,
    /// Asks in "Send in Scope" too: a scan sends thousands of requests, Recon
    /// can tell others the name of the target, and a relay sends what comes
    /// to it later without a card.
    pub always_asks: bool,
    /// Asks in every mode but "Never ask": it moves traffic to another place,
    /// or deletes. What the agent reads comes from the servers it tests, and
    /// could talk it into either.
    pub risky: bool,
    /// Why it is refused in "Never ask", where no person would see it.
    pub needs_person: Option<&'static str>,
    /// Whether a body can hold a second request, where what is sent is still
    /// filled in. Of the rest, `read_act` tells it by `sends`.
    pub holds_another: Option<bool>,
    /// Sends bytes in which Sniper reads no request.
    pub bytes: bool,
    /// What the route reads by an id, all of it: a card cuts most of that.
    pub reads: Value,
}

/// What the guard let through, for a route that reads by an id what the card
/// was made of. None where the person made the call.
pub type Allowed = Option<Extension<Arc<Act>>>;

pub const CHANGED: &str = "It changed while the person looked at it. Ask again.";

/// Asked by a route once it has read what it sends: the names of the hosts are
/// looked up between the yes and that, which takes a while.
pub fn is_as_allowed(allowed: &Allowed, reads: impl FnOnce() -> Value) -> Result<(), String> {
    match allowed {
        Some(Extension(act)) if act.reads != reads() => Err(CHANGED.to_string()),
        _ => Ok(()),
    }
}

/// They may ask a proxy on this machine for Sniper's own API, or for any other
/// place, and nothing but a person sees that they do.
pub const BYTES_HERE: &str = "This goes to this machine, where a proxy may listen, so the person \
                              has to allow it. Name the machine by its address, 127.0.0.1, to \
                              ask them. In Never ask they have to send it themselves.";

/// A second request in a body goes where nobody has looked, with what the
/// server behind it takes it for.
pub const HOLDS_ANOTHER: &str = "Its body can hold a second request, so the person has to look at \
                                 it, and in Never ask nobody does. Leave it in a Replay tab for \
                                 them to send, or ask them to choose another mode above the \
                                 conversation.";

/// Where a request goes.
#[derive(Clone, Debug)]
pub struct Destination {
    /// Its address alone.
    pub request: EditableRequest,
    pub target: Option<RequestTargetOverride>,
    /// All that goes there, as far as it is known now. It can have a position
    /// of an attack in it, and be no request yet.
    pub says: EditableRequest,
}

impl Destination {
    fn new(scheme: &str, host: &str, target: Option<RequestTargetOverride>) -> Self {
        let request = EditableRequest {
            scheme: scheme.to_string(),
            host: host.to_string(),
            method: "GET".to_string(),
            path: "/".to_string(),
            headers: Vec::new(),
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        Self {
            says: request.clone(),
            request,
            target,
        }
    }

    /// Where bytes go that are no HTTP request.
    fn port(host: &str, port: impl std::fmt::Display) -> Self {
        let host = match host.contains(':') && !host.starts_with('[') {
            true => format!("[{host}]"),
            false => host.to_string(),
        };
        Self::new("http", &format!("{host}:{port}"), None)
    }

    /// Every place `request` names: a Host header, or a target that is a URL,
    /// can lead elsewhere than the address does.
    fn all(request: &EditableRequest, target: Option<&RequestTargetOverride>) -> Vec<Self> {
        let named = request.named_hosts();
        let mut hosts = vec![request.host.trim()];
        hosts.extend(named.filter(|host| !host.eq_ignore_ascii_case(request.host.trim())));
        let to = |host| {
            let mut to = Self::new(&request.scheme, host, target.cloned());
            to.says = request.clone();
            to
        };
        hosts.into_iter().map(to).collect()
    }

    /// Whether a host is known only once the requests go out. Nobody has
    /// looked at where they go then.
    fn is_filled_in(&self) -> bool {
        let target = self.target.iter().map(|target| target.host.as_str());
        [self.request.host.as_str()]
            .into_iter()
            .chain(target)
            .any(|host| {
                ["§", "$payload$", "{{"]
                    .iter()
                    .any(|mark| host.contains(mark))
            })
    }

    pub fn url(url: &str) -> Result<Self, String> {
        let parsed = url::Url::parse(url).map_err(|_| format!("{url} is not a URL"))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| format!("{url} names no host"))?;
        let host = match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        };
        let mut to = Self::new(parsed.scheme(), &host, None);
        to.says.path = url.to_string();
        Ok(to)
    }

    /// The origin of it, as `drive::origin` writes one.
    fn origin(&self) -> String {
        format!("{}://{}", self.request.scheme, self.request.host)
    }

    pub(super) fn outgoing(&self) -> Outgoing {
        Outgoing::new(&self.request, self.target.as_ref())
    }
}

/// The same question, for the look at it after the person has answered.
impl PartialEq for Act {
    fn eq(&self, other: &Self) -> bool {
        (&self.title, &self.detail, &self.pages, &self.reads)
            == (&other.title, &other.detail, &other.pages, &other.reads)
    }
}

impl Act {
    fn asks(title: impl Into<String>, button: &'static str, done: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            button,
            done: done.into(),
            ..Self::default()
        }
    }

    fn free(done: impl Into<String>) -> Self {
        Self {
            done: done.into(),
            ..Self::default()
        }
    }

    /// Says on the card as whom its requests go out. The detail is within
    /// `DETAIL`, and another cut would take its end off.
    pub fn sent_as(&mut self, sign_ins: &SignIns) {
        let whom = |to: &Destination| {
            let place = sign_ins::place(&to.request, to.target.as_ref()).ok()?;
            // Its browser can get a newer token while the person reads the card.
            sign_ins.had(&to.says.headers, &place)
        };
        let mut names = self.signed_in.clone();
        names.extend(self.sends.iter().filter_map(whom));
        if !names.is_empty() && !self.says_whom {
            let names: Vec<_> = names.into_iter().collect();
            self.detail = format!("As {}\n{}", names.join(", "), self.detail);
        }
    }

    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = cut(&detail.into(), DETAIL);
        self
    }

    fn on(mut self, screen: &'static str) -> Self {
        self.screen = Some(screen);
        self
    }

    fn risky(mut self) -> Self {
        self.risky = true;
        self
    }

    fn reading(mut self, reads: Value) -> Self {
        self.reads = reads;
        self
    }

    fn again(mut self, about: &'static str) -> Self {
        self.again = Some(about);
        self
    }

    fn sending(mut self, sends: Vec<Destination>) -> Self {
        self.sends = sends;
        self
    }

    fn holding_another(mut self) -> Self {
        self.always_asks = true;
        self.risky = true;
        self.needs_person = Some(HOLDS_ANOTHER);
        self.detail = format!("The body can hold a second request.\n{}", self.detail);
        self
    }

    /// Sends bytes of the agent's own to `to`.
    async fn sending_bytes(mut self, session: &SessionContext, to: Destination) -> Self {
        let proxy = session.runtime.upstream_proxy().await;
        // Not an address: refused later, where all that is sent is looked at.
        let here = leads_to_this_machine(&proxy, &to.request, None, false).await;
        if here.unwrap_or(true) {
            self.always_asks = true;
            self.risky = true;
            self.needs_person = Some(BYTES_HERE);
        }
        self.bytes = true;
        self.sending(vec![to])
    }

    /// The origins that a round in the browser may act on.
    pub fn origins(&self) -> Vec<String> {
        self.sends.iter().map(Destination::origin).collect()
    }

    /// Whether the person has to let it through where the mode does not.
    pub fn needs_asking(&self) -> bool {
        !self.title.is_empty()
    }
}

/// A text in `longest` characters, which say how much of it is not there: the
/// person lets all of it through.
fn cut(text: &str, longest: usize) -> String {
    if text.chars().nth(longest).is_none() {
        return text.to_string();
    }
    let says = |end: usize| {
        let (shown, rest) = text.split_at(end);
        let count = rest.chars().count();
        let begins_a_line = usize::from(shown.ends_with('\n'));
        match rest.trim_end().matches('\n').count() + begins_a_line {
            0 => format!("… and {}", count_of(count, "more character")),
            lines => format!(
                "…\nand {}, {}",
                count_of(lines, "more line"),
                count_of(count, "character")
            ),
        }
    };
    // It is never longer than where all of the text is left out.
    let room = longest.saturating_sub(says(0).chars().count());
    let end = text.char_indices().nth(room).map_or(0, |(end, _)| end);
    format!("{}{}", &text[..end], says(end))
}

/// A name, or what the panel says about something: nothing is sent of it.
fn short(text: &str, longest: usize) -> String {
    match text.char_indices().nth(longest) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

fn read<T: for<'a> Deserialize<'a>>(body: &Value) -> Result<T, String> {
    serde_json::from_value(body.clone()).map_err(|error| error.to_string())
}

fn text<'a>(body: &'a Value, field: &str) -> &'a str {
    body[field].as_str().unwrap_or_default().trim()
}

/// What a value is called, from its name in the API.
fn words(name: &str) -> String {
    let mut words = name.replace('_', " ");
    if let Some(first) = words.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    words
}

fn shown(value: &Value) -> String {
    match value {
        Value::Bool(true) => "on".to_string(),
        Value::Bool(false) => "off".to_string(),
        Value::String(text) => text.clone(),
        Value::Array(items) if items.iter().all(|item| !item.is_object()) => {
            let items: Vec<_> = items.iter().map(shown).collect();
            items.join(", ")
        }
        Value::Object(fields) => {
            let fields: Vec<_> = fields
                .iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(name, value)| match secret(name) && value != "" {
                    true => format!("{}: (set)", words(name).to_lowercase()),
                    false => format!("{}: {}", words(name).to_lowercase(), shown(value)),
                })
                .collect();
            fields.join(", ")
        }
        value => value.to_string(),
    }
}

/// Whether a setting of this name is one to keep off the screen.
pub fn secret(name: &str) -> bool {
    matches!(name, "password" | "token" | "oast_token")
}

/// Every field of a call, for a change that has no words of its own.
fn fields(body: &Value) -> String {
    let lines = field_lines(body).into_iter();
    lines.map(|line| cut(&line, LINE) + "\n").collect()
}

/// The same as they are: cut before they are compared, two can look alike.
fn field_lines(body: &Value) -> Vec<String> {
    body.as_object()
        .into_iter()
        .flatten()
        .filter(|(name, value)| {
            !value.is_null()
                // What the caller had read, for the server to compare.
                && !name.starts_with("expected_")
                && name.as_str() != "session_id"
        })
        .map(|(name, value)| match secret(name) && value != "" {
            true => format!("{}: (set)", words(name)),
            false => format!("{}: {}", words(name), shown(value)),
        })
        .collect()
}

/// What a list gets and loses.
fn difference(now: &[String], next: &Value, about: &str) -> String {
    let Some(next) = next.as_array() else {
        return String::new();
    };
    let next: Vec<_> = next.iter().filter_map(Value::as_str).collect();
    let gone = now.iter().filter(|host| !next.contains(&host.as_str()));
    let new = next
        .iter()
        .filter(|host| !now.iter().any(|had| had == *host));
    gone.map(|host| format!("− {}{about}\n", cut(host, LINE)))
        .chain(new.map(|host| format!("+ {}{about}\n", cut(host, LINE))))
        .collect()
}

/// What Connect elsewhere loses, and all that it is then: the first entry for a
/// host counts, so their order does too.
fn elsewhere_lines(now: &[ConnectElsewhere], next: &[ConnectElsewhere]) -> String {
    let line = |mark, ConnectElsewhere { host, server }: &ConnectElsewhere| {
        let (host, server) = (cut(host, LINE), cut(server, LINE));
        format!("{mark} Connect elsewhere: {host} → {server}\n")
    };
    let gone = now.iter().filter(|entry| !next.contains(entry));
    let gone = gone.map(|entry| line("−", entry));
    let next = next.iter().map(|entry| match now.contains(entry) {
        true => line(" ", entry),
        false => line("+", entry),
    });
    gone.chain(next).collect()
}

fn listener_lines(listener: &Value) -> Vec<String> {
    let mut flat = listener["settings"].clone();
    let clients = flat["allowed_clients"].take();
    flat["enabled"] = listener["enabled"].clone();
    let mut lines = field_lines(&flat);
    let clients = clients.as_array().into_iter().flatten();
    lines.extend(clients.map(|client| format!("Allowed client: {}", shown(client))));
    lines
}

/// The card of a switch, in the name the screen has for it.
fn switch(what: &str, body: &Value) -> Act {
    let on = short(&shown(&body["enabled"]), 80);
    Act::asks(
        format!("Turn {what} {on}?"),
        "Apply",
        format!("Turned {what} {on}"),
    )
}

/// The templates a call names, by id or by what they have in common. Of the two
/// its route takes the filter, and all that has it: no page of the list.
fn templates(body: &Value) -> String {
    let mut filter = body["filter"].clone();
    let Some(fields) = filter.as_object_mut() else {
        return cut(&shown(&body["ids"]), VALUE);
    };
    for name in ["limit", "offset", "sort", "direction"] {
        fields.remove(name);
    }
    fields.retain(|_, value| value != "");
    match shown(&filter) {
        nothing if nothing.is_empty() => "Every template".to_string(),
        filter => cut(&filter, VALUE),
    }
}

/// What the passive scan is set to, a line for each rule.
fn scanner_lines(config: &Value) -> Vec<String> {
    let mut lines = vec![format!("Passive scan: {}", shown(&config["enabled"]))];
    lines.extend(field_lines(&config["rules"]));
    for rule in config["custom_rules"].as_array().into_iter().flatten() {
        let off = if rule["enabled"] == false {
            " (off)"
        } else {
            ""
        };
        let [name, target, header, pattern, severity] =
            ["name", "target", "header_name", "pattern", "severity"]
                .map(|field| rule[field].as_str().unwrap_or_default());
        let place = format!("{} {header}", target.replace('_', " "));
        let place = place.trim();
        lines.push(format!("“{name}” in {place}: {pattern} ({severity}){off}"));
    }
    lines
}

/// On the card that turns an Intercept off.
const LETS_GO: &str = "Everything held now is forwarded.";

/// `holds` is whether Intercept holds anything now.
fn settings(body: &Value, now: &RuntimeSettingsSnapshot, holds: bool) -> Act {
    let mut rest = body.clone();
    let mut scope = difference(&now.scope_patterns, &body["scope_patterns"], "");
    scope += &difference(
        &now.excluded_scope_patterns,
        &body["excluded_scope_patterns"],
        " (out of scope)",
    );
    if let Some(on) = body["block_out_of_scope"].as_bool() {
        if on != now.block_out_of_scope {
            scope += &format!("Block out-of-scope requests: {}\n", shown(&Value::Bool(on)));
        }
    }
    let intercept = body["intercept_enabled"].as_bool();
    let mut names_scope = false;
    if let Some(fields) = rest.as_object_mut() {
        for name in [
            "scope_patterns",
            "excluded_scope_patterns",
            "block_out_of_scope",
        ] {
            names_scope |= fields.remove(name).is_some_and(|value| !value.is_null());
        }
        fields.remove("intercept_enabled");
    }
    let entries = Vec::<ConnectElsewhere>::deserialize(&body["connect_elsewhere"]);
    let mut others = String::new();
    if let Ok(entries) = &entries {
        others = elsewhere_lines(&now.connect_elsewhere, entries);
        rest["connect_elsewhere"].take();
    }
    others += &fields(&rest);
    let mut set = body.as_object().into_iter().flatten();
    let elsewhere = set.any(|(name, value)| {
        let names = ["upstream_", "oast_", "connect_elsewhere"];
        !value.is_null() && names.iter().any(|start| name.starts_with(start))
    });
    let risky = !scope.is_empty() || elsewhere;
    let mut act = match (names_scope, intercept, others.is_empty()) {
        (true, None, true) if scope.is_empty() => Act::free(""),
        (true, None, true) => {
            let emptied = body["scope_patterns"].as_array().is_some_and(Vec::is_empty)
                && !now.scope_patterns.is_empty();
            if emptied {
                scope += "Every host counts as in scope then.\n";
            }
            Act::asks("Change Scope?", "Apply", "Changed Scope")
                .detail(scope)
                .on("scope")
        }
        (false, Some(on), true) => {
            let word = shown(&Value::Bool(on));
            let act = Act::asks(
                format!("Turn Intercept {word}?"),
                "Apply",
                format!("Turned Intercept {word}"),
            )
            .on("intercept");
            match !on && holds {
                true => act.detail(LETS_GO).again(HELD),
                false => act.again("Intercept"),
            }
        }
        _ => {
            let intercept = intercept.map_or(String::new(), |on| {
                format!("Intercept: {}\n", shown(&Value::Bool(on)))
            });
            Act::asks("Change the Capture settings?", "Apply", "Changed Settings")
                .detail(scope + &intercept + &others)
                .on("capture-settings")
        }
    };
    act.risky = risky;
    // The address of a chain can be `socks5h`, which no request goes to.
    let servers = [&body["upstream_proxy"]["url"], &body["oast_server_url"]];
    let servers = servers.map(|url| url::Url::parse(url.as_str()?).ok());
    act.through = servers
        .iter()
        .flatten()
        .filter_map(|url| Some((url.host_str()?, url.port_or_known_default()?)))
        .map(|(host, port)| Destination::port(host, port))
        .collect();
    // One without a port gets that of the request, and is looked at with it.
    let servers = entries
        .iter()
        .flatten()
        .filter_map(ConnectElsewhere::server);
    act.through
        .extend(servers.filter_map(|(host, port)| Some(Destination::port(&host, port?))));
    act
}

/// The whole rule: two of them are compared by it.
fn rule_line(rule: &MatchReplaceRule) -> String {
    let name = |value: Value| value.as_str().unwrap_or_default().replace('_', " ");
    let place = [
        name(serde_json::to_value(&rule.scope).unwrap_or_default()),
        match rule.adds_header() {
            true => "new header".to_string(),
            false => name(serde_json::to_value(&rule.target).unwrap_or_default()),
        },
    ]
    .join(" ");
    let at = address(&rule.host_pattern, &rule.path_pattern).join(", ");
    let at = match rule.has_address() {
        true => format!(" at {at}"),
        false => String::new(),
    };
    let replace = match rule.replace.as_str() {
        "" => "(nothing)",
        replace => replace,
    };
    let mut line = format!(
        "{}{place}{at}: {}",
        match rule.description.trim() {
            "" => String::new(),
            description => format!("{description}, "),
        },
        match rule.annotation_only_enabled {
            // It marks what it finds and puts nothing in its place.
            Some(_) => rule.search.clone(),
            None if rule.adds_header() => replace.to_string(),
            None => format!("{} → {replace}", rule.search),
        }
    );
    if rule.regex {
        line += " (regex)";
    }
    if rule.case_sensitive {
        line += " (case-sensitive)";
    }
    if let Some(note) = &rule.annotation_note {
        line += &format!(" (note: {note})");
    }
    if let Some(color) = &rule.annotation_color {
        line += &format!(" ({color})");
    }
    if !rule.is_used_everywhere() {
        line += &format!(" (used in {})", places(rule));
    }
    if !rule.is_enabled() {
        line += " (off)";
    }
    line
}

/// Where a rule is used, in the words of its editor.
fn places(rule: &MatchReplaceRule) -> String {
    let places = UsedIn::ALL.iter().filter(|place| {
        let used = rule.used_in.as_ref();
        used.is_none_or(|used| used.contains(place))
    });
    places
        .map(|place| format!("{place:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What a card says of a script beside its code.
fn script_line(rule: &MatchReplaceRule) -> String {
    let name = cut(rule.description.trim(), VALUE).replace(['\r', '\n'], " ");
    let mut parts = vec![format!("Script {name}").trim_end().to_string()];
    parts.extend(address(&rule.host_pattern, &rule.path_pattern));
    let mut line = format!("{}, used in {}", parts.join(", "), places(rule));
    if let Some(note) = &rule.annotation_note {
        line += &format!(" (note: {note})");
    }
    if let Some(color) = &rule.annotation_color {
        line += &format!(" ({color})");
    }
    if !rule.is_enabled() {
        line += " (off)";
    }
    line
}

/// A script that is new, gone or changed, with all of its code where that changed or
/// begins to run: the person says yes to what it does.
fn script_change(had: Option<&MatchReplaceRule>, has: Option<&MatchReplaceRule>) -> String {
    let [was, is] = [had, has].map(|rule| rule.map(script_line));
    let mut detail = match (was, is) {
        (Some(was), Some(is)) if was == is => format!("  {is}\n"),
        (was, is) => {
            let was = was.map(|line| format!("− {line}\n"));
            let is = is.map(|line| format!("+ {line}\n"));
            was.unwrap_or_default() + &is.unwrap_or_default()
        }
    };
    let runs = |rule: Option<&MatchReplaceRule>| rule.is_some_and(MatchReplaceRule::is_enabled);
    let [was, is] = [had, has].map(|rule| rule.map(|rule| &*rule.replace));
    if was == is && (runs(had) || !runs(has)) {
        return detail;
    }
    let [was, is] = [was, is].map(|code| code.unwrap_or_default().lines().collect::<Vec<_>>());
    let begins = was.iter().zip(&is).take_while(|(was, is)| was == is);
    let begins = begins.count();
    let (out, new) = (&was[begins..], &is[begins..]);
    let ends = out.iter().rev().zip(new.iter().rev());
    let ends = ends.take_while(|(was, is)| was == is).count();
    for (mark, lines) in [
        (" ", &is[..begins]),
        ("−", &out[..out.len() - ends]),
        ("+", &new[..new.len() - ends]),
        (" ", &new[new.len() - ends..]),
    ] {
        detail.extend(lines.iter().map(|line| format!("{mark} {}\n", seen(line))));
    }
    detail
}

/// A line of code with what nobody sees in it, such as a letter that turns the rest
/// of the line round on the screen, or one that ends it for JavaScript alone.
fn seen(line: &str) -> String {
    let is_hidden = |letter: char| {
        letter.is_control() && letter != '\t'
            || matches!(letter, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}'
                | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e0fff}')
    };
    let letters = line.chars().map(|letter| match is_hidden(letter) {
        true => letter.escape_unicode().to_string(),
        false => letter.to_string(),
    });
    letters.collect()
}

/// The host and the path that a rule is for.
fn address(host: &str, path: &str) -> Vec<String> {
    let mut parts = vec![match host {
        "" => "any host".to_string(),
        host => host.to_string(),
    }];
    if !path.is_empty() {
        parts.push(format!("path with {path}"));
    }
    parts
}

fn intercept_rule_line(rule: &InterceptRule) -> String {
    let mut parts = vec![match rule.scope {
        InterceptScope::Request => "Requests".to_string(),
        InterceptScope::Response => "Responses".to_string(),
        InterceptScope::Both => "Requests and responses".to_string(),
    }];
    parts.push(match rule.method_filter.join(" ") {
        methods if methods.is_empty() => "any method".to_string(),
        methods => cut(&methods, VALUE),
    });
    parts.extend(address(
        &cut(&rule.host_pattern, VALUE),
        &cut(&rule.path_pattern, VALUE),
    ));
    let off = if rule.enabled { "" } else { " (off)" };
    format!("{}{off}", parts.join(", "))
}

/// What a card says of a new list of rules: the plain ones first, as their lines have an
/// end, and then each script with its code, of which nothing is cut.
fn rules(now: &[MatchReplaceRule], next: &[MatchReplaceRule]) -> String {
    let plain = |rules: &[MatchReplaceRule]| {
        let plain = rules.iter().filter(|rule| rule.script.is_none());
        plain.map(rule_line).collect::<Vec<_>>()
    };
    let mut detail = cut(
        &difference(&plain(now), &Value::from(plain(next)), ""),
        DETAIL,
    );
    let is_script = |rule: &&MatchReplaceRule| rule.script.is_some();
    let mut had: Vec<_> = now.iter().filter(is_script).collect();
    let mut new = String::new();
    for has in next.iter().filter(is_script) {
        let at = had.iter().position(|had| had.id == has.id);
        let had = at.map(|at| had.remove(at));
        if had.map(|had| json!(had)) != Some(json!(has)) {
            new += &script_change(had, Some(has));
        }
    }
    let gone = had.into_iter().map(|had| script_change(Some(had), None));
    detail.extend(gone);
    detail + &new
}

/// Texts for a card, without what signs in, as a card is kept with what was
/// said. The first bytes of each are its headers, as many as the number says.
async fn without_values(
    state: &AppState,
    session: &SessionContext,
    mut texts: Vec<(String, usize)>,
) -> Vec<String> {
    for (text, _) in &mut texts {
        // Zeros stand for what is hidden.
        *text = text.replace('\0', " ");
    }
    let all: Vec<_> = texts.iter().map(|(text, _)| &**text).collect();
    let unseen = state.unseen_in(session, &all.join("\n")).await;
    let shown = texts.iter().map(|(text, head)| unseen.blank(text, *head));
    shown.map(|text| printable(&text)).collect()
}

/// A request of Replay as `as_sent` has it, with its length where that is wrong.
fn as_replayed(sent: &AtOnceRequest) -> (String, usize) {
    let (request, target) = (&sent.request, sent.target.as_ref());
    let is_right = wrong_length_note(request).is_none();
    as_sent(request, target, None, is_right)
}

/// Such a text as a card shows it, `longest` of its body: each header has a line
/// there, so that none is behind what is cut off.
fn on_the_card(shown: &str, longest: usize) -> (String, String) {
    let (head, body) = shown.split_once("\n\n").unwrap_or((shown.trim_end(), ""));
    let (line, headers) = head.split_once('\n').unwrap_or((head, ""));
    let headers = headers
        .lines()
        .map(|header| format!("\n{}", cut(header, LINE)));
    let head = line.to_string() + &headers.collect::<String>();
    (head, cut(body, longest))
}

/// The bodies of requests for a card that has no other text of them.
async fn bodies<'a>(
    state: &AppState,
    session: &SessionContext,
    requests: impl Iterator<Item = &'a EditableRequest>,
) -> Vec<String> {
    // A query of GraphQL in the address says what the variables in the body are.
    let whole = |request: &EditableRequest| {
        let address = request.path.replace(['\r', '\n'], " ");
        let body = body_text(&request.body, &request.body_encoding);
        (format!("{address}\n{body}"), 0)
    };
    let shown = without_values(state, session, requests.map(whole).collect()).await;
    let body = |text: String| text.split_once('\n').unwrap_or_default().1.to_string();
    shown.into_iter().map(body).collect()
}

fn has_position(text: &str) -> bool {
    text.contains('§') || text.contains("$payload$")
}

fn body_text(body: &str, encoding: &BodyEncoding) -> String {
    match encoding {
        // One that holds a position is Base64 around it.
        BodyEncoding::Base64 if !has_position(body) => {
            let bytes = STANDARD.decode(body).unwrap_or_default();
            let count = count_of(bytes.len(), "byte");
            String::from_utf8(bytes).unwrap_or(format!("(binary, {count})"))
        }
        _ => body.to_string(),
    }
}

/// A request as it goes out: its first line, its headers and its body. The
/// number is how many of its bytes are headers.
fn as_sent(
    request: &EditableRequest,
    target: Option<&RequestTargetOverride>,
    http_version: Option<&str>,
    sets_length: bool,
) -> (String, usize) {
    let version = http_version.map_or(String::new(), |version| format!(" {version}"));
    // One line, so that the card can tell it from what follows.
    let line = line(request, target) + &version;
    let mut text = line.replace(['\r', '\n'], " ") + "\n";
    for HeaderRecord { name, value } in &request.headers {
        // The line has the one, and Sniper writes the other.
        let is_length = sets_length && name.eq_ignore_ascii_case("content-length");
        if is_length && !has_position(value) || name.eq_ignore_ascii_case("host") {
            continue;
        }
        text += &format!("{name}: {value}\n");
    }
    let head = text.len();
    let body = body_text(&request.body, &request.body_encoding);
    if !body.is_empty() {
        text += &format!("\n{body}");
    }
    (text, head)
}

/// Where a request goes. Its `Host` can name another place.
pub(crate) fn origin(request: &EditableRequest, target: Option<&RequestTargetOverride>) -> String {
    let to = Destination::new(&request.scheme, request.host.trim(), target.cloned());
    // One that has no address is not sent.
    goes_to(&to.request, to.target.as_ref())
        .unwrap_or_else(|_| format!("{}://{}", request.scheme, request.host))
}

/// The `Host` a request is sent with, where that is not the place it goes to.
fn other_host(request: &EditableRequest, target: Option<&RequestTargetOverride>) -> Option<String> {
    let place = origin(request, target);
    let scheme = place.split("://").next().unwrap_or_default();
    let named = request
        .headers
        .iter()
        .filter(|header| header.name.trim().eq_ignore_ascii_case("host"))
        .map(|header| header.value.trim())
        .filter(|host| origin(&Destination::new(scheme, host, None).request, None) != place);
    let named = named.collect::<Vec<_>>().join(", ");
    (!named.is_empty()).then(|| format!("Host: {}", cut(&named, 200)))
}

/// A request in one line.
pub(crate) fn line(request: &EditableRequest, target: Option<&RequestTargetOverride>) -> String {
    let place = origin(request, target);
    let host = other_host(request, target).map_or(String::new(), |host| format!(" ({host})"));
    let url = url_as_written(&place, &request.path);
    format!("{} {url}{host}", request.method)
}

/// An attack and a sequence read the address of a request from its `Host`, if
/// that names a server.
pub(crate) fn as_run(request: &EditableRequest) -> EditableRequest {
    let mut request = request.clone();
    let mut headers = request.headers.iter();
    let host = headers.find(|header| header.name.eq_ignore_ascii_case("host"));
    if let Some(host) = host.filter(|host| names_a_server(host.value.trim())) {
        request.host = host.value.trim().to_string();
    }
    request
}

async fn attack(state: &AppState, session: &SessionContext, body: &Value) -> Result<Act, String> {
    let mut attack: FuzzerAttackPayload = read(body)?;
    let payloads = attack.take_payloads()?;
    let options = FuzzerAttackOptions {
        attack_type: attack.attack_type,
        url_encode: attack.url_encode,
        concurrency: attack.concurrency,
        delay: attack.delay,
        stop_match: attack.stop_match,
        by_agent: true,
        unspaced: attack.unspaced,
    };
    let plan =
        plan_attack(&attack.template, payloads, &options).map_err(|error| error.to_string())?;
    let (request, target) = (&attack.template, attack.target.as_ref());
    let sends = Destination::all(request, target);
    if sends.iter().any(Destination::is_filled_in) {
        return Err("A payload would choose the host. Only the person can run that.".to_string());
    }
    let (count, origin) = (plan.requests.len(), origin(&as_run(request), target));
    let requests = if count == 1 { "request" } else { "requests" };
    let sets_length = state.ui_settings.snapshot().await.auto_content_length;
    // Refused at the send, so nobody is asked: every request, unless a payload
    // alone is what is wrong with one.
    if let Ok(samples) = plan.samples(request, options.url_encode, sets_length) {
        let mut refused = Vec::new();
        for sample in &samples {
            let checked = check_agent_ask(state, session, sample, target, false).await;
            refused.extend(checked.err());
        }
        if refused.len() == samples.len() {
            return Err(refused[0].to_string());
        }
    }
    let holds_another = plan.can_hold_another(request, sets_length);
    // Pitchfork's go together, one for each position.
    let payloads = plan.payloads.iter().map(|payloads| {
        let each: Vec<_> = payloads.iter().map(|value| value.as_ref()).collect();
        each.join(" + ")
    });
    let payloads: Vec<_> = payloads.collect();
    let many = payloads.len();
    let texts = vec![
        as_sent(
            &as_run(request),
            target,
            attack.http_version.as_deref(),
            sets_length,
        ),
        (payloads.join(", "), 0),
    ];
    let texts = without_values(state, session, texts).await;
    let (line, rest) = texts[0].split_once('\n').unwrap_or_default();
    let mut detail = format!(
        "{}\n\nPayloads ({many}): {}\n{}{} at a time\n\n",
        cut(line, LINE),
        cut(&texts[1], VALUE),
        plan.shortest.map_or(String::new(), |words| words + "\n"),
        options.concurrency,
    );
    // Last, so that no line of the body can pass for one of these.
    let room = DETAIL.saturating_sub(detail.chars().count());
    detail += &cut(rest.trim(), room);
    let mut act = Act::asks(
        format!("Send {count} Fuzzer {requests} to {origin}?"),
        "Run",
        format!("Started the Fuzzer: {count} {requests} to {origin}"),
    )
    .detail(detail.trim_end())
    .on("fuzzer")
    .sending(sends);
    act.holds_another = Some(holds_another);
    Ok(act)
}

pub(crate) fn step_line(at: usize, step: &SequenceStep) -> String {
    let request = as_run(&step.request);
    format!("{}. {}", at + 1, line(&request, step.target.as_ref()))
}

/// What is different in a sequence, step by step.
fn changed_steps(now: &SequenceDefinition, next: &SequenceDefinition) -> String {
    let lines = |of: &SequenceDefinition| -> Vec<String> {
        let steps = of.steps.iter().enumerate();
        steps.map(|(at, step)| step_line(at, step)).collect()
    };
    let (had, has) = (lines(now), lines(next));
    let mut detail = difference(&had, &Value::from(has.clone()), "");
    for (at, (old, new)) in now.steps.iter().zip(&next.steps).enumerate() {
        if had[at] != has[at] {
            continue;
        }
        let (old, new) = (json!(old), json!(new));
        let differs = |of: &[&str]| {
            let part = |step: &Value| of.iter().fold(step.clone(), |it, name| it[*name].clone());
            part(&old) != part(&new)
        };
        let parts: Vec<_> = [
            (&["label"][..], "name"),
            (&["request", "headers"], "headers"),
            (&["request", "body"], "body"),
            (&["request_text"], "text"),
            (&["target"], "target"),
            (&["http_version"], "HTTP version"),
            (&["extractions"], "what it takes from the response"),
        ]
        .into_iter()
        .filter_map(|(of, name)| differs(of).then_some(name))
        .collect();
        if !parts.is_empty() {
            detail += &format!("{}: {}\n", cut(&had[at], LINE), parts.join(", "));
        }
    }
    detail
}

async fn sequence(
    state: &AppState,
    session: &SessionContext,
    definition: &SequenceDefinition,
) -> Result<Act, String> {
    let sets_length = state.ui_settings.snapshot().await.auto_content_length;
    let (mut sends, mut texts) = (Vec::new(), Vec::new());
    let mut holds_another = false;
    for (at, step) in definition.steps.iter().enumerate() {
        let (request, target) = (&step.request, step.target.as_ref());
        let to = Destination::all(request, target);
        if to.iter().any(Destination::is_filled_in) {
            return Err(format!(
                "Step {} takes its host from a response. Only the person can run that.",
                at + 1
            ));
        }
        sends.extend(to);
        // What is refused at the send brings up no card. One that a response
        // fills in is not known yet.
        if !json!(request).to_string().contains("{{") {
            let mut goes = as_run(request);
            if sets_length {
                goes.normalize_content_length();
            }
            let checked = check_agent_ask(state, session, &goes, target, false).await;
            checked.map_err(|why| format!("Step {}: {why}", at + 1))?;
        }
        let varies = request.body.contains("{{");
        holds_another |= can_hold_another_filled_in(request, varies, sets_length);
        texts.push(as_sent(
            &as_run(request),
            target,
            step.http_version.as_deref(),
            sets_length,
        ));
    }
    let texts = without_values(state, session, texts).await;
    let steps = definition.steps.iter().zip(&texts).enumerate();
    let steps = steps.map(|(at, (step, text))| {
        let (line, rest) = text.split_once('\n').unwrap_or_default();
        let mut head = format!("{}. {}\n", at + 1, cut(line, LINE));
        let takes = step.extractions.iter().map(|it| &*it.variable_name);
        let takes: Vec<_> = takes.collect();
        if !takes.is_empty() {
            head += &format!("Takes: {}\n", cut(&takes.join(", "), VALUE));
        }
        (head, rest.trim())
    });
    let steps: Vec<_> = steps.collect();
    // Where each step goes comes first. What is left is for the rest of them.
    let count = |text: &str| text.chars().count();
    let heads = steps.iter().map(|(head, _)| count(head) + 2);
    let mut room = DETAIL.saturating_sub(heads.sum());
    let rests: usize = steps.iter().map(|(_, rest)| count(rest)).sum();
    let shows = rests <= room || room / steps.len() >= 60;
    let mut detail = match shows {
        true => String::new(),
        false => {
            let rests = count_of(rests, "character");
            format!("The headers and bodies are not shown, {rests}\n")
        }
    };
    for (at, (head, rest)) in steps.iter().enumerate() {
        detail += head;
        if shows && !rest.is_empty() {
            let rest = cut(rest, room / (steps.len() - at));
            room -= count(&rest).min(room);
            detail += &format!("{rest}\n\n");
        }
    }
    let name = short(&definition.name, 80);
    let count = definition.steps.len();
    let requests = if count == 1 { "request" } else { "requests" };
    let mut act = Act::asks(
        format!("Run the sequence “{name}”, {count} {requests}?"),
        "Run",
        format!("Ran the sequence “{name}”"),
    )
    .detail(detail.trim_end())
    .on("sequence")
    .reading(json!(definition))
    .sending(sends);
    act.holds_another = Some(holds_another);
    Ok(act)
}

/// The requests of a finding, sent again to look whether it is still there.
async fn recheck(state: &AppState, session: &SessionContext, plan: &Plan) -> Result<Act, String> {
    if let Some(why) = plan.refuses(true) {
        return Err(why);
    }
    let title = short(plan.finding.title_now(), 80);
    let asks = |count: usize| {
        let requests = if count == 1 { "request" } else { "requests" };
        format!("Send {count} {requests} to check “{title}”?")
    };
    if let Some(steps) = &plan.steps {
        let mut act = sequence(state, session, &steps.definition).await?;
        act.title = asks(steps.definition.steps.len());
        act.button = "Send";
        act.done = format!("Checked the finding “{title}”");
        act.record_id = Some(plan.finding.record_id);
        return Ok(act.on("findings"));
    }
    // Often the two are one request, and only who sends it is different.
    let whom = |it: &Going| match &it.sign_in {
        Some(name) => format!(", as {name}"),
        None if says_who(&it.request.headers) => ", with an unsaved sign-in".to_string(),
        None => ", signed out".to_string(),
    };
    let control = plan.control.as_ref();
    let says_whom = control.is_some_and(|control| whom(control) != whom(&plan.attack));
    let attack = (&plan.attack, plan.times, "");
    let control = control.map(|it| (it, 1, ", the control"));
    let signed = plan.signed.as_ref();
    let signed = signed.map(|it| match plan.is_other_site() {
        true => (it, 2, ", as it is"),
        false => (it, 1, ", with the signed token if that is refused"),
    });
    let all = || std::iter::once(attack).chain(control).chain(signed);
    let bodies = bodies(state, session, all().map(|(it, ..)| &it.request)).await;
    let (mut detail, mut sends) = (String::new(), Vec::new());
    for ((going, times, what), body) in all().zip(&bodies) {
        let request = &going.request;
        let line = cut(&line(request, None), LINE);
        let whom = says_whom.then(|| whom(going)).unwrap_or_default();
        detail += &format!("{times} × {line}{what}{whom}\n");
        if !body.is_empty() {
            detail += &format!("{}\n", cut(body, VALUE));
        }
        sends.extend(Destination::all(request, None));
    }
    let mut act = Act::asks(
        asks(all().map(|(_, times, _)| times).sum()),
        "Send",
        format!("Checked the finding “{title}”"),
    )
    .detail(detail.trim_end())
    .on("findings")
    .reading(plan.reads())
    .sending(sends);
    act.record_id = Some(plan.finding.record_id);
    act.says_whom = says_whom;
    let going = std::iter::once(&plan.attack).chain(&plan.control);
    act.signed_in = going.filter_map(|it| it.sign_in.clone()).collect();
    Ok(act)
}

async fn scan(
    state: &AppState,
    session: &Arc<SessionContext>,
    body: &Value,
) -> Result<Act, String> {
    let scan: StartScan = read(body)?;
    if scan.preview {
        return Ok(Act::free(""));
    }
    scan.check(&state.templates, session).await?;
    let sends = scan
        .targets
        .iter()
        .map(|target| Destination::url(target))
        .collect::<Result<Vec<_>, _>>()?;
    let targets = scan.targets.join(", ");
    let fits = targets.chars().count() <= VALUE;
    let templates = match scan.ids.is_empty() {
        true => format!("Templates: {}", templates(body)),
        false => {
            let ids = scan.ids.join(", ");
            format!("Templates ({}): {}", scan.ids.len(), cut(&ids, VALUE))
        }
    };
    let mut detail = format!(
        "{templates}\nAt most {} requests, {} a second",
        scan.max_requests, scan.rate
    );
    if !scan.allow_risks.is_empty() {
        detail += &format!("\nAllowed risks: {}", scan.allow_risks.join(", "));
    }
    if !fits {
        detail += &format!("\n{}", scan.targets.join("\n"));
    }
    let mut act = Act::asks(
        match fits {
            true => format!("Scan {targets}?"),
            false => format!("Scan {}?", count_of(scan.targets.len(), "target")),
        },
        "Scan",
        format!("Started a scan of {}", short(&targets, 200)),
    )
    .detail(detail)
    .on("scan")
    .reading(scan.reads(&state.templates))
    .sending(sends);
    act.always_asks = true;
    Ok(act)
}

/// Where requests that go out at the same moment go.
pub(crate) fn origins(requests: &[AtOnceRequest]) -> String {
    let to = requests.iter();
    let to = to.map(|it| origin(&it.request, it.target.as_ref()));
    let to: BTreeSet<_> = to.collect();
    to.into_iter().collect::<Vec<_>>().join(", ")
}

/// The text of each of these requests, without the headers that all of them
/// have, and one of those.
fn at_once_texts(requests: &[AtOnceRequest]) -> Vec<(String, usize)> {
    let is_of_all = |header: &HeaderRecord| {
        let of_each = ["host", "content-length"];
        let has = |other: &AtOnceRequest| other.request.headers.contains(header);
        requests.len() > 1
            && !of_each.contains(&&*header.name.to_lowercase())
            && requests.iter().all(has)
    };
    let mut texts: Vec<_> = requests
        .iter()
        .map(|sent| {
            let mut sent = sent.clone();
            sent.request.headers.retain(|header| !is_of_all(header));
            as_replayed(&sent)
        })
        .collect();
    let headers = requests.iter().take(1).flat_map(|it| &it.request.headers);
    let headers = headers.filter(|header| is_of_all(header));
    let of_all: String = headers
        .map(|HeaderRecord { name, value }| format!("\n{name}: {value}"))
        .collect();
    let head = of_all.len();
    texts.push((of_all, head));
    texts
}

/// One card for requests that go out at the same moment, whose texts these are.
fn at_once(asked: &AtOncePayload, texts: &[String]) -> Result<Act, String> {
    let count = asked.sends()?.len();
    let to = origins(&asked.requests);
    let many = asked.requests.len();
    let (mut detail, between) = match many {
        1 => (format!("{count} × "), "\n\n"),
        _ => (String::new(), "\n"),
    };
    let (of_all, texts) = texts.split_last().expect("one more than the requests");
    for text in texts {
        let (head, body) = on_the_card(text, VALUE.min(DETAIL / 2 / many));
        detail += &head;
        if !body.is_empty() {
            detail += &format!("{between}{body}");
        }
        detail += "\n";
    }
    if !of_all.is_empty() {
        detail += &format!("Each with:{}", on_the_card(of_all, 0).0);
    }
    // One that is cut out could be of any kind.
    if many > 1 && detail.chars().count() > DETAIL {
        return Err("These are more than a card can show. Send fewer.".to_string());
    }
    let sends = asked.requests.iter();
    let sends = sends.flat_map(|sent| Destination::all(&sent.request, sent.target.as_ref()));
    Ok(Act::asks(
        format!("Send {count} requests at the same moment to {to}?"),
        "Send",
        // How many went is known when they went: the route says it.
        String::new(),
    )
    .detail(detail.trim_end())
    .on("replay")
    .sending(sends.collect()))
}

async fn send_at_once(
    state: &AppState,
    session: &SessionContext,
    asked: &AtOncePayload,
) -> Result<Act, String> {
    for AtOnceRequest {
        request, target, ..
    } in &asked.requests
    {
        let checked = check_agent_ask(state, session, request, target.as_ref(), false);
        checked.await.map_err(|why| why.to_string())?;
    }
    let texts = at_once_texts(&asked.requests);
    at_once(asked, &without_values(state, session, texts).await)
}

/// The same card, for requests that go between looks at one page.
async fn look_at_once(
    state: &AppState,
    session: &SessionContext,
    body: &Value,
) -> Result<Act, String> {
    let asked: LookAtOnce = read(body)?;
    if asked.preview {
        return Ok(Act::free(""));
    }
    let plan = asked.plan(session, state).await?;
    let mut act = send_at_once(state, session, &asked.sends).await?;
    let looks = plan.look.line(&plan.place, |it| cut(it, VALUE));
    act.detail += &format!("\n\n{looks}, twice before and once after");
    act.sends.push(Destination::url(&plan.place)?);
    Ok(act.reading(plan.reads()))
}

/// One card for all that a check of access sends.
async fn access(state: &AppState, session: &SessionContext, body: &Value) -> Result<Act, String> {
    let check: StartCheck = read(body)?;
    if check.preview {
        return Ok(Act::free(""));
    }
    // What is outside Scope is not in it.
    let plan = check.plan(session, state).await?;
    let places = plan.places();
    let sends = places.iter().map(|place| Destination::url(place));
    let sends = sends.collect::<Result<Vec<_>, _>>()?;
    let hosts = match &*places {
        [place] => place.clone(),
        many => count_of(many.len(), "host"),
    };
    let mut whom = plan.accounts();
    whom.extend(check.signed_out.then(|| "signed out".to_string()));
    let mut detail = format!(
        "{}{} in all, GET, HEAD and GraphQL queries: {} as captured, and as {}",
        if check.through_cache { "At most " } else { "" },
        count_of(check.planned(&plan), "request"),
        count_of(plan.endpoints.len(), "endpoint"),
        whom.join(", "),
    );
    if check.through_cache {
        detail += "\nThrough a cache too: leaves copies of the pages in the cache";
    }
    if places.len() > 1 {
        detail += &format!("\n{}", places.join("\n"));
    }
    // A filter picks them, so the person may know none of those that are cut.
    if detail.chars().count() > DETAIL {
        return Err(format!(
            "These are {hosts}, more than a card can name. Choose fewer hosts."
        ));
    }
    let mut act = Act::asks(
        format!("Check access at {hosts}?"),
        "Check",
        format!("Started a check of access at {hosts}"),
    )
    .detail(detail)
    .on("access")
    .reading(plan.reads())
    .sending(sends);
    act.always_asks = true;
    // The next to know the address can read them.
    Ok(if check.through_cache {
        act.risky()
    } else {
        act
    })
}

/// The card for the one write of Check change, and the GET around it.
async fn change(state: &AppState, session: &SessionContext, body: &Value) -> Result<Act, String> {
    let asked: CheckChange = read(body)?;
    if asked.preview {
        return Ok(Act::free(""));
    }
    let mut plan = asked.plan(session, state, true).await?;
    // The other site has another name each time, and the card has to say the same
    // after the yes, or nothing goes out.
    let headers = plan.write.request.headers.iter_mut();
    for origin in headers.filter(|it| it.name.eq_ignore_ascii_case("origin")) {
        let mut names = origin.value.split(|it: char| !it.is_ascii_alphanumeric());
        if let Some(name) = names.find(|it| has_random_name(it)) {
            origin.value = origin.value.replace(name, "k…");
        }
    }
    let look = plan.looks.first().ok_or(NO_LOOK)?;
    let to = origin(&asked.request, asked.target.as_ref());
    let whom = match (&asked.account, asked.signed_out) {
        (Some(name), _) => format!(" as {name}"),
        (None, true) => " signed out".to_string(),
        (None, false) if asked.another_site => " as a page of another site".to_string(),
        (None, false) => String::new(),
    };
    let left = match plan.left_out() {
        Some(name) => {
            let shown = without_values(state, session, vec![(name.to_string(), 0)]).await;
            format!(" without {}", short(&shown[0], 80))
        }
        None => String::new(),
    };
    let whom = format!("{whom}{left}");
    // The write as it goes out, so that the card names who it signs in.
    let shown = without_values(state, session, vec![as_replayed(&plan.write)]).await;
    let (head, body) = on_the_card(&shown[0], VALUE);
    let write = head.lines().next().unwrap_or_default();
    let mut detail = format!("{head}\n\n");
    if !body.is_empty() {
        detail += &format!("{body}\n\n");
    }
    // The end of a long body is not on the card, and they are there.
    if !asked.also.is_empty() {
        let fields = Value::from(asked.also.clone()).to_string();
        let shown = without_values(state, session, vec![(fields, 0)]).await;
        detail += &format!("Also sends {}\n\n", cut(&shown[0], VALUE));
    }
    if let Some(goes) = plan.goes() {
        let shown = without_values(state, session, vec![(goes, 0)]).await;
        detail += &format!("{}\n\n", cut(&shown[0], LINE));
    }
    detail += &look.line(&plan.place, |it| cut(it, VALUE));
    detail += ", twice before and at most twice after";
    let mut sends = Destination::all(&plan.write.request, asked.target.as_ref());
    sends.push(Destination::url(&plan.place)?);
    let mut act = Act::asks(
        format!("Change data at {to}{whom}?"),
        "Send",
        format!("Checked whether {} changes data{whom}", short(write, 200)),
    )
    .detail(detail)
    .on("replay")
    .reading(plan.reads())
    .sending(sends)
    .risky();
    act.always_asks = true;
    Ok(act)
}

/// One card for all the ways that a refused request goes out in.
async fn around(state: &AppState, session: &SessionContext, body: &Value) -> Result<Act, String> {
    let asked: TryAround = read(body)?;
    if asked.preview {
        return Ok(Act::free(""));
    }
    let plan = asked.plan(session, state).await?;
    let refused = line(&plan.refused.request, None);
    let mut act = Act::asks(
        format!("Try ways around a {} at {}?", plan.status, plan.place),
        "Send",
        format!(
            "Tried ways around the {} of {}",
            plan.status,
            short(&refused, 200)
        ),
    )
    .detail(format!(
        "{refused}\nAt most {}, one after the other",
        count_of(plan.sends(), "request")
    ))
    .on("history")
    .reading(plan.reads())
    .sending(Destination::all(&plan.refused.request, None))
    .risky();
    act.always_asks = true;
    act.record_id = plan.refused.source_transaction_id;
    Ok(act)
}

/// One card for all that goes out as the page of another site.
async fn other_site(
    state: &AppState,
    session: &SessionContext,
    body: &Value,
) -> Result<Act, String> {
    let asked: TryOtherSite = read(body)?;
    if asked.preview {
        return Ok(Act::free(""));
    }
    let plan = asked.plan(session, state).await?;
    let sent = &plan.request.request;
    let request = line(sent, None);
    let (mut what, mut detail) = ("a request".to_string(), request.clone());
    match plan.asks() {
        Some(asks) => {
            let times = match asks {
                1 => "once".to_string(),
                _ => format!("{asks} times"),
            };
            let then = match plan.sends() > asks {
                true => {
                    what = format!("a {}", sent.method);
                    let body = bodies(state, session, [sent].into_iter()).await;
                    detail += &format!("\n\n{}\n\n", cut(&body[0], VALUE));
                    format!(", then the {} once", sent.method)
                }
                false => {
                    detail += "\n";
                    String::new()
                }
            };
            detail += &format!("OPTIONS {times}{then} at most");
            if let Some(goes) = plan.goes() {
                detail += &format!("\n{goes}");
            }
        }
        None => {
            let count = count_of(plan.sends(), "request");
            detail += &format!("\nAt most {count}, one after the other");
        }
    }
    let mut act = Act::asks(
        format!("Try {what} at {} as another site?", plan.place),
        "Send",
        format!("Tried {} as another site", short(&request, 200)),
    )
    .detail(detail)
    .on("history")
    .reading(plan.reads())
    .sending(Destination::all(&plan.request.request, None))
    .risky();
    act.always_asks = true;
    act.record_id = plan.request.source_transaction_id;
    Ok(act)
}

/// One card for all that goes out with a token that nobody signed.
async fn check_token(
    state: &AppState,
    session: &SessionContext,
    body: &Value,
) -> Result<Act, String> {
    let asked: CheckToken = read(body)?;
    if asked.preview {
        return Ok(Act::free(""));
    }
    let plan = asked.plan(session, state).await?;
    let request = line(&plan.request.request, None);
    let mut act = Act::asks(
        format!("Check the token of a request at {}?", plan.place),
        "Send",
        format!("Checked the token of {}", short(&request, 200)),
    )
    .detail(format!(
        "{request}\nAt most {}, one after the other",
        count_of(plan.sends(), "request")
    ))
    .on("history")
    .reading(plan.reads())
    .sending(Destination::all(&plan.request.request, None))
    .risky();
    act.always_asks = true;
    act.record_id = plan.request.source_transaction_id;
    Ok(act)
}

/// One card for all that a check of the values of a request sends.
async fn check_inputs(
    state: &AppState,
    session: &SessionContext,
    body: &Value,
) -> Result<Act, String> {
    let asked: CheckInputs = read(body)?;
    if asked.preview {
        return Ok(Act::free(""));
    }
    let plan = asked.plan(session, state).await?;
    if let Some(why) = plan.refuses(true, &asked) {
        return Err(why);
    }
    let request = line(&plan.request.request, None);
    let more = plan.tries().into_iter().chain(plan.addresses());
    let more: String = more.map(|it| it + "\n").collect();
    let mut act = Act::asks(
        format!("Check inputs at {}?", plan.place),
        "Send",
        format!("Checked the inputs of {}", short(&request, 200)),
    )
    .detail(format!(
        "{request}\n{}\n{more}At most {}, one after the other",
        plan.names().join(", "),
        count_of(plan.sends(), "request")
    ))
    .on("history")
    .reading(plan.reads())
    .sending(Destination::all(&plan.request.request, None))
    .risky();
    act.always_asks = true;
    act.record_id = plan.request.source_transaction_id;
    Ok(act)
}

/// One card for all the requests that carry the names of a guess.
async fn guess_parameters(
    state: &AppState,
    session: &SessionContext,
    body: &Value,
) -> Result<Act, String> {
    let asked: GuessParameters = read(body)?;
    if asked.preview {
        return Ok(Act::free(""));
    }
    let plan = asked.plan(session, state).await?;
    let request = line(&plan.request.request, None);
    let more: String = plan.tries().into_iter().map(|it| it + "\n").collect();
    let mut act = Act::asks(
        format!("Guess parameters at {}?", plan.place),
        "Send",
        format!("Guessed the parameters of {}", short(&request, 200)),
    )
    .detail(format!(
        "{request}\n{} in {}\n{more}At most {}, one after the other",
        count_of(plan.names(), "name"),
        match plan.part {
            Part::Query => "the query",
            Part::Headers => "headers",
        },
        count_of(plan.sends(), "request")
    ))
    .on("history")
    .reading(plan.reads())
    .sending(Destination::all(&plan.request.request, None))
    .risky();
    act.always_asks = true;
    act.record_id = plan.request.source_transaction_id;
    Ok(act)
}

/// One card for all the scripts that the app names and did not load, and for the
/// source maps.
async fn get_scripts(session: Arc<SessionContext>) -> Result<Act, String> {
    let list = crate::not_called::read_aside(session.clone()).await;
    let list = list.map_err(|_| "The captured scripts could not be read.")?;
    let scripts = crate::not_called::first_to_get(list);
    if scripts.is_empty() {
        return Err("No script is named that HTTP does not have.".to_string());
    }
    let (mut urls, mut sends) = (Vec::new(), Vec::new());
    let (mut origins, mut asked) = (BTreeSet::new(), BTreeSet::new());
    for script in &scripts {
        let Ok(url) = url::Url::parse(&script.url) else {
            continue;
        };
        let origin = url.origin().ascii_serialization();
        // As whom it goes there is in the request that brought its name.
        if asked.insert((script.named_in, origin.clone())) {
            let mut to = Destination::url(&origin)?;
            let request = |named_by: &_| Some(crate::not_called::request_for(named_by, &url));
            let of = [Some(script.named_in)];
            let request = session.store.read_without_bodies(&of, request).await;
            to.says = request.into_iter().flatten().next().unwrap_or(to.says);
            sends.push(to);
        }
        origins.insert(origin);
        urls.push(url);
    }
    let hosts = match &*sends {
        [host, ..] if origins.len() == 1 => host.request.host.clone(),
        _ => count_of(origins.len(), "host"),
    };
    let maps = scripts.iter().filter(|it| it.is_map()).count();
    let of_each = [(scripts.len() - maps, "script"), (maps, "source map")];
    let of_each = of_each.into_iter().filter(|(count, _)| *count > 0);
    let of_each: Vec<_> = of_each.map(|(count, what)| count_of(count, what)).collect();
    let what = format!("{} from {hosts}", of_each.join(" and "));
    let mut detail =
        "Signed in as the captured requests were, but not at another origin".to_string();
    let kind = ["scripts", "source maps"][usize::from(maps == scripts.len())];
    let guessed = scripts.iter().filter(|it| it.guessed).count();
    if guessed > 0 {
        let guessed = count_of(guessed, "source map");
        detail += &format!("\n{guessed} may not be there: nothing names them");
    }
    if origins.len() > 1 {
        let origins: Vec<_> = origins.iter().map(String::as_str).collect();
        detail += &format!("\n{}", origins.join("\n"));
    }
    // The site chose the names, and could hide one behind the others.
    let mut room = DETAIL.saturating_sub(detail.chars().count() + "\nand 300 more".len());
    if room == 0 {
        return Err(format!(
            "These are {hosts}, more than a card can name. A smaller Scope has fewer."
        ));
    }
    for (at, url) in urls.iter().enumerate() {
        let line = match origins.len() {
            1 => format!("GET {}", &url[url::Position::BeforePath..]),
            _ => format!("GET {url}"),
        };
        let line = format!("\n{}", cut(&line, VALUE));
        let Some(left) = room.checked_sub(line.chars().count()) else {
            detail += &format!("\nand {} more", urls.len() - at);
            break;
        };
        room = left;
        detail += &line;
    }
    let mut act = Act::asks(
        format!("Get {what}?"),
        "Get",
        format!("Fetched {kind} from {hosts}"),
    )
    .detail(detail)
    .on("map")
    .reading(crate::not_called::reads(&session, &scripts).await)
    .sending(sends);
    act.always_asks = true;
    Ok(act)
}

fn recon(body: &Value) -> Result<Act, String> {
    let recon: StartRecon = read(body)?;
    let target = Destination::url(&recon.target_url)?;
    let looked_up = |source: &String| matches!(source.as_str(), "urlscan" | "wayback");
    let others = recon.sources.iter().any(looked_up);
    // Another service scans the address then, and shows it to whom it likes.
    let submitted = recon
        .sources
        .iter()
        .any(|source| source == "urlscan_submit");
    let mut act = Act::asks(
        format!("Look for endpoints of {}?", cut(&recon.target_url, VALUE)),
        "Start",
        format!("Started Recon of {}", short(&recon.target_url, 200)),
    )
    .detail(format!(
        "Sources: {}{}{}{}{}",
        recon.sources.join(", "),
        match recon.max_requests {
            0 => "\nNo limit to the number of requests".to_string(),
            most => format!("\nAt most {most} requests"),
        },
        match recon.include_subdomains {
            true => "\nSubdomains too",
            false => "",
        },
        match others {
            true => "\nThe host name goes to urlscan or the Wayback Machine",
            false => "",
        },
        match submitted {
            true => format!(
                "\nurlscan makes a new {} scan of {}, for good",
                recon.scan_visibility.as_deref().unwrap_or("public"),
                cut(&recon.target_url, VALUE)
            ),
            false => String::new(),
        }
    ))
    .on("recon")
    .sending(vec![target]);
    act.always_asks = true;
    act.risky = submitted;
    Ok(act)
}

async fn session_name(state: &AppState, id: Uuid) -> Result<String, String> {
    let sessions = state.list_session_listings().await;
    let session = sessions.iter().find(|session| session.summary.id == id);
    let session = session.ok_or("There is no such session.")?;
    Ok(short(&session.summary.name, 80))
}

async fn of_a_session(
    state: &AppState,
    method: &Method,
    (id, what): (&str, &str),
    body: &Value,
) -> Result<Act, String> {
    let id = Uuid::parse_str(id).map_err(|_| "This is not the id of a session.")?;
    let name = session_name(state, id).await?;
    let act = match (method.as_str(), what) {
        ("PATCH", "") => {
            let to = short(text(body, "name"), 80);
            Act::asks(
                format!("Rename the session “{name}” to “{to}”?"),
                "Rename",
                format!("Renamed a session to “{to}”"),
            )
            .again("names and groups of sessions")
        }
        ("DELETE", "") => Act::asks(
            format!("Delete the session “{name}”?"),
            "Delete",
            format!("Deleted the session “{name}”"),
        )
        .detail("Everything captured in it goes with it, for good."),
        ("POST", "activate") => Act::asks(
            format!("Record into the session “{name}”?"),
            "Apply",
            format!("The proxy records into “{name}”"),
        )
        .detail(if body["force"] == true {
            "The proxy stops recording into the session it records into now, and the connections still open there are cut."
        } else {
            "The proxy stops recording into the session it records into now."
        })
        .risky(),
        ("POST", "group") => {
            let group = short(text(body, "group"), 80);
            let (title, done) = match group.as_str() {
                "" => (
                    format!("Take the session “{name}” out of its group?"),
                    format!("Took “{name}” out of its group"),
                ),
                group => (
                    format!("Put the session “{name}” in the group “{group}”?"),
                    format!("Put “{name}” in the group “{group}”"),
                ),
            };
            Act::asks(title, "Apply", done).again("names and groups of sessions")
        }
        ("POST", "proxy-port") => Act::asks(
            format!("Open a proxy port for the session “{name}”?"),
            "Open",
            format!("Opened the proxy port of “{name}”"),
        ),
        ("DELETE", "proxy-port") => Act::asks(
            format!("Close the proxy port of the session “{name}”?"),
            "Close",
            format!("Closed the proxy port of “{name}”"),
        ),
        _ => return Err(NOT_FOR_THE_AGENT.to_string()),
    };
    Ok(act.on("sessions"))
}

/// The answer to a call no line here is about.
pub const NOT_FOR_THE_AGENT: &str = "The agent cannot do this. The person can, in the app.";

/// What a round in the browser does, and the browser for it.
pub async fn in_the_browser(
    state: &AppState,
    session: &SessionContext,
    drive: &Drive,
    steps: &[drive::Step],
) -> Result<(Act, Found), String> {
    if drive.with_person == Some(state.agents.written(session.id())) {
        return Err(drive::WITH_PERSON.to_string());
    }
    let found = drive::find(state, session.id(), drive.browser).await?;
    let opens = found.control.is_none().then_some(found.kind);
    let page = drive.page.as_ref();
    let names = steps.iter().filter_map(|step| page?.marked(step.target()?));
    let names = names.map(|marked| marked.name).collect::<Vec<_>>();
    let unseen = state.unseen_in(session, &names.join("\n")).await;
    // A name can be cut in the middle of a value.
    let secret = |name: &str| unseen.blank(name, 0) != name;
    Ok((round(steps, page, opens, secret)?, found))
}

/// The steps of a round in the words of its card. What a target is called comes
/// from the page the server read last, and not from what the agent says.
/// The next program is told these words too, so a name that is `secret` is left
/// out of them.
fn round(
    steps: &[drive::Step],
    page: Option<&Page>,
    opens: Option<BrowserKind>,
    secret: impl Fn(&str) -> bool,
) -> Result<Act, String> {
    use drive::Step;

    let page = page.filter(|_| opens.is_none());
    if opens.is_some() && !matches!(steps.first(), Some(Step::Goto { .. })) {
        return Err("No browser is open. Open a page first: begin with goto.".to_string());
    }
    // A step that is long leaves the others their place on the card.
    let longest = LINE.min(DETAIL / steps.len().max(1)) - 1;
    let mut at = page.and_then(|page| drive::origin(&page.url));
    let mut sends: Vec<Destination> = Vec::new();
    let mut pages = Vec::new();
    let mut left = false;
    let mut unsaid = false;
    let mut site = None;
    let mut lines = Vec::new();
    let mut last = (String::new(), String::new());
    for step in steps {
        let marked = match step.target() {
            None => None,
            Some(target) => Some(page.and_then(|page| page.marked(target)).ok_or(format!(
                "@{target} is not on the page you read last. Read it again."
            ))?),
        };
        let mut goes = Vec::new();
        // What the line has to add to the step's own words.
        let mut goes_to = None;
        match step {
            Step::Goto { url } => {
                at = drive::origin(url);
                goes.push(url.clone());
            }
            Step::Tab { number } => {
                let tab = page.and_then(|page| page.tab(*number));
                let tab = tab.ok_or(format!("There is no tab {number} in the last answer."))?;
                at = drive::origin(&tab.url);
                goes_to = at.as_deref().map(|site| host_of(site).to_string());
                pages.push(tab.id.clone());
            }
            Step::Close => at = None,
            step if step.acts() => {
                let here = at.clone().ok_or(
                    "The page you read last is not one of a site. Read the page, or open one \
                     with goto.",
                )?;
                if let Some(marked) = &marked {
                    if marked.role.eq_ignore_ascii_case("iframe") {
                        let target = step.target().unwrap_or_default();
                        return Err(format!(
                            "@{target} is a frame. What is in it can be used only by marks of \
                             its own."
                        ));
                    }
                }
                goes.push(here);
                pages.extend(page.filter(|_| !left).map(|page| page.document.clone()));
                if let Some(marked) = marked.as_ref().filter(|it| step.follows(&it.role)) {
                    goes.extend(marked.leads_to.clone());
                }
            }
            _ => {}
        }
        left |= step.acts() || matches!(step, Step::Goto { .. } | Step::Tab { .. } | Step::Close);
        if site.is_none() && !goes.is_empty() {
            site = at.clone();
        }
        for url in goes {
            let mut to = Destination::url(&url)?;
            if let Step::Type { text, .. } | Step::Select { text, .. } = step {
                to.says.body = text.clone();
            }
            // One place gets all that the steps say there.
            match sends.iter_mut().find(|it| it.origin() == to.origin()) {
                Some(known) => {
                    known.says.body += &format!("\n{}\n{}", to.says.path, to.says.body);
                }
                None => sends.push(to),
            }
        }
        let what = marked.as_ref().map(|marked| match marked.name.as_str() {
            name if name.is_empty() || secret(name) => format!("the {}", marked.role),
            name => format!("“{}”", short(name, 80)),
        });
        let what = what.unwrap_or_default();
        let password = marked.as_ref().is_some_and(|marked| marked.password);
        let words = step_words(step, &what, password, longest.saturating_sub(100));
        if let Some(marked) = marked.filter(|it| step.follows(&it.role)) {
            let hides = page.is_some_and(|page| page.hides_links);
            goes_to = marked.leads_to;
            if goes_to.is_none() && marked.role == "link" && hides {
                unsaid = true;
                goes_to = Some("its address is not shown".to_string());
            }
        }
        lines.push(cut(
            &match goes_to {
                Some(place) => format!("{} ({place})", words.0),
                None => words.0.clone(),
            },
            longest,
        ));
        last = words;
    }

    // One step names what it leads to itself.
    let others = steps.len() > 1 && sends.len() > 1;
    let on = site.map_or(String::new(), |site| {
        let others = if others { " and others" } else { "" };
        format!(" on {}{others}", host_of(&site))
    });
    // The address itself says where that is.
    let on_it = match steps {
        [Step::Goto { .. }] => "",
        _ => &on,
    };
    let done = match steps.len() {
        1 => format!("{}{on_it}", last.1),
        steps => format!("{steps} steps{on}"),
    };
    if sends.is_empty() {
        let given = steps.contains(&Step::HandOver);
        return Ok(Act::free(if given { &done } else { "" }));
    }
    let (title, button) = match (opens, steps.len()) {
        (Some(_), _) => ("Open the browser?".to_string(), "Open"),
        (None, 1) => (format!("{}{on_it}?", short(&last.0, 200)), "Do it"),
        (None, _) => (format!("Do this{on}?"), "Do it"),
    };
    // One step that the title says in full needs no line of its own.
    if opens.is_none() && lines.len() == 1 && title.starts_with(&lines[0]) {
        lines.clear();
    }
    if opens.is_some_and(|kind| kind.driver() == Driver::Cdp) {
        lines.push(
            "Programs on this computer can control this browser while it is open.".to_string(),
        );
    }
    let mut act = Act::asks(title, button, done);
    // It says more than a card for a step does, so an answer to one of those
    // does not cover it.
    if opens.is_none() {
        act = act.again("the browser");
    }
    // Not through `detail`, which would cut the last line.
    act.detail = lines.join("\n");
    act.always_asks = opens.is_some() || unsaid;
    act.pages = pages;
    Ok(act.sending(sends))
}

fn host_of(origin: &str) -> &str {
    origin.split_once("://").map_or(origin, |(_, host)| host)
}

/// What a step does, and what it did.
fn step_words(step: &drive::Step, what: &str, password: bool, longest: usize) -> (String, String) {
    use drive::Step;

    let typed = |text: &str| cut(&text.replace(['\r', '\n'], "⏎"), longest);
    let ok = |accept: bool| {
        if accept {
            ", and OK to what it asks"
        } else {
            ""
        }
    };
    let both = |now: String, past: String| (now, past);
    match step {
        Step::Goto { url } => both(format!("Open {url}"), format!("Opened {}", short(url, 200))),
        Step::Back => both("Go back".to_string(), "Went back".to_string()),
        Step::Reload => both(
            "Reload the page".to_string(),
            "Reloaded the page".to_string(),
        ),
        Step::Click { accept, .. } => both(
            format!("Click {what}{}", ok(*accept)),
            format!("Clicked {what}"),
        ),
        Step::Type { text, .. } => both(
            match (text.as_str(), password) {
                ("", _) => format!("Empty {what}"),
                (text, true) => format!("Type {} characters into {what}", text.chars().count()),
                (text, false) => format!("Type “{}” into {what}", typed(text)),
            },
            format!("Typed into {what}"),
        ),
        Step::Select { text, .. } => both(
            format!("Choose “{}” in {what}", typed(text)),
            format!("Chose “{}” in {what}", short(&typed(text), 80)),
        ),
        Step::Press {
            key,
            target,
            accept,
        } => {
            let into = target.map_or(String::new(), |_| format!(" in {what}"));
            both(
                format!("Press {key}{into}{}", ok(*accept)),
                format!("Pressed {key}{into}"),
            )
        }
        Step::Hover { .. } => both(format!("Point at {what}"), format!("Pointed at {what}")),
        Step::Scroll { target, up } => {
            let to = match (target, up) {
                (Some(_), _) => format!("to {what}"),
                (None, true) => "up".to_string(),
                (None, false) => "down".to_string(),
            };
            both(format!("Scroll {to}"), format!("Scrolled {to}"))
        }
        Step::Wait { text } => match text {
            Some(text) => both(
                format!("Wait until it shows “{}”", typed(text)),
                "Waited".to_string(),
            ),
            None => both("Wait".to_string(), "Waited".to_string()),
        },
        Step::Tab { number } => both(
            format!("Go to tab {number}"),
            format!("Went to tab {number}"),
        ),
        Step::Close => both("Close the tab".to_string(), "Closed the tab".to_string()),
        Step::HandOver => both(
            "Give you the browser".to_string(),
            "Gave you the browser".to_string(),
        ),
    }
}

fn held_id(id: &str) -> Result<Uuid, String> {
    Uuid::parse_str(id).map_err(|_| "This is not the id of a held message.".to_string())
}

/// What is held once it is changed: where it goes, the headers that are gone and
/// the new ones, and its body.
async fn as_changed(
    state: &AppState,
    session: &SessionContext,
    line: String,
    now: &[HeaderRecord],
    next: &[HeaderRecord],
    body: String,
) -> String {
    let gone = now.iter().filter(|header| !next.contains(header));
    let new = next.iter().filter(|header| !now.contains(header));
    let headers = gone.map(|it| ("−", it)).chain(new.map(|it| ("+", it)));
    let (marks, headers): (Vec<_>, Vec<_>) = headers.unzip();
    let mut texts = vec![(line, 0), (body, 0)];
    texts.extend(headers.iter().map(|HeaderRecord { name, value }| {
        let line = format!("{name}: {value}");
        let head = line.len();
        (line, head)
    }));
    let shown = without_values(state, session, texts).await;
    let headers = marks.iter().zip(&shown[2..]);
    let headers = headers.map(|(mark, line)| format!("{mark} {}\n", cut(line, LINE)));
    let headers: String = headers.collect();
    format!("{}\n{headers}\n{}", shown[0], shown[1])
}

/// What "don't ask again" is about where something held is let go. The answer
/// to a card about Intercept itself does not cover it.
const HELD: &str = "what is held";
const HELD_TCP: &str = "held TCP data";

/// A held request or response, by what the person knows it as.
async fn held(session: &SessionContext, response: bool, id: &str) -> Result<String, String> {
    let id = held_id(id)?;
    let held = match response {
        true => session
            .response_intercepts
            .get(id)
            .await
            .map(|held| (held.method, held.host, held.path)),
        false => session.intercepts.get(id).await.map(|held| {
            let request = held.request;
            (request.method, request.host, request.path)
        }),
    };
    let (method, host, path) = held.ok_or("It is no longer held.")?;
    // The panel says it to the next program too, and a query can hold what
    // the agent is not shown.
    let path = path.split('?').next().unwrap_or_default();
    Ok(short(&format!("{method} {host}{path}"), VALUE))
}

async fn of_a_held(
    state: &AppState,
    session: &SessionContext,
    response: bool,
    rest: &[&str],
    body: &Value,
) -> Result<Act, String> {
    let kind = if response { "response" } else { "request" };
    let act = match rest {
        ["forward-all"] => Act::asks(
            format!("Forward every held {kind}?"),
            "Forward",
            format!("Forwarded every held {kind}"),
        ),
        [id, "drop"] => {
            let what = held(session, response, id).await?;
            Act::asks(
                format!("Drop the held {kind}?"),
                "Drop",
                format!("Dropped {what}"),
            )
            .detail(what)
        }
        [id, "forward"] => {
            let what = held(session, response, id).await?;
            let edited = body["edited"].as_bool() != Some(false);
            let act = Act::asks(
                match edited {
                    true => format!("Forward the held {kind} as changed?"),
                    false => format!("Forward the held {kind}?"),
                },
                "Forward",
                format!("Forwarded {what}"),
            );
            if !edited {
                act.detail(what)
            } else if response {
                let next: EditableResponse = read(&body["response"])?;
                let now = session.response_intercepts.get(held_id(id)?).await;
                let now = now.map_or(Vec::new(), |held| held.response.headers);
                let mut line = format!("{what}\n{}", next.status);
                if let Some(words) = &next.reason {
                    line += &format!(" {words}");
                }
                let body = body_text(&next.body, &next.body_encoding);
                let detail = as_changed(state, session, line, &now, &next.headers, body).await;
                return Ok(act.detail(detail).on("intercept"));
            } else {
                // It can name another host now, so it is a send like any other.
                let mut request: EditableRequest = read(&body["request"])?;
                let now = session.intercepts.get(held_id(id)?).await;
                if let Some(held) = &now {
                    keep_held_destination(&held.request, &mut request);
                }
                check_agent_ask(state, session, &request, None, false)
                    .await
                    .map_err(|error| error.to_string())?;
                let now = now.map_or(Vec::new(), |held| held.request.headers);
                let line = line(&request, None);
                let body = body_text(&request.body, &request.body_encoding);
                let detail = as_changed(state, session, line, &now, &request.headers, body).await;
                return Ok(act
                    .detail(detail)
                    .on("intercept")
                    .sending(Destination::all(&request, None)));
            }
        }
        _ => return Err(NOT_FOR_THE_AGENT.to_string()),
    };
    Ok(act.on("intercept").again(HELD))
}

/// Data of a TCP connection as the person can read it.
async fn tcp_texts<'a>(
    state: &AppState,
    session: &SessionContext,
    data: impl Iterator<Item = &'a str>,
) -> Vec<String> {
    let texts = data.map(|data| {
        let text = body_text(data, &BodyEncoding::Base64);
        // It can be HTTP, and any line of it a header.
        let head = text.len();
        (text, head)
    });
    without_values(state, session, texts.collect()).await
}

async fn of_the_relay(
    state: &AppState,
    session: &SessionContext,
    method: &Method,
    rest: &[&str],
    body: &Value,
) -> Result<Act, String> {
    // What the listener is now, a line for each setting.
    let listener = |id: &str| -> Result<Vec<String>, String> {
        let id = Uuid::parse_str(id).ok();
        let listeners = session.tcp_capture.listener_configs();
        let found = listeners.iter().find(|listener| Some(listener.id) == id);
        let found = found.ok_or("There is no such TCP listener.")?;
        let mut now = json!(found);
        if let Some(now) = now.as_object_mut() {
            now.remove("id");
        }
        Ok(listener_lines(&now))
    };
    let plain = |title: &str, button, done: &str| {
        Act::asks(title, button, done)
            .detail(fields(body))
            .on("tcp")
    };
    // The id of a connection, and where it goes.
    let connection = |id: &str| {
        let id = Uuid::parse_str(id);
        async move {
            let id = id.map_err(|_| "This is not the id of a TCP connection.")?;
            let found = session.tcp_capture.summaries().await;
            let found = found.into_iter().find(|connection| connection.id == id);
            let found = found.ok_or("There is no such TCP connection.")?;
            Ok::<_, String>((id, found.target))
        }
    };
    Ok(match (method.as_str(), rest) {
        ("POST", ["listeners"]) => {
            let TcpListenerInput { enabled, settings } = read(body)?;
            let kind = match settings.protocol {
                Protocol::Tcp => "TCP",
                Protocol::Udp => "UDP",
            };
            let (port, to) = (settings.local_port, &settings.target_host);
            let mut detail = format!("{port} → {to}:{}\n", settings.target_port);
            let tls = &body["settings"]["tls"];
            if tls.is_string() && tls != "off" {
                detail += &format!("TLS: {}\n", shown(tls));
            }
            if settings.remote {
                let clients = shown(&json!(settings.allowed_clients));
                detail += &format!("Other devices may connect: {clients}\n");
            }
            if !enabled {
                detail += "Turned off\n";
            }
            let (title, done) = (
                format!("Add a {kind} listener?"),
                format!("Added a {kind} listener"),
            );
            Act {
                always_asks: true,
                ..Act::asks(title, "Add", done)
            }
            .detail(detail)
            .on("tcp")
            .risky()
            .sending(vec![Destination::port(to, settings.target_port)])
        }
        ("PUT", ["listeners", id]) => {
            // As it is kept, so that what it leaves out does not show as a change.
            let next: TcpListenerInput = read(body)?;
            let to = Destination::port(&next.settings.target_host, next.settings.target_port);
            let next = json!({ "enabled": next.enabled, "settings": next.settings });
            let (now, next) = (listener(id)?, listener_lines(&next));
            // The port says which one it is, also when it stays.
            let port = now.iter().find(|line| line.starts_with("Local port"));
            let port = port.map(|line| format!("{line}\n")).unwrap_or_default();
            let changes = difference(&now, &Value::from(next), "");
            // One that is only turned off sends nowhere, in Scope or not.
            let sends = match changes == "− Enabled: on\n+ Enabled: off\n" {
                true => Vec::new(),
                false => vec![to],
            };
            Act {
                always_asks: true,
                ..plain("Change a TCP listener?", "Apply", "Changed a TCP listener")
            }
            .detail(port + &changes)
            .risky()
            .sending(sends)
        }
        ("DELETE", ["listeners", id]) => {
            plain("Remove a TCP listener?", "Remove", "Removed a TCP listener")
                .detail(listener(id)?.join("\n"))
        }
        ("DELETE", ["connections"]) => plain(
            "Clear the TCP connections of this session?",
            "Clear",
            "Cleared the TCP connections",
        ),
        ("PUT", ["intercept"]) => {
            let policy = session.tcp_capture.policy();
            if body["enabled"] == false {
                let done = "Turned TCP Intercept off";
                let off = Act::asks("Turn TCP Intercept off?", "Apply", done).on("tcp");
                return Ok(match policy.pending_count {
                    0 => off.again("TCP Intercept"),
                    _ => off.detail(LETS_GO).again(HELD_TCP),
                });
            }
            // In the words of the bar above the connections.
            let direction = match body["direction"].as_str() {
                Some("client_to_server") => "Client → Server",
                Some("server_to_client") => "Server → Client",
                _ => "Both directions",
            };
            let filter = body["filter"]["value"].as_str();
            let filter = filter.map(|filter| format!("\nFilter: {}", cut(filter, LINE)));
            let (title, done) = match policy.enabled {
                true => ("Change TCP Intercept?", "Changed TCP Intercept"),
                false => ("Turn TCP Intercept on?", "Turned TCP Intercept on"),
            };
            Act::asks(title, "Apply", done)
                .detail(direction.to_string() + &filter.unwrap_or_default())
                .on("tcp")
                .again("TCP Intercept")
        }
        ("POST", ["intercept", "forward-all"]) => plain(
            "Forward all held TCP data?",
            "Forward",
            "Forwarded all held TCP data",
        )
        .again(HELD_TCP),
        ("POST", ["intercept", "drop-all"]) => plain(
            "Drop all held TCP data?",
            "Drop",
            "Dropped all held TCP data",
        )
        .again(HELD_TCP),
        ("POST", ["connections", id, "pending", held, "decision"]) => {
            let (id, to) = connection(id).await?;
            let pending = session.tcp_capture.pending(id);
            let pending = pending.map_err(|error| error.to_string())?.items;
            let held = pending
                .into_iter()
                .find(|range| range.pending_id.to_string() == *held)
                .ok_or("It is no longer held.")?;
            let was = held.original_base64.as_deref().unwrap_or_default();
            let from_client = held.direction == Direction::ClientToServer;
            let place = match from_client {
                true => format!("to {to}"),
                false => format!("from {to}"),
            };
            let changed = body["replacement_base64"].as_str();
            let data = std::iter::once(was).chain(changed);
            let data = tcp_texts(state, session, data).await;
            let was = data[0].clone();
            let (title, button, done, detail) = match (body["action"] == "drop", changed) {
                (true, _) => ("Drop held", "Drop", "Dropped held", was),
                (_, None) => ("Forward held", "Forward", "Forwarded held", was),
                (_, Some(_)) => (
                    "Forward changed",
                    "Forward",
                    "Forwarded changed",
                    format!("− {was}\n+ {}\n", data[1]),
                ),
            };
            let act = Act::asks(
                format!("{title} TCP data {place}?"),
                button,
                format!("{done} TCP data {place}"),
            )
            .detail(detail)
            .on("tcp");
            match changed.is_some() && from_client {
                // Bytes of its own: a send like any other.
                true => {
                    let to = Destination::new("http", &to, None);
                    act.sending_bytes(session, to).await
                }
                false => act,
            }
        }
        ("POST", ["connections", id, "close"]) => {
            let (_, to) = connection(id).await?;
            Act::asks(
                format!("Close the TCP connection to {to}?"),
                "Close",
                format!("Closed the TCP connection to {to}"),
            )
            .on("tcp")
        }
        ("POST", ["replay"]) => {
            let (host, port) = (text(body, "target_host"), &body["target_port"]);
            if host.is_empty() {
                return Err("Name `target_host` and `target_port`.".to_string());
            }
            let to = format!("{host}:{port}");
            let messages = body["messages"].as_array().into_iter().flatten();
            let messages = messages.filter_map(Value::as_str);
            let messages = tcp_texts(state, session, messages).await;
            Act::asks(
                format!("Send TCP data to {to}?"),
                "Send",
                format!("Sent TCP data to {to}"),
            )
            .detail(messages.join("\n") + "\n")
            .on("tcp")
            .sending_bytes(session, Destination::port(host, port))
            .await
        }
        _ => return Err(NOT_FOR_THE_AGENT.to_string()),
    })
}

/// What a write of the agent does. The error is for the agent to read.
pub async fn read_act(
    state: &AppState,
    session: &Arc<SessionContext>,
    method: &Method,
    path: &str,
    body: &Value,
) -> Result<Act, String> {
    let segments: Vec<&str> = path
        .strip_prefix("/api/")
        .unwrap_or_default()
        .split('/')
        .collect();
    let plain =
        |title: &str, button, done: &str| Act::asks(title, button, done).detail(fields(body));
    let mut act = match (method.as_str(), segments.as_slice()) {
        ("POST", ["runtime"]) => {
            let holds = !session.intercepts.list().await.is_empty()
                || !session.response_intercepts.list().await.is_empty();
            settings(body, &session.runtime.snapshot().await, holds)
        }
        ("POST", ["match-replace"]) => {
            let next: Vec<MatchReplaceRule> = read(&body["rules"])?;
            let now = session.match_replace.snapshot().await;
            if serde_json::to_value(&now).ok() == serde_json::to_value(&next).ok() {
                return Ok(Act::free(""));
            }
            let mut detail = rules(&now, &next);
            if detail.is_empty() {
                detail = "The same rules in another order".to_string();
            }
            let mut act = Act::asks(
                "Change the Replace rules?",
                "Apply",
                "Changed the Replace rules",
            )
            .on("replace")
            .risky();
            // A rule can leave a piece of what is hidden from the agent, or put
            // something into the middle of it, and that reads as any other text.
            let had: Vec<_> = now.iter().map(|rule| json!(rule)).collect();
            let mut replacing = next
                .iter()
                .filter(|rule| rule.replacement_enabled() && !had.contains(&json!(rule)))
                .peekable();
            let replaces = replacing.peek().is_some();
            if replacing.any(|rule| rule.script.is_some()) {
                detail.insert_str(0, "A script can show the agent what is hidden from it.\n");
            }
            act.detail = detail;
            act.needs_person = replaces.then_some(
                "In Never ask no rule may replace anything: ask the person to make the rule.",
            );
            act
        }

        ("PATCH", ["transactions", id, "annotations"]) => {
            let id = Uuid::parse_str(id).map_err(|_| "This is not the id of a request.")?;
            let record = session.store.get(id).await;
            let had = record.map(|record| (record.user_note, record.color_tag));
            let (note, color) = had.unwrap_or_default();
            // Nothing keeps what was there.
            let lost = |field: &str, had: Option<String>| {
                had.filter(|had| !had.is_empty() && body.get(field).is_some_and(|it| it != had))
                    .map(|had| format!("− {had}\n+ {}", text(body, field)))
            };
            let lost = (lost("user_note", note), lost("color_tag", color));
            let replace = |what: &str, detail: String| {
                let title = format!("Replace the {what} of a request?");
                Act::asks(title, "Apply", format!("Changed the {what} of a request"))
                    .detail(detail)
                    .risky()
            };
            let mut act = match lost {
                (Some(note), None) => replace("note", note).again("notes"),
                (None, Some(color)) => replace("color", color).again("colors"),
                (Some(note), Some(color)) => {
                    replace("note and the color", format!("{note}\n{color}"))
                }
                (None, None) => Act::free("Marked a request"),
            };
            act.record_id = Some(id);
            act
        }
        ("POST", ["transactions", "select"]) => Act::free(""),
        ("DELETE", ["transactions", "selected"]) => {
            let chosen: Vec<_> = body["ids"].as_array().into_iter().flatten().collect();
            let first = chosen.iter().take(5);
            let first: Vec<Option<Uuid>> =
                first.map(|id| Uuid::parse_str(id.as_str()?).ok()).collect();
            let ids = chosen.len();
            // Without the query, as in `held`.
            let line = |record: &TransactionRecord| {
                let path = record.path.split('?').next().unwrap_or_default();
                let line = format!(
                    "#{} {} {}{path}",
                    record.sequence, record.method, record.host
                );
                Some(short(&line, VALUE) + "\n")
            };
            let named = session.store.read_without_bodies(&first, line).await;
            let mut named: String = named.into_iter().flatten().collect();
            if ids > first.len() {
                named += &format!("and {} more\n", ids - first.len());
            }
            let title = match ids {
                0 => "Delete these requests from HTTP?".to_string(),
                1 => "Delete 1 request from HTTP?".to_string(),
                ids => format!("Delete {ids} requests from HTTP?"),
            };
            let mut filter = body.clone();
            if let Some(fields) = filter.as_object_mut() {
                fields.remove("ids");
                fields.remove("selection_token");
            }
            let gone = match ids {
                1 => "It cannot be brought back.",
                _ => "They cannot be brought back.",
            };
            Act::asks(title, "Delete", "Deleted requests from HTTP")
                .detail(fields(&filter) + &named + gone)
                .on("history")
        }
        ("DELETE", ["transactions"]) => Act::asks(
            "Delete every request of this session?",
            "Delete",
            "Deleted every request of this session",
        )
        .detail("They cannot be brought back.")
        .on("history"),
        ("POST", ["transactions", "retention"]) => plain(
            "Change how many requests HTTP keeps?",
            "Apply",
            "Changed how many requests HTTP keeps",
        )
        .detail(match &body["policy"]["max_entries"] {
            Value::Null => "All".to_string(),
            newest => format!("The newest {newest}"),
        })
        .on("capture-settings")
        .risky(),
        ("POST", ["transactions", "upstream-peer-settings"]) => plain(
            "Change whether the server's address is recorded?",
            "Apply",
            "Changed whether the server's address is recorded",
        )
        .on("capture-settings"),

        ("POST" | "PATCH" | "DELETE", ["intercept-rules", rest @ ..]) => {
            let now = session.intercept_rules.list().await;
            let of = |id: &str| {
                let id = Uuid::parse_str(id).ok()?;
                now.iter().find(|rule| rule.id == id)
            };
            let next: Option<InterceptRule> = match rest {
                [] => Some(read(body)?),
                // It names the fields that change.
                [id] if method == Method::PATCH => {
                    let mut rule = json!(of(id).ok_or("There is no such Intercept rule.")?);
                    for (name, value) in body.as_object().into_iter().flatten() {
                        rule[name] = value.clone();
                    }
                    Some(read(&rule)?)
                }
                _ => None,
            };
            let now = match &next {
                Some(rule) => of(&rule.id.to_string()),
                None => Some(of(&rest.join("/")).ok_or("There is no such Intercept rule.")?),
            };
            let (title, button, done) = match (now, &next) {
                (_, None) => (
                    "Delete an Intercept rule?",
                    "Delete",
                    "Deleted an Intercept rule",
                ),
                (None, _) => ("Add an Intercept rule?", "Add", "Added an Intercept rule"),
                _ => (
                    "Change an Intercept rule?",
                    "Apply",
                    "Changed an Intercept rule",
                ),
            };
            let (now, next) = (now.into_iter(), next.iter());
            let detail = now
                .map(|rule| format!("− {}\n", intercept_rule_line(rule)))
                .chain(next.map(|rule| format!("+ {}\n", intercept_rule_line(rule))));
            Act::asks(title, button, done)
                .detail(detail.collect::<String>())
                .on("intercept")
                .again("Intercept")
        }
        ("POST", ["intercepts", rest @ ..]) => of_a_held(state, session, false, rest, body).await?,
        ("POST", ["response-intercepts", rest @ ..]) => {
            of_a_held(state, session, true, rest, body).await?
        }

        ("POST", ["fuzzer", "attacks"]) => attack(state, session, body).await?,
        ("POST", ["fuzzer", "attacks", _, "stop"]) => Act::free("Stopped the Fuzzer").on("fuzzer"),
        ("POST", ["sequences"]) => {
            let name = short(text(body, "name"), 80);
            let id = Uuid::parse_str(text(body, "id")).unwrap_or_default();
            let act = match session.sequence.get_definition(id).await {
                Some(had) => {
                    let mut detail = changed_steps(&had, &read(body)?);
                    if had.name != text(body, "name") {
                        detail = format!("New name: {name}\n{detail}");
                    }
                    Act::asks(
                        format!("Change the sequence “{}”?", short(&had.name, 80)),
                        "Apply",
                        format!("Changed the sequence “{name}”"),
                    )
                    .detail(detail)
                    .again("sequences")
                    .reading(json!(had))
                    .risky()
                }
                None => Act::free(format!("Saved the sequence “{name}”")),
            };
            let mut act = act.on("sequence");
            act.item_id = Some(id);
            act
        }
        ("DELETE", ["sequences", id]) | ("POST", ["sequences", id, "run"]) => {
            let id = Uuid::parse_str(id).map_err(|_| "This is not the id of a sequence.")?;
            let definition = session.sequence.get_definition(id).await;
            let definition = definition.ok_or("There is no such sequence.")?;
            if method == Method::POST {
                let mut act = sequence(state, session, &definition).await?;
                act.item_id = Some(id);
                act
            } else {
                let name = short(&definition.name, 80);
                Act::asks(
                    format!("Delete the sequence “{name}”?"),
                    "Delete",
                    format!("Deleted the sequence “{name}”"),
                )
                .on("sequence")
            }
        }
        ("POST", ["findings", "hide"]) => {
            let mut found: Vec<ScannerFinding> = Vec::new();
            for id in read::<Vec<Uuid>>(&body["ids"])? {
                found.extend(session.scanner.get(id).await);
            }
            let hides = body["hidden"] == true;
            let place = |it: &ScannerFinding| format!("{}{}", it.host, it.path);
            let (what, detail) = match &found[..] {
                [] => return Err("There is no such finding.".to_string()),
                [one] => (format!("“{}”", short(one.title_now(), 120)), place(one)),
                all => {
                    let line = |it: &ScannerFinding| {
                        format!("{}, {}", short(it.title_now(), 120), place(it))
                    };
                    let lines: Vec<_> = all.iter().map(line).collect();
                    (format!("{} findings", all.len()), lines.join("\n"))
                }
            };
            let mut act = match hides {
                true => Act::asks(format!("Hide {what}?"), "Hide", format!("Hid {what}")),
                false => Act::asks(
                    format!("Show {what} again?"),
                    "Show",
                    format!("Showed {what} again"),
                ),
            };
            // Nobody would see that it went.
            act.risky = hides;
            act.needs_person = hides.then_some("In Never ask only the person hides a finding.");
            act.detail(detail).on("findings")
        }
        ("POST", ["findings", "edit"]) => {
            let finding = session.scanner.get(read(&body["id"])?).await;
            let finding = finding.ok_or("There is no such finding.")?;
            let mut next = finding.clone();
            next.edit = finding.edit_with(read(body)?)?;
            if next.edit == finding.edit {
                return Err("The finding says that already.".to_string());
            }
            let mut lines = vec![format!("{}{}", finding.host, finding.path)];
            let mut line = |what: &str, had: String, has: String| {
                if had != has {
                    lines.push(format!("{what}\n− {had}\n+ {has}"));
                }
            };
            let texts = |it: &ScannerFinding| (it.detail_now().0.into(), it.detail_now().1.into());
            let ((had, had_note), (has, has_note)) = (texts(&finding), texts(&next));
            line("Title", finding.title_now().into(), next.title_now().into());
            line(
                "Severity",
                format!("{:?}", finding.severity_now()),
                format!("{:?}", next.severity_now()),
            );
            line("Note", had, has);
            line("Note", had_note, has_note);
            let title = short(finding.title_now(), 120);
            Act::asks(
                format!("Change “{title}”?"),
                "Change",
                format!("Changed “{title}”"),
            )
            .detail(lines.join("\n"))
            .reading(json!(finding.edit))
            .risky()
            .on("findings")
        }
        ("POST", ["findings", id, "retest"]) => {
            let id = Uuid::parse_str(id).map_err(|_| "This is not the id of a finding.")?;
            recheck(state, session, &Plan::of(state, session, id).await?).await?
        }
        ("POST", ["target", "service-map", "get-scripts"]) => get_scripts(session.clone()).await?,
        ("POST", ["templates", "scans"]) => scan(state, session, body).await?,
        ("POST", ["templates", "scans", _, "stop"]) => Act::free("Stopped the scan").on("scan"),
        ("POST", ["templates", "auto"]) => {
            // Its own list lets it go past Scope.
            let auto = session.template_scans.snapshot().auto;
            let listed = auto.hosts;
            let hosts = body["hosts"].as_array().into_iter().flatten();
            if hosts.filter_map(Value::as_str).any(|host| {
                let host = host.trim().to_ascii_lowercase();
                !host.is_empty() && !listed.contains(&host)
            }) {
                return Err(
                    "Auto scan covers the hosts in Scope. Only the person can add \
                            others to its list."
                        .to_string(),
                );
            }
            let mut rest = body.clone();
            if let Some(rest) = rest.as_object_mut() {
                rest.remove("enabled");
                rest.remove("acknowledged");
            }
            let rest = fields(&rest);
            match body["enabled"] == auto.enabled && !rest.is_empty() {
                true => plain("Change Auto scan?", "Apply", "Changed Auto scan"),
                false => switch("Auto scan", body),
            }
            .detail(rest)
            .on("scan")
            .risky()
        }
        ("POST", ["templates", "auto", "templates"]) => {
            let on = short(&shown(&body["enabled"]), 80);
            let title = format!("Turn templates {on} for Auto scan?");
            Act::asks(
                title,
                "Apply",
                format!("Turned templates {on} for Auto scan"),
            )
            .detail(templates(body))
            .on("scan")
            .risky()
        }
        ("POST", ["templates", "passive"]) => switch("passive checks", body)
            .detail(templates(body))
            .on("scan")
            .again("the passive scan"),
        ("POST", ["scanner-config"]) => {
            let now = json!(session.scanner.get_config().await);
            let next = Value::from(scanner_lines(body));
            plain(
                "Change the passive scan?",
                "Apply",
                "Changed the passive scan",
            )
            .detail(difference(&scanner_lines(&now), &next, ""))
            .on("findings")
            .again("the passive scan")
        }
        ("POST", ["replay", "at-once"]) => {
            let asked: AtOncePayload = read(body)?;
            send_at_once(state, session, &asked).await?
        }
        ("POST", ["access", "checks"]) => access(state, session, body).await?,
        ("POST", ["access", "change"]) => change(state, session, body).await?,
        ("POST", ["access", "at-once"]) => look_at_once(state, session, body).await?,
        ("POST", ["access", "around"]) => around(state, session, body).await?,
        ("POST", ["access", "other-site"]) => other_site(state, session, body).await?,
        ("POST", ["access", "token"]) => check_token(state, session, body).await?,
        ("POST", ["access", "inputs"]) => check_inputs(state, session, body).await?,
        ("POST", ["access", "params"]) => guess_parameters(state, session, body).await?,
        ("POST", ["access", "checks", _, "stop"]) => {
            Act::free("Stopped the check of access").on("access")
        }

        ("POST", ["recon", "jobs"]) => recon(body)?,
        ("POST", ["recon", "jobs", _, "stop"]) => Act::free("Stopped Recon").on("recon"),
        ("POST", ["oast", "generate"]) => Act::free("Made an OAST address").on("oast"),
        ("POST", ["oast", "callbacks", "clear"]) => plain(
            "Clear the OAST callbacks?",
            "Clear",
            "Cleared the OAST callbacks",
        )
        .on("oast")
        .risky(),

        ("POST", ["replay", "tabs", "duplicate"]) => Act::free(""),
        ("POST", ["replay", "tabs", "set-pinned" | "set-label"]) => Act::free(""),
        ("POST", ["replay", "tabs", "close"]) => {
            let tabs = session.workspace.snapshot().await.replay.tabs;
            let tab = tabs.iter().find(|tab| tab.id == text(body, "tab_id"));
            let tab = tab.ok_or("There is no such Replay tab.")?;
            let name = match tab.custom_label.trim() {
                "" => tab.sequence.to_string(),
                label => format!("“{}”", short(label, 80)),
            };
            Act::asks(
                format!("Close the Replay tab {name}?"),
                "Close",
                format!("Closed the Replay tab {name}"),
            )
            .on("replay")
            .again("Replay tabs")
            .risky()
        }

        ("POST", ["browser", "launch"]) => {
            // It gives out the port the browser is driven through.
            if body["agent"] == true {
                return Err("Only the person can open a browser to be driven.".to_string());
            }
            let mut detail = text(body, "url").to_string();
            if !matches!(text(body, "browser"), "" | "auto") {
                detail += &format!("\nBrowser: {}", text(body, "browser"));
            }
            if body["fresh"] == true {
                detail += "\nWith an empty profile";
            }
            let mut act =
                Act::asks("Open the browser?", "Open", "Opened the browser").detail(detail.trim());
            // An address can carry what the agent has read.
            if !matches!(text(body, "url"), "" | "about:blank") {
                act = act.sending(vec![Destination::url(text(body, "url"))?]);
            }
            act.always_asks = true;
            act
        }
        ("POST", ["browser", "page"]) => {
            let wanted: drive::Wanted = read(body)?;
            let steps = drive::steps(wanted.steps)?;
            let drive = state.drives.of(state, session.id());
            let drive = drive.lock().await;
            in_the_browser(state, session, &drive, &steps).await?.0
        }
        ("POST", ["browser", "preference"]) => plain(
            "Change which browser opens?",
            "Apply",
            "Changed which browser opens",
        ),
        ("POST", ["browser", "share-sign-ins"]) => switch("Share sign-ins", body),

        ("POST", ["sessions"]) => {
            let name = short(text(body, "name"), 80);
            let act = Act::asks(
                match name.as_str() {
                    "" => "Create a session?".to_string(),
                    name => format!("Create the session “{name}”?"),
                },
                "Create",
                match name.as_str() {
                    "" => "Created a session".to_string(),
                    name => format!("Created the session “{name}”"),
                },
            )
            .on("sessions");
            match body["activate"] == false {
                true => act,
                false => act
                    .detail("The proxy records into it from then on.")
                    .risky(),
            }
        }
        (_, ["sessions", id]) => of_a_session(state, method, (id, ""), body).await?,
        (_, ["sessions", id, what]) => of_a_session(state, method, (id, what), body).await?,
        ("POST", ["session-groups", "rename"]) => plain(
            "Rename a group of sessions?",
            "Rename",
            "Renamed a group of sessions",
        )
        .on("sessions")
        .again("names and groups of sessions"),
        (_, ["tcp", rest @ ..]) => of_the_relay(state, session, method, rest, body).await?,
        _ => return Err(NOT_FOR_THE_AGENT.to_string()),
    };
    act.risky |= method == Method::DELETE;
    let mut holds_another = act.holds_another.unwrap_or_default();
    if act.holds_another.is_none() {
        for to in &act.sends {
            holds_another |= crate::proxy::can_hold_another(state, &to.says).await;
        }
    }
    Ok(match holds_another {
        true => act.holding_another(),
        false => act,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::drive::Tab;

    fn card(steps: Value, page: Option<&Page>, opens: Option<BrowserKind>) -> Result<Act, String> {
        round(&drive::steps(read(&steps)?)?, page, opens, |_| false)
    }

    fn shop() -> Page {
        Page::made_up(
            "https://shop.example.com:8443/cart",
            r#"button "Sign in" @21
textbox "Name" @22 = ""
textbox "Password" @23 = (0 characters)
link "Pay" @24 https://pay.example.com/a?b=1
button @25
button "Near" @26 https://pay.example.com/b"#,
        )
    }

    #[test]
    fn a_card_about_the_browser_says_what_the_steps_do() {
        let shop = shop();
        let on = "shop.example.com:8443";
        for (step, title, detail, done, sends) in [
            (
                json!({ "do": "click", "target": "@21" }),
                format!("Click “Sign in” on {on}?"),
                "",
                format!("Clicked “Sign in” on {on}"),
                vec!["https://shop.example.com:8443"],
            ),
            (
                json!({ "do": "click", "target": "@25", "accept": true }),
                format!("Click the button, and OK to what it asks on {on}?"),
                "",
                format!("Clicked the button on {on}"),
                vec!["https://shop.example.com:8443"],
            ),
            (
                json!({ "do": "click", "target": "@24" }),
                format!("Click “Pay” on {on}?"),
                "Click “Pay” (https://pay.example.com/a?b=1)",
                format!("Clicked “Pay” on {on}"),
                vec!["https://shop.example.com:8443", "https://pay.example.com"],
            ),
            // It is a click on it.
            (
                json!({ "do": "press", "target": "@24", "text": "Enter" }),
                format!("Press Enter in “Pay” on {on}?"),
                "Press Enter in “Pay” (https://pay.example.com/a?b=1)",
                format!("Pressed Enter in “Pay” on {on}"),
                vec!["https://shop.example.com:8443", "https://pay.example.com"],
            ),
            (
                json!({ "do": "press", "target": "@24", "text": "Space" }),
                format!("Press Space in “Pay” on {on}?"),
                "",
                format!("Pressed Space in “Pay” on {on}"),
                vec!["https://shop.example.com:8443"],
            ),
            // On a button in a link it is a click.
            (
                json!({ "do": "press", "target": "@26", "text": "Space" }),
                format!("Press Space in “Near” on {on}?"),
                "Press Space in “Near” (https://pay.example.com/b)",
                format!("Pressed Space in “Near” on {on}"),
                vec!["https://shop.example.com:8443", "https://pay.example.com"],
            ),
            (
                json!({ "do": "type", "target": "@22", "text": "Ann\nClick “No”" }),
                format!("Type “Ann⏎Click “No”” into “Name” on {on}?"),
                "",
                format!("Typed into “Name” on {on}"),
                vec!["https://shop.example.com:8443"],
            ),
            (
                json!({ "do": "type", "target": "@23", "text": "12345678" }),
                format!("Type 8 characters into “Password” on {on}?"),
                "",
                format!("Typed into “Password” on {on}"),
                vec!["https://shop.example.com:8443"],
            ),
            (
                json!({ "do": "goto", "url": "https://help.example.com/a" }),
                "Open https://help.example.com/a?".to_string(),
                "",
                "Opened https://help.example.com/a".to_string(),
                vec!["https://help.example.com"],
            ),
        ] {
            let act = card(json!([step]), Some(&shop), None).unwrap();
            assert_eq!((act.title.as_str(), act.detail.as_str()), (&*title, detail));
            assert_eq!((act.done.as_str(), act.origins()), (&*done, own(&sends)));
            assert_eq!((act.button, act.again), ("Do it", Some("the browser")));
            assert!(!act.always_asks);
        }
    }

    fn own(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|text| text.to_string()).collect()
    }

    fn a_group(tabs: &[(&str, &str, Value, &str)]) -> Value {
        let tab = |(method, path, headers, body): &(&str, &str, Value, &str)| {
            json!({ "request": {
                "scheme": "https", "host": "shop.example.com", "method": method, "path": path,
                "headers": headers, "body": body,
            } })
        };
        let tabs: Vec<_> = tabs.iter().map(tab).collect();
        json!({ "session_id": Uuid::nil(), "requests": tabs })
    }

    fn card_of(group: &Value) -> Result<Act, String> {
        let asked: AtOncePayload = read(group).unwrap();
        let texts = at_once_texts(&asked.requests).into_iter();
        at_once(&asked, &texts.map(|(text, _)| text).collect::<Vec<_>>())
    }

    // It said "…" for one letter and for a megabyte alike.
    #[test]
    fn a_card_says_how_much_of_a_text_it_leaves_out() {
        let lines = "id=1\n".repeat(100);
        for (text, longest, shown) in [
            ("a".repeat(60), 60, "a".repeat(60)),
            (
                "a".repeat(61),
                60,
                "a".repeat(36) + "… and 25 more characters",
            ),
            (
                "가".repeat(5_000),
                60,
                "가".repeat(34) + "… and 4966 more characters",
            ),
            (
                lines.clone(),
                60,
                "id=1\n".repeat(5) + "…\nand 95 more lines, 475 characters",
            ),
            // All that there is room for is the number.
            ("a".repeat(30), 8, "… and 30 more characters".to_string()),
        ] {
            assert_eq!(cut(&text, longest), shown);
        }

        let detail = |text: &str| Act::asks("Send it?", "Send", "").detail(text).detail;
        assert_eq!(detail(&lines), lines);
        let long = detail(&lines.repeat(20));
        assert!(
            long.ends_with("…\nand 1207 more lines, 6039 characters"),
            "{long}"
        );
        assert!((DETAIL - 5..=DETAIL).contains(&long.chars().count()));
    }

    #[test]
    fn a_card_for_a_group_shows_what_each_of_its_requests_has() {
        let host = |more: Value| {
            let mut headers = vec![json!({ "name": "Host", "value": "shop.example.com" })];
            headers.extend(more.as_array().unwrap().clone());
            Value::from(headers)
        };
        let none = host(json!([]));
        let role = host(json!([{ "name": "X-Role", "value": "admin" }]));
        let long = "a".repeat(5_000);
        let act = card_of(&a_group(&[
            ("POST", "/transfer", none.clone(), "amount=1"),
            ("POST", "/transfer", none.clone(), "amount=9&to=eve"),
            ("PURGE", "/transfer", role, &long),
        ]))
        .unwrap();
        let line = "https://shop.example.com/transfer";
        assert_eq!(
            act.detail,
            format!(
                "POST {line}\namount=1\nPOST {line}\namount=9&to=eve\nPURGE {line}\nX-Role: admin\n{}… \
                 and 4726 more characters",
                "a".repeat(274)
            )
        );

        // None is off the card: many get less of a body each, and what does
        // not fit then is refused.
        let mut tabs = vec![("POST", "/transfer", none.clone(), &*long); 30];
        tabs.push(("DELETE", "/a/1", none.clone(), ""));
        let act = card_of(&a_group(&tabs)).unwrap();
        assert_eq!(act.detail.matches("a… and 49").count(), 30);
        assert!(act.detail.ends_with("DELETE https://shop.example.com/a/1"));
        tabs[0].1 = &long;
        assert!(card_of(&a_group(&tabs)).is_err());
    }

    // The lines were cut before they were compared.
    #[test]
    fn a_card_shows_a_change_behind_what_a_line_has_room_for() {
        let listener = |last: &str| {
            let mut clients = vec!["2001:db8:aaaa:bbbb:cccc:dddd:eeee:ffff"; 20];
            clients.push(last);
            let settings = json!({ "remote": true, "allowed_clients": clients });
            listener_lines(&json!({ "enabled": true, "settings": settings }))
        };
        let next = json!(listener("0.0.0.0/0"));
        assert_eq!(
            difference(&listener("192.0.2.1"), &next, ""),
            "− Allowed client: 192.0.2.1\n+ Allowed client: 0.0.0.0/0\n"
        );

        let config = |last: &str| {
            let pattern = "a".repeat(700) + last;
            scanner_lines(&json!({ "enabled": true, "rules": {}, "custom_rules": [{
                "name": "Marker", "target": "response_body", "pattern": pattern, "severity": "low",
            }] }))
        };
        let changed = difference(&config("b"), &json!(config("c")), "");
        assert!(
            changed.starts_with("− “Marker” in response body: aaa"),
            "{changed}"
        );
        assert!(
            changed.contains("\n+ “Marker” in response body: aaa"),
            "{changed}"
        );
    }

    // A change of where a rule is used read as "The same rules in another order".
    #[test]
    fn the_card_of_the_rules_shows_a_script_as_one_and_all_of_its_code() {
        let rule = |more: Value| {
            let mut rule = json!({
                "id": "00000000-0000-4000-8000-000000000001", "enabled": true,
                "description": "", "scope": "request", "target": "any", "search": "",
                "replace": "", "regex": false, "case_sensitive": false,
            });
            let fields = more.as_object().unwrap().clone();
            rule.as_object_mut().unwrap().extend(fields);
            serde_json::from_value::<MatchReplaceRule>(rule).unwrap()
        };
        let script = |code: &str, more: Value| {
            let mut fields = json!({
                "description": "Sign", "script": true, "replace": code,
                "used_in": ["proxy", "replay"],
            });
            let more = more.as_object().unwrap().clone();
            fields.as_object_mut().unwrap().extend(more);
            rule(fields)
        };
        let head = "Script Sign, any host, used in Proxy, Replay";
        let code = "function onRequest(r) {\n  r.path = '/a';\n}";
        let was = || vec![script(code, json!({}))];
        for (now, next, shown) in [
            (
                vec![],
                was(),
                format!("+ {head}\n+ function onRequest(r) {{\n+   r.path = '/a';\n+ }}\n"),
            ),
            (
                was(),
                vec![script(&code.replace("/a", "/b"), json!({}))],
                format!(
                    "  {head}\n  function onRequest(r) {{\n−   r.path = '/a';\n+   r.path = '/b';\n  }}\n"
                ),
            ),
            (
                was(),
                vec![],
                format!("− {head}\n− function onRequest(r) {{\n−   r.path = '/a';\n− }}\n"),
            ),
            (
                was(),
                vec![script(code, json!({ "used_in": ["proxy", "checks"] }))],
                format!("− {head}\n+ Script Sign, any host, used in Proxy, Checks\n"),
            ),
            (
                was(),
                vec![script(code, json!({ "used_in": null, "host_pattern": "a.example.com" }))],
                format!(
                    "− {head}\n+ Script Sign, a.example.com, used in Proxy, Replay, Fuzzer, Checks\n"
                ),
            ),
            // In Never ask it can be put in without a card, as long as it is off.
            (
                vec![script("onRequest = 1", json!({ "enabled": false }))],
                vec![script("onRequest = 1", json!({}))],
                format!("− {head} (off)\n+ {head}\n  onRequest = 1\n"),
            ),
            // A second one under the same ID is another one.
            (
                was(),
                [was(), was()].concat(),
                format!("+ {head}\n+ function onRequest(r) {{\n+   r.path = '/a';\n+ }}\n"),
            ),
            // What a person cannot see in a text, and a name that writes a line of its own.
            (
                vec![],
                vec![script(
                    "a // \u{202e} b\r c",
                    json!({ "description": "Sign\n+ x" }),
                )],
                "+ Script Sign + x, any host, used in Proxy, Replay\n+ a // \\u{202e} b\\u{d} c\n".into(),
            ),
            // JavaScript takes the first of these for a name.
            (
                vec![],
                vec![script("a = {\u{3164}} // \u{ad}\u{61c}\u{e0041}", json!({}))],
                format!("+ {head}\n+ a = {{\\u{{3164}}}} // \\u{{ad}}\\u{{61c}}\\u{{e0041}}\n"),
            ),
            (
                vec![rule(json!({ "search": "a", "replace": "b" }))],
                vec![rule(
                    json!({ "search": "a", "replace": "b", "used_in": ["proxy"] }),
                )],
                "− request any: a → b\n+ request any: a → b (used in Proxy)\n".into(),
            ),
        ] {
            assert_eq!(rules(&now, &next), shown);
        }
        // None of it is left out, however long it is.
        let long = format!("{}last();", "call(1);\n".repeat(2_000));
        let shown = rules(&[], &[script(&long, json!({}))]);
        assert_eq!(shown.lines().count(), 2_002);
        assert!(shown.ends_with("\n+ last();\n"));
    }

    // The query that says what `p` is stands in the address.
    #[tokio::test]
    async fn a_card_hides_a_body_by_what_stands_in_its_address() {
        let dir = std::env::temp_dir().join(format!("sniper-cards-{}", Uuid::new_v4()));
        let state = AppState::new(crate::config::AppConfig {
            data_dir: dir.clone(),
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 10,
            max_transaction_entries: 10,
            body_preview_bytes: 1024,
        })
        .unwrap();
        let session = state.session().await;
        let mut request = Destination::new("https", "example.com", None).request;
        request.path = "/graphql?query=mutation(%24p%3AID)%7Bin(password%3A%24p)%7D".into();
        request.body = r#"{"variables":{"n":"bob","p":"Vb7kQ2"}}"#.into();
        let plain = EditableRequest {
            path: "/login".into(),
            body: "user=bob\npassword=Vb7kQ2".into(),
            ..request.clone()
        };
        let shown = bodies(&state, &session, [&request, &plain].into_iter()).await;
        assert_eq!(shown[0], r#"{"variables":{"n":"bob","p":"[hidden]"}}"#);
        assert_eq!(shown[1], "user=bob\npassword=[hidden]");
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    // The name was put in front, and the end was cut off for it.
    #[test]
    fn whom_a_card_signs_in_takes_nothing_off_it() {
        let sign_ins = SignIns::load(std::env::temp_dir(), []);
        let path = format!("/{}", "a".repeat(3_900));
        let group = a_group(&[
            ("GET", &path, json!([]), ""),
            ("DELETE", "/a/1", json!([]), ""),
        ]);
        let mut act = card_of(&group).unwrap();
        act.signed_in.insert("Ann".repeat(26));
        act.sent_as(&sign_ins);
        assert!(act.detail.starts_with("As AnnAnn"));
        let end = act.detail.lines().last();
        assert_eq!(end, Some("DELETE https://shop.example.com/a/1"));
    }

    #[test]
    fn a_card_of_several_steps_has_a_line_for_each() {
        let shop = shop();
        let steps = json!([
            { "do": "type", "target": "@22", "text": "Ann" },
            { "do": "press", "text": "Enter" },
            { "do": "wait", "text": "Thank you" },
            { "do": "goto", "url": "https://help.example.com/" },
            { "do": "reload" },
        ]);
        let act = card(steps, Some(&shop), None).unwrap();
        assert_eq!(act.title, "Do this on shop.example.com:8443 and others?");
        assert_eq!(
            act.detail,
            "Type “Ann” into “Name”\nPress Enter\nWait until it shows “Thank you”\n\
             Open https://help.example.com/\nReload the page"
        );
        assert_eq!(act.done, "5 steps on shop.example.com:8443 and others");
        let sends = ["https://shop.example.com:8443", "https://help.example.com"];
        assert_eq!(act.origins(), own(&sends));

        // No step is off the card, however long the others are.
        let long = json!({ "do": "type", "target": "@22", "text": "a".repeat(5_000) });
        let mut steps = vec![long; 19];
        steps.push(json!({ "do": "click", "target": "@21" }));
        let act = card(json!(steps), Some(&shop), None).unwrap();
        assert!(act.detail.chars().count() <= DETAIL);
        assert!(act.detail.ends_with("\nClick “Sign in”"));
        assert!(act.detail.starts_with(&"Type “aaa"));
        let says = " more characters” into “Name”\n";
        assert_eq!(act.detail.matches(says).count(), 19);
    }

    #[test]
    fn a_card_names_every_site_that_the_steps_act_on() {
        let mut shop = shop();
        shop.tabs = vec![
            Tab::made_up(1, "https://shop.example.com:8443/cart"),
            Tab::made_up(2, "https://bank.example.com/transfer"),
            Tab::made_up(3, "about:blank"),
        ];
        let steps = json!([
            { "do": "press", "text": "Escape" },
            { "do": "tab", "text": "2" },
            { "do": "press", "text": "Enter" },
        ]);
        let act = card(steps, Some(&shop), None).unwrap();
        assert_eq!(act.title, "Do this on shop.example.com:8443 and others?");
        assert_eq!(
            act.detail,
            "Press Escape\nGo to tab 2 (bank.example.com)\nPress Enter"
        );
        let steps = json!([{ "do": "tab", "text": "2" }, { "do": "press", "text": "Enter" }]);
        let act = card(steps, Some(&shop), None).unwrap();
        assert_eq!(act.title, "Do this on bank.example.com?");
        let steps = json!([{ "do": "press", "text": "Escape" }, { "do": "tab", "text": "3" }]);
        let act = card(steps, Some(&shop), None).unwrap();
        assert_eq!(act.detail, "Press Escape\nGo to tab 3");
    }

    #[test]
    fn a_link_that_does_not_say_where_it_leads_is_asked_about() {
        let text =
            "- link \"Pay\" [ref=21]\n- link \"Help\" [ref=22] [url=https://shop.example.com/h]";
        let mut page = Page::made_up("https://shop.example.com/", text);
        let click = |page: &Page, target: &str| {
            let steps = json!([{ "do": "click", "target": target }]);
            card(steps, Some(page), None).unwrap()
        };
        assert!(!click(&page, "@21").always_asks);
        page.hides_links = true;
        let act = click(&page, "@21");
        assert!(act.always_asks);
        assert_eq!(act.title, "Click “Pay” on shop.example.com?");
        assert_eq!(act.detail, "Click “Pay” (its address is not shown)");
        let steps = json!([{ "do": "press", "target": "@21", "text": "Enter" }]);
        let act = card(steps, Some(&page), None).unwrap();
        assert!(act.always_asks);
        assert_eq!(
            act.detail,
            "Press Enter in “Pay” (its address is not shown)"
        );
        let act = click(&page, "@22");
        assert!(!act.always_asks);
        assert_eq!(act.detail, "Click “Help” (https://shop.example.com/h)");
    }

    #[test]
    fn a_browser_is_opened_with_a_card_that_says_what_that_means() {
        let steps = json!([{ "do": "goto", "url": "https://shop.example.com/a" }]);
        let act = card(steps.clone(), None, Some(BrowserKind::Chrome)).unwrap();
        assert_eq!(
            (act.title.as_str(), act.button),
            ("Open the browser?", "Open")
        );
        assert_eq!(
            act.detail,
            "Open https://shop.example.com/a\n\
             Programs on this computer can control this browser while it is open."
        );
        assert_eq!(act.done, "Opened https://shop.example.com/a");
        assert!(act.always_asks);
        // "Don't ask again" on a click is not about this.
        assert_eq!(act.again, None);
        let act = card(steps, None, Some(BrowserKind::Ego)).unwrap();
        assert_eq!(act.detail, "Open https://shop.example.com/a");

        // What was read in the browser before it was closed counts no more.
        let steps = json!([{ "do": "click", "target": "@21" }]);
        let error = card(steps, Some(&shop()), Some(BrowserKind::Ego)).unwrap_err();
        assert!(error.contains("begin with goto"), "{error}");
    }

    #[test]
    fn a_round_that_makes_the_page_send_nothing_needs_no_card() {
        let shop = shop();
        let steps = json!([
            { "do": "scroll", "text": "down" }, { "do": "scroll", "target": "@24" },
            { "do": "wait" }, { "do": "close" },
        ]);
        let act = card(steps, Some(&shop), None).unwrap();
        assert!(!act.needs_asking() && act.done.is_empty() && act.origins().is_empty());
        let act = card(json!([{ "do": "hand_over" }]), Some(&shop), None).unwrap();
        assert!(!act.needs_asking());
        assert_eq!(act.done, "Gave you the browser");
    }

    #[test]
    fn a_step_on_what_was_not_read_is_refused() {
        let shop = shop();
        let click = json!([{ "do": "click", "target": "@7" }]);
        for page in [Some(&shop), None] {
            let error = card(click.clone(), page, None).unwrap_err();
            assert_eq!(error, "@7 is not on the page you read last. Read it again.");
        }
        let framed = Page::made_up("https://shop.example.com/", "iframe \"Pay\" @1\nIframe @2");
        for target in ["@1", "@2"] {
            let steps = json!([{ "do": "click", "target": target }]);
            let error = card(steps, Some(&framed), None).unwrap_err();
            assert!(error.contains("is a frame"), "{error}");
        }
        let blank = Page::made_up("about:blank", "button \"a\" @1");
        let steps = json!([{ "do": "click", "target": "@1" }]);
        let error = card(steps, Some(&blank), None).unwrap_err();
        assert!(error.contains("not one of a site"), "{error}");
        let error = card(json!([{ "do": "tab", "text": "3" }]), Some(&shop), None).unwrap_err();
        assert!(error.contains("no tab 3"), "{error}");
    }
}
