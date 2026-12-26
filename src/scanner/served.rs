//! What a server gives out that it should keep: files of a repository, the
//! sources of the app, a database or a bucket that is open, an answer for one
//! person out of a cache that all share, and a host whose service is gone.

use std::sync::LazyLock;

use base64::{engine::general_purpose::STANDARD, Engine};
use regex::Regex;
use serde_json::Value;

use super::{
    answer_as_json, is_binary_body, is_html_page_response, json_key_has_email_context,
    make_finding, next_char_boundary, request_has_auth_cookie, response_sets_auth_cookie,
    should_ignore_structured_email, truncate_evidence, AnswerAsJson, ScannerFinding, Severity,
};
use crate::{
    model::{MessageRecord, TransactionRecord},
    scope::host_without_port,
};

pub(super) const REPOSITORY: &str = "Git repository exposed";
pub(super) const SHARED_CACHE: &str = "Answer for one person from a shared cache";
pub(super) const COUNTED: &str = "Personal data behind a number that can be counted up";
/// An answer about one person, and an error, are small.
const MAX_JSON_BYTES: usize = 128 * 1024;

/// A file that a deployment leaves behind: the end of its address, how it
/// begins, and what it gives.
static FILES: &[(&str, &[&[u8]], Severity, &str, &str)] = &[
    (
        "/.git/head",
        &[b"ref: refs/"],
        Severity::High,
        REPOSITORY,
        "The repository of the site is served with it. Its objects give the source code and the history, with what was ever committed.",
    ),
    (
        "/.git/index",
        &[b"DIRC"],
        Severity::High,
        REPOSITORY,
        "The repository of the site is served with it. This file names each file, and the objects give their content.",
    ),
    (
        "/.svn/wc.db",
        &[b"SQLite format 3"],
        Severity::High,
        "Subversion repository exposed",
        "The working copy of the site is served with it. This file names each file, and `.svn/pristine` gives their content.",
    ),
    (
        "/.hg/requires",
        &[b"dotencode", b"revlogv1", b"fncache", b"generaldelta"],
        Severity::High,
        "Mercurial repository exposed",
        "The repository of the site is served with it, with the source code and the history.",
    ),
    (
        "/.ds_store",
        &[b"\0\0\0\x01Bud1"],
        Severity::Low,
        ".DS_Store file exposed",
        "macOS lists the files of a folder in this file, those that no page names too.",
    ),
    (
        "/web.config",
        &[b"<?xml", b"<configuration", b"\xef\xbb\xbf<"],
        Severity::High,
        "web.config file exposed",
        "This file has the settings of an IIS site, often with connection strings and the key that signs its sign-in cookies.",
    ),
];

/// The page of a hosting service for a host that nobody has there: what it
/// says, and the hosts of the service itself.
static GONE: &[(&str, &str, &str)] = &[
    (
        "There isn't a GitHub Pages site here.",
        "GitHub Pages",
        "github.io",
    ),
    (
        "herokucdn.com/error-pages/no-such-app.html",
        "Heroku",
        "herokuapp.com",
    ),
    (
        "The gods are wise, but do not know of the site which you seek",
        "Pantheon",
        "pantheonsite.io",
    ),
    (
        "No settings were found for this company:",
        "Help Scout",
        "helpscoutdocs.com",
    ),
    (
        "Do you want to register <em>",
        "WordPress.com",
        "wordpress.com",
    ),
];

/// As much of a body as says what it is.
fn beginning(body: &str) -> &str {
    &body[..next_char_boundary(body, body.len().min(1024))]
}

/// How a body begins, also of one that is kept as Base64.
fn begins_with(response: &MessageRecord, start: &[u8]) -> bool {
    let body = &response.body_preview;
    if !is_binary_body(response) {
        return body.as_bytes().starts_with(start);
    }
    let head = body.get(..24).unwrap_or("");
    STANDARD
        .decode(head)
        .is_ok_and(|head| head.starts_with(start))
}

pub(super) fn check(record: &TransactionRecord, findings: &mut Vec<ScannerFinding>) {
    let Some(response) = &record.response else {
        return;
    };
    let status = record.status.unwrap_or(0);
    let path = record.path.split(['?', '#']).next().unwrap_or("");
    let lower = path.to_ascii_lowercase();
    if status == 200 {
        let file = FILES.iter().find(|(end, starts, ..)| {
            lower.ends_with(end) && starts.iter().any(|start| begins_with(response, start))
        });
        if let Some((_, _, severity, title, detail)) = file {
            let severity = severity.clone();
            findings.push(make_finding(
                record, severity, "info", *title, *detail, path,
            ));
        } else if is_a_backup(&lower) && !is_html_page_response(response) {
            findings.extend(backup(record, path, findings));
        }
    }
    if is_binary_body(response) {
        return;
    }
    if status == 200 {
        findings.extend(source_map(record, response));
        findings.extend(open_database(record, response, path));
    }
    findings.extend(suggested_fields(record, response));
    findings.extend(open_bucket(record, response));
    findings.extend(gone(record, response));
}

/// The copy that an editor or a person left beside a script or its settings,
/// which the server gives out as text.
fn is_a_backup(path: &str) -> bool {
    let copy = [".bak", ".old", ".orig", ".save", ".swp", ".copy", "~", ".1"];
    let name = path.rsplit('/').next().unwrap_or("");
    let name = copy.iter().find_map(|end| name.strip_suffix(end));
    name.and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, extension)| {
            matches!(
                extension,
                "php"
                    | "jsp"
                    | "asp"
                    | "aspx"
                    | "py"
                    | "rb"
                    | "pl"
                    | "cgi"
                    | "config"
                    | "conf"
                    | "yml"
                    | "yaml"
                    | "ini"
                    | "env"
                    | "properties"
                    | "sql"
            )
        })
}

fn backup(
    record: &TransactionRecord,
    path: &str,
    found: &[ScannerFinding],
) -> Option<ScannerFinding> {
    // The rule for source code says more of it.
    if found
        .iter()
        .any(|it| it.title.ends_with("source code in response"))
    {
        return None;
    }
    Some(make_finding(
        record,
        Severity::Medium,
        "info",
        "Backup copy of a file exposed",
        "A copy of a script or of its settings is served as text. It can have the source code, and passwords.",
        path,
    ))
}

/// A source map that holds the sources, and not only of libraries.
fn source_map(record: &TransactionRecord, response: &MessageRecord) -> Option<ScannerFinding> {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""((?:[^"\\]|\\.)*)"\s*([,\]])"#).expect("valid"));
    let body = &response.body_preview;
    if !beginning(body).contains("\"version\"") || !body.contains("\"sourcesContent\"") {
        return None;
    }
    let (_, names) = body.split_once("\"sources\"")?;
    let names = names
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('[')?;
    let (mut own, mut first) = (0, None);
    for name in NAME.captures_iter(names) {
        let source = name.get(1)?.as_str();
        if ![
            "node_modules",
            "webpack/",
            "(webpack)",
            "\\u0000",
            "external ",
        ]
        .iter()
        .any(|library| source.contains(library))
            // Styles hold no code worth a look.
            && ![".css", ".scss", ".sass", ".less"]
                .iter()
                .any(|end| source.ends_with(end))
        {
            own += 1;
            first.get_or_insert(source);
        }
        if &name[2] == "]" {
            break;
        }
    }
    let files = if own == 1 { "file" } else { "files" };
    Some(make_finding(
        record,
        Severity::Low,
        "info",
        "Source map with the original source",
        format!(
            "This source map has the code of {own} {files} of the app as it was written, with \
             its comments and the endpoints it knows."
        ),
        truncate_evidence(first?, 120),
    ))
}

/// GraphQL that corrects the name of a field, and so names it.
fn suggested_fields(
    record: &TransactionRecord,
    response: &MessageRecord,
) -> Option<ScannerFinding> {
    static SUGGESTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:Cannot query field|Unknown argument|Unknown type|is not defined by type)[^{}]{1,300}Did you mean [^{}]{1,300}\?"#)
            .expect("valid")
    });
    let body = &response.body_preview;
    if body.len() > MAX_JSON_BYTES
        || !body.contains("Did you mean ")
        || !body.contains("\"errors\"")
    {
        return None;
    }
    let shown = SUGGESTION.find(body)?;
    Some(make_finding(
        record,
        Severity::Info,
        "info",
        "GraphQL suggests the names of fields",
        "The server names the fields that are near a wrong one, so its schema can be guessed also where introspection is off.",
        truncate_evidence(shown.as_str(), 200),
    ))
}

/// A Firebase database that answered without a sign-in.
fn open_database(
    record: &TransactionRecord,
    response: &MessageRecord,
    path: &str,
) -> Option<ScannerFinding> {
    let host = host_without_port(&record.host).to_ascii_lowercase();
    if !(host.ends_with(".firebaseio.com") || host.ends_with(".firebasedatabase.app"))
        || !path.ends_with(".json")
        || record.request.header_value("authorization").is_some()
        || ["auth=", "access_token="]
            .iter()
            .any(|key| record.path.contains(key))
        || !response.body_preview.trim_start().starts_with(['{', '['])
    {
        return None;
    }
    let written = !matches!(record.method.as_str(), "GET" | "HEAD" | "OPTIONS");
    let (severity, title, detail) = if written {
        (
            Severity::High,
            "Firebase database lets anyone write",
            "The database took a change from a request without a sign-in.",
        )
    } else {
        (
            Severity::Medium,
            "Firebase database lets anyone read",
            "The database gave this to a request without a sign-in. Its rules may leave more open: `/.json` asks for all of it.",
        )
    };
    Some(make_finding(record, severity, "info", title, detail, path))
}

pub(super) const OPEN_BUCKET: &str = "Storage bucket lets anyone write";

/// The access list of a bucket that everybody may write to, or change.
fn open_bucket(record: &TransactionRecord, response: &MessageRecord) -> Option<ScannerFinding> {
    static GRANT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"global/A(?:ll|uthenticated)Users</URI>\s*</Grantee>\s*<Permission>(?:WRITE|WRITE_ACP|FULL_CONTROL)</Permission>")
            .expect("valid")
    });
    let body = &response.body_preview;
    if !beginning(body).contains("<AccessControlPolicy") {
        return None;
    }
    Some(make_finding(
        record,
        Severity::High,
        "info",
        OPEN_BUCKET,
        "The access list of this bucket lets everybody write files to it or change the list.",
        GRANT.find(body)?.as_str(),
    ))
}

/// A host that leads to a service where nobody has it any more. Whoever takes
/// it there serves this host.
fn gone(record: &TransactionRecord, response: &MessageRecord) -> Option<ScannerFinding> {
    if record.status != Some(404) || record.is_sent_by_sniper() {
        return None;
    }
    let body = &response.body_preview;
    let head = &body[..next_char_boundary(body, body.len().min(32 * 1024))];
    let host = host_without_port(&record.host).to_ascii_lowercase();
    let bucket = "<Code>NoSuchBucket</Code>";
    let (evidence, service) =
        if head.contains(bucket) && response.header_value("x-amz-request-id").is_some() {
            (bucket, "Amazon S3")
        } else {
            let (shown, service, _) = GONE
                .iter()
                .find(|(shown, _, own)| head.contains(shown) && !host.ends_with(own))?;
            (*shown, *service)
        };
    Some(make_finding(
        record,
        Severity::Medium,
        "info",
        "Host leads to a service where nobody has it",
        format!(
            "{service} answers that it does not know this host. Whoever sets it up there may \
             serve pages and scripts under this name, and get the cookies of its site."
        ),
        evidence,
    ))
}

/// The header by which a cache that people share says that it had the answer.
fn from_a_shared_cache(response: &MessageRecord) -> Option<String> {
    let hit = |name: &str, value: &str| match name {
        "x-cache" | "cf-cache-status" | "x-proxy-cache" | "x-cache-status" | "x-varnish-cache"
        | "x-drupal-cache" | "x-nginx-cache" | "x-litespeed-cache" | "x-vercel-cache" => {
            let value = value.to_ascii_lowercase();
            value
                .split(|it: char| !it.is_ascii_alphabetic())
                .any(|it| it == "hit")
        }
        "age" => value.trim().parse::<u64>().is_ok_and(|seconds| seconds > 0),
        _ => false,
    };
    let headers = response.headers.iter();
    let name = headers.map(|it| (it.name.to_ascii_lowercase(), it));
    let (_, header) = name.into_iter().find(|(name, it)| hit(name, &it.value))?;
    Some(format!(
        "{}: {}",
        header.name,
        truncate_evidence(&header.value, 80)
    ))
}

/// Whether an answer can have what `personal` looks for: most have no address
/// and none of its names, and then need not be read. An escape can hide either.
fn may_be_personal(body: &str) -> bool {
    static SIGNS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)@|\\u|mobile|phone|birth|d[^a-z0-9]?o[^a-z0-9]?b").expect("valid")
    });
    SIGNS.is_match(body)
}

/// What an answer in JSON says of a person, beyond a name.
fn personal(json: &Value) -> Option<&'static str> {
    let mut rest = vec![(None, json)];
    while let Some((key, value)) = rest.pop() {
        match value {
            Value::String(text) => {
                let key: &str = key.unwrap_or("");
                let name: String = key.chars().filter(char::is_ascii_alphanumeric).collect();
                let name = name.to_ascii_lowercase();
                let digits = text.bytes().filter(u8::is_ascii_digit).count();
                let masked = text.contains('*');
                match name.as_str() {
                    _ if masked => {}
                    _ if text.contains('@')
                        && json_key_has_email_context(key)
                        && !should_ignore_structured_email(text) =>
                    {
                        return Some("an email address")
                    }
                    "mobile" | "mobilenumber" | "mobileno" | "mobilephone" | "cellphone"
                    | "phonenumber" | "userphone" | "phoneno"
                        if digits >= 9 =>
                    {
                        return Some("a phone number")
                    }
                    "birthday" | "birthdate" | "dateofbirth" | "birth" | "dob" if digits >= 6 => {
                        return Some("a date of birth")
                    }
                    _ => {}
                }
            }
            Value::Array(items) => rest.extend(items.iter().map(|item| (key, item))),
            Value::Object(fields) => {
                rest.extend(fields.iter().map(|(name, it)| (Some(name.as_str()), it)));
            }
            _ => {}
        }
    }
    None
}

/// The number in the path of an endpoint, as `42` in `/users/42/orders`.
fn number_in(path: &str) -> Option<&str> {
    path.split('/').find(|part| {
        (1..=10).contains(&part.len())
            && part.bytes().all(|byte| byte.is_ascii_digit())
            // A day, as an archive has it: 20261224.
            && !(part.len() == 8 && (part.starts_with("19") || part.starts_with("20")))
    })
}

/// An answer about one person, where another could get it: a cache kept it, or
/// its address has a number that can be counted up.
pub(super) fn check_who_gets_it(
    record: &TransactionRecord,
    json: &AnswerAsJson,
    findings: &mut Vec<ScannerFinding>,
) {
    let Some(response) = &record.response else {
        return;
    };
    let signed_in =
        request_has_auth_cookie(record) || record.request.header_value("authorization").is_some();
    if !signed_in || record.status != Some(200) || !record.method.eq_ignore_ascii_case("GET") {
        return;
    }
    let cached = from_a_shared_cache(response);
    let path = record.path.split(['?', '#']).next().unwrap_or("");
    let number = number_in(path);
    let sets_session = cached.is_some() && response_sets_auth_cookie(response, record.started_at);
    let body = response.body_preview.trim_start();
    let has = if (cached.is_none() && number.is_none())
        || body.len() > MAX_JSON_BYTES
        || !body.starts_with(['{', '['])
        || is_binary_body(response)
        || !may_be_personal(body)
    {
        None
    } else {
        answer_as_json(json, body).and_then(personal)
    };
    if let Some((evidence, has)) = cached.zip(if sets_session {
        Some("the cookie of a session")
    } else {
        has
    }) {
        findings.push(make_finding(
            record,
            Severity::Medium,
            "auth",
            SHARED_CACHE,
            format!(
                "The answer has {has}, and a cache that people share says that it had it. Ask for \
                 the same address without the sign-in: if this comes again, anyone gets it."
            ),
            evidence,
        ));
    }
    if let Some((number, has)) = number.zip(has) {
        findings.push(make_finding(
            record,
            Severity::Info,
            "auth",
            COUNTED,
            format!(
                "The answer has {has}, and its address has the number {number}. Check access shows \
                 whether another sign-in gets it as well."
            ),
            truncate_evidence(path, 120),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{scan_transaction, ScannerConfig};
    use serde_json::json;

    struct Asked<'a> {
        method: &'a str,
        host: &'a str,
        path: &'a str,
        status: u16,
        request: &'a [(&'a str, &'a str)],
        response: &'a [(&'a str, &'a str)],
        body: &'a [u8],
    }

    const ASKED: Asked = Asked {
        method: "GET",
        host: "shop.example.com",
        path: "/",
        status: 200,
        request: &[],
        response: &[],
        body: b"",
    };

    fn listed(asked: Asked) -> Vec<(String, Severity)> {
        let headers = |list: &[(&str, &str)]| {
            let mut headers = axum::http::HeaderMap::new();
            for (name, value) in list {
                let name: axum::http::HeaderName = name.parse().unwrap();
                headers.append(name, value.parse().unwrap());
            }
            headers
        };
        let message =
            |list, body| MessageRecord::from_headers_and_body(&headers(list), body, 1024 * 1024);
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            asked.method.into(),
            "https".into(),
            asked.host.into(),
            asked.path.into(),
            Some(asked.status),
            1,
            message(asked.request, b""),
            Some(message(asked.response, asked.body)),
            vec![],
            None,
            None,
        );
        let mut config = ScannerConfig::default();
        for (rule, on) in &mut config.rules {
            *on = matches!(rule.as_str(), "info" | "auth");
        }
        let found = scan_transaction(&record, &config).into_iter();
        found.map(|it| (it.title, it.severity)).collect()
    }

    fn check(asked: Asked, expected: Option<(&str, Severity)>) {
        let why = format!("{} {}{}", asked.status, asked.host, asked.path);
        let body = String::from_utf8_lossy(&asked.body[..asked.body.len().min(120)]).into_owned();
        let expected: Vec<_> = expected
            .map(|(title, it)| (title.to_string(), it))
            .into_iter()
            .collect();
        assert_eq!(listed(asked), expected, "{why} {body}");
    }

    #[test]
    fn a_file_that_was_left_behind_is_told_by_its_name_and_its_beginning() {
        const PAGE: &[(&str, &str)] = &[("content-type", "text/html")];
        const FILE: &[(&str, &str)] = &[("content-type", "application/octet-stream")];
        const TEXT: &[(&str, &str)] = &[("content-type", "text/plain")];
        let index = b"DIRC\0\0\0\x02\0\0\0\x05a file of the index follows";
        let store = b"\0\0\0\x01Bud1\0\0\x10\0\0\0\x08\0a list of names";
        let config = b"<?xml version=\"1.0\"?><configuration/>";
        let backup = Some(("Backup copy of a file exposed", Severity::Medium));
        for (path, status, response, body, expected) in [
            (
                "/.git/HEAD",
                200,
                TEXT,
                &b"ref: refs/heads/main\n"[..],
                Some((REPOSITORY, Severity::High)),
            ),
            (
                "/app/.git/index",
                200,
                FILE,
                index,
                Some((REPOSITORY, Severity::High)),
            ),
            (
                "/.DS_Store",
                200,
                FILE,
                store,
                Some((".DS_Store file exposed", Severity::Low)),
            ),
            (
                "/.svn/wc.db",
                200,
                FILE,
                b"SQLite format 3\0\x10\0\x01\x01\0",
                Some(("Subversion repository exposed", Severity::High)),
            ),
            (
                "/web.config",
                200,
                TEXT,
                config,
                Some(("web.config file exposed", Severity::High)),
            ),
            ("/settings.php.bak", 200, TEXT, b"$db = 1;", backup.clone()),
            (
                "/app/database.yml~",
                200,
                TEXT,
                b"production:\n  host: db",
                backup,
            ),
            // The page that a server gives for any address, a refusal, and
            // names that are only near.
            ("/.git/HEAD", 200, PAGE, b"<html>Home</html>", None),
            (
                "/.git/index",
                200,
                FILE,
                b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR",
                None,
            ),
            ("/.git/HEAD", 403, TEXT, b"ref: refs/heads/main\n", None),
            ("/web.config", 200, PAGE, b"<html>Home</html>", None),
            ("/settings.php.bak", 200, PAGE, b"<html>Home</html>", None),
            ("/settings.php.bak", 404, TEXT, b"not found", None),
            ("/releases/app-2.1", 200, TEXT, b"notes", None),
            ("/images/photo.png.old", 200, TEXT, b"photo", None),
            ("/docs/git/HEAD", 200, TEXT, b"ref: refs/heads/main\n", None),
        ] {
            check(
                Asked {
                    path,
                    status,
                    response,
                    body,
                    ..ASKED
                },
                expected,
            );
        }
        // As source code it is one finding, not two.
        let found = listed(Asked {
            path: "/index.php.bak",
            response: TEXT,
            body: b"<?php\n$db = new PDO($dsn, $user, $pass);\necho $db->query('select 1');\n?>",
            ..ASKED
        });
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].0.contains("source code"), "{found:?}");
    }

    #[test]
    fn a_source_map_counts_when_it_has_the_code_of_the_app() {
        let map = |sources: Value, content: Option<Value>| {
            let mut map = json!({ "version": 3, "sources": sources, "mappings": "AAAA" });
            if let Some(content) = content {
                map["sourcesContent"] = content;
            }
            map.to_string()
        };
        let own = json!([
            "webpack://app/node_modules/a/index.js",
            "webpack://app/src/pay.ts"
        ]);
        let styles = json!(["src/site.scss"]);
        let library = json!([
            "webpack://app/node_modules/a/index.js",
            "webpack://app/webpack/runtime"
        ]);
        let code = json!(["a", "b"]);
        let found = Some(("Source map with the original source", Severity::Low));
        for (path, body, expected) in [
            (
                "/app.js.map",
                map(own.clone(), Some(code.clone())),
                found.clone(),
            ),
            (
                "/_next/app.js.map",
                map(own.clone(), Some(code.clone())).replace(",", ", "),
                found,
            ),
            ("/app.js.map", map(library, Some(code.clone())), None),
            ("/site.css.map", map(styles, Some(json!(["a"]))), None),
            ("/app.js.map", map(own, None), None),
            (
                "/api/feeds",
                json!({ "sources": ["a", "b"], "items": code }).to_string(),
                None,
            ),
        ] {
            let response = &[("content-type", "application/json")];
            check(
                Asked {
                    path,
                    response,
                    body: body.as_bytes(),
                    ..ASKED
                },
                expected,
            );
        }
    }

    #[test]
    fn graphql_that_corrects_a_name_is_found() {
        let answer = |message: &str| json!({ "errors": [{ "message": message }] }).to_string();
        let found = Some(("GraphQL suggests the names of fields", Severity::Info));
        for (body, expected) in [
            (
                answer("Cannot query field \"usr\" on type \"Query\". Did you mean \"user\"?"),
                found.clone(),
            ),
            (
                answer("Unknown argument \"i\" on field \"Query.user\". Did you mean \"id\"?"),
                found,
            ),
            (
                answer("Cannot query field \"usr\" on type \"Query\"."),
                None,
            ),
            (
                json!({ "results": [], "hint": "Did you mean \"shoes\"?" }).to_string(),
                None,
            ),
            (answer("Unknown city. Did you mean Paris"), None),
        ] {
            let response = &[("content-type", "application/json")];
            for status in [200, 400] {
                let asked = Asked {
                    path: "/graphql",
                    status,
                    response,
                    body: body.as_bytes(),
                    ..ASKED
                };
                check(asked, expected.clone());
            }
        }
    }

    #[test]
    fn storage_that_anyone_reads_or_writes_is_found() {
        let grant = |who: &str, may: &str| {
            format!(
                "<AccessControlPolicy><Grant><Grantee><URI>http://acs.example.com/groups/global/{who}</URI></Grantee><Permission>{may}</Permission></Grant></AccessControlPolicy>"
            )
        };
        let db = "app.firebaseio.com";
        let read = Some(("Firebase database lets anyone read", Severity::Medium));
        let write = Some(("Firebase database lets anyone write", Severity::High));
        let bucket = Some(("Storage bucket lets anyone write", Severity::High));
        let signed: &[(&str, &str)] = &[("authorization", "Bearer x")];
        for (method, host, path, status, request, body, expected) in [
            (
                "GET",
                db,
                "/.json",
                200,
                &[][..],
                "{\"users\":{}}".to_string(),
                read,
            ),
            ("PUT", db, "/a.json", 200, &[], "{\"a\":1}".into(), write),
            (
                "GET",
                "files.example.com",
                "/?acl",
                200,
                &[],
                grant("AllUsers", "FULL_CONTROL"),
                bucket,
            ),
            // Closed, empty, asked for with a sign-in, and data of another host.
            (
                "GET",
                db,
                "/.json",
                401,
                &[],
                "{\"error\":\"Permission denied\"}".into(),
                None,
            ),
            ("GET", db, "/.json", 200, &[], "null".into(), None),
            ("GET", db, "/a.json", 200, signed, "{\"a\":1}".into(), None),
            (
                "GET",
                db,
                "/a.json?auth=x",
                200,
                &[],
                "{\"a\":1}".into(),
                None,
            ),
            (
                "GET",
                "shop.example.com",
                "/a.json",
                200,
                &[],
                "{\"a\":1}".into(),
                None,
            ),
            (
                "GET",
                "files.example.com",
                "/?acl",
                200,
                &[],
                grant("AllUsers", "READ"),
                None,
            ),
            (
                "GET",
                "files.example.com",
                "/?acl",
                200,
                &[],
                grant("LogDelivery", "WRITE"),
                None,
            ),
        ] {
            let response = &[(
                "content-type",
                if body.starts_with('<') {
                    "application/xml"
                } else {
                    "application/json"
                },
            )];
            let body = body.as_bytes();
            check(
                Asked {
                    method,
                    host,
                    path,
                    status,
                    request,
                    response,
                    body,
                },
                expected,
            );
        }
    }

    #[test]
    fn a_host_that_a_service_does_not_know_is_found() {
        let s3 = "<Error><Code>NoSuchBucket</Code><BucketName>a</BucketName></Error>";
        let xml: &[(&str, &str)] = &[
            ("content-type", "application/xml"),
            ("x-amz-request-id", "A1"),
        ];
        let other: &[(&str, &str)] = &[("content-type", "application/xml")];
        let page: &[(&str, &str)] = &[("content-type", "text/html")];
        let pages = "<p><strong>There isn't a GitHub Pages site here.</strong></p>";
        let heroku = "<iframe src=\"//www.herokucdn.com/error-pages/no-such-app.html\"></iframe>";
        let found = Some((
            "Host leads to a service where nobody has it",
            Severity::Medium,
        ));
        for (host, status, response, body, expected) in [
            ("files.example.com", 404, xml, s3, found.clone()),
            ("docs.example.com", 404, page, pages, found.clone()),
            ("app.example.com", 404, page, heroku, found),
            // A key that is missing in a bucket that is there, a store that
            // only speaks like S3, the service itself, and a page about it.
            (
                "files.example.com",
                404,
                xml,
                "<Error><Code>NoSuchKey</Code></Error>",
                None,
            ),
            ("files.example.com", 404, other, s3, None),
            ("someone.github.io", 404, page, pages, None),
            ("docs.example.com", 200, page, pages, None),
            (
                "docs.example.com",
                404,
                page,
                "<p>There is no GitHub Pages site for you.</p>",
                None,
            ),
        ] {
            let body = body.as_bytes();
            check(
                Asked {
                    host,
                    status,
                    response,
                    body,
                    ..ASKED
                },
                expected,
            );
        }
    }

    #[test]
    fn an_answer_about_a_person_counts_where_another_could_get_it() {
        const SIGNED: &[(&str, &str)] = &[("cookie", "session=Ab19Cd28Ef37Gh46")];
        const JSON: (&str, &str) = ("content-type", "application/json");
        let hit: &[(&str, &str)] = &[JSON, ("x-cache", "HIT from edge")];
        let aged: &[(&str, &str)] = &[JSON, ("age", "31")];
        let session: &[(&str, &str)] = &[
            ("cf-cache-status", "HIT"),
            (
                "set-cookie",
                "session=Zk29pLm7QwXc81Vb; Path=/; Secure; HttpOnly; SameSite=Lax",
            ),
        ];
        let miss: &[(&str, &str)] = &[JSON, ("x-cache", "MISS from edge"), ("age", "0")];
        let own = json!({ "user": { "email": "alice@corp.test" } }).to_string();
        let phone = json!([{ "mobileNumber": "010-0000-0000" }]).to_string();
        let masked =
            json!({ "email": "a****@corp.test", "phoneNumber": "010-****-0000" }).to_string();
        let shop = json!({ "supportEmail": "help@corp.test", "phone": "02-000-0000" }).to_string();
        let cache = || Some((SHARED_CACHE, Severity::Medium));
        let counted = || Some((COUNTED, Severity::Info));
        for (path, request, response, body, expected) in [
            ("/api/me", SIGNED, hit, own.as_str(), cache()),
            ("/api/me", SIGNED, aged, &phone, cache()),
            ("/", SIGNED, session, "", cache()),
            ("/api/users/42", SIGNED, miss, &own, counted()),
            ("/api/users/42/orders", SIGNED, miss, &phone, counted()),
            // Fresh from the server, nobody signed in, nothing of a person, a
            // number that is a day, and an ID that nobody counts up.
            ("/api/me", SIGNED, miss, &own, None),
            ("/api/me", &[], hit, &own, None),
            ("/api/shops", SIGNED, hit, &shop, None),
            ("/api/users/42", SIGNED, miss, &masked, None),
            ("/api/users/42", &[], miss, &own, None),
            ("/api/log/20261224", SIGNED, miss, &own, None),
            (
                "/api/users/6f1d2c3b-0a4e-4f5b-9c8d-7e6f5a4b3c2d",
                SIGNED,
                miss,
                &own,
                None,
            ),
            (
                "/",
                SIGNED,
                &[
                    ("cf-cache-status", "HIT"),
                    ("set-cookie", "theme=dark; Path=/"),
                ],
                "",
                None,
            ),
        ] {
            let body = body.as_bytes();
            check(
                Asked {
                    path,
                    request,
                    response,
                    body,
                    ..ASKED
                },
                expected,
            );
        }
    }

    // Each such answer was read as JSON once for this rule alone, which took a
    // third of what its capture cost.
    #[test]
    fn an_answer_is_read_as_json_once_and_only_if_it_may_be_personal() {
        for (body, read, found) in [
            (r#"{"items":[{"id":1,"name":"a"}]}"#, 0, false),
            (r#"{"user":{"email":"alice@corp.test"}}"#, 1, true),
            (r#"{"user":{"e\u006dail":"alice\u0040corp.test"}}"#, 1, true),
            (r#"{"Mobile_No":"010-0000-0000"}"#, 1, true),
            (r#"{"cellPhone":"010-0000-0000"}"#, 1, true),
            (r#"{"DATE-OF-BIRTH":"1990-01-01"}"#, 1, true),
            (r#"{"d.o.b":"1990-01-01"}"#, 1, true),
        ] {
            let before = crate::scanner::ANSWERS_READ.get();
            check(
                Asked {
                    path: "/api/users/42",
                    request: &[("cookie", "session=Ab19Cd28Ef37Gh46")],
                    response: &[("content-type", "application/json")],
                    body: body.as_bytes(),
                    ..ASKED
                },
                found.then_some((COUNTED, Severity::Info)),
            );
            let now = crate::scanner::ANSWERS_READ.get();
            assert_eq!(now - before, read, "{body}");
        }
    }
}
