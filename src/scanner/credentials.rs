//! Secrets that no form of their own tells: one under the name of a setting,
//! the hash of a password, the code that a person should get by message, the
//! private part of a key. Their name in the answer tells them, or what they
//! decode to. The evidence is that name, and at most the first signs of the
//! secret.

use std::{cell::LazyCell, collections::HashMap, ops::Range, sync::LazyLock};

use aho_corasick::AhoCorasick;
use base64::{engine::general_purpose::STANDARD, Engine};
use regex::Regex;
use serde_json::Value;
use uuid::Uuid;

use super::{
    contains_ascii_ci, decode_jwt_part, digest, generic_secret_value_looks_like_secret,
    is_api_description, is_binary_body, javascript_or_css_response, make_finding,
    next_char_boundary, password_value_looks_like_secret, previous_char_boundary,
    quoted::Answer,
    request_names, response_mime_essence, secret_candidate_is_masked,
    secret_candidate_is_placeholder, stands_in_for_a_secret, truncate_evidence,
    words::{FirstWords, Of},
    ScannerFinding, Severity, MOST_SEARCHED,
};
use crate::agent::hidden::OF_FETCH;
use crate::model::TransactionRecord;
use crate::recon_sources::entity_decode;

const SETTING: &str = "Secret in a setting in response";
const SERVICE_ROLE: &str = "Supabase service_role key in response";
const BASIC: &str = "Basic credentials in response";
pub(super) const PASSWORD_HASH: &str = "Password hash in response";
pub(super) const ONE_TIME: &str = "One-time code or reset link in the answer";
const PRIVATE_JWK: &str = "Private key of a JWK in response";
pub(super) const IN_XML: &str = "Password in XML in response";
pub(super) const IN_A_TABLE: &str = "Passwords in a table in response";
const VPN_KEY: &str = "WireGuard key in response";
pub(super) const IN_A_SETTING: &str = "Password in a setting in response";
pub(super) const IN_A_FORM: &str = "Password in a form in response";
pub(super) const OF_A_COMMAND: &str = "Password of a command in response";
pub(super) const IN_BASE64: &str = "Private key in Base64 in response";
pub(super) const IN_A_MAP: &str = "Secret in the original source of a source map";
/// How a form, a table or a person of another country calls a password.
const PASSWORDS: &[&str] = &[
    "contrasena",
    "contraseña",
    "haslo",
    "hasło",
    "kennwort",
    "mot de passe",
    "mot_de_passe",
    "motdepasse",
    "parola",
    "passwort",
    "senha",
    "wachtwoord",
    "şifre",
    "пароль",
    "비밀번호",
    "패스워드",
    "パスワード",
    "密码",
    "密碼",
];
/// An answer with more of them says no more with the next.
const MOST: usize = 5;

/// What may have one of these, in the order of the numbers in `check`.
pub(super) const SIGNS: &[&str] = &[
    // 0..6: the end of a setting's name.
    "Secret",
    "SECRET",
    "_secret",
    "PrivateKey",
    "PRIVATE_KEY",
    "private_key",
    // 6..10: `"role":"service_role"` in Base64, wherever it begins, and
    // the issuer that Supabase puts first.
    "yb2xlIjoic2VydmljZV9yb2xl",
    "cm9sZSI6InNlcnZpY2Vfcm9sZ",
    "JvbGUiOiJzZXJ2aWNlX3JvbGU",
    "eyJpc3MiOiJzdXBhYmFz",
    // 10..12
    "Basic ",
    "btoa(",
    // 12..23
    "$2a$",
    "$2b$",
    "$2y$",
    "$argon2",
    "pbkdf2",
    "scrypt:",
    "$P$B",
    "Hash\"",
    "_hash\"",
    "Digest\"",
    "_digest\"",
    // 23
    "\"kty\"",
    // 24: `-----BEGIN `.
    "LS0tLS1CRUdJTi",
    // 25..36: what a program takes a password with.
    "docker login",
    "--pass",
    "sshpass",
    "mysql",
    "sqlplus",
    "redis-cli",
    "PGPASSWORD=",
    "curl ",
    "/user:",
    "smbclient",
    "ldapsearch",
    // 36..40: the name of a setting beside its value.
    "\"value\"",
    "\"val\"",
    "Value\"",
    "_value\"",
];

/// What names a password in XML and in a form.
pub(super) const PASSWORD_NAMES: &[&str] = &["pass", "password", "passwd", "pwd"];

static ENCODED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\bauthorization\\*["']?\]?\s*[:=,]\s*\\*["'`]Basic ([A-Za-z0-9+/]{8,200}={0,2})\\*["'`]"#)
        .expect("valid header")
});

static ABOUT_TO_BE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\bbtoa\(\s*["'`]([^"'`\\:$]{1,80}:([^"'`\\$]{4,80}))["'`]\s*\)"#)
        .expect("valid call")
});

static HASH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#""([A-Za-z0-9_-]{0,40})"\s*:\s*"(?:(\$2[abxy]\$\d\d\$[./\\A-Za-z0-9]{53,60}|"#,
        r#"\$argon2(?:id|i|d)\$v=[^"]{30,}|(?:\$P\$B)[./\\A-Za-z0-9]{30,36}|"#,
        r#"(?:\$?pbkdf2|scrypt)[^"\s]{0,30}[$:][^"\s]{30,})|([0-9a-fA-F]{32,128}|[A-Za-z0-9+/]{40,88}={0,2}))""#,
    ))
    .expect("valid hash")
});

static NAMED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)"(?:((?:sms|email|phone|mobile|login)?_?otp(?:_?code)?|"#,
        r#"(?:sms|verify|verification|one_?time)_?code|one_?time_?pass(?:word|code))|"#,
        r#"(passcode|pin(?:_?code)?|(?:auth|cert)_?(?:no|num|number|code))|"#,
        r#"((?:password_?reset|reset_?password|reset|email_?verification|activation)_?token|"#,
        r#"(?:password_?reset|reset_?password|reset|magic)_?(?:link|url)))"\s*:\s*"#,
        r#"(?:"([^"\s]{4,600})"|(\d{4,8})\s*[,}\]])"#,
    ))
    .expect("valid name")
});

/// A password under its name in XML: an element, a property with a name, and
/// the pairs of a property list and of `web.xml`. The rule for passwords reads
/// an attribute.
static PASSWORD_IN_XML: LazyLock<Regex> =
    LazyLock::new(|| under_a_name_in_xml("(?:passphrase|passw(?:or)?d|pwd)", r"[^<>\s\]]{8,200}"));
/// More names and each value, for a report.
static SECRET_IN_XML: LazyLock<Regex> = LazyLock::new(|| {
    under_a_name_in_xml(
        r"(?:pass(?:phrase|w(?:or)?d)?|pwd|secret|token|psk)",
        "[^<>]*?",
    )
});

fn under_a_name_in_xml(name: &str, value: &str) -> Regex {
    let name = format!(r"[\w.:-]*{name}");
    let element = format!(r"\s*(?:<!\[CDATA\[)?({value})(?:\]\]>)?\s*</");
    Regex::new(&format!(
        r#"(?i)<{name}(?:\s[^<>]*)?>\s*(?:<value>)?{element}|<[\w:.-]+\s(?:[^<>]{{0,200}}\s)?(?:name|key)="{name}"(?:\s+value="({value})"|\s*>\s*(?:<value>)?{element})|<(?:key|name|param-name|env-entry-name)>\s*{name}\s*</[\w-]+>\s*<(?:string|value|param-value|env-entry-value)>{element}"#
    ))
    .expect("valid XML")
}

/// The settings that say their name in one field and their value in another, as
/// the variables of a build, a task or a container do: where the name of a
/// password stands, and its value.
fn named_beside(text: &str) -> impl Iterator<Item = (Range<usize>, Range<usize>)> + '_ {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)"(?:key|id|property|setting|parameter|variable|(?-u:\w){0,20}name)"\s*:\s*"[^"\\]{0,80}(?:passw(?:or)?d|pwd|passphrase)(?:[._-](?:secured|value|plain))?""#)
            .expect("valid name")
    });
    NAME.find_iter(text)
        .filter_map(|name| Some((name.range(), value_beside(text, name.range())?)))
}

/// The value in the object that has this name in another field.
fn value_beside(text: &str, name: Range<usize>) -> Option<Range<usize>> {
    static VALUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)"(?:val|(?-u:\w){0,20}value)"\s*:\s*"((?:[^"\\]|\\.)+)""#)
            .expect("valid value")
    });
    const MOST: usize = 1000;
    let before = previous_char_boundary(text, name.start.saturating_sub(MOST));
    let from = before + text[before..name.start].rfind('{')?;
    let to = next_char_boundary(text, (name.end + MOST).min(text.len()));
    let to = name.end + text[name.end..to].find('}')?;
    let value = VALUE.captures(&text[from..to])?.get(1)?.range();
    Some(from + value.start..from + value.end)
}

/// The commands with a password that a log or the history of a shell has: from
/// where each stands to the password, and that.
fn passwords_of_commands(text: &str) -> Vec<(Range<usize>, Range<usize>)> {
    static PROGRAM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:^|[^\w.-])(?:sshpass |mysql(?:dump|admin|import)? |sqlplus |redis-cli |PGPASSWORD=|curl |docker login |net +use |smbclient |ldapsearch |--pass(?:word|wd|phrase)? )")
            .expect("valid programs")
    });
    // What each has before the password. The last is any program's, and the
    // rule for passwords knows one behind `=`.
    static OPTIONS: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
        [
            ("sshpass", r"^ *(?:-v +|-P *\S+ +)*-p *"),
            ("mysql", r"(?:^| )-p"),
            ("sqlplus", r"^ *(?:-\w+ +)*[\w$#]+/"),
            ("redis-cli", r"(?:^| )-a +"),
            ("PGPASSWORD", "^"),
            ("curl", r#"(?:^| )(?:-u *|--user[ =])["']?[\w.@-]+:"#),
            ("docker", r"(?:^| )-p[ =]?"),
            ("net", r"/user:\S+ +"),
            ("smbclient", r"(?:^| )-U *[\w.\\/-]+%"),
            ("ldapsearch", r"(?:^| )-w +"),
            ("--pass", "^ *"),
        ]
        .map(|(name, before)| {
            // The place of the database stands behind the `@` of sqlplus.
            let at = if name == "sqlplus" { "@" } else { "" };
            let pattern = format!(
                r#"{before}(?:'([^'\n]{{6,80}})'|\\?"([^"\\\n]{{6,80}})|["']?([^\s"'\\{at}]{{6,80}}))"#
            );
            (name, Regex::new(&pattern).expect("valid option"))
        })
        .into()
    });
    static ASKS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:^|[^\w-])(?:psql|pg_\w+|createdb|dropdb|createuser|dropuser|vacuumdb|reindexdb|mysql\w*|mariadb[\w-]*) [^|;&]*$")
            .expect("valid programs")
    });
    let mut found = Vec::new();
    // How far the line of each program was read: a body can be full of one.
    let mut read = [0; 11];
    for program in PROGRAM.find_iter(text) {
        let name = program
            .as_str()
            .trim_start_matches(|it: char| !it.is_ascii_alphanumeric() && it != '-');
        let start = program.end() - name.len();
        let which = OPTIONS.iter().position(|(it, _)| name.starts_with(it));
        let Some(which) = which.filter(|which| start >= read[*which]) else {
            continue;
        };
        let from = program.end();
        // These ask for it: the next word is the name of the database.
        if name.starts_with("--password ") {
            let before = previous_char_boundary(text, start.saturating_sub(300));
            let before = text[before..start].rsplit('\n').next();
            let before = before.and_then(|it| it.rsplit("\\n").next());
            if before.is_some_and(|it| ASKS.is_match(it)) {
                continue;
            }
        }
        let line = &text[from..next_char_boundary(text, (from + 300).min(text.len()))];
        // The end of the line, and that of a field of JSON.
        let ends = ["\n", "\\n", "\",", "\":", "\"}", "\"]"];
        let end = ends.iter().filter_map(|it| line.find(it)).min();
        let line = &line[..end.unwrap_or(line.len())];
        let line = &line[..end_of_a_command(line)];
        read[which] = from + line.len();
        for value in OPTIONS[which].1.captures_iter(line) {
            let Some(value) = value.iter().skip(1).flatten().next() else {
                continue;
            };
            let value = from + value.start()..from + value.end();
            found.push((start..value.start, value));
        }
    }
    found
}

/// Where the next command begins, or the quote around this one ends:
/// `ssh a 'mysql shop' && mkdir -p b`.
fn end_of_a_command(line: &str) -> usize {
    let (mut quote, mut before) = (None, ' ');
    for (at, it) in line.char_indices() {
        let next = line[at + it.len_utf8()..].chars().next().unwrap_or(' ');
        match it {
            _ if quote == Some(it) => quote = None,
            _ if quote.is_some() => {}
            // `-p'...'` opens one too.
            '\'' | '"' => {
                let head = line[..at].trim_end_matches('\\').as_bytes();
                let is_an_option = matches!(head, [.., b' ', b'-', it] if it.is_ascii_alphabetic());
                if before.is_alphanumeric() && !is_an_option {
                    return at;
                }
                quote = Some(it);
            }
            ';' if next == ' ' => return at,
            '|' | '&' if before == ' ' || next == it => return at,
            '<' | '>' if before == ' ' => return at,
            _ => {}
        }
        if it != '\\' {
            before = it;
        }
    }
    line.len()
}

/// More than a few letters: a document shows how one begins.
static KEY_IN_BASE64: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"LS0tLS1CRUdJTi(?:BQUklWQVRFIEtFW|BSU0EgUFJJVkFURSBLRV|BFQyBQUklWQVRFIEtFW|BPUEVOU1NIIFBSSVZBVEUgS0VZ|BFTkNSWVBURUQgUFJJVkFURSBLRV)((?:[A-Za-z0-9+/=]|\\n){200,})")
        .expect("valid key")
});

/// The base point times this number is the public key: 32 bytes, so the last
/// letter has only two of its six bits.
static WIREGUARD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|\n|\\n)[ \t]*PrivateKey[ \t]*=[ \t]*([A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=)")
        .expect("valid key")
});

/// Whether somebody wrote this value: no encrypted one, no stand-in, and no
/// word that a form shows beside its field.
fn is_a_password(value: &str) -> bool {
    let wrapped = |open: char, close: char| value.starts_with(open) && value.ends_with(close);
    password_value_looks_like_secret(value, true, false)
        && !secret_candidate_is_masked(value)
        && !is_a_hash(value)
        && !wrapped('{', '}')
        && !wrapped('(', ')')
        // A word, and the name of a field or of a constant.
        && !value.chars().all(|it| it.is_alphabetic() || it == '_')
        // A number, and when it was changed.
        && value.contains(char::is_alphabetic)
        && !(value.len() > 9 && value.as_bytes()[4] == b'-' && value.as_bytes()[7] == b'-'
            && value.as_bytes()[..4].iter().all(u8::is_ascii_digit))
        // The number of a paper: `PWD-2024-00012`.
        && !value.trim_start_matches(|it: char| it.is_ascii_uppercase())
            .strip_prefix('-')
            .is_some_and(|it| it.len() > 5 && it.chars().all(|it| it.is_ascii_digit() || it == '-'))
        // A label.
        && !value.ends_with(':')
        // `Passwort/PIN-Nr`
        && (value.contains(|it: char| it.is_ascii_digit())
            || !PASSWORDS.iter().any(|it| value.to_lowercase().contains(it)))
}

/// Whether a value is what a server keeps in place of a password.
fn is_a_hash(value: &str) -> bool {
    static FORM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)^(?:\$(?:2[abxy]|argon2\w*|pbkdf2[\w-]*|scrypt|[156yPHS]|apr1)\$|\$P\$|",
            r"(?:pbkdf2|bcrypt|argon2|scrypt|sha\d+|md5)[\w:$-]*[:$]|",
            r"\{(?:S?SHA\d*|S?MD5|CRYPT|PBKDF2)[^}]*\}).{8}",
        ))
        .expect("valid forms")
    });
    FORM.is_match(value)
        || matches!(value.len(), 32 | 40 | 56 | 64 | 96 | 128)
            && value.bytes().all(|it| it.is_ascii_hexdigit())
}

/// The words of a name in lower case: `minPassword`, `min_password`.
fn words_of(name: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut before = ' ';
    for it in name.chars() {
        if !it.is_alphanumeric() || !before.is_uppercase() && it.is_uppercase() {
            words.push(String::new());
        }
        if let (true, Some(word)) = (it.is_alphanumeric(), words.last_mut()) {
            word.extend(it.to_lowercase());
        }
        before = it;
    }
    words.retain(|it| !it.is_empty());
    words
}

/// Whether a field of this name has a password in it, and not what one looks
/// like, a rule for one, or a word of a page about one. A name begins with all
/// kinds of words, `LABEL_STUDIO_PASSWORD`: the last one says what it is of.
fn names_a_password(name: &str) -> bool {
    // A flag, a link or a label, wherever it stands: `reset_user_password`.
    const ABOUT: &[&str] = &[
        "change", "changed", "confirm", "digest", "enter", "expired", "expires", "forgot", "has",
        "hint", "invalid", "lost", "must", "require", "required", "requires", "reset", "show",
        "wrong",
    ];
    const OF_ELSE: &[&str] = &[
        "algorithm",
        "and",
        "button",
        "count",
        "demo",
        "dummy",
        "element",
        "enable",
        "enabled",
        "encoder",
        "encoding",
        "error",
        "example",
        "fake",
        "field",
        "fields",
        "flag",
        "for",
        "format",
        "icon",
        "id",
        "input",
        "label",
        "len",
        "length",
        "max",
        "message",
        "method",
        "min",
        "mock",
        "mode",
        "msg",
        "next",
        "or",
        "page",
        "pattern",
        "placeholder",
        "policy",
        "recover",
        "recovery",
        "regex",
        "repeat",
        "retries",
        "retype",
        "route",
        "rule",
        "sample",
        "screen",
        "step",
        "strength",
        "strongest",
        "template",
        "text",
        "title",
        "toggle",
        "tooltip",
        "type",
        "url",
        "validate",
        "validation",
        "validator",
        "visible",
        "with",
        "without",
        "your",
    ];
    let words = words_of(name);
    let ends = |word: &str| {
        ENDS.iter()
            .find_map(|it| Some(word.strip_suffix(it)?.to_string()))
    };
    let last = words.iter().rposition(|it| ends(it).is_some());
    let before = words[..last.map_or(0, |at| at + 1)].iter();
    let before = before.map(|it| ends(it).unwrap_or(it.clone()));
    let before: Vec<_> = before.filter(|it| !it.is_empty()).collect();
    !before.iter().any(|it| ABOUT.contains(&it.as_str()))
        && !before
            .last()
            .is_some_and(|it| OF_ELSE.contains(&it.as_str()))
}

/// How the name of a password ends.
const ENDS: [&str; 4] = ["password", "passwd", "pwd", "passphrase"];

/// Whether a name says where the password is for, `smtp.password`, or is that of
/// a variable, `DB_PASSWORD`. A name of a form or of a text file says no more
/// than `login.password`.
fn is_of_a_service(name: &str) -> bool {
    const SERVICES: &[&str] = &[
        "admin",
        "amqp",
        "api",
        "backup",
        "bind",
        "broker",
        "cache",
        "cert",
        "database",
        "datasource",
        "db",
        "elastic",
        "exchange",
        "ftp",
        "imap",
        "jdbc",
        "kafka",
        "keystore",
        "ldap",
        "mail",
        "mongo",
        "mongodb",
        "mq",
        "mqtt",
        "mssql",
        "mysql",
        "oracle",
        "pg",
        "pop3",
        "postgres",
        "postgresql",
        "proxy",
        "queue",
        "rabbitmq",
        "radius",
        "redis",
        "registry",
        "root",
        "sasl",
        "service",
        "sftp",
        "smb",
        "smtp",
        "snmp",
        "sql",
        "ssh",
        "ssl",
        "svc",
        "tls",
        "truststore",
        "vault",
        "vpn",
    ];
    !name.contains(char::is_lowercase)
        || words_of(name).iter().any(|word| {
            let before = ENDS.iter().find_map(|it| word.strip_suffix(it));
            SERVICES.contains(&before.unwrap_or(word))
        })
}

/// `icon-eye-2`, `state.form.f2`, `3f9a1c07be`: what a program calls something,
/// in small letters. A password can look so too, so the name has to tell more.
fn is_a_slug(value: &str) -> bool {
    static FORM: LazyLock<Regex> = LazyLock::new(|| {
        let part = r"(?:[a-z]+[0-9]{0,4}|v?[0-9]{1,4}[a-z]{0,3})";
        Regex::new(&format!(
            r"^(?:{part}(?:[-_./:+]{part})+|(?:[A-Za-z]{{1,6}}[-_.])?[0-9a-f-]{{8,}})$"
        ))
        .expect("valid form")
    });
    FORM.is_match(value)
}

/// The same under a name that says no more than `password`. Under
/// `wifi_password` it is a passphrase, but for the rule and the path that the
/// maps of an app have there: `min:12`.
fn is_a_slug_under(name: &str, value: &str) -> bool {
    let words = words_of(name);
    let mut words = words.iter().map(String::as_str);
    let of = words.find(|it| !["current", "new", "old", "user"].contains(it));
    is_a_slug(value) && (of.is_none_or(|it| ENDS.contains(&it)) || value.contains([':', '/']))
}

/// The cells of a table under the names that count, and whether their row has
/// as many cells as the first line.
fn cells_under(
    body: &str,
    mut counts: impl FnMut(&str, &[String]) -> bool,
) -> Vec<(Range<usize>, bool)> {
    let first = body.split('\n').next().unwrap_or("");
    // One cell alone is a list of words.
    let count = |by: &char| first.matches(*by).count();
    let by = [',', ';', '\t', '|'].into_iter().max_by_key(count);
    // `| user | password |` is an example in Markdown.
    let is_one = first.len() < 4000 && !first.starts_with('|');
    let Some(by) = by.filter(|by| is_one && count(by) > 0) else {
        return Vec::new();
    };
    let names: Vec<String> = first
        .split(by)
        .map(|it| {
            it.trim_matches(['\u{feff}', ' ', '"', '\'', '\r'])
                .to_ascii_lowercase()
        })
        .collect();
    let which: Vec<bool> = names.iter().map(|name| counts(name, &names)).collect();
    let mut found = Vec::new();
    if !which.contains(&true) {
        return found;
    }
    let (bytes, by) = (body.as_bytes(), by as u8);
    let mut at = first.len() + 1;
    while at < bytes.len() {
        let (mut cell, row) = (0, found.len());
        loop {
            let ends = |it: &u8| *it == by || *it == b'\n';
            let rest = &bytes[at..];
            let mut from = rest.iter().take_while(|it| **it == b' ').count();
            let mut to = rest.iter().position(ends).unwrap_or(rest.len());
            // A quoted cell has separators and lines of its own.
            let mut next = to;
            if rest.get(from) == Some(&b'"') {
                let mut inside = from + 1;
                while let Some(quote) = rest[inside..].iter().position(|it| *it == b'"') {
                    inside += quote + 1;
                    if rest.get(inside) != Some(&b'"') {
                        (from, to) = (from + 1, inside - 1);
                        let after = rest[inside..].iter().position(ends);
                        next = after.map_or(rest.len(), |it| inside + it);
                        break;
                    }
                    inside += 1;
                }
            }
            let value = body[at + from.min(to)..at + to].trim_end();
            if which.get(cell) == Some(&true) && !value.is_empty() {
                let from = at + from.min(to);
                found.push((from..from + value.len(), true));
            }
            cell += 1;
            at += next + 1;
            if bytes.get(at - 1) != Some(&by) {
                break;
            }
        }
        found[row..]
            .iter_mut()
            .for_each(|it| it.1 = cell == names.len());
    }
    found
}

/// The passwords in a table whose first line says which cell has them.
fn in_a_table(body: &str) -> Vec<Range<usize>> {
    let cells = cells_under(body, |name, names| {
        let ends = ["passphrase", "password", "passwd", "pwd"];
        (ends.iter().any(|it| name.ends_with(it)) && !name.contains(' ')
            || PASSWORDS.contains(&name))
            && names_a_password(name)
            // The word in each language, and the ones that most people take.
            && !(name.is_ascii() && names.iter().any(|it| PASSWORDS.contains(&it.as_str()) && it != name))
            && !names.iter().any(|it| ["rank", "count", "frequency"].contains(&it.as_str()))
            // It says whose they are. `rank,password` is a list of words.
            && names.iter().any(|it| {
                ["user", "login", "mail", "account", "name", "host", "server", "url", "site"]
                    .iter()
                    .any(|of| it.contains(of))
                    || it == "id"
                    || it.ends_with("_id")
                    || !it.is_ascii()
            })
    });
    let whole = cells.into_iter().filter(|it| it.1);
    whole.map(|it| it.0).collect()
}

/// What a report leaves out of a table: each cell under a name of a secret,
/// whatever it is.
fn secret_cells(body: &str) -> Vec<Range<usize>> {
    static TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)</?t(able|[rhd])\b[^<>]*>").expect("valid table"));
    let is_a_secret = |name: &str| {
        let names = [
            "pass", "pwd", "secret", "token", "hash", "salt", "api_key", "apikey",
        ];
        let name = name.to_lowercase();
        names.iter().chain(PASSWORDS).any(|it| name.contains(it))
    };
    // `password: 'a', user: 'b'` is no first line of a table.
    let is_a_name = |name: &str| !name.contains(['{', '(', '=', ':', '<', '"']);
    let cells = cells_under(body, |name, _| is_a_name(name) && is_a_secret(name));
    let mut found: Vec<_> = cells.into_iter().map(|it| it.0).collect();
    // In a page its first row has the names, unless one stands beside its value.
    let (mut names, mut is_first, mut cell, mut open) = (Vec::new(), true, 0, None);
    for tag in TAG.captures_iter(body) {
        let (whole, kind) = (tag.get(0).expect("whole match"), &tag[1]);
        if let Some((kind, from)) = open.take() {
            let text = from..whole.start();
            let is_one_kind = |of: &[(String, bool)]| of.iter().all(|it| it.0 == of[0].0);
            if is_first {
                names.push((kind, is_a_secret(&body[text])));
            } else if names.get(cell).is_some_and(|it| it.1) && is_one_kind(&names) {
                found.push(text);
            }
            cell += 1;
        }
        if whole.as_str().starts_with("</") {
            continue;
        }
        match kind.to_ascii_lowercase().as_str() {
            "able" => names.clear(),
            "r" => (is_first, cell) = (names.is_empty(), 0),
            kind => open = Some((kind.to_string(), whole.end())),
        }
    }
    found
}

/// The secrets under their names in XML, and the keys of a VPN.
fn secret_fields(text: &str) -> Vec<Range<usize>> {
    static KEYS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:Private|Preshared)Key[ \t]*=[ \t]*([^\s\\"]+)"#).expect("valid keys")
    });
    let signs = [&*SECRET_IN_XML, &*KEYS].into_iter();
    let found = signs.flat_map(|sign| sign.captures_iter(text));
    found
        .filter_map(|it| it.iter().skip(1).flatten().next().map(|it| it.range()))
        .collect()
}

/// Each value of a body under the name of a secret, for a report: in a field, a
/// setting, an element or a cell. A name says more than a value, so in doubt it
/// is more than the secrets.
pub(crate) fn named(text: &str) -> Vec<Range<usize>> {
    const NAME: &str = r"(?:passw(?:or)?d|pwd|passphrase|pass(?:(?-u:\b)|_)|secret|token|salt|credential|(?-u:\b)psk|pw(?-u:\b)|api_?key|[_-]key|(?-i:[a-z]Key)|(?-u:\b)auth(?-u:\b))[\w.-]*";
    static BESIDE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"(?i)"(?:key|id|(?-u:\w){{0,20}}name)"\s*:\s*"[\w.-]*{NAME}""#
        ))
        .expect("valid name")
    });
    static VALUE: LazyLock<Regex> = LazyLock::new(|| {
        let quoted = r#"\\"((?:[^"\\]|\\[^"])*)|"((?:[^"\\]|\\.)*)|'((?:[^'\\]|\\.)*)|`([^`]*)"#;
        let of_a_line = r#"(?m:^)[ \t]*(?:export |- )?[\w.-]*"#;
        Regex::new(&format!(
            r#"(?i)(?:{NAME}|{others})(?:\\?["']?\]?\s{{0,4}}(?:=>|[:=]|&quot;:)\s{{0,4}}(?:{quoted}|(\d{{4,}}))|\s*</(?:t[dh]|dt)>\s*<(?:td|dd)[^<>]*>(?:\s*<[^<>]*>)*([^<]+))|{of_a_line}{NAME}[ \t]*[:=][ \t]*([^\s"'`{{\[(<$=][^\n]*)"#,
            others = PASSWORDS.join("|"),
        ))
        .expect("valid names")
    });
    let values = VALUE.captures_iter(text);
    let values = values.filter_map(|it| Some(it.iter().skip(1).flatten().next()?.range()));
    let mut found: Vec<_> = values.collect();
    let beside = BESIDE.find_iter(text);
    found.extend(beside.filter_map(|name| value_beside(text, name.range())));
    found.extend(secret_fields(text));
    found.extend(secret_cells(text));
    found.retain(|at| {
        let before = text[..at.start].trim_end_matches(|it: char| !it.is_ascii_alphanumeric());
        !(OF_FETCH.contains(&&text[at.clone()]) && before.ends_with("credentials"))
    });
    found
}

pub(super) fn check(
    record: &TransactionRecord,
    words: &FirstWords,
    findings: &mut Vec<ScannerFinding>,
) {
    let Some(response) = &record.response else {
        return;
    };
    let body = response.body_preview.as_str();
    if is_binary_body(response) || body.is_empty() {
        return;
    }
    let essence = response_mime_essence(response);
    let page = matches!(essence.as_str(), "text/html" | "application/xhtml+xml");
    let json = body.trim_start().starts_with(['{', '[']) && !page;
    static SETTINGS: LazyLock<AhoCorasick> =
        LazyLock::new(|| AhoCorasick::new(&SIGNS[..6]).expect("valid signs"));
    let any = |range: Range<usize>| words.which(Of::Credentials)[range].contains(&true);
    let from = findings.len();
    // What a manual shows is made up.
    let answer = Answer::new(record, response);
    let shown = |at: usize| page && answer.is_in_a_sample(at);
    if json && is_api_description(body) {
        return;
    }
    let settings = any(0..6).then(|| SETTINGS.find_iter(body).take(500));
    for sign in settings.into_iter().flatten().map(|it| it.range()) {
        findings.extend(
            secret_setting(record, body, sign)
                .filter(|(_, at)| !shown(*at))
                .map(|it| it.0),
        );
    }
    if any(6..10) {
        findings.extend(service_role(record, body));
    }
    if any(10..12) {
        findings.extend(basic(record, body, &shown));
    }
    if json && any(12..23) {
        findings.extend(password_hash(record, body));
    }
    if any(23..24) {
        findings.extend(private_jwk(record, body, &shown));
    }
    if !page {
        findings.extend(password_of_a_file(record, body, &answer, words));
    }
    if any(3..4) && !page {
        findings.extend(vpn_key(record, body, &answer));
    }
    if json && matches!(record.status, Some(200..=299)) {
        findings.extend(one_time(record, body));
    }
    if any(24..25) {
        findings.extend(key_in_base64(record, body, &shown));
    }
    if any(25..36) && !page {
        findings.extend(password_of_a_command(record, body, &answer));
    }
    if json && any(36..40) {
        findings.extend(password_beside_its_name(record, body, &answer));
    }
    if page {
        findings.extend(password_of_a_form(record, body, &shown, words));
    }
    let mut listed: Vec<String> = Vec::new();
    let mut at = 0;
    findings.retain(|it| {
        at += 1;
        let again = at > from && (listed.contains(&it.evidence) || listed.len() >= MOST);
        if at > from && !again {
            listed.push(it.evidence.clone());
        }
        !again
    });
}

/// A secret under a name of the app's own: `jwtSecret`, `AUTH_CLIENT_SECRET`,
/// `NEXT_PUBLIC_STRIPE_SECRET`. The plain names have a line in `PATTERNS`.
fn secret_setting(
    record: &TransactionRecord,
    body: &str,
    sign: Range<usize>,
) -> Option<(ScannerFinding, usize)> {
    static VALUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^\\*["']?\s{0,4}[:=]\s{0,4}\\*["'`]([^"'`\\\s]{16,200})\\*["'`]"#)
            .expect("valid value")
    });
    let of_a_name = |byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$');
    let bytes = body.as_bytes();
    let before = bytes[..sign.start].iter().rev().take(64);
    let start = sign.start - before.take_while(|it| of_a_name(it)).count();
    let after = bytes[sign.end..].iter().take(16);
    let end = sign.end + after.take_while(|it| of_a_name(it)).count();
    let name = &body[start..end];
    let plain: String = name.chars().filter(char::is_ascii_alphanumeric).collect();
    let plain = plain.to_ascii_lowercase();
    if !["secret", "secretkey", "secretaccesskey", "privatekey"].iter().any(|it| plain.ends_with(it))
        || ["secret", "clientsecret", "secretkey", "apisecret", "awssecretaccesskey", "secretaccesskey"].contains(&plain.as_str())
        // The person's own, to scan with a phone.
        || ["otp", "mfa", "2fa", "twofactor"].iter().any(|it| plain.contains(it))
    {
        return None;
    }
    let to = next_char_boundary(body, (end + 260).min(body.len()));
    let value = VALUE.captures(&body[end..to])?.get(1)?;
    let secret = value.as_str();
    // A key has no other letters, and the evidence ends after four of its bytes.
    if !secret.is_ascii()
        || !generic_secret_value_looks_like_secret(secret)
        || stands_in_for_a_secret(secret)
        || !secret.bytes().any(|byte| byte.is_ascii_digit())
        // A template's variable, a path, or where a vault has it.
        || secret.starts_with(['$', '{', '%', '/', '<'])
        || secret.starts_with("__")
        || secret.contains("://")
        || secret.to_ascii_lowercase().contains("secret")
    {
        return None;
    }
    // For an hour, as a cloud gives an upload.
    let around = &body[previous_char_boundary(body, start.saturating_sub(400))
        ..next_char_boundary(body, (to + 400).min(body.len()))];
    if plain == "accesskeysecret" && contains_ascii_ci(around, "securitytoken") {
        return None;
    }
    let built_in = [
        "NEXT_PUBLIC_",
        "NUXT_PUBLIC_",
        "VITE_",
        "REACT_APP_",
        "VUE_APP_",
        "EXPO_PUBLIC_",
        "GATSBY_",
    ]
    .iter()
    .find(|prefix| name.starts_with(**prefix));
    let built_in = built_in.map_or(String::new(), |prefix| {
        format!(" The build puts each setting that begins with {prefix} into the scripts.")
    });
    let finding = make_finding(
        record,
        Severity::Medium,
        "disclosure",
        SETTING,
        format!(
            "The answer has the value of {name}. Whoever opens the app reads it, and passes for \
             the app wherever that secret is asked for.{built_in}"
        ),
        &body[start..end + value.start() + 4],
    );
    Some((finding, start))
}

/// A password in XML, or those of users in a table.
fn password_of_a_file(
    record: &TransactionRecord,
    body: &str,
    answer: &Answer,
    words: &FirstWords,
) -> Option<ScannerFinding> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)[\w.:-]*(?:passphrase|passw(?:or)?d|pwd)").expect("valid name")
    });
    let starts = body.trim_start_matches('\u{feff}').trim_start();
    let mut left = MOST_SEARCHED;
    let mut hashes = 0;
    let mut is_real = |at: &Range<usize>| {
        let value = &body[at.clone()];
        hashes += usize::from(is_a_hash(value));
        is_a_password(value) && !request_names(record, value, &mut left)
    };
    if starts.starts_with('<') {
        if !words.has(Of::PasswordNames) {
            return None;
        }
        let is_open = |at: usize, open: &str, close: &str| {
            let opened = body[..at].rfind(open);
            opened.is_some_and(|from| !body[from..at].contains(close))
        };
        let mut hash = None;
        let found = PASSWORD_IN_XML.captures_iter(body).take(20);
        let found = found.filter_map(|it| {
            let (whole, value) = (it.get(0)?, it.iter().skip(1).flatten().next()?);
            let shown = whole.start()..value.start();
            let name = NAME.find(&body[shown.clone()])?.as_str();
            // An example, and what a person wrote.
            let told = is_open(whole.start(), "<!--", "-->")
                || is_open(whole.start(), "<![CDATA[", "]]>")
                || !names_a_password(name)
                || body[shown.clone()].contains("#PasswordDigest")
                // A label of an app: `Ancien&#160;mot`.
                || entity_decode(value.as_str()).contains(char::is_whitespace);
            if !told && is_a_hash(value.as_str()) {
                hash.get_or_insert(shown.clone());
            }
            (!told && is_real(&value.range())).then(|| (&body[shown], value.as_str().into()))
        });
        let found: Vec<_> = found.collect();
        if answer.is_of_others() {
            return None;
        }
        if found.is_empty() {
            return Some(hashes_of(record, hashes, &body[hash?]));
        }
        return of_passwords(
            record,
            Severity::High,
            IN_XML,
            "The answer has a password under its name. Whoever reads it signs in with it.",
            &found,
        );
    }
    if starts.starts_with(['{', '[']) {
        return None;
    }
    let names = truncate_evidence(body.lines().next().unwrap_or(""), 120);
    let cells = in_a_table(body);
    let rows = LazyCell::new(|| {
        let mut rows = HashMap::new();
        for cell in &cells {
            *rows.entry(&body[cell.clone()]).or_insert(0) += 1;
        }
        rows
    });
    // A state repeats, and passwords do not. A single row cannot tell, and one
    // word with a number is a state too: `set-2024`.
    let is_a_state = |at: &Range<usize>| {
        let value = &body[at.clone()];
        let parts = value.split(|it: char| !it.is_alphanumeric()).count();
        is_a_slug(value)
            && (cells.len() == 1
                || rows[value] > 1
                || parts == 2
                || !value.contains(|it: char| it.is_ascii_digit()))
    };
    // `kv/prod/db-01`, a UUID, `see-keepass-12` and `4.13.1-r2`.
    static OF_ELSE: LazyLock<Regex> = LazyLock::new(|| {
        let uuid = "(?i:[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})";
        let path = "[a-z0-9._-]+(?:/[a-z0-9._-]+)+";
        Regex::new(&format!(
            r"^(?:{path}|{uuid}|see-.*|v?[0-9]+\.[0-9]+\.[0-9]+[-+.].*)$"
        ))
        .expect("valid form")
    });
    // `pol-std-a1` in one row, `pol-std-b7` in the next: names of something.
    let begins = |at: &Range<usize>| {
        let value = &body[at.clone()];
        value.rfind(['-', '/']).map(|end| &value[..end])
    };
    let beginning = cells.first().and_then(begins);
    let are_names = beginning.is_some()
        && cells.iter().all(|it| begins(it) == beginning)
        && cells
            .iter()
            .any(|it| body[it.clone()] != body[cells[0].clone()]);
    let first = cells.iter().find(|at| {
        is_real(at) && !is_a_state(at) && !are_names && !OF_ELSE.is_match(&body[(*at).clone()])
    });
    if first.is_none() && hashes == 0 {
        return None;
    }
    let path = record.path.to_ascii_lowercase();
    let is_a_form = ["example", "sample", "template"]
        .iter()
        .any(|it| path.contains(it));
    if is_a_form || answer.is_of_others() {
        return None;
    }
    let Some(first) = first else {
        return Some(hashes_of(record, hashes, &names));
    };
    let row = body[..first.start].matches('\n').count();
    // Each page of it is the same one.
    Some(make_finding(
        record,
        Severity::High,
        "disclosure",
        IN_A_TABLE,
        format!("The first line names a column of passwords, and line {} has one that can be read. Whoever has the table signs in as those users.", row + 1),
        names,
    ))
}

/// One finding for all the passwords of an answer, each with what shows of it.
/// The digest of the first alone would put away the others with it.
fn of_passwords(
    record: &TransactionRecord,
    severity: Severity,
    title: &str,
    detail: &str,
    found: &[(&str, String)],
) -> Option<ScannerFinding> {
    let (shown, _) = found.first()?;
    let mut all: Vec<_> = found.iter().map(|it| entity_decode(&it.1)).collect();
    all.sort();
    all.dedup();
    let detail = match all.len() {
        1 => detail.to_string(),
        many => format!("{detail} It has {many} of them."),
    };
    let mut finding = make_finding(record, severity, "disclosure", title, detail, *shown);
    finding.digest = digest(Uuid::nil(), &all.join("\n"));
    Some(finding)
}

/// The fields of a form that have a password already: what shows of each, and
/// the value.
fn fields_of_a_form(text: &str) -> impl Iterator<Item = (Range<usize>, Range<usize>)> + '_ {
    static FIELD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)<input\s[^<>]{0,1000}>").expect("valid field"));
    static OF_A_PASSWORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)\stype\s*=\s*["']?password\b"#).expect("valid field"));
    static VALUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\svalue\s*=\s*(?:"([^"]+)"|'([^']+)'|([^\s"'>]+))"#).expect("valid value")
    });
    static PRESSED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\stype\s*=\s*["']?(?:button|checkbox|image|radio|reset|submit)\b"#)
            .expect("valid field")
    });
    static CALLED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\s(name|id)\s*=\s*["']?([^\s"'>]*)"#).expect("valid name")
    });
    FIELD.find_iter(text).filter_map(move |field| {
        let mut names = CALLED.captures_iter(field.as_str());
        // One without a name is sent nowhere: a page shows how it looks. The
        // `id` is the app's own word, `inputPassword`.
        let first = names.next()?;
        let of_the_form = |it: &regex::Captures| it[1].eq_ignore_ascii_case("name");
        let name = match of_the_form(&first) {
            true => first,
            false => names.find(of_the_form).unwrap_or(first),
        };
        let is_sent = of_the_form(&name);
        let name = name.get(2)?.as_str().trim_end_matches(['[', ']']);
        let is_hidden_by_dots = OF_A_PASSWORD.is_match(field.as_str());
        // `lost-password-nonce` is about one, and has none.
        let lower = name.to_ascii_lowercase();
        let ends = ENDS.iter().any(|it| lower.ends_with(it));
        let is_one = !PRESSED.is_match(field.as_str())
            && (is_hidden_by_dots || ends)
            && (is_hidden_by_dots && is_sent || names_a_password(name));
        let value = VALUE.captures(is_one.then_some(field.as_str())?)?;
        let value = value.iter().skip(1).flatten().next()?;
        if !is_hidden_by_dots && is_a_slug_under(name, value.as_str()) {
            return None;
        }
        let value = value.range();
        let (from, value) = (
            field.start(),
            field.start() + value.start..field.start() + value.end,
        );
        Some((from..value.start, value))
    })
}

/// A form that shows the password it was saved with, and the hash that Domino
/// has in a hidden field of each person.
fn password_of_a_form(
    record: &TransactionRecord,
    body: &str,
    shown: &dyn Fn(usize) -> bool,
    words: &FirstWords,
) -> Option<ScannerFinding> {
    static OF_DOMINO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\((?:G[A-Za-z0-9+/]{19}|[0-9A-F]{32})\)$").expect("valid hash")
    });
    // Each but `pass`.
    if !words.which(Of::PasswordNames)[1..].contains(&true) {
        return None;
    }
    let mut left = MOST_SEARCHED;
    let (mut found, mut hash) = (Vec::new(), None);
    for (field, value) in fields_of_a_form(body).take(200) {
        let value = &body[value];
        let is_a_hash = is_a_hash(value) || OF_DOMINO.is_match(value);
        if !(is_a_hash || is_a_password(value))
            || shown(field.start)
            || request_names(record, value, &mut left)
        {
            continue;
        }
        match is_a_hash {
            true => _ = hash.get_or_insert(&body[field]),
            false => found.push((&body[field], value.to_string())),
        }
    }
    if found.is_empty() {
        return Some(hashes_of(record, 1, hash?));
    }
    of_passwords(
        record,
        Severity::High,
        IN_A_FORM,
        "A field of this form has the password that was saved, behind the dots that a browser shows. Whoever opens the page reads it in its source.",
        &found,
    )
}

/// A setting with its name in one field and a password in the next.
fn password_beside_its_name(
    record: &TransactionRecord,
    body: &str,
    answer: &Answer,
) -> Option<ScannerFinding> {
    let mut left = MOST_SEARCHED;
    let found = named_beside(body).take(200).filter_map(|(name, at)| {
        // Some write `&`, `/` and `<` with a backslash.
        let value = format!("\"{}\"", &body[at.clone()]);
        let password = serde_json::from_str::<String>(&value).ok()?;
        let value = &password;
        let named = body[name.clone()].rsplit('"').nth(1)?;
        // Without the place it is for, a name is that of a field or of a text
        // too: the value has to look like nothing else.
        let is_told = is_of_a_service(named)
            || named.matches(' ').count() < 2
                && value.contains(|it: char| it.is_ascii_digit())
                && !is_a_slug_under(named, value);
        let counts = is_told
            && names_a_password(named)
            && is_a_password(value)
            && !is_a_place(value)
            && !answer.is_quoted(at)
            && !request_names(record, value, &mut left);
        counts.then_some((&body[name], password))
    });
    of_passwords(
        record,
        Severity::High,
        IN_A_SETTING,
        "The answer has a setting of the server with its password. Whoever reads it signs in where the setting belongs.",
        &found.collect::<Vec<_>>(),
    )
}

/// Where a password is, in place of one: a variable, a reference or a file.
fn is_a_place(value: &str) -> bool {
    value.starts_with(['$', '%', '<', '*', '{', '(', '[', '-'])
        // `@pw.txt`, `@Microsoft.KeyVault(...)`
        || value.starts_with('@') && value.contains(['.', '/', '('])
        || ["env:", "fd:", "file:"]
            .iter()
            .any(|it| value.starts_with(it))
        || value.contains('/') && is_a_slug(value)
}

/// Whether a word stands before a command, as in what a person writes: "Use
/// mysql -p...". A log has a prompt there, the time or nothing.
fn is_in_a_sentence(body: &str, command: usize) -> bool {
    if body[command..].starts_with('-') {
        return false;
    }
    let before = body[..command].trim_end_matches(' ');
    let word = before.rsplit(|it: char| !it.is_alphabetic()).next();
    let word = word.unwrap_or("");
    // The `n` of an escaped line.
    !(word == "n" && before.ends_with("\\n"))
        && word.contains(char::is_lowercase)
        && ![
            "do", "env", "exec", "export", "nohup", "run", "sudo", "then", "time",
        ]
        .contains(&word)
}

/// Whether a command in a text is an example for who reads it: in a sentence,
/// or set in, under a line of prose.
fn is_an_example(body: &str, command: usize) -> bool {
    let line = body[..command].rfind('\n').map_or(0, |at| at + 1);
    let before = &body[line..command];
    let above = body[..line].trim_end();
    let last = above.rsplit('\n').next().unwrap_or("");
    let word = before
        .strip_suffix(' ')
        .and_then(|it| it.rsplit(' ').next());
    if !before.trim_start().is_empty() {
        // A step of a build is a line that begins with `Run` too.
        let end = body[command..]
            .find('\n')
            .map_or(body.len(), |at| command + at);
        let is_a_sentence = body[..end].trim_end().ends_with(['.', ':']);
        return word.is_some_and(|it| {
            it == "Run" && is_a_sentence
                || [
                    "Try", "Type", "Use", "or", "run", "try", "type", "use", "using", "with",
                ]
                .contains(&it)
        }) && !before.contains(['$', '+', '#', '-']);
    }
    let is_apart = body[above.len()..line].matches('\n').count() > 1;
    let is_prose = last.ends_with(':') && last.contains(' ');
    !before.is_empty()
        && !before.contains('\t')
        && !last.starts_with([' ', '\t'])
        && !last.ends_with(['{', '|'])
        && !last.is_empty()
        && (is_apart || is_prose)
        || last.starts_with("---") && above.trim_end_matches('-').trim_end().ends_with(']')
}

/// The names of the fields that these places of a JSON text are in. The places
/// are in their order.
fn fields_with<'a>(body: &'a str, places: &[usize]) -> Vec<&'a str> {
    let bytes = body.as_bytes();
    let (mut at, mut name, mut found) = (0, "", Vec::new());
    while let Some(open) = bytes[at..].iter().position(|it| *it == b'"') {
        let from = at + open + 1;
        let mut to = from;
        while to < bytes.len() && bytes[to] != b'"' {
            to += 1 + usize::from(bytes[to] == b'\\');
        }
        let to = to.min(bytes.len());
        while places.get(found.len()).is_some_and(|place| *place < to) {
            found.push(name);
        }
        if found.len() == places.len() {
            break;
        }
        at = (to + 1).min(bytes.len());
        if bytes[at..].iter().find(|it| !it.is_ascii_whitespace()) == Some(&b':') {
            name = body.get(from..to).unwrap_or("");
        }
    }
    found.resize(places.len(), name);
    found
}

/// Whether a field of JSON has what a program ran or said, and not what a
/// person wrote about it.
fn is_of_a_program(field: &str) -> bool {
    const LAST: &[&str] = &[
        "args",
        "arguments",
        "argv",
        "cmd",
        "cmdline",
        "command",
        "commandline",
        "commands",
        "console",
        "entrypoint",
        "exec",
        "history",
        "line",
        "lines",
        "log",
        "logs",
        "message",
        "msg",
        "out",
        "output",
        "processes",
        "run",
        "script",
        "shell",
        "stderr",
        "stdout",
        "test",
        "trace",
    ];
    let words = words_of(field);
    words.last().is_some_and(|it| LAST.contains(&it.as_str()))
        || ["consoletext", "logtext"].contains(&words.concat().as_str())
}

/// Whether the line of a command begins with a prompt or the time, as that of a
/// log does: `content` and `text` are also what a person wrote, with `$ ` before
/// the command.
fn is_at_a_prompt(body: &str, command: usize) -> bool {
    static PROMPT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\s*(?:\+ |\[?(?:[A-Z][a-z]{2} +)*[\dT:.,/ -]*\d\d:\d\d)")
            .expect("valid prompt")
    });
    let before = &body[previous_char_boundary(body, command.saturating_sub(300))..command];
    let from = ["\n", "\\n", ":\"", ": \""]
        .iter()
        .filter_map(|it| Some(before.rfind(it)? + it.len()))
        .max();
    from.is_some_and(|from| PROMPT.is_match(&before[from..]))
}

/// Whether an address says that all of it is there to be learned from. A job
/// that builds a wiki has a log like any other, and a manual a page about logs:
/// the first word says which it is.
fn is_of_a_manual(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or("").to_ascii_lowercase();
    let of_a_log = ["/job/", "/builds/", "/logs", "consoletext"];
    let of_a_log = of_a_log.iter().filter_map(|it| path.find(it)).min();
    path[..of_a_log.unwrap_or(path.len())]
        .split(|it: char| !it.is_ascii_alphanumeric())
        .any(|it| {
            [
                "doc",
                "docs",
                "documentation",
                "example",
                "examples",
                "guide",
                "guides",
                "help",
                "howto",
                "manual",
                "quickstart",
                "samples",
                "tutorial",
                "tutorials",
                "wiki",
            ]
            .contains(&it)
        })
}

/// A command in a log, a build or a history that has a password as its option.
fn password_of_a_command(
    record: &TransactionRecord,
    body: &str,
    answer: &Answer,
) -> Option<ScannerFinding> {
    // The scripts of a manual have its text.
    if answer.is_a_text_for_readers()
        || is_of_a_manual(&record.path)
        || javascript_or_css_response(record, record.response.as_ref()?)
    {
        return None;
    }
    let mut left = MOST_SEARCHED;
    let json = body.trim_start().starts_with(['{', '[']);
    let mut commands = passwords_of_commands(body);
    commands.truncate(200);
    if json {
        let places: Vec<usize> = commands.iter().map(|it| it.0.start).collect();
        let mut fields = fields_with(body, &places).into_iter();
        commands.retain(|(shown, _)| {
            fields.next().is_some_and(|field| {
                is_of_a_program(field)
                    || ["content", "text"].contains(&field) && is_at_a_prompt(body, shown.start)
            })
        });
    }
    commands.retain(|(shown, value)| {
        let text = &body[value.clone()];
        is_a_password(text)
            && !is_a_place(text)
            // `mysql -port 3306`
            && !(text.starts_with("ort") && body[..value.start].ends_with("-p"))
            && !(json && is_in_a_sentence(body, shown.start))
            && !(!json && is_an_example(body, shown.start))
            && !answer.is_quoted(value.clone())
            && !answer.is_in_a_fence(value.start)
            && !request_names(record, text, &mut left)
    });
    let found = commands.into_iter();
    let found = found.map(|(shown, password)| (&body[shown], body[password].to_string()));
    of_passwords(
        record,
        Severity::High,
        OF_A_COMMAND,
        "The answer has a command with a password as its option. Whoever reads it signs in where the command did.",
        &found.collect::<Vec<_>>(),
    )
}

/// A PEM file in Base64, as Kubernetes and the settings of a build keep it.
fn key_in_base64(
    record: &TransactionRecord,
    body: &str,
    shown: &dyn Fn(usize) -> bool,
) -> Option<ScannerFinding> {
    let keys = KEY_IN_BASE64.find_iter(body).take(20);
    let found = keys.filter(|it| !shown(it.start())).map(|key| {
        let line = body[..key.start()].rfind('\n').map_or(0, |at| at + 1);
        let from = previous_char_boundary(body, line.max(key.start().saturating_sub(60)));
        (&body[from..key.start() + 4], key.as_str().to_string())
    });
    of_passwords(
        record,
        Severity::High,
        IN_BASE64,
        "The answer has a private key. Base64 hides it from the eye alone: decoded, it is the PEM file that a server or a person proves who they are with.",
        &found.collect::<Vec<_>>(),
    )
}

/// The key of a VPN, in a file or in the string of a router's API.
fn vpn_key(record: &TransactionRecord, body: &str, answer: &Answer) -> Option<ScannerFinding> {
    let key = WIREGUARD.captures_iter(body).take(20).find_map(|it| {
        let key = it.get(1)?;
        let is_real = !stands_in_for_a_secret(key.as_str()) && !answer.is_quoted(key.range());
        is_real.then_some(key)
    })?;
    let start = body[..key.start()].rfind("PrivateKey")?;
    Some(make_finding(
        record,
        Severity::Medium,
        "disclosure",
        VPN_KEY,
        "The answer has the private key of one end of a VPN. Whoever has it can be that end: a server's key opens the network to all who trust it, a person's is one way in.",
        &body[start..key.start() + 4],
    ))
}

/// The key of a Supabase project that no rule of a row stops. The one for the
/// browser differs from it by one claim.
fn service_role(record: &TransactionRecord, body: &str) -> Option<ScannerFinding> {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\beyJ[A-Za-z0-9_-]{10,200}\.(eyJ[A-Za-z0-9_-]{20,800})\.[A-Za-z0-9_-]{20,}")
            .expect("valid token")
    });
    let token = TOKEN.captures_iter(body).take(100).find(|token| {
        decode_jwt_part(&token[1])
            .and_then(|claims| serde_json::from_str::<Value>(&claims).ok())
            .is_some_and(|claims| {
                claims["role"] == "service_role"
                    && claims["iss"].as_str().is_some_and(|by| by.starts_with("supabase"))
                    // The demo keys of a project on the reader's own machine.
                    && claims["iss"] != "supabase-demo"
            })
    })?;
    let claims = token.get(1)?;
    Some(make_finding(
        record,
        Severity::Critical,
        "disclosure",
        SERVICE_ROLE,
        "The key passes by every row-level security policy of the Supabase project: whoever has \
         it reads and changes all of its tables, users and files.",
        &body[token.get(0)?.start()..claims.end().min(claims.start() + 80)],
    ))
}

/// A name and a password for Basic authentication, encoded or about to be.
fn basic(
    record: &TransactionRecord,
    body: &str,
    shown: &dyn Fn(usize) -> bool,
) -> Option<ScannerFinding> {
    let mut left = MOST_SEARCHED;
    let mut is_real = |pair: &str| {
        let (name, password) = pair.split_once(':').unwrap_or_default();
        // A style in a page that a script encodes has a colon too.
        let is_a_name = |byte: u8| byte.is_ascii_alphanumeric() || b"._-@+\\/".contains(&byte);
        !name.is_empty()
            && name.bytes().all(is_a_name)
            && password.len() >= 4
            && pair.bytes().all(|byte| (b' '..=b'~').contains(&byte))
            && !secret_candidate_is_masked(password)
            && !secret_candidate_is_placeholder(password)
            // As RFC 7617 prints it.
            && pair != "Aladdin:open sesame"
            && !request_names(record, pair, &mut left)
            && !request_names(record, &STANDARD.encode(pair), &mut left)
    };
    let encoded = ENCODED.captures_iter(body).take(20).find_map(|header| {
        let value = header.get(1)?;
        let pair = String::from_utf8(STANDARD.decode(value.as_str()).ok()?).ok()?;
        let start = header.get(0)?.start();
        (is_real(&pair) && !shown(start)).then_some(start..value.start() + 4)
    });
    let evidence = encoded.or_else(|| {
        ABOUT_TO_BE.captures_iter(body).take(20).find_map(|call| {
            let (start, pair) = (call.get(0)?.start(), call.get(1)?);
            let named = pair.start() + pair.as_str().find(':')?;
            (is_real(pair.as_str()) && !shown(start)).then_some(start..named + 1)
        })
    })?;
    Some(make_finding(
        record,
        Severity::High,
        "disclosure",
        BASIC,
        "The answer has a user name and a password for Basic authentication. Whoever reads it \
         signs in with them.",
        &body[evidence],
    ))
}

/// The hash of a password under a name that the rule for passwords does not
/// read: `passwordHash`, `hash`, `digest`.
fn password_hash(record: &TransactionRecord, body: &str) -> Option<ScannerFinding> {
    let is_of_a_password = |name: &str| {
        let name: String = name.chars().filter(char::is_ascii_alphanumeric).collect();
        let name = name.to_ascii_lowercase();
        [
            "passwordhash",
            "passwdhash",
            "passhash",
            "pwdhash",
            "pwhash",
            "hashedpassword",
            "passworddigest",
        ]
        .iter()
        .any(|it| name.contains(it))
    };
    let mut first = None;
    let mut found = std::collections::HashSet::new();
    for hash in HASH.captures_iter(body) {
        let name = &hash[1];
        // Listed as a password, but for `hashedPassword`: that rule wants the
        // word by itself.
        let lower = name.to_ascii_lowercase();
        if ["password", "passwd", "pwd"]
            .iter()
            .filter_map(|it| lower.strip_suffix(it))
            .any(|before| before.is_empty() || before.ends_with(['_', '-']))
        {
            continue;
        }
        let Some(value) = hash
            .get(2)
            .or_else(|| hash.get(3).filter(|_| is_of_a_password(name)))
        else {
            continue;
        };
        // A digest has no form that its first signs tell, and with them each
        // person's would be a finding of its own.
        let form = if hash.get(2).is_some() { 4 } else { 0 };
        first.get_or_insert(hash.get(0)?.start()..value.start() + form);
        found.insert(value.as_str());
    }
    Some(hashes_of(record, found.len(), &body[first?]))
}

fn hashes_of(record: &TransactionRecord, many: usize, shown: &str) -> ScannerFinding {
    let detail = match many {
        1 => "The answer has the hash of a password. Whoever gets it can guess the password without asking the server.".to_string(),
        many => format!("The answer has the hashes of {many} passwords. Whoever gets them can guess the passwords without asking the server."),
    };
    make_finding(
        record,
        Severity::High,
        "disclosure",
        PASSWORD_HASH,
        detail,
        shown,
    )
}

/// The code or the link that proves who has the phone or the address, in the
/// answer to whoever asked for it.
fn one_time(record: &TransactionRecord, body: &str) -> Option<ScannerFinding> {
    // Not `/certificates`: a document has a number too.
    static OF_A_CODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)otp|sms|verif|2fa|mfa|passcode|forgot|reset|(?:^|[/_-])cert(?:[^i]|$|ification|ify)")
            .expect("valid path")
    });
    let mut left = MOST_SEARCHED;
    let at = NAMED.captures_iter(body).take(200).find_map(|pair| {
        let value = pair.get(4).or(pair.get(5))?;
        let text = value.as_str();
        let is_a_code = (4..=8).contains(&text.len()) && text.bytes().all(|it| it.is_ascii_digit());
        // The part of a link that is not guessed.
        let secret = text
            .rsplit(['/', '=', '?', '&'])
            .max_by_key(|part| part.len())?;
        let is_a_token = secret.len() >= 16
            && secret.bytes().any(|it| it.is_ascii_digit())
            && secret.bytes().any(|it| it.is_ascii_alphabetic())
            && !stands_in_for_a_secret(secret)
            && !secret_candidate_is_placeholder(secret);
        let counts = match (pair.get(1), pair.get(2)) {
            (Some(_), _) => is_a_code,
            // A card has a PIN, and an approval has a number.
            (_, Some(_)) => {
                is_a_code && OF_A_CODE.is_match(record.path.split('?').next().unwrap_or(""))
            }
            _ => is_a_token,
        };
        // Who sent the right code gets the token of the next step.
        let is_due = is_a_token && sends_a_code(record);
        // Sent to be checked, it comes back to who knew it.
        (counts && !is_due && !request_names(record, text, &mut left))
            .then_some(pair.get(0)?.start()..value.start())
    })?;
    let name = body[at.clone()].split('"').nth(1).unwrap_or_default();
    Some(make_finding(
        record,
        Severity::High,
        "disclosure",
        ONE_TIME,
        format!(
            "The answer has {name}, which is meant for the owner of the phone or the address \
             alone. If the answer comes without that person's sign-in, whoever asks for one takes \
             the account over."
        ),
        &body[at],
    ))
}

/// Whether a request has the code that a person got by phone or mail, and the
/// server took it.
fn sends_a_code(record: &TransactionRecord) -> bool {
    static CODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"(?i)(?:^|["?&\s])(?:(?:auth|confirm(?:ation)?|email|login|mfa|one_?time|reset|"#,
            r#"security|sms|verif(?:y|ication)|2fa)[_-]?)?(?:code|otp|totp|passcode|pin)"#,
            r#"(?:=|"\s*:\s*"?)[A-Za-z-]*\d[A-Za-z0-9-]{3,11}(?:["&\s,}]|$)"#,
        ))
        .expect("valid code")
    });
    record.status.is_some_and(|status| status < 400)
        && (CODE.is_match(&record.request.body_preview) || CODE.is_match(&record.path))
}

/// The private part of an RSA, EC or Ed25519 key, or a key that signs and
/// verifies, in the form of a JWK.
fn private_jwk(
    record: &TransactionRecord,
    body: &str,
    shown: &dyn Fn(usize) -> bool,
) -> Option<ScannerFinding> {
    static KIND: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""kty"\s*:\s*"(RSA|EC|OKP|oct)""#).expect("valid kind"));
    static PART: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""(?:d"\s*:\s*"([A-Za-z0-9_-]{40,})|k"\s*:\s*"([A-Za-z0-9_-]{20,}))=*""#)
            .expect("valid part")
    });
    KIND.captures_iter(body).take(50).find_map(|kind| {
        let at = kind.get(0)?;
        let from = previous_char_boundary(body, at.start().saturating_sub(4000));
        let from = body[from..at.start()]
            .rfind('{')
            .map_or(from, |open| from + open);
        let to = next_char_boundary(body, (at.end() + 4000).min(body.len()));
        let key = &body[from..to];
        let key = &key[..key.find('}').unwrap_or(key.len())];
        let group = if &kind[1] == "oct" { 2 } else { 1 };
        let (part, value) = PART
            .captures_iter(key)
            .find_map(|part| Some((part.get(0)?.start(), part.get(group)?.start())))?;
        let start = from + part;
        if shown(start) {
            return None;
        }
        Some(make_finding(
            record,
            Severity::High,
            "disclosure",
            PRIVATE_JWK,
            format!(
                "The {} key in this JWK has its private part. Whoever has it signs the tokens \
                 that the key is for, or reads what is encrypted to it.",
                &kind[1]
            ),
            truncate_evidence(&body[start..from + value + 4], 120),
        ))
    })
}

/// A string that code gives a name ending so. In a map its quotes are escaped.
static IN_CODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)(?:secret|token|passw(?:or)?d|(?:api|private|secret|access|signing)_?key)"#,
        r#"(?:\\?["'])?(?-u:\s){0,4}[:=](?-u:\s){0,4}\\?(["'`])([^\s"'`\\]{8,300})\\?["'`]"#,
    ))
    .expect("valid assignment")
});

/// Whether the value of a token or a key is the name that it is kept or sent
/// under, or something that anybody may know: a contract, a digest, the key
/// for the browser, the letters that keys are made of.
fn says_what_it_is(value: &str) -> bool {
    static FORM: LazyLock<Regex> = LazyLock::new(|| {
        let part = "(?:[A-Za-z]+[0-9]{0,4}|[0-9]{1,4})";
        Regex::new(&format!(
            r"^(?:[@_]*{part}(?:[-_.:/+]+{part})+|0x[0-9A-Fa-f]{{40}}|sha(?:256|384|512)-.*|pk_.*)$"
        ))
        .expect("valid form")
    });
    FORM.is_match(value) || value.to_ascii_lowercase().contains("abcdefghij")
}

/// What the names in a source map tell, and the script without them does not. It
/// takes the place of what the rules that go by a name found there. A key that a
/// rule knows by its form is left to that one, which says whose it is.
pub(super) fn in_a_source_map(
    record: &TransactionRecord,
    files: &[crate::source_maps::File],
    findings: &mut Vec<ScannerFinding>,
) -> Option<ScannerFinding> {
    // What a browser may know, and code that runs on nobody's server.
    static OPEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)public|publishable|csrf|xsrf|captcha|maps|firebase|storage|cookie|header|anon|mock|fake|dummy|test|example")
            .expect("valid")
    });
    const BY_NAME: [&str; 4] = [
        super::PASSWORD,
        super::API_KEY_PATTERN,
        super::TOKEN_PATTERN,
        SETTING,
    ];
    let of_the_form: Vec<_> = (findings.iter())
        .filter(|it| it.category == "disclosure" && !BY_NAME.contains(&&*it.title))
        .map(|it| it.evidence.clone())
        .collect();
    let (mut says, mut found, mut known) = (Vec::new(), Vec::new(), Vec::new());
    for file in files {
        let text = file.text.as_deref().unwrap_or("");
        if OPEN.is_match(&file.name) || file.name.contains(".stories.") {
            continue;
        }
        for it in IN_CODE.captures_iter(text).take(1000) {
            let (Some(whole), Some(value)) = (it.get(0), it.get(2)) else {
                continue;
            };
            let before = text[..whole.start()].trim_end_matches(is_of_a_name);
            let upto_value = &text[before.len()..value.start() - 1];
            let name = &upto_value[..upto_value.find(|it| !is_of_a_name(it)).unwrap_or(0)];
            let digits = value.as_str().bytes().filter(u8::is_ascii_digit).count();
            let counts = if name.to_ascii_lowercase().contains("passw") {
                names_a_password(name)
                    && is_a_password(value.as_str())
                    && !is_a_slug_under(name, value.as_str())
                    && password_value_looks_like_secret(value.as_str(), true, true)
            } else {
                digits >= 2
                    && generic_secret_value_looks_like_secret(value.as_str())
                    && !says_what_it_is(value.as_str())
            };
            if !counts || OPEN.is_match(name) || value.as_str().contains("${") {
                continue;
            }
            let one = (upto_value, value.as_str().to_string());
            if of_the_form.iter().any(|it| it.contains(&one.1)) {
                known.push(one);
                continue;
            }
            says.push(format!("{} gives {name} a value in the code.", file.name));
            found.push(one);
        }
    }
    says.truncate(MOST);
    let detail = "The name says that it is a secret, and whoever loads the map has it.";
    let mut severity = Severity::Medium;
    // The evidence can end within the value: that of a setting has four of its bytes.
    let shows = |evidence: &str, (name, value): &(&str, String)| {
        let name = name.split(|it| !is_of_a_name(it)).next().unwrap_or(name);
        value.get(..4).is_some_and(|start| {
            evidence.match_indices(start).any(|(at, _)| {
                let its = evidence[at..].trim_end_matches(['"', '\'', '`', '\\']);
                its.starts_with(&**value) || value.starts_with(its) && evidence.starts_with(name)
            })
        })
    };
    findings.retain(|it| {
        if !BY_NAME.contains(&&*it.title) {
            return true;
        }
        let is_here = found.iter().any(|one| shows(&it.evidence, one));
        if is_here {
            severity = severity.clone().max(it.severity.clone());
        }
        !is_here && !known.iter().any(|one| shows(&it.evidence, one))
    });
    of_passwords(
        record,
        severity,
        IN_A_MAP,
        &format!("{} {detail}", says.join(" ")),
        &found,
    )
}

fn is_of_a_name(it: char) -> bool {
    it.is_alphanumeric() || matches!(it, '_' | '$')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{scan_transaction, ScannerConfig};
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use serde_json::json;

    fn listed(asked: (&str, &str, &str), kind: &str, body: &str) -> Vec<ScannerFinding> {
        let (method, path, sent) = asked;
        let message = |kind: &str, body: &str| {
            serde_json::from_value(json!({
                "headers": [{ "name": "Content-Type", "value": kind }],
                "body_preview": body, "content_type": kind,
            }))
            .unwrap()
        };
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            method.into(),
            "https".into(),
            "example.com".into(),
            path.into(),
            Some(200),
            1,
            message("application/json", sent),
            Some(message(kind, body)),
            vec![],
            None,
            None,
        );
        let mut config = ScannerConfig::default();
        for (rule, on) in &mut config.rules {
            *on = rule == "disclosure";
        }
        scan_transaction(&record, &config)
    }

    /// What is listed for a body, and that no more of the secret is shown than
    /// its first signs.
    fn titles(kind: &str, body: &str, secret: &str) -> Vec<String> {
        let found = listed(("GET", "/a", ""), kind, body);
        for finding in &found {
            assert!(!finding.evidence.contains(secret), "{}", finding.evidence);
            assert!(body.contains(&finding.evidence), "{}", finding.evidence);
        }
        found.into_iter().map(|it| it.title).collect()
    }

    const JSON: &str = "application/json";
    const JS: &str = "application/javascript";
    const HTML: &str = "text/html";
    const SECRET: &str = "Zk3vQ9pLx7Rt2WmN8sYb";

    #[test]
    fn a_secret_under_the_name_of_a_setting_is_told_by_it() {
        for (kind, body) in [
            (
                JS,
                format!(r#"var e={{NEXT_PUBLIC_API_SECRET:"{SECRET}"}}"#),
            ),
            (
                JS,
                format!(r#"const t={{VITE_SIGNING_PRIVATE_KEY:`{SECRET}`}}"#),
            ),
            (
                JS,
                format!(r#"window.env={{AUTH_CLIENT_SECRET:'{SECRET}'}}"#),
            ),
            (JS, format!(r#"r.jwtSecret="{SECRET}""#)),
            (
                JSON,
                format!(r#"{{"oauth":{{"consumerSecret": "{SECRET}"}}}}"#),
            ),
            (
                HTML,
                format!(r#"<script>window.env={{"REACT_APP_HMAC_SECRET":"{SECRET}"}}</script>"#),
            ),
            (
                HTML,
                format!(r#"<script>f.push([1,"{{\"webhookSecret\":\"{SECRET}\"}}"])</script>"#),
            ),
        ] {
            assert_eq!(titles(kind, &body, SECRET), [SETTING], "{body}");
        }
        for (kind, body) in [
            (JS, r#"var e={NEXT_PUBLIC_API_SECRET:""}"#.to_string()),
            (
                JS,
                r#"var e={jwtSecret:process.env.JWT_SECRET_2024}"#.to_string(),
            ),
            (JS, r#"var e={jwtSecret:"${JWT_SECRET_2024}"}"#.to_string()),
            (JS, r#"var e={jwtSecret:"__JWT_SECRET_2024__"}"#.to_string()),
            (JS, r#"var e={jwtSecret:"your_jwt_secret_123"}"#.to_string()),
            (
                JS,
                r#"var e={consumerSecret:"oauth_consumer_secret2"}"#.to_string(),
            ),
            (
                JS,
                r#"var e={signingSecret:"settings.apps.signing"}"#.to_string(),
            ),
            (
                JS,
                r#"r.__SECRET_INTERNALS_DO_NOT_USE={current:"Zk3vQ9pLx7Rt2WmN8sYb"}"#.to_string(),
            ),
            (
                JS,
                r#"var e={appSecret:"xxxxxxxxxxxxxxxxxxxx"}"#.to_string(),
            ),
            (
                JSON,
                r#"{"webhookSecret":"Geheimnis-des-Webhooks","n":1}"#.to_string(),
            ),
            (
                JSON,
                r#"{"jwtSecret":"projects/12/secrets/jwt/versions/3"}"#.to_string(),
            ),
            (JSON, r#"{"appSecret":"****************"}"#.to_string()),
            (
                JSON,
                format!(r#"{{"accessKeySecret":"{SECRET}","SecurityToken":"CAIS"}}"#),
            ),
            // The person's own, and of a payment that the browser makes.
            (
                JSON,
                r#"{"totpSecret":"JBSWY3DPEHPK3PXPJBSWY3DP"}"#.to_string(),
            ),
            (
                JSON,
                r#"{"paymentSecret":"pi_3MtwBwLkdIwHu7ix28a3tqPa_secret_YrKJUKribcBj"}"#
                    .to_string(),
            ),
            (
                HTML,
                format!(r#"<pre>module.exports = {{ jwtSecret: "{SECRET}" }}</pre>"#),
            ),
        ] {
            assert!(titles(kind, &body, "-").is_empty(), "{body}");
        }
    }

    #[test]
    fn a_key_that_passes_by_the_rules_of_supabase_is_critical() {
        let token = |claims: Value| {
            let part = |it: &str| URL_SAFE_NO_PAD.encode(it);
            let text = claims.to_string();
            format!(
                "{}.{}.{}",
                part(r#"{"alg":"HS256","typ":"JWT"}"#),
                part(&text),
                "q".repeat(43)
            )
        };
        let of = |iss: &str, role: &str| {
            token(
                json!({ "iss": iss, "ref": "abcdefghijklmnop", "role": role, "iat": 1, "exp": 2 }),
            )
        };
        let end = "q".repeat(43);
        for (kind, body) in [
            (
                JS,
                format!(
                    r#"createClient("https://x.example.com","{}")"#,
                    of("supabase", "service_role")
                ),
            ),
            (
                JSON,
                json!({ "url": "https://x.example.com", "key": of("supabase", "service_role") })
                    .to_string(),
            ),
            (
                JS,
                format!(
                    r#"a("{}");b("{}")"#,
                    of("supabase", "anon"),
                    of("supabase", "service_role")
                ),
            ),
        ] {
            let found = listed(("GET", "/a", ""), kind, &body);
            assert_eq!(found.len(), 1, "{found:?}");
            assert_eq!(
                (&*found[0].title, &found[0].severity),
                (SERVICE_ROLE, &Severity::Critical)
            );
            assert!(!found[0].evidence.contains(&end));
        }
        for token in [
            of("supabase", "anon"),
            of("supabase", "authenticated"),
            of("supabase-demo", "service_role"),
            of("https://auth.example.com", "service_role"),
            of("supabase", "service_role").replace(&end, ""),
        ] {
            let body = format!(r#"createClient("https://x.example.com","{token}")"#);
            assert!(titles(JS, &body, "-").is_empty(), "{token}");
        }
    }

    #[test]
    fn a_name_and_password_for_basic_authentication_count_where_they_are_real() {
        let of = |pair: &str| STANDARD.encode(pair);
        for (kind, body) in [
            (
                JS,
                format!(
                    r#"fetch(u,{{headers:{{Authorization:"Basic {}"}}}})"#,
                    of("svc:Nq72kLm0xZ")
                ),
            ),
            (
                JS,
                format!(
                    r#"r.setRequestHeader("Authorization","Basic {}")"#,
                    of("svc:Nq72kLm0xZ")
                ),
            ),
            (
                JS,
                format!(
                    r#"d.headers.common['Authorization']='Basic {}'"#,
                    of("svc:Nq72kLm0xZ")
                ),
            ),
            (
                JS,
                r#"h={Authorization:"Basic "+btoa("svc:Nq72kLm0xZ")}"#.to_string(),
            ),
            (
                JSON,
                format!(
                    r#"{{"upstream":{{"authorization":"Basic {}"}}}}"#,
                    of("svc:Nq72kLm0xZ")
                ),
            ),
        ] {
            assert_eq!(
                titles(kind, &body, &of("svc:Nq72kLm0xZ")),
                [BASIC],
                "{body}"
            );
        }
        for (kind, body) in [
            (
                JS,
                r#"h={Authorization:"Basic "+btoa(e+":"+t)}"#.to_string(),
            ),
            (
                JS,
                r#"h={Authorization:"Basic "+btoa("username:password")}"#.to_string(),
            ),
            (
                JS,
                r#"h={Authorization:"Basic "+btoa(`${e}:${t}`)}"#.to_string(),
            ),
            (
                JS,
                "x=btoa(\"<body></body><style>body { color-scheme: light dark; }</style>\")"
                    .to_string(),
            ),
            (
                JS,
                format!(
                    r#"h={{Authorization:"Basic {}"}}"#,
                    of("Aladdin:open sesame")
                ),
            ),
            (
                JS,
                format!(r#"h={{Authorization:"Basic {}"}}"#, of("user:********")),
            ),
            (
                JS,
                r#"h={Authorization:"Basic dGhpcyBpcyBub3QgYSBwYWly"}"#.to_string(),
            ),
            (JS, r#"t="Basic Information about you""#.to_string()),
            (
                HTML,
                format!(
                    r#"<pre>Authorization: "Basic {}"</pre>"#,
                    of("svc:Nq72kLm0xZ")
                ),
            ),
        ] {
            assert!(titles(kind, &body, "-").is_empty(), "{body}");
        }
        // A tool that shows the request it got.
        let body = format!(
            r#"{{"headers":{{"Authorization":"Basic {}"}}}}"#,
            of("svc:Nq72kLm0xZ")
        );
        let sent = of("svc:Nq72kLm0xZ");
        assert!(listed(("POST", "/echo", &sent), JSON, &body).is_empty());
    }

    #[test]
    fn a_password_hash_is_told_by_its_form_or_its_name() {
        let bcrypt = "$2b$12$PS9ChjrF7Z.5PD1Z2EXZ8f39G0rUBBNFDeiTBXOiXU1MRWcf7TAdH";
        let argon =
            "$argon2id$v=19$m=65536,t=3,p=4$c29tZXNhbHQxMjM0$RdescudvJCsgt3ub4b7dWRWJTmaaJObG";
        let django =
            "pbkdf2_sha256$600000$Nq72kLm0xZ1a$3kQv0n5m1xJq8mZs7YbT4wR2uVd6PfGhLcKeXiAoBtM=";
        for body in [
            format!(r#"{{"id":7,"passwordHash":"{bcrypt}"}}"#),
            format!(r#"{{"id":7,"hash":"{bcrypt}"}}"#),
            format!(r#"{{"id":7,"pw":"{argon}"}}"#),
            format!(r#"{{"id":7,"credential":"{django}"}}"#),
            r#"{"id":7,"password_hash":"4ee0d253b0f72f094fb4350e480ba179"}"#.to_string(),
            format!(r#"{{"id":7,"hashedPassword":"{bcrypt}"}}"#),
            format!(r#"{{"id":7,"userPassword":"{argon}"}}"#),
            r#"{"id":7,"passwordDigest":"9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}"#.to_string(),
        ] {
            assert_eq!(titles(JSON, &body, "m1xJq8mZs7"), [PASSWORD_HASH], "{body}");
        }
        // Two people are one finding, and each page of a list is the same one.
        let list = |first: u8| {
            let row =
                |id: u8| format!(r#"{{"id":{id},"passwordHash":"{}{id:02}"}}"#, &bcrypt[..58]);
            format!("[{},{}]", row(first), row(first + 1))
        };
        let found = listed(("GET", "/users?page=1", ""), JSON, &list(10));
        assert_eq!(found.len(), 1);
        assert!(
            found[0].detail.contains("of 2 passwords"),
            "{}",
            found[0].detail
        );
        // One endpoint gives them all away, whoever is asked for.
        let key = |path: &str, hash: &str| {
            let body = format!(r#"{{"passwordHash":"{}"}}"#, hash.repeat(4));
            crate::scanner::finding_dedup_key(&listed(("GET", path, ""), JSON, &body)[0])
        };
        assert_eq!(key("/u/7", "9f86d081"), key("/u/8", "4ee0d253"));
        assert_ne!(key("/u/7", "9f86d081"), key("/me", "9f86d081"));
        // Listed as a password already.
        let hashed = format!(r#"{{"hashed_password":"{bcrypt}"}}"#);
        assert_eq!(listed(("GET", "/a", ""), JSON, &hashed).len(), 1);
        let body = format!(r#"{{"password":"{bcrypt}"}}"#);
        assert_eq!(titles(JSON, &body, "-"), ["Password detected in response"]);
        for (kind, body) in [
            (JSON, r#"{"commitHash":"4ee0d253b0f72f094fb4350e480ba179"}"#.to_string()),
            (JSON, r#"{"fileHash":"9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}"#.to_string()),
            (JSON, r#"{"passwordHash":null}"#.to_string()),
            (JSON, r#"{"passwordHash":"bcrypt"}"#.to_string()),
            (JSON, r#"{"text":"A bcrypt hash begins with $2b$12$ and has 60 signs"}"#.to_string()),
            (JS, format!(r#"var dummy="{bcrypt}""#)),
            (HTML, format!("<pre>{bcrypt}</pre>")),
            (JSON, format!(r#"{{"openapi":"3.0.1","example":{{"hash":"{bcrypt}"}}}}"#)),
        ] {
            assert!(titles(kind, &body, "-").is_empty(), "{body}");
        }
    }

    #[test]
    fn a_code_that_should_come_by_message_counts_in_the_answer() {
        let phone = r#"{"phone":"010-0000-0000"}"#;
        let token = "9f86d081884c7d659a2feaa0c55ad015";
        for (path, sent, body) in [
            (
                "/v1/otp/send",
                phone,
                r#"{"ok":true,"otp":"482913"}"#.to_string(),
            ),
            (
                "/v1/sms",
                phone,
                r#"{"verificationCode":482913}"#.to_string(),
            ),
            (
                "/v1/sms/send",
                phone,
                r#"{"data":{"authNo":"482913"}}"#.to_string(),
            ),
            (
                "/v1/users/7",
                "",
                r#"{"id":7,"smsCode":"4829"}"#.to_string(),
            ),
            (
                "/certification/send",
                phone,
                r#"{"certNo":"482913"}"#.to_string(),
            ),
            ("/member/cert", phone, r#"{"certNum":"482913"}"#.to_string()),
            (
                "/password/forgot",
                phone,
                format!(r#"{{"resetToken":"{token}"}}"#),
            ),
            (
                "/v1/users/7",
                "",
                format!(r#"{{"id":7,"reset_password_token":"{token}"}}"#),
            ),
            (
                "/password/forgot",
                phone,
                format!(r#"{{"resetLink":"https://example.com/reset?token={token}"}}"#),
            ),
            // No code of the person, and one that was wrong.
            (
                "/password/forgot",
                r#"{"country_code":"8200","zip_code":"94107","code":"KR"}"#,
                format!(r#"{{"resetToken":"{token}"}}"#),
            ),
            (
                "/v1/otp/check",
                r#"{"code":"111111"}"#,
                r#"{"ok":false,"otpCode":"482913"}"#.to_string(),
            ),
        ] {
            let found = listed(("POST", path, sent), JSON, &body);
            assert_eq!(found.len(), 1, "{body}: {found:?}");
            assert_eq!(found[0].title, ONE_TIME);
            assert!(!found[0].evidence.contains("4829") && !found[0].evidence.contains(token));
        }
        for (path, sent, body) in [
            (
                "/v1/otp/send",
                phone,
                r#"{"otpLength":6,"otpExpiresIn":180000}"#,
            ),
            (
                "/v1/otp/send",
                phone,
                r#"{"otp":true,"otpCode":null,"verificationCode":""}"#,
            ),
            (
                "/v1/otp/send",
                phone,
                r#"{"code":"0000","resultCode":200000}"#,
            ),
            (
                "/v1/otp/send",
                phone,
                r#"{"otp":"******","verificationCode":"required"}"#,
            ),
            // The next step of who had the code.
            (
                "/v2/auth/reset",
                r#"{"email":"a@example.com","code":"2837"}"#,
                &format!(r#"{{"ok":true,"reset_token":"{token}"}}"#),
            ),
            (
                "/v2/auth/reset",
                "email=a%40example.com&otp=482913",
                &format!(r#"{{"ok":true,"resetToken":"{token}"}}"#),
            ),
            // It comes back to who sent it.
            (
                "/v1/otp/check",
                r#"{"otp":"482913"}"#,
                r#"{"otp":"482913","ok":true}"#,
            ),
            // The approval of a card, and a meeting.
            ("/v1/payments/7", "", r#"{"authNo":"482913","card":"****"}"#),
            ("/v1/meetings/7", "", r#"{"passcode":"482913"}"#),
            // The number of a document.
            (
                "/api/certificates?page=1",
                "",
                r#"{"items":[{"id":7,"certNo":"20240017"}]}"#,
            ),
            ("/api/certificate/7", "", r#"{"certNo":"20240017"}"#),
            (
                "/v1/settings",
                "",
                r#"{"resetUrl":"https://example.com/account/reset-password"}"#,
            ),
            (
                "/v1/settings",
                "",
                r#"{"resetToken":"your_reset_token_here_1"}"#,
            ),
        ] {
            let found = listed(("POST", path, sent), JSON, body);
            assert!(found.is_empty(), "{body}: {found:?}");
        }
        let script = r#"var e={otp:"482913","smsCode":"482913"}"#;
        assert!(listed(("GET", "/a.js", ""), JS, script).is_empty());
    }

    #[test]
    fn the_private_part_of_a_jwk_counts() {
        let long = "Ab1Cd2Ef3Gh4".repeat(12);
        let (n, d) = (&long[..86], &long[3..89]);
        for (kind, body) in [
            (
                JSON,
                format!(r#"{{"keys":[{{"kty":"RSA","n":"{n}","e":"AQAB","d":"{d}","p":"x"}}]}}"#),
            ),
            (
                JSON,
                format!(
                    r#"{{"d":"{}","crv":"P-256","kty":"EC","x":"a","y":"b"}}"#,
                    &d[..43]
                ),
            ),
            (
                JSON,
                format!(
                    r#"{{"keys":[{{"kty": "oct", "kid": "1", "k": "{}"}}]}}"#,
                    &d[..43]
                ),
            ),
            (
                JS,
                format!(
                    r#"var k={{"kty":"OKP","crv":"Ed25519","x":"a","d":"{}"}}"#,
                    &d[..43]
                ),
            ),
        ] {
            assert_eq!(titles(kind, &body, &d[..20]), [PRIVATE_JWK], "{body}");
        }
        for (kind, body) in [
            (
                JSON,
                format!(r#"{{"keys":[{{"kty":"RSA","n":"{n}","e":"AQAB","kid":"a"}}]}}"#),
            ),
            (
                JSON,
                format!(r#"{{"keys":[{{"kty":"RSA","n":"{n}"}}],"d":"{d}"}}"#),
            ),
            (JSON, r#"{"kty":"EC","d":"","x":"a"}"#.to_string()),
            (JSON, r#"{"kty":"oct","k":"short"}"#.to_string()),
            (
                JS,
                r#"switch(e.kty){case"RSA":return{"kty":"RSA","d":e.d}}"#.to_string(),
            ),
            (
                HTML,
                format!(r#"<pre>{{"kty":"RSA","n":"{n}","d":"{d}"}}</pre>"#),
            ),
        ] {
            assert!(titles(kind, &body, "-").is_empty(), "{body}");
        }
    }

    #[test]
    fn a_password_in_xml_counts_under_its_name_in_each_form() {
        const XML: &str = "text/xml";
        const WORD: &str = "made-up-word-7Q";
        for body in [
            "<settings><server><id>a</id><password>WORD</password></server></settings>",
            "<unattend><AutoLogon><Password>\n<Value>WORD</Value>\n<PlainText>true</PlainText></Password></AutoLogon></unattend>",
            "<config><password><![CDATA[WORD]]></password></config>",
            "<property name=\"connection.password\">WORD</property>",
            "<beans><property name=\"password\" value=\"WORD\"/></beans>",
            "<configuration><add key=\"SmtpPassword\" value=\"WORD\"/></configuration>",
            "<beans><property name=\"dbPassword\"><value>WORD</value></property></beans>",
            "<plist><dict><key>password</key>\n<string>WORD</string></dict></plist>",
            "<web-app><context-param><param-name>db.password</param-name><param-value>WORD</param-value></context-param></web-app>",
            "<soap:Envelope><ns2:user><ns2:userPassword>WORD</ns2:userPassword></ns2:user></soap:Envelope>",
            // What else the element says is not its name.
            "<smtp><password required=\"true\" label=\"SMTP\">WORD</password></smtp>",
            "<user name=\"ann\"><password expires=\"2027-01-01\">WORD</password></user>",
        ] {
            let body = format!("<?xml version=\"1.0\"?>\n{}", body.replace("WORD", WORD));
            for kind in [XML, "application/octet-stream"] {
                assert_eq!(titles(kind, &body, WORD), [IN_XML], "{body}");
            }
            for kept in [
                format!("<a><!-- {body} --></a>"),
                format!("<post><body><![CDATA[I use {}]]></body></post>", body.replace("<![CDATA[", "").replace("]]>", "")),
                body.replace(WORD, "${DB_PASSWORD}"),
                body.replace(WORD, "{COQLCE6DU6GtcS5P=}"),
                body.replace(WORD, "**********"),
                body.replace(WORD, "ENC(G6N718UuyPE5bHyWKyuLQSm02auQPUtm)"),
                body.replace(WORD, "{AES}8f2kQ0zXw1aa3bT7yN5cVg=="),
                body.replace(WORD, "Kennwort"),
                body.replace(WORD, "Your new password"),
                body.replace(WORD, ""),
            ] {
                assert_eq!(titles(XML, &kept, "-"), [""; 0], "{kept}");
            }
            assert_eq!(titles(HTML, &body, "-"), [""; 0], "{body}");
            // What the person typed.
            let sent = json!({ "a": WORD }).to_string();
            assert!(listed(("POST", "/a", &sent), XML, &body).is_empty(), "{body}");
        }
        for body in [
            "<policy><minPassword>8</minPassword><lastPassword>2026-01-02T10:00:00Z</lastPassword></policy>",
            "<user><passwordExpired>made-up-word-7Q</passwordExpired></user>",
            "<element name=\"password\" type=\"xs:string\"/>",
            "<resources><string name=\"password\">Kennwort</string></resources>",
            "<resources><string name=\"password\">@string/pw_label</string></resources>",
            "<resources><string name=\"hint_password\">At_least_8</string></resources>",
            "<config><resetPassword>by-email-1</resetPassword></config>",
            "<root><data name=\"OldPassword\"><value>Ancien&#160;mot</value></data></root>",
            "<root><data name=\"NewPassword\"><value>Neues&#xA0;Kennwort&#160;2</value></data></root>",
            "<form><field name=\"password\">text_field</field></form>",
            "<EditText android:inputType=\"textPassword\" name=\"password\" value=\"pw-hint-1\"/>",
            "<a:Password Type=\"http://example.com/#PasswordDigest\">bWFkZS11cC13b3JkLTdR</a:Password>",
        ] {
            assert_eq!(titles(XML, body, "-"), [""; 0], "{body}");
        }
    }

    #[test]
    fn a_table_with_the_passwords_of_users_is_told_by_its_first_line() {
        let row = |by: &str| {
            format!("id{by}email{by}password\n1{by}ann@example.com{by}made-up-7Q\n2{by}bob@example.com{by}not-real-8Z\n")
        };
        for body in [
            row(","),
            row(";"),
            row("\t"),
            format!("\u{feff}{}", row(",")),
        ] {
            assert_eq!(titles("text/csv", &body, "made-up"), [IN_A_TABLE], "{body}");
            let hidden = secret_cells(&body);
            let hidden: Vec<_> = hidden.into_iter().map(|it| &body[it]).collect();
            assert_eq!(hidden, ["made-up-7Q", "not-real-8Z"], "{body}");
            assert_eq!(titles(HTML, &body, "-"), [""; 0], "{body}");
        }
        for name in ["Passwort", "Mot de passe", "비밀번호", "パスワード"] {
            let body =
                format!("\u{feff}\"Nr\";\"Name\";\"{name}\"\n\"7\";\"ann\";\"made-up-7Q\"\n");
            assert_eq!(titles("text/csv", &body, "made-up"), [IN_A_TABLE], "{body}");
            assert_eq!(secret_cells(&body).len(), 1, "{body}");
        }
        for body in [
            "id,email,password\n",
            "id,email,password\n1,ann@example.com,\n",
            "id,email,password\n1,ann@example.com,********\n",
            "field,label,password\nlogin,Login,required\n",
            "id,email,password_changed\n1,ann@example.com,2026-01-02\n",
            "Your password, please\nmade-up,made-up-7Q\n",
            "Kundennr;Passwort vergessen\n7;made-up-7Q\n",
            "password\nmade-up-7Q\n",
            // What stands for one, and a column that says something of it.
            "id,email,password\n1,ann@example.com,(hidden)\n",
            "id,email,password\n1,ann@example.com,Bi****17\n",
            "id,email,password\n1,ann@example.com,vault:v1:bWFkZS11cA==\n",
            "id,email,password\n1,ann@example.com,12/29/2026\n",
            "id,email,password\n1,ann@example.com,1735430400\n",
            "id,email,has_password\n1,ann@example.com,enabled_2fa\n",
            "id,email,must_change_password\n1,ann@example.com,next-login-1\n",
            "key,forgot_password\nde,Passwort-vergessen-1?\n",
            "rank,password\n1,password1\n2,made-up-7Q\n",
            "| user | password |\n|---|---|\n| ann | made-up-7Q |\n",
            // A rule for one, the most used ones, the word in each language.
            "site_id,min_password,reset_url\n7,Min12+Digit,https://example.com/r\n",
            "site_id,password_policy,url_reset_password\n7,Strong-12,app.link/Reset-2\n",
            "rank,password,count,name\n1,qwerty123A,371612,Top 25\n",
            "id,password,frequency\n1,qwerty123A,371612\n",
            "id;password;passwort;mot de passe;senha\n7;Password-2;Kennung-2;Mot-2-passe;Senha-2a\n",
            "id,name,pwd,category\n1,Ann Example,PWD-2024-00012,visual\n",
            "user|last_login|pwd\nann|2026-01-01|set-2024\nbob|2026-01-02|unset-1x\n",
            "user,password\nann,needs_reset_1\nbob,needs_reset_1\n",
            "user,password\nann,x-hidden-1\n",
            "name,icon_password\nform,Lock-24px\n",
            "id,name,Field password\n1,Login,Input-3A\n",
            "id,name,example_password\n1,Login,Made-up-7Q\n",
            // Where a vault has it, and the name of what it is.
            "name,host,username,password\ndb1,db01,root,kv/prod/db-01\ndb2,db02,root,kv/prod/db-02\n",
            "name,host,password\ndb1,db01,vault/shop/db1\ndb2,db02,secret/web/a2\n",
            "name,host,password\ndb1,db01,see-keepass-12\ndb2,db02,see-vault-7\n",
            "id,name,password\n1,ann,0b6f3a0e-3f0e-4c3a-9d52-7f3b1c2d4e5f\n2,bob,1c7a4b1f-4a1f-4d4b-8e63-8a4c2d3e5f60\n",
            "id,name,password\n1,Standard,Pol-Std-A1\n2,Admin,Pol-Std-B7\n",
            "name,host,password\ndb1,db01,4.13.1-r2\ndb2,db02,5.0.2-r1\n",
        ] {
            assert_eq!(titles("text/csv", body, "-"), [""; 0], "{body}");
        }
        // Nobody signs in with a hash, but it can be guessed.
        for hash in [
            "$2y$10$abcdefghijklmnopqrstuuJ6cPOt8N5p1h1c4bYyY8sH9kE4XjTqW".to_string(),
            "0123456789abcdef".repeat(2),
            "0123456789abcdef".repeat(4),
            "pbkdf2_sha256$260000$abc$bWFkZS11cC13b3Jk".to_string(),
        ] {
            let body = format!("id,email,password\n1,ann@example.com,{hash}\n");
            assert_eq!(titles("text/csv", &body, &hash), [PASSWORD_HASH], "{body}");
            let body = format!("<?xml version=\"1.0\"?><user><password>{hash}</password></user>");
            assert_eq!(titles("text/xml", &body, &hash), [PASSWORD_HASH], "{body}");
        }
        for body in [
            "user,password\nann,kettle-77\nbob,Birch-Rain-63\n",
            "user,password\nann,SUMMER2026\nbob,SUMMER-2026\n",
            "host,port,db_password\ndb1,5432,xK9mQ2vL7pR4\n",
            "url,username,password\nhttps://example.com,ann,Birch-Rain-63\n",
            "account;smtp_pwd\nann;Birch-Rain-63\n",
            "server\tlogin\tpasswd\ndb1\tann\tBirch-Rain-63\n",
            "name,exchange_password\nann,Birch-Rain-63\n",
            "ID,Benutzername,Passwort\n1,ann,Birch-Rain-63\n",
            "site,ftp password hint,ftp_password\na,dog,Birch-Rain-63\n",
            "employee_id,initialPassword\n7,Birch-Rain-63\n",
            "mail,keystore_passphrase\nann@example.com,Birch-Rain-63\n",
            "file_name,share_url,link_password\na.pdf,https://example.com/s/1,Birch-Rain-63\n",
            // Words, and what `openssl rand -hex` makes.
            "id,email,password\n1,ann@example.com,birch-lamp-42\n2,bob@example.com,birch-river-17\n",
            "username,password\nann,9f8e7d6c\nbob,1a2b3c4d5e\n",
            "user,pwd\nann,set-2024\nbob,birch-lamp-42\neve,set-2024\n",
        ] {
            assert_eq!(titles("text/csv", body, "-"), [IN_A_TABLE], "{body}");
        }
        let form = listed(("GET", "/import-template.csv", ""), "text/csv", &row(","));
        assert!(form.is_empty(), "{form:?}");
    }

    /// Each row: the type, the body and what is due. The secret is `Birch`
    /// and more.
    fn check_all(rows: &[(&str, &str, &str)]) {
        for (kind, body, due) in rows {
            let due: &[&str] = if due.is_empty() { &[] } else { &[due] };
            assert_eq!(titles(kind, body, "Birch"), due, "{body}");
        }
    }

    /// A person's app encrypts it, and the server never has the password.
    const OF_BITWARDEN: &str = "2.T8sN1kX2mP4vR7tY0a==|dbQ8sN1kX2mP4vR7tY0w==|wyQ8sN1kX2mP4vR7tY0wZ3bC5dE6fG7hI8jK9lM0+/0=";

    #[test]
    fn a_password_that_a_product_gives_encrypted_is_none() {
        for value in [
            "$encrypted$",
            "$7$cGFzcw0QmZr1Qh3k0bq7x9mZ1Yt2==",
            OF_BITWARDEN,
        ] {
            let body = json!({ "login": { "username": "ann", "password": value } }).to_string();
            let found = listed(("GET", "/a", ""), JSON, &body);
            assert!(found.is_empty(), "{body}: {found:?}");
        }
    }

    #[test]
    fn a_password_beside_its_name_or_behind_a_command_counts() {
        const TEXT: &str = "text/plain";
        check_all(&[
            (JSON, r#"{"settings":[{"key":"email.from","value":"a@example.com"},{"key":"email.smtp_password.secured","value":"Birch%Canoe17","inherited":false}]}"#, IN_A_SETTING),
            (JSON, r#"{"containerDefinitions":[{"environment":[{"name":"DB_PASSWORD","value":"Birch-Canoe17"}]}]}"#, IN_A_SETTING),
            (JSON, r#"[{"propertyName":"smtp.password","propertyValue":"Birch-Canoe17"}]"#, IN_A_SETTING),
            (JSON, r#"[{"name":"DB_PASSWORD","value":"arn:aws:secretsmanager:eu:1:secret:db"}]"#, ""),
            (JSON, r#"[{"variable_type":"env_var","value":"Birch-Canoe17","protected":true,"key":"DEPLOY_PWD"}]"#, IN_A_SETTING),
            // As Go, PHP and Python write some letters.
            (JSON, r#"[{"name":"smtp.password","value":"Birch\u0026Canoe17"}]"#, IN_A_SETTING),
            (JSON, r#"[{"name":"smtp_password","value":"Birch\/Canoe17"}]"#, IN_A_SETTING),
            (JSON, r#"[{"name":"smtp_password","value":"Birch\"Canoe\\17"}]"#, IN_A_SETTING),
            (JSON, r#"[{"name":"smtp_password","value":"\u003cset in the vault\u003e"},{"name":"db_password","value":"\u002a\u002a\u002a\u002a\u002a\u002a\u002a\u002a1"}]"#, ""),
            // A label, a place, a rule, and a field of a form.
            (JSON, r#"[{"key":"login.password","value":"Kennwort"},{"key":"forgot_password","value":"Kennwort vergessen?"}]"#, ""),
            (JSON, r#"[{"name":"DB_PASSWORD","value":"${ssm:/shop/db}"},{"name":"DB_PASSWORD","value":"********"}]"#, ""),
            (JSON, r#"[{"key":"password_policy","value":"min-12-chars-1-digit"},{"name":"password","type":"password","value":""}]"#, ""),
            (TEXT, "+ sqlplus -s erpadm/Birch_Stove88@//db1.example.com:1521/ERP @a.sql\n+ sshpass -p Birch_Stove88 scp a.war ann@example.com:/srv/\n", OF_A_COMMAND),
            (TEXT, ":w !mysql -h db1.example.com -u shop_rw -pBirch!Kestrel88 shop\n", OF_A_COMMAND),
            (TEXT, "$ curl -sS -u ann:Birch-Kestrel88 https://example.com/a\n", OF_A_COMMAND),
            (JSON, r#"{"log":"+ PGPASSWORD=Birch-Kestrel88 psql -h db1\n"}"#, OF_A_COMMAND),
            (TEXT, "+ sshpass -p **** scp a.war ann@example.com:/srv/\n+ mysql -u shop -p$DB_PASS shop\n+ mysql -u shop -p shop\n", ""),
            (TEXT, "+ curl --user ann:Birch-Kestrel88 https://example.com/a\n$ docker login -u ann -p Birch-Kestrel88 example.com\n+ ./deploy --db-host db1 --password Birch-Kestrel88\n", OF_A_COMMAND),
            (TEXT, "+ docker login -u ann --password-stdin\n+ a --password --verbose-2\nredis-cli -a\nredis-cli-2 ping\n", ""),
            // What an assistant or a person shows to somebody.
            (JSON, r#"{"post":{"title":"mysql in a script","content":"Use mysql -u root -pBirch-Kestrel88 shop, or a file."}}"#, ""),
            (JSON, r#"{"id":7,"author":"ann","body":"Try this:\n```\nsshpass -p Birch_Stove88 ssh a\n```"}"#, ""),
            (HTML, "<p>Run it:</p><pre>sshpass -p Birch_Stove88 ssh ann@example.com</pre>", ""),
        ]);
        // Sealed Secrets of Kubernetes, and the KMS of Google.
        let [sealed, of_google] =
            ["AgBy3i4O", "CiQAk7Qx"].map(|it| it.to_string() + &"J8sK2mPq7Vx".repeat(6));
        // A flag, a link, a template, a rule, a label, the name of a picture.
        for (name, value) in [
            ("reset_password", "d-f43daeeaef504760851f727007e0b5d0"),
            ("forgot_password", "variant-b2"),
            ("Change password", "nav-change-02"),
            ("Username & password", "basic-auth-1"),
            ("strongest password", "Tr0ub4dor-3"),
            ("hash_algorithm_password", "argon2id-v19"),
            ("min_length_password", "min-12-chars"),
            ("policy.password", "Min12+Digit"),
            ("icon-password", "lock-24px"),
            ("field.password", "spacing-04"),
            ("element_id_password", "input-3a"),
            ("url_reset_password", "app.link/reset-2"),
            ("screen_change_password", "screen_v3"),
            ("login.password", "Adgangskode*"),
            ("form.password", "Salasana*"),
            ("wifi_password", "Wi-Fi-heslo"),
            ("DB_PASSWORD_LABEL_PASSWORD", "Kennwort-DB*"),
            // What Jasypt, WebLogic, KMS, .NET and ejson encrypted, and a place.
            ("DB_PASSWORD", "ENC(G6N718UuyPE5bHyWKyuLQSm02auQPUtm)"),
            (
                "DB_PASSWORD",
                "ENC[AES256_GCM,data:8f2kQ0zXw1aa,iv:3bT7yN5cVg==,tag:x9mZ1Yt2,type:str]",
            ),
            ("DB_PASSWORD", &sealed),
            ("DB_PASSWORD", &of_google),
            ("DB_PASSWORD", "{AES256}8f2kQ0zXw1aa3bT7yN5cVg=="),
            (
                "DB_PASSWORD",
                "AQICAHhS3k0bq7x9mZ1Yt2rW5cVn8uJ4eLp6oKi0aDfGhQ==",
            ),
            ("DB_PASSWORD", "CfDJ8NrAkSldwD9CpLRyOtm6FiJB1Jr"),
            ("DB_PASSWORD", "EJ[1:Fl8ZdmxZ2k:9b2Z:7x]"),
            ("DB_PASSWORD", "ssm:/shop/prod/db1"),
            // AWX, Splunk, CircleCI and Bitwarden.
            ("DB_PASSWORD", "$encrypted$"),
            (
                "DB_PASSWORD",
                "$7$cGFzcw0QmZr1Qh3k0bq7x9mZ1Yt2rW5cVn8uJ4eLp6oKi0aDf==",
            ),
            ("DB_PASSWORD", "xxxx7Kd9"),
            ("DB_PASSWORD", OF_BITWARDEN),
            (
                "DB_PASSWORD",
                "@Microsoft.KeyVault(SecretUri=https://kv1.example.com/secrets/db1/)",
            ),
            ("DB_PASSWORD", "Bi****17"),
            ("DB_PASSWORD", "•••••••• (set 2025)"),
            ("Password", "auth_type_2"),
            ("password", "state.form.f2"),
            ("max_retries_password", "Tries-5x"),
            ("password", "0b6f3a0e-3f0e-4c3a-9d52-7f3b1c2d4e5f"),
            ("reset_user_password", "Tpl-reset-2"),
            ("Your password", "Step-2-of-4"),
            ("old_password", "mysql_native_1"),
            ("login.password", "auth/step-2"),
        ] {
            let body = json!([{ "name": name, "value": value }]).to_string();
            let found = listed(("GET", "/a", ""), JSON, &body);
            assert!(found.is_empty(), "{body}: {found:?}");
        }
        for (name, value) in [
            ("exchange.password", "Birch-Canoe17"),
            ("smtp.password", "kettle-blue-77"),
            ("DB_PASSWORD", "shop-db-2026"),
            ("PASSWORD", "shop-db-2026"),
            ("spring.datasource.password", "kettle-blue-77"),
            ("ldapBindPassword", "kettle-blue-77"),
            ("dbpassword", "kettle-blue-77"),
            ("SMTP password", "Birch-Canoe17"),
            ("keystore_passphrase", "kettle-blue-77"),
            ("x_password", "Birch-Canoe17"),
            ("password", "Birch-Canoe17"),
            ("admin_password", "xK9mQ2vL7pR4"),
            ("app.password", "hunter2x9"),
            ("rabbitmq.default_pwd", "kettle-blue-77"),
            // The word that ends the name says what it is of.
            ("NEXT_PUBLIC_ADMIN_PASSWORD", "Birch-Canoe17"),
            ("LABEL_STUDIO_PASSWORD", "Birch-Canoe17"),
            ("MESSAGE_BROKER_PASSWORD", "Birch-Canoe17"),
            ("STEP_CA_PASSWORD", "Birch-Canoe17"),
            ("MAX_DB_PASSWORD", "Birch-Canoe17"),
            ("TEMPLATE_DB_PASSWORD", "Birch-Canoe17"),
            ("PAGE_CACHE_PASSWORD", "Birch-Canoe17"),
            ("DEMO_FTP_PASSWORD", "Birch-Canoe17"),
            ("PRESET_DB_PASSWORD", "Birch-Canoe17"),
            ("WiFi Password", "Birch-Canoe17"),
            ("Default password", "Birch-Canoe17"),
            ("wifi_password", "birch-canoe-17"),
            ("SMTP_PASSWORD", "@dm1nCanoe"),
            // One that looks like what another tool makes of one.
            ("SMTP_PASSWORD", "xxxxCanoe17"),
            ("SMTP_PASSWORD", "2.Birch|Canoe17"),
        ] {
            let body = json!([{ "name": name, "value": value }]).to_string();
            let found = listed(("GET", "/a", ""), JSON, &body);
            let found: Vec<_> = found.iter().map(|it| it.title.as_str()).collect();
            assert_eq!(found, [IN_A_SETTING], "{body}");
        }
        let log = "+ sshpass -p Birch_Stove88 scp a.war ann@example.com:/srv/\n";
        let found = listed(("GET", "/job/shop/7/consoleText", ""), TEXT, log);
        assert_eq!(found[0].title, OF_A_COMMAND);
        // The command ends where the next one begins, and in the text of a
        // document it is an example.
        for (path, kind, body) in [
            ("/job/1/log", TEXT, "+ docker login ghcr.io -u ci --password-stdin && docker run -d -p 8080:8080/tcp shop:1.2\n"),
            ("/job/2/log", TEXT, "+ docker login -u ci --password-stdin example.com < pw && docker compose -p shop-ci-42 up -d\n"),
            ("/job/3/log", TEXT, "$ echo $PW | docker login -u ci --password-stdin example.com; mkdir -p dist/app-v2\n"),
            ("/job/4/log", TEXT, "+ sshpass -e ssh ann@example.com 'mkdir -p releases/20261229-r2 && tar xz'\n"),
            ("/job/5/log", TEXT, "+ mysql --login-path=ci shop < a.sql || mkdir -p /tmp/backup-2026\n"),
            ("/job/6/log", TEXT, "+ mysqldump --login-path=ci shop | ssh example.com tee -p dump-2026.sql\n"),
            ("/job/7/log", TEXT, "$ npm test -- --pass tests/unit-2\n$ vault login --password env:VAULT_PW1\n$ gpg --batch --passphrase file:key-1.txt\n"),
            ("/job/8/log", TEXT, "+ redis-cli ping && ls -a dir-2026/a\n+ sqlplus -v; cp ora_1/file_2026 .\n"),
            ("/api/ps", JSON, r#"{"processes":[{"cmd":"mysqldump --defaults-extra-file=/etc/my.cnf shop -port3306x"}]}"#),
            ("/assets/js/17896441.main.js", "application/javascript", r#"x("code",{children:"docker login -u admin -p Harbor12345 example.com\n"})"#),
            ("/js/cli-help.js", "application/javascript", r#"export const help="Usage\n  --pass phrase1st the first\n";"#),
            ("/1/indexes/docs/query", JSON, r#"{"hits":[{"content":"redis-cli -a s3cr3tpass ping","type":"content"}]}"#),
            ("/_/api/v3/search/?q=a", JSON, r#"{"results":[{"blocks":[{"content":"mysqldump -u root -pS3cr3tPw9 shop"}]}]}"#),
            ("/v2/repositories/library/mysql/", JSON, r#"{"full_description":"Connect:\n\n    mysql -hsome-mysql -uexample-user -pS3cr3tPw9\n"}"#),
            ("/api/page", JSON, r#"{"slug":"deploy","markdown":"Then:\n\n    sshpass -p S3rverPass9 ssh a\n"}"#),
            ("/docs/api/run.json", JSON, r#"{"command":"curl -u alice:wonder1and https://example.com/v1/me"}"#),
            ("/docs/quickstart.txt", TEXT, "Quick start\n\n  mysql -u root -pMyN3wP4ss! shop\n"),
            ("/install.txt", TEXT, "INSTALLATION\n\n1. Create the database:\n\n   mysql -u root -pMyN3wP4ss! -e \"CREATE DATABASE shop\"\n"),
            ("/a/install.adoc", TEXT, "= Installation\n\n[source,bash]\n----\nmysql -u root -pMyN3wP4ss! shop\n----\n"),
            ("/notes.txt", TEXT, "Run mysql -u root -pMyN3wP4ss! shop to open it.\n"),
            // Without a prompt, a text is what somebody wrote. The index of a
            // manual puts a page on one line, with `$ ` and the time in it.
            ("/api/messages", JSON, r#"[{"id":1,"text":"mysql -u root -pMyN3wP4ss! shop"}]"#),
            ("/search/search_index.json", JSON, r#"{"docs":[{"text":"Start the database and log in: $ mysql -h 127.0.0.1 -u root -pMyN3wP4ss! shop"}]}"#),
            ("/1/indexes/a/query", JSON, r#"{"hits":[{"content":"$ docker login -u ci -p MyN3wP4ss! example.com"}]}"#),
            ("/index.json", JSON, r#"[{"content":"Back it up at 03:10 with mysqldump -u root -pMyN3wP4ss! shop"}]"#),
            ("/index.json", JSON, r#"[{"content":"Host + user: 1 + 1\nsudo: + redis-cli -a MyN3wP4ss! ping"}]"#),
            // A manual about logs.
            ("/docs/logs/setup.txt", TEXT, "Log to a database\n\ndocker login -u demo -p MyN3wP4ss! example.com\n"),
            ("/help/builds/docker.txt", TEXT, "Log in\n\ndocker login -u demo -p MyN3wP4ss! example.com\n"),
            // PostgreSQL and MySQL ask for it, and take the word as the database.
            ("/job/9/log", TEXT, "08:01 + psql -h db01 -U shop --password shop_prod1\n+ createdb -U postgres --password orders_2026\n"),
            ("/job/9/log", TEXT, "+ mysql -h db01 -u root --password shop_prod1 < seed.sql\n+ pg_dump -h db01 --password shop_prod1\n"),
            ("/job/9/log", TEXT, "+ docker login -u ci -p Bi****88 example.com\n"),
        ] {
            let found = listed(("GET", path, ""), kind, body);
            assert!(found.is_empty(), "{path} {body}: {found:?}");
        }
        for (path, kind, body) in [
            ("/job/1/log", TEXT, "08:01 + docker login -u ci -p Birch-Kestrel88 example.com && docker push a\n"),
            ("/job/2/log", TEXT, "+ cd /srv && mysql -u root -pBirch-Kestrel88 shop < a.sql\n"),
            ("/job/3/log", TEXT, "+ mysql -h db -u root -p'Birch;Kestrel&88' shop\n"),
            ("/job/4/log", TEXT, "+ ssh ann@example.com 'mysql -u root -pBirch-Kestrel88 shop'\n"),
            ("/job/5/log", TEXT, "+ ssh ann@example.com \"sshpass -p Birch-Kestrel88 scp a b\"\n"),
            ("/deploy.sh", TEXT, "#!/bin/sh\nif true; then\n    curl -u ann:Birch-Kestrel88 https://example.com/a\nfi\n"),
            ("/job/5/log", TEXT, "+ curl -u 'ann:Birch-Kestrel88' https://example.com/a\n"),
            ("/job/6/log", TEXT, "+ curl --user \"ann:Birch-Kestrel88\" https://example.com/a\n"),
            ("/.gitlab-ci.yml", TEXT, "build:\n  script:\n    - docker login -u ci -p Birch-Kestrel88 example.com\n"),
            ("/api/jobs/7", JSON, r#"{"id":7,"stdout":"+ redis-cli -a Birch-Kestrel88 ping\nPONG\n"}"#),
            ("/api/ps", JSON, r#"{"processes":[{"pid":1,"cmd":"/usr/bin/mysqldump -u root -pBirch-Kestrel88 shop"}]}"#),
            ("/api/containers", JSON, r#"{"Config":{"Healthcheck":{"Test":["CMD-SHELL","mysqladmin ping -pBirch-Kestrel88"]}}}"#),
            ("/api/workflow", JSON, r#"{"steps":[{"name":"push","run":"docker login -u ci -p Birch-Kestrel88 example.com"}]}"#),
            ("/api/logs", JSON, r#"[{"level":"info","message":"+ ldapsearch -x -D cn=a -w Birch-Kestrel88 -b dc=x"}]"#),
            ("/.bash_history", TEXT, "ls\n./deploy.sh --password Birch-Kestrel88\n"),
            ("/job/9/log", TEXT, "+ psql -f a.sql; ./deploy.sh --password Birch-Kestrel88\n"),
            // The logs of Drone, Buildkite, Airflow, Jenkins, Docker and GitHub.
            ("/api/repos/ann/shop/builds/1/logs/1/2", JSON, r#"[{"pos":0,"out":"+ docker login -u ci -p Birch-Kestrel88 example.com\n"}]"#),
            ("/v2/jobs/2/log", JSON, r#"{"content":"~~~ Running commands\r\n  + docker login -u ci -p Birch-Kestrel88 example.com\r\n"}"#),
            ("/api/v1/logs/2", JSON, r#"{"text": "2026-12-29T08:00:00Z docker login -u ci -p Birch-Kestrel88 example.com"}"#),
            ("/api/v1/logs/3", JSON, r#"{"text": "Dec 29 08:00:01 web CRON[1]: (root) CMD (mysqldump -u root -pBirch-Kestrel88 shop)"}"#),
            ("/api/v1/dags/a/logs/1", JSON, r#"{"content":"[2026-12-29, 08:00:00 UTC] INFO - Running command: ['bash', '-c', 'mysqldump -u root -pBirch-Kestrel88 shop']\n"}"#),
            ("/job/shop/42/wfapi/log", JSON, r#"{"nodeId":"6","text":"+ docker login -u ci -p Birch-Kestrel88 example.com\nLogin Succeeded\n"}"#),
            ("/containers/abc/top", JSON, r#"{"Titles":["PID","CMD"],"Processes":[["1364","mysqldump -u root -pBirch-Kestrel88 shop"]]}"#),
            ("/job/build-docs/1/logs/setup.txt", TEXT, "docker login -u ci -p Birch-Kestrel88 example.com\n"),
            ("/job/docs/42/consoleText", TEXT, "08:01 + docker login -u ci -p Birch-Kestrel88 example.com\n"),
            ("/job/deploy-wiki/42/consoleText", TEXT, "+ docker login -u ci -p Birch-Kestrel88 example.com\n"),
            ("/logs/2.txt", TEXT, "Run docker login -u ci -p Birch-Kestrel88 example.com\nLogin Succeeded\n"),
        ] {
            let found = listed(("GET", path, ""), kind, body);
            assert!(found.iter().any(|it| it.title == OF_A_COMMAND), "{path} {body}");
        }
        let readme = "# Deploy\n\n    sshpass -p Birch_Stove88 ssh a\n";
        let found = listed(("GET", "/shop/README.md", ""), TEXT, readme);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn a_secret_that_the_original_source_names_counts() {
        let map = |file: &str, code: &str| {
            json!({ "version": 3, "sources": [file], "sourcesContent": [code],
                    "names": [], "mappings": "AAAA" })
            .to_string()
        };
        let listed = |body: &str| -> Vec<ScannerFinding> {
            let asked = ("GET", "/a.js.map", "");
            let response = json!({ "headers": [], "body_preview": body, "content_type": JSON });
            let mut record = TransactionRecord::http(
                chrono::Utc::now(),
                "GET".into(),
                "https".into(),
                "example.com".into(),
                asked.1.into(),
                Some(200),
                1,
                serde_json::from_value(json!({ "headers": [], "body_preview": "" })).unwrap(),
                Some(serde_json::from_value(response).unwrap()),
                vec![],
                None,
                None,
            );
            record.path = asked.1.into();
            let found = scan_transaction(&record, &ScannerConfig::default());
            found
                .into_iter()
                .filter(|it| it.title == IN_A_MAP)
                .collect()
        };
        let value = "dsk_int_7f3a9c21d8e04b66a1c5";
        for (code, name) in [
            (
                format!("import a from './a';\nexport const INTERNAL_API_TOKEN = \"{value}\";\n"),
                "INTERNAL_API_TOKEN = ",
            ),
            (
                format!("const c = {{\n  clientSecret: '{value}',\n}};\n"),
                "clientSecret: ",
            ),
            (
                "db({ dbPassword: `Birch-Canoe17` })".to_string(),
                "dbPassword: ",
            ),
        ] {
            let body = map("webpack://shop/./src/api.ts", &code);
            let found = listed(&body);
            assert_eq!(found.len(), 1, "{code}");
            assert_eq!(found[0].evidence, name, "{code}");
            // Not in the code of a library, nor in that of a test.
            for file in [
                "webpack://shop/./node_modules/a/i.js",
                "webpack://shop/./src/api.test.ts",
            ] {
                assert!(listed(&map(file, &code)).is_empty(), "{file}");
            }
        }
        for code in [
            format!("export const PUBLIC_KEY = '{value}', MAPS_API_KEY = '{value}';"),
            "const TOKEN = process.env.INTERNAL_API_TOKEN;".to_string(),
            "const ACCESS_TOKEN = 'shop.access-token.v2';\nconst t = { password: 'Your password' };".to_string(),
            format!("const header = {{ CSRF_TOKEN: '{value}' }};"),
            "const API_KEY = 'your_api_key_goes_here_01';".to_string(),
        ] {
            let found = listed(&map("webpack://shop/./src/api.ts", &code));
            assert!(found.is_empty(), "{code}: {found:?}");
        }
        // Rules, patterns, and the names of what is kept, sent or loaded.
        for code in [
            "const rules = { password: 'required|min:8|max:64' };",
            "const rules = { password: 'string|min:8', newPassword: 'min:12' };",
            "export const password = '^(?=.*[A-Z])(?=.*[0-9]).{8,}$';",
            "export const passwd = '[A-Za-z0-9]{8,}';",
            "const libs = { password: 'zxcvbn@4.4.2' };",
            "const da = { password: 'Adgangskode*', confirmPassword: 'Gentag-kode-2' };",
            "const ids = { password: 'login.form.field2', resetPassword: 'Nav/Reset-2' };",
            "const ACCESS_TOKEN = 'shop.v2.accessToken.2024';",
            "const KEYS = { apiKey: 'cart.items.v2.key10', refreshToken: 'auth/REFRESH_V2_10' };",
            "const TOKEN = 'X-Shop-Auth-V2-2024';",
            "const usdcToken = '0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48';",
            "const token = 'application/vnd.shop.v2+json10';",
            "const secret = 'user-session-secret-v2-10';",
            "const signingKey = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789';",
            "const apiKey = 'pk_live_51HxQz7Kq2mN9pRtV3wY';",
            "const accessKey = 'sha384-oqVuAfXRKap7fdgcCY5uykM6';",
        ] {
            let body = map("webpack://shop/./src/api.ts", code);
            let found = listed(&body);
            assert!(found.is_empty(), "{code}: {found:?}");
            // The rule for passwords in every answer reads these too.
            if code.contains(['|', '{', '@', '*']) && !code.contains("field2") {
                assert_eq!(titles(JSON, &body, "-"), [""; 0], "{code}");
            }
        }
        for code in [
            "const apiKey = 'Zk3vQ9pLx7Rt2WmN8sYb';",
            "const SECRET = '6f1d3b0a9c8e7f2d4b5a6c7d8e9f0a1b';",
            "const signingKey = '0b6f3a0e-3f0e-4c3a-9d52-7f3b1c2d4e5f';",
            "const privateKey = '0x4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318';",
            "const c = { \"apiKey\": \"dsk_int_7f3a9c21d8e04b66a1c5\" };",
            "const c = { clientSecret: 'shpss_7f3a9c21d8e04b66a1c5' };",
            "const adminPassword = 'Birch-Canoe17';",
            "const smtpPassword = 'xK9mQ2vL7pR4';",
            "const DB_PASSWORD = 'birch|Canoe:17';",
            "const passwd = 'Birch^Canoe$17';",
            "const refreshToken = 'v2.9aF3kLm7Qx2Zp8Rt';",
            "const adminPassword = 'birch-canoe-17';",
        ] {
            let found = listed(&map("webpack://shop/./src/api.ts", code));
            assert_eq!(found.len(), 1, "{code}");
        }
    }

    #[test]
    fn a_form_that_has_the_password_already_counts() {
        check_all(&[
            (
                HTML,
                r#"<form><input type="text" name="ldapUser" value="svc"><input type="password" name="ldapPassword" value="Birch-Rain-63" maxlength="64"></form>"#,
                IN_A_FORM,
            ),
            (
                HTML,
                "<input value='Birch-Rain-63' id=smtp_pwd type=hidden>",
                IN_A_FORM,
            ),
            // The hash that Domino has of a person.
            (
                HTML,
                r#"<input name="HTTPPassword" type="hidden" value="(GBirchkQhT0xWc5Yb1Nd)">"#,
                PASSWORD_HASH,
            ),
            (
                HTML,
                r#"<input type="password" name="pw" value="********"><input type="password" name="pw" value="">"#,
                "",
            ),
            (
                HTML,
                r#"<input type="checkbox" name="remember_password" value="remember-1"><input type="submit" name="reset_password" value="Send-link-1"><input name="password_hint" value="Birch-Rain-63">"#,
                "",
            ),
            (
                HTML,
                "<pre><code>&lt;input type=\"password\" value=\"Birch-Rain-63\"&gt;</code></pre>",
                "",
            ),
        ]);
        let dots = |dot: &str| {
            let dots = dot.repeat(8);
            format!(r#"type="password" name="Password" value="{dots}""#)
        };
        // What proves that a page sent the form, and what else a page keeps in a
        // field with that word: none is the password.
        for field in [
            r#"type="hidden" id="shop-lost-password-nonce" name="shop-lost-password-nonce" value="3f9a1c07be""#,
            r#"type="hidden" id="um-password-nonce" name="um-password-nonce" value="3f9a1c07be""#,
            r#"type="hidden" name="ctl00$Main$Password-state" value="Kx71Zq02Lm""#,
            r#"type="hidden" name="ctl00$Main$txtPassword_ClientState" value="|0|01Kx71||""#,
            r#"type="hidden" name="password_token" value="Kx71Zq02LmPv""#,
            r#"type="hidden" name="user[password][strength]" value="Level-3x""#,
            r#"type="hidden" name="form_fields[password]" value="fld-3f9a1c07""#,
            r#"type="hidden" name="field_id_pwd" value="Field-17-b""#,
            r#"type="hidden" name="lost_password" value="Kx71Zq02Lm""#,
            r#"type="hidden" name="next-password" value="step-2-of-4""#,
            r#"type="hidden" name="min_password" value="12-chars-1A""#,
            r#"type="hidden" name="passwordFieldType" value="Input-v2""#,
            r#"type="text" id="fake-password" name="fake-password" value="Mot-de-passe-1""#,
            r#"type="password" value="p4ssW0rd!" aria-label="Error""#,
            r#"type="password" id="demo-pwd" value="p4ssW0rd!""#,
            r#"type="text" name="wifi_password" value="WLAN-Kennwort*""#,
            // The dots of a page, as Razor and others write them, and what a
            // plugin has in place of a password.
            &dots("&#x2022;"),
            &dots("&#x25cf;"),
            &dots("&bull;"),
            &dots("&bullet;"),
            &dots("&middot;"),
            &dots("&#42;"),
            r##"type="password" name="swpsmtp_smtp_password" value="#easywpsmtpgagpass#""##,
        ] {
            let page = format!("<form method=post><input {field}></form>");
            let found = listed(("GET", "/a", ""), HTML, &page);
            let found: Vec<_> = found.iter().map(|it| &it.title).collect();
            assert!(!found.contains(&&IN_A_FORM.to_string()), "{page}");
        }
        for field in [
            r#"type="password" name="smtp_password" value="kettle-77-blue""#,
            r#"type="password" id="password1" value="Birch-Rain-63""#,
            r#"type="password" name="passwordField" value="Birch-Rain-63""#,
            r#"type="password" name="settings[mail][password]" value="Birch-Rain-63""#,
            r#"type="password" name="secret" value="Birch-Rain-63""#,
            r#"type="hidden" name="ctl00$Main$txtPassword" value="Birch-Rain-63""#,
            r#"type="hidden" name="user[password]" value="Birch-Rain-63""#,
            r#"type="hidden" name="db_pwd" value="xK9mQ2vL7pR4""#,
            r#"type="text" name="wifiPassword" value="xK9mQ2vL7pR4""#,
            r#"type="text" id="exchange_password" value="Birch-Rain-63""#,
            r#"name="proxy.passwd" value="Birch-Rain-63""#,
            // As Django, Drupal, OpenCart, Bootstrap and WebForms name them.
            r#"type="password" name="smtp_password" value="Birch-Rain-63" id="id_smtp_password""#,
            r#"type="password" id="field-ftp-password" name="ftp_password" value="Birch-Rain-63""#,
            r#"type="text" name="config_mail_smtp_password" value="Birch-Rain-63" id="input-mail-smtp-password""#,
            r#"type="password" id="inputPassword" name="password" value="Birch-Rain-63""#,
            r#"name="ctl00$Main$TextBoxPassword" type="password" value="Birch-Rain-63" id="ctl00_Main_TextBoxPassword""#,
            r#"type="text" id="db_password" name="db_password" value="birch-lamp-42""#,
        ] {
            let page = format!("<form method=post><input {field}></form>");
            let found = listed(("GET", "/a", ""), HTML, &page);
            let found: Vec<_> = found.iter().map(|it| it.title.as_str()).collect();
            assert!(found.contains(&IN_A_FORM), "{page}");
        }
        // Back to who sent it.
        let page = r#"<input type="password" name="pw" value="Birch-Rain-63">"#;
        let found = listed(("POST", "/a", "pw=Birch-Rain-63"), HTML, page);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn a_private_key_in_base64_counts() {
        for kind in ["RSA ", "EC ", "OPENSSH ", "", "ENCRYPTED "] {
            let begins = ["-----BEGIN ", kind, "PRIVATE KEY-----\n"].concat();
            let key = STANDARD.encode(format!("{begins}{}", "bWFkZS11cA".repeat(40)));
            let file = format!("CLUSTER: shop\nKUBELET_KEY: {key}\nZONE: a\n");
            assert_eq!(titles("text/plain", &file, &key[..30]), [IN_BASE64]);
            let page = format!("<pre>{file}</pre>");
            assert_eq!(titles(HTML, &page, "-"), [""; 0]);
            let short = format!("KUBELET_KEY: {}...\n", &key[..60]);
            assert_eq!(titles("text/plain", &short, "-"), [""; 0]);
        }
        let public = STANDARD.encode(format!(
            "-----BEGIN CERTIFICATE-----\n{}",
            "bWFkZS11cA".repeat(40)
        ));
        assert_eq!(
            titles("text/plain", &format!("CA: {public}\n"), "-"),
            [""; 0]
        );
    }

    #[test]
    fn the_key_of_a_vpn_is_told_by_its_form() {
        const KEY: &str = "bWFkZS11cC13b3JkLW5vdC1hLXJlYWwta2V5LTAwMDE=";
        let file = format!("[Interface]\nAddress = 198.51.100.2/32\nPrivateKey = {KEY}\n");
        for (kind, body) in [
            ("text/plain", file.clone()),
            ("application/octet-stream", file.replace('\n', "\r\n")),
            (JSON, json!({ "result": { "text": file } }).to_string()),
        ] {
            assert_eq!(titles(kind, &body, KEY), [VPN_KEY], "{body}");
        }
        for (kind, body) in [
            ("text/plain", file.replace("Private", "Public")),
            ("text/plain", file.replace(KEY, "<your private key>")),
            ("text/plain", file.replace(KEY, "bWFkZS11cA==")),
            (HTML, format!("<pre>{file}</pre>")),
            (
                JSON,
                json!({ "answer": format!("Write this:\n\n```\n{file}```") }).to_string(),
            ),
        ] {
            assert_eq!(titles(kind, &body, "-"), [""; 0], "{body}");
        }
    }
}
