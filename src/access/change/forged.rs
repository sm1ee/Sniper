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
const REFUSED: &str = "The write was refused, and yet the look changed";

/// What is left to say of a write that went out as another site.
#[derive(Clone)]
pub(super) struct Forged {
    /// As what it goes, and without what, for who is asked before.
    pub goes: Option<String>,
    /// The same afterwards, and what is not known of a cookie.
    pub went: String,
    is_text: bool,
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

    // A payment would go a second time, and a change of one field take the rest away.
    let holds_back = |name: &&String| {
        let name = name.to_ascii_lowercase();
        let has = |part: &str| name.contains(part);
        matches!(&*name, "if-match" | "if-none-match" | "if-unmodified-since")
            || ["idempotency", "http-method", "method-override"]
                .into_iter()
                .any(has)
    };
    let guards: Vec<_> = without.iter().filter(holds_back).cloned().collect();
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
    let unsure = unsure(session, write).await;

    let is_text = kind != was;
    let says = |does: &str, without: &[String]| {
        let how = is_text.then(|| format!("as {TEXT}")).into_iter();
        let names = without.join(", ");
        let how = how.chain((!without.is_empty()).then(|| format!("without {names}")));
        let how: Vec<_> = how.collect();
        match how.is_empty() {
            true => String::new(),
            false => format!("It {does} {}.", how.join(", ")),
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
    let mut went = says("went", &without);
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
    let mut going = signs_in.iter().filter(|it| goes(it));
    Ok(Forged {
        goes: Some(says("goes", &without)).filter(|it| !it.is_empty()),
        went: went.trim().to_string(),
        is_text,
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
pub(super) fn all_sent(write: &EditableRequest) -> Vec<Leaf> {
    static ARGUMENT: LazyLock<Regex> = LazyLock::new(|| {
        let argument = r#"(\w+)\s*:\s*(?:"((?:[^"\\]|\\.)*)"|([\w.-]+))"#;
        Regex::new(argument).expect("a valid pattern")
    });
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
            let its = ARGUMENT.captures_iter(&value);
            let its =
                its.filter_map(|it| Some((it[1].into(), it.get(2).or(it.get(3))?.as_str().into())));
            all.extend(its);
        } else {
            all.push((name, value));
        }
    }
    all
}

/// A value as it reads, without the quotes that it has in JSON.
pub(super) fn plainly(value: &str) -> String {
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
pub(super) fn may_know(name: &str, value: &str) -> bool {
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
            let texts = its.peek().map(|_| of_a_page(&page)).unwrap_or_default();
            let has = |it: &&String| {
                texts
                    .iter()
                    .any(|text| text.at.is_empty() && has_word(&text.value, it))
            };
            shown.extend(its.filter(has).cloned());
        }
    };
    let shown = session.store.visit_these(pages, HashSet::new(), read);
    let mut shown = shown.await.unwrap_or_default().0;
    shown.extend(named.into_iter().flatten());
    let is_the_persons = |name: &str, value: &str| is_the_persons(&plain(name), value).is_some();
    all.retain(|(name, value)| is_the_persons(name, value) || !shown.contains(value));
    distinct(all.into_iter().map(|it| it.0))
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

/// A whole value of a look: a leaf of JSON, a text between two tags, or what a field
/// has. A log says a refused value too, but among other words.
struct Whole {
    /// Where it stands, and nothing yet for a text.
    at: String,
    name: String,
    /// As `low` writes it.
    value: String,
}

fn low(value: &str) -> String {
    let words = value.split_whitespace().collect::<Vec<_>>();
    words.join(" ").to_lowercase()
}

fn of_json(at: String, name: &str, value: &Value, found: &mut Vec<Whole>) {
    match value {
        Value::Array(items) if !items.is_empty() => {
            let items = items.iter().enumerate();
            items.for_each(|(nth, it)| of_json(format!("{at}[{nth}]"), name, it, found));
        }
        Value::Object(fields) if !fields.is_empty() => {
            let fields = fields.iter();
            fields.for_each(|(name, it)| of_json(format!("{at}.{name}"), name, it, found));
        }
        _ => found.push(Whole {
            at,
            name: plain(name),
            value: low(&plainly(&value.to_string())),
        }),
    }
}

fn of_a_page(page: &str) -> Vec<Whole> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| {
        let unseen = r"<script\b.*?</script\s*>|<style\b.*?</style\s*>|<!--.*?-->";
        let tag = r#"</?[a-z!](?:"[^"]*"|'[^']*'|[^>"'])*>"#;
        Regex::new(&format!("(?is){unseen}|{tag}|$")).expect("a valid pattern")
    });
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        let field = r#"(?is)[\s"'](name|value|type|checked|selected)\b(?:\s*=\s*("[^"]*"|'[^']*'|[^\s"'>]+))?"#;
        Regex::new(field).expect("a valid pattern")
    });
    let (mut found, mut end, mut list) = (Vec::new(), 0, None);
    for tag in TAG.find_iter(page) {
        let value = low(&entity_decode(&page[end..tag.start()]));
        end = tag.end();
        if !value.is_empty() {
            let (at, name) = Default::default();
            found.push(Whole { at, name, value });
        }
        let tag = tag.as_str();
        let is = |name: &str| {
            tag.get(1..=name.len())
                .is_some_and(|it| it.eq_ignore_ascii_case(name))
        };
        if ["input", "select", "option"].into_iter().any(is) {
            let mut its = HashMap::new();
            for it in FIELD.captures_iter(tag) {
                let value = it
                    .get(2)
                    .map_or("", |it| it.as_str().trim_matches(['"', '\'']));
                its.entry(it[1].to_ascii_lowercase())
                    .or_insert(entity_decode(value));
            }
            if is("select") {
                list = its.remove("name");
                continue;
            }
            // Each value that one can choose stands there, and one is chosen.
            let is_chosen = match its.get("type").map(|it| it.to_ascii_lowercase()).as_deref() {
                _ if is("option") => its.contains_key("selected"),
                Some("radio" | "checkbox") => its.contains_key("checked"),
                _ => true,
            };
            let name = if is("option") {
                list.clone()
            } else {
                its.remove("name")
            };
            if let (true, Some(name), Some(value)) = (is_chosen, name, its.get("value")) {
                let at = format!("<input {name}>");
                let (name, value) = (plain(also::in_form(&name).1), low(value));
                found.push(Whole { at, name, value });
            }
        } else if is("script") {
            // What the page is made of can stand there as JSON.
            let inner = tag.split_once('>').and_then(|it| it.1.rsplit_once('<'));
            let inner = inner.and_then(|it| serde_json::from_str(it.0).ok());
            inner
                .iter()
                .for_each(|it| of_json("script".to_string(), "", it, &mut found));
        }
    }
    found
}

/// The whole values of the looks. The place of a text is how far it stands behind
/// one that all of them have.
fn wholes(looks: [&TransactionRecord; 3]) -> [Vec<Whole>; 3] {
    let all = looks.map(|look| {
        let mut found = Vec::new();
        match (json(look), text(look.response.as_ref()).unwrap_or_default()) {
            (Some(body), _) => of_json(String::new(), "", &body, &mut found),
            (_, page) if page.trim_start().starts_with('<') => found = of_a_page(&page),
            (_, text) => found.extend(text.lines().flat_map(of_a_page)),
        }
        found
    });
    let texts = |all: &Vec<Whole>| -> HashSet<String> {
        let texts = all.iter().filter(|it| it.at.is_empty());
        texts.map(|it| it.value.clone()).collect()
    };
    let shared = all.each_ref().map(texts);
    all.map(|mut its| {
        let (mut seen, mut last, mut far) = (HashMap::new(), String::new(), 0);
        for it in its.iter_mut().filter(|it| it.at.is_empty()) {
            far += 1;
            if shared.iter().all(|all| all.contains(&it.value)) {
                let nth = seen.entry(it.value.clone()).or_insert(0);
                *nth += 1;
                (last, far) = (format!("{nth} {}", it.value), 0);
            }
            it.at = format!("{far} after {last}");
        }
        its
    })
}

/// What the look has of what was sent.
#[derive(Clone, Copy, PartialEq)]
enum Has {
    Nothing,
    /// A text says it, among other words: also one of what was refused.
    Quoted,
    /// A whole value, in place of another one or in something new.
    Whole,
}

/// `true` and `1` are of anything.
fn tells(value: &str) -> bool {
    value.len() >= 3 && !matches!(value, "true" | "false" | "null")
}

/// Whether a text says that something was refused.
fn says_refused(text: &str) -> bool {
    static REFUSED: LazyLock<Regex> = LazyLock::new(|| {
        let refused = r"\b(?:blocked|denied|refused|rejected|fail\w*|invalid|forbidden|error|attempt\w*|tried)\b";
        Regex::new(refused).expect("a valid pattern")
    });
    REFUSED.is_match(text)
}

/// Whether it says so, or that something was not done.
fn says_no(text: &str) -> bool {
    let no = ["no", "not", "never", "nothing", "cannot"];
    says_refused(text) || no.iter().any(|it| has_word(text, it))
}

impl Has {
    fn of(looks: [&TransactionRecord; 3], changes: &[Seen], write: &EditableRequest) -> Self {
        if changes.iter().any(|it| it.at == "HTTP status") {
            return Self::Whole;
        }
        let mut sent = all_sent(write);
        sent.retain(|(name, _)| name != "_method" && !is_against_forgery(name));
        let sent = sent.iter();
        let sent: Vec<Leaf> = sent.map(|(name, it)| (plain(name), low(it))).collect();
        let path = write.path.split('?').next().unwrap_or_default();
        let words = path.split('/').filter(|it| !it.is_empty()).map(low);
        let words: Vec<Leaf> = words.map(|it| ("id".to_string(), it)).collect();

        let [first, second, last] = wholes(looks);
        let places = |all| -> HashMap<&str, &Whole> {
            let all: &[Whole] = all;
            all.iter().map(|it| (&*it.at, it)).collect()
        };
        let (own, was) = (places(&first), places(&second));
        // What stood at its place in both looks before, if it is another one now.
        let old = |it: &Whole| {
            let old = &was.get(&*it.at)?.value;
            (*old == own.get(&*it.at)?.value && *old != it.value).then_some(&**old)
        };

        // What is new beside it can say that it was refused, wherever a log has its
        // newest.
        let mut more: HashMap<(&str, &str), isize> = HashMap::new();
        for (all, by) in [(&last, 1), (&second, -1)] {
            for it in all {
                *more.entry((&it.name, &it.value)).or_default() += by;
            }
        }
        let is_more = |it: &&Whole| more[&(&*it.name, &*it.value)] > 0;
        let is_refused = |at: usize| {
            let (before, after) = last.split_at(at);
            let beside = before.iter().rev().take_while(is_more);
            let beside = beside.chain(after.iter().skip(1).take_while(is_more));
            let mut beside = beside.filter(|it| sent.iter().all(|(_, sent)| *sent != it.value));
            let is_of_json = last[at].at.starts_with(['.', '[']);
            is_of_json && says_refused(&last[at].at)
                || beside.any(|it| {
                    let is_ok = matches!(&*it.name, "ok" | "success" | "allowed");
                    says_refused(&it.value) || is_ok && it.value == "false"
                })
        };
        // A whole value that is there once more. A form can have it while the page
        // shows the old one.
        let is_field = |it: &Whole| it.at.starts_with("<input");
        let shows = |text: &str| {
            last.iter()
                .any(|it| !is_field(it) && has_word(&it.value, text))
        };
        let is_put = |(name, value): &Leaf| {
            // A box that is ticked goes out as "on".
            let is_on = |it: &Whole| {
                matches!(
                    (&*it.value, &**value),
                    ("true", "on" | "1") | ("false", "off" | "0")
                )
            };
            let is_it = |it: &&Whole| match it.name == *name {
                true => is_same(&it.value, value) || is_on(it),
                false => is_same(&it.value, value) && tells(value),
            };
            let many = |all: &[Whole]| all.iter().filter(is_it).count();
            let is_typed = |it: &Whole| {
                let old = old(it).filter(|old| tells(old) && is_field(it));
                old.is_some_and(|old| shows(old) && !shows(value))
            };
            let stood = |it: &Whole| was.get(&*it.at).is_some_and(|old| old.value == it.value);
            many(&last) > many(&first).max(many(&second))
                && last
                    .iter()
                    .enumerate()
                    .any(|(at, it)| is_it(&it) && !stood(it) && !is_typed(it) && !is_refused(at))
        };
        // A new text of nothing else than what was sent, as "Eve - admin".
        let is_made_of = |(at, it): (usize, &Whole)| {
            let mut told: Vec<&str> = sent
                .iter()
                .map(|it| &*it.1)
                .filter(|it| tells(it))
                .collect();
            told.sort_by_key(|it| std::cmp::Reverse(it.len()));
            let rest = told
                .iter()
                .fold(it.value.clone(), |rest, it| rest.replace(it, " "));
            is_more(&it)
                && !is_field(it)
                && rest != it.value
                && !rest.contains(char::is_alphanumeric)
                && !is_refused(at)
        };
        // The same text around another value, as "You sign in with …".
        let is_framed = |old: &str, new: &str| {
            let mut told = sent.iter().filter(|(_, it)| tells(it));
            told.any(|(_, it)| {
                new.match_indices(&**it).any(|(at, _)| {
                    let (before, after) = (&new[..at], &new[at + it.len()..]);
                    let is_in = |it: Option<char>| it.is_some_and(char::is_alphanumeric);
                    !is_in(before.chars().next_back())
                        && !is_in(after.chars().next())
                        && (1..old.len()).contains(&(before.len() + after.len()))
                        && old.starts_with(before)
                        && old.ends_with(after)
                        && ![before, after].into_iter().any(says_no)
                })
            })
        };
        // `cancel` makes "open" of an order "cancelled by you", and a message can say
        // that nothing was cancelled. A payment takes its amount away.
        let is_done = |old: &str, new: &str| {
            let (old, new) = without_the_same(old, new);
            let of = |all: &[&str]| -> Vec<String> {
                let all = all
                    .iter()
                    .flat_map(|it| it.split(|it: char| !it.is_alphanumeric()));
                all.filter(|it| !it.is_empty())
                    .map(str::to_string)
                    .collect()
            };
            let number = |all: &[&str]| match all {
                [it] => it
                    .trim_matches(|it: char| !it.is_ascii_digit())
                    .replace(',', "")
                    .parse::<f64>()
                    .ok(),
                _ => None,
            };
            let moved = number(&old)
                .zip(number(&new))
                .map(|(old, new)| (new - old).abs());
            let moved = moved.filter(|it| *it > 1.0);
            let mut amounts = sent.iter().filter_map(|(_, it)| it.parse::<f64>().ok());
            let (old, new) = (of(&old), of(&new));
            let mut verbs = words.iter().chain(&sent).map(|(_, it)| &**it);
            amounts.any(|by| moved.is_some_and(|it| (it - by).abs() < 0.005))
                || (1..=3).contains(&old.len())
                    && new.len() <= 5
                    && verbs.any(|verb| {
                        let is_done = |it: &&String| is_done_by(verb, it, new.len() == 1);
                        new.iter().any(|it| is_done(&it))
                            && !old.iter().any(|it| is_done(&it))
                            && !new.iter().any(|it| !is_done(&it) && says_no(it))
                    })
        };
        let is_in_place = |it: &Whole| {
            old(it).is_some_and(|old| is_framed(old, &it.value) || is_done(old, &it.value))
        };
        // The thing itself is no longer in its list.
        let is_gone = || {
            let is_it = |it: &Whole, (name, value): &Leaf| {
                // An id is in "Order #1234" too, and "orders" is in any text.
                let is_id = value.contains(|it: char| it.is_ascii_digit());
                let are_ids = it.name.ends_with("id") && name.ends_with("id");
                it.value == *value && (tells(value) || are_ids)
                    || tells(value) && is_id && has_word(&it.value, value)
            };
            let has = |all: &[Whole], thing: &Leaf| all.iter().any(|it| is_it(it, thing));
            (last.len() < second.len() || changes.iter().any(|it| it.new.is_none()))
                && words
                    .iter()
                    .chain(&sent)
                    .any(|thing| has(&first, thing) && has(&second, thing) && !has(&last, thing))
        };
        if sent.iter().any(is_put)
            || last.iter().enumerate().any(is_made_of)
            || last.iter().any(is_in_place)
            || is_gone()
        {
            return Self::Whole;
        }
        let quotes = |text: &str| sent.iter().any(|(_, it)| tells(it) && has_word(text, it));
        let had: HashSet<&str> = second.iter().map(|it| &*it.value).collect();
        let mut texts = last
            .iter()
            .map(|it| &*it.value)
            .filter(|it| !had.contains(it));
        let mut news = changes.iter().filter_map(|it| it.new.as_deref());
        match texts.any(quotes) || news.any(|it| quotes(&low(it))) {
            true => Self::Quoted,
            false => Self::Nothing,
        }
    }
}

/// The words of two texts, without those that both begin and end with.
fn without_the_same<'a>(old: &'a str, new: &'a str) -> (Vec<&'a str>, Vec<&'a str>) {
    let [mut old, mut new] = [old, new].map(|it| it.split(' ').collect::<Vec<_>>());
    for _ in 0..2 {
        let same = old
            .iter()
            .zip(&new)
            .take_while(|(old, new)| old == new)
            .count();
        for its in [&mut old, &mut new] {
            its.drain(..same);
            its.reverse();
        }
    }
    (old, new)
}

/// `cancelled` is what `cancel` does. The verb itself is it only alone, as in "cancel
/// requested" nothing is done.
fn is_done_by(verb: &str, word: &str, is_alone: bool) -> bool {
    let stem = verb.trim_end_matches(['e', 'y']);
    let is_verb = verb.len() >= 4 && verb.bytes().all(|it| it.is_ascii_alphabetic());
    is_verb && (word == verb && is_alone || word.starts_with(stem) && word.ends_with("ed"))
}

/// Whether an answer says that the write was not done. One that is late or failed
/// says nothing of who sent it.
fn is_refusal(answer: &TransactionRecord, before: &TransactionRecord) -> bool {
    let body = json(answer).unwrap_or_default();
    let says = |(name, value): (&String, &Value)| {
        let word = low(&plainly(&value.to_string()));
        match &*plain(name) {
            "ok" | "success" | "succeeded" | "issuccess" => word == "false",
            "error" | "errors" => is_told(Some(value)),
            "status" | "result" => {
                matches!(&*word, "error" | "fail" | "failed" | "failure" | "denied")
            }
            "code" | "statuscode" => word.len() == 3 && word.starts_with(['4', '5']),
            _ => false,
        }
    };
    matches!(answer.status, Some(400..=407 | 409..=428 | 430..=499))
        || looks_signed_out(answer)
        || asks_password(answer) && !asks_password(before)
        || graphql_error(answer).is_some()
        // WordPress answers this to a request without its token.
        || body == false || body == 0 || body == -1
        || body.as_object().is_some_and(|it| it.iter().any(says))
}

/// What a look says, held to what was sent, and to what the `first` one said.
/// The page of the person who sent the write can show it once though the server
/// refused it: in the form that it leads back to, or in a message.
pub(super) fn held(
    judged: Judged,
    first: Option<&Judged>,
    looks: [&TransactionRecord; 3],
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
    let before = looks[1];
    let is_out = |it: &TransactionRecord| {
        looks_signed_out(it) || asks_password(it) && !asks_password(before)
    };
    // One that has no change came from a cache.
    let held = first.filter(|it| it.may_come);
    let shown = held.filter(|it| !it.changes.is_empty());
    let has = Has::of(looks, &judged.changes, write);
    if let Some(shown) = shown.filter(|_| has != Has::Whole) {
        return unclear(ONCE, shown.clone());
    }
    let is_refused = answer.is_some_and(|it| is_refusal(it, before));
    match judged.verdict {
        // The look shows that its own cookies are good, not those of the write.
        Outcome::Refused
            if answer.is_some_and(is_out) && !who(&write.headers).is_subset(&who(owner)) =>
        {
            return unclear(
                "The write looks signed out: its sign-in may have ended",
                judged,
            );
        }
        Outcome::Changed if is_refused => return unclear(REFUSED, judged),
        // Its status can be the reason that it is unclear.
        Outcome::Unchanged | Outcome::Unclear
            if is_refused && judged.why.iter().all(|it| it.starts_with(ANSWERS)) =>
        {
            return Judged {
                verdict: Outcome::Refused,
                ..judged
            }
        }
        Outcome::Unchanged if first.is_some() => {
            return match forged.may_need() {
                Some(why) => unclear(&why, judged),
                None => judged,
            };
        }
        Outcome::Changed => {}
        _ => return judged,
    }
    if has == Has::Nothing {
        unclear(NOT_ITS, judged)
    } else if has == Has::Quoted {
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
    /// Why a look without a change says nothing: a server can keep another shop for
    /// each team, or read JSON alone.
    fn may_need(&self) -> Option<String> {
        let needs = (!self.without.is_empty()).then(|| format!("need {}", self.without.join(", ")));
        let reads = self.is_text.then(|| "not have read the body".to_string());
        let may: Vec<_> = needs.into_iter().chain(reads).collect();
        (!may.is_empty()).then(|| format!("The server may {}", may.join(", or may ")))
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
