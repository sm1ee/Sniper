//! What Check change sends beside the write as it is written: fields that the
//! look shows and the write does not have. Some servers store whatever comes,
//! also a role. A field counts as set only where the look has the very value that
//! was sent in place of another one: some change it, some log what they were
//! sent, and a new thing can have the same value by default.

use std::sync::LazyLock;

use regex::Regex;

use super::*;
use crate::{
    access::inputs::is_secret,
    model::{percent_encode, BodyEncoding},
    response_changes::members,
};

pub(super) type Also = serde_json::Map<String, Value>;

const MOST_FIELDS: usize = 40;
/// Longer pages are not read for fields, nor more objects of a write.
const LONGEST_LOOK: usize = 1 << 20;
const MOST_OBJECTS: usize = 100;
/// How much of a value a reason has.
const LONGEST_SAID: usize = 60;

const NO_PLACE: &str = "Fields go into a JSON object or a plain form.";
const NOTHING_SHOWN: &str = "The look shows nothing else of what was sent";

/// One that the look shows and the write does not have.
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct Field {
    name: String,
    value: Value,
}

/// An object in a body, or the whole of a form, as its text has it.
struct Object<'a> {
    text: &'a str,
    members: Vec<(String, &'a str)>,
    /// It is one of a list, or in one.
    is_listed: bool,
}

impl<'a> Object<'a> {
    fn has(&self, name: &str) -> bool {
        self.members.iter().any(|it| plain(&it.0) == plain(name))
    }

    /// The objects of a JSON body, each before those in it. A request of GraphQL
    /// is no data, and what stands beside its variables is one of them.
    fn all(text: &'a str, is_listed: bool, found: &mut Vec<Self>) {
        let is_list = text.starts_with('[');
        let named = |((name, _), value)| (name, value);
        let own: Vec<_> = members(text).into_iter().map(named).collect();
        let has = |name: &str, start: char| {
            let mut own = own.iter();
            own.any(|(it, value)| it == name && value.starts_with(start))
        };
        let is_graphql = !is_list
            && has("variables", '{')
            && (has("query", '"') || has("operationName", '"') || has("extensions", '{'));
        let within: Vec<&str> = if is_graphql {
            let variables = own.iter().filter(|(name, _)| name == "variables");
            let each = variables.flat_map(|(_, value)| members(value));
            each.map(|(_, value)| value).collect()
        } else {
            own.iter().map(|(_, value)| *value).collect()
        };
        if !is_list && !is_graphql {
            found.push(Self {
                text,
                members: own,
                is_listed,
            });
        }
        for value in within {
            if value.starts_with(['{', '[']) {
                Self::all(value, is_listed || is_list, found);
            }
        }
    }

    fn of_json(text: &'a str) -> Vec<Self> {
        let text = text.trim();
        let mut found = Vec::new();
        if text.starts_with(['{', '[']) && serde_json::from_str::<Value>(text).is_ok() {
            Self::all(text, false, &mut found);
        }
        found
    }

    fn of_write(write: &'a EditableRequest) -> Vec<Self> {
        if write.body_encoding != BodyEncoding::Utf8 {
            return Vec::new();
        }
        if !is_form(write) {
            return Self::of_json(&write.body);
        }
        let pairs = write.body.split('&').filter(|it| !it.is_empty());
        let pairs = pairs.map(|pair| {
            let (_, value) = pair.split_once('=').unwrap_or((pair, ""));
            let name = url::form_urlencoded::parse(pair.as_bytes()).next();
            (name.map(|it| it.0.into_owned()).unwrap_or_default(), value)
        });
        vec![Self {
            text: &write.body,
            members: pairs.collect(),
            is_listed: false,
        }]
    }
}

/// The object that the write is about, in the write and in the look: the two
/// with the most names in common. Of a list it is the one whose id, or another
/// value, the write has.
fn pair<'a, 'b>(
    write: &'a EditableRequest,
    objects: &'a [Object<'a>],
    look: &'b [Object<'b>],
) -> Option<(&'a Object<'a>, &'b Object<'b>)> {
    let of_body = objects.iter().flat_map(|it| &it.members);
    let sent = of_body.map(|(_, value)| unquoted(value));
    let sent = sent.chain(write.path.split(['/', '?', '&', '=']));
    let sent: HashSet<&str> = sent.filter(|value| !is_word(value)).collect();
    let (mut most, mut best) = ((0, 0), None);
    for one in objects.iter().take(MOST_OBJECTS) {
        let names: HashSet<String> = one.members.iter().map(|it| plain(&it.0)).collect();
        for other in look {
            let shared = other.members.iter();
            let shared = shared.filter(|it| names.contains(&plain(&it.0))).count();
            let same = other.members.iter();
            let same = same.filter(|it| sent.contains(unquoted(it.1))).count();
            if shared > 0 && (shared, same) > most {
                (most, best) = ((shared, same), Some((one, other)));
            }
        }
    }
    best
}

fn body_of(look: &TransactionRecord) -> Option<std::borrow::Cow<'_, str>> {
    text(look.response.as_ref()).filter(|it| it.len() <= LONGEST_LOOK)
}

/// What the look shows of the thing and the write does not have, those that
/// people look for first.
pub(super) fn fields(write: &EditableRequest, look: &TransactionRecord) -> Vec<Field> {
    let shown = body_of(look).unwrap_or_default();
    let (objects, shown) = (Object::of_write(write), Object::of_json(&shown));
    let Some((one, other)) = pair(write, &objects, &shown) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let fields = other.members.iter().filter(|(name, value)| {
        !one.has(name)
            && !is_secret(name, unquoted(value))
            && value.chars().count() <= LONGEST_VALUE
            && seen.insert(name)
    });
    let field = |(name, value): &(String, &str)| {
        let value = serde_json::from_str(value).ok()?;
        let name = name.clone();
        Some(Field { name, value })
    };
    let mut fields: Vec<_> = fields.filter_map(field).collect();
    fields.sort_by_key(|field| !is_sought(&field.name));
    fields.truncate(MOST_FIELDS);
    fields
}

/// Whether a field says what its account may do, or whose a thing is.
fn is_sought(name: &str) -> bool {
    const WORDS: [&str; 11] = [
        "role",
        "admin",
        "plan",
        "price",
        "amount",
        "balance",
        "credit",
        "owner",
        "status",
        "verified",
        "permission",
    ];
    let lower = name.to_ascii_lowercase();
    let mut after_is = name.strip_prefix("is").unwrap_or_default().chars();
    let is_flag = after_is
        .next()
        .is_some_and(|it| it == '_' || it.is_uppercase());
    is_flag
        || lower.ends_with("_id")
        || name.ends_with("Id")
        || WORDS.iter().any(|word| lower.contains(word))
}

/// Puts the fields into the write: beside those of the object that `look` shows
/// too, and the rest of the body stays as it was typed.
pub(super) fn add(
    write: &mut EditableRequest,
    also: &Also,
    look: Option<&TransactionRecord>,
) -> Result<(), String> {
    if also.is_empty() {
        return Ok(());
    }
    let shown = look.and_then(body_of).unwrap_or_default();
    let (objects, shown) = (Object::of_write(write), Object::of_json(&shown));
    let object = pair(write, &objects, &shown).map(|it| it.0);
    let object = object.or(objects.first()).ok_or(NO_PLACE)?;
    if let Some((name, _)) = also.iter().find(|(name, _)| object.has(name)) {
        return Err(format!(
            "{name} is in the request already. Change it there."
        ));
    }
    let is_form = is_form(write);
    let mut added = String::new();
    for (name, value) in also {
        let is_first = object.members.is_empty() && added.is_empty();
        if is_form {
            let kept = |it: u8| it.is_ascii_alphanumeric() || b"-._~".contains(&it);
            let value = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_string);
            let [name, value] = [name, &value].map(|it| percent_encode(it, kept));
            added += &format!("{}{name}={value}", if is_first { "" } else { "&" });
        } else {
            let name = Value::from(&**name);
            added += &format!("{}{name}:{value}", if is_first { "" } else { "," });
        }
    }
    let end = match object.members.last() {
        _ if is_form => write.body.len(),
        Some((_, value)) => value.as_ptr() as usize + value.len() - write.body.as_ptr() as usize,
        None => object.text.as_ptr() as usize + 1 - write.body.as_ptr() as usize,
    };
    let mut body = write.body.clone();
    body.insert_str(end, &added);
    write.body = body;
    write.normalize_content_length();
    Ok(())
}

static IN_LIST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[\d+\]").expect("a valid pattern"));

/// The path of a field without its places in lists.
// shortcut: a name that is no word is written in another way there, and then a
// field in it is unclear.
fn without_places(at: &str) -> String {
    let path = IN_LIST.replace_all(at, "");
    plain(path.trim_start_matches('.'))
}

/// The values of a body, each with the path of its field.
fn values(path: &str, value: &Value, found: &mut Vec<Leaf>) {
    match value {
        Value::Array(items) if !items.is_empty() => {
            items.iter().for_each(|it| values(path, it, found));
        }
        Value::Object(fields) if !fields.is_empty() => {
            for (name, it) in fields {
                let name = plain(name);
                let path = match path {
                    "" => name,
                    _ => format!("{path}.{name}"),
                };
                values(&path, it, found);
            }
        }
        _ => found.push((path.to_string(), value.to_string())),
    }
}

/// What a look shows.
struct Shown(Vec<Leaf>);

impl Shown {
    fn of(look: &TransactionRecord) -> Self {
        let mut found = Vec::new();
        if let Some(body) = json(look) {
            values("", &body, &mut found);
        }
        Self(found)
    }

    /// The values of a field, wherever it stands.
    fn named(&self, name: &str) -> Vec<&str> {
        let own = self.0.iter().filter(|(path, _)| is_named(path, name));
        let mut own: Vec<_> = own.map(|(_, value)| &**value).collect();
        own.sort_unstable();
        own
    }

    fn has(&self, (name, value): &Leaf) -> bool {
        self.named(name).iter().any(|it| is_same(it, value))
    }
}

/// `user.role` is `role`, and `user.payrole` is not.
fn is_named(path: &str, name: &str) -> bool {
    let before = path.strip_suffix(&*plain(name));
    before.is_some_and(|before| before.is_empty() || before.ends_with('.'))
}

/// The paths of the fields that have this value now by a change.
fn shown_in(change: &Seen, (name, value): &Leaf) -> Vec<String> {
    let mut inside = Vec::new();
    if let Some(Ok(new)) = change.new.as_deref().map(serde_json::from_str) {
        values(&without_places(&change.at), &new, &mut inside);
    }
    inside.retain(|(path, it)| is_named(path, name) && is_same(it, value));
    inside.into_iter().map(|(path, _)| path).collect()
}

/// Whether a value tells nothing: any two things can have it.
fn is_word(value: &str) -> bool {
    matches!(unquoted(value), "" | "true" | "false" | "null")
}

/// A value as a reason has it.
fn said(name: &str, value: &str) -> String {
    match value.chars().count() > LONGEST_SAID || is_secret(name, unquoted(value)) {
        true => String::new(),
        false => format!(" {value}"),
    }
}

fn stood_before(name: &str, value: &str) -> String {
    let said = said(name, value);
    format!("{name}{said} stood there before. Type another value.")
}

/// Whether the look is the page of the very thing that the write is about, by
/// its address and its id: what goes out by POST or to a list can be a new one.
fn is_page_of(
    write: &EditableRequest,
    look: &TransactionRecord,
    also: &Also,
    others: &[&Leaf],
) -> bool {
    let is_there = |object: &Object, (name, value): &Leaf| {
        let mut members = object.members.iter();
        members.any(|it| plain(&it.0) == plain(name) && is_same(it.1, value))
    };
    if !matches!(&*write.method, "PUT" | "PATCH") || look.graphql.is_some() {
        return false;
    }
    let [(sent_to, asks), (shown_at, shows)] = [&write.path, &look.path].map(|it| address(it));
    let is_at_it = sent_to == shown_at && (asks.is_empty() || asks == shows);
    let (above, id) = sent_to.rsplit_once('/').unwrap_or_default();
    let body = body_of(look).unwrap_or_default();
    let is_it = |object: &Object| {
        let mut members = object.members.iter();
        let has_id = members.any(|(name, value)| {
            matches!(&*plain(name), "id" | "uuid") && unquoted(value) == id && !id.is_empty()
        });
        let has_all = !others.is_empty() && others.iter().all(|it| is_there(object, it));
        is_at_it && !object.is_listed || has_id && (is_at_it || above == shown_at || has_all)
    };
    let shown = Object::of_json(&body);
    also.keys()
        .all(|name| shown.iter().any(|it| it.has(name) && is_it(it)))
}

/// Why the last look does not show what came of the write, if it does not: that
/// of somebody else never does, nor that of the sender once the thing is no
/// longer theirs.
fn hides(
    write: &EditableRequest,
    look: &TransactionRecord,
    also: &Also,
    sent: &[Leaf],
    [had, has]: [&Shown; 2],
    is_own: bool,
) -> Option<String> {
    let others = sent.iter();
    let others = others.filter(|it| !also.contains_key(&it.0) && !is_word(&it.1));
    let others: Vec<_> = others.collect();
    if others.iter().any(|it| has.has(it) && !had.has(it)) {
        return None;
    }
    if let Some(why) = look.response.as_ref().and_then(out_of_a_cache) {
        return Some(why.to_string());
    }
    let is_another = |it: &&Leaf| !has.has(it) && !has.named(&it.0).is_empty();
    if is_own && !others.iter().any(is_another) && is_page_of(write, look, also, &others) {
        return None;
    }
    // Another id would be another thing.
    let mut told = others.iter().filter(|it| !plain(&it.0).ends_with("id"));
    Some(match told.next() {
        Some((name, value)) if others.iter().all(|it| had.has(it)) => stood_before(name, value),
        _ => NOTHING_SHOWN.to_string(),
    })
}

/// Whether a change puts this value in place of another one.
fn sets(change: &Seen, all: &[Seen], before: &Shown, sent: &Leaf) -> bool {
    // Two things in one place of a list, where a new one came in.
    let parent = change.at.rsplit_once('.').map_or("", |(parent, _)| parent);
    let is_another = all.iter().any(|it| {
        let (of, name) = it.at.rsplit_once('.').unwrap_or(("", &it.at));
        of == parent && of.ends_with(']') && plain(name).ends_with("id")
    });
    let (place, value) = (without_places(&change.at), unquoted(&sent.1));
    shown_in(change, sent).iter().any(|path| {
        let had: Vec<_> = before.0.iter().filter(|it| it.0 == *path).collect();
        let is_new = !had.iter().any(|it| is_same(&it.1, value));
        if *path == place && !is_another {
            let is_first = is_new && before.named(&sent.0).is_empty();
            return change.old.is_some() || is_first || is_new && !had.is_empty();
        }
        // In a new thing "open" can be what each begins with, and 0.01 is not.
        let number = value.parse::<f64>();
        is_new && !had.is_empty() && number.is_ok_and(|it| it != 0.0 && it != 1.0)
    })
}

/// What came of the fields, by what the owner is given before and after the
/// write. `is_own` says that the look is of the account that sends the write.
pub(super) fn judge(
    looks: [&TransactionRecord; 3],
    answer: Option<&TransactionRecord>,
    write: &EditableRequest,
    has_others_token: bool,
    also: &Also,
    is_own: bool,
) -> Judged {
    let [_, before, after] = looks;
    if let Some(why) = shows_nothing(after, before) {
        return Judged::unclear(format!("The last look failed: {why}"));
    }
    let all = values_sent(write);
    let (changes, doubt, _) = changes(looks, &all);
    let sent = also.iter().map(|(name, value)| {
        let mut sent = Vec::new();
        leaves(name, value, &mut sent);
        (&**name, value, sent)
    });
    let sent: Vec<_> = sent.collect();
    let (had, has) = (Shown::of(before), Shown::of(after));
    let sets_one = |change: &Seen, sent: &[Leaf]| {
        let mut sent = sent.iter();
        sent.any(|it| sets(change, &changes, &had, it))
    };
    let is_set = |sent: &[Leaf]| {
        sent.iter().all(|it| has.has(it)) && changes.iter().any(|it| sets_one(it, sent))
    };
    let (set, left): (Vec<_>, Vec<_>) = sent.iter().partition(|it| is_set(&it.2));
    if set.is_empty() && changes.is_empty() && doubt.is_none() {
        let sent: Vec<_> = sent.iter().flat_map(|it| it.2.clone()).collect();
        let told = answered(answer, has_others_token, &sent, before);
        if told.verdict != Outcome::Unchanged {
            return told;
        }
    }
    if !set.is_empty() {
        let is_set = |change: &Seen| set.iter().any(|it| sets_one(change, &it.2));
        let (mut first, rest): (Vec<_>, Vec<_>) =
            changes.iter().cloned().partition(|it| is_set(it));
        first.extend(rest);
        let set = set.iter().map(|it| it.0.to_string()).collect();
        return Judged {
            set,
            ..Judged::changed(first)
        };
    }

    let hidden = hides(write, after, also, &all, [&had, &has], is_own);
    let why = |name: &str, value: &Value, sent: &[Leaf]| {
        let value = value.to_string();
        let typed = said(name, &value);
        let (old, new) = (had.named(name), has.named(name));
        let (is_there, stood_there) = (
            sent.iter().all(|it| has.has(it)),
            sent.iter().all(|it| had.has(it)),
        );
        let is_in = |values: &[&str], it: &&str| values.contains(it);
        Err(if is_there && stood_there {
            stood_before(name, &value)
        } else if is_there {
            let has_it = |it: &Seen| sent.iter().any(|leaf| !shown_in(it, leaf).is_empty());
            match changes.iter().any(has_it) {
                true => format!("Only what is new shows {name}{typed}"),
                false => OWN_DIFFER.to_string(),
            }
        } else if new.is_empty() {
            format!("The look does not show {name}")
        } else if old.is_empty() {
            format!("What is new has another {name}")
        // One more of a list can have the value that the others have.
        } else if !(new.iter().all(|it| is_in(&old, it)) && old.iter().all(|it| is_in(&new, it))) {
            format!(
                "{name} changed, but not to{}",
                if typed.is_empty() {
                    " what was sent"
                } else {
                    &typed
                }
            )
        } else if let Some(why) = &hidden {
            why.clone()
        } else {
            let is_one = new.iter().all(|it| *it == new[0]);
            return Ok(match said(name, new[0]) {
                still if is_one && !still.is_empty() => format!("{name} is still{still}"),
                _ => format!("{name} did not change"),
            });
        })
    };
    let told = left
        .iter()
        .map(|(name, value, sent)| why(name, value, sent));
    let judged = match told.collect::<Result<Vec<_>, _>>() {
        Ok(still) => Judged::new(Outcome::Unchanged, still.join(", ")),
        Err(why) => Judged::unclear(why),
    };
    Judged {
        verdict: judged.verdict,
        may_come: hidden.is_some() && judged.why == hidden,
        why: judged.why,
        ..Judged::changed(changes)
    }
}

#[cfg(test)]
#[path = "also_tests.rs"]
mod tests;
