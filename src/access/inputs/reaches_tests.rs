use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;

use super::{
    super::{
        super::tests::App,
        tests::{browsed, listed, page, post, run, says_of, serve, status, Page, ACCOUNTS},
    },
    *,
};

const FILES: &str = "srv/files";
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
        ];
        if is_strict && !is_there.iter().any(|it| it.starts_with(&at)) {
            return status(404, "nothing");
        }
    }
    match &*parts.join("/") {
        "etc/passwd" => ACCOUNTS.into_response(),
        "srv/files/invoice.pdf" => page("Invoice 7".to_string()),
        "srv/files/mail/welcome" => page("Welcome".to_string()),
        _ => status(404, "nothing"),
    }
}

fn below(name: &str) -> String {
    format!("{FILES}/{name}")
}

/// Checks the finding again, as the button in the window does.
async fn retest(app: &App, id: Uuid) -> String {
    let router = recheck::routes().with_state(Arc::clone(&app.state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    let session = app.session.id();
    let url = format!("http://{at}/api/findings/{id}/retest?session_id={session}");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let answer = client.post(url).send().await.unwrap();
    let text = answer.text().await.unwrap();
    let checked: Value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("{text}"));
    checked["says"].as_str().unwrap().to_string()
}

#[test]
fn the_values_that_can_name_a_file() {
    let can = |name: &str, value: &str| {
        let input = Input {
            name: name.to_string(),
            part: Part::Query,
            at: 0..0,
            value: value.to_string(),
        };
        input.can_name_a_file()
    };
    for (name, value) in [
        ("q", "invoice.pdf"),
        ("q", "mail/welcome"),
        ("q", "/srv/files/a.pdf"),
        ("q", "img\\a.png"),
        ("lang", "en"),
        ("templateName", "welcome"),
        ("user[file]", "report-7"),
        ("image", "a.png"),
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
        ("filter", "a?b/c"),
    ] {
        assert!(!can(name, value), "{name}={value}");
    }
}

#[tokio::test]
async fn a_file_of_the_server_that_a_value_opens_is_told() {
    let cases: [(&str, &str, Page, &str); 8] = [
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
            "in a page",
            "/file?q=mail/welcome",
            |q, _| match open(&below(q), false) {
                it if it.headers()["content-type"] == "text/plain; charset=utf-8"
                    && it.status() == 200 =>
                {
                    page(format!("<pre>{ACCOUNTS}</pre>"))
                }
                it => it,
            },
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

#[tokio::test]
async fn a_path_in_a_body_is_tried_after_a_yes() {
    let app = serve(|q, _| open(&below(q), false)).await;
    let body = r#"{"filter": {"q": "invoice.pdf"}}"#;
    let id = post(&app, "POST", "application/json", body).await;
    let asked = run(&app, id, json!({ "preview": true })).await.unwrap();
    assert_eq!(asked["can_change"], true);
    assert!(run(&app, id, json!({})).await.is_err());
    let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
    let says = "filter.q opens /etc/passwd: ../ gives root:x:0:0:root:/root:/bin/bash";
    assert_eq!(answer["values"][0]["says"], says, "{answer}");
}

#[tokio::test]
async fn what_was_repaired_is_told_as_gone() {
    static REPAIRED: AtomicBool = AtomicBool::new(false);
    let shop: Page = |q, _| match REPAIRED.load(Ordering::SeqCst) && q.contains("..") {
        true => status(400, "no"),
        false => open(&below(q), false),
    };
    let app = serve(shop).await;
    let id = browsed(&app, "/file?q=invoice.pdf", shop).await;
    says_of(&app, id).await;
    let found = listed(&app).await.remove(0);
    assert_eq!(retest(&app, found.id).await, "Still there");
    REPAIRED.store(true, Ordering::SeqCst);
    assert_eq!(retest(&app, found.id).await, "Gone (400)");
}

#[tokio::test]
async fn what_looks_like_no_path_costs_nothing_more() {
    let shop: Page = |_, _| page("Hello".to_string());
    let app = serve(shop).await;
    let mut counts = Vec::new();
    for path in ["/a?q=shoe", "/a?q=shoe.pdf"] {
        let id = browsed(&app, path, shop).await;
        let asked = run(&app, id, json!({ "preview": true })).await.unwrap();
        counts.push((asked["planned"].clone(), asked["tries"].clone()));
    }
    let tries = json!(["q: also as a path, up to /etc/passwd or win.ini"]);
    assert_eq!(counts, [(json!(19), Value::Null), (json!(30), tries)]);
}
