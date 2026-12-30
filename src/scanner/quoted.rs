//! Whether an answer says a text of itself or only shows what somebody else
//! wrote. A forum, an assistant, a search in logs, a host of code and the
//! description of an API are full of traces and of source code, and nothing
//! failed there. What tells them is where a text stands, never its words.

use std::{
    cell::{Cell, OnceCell},
    ops::Range,
    sync::LazyLock,
};

use aho_corasick::AhoCorasick;

use super::{
    contains_ascii_ci, element_spans, is_api_description, is_html_page_response,
    javascript_or_css_response, next_char_boundary, percent_decode, previous_char_boundary,
    response_mime_essence, MOST_SEARCHED,
};
use crate::model::{MessageRecord, TransactionRecord};

/// Hosts whose business is other people's code, questions and logs.
const HOSTS: &[&str] = &[
    "bitbucket.org",
    "cdnjs.cloudflare.com",
    "codeberg.org",
    "codepen.io",
    "codesandbox.io",
    "crates.io",
    "esm.sh",
    "gist.github.com",
    "gitee.com",
    "github.com",
    "githubusercontent.com",
    "gitlab.com",
    "googlesource.com",
    "huggingface.co",
    "jsdelivr.net",
    "kernel.org",
    "maven.org",
    "npmjs.org",
    "packagist.org",
    "pastebin.com",
    // These run the code that a visitor wrote.
    "play.golang.org",
    "play.rust-lang.org",
    "pypi.org",
    "pythonhosted.org",
    "rubygems.org",
    "sentry.io",
    "sourceforge.net",
    "stackblitz.com",
    "stackexchange.com",
    "stackoverflow.com",
    "unpkg.com",
];

/// What such a host is called where a company runs its own.
const HOST_LABELS: &[&str] = &[
    "cgit", "gist", "git", "gitea", "gitlab", "gogs", "grafana", "jenkins", "kibana", "paste",
    "pastebin", "sentry",
];

/// Paths under which GitLab, Gitea, cgit and gitweb, the API of a code host
/// and a copy of a package registry give a file as it is, and Jenkins the log
/// of a build.
const PATHS: &[&str] = &[
    "/-/raw/",
    "/-/blob/",
    "/raw/branch/",
    "/raw/commit/",
    "/raw/tag/",
    "/src/branch/",
    "/src/commit/",
    "/src/tag/",
    "/api/v1/repos/",
    "/api/v3/repos/",
    "/repository/files/",
    "/_apis/git/",
    "/node_modules/",
    "/maven2/",
    "/cgit/",
    "a=blob_plain",
    "/consoletext",
];

/// Fields of JSON under which everything is somebody's text or an example:
/// Discourse, a package registry, and OpenAPI. Then those of a search in
/// Elasticsearch or Splunk, which has data of others.
const OF_OTHERS: &[&str] = &[
    "body_markdown",
    "bodytext",
    "cooked",
    "example",
    "examples",
    "options",
    "readme",
    "sample",
    "samples",
    "translatedtext",
    "translation",
    "translations",
];
const FOUND: &[&str] = &["_raw", "_source", "hits"];

/// Fields with a text that a person wrote, unless the object is an answer or
/// an error itself, as `{"code":500,"description":…}` is.
const PROSE: &[&str] = &[
    "answer",
    "body",
    "body_html",
    "completion",
    "description",
    "insert",
    "prompt",
    "question",
    "summary",
    "title",
];

/// The same, where the object names who wrote it, or is one of many with the
/// time of each, as the lines of a log are.
const PROSE_OF_A_WRITER: &[&str] = &[
    "comment",
    "content",
    "line",
    "log",
    "message",
    "msg",
    "note",
    "text",
    "textpayload",
];
const WRITERS: &[&str] = &[
    "author",
    "author_id",
    "created_by",
    "creator",
    "reporter",
    "sender",
];
/// Who it is of. An answer to a sign-in names the user too, so it takes an ID
/// beside it, or a list.
const USERS: &[&str] = &["by", "owner", "user", "user_id", "username"];
/// Who speaks, in a conversation with an assistant.
const ROLES: &[&str] = &["assistant", "developer", "model", "system", "tool", "user"];
/// What a thing that is kept is found by, and called.
const IDS: &[&str] = &[
    "_id", "check_id", "id", "key", "rule_id", "ruleid", "uid", "uuid",
];
const NAMES: &[&str] = &[
    "@type", "kind", "name", "object", "slug", "subject", "title",
];

/// Fields of an object that is an answer or an error. Of those, and only if
/// they are not empty, the first say that something failed.
const OF_AN_ERROR: &[&str] = &[
    "backtrace",
    "debug",
    "debugmessage",
    "error",
    "errormessage",
    "error_message",
    "errors",
    "exception",
    "exceptionmessage",
    "stack",
    "stacktrace",
    "stack_trace",
    "trace",
    "traceback",
];
const OF_AN_ANSWER: &[&str] = &["code", "headers", "status", "status_code", "statuscode"];
/// How an object says in one word that it is about a failure: its status, its
/// level or its type. And what a list of such objects is called.
const FAILED: &[&str] = &[
    "danger",
    "err",
    "error",
    "exception",
    "fail",
    "failed",
    "failure",
    "fatal",
];
const FAILURES: &[&str] = &["failed", "failures", "rejected"];

/// What an object with one of these keeps: errors that somebody counts, the
/// traffic of a browser, the cell of a notebook, a test and a job of a queue.
const KEPT: &[&str] = &[
    "attemptsmade",
    "breadcrumbs",
    "culprit",
    "evalue",
    "failedreason",
    "failuremessages",
    "fulltitle",
    "rawstacktrace",
    "starteddatetime",
    "total_occurrences",
];
/// The same, but a user was seen last as well: it takes two of them, or one in
/// a list.
const COUNTED: &[&str] = &[
    "failed_at",
    "first_seen",
    "firstseen",
    "last_seen",
    "lastseen",
    "occurrences",
];
/// What a check or a hook of many got from another server.
const GOT: &[&str] = &["response_body", "responsebody"];
/// Whoever has a program run by a judge or a playground names its language.
const PROGRAMS: &[&str] = &[
    "bash",
    "c++",
    "clojure",
    "cpp",
    "csharp",
    "dart",
    "elixir",
    "erlang",
    "golang",
    "haskell",
    "java",
    "julia",
    "kotlin",
    "lua",
    "node",
    "perl",
    "php",
    "python",
    "ruby",
    "rust",
    "scala",
    "swift",
    "typescript",
];
/// The time of one line in many, and what else a log says of each.
const TIMES: &[&str] = &[
    "@timestamp",
    "datetime",
    "logged_at",
    "occurred_at",
    "time",
    "timestamp",
    "ts",
];
const LEVELS: &[&str] = &["level", "levelname", "logger", "loglevel", "severity"];
/// What a test or a step took, and how it can end.
const TOOK: &[&str] = &["duration", "duration_ms", "elapsed"];
const ENDS: &[&str] = &["broken", "failed", "passed", "skipped"];
/// What the run of a program has beside its language.
const RAN: &[&str] = &[
    "compile_output",
    "exit_code",
    "exitcode",
    "run",
    "run_success",
    "runtime",
    "signal",
    "snippet",
    "stderr",
    "stdin",
    "stdout",
];
/// What Node.js says of a command of its own that failed.
const A_COMMAND: &[&str] = &["cmd", "command", "killed", "spawnargs"];
/// The parts of a text that an editor keeps as a tree.
const PARTS_OF_A_TEXT: &[&str] = &[
    "blockquote",
    "code",
    "code_block",
    "code-block",
    "codeblock",
    "heading",
    "list_item",
    "listitem",
    "paragraph",
    "preformatted",
    "rich_text",
];

/// An answer, and what is known of where a text in it stands. Each part is
/// worked out once, and only when something was found.
pub(super) struct Answer<'a> {
    record: &'a TransactionRecord,
    response: &'a MessageRecord,
    quoted: OnceCell<Quoted>,
    samples: OnceCell<Vec<Range<usize>>>,
    links: OnceCell<Vec<Range<usize>>>,
    sent: OnceCell<String>,
    left: Cell<usize>,
}

impl<'a> Answer<'a> {
    pub(super) fn new(record: &'a TransactionRecord, response: &'a MessageRecord) -> Self {
        Self {
            record,
            response,
            quoted: OnceCell::new(),
            samples: OnceCell::new(),
            links: OnceCell::new(),
            sent: OnceCell::new(),
            left: Cell::new(MOST_SEARCHED),
        }
    }

    /// Whether all of it is what others wrote: code for the browser, a stream
    /// of an assistant, a feed, a document, a patch, the description of an
    /// API, the log of a build, or a file of a host that keeps them.
    pub(super) fn is_of_others(&self) -> bool {
        let (record, body) = (self.record, self.response.body_preview.as_str());
        // The page of an error is the host's own.
        let failed = record.status.unwrap_or(0) >= 400;
        if self.is_a_stream()
            || javascript_or_css_response(record, self.response)
            || !failed && self.is_a_document()
        {
            return true;
        }
        let begins = &body[..next_char_boundary(body, body.len().min(4096))];
        let head = &begins[..next_char_boundary(begins, begins.len().min(600))];
        let head = head.trim_start_matches('\u{feff}').trim_start();
        let page = is_html_page_response(self.response);
        if head.starts_with("%PDF-")
            // What a film says.
            || head.starts_with("WEBVTT")
            || ["Internet-Draft", "INTERNET-DRAFT", "Request for Comments:"]
                .iter()
                .any(|sign| head.contains(sign))
            || head.contains("<rss")
            || head.contains("<feed")
            || head.starts_with("BEGIN:V")
            || head.contains("schema.getpostman.com/")
            || is_api_description(body)
            // A report of tests: of JUnit, NUnit, Visual Studio, xUnit, TestNG.
            || [
                "<testsuite",
                "<test-results",
                "<test-run",
                "<TestRun",
                "<assemblies",
                "<testng-results",
            ]
            .iter()
            .any(|sign| head.contains(sign))
            // A patch, as Git and `diff -u` write it.
            || (!page
                && begins.contains("\n@@ -")
                && ["diff ", "--- ", "Index: ", "From "]
                    .iter()
                    .any(|sign| head.starts_with(sign)))
        {
            return true;
        }
        if failed {
            return false;
        }
        is_kept_for_others(record)
            || host_of(record)
                .split('.')
                .any(|label| HOST_LABELS.contains(&label))
            || (response_mime_essence(self.response) == "text/plain"
                && [
                    "TAP version ",
                    "[Pipeline] ",
                    "##[group]",
                    "section_start:",
                    "Running with gitlab-runner",
                ]
                .iter()
                .any(|sign| begins.contains(sign)))
    }

    /// Whether somebody wrote it to be read: a document, or a file of a host
    /// that keeps them for others.
    pub(super) fn is_a_text_for_readers(&self) -> bool {
        // The log of a build is there to be read too, and has real ones.
        let path = self.record.path.to_ascii_lowercase();
        self.is_a_document() || is_kept_for_others(self.record) && !path.contains("/consoletext")
    }

    /// Whether it comes a piece at a time. A model that writes about a trace
    /// sends it a word at a time.
    pub(super) fn is_a_stream(&self) -> bool {
        let essence = response_mime_essence(self.response);
        let head = self.response.body_preview.trim_start();
        // The one answer to a call can come as an event too.
        if self.is_a_call() {
            return false;
        }
        ["event-stream", "ndjson", "jsonl", "json-seq", "jsonlines"]
            .iter()
            .any(|kind| essence.ends_with(kind))
            || head.starts_with("data: {")
            || head.starts_with("event: ")
            // An object in each line, as a log comes from a cluster.
            || (essence == "application/json" && head.starts_with('{') && head.contains("}\n{"))
    }

    /// An event with the answer to a call of JSON-RPC, as a tool gives it to
    /// an assistant.
    fn is_a_call(&self) -> bool {
        let head = self.response.body_preview.trim_start();
        let head = &head[..next_char_boundary(head, head.len().min(200))];
        head.starts_with(['d', 'e', 'i'])
            && head.contains("data: {")
            && head.contains("\"jsonrpc\"")
    }

    /// A stream of what a model writes, a few letters in each line.
    pub(super) fn is_a_stream_of_an_assistant(&self) -> bool {
        let body = &self.response.body_preview;
        let begins = &body[..next_char_boundary(body, body.len().min(4096))];
        self.is_a_stream()
            && [
                "\"candidates\"",
                "\"choices\"",
                "\"completion\"",
                "\"content_block",
                "\"delta\"",
                "\"reply\"",
                "\"response\":",
                "\"token\"",
            ]
            .iter()
            .any(|sign| begins.contains(sign))
    }

    /// Documentation quotes code: a plugin's README or changelog shows how to
    /// call it.
    fn is_a_document(&self) -> bool {
        let path = self.record.path.split(['?', '#']).next().unwrap_or("");
        let file = path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
        // A name that begins as a document's is one with a document's
        // extension or with none: `upgrade.php.bak` is the backup of a script.
        let named = matches!(
            file.rsplit_once('.').map(|(_, extension)| extension),
            None | Some("txt" | "html" | "htm")
        );
        response_mime_essence(self.response).contains("markdown")
            || [".md", ".markdown", ".rst", ".rst.txt", ".md.txt"]
                .iter()
                .any(|extension| file.ends_with(extension))
            || (named
                && [
                    "readme",
                    "changelog",
                    "change_log",
                    "change-log",
                    "changes",
                    "upgrade",
                    "license",
                    "llms",
                ]
                .iter()
                .any(|name| file.starts_with(name)))
    }

    /// Whether this part is what somebody else wrote: in a fence of Markdown,
    /// in a field of JSON for a person's text or for an example, in a script
    /// or a text field of a page, or what the request itself sent.
    pub(super) fn is_quoted(&self, part: Range<usize>) -> bool {
        // A sign can begin at the quote before the text.
        holds(&self.quoted().texts, part.start + 1)
            || self.was_sent(&self.response.body_preview[part])
    }

    /// The same, or data that the answer keeps: a line of a log, a thing of a
    /// list, the run of a program, a field of a table.
    pub(super) fn is_quoted_or_data(&self, part: Range<usize>) -> bool {
        holds(&self.quoted().data, part.start + 1)
            || self.is_in_doubt(part.start) && self.is_behind_words(part.start)
            || self.is_quoted(part)
    }

    /// Whether this part stands in one thing of a list that says nothing of
    /// itself: data, or what the server says of that one.
    pub(super) fn is_in_doubt(&self, at: usize) -> bool {
        holds(&self.quoted().perhaps, at + 1)
    }

    fn quoted(&self) -> &Quoted {
        let body = &self.response.body_preview;
        self.quoted.get_or_init(|| {
            if body.trim_start().starts_with(['{', '[']) || self.is_a_call() {
                return in_json(body);
            }
            let essence = response_mime_essence(self.response);
            if essence == "text/tab-separated-values" {
                return Quoted {
                    data: in_columns(body),
                    ..Quoted::default()
                };
            }
            if essence.ends_with("csv") {
                return Quoted {
                    data: in_a_table(body),
                    ..Quoted::default()
                };
            }
            let mut spans = element_spans(body, &["textarea", "script"]);
            if !is_html_page_response(self.response) {
                spans.extend(in_fences(body));
            }
            Quoted {
                texts: joined(spans),
                ..Quoted::default()
            }
        })
    }

    /// Whether this place is there to be read: in a sample of a page, or in
    /// what somebody wrote in a text or in data.
    pub(super) fn is_for_a_reader(&self, at: usize) -> bool {
        match is_html_page_response(self.response) {
            true => self.is_in_a_sample(at),
            false => holds(&self.quoted().texts, at),
        }
    }

    /// Whether a page has this place in a link or in its menu, as the title of
    /// an article about an error.
    pub(super) fn is_in_a_link(&self, at: usize) -> bool {
        let body = &self.response.body_preview;
        let links = self.links.get_or_init(|| {
            if !is_html_page_response(self.response) {
                return Vec::new();
            }
            let mut spans = element_spans(body, &["a", "nav"]);
            // An anchor that is never closed runs on to the end of the next link.
            spans.retain(|it| {
                it.len() < 500 || body.as_bytes()[it.start + 1].eq_ignore_ascii_case(&b'n')
            });
            spans
        });
        holds(links, at)
    }

    /// Whether a page shows this place as a sample of code. The trace of an
    /// error page stands in one too, so that one asks nothing of it.
    pub(super) fn is_in_a_sample(&self, at: usize) -> bool {
        let body = &self.response.body_preview;
        let samples = self
            .samples
            .get_or_init(|| element_spans(body, &["pre", "code"]));
        holds(samples, at)
    }

    /// Whether it stands in a sentence of a page, as `<code>a</code>` does.
    pub(super) fn is_in_a_line_of_code(&self, at: usize) -> bool {
        let body = &self.response.body_preview;
        self.is_in_a_sample(at)
            && self.samples.get().into_iter().flatten().any(|it| {
                it.contains(&at)
                    && body[it.start..].as_bytes()[1].eq_ignore_ascii_case(&b'c')
                    && !body[it.clone()].contains('\n')
            })
    }

    /// Whether the request has this text, as sent or decoded: a page that
    /// shows it again shows the client's.
    pub(super) fn was_sent(&self, text: &str) -> bool {
        let sent = self.sent.get_or_init(|| {
            let body = self.record.request.body_bytes();
            let mut sent = format!("{}\n{}", self.record.path, String::from_utf8_lossy(&body));
            let decoded = percent_decode(&sent.replace('+', " "));
            sent.push('\n');
            sent.push_str(&decoded);
            sent
        });
        let left = self.left.get().saturating_sub(sent.len());
        self.left.set(left);
        // JSON writes a line end and a quote of it with a backslash.
        let plain = text
            .contains('\\')
            .then(|| serde_json::from_str::<String>(&format!("\"{text}\"")).ok())
            .flatten();
        left == 0 || sent.contains(text) || plain.is_some_and(|plain| sent.contains(&plain))
    }

    /// Whether a sample of code is open before this place in a text or in its
    /// string of JSON.
    pub(super) fn is_in_a_fence(&self, at: usize) -> bool {
        let string = self.string_before(at);
        string.matches("```").count() % 2 == 1
            || ["<pre", "<code", "{code", "{noformat", "[code"]
                .iter()
                .any(|it| string.contains(it))
    }

    /// The string of JSON, or the text, up to this place.
    fn string_before(&self, at: usize) -> &str {
        let before = &self.response.body_preview[..at];
        let from = previous_char_boundary(before, at.saturating_sub(2000));
        if !before.trim_start().starts_with(['{', '[']) {
            return &before[from..];
        }
        before[from..]
            .rmatch_indices('"')
            .find(|(at, _)| !before[from..from + at].ends_with('\\'))
            .map_or(&before[from..], |(at, _)| &before[from + at + 1..])
    }

    /// Whether words of a person stand before this place in the same string of
    /// JSON: a sentence and a new paragraph, a backtick that is still open, or
    /// `If you see `. What a driver says begins with the query or the call.
    pub(super) fn is_behind_words(&self, at: usize) -> bool {
        let body = &self.response.body_preview;
        let before = &body[..at];
        if !before.trim_start().starts_with(['{', '[']) {
            return false;
        }
        let string = self.string_before(at);
        let begins = string.trim_start_matches([' ', '\\', 'n', 'r']);
        let call = string
            .split_once("Invalid `")
            .is_some_and(|(before, call)| {
                !before.trim().contains(' ') && call.contains("prisma.") && !call.contains('`')
            })
            || ["select", "insert", "update", "delete", "with", "call"]
                .iter()
                .any(|verb| {
                    begins
                        .split_once(' ')
                        .is_some_and(|(word, _)| word == *verb || word == verb.to_ascii_uppercase())
                });
        !call
            && (string.matches('`').count() % 2 == 1
                || string.contains(r"\n\n")
                || [" see ", " saw ", " get ", " got ", "What is ", "What does "]
                    .iter()
                    .any(|words| string.ends_with(words)))
    }
}

/// Whether a host gives this file to whoever wants it: one of a code host or
/// of a package, `/shop@1.2.0/index.php`. A path that leaves its folder is
/// after another file.
pub(super) fn is_kept_for_others(record: &TransactionRecord) -> bool {
    let (host, path) = (host_of(record), record.path.to_ascii_lowercase());
    let of_a_version = |part: &str| {
        part.rsplit_once('@').is_some_and(|(_, version)| {
            let version = version.trim_start_matches('v');
            version.starts_with(|it: char| it.is_ascii_digit()) && version.contains('.')
        })
    };
    HOSTS.iter().any(|name| {
        host.strip_suffix(name)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    }) || !percent_decode(&path).contains("..")
        && (PATHS.iter().any(|part| path.contains(part))
            || path.split(['?', '/']).any(of_a_version))
}

fn host_of(record: &TransactionRecord) -> String {
    let host = record.host.split(':').next().unwrap_or("");
    host.to_ascii_lowercase()
}

/// Whether one of the spans, which are in order, has this place.
fn holds(spans: &[Range<usize>], at: usize) -> bool {
    let next = spans.partition_point(|span| span.end <= at);
    spans.get(next).is_some_and(|span| span.start <= at)
}

/// The spans in their order, each two that overlap as one.
fn joined(mut spans: Vec<Range<usize>>) -> Vec<Range<usize>> {
    spans.sort_unstable_by_key(|span| span.start);
    let mut joined: Vec<Range<usize>> = Vec::with_capacity(spans.len());
    for span in spans {
        match joined.last_mut() {
            Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
            _ => joined.push(span),
        }
    }
    joined
}

/// The fences of a text in Markdown, each to its end or to the end of the text.
fn in_fences(body: &str) -> Vec<Range<usize>> {
    let mut marks = body.match_indices("```").map(|(at, _)| at).filter(|at| {
        let line = body[..*at].trim_end_matches([' ', '\t', '>']);
        line.is_empty() || line.ends_with('\n')
    });
    let mut spans = Vec::new();
    while let Some(open) = marks.next() {
        spans.push(open..marks.next().unwrap_or(body.len()));
    }
    spans
}

/// The fields of a CSV in quotes. An error that broke the table off has none
/// before it.
fn in_a_table(body: &str) -> Vec<Range<usize>> {
    let bytes = body.as_bytes();
    let ends = |byte: Option<&u8>| byte.is_none_or(|it| b",;\t\r\n".contains(it));
    let mut spans = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'"' && ends(at.checked_sub(1).map(|before| &bytes[before])) {
            let from = at;
            at += 1;
            // Two quotes stand for one.
            while at < bytes.len() && (bytes[at] != b'"' || bytes.get(at + 1) == Some(&b'"')) {
                at += 1 + usize::from(bytes[at] == b'"');
            }
            spans.push(from..at);
        }
        at += 1;
    }
    spans
}

/// The lines of a table with a tab between two fields. A frame of Java begins
/// with one.
fn in_columns(body: &str) -> Vec<Range<usize>> {
    let start = body.as_ptr() as usize;
    let rows = body.lines().filter(|line| line.trim_start().contains('\t'));
    rows.map(|line| {
        let from = line.as_ptr() as usize - start;
        from..from + line.len()
    })
    .collect()
}

/// Whether a text begins with a day and an hour, as each line of a log does.
fn is_a_log(text: &str) -> bool {
    let day = text.trim_start_matches(['[', ' ']).as_bytes();
    day.len() > 12
        && day[..13].iter().enumerate().all(|(at, byte)| match at {
            4 | 7 => *byte == b'-',
            10 => matches!(byte, b'T' | b' '),
            _ => byte.is_ascii_digit(),
        })
}

/// What of an answer others wrote: texts for a reader, and data that it keeps.
/// And what may be such data, or what the server says of one thing in a list.
#[derive(Default)]
struct Quoted {
    texts: Vec<Range<usize>>,
    data: Vec<Range<usize>>,
    perhaps: Vec<Range<usize>>,
}

/// Whether a string is data that an answer keeps. `Own` is what one thing of
/// many says of its failure.
#[derive(Clone, Copy, PartialEq)]
enum IsData {
    No,
    Own,
    Perhaps,
    Yes,
}

/// An object or a list of JSON that is being read.
#[derive(Default)]
struct Level {
    from: usize,
    list: bool,
    /// One of many: it stands in a list, or in an object that does.
    of_many: bool,
    /// By the field that has it: a text or an example, what a search found, or
    /// an error.
    text: bool,
    found: bool,
    failed: bool,
    /// What its own fields say: it is an answer, it has an error, and it is
    /// about a failure.
    answer: bool,
    error: bool,
    /// All of it is what a tool says of its own failure.
    is_error: bool,
    failing: bool,
    class: bool,
    /// One of these says it in words.
    says_why: bool,
    /// The answers to a batch of requests.
    batch: bool,
    /// It names a writer or a user, or has an ID, a name or a time.
    written: bool,
    user: bool,
    role: bool,
    content: bool,
    id: bool,
    named: bool,
    dated: bool,
    /// The two fields of a problem as RFC 9457 has it.
    title: bool,
    detail: bool,
    /// A line of a log, the output of a program, a test, a command of the
    /// server, or what somebody keeps.
    timed: bool,
    level: bool,
    took: bool,
    ended: bool,
    outputs: u8,
    /// Sentences with a place to fill in, as `Hello {name}`.
    forms: u8,
    command: bool,
    /// The language of a program, and a sign that one ran.
    program: bool,
    ran: bool,
    counted: u8,
    kept: bool,
    /// The field under which it stands, and the one that was read last.
    under: Range<usize>,
    key: Range<usize>,
    /// Texts that a person wrote, with their field: if it is no answer, and
    /// some of them if it names a writer.
    prose: Vec<(Range<usize>, Range<usize>)>,
    /// Where the strings in it begin among all.
    first: usize,
}

/// `Hello {name}`, and no address such as `/orders/{id}`.
fn has_a_place_to_fill(text: &str) -> bool {
    let name = |it: &str| {
        let name = it.split('}').next().unwrap_or("");
        name.len() < it.len()
            && matches!(name.len(), 1..=30)
            && name
                .bytes()
                .all(|it| it.is_ascii_alphanumeric() || it == b'_')
    };
    text.contains('{') && text.contains(' ') && text.split('{').skip(1).any(name)
}

/// `errmsg`, `lastError`, `userErrors`.
fn is_of_an_error(name: &str) -> bool {
    name.len() < 40
        && (contains_ascii_ci(name, "error")
            || ["err", "errmsg", "err_msg"]
                .iter()
                .any(|it| name.eq_ignore_ascii_case(it)))
}

/// `finished_at`, `createdAt`, `lastRunTime`: when a thing that is kept was.
fn is_a_time(name: &str) -> bool {
    let name = name.trim_start_matches(['@', '_']);
    // `update` and `runtime` are none.
    let ends = |end: &str| {
        let last = name.len().checked_sub(end.len()).and_then(|from| {
            let last = name.get(from..)?;
            let begins = from == 0
                || name[..from].ends_with(['_', '-'])
                || last.starts_with(|it: char| it.is_ascii_uppercase());
            Some(begins && last.eq_ignore_ascii_case(end))
        });
        last == Some(true)
    };
    name == "ts" || ["at", "date", "time", "timestamp"].into_iter().any(ends)
}

/// The strings of JSON that others wrote, and the samples in the rest. It is no
/// check of the JSON: a body that was cut off is read up to there.
fn in_json(body: &str) -> Quoted {
    let bytes = body.as_bytes();
    let is = |key: &Range<usize>, names: &[&str]| {
        let key = &body[key.clone()];
        key.len() <= 17 && names.iter().any(|name| key.eq_ignore_ascii_case(name))
    };
    let mut quoted = Quoted::default();
    // The strings whose object did not tell yet whether they are data. Those
    // that are wait for an object around them that says it failed.
    let mut strings: Vec<(Range<usize>, IsData)> = Vec::new();
    let close = |level: Level, to, quoted: &mut Quoted, strings: &mut Vec<(_, IsData)>| {
        let logged = level.of_many && level.timed;
        let written = level.written || level.role && level.content;
        if level.is_error {
            quoted.texts.retain(|it| it.start < level.from);
        }
        let kept = level.kept
            || level.counted > u8::from(!level.of_many)
            || level.outputs == 3 && !level.command && !level.says_why
            || level.program && level.ran
            // The messages of an app, in a language.
            || level.forms > if level.error { 3 } else { 1 }
            || level.of_many && level.took && level.ended
            || logged && level.level && !level.failed;
        if kept {
            quoted.data.push(level.from..to);
        }
        let problem = level.class || level.title && level.detail && !level.of_many;
        let failing = level.failing || problem;
        // Of a thing that is kept with its time, so is why it failed.
        let is_kept = level.of_many && (level.dated || written || level.user);
        let known = level.id && level.named && !problem;
        if kept || level.failed || level.error {
            strings.truncate(level.first);
        } else if level.answer && !level.of_many {
            let its_own = strings.split_off(level.first).into_iter();
            strings.extend(its_own.filter(|(_, is_data)| *is_data != IsData::No));
        } else if !level.list {
            let is_data = match level.of_many {
                true if is_kept => IsData::Yes,
                _ if failing && known && level.dated => IsData::Yes,
                _ if failing && known => IsData::Perhaps,
                _ if failing => IsData::Own,
                true if level.id && !level.batch => IsData::Yes,
                // It can be what the server says of one of many.
                true => IsData::Perhaps,
                false if known => IsData::Yes,
                false if (written || level.user && level.id) && level.content => IsData::Yes,
                false if level.id && level.content || written || level.program => IsData::Perhaps,
                false => IsData::No,
            };
            for (_, it) in &mut strings[level.first..] {
                *it = match *it {
                    IsData::Own if !is_kept => IsData::Own,
                    IsData::Yes => IsData::Yes,
                    IsData::Perhaps if is_data != IsData::Yes => IsData::Perhaps,
                    _ => is_data,
                };
            }
        }
        for (text, field) in level.prose {
            let of_a_thing = level.of_many && is(&field, &["question", "title"]);
            let of_somebody = !is(&field, PROSE_OF_A_WRITER)
                || written
                || logged
                || level.user && (level.id || level.of_many);
            if !(level.failed || level.error || failing)
                && (of_a_thing || of_somebody && !level.answer)
            {
                quoted.texts.push(text);
            }
        }
    };
    let mut levels: Vec<Level> = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            open @ (b'{' | b'[') => {
                // As deep as `serde_json` reads.
                if levels.len() == 128 {
                    break;
                }
                let list = open == b'[';
                let mut inner = Level {
                    from: at,
                    list,
                    first: strings.len(),
                    ..Level::default()
                };
                if let Some(level) = levels.last() {
                    let under = level.key.clone();
                    inner.of_many = level.list || level.of_many;
                    inner.text = level.text || is(&under, OF_OTHERS);
                    inner.found = level.found
                        || is(&under, FOUND)
                        // The steps of a request, and the tries of a learner.
                        || (list && is(&under, &["attempts", "spans", "submissions"]))
                        // The lines of Loki, and the columns of Grafana.
                        || (list && level.list && is(&level.under, &["values"]));
                    inner.failed = level.failed || is(&under, &["error", "errors", "exception"]);
                    inner.failing = level.list && level.failing
                        || is(&under, FAILURES)
                        || is_of_an_error(&body[under.clone()]);
                    inner.batch = level.batch || is(&under, &["responses"]);
                    inner.under = under;
                }
                levels.push(inner);
            }
            b'}' | b']' => {
                if let Some(level) = levels.pop() {
                    close(level, at, &mut quoted, &mut strings);
                }
            }
            b'"' => {
                let from = at + 1;
                let mut to = from;
                while to < bytes.len() && bytes[to] != b'"' {
                    to += 1 + usize::from(bytes[to] == b'\\');
                }
                let to = to.min(bytes.len());
                let string = from..to;
                at = to;
                let rest = bytes.get(to + 1..).unwrap_or_default();
                let mut next = rest.iter().filter(|byte| !byte.is_ascii_whitespace());
                let Some(level) = levels.last_mut() else {
                    at += 1;
                    continue;
                };
                if !level.list && next.next() == Some(&b':') {
                    // `"error":null` and `"errors":[]` are no error, and
                    // `"status":"open"` is no status of an answer.
                    let mut value = || next.next().copied().unwrap_or(b' ');
                    let (value, second, third) = (value(), value(), value());
                    let says = !matches!(value, b'n' | b'f');
                    let empty = !says
                        || matches!(
                            (value, second),
                            (b'"', b'"') | (b'[', b']') | (b'{', b'}') | (b'0', b',' | b'}')
                        );
                    let number = value.is_ascii_digit();
                    level.is_error |= value == b't' && is(&string, &["iserror"]);
                    level.error |= (!empty && is(&string, OF_AN_ERROR))
                        || (value == b'f' && is(&string, &["success", "ok"]))
                        || (value == b't' && is(&string, &["iserror"]))
                        // `404`, and no number of a kind of its own.
                        || (matches!(value, b'4' | b'5')
                            && second.is_ascii_digit()
                            && third.is_ascii_digit()
                            && is(&string, &["code", "status", "status_code", "statuscode"]));
                    level.says_why |= !empty && is(&string, OF_AN_ERROR);
                    level.answer |= level.error
                        || (says
                            && (number || !is(&string, &["status"]))
                            && is(&string, OF_AN_ANSWER));
                    level.failing |=
                        !empty && !number && says && is_of_an_error(&body[string.clone()]);
                    level.written |= says && is(&string, WRITERS);
                    level.user |=
                        says && is(&string, USERS) || value == b'{' && is(&string, &["from"]);
                    level.content |= says && is(&string, &["content", "parts"]);
                    level.id |= says && !empty && is(&string, IDS);
                    level.named |= says && is(&string, NAMES);
                    level.title |= says && is(&string, &["title"]);
                    level.detail |= says && is(&string, &["detail"]);
                    level.timed |= is(&string, TIMES);
                    level.dated |= says && is_a_time(&body[string.clone()]);
                    level.counted = level
                        .counted
                        .saturating_add((!empty && is(&string, COUNTED)).into());
                    level.ran |= is(&string, RAN)
                        || value == b'"' && is(&string, &["code", "output", "source"]);
                    level.level |= is(&string, LEVELS);
                    level.took |= is(&string, TOOK);
                    level.kept |= is(&string, KEPT);
                    level.command |= is(&string, A_COMMAND);
                    level.outputs |= u8::from(is(&string, &["stdout"]));
                    level.outputs |= 2 * u8::from(is(&string, &["stderr"]));
                    // What a text is called by is no error itself.
                    if string.len() > 17 {
                        quoted.data.push(string.clone());
                    }
                    level.key = string;
                } else if level.text
                    || is(&level.key, OF_OTHERS)
                    || level.of_many && is(&level.key, GOT)
                {
                    quoted.texts.push(string);
                } else if level.found || is(&level.key, FOUND) {
                    quoted.data.push(string);
                } else {
                    let said = &body[string.clone()];
                    let is_field = |names: &[&str]| is(&level.key, names);
                    level.kept |= is(&string, &["stdout", "stderr"])
                        || is_field(&["type", "_type", "nodetype"])
                            && (is(&string, PARTS_OF_A_TEXT) || said.starts_with("rich_text_"));
                    level.program |= is_field(&["lang", "language"])
                        && PROGRAMS.iter().any(|it| {
                            let name = said.as_bytes().get(..it.len());
                            name.is_some_and(|name| name.eq_ignore_ascii_case(it.as_bytes()))
                        });
                    level.role |= is_field(&["role"]) && is(&string, ROLES);
                    // `SequelizeDatabaseError` is what an error calls itself.
                    level.class |= is_field(&["name"])
                        && !said.contains(' ')
                        && (said.ends_with("Error") || said.ends_with("Exception"));
                    level.failing |= !level.list && is(&string, FAILED);
                    level.ended |= is(&string, ENDS);
                    level.forms = level
                        .forms
                        .saturating_add(has_a_place_to_fill(&body[string.clone()]).into());
                    in_samples(body, string.clone(), &mut quoted.texts);
                    if is(&level.key, PROSE) || is(&level.key, PROSE_OF_A_WRITER) {
                        level.prose.push((string.clone(), level.key.clone()));
                    }
                    // No error is shorter.
                    if string.len() > 17 {
                        let is_data = match is_a_log(&body[string.clone()]) {
                            true => IsData::Yes,
                            false => IsData::No,
                        };
                        strings.push((string, is_data));
                    }
                }
            }
            _ => {}
        }
        at += 1;
    }
    while let Some(level) = levels.pop() {
        close(level, body.len(), &mut quoted, &mut strings);
    }
    for (string, is_data) in strings {
        match is_data {
            IsData::Yes => quoted.data.push(string),
            IsData::Perhaps => quoted.perhaps.push(string),
            IsData::Own | IsData::No => {}
        }
    }
    quoted.texts = joined(quoted.texts);
    quoted.data = joined(quoted.data);
    quoted
}

/// The samples of code in one string of JSON, as Markdown, Jira, a forum and
/// HTML mark them.
fn in_samples(body: &str, string: Range<usize>, spans: &mut Vec<Range<usize>>) {
    /// What opens each, and what closes it.
    const MARKS: &[(&str, &str)] = &[
        ("```", "```"),
        ("{noformat}", "{noformat}"),
        ("{code", "{code"),
        ("[code", "[/code"),
        ("[quote", "[/quote"),
        ("<pre", "</pre"),
        ("<code", "</code"),
        ("\\u003cpre", "\\u003c/pre"),
        ("\\u003ccode", "\\u003c/code"),
    ];
    static ALL: LazyLock<AhoCorasick> = LazyLock::new(|| {
        AhoCorasick::builder()
            .ascii_case_insensitive(true)
            .build(MARKS.iter().flat_map(|(open, close)| [open, close]))
            .expect("valid marks of samples")
    });
    if string.len() < 8 {
        return;
    }
    let mut open: Option<(usize, usize)> = None;
    for mark in ALL.find_iter(&body.as_bytes()[string.clone()]) {
        // One that opens and closes alike is found as the first of its two.
        let (kind, closes) = (mark.pattern().as_usize() / 2, mark.pattern().as_usize() % 2);
        let alike = MARKS[kind].0 == MARKS[kind].1;
        match open {
            Some((it, from)) if it == kind && (alike || closes == 1) => {
                spans.push(from..string.start + mark.end());
                open = None;
            }
            None if closes == 0 => open = Some((kind, string.start + mark.start())),
            _ => {}
        }
    }
    if let Some((_, from)) = open {
        spans.push(from..string.end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{scan_transaction, ScannerConfig, ScannerFinding, Severity};
    use serde_json::json;

    const JAVA: &str = "java.lang.NullPointerException: x\n\tat com.example.Shop.pay(Shop.java:15)\n\tat com.example.Shop.main(Shop.java:36)\n";
    const PYTHON: &str =
        "Traceback (most recent call last):\n  File \"/srv/shop/orders.py\", line 12, in show\nKeyError: 7\n";
    const NODE: &str = "TypeError: x\n    at show (/srv/shop/orders.js:12:32)\n    at next (/srv/shop/node_modules/router.js:14:13)\n";
    const PHP: &str = "<?php\n$id = $_GET['id'];\necho find($id);\n";
    const MYSQL: &str = "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version";

    /// The errors, the traces and the source code that an answer is listed with.
    fn listed(host: &str, status: u16, path: &str, kind: &str, body: &str) -> Vec<String> {
        let found = findings(host, status, path, kind, body).into_iter();
        found.map(|it| it.title).collect()
    }

    fn findings(
        host: &str,
        status: u16,
        path: &str,
        kind: &str,
        body: &str,
    ) -> Vec<ScannerFinding> {
        let answer = json!({
            "headers": [{ "name": "Content-Type", "value": kind }],
            "body_preview": body, "content_type": kind,
        });
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            host.into(),
            path.into(),
            Some(status),
            1,
            serde_json::from_value(json!({})).unwrap(),
            Some(serde_json::from_value(answer).unwrap()),
            vec![],
            None,
            None,
        );
        scan_transaction(&record, &ScannerConfig::default())
            .into_iter()
            .filter(|it| it.category == "error" || it.title.contains("source code"))
            .collect()
    }

    #[test]
    fn what_a_person_an_assistant_or_a_log_shows_is_not_the_servers() {
        let fence = |text: &str| format!("My shop fails:\n\n```\n{text}```\nWhat can I do?");
        for (path, kind, body) in [
            // An assistant, a chat and a forum: a fence, a field for a text
            // of a person, and one whose object names who wrote it.
            ("/api/chat", "text/plain", fence(PYTHON)),
            ("/api/chat", "text/plain", fence(PHP)),
            ("/api/chat", "application/json", json!({ "reply": fence(NODE) }).to_string()),
            ("/api/chat", "application/x-ndjson", json!({ "reply": NODE }).to_string()),
            ("/api/chat", "text/event-stream", format!("data: {PHP}")),
            ("/api/chat", "text/plain", format!("event: a\ndata: {PHP}")),
            ("/t/1.json", "application/json", json!({ "cooked": JAVA }).to_string()),
            ("/v1/topics", "application/json", json!({ "id": 7, "title": MYSQL }).to_string()),
            ("/v1/issues", "application/json", json!([{ "id": 7, "body": PYTHON }]).to_string()),
            (
                "/v1/messages",
                "application/json",
                json!({ "id": 7, "author": "ann", "text": NODE }).to_string(),
            ),
            (
                "/rest/issue/7",
                "application/json",
                json!({ "log": format!("Last night:\r\n{{noformat}}\r\n{JAVA}{{noformat}}\r\n") })
                    .to_string(),
            ),
            (
                "/v1/issues",
                "application/json",
                json!({ "html": format!("<p>So:</p><pre><code>{NODE}</code></pre>") }).to_string(),
            ),
            // A search in logs, and the log of a build.
            (
                "/logs/_search",
                "application/json",
                json!({ "hits": { "hits": [{ "_source": { "error": { "stack": JAVA } } }] } })
                    .to_string(),
            ),
            (
                "/loki/api/v1/query",
                "application/json",
                json!({ "result": [{ "values": [["1", JAVA]] }] }).to_string(),
            ),
            ("/job/7/log", "text/plain", format!("[Pipeline] sh\n{NODE}")),
            // Documents, a patch, a feed and the description of an API.
            ("/errors.rst.txt", "text/plain", PYTHON.to_string()),
            ("/llms-full.txt", "text/plain", PHP.to_string()),
            ("/7.diff", "text/plain", format!("diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n {PHP}")),
            ("/feed", "application/atom+xml", format!("<feed><content><![CDATA[{PHP}]]></content></feed>")),
            ("/a.pdf", "application/pdf", format!("%PDF-1.4\n({PHP}) Tj")),
            (
                "/v3/api-docs",
                "application/json",
                json!({ "openapi": "3.0.1", "paths": { "/a": { "trace": JAVA } } }).to_string(),
            ),
            (
                "/shop.json",
                "application/json",
                json!({ "info": { "schema": "https://schema.getpostman.com/json/v2.1.0" }, "response": [{ "code": 500, "body": JAVA }] })
                    .to_string(),
            ),
            // A page that shows code, and one that does not mask it.
            ("/posts/php", "text/html", format!("<p>Save this:</p><pre><code>{PHP}</code></pre>")),
            // The list of a scanner that looks for them.
            (
                "/sqli.yaml",
                "text/yaml",
                "words:\n - \"You have an error in your SQL syntax\"\n - \"syntax error at or near \\\"\"".into(),
            ),
            // An interpreter that a manual shows.
            (
                "/tutorial.txt",
                "text/plain",
                PYTHON.replace("/srv/shop/orders.py", "<stdin>"),
            ),
        ] {
            assert_eq!(listed("example.com", 200, path, kind, &body), [""; 0], "{path} {body}");
        }
    }

    /// What keeps errors of others: a tracker with a rich text, a viewer of
    /// logs, groups of errors, a judge that ran a program, a report of tests
    /// and a table.
    #[test]
    fn an_error_that_an_answer_keeps_as_data_is_not_the_servers() {
        let json = "application/json";
        let text = |text: &str| json!([{ "type": "text", "text": text }]);
        let ago = "2026-12-24T09:00:14.001Z";
        for (path, kind, body) in [
            // Rich text, each editor with its own names.
            ("/issue/7", json, json!({ "fields": { "status": { "name": "Open" }, "description": {
                "type": "doc", "content": [{ "type": "codeBlock", "content": text(JAVA) }] } } }).to_string()),
            ("/pages/7", json, json!({ "root": { "children": [
                { "children": text(NODE), "type": "paragraph" }] } }).to_string()),
            ("/v1/blocks", json, json!({ "results": [{ "object": "block", "type": "code", "code": {
                "rich_text": [{ "type": "text", "plain_text": PYTHON }] } }] }).to_string()),
            ("/api/history", json, json!({ "messages": [{ "ts": "1735030814.001", "blocks": [{
                "type": "rich_text", "elements": [{ "type": "rich_text_preformatted", "elements": text(JAVA) }] }] }] }).to_string()),
            ("/posts/7", json, json!({ "blocks": [{ "type": "code", "data": { "code": PHP } }] }).to_string()),
            ("/posts/8", json, json!([{ "_type": "code", "language": "js", "code": NODE }]).to_string()),
            ("/notes/7", json, json!({ "ops": [{ "insert": JAVA }, { "attributes": { "code-block": true }, "insert": "\n" }] }).to_string()),
            ("/help/7", json, json!({ "faq": [{ "question": "What is this?", "answer": MYSQL }] }).to_string()),
            // The lines of a log, with a time and mostly a level.
            ("/api/logs", json, json!({ "logs": [{ "timestamp": ago, "content": "GET /a" }, { "timestamp": ago, "content": NODE }] }).to_string()),
            ("/events", json, json!({ "events": [{ "timestamp": 1735030814001_i64, "message": PYTHON, "ingestionTime": 1735030814301_i64 }] }).to_string()),
            ("/v2/entries", json, json!({ "entries": [{ "textPayload": JAVA, "timestamp": ago, "severity": "ERROR" }] }).to_string()),
            ("/lines", json, json!([{ "level": 50, "time": 1735030814001_i64, "err": { "stack": NODE }, "msg": "x" }]).to_string()),
            ("/v2/events", json, json!({ "data": [{ "id": "7", "attributes": { "timestamp": ago, "status": "error", "message": JAVA } }] }).to_string()),
            ("/pods/a/log", json, format!("{}\n{}\n", json!({ "result": { "content": "starts" } }), json!({ "result": { "content": PYTHON } }))),
            // Errors that a tracker counts, and the traffic that somebody kept.
            ("/groups", json, json!([{ "title": "KeyError: 7", "count": 12, "firstSeen": ago, "lastSeen": ago, "stacktrace": PYTHON }]).to_string()),
            ("/kb/oracle.json", json, json!({ "codes": [{ "code": "ORA-01722", "title": "ORA-01722: invalid number", "text": "It was no number." }] }).to_string()),
            ("/group/7", json, json!({ "error": "NullPointerException", "occurrences": 12, "last_seen": ago, "sample": { "trace": JAVA } }).to_string()),
            ("/event/7", json, json!({ "id": "a", "platform": "python", "entries": [{ "values": [{ "stacktrace": { "frames": [] }, "rawStacktrace": PYTHON }] }] }).to_string()),
            ("/event/8", json, json!({ "culprit": "pay", "breadcrumbs": [], "exception": { "values": [JAVA] } }).to_string()),
            ("/checks/7", json, json!({ "results": [{ "statusCode": 500, "ok": false, "responseBody": PYTHON }] }).to_string()),
            ("/shop.har", json, json!({ "log": { "version": "1.2", "entries": [{ "startedDateTime": ago, "response": { "status": 500, "content": { "text": JAVA } } }] } }).to_string()),
            // The run of a visitor's program, and of a notebook.
            ("/execute", json, json!({ "language": "python", "run": { "stdout": "", "stderr": PYTHON, "code": 1, "signal": null } }).to_string()),
            ("/submissions/7", json, json!({ "stdout": null, "stderr": JAVA, "message": "Exited with error code 1", "status": { "id": 11 } }).to_string()),
            ("/run", json, json!({ "exitCode": 255, "output": "PHP Fatal error:  Uncaught Error: x in /srv/a.php:7\nStack trace:\n#0 {main}\n" }).to_string()),
            ("/compile", json, json!({ "Errors": "", "Events": [{ "Message": NODE, "Kind": "stderr", "Delay": 0 }], "Status": 2 }).to_string()),
            ("/jobs/7", json, json!({ "job": { "id": "7", "attemptsMade": 3, "failedReason": "x", "stacktrace": [NODE] } }).to_string()),
            ("/task/7/log", json, json!({ "content": format!("[2026-12-28T10:15:30.001+0000] {{pay.py:7}} INFO - starts\n{PYTHON}") }).to_string()),
            ("/trace/7", json, json!({ "trace": { "spans": [{ "resource": "POST /pay", "meta": { "error.stack": PYTHON } }] } }).to_string()),
            ("/translate", json, json!({ "source": "en", "translatedText": JAVA }).to_string()),
            ("/quiz/7", json, json!({ "code": "pay(7)", "options": ["7", PYTHON] }).to_string()),
            ("/errors.tsv", "text/tab-separated-values", "time\terror\n7\tORA-00942: table or view does not exist\n".into()),
            ("/a.ics", "text/calendar", "BEGIN:VCALENDAR\nSUMMARY:ORA-00942: table or view does not exist\n".into()),
            ("/judge/7", json, json!({ "status_code": 15, "lang": "python3", "run_success": false, "full_runtime_error": PYTHON }).to_string()),
            ("/a.ipynb", json, json!({ "cells": [{ "outputs": [{ "output_type": "error", "ename": "KeyError", "evalue": "7", "traceback": [PYTHON] }] }] }).to_string()),
            // The messages of an app, in a language.
            ("/i18n/ko.json", json, json!({ "errors": { "ORA-00942": "ORA-00942: table or view does not exist: x",
                "42P01": "relation \"{table}\" is not there", "28P01": "Wrong password for {user}" } }).to_string()),
            ("/locale/fr", json, json!({ "db": { "greeting": "Bonjour %{name}", "gone": "SQLSTATE[HY000]: General error: 1",
                "wait": "Encore %{count} minutes" } }).to_string()),
            ("/messages", json, json!({ "a": "Hello {{name}}, hi", "b": "{{count}} left", "sql": MYSQL }).to_string()),
            // Reports of tests.
            ("/junit.xml", "text/xml", format!("<?xml version=\"1.0\"?>\n<testsuites><testsuite name=\"a\"><testcase name=\"pays\"><failure>{JAVA}</failure></testcase></testsuite></testsuites>")),
            ("/a.trx", "application/xml", format!("<?xml version=\"1.0\"?>\n<TestRun id=\"7\"><Results><StackTrace>{JAVA}</StackTrace></Results></TestRun>")),
            ("/a.xml", "text/xml", format!("<?xml version=\"1.0\"?>\n<!--Of a run of the tests-->\n<test-results name=\"a\"><stack-trace>{JAVA}</stack-trace></test-results>")),
            ("/tap", "text/plain", format!("TAP version 13\n1..1\nnot ok 1 - pays\n  ---\n{NODE}")),
            ("/report.json", json, json!({ "tests": [{ "title": "pays", "fullTitle": "Shop pays", "duration": 12, "err": { "stack": NODE } }] }).to_string()),
            ("/results.json", json, json!({ "suites": [{ "results": [{ "status": "failed", "duration": 12, "error": { "stack": NODE } }] }] }).to_string()),
            ("/jest.json", json, json!({ "testResults": [{ "assertionResults": [{ "status": "failed", "failureMessages": [NODE] }] }] }).to_string()),
            // A field of a table, and a name in a list of texts.
            ("/tickets.csv", "text/csv", format!("id,title,text\n7,Pay,\"It says \"\"x\"\":\n{JAVA}\",ann\n")),
            ("/texts", json, json!({ MYSQL: "The report is broken." }).to_string()),
            // The things of a list, one that has an ID and a name, and one of
            // somebody, whatever the field of the text is called.
            ("/items", json, json!({ "success": true, "errors": [], "data": [{ "id": 7, "notes": JAVA }] }).to_string()),
            ("/items", json, json!({ "code": 0, "data": { "rows": [{ "id": 7, "a": { "b": { "seen": NODE } } }] } }).to_string()),
            ("/cards/7", json, json!({ "id": "7", "name": "Pay", "desc": NODE }).to_string()),
            ("/chat/7", json, json!({ "posts": { "a": { "id": "a", "user_id": 7, "parts": [PYTHON] } } }).to_string()),
            ("/v1/item", json, json!({ "data": { "item": { "name": "Mug", "description": "Warning: Undefined variable $cup in /home/ann/morning.php on line 7" } } }).to_string()),
        ] {
            assert_eq!(listed("example.com", 200, path, kind, &body), [""; 0], "{path} {body}");
        }
        // A job, a run and a message that are kept with their time or writer,
        // though they failed.
        for body in [
            json!({ "id": 7, "name": "Import", "status": "failed", "finished_at": ago, "output": JAVA }),
            json!({ "runs": [{ "id": 7, "status": "failed", "started_at": ago, "note": PYTHON }, { "id": 6, "status": "done" }] }),
            json!({ "checks": [{ "checkedAt": ago, "ok": true, "lastError": { "text": NODE } }] }),
            json!({ "turns": [{ "role": "user", "content": PYTHON }] }),
            json!({ "threads": [{ "user": "ann", "message": MYSQL }] }),
            json!({ "attempts": [{ "query": "SELECT nmae", "ok": false, "error": MYSQL }] }),
        ] {
            let body = body.to_string();
            assert_eq!(
                listed("example.com", 200, "/a", json, &body),
                [""; 0],
                "{body}"
            );
        }
        // The nearest answers that are the server's own.
        for (kind, body) in [
            // It failed, whatever else it says: a count, the language of the
            // page, who asked.
            (json, json!({ "success": false, "error": MYSQL, "attempts": 2 }).to_string()),
            (json, json!({ "attempts": 2, "result": { "success": false, "error": MYSQL } }).to_string()),
            (json, json!({ "error": MYSQL, "spans": [] }).to_string()),
            (json, json!({ "error": NODE, "last_seen": null }).to_string()),
            (json, json!({ "error": NODE, "last_seen": ago }).to_string()),
            (json, json!({ "lang": "java", "error": JAVA }).to_string()),
            (json, json!({ "user": "ann", "message": MYSQL }).to_string()),
            (json, json!({ "from": "2026-12-01", "to": "2026-12-24", "message": MYSQL }).to_string()),
            (json, json!({ "user_id": 7, "owner": "ann", "detail": JAVA }).to_string()),
            (json, json!({ "by": "name", "msg": MYSQL }).to_string()),
            // One of a list that failed.
            (json, json!({ "messages": [{ "type": "error", "text": MYSQL }] }).to_string()),
            (json, json!({ "results": [{ "row": 7, "status": "failed", "reason": MYSQL }] }).to_string()),
            (json, json!({ "results": [{ "id": 7, "errmsg": MYSQL }, { "id": 8 }] }).to_string()),
            (json, json!({ "data": { "pay": { "userErrors": [{ "field": "id", "message": MYSQL }] } } }).to_string()),
            (json, json!({ "failed": [{ "id": 7, "why": JAVA }] }).to_string()),
            (json, json!({ "title": "Pay", "detail": MYSQL, "id": 7 }).to_string()),
            (json, json!({ "name": "SequelizeDatabaseError", "id": 7, "text": MYSQL }).to_string()),
            (json, json!([{ "command": "insert", "data": "<br />\n<b>Warning</b>:  Undefined variable $a in <b>/srv/shop/a.php</b> on line <b>7</b><br />\n" }]).to_string()),
            (json, json!({ "content": text(PYTHON), "isError": true }).to_string()),
            (json, json!({ "timestamp": ago, "message": JAVA }).to_string()),
            (json, json!({ "lang": "en", "message": PYTHON }).to_string()),
            (json, json!({ "error": format!("2026-12-28 10:15:30 ERROR {PYTHON}") }).to_string()),
            ("text/tab-separated-values", format!("time\terror\n7\tx\n{JAVA}")),
            (json, json!({ "error": "The shop behind it failed", "responseBody": PYTHON }).to_string()),
            // A file with one object in each line is a log that is served.
            ("text/plain", format!("{}\n{}\n", json!({ "message": "starts" }), json!({ "message": JAVA }))),
            (json, json!([{ "timestamp": ago, "status": 500, "trace": JAVA }]).to_string()),
            (json, json!({ "errors": [{ "timestamp": ago, "severity": "error", "message": JAVA }] }).to_string()),
            (json, json!({ "code": 1, "killed": false, "signal": null, "cmd": "python export.py", "stdout": "", "stderr": PYTHON }).to_string()),
            (json, json!({ "error": "The export failed", "stderr": PYTHON }).to_string()),
            (json, json!({ "status": "failed", "duration": 12, "error": NODE }).to_string()),
            (json, json!({ "widgets": [{ "name": "Orders", "updated_at": ago, "error": MYSQL }] }).to_string()),
            (json, json!({ "type": "error", "content": PYTHON }).to_string()),
            (json, json!({ "result": { "content": [{ "text": PYTHON }], "isError": true }, "id": 7 }).to_string()),
            (json, json!({ "success": false, "results": [{ "id": 7, "message": JAVA }] }).to_string()),
            (json, json!({ "items": [{ "id": 7, "name": "Pay", "error": NODE }] }).to_string()),
            (json, json!({ "error": { "details": [{ "id": 7, "text": NODE }] } }).to_string()),
            (json, json!({ "status": "error", "message": MYSQL }).to_string()),
            (json, json!({ "code": 500, "data": { "id": 7, "name": "Pay", "detail": JAVA } }).to_string()),
            ("text/csv", format!("id,total\n7,12\n{PYTHON}")),
            ("text/csv", format!("id,\"to,tal\"\n7,\"1,2\"\n{PYTHON}")),
            ("application/xml", format!("<answer><failure>{JAVA}</failure></answer>")),
        ] {
            let found = listed("example.com", 200, "/a", kind, &body);
            assert_eq!(found.len(), 1, "{body}: {found:?}");
        }
    }

    /// One of a list that says nothing of itself: data, or what the server says
    /// of that one. It is listed, and matters less.
    #[test]
    fn an_error_in_one_thing_of_a_list_is_listed_a_step_lower() {
        const IN_DOUBT: &str = "It stands in data, so the app may only keep it.";
        for body in [
            json!({ "code": 0, "data": { "rows": [{ "a": { "b": { "seen": NODE } } }] } }),
            json!({ "responses": [{ "id": "7", "body": { "message": MYSQL } }] }),
            json!({ "id": 7, "name": "Import", "error_msg": MYSQL }),
            json!([{ "command": "alert", "text": MYSQL }]),
        ] {
            let body = body.to_string();
            let found = findings("example.com", 200, "/a", "application/json", &body);
            let [it] = &found[..] else {
                panic!("{body}: {found:?}")
            };
            assert!(it.severity == Severity::Low, "{body}: {found:?}");
            assert!(it.detail.ends_with(IN_DOUBT), "{body}: {found:?}");
            // Where the answer failed, nothing is in doubt.
            let found = findings("example.com", 500, "/a", "application/json", &body);
            assert!(!found[0].detail.contains(IN_DOUBT), "{body}: {found:?}");
        }
        // Words of a person before it.
        let body = json!({ "docs": [{ "text": format!("If you see {MYSQL}, then quote it.") }] });
        let body = body.to_string();
        assert_eq!(
            listed("example.com", 200, "/a", "application/json", &body),
            [""; 0]
        );
    }

    #[test]
    fn what_the_request_sent_is_not_the_servers() {
        let sent = "/echo?note=Traceback%20(most%20recent%20call%20last)%3A%0A%20%20File%20%22/srv/shop/orders.py%22%2C%20line%2012%2C%20in%20show";
        let body = json!({ "note": PYTHON }).to_string();
        for status in [200, 500] {
            let found = listed("example.com", status, sent, "application/json", &body);
            assert_eq!(found, [""; 0], "{status}");
            let found = listed("example.com", status, "/echo", "application/json", &body);
            assert_eq!(found.len(), 1, "{status}");
        }
    }

    #[test]
    fn a_host_that_keeps_code_and_questions_shows_those_of_others() {
        // A company's own, and each that is known by its name.
        let own = [
            "gitlab.example.com",
            "paste.example.com:8443",
            "GIT.example.com",
        ];
        let known: Vec<String> = HOSTS.iter().map(|host| format!("raw.{host}")).collect();
        for host in own
            .into_iter()
            .chain(HOSTS.iter().copied())
            .chain(known.iter().map(String::as_str))
        {
            for body in [PHP, PYTHON] {
                assert_eq!(
                    listed(host, 200, "/ann/shop/a", "text/plain", body),
                    [""; 0],
                    "{host}"
                );
            }
            // The page of an error is its own.
            assert_eq!(
                listed(host, 500, "/ann/shop/a", "text/plain", PYTHON).len(),
                1,
                "{host}"
            );
        }
        for host in [
            "example.com",
            "digit.example.com",
            "notgithub.com.example.com",
        ] {
            assert_eq!(
                listed(host, 200, "/ann/shop/a", "text/plain", PHP).len(),
                1,
                "{host}"
            );
        }
        for (path, found) in [
            ("/ann/shop/-/raw/main/index.php", 0),
            ("/npm/shop@1.2.0/index.php", 0),
            ("/@ann/shop@v2/index.php", 1),
        ] {
            let listed = listed("example.com", 200, path, "text/plain", PHP);
            assert_eq!(listed.len(), found, "{path}");
        }
    }

    // The nearest answers that are the server's own.
    #[test]
    fn what_the_server_says_of_itself_is_listed() {
        for (path, kind, body) in [
            ("/a", "text/plain", PYTHON.to_string()),
            ("/config.php.bak", "text/plain", PHP.to_string()),
            (
                "/a",
                "application/json",
                json!({ "ok": false, "trace": JAVA }).to_string(),
            ),
            (
                "/a",
                "application/json",
                json!({ "error": { "description": JAVA } }).to_string(),
            ),
            (
                "/a",
                "application/json",
                json!({ "errors": [{ "title": MYSQL }] }).to_string(),
            ),
            (
                "/a",
                "application/json",
                json!({ "code": 500, "description": JAVA }).to_string(),
            ),
            (
                "/a",
                "application/json",
                json!({ "title": NODE, "status": 500 }).to_string(),
            ),
            (
                "/a",
                "application/json",
                json!({ "success": false, "body": NODE }).to_string(),
            ),
            (
                "/a",
                "application/json",
                json!({ "statusCode": 502, "body": NODE }).to_string(),
            ),
            (
                "/a",
                "application/json",
                json!({ "message": NODE, "user": null }).to_string(),
            ),
            // A sample that ended before it, and a sentence with a fence.
            (
                "/a",
                "application/json",
                json!({ "log": format!("<pre>ok</pre> {JAVA}") }).to_string(),
            ),
            ("/a", "text/plain", format!("a ``` b\n{PYTHON}")),
            // A tool that failed, as its server tells an assistant.
            (
                "/mcp",
                "text/event-stream",
                format!(
                    "event: message\ndata: {}\n\n",
                    json!({ "jsonrpc": "2.0", "id": 7, "result": {
                        "content": [{ "type": "text", "text": MYSQL }], "isError": true } })
                ),
            ),
            (
                "/graphql",
                "application/json",
                json!({ "errors": [{ "message": "\nInvalid `this.prisma.order.findMany()` invocation in\n/srv/a.js:4:3\n\nUnknown argument `role`." }] })
                    .to_string(),
            ),
            // The query or the call that a driver puts before what it says.
            (
                "/a",
                "application/json",
                json!({ "message": format!("select * from `a`\n\nwhere `b - {MYSQL}") })
                    .to_string(),
            ),
        ] {
            let found = listed("example.com", 200, path, kind, &body);
            assert_eq!(found.len(), 1, "{path} {body}: {found:?}");
        }
    }

    #[test]
    fn a_place_is_told_in_a_body_that_is_cut_off_or_has_other_letters() {
        for before in ["", "가나다", "😀", "\u{3000}", "\u{a0}"] {
            let whole =
                json!({ before: { "cooked": format!("{before}```{before}{JAVA}{before}") } })
                    .to_string();
            let record: TransactionRecord = TransactionRecord::http(
                chrono::Utc::now(),
                "GET".into(),
                "https".into(),
                "example.com".into(),
                format!("/{before}"),
                Some(200),
                1,
                serde_json::from_value(json!({})).unwrap(),
                None,
                vec![],
                None,
                None,
            );
            for (at, _) in whole.char_indices() {
                for body in [&whole[..at], &whole[at..]] {
                    let answer = json!({ "headers": [], "body_preview": body });
                    let response = serde_json::from_value(answer).unwrap();
                    let answer = Answer::new(&record, &response);
                    answer.is_of_others();
                    for (at, letter) in body.char_indices() {
                        answer.is_quoted(at..at + letter.len_utf8());
                        answer.is_in_a_sample(at);
                        answer.is_behind_words(at);
                    }
                }
            }
        }
    }
}
