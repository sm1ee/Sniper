//! What a GraphQL request asks for: every operation of a site goes to one path,
//! and each has an access check of its own. Which requests are GraphQL is told
//! as in web/graphql-query.js, which shows the same operations.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};

use crate::model::{BodyEncoding, TransactionRecord};

pub(crate) const LONGEST_TEXT: usize = 1024 * 1024;
const LONGEST_NAME: usize = 80;
/// Letters of one operation in a script.
const LONGEST_IN_SCRIPT: usize = 32 * 1024;
/// Letters read of all scripts together, about: 8,000 places where an operation
/// or a fragment seems to begin.
pub(crate) const MOST_READ: usize = if cfg!(test) { 1 << 24 } else { 1 << 28 };
/// Operations of one batch that are kept by name.
const MOST_NAMES: usize = 50;
/// First fields that are kept of one request.
const MOST_FIELDS: usize = 200;

/// In the order of what each can do: of several, the last one counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Query,
    /// A hash stands for its text.
    Unknown,
    Subscription,
    Mutation,
}

impl Kind {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::Subscription => "subscription",
            Self::Mutation => "mutation",
            Self::Unknown => "",
        }
    }
}

/// Kept with a record: its text is on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operations {
    /// `query GetOrder`, each once.
    pub names: Vec<String>,
    /// The most that one of them does.
    pub does: Kind,
    /// What they ask for first, as `asked_for` says it. Empty for a hash, and in
    /// a row of an older version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
}

/// `query {orders}`, as an operation without a name is called: a field of the
/// schema and an operation can have one name.
pub(crate) fn asked_for(kind: Kind, field: &str) -> String {
    format!("{} {{{}}}", kind.word(), cut(field))
}

impl Operations {
    /// `query GetOrder +3`: the first of a batch, and how many others.
    pub fn title(&self) -> Option<String> {
        let first = self.names.first()?;
        Some(match self.names.len() {
            1 => first.clone(),
            many => format!("{first} +{}", many - 1),
        })
    }

    /// Whether the answer can have a schema. An older version did not keep what
    /// an operation asks for, but most tools give this one the same name.
    pub(crate) fn asks_for_the_schema(&self) -> bool {
        let mut all = self.names.iter().chain(&self.fields);
        all.any(|it| it.contains("__schema") || it.contains("ntrospection"))
    }

    fn of(asked: Vec<Asked>) -> Option<Self> {
        let does = asked.iter().map(|it| it.does).max()?;
        let (mut names, mut fields) = (Vec::new(), Vec::new());
        let add = |to: &mut Vec<String>, it: String, most: usize| {
            if !it.is_empty() && to.len() < most && !to.contains(&it) {
                to.push(it);
            }
        };
        for it in asked {
            add(&mut names, it.name, MOST_NAMES);
            for field in it.fields {
                add(&mut fields, field, MOST_FIELDS);
            }
        }
        Some(Self {
            names,
            does,
            fields,
        })
    }
}

/// For a record: what a later version wrote and this one does not know is no
/// reason to lose the row.
pub fn if_known<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Operations>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(from)?).ok())
}

/// The operations of a captured request. None for one that is no GraphQL, and
/// for one whose body did not fit in its record.
pub fn of_record(record: &TransactionRecord) -> Option<Operations> {
    let request = &record.request;
    let is_whole = request.body_encoding == BodyEncoding::Utf8 && !request.preview_truncated;
    of(&record.path, &request.body_preview).filter(|_| is_whole)
}

/// The operations of a request, by its URL and its body. Where both have one,
/// it depends on the server which of them runs, so both count.
pub fn of(path: &str, body: &str) -> Option<Operations> {
    let url = in_url(path)?;
    let in_url = url.name.as_deref();
    let mut asked = Vec::new();
    for asks in &in_body(body)? {
        // Some servers go by the name in the URL, and some by that in the body.
        let name = asks.name.as_deref();
        let agree = in_url.is_none() || name.is_none() || in_url == name;
        asked.push(asks.does(name.or(in_url).filter(|_| agree))?);
    }
    if url.text.is_some() || url.has_hash {
        // A body that is something else could still be what runs.
        if asked.is_empty() && !body.trim().is_empty() {
            return None;
        }
        asked.push(url.does(in_url)?);
    }
    Operations::of(asked)
}

/// What one text of a request comes to.
struct Asked {
    does: Kind,
    name: String,
    fields: Vec<String>,
}

/// One operation as a request asks for it.
#[derive(Default)]
struct Asks {
    text: Option<String>,
    name: Option<String>,
    has_hash: bool,
}

impl Asks {
    /// None when its text is no GraphQL: a search is often called "query" too.
    fn does(&self, name: Option<&str>) -> Option<Asked> {
        match &self.text {
            Some(text) => picked(text, name),
            None => Some(Asked {
                does: Kind::Unknown,
                name: name.map(cut).unwrap_or_default(),
                fields: Vec::new(),
            }),
        }
    }
}

/// An `operationName`, if it can be one.
pub(crate) fn name_of(name: &str) -> Option<String> {
    let letters = |letter: char| letter == '_' || letter.is_ascii_alphanumeric();
    (is_name(name) && name.chars().all(letters)).then(|| name.to_string())
}

/// Empty for a body that has none, and None for one that also has something
/// else, which nothing is known of.
fn in_body(body: &str) -> Option<Vec<Asks>> {
    let may_have = body.contains("\"query\"") || body.contains("\"persistedQuery\"");
    if !may_have || body.len() > LONGEST_TEXT {
        return Some(Vec::new());
    }
    let Ok(body) = serde_json::from_str::<Value>(body) else {
        return Some(Vec::new());
    };
    let objects = match &body {
        Value::Array(objects) => objects.iter().collect(),
        object => vec![object],
    };
    let asks = |object: &Value| {
        let asks = Asks {
            text: object["query"].as_str().map(str::to_string),
            name: object["operationName"].as_str().and_then(name_of),
            has_hash: has_hash(&object["extensions"]),
        };
        (asks.text.is_some() || asks.has_hash).then_some(asks)
    };
    objects.into_iter().map(asks).collect()
}

/// None when it has two texts: which of them runs depends on the server.
fn in_url(path: &str) -> Option<Asks> {
    let mut asks = Asks::default();
    let query = path.split_once('?').map_or("", |(_, query)| query);
    let query = query.split('#').next().unwrap_or("");
    if query.len() > LONGEST_TEXT {
        return None;
    }
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match &*name {
            "query" if asks.text.is_some() => return None,
            "query" => asks.text = Some(value.into_owned()),
            "operationName" => asks.name = name_of(&value),
            "extensions" => {
                asks.has_hash = serde_json::from_str(&value).is_ok_and(|it| has_hash(&it));
            }
            _ => {}
        }
    }
    Some(asks)
}

/// Apollo's persisted queries: a hash that the server has the text of.
fn has_hash(extensions: &Value) -> bool {
    extensions["persistedQuery"].is_object()
}

/// What a text does under a name, and that name. Without one that is in it, a
/// server refuses the text or picks for itself, so it does the most it can.
fn picked(text: &str, name: Option<&str>) -> Option<Asked> {
    let parts = parts(text)?;
    let mut operations = parts.iter().filter(|part| part.kind.is_some());
    let named = operations.clone().find(|part| Some(part.name) == name);
    let strongest = operations.clone().map(|part| part.kind).max()?;
    let first = operations.next()?;
    let (part, kind) = match named {
        Some(part) => (part, part.kind?),
        None => {
            let does = |part: &&Part| part.kind == strongest;
            let part = parts.iter().find(does).unwrap_or(first);
            (part, strongest?)
        }
    };
    let own = match (part.name, name) {
        ("", Some(name)) => cut(name),
        ("", None) => cut(&format!("{{{}}}", part.fields.join(", "))),
        (own, _) => cut(own),
    };
    Some(Asked {
        does: kind,
        name: format!("{} {own}", kind.word()),
        fields: first_fields(&parts, named),
    })
}

/// What the operation that runs asks for first, or each of them where nothing
/// says which one runs. Relay has these fields in fragments.
fn first_fields(parts: &[Part], runs: Option<&Part>) -> Vec<String> {
    let fragments = parts.iter().filter(|it| it.kind.is_none());
    let fragments: HashMap<_, _> = fragments.map(|it| (it.name, it)).collect();
    // Thousands of operations can have the same long fragment.
    let (mut found, mut left) = (Vec::new(), 50 * MOST_FIELDS);
    for operation in parts {
        let Some(kind) = operation.kind else { continue };
        if runs.is_some_and(|it| !std::ptr::eq(it, operation)) {
            continue;
        }
        let (mut from, mut at) = (vec![operation], 0);
        while let Some(&part) = from.get(at) {
            at += 1;
            for field in &part.fields {
                left -= 1;
                if left == 0 || found.len() == MOST_FIELDS {
                    return found;
                }
                let field = asked_for(kind, field);
                if !found.contains(&field) {
                    found.push(field);
                }
            }
            for spread in &part.spreads {
                left -= 1;
                if left == 0 {
                    return found;
                }
                let Some(fragment) = fragments.get(spread) else {
                    continue;
                };
                if !from.iter().any(|it| std::ptr::eq(*it, *fragment)) {
                    from.push(fragment);
                }
            }
        }
    }
    found
}

pub(crate) fn cut(name: &str) -> String {
    match name.char_indices().nth(LONGEST_NAME) {
        Some((end, _)) => format!("{}…", &name[..end]),
        None => name.to_string(),
    }
}

/// An operation or a fragment of a text.
#[derive(Debug, PartialEq)]
struct Part<'a> {
    /// None for a fragment.
    kind: Option<Kind>,
    /// Empty where it has none.
    name: &'a str,
    text: &'a str,
    /// Each with the value that it has where a request gives it none.
    variables: Vec<(&'a str, &'a str)>,
    /// What it asks for first, by the names of the schema.
    fields: Vec<&'a str>,
    /// The fragments that it uses.
    uses: Vec<&'a str>,
    /// Those of them that stand beside `fields`.
    spreads: Vec<&'a str>,
    /// The variables that it gives to an argument or to a field of an input, each with
    /// the name of that.
    gives: Vec<(&'a str, &'a str)>,
}

/// The variables of a text, each with the name that it is given to: `p` and `password` for
/// `login(password: $p)`. Nothing for a text that is no GraphQL.
pub(crate) fn given(text: &str) -> Vec<(&str, &str)> {
    let parts = parts(text).unwrap_or_default();
    parts.into_iter().flat_map(|it| it.gives).collect()
}

/// How many operations a text has, and none where it is no GraphQL. Of several, a name beside
/// the text says which one runs.
pub(crate) fn operations(text: &str) -> usize {
    let parts = parts(text).unwrap_or_default();
    parts.iter().filter(|it| it.kind.is_some()).count()
}

/// The variables that a text has a value for itself, each with that as it is written: `p`
/// and `"…"` for `mutation($p: String = "…")`.
pub(crate) fn defaults(text: &str) -> Vec<(&str, &str)> {
    let parts = parts(text).unwrap_or_default();
    let all = parts.into_iter().flat_map(|it| it.variables);
    all.filter(|(_, it)| !it.is_empty()).collect()
}

/// The operations and the fragments of a text, or None for one that is no
/// GraphQL. What stands in a string or in a comment is no part of it.
fn parts(text: &str) -> Option<Vec<Part<'_>>> {
    let mut tokens = Tokens { text, at: 0 };
    let mut parts = Vec::new();
    loop {
        // It ends here, or with something that is no GraphQL.
        let from = tokens.after_blanks();
        if from == text.len() {
            break;
        }
        parts.push(part(&mut tokens)?);
    }
    (!parts.is_empty()).then_some(parts)
}

/// The next part of a text, whatever comes behind it.
fn part<'a>(tokens: &mut Tokens<'a>) -> Option<Part<'a>> {
    let from = tokens.after_blanks();
    let mut found = Part {
        kind: Some(Kind::Query),
        name: "",
        text: "",
        variables: Vec::new(),
        fields: Vec::new(),
        uses: Vec::new(),
        spreads: Vec::new(),
        gives: Vec::new(),
    };
    let mut token = tokens.next()?;
    if token != "{" {
        found.kind = match token {
            "query" => Some(Kind::Query),
            "mutation" => Some(Kind::Mutation),
            "subscription" => Some(Kind::Subscription),
            "fragment" => None,
            _ => return None,
        };
        token = tokens.next()?;
        if is_name(token) {
            found.name = token;
            token = tokens.next()?;
        }
        // The type of a fragment, or the variables, and then the directives.
        if found.kind.is_none() {
            let of_a_type = token == "on" && is_name(tokens.next()?);
            token = tokens.next().filter(|_| of_a_type)?;
        } else if token == "(" {
            found.variables = arguments(tokens)?;
            token = tokens.next().filter(|_| !found.variables.is_empty())?;
        }
        while token == "@" && is_name(tokens.next()?) {
            token = tokens.next()?;
            if token == "(" {
                arguments(tokens)?;
                token = tokens.next()?;
            }
        }
        if token != "{" {
            return None;
        }
    }
    let (mut depth, mut before, mut spreads, mut to) = (1usize, "{", false, "");
    let mut outer = Vec::new();
    while depth > 0 {
        let token = tokens.next()?;
        // In a list, `to` is the name of all of it, also behind an object in it.
        match token.strip_prefix('$') {
            Some(variable) => found.gives.push((variable, to)),
            None if token == ":" => to = before,
            None => {}
        }
        match token {
            "(" | "[" | "{" => {
                outer.push(to);
                depth += 1;
            }
            ")" | "]" | "}" => {
                to = outer.pop().unwrap_or_default();
                depth -= 1;
            }
            // The name before it was the one that the answer has it under.
            ":" if depth == 1 => {
                found.fields.pop();
            }
            name if is_name(name) => {
                match (before, spreads) {
                    ("...", _) if name != "on" => {
                        found.uses.push(name);
                        found.spreads.extend((depth == 1).then_some(name));
                    }
                    ("...", _) | ("on", true) | ("@", _) => {}
                    _ if depth == 1 => found.fields.push(name),
                    _ => {}
                }
                spreads = before == "...";
            }
            _ => {}
        }
        before = token;
    }
    found.text = &tokens.text[from..tokens.at];
    Some(found)
}

/// Reads what stands in parentheses that are open: the variables in it, each with the
/// text or the number that it is without another.
fn arguments<'a>(tokens: &mut Tokens<'a>) -> Option<Vec<(&'a str, &'a str)>> {
    let (mut depth, mut before, mut variables) = (1usize, "", Vec::new());
    while depth > 0 {
        let token = tokens.next()?;
        match token {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth -= 1,
            ":" if depth == 1 => variables.extend(before.strip_prefix('$').map(|it| (it, ""))),
            _ if depth == 1 && before == "=" => {
                variables.last_mut().into_iter().for_each(|it| it.1 = token);
            }
            _ => {}
        }
        before = token;
    }
    Some(variables)
}

fn is_name(token: &str) -> bool {
    token.starts_with(|letter: char| letter == '_' || letter.is_ascii_alphabetic())
}

struct Tokens<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Tokens<'a> {
    /// Where the next token begins: commas and comments are blanks.
    fn after_blanks(&mut self) -> usize {
        loop {
            let rest = &self.text[self.at..];
            let blank = |letter: char| letter.is_whitespace() || ",\u{feff}".contains(letter);
            let rest = rest.trim_start_matches(blank);
            self.at = self.text.len() - rest.len();
            if !rest.starts_with('#') {
                return self.at;
            }
            self.at += rest.find(['\n', '\r']).unwrap_or(rest.len());
        }
    }

    /// A name with its `$`, a string, `...` or a single letter.
    fn next(&mut self) -> Option<&'a str> {
        let from = self.after_blanks();
        let rest = &self.text[from..];
        let named = |rest: &str| {
            let ends = |letter: char| letter != '_' && !letter.is_ascii_alphanumeric();
            rest.find(ends).unwrap_or(rest.len())
        };
        let length = match rest.chars().next()? {
            '"' => string(rest)?,
            '.' if rest.starts_with("...") => 3,
            // `${FIELDS}` of a template in a script: a part of it is elsewhere.
            '$' if named(&rest[1..]) == 0 => return None,
            '$' => 1 + named(&rest[1..]),
            letter => named(rest).max(letter.len_utf8()),
        };
        self.at = from + length;
        Some(&rest[..length])
    }
}

/// How long the string is that a text begins with.
fn string(text: &str) -> Option<usize> {
    let (quote, escape) = match text.starts_with("\"\"\"") {
        true => ("\"\"\"", "\\\"\"\""),
        false => ("\"", "\\"),
    };
    let mut at = quote.len();
    loop {
        let rest = text.get(at..)?;
        if rest.starts_with(escape) {
            // One letter comes after a backslash, of any length.
            let skipped = rest[escape.len()..].chars().next();
            let is_block = quote.len() > 1;
            at += escape.len() + skipped.filter(|_| !is_block).map_or(0, char::len_utf8);
        } else if rest.starts_with(quote) {
            return Some(at + quote.len());
        } else {
            at += rest.chars().next()?.len_utf8();
        }
    }
}

/// The operations with a name, and the fragments, that a script has the text
/// of, in a template or in a string. Each place where one seems to begin is
/// read to its end, though the text of one can have the next ones in it. So
/// `left` says how much may still be read, and nothing when it was not enough.
pub fn in_script(script: &str, left: &mut usize) -> Vec<Written> {
    static BEGINS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\b(?:query|mutation|subscription|fragment)(?:\s|\\[nrt])+[_A-Za-z]\w*(?:\s|\\[nrt])*(?:[({@]|on\b)",
        )
        .expect("a valid pattern")
    });
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for begins in BEGINS.find_iter(script) {
        // "No query for {term}" is a sentence: a text begins its string or its
        // line, or stands behind another one.
        let before = script[..begins.start()].trim_end_matches([' ', '\t']);
        let behind = ["\n", "\\n", "\\r", "\\t", "`", "\"", "'", "}"];
        if !before.is_empty() && !behind.iter().any(|it| before.ends_with(it)) {
            continue;
        }
        *left = left.saturating_sub(LONGEST_IN_SCRIPT);
        if *left == 0 {
            break;
        }
        let rest = &script[begins.start()..];
        let end = rest.char_indices().nth(LONGEST_IN_SCRIPT);
        let text = unescaped(end.map_or(rest, |(end, _)| &rest[..end]));
        let Some(part) = part(&mut Tokens { text: &text, at: 0 }) else {
            continue;
        };
        if seen.insert((part.kind, part.name.to_string())) {
            // A name of one letter takes the room of many when it is kept.
            let names = part.variables.len() + part.uses.len();
            *left = left.saturating_sub(part.text.len() + 64 * names);
            let own = |name: &str| name.to_string();
            found.push(Written {
                kind: part.kind,
                name: part.name.to_string(),
                text: part.text.to_string(),
                variables: part.variables.iter().map(|it| own(it.0)).collect(),
                uses: part.uses.into_iter().map(own).collect(),
            });
        }
    }
    found
}

/// A part of a script's GraphQL.
#[derive(Clone, Debug, PartialEq)]
pub struct Written {
    /// None for a fragment.
    pub kind: Option<Kind>,
    pub name: String,
    pub text: String,
    pub variables: Vec<String>,
    /// The fragments that it uses.
    pub uses: Vec<String>,
}

/// The operations of scripts that no request asked for: the name of each, the
/// body that asks for it, and where it was written. The body has the fragments
/// that it uses, and no value for a variable. Each is made when its turn comes,
/// as a script can have ten thousand operations with the same long fragments,
/// and there is none for one whose text would be longer than `LONGEST_TEXT`.
pub fn not_called<S>(
    written: Vec<(Written, S)>,
    called: &HashSet<String>,
) -> impl Iterator<Item = (String, Option<String>, S)> {
    let mut fragments: HashMap<String, Written> = HashMap::new();
    let mut operations = Vec::new();
    for (it, from) in written {
        match it.kind {
            Some(kind) => operations.push((format!("{} {}", kind.word(), cut(&it.name)), it, from)),
            None => {
                fragments.entry(it.name.clone()).or_insert(it);
            }
        }
    }
    let mut seen = HashSet::new();
    operations.retain(|(name, ..)| !called.contains(name) && seen.insert(name.clone()));
    let with_body = move |(name, it, from): (String, Written, S)| {
        let mut text = it.text;
        let mut uses: Vec<&String> = it.uses.iter().collect();
        let (mut has, mut at) = (HashSet::new(), 0);
        while let Some(&used) = uses.get(at) {
            at += 1;
            if let Some(fragment) = fragments.get(used).filter(|_| has.insert(used)) {
                if text.len() + fragment.text.len() > LONGEST_TEXT {
                    return (name, None, from);
                }
                text.extend(["\n", &fragment.text]);
                uses.extend(&fragment.uses);
            }
        }
        let variables = it.variables.into_iter().map(|name| (name, Value::Null));
        let variables = Value::Object(variables.collect());
        let body = json!({ "operationName": it.name, "query": text, "variables": variables });
        (name, Some(body.to_string()), from)
    };
    operations.into_iter().map(with_body)
}

/// The text of a JavaScript string whose quotes are gone.
fn unescaped(text: &str) -> Cow<'_, str> {
    if !text.contains('\\') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut letters = text.chars();
    while let Some(letter) = letters.next() {
        if letter != '\\' {
            out.push(letter);
            continue;
        }
        match letters.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            // A line that goes on.
            Some('\n') | None => {}
            Some(other) => out.push(other),
        }
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn posted(body: Value) -> Option<(String, Kind)> {
        of("/graphql", &body.to_string()).map(|it| (it.title().unwrap_or_default(), it.does))
    }

    fn asked(query: &str) -> Option<(String, Kind)> {
        posted(json!({ "query": query }))
    }

    #[test]
    fn an_operation_is_named_by_what_would_run() {
        use Kind::*;
        for (query, name, does) in [
            (
                "query GetOrder($id: ID!) { order(id: $id) { id } }",
                "query GetOrder",
                Query,
            ),
            (
                "{ order(id: 1) { id } me { name } }",
                "query {order, me}",
                Query,
            ),
            (
                "query { mine: orders @include(if: true) { id } }",
                "query {orders}",
                Query,
            ),
            ("mutation Pay { pay }", "mutation Pay", Mutation),
            ("mutation { pay }", "mutation {pay}", Mutation),
            ("subscription S { news }", "subscription S", Subscription),
            // Commas, comments and a byte order mark are blanks.
            (
                "\u{feff},, # mutation X { x }\nquery Get { a }",
                "query Get",
                Query,
            ),
            (
                "# query Get { a }\n mutation Pay { pay }",
                "mutation Pay",
                Mutation,
            ),
            // A word in a string, a name or a comment says nothing.
            (
                "query Find { find(text: \"} mutation X { x }\") { id } }",
                "query Find",
                Query,
            ),
            (
                "query Find { find(text: \"\"\"\\\"\"\" } mutation { x \"\"\") }",
                "query Find",
                Query,
            ),
            ("query Find { mutation query }", "query Find", Query),
            ("query Find { a } # mutation X { x }", "query Find", Query),
            // The fragment first, and a default that has braces.
            (
                "fragment F on Order { id }\nquery Get($a: In = {b: [1]}) @live { ...F }",
                "query Get",
                Query,
            ),
            // Nothing picks one of the two.
            (
                "query Get { a } mutation Pay { pay }",
                "mutation Pay",
                Mutation,
            ),
            ("query Get { a } query All { b }", "query Get", Query),
        ] {
            assert_eq!(asked(query), Some((name.to_string(), does)), "{query}");
        }
        let two = "query Get { a } mutation Pay { pay }";
        let named = |name: Value| posted(json!({ "query": two, "operationName": name }));
        assert_eq!(named(json!("Get")), Some(("query Get".to_string(), Query)));
        assert_eq!(named(json!("Pay")).unwrap().1, Mutation);
        for other in [json!("Other"), json!(null), json!("")] {
            assert_eq!(named(other).unwrap().1, Mutation);
        }
        let unnamed = json!({ "query": "{ order }", "operationName": "GetOrder" });
        assert_eq!(posted(unnamed).unwrap().0, "query GetOrder");
        // It is shown in lines of text, and a name has no line break.
        let strange = json!({ "query": "{ order }", "operationName": "A\nB" });
        assert_eq!(posted(strange).unwrap().0, "query {order}");
    }

    // Not called goes by these: an app calls its operations as it likes.
    #[test]
    fn a_request_is_kept_with_what_it_asks_for_first() {
        let fields = |body: Value| of("/graphql", &body.to_string()).unwrap().fields;
        for (query, expected) in [
            (
                "query Get($id: ID!) { mine: order(id: $id) { me } user @live { id } }",
                "query {order} query {user}",
            ),
            ("mutation Pay { pay(id: 1) { order } }", "mutation {pay}"),
            (
                "query App { ...A } fragment A on Query { me ...B order { ...C } } \
                 fragment B on Query { news ...A } fragment C on Order { id }",
                "query {me} query {order} query {news}",
            ),
            // Nothing says which one of them runs.
            ("query A { a } mutation B { b }", "query {a} mutation {b}"),
        ] {
            assert_eq!(fields(json!({ "query": query })).join(" "), expected);
        }
        let two = json!({ "query": "query A { a } mutation B { b }", "operationName": "A" });
        assert_eq!(fields(two.clone()), ["query {a}"]);
        let batch = json!([two, { "query": "{ a c }" }]);
        assert_eq!(fields(batch), ["query {a}", "query {c}"]);
        let hash = json!({ "extensions": { "persistedQuery": { "sha256Hash": "9f86d0818" } } });
        assert!(fields(hash).is_empty());
        let many: String = (0..5_000).map(|at| format!("...F{at} a{at} ")).collect();
        let fragment = |at| format!("fragment F{at} on Query {{ ...F{} b{at} }} ", at + 1);
        let fragments: String = (0..5_000).map(fragment).collect();
        let query = format!("{{ {many} }} {fragments}");
        assert_eq!(fields(json!({ "query": query })).len(), MOST_FIELDS);
        let same =
            "query { ...F } ".repeat(20_000) + "fragment F on Query { " + &"a ".repeat(300_000);
        assert_eq!(fields(json!({ "query": same + "}" })), ["query {a}"]);
    }

    #[test]
    fn what_is_no_graphql_has_no_name() {
        for query in [
            "tent",
            "query",
            "query for a tent",
            "mutation",
            "{",
            "{ order",
            "{ order } and more",
            "queryset { a }",
            "query for a (tent) { a }",
            "query A() { a }",
            "fragment F { a }",
            "fragment F on Order { id }",
            "type Order { id: ID }",
            "",
        ] {
            assert_eq!(asked(query), None, "{query}");
        }
        let query = json!({ "query": "{ a }" });
        for body in [
            json!({ "query": 7 }),
            json!({ "filter": query }),
            json!({ "documentId": "9f86d0818", "variables": {} }),
            json!([]),
            json!([query, { "name": "tent" }]),
            json!([query, { "query": "tent" }]),
        ] {
            assert_eq!(posted(body.clone()), None, "{body}");
        }
        let cut = r#"{"query":"{ a }","variables":{"a":"#;
        assert_eq!(of("/graphql", cut), None);
        assert_eq!(of("/search?query=tent", ""), None);
        assert_eq!(of("/graphql?query={a}&query=mutation{b}", ""), None);
        assert_eq!(of("/graphql?query={a}", "query=mutation{b}"), None);
    }

    #[test]
    fn a_batch_is_as_much_as_the_most_of_it() {
        let get = |name: &str| json!({ "query": format!("query {name} {{ a }}") });
        let pay = json!({ "query": "mutation Pay { pay }" });
        let hash = json!({ "extensions": { "persistedQuery": { "sha256Hash": "9f86d0818" } } });
        let four = json!([get("A"), get("B"), get("C"), get("D")]);
        assert_eq!(posted(four), Some(("query A +3".to_string(), Kind::Query)));
        // The same ten times is one operation.
        let same = json!([get("A"), get("A")]);
        assert_eq!(posted(same), Some(("query A".to_string(), Kind::Query)));
        let paid = posted(json!([get("A"), pay, hash]));
        assert_eq!(paid, Some(("query A +1".to_string(), Kind::Mutation)));
        assert_eq!(posted(json!([get("A"), hash])).unwrap().1, Kind::Unknown);
    }

    #[test]
    fn a_hash_alone_says_only_the_name() {
        let hash = json!({ "persistedQuery": { "version": 1, "sha256Hash": "9f86d0818" } });
        let alone = json!({ "operationName": "GetOrder", "extensions": hash });
        assert_eq!(posted(alone), Some(("GetOrder".to_string(), Kind::Unknown)));
        let nameless = of("/graphql", &json!({ "extensions": hash }).to_string()).unwrap();
        assert_eq!((nameless.title(), nameless.does), (None, Kind::Unknown));
        let with_text = json!({ "query": "query Get { a }", "extensions": hash });
        assert_eq!(posted(with_text).unwrap().1, Kind::Query);
        let encoded: String =
            url::form_urlencoded::byte_serialize(hash.to_string().as_bytes()).collect();
        let by_get = of(
            &format!("/graphql?operationName=Get&extensions={encoded}"),
            "",
        );
        assert_eq!(by_get.unwrap().does, Kind::Unknown);
    }

    #[test]
    fn a_url_and_a_body_both_count() {
        let does = |path: &str, body: Value| of(path, &body.to_string()).map(|it| it.does);
        let get = json!({ "query": "query Get { a }" });
        assert_eq!(does("/graphql?query={b}", get.clone()), Some(Kind::Query));
        let by_url = "/graphql?query=mutation+Pay+{pay}";
        assert_eq!(of(by_url, "").unwrap().does, Kind::Mutation);
        assert_eq!(does(by_url, get), Some(Kind::Mutation));
        let two = "query Get { a } mutation Pay { pay }";
        let body = json!({ "query": two, "operationName": "Get" });
        assert_eq!(does("/graphql", body.clone()), Some(Kind::Query));
        assert_eq!(
            does("/graphql?operationName=Pay", body),
            Some(Kind::Mutation)
        );
    }

    #[test]
    fn a_script_has_the_text_of_its_operations() {
        let script = r#"
            const A = gql`
              mutation ImpersonateUser($id: ID!, $why: String = "a } b") {
                impersonate(id: $id) { ...Person token }
              }
              ${PERSON}
            `;
            const B = "query GetOrder($id: ID!) {\n  order(id: $id, of: \"ada\") { id }\n}\n";
            const P = gql`fragment Person on User { id ...Name }`;
            const C = gql`query Half { a ${FIELDS} }`;
            // The mutation testing (of a server) and a query for {more}.
            const none = "No query for {term}", why = "mutation testing (a server) {x}";
            function query(name) { return mutation }
        "#;
        let found = in_script(script, &mut { MOST_READ });
        let names: Vec<_> = found.iter().map(|it| (it.kind, &*it.name)).collect();
        let expected = [
            (Some(Kind::Mutation), "ImpersonateUser"),
            (Some(Kind::Query), "GetOrder"),
            (None, "Person"),
        ];
        assert_eq!(names, expected);
        assert_eq!(found[0].variables, ["id", "why"]);
        assert_eq!(found[0].uses, ["Person"]);
        assert!(
            found[0].text.starts_with("mutation ImpersonateUser(") && found[0].text.ends_with('}')
        );
        let order = "query GetOrder($id: ID!) {\n  order(id: $id, of: \"ada\") { id }\n}";
        assert_eq!(found[1].text, order);
        assert_eq!(found[2].uses, ["Name"]);
    }

    #[test]
    fn an_operation_that_nobody_called_comes_with_its_fragments() {
        let script = "`mutation Act($id: ID!, $as: ID) { act(id: $id) { ...Person ...Person } }`,
            `query Get { a }`, `fragment Person on User { id ...Name }`,
            `fragment Name on User { name ...Person }`, `fragment Other on User { id }`";
        let written = || {
            in_script(script, &mut { MOST_READ })
                .into_iter()
                .map(|it| (it, 7))
                .collect()
        };
        let called = HashSet::from(["query Get".to_string()]);
        let left: Vec<_> = not_called(written(), &called).collect();
        let [(name, Some(body), 7)] = &left[..] else {
            panic!("{left:?}");
        };
        assert_eq!(name, "mutation Act");
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["operationName"], "Act");
        assert_eq!(body["variables"], json!({ "id": null, "as": null }));
        let text = body["query"].as_str().unwrap();
        let has = |part: &str| text.matches(part).count();
        assert_eq!(
            (has("fragment Person"), has("fragment Name"), has("Other")),
            (1, 1, 0)
        );
        assert_eq!(
            asked(text),
            Some(("mutation Act".to_string(), Kind::Mutation))
        );
        assert_eq!(not_called(written(), &HashSet::new()).count(), 2);
    }

    #[test]
    fn a_row_with_an_unknown_kind_loads() {
        #[derive(Deserialize)]
        struct Row {
            #[serde(default, deserialize_with = "if_known")]
            graphql: Option<Operations>,
        }
        let read = |row: Value| serde_json::from_value::<Row>(row).unwrap().graphql;
        assert_eq!(read(json!({})), None);
        assert_eq!(
            read(json!({ "graphql": { "names": [], "does": "stream" } })),
            None
        );
        let known = json!({ "graphql": { "names": ["query A"], "does": "query" } });
        assert_eq!(read(known).unwrap().title().unwrap(), "query A");
    }

    // Any number of places where one seems to begin can lie in the same text.
    #[test]
    fn a_script_is_read_up_to_a_limit() {
        let nested: String = (0..2_000).map(|at| format!("query A{at}{{\n")).collect();
        for (why, script) in [
            ("one in the other", nested + "a" + &"}".repeat(2_000)),
            ("none that ends", "query A{\n".repeat(200_000)),
        ] {
            let (send, came) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut left = MOST_READ;
                let found = in_script(&script, &mut left);
                let size: usize = found.iter().map(|it| it.text.len()).sum();
                let _ = send.send((size, left));
            });
            let wait = std::time::Duration::from_secs(30);
            let (size, left) = came.recv_timeout(wait).expect("it takes too long");
            assert!(size <= MOST_READ && left == 0, "{why}: {size}");
        }
    }
}
