//! As another site: the write goes out once as a page of any site can have a
//! browser send it, with the person's cookies. Without a preflight that is a
//! POST with the body of a form or of plain text, and nothing of the app's own.
//! Whether such a page can do it takes judgement: a token has any name, and a page
//! can show what it refused. So this gives no verdict: it says what the write was
//! answered, what changed, and what such a page has to know or cannot send.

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
    let mut went = says("went", &without, "");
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
    // One that takes no body can take a delete for one of all.
    let reads = ": a server that reads only JSON sees an empty body";
    Ok(Forged {
        goes: Some(says("goes", &without, reads)).filter(|it| !it.is_empty()),
        went: went.trim().to_string(),
        without,
        needs: needs(write),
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
        let argument = r#"(\$?\w+)\s*:\s*(?:"((?:[^"\\]|\\.)*)"|([\w.-]+))"#;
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
    let plain = own.into_iter().map(|(name, value)| (name, plainly(&value)));
    all.extend(plain);
    // A mutation can have its values in its text.
    let asks: Value = serde_json::from_slice(&body).unwrap_or_default();
    let asks = asks["query"].as_str().unwrap_or_default();
    if asks.trim_start().starts_with("mutation") {
        all.retain(|(_, value)| value != asks);
        // `$name: String` has a type there.
        let its = ARGUMENT.captures_iter(asks);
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

/// Whether a part of a path is a token, as cPanel has it there, or an id. `v1`,
/// `oauth2` and `getUserByName` are of the app.
fn is_token_part(part: &str) -> bool {
    let digits = part.bytes().filter(u8::is_ascii_digit).count();
    part.len() >= 8 && digits >= 3 && is_made_up(part)
}

/// The names of what the write has that such a page has to know. One too many does no
/// harm, as this is no verdict.
fn needs(write: &EditableRequest) -> Vec<String> {
    let path = write.path.split('?').next().unwrap_or_default();
    let parts = path.split('/').enumerate();
    let parts = parts.filter(|(_, it)| is_token_part(it));
    let parts = parts.map(|(nth, _)| format!("part {nth} of the path"));
    let named = all_sent(write).into_iter().filter_map(|(name, value)| {
        // Joomla has the token as the name of a field.
        if is_random(&name) {
            return Some("the name of a field".to_string());
        }
        let is_code = value.len() > 5 && value.bytes().all(|it| it.is_ascii_digit());
        (is_code || is_made_up(&value) || hidden::tells(&name, &value, true)).then_some(name)
    });
    distinct(parts.chain(named))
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

/// What the look has in place of what it had, or that it has nothing. `first` is what
/// an earlier look said.
pub(super) fn judge(
    looks: [&TransactionRecord; 3],
    write: &EditableRequest,
    first: Option<&Judged>,
) -> Judged {
    let sent = values_sent(write);
    let judged = looked(looks, &sent, || {
        let stood = stood_there(&sent, looks[1]).then(|| STOOD.to_string());
        Judged::new(Outcome::Unchanged, stood)
    });
    match first.filter(|it| judged.changes.is_empty() && !it.changes.is_empty()) {
        // In a message, or in the form that a refusal leads back to.
        Some(first) if judged.verdict == Outcome::Unchanged => Judged {
            why: Some("The page showed it once".to_string()),
            ..first.clone()
        },
        _ => judged,
    }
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
            without_tokens(to.path())
        )
    });
    format!("{ANSWERS} {status}{}.", leads.unwrap_or_default())
}

/// A path as it can stand in a report: a part of it can sign somebody in.
fn without_tokens(path: &str) -> String {
    let shown = |it| if is_token_part(it) { HIDDEN } else { it };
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
    ) -> Judged {
        let shows = look.path.split(['?', '#']).next().unwrap_or_default();
        let shows = look
            .operation
            .clone()
            .unwrap_or_else(|| without_tokens(shows));
        let nothing = judged.verdict == Outcome::Unchanged;
        let nothing = nothing.then(|| format!("Nothing changed in {shows}."));
        let why = judged.why.as_deref();
        let why = why.map(|it| format!("{}.", it.trim_end_matches('.')));
        let needs = self.needs.join(", ");
        let needs = (!needs.is_empty()).then(|| format!("Another site has to know {needs}."));
        let all = [Some(answered(answer)), nothing, why, needs];
        judged.why = Some(all.into_iter().flatten().collect::<Vec<_>>().join(" "));
        judged.verdict = Outcome::Sent;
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
