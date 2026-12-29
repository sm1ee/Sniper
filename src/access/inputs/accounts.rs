//! What a server counts the wrong ones of: a password, a PIN, a code for one time or a
//! key. A few of them lock an account or use the code up. So none is tried, wherever it
//! stands. Whether the captured one was right is for the server to say: it gets a wrong
//! one first, and where that has the captured answer, nothing else goes out.

use url::Url;

use super::{operators::chooses, reaches::address, *};
use crate::access::verdict::visible;

/// How many earlier pages at an address are read for their fields.
const PAGES: usize = 3;
/// How deep a text of JSON is read that stands in another text.
pub(super) const DEEP: usize = 3;
/// Of so many a wrong one goes out: an account locks at three.
// shortcut: a third password or code of a request is taken for right. Ask for the
// request as it is in between when somebody meets one.
const CONTROLS: usize = 2;
/// Beside a password that somebody sets.
const NEW: &str = "again confirm confirmation new re repeat retype";
/// What a number of four to eight digits can be, beside a code.
const NUMBERS: &str = "age amount area article balance birth birthday budget count customer \
    date day end fax floor from height id invoice item length level limit max member min month \
    no offset order page phone port position postal postcode price product qty quantity room \
    score size start stock sum tax tel time to total user version weight width year zip zipcode";

/// A password, a code or a key that a request has.
#[derive(Clone, Debug)]
pub(crate) struct Secret {
    pub name: String,
    /// The request with a wrong one in its place, and what stands there in the two. None
    /// where a server says by the status that it does not take one, or takes any.
    pub wrong: Option<(EditableRequest, [String; 2])>,
}

/// Why nothing goes out, where the captured one was refused by its status, or where
/// nobody can tell.
pub(super) fn refuses(secrets: &[Secret], captured: &TransactionRecord) -> Result<(), String> {
    let Some(Secret { name, .. }) = secrets.first() else {
        return Ok(());
    };
    if matches!(captured.status, Some(401 | 403 | 423 | 429)) {
        return Err(format!(
            "This request was refused when it was captured. Each request of the check would \
             send its {name} again, and a wrong one can lock an account."
        ));
    }
    match controls(secrets).next() {
        Some(it) if measure(captured).is_none() => Err(format!(
            "This request has no captured answer, so nobody can tell whether its {} is right.",
            it.name
        )),
        _ => Ok(()),
    }
}

/// Those of which a wrong one goes out on purpose.
pub(crate) fn controls(secrets: &[Secret]) -> impl Iterator<Item = &Secret> {
    secrets
        .iter()
        .filter(|it| it.wrong.is_some())
        .take(CONTROLS)
}

/// What the dry run says of them.
pub(crate) fn wrong_ones(secrets: &[Secret]) -> impl Iterator<Item = String> + '_ {
    controls(secrets).map(|it| format!("{}: one request with a wrong one", it.name))
}

/// The captured answer, by which the ones of now are measured. A file that was brought in
/// can lack it, and a 304 has nothing of it.
pub(crate) fn measure(captured: &TransactionRecord) -> Option<Answer> {
    let its = captured.response.as_ref()?;
    let is_one = captured.status.is_some_and(|it| it != 304);
    let has_any = its.body_size > 0 || !its.headers.is_empty();
    (is_one && has_any).then(|| Arc::new(captured.clone()))
}

/// What a request has of these, for a check that puts nothing in its place. The error is
/// why it does not begin.
pub(crate) async fn secrets_in(
    session: &SessionContext,
    captured: &TransactionRecord,
    request: &EditableRequest,
) -> Result<Vec<Secret>, String> {
    let fields = password_fields(session, captured).await;
    let secrets = inputs(request, captured.graphql.is_some(), &fields).secrets;
    refuses(&secrets, captured)?;
    Ok(secrets)
}

/// Which values of a request a server counts the wrong ones of.
pub(super) struct Accounts<'a> {
    pub path: &'a str,
    pub writes: bool,
    pub has_user: bool,
    pub is_graphql: bool,
    /// The fields for a password in the page that the request came from.
    pub fields: &'a HashSet<String>,
}

impl Accounts<'_> {
    pub(super) fn counts(&self, it: &Input) -> bool {
        // An empty field, and `"otpRequired": true`.
        if matches!(it.value.trim(), "" | "true" | "false" | "null") {
            return false;
        }
        let name = it.name.to_ascii_lowercase();
        let own = name.trim_end_matches(']').rsplit(['.', '[']).next();
        let is_code = is_about_a_code(self.path) && can_be_a_code(&it.name)
            || self.has_digits(it) && own == Some("code");
        match it.part {
            Part::Path => is_about_a_code(&self.path[..it.at.start]),
            _ => {
                self.fields.contains(&it.name)
                    || is_of_an_account(&it.name)
                    || is_code && !is_a_token(&it.name)
                    || self.has_user && matches!(&*it.name, "p" | "response")
            }
        }
    }

    /// Whether it can be a code by its digits, under a name that says no other number.
    pub(super) fn has_digits(&self, it: &Input) -> bool {
        let is_one = self.writes && (4..=8).contains(&it.value.len()) && it.is_number();
        is_one && it.part != Part::Path && !has_a_word(&it.name, NUMBERS)
    }

    /// Those that a value is or has in it, each with the value where that one is wrong.
    pub(super) fn held(&self, it: &Input, deep: usize) -> Vec<Held> {
        if self.counts(it) {
            return vec![itself(it)];
        }
        if deep == 0 {
            return Vec::new();
        }
        let all = read(&it.value, self.is_graphql).into_iter();
        let all = all.flat_map(|inner| {
            let its = self.held(&inner, deep - 1).into_iter();
            its.map(move |held| Held {
                value: inner.within(&it.value, &held.value),
                ..held
            })
        });
        // Each has the whole text once more.
        all.take(MOST_VALUES).collect()
    }

    pub(super) fn secrets(
        &self,
        request: &EditableRequest,
        found: &[Input],
        signs_in: bool,
    ) -> Vec<Secret> {
        let of = |it| self.held(it, DEEP).into_iter().map(move |held| (it, held));
        let mut all: Vec<_> = found.iter().flat_map(of).take(MOST_VALUES).collect();
        // In a sign-in the one value that is not the user is one under whatever name.
        if signs_in && all.is_empty() {
            let is_one = |it: &&Input| {
                matches!(it.part, Part::Form | Part::Json)
                    && !names_the_user(&it.name)
                    && !chooses(&it.name)
                    && !is_secret(&it.name, &it.value)
                    && !matches!(&*it.value, "" | "0" | "1" | "true" | "false")
            };
            let mut ones = found.iter().filter(is_one);
            if let (Some(it), None) = (ones.next(), ones.next()) {
                all.push((it, itself(it)));
            }
        }
        // What somebody sets is right whatever it is.
        let is_old = |it: &Held| has_a_word(&it.name, "current old");
        let has_old = all.iter().any(|(_, it)| is_old(it));
        let is_new = |it: &Held| {
            let same = all.iter().filter(|(_, its)| its.texts[0] == it.texts[0]);
            is_a_password(&it.name)
                && (has_old && !is_old(it) || has_a_word(&it.name, NEW) || same.count() > 1)
        };
        let secret = |(it, held): &(&Input, Held)| Secret {
            name: held.name.clone(),
            wrong: (!is_a_key(&held.name) && !is_new(held))
                .then(|| (it.instead(request, &held.value), held.texts.clone())),
        };
        let mut secrets: Vec<_> = all.iter().map(secret).collect();
        for (of, header) in request.headers.iter().enumerate() {
            let Some((name, at)) = in_a_header(&header.name, &header.value) else {
                continue;
            };
            let wrong = at.map(|at| {
                let (mut request, was) = (request.clone(), header.value[at.clone()].to_string());
                let wrong = wrong_one(&was);
                request.headers[of].value.replace_range(at, &wrong);
                (request, [was, wrong])
            });
            secrets.push(Secret { name, wrong });
        }
        let is_one = |it: &&Input| it.part != Part::Raw && self.has_digits(it);
        secrets.extend(found.iter().find(is_one).map(|it| Secret {
            name: it.name.clone(),
            wrong: None,
        }));
        secrets
    }
}

/// One in a value.
pub(super) struct Held {
    name: String,
    /// The value where it is wrong.
    value: String,
    /// What stands in its place, and the wrong one.
    texts: [String; 2],
}

fn itself(it: &Input) -> Held {
    let wrong = wrong_one(&it.value);
    Held {
        name: it.name.clone(),
        value: wrong.clone(),
        texts: [it.value.clone(), wrong],
    }
}

/// Another text of the same length and of the same kind: a server that wants six digits
/// has other words for five or seven of them.
fn wrong_one(value: &str) -> String {
    let Some(at) = value.rfind(|it: char| it.is_ascii_alphanumeric()) else {
        return format!("{value}1");
    };
    let other = match value.as_bytes()[at] {
        b'9' => '0',
        // It can be a digit of a hash.
        b'f' | b'F' | b'z' | b'Z' => char::from(value.as_bytes()[at] - 1),
        it => char::from(it + 1),
    };
    format!("{}{other}{}", &value[..at], &value[at + 1..])
}

/// Whether it is a password, a code or a key by its name. A token of a session or against
/// forgery locks nothing.
pub(crate) fn is_of_an_account(name: &str) -> bool {
    is_a_password(name) || is_a_code_or_key(name) && !is_a_token(name)
}

fn is_a_token(name: &str) -> bool {
    let words = words(name);
    let is_code = |it: &String| it != "token" && is_a_code(it);
    words.iter().any(|it| it == "token") && !words.iter().any(is_code)
}

/// Whether it is a key of an app or a licence. That of somebody who signs in is none.
fn is_a_key(name: &str) -> bool {
    let plain = name.to_ascii_lowercase();
    let is_one = plain.ends_with("key") || plain.ends_with("secret");
    is_one && !is_a_password(name) && !plain.contains("login")
}

fn has_a_word(name: &str, of: &str) -> bool {
    let words = words(name);
    of.split(' ').any(|it| words.iter().any(|its| its == it))
}

/// The name of a password, a code or a key in a header or a cookie, and where it stands. A
/// key locks nothing, and the refusal of the others is a 401.
fn in_a_header(name: &str, value: &str) -> Option<(String, Option<Range<usize>>)> {
    const BY_STATUS: [&str; 4] = ["basic", "digest", "negotiate", "ntlm"];
    let name = name.trim();
    let whole = || {
        (
            name.to_string(),
            (!is_a_key(name)).then_some(0..value.len()),
        )
    };
    match &*name.to_ascii_lowercase() {
        "authorization" | "proxy-authorization" => {
            let scheme = value.trim().split(' ').next()?.to_ascii_lowercase();
            let is_one = BY_STATUS.contains(&&*scheme);
            is_one.then(|| (name.to_string(), None))
        }
        "cookie" => value.split(';').find_map(|pair| {
            let (name, its) = pair.split_once('=')?;
            let start = its.as_ptr() as usize - value.as_ptr() as usize;
            let is_one = is_a_password(name) && !its.is_empty();
            is_one.then(|| (name.trim().to_string(), Some(start..start + its.len())))
        }),
        _ => (is_of_an_account(name) && !value.trim().is_empty()).then(whole),
    }
}

/// Whether two answers say the same: "4 attempts left" and "3 attempts left" do, and a
/// `1` in the place of a `0` does not. None when nobody can tell.
pub(super) fn say_the_same(
    one: &TransactionRecord,
    other: &TransactionRecord,
    echo: &Regex,
) -> Option<bool> {
    static TEXTS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""(?:[^"\\]|\\.)*""#).expect("valid"));
    let plain = |text: &str, seen: &str| {
        let is_a_word = |it: char| it == ' ' || it.is_alphabetic() && !it.is_ascii();
        match seen.contains(char::is_alphabetic) && seen.contains(is_a_word) {
            true => text.replace(|it: char| it.is_ascii_digit(), ""),
            false => text.to_string(),
        }
    };
    let without = |record: &TransactionRecord| {
        let mut record = record.clone();
        let body = text(record.response.as_ref()).map(|it| without_sent(&it, echo));
        if let (Some(response), Some(body)) = (&mut record.response, body) {
            let in_a_text = |it: &regex::Captures| plain(&it[0], &it[0]);
            response.body_encoding = BodyEncoding::Utf8;
            response.body_preview = match from_str::<Value>(&body).is_ok() {
                true => TEXTS.replace_all(&body, in_a_text).into_owned(),
                false => plain(&body, visible(&body).trim()),
            };
        }
        record
    };
    let (one, other) = (without(one), without(other));
    is_like(&one, &other, echo, &Default::default(), false)
}

/// The names of the fields for a password in the page that a request came from, which its
/// `Referer` names, or in one at its own address.
pub(super) async fn password_fields(
    session: &SessionContext,
    captured: &TransactionRecord,
) -> HashSet<String> {
    let mut at = vec![captured.path.clone()];
    if let (Some(from), Some(own)) = (referer(captured), address(captured)) {
        if from.host_str() == own.host_str() && from.path() != own.path() {
            at.push(from.path().to_string());
        }
    }
    let of_these = at.into_iter().map(|path| {
        let mut record = captured.clone();
        record.path = path;
        record
    });
    let (store, of_these) = (Arc::clone(&session.store), of_these.collect::<Vec<_>>());
    let look = move || {
        let pages = of_these
            .iter()
            .flat_map(|it| store.earlier_pages(it, PAGES));
        let pages = pages.filter_map(|it| Some(it.response?.text()?.into_owned()));
        pages.flat_map(|it| fields_in(&it)).collect()
    };
    let found = tokio::task::spawn_blocking(look).await;
    found.unwrap_or_default()
}

fn fields_in(page: &str) -> Vec<String> {
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<input\b[^>]*\btype\s*=\s*["']?password\b[^>]*>"#).expect("valid")
    });
    let fields = FIELD.find_iter(page);
    fields.filter_map(|it| name_of(it.as_str())).collect()
}

fn name_of(field: &str) -> Option<String> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\sname\s*=\s*(?:"([^"]+)"|'([^']+)'|([^\s"'>]+))"#).expect("valid")
    });
    let found = NAME.captures(field)?;
    let name = (1..4).find_map(|at| found.get(at))?;
    Some(name.as_str().to_string())
}

fn referer(record: &TransactionRecord) -> Option<Url> {
    Url::parse(record.request.header_value("referer")?.trim()).ok()
}

#[cfg(test)]
#[path = "accounts_tests.rs"]
mod tests;
