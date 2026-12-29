//! As another site: the write goes out once as a page of any site can have a
//! browser send it, with the person's cookies. Without a preflight that is a
//! POST with the body of a form or of plain text, and nothing of the app's own.
//! That the write took effect is a finding, so what changed has to have
//! something of what was sent: the rest can be of somebody else.

use std::{collections::HashSet, sync::LazyLock};

use regex::{bytes, Regex};
use url::Url;

use super::{
    super::{
        around,
        other_site::{
            cookies, finding, has_no_cookie, origins, sent_from, Cookie, Goes, How, Whose,
            NO_SAME_SITE, OTHER_SITE, PARTITIONED,
        },
    },
    at_once::line,
    *,
};
use crate::{
    model::HeaderRecord,
    recon_sources::entity_decode,
    scanner::{ScannerFinding, Severity},
    service_map_auth::credentials as scheme_of,
    service_map_parameters::{body_parameter_location, header_parameter},
    sign_ins::who,
};

/// The pages that are read for the ids that they show, the newest.
const MOST_PAGES: usize = 200;
const NOT_ITS: &str = "What changed has nothing of what was sent";
const QUOTED: &str = "What changed only quotes what was sent";
const ONCE: &str = "The page showed it once";

/// What is left to say of a write that went out as another site.
#[derive(Clone)]
pub(super) struct Forged {
    /// What it goes without, for who is asked before.
    pub goes: Option<String>,
    /// As what it went, what it did without, and what is not known of a cookie.
    pub went: String,
    without: Vec<String>,
    /// The names of what it has that a page of another site may not know.
    unsure: Vec<String>,
    pub severity: Severity,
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
/// Before the name of a cookie, among those of what stays behind.
const COOKIE: &str = "the cookie ";

/// Makes the write one of another site. The error says why nothing goes out.
pub(super) async fn forge(
    session: &SessionContext,
    state: &AppState,
    write: &mut EditableRequest,
    place: &str,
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
    let unsure = unsure(session, write).await;

    let mut went = Vec::new();
    went.extend((kind != was).then(|| format!("as {TEXT}")));
    let held = |signs_in: bool| {
        let held = all
            .iter()
            .filter(move |it| it.signs_in == signs_in && !goes(it));
        held.map(|it| format!("{COOKIE}{}", it.name))
    };
    without.extend(held(false));
    let without = distinct(without);
    let before: Vec<_> = without.iter().cloned().chain(held(true)).collect();
    let before = (!before.is_empty()).then(|| format!("It goes without {}.", before.join(", ")));
    went.extend((!without.is_empty()).then(|| format!("without {}", without.join(", "))));
    let mut went = match went.is_empty() {
        true => String::new(),
        false => format!("It went {}.", went.join(", ")),
    };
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
    let mut going = signs_in.iter().filter(|it| goes(it));
    Ok(Forged {
        goes: before,
        went: went.trim().to_string(),
        without,
        unsure,
        severity: match going.all(|it| it.goes == Goes::Along) {
            true => Severity::High,
            false => Severity::Medium,
        },
    })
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
fn all_sent(write: &EditableRequest) -> Vec<Leaf> {
    static TEXT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""((?:[^"\\]|\\.)*)""#).expect("a valid pattern"));
    let query = write.path.split_once('?').map_or("", |it| it.1);
    let query = url::form_urlencoded::parse(query.as_bytes());
    let query = query.map(|(name, value)| (name.into_owned(), value.into_owned()));
    let mut all: Vec<Leaf> = query.collect();
    let (own, body) = (every_value(write), write.body_bytes());
    if own.is_empty() && !body.is_empty() {
        let body = String::from_utf8_lossy(&body).into_owned();
        all.push(("the body".to_string(), body));
    }
    for (name, value) in own {
        let value = plainly(&value);
        // The values of a mutation stand in its text.
        if name == "query" && value.trim_start().starts_with("mutation") {
            let texts = TEXT.captures_iter(&value);
            all.extend(texts.map(|it| (name.clone(), it[1].to_string())));
        } else {
            all.push((name, value));
        }
    }
    all
}

/// A value as it reads, without the quotes that it has in JSON.
fn plainly(value: &str) -> String {
    serde_json::from_str(value).unwrap_or_else(|_| value.to_string())
}

// ── What a page of another site may not know ──

/// Whether only the person knows it, where its name says so. A new password is
/// what somebody else chooses.
fn is_the_persons(name: &str, value: &str) -> Option<bool> {
    let has = |words: &[&str]| words.iter().any(|it| name.contains(it));
    let is_code = (4..=8).contains(&value.len()) && value.bytes().all(|it| it.is_ascii_digit());
    if has(&["passw", "passphrase", "passcode", "pwd"]) {
        return Some(!has(&["new", "confirm", "repeat"]));
    }
    (is_code && has(&["otp", "mfa", "2fa", "sms", "verif"])).then_some(true)
}

/// Whether such a page can know a value or choose it. A token has any name, so a
/// value has to look harmless: short, an address, a URL, or made of words and short
/// numbers, as a date and a phone number are.
fn may_know(name: &str, value: &str) -> bool {
    static HARMLESS: LazyLock<Regex> = LazyLock::new(|| {
        let part = r"(?:[A-Za-z][a-z]{0,19}|[A-Z]{1,20}|\d{1,7})";
        let time = r"\d{4}-\d\d-\d\dT[\d:.Z+-]+";
        let all = format!(
            r"^(?:.{{0,7}}|\w+://.*|\S+@[\w-]+(?:\.[\w-]+)+|{time}|[\W_]*{part}(?:[\W_]+{part})*[\W_]*)$"
        );
        Regex::new(&all).expect("a valid pattern")
    });
    if let Some(is_it) = is_the_persons(&plain(name), value) {
        return !is_it;
    }
    let has = |text: &str, is_one: fn(&u8) -> bool| text.bytes().any(|it| is_one(&it));
    let is_text = value.trim().contains(char::is_whitespace);
    // Joomla has the token as the name of a field.
    let is_token = name.len() >= 32 && name.bytes().all(|it| it.is_ascii_hexdigit());
    !is_token
        && value.split_whitespace().all(|part| {
            let is_made = has(part, u8::is_ascii_digit) && has(part, u8::is_ascii_alphabetic);
            !part.is_ascii() || HARMLESS.is_match(part) || is_text && !is_made
        })
}

/// The names of what the write has that such a page may not know. An id that a
/// page shows, or an address has, is what the write is about.
async fn unsure(session: &SessionContext, write: &EditableRequest) -> Vec<String> {
    let mut all = all_sent(write);
    all.retain(|(name, value)| !may_know(name, value));
    let values = all.iter().map(|(_, value)| value.clone());
    let values: HashSet<String> = values.filter(|it| it.len() >= 8).collect();
    if values.is_empty() {
        return distinct(all.into_iter().map(|it| it.0));
    }
    let of = |record: &TransactionRecord| {
        let kind = record
            .response
            .as_ref()
            .and_then(|it| it.content_type.as_deref());
        let is_page = kind.is_some_and(|it| it.contains("html"));
        let path = record.path.split('?').next().unwrap_or_default();
        let named = values.iter().filter(|it| has_word(path, it)).cloned();
        let named: Vec<_> = named.collect();
        (record.host == write.host).then(|| (is_page.then_some(record.id), named))
    };
    let ids = session.store.ids().await.into_iter().rev().map(Some);
    let ids: Vec<_> = ids.collect();
    let rows = session.store.read_without_bodies(&ids, of).await;
    let (pages, named): (Vec<_>, Vec<_>) = rows.into_iter().flatten().unzip();
    let pages = pages.into_iter().flatten().take(MOST_PAGES).collect();
    let read = {
        let values = values.clone();
        move |shown: &mut HashSet<String>, page: &TransactionRecord| {
            let page = text(page.response.as_ref()).unwrap_or_default();
            let mut its = values.iter().filter(|it| page.contains(&***it)).peekable();
            let texts = its.peek().map(|_| texts(&page)).unwrap_or_default();
            shown.extend(
                its.filter(|it| texts.iter().any(|text| has_word(text, it)))
                    .cloned(),
            );
        }
    };
    let shown = session.store.visit_these(pages, HashSet::new(), read);
    let mut shown = shown.await.unwrap_or_default().0;
    shown.extend(named.into_iter().flatten());
    let is_the_persons = |name: &str, value: &str| is_the_persons(&plain(name), value).is_some();
    all.retain(|(name, value)| is_the_persons(name, value) || !shown.contains(value));
    distinct(all.into_iter().map(|it| it.0))
}

/// The texts that a page shows, each between two tags.
fn texts(page: &str) -> Vec<String> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| {
        let unseen = r"<script\b.*?</script\s*>|<style\b.*?</style\s*>|<!--.*?-->";
        let tag = r#"</?[a-z!](?:"[^"]*"|'[^']*'|[^>"'])*>"#;
        Regex::new(&format!("(?is){unseen}|{tag}")).expect("a valid pattern")
    });
    let texts = TAG.split(page).map(entity_decode);
    let texts = texts.map(|it| it.split_whitespace().collect::<Vec<_>>().join(" "));
    texts.filter(|it| !it.is_empty()).collect()
}

/// The fields of a form with parts: where each stands, its name and its value.
/// A file is none.
pub(super) fn parts(body: &[u8], kind: &str) -> Vec<(Range<usize>, String, String)> {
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
        (!is_file).then(|| (marks[0].start()..marks[1].start(), name, of(value)))
    };
    marks.windows(2).filter_map(part).collect()
}

// ── What it says ──

/// Whether a text has a word, or a longer one that begins with it: `cancel` is
/// in "Cancelled".
fn has_word(text: &str, word: &str) -> bool {
    let is_begun = word.len() >= 4 && word.bytes().all(|it| it.is_ascii_alphabetic());
    text.match_indices(word).any(|(at, _)| {
        let is_in = |it: Option<char>| it.is_some_and(char::is_alphanumeric);
        let after = &text[at + word.len()..];
        !is_in(text[..at].chars().next_back()) && (is_begun || !is_in(after.chars().next()))
    })
}

/// How much of what was sent a change has.
#[derive(Clone, Copy, PartialEq, PartialOrd, Eq, Ord)]
enum Has {
    Nothing,
    /// A text says it, among other words: also one of what was refused.
    Quoted,
    /// Something new has the very value.
    New,
    /// It stands in place of another one.
    Placed,
}

impl Has {
    fn of(sent: &[Leaf], path: &str, change: &Seen) -> Self {
        if change.at == "HTTP status" {
            return Self::Placed;
        }
        let low = |value: &str| unquoted(value).trim().to_lowercase();
        let name = change.at.split('[').next().unwrap_or_default();
        let name = name.rsplit('.').next().unwrap_or_default();
        let its = |value: &Option<String>| {
            let mut found = Vec::new();
            let text = value.as_deref().unwrap_or_default();
            match serde_json::from_str(text) {
                Ok(value) => leaves(name, &value, &mut found),
                Err(_) => {
                    // A line of a page has a value between its tags.
                    let between = text.split('<').filter_map(|it| it.rsplit('>').next());
                    let all = std::iter::once(text).chain(between);
                    found.extend(all.map(|it| (name.to_string(), it.to_string())));
                }
            }
            found
        };
        let (old, new) = (its(&change.old), its(&change.new));
        let was = low(change.old.as_deref().unwrap_or_default());
        // `true` and `1` are of anything.
        let tells = |it: &str| it.len() >= 3 && !matches!(it, "true" | "false" | "null");
        let number = |it: &Option<String>| unquoted(it.as_deref()?).parse::<f64>().ok();
        let moved = number(&change.old).zip(number(&change.new));
        let moved = moved
            .map(|(old, new)| (new - old).abs())
            .filter(|it| *it > 1.0);

        let words = path.split('?').next().unwrap_or_default().split('/');
        let words: Vec<_> = words.filter(|it| !it.is_empty()).collect();
        let is_gone = |(_, it): &Leaf| {
            let it = low(it);
            words.iter().any(|word| *word == it) || sent.iter().any(|(_, sent)| low(sent) == it)
        };
        if change.new.is_none() && old.iter().any(is_gone) {
            return Self::Placed;
        }
        let of_one = |(field, it): &Leaf| {
            let it = low(it);
            let by = it.parse::<f64>().ok();
            if by.is_some_and(|by| moved.is_some_and(|it| (it - by).abs() < 0.005)) {
                return Self::Placed;
            }
            let has = |(name, new): &Leaf| {
                let new = low(new);
                if new == it && (plain(name) == plain(field) || tells(&it)) {
                    return match change.old {
                        Some(_) => Self::Placed,
                        None => Self::New,
                    };
                }
                let is_quoted = tells(&it) && has_word(&new, &it) && !has_word(&was, &it)
                    // The text of a mutation has it.
                    || tells(&new) && has_word(&it, &new);
                match is_quoted {
                    true => Self::Quoted,
                    false => Self::Nothing,
                }
            };
            new.iter().map(has).max().unwrap_or(Self::Nothing)
        };
        // `cancel` makes "open" of an order "cancelled", and a message can say
        // that nothing was cancelled.
        let is_verb = |it: &&&str| it.len() >= 4 && it.bytes().all(|it| it.is_ascii_alphabetic());
        let is_done = |verb: &&str| {
            let now = low(change.new.as_deref().unwrap_or_default());
            let is_word = !now.contains(|it: char| !it.is_alphanumeric());
            change.old.is_some() && is_word && has_word(&now, verb) && !has_word(&was, verb)
        };
        if words.last().filter(is_verb).is_some_and(is_done) {
            return Self::Placed;
        }
        sent.iter().map(of_one).max().unwrap_or(Self::Nothing)
    }
}

/// Whether an answer does not say that the write was done, whatever its status.
fn is_refusal(answer: Option<&TransactionRecord>) -> bool {
    let Some(answer) = answer else {
        return true;
    };
    let body = json(answer).unwrap_or_default();
    !matches!(answer.status, Some(200..=399))
        || looks_signed_out(answer)
        || asks_password(answer)
        || graphql_error(answer).is_some()
        || ["ok", "success"].iter().any(|it| body[*it] == false)
        || ["error", "errors"].iter().any(|it| is_told(body.get(it)))
}

/// What a look says, held to what was sent, and to what the `first` one said.
/// The page of the person who sent the write can show it once though the server
/// refused it: in the form that it leads back to, or in a message.
pub(super) fn held(
    judged: Judged,
    first: Option<&Judged>,
    owner: &[HeaderRecord],
    answer: Option<&TransactionRecord>,
    write: &EditableRequest,
    forged: &Forged,
) -> Judged {
    let unclear = |why: &str, judged: Judged| Judged {
        verdict: Outcome::Unclear,
        why: Some(why.to_string()),
        ..judged
    };
    let sent = values_sent(write);
    let is_out = |it: &TransactionRecord| looks_signed_out(it) || asks_password(it);
    // One that has no change came from a cache.
    let held = first.filter(|it| it.may_come);
    let shown = held.filter(|it| !it.changes.is_empty());
    let changes = judged.changes.iter();
    let has = changes.map(|it| Has::of(&sent, &write.path, it)).max();
    let has = has.unwrap_or(Has::Nothing);
    if has == Has::Nothing {
        if let Some(shown) = shown {
            return unclear(ONCE, shown.clone());
        }
    }
    match judged.verdict {
        Outcome::Changed => {}
        // The look shows that its own cookies are good, not those of the write.
        Outcome::Refused
            if answer.is_some_and(is_out) && !who(&write.headers).is_subset(&who(owner)) =>
        {
            return unclear(
                "The write looks signed out: its sign-in may have ended",
                judged,
            );
        }
        // A server can keep another shop for each team.
        Outcome::Unchanged if first.is_some() => {
            let has = |it: &&String| match it.strip_prefix(COOKIE) {
                Some(name) => {
                    let own = owner.iter();
                    let own = own.filter(|it| it.name.eq_ignore_ascii_case("cookie"));
                    let mut own = own.flat_map(|it| it.value.split(';'));
                    own.any(|it| it.split('=').next().unwrap_or_default().trim() == name)
                }
                None => {
                    let mut own = owner.iter();
                    !is_against_forgery(it) && own.any(|own| own.name.eq_ignore_ascii_case(it))
                }
            };
            return match forged.without.iter().find(has) {
                Some(it) => {
                    let why = format!("The look has {it}, and the write went without it");
                    unclear(&why, judged)
                }
                None => judged,
            };
        }
        _ => return judged,
    }
    let needs = match answer.and_then(|it| it.status) {
        _ if is_refusal(answer) => Has::Placed,
        // It leads back to the page, also with an error.
        Some(300..=399) => Has::New,
        _ => Has::Quoted,
    };
    if has == Has::Nothing {
        unclear(NOT_ITS, judged)
    } else if has < needs {
        unclear(QUOTED, judged)
    } else if held.is_some() && shown.is_none() {
        unclear(ONCE, judged)
    } else {
        let mut judged = match forged.unsure.is_empty() {
            true => judged,
            false => {
                let them = if forged.unsure.len() > 1 {
                    "them"
                } else {
                    "it"
                };
                let unsure = forged.unsure.join(", ");
                let why = format!(
                    "It took effect. Another site can do the same if it can know or choose {unsure}. Take {them} out of the request to see whether the server asks for {them}"
                );
                unclear(&why, judged)
            }
        };
        judged.may_come = true;
        judged
    }
}

pub(super) const RULE: &str = around::RULE;

impl Forged {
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

    /// Lists that the write took effect, and gives the id of the finding.
    pub(super) async fn list(
        &self,
        session: &Arc<SessionContext>,
        write: Uuid,
        judged: &Judged,
    ) -> Option<Uuid> {
        let row = session.store.get(write).await?;
        let changes: Vec<_> = judged.changes.iter().map(line).collect();
        let changes = changes.join("; ");
        let says = "Any site can make this change with the person's cookies";
        let detail = format!("{says}: {changes}. {}", self.went);
        let title = "Any site can make this change".to_string();
        let severity = self.severity.clone();
        let detail = detail.trim().to_string();
        let finding: ScannerFinding = finding(OTHER_SITE, title, severity, detail, changes, &row);
        let generation = session.scanner.clear_generation();
        let listed = session.list_finding(finding.clone(), generation).await;
        session.schedule_state_persist();
        match listed {
            None => session.scanner.listed_as(&finding).await,
            listed => listed,
        }
    }
}

#[cfg(test)]
#[path = "forged_tests.rs"]
mod tests;
