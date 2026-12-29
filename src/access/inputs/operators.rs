//! Whether a value can be an operator of a document database. An app that hands on
//! the JSON that it got, or `email[$ne]=` of a form, which Express and PHP read as an
//! object, finds each row that does not have the value. What goes out is `$eq` alone,
//! which finds what the captured value does: whatever the request does, it does it to
//! no more than that.

use super::*;
use crate::access::params::ACTS;

/// The most requests for it, beside those that `MOST_FOR_A_VALUE` has room for: the
/// operator and what stands beside it, three times.
pub(super) const MOST_FOR_AN_OPERATOR: usize = 4;
/// What the answer to the value with letters behind it is told as.
pub(super) const WRONG: &str = "a wrong value";
/// Words that say that a request only reads, where they lead.
const READS: [&str; 11] = [
    "browse", "count", "exists", "fetch", "filter", "find", "get", "list", "lookup", "query",
    "search",
];
/// What a GET shows, beside all that is in the plural.
const THINGS: [&str; 12] = [
    "account", "article", "category", "customer", "detail", "info", "item", "member", "person",
    "product", "profile", "user",
];
/// Words that change or send something, or the beginning of one, beside those of `ACTS`.
const CHANGES: [&str; 98] = [
    "abandon",
    "abort",
    "accept",
    "activat",
    "allow",
    "append",
    "apply",
    "archiv",
    "assign",
    "ban",
    "block",
    "borrar",
    "charge",
    "claim",
    "clean",
    "clone",
    "complet",
    "copy",
    "deactivat",
    "deduct",
    "del",
    "demot",
    "deny",
    "deposit",
    "disabl",
    "discard",
    "dismiss",
    "duplicat",
    "edit",
    "eject",
    "elimin",
    "empty",
    "enabl",
    "enroll",
    "exec",
    "expir",
    "finish",
    "forc",
    "forget",
    "forgot",
    "freez",
    "generat",
    "grant",
    "hide",
    "import",
    "invit",
    "join",
    "kick",
    "leave",
    "lock",
    "loesch",
    "make",
    "mark",
    "merge",
    "migrat",
    "modif",
    "move",
    "mute",
    "new",
    "overwrit",
    "patch",
    "promot",
    "push",
    "put",
    "recover",
    "redeem",
    "refresh",
    "register",
    "releas",
    "renam",
    "renew",
    "reopen",
    "replac",
    "resend",
    "resolv",
    "restor",
    "retir",
    "revert",
    "rollback",
    "rotat",
    "schedul",
    "set",
    "sms",
    "supprim",
    "suspend",
    "switch",
    "sync",
    "terminat",
    "toggl",
    "trash",
    "trigger",
    "truncat",
    "unban",
    "unblock",
    "undo",
    "unlink",
    "unlock",
    "write",
];
/// The same in other letters.
const CHANGES_ABROAD: [&str; 11] = [
    "삭제",
    "차단",
    "취소",
    "탈퇴",
    "정지",
    "해지",
    "발송",
    "전송",
    "초기화",
    "削除",
    "删除",
];
/// Words that begin like one of these and are none.
const CHANGES_NOTHING: [&str; 16] = [
    "address",
    "addresses",
    "bank",
    "banks",
    "banner",
    "banners",
    "buyer",
    "buyers",
    "deliveries",
    "delivery",
    "market",
    "markets",
    "newest",
    "news",
    "payment",
    "payments",
];

impl CheckInputs {
    /// Whether an operator can go out. An app that wants a text can drop the filter for an
    /// object, and then it finds each row. So only where all that the request says is known
    /// to read, or to sign in: no list of what deletes, blocks or sends is ever complete.
    pub(super) fn takes_operators(request: &EditableRequest) -> bool {
        let (parts, Some(said)) = (parts(request), said(request)) else {
            return false;
        };
        let (signs_in, last) = (signs_in(request), parts.last());
        let is_known = match &*request.method {
            "GET" | "HEAD" => last.is_some_and(|it| shows(it)),
            "POST" => last.is_some_and(|it| looks_up(it)),
            _ => return false,
        };
        // The button of a form has a name too.
        let changes = |text: &str| {
            let is_button = |it: &str| signs_in && it == "submit";
            words_in(text).any(|it| acts(&it) && !is_button(&it))
                || CHANGES_ABROAD.iter().any(|it| text.contains(it))
        };
        let reads = |value: &str| {
            let does = words_in(value).any(|it| READS.contains(&&*it));
            does || signs_in && signs_in_on(value)
        };
        let is_who = |name: &str| signs_in && names_the_user(name);
        let is_harmless = |(name, value): &(String, String)| {
            !changes(name)
                && (says_nothing(name, value) || is_who(name) || !changes(value))
                && (!chooses(name) || reads(value))
        };
        (is_known || signs_in)
            && !parts.iter().any(|it| changes(it))
            && said.iter().all(is_harmless)
    }
}

/// Whether a request signs in with a password. Without one, whoever has the address gets
/// a link or a code.
fn signs_in(request: &EditableRequest) -> bool {
    let has_one = |said: Vec<(String, String)>| {
        let mut said = said.iter();
        said.any(|(name, value)| is_a_password(name) && !value.is_empty())
    };
    parts(request).last().is_some_and(|it| signs_in_on(it)) && said(request).is_some_and(has_one)
}

/// The parts of a path, without its IDs and what the last one is written in.
fn parts(request: &EditableRequest) -> Vec<String> {
    const KINDS: [&str; 9] = [
        ".action", ".asp", ".aspx", ".cgi", ".do", ".html", ".json", ".jsp", ".php",
    ];
    let path = request.path.split(['?', '#']).next().unwrap_or_default();
    let path = percent_decode(path);
    let path = KINDS
        .iter()
        .find_map(|it| path.strip_suffix(it))
        .unwrap_or(&path);
    // `/users/zap/12-34` ends in `zap`.
    let is_a_word = |it: &&str| it.contains(char::is_alphabetic) && !is_an_id(it);
    let parts = path.split('/').filter(is_a_word);
    parts.map(str::to_string).collect()
}

/// Each name and each value that says what a request does, beside its path. None where
/// nobody can tell what its body says.
fn said(request: &EditableRequest) -> Option<Vec<(String, String)>> {
    fn pairs(text: &str, said: &mut Vec<(String, String)>) {
        let plain = |it: &str| percent_decode(&it.replace('+', " "));
        for pair in text.split(['&', ';']) {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            said.push((plain(name), plain(value)));
        }
    }
    // The parse of a `Value` has ended at 128 levels.
    fn members(value: &Value, name: &str, said: &mut Vec<(String, String)>) {
        match value {
            Value::Array(list) => list.iter().for_each(|it| members(it, name, said)),
            Value::Object(object) => {
                for (key, value) in object {
                    let name = format!("{name}.{key}");
                    if value.is_object() || value.is_array() {
                        said.push((name.clone(), String::new()));
                    }
                    members(value, &name, said);
                }
            }
            Value::String(text) => said.push((name.to_string(), text.clone())),
            _ => said.push((name.to_string(), value.to_string())),
        }
    }
    let mut said = Vec::new();
    let whole = request.path.split('#').next().unwrap_or_default();
    pairs(whole.split_once('?').map_or("", |it| it.1), &mut said);
    let is_whole = request.body_encoding == BodyEncoding::Utf8 && !request.preview_truncated;
    match &*request.body {
        "" => {}
        body if is_whole && request.has_form_body() => pairs(body, &mut said),
        body if is_whole && request.has_json_body() => {
            members(&from_str(body).ok()?, "", &mut said);
        }
        _ => return None,
    }
    // `X-HTTP-Method-Override: DELETE`. A browser says `Sec-Fetch-Mode` of its own.
    let headers = request.headers.iter().filter(|it| chooses(&it.name));
    let headers = headers.filter(|it| !it.name.to_ascii_lowercase().starts_with("sec-"));
    said.extend(headers.map(|it| (it.name.clone(), it.value.clone())));
    Some(said)
}

fn words_in(text: &str) -> impl Iterator<Item = String> {
    // When something was made is no order to make it.
    static WHEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("(?i)(?:creat|updat|modifi|publish)ed[_-]?(?:at|on|date|time)").expect("valid")
    });
    words(&WHEN.replace_all(text, " ")).into_iter()
}

/// Whether a word can change something, by what it begins with: `deleteuser`, `removed`.
fn acts(word: &str) -> bool {
    let is_it = |it: &&str| word.starts_with(it) || it.len() > 5 && word.contains(it);
    !CHANGES_NOTHING.contains(&word) && ACTS.iter().chain(&CHANGES).any(is_it)
}

/// Whether the value of this name can be what the request does.
fn chooses(name: &str) -> bool {
    static CHOOSES: LazyLock<Regex> = LazyLock::new(|| {
        let text = "^(?:acao|accion|act|do|fn|handler|mode|op|rpc|task|verb|\
                    (?:cmd|command|func|method|oper|proc).*|(?:btn|form|soap|sub|user)?action.*)$";
        Regex::new(text).expect("valid")
    });
    words_in(name).any(|it| CHOOSES.is_match(&it))
}

/// What signs in and an ID have letters by chance, and an address is somebody's name.
fn says_nothing(name: &str, value: &str) -> bool {
    is_secret(name, value) || is_a_code_or_key(name) || is_an_id(value) || value.contains('@')
}

/// Whether the last part of a path only shows what it names: `users`, `userList`.
fn shows(part: &str) -> bool {
    let is_a_plural = |it: &str| it.len() > 3 && it.ends_with('s') && !it.ends_with("ss");
    let is_known = |it: String| {
        let it = &&*it;
        READS.contains(it) || THINGS.contains(it) || is_a_plural(it)
    };
    leads(part) || part.is_ascii() && words_in(part).all(is_known)
}

/// The same for a POST. A `todo-list` gets one more.
fn looks_up(part: &str) -> bool {
    leads(part) || shows(part) && words_in(part).last().is_some_and(|it| it == "search")
}

/// `findOrders`, and not `find-and-modify`.
fn leads(part: &str) -> bool {
    let does_more = |it: String| matches!(&*it, "and" | "or" | "then");
    let first = words_in(part).next();
    first.is_some_and(|it| READS.contains(&&*it))
        && part.is_ascii()
        && !words_in(part).any(does_more)
}

impl Input {
    /// The request with an operator in place of the value, and how that is written: the
    /// value can be long, and somebody's name.
    fn operator(
        &self,
        request: &AtOnceRequest,
        sign: &str,
        value: &str,
    ) -> (AtOnceRequest, String) {
        let mut asks = request.clone();
        let (text, at) = (self.text(&mut asks), &self.at);
        let written = match self.part {
            Part::Json => {
                let written = serde_json::json!({ sign: value }).to_string();
                text.replace_range(at.start - 1..at.end + 1, &written);
                format!("{{\"{sign}\":…}}")
            }
            _ => {
                let name = format!("[{sign}]");
                let plain = |it: u8| it.is_ascii_alphanumeric() || b"-._~".contains(&it);
                text.replace_range(at.clone(), &percent_encode(value, plain));
                let encoded = percent_encode(&name, |it| it.is_ascii_alphanumeric());
                text.insert_str(at.start - 1, &encoded);
                format!("{}{name}=…", self.name)
            }
        };
        asks.request.normalize_content_length();
        (asks, written)
    }
}

impl Run {
    /// Whether `$eq` finds with the captured value what a wrong value does not.
    pub(super) async fn operator(&mut self, asked: &mut Asked) -> Result<Option<Judged>, Ended> {
        let by_status = self.asker.by_status;
        let judged = self.equal(asked).await;
        self.asker.by_status = by_status;
        judged
    }

    async fn equal(&mut self, asked: &mut Asked) -> Result<Option<Judged>, Ended> {
        let (input, request) = (asked.input.clone(), self.plan.request.clone());
        let (word, value) = (asked.word.clone(), &input.value);
        let echo = echo(&["$zz", "$eq", &word]);
        let (attack, written) = input.operator(&request, "$eq", value);
        // An app that takes any object, or none, answers one of no database in the same way.
        let (other, _) = input.operator(&request, "$zz", value);
        let Some(shown) = self.asker.send(&attack).await? else {
            return Ok(None);
        };
        if !matches!(shown.status, Some(200..=399)) {
            return Ok(None);
        }
        let Some(wrong) = self.plain(asked).await? else {
            return Ok(None);
        };
        // Another status tells enough, whatever else changes in the page.
        if shown.status != wrong.status {
            self.asker.by_status = Some(MOVES);
        }
        if self.asker.alike(&wrong, &shown, &echo).await != Some(false) {
            return Ok(None);
        }
        let Some(other) = self.asker.send(&other).await? else {
            return Ok(None);
        };
        if self.asker.alike(&shown, &other, &echo).await != Some(false) {
            return Ok(None);
        }
        // A filter in front knows this one as well as the first, and no row has the word.
        // It goes first: every second request can have a broken server.
        let (same, _) = input.operator(&request, "$eq", &word);
        // What a page has now and then can be there twice.
        let times = if shown.status == wrong.status { 2 } else { 1 };
        for (asks, has_it) in [(&same, false), (&attack, true)].repeat(times) {
            let answer = self.asker.send(asks).await?;
            let like = match &answer {
                Some(answer) if !has_it || answer.status == shown.status => {
                    self.asker.alike(&wrong, answer, &echo).await
                }
                _ => None,
            };
            if like != Some(!has_it) {
                return Ok(Some(Judged::Unclear(self.asker.unclear())));
            }
        }
        let (severity, why) = match signs_in(&request.request) {
            true => (
                Severity::High,
                "The app hands the value to its database as it came, so an operator such \
                 as $ne signs in without it.",
            ),
            false => (
                Severity::Medium,
                "The app hands the value to its database as it came, so an operator such \
                 as $ne finds what has another value.",
            ),
        };
        let title = format!("{} takes an operator", input.name);
        let found = self.found(title, severity, why, (&written, shown), (WRONG, wrong));
        Ok(Some(found.await))
    }
}

#[cfg(test)]
#[path = "operators_tests.rs"]
mod tests;
