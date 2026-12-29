//! What Check change sends beside the write as it is written: fields that the
//! look shows and the write does not have, beside those of the same thing. Some
//! servers store whatever comes,
//! also a role. A field counts as set only where the look has the very value that
//! was sent in place of another one: some change it, some log what they were
//! sent, and a new thing can have the same value by default.

use std::{collections::BTreeMap, sync::LazyLock};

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
    /// None where the look has several of them, and nothing says which it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<Value>,
    /// Where it goes, if that is not beside all the rest: `user.role`.
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<String>,
}

/// An object in a body, as its text has it. A form has one for each name in
/// front of its brackets, and JSON Patch one for each object that it changes.
struct Object<'a> {
    text: &'a str,
    members: Vec<(String, &'a str)>,
    /// Where it stands, in the words of the body: `user.address`,
    /// `user[address]`, or `/user/address`.
    at: String,
    /// It is one of a list, or in one.
    is_listed: bool,
}

/// How a body says where a value goes.
#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Json,
    Form,
    /// A list of steps: `[{"op":"replace","path":"/name","value":"Ada"}]`.
    Patch,
}

impl Shape {
    fn of(write: &EditableRequest) -> Self {
        match is_form(write) {
            true => Self::Form,
            false if steps(&write.body).is_some() => Self::Patch,
            false => Self::Json,
        }
    }

    /// The place of a field in the object at `at`.
    fn place(self, at: &str, name: &str) -> String {
        match self {
            Self::Patch => format!("{at}/{}", name.replace('~', "~0").replace('/', "~1")),
            _ if at.is_empty() => name.to_string(),
            Self::Form => format!("{at}[{name}]"),
            Self::Json => format!("{at}.{name}"),
        }
    }
}

/// How a plain form writes what is more than one text, as far as its own names
/// show it. One server reads `tags[]`, another one `tags` twice, and each drops
/// what comes in the way of the other.
#[derive(Default)]
struct Names {
    /// `tags[]`
    has_lists: bool,
    /// `user[name]`
    has_keys: bool,
    /// `tags` twice, with another value each time.
    has_twice: bool,
}

impl Names {
    fn of(body: &str) -> Self {
        // A box that is ticked can come after what stands for one that is not.
        const FLAGS: [&str; 9] = ["", "0", "1", "true", "false", "on", "off", "yes", "no"];
        let mut names = Self::default();
        let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
        for (name, value) in url::form_urlencoded::parse(body.as_bytes()) {
            match name.strip_suffix(']').and_then(|it| it.rsplit_once('[')) {
                Some((_, "")) => names.has_lists = true,
                Some((_, key)) => names.has_keys |= !key.bytes().all(|it| it.is_ascii_digit()),
                None => _ = seen.entry(name.into()).or_default().insert(value.into()),
            }
        }
        names.has_twice = seen.values().any(|values| {
            let is_flag = |it: &String| FLAGS.contains(&&*it.to_ascii_lowercase());
            let texts = values.iter().filter(|it| !it.is_empty()).count();
            texts > 1 && !values.iter().all(is_flag)
        });
        names
    }

    /// The pairs of a value at its place. The error is what the form does not show.
    fn pairs(
        &self,
        place: &str,
        value: &Value,
        found: &mut Vec<(String, String)>,
    ) -> Result<(), &'static str> {
        match value {
            Value::Null => return Err("null"),
            Value::String(text) => found.push((place.to_string(), text.clone())),
            Value::Array(items) if items.is_empty() => return Err("an empty list"),
            Value::Array(items) if items.iter().any(|it| it.is_array() || it.is_object()) => {
                return Err("a list of lists or objects");
            }
            Value::Array(items) => {
                let place = self.of_a_list(place).ok_or("a list")?;
                for item in items {
                    self.pairs(&place, item, found)?;
                }
            }
            Value::Object(fields) if fields.is_empty() => return Err("an empty object"),
            Value::Object(_) if !self.has_keys => return Err("an object"),
            Value::Object(fields) => {
                for (key, value) in fields {
                    self.pairs(&format!("{place}[{key}]"), value, found)?;
                }
            }
            _ => found.push((place.to_string(), value.to_string())),
        }
        Ok(())
    }

    /// The name that each item of a list has.
    fn of_a_list(&self, place: &str) -> Option<String> {
        match (self.has_lists || self.has_keys, self.has_twice) {
            _ if place.ends_with("[]") => Some(place.to_string()),
            (true, false) => Some(format!("{place}[]")),
            (false, true) => Some(place.to_string()),
            _ => None,
        }
    }
}

/// The steps of JSON Patch: the object that each changes, the field, and the
/// value as it is typed.
pub(super) fn steps(body: &str) -> Option<Vec<(String, String, &str)>> {
    let body = body.trim();
    if !body.starts_with('[') || serde_json::from_str::<Value>(body).is_err() {
        return None;
    }
    let step = |(_, step)| {
        let own = members(step);
        let find = |name: &str| own.iter().find(|it| it.0 .0 == name).map(|it| it.1);
        let text = |name: &str| serde_json::from_str::<String>(find(name)?).ok();
        let (_, path) = (text("op")?, text("path")?);
        let (at, name) = path.rsplit_once('/')?;
        let name = name.replace("~1", "/").replace("~0", "~");
        Some((at.to_string(), name, find("value").unwrap_or_default()))
    };
    let steps: Option<Vec<_>> = members(body).into_iter().map(step).collect();
    steps.filter(|it| !it.is_empty())
}

/// `user[address][city]` is `city` in `user[address]`, and `user[tags][]` is
/// `tags` in `user`.
pub(super) fn in_form(name: &str) -> (&str, &str) {
    let (at, last) = match name.strip_suffix(']').and_then(|it| it.rsplit_once('[')) {
        Some((at, last)) if !at.is_empty() => (at, last),
        _ => return ("", name),
    };
    match last.bytes().all(|it| it.is_ascii_digit()) {
        true => in_form(at),
        false => (at, last),
    }
}

impl<'a> Object<'a> {
    fn has(&self, name: &str) -> bool {
        self.members.iter().any(|it| plain(&it.0) == plain(name))
    }

    fn id(&self) -> Option<&'a str> {
        let mut members = self.members.iter();
        members
            .find(|it| matches!(&*plain(&it.0), "id" | "uuid"))
            .map(|it| it.1)
    }

    /// Whether it only stands around others, as `{"user": {…}}` does.
    fn is_around(&self) -> bool {
        let mut members = self.members.iter();
        !self.members.is_empty() && members.all(|it| it.1.starts_with('{'))
    }

    /// The name that it has itself, not its place in a list.
    fn key(&self) -> Option<String> {
        let mut parts = self.at.rsplit(['.', '/', '[', ']']);
        let key = parts.find(|it| !it.bytes().all(|it| it.is_ascii_digit()));
        key.map(plain)
    }

    /// The objects of a JSON body, each before those in it. A request of GraphQL
    /// is no data, and what stands beside its variables is one of them.
    fn all(text: &'a str, at: &str, is_listed: bool, found: &mut Vec<Self>) {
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
        let within: Vec<_> = if is_graphql {
            let variables = own.iter().filter(|(name, _)| name == "variables");
            let each = variables.flat_map(|(_, value)| members(value));
            each.map(|((name, _), value)| (name, value)).collect()
        } else if is_list {
            let each = own.iter().enumerate();
            each.map(|(index, (_, value))| (format!("{at}[{index}]"), *value))
                .collect()
        } else {
            let each = own.iter();
            each.map(|(name, value)| (Shape::Json.place(at, name), *value))
                .collect()
        };
        if !is_list && !is_graphql {
            found.push(Self {
                text,
                members: own,
                at: at.to_string(),
                is_listed,
            });
        }
        for (at, value) in within {
            if value.starts_with(['{', '[']) {
                Self::all(value, &at, is_listed || is_list, found);
            }
        }
    }

    fn of_json(text: &'a str) -> Vec<Self> {
        let text = text.trim();
        let mut found = Vec::new();
        if text.starts_with(['{', '[']) && serde_json::from_str::<Value>(text).is_ok() {
            Self::all(text, "", false, &mut found);
        }
        found
    }

    fn of_write(write: &'a EditableRequest) -> Vec<Self> {
        if write.body_encoding != BodyEncoding::Utf8 {
            return Vec::new();
        }
        let values: Vec<(String, String, &str)> = match Shape::of(write) {
            Shape::Json => return Self::of_json(&write.body),
            Shape::Patch => steps(&write.body).unwrap_or_default(),
            Shape::Form => {
                let pairs = write.body.split('&').filter(|it| !it.is_empty());
                let pairs = pairs.map(|pair| {
                    let (_, value) = pair.split_once('=').unwrap_or((pair, ""));
                    let name = url::form_urlencoded::parse(pair.as_bytes()).next();
                    let name = name.map(|it| it.0).unwrap_or_default();
                    let (at, name) = in_form(&name);
                    (at.to_string(), name.to_string(), value)
                });
                pairs.collect()
            }
        };
        let mut found: Vec<Self> = Vec::new();
        for (at, name, value) in values {
            match found.iter_mut().find(|it| it.at == at) {
                Some(object) => object.members.push((name, value)),
                None => found.push(Self {
                    text: &write.body,
                    members: vec![(name, value)],
                    at,
                    is_listed: false,
                }),
            }
        }
        if found.is_empty() {
            found.push(Self {
                text: &write.body,
                members: Vec::new(),
                at: String::new(),
                is_listed: false,
            });
        }
        found
    }
}

/// An object of the write and the one of the look that has the same thing.
struct Pair<'a, 'b> {
    one: &'a Object<'a>,
    other: &'b Object<'b>,
    /// Others of its list that it can be as well.
    or: Vec<&'b Object<'b>>,
}

/// The objects that the write and the look both have, the thing itself first,
/// and by how many names they have in common. Of a list it is the one whose id, or
/// another value, the write has, or the one that the token of the sender names.
fn pairs<'a, 'b>(
    write: &'a EditableRequest,
    objects: &'a [Object<'a>],
    look: &'b [Object<'b>],
) -> Vec<Pair<'a, 'b>> {
    let of_body = objects.iter().flat_map(|it| &it.members);
    let sent = of_body.map(|(_, value)| unquoted(value));
    let sent = sent.chain(write.path.split(['/', '?', '&', '=']));
    let sent: HashSet<&str> = sent.filter(|value| !is_word(value)).collect();
    let senders = sign_ins::subjects_of(&write.headers);
    let mut found = Vec::new();
    for one in objects.iter().take(MOST_OBJECTS) {
        let names: HashSet<String> = one.members.iter().map(|it| plain(&it.0)).collect();
        let (mut most, mut best) = (None, Vec::new());
        for other in look {
            let shared = other.members.iter();
            let shared = shared.filter(|it| names.contains(&plain(&it.0))).count();
            // What the two have in common is then in the objects within.
            let shared = if other.is_around() { 0 } else { shared };
            let same = other.members.iter();
            let same = same.filter(|it| sent.contains(unquoted(it.1))).count();
            let is_it = other.id().is_some_and(|id| match one.id() {
                Some(own) => is_same(own, id),
                None => sent.contains(unquoted(id)),
            });
            let has_key = one.key().is_some() && one.key() == other.key();
            let is_named = |id| senders.iter().any(|it| unquoted(it) == unquoted(id));
            let is_own = other.id().is_some_and(is_named);
            let score = Some((shared, is_it, same, is_own, other.id().is_some()));
            if (shared > 0 || has_key) && score >= most {
                if score > most {
                    (most, best) = (score, Vec::new());
                }
                best.push(other);
            }
        }
        // What has an id is a thing, and an address in it is none.
        if let Some((&other, or)) = best.split_first() {
            let or = or.iter().filter(|_| other.is_listed).copied().collect();
            found.push(((other.id().is_some(), most), Pair { one, other, or }));
        }
    }
    found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    found.into_iter().map(|(_, pair)| pair).collect()
}

/// The object that a field goes into: the one whose counterpart in the look has
/// it, or else the first.
fn goes_to<'a>(
    shape: Shape,
    objects: &'a [Object<'a>],
    pairs: &[Pair<'a, '_>],
    name: &str,
) -> Option<&'a Object<'a>> {
    let has_it = pairs.iter().find(|it| it.other.has(name));
    if let Some(pair) = has_it.or(pairs.first()) {
        return Some(pair.one);
    }
    // What stands around the thing, or beside it in a form, is of no thing.
    let is_the_thing = |it: &&Object| match shape {
        Shape::Json => !it.is_around(),
        Shape::Form => !it.at.is_empty(),
        Shape::Patch => true,
    };
    objects.iter().find(is_the_thing).or(objects.first())
}

fn body_of(look: &TransactionRecord) -> Option<std::borrow::Cow<'_, str>> {
    text(look.response.as_ref()).filter(|it| it.len() <= LONGEST_LOOK)
}

/// What the look shows of the thing and the write does not have, those that
/// people look for first.
pub(super) fn fields(write: &EditableRequest, look: &TransactionRecord) -> Vec<Field> {
    let shown = body_of(look).unwrap_or_default();
    let (objects, shown) = (Object::of_write(write), Object::of_json(&shown));
    let shape = Shape::of(write);
    let mut seen = HashSet::new();
    let mut fields = Vec::new();
    for Pair { one, other, or } in pairs(write, &objects, &shown) {
        for (name, value) in &other.members {
            let is_offered = !one.has(name)
                && !is_secret(name, unquoted(value))
                && value.chars().count() <= LONGEST_VALUE
                && seen.insert(name.clone());
            if is_offered {
                let is_it = |it: &(String, &str)| plain(&it.0) != plain(name) || it.1 == *value;
                let is_told = or.iter().all(|it| it.members.iter().all(is_it));
                let value = is_told.then(|| serde_json::from_str(value).ok()).flatten();
                let at = Some(shape.place(&one.at, name)).filter(|it| it != name);
                fields.push(Field {
                    name: name.clone(),
                    value,
                    at,
                });
            }
        }
    }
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
/// too, and the rest of the body stays as it was typed. Says where each went.
pub(super) fn add(
    write: &mut EditableRequest,
    also: &Also,
    look: Option<&TransactionRecord>,
) -> Result<Also, String> {
    let mut places = Also::new();
    if also.is_empty() {
        return Ok(places);
    }
    let shown = look.and_then(body_of).unwrap_or_default();
    let shape = Shape::of(write);
    let (objects, shown) = (Object::of_write(write), Object::of_json(&shown));
    let pairs = pairs(write, &objects, &shown);
    let start = write.body.as_ptr() as usize;
    // By the place in the body.
    let mut added: BTreeMap<usize, String> = BTreeMap::new();
    for (typed, value) in also {
        let (group, name) = named_in(shape, typed);
        // A form can have the place in the name, and then it is the typed one.
        let object = match name == typed {
            true => goes_to(shape, &objects, &pairs, name),
            false => objects.iter().find(|it| it.at == group),
        };
        if object.is_some_and(|it| it.has(name)) {
            return Err(format!(
                "{typed} is in the request already. Change it there."
            ));
        }
        let object = object.or(objects.first()).ok_or(NO_PLACE)?;
        let mut place = match name == typed {
            true => shape.place(&object.at, name),
            false => typed.clone(),
        };
        let mut shown = pairs.iter().filter(|it| it.one.at == object.at);
        let mut stands = shown.clone().flat_map(|it| &it.other.members);
        let is_list = |it: &(String, &str)| plain(&it.0) == plain(name) && it.1.starts_with('[');
        let end = match object.members.last() {
            _ if shape == Shape::Form => write.body.len(),
            _ if shape == Shape::Patch => write
                .body
                .trim_end_matches([']', ' ', '\n', '\r', '\t'])
                .len(),
            Some((_, value)) => value.as_ptr() as usize + value.len() - start,
            None => object.text.as_ptr() as usize + 1 - start,
        };
        let new = match shape {
            Shape::Form => {
                let kept = |it: u8| it.is_ascii_alphanumeric() || b"-._~".contains(&it);
                let own = percent_encode(&place, kept);
                let names = Names::of(&format!("{}&{own}=", write.body));
                let is_one = !(value.is_array() || value.is_object());
                let value = match is_one && stands.any(is_list) {
                    true => Value::from(vec![value.clone()]),
                    false => value.clone(),
                };
                let mut found = Vec::new();
                names.pairs(&place, &value, &mut found).map_err(|what| {
                    format!("This form does not show how it writes {what}, so add {typed} to the request itself.")
                })?;
                if value.is_array() {
                    place.clone_from(&found[0].0);
                }
                let pairs = found.iter().map(|(name, value)| {
                    let [name, value] = [name, value].map(|it| percent_encode(it, kept));
                    format!("{name}={value}")
                });
                pairs.collect::<Vec<_>>().join("&")
            }
            Shape::Json => format!("{}:{value}", Value::from(name)),
            Shape::Patch => {
                let does = match shown.any(|it| it.other.has(name)) {
                    true => "replace",
                    false => "add",
                };
                let path = Value::from(&*place);
                format!(r#"{{"op":"{does}","path":{path},"value":{value}}}"#)
            }
        };
        let text = added.entry(end).or_default();
        if !(object.members.is_empty() && text.is_empty()) {
            text.push(if shape == Shape::Form { '&' } else { ',' });
        }
        *text += &new;
        places.insert(typed.clone(), place.into());
    }
    let mut body = write.body.clone();
    for (end, text) in added.into_iter().rev() {
        body.insert_str(end, &text);
    }
    write.body = body;
    write.normalize_content_length();
    Ok(places)
}

/// A field as it was typed: a form can have its place in the name.
fn named_in(shape: Shape, name: &str) -> (&str, &str) {
    match shape {
        Shape::Form => in_form(name),
        _ => ("", name),
    }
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
        let has_id = object.id().is_some_and(|it| unquoted(it) == id) && !id.is_empty();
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

/// Where the look has a field of the thing itself. A `requested.role` waits for
/// somebody to say yes, and a role anywhere else is of something else.
fn own_places(name: &str, objects: &[Object], pairs: &[Pair]) -> Vec<String> {
    let has = |it: &&Pair| {
        objects
            .iter()
            .any(|one| one.at == it.one.at && one.has(name))
    };
    let its = pairs.iter().filter(has);
    let (stood, others): (Vec<_>, Vec<_>) = its.partition(|it| it.other.has(name));
    let its = if stood.is_empty() { others } else { stood };
    let its = its.iter().map(|it| Shape::Json.place(&it.other.at, name));
    its.map(|it| without_places(&it)).collect()
}

fn is_inside(path: &str, own: &[String]) -> bool {
    let mut inside = own.iter().filter_map(|it| path.strip_prefix(&**it));
    inside.any(|it| it.is_empty() || it.starts_with('.'))
}

/// Whether a change puts this value in place of another one.
fn sets(change: &Seen, all: &[Seen], before: &Shown, sent: &Leaf, own: &[String]) -> bool {
    // Two things in one place of a list, where a new one came in.
    let parent = change.at.rsplit_once('.').map_or("", |(parent, _)| parent);
    let is_another = all.iter().any(|it| {
        let (of, name) = it.at.rsplit_once('.').unwrap_or(("", &it.at));
        of == parent && of.ends_with(']') && plain(name).ends_with("id")
    });
    let (place, value) = (without_places(&change.at), unquoted(&sent.1));
    let mut shown = shown_in(change, sent);
    shown.retain(|path| is_inside(path, own));
    shown.iter().any(|path| {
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
    let shape = Shape::of(write);
    let also = also.iter();
    let also = also.map(|(name, value)| (named_in(shape, name).1.to_string(), value.clone()));
    let also: &Also = &also.collect();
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
    let body = body_of(before).unwrap_or_default();
    let (objects, shown) = (Object::of_write(write), Object::of_json(&body));
    // With the fields that were added, a place where they wait can look more like
    // the thing than the thing itself.
    let mut typed = Object::of_write(write);
    for one in &mut typed {
        one.members.retain(|it| !also.contains_key(&it.0));
    }
    let (typed, full) = (pairs(write, &typed, &shown), pairs(write, &objects, &shown));
    let own = |name: &str| match own_places(name, &objects, &typed) {
        own if own.is_empty() => own_places(name, &objects, &full),
        own => own,
    };
    let sent: Vec<_> = sent
        .map(|(name, value, sent)| (name, value, sent, own(name)))
        .collect();
    let (had, has) = (Shown::of(before), Shown::of(after));
    type Sent<'a> = (&'a str, &'a Value, Vec<Leaf>, Vec<String>);
    let sets_one = |change: &Seen, (_, _, sent, own): &Sent| {
        let mut sent = sent.iter();
        sent.any(|it| sets(change, &changes, &had, it, own))
    };
    let is_set = |it: &Sent| {
        it.2.iter().all(|it| has.has(it)) && changes.iter().any(|change| sets_one(change, it))
    };
    let (set, left): (Vec<_>, Vec<_>) = sent.iter().partition(|it| is_set(it));
    if set.is_empty() && changes.is_empty() && doubt.is_none() {
        let sent: Vec<_> = sent.iter().flat_map(|it| it.2.clone()).collect();
        let told = answered(answer, has_others_token, &sent, before);
        if told.verdict != Outcome::Unchanged {
            return told;
        }
    }
    if !set.is_empty() {
        let is_set = |change: &Seen| set.iter().any(|it| sets_one(change, it));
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
    let why = |(name, value, sent, own): &Sent| {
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
            let places = |it: &Seen| -> Vec<bool> {
                let had = it.old.as_deref().is_some_and(|it| it != "null");
                let shown = sent.iter().flat_map(|leaf| shown_in(it, leaf));
                shown.map(|it| had && !is_inside(&it, own)).collect()
            };
            let places: Vec<bool> = changes.iter().flat_map(places).collect();
            match places.iter().all(|is_another| *is_another) {
                _ if places.is_empty() => OWN_DIFFER.to_string(),
                true => format!("Another place shows {name}{typed}"),
                false => format!("Only what is new shows {name}{typed}"),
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
    let told = left.into_iter().map(why);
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
