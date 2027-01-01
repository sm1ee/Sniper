use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{http::Uri, response::Html};
use rand::{prelude::SliceRandom, rngs::StdRng, Rng, SeedableRng};
use serde_json::json;

use super::{
    super::{
        inputs::CheckInputs,
        tests::{App, Stops, ADA},
    },
    *,
};
use crate::{model::MessageRecord, runtime::RuntimeSettingsUpdate};

#[path = "params_models.rs"]
mod models;

/// What a server is asked: the value of a name in the address or of a header,
/// the address, and which request in a row it is.
struct Asked<'a> {
    uri: &'a Uri,
    headers: &'a HeaderMap,
    at: usize,
}

impl Asked<'_> {
    fn has(&self, name: &str) -> Option<String> {
        let query = self.uri.query().unwrap_or_default();
        let mut pairs = url::form_urlencoded::parse(query.as_bytes());
        let value = pairs.find(|(it, _)| it == name).map(|it| it.1.into_owned());
        let header = || self.headers.get(name)?.to_str().ok().map(str::to_string);
        value.or_else(header)
    }

    fn names(&self) -> usize {
        self.uri.query().map_or(0, |it| it.matches('&').count() + 1)
    }
}

type Page = fn(Asked) -> Response;

fn page(body: &str) -> Response {
    Html(format!("<title>Shop</title><main>{body}</main>")).into_response()
}

fn status(status: u16, body: &str) -> Response {
    let status = StatusCode::from_u16(status).unwrap();
    (status, body.to_string()).into_response()
}

const SHOES: &str = "<ul><li>Red shoe</li><li>Blue shoe</li></ul>";

/// The shoes, and those that were deleted for whoever knows the name.
fn shoes(asked: &Asked) -> String {
    match asked.has("include_deleted") {
        Some(_) => SHOES.replace("</ul>", "<li>Old boot</li></ul>"),
        None => SHOES.to_string(),
    }
}

async fn serve(page: Page) -> App {
    let count = Arc::new(AtomicUsize::new(0));
    let router = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
        let at = count.fetch_add(1, Ordering::SeqCst);
        let (uri, headers) = (&uri, &headers);
        let answer = page(Asked { uri, headers, at });
        async move { answer }
    });
    App::with(router).await
}

async fn run(app: &App, request: Uuid, more: Value) -> Result<Value, String> {
    run_as(app, &HeaderMap::new(), request, more).await
}

async fn run_as(
    app: &App,
    headers: &HeaderMap,
    request: Uuid,
    more: Value,
) -> Result<Value, String> {
    let mut asked = json!({ "session_id": app.session.id(), "request": request.to_string() });
    let fields = asked.as_object_mut().unwrap();
    fields.extend(more.as_object().unwrap().clone());
    let asked = serde_json::from_value(asked).unwrap();
    match guessed(Arc::clone(&app.state), &None, headers, asked).await {
        Ok(answer) => Ok(answer),
        Err(response) => {
            let status = response.status().as_u16();
            let body = axum::body::to_bytes(response.into_body(), 4096).await;
            let why = String::from_utf8_lossy(&body.unwrap()).into_owned();
            Err(format!("{status} {why}"))
        }
    }
}

/// The rows that a run left.
async fn sent(app: &App) -> Vec<TransactionRecord> {
    let mut sent = Vec::new();
    for row in app.session.store.list(&Default::default()).await {
        let record = app.session.store.get(row.id).await.unwrap();
        if record.notes.iter().any(|note| note == PARAMS_NOTE) {
            assert!(record.is_a_guess() && record.is_sent_by_sniper());
            sent.push(record);
        }
    }
    sent
}

async fn listed(app: &App) -> Vec<ScannerFinding> {
    let mut found = app.session.scanner.snapshot(None).await;
    found.retain(|it| it.category == PARAMS);
    found
}

/// What a run says, and what it found, once it is sure that it kept to what it
/// counted.
async fn says(app: &App, path: &str, more: Value) -> (String, Vec<String>, u64) {
    let id = app.walk(path, &[("cookie", ADA)]).await;
    let mut preview = more.clone();
    preview["preview"] = true.into();
    let planned = run(app, id, preview).await.unwrap()["planned"].clone();
    let before = sent(app).await.len();
    let answer = run(app, id, more).await.unwrap();
    let went = sent(app).await.len() - before;
    assert_eq!(answer["sent"], went, "{answer}");
    assert!(went as u64 <= planned.as_u64().unwrap(), "{answer}");
    let values = answer["values"].as_array().unwrap().iter();
    let found = values.filter(|it| it["came"] != "unclear");
    let found: Vec<_> = found
        .map(|it| it["says"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(answer["finding"].is_string(), !found.is_empty(), "{answer}");
    (
        answer["says"].as_str().unwrap().to_string(),
        found,
        went as u64,
    )
}

#[test]
fn the_names_that_are_listed() {
    let count = |part| listed_names(part).len();
    assert!((1_000..=1_500).contains(&count(Part::Query)));
    assert!((90..=120).contains(&count(Part::Headers)));
    fn listed_names(part: Part) -> Vec<&'static str> {
        super::listed(part).collect()
    }
    let query = listed_names(Part::Query);
    assert_eq!(query.iter().collect::<HashSet<_>>().len(), query.len());
    for name in query.into_iter().chain(FLAGS) {
        assert!(is_a_name(name), "{name}");
    }

    let headers = listed_names(Part::Headers);
    let plain: HashSet<_> = headers.iter().map(|it| it.to_ascii_lowercase()).collect();
    assert_eq!(plain.len(), headers.len());
    // They end or split a request, move it, or say how its body is read.
    let never = [
        "host",
        "content-length",
        "transfer-encoding",
        "connection",
        "upgrade",
        "expect",
        "range",
        "if-range",
        "te",
        "trailer",
        "keep-alive",
        "http2-settings",
        "content-encoding",
        "content-type",
        "accept-encoding",
        "cookie",
        "authorization",
        "max-forwards",
    ];
    for name in &plain {
        assert!(!never.contains(&&**name), "{name}");
        let is_apart = ["proxy-", "sec-", "x-sniper", ":"];
        assert!(!is_apart.iter().any(|it| name.starts_with(it)), "{name}");
        let header = HeaderRecord {
            name: name.clone(),
            value: value(),
        };
        assert!(crate::sign_ins::of(&[header]).is_empty(), "{name}");
        assert!(name
            .bytes()
            .all(|it| it.is_ascii_alphanumeric() || it == b'-'));
    }
}

#[test]
fn what_an_old_app_does_by_a_name_is_not_asked_for() {
    for name in [
        "delete",
        "doDelete",
        "delete_user",
        "logout",
        "user.remove",
        "RESET",
        "sendMail",
        // Nor what signs in, an id, an address or a text.
        "password",
        "sid",
        "access_token",
        "csrf_token",
        "64a7c3f29b1d0e8f5a6b7c8d",
        "ada@example.com",
        "12",
        "a b",
        "",
    ] {
        assert!(!is_a_name(name), "{name}");
    }
    for name in [
        "include_deleted",
        "isDeleted",
        "logout_url",
        "address",
        "user.name",
        "_method",
        "Q",
    ] {
        assert!(is_a_name(name), "{name}");
    }
}

#[test]
fn what_a_page_repeats_of_a_request_says_nothing() {
    let (a, b) = (value(), value());
    for (text, left) in [
        (format!("/me?debug={a}&lang={b}"), "/me"),
        (format!("/s?q=1&amp;debug={a}&amp;lang={b}\""), "/s?q=1\""),
        (format!("%2Fs%3Fdebug%3D{a}%26lang%3d{b}"), "%2Fs"),
        (format!(r"/s?q=1\u0026debug={a}"), "/s?q=1"),
        (
            format!(r#"{{"debug":"{a}","lang": "{b}","q":1}}"#),
            r#"{"q":1}"#,
        ),
        (
            format!(r#"{{"q":1,"debug":"{a}", "lang":"{b}"}}"#),
            r#"{"q":1}"#,
        ),
        (format!(r#"{{"debug":"{a}"}}"#), "{}"),
        // Sorted, with those of the request itself in between.
        (format!("/s?debug={a}&id=7&lang={b}"), "/s?id=7"),
        (format!("/s?a={a}&b={b}&q=&z={a}"), "/s?q="),
        (
            format!("/s?a={a}&amp;b={b}&amp;ids%5B%5D=\""),
            "/s?ids%5B%5D=\"",
        ),
        (format!("%3Fa%3D{a}%26q%3D%26z%3D{b}"), "%3Fq%3D"),
        // Django writes it so in a script.
        (
            format!("/s?q=1&debug={a}&lang={b}")
                .replace('&', r"\u0026")
                .replace('=', r"\u003D")
                .replace('-', r"\u002D"),
            r"/s?q\u003D1",
        ),
        (format!("/s?debug={a}&lang={b}").to_uppercase(), "/S"),
        // Cut in the name or the value of another one, in the first, or behind one.
        (format!("/s?debug={a}&lang={}…", &b[..9]), "/s"),
        (format!("/s?q=1&amp;debug={a}&amp;la..."), "/s?q=1"),
        (format!("/s?q=1&amp;debug={a}&amp;"), "/s?q=1"),
        (format!("/s?q=1&debug={a}&hellip;</i>"), "/s?q=1</i>"),
        (format!("/s?q=1&aa3f9ac07={}…", &b[..9]), "/s?q=1"),
        ("/s?q=1&aa3f9…".to_string(), "/s?q=1"),
        // What ends the address stays.
        (format!("/s?q=1&debug={a}&quot;"), "/s?q=1&quot;"),
        (format!("/s?debug={a}&lang={b}&quot;"), "/s&quot;"),
        ("/s?q=1&aardvark=1".to_string(), "/s?q=1&aardvark=1"),
        (format!("/s?q=1&debug={a}&last=1"), "/s?q=1&last=1"),
        (format!("<b>{a}</b>"), "<b></b>"),
    ] {
        assert_eq!(without_sent(&text, &SENT), left, "{text}");
    }
}

#[test]
fn a_body_is_cut_where_its_parts_end() {
    let sent = value();
    for (body, expected) in [
        (
            "<li id=\"n12\">Red shoe</li>\r\n<li id=\"n7\">",
            &["/li", "Red shoe", "li id=\"n#\""][..],
        ),
        (
            r#"{"at":"10:02:07.5","items":[{"name":"Old boot","price":4.50}]}"#,
            &[
                "\"at\":\"#\"",
                "\"items\":",
                "\"name\":\"Old boot\"",
                "\"price\":#",
            ],
        ),
        // A random word is no name of a class.
        (
            "<i class=navigation-container id=3f9ac07be21d4456>",
            &["i class=navigation-container id=#"],
        ),
        (
            &format!("<a href=\"/s?q=1&debug={sent}\">"),
            &["a href=\"/s?q=#\""],
        ),
        ("", &[]),
    ] {
        let mut cut: Vec<_> = pieces(body).into_iter().collect();
        cut.sort();
        assert_eq!(cut, expected, "{body}");
    }
}

#[tokio::test]
async fn a_name_that_does_something_is_told_with_what_it_does() {
    let changes = "include_deleted changes the answer";
    let cases: [(&str, &str, Page, &[&str]); 12] = [
        (
            "a flag that is on by 1 alone",
            "/me",
            |it| {
                let is_on = it.has("debug").as_deref() == Some("1");
                page(if is_on {
                    "<pre>DB_HOST=db.example.com</pre>"
                } else {
                    SHOES
                })
            },
            &["debug=1 changes the answer"],
        ),
        (
            "a flag that is on by true, in a page that repeats its address",
            "/search?q=shoe",
            |it| {
                let is_on = it.has("is_admin").as_deref() == Some("true");
                let more = if is_on {
                    "<a href=/admin>Admin</a>"
                } else {
                    ""
                };
                let own = it.uri.to_string().replace('&', "&amp;");
                page(&format!("{SHOES}{more}<link rel=canonical href=\"{own}\">"))
            },
            &["is_admin=true changes the answer"],
        ),
        (
            "a hidden name",
            "/search?q=shoe",
            |it| page(&shoes(&it)),
            &[changes],
        ),
        (
            "without a query of its own",
            "/me",
            |it| page(&shoes(&it)),
            &[changes],
        ),
        (
            "one that comes back",
            "/search?q=shoe",
            |it| page(&format!("<html lang={:?}>{SHOES}", it.has("lang"))),
            &["lang comes back in the page"],
        ),
        (
            "one that comes back in a header",
            "/search?q=shoe",
            |it| match it.has("next") {
                Some(next) => (StatusCode::OK, [("x-next", next)], SHOES).into_response(),
                None => page(SHOES),
            },
            &["next comes back in x-next"],
        ),
        (
            "one in a cookie that is there anyway",
            "/search?q=shoe",
            |it| {
                let lang = it.has("lang").unwrap_or("en".into());
                ([("set-cookie", format!("lang={lang}"))], page(SHOES)).into_response()
            },
            &["lang comes back in set-cookie"],
        ),
        // `format` hides what the others of its group do.
        (
            "three of one group",
            "/search?q=shoe",
            |it| match it.has("format") {
                Some(_) => status(400, "No such format"),
                None => page(&format!("{}{:?}", shoes(&it), it.has("lang"))),
            },
            &[
                "lang comes back in the page",
                "format changes the answer: 400 and not 200",
                changes,
            ],
        ),
        (
            "a time and a random id in each answer",
            "/search?q=shoe",
            |it| {
                let at = format!("2026-01-02T10:{:02}:{:02}Z", it.at / 60 % 60, it.at % 60);
                let id = Uuid::new_v4();
                page(&format!("{}<p>{at}</p><!-- {id} -->", shoes(&it)))
            },
            &[changes],
        ),
        // A page that names its own address has each name.
        (
            "a page that repeats its address",
            "/search?q=shoe",
            |it| {
                let own = it.uri.to_string().replace('&', "&amp;");
                let lang = it.has("lang").unwrap_or_default();
                page(&format!(
                    "<link rel=canonical href=\"{own}\"><b title=\"{lang}\">{}",
                    shoes(&it)
                ))
            },
            &["lang comes back in the page", changes],
        ),
        (
            "an error that repeats the address",
            "/search?q=shoe",
            |it| match it.has("format") {
                Some(_) => status(400, &format!("Bad request: {}", it.uri)),
                None => page(SHOES),
            },
            &["format changes the answer: 400 and not 200"],
        ),
        (
            "a list that got one more in between",
            "/search?q=shoe",
            |it| {
                let more = if it.at > 6 { "<p>Green shoe</p>" } else { "" };
                page(&format!("{}{more}", shoes(&it)))
            },
            &[changes],
        ),
    ];
    for (what, path, page, expected) in cases {
        let app = serve(page).await;
        let (told, found, sent) = says(&app, path, json!({})).await;
        eprintln!("{what}: {sent} requests: {told}");
        assert_eq!(found, expected, "{what}: {told}");
        let count = count_of(expected.len(), "name");
        let left_out = match what {
            "a list that got one more in between" => {
                " What the page changes by itself was left out."
            }
            _ => "",
        };
        assert_eq!(told, format!("{count} found.{left_out}"), "{what}");
        let listed = listed(&app).await;
        assert_eq!(listed.len(), 1, "{what}");
        assert_eq!(listed[0].title, "Parameters that nothing shows");
        for line in expected {
            assert!(listed[0].detail.contains(line), "{}", listed[0].detail);
        }
    }
}

// Go and Rails write the names of an address in their own order. Each name before
// `id` was told as one that changes the page.
#[tokio::test]
async fn a_name_that_was_found_can_go_on_to_check_inputs_by_itself() {
    let app = serve(|it| {
        let shown = it.has("debug").map(|it| format!("<pre>{it}</pre>"));
        page(&format!("{SHOES}{}", shown.unwrap_or_default()))
    })
    .await;
    let id = app.walk("/shoes?id=7", &[("cookie", ADA)]).await;
    let answer = run(&app, id, json!({})).await.unwrap();
    assert_eq!(answer["values"][0]["name"], "debug", "{answer}");
    let asked = json!({
        "session_id": app.session.id(), "request": answer["values"][0]["request"],
    });
    let asked: CheckInputs = serde_json::from_value(asked).unwrap();
    let plan = asked.plan(&app.session, &app.state).await.unwrap();
    // The names beside it are there for comparison, and no app has them.
    assert_eq!(plan.names(), ["id", "debug"]);

    let names = LIST.lines().filter(|it| is_made_up(it));
    assert_eq!(names.collect::<Vec<_>>(), [""; 0]);
    for name in ["aardvark", "aa", "zzz", "zz-top", "aa12", "debug"] {
        assert!(!is_made_up(name), "{name}");
    }
}

#[tokio::test]
async fn a_page_that_sorts_the_names_of_its_address_shows_none() {
    let app = serve(|it| {
        let query = it.uri.query().unwrap_or_default().as_bytes();
        let mut pairs: Vec<_> = url::form_urlencoded::parse(query).collect();
        pairs.sort();
        let mut own = url::form_urlencoded::Serializer::new(String::new());
        let own = own.extend_pairs(pairs).finish().replace('&', "&amp;");
        page(&format!("<a href=\"/search?{own}\">Here</a>{}", shoes(&it)))
    })
    .await;
    let (told, found, _) = says(&app, "/search?id=3", json!({})).await;
    assert_eq!(found, ["include_deleted changes the answer"], "{told}");
    assert_eq!(told, "1 name found.");
}

// Next.js writes the query as JSON in a text of a script, Livewire and Inertia as
// JSON in an attribute, and a filter keeps it in fields of its form. No name was
// guessed there: each unknown one changed the answer.
#[tokio::test]
async fn a_page_can_write_the_query_in_other_forms() {
    let app = serve(|it| {
        let query = it.uri.query().unwrap_or_default().as_bytes();
        let pairs: Vec<(String, String)> =
            url::form_urlencoded::parse(query).into_owned().collect();
        let fields = pairs.iter().map(|(name, value)| {
            format!("<input type=\"hidden\" name=\"{name}\" value=\"{value}\">\n")
        });
        let fields: String = fields.collect();
        let json: serde_json::Map<_, _> = pairs
            .into_iter()
            .map(|(name, value)| (name, value.into()))
            .collect();
        let json = Value::from(json).to_string();
        let twice = Value::from(Value::from(format!("__PAGE__?{json}")).to_string());
        page(&format!(
            "<form>\n{fields}</form><i data-page=\"{}\"></i><script>push({twice})</script>{}",
            json.replace('"', "&quot;"),
            shoes(&it)
        ))
    })
    .await;
    let (told, found, _) = says(&app, "/search?q=shoe", json!({})).await;
    assert_eq!(found, ["include_deleted changes the answer"], "{told}");
    assert_eq!(told, "1 name found.");
}

// Next.js writes `__PAGE__` for a page without a query and `__PAGE__?{…}` for one
// with any, and a shop shows "Clear filters" there.
#[tokio::test]
async fn a_page_can_tell_that_its_address_has_a_query() {
    let app = serve(|it| {
        let clear = if it.uri.query().is_some() {
            "<a href=/shoes>Clear filters</a>"
        } else {
            ""
        };
        page(&format!("{clear}{}", shoes(&it)))
    })
    .await;
    let (told, found, _) = says(&app, "/shoes", json!({})).await;
    assert_eq!(found, ["include_deleted changes the answer"], "{told}");
    assert_eq!(told, "1 name found.");
}

// It was only told where a page did not repeat its address too.
#[tokio::test]
async fn a_value_in_a_field_is_told_in_a_page_that_repeats_its_address() {
    let app = serve(|it| {
        let own = it.uri.to_string().replace('&', "&amp;");
        let next = it.has("return_to").unwrap_or_default();
        page(&format!(
            "<link rel=canonical href=\"{own}\">{SHOES}<input type=hidden name=return_to value=\"{next}\">"
        ))
    })
    .await;
    let (told, found, _) = says(&app, "/search?q=shoe", json!({})).await;
    assert_eq!(found, ["return_to comes back in the page"], "{told}");
    // WordPress has the address in a field too, beside those that it was sent.
    let app = serve(|it| {
        let own = it.uri.to_string().replace('&', "&#038;");
        let next = it
            .has("return_to")
            .map(|next| format!("<input type=\"hidden\" name=\"return_to\" value=\"{next}\" />"));
        page(&format!(
            "{SHOES}<input type=\"hidden\" name=\"_wp_http_referer\" value=\"{own}\" />{}",
            next.unwrap_or_default()
        ))
    })
    .await;
    let (told, found, _) = says(&app, "/contact/", json!({})).await;
    assert_eq!(found, ["return_to comes back in the page"], "{told}");
}

// A page to sign in on hands on what it knows, and nothing else.
#[tokio::test]
async fn many_names_that_come_back_are_each_told() {
    const PASSED_ON: [&str; 5] = ["client_id", "redirect_uri", "state", "lang", "email"];
    let app = serve(|it| {
        let sent = PASSED_ON
            .iter()
            .filter_map(|name| Some((*name, it.has(name)?)));
        let is_fields = it.uri.path() == "/login";
        let sent: String = sent
            .map(|(name, value)| match is_fields {
                true => format!("<input type=\"hidden\" name=\"{name}\" value=\"{value}\">"),
                false => format!("&amp;{name}={value}"),
            })
            .collect();
        page(&match is_fields {
            true => format!("{SHOES}<form>{sent}</form>"),
            false => format!("{SHOES}<a href=\"/join?a=1{sent}\">Join</a>"),
        })
    })
    .await;
    for path in ["/login", "/welcome"] {
        let (told, mut found, _) = says(&app, path, json!({})).await;
        let mut expected = PASSED_ON.map(|name| format!("{name} comes back in the page"));
        (found.sort(), expected.sort());
        assert_eq!(found, expected, "{told}");
        assert_eq!(told, "5 names found.");
    }
}

// Two that do something only together. The page was said to change by itself, and
// what was found before was dropped.
#[tokio::test]
async fn names_that_act_together_take_nothing_else_away() {
    let app = serve(|it| {
        let both = it.has("start").is_some() && it.has("end").is_some();
        let more = if both {
            "<p>No shoes in that time</p>"
        } else {
            ""
        };
        page(&format!("{more}{}", shoes(&it)))
    })
    .await;
    let (told, found, _) = says(&app, "/search?q=shoe", json!({})).await;
    assert_eq!(found, ["include_deleted changes the answer"], "{told}");
    // Which two is not known, so none is named.
    let expected = "1 name found. Some names may change the answer only together.";
    assert_eq!(told, expected);
}

// A run can end while what was found is asked for again.
#[tokio::test]
async fn what_was_found_is_not_lost_when_the_run_ends() {
    let app = serve(|_| page(SHOES)).await;
    let id = app.walk("/search?q=shoe", &[]).await;
    let mut lost = Vec::new();
    for end in 60..100 {
        let page = move |asked: Asked| {
            let mut any = StdRng::seed_from_u64(asked.at as u64);
            // It holds still until something was found.
            let moving = version(asked.at > 50 && any.gen());
            moving_page(&asked, true, &moving)
        };
        let ran = run_until(&app, id, Part::Query, page, end).await;
        if ran.sent > 50 && !ran.values.iter().any(|it| DO.contains(&&*it.name)) {
            lost.push((end, ran.says));
        }
    }
    assert!(lost.is_empty(), "{lost:#?}");
}

// Each made-up name began with `k`, so that a page that cuts its address after the
// first letter of a name showed the same for all of them. Then each name of the
// list changed the page.
#[tokio::test]
async fn a_page_that_cuts_its_address_shows_none() {
    let app = serve(|it| {
        let own = it.uri.to_string();
        page(&format!("{SHOES}<i>{}…</i>", &own[..own.len().min(52)]))
    })
    .await;
    let (told, found, _) = says(&app, "/search?q=shoe", json!({})).await;
    assert!(found.is_empty(), "{told} {found:?}");
    assert_eq!(told, "Nothing found.");
}

#[tokio::test]
async fn nothing_is_written_in_doubt() {
    let nothing = "Nothing found.";
    let cases: [(&str, Page, &str); 12] = [
        ("ignored", |_| page(SHOES), nothing),
        (
            "a counter",
            |it| page(&format!("{SHOES}{} people look at this", 1000 + it.at * 7)),
            "Nothing found. What the page changes by itself was left out.",
        ),
        (
            "a page of which little holds still",
            |it| {
                let words = (0..9).map(|word| letters(it.at * 9 + word));
                page(&words.collect::<Vec<_>>().join("<br>"))
            },
            "Nothing found. Only the status was compared: the page changes by itself.",
        ),
        (
            "each unknown name is refused",
            |it| match it.names() {
                1 => page(SHOES),
                _ => status(400, "Unknown parameter"),
            },
            "Stopped: each unknown name is answered with 400.",
        ),
        (
            "each unknown name is counted",
            |it| page(&format!("{SHOES}{} filters", it.names())),
            "Stopped: each unknown name changes the answer.",
        ),
        // It went on to the last request that was counted.
        (
            "it leads to another address each time",
            |it| {
                axum::response::Redirect::to(&format!("/shoes?state={}", letters(it.at)))
                    .into_response()
            },
            "Stopped: the page changes by itself.",
        ),
        // Each name of a request is in a list of the page, without its value.
        (
            "it signs out",
            |_| axum::response::Redirect::to("/login").into_response(),
            "Stopped: Looks signed out.",
        ),
        (
            "down",
            |_| status(503, "Down"),
            "Stopped: the server answers 503.",
        ),
        (
            "a cache that does not look at the names",
            |it| {
                (
                    [("x-cache", if it.at > 0 { "HIT" } else { "MISS" })],
                    page(SHOES),
                )
                    .into_response()
            },
            "Stopped: a cache gives one answer whatever names the address has.",
        ),
        (
            "it has had enough",
            |it| match it.at {
                0..=4 => page(SHOES),
                _ => status(429, "Slow down"),
            },
            "the server answers 429.",
        ),
        // Every name was asked for to the end, it said, and nothing was found.
        (
            "it lets nobody in who asks so often",
            |it| match it.at {
                0..=6 => page(SHOES),
                _ => status(403, "Blocked"),
            },
            "the request as it is answers 403 now: the app can have kept a name in your session, \
             so sign in again.",
        ),
        (
            "a 500 now and then",
            |it| match it.at % 7 {
                6 => status(500, "Oops"),
                _ => page(SHOES),
            },
            "Nothing found.",
        ),
    ];
    for (what, page, expected) in cases {
        let app = serve(page).await;
        let (told, found, sent) = says(&app, "/search?q=shoe", json!({})).await;
        eprintln!("{what}: {sent} requests: {told}");
        assert!(found.is_empty(), "{what}: {found:?}");
        match what {
            "it has had enough" | "it lets nobody in who asks so often" => {
                assert!(told.starts_with("Stopped after "), "{told}");
                assert!(told.ends_with(expected), "{told}");
            }
            "a 500 now and then" => assert!(told.starts_with(expected), "{told}"),
            _ => assert_eq!(told, expected, "{what}"),
        }
        assert!(listed(&app).await.is_empty(), "{what}");
    }
}

// "The request as it is answers 500" was all that the person heard of a session that the
// run had left broken, in their browser too.
#[tokio::test]
async fn a_name_that_the_app_keeps_in_the_session_is_told() {
    let kept = "Stopped: the request as it is answers 500 now: the app can have kept a name in \
                your session, so sign in again.";
    // Without a session there is nothing to keep it in.
    for (cookie, expected) in [
        (Some(("cookie", ADA)), kept),
        (None, "Stopped: the request as it is answers 500."),
    ] {
        let lang = Arc::new(std::sync::Mutex::new("en".to_string()));
        let router = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
            let (uri, headers) = (&uri, &headers);
            let mut lang = lang.lock().unwrap();
            if let Some(name) = (Asked {
                uri,
                headers,
                at: 0,
            })
            .has("lang")
            {
                *lang = name;
            }
            let answer = match &**lang {
                "en" => page(SHOES),
                _ => status(500, "Failed to open lang/"),
            };
            async move { answer }
        });
        let app = App::with(router).await;
        let id = app.walk("/shoes?q=red", &Vec::from_iter(cookie)).await;
        let answer = run(&app, id, json!({})).await.unwrap();
        assert_eq!(answer["says"], expected, "{answer}");
    }
}

/// What of a page changes by itself, by chance and by which request in a row it is.
pub(in crate::access) type Moving = fn(&mut StdRng, usize) -> String;

pub(in crate::access) const MOVING: [(&str, Moving); 16] = [
    ("an ad out of five in turn", |_, at| {
        let ads = ["Boots", "Laces", "Socks", "Polish", "Belts"];
        format!("<aside><b>{}</b> for less</aside>", ads[at % 5])
    }),
    ("a counter", |any, at| {
        let more = any.gen_range(0..5);
        format!("<p>{} people look at this</p>", 990 + at * 3 + more)
    }),
    ("a list in random order", |any, _| {
        let mut items = ["Red", "Blue", "Green", "Black", "White", "Grey"];
        items.shuffle(any);
        format!("<ol><li>{}</li></ol>", items.join("</li><li>"))
    }),
    ("five related items out of thirty", |any, _| {
        let items = rand::seq::index::sample(any, 30, 5).into_iter();
        let items = items.map(|it| format!("<li>{}</li>", letters(it)));
        format!("<ol>{}</ol>", items.collect::<String>())
    }),
    ("when somebody was seen last", |any, _| {
        let times = ["just now", "a minute ago", "3 minutes ago", "yesterday"];
        let mut time = || times.choose(any).unwrap();
        format!("<i>Ada, {}</i><i>Bob, {}</i>", time(), time())
    }),
    ("a token of a form", |any, _| {
        let (long, short) = (any.gen::<u128>(), any.gen_range(0..30));
        let short = letters(short);
        format!("<input name=csrf value={long:032x}><input name=n value={short}>")
    }),
    ("two servers in turn", |_, at| version(at % 2 == 0)),
    ("two servers by chance", |any, _| version(any.gen())),
    ("four servers, one of them older", |_, at| {
        version(at % 4 == 0)
    }),
    ("a line more from some request on", |_, at| {
        let more = if at % 97 > 12 {
            "<p>New in: clogs</p>"
        } else {
            ""
        };
        more.to_string()
    }),
    ("one of two looks by chance", |any, _| {
        let looks = ["<button>Buy</button>", "<button>Add to bag</button>"];
        looks.choose(any).unwrap().to_string()
    }),
    ("a line in one of two answers", |any, _| {
        let more = if any.gen() {
            "<p>Free delivery</p>"
        } else {
            ""
        };
        more.to_string()
    }),
    ("a banner in one answer of ten", |any, _| {
        let is_there = any.gen_bool(0.1);
        let more = if is_there { "<h2>Winter sale</h2>" } else { "" };
        more.to_string()
    }),
    ("a line that one answer of ten lacks", |any, _| {
        let is_there = any.gen_bool(0.9);
        let more = if is_there { "<h2>Winter sale</h2>" } else { "" };
        more.to_string()
    }),
    ("a line in three answers of ten", |any, _| {
        let more = if any.gen_bool(0.3) {
            "<h2>Sale</h2>"
        } else {
            ""
        };
        more.to_string()
    }),
    ("much at once", |any, at| {
        let all = MOVING[..13].iter().map(|(_, moving)| moving(any, at));
        // Without what stays, less than half of the page would hold still.
        let still = (0..60).map(|it| format!("<b>{}</b>", letters(it)));
        all.chain(still).collect()
    }),
];

/// A word for each number, without a digit in it.
pub(in crate::access) fn letters(number: usize) -> String {
    let letter = |it: usize| char::from(b'a' + (it % 26) as u8);
    format!("{}{}shoe", letter(number), letter(number / 26))
}

fn version(is_old: bool) -> String {
    match is_old {
        true => "<nav class=old><a>Shoes</a></nav><script src=/a.js></script>".to_string(),
        false => "<nav class=new><a>All shoes</a></nav><script src=/b.js></script>".to_string(),
    }
}

/// The names that do something in a page that changes by itself: one adds a
/// block, one takes a line away, and one changes a word.
const DO: [&str; 3] = ["include_deleted", "theme", "currency"];

fn moving_page(asked: &Asked, does: bool, moving: &str) -> String {
    let does = |name: &str| does && asked.has(name).is_some();
    let more = if does(DO[0]) {
        "<ul><li>Old boot</li></ul>"
    } else {
        ""
    };
    let less = if does(DO[1]) {
        ""
    } else {
        "<p>Light or dark</p>"
    };
    let word = if does(DO[2]) { "dollar" } else { "euro" };
    format!(
        "<h1>Shoes</h1><a href=/>Home</a><a href=/bags>Bags</a>{moving}{SHOES}{more}{less}\
         <p>Prices in {word}</p><footer>Help</footer>"
    )
}

/// What a page that needs no server answers.
struct Reply {
    status: u16,
    headers: HeaderMap,
    body: String,
}

impl From<String> for Reply {
    fn from(body: String) -> Self {
        let kind = match body.starts_with('{') {
            true => "application/json",
            false => "text/html",
        };
        let mut headers = HeaderMap::new();
        headers.insert("content-type", kind.parse().unwrap());
        Self {
            status: 200,
            headers,
            body,
        }
    }
}

/// A run over a page that needs no server.
async fn run_without_a_server<R: Into<Reply>>(
    app: &App,
    captured: Uuid,
    part: Part,
    page: impl Fn(Asked) -> R + Send + Sync + 'static,
) -> Outcome {
    run_until(app, captured, part, page, usize::MAX).await
}

/// The same, and it ends after so many requests.
async fn run_until<R: Into<Reply>>(
    app: &App,
    captured: Uuid,
    part: Part,
    page: impl Fn(Asked) -> R + Send + Sync + 'static,
    end: usize,
) -> Outcome {
    let asked = GuessParameters {
        session_id: app.session.id(),
        request: captured.to_string(),
        part,
        can_lock: false,
        preview: false,
    };
    let plan = asked.plan(&app.session, &app.state).await.unwrap();
    let row = app.session.store.get(captured).await.unwrap();
    let waits = Arc::new(());
    let sender = super::super::Sender {
        state: Arc::clone(&app.state),
        session: Arc::clone(&app.session),
        agent: None,
        caller: Arc::downgrade(&waits),
        note: PARAMS_NOTE,
        going: super::super::Going::begin(&app.state, &HeaderMap::new()).unwrap(),
    };
    let (place, most) = (&plan.place, plan.sends().min(end));
    let mut asker = Asker::new(sender, &None, place, &plan.request, false, most);
    asker.captured = plan.captured.clone();
    asker.stands_in = Some(Box::new(move |asks, at| {
        let mut headers = HeaderMap::new();
        for header in &asks.request.headers {
            let name = axum::http::HeaderName::from_bytes(header.name.as_bytes()).unwrap();
            headers.insert(name, header.value.parse().unwrap());
        }
        let uri = &asks.request.path.parse().unwrap();
        let headers = &headers;
        let reply = page(Asked { uri, headers, at }).into();
        let mut record = row.clone();
        record.path = asks.request.path.clone();
        record.request.headers = asks.request.headers.clone();
        let body = reply.body.as_bytes();
        let answer = MessageRecord::from_headers_and_body(&reply.headers, body, usize::MAX);
        (record.status, record.response) = (Some(reply.status), Some(answer));
        record
    }));
    Run::go(asker, plan).await.unwrap()
}

/// What so many runs over a page that changes by itself say and find, each with
/// other chances, and how many requests one takes.
async fn over_the_seeds(
    moving: Moving,
    does: bool,
    seeds: u64,
) -> (Vec<(String, Vec<String>)>, usize) {
    let app = serve(|_| page(SHOES)).await;
    let id = app.walk("/search?q=shoe", &[]).await;
    let (mut told, mut sent) = (Vec::new(), 0);
    for seed in 0..seeds {
        let page = move |asked: Asked| {
            let mut any = StdRng::seed_from_u64(seed * 10_000 + asked.at as u64);
            let moving = moving(&mut any, asked.at + seed as usize);
            moving_page(&asked, does, &moving)
        };
        // Few names are the hardest: less is known of the page by then.
        let part = match does || seed % 2 == 0 {
            true => Part::Query,
            false => Part::Headers,
        };
        let ran = run_without_a_server(&app, id, part, page).await;
        sent += ran.sent;
        let found = ran.values.into_iter().filter(|it| it.came != Came::Unclear);
        let mut found: Vec<_> = found.map(|it| it.says).collect();
        found.sort();
        told.push((ran.says, found));
    }
    (told, sent / seeds as usize)
}

#[tokio::test]
async fn a_page_that_changes_by_itself_shows_no_name() {
    let mut wrong = Vec::new();
    for (what, moving) in MOVING {
        let (runs, sent) = over_the_seeds(moving, false, 20).await;
        let found = runs.iter().filter(|it| !it.1.is_empty()).count();
        eprintln!("{what}: {found} false, {sent} requests");
        for (told, found) in runs.iter().filter(|it| !it.1.is_empty()) {
            wrong.push(format!("{what}: {told} {found:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// Such a name is there each time that it goes out, and no made-up one is the same.
#[tokio::test]
async fn a_page_can_show_the_names_without_their_values() {
    let app = serve(|_| page(SHOES)).await;
    let id = app.walk("/search?q=shoe", &[]).await;
    for (length, moves) in (0..100).flat_map(|it| [(it, false), (it, true)]) {
        let shown = move |asked: Asked| {
            let mut any = StdRng::seed_from_u64(length * 10_000 + asked.at as u64);
            let query = asked.uri.query().unwrap_or_default();
            let names = query.split('&').map(|it| it.split('=').next().unwrap());
            let shown = match length {
                0..=9 => names.collect::<Vec<_>>().join(", "),
                // Only where there are few of them.
                10..=19 if asked.names() < 5 => names.last().unwrap().replace('_', " "),
                10..=19 => String::new(),
                // An address that is cut, which can be in the middle of the name.
                _ => query.chars().take(length as usize).collect(),
            };
            let moving = format!("{}<i>{shown}…</i>", version(moves && any.gen()));
            moving_page(&asked, false, &moving)
        };
        let ran = run_without_a_server(&app, id, Part::Query, shown).await;
        let found = ran.values.iter().filter(|it| it.came != Came::Unclear);
        let found: Vec<_> = found.map(|it| &it.name).collect();
        assert!(found.is_empty(), "{length} {moves}: {} {found:?}", ran.says);
    }
}

#[tokio::test]
async fn a_name_is_found_in_a_page_that_changes_by_itself() {
    let mut all = DO.map(|name| format!("{name} changes the answer"));
    all.sort();
    let mut missed = Vec::new();
    for (what, moving) in MOVING {
        let (runs, sent) = over_the_seeds(moving, true, 5).await;
        let count = runs.iter().filter(|it| it.1 != all).count();
        eprintln!("{what}: {count} runs missed one, {sent} requests");
        for (told, found) in runs.iter().filter(|it| it.1 != all) {
            missed.push(format!("{what}: {told} {found:?}"));
        }
    }
    assert!(missed.is_empty(), "{missed:#?}");
}

// A name that makes the page longer than what Sniper keeps of one did nothing, it
// said, and neither did the others that went out with it.
#[tokio::test]
async fn names_whose_answer_cannot_be_compared_are_counted() {
    let app = serve(|it| {
        let last = super::listed(Part::Query).last().unwrap();
        let more = it
            .has(last)
            .map_or(String::new(), |_| "Shoe ".repeat(2_000));
        page(&format!("{}{more}", shoes(&it)))
    })
    .await;
    let (told, found, _) = says(&app, "/search?q=shoe", json!({})).await;
    assert_eq!(found, ["include_deleted changes the answer"], "{told}");
    // It has `q`.
    let names = super::listed(Part::Query).filter(|it| *it != "q");
    let names: Vec<_> = names.map(String::from).collect();
    let last = groups(&names, LONGEST_ADDRESS - "/search?q=shoe".len());
    let expected = format!(
        "1 name found. {} names without an answer: its answers cannot be compared.",
        last.last().unwrap().len()
    );
    assert_eq!(told, expected);
}

// Many a server takes no address of 6,000 bytes, nor 40 headers more.
#[tokio::test]
async fn a_server_that_takes_less_gets_less() {
    for limit in [2_000, 700] {
        let router = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
            let bytes: usize = headers
                .iter()
                .map(|(a, b)| a.as_str().len() + b.len())
                .sum();
            let (uri, headers) = (&uri, &headers);
            let asked = Asked {
                uri,
                headers,
                at: 0,
            };
            let answer = match () {
                () if uri.to_string().len() > limit => status(414, "Too long"),
                () if bytes > limit => status(431, "Too many"),
                () => page(&format!("{}{:?}", shoes(&asked), asked.has("x-debug"))),
            };
            async move { answer }
        });
        let app = App::with(router).await;
        for (part, expected) in [
            ("query", "include_deleted changes the answer"),
            ("headers", "X-Debug comes back in the page"),
        ] {
            let (told, found, sent) = says(&app, "/search?q=shoe", json!({ "in": part })).await;
            eprintln!("{limit} {part}: {sent} requests: {told}");
            assert_eq!(found, [expected], "{told}");
        }
        assert!(sent(&app).await.iter().any(|it| it.status == Some(414)));
    }
}

// Some give no answer to a long address, but close the connection. After three
// of them the server was said to give no answer any more.
#[tokio::test]
async fn a_server_that_gives_no_answer_to_a_long_address_gets_a_shorter_one() {
    let app = serve(|it| {
        assert!(it.uri.to_string().len() < 500, "too long");
        page(&shoes(&it))
    })
    .await;
    let (told, found, _) = says(&app, "/me", json!({})).await;
    assert_eq!(found, ["include_deleted changes the answer"], "{told}");
}

// A cache keeps what one name did in the page for whoever asks for the address,
// where it leaves that name out of what it goes by.
#[tokio::test]
async fn each_guess_goes_to_an_address_that_nobody_else_asks_for() {
    let app = serve(|it| {
        let source = it.has("utm_source").or_else(|| it.has("x-forwarded-host"));
        page(&format!(
            "<script src=//{}/a.js></script>",
            source.unwrap_or("a".into())
        ))
    })
    .await;
    for (part, expected, title) in [
        (
            "query",
            "utm_source comes back in the page",
            "Parameters that nothing shows",
        ),
        (
            "headers",
            "X-Forwarded-Host comes back in the page",
            "Headers that nothing shows",
        ),
    ] {
        let (told, found, count) = says(&app, "/me", json!({ "in": part })).await;
        eprintln!("{part}: {count} requests: {told}");
        assert_eq!(found, [expected]);
        assert!(listed(&app).await.iter().any(|it| it.title == title));
    }
    assert_eq!(listed(&app).await.len(), 2);
    let mut others = HashSet::new();
    for record in sent(&app).await {
        let guesses = VALUES.is_match(&format!("{} {:?}", record.path, record.request.headers));
        assert_eq!(guesses, record.path != "/me", "{}", record.path);
        if guesses {
            let first = record.path.split(['?', '&']).nth(1).unwrap();
            assert!(VALUES.is_match(first), "{first}");
            others.insert(first.to_string());
        }
    }
    let guesses = sent(&app).await;
    let guesses = guesses.iter().filter(|it| it.path != "/me").count();
    assert_eq!(others.len(), guesses);
}

/// A page that has the value of a header in it, behind a cache.
struct Cached {
    what: &'static str,
    header: &'static str,
    /// By what the cache tells one request from another. None is not kept.
    key: fn(&Asked) -> Option<String>,
    /// The headers by which an answer says that it is a new one, and that it was kept.
    says: [(&'static str, &'static str); 2],
    /// How often an address is asked for before it is kept.
    after: usize,
    /// How many of them there are, each with what it keeps, that answer in turn.
    caches: usize,
    /// The captured request, which has a session or none.
    has_a_session: bool,
    /// The header without which the page is not there.
    needs: Option<&'static str>,
    told: &'static str,
    /// What is said of the header, without the numbers of the rows.
    found: &'static [&'static str],
}

// The header alone was told, and both hunters had to find out by hand that the edge kept
// the page for everybody.
#[tokio::test]
async fn a_header_in_a_page_that_a_cache_gives_to_others_is_told() {
    const BACK: &str = "X-Forwarded-Prefix comes back in the page";
    const KEPT: &str =
        "X-Forwarded-Prefix comes back in the page, and the cache gives that page to others";
    const IGNORES: &str = "a cache gives one answer whatever names the address has.";
    fn address(it: &Asked) -> Option<String> {
        Some(it.uri.to_string())
    }
    fn path(it: &Asked) -> Option<String> {
        Some(it.uri.path().to_string())
    }
    fn device(it: &Asked) -> Option<String> {
        Some(format!("{} {:?}", it.uri, it.headers.get("x-device-id")))
    }
    let x_cache = [("x-cache", "MISS"), ("x-cache", "HIT")];
    let of = |what, key, told, found| Cached {
        what,
        header: "x-forwarded-prefix",
        key,
        says: x_cache,
        after: 1,
        caches: 1,
        has_a_session: true,
        needs: None,
        told,
        found,
    };
    let cases = [
        of("by the address", address, "1 name found.", &[KEPT]),
        Cached {
            says: [("age", "0"), ("age", "1")],
            ..of("by its age alone", address, "1 name found.", &[KEPT])
        },
        Cached {
            header: "x-forwarded-host",
            ..of(
                "in a header of the answer",
                address,
                "1 name found.",
                &["X-Forwarded-Host comes back in location, and the cache gives that page to others"],
            )
        },
        of(
            "by the address and this header",
            |it| Some(format!("{} {:?}", it.uri, it.headers.get("x-forwarded-prefix"))),
            "1 name found.",
            &[BACK],
        ),
        // Whoever has a session gets a page of their own, and all others get one.
        of(
            "by the address and who asks",
            |it| Some(format!("{} {:?}", it.uri, it.headers.get("cookie"))),
            "1 name found.",
            &[KEPT],
        ),
        of(
            "by the address and a session",
            |it| Some(format!("{} {:?}", it.uri, it.headers.get("cookie")?)),
            "1 name found.",
            &[BACK],
        ),
        // Most keep nothing of whoever has a session.
        of(
            "by the address, without a session alone",
            |it| address(it).filter(|_| !it.headers.contains_key("cookie")),
            "1 name found.",
            &[KEPT],
        ),
        of(
            "it does not look at the query, without a session alone",
            |it| path(it).filter(|_| !it.headers.contains_key("cookie")),
            IGNORES,
            &[BACK],
        ),
        Cached {
            needs: Some("cookie"),
            ..of("a page for a session", address, "1 name found.", &[KEPT])
        },
        of("nothing is kept", |_| None, "1 name found.", &[BACK]),
        of("it does not look at the query", path, IGNORES, &[]),
        // Some keep what was asked for a few times, or so often that a guess is the first.
        Cached {
            after: 4,
            ..of("nor does this one, which begins late", path, IGNORES, &[])
        },
        Cached {
            after: 23,
            ..of("nor this one, which begins at the end", path, IGNORES, &[BACK])
        },
        // The value then stood in the page of each visitor for as long as it was kept.
        Cached {
            after: 3,
            ..of(
                "it does not look at the query, begins late and keeps nothing of a session",
                |it| path(it).filter(|_| !it.headers.contains_key("cookie")),
                IGNORES,
                &[BACK],
            )
        },
        Cached {
            caches: 3,
            ..of(
                "three in turn that do not look at the query, without a session alone",
                |it| path(it).filter(|_| !it.headers.contains_key("cookie")),
                IGNORES,
                &[BACK],
            )
        },
        Cached {
            caches: 5,
            has_a_session: false,
            ..of("five in turn that do not look at the query", path, IGNORES, &[])
        },
        Cached {
            caches: 3,
            ..of("three in turn, by the address", address, "1 name found.", &[BACK])
        },
        // Whoever comes for the first time has no device yet.
        of("by the address and the device", device, "1 name found.", &[KEPT]),
        // Others have another device, and get a page of their own.
        Cached {
            needs: Some("x-device-id"),
            ..of("a page for a device", device, "1 name found.", &[BACK])
        },
        // Nothing says that there is a cache.
        Cached {
            says: [("server", "nginx"), ("server", "nginx")],
            ..of("it says nothing", address, "1 name found.", &[BACK])
        },
    ];
    let app = serve(|_| page(SHOES)).await;
    let own = [
        ("x-device-id", "3f1c9a70-5c1e-4b0c-9a51-0a4f7a1f2b11"),
        ("cache-control", "no-cache"),
        ("cookie", ADA),
    ];
    let signed_in = app.walk("/welcome", &own).await;
    let signed_out = app.walk("/welcome", &own[1..2]).await;
    for case in cases {
        let Cached {
            what,
            header,
            key,
            says,
            after,
            caches,
            has_a_session,
            needs,
            ..
        } = case;
        let id = if has_a_session { signed_in } else { signed_out };
        let it_keeps_nothing = what == "nothing is kept";
        let kept = Arc::new(std::sync::Mutex::new(HashMap::<
            (usize, String),
            (usize, String),
        >::new()));
        let store = Arc::clone(&kept);
        let went = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&went);
        let page = move |asked: Asked| {
            let mut headers: Vec<_> = asked.headers.keys().map(|it| it.to_string()).collect();
            headers.sort();
            log.lock().unwrap().push((asked.uri.to_string(), headers));
            let is_out = needs.is_some_and(|it| !asked.headers.contains_key(it));
            let value = asked.has(header).filter(|_| !is_out).unwrap_or_default();
            let mut kept = store.lock().unwrap();
            // It asks the app where the client says so.
            let is_fresh = asked.headers.contains_key("cache-control");
            let its = key(&asked).filter(|_| !is_fresh);
            let its = its.map(|it| {
                let its = kept.entry((asked.at % caches, it));
                its.or_insert((0, value.clone()))
            });
            let (is_kept, value) = match its {
                Some((times, was)) => {
                    *times += 1;
                    if *times <= after {
                        *was = value;
                    }
                    (*times > after, was.clone())
                }
                None => (false, value),
            };
            let mut reply = Reply::from(match header {
                "x-forwarded-host" => SHOES.to_string(),
                _ => format!("{SHOES}<script src=\"{value}/a.js\"></script>"),
            });
            let (name, says) = says[usize::from(is_kept)];
            reply.headers.insert(name, says.parse().unwrap());
            if header == "x-forwarded-host" {
                let to = format!("//{value}/shoes");
                reply.headers.insert("location", to.parse().unwrap());
            }
            reply
        };
        let ran = run_without_a_server(&app, id, Part::Headers, page).await;
        eprintln!("{what}: {} requests: {}", ran.sent, ran.says);
        let found: Vec<_> = ran.values.iter().map(|it| &*it.says).collect();
        assert!(
            ran.says.contains(case.told),
            "{what}: {} {found:?}",
            ran.says
        );
        let plain = |it: &&str| it.split(" (#").next().unwrap().to_string();
        let plain: Vec<_> = found.iter().map(plain).collect();
        assert_eq!(plain, case.found, "{what}: {}", ran.says);
        // Nobody else asks for an address that a header went to, so no page that is kept
        // for others has a guess.
        let went = went.lock().unwrap();
        for (address, headers) in went.iter() {
            let is_a_guess = headers.iter().any(|it| it == header);
            assert!(!is_a_guess || VALUES.is_match(address), "{what}: {address}");
        }
        // Nothing shows a cache that begins later than anybody asks.
        for ((_, address), (_, value)) in kept.lock().unwrap().iter() {
            let is_a_guess = VALUES.is_match(value) && after < UNTIL_IT_IS_KEPT;
            assert!(!is_a_guess || VALUES.is_match(address), "{what}: {address}");
        }
        let last = &went[went.len() - 2..];
        let has_it = last[0].1.iter().any(|it| it == header);
        let is_asked = has_it && last[0].0 == last[1].0;
        // Where nothing is ever kept, nothing shows that it is safe.
        let shows = says[0].0 != "server" && case.told == "1 name found." && !it_keeps_nothing;
        assert_eq!(is_asked, shows, "{what}: {last:?}");
        if is_asked {
            assert!(last[0].1.iter().any(|it| it == header), "{last:?}");
            // Without the header, those beside it and what signs in.
            assert!(last[1].1.is_empty(), "{last:?}");
        }
    }
}

// It is written once, beside the names, with the two rows that show it.
#[tokio::test]
async fn a_page_that_a_cache_gives_to_others_is_a_finding_of_its_own() {
    let kept = Arc::new(std::sync::Mutex::new(HashMap::<String, String>::new()));
    let router = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
        let value = headers.get("x-forwarded-prefix").cloned();
        let mut kept = kept.lock().unwrap();
        let (says, body) = match kept.get(&uri.to_string()) {
            Some(body) => ("HIT", body.clone()),
            None => {
                let body = format!("{SHOES}<script src=\"{value:?}/a.js\"></script>");
                kept.insert(uri.to_string(), body.clone());
                ("MISS", body)
            }
        };
        async move { ([("x-cache", says)], Html(body)) }
    });
    let app = App::with(router).await;
    let (told, found, _) = says(&app, "/welcome", json!({ "in": "headers" })).await;
    assert_eq!((&*told, found.len()), ("1 name found.", 1));
    let mut rows = sent(&app).await;
    rows.sort_by_key(|it| it.sequence);
    let [.., with, without] = &*rows else {
        panic!("{rows:?}")
    };
    assert_eq!(with.path, without.path);
    let says = format!(
        "X-Forwarded-Prefix comes back in the page, and the cache gives that page to others \
         (#{} with it, then #{} without it)",
        with.sequence, without.sequence
    );
    assert_eq!(found, [says.clone()]);
    let mut listed = listed(&app).await;
    listed.sort_by(|a, b| a.title.cmp(&b.title));
    let titles: Vec<_> = listed.iter().map(|it| (&*it.title, &it.severity)).collect();
    assert_eq!(
        titles,
        [
            (
                "A cache gives what a header says to others",
                &Severity::Medium
            ),
            ("Headers that nothing shows", &Severity::Info),
        ]
    );
    let sent = with.request.header_value("X-Forwarded-Prefix").unwrap();
    assert_eq!(listed[0].evidence, format!("X-Forwarded-Prefix: {sent}"));
    assert_eq!(
        (listed[0].record_id, &*listed[0].path),
        (with.id, "/welcome")
    );
    for it in &listed {
        assert!(it.detail.contains(&says), "{}", it.detail);
    }
}

// "the request as it is answers 400 now", it said, where only one with a new name did.
#[tokio::test]
async fn a_server_that_refuses_each_unknown_name_still_answers_the_captured_request() {
    let app = serve(|it| match it.names() {
        1 => page(SHOES),
        _ => status(400, "Unknown parameter"),
    })
    .await;
    let id = app.walk("/search?q=shoe", &[]).await;
    let mut record = app.session.store.get(id).await.unwrap();
    let answer = MessageRecord::from_headers_and_body(&HeaderMap::new(), b"shoes", usize::MAX);
    (record.id, record.status, record.response) = (Uuid::new_v4(), Some(200), Some(answer));
    let id = record.id;
    app.session.store.insert(record).await;
    let ran = run(&app, id, json!({})).await.unwrap();
    let says = "Stopped: each unknown name is answered with 400.";
    assert_eq!(ran["says"], says);
}

// The app takes a field of its answer in `expand` too, and says so to nobody.
#[tokio::test]
async fn a_list_that_takes_a_field_of_its_answer_is_told_without_its_values() {
    let router = axum::Router::new().fallback(|uri: Uri| async move {
        let query = uri.query().unwrap_or_default().replace("%2C", ",");
        let pairs = url::form_urlencoded::parse(query.as_bytes()).into_owned();
        let expand: String = pairs.filter(|it| it.0 == "expand").map(|it| it.1).collect();
        let known = ["tags", "uploader", "owner", "size"];
        if !expand.split(',').all(|it| known.contains(&it)) {
            return (
                StatusCode::BAD_REQUEST,
                axum::Json(json!({ "error": "expand" })),
            );
        }
        let mut file = json!({ "id": 7, "name": "a.txt", "size": 4, "owner": 41, "mime": "x/y" });
        if expand.contains("tags") {
            file["tags"] = json!(["red"]);
        }
        if expand.contains("owner") {
            let hash = "scrypt$16384$cm9sbHk";
            file["owner"] = json!({ "id": 41, "email": "ada@example.com", "password_hash": hash });
        }
        (
            StatusCode::OK,
            axum::Json(json!({ "data": [file], "next": null })),
        )
    });
    let app = App::with(router).await;
    // `size` is known to be taken.
    app.walk("/files?expand=tags,size", &[]).await;
    // Another endpoint says nothing of this one.
    app.walk("/people?expand=tags,owner", &[]).await;

    let id = app.walk("/files?expand=tags,uploader", &[]).await;
    let mut record = app.session.store.get(id).await.unwrap();
    let captured = json!({ "next": null, "data": [
        { "id": 7, "name": "a.txt", "size": 4, "owner": 41, "mime": "x/y", "tags": ["red"] },
    ]});
    let captured = captured.to_string();
    let answer =
        MessageRecord::from_headers_and_body(&HeaderMap::new(), captured.as_bytes(), usize::MAX);
    (record.id, record.response) = (Uuid::new_v4(), Some(answer));
    let id = record.id;
    app.session.store.insert(record).await;
    let plan = run(&app, id, json!({ "preview": true })).await.unwrap();
    let tries = "expand: also with 6 fields of the answer";
    assert_eq!(plan["tries"], json!([tries]));
    let ran = run(&app, id, json!({})).await.unwrap();
    assert_eq!(ran["says"], "1 name found.");
    let says = "expand also takes owner: password_hash, email and 1 more field";
    let value = &ran["values"][0];
    assert_eq!(
        (&value["name"], &value["says"]),
        (&json!("expand=owner"), &json!(says))
    );
    assert!(
        ran["sent"].as_u64() <= plan["planned"].as_u64(),
        "{plan} {ran}"
    );
    // Somebody who asks for one of these addresses would get the account's data out of a cache.
    let rows = sent(&app).await.into_iter();
    let more: Vec<_> = rows.filter(|it| it.path.contains("uploader,")).collect();
    let addresses: HashSet<_> = more.iter().map(|it| &it.path).collect();
    assert_eq!(addresses.len(), more.len(), "{addresses:?}");
    for it in &more {
        assert!(VALUES.is_match(&it.path), "{}", it.path);
    }
    let alone = more.iter().filter(|it| it.path.contains("uploader,owner&"));
    let row = alone.min_by_key(|it| it.sequence).unwrap();
    let [found] = &*listed(&app).await else {
        panic!("one finding")
    };
    assert_eq!(
        (found.record_id, &found.severity),
        (row.id, &Severity::Info)
    );
    let told = format!(
        "GET /files takes parameters that no request to it had:\n{says} (#{})",
        row.sequence
    );
    assert_eq!((&*found.detail, &*found.evidence), (&*told, "expand=owner"));
    let all = format!("{ran} {found:?}");
    assert!(!all.contains("scrypt") && !all.contains("ada@"), "{all}");
}

#[tokio::test]
async fn the_names_of_the_session_go_first() {
    let app = serve(|it| page(&shoes(&it))).await;
    app.walk("/orders?team=1&page=2&sid=3&delete=1", &[]).await;
    app.walk("/orders?team=1", &[]).await;
    // This one is known to take it.
    app.walk("/items/7?wide=1", &[]).await;
    let id = app.walk("/api/me", &[]).await;
    let mut record = app.session.store.get(id).await.unwrap();
    record.id = Uuid::new_v4();
    let answer = record.response.as_mut().unwrap();
    answer.content_type = Some("application/json".to_string());
    answer.body_preview =
        json!([{ "is_owner": true, "links": { "self": 1, "ada@example.com": 2 } }]).to_string();
    answer.body_size = answer.body_preview.len();
    app.session.store.insert(record.clone()).await;
    // Another site, and what a check asked for.
    (record.id, record.host) = (Uuid::new_v4(), "other.example.com".to_string());
    record.path = "/a?theirs=1".to_string();
    app.session.store.insert(record.clone()).await;
    (record.id, record.host) = (Uuid::new_v4(), app.shop.to_string());
    record.path = "/a?guessed=1".to_string();
    record.notes = vec![PARAMS_NOTE.to_string()];
    app.session.store.insert(record).await;

    let id = app.walk("/items/8?q=1", &[]).await;
    let asked: GuessParameters = serde_json::from_value(json!({
        "session_id": app.session.id(), "request": id.to_string(),
    }))
    .unwrap();
    let plan = asked.plan(&app.session, &app.state).await.unwrap();
    assert_eq!(
        plan.names[..5],
        ["team", "page", "is_owner", "links", "self"]
    );
    assert_eq!(plan.of_the_session, 5);
    let has = |name: &str| plan.names.iter().filter(|it| *it == name).count();
    assert_eq!((has("page"), has("wide"), has("q")), (1, 0, 0));
    let counts = run(&app, id, json!({ "preview": true })).await.unwrap();
    assert_eq!(
        (&counts["of_the_session"], &counts["in"]),
        (&json!(5), &json!("query"))
    );
    // The one that was there.
    assert_eq!(sent(&app).await.len(), 1);
}

#[tokio::test]
async fn a_second_run_takes_the_place_of_the_first() {
    static TAKES: AtomicUsize = AtomicUsize::new(0);
    static STOPS: AtomicUsize = AtomicUsize::new(usize::MAX);
    let app = serve(|it| {
        if it.at > STOPS.load(Ordering::SeqCst) {
            return status(429, "Slow down");
        }
        let lang = it.has("lang").filter(|_| TAKES.load(Ordering::SeqCst) > 0);
        page(&format!("{}{lang:?}", shoes(&it)))
    })
    .await;
    let id = app.walk("/search?q=shoe", &[]).await;
    let one = run(&app, id, json!({})).await.unwrap();
    let first = listed(&app).await.remove(0);
    assert_eq!(one["finding"], json!(first.id));
    assert_eq!(first.evidence, "include_deleted");

    TAKES.store(1, Ordering::SeqCst);
    let two = run(&app, id, json!({})).await.unwrap();
    let found = listed(&app).await;
    assert_eq!((found.len(), &two["finding"]), (1, &json!(first.id)));
    assert_eq!(found[0].evidence, "lang\ninclude_deleted");
    assert_ne!(found[0].record_id, first.record_id);

    // One that was stopped has not seen what the last one saw.
    let went = sent(&app).await.len();
    STOPS.store(went + 14, Ordering::SeqCst);
    let three = run(&app, id, json!({})).await.unwrap();
    assert!(three["says"]
        .as_str()
        .unwrap()
        .starts_with("Stopped after "));
    assert!(!three["values"].as_array().unwrap().is_empty(), "{three}");
    assert!(three["finding"].is_null(), "{three}");
    assert_eq!(listed(&app).await[0].evidence, "lang\ninclude_deleted");
}

#[tokio::test]
async fn a_stop_lists_the_names_that_were_sure_by_then() {
    for (at, says) in [
        (2, "Stopped after 2 requests."),
        (30, "Stopped after 30 requests. 1 name found."),
    ] {
        let its = Stops::at(at, |_, uri, at| {
            page(&shoes(&Asked {
                uri,
                headers: &HeaderMap::new(),
                at,
            }))
        })
        .await;
        let id = its.app.walk("/search?q=shoe", &[]).await;
        let answer = run_as(&its.app, &its.headers, id, json!({}));
        let answer = answer.await.unwrap();
        assert_eq!(answer["says"], says, "{answer}");
        let found = listed(&its.app).await;
        assert_eq!(found.len(), usize::from(at > 2), "{found:?}");
        assert!(found.iter().all(|it| it.evidence == "include_deleted"));
        its.went().await;
    }
}

#[tokio::test]
async fn only_a_get_or_head_in_scope_goes_out() {
    let app = serve(|it| page(&shoes(&it))).await;
    let id = app.walk("/search?q=shoe", &[]).await;
    let mut record = app.session.store.get(id).await.unwrap();
    (record.id, record.method) = (Uuid::new_v4(), "PATCH".to_string());
    let write = record.id;
    app.session.store.insert(record).await;
    let why = "400 Only a GET or HEAD is guessed at: a PATCH can change data each time.";
    for more in [json!({ "preview": true }), json!({})] {
        assert_eq!(run(&app, write, more).await.unwrap_err(), why);
    }
    let scope = RuntimeSettingsUpdate {
        scope_patterns: Some(vec!["other.example.com".to_string()]),
        ..Default::default()
    };
    app.session.runtime.update(scope).await.unwrap();
    let why = run(&app, id, json!({})).await.unwrap_err();
    assert_eq!(why, format!("400 {} is outside Scope.", app.shop));
    assert!(sent(&app).await.is_empty());
}

// Who is refused before a name is read learns nothing of it.
#[tokio::test]
async fn a_server_that_refuses_each_request_says_nothing_of_a_name() {
    let cases: [(Page, u16); 2] = [
        (|_| status(401, "Who is it?"), 401),
        (|_| status(404, "Not here"), 404),
    ];
    for (page, refused) in cases {
        let app = serve(page).await;
        let id = app.walk("/search?q=shoe", &[]).await;
        let mut record = app.session.store.get(id).await.unwrap();
        (record.id, record.status) = (Uuid::new_v4(), Some(refused));
        let id = record.id;
        app.session.store.insert(record).await;
        let answer = run(&app, id, json!({})).await.unwrap();
        let says = format!("Each request got {refused}, so nothing can be said.");
        assert_eq!(answer["says"], says);
    }
}

// Hundreds of requests with a wrong one lock an account.
#[tokio::test]
async fn a_password_that_is_refused_does_not_go_out_with_each_name() {
    let app = serve(|_| status(401, "Who is it?")).await;
    let graphql = "/graphql?query=query(%24p%3AID)%7Bbox(pin%3A%24p)%7Bid%7D%7D\
                   &variables=%7B%22p%22%3A%224711%22%7D";
    for (name, path, headers) in [
        (
            "authorization",
            "/search?q=shoe",
            &[("authorization", "Basic Ym9iOndyb25n")][..],
        ),
        ("x-pin", "/search?q=shoe", &[("x-pin", "4711")]),
        ("variables.p", graphql, &[]),
    ] {
        let id = app.walk(path, headers).await;
        let mut record = app.session.store.get(id).await.unwrap();
        (record.id, record.status) = (Uuid::new_v4(), Some(401));
        let refused = record.id;
        app.session.store.insert(record.clone()).await;
        let shoes = MessageRecord::from_headers_and_body(&HeaderMap::new(), b"Shoes", 5);
        (record.id, record.status, record.response) = (Uuid::new_v4(), Some(200), Some(shoes));
        let id = record.id;
        app.session.store.insert(record).await;
        for more in [
            json!({ "preview": true }),
            json!({ "can_lock": true }),
            json!({ "can_lock": true, "in": "headers" }),
        ] {
            let why = run(&app, refused, more).await.unwrap_err();
            assert!(why.contains("can lock an account"), "{why}");
        }
        let before = sent(&app).await.len();
        // It was right when it was captured, and the person says whether it goes out.
        let plan = run(&app, id, json!({ "preview": true })).await.unwrap();
        let says = format!(
            "This request has a password ({name}). It goes out up to {} times: if the password \
             is wrong by now, the account can lock.",
            plan["planned"]
        );
        assert_eq!(
            (&plan["tries"][0], &plan["can_lock"]),
            (&json!(says), &json!(true))
        );
        let why = run(&app, id, json!({})).await.unwrap_err();
        assert_eq!(
            why,
            format!("400 {says} Confirm that it goes out again and again.")
        );
        assert_eq!(sent(&app).await.len(), before);
        let answer = run(&app, id, json!({ "can_lock": true })).await.unwrap();
        assert_eq!(sent(&app).await.len(), before + 1, "{answer}");
        let says = answer["says"].as_str().unwrap();
        assert!(says.starts_with("Stopped"), "{answer}");
    }
    // A count in the same status ends it too.
    let app = serve(|_| status(200, "Wrong PIN, 2 left")).await;
    let id = app.walk("/search?q=shoe", &[("x-pin", "4711")]).await;
    let mut record = app.session.store.get(id).await.unwrap();
    let wrong = MessageRecord::from_headers_and_body(&HeaderMap::new(), b"Wrong PIN, 3 left", 17);
    (record.id, record.response) = (Uuid::new_v4(), Some(wrong));
    let id = record.id;
    app.session.store.insert(record).await;
    let says = run(&app, id, json!({ "can_lock": true })).await.unwrap()["says"].clone();
    let why = "Stopped: the request as it is gets another answer now.";
    assert_eq!((says, sent(&app).await.len()), (json!(why), 1));
}
