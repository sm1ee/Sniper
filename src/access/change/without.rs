//! What Check change leaves out of the write: one thing of it, by its name. Without
//! a token the owner's data tells whether the server asks for one, and without
//! `approved_by` whether it asks for that. The person names it, and nothing here
//! does: without what names the thing a delete can be one of all.

use base64::{engine::general_purpose::STANDARD, Engine as _};

use super::*;
use crate::{
    access::other_site::{OF_A_BROWSER, OF_ITS_KIND},
    model::{BodyEncoding, HeaderRecord},
    response_changes::{is_random, members},
    sign_ins::who,
};

/// Of those that a preview lists: a body can have thousands, and each has its name
/// still.
pub(super) const MOST_LISTED: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum In {
    Body,
    Query,
    Header,
    Cookie,
}

impl In {
    fn word(self) -> &'static str {
        match self {
            Self::Body => "body",
            Self::Query => "query",
            Self::Header => "header",
            Self::Cookie => "cookie",
        }
    }
}

/// One thing that a write can go without.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct Part {
    /// What `leave_out` takes: with its place where another one has the name too, or by
    /// its number where the name can be a secret.
    pub name: String,
    #[serde(rename = "in")]
    pub place: In,
    /// `user.token`, as it stands there.
    #[serde(skip)]
    path: String,
    /// `token` of that, and the values that it has.
    #[serde(skip)]
    pub key: String,
    #[serde(skip)]
    pub values: Vec<String>,
    /// What is taken away: of the body, of the path, or of the header with this
    /// number, and None for the whole of it.
    #[serde(skip)]
    cut: Option<Range<usize>>,
    #[serde(skip)]
    header: usize,
    #[serde(skip)]
    is_the_sign_in: bool,
    #[serde(skip)]
    has_no_name: bool,
}

impl Part {
    fn new(place: In, path: String, cut: impl Into<Option<Range<usize>>>) -> Self {
        Self {
            name: String::new(),
            place,
            key: path.clone(),
            path,
            values: Vec::new(),
            cut: cut.into(),
            header: 0,
            is_the_sign_in: false,
            has_no_name: false,
        }
    }

    /// Whether one of a request is called so. A header has its name in any letters.
    fn is_called(&self, path: &str) -> bool {
        match self.place {
            In::Header => self.path.eq_ignore_ascii_case(path),
            _ => self.path == path,
        }
    }

    /// Whether what went out has it as often as what was made: a Replace rule can
    /// put it back.
    pub(super) fn is_out(&self, made: &EditableRequest, went: &EditableRequest) -> bool {
        let count = |request: &EditableRequest| {
            let all = parts(request).into_iter();
            all.filter(|it| it.place == self.place && it.is_called(&self.path))
                .count()
        };
        count(made) == count(went)
    }
}

/// Whether a name can be a secret by itself: Joomla has its token there, and a text that
/// is no form is read as a name.
pub(super) fn is_no_name(name: &str) -> bool {
    let mut parts = name.split(['.', '[', ']', '/']).chain([name]);
    name.contains(['"', '{', '}', '<', '>']) || parts.any(is_random)
}

/// What to take away so that one of several goes with the mark beside it, and all the
/// others stay as they are written.
fn cuts(places: &[Range<usize>]) -> impl Iterator<Item = Range<usize>> + '_ {
    places.iter().enumerate().map(
        |(nth, it)| match (places.get(nth + 1), nth.checked_sub(1)) {
            (Some(next), _) => it.start..next.start,
            (None, Some(before)) => places[before].end..it.end,
            (None, None) => it.clone(),
        },
    )
}

/// The pairs of a query, of a form or of a cookie: where each stands, and it itself.
fn pairs(text: &[u8], from: usize, mark: u8) -> Vec<(Range<usize>, &[u8])> {
    let mut at = from;
    let each = text[from..].split(|it| *it == mark).map(|pair| {
        let its = pair.trim_ascii();
        let start = at + (its.as_ptr() as usize - pair.as_ptr() as usize);
        at += pair.len() + 1;
        (start..start + its.len(), its)
    });
    each.filter(|(_, pair)| !pair.is_empty()).collect()
}

/// The names of a query or of a form.
fn named(place: In, text: &[u8], from: usize, found: &mut Vec<Part>) {
    let all = pairs(text, from, b'&');
    let places: Vec<_> = all.iter().map(|it| it.0.clone()).collect();
    for ((_, pair), cut) in all.iter().zip(cuts(&places)) {
        let Some((name, value)) = url::form_urlencoded::parse(pair).next() else {
            continue;
        };
        found.push(Part {
            key: match place {
                In::Body => also::in_form(&name).1.to_string(),
                _ => name.to_string(),
            },
            values: vec![value.into_owned()],
            has_no_name: !pair.contains(&b'='),
            ..Part::new(place, name.into_owned(), cut)
        });
    }
}

/// The fields of a JSON body, each before those in it, and the steps of JSON Patch.
fn fields(body: &str, text: &str, at: &str, steps: &[String], found: &mut Vec<Part>) {
    let start = |part: &str| part.as_ptr() as usize - body.as_ptr() as usize;
    let (all, is_list) = (members(text), text.starts_with('['));
    let mut end = start(text) + 1;
    let places = all.iter().map(|(_, value)| {
        let begins = match is_list {
            true => start(value),
            false => end + body[end..].find('"').unwrap_or(0),
        };
        end = start(value) + value.len();
        begins..end
    });
    let places: Vec<_> = places.collect();
    let is_graphql = at.is_empty()
        && all
            .iter()
            .any(|it| matches!(&*it.0 .0, "query" | "operationName" | "extensions"));
    for (nth, (((key, _), value), cut)) in all.iter().zip(cuts(&places)).enumerate() {
        let place = match is_list {
            true => format!("{at}[{nth}]"),
            false if at.is_empty() => key.clone(),
            false => format!("{at}.{key}"),
        };
        if let Some(step) = steps.get(nth) {
            found.push(Part::new(In::Body, step.clone(), cut));
            continue;
        }
        if !is_list {
            let mut its = Vec::new();
            // What is in an object has its own turn.
            if let Some(value) = serde_json::from_str(value)
                .ok()
                .filter(|it: &Value| !it.is_object())
            {
                leaves(key, &value, &mut its);
            }
            its.retain(|(name, _)| name == key);
            found.push(Part {
                key: key.clone(),
                values: its.iter().map(|it| forged::plainly(&it.1)).collect(),
                ..Part::new(In::Body, place.clone(), cut)
            });
        }
        if value.starts_with(['{', '[']) {
            // As the fields that are added are called.
            let is_around = is_graphql && !is_list && key == "variables";
            let at = if is_around { "" } else { &place };
            fields(body, value, at, &[], found);
        }
    }
}

fn of_body(write: &EditableRequest, found: &mut Vec<Part>) {
    let text = write.body.trim();
    let is_text = write.body_encoding == BodyEncoding::Utf8;
    let is_json = is_text && text.starts_with(['{', '[']);
    if is_json && serde_json::from_str::<Value>(text).is_ok() {
        let steps = also::steps(&write.body).unwrap_or_default().into_iter();
        let steps: Vec<_> = steps.map(|(at, name, _)| format!("{at}/{name}")).collect();
        return fields(&write.body, text, "", &steps, found);
    }
    let body = write.body_bytes();
    if is_form(write) {
        // `curl -d` sends any text with the type of a form. No form has these in a name.
        let is_other = |it: &u8| it.is_ascii_control() || b" \"{}<>".contains(it);
        let all = pairs(&body, 0, b'&');
        let mut names = all.iter().map(|it| it.1.split(|it| *it == b'=').next());
        let is_text = names.any(|it| it.is_some_and(|it| it.iter().any(is_other)));
        if !is_text && all.iter().any(|it| it.1.contains(&b'=')) {
            named(In::Body, &body, 0, found);
        }
        return;
    }
    let kind = write.content_type().unwrap_or_default();
    for (range, name, value) in forged::all_parts(&body, &kind) {
        // The first has no end of a line in front of it.
        let end = range.end + if range.start == 0 { 2 } else { 0 };
        found.push(Part {
            values: value.into_iter().collect(),
            ..Part::new(In::Body, name, range.start..end)
        });
    }
}

/// The headers of the app, `Origin` and `Referer`, and the cookies.
fn of_headers(headers: &[HeaderRecord], found: &mut Vec<Part>) {
    let signs_in = |headers: &[HeaderRecord], any_known: bool| match any_known {
        true => !who(headers).is_empty(),
        false => may_sign_in(headers),
    };
    let any_known = !who(headers).is_empty();
    let is_signed_in = signs_in(headers, any_known);
    let mut add = |part: Part| {
        let mut rest = headers.to_vec();
        part.take(&mut rest);
        let is_the_sign_in = is_signed_in && !signs_in(&rest, any_known);
        found.push(Part {
            is_the_sign_in,
            ..part
        });
    };
    for (header, it) in headers.iter().enumerate() {
        let name = it.name.trim().to_ascii_lowercase();
        if name == "cookie" {
            let all = pairs(it.value.as_bytes(), 0, b';');
            let places: Vec<_> = all.iter().map(|it| it.0.clone()).collect();
            for (place, cut) in places.iter().zip(cuts(&places)) {
                let pair = &it.value[place.clone()];
                let name = pair.split_once('=').map_or(pair, |it| it.0).trim_end();
                add(Part {
                    header,
                    has_no_name: !pair.contains('='),
                    ..Part::new(In::Cookie, name.to_string(), cut)
                });
            }
            continue;
        }
        let is_browsers = OF_A_BROWSER.contains(&&*name)
            || OF_ITS_KIND.contains(&&*name) && !matches!(&*name, "origin" | "referer")
            || name.starts_with("sec-ch-")
            || name == "transfer-encoding";
        if !is_browsers {
            add(Part {
                header,
                ..Part::new(In::Header, it.name.trim().to_string(), None)
            });
        }
    }
}

/// All that a write can go without, each under a name of its own.
pub(super) fn parts(write: &EditableRequest) -> Vec<Part> {
    let mut found = Vec::new();
    of_body(write, &mut found);
    if let Some(query) = write.path.find('?') {
        named(In::Query, write.path.as_bytes(), query + 1, &mut found);
    }
    of_headers(&write.headers, &mut found);

    let called = |it: &Part| match it.place {
        In::Header => it.path.to_ascii_lowercase(),
        _ => it.path.clone(),
    };
    let mut all = HashMap::<_, usize>::new();
    for it in &found {
        *all.entry((called(it), None)).or_default() += 1;
        *all.entry((called(it), Some(it.place.word()))).or_default() += 1;
    }
    let (mut turns, mut places) = (HashMap::<_, usize>::new(), HashMap::<_, usize>::new());
    for it in &mut found {
        let (name, word) = (called(it), it.place.word());
        let count = |place| all.get(&(name.clone(), place)).copied().unwrap_or_default();
        let (everywhere, here) = (count(None), count(Some(word)));
        let turn = turns.entry((name.clone(), word)).or_default();
        *turn += 1;
        let nth = places.entry(word).or_default();
        *nth += 1;
        it.has_no_name |= it.place != In::Header && is_no_name(&it.path);
        it.name = match here {
            _ if it.has_no_name => format!("part {nth} of the {word}"),
            _ if everywhere == 1 => it.path.clone(),
            1 => format!("{} ({word})", it.path),
            _ => format!("{} ({word}, {turn} of {here})", it.path),
        };
    }
    found
}

/// What a write goes without where only a field or a value of the query can be left
/// out: a browser sends the rest by itself.
pub(super) fn listed(parts: &[Part], is_another_site: bool) -> impl Iterator<Item = &Part> {
    parts.iter().filter(move |it| {
        !it.is_the_sign_in && (!is_another_site || matches!(it.place, In::Body | In::Query))
    })
}

/// The one of this name. The error is a sentence for whoever asked.
pub(super) fn find<'a>(
    parts: &'a [Part],
    asked: &str,
    is_another_site: bool,
) -> Result<&'a Part, String> {
    let mut all = parts.iter().filter(|it| it.name == asked);
    let part = match all.next() {
        Some(it) => it,
        None => {
            let lower = asked.to_lowercase();
            // That a secret is there is told to nobody who tries one.
            let of_name = |it: &&Part| !it.has_no_name && it.path.to_lowercase() == lower;
            let all: Vec<_> = parts.iter().filter(of_name).collect();
            match all[..] {
                [] => return Err(format!("This request has no {asked} that can be left out.")),
                [one] => one,
                _ => {
                    let names: Vec<_> = all.iter().map(|it| &*it.name).collect();
                    let count = names.len();
                    let names = names.join(", ");
                    return Err(format!(
                        "{asked} is there {count} times. Name one: {names}."
                    ));
                }
            }
        }
    };
    if part.is_the_sign_in {
        let name = &part.name;
        return Err(format!(
            "Without {name} nothing signs it in. Send it signed out."
        ));
    }
    if listed(std::slice::from_ref(part), is_another_site)
        .next()
        .is_none()
    {
        return Err(
            "As another site only a field of the body or a value of the query can be left out."
                .to_string(),
        );
    }
    Ok(part)
}

impl Part {
    /// Takes it out of the headers.
    fn take(&self, headers: &mut Vec<HeaderRecord>) {
        match &self.cut {
            Some(cut) => {
                let value = &mut headers[self.header].value;
                value.replace_range(cut.clone(), "");
                if value.trim().is_empty() {
                    headers.remove(self.header);
                }
            }
            None => _ = headers.remove(self.header),
        }
    }

    /// Takes it out of the write that it was found in, of which all else stays as it
    /// is written.
    pub(super) fn leave_out(&self, write: &mut EditableRequest) {
        match (self.place, &self.cut) {
            (In::Body, Some(cut)) => {
                let mut body = write.body_bytes();
                body.drain(cut.clone());
                write.body = match write.body_encoding {
                    BodyEncoding::Utf8 => String::from_utf8_lossy(&body).into_owned(),
                    BodyEncoding::Base64 => STANDARD.encode(&body),
                };
                write.normalize_content_length();
            }
            (In::Query, Some(cut)) => {
                write.path.replace_range(cut.clone(), "");
                if write.path.ends_with('?') {
                    write.path.pop();
                }
            }
            _ => self.take(&mut write.headers),
        }
    }

    /// What it means, for who is asked before.
    pub(super) fn warns(&self) -> String {
        let name = &self.name;
        format!("Without {name} it can change more than the one thing.")
    }
}

#[cfg(test)]
#[path = "without_tests.rs"]
mod tests;
