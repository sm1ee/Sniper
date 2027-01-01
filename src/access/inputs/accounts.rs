//! What a server counts the wrong ones of: a password, a PIN, a code for one time or a
//! key. A few of them lock an account or use the code up. So none is tried, wherever it
//! stands, and nothing goes out with another one than the captured one. Whether that is
//! still right the person says, by a yes of its own, and then the server.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use url::{Position, Url};

use super::{moves::leads_to, operators::chooses, reaches::address, *};
use crate::{
    model::HeaderRecord, recheck::asks_password, recon_sources::entity_decode,
    service_map::canonical_origin,
};

/// How many earlier pages with a field for a password are read at an address.
const PAGES: usize = 3;
/// How deep a text of JSON is read that stands in another text.
pub(super) const DEEP: usize = 3;
/// How long a value is at least that an answer has of its own in the address it leads to.
const A_TOKEN: usize = 16;
/// And how long a code is that is looked for beside its own place.
const A_CODE: usize = 6;
/// What a finding shows in the place of one.
const HIDDEN: &str = "[hidden]";
/// What a number of four to eight digits can be, beside a code.
const NUMBERS: &str = "age amount area article balance birth birthday budget count customer \
    date day end fax floor from height id invoice item length level limit max member min month \
    no offset order page phone port position postal postcode price product qty quantity room \
    score size start stock sum tax tel time to total user version weight width year zip zipcode";

/// A password, a code or a key that a request has.
#[derive(Clone, Debug)]
pub(crate) struct Secret {
    pub name: String,
    /// What a finding hides of it.
    pub value: String,
    /// Whether an account can lock by it. A key and a number that can be anything do not
    /// say so.
    locks: bool,
}

fn that_lock(secrets: &[Secret]) -> impl Iterator<Item = &Secret> {
    secrets.iter().filter(|it| it.locks)
}

/// Whether the captured answer has to come again where an account can lock. What Basic or
/// its like signs in is mostly data, which goes on, and there the status tells a wrong one.
pub(crate) fn has_to_come_again(secrets: &[Secret]) -> bool {
    let of_a_header = ["authorization", "proxy-authorization"];
    that_lock(secrets).any(|it| !of_a_header.contains(&&*it.name.to_ascii_lowercase()))
}

/// Whether the person has to say yes to them.
pub(crate) fn can_lock(secrets: &[Secret]) -> bool {
    that_lock(secrets).next().is_some()
}

/// Why nothing goes out, where the captured one was refused by its status, or where
/// nobody can tell.
pub(super) fn refuses(secrets: &[Secret], captured: &TransactionRecord) -> Result<(), String> {
    let refused = match captured.status {
        Some(401 | 403 | 423 | 429) => secrets.first(),
        // Many answer 400, 404 or 422 to a wrong password.
        Some(400..=499) => that_lock(secrets).next(),
        _ => None,
    };
    if let Some(Secret { name, .. }) = refused {
        return Err(format!(
            "This request was refused when it was captured. Each request of the check would \
             send its {name} again, and a wrong one can lock an account."
        ));
    }
    match that_lock(secrets).next() {
        Some(it) if measure(captured).is_none() => Err(format!(
            "This request has no captured answer, so nobody can tell whether its {} is right.",
            it.name
        )),
        _ => Ok(()),
    }
}

/// What the person says yes to: a request goes out up to `sends` times, and `as_it_is` of
/// them at most have nothing else in it.
pub(crate) fn warns(secrets: &[Secret], sends: usize, as_it_is: Option<usize>) -> Option<String> {
    let mut names: Vec<String> = Vec::new();
    for Secret { name, .. } in that_lock(secrets) {
        let name = name.chars().take(LONGEST_NAME).collect();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let own = as_it_is.map(|it| format!(", up to {it} of them with the captured values"));
    let own = own.unwrap_or_default();
    (!names.is_empty()).then(|| {
        format!(
            "This request has a password ({}). It goes out up to {sends} times{own}: if the \
             password is wrong by now, the account can lock.",
            listed(&names)
        )
    })
}

/// The captured answer, by which the ones of now are measured. A file that was brought in
/// can lack it, and a 304 has nothing of it.
pub(crate) fn measure(captured: &TransactionRecord) -> Option<Answer> {
    let its = captured.response.as_ref()?;
    let is_one = captured.status.is_some_and(|it| it != 304);
    let has_any = its.body_size > 0 || !its.headers.is_empty();
    (is_one && has_any).then(|| Arc::new(captured.clone()))
}

/// What a request has of these, for a check that puts nothing in its place, and which
/// other values of its query one may add to: the name, and where it stands in the path. The
/// error is why the check does not begin.
pub(crate) async fn secrets_in(
    session: &SessionContext,
    captured: &TransactionRecord,
    request: &EditableRequest,
) -> Result<(Vec<Secret>, Vec<(String, Range<usize>)>), String> {
    let fields = password_fields(session, captured).await;
    let values = inputs(request, captured.graphql.is_some(), &fields);
    refuses(&values.secrets, captured)?;
    let query = values
        .inputs
        .into_iter()
        .filter(|it| it.part == Part::Query);
    Ok((values.secrets, query.map(|it| (it.name, it.at)).collect()))
}

/// And what a report of it hides: also the code in the address of the page that sent it,
/// and in the one that the answer leads to. A check sends none of them in a place of its own.
/// `fields` are its `password_fields`.
pub(crate) fn secrets_to_hide(
    captured: &TransactionRecord,
    fields: &HashSet<String>,
) -> Vec<Secret> {
    let mut asks = captured.editable_request();
    let mut secrets = inputs(&asks, captured.graphql.is_some(), fields).secrets;
    secrets.extend(codes_of_links(&asks.path));
    secrets.extend(basic_passwords(&captured.request.headers));
    secrets.extend(of_graphql(&asks));
    let Some(own) = address(captured) else {
        return secrets;
    };
    let sent = captured.request.headers.iter();
    let answers = [&captured.response, &captured.original_response];
    let answers = answers.into_iter().flatten().flat_map(|it| &it.headers);
    (asks.method, asks.body) = ("GET".into(), String::new());
    for header in sent.chain(answers) {
        let name = header.name.to_ascii_lowercase();
        let url = matches!(&*name, "referer" | "location").then(|| own.join(&header.value));
        if let Some(Ok(url)) = url {
            asks.path = url[Position::BeforePath..Position::AfterQuery].to_string();
            let its = inputs(&asks, false, &HashSet::new()).secrets;
            // A year or the number of a page would be hidden in all of the report.
            secrets.extend(its.into_iter().filter(|it| it.value.len() >= A_CODE));
            secrets.extend(codes_of_links(&asks.path));
        }
    }
    secrets
}

/// A password or a token in the variables of GraphQL, whose own names tell nothing.
fn of_graphql(asks: &EditableRequest) -> Vec<Secret> {
    // Some send the variables of a JSON body as a text.
    #[derive(Deserialize)]
    struct WithText {
        query: Value,
        variables: String,
    }
    let in_one =
        |query: Value, variables: &str| format!(r#"{{"query":{query},"variables":{variables}}}"#);
    let query = asks.path.split_once('?').map(|(_, query)| query);
    let form = asks.has_form_body().then_some(&*asks.body);
    let in_pairs = query.into_iter().chain(form).map(|text| {
        let pairs: HashMap<_, _> = url::form_urlencoded::parse(text.as_bytes()).collect();
        let of = |name: &str| pairs.get(name).map_or("", |it| &**it);
        in_one(of("query").into(), of("variables"))
    });
    let with_text = from_str::<WithText>(&asks.body).ok();
    let with_text = with_text.map(|it| in_one(it.query, &it.variables));
    let mut secrets = Vec::new();
    for text in in_pairs.chain(with_text).chain([asks.body.clone()]) {
        for (name, at) in variables(&text) {
            let value = &text[at];
            let is_a_word = matches!(value, "" | "true" | "false" | "null");
            if !is_a_word && (is_of_an_account(&name) || tells(&name, value, false)) {
                secrets.push(to_hide(value.into()));
            }
        }
    }
    secrets
}

/// The password in `Authorization: Basic`, which a page can say again as it is.
fn basic_passwords(headers: &[HeaderRecord]) -> impl Iterator<Item = Secret> + '_ {
    headers.iter().filter_map(|header| {
        let (scheme, value) = header.value.split_once(' ')?;
        let is_one = header.name.to_ascii_lowercase().ends_with("authorization")
            && scheme.eq_ignore_ascii_case("basic");
        let signs_in = STANDARD.decode(value.trim()).ok().filter(|_| is_one)?;
        let signs_in = String::from_utf8(signs_in).ok()?;
        let (_, password) = signs_in.split_once(':')?;
        Some(to_hide(password.into()))
    })
}

/// The code in `/passwords/<code>/edit` of Rails and in `/users/confirm/<code>`. The path of
/// an order that is confirmed can look so too, and a check tries that one.
fn codes_of_links(address: &str) -> Vec<Secret> {
    let path = address.split(['?', '#']).next().unwrap_or_default();
    let mut is_behind = false;
    let codes = path.split('/').filter(|part| {
        let is_one = is_behind && is_random(part) && !is_a_file(part);
        let part = part.to_ascii_lowercase();
        is_behind |= part.contains("passw") || part.contains("confirm");
        is_one
    });
    codes.map(|it| to_hide(it.into())).collect()
}

/// A value that only has to be hidden.
pub(crate) fn to_hide(value: String) -> Secret {
    Secret {
        name: "token".into(),
        value,
        locks: false,
    }
}

/// An address without them, as a finding has it: the page or the place tells some of them,
/// which the text alone does not.
pub(crate) fn without(address: &str, secrets: &[Secret]) -> String {
    address_without(address, &sought(secrets))
}

fn address_without(address: &str, secrets: &[Sought]) -> String {
    match address.split_once('?') {
        Some((path, query)) => {
            let path = parts_without(path, '/', secrets);
            format!("{path}?{}", parts_without(query, '&', secrets))
        }
        None => parts_without(address, '/', secrets),
    }
}

/// And a request with its answer, for a report of it.
pub(crate) fn hide(record: &mut TransactionRecord, secrets: &[Secret]) {
    let secrets = &*sought(secrets);
    record.path = address_without(&record.path, secrets);
    let is_a_form = record.editable_request().has_form_body();
    let body = &mut record.request.body_preview;
    *body = match is_a_form {
        true => parts_without(body, '&', secrets),
        false => cut_out(body, secrets),
    };
    // `Referer`, and what a framework says of the page: `HX-Current-URL`. The longest come
    // first.
    let long = secrets.partition_point(|it| it.value.len() >= A_CODE);
    for header in &mut record.request.headers {
        header.value = cut_out(&header.value, &secrets[..long]);
    }
    // A server quotes it in its error.
    if let Some(response) = &mut record.response {
        for header in &mut response.headers {
            header.value = cut_out(&header.value, secrets);
        }
        response.body_preview = cut_out(&response.body_preview, secrets);
    }
}

fn parts_without(text: &str, end: char, secrets: &[Sought]) -> String {
    let has_one = |it: &str| cut_out(it, secrets) != it;
    let shown = text.split_inclusive(end).map(|part| {
        let own = part.trim_end_matches(end);
        let at = own.find('=').map_or(0, |at| at + 1);
        let value = &own[at..];
        if has_one(value) || has_one(&percent_decode(&value.replace('+', " "))) {
            return format!("{}{HIDDEN}{}", &own[..at], &part[own.len()..]);
        }
        // `=` is the end of a Base64 in a folder, and has no name before it.
        match end == '/' && at > 0 && has_one(own) {
            true => format!("{HIDDEN}{}", &part[own.len()..]),
            false => part.to_string(),
        }
    });
    shown.collect()
}

/// A value that is looked for in a text as it is, and as it is written in JSON, in an
/// address, in one inside of another and in HTML.
pub(crate) struct Sought {
    value: String,
    /// What it means, where it is written so itself.
    meant: Option<String>,
}

impl Sought {
    pub(crate) fn new(value: &str) -> Self {
        let meant = from_str(&format!("\"{value}\"")).unwrap_or(value.to_string());
        let meant = (0..DEEP).fold(entity_decode(&meant), |it, _| percent_decode(&it));
        Self {
            value: value.to_string(),
            meant: Some(meant).filter(|it| it != value && can_tell(it)),
        }
    }

    pub(crate) fn places(&self, text: &str) -> Vec<Range<usize>> {
        let is_plain = |it: char| it.is_ascii_alphanumeric() || "-._~".contains(it);
        let all = || {
            [Some(&self.value), self.meant.as_ref()]
                .into_iter()
                .flatten()
        };
        // Nobody writes these letters in another way. A list can have thousands of values,
        // and a pattern for each takes time and memory, as it does for each part of a form.
        let plain = |it: &str| it.split(|it| !is_plain(it)).all(|it| text.contains(it));
        if !all().any(|it| plain(it)) {
            return Vec::new();
        }
        let of_one = |value: &String| {
            let letters = value.chars().map(|it| match is_plain(it) {
                true => regex::escape(&it.to_string()),
                false => written(it, can_tell(value)),
            });
            letters.collect::<String>()
        };
        // One that is too long for a pattern is looked for as it is.
        let pattern = (!self.value.chars().all(is_plain))
            .then(|| Regex::new(&all().map(of_one).collect::<Vec<_>>().join("|")).ok());
        match pattern.flatten() {
            Some(pattern) => pattern.find_iter(text).map(|it| it.range()).collect(),
            None => {
                let found = text.match_indices(&self.value);
                found.map(|(at, it)| at..at + it.len()).collect()
            }
        }
    }
}

/// Whether a value is no sign such as `/` and `&`, which are written so all over a page.
fn can_tell(value: &str) -> bool {
    value.len() >= 4 && value.contains(char::is_alphanumeric)
}

/// The values of them, each once. A longer one comes first, or its end stays.
fn sought(secrets: &[Secret]) -> Vec<Sought> {
    let mut values: Vec<_> = secrets.iter().map(|it| &*it.value).collect();
    values.retain(|it| !it.is_empty());
    values.sort_unstable_by_key(|it| (std::cmp::Reverse(it.len()), *it));
    values.dedup();
    values.into_iter().map(Sought::new).collect()
}

/// A pattern for each way that a letter is written, which begins with the longest.
fn written(letter: char, in_all: bool) -> String {
    // JSON in a text of JSON, in a page or in an address, and a page in a text of JSON.
    const BACKSLASH: &str = r"(?:\\|%(?:25)*5[cC]|&#(?:92|[xX]5[cC]);)";
    const AND: &str = r"(?:&|\\+u0026)(?:amp;)*";
    let plain = letter.to_string();
    let in_json = Value::from(&*plain).to_string();
    let in_json = regex::escape(&in_json[1..in_json.len() - 1]);
    let units = letter.encode_utf16(&mut [0; 2]).to_vec();
    let units = units.iter().map(|it| format!("{BACKSLASH}u(?i:{it:04x})"));
    let mut ways = vec![units.collect(), in_json.replacen(r"\\", BACKSLASH, 1)];
    ways.extend((letter == '/').then(|| r"\\/".to_string()));
    let mut before = String::new();
    if in_all {
        let bytes = plain.bytes().map(|it| format!("%(?:25)*(?i:{it:02x})"));
        let number = u32::from(letter);
        ways.insert(0, bytes.collect());
        // In a script.
        ways.insert(0, format!("{BACKSLASH}x(?i:{number:02x})"));
        let mut names = format!("#0*{number}|#[xX]0*(?i:{number:x})");
        names += match letter {
            '&' => "|amp",
            '<' => "|lt",
            '>' => "|gt",
            '"' => "|quot",
            '\'' => "|apos",
            _ => "",
        };
        ways.insert(0, format!("{AND}(?:{names});"));
        ways.extend((letter == ' ').then(|| r"\+".to_string()));
        before = format!("{BACKSLASH}*");
    }
    ways.push(regex::escape(&plain));
    format!("(?:{before}(?:{}))", ways.join("|"))
}

/// Whether a text ends in a word. The last letter of `\n`, `\x3d`, `\u0027` and `%3D` is of
/// none.
fn ends_in_a_word(text: &str) -> bool {
    let is_one = text.ends_with(char::is_alphanumeric);
    let mut last = text.char_indices().rev().take(6);
    let escape = last.find(|(_, it)| *it == '\\');
    let escape = escape.map(|(at, _)| text[at + 1..].as_bytes());
    let is_hex = |it: char| it.is_ascii_hexdigit();
    let sign = text
        .strip_suffix(is_hex)
        .and_then(|it| it.strip_suffix(is_hex));
    let is_a_sign = sign.is_some_and(|it| it.trim_end_matches("25").ends_with('%'));
    let is_escaped = matches!(
        escape,
        Some([b'n' | b'r' | b't'] | [b'x', _, _] | [b'u', _, _, _, _])
    );
    is_one && !is_escaped && !is_a_sign
}

pub(super) fn text_without(text: &str, secrets: &[Secret]) -> String {
    cut_out(text, &sought(secrets))
}

/// A part of a word is none.
fn cut_out(text: &str, secrets: &[Sought]) -> String {
    let mut text = text.to_string();
    for secret in secrets {
        let (mut shown, mut from) = (String::new(), 0);
        for at in secret.places(&text) {
            let is_in_a_word = ends_in_a_word(&text[..at.start])
                || text[at.end..].starts_with(char::is_alphanumeric);
            if !is_in_a_word {
                shown += &text[from..at.start];
                shown += HIDDEN;
                from = at.end;
            }
        }
        if from > 0 {
            shown += &text[from..];
            text = shown;
        }
    }
    text
}

/// Which values of a request a server counts the wrong ones of.
pub(super) struct Accounts<'a> {
    pub path: &'a str,
    pub writes: bool,
    pub has_user: bool,
    pub is_graphql: bool,
    pub is_xml: bool,
    /// The fields for a password in the page that the request came from.
    pub fields: &'a HashSet<String>,
    pub given: &'a Given,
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
                let alone = own_name(it, self.is_xml);
                self.fields.contains(alone)
                    || is_of_an_account(&it.name)
                    || is_code && !is_a_token(&it.name)
                    || self.has_user && matches!(alone, "p" | "response")
            }
        }
    }

    /// Whether it can be a code by its digits, under a name that says no other number.
    pub(super) fn has_digits(&self, it: &Input) -> bool {
        let is_one = self.writes && (4..=8).contains(&it.value.len()) && it.is_number();
        is_one && it.part != Part::Path && !has_a_word(&it.name, NUMBERS)
    }

    /// Those that a value is or has in it.
    pub(super) fn held(&self, it: &Input, deep: usize) -> Vec<Input> {
        if self.given.named(it).any(|it| self.counts(&it)) {
            return vec![it.clone()];
        }
        if deep == 0 {
            return Vec::new();
        }
        let all = read(&it.value, self.is_graphql).into_iter();
        let all = all.flat_map(|inner| {
            let held = self.held(&inner, deep - 1);
            // Variables of GraphQL that are a text, or stand in an address or a form.
            let name = format!("{}.{}", it.name, inner.name);
            match held.is_empty() && name.contains("variables.") {
                true => self.held(&Input { name, ..inner }, 0),
                false => held,
            }
        });
        // Each has the whole text once more.
        all.take(MOST_VALUES).collect()
    }

    pub(super) fn secrets(
        &self,
        headers: &[HeaderRecord],
        found: &[Input],
        signs_in: bool,
    ) -> Vec<Secret> {
        let all = found.iter().chain(&self.given.defaults);
        let all = all.flat_map(|it| self.held(it, DEEP));
        let mut all: Vec<_> = all.take(MOST_VALUES).collect();
        // In a sign-in each value that is neither the user nor a choice can be one, under
        // whatever name.
        if signs_in && all.is_empty() {
            let says = |it: Cow<Input>| {
                let alone = own_name(&it, self.is_xml);
                names_the_user(&it.name) || chooses(alone) || is_secret(alone, &it.value)
            };
            let is_one = |it: &&Input| {
                (matches!(it.part, Part::Form | Part::Json | Part::Xml(_)) || it.is_number())
                    && it.part != Part::Path
                    && !self.given.named(it).any(says)
                    && !matches!(&*it.value, "" | "0" | "1" | "true" | "false")
            };
            let mut ones: Vec<_> = found.iter().filter(is_one).collect();
            if ones.len() > 1 {
                // `lang=da`.
                ones.retain(|it| it.value.len() > 3);
            }
            all.extend(ones.into_iter().take(MOST_VALUES).cloned());
        }
        let is_a_users = signs_in || self.has_user;
        // Many call a password `secretkey`.
        let locks = |it: Cow<Input>| self.counts(&it) && !is_a_key(&it.name);
        let all = all.into_iter().map(|it| Secret {
            locks: is_a_users || self.given.named(&it).any(locks),
            name: it.name,
            value: it.value,
        });
        let in_headers = headers.iter().filter_map(in_a_header);
        let in_headers = in_headers.map(|(name, value)| Secret {
            locks: !is_a_key(&name),
            name,
            value,
        });
        let mut secrets: Vec<_> = all.chain(in_headers).collect();
        let is_one = |it: &&Input| it.part != Part::Raw && self.has_digits(it);
        // Beside a user it is more likely a PIN. Else it can be the number of an order, so no
        // finding hides it.
        secrets.extend(found.iter().find(is_one).map(|it| Secret {
            name: it.name.clone(),
            value: self.has_user.then(|| it.value.clone()).unwrap_or_default(),
            locks: self.has_user,
        }));
        secrets
    }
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

/// The name of a password, a code or a key in a header or a cookie, and its value.
fn in_a_header(header: &HeaderRecord) -> Option<(String, String)> {
    const SCHEMES: [&str; 4] = ["basic", "digest", "negotiate", "ntlm"];
    let (name, value) = (header.name.trim(), header.value.trim());
    let (name, value) = match &*name.to_ascii_lowercase() {
        "authorization" | "proxy-authorization" => {
            let (scheme, value) = value.split_once(' ')?;
            let is_one = SCHEMES.contains(&&*scheme.to_ascii_lowercase());
            is_one.then_some((name, value))?
        }
        "cookie" => {
            let mut pairs = value.split(';').filter_map(|it| it.split_once('='));
            pairs.find(|(name, its)| is_a_password(name) && !its.is_empty())?
        }
        _ => (is_of_an_account(name) && !value.is_empty()).then_some((name, value))?,
    };
    Some((name.trim().to_string(), value.to_string()))
}

/// Whether a server gave the captured answer again, but for what each has of its own.
/// Behind a password the next request can be the last that an account takes, so in doubt
/// it is another one.
pub(super) fn came_again(captured: &TransactionRecord, answer: &TransactionRecord) -> bool {
    // A sentence is none, whatever its name is: "3 attempts left".
    let is_a_word = |it: &str| !it.contains(char::is_whitespace);
    let is_like = |(was, is): (&(String, String), &(String, String))| {
        let is_long =
            |it: &str| it.len() >= A_TOKEN && is_a_word(&percent_decode(&it.replace('+', " ")));
        was.0 == is.0 && (was.1 == is.1 || is_long(&was.1) && is_long(&is.1) && !was.0.is_empty())
    };
    let (was, is) = (leads_to(captured, &NOTHING), leads_to(answer, &NOTHING));
    // By the name of a session, or by the form of a JWT. `{"auth":"failed"}` has none, nor
    // has a count.
    let is_a_token = |at: &str, it: &Option<String>| {
        let it = it.as_deref().unwrap_or_default().trim_matches('"');
        let has_both = it.contains(char::is_alphabetic) && it.contains(|it: char| it.is_numeric());
        let is_named = holds_a_session(at) || is_against_forgery(at) || names_a_session("x", it);
        has_both && is_a_word(it) && is_named && !is_a_password(at)
    };
    // A page counts and shows its time. One that refuses can say how many tries are left.
    // shortcut: beside the name of a password only words in English tell that one refuses.
    // In another language a count up to ten does, as `can_be_tries` has it: add words where a
    // page has more tries.
    let refuses = |it: &String| {
        let word = "attempt attempts tries failed invalid incorrect wrong denied locked";
        is_a_code(it) || word.split(' ').any(|word| word == it)
    };
    let page = text(captured.response.as_ref()).unwrap_or_default();
    let seen = visible(&page);
    let is_a_refusal =
        asks_password(captured) || is_a_password(&seen) || words(&seen).iter().any(refuses);
    let counts = match is_a_refusal {
        true => &NOTHING,
        false => counted(captured),
    };
    let can_be_tries = |it: &Change| {
        let [old, new] = [&it.old, &it.new].map(|it| it.as_deref().unwrap_or_default());
        let is_low = |it: &str| !it.starts_with('0') && it.parse::<u64>().is_ok_and(|it| it <= 10);
        let mut numbers = counts.find_iter(old).zip(counts.find_iter(new));
        numbers.any(|(was, is)| {
            was.as_str() != is.as_str() && is_low(was.as_str()) && is_low(is.as_str())
        })
    };
    let is_its_own = |it: &Change| {
        let both = is_a_token(&it.at, &it.old) && is_a_token(&it.at, &it.new);
        let is_a_count = is_a_count(it, counts) && !can_be_tries(it);
        it.noise || is_time_spent(&it.at) || both || is_a_count
    };
    let found = compare(captured.into(), answer.into());
    captured.status == answer.status
        && was.len() == is.len()
        && was.iter().zip(&is).all(is_like)
        && found.stopped.is_none()
        && in_body(&found).all(is_its_own)
}

/// The names of the fields for a password in the page that a request came from, which its
/// `Referer` names, or in one at its own address.
pub(crate) async fn password_fields(
    session: &SessionContext,
    captured: &TransactionRecord,
) -> HashSet<String> {
    let of_these = pages_of(captured).into_iter().map(|path| {
        let mut record = captured.clone();
        record.path = path;
        record
    });
    let (store, of_these) = (Arc::clone(&session.store), of_these.collect::<Vec<_>>());
    let look = move || {
        // The answers to the form itself are no more than "Moved", and many.
        let has_one = |it: &TransactionRecord| !fields_in(it).is_empty();
        let pages = of_these
            .iter()
            .flat_map(|it| store.earlier_pages(it, PAGES, has_one));
        pages.flat_map(|it| fields_in(&it)).collect()
    };
    let found = tokio::task::spawn_blocking(look).await;
    found.unwrap_or_default()
}

/// The paths of these pages.
fn pages_of(captured: &TransactionRecord) -> Vec<String> {
    let mut at = vec![captured.path.clone()];
    if let (Some(from), Some(own)) = (referer(captured), address(captured)) {
        if from.host_str() == own.host_str() && from.path() != own.path() {
            at.push(from.path().to_string());
        }
    }
    at
}

/// The `password_fields` of many requests, by where the pages are. One by one, each request
/// would look through all the rows before it.
pub(crate) struct PasswordFields(HashMap<Place, HashSet<String>>);

/// The origin of a page, and its path without the IDs in it.
type Place = (String, String);

fn place(record: &TransactionRecord, path: &str) -> Option<Place> {
    let origin = canonical_origin(&format!("{}://{}", record.scheme, record.host))?;
    let path = path.split(['?', '#']).next().unwrap_or_default();
    Some((origin, path_group(path).unwrap_or_else(|| path.into())))
}

impl PasswordFields {
    pub(crate) async fn of(session: &SessionContext, requests: &[Uuid]) -> Self {
        let store = &session.store;
        let some = |ids: &[Uuid]| ids.iter().copied().map(Some).collect::<Vec<_>>();
        let asked = |it: &TransactionRecord| {
            // The names tell of values in these two alone.
            let has_values = it.path.contains('?') || it.request.body_size > 0;
            let pages = has_values.then(|| pages_of(it)).unwrap_or_default();
            Some(pages.iter().filter_map(|at| place(it, at)).collect())
        };
        let asked: Vec<Option<Vec<_>>> = store.read_without_bodies(&some(requests), asked).await;
        let asked: HashSet<_> = asked.into_iter().flatten().flatten().collect();
        let is_asked = |it: &TransactionRecord| {
            let kind = it.response.as_ref()?.content_type.as_deref()?;
            let is_a_page = kind.to_ascii_lowercase().contains("html") && !it.is_a_guess();
            (is_a_page && asked.contains(&place(it, &it.path)?)).then_some(it.id)
        };
        let pages = match asked.is_empty() {
            true => Vec::new(),
            false => {
                let all = some(&store.ids().await);
                store.read_without_bodies(&all, is_asked).await
            }
        };
        let read = |all: &mut HashMap<_, HashSet<_>>, page: &TransactionRecord| {
            if let Some(at) = place(page, &page.path) {
                all.entry(at).or_default().extend(fields_in(page));
            }
        };
        let pages = pages.into_iter().flatten().collect();
        let read = store.visit_these(pages, HashMap::new(), read).await;
        Self(read.map(|(all, _)| all).unwrap_or_default())
    }

    pub(crate) fn of_one(&self, request: &TransactionRecord) -> HashSet<String> {
        let pages = pages_of(request);
        let places = pages.iter().filter_map(|at| place(request, at));
        let fields = places.filter_map(|it| self.0.get(&it));
        fields.flatten().cloned().collect()
    }
}

fn fields_in(page: &TransactionRecord) -> Vec<String> {
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<input\b[^>]*\btype\s*=\s*["']?password\b[^>]*>"#).expect("valid")
    });
    let page = page.response.as_ref().and_then(|it| it.text());
    let page = page.unwrap_or_default();
    let fields = FIELD.find_iter(&page);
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
