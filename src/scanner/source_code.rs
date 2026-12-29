//! Code of the server that a client gets: a page whose tags were sent instead of
//! run, a copy of a script served as a file, and what a comment has of either.
//! And the files of the system, or the output of a command, that a request got
//! out of it.

use std::{borrow::Cow, sync::LazyLock};

use aho_corasick::AhoCorasick;
use regex::Regex;

use super::{
    element_spans, evidence_window, is_binary_body, is_comment_finding, javascript_or_css_response,
    location_for_line, make_finding, percent_decode, previous_char_boundary, request_names,
    response_can_contain_html_comments, response_mime_essence, returned_input::values, served,
    truncate_evidence, ScannerFinding, Severity, MOST_SEARCHED,
};
use crate::model::TransactionRecord;

/// What a value looks like that asks for a file of the system.
const A_FILE: &str =
    r"(?i)\.\.[/\\]|/etc/|/proc/|^(?:file|php)://|passwd|shadow|environ|(?:win|boot)\.ini";
/// And one that runs a command.
const A_COMMAND: &str = r"[;|&`\n]|\$\(|^\s*(?:/usr/bin/)?id\s*$";
const AN_EXPRESSION: &str = r"\{\{|\{%|[$#*@]\{|<%|__";

/// What only a file of the system has, or a command prints: the title, a text
/// that each of them has, how it looks, what in a request asks for it, whether
/// the file alone is enough when nothing did, and what it means. The first
/// group of a pattern is all that a finding shows of it.
static GIVEN: LazyLock<Vec<(&str, &[&str], Regex, Regex, bool, &str)>> = LazyLock::new(|| {
    let rows: &[(&str, &[&str], &str, &str, bool, &str)] = &[
        (
            "/etc/passwd in response",
            &["root:"],
            r"(root:[x*!]?:0:0:[^:\n<]{0,80}:/[^:\n<]{0,80}:[^:\n<]{0,80})\r?\n[\w.-]{1,32}:[^:\n<]{0,80}:-?\d+:-?\d+:",
            A_FILE,
            true,
            "This is the list of accounts of the server. Whatever gave it reads any file that the app can: look for its settings, and for its source code.",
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
            "Output of the command id in response",
            &["uid="],
            r"(uid=\d+\([\w.-]{1,32}\) gid=\d+\([\w.-]{1,32}\))",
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
    ];
    let of = |pattern: &str| Regex::new(pattern).expect("valid");
    rows.iter()
        .map(|&(title, near, looks, asks, alone, means)| {
            (title, near, of(looks), of(asks), alone, means)
        })
        .collect()
});

/// The texts that the rows of `GIVEN` need, looked for in one pass.
static NEAR: LazyLock<(AhoCorasick, Vec<&str>)> = LazyLock::new(|| {
    let mut texts: Vec<&str> = GIVEN.iter().flat_map(|it| it.1.iter().copied()).collect();
    texts.sort();
    texts.dedup();
    (AhoCorasick::new(&texts).expect("valid"), texts)
});

/// Hosts and addresses that give the files of a project to everybody: a
/// repository, and what serves the packages of one.
pub(super) fn is_public_code(record: &TransactionRecord) -> bool {
    static PUBLIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)^(?:[\w-]+\.)*(?:github(?:usercontent)?\.com|gitlab\.com|bitbucket\.org|codeberg\.org|gitee\.com|googlesource\.com|jsdelivr\.net|unpkg\.com|esm\.sh|npmjs\.org|pythonhosted\.org)(?::\d+)?/",
            // GitLab, Gitea, cgit and gitweb of anybody, a package with its
            // version, and a Maven repository.
            r"|/-/(?:raw|blob|blame)/|/(?:raw|src)/(?:branch|commit|tag)/|/plain/.*[?&]h=|[?&;]a=blob|/repos/.+/contents/|/repository/files/|/_apis/git/|@v?\d+\.\d+[^/]*/|/node_modules/|/maven2?/",
        ))
        .expect("valid")
    });
    PUBLIC.is_match(&format!("{}{}", record.host, record.path))
}

/// Whether a value has the words of a search. They ask for no file: the
/// results quote what articles say about it.
pub(super) fn is_a_search(name: &str, value: &str) -> bool {
    let words = ["q", "s", "search", "query", "keyword", "term", "title"];
    words.contains(&name.to_ascii_lowercase().as_str())
        && !value.contains("..")
        && !value.contains(|it: char| it.is_ascii_punctuation() && !"/._-".contains(it))
}

/// The value of the request that asked for something, as the end of a detail.
pub(super) fn brought_by(name: &str) -> String {
    match name {
        "" => " The body of the request brought it.".to_string(),
        name => format!(
            " The value `{}` of the request brought it.",
            truncate_evidence(name, 60)
        ),
    }
}

/// What of a request has `sign` in it, as the end of a finding's detail.
fn brought(record: &TransactionRecord, sign: &Regex) -> Option<String> {
    static IN_AN_ADDRESS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\.\.[/\\]|\{\{|\$\{|[;|&`(]\s*id\b").expect("valid"));
    let address = percent_decode(record.path.split('?').next().unwrap_or(""));
    if IN_AN_ADDRESS.is_match(&address) && sign.is_match(&address) {
        return Some(" The address of the request brought it.".to_string());
    }
    let mut sent = values(&record.path, &record.request).into_iter();
    let (name, _) = sent.find(|(name, value)| {
        let value = percent_decode(value);
        sign.is_match(&value) && !is_a_search(name, &value)
    })?;
    Some(brought_by(&name))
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

/// A file of the system in an answer, or what a command printed. A page about
/// Linux has the same lines, so in a page the request must have asked for them.
fn given(record: &TransactionRecord, body: &str, near: &[(&str, usize)]) -> Option<ScannerFinding> {
    let json = body.trim_start().starts_with(['{', '[', '"']);
    let rows = near.iter().flat_map(|(text, at)| {
        let rows = GIVEN.iter().filter(move |row| row.1.contains(text));
        rows.map(move |row| (row, *at))
    });
    rows.into_iter().find_map(|(row, at)| {
        let (title, _, looks, asks, alone, means) = row;
        let string = json.then(|| string_at(body, at)).flatten();
        let text = string.map_or(Cow::Borrowed(body), Cow::Owned);
        let shown = looks.captures(&text)?.get(1)?;
        let asked = brought(record, asks);
        let above = &text[..shown.start()];
        let begins = *alone
            && above.len() < 8 * 1024
            && above.lines().all(|line| {
                line.trim_matches(['\u{feff}', ' ', '\t', '\r']).is_empty()
                    || line.starts_with('#')
                    || line.matches(':').count() == 6
            });
        if (asked.is_none() && !begins)
            || request_names(record, shown.as_str(), &mut MOST_SEARCHED.clone())
        {
            return None;
        }
        let mut finding = make_finding(
            record,
            Severity::High,
            "info",
            *title,
            format!("{means}{}", asked.unwrap_or_default()),
            truncate_evidence(shown.as_str(), 120),
        );
        let line = body[..at].matches('\n').count();
        let headers = record.response.as_ref().map_or(0, |it| it.headers.len());
        finding.location = Some(location_for_line(record, "response", headers + 3 + line));
        Some(finding)
    })
}

/// Server-side code that reached the client as text: a page whose PHP, JSP,
/// ASP or ColdFusion tags were sent instead of run, or a backup copy of a
/// script served as a file. Each pattern is a tag or a call only the server's
/// language has, so a page that runs the code never shows it, a page that
/// shows code to its readers escapes it (`&lt;?php`), and a client-side
/// template's `<% %>` calls none of them.
static SOURCE_CODE: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    [
        ("PHP", r"(?i)<\?php[\s(]|<\?=\s*\$[a-z_]"),
        (
            "JSP",
            r"<%@\s*(?:page|taglib|include)\b|<jsp:(?:include|forward|useBean|setProperty|getProperty|param)\b|<%[^%]{0,300}?\b(?:request\.getParameter|session\.getAttribute|out\.print(?:ln)?)\s*\(",
        ),
        (
            "ASP",
            r"<%@\s*(?:Page|Control|Master|Import|Register|Assembly|WebService|Application)\b|<%@\s*(?i:language)\s*=|<%[^%]{0,300}?\b(?:Response\.Write|Server\.(?:CreateObject|MapPath)|Request\.(?:Form|QueryString))\b",
        ),
        (
            "ColdFusion",
            r"(?i)<cf(?:query|set|output|include|script|param|component|function|mail|location)\b",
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

pub(super) fn check(record: &TransactionRecord, findings: &mut Vec<ScannerFinding>) {
    let Some(response) = &record.response else {
        return;
    };
    if javascript_or_css_response(record, response) {
        return;
    }
    // That of /proc/self/environ has a NUL behind each variable.
    let binary = is_binary_body(response)
        .then(|| String::from_utf8_lossy(&served::head(response)).into_owned());
    let body = binary.as_ref().unwrap_or(&response.body_preview);
    let (needles, texts) = &*NEAR;
    // A list of a thousand accounts says no more with its last.
    let mut near: Vec<(&str, usize)> = Vec::new();
    for m in needles.find_iter(body) {
        let text = texts[m.pattern().as_usize()];
        if near.iter().filter(|(it, _)| *it == text).count() < 5 {
            near.push((text, m.start()));
        }
    }
    if let Some(finding) = given(record, body, &near) {
        if !findings.iter().any(|it| it.title == finding.title) {
            findings.push(finding);
        }
        return;
    }
    if binary.is_some() {
        return;
    }
    let essence = response_mime_essence(response);
    // Data quotes code as data: a snippet in a JSON field is content.
    if essence == "application/json" || essence.ends_with("+json") {
        return;
    }
    // Documentation quotes code too: a plugin's README or changelog shows how
    // to call it. Rescanning a real session, every PHP source finding that was
    // not a script's own text came from one.
    let file = record
        .path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    // A name that begins as a document's is one with a document's extension
    // or with none: `upgrade.php.bak` is the backup of a script.
    let document = matches!(
        file.rsplit_once('.').map(|(_, extension)| extension),
        None | Some("txt" | "html" | "htm")
    );
    if essence.contains("markdown")
        || [".md", ".markdown", ".rst"]
            .iter()
            .any(|ext| file.ends_with(ext))
        || (document
            && ["readme", "changelog", "changes", "upgrade", "license"]
                .iter()
                .any(|name| file.starts_with(name)))
    {
        return;
    }
    if body.is_empty() {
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
                title: String,
                detail: &str,
                start: usize,
                len: usize| {
        let mut evidence = evidence_window(body, start, len, 0, 100);
        if is_comment_finding(&title) {
            if let Some(end) = evidence.find("-->") {
                evidence = &evidence[..end + 3];
            }
        }
        let mut finding = make_finding(
            record,
            severity,
            "info",
            title,
            detail,
            truncate_evidence(evidence, 120),
        );
        let line = response.headers.len()
            + 3
            + body[..start].bytes().filter(|byte| *byte == b'\n').count();
        finding.location = Some(location_for_line(record, "response", line));
        findings.push(finding);
    };
    static SOURCE_CODE_PREFILTER: LazyLock<AhoCorasick> = LazyLock::new(|| {
        aho_corasick::AhoCorasickBuilder::new()
            .ascii_case_insensitive(true)
            .build(["<?", "<%", "<jsp:", "<cf"])
            .expect("valid source-code prefilter")
    });
    // What is not the server's own code. An editor in a page, such as a
    // CMS's theme editor, holds the code it edits in a textarea; inline
    // scripts and SSR JSON payloads carry code-like strings as client data.
    // And a page that shows a request what it sent, as a search for
    // `<?php echo 1;?>` does, shows the client's code: the request's target
    // and body are looked at as sent and as a server decodes them.
    let mut ignored_spans: Option<Vec<std::ops::Range<usize>>> = None;
    let mut sent: Option<String> = None;
    let mut left = MOST_SEARCHED;
    let mut is_the_servers = |start: usize, code: &str| {
        let spans =
            ignored_spans.get_or_insert_with(|| element_spans(body, &["textarea", "script"]));
        let next = spans.partition_point(|span| span.end <= start);
        if spans.get(next).is_some_and(|span| span.start <= start) {
            return false;
        }
        let sent = sent.get_or_insert_with(|| {
            let mut sent = format!(
                "{}\n{}",
                record.path,
                String::from_utf8_lossy(&record.request.body_bytes())
            );
            let decoded = percent_decode(&sent.replace('+', " "));
            sent.push('\n');
            sent.push_str(&decoded);
            sent
        });
        left = left.saturating_sub(sent.len());
        left > 0 && !sent.contains(code)
    };
    // Every SOURCE_CODE pattern starts with one of the prefilter's literals
    // and every SERVER_SIDE_INCLUDE with `<!--`: a body without them skips
    // the regexes.
    if SOURCE_CODE_PREFILTER.is_match(body) {
        for (language, pattern) in SOURCE_CODE.iter() {
            let Some(m) = pattern
                .find_iter(body)
                .find(|m| is_the_servers(m.start(), m.as_str()))
            else {
                continue;
            };
            push(
                findings,
                Severity::Medium,
                format!("{language} source code in response"),
                "Server-side code was sent to the client instead of being run. It can show the application's logic, file paths, queries and credentials.",
                m.start(),
                m.len(),
            );
        }
    }
    if body.contains("<!--") {
        if let Some(m) = SERVER_SIDE_INCLUDE
            .find_iter(body)
            .find(|m| is_the_servers(m.start(), m.as_str()))
        {
            push(
                findings,
                Severity::Low,
                "Server-side include directive in response".to_string(),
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
            "Server-side code in HTML comment".to_string(),
            "An HTML comment holds server-side code. Comments reach every visitor, and the code can show the application's logic, parameters and queries.",
            start,
            len,
        );
    }
    if let Some((start, len)) = sql {
        push(
            findings,
            Severity::Low,
            "SQL query in HTML comment".to_string(),
            "An HTML comment holds a SQL query. It shows table and column names an injection would need.",
            start,
            len,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MessageRecord;
    use crate::scanner::{scan_transaction, ScannerConfig};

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
}
