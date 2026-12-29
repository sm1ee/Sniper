//! What a report leaves out of a file beside what the name of a secret stands
//! before. Nobody can list each name that a password has, so it is turned
//! round: of the settings of a server a value stays only under a name that is
//! known to have none, and of any file only what does not look like a key or
//! like a password that somebody chose.

use std::{ops::Range, sync::LazyLock};

use regex::Regex;

use super::credentials::{is_a_slug, words_of};

/// How the names of settings end that sign nobody in.
const HARMLESS: &[&str] = &[
    "action",
    "address",
    "algorithm",
    "api",
    "apiversion",
    "arch",
    "args",
    "bind",
    "branch",
    "bucket",
    "build",
    "cache",
    "channel",
    "charset",
    "class",
    "command",
    "connection",
    "container",
    "context",
    "count",
    "cpu",
    "database",
    "date",
    "db",
    "dbname",
    "debug",
    "description",
    "dir",
    "directory",
    "display",
    "domain",
    "driver",
    "email",
    "enable",
    "enabled",
    "encoding",
    "endpoint",
    "engine",
    "env",
    "environment",
    "expose",
    "family",
    "file",
    "folder",
    "format",
    "from",
    "group",
    "groups",
    "home",
    "host",
    "hostname",
    "hosts",
    "image",
    "index",
    "instance",
    "interval",
    "ip",
    "kind",
    "label",
    "lang",
    "language",
    "level",
    "lifetime",
    "limit",
    "link",
    "listen",
    "locale",
    "location",
    "log",
    "logs",
    "machine",
    "mail",
    "mailer",
    "max",
    "memory",
    "method",
    "min",
    "mode",
    "module",
    "name",
    "names",
    "namespace",
    "network",
    "networks",
    "on",
    "origin",
    "os",
    "owner",
    "package",
    "path",
    "paths",
    "platform",
    "port",
    "ports",
    "prefix",
    "profile",
    "protocol",
    "provider",
    "queue",
    "region",
    "registry",
    "replicas",
    "restart",
    "retries",
    "role",
    "roles",
    "root",
    "schema",
    "scheme",
    "script",
    "server",
    "service",
    "services",
    "shell",
    "size",
    "source",
    "ssid",
    "status",
    "store",
    "suffix",
    "table",
    "tag",
    "target",
    "term",
    "threads",
    "time",
    "timeout",
    "timezone",
    "title",
    "ttl",
    "type",
    "tz",
    "uri",
    "url",
    "user",
    "username",
    "version",
    "volumes",
    "workdir",
    "workers",
    "xmlns",
    "zone",
];

/// Where a text has pieces that look like a key or a chosen password. A word
/// with a number, `db01`, looks like neither.
pub(super) fn chosen(text: &str) -> Vec<Range<usize>> {
    let ends = |it: char| it.is_whitespace() || "\"'`=:,;@/()[]{}<>|\\\0".contains(it);
    let mut found = Vec::new();
    let mut from = 0;
    for (at, sign) in text.char_indices().filter(|it| ends(it.1)) {
        if at > from && looks_chosen(&text[from..at]) {
            found.push(from..at);
        }
        from = at + sign.len_utf8();
        // `\u0000DB_HOST`, `\nDB_HOST`
        if sign == '\\' {
            let is_a_letter = |it: &str| it.len() == 5 && it.starts_with('u');
            from += match text.get(from..from + 5) {
                Some(code) if is_a_letter(code) => 5,
                _ => usize::from(text[from..].starts_with(['n', 'r', 't'])),
            };
        }
    }
    if text.get(from..).is_some_and(looks_chosen) {
        found.push(from..text.len());
    }
    found
}

fn looks_chosen(piece: &str) -> bool {
    // A version, a day, an interface, a class of Java, a file.
    static KNOWN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:(?:[A-Za-z]+[-_]?)?v?[0-9]+(?:\.[0-9]+)+(?:-[A-Za-z0-9.]+)?|",
            r"[0-9]{4}-?[0-9]{2}-?[0-9]{2}[T_]?[0-9]{0,6}Z?|",
            r"[A-Za-z-]*(?:thernet|unnel|lan|oopback|erial|hannel|ialer|roup|emplate)[0-9.]+|",
            r"(?:[a-z][a-z0-9]*\.){2,}[A-Za-z0-9$]+|",
            r"[A-Za-z0-9_-]+\.(?:cfg|class|conf|crt|css|env|gz|html?|ini|jar|js|json|log|md|p?html?|php|pem|png|py|rb|sh|sql|tar|ts|txt|war|xml|ya?ml|zip))$",
        ))
        .expect("valid forms")
    });
    // Letters and numbers by turns: no word with a number behind it.
    static BY_TURNS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("[0-9][a-z]+[0-9]|[a-z][0-9]+[a-z]").expect("valid"));
    if piece.len() < 6 || !piece.bytes().any(|it| it.is_ascii_digit()) {
        return false;
    }
    let upper = piece.bytes().any(|it| it.is_ascii_uppercase());
    let lower = piece.bytes().any(|it| it.is_ascii_lowercase());
    let looks = match (upper, lower) {
        (true, true) => true,
        (true, false) => piece.len() > 11 && !is_a_slug(&piece.to_ascii_lowercase()),
        (false, true) => {
            piece.contains(['!', '#', '$', '%', '^', '*', '+', '?', '~'])
                || piece.len() > 7 && BY_TURNS.is_match(piece)
        }
        (false, false) => false,
    };
    looks && !KNOWN.is_match(piece)
}

/// Whether a setting can be shown: by the end of its name, or by a value that
/// is a switch, a number, a variable, or more settings.
fn is_harmless(name: &str, value: &str) -> bool {
    let plain = value.trim_matches(['"', '\'', ' ', ',', ';', '\r']);
    let lower = plain.to_ascii_lowercase();
    words_of(name)
        .last()
        .is_none_or(|it| HARMLESS.contains(&it.as_str()))
        || [
            "", "true", "false", "yes", "no", "on", "off", "null", "none",
        ]
        .contains(&&*lower)
        || plain.len() < 6 && plain.bytes().all(|it| it.is_ascii_digit() || it == b'.')
        || plain.starts_with(['$', '{', '[', '|', '>', '&', '%', '<'])
        || plain.starts_with("//")
        || plain.contains('=')
}

/// The values of the settings in a file, but for those that are known to be
/// harmless: a line of its own, a field of JSON, an element or an attribute.
pub(super) fn of_settings(text: &str) -> Vec<Range<usize>> {
    static PAIRS: LazyLock<[Regex; 4]> = LazyLock::new(|| {
        [
            r#"(?m)^[ \t]*(?:- +)?(?:export +|set +)?["']?([A-Za-z_][A-Za-z0-9_.-]*)["']?(?:[ \t]*=>?[ \t]*|:[ \t]+)([^\s][^\n]*)$"#,
            r#""([A-Za-z0-9_.-]+)"\s*:\s*"((?:[^"\\]|\\.)+)""#,
            r"<([A-Za-z0-9_:.-]+)(?:\s[^<>]*)?>([^<>]+)</",
            r#"\s([A-Za-z0-9_:.-]+)="([^"]+)""#,
        ]
        .map(|it| Regex::new(it).expect("valid pair"))
    });
    let mut found = chosen(text);
    for (at, pair) in PAIRS.iter().enumerate() {
        for it in pair.captures_iter(text) {
            let (name, value) = (it.get(1).expect("a name"), it.get(2).expect("a value"));
            let line = value.as_str().trim_end();
            // A line of JSON or of XML is read by the others.
            let is_of_others = at == 0 && (line.contains("</") || name.as_str().starts_with('<'));
            // `<add key="Port" value="80"/>`
            let is_a_name = at > 0 && name.as_str() == "key";
            if is_of_others || is_a_name || is_harmless(name.as_str(), line) {
                continue;
            }
            let quotes = usize::from(at == 0 && line.starts_with(['"', '\'']));
            let end = match quotes {
                1 => line[1..].find(&line[..1]).map_or(line.len(), |it| it + 1),
                _ => line.trim_end_matches(',').len(),
            };
            found.push(value.start() + quotes..value.start() + end);
        }
    }
    found.extend(of_options(text));
    found.extend(below_their_names(text));
    found
}

/// The lines below a name in YAML that has its value there: a text behind `>`
/// or `|`, and the words of a list.
fn below_their_names(text: &str) -> Vec<Range<usize>> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"^( *(?:- +)?)["']?([A-Za-z_][A-Za-z0-9_.-]*)["']?:[ \t]*([|>]?)[-+0-9]*[ \t\r]*$"#,
        )
        .expect("valid name")
    });
    let mut found = Vec::new();
    let (mut at, mut below) = (0, None);
    for line in text.split('\n') {
        let start = at;
        at += line.len() + 1;
        let word = line.trim_start_matches(' ');
        let depth = line.len() - word.len();
        if word.trim().is_empty() {
            continue;
        }
        if let Some((of_the_name, is_a_text)) = below {
            let is_a_word = word.starts_with("- ") && !word.contains([':', '=']);
            if is_a_text && depth > of_the_name || is_a_word && depth >= of_the_name {
                let from = depth + if is_a_text { 0 } else { 2 };
                found.push(start + from..start + line.trim_end().len().max(from));
                continue;
            }
        }
        below = NAME.captures(line).and_then(|it| {
            let is_open = !is_harmless(&it[2], "a word");
            is_open.then(|| (it[1].len(), !it[3].is_empty()))
        });
    }
    found
}

/// `{"name":"DB_PASS","value":"..."}`: each value whose name is not known to be
/// harmless.
pub(super) fn beside_their_names(text: &str) -> Vec<Range<usize>> {
    let pairs = super::credentials::pairs_beside(text);
    let is_open = |(name, value): &(Range<usize>, Range<usize>)| {
        !is_harmless(&text[name.clone()], &text[value.clone()])
    };
    pairs.into_iter().filter(is_open).map(|it| it.1).collect()
}

/// `--token word`, `"--password","word"`, and `Authorization: Basic` in a call.
pub(super) fn of_options(text: &str) -> Vec<Range<usize>> {
    static OPTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)--?[a-z0-9-]*(?:auth|cred|key|pass|pwd|secret|token)[a-z0-9-]*(?:["', ]+|=["']?)([^\s"'\\,-][^\s"'\\]*)"#)
            .expect("valid option")
    });
    let of_options = OPTION.captures_iter(text);
    of_options
        .filter_map(|it| Some(it.get(1)?.range()))
        .collect()
}

/// What the history of a shell or of an editor has: the passwords that a
/// command takes without an option, or on its input.
pub(super) fn of_a_history(text: &str) -> Vec<Range<usize>> {
    static WITHOUT: LazyLock<[Regex; 5]> = LazyLock::new(|| {
        [
            r#"\bhtpasswd +(?:-\w+ +)*\S+ +\S+ +["']?([^\s"']+)"#,
            r#"\b(?:echo|printf) +(?:-\w+ +)*["']?([^"'|\n]*[^"'|\s])["']? *\| *(?:sudo +)?[^\n]*(?:-S\b|passwd|stdin|cryptsetup|gpg)"#,
            r#"\bmysqladmin\b[^\n]* password +["']?([^\s"']+)"#,
            r#"\bopenssl\b[^\n]* -(?:k|K|pass|passin|passout) +(?:pass:)?["']?([^\s"']+)"#,
            r#"\b(?:useradd|usermod)\b[^\n]* -p +["']?([^\s"']+)"#,
        ]
        .map(|it| Regex::new(it).expect("valid command"))
    });
    let mut found = [chosen(text), of_options(text)].concat();
    for command in &*WITHOUT {
        let values = command.captures_iter(text);
        found.extend(values.filter_map(|it| Some(it.get(1)?.range())));
    }
    found
}

/// The keys, the passwords and the communities in the settings of a router, a
/// switch or a firewall. Each maker has words of its own, so behind a word for
/// a secret all of a line goes but for what is known.
pub(super) fn of_a_device(text: &str) -> Vec<Range<usize>> {
    const SECRETS: &[&str] = &[
        "auth", "chap", "communit", "cred", "crypt", "hash", "key", "md5", "pap", "pass", "pin",
        "priv", "prv", "psk", "secret", "sha", "string", "tls", "token", "wep",
    ];
    const KNOWN: &[&str] = &[
        "access",
        "acl",
        "address",
        "admin",
        "aes",
        "algorithm",
        "all",
        "any",
        "ascii",
        "auth",
        "authentication",
        "authentic",
        "authorization",
        "chain",
        "chap",
        "cipher",
        "class",
        "client",
        "community",
        "crypto",
        "default",
        "des",
        "digest",
        "enable",
        "enc",
        "encrypted",
        "encryption",
        "esp",
        "exchange",
        "for",
        "generate",
        "group",
        "hash",
        "hex",
        "hmac",
        "host",
        "id",
        "in",
        "informs",
        "interface",
        "ip",
        "ipsec",
        "ipv4",
        "ipv6",
        "isakmp",
        "key",
        "keys",
        "level",
        "local",
        "login",
        "manager",
        "md5",
        "message",
        "method",
        "mode",
        "name",
        "no",
        "none",
        "only",
        "operator",
        "out",
        "pap",
        "pass",
        "passphrase",
        "password",
        "peer",
        "plain",
        "plaintext",
        "policy",
        "pre",
        "priv",
        "private",
        "privilege",
        "psk",
        "public",
        "radius",
        "read",
        "remote",
        "restricted",
        "ro",
        "role",
        "rsa",
        "rw",
        "secret",
        "server",
        "service",
        "set",
        "sha",
        "sha1",
        "sha256",
        "shared",
        "simple",
        "snmp",
        "ssh",
        "string",
        "tacacs",
        "text",
        "timeout",
        "tls",
        "token",
        "transform",
        "traps",
        "type",
        "unrestricted",
        "user",
        "username",
        "v2c",
        "v3",
        "version",
        "view",
        "vrf",
        "wep",
        "write",
        "yes",
    ];
    let mut found = [chosen(text), of_settings(text)].concat();
    let mut at = 0;
    // The names below `/snmp community` or `config system snmp community`.
    let mut is_of_names = false;
    for line in text.split('\n') {
        let start = at;
        at += line.len() + 1;
        let plain = line.trim();
        if plain.starts_with(['!', '#', ';']) {
            continue;
        }
        if plain.starts_with('/') || plain.starts_with("config ") || plain == "end" {
            is_of_names = plain.ends_with("community");
        }
        // It ends with a community, and has no word for one.
        let mut is_behind = plain.starts_with("snmp-server host");
        let mut from = 0;
        let ends = |it: char| it.is_whitespace() || "\"';,".contains(it);
        for piece in line.split(ends) {
            let place = start + from;
            from += piece.len() + 1;
            let (name, value) = piece.split_once('=').unwrap_or((piece, ""));
            let lower = name.to_ascii_lowercase();
            let is_a_name = SECRETS.iter().any(|it| lower.contains(it));
            if !value.is_empty() {
                if is_a_name || is_of_names && lower == "name" {
                    found.push(place + name.len() + 1..place + piece.len());
                }
                continue;
            }
            let is_a_number = |it: &str| it.parse::<u16>().is_ok();
            let is_known = piece.len() < 3
                || lower.split('-').all(|it| KNOWN.contains(&it))
                || lower.contains(['.', '/', ':']) && lower.split(['.', '/', ':']).all(is_a_number);
            if is_behind && !is_known {
                found.push(place..place + piece.len());
            }
            is_behind |= is_a_name || is_of_names && lower == "name";
        }
    }
    found
}
