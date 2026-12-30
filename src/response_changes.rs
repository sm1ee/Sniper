//! What differs between two responses: the status, the headers by name, the
//! body by field, by word or by size, and the trailers by name. Replay's Changes button, sniper-cli and the
//! agent all ask `compare`, so they say the same.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ops::Range,
    sync::LazyLock,
};

use base64::Engine;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::from_str;

use crate::model::{HeaderRecord, MessageRecord, TransactionRecord};

/// A longer body is told by its size alone.
const LONGEST_BODY: usize = 32 * 1024 * 1024;
/// Changes in one answer.
const MOST_CHANGES: usize = 2_000;
/// Pieces that came and went until two rows count as different altogether.
/// The time and the memory grow with its square.
const MOST_EDITS: usize = 2_000;
/// Values that lie deeper in a JSON body are compared as they are written.
const DEEPEST: usize = 64;

/// One of the two responses.
#[derive(Clone, Copy, Debug, Default)]
pub struct Answer<'a> {
    pub status: Option<u16>,
    pub response: Option<&'a MessageRecord>,
    /// The headers that came after the body.
    pub trailers: &'a [HeaderRecord],
}

impl<'a> From<&'a TransactionRecord> for Answer<'a> {
    fn from(record: &'a TransactionRecord) -> Self {
        Self {
            status: record.status,
            response: record.response.as_ref(),
            trailers: &record.response_trailers,
        }
    }
}

/// The changes in the order of the later response.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    /// How many of `changes` are none of the noise.
    pub real: usize,
    pub noise: usize,
    /// Why there may be more changes than these.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<Stopped>,
    pub changes: Vec<Change>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stopped {
    /// A body is cut: Sniper kept no more of it, or no more came.
    CutBody,
    /// A body is too long to read.
    LongBody,
    /// There are more changes than one answer holds.
    ManyChanges,
}

impl Stopped {
    pub fn sentence(self) -> &'static str {
        match self {
            Self::CutBody => "Sniper has only the beginning of a body: the rest is not compared.",
            Self::LongBody => "A body is too long to compare: only its size is.",
            Self::ManyChanges => "There are more changes than these.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Status,
    Header,
    Body,
    Trailer,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub part: Part,
    /// The name of the header or trailer, the path of the field (`orders[2].owner`) or the
    /// line (`line 12`). Empty for the status and for a body as a whole.
    pub at: String,
    /// As it is written: a JSON text keeps its quotes, so `1` is not `"1"`.
    /// None when it was not there before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    /// None when it is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new: Option<String>,
    /// It changes by itself: a moment, a UUID, a long random value, or a header
    /// that says when or which response this is.
    pub noise: bool,
    /// Where `new` stands in the text of the later body, or where `old` stood.
    /// In UTF-16 units, as the window counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<Range<usize>>,
}

pub fn compare(before: Answer, after: Answer) -> Comparison {
    let mut found = Found::default();
    let status = |status: Option<u16>| status.map(|status| status.to_string());
    if before.status != after.status {
        let (old, new) = (status(before.status), status(after.status));
        found.add(Part::Status, "", old, new, false, None);
    }
    let body = bodies(before.response, after.response);
    let headers = |answer: Answer<'_>| match answer.response {
        Some(response) => response.headers.clone(),
        None => Vec::new(),
    };
    compare_headers(
        Part::Header,
        &headers(before),
        &headers(after),
        !body.changes.is_empty(),
        &mut found,
    );
    for change in body.changes {
        found.push(change);
    }
    compare_headers(
        Part::Trailer,
        before.trailers,
        after.trailers,
        false,
        &mut found,
    );
    let noise = found.changes.iter().filter(|change| change.noise).count();
    Comparison {
        real: found.changes.len() - noise,
        noise,
        stopped: found.stopped.or(body.stopped),
        changes: found.changes,
    }
}

#[derive(Default)]
struct Found {
    changes: Vec<Change>,
    stopped: Option<Stopped>,
}

impl Found {
    fn push(&mut self, change: Change) {
        if self.changes.len() < MOST_CHANGES {
            self.changes.push(change);
        } else {
            self.stopped = Some(Stopped::ManyChanges);
        }
    }

    fn full(&self) -> bool {
        self.stopped == Some(Stopped::ManyChanges)
    }

    fn add(
        &mut self,
        part: Part,
        at: &str,
        old: Option<String>,
        new: Option<String>,
        noise: bool,
        range: Option<Range<usize>>,
    ) {
        self.push(Change {
            part,
            at: at.to_string(),
            old,
            new,
            noise,
            range,
        });
    }
}

// ── Headers ──

/// By name, whatever the order and the spelling of the names.
fn compare_headers(
    part: Part,
    before: &[HeaderRecord],
    after: &[HeaderRecord],
    body_differs: bool,
    found: &mut Found,
) {
    // A response has one Set-Cookie for each cookie.
    let key = |header: &HeaderRecord| {
        let name = header.name.to_ascii_lowercase();
        match name.as_str() {
            "set-cookie" => {
                let cookie = header.value.split('=').next().unwrap_or_default();
                format!("{name} {}", cookie.trim())
            }
            _ => name,
        }
    };
    let mut had: HashMap<String, Vec<&HeaderRecord>> = HashMap::new();
    for header in before {
        had.entry(key(header)).or_default().push(header);
    }
    // The ones that are as they were first: one more of the same name can stand
    // in front of them.
    let changed: Vec<_> = after
        .iter()
        .filter(|header| {
            let olds = had.entry(key(header)).or_default();
            let same = olds.iter().position(|old| old.value == header.value);
            same.map(|at| olds.remove(at)).is_none()
        })
        .collect();
    for header in changed {
        let olds = had.entry(key(header)).or_default();
        let old = (!olds.is_empty()).then(|| olds.remove(0).value.clone());
        let name = header.name.to_ascii_lowercase();
        let noise = old.as_ref().is_some_and(|old| {
            tells_the_response(&name)
                // It says no more than the change of the body does.
                || name == "content-length" && body_differs
                || changes_by_itself(old, &header.value)
        });
        let new = Some(header.value.clone());
        found.add(part, &header.name, old, new, noise, None);
    }
    for header in before {
        let olds = had.entry(key(header)).or_default();
        if let Some(at) = olds.iter().position(|old| std::ptr::eq(*old, header)) {
            olds.remove(at);
            let old = Some(header.value.clone());
            found.add(part, &header.name, old, None, false, None);
        }
    }
}

/// Whether a header by its name says when or which response this is, and
/// nothing of what is in it.
fn tells_the_response(name: &str) -> bool {
    matches!(
        name,
        "date"
            | "age"
            | "etag"
            | "traceparent"
            | "cf-ray"
            | "x-amz-cf-id"
            | "x-amz-id-2"
            | "x-runtime"
            | "x-response-time"
    ) || ["request-id", "trace-id", "correlation-id"]
        .iter()
        .any(|end| name.ends_with(end) || name.ends_with(&end.replace('-', "")))
}

// ── Bodies ──

fn bodies(before: Option<&MessageRecord>, after: Option<&MessageRecord>) -> Found {
    let mut found = Found::default();
    let cut = |message: Option<&MessageRecord>| message.is_some_and(|it| it.preview_truncated);
    let (old_cut, new_cut) = (cut(before), cut(after));
    if old_cut || new_cut {
        found.stopped = Some(Stopped::CutBody);
    }
    let long = |message: Option<&MessageRecord>| {
        message.is_some_and(|it| it.body_preview.len() > LONGEST_BODY)
    };
    let too_long = long(before) || long(after);
    if let (false, Some(old), Some(new)) = (too_long, text(before), text(after)) {
        if old == new {
            return found;
        }
        let json = |text: &str| {
            text.trim_start().starts_with(['{', '['])
                && from_str::<serde::de::IgnoredAny>(text).is_ok()
        };
        if json(&old) && json(&new) {
            let mut fields = Fields {
                body: &new,
                found: &mut found,
            };
            fields.value("", old.trim(), new.trim(), 0);
        } else {
            compare_texts(&old, &new, old_cut, new_cut, &mut found);
        }
        found
            .changes
            .sort_by_key(|change| change.range.as_ref().map(|range| range.start));
        count_in_utf16(&new, &mut found.changes);
        return found;
    }
    let size = |message: Option<&MessageRecord>| {
        message.map_or(0, |it| it.decoded_body_size.unwrap_or(it.body_size))
    };
    let kept = |message: Option<&MessageRecord>| message.map(|it| it.body_bytes());
    if size(before) != size(after) || kept(before) != kept(after) {
        if too_long {
            found.stopped = Some(Stopped::LongBody);
        }
        let told = |message: Option<&MessageRecord>| Some(format!("{} bytes", size(message)));
        found.add(Part::Body, "", told(before), told(after), false, None);
    }
    found
}

/// A body as text, decoded as the viewer does it.
pub fn text(message: Option<&MessageRecord>) -> Option<Cow<'_, str>> {
    message.map_or(Some(Cow::Borrowed("")), MessageRecord::text)
}

/// The ranges come in bytes and in order.
fn count_in_utf16(text: &str, changes: &mut [Change]) {
    let (mut at, mut units) = (0, 0);
    let mut count = |to: usize| {
        units += text[at..to].encode_utf16().count();
        at = to;
        units
    };
    for range in changes
        .iter_mut()
        .filter_map(|change| change.range.as_mut())
    {
        *range = count(range.start)..count(range.end);
    }
}

/// Where two rows differ: what each has in place of what the other has, between
/// the items they share. Rows with little in common come back as one difference
/// from end to end.
fn differing(
    old: usize,
    new: usize,
    same: impl Fn(usize, usize) -> bool,
) -> Vec<(Range<usize>, Range<usize>)> {
    let shorter = old.min(new);
    let head = (0..shorter).take_while(|&at| same(at, at)).count();
    let tail = (1..=shorter - head)
        .take_while(|&back| same(old - back, new - back))
        .count();
    let (n, m) = (old - head - tail, new - head - tail);
    if n == 0 && m == 0 {
        return Vec::new();
    }
    let whole = vec![(head..old - tail, head..new - tail)];
    if n == 0 || m == 0 {
        return whole;
    }
    // Myers' greedy algorithm: `ends[k]` is how far the first row is read on
    // the diagonal k with this many edits. Each round is kept for the way back.
    let most = (n + m).min(MOST_EDITS);
    let middle = most + 1;
    let mut ends = vec![0usize; 2 * middle + 1];
    let mut rounds: Vec<Vec<u32>> = Vec::new();
    let came_down = |ends: &dyn Fn(usize) -> usize, k: usize, edits: usize| {
        k == middle - edits || k != middle + edits && ends(k - 1) < ends(k + 1)
    };
    let mut edits = 0;
    'rounds: loop {
        for k in (middle - edits..=middle + edits).step_by(2) {
            let mut x = match edits {
                0 => 0,
                _ if came_down(&|k| ends[k], k, edits) => ends[k + 1],
                _ => ends[k - 1] + 1,
            };
            while x < n && x + middle >= k && x + middle - k < m {
                if !same(head + x, head + x + middle - k) {
                    break;
                }
                x += 1;
            }
            ends[k] = x;
            if x >= n && x + middle >= k + m {
                break 'rounds;
            }
        }
        rounds.push(
            ends[middle - edits..=middle + edits]
                .iter()
                .map(|&end| end as u32)
                .collect(),
        );
        edits += 1;
        if edits > most {
            return whole;
        }
    }
    // Back from the end: each edit joins the difference it touches.
    let mut runs: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    let (mut x, mut y) = (n, m);
    for edits in (1..=edits).rev() {
        let round = &rounds[edits - 1];
        let ends = |k: usize| {
            let at = (k + edits - 1).checked_sub(middle);
            at.and_then(|at| round.get(at))
                .map_or(0, |&end| end as usize)
        };
        let k = x + middle - y;
        let from = match came_down(&ends, k, edits) {
            true => k + 1,
            false => k - 1,
        };
        let (from_x, from_y) = (ends(from), ends(from) + middle - from);
        // What is shared after the edit lies between it and (x, y).
        let (to_x, to_y) = match from > k {
            true => (from_x, from_y + 1),
            false => (from_x + 1, from_y),
        };
        match runs.last_mut() {
            Some((old, new)) if old.start == head + to_x && new.start == head + to_y => {
                (old.start, new.start) = (head + from_x, head + from_y);
            }
            _ => runs.push((head + from_x..head + to_x, head + from_y..head + to_y)),
        }
        (x, y) = (from_x, from_y);
    }
    runs.reverse();
    runs
}

// ── JSON ──

/// What lies right in an object or an array: the key as it is written, and the
/// value. The text has parsed.
fn parts(text: &str) -> Vec<(&str, &str)> {
    let bytes = text.as_bytes();
    let (mut depth, mut at, mut from, mut key) = (0, 0, 0, "");
    let mut parts = Vec::new();
    while at < bytes.len() {
        match bytes[at] {
            b'"' => {
                at += 1;
                while bytes[at] != b'"' {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
            }
            b'{' | b'[' => {
                depth += 1;
                if depth == 1 {
                    from = at + 1;
                }
            }
            b':' if depth == 1 => {
                key = text[from..at].trim();
                from = at + 1;
            }
            mark @ (b',' | b'}' | b']') => {
                if depth == 1 {
                    let value = text[from..at].trim();
                    if !value.is_empty() {
                        parts.push((key, value));
                    }
                    (from, key) = (at + 1, "");
                }
                depth -= usize::from(mark != b',');
            }
            _ => {}
        }
        at += 1;
    }
    parts
}

/// The members of an object. A key can be there twice, so each has its turn too.
pub(crate) fn members(text: &str) -> Vec<((String, usize), &str)> {
    let mut turns = HashMap::new();
    let parts = parts(text).into_iter();
    parts
        .map(|(key, value)| {
            let key = from_str(key).unwrap_or_else(|_| key.to_string());
            let turn = turns.entry(key.clone()).or_insert(0);
            *turn += 1;
            ((key, *turn), value)
        })
        .collect()
}

/// Whether two values of a list are the same thing with something changed in it:
/// they have one `id`, or without one half of their members or more.
fn alike(old: &HashMap<(String, usize), &str>, new: &HashMap<(String, usize), &str>) -> bool {
    let id = ("id".to_string(), 1);
    if let (Some(old), Some(new)) = (old.get(&id), new.get(&id)) {
        return old == new;
    }
    let shared = old
        .iter()
        .filter(|(key, value)| new.get(key) == Some(value));
    let most = old.len().max(new.len());
    most > 0 && shared.count() * 2 >= most
}

struct Fields<'a, 'f> {
    /// The later body, which every later value is a part of.
    body: &'a str,
    found: &'f mut Found,
}

impl<'a> Fields<'a, '_> {
    fn place(&self, value: &str) -> Range<usize> {
        let start = value.as_ptr() as usize - self.body.as_ptr() as usize;
        start..start + value.len()
    }

    fn value(&mut self, path: &str, old: &str, new: &'a str, depth: usize) {
        if old == new || self.found.full() {
            return;
        }
        let both = |mark: char| old.starts_with(mark) && new.starts_with(mark);
        if depth < DEEPEST && both('{') {
            return self.object(path, old, new, depth);
        }
        if depth < DEEPEST && both('[') {
            return self.list(path, old, new, depth);
        }
        let texts = both('"');
        if texts && from_str::<String>(old).ok() == from_str::<String>(new).ok() {
            return;
        }
        let noise = texts && changes_by_itself(old, new);
        self.add(path, Some(old), Some(new), noise, self.place(new));
    }

    fn add(
        &mut self,
        path: &str,
        old: Option<&str>,
        new: Option<&str>,
        noise: bool,
        place: Range<usize>,
    ) {
        let own = |value: Option<&str>| value.map(str::to_string);
        self.found
            .add(Part::Body, path, own(old), own(new), noise, Some(place));
    }

    fn object(&mut self, path: &str, old: &str, new: &'a str, depth: usize) {
        let (had, has) = (members(old), members(new));
        let inner = |(key, _): &(String, usize)| {
            let plain = !key.is_empty()
                && key
                    .chars()
                    .all(|letter| letter.is_alphanumeric() || "_$-".contains(letter));
            match (plain, path) {
                (true, "") => key.clone(),
                (true, _) => format!("{path}.{key}"),
                (false, _) => format!("{path}[{}]", serde_json::json!(key)),
            }
        };
        let now: HashMap<_, _> = has.iter().map(|(key, value)| (key, *value)).collect();
        // What is gone stood behind the member before it.
        let mut end = self.place(new).start + 1;
        for (key, value) in &had {
            match now.get(key) {
                Some(new) => {
                    self.value(&inner(key), value, new, depth + 1);
                    end = self.place(new).end;
                }
                None => self.add(&inner(key), Some(value), None, false, end..end),
            }
        }
        let had: HashSet<_> = had.iter().map(|(key, _)| key).collect();
        for (key, value) in has.iter().filter(|(key, _)| !had.contains(key)) {
            self.add(&inner(key), None, Some(value), false, self.place(value));
        }
    }

    fn list(&mut self, path: &str, old: &str, new: &'a str, depth: usize) {
        fn values(text: &str) -> Vec<&str> {
            parts(text).into_iter().map(|(_, value)| value).collect()
        }
        let (had, has) = (values(old), values(new));
        let start = self.place(new).start + 1;
        for (olds, news) in differing(had.len(), has.len(), |a, b| had[a] == has[b]) {
            fn fields<'t>(values: &[&'t str]) -> Vec<HashMap<(String, usize), &'t str>> {
                let object = |value: &&'t str| match value.starts_with('{') {
                    true => members(value).into_iter().collect(),
                    false => HashMap::new(),
                };
                values.iter().map(object).collect()
            }
            // What came in or went is told from what has changed.
            let (a, b) = (fields(&had[olds.clone()]), fields(&has[news.clone()]));
            // Beyond this many they are taken in their order: each pair costs time.
            let many = a.len() + b.len() > 1_000;
            let mut gaps = match olds.is_empty() || news.is_empty() || many {
                true => vec![(0..olds.len(), 0..news.len())],
                false => differing(a.len(), b.len(), |old, new| alike(&a[old], &b[new])),
            };
            gaps.push((olds.len()..olds.len(), news.len()..news.len()));
            let (mut i, mut j) = (0, 0);
            for (gone, came) in gaps {
                // Alike up to here, and in order within the gap.
                let pairs = gone.start - i + gone.len().min(came.len());
                for at in 0..pairs {
                    let (old, new) = (olds.start + i + at, news.start + j + at);
                    self.value(&format!("{path}[{new}]"), had[old], has[new], depth + 1);
                }
                (i, j) = (i + pairs, j + pairs);
                for new in news.start + j..news.start + came.end {
                    let place = self.place(has[new]);
                    self.add(
                        &format!("{path}[{new}]"),
                        None,
                        Some(has[new]),
                        false,
                        place,
                    );
                }
                let before = (news.start + came.end).checked_sub(1);
                let end = before.map_or(start, |at| self.place(has[at]).end);
                for old in olds.start + i..olds.start + gone.end {
                    self.add(
                        &format!("{path}[{old}]"),
                        Some(had[old]),
                        None,
                        false,
                        end..end,
                    );
                }
                (i, j) = (gone.end, came.end);
                if self.found.full() {
                    return;
                }
            }
        }
    }
}

// ── Text ──

/// Numbers for the pieces of two texts, the same one for the same piece.
fn numbers<'a>(old: &[&'a str], new: &[&'a str]) -> (Vec<u32>, Vec<u32>) {
    let mut known: HashMap<&str, u32> = HashMap::new();
    let mut number = |piece: &&'a str| {
        let next = known.len() as u32;
        *known.entry(piece).or_insert(next)
    };
    let old = old.iter().map(&mut number).collect();
    (old, new.iter().map(&mut number).collect())
}

/// Where each piece begins, and the end of the last.
fn starts(pieces: &[&str]) -> Vec<usize> {
    let mut at = 0;
    let ends = pieces.iter().map(|piece| {
        at += piece.len();
        at
    });
    std::iter::once(0).chain(ends).collect()
}

/// Where the pieces of two texts differ, in bytes.
fn differing_pieces(old: &[&str], new: &[&str]) -> Vec<(Range<usize>, Range<usize>)> {
    let (a, b) = numbers(old, new);
    let mut runs = differing(a.len(), b.len(), |i, j| a[i] == b[j]);
    // `</i>\n<i>` that went can as well be `<i></i>\n`: a line and a tag are
    // told from their beginning.
    let begins = |pieces: &[&str], at: usize| {
        at == 0 || pieces[at - 1].ends_with('\n') || pieces.get(at) == Some(&"<")
    };
    for at in 0..runs.len() {
        let (gone, came) = runs[at].clone();
        let (pieces, run) = match (gone.len(), came.len()) {
            (_, 0) => (old, &gone),
            (0, _) => (new, &came),
            _ => continue,
        };
        let floor = at.checked_sub(1).map_or(0, |last| runs[last].0.end);
        let ceiling = runs.get(at + 1).map_or(old.len(), |next| next.0.start);
        let later = (0..ceiling - gone.end)
            .take_while(|by| pieces[run.start + by] == pieces[run.end + by])
            .count();
        let earlier = (1..=gone.start - floor)
            .take_while(|by| pieces[run.start - by] == pieces[run.end - by])
            .count();
        let to = |at: usize, by: isize| at.wrapping_add_signed(by);
        let places = (0..=later as isize).chain((1..=earlier as isize).map(|by| -by));
        let mut places = places.filter(|by| begins(pieces, to(run.start, *by)));
        if let Some(by) = places.next() {
            let moved = |run: &Range<usize>| to(run.start, by)..to(run.end, by);
            runs[at] = (moved(&gone), moved(&came));
        }
    }
    let (old, new) = (starts(old), starts(new));
    runs.into_iter()
        .map(|(gone, came)| {
            (
                old[gone.start]..old[gone.end],
                new[came.start]..new[came.end],
            )
        })
        .collect()
}

fn compare_texts(old: &str, new: &str, old_cut: bool, new_cut: bool, found: &mut Found) {
    let lines = |text| str::split_inclusive(text, '\n').collect::<Vec<_>>();
    let (mut line, mut counted) = (1, 0);
    for (gone, came) in differing_pieces(&lines(old), &lines(new)) {
        for word in words(&old[gone.clone()], &new[came.clone()]) {
            let had = gone.start + word.old.start..gone.start + word.old.end;
            let has = came.start + word.new.start..came.start + word.new.end;
            let (gone, came) = (&old[had.clone()], &new[has.clone()]);
            // Where one body was cut, the other goes on: no difference is known.
            if had.end == old.len()
                && has.end == new.len()
                && (new_cut && gone.starts_with(came) || old_cut && came.starts_with(gone))
            {
                continue;
            }
            line += new[counted..has.start].matches('\n').count();
            counted = has.start;
            let told = |text: &str| {
                let text = text.strip_suffix('\n').unwrap_or(text);
                (!text.is_empty()).then(|| text.strip_suffix('\r').unwrap_or(text).to_string())
            };
            // An empty line that came or went is a change with nothing to show.
            let (gone, came) = match (told(gone), told(came)) {
                (None, None) if gone.len() > came.len() => (Some(String::new()), None),
                (None, None) => (None, Some(String::new())),
                told => told,
            };
            let at = format!("line {line}");
            found.add(Part::Body, &at, gone, came, word.noise, Some(has));
        }
        if found.full() {
            return;
        }
    }
}

/// One difference inside two lines or values.
struct Word {
    old: Range<usize>,
    new: Range<usize>,
    noise: bool,
}

/// Where two texts differ, by word.
fn words(old: &str, new: &str) -> Vec<Word> {
    if old.is_empty() || new.is_empty() {
        return vec![Word {
            old: 0..old.len(),
            new: 0..new.len(),
            noise: false,
        }];
    }
    let mut words: Vec<Word> = Vec::new();
    for (gone, came) in differing_pieces(&pieces(old), &pieces(new)) {
        let end = words
            .last()
            .map_or((0, 0), |last| (last.old.end, last.new.end));
        if gone.end <= end.0 && came.end <= end.1 && !words.is_empty() {
            // Another part of a value that is marked already.
            continue;
        }
        let noise = noise_around(old, &gone, new, &came)
            .filter(|(gone, came)| gone.start >= end.0 && came.start >= end.1);
        if let Some((old, new)) = noise {
            words.push(Word {
                old,
                new,
                noise: true,
            });
            continue;
        }
        if let Some(last) = words.last_mut() {
            // Two changes with less between them than either has are one.
            let longer = |gone: &Range<usize>, came: &Range<usize>| gone.len().max(came.len());
            let near = came.start.saturating_sub(end.1)
                < longer(&last.old, &last.new).min(longer(&gone, &came));
            if near && !last.noise || gone.start < end.0 || came.start < end.1 {
                (last.old.end, last.new.end) = (gone.end, came.end);
                last.noise = false;
                continue;
            }
        }
        words.push(Word {
            old: gone,
            new: came,
            noise: false,
        });
    }
    words
}

/// A run of letters and digits, a run of spaces, or one other character.
fn pieces(text: &str) -> Vec<&str> {
    let kind = |letter: char| {
        if letter.is_alphanumeric() || letter == '_' {
            1
        } else if letter.is_whitespace() && letter != '\n' {
            2
        } else {
            0
        }
    };
    let mut pieces = Vec::new();
    let (mut from, mut last) = (0, 0);
    for (at, letter) in text.char_indices() {
        let kind = kind(letter);
        if at > from && (kind == 0 || kind != last) {
            pieces.push(&text[from..at]);
            from = at;
        }
        last = kind;
    }
    if from < text.len() {
        pieces.push(&text[from..]);
    }
    pieces
}

// ── Noise ──
//
// What changes by itself from one response to the next. A mistake here hides a
// difference from the count, so whatever is in doubt is none: a date without a
// time of day can be a birthday, and a number can be an id.

/// Whether two texts differ in noise alone.
fn changes_by_itself(old: &str, new: &str) -> bool {
    words(old, new).iter().all(|word| word.noise)
}

/// A date with a time of day, a UUID, and a nonce, which is another one in each answer
/// and too short to look random by itself: with a name in front, what is in brackets.
static SHAPES: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    let time = r"\d\d:\d\d(?::\d\d(?:[.,]\d{1,9})?)?";
    let iso = format!(r"\d{{4}}-\d\d-\d\d(?:T|t| |%20){time}(?: ?(?:Z|z|[+-]\d\d:?\d\d|UTC|GMT))?");
    let http = format!(
        r"(?:[A-Z][a-z]{{2}}, )?\d{{1,2}}[ -][A-Z][a-z]{{2}}[ -]\d{{4}} {time}(?: (?:GMT|UTC|[+-]\d{{4}}))?"
    );
    [
        format!(r"\b(?:{iso}|{http})"),
        r"(?i)\b[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\b".to_string(),
        r#"(?i)nonce(?:-|["']?\s?[=:]\s?["']?)([a-z0-9+/_-]{8,})"#.to_string(),
    ]
    .map(|shape| Regex::new(&shape).expect("a valid pattern"))
});
/// The longest text of such a shape.
const LONGEST_SHAPE: usize = 48;
/// A longer random value is a file, not a token.
const LONGEST_VALUE: usize = 4096;

/// Whether a value is a date with a time of day, and little else.
pub(crate) fn is_a_moment(value: &str) -> bool {
    value.len() <= LONGEST_SHAPE + 2 && SHAPES[0].is_match(value)
}

/// The two values a change lies in, if both are noise of one kind.
fn noise_around(
    old: &str,
    gone: &Range<usize>,
    new: &str,
    came: &Range<usize>,
) -> Option<(Range<usize>, Range<usize>)> {
    let shaped = |text: &str, change: &Range<usize>, shape: &Regex| {
        if change.len() > LONGEST_SHAPE {
            return None;
        }
        let (mut from, mut to) = (
            change.start.saturating_sub(LONGEST_SHAPE),
            (change.end + LONGEST_SHAPE).min(text.len()),
        );
        while !text.is_char_boundary(from) {
            from -= 1;
        }
        while !text.is_char_boundary(to) {
            to += 1;
        }
        shape
            .captures_iter(&text[from..to])
            .filter_map(|found| found.get(1).or(found.get(0)))
            .map(|found| from + found.start()..from + found.end())
            .find(|found| found.start <= change.start && change.end <= found.end)
    };
    for shape in SHAPES.iter() {
        if let (Some(old), Some(new)) = (shaped(old, gone, shape), shaped(new, came, shape)) {
            return Some((old, new));
        }
    }
    let widened = |text: &str, change: &Range<usize>, marks: &str| {
        let part = |byte: &&u8| byte.is_ascii_alphanumeric() || marks.as_bytes().contains(byte);
        let before = text.as_bytes()[..change.start].iter().rev();
        let after = text.as_bytes()[change.end..].iter();
        let before = before.take(LONGEST_VALUE).take_while(part).count();
        let after = after.take(LONGEST_VALUE).take_while(part).count();
        let whole = change.len() + before + after <= LONGEST_VALUE;
        whole.then(|| change.start - before..change.end + after)
    };
    // With the marks that the two kinds of Base64 have, then letters and digits
    // alone: `nonce-…` and `/orders/…` have a word in front.
    for marks in ["+/_-", "+/", ""] {
        let (gone, came) = (widened(old, gone, marks)?, widened(new, came, marks)?);
        // Its parts would look random.
        if is_written_text(&old[gone.clone()]) && is_written_text(&new[came.clone()]) {
            return None;
        }
        if random(&old[gone.clone()], &new[came.clone()]) {
            return Some((gone, came));
        }
    }
    None
}

/// What a Base64 or a `-` parts a value into.
fn tokens(value: &str) -> impl DoubleEndedIterator<Item = &str> {
    value
        .split(['+', '/', '_', '-'])
        .filter(|part| !part.is_empty())
}

/// Whether a part is a number or a word.
fn plain(token: &str) -> bool {
    token.bytes().all(|byte| byte.is_ascii_digit())
        || token.len() >= 3
            && token.bytes().all(|byte| byte.is_ascii_alphabetic())
            && (token[1..] == token[1..].to_ascii_lowercase()
                || token == token.to_ascii_uppercase())
}

/// Whether two values are random and not made alike: `7-3f9a…` and `8-a1b2…`
/// have a number in one place, and two ids made one after the other are the same
/// for the most part.
fn random(old: &str, new: &str) -> bool {
    let kept = || {
        tokens(old)
            .filter(|token| token.len() >= 3)
            .any(|token| tokens(new).any(|other| other == token))
    };
    // Between two marks of a token a digit or three letters of one case are chance.
    let are_tokens = is_a_token(old) && is_a_token(new);
    let plain_in_both = || {
        let is_long = |it: &str| match it.as_bytes()[0].is_ascii_digit() {
            true => it.len() >= 2,
            false => it.len() >= 4,
        };
        let is_one = |(at, (old, new)): (usize, (&str, &str))| {
            let counts = at == 0 || !are_tokens || is_long(old) && is_long(new);
            counts && plain(old) && plain(new)
        };
        let ends = tokens(old).rev().zip(tokens(new).rev()).enumerate();
        let mut pairs = tokens(old).zip(tokens(new)).enumerate().chain(ends);
        pairs.any(is_one)
    };
    let same = || {
        let same = |pair: &(u8, u8)| pair.0 == pair.1;
        let front = old.bytes().zip(new.bytes()).take_while(same).count();
        let (old, new) = (&old.as_bytes()[front..], &new.as_bytes()[front..]);
        let ends = old.iter().copied().rev().zip(new.iter().copied().rev());
        let shorter = old.len().min(new.len()) + front;
        (front + ends.take_while(same).count()) * 2 > shorter
    };
    // One of a hundred tokens has a word in it, and hardly ever both of them.
    let looks = [old, new].map(is_random);
    let looks = looks == [true; 2] || are_tokens && looks.contains(&true);
    looks && !kept() && !plain_in_both() && !same()
}

/// Whether a value has the form of a token in the Base64 of an address: 20 signs or more,
/// with letters of both cases and digits all through.
fn is_a_token(value: &str) -> bool {
    let of = |is_one: fn(&u8) -> bool| value.bytes().any(|it| is_one(&it));
    value.len() >= 20
        && (value.bytes()).all(|it| it.is_ascii_alphanumeric() || matches!(it, b'-' | b'_'))
        && of(u8::is_ascii_uppercase)
        && of(u8::is_ascii_lowercase)
        && of(u8::is_ascii_digit)
        && switches(value) * 5 > value.len()
        && !is_written_text(value)
}

/// How often another kind of sign follows. In a name of words, as `iPhone15ProMax`,
/// letters of one case stand together.
fn switches(value: &str) -> usize {
    let only = || value.bytes().filter(u8::is_ascii_alphanumeric);
    let switch = |(a, b): &(u8, u8)| {
        let begins_word = a.is_ascii_uppercase() && b.is_ascii_lowercase();
        a.is_ascii_digit() != b.is_ascii_digit()
            || a.is_ascii_uppercase() != b.is_ascii_uppercase() && !begins_word
    };
    only().zip(only().skip(1)).filter(switch).count()
}

/// Whether a value is long and random: 20 letters and digits or more, mixed all
/// through, with no long word or number that stands by itself.
pub fn is_random(value: &str) -> bool {
    let stands = |part: &str| {
        let digits = part.as_bytes()[0].is_ascii_digit();
        plain(part) && part.len() >= if digits { 3 } else { 5 }
    };
    let only = || value.bytes().filter(u8::is_ascii_alphanumeric);
    let count = only().count();
    if !value.is_ascii() || count < 20 || tokens(value).any(stands) {
        return false;
    }
    let mixed = only().any(|byte| byte.is_ascii_uppercase())
        && only().any(|byte| byte.is_ascii_lowercase());
    let switches = switches(value);
    let through = if mixed {
        switches * 4 > count
    } else {
        switches >= 4
    };
    through && !is_written_text(value)
}

/// Whether a value is the Base64 of a text, as the ids of GraphQL are: it says
/// which object it is.
fn is_written_text(value: &str) -> bool {
    let standard = value.replace('-', "+").replace('_', "/");
    // The last characters may stand for a part of a letter.
    let Some(whole) = standard.get(..standard.len() / 4 * 4) else {
        return false;
    };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(whole) else {
        return false;
    };
    let text = String::from_utf8_lossy(&bytes);
    let text = text.trim_end_matches(char::REPLACEMENT_CHARACTER);
    let written = |c: char| c != char::REPLACEMENT_CHARACTER && (!c.is_control() || c == '\n');
    !text.is_empty() && text.chars().all(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(kind: &str, body: impl AsRef<[u8]>) -> MessageRecord {
        kept(kind, body, usize::MAX)
    }

    fn kept(kind: &str, body: impl AsRef<[u8]>, most: usize) -> MessageRecord {
        let mut headers = http::HeaderMap::new();
        headers.insert("content-type", kind.parse().unwrap());
        MessageRecord::from_headers_and_body(&headers, body.as_ref(), most)
    }

    fn json(body: &str) -> MessageRecord {
        response("application/json", body)
    }

    fn between(old: &MessageRecord, new: &MessageRecord) -> Comparison {
        let answer = |response| Answer {
            status: Some(200),
            response: Some(response),
            trailers: &[],
        };
        compare(answer(old), answer(new))
    }

    /// Each change as one line; `~` begins noise.
    fn told(old: &MessageRecord, new: &MessageRecord) -> Vec<String> {
        lines(&between(old, new))
    }

    fn lines(comparison: &Comparison) -> Vec<String> {
        let changes = comparison.changes.iter();
        changes
            .map(|change| {
                let mark = if change.noise { "~" } else { "" };
                let old = change.old.as_deref().unwrap_or("+");
                let new = change.new.as_deref().unwrap_or("-");
                format!("{mark}{}: {old} > {new}", change.at)
            })
            .collect()
    }

    fn in_json(old: &str, new: &str) -> Vec<String> {
        told(&json(old), &json(new))
    }

    fn in_text(old: &str, new: &str) -> Vec<String> {
        told(&response("text/html", old), &response("text/html", new))
    }

    /// A gRPC call says there how it went, under a status of 200.
    #[test]
    fn the_headers_behind_the_body_are_compared_too() {
        let call = |trailers: &[(&'static str, &str)]| {
            let trailers = trailers.iter().map(|(name, value)| {
                let name = http::HeaderName::from_static(name);
                (name, value.parse().unwrap())
            });
            TransactionRecord::http(
                chrono::Utc::now(),
                "POST".into(),
                "http".into(),
                "example.com".into(),
                "/shop.Users/Get".into(),
                Some(200),
                1,
                json(""),
                Some(response("application/grpc", [0u8; 5])),
                vec![],
                None,
                None,
            )
            .with_response_trailers(&http::HeaderMap::from_iter(trailers))
        };
        let old = call(&[("grpc-status", "0"), ("x-request-id", "a1"), ("x-old", "v")]);
        let new = call(&[("grpc-status", "5"), ("x-request-id", "b2"), ("x-new", "w")]);
        let comparison = compare((&old).into(), (&new).into());
        assert_eq!(
            lines(&comparison),
            [
                "grpc-status: 0 > 5",
                "~x-request-id: a1 > b2",
                "x-new: + > w",
                "x-old: v > -"
            ]
        );
        assert_eq!((comparison.real, comparison.noise), (3, 1));
        let told = serde_json::to_value(&comparison.changes[0]).unwrap();
        assert_eq!(told["part"], "trailer");
        assert_eq!(compare((&new).into(), (&new).into()).changes, []);
    }

    #[test]
    fn a_field_in_one_line_of_json_is_named_by_its_path() {
        let old = r#"{"id":1002,"owner":{"name":"alice","admin":false},"tags":["a","b"],"big":12345678901234567890}"#;
        let new = r#"{"id":1003,"owner":{"name":"bob","admin":false},"tags":["a","c"],"big":12345678901234567891}"#;
        assert_eq!(
            in_json(old, new),
            [
                "id: 1002 > 1003",
                r#"owner.name: "alice" > "bob""#,
                r#"tags[1]: "b" > "c""#,
                "big: 12345678901234567890 > 12345678901234567891",
            ]
        );
        let comparison = between(&json(old), &json(new));
        assert_eq!((comparison.real, comparison.noise), (4, 0));
        for change in &comparison.changes {
            let range = change.range.clone().unwrap();
            assert_eq!(&new[range], change.new.as_deref().unwrap());
        }
        assert!(in_json(old, old).is_empty());
    }

    #[test]
    fn a_key_that_moved_and_spaces_are_no_change() {
        assert!(in_json(
            r#"{"a":1,"b":{"c":"é","d":[1,2]}}"#,
            "{ \"b\": {\"d\":[1, 2],\n \"c\":\"\\u00e9\"},\n \"a\": 1 }"
        )
        .is_empty());
    }

    #[test]
    fn a_field_that_came_or_went_is_told_with_its_place() {
        let (old, new) = (
            json(r#"{"id":1,"role":"admin","a.b":null}"#),
            json(r#"{"id":1,"a.b":[],"note":"é€😀","x":"1"}"#),
        );
        let comparison = between(&old, &new);
        assert_eq!(
            lines(&comparison),
            [
                r#"role: "admin" > -"#,
                r#"["a.b"]: null > []"#,
                r#"note: + > "é€😀""#,
                r#"x: + > "1""#,
            ]
        );
        // Behind `"id":1`, where it stood.
        assert_eq!(comparison.changes[0].range, Some(7..7));
        // An emoji is two units in the window.
        assert_eq!(comparison.changes[3].range, Some(35..38));
        // A key that is there twice, a type that changed, and a list for an object.
        assert_eq!(
            in_json(r#"{"a":1,"a":2}"#, r#"{"a":3,"a":2}"#),
            ["a: 1 > 3"]
        );
        assert_eq!(in_json(r#"{"a":1}"#, r#"{"a":"1"}"#), [r#"a: 1 > "1""#]);
        assert_eq!(in_json("[]", r#"{"a":1}"#), [r#": [] > {"a":1}"#]);
    }

    #[test]
    fn an_element_put_in_at_the_front_is_the_only_change() {
        let old = r#"{"orders":[{"id":1,"owner":"a"},{"id":2,"owner":"b"}]}"#;
        assert_eq!(
            in_json(
                old,
                r#"{"orders":[{"id":9,"owner":"z"},{"id":1,"owner":"a"},{"id":2,"owner":"b"}]}"#
            ),
            [r#"orders[0]: + > {"id":9,"owner":"z"}"#]
        );
        // The others have changed as well: each is still told from the new one.
        assert_eq!(
            in_json(
                old,
                r#"{"orders":[{"id":9,"owner":"z"},{"id":1,"owner":"x"},{"id":2,"owner":"y"}]}"#
            ),
            [
                r#"orders[0]: + > {"id":9,"owner":"z"}"#,
                r#"orders[1].owner: "a" > "x""#,
                r#"orders[2].owner: "b" > "y""#,
            ]
        );
        assert_eq!(
            in_json(
                r#"[{"name":"a","kind":1,"at":1},{"name":"b","kind":1,"at":1},3]"#,
                r#"[{"name":"b","kind":1,"at":2},3,4]"#
            ),
            [
                r#"[0]: {"name":"a","kind":1,"at":1} > -"#,
                "[0].at: 1 > 2",
                "[2]: + > 4"
            ]
        );
        // Another order in the same place is told field by field.
        assert_eq!(
            in_json(
                r#"{"orders":[{"id":1,"owner":"a"}]}"#,
                r#"{"orders":[{"id":2,"owner":"b"}]}"#
            ),
            ["orders[0].id: 1 > 2", r#"orders[0].owner: "a" > "b""#]
        );
        assert_eq!(
            in_json("[1,2,3]", "[1,5,3,4]"),
            ["[1]: 2 > 5", "[3]: + > 4"]
        );
        assert_eq!(in_json("[1,2]", "[]"), ["[0]: 1 > -", "[1]: 2 > -"]);
    }

    #[test]
    fn no_change_of_a_short_list_is_missed() {
        let items = [
            "1",
            r#"{"id":1,"a":1}"#,
            r#"{"id":1,"a":2}"#,
            r#"{"id":2,"a":1}"#,
        ];
        let lists: Vec<Vec<&str>> = (0..=3)
            .flat_map(|length| (0..4usize.pow(length)).map(move |n| (length, n)))
            .map(|(length, n)| {
                (0..length)
                    .map(|at| items[n / 4usize.pow(at) % 4])
                    .collect()
            })
            .collect();
        for old in &lists {
            for new in &lists {
                let comparison = between(
                    &json(&format!("[{}]", old.join(","))),
                    &json(&format!("[{}]", new.join(","))),
                );
                let count =
                    |is: fn(&Change) -> bool| comparison.changes.iter().filter(|it| is(it)).count();
                let (came, gone) = (count(|it| it.old.is_none()), count(|it| it.new.is_none()));
                assert_eq!(old.len() + came, new.len() + gone, "{old:?} {new:?}");
                assert_eq!(comparison.changes.is_empty(), old == new);
            }
        }
    }

    #[test]
    fn a_text_is_told_by_the_words_in_its_lines() {
        let old = "<p>Order 1002</p>\n<p>for <b>Alice</b></p>\n<i>gone</i>\n<p>end</p>\n";
        let new = "<p>Order 1003</p>\n<p>for <b>Bob</b></p>\n<p>end</p>\n<p>new</p>\n<p>x</p>\n";
        assert_eq!(
            in_text(old, new),
            [
                "line 1: 1002 > 1003",
                "line 2: Alice > Bob",
                "line 3: <i>gone</i> > -",
                "line 4: + > <p>new</p>\n<p>x</p>",
            ]
        );
        let comparison = between(&response("text/html", old), &response("text/html", new));
        for change in &comparison.changes[..2] {
            let range = change.range.clone().unwrap();
            assert_eq!(&new[range], change.new.as_deref().unwrap());
        }
        // A tag that went from the middle of one line is told whole.
        assert_eq!(
            in_text("<p>a</p><i>gone</i><p>b</p>", "<p>a</p><p>b</p>"),
            ["line 1: <i>gone</i> > -"]
        );
        // Sentences with nothing but small words in common are one change.
        assert_eq!(
            in_text("cannot open a file", "nobody reads a manual").len(),
            1
        );
        // One JSON document in each line.
        assert_eq!(
            in_text("{\"id\":1}\n{\"id\":2}\n", "{\"id\":1}\n{\"id\":3}\n"),
            ["line 2: 2 > 3"]
        );
    }

    #[test]
    fn what_changes_by_itself_is_marked_and_not_counted() {
        const HEX: [&str; 2] = [
            "3f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c",
            "a1b2c3d4e5f60718293a4b5c6d7e8f90",
        ];
        let noise = [
            ("2026-12-23T10:00:00.123Z", "2026-12-23T10:00:05.001Z"),
            ("2026-12-23 09:59", "2026-12-24 10:00"),
            (
                "Wed, 23 Dec 2026 10:00:00 GMT",
                "Wed, 23 Dec 2026 10:00:07 GMT",
            ),
            (
                "0e5b8a6c-2f43-4c1e-9d7a-111111111111",
                "9c1d2e3f-5a6b-4c7d-8e9f-222222222222",
            ),
            (HEX[0], HEX[1]),
            (
                "kX9v2Lq8Rw4TzB7nYc3M/hJ5dF1s+aP6gE0uI2oKQ==",
                "Zt3Wm7Np1Vx5CyA9bRq2+4LsHd8G/f6JkU0eTiO3uXw==",
            ),
            (
                "SzdaLpYJElbZbUBEXdCuSDnMvVNxDOPj",
                "Qt3zC+oyn+juniEo6PHuMswz3ikG/+2x",
            ),
            (
                "CfDJ8kX9v2Lq8Rw4TzB7nYc3M5hJ5dF1s_aP6gE0uI2oKQ7mN4bV",
                "CfDJ8kX9v2Lq8Rw4TzB7Zt3Wm7Np1Vx5CyA9bRq2-4LsHd8GfJk",
            ),
        ];
        for (old, new) in noise {
            let (a, b) = (format!(r#"{{"a":"{old}"}}"#), format!(r#"{{"a":"{new}"}}"#));
            let comparison = between(&json(&a), &json(&b));
            assert_eq!((comparison.real, comparison.noise), (0, 1), "{old}");
            let page = |value: &str| format!("<i>é</i><input name='x' value='{value}'> 7");
            let (a, b) = (page(old), page(new));
            assert_eq!(
                in_text(&a, &b),
                [format!("~line 1: {old} > {new}").replace("==", "")]
            );
        }
        // In doubt it is a difference.
        for (old, new) in [
            ("1990-05-01", "1988-02-11"),
            ("10:00:00", "11:00:00"),
            ("1002", "1003"),
            ("1766480000", "1766480012"),
            ("4111111111111111", "4222222222222222"),
            ("customer-support-2024-team", "customer-billing-2025-team"),
            (
                "orderConfirmation1002Shipped",
                "orderConfirmation1003Shipped",
            ),
            // Base64 of a text, an id made just after another, a name.
            (
                "Z2lkOi8vc2hvcC9PcmRlci8xMDAyL2xpbmUvNw",
                "Z2lkOi8vc2hvcC9PcmRlci8xMDAzL2xpbmUvNw",
            ),
            (
                "eyLsnbTrpoQiOiLslajrpqzsiqQiLCJpZCI6MTAwMn0",
                "eyLsnbTrpoQiOiLrsKUiLCJpZCI6MTAwM30",
            ),
            ("65a1b2c3d4e5f60718293a4b", "65a1b2c3d4e5f60718293a4c"),
            ("iPhone15ProMax256GBBlack", "iPhone16ProMax512GBWhite"),
            (
                "Galaxy-S24-Ultra-512GB-TitaniumGray",
                "Galaxy-S25-Ultra-256GB-CobaltViolet",
            ),
            ("7-kX9v2Lq8Rw4TzB7nYc3M", "8-Zt3Wm7Np1Vx5CyA9bRq2"),
            ("kX9v2Lq8-1002-Rw4TzB7nYc3M", "Zt3Wm7Np-1003-Vx5CyA9bRq2L"),
            ("alice", HEX[0]),
            (HEX[0], "0e5b8a6c-2f43-4c1e-9d7a-111111111111"),
            ("true", "false"),
        ] {
            let field = |value: &str| json(&format!(r#"{{"a":"{value}"}}"#));
            let comparison = between(&field(old), &field(new));
            assert_eq!((comparison.real, comparison.noise), (1, 0), "{old}");
        }
        // The id beside a random value, in a path and in a name.
        let [a, b] = HEX;
        for (old, new, id) in [
            (
                format!("/u/1002/{a}.png"),
                format!("/u/1003/{b}.png"),
                "1002 > 1003",
            ),
            (format!("item-42-{a}"), format!("item-43-{b}"), "42 > 43"),
            (
                format!("orderItem_{a}"),
                format!("userItem_{a}"),
                &format!("orderItem_{a} > userItem_{a}"),
            ),
        ] {
            let told = in_text(&old, &new);
            assert_eq!(told[0], format!("line 1: {id}"));
            assert!(told[1..].iter().all(|line| line.starts_with('~')));
        }
        assert_eq!(
            in_text(
                "script-src 'nonce-kX9v2Lq8+w4TzB7nYc3M/hJ5' x",
                "script-src 'nonce-Zt3Wm7Np+Vx5CyA9bRq2/4Ls' x"
            ),
            ["~line 1: kX9v2Lq8+w4TzB7nYc3M/hJ5 > Zt3Wm7Np+Vx5CyA9bRq2/4Ls"]
        );
        // A nonce is one by its name, as short as it is: this one has two words in it.
        for (at, end) in [
            ("<a nonce=\"", "\">"),
            ("'nonce-", "'"),
            (r#"{"nonce":""#, "\""),
        ] {
            let page = |value: &str| format!("<i>é</i> {at}{value}{end}");
            assert_eq!(
                in_text(
                    &page("Rk+hello/VN/3+aZ4w9Q2="),
                    &page("7x/QqP+world/m8N2vB1sA=")
                ),
                ["~line 1: Rk+hello/VN/3+aZ4w9Q2 > 7x/QqP+world/m8N2vB1sA"]
            );
        }
        // And that of a transaction is a number.
        assert_eq!(in_text("nonce=41&a=1", "nonce=42&a=1"), ["line 1: 41 > 42"]);
        // A value with something else in it is a change as a whole.
        let field = |who: &str, at: &str| format!(r#"{{"a":"{who} at {at}"}}"#);
        let told = in_json(
            &field("alice", "2026-12-23T10:00:00Z"),
            &field("bob", "2026-12-23T10:00:05Z"),
        );
        assert!(told[0].starts_with("a: "), "{told:?}");
        // One that came has not changed by itself.
        assert_eq!(in_json("{}", &format!(r#"{{"a":"{a}"}}"#)).len(), 1);
    }

    // A sign-in can have two of them, and a check compares some ten of its answers.
    #[test]
    fn a_token_is_one_random_value_wherever_its_marks_are() {
        use rand::{Rng, SeedableRng};
        const MANY: usize = 4000;
        let mut any = rand::rngs::StdRng::seed_from_u64(7);
        let mut token = || {
            let bytes: [u8; 32] = any.gen();
            base64::prelude::BASE64_URL_SAFE_NO_PAD.encode(bytes)
        };
        let is_told = |_: &usize| {
            let [a, b] = [token(), token()].map(|it| json(&format!(r#"{{"a":"{it}"}}"#)));
            between(&a, &b).real > 0
        };
        let told = (0..MANY).filter(is_told).count();
        assert!(told * 200 < MANY, "{told} of {MANY}");
    }

    #[test]
    fn the_status_and_the_headers_are_told_by_name() {
        let headers = |lines: &[(&str, &str)], body: &str| MessageRecord {
            headers: lines
                .iter()
                .map(|(name, value)| HeaderRecord {
                    name: name.to_string(),
                    value: value.to_string(),
                })
                .collect(),
            ..json(body)
        };
        let old = headers(
            &[
                ("Date", "Wed, 23 Dec 2026 10:00:00 GMT"),
                ("X-Role", "admin"),
                ("Set-Cookie", "a=1; Path=/"),
                (
                    "Set-Cookie",
                    "sid=3f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c; HttpOnly",
                ),
                ("Vary", "Accept"),
                ("X-Request-Id", "1"),
                ("Content-Length", "7"),
                ("Server", "a"),
            ],
            r#"{"a":1}"#,
        );
        let new = headers(
            &[
                ("server", "a"),
                ("vary", "Origin"),
                ("vary", "Accept"),
                ("date", "Wed, 23 Dec 2026 10:00:09 GMT"),
                ("x-request-id", "2"),
                (
                    "set-cookie",
                    "sid=a1b2c3d4e5f60718293a4b5c6d7e8f90; HttpOnly",
                ),
                ("set-cookie", "a=2; Path=/"),
                ("content-length", "8"),
            ],
            r#"{"a":10}"#,
        );
        let answer = |status, response| Answer {
            status: Some(status),
            response: Some(response),
            trailers: &[],
        };
        let comparison = compare(answer(200, &old), answer(403, &new));
        assert_eq!(
            lines(&comparison),
            [
                ": 200 > 403",
                "vary: + > Origin",
                "~date: Wed, 23 Dec 2026 10:00:00 GMT > Wed, 23 Dec 2026 10:00:09 GMT",
                "~x-request-id: 1 > 2",
                "~set-cookie: sid=3f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c; HttpOnly > sid=a1b2c3d4e5f60718293a4b5c6d7e8f90; HttpOnly",
                "set-cookie: a=1; Path=/ > a=2; Path=/",
                "~content-length: 7 > 8",
                "X-Role: admin > -",
                "a: 1 > 10",
            ]
        );
        // With no other change of the body its length is one: a HEAD request.
        let head = |length: &str| headers(&[("Content-Length", length)], "");
        assert_eq!(told(&head("7"), &head("8")), ["Content-Length: 7 > 8"]);
        // No response at all.
        let none = compare(Answer::default(), answer(200, &json("{}")));
        assert_eq!(
            lines(&none),
            [
                ": + > 200",
                "content-type: + > application/json",
                "line 1: + > {}"
            ]
        );
    }

    #[test]
    fn a_compressed_body_is_read_and_one_in_bytes_is_told_by_its_size() {
        use flate2::{write::GzEncoder, Compression};
        use std::io::Write;
        let gzip = |body: &str| {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(body.as_bytes()).unwrap();
            let mut headers = http::HeaderMap::new();
            headers.insert("content-type", "application/json".parse().unwrap());
            headers.insert("content-encoding", "gzip".parse().unwrap());
            MessageRecord::from_headers_and_body(&headers, &encoder.finish().unwrap(), 1 << 20)
        };
        assert_eq!(told(&gzip(r#"{"a":1}"#), &gzip(r#"{"a":2}"#)), ["a: 1 > 2"]);
        // Text in EUC-KR: two syllables that are no UTF-8.
        let page = |syllable: &[u8]| {
            let body = [b"<p>".as_slice(), syllable, b" 1</p>"].concat();
            response("text/html; charset=euc-kr", body)
        };
        let (old, new) = (page(b"\xb0\xa1"), page(b"\xb3\xaa"));
        assert_eq!(old.body_encoding, crate::model::BodyEncoding::Base64);
        assert_eq!(told(&old, &new).len(), 1);
        assert!(told(&old, &old).is_empty());
        let image = |body: &[u8]| response("image/png", body);
        assert_eq!(
            told(&image(b"\x89PNG\0\x01"), &image(b"\x89PNG\0\x02\x03")),
            [": 6 bytes > 7 bytes"]
        );
        assert_eq!(
            told(&image(b"\x89PNG\0\x01"), &image(b"\x89PNG\0\x02")),
            [": 6 bytes > 6 bytes"]
        );
        assert_eq!(told(&image(b"\x89PNG\0\x01"), &json("{}")).len(), 2);
        assert!(told(&response("text/plain", ""), &response("text/plain", "")).is_empty());
        assert_eq!(
            told(&response("text/plain", ""), &response("text/plain", "a")),
            ["line 1: + > a"]
        );
    }

    #[test]
    fn a_body_that_is_cut_is_compared_as_far_as_it_goes() {
        let list = |first: &str| {
            let rows: Vec<_> = (0..100).map(|id| format!(r#"{{"id":{id}}}"#)).collect();
            format!(r#"{{"owner":"{first}","rows":[{}]}}"#, rows.join(","))
        };
        let part = |body: &str| kept("application/json", body, 300);
        let (old, new) = (part(&list("al")), part(&list("alexandra")));
        let comparison = between(&old, &new);
        assert_eq!(lines(&comparison), ["line 1: al > alexandra"]);
        assert_eq!(comparison.stopped, Some(Stopped::CutBody));
        // The end of a body that is whole is no guess.
        let whole = |body: &str| response("text/plain", body);
        assert_eq!(told(&whole("a b"), &whole("a b c")), ["line 1: + >  c"]);
        assert_eq!(between(&whole("a"), &whole("b")).stopped, None);
    }

    #[test]
    fn a_long_body_and_many_changes_end_in_time() {
        // Five MB in one line, with a change at either end.
        let list = |first: usize, last: &str| {
            let rows: Vec<_> = (first..110_000)
                .map(|id| format!(r#"{{"id":{id},"name":"somebody with a name {id}"}}"#))
                .collect();
            format!(r#"{{"rows":[{}],"last":"{last}"}}"#, rows.join(","))
        };
        let (old, new) = (list(1, "a"), list(0, "b"));
        assert!(old.len() > 5_000_000);
        assert_eq!(
            in_json(&old, &new),
            [
                r#"rows[0]: + > {"id":0,"name":"somebody with a name 0"}"#,
                r#"last: "a" > "b""#
            ]
        );
        // As text, with a character that takes two units in front.
        let (a, b) = (format!("😀{old}"), format!("😀{new}"));
        let comparison = between(&response("text/plain", &a), &response("text/plain", &b));
        assert_eq!(comparison.real, 2);
        assert_eq!(comparison.changes[1].range.as_ref().unwrap().len(), 1);
        // Nothing in common, and more changes than one answer has.
        let numbers = |from: usize| {
            let rows: Vec<_> = (from..from + 5_000).map(|id| id.to_string()).collect();
            rows
        };
        assert_eq!(
            in_text(&numbers(10_000).join("\n"), &numbers(20_000).join("\n")).len(),
            1
        );
        let many = between(
            &json(&format!("[{}]", numbers(10_000).join(","))),
            &json(&format!("[{}]", numbers(20_000).join(","))),
        );
        assert_eq!(many.changes.len(), MOST_CHANGES);
        assert_eq!(many.stopped, Some(Stopped::ManyChanges));
        // Deeper than anybody nests: compared as it is written there.
        let deep = |value: &str| format!("{}{value}{}", "[".repeat(5_000), "]".repeat(5_000));
        assert_eq!(in_json(&deep("1"), &deep("2")).len(), 1);
    }

    #[test]
    fn rows_that_differ_line_up() {
        fn diff<'a>(old: &'a str, new: &'a str) -> Vec<(&'a str, &'a str)> {
            let (a, b) = (old.as_bytes(), new.as_bytes());
            differing(a.len(), b.len(), |i, j| a[i] == b[j])
                .into_iter()
                .map(|(gone, came)| (&old[gone], &new[came]))
                .collect()
        }
        assert_eq!(diff("abcxyz", "abQcxyz"), [("", "Q")]);
        assert_eq!(diff("abcd", "xbyd"), [("a", "x"), ("c", "y")]);
        assert_eq!(diff("abc", "abc"), []);
        assert_eq!(diff("", "abc"), [("", "abc")]);
        // Every pair of short rows: what is left without the differences is one.
        let rows: Vec<String> = (0..81)
            .map(|n: usize| {
                (0..4)
                    .map(|at| ['a', 'b', 'c'][n / 3usize.pow(at) % 3])
                    .collect()
            })
            .collect();
        for old in &rows {
            for new in &rows {
                let new = &new[..3];
                let (mut a, mut b, mut i, mut j) = (String::new(), String::new(), 0, 0);
                let bytes = (old.as_bytes(), new.as_bytes());
                for (gone, came) in differing(4, 3, |i, j| bytes.0[i] == bytes.1[j]) {
                    a += &old[i..gone.start];
                    b += &new[j..came.start];
                    (i, j) = (gone.end, came.end);
                }
                assert_eq!(a + &old[i..], b + &new[j..], "{old} {new}");
            }
        }
    }

    #[test]
    fn a_text_without_its_changes_is_the_other_one_without_them() {
        let parts = [
            "a",
            "\n",
            "<",
            "3f9a8b7c6d5e4f3a2b1c",
            "a1b2c3d4e5f607182930",
        ];
        let texts: Vec<String> = (0..625)
            .map(|n: usize| (0..4).map(|at| parts[n / 5usize.pow(at) % 5]).collect())
            .collect();
        for old in &texts {
            for new in texts.iter().step_by(3) {
                let (mut a, mut b, mut i, mut j) = (String::new(), String::new(), 0, 0);
                for word in words(old, new) {
                    a += &old[i..word.old.start];
                    b += &new[j..word.new.start];
                    (i, j) = (word.old.end, word.new.end);
                }
                assert_eq!(a + &old[i..], b + &new[j..], "{old:?} {new:?}");
            }
        }
    }
}
