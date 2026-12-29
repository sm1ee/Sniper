//! Code of the server that a client gets: a page whose tags were sent instead of
//! run, a copy of a script served as a file, and what a comment has of either.
//! And the files of the system, or the output of a command, that a request got
//! out of it.

use std::{cell::LazyCell, collections::HashSet, ops::Range, sync::LazyLock};

use aho_corasick::{AhoCorasick, MatchKind};
use base64::{engine::general_purpose::STANDARD, Engine};
use regex::{Regex, RegexSet};

use super::{
    credentials, evidence_window, hidden_values, is_binary_body, is_comment_finding,
    javascript_or_css_response, late, location_for_line, make_finding, next_char_boundary,
    percent_decode, previous_char_boundary,
    quoted::{is_kept_for_others, Answer},
    response_can_contain_html_comments, response_mime_essence,
    returned_input::values,
    served, truncate_evidence, FindingLocation, Late, ScannerFinding, Severity,
};
use crate::model::{MessageRecord, TransactionRecord};

/// What a value looks like that asks for a file of the system.
const A_FILE: &str =
    r"(?i)\.\.[/\\]|/etc/|/proc/|^(?:file|php)://|passwd|shadow|environ|(?:win|boot)\.ini";
/// And one that runs a command.
const A_COMMAND: &str = r"[;|&`\n]|\$\(|^\s*(?:/usr/bin/)?id\s*$";
const AN_EXPRESSION: &str = r"\{\{|\{%|[$#*@]\{|<%|__";
/// The name of a command, at the start of a value or behind a sign that ends
/// the one before.
const A_COMMAND_BY_NAME: &str = r"(?i)(?:^|[;|&`\n]|\$\()\s*(?:/[\w/]+/)?(?:cmd(?:\.exe)? +/c +)?(?:id|ls|dir|cat|type|whoami|uname|ver|ps|netstat|ss|env|printenv|set|ip|ipconfig|ifconfig|systeminfo|hostname|pwd|net|tasklist|powershell|sh|bash)\b";
/// A folder of the system, by its whole path or out of another one.
const A_SYSTEM_FOLDER: &str = r"(?i)^(?:file:/+)?/?(?:etc|proc)/|^file:/|^[a-z]:[/\\]|\.\.[/\\](?:.*[/\\])?(?:etc|proc|var|usr|root|home|windows|winnt)[/\\]";
/// The same, by a path that no document of a site has: `etc/fstab` and
/// `C:/docs/readme.txt` can be ones.
const A_FOLDER_OF_THE_SYSTEM: &str = r"(?i)^(?:file:/+)?/(?:etc|proc)/|^(?:file:/+)?[a-z]:[/\\]+(?:windows|winnt|inetpub|users|program)|\.\.[/\\](?:.*[/\\])?(?:etc|proc|var|usr|root|home|windows|winnt)[/\\]";
/// The address at which a cloud tells a server about itself, as it is also
/// written.
const A_CLOUD: &str = r"(?i)169\.254\.|metadata\.\w+\.|100\.100\.100\.200|2852039166|0xa9fea9fe|a9fe:a9fe|fd00:ec2|://[^/]+/[\w./-]*(?:meta-?data|user-data)(?:/|$)";
/// An address that only the server reaches, as a URL or with its port: a
/// private one, itself, or a name without a domain.
const AN_ADDRESS_INSIDE: &str = r"(?i)(?:://(?:[^/@]*@)?|^)(?:(?:127|10|192\.168|169\.254|172\.(?:1[6-9]|2\d|3[01])|0)\.[\d.]+|0x[0-9a-f]+|localhost|\[[0-9a-f:.]+\]):\d|://(?:[^/@]*@)?(?:127|10|192\.168|169\.254|172\.(?:1[6-9]|2\d|3[01])|0)\.\d|(?:https?|gopher|dict|ftp|tcp|ldap)://(?:[^/@]*@)?(?:[\w-]+|\[[0-9a-f:.]+\])(?:[:/]|$)";

const CLOUD: &str = "Metadata of a cloud server in response";
const CLOUD_IS: &str = "The server asked its cloud what it is, at an address of the request, and the answer has it (SSRF). The same address gives out the keys that the server signs in to the cloud with.";
const SYSTEM_FILE: &str = "File of the system in response";
const SYSTEM_FILE_IS: &str = "This is a file of the server's system. Whatever gave it reads any file that the app can: look for its settings, and for its source code.";
const COMMAND: &str = "Output of a command in response";
const COMMAND_IS: &str = "The server ran a command that the request sent.";

/// What only a file of the system has, or a command prints: the title, a text
/// that each of them has, how it looks, what in a request asks for it, whether
/// the file alone is enough when nothing did, and what it means. The first
/// group of a pattern is all that a finding shows of it.
type Given = (
    &'static str,
    &'static [&'static str],
    Late<Regex>,
    Asks,
    bool,
    &'static str,
);
type Asks = (&'static str, Late<Regex>);
static GIVEN: LazyLock<Vec<Given>> = LazyLock::new(|| {
    type Row = (
        &'static str,
        &'static [&'static str],
        &'static str,
        &'static str,
        bool,
        &'static str,
    );
    let rows: &[Row] = &[
        (
            "/etc/passwd in response",
            &["root:"],
            r"(root:[x*!]?:0:0:[^:\n<]{0,80}:/[^:\n<]{0,80}:[^:\n<]{0,80})\r?\n[\w.-]{1,32}:[^:\n<]{0,80}:-?\d+:-?\d+:",
            A_FILE,
            true,
            "This is the list of accounts of the server. Whatever gave it reads any file that the app can: look for its settings, and for its source code.",
        ),
        // The first line alone, which a program could not read.
        (
            "/etc/passwd in response",
            &["root:"],
            r"(root:[x*!]?:0:0:[^:\n<]{0,80}:/[^:\n<]{0,80}:/[\w/]{1,40})",
            r"(?i)(?:^|/)etc/passwd(?:$|[%?#\x00])",
            false,
            "The server read /etc/passwd, the list of its accounts, and its error has the first line. Whatever read it reads any file that the app can: look for its settings, and for its source code.",
        ),
        (
            "Password hash file exposed",
            &["root:"],
            r"(root):(?:\$[^:\n<]{8,200}|[*!][^:\n<]{0,200}):\d*:\d*:\d*:\d*:\d*:\d*:",
            A_FILE,
            true,
            "This is /etc/shadow, with the hashes of the passwords of the server. Only root can read it, so the app runs as root. The hashes can be cracked offline.",
        ),
        (
            "win.ini in response",
            &["; for 16-bit app support"],
            r"(; for 16-bit app support)\s*\[",
            A_FILE,
            true,
            "This is a file that each Windows has. Whatever gave it reads any file that the app can: look for web.config, which has its connection strings and keys.",
        ),
        (
            "boot.ini in response",
            &["[boot loader]"],
            r"(\[boot loader\]\s+timeout=\d+)",
            A_FILE,
            true,
            "This is a file that each old Windows has. Whatever gave it reads any file that the app can: look for web.config, which has its connection strings and keys.",
        ),
        (
            "Environment of a process in response",
            &["PATH=/", "GATEWAY_INTERFACE=", "KUBERNETES_SERVICE_HOST="],
            r"([A-Za-z_][A-Za-z0-9_]*)=[^\x00]*\x00(?:[A-Za-z_][A-Za-z0-9_]*=[^\x00]*\x00){2}",
            A_FILE,
            true,
            "This is /proc/self/environ, the variables that the app was started with. They often have its passwords and keys.",
        ),
        (
            "phpinfo() page exposed",
            &["PHP Version => "],
            r"(phpinfo\(\)\s{1,4}PHP Version => [\d.]+)",
            A_COMMAND,
            true,
            "This is what `php -i` prints: how PHP is run, its folders, and the variables of its process.",
        ),
        (
            "Output of the command id in response",
            &["uid="],
            r"(uid=[0-9]+\([A-Za-z0-9_.-]{1,32}\) gid=[0-9]+\([A-Za-z0-9_.-]{1,32}\))",
            A_COMMAND,
            false,
            "The server ran a command that the request sent, as this user.",
        ),
        (
            "Result of a template expression in response",
            &["Config {", "class '", "class &#39;"],
            r"((?:<|&lt;)Config \{(?:'|&#39;|&#x27;)[A-Z_]+|(?:<|&lt;)class (?:'|&#39;|&#x27;)\w+(?:'|&#39;|&#x27;)(?:>|&gt;), (?:<|&lt;)class )",
            AN_EXPRESSION,
            false,
            "The server took a value for a template, and the answer has an object of Python that the expression in it asked for. Such an expression can run commands.",
        ),
        // The names below a folder, each in a line or a tag of its own.
        (
            CLOUD,
            &["instance-id", "vendor-data", "service-accounts/", "cpu-platform"],
            r"((?:instance-id|vendor-data|service-accounts/|cpu-platform)(?:\s*(?:\n|<[^>\n]{1,40}>))+\s*[a-z][a-z0-9_-]*/?)\s*(?:\n|<|\z)",
            A_CLOUD,
            false,
            CLOUD_IS,
        ),
        (
            CLOUD,
            &[
                "AWS-HMAC",
                "azEnvironment",
                "compartmentId",
                "droplet_id",
                "instanceId",
                "launch_index",
                "machineType",
                "management.azure.com",
                "serviceAccounts",
                "vmId",
                "ya29.",
            ],
            r#"(AWS-HMAC|(?:azEnvironment|compartmentId|droplet_id|instanceId|launch_index|machineType|resource|serviceAccounts|vmId)(?:"|&quot;|&#34;)\s*:\s*[^\s,}<]{1,60}|access_token(?:"|&quot;|&#34;)\s*:\s*(?:"|&quot;|&#34;)ya29\.)"#,
            A_CLOUD,
            false,
            CLOUD_IS,
        ),
        // What a node of a cluster signs in with.
        (
            CLOUD,
            &["KUBELET_CERT: ", "KUBELET_KEY: ", "KUBE_PROXY_TOKEN: "],
            r"(?m)^(KUBE(?:LET_CERT|LET_KEY|_PROXY_TOKEN)): \S",
            A_CLOUD,
            false,
            CLOUD_IS,
        ),
        // What a server runs when it starts, which has its passwords.
        (
            CLOUD,
            &["#cloud-config", "#!/bin/", "#! /bin/"],
            r#"(?:\A|[\n>"])\s*(#cloud-config\b|#! ?/bin/[a-z]+)"#,
            A_CLOUD,
            false,
            CLOUD_IS,
        ),
        (
            "Answer of an internal service in response",
            &[
                "ConfigMapList",
                "ImageID",
                "MinAPIVersion",
                "NamespaceList",
                "NodeList",
                "PodList",
                "SecretList",
                "ServiceList",
                "You Know, for Search",
                "redis_version:",
                "-ERR ",
                "SSH-2.0-",
                "STAT pid ",
                "_native_password",
                "caching_sha2_password",
                "# HELP ",
                "hudson.model.",
                "etcdserver",
                "rabbitmq_version",
                "couchdb",
                " ESMTP",
            ],
            r#"(kind(?:"|&quot;|&#34;)\s*:\s*(?:"|&quot;|&#34;)(?:ConfigMap|Namespace|Node|Pod|Secret|Service)List|ImageID(?:"|&quot;|&#34;)\s*:\s*(?:"|&quot;|&#34;)sha256:|MinAPIVersion|You Know, for Search|redis_version:[\d.]+|-ERR (?:wrong number|unknown command)|SSH-2\.0-[\w.]+|STAT pid \d+|mysql_native_password|caching_sha2_password|# HELP [a-z_]+|hudson\.model\.\w+|etcdserver|rabbitmq_version|couchdb(?:"|&quot;|&#34;)\s*:\s*(?:"|&quot;|&#34;)Welcome|220 [\w.-]+ ESMTP)"#,
            AN_ADDRESS_INSIDE,
            false,
            "The server asked an address of the request that only it reaches, and the answer has what a service there says (SSRF). Such a service often asks for no password.",
        ),
        (
            SYSTEM_FILE,
            &["local_address rem_address"],
            r"(sl\s+local_address rem_address\s+st)",
            A_FILE,
            true,
            "This is /proc/net/tcp, the ports that are open on the server and who is connected. Whatever gave it reads any file that the app can: look for its settings, and for its source code.",
        ),
        (
            SYSTEM_FILE,
            &[
                "127.0.0.1\t",
                "127.0.0.1 ",
                " r-xp ",
                "PRETTY_NAME=",
                "MemTotal:",
                "VmPeak:",
                "nameserver ",
                "Linux version ",
                "proc /proc proc",
                "root:x:0:",
            ],
            r"(127\.0\.0\.1[ \t]+localhost\b|[0-9a-f]{6,16}-[0-9a-f]{6,16} r-xp [0-9a-f]{8}|PRETTY_NAME=[^\n<]{1,80}|(?:MemTotal|VmPeak):\s+\d+ kB|nameserver [0-9a-f.:]+|Linux version \d[\w.-]*|proc /proc proc|root:x:0:[\w,]*\n)",
            A_SYSTEM_FOLDER,
            false,
            SYSTEM_FILE_IS,
        ),
        // Any other says in its first lines what it is. A style has `#id`.
        (
            SYSTEM_FILE,
            &["# "],
            r"(?:\A|[\n>])[ \t]*(# +[A-Za-z/][^\n<{]{4,80})",
            A_FOLDER_OF_THE_SYSTEM,
            false,
            SYSTEM_FILE_IS,
        ),
        // By its form: the words are those of the server's language. Here the
        // first two entries of a folder in Windows.
        (
            COMMAND,
            &["<DIR>", "<REP>", "&lt;DIR&gt;", "&lt;REP&gt;"],
            r"(\d{2,4}[-./]\d{2}[-./]\d{2,4}[^\n<]{4,30}(?:<|&lt;)(?:DIR|REP)(?:>|&gt;)\s+\.{1,2})\s",
            A_COMMAND_BY_NAME,
            false,
            COMMAND_IS,
        ),
        // Two lines of `ipconfig`.
        (
            COMMAND,
            &[". . :", ". .:"],
            r"\n[ \t]{2,6}([^\n:]{3,60}(?: ?\.){3,} ?:[^\n]*)\n(?:[^\n]*\n){0,4}?[ \t]{2,6}[^\n:]{3,60}(?: ?\.){3,} ?:",
            A_COMMAND_BY_NAME,
            false,
            COMMAND_IS,
        ),
        (
            COMMAND,
            &["r-x", "rw-", "rwx"],
            r"([-dlbcps](?:[r-][w-][xsS-]){2}[r-][w-][xtT-][.+@]?\s+\d+\s+[\w.-]+\s+[\w.-]+\s+[\d,]+\s[^\n]{5,20}\S)",
            A_COMMAND_BY_NAME,
            false,
            COMMAND_IS,
        ),
        (
            COMMAND,
            &["GNU/Linux", " SMP ", "Darwin Kernel", "Microsoft Windows ["],
            r"(Linux \S+ \d+\.\d+\S* #\d+\S* |Darwin Kernel Version [\d.]+|Microsoft Windows \[[^\]\n]{1,12} \d+\.\d+\.[\d.]+\])",
            A_COMMAND_BY_NAME,
            false,
            COMMAND_IS,
        ),
        (
            COMMAND,
            &["0.0.0.0:", "LOOPBACK", "PPID", "%CPU", "nt authority", "iis apppool"],
            r"((?i:tcp|udp)6?\s+(?:\d+\s+\d+\s+)?[\d.]+:\d+\s+[\d.]+:[\d*]+|inet (?:addr:)?127\.0\.0\.1|UID\s+PID\s+PPID|USER\s+PID\s+%CPU|(?:nt authority|iis apppool)\\[\w .-]+)",
            A_COMMAND_BY_NAME,
            false,
            COMMAND_IS,
        ),
        (
            COMMAND,
            &["PATH="],
            r"(?m)^([A-Za-z_]\w*=)[^\n]*\n(?:[A-Za-z_]\w*=[^\n]*\n){2}",
            A_COMMAND_BY_NAME,
            false,
            COMMAND_IS,
        ),
    ];
    let of = |pattern: &str| late(pattern.to_string());
    rows.iter()
        .map(|&(title, near, looks, asks, alone, means)| {
            (title, near, of(looks), (asks, of(asks)), alone, means)
        })
        .collect()
});

/// Texts to look for in one pass.
type Needles = (AhoCorasick, Vec<&'static str>);

/// The texts that the rows of `GIVEN` need: of those where the file alone says
/// it, and of all.
static NEAR: LazyLock<[Needles; 2]> = LazyLock::new(|| {
    [false, true].map(|all| {
        let rows = GIVEN.iter().filter(|row| all || row.4);
        let mut texts: Vec<&str> = rows.flat_map(|it| it.1.iter().copied()).collect();
        texts.sort();
        texts.dedup();
        // As fast as it gets: each answer is searched for the first ones.
        let mut needles = AhoCorasick::builder();
        let needles = needles.match_kind(MatchKind::LeftmostFirst).build(&texts);
        (needles.expect("valid"), texts)
    })
});

/// Whether a value has the words of a search. They ask for no file: the
/// results quote what articles say about it.
pub(super) fn is_a_search(name: &str, value: &str) -> bool {
    let words = ["q", "s", "search", "query", "keyword", "term", "title"];
    words.contains(&name.to_ascii_lowercase().as_str())
        && !value.contains("..")
        && !value.contains(|it: char| it.is_ascii_punctuation() && !"/._-".contains(it))
}

/// What a request may have asked for: its address, and each value of it with
/// the name of that value.
pub(super) fn files_asked(record: &TransactionRecord) -> Vec<(Option<String>, String)> {
    let path = record.path.split(['?', '#']).next().unwrap_or("");
    let mut files = vec![(None, path.to_string())];
    for (name, value) in values(&record.path, &record.request) {
        if value.len() < 1024 && !is_a_search(&name, &value) {
            files.push((Some(name), value));
        }
    }
    files
}

/// Its name as a table of names has it.
pub(super) fn file_name(file: &str) -> String {
    let plain = plain(file).replace('\\', "/");
    format!("/{}", plain.to_ascii_lowercase())
}

/// What a value says once nobody can decode it any more. `%252e` gets past a
/// filter that decodes it once.
fn plain(value: &str) -> String {
    let mut plain = percent_decode(value);
    for _ in 0..2 {
        if plain.contains('%') {
            plain = percent_decode(&plain);
        }
    }
    // Jolokia writes a slash in a value so.
    plain.replace("!/", "/")
}

/// What of the request asked for a file, as the end of a finding's detail: the
/// value of this name, or an address that leaves its folder. An address that
/// does not is only where the file is.
pub(super) fn brought_by(name: Option<&str>, file: &str) -> Option<String> {
    static LEAVES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\.\.[/\\]|\{\{|\$\{|://|//(?:etc|proc)/|[;|&`(]\s*id\b").expect("valid")
    });
    match name {
        None if !LEAVES.is_match(&plain(file)) => None,
        None => Some(" The address of the request brought it.".to_string()),
        Some("") => Some(" The body of the request brought it.".to_string()),
        Some(name) => Some(format!(
            " The value `{}` of the request brought it.",
            truncate_evidence(name, 60)
        )),
    }
}

/// The same for whatever of the request has `sign` in it.
fn brought(files: &[(Option<String>, String)], sign: &Regex) -> Option<String> {
    files.iter().find_map(|(name, file)| {
        let asks = sign.is_match(&plain(file));
        asks.then(|| brought_by(name.as_deref(), file)).flatten()
    })
}

/// Where the texts that `GIVEN` needs stand in a body: the first of each, or a
/// few in JSON, where each may be in a string of its own.
fn near(body: &str, all: bool) -> Vec<(&'static str, usize)> {
    let (needles, texts) = &NEAR[usize::from(all)];
    let most = if is_data(body) { 5 } else { 1 };
    let mut near: Vec<(&str, usize)> = Vec::new();
    for m in needles.find_iter(body) {
        let text = texts[m.pattern().as_usize()];
        if near.iter().filter(|(it, _)| *it == text).count() < most {
            near.push((text, m.start()));
        }
    }
    near
}

fn is_data(body: &str) -> bool {
    body.trim_start().starts_with(['{', '[', '"'])
}

/// The string of JSON that this place is in, as it reads.
fn string_at(body: &str, at: usize) -> Option<String> {
    let (open, _) = body[..at].rmatch_indices('"').find(|(at, _)| {
        let before = body[..*at].bytes().rev();
        before.take_while(|byte| *byte == b'\\').count() % 2 == 0
    })?;
    let mut strings = serde_json::Deserializer::from_str(&body[open..]).into_iter();
    strings.next()?.ok()
}

/// Whether a value of the request is a command, and no language or topic that
/// a page is about: it has a sign that ends another one, or only a command is
/// called so, or its field runs one. Where the output stands in a sample, the
/// name alone says too little.
fn is_a_command(name: &str, value: &str, sample: bool) -> bool {
    static SIGNED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[;|&`\n]|\$\(").expect("valid"));
    static RUNS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)cmd|command|exec|shell|^(?:c|code|do|ping|proc|process|run|sh|x)$")
            .expect("valid")
    });
    // The others are words too: `type`, `set`, `net`, `bash`.
    static OWN_NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\s*(?:/[\w/]+/)?(?:(?:cat|dir|env|hostname|ifconfig|ipconfig|ls|netstat|powershell|printenv|ps|pwd|ss|systeminfo|tasklist|uname|ver|whoami)\b|\w+(?:\.exe)?\s+\S)")
            .expect("valid")
    });
    SIGNED.is_match(value) || RUNS.is_match(name) || !sample && OWN_NAME.is_match(value)
}

/// Whether a sentence follows the first heading, as in Markdown.
fn is_a_document(after: &str) -> bool {
    let next = after.lines().map(str::trim).find(|line| !line.is_empty());
    next.is_some_and(|line| {
        line.contains(' ')
            && line.starts_with(char::is_uppercase)
            && line.ends_with(['.', ':', '!', '?'])
    })
}

/// A file of the system in an answer, or what a command printed. A page about
/// Linux has the same lines, so in a page the request must have asked for them.
fn given(
    record: &TransactionRecord,
    files: &[(Option<String>, String)],
    answer: &Answer,
    body: &str,
) -> Option<ScannerFinding> {
    static ASKS: LazyLock<RegexSet> = LazyLock::new(|| {
        let rows = GIVEN.iter().filter(|row| !row.4);
        let mut asks: Vec<&str> = rows.map(|row| row.3 .0).collect();
        asks.sort();
        asks.dedup();
        RegexSet::new(asks).expect("valid")
    });
    let json = is_data(body);
    let all = files.iter().any(|(_, file)| ASKS.is_match(&plain(file)));
    let rows = near(body, all).into_iter().flat_map(|(text, at)| {
        // Of two texts that begin alike, the search gives the shorter one.
        let rows = GIVEN
            .iter()
            .filter(move |row| row.1.iter().any(|it| it.starts_with(text)));
        rows.map(move |row| (row, at))
    });
    rows.into_iter().find_map(|(row, at)| {
        let (title, _, looks, (_, asks), alone, means) = row;
        // The first line in the error of a program, which is no page and short.
        let in_an_error = !*alone && title.starts_with("/etc/passwd");
        if in_an_error && (body.len() > 64 * 1024 || body.trim_start().starts_with('<')) {
            return None;
        }
        // A page about a command shows what it prints in a sample.
        let sample = !json && answer.is_in_a_sample(at);
        let mut asking = files.iter().filter(|(name, value)| {
            *title != COMMAND || is_a_command(name.as_deref().unwrap_or(""), &plain(value), sample)
        });
        let asked = asking.find_map(|it| brought(std::slice::from_ref(it), asks));
        if asked.is_none() && !alone {
            return None;
        }
        let string = json.then(|| string_at(body, at)).flatten();
        // An object of its own has the sign in its names.
        let mut texts = string.iter().map(String::as_str).chain([body]);
        let (text, shown) = texts.find_map(|text| Some((text, looks.captures(text)?.get(1)?)))?;
        let above = &text[..shown.start()];
        let begins = *alone
            && above.len() < 8 * 1024
            && above.lines().all(|line| {
                line.trim_matches(['\u{feff}', ' ', '\t', '\r']).is_empty()
                    || line.starts_with('#')
                    || line.matches(':').count() == 6
            });
        if (asked.is_none() && !begins) || answer.was_sent(shown.as_str()) {
            return None;
        }
        // One line of a file in a sentence, and the heading of a document.
        let is_told = *title == SYSTEM_FILE
            && (!json && answer.is_in_a_line_of_code(at)
                || shown.as_str().starts_with("# ") && is_a_document(&text[shown.end()..]));
        if is_told {
            return None;
        }
        // As the map says of the page.
        let severity = match asked {
            None if title.starts_with("phpinfo") => Severity::Medium,
            _ => Severity::High,
        };
        // The first line of a file can be a password that is not used any more.
        let shown = shown.as_str();
        let hidden = secrets(shown, title).iter().map(|it| it.start).min();
        let mut finding = make_finding(
            record,
            severity,
            "info",
            *title,
            format!("{means}{}", asked.unwrap_or_default()),
            truncate_evidence(&shown[..hidden.unwrap_or(shown.len())], 120),
        );
        finding.location = Some(line_of_body(record, body[..at].matches('\n').count()));
        Some(finding)
    })
}

/// The same for a request of Check inputs, which has asked for such a file and has a
/// control beside it: whatever the type of the answer is, and with the tags of a
/// page between two lines.
pub(crate) fn given_to(record: &TransactionRecord) -> Option<ScannerFinding> {
    static TAGS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:\s*<[^<>]+>\s*)+").expect("valid"));
    let response = record.response.as_ref()?;
    let (body, answer) = (response.text_or_bytes(), Answer::new(record, response));
    // By its whole path it would be any file of the system, which begins with a comment.
    let asked = [(Some(String::new()), "passwd".to_string())];
    let look = |body: &str| given(record, &asked, &answer, body);
    // JSON with tags in its texts can be read only as it is.
    look(&body).or_else(|| look(&TAGS.replace_all(&body, "\n")))
}

/// A line that a class of Java, Kotlin or Scala has.
const A_CLASS: &str = r"^(?:package|import) \w+\.\w|^\s*(?:public |private |final |data |abstract |case )*(?:class|enum|interface|object) \w";

/// Code of a server that has no tag, so its file is told by name too: the
/// language, the end of the name, a line that no script for a browser and no
/// example for beginners has, one that any program has, and whether it may
/// stand in a page, as that of a template does. The line stands near the
/// beginning. The second one counts where a value of the request led out of
/// its folder: whatever came back then is a file of the server.
const BY_NAME: &[(&str, &str, &str, &str, bool)] = &[
    (
        "Python",
        r"\.(?:py|wsgi)",
        r"^(?:from|import) (?:flask|django|fastapi|starlette|tornado|bottle|pyramid|aiohttp|sanic|sqlalchemy|psycopg2?|pymysql|MySQLdb|mysql\.connector|pymongo|celery)\b|^(?:INSTALLED_APPS|DATABASES|SECRET_KEY|MIDDLEWARE)\s*=|^from (?:rest_framework|flask_\w+)\b|^@(?:app|api|router|bp|blueprint)\.(?:route|get|post|put|patch|delete)\(|^class \w+\((?:models\.Model|db\.Model|\w*(?:APIView|ViewSet|ModelSerializer|RequestHandler))\):",
        r"^(?:from [\w.]+ import |import \w|def \w+\(|class \w)",
        false,
    ),
    (
        "Ruby",
        r"\.(?:rb|ru|rake)",
        r#"^\s*require ['"](?:sinatra|rails|rack|pg|mysql2|sequel|active_record|redis)|^Rails\.application\.|^\s*class \w+ < (?:Application(?:Controller|Record|Job)|ActiveRecord::|ActionController::|Sinatra::|Grape::API)|^ActiveRecord::Schema(?:\[[\d.]+\])?\.define\("#,
        r#"^\s*(?:class|module|def) \w|^\s*(?:require|require_relative|gem|include) ['"A-Z]"#,
        false,
    ),
    (
        "Perl",
        r"\.(?:pl|pm|cgi)",
        r"^use (?:CGI|DBI|Mojo\w*|Dancer2?|Catalyst|Plack)\b|^package \w+(?:::\w+)*;\s*\n(?:\s*(?:#[^\n]*)?\n)*use (?:base|parent|strict|warnings)\b",
        r"^(?:package [\w:]+;|use [\w:]+|sub \w+|my [\$@%(])",
        false,
    ),
    (
        "Shell",
        r"\.(?:sh|cgi|bash)|/cgi-bin/[^/]+",
        r#"(?i)^\s*(?:echo|printf)\s.{0,4}Content-type:|^\s*(?:mysqldump|pg_dump|mongodump)\s"#,
        r"\A#!|^\s*(?:export \w+=|if \[|set -[a-z])",
        false,
    ),
    (
        "Java",
        r"\.java",
        r"^import (?:static )?(?:org\.(?:springframework|hibernate|apache\.struts2?|apache\.shiro)|javax\.(?:servlet|persistence|ejb|ws)|jakarta)\.|^@(?:RestController|Controller|RestControllerAdvice|ControllerAdvice|Service|Repository|Entity|Configuration|WebServlet|Stateless)\b",
        A_CLASS,
        false,
    ),
    (
        "Kotlin",
        r"\.kts?",
        r"^import (?:io\.ktor\.server|org\.springframework|jakarta|javax\.servlet)\.|^@(?:RestController|Controller|RestControllerAdvice|ControllerAdvice|Service|Repository|Entity|Configuration|WebServlet|Stateless)\b",
        A_CLASS,
        false,
    ),
    (
        "Scala",
        r"\.(?:scala|sc)",
        r"^import (?:play\.api|akka\.http|slick|org\.http4s|scalikejdbc)\b",
        A_CLASS,
        false,
    ),
    (
        "C#",
        r"\.cs",
        r"^\x{FEFF}?using (?:Microsoft\.(?:AspNetCore|EntityFrameworkCore|Data)|System\.(?:Web|Data))\b|^\s*\[(?:ApiController|Authorize|AllowAnonymous|Http(?:Delete|Get|Patch|Post|Put))\b",
        r"^\x{FEFF}?(?:using|namespace) \w[\w.]*\s*[;{]?\s*$",
        false,
    ),
    (
        "Visual Basic",
        r"\.vb",
        r"^\x{FEFF}?Imports System\.(?:Web|Data)\b|^\s+Inherits System\.Web\.",
        r"^\x{FEFF}?(?i:imports|namespace|public class|public module) \w",
        false,
    ),
    (
        "Go",
        r"\.go",
        r#"^(?:import |\s+)(?:\w+ )?"(?:net/http|database/sql|gorm\.io/\w+|github\.com/(?:gin-gonic/gin|labstack/echo|gofiber/fiber|gorilla/mux|go-chi/chi|go-sql-driver/mysql|golang-jwt/jwt|jackc/pgx|jmoiron/sqlx|lib/pq|redis/go-redis)[\w/]*)""#,
        r"^package \w+\s*$",
        false,
    ),
    (
        "Node.js",
        r"\.(?:[cm]?js|ts)",
        r#"^(?:(?:const|let|var) [\w${}, :]+ = require\(|import (?:[^'"\n]{1,300} from )?)['"](?:express(?:-session)?|koa|fastify|@nestjs/[\w-]+|@hapi/hapi|mysql2?(?:/promise)?|pg|mongoose|sequelize|typeorm|knex|@prisma/client|ioredis|bcrypt(?:js)?|dotenv(?:/config)?|h3|jsonwebtoken|mongodb|next/(?:headers|server)|nodemailer|passport|stripe|child_process|node:child_process)['"]|^\s*(?:async )?fetch\(req(?:uest)?, ?env\b"#,
        r"^(?:const|let|var) [\w${}, :]+ = require\(|^module\.exports\b|\bprocess\.env\.[A-Z]",
        false,
    ),
    // No browser runs it, so it is never a script of a page.
    (
        "TypeScript",
        r"\.(?:[cm]?ts|tsx)",
        "",
        r#"^import [^'"\n]{1,300} from ['"]|^export (?:abstract|async|class|const|declare|default|enum|function|interface|type|\{|\*)"#,
        false,
    ),
    (
        "Lua",
        r"\.lua",
        r#"\bngx\.(?:say|exit|req|log|var)\b|\brequire[ (]+["']resty\."#,
        r"^(?:local|function|return) \w",
        false,
    ),
    (
        "Elixir",
        r"\.exs?",
        r"^defmodule [\w.]+ do$|^config :\w+, ",
        "",
        false,
    ),
    (
        "Rust",
        r"\.rs",
        r"^use (?:actix_web|axum|rocket|warp|tide|sqlx|diesel)\b",
        r"^(?:use|pub|mod|fn|impl|struct) \w",
        false,
    ),
    ("Clojure", r"\.clj", r"^\(ns [\w.-]+", "", false),
    ("Erlang", r"\.[eh]rl", r"^-module\(\w+\)\.", "", false),
    (
        "Swift",
        r"\.swift",
        r"^import (?:Fluent|Hummingbird|Kitura|Vapor)\b",
        "",
        false,
    ),
    // What is left of a script whose first bytes are gone.
    (
        "PHP",
        r"\.(?:php\d?|phtml|inc)",
        r"\A\s*\$\w+\s*=(?s:.*?)\n\?>",
        "",
        false,
    ),
    (
        "JSP",
        r"\.jspx?(?:\.[^/]+)?",
        r"<%=\s*\w+\.(?:get|is)[A-Z]\w*\(\)\s*%>",
        "",
        true,
    ),
    (
        "Razor",
        r"\.(?:cshtml|vbhtml)",
        r"\A\x{FEFF}?\s*@(?:(?:page|model|using|inject|inherits)\b|\{)",
        "",
        true,
    ),
    (
        "Blade",
        r"\.blade\.php",
        r"^\s*@(?:extends|section|foreach|if|include|csrf)\b",
        "",
        true,
    ),
    (
        "Twig",
        r"\.(?:twig|j2|jinja2?)",
        r"\{%-?\s*(?:extends|block|include|import|for|if)\b",
        "",
        true,
    ),
];

/// The row of `SOURCE_CODE` that prints PHP in colours.
const HIGHLIGHTED: &str = "PHP in colours";

/// The source of a language of `BY_NAME`: a file of it, or one that an answer
/// of JSON has in a string because the request named it.
fn named_source(
    record: &TransactionRecord,
    files: &[(Option<String>, String)],
    answer: &Answer,
    response: &MessageRecord,
) -> Option<ScannerFinding> {
    type Lines = Vec<Option<Late<Regex>>>;
    static RULES: LazyLock<(RegexSet, [Lines; 2])> = LazyLock::new(|| {
        let names = BY_NAME.iter().map(|it| format!(r"(?:{})\z", it.1));
        let line = |form: &str| (!form.is_empty()).then(|| late(format!("(?m){form}")));
        let of_an_app = BY_NAME.iter().map(|it| line(it.2)).collect();
        let any = BY_NAME.iter().map(|it| line(it.3)).collect();
        let names = RegexSet::new(names).expect("valid");
        (names, [of_an_app, any])
    });
    // It leaves its folder, or begins at the root of the server.
    static LEADS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\.\.[/\\]|^[a-z]:[/\\]|^(?:file:/*)?/(?:app|code|data|etc|home|opt|root|srv|usr|var|workspace|www)/")
            .expect("valid")
    });
    static EXAMPLES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)/(?:docs?|guides?|tutorials?|learn|courses?|examples|samples|demos?|snippets|downloads?)/").expect("valid")
    });
    if is_binary_body(response) {
        return None;
    }
    let (names, lines) = &*RULES;
    let body = &response.body_preview;
    // A server's script says what it needs before anything else. A bundle of
    // a page is long, and its samples stand in strings.
    let head = &body[..previous_char_boundary(body, body.len().min(64 * 1024))];
    let start = head.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
    let strings = LazyCell::new(|| match start.starts_with(['{', '[']) {
        true => files_in_json(body),
        false => vec![],
    });
    // A request can name a thousand files, and a row says the same of them all.
    let mut tried = HashSet::new();
    files.iter().find_map(|(name, file)| {
        let rows = names.matches(&file_name(file));
        if !rows.matched_any() || (name.is_none() && EXAMPLES.is_match(file)) {
            return None;
        }
        rows.iter().find_map(|row| {
            if !tried.insert((row, name.is_some())) {
                return None;
            }
            let (language, .., in_a_page) = BY_NAME[row];
            if start.starts_with('<') && !in_a_page {
                return None;
            }
            let out = name.is_some() && LEADS.is_match(&plain(file));
            let find = |sign: &Regex| {
                let in_a_string = name.as_ref().and_then(|_| {
                    let mut strings = strings.iter();
                    strings.find_map(|text| {
                        Some((code_at(text, sign.find(text)?.range(), language), 0))
                    })
                });
                in_a_string.or_else(|| {
                    let mut signs = sign.find_iter(head);
                    let sign = signs.find(|it| !answer.is_quoted(it.range()))?;
                    let line = head[..sign.start()].matches('\n').count();
                    Some((code_at(head, sign.range(), language), line))
                })
            };
            let [of_an_app, any] = &lines;
            let any = any[row].as_deref().filter(|_| out);
            let (shown, line) = of_an_app[row]
                .as_deref()
                .and_then(find)
                .or_else(|| any.and_then(find))?;
            let asked = brought_by(name.as_deref(), file);
            Some(source(record, language, asked, &shown, line))
        })
    })
}

/// The strings of a JSON answer that are long enough for a file.
fn files_in_json(body: &str) -> Vec<String> {
    fn walk(value: serde_json::Value, found: &mut Vec<String>) {
        use serde_json::Value::{Array, Object, String};
        match value {
            String(text) if text.matches('\n').count() > 1 => found.push(text),
            Array(items) => items.into_iter().for_each(|it| walk(it, found)),
            Object(fields) => fields.into_iter().for_each(|(_, it)| walk(it, found)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    if let Ok(value) = serde_json::from_str(body) {
        walk(value, &mut found);
    }
    found
}

/// A piece of code as a finding shows it: from its sign on, without what a
/// password or a key stands in.
fn code_at(text: &str, sign: Range<usize>, language: &str) -> String {
    // Of 120 letters, and more than that: a password is known by what stands
    // behind it too.
    let end = (sign.start + 2000).min(text.len());
    let text = &text[sign.start..next_char_boundary(text, end)];
    let mut secrets = secrets(text, &format!("{language} source code in response"));
    secrets.sort_by_key(|it| it.start);
    let (mut shown, mut from) = (String::new(), 0);
    for secret in secrets.iter().filter(|it| !it.is_empty()) {
        if secret.start >= from {
            shown += &text[from..secret.start];
            shown += "...";
        }
        from = from.max(secret.end);
    }
    shown += &text[from..];
    truncate_evidence(shown.trim(), 120)
}

/// What the title of a finding has in it where the file is made of settings.
const OF_SETTINGS: &[&str] = &[
    ".env",
    "Backup copy",
    "Command line of the server",
    "Credentials",
    "Deployment file",
    "Environment",
    "Kubernetes",
    "Login",
    "Settings",
    "Terraform",
    "WEB-INF",
    "actuator",
    "Actuator",
    "appsettings",
    "credentials",
    "database.yml",
    "settings",
    "web.config",
    "with a password",
];

/// How the title of a finding of source code ends.
const SOURCE: &str = " source code in response";

/// What it has in it where the finding is one secret among others.
const OF_A_SECRET: &[&str] = &[
    "API Key/Secret pattern",
    "Password detected",
    "Secret/Token pattern",
    "onnection string",
];

/// Where a file that a server gave out has its passwords and keys, for a
/// finding of this title. A name of the file is no secret, so in doubt it is
/// more than the secret.
pub(crate) fn secrets(text: &str, title: &str) -> Vec<Range<usize>> {
    let mut found = secrets_as_written(text, title);
    let is_one_of = |parts: &[&str]| parts.iter().any(|it| title.contains(it));
    let is_code = title.ends_with(" source code in response");
    // A script that no rule knows for one has the same strings.
    let is_a_secret = is_one_of(OF_A_SECRET);
    if is_code || is_a_secret || title == "Database dump exposed" {
        found.extend(chosen_in_strings(text));
    }
    if is_a_secret {
        found.extend(secrets_as_written(text, SOURCE));
    }
    if !is_code {
        // Whatever the finding is about, a table has them in it.
        found.extend(credentials::secret_cells(text));
    }
    if title == "Log file exposed" {
        found.extend(hidden_values::chosen(text));
    } else if title == served::DEVICE {
        found.extend(hidden_values::of_a_device(text));
    } else if title.starts_with("History of ") {
        found.extend(credentials::secrets(text, credentials::OF_A_COMMAND));
        found.extend(hidden_values::of_a_history(text));
    } else if title.ends_with(" exposed") && is_one_of(OF_SETTINGS) {
        found.extend(credentials::secrets(text, credentials::OF_A_COMMAND));
        found.extend(hidden_values::of_settings(text));
    }
    // Out of `string.rot13`. Each letter stays as long as it was, so a place is
    // the same in both. A text can have both tags, and is turned once.
    if title.ends_with(" source code in response") && text.contains("<?cuc") {
        found.extend(secrets_as_written(&rot13(text), title));
    }
    found
}

fn secrets_as_written(text: &str, title: &str) -> Vec<Range<usize>> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:passw(?:or)?d|pwd|passphrase|pass(?:(?-u:\b)|_)|secret|token|salt|credential|(?-u:\b)psk|masterauth|_pw(?-u:\b)|(?-u:\b)pw(?-u:\b)|api_?key|[_-]key|(?-i:[a-z]Key))[\w.-]*|(?-u:\b)_?auth(?:orization)?(?-u:\b)").expect("valid")
    });
    // What stands between a name and its value. `highlight_file` has tags
    // there, and `phpinfo()` cells.
    static BETWEEN: LazyLock<Regex> = LazyLock::new(|| {
        let blank = r"(?:[ \t]|&nbsp;|</?span[^>]*>)*";
        let sign = format!("(?:value *)?(?:=&gt;|=>|!?={{1,3}}|[:,>]){blank}|</td><td[^>]*>");
        Regex::new(&format!(r#"\A\\?["']?\]?{blank}(?:{sign})"#)).expect("valid")
    });
    // `password: string = "`, `PASSWORD: &str = "` and `(def password "`.
    static TYPED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\A(?:[ \t:][^=\n"'`;,(){}/]{0,40}=[ \t]*|[ \t]+)["'`]"#).expect("valid")
    });
    static ENDS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"["'<;&\n]|\\u0000|\\[nr]"#).expect("valid"));
    // Each has the secret in its group.
    static OTHERS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        let others = [
            r#"(?i)(?-u:\b)(?:\w*connect(?:ion)?|PDO|mysqli|create_?(?:engine|pool))\s*\(([^,)\n]*,[^"')\n]*["'][^)\n]*)"#,
            r#"\w://[^\s:/@"'<]*:([^\s@/"'<]+)@"#,
            // The driver of MySQL for Go.
            r#"[\w.-]+:([^\s"'`]+)@(?:tcp|unix|cloudsql)\("#,
            r"(?-u:\b)mysql\w*(?-u:\b)[^\n]*?\s-p(\S+)",
            r"(?-u:\b)sshpass\s+-p\s*(\S+)",
            r#"\s(?:-u|--user)[ =]["']?[^\s:"']+:([^\s"']+)"#,
            r#"(\$(?:2[aby]|argon2\w+|[156y]|apr1)\$[^\s:'",<]{8,})"#,
            // `/etc/ipsec.secrets`
            r#"(?m)^[^\n":]*:\s*(?:PSK|EAP|XAUTH|NTLM|RSA|ECDSA|PKCS\d+|P12|PKCS8)\s[^\n"]{0,200}"([^"\n]*)"#,
        ];
        let others = others.iter().map(|it| Regex::new(it));
        others.collect::<Result<_, _>>().expect("valid")
    });
    static BASE64: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[A-Za-z0-9+/\\]{20}([A-Za-z0-9+/\\]{40,}=*)").expect("valid")
    });
    static LINES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^\s+[\w.-]+:[ \t]*(\S.*)$").expect("valid"));
    static PGPASS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^[^\s:]+:(?:\d+|\*):[^\s:]*:[^\s:]+:(.+)$").expect("valid")
    });
    static HASHES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^[^\s:]+:(?:[^\n:]+:)??([^\s:]{13,})").expect("valid"));
    static OF_PUTTY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"Private-Lines: \d+\s+((?:[A-Za-z0-9+/=]+\s+)+)").expect("valid")
    });

    let is_code = title.ends_with(SOURCE);
    let is_given = GIVEN.iter().any(|row| row.0 == title);
    if !is_code && !is_given && !title.ends_with(" exposed") {
        return vec![];
    }
    let mut found = Vec::new();
    // Each place is read once, or a line of a megabyte takes minutes. `ended`
    // is where the last value without quotes ended, and `is_marked` says of the
    // line up to `read` whether it has a quote or a tag.
    let (mut ended, mut read, mut is_marked) = (0, 0, false);
    for name in NAME.find_iter(text) {
        let before = &text[read..name.start()];
        let line = before.rsplit('\n').next().unwrap_or("");
        is_marked &= line.len() == before.len();
        is_marked |= line.contains(['"', '\'', '<']);
        read = name.start();

        let rest = &text[name.end()..];
        let next = rest.trim_start_matches([' ', '\t']);
        // Tags can have names in them, so it looks no further than two tags go.
        let near = &rest[..previous_char_boundary(rest, rest.len().min(300))];
        let from = match TYPED.find(near).or_else(|| BETWEEN.find(near)) {
            Some(typed) if near[..typed.end()].ends_with(['"', '\'', '`']) => {
                name.end() + typed.end() - 1
            }
            Some(between) => name.end() + between.end(),
            // `SetEnv PASSWORD word`, but no `<machineKey validationKey="..."`.
            None if !is_code && next.len() < rest.len() => {
                let word = next.split(char::is_whitespace).next().unwrap_or("");
                if word.contains("=\"") {
                    continue;
                }
                text.len() - next.len()
            }
            None => continue,
        };
        let value = &text[from..];
        if let Some(long) = is_code.then(|| a_long_string(value)).flatten() {
            found.push(from + long.start..from + long.end);
            continue;
        }
        let escaped = usize::from(value.starts_with('\\'));
        let quote = value[escaped..].chars().next();
        if let Some(quote @ ('"' | '\'' | '`')) = quote {
            let inside = from + escaped + 1;
            let mut is_one = false;
            let end = text[inside..].find(|it: char| {
                let is_plain = !std::mem::take(&mut is_one);
                is_one = is_plain && escaped == 0 && it == '\\';
                is_plain && (it == quote || it == '\n')
            });
            let end = end.map_or(text.len(), |it| inside + it);
            let is_escaped = escaped == 1 && text[inside..end].ends_with('\\');
            found.push(inside..end - usize::from(is_escaped));
            // `"a" + "b"`
            if is_code && escaped == 0 {
                found.extend(strings_of_a_value(text, end + 1));
            }
        } else {
            // In code such a value is a name or a call: `b"..."`,
            // `getenv("DB_PASSWORD", "...")`. Behind `password=` in a string of
            // code it is the value.
            let is_none = is_code && !title.starts_with("Shell");
            let is_in_a_string = rest.starts_with('=') && from == name.end() + 1 && {
                let end = ENDS.find(value).map_or("", |it| it.as_str());
                matches!(end, "\"" | "'" | ";" | "&")
            };
            if is_none && !is_in_a_string {
                found.extend(strings_of_a_value(text, from));
            }
            if is_none && !is_in_a_string
                || from < ended
                || value.starts_with(['{', '[', '<', '=', '$'])
            {
                continue;
            }
            let end = match is_marked || is_none {
                true => ENDS.find(value).map(|it| it.start()),
                false => value.find('\n'),
            };
            ended = from + end.unwrap_or(value.len());
            found.push(from..from + text[from..ended].trim_end().len());
        }
    }
    if !is_code {
        found.extend(credentials::secret_fields(text));
    }
    let mut add = |sign: &Regex, start: usize| {
        let signs = sign.captures_iter(&text[start..]);
        let values = signs.filter_map(|it| Some(it.get(1)?.range()));
        found.extend(values.map(|it| start + it.start..start + it.end));
    };
    OTHERS.iter().for_each(|sign| add(sign, 0));
    if is_code || is_given {
        add(&BASE64, 0);
    }
    match title {
        "Login of a database exposed" => add(&PGPASS, 0),
        "Password hash file exposed" => add(&HASHES, 0),
        "Private key of PuTTY exposed" => add(&OF_PUTTY, 0),
        "Kubernetes secret exposed" => {
            let mut data = ["\ndata:", "\nstringData:"].iter();
            if let Some(at) = data.find_map(|it| text.find(it)) {
                add(&LINES, at);
            }
        }
        _ => {}
    }
    found
}

/// A string of several lines at the start of a value: `"""..."""`, `<<<END`.
fn a_long_string(value: &str) -> Option<Range<usize>> {
    static OPENS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\A(?-u:\w){0,2}(?:("""|''\')|<<<?[-~]?["']?((?-u:\w)+)["']?[^\n]*\n)"#)
            .expect("valid string")
    });
    let opens = OPENS.captures(value)?;
    let from = opens.get(0)?.end();
    let end = match opens.get(1) {
        Some(quotes) => value[from..].find(quotes.as_str()),
        None => {
            let mut lines = value[from..].split_inclusive('\n');
            let mut length = 0;
            let is_open = |line: &&str| !line.trim_start().starts_with(&opens[2]);
            lines
                .by_ref()
                .take_while(is_open)
                .for_each(|it| length += it.len());
            Some(length)
        }
    };
    Some(from..end.map_or(value.len(), |it| from + it))
}

/// The strings of code in the value that begins here, up to where the next one
/// does: behind a letter, in a list or a call, or one after another. The name
/// that a call looks something up by is none.
fn strings_of_a_value(text: &str, from: usize) -> Vec<Range<usize>> {
    static LOOKS_UP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:args|config|cookies?|env|fetch|find|get|headers?|input|lookup(?:env)?|params?|query|var)\s*[(\[]\s*$")
            .expect("valid call")
    });
    let to = next_char_boundary(text, (from + 2000).min(text.len()));
    let from = from.min(to);
    let (mut found, mut depth, mut open) = (Vec::new(), 0, None);
    let mut is_escaped = false;
    for (at, it) in text[from..to].char_indices().map(|it| (from + it.0, it.1)) {
        if let Some((quote, start)) = open {
            if !is_escaped && (it == quote || it == '\n' && quote != '`') {
                let is_plain = |it: char| it.is_ascii_alphabetic() || "_-.".contains(it);
                let is_a_name = text[start..at].chars().all(is_plain)
                    && LOOKS_UP.is_match(&text[from..start - 1]);
                if !is_a_name {
                    found.push(start..at);
                }
                open = None;
            }
            is_escaped = !is_escaped && it == '\\';
            continue;
        }
        match it {
            '"' | '\'' | '`' => open = Some((it, at + 1)),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth > 0 => depth -= 1,
            ')' | ']' | '}' | ',' | ';' | '\n' if depth == 0 => break,
            _ => {}
        }
    }
    found
}

/// Whatever looks like a key or a password in the strings of code.
fn chosen_in_strings(text: &str) -> Vec<Range<usize>> {
    static STRING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""((?:[^"\\\n]|\\.)+)"|'((?:[^'\\\n]|\\.)+)'|`([^`]+)`|%[qQ]?[({\[]([^)}\]\n]+)[)}\]]"#).expect("valid string")
    });
    let strings = STRING.captures_iter(text);
    let strings = strings.filter_map(|it| Some(it.iter().skip(1).flatten().next()?.range()));
    let in_one = |it: Range<usize>| {
        let pieces = hidden_values::chosen(&text[it.clone()]).into_iter();
        pieces.map(move |piece| it.start + piece.start..it.start + piece.end)
    };
    strings.flat_map(in_one).collect()
}

fn rot13(text: &str) -> String {
    let turned = |it: char| match it {
        'a'..='m' | 'A'..='M' => (it as u8 + 13) as char,
        'n'..='z' | 'N'..='Z' => (it as u8 - 13) as char,
        it => it,
    };
    text.chars().map(turned).collect()
}

/// The finding of source code. What the request asked for by name counts more
/// than what stands somewhere.
fn source(
    record: &TransactionRecord,
    language: &str,
    asked: Option<String>,
    shown: &str,
    line: usize,
) -> ScannerFinding {
    let mut finding = make_finding(
        record,
        if asked.is_some() { Severity::High } else { Severity::Medium },
        "info",
        format!("{language} source code in response"),
        format!(
            "Server-side code was sent to the client instead of being run. It can show the application's logic, file paths, queries and credentials.{}",
            asked.unwrap_or_default()
        ),
        shown,
    );
    finding.location = Some(line_of_body(record, line));
    finding
}

/// Where a finding stands: the lines of the headers come before the body's.
fn line_of_body(record: &TransactionRecord, line: usize) -> FindingLocation {
    let headers = record.response.as_ref().map_or(0, |it| it.headers.len());
    location_for_line(record, "response", headers + 3 + line)
}

/// The file that `php://filter` read, out of its Base64 or ROT13, and where in
/// the body that begins. The request says which it is.
fn out_of_a_filter(
    files: &[(Option<String>, String)],
    body: &str,
) -> Option<(String, String, usize)> {
    static FILTER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)php://filter.*(?:(base64-encode)|(rot13))").expect("valid")
    });
    static BASE64: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:[A-Za-z0-9+/]|\\/){20,}").expect("valid"));
    let (name, base64) = files.iter().find_map(|(name, value)| {
        let value = percent_decode(value);
        let how = FILTER.captures(&value)?;
        Some((name.clone()?, how.get(1).is_some()))
    })?;
    if !base64 {
        return Some((name, rot13(body), 0));
    }
    let longest = BASE64.find_iter(body).max_by_key(|it| it.len())?;
    // JSON may write each slash as `\/`.
    let plain = longest.as_str().replace('\\', "");
    let file = STANDARD.decode(&plain[..plain.len() / 4 * 4]).ok()?;
    let file = String::from_utf8_lossy(&file).into_owned();
    Some((name, file, longest.start()))
}

/// Server-side code that reached the client as text: a page whose PHP, JSP,
/// ASP or ColdFusion tags were sent instead of run, or a backup copy of a
/// script served as a file. Each pattern is a tag or a call only the server's
/// language has, so a page that runs the code never shows it, a page that
/// shows code to its readers escapes it (`&lt;?php`), and a client-side
/// template's `<% %>` calls none of them.
static SOURCE_CODE: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    [
        // An instruction of XML has its name behind the `<?`: `<? ` is PHP.
        (
            "PHP",
            r"(?i)<\?php[\s(]|<\?=\s*(?:\$[a-z_]|[\w\\]+(?:(?:::|->)\w+)*\(|(?-i:[A-Z][A-Z0-9_]+)\s*;?\s*\?>)|<\?\s+(?:\$[a-z_]|/[/*]|(?:include|require)(?:_once)?\b|(?:echo|print|function|class|namespace|use)\s|(?:if|for|foreach|while|switch|session_start|define)\s*\()",
        ),
        (
            "JSP",
            r"<%@\s*(?:page|taglib|include)\b|<jsp:(?:include|forward|useBean|setProperty|getProperty|param)\b|<c:(?:forEach|if|out|set|when|url)\b[^>]{0,200}\$\{|<%[^%]{0,300}?\b(?:request\.getParameter|session\.getAttribute|out\.print(?:ln)?)\s*\(",
        ),
        (
            "ASP",
            r"<%@\s*(?:Page|Control|Master|Import|Register|Assembly|WebService|WebHandler|ServiceHost|Application)\b|<%@\s*(?i:language)\s*=|<%[^%]{0,300}?\b(?:(?:Option Explicit|Response\.(?:Write|Redirect|End)|Server\.(?:CreateObject|MapPath|HTMLEncode)|Request\.(?:Form|QueryString|ServerVariables|Cookies))\b|Session\()",
        ),
        (
            "ColdFusion",
            r"(?i)<cf(?:query|set|output|include|script|param|component|function|mail|location|if|else|elseif|loop|abort|try|catch|return|argument|dump|switch)\b",
        ),
        // `do |order| %>` is Ruby's alone; `{ %>` is a script's as well.
        (
            "Ruby",
            r"<%[^%]{0,300}?\bdo \|[^|%\n]{1,60}\|\s*-?%>|<%=?\s*(?:link_to|form_with|form_for|csrf_meta_tags|stylesheet_link_tag|content_for)\b",
        ),
        // What highlight_file prints, up to PHP 8.2 and since. The manual of
        // PHP prints its examples with it: `is_highlighted` tells those.
        (
            HIGHLIGHTED,
            r##"<code(?: style="color: #\w{3,6}")?>\s*(?:<span style="color: #\w{3,6}">\s*){1,2}&lt;\?(?:php|=)?"##,
        ),
    ]
    .into_iter()
    .map(|(language, pattern)| {
        (
            language,
            Regex::new(pattern).expect("valid source code pattern"),
        )
    })
    .collect()
});

/// A server-side include the server did not process: it names the files and
/// commands the page is put together from.
static SERVER_SIDE_INCLUDE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)<!--\s*#\s*(?:(?:include|exec|echo|set|config|fsize|flastmod)\s+[a-z]+\s*=|printenv\b)")
        .unwrap()
});

/// Code a developer left in an HTML comment: PHP's request arrays and
/// database calls, an included script, ASP's and JSP's request and response
/// objects. A commented-out script calls none of them.
static COMMENT_CODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"\$_(?:GET|POST|REQUEST|SERVER|SESSION|COOKIE|FILES|ENV)\s*\[|\b(?:mysqli?_(?:query|connect|real_connect|fetch_[a-z]+)|pg_(?:query|connect)|sqlsrv_(?:query|connect)|oci_(?:parse|connect))\s*\(|\b(?:require|include)(?:_once)?\s*\(?\s*['"][^'"\s]{1,200}\.php['"]|\bResponse\.Write\s*\(|\bServer\.(?:CreateObject|MapPath)\s*\(|\bRequest\.(?:Form|QueryString)\s*[(\[]|\brequest\.getParameter\s*\(|\bSystem\.out\.println\s*\(|\bConfigurationManager\.(?:AppSettings|ConnectionStrings)\b"#,
    )
    .unwrap()
});

/// A query in a comment, in the capitals a developer writes it in; prose that
/// happens to say "select" and "from" is not written so.
static COMMENT_SQL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"\bSELECT\s+(?:DISTINCT\s+)?(?:\*|[\w.`"\[\]]+(?:\s*,\s*[\w.`"\[\]]+)*)\s+FROM\s+[\w.`"\[\]]+|\bINSERT\s+INTO\s+[\w.`"\[\]]+\s*(?:\(|VALUES\b)|\bUPDATE\s+[\w.`"\[\]]+\s+SET\s+[\w.`"\[\]]+\s*=|\bDELETE\s+FROM\s+[\w.`"\[\]]+"#,
    )
    .unwrap()
});

/// Whether what `COMMENT_SQL` matched is capital letters and spaces alone: a
/// template's note to whoever edits it ("SELECT COUNTRY FROM LIST"), which
/// may end a sentence. A query shows a `*`, a list of columns, or a name
/// written as code is.
fn comment_sql_is_a_note(matched: &str) -> bool {
    matched
        .trim_end_matches('.')
        .bytes()
        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_whitespace())
}

/// How far into a comment code is looked for: a commented-out block of a
/// script runs longer than the 500 characters the keyword rule reads.
const COMMENT_CODE_BYTES: usize = 16 * 1024;

/// Whether highlighted code is what was asked for, and no example in a page:
/// it is the whole answer, or the request asked to see the source.
fn is_the_answer(record: &TransactionRecord, body: &str, at: usize) -> bool {
    let path = record.path.to_ascii_lowercase();
    body[..at].trim().is_empty()
        || path
            .split('?')
            .next()
            .is_some_and(|it| it.ends_with(".phps"))
        || path.split_once('?').is_some_and(|(_, query)| {
            query.split('&').any(|it| {
                let it = it.split('=').next().unwrap_or(it);
                ["source", "src", "show_source", "view_source", "highlight"].contains(&it)
            })
        })
}

/// What asks for a script by its name, or for a file outside a folder. A
/// sentence about a script asks for none.
const A_SCRIPT: &str = r"(?i)^\S*(?:\.\.[/\\]|php://|\.(?:php\d?|phtml|inc|jspx?|aspx?|as[chm]x|asa|cshtml|cf[mc]|erb|config)\b)";

pub(super) fn check(record: &TransactionRecord, findings: &mut Vec<ScannerFinding>) {
    let Some(response) = &record.response else {
        return;
    };
    // Whoever keeps code for others gives it to everybody.
    if response.body_preview.is_empty() || is_kept_for_others(record) {
        return;
    }
    let files = files_asked(record);
    let answer = Answer::new(record, response);
    if let Some(finding) = named_source(record, &files, &answer, response) {
        findings.push(finding);
        return;
    }
    if javascript_or_css_response(record, response) {
        return;
    }
    // That of /proc/self/environ has a NUL behind each variable.
    let binary = is_binary_body(response)
        .then(|| String::from_utf8_lossy(&served::head(response)).into_owned());
    let body = binary.as_ref().unwrap_or(&response.body_preview);
    if let Some(finding) = given(record, &files, &answer, body) {
        if !findings.iter().any(|it| it.title == finding.title) {
            findings.push(finding);
        }
        return;
    }
    if binary.is_some() {
        return;
    }
    if let Some((name, file, at)) = out_of_a_filter(&files, body) {
        let line = body[..at].matches('\n').count();
        let code = SOURCE_CODE
            .iter()
            .find_map(|(language, sign)| Some((language, sign.find(&file)?)));
        let finding = match code {
            // Some of the Base64 finds the place, and all of it has passwords.
            Some((language, sign)) => {
                let shown = match file.len() == body.len() {
                    // ROT13 keeps the length.
                    true => code_at(&file, sign.range(), language),
                    false => format!("{}...", &body[at..at + 20]),
                };
                Some(source(
                    record,
                    language,
                    brought_by(Some(&name), ""),
                    &shown,
                    line,
                ))
            }
            None => given(record, &files, &answer, &file).map(|mut it| {
                it.location = Some(line_of_body(record, line));
                it
            }),
        };
        if finding.is_some() {
            findings.extend(finding);
            return;
        }
    }
    static ASKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(A_SCRIPT).expect("valid"));
    let asked = brought(&files, &ASKS);
    let essence = response_mime_essence(response);
    // Data quotes code as data: a snippet in a JSON field is content. A string
    // that is a script from its first tag on is the file that was asked for.
    if essence == "application/json" || essence.ends_with("+json") {
        if asked.is_some() {
            findings.extend(files_in_json(body).iter().find_map(|file| {
                let file = file.trim_start();
                let mut signs = SOURCE_CODE.iter();
                let (language, sign) = signs.find_map(|(language, sign)| {
                    let sign = sign.find(file).filter(|it| it.start() == 0)?;
                    Some((language, sign))
                })?;
                let shown = code_at(file, sign.range(), language);
                Some(source(record, language, asked.clone(), &shown, 0))
            }));
        }
        return;
    }
    if answer.is_of_others() {
        return;
    }
    // Data is data under any type: an API that answers JSON as a page, a
    // source map sent as a download.
    if body.trim_start().starts_with(['{', '['])
        && serde_json::from_str::<serde::de::IgnoredAny>(body).is_ok()
    {
        return;
    }
    let push = |findings: &mut Vec<ScannerFinding>,
                severity: Severity,
                title: &str,
                detail: &str,
                start: usize,
                len: usize| {
        let mut evidence = evidence_window(body, start, len, 0, 100);
        if is_comment_finding(title) {
            if let Some(end) = evidence.find("-->") {
                evidence = &evidence[..end + 3];
            }
        }
        let evidence = truncate_evidence(evidence, 120);
        let mut finding = make_finding(record, severity, "info", title, detail, evidence);
        finding.location = Some(line_of_body(record, body[..start].matches('\n').count()));
        findings.push(finding);
    };
    static SOURCE_CODE_PREFILTER: LazyLock<AhoCorasick> = LazyLock::new(|| {
        aho_corasick::AhoCorasickBuilder::new()
            .ascii_case_insensitive(true)
            .build(["<?", "<%", "<jsp:", "<c:", "<cf", "&lt;?"])
            .expect("valid source-code prefilter")
    });
    // What is not the server's own code. An editor in a page, such as a
    // CMS's theme editor, holds the code it edits in a textarea; inline
    // scripts and SSR JSON payloads carry code-like strings as client data;
    // an article can forget to mask its samples, though a page can print a
    // file that was asked for in the same way. And a page that shows a
    // request what it sent, as a search for `<?php echo 1;?>` does, shows the
    // client's code.
    let is_the_servers = |start: usize, code: &str| {
        !answer.is_quoted(start..start + code.len())
            && (asked.is_some() || !answer.is_in_a_sample(start))
    };
    // Every SOURCE_CODE pattern starts with one of the prefilter's literals
    // and every SERVER_SIDE_INCLUDE with `<!--`: a body without them skips
    // the regexes.
    let mut code = None;
    if SOURCE_CODE_PREFILTER.is_match(body) {
        code = SOURCE_CODE.iter().find_map(|(language, pattern)| {
            let mut signs = pattern.find_iter(body);
            let sign = signs.find(|m| match *language {
                HIGHLIGHTED => is_the_answer(record, body, m.start()),
                _ => is_the_servers(m.start(), m.as_str()),
            })?;
            Some((
                if *language == HIGHLIGHTED {
                    "PHP"
                } else {
                    *language
                },
                sign,
            ))
        });
    }
    if let Some((language, sign)) = code {
        let line = body[..sign.start()].matches('\n').count();
        let shown = code_at(body, sign.range(), language);
        findings.push(source(record, language, asked.clone(), &shown, line));
    } else if body.contains("<!--") {
        if let Some(m) = SERVER_SIDE_INCLUDE
            .find_iter(body)
            .find(|m| is_the_servers(m.start(), m.as_str()))
        {
            push(
                findings,
                Severity::Low,
                "Server-side include directive in response",
                "The page carries a server-side include the server did not process. It names the files or commands the page is built from.",
                m.start(),
                m.len(),
            );
        }
    }
    if !response_can_contain_html_comments(record, response) {
        return;
    }
    let (mut code, mut sql) = (None, None);
    let mut rest = 0;
    while let Some(open) = body[rest..].find("<!--").map(|offset| rest + offset) {
        let content_start = open + 4;
        let Some(close) = body[content_start..]
            .find("-->")
            .map(|offset| content_start + offset)
        else {
            break;
        };
        let content = &body[content_start
            ..previous_char_boundary(body, close.min(content_start + COMMENT_CODE_BYTES))];
        if code.is_none() {
            code = COMMENT_CODE
                .find_iter(content)
                .find(|m| is_the_servers(content_start + m.start(), m.as_str()))
                .map(|m| (content_start + m.start(), m.len()));
        }
        if sql.is_none() {
            sql = COMMENT_SQL
                .find_iter(content)
                .find(|m| {
                    !comment_sql_is_a_note(m.as_str())
                        && is_the_servers(content_start + m.start(), m.as_str())
                })
                .map(|m| (content_start + m.start(), m.len()));
        }
        if code.is_some() && sql.is_some() {
            break;
        }
        rest = close + 3;
    }
    if let Some((start, len)) = code {
        push(
            findings,
            Severity::Medium,
            "Server-side code in HTML comment",
            "An HTML comment holds server-side code. Comments reach every visitor, and the code can show the application's logic, parameters and queries.",
            start,
            len,
        );
    }
    if let Some((start, len)) = sql {
        push(
            findings,
            Severity::Low,
            "SQL query in HTML comment",
            "An HTML comment holds a SQL query. It shows table and column names an injection would need.",
            start,
            len,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{scan_transaction, ScannerConfig, ScannerStore};

    /// An answer of 200 to a GET.
    fn record(path: &str, kind: &str, body: &[u8]) -> TransactionRecord {
        let mut headers = axum::http::HeaderMap::new();
        if !kind.is_empty() {
            headers.insert("content-type", kind.parse().unwrap());
        }
        let message = |headers: &_, body| {
            MessageRecord::from_headers_and_body(headers, body, 4 * 1024 * 1024)
        };
        TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            "shop.example.com".into(),
            path.into(),
            Some(200),
            1,
            message(&Default::default(), b""),
            Some(message(&headers, body)),
            vec![],
            None,
            None,
        )
    }

    fn listed(record: &TransactionRecord) -> Vec<ScannerFinding> {
        let mut config = ScannerConfig::default();
        for (rule, on) in &mut config.rules {
            *on = rule == "info";
        }
        scan_transaction(record, &config)
    }

    /// Each row: the address, the type, the body, and the title that is due.
    fn check_all(rows: &[(&str, &str, &str, &str)]) {
        for (path, kind, body, due) in rows {
            let found = listed(&record(path, kind, body.as_bytes()));
            let titles: Vec<_> = found.iter().map(|it| it.title.as_str()).collect();
            let due: &[&str] = if due.is_empty() { &[] } else { &[due] };
            assert_eq!(titles, due, "{path} {kind} {body}");
        }
    }

    const TWO_ACCOUNTS: &str =
        "root:x:0:0:root:/root:/bin/bash\nbin:x:2:2:bin:/bin:/usr/sbin/nologin\n";

    /// One that is not is only told once an answer has the words before it.
    #[test]
    fn every_late_pattern_is_valid() {
        for (.., looks, (_, asks), _, _) in GIVEN.iter() {
            assert!(!looks.is_match("") && !asks.is_match(""));
        }
        for (_, _, of_an_app, any, _) in BY_NAME {
            assert!([of_an_app, any].iter().all(|it| Regex::new(it).is_ok()));
        }
    }

    #[test]
    fn a_file_of_the_system_or_the_output_of_a_command_is_a_finding() {
        let passwd = "/etc/passwd in response";
        let (html, text, json) = ("text/html", "text/plain", "application/json");
        let page = format!("<h1>Lists</h1><div>{TWO_ACCOUNTS}</div>");
        let string = serde_json::json!({ "output": TWO_ACCOUNTS }).to_string();
        let post = serde_json::json!({ "text": format!("Look:\n{TWO_ACCOUNTS}") }).to_string();
        let (ini, boot) = (
            "; for 16-bit app support\r\n[fonts]\r\n",
            "[boot loader]\r\ntimeout=30\r\n",
        );
        let environ = "HOSTNAME=web01\0PATH=/usr/bin\0DB_PASS=made-up-word\0";
        let id = "<pre>uid=33(www-data) gid=33(www-data) groups=33(www-data)</pre>";
        let config = "<p>Hello &lt;Config {&#39;DEBUG&#39;: False}&gt;</p>";
        check_all(&[
            // The file alone says it, whatever its address.
            ("/a", text, TWO_ACCOUNTS, passwd),
            ("/a", "application/octet-stream", TWO_ACCOUNTS, passwd),
            ("/a", html, TWO_ACCOUNTS, passwd),
            ("/a", json, &string, passwd),
            ("/a", text, "##\n# User Database\n##\nnobody:*:-2:-2:Nobody:/var/empty:/usr/bin/false\nroot:*:0:0:System:/var/root:/bin/sh\ndaemon:*:1:1:System:/var/root:/usr/bin/false\n", passwd),
            ("/a", text, ini, "win.ini in response"),
            ("/a", text, boot, "boot.ini in response"),
            ("/a", "application/octet-stream", environ, "Environment of a process in response"),
            ("/a", html, environ, "Environment of a process in response"),
            // A page about it has the same lines: the request decides.
            ("/a", html, &page, ""),
            // The first line, in the error of a program that could not read it.
            ("/themes?file=/etc/passwd", json, r#"{"ok":false,"message":"no section headers: 'root:x:0:0:root:/root:/bin/bash\\n'"}"#, passwd),
            ("/themes?file=shop", json, r#"{"ok":false,"message":"no section headers: 'root:x:0:0:root:/root:/bin/bash\\n'"}"#, ""),
            ("/man?page=/etc/passwd", html, "<p>As in <code>root:x:0:0:root:/root:/bin/bash</code>.</p>", ""),
            ("/jolokia/exec/a:type=DiagnosticCommand/add/!/etc!/passwd", text, r#"{"value":"At 'root:x:0:0:root:\/root:\/bin\/bash'.\nroot:x:0:0:root:\/root:\/bin\/bash\nbin:x:1:1:bin:\/bin:\/sbin\/nologin\n"}"#, passwd),
            // What a node of a cluster is given, by a name that leads there.
            ("/preview?src=http://rebind.example.com/0.1/meta-data/attributes/kube-env", text, "CLUSTER_NAME: shop\nKUBE_PROXY_TOKEN: bWFkZS11cA==\n", "Metadata of a cloud server in response"),
            ("/docs/kube-env", text, "CLUSTER_NAME: shop\nKUBE_PROXY_TOKEN: bWFkZS11cA==\n", ""),
            ("/a?f=../../etc/passwd", html, &page, passwd),
            ("/a?f=..%252f..%252fetc%252fpasswd", html, &page, passwd),
            ("/a?f=file:///etc/passwd", html, &page, passwd),
            ("/static/%2e%2e/%2e%2e/etc/passwd", html, &page, passwd),
            ("/blog/etc/passwd", html, &page, ""),
            ("/blog?q=/etc/passwd", html, &page, ""),
            ("/blog?next=/home", html, &page, ""),
            ("/a", json, &post, ""),
            ("/a?f=../../etc/passwd", json, &post, passwd),
            ("/a?f=../win.ini", html, "<pre>; for 16-bit app support\n[fonts]</pre>", "win.ini in response"),
            ("/a", html, "<pre>; for 16-bit app support\n[fonts]</pre>", ""),
            // One account is a line of prose.
            ("/a?f=../../etc/passwd", html, "<p>root:x:0:0:root:/root:/bin/bash</p>", ""),
            ("/ping?host=127.0.0.1;id", html, id, "Output of the command id in response"),
            ("/ping?host=127.0.0.1%0aid", html, id, "Output of the command id in response"),
            ("/run?cmd=id", html, id, "Output of the command id in response"),
            ("/docs/id", html, id, ""),
            ("/docs?q=id", html, id, ""),
            ("/hello?name={{config}}", html, config, "Result of a template expression in response"),
            ("/hello?name=ann", html, config, ""),
            // The request itself had the text.
            ("/echo?f=/etc/passwd&text=root:x:0:0:root:/root:/bin/bash%0abin:x:2:2:bin:/bin:/bin/sh", text, "root:x:0:0:root:/root:/bin/bash\nbin:x:2:2:bin:/bin:/bin/sh\n", ""),
        ]);
    }

    #[test]
    fn what_stands_behind_the_server_is_a_finding_where_the_request_asked_for_it() {
        let (html, text, json) = ("text/html", "text/plain", "application/json");
        let cloud = "Metadata of a cloud server in response";
        let service = "Answer of an internal service in response";
        let names = "ami-id\nhostname\ninstance-id\ninstance-type\nmac\n";
        let page = "<ul><li>region</li><li>vendor-data</li><li>public-keys/</li></ul>";
        let project = r#"{"instance":{"serviceAccounts":{"default":{"scopes":["a"]}},"zone":"projects/1/zones/a"}}"#;
        let droplet = r#"{"droplet_id":2756294,"hostname":"web-01","region":"nyc3"}"#;
        let quoted = "<pre>{&quot;compute&quot;:{&quot;vmId&quot;:&quot;02aab8a4&quot;}}</pre>";
        let start = "#cloud-config\nusers:\n  - name: ann\n";
        let pods = r#"{"kind":"PodList","apiVersion":"v1","metadata":{},"items":[]}"#;
        let images = serde_json::json!({ "ok": false, "got": r#"[{"Containers":-1,"ImageID":"sha256:5ab364af1c49"}]"# });
        let store = r#"{"couchdb":"Welcome","version":"3.3.3"}"#;
        let redis = "# Server\r\nredis_version:7.2.4\r\nredis_mode:standalone\r\n";
        check_all(&[
            (
                "/preview?url=http://169.254.169.254/latest/meta-data/",
                text,
                names,
                cloud,
            ),
            (
                "/preview?url=http://169.254.169.254/metadata/v1/",
                html,
                page,
                cloud,
            ),
            (
                "/fetch?u=http://metadata.google.internal/computeMetadata/v1/%3Frecursive=true",
                json,
                project,
                cloud,
            ),
            (
                "/fetch?u=http://[::ffff:a9fe:a9fe]/metadata/v1.json",
                json,
                droplet,
                cloud,
            ),
            (
                "/fetch?u=http://2852039166/metadata/instance",
                html,
                quoted,
                cloud,
            ),
            (
                "/img?src=http://0xa9fea9fe/latest/user-data",
                "image/png",
                start,
                cloud,
            ),
            // The same where nobody asked: a manual, and the console of a cloud.
            ("/docs/metadata", html, page, ""),
            ("/docs?page=metadata", text, names, ""),
            ("/api/droplets/2756294", json, droplet, ""),
            (
                "/api/projects/7?next=http://shop.example.com/",
                json,
                project,
                "",
            ),
            // It says no, or tells of it in words.
            (
                "/preview?url=http://169.254.169.254/latest/",
                html,
                "<p>This address is not allowed: 169.254.169.254</p>",
                "",
            ),
            (
                "/preview?url=http://169.254.169.254/latest/",
                html,
                "<p>Give the instance-id and the hostname of your server.</p>",
                "",
            ),
            (
                "/preview?url=http://10.0.0.1:6443/api/v1/pods",
                json,
                pods,
                service,
            ),
            (
                "/check?target=http://localhost:2375/images/json",
                json,
                &images.to_string(),
                service,
            ),
            (
                "/hook/test?url=http%3A%2F%2F127.1%3A5984%2F",
                json,
                store,
                service,
            ),
            (
                "/feed?url=gopher://127.0.0.1:6379/_INFO",
                text,
                redis,
                service,
            ),
            (
                "/feed?url=http://redis:6379/",
                html,
                "<p>Bad line: -ERR wrong number of arguments for 'get' command</p>",
                service,
            ),
            (
                "/feed?url=dict://192.168.0.7:22/",
                html,
                "<p>Not a feed: SSH-2.0-OpenSSH_9.6p1</p>",
                service,
            ),
            ("/k8s/pods", json, pods, ""),
            ("/k8s/pods?ip=10.0.0.3", json, pods, ""),
            ("/k8s/pods?version=10.3", json, pods, ""),
            ("/check?target=10.0.0.3:10250", json, pods, service),
            ("/k8s/pods?host=https://shop.example.com", json, pods, ""),
            (
                "/login?next=http://localhost:3000/home",
                html,
                "<p>Welcome</p>",
                "",
            ),
            ("/docs/redis", text, redis, ""),
        ]);
        // What the server gives of itself holds keys.
        let keys = concat!(
            r#"{"Code":"Success","Type":"AWS-HMAC","AccessKeyId":"ASIA"#,
            r#"QWERTYUIOPASDFGH","Token":"made-up-word"}"#
        );
        let asked = "/a?u=http://169.254.169.254/latest/meta-data/iam/security-credentials/web";
        let found = listed(&record(asked, json, keys.as_bytes()));
        assert_eq!(found[0].title, cloud);
        assert_eq!(found[0].severity, Severity::High);
        assert!(!found[0].evidence.contains("made-up"));
        assert!(found[0]
            .detail
            .ends_with("The value `u` of the request brought it."));
    }

    #[test]
    fn a_file_of_the_system_is_told_by_its_form_where_the_request_asked_for_it() {
        let (html, text, json) = ("text/html", "text/plain", "application/json");
        let file = "File of the system in response";
        let ports = "  sl  local_address rem_address   st tx_queue rx_queue\n   0: 0100007F:0CEA 00000000:0000 0A\n";
        let hosts = "127.0.0.1\tlocalhost\n127.0.1.1\tweb-1\n";
        let conf = "<pre>\n# See ldap.conf(5) for details\nBASE dc=example,dc=com\nbindpw made-up-word\n</pre>";
        let string = serde_json::json!({ "file": "# This file is made by the installer\nroot soft core 0\n" });
        let maps = "55d0c0a00000-55d0c0a28000 r--p 00000000 08:01 131 /usr/bin/cat\n55d0c0a28000-55d0c0a9f000 r-xp 00028000 08:01 131 /usr/bin/cat\n";
        check_all(&[
            // This one alone says it.
            ("/a", text, ports, file),
            (
                "/de/..%252f..%252fproc%252fnet%252ftcp",
                html,
                &format!("<h1>404</h1><p>{ports}</p>"),
                file,
            ),
            ("/a", html, &format!("<h1>Ports</h1><pre>{ports}</pre>"), ""),
            ("/a?f=/etc/hosts", text, hosts, file),
            (
                "/a?f=..\\..\\windows\\system32\\drivers\\etc\\hosts",
                html,
                "<pre># Copyright (c) 1993-2009 Microsoft Corp.\r\n#\r\n</pre>",
                file,
            ),
            ("/a?f=....//....//proc/self/maps", text, maps, file),
            ("/a?f=../../../etc/ldap/ldap.conf", html, conf, file),
            (
                "/a?f=file:///etc/security/limits.conf",
                json,
                &string.to_string(),
                file,
            ),
            (
                "/a?f=/etc/os-release",
                html,
                "<p>PRETTY_NAME=\"Debian GNU/Linux 12 (bookworm)\"\nNAME=\"Debian GNU/Linux\"</p>",
                file,
            ),
            // The same in a manual, and a page that says no.
            ("/docs/hosts", text, hosts, ""),
            ("/docs/etc/hosts", html, conf, ""),
            ("/docs?q=/etc/ldap/ldap.conf", html, conf, ""),
            (
                "/a?f=/etc/ldap/ldap.conf",
                html,
                "<style>\n#main { color: red }\n</style><p>No such page.</p>",
                "",
            ),
            ("/a?f=ldap.conf", html, conf, ""),
            // A document about one.
            (
                "/docs?page=etc/fstab",
                text,
                "# The file fstab\nIt lists the disks.\n",
                "",
            ),
            (
                "/docs?file=/etc/fstab",
                text,
                "# The file fstab\n\nIt lists the disks.\n",
                "",
            ),
            (
                "/view?file=C:/docs/readme.txt",
                text,
                "# Read me first\nx\n",
                "",
            ),
            (
                "/docs?file=/etc/hosts",
                html,
                "<p>Write <code>127.0.0.1 localhost</code> in it.</p>",
                "",
            ),
            ("/a?f=etc", text, "# Notes\nBuy milk\n", ""),
        ]);
    }

    #[test]
    fn what_a_command_prints_is_told_by_its_form_in_each_language() {
        let (html, text, json) = ("text/html", "text/plain", "application/json");
        let command = "Output of a command in response";
        let folder = " Verzeichnis von C:\\inetpub\r\n\r\n03.11.2026  22:05    <DIR>          .\r\n03.11.2026  22:05    <DIR>          ..\r\n";
        let french = "03/11/2026  22:05    &lt;REP&gt;          .\n03/11/2026  22:05    &lt;REP&gt;          ..\n";
        let string = serde_json::json!({ "out": folder }).to_string();
        let net = "\nConfiguration IP de Windows\n\n   Suffixe DNS propre \u{e0} la connexion. . . : example.com\n   Adresse IPv4. . . . . . . . . . . . . .: 192.0.2.11\n   Masque de sous-r\u{e9}seau. . . . . . . . . : 255.255.255.0\n";
        let files = "total 12\ndrwxr-xr-x 2 www-data www-data 4096 Nov  3 10:05 inc\n-rw-r--r-- 1 root     root      812 Feb 11  2024 db.php\n";
        let kernel =
            "Linux web-1 6.1.0-18-amd64 #1 SMP PREEMPT_DYNAMIC Debian 6.1.76-1 x86_64 GNU/Linux\n";
        let sockets = "  TCP    0.0.0.0:135            0.0.0.0:0              ABH\u{d6}REN         896\n  TCP    0.0.0.0:445            0.0.0.0:0              ABH\u{d6}REN         4\n";
        let variables = "SHELL=/bin/sh\nPWD=/srv/shop\nDB_PASS=made-up-word\nPATH=/usr/bin:/bin\n";
        check_all(&[
            ("/run?job=backup%20%26%20dir", text, folder, command),
            ("/run?job=a%7Cdir%20C:%5C", json, &string, command),
            (
                "/run?cmd=dir",
                html,
                &format!("<pre>{french}</pre>"),
                command,
            ),
            (
                "/ping?ip=127.0.0.1%26ipconfig",
                html,
                &format!("<pre>{net}</pre>"),
                command,
            ),
            (
                "/ping?ip=;ls+-la",
                html,
                &format!("<pre>{files}</pre>"),
                command,
            ),
            (
                "/ping?ip=$(uname+-a)",
                html,
                &format!("<p>Unknown host {kernel}</p>"),
                command,
            ),
            ("/ping?ip=1%7Cnetstat+-ano", text, sockets, command),
            (
                "/ping?ip=1%7Cwhoami",
                html,
                "<pre>iis apppool\\shop</pre>",
                command,
            ),
            (
                "/ping?ip=1%0a/usr/bin/env",
                html,
                &format!("<pre>{variables}</pre>"),
                command,
            ),
            (
                "/ping?ip=1%26ver",
                html,
                "<pre>\nMicrosoft Windows [Versi\u{f3}n 10.0.20348.2322]\n</pre>",
                command,
            ),
            (
                "/run?command=set",
                html,
                &format!("<pre>{variables}</pre>"),
                command,
            ),
            ("/run?a=ls+-la", text, files, command),
            // A page about it, by its language or its topic.
            (
                "/docs/install?lang=bash",
                html,
                &format!("<pre>$ ls -l\n{files}</pre>"),
                "",
            ),
            ("/docs?topic=ls", html, &format!("<pre>{files}</pre>"), ""),
            ("/docs?section=net", html, &format!("<p>{sockets}</p>"), ""),
            ("/files?type=set", text, files, ""),
            // Nobody asked: a manual, a list of files, a build log.
            ("/docs/dir", html, &format!("<pre>{french}</pre>"), ""),
            ("/files?sort=name", text, files, ""),
            ("/files?tag=a;b", text, files, ""),
            ("/files?q=ls+-la", html, &format!("<pre>{files}</pre>"), ""),
            ("/builds/7/log", text, kernel, ""),
            // The tool itself, and a server that says no.
            (
                "/ping?ip=127.0.0.1",
                html,
                "<pre>64 bytes from 127.0.0.1: icmp_seq=1 ttl=64 time=0.04 ms</pre>",
                "",
            ),
            (
                "/ping?ip=1%7Cwhoami",
                html,
                "<p>1|whoami is no address</p>",
                "",
            ),
            (
                "/book?chapter=1;ls",
                html,
                "<ul><li>Contents . . . . . . . . : 7</li></ul>",
                "",
            ),
        ]);
        let found = listed(&record("/a?ip=1%0aenv", text, variables.as_bytes()));
        assert!(
            !found[0].evidence.contains("made-up"),
            "{}",
            found[0].evidence
        );
    }

    #[test]
    fn a_file_of_the_system_says_what_brought_it_and_no_secret() {
        let page = format!("<div>{TWO_ACCOUNTS}</div>");
        let found = listed(&record(
            "/a?page=../../etc/passwd",
            "text/html",
            page.as_bytes(),
        ));
        assert_eq!(found[0].severity, Severity::High);
        assert_eq!(found[0].evidence, "root:x:0:0:root:/root:/bin/bash");
        assert!(found[0]
            .detail
            .ends_with("The value `page` of the request brought it."));

        let hash = concat!("$6$Zm9v", "YmFy$notARealHashOnlyMadeUpWordsHere");
        let shadow = format!("root:{hash}:20400:0:99999:7:::\nbin:*:20400:0:99999:7:::\n");
        let environ = b"HOME=/root\0PATH=/bin\0DB_PASS=made-up-word\0";
        for (path, body) in [
            ("/a", shadow.as_bytes()),
            (
                "/a?page=../../etc/shadow",
                format!("<p>{shadow}</p>").as_bytes(),
            ),
            ("/a?page=/proc/self/environ", environ),
        ] {
            let found = listed(&record(path, "text/html", body));
            let title = &found[0].title;
            assert_eq!(found.len(), 1, "{path} {title}");
            let shown = format!("{} {}", found[0].evidence, found[0].detail);
            assert!(
                !shown.contains("notAReal") && !shown.contains("made-up"),
                "{shown}"
            );
        }
    }

    #[test]
    fn code_of_a_server_is_a_finding_in_each_language() {
        let (html, text, file) = ("text/html", "text/plain", "application/octet-stream");
        let script = "application/javascript";
        // Each language, and the nearest text that is none.
        check_all(&[
            // A short tag, which `<?xml` and what Office writes are not.
            ("/a", html, "<p>a</p>\n<? include('a.php'); ?>", "PHP source code in response"),
            ("/a", html, "<title><?=SITE_NAME?></title>", "PHP source code in response"),
            ("/a", html, "<h1><?= esc_html(name()) ?></h1>", "PHP source code in response"),
            ("/a", html, "<?mso-application progid=\"Word\"?><?import namespace=\"o\"?>", ""),
            ("/a.php", html, "$body = <<<EOT\nDear\nEOT;\n?>\n<p>Sent</p>", "PHP source code in response"),
            ("/a.php", html, "$body is what costs $5", ""),
            // In colours: the whole answer, or what the request asked for.
            ("/a", html, "<code><span style=\"color: #000000\">\n<span style=\"color: #0000BB\">&lt;?php<br /></span></code>", "PHP source code in response"),
            ("/a?source", html, "<p>a</p><pre><code style=\"color: #000000\"><span style=\"color: #0000BB\">&lt;?php\n</span></code></pre>", "PHP source code in response"),
            // The page of a contest, which shows it with words around it.
            ("/a?view=source", html, "<p>a</p><pre><code style=\"color: #000000\"><span style=\"color: #0000BB\">&lt;?php\n</span></code></pre>", ""),
            ("/manual/a.php", html, "<p>a</p><pre><code style=\"color: #000000\"><span style=\"color: #0000BB\">&lt;?php\n</span></code></pre>", ""),
            ("/a", html, "<table><c:forEach items=\"${orders}\" var=\"o\"></c:forEach>", "JSP source code in response"),
            ("/a.jsp", html, "<p>Try <%= guess.getHint() %></p>", "JSP source code in response"),
            ("/a.ejs", html, "<p>Try <%= guess.getHint() %></p>", ""),
            ("/a.jsp", html, "<script type=\"text/template\"><%= guess.getHint() %></script>", ""),
            ("/a.ashx", text, "<%@ WebHandler Language=\"C#\" Class=\"A\" %>", "ASP source code in response"),
            ("/a", html, "<!-- #include file=\"a.asp\" -->\n<% If Session(\"u\") = \"\" Then %>", "ASP source code in response"),
            ("/a", html, "<cfif a><cfabort></cfif>", "ColdFusion source code in response"),
            ("/a", html, "<cf-widget></cf-widget>", ""),
            ("/a", html, "<% @orders.each do |order| %>", "Ruby source code in response"),
            ("/a", html, "<% orders.forEach(order => { %>", ""),
            ("/a.py", file, "import os\nfrom flask import Flask\n", "Python source code in response"),
            ("/shop/settings.py", text, "DEBUG = True\nSECRET_KEY = 'made-up-word'\n", "Python source code in response"),
            ("/a.py", file, "import sys\nprint(sys.argv)\n", ""),
            ("/a.py", file, "from pyscript import when\n", ""),
            ("/examples/a.py", file, "from flask import Flask\n", ""),
            ("/a.rb", file, "require 'sinatra'\n", "Ruby source code in response"),
            ("/a.rb", file, "require 'json'\n", ""),
            ("/cgi-bin/a.pl", file, "#!/usr/bin/perl\nuse DBI;\n", "Perl source code in response"),
            ("/a.pl", file, "#!/usr/bin/perl\nuse strict;\n", ""),
            ("/cgi-bin/a", file, "#!/bin/sh\necho \"Content-type: text/plain\"\n", "Shell source code in response"),
            ("/install.sh", text, "#!/bin/sh\necho \"done\"\n", ""),
            ("/A.java", text, "package a;\n\nimport org.springframework.stereotype.Controller;\n", "Java source code in response"),
            ("/A.java", text, "import java.util.List;\n", ""),
            ("/A.kt", file, "import io.ktor.server.application.*\n", "Kotlin source code in response"),
            ("/A.kt", file, "import androidx.compose.ui.Modifier\n", ""),
            ("/A.scala", file, "import play.api.mvc._\n", "Scala source code in response"),
            ("/A.scala", file, "import scala.math._\n", ""),
            ("/A.cs", file, "\u{feff}using Microsoft.AspNetCore.Mvc;\n", "C# source code in response"),
            ("/A.cs", file, "using System;\nusing UnityEngine;\n", ""),
            ("/A.aspx.vb", file, "Imports System.Data.SqlClient\n", "Visual Basic source code in response"),
            ("/A.vb", file, "Imports System\n", ""),
            ("/A.cshtml", html, "\u{feff}@page\n@model AModel\n<h1>a</h1>", "Razor source code in response"),
            ("/A.cshtml", html, "<h1>Write to a@page.example.com</h1>", ""),
            ("/A.cshtml", html, "<style>\n@page { margin: 0 }\n</style>", ""),
            ("/main.go", file, "package main\n\nimport (\n\t\"net/http\"\n)\n", "Go source code in response"),
            ("/main.go", file, "package main\n\nimport \"fmt\"\n", ""),
            ("/server.js", script, "'use strict';\nconst express = require('express');\n", "Node.js source code in response"),
            ("/app.mjs", script, "import mysql from 'mysql2/promise';\n", "Node.js source code in response"),
            ("/src/a.controller.ts", "video/mp2t", "import { Get } from '@nestjs/common';\n", "Node.js source code in response"),
            // A worker of Cloudflare, which the folder of the site has beside it.
            ("/_worker.js", script, "var src = {\n  async fetch(request, env, ctx) {\n    return env.DB.prepare('select 1').all();\n  }\n};\n", "Node.js source code in response"),
            ("/sw.js", script, "self.addEventListener('fetch', (event) => {\n  event.respondWith(fetch(event.request));\n});\n", ""),
            ("/a.js", script, "import { ref } from 'vue';\nconst a = \"const e = require('express')\\n\";\n", ""),
            ("/a.lua", file, "ngx.say(\"hello\")\n", "Lua source code in response"),
            ("/a.lua", file, "print(\"hello\")\n", ""),
            ("/a.ex", file, "defmodule Shop.Router do\n", "Elixir source code in response"),
            ("/a.ex", file, "IO.puts(\"hello\")\n", ""),
            ("/main.rs", file, "use axum::Router;\n", "Rust source code in response"),
            ("/main.rs", file, "use std::io;\n", ""),
            ("/views/a.blade.php", text, "@extends('layout')\n", "Blade source code in response"),
            ("/a.html.twig", text, "{% extends 'base.html.twig' %}\n", "Twig source code in response"),
            ("/a.mustache", text, "{{#order}}{{/order}}\n", ""),
        ]);
    }

    #[test]
    fn code_of_an_app_counts_by_its_library_and_any_where_a_value_left_the_folder() {
        const TEXT: &str = "text/plain";
        // What only an app on a server has, wherever the file is.
        for (path, body, language) in [
            (
                "/schema.rb",
                "ActiveRecord::Schema[7.1].define(version: 1) do\n",
                "Ruby",
            ),
            ("/app.rb", "class Shop < Sinatra::Base\n", "Ruby"),
            (
                "/views.py",
                "@router.post(\"/pay\")\nasync def pay():\n",
                "Python",
            ),
            (
                "/models.py",
                "class Order(models.Model):\n    pass\n",
                "Python",
            ),
            (
                "/Shop/Cart.pm",
                "package Shop::Cart;\n\n# Sums.\nuse strict;\n",
                "Perl",
            ),
            (
                "/Pay.java",
                "package com.example;\n\n@RestController\npublic class Pay {\n",
                "Java",
            ),
            (
                "/Pay.kt",
                "package com.example\n\n@Service\nclass Pay\n",
                "Kotlin",
            ),
            (
                "/Pay.cs",
                "namespace Shop;\n\n[ApiController]\npublic class Pay\n",
                "C#",
            ),
            (
                "/pay.go",
                "package pay\n\nimport (\n\t\"github.com/jackc/pgx/v5\"\n)\n",
                "Go",
            ),
            ("/pay.ts", "import { hash } from 'bcrypt'\n", "Node.js"),
            (
                "/core.clj",
                "(ns shop.core\n  (:require [ring.adapter.jetty]))\n",
                "Clojure",
            ),
            ("/pay.erl", "-module(pay).\n", "Erlang"),
            ("/main.swift", "import Vapor\n", "Swift"),
        ] {
            let found = listed(&record(path, TEXT, body.as_bytes()));
            let title = format!("{language} source code in response");
            assert_eq!(found.len(), 1, "{path}: {found:?}");
            assert_eq!(
                (found[0].title.as_str(), &found[0].severity),
                (title.as_str(), &Severity::Medium),
                "{path}"
            );
            assert!(
                listed(&record(&format!("/docs{path}"), TEXT, body.as_bytes())).is_empty(),
                "{path}"
            );
        }
        // What each program of the language begins with.
        for (file, body, language) in [
            ("token.py", "import hashlib\n\ndef token(user):\n", "Python"),
            ("order.rb", "module Shop\n  class Order\n", "Ruby"),
            ("sum.pl", "my $sum = 0;\n", "Perl"),
            ("run.sh", "#!/bin/sh\ncurl example.com\n", "Shell"),
            (
                "Pay.java",
                "package com.example.shop;\n\npublic class Pay {\n",
                "Java",
            ),
            (
                "Pay.kt",
                "package com.example.shop\n\nclass Pay\n",
                "Kotlin",
            ),
            (
                "Pay.scala",
                "package com.example.shop\n\nobject Pay\n",
                "Scala",
            ),
            ("Pay.cs", "using System;\n\nnamespace Shop\n{\n", "C#"),
            (
                "Pay.vb",
                "Imports System\n\nPublic Class Pay\n",
                "Visual Basic",
            ),
            ("pay.go", "package pay\n\nfunc Sum() int {\n", "Go"),
            (
                "pay.js",
                "const fs = require('fs')\n\nmodule.exports = {}\n",
                "Node.js",
            ),
            ("pay.ts", "export function sum(a: number) {\n", "TypeScript"),
            ("Pay.tsx", "import { Cart } from './cart';\n", "TypeScript"),
            ("pay.lua", "local pay = {}\n", "Lua"),
            ("pay.rs", "pub fn sum() -> u32 {\n", "Rust"),
        ] {
            for path in [
                format!("/export?file=../lib/{file}"),
                format!("/export?file=%2Fsrv%2Fshop%2F{file}"),
            ] {
                let found = listed(&record(&path, TEXT, body.as_bytes()));
                assert_eq!(found.len(), 1, "{path}: {found:?}");
                assert_eq!(
                    found[0].title,
                    format!("{language} source code in response")
                );
                assert_eq!(found[0].severity, Severity::High, "{path}");
            }
            // A page of lessons, and a viewer that shows its own files.
            for path in [
                format!("/lessons/{file}"),
                format!("/view?file={file}"),
                format!("/view?file=lessons/{file}"),
            ] {
                assert!(
                    listed(&record(&path, TEXT, body.as_bytes())).is_empty(),
                    "{path}"
                );
            }
            let words = format!("There is no file {file}.");
            let path = format!("/export?file=../lib/{file}");
            assert!(
                listed(&record(&path, TEXT, words.as_bytes())).is_empty(),
                "{path}"
            );
        }
        // A script for the browser that a loader gives out.
        let script = "import { a } from './a.js'\nvar b = 1;\nfunction c() {}\n";
        assert!(listed(&record(
            "/load?file=/srv/js/app.js",
            "text/javascript",
            script.as_bytes()
        ))
        .is_empty());
    }

    #[test]
    fn code_that_a_text_only_quotes_is_no_finding() {
        let (html, text) = ("text/html", "text/plain");
        let php = "<?php\n$a = 1;\necho $a;\n";
        let flask = "from flask import Flask\n";
        let quoted = [
            format!("<p>Save this:</p><pre class=\"brush: php\">{php}</pre>"),
            format!("<p>Save this:</p><code>{php}</code>"),
            format!("<feed><content><![CDATA[<p>So:</p>[php]{php}[/php]]]></content></feed>"),
        ];
        for body in &quoted {
            check_all(&[("/a", html, body, "")]);
        }
        let fence = format!("Sure:\n\n```php\n{php}```\n\nTry it.\n");
        let event = format!("data: {php}\n\n");
        let patch = format!("diff --git a/a.php b/a.php\n@@ -1 +1 @@\n {php}");
        let pdf = format!("%PDF-1.4\nstream\n({php}) Tj\n");
        check_all(&[
            ("/api/chat", text, &fence, ""),
            ("/api/chat", "text/event-stream", &event, ""),
            ("/12.diff", text, &patch, ""),
            ("/a.pdf", "application/pdf", &pdf, ""),
            ("/shop/change_log.txt", text, php, ""),
            // Whoever has a repository or a CDN gives code to everybody.
            ("/ann/shop/-/raw/main/a.php", text, php, ""),
            ("/ann/shop/-/raw/main/a.py", text, flask, ""),
            ("/gh/ann/shop@1.2.0/a.php", text, php, ""),
            // A path that leaves such a folder is after another file.
            (
                "/node_modules/../../etc/passwd",
                text,
                TWO_ACCOUNTS,
                "/etc/passwd in response",
            ),
            (
                "/node_modules/%2e%2e/app.py",
                text,
                flask,
                "Python source code in response",
            ),
            // What was asked for counts wherever it stands.
            (
                "/a?file=../a.php",
                html,
                &quoted[0],
                "PHP source code in response",
            ),
            ("/a?file=a.php", text, php, "PHP source code in response"),
        ]);
    }

    #[test]
    fn a_file_out_of_a_filter_or_a_string_is_the_source_too() {
        let (html, json) = ("text/html", "application/json");
        let php = "PHP source code in response";
        let code = "<?php\r\n$user = 'shop'; // 가게 🙂\n$pass = 'made-up-word';\n";
        let of = |file: &str| format!("<div>{}</div>", STANDARD.encode(file));
        let (base64, accounts, words) = (of(code), of(TWO_ACCOUNTS), of("made up words, no code"));
        let quoted = serde_json::json!({ "text": format!("Write this: {code}") }).to_string();
        let string = serde_json::json!({ "file": [{ "text": code }] }).to_string();
        let slashes = format!(
            "{{\"a\":\"{}\"}}",
            STANDARD.encode(code).replace('/', "\\/")
        );
        let flask = "{\"text\":\"import os\\nfrom flask import Flask\\n\\n\"}";
        let filter = "/a?page=php://filter/convert.base64-encode/resource=a";
        check_all(&[
            (filter, html, &base64, php),
            (filter, html, &accounts, "/etc/passwd in response"),
            (filter, html, &words, ""),
            (filter, json, &slashes, php),
            (
                "/a?page=php%3A%2F%2Ffilter%2Fread%3Dstring.rot13%2Fresource%3Da",
                html,
                "<p>a</p><?cuc\n$n = 1;",
                php,
            ),
            // Nobody asked for it.
            ("/a?page=a", html, &base64, ""),
            ("/a?name=../a.php", json, &string, php),
            ("/a?name=a.php", json, &string.replace('<', "\\u003C"), php),
            ("/a?name=a.php", json, &quoted, ""),
            ("/a?q=a.php", json, &string, ""),
            ("/a", json, &string, ""),
            (
                "/a?name=../a.py",
                json,
                flask,
                "Python source code in response",
            ),
            ("/a?name=a.txt", json, flask, ""),
        ]);
    }

    #[test]
    fn a_finding_of_source_code_says_what_brought_it_and_no_secret() {
        let code = "<?php $db = mysqli_connect('db01', 'shop', 'made-up-word'); $pass = 'made-up-word'; $config['db_pass'] = \"made-up-word\";";
        let filter = "/a?page=php://filter/convert.base64-encode/resource=a";
        let base64 = STANDARD.encode(code);
        let string = serde_json::json!({ "text": format!("{code}\n\n") }).to_string();
        let python =
            "SECRET_KEY = 'made-up-word'\nDATABASE_URL = 'mysql://shop:made-up-word@db01'\n";
        for (path, kind, body, brought) in [
            ("/a", "text/html", code, false),
            ("/a?file=../a.php", "text/html", code, true),
            ("/static../settings.py", "text/plain", python, true),
            (filter, "text/html", &base64, true),
            ("/a?file=a.php", "application/json", &string, true),
            // Without quotes, behind a type, and in another kind of quotes.
            (
                "/a?f=../a.sh",
                "text/plain",
                "#!/bin/sh\nexport DB_PASS=made-up-word\n",
                true,
            ),
            (
                "/a?f=../a.sh",
                "text/plain",
                "export DB_PASS=made-up-word\n",
                true,
            ),
            (
                "/a?f=../a.ts",
                "text/plain",
                "export const password: string = 'made-up-word'\n",
                true,
            ),
            (
                "/a?f=../a.ts",
                "text/plain",
                "export const DB_PASSWORD = `made-up-word`\n",
                true,
            ),
            (
                "/a?f=../a.rs",
                "text/plain",
                "pub const PASSWORD: &str = \"made-up-word\";\n",
                true,
            ),
            (
                "/a?f=../a.clj",
                "text/plain",
                "(ns shop.db) (def password \"made-up-word\")\n",
                true,
            ),
        ] {
            let found = listed(&record(path, kind, body.as_bytes()));
            let severity = if brought {
                Severity::High
            } else {
                Severity::Medium
            };
            assert_eq!((found.len(), &found[0].severity), (1, &severity), "{path}");
            assert_eq!(
                found[0].detail.ends_with("of the request brought it."),
                brought
            );
            assert!(
                !found[0].evidence.contains("made-up"),
                "{}",
                found[0].evidence
            );
            assert!(
                !found[0].evidence.contains(&base64),
                "{}",
                found[0].evidence
            );
        }
    }

    /// A session of 0.5.1 has these under the same titles.
    #[tokio::test]
    async fn a_file_that_an_older_version_listed_is_not_listed_again() {
        let (text, file) = ("text/plain", "application/octet-stream");
        let rows: [(&str, &str, &str, &[u8]); 13] = [
            ("PHP source code in response", "/a.php", text, b"<?php\n"),
            (
                "JSP source code in response",
                "/a.jsp",
                text,
                b"<%@ page %>",
            ),
            (
                "ASP source code in response",
                "/a.aspx",
                text,
                b"<%@ Page %>",
            ),
            (
                "ColdFusion source code in response",
                "/a.cfm",
                text,
                b"<cfquery>",
            ),
            (
                "web.config file exposed",
                "/web.config",
                text,
                b"<configuration>",
            ),
            (
                "Git repository exposed",
                "/.git/index",
                file,
                b"DIRC\0\0\0\x02\0",
            ),
            (
                ".DS_Store file exposed",
                "/.DS_Store",
                file,
                b"\0\0\0\x01Bud1\0",
            ),
            ("Backup copy of a file exposed", "/a.py.bak", text, b"a = 1"),
            (
                "Database dump exposed",
                "/a.sql",
                text,
                b"-- MySQL dump 10.13\nINSERT INTO a VALUES (1);\n",
            ),
            (
                "Password hash file exposed",
                "/shadow",
                text,
                b"root:$6$abcdefgh$0123456789abcdef:1:0:9:7:::\n",
            ),
            (
                "Log file exposed",
                "/a.log",
                text,
                b"[2026-12-29 10:00:00] production.ERROR: No order\n",
            ),
            (
                ".env file exposed",
                "/.env",
                text,
                b"APP_ENV=production\nDB_PASSWORD=made-up\n",
            ),
            (
                "phpinfo() page exposed",
                "/info.php",
                "text/html",
                b"<title>PHP 8.2.12 - phpinfo()</title>",
            ),
        ];
        for (title, path, kind, body) in rows {
            let of = |severity| {
                let mut found = listed(&record(path, kind, body));
                assert_eq!(found.len(), 1, "{title}: {found:?}");
                let mut found = found.remove(0);
                assert_eq!(found.title, title);
                found.severity = severity;
                found
            };
            let mut before = of(Severity::Medium);
            before.evidence = "what 0.5.1 showed".into();
            before.hidden = true;
            let store = ScannerStore::from_findings(100, vec![before.clone()]);
            assert!(!store.push(of(Severity::High)).await, "{title}: live");
            store.replace_all(vec![before, of(Severity::High)]).await;
            let counts = (store.count().await, store.hidden_count().await);
            assert_eq!(counts, (0, 1), "{title}: after a rescan");
        }
    }

    /// Each of the two is the other in ROT13, so whoever turns a text until it
    /// has none never ends.
    #[test]
    fn a_text_with_both_tags_of_php_is_turned_once() {
        let php = "PHP source code in response";
        for code in [
            "<?php $pass = 'made-up'; $cnff = 'znqr-hc';\n\n// <?cuc\n",
            "<?cuc $cnff = 'znqr-hc'; $pass = 'made-up';\n\n<?php $a = 1;\n",
        ] {
            let mut left = code.as_bytes().to_vec();
            for secret in secrets(code, php) {
                left[secret].fill(b'.');
            }
            let left = String::from_utf8(left).unwrap();
            assert!(
                !left.contains("made-up") && !left.contains("znqr-hc"),
                "{left}"
            );

            let json = serde_json::json!({ "text": code }).to_string();
            let rot13 = "/a?f=php://filter/string.rot13/resource=a.php";
            check_all(&[
                ("/a", "text/html", code, php),
                ("/a?f=a.php", "text/html", code, php),
                (rot13, "text/html", code, php),
                (rot13, "application/json", &json, php),
                ("/a", "application/json", &json, ""),
            ]);
        }
    }

    #[test]
    fn a_password_at_the_end_of_what_is_read_is_not_shown() {
        let first = "a".repeat(150);
        for length in 0..60 {
            let code = format!(
                "<?php $password = '{first}'; $a = '{}'; $b = 'mysql://shop:made-up-9@db01/a';",
                "b".repeat(length)
            );
            let found = listed(&record("/a.php", "text/html", code.as_bytes()));
            assert!(!found[0].evidence.contains("made"), "{}", found[0].evidence);
        }
    }

    /// Whoever reads a place again for each name on a line, or an answer for
    /// each file that a request names, takes minutes for these.
    #[test]
    fn an_answer_made_to_be_slow_is_read_once() {
        let begun = std::time::Instant::now();
        let fill = |text: &str| text.repeat(128 * 1024 / text.len());
        for unit in [
            "pass=",
            "sshpass ",
            "<span pass=>",
            "mysql ",
            "connect(,'",
            "<?cuc pass ",
        ] {
            secrets(&fill(unit), "Shell source code in response");
        }
        let many = |file: &str| format!("/a?{}", vec![file; 3000].join("&"));
        let json = serde_json::json!([fill("import a\n")]).to_string();
        listed(&record(
            &many("a=x.py"),
            "application/json",
            json.as_bytes(),
        ));
        let text = fill("INSERT <!-- a\n");
        listed(&record(
            &many("a=.env&a=a.sql"),
            "text/plain",
            text.as_bytes(),
        ));
        assert!(begun.elapsed().as_secs() < 30, "{:?}", begun.elapsed());
    }

    #[test]
    fn letters_of_more_than_one_byte_are_never_cut() {
        let signs = [
            TWO_ACCOUNTS,
            "uid=33(www-data) gid=33(www-data)",
            "<?php ",
            "<? include(",
            "<?=t(",
            "<%@ page %>",
            "<c:if test=\"${a}\">",
            "<cfif ",
            "<% a do |b| %>",
            "&lt;?php",
            "```",
            "<![CDATA[",
            "<pre>",
            "<code>",
            "<!--",
            "\"",
            "\\",
            "PATH=/a\0",
            "Config {'A",
            "$pass = '",
            "PDO(",
            "password: \\\"",
            "a mysql -p",
            "\ndata:\n a: ",
            "<?cuc ",
        ];
        for wide in ["가나다", "🙂", "\u{3000}", "\u{a0}"] {
            for sign in signs {
                let half = sign.char_indices().nth(sign.chars().count() / 2).unwrap().0;
                let inside = format!("{}{wide}{}", &sign[..half], &sign[half..]);
                for body in [
                    format!("{wide}{sign}{}", wide.repeat(90)),
                    format!("{sign}{wide}{sign}"),
                    format!("{{\"a\":\"{wide}{sign}{wide}"),
                    inside,
                ] {
                    for path in [
                        "/a.php",
                        "/a.py?source",
                        "/a?f=../etc/passwd",
                        "/a?f=;id",
                        "/a?f={{a}}",
                        "/a?f=php://filter/string.rot13/resource=a.php",
                    ] {
                        listed(&record(path, "text/html", body.as_bytes()));
                        listed(&record(path, "application/json", body.as_bytes()));
                    }
                    let filter = "/a?f=php://filter/convert.base64-encode/resource=a";
                    let base64 = STANDARD.encode(&body);
                    listed(&record(filter, "text/html", base64.as_bytes()));
                    for title in ["PHP source code in response", "Kubernetes secret exposed"] {
                        let mut ranges = secrets(&body, title).into_iter();
                        assert!(ranges.all(|it| body.get(it).is_some()), "{title}: {body}");
                    }
                }
            }
        }
    }
}
