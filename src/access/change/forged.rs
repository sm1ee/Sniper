//! As another site: the write goes out once as a page of any site can have a
//! browser send it, with the person's cookies. Without a preflight that is a
//! POST with the body of a form or of plain text, and nothing of the app's own.
//! Whether such a page can do it takes judgement: a token has any name, and a page
//! can show what it refused. So this gives no verdict: it says what the write was
//! answered, what changed, and what such a page has to know or cannot send. A value
//! that can be a token was not tried without it, and it says that too.

use std::{collections::HashSet, sync::LazyLock};

use regex::{bytes, Regex};
use url::Url;

use super::{
    super::{
        around,
        other_site::{
            cookies, has_no_cookie, origins, sent_from, Cookie, Goes, How, Whose, NO_SAME_SITE,
            PARTITIONED,
        },
    },
    *,
};
use crate::{
    agent::hidden,
    model::HeaderRecord,
    recon_sources::entity_decode,
    response_changes::is_random,
    service_map_auth::credentials as scheme_of,
    service_map_parameters::{body_parameter_location, header_parameter},
};

/// What is left to say of a write that went out as another site.
#[derive(Clone)]
pub(super) struct Forged {
    /// As what it goes, and without what, for who is asked before.
    pub goes: Option<String>,
    /// The same afterwards, and what is not known of a cookie.
    pub went: String,
    without: Vec<String>,
    /// The names of what a page of another site has to know.
    needs: Vec<String>,
    /// Those of them that the write can go without, as `leave_out` takes them.
    pub not_tried_without: Vec<String>,
}

/// The type that a page of another site can give the body. The error says why
/// none can send it.
pub(super) fn type_of(request: &EditableRequest) -> Result<Option<String>, String> {
    let kind = request.content_type();
    let media = kind.as_deref().unwrap_or_default().split(';').next();
    let media = media.unwrap_or_default().trim();
    let first = match body_parameter_location(media) {
        _ if request.method != "POST" => format!("a {}", request.method),
        Some("json") => return has_no_cookie(&request.headers).map_or(Ok(Some(TEXT.into())), Err),
        None if !media.is_empty() && !media.eq_ignore_ascii_case(TEXT) => media.to_string(),
        _ => return has_no_cookie(&request.headers).map_or(Ok(kind), Err),
    };
    Err(format!(
        "A browser asks the server first before a page of another site sends {first}, so nothing goes out."
    ))
}

const TEXT: &str = "text/plain";

/// Makes the write one of another site. `rest` is all that it can go without, but for
/// what is `left` out of it. The error says why nothing goes out.
pub(super) async fn forge(
    session: &SessionContext,
    state: &AppState,
    write: &mut EditableRequest,
    place: &str,
    left: Option<&str>,
    rest: &[Part],
) -> Result<Forged, String> {
    let kind = type_of(write)?;
    if let Some(name) = state.sign_ins.had(&write.headers, place) {
        sign_ins::renew_as(state, &name, place, &mut write.headers).await?;
    }
    let all = cookies(session, write).await;
    let signs_in: Vec<&Cookie> = all.iter().filter(|it| it.signs_in).collect();
    // A form opens a page, and only then these go along.
    let by_form = |it: &Cookie| matches!(it.goes, Goes::Held(NO_SAME_SITE | PARTITIONED));
    let by_itself = write
        .headers
        .iter()
        .find(|it| scheme(it).is_some())
        .cloned();
    let is_form = by_itself.is_some() || signs_in.iter().any(|it| by_form(it));
    let goes = |it: &Cookie| !matches!(it.goes, Goes::Held(_)) || is_form && by_form(it);
    if !signs_in.iter().any(|it| goes(it)) {
        let why = signs_in.first().and_then(|it| it.says());
        let why = why.unwrap_or_else(|| "This request has no cookie that signs in.".to_string());
        return Err(why.trim().to_string());
    }

    let to = Url::parse(place).map_err(|_| "This request has no host.".to_string())?;
    let own = write
        .headers
        .iter()
        .find(|it| it.name.eq_ignore_ascii_case("origin"));
    let own = own.and_then(|it| Url::parse(&it.value).ok());
    let own = own.filter(|it| matches!(it.scheme(), "http" | "https"));
    let origins = origins(own.as_ref().unwrap_or(&to), &to);
    // Any page can leave out the Referer, and a form has the origin `null` then.
    let origin = origins.iter().find(|it| match is_form {
        true => it.value == "null",
        false => it.whose == Whose::Lookalike,
    });
    let origin = origin.unwrap_or(&origins[0]);

    let has = |name: &str| all.iter().any(|it| it.name == name && goes(it));
    // The query and the body go as they are: without the note that it names, a
    // delete can be one of all, and a token has any name.
    let mut asks = write.clone();
    asks.path
        .truncate(asks.path.find('?').unwrap_or(asks.path.len()));
    let (mut request, mut without) = sent_from(&asks, How::Reads, origin, has);
    request.path.clone_from(&write.path);
    if let Some(header) = &by_itself {
        without.retain(|it| !it.eq_ignore_ascii_case(&header.name));
        request.headers.push(header.clone());
    }
    let guards = guards(&without);
    if !guards.is_empty() {
        return Err(format!(
            "Another site cannot send {}. The server can do more without that, so nothing goes out.",
            guards.join(", ")
        ));
    }

    request
        .headers
        .retain(|it| !it.name.eq_ignore_ascii_case("referer"));
    for header in request.headers.iter_mut().filter(|_| is_form) {
        header.value = match &*header.name.to_ascii_lowercase() {
            "accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            "sec-fetch-mode" => "navigate",
            "sec-fetch-dest" => "document",
            _ => continue,
        }
        .to_string();
    }
    let was = write.content_type();
    let length = Some(request.body_bytes().len().to_string());
    let its = [("Content-Type", kind.clone()), ("Content-Length", length)];
    request
        .headers
        .extend(its.into_iter().filter_map(|(name, value)| {
            let name = name.to_string();
            value.map(|value| HeaderRecord { name, value })
        }));
    *write = request;

    let is_text = kind != was;
    let says = |does: &str, without: &[String], reads: &str| {
        let names = (!without.is_empty()).then(|| format!("without {}", without.join(", ")));
        let how = is_text.then(|| format!("as {TEXT}{reads}"));
        let how: Vec<_> = names.into_iter().chain(how).collect();
        match how.is_empty() {
            true => String::new(),
            false => format!("It {does} {}.", how.join(", and ")),
        }
    };
    let held = |signs_in: bool| {
        let held = all
            .iter()
            .filter(move |it| it.signs_in == signs_in && !goes(it));
        held.map(|it| format!("the cookie {}", it.name))
    };
    without.extend(held(false));
    let mut without = distinct(without);
    // A header can have the name of a field, and that one is not gone.
    let with_left = |without: &[String]| -> Vec<String> {
        let left = left.map(str::to_string).into_iter();
        left.chain(without.iter().cloned()).collect()
    };
    let mut went = says("went", &with_left(&without), "");
    without.extend(held(true));
    for cookie in &signs_in {
        let name = &cookie.name;
        went += &match cookie.goes {
            Goes::Held(NO_SAME_SITE) if is_form => format!(" The cookie {name} has no SameSite: Chrome sends it from another site only with a form, for two minutes after it was set."),
            Goes::Held(PARTITIONED) if is_form => format!(" The cookie {name} is Partitioned: a browser sends it from another site only with a form."),
            _ => cookie.says().unwrap_or_default(),
        };
    }
    if let Some(scheme) = by_itself.as_ref().and_then(scheme) {
        went += &format!(" A browser sends {scheme} by itself where the person is signed in there, from another site only with a form.");
    }
    let needs = needs(write);
    // One that takes no body can take a delete for one of all.
    let reads = ": a server that reads only JSON sees an empty body";
    Ok(Forged {
        goes: Some(says("goes", &without, reads)).filter(|it| !it.is_empty()),
        went: went.trim().to_string(),
        without,
        not_tried_without: not_tried_without(rest, &needs),
        needs,
    })
}

/// Those of its headers without which a write can do more: a payment would go a second
/// time, a change of one field take the rest away, and a form that is only looked at be
/// saved.
fn guards(without: &[String]) -> Vec<String> {
    const HOLD_BACK: [&str; 10] = [
        "idempoten",
        "paypal-request-id",
        "repeatability-request-id",
        "client-token",
        "http-method",
        "method-override",
        "up-validate",
        "precognition",
        "dry-run",
        "validate-only",
    ];
    let holds_back = |name: &&String| {
        let name = name.to_ascii_lowercase();
        matches!(&*name, "if-match" | "if-none-match" | "if-unmodified-since")
            || HOLD_BACK.iter().any(|part| name.contains(part))
    };
    without.iter().filter(holds_back).cloned().collect()
}

/// The parts of a write whose value such a page has to know.
fn not_tried_without(rest: &[Part], needs: &[String]) -> Vec<String> {
    let is_one = |it: &&Part| {
        let mut values = it.values.iter();
        needs.contains(&format!("\"{}\"", it.key)) && values.any(|value| !is_known(&it.key, value))
    };
    let its = without::listed(rest, true).filter(is_one);
    its.map(|it| it.name.clone()).collect()
}

/// How a header signs in that a browser keeps and sends by itself, once it asked
/// for the password.
fn scheme(header: &HeaderRecord) -> Option<&str> {
    let is_one = header.name.trim().eq_ignore_ascii_case("authorization");
    let scheme = is_one.then(|| scheme_of(&header.value).0)??;
    let known = ["basic", "digest", "ntlm", "negotiate"];
    let is_known = known.iter().any(|it| scheme.eq_ignore_ascii_case(it));
    is_known.then_some(scheme)
}

fn distinct(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let names = names.into_iter();
    names.filter(|name| seen.insert(name.clone())).collect()
}

/// The values of the query and of the body, with their names.
pub(super) fn all_sent(write: &EditableRequest) -> Vec<Leaf> {
    static ARGUMENT: LazyLock<Regex> = LazyLock::new(|| {
        let argument = r#"(\$?\w+)\s*:\s*(?:"((?:[^"\\]|\\.)*)"|([\w.-]+))"#;
        Regex::new(argument).expect("a valid pattern")
    });
    let query = write.path.split_once('?').map_or("", |it| it.1);
    let query = url::form_urlencoded::parse(query.as_bytes());
    let query = query.map(|(name, value)| (name.into_owned(), value.into_owned()));
    let mut all: Vec<Leaf> = query.collect();
    let (mut own, body) = (every_value(write), write.body_bytes());
    let mut beside: Value = serde_json::from_slice(&body).unwrap_or_default();
    let asks = beside["query"].as_str().unwrap_or_default().to_string();
    if let Some(all) = beside.as_object_mut().filter(|_| !asks.is_empty()) {
        // A token can stand beside the variables.
        let its = ["query", "variables", "operationName", "extensions"];
        all.retain(|name, _| !its.contains(&&**name));
        leaves("", &beside, &mut own);
    } else if own.is_empty() && !body.is_empty() {
        let body = String::from_utf8_lossy(&body).into_owned();
        all.push((THE_BODY.to_string(), body));
    }
    let plain = own.into_iter().map(|(name, value)| (name, plainly(&value)));
    all.extend(plain);
    // A mutation can have its values in its text.
    if asks.trim_start().starts_with("mutation") {
        all.retain(|(_, value)| *value != asks);
        // `$name: String` has a type there.
        let its = ARGUMENT.captures_iter(&asks);
        let its = its.filter(|it| !it[1].starts_with('$'));
        let its =
            its.filter_map(|it| Some((it[1].into(), it.get(2).or(it.get(3))?.as_str().into())));
        all.extend(its);
    }
    all
}

/// A value as it reads, without the quotes that it has in JSON.
pub(super) fn plainly(value: &str) -> String {
    serde_json::from_str(value).unwrap_or_else(|_| value.to_string())
}

// ── What a page of another site has to know ──

/// Whether a value is no plain word, short number, address or date. A token has any
/// name and any form, so what is not known to be plain is made up.
pub(super) fn is_made_up(value: &str) -> bool {
    static PLAIN: LazyLock<Regex> = LazyLock::new(|| {
        let part =
            r"(?:[A-Z]?[a-z]{1,20}(?:[A-Z][a-z]{2,20})*|[A-Z]{1,20}|\d{1,7}|[^\x00-\x7f]+\w*)";
        let time = r"\d{4}-\d\d-\d\dT[\d:.Z+-]+";
        let address = r"\w+://.*|\S+@[\w-]+(?:\.[\w-]+)+";
        let all = format!(r"^(?:{address}|{time}|[\W_]*(?:{part}(?:[\W_]+{part})*[\W_]*)?)$");
        Regex::new(&all).expect("a valid pattern")
    });
    value.split_whitespace().any(|it| !PLAIN.is_match(it))
}

/// Whether a part of a path is a token, as cPanel has it there, or an id. `v1` and
/// `oauth2` are of the app.
fn is_token_part(part: &str) -> bool {
    part.len() >= 8 && is_made_up(part)
}

/// The name of a body that has none.
const THE_BODY: &str = "the body";

/// Whether such a page can know a value, as a plain one.
fn is_known(name: &str, value: &str) -> bool {
    let is_code = value.len() > 5 && value.bytes().all(|it| it.is_ascii_digit());
    !is_code && !is_made_up(value) && !hidden::tells(name, value, true)
}

/// The names of what the write has that such a page has to know. One too many does no
/// harm, as this is no verdict.
pub(in crate::access) fn needs(write: &EditableRequest) -> Vec<String> {
    let path = write.path.split('?').next().unwrap_or_default();
    let parts = path.split('/').enumerate();
    let parts = parts.filter(|(_, it)| is_token_part(it));
    let parts = parts.map(|(nth, _)| format!("part {nth} of the path"));
    let named = all_sent(write).into_iter().filter_map(|(name, value)| {
        let is_known = is_known(&name, &value);
        // Joomla has the token as the name of a field, and a body that is read as a form
        // without being one has its text there.
        let is_text = name != THE_BODY && name.contains(['"', '{', '}', ' ']);
        match is_random(&name) || is_text && !is_known {
            true => Some("the name of a field".to_string()),
            false if name == THE_BODY => (!is_known).then_some(name),
            // One can be called `to`.
            false => (!is_known).then(|| format!("\"{name}\"")),
        }
    });
    distinct(parts.chain(named))
}

/// The fields of a form with parts, by name and value. A file is none.
pub(super) fn parts(body: &[u8], kind: &str) -> impl Iterator<Item = (String, String)> {
    let all = all_parts(body, kind).into_iter();
    all.filter_map(|(_, name, value)| Some((name, value?)))
}

/// The same with where each stands, and with the files, which have no value here.
pub(super) fn all_parts(body: &[u8], kind: &str) -> Vec<(Range<usize>, String, Option<String>)> {
    static NAME: LazyLock<bytes::Regex> =
        LazyLock::new(|| bytes::Regex::new(r#"(?i)\bname="([^"]*)""#).expect("a valid pattern"));
    let between = header_parameter(kind, "boundary")
        .map(|it| bytes::Regex::new(&format!(r"(?:^|\r\n)--{}", regex::escape(&it))));
    let Some(Ok(between)) = between else {
        return Vec::new();
    };
    let marks: Vec<_> = between.find_iter(body).collect();
    let part = |marks: &[bytes::Match]| {
        let part = &body[marks[0].end()..marks[1].start()];
        let head = part.windows(4).position(|it| it == b"\r\n\r\n")?;
        let (head, value) = (&part[..head], &part[head + 4..]);
        let of = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let name = of(&NAME.captures(head)?[1]);
        let is_file = of(head).to_ascii_lowercase().contains("filename");
        let value = (!is_file).then(|| of(value));
        Some((marks[0].start()..marks[1].start(), name, value))
    };
    marks.windows(2).filter_map(part).collect()
}

// ── What it says ──

/// What the look has in place of what it had, or that it has nothing. `first` is what
/// an earlier look said.
pub(super) fn judge(
    looks: [&TransactionRecord; 3],
    write: &EditableRequest,
    first: Option<&Judged>,
) -> Judged {
    let sent = values_sent(write);
    let judged = looked(looks, &sent, || {
        let stood = had_all(&sent, looks[1]).then(|| STOOD.to_string());
        Judged::new(Outcome::Unchanged, stood)
    });
    match first.filter(|it| judged.changes.is_empty() && !it.changes.is_empty()) {
        // In a message, or in the form that a refusal leads back to. The time of the page
        // can be a newer one then.
        Some(first) if shows_nothing(looks[2], looks[1]).is_none() => Judged {
            why: Some("The page showed it once".to_string()),
            ..first.clone()
        },
        _ => judged,
    }
}

/// Whether the look had every value for sure: a 1, or nothing at all, stands in any
/// page.
fn had_all(sent: &[Leaf], look: &TransactionRecord) -> bool {
    let page = text(look.response.as_ref()).unwrap_or_default();
    let values = sent.iter().map(|(_, value)| plainly(value));
    let long: Vec<_> = values.filter(|it| it.len() >= SHORTEST).collect();
    let is_there = |it: &String| longest_in(&page, std::slice::from_ref(it)).is_some();
    stood_there(sent, look) && !long.is_empty() && long.iter().all(is_there)
}

/// Leaves of a change what was sent, and of the rest what can be no secret: after a
/// write a page can have new codes or a new password, under any name. `had` is the look
/// before the write.
fn hide_rest(change: &mut Seen, wrote: &[String], had: &str) {
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\w-]+").expect("a valid pattern"));
    if change.at == STATUS {
        return;
    }
    // The key of an object can be a token. `address2` was there.
    let is_token = |name: &str| {
        let has_digit = name.bytes().any(|it| it.is_ascii_digit());
        let is_known = || had.contains(name) || wrote.iter().any(|it| it.contains(name));
        is_random(name) || has_digit && is_made_up(name) && !is_known()
    };
    let is_page = change.at.starts_with("line ");
    let sides = change.old.as_deref().zip(change.new.as_deref());
    let is_count = sides.is_some_and(|(old, new)| is_near(old, new));
    let of = |value: &str| match is_page {
        _ if is_count => value.to_string(),
        true => of_a_page(value, wrote),
        false => of_json(value, wrote, &is_token),
    };
    change.new = change.new.as_deref().map(of);
    // What stands in the place of a secret was one.
    let is_known = |it: &String| !it.contains(HIDDEN);
    let is_plain = change.new.as_ref().is_some_and(is_known);
    let old = change.old.take();
    change.old = old.map(|old| match is_plain && !is_made_up(&old) {
        true => old,
        false => of(&old),
    });
    let at = WORD.replace_all(&change.at, |it: &regex::Captures| match is_token(&it[0]) {
        true => HIDDEN.to_string(),
        false => it[0].to_string(),
    });
    change.at = at.into_owned();
}

/// Whether two numbers of more than three digits are near each other, as a count is
/// to the one before. A new PIN seldom is.
fn is_near(old: &str, new: &str) -> bool {
    let number = |value: &str| {
        let value = plainly(value).replace(',', "");
        let (whole, part) = digits(&value)?;
        let number = format!("{whole}.{part}").parse::<f64>().ok()?;
        (whole.trim_start_matches('-').len() > 3).then_some(number)
    };
    let sides = number(old).zip(number(new));
    sides.is_some_and(|(old, new)| (new - old).abs() * 10.0 < old.abs())
}

fn of_json(value: &str, wrote: &[String], is_token: &dyn Fn(&str) -> bool) -> String {
    // A long value has no end here, so nothing parses it.
    static PART: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""(?:[^"\\]|\\.)*(?:"(\s*:)?|$)|[\w.+-]+"#).expect("a valid pattern")
    });
    let shown = |it: &regex::Captures| {
        let text = plainly(it[0].trim_end_matches(':').trim_end());
        let text = text.trim_matches('"');
        let left = match it.get(1) {
            Some(_) if is_token(text) => HIDDEN.to_string(),
            Some(_) => text.to_string(),
            None => shown(text, wrote),
        };
        match (left == text, it[0].starts_with('"')) {
            (true, _) => it[0].to_string(),
            (false, true) => format!("\"{left}\"{}", it.get(1).map_or("", |it| it.as_str())),
            (false, false) => left,
        }
    };
    PART.replace_all(value, shown).into_owned()
}

fn of_a_page(value: &str, wrote: &[String]) -> String {
    // A part of a line can begin or end within a tag.
    static TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"</?[a-zA-Z!][^<>]*(?:>|$)|^[^<>]*>").expect("a valid pattern")
    });
    let texts = TAG.replace_all(value, |it: &regex::Captures| {
        match longest_in(&it[0], wrote) {
            Some((_, its)) => format!(" {its} "),
            None => " ".to_string(),
        }
    });
    let text = entity_decode(&in_words(&texts));
    // Nothing but a tag.
    match text.is_empty() && !value.is_empty() {
        true => HIDDEN.to_string(),
        false => shown(&text, wrote),
    }
}

/// A text with one space between its words: a form ends its lines in another way than
/// a page.
fn in_words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn shown(text: &str, wrote: &[String]) -> String {
    static HARMLESS: LazyLock<Regex> = LazyLock::new(|| {
        let stands = r"[a-z]{2,15}ed|open|new|draft|(?:in)?active|pending|paid|sent|done|public|private|on|off|yes|no|true|false|null|hidden";
        let of = r"(?:[ _-](?:by|for|from|in|on|to)[ _-][a-z]{2,15})?";
        // A PIN has four digits.
        let number = r"\d{1,3}(?:[.,]\d{1,3})?|\d{4}-\d\d-\d\d[T\d:.Z +-]*";
        Regex::new(&format!(r"^(?i:(?:{stands}){of}|{number})$")).expect("a valid pattern")
    });
    let core = text.trim_matches(|it: char| !it.is_alphanumeric());
    let words = in_words(core);
    let lower = words.to_lowercase();
    let has = |it: &String| it.contains(&words) || it.contains(&lower);
    if core.is_empty() || HARMLESS.is_match(core) || wrote.iter().any(has) {
        return text.to_string();
    }
    match longest_in(text, wrote) {
        Some((at, its)) => {
            let (before, after) = (&text[..at], &text[at + its.len()..]);
            format!("{}{its}{}", shown(before, wrote), shown(after, wrote))
        }
        None => text.replacen(core, HIDDEN, 1),
    }
}

/// A value that is found again as a word of a text.
pub(super) const SHORTEST: usize = 3;

/// Where a value is a word of a text, or several.
pub(super) fn word_in(text: &str, word: &str) -> Option<usize> {
    let is_in = |it: Option<char>| it.is_some_and(char::is_alphanumeric);
    let places = text.match_indices(word).filter(|_| !word.is_empty());
    places.map(|it| it.0).find(|at| {
        let (before, after) = (&text[..*at], &text[at + word.len()..]);
        !is_in(before.chars().next_back()) && !is_in(after.chars().next())
    })
}

/// The longest value that was sent and is a word of a text, or several, and where.
fn longest_in<'a>(text: &str, wrote: &'a [String]) -> Option<(usize, &'a str)> {
    let words = wrote.iter().filter(|it| it.len() >= SHORTEST);
    let found = words.filter_map(|it| Some((word_in(text, it)?, &**it)));
    found.max_by_key(|(_, it)| it.len())
}

/// "The write answers 302 to /account."
fn answered(answer: Option<&TransactionRecord>) -> String {
    let status = answer.and_then(|it| Some((it, it.status?)));
    let Some((answer, status)) = status else {
        return "The write got no answer.".to_string();
    };
    let leads = answer
        .response
        .as_ref()
        .and_then(|it| it.header_value("location"));
    let here = Url::parse(&format!("{}://{}/", answer.scheme, answer.host)).ok();
    let leads = leads
        .zip(here)
        .and_then(|(it, here)| Some((here.join(&answer.path).ok()?.join(it).ok()?, here)));
    let leads = leads.map(|(to, here)| {
        let host = to.host_str().filter(|_| to.origin() != here.origin());
        format!(
            " to {}{}",
            host.unwrap_or_default(),
            // A code of an invitation is short too.
            without_tokens(to.path(), is_made_up)
        )
    });
    format!("{ANSWERS} {status}{}.", leads.unwrap_or_default())
}

/// A path as it can stand in a report: a part of it can sign somebody in.
fn without_tokens(path: &str, is_token: fn(&str) -> bool) -> String {
    let shown = |it| if is_token(it) { HIDDEN } else { it };
    path.split('/').map(shown).collect::<Vec<_>>().join("/")
}

pub(super) const RULE: &str = around::RULE;

impl Forged {
    /// What came of it: what the write was answered, what the look says, and what such
    /// a page has to know.
    pub(super) fn told(
        &self,
        mut judged: Judged,
        answer: Option<&TransactionRecord>,
        look: &Look,
        path: &str,
        wrote: &[String],
        had: &str,
    ) -> Judged {
        let shows = look.path.split(['?', '#']).next().unwrap_or_default();
        let shows = look
            .operation
            .clone()
            .unwrap_or_else(|| without_tokens(shows, is_token_part));
        let nothing = judged.verdict == Outcome::Unchanged;
        let nothing = nothing.then(|| format!("Nothing changed in {shows}."));
        let why = judged.why.as_deref();
        let why = why.map(|it| format!("{}.", it.trim_end_matches('.')));
        // Nothing went out without one of its values, so nobody knows that the server
        // asks for them. Without a part of its path it would be another write.
        let (named, rest): (Vec<_>, Vec<_>) =
            (self.needs.iter().cloned()).partition(|it| it.starts_with('"'));
        let needs =
            (!rest.is_empty()).then(|| format!("Another site has to know {}.", rest.join(", ")));
        let (with, without) = match named.len() {
            1 => ("its value and was", "it"),
            _ => ("their values and were", "them"),
        };
        let named = (!named.is_empty()).then(|| {
            let names = named.join(", ");
            format!("{names} went out with {with} not tried without {without}.")
        });
        let all = [Some(answered(answer)), nothing, why, needs, named];
        judged.why = Some(all.into_iter().flatten().collect::<Vec<_>>().join(" "));
        judged.verdict = Outcome::Sent;

        let parts = address(path).0.split('/').filter(|it| !is_made_up(it));
        let wrote = wrote.iter().map(|it| &**it).chain(parts);
        let wrote: Vec<_> = wrote.map(in_words).collect();
        for change in &mut judged.changes {
            hide_rest(change, &wrote, had);
        }
        judged
    }

    /// Whether no Replace rule gave the write what a page of another site does
    /// not send.
    pub(super) fn is_as_made(&self, made: &EditableRequest, went: &TransactionRecord) -> bool {
        let origin = |headers: &[HeaderRecord]| {
            let mut all = headers.iter();
            let origin = all.find(|it| it.name.eq_ignore_ascii_case("origin"));
            origin.map(|it| it.value.clone())
        };
        let is_back = |header: &HeaderRecord| {
            let mut without = self.without.iter();
            is_against_forgery(&header.name)
                || without.any(|it| it.eq_ignore_ascii_case(&header.name))
        };
        let headers = &went.request.headers;
        (&went.path, went.request.body_size) == (&made.path, made.body_bytes().len())
            && credentials(headers) == credentials(&made.headers)
            && origin(headers) == origin(&made.headers)
            && !headers.iter().any(is_back)
    }
}

#[cfg(test)]
#[path = "forged_tests.rs"]
mod tests;
