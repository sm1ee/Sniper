//! What a server counts the wrong ones of: a password, a PIN, a code for one time or a
//! key. A few of them lock an account or use the code up. So none is tried, whatever it
//! is called and wherever it stands, and a request whose own one was refused does not go
//! out again.

use url::Url;

use super::{
    reaches::{address, leads_to},
    *,
};
use crate::{
    access::{
        around::denies,
        verdict::{graphql_error, plain, visible},
    },
    model::HeaderRecord,
    recheck::asks_password,
};

/// How many earlier pages at an address are read for their fields.
const PAGES: usize = 3;
/// The letters of a page that says no more than what came of the request.
const SHORT: usize = 600;

/// Words in a name that is not one of a password, in whatever language. Beside the name
/// of a user a name without any of them can be one.
// shortcut: a value with mixed signs under another name is left out of a write that has
// a user in it. Add the word when somebody misses it there.
const HARMLESS: [&str; 157] = [
    "action",
    "address",
    "age",
    "agent",
    "amount",
    "app",
    "area",
    "attribute",
    "avatar",
    "back",
    "bank",
    "bio",
    "birth",
    "birthday",
    "body",
    "brand",
    "browser",
    "building",
    "business",
    "callback",
    "campaign",
    "carrier",
    "cart",
    "category",
    "channel",
    "charset",
    "city",
    "class",
    "client",
    "color",
    "colour",
    "comment",
    "company",
    "content",
    "continue",
    "country",
    "county",
    "coupon",
    "currency",
    "data",
    "date",
    "day",
    "delivery",
    "department",
    "description",
    "device",
    "direction",
    "district",
    "domain",
    "email",
    "encoding",
    "end",
    "event",
    "fax",
    "field",
    "file",
    "filter",
    "floor",
    "form",
    "format",
    "from",
    "gender",
    "goto",
    "group",
    "height",
    "host",
    "id",
    "ids",
    "image",
    "img",
    "industry",
    "interest",
    "item",
    "items",
    "job",
    "keyword",
    "kind",
    "label",
    "lang",
    "language",
    "lat",
    "level",
    "limit",
    "link",
    "list",
    "lng",
    "locale",
    "location",
    "mail",
    "memo",
    "menu",
    "message",
    "method",
    "mode",
    "model",
    "month",
    "nationality",
    "next",
    "nm",
    "note",
    "notes",
    "offset",
    "op",
    "option",
    "order",
    "organization",
    "os",
    "page",
    "path",
    "phone",
    "photo",
    "plan",
    "platform",
    "position",
    "postal",
    "postcode",
    "price",
    "product",
    "profile",
    "province",
    "quantity",
    "query",
    "question",
    "reason",
    "redirect",
    "ref",
    "referrer",
    "region",
    "remark",
    "remember",
    "return",
    "role",
    "room",
    "search",
    "section",
    "service",
    "shipping",
    "size",
    "sku",
    "sort",
    "source",
    "state",
    "status",
    "street",
    "subject",
    "submit",
    "tag",
    "tags",
    "team",
    "tel",
    "template",
    "text",
    "time",
    "timezone",
    "title",
    "version",
    "website",
];

/// What a request sends that a server counts the wrong ones of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Counted {
    pub name: String,
    /// Then the status alone says whether it was refused: the rest of the request comes
    /// after it.
    in_a_header: bool,
}

impl Counted {
    pub fn in_a_value(name: String) -> Self {
        let in_a_header = false;
        Self { name, in_a_header }
    }

    /// Why the check does not begin, where the captured one was refused.
    pub fn refuses(&self, captured: &TransactionRecord) -> Result<(), String> {
        match was_refused(captured, Some(self)) {
            false => Ok(()),
            true => Err(format!(
                "This request was refused when it was captured. Each request of the check would \
                 send its {} again, and a wrong one can lock an account.",
                self.name
            )),
        }
    }
}

/// What a request has of these, for a check that puts nothing in its place. The error is
/// why it does not begin.
pub(crate) async fn counted_in(
    session: &SessionContext,
    captured: &TransactionRecord,
    request: &EditableRequest,
) -> Result<Option<Counted>, String> {
    let fields = password_fields(session, captured).await;
    let counted = inputs(request, captured.graphql.is_some(), &fields).counted;
    if let Some(counted) = &counted {
        counted.refuses(captured)?;
    }
    Ok(counted)
}

/// Which values of a request a server counts the wrong ones of.
pub(super) struct Accounts<'a> {
    path: &'a str,
    writes: bool,
    has_a_user: bool,
    /// The fields for a password in the page that the request came from.
    fields: &'a HashSet<String>,
}

impl<'a> Accounts<'a> {
    pub(super) fn of(
        request: &'a EditableRequest,
        said: &[(String, String)],
        fields: &'a HashSet<String>,
    ) -> Self {
        Self {
            path: request.path.split(['?', '#']).next().unwrap_or_default(),
            writes: !matches!(&*request.method, "GET" | "HEAD"),
            has_a_user: said.iter().any(|(name, value)| is_a_user(name, value)),
            fields,
        }
    }

    pub(super) fn counts(&self, name: &str, value: &str) -> bool {
        // An empty field, and `"otpRequired": true`.
        if matches!(value.trim(), "" | "true" | "false" | "null") {
            return false;
        }
        let is_code = is_about_a_code(self.path) && can_be_a_code(name);
        self.fields.contains(name)
            || is_of_an_account(name)
            || is_code && !is_a_token(name)
            || self.writes && (self.can_be_a_code(name, value) || self.can_be_one(name, value))
    }

    /// Whether it can be a code for one time by its digits: `code=483920`.
    fn can_be_a_code(&self, name: &str, value: &str) -> bool {
        let its = words(last_part(name));
        let is_named = its == ["code"]
            || self.has_a_user && !its.is_empty() && its.iter().all(|it| can_be_a_code(it));
        is_named && has_digits_of_a_code(value)
    }

    /// Whether it can be a password under a name that nobody here knows, by the user
    /// beside it and by its signs.
    fn can_be_one(&self, name: &str, value: &str) -> bool {
        self.has_a_user && !is_harmless(name) && !names_the_user(name) && has_mixed_signs(value)
    }

    /// Whether the first refusal of a wrong value is the last one that it gets: a word of
    /// a language is a password too, and beside a password a wrong value can count as one.
    pub(super) fn is_wary_of(&self, input: &Input, counted: Option<&Counted>) -> bool {
        let is_beside = self.writes && self.has_a_user || counted.is_some_and(|it| !it.in_a_header);
        let can_be = !is_data(&input.value) || has_digits_of_a_code(&input.value);
        let is_known = is_harmless(&input.name) || names_the_user(&input.name);
        is_beside && can_be && input.part != Part::Path && !is_known
    }
}

/// Whether it is a password, a code or a key by its name. A token of a session or against
/// forgery locks nothing.
pub(crate) fn is_of_an_account(name: &str) -> bool {
    is_a_password(name) || is_a_code_or_key(name) && !is_a_token(name)
}

fn is_a_token(name: &str) -> bool {
    let words = words(name);
    let is_code = |it: &String| it != "token" && CODES.contains(&&**it);
    words.iter().any(|it| it == "token") && !words.iter().any(is_code)
}

fn last_part(name: &str) -> &str {
    let name = name.trim_end_matches(']');
    name.rsplit(['.', '[']).next().unwrap_or_default()
}

pub(super) fn is_harmless(name: &str) -> bool {
    let is_it = |it: &String| {
        let ends = ["date", "name", "type", "url"];
        HARMLESS.contains(&&**it) || ends.iter().any(|end| it.ends_with(end))
    };
    words(last_part(name)).iter().any(is_it)
}

/// Whether it says which user a request is about. `names_the_user` takes an ID and a name
/// too, which each thing has.
fn is_a_user(name: &str, value: &str) -> bool {
    static MAIL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[^\s@]+@[^\s@]+\.[^\s@.]+$").expect("valid"));
    const OF_ANYTHING: [&str; 11] = [
        "address",
        "handle",
        "id",
        "identifier",
        "identity",
        "j",
        "log",
        "name",
        "nm",
        "no",
        "number",
    ];
    let its = words(last_part(name));
    let is_of_a_user = its.is_empty() || its.iter().any(|it| !OF_ANYTHING.contains(&&**it));
    let is_login = its == ["id"] && value.contains(char::is_alphabetic) && !is_an_id(value);
    names_the_user(name) && (is_of_a_user || is_login) || MAIL.is_match(value.trim())
}

fn has_digits_of_a_code(value: &str) -> bool {
    (4..=8).contains(&value.len()) && value.bytes().all(|it| it.is_ascii_digit())
}

/// Whether a value has the form of an ID, a time, an address, a colour or a sentence.
fn is_data(value: &str) -> bool {
    static FORMS: LazyLock<Regex> = LazyLock::new(|| {
        let text =
            r"^\d{4}-\d\d-\d\d|^[a-z][a-z+.-]*:|^[./\\<{\[]|^[^@]+@[^@]+\.|^#[0-9a-fA-F]{3,8}$|\s";
        Regex::new(text).expect("valid")
    });
    value.is_empty() || is_an_id(value) || FORMS.is_match(value)
}

/// Whether a text is no word and no number: `s3cret`, `p%ss`, `qwrtz`.
fn has_mixed_signs(value: &str) -> bool {
    let has = |is_it: fn(char) -> bool| value.contains(is_it);
    let (letters, digits) = (has(char::is_alphabetic), has(|it| it.is_ascii_digit()));
    let signs = has(|it| it.is_ascii_punctuation() && !"-_.,:/+".contains(it));
    let is_spoken = value
        .to_lowercase()
        .contains(['a', 'e', 'i', 'o', 'u', 'y']);
    let is_mixed = letters && (digits || signs)
        || digits && signs
        || letters && value.is_ascii() && !is_spoken && value.len() > 4;
    (4..=128).contains(&value.len()) && is_mixed && !is_data(value)
}

/// What a server counts the wrong ones of that is no value to try: a number of JSON, a
/// header, a cookie, and what stands in a body that is not read.
pub(super) fn beside_the_values(
    request: &EditableRequest,
    said: Option<&[(String, String)]>,
    accounts: &Accounts,
    is_graphql: bool,
) -> Option<Counted> {
    static NAMES: LazyLock<Regex> = LazyLock::new(|| {
        let text = r#"\bname="([^"]+)"|<([\w.:-]+)|([\w.-]+)\\?["']?\s*[=:]"#;
        Regex::new(text).expect("valid")
    });
    let mut said_so = said.into_iter().flatten();
    let is_it = said_so.find(|(name, value)| accounts.counts(name, value));
    if let Some((name, _)) = is_it {
        return Some(Counted::in_a_value(name.clone()));
    }
    // An operation of GraphQL has its arguments in a text.
    if said.is_none() || is_graphql {
        let body = request.body_bytes();
        let body = String::from_utf8_lossy(&body[..body.len().min(LONGEST_BODY)]);
        let names = NAMES.captures_iter(&body);
        let names = names.filter_map(|it| (1..4).find_map(|at| it.get(at)));
        if let Some(name) = names.map(|it| it.as_str()).find(|it| is_of_an_account(it)) {
            return Some(Counted::in_a_value(name.to_string()));
        }
    }
    let name = request.headers.iter().find_map(in_a_header)?;
    let in_a_header = true;
    Some(Counted { name, in_a_header })
}

/// The name of a password, a code or a key in a header or a cookie.
fn in_a_header(header: &HeaderRecord) -> Option<String> {
    const OF_A_PASSWORD: [&str; 4] = ["basic", "digest", "negotiate", "ntlm"];
    let (name, value) = (header.name.trim(), header.value.trim());
    let is_it = match &*name.to_ascii_lowercase() {
        "authorization" => {
            let scheme = value.split(' ').next().unwrap_or_default();
            OF_A_PASSWORD.contains(&&*scheme.to_ascii_lowercase())
        }
        "cookie" => {
            let mut pairs = value.split(';').filter_map(|it| it.split_once('='));
            let named = pairs.find(|(name, value)| is_a_password(name) && !value.is_empty());
            return named.map(|(name, _)| name.trim().to_string());
        }
        _ => is_of_an_account(name) && !value.is_empty(),
    };
    is_it.then(|| name.to_string())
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

/// Whether a server took no password or code: by its status, by where it sends the
/// browser, or by what it says.
pub(super) fn was_refused(record: &TransactionRecord, counted: Option<&Counted>) -> bool {
    let status = record.status.unwrap_or_default();
    match status {
        401 | 403 | 423 | 429 => true,
        _ if counted.is_some_and(|it| it.in_a_header) => false,
        400..=499 => true,
        200..=399 => leads_back(record) || says_no(record, counted),
        _ => false,
    }
}

/// Whether it sends the browser back to the form: to the address of the request or the
/// page that it came from, to a page to sign in on, or with an error in the address. A
/// next step such as `/login/otp` is none of these.
fn leads_back(record: &TransactionRecord) -> bool {
    static BY_SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
        let text = r#"\blocation(?:\.href\s*=|\.(?:replace|assign)\s*\(|\s*=)\s*["']([^"']+)"#;
        Regex::new(text).expect("valid")
    });
    static SIGN_IN: LazyLock<Regex> = LazyLock::new(|| {
        let text = r"(?i)^(?:[a-z]+[-_])?[a-z]*(?:log|sign)[-_]?(?:in|on)(?:[-_]?(?:form|page|view))?(?:\.[a-z]+)?$";
        Regex::new(text).expect("valid")
    });
    static AN_ERROR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\berr|error|fail|invalid|incorrect|wrong|denied|locked|expired")
            .expect("valid")
    });
    let Some(own) = address(record) else {
        return false;
    };
    let by_script = || {
        let page = text(record.response.as_ref())?;
        let to = BY_SCRIPT.captures(&page)?.get(1)?.as_str().to_string();
        own.join(&to).ok()
    };
    let Some(to) = leads_to(record).map(|it| it.to).or_else(by_script) else {
        return false;
    };
    let is_page = |from: &Url| from.host_str() == to.host_str() && from.path() == to.path();
    let mut parts = to.path().split('/');
    let last = parts.rfind(|it| !it.is_empty()).unwrap_or_default();
    is_page(&own)
        || referer(record).is_some_and(|it| is_page(&it))
        || SIGN_IN.is_match(last)
        || [to.query(), to.fragment()]
            .into_iter()
            .flatten()
            .any(|it| AN_ERROR.is_match(it))
}

/// Words that say that something was not taken.
// shortcut: those of a few languages, add the ones that somebody meets.
static REFUSES: LazyLock<Regex> = LazyLock::new(|| {
    let text = "(?i)wrong|incorre|inv[aá]li|mismatch|fail|expired|locked|too[ _-]?many|try again|\
                attempt|bad[ _-]?(?:credential|login|password|pin|code)|need[ _-]?(?:login|auth)|\
                not?[ _-]?(?:valid|correct|match|found|recogni|exist|such|accept)|n.t (?:match|exist)|\
                unknown[ _-]?user|\
                틀[렸리린]|일치하지|잘못|실패|만료|잠[겼김]|초과|않습니다|않은|\
                正しくありません|一致しません|間違|誤り|失敗|無効|ロック|错误|錯誤|失败|无效|無效|不正确|不正確|过期|過期|锁定|鎖定|\
                err[oóôa][nr]|erreur|no coincide|falló|caducad|bloquead|bloqué|expir[aé]|échou|échec|\
                falsch|ungültig|fehlgeschlagen|abgelaufen|gesperrt|stimmt nicht|\
                errat[oa]|scadut|bloccat|hatal|yanl[ıi]|geçersiz|неверн|ошибк|niepraw|błęd";
    Regex::new(text).expect("valid")
});

/// Whether an answer with a good status says that nothing was taken, or is a page with
/// the same field once more.
fn says_no(record: &TransactionRecord, counted: Option<&Counted>) -> bool {
    static ALERT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\balert\s*\(\s*(?:"([^"]*)|'([^']*))|\bhistory\.(?:back|go)\b"#)
            .expect("valid")
    });
    let Some(body) = text(record.response.as_ref()) else {
        return false;
    };
    if graphql_error(record).is_some() || denies(&body) {
        return true;
    }
    if let Ok(value) = from_str::<Value>(&body) {
        return has_no(&value, 3);
    }
    let has_it = |field: &str| {
        let name = name_of(field);
        counted.is_some_and(|it| name.as_ref() == Some(&it.name))
    };
    static INPUT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)<input\b[^>]*>").expect("valid"));
    let seen = visible(&body);
    let letters = seen.chars().filter(|it| !it.is_whitespace()).count();
    let is_told = |found: regex::Captures| {
        let said = found.get(1).or(found.get(2));
        said.is_none_or(|it| REFUSES.is_match(it.as_str()))
    };
    asks_password(record)
        || INPUT.find_iter(&body).any(|it| has_it(it.as_str()))
        || letters < SHORT && REFUSES.is_match(&seen)
        || ALERT.captures_iter(&body).any(is_told)
}

/// The same of JSON, in what its fields are called and in what they say.
fn has_no(value: &Value, depth: usize) -> bool {
    const GOOD: [&str; 12] = [
        "authenticated",
        "issuccess",
        "isvalid",
        "loggedin",
        "matched",
        "matches",
        "ok",
        "succeeded",
        "success",
        "successful",
        "valid",
        "verified",
    ];
    const SAYS: [&str; 11] = [
        "code", "desc", "detail", "info", "message", "msg", "reason", "result", "state", "status",
        "title",
    ];
    let Some(fields) = value.as_object().filter(|_| depth > 0) else {
        return false;
    };
    let is_none = |value: &Value| match value {
        Value::Null | Value::Bool(false) => true,
        Value::Bool(true) => false,
        Value::Number(it) => it.as_f64() == Some(0.0),
        Value::String(it) => {
            let it = it.trim().to_ascii_lowercase();
            it.trim_matches('0').is_empty()
                || matches!(
                    &*it,
                    "false" | "n" | "no" | "none" | "null" | "ok" | "success"
                )
        }
        Value::Array(it) => it.is_empty(),
        Value::Object(it) => it.is_empty(),
    };
    fields.iter().any(|(name, value)| {
        let name = plain(name);
        if GOOD.contains(&&*name) {
            return !value.is_null()
                && !value.is_object()
                && is_none(value)
                && value != "ok"
                && value != "success";
        }
        if name.starts_with("err") || name.ends_with("error") || name.ends_with("errors") {
            return !is_none(value);
        }
        let says = SAYS.iter().any(|it| name.ends_with(it));
        match value {
            Value::String(text) if says => {
                REFUSES.is_match(text) || matches!(&**text, "error" | "ERROR" | "ng" | "NG")
            }
            Value::Number(it) if says => it.as_u64().is_some_and(|it| (400..500).contains(&it)),
            value => has_no(value, depth - 1),
        }
    })
}

#[cfg(test)]
#[path = "accounts_tests.rs"]
mod tests;
