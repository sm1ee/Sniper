//! Finds what signs a session in inside a text that an agent is about to read.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fmt,
    ops::Range,
    sync::LazyLock,
};

use regex::{Match, Regex};

use crate::{
    access::inputs::{is_of_an_account, uses, variables},
    model::percent_encode,
    scanner::{percent_decode, spells_letters_of_another_script},
    service_map_auth::{is_scheme, mask},
};

/// Where a text was cut.
pub const CUT: char = '…';
/// A shorter value is a word that a text can have for another reason.
pub const SHORTEST: usize = 16;
/// A password is one all the same, where its name tells it.
const SHORTEST_PASSWORD: usize = 4;
/// The one on the back of a card has three digits.
const SHORTEST_CODE: usize = 3;
/// A part of a value beside a cut is told by whole blocks of it, which lie at
/// fixed places: its first eight bytes, the next eight and so on. The agent can
/// write such a text too, and gets the same answer to a right and a wrong letter
/// until it has a whole block right.
const SHORTEST_PART: usize = 8;
type Block = [u8; SHORTEST_PART];

/// A text to look for many values in: a session can have a new cookie in every
/// response, so a value that is not here has to be told quickly.
pub struct Text<'a> {
    text: &'a str,
    /// Every eight bytes in a row.
    runs: HashSet<Block>,
    /// What lies between the cuts.
    pieces: Vec<Range<usize>>,
    /// Where a cut value has a whole block next to the cut.
    beside: HashSet<Block>,
}

/// What a block is in the values that have it.
#[derive(Clone, Copy, Default)]
struct Its {
    begins_one: bool,
    is_inside: bool,
    /// How much of a value there is behind it at most.
    behind: usize,
    /// That, where it is the last whole one.
    end: Option<usize>,
}

impl<'a> Text<'a> {
    pub fn new(text: &'a str) -> Self {
        let bytes = text.as_bytes();
        let mut pieces = Vec::new();
        let mut from = 0;
        for (at, cut) in text.match_indices(CUT) {
            pieces.push(from..at);
            from = at + cut.len();
        }
        pieces.push(from..text.len());
        let mut beside = HashSet::new();
        for (index, piece) in pieces.iter().enumerate() {
            let shown = &bytes[piece.clone()];
            for skipped in 0..SHORTEST_PART {
                let begin = shown.get(skipped..).filter(|_| index > 0);
                let end = shown.len().checked_sub(skipped);
                let end = end.filter(|_| index + 1 < pieces.len());
                beside.extend(begin.and_then(|it| it.first_chunk()));
                beside.extend(end.and_then(|end| shown[..end].last_chunk()));
            }
        }
        let runs = bytes.windows(SHORTEST_PART);
        Self {
            text,
            runs: runs.map(|run| run.try_into().expect("eight")).collect(),
            pieces,
            beside,
        }
    }

    /// Where any of many values is, and what of the text it is: a part of one has
    /// none. A list of tokens has one on each line, and to read the whole text for
    /// each of them takes minutes.
    pub fn find_all(&self, values: &HashSet<String>) -> Vec<(Range<usize>, &'a str)> {
        let bytes = self.text.as_bytes();
        let values = values.iter().map(|value| value.as_bytes());
        let values: Vec<_> = values.filter(|it| it.len() >= SHORTEST).collect();
        let mut found = Vec::new();
        let mut begin = Sorted::new(values.iter().map(|it| it.to_vec()).collect());
        for at in 0..bytes.len() {
            // Of several that begin here the longest covers the others.
            if let Some(length) = begin.whole(&bytes[at..]) {
                found.push((at..at + length, &self.text[at..at + length]));
            }
        }
        if begin.left == 0 {
            return vec![(0..self.text.len(), "")];
        }
        if self.pieces.len() > 1 {
            let mut blocks = HashMap::<Block, Its>::new();
            for value in values {
                let (whole, _) = value.as_chunks();
                for (index, block) in whole.iter().enumerate() {
                    let its = blocks.entry(*block).or_default();
                    let behind = value.len() - (index + 1) * SHORTEST_PART;
                    its.begins_one |= index == 0;
                    its.is_inside |= index > 0;
                    its.behind = its.behind.max(behind);
                    if behind < SHORTEST_PART {
                        its.end = its.end.max(Some(behind));
                    }
                }
            }
            self.find_parts(&blocks, &mut found);
        }
        found.retain(|(at, _)| !at.is_empty());
        found
    }

    /// Where a cut left a part of a value.
    fn find_parts(&self, blocks: &HashMap<Block, Its>, found: &mut Vec<(Range<usize>, &'a str)>) {
        for (index, piece) in self.pieces.iter().enumerate() {
            let shown = &self.text.as_bytes()[piece.clone()];
            let its = |at: usize| blocks.get(shown.get(at..)?.first_chunk::<SHORTEST_PART>()?);
            let is_cut = index + 1 < self.pieces.len();
            // Whether the value of a block goes on over the end of the piece.
            let goes_on = |its: &Its, end: usize| is_cut && its.behind > shown.len() - end;
            // The end of one, or its middle.
            let mut end = 0;
            for skipped in
                (0..SHORTEST_PART).filter(|at| index > 0 && its(*at).is_some_and(|it| it.is_inside))
            {
                let mut at = skipped;
                while let Some(its) = its(at) {
                    at += SHORTEST_PART;
                    end = end.max(its.end.map_or(0, |behind| at + behind));
                    if at + SHORTEST_PART > shown.len() && goes_on(its, at) {
                        end = shown.len();
                    }
                }
            }
            let end = piece.start + end.min(shown.len());
            found.push((piece.start..self.text.ceil_char_boundary(end), ""));
            // The beginning of one. By place, whether blocks alone lead to the cut.
            let mut leads = vec![false; if is_cut { shown.len() } else { 0 }];
            let mut begin = piece.end;
            for at in (0..leads.len()).rev() {
                let Some(its) = its(at) else { continue };
                let next = at + SHORTEST_PART;
                leads[at] = match next + SHORTEST_PART > shown.len() {
                    true => goes_on(its, next),
                    false => leads[next],
                };
                if leads[at] && its.begins_one {
                    begin = piece.start + at;
                }
            }
            found.push((begin..piece.end, ""));
        }
    }

    /// Whether a value is in the text. Beside a cut `find_all` has the last word.
    pub fn may_have(&self, value: &str) -> bool {
        let bytes = value.as_bytes();
        let (whole, _) = bytes.as_chunks::<SHORTEST_PART>();
        let ends = [bytes.first_chunk::<SHORTEST_PART>(), bytes.last_chunk()];
        let has = |run: Option<&Block>| run.is_some_and(|run| self.runs.contains(run));
        bytes.len() >= SHORTEST
            && (ends.into_iter().all(has) && self.text.contains(value)
                || !self.beside.is_empty() && whole.iter().any(|it| self.beside.contains(it)))
    }
}

/// Values in their order, which finds the one that a text begins with.
struct Sorted {
    values: Vec<Vec<u8>>,
    /// For each the longest other one that it begins with.
    shorter: Vec<Option<usize>>,
    begins: HashSet<Block>,
    /// How many bytes may still be compared. A page can be made of values that
    /// are all alike, which takes hours: with none left, all of it is hidden.
    left: usize,
}

impl Sorted {
    fn new(mut values: Vec<Vec<u8>>) -> Self {
        values.sort_unstable();
        let (mut shorter, mut open) = (Vec::new(), Vec::<usize>::new());
        for (index, value) in values.iter().enumerate() {
            while open
                .last()
                .is_some_and(|it| !value.starts_with(&values[*it]))
            {
                open.pop();
            }
            shorter.push(open.last().copied());
            open.push(index);
        }
        let begins = values.iter().filter_map(|it| it.first_chunk().copied());
        Self {
            begins: begins.collect(),
            shorter,
            values,
            left: 1 << 31,
        }
    }

    /// How long the longest of them is that a text begins with.
    fn whole(&mut self, text: &[u8]) -> Option<usize> {
        if !self.begins.contains(text.first_chunk::<SHORTEST_PART>()?) || self.left == 0 {
            return None;
        }
        let before = self.values.partition_point(|it| {
            self.left = self.left.saturating_sub(it.len().min(text.len()));
            **it <= *text
        });
        let mut last = before.checked_sub(1);
        while let Some(value) = last.map(|last| &self.values[last]) {
            if text.starts_with(value) {
                return Some(value.len());
            }
            self.left = self.left.saturating_sub(value.len());
            last = self.shorter[last?];
        }
        None
    }
}

/// A value as Sniper writes it in a URL or a form.
pub fn encoded(value: &str) -> String {
    percent_encode(value, |byte| {
        byte.is_ascii_alphanumeric() || b"-._~".contains(&byte)
    })
}

/// The values an agent is not shown. A text it searches is searched without
/// them: an answer that tells a right guess from a wrong one gives a value away
/// letter by letter.
#[derive(Clone, Default)]
pub struct Unseen(pub HashSet<String>);

/// A log has no value.
impl fmt::Debug for Unseen {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(to, "Unseen({})", self.0.len())
    }
}

impl Unseen {
    /// Those that a text can have.
    pub fn within(&self, text: &str) -> Self {
        let text = Text::new(text);
        let has = |value: &&String| text.may_have(value);
        Self(self.0.iter().filter(has).cloned().collect())
    }

    /// A text with zeros for what is hidden in it, so that the rest stays in
    /// its place. Its first `head` bytes are headers.
    pub fn blank(&self, text: &str, head: usize) -> String {
        let places = RefCell::new(named(text));
        for line in text[..head].lines() {
            let (name, value) = line.split_once(':').unwrap_or_default();
            mask(name, value, &|part| {
                let start = part.as_ptr() as usize - text.as_ptr() as usize;
                places.borrow_mut().push(start..start + part.len());
                String::new()
            });
        }
        let mut places = places.into_inner();
        let found = Text::new(text).find_all(&self.0);
        places.extend(found.into_iter().map(|(at, _)| at));
        let mut bytes = text.as_bytes().to_vec();
        for place in places {
            bytes[place].fill(0);
        }
        String::from_utf8(bytes).expect("whole letters")
    }

    /// The words around a place in a text, and what of them is hidden. They end
    /// before a value that they would cut, for a part of a short one is told by
    /// nothing. None when something of the place itself is hidden. `told` are the
    /// places that more than these words tell of.
    pub fn around(
        &self,
        text: &str,
        told: &[Range<usize>],
        place: Range<usize>,
        mut words: Range<usize>,
        is_head: bool,
    ) -> Option<(Range<usize>, Vec<Range<usize>>)> {
        // A value that goes on for longer is told by the cut.
        const AROUND: usize = 4 * 1024;
        let (from, to) = match is_head {
            true => (0, text.len()),
            false => (
                from_its_key(
                    text.as_bytes(),
                    text.floor_char_boundary(words.start.saturating_sub(AROUND)),
                ),
                text.ceil_char_boundary(words.end + AROUND),
            ),
        };
        let mut part = String::from_iter((from > 0).then_some(CUT));
        let skipped = part.len();
        part += &text[from..to];
        part.extend((to < text.len()).then_some(CUT));
        let head = if is_head { part.len() } else { 0 };
        let shown = self.blank(&part, head);
        let is_hidden = |at: usize| {
            let is_blank = shown.as_bytes().get(at - from + skipped) == Some(&0);
            is_blank && text.as_bytes()[at] != 0 || told.iter().any(|it| it.contains(&at))
        };
        if place.clone().any(is_hidden) {
            return None;
        }
        while words.start > from && is_hidden(words.start - 1) && is_hidden(words.start) {
            words.start += 1;
        }
        while words.end < to && is_hidden(words.end - 1) && is_hidden(words.end) {
            words.end -= 1;
        }
        let mut hidden = Vec::<Range<usize>>::new();
        for at in words.clone().filter(|at| is_hidden(*at)) {
            match hidden.last_mut().filter(|last| last.end == at) {
                Some(last) => last.end += 1,
                None => hidden.push(at..at + 1),
            }
        }
        Some((words, hidden))
    }

    /// Whether a place in a text begins or ends inside of what is hidden.
    pub fn cuts(&self, text: &str, head: usize, place: Range<usize>) -> bool {
        let shown = self.blank(text, head);
        let is_inside = |at: usize| at > 0 && shown.as_bytes()[at - 1..].starts_with(&[0, 0]);
        is_inside(place.start) || is_inside(place.end)
    }

    /// What a row says, in lowercase, without what is hidden in its path.
    pub fn row(&self, says: &str, path: &str) -> String {
        let [path, shown] = [path, &self.blank(path, 0)].map(str::to_ascii_lowercase);
        says.replacen(&path, &shown, 1)
    }

    /// Data that came on a connection. A head can begin at any line of it.
    pub fn blank_bytes(&self, bytes: &mut [u8]) {
        // As many bytes, and a letter of another script ends no value.
        let text = bytes.iter().map(|byte| match byte.is_ascii() {
            true => char::from(*byte),
            false => '\n',
        });
        let text = self.blank(&text.collect::<String>(), bytes.len());
        for (byte, shown) in bytes.iter_mut().zip(text.bytes()) {
            if shown == 0 {
                *byte = 0;
            }
        }
    }
}

/// Whether a value and a text that is looked for can lie over each other in
/// what is searched.
pub fn touches(value: &str, asked: &str) -> bool {
    let (value, asked) = (value.as_bytes(), asked.as_bytes());
    (1..value.len() + asked.len()).any(|end| {
        let skipped = asked.len().saturating_sub(end);
        let part = &value[end.saturating_sub(asked.len())..end.min(value.len())];
        part.eq_ignore_ascii_case(&asked[skipped..skipped + part.len()])
    })
}

/// A name and the sign between it and its value: `a=`, `"a":"`, `\"a\":\"`,
/// `a: `, `a[b]=`, or `a%3D` in a URL that is in another.
static FIELD: LazyLock<Regex> = LazyLock::new(|| {
    let quote = r#"((?:\\*["'])?)"#;
    let sign = format!(r"{quote}([ \t]*)([:=])([ \t]*){quote}");
    // `비번`, as it is and in a URL.
    let of_another_script =
        format!(r"(?:%(?:25)*[c-f][0-9a-f](?:%(?:25)*[89ab][0-9a-f])+|[^\x00-\x7f{CUT}])+");
    let name = format!("[a-z][a-z0-9_.$-]*|{of_another_script}");
    let field = format!(r"(?i)({name})(?:\]|%5D)?(?:{sign}|%((?:25)*)3D)");
    Regex::new(&field).expect("a valid pattern")
});
/// What stands between the parts of a list, in JSON that is in a text too.
const GAP: &str = r"(?:\s|\\+[nrt])*";
/// A header up to its value: `Cookie: `, `"Cookie": "`, `"Cookie": ["`, or the
/// two fields of a HAR file, `"name":"Cookie","value":"`.
static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    let value = r#"(?:\s*,\s*\\*"value\\*")?\s*:[ \t]*"#;
    let value = format!(r#"{value}(\[{GAP})?(\\*["'])?"#);
    let header = format!(r#"(?i)([a-z][a-z0-9_-]*)(?:\\*["'])?{value}"#);
    Regex::new(&header).expect("a valid pattern")
});
/// The name of a header and its value as code and lists of pairs have them:
/// `("Cookie", "`, `["Cookie"] = "`, `(b'cookie', b'`.
static PAIR: LazyLock<Regex> = LazyLock::new(|| {
    let between = format!(r"{GAP}(?:\]{GAP}=|,){GAP}");
    let pair = format!(r#"(?i)([a-z][a-z0-9_-]*)\\*["']{between}b?(\\*["'])"#);
    Regex::new(&pair).expect("a valid pattern")
});
/// A command, which goes on behind a backslash at the end of a line.
static CURL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bcurl(?:\.exe)?\s(?:[\\^`]\r?\n|[^\n])*").expect("a valid pattern")
});
/// The options of it that sign in, up to a quote or with their value: `-b '`,
/// `--user a:b`, `-sua:b`.
static CURL_OPTION: LazyLock<Regex> = LazyLock::new(|| {
    let option = r#"\s(?:-[a-zA-Z]*?([buU])|--(cookie|(?:proxy-)?user)\b)[ \t=]*"#;
    let value = r#"(?:[$^]?(\\*["'])|([^\s"']+))"#;
    Regex::new(&format!("{option}{value}")).expect("a valid pattern")
});
/// A field of JSON with a list of texts, up to the first of them.
static LIST: LazyLock<Regex> = LazyLock::new(|| {
    let list = format!(r#"(?i)([a-z][a-z0-9_.$-]*)\\*["'][ \t]*:[ \t]*\[{GAP}(\\*["'])"#);
    Regex::new(&list).expect("a valid pattern")
});
/// From the end of a text in a list to the next one.
static NEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r#"^\\*["']{GAP},{GAP}(\\*["'])"#)).expect("a valid pattern")
});
/// The lists of a HAR file with what was sent, up to the first of its pairs,
/// a pair of one, and the two texts of a pair.
static SENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""(cookies|queryString|params)"\s*:\s*\["#).expect("a valid pattern")
});
static SENT_PAIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^[\s,]*\{(?:[^{}"]|"(?:[^"\\]|\\.)*")*\}"#).expect("a valid pattern")
});
static SENT_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""(name|value)"\s*:\s*"((?:[^"\\]|\\.)*)""#).expect("a valid pattern")
});
/// What the name of each header has that `mask` hides the value of.
static SIGNS_IN: LazyLock<Regex> = LazyLock::new(|| {
    let words = "(?i)cookie|auth|token|secret|session|jwt|key|credential|password";
    Regex::new(words).expect("a valid pattern")
});
/// A field of a multipart form, up to its value.
static PART: LazyLock<Regex> = LazyLock::new(|| {
    let name = r#"(?i)[ ;]name=(?:\\*"([^"\\\r\n]+)\\*"|([a-z0-9_.-]+))(?:;[^\r\n]*?)?"#;
    let end = r"(?:\r?\n|\\r\\n)";
    let part = format!(r"{name}(?:{end}[a-z-]+:[^\r\n]*?)*{end}{{2}}");
    Regex::new(&part).expect("a valid pattern")
});
/// The value of an object, or of a tag, whose name is another field of it.
/// A `meta` tag calls it `content`.
static VALUE: LazyLock<Regex> = LazyLock::new(|| {
    let value = r#"(?i)[\s,{"'\\](?:value|content)\\*["']?\s*[:=]\s*((?:\\*["'])?)"#;
    Regex::new(value).expect("a valid pattern")
});
static ITS_NAME: LazyLock<Regex> = LazyLock::new(|| {
    let name = r#"(?i)[\s,{"'\\](?:name|key)\\*["']?\s*[:=]\s*\\*["']?([^\s"'\\<>{},]+)"#;
    Regex::new(name).expect("a valid pattern")
});
/// An element of XML, and what it holds.
static ELEMENT: LazyLock<Regex> = LazyLock::new(|| {
    let element = r"(?i)<(?:[a-z0-9_-]+:)?([a-z][a-z0-9_.-]*)(?:\s[^<>]*)?>([^<>…]+)(?:<|…)";
    Regex::new(element).expect("a valid pattern")
});
/// One that holds its text as it is, up to that text.
static CDATA: LazyLock<Regex> = LazyLock::new(|| {
    let element = r"(?i)<(?:[a-z0-9_-]+:)?([a-z][a-z0-9_.-]*)(?:\s[^<>]*)?>";
    Regex::new(&format!(r"{element}{GAP}<!\[CDATA\[")).expect("a valid pattern")
});
static CDATA_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\]\]>|{CUT}")).expect("a valid pattern"));
/// A field of a page in the browser, as `drive::tree` and ego lite write it.
static ON_A_PAGE: LazyLock<Regex> = LazyLock::new(|| {
    let role = "(?:textbox|searchbox|combobox|spinbutton)";
    let sign = r#"(?:@[0-9]+ = "|\[ref=[0-9]+\]: "?)"#;
    let field = format!(r#"{role} "([^"\n]+)" {sign}((?:[^"\\\n]|\\.)+)"#);
    Regex::new(&field).expect("a valid pattern")
});
/// Where that ends.
static PART_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"[\r\n{CUT}]|\\r\\n")).expect("a valid pattern"));
/// A cookie that a head sets, where it stands in a text: whatever its name is.
static SET_COOKIE: LazyLock<Regex> = LazyLock::new(|| {
    let cookie = r#"(?i)set-cookie[ \t]*:[ \t]*[^=;\s]*=([^;\s"\\]{8,})"#;
    Regex::new(cookie).expect("a valid pattern")
});
/// The end of a value in a URL that is in another, by how deep it is encoded.
static ENCODED_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("(?i)%((?:25)*)(?:26|23|3B)").expect("a valid pattern"));
/// The password in an address, such as `postgres://shop:…@db.example.com`.
static IN_ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
    let address = r#":(?:\\*/){2}[^\s/?\#"'<>@:\\]*:([^\s/?\#"'<>,\\]+)@"#;
    Regex::new(address).expect("a valid pattern")
});
/// A private key, up to where it ends or something else begins.
static PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    let begins = "-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----";
    let key = r"((?:[A-Za-z0-9+/=:,.()\s]|-[A-Za-z0-9]|\\+[nrt])*[A-Za-z0-9+/=])";
    Regex::new(&format!("{begins}{GAP}{key}")).expect("a valid pattern")
});
/// What stands beside an AWS secret key, and the runs that can be one.
static AWS_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("(?:AKIA|ASIA)[A-Z0-9]{16}|(?i:secret.{0,20}key)").expect("a valid pattern")
});
static BASE64_RUN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[A-Za-z0-9/+]{40,}").expect("a valid pattern"));

/// No server takes a longer header, and a file can be a single line.
const LONGEST: usize = 64 * 1024;
/// What is longer is no label. A body can have a name on every line and no end
/// of a value, so only this much is looked at to tell whether one is a value.
const LONGEST_LABEL: usize = 1024;
/// A quote with its backslashes, in JSON that is in a text of JSON six times.
/// Each time doubles them.
const DEEPEST: usize = 64;
/// How far beside it an AWS secret key has its id or its name.
const BESIDE: usize = 200;
/// How long an object or a tag is on either side of its value.
const OBJECT: usize = 1024;

/// Where to read a text from, to look for what is hidden from `from` on: at the
/// first line of the private key that this can be in, as no other line tells.
pub fn from_its_key(text: &[u8], from: usize) -> usize {
    const BEGINS: &[u8] = b"-----BEGIN ";
    let first = from.saturating_sub(LONGEST);
    let before = &text[first..text.len().min(from + BEGINS.len() - 1)];
    let mut places = before.windows(BEGINS.len());
    let last = places.rposition(|place| place == BEGINS);
    last.map_or(from, |last| first + last)
}

/// What `credentials` is in the options of `fetch`: no value of anybody.
pub(crate) const OF_FETCH: [&str; 3] = ["include", "omit", "same-origin"];

/// How long the value of a field is at least when it signs in, by the name of
/// the field. None for a name that says nothing of the kind.
fn shortest(its: &str, in_url: bool, after_cut: bool) -> Option<usize> {
    let name: String = its
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|letter| letter.to_ascii_lowercase())
        .collect();
    let ends = |words: &str| words.split(' ').any(|word| name.ends_with(word));
    let is = |words: &str| words.split(' ').any(|word| name == word);
    let begun = |words: &str| name.len() > 2 && words.split(' ').any(|word| word.ends_with(&name));
    if ends("password passwd passphrase pwd secret secretkey secretaccesskey privatekey")
        || is("passwordconfirm passwordconfirmation password1 password2")
    {
        Some(SHORTEST_PASSWORD)
    } else if ["csrf", "xsrf", "captcha", "turnstile"]
        .iter()
        .any(|word| name.contains(word))
        // A place in a list, and Sniper's own mark of a selection.
        || ends("pagetoken nexttoken continuationtoken selectiontoken")
    {
        None
    } else if ends("token apikey accesskey jwt sessionid sessid authorization")
        || is("sid session auth xsid xsession xauth")
        || after_cut && begun("password secret token apikey sessionid")
    {
        Some(8)
    } else if in_url && (ends("signature") || is("sig code ticket samlresponse")) {
        Some(SHORTEST)
    } else {
        // In a URL that is in another one it is encoded once more.
        let mut meant = its.to_string();
        while meant.contains('%') && percent_decode(&meant) != meant {
            meant = percent_decode(&meant);
        }
        let of_an_account = is_of_an_account(&meant).then_some(SHORTEST_CODE);
        of_an_account.or((in_url && ends("key")).then_some(SHORTEST))
    }
}

/// `?key=` and `?sortKey=` have a word, a file or a time as often as what opens something.
/// A name that says what it opens, such as `serviceKey`, counts from fewer letters on.
fn is_a_name(name: &str, shortest: usize, value: &str) -> bool {
    let is_made = |part: &str| {
        let has_a_digit = part.bytes().any(|it| it.is_ascii_digit());
        let has_a_letter = part.bytes().any(|it| it.is_ascii_alphabetic());
        part.len() >= SHORTEST || part.len() >= SHORTEST_PART && has_a_digit && has_a_letter
    };
    shortest == SHORTEST
        && name.to_ascii_lowercase().ends_with("key")
        && (value.contains(['/', '.', ':']) || !value.split(['-', '_']).any(is_made))
}

fn is_word(word: &str) -> bool {
    !word.is_empty() && word.len() < SHORTEST && word.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Whether a text is a place to fill in, or a mask.
fn is_to_fill_in(value: &str) -> bool {
    let wrapped = |open: char, close: char| value.starts_with(open) && value.ends_with(close);
    ["{{", "${", "(["].iter().any(|part| value.contains(part))
        || [('<', '>'), ('%', '%'), ('{', '}'), ('[', ']')]
            .iter()
            .any(|(open, close)| wrapped(*open, *close))
        || value.strip_prefix(['$', ':']).is_some_and(is_word)
        || value.chars().all(|mark| "*•.-_xX".contains(mark))
}

/// Whether a text under such a name is no value of it: a label, the name of a
/// field, or a place to fill in. A `password` can be one word.
pub fn says_nothing(value: &str, password: bool) -> bool {
    let value = value.trim();
    let label = value.contains(char::is_whitespace) && !value.starts_with("-----BEGIN")
        || value
            .chars()
            .any(|letter| letter.is_alphabetic() && !letter.is_ascii())
        || spells_letters_of_another_script(value);
    let words = value.contains(['_', '-', '.', '/', '+'])
        && value
            .split(['_', '-', '.', '/', '+'])
            .all(|part| part.is_empty() || is_word(part));
    if is_to_fill_in(value) || label || words || value.contains("://") {
        return true;
    }
    if !is_word(value) {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    !password
        || value.starts_with(|first: char| first.is_ascii_uppercase())
        || ["pass", "pwd", "secret", "token"]
            .iter()
            .any(|name| lower.contains(name))
        || "string text null none true false undefined required optional hidden function"
            .split(' ')
            .any(|word| word == lower)
}

/// Whether a value signs in under a name, whose shortest one is given. One that
/// was `typed` stood in a form or a URL, and nobody sends a label.
fn is_told(shortest: usize, value: &str, typed: bool) -> bool {
    let password = shortest < SHORTEST_PART;
    let counts =
        password || value.len() >= SHORTEST || !value.bytes().all(|byte| byte.is_ascii_digit());
    let nothing = match password && typed {
        true => is_to_fill_in(value),
        false => says_nothing(value, password),
    };
    value.len() >= shortest && counts && !nothing
}

/// Whether a value signs in by its name, where the two do not stand beside each
/// other in a text.
pub fn tells(name: &str, value: &str, typed: bool) -> bool {
    // `user[password]`
    let name = name.trim_end_matches(['[', ']']).rsplit('[').next();
    let name = name.unwrap_or_default();
    shortest(name, typed, false).is_some_and(|shortest| {
        value.len() > LONGEST_LABEL
            || is_told(shortest, value, typed) && !is_a_name(name, shortest, value)
    })
}

/// Whether a text looks like a credential and not like a word, a time, a count
/// or a path.
pub fn looks_random(value: &str) -> bool {
    value.len() >= SHORTEST
        && !value.starts_with('/')
        && !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || b"-:.TZ+ ".contains(&byte))
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+/_=.~:|%-".contains(&byte))
        && !says_nothing(value, false)
}

/// Whether a text is a credential where its name alone does not tell: `tokens`
/// are the words of a text too, or contracts on a chain, and what stands behind
/// `"token",` in a script is often the next name.
fn is_made(value: &str) -> bool {
    let is_contract = value.strip_prefix("0x").is_some_and(|it| it.len() == 40);
    looks_random(value)
        && !is_contract
        && value
            .split(|letter: char| !letter.is_ascii_alphanumeric())
            .any(|part| {
                let has = |is: fn(&u8) -> bool| part.as_bytes().iter().any(is);
                part.len() >= SHORTEST_PART
                    && has(u8::is_ascii_digit)
                    && has(u8::is_ascii_alphabetic)
            })
}

/// Where a text has a value whose name tells that it signs in: in a URL, a
/// form, JSON or a file of settings. Sniper may never have seen it in a header.
pub fn named(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    // Where the last long value ended, and how deep in URLs its field was if an
    // encoded sign ended it. A field in it has a part of it, and is passed over.
    let mut long = (0, None);
    // A list has the same ones in each of its parts.
    let mut names = HashMap::new();
    for field in FIELD.captures_iter(text) {
        let (all, name) = (field.get(0).expect("whole"), field.get(1).expect("a name"));
        let group = |index: usize| field.get(index).map_or("", |part| part.as_str());
        let name = without_escape(text, name.range());
        let before = &text[..name.start];
        let after_cut = before.ends_with(CUT);
        let (name_ends_quoted, spaced, sign, gap) = (group(2), group(3), group(4), group(5));
        let opened = group(6);
        let rest = &text[all.end()..];
        // Where a form or a URL has a field, and not a script a variable.
        let begins_a_field = before.is_empty()
            || before.ends_with(['?', '&', '#', ';', '\n', '\r', '"', '\'', '[', CUT])
            || ["u0026", "u003f", "u0023", "\\n", "\\r", "%5B", "%5b"]
                .iter()
                .any(|end| before.ends_with(end));
        let in_url = sign.is_empty() || sign == "=" && opened.is_empty() && begins_a_field;
        let its = (&text[name.clone()], in_url, after_cut);
        let known = names.entry(its);
        let Some(shortest) = *known.or_insert_with(|| shortest(its.0, in_url, after_cut)) else {
            continue;
        };
        let end = if !opened.is_empty() {
            // `"password="+e+"…"`: the quote ends a text, and code follows.
            let code = name_ends_quoted.is_empty()
                && (rest.starts_with(['+', ')', ',', ';', ']', '}'])
                    || rest.starts_with(".concat("));
            if opened.len() > DEEPEST {
                continue;
            }
            match quoted(rest, opened) {
                Some(end) if !code => end,
                _ => continue,
            }
        } else if sign == ":" && !name_ends_quoted.is_empty() {
            rest.find(|letter: char| !letter.is_ascii_digit())
                .unwrap_or(rest.len())
        } else if sign == ":" {
            // A line of a file of settings. A script has a comma or a brace. The
            // evidence of a finding can begin in the name: `_PASSWORD: `.
            let line = before.trim_end_matches([' ', '\t', '-', '_']);
            if !line.is_empty() && !line.ends_with('\n') {
                continue;
            }
            let end = rest.find(['\r', '\n', CUT]).unwrap_or(rest.len());
            if rest[..end].ends_with([',', ';', '{', '[', '(']) {
                continue;
            }
            end
        } else {
            // An empty value, with something else behind it.
            if spaced.is_empty() && !gap.is_empty() {
                continue;
            }
            let depth = field.get(7).map(|depth| depth.len());
            if all.end() < long.0 && depth >= long.1 {
                continue;
            }
            let ends = |letter: char| {
                letter.is_whitespace()
                    || "&;#\"'`<>\\[]{}".contains(letter)
                    || letter == CUT
                    // `;jsessionid=…?page=2`
                    || letter == '?' && before.ends_with(';')
            };
            let end = |within: &str| {
                let end = within.find(ends);
                let value = &within[..end.unwrap_or(within.len())];
                let nested = depth.and_then(|depth| {
                    ENCODED_END
                        .captures_iter(value)
                        .find(|end| end.get(1).map_or(0, |its| its.len()) <= depth)
                });
                let nested = nested.map(|it| (it.get(0).expect("whole").start(), depth));
                nested.or(end.map(|end| (end, None)))
            };
            let is_code = |value: &str| {
                value.contains('(') || !in_url && !value.bytes().any(|byte| byte.is_ascii_digit())
            };
            let near = &rest[..rest.floor_char_boundary(LONGEST_LABEL)];
            let near_end = end(near);
            if near_end.is_none() && is_code(near) {
                continue;
            }
            let (end, ended_at) = near_end.or_else(|| end(rest)).unwrap_or((rest.len(), None));
            let value = rest[..end].trim_end_matches([',', '.', ')', ':']);
            if value.len() > LONGEST_LABEL {
                long = (all.end() + value.len(), ended_at);
                found.push(all.end()..long.0);
                continue;
            }
            if is_code(value) {
                continue;
            }
            value.len()
        };
        let value = without_scheme(text, all.end()..all.end() + end);
        let mut meant = text[value.clone()].to_string();
        for _ in 0..field.get(7).map_or(1, |depth| depth.len() / 2 + 1) {
            meant = percent_decode(&meant);
        }
        let is_a_name = is_a_name(its.0, shortest, &meant);
        let shortest = match text[value.end..].starts_with(CUT) {
            true => shortest.min(SHORTEST_PART),
            false => shortest,
        };
        // A script's `;a.b=c` and `a = b` are none that was typed.
        let typed = in_url && spaced.is_empty() && !before.ends_with(';');
        let is_of_fetch = its.0 == "credentials" && OF_FETCH.contains(&&*meant);
        if is_told(shortest, &meant, typed) && !is_a_name && !is_of_fetch {
            found.push(value);
        }
    }
    // What a server writes of the fields that it got: each can be there twice.
    // One can begin in a text of another, which a site can go on with for hours:
    // when so much is read, all of the text is hidden.
    let mut left = (1 << 20) + 4 * text.len();
    let lists = LIST.captures_iter(text).map(|it| (it, true));
    let pairs = PAIR.captures_iter(text).map(|it| (it, false));
    for (it, in_list) in lists.chain(pairs) {
        let name = &it[1];
        let is_sure = in_list && shortest(name, false, false).is_some();
        // `tokens`
        let one = name
            .strip_suffix(['s', 'S'])
            .filter(|_| in_list && !is_sure);
        let Some(shortest) = shortest(one.unwrap_or(name), false, false) else {
            continue;
        };
        let password = shortest < SHORTEST_PART;
        let quote = it.get(2).expect("a quote");
        let values = in_quotes(text, quote, in_list);
        let end = values.last().map_or(quote.end(), |last| last.end);
        left = left.saturating_sub(end - quote.end());
        if left == 0 {
            return vec![0..text.len()];
        }
        let values = values.into_iter().map(|at| without_scheme(text, at));
        found.extend(values.filter(|at| {
            let value = &text[at.clone()];
            let told = is_sure || in_list && password || is_made(value);
            told && value.len() >= shortest && !says_nothing(value, password)
        }));
    }
    for part in PART.captures_iter(text) {
        let from = part.get(0).expect("whole").end();
        let rest = &text[from..];
        let end = PART_END.find(rest).map_or(rest.len(), |end| end.start());
        let name = part.get(1).or(part.get(2)).map_or("", |name| name.as_str());
        if shortest(name, true, false).is_some_and(|shortest| end >= shortest)
            && !is_to_fill_in(&rest[..end])
        {
            found.push(from..from + end);
        }
    }
    for cookie in SET_COOKIE.captures_iter(text) {
        let value = cookie.get(1).expect("a value");
        if !says_nothing(value.as_str(), false) {
            found.push(value.range());
        }
    }
    // Where the last value of a tag ends, which all that begin in it share, and
    // the last long one: a value in that is a part of it.
    let (mut tag_end, mut long) = (0, 0);
    for value in VALUE.captures_iter(text) {
        let (all, opened) = (value.get(0).expect("whole"), &value[1]);
        let from = text.floor_char_boundary(all.start().saturating_sub(OBJECT));
        let before = &text[from..=all.start()];
        let (outside, before) = before.split_at(before.rfind(['{', '<']).unwrap_or(before.len()));
        let rest = &text[all.end()..];
        let end = match (opened, before.starts_with('<')) {
            ("", true) => {
                if tag_end < all.end() {
                    let end = rest.find(|letter: char| letter.is_whitespace() || letter == '>');
                    tag_end = end.map_or(text.len(), |end| all.end() + end);
                }
                (tag_end < text.len()).then(|| tag_end - all.end())
            }
            // Code, or a number.
            ("", false) => None,
            _ if opened.len() > DEEPEST => None,
            _ => quoted(rest, opened),
        };
        let Some(end) = end.filter(|end| all.end() + end > long) else {
            continue;
        };
        let after = &rest[end..rest.ceil_char_boundary(end + OBJECT)];
        let after = &after[..after.find(['}', '>']).unwrap_or(after.len())];
        let mut names = [before, after]
            .into_iter()
            .flat_map(|part| ITS_NAME.captures_iter(part));
        // `"token":{"value":"…"}`
        let its = outside.trim_end().strip_suffix([':', '=']);
        let its = its.filter(|_| before.starts_with('{')).unwrap_or_default();
        let its = its.trim_end().trim_end_matches(['"', '\'', '\\']);
        let its = its
            .rsplit(|letter: char| !letter.is_ascii_alphanumeric() && !"_.$-".contains(letter))
            .next()
            .unwrap_or_default();
        if tells(its, &rest[..end], false) || names.any(|name| tells(&name[1], &rest[..end], false))
        {
            found.push(all.end()..all.end() + end);
            if end > LONGEST_LABEL {
                long = all.end() + end;
            }
        }
    }
    found.extend(of_graphql(text));
    let apart = ELEMENT.captures_iter(text).map(|it| (it, false));
    for (field, typed) in apart.chain(ON_A_PAGE.captures_iter(text).map(|it| (it, true))) {
        let value = field.get(2).expect("a value");
        let start = value.end() - value.as_str().trim_start().len();
        let its = value.as_str().trim();
        if tells(&field[1], its, typed) {
            found.push(start..start + its.len());
        }
    }
    // Each that begins in the text of another ends with it.
    let (mut ends, mut done) = (0, 0);
    for element in CDATA.captures_iter(text) {
        let start = element.get(0).expect("whole").end();
        if ends < start {
            let end = CDATA_END.find(&text[start..]);
            ends = end.map_or(text.len(), |end| start + end.start());
        }
        if start >= done && tells(&element[1], &text[start..ends], false) {
            found.push(start..ends);
            done = ends;
        }
    }
    for address in IN_ADDRESS.captures_iter(text) {
        let password = address.get(1).expect("a password");
        if is_told(SHORTEST_PASSWORD, password.as_str(), true) {
            found.push(password.range());
        }
    }
    for key in PRIVATE_KEY.captures_iter(text) {
        let key = key.get(1).expect("a key").range();
        if key.len() >= SHORTEST {
            found.push(key);
        }
    }
    // The end of a value whose name was cut off.
    for (at, cut) in text.match_indices(CUT) {
        let from = at + cut.len();
        let run = text[from..]
            .find(|letter: char| !letter.is_ascii_alphanumeric() && !"+_=.~%-".contains(letter));
        let run = from..run.map_or(text.len(), |end| from + end);
        if looks_random(&text[run.clone()]) {
            found.push(run);
        }
    }
    let beside: Vec<_> = AWS_KEY.find_iter(text).map(|key| key.range()).collect();
    if !beside.is_empty() {
        found.extend(
            BASE64_RUN
                .find_iter(text)
                .map(|run| run.range())
                .filter(|run| {
                    let key = &text[run.clone()];
                    let near = beside.partition_point(|it| it.end + BESIDE < run.start);
                    let mut near = beside[near..]
                        .iter()
                        .take_while(|it| it.start <= run.end + BESIDE);
                    run.len() == 40
                        && !key.bytes().all(|byte| byte.is_ascii_hexdigit())
                        && near.any(|it| it.end <= run.start || run.end <= it.start)
                }),
        );
    }
    found.sort_by_key(|at| (at.start, at.end));
    found.dedup();
    found
}

/// Where it has one in a variable of GraphQL, by what a query gives that to.
fn of_graphql(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let all = variables(text).into_iter();
    all.filter_map(|(name, at)| tells(&name, &text[at.clone()], false).then_some(at))
}

/// As `named`, for a part of a request. What stands `beside` it can have the query: that
/// is in the address, and the variables are in the body.
pub fn named_beside(text: &str, beside: &str) -> Vec<Range<usize>> {
    let mut found = named(text);
    if !beside.is_empty() {
        let (whole, from) = (format!("{beside}\n{text}"), beside.len() + 1);
        let here = of_graphql(&whole).filter(|at| at.start >= from);
        found.extend(here.map(|at| at.start - from..at.end - from));
        found.sort_by_key(|at| (at.start, at.end));
        found.dedup();
    }
    found
}

/// What a request uses a variable of GraphQL for: what each of its queries gives it to, in
/// their order, and which of its `variables` have it. Where this is the same, the value goes
/// to the same. None where nobody can tell which of the queries a value is for.
pub type Use = Option<Vec<Vec<String>>>;

/// Where such a part has the values of these variables, each with what it is used for.
pub fn uses_beside(text: &str, beside: &str) -> Vec<(Range<usize>, Use)> {
    let (whole, from) = (format!("{beside}\n{text}"), beside.len() + 1);
    let all = uses(&whole).into_iter();
    let here = all.filter(|(at, _)| at.start >= from);
    here.map(|(at, its)| (at.start - from..at.end - from, its))
        .collect()
}

/// Where a file has the value of a header that signs in. The head of a request
/// has one on each line; a log, a command or a HAR file has them anywhere.
pub fn in_headers(text: &str) -> Vec<Range<usize>> {
    let found = RefCell::new(Vec::new());
    let place = |part: &str| {
        let start = part.as_ptr() as usize - text.as_ptr() as usize;
        start..start + part.len()
    };
    let hide = |part: &str| {
        let word = part.split_whitespace().next().unwrap_or_default();
        // A log goes on behind a value, and a sentence has none.
        let part = match part.contains(char::is_whitespace) {
            true if looks_random(word) => word,
            true if !part.contains('=') => "",
            _ => part,
        };
        if !part.is_empty() {
            found.borrow_mut().push(place(part));
        }
        String::new()
    };
    let mut done = 0;
    // Whether a quote is open where the last name of a header stood.
    let (mut open, mut read) = ([false; 2], 0);
    for header in HEADER.captures_iter(text) {
        let (all, name) = (
            header.get(0).expect("whole"),
            header.get(1).expect("a name"),
        );
        let name = without_escape(text, name.range());
        let is_one = SIGNS_IN.is_match(&text[name.clone()]);
        if !is_one || all.start() < done {
            continue;
        }
        let in_list = header.get(2).is_some();
        let values = match header.get(3) {
            Some(opened) => in_quotes(text, opened, in_list),
            // It can stand in the quotes of an argument, or of a whole line.
            None => {
                for byte in text[read..name.start].bytes() {
                    match byte {
                        b'"' => open[0] ^= true,
                        b'\'' => open[1] ^= true,
                        b'\n' => open = [false; 2],
                        _ => {}
                    }
                }
                read = name.start;
                let rest = &text[all.end()..text.floor_char_boundary(all.end() + LONGEST)];
                let ends = |(at, byte): (usize, u8)| match byte {
                    b'\r' | b'\n' => true,
                    // A line that is in a text of JSON.
                    b'\\' => rest[at + 1..].starts_with(['r', 'n']),
                    b'"' => open[0],
                    b'\'' => open[1],
                    // Go prints a list without quotes.
                    b']' => in_list,
                    _ => false,
                };
                let end = rest.bytes().enumerate().position(ends);
                vec![all.end()..all.end() + end.unwrap_or(rest.len())]
            }
        };
        for value in values {
            // A line that is in a text of JSON ends so.
            let ends = ["\\r", "\\n"].map(|end| text[value.clone()].find(end));
            let length = ends.into_iter().flatten().min().unwrap_or(value.len());
            done = value.start + length;
            mask(&text[name.clone()], &text[value.start..done], &hide);
        }
    }
    for pair in PAIR.captures_iter(text) {
        let value = in_quotes(text, pair.get(2).expect("a quote"), false).remove(0);
        let value = &text[value];
        // Not the next name of a list of them.
        if SIGNS_IN.is_match(&pair[1]) && (value.contains(['=', ' ']) || looks_random(value)) {
            mask(&pair[1], value, &hide);
        }
    }
    for list in SENT.captures_iter(text) {
        let mut rest = &text[list.get(0).expect("whole").end()..];
        while let Some(pair) = SENT_PAIR.find(rest) {
            let (mut name, mut value) = ("", "");
            for part in SENT_TEXT.captures_iter(pair.as_str()) {
                let its = part.get(2).expect("a text").as_str();
                match &part[1] {
                    "name" => name = its,
                    _ => value = its,
                }
            }
            // A cookie can sign in by any name.
            let is_one = &list[1] == "cookies" && !value.is_empty();
            if is_one || tells(&percent_decode(name), value, true) {
                found.borrow_mut().push(place(value));
            }
            rest = &rest[pair.end()..];
        }
    }
    for command in CURL.find_iter(text).map(|it| it.as_str()) {
        for option in CURL_OPTION.captures_iter(command) {
            let value = match option.get(3) {
                Some(opened) => &command[in_quotes(command, opened, false).remove(0)],
                None => option[4].split("\\n").next().unwrap_or_default(),
            };
            let name = option.get(1).or(option.get(2)).expect("an option");
            // The name of a file has no `=`, and curl asks for a password that
            // is not there.
            let is_cookie = matches!(name.as_str(), "b" | "cookie");
            if is_cookie && value.contains('=') {
                mask("cookie", value, &hide);
            } else if !is_cookie && value.contains(':') {
                found.borrow_mut().push(place(value));
            }
        }
    }
    let mut found = found.into_inner();
    found.sort_by_key(|at| (at.start, at.end));
    found.dedup_by(|next, last| {
        let is_in_it = next.start < last.end;
        if is_in_it {
            last.end = last.end.max(next.end);
        }
        is_in_it
    });
    found
}

/// Where the text is that a quote opens, and in a list those after it.
fn in_quotes(text: &str, opened: Match, in_list: bool) -> Vec<Range<usize>> {
    let (mut from, mut quote, mut found) = (opened.end(), opened.as_str(), Vec::new());
    loop {
        let rest = &text[from..text.floor_char_boundary(from + LONGEST)];
        let end = quoted(rest, quote).or_else(|| rest.find('\n'));
        let end = from + end.unwrap_or(rest.len());
        found.push(from..end);
        let next = in_list.then(|| NEXT.captures(&text[end..])).flatten();
        let Some(next) = next.and_then(|next| next.get(1)) else {
            return found;
        };
        (from, quote) = (end + next.end(), next.as_str());
    }
}

/// The credential behind its scheme.
fn without_scheme(text: &str, value: Range<usize>) -> Range<usize> {
    match text[value.clone()].split_once(' ') {
        Some((scheme, credentials)) if is_scheme(scheme) => {
            value.end - credentials.len()..value.end
        }
        _ => value,
    }
}

/// A name without the end of an escape before it: `%3Fcode`, `%5Bcode`,
/// `\u0026code`, `\ncode`.
fn without_escape(text: &str, name: Range<usize>) -> Range<usize> {
    let (before, its) = (&text[..name.start], &text[name.clone()]);
    let encoded = before.strip_suffix(['3', '5']).is_some_and(|before| {
        its.starts_with(['f', 'F', 'b', 'B']) && before.trim_end_matches("25").ends_with('%')
    });
    let escape = match its.as_bytes() {
        _ if encoded => 1,
        [b'u', b'0', b'0', _, _, ..] if before.ends_with('\\') => 5,
        [b'n' | b'r' | b't', ..] if before.ends_with('\\') => 1,
        _ => 0,
    };
    name.start + escape..name.end
}

/// Where a text in quotes ends: at a quote like the one that opened it, with
/// no more backslashes before it.
fn quoted(rest: &str, opened: &str) -> Option<usize> {
    let mut escapes = 0;
    for (at, letter) in rest.char_indices() {
        if letter == '\n' {
            return None;
        }
        if letter == CUT || opened.ends_with(letter) && escapes < opened.len() {
            return Some(at - escapes);
        }
        escapes = if letter == '\\' { escapes + 1 } else { 0 };
    }
    Some(rest.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What of a text the names in it tell, by the value.
    fn told(text: &str) -> Vec<&str> {
        named(text).into_iter().map(|at| &text[at]).collect()
    }

    // Split so secret scanning does not take a test sample for a leaked key.
    const HEX: &str = "3f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c";
    const KEY: &str = concat!("PRIVATE", " KEY-----");
    const AWS: &str = concat!("wJalrXUtnFEMI/K7MDENG", "/bPxRfiCYzzzzzz1234");

    #[test]
    fn the_headers_in_a_file_are_found_wherever_they_stand() {
        for (text, values) in [
            (
                "GET / HTTP/1.1\r\nCookie: a=1; b=2\r\n\r\nCookie: c=3",
                vec!["1", "2", "3"],
            ),
            (
                "> authorization: Bearer x.y\n< set-cookie: a=1; Path=/",
                vec!["x.y", "1"],
            ),
            (
                r#"curl -H 'Cookie: a="1"; b=2' -H "X-Api-Key: k1" http://a/"#,
                vec!["\"1\"", "2", "k1"],
            ),
            (
                r#"{"Cookie": "a=1", "Accept": "*/*", "x-api-key":"k1"}"#,
                vec!["1", "k1"],
            ),
            (
                r#"{"name": "Cookie", "value": "a=\"1\"; b=2"}, {"name": "Host", "value": "a"}"#,
                vec!["\\\"1\\\"", "2"],
            ),
            (
                r#""{\"Authorization\":\"Basic YTpi\",\"a\":\"b\"}""#,
                vec!["YTpi"],
            ),
            (
                r#"{"raw":"GET / HTTP/1.1\r\nCookie: a=1\r\nHost: a\r\n"}"#,
                vec!["1"],
            ),
            (r#"{"msg":"sent Cookie: a=1","status":500}"#, vec!["1"]),
            // In a list: Go and Caddy write one, and Node for `Set-Cookie`.
            (
                r#"{"Authorization":["Bearer x.y"],"Accept":["a"],"Cookie":["a=1; b=2","c=3"]}"#,
                vec!["x.y", "1", "2", "3"],
            ),
            (
                "\"Cookie\": [\n    \"a=1\",\n    \"b=2\"\n  ],\n  \"Age\": [\n    \"5\"\n  ]",
                vec!["1", "2"],
            ),
            (
                r#""{\n  \"Set-Cookie\": [\n    \"a=1; Path=/\",\n    \"b=2\"\n  ]\n}""#,
                vec!["1", "2"],
            ),
            (
                "{ 'set-cookie': [ 'a=1; Path=/', 'b=2' ], date: 'x' }",
                vec!["1", "2"],
            ),
            (
                "map[Accept:[*/*] Authorization:[Bearer x.y] Cookie:[a=1; b=2]]",
                vec!["x.y", "1", "2"],
            ),
            (
                "http://a/ Authorization: Bearer 5f2c9a71d0e84b63aa status=500",
                vec!["5f2c9a71d0e84b63aa"],
            ),
            (
                "Authorization: Digest username=\"a\", response=\"b\"",
                vec!["username=\"a\", response=\"b\""],
            ),
            // The options of curl, on as many lines as the command has.
            (
                "curl 'http://a/' -b 'connect.sid=s%3Aq8; _app=9f' -H 'Accept: a'",
                vec!["s%3Aq8", "9f"],
            ),
            (
                "curl http://a/ \\\n  -su admin:pw \\\n  --cookie \"a=1\"\nsort -u a:b",
                vec!["admin:pw", "1"],
            ),
            (
                "curl -uadmin:pw -b cookies.txt -bc=3 -b $'d=4' --user me",
                vec!["admin:pw", "3", "4"],
            ),
            (
                r#"{"cmd":"curl --user \"a:b c\" http://a/ -b a=1\n"}"#,
                vec!["a:b c", "1"],
            ),
            // Source code, and the pairs of a list.
            (
                r#"x.setRequestHeader("Authorization", "Bearer x.y"); h['cookie'] = 'a=1'"#,
                vec!["x.y", "1"],
            ),
            (
                r#"[["Cookie","a=1; b=2"],["x-api-key","5f2c9a71d0e84b63aa"],["vary","cookie"]]"#,
                vec!["1", "2", "5f2c9a71d0e84b63aa"],
            ),
            ("[(b'authorization', b'Basic YTpi')]", vec!["YTpi"]),
            // What a HAR file has of a URL, a form and the cookies.
            (
                r#"{"queryString": [{"name":"page","value":"tk81Lmz0"}, {"name":"token","value":"tk81Lmz1"}],
                "postData":{"params":[{"name":"user","value":"Hunter"},{"value":"Hunter","name":"password"}],
                "text":""},"cookies":[],"headers":[{"name":"token2","value":"Hunter"}]}"#,
                vec!["tk81Lmz1", "Hunter"],
            ),
            (
                r#""cookies":[{"name":"a","value":"1\"]","path":"/","httpOnly":true},
                {"name":"b","value":""},{"name":"c","value":"dark"}],"name":"d","value":"2""#,
                vec!["1\\\"]", "dark"],
            ),
            (
                r#"["Cookie","Authorization","Content-Type","X-Requested-With"], ["token","a b"]"#,
                vec![],
            ),
            // What says something about one, or has no value of its own.
            (
                "Cookie: the browser keeps it. Authorization: Users need a role.",
                vec![],
            ),
            (
                "Cookie: a=[hidden by Sniper: value 1]\nAuthorization: Bearer {{token}}",
                vec![],
            ),
            ("a: b, monkey: banana, keys: 3, next_token: null", vec![]),
        ] {
            let found: Vec<_> = in_headers(text).into_iter().map(|at| &text[at]).collect();
            assert_eq!(found, values, "{text}");
        }
        // Many lines of them are read in a moment, and one long line is.
        let begun = std::time::Instant::now();
        assert_eq!(
            in_headers(&"INFO Cookie: a=1\n".repeat(120_000)).len(),
            120_000
        );
        in_headers(&"token:x,key:y ".repeat(150_000));
        assert!(begun.elapsed().as_secs() < 30, "{:?}", begun.elapsed());
    }

    #[test]
    fn a_body_that_is_made_to_take_long_is_read_in_a_moment() {
        // The names of many values, whose ends are far away or nowhere.
        const SIZE: usize = 256 * 1024;
        let many = |part: &str| part.repeat(SIZE / part.len());
        let id = concat!("AKIA", "0123456789ABCDEF ");
        let deeper = |field: &str| -> String {
            let quote = |deep| format!("{field}{}\"", "\\".repeat(deep));
            (0..700).map(quote).collect()
        };
        let begun = std::time::Instant::now();
        for text in [
            format!("{{\"password\":\"{}", many("\\")),
            deeper("token:"),
            deeper("{name=token,value="),
            many(&format!("<name=token{}", ",value=".repeat(100))),
            many("token=,"),
            many("token=://,"),
            many("a.token=(,"),
            many("token%3D"),
            many("token%3D") + "%26",
            many("token%3Dsid=("),
            many(r#"; name=\"password\"\r\n\r\n"#),
            many(r#""token":["a","#),
            format!(r#""token":[{}"#, many(r#""a","#)),
            many(id) + &many(&format!("{AWS} ")),
            many("<token><![CDATA["),
            many(r#""token","\""#),
            many("://a:b"),
            format!("://{}", many(":b@")),
            many(&format!("-----BEGIN {KEY}")),
            format!("-----BEGIN {KEY}{}", many("\\")),
            many(r#""variables":{"a":"#),
            many(r#""query":"#),
            format!(
                r#"{{"query":"{{a({})}}","variables":{{"p":[{}1]}}}}"#,
                (0..20_000)
                    .map(|it| format!("a{it}:$p,"))
                    .collect::<String>(),
                many("1,"),
            ),
        ] {
            named(&text);
            assert!(begun.elapsed().as_secs() < 90, "{}", &text[..30]);
        }
        for text in [
            many("\"token:x\","),
            many("token:x,"),
            many("token:[x,"),
            many(r"cookie: \n"),
            many("\"cookie\",\""),
            format!("curl {}", many(" -b'")),
            many(r#""cookies":[{"#),
            many(r#""params":[{"a":""#),
            format!(r#""cookies":[{}"#, many(r#"{"name":"a","value":"b"},"#)),
        ] {
            in_headers(&text);
            assert!(begun.elapsed().as_secs() < 90, "{}", &text[..30]);
        }
        // Lists that begin in one another, each of which goes on to the end.
        let lists = r"'a','a','token\':[\'a',".repeat(SIZE / 50);
        assert_eq!(named(&lists), [0..lists.len()]);
        assert!(begun.elapsed().as_secs() < 90, "{:?}", begun.elapsed());
        let lists = r#"{"token":["a1B2c3D4","e5F6g7H8"]}"#.repeat(SIZE / 50);
        assert_eq!(told(&lists).len(), 2 * (SIZE / 50));
        // All of a long value is hidden, and what comes behind it is read.
        let long = "a1B2,token=".repeat(1_000);
        let text = format!("id=1&token={long}&sid={HEX}&page=2");
        assert_eq!(told(&text), [&long, HEX]);
    }

    // Values that are all alike, and texts in which one begins at each letter.
    #[test]
    fn values_that_are_alike_are_found_in_a_moment() {
        let alike = |count: usize| "x".repeat(count);
        let nested: Vec<_> = (16..1_400).map(alike).collect();
        let long = 500_000;
        let begun = std::time::Instant::now();
        for (values, text) in [
            (vec![alike(long)], format!("…{}z", alike(long - 1))),
            (
                vec![alike(long)],
                nested.iter().map(|value| format!("…{value}")).collect(),
            ),
            (nested.clone(), alike(1 << 20)),
            (nested.clone(), format!("{}y", alike(600)).repeat(1_700)),
            (
                nested
                    .into_iter()
                    .chain([format!("y{}", alike(long))])
                    .collect(),
                format!("y{}", alike(long)).repeat(2),
            ),
        ] {
            let shown = Unseen(values.into_iter().collect()).blank(&text, 0);
            assert!(!shown.contains(&alike(16)));
            assert!(begun.elapsed().as_secs() < 90, "{:?}", begun.elapsed());
        }
    }

    #[test]
    fn a_text_is_searched_without_what_is_hidden_in_it() {
        let unseen = Unseen(HashSet::from([HEX.to_string()]));
        let zeros = "\0".repeat(HEX.len());
        let head = "Host: a\r\nCookie: a=a;b= 1 ; c={{c}}\r\nAuthorization: Bearer x\r\n";
        let text = |a: &str, one: &str, x: &str, hex: &str| {
            let head = head.replace("a=a", &format!("a={a}"));
            let head = head.replace("= 1", &format!("= {one}"));
            let head = head.replace("Bearer x", &format!("Bearer {x}"));
            format!("{head}\r\nCookie: a=a\r\n\u{ac00}{hex}\u{b098} pin=1&sid={hex}")
        };
        let shown = unseen.blank(&text("a", "1", "x", HEX), head.len());
        assert_eq!(shown, text("\0", "\0", "\0", &zeros));

        // On a connection a head can come at any place, beside other bytes.
        let mut data = [b"\xffCookie: \xfe\r\nCookie: s=1\r\n", HEX.as_bytes()].concat();
        unseen.blank_bytes(&mut data);
        let shown = b"\xffCookie: \xfe\r\nCookie: s=\0\r\n";
        assert_eq!(data, [&shown[..], zeros.as_bytes()].concat());

        let (line, at) = (format!("Set-Cookie: a={HEX}; Path=/"), 14);
        let end = at + HEX.len();
        for (place, is_cut) in [
            (at..end, false),
            (0..line.len(), false),
            (at - 2..at, false),
            (end..line.len(), false),
            (at..end - 1, true),
            (at + 1..end, true),
            (0..at + 4, true),
        ] {
            let cuts = |unseen: &Unseen| unseen.cuts(&line, line.len(), place.clone());
            assert_eq!(cuts(&unseen), is_cut, "{place:?}");
            assert_eq!(cuts(&Unseen::default()), is_cut, "{place:?}");
        }

        let says = format!("get example.com /a?sid={HEX} 200");
        let path = format!("/A?sid={HEX}");
        assert_eq!(
            unseen.row(&says, &path),
            format!("get example.com /a?sid={zeros} 200")
        );
        assert_eq!(encoded("a+b/c=.%"), "a%2Bb%2Fc%3D.%25");
    }

    #[test]
    fn a_place_is_judged_by_what_stands_around_it() {
        // Longer than what is read on either side of a place.
        let (long, words) = ("a1B2".repeat(4_000), "some words ".repeat(2_000));
        let text = format!("{words}{{\"access_token\":\"{long}\",\"user\":\"alice\"}}{words}");
        let unseen = Unseen::default();
        let shows = |part: &str| {
            let at = text.find(part).unwrap();
            let place = at..at + part.len();
            unseen
                .around(&text, &[], place.clone(), place, false)
                .is_some()
        };
        assert!(shows("some words") && shows("access_token\":\"") && shows("alice"));
        assert!(!shows("a1B2a1B2") && !shows("token\":\"a1B2"));
        // Each line of a key is short, and only its first one says what it is.
        let lines = "lQVYBGcAAAABDAC7\n".repeat(600);
        let key = format!("{words}\n-----BEGIN PGP PRIVATE KEY BLOCK-----\n\n{lines}");
        for text in [
            format!("{key}=ab3d\n-----END PGP PRIVATE KEY BLOCK-----\nsome words"),
            format!(
                "{key}\n-----END PGP PRIVATE KEY BLOCK-----\n{}",
                &words[..4_000]
            ),
        ] {
            let at = text.rfind("some words").unwrap();
            let end = text.rfind("DAC7").unwrap();
            let shown = |place: Range<usize>, words| unseen.around(&text, &[], place, words, false);
            assert!(shown(end..end + 4, end..end + 4).is_none());
            let (words, hidden) = shown(at..at + 4, at.saturating_sub(4_400)..at + 4).unwrap();
            let shown = words.filter(|at| !hidden.iter().any(|it| it.contains(at)));
            let shown: String = shown.map(|at| char::from(text.as_bytes()[at])).collect();
            assert!(!shown.contains("lQVYBG"), "{shown}");
        }
        let end = text.rfind("a1B2\"").unwrap();
        let middle = text.find(&long).unwrap() + long.len() / 2;
        for at in [end, middle] {
            let around = unseen.around(&text, &[], at..at + 4, at..at + 4, false);
            assert!(around.is_none(), "{at}");
        }
        // A short value is told by the name of its header alone.
        let head = format!("X-Note: {words}\nCookie: theme=dark");
        let at = head.len() - 4;
        let around = |place: Range<usize>| unseen.around(&head, &[], place.clone(), place, true);
        assert!(around(at..at + 2).is_none());
        assert!(around(at - 6..at).is_some());
        // The words around a place end before a value they would cut.
        let text = r#"{"password":"Vb7kQ2","a":1,"token":"Zt5mR8rr"}"#;
        let at = text.find("\"a\"").unwrap();
        for width in 1..text.len() {
            let words = at.saturating_sub(width)..(at + 3 + width).min(text.len());
            let (words, hidden) = unseen.around(text, &[], at..at + 3, words, false).unwrap();
            for place in [13..19, 36..44] {
                let is_whole = words.start <= place.start && place.end <= words.end;
                let is_out = place.end <= words.start || words.end <= place.start;
                assert!(is_whole || is_out, "{width}: {words:?}");
                assert_eq!(hidden.contains(&place), is_whole, "{width}: {hidden:?}");
            }
        }
    }

    #[test]
    fn what_is_looked_for_touches_a_value_it_can_lie_over() {
        for asked in ["4f1c", "4F1C", "=4f", "88;", "x4f1c9a88x", "f", "c9A"] {
            assert!(touches("4f1c9a88", asked), "{asked}");
        }
        for asked in ["4f1d", "orders", "=", "f4;", "x4f1c9a99x"] {
            assert!(!touches("4f1c9a88", asked), "{asked}");
        }
    }

    #[test]
    fn a_name_tells_what_signs_in() {
        for text in [
            // The query and the fragment of a URL, in it and in another one.
            "GET /cb?code=<>&state=xyz HTTP/1.1",
            "https://example.com/cb#access_token=<>&token_type=Bearer",
            "https://example.com/a;jsessionid=<>?page=2",
            "/file?X-Amz-Date=20261223T000000Z&X-Amz-Signature=<>",
            "/file?se=2026-12-23&sig=<>",
            "?next=https%3A%2F%2Fexample.com%2Fcb%3Fid_token%3D<>%26page%3D2",
            "?next=https%253A%252F%252Fexample.com%253Fcode%253D<>%2526page%253D2&q=1",
            r#"{"url":"https:\/\/example.com\/cb?id=1\u0026access_token=<>\u0026q=1"}"#,
            "<a href=\"/cb?id=1&amp;sid=<>&amp;q=1\">",
            "see https://example.com/?access_token=<>, and",
            // JSON, in JSON too, and what a script or a file writes.
            r#"{"refresh_token": "<>", "expires_in": 3600}"#,
            r#"{"body":"{\"clientSecret\":\"<>\",\"id\":1}"}"#,
            r#"{"api_key":"<>"}"#,
            r#"{"query":{"access_token":["<>"],"page":["2"]}}"#,
            r#"{"headers":{"Authorization": ["Bearer <>"], "Age": ["1"]}}"#,
            r#"{"authorization":"Bearer <>"}"#,
            "var apiKey = '<>';",
            "id: 1\nDB_PASSWORD=<>\nport: 2",
            "client_secret: <>\n",
            // As the evidence of a finding begins, which has not all of the name.
            "_PASSWORD: <>",
            // A form.
            "username=alice&password=<>&remember=1",
            "user%5Bpassword%5D=<>&x=1",
            "grant_type=password&client_secret=<>",
            "--b\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\n<>\r\n--b--",
            // The head of an answer that could not be read.
            "HTTP/1.1 302 Found\r\nno header\r\nSet-Cookie: c=<>; HttpOnly\r\nX-A: 1\r\n",
        ] {
            let text = text.replace("<>", HEX);
            assert_eq!(told(&text), [HEX], "{text}");
        }
        // A password is one however short, and in any sign.
        for (text, value) in [
            (r#"{"password":"hunter2"}"#, "hunter2"),
            (r#"{"password":"letmein"}"#, "letmein"),
            (r#"{"password":"a\"b&c d9"}"#, ""),
            (r#"{"password":"a\"b&c9","x":1}"#, r#"a\"b&c9"#),
            (r#"{"password":12345678}"#, "12345678"),
            (r#"{"password":["hunter2","hunter3"]}"#, "hunter2|hunter3"),
            ("a=1&newPassword=p%26ss1&b=2", "p%26ss1"),
        ] {
            assert_eq!(told(text).join("|"), value, "{text}");
        }
        // Nobody sends a label: in a form and in a URL a word is what was typed.
        for value in [
            "Sunshine",
            "correct-horse-battery",
            "%EB%B9%84%EB%B0%80",
            "my+pass+word",
        ] {
            for text in [
                format!("username=alice&password={value}&remember=1"),
                format!("/login?password={value}"),
            ] {
                assert_eq!(told(&text), [value], "{text}");
            }
        }
        let part =
            "--b\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nmy pass word\r\n";
        assert_eq!(told(part), ["my pass word"]);
        // In the address of a database, and a key that no name stands beside.
        for (text, value) in [
            ("url: postgres://shop:Hunter@db.example.com:5432/shop", "Hunter"),
            ("redis://:p@ss!9@cache.example.com, a@b", "p@ss!9"),
            (r#"{"db":"mysql:\/\/shop:x1y2z3@db.example.com\/shop"}"#, "x1y2z3"),
            (
                "a\n-----BEGIN RSA <KEY>\nMIIEowIBAAKCAQEA\nu1SU1LfVLPHCozMx\n-----END RSA <KEY>\nb",
                "MIIEowIBAAKCAQEA\nu1SU1LfVLPHCozMx",
            ),
            (
                r"k = '-----BEGIN <KEY>\nMIIEowIBAAKCAQEA\n-----END <KEY>'",
                "MIIEowIBAAKCAQEA",
            ),
            (
                "-----BEGIN EC <KEY>\nProc-Type: 4,ENCRYPTED\n\nMHcCAQEEIIGk…",
                "Proc-Type: 4,ENCRYPTED\n\nMHcCAQEEIIGk",
            ),
        ] {
            let text = text.replace("<KEY>", KEY);
            assert_eq!(told(&text), [value], "{text}");
        }
        // As far as a cut left it.
        let cut = format!("/cb?access_token={}…", &HEX[..12]);
        assert_eq!(told(&cut), [&HEX[..12]]);
        let cut = format!("…oken\":\"{HEX}\",\"expires_in\":3600…");
        assert_eq!(told(&cut), [HEX]);
        let cut = format!("…{}\",\"expires_in\":3600…", &HEX[4..]);
        assert_eq!(told(&cut), [&HEX[4..]]);
    }

    /// What Check inputs leaves out as a password, a code or a key stands in the path
    /// of what it finds, which the agent and a report show.
    #[test]
    fn what_a_check_leaves_out_is_hidden() {
        const VALUE: &str = "Hx7qLm92Tz";
        for name in [
            "pin",
            "otp",
            "passcode",
            "cvv",
            "userPw",
            "upw",
            "clave",
            "motdepasse",
            "kennwort",
            "mpin",
            "tpin",
            "vcode",
            "accessCode",
            "loginKey",
            "securityAnswer",
            "unlockCode",
            "recoveryPhrase",
            "licenseKey",
            "ssh_key",
            "passe",
            "parola",
            "matkhau",
            "userpass",
            "비번",
            "패스워드",
        ] {
            let encoded = encoded(name);
            for text in [
                format!("/search?q=abc&{encoded}={VALUE}"),
                format!("/search?{encoded}={VALUE}&q=abc HTTP/1.1"),
                format!(
                    "https://example.com/a?next=%2Fb%3F{}%3D{VALUE}%26q%3D1",
                    super::encoded(&encoded)
                ),
                format!(r#"{{"q":"abc","{name}":"{VALUE}"}}"#),
                format!(r#"{{"pay":"{{\"{name}\":\"{VALUE}\"}}"}}"#),
            ] {
                assert_eq!(told(&text), [VALUE], "{text}");
            }
        }
        for text in [
            "/pay?cvv=123&page=2",
            r#"{"cvv":"123"}"#,
            r#"{"cvv":123,"amount":20}"#,
        ] {
            assert_eq!(told(text), ["123"], "{text}");
        }
        for text in [
            "/map?pinned=1234&shopping=4321&zipcode=90210&errorCode=1042&keyCode=1300",
            r#"{"tokenType":"Bearer","token_count":1234,"secretName":"my-secret","pin":true}"#,
            r#"{"compass":"north","bypass":"never","code":"NOT_FOUND"}"#,
        ] {
            assert!(told(text).is_empty(), "{text}: {:?}", told(text));
        }
    }

    // An app's own header of a session, and `Sid` with a value that is as short.
    #[test]
    fn a_session_under_a_name_with_an_x_is_hidden() {
        for (name, value) in [
            ("X-Sid", "9f2c7be1a04d4c6e8b51"),
            ("X-Sid", "kq82mzpw41xt"),
            ("X-Session", "kq82mzpw41xt"),
            ("X-Auth", "ann:kq82mzpw41"),
            ("Sid", "kq82mzpw41xt"),
        ] {
            let head = format!("GET /a HTTP/1.1\r\nHost: example.com\r\n{name}: {value}\r\n\r\n");
            assert_eq!(told(&head), [value], "{head}");
        }
        for head in [
            "GET /a HTTP/1.1\r\nX-Auth: required\r\nX-Session: new-session\r\n\r\n",
            "GET /a HTTP/1.1\r\nX-Side: 9f2c7be1a04d4c6e8b51\r\nTaxAuth: kq82mzpw41xt\r\n\r\n",
        ] {
            assert!(told(head).is_empty(), "{head}: {:?}", told(head));
        }
    }

    // The link of WordPress to set a new password has it under `key`, and so have
    // others what they keep a file, a page or a word under.
    #[test]
    fn a_key_in_an_address_is_hidden_where_it_can_open_something() {
        // As services call theirs: `crtfc_key` of DART, `confmKey` of juso.go.kr.
        const NAMES: [&str; 4] = ["key", "crtfc_key", "confmKey", "partnerkey"];
        for value in [
            "9ent1FtGIrAcPd1bBr2i",
            "FtGIrAcPdbBrixQmZrQh",
            "wc_order_Ab3dE5fG7hI9j",
        ] {
            for name in NAMES {
                for text in [
                    format!("/wp-login.php?action=rp&{name}={value}&login=anna"),
                    format!("action=activate&{name}={value}"),
                ] {
                    assert_eq!(told(&text), [value], "{text}");
                }
            }
        }
        // A key that says what it is of is one with a `/` and with ten letters too.
        for value in ["Hx7qLm92Tz", "Ab3%2FdE5fG7hI9jKl1%2BmN3%3D%3D"] {
            for name in ["serviceKey", "loginKey"] {
                let text = format!("/api?{name}={value}&page=2");
                assert_eq!(told(&text), [value], "{text}");
            }
        }
        for value in [
            "price",
            "price-low-to-high-by-name",
            "iphone-15-pro-max-256gb",
            "checkout.hero2.title_long",
            "product:1234:price-list",
            "2024-12-30T10:00:00Z",
            "uploads/3f1c9a2b-7d4e-4a51-9c0e-5b7f21d3a6e8/invoice.pdf",
            "uploads%2F3f1c9a2b7d4e%2Finvoice.pdf",
        ] {
            for name in NAMES.into_iter().chain(["sortKey", "cache-key"]) {
                let text = format!("/files?{name}={value}&page=2");
                assert!(told(&text).is_empty(), "{text}: {:?}", told(&text));
            }
        }
        for text in [
            r#"{"key":"9ent1FtGIrAcPd1bBr2i","cacheKey":"9ent1FtGIrAcPd1bBr2i"}"#,
            "/files?monkey=9ent1FtGIrAcPd1&keys=9ent1FtGIrAcPd1bBr2i&key=9ent1FtGIrAcPd1",
            // Shorter than sixteen, and a name that says no key.
            "/files?wskey=w56XyZaBcDeF&appid=9ent1FtGIrAcPd1bBr2i",
        ] {
            assert!(told(text).is_empty(), "{text}: {:?}", told(text));
        }
    }

    #[test]
    fn a_name_in_another_field_tells_as_one_beside_the_value() {
        for (name, value, typed, tells) in [
            ("password", "Vb7kQ2", false, true),
            ("newPassword", "Xy9pL4sW1", false, true),
            ("user[password_confirmation]", "Vb7kQ2", true, true),
            ("tokens[token][]", "tk81Lmz0", true, true),
            ("X-Password", "correct-horse-battery", true, true),
            // A label, a place to fill in, one too short, a count, another name.
            ("password", "Password", false, false),
            ("password", "Password", true, true),
            ("password", "<password>", true, false),
            ("token", "tk81Lmz", false, false),
            ("token", "20261224", false, false),
            ("csrf_token", "tk81Lmz0", false, false),
            ("user[name]", "tk81Lmz0", true, false),
            ("password_hint", "tk81Lmz0", true, true),
            ("key", "9ent1FtGIrAcPd1bBr2i", true, true),
            ("key", "uploads/3f1c9a2b7d4e.pdf", true, false),
            ("crtfc_key", "9ent1FtGIrAcPd1bBr2i", true, true),
            ("crtfc_key", "uploads/3f1c9a2b7d4e.pdf", true, false),
            ("crtfc_key", "9ent1FtGIrAcPd1bBr2i", false, false),
            ("serviceKey", "Ab3/dE5fG7hI9jKl1+mN3==", true, true),
        ] {
            assert_eq!(super::tells(name, value, typed), tells, "{name}: {value}");
        }
        for text in [
            r#"[{"name":"user","value":"alice"},{"name":"password","value":"<>"}]"#,
            r#"[{"value":"<>","type":"text","name":"token"},{"name":"user","value":"alice"}]"#,
            r#"{ "key" : "api_key", "name" : "Key", "value" : "<>" }"#,
            r#"{"body":"{\"name\":\"password\",\"value\":\"<>\"}"}"#,
            "f({name:'password',value:'<>'})",
            "<input name=\"token\" type=hidden value=\"<>\"> <b>alice</b>",
            "<input value='<>' name='token'/>",
            "<input type=hidden name=token value=<>>",
            "<password><></password>",
            "<s:Envelope><wsse:Password Type=\"a#b\">\n <>\n</wsse:Password></s:Envelope>",
            "…<password><>…",
            "<password><![CDATA[<>]]></password>",
            "<s:Token>\n  <![CDATA[<>]]>\n</s:Token><user><![CDATA[alice]]></user>",
            "<a><![CDATA[<p>a</p><password><></password>]]></a>",
            "…<token><![CDATA[<>…",
            // The value of an object that is under the name.
            r#"{"password":{"value":"<>"},"user":{"value":"alice1234"}}"#,
            r#"{"token" : { "type": "bearer", "value": "<>" }}"#,
            r#"{"body":"{\"token\":{\"value\":\"<>\"}}"}"#,
            "f({password:{value:'<>',error:null}})",
            "--b\r\nContent-Type: text/plain\r\nContent-Disposition: form-data; name=password\r\n\r\n<>\r\n",
            "; name=\"password\"; charset=utf-8\r\nContent-Type: text/plain\r\n\r\n<>\r\n--b--",
            r#"{"body":"; name=\"token\"\r\nContent-Type: text/plain\r\n\r\n<>\r\n--b"}"#,
            "?user%5Bpassword_confirmation%5D=<>&a=1",
            "textbox \"API token\" @12 = \"<>\" required",
            "- textbox \"Your password\" [ref=24]: <>\n- button \"Save\"",
        ] {
            let text = text.replace("<>", "Vb7kQ2mZ");
            assert_eq!(told(&text), ["Vb7kQ2mZ"], "{text}");
        }
        for text in [
            r#"[{"name":"password","value":"Password"},{"name":"user","value":"Vb7kQ2mZ"}]"#,
            r#"{"name":"password","label":"x"},{"name":"user","value":"Vb7kQ2mZ"}"#,
            "f({name:'password',value:e.pass1})",
            "<input name=password type=password><input name=q value=Vb7kQ2mZ>",
            "<password>Your password</password><td>password</td><td>Vb7kQ2mZ</td>",
            "<token></token><user>Vb7kQ2mZ</user>",
            "heading \"Change password\" [ref=4]: Vb7kQ2mZ",
            "; name=\"password\"\r\n\r\n\r\nVb7kQ2mZ",
            "<password><![CDATA[Your password]]></password><q><![CDATA[Vb7kQ2mZ]]></q>",
            "<password><![CDATA[]]></password><q>Vb7kQ2mZ</q>",
            r#"{"password":{"value":""},"q":{"value":"Vb7kQ2mZ"},"token":{"id":"Vb7kQ2mZ"}}"#,
            r#"{"password":{"value":"Password","hint":"Vb7kQ2mZ"},"token":{"value":"string"}}"#,
        ] {
            assert!(told(text).is_empty(), "{text}: {:?}", told(text));
        }
    }

    /// The name of a variable of GraphQL is anybody's choice.
    #[test]
    fn a_variable_has_the_name_of_what_a_query_gives_it_to() {
        for (query, variables, hidden) in [
            (
                "mutation L($u: String!, $p: String!) { login(user: $u, password: $p) { id } }",
                r#"{"u":"alice","p":"Vb7kQ2"}"#,
                &["Vb7kQ2"][..],
            ),
            // In an object and in a list, as a number, and in a fragment.
            (
                "mutation($a: String, $b: [Int!]) { f(input: {name: \"x\", newPassword: $a, \
                 pin: [$b, 1]}) { ...G } } fragment G on M { g(token: $c) }",
                r#"{"a":"Xy9p\"L4","b": 4711, "c":"tk81Lmz0"}"#,
                &[r#"Xy9p\"L4"#, "4711", "tk81Lmz0"],
            ),
            // An object that a password is in, and a value that the query has itself.
            (
                "mutation { f(pins: $a, password: $b) }",
                r#"{"b":["Vb7kQ2",{"raw":"Xy9pL4"}]}"#,
                &["Vb7kQ2", "Xy9pL4"],
            ),
            (
                "mutation($p: String = \"Vb7kQ2\", $n: Int = 4711) { f(password: $p, year: $n) }",
                "{}",
                &["Vb7kQ2"],
            ),
            // Each of these says nothing, and the first is what the text of no query has.
            (
                "query($p: Int, $w: String = \"password: $w\") { a(page: $p) { password: b(q: $w) } }",
                r#"{"p":"Vb7kQ2","w":"Xy9pL4","password":""}"#,
                &[],
            ),
            ("password: $p", r#"{"p":"Vb7kQ2"}"#, &[]),
        ] {
            let query = serde_json::json!(query);
            let in_a_text = |it: &str| {
                let it = serde_json::json!(it).to_string();
                it[1..it.len() - 1].to_string()
            };
            for text in [
                format!(r#"{{"query":{query},"variables":{variables}}}"#),
                format!(r#"{{"document":{query},"variables":{variables}}}"#),
                format!(r#"[{{"variables" : {variables}, "operationName":"L","query" : {query}}}]"#),
                format!("POST /graphql HTTP/1.1\nhost: example.com\n\n{{\"variables\":{variables},\"query\":{query}}}\n"),
            ] {
                assert_eq!(told(&text), hidden, "{text}");
                // All of it can be a text in JSON, also in another one, or a field of a form.
                let (mut whole, mut its) = (text.clone(), hidden.to_vec().join("\n"));
                for _ in 0..2 {
                    whole = serde_json::json!({ "payload": whole }).to_string();
                    its = its.split('\n').map(in_a_text).collect::<Vec<_>>().join("\n");
                    assert_eq!(told(&whole).join("\n"), its, "{whole}");
                }
                let whole = format!("data={}", encoded(&text));
                let its: Vec<_> = hidden.iter().map(|it| encoded(it)).collect();
                assert_eq!(told(&whole), its, "{whole}");
            }
            // The variables as a text, and both in an address and in a form.
            let (asks, its) = (in_a_text(variables), query.as_str().unwrap());
            let text = format!(r#"{{"variables": "{asks}","query": {query},"a":"b"}}"#);
            let hidden_in_it: Vec<_> = hidden.iter().map(|it| in_a_text(it)).collect();
            assert_eq!(told(&text), hidden_in_it, "{text}");
            let (asks, its) = (encoded(variables), encoded(its));
            let hidden: Vec<_> = hidden.iter().map(|it| encoded(it)).collect();
            for text in [
                format!("GET /graphql?query={its}&variables={asks} HTTP/1.1\nhost: example.com\n"),
                format!("variables={asks}&operationName=L&query={}", its.replace("%20", "+")),
                // As a browser writes it, and in a text of JSON.
                format!(
                    r#"{{"url":"/graphql?a=b&query={its}","next":"/graphql?query={its}&variables={}","b":1}}"#,
                    asks.replace("%3A", ":").replace("%7B", "{").replace("%7D", "}").replace("%2C", ",")
                ),
            ] {
                // One of them has the query twice, with the value in it.
                let mut its = told(&text);
                its.dedup();
                assert_eq!(its, hidden, "{text}");
            }
        }
        // A name of its own tells as much there, and a search says nothing.
        let json = encoded(r#"{"input":{"password":"Vb7kQ2","note":"Xy9pL4"}}"#);
        let text = format!(
            "/graphql?query=mutation(%24input%3AIn)%7Ba(b%3A%24input)%7Bid%7D%7D&variables={json}"
        );
        assert_eq!(told(&text), ["Vb7kQ2"], "{text}");
        // A letter of another encoding, and a query in another one.
        let query = "mutation($p: ID) { in(password: $p) { id } }";
        let text = format!(
            "variables=%7B%22n%22%3A%22%FF%22%2C%22p%22%3A%22Vb7kQ2%22%7D&query={}",
            encoded(query)
        );
        assert_eq!(told(&text), ["Vb7kQ2"], "{text}");
        let text = format!(r#"{{"query":{{"query":"{query}","variables":{{"p":"Vb7kQ2"}}}}}}"#);
        assert_eq!(told(&text), ["Vb7kQ2"], "{text}");
        for text in [
            "/search?query=password&variables=Vb7kQ2",
            "/search?variables=%7B%22p%22%3A%22Vb7kQ2%22%7D",
        ] {
            assert!(told(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn a_name_of_many_and_one_that_is_an_argument_tell_a_credential() {
        for text in [
            r#"{"tokens":["<>"],"a":["b"]}"#,
            r#"{"refresh_tokens": [ "<>" ]}"#,
            r#"{"api_keys":["<>","string"],"passwords":["Your password"]}"#,
            r#"{"body":"{\"accessTokens\":[\"<>\"]}"}"#,
            r#"localStorage.setItem("access_token","<>")"#,
            "sessionStorage.setItem('jwt', '<>');n('theme','dark-mode-v2-default')",
            r#"document.write("<a>");s["refresh_token"] = "<>""#,
            r#"{"html":"<script>x.setItem(\"token\",\"<>\")</script>"}"#,
            "<meta name=\"api-key\" content=\"<>\"><meta name=\"theme\" content=\"dark1234\">",
            "<meta content='<>' name='access_token'/>",
        ] {
            let text = text.replace("<>", HEX);
            assert_eq!(told(&text), [HEX], "{text}");
        }
        let many = r#"{"passwords":["Vb7kQ2!x","hunter22"],"secrets":["Vb7kQ2!y"]}"#;
        assert_eq!(told(many), ["Vb7kQ2!x", "hunter22", "Vb7kQ2!y"]);
        for text in [
            // The parts of a text, contracts on a chain, places in a list.
            r#"{"tokens":["international","@@ization","2026-12-25T10:00:00Z","covid19"]}"#,
            r#"{"tokens":["0x3f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c3f9a8b7c"]}"#,
            r#"{"page_tokens":["3f9a8b7c6d5e4f3a2b1c0d9e"],"csrfTokens":["3f9a8b7c6d5e4f3a2b1c"]}"#,
            r#"{"sessions":["intro-to-fuzzing-2026","keynote"],"keys":["3f9a8b7c6d5e4f3a2b1c"]}"#,
            // JSON of a schema, and of a form with its labels.
            r#"{"type":"token","tokens":["access_token","refresh_token"],"kind":["password"]}"#,
            r#"{"type":"object","required":["username","password","password2"]}"#,
            r#"{"password":{"type":"string","minLength":8},"token":{"type":"token"}}"#,
            r#"[["password","Choose a password with 12 letters"],["token","Token from the e-mail"]]"#,
            // A page about passwords.
            "<h1>Password</h1><p>A password such as \"password\", \"hunter22\" is weak.</p>",
            "<meta name=\"password\" content=\"How to choose a password\">",
            "<meta name=\"csrf-token\" content=\"3f9a8b7c6d5e4f3a2b1c0d9e\">",
            // Scripts.
            r#"e("password","password-field-v2"),t("token","tokenizer-base-v1.2.3")"#,
            r##"$("password","#input-password-2");cn("session","mt-4 px-2")"##,
            r#"n.setItem("token",e.token),r.getItem("token"),["token","sessionId"].map(a)"#,
            r#"import("auth","https://example.com/auth/3f9a8b7c6d5e4f3a.js")"#,
        ] {
            assert!(told(text).is_empty(), "{text}: {:?}", told(text));
        }
    }

    #[test]
    fn an_aws_secret_key_is_told_by_what_is_beside_it() {
        let id = concat!("AKIA", "0123456789ABCDEF");
        for text in [
            format!("{id}:{AWS}"),
            format!("{id},example,{AWS}\n"),
            format!("Secret Access Key {AWS}."),
            format!("{AWS} beside {id}"),
        ] {
            assert_eq!(told(&text), [AWS], "{text}");
        }
        // Forty characters of another kind, and with nothing beside them.
        let hash = "3f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c3f9a8b7c";
        for text in [format!("{id} {hash}"), format!("a {AWS} b")] {
            assert!(told(&text).is_empty(), "{text}");
        }
    }

    #[test]
    fn what_no_name_tells_and_what_stands_for_a_value_stay() {
        for text in [
            "/orders?id=3f9a8b7c6d5e4f3a2b1c0d9e&page=2&q=token&token_type=Bearer",
            "/orders?csrf=3f9a8b7c6d5e4f3a2b1c0d9e&csrf_token=3f9a8b7c6d5e4f3a2b1c0d9e",
            "/orders?page_token=3f9a8b7c6d5e4f3a2b1c0d9e&next_token=3f9a8b7c6d5e4f3a2b1c",
            "/error?code=INVALID_ARGUMENT_ERROR&sid=1760000000&code=404",
            "/cb?code= HTTP/1.1",
            // Labels, a schema, names of fields.
            r#"{"password":"Password","password_confirm":"Confirm your password"}"#,
            r#"{"password":"비밀번호","token":"토큰을 입력하세요 (16자리)"}"#,
            r#"{"password":"\ube44\ubc00\ubc88\ud638"}"#,
            r#"{"password":"password","access_token":"string","secret":"true"}"#,
            r#"{"password":"login.form.password","api_key":"header"}"#,
            r#"{"type":"password","autocomplete":"new-password"}"#,
            r#"{"password":["This field is required."],"token":["Required"]}"#,
            // Empty, and a place to fill in.
            r#"{"access_token":"","password":null,"token":[],"secret":{}}"#,
            r#"{"access_token":"{{token}}","password":"<password>","token":"${token}"}"#,
            "access_token={{token}}&password=%3Cpassword%3E&client_secret=&id=1",
            r#"{"password":"********","token":"xxxx-xxxx-xxxx"}"#,
            // Code.
            "var t={password:e.password,token:t.token};n.password=r.password;f('&password='+e+'&a=1')",
            "(\"password:\"),a?t.format(\"x1y2z3\"):0",
            r#"n="?access_token=".concat(t.access_token,"&token_type=refresh_token")"#,
            r#"fetch('/a',{credentials:'include'});fetch("/b",{"credentials":"omit"})"#,
            "f('-----BEGIN <KEY>'+e+'-----END <KEY>');g('MIIEowIBAAKCAQEA')",
            "-----BEGIN PUBLIC KEY-----\nMIIEowIBAAKCAQEA\n-----END PUBLIC KEY-----",
            // An address without a password, and one to fill in.
            "http://example.com:8080/a@b http://example.com:8080, a@b http://example.com:8080?a@b",
            "ssh://git@example.com:22/a postgres://shop:${PASSWORD}@db.example.com/shop",
            // Another part of the page.
            "/orders?password=\n\nResponse 200\nhunter22",
            "…orders/2026/list-of-orders?page=2…",
            "",
        ] {
            let text = text.replace("<KEY>", KEY);
            assert!(told(&text).is_empty(), "{text}: {:?}", told(&text));
        }
    }

    #[test]
    fn a_value_is_found_whole_and_where_a_cut_goes_through_it() {
        let find = |value: &str, text: &str| {
            let values = HashSet::from([value.to_string()]);
            let (text, mut shown) = (Text::new(text), Vec::new());
            for (at, _) in text.find_all(&values) {
                assert!(text.may_have(value), "{}", text.text);
                shown.push(text.text[at].to_string());
            }
            shown.sort();
            shown.dedup();
            shown
        };
        for (text, there) in [
            ("a 0123456789abcdefghij b", &["0123456789abcdefghij"][..]),
            // Cut before its end, after its beginning, and on both sides.
            ("id=0123456789abc… b", &["0123456789abc"]),
            ("…89abcdefghij\" b", &["89abcdefghij"]),
            ("a …3456789abcdef… b", &["3456789abcdef"]),
            (
                "…6789abcdefghij 0123456789…",
                &["0123456789", "6789abcdefghij"],
            ),
            // One that is whole beside a cut, and more behind it.
            ("…0123456789abcdefghij…", &["0123456789abcdefghij"]),
            ("… 0123456789abcdefghijkl…", &["0123456789abcdefghij"]),
            // The letters beside a whole block are not compared.
            ("id=01234567xyz… b", &["01234567xyz"]),
            ("a 0123456789abc b… c", &["0123456789abc b"]),
            ("…xy89abcdefzzzz b", &["xy89abcdefzzzz"]),
            ("…xy89abcdefz…", &["xy89abcdefz"]),
            // Not a part of it, or too little to tell.
            ("a 0123456789abc b", &[]),
            ("a 0123456789abc b, c… d", &[]),
            ("id=0123… b", &[]),
            ("id=0123456789abcdex…", &[]),
            ("…abcdefghij…", &[]),
            ("…3456789abcd b", &[]),
            ("a … b", &[]),
            ("", &[]),
        ] {
            assert_eq!(find("0123456789abcdefghij", text), there, "{text}");
        }
        // A short value is a word like any other.
        assert!(!Text::new("a dark b").may_have("dark"));
        assert!(find("dark", "a dark b").is_empty());
        // Letters of more than one byte, beside a cut and in the value.
        let text = "키 비밀번호가나다라마… 끝";
        let value = "비밀번호가나다라마바사";
        assert_eq!(find(value, text), ["비밀번호가나다라마"]);
        assert_eq!(find(value, "…라마바사아 끝"), ["라마바사"]);
        assert_eq!(find(value, "…라마바자차 끝"), Vec::<String>::new());
    }
}
