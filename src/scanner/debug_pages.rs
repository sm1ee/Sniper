//! Pages that a framework shows to its developers: the page of an error with
//! the source around it, a console, a toolbar, a profiler, a log of requests,
//! and a server for development. Each is told by a piece of its own markup. An
//! article that shows the same has it with `&lt;`, or in `<pre>` or `<code>`.

use std::{ops::Range, sync::LazyLock};

use aho_corasick::AhoCorasick;

use super::{
    failures::{DATABASE, PHP_ERROR, TEMPLATE},
    host_is_loopback, is_html_page_response, javascript_or_css_response, next_char_boundary,
    quoted::Answer,
    words::{FirstWords, Of},
    Severity,
};
use crate::model::{MessageRecord, TransactionRecord};

/// With what status a mark counts.
#[derive(Clone, Copy, PartialEq)]
enum When {
    Failed,
    /// Where the words of an error page say it already.
    Fine,
    Always,
}
use When::{Always, Failed, Fine};

pub(super) struct Page {
    pub(super) title: &'static str,
    pub(super) severity: Severity,
    when: When,
    /// The page has all of these. The first is the evidence.
    marks: &'static [&'static str],
    pub(super) detail: &'static str,
}

const fn page(
    title: &'static str,
    severity: Severity,
    when: When,
    marks: &'static [&'static str],
    detail: &'static str,
) -> Page {
    Page {
        title,
        severity,
        when,
        marks,
        detail,
    }
}

const HANGFIRE: &str = "Hangfire dashboard exposed";
const HANGFIRE_IS: &str =
    "The page lists the jobs of the server with their arguments, and can start or delete them.";
const VITE: &str = "Vite development server exposed";
const NEXT: &str = "Next.js development server exposed";
const WEBPACK: &str = "webpack development server exposed";

const COVERAGE: &str = "Report of code coverage exposed";
const COVERAGE_IS: &str = "The page shows the source code of the app line by line, or names its files, with what no test runs. The other files of the report stand beside it.";

const HIGH: Severity = Severity::High;
const MEDIUM: Severity = Severity::Medium;
const LOW: Severity = Severity::Low;

const WERKZEUG_CONSOLE: &str = "The server runs in debug mode, and its error page shows the source around each frame, and has a console that runs Python for whoever knows its PIN.";
const DJANGO: &str = "The server runs in debug mode, and its error page shows its routes, or its settings and the source around each frame of the trace.";
const DJANGO_ON: &str = "The page says that Django runs in debug mode. An error on the same server shows its settings and the source around each frame, and an address that is not there shows its routes.";
const LARAVEL: &str = "The server runs in debug mode, and its error page shows the source around each frame of the trace, the queries and the environment.";
const SYMFONY: &str =
    "The server runs in debug mode, and its error page shows the source around each frame of the trace.";
const RAILS: &str = "The server runs in debug mode, and its error page shows the source around the error, the parameters and the session.";
const ROUTES: &str = "The server runs in debug mode, and this page lists every route of the app.";
const SOURCE: &str = "The server runs in debug mode, and its error page shows the source around the error, with the path of the file.";
const SOURCE_AND_ENVIRONMENT: &str = "The server runs in debug mode, and its error page shows the source around each frame of the trace, and the request with its cookies and the environment of the server.";
const ASPNET: &str = "The server runs in debug mode, and its error page shows the source around the error and the trace.";
const ASPNET_DETAILS: &str = "The server gives the details of an error to everybody (customErrors is off): the exception, the trace, and the source where it has it.";
const QUARKUS: &str = "The server runs in development mode. The page shows the trace of an error, or every endpoint for an address that is not there, and `/q/dev-ui` stands beside it.";
const COLDFUSION: &str =
    "The error page shows the path of the template, the source around the error and the trace.";
const TOOLBAR: &str = "The app runs in development mode and puts its toolbar into each page. Behind it stand the queries, the sessions and the requests of everybody.";
const DEV_SERVER: &str = "This is a server for development, not a build for production. It gives out the source of the app as it was written, and an error shows paths of the server.";
const PHP_SHOWN: &str =
    "The page has an error that PHP shows to everybody. It shows the path of the script and its line.";
const ASP_SHOWN: &str = "The page has an error of Classic ASP. It shows the path of the script and its line, and where the script does not compile, its source.";

/// The gravest first: a page has one finding.
static PAGES: &[Page] = &[
    // What runs code, or shows what others sent.
    page(
        "Werkzeug console exposed",
        HIGH,
        Failed,
        &["The debugger caught an exception in your WSGI application", "EVALEX = true"],
        WERKZEUG_CONSOLE,
    ),
    page(
        "Werkzeug console exposed",
        HIGH,
        Always,
        &["// Werkzeug Debugger</title>", "EVALEX = true"],
        WERKZEUG_CONSOLE,
    ),
    page(
        "Rails console exposed",
        HIGH,
        Always,
        &["data-mount-point='/__web_console'"],
        "The page has a console that runs Ruby on the server, for whoever comes from an address that it allows.",
    ),
    page(
        "Jenkins script console exposed",
        HIGH,
        Fine,
        &["execute it on the server", "Groovy script", "name=\"script\""],
        "The page runs Groovy on the server for whoever opens it, and Groovy runs commands. The logins that Jenkins keeps can be decrypted with it.",
    ),
    page(
        "Cisco console exposed",
        HIGH,
        Fine,
        &["command completed.", "/level/15/exec/"],
        "The web server of the device runs its commands with all rights for whoever asks. `show running-config` gives its settings with their passwords, and `configure` changes them.",
    ),
    page(
        "Better Errors console exposed",
        HIGH,
        Failed,
        &["<!-- generated by Better Errors in "],
        "The error page shows the source around each frame and the request, and can have a console that runs Ruby in each frame.",
    ),
    page(
        "Struts debug page in response",
        HIGH,
        Failed,
        &["You are seeing this page because development mode is enabled."],
        "Struts runs in development mode (devMode). Its parameter `debug=command` runs OGNL, which is code, on the server.",
    ),
    page(
        "ASP.NET trace exposed",
        HIGH,
        Always,
        &["<a href=\"Trace.axd?clear=1\""],
        "The page lists the last requests of every visitor. Each has its cookies, its session and its form.",
    ),
    page(
        "ASP.NET trace exposed",
        HIGH,
        Always,
        &["<h1>Application Trace</h1>", "class=\"tracecontent\""],
        "The page lists the last requests of every visitor. Each has its cookies, its session and its form.",
    ),
    page(
        "ELMAH error log exposed",
        HIGH,
        Always,
        &["Error Log for <span id=\"ApplicationName\""],
        "The page lists the errors of the server. Each has the cookies and the form of the visitor who met it.",
    ),
    page(
        "Symfony profiler exposed",
        HIGH,
        Always,
        &["<title>Symfony Profiler</title>"],
        "The profiler has the requests of every visitor, with their cookies, sessions and queries, and phpinfo.",
    ),
    page(
        "Laravel Telescope exposed",
        HIGH,
        Always,
        &["window.Telescope = {"],
        "Telescope has the requests of every visitor, with their sessions, queries, mails and log lines.",
    ),
    // Its menu, or the settings that its script reads: an article has the
    // same title.
    page(HANGFIRE, HIGH, Fine, &["Hangfire Dashboard</title>", "/recurring\""], HANGFIRE_IS),
    page(HANGFIRE, HIGH, Fine, &["Hangfire Dashboard</title>", "hangfireConfig"], HANGFIRE_IS),
    page(HANGFIRE, HIGH, Fine, &["Hangfire Dashboard</title>", "pollInterval"], HANGFIRE_IS),
    page(
        "Sidekiq dashboard exposed",
        HIGH,
        Always,
        &["Sidekiq</title>", "<body class=\"admin\""],
        "The page lists the jobs of the server with their arguments, and can delete them or run them again.",
    ),
    page(
        "Celery dashboard exposed",
        HIGH,
        Always,
        &["<title>Flower</title>", "id=\"workers-table\""],
        "Flower lists the tasks of the server with their arguments, and can stop its workers.",
    ),
    page(
        "Database console exposed",
        LOW,
        Always,
        &[" - Adminer</title>", "auth[driver]"],
        "Adminer signs in to any database that the server reaches, with a name and a password.",
    ),
    page(
        "Laravel Horizon exposed",
        MEDIUM,
        Always,
        &["window.Horizon = {"],
        "Horizon lists the jobs of the server with what each was given, and can start them again.",
    ),
    page(
        "Druid monitor exposed",
        MEDIUM,
        Always,
        &["<title>Druid Stat Index</title>"],
        "The page has the queries of the app, the addresses that it answered, and the sessions of its visitors.",
    ),
    page(
        "JavaMelody monitor exposed",
        MEDIUM,
        Always,
        &["?resource=monitoring.css"],
        "The page has the requests and the queries of the app, its sessions and its threads.",
    ),
    page(
        "Go request trace exposed",
        MEDIUM,
        Always,
        &["<h1>/debug/requests</h1>"],
        "The page has the last requests of every client, with their arguments and what the server did for them.",
    ),
    page(
        "Go request trace exposed",
        MEDIUM,
        Always,
        &["<h1>/debug/events</h1>"],
        "The page has the last events of the server, with its connections and the addresses behind it.",
    ),
    page(
        "HAProxy statistics exposed",
        LOW,
        Always,
        &["<title>Statistics Report for HAProxy</title>"],
        "The page names the servers behind the proxy, and which of them are up.",
    ),
    // The page of an error, with the source.
    page(
        "Werkzeug debug page in response",
        MEDIUM,
        Failed,
        &["The debugger caught an exception in your WSGI application"],
        "The server runs in debug mode, and its error page shows the source around each frame of the trace.",
    ),
    page(
        "Werkzeug debug page in response",
        MEDIUM,
        Failed,
        &["// Werkzeug Debugger</title>"],
        "The server runs in debug mode, and its error page shows the source around each frame of the trace.",
    ),
    page("Django debug page in response", MEDIUM, Failed, &["<code>DEBUG = True</code>"], DJANGO),
    // The first page of a body that was cut off.
    page(
        "Django debug page in response",
        MEDIUM,
        Failed,
        &["<th scope=\"row\">Exception Location:</th>"],
        DJANGO,
    ),
    page(
        "Django debug page in response",
        MEDIUM,
        Failed,
        &["<code>DEBUG =\n  True</code> in your Django settings file"],
        DJANGO_ON,
    ),
    page(
        "Django debug page in response",
        MEDIUM,
        Always,
        &["DEBUG=True</a> is in your settings file"],
        DJANGO_ON,
    ),
    page(
        "Starlette debug page in response",
        MEDIUM,
        Failed,
        &["class=\"traceback-container\""],
        SOURCE,
    ),
    page("Laravel debug page in response", MEDIUM, Failed, &["window.ignite"], LARAVEL),
    page(
        "Laravel debug page in response",
        MEDIUM,
        Failed,
        &["includeVendorFrames = !includeVendorFrames"],
        LARAVEL,
    ),
    page(
        "Laravel debug page in response",
        MEDIUM,
        Failed,
        &["Whoops! There was an error.", "Environment &amp; details"],
        "The server runs in debug mode, and its error page shows the source around each frame of the trace, and the environment.",
    ),
    page(
        "Symfony debug page in response",
        MEDIUM,
        Failed,
        &["<title>Symfony Exception</title>"],
        SYMFONY,
    ),
    page(
        "Symfony debug page in response",
        MEDIUM,
        Failed,
        &["Symfony Exception", "sf-dump"],
        SYMFONY,
    ),
    page(
        "Symfony debug page in response",
        MEDIUM,
        Failed,
        &["</svg> Symfony Exception</h1>"],
        SYMFONY,
    ),
    page(
        "Tracy debug page in response",
        MEDIUM,
        Failed,
        &["content=\"Tracy by Nette Framework\""],
        SOURCE_AND_ENVIRONMENT,
    ),
    page(
        "CakePHP debug page in response",
        MEDIUM,
        Failed,
        &["If you want to customize this error message, create"],
        SOURCE,
    ),
    page(
        "CodeIgniter debug page in response",
        MEDIUM,
        Failed,
        &["Environment: development", "CodeIgniter: "],
        SOURCE_AND_ENVIRONMENT,
    ),
    page(
        "Yii debug page in response",
        MEDIUM,
        Failed,
        &["<li class=\"call-stack-item\""],
        SOURCE_AND_ENVIRONMENT,
    ),
    page(
        "Yii debug page in response",
        MEDIUM,
        Failed,
        &["<div class=\"trace-file\">", "<div class=\"traces\">"],
        SOURCE,
    ),
    page(
        "ThinkPHP debug page in response",
        MEDIUM,
        Failed,
        &["<a class=\"toggle\" title=\"/", "class=\"exception"],
        SOURCE_AND_ENVIRONMENT,
    ),
    page(
        "Drupal debug page in response",
        MEDIUM,
        Failed,
        &["<pre class=\"backtrace\">", "<em class=\"placeholder\">"],
        "The site shows every error to everybody, with the trace, the file and the line.",
    ),
    page(
        "Rails debug page in response",
        MEDIUM,
        Failed,
        &["<title>Action Controller: Exception caught</title>"],
        RAILS,
    ),
    page("Rails debug page in response", MEDIUM, Failed, &["<p><code>Rails.root: /"], RAILS),
    page("Rails debug page in response", MEDIUM, Always, &["<table id='route_table'"], ROUTES),
    page(
        "Rails debug page in response",
        MEDIUM,
        Always,
        &["<td class=\"name\">Rails version</td>"],
        "The server runs in debug mode, and this page lists its versions, its middleware and its folder. `/rails/info/routes` lists every route.",
    ),
    page(
        "Sinatra debug page in response",
        MEDIUM,
        Failed,
        &["/__sinatra__/500.png"],
        SOURCE_AND_ENVIRONMENT,
    ),
    page(
        "Sinatra development mode in response",
        LOW,
        Failed,
        &["/__sinatra__/404.png"],
        "Only the development mode of Sinatra has this page. It gives nothing away, but an error on the same server shows the source, the cookies and the environment.",
    ),
    page(
        "Rack debug page in response",
        MEDIUM,
        Failed,
        &["<h2>Traceback <span>(innermost first)</span></h2>"],
        SOURCE_AND_ENVIRONMENT,
    ),
    page(
        "ASP.NET debug page in response",
        MEDIUM,
        Failed,
        &["<b> Source File: </b>", "<b>Stack Trace:</b>"],
        ASPNET,
    ),
    page(
        "ASP.NET debug page in response",
        MEDIUM,
        Failed,
        &["<b> Exception Details: </b>"],
        ASPNET_DETAILS,
    ),
    page(
        "ASP.NET debug page in response",
        MEDIUM,
        Failed,
        &["<b> Compiler Error Message: </b>"],
        ASPNET_DETAILS,
    ),
    page(
        "ASP.NET debug page in response",
        MEDIUM,
        Failed,
        &["<b> Parser Error Message: </b>"],
        ASPNET_DETAILS,
    ),
    // Whatever the language of the server: a frame of the trace, and the line
    // of the source that failed.
    page(
        "ASP.NET debug page in response",
        MEDIUM,
        Failed,
        &["<h2> <i>", " size=1 color=silver></H1>", ") +"],
        ASPNET_DETAILS,
    ),
    page(
        "ASP.NET debug page in response",
        MEDIUM,
        Failed,
        &["<h2> <i>", " size=1 color=silver></H1>", "<font color=red>"],
        ASPNET_DETAILS,
    ),
    page(
        "ASP.NET Core debug page in response",
        MEDIUM,
        Failed,
        &["<h1>An unhandled exception occurred while processing the request.</h1>"],
        "The app runs in development mode. Its error page shows the trace with the source around each frame, and the cookies and headers of the request.",
    ),
    page(
        "Quarkus debug page in response",
        MEDIUM,
        Failed,
        &["onload=\"showDefaultStackTraceOrder();\""],
        QUARKUS,
    ),
    // The page for production has the same id, and no source.
    page(
        "Play debug page in response",
        MEDIUM,
        Failed,
        &["<body id=\"play-error-page\">", "data-file=\""],
        SOURCE,
    ),
    page(
        "Play debug page in response",
        MEDIUM,
        Failed,
        &["<p id=\"detail\"", "These routes have been tried, in this order:"],
        "The app runs in development mode, and the page lists its routes with the code behind each.",
    ),
    page(
        "JSF debug page in response",
        MEDIUM,
        Failed,
        &["- Generated by Mojarra/Facelets</div>"],
        "JSF runs in its development stage. The page shows the trace, and the tree of the page with its values.",
    ),
    page(
        "Phoenix debug page in response",
        MEDIUM,
        Failed,
        &["role=\"stack-trace-details\""],
        SOURCE_AND_ENVIRONMENT,
    ),
    page(
        "Revel debug page in response",
        MEDIUM,
        Failed,
        &["<div id=\"source\" class=\"block\">"],
        SOURCE,
    ),
    page(
        "ColdFusion debug page in response",
        MEDIUM,
        Always,
        &["<table id=\"-lucee-err\""],
        COLDFUSION,
    ),
    page(
        "ColdFusion debug page in response",
        MEDIUM,
        Always,
        &["The error occurred in <b>/", ": line "],
        COLDFUSION,
    ),
    page(
        "ColdFusion debug page in response",
        MEDIUM,
        Always,
        &["The error occurred in <b>C:\\", ": line "],
        COLDFUSION,
    ),
    page(
        "Python debug page in response",
        MEDIUM,
        Always,
        &["A problem occurred in a Python script.  Here is the sequence of"],
        "The page is one of cgitb. It shows the source around each frame of the trace, and the values of the variables there.",
    ),
    page(
        "Python error message in response",
        LOW,
        Always,
        &["<p>A problem occurred in a Python script."],
        "The page is one of cgitb, which wrote the trace to a file. It can show the path of that file on the server.",
    ),
    // A toolbar on a page that works.
    page(
        "Laravel debug toolbar in response",
        MEDIUM,
        Always,
        &["phpdebugbar.addDataSet({"],
        "The page has the queries, the session and the user of this request in it. `/_debugbar/open` can list the requests of everybody.",
    ),
    page("Symfony debug toolbar in response", MEDIUM, Always, &["<div id=\"sfwdt"], TOOLBAR),
    page(
        "Django debug toolbar in response",
        MEDIUM,
        Always,
        &["id=\"djDebug\""],
        TOOLBAR,
    ),
    page(
        "Yii debug toolbar in response",
        MEDIUM,
        Always,
        &["<div id=\"yii-debug-toolbar\""],
        TOOLBAR,
    ),
    page("Flask debug toolbar in response", MEDIUM, Always, &["id=\"flDebug\""], TOOLBAR),
    page(
        "MiniProfiler toolbar in response",
        LOW,
        Always,
        &["id=\"mini-profiler\""],
        "The page shows how long it took, step by step, and links to the queries that it made.",
    ),
    // One error in a page.
    page(
        TEMPLATE,
        MEDIUM,
        Always,
        &["<!-- FREEMARKER ERROR MESSAGE STARTS HERE -->"],
        "FreeMarker could not fill in a template, and the page has its error, with the name of the template and its line. Input that becomes a part of a template can run code on the server.",
    ),
    page(
        DATABASE,
        MEDIUM,
        Always,
        &["<p class=\"wpdberror\">"],
        "WordPress shows a query that the database could not read, and what the database says of it.",
    ),
    page(
        DATABASE,
        MEDIUM,
        Always,
        &["<h1>A Database Error Occurred</h1>"],
        "CodeIgniter shows a query that the database could not read, what the database says of it, and the path of the file.",
    ),
    // An article has to write `&lt;` here, or the name is lost.
    page(
        TEMPLATE,
        MEDIUM,
        Always,
        &["\" at <.", ": executing \"", "template: "],
        "Go could not fill in a template, and the answer has its error. It shows the names of fields and types of the app.",
    ),
    page(
        "PHP stack trace in response",
        MEDIUM,
        Always,
        &["<table class='xdebug-error xe-"],
        "Xdebug shows an error to everybody, with the paths of the scripts and the calls that led to it.",
    ),
    page(PHP_ERROR, LOW, Always, &["<h4>A PHP Error was encountered</h4>"], PHP_SHOWN),
    page(PHP_ERROR, LOW, Always, &["<div class=\"cake-error\">"], PHP_SHOWN),
    page(
        "Perl error message in response",
        LOW,
        Always,
        &["<h1>Software error:</h1>\n<pre>"],
        "The page has an error that CGI::Carp shows to everybody. It shows the path of the script and its line.",
    ),
    page(
        "Classic ASP error in response",
        LOW,
        Fine,
        &["<font face=\"Arial\" size=2>error '"],
        ASP_SHOWN,
    ),
    page(
        "IIS detailed error page in response",
        LOW,
        Failed,
        &["Physical Path", "Detailed Error Information", "Logon Method"],
        "IIS gives its detailed error page to everybody. It shows the folder on the disk, the handler and the account.",
    ),
    // A server for development.
    page(VITE, MEDIUM, Always, &["src=\"/@vite/client\"></script>"], DEV_SERVER),
    page(VITE, MEDIUM, Failed, &["is outside of Vite serving allow list."], DEV_SERVER),
    page(VITE, MEDIUM, Failed, &["} = await import(\"/@vite/client\")"], DEV_SERVER),
    page(NEXT, MEDIUM, Always, &["\"buildId\":\"development\""], DEV_SERVER),
    page(NEXT, MEDIUM, Always, &["/_next/static/chunks/app-pages-internals.js"], DEV_SERVER),
    page(NEXT, MEDIUM, Failed, &["\"webpack-internal:///(rsc)/"], DEV_SERVER),
    page(NEXT, MEDIUM, Failed, &["\\\"webpack-internal:///(rsc)/"], DEV_SERVER),
    page(WEBPACK, MEDIUM, Always, &["<h1>Assets Report:</h1>"], DEV_SERVER),
    // A report of tests, with the source that they ran.
    page(
        COVERAGE,
        MEDIUM,
        Fine,
        &[": Go Coverage Report</title>"],
        COVERAGE_IS,
    ),
    page(
        COVERAGE,
        MEDIUM,
        Fine,
        &["<title>Code coverage report for "],
        COVERAGE_IS,
    ),
    page(
        COVERAGE,
        MEDIUM,
        Fine,
        &["<title>LCOV - "],
        COVERAGE_IS,
    ),
    page(
        COVERAGE,
        MEDIUM,
        Fine,
        &["<title>Coverage for "],
        COVERAGE_IS,
    ),
    page(
        COVERAGE,
        MEDIUM,
        Fine,
        &["<title>Code Coverage for /"],
        COVERAGE_IS,
    ),
    page(
        COVERAGE,
        MEDIUM,
        Fine,
        &["jacoco-resources/"],
        COVERAGE_IS,
    ),
];

/// The first mark of each page that an answer can be that succeeded. Nearly every
/// one has none of them.
pub(super) fn of_a_fine_page() -> impl Iterator<Item = &'static str> {
    let fine = PAGES.iter().filter(|page| page.when != Failed);
    fine.map(|page| page.marks[0])
}

/// The gravest page that the answer is, and its mark there.
pub(super) fn find(
    record: &TransactionRecord,
    response: &MessageRecord,
    answer: &Answer,
    words: &FirstWords,
) -> Option<(&'static Page, Range<usize>)> {
    let body = &response.body_preview;
    if !is_html_page_response(response) {
        return None;
    }
    /// Each mark once, whatever number of pages has it.
    static MARKS: LazyLock<(Vec<&str>, AhoCorasick)> = LazyLock::new(|| {
        let mut marks: Vec<_> = PAGES.iter().flat_map(|page| page.marks).copied().collect();
        marks.sort_unstable();
        marks.dedup();
        let all = AhoCorasick::new(&marks).expect("valid marks of debug pages");
        (marks, all)
    });
    let failed = record.status.unwrap_or(0) >= 400;
    if !failed && !words.has(Of::DebugPages) {
        return None;
    }
    let mut places: Vec<Option<usize>> = vec![None; MARKS.0.len()];
    for mark in MARKS.1.find_overlapping_iter(body) {
        let place = &mut places[mark.pattern()];
        // The page of an error shows its trace in a sample itself.
        if place.is_none() && (failed || !answer.is_in_a_sample(mark.start())) {
            *place = Some(mark.start());
        }
    }
    let place = |mark: &str| places[MARKS.0.binary_search(&mark).ok()?];
    PAGES.iter().find_map(|page| {
        let counts = match page.when {
            Failed => failed,
            Fine => !failed,
            Always => true,
        };
        // Whoever develops here runs one of these.
        let own = [VITE, NEXT, WEBPACK].contains(&page.title) && host_is_loopback(&record.host);
        let whole = counts && !own && page.marks.iter().all(|mark| place(mark).is_some());
        let mark = page.marks.first().filter(|_| whole)?;
        if answer.was_sent(mark) {
            return None;
        }
        let at = place(mark)?;
        Some((page, at..at + mark.len()))
    })
}

/// Whether a script says of itself that it was built for development: its first
/// lines say so, and it holds the source of the app.
pub(super) fn development_script(
    record: &TransactionRecord,
    response: &MessageRecord,
) -> Option<(&'static str, usize)> {
    if host_is_loopback(&record.host) || !javascript_or_css_response(record, response) {
        return None;
    }
    let body = &response.body_preview;
    let head = &body[..next_char_boundary(body, body.len().min(1000))];
    [
        (WEBPACK, " * ATTENTION: The \"eval\" devtool has been used"),
        (VITE, "import.meta.env = {\"BASE_URL\""),
    ]
    .into_iter()
    .find_map(|(title, mark)| Some((title, head.find(mark)?)))
}

pub(super) const DEVELOPMENT: &str = DEV_SERVER;

/// Whether a finding is of the whole host, whichever page showed it.
pub(super) fn is_of_the_host(title: &str) -> bool {
    [
        "debug page in response",
        "toolbar in response",
        "development mode in response",
        "console exposed",
        "development server exposed",
        "profiler exposed",
        "dashboard exposed",
        "monitor exposed",
        "statistics exposed",
        "Horizon exposed",
        "Telescope exposed",
        "trace exposed",
        "error log exposed",
        "code coverage exposed",
    ]
    .iter()
    .any(|end| title.ends_with(end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::failures::tests::{listed, with_letters, HTML};

    // Each page of a tool would add one, and each page that has a toolbar.
    #[test]
    fn a_tool_is_one_finding_of_its_host() {
        let is_a_tool = |title: &str| title.ends_with(" exposed") || title.contains(" toolbar ");
        for page in PAGES.iter().filter(|it| is_a_tool(it.title)) {
            assert!(is_of_the_host(page.title), "{}", page.title);
        }
    }

    /// A short page of each rule.
    const SHOWN: &[(u16, &str, &str, Severity)] = &[
        (500, "<title>KeyError: 'id' // Werkzeug Debugger</title><script>var CONSOLE_MODE = false, EVALEX = true,", "Werkzeug console exposed", HIGH),
        (500, "<script>EVALEX = true</script><p>The debugger caught an exception in your WSGI application.", "Werkzeug console exposed", HIGH),
        (200, "<title>Console // Werkzeug Debugger</title><script>var CONSOLE_MODE = true, EVALEX = true,", "Werkzeug console exposed", HIGH),
        (500, "<title>KeyError: 'id' // Werkzeug Debugger</title><script>var EVALEX = false,", "Werkzeug debug page in response", MEDIUM),
        (500, "<p>The debugger caught an exception in your WSGI application.", "Werkzeug debug page in response", MEDIUM),
        (500, "<div id=console data-mount-point='/__web_console' data-session-id='1'>", "Rails console exposed", HIGH),
        (500, "<!-- generated by Better Errors in 0.1s --><title>NoMethodError at /orders/2</title>", "Better Errors console exposed", HIGH),
        (200, "<title>Jenkins</title><p>Type in an arbitrary <a href=\"x\">Groovy script</a> and execute it on the server.<textarea id=\"script\" name=\"script\">", "Jenkins script console exposed", HIGH),
        (200, "<TITLE>sw1 /level/15/exec/-/show/running-config/CR</TITLE><PRE><HR>hostname sw1</PRE><HR>command completed.", "Cisco console exposed", HIGH),
        (200, "<title>auth: Go Coverage Report</title><pre class=\"file\">package auth", "Report of code coverage exposed", MEDIUM),
        (200, "<title>Code coverage report for src/pay.js</title>", "Report of code coverage exposed", MEDIUM),
        (200, "<title>LCOV - shop.info - src/pay.c</title>", "Report of code coverage exposed", MEDIUM),
        (200, "<title>Coverage for shop/pay.py: 81%</title>", "Report of code coverage exposed", MEDIUM),
        (200, "<title>Code Coverage for /srv/shop/src</title>", "Report of code coverage exposed", MEDIUM),
        (200, "<link href=\"../jacoco-resources/report.css\"><pre class=\"source lang-java linenums\">package shop;", "Report of code coverage exposed", MEDIUM),
        (500, "<title>Struts Problem Report</title><p>You are seeing this page because development mode is enabled.", "Struts debug page in response", HIGH),
        (200, "<h1>Application Trace</h1>[ <a href=\"Trace.axd?clear=1\" class=\"link\">clear current trace</a> ]", "ASP.NET trace exposed", HIGH),
        (200, "<h1>Error Log for <span id=\"ApplicationName\" title=\"/\">Shop</span></h1>", "ELMAH error log exposed", HIGH),
        (200, "<title>Symfony Profiler</title>", "Symfony profiler exposed", HIGH),
        (404, "<p>because you have <code>DEBUG = True</code> in your settings", "Django debug page in response", MEDIUM),
        (500, "<tr><th scope=\"row\">Exception Location:</th><td>/srv/shop/views.py, line 4, in show</td>", "Django debug page in response", MEDIUM),
        (403, "<code>DEBUG =\n  True</code> in your Django settings file", "Django debug page in response", MEDIUM),
        (200, "<h1>The install worked successfully!</h1><a href=\"/x\">DEBUG=True</a> is in your settings file", "Django debug page in response", MEDIUM),
        (500, "<h1>500 Server Error</h1><div class=\"traceback-container\">", "Starlette debug page in response", MEDIUM),
        (500, "<script>window.ignite = {}</script>", "Laravel debug page in response", MEDIUM),
        (500, "<button x-on:click=\"includeVendorFrames = !includeVendorFrames\">", "Laravel debug page in response", MEDIUM),
        (500, "<title>Whoops! There was an error.</title><h2>Environment &amp; details:</h2>", "Laravel debug page in response", MEDIUM),
        (500, "<title>Symfony Exception</title>", "Symfony debug page in response", MEDIUM),
        (500, "<h1>Symfony Exception</h1><pre class=sf-dump>", "Symfony debug page in response", MEDIUM),
        (500, "<h1><svg></svg> Symfony Exception</h1>", "Symfony debug page in response", MEDIUM),
        (500, "<meta name=\"generator\" content=\"Tracy by Nette Framework\">", "Tracy debug page in response", MEDIUM),
        (500, "<p>If you want to customize this error message, create <em>templates/Error/error500.php</em>", "CakePHP debug page in response", MEDIUM),
        (500, "<div class=\"environment\">PHP: 8.3 &mdash; CodeIgniter: 4.6 -- Environment: development</div>", "CodeIgniter debug page in response", MEDIUM),
        (500, "<li class=\"call-stack-item\" data-line=\"7\">", "Yii debug page in response", MEDIUM),
        (500, "<div class=\"traces\"><div class=\"trace-file\">/srv/shop/Order.php(12)</div></div>", "Yii debug page in response", MEDIUM),
        (500, "<div class=\"exception\"><a class=\"toggle\" title=\"/srv/shop/Order.php line 12\">Order.php</a>", "ThinkPHP debug page in response", MEDIUM),
        (500, "<em class=\"placeholder\">TypeError</em>: x <pre class=\"backtrace\">Order-&gt;pay() (Line: 7)", "Drupal debug page in response", MEDIUM),
        (500, "<title>Action Controller: Exception caught</title>", "Rails debug page in response", MEDIUM),
        (500, "<p><code>Rails.root: /srv/shop</code></p>", "Rails debug page in response", MEDIUM),
        (200, "<table id='route_table' class='route_table'>", "Rails debug page in response", MEDIUM),
        (200, "<title>Properties</title><table><tr><td class=\"name\">Rails version</td><td class=\"value\">7.1.3</td></tr>", "Rails debug page in response", MEDIUM),
        (500, "<img src=\"/__sinatra__/500.png\"><h1><strong>KeyError</strong>", "Sinatra debug page in response", MEDIUM),
        (404, "<h2>Sinatra doesn&rsquo;t know this ditty.</h2><img src='/__sinatra__/404.png'>", "Sinatra development mode in response", LOW),
        (500, "<h1>KeyError at /orders</h1><h2>Traceback <span>(innermost first)</span></h2>", "Rack debug page in response", MEDIUM),
        (500, "<b> Source File: </b> c:\\a.cs<b>Stack Trace:</b>", "ASP.NET debug page in response", MEDIUM),
        (500, "<b> Exception Details: </b>System.NullReferenceException: x<br>", "ASP.NET debug page in response", MEDIUM),
        (500, "<b> Compiler Error Message: </b>CS0103: The name 'x' does not exist", "ASP.NET debug page in response", MEDIUM),
        (500, "<b> Parser Error Message: </b>Could not load type 'Shop.Global'.", "ASP.NET debug page in response", MEDIUM),
        // In the language of the server.
        (500, "<span><H1>Erreur du serveur dans l'application '/'.<hr width=100% size=1 color=silver></H1><h2> <i>La r\u{e9}f\u{e9}rence est vide.</i> </h2></span>[NullReferenceException: x]\n   Shop.Pay(Object sender, EventArgs e) +52", "ASP.NET debug page in response", MEDIUM),
        (500, "<span><H1>Errore del server.<hr width=100% size=1 color=silver></H1><h2> <i>Errore di compilazione</i> </h2></span><pre>Riga 13:\n<font color=red>Riga 14: Dim x As Integr</font>", "ASP.NET debug page in response", MEDIUM),
        (500, "<h1>An unhandled exception occurred while processing the request.</h1>", "ASP.NET Core debug page in response", MEDIUM),
        (404, "<body onload=\"showDefaultStackTraceOrder();\">", "Quarkus debug page in response", MEDIUM),
        (500, "<body id=\"play-error-page\"><div id=\"source-code\" data-file=\"/srv/shop/Order.scala\">", "Play debug page in response", MEDIUM),
        (404, "<p id=\"detail\">For request 'GET /x'</p><h2>These routes have been tried, in this order:</h2>", "Play debug page in response", MEDIUM),
        (500, "<div class=\"grayBox\">Dec 29, 2026 - Generated by Mojarra/Facelets</div>", "JSF debug page in response", MEDIUM),
        (500, "<ul class=\"details\" role=\"stack-trace-details\">", "Phoenix debug page in response", MEDIUM),
        (500, "<div id=\"source\" class=\"block\"><h2>In app/controllers/app.go", "Revel debug page in response", MEDIUM),
        (200, "<table id=\"-lucee-err\" cellpadding=\"4\">", "ColdFusion debug page in response", MEDIUM),
        (200, "The error occurred in <b>/srv/shop/orders.cfm: line 7</b>", "ColdFusion debug page in response", MEDIUM),
        (500, "The error occurred in <b>C:\\shop\\orders.cfm: line 7</b>", "ColdFusion debug page in response", MEDIUM),
        (200, "<p>A problem occurred in a Python script.  Here is the sequence of\nfunction calls", "Python debug page in response", MEDIUM),
        (200, "<p>A problem occurred in a Python script.\n<p>/srv/logs/tmp1.html contains the description", "Python error message in response", LOW),
        (200, "<script>phpdebugbar.addDataSet({\"__meta\":{\"id\":\"X1\"}}, \"X1\");</script>", "Laravel debug toolbar in response", MEDIUM),
        (200, "<div id=\"sfwdt1a2b3c\" class=\"sf-toolbar sf-display-none\"></div>", "Symfony debug toolbar in response", MEDIUM),
        (200, "<div id=\"djDebug\" data-render-panel-url=\"/__debug__/render_panel/\">", "Django debug toolbar in response", MEDIUM),
        (200, "<div id=\"djDebug\" class=\"djdt-hidden\" data-store-id=\"a\">", "Django debug toolbar in response", MEDIUM),
        (200, "<span class=\"tracecontent\"><b><h1>Application Trace</h1></b>", "ASP.NET trace exposed", HIGH),
        (200, "<title>[PRODUCTION] Sidekiq</title></head><body class=\"admin\" data-poll-path=\"\">", "Sidekiq dashboard exposed", HIGH),
        (200, "<title>Flower</title><table id=\"workers-table\">", "Celery dashboard exposed", HIGH),
        (200, "<title>Login - Adminer</title><select name='auth[driver]'>", "Database console exposed", LOW),
        (200, "<div id=\"yii-debug-toolbar\" data-url=\"/debug/default/toolbar?tag=1\">", "Yii debug toolbar in response", MEDIUM),
        (200, "<script async id=\"mini-profiler\" src=\"/mini-profiler-resources/includes.min.js\" data-ids=\"7\"></script>", "MiniProfiler toolbar in response", LOW),
        (200, "<div id=\"flDebug\" style=\"display:none;\">", "Flask debug toolbar in response", MEDIUM),
        (200, "<h1>/debug/requests</h1><table id=\"tr-status\">", "Go request trace exposed", MEDIUM),
        (200, "<h1>/debug/events</h1><table id=\"req-status\">", "Go request trace exposed", MEDIUM),
        (200, "<title>Telescope - Shop</title><script>window.Telescope = {\"path\":\"telescope\"}</script>", "Laravel Telescope exposed", HIGH),
        (200, "<title>Horizon - Shop</title><script>window.Horizon = {\"path\":\"horizon\"}</script>", "Laravel Horizon exposed", MEDIUM),
        (200, "<title>Overview \u{2013} Hangfire Dashboard</title><a href=\"/hangfire/recurring\">Recurring Jobs</a>", "Hangfire dashboard exposed", HIGH),
            (200, "<title>Overview \u{2013} Hangfire Dashboard</title><div id=\"hangfireConfig\" data-pollinterval=\"2000\">", "Hangfire dashboard exposed", HIGH),
        (200, "<title>Jobs \u{2013} Hangfire Dashboard</title><script>hangfire.config = { pollInterval: 2000 };</script>", "Hangfire dashboard exposed", HIGH),
        (200, "<title>Druid Stat Index</title>", "Druid monitor exposed", MEDIUM),
        (200, "<link rel=\"stylesheet\" href=\"?resource=monitoring.css\"/><title>Moniteur sur /shop</title>", "JavaMelody monitor exposed", MEDIUM),
        (200, "<title>Statistics Report for HAProxy</title>", "HAProxy statistics exposed", LOW),
        (200, "<p>Hello <!-- FREEMARKER ERROR MESSAGE STARTS HERE --><div><b>FreeMarker template error (HTML_DEBUG mode)</b>", TEMPLATE, MEDIUM),
        (200, "<div id=\"error\"><p class=\"wpdberror\"><strong>WordPress database error:</strong> [Table 'shop.x' doesn't exist]", DATABASE, MEDIUM),
        (500, "<h1>A Database Error Occurred</h1><p>Error Number: 1064</p>", DATABASE, MEDIUM),
        (200, "<ul><li>template: order.html:3:6: executing \"order.html\" at <.Total>: can't evaluate field Total in type main.Order", TEMPLATE, MEDIUM),
        (200, "<table class='xdebug-error xe-warning' dir='ltr'>", "PHP stack trace in response", MEDIUM),
        (200, "<h4>A PHP Error was encountered</h4><p>Severity: Notice</p>", PHP_ERROR, LOW),
        (200, "<div class=\"cake-error\"><strong>Warning</strong> (2)", PHP_ERROR, LOW),
        (200, "<h1>Software error:</h1>\n<pre>Can't call method \"total\"", "Perl error message in response", LOW),
        (200, " <font face=\"Arial\" size=2>\n<p>ADODB.Field </font> <font face=\"Arial\" size=2>error '800a0bcd'</font>", "Classic ASP error in response", LOW),
        (500, "<h4>Detailed Error Information:</h4><th>Physical Path</th><td>C:\\shop\\a</td><th>Logon Method</th>", "IIS detailed error page in response", LOW),
        (200, "<script type=\"module\" src=\"/@vite/client\"></script>", VITE, MEDIUM),
        (403, "<p>The request url \"/etc/hosts\" is outside of Vite serving allow list.", VITE, MEDIUM),
        (500, "<script type=\"module\">const { ErrorOverlay } = await import(\"/@vite/client\")", VITE, MEDIUM),
        (200, "<script>{\"props\":{},\"page\":\"/\",\"buildId\":\"development\"}</script>", NEXT, MEDIUM),
        (200, "<script src=\"/_next/static/chunks/app-pages-internals.js\" async=\"\"></script>", NEXT, MEDIUM),
        (500, "<template data-stck=\"at \"webpack-internal:///(rsc)/./app/page.js:7:1\">", NEXT, MEDIUM),
        (500, "<script>self.push([1,\"[\\\"show\\\",\\\"webpack-internal:///(rsc)/./app/page.js\\\"]\"])", NEXT, MEDIUM),
        (200, "<h1>Assets Report:</h1><h2>Compilation: main</h2>", WEBPACK, MEDIUM),
    ];

    #[test]
    fn each_page_that_a_framework_shows_to_its_developers_is_named() {
        for (status, body, title, severity) in SHOWN {
            let found = listed(*status, "/orders/7", HTML, body);
            assert_eq!(
                found,
                [(title.to_string(), severity.clone())],
                "{status} {body}"
            );
            // An article shows the same with its marks written as text, and a
            // page of the site is no error page.
            let quoted = body.replace('<', "&lt;");
            let article = format!("<p>It looks like this:</p><pre><code>{quoted}</code></pre>");
            assert!(listed(200, "/blog", HTML, &article).is_empty(), "{article}");
        }
        for page in PAGES {
            let is_shown = |body: &str| page.marks.iter().all(|mark| body.contains(mark));
            assert!(
                SHOWN
                    .iter()
                    .any(|row| row.2 == page.title && is_shown(row.1)),
                "no test of {} {:?}",
                page.title,
                page.marks
            );
        }
    }

    #[test]
    fn a_page_that_only_looks_like_one_is_none() {
        for (status, body) in [
            // An article about the dashboard, and one that asks who it is.
            (200, "<title>How to secure the Hangfire Dashboard</title><h1>Jobs</h1>"),
            (401, "<title>Hangfire Dashboard</title><a href=\"/hangfire/recurring\">"),
            (200, "<title>Plugins - Adminer</title><h1>Plugins</h1>"),
            // The names, in words.
            (500, "<h1>Symfony Exception handling</h1>"),
            (404, "<title>Whoops</title><p>Whoops! There was an error."),
            (
                404,
                "<nav><a href=\"/docs/werkzeug\">Werkzeug Debugger</a></nav>",
            ),
            (500, "<p>Set <code>DEBUG = False</code>."),
            (500, "<b> Source File: </b> not shown"),
            // The same page where the site keeps the details for itself.
            (500, "<span><H1>Serverfehler in der Anwendung /.<hr width=100% size=1 color=silver></H1><h2> <i>Laufzeitfehler</i> </h2></span><table width=100% bgcolor=\"#ffffcc\"><pre>&lt;!-- Web.Config --&gt;"),
            (200, "<h1>Properties</h1><table><tr><td class=\"name\">Rooms</td><td>3</td></tr></table>"),
            (200, "<h1>Telescope</h1><script>window.Shop = {\"item\":\"Telescope\"}</script>"),
            // The pages of the same frameworks for everybody.
            (500, "<body id=\"play-error-page\"><p>We are sorry."),
            (
                500,
                "<title>We're sorry, but something went wrong (500)</title>",
            ),
            (
                500,
                "<div class=\"environment\">CodeIgniter: 4.6 -- Environment: production",
            ),
            (200, "<div class=\"trace-file\">parcel.txt</div>"),
            (
                200,
                "<script src=\"/_next/static/chunks/webpack-70c336f9a46f13b1.js\"></script>",
            ),
            (200, "<script>{\"buildId\":\"xY12\"}</script>"),
            (
                200,
                "<script type=\"module\" src=\"/assets/index-1a2b.js\"></script>",
            ),
            (
                200,
                "<p>The error occurred in <b>March</b>: line 7 was closed.",
            ),
            (
                200,
                "<p>Trace your parcel at <a href=\"/Trace.axd\">Trace</a>",
            ),
        ] {
            let found = listed(status, "/orders/7", HTML, body);
            assert!(found.is_empty(), "{status} {body}: {found:?}");
        }
    }

    #[test]
    fn a_mark_that_the_request_sent_is_none() {
        let mark = "<b> Exception Details: </b>";
        let body = format!("<p>No order called {mark}x");
        let path = "/orders?q=%3Cb%3E%20Exception%20Details%3A%20%3C%2Fb%3E";
        assert!(listed(500, path, HTML, &body).is_empty());
        assert_eq!(listed(500, "/orders?q=x", HTML, &body).len(), 1);
    }

    // Whoever develops on this machine runs one, and a build has none.
    #[test]
    fn a_script_of_a_development_server_counts_on_another_host() {
        let webpack = "/*\n * ATTENTION: The \"eval\" devtool has been used (maybe by default in mode: \"development\").\n */";
        let vite =
            "import.meta.env = {\"BASE_URL\": \"/\", \"DEV\": true};import x from \"/src/x.js\"";
        let of = |host: &str, body: &str| {
            let body = body.to_string();
            let mut record =
                crate::scanner::failures::tests::record(200, "/a.js", "text/javascript", &body);
            record.host = host.into();
            let response = record.response.clone().unwrap();
            development_script(&record, &response).map(|(title, _)| title)
        };
        assert_eq!(of("example.com", webpack), Some(WEBPACK));
        assert_eq!(of("example.com", vite), Some(VITE));
        assert_eq!(of("127.0.0.1", webpack), None);
        assert_eq!(
            of("example.com", &format!("{}{vite}", "x".repeat(2000))),
            None
        );
        let page = "<script type=\"module\" src=\"/@vite/client\"></script>";
        let mut local = crate::scanner::failures::tests::record(200, "/", HTML, page);
        local.host = "localhost:5173".into();
        let response = local.response.clone().unwrap();
        let answer = Answer::new(&local, &response);
        assert!(find(
            &local,
            &response,
            &answer,
            &FirstWords::new(&response.body_preview)
        )
        .is_none());
    }

    #[test]
    fn letters_of_more_than_one_byte_cut_no_mark() {
        for (status, body, ..) in SHOWN {
            for body in with_letters(body) {
                listed(*status, "/orders/7", HTML, &body);
            }
        }
    }
}
