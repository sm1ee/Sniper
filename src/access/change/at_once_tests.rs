use std::{collections::HashMap, sync::Mutex};

use axum::{
    body::Bytes,
    http::{Method, Uri},
};
use serde_json::json;

use super::{
    super::super::tests::{token, App, Stops, ADA, BOB},
    *,
};

/// A bank of ada in which each path is right or wrong in its own way with what
/// comes at the same moment.
#[derive(Default)]
struct Bank {
    /// How often each path was looked at.
    looked: HashMap<String, i64>,
    queued: u64,
    /// How often each path was written.
    written: HashMap<String, i64>,
}

async fn bank(
    State(bank): State<Arc<Mutex<Bank>>>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
    // With a part of it unread, the server closes the connection behind its answer, and
    // Windows drops an answer that the client has not read by then.
    _body: Bytes,
) -> Response {
    let path = uri.path().trim_end_matches("/do").to_string();
    let given = |body: Value| Json(body).into_response();
    let is_ada = headers.get("cookie").is_some_and(|it| it == ADA);
    let write = {
        let bank = Arc::clone(&bank);
        let path = path.clone();
        move || {
            let mut bank = bank.lock().unwrap();
            let times = bank.written.entry(path.clone()).or_default();
            *times += 1;
            *times
        }
    };
    if method != Method::GET {
        return match &*path {
            "/queue" => {
                // The worker is slow, and says yes to each at once.
                let place = {
                    let mut bank = bank.lock().unwrap();
                    bank.queued += 1;
                    bank.queued
                };
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(place * 100)).await;
                    write()
                });
                StatusCode::ACCEPTED.into_response()
            }
            "/coupon" if write() > 1 => StatusCode::CONFLICT.into_response(),
            "/refuses" => StatusCode::FORBIDDEN.into_response(),
            "/coupon" => given(json!({ "ok": true })),
            _ => {
                write();
                given(json!({ "ok": true }))
            }
        };
    }
    let mut bank = bank.lock().unwrap();
    let views = bank.looked.entry(path.clone()).or_default();
    *views += 1;
    let views = *views;
    let times = bank.written.get(&path).copied().unwrap_or(0);
    // Others buy too, one each time.
    let stock = 500 - views - 20 * times;
    let balance = 100 - 60 * times;
    match &*path {
        _ if !is_ada => StatusCode::UNAUTHORIZED.into_response(),
        "/ended" => StatusCode::UNAUTHORIZED.into_response(),
        "/ends" if times > 0 => StatusCode::UNAUTHORIZED.into_response(),
        "/likes" => given(json!({ "id": 7, "likes": 4 + times.min(1), "views": views })),
        "/coupon" => given(json!({ "total": 300 - 10 * times.min(1), "views": views })),
        "/quiet" => given(json!({ "balance": 100 })),
        "/nothing" | "/refuses" => given(json!({ "balance": 100, "views": views })),
        "/cached" => ([("age", "3")], Json(json!({ "balance": 100 }))).into_response(),
        "/stock" => given(json!({ "id": 7, "stock": stock })),
        "/sells" => given(json!({ "id": 7, "stock": stock, "balance": balance })),
        "/page" => {
            let page = format!("<p>Mug</p>\n<p>Only {stock} left</p>");
            axum::response::Html(page).into_response()
        }
        "/viewed" => given(json!({ "id": 7, "views": views + times })),
        "/orders" => match times {
            0 => given(json!([1, 2, 3])),
            _ => given(json!([3, 1, 2])),
        },
        "/times" => given(json!({
            "id": 7,
            "seen_at": if times == 0 { "2026-01-02T10:00:00Z" } else { "2026-01-02T10:07:31Z" },
        })),
        "/listed" => {
            let sent = (0..times).map(|at| json!({ "id": 40 + at, "amount": 60 }));
            let sent: Vec<_> = sent.collect();
            given(json!({ "about": "Ada", "transfers": sent, "balance": balance }))
        }
        _ => given(json!({ "id": 7, "balance": balance, "views": views })),
    }
}

async fn app() -> (App, Arc<Mutex<Bank>>) {
    let state = Arc::<Mutex<Bank>>::default();
    let router = axum::Router::new()
        .fallback(bank)
        .with_state(Arc::clone(&state));
    (App::with(router).await, state)
}

fn asks(app: &App, method: &str, path: &str, copies: usize) -> Value {
    json!({
        "session_id": app.session.id(),
        "copies": copies,
        "requests": [{ "request": {
            "scheme": "http",
            "host": app.shop.to_string(),
            "method": method,
            "path": path,
            "headers": [
                { "name": "content-type", "value": "application/json" },
                { "name": "cookie", "value": ADA },
            ],
            "body": r#"{"id":7,"amount":60}"#,
            "body_encoding": "utf8",
            "preview_truncated": false,
        } }],
    })
}

async fn run(app: &App, headers: &HeaderMap, asked: Value) -> Result<Value, String> {
    let asked = serde_json::from_value(asked).unwrap();
    let answer = checked(Arc::clone(&app.state), &None, headers, asked).await;
    match answer {
        Ok(answer) => Ok(answer),
        Err(response) => {
            let body = axum::body::to_bytes(response.into_body(), 4096).await;
            Err(String::from_utf8_lossy(&body.unwrap()).into_owned())
        }
    }
}

// Twenty 200s are right for a like and wrong for a coupon, so what the page
// shows is said, and no verdict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_requests_came_to_is_said_by_what_a_page_shows() {
    let (app, bank) = app().await;
    let update = "Update the sign-in of its owner, then open the page again as them.";
    let ended = format!("Not sent: the owner's GET answers 401. {update}");
    let cases = [
        // The transfer looks at the balance and writes it later.
        ("/wallet", 10, "10 of 10 gave 200. balance: 100 → -500.", "changed"),
        ("/likes", 20, "20 of 20 gave 200. likes: 4 → 5.", "changed"),
        ("/coupon", 10, "9 of 10 gave 409, 1 gave 200. total: 300 → 290.", "changed"),
        // By the last answer the queue has done one or two of them.
        ("/queue", 10, "10 of 10 gave 202. balance: 100 → -500.", "changed"),
        // The number of looks changes by itself.
        ("/nothing", 10, "10 of 10 gave 200. views: 2 → 3, by itself +1 each time.", "unchanged"),
        ("/quiet", 10, "10 of 10 gave 200. /quiet shows no change.", "unchanged"),
        // And so does this, but not by that much.
        ("/stock", 10, "10 of 10 gave 200. stock: 498 → 297, by itself -1 each time.", "changed"),
        ("/page", 10, "10 of 10 gave 200. line 2: 498 → 297, by itself -1 each time.", "changed"),
        ("/viewed", 5, "5 of 5 gave 200. views: 2 → 8, by itself +1 each time.", "changed"),
        (
            "/sells",
            5,
            "5 of 5 gave 200. balance: 100 → -200, stock: 498 → 397, by itself -1 each time.",
            "changed",
        ),
        ("/cached", 5, "5 of 5 gave 200. Unclear: The look came from a cache.", "unclear"),
        ("/refuses", 5, "5 of 5 gave 403. views: 2 → 3, by itself +1 each time.", "unchanged"),
        ("/orders", 5, "5 of 5 gave 200. Unclear: A list has another order.", "unclear"),
        (
            "/times",
            5,
            "5 of 5 gave 200. Unclear: Only times or random values differ.",
            "unclear",
        ),
        (
            "/ends",
            5,
            "5 of 5 gave 200. Unclear: The last look failed: the owner's GET answers 401.",
            "unclear",
        ),
        ("/ended", 5, &*ended, "not_sent"),
        // A number before the lines that came, and not all of those.
        (
            "/listed",
            5,
            "5 of 5 gave 200. balance: 100 → -200, transfers[0]: {\"amount\":60,\"id\":40} is new, \
             transfers[1]: {\"amount\":60,\"id\":41} is new and 3 more.",
            "changed",
        ),
    ];
    let all = cases.map(|(path, copies, says, verdict)| {
        let (app, bank) = (&app, &bank);
        async move {
            let look = app.walk(path, &[("cookie", ADA)]).await;
            let mut asked = asks(app, "POST", &format!("{path}/do"), copies);
            asked["look"] = look.to_string().into();
            let answer = run(app, &HeaderMap::new(), asked).await.unwrap();
            assert_eq!(answer["says"], says, "{path}: {answer}");
            assert_eq!(answer["look"]["verdict"], verdict, "{path}");
            let looks = answer["look"]["sent"].as_array().unwrap().len();
            let went = verdict != "not_sent";
            assert_eq!(looks, if went { 3 } else { 1 }, "{path}: {answer}");
            assert_eq!(answer["asked"].as_u64(), went.then_some(copies as u64));
            let written = bank.lock().unwrap().written.get(path).copied();
            assert!(went || written.is_none(), "{path}");
        }
    });
    futures_util::future::join_all(all).await;
    // Neither is a page that somebody opened.
    for (row, _) in app.sent().await {
        let is = |note: &str| row.notes.iter().any(|it| it == note);
        assert!(
            row.method == "GET" && is(AT_ONCE_LOOK_NOTE),
            "{:?}",
            row.notes
        );
    }
    let rows = app.session.store.list(&Default::default()).await;
    let burst = rows.iter().filter(|row| row.path == "/likes/do");
    assert_eq!(burst.count(), 20);
}

#[tokio::test]
async fn it_looks_at_the_own_page_of_who_sends_them() {
    let (app, bank) = app().await;
    let ada = app.walk("/wallet", &[("cookie", ADA)]).await;
    let bobs = app.walk("/wallet", &[("cookie", BOB)]).await;
    let likes = app.walk("/likes", &[("cookie", ADA)]).await;
    app.walk("/app.css", &[("cookie", ADA)]).await;
    let list = |answer: &Value, name: &str| {
        let looks = answer[name].as_array().unwrap().iter();
        let id = |look: &Value| look["request"].as_str().unwrap().parse::<Uuid>().unwrap();
        looks.map(id).collect::<Vec<_>>()
    };
    let preview = async |method: &str, path: &str| {
        let mut asked = asks(&app, method, path, 10);
        asked["preview"] = true.into();
        run(&app, &HeaderMap::new(), asked).await.unwrap()
    };
    // Bob's is newer, and shows nothing of what ada sends.
    let answer = preview("POST", "/wallet/do").await;
    assert_eq!(list(&answer, "looks"), [ada]);
    assert_eq!(list(&answer, "others"), [likes, bobs]);
    assert_eq!(answer["planned"], 13);
    // No address fits, so the person chooses, or nothing is looked at.
    let answer = preview("POST", "/transfers").await;
    assert_eq!(list(&answer, "looks"), Vec::<Uuid>::new());
    assert_eq!(list(&answer, "others"), [likes, ada, bobs]);
    // A GET would be its own look.
    let answer = preview("GET", "/wallet").await;
    assert_eq!(list(&answer, "looks"), Vec::<Uuid>::new());

    // Bob asked for the other page too, and later.
    let bobs = app.walk("/likes", &[("cookie", BOB)]).await;
    let answer = preview("POST", "/transfers").await;
    assert_eq!(list(&answer, "others")[..2], [likes, ada]);
    assert!(list(&answer, "others").contains(&bobs));

    // With a name it is the same: the token of the look is an older one.
    app.save("ada", &token(301)).await;
    let own = app.walk("/cart", &[("cookie", &token(1))]).await;
    let mut asked = asks(&app, "POST", "/cart/coupon", 10);
    asked["requests"][0]["request"]["headers"][1]["value"] = token(601).into();
    asked["preview"] = true.into();
    let answer = run(&app, &HeaderMap::new(), asked).await.unwrap();
    assert_eq!(list(&answer, "looks"), [own], "{answer}");

    let mut asked = asks(&app, "POST", "/wallet/do", 10);
    for (look, why) in [
        (Value::Null, "Name the request to look at."),
        (json!("9999"), "History does not have request 9999."),
    ] {
        asked["look"] = look;
        let told = run(&app, &HeaderMap::new(), asked.clone()).await;
        assert_eq!(told.unwrap_err(), why);
    }
    assert!(app.sent().await.is_empty() && bank.lock().unwrap().written.is_empty());
}

#[tokio::test]
async fn a_stop_says_whether_the_requests_went_out() {
    // The 7th is the last of the five that go at the same moment.
    for (at, looks) in [(1, 1), (2, 2), (7, 2)] {
        let its = Stops::at(at, |method, _, _| match *method {
            Method::GET => Json(json!({ "id": 7, "balance": 100 })).into_response(),
            _ => Json(json!({ "ok": true })).into_response(),
        })
        .await;
        let app = &its.app;
        let look = app.walk("/wallet", &[("cookie", ADA)]).await;
        let mut asked = asks(app, "POST", "/wallet/transfer", 5);
        asked["look"] = look.to_string().into();
        let answer = run(app, &its.headers, asked).await.unwrap();
        // On a slow machine the stop comes before some of the five answers.
        let stopped = answer["stopped"].as_u64().unwrap_or_default();
        let gave = match (5 - stopped, stopped) {
            (gave, 0) => format!("{gave} of 5 gave 200"),
            (0, _) => "5 stopped".to_string(),
            (gave, _) => format!("{gave} of 5 gave 200, {stopped} stopped"),
        };
        let says = match at {
            7 => format!("{gave}. Unclear: Stopped after {} requests.", 7 - stopped),
            _ => "Not sent: it was stopped.".to_string(),
        };
        assert_eq!(answer["says"], says, "{answer}");
        let rows = answer["look"]["sent"].as_array().unwrap();
        assert_eq!(rows.len(), looks, "{answer}");
        assert!(app.state.runs.lock().unwrap().is_empty());
    }
}

#[test]
fn the_answers_are_counted_and_long_values_are_cut() {
    let kind = |status: Option<u16>, count: usize| at_once::AnswerKind {
        status,
        error: None,
        count,
        transaction_ids: Vec::new(),
    };
    let sent = SentAtOnce {
        session_id: Uuid::nil(),
        asked: 20,
        together: 8,
        answered_early: 0,
        over: vec!["HTTP/2"],
        server_takes: Some(8),
        not_sent: Some(12),
        stopped: None,
        answers: vec![kind(Some(200), 5), kind(Some(409), 2), kind(None, 1)],
    };
    let look = Look {
        request: Uuid::nil(),
        number: 1,
        path: "/graphql".to_string(),
        operation: Some("query Wallet".to_string()),
        status: Some(200),
        owner: None,
    };
    let answers = "5 of 20 gave 200, 2 gave 409, 1 got no answer, 12 not sent.";
    let nothing = Judged::new(Outcome::Unchanged, None);
    let told = says(&sent, &nothing, &look);
    assert_eq!(told, format!("{answers} query Wallet shows no change."));
    let change = |at: &str, old: Option<&str>, new: Option<&str>| Seen {
        at: at.to_string(),
        old: old.map(str::to_string),
        new: new.map(str::to_string),
        by_itself: None,
    };
    let long = "a".repeat(100);
    let changed = Judged::changed(vec![
        change("", None, Some(&long)),
        change("status", Some("\"open\""), Some("\"paid\"")),
        change("credit", Some("5"), None),
        change("total", Some("9.5"), Some("-3")),
    ]);
    let told = says(&sent, &changed, &look);
    let cut = format!("{}…", "a".repeat(60));
    let first = "total: 9.5 → -3, status: \"open\" → \"paid\"";
    let expected = format!("{answers} {first}, body: {cut} is new and 1 more.");
    assert_eq!(told, expected);
}
