use std::sync::atomic::{AtomicBool, Ordering};

use axum::http::Uri;
use serde_json::json;

use crate::model::MessageRecord;

use super::{
    super::{
        super::tests::{App, ADA},
        tests::{
            answered as answered_by, browsed, escaped, leads, listed, page, post, run, says_of,
            serve, status, Page, ACCOUNTS,
        },
    },
    *,
};

const FILES: &str = "srv/files";
const KERNEL: &str = "Linux version 6.1.0-18-amd64 (builder@example.com) (gcc-12 (Debian 12.2.0-14) 12.2.0) #1 SMP\n";
const MAC_ACCOUNTS: &str = "##\n# User Database\n#\nroot:*:0:0:System Administrator:/var/root:/bin/sh\ndaemon:*:1:1:System Services:/var/root:/usr/bin/false\n";
const INI: &str = "; for 16-bit app support\r\n[fonts]\r\n";

/// The file at an address below the folder of the app. `is_strict` where the
/// system reads it: that goes through no folder that is not there.
fn open(address: &str, is_strict: bool) -> Response {
    let mut parts: Vec<&str> = Vec::new();
    for part in address.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            part => parts.push(part),
        }
        let at = parts.join("/");
        let is_there = [
            "srv/files/mail/welcome",
            "srv/files/invoice.pdf",
            "etc/passwd",
            "proc/version",
        ];
        if is_strict && !is_there.iter().any(|it| it.starts_with(&at)) {
            return status(404, "nothing");
        }
    }
    match &*parts.join("/") {
        "etc/passwd" => ACCOUNTS.into_response(),
        "proc/version" => KERNEL.into_response(),
        "srv/files/invoice.pdf" => page("Invoice 7".to_string()),
        "srv/files/mail/welcome" => page("Welcome".to_string()),
        _ => status(404, "nothing"),
    }
}

fn below(name: &str) -> String {
    format!("{FILES}/{name}")
}

/// The file at an address, as this type.
fn typed(kind: &'static str, address: &str) -> Response {
    let mut file = open(address, false);
    let kind = axum::http::HeaderValue::from_static(kind);
    file.headers_mut().insert("content-type", kind);
    file
}

/// The file of the system at an address in a page that writes it so.
fn shown(address: &str, page_of: fn(&str) -> String) -> Response {
    match open(address, false) {
        it if it.headers()["content-type"] == "text/plain; charset=utf-8" && it.status() == 200 => {
            page(page_of(ACCOUNTS))
        }
        it => it,
    }
}

/// Checks the finding again, as the button in the window does.
pub(in crate::access::inputs) async fn retest(app: &App, id: Uuid) -> String {
    let router = recheck::routes().with_state(Arc::clone(&app.state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    let session = app.session.id();
    let url = format!("http://{at}/api/findings/{id}/retest?session_id={session}&once=true");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let answer = client.post(url).send().await.unwrap();
    let text = answer.text().await.unwrap();
    let checked: Value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("{text}"));
    checked["says"].as_str().unwrap().to_string()
}

fn input(name: &str, value: &str) -> Input {
    Input {
        name: name.to_string(),
        part: Part::Query,
        at: 0..0,
        value: value.to_string(),
    }
}

#[test]
fn the_values_that_can_name_a_file() {
    let can = |name: &str, value: &str| input(name, value).can_name_a_file();
    for (name, value) in [
        ("q", "invoice.pdf"),
        ("q", "mail/welcome"),
        ("q", "/srv/files/a.pdf"),
        ("q", "img\\a.png"),
        ("lang", "en"),
        ("templateName", "welcome"),
        ("user[file]", "report-7"),
        ("image", "a.png"),
        ("file", "Annual report.pdf"),
        ("file", "docs/logo@2x.txt"),
    ] {
        assert!(can(name, value), "{name}={value}");
    }
    for (name, value) in [
        ("q", "shoe"),
        ("q", ""),
        ("file", ""),
        ("page", "2"),
        ("file", "1002"),
        ("version", "1.2.3"),
        ("date", "2026/12/29"),
        ("url", "https://example.com/a.png"),
        ("url", "//example.com/a.png"),
        ("mail", "ada@example.com"),
        ("file", "64a7c3f29b1d0e8f5a6b7c8d"),
        ("text", "red and/or blue"),
        ("q", "Annual report.pdf"),
        ("image", "//example.com/a.png"),
        ("content", "Hello. See you!"),
        ("filter", "a?b/c"),
    ] {
        assert!(!can(name, value), "{name}={value}");
    }
}

#[tokio::test]
async fn a_file_of_the_server_that_a_value_opens_is_told() {
    let cases: [(&str, &str, Page, &str); 16] = [
        // As `path.join` and PHP read it.
        (
            "it tidies up the path",
            "/file?q=invoice.pdf",
            |q, _| open(&below(q), false),
            "../",
        ),
        (
            "the system reads it",
            "/file?q=mail/welcome",
            |q, _| open(&below(q), true),
            "../",
        ),
        (
            "it has to begin with the folder",
            "/file?q=/srv/files/invoice.pdf",
            |q, _| match q.starts_with("/srv/files/") {
                true => open(q, true),
                false => status(400, "no"),
            },
            "../",
        ),
        (
            "a filter takes all ../ out, and a path from the root stays one",
            "/file?q=invoice.pdf",
            |q, _| {
                let mut q = q.to_string();
                while q.contains("../") {
                    q = q.replace("../", "");
                }
                match q.starts_with('/') {
                    true => open(&q, false),
                    false => open(&below(&q), false),
                }
            },
            "/etc/passwd",
        ),
        (
            "a filter takes ../ out once",
            "/file?q=invoice.pdf",
            |q, _| open(&below(&q.replace("../", "")), false),
            "....//",
        ),
        (
            "it is decoded once more behind the filter",
            "/file?q=invoice.pdf",
            |q, _| match q.contains("..") {
                true => status(403, "Blocked"),
                false => open(&below(&percent_decode(q)), false),
            },
            "%2e%2e%2f",
        ),
        (
            "it opens addresses too",
            "/file?q=invoice.pdf",
            |q, _| match q.strip_prefix("file://") {
                Some(file) => open(file, false),
                None if q.contains("..") => status(400, "no"),
                None => open(&below(q), false),
            },
            "file://",
        ),
        (
            "it lies nine folders deep, and the value three more",
            "/file?q=docs/2026/12/about.txt",
            |q, _| match q
                .strip_prefix("docs/2026/12/")
                .map(|it| it.trim_start_matches("./"))
            {
                Some("about.txt") => page("About".to_string()),
                Some(it) => open(&format!("1/2/3/4/5/6/7/8/9/docs/2026/12/{it}"), false),
                None => status(404, "nothing"),
            },
            "../",
        ),
        // Spring does so too, on whatever system it runs.
        (
            "it reads a backslash as a slash",
            "/file?q=invoice.pdf",
            |q, _| open(&below(&q.replace('\\', "/")), false),
            "../",
        ),
        (
            "in a page",
            "/file?q=mail/welcome",
            |q, _| shown(&below(q), |it| format!("<pre>{it}</pre>")),
            "../",
        ),
        // `q` can name a search, and here it is asked for the file.
        (
            "in a page, by a path from the root",
            "/file?q=mail/welcome",
            |q, _| match q.contains("..") {
                true => status(400, "no"),
                false if q.starts_with('/') => shown(q, |it| format!("<pre>{it}</pre>")),
                false => open(&below(q), false),
            },
            "/etc/passwd",
        ),
        (
            "in a page with a tag behind each line",
            "/file?q=mail/welcome",
            |q, _| shown(&below(q), |it| it.replace('\n', "<br />\n")),
            "../",
        ),
        (
            "in a page with each line in a tag",
            "/file?q=mail/welcome",
            |q, _| {
                shown(&below(q), |it| {
                    let line = |it| format!("<li class=\"line\"><code>{it}</code></li>");
                    it.lines().map(line).collect()
                })
            },
            "../",
        ),
        // As macOS and FreeBSD have it.
        (
            "with comments above",
            "/file?q=mail/welcome",
            |q, _| shown(&below(q), |it| format!("##\n# User Database\n##\n{it}")),
            "../",
        ),
        (
            "as a style",
            "/theme.css?q=invoice.pdf",
            |q, _| typed("text/css", &below(q)),
            "../",
        ),
        (
            "as a script",
            "/file?q=invoice.pdf",
            |q, _| typed("application/javascript", &below(q)),
            "../",
        ),
    ];
    for (what, path, page, way) in cases {
        let app = serve(page).await;
        let id = browsed(&app, path, page).await;
        let (told, reacted) = says_of(&app, id).await;
        let says = format!("q opens /etc/passwd: {way} gives root:x:0:0:root:/root:/bin/bash");
        assert_eq!(reacted, [says.clone()], "{what}");
        assert_eq!(told, "1 of 1 value reacted.", "{what}");
        let found = listed(&app).await;
        assert_eq!(found.len(), 1, "{what}: {found:?}");
        let found = &found[0];
        assert_eq!(
            (&*found.title, &found.severity, &*found.path),
            ("q opens /etc/passwd", &Severity::High, path)
        );
        assert!(found.detail.starts_with(&says), "{found:?}");
        assert_eq!(retest(&app, found.id).await, "Still there", "{what}");

        // The second time it is the same finding.
        let again = run(&app, id, json!({})).await.unwrap();
        assert_eq!(again["values"][0]["finding"], json!(found.id), "{again}");
    }
}

#[tokio::test]
async fn a_server_with_windows_is_asked_for_its_own_file() {
    let shop: Page = |q, _| {
        let mut parts = Vec::new();
        for part in format!("C:/{}", below(q)).replace('\\', "/").split('/') {
            match part {
                "" | "." => {}
                // There is nothing above the disk.
                ".." if parts.len() == 1 => {}
                ".." => drop(parts.pop()),
                part => parts.push(part.to_ascii_lowercase()),
            }
        }
        match &*parts.join("/") {
            "c:/srv/files/invoice.pdf" => page("Invoice 7".to_string()),
            "c:/windows/win.ini" => INI.into_response(),
            _ => status(404, "nothing"),
        }
    };
    let app = serve(shop).await;
    let id = browsed(&app, "/file?q=invoice.pdf", shop).await;
    let (_, reacted) = says_of(&app, id).await;
    assert_eq!(
        reacted,
        ["q opens win.ini: ../ gives ; for 16-bit app support"]
    );
    let asked = app.sent().await;
    let mut asked = asked.iter().map(|(it, _)| percent_decode(&it.path));
    assert!(!asked.any(|it| it.contains("passwd")));
}

#[tokio::test]
async fn a_value_that_is_a_path_and_reaches_no_other_folder_is_no_finding() {
    // What leaves the folder is refused, as a sound server does.
    let shop: Page = |q, _| {
        let mut parts = Vec::new();
        for part in q.split('/') {
            match part {
                "" | "." => {}
                ".." if parts.is_empty() => return status(400, "no"),
                ".." => drop(parts.pop()),
                part => parts.push(part),
            }
        }
        open(&below(&parts.join("/")), false)
    };
    let app = serve(shop).await;
    let id = browsed(&app, "/file?q=invoice.pdf", shop).await;
    let answer = run(&app, id, json!({})).await.unwrap();
    let first = &answer["values"][0];
    let says = "q is read as a path: x/../invoice.pdf gives the answer of invoice.pdf. No file outside its folder came";
    assert_eq!(
        (&first["came"], &first["says"]),
        (&json!("reacts"), &json!(says))
    );
    assert_eq!(first.get("finding"), None);
    assert!(first["request"].is_string(), "{answer}");
    assert_eq!(answer["says"], "1 of 1 value reacted.");
    assert!(listed(&app).await.is_empty());
}

// It said "nothing" of a value that it had not looked at to the end.
#[tokio::test]
async fn a_value_that_was_cut_short_as_a_path_is_not_said_to_do_nothing() {
    let shop: Page = |q, _| match q.contains("../..") {
        true => status(429, "Slow down"),
        false => open(&below(q), false),
    };
    let app = serve(shop).await;
    let id = app.walk("/file?q=invoice.pdf", &[]).await;
    let answer = run(&app, id, json!({})).await.unwrap();
    let says = "Stopped after 0 of 1 value: the server answers 429.";
    assert_eq!(
        (&answer["says"], &answer["checked"]),
        (&json!(says), &json!(0))
    );
    assert_eq!(answer["values"], json!([]), "{answer}");
}

#[tokio::test]
async fn a_redirect_to_another_site_is_told_as_a_browser_reads_it() {
    fn on_the_list(q: &str) -> bool {
        q.starts_with("https://partner.example.com")
    }
    const PARTNER: &str = "/go?q=https://partner.example.com/a";
    let cases: [(&str, &str, Page, &str, Severity); 16] = [
        (
            "no check",
            "/go?q=/account",
            |q, _| leads(q),
            "https://HOST/",
            Severity::Low,
        ),
        (
            "where it signs in",
            "/login?q=/account",
            |q, _| leads(&format!("{q}?welcome=1")),
            "https://HOST/",
            Severity::Medium,
        ),
        (
            "it has to begin with a slash",
            "/go?q=/account",
            |q, _| leads(if q.starts_with('/') { q } else { "/" }),
            "//HOST/",
            Severity::Low,
        ),
        (
            "and not with two",
            "/go?q=/account",
            |q, _| {
                leads(if q.starts_with('/') && !q.starts_with("//") {
                    q
                } else {
                    "/"
                })
            },
            "/\\HOST/",
            Severity::Low,
        ),
        (
            "nor may a backslash be in it",
            "/go?q=/account",
            |q, _| match q.starts_with('/') && !q.starts_with("//") && !q.contains('\\') {
                true => leads(q),
                false => leads("/"),
            },
            "/\\t/HOST/",
            Severity::Low,
        ),
        (
            "two slashes may be nowhere",
            "/go?q=/account",
            |q, _| {
                leads(if q.contains("//") || q.contains('\\') {
                    "/"
                } else {
                    q
                })
            },
            "https:HOST/",
            Severity::Low,
        ),
        (
            "it has to begin with the address of a partner",
            PARTNER,
            |q, _| leads(if on_the_list(q) { q } else { "/" }),
            "https://partner.example.com@HOST/",
            Severity::Low,
        ),
        (
            "and without a name to sign in with",
            PARTNER,
            |q, _| {
                leads(if on_the_list(q) && !q.contains('@') {
                    q
                } else {
                    "/"
                })
            },
            "https://partner.example.com.HOST/",
            Severity::Low,
        ),
        (
            "the partner is somewhere in it",
            PARTNER,
            |q, _| match q.contains("https://partner.example.com") && !on_the_list(q) {
                true => leads(q),
                false => leads(if q.ends_with("/a") { q } else { "/" }),
            },
            "https://HOST/?https://partner.example.com",
            Severity::Low,
        ),
        (
            "and it has no query",
            PARTNER,
            |q, _| match q.ends_with("partner.example.com") && !q.contains('?') {
                true => leads(q),
                false => leads(if q.ends_with("/a") { q } else { "/" }),
            },
            "https://HOST#https://partner.example.com",
            Severity::Low,
        ),
        (
            "its own address stands in front",
            "/go?q=/account",
            |q, _| leads(&format!("https://shop.example.com{}", q.replace('\t', ""))),
            "@HOST/",
            Severity::Low,
        ),
        (
            "Refresh",
            "/go?q=/account",
            |q, _| ([("refresh", format!("0; url='{q}'"))], "Wait").into_response(),
            "https://HOST/",
            Severity::Low,
        ),
        (
            "in the page",
            "/go?q=/account",
            |q, _| {
                let q = escaped(q).replace('/', "&#x2F;");
                page(format!(
                    "<META content=\"3;URL={q}\" http-equiv='Refresh'>Wait"
                ))
            },
            "https://HOST/",
            Severity::Low,
        ),
        // What stands between a name and an `@` is hidden as a password.
        (
            "it has to begin with an address that has a port",
            "/go?q=http://127.0.0.1:8080/a",
            |q, _| {
                leads(match q.starts_with("http://127.0.0.1:8080") {
                    true => q,
                    false => "/",
                })
            },
            "http://127.0.0.1:8080@HOST/",
            Severity::Low,
        ),
        (
            "the same in the page",
            "/go?q=http://127.0.0.1:8080/a",
            |q, _| {
                let its = q.starts_with("http://127.0.0.1:8080");
                let to = if its { escaped(q) } else { "/".to_string() };
                page(format!(
                    "<meta http-equiv=refresh content=\"0;url={to}\">Wait"
                ))
            },
            "http://127.0.0.1:8080@HOST/",
            Severity::Low,
        ),
        // Each code is another one.
        (
            "with a code",
            "/oauth/authorize?q=https://partner.example.com/a",
            |q, _| leads(&format!("{q}?code={}", Uuid::new_v4().simple())),
            "https://HOST/",
            Severity::Medium,
        ),
    ];
    for (what, path, shop, way, severity) in cases {
        let app = serve(shop).await;
        let id = browsed(&app, path, shop).await;
        let (told, reacted) = says_of(&app, id).await;
        assert_eq!(reacted.len(), 1, "{what}: {told}");
        let host = Regex::new(r"k[0-9a-f]{15}\.example\.com").unwrap();
        let says = host.replace_all(&reacted[0], "HOST");
        let start = format!("q leads to another site: {way} sends a browser to http");
        assert!(says.starts_with(&start), "{what}: {says}");
        let found = listed(&app).await;
        assert_eq!(found.len(), 1, "{what}: {found:?}");
        let found = &found[0];
        assert_eq!((&found.severity, &*found.path), (&severity, path), "{what}");
        assert!(!found.evidence.contains("code="), "{found:?}");
        assert_eq!(retest(&app, found.id).await, "Still there", "{what}");
        // Nothing goes to where it leads.
        for (row, _) in app.sent().await {
            assert_eq!(row.host, app.shop.to_string());
        }
    }
}

/// A request with an answer that has this header.
fn answered(status: u16, name: &'static str, value: &str) -> TransactionRecord {
    let message = |headers: HeaderMap| MessageRecord::from_headers_and_body(&headers, &[], 0);
    let name = axum::http::HeaderName::from_static(name);
    TransactionRecord::http(
        Utc::now(),
        "GET".to_string(),
        "https".to_string(),
        "shop.example.com".to_string(),
        "/a/go?q=1".to_string(),
        Some(status),
        1,
        message(HeaderMap::new()),
        Some(message(
            [(name, value.parse().unwrap())].into_iter().collect(),
        )),
        Vec::new(),
        None,
        None,
    )
}

#[test]
fn a_value_is_a_way_out_only_where_the_answer_leads_to_it() {
    let leads = |value: &str, to: &str| {
        let record = answered(302, "location", to);
        input("q", value).is_where_it_leads(&record)
    };
    for (value, to) in [
        ("/account", "/account"),
        ("/account", "https://shop.example.com/account?ref=1"),
        ("/account", "https://www.example.com/account"),
        ("account", "/account"),
        ("account", "account"),
        ("/", "/"),
        ("/a b", "/a%20b"),
        (
            "https://partner.example.com",
            "https://partner.example.com/",
        ),
        (
            "https://partner.example.com/cb",
            "https://partner.example.com/cb?code=1",
        ),
        ("//partner.example.com/cb", "https://partner.example.com/cb"),
    ] {
        assert!(leads(value, to), "{value} {to}");
    }
    for (value, to) in [
        ("", "/"),
        ("/", "/login"),
        ("/account", "/login?next=/account"),
        ("/account", "/accounts"),
        ("en", "/en-us/home"),
        (
            "https://partner.example.com/cb",
            "https://other.example.com/cb",
        ),
        (
            "https://partner.example.com/cb",
            "/leaving?to=https://partner.example.com/cb",
        ),
    ] {
        assert!(!leads(value, to), "{value} {to}");
    }
}

#[tokio::test]
async fn a_path_in_a_body_is_tried_after_a_yes() {
    let app = serve(|q, _| open(&below(q), false)).await;
    let body = r#"{"filter": {"q": "invoice.pdf"}}"#;
    let id = post(&app, "POST", "application/json", body).await;
    let asked = run(&app, id, json!({ "preview": true })).await.unwrap();
    assert_eq!(asked["can_change"], true);
    assert!(run(&app, id, json!({})).await.is_err());
    let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
    let says = "filter.q opens /proc/version: ../ gives Linux version 6.1.0-18-amd64 (builder@example.com) (gcc-12 (Debian 12.";
    assert_eq!(answer["values"][0]["says"], says, "{answer}");
}

// It can write, empty or delete the file that it names, wherever that is.
#[tokio::test]
async fn no_file_that_can_change_is_named_in_what_can_write() {
    let app = serve(|q, _| open(&below(q), false)).await;
    let form = "application/x-www-form-urlencoded";
    let mut captured = Vec::new();
    for (method, path) in [
        ("POST", "/files/delete"),
        ("PUT", "/api/files"),
        ("DELETE", "/api/files?q=invoice.pdf"),
        ("GET", "/files/delete?q=invoice.pdf"),
        ("GET", "/logs/clear?q=invoice.pdf"),
        ("GET", "/admin/files.php?op=remove&q=invoice.pdf"),
        ("GET", "/ajax?action=saveTheme&q=invoice.pdf"),
        ("GET", "/%ec%82%ad%ec%a0%9c?q=invoice.pdf"),
        ("GET", "/files?q=invoice.pdf"),
    ] {
        let body = if path.contains("q=") {
            ""
        } else {
            "q=invoice.pdf"
        };
        let id = post(&app, method, form, body).await;
        let mut record = app.session.store.get(id).await.unwrap();
        (record.id, record.path) = (Uuid::new_v4(), path.to_string());
        captured.push((method, path, record.id));
        app.session.store.insert(record).await;
    }
    for (method, path, id) in captured {
        let before = app.sent().await.len();
        let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
        // The last one first.
        let mut sent = app.sent().await;
        sent.truncate(sent.len() - before);
        let asked = |file: &str| {
            sent.iter().any(|(row, _)| {
                percent_decode(&row.path).contains(file)
                    || percent_decode(&row.request.body_preview).contains(file)
            })
        };
        let reads = path == "/files?q=invoice.pdf";
        assert_eq!(asked("etc/passwd"), reads, "{method} {path}: {answer}");
        assert_eq!(asked("proc/version"), !reads, "{method} {path}: {answer}");
        assert!(!asked("win.ini"), "{method} {path}");
        let config = crate::scanner::ScannerConfig::default();
        let rows = sent.iter().map(|(row, _)| row);
        let mut more = rows.flat_map(|it| crate::scanner::scan_transaction(it, &config));
        assert!(!more.any(|it| it.title.ends_with(" in response")));
        assert_eq!(
            answer["values"][0]["came"], "reacts",
            "{method} {path}: {answer}"
        );
    }
}

// The first bytes of the file were all that came back, or none of it.
#[tokio::test]
async fn the_whole_file_is_asked_for_and_not_the_part_that_was_captured() {
    let router = axum::Router::new().fallback(|uri: Uri, headers: HeaderMap| async move {
        let q = uri.query().and_then(|it| it.strip_prefix("q="));
        let mut file = open(&below(&percent_decode(q.unwrap_or_default())), false);
        if headers.contains_key("range") && file.status() == 200 {
            let all = std::mem::take(file.body_mut());
            let all = axum::body::to_bytes(all, 4096).await.unwrap();
            *file.body_mut() = all.slice(..all.len().min(21)).into();
            *file.status_mut() = StatusCode::PARTIAL_CONTENT;
        }
        file
    });
    let app = App::with(router).await;
    let range = [("range", "bytes=0-20")];
    let id = app.walk("/file?q=invoice.pdf", &range).await;
    let answer = run(&app, id, json!({})).await.unwrap();
    let says = "q opens /etc/passwd: ../ gives root:x:0:0:root:/root:/bin/bash";
    assert_eq!(answer["values"][0]["says"], says, "{answer}");
    // Whatever else goes out can be a large file.
    let sent = app.sent().await;
    let whole = sent
        .iter()
        .filter(|(it, _)| it.request.header_value("range").is_none());
    assert_eq!(whole.count(), 3);

    let mut head = answered(200, "x-lang", "en");
    let value = input("q", "invoice.pdf");
    assert_eq!(value.reaches(&head), [Reach::File]);
    head.method = "HEAD".to_string();
    assert_eq!(value.reaches(&head), []);
}

/// A server that puts `q` in this answer as it is, a byte for each character. An
/// HTTP library would refuse a line break there. It keeps what it was asked for, and
/// takes line breaks out once it is repaired.
async fn raw(
    head: fn(&str) -> String,
) -> (App, Arc<std::sync::Mutex<Vec<String>>>, Arc<AtomicBool>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut app = App::with(axum::Router::new()).await;
    app.shop = listener.local_addr().unwrap();
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = Arc::clone(&asked);
    let repaired = Arc::new(AtomicBool::new(false));
    let is_repaired = Arc::clone(&repaired);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n")
                && stream.read_buf(&mut request).await.unwrap() > 0
            {}
            let request = String::from_utf8(request).unwrap();
            let line = request.lines().next().unwrap_or_default().to_string();
            let path = line.split(' ').nth(1).unwrap_or_default().to_string();
            let q =
                url::form_urlencoded::parse(path.split_once("q=").map_or("", |it| it.1).as_bytes())
                    .next()
                    .map_or(String::new(), |it| it.0.into_owned());
            let is_kept = |it: &char| {
                !is_repaired.load(Ordering::SeqCst) || !matches!(*it as u8, b'\r' | b'\n')
            };
            let q: String = q.chars().filter(is_kept).collect();
            let cut: Vec<u8> = head(&q).chars().map(|it| it as u8).collect();
            kept.lock().unwrap().push(path);
            let end = b"\r\ncontent-length: 5\r\nconnection: close\r\n\r\nHello";
            stream.write_all(b"HTTP/1.1 ").await.unwrap();
            stream.write_all(&cut).await.unwrap();
            stream.write_all(end).await.unwrap();
        }
    });
    (app, asked, repaired)
}

#[tokio::test]
async fn a_header_that_a_value_adds_is_told() {
    let cases: [(&str, Page, fn(&str) -> String, &str); 4] = [
        (
            "/lang?q=en",
            |q, _| ([("set-cookie", format!("lang={q}; Path=/"))], "Hello").into_response(),
            |q| format!("200 OK\r\nset-cookie: lang={q}; Path=/"),
            "%0D%0A",
        ),
        (
            "/go?q=/account",
            |q, _| {
                let to = [("location", format!("/shop{q}"))];
                (StatusCode::FOUND, to, "Hello").into_response()
            },
            |q| format!("302 Found\r\nlocation: /shop{q}"),
            "%0D%0A",
        ),
        // The check knows the two bytes alone, and what writes the answer cuts
        // each character down to one.
        (
            "/lang?q=en",
            |q, _| ([("x-lang", q.to_string())], "Hello").into_response(),
            |q| match q.contains(['\r', '\n']) {
                true => "400 Bad Request".to_string(),
                false => format!("200 OK\r\nx-lang: {q}"),
            },
            "%E5%98%8D%E5%98%8A",
        ),
        (
            "/lang?q=en",
            |q, _| ([("x-lang", q.to_string())], "Hello").into_response(),
            |q| format!("200 OK\r\nx-lang: {}", q.replace('\r', "")),
            "%0D%0A",
        ),
    ];
    for (path, captured, head, breaks) in cases {
        let (app, asked, repaired) = raw(head).await;
        let id = browsed(&app, path, captured).await;
        let (told, reacted) = says_of(&app, id).await;
        assert_eq!(reacted.len(), 1, "{path} {breaks}: {told}");
        let start = format!("q adds a header to the answer: {breaks}x-k");
        assert!(reacted[0].starts_with(&start), "{reacted:?}");
        // It arrives as it was written.
        let value = path.split_once('=').unwrap().1;
        let line = format!("q={value}{breaks}x-k");
        assert!(
            asked.lock().unwrap().iter().any(|it| it.contains(&line)),
            "{line}"
        );
        let found = listed(&app).await;
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            (&found[0].severity, &*found[0].path),
            (&Severity::Medium, path)
        );
        assert_eq!(retest(&app, found[0].id).await, "Still there", "{path}");
        repaired.store(true, Ordering::SeqCst);
        let says = retest(&app, found[0].id).await;
        assert!(says.starts_with("Gone ("), "{path}: {says}");
    }
}

#[test]
fn a_value_is_in_a_header_where_it_stands_as_a_word() {
    let is_in = |value: &str, name: &'static str, text: &str| {
        let answer = answered(200, name, text);
        input("q", value).is_in_a_header(&answer)
    };
    for (value, name, text) in [
        ("en", "set-cookie", "lang=en; Path=/"),
        ("/account", "location", "https://shop.example.com/account"),
        ("red shoe", "x-search", "red%20shoe"),
        ("10", "x-page-size", "10"),
    ] {
        assert!(is_in(value, name, text), "{value} {name}");
    }
    for (value, name, text) in [
        ("en", "content-security-policy", "frame-src token en-us"),
        ("1", "x-page", "1"),
        ("10", "content-length", "10"),
        ("29", "date", "Tue, 29 Dec 2026 07:00:00 GMT"),
        ("", "x-lang", "en"),
    ] {
        assert!(!is_in(value, name, text), "{value} {name}");
    }
}

#[tokio::test]
async fn what_was_repaired_is_told_as_gone() {
    static REPAIRED: AtomicBool = AtomicBool::new(false);
    fn is_kept_out(q: &str) -> bool {
        REPAIRED.load(Ordering::SeqCst) && (q.contains("..") || q.contains("example"))
    }
    let cases: [(&str, Page, &str); 8] = [
        (
            "/file?q=invoice.pdf",
            |q, _| match is_kept_out(q) {
                true => status(400, "no"),
                false => open(&below(q), false),
            },
            "Gone (400)",
        ),
        (
            "/go?q=/account",
            |q, _| leads(if is_kept_out(q) { "/" } else { q }),
            "Gone (302)",
        ),
        // The address is in the header still, and a browser stays here.
        (
            "/go?q=/account",
            |q, _| match is_kept_out(q) {
                true => leads(&format!("/leaving?to={q}")),
                false => leads(q),
            },
            "Gone (302)",
        ),
        // The control has the same sign-in and is answered as it was.
        (
            "/go?q=/account",
            |q, _| match is_kept_out(q) {
                true => leads(&format!("/login?next={q}")),
                false => leads(q),
            },
            "Gone (302)",
        ),
        // The session has ended for both.
        (
            "/go?q=/account",
            |q, _| match REPAIRED.load(Ordering::SeqCst) {
                true => leads(&format!("/login?next={q}")),
                false => leads(q),
            },
            "Signed out",
        ),
        // Such a control says nothing of the session.
        (
            "/go?q=/login/start",
            |q, _| match is_kept_out(q) {
                true => leads(&format!("/login?next={q}")),
                false => leads(q),
            },
            "Signed out",
        ),
        (
            "/go?q=/account",
            |q, _| {
                let next = if is_kept_out(q) { "/leaving?to=" } else { "" };
                ([("refresh", format!("0; url={next}{q}"))], "Wait").into_response()
            },
            "Gone (200)",
        ),
        // The header is gone, and a browser goes there all the same.
        (
            "/go?q=/account",
            |q, _| match is_kept_out(q) {
                true => ([("refresh", format!("0; url={q}"))], "Wait").into_response(),
                false => leads(q),
            },
            "Still there",
        ),
    ];
    for (path, shop, gone) in cases {
        REPAIRED.store(false, Ordering::SeqCst);
        let app = serve(shop).await;
        let id = browsed(&app, path, shop).await;
        says_of(&app, id).await;
        let found = listed(&app).await.remove(0);
        assert_eq!(retest(&app, found.id).await, "Still there", "{path}");
        REPAIRED.store(true, Ordering::SeqCst);
        assert_eq!(retest(&app, found.id).await, gone, "{path}");
    }
}

/// The load of a journal scans the row of a Retest once more, which has no note of
/// the check. The row of the finding is in the file by then, and its body with it.
#[tokio::test]
async fn a_start_after_a_crash_lists_no_file_of_a_retest() {
    const PATH: &str = r#"{"filter": {"q": "invoice.pdf"}}"#;
    for in_a_body in [false, true] {
        let app = serve(|q, _| open(&below(q), false)).await;
        let id = match in_a_body {
            true => post(&app, "POST", "application/json", PATH).await,
            false => answered_by(&app, app.walk("/file?q=invoice.pdf", &[]).await).await,
        };
        run(&app, id, json!({ "can_change": true })).await.unwrap();
        let found = listed(&app).await.remove(0);
        app.session.persist().await.unwrap();
        let shown = app.session.store.get(found.record_id).await.unwrap();
        let send = |request| {
            crate::proxy::try_send_replay_request_for_session(
                Arc::clone(&app.state),
                Arc::clone(&app.session),
                request,
                None,
                None,
                None,
                crate::proxy::SentFrom::Replay,
                &[],
            )
        };
        send(shown.editable_request()).await.unwrap();
        let told = app.listed_after_a_crash(" in response").await;
        assert!(told.is_empty(), "{told:?} {}", found.title);
        // What the person asks for elsewhere is told.
        let mut other = shown.editable_request();
        other.path = other.path.replacen('/', "/v2/", 1);
        send(other).await.unwrap();
        assert_eq!(app.listed_after_a_crash(" in response").await.len(), 1);
    }
}

// An older version saved the text of the header and nothing else.
#[tokio::test]
async fn a_finding_of_an_older_version_keeps_its_condition() {
    static REPAIRED: AtomicBool = AtomicBool::new(false);
    let shop: Page = |q, _| match REPAIRED.load(Ordering::SeqCst) {
        true => leads(&format!("/login?next={q}")),
        false => leads(q),
    };
    let app = serve(shop).await;
    let id = browsed(&app, "/go?q=/account", shop).await;
    says_of(&app, id).await;
    let mut older = serde_json::to_value(listed(&app).await.remove(0)).unwrap();
    let its = older["check"].as_object_mut().unwrap();
    assert!(its.remove("leads_to").is_some(), "{its:?}");
    let older: ScannerFinding = serde_json::from_value(older).unwrap();
    let id = older.id;
    app.session.scanner.replace_all(vec![older]).await;
    REPAIRED.store(true, Ordering::SeqCst);
    assert_eq!(retest(&app, id).await, "Still there");
}

#[tokio::test]
async fn what_reaches_nothing_costs_nothing_more() {
    let shop: Page = |q, _| match q.starts_with('/') {
        true => leads(q),
        false => page("Hello".to_string()),
    };
    let app = serve(shop).await;
    let mut counts = Vec::new();
    for path in ["/a?q=shoe", "/a?q=shoe.pdf", "/a?q=/account"] {
        let id = browsed(&app, path, shop).await;
        let asked = run(&app, id, json!({ "preview": true })).await.unwrap();
        counts.push((asked["planned"].clone(), asked["tries"].clone()));
    }
    let file = json!(["q: also as a path, up to /etc/passwd or win.ini"]);
    let both = json!([
        "q: also as an address at example.com, which Sniper does not open",
        "q: also with a line break and a header behind it",
    ]);
    let all = [
        (json!(24), Value::Null),
        (json!(40), file),
        (json!(38), both),
    ];
    assert_eq!(counts, all);
}

/// The passive scan leaves such rows to the check, so its answer is all there is of it.
#[tokio::test]
async fn what_came_once_is_told_with_its_request() {
    static LED: AtomicBool = AtomicBool::new(false);
    fn is_the_first(is_it: bool) -> bool {
        is_it && !LED.swap(true, Ordering::SeqCst)
    }
    let cases: [(&str, Page, &str); 4] = [
        (
            "/go?q=/account",
            |q, _| leads(if q.starts_with('/') || is_the_first(true) { q } else { "/" }),
            "https://HOST/ sent a browser to https://HOST/ once: its answers do not agree",
        ),
        // The server has enough of it, and the check ends.
        (
            "/go?q=/account",
            |q, _| match q.contains("example") && !is_the_first(true) {
                true => status(429, "Slow down"),
                false => leads(q),
            },
            "https://HOST/ sent a browser to https://HOST/ once: the check ended before it was sure",
        ),
        (
            "/file?q=invoice.pdf",
            |q, _| match q.contains("etc/passwd") && !is_the_first(true) {
                true => status(404, "nothing"),
                false => open(&below(q), false),
            },
            "../ gave root:x:0:0:root:/root:/bin/bash once: its answers do not agree",
        ),
        (
            "/x?q=lang-en",
            |q, _| match q.split_once("\r\n").filter(|_| is_the_first(true)) {
                Some((q, more)) => {
                    let (name, value) = more.split_once(": ").unwrap();
                    let headers = [("x-lang", q.to_string()), (name, value.to_string())];
                    (axum::response::AppendHeaders(headers), "Hello").into_response()
                }
                None => {
                    let q = q.replace(char::is_control, "");
                    ([("x-lang", q)], "Hello").into_response()
                }
            },
            "%0D%0AHEADER: 1 came back as a header once: its answers do not agree",
        ),
    ];
    for (path, shop, says) in cases {
        LED.store(false, Ordering::SeqCst);
        let app = serve(shop).await;
        let id = browsed(&app, path, shop).await;
        let answer = run(&app, id, json!({})).await.unwrap();
        let value = &answer["values"][0];
        let made_up = Regex::new(r"k[0-9a-f]{15}\.example\.com").unwrap();
        let told = value["says"].as_str().unwrap_or_default();
        let told = made_up.replace_all(told, "HOST").into_owned();
        let header = Regex::new(r"x-k[0-9a-f]{15}").unwrap();
        assert_eq!(header.replace_all(&told, "HEADER"), says, "{answer}");
        let all = answer["says"].as_str().unwrap();
        assert!(all.contains(value["says"].as_str().unwrap()), "{answer}");
        assert_eq!(value["came"], "unclear", "{answer}");
        // The row that shows it, and nothing is written in doubt.
        let row = value["request"].as_str().expect(says).parse().unwrap();
        let row = app.session.store.get(row).await.unwrap();
        assert_eq!(value["number"], row.sequence, "{answer}");
        assert_ne!(row.path, path);
        assert!(listed(&app).await.is_empty(), "{answer}");
    }
}

/// The passive scan sees the same in the rows of the check and of a Retest, and
/// says nothing more of it. What the person sends it tells.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_and_a_redirect_are_told_once() {
    let app = App::with(axum::Router::new().fallback(|uri: Uri| async move {
        let query = uri.query().unwrap_or_default().as_bytes();
        let (name, value) = url::form_urlencoded::parse(query).next().unwrap();
        match &*name {
            "next" => leads(&value),
            // It takes what begins with its own address.
            "own" if value != "/account" && !value.contains("://127.0.0.1") => status(400, "no"),
            "own" => leads(&value),
            _ => match open(&below(&value), false) {
                // It begins with a comment, as other files of the system do.
                it if uri.path() == "/file"
                    || it.status() != 200
                    || it.headers()["content-type"] == "text/html; charset=utf-8" =>
                {
                    it
                }
                _ => MAC_ACCOUNTS.into_response(),
            },
        }
    }))
    .await;
    let api = crate::api::router(Arc::clone(&app.state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rescan = format!(
        "http://{}/api/findings/rescan",
        listener.local_addr().unwrap()
    );
    tokio::spawn(async move { axum::serve(listener, api).await });
    let said = || async {
        let mut all = app.session.scanner.snapshot(None).await;
        let told = |it: &str| it.ends_with(" in response") || it.contains("redirect");
        all.retain(|it| told(&it.title) || it.title == "Credentials in URL");
        all.into_iter().map(|it| it.record_id).collect::<Vec<_>>()
    };
    let stays = |its: Vec<Uuid>| async move {
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            assert_eq!(said().await, its);
        }
    };
    let mut own = Vec::new();
    for (path, its) in [
        ("/file?file=invoice.pdf", "/file?file=../../etc/passwd"),
        ("/mac?file=invoice.pdf", "/mac?file=../../etc/passwd"),
        ("/go?next=/account", "/go?next=https://partner.example.com/"),
        (
            "/out?own=/account",
            "/out?own=http://127.0.0.1:s3cret@partner.example.com/",
        ),
    ] {
        let id = app.walk(path, &[("cookie", ADA)]).await;
        let id = answered_by(&app, id).await;
        let (told, reacted) = says_of(&app, id).await;
        assert_eq!(reacted.len(), 1, "{told}");
        stays(own.clone()).await;
        assert_eq!(retest(&app, listed(&app).await[0].id).await, "Still there");
        stays(own.clone()).await;

        let mut request = app.session.store.get(id).await.unwrap().editable_request();
        request.path = its.to_string();
        let sent = crate::proxy::try_send_replay_request_for_session(
            Arc::clone(&app.state),
            Arc::clone(&app.session),
            request,
            None,
            None,
            None,
            crate::proxy::SentFrom::Replay,
            &[],
        );
        own.insert(0, sent.await.unwrap().id);
        let waits = async {
            while said().await != own {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        let waited = tokio::time::timeout(std::time::Duration::from_secs(30), waits).await;
        assert!(waited.is_ok(), "{its}: {:?}", said().await);
    }
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let answer = client.post(rescan).json(&json!({})).send().await.unwrap();
    assert!(answer.status().is_success(), "{}", answer.status());
    assert_eq!(said().await, own);
}
