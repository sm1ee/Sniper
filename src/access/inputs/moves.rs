//! What of a page that changes by itself can be compared: all but what differs
//! between equal requests. In JSON these are the members with another value, in any
//! other text the pieces that Guess parameters tells by `Still`, and in the address
//! that an answer leads to the values of its query. In doubt it is nothing at all.

use std::{
    collections::{BTreeSet, HashMap},
    sync::Mutex,
};

use super::*;
use crate::{
    access::params::{cut, flat, Still},
    response_changes::Comparison,
};

/// What an answer has, by true, and what it lacks.
type News = HashSet<(bool, String)>;

pub(super) struct Moves {
    /// The answers to the request as it is.
    answers: Vec<Answer>,
    /// The names in the address it leads to that have another value each time, and the
    /// parts of that address that have another number or ID, by `flat`: `/orders/#`.
    led: HashSet<String>,
    /// The members of JSON that have one. None for any other text.
    members: Option<HashSet<String>>,
    /// What holds still in a text without what was sent, by the pattern for that.
    kept: Mutex<Option<(String, Arc<Kept>)>>,
}

impl Moves {
    pub(super) fn of(answers: &[Answer]) -> Option<Self> {
        let (last, first) = answers.split_last()?;
        // The last one shows whether the others had all that changes.
        let before = Self::learn(first)?;
        let like = before.are_alike(&first[0], last, &NOTHING, &Default::default());
        Self::learn(answers).filter(|_| like == Some(true))
    }

    pub(super) fn learn(answers: &[Answer]) -> Option<Self> {
        let base = answers.first()?;
        let (mut led, mut members) = (HashSet::new(), HashSet::new());
        let is_json = answers.iter().all(is_json);
        for answer in answers {
            let (was, is) = (leads_to(base, &NOTHING), leads_to(answer, &NOTHING));
            if was.len() != is.len() {
                return None;
            }
            for ((name, was), (its, is)) in was.into_iter().zip(is) {
                match (name == its, was == is) {
                    (true, true) => {}
                    (true, false) if !name.is_empty() => _ = led.insert(name),
                    // Each request makes something, and this is where it stands.
                    (true, false) if flat(&was) == flat(&is) => _ = led.insert(flat(&was)),
                    // `#comment-3`
                    (false, true) if flat(&name) == flat(&its) => _ = led.insert(flat(&name)),
                    _ => return None,
                }
            }
            if !is_json {
                continue;
            }
            let found = compare((&**base).into(), (&**answer).into());
            if found.stopped.is_some() {
                return None;
            }
            for it in in_body(&found).filter(|it| !it.noise && !is_time_spent(&it.at)) {
                if !is_of_its_kind(it) {
                    return None;
                }
                members.insert(it.at.clone());
            }
        }
        let moves = Self {
            answers: answers.to_vec(),
            led,
            members: is_json.then_some(members),
            kept: Mutex::default(),
        };
        (is_json || moves.kept(&NOTHING).is_some()).then_some(moves)
    }

    /// Whether two answers are the same but for what changes by itself, and for what
    /// was sent. None when nobody can tell.
    pub(super) fn are_alike(
        &self,
        one: &TransactionRecord,
        other: &TransactionRecord,
        echo: &Regex,
        lengths: &[Vec<usize>; 2],
    ) -> Option<bool> {
        if one.status != other.status || !self.lead_alike(one, other, echo) {
            return Some(false);
        }
        let is_cut = |it: &&TransactionRecord| {
            let response = it.response.as_ref();
            response.is_some_and(|it| it.preview_truncated)
        };
        if [one, other].iter().any(is_cut) {
            return None;
        }
        let Some(members) = &self.members else {
            let (kept, [was, is]) = (self.kept(echo)?, lengths);
            let is_like = |was: &[usize], is: &[usize]| {
                kept.news(one, echo, was) == kept.news(other, echo, is)
            };
            return Some(is_like(&[], &[]) || is_like(was, is));
        };
        let found = compare(one.into(), other.into());
        let differs = left(&found, members, echo).any(|it| !is_length(it, lengths));
        match found.stopped {
            // Another one can stand behind those that it has room for.
            Some(_) if !differs => None,
            _ => Some(!differs),
        }
    }

    pub(super) fn lead_alike(
        &self,
        one: &TransactionRecord,
        other: &TransactionRecord,
        echo: &Regex,
    ) -> bool {
        let (was, is) = (leads_to(one, echo), leads_to(other, echo));
        let key = |it: &str| match flat(it) {
            flat if self.led.contains(&flat) => flat,
            _ => it.to_string(),
        };
        let like = |((name, was), (its, is)): (&(String, String), &(String, String))| {
            let changes = self.led.contains(name) && !was.is_empty() && !is.is_empty();
            key(name) == key(its)
                && (was == is || changes || name.is_empty() && key(was) == key(is))
        };
        was.len() == is.len() && was.iter().zip(&is).all(like)
    }

    /// Whether answers to the same sign share anything that the request as it is
    /// does not get. What each has of its own can be there by chance.
    pub(super) fn share(&self, answers: &[Answer], echo: &Regex) -> bool {
        let news = answers.iter().map(|it| self.news(it, echo));
        let shared = news.reduce(|one, other| &one & &other);
        shared.is_some_and(|it| !it.is_empty())
    }

    fn news(&self, answer: &TransactionRecord, echo: &Regex) -> News {
        let base = &self.answers[0];
        if !self.lead_alike(base, answer, echo) {
            return News::from([(true, String::new())]);
        }
        match &self.members {
            Some(members) => {
                let found = compare((&**base).into(), answer.into());
                let left = left(&found, members, echo);
                left.map(|it| (it.new.is_some(), it.at.clone())).collect()
            }
            None => {
                let kept = self.kept(echo);
                kept.map(|it| it.news(answer, echo, &[]))
                    .unwrap_or_default()
            }
        }
    }

    /// The first that an answer has in the body and another has not.
    pub(super) fn first_new(
        &self,
        one: &TransactionRecord,
        other: &TransactionRecord,
        echo: &Regex,
    ) -> Option<String> {
        if let Some(members) = &self.members {
            let found = compare(one.into(), other.into());
            let new = left(&found, members, echo).find_map(|it| it.new.clone());
            return new;
        }
        let kept = self.kept(echo)?;
        let news = &kept.news(other, echo, &[]) - &kept.news(one, echo, &[]);
        let pieces = cut(&text(other.response.as_ref())?, echo);
        let is_new = |it: &String| news.contains(&(true, kept.key(it)));
        pieces.into_iter().find(is_new)
    }

    fn kept(&self, echo: &Regex) -> Option<Arc<Kept>> {
        let mut last = self.kept.lock().expect("no panic in here");
        if let Some((_, kept)) = last.as_ref().filter(|it| it.0 == echo.as_str()) {
            return Some(Arc::clone(kept));
        }
        let kept = Arc::new(Kept::of(&self.answers, echo)?);
        *last = Some((echo.as_str().to_string(), Arc::clone(&kept)));
        Some(kept)
    }
}

fn is_json(answer: &Answer) -> bool {
    let text = text(answer.response.as_ref()).unwrap_or_default();
    text.trim_start().starts_with(['{', '[']) && from_str::<serde::de::IgnoredAny>(&text).is_ok()
}

/// The address that an answer leads to, and behind it what is in its query.
pub(super) fn leads_to(record: &TransactionRecord, echo: &Regex) -> Vec<(String, String)> {
    let response = record.response.as_ref();
    let Some(location) = response.and_then(|it| it.header_value("location")) else {
        return Vec::new();
    };
    let location = without_sent(location, echo);
    let mut parts = location.split(['?', '&', '#']);
    let address = (String::new(), parts.next().unwrap_or_default().to_string());
    let pair = |it: &str| match it.split_once('=') {
        Some((name, value)) => (name.to_string(), value.to_string()),
        None => (it.to_string(), String::new()),
    };
    std::iter::once(address).chain(parts.map(pair)).collect()
}

/// The changes that say something: neither what changes by itself nor what was sent.
fn left<'a>(
    found: &'a Comparison,
    members: &'a HashSet<String>,
    echo: &'a Regex,
) -> impl Iterator<Item = &'a Change> {
    let plain = |it: &Option<String>| {
        let it = it.as_deref()?.trim_matches('"');
        Some(without_sent(it, echo))
    };
    in_body(found).filter(move |it| {
        let moves = members.contains(&it.at) && is_of_its_kind(it);
        !it.noise && !is_time_spent(&it.at) && !moves && plain(&it.old) != plain(&it.new)
    })
}

/// Whether a member has another value of the same kind. A text that is empty now is
/// as good as gone.
fn is_of_its_kind(change: &Change) -> bool {
    let kind = |it: &str| match it {
        "\"\"" | "null" => ' ',
        "true" | "false" => 't',
        _ => match it.chars().next() {
            Some(mark @ ('"' | '{' | '[')) => mark,
            _ => '0',
        },
    };
    match (&change.old, &change.new) {
        (Some(old), Some(new)) => kind(old) == kind(new) && kind(old) != ' ',
        _ => false,
    }
}

/// What of a text holds still.
struct Kept {
    still: Still,
    /// What stands around the part of a piece that is another one each time, as the
    /// quotes around a nonce.
    around: Vec<(String, String)>,
    /// The pieces by what they are with all numbers as one. None where a number changed.
    numbers: HashMap<String, Option<BTreeSet<String>>>,
}

impl Kept {
    fn of(answers: &[Answer], echo: &Regex) -> Option<Self> {
        let mut texts = Vec::new();
        for answer in answers {
            texts.push(cut(&text(answer.response.as_ref())?, echo));
        }
        let mut around = Vec::new();
        for (one, other) in texts.iter().zip(&texts[1..]) {
            fn odd<'a>(of: &'a [String], than: &[String]) -> Vec<&'a String> {
                let than: HashSet<_> = than.iter().collect();
                of.iter().filter(|it| !than.contains(it)).collect()
            }
            let (gone, came) = (odd(one, other), odd(other, one));
            if gone.len() == came.len() {
                around.extend(gone.iter().zip(came).filter_map(|(a, b)| both_have(a, b)));
            }
        }
        around.sort();
        around.dedup();
        let mut kept = Self {
            still: Still {
                steady: HashSet::new(),
                known: HashSet::new(),
            },
            around,
            numbers: HashMap::new(),
        };
        for pieces in &texts {
            for (flat, written) in kept.by_number(pieces) {
                match kept.numbers.get_mut(&flat) {
                    Some(known) if known.as_ref() != Some(&written) => *known = None,
                    Some(_) => {}
                    None => _ = kept.numbers.insert(flat, Some(written)),
                }
            }
        }
        let steady: HashSet<_> = texts[0].iter().map(|it| kept.key(it)).collect();
        kept.still.known = steady.clone();
        kept.still.steady = steady;
        for pieces in &texts {
            let pieces = pieces.iter().map(|it| kept.key(it)).collect();
            if !kept.still.learn(pieces) {
                return None;
            }
        }
        Some(kept)
    }

    /// The same for each value of a part that is another one each time, and for each number
    /// that is.
    fn key(&self, piece: &str) -> String {
        let own = || {
            let flat = flat(piece);
            match self.numbers.get(&flat) {
                Some(Some(_)) => piece.to_string(),
                _ => flat,
            }
        };
        self.framed(piece).unwrap_or_else(own)
    }

    fn framed(&self, piece: &str) -> Option<String> {
        let is_it = |(head, tail): &&(String, String)| {
            let rest = piece.strip_prefix(&**head);
            let rest = rest.and_then(|it| it.strip_suffix(&**tail));
            rest.is_some_and(|it| !it.is_empty())
        };
        let (head, tail) = self.around.iter().find(is_it)?;
        Some(format!("{head}\0{tail}"))
    }

    /// The pieces with a number, by what they are with all numbers as one.
    fn by_number(&self, pieces: &[String]) -> HashMap<String, BTreeSet<String>> {
        let mut found: HashMap<_, BTreeSet<_>> = HashMap::new();
        for piece in pieces.iter().filter(|it| self.framed(it).is_none()) {
            let flat = flat(piece);
            if flat != *piece {
                found.entry(flat).or_default().insert(piece.clone());
            }
        }
        found
    }

    /// What an answer has and lacks, with each of these `lengths` of its value as one.
    fn news(&self, answer: &TransactionRecord, echo: &Regex, lengths: &[usize]) -> News {
        static NUMBER: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\b[0-9]+\b").expect("valid"));
        let text = text(answer.response.as_ref()).unwrap_or_default();
        let text = NUMBER.replace_all(&text, |it: &regex::Captures| {
            let is_one = it[0].parse().is_ok_and(|it| lengths.contains(&it));
            if is_one { "\0" } else { &it[0] }.to_string()
        });
        let pieces = cut(&text, echo);
        self.still
            .news(pieces.iter().map(|it| self.key(it)).collect())
    }
}

/// What two pieces begin and end with, up to whole words. An advertisement that takes
/// the place of another has nothing in common with it.
fn both_have(one: &str, other: &str) -> Option<(String, String)> {
    let shared = |it: &(char, char)| it.0 == it.1;
    let head = one.chars().zip(other.chars()).take_while(shared);
    let head: String = head.map(|it| it.0).collect();
    let head = head.trim_end_matches(char::is_alphanumeric);
    let (one, other) = (&one[head.len()..], &other[head.len()..]);
    let tail = one
        .chars()
        .rev()
        .zip(other.chars().rev())
        .take_while(shared);
    let tail: usize = tail.map(|it| it.0.len_utf8()).sum();
    let tail = one[one.len() - tail..].trim_start_matches(char::is_alphanumeric);
    (head.len() > 3).then(|| (head.to_string(), tail.to_string()))
}

#[cfg(test)]
#[path = "moves_tests.rs"]
mod tests;
