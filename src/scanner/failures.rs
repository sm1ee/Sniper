//! What a server shows of itself when something in it fails: the debug page of
//! a framework, a stack trace, an error of the database or of a template
//! engine. The words alone are no failure. A page about programming quotes
//! them, so a page counts when it is an error page, or when the request sent a
//! sign that breaks a query or a template.

use std::sync::LazyLock;

use aho_corasick::{AhoCorasick, MatchKind};
use regex::Regex;

use super::{
    blanked, debug_pages, evidence_window, find_ascii_ci, is_binary_body, is_html_page_response,
    late, location_for_line, make_finding, next_char_boundary, previous_char_boundary,
    quoted::Answer,
    returned_input::values,
    stack_trace, truncate_evidence,
    words::{FirstWords, Of},
    Late, ScannerFinding, Severity,
};
use crate::model::{MessageRecord, TransactionRecord};

pub(super) const DATABASE: &str = "SQL error message in response";
pub(super) const PHP_ERROR: &str = "PHP error message in response";
pub(super) const TEMPLATE: &str = "Template engine error in response";
pub(super) const QUERY: &str = "Query error message in response";

/// What a language prints of an error: the title, how grave it is, a text that
/// stands near, the form, and whether one of them is enough. A frame of a
/// trace asks for a second one, unless its form is of nothing else.
struct Print {
    title: &'static str,
    severity: Severity,
    near: &'static str,
    form: Late<Regex>,
    one: bool,
}

const PLACE: &str = "Source file and line in response";
/// What a finding says of an error in one thing of a list, or beside a writer.
pub(super) const IN_DOUBT: &str = " It stands in data, so the app may only keep it.";
const REFUSED: &str = "A database could not run a query, and the answer has its error.";
const TRACE: Severity = Severity::Medium;
/// A message with the path of a file, or none.
const MESSAGE: Severity = Severity::Low;

/// The first that is there counts, so a trace stands before a message.
static PRINTS: LazyLock<Vec<Print>> = LazyLock::new(|| {
    const NODE: &str = "Node.js stack trace in response";
    const GO: &str = "Go stack trace in response";
    const RUBY: &str = "Ruby stack trace in response";
    const PHP: &str = "PHP stack trace in response";
    const RUST: &str = "Rust panic in response";
    const JAVA_MESSAGE: &str = "Java exception in response";
    const NODE_MESSAGE: &str = "Node.js error message in response";
    const RUBY_MESSAGE: &str = "Ruby error message in response";
    const PERL_MESSAGE: &str = "Perl error message in response";
    const SHELL_MESSAGE: &str = "Shell error message in response";
    const R_MESSAGE: &str = "R error message in response";
    const PERL: &str = r" at (?:/[\w.+-]+)+\.(?:pl|pm|cgi) line \d+(?:[.,]|\\n|\s)";
    // A quote as text, as HTML and in a string of JSON.
    const ONE: &str = r"(?:'|&#0?39;|&apos;|\\u0027)";
    const TWO: &str = r#"(?:\\?"|&quot;|&#34;|\\u0022)"#;
    const CLASS: &str = r"(?:[a-ik-z]\w*|j[^\Wa]\w*)(?:\.[a-z]\w*)+\.[A-Z]";
    const NET_CLASS: &str = r"(?:System\.[\w`.]*\[)*(?:[A-RT-Z]\w*|S[^\Wy]\w*)(?:\.\w+)+";
    const JAVA_NAME: &str = "Java class name in response";
    const NET_NAME: &str = ".NET class name in response";
    const SHELL: &str = r#"(?:^|[\n>"]|\\n)(?:/[\w.+-]+)+\.(?:sh|cgi|bash): (?:line )?\d+: \S"#;
    const JAVA_CLASS: &str = r"(?:[a-z][\w$]*\.)+[A-Z][\w$]*(?:Exception|Error)";
    let java_field = format!(r#""(?:exception|cause0)":\s*"{JAVA_CLASS}\b"#);
    let java_fault = format!("<faultstring>{JAVA_CLASS}\\b");
    let java_page = format!(r"<h2>HTTP ERROR \d+ {JAVA_CLASS}(?:: |<)");
    let two = |title, near, form: &str| (title, TRACE, near, form.to_string(), false);
    let one = |title, near, form: &str| (title, TRACE, near, form.to_string(), true);
    let message = |title, near, form: &str| (title, MESSAGE, near, form.to_string(), true);
    let unknown = format!(r"Unknown column {ONE}[^\n]{{0,80}}?{ONE} in {ONE}");
    let duplicate = format!(r"Duplicate entry {ONE}[^\n]{{0,300}}?{ONE} for key {ONE}");
    let denied = format!(r"Access denied for user {ONE}[^\n]{{0,100}}?{ONE}@{ONE}");
    let unknown_user = format!(r"password authentication failed for user {TWO}");
    let violates = format!(
        r"violates (?:check|exclusion|foreign key|not-null|unique) constraint(?: {TWO}|[^\w :]|\z)"
    );
    let serial = format!(r"for type with serial name {ONE}{CLASS}");
    let missing = format!(r"Table {ONE}[\w$-]+\.[\w$-]+{ONE} doesn{ONE}t exist");
    const ENDS: &str = r#"(?:\z|[^\w ]|\s*LINE \d| at char| \()"#;
    let relation = format!(r"\brelation {TWO}[\w.$]+{TWO} does not exist{ENDS}");
    let column = format!(
        r#"(?:ERROR: +|\bpq: |(?:\A|["'>(\n]|\\n)(?:error: )?)column (?:{TWO}[\w.$ ]+{TWO}|\w+\.\w+) does not exist{ENDS}"#
    );
    let instance = format!(r"(?:instance|value) of (?:type )?`{CLASS}");
    let subtype = format!(r"as a subtype of `{CLASS}");
    let field = format!(r#"Unrecognized field [^\n]{{1,100}} \(class {CLASS}"#);
    let required = format!(r"to required type (?:\[|{ONE}){CLASS}");
    let converted = format!(r"could not be converted to {NET_CLASS}[^\n ]{{0,200}} Path: ");
    let converting = format!(r"Error converting value [^\n]{{0,200}}? to type {ONE}{NET_CLASS}");
    [
        // What a database says, where its words alone do not tell it.
        one(DATABASE, "ORA-", r"\bORA-\d{5}: ?\S"),
        one(DATABASE, "DB::Exception", r"\bCode: \d+[.,] [^\n]{0,40}?DB::Exception"),
        one(DATABASE, "SQLSTATE[", r"SQLSTATE\[\w{5}\](?:: \w| \[\d+\])"),
        one(DATABASE, "Unknown column ", &unknown),
        one(DATABASE, "Table ", &missing),
        one(DATABASE, "relation ", &relation),
        one(DATABASE, "column ", &column),
        one(DATABASE, "Duplicate entry ", &duplicate),
        one(DATABASE, "Access denied for user ", &denied),
        one(DATABASE, "password authentication failed", &unknown_user),
        one(DATABASE, "violates ", &violates),
        one(DATABASE, " at [", r"Syntax error: [A-Z][^\n]{1,300} at \[\d+:\d+\]"),
        one(DATABASE, "line 1:", r#"line 1:\d+: (?:Column|mismatched input|Schema|Table) (?:'|\\?"|&)"#),
        one(DATABASE, "Msg ", r"\bMsg \d{3,}, Level \d+, State \d+"),
        one(DATABASE, "DBD::", r"\bDBD::\w+::\w+ \w+ failed: "),
        one(DATABASE, "\"exec_status\":", r#""exec_status":\s*"\w"#),
        // The objects of the drivers for PostgreSQL and MySQL.
        one(
            DATABASE,
            "\"routine\":",
            r#""file":\s*"\w+\.c",\s*"line":\s*"\d+",\s*"routine":\s*"\w"#,
        ),
        one(DATABASE, "\"ER_", r#""code":\s*"ER_[A-Z_]+",\s*"errno":\s*\d"#),
        one(
            "Julia stack trace in response",
            "Stacktrace:",
            r"Stacktrace:(?:\n|\\n)\s*\[1\] ",
        ),
        one("Nim stack trace in response", ".nim(", r"[\w./-]+\.nim\(\d+\)\s+\w"),
        one("Zig stack trace in response", ".zig:", r"\.zig:\d+:\d+: 0x[0-9a-f]+ in "),
        one(
            "WebAssembly trap in response",
            "wasm backtrace:",
            r"wasm backtrace:(?:\n|\\n)\s*0: ",
        ),
        two(
            "Deno stack trace in response",
            "(ext:",
            r"\bat [^\n(<\\]+\((?:ext:|file:///)[^)\n<]+:\d+:\d+\)",
        ),
        // Before Node.js, whose frames have the same form.
        two(
            "Rust stack trace in response",
            ".rs:",
            r"\bat (?:\.?/|[A-Za-z]:\\)[^\s]+\.rs:\d+",
        ),
        // Of the server: a browser's frame has a URL.
        two(
            NODE,
            "    at ",
            r"\bat (?:async )?(?:(?:[^\n(<\\]+|<anonymous> )\((?:file://)?(?:/|[A-Za-z]:\\{1,2}|node:)[^)\n<]+:\d+:\d+\)|(?:file://)?(?:/|[A-Za-z]:\\{1,2}|node:)[^\s)<\x22\\]+:\d+:\d+)",
        ),
        // Express writes a frame so, and an error can have one alone.
        one(
            NODE,
            "&nbsp;at ",
            r"&nbsp;at (?:async )?(?:[^\n(<\\]+\()?(?:file://)?(?:/|[A-Za-z]:\\{1,2}|node:)[^)\n<]+:\d+:\d+",
        ),
        two(
            GO,
            "goroutine ",
            r"\bgoroutine \d+ \[[a-z ,0-9]{3,40}\]:|(?:/[\w.@-]+)+\.go:\d+ \+0x[0-9a-f]+",
        ),
        // Of `pkg/errors`: a function, and its file on the next line.
        two(GO, ".go:", r"[\w)](?:\n\t|\\n\\t)(?:/[\w.@+-]+)+\.go:\d+"),
        two(RUBY, ".rb:", r"[\w./-]+\.rb:\d+:in (?:`|'|&#39;|&#x27;)"),
        two(RUBY, "(erb):", r"\(erb\):\d+:in (?:`|'|&#39;|&#x27;)"),
        // JSON can write each slash of a path with a backslash.
        two(PHP, ".php(", r"#\d+ (?:\\?/|[A-Za-z]:\\{1,2})[^\n(<]+\.php\(\d+\): "),
        two(PHP, ".php\",", r#""file":\s*"[^"\n]+\.php",\s*"line":\s*\d+"#),
        one(
            PHP,
            "\"function\":",
            r#""file":\s*"[^"\n]+\.php",\s*"line":\s*\d+,\s*"function":"#,
        ),
        one(PHP, "\"stack-trace\":", r##""stack-trace":\s*\[\s*"#0 "##),
        one(PHP, "Exception #0 (", r"\d exception\(s\):(?:\n|\\n)Exception #0 \("),
        one(
            "Python traceback in response",
            "\"stackTrace\":",
            r#""stackTrace":\s*\[\s*"\s*File \\"/"#,
        ),
        // An exception that was written as JSON. The threads of Actuator have
        // no cause.
        one(
            "Java stack trace in response",
            "\"stackTrace\":",
            r#""cause":\s*null,\s*"stackTrace":\s*\[\s*\{"#,
        ),
        two(
            "Java stack trace in response",
            ".clj\" ",
            r#"\[[\w.$/-]+ \w+ "[\w./-]+\.(?:cljc?|java)" \d+\]"#,
        ),
        two(
            "Dart stack trace in response",
            ".dart:",
            r"#\d+\s+[^\n(]+\((?:file|dart|package):[^)\n]+\.dart:\d+:\d+\)",
        ),
        two("Crystal stack trace in response", ".cr:", r"from [\w./-]+\.cr:\d+:\d+ in '"),
        two(
            "Elixir stack trace in response",
            ".ex:",
            r"\(\w+(?: [\w.+-]+)?\) [\w./-]+\.(?:exs?|erl):\d+: ",
        ),
        one(
            "Erlang stack trace in response",
            "{file,",
            r#"\{file,\s*(?:"|&quot;|\\")[^"&\\\n]+\.[eh]rl(?:"|&quot;|\\")\},\s*\{line,\s*\d+\}"#,
        ),
        one(
            "Haskell stack trace in response",
            " called at ",
            r", called at [\w./-]+\.hs:\d+:\d+ in ",
        ),
        one("Tcl stack trace in response", "    while executing", r"    while executing(?:\n|\\n)"),
        one(
            "Lua stack trace in response",
            "stack traceback:",
            r"stack traceback:(?:\n|\\n)(?:\s|\\t)*[\w./\[]",
        ),
        message(RUST, "panicked at ", r"panicked at (?:'[^\n]{0,400}', )?[\w./@\\-]+\.rs:\d+:\d+"),
        message(RUST, "called `Result::unwrap()` on an `Err` value: ", "called `Result::unwrap"),
        message(
            "Nim error message in response",
            "Error: unhandled exception: ",
            r#"(?:\A|[\n>"]|\\n)Error: unhandled exception: [^\n]{1,300} \[\w+\]"#,
        ),
        message("Zig panic in response", " panic: ", r"(?:^|\n)thread \d+ panic: "),
        message("Swift fatal error in response", ": Fatal error: ", r"\.swift:\d+: Fatal error: "),
        message(
            "C++ exception in response",
            "terminate called after throwing an instance of '",
            "terminate called after throwing",
        ),
        message("Lua error message in response", ".lua:", r"[\w./-]+\.lua:\d+: [a-z]"),
        message(
            "Go error message in response",
            "runtime error: ",
            r"\bruntime error: (?:invalid memory address|index out of range|slice bounds out of range|integer divide by zero)",
        ),
        // Of Pydantic, which shows what it got: the settings of the server too.
        message(
            "Python error message in response",
            " validation error",
            r"\b\d+ validation errors? for [\w.\[\], ]{1,80}(?:\n|\\n)",
        ),
        message(
            "Oracle PL/SQL error message in response",
            "DAD name: ",
            r"DAD name: \S+\s+PROCEDURE\s*:",
        ),
        message(PERL_MESSAGE, ".pl line ", PERL),
        message(PERL_MESSAGE, ".pm line ", PERL),
        message(PERL_MESSAGE, ".cgi line ", PERL),
        message(SHELL_MESSAGE, ".sh: ", SHELL),
        message(SHELL_MESSAGE, ".cgi: ", SHELL),
        message(SHELL_MESSAGE, "awk: ", r"awk: [^\n]{1,200}\n input record number \d+"),
        message(
            "PowerShell error message in response",
            "+ FullyQualifiedErrorId : ",
            r"\+ FullyQualifiedErrorId : \w",
        ),
        message(
            R_MESSAGE,
            "Execution halted",
            r"Error in [^\n]{1,200}\n(?:[^\n]{0,400}\n){0,5}Execution halted",
        ),
        message(
            R_MESSAGE,
            "\"500 - Internal server error\"",
            r#""500 - Internal server error",\s*"message":\s*"Error in "#,
        ),
        message(
            NODE_MESSAGE,
            "ENOENT: ",
            r"\bENOENT: no such file or directory, [a-z]+ '(?:/|[A-Za-z]:\\)[^'\n]{0,200}",
        ),
        message(NODE_MESSAGE, "\"syscall\":", r#""syscall":\s*"\w+",\s*"path":\s*""#),
        message(
            RUBY_MESSAGE,
            "undefined method ",
            r"undefined method [`'][\w.?!=\[\]]+'? for (?:nil|an instance of |#<)",
        ),
        message(RUBY_MESSAGE, "\"exception\":\"#<", r##""exception":"#<[A-Z]\w*"##),
        message(JAVA_MESSAGE, "\"exception\":", &java_field),
        message(JAVA_MESSAGE, "\"cause0\":", &java_field),
        message(JAVA_MESSAGE, "<h2>HTTP ERROR ", &java_page),
        message(JAVA_MESSAGE, "<faultstring>", &java_fault),
        message(
            JAVA_MESSAGE,
            "Exception: ",
            r"\b(?:com|io|jakarta|java|javax|kotlin|net|org)(?:\.[\w$]+)*\.[A-Z][\w$]*Exception: \S",
        ),
        message(
            ".NET exception in response",
            "Exception: ",
            r"\b(?:Microsoft|System)(?:\.\w+)*\.\w+Exception: \S",
        ),
        message(
            "Java error message in response",
            "RESTEASY",
            r"\bRESTEASY\d{6}: \S",
        ),
        message(
            "ABAP error message in response",
            "RABAX_STATE",
            r"\(termination: RABAX_STATE\)",
        ),
        message(
            "CICS error message in response",
            " abend ",
            r"\bDFH[A-Z]{2}\d{4}\b[^\n]{0,200}? abend [A-Z0-9]{4}\b",
        ),
        // A value that a class of the app does not take.
        message(JAVA_NAME, "instance of `", &instance),
        message(JAVA_NAME, "value of type `", &instance),
        message(JAVA_NAME, "as a subtype of `", &subtype),
        message(JAVA_NAME, "Unrecognized field ", &field),
        message(JAVA_NAME, "to required type ", &required),
        message(JAVA_NAME, "with serial name ", &serial),
        message(
            "Go type name in response",
            " into Go ",
            r"cannot unmarshal [\w. ]{1,40} into Go (?:struct field [A-Za-z_]\w*\.|value of type \*?[a-z]\w*\.[A-Z])",
        ),
        message(NET_NAME, "could not be converted to ", &converted),
        message(NET_NAME, "Error converting value ", &converting),
    ]
    .into_iter()
    .map(|(title, severity, near, form, one)| Print {
        title,
        severity,
        near,
        form: late(form),
        one,
    })
    .collect()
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
    "][ODBC ",
    "Data.SqlClient.SqlException",
    "MySqlClient.MySqlException",
    "MySqlConnector.MySqlException",
    "Npgsql.PostgresException",
    "Client.OracleException",
    "SQLGrammarException",
    "bad SQL grammar [",
    "could not extract ResultSet",
    "SequelizeDatabaseError",
    "QueryFailedError",
    "ActiveRecord::StatementInvalid",
    "PG::UndefinedTable",
    "PG::UndefinedColumn",
    "PG::SyntaxError",
    "Mysql2::Error: ",
    "MySQLdb._exceptions.",
    "pymysql.err.",
    "psycopg.errors.",
    "asyncpg.exceptions.",
    "sqlalchemy.exc.",
    "django.db.utils.",
    "no such column: ",
    "no such table: ",
    "invalid input syntax for type ",
    "Conversion failed when converting the ",
    "SQL compilation error: ",
    "Dynamic SQL Error",
    "a foreign key constraint fails (",
    "Violation of PRIMARY KEY constraint",
    "Violation of UNIQUE KEY constraint",
    "UNIQUE constraint failed: ",
    "E11000 duplicate key error",
    "Arithmetic overflow error converting ",
    "DB2 SQL Error: SQLCODE=",
    // The objects of mysql2 and of Hasura.
    "\"sqlMessage\":\"",
    "\"internal\":{\"statement\":\"",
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
    ("()` invocation in", "a query of Prisma"),
];

/// What a page has around it, with the page itself blank. No article is there:
/// it was printed before the page began or after it ended, or the page breaks
/// off with it.
pub(super) fn around_the_page(response: &MessageRecord) -> Option<String> {
    const MOST: usize = 64 * 1024;
    let body = &response.body_preview;
    let head = body.len().min(MOST);
    let html = find_ascii_ci(&body.as_bytes()[..head], b"<html")?;
    let from = find_ascii_ci(&body.as_bytes()[..html], b"<!doctype").unwrap_or(html);
    let last = next_char_boundary(body, body.len().saturating_sub(MOST)).max(html);
    let end = &body[last..];
    let ends = ["</html>", "</HTML>"].iter().find_map(|tag| end.rfind(tag));
    let to = match ends {
        Some(at) => last + at + "</html>".len(),
        None if response.preview_truncated => body.len(),
        // Who leaves out `</p>` everywhere ends with the last paragraph.
        None if ["p", "li"].iter().any(|tag| {
            body.matches(&format!("<{tag}>")).nth(1).is_some()
                && !body.contains(&format!("</{tag}>"))
        }) =>
        {
            return None;
        }
        None => {
            let tag = end.rfind("</")?;
            last + tag + end[tag..].find('>')? + 1
        }
    };
    // Nobody reads a comment, so an error there is what the server left. The
    // notes of a build are there too.
    static ERROR: LazyLock<AhoCorasick> =
        LazyLock::new(|| AhoCorasick::new(["rror", "xception", "raceback", "ORA-"]).unwrap());
    let page = &body[from..to];
    let mut blank = Vec::new();
    let (mut at, mut read) = (0, 0);
    while let Some(open) = page[read..].find("<!--").map(|it| read + it) {
        read = page[open..].find("-->").map_or(page.len(), |it| open + it);
        if ERROR.is_match(&page[open..read]) {
            blank.push(from + at..from + open);
            at = read;
        }
    }
    blank.push(from + at..to);
    let around = [&body[..from], &body[to..]];
    let any = at > 0 || around.iter().any(|text| text.trim().len() > 8);
    any.then(|| blanked(body.clone(), blank))
}

/// What each error needs near it: those of the engines, of the databases and of the
/// queries, and then the `near` of each of `PRINTS`.
pub(super) fn texts() -> impl Iterator<Item = &'static str> {
    let engines = TEMPLATE_ERRORS.iter().map(|(text, _)| *text);
    let queries = QUERY_ERRORS.iter().map(|(text, _)| *text);
    let prints = PRINTS.iter().map(|print| print.near);
    let errors = engines.chain(SQL_ERRORS.iter().copied()).chain(queries);
    errors.chain(prints)
}

/// What the answer shows of a failure, the most telling first.
pub(super) fn finding(
    record: &TransactionRecord,
    response: &MessageRecord,
    answer: &Answer,
    words: &FirstWords,
) -> Option<ScannerFinding> {
    let body = &response.body_preview;
    if is_binary_body(response) {
        return None;
    }
    let show = |severity: &Severity, title: &str, detail: String, at: usize, len, after| {
        let evidence = evidence_window(body, at, len, 0, after);
        let evidence = evidence.lines().next().unwrap_or("");
        let evidence = truncate_evidence(evidence, 160);
        let mut finding = make_finding(record, severity.clone(), "error", title, detail, evidence);
        let line = body[..at].matches('\n').count() + response.headers.len() + 3;
        finding.location = Some(location_for_line(record, "response", line));
        Some(finding)
    };
    let shown = |severity: &Severity, title: &str, detail: String, at: usize, len: usize| {
        show(severity, title, detail, at, len, 80)
    };
    if let Some((title, at)) = debug_pages::development_script(record, response) {
        let detail = debug_pages::DEVELOPMENT.to_string();
        return shown(&Severity::Medium, title, detail, at, 0);
    }
    if answer.is_of_others() {
        return None;
    }
    if let Some((page, mark)) = debug_pages::find(record, response, answer, words) {
        // To the end of the text there. The source beside it can hold a
        // password, and `SECRET` of Werkzeug unlocks the console.
        let after = match page.severity {
            Severity::High => 0,
            _ => body[mark.end..].find('<').map_or(80, |end| end.min(80)),
        };
        let (at, len) = (mark.start, mark.len());
        return show(
            &page.severity,
            page.title,
            page.detail.into(),
            at,
            len,
            after,
        );
    }
    if !words.has(Of::Failures) {
        return None;
    }
    let status = record.status.unwrap_or(0);
    let (failed, page) = (status >= 400, is_html_page_response(response));
    let odd = odd_input(record);
    let mut around = None;
    if page && !failed && odd.is_none() {
        around = Some(around_the_page(response)?);
    }
    let body = around.as_ref().unwrap_or(body);

    // One pass for all of them, and the regexes only where a frame may be.
    static TEXTS: LazyLock<AhoCorasick> = LazyLock::new(|| {
        AhoCorasick::builder()
            .match_kind(MatchKind::LeftmostFirst)
            .build(texts())
            .expect("valid error texts")
    });
    let sql = TEMPLATE_ERRORS.len() + SQL_ERRORS.len();
    let errors = sql + QUERY_ERRORS.len();
    // Where nothing failed, and nothing that was sent could have made it, a
    // person can have written it.
    let written = !failed && odd.is_none() && around.is_none();
    // In doubt it is listed, and matters less.
    let weighed = |severity: &Severity, detail: String, at| match written && answer.is_in_doubt(at)
    {
        true => (Severity::Low, format!("{detail}{IN_DOUBT}")),
        false => (severity.clone(), detail),
    };
    // The page of an address that is gone has the articles of the site in its
    // menu. Where the query broke, that menu has the error of it.
    let is_an_article = |at| {
        odd.is_none()
            && (around.is_some() || matches!(status, 404 | 410))
            && answer.is_in_a_link(at)
    };
    let quoted = |m: &aho_corasick::Match| match written {
        true => answer.is_quoted_or_data(m.range()) || answer.is_behind_words(m.start()),
        false => answer.was_sent(&body[m.range()]) || is_an_article(m.start()),
    };
    let mut error: Option<aho_corasick::Match> = None;
    // Two forms can have one text near: the first of them stands for it.
    let mut near = vec![false; PRINTS.len()];
    let mut asked = 0;
    for m in TEXTS.find_iter(body) {
        match m.pattern().as_usize().checked_sub(errors) {
            Some(print) => near[print] = true,
            // A template that made a query is told by the engine's error. An
            // answer with a hundred of them is a list of others.
            None if error.is_none_or(|it| m.pattern() < it.pattern()) && asked < 100 => {
                asked += 1;
                if written && is_a_part(&body[m.range()], &body[m.end()..]) {
                    (error, asked) = (None, 100);
                } else if !quoted(&m) {
                    error = Some(m);
                }
            }
            None => {}
        }
    }
    if let Some(m) = error {
        let sent = odd.as_ref().map_or(String::new(), |name| {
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
            None => (DATABASE, format!("{REFUSED}{sent}")),
        };
        let (severity, detail) = weighed(&Severity::Medium, detail, m.start());
        return shown(&severity, title, detail, m.start(), m.len());
    }

    let is_near = |text: &str| {
        let mut found = PRINTS.iter().zip(&near);
        found.any(|(print, near)| *near && print.near == text)
    };
    let shows = |m: &regex::Match| match failed {
        true => !answer.was_sent(m.as_str()),
        false => !answer.is_quoted_or_data(m.range()),
    };
    let (print, m) = PRINTS.iter().find_map(|print| {
        let is_told = |at| match written {
            true => answer.is_behind_words(at),
            false => is_an_article(at),
        };
        // `'%s'` stands where the name would.
        let is_a_form = |text: &str| ["%s", "%-.", "%d"].iter().any(|it| text.contains(it));
        let shows = |m: &regex::Match| {
            shows(m) && !(print.title == DATABASE && (is_told(m.start()) || is_a_form(m.as_str())))
        };
        // Before the form, which is built where it is named.
        let body = is_near(print.near).then_some(body)?;
        let mut found = print.form.find_iter(body);
        let first = found.by_ref().find(shows)?;
        (print.one || found.any(|m| shows(&m))).then_some((print, first))
    })?;
    if print.title == DATABASE {
        let (severity, detail) = weighed(&print.severity, REFUSED.into(), m.start());
        return shown(&severity, DATABASE, detail, m.start(), m.len());
    }
    if print.severity == TRACE {
        let detail = format!(
            "HTTP {status} shows a stack trace of the server, with its file paths, its functions \
             and the libraries it uses."
        );
        let (severity, detail) = weighed(&print.severity, detail, m.start());
        // What follows can be the arguments of a call: a password, for one.
        return show(&severity, print.title, detail, m.start(), m.len(), 0);
    }
    // A trace of Java, .NET or Python says more, and is told by the caller.
    if stack_trace(body, shows).is_some() {
        return None;
    }
    let (severity, path) = match named_by_the_request(record, body, m.start()) {
        Some(note) => (Severity::Medium, note),
        None => (print.severity.clone(), String::new()),
    };
    let detail = format!(
        "HTTP {status} shows an error of the server's own code. Such a message names files, lines \
         and values that only the server should know.{path}"
    );
    shown(&severity, print.title, detail, m.start(), m.len())
}

/// A file of the server's code with a line of it, whatever a page writes
/// between the two: `Pay.php</b> at line <b>12`, `line 12 of src/pay.py`. Data
/// has to name it from the root on, or it can be a file of the person. It says
/// the least of all, so it is asked last.
pub(super) fn place_in_code(
    record: &TransactionRecord,
    response: &MessageRecord,
    answer: &Answer,
) -> Option<ScannerFinding> {
    static FILE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:\\?/|(?-u:\b)[A-Za-z]:\\{1,2})?[A-Za-z0-9_][A-Za-z0-9_./\\@+-]*\.(?:asp|cf[cm]|cr|cs|cshtml|erb|erl|exs?|fs|go|groovy|hs|java|jl|jsp|kt|lua|nim|php|phtml|pl|pm|py|rb|rs|scala|swift|ts|twig|vb|zig)(?-u:\b)")
            .expect("valid file")
    });
    static BEHIND: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^:\d{1,6}\b|^(?:\W*(?:(?:around|at|in|near|on|the)\W+){0,3}|[^.]{0,60}?, )[Ll]ine(?: ?[Nn]umber)?\W{1,6}[1-9]\d{0,5}\b")
            .expect("valid line")
    });
    static BEFORE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b[Ll]ine\W{1,4}\d{1,6}\W{1,3}(?:in|of)\W{1,4}(?:file\W{1,3})?$")
            .expect("valid line")
    });
    static HOST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^/?(?:[\w-]+\.){2,}(?:cr|pl|pm|py|rs)$").expect("valid host")
    });
    static PORT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^:(?:80|443|\d{4,5})\b").expect("valid port"));
    // What a reader sees of it.
    static MARKUP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<[^<>]*>|&#?\w{1,8};|\s+").expect("valid markup"));
    let body = &response.body_preview;
    let page = is_html_page_response(response);
    if answer.is_of_others() || !page && !body.trim_start().starts_with(['{', '[']) {
        return None;
    }
    let near = |from: usize, to: usize| {
        let from = previous_char_boundary(body, from);
        let to = next_char_boundary(body, to.min(body.len()));
        MARKUP.replace_all(&body[from..to], " ")
    };
    let file = FILE.find_iter(body).take(50).find(|file| {
        let (name, before) = (file.as_str(), &body[..file.start()]);
        // `.pl`, `.rs` and `.py` end the name of a host too: it has no folder,
        // and a port, a mail or a phone number stands beside it.
        let bare = !name[1..].contains(['/', '\\']);
        let is_of_a_host = name.starts_with("www.")
            || before.ends_with(":/")
            || (page && before.ends_with(['/', '@']))
            || (bare
                && (name.contains('@')
                    || HOST.is_match(name)
                    || PORT.is_match(&body[file.end()..])));
        let counts = !is_of_a_host
            && match page {
                // The scripts of the page are of the browser.
                true => !(name.ends_with(".ts") && answer.is_quoted(file.range())),
                // With 422 a file that the person sent is refused.
                false => {
                    let is_whole = name.starts_with(['/', '\\']) || name[1..].starts_with(':');
                    is_whole
                        && record.status != Some(422)
                        && !answer.is_quoted_or_data(file.range())
                }
            };
        counts
            && (BEHIND.is_match(&near(file.end(), file.end() + 400))
                || BEFORE.is_match(&near(file.start().saturating_sub(200), file.start())))
            && !answer.was_sent(name.trim_start_matches(['/', '\\']))
            && !answer.is_in_a_link(file.start())
    })?;
    let detail = format!(
        "HTTP {} names a file of the server's code and the line that failed.",
        record.status.unwrap_or(0)
    );
    let evidence = evidence_window(body, file.start(), file.len(), 0, 80);
    let evidence = truncate_evidence(evidence.lines().next().unwrap_or(""), 160);
    let mut finding = make_finding(record, MESSAGE, "error", PLACE, detail, evidence);
    let line = body[..file.start()].matches('\n').count() + response.headers.len() + 3;
    finding.location = Some(location_for_line(record, "response", line));
    Some(finding)
}

/// Whether the server says that it could not open a file, and the name of it is
/// a value of the request: whoever sends it can try others.
pub(super) fn named_by_the_request(
    record: &TransactionRecord,
    body: &str,
    at: usize,
) -> Option<String> {
    let error = evidence_window(body, at, 0, 0, 600);
    let opens = [
        "failed to open stream",
        "Failed opening",
        "No such file",
        "no such file",
    ];
    if !opens.iter().any(|words| error.contains(words)) {
        return None;
    }
    let request = record.original_request.as_ref().unwrap_or(&record.request);
    values(&record.path, request)
        .into_iter()
        .find(|(_, value)| value.len() >= 3 && error.contains(value.as_str()))
        .map(|(name, _)| {
            format!(
                " The value of {} in the request is in the path that the server tried to open: \
                 another one can open another file.",
                truncate_evidence(&name, 60)
            )
        })
}

/// Whether a text is only a part of what a database says, as in the list of a
/// firewall or of a scanner: MySQL always names its manual, and a state of SQL
/// is followed by what it means.
fn is_a_part(text: &str, after: &str) -> bool {
    match text {
        _ if text == SQL_ERRORS[0] => !after.starts_with("; check the manual"),
        "SQLSTATE[42" | "SQLSTATE[HY" => !after
            .split_once(']')
            .is_some_and(|(state, says)| state.len() == 3 && says.starts_with([':', ' '])),
        _ => false,
    }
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
pub(super) mod tests {
    use super::*;
    use crate::scanner::{scan_transaction, ScannerConfig};
    use serde_json::json;

    pub(in crate::scanner) fn record(
        status: u16,
        path: &str,
        kind: &str,
        body: &str,
    ) -> TransactionRecord {
        let answer = json!({
            "headers": [{ "name": "Content-Type", "value": kind }],
            "body_preview": body, "content_type": kind,
        });
        TransactionRecord::http(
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
        )
    }

    fn found(status: u16, path: &str, kind: &str, body: &str) -> Vec<ScannerFinding> {
        let mut config = ScannerConfig::default();
        for (rule, on) in &mut config.rules {
            *on = rule == "error";
        }
        scan_transaction(&record(status, path, kind, body), &config)
    }

    pub(in crate::scanner) fn listed(
        status: u16,
        path: &str,
        kind: &str,
        body: &str,
    ) -> Vec<(String, Severity)> {
        found(status, path, kind, body)
            .into_iter()
            .map(|it| (it.title, it.severity))
            .collect()
    }

    /// The text with letters of two to four bytes before it, after it and at
    /// some places in it.
    pub(in crate::scanner) fn with_letters(body: &str) -> Vec<String> {
        const LETTERS: &str = "가🙂\u{3000}\u{a0}";
        let mut places: Vec<_> = body.char_indices().map(|(at, _)| at).collect();
        places.push(body.len());
        let step = (places.len() / 12).max(1);
        let mut texts: Vec<_> = places
            .iter()
            .step_by(step)
            .map(|at| format!("{}{LETTERS}{}", &body[..*at], &body[*at..]))
            .collect();
        texts.push(format!("{LETTERS}{body}{LETTERS}"));
        texts
    }

    pub(in crate::scanner) const HTML: &str = "text/html; charset=utf-8";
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
    fn a_link_to_an_article_about_an_error_is_none() {
        let links = [
            "SQLSTATE[HY000] [2002] Connection refused",
            "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version",
            "ORA-00933: SQL command not properly ended",
        ];
        for text in links {
            for page in [
                format!("<h1>Not here</h1><ul><li><a href=\"/kb/7\">{text}</a></li><li><a href=\"/kb/8\">Refunds</a></li></ul>"),
                format!("<nav><ul><li>{text}</li></ul></nav><p>Not here</p>"),
            ] {
                assert_eq!(listed(404, "/kb/old", HTML, &page), [], "{page}");
            }
            // A menu that the query of this request fills has its error.
            let menu = format!("<nav><ul>{text}</ul></nav><h1>Shop</h1>");
            for (status, path) in [
                (500, "/shop?cat=1%27"),
                (200, "/shop?cat=1%27"),
                (500, "/shop"),
            ] {
                assert_eq!(
                    listed(status, path, HTML, &menu).len(),
                    1,
                    "{status} {path}"
                );
            }
            assert_eq!(listed(200, "/shop", HTML, &menu), [], "{menu}");
            // Beside one it is the page's own.
            let page = format!("<h1>Error</h1><pre>{text}</pre><a href=\"/\">Back</a>");
            assert_eq!(listed(500, "/kb/old", HTML, &page).len(), 1, "{page}");
            let page = format!(
                "<a name=\"top\"><h1>Error</h1>{}<pre>{text}</pre><a href=\"/\">Back</a>",
                "<p>It failed.</p>".repeat(40)
            );
            assert_eq!(listed(500, "/kb/old", HTML, &page).len(), 1, "{page}");
        }
    }

    #[test]
    fn a_page_that_names_the_syntax_of_sql_has_no_error_of_a_database() {
        for text in [
            "Your request looked like an attack (SQL syntax).",
            "Blocked: the value has SQL syntax in it. Ray 7f3a",
        ] {
            let page = format!("<h1>Blocked</h1><p>{text}</p>");
            assert_eq!(listed(403, "/?q=%27", HTML, &page), [], "{text}");
        }
        for text in [
            "Invalid SQL syntax",
            "SQL syntax error",
            "Bad SQL syntax near q",
        ] {
            let found = listed(500, "/?q=a", HTML, &format!("<p>{text}</p>"));
            assert_eq!(found.len(), 1, "{text}");
        }
    }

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

    #[test]
    fn a_database_is_told_by_its_message_or_by_the_object_of_its_driver() {
        for error in [
            "Code: 60. DB::Exception: Table shop.orders_old does not exist. (UNKNOWN_TABLE)",
            "ORA-01722: invalid number",
            "relation \"orders_old\" does not exist",
            "ERROR: column o.total does not exist",
            "Unknown column 'o.total' in 'field list'",
            "Table 'shop.orders_old' doesn't exist",
            "SQLSTATE[23000]: Integrity constraint violation: 1062 Duplicate entry '7' for key 'PRIMARY'",
            "Msg 207, Level 16, State 1, Line 1 Invalid column name 'total'.",
            "DBD::Pg::st execute failed: ERROR",
            "no such column: o.total",
            "invalid input syntax for type integer: \"7a\"",
            "Conversion failed when converting the varchar value '7a' to data type int.",
            "SequelizeDatabaseError: x",
            "org.hibernate.exception.SQLGrammarException: x",
            "PG::UndefinedTable: ERROR",
            "sqlalchemy.exc.DataError: x",
            "[Microsoft][ODBC Microsoft Access Driver] Too few parameters. Expected 1.",
            "SQL compilation error: Object 'ORDERS' does not exist or not authorized.",
            // A value that a table does not take, and a sign-in that failed.
            "duplicate key value violates unique constraint \"orders_pkey\"",
            "null value in column \"total\" of relation \"orders\" violates not-null constraint",
            "Duplicate entry 'x' for key 'users.name'",
            "Cannot add or update a child row: a foreign key constraint fails (`shop`.`lines`)",
            "Violation of PRIMARY KEY constraint 'PK_Orders'. Cannot insert duplicate key",
            "UNIQUE constraint failed: orders.number",
            "E11000 duplicate key error collection: shop.users index: name_1",
            "Arithmetic overflow error converting expression to data type int.",
            "Access denied for user 'shop'@'192.0.2.7' (using password: YES)",
            "password authentication failed for user \"shop\"",
            // Of the engines for reports.
            "Syntax error: Expected end of input but got identifier \"x\" at [1:15]",
            "line 1:8: Column 'totl' cannot be resolved",
            "line 1:0: mismatched input 'x'. Expecting: 'SELECT'",
        ] {
            let data = json!({ "rows": [], "error": error }).to_string();
            let page = error.replace('"', "&quot;").replace('\'', "&#039;");
            let page = format!("<h1>Orders</h1><p>{page}</p>");
            for (status, path, kind, body) in [
                (200, "/orders/7", JSON, data.as_str()),
                (200, "/orders?id=7%27", HTML, &page),
                (500, "/orders/7", JSON, &data),
                (500, "/orders/7", "text/plain", error),
            ] {
                let found = listed(status, path, kind, body);
                assert_eq!(found.len(), 1, "{status} {body}: {found:?}");
                assert_eq!(found[0].1, Severity::Medium, "{status} {body}: {found:?}");
            }
            let quoted = json!({ "answer": format!("Look at the log. It says `{error}`.") });
            assert_eq!(listed(200, "/chat/7", JSON, &quoted.to_string()), [], "{error}");
            assert_eq!(listed(200, "/blog/7", HTML, &page), [], "{error}");
        }
        for body in [
            r#"{"error":{"severity":"ERROR","code":"42703","position":"8","file":"parse_relation.c","line":"3716","routine":"errorMissingColumn"}}"#,
            r#"{"cause":{"code": "ER_BAD_FIELD_ERROR", "errno": 1054}}"#,
        ] {
            assert_eq!(
                listed(200, "/orders/7", JSON, body),
                [(DATABASE.into(), Severity::Medium)],
                "{body}"
            );
        }
        // The address of the route is no message with a place to fill in.
        for body in [
            r#"{"error":"ORA-01722: invalid number","route":"/orders/{id}","next":"/orders/{id}/lines"}"#,
            r#"{"error":"ORA-01722: invalid number","query":"No order {id}"}"#,
        ] {
            assert_eq!(listed(200, "/orders/7", JSON, body).len(), 1, "{body}");
        }
        for body in [
            r#"{"error":"Column 'Total' does not exist in your file"}"#,
            r#"{"error":"The column \"Total\" does not exist."}"#,
            r#"{"error":"Table 4 doesn't exist"}"#,
            r#"{"error":"Order ORA-12 is closed"}"#,
            r#"{"error":"In relation to order 7: it does not exist"}"#,
            r#"{"error":"The relation \"friend\" does not exist between ann and bob"}"#,
            r#"{"error":"column \"Total\" does not exist in sheet \"May\""}"#,
            r#"{"error":"Duplicate entry for order 7"}"#,
            r#"{"error":"Access denied for user 'ann'"}"#,
            r#"{"error":"Password authentication failed for user ann"}"#,
            r#"{"error":"Your order violates the constraint \"one lamp\""}"#,
            r#"{"error":"You see it at [1:15] of the film"}"#,
            r#"{"file":"plan.c","line":"7","routine":7}"#,
            r#"{"code":"ER_VISIT","name":"Emergency room"}"#,
        ] {
            assert_eq!(listed(400, "/orders/7", JSON, body), [], "{body}");
        }
    }

    #[test]
    fn a_class_of_the_app_that_an_answer_names_is_a_hint() {
        let (java, net, go) = (
            "Java class name in response",
            ".NET class name in response",
            "Go type name in response",
        );
        for (error, title) in [
            ("Cannot construct instance of `com.example.shop.Order` (although at least one Creator exists)", java),
            ("Unrecognized field \"x\" (class com.example.shop.Order), not marked as ignorable", java),
            ("Failed to convert value of type 'java.lang.String' to required type 'com.example.shop.Color'", java),
            ("Could not resolve type id 'x' as a subtype of `com.example.shop.Shape`", java),
            ("The JSON value could not be converted to Shop.Models.Color. Path: $.color", net),
            ("The JSON value could not be converted to System.Nullable`1[Shop.Models.Color]. Path: $", net),
            ("Error converting value \"x\" to type 'Shop.Models.Color'. Path 'color', line 1", net),
            ("Field 'id' is required for type with serial name 'com.example.shop.Order', but it was missing", java),
            ("json: cannot unmarshal string into Go struct field OrderRequest.quantity of type int", go),
            ("json: cannot unmarshal array into Go value of type shop.Order", go),
        ] {
            let body = json!({ "status": 400, "message": error }).to_string();
            assert_eq!(listed(400, "/orders", JSON, &body), [(title.into(), Severity::Low)], "{error}");
        }
        // Of the language itself, and words that are near.
        for error in [
            "Failed to convert value of type 'java.lang.String' to required type 'java.lang.Long'",
            "The JSON value could not be converted to System.Int32. Path: $.id",
            "The file could not be converted to PDF.",
            "Unknown event com.example.order.created",
            "json: cannot unmarshal string into Go value of type int",
        ] {
            let body = json!({ "status": 400, "message": error }).to_string();
            assert_eq!(listed(400, "/orders", JSON, &body), [], "{error}");
        }
    }

    #[test]
    fn the_name_of_an_exception_is_of_a_class_with_what_it_says() {
        for body in [
            r#"{"error":"IllegalStateException"}"#,
            r#"{"error":"InvalidQueryException: x"}"#,
            r#"{"type":"com.example.shop.NoStockException"}"#,
            r#"{"error":"An exception: none is due"}"#,
            r#"{"error":"See System.Exception for more"}"#,
        ] {
            assert_eq!(listed(400, "/orders/7", JSON, body), [], "{body}");
        }
        let post =
            json!({ "id": 7, "body": "I get java.lang.IllegalStateException: x" }).to_string();
        assert_eq!(listed(200, "/posts/7", JSON, &post), []);
    }

    // Whatever the framework: its page names the file that failed.
    #[test]
    fn a_page_of_an_error_that_names_a_file_and_its_line_is_told_by_them() {
        for body in [
            "<p><b>APPPATH/Controllers/Pay.php</b> at line <b>12</b></p>",
            "<h4>File <cite>\"/srv/shop/views.py\"</cite>, line <em class=\"line\">12</em>, in <code>pay</code></h4>",
            "<li><strong>file:</strong> <code>app.rb</code></li><li><strong>line:</strong> 12</li>",
            "<code>/srv/shop/app.rb</code>: in <code>call</code>, line 12</p>",
            "<em>Error</em>: no cart in <em>Shop\\Pay-&gt;view()</em> (line <em>12</em> of <em>modules/shop/src/Pay.php</em>).",
            "<td>File:</td><td>com/example/shop/Pay.java</td></tr><tr><td>Line number:</td><td>12</td>",
            "<div class=\"path\">server/pay.ts:12</div>",
            "<p>src/pay.zig:12:10: no cart</p>",
        ] {
            let page = format!("<!DOCTYPE html><html><h1>It failed</h1>{body}</html>");
            let found = listed(500, "/pay", HTML, &page);
            assert_eq!(found, [("Source file and line in response".to_string(), Severity::Low)], "{body}");
            assert_eq!(listed(200, "/pay", HTML, &page), [], "{body}");
            let link = format!("<h1>Not here</h1><a href=\"/kb/7\">{body}</a>");
            assert_eq!(listed(404, "/old", HTML, &link), [], "{link}");
        }
        for body in [
            r#"{"error":{"message":"x","file":"/srv/shop/src/Pay.php","line":12}}"#,
            r#"{"error":"x","file":"\/srv\/shop\/src\/pay.py","line":12}"#,
            r#"{"error":"x at C:\\shop\\Pay.vb, line 12"}"#,
        ] {
            assert_eq!(
                listed(500, "/pay", JSON, body),
                [("Source file and line in response".into(), Severity::Low)],
                "{body}"
            );
        }
        for body in [
            "<p>The page /pay.php was not found. Our help line: 12345</p>",
            "<p>See www.example.pl or call the line 600.</p>",
            "<p>Line 12 of your file is too long.</p>",
            "<p>order.php and the deadline 12 May</p>",
            "<p>Try /cart.php</p><p>Bus line 12 stops here</p>",
            "<p>Your request to /shop.php was blocked. Rule 942100, line 1</p>",
            // The ending of a file is that of a host in some countries.
            "<p>Could not connect to backend.example.pl:8443</p>",
            "<p>Could not connect to example.rs:443</p>",
            "<p>Write to help@example.py, line 22 123 45 67</p>",
            "<p>help.example.rs</p><p>Line: 0800 123</p>",
            "<script src=\"/_next/static/chunks/main.ts:1\"></script>",
        ] {
            assert_eq!(listed(404, "/pay.php", HTML, body), [], "{body}");
        }
        for host in [
            "api.example.pl",
            "api.example.rs",
            "example.py",
            "example.cr",
        ] {
            let body = json!({ "message": format!("request to https://{host}:8443/pay failed, reason: connect ECONNREFUSED") });
            assert_eq!(listed(502, "/pay", JSON, &body.to_string()), [], "{body}");
        }
        let post =
            r#"{"title":"Nim","post":"I get Error: unhandled exception: no key [KeyError]"}"#;
        assert_eq!(listed(200, "/t/7", JSON, post), [], "{post}");
        for body in [
            r#"{"error":"syntax error","file":"pay.py","line":12}"#,
            r#"{"error":"line 12 of your file is too long"}"#,
            r#"{"errors":[{"path":"/src/main.py","line":12,"message":"E501 line too long"}]}"#,
        ] {
            assert_eq!(listed(422, "/check", JSON, body), [], "{body}");
        }
    }

    // It was printed before the page began, or where the page broke off.
    #[test]
    fn an_error_around_a_page_is_none_of_an_article() {
        let shell = "/srv/www/cgi-bin/list.sh: line 4: /srv/data: Is a directory\n";
        let node =
            "TypeError: x\n    at pay (/srv/app/a.js:1:2)\n    at next (/srv/app/b.js:3:4)\n";
        let java = "java.lang.NullPointerException: x\n\tat com.example.Shop.pay(Shop.java:15)\n\tat com.example.Shop.main(Shop.java:36)\n";
        let query = "SQLSTATE[42S22]: Column not found: 1054";
        let article = "<h1>Orders</h1><p>None yet.</p>";
        for (body, title) in [
            (format!("{shell}<html><body>{article}</body></html>"), "Shell error message in response"),
            (format!("<!DOCTYPE html>\n<HTML>{article}</HTML>\n{node}"), "Node.js stack trace in response"),
            (format!("<!doctype html><html><body>{article}<table><tr><td>Lamp</td><td>{query}"), DATABASE),
            (format!("<html><body>{article}<p>Total: {java}"), "Java stack trace in response"),
            // Nobody reads a comment.
            (format!("<html><!-- built today --><body>{article}<!--\n{java}--></body></html>"), "Java stack trace in response"),
            (format!("<html><body>{article}<!-- PHP Fatal error:  Uncaught Error: x in /srv/end.php:7\nStack trace:\n#0 {{main}} --></body></html>"), PHP_ERROR),
            (format!("<html><body><!-- error: {query} -->{article}<!-- /page --></body></html>"), DATABASE),
            (format!("<html>{article}</html>\nPHP Fatal error:  Uncaught Error: x in /srv/end.php:7\nStack trace:\n#0 {{main}}"), PHP_ERROR),
        ] {
            let found = listed(200, "/orders", HTML, &body);
            assert_eq!(found.len(), 1, "{body}: {found:?}");
            assert_eq!(found[0].0, title);
        }
        let php = "Fatal error: x in /srv/end.php on line 7\n";
        for text in [shell, node, java, query, php] {
            for body in [
                format!("<!doctype html><html><body>{article}<pre>{text}</pre></body></html>"),
                format!("<html><body>{article}<pre>{text}</pre>"),
                // `</p>` can be left out.
                format!("<html><title>Notes</title><h1>Errors</h1><p>We saw many.<p>If it says {text} then ask."),
                format!("{article}<pre>{text}</pre>"),
                format!(
                    "<!-- a page -->\n<html><body><pre>{text}</pre></body></html>\n<!-- 0.1 s -->"
                ),
            ] {
                assert_eq!(listed(200, "/blog", HTML, &body), [], "{body}");
            }
        }
        // What was kept of a long page ends anywhere.
        let mut long = record(200, "/blog", HTML, &format!("<html><p>a</p><pre>{node}"));
        let config = ScannerConfig::default();
        let traces = |it: &TransactionRecord| {
            let found = scan_transaction(it, &config);
            found.iter().filter(|it| it.category == "error").count()
        };
        assert_eq!(traces(&long), 1);
        long.response.as_mut().unwrap().preview_truncated = true;
        assert_eq!(traces(&long), 0);
    }

    #[test]
    fn a_trace_counts_as_a_list_as_an_object_and_as_markdown() {
        let lines = json!({ "error": "x", "trace": ["Traceback (most recent call last):", "  File \"/srv/a.py\", line 3, in q", "KeyError: 7"] });
        let thrown = json!({ "error": { "cause": null, "message": "x" } }).to_string()
            .replace("null,", r#"null,"stackTrace":[{"methodName":"pay","fileName":"Order.java","lineNumber":12,"className":"com.example.Order"}],"#);
        let frames = "** (KeyError) key :a not found\n    (shop 1.0.0) lib/shop/cart.ex:3: Shop.Cart.sum/1\n    (shop 1.0.0) lib/shop/page.ex:9: Shop.Page.show/2\n";
        let markdown = format!("# KeyError at GET /cart\n\nException:\n\n    {frames}");
        for (status, kind, body, title) in [
            (200, JSON, lines.to_string(), "Python traceback in response"),
            (
                500,
                JSON,
                lines.to_string(),
                "Python traceback in error response",
            ),
            (200, JSON, thrown.clone(), "Java stack trace in response"),
            (500, JSON, thrown, "Java stack trace in response"),
            (
                500,
                "text/markdown",
                markdown.clone(),
                "Elixir stack trace in response",
            ),
        ] {
            let found = listed(status, "/cart", kind, &body);
            assert_eq!(
                found,
                [(title.to_string(), Severity::Medium)],
                "{status} {body}"
            );
        }
        assert_eq!(listed(200, "/guide", "text/markdown", &markdown), []);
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

    /// What each language prints, in a short form.
    const PRINTED: &[(u16, &str, &str, &str)] = &[
        (500, JSON, r#"{"stack":"Http: closed\n    at Object.respondWith (ext:deno_http/01_http.js:328:21)\n    at async handle (file:///srv/shop/main.ts:27:7)"}"#, "Deno stack trace"),
        (500, "text/plain", "no cart\n   3: orders::pay\n             at ./src/orders.rs:4:21\n   4: orders::main\n             at ./src/orders.rs:20:13", "Rust stack trace"),
        (500, "text/plain", "TypeError: x\n    at /srv/shop/orders.js:4:22\n    at Array.map (<anonymous>)\n    at file:///srv/shop/bare.mjs:10:9", "Node.js stack trace"),
        (500, HTML, "<pre>TypeError: x<br> &nbsp; &nbsp;at /srv/shop/orders.js:4:22</pre>", "Node.js stack trace"),
        (200, "text/plain", "panic: x\n\ngoroutine 7 [running]:\nmain.show(0x1)\n\t/srv/app/main.go:12 +0x1d\n", "Go stack trace"),
        (500, "text/plain", "order 7\nmain.load\n\t/srv/shop/main.go:12\nmain.main\n\t/srv/shop/main.go:15", "Go stack trace"),
        (500, "text/plain", "a/order.rb:12:in `find'\na/orders.rb:7:in `show'", "Ruby stack trace"),
        (200, "text/plain", "(erb):4:in 'block in <main>': x\n\tfrom (erb):3:in '<main>'", "Ruby stack trace"),
        (500, JSON, r##"{"trace":"#0 \/srv\/a\/Order.php(12): find()\n#1 \/srv\/index.php(5): show()"}"##, "PHP stack trace"),
        (500, JSON, r#"{"trace":[{"file":"/srv/a/Order.php","line":7},{"file":"/srv/a/Api.php","line":9}]}"#, "PHP stack trace"),
        (200, JSON, r#"{"trace":[{"file":"/srv/a/Order.php","line":7,"function":"find"}]}"#, "PHP stack trace"),
        (500, JSON, r##"{"stack-trace":["#0 /srv/a/Order.php(12): find()"]}"##, "PHP stack trace"),
        (500, "text/plain", "1 exception(s):\nException #0 (Exception): no cart", "PHP stack trace"),
        (200, JSON, r#"{"errorMessage":"x","errorType":"KeyError","stackTrace":["  File \"/var/task/app.py\", line 7, in handler\n"]}"#, "Python traceback"),
        (200, JSON, r#"{"trace":"  + Exception Group Traceback (most recent call last):\n  |   File \"/srv/both.py\", line 6, in <module>\n"}"#, "Python traceback"),
        (200, "text/plain", " :trace [[shop.orders$pay invoke \"orders.clj\" 31]\n  [clojure.lang.AFn run \"AFn.java\" 22]]", "Java stack trace"),
        (200, "text/plain", "x\n\tat shop.orders$pay.invoke(orders.clj:31)\n\tat orders.run(orders.groovy:6)", "Java stack trace"),
        (200, "text/plain", "x\n\tat com.example.Shop.pay(Unknown Source)\n\tat com.example.Shop.main(Unknown Source)", "Java stack trace"),
        (200, "text/plain", "x\n   at Shop.Orders.Pay(String id)\n   at Shop.Program.Main(String[] args)", ".NET stack trace"),
        (200, JSON, r#"{"StackTrace":"   at Shop.Orders.Pay(String id)"}"#, ".NET stack trace"),
        (200, "text/xml", "<a:StackTrace>   at Shop.Orders.Pay(String id)&#xD;\n   at SyncInvokePay(Object , Object[] )</a:StackTrace>", ".NET stack trace"),
        (200, "text/plain", "x\n   위치: Shop.Orders.Pay(String id) 파일 C:\\src\\Orders.cs:줄 16", ".NET stack trace"),
        (500, "text/plain", "#0      List.[] (dart:core-patch/growable_array.dart:254:60)\n#1      pay (file:///srv/bin/orders.dart:12:47)", "Dart stack trace"),
        (500, "text/plain", "x (IndexError)\n  from cr1.cr:2:3 in 'pay'\n  from cr1.cr:4:1 in '__crystal_main'", "Crystal stack trace"),
        (200, "text/plain", "** (KeyError) x\n    (shop 0.1.0) lib/shop/orders.ex:12: Shop.Orders.pay/1\n    (stdlib) proc_lib.erl:249: :proc_lib.init/3", "Elixir stack trace"),
        (500, HTML, "<pre>{error,[{shop_orders,pay,1,[{file,&quot;src/shop_orders.erl&quot;},\n {line,12}]}]}</pre>", "Erlang stack trace"),
        (500, "text/plain", "Prelude.head: empty list\n  error, called at ./Shop/Orders.hs:139:48 in shop:Shop.Orders", "Haskell stack trace"),
        (200, "text/plain", "can't read \"total\": no such variable\n    while executing\n\"puts $total\"", "Tcl stack trace"),
        (500, "text/plain", "lua: orders.lua:9: attempt to index a nil value\nstack traceback:\n\torders.lua:9: in local 'pay'", "Lua stack trace"),
        (500, "text/plain", "thread 'main' panicked at src/main.rs:12:38:\nno cart", "Rust panic"),
        (500, JSON, r#"{"error":"called `Result::unwrap()` on an `Err` value: ParseIntError { kind: InvalidDigit }"}"#, "Rust panic"),
        (500, "text/plain", "orders/orders.swift:3: Fatal error: no cart for order 9", "Swift fatal error"),
        (500, "text/plain", "terminate called after throwing an instance of 'std::out_of_range'", "C++ exception"),
        (500, JSON, r#"{"error":"orders.lua:9: attempt to index a nil value"}"#, "Lua error message"),
        (500, JSON, r#"{"error":"runtime error: invalid memory address or nil pointer dereference"}"#, "Go error message"),
        (500, "text/plain", "Can't locate object method \"total\" at /srv/shop/method.pl line 5.\n", "Perl error message"),
        (500, "text/plain", "no cart at /srv/shop/Shop/Cart.pm line 5.\n", "Perl error message"),
        (500, "text/plain", "no cart at /srv/shop/orders.cgi line 5.\n", "Perl error message"),
        (200, "text/plain", "Orders\n/srv/cgi-bin/orders.sh: line 5: jq: command not found\n", "Shell error message"),
        (200, "text/plain", "Orders\n/srv/cgi-bin/orders.cgi: 6: jq: not found\n", "Shell error message"),
        (200, "text/plain", "awk: division by zero\n input record number 1, file \n", "Shell error message"),
        (500, "text/plain", "At C:\\shop\\orders.ps1:12 char:5\n    + FullyQualifiedErrorId : InvokeMethodOnNull", "PowerShell error message"),
        (200, "text/plain", "Error in pay(id) : object 'total' not found\nCalls: show -> pay\nExecution halted\n", "R error message"),
        (500, JSON, r#"{"error":"500 - Internal server error","message":"Error in pay(id): object 'total' not found\n"}"#, "R error message"),
        (500, JSON, r#"{"message":"ENOENT: no such file or directory, open '/srv/shop/orders.json'"}"#, "Node.js error message"),
        (500, JSON, r#"{"errno":-2,"code":"ENOENT","syscall":"open","path":"/srv/shop/orders.json"}"#, "Node.js error message"),
        (500, HTML, "<h1>Error</h1>undefined method `total' for nil:NilClass<hr>", "Ruby error message"),
        (404, JSON, r##"{"status":404,"exception":"#<ActionController::RoutingError: No route matches>"}"##, "Ruby error message"),
        (500, JSON, r#"{"exception":"org.springframework.dao.DataAccessException"}"#, "Java exception"),
        (500, JSON, r#"{"message":"x","cause0":"java.lang.IllegalStateException: x"}"#, "Java exception"),
        (500, JSON, r#"{"error":"com.example.driver.InvalidQueryException: no table old"}"#, "Java exception"),
        (400, "text/plain", "Failed: java.util.concurrent.TimeoutException: 30 s", "Java exception"),
        (500, JSON, r#"{"Message":"System.InvalidOperationException: Sequence contains no elements"}"#, ".NET exception"),
        (500, HTML, "<p>Microsoft.Data.Sql.OldException: x", ".NET exception"),
        (500, HTML, "<h2>HTTP ERROR 500 java.lang.NullPointerException</h2>", "Java exception"),
        (500, "text/xml", "<faultstring>java.lang.NullPointerException</faultstring>", "Java exception"),
        (200, JSON, r#"{"errors":[{"extensions":{"internal":{"error":{"exec_status":"FatalError"}}}}]}"#, "SQL error message"),
        (500, "text/plain", "ERROR: KeyError: key \"id\" not found\nStacktrace:\n [1] pay(id::Int64)\n   @ Main /srv/shop/pay.jl:12\n", "Julia stack trace"),
        (500, JSON, r#"{"errors":"2 validation errors for Settings\ndatabase_url\n  Field required [type=missing, input_value={'jwt_key': 'made-up...'}]"}"#, "Python error message"),
        (404, "text/plain", "pay.search: SIGNATURE (parameter names) MISMATCH\n\n  DAD name: shop\n  PROCEDURE  : pay.search\n", "Oracle PL/SQL error message"),
        (500, "text/plain", "/srv/shop/pay.nim(7) pay\nError: unhandled exception: key not found: id [KeyError]\n", "Nim stack trace"),
        (500, "text/plain", "thread 4821 panic: index out of bounds: index 3, len 3\n/srv/pay.zig:12:10: 0x10a4f3 in pay (shop)\n", "Zig stack trace"),
        // A line without a frame is a message.
        (500, "text/plain", "Error: unhandled exception: no such order [ValueError]", "Nim error message"),
        (500, "text/plain", "thread 4821 panic: index out of bounds: index 3, len 3\n", "Zig panic"),
        (500, "text/plain", "error while executing at wasm backtrace:\n    0:  0x1a2b - shop.wasm!shop::pay\n", "WebAssembly trap"),
        (500, HTML, "<h1>500 SAP Internal Server Error</h1>x (termination: RABAX_STATE)", "ABAP error message"),
        (500, HTML, "<body>DFHAC2206 10:15:30 Transaction PAY1 failed with abend AEI0.", "CICS error message"),
        (404, "text/plain", "RESTEASY003210: Could not find resource for full path: https://www.example.com/none", "Java error message"),
        (500, HTML, "<h2>HTTP ERROR 500 java.lang.IllegalStateException: no cart</h2>", "Java exception"),
        (200, HTML, "<br />\n<b>Notice</b>:  Undefined index: id in <b>/srv/shop/orders.inc</b> on line <b>12</b><br />", "PHP error message"),
        (200, HTML, "<br />\n<b>Warning</b>:  Undefined variable $a in <b>/srv/view.php(44) : eval()'d code</b> on line <b>3</b><br />", "PHP error message"),
        (200, HTML, "<b>Fatal error</b>:  Uncaught Error: x in /srv/shop/Database.php:27\nStack trace:\n#0 {main}\n  thrown in <b>/srv", "PHP error message"),
        (500, HTML, "<b>Parse error</b>:  x, unexpected token in <b>/srv/shop/orders.php</b> on line <b>31</b><br />", "PHP error message"),
        (200, HTML, "\nParse error: x, unexpected end of file in /srv/shop/orders.php on line 31\n", "PHP error message"),
        (200, JSON, "\nWarning: Undefined array key \"id\" in /srv/shop/orders.php on line 12\n{\"id\":null}", "PHP error message"),
        (500, HTML, " <font face=\"Arial\" size=2>\n<p>ADODB.Field </font> <font face=\"Arial\" size=2>error '800a0bcd'</font>", "Classic ASP error"),
        (500, JSON, r#"{"code":"ER_X","sqlState":"42S22","sqlMessage":"Unknown column 'x'"}"#, "SQL error message"),
        (200, JSON, r#"{"errors":[{"extensions":{"internal":{"statement":"SELECT 1"}}}]}"#, "SQL error message"),
        (200, JSON, r#"{"error":"ORA-01722: invalid number"}"#, "SQL error message"),
        (500, "text/plain", "Code: 60. DB::Exception: Table shop.old does not exist.", "SQL error message"),
        (500, JSON, r#"{"error":"SQLSTATE[23000]: Integrity constraint violation: 1062"}"#, "SQL error message"),
        (500, JSON, r#"{"error":"Unknown column 'o.total' in 'field list'"}"#, "SQL error message"),
        (500, HTML, "<p>Table &#039;shop.old&#039; doesn&#039;t exist</p>", "SQL error message"),
        (500, JSON, r#"{"error":"relation \"old\" does not exist"}"#, "SQL error message"),
        (500, JSON, r#"{"error":"column o.total does not exist"}"#, "SQL error message"),
        (500, "text/plain", "Msg 207, Level 16, State 1, Line 1\nInvalid column name 'total'.", "SQL error message"),
        (500, "text/plain", "DBD::SQLite::db prepare failed: x", "SQL error message"),
        (200, JSON, r#"{"code":"42703","file":"parse_relation.c","line":"3716","routine":"errorMissingColumn"}"#, "SQL error message"),
        (200, JSON, r#"{"code":"ER_NO_SUCH_TABLE","errno":1146}"#, "SQL error message"),
        (500, JSON, r#"{"error":"Duplicate entry 'x' for key 'users.name'"}"#, "SQL error message"),
        (500, JSON, r#"{"error":"Access denied for user 'shop'@'192.0.2.7' (using password: YES)"}"#, "SQL error message"),
        (500, JSON, r#"{"error":"password authentication failed for user \"shop\""}"#, "SQL error message"),
        (500, JSON, r#"{"error":"a value violates not-null constraint"}"#, "SQL error message"),
        (400, JSON, r#"{"error":"Syntax error: Unexpected end of script at [1:15]"}"#, "SQL error message"),
        (400, JSON, r#"{"error":"line 1:8: Column 'totl' cannot be resolved"}"#, "SQL error message"),
        (400, JSON, r#"{"error":"Field 'id' is required for type with serial name 'com.example.shop.Order'"}"#, "Java class name"),
        (400, JSON, r#"{"error":"json: cannot unmarshal string into Go struct field Order.quantity of type int"}"#, "Go type name"),
        (200, JSON, r#"{"error":{"cause":null,"stackTrace":[{"methodName":"pay","className":"com.example.Order"}]}}"#, "Java stack trace"),
        (400, JSON, r#"{"message":"Cannot construct instance of `com.example.shop.Order`"}"#, "Java class name"),
        (400, JSON, r#"{"message":"Cannot deserialize value of type `com.example.shop.Color` from String"}"#, "Java class name"),
        (400, JSON, r#"{"message":"Could not resolve type id 'x' as a subtype of `com.example.shop.Shape`"}"#, "Java class name"),
        (400, JSON, r#"{"message":"Unrecognized field \"x\" (class com.example.shop.Order), not marked"}"#, "Java class name"),
        (400, JSON, r#"{"message":"Failed to convert 'x' to required type 'com.example.shop.Color'"}"#, "Java class name"),
        (400, JSON, r#"{"message":"The JSON value could not be converted to Shop.Models.Color. Path: $.color"}"#, ".NET class name"),
        (400, JSON, r#"{"message":"Error converting value \"x\" to type 'Shop.Models.Color'. Path 'color'"}"#, ".NET class name"),
    ];

    #[test]
    fn each_language_is_named_by_what_it_prints() {
        for (status, kind, body, title) in PRINTED {
            let found: Vec<_> = (listed(*status, "/orders/7", kind, body).into_iter())
                .map(|it| it.0)
                .collect();
            let ends = [" in response", " in error response"].map(|end| format!("{title}{end}"));
            assert!(
                found.len() == 1 && ends.contains(&found[0]),
                "{title} {body}: {found:?}"
            );
            // A forum and an assistant show the same.
            let post = json!({ "id": 7, "author": "ann", "body": format!("It says:\n\n```\n{body}\n```") });
            let post = listed(200, "/api/posts/7", JSON, &post.to_string());
            assert!(post.is_empty(), "{body}: {post:?}");
        }
        for print in PRINTS.iter() {
            assert!(
                PRINTED.iter().any(|row| print.form.is_match(row.2)),
                "no test of {} {}",
                print.title,
                print.form.as_str()
            );
        }
    }

    #[test]
    fn words_that_a_language_prints_too_are_no_error() {
        for (status, kind, body) in [
            (
                500,
                "text/plain",
                "    at Array.map (<anonymous>)\n    at f (https://example.com/a.js:1:2)",
            ),
            (
                500,
                "text/plain",
                "main.go:12 is too long, and so is /srv/main.go:13",
            ),
            (500, "text/plain", "see a/order.rb:12:in `find'"),
            // An import and a filter that say what the person got wrong.
            (400, JSON, r#"{"message":"line 1:8: Column 3 is empty"}"#),
            (400, JSON, r#"{"message":"CSV error: column user.email does not exist"}"#),
            (400, JSON, r#"{"message":"Syntax error: expected a number at [1:3]"}"#),
            (400, JSON, r#"{"message":"violates check constraint: must be 1 to 5"}"#),
            (400, JSON, r#"{"message":"Msg 1, Level 2, State 3"}"#),
            (400, JSON, r#"{"message":"a.docx could not be converted to Adobe.PDF"}"#),
            (500, "text/plain", "see lib/order.ex:12: a note"),
            (500, "text/plain", "#0 /srv/a/Order.php(12): find()"),
            (
                500,
                "text/plain",
                "The crowd panicked at noon, src/main.rs did not",
            ),
            (
                500,
                "text/plain",
                "Our service was terminated. Call at 5 in the evening.",
            ),
            (500, "text/plain", "It stopped while executing your order."),
            (
                200,
                "text/plain",
                "orders.lua:9 has the total, setup.sh: line by line",
            ),
            (
                200,
                "text/plain",
                "Meet at /shop/a.pl line, then at the line 5.",
            ),
            (200, "text/plain", "Execution halted at the border."),
            // The messages of a database, as its source has them.
            (
                200,
                "text/plain",
                "eng \"Access denied for user '%-.48s'@'%-.64s'\"\neng \"Duplicate entry '%-.192s' for key %d\"",
            ),
            (200, JSON, r#"{"42S22":"Unknown column '%s' in 'field list'"}"#),
            (
                200,
                "text/plain",
                "The voice changes at line 12, where the warning: \"wake her\" is on line 14.",
            ),
            (
                500,
                JSON,
                r#"{"message":"Warning: order 7 is locked. The invoice has an error on line 3."}"#,
            ),
            (500, JSON, r#"{"message":"undefined method of payment"}"#),
            (
                500,
                JSON,
                r#"{"exception":"none","cause":"com.example.Order"}"#,
            ),
            (500, JSON, r#"{"error":"runtime error: please call us"}"#),
            (
                400,
                JSON,
                r#"{"error":"ENOENT: no such file or directory, open 'orders.json'"}"#,
            ),
            (404, HTML, "<h2>HTTP ERROR 404 Not Found</h2>"),
            (
                200,
                HTML,
                "<p>The manual: <b>Warning</b>: x in <b>/srv/a.php</b> on line <b>12</b></p>",
            ),
            (
                200,
                HTML,
                "<p>PHP says: Warning: x in /srv/a.php on line 12</p>",
            ),
        ] {
            let found = listed(status, "/orders/7", kind, body);
            assert!(found.is_empty(), "{status} {body}: {found:?}");
        }
    }

    #[test]
    fn letters_of_more_than_one_byte_cut_no_text() {
        for (status, kind, body, _) in PRINTED {
            for body in with_letters(body) {
                listed(*status, "/orders/7", kind, &body);
            }
        }
    }

    // The arguments of a call and the rows beside an error hold passwords.
    #[test]
    fn a_finding_of_a_trace_does_not_hold_the_password_beside_it() {
        let secret = concat!("s3cr3t", "-Pa55w0rd");
        for (status, kind, body) in [
            (500, "text/plain", format!("#0 /srv/a/Db.php(12): PDO->__construct('mysql:host=db', 'root', '{secret}')\n#1 /srv/index.php(5): show()")),
            (200, HTML, format!("<b>Fatal error</b>:  Uncaught Error: x in /srv/shop/Database.php:27\nStack trace:\n#0 /srv/a/Db.php(12): PDO-&gt;__construct('{secret}')")),
            (500, "text/plain", format!("goroutine 7 [running]:\nmain.open({{0x1, \"{secret}\"}})\n\t/srv/app/main.go:12 +0x1d\n")),
            (500, "text/plain", format!("x\n   at Shop.Db.Open(String s) in C:\\a\\Db.cs:line 3\npassword={secret}")),
            (500, HTML, format!("<b> Exception Details: </b>System.Exception: x<br><b> Source Error: </b><pre>password=\"{secret}\"</pre>")),
            (500, HTML, format!("<title>x // Werkzeug Debugger</title><script>EVALEX = true, SECRET = \"{secret}\"")),
            (200, HTML, format!("<script>phpdebugbar.addDataSet({{\"__meta\":{{\"id\":\"X1\",\"datetime\":\"2026-12-29 10:00:00\",\"utime\":1,\"method\":\"GET\",\"uri\":\"/\"}},\"session\":\"{secret}\"")),
            (200, HTML, format!("<a href=\"Trace.axd?clear=1\" class=\"link\">clear current trace</a><table><tr><td>Cookie</td><td>{secret}")),
        ] {
            let found = found(status, "/orders/7", kind, &body);
            assert_eq!(found.len(), 1, "{body}: {found:?}");
            let all = format!("{} {}", found[0].evidence, found[0].detail);
            assert!(!all.contains(secret), "{all}");
        }
    }

    // `../` and a name of a file that come back in an error of a file say that
    // the server opens what the request names.
    #[test]
    fn a_file_that_the_request_names_makes_an_error_weigh_more() {
        let error = |name: &str| {
            format!("\nWarning: include(pages/{name}.php): failed to open stream: No such file or directory in /srv/shop/index.php on line 8\n")
        };
        let of = |path: &str, body: &str| {
            let found = found(200, path, "text/plain", body);
            assert_eq!(found.len(), 1, "{path}");
            (
                found[0].severity.clone(),
                found[0].detail.contains("The value of page"),
            )
        };
        let named = of("/index.php?page=orders", &error("orders"));
        assert_eq!(named, (Severity::Medium, true));
        let not = of("/index.php?page=orders", &error("other"));
        assert_eq!(not, (Severity::Low, false));
        let node =
            r#"{"message":"ENOENT: no such file or directory, open '/srv/shop/orders.json'"}"#;
        let found = found(500, "/file?page=orders", JSON, node);
        assert_eq!(found[0].severity, Severity::Medium);
    }
}
