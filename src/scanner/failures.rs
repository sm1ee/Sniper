//! What a server shows of itself when something in it fails: the debug page of
//! a framework, a stack trace, an error of the database or of a template
//! engine. The words alone are no failure. A page about programming quotes
//! them, so a page counts when it is an error page, or when the request sent a
//! sign that breaks a query or a template.

use std::sync::LazyLock;

use aho_corasick::{AhoCorasick, MatchKind};
use regex::Regex;

use super::{
    evidence_window, is_binary_body, is_html_page_response, javascript_or_css_response,
    location_for_line, make_finding, next_char_boundary, previous_char_boundary,
    response_mime_essence, returned_input::values, truncate_evidence, ScannerFinding, Severity,
};
use crate::model::{MessageRecord, TransactionRecord};

pub(super) const DATABASE: &str = "SQL error message in response";
const TEMPLATE: &str = "Template engine error in response";
pub(super) const QUERY: &str = "Query error message in response";

/// A debug page: its name, how much it gives away, the texts that only it has,
/// and what it shows. The first is the evidence.
static DEBUG_PAGES: &[(&str, Severity, &[&str], &str)] = &[
    (
        "Werkzeug console exposed",
        Severity::High,
        &["The debugger caught an exception in your WSGI application", "EVALEX = true"],
        "the source around each frame, and has a console that runs Python for whoever knows its PIN",
    ),
    (
        "Werkzeug debug page in response",
        Severity::Medium,
        &["The debugger caught an exception in your WSGI application"],
        "the source around each frame of the trace",
    ),
    (
        "Django debug page in response",
        Severity::Medium,
        &["<code>DEBUG = True</code>"],
        "its routes, or its settings and the source around each frame of the trace",
    ),
    (
        "Laravel debug page in response",
        Severity::Medium,
        &["window.ignite"],
        "the source around each frame of the trace, the queries and the environment",
    ),
    (
        "Laravel debug page in response",
        Severity::Medium,
        &["Whoops! There was an error.", "Environment &amp; details"],
        "the source around each frame of the trace, and the environment",
    ),
    (
        "Symfony debug page in response",
        Severity::Medium,
        &["<title>Symfony Exception</title>"],
        "the source around each frame of the trace",
    ),
    (
        "Symfony debug page in response",
        Severity::Medium,
        &["Symfony Exception", "sf-dump"],
        "the source around each frame of the trace",
    ),
    (
        "Rails debug page in response",
        Severity::Medium,
        &["<title>Action Controller: Exception caught</title>"],
        "the source around the error, the parameters and the session",
    ),
    (
        "ASP.NET debug page in response",
        Severity::Medium,
        &["<b> Source File: </b>", "<b>Stack Trace:</b>"],
        "the source around the error and the trace",
    ),
];

/// A frame of a stack trace. Two of them make one.
static FRAMES: LazyLock<[(&str, &str, Regex); 6]> = LazyLock::new(|| {
    [
        (
            "Node.js stack trace in response",
            "    at ",
            // Of the server: a browser's frame has a URL.
            r"\bat (?:async )?[^\n(<\\]+\((?:file://)?(?:/|[A-Za-z]:\\{1,2}|node:)[^)\n<]+:\d+:\d+\)",
        ),
        (
            "Node.js stack trace in response",
            "&nbsp;at ",
            r"&nbsp;at (?:async )?[^\n(<\\]+\((?:file://)?(?:/|[A-Za-z]:\\{1,2}|node:)[^)\n<]+:\d+:\d+\)",
        ),
        (
            "Go stack trace in response",
            "goroutine ",
            r"\bgoroutine \d+ \[[a-z ,0-9]{3,40}\]:|(?:/[\w.@-]+)+\.go:\d+ \+0x[0-9a-f]+",
        ),
        (
            "Ruby stack trace in response",
            ".rb:",
            r"[\w./-]+\.rb:\d+:in (?:`|'|&#39;|&#x27;)",
        ),
        (
            "PHP stack trace in response",
            ".php(",
            r"#\d+ (?:/|[A-Za-z]:\\{1,2})[^\n(<]+\.php\(\d+\): ",
        ),
        (
            "PHP stack trace in response",
            ".php\",",
            r#""file":\s*"[^"\n]+\.php",\s*"line":\s*\d+"#,
        ),
    ]
    .map(|(title, near, frame)| (title, near, Regex::new(frame).expect("valid frame")))
});

/// What a database, or a driver for it, says of a query it could not read.
static SQL_ERRORS: &[&str] = &[
    "You have an error in your SQL syntax",
    // The quote after it, as it is, in JSON and in HTML.
    "syntax error at or near \"",
    "syntax error at or near \\",
    "syntax error at or near &",
    "syntax error at end of input",
    "unterminated quoted string at or near",
    "unterminated quoted identifier at or near",
    "quoted string not properly terminated",
    "SQL command not properly ended",
    "ORA-00904: ",
    "ORA-00907: ",
    "ORA-00911: ",
    "ORA-00936: ",
    "ORA-00942: ",
    "Unclosed quotation mark after the character string",
    "Incorrect syntax near ",
    "SQLSTATE[42",
    "SQLSTATE[HY",
    "org.postgresql.util.PSQLException",
    "java.sql.SQLSyntaxErrorException",
    "SQLITE_ERROR",
    "sqlite3.OperationalError",
    "SQLite3::query(): ",
    "SqliteError: ",
    "SQLite Error 1: ",
    "SQL logic error",
    "psycopg2.errors.",
    "Microsoft OLE DB Provider for SQL Server",
    "DB2 SQL Error: SQLCODE=",
];

/// What a template engine says of a template it could not read.
static TEMPLATE_ERRORS: &[(&str, &str)] = &[
    ("jinja2.exceptions.", "Jinja2"),
    ("Twig\\Error\\", "Twig"),
    ("Twig\\\\Error\\\\", "Twig"),
    ("Twig_Error_", "Twig"),
    ("FreeMarker template error", "FreeMarker"),
    ("freemarker.core.", "FreeMarker"),
    ("org.apache.velocity.exception.", "Velocity"),
    ("org.thymeleaf.exceptions.", "Thymeleaf"),
    ("mako.exceptions.", "Mako"),
    ("Liquid syntax error", "Liquid"),
    ("SmartyCompilerException", "Smarty"),
    (
        "org.springframework.expression.spel.",
        "Spring's expression language",
    ),
    ("ognl.OgnlException", "OGNL"),
];

/// What the reader of another language says of a query that it could not read.
static QUERY_ERRORS: &[(&str, &str)] = &[
    ("InvalidSearchFilterException", "an LDAP filter"),
    ("Bad search filter", "an LDAP filter"),
    ("ldap.FILTER_ERROR", "an LDAP filter"),
    ("::xpath(): Invalid expression", "an XPath expression"),
    (
        "DOMXPath::query(): Invalid expression",
        "an XPath expression",
    ),
    ("XPath.XPathException: ", "an XPath expression"),
    ("XPathExpressionException: ", "an XPath expression"),
    ("etree.XPathEvalError: ", "an XPath expression"),
    ("CastError: Cast to ", "a query for MongoDB"),
    ("Cast to ObjectId failed for value ", "a query for MongoDB"),
    ("MongoServerError: ", "a query for MongoDB"),
    ("MongoQueryException: ", "a query for MongoDB"),
    ("pymongo.errors.OperationFailure: ", "a query for MongoDB"),
    ("unknown top level operator: $", "a query for MongoDB"),
    ("Failed to parse query [", "a query for Elasticsearch"),
    ("ast.QuerySyntaxException: ", "a query of Hibernate"),
    (
        "org.hibernate.query.SyntaxException: ",
        "a query of Hibernate",
    ),
    ("Neo.ClientError.Statement.SyntaxError", "a query in Cypher"),
    ("PrismaClientValidationError", "a query of Prisma"),
    ("Invalid `prisma.", "a query of Prisma"),
];

/// What the answer shows of a failure, the most telling first.
pub(super) fn finding(
    record: &TransactionRecord,
    response: &MessageRecord,
) -> Option<ScannerFinding> {
    let body = &response.body_preview;
    // A model that writes about a trace sends it a word at a time.
    if is_binary_body(response)
        || javascript_or_css_response(record, response)
        || response_mime_essence(response) == "text/event-stream"
    {
        return None;
    }
    let status = record.status.unwrap_or(0);
    let (failed, page) = (status >= 400, is_html_page_response(response));
    let odd = odd_input(record);
    let start = &body[..next_char_boundary(body, body.len().min(600))];
    let feed = start.contains("<rss") || start.contains("<feed");
    if (page || feed) && !failed && odd.is_none() {
        return None;
    }
    let shown = |severity: &Severity, title: &str, detail: String, at: usize, len: usize| {
        let evidence = evidence_window(body, at, len, 0, 80);
        let evidence = evidence.lines().next().unwrap_or("");
        let evidence = truncate_evidence(evidence, 160);
        let mut finding = make_finding(record, severity.clone(), "error", title, detail, evidence);
        let line = body[..at].matches('\n').count() + response.headers.len() + 3;
        finding.location = Some(location_for_line(record, "response", line));
        Some(finding)
    };

    if failed && page {
        let debug_page = DEBUG_PAGES
            .iter()
            .find(|(_, _, texts, _)| texts.iter().all(|text| body.contains(text)));
        if let Some((title, severity, texts, shows)) = debug_page {
            let detail =
                format!("The server runs in debug mode, and its error page shows {shows}.");
            return shown(
                severity,
                title,
                detail,
                body.find(texts[0])?,
                texts[0].len(),
            );
        }
    }

    // One pass for all of them, and the regexes only where a frame may be.
    static TEXTS: LazyLock<AhoCorasick> = LazyLock::new(|| {
        let engines = TEMPLATE_ERRORS.iter().map(|(text, _)| *text);
        let queries = QUERY_ERRORS.iter().map(|(text, _)| *text);
        let frames = FRAMES.iter().map(|(_, near, _)| *near);
        AhoCorasick::builder()
            .match_kind(MatchKind::LeftmostFirst)
            .build(
                engines
                    .chain(SQL_ERRORS.iter().copied())
                    .chain(queries)
                    .chain(frames),
            )
            .expect("valid error texts")
    });
    let sql = TEMPLATE_ERRORS.len() + SQL_ERRORS.len();
    let errors = sql + QUERY_ERRORS.len();
    let mut error: Option<aho_corasick::Match> = None;
    let mut near = [false; 6];
    for m in TEXTS.find_iter(body) {
        match m.pattern().as_usize().checked_sub(errors) {
            Some(frame) => near[frame] = true,
            // A template that made a query is told by the engine's error.
            None if error.is_none_or(|it| m.pattern() < it.pattern()) => error = Some(m),
            None => {}
        }
    }
    // Nothing had failed, and nothing sent could have made it.
    let quoted = !failed && odd.is_none() && error.is_some_and(|m| is_quoted(body, &m));
    if let Some(m) = error.filter(|_| !quoted) {
        let sent = odd.map_or(String::new(), |name| {
            format!(" The request sent a sign in {name} that can break one.")
        });
        let which = m.pattern().as_usize();
        let query = which.checked_sub(sql).map(|at| QUERY_ERRORS[at].1);
        let (title, detail) = match TEMPLATE_ERRORS.get(which) {
            None if query.is_some() => (
                QUERY,
                format!(
                    "The server could not read {}, and the answer has its error. Input that \
                     becomes a part of a query can change what it asks for.{sent}",
                    query.unwrap_or_default()
                ),
            ),
            Some((_, engine)) => (
                TEMPLATE,
                format!(
                    "{engine} could not read a template, and the answer has its error. Input that \
                     becomes a part of a template can run code on the server.{sent}"
                ),
            ),
            None => (
                DATABASE,
                format!("A database could not read a query, and the answer has its error.{sent}"),
            ),
        };
        return shown(&Severity::Medium, title, detail, m.start(), m.len());
    }

    FRAMES
        .iter()
        .zip(near)
        .find_map(|((title, _, frame), near)| {
            let mut frames = frame.find_iter(near.then_some(body)?);
            let (first, _) = (frames.next()?, frames.next()?);
            let detail = format!(
            "HTTP {status} shows a stack trace of the server, with its file paths, its functions \
             and the libraries it uses."
        );
            shown(&Severity::Medium, title, detail, first.start(), first.len())
        })
}

/// Whether a text only quotes the error: in a string of JSON behind a new
/// paragraph or in code, as in an answer of a forum or of an assistant, or a
/// part of what MySQL says, which always names its manual. A driver can put the
/// query before its error, with each name of it in backticks.
fn is_quoted(body: &str, error: &aho_corasick::Match) -> bool {
    let (before, after) = (&body[..error.start()], &body[error.end()..]);
    if body[error.range()] == *SQL_ERRORS[0] && !after.starts_with("; check the manual") {
        return true;
    }
    if !before.trim_start().starts_with(['{', '[']) {
        return false;
    }
    let from = previous_char_boundary(before, before.len().saturating_sub(2000));
    let string = before[from..]
        .rmatch_indices('"')
        .find(|(at, _)| !before[from..from + at].ends_with('\\'))
        .map_or(&before[from..], |(at, _)| &before[from + at..]);
    // Prisma puts its own call and two new lines before each.
    !string.contains("Invalid `prisma.")
        && (string.matches('`').count() % 2 == 1
            || ["<pre", "<code", r"\u003cpre", r"\u003ccode", r"\n\n"]
                .iter()
                .any(|sign| string.contains(sign)))
}

/// The name of the first value in the request that has a sign with which a
/// person tries whether it ends up in a query or a template.
fn odd_input(record: &TransactionRecord) -> Option<String> {
    let odd = |value: &str| {
        value.contains(['\'', '"', '\\', '`'])
            || ["{{", "${", "#{", "<%", "{%"]
                .iter()
                .any(|sign| value.contains(sign))
    };
    let request = record.original_request.as_ref().unwrap_or(&record.request);
    let mut sent = values(&record.path, request).into_iter();
    sent.find(|(_, value)| odd(value))
        .map(|(name, _)| truncate_evidence(&name, 60))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{scan_transaction, ScannerConfig};
    use serde_json::json;

    fn listed(status: u16, path: &str, kind: &str, body: &str) -> Vec<(String, Severity)> {
        let answer = json!({
            "headers": [{ "name": "Content-Type", "value": kind }],
            "body_preview": body, "content_type": kind,
        });
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            "example.com".into(),
            path.into(),
            Some(status),
            1,
            serde_json::from_value(json!({})).unwrap(),
            Some(serde_json::from_value(answer).unwrap()),
            vec![],
            None,
            None,
        );
        let mut config = ScannerConfig::default();
        for (rule, on) in &mut config.rules {
            *on = rule == "error";
        }
        scan_transaction(&record, &config)
            .into_iter()
            .map(|it| (it.title, it.severity))
            .collect()
    }

    const HTML: &str = "text/html; charset=utf-8";
    const JSON: &str = "application/json";

    #[test]
    fn a_debug_page_is_told_by_its_framework() {
        let wsgi = "The debugger caught an exception in your WSGI application.";
        let console = format!("<script>var EVALEX = true;</script><p>{wsgi}");
        let console_off = format!("<script>var EVALEX = false;</script><p>{wsgi}");
        // Django explains itself at the end of a long page.
        let django = format!(
            "{}<p>because you have <code>DEBUG = True</code> in",
            "x".repeat(90_000)
        );
        for (status, body, expected) in [
            (
                500,
                console.as_str(),
                Some(("Werkzeug console exposed", Severity::High)),
            ),
            (
                500,
                &console_off,
                Some(("Werkzeug debug page in response", Severity::Medium)),
            ),
            (
                404,
                &django,
                Some(("Django debug page in response", Severity::Medium)),
            ),
            (
                500,
                "<script>window.ignite = {}</script>",
                Some(("Laravel debug page in response", Severity::Medium)),
            ),
            (
                500,
                "<title>Action Controller: Exception caught</title>",
                Some(("Rails debug page in response", Severity::Medium)),
            ),
            (
                500,
                "<title>Symfony Exception</title>",
                Some(("Symfony debug page in response", Severity::Medium)),
            ),
            (
                500,
                "<b> Source File: </b> c:\\a.cs<b>Stack Trace:</b>",
                Some(("ASP.NET debug page in response", Severity::Medium)),
            ),
            // The manual of each says the same, and is served.
            (200, &console, None),
            (200, &django, None),
            (200, "<script>window.ignite = {}</script>", None),
            (200, "<title>Symfony Exception</title>", None),
            // An error page that names a framework.
            (
                404,
                "<h1>Not found</h1> Set <code>DEBUG = False</code>.",
                None,
            ),
            (500, "<h1>Symfony Exception handling</h1>", None),
            (500, "<b> Source File: </b> not shown", None),
        ] {
            let expected: Vec<_> = expected
                .map(|(title, it)| (title.to_string(), it))
                .into_iter()
                .collect();
            let found: Vec<_> = listed(status, "/", HTML, body);
            let shown = &body[..body.len().min(80)];
            assert_eq!(found, expected, "{status} {shown}");
        }
    }

    #[test]
    fn a_trace_of_the_server_counts_and_a_browsers_or_a_quoted_one_does_not() {
        let node = "TypeError: x is undefined\n    at Layer.handle (/srv/app/node_modules/express/lib/router/layer.js:95:5)\n    at next (/srv/app/server.js:12:3)";
        let as_json = json!({ "stack": node }).to_string();
        let in_page = node
            .replace('\n', "<br>")
            .replace("    at", " &nbsp; &nbsp;at");
        let browser = "TypeError\n    at f (https://example.com/app.js:1:2)\n    at g (https://example.com/app.js:3:4)";
        let go =
            "panic: x\n\ngoroutine 7 [running]:\nmain.show(0x1)\n\t/srv/app/main.go:12 +0x1d\n";
        let ruby =
            "app/models/order.rb:12:in `find'\napp/controllers/orders_controller.rb:7:in `show'";
        let php =
            "#0 /var/www/app/Order.php(12): find()\n#1 /var/www/public/index.php(5): show()\n";
        let of = |title: &str| format!("{title} stack trace in response");
        for (status, kind, body, expected) in [
            (500, "text/plain", node, Some("Node.js")),
            (500, JSON, &as_json, Some("Node.js")),
            (200, JSON, &as_json, Some("Node.js")),
            (500, HTML, &in_page, Some("Node.js")),
            (500, "text/plain", go, Some("Go")),
            (500, "text/plain", ruby, Some("Ruby")),
            (500, "text/plain", php, Some("PHP")),
            // A page that quotes one, an error that a browser reported, one
            // frame, a script and the text of a model.
            (200, HTML, &in_page, None),
            (200, HTML, go, None),
            (200, JSON, browser, None),
            (
                200,
                "text/plain",
                "see app/models/order.rb:12:in `find'",
                None,
            ),
            (200, "application/javascript", node, None),
            (200, "text/event-stream", node, None),
            (200, "text/plain", "goroutine leaks in main.go", None),
        ] {
            let found: Vec<_> = listed(status, "/", kind, body)
                .into_iter()
                .map(|it| it.0)
                .collect();
            let expected: Vec<_> = expected.map(of).into_iter().collect();
            assert_eq!(found, expected, "{status} {kind} {body}");
        }
    }

    #[test]
    fn an_error_of_a_query_or_a_template_counts_where_something_broke_it() {
        let mysql = "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version";
        let page = format!("<p>{mysql}</p>");
        let data = json!({ "error": mysql }).to_string();
        let jinja = "jinja2.exceptions.TemplateSyntaxError: unexpected '}'";
        let jinja_page = format!("<pre>{jinja}</pre>");
        for (status, path, kind, body, expected) in [
            (200, "/item?id=1%27", HTML, page.as_str(), Some(DATABASE)),
            (200, "/item?id=1", JSON, &data, Some(DATABASE)),
            (
                500,
                "/item?id=1",
                HTML,
                &page,
                Some("SQL error message in error response"),
            ),
            (
                500,
                "/item",
                JSON,
                r#"{"message":"SQLSTATE[42S22]: Column not found"}"#,
                Some(DATABASE),
            ),
            (500, "/hi?name=%7B%7B", HTML, &jinja_page, Some(TEMPLATE)),
            (200, "/hi?name=%7B%7B", HTML, &jinja_page, Some(TEMPLATE)),
            (
                500,
                "/hi",
                JSON,
                r#"{"message":"Twig\\Error\\SyntaxError"}"#,
                Some(TEMPLATE),
            ),
            // An article about them, read as any other page is.
            (200, "/blog/sql-injection", HTML, &page, None),
            (200, "/questions?id=11", HTML, &jinja_page, None),
            // A bundle that knows the texts, and words that are near.
            (200, "/a.js?v=%27", "text/javascript", mysql, None),
            (
                200,
                "/item?id=1%27",
                JSON,
                r#"{"error":"invalid id"}"#,
                None,
            ),
            (
                200,
                "/hi?name=%7B%7B",
                HTML,
                "<p>Our templates use Jinja2.</p>",
                None,
            ),
            (
                400,
                "/q",
                JSON,
                r#"{"error":"Your search has a syntax error"}"#,
                None,
            ),
        ] {
            let found: Vec<_> = listed(status, path, kind, body)
                .into_iter()
                .map(|it| it.0)
                .collect();
            let expected: Vec<_> = expected.map(str::to_string).into_iter().collect();
            assert_eq!(found, expected, "{status} {path} {body}");
        }
    }

    // A feed, an answer of an assistant and a question of a forum quote what
    // a database says. Nothing had failed there.
    #[test]
    fn a_text_that_quotes_an_error_is_none() {
        let mysql = "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version";
        let quoted = "syntax error at or near \"FROM\"";
        let feed = format!("<rss><channel><title>{mysql}</title></channel></rss>");
        for (kind, body, expected) in [
            ("application/rss+xml", feed.clone(), false),
            ("application/xml", feed, false),
            (
                JSON,
                json!({ "answer": format!("Postgres says `{quoted}`, so check the comma.") })
                    .to_string(),
                false,
            ),
            (
                JSON,
                json!({ "answer": format!("Two things.\n\nFirst: {mysql}") }).to_string(),
                false,
            ),
            (
                JSON,
                json!({ "body": format!("<p>I get this:</p><pre>{mysql}</pre>") }).to_string(),
                false,
            ),
            (
                JSON,
                json!({ "title": "You have an error in your SQL syntax near ''" }).to_string(),
                false,
            ),
            // The server's own words, whatever stands before them.
            (
                JSON,
                json!({ "error": format!("ERROR: {quoted}\n  Position: 45") }).to_string(),
                true,
            ),
            (
                JSON,
                json!({ "ok": false, "message": format!("1064: {mysql}") }).to_string(),
                true,
            ),
            (
                JSON,
                json!({ "html": format!("<div class=error>{mysql}</div>") }).to_string(),
                true,
            ),
            // knex puts the query before it, and Prisma its own call and a code
            // that opens there.
            (
                JSON,
                json!({ "message": format!("select * from `items` where `shop` = 7 order by price) - {mysql}") })
                    .to_string(),
                true,
            ),
            (
                JSON,
                json!({ "errors": [{ "message": format!(
                    "\nInvalid `prisma.$queryRawUnsafe()` invocation:\n\n\nRaw query failed. Code: `42601`. Message: `ERROR: {quoted}`"
                ) }] })
                .to_string(),
                true,
            ),
            ("text/plain", format!("query failed: {mysql}"), true),
            (
                "application/xml",
                format!("<fault><text>{mysql}</text></fault>"),
                true,
            ),
        ] {
            let found = listed(200, "/v1/items/3", kind, &body);
            assert_eq!(!found.is_empty(), expected, "{kind} {body}: {found:?}");
        }
        // The same quote of a person, where a value could have broken a query.
        let body = json!({ "title": "You have an error in your SQL syntax near ''" }).to_string();
        assert_eq!(listed(200, "/v1/items?q=%27", JSON, &body).len(), 1);
    }

    // The words "Internal server error" or "stack trace" on such a page were
    // the finding, at info.
    #[test]
    fn an_error_page_with_a_trace_is_told_by_the_trace() {
        let java = "java.lang.NullPointerException: x\n\tat com.example.shop.Order.find(Order.java:21)\n\tat com.example.shop.Api.get(Api.java:9)\n";
        let tomcat = java.replace("\tat ", "\t");
        let python = "Traceback (most recent call last):\n  File \"/srv/app.py\", line 3, in show\nKeyError: 'id'\n";
        let dotnet = "System.NullReferenceException: x\n   at Shop.Api.Get(Int32 id) in C:\\src\\Api.cs:line 12\n";
        let page = |trace: &str| {
            format!("<h1>Internal Server Error</h1><p>exception</p><pre>{trace}</pre>")
        };
        let laravel = r#"{"message":"Server Error","file":"/var/www/app/Order.php","line":3,"trace":[{"file":"/var/www/app/Order.php","line":7,"function":"find"},{"file":"/var/www/app/Api.php","line":9}]}"#;
        for (kind, body, expected) in [
            (HTML, page(java), "Java stack trace in error response"),
            (HTML, page(&tomcat), "Java stack trace in error response"),
            (
                JSON,
                json!({ "error": "Internal Server Error", "trace": java }).to_string(),
                "Java stack trace in error response",
            ),
            (HTML, page(python), "Python traceback in error response"),
            (HTML, page(dotnet), ".NET stack trace in error response"),
            (JSON, laravel.to_string(), "PHP stack trace in response"),
            (
                JSON,
                laravel.replace('/', "\\/"),
                "PHP stack trace in response",
            ),
        ] {
            assert_eq!(
                listed(500, "/item/3", kind, &body),
                [(expected.to_string(), Severity::Medium)],
                "{body}"
            );
        }
        for body in [
            page("com.example.Order (Order.java:21)"),
            page("See https://example.com/docs/Order.java"),
            r#"{"file":"/var/www/app/Order.php","line":3}"#.to_string(),
        ] {
            let found = listed(500, "/item/3", HTML, &body);
            assert!(
                found.iter().all(|it| !it.0.contains("race")),
                "{body}: {found:?}"
            );
        }
    }

    #[test]
    fn an_error_of_a_search_that_is_no_sql_is_told_by_its_language() {
        for error in [
            "javax.naming.directory.InvalidSearchFilterException: Unbalanced parenthesis; remaining name 'dc=x'",
            "Warning: ldap_search(): Search: Bad search filter in /srv/a.php on line 3",
            "ldap.FILTER_ERROR: {'desc': 'Bad search filter'}",
            "Warning: SimpleXMLElement::xpath(): Invalid expression in /srv/a.php",
            "Warning: DOMXPath::query(): Invalid expression in /srv/a.php",
            "System.Xml.XPath.XPathException: 'a'' has an invalid token.",
            "lxml.etree.XPathEvalError: Invalid predicate",
            "CastError: Cast to ObjectId failed for value \"7'\" (type string) at path \"_id\"",
            "MongoServerError: unknown operator: $foo",
            "pymongo.errors.OperationFailure: unknown top level operator: $x",
            "Failed to parse query [a']",
            "org.hibernate.hql.internal.ast.QuerySyntaxException: unexpected token: '",
            "org.hibernate.query.SyntaxException: At 1:23",
            "Neo.ClientError.Statement.SyntaxError: Invalid input",
            "PrismaClientValidationError: Argument `id` is missing.",
            "Invalid `prisma.user.findMany()` invocation in /srv/a.ts:3",
        ] {
            let data = json!({ "error": error }).to_string();
            let page = format!("<p>{error}</p>");
            for (status, path, kind, body) in [
                (500, "/find?q=a%27", JSON, data.as_str()),
                (400, "/find?q=a", "text/plain", error),
                (200, "/find?q=a", JSON, &data),
                (200, "/find?q=a%27", HTML, &page),
            ] {
                let found = listed(status, path, kind, body);
                assert_eq!(found, [(QUERY.to_string(), Severity::Medium)], "{status} {body}");
            }
            assert_eq!(listed(200, "/blog/ldap", HTML, &page), [], "{error}");
            assert_eq!(listed(200, "/a.js?v=%27", "text/javascript", &data), [], "{error}");
            let quoted = json!({ "answer": format!("It says `{error}`.") }).to_string();
            assert_eq!(listed(200, "/v1/chat/3", JSON, &quoted), [], "{error}");
        }
        for body in [
            r#"{"error":"We could not reach the LDAP server"}"#,
            r#"{"error":"XPath is not supported"}"#,
            r#"{"error":"Failed to parse query"}"#,
            r#"{"error":"Your query is too long"}"#,
        ] {
            assert_eq!(listed(400, "/find?q=a%27", JSON, body), [], "{body}");
        }
    }

    // Each address that is not there answers so, whether the details are on.
    #[test]
    fn the_words_of_aspnet_for_nothing_are_no_error() {
        let page = |text: &str| {
            format!("<title>x</title><H1>Server Error in '/' Application.<hr></H1><h2><i>{text}</i></h2>")
        };
        for text in [
            "The resource cannot be found.</i></h2><b> Description: </b>HTTP 404. The resource you are looking for could have been removed",
            "Runtime Error</i></h2> An application error occurred on the server. The current custom error settings for this application prevent the details of the application error from being viewed remotely (for security reasons).",
        ] {
            assert_eq!(listed(500, "/x.aspx", HTML, &page(text)), [], "{text}");
        }
        let shown = page("Object reference not set to an instance of an object.");
        let found = listed(500, "/x.aspx", HTML, &shown);
        assert_eq!(found[0].0, "ASP.NET application error in error response");
    }

    /// What each database says of a query with a loose quote, as the drivers
    /// for PHP, Java, Python, Node, .NET and Go print it.
    const QUERY_ERRORS: &[&str] = &[
        // MySQL and MariaDB
        "Uncaught mysqli_sql_exception: You have an error in your SQL syntax; check the manual that corresponds to your MariaDB server version for the right syntax to use near ''1''' at line 1",
        "SQLSTATE[42000]: Syntax error or access violation: 1064 You have an error in your SQL syntax; check the manual",
        "java.sql.SQLSyntaxErrorException: You have an error in your SQL syntax; check the manual",
        r#"pymysql.err.ProgrammingError: (1064, "You have an error in your SQL syntax; check the manual")"#,
        "Error: ER_PARSE_ERROR: You have an error in your SQL syntax; check the manual",
        "MySql.Data.MySqlClient.MySqlException (0x80004005): You have an error in your SQL syntax; check the manual",
        // PostgreSQL
        r#"pg_query(): Query failed: ERROR:  syntax error at or near "'" LINE 1: SELECT 1'"#,
        r#"SQLSTATE[42601]: Syntax error: 7 ERROR:  syntax error at or near "'""#,
        r#"org.postgresql.util.PSQLException: ERROR: syntax error at or near "'""#,
        r#"psycopg2.errors.SyntaxError: syntax error at or near "'""#,
        r#"psycopg.errors.SyntaxError: unterminated quoted identifier at or near """#,
        r#"error: syntax error at or near "'""#,
        r#"Npgsql.PostgresException (0x80004005): 42601: syntax error at or near "'""#,
        r#"pq: syntax error at or near "'""#,
        "ERROR: syntax error at end of input (SQLSTATE 42601)",
        // SQL Server
        "SQLSTATE[42000]: [Microsoft][ODBC Driver 18 for SQL Server][SQL Server]Unclosed quotation mark after the character string ''.",
        "com.microsoft.sqlserver.jdbc.SQLServerException: Incorrect syntax near '1'.",
        r#"pyodbc.ProgrammingError: ('42000', "[42000] [Microsoft][ODBC Driver 17 for SQL Server][SQL Server]Incorrect syntax near '1'. (102)")"#,
        "RequestError: Unclosed quotation mark after the character string ''.",
        "System.Data.SqlClient.SqlException (0x80131904): Incorrect syntax near '1'.",
        // Oracle
        "Warning: oci_execute(): ORA-00933: SQL command not properly ended in /var/www/a.php on line 3",
        "java.sql.SQLSyntaxErrorException: ORA-00936: missing expression",
        "oracledb.exceptions.DatabaseError: ORA-01756: quoted string not properly terminated",
        "Error: ORA-00936: missing expression",
        "Oracle.ManagedDataAccess.Client.OracleException (0x80004005): ORA-00911: invalid character",
        // SQLite
        r#"Warning: SQLite3::query(): Unable to prepare statement: 1, near "'": syntax error in /var/www/a.php on line 3"#,
        r#"SQLSTATE[HY000]: General error: 1 near "'": syntax error"#,
        r#"org.sqlite.SQLiteException: [SQLITE_ERROR] SQL error or missing database (near "'": syntax error)"#,
        r#"sqlite3.OperationalError: near "'": syntax error"#,
        r#"Error: SQLITE_ERROR: near "'": syntax error"#,
        r#"SqliteError: near "'": syntax error"#,
        r#"Microsoft.Data.Sqlite.SqliteException (0x80004005): SQLite Error 1: 'near "'": syntax error'."#,
        r#"System.Data.SQLite.SQLiteException (0x80004005): SQL logic error near "'": syntax error"#,
    ];

    #[test]
    fn an_error_of_each_database_is_one_finding_whatever_the_status() {
        const NAMES: [&str; 6] = [
            DATABASE,
            "SQL injection indicator in error response",
            "SQL error message in error response",
            "PostgreSQL error disclosure in error response",
            "Oracle DB error disclosure in error response",
            "SQLite error disclosure in error response",
        ];
        let mut wrong = vec![];
        for &error in QUERY_ERRORS {
            let page = error.replace('"', "&#34;").replace('\'', "&#39;");
            let page = format!("<p>{page}</p>");
            let data = json!({ "error": error }).to_string();
            let trace = format!(
                "Traceback (most recent call last):\n  File \"/srv/a.py\", line 3, in q\n{error}\n"
            );
            for (status, path, kind, body) in [
                (500, "/item?id=1%27", JSON, data.as_str()),
                (400, "/item?id=1", "text/plain", error),
                (500, "/item?id=1%27", "text/plain", &trace),
                (500, "/item?id=1%27", HTML, &page),
                (200, "/item?id=1%27", HTML, &page),
                (200, "/item?id=1", JSON, &data),
            ] {
                let found = listed(status, path, kind, body);
                if !matches!(&found[..], [(it, _)] if NAMES.contains(&it.as_str())) {
                    wrong.push(format!("{status} {body}\n    {found:?}"));
                }
            }
            // An article that quotes it, and a bundle that knows it.
            for (path, kind, body) in [
                ("/blog/sql-injection", HTML, &page),
                ("/a.js?v=%27", "text/javascript", &data),
            ] {
                let found = listed(200, path, kind, body);
                if !found.is_empty() {
                    wrong.push(format!("200 {path} {body}\n    {found:?}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));

        // Words that are near, in an answer that failed.
        for body in [
            r#"{"error":"syntax error at or near line 3 of the filter"}"#,
            r#"{"error":"unrecognized token: x"}"#,
            r#"{"error":"Unknown column in your CSV file"}"#,
            r#"{"error":"Missing expression in the template"}"#,
            r#"{"error":"The SQL lab is closed"}"#,
        ] {
            assert_eq!(listed(400, "/q?id=1%27", JSON, body), [], "{body}");
        }
    }
}
