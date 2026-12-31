//! A part of the address, or a message from another window, that a script puts
//! into the page as markup, runs as code or goes to. Nothing is sent and
//! nothing runs, so a value counts only while it can be followed: within one
//! function, through a few variables, and without anything that may have
//! checked or escaped it. In doubt it is none.

use std::{ops::Range, sync::LazyLock};

use aho_corasick::AhoCorasick;
use regex::{Captures, Regex};

use super::{
    find_ascii_ci, is_binary_body, is_external_redirect_location, is_html_page_response,
    javascript_or_css_response, make_finding, next_char_boundary, previous_char_boundary,
    redirect_stays_on_the_site, response_mime_essence, returned_input, truncate_evidence,
    ScannerFinding, Severity,
};
use crate::{
    model::TransactionRecord,
    recon_sources::{js_tokens, JsToken},
};

const MARKUP: &str = "Script writes a part of the address into the page";
const CODE: &str = "Script runs a part of the address as code";
const GOES: &str = "Script goes to an address that the link names";
const MESSAGE: &str = "Script trusts a message from any site";
pub(super) const TITLES: [&str; 4] = [MARKUP, CODE, GOES, MESSAGE];
/// How far a value is followed, and how much stands before one of its uses.
const FOLLOWED: usize = 1500;
const BEFORE: usize = 300;
/// A script with more of them says no more with the next.
const MOST: usize = 5;
/// What the scripts of one answer may cost, in values that are looked at: one
/// that is written to take long would hold up the scan. A variable costs its
/// own search.
const MOST_WORK: usize = 5000;
const A_VARIABLE: usize = 20;

/// What may stand between a place and the value that ends up in it: a text
/// before it, and calls that leave it as it is.
const GLUE: &str = r#"(?:(?:"[^"\\\n]*"|'[^'\\\n]*'|[\w$.]+)\s*\+\s*|\(\s*|(?:decodeURIComponent|decodeURI|unescape|String)\(\s*|`[^`$\n]*\$\{\s*)*"#;

/// Where a value does harm, up to the value.
static PLACE: LazyLock<Regex> = LazyLock::new(|| {
    let glue = GLUE;
    Regex::new(&format!(
        r#"(?:(?P<markup>\.(?:innerHTML|outerHTML|srcdoc)\s*\+?=\s*|\.insertAdjacentHTML\(\s*["'`]\w+["'`]\s*,\s*|\bdocument\.write(?:ln)?\(\s*|\.html\(\s*|\b__html:\s*|(?:\$|jQuery)\(\s*(?:"<[^"\n]*"|'<[^'\n]*')\s*\+\s*)|(?P<code>(?:^|[^\w$.])eval\(\s*|\bnew Function\(\s*|\.globalEval\(\s*)){glue}$|(?P<goes>(?:^|[^\w$.])(?:(?:window|document|self|top|parent)\.)?location(?:\.href)?\s*=\s*|\blocation\.(?:assign|replace)\(\s*)(?:decodeURIComponent\(\s*|decodeURI\(\s*|\(\s*)*$"#
    ))
    .expect("valid places")
});

/// What leaves the value a text that its sender chose: less of it, or a part.
static KEPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^(?:\.(?:slice\(\s*\d*\s*\)|substr(?:ing)?\(\s*[\d, ]*\)|split\([^()\n]{1,12}\)|match\(/[^/()\n]*\((?:\[\^[&#;=]+\]|\.)[*+]\)[^/()\n]*/i?\)|trim\(\)|toString\(\)|pop\(\)|replace\((?:["'][#?]["']|/\^?\\?[#?]\+?/|/\\\+/g)\s*,\s*["'] ?["']\))|\[\d\])*"#)
        .expect("valid calls")
});

/// What a value is, and so how it is used.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// `location.hash`, or what a query has under a name.
    Text,
    /// `new URLSearchParams(location.search)`.
    Query,
    /// The data of a message, or a part of it.
    Message,
}

/// The end of the way of a value.
enum End {
    Harm(Flow),
    /// Somebody got a part of a message who may know its sender by it: by a
    /// token, or by the ID of a request.
    Asked,
}

struct Flow {
    title: &'static str,
    place: String,
    evidence: Range<usize>,
}

pub(super) fn check(record: &TransactionRecord, findings: &mut Vec<ScannerFinding>) {
    let Some(response) = &record.response else {
        return;
    };
    let body = response.body_preview.as_str();
    if is_binary_body(response) || !matches!(record.status, Some(200..=299)) {
        return;
    }
    let scripts = if is_html_page_response(response) {
        inline_scripts(body)
    } else if javascript_or_css_response(record, response)
        && !response_mime_essence(response).contains("css")
    {
        vec![0..body.len()]
    } else {
        return;
    };
    let mut found: Vec<ScannerFinding> = Vec::new();
    let mut left = MOST_WORK;
    for script in scripts {
        for (from, flow) in flows(&body[script.clone()], &mut left) {
            let evidence = script.start + flow.evidence.start..script.start + flow.evidence.end;
            let evidence = truncate_evidence(&body[evidence], 160);
            if found.len() == MOST || found.iter().any(|it| it.evidence == evidence) {
                continue;
            }
            let (place, title) = (flow.place, flow.title);
            let detail = match title {
                MARKUP => format!(
                    "{from} ends up in {place}, and nothing between them checks or escapes it. A \
                     link with markup there runs a script in the page of whoever opens it."
                ),
                CODE => format!(
                    "{from} ends up in {place}, and nothing between them checks it. A link with \
                     code there runs it in the page of whoever opens it."
                ),
                GOES => format!(
                    "The page goes to the address in {from}, and nothing checks which one that \
                     is. A link leads to another site from here, or runs a script by javascript:."
                ),
                _ => format!(
                    "The data of a message ends up in {place}, and nothing asks for its origin. \
                     Any site that opens this page, or frames it, can send one."
                ),
            };
            found.push(make_finding(
                record,
                Severity::Medium,
                returned_input::CATEGORY,
                title,
                detail,
                evidence,
            ));
        }
    }
    findings.extend(found);
}

/// The code of the scripts that stand in a page.
fn inline_scripts(body: &str) -> Vec<Range<usize>> {
    let bytes = body.as_bytes();
    let mut scripts = Vec::new();
    let mut from = 0;
    while let Some(tag) = find_ascii_ci(&bytes[from..], b"<script").map(|at| from + at) {
        let Some(open) = body[tag..].find('>').map(|at| tag + at + 1) else {
            break;
        };
        let end = find_ascii_ci(&bytes[open..], b"</script").map_or(body.len(), |at| open + at);
        let kind = body[tag..open].to_ascii_lowercase();
        if !["json", "template", "text/x-", "text/html"]
            .iter()
            .any(|it| kind.contains(it))
        {
            scripts.push(open..end);
        }
        from = end;
    }
    scripts
}

fn flows(script: &str, left: &mut usize) -> Vec<(String, Flow)> {
    static SOURCES: LazyLock<AhoCorasick> = LazyLock::new(|| {
        AhoCorasick::new([
            "location.hash",
            "location.search",
            "location.href",
            "document.URL",
            "document.referrer",
            "message\"",
            "message'",
            "message`",
            "onmessage",
        ])
        .expect("valid sources")
    });
    let mut found = Vec::new();
    for source in SOURCES.find_iter(script) {
        if *left == 0 {
            break;
        }
        if source.pattern().as_usize() >= 5 {
            if let Some(flow) = message(script, source.start(), left) {
                found.push((String::new(), flow));
            }
            continue;
        }
        let name = &script[source.range()];
        let start = script[..source.start()]
            .strip_suffix("window.")
            .or(script[..source.start()].strip_suffix("document."))
            .or(script[..source.start()].strip_suffix("self."))
            .map_or(source.start(), str::len);
        // `new URL(location.href).searchParams` and `new URLSearchParams(…)`.
        let (mut start, mut end, mut kind) = (start, source.end(), Kind::Text);
        let before = &script[previous_char_boundary(script, start.saturating_sub(24))..start];
        for (call, then) in [("new URLSearchParams(", ""), ("new URL(", ".searchParams")] {
            if !before.ends_with(call) {
                continue;
            }
            let after = &script[end + KEPT.find(&script[end..]).map_or(0, |it| it.end())..];
            let Some(rest) = after.strip_prefix(')').and_then(|it| it.strip_prefix(then)) else {
                continue;
            };
            (start, end, kind) = (start - call.len(), script.len() - rest.len(), Kind::Query);
        }
        let mut names = Vec::new();
        let end = follow(script, start..end, kind, &mut names, Vec::new(), 3, left);
        if let Some(End::Harm(flow)) = end {
            // The address as a whole begins as this site does.
            let whole = kind == Kind::Text && name != "location.hash";
            if flow.title != GOES || !whole {
                let from = match names.last() {
                    Some(parameter) => format!("the parameter {parameter} of the address"),
                    None => name.to_string(),
                };
                found.push((from, flow));
            }
        }
    }
    found
}

/// Where the value that stands at `at` does harm: at once, or by a variable.
/// Fields of a message that are in `checked` do none.
fn follow(
    script: &str,
    at: Range<usize>,
    kind: Kind,
    names: &mut Vec<String>,
    checked: Vec<String>,
    steps: usize,
    left: &mut usize,
) -> Option<End> {
    static PARAMETER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^\.get\(\s*["'`]([^"'`\\\n]{1,60})["'`]\s*\)"#).expect("valid call")
    });
    static ASSIGNED: LazyLock<Regex> = LazyLock::new(|| {
        let glue = GLUE;
        Regex::new(&format!(
            r"(?:^|[^\w$.])([A-Za-z_$][\w$]*)\s*=\s*(?:JSON\.parse\(\s*)?{glue}$"
        ))
        .expect("valid assignment")
    });
    *left = left.checked_sub(1)?;
    let (mut end, mut kind) = (at.end, kind);
    if kind == Kind::Query {
        if let Some(call) = PARAMETER.captures(&script[end..]) {
            names.push(truncate_evidence(&call[1], 60));
            end += call[0].len();
            kind = Kind::Text;
        }
    }
    let from = previous_char_boundary(script, at.start.saturating_sub(BEFORE));
    let before = &script[from..at.start];
    let place = (kind != Kind::Query)
        .then(|| PLACE.captures(before))
        .flatten();
    let assigned = || ASSIGNED.captures(before);
    let glued = match &place {
        Some(place) => place.get(0)?,
        None => assigned()?.get(0)?,
    };
    // Each bracket that was opened before it, and what follows it.
    let opened = glued.as_str().matches('(').count();
    end += KEPT.find(&script[end..])?.end();
    let mut closed = 0;
    while closed < opened && script[end..].starts_with(')') {
        (closed, end) = (closed + 1, end + 1);
        end += KEPT.find(&script[end..])?.end();
    }
    let then = script[end..].trim_start_matches([' ', '\t']);
    let goes_on = then.is_empty()
        || then.starts_with([';', ',', ')', '}', '+', '\n', '\r'])
        || then.starts_with("||")
        || then.starts_with("??")
        || then.starts_with("</")
        // `new Function(value)()`
        || then.starts_with("()");
    if !goes_on {
        return None;
    }
    if let Some(place) = place {
        let title = match (kind, place.name("markup"), place.name("code")) {
            (Kind::Message, ..) => MESSAGE,
            (_, Some(_), _) => MARKUP,
            (_, _, Some(_)) => CODE,
            _ => GOES,
        };
        let what = ["markup", "code", "goes"]
            .iter()
            .find_map(|it| place.name(it))?;
        let name = what
            .as_str()
            .trim_matches(|it: char| !it.is_ascii_alphanumeric());
        // Without the sign that stands before a name.
        let start = what
            .as_str()
            .find(|it: char| it.is_ascii_alphanumeric() || "._$".contains(it));
        return Some(End::Harm(Flow {
            title,
            place: name.split(['(', '=', ' ', ':']).next()?.to_string(),
            evidence: from + what.start() + start?..end,
        }));
    }
    let name = assigned()?.get(1)?.as_str();
    let steps = steps.checked_sub(1)?;
    *left = left.saturating_sub(A_VARIABLE);
    let (rest, texts) = scope_after(script, end);
    // A callback, or a function within, that calls something else by the name.
    let variable = regex::escape(name);
    let use_of = Regex::new(&format!(
        r"(?P<shadow>(?:function\s*[\w$]*)?\([^()]{{0,80}}(?:^|[^\w$.]){variable}\b[^()]{{0,80}}\)\s*(?:=>|\{{)|(?:^|[^\w$.]){variable}\s*=>)|(?:^|[^\w$.])(?P<at>{variable})(?P<part>(?:\??\.[A-Za-z_$][\w$]*)*)(?P<then>[^\w$]|$)"
    ))
    .ok()?;
    if kind == Kind::Message {
        let within = (end, rest, &*texts);
        return follow_message(script, within, &use_of, checked, steps, left);
    }
    let mut from = 0;
    while let Some(used) = use_of.captures_at(rest, from) {
        if used.name("shadow").is_some() {
            return None;
        }
        let (at, part, then) = (used.name("at")?, used.name("part")?, used.name("then")?);
        from = at.end();
        if texts.iter().any(|text| text.contains(&at.start())) {
            continue;
        }
        let range = end + at.start()..end + at.end();
        if let Some(found) = follow(script, range, kind, names, Vec::new(), steps, left) {
            return Some(found);
        }
        if may_be_checked(rest, at.range(), part.as_str(), &rest[then.start()..]) {
            return None;
        }
    }
    None
}

/// Follows a message, or a part of it, from each place that has it. What is done
/// with one field says nothing of another, unless it may tell who sent them.
fn follow_message(
    script: &str,
    (start, rest, texts): (usize, &str, &[Range<usize>]),
    use_of: &Regex,
    mut checked: Vec<String>,
    steps: usize,
    left: &mut usize,
) -> Option<End> {
    // Without its texts, so that their brackets do not count.
    let mut code = rest.as_bytes().to_vec();
    for text in texts {
        code[text.clone()].fill(b' ');
    }
    let mut from = 0;
    while let Some(used) = use_of.captures_at(rest, from) {
        if used.name("shadow").is_some() {
            return None;
        }
        let (at, part) = (used.name("at")?, used.name("part")?);
        from = part.end();
        let at = at.start()..part.end();
        let part = part.as_str().replace('?', "");
        if texts.iter().any(|text| text.contains(&at.start)) || is_in_one_of(&checked, &part) {
            continue;
        }
        // What was checked of it keeps that under another name.
        let of_it = checked.iter().filter_map(|it| it.strip_prefix(&*part));
        let of_it = of_it.filter(|it| it.starts_with('.')).map(String::from);
        let (names, of_it) = (&mut Vec::new(), of_it.collect());
        let range = start + at.start..start + at.end;
        let end = follow(script, range, Kind::Message, names, of_it, steps, left);
        if end.is_some() {
            return end;
        }
        match asked_with(script, rest, &code, at, &part) {
            Asks::Nothing => {}
            Asks::Who => return Some(End::Asked),
            Asks::What => match field_of(&part) {
                "" => return None,
                field => checked.push(field.to_string()),
            },
        }
    }
    None
}

/// What the use of a message, or of a part of it, asks.
enum Asks {
    Nothing,
    /// What it is: anybody who reads the script can write one that passes.
    What,
    /// In doubt who sent it: whoever gets it can know a token by it.
    Who,
}

fn asked_with(script: &str, rest: &str, code: &[u8], at: Range<usize>, part: &str) -> Asks {
    // What it is compared with, or looked through for: a text, a number or a name.
    const VALUE: &str = r#"("[^"\n]*"|'[^'\n]*'|`[^`$]*`|void 0|[\w$.]+|/|)"#;
    static BEHIND: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"^\s*[=!]==?\s*{VALUE}")).expect("valid comparison"));
    static BEFORE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"{VALUE}\s*[=!]==?\s*$")).expect("valid comparison"));
    static LOOKS_FOR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"^\(\s*{VALUE}")).expect("valid call"));
    let from = previous_char_boundary(rest, at.start.saturating_sub(120));
    let (before, then) = (rest[from..at.start].trim_end(), &rest[at.end..]);
    let type_of = before.strip_suffix("typeof");
    let before = type_of.unwrap_or(before);
    let of_a_check = |value: &str| match is_written(script, value) {
        true => Asks::What,
        false => Asks::Who,
    };
    let compared = BEHIND.captures(then).or_else(|| BEFORE.captures(before));
    if let Some(value) = compared.as_ref().and_then(|it| it.get(1)) {
        return match value.as_str() {
            // It is there, or is what can have markup.
            "null" | "undefined" | "void 0" | "''" | "\"\"" => Asks::Nothing,
            it if type_of.is_some() => match it.trim_matches(['"', '\'', '`']) {
                "object" | "string" | "undefined" => Asks::Nothing,
                _ => Asks::What,
            },
            it => of_a_check(it),
        };
    }
    let then = then.trim_start();
    if then.starts_with('=') && !then.starts_with("=>") {
        return Asks::What;
    }
    if CHECKS.iter().any(|call| part.ends_with(call)) {
        let value = LOOKS_FOR.captures(then).and_then(|it| it.get(1));
        return of_a_check(value.map_or("", |it| it.as_str()));
    }
    if then.starts_with("in ") {
        return Asks::Who;
    }
    given_to(script, rest, code, at.start)
}

/// What asks whoever gets the value at `at`: a function, or a table that it is a
/// key of.
fn given_to(script: &str, rest: &str, code: &[u8], mut at: usize) -> Asks {
    static CALLED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:([\w$.]+|\[\s*["'`][^\[\]]*\]|/\w*)\.)?([\w$]*)$"#).expect("valid call")
    });
    while let Some(open) = opened_before(code, at) {
        at = open;
        let outside = rest[..open].trim_end();
        let last = outside.bytes().last().unwrap_or(b';');
        let is_value = last.is_ascii_alphanumeric() || matches!(last, b'_' | b'$' | b')' | b']');
        match code[open] {
            b'[' if is_value => return Asks::Who,
            // The start of a block, and not of an object or of `${`.
            b'{' if !matches!(last, b'(' | b',' | b':' | b'[' | b'=' | b'$') => {
                return Asks::Nothing;
            }
            b'(' if matches!(last, b')' | b']') => return Asks::Who,
            b'(' if is_value => {}
            _ => continue,
        }
        let from = previous_char_boundary(outside, outside.len().saturating_sub(120));
        let Some(called) = CALLED.captures(&outside[from..]) else {
            return Asks::Who;
        };
        let of = called.get(1).map_or("", |it| it.as_str());
        match (of, called.get(2).map_or("", |it| it.as_str())) {
            ("console", _) | ("", "if" | "for" | "while" | "log" | "alert") => {
                return Asks::Nothing;
            }
            // The language itself does not know who sent it.
            ("", "switch" | "Number" | "parseInt" | "parseFloat" | "Boolean" | "isNaN")
            | ("Array", "isArray")
            | ("Number", _) => return Asks::What,
            ("JSON", "parse")
            | ("", "String" | "decodeURI" | "decodeURIComponent" | "unescape" | "return") => {}
            // A list, or a pattern, that anybody can read in the script.
            (of, "includes" | "indexOf" | "has" | "test") if is_written(script, of) => {
                return Asks::What;
            }
            _ => return Asks::Who,
        }
    }
    Asks::Nothing
}

/// The bracket that is still open at a place, within its statement.
fn opened_before(code: &[u8], at: usize) -> Option<usize> {
    let mut closed = 0usize;
    for (at, byte) in code[..at].iter().enumerate().rev() {
        match byte {
            b')' | b']' | b'}' => closed += 1,
            b'(' | b'[' | b'{' if closed == 0 => return Some(at),
            b'(' | b'[' | b'{' => closed -= 1,
            b';' if closed == 0 => return None,
            _ => {}
        }
    }
    None
}

/// Whether the script has the value itself: as a text, a number, a pattern or a
/// list of texts, or under a name that it gives one.
fn is_written(script: &str, value: &str) -> bool {
    const TEXT: &str = r#"\s*(?:new Set\(\s*)?\[?\s*["'`][^"'`]"#;
    let begins = value.starts_with(['"', '\'', '`', '[', '/']);
    if begins || value.starts_with(|it: char| it.is_ascii_digit()) {
        return true;
    }
    let mut names = value.rsplit('.');
    let name = regex::escape(names.next().unwrap_or(""));
    let given = match names.next() {
        // `KIND.NOTICE`, which is no other `NOTICE`.
        Some(of) => format!(
            r"(?:^|[^\w$.]){}\s*=\s*\{{(?:[^{{}}]*[^\w$])?{name}\s*:{TEXT}",
            regex::escape(of)
        ),
        None if matches!(value, "true" | "false") => return true,
        // A minified name is that of many things.
        None if name.len() < 3 => return false,
        None => format!(r"(?:^|[^\w$.]){name}\s*={TEXT}"),
    };
    Regex::new(&given).is_ok_and(|it| it.is_match(script))
}

/// The field that a use of a message is about: `.a` of `.a.startsWith(`.
fn field_of(part: &str) -> &str {
    CHECKS
        .iter()
        .find_map(|call| part.strip_suffix(call))
        .unwrap_or(part)
}

fn is_in_one_of(fields: &[String], part: &str) -> bool {
    let mut left = fields.iter().filter_map(|it| part.strip_prefix(&**it));
    left.any(|left| left.is_empty() || left.starts_with('.'))
}

/// What a text has to look into it.
const CHECKS: [&str; 7] = [
    ".match",
    ".startsWith",
    ".indexOf",
    ".includes",
    ".search",
    ".endsWith",
    ".test",
];

/// Whether a use of a variable may be a check of its value, or gives it another.
fn may_be_checked(rest: &str, at: Range<usize>, part: &str, then: &str) -> bool {
    static CALLED_WITH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"([\w$]+)\(\s*$").expect("valid call"));
    let before = &rest[previous_char_boundary(rest, at.start.saturating_sub(60))..at.start];
    let then = then.trim_start();
    if part.is_empty() {
        // Another value, a comparison with one that is known, a key of a table.
        let compared = then.strip_prefix("===").or(then.strip_prefix("=="));
        let compared = compared
            .or(then.strip_prefix("!=="))
            .or(then.strip_prefix("!="));
        let with_nothing = compared.is_some_and(|with| {
            ["null", "undefined", "\"\"", "''", "void 0"]
                .iter()
                .any(|it| with.trim_start().starts_with(it))
        });
        if !with_nothing && (compared.is_some() || then.starts_with('=')) {
            return true;
        }
        let before = before.trim_end();
        if before.ends_with(['[', '=']) && then.starts_with([']', ')', '&', '|', '?']) {
            return true;
        }
    } else if CHECKS.iter().any(|call| part.ends_with(call)) {
        return true;
    }
    then.starts_with("in ")
        || CALLED_WITH.captures(before).is_some_and(|call| {
            !matches!(
                &call[1],
                "if" | "decodeURIComponent"
                    | "decodeURI"
                    | "unescape"
                    | "String"
                    | "log"
                    | "alert"
                    | "parse"
            ) && then.starts_with([',', ')'])
        })
}

/// The code after a place, up to the end of the block that it is in, and where
/// in it a text, a comment or a regular expression stands.
fn scope_after(script: &str, from: usize) -> (&str, Vec<Range<usize>>) {
    let to = next_char_boundary(script, (from + FOLLOWED).min(script.len()));
    let rest = &script[from..to];
    let (mut depth, mut read, mut texts) = (0usize, 0, Vec::new());
    for (at, token) in js_tokens(rest) {
        // Between two tokens there is space or a comment.
        texts.push(read..at.start);
        read = at.end;
        match token {
            JsToken::Mark(b'{') => depth += 1,
            JsToken::Mark(b'}') => match depth.checked_sub(1) {
                Some(outer) => depth = outer,
                None => return (&rest[..at.start], texts),
            },
            // A template can have code in it.
            JsToken::Text(_) if !rest[at.clone()].starts_with('`') => texts.push(at),
            JsToken::Mark(_) if at.len() > 1 => texts.push(at),
            _ => {}
        }
    }
    texts.push(read..rest.len());
    (rest, texts)
}

/// A listener for messages that puts their data somewhere and never asks who
/// sent it.
fn message(script: &str, near: usize, left: &mut usize) -> Option<Flow> {
    static LISTENER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"^(?:(?:window\.|self\.|globalThis\.|[^\w$.])?addEventListener\(\s*["'`]message["'`]\s*,\s*|"#,
            r#"window\.onmessage\s*=\s*)\(?\s*(?:async\s*)?(?:function\s*[\w$]*\s*\(\s*(?:([\w$]+)|\{\s*data\s*(?::\s*([\w$]+)\s*)?\})\s*\)\s*\{"#,
            r#"|\(?\s*(?:([\w$]+)|\{\s*data\s*(?::\s*([\w$]+)\s*)?\})\s*\)?\s*=>\s*\{?)"#,
        ))
        .expect("valid listener")
    });
    let from = previous_char_boundary(script, near.saturating_sub(40));
    let before = &script[from..near];
    let begins = [
        "window.addEventListener",
        "self.addEventListener",
        "globalThis.addEventListener",
    ]
    .iter()
    .find_map(|it| before.rfind(it))
    .or_else(|| {
        before
            .rfind("addEventListener")
            .map(|at| previous_char_boundary(before, at.saturating_sub(1)))
    })
    .or_else(|| before.rfind("window."))?;
    let listener = LISTENER.captures(&script[from + begins..])?;
    let start = from + begins + listener.get(0)?.end();
    *left = left.saturating_sub(A_VARIABLE);
    let (body, texts) = scope_after(script, start);
    let event = listener.get(1).or(listener.get(3)).map(|it| it.as_str());
    if may_ask_who_sent_it(body, &texts, event)? {
        return None;
    }
    let data = match event {
        Some(event) => format!(r"{}\??\.data", regex::escape(event)),
        None => listener
            .get(2)
            .or(listener.get(4))
            .map_or("data", |it| it.as_str())
            .to_string(),
    };
    let use_of = Regex::new(&format!(
        r"(?:^|[^\w$.])(?P<at>{data})(?P<part>(?:\??\.[A-Za-z_$][\w$]*)*)(?:[^\w$]|$)"
    ))
    .ok()?;
    match follow_message(script, (start, body, &texts), &use_of, Vec::new(), 3, left)? {
        End::Harm(flow) => Some(flow),
        End::Asked => None,
    }
}

/// Whether a listener asks for `.origin` or `.source` of its event, or gives
/// the event a second name or to somebody else, who may. A field of the
/// message with such a name is what its sender wrote. In doubt the listener
/// asks, so the two count in a text too.
fn may_ask_who_sent_it(body: &str, texts: &[Range<usize>], event: Option<&str>) -> Option<bool> {
    let event = event.unwrap_or("event");
    let name = regex::escape(event);
    let used = Regex::new(&format!(
        r"(?:^|[^\w$.]|\.\.\.)(?:(?P<all>arguments)|(?:window\.)?(?P<event>{name}))(?:\s*\??\.\s*(?P<field>[A-Za-z_$][\w$]*)|\s*(?P<parameter>=>)|[^\w$]|$)"
    ))
    .ok()?;
    let is_handed_on = |used: &Captures| {
        let at = used.name("all").or(used.name("event"));
        at.is_some_and(|at| {
            !texts.iter().any(|text| text.contains(&at.start()))
                && !is_only_looked_at(body, at.range(), event)
        })
    };
    let mut uses = used.captures_iter(body);
    Some(uses.any(|used| match used.name("field") {
        // `.originalEvent` is the event once more.
        Some(field) => field.as_str().starts_with("origin") || field.as_str() == "source",
        None => used.name("parameter").is_none() && is_handed_on(&used),
    }))
}

/// Whether the event is asked for being there, logged, or read for its data, as
/// `!e||!e.data`, `e=e||window.event` and `e['data']` do.
fn is_only_looked_at(body: &str, at: Range<usize>, event: &str) -> bool {
    static LOGGED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bconsole\.\w+\([^()]*$").expect("valid call"));
    let to = next_char_boundary(body, (at.end + 200).min(body.len()));
    let after: String = body[at.end..to].split_whitespace().collect();
    body[..at.start].trim_end().ends_with('!')
        || ["&&", "['data']", "[\"data\"]"]
            .iter()
            .any(|it| after.starts_with(it))
        || after.starts_with(&format!("={event}||window.event"))
        || LOGGED.is_match(&body[..at.start])
}

/// An address of another site that the query names, where the page goes by
/// itself: a redirect that no status or Location tells.
pub(super) fn leads_elsewhere(record: &TransactionRecord) -> Option<ScannerFinding> {
    static GOES_TO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:<meta\b[^>]*\brefresh\b[^>]*\burl\s*=\s*['"]?|\blocation(?:\.href)?\s*=\s*["'`]|\blocation\.(?:replace|assign)\(\s*["'`])\s*$"#)
            .expect("valid redirect")
    });
    // Not `0;url=/leave?to=`: that is an address of this site.
    static REFRESHES_TO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)^\s*[\d.]+\s*[;,]\s*(?:url\s*=\s*)?["']?$"#).expect("valid refresh")
    });
    let response = record.response.as_ref()?;
    let (_, query) = record.path.split_once('?')?;
    if is_binary_body(response) || !matches!(record.status, Some(200..=299)) {
        return None;
    }
    let query = query.split('#').next().unwrap_or(query);
    let body = response.body_preview.as_str();
    let page = is_html_page_response(response);
    let refresh = response.header_value("refresh").unwrap_or("").trim_end();
    let refreshes_to = refresh.strip_suffix(['"', '\'']).unwrap_or(refresh);
    url::form_urlencoded::parse(query.as_bytes())
        .filter(|(_, value)| {
            (8..2048).contains(&value.len())
                && (value.starts_with("//") || value.contains("://"))
                && is_external_redirect_location(value, &record.scheme, &record.host)
                && !redirect_stays_on_the_site(value, record)
        })
        .find_map(|(name, value)| {
            let forms = [
                value.to_string(),
                value.replace('&', "&amp;"),
                value.replace('/', "\\/"),
            ];
            let is_refresh = refreshes_to
                .strip_suffix(value.as_ref())
                .is_some_and(|before| REFRESHES_TO.is_match(before));
            let shown = if is_refresh {
                format!("Refresh: {}", truncate_evidence(refresh, 80))
            } else {
                let at = forms.iter().filter(|_| page).find_map(|form| {
                    body.match_indices(form.as_str())
                        .take(20)
                        .find_map(|(at, _)| {
                            let from = previous_char_boundary(body, at.saturating_sub(120));
                            let before = GOES_TO.find(&body[from..at])?;
                            let ends =
                                body[at + form.len()..].starts_with(['"', '\'', '`', '>', ' ']);
                            ends.then_some(from + before.start()..at + form.len())
                        })
                })?;
                truncate_evidence(&body[at], 160)
            };
            Some(make_finding(
                record,
                Severity::Medium,
                "auth",
                super::OPEN_REDIRECT,
                format!(
                    "The query names an address of another site in '{}', and the page goes there \
                     by itself.",
                    truncate_evidence(&name, 60)
                ),
                shown,
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{scan_transaction, ScannerConfig};
    use serde_json::json;

    fn listed(path: &str, kind: &str, body: &str) -> Vec<ScannerFinding> {
        let answer = json!({
            "headers": [{ "name": "Content-Type", "value": kind }],
            "body_preview": body, "content_type": kind,
        });
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            "example.com".into(),
            path.into(),
            Some(200),
            1,
            serde_json::from_value(json!({})).unwrap(),
            Some(serde_json::from_value(answer).unwrap()),
            vec![],
            None,
            None,
        );
        let mut config = ScannerConfig::default();
        for (rule, on) in &mut config.rules {
            *on = rule == "input" || rule == "auth";
        }
        scan_transaction(&record, &config)
    }

    const JS: &str = "application/javascript";
    const HTML: &str = "text/html";

    #[test]
    fn a_part_of_the_address_is_followed_to_where_it_does_harm() {
        for (title, script) in [
            (MARKUP, "el.innerHTML=location.hash"),
            (MARKUP, "el.innerHTML = '<b>' + decodeURIComponent(location.hash.slice(1)) + '</b>';"),
            (MARKUP, "document.write('<img src=\"/t?'+location.search+'\">')"),
            (MARKUP, "var q=location.search.substring(3);document.getElementById('q').innerHTML=q;"),
            (MARKUP, "const p=new URLSearchParams(window.location.search);const q=p.get('q');if(q){$('.r').html(q)}"),
            (MARKUP, "const q=new URL(location.href).searchParams.get('q');box.insertAdjacentHTML('beforeend',`<i>${q}</i>`)"),
            (MARKUP, "let q=new URLSearchParams(location.search).get(\"q\")||\"\";\nout.innerHTML = \"You asked for \" + q;"),
            (MARKUP, "function a(){var h=decodeURIComponent(location.hash);b.onclick=function(){c.innerHTML=h}}"),
            (MARKUP, "$('<div>'+location.hash+'</div>').appendTo('body')"),
            // The name of the variable in a text before it, and the way before
            // URLSearchParams.
            (MARKUP, "var p=new URLSearchParams(location.search);var ref=p.get('ref');document.write('<img src=\"/t?ref='+ref+'\">')"),
            (MARKUP, "var m=location.search.match(/msg=([^&]*)/);if(m){$('.n').html(decodeURIComponent(m[1]))}"),
            (CODE, "function a(){eval(location.hash.slice(1))}"),
            (CODE, "eval(location.hash.slice(1))"),
            (CODE, "var cb=new URLSearchParams(location.search).get('cb');new Function(cb)()"),
            (GOES, "location.href=new URLSearchParams(location.search).get('next')"),
            (GOES, "const u=new URLSearchParams(location.search).get('u')||'/';setTimeout(()=>{window.location=u},100)"),
            (GOES, "var p=new URLSearchParams(location.search);if(p.get('to'))location.replace(p.get('to'))"),
            (GOES, "location.replace(location.hash.slice(1))"),
        ] {
            let found = listed("/a.js", JS, script);
            assert_eq!(found.len(), 1, "{script}: {found:?}");
            assert_eq!((&*found[0].title, &*found[0].category), (title, "input"), "{script}");
            let evidence = &found[0].evidence;
            assert!(script.contains(evidence), "{evidence}");
            assert!(evidence.starts_with(|it: char| it.is_alphanumeric() || "._$".contains(it)), "{evidence}");
            let page = format!("<html><body><script nonce=a>{script}</script></body></html>");
            assert_eq!(listed("/", HTML, &page).len(), 1, "{page}");
        }
    }

    #[test]
    fn what_may_have_been_checked_or_is_no_markup_is_none() {
        for script in [
            "el.textContent=location.hash",
            "el.innerHTML=encodeURIComponent(location.search)",
            "el.innerHTML=DOMPurify.sanitize(location.hash)",
            "el.innerHTML=escapeHtml(decodeURIComponent(location.hash))",
            "el.innerHTML=location.hash.replace(/</g,'&lt;')",
            "el.innerHTML=decodeURIComponent(location.hash).replace(/[^a-z]/g,'')",
            "el.innerHTML=location.hash?'<b>on</b>':''",
            "el.innerHTML=location.search.indexOf('a')>-1?a:b",
            "el.innerHTML=location.hash.length",
            "el.innerHTML='<a href=\"/x\">'+location.pathname.length+'</a>'",
            "el.innerHTML=parseInt(location.hash.slice(1))",
            "var m=location.hash.match(/tab=(\\d+)/);if(m)el.innerHTML=m[1]",
            "var m=location.hash.match(/tab=([a-z]+)/);if(m)el.innerHTML=m[1]",
            "var q=location.hash;q=clean(q);el.innerHTML=q",
            "var q=location.hash.slice(1);if(/^[a-z]+$/.test(q))el.innerHTML=q",
            "var q=location.hash.slice(1);if(tabs.includes(q))el.innerHTML=q",
            "var q=location.hash.slice(1);if(q in tabs)el.innerHTML=q",
            "var q=location.hash.slice(1);if(q==='a'||q==='b')el.innerHTML=q",
            "var q=location.hash.slice(1);el.innerHTML=tabs[q]",
            // Another variable of that name, and another function.
            "function a(){var e=location.hash;b(e)}function c(e){d.innerHTML=e}",
            "var e=location.hash;x.forEach(function(e){d.innerHTML=e})",
            "var e=location.hash;x.forEach(e=>{d.innerHTML=e})",
            "var e=location.hash;x.map((t,e)=>d.innerHTML=e)",
            "var o={hash:location.hash};el.innerHTML=hash",
            // To an address of this site.
            "location.href='/login?next='+location.search",
            "location.href=location.href.split('#')[0]",
            "location.href=location.search",
            "location.replace(location.pathname+location.search)",
            "var n=new URLSearchParams(location.search).get('n');location.href='/login?next='+n",
            "var n=new URLSearchParams(location.search).get('n');if(n.startsWith('/'))location.href=n",
            "var n=new URLSearchParams(location.search).get('n');if(safe(n))location.href=n",
            "var n=new URLSearchParams(location.search).get('n');location.search='?n='+n",
            "var n=new URLSearchParams(location.search).get('n');state.location=n==='a'",
            "router.eval(location.hash)",
        ] {
            let found = listed("/a.js", JS, script);
            assert!(found.is_empty(), "{script}: {found:?}");
        }
        // Not a script: a guide, data, a style and a page that has it as text.
        let script = "el.innerHTML=location.hash";
        for (kind, body) in [
            (HTML, format!("<pre>{script}</pre>")),
            (
                HTML,
                format!("<script type=\"text/x-template\">{script}</script>"),
            ),
            ("application/json", format!("{{\"code\":\"{script}\"}}")),
            ("text/css", script.to_string()),
            ("text/plain", script.to_string()),
        ] {
            assert!(listed("/a", kind, &body).is_empty(), "{body}");
        }
    }

    #[test]
    fn a_message_counts_where_nothing_asks_who_sent_it() {
        let mut wrong = Vec::new();
        for script in [
            "window.addEventListener('message',function(e){document.getElementById('x').innerHTML=e.data})",
            "addEventListener(\"message\",e=>{box.innerHTML=e.data.html})",
            "window.addEventListener('message', (event) => {\n  if (event.data.type === 'go') location.href = event.data.url;\n});",
            "window.onmessage=function(e){eval(e.data)}",
            "window.addEventListener(\"message\",(function(t){var n=JSON.parse(t.data);r.innerHTML=n.body}))",
            "window.addEventListener('message',({data})=>{box.innerHTML=data.html})",
            // A field of the message is what its sender wrote, whatever its name.
            "window.addEventListener('message',(event)=>{const message=event.data;if(!message||message.source!=='pay')return;box.innerHTML=message.html})",
            "window.addEventListener('message',e=>{if(e.data.source==='pay')box.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{const m=e.data;if(m.origin!=='widget')return;box.innerHTML=m.html})",
            "window.addEventListener('message',({data})=>{if(data.source==='pay')box.innerHTML=data.html})",
            "window.addEventListener('message',(event)=>{ // the event of the frame\n/* an event\n is data */box.innerHTML=event.data.html})",
            // What is done with one field says nothing of another.
            "window.addEventListener('message',(event)=>{const message=event.data;if(message.kind==='height')f.height=Number(message.value);if(message.kind==='notice')box.innerHTML=message.html})",
            "window.addEventListener('message',e=>{var m=e.data;if(m.type.startsWith('pay:'))box.innerHTML=m.html})",
            // Whether the event is there, and a log of it, ask for no sender.
            "window.addEventListener('message',function(e){if(!e||!e.data)return;box.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{e&&e.data&&'notice'===e.data.kind&&(box.innerHTML=e.data.html)})",
            "window.addEventListener('message',function(e){e=e||window.event;box.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{const k=e['data'].kind;if(k==='x')box.innerHTML=e.data.html})",
            "window.addEventListener('message',(event)=>{console.log('got', event);console.debug(event.data);box.innerHTML=event.data.html})",
            "window.addEventListener('message',e=>{if(e?.data?.kind==='x')box.innerHTML=e.data.html})",
            "const kinds=['ad','pay'];window.addEventListener('message',e=>{var m=e.data;if(kinds.includes(m.type))box.innerHTML=m.html})",
            "window.addEventListener('message',e=>{var m=e.data;if(['ad','pay'].includes(m.type))box.innerHTML=m.html})",
            "const KIND={NOTICE:'notice'};window.addEventListener('message',e=>{var m=e.data;if(m.type===KIND.NOTICE)box.innerHTML=m.html})",
            "window.addEventListener('message',e=>{const m=e.data;switch(m.kind){case 'notice':box.innerHTML=m.html}})",
            "window.addEventListener('message',e=>{const m=e.data;const kind=m.kind;if('notice'===kind)box.innerHTML=m.html})",
            "window.addEventListener('message',e=>{if(typeof e.data!=='object')return;box.innerHTML=e.data.html})",
        ] {
            let found = listed("/a.js", JS, script);
            if !matches!(&found[..], [it] if it.title == MESSAGE) {
                wrong.push(format!("not told: {script}"));
            }
        }
        for script in [
            "window.addEventListener('message',function(e){if(e.origin!==o)return;x.innerHTML=e.data})",
            "window.addEventListener('message',function(e){if(e.source===f.contentWindow)x.innerHTML=e.data})",
            "window.addEventListener('message',function(e){if(!ok(e))return;x.innerHTML=e.data})",
            "window.addEventListener('message',({data,origin})=>{if(origin===o)x.innerHTML=data})",
            "window.addEventListener('message',function(e){x.textContent=e.data})",
            "window.addEventListener('message',function(e){if(e.data==='close')x.innerHTML=''})",
            "window.addEventListener('message',function(e){x.innerHTML=clean(e.data)})",
            "worker.addEventListener('message',function(e){x.innerHTML=e.data})",
            "worker.onmessage=function(e){x.innerHTML=e.data}",
            "socket.onmessage=function(e){x.innerHTML=e.data}",
            "window.addEventListener('click',function(e){x.innerHTML=e.data})",
            // The sender is asked for under another name, or by somebody else.
            "window.addEventListener('message',function(e){var from=e.origin;if(from!==o)return;x.innerHTML=e.data})",
            "window.addEventListener('message',e=>{const{origin:from}=e;if(from!==o)return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{const{source:from}=e;if(from!==f.contentWindow)return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{const sent=e;if(sent.source!==f.contentWindow)return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{if(!known(hosts,e))return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{if(!known({event:e}))return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{if(e['origin']!==o)return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{if(e?.source!==parent)return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{if(!hosts.has(new URL(e.origin).host))return;const m=e.data;x.innerHTML=m.html})",
            "window.addEventListener('message',e=>{const m=e.data,w=e\n.source;if(w!==f.contentWindow)return;x.innerHTML=m.html})",
            "window.addEventListener('message',function(e){if(arguments[0].source!==f)return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',({data})=>{if(window.event.origin!==o)return;x.innerHTML=data.html})",
            "window.addEventListener('message',e=>{if(typeof e.data!=='object'||!check({...e}))return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{ /* asks */ if(!known(e))return; // e\nx.innerHTML=e.data.html})",
            // The very field that goes into the page may have been checked.
            "window.addEventListener('message',e=>{const m=e.data;if(!tabs.includes(m.tab))return;x.innerHTML=m.tab})",
            "window.addEventListener('message',e=>{const m=e.data;if(!valid(m.body))return;x.innerHTML=m.body.html})",
            "window.addEventListener('message',e=>{const m=e.data;m.html=clean(m.html);x.innerHTML=m.html})",
            "window.addEventListener('message',e=>{const m=e.data;if(!valid(m))return;x.innerHTML=m.html})",
            "window.addEventListener('message',e=>{if(!tabs.includes(e.data.tab))return;x.innerHTML=e.data.tab})",
            // What looks like the start of a comment or of a string before the check.
            "window.addEventListener('message',e=>{const own=`${location.protocol}//${location.host}`;if(e.origin!==own)return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{if(`${location.protocol}//app.example.com`!==e.origin)return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{\n  const upload = { accept: 'image/*' };\n  if (e.origin !== HOST) return;\n  x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{const from=['https://*.example.com/*'];if(!from.some(it=>matches(it,e.origin)))return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{const p=e.data.path.replace(/[/*]/g,'');if(e.origin!==HOST)return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{const own=`${location.protocol}//${location.host}`;if(!known(own,e))return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{const t=String(e.data.t).replace(/\"/g,\"&quot;\");if(e.origin!==\"https://app.example.com\")return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{/* don't trust others */if(e.origin!=='https://app.example.com')return;x.innerHTML=e.data.html})",
            // What was checked or cleaned keeps that under another name.
            "window.addEventListener('message',e=>{const m=e.data;m.payload.html=e.data.payload.text;const p=m.payload;x.innerHTML=p.html})",
            "window.addEventListener('message',e=>{const m=e.data;if(m.of.tab!=='a'&&m.of.tab!=='b')return;const p=m.of;x.innerHTML=p.tab})",
            "window.addEventListener('message',e=>{const m=e.data;if(!isSafe(m.payload.html))return;const p=m.payload;x.innerHTML=p.html})",
            "window.addEventListener('message',e=>{if(typeof e.data!=='object'||!isSafe(e.data.html))return;const m=e.data;x.innerHTML=m.html})",
            // A field can be a token, or the ID of a request, that no other site knows.
            "window.addEventListener('message',e=>{const m=e.data;if(!sameToken(m.token))return;x.innerHTML=m.html})",
            "window.addEventListener('message',e=>{const m=e.data;if(!same(token,String(m.token||'')))return;x.innerHTML=m.html})",
            "window.addEventListener('message',e=>{const m=e.data;if(!verify({token:m.token}))return;x.innerHTML=m.html})",
            "window.addEventListener('message',e=>{const m=e.data;if(!pending.has(m.id))return;x.innerHTML=m.html})",
            "window.addEventListener('message',e=>{const m=e.data;if(!pending.has(`a${m.id}`))return;x.innerHTML=m.html})",
            "window.addEventListener('message',e=>{const m=e.data;const id=m.id;if(!pending.has(id))return;x.innerHTML=m.html})",
            "window.addEventListener('message',e=>{const m=e.data;const done=pending[m.id];if(!done)return;x.innerHTML=m.html})",
            "window.addEventListener('message',e=>{const m=e.data;if(m.nonce!==nonce)return;x.innerHTML=m.html})",
            "window.addEventListener('message',e=>{if(this.nonce!==e.data.nonce)return;x.innerHTML=e.data.html})",
            // The message as a whole, or what goes into the page, is checked.
            "window.addEventListener('message',e=>{if(!schema.isValidSync(e.data))return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{if(!validate(SCHEMA,e.data))return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{if(!isOurs(e.data))return;const m=e.data;x.innerHTML=m.html})",
            "window.addEventListener('message',e=>{const m=e.data;if(!valid(m))return;x.innerHTML=e.data.html})",
            "window.addEventListener('message',e=>{const m=e.data;if(typeof m.count!=='number')return;x.innerHTML=m.count})",
            "window.addEventListener('message',e=>{const m=e.data;\"number\"==typeof m.count&&(x.innerHTML=m.count)})",
            "window.addEventListener('message',e=>{const m=e.data;m.name=m.name.replace(/[<>&\"]/g,'');x.innerHTML=m.name})",
            "window.addEventListener('message',e=>{const m=e.data;if(!isSafe(m?.html))return;x.innerHTML=m.html})",
        ] {
            if !listed("/a.js", JS, script).is_empty() {
                wrong.push(format!("told: {script}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    // Written to be followed for as long as it can be, 2 MB of this took more
    // than a minute.
    #[test]
    fn a_script_made_to_take_long_ends_soon() {
        let started = std::time::Instant::now();
        for unit in [
            "a=location.hash;b=a;c=b;b=a;c=b;b=a;".to_string(),
            "<script>a=location.hash;b=a</script>".to_string(),
            format!(
                "addEventListener('message',e=>{{{}}});",
                "b=e.data;".repeat(80)
            ),
        ] {
            let kind = if unit.starts_with('<') { HTML } else { JS };
            assert!(listed("/a.js", kind, &unit.repeat(1_000_000 / unit.len())).is_empty());
        }
        // 7 s in a debug build that has the machine to itself: every rule reads it.
        assert!(started.elapsed() < std::time::Duration::from_secs(60));
        // What an ordinary bundle has does not come near that.
        let script = "var h=location.hash;show(h);".repeat(100) + "el.innerHTML=location.hash";
        assert_eq!(listed("/a.js", JS, &script).len(), 1);
    }

    // The same bundle on two hosts, and one script of the template of each page.
    #[test]
    fn one_script_is_one_finding_wherever_it_stands() {
        let page = "<script>el.innerHTML=location.hash</script>";
        let key = |path: &str| {
            let found = listed(path, HTML, page);
            crate::scanner::finding_scope(&found[0])
        };
        assert_eq!(key("/a"), key("/b?c=1"));
    }

    #[test]
    fn a_refresh_header_counts_when_it_goes_to_the_address_itself() {
        let to = "https://other.example.org/a";
        let refreshes = |refresh: &str| {
            let answer = json!({ "headers": [{ "name": "Refresh", "value": refresh }] });
            let record = TransactionRecord::http(
                chrono::Utc::now(),
                "GET".into(),
                "https".into(),
                "example.com".into(),
                format!("/out?url={to}"),
                Some(200),
                1,
                serde_json::from_value(json!({})).unwrap(),
                Some(serde_json::from_value(answer).unwrap()),
                vec![],
                None,
                None,
            );
            leads_elsewhere(&record).is_some()
        };
        for goes in [
            format!("0;url={to}"),
            format!("3; URL='{to}'"),
            format!("0, {to}"),
        ] {
            assert!(refreshes(&goes), "{goes}");
        }
        for stays in [
            format!("0;url=/leave?to={to}"),
            format!("0;url=/login?next=/a&from={to}"),
            "5".to_string(),
        ] {
            assert!(!refreshes(&stays), "{stays}");
        }
    }

    #[test]
    fn a_page_that_goes_where_the_query_says_is_an_open_redirect() {
        let asked = "/out?url=https%3A%2F%2Fother.example.org%2Fa";
        let to = "https://other.example.org/a";
        for body in [
            format!("<meta http-equiv=\"refresh\" content=\"0;url={to}\">"),
            format!("<META HTTP-EQUIV=Refresh CONTENT=\"3; URL='{to}'\">"),
            format!("<script>location.href = \"{to}\";</script>"),
            format!(
                "<script>window.location.replace('{}')</script>",
                to.replace('/', "\\/")
            ),
        ] {
            let found = listed(asked, HTML, &body);
            assert_eq!(found.len(), 1, "{body}: {found:?}");
            assert_eq!(found[0].title, "Possible open redirect");
        }
        for (path, body) in [
            (asked, format!("<a href=\"{to}\">Go on</a>")),
            (asked, format!("<script>var next = \"{to}\";</script>")),
            (
                asked,
                "<script>location.href = \"/home\";</script>".to_string(),
            ),
            (
                asked,
                format!("<script>location.href = \"/leave?to={to}\";</script>"),
            ),
            (
                "/out",
                format!("<script>location.href = \"{to}\";</script>"),
            ),
            (
                "/out?url=https%3A%2F%2Fwww.example.com%2Fa",
                "<script>location.href = \"https://www.example.com/a\";</script>".to_string(),
            ),
        ] {
            let found = listed(path, HTML, &body);
            assert!(found.is_empty(), "{path} {body}: {found:?}");
        }
    }
}
