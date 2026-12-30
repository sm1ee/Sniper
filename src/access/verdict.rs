//! Whether somebody else was given what the owner of a request is given. The
//! table at the end is what it says of each kind of answer.

use std::{ops::Range, sync::LazyLock};

use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    model::TransactionRecord,
    response_changes::{compare, text, Change, Comparison, Part, Stopped},
    sign_ins::{is_against_forgery, looks_signed_out},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The owner's own data.
    Same,
    /// An answer, and another one: likely data of their own.
    Different,
    Refused,
    /// Nothing can be said. In doubt it is this one.
    Unclear,
}

pub(super) const SIGNED_OUT: &str = "Looks signed out";
pub(super) const CUT_OFF: &str = "The answer did not come whole";
pub(super) const OWNERS_TOKEN: &str = "The request has the owner's CSRF token";
pub(super) const OWN_DIFFER: &str = "The owner's own answers differ";

/// Whether an answer can be a refusal of the token against forgery that a
/// request still has of the owner, and so say nothing of the account. Laravel
/// answers 419.
pub(super) fn may_be_the_token(token: bool, record: &TransactionRecord) -> bool {
    let names_it = || graphql_error(record).is_some_and(|error| is_against_forgery(&error));
    token && !looks_signed_out(record) && (matches!(record.status, Some(403 | 419)) || names_it())
}

/// The first error of a GraphQL answer that has nothing besides: such an answer
/// is often a 200, and is the same for all who are refused.
pub(super) fn graphql_error(record: &TransactionRecord) -> Option<String> {
    const LONGEST: usize = 200;
    fn is_nothing(data: &Value) -> bool {
        match data {
            Value::Null => true,
            Value::Object(fields) => {
                let mut fields = fields.iter().filter(|(name, _)| *name != "__typename");
                fields.all(|(_, value)| is_nothing(value))
            }
            _ => false,
        }
    }
    let body = text(record.response.as_ref())?;
    let body: Value = match body.contains("\"errors\"") {
        true => serde_json::from_str(&body).ok()?,
        false => return None,
    };
    let first_of = |body: &Value| {
        let is_empty = match body.get("data") {
            Some(data) => is_nothing(data),
            // Without it, another field can have what the answer gives.
            None => {
                let mut fields = body.as_object()?.keys();
                fields.all(|name| matches!(name.as_str(), "errors" | "extensions"))
            }
        };
        body["errors"]
            .as_array()
            .filter(|_| is_empty)?
            .first()
            .cloned()
    };
    let first = match body.as_array() {
        // A batch is refused when each of its operations is.
        Some(answers) => {
            let errors: Option<Vec<_>> = answers.iter().map(first_of).collect();
            errors?.into_iter().next()?
        }
        None => first_of(&body)?,
    };
    let told = first["message"].as_str().or(first.as_str()).unwrap_or("");
    let told = told.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(match told.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", &told[..end]),
        None if told.is_empty() => "An error".to_string(),
        None => told,
    })
}

/// What `other` was given, by what the owner was given before it and after it:
/// what differs between those two changes by itself. The owner's answers are
/// 2xx, whole, and signed in. `nobody` when it is the answer to a request that is
/// signed out.
pub(super) fn judge(
    owner: &TransactionRecord,
    again: &TransactionRecord,
    other: &TransactionRecord,
    nobody: bool,
) -> (Verdict, Option<String>) {
    // A server that fails, or is asked too often, refuses nobody.
    let is_told = matches!(other.status, Some(status) if status < 500 && status != 429);
    if let Some(error) = graphql_error(other).filter(|_| is_told && !looks_signed_out(other)) {
        return (Verdict::Refused, Some(error));
    }
    let (verdict, why) = compared(owner, again, other, nobody);
    (verdict, why.map(str::to_string))
}

fn compared(
    owner: &TransactionRecord,
    again: &TransactionRecord,
    other: &TransactionRecord,
    nobody: bool,
) -> (Verdict, Option<&'static str>) {
    use Verdict::*;
    if looks_signed_out(other) {
        return (Refused, Some(SIGNED_OUT));
    }
    match other.status {
        Some(403 | 404 | 405) => return (Refused, None),
        Some(200..=299) => {}
        _ => return (Unclear, None),
    }
    if other.cut_off().is_some() {
        return (Unclear, Some(CUT_OFF));
    }
    // The owner's first answer is the later side of both, so that the places of
    // the changes are places in one text.
    let own = compare(again.into(), owner.into());
    let this = compare(other.into(), owner.into());
    let many = |why: &Stopped| *why != Stopped::ManyChanges;
    if let Some(why) = own.stopped.or(this.stopped.filter(many)) {
        // Who shows it puts the full stop, as behind each other reason.
        return (Unclear, Some(why.sentence().trim_end_matches('.')));
    }
    let by_itself: Option<Vec<_>> = in_body(&own).map(|change| change.range.clone()).collect();
    let Some(mut by_itself) = by_itself else {
        return (Unclear, Some(OWN_DIFFER));
    };
    let mut own = in_body(&own).filter(|change| !change.noise).count();
    let body = text(owner.response.as_ref());
    let units: Vec<u16> = body.iter().flat_map(|body| body.encode_utf16()).collect();
    let (mut left, mut differs) = (Vec::new(), false);
    // Each has another one, so it is none of the data that both were given.
    let mut of_each = Vec::new();
    for change in in_body(&this) {
        let Some(range) = &change.range else {
            return (Different, None);
        };
        if by_itself.iter().any(|own| holds(own, range)) {
            continue;
        }
        if change.noise && is_of_a_form(&units, range) || is_time_spent(&change.at) {
            of_each.push(range.clone());
            continue;
        }
        let touches = |own: &Range<usize>| own.start < range.end && range.start < own.end;
        differs |= !change.noise && !by_itself.iter().any(touches);
        left.push(range.clone());
    }
    // Some lists come in another order each time, and are the same data.
    if (!left.is_empty() || own > 0) && is_reordered(body.as_deref(), other) {
        (differs, own) = (false, 0);
        left.clear();
        by_itself.clear();
    }
    if differs {
        let body = body.as_deref().unwrap_or_default();
        return match nobody && this.stopped.is_none() && is_little(body, &left) {
            true => (Unclear, Some("Nearly the same")),
            false => (Different, None),
        };
    }
    if !left.is_empty() {
        return (Unclear, Some("Only values that look random differ"));
    }
    if other.status != owner.status {
        return (Unclear, None);
    }
    by_itself.append(&mut of_each);
    by_itself.sort_by_key(|range| range.start);
    let told = match &body {
        Some(body) => values_told(body, &units, &by_itself),
        None => usize::MAX,
    };
    // A feed of other things each time is alike for all in its form alone.
    match told {
        0 => (Unclear, Some("The answer says nothing")),
        _ if own > told => (Unclear, Some(OWN_DIFFER)),
        _ => (Same, None),
    }
}

/// The headers say who asked and when, and nothing of the data.
pub(super) fn in_body(found: &Comparison) -> impl Iterator<Item = &Change> {
    found.changes.iter().filter(|it| it.part == Part::Body)
}

/// Whether a change lies in what changes by itself. One of no length is
/// something that is not there: what stands beside a clock is no part of it.
pub(super) fn holds(own: &Range<usize>, change: &Range<usize>) -> bool {
    if own == change {
        return true;
    }
    match change.is_empty() {
        true => own.start < change.start && change.end < own.end,
        false => own.start <= change.start && change.end <= own.end,
    }
}

/// Whether two bodies are the same JSON but for the order of what is in its lists.
fn is_reordered(owner: Option<&str>, other: &TransactionRecord) -> bool {
    fn in_order(mut value: Value) -> Value {
        match &mut value {
            Value::Array(items) => {
                *items = items.drain(..).map(in_order).collect();
                items.sort_by_cached_key(Value::to_string);
            }
            Value::Object(fields) => {
                for field in fields.values_mut() {
                    *field = in_order(field.take());
                }
            }
            _ => {}
        }
        value
    }
    let read = |body: &str| serde_json::from_str(body).ok().map(in_order);
    let owner = owner.and_then(read);
    owner.is_some() && owner == text(other.response.as_ref()).and_then(|body| read(&body))
}

/// Whether a field says how long the answer took, by the words in its name. Two
/// answers have the same few milliseconds often enough, so what the owner got
/// does not show that it moves. `duration` alone is how long a film is.
pub(super) fn is_time_spent(at: &str) -> bool {
    static SPENT: LazyLock<Regex> = LazyLock::new(|| {
        let small = "(?:ms|msecs?|millis(?:econds)?|us|micros(?:econds)?|ns|nanos(?:econds)?)";
        let of = "(?:response|execution|exec|processing|process|query|search|render|db)";
        Regex::new(&format!(
            "^(?:(?:{of}|request|server|total)?(?:time)?(?:took|elapsed|latency)(?:time)?(?:in)?\
             (?:{small}|s|secs?|seconds)?\
             |{of}(?:time|duration)(?:in)?(?:{small}|s|secs?|seconds)?\
             |(?:request|server|total)(?:time|duration)(?:in)?{small}\
             |(?:duration|timetaken)(?:in)?{small})$"
        ))
        .expect("a valid pattern")
    });
    let name = at.rsplit('.').next().unwrap_or_default();
    SPENT.is_match(&plain(name))
}

/// Whether a value is the token of a page or a form, by what is written beside
/// it. Each session has its own, and it is no part of the data.
pub(super) fn is_of_a_form(body: &[u16], value: &Range<usize>) -> bool {
    const NEAR: usize = 120;
    let ends = |unit: &u16| "<>{},;".encode_utf16().any(|end| end == *unit);
    let before = &body[value.start.saturating_sub(NEAR)..value.start];
    let before = &before[before.iter().rposition(ends).unwrap_or(0)..];
    let after = &body[value.end..(value.end + NEAR).min(body.len())];
    let after = &after[..after.iter().position(ends).unwrap_or(after.len())];
    let beside = [before, after].map(String::from_utf16_lossy).concat();
    let beside = beside.to_ascii_lowercase();
    [
        "csrf",
        "xsrf",
        "nonce",
        "authenticity_token",
        "verificationtoken",
        "viewstate",
        "\"_token\"",
    ]
    .iter()
    .any(|name| beside.contains(name))
}

/// Whether what the owner has at `ranges` can be no more than the links in the
/// head of a public page. Both limits are needed: a few letters are much of a
/// short answer, and somebody's order is a small share of a long page.
fn is_little(body: &str, ranges: &[Range<usize>]) -> bool {
    let letters = |text: &str| text.chars().filter(|it| it.is_alphanumeric()).count();
    // Many pages have their data in a script, so there it counts as lost.
    let (seen, untagged) = (
        blanked(body, &HIDDEN),
        blanked(body, &HIDDEN[HIDDEN.len() - 1..]),
    );
    let untagged: Vec<u16> = untagged.encode_utf16().collect();
    let lost = ranges.iter();
    let lost = lost.map(|range| letters(&String::from_utf16_lossy(&untagged[range.clone()])));
    let lost: usize = lost.sum();
    lost < 64 && lost * 20 < letters(&seen)
}

/// The text with what `shapes` find in it blanked out, and the rest in its place.
fn blanked(body: &str, shapes: &[Regex]) -> String {
    let mut rest = body.to_string();
    if body.trim_start().starts_with('<') {
        for shape in shapes {
            let blank = |found: &Captures| " ".repeat(found[0].encode_utf16().count());
            rest = shape.replace_all(&rest, blank).into_owned();
        }
    }
    rest
}

/// What a page shows, without its tags.
pub(super) fn visible(body: &str) -> String {
    blanked(body, &HIDDEN)
}

/// How many values are told once what changes by itself is taken away. Everybody
/// gets `{"items":[]}`, a clock, and the empty page an app starts in. In a text
/// they are not told apart, so one that says anything says enough.
fn values_told(body: &str, units: &[u16], by_itself: &[Range<usize>]) -> usize {
    let without = |put: &str| {
        let (mut rest, mut at) = (String::new(), 0);
        for own in by_itself {
            rest += &String::from_utf16_lossy(&units[at..own.start.max(at)]);
            // An empty one stands where only somebody else got a field.
            rest += if own.is_empty() { "" } else { put };
            at = own.end.max(at);
        }
        rest + &String::from_utf16_lossy(&units[at..])
    };
    if body.trim_start().starts_with(['{', '[']) {
        // A value becomes `null`; a part of a text or a member is cut out.
        let mut read = ["null", ""].into_iter().map(without);
        if let Some(value) = read.find_map(|rest| serde_json::from_str::<Value>(&rest).ok()) {
            return values_in(&value);
        }
    }
    match blanked(&without(" "), &HIDDEN).contains(char::is_alphanumeric) {
        true => usize::MAX,
        false => 0,
    }
}

fn values_in(value: &Value) -> usize {
    match value {
        Value::Null | Value::Bool(_) => 0,
        Value::Number(number) => usize::from(number.as_f64() != Some(0.0)),
        Value::String(text) => usize::from(text.contains(char::is_alphanumeric)),
        Value::Array(items) => items.iter().map(values_in).sum(),
        Value::Object(fields) => {
            let alone = fields.len() == 1;
            let told = |(name, value): &(&String, &Value)| {
                let is_envelope = !alone && is_of_the_envelope(name);
                value.is_object() || value.is_array() || !is_envelope
            };
            let told = fields.iter().filter(told);
            told.map(|(_, value)| values_in(value)).sum()
        }
    }
}

/// Whether a field is beside the data and has none itself, by its name.
fn is_of_the_envelope(name: &str) -> bool {
    matches!(
        &*plain(name),
        "code"
            | "status"
            | "message"
            | "msg"
            | "result"
            | "resultcode"
            | "success"
            | "page"
            | "size"
            | "limit"
            | "offset"
            | "pagesize"
            | "pagenumber"
            | "perpage"
            | "totalpages"
    )
}

/// `page_size` and `pageSize` are one name.
pub(super) fn plain(name: &str) -> String {
    name.to_ascii_lowercase().replace(['_', '-'], "")
}

/// What a page does not show, and then its tags.
static HIDDEN: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let whole = |name| format!(r"(?is)<{name}\b.*?</{name}\s*>");
    let names = ["script", "style", "noscript", "template", "head"];
    let tags = [r"(?s)<!--.*?-->|<[^>]*>|&#?\w+;".to_string()];
    let shapes = names.map(whole).into_iter().chain(tags);
    shapes
        .map(|shape| Regex::new(&shape).expect("a valid pattern"))
        .collect()
});

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::model::{MessageRecord, CUT_OFF_NOTE};

    #[test]
    fn a_name_says_how_long_the_answer_took_by_its_words() {
        for name in [
            "took",
            "tookMs",
            "extensions.took_ms",
            "elapsed",
            "elapsedMs",
            "elapsed_time",
            "latency",
            "latencyMs",
            "dbLatencyMs",
            "durationMs",
            "duration_ms",
            "responseTime",
            "response_time_ms",
            "executionTimeMs",
            "processingTime",
            "queryTimeMs",
            "serverTimeMs",
            "timeTakenMs",
            "totalTimeMs",
        ] {
            assert!(is_time_spent(name), "{name}");
        }
        // A film, a race, a pill, an appointment: these are the data.
        for name in [
            "duration",
            "durationMinutes",
            "runtime",
            "totalTime",
            "time",
            "timeMs",
            "lapTimeMs",
            "taken",
            "tookPlaceAt",
            "requestTime",
            "latencyBudget",
            "total",
            "ms",
            "took.id",
        ] {
            assert!(!is_time_spent(name), "{name}");
        }
    }

    fn answer(status: u16, kind: &str, body: &[u8]) -> TransactionRecord {
        let headers = [(http::header::CONTENT_TYPE, kind.parse().unwrap())];
        let headers = headers.into_iter().collect();
        let message = |body| MessageRecord::from_headers_and_body(&headers, body, 4096);
        TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "https".to_string(),
            "shop.example.com".to_string(),
            "/orders/1001".to_string(),
            Some(status),
            1,
            message(&[]),
            Some(message(body)),
            Vec::new(),
            None,
            None,
        )
    }

    fn json(status: u16, body: &str) -> TransactionRecord {
        answer(status, "application/json", body.as_bytes())
    }

    fn page(body: &str) -> TransactionRecord {
        answer(200, "text/html", body.as_bytes())
    }

    fn to(location: &str) -> TransactionRecord {
        let mut answer = json(302, "");
        let headers = &mut answer.response.as_mut().unwrap().headers;
        headers.push(crate::model::HeaderRecord {
            name: "location".to_string(),
            value: location.to_string(),
        });
        answer
    }

    #[test]
    fn what_somebody_else_was_given() {
        use Verdict::*;
        let order = r#"{"id":1001,"owner":"ada","total":42}"#;
        let timed = |at: &str, id: &str| {
            format!(
                r#"{{"at":"2026-01-02T10:00:{at}Z","request":"{id}","owner":"ada","total":42}}"#
            )
        };
        let (one, two, three) = (
            "0f8fad5b-d9cb-469f-a165-70867728950e",
            "7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "3d813cbb-47fb-32ba-91df-831e1593ac29",
        );
        let form = |token: &str, name: &str| {
            format!(
                "<html><head><title>x</title></head><body><form><input type=hidden \
                 name=csrf_token value=\"{token}\"></form><p>Orders of {name}</p></body></html>"
            )
        };
        let feed = |items: [(u32, &str); 2]| {
            let items = items
                .map(|(id, title)| format!(r#"{{"id":{id},"title":"{title}","type":"product"}}"#));
            format!(r#"{{"code":"0000","items":[{}]}}"#, items.join(","))
        };
        let list = |ids: &[u32]| {
            let items = ids
                .iter()
                .map(|id| format!(r#"{{"id":{id},"name":"Thing {id}"}}"#));
            format!(r#"{{"items":[{}]}}"#, items.collect::<Vec<_>>().join(","))
        };
        let (token, other_token) = ("k3Jd82hfKs91LqPz7XcV0bNm", "Zp07Wq5rTy3Ua9Sd1Fg6HjKl");
        let shell = "<!doctype html><html><head><title>Shop</title></head><body>\
                     <noscript>You need JavaScript.</noscript><div id=root></div>\
                     <script src=/app.js></script></body></html>";
        let table: Vec<(&str, [TransactionRecord; 3], Verdict)> = vec![
            (
                "the same data",
                [json(200, order), json(200, order), json(200, order)],
                Same,
            ),
            (
                "401",
                [json(200, order), json(200, order), json(401, "{}")],
                Refused,
            ),
            (
                "403",
                [json(200, order), json(200, order), json(403, "{}")],
                Refused,
            ),
            (
                "404",
                [json(200, order), json(200, order), json(404, "{}")],
                Refused,
            ),
            (
                "405",
                [json(200, order), json(200, order), json(405, "{}")],
                Refused,
            ),
            (
                "a login page",
                [
                    json(200, order),
                    json(200, order),
                    to("/login?next=/orders"),
                ],
                Refused,
            ),
            (
                "another redirect",
                [json(200, order), json(200, order), to("/orders/7")],
                Unclear,
            ),
            (
                "429",
                [json(200, order), json(200, order), json(429, "{}")],
                Unclear,
            ),
            (
                "500",
                [json(200, order), json(200, order), json(500, "{}")],
                Unclear,
            ),
            (
                "their own data",
                [
                    json(200, order),
                    json(200, order),
                    json(200, r#"{"id":2002,"owner":"bob","total":7}"#),
                ],
                Different,
            ),
            (
                "an error with 200",
                [
                    json(200, order),
                    json(200, order),
                    json(200, r#"{"error":"not yours"}"#),
                ],
                Different,
            ),
            (
                "a field more than the owner has",
                [
                    json(200, &timed("01", one)),
                    json(200, &timed("03", two)),
                    json(
                        200,
                        &timed("02", three).replace(",\"owner", ",\"role\":\"guest\",\"owner"),
                    ),
                ],
                Different,
            ),
            (
                "a clock and a random id",
                [
                    json(200, &timed("01", one)),
                    json(200, &timed("03", two)),
                    json(200, &timed("02", three)),
                ],
                Same,
            ),
            (
                "another id that the owner always gets",
                [
                    json(200, &timed("01", one)),
                    json(200, &timed("01", one)),
                    json(200, &timed("01", two)),
                ],
                Unclear,
            ),
            (
                "nothing but a clock",
                [
                    json(200, r#"{"now":"2026-01-02T10:00:01Z"}"#),
                    json(200, r#"{"now":"2026-01-02T10:00:03Z"}"#),
                    json(200, r#"{"now":"2026-01-02T10:00:02Z"}"#),
                ],
                Unclear,
            ),
            (
                "no body",
                [json(200, ""), json(200, ""), json(200, "")],
                Unclear,
            ),
            (
                "an empty list",
                [
                    json(200, r#"{"items":[],"total":0,"more":false}"#),
                    json(200, r#"{"items":[],"total":0,"more":false}"#),
                    json(200, r#"{"items":[],"total":0,"more":false}"#),
                ],
                Unclear,
            ),
            (
                "an empty list in an envelope",
                [r#"{"code":"0000","message":"success","data":[]}"#; 3].map(|it| json(200, it)),
                Unclear,
            ),
            (
                "an empty page of a list",
                [r#"{"content":[],"pageable":{"pageNumber":0,"page_size":20},"totalElements":0}"#;
                    3]
                    .map(|it| json(200, it)),
                Unclear,
            ),
            (
                "data in a field that is named as the envelope is",
                [r#"{"code":0,"result":{"name":"ada"}}"#; 3].map(|it| json(200, it)),
                Same,
            ),
            (
                "nothing but a message",
                [r#"{"message":"Paid on the 4th"}"#; 3].map(|it| json(200, it)),
                Same,
            ),
            (
                "other things each time",
                [
                    json(200, &feed([(91, "Lamp"), (44, "Desk")])),
                    json(200, &feed([(12, "Rope"), (30, "Tent")])),
                    json(200, &feed([(77, "Sofa"), (78, "Bowl")])),
                ],
                Unclear,
            ),
            (
                "a counter beside the data",
                [3, 4, 5].map(|seen| {
                    json(
                        200,
                        &format!(r#"{{"seen":{seen},"id":1001,"owner":"ada"}}"#),
                    )
                }),
                Same,
            ),
            (
                "the time it took, which the owner got twice by chance",
                [4, 4, 6].map(|took| {
                    json(
                        200,
                        &format!(r#"{{"took":{took},"hits":[{{"id":1001,"owner":"ada"}}]}}"#),
                    )
                }),
                Same,
            ),
            (
                "one number of their own",
                [42, 42, 7]
                    .map(|left| json(200, &format!(r#"{{"code":"0000","balance":{left}}}"#))),
                Different,
            ),
            (
                "the same list in another order",
                [[1, 2, 3], [2, 3, 1], [3, 1, 2]].map(|ids| json(200, &list(&ids))),
                Same,
            ),
            (
                "a longer one that is shuffled each time",
                [[1, 2, 3, 4, 5], [5, 3, 1, 4, 2], [4, 5, 2, 1, 3]]
                    .map(|ids| json(200, &list(&ids))),
                Same,
            ),
            (
                "a list that has one of theirs",
                [[1, 2, 3], [2, 3, 1], [3, 1, 9]].map(|ids| json(200, &list(&ids))),
                Different,
            ),
            (
                "the token of the form is each session's own",
                [
                    page(&form(token, "ada")),
                    page(&form(token, "ada")),
                    page(&form(other_token, "ada")),
                ],
                Same,
            ),
            (
                "a page of their own",
                [
                    page(&form(token, "ada")),
                    page(&form(token, "ada")),
                    page(&form(other_token, "bob")),
                ],
                Different,
            ),
            (
                "nothing but the token of each",
                [token, token, other_token]
                    .map(|it| json(200, &format!(r#"{{"csrf_token":"{it}"}}"#))),
                Unclear,
            ),
            (
                "nothing but the token of each and the time it took",
                [(token, 4), (token, 4), (other_token, 6)].map(|(it, took)| {
                    json(200, &format!(r#"{{"took_ms":{took},"csrfToken":"{it}"}}"#))
                }),
                Unclear,
            ),
            (
                "a clock, and the time it took for somebody else alone",
                [
                    r#"{"now":"2026-01-02T10:00:01Z","items":[]}"#,
                    r#"{"now":"2026-01-02T10:00:04Z","items":[]}"#,
                    r#"{"now":"2026-01-02T10:00:02Z","took_ms":3,"items":[]}"#,
                ]
                .map(|it| json(200, it)),
                Unclear,
            ),
            (
                "the empty page of an app",
                [page(shell), page(shell), page(shell)],
                Unclear,
            ),
            (
                "the same file",
                [
                    answer(200, "application/pdf", b"%PDF\xff\x00one"),
                    answer(200, "application/pdf", b"%PDF\xff\x00one"),
                    answer(200, "application/pdf", b"%PDF\xff\x00one"),
                ],
                Same,
            ),
            (
                "a file that is made anew each time",
                [
                    answer(200, "application/pdf", b"%PDF\xff\x00one"),
                    answer(200, "application/pdf", b"%PDF\xff\x00two"),
                    answer(200, "application/pdf", b"%PDF\xff\x00six"),
                ],
                Unclear,
            ),
            (
                "another status",
                [json(200, order), json(200, order), json(203, order)],
                Unclear,
            ),
        ];
        let wrong = table
            .iter()
            .filter_map(|(what, [owner, again, other], verdict)| {
                let (got, why) = judge(owner, again, other, false);
                (got != *verdict).then_some((what, got, why))
            });
        let wrong: Vec<_> = wrong.collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_page_that_nobody_lacks_more_than_its_head_of_is_nearly_the_same() {
        use Verdict::*;
        let story = "The shop has moved to a larger house by the river. ".repeat(20);
        let with = |links: &str, text: &str, script: &str| {
            page(&format!(
                "<html><body><nav>{links}</nav>\n<p>{story}</p>\n<p>{text}</p>\n\
                 <script>{script}</script></body></html>"
            ))
        };
        let (mine, join) = (
            "<a href=/my>My page</a> | <a href=/bye>Log out</a>",
            "<a href=/login>Log in</a> | <a href=/join>Join</a>",
        );
        let long = "Sold to Ada Lovelace, 1 Main Street, Springfield. Two tents, one lamp, \
                    five ropes, paid by card on the fourth of May.";
        let data = r#"{"owner":"ada","street":"1 Main Street","items":["Tent","Lamp","Rope"],"card":"4 of May","total":42}"#;
        let short = |signed_in: bool| {
            let news = r#""news":"We are open""#;
            json(200, &format!(r#"{{{news},"signed_in":{signed_in}}}"#))
        };
        let table = [
            ("links", with(mine, "", ""), with(join, "", ""), Unclear),
            (
                "links, and more of an advertisement than the owner sees",
                with(mine, "", ""),
                with(join, &story, ""),
                Unclear,
            ),
            (
                "a receipt in a long page",
                with(mine, long, ""),
                with(join, "Please log in.", ""),
                Different,
            ),
            (
                "data that a script draws",
                with(mine, "", data),
                with(join, "", "null"),
                Different,
            ),
            // Both are few letters, and here they are much of the answer.
            ("a short answer", short(true), short(false), Different),
        ];
        for (what, owner, nobody, verdict) in table {
            assert_eq!(judge(&owner, &owner, &nobody, true).0, verdict, "{what}");
            // Of an account it says that it has a page of its own.
            assert_eq!(judge(&owner, &owner, &nobody, false).0, Different, "{what}");
        }
    }

    #[test]
    fn an_error_of_graphql_with_nothing_besides_is_a_refusal() {
        use Verdict::*;
        let order = json(200, r#"{"data":{"order":{"id":1001,"owner":"ada"}}}"#);
        let told = |body: &str| judge(&order, &order, &json(200, body), false);
        let refused = |why: &str| (Refused, Some(why.to_string()));
        for body in [
            r#"{"errors":[{"message":"Not yours"}]}"#,
            r#"{"errors":[{"message":" Not\n yours "},{"message":"b"}],"data":null}"#,
            r#"{"errors":["Not yours"],"data":{"order":null}}"#,
            r#"{"errors":[{"message":"Not yours"}],"data":{"__typename":"Query","me":{"order":null}},"status":403}"#,
            r#"[{"errors":[{"message":"Not yours"}]},{"errors":[{"message":"b"}],"data":null}]"#,
        ] {
            assert_eq!(told(body), refused("Not yours"), "{body}");
        }
        assert_eq!(told(r#"{"errors":[{}],"data":null}"#), refused("An error"));
        // It has something, or it is no answer of GraphQL.
        for body in [
            r#"{"errors":[{"message":"No total"}],"data":{"order":{"id":1001,"total":null}}}"#,
            r#"{"errors":[{"message":"a"}],"data":{"orders":[]}}"#,
            r#"{"errors":[{"message":"a"}],"order":{"id":1001}}"#,
            r#"{"errors":[],"data":null}"#,
            r#"[{"errors":[{"message":"a"}]},{"data":{"me":{"id":7}}}]"#,
        ] {
            assert_eq!(told(body).0, Different, "{body}");
        }
        let error = r#"{"errors":[{"message":"Not yours"}]}"#;
        let by = |status: u16| judge(&order, &order, &json(status, error), false);
        assert_eq!(by(400), refused("Not yours"));
        assert_eq!(by(403), refused("Not yours"));
        for status in [429, 500, 503] {
            assert_eq!(by(status).0, Unclear, "{status}");
        }

        let token = |status, body| may_be_the_token(true, &json(status, body));
        assert!(token(419, "{}") && token(403, "{}") && !token(200, "{}") && !token(401, "{}"));
        assert!(
            token(200, r#"{"errors":[{"message":"Invalid CSRF token"}]}"#) && !token(200, error)
        );
        assert!(!may_be_the_token(false, &json(403, "{}")));
    }

    #[test]
    fn an_answer_that_is_not_all_there_is_unclear() {
        let order = json(200, r#"{"id":1001,"owner":"ada"}"#);
        let mut part = order.clone();
        part.notes = vec![format!("{CUT_OFF_NOTE} timed out")];
        assert_eq!(
            judge(&order, &order, &part, false),
            (Verdict::Unclear, Some(CUT_OFF.to_string()))
        );

        // Sniper keeps only the beginning of a long one.
        let mut long = order.clone();
        long.response.as_mut().unwrap().preview_truncated = true;
        for of in [
            [&long, &order, &order],
            [&order, &long, &order],
            [&order, &order, &long],
        ] {
            let (verdict, why) = judge(of[0], of[1], of[2], false);
            assert_eq!(verdict, Verdict::Unclear);
            let why = why.unwrap();
            assert!(why.contains("beginning of a body") && !why.ends_with('.'));
        }
    }
}
