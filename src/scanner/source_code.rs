//! Code of the server that a client gets: a page whose tags were sent instead of
//! run, a copy of a script served as a file, and what a comment has of either.

use std::sync::LazyLock;

use aho_corasick::AhoCorasick;
use regex::Regex;

use super::{
    element_spans, evidence_window, is_binary_body, is_comment_finding, javascript_or_css_response,
    location_for_line, make_finding, percent_decode, previous_char_boundary,
    response_can_contain_html_comments, response_mime_essence, truncate_evidence, ScannerFinding,
    Severity, MOST_SEARCHED,
};
use crate::model::TransactionRecord;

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
    if is_binary_body(response) || javascript_or_css_response(record, response) {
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
    let body = &response.body_preview;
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
