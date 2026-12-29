use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{body::Bytes, http::Uri};
use serde_json::{json, Map};

use super::super::{
    super::tests::App,
    tests::{escaped, leads, listed, page, post, run, status},
    *,
};

/// What an app does with the fields that it got, for which request in a row.
type Shop = fn(&Value, usize) -> Response;

/// `email[$ne]=a&password=b` as Express and PHP read it.
fn fields(text: &str) -> Value {
    let mut fields = Map::new();
    for pair in text.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let plain = |it: &str| percent_decode(it);
        let (name, value) = (plain(name), json!(plain(value)));
        match name.strip_suffix(']').and_then(|it| it.split_once('[')) {
            Some((name, inner)) => drop(fields.insert(name.into(), json!({ inner: value }))),
            None => drop(fields.insert(name, value)),
        }
    }
    fields.into()
}

async fn serve(shop: Shop) -> App {
    let asked = Arc::new(AtomicUsize::new(0));
    App::with(axum::Router::new().fallback(move |uri: Uri, body: Bytes| {
        let at = asked.fetch_add(1, Ordering::SeqCst);
        let body = String::from_utf8(body.to_vec()).unwrap();
        let text = uri.query().unwrap_or(&body);
        let got = serde_json::from_str(text).unwrap_or_else(|_| fields(text));
        async move { shop(&got, at) }
    }))
    .await
}

/// Whether a field meets what was asked for, as MongoDB says it. It gives an error for
/// an operator that it does not know.
fn meets(asked: &Value, its: &str) -> Result<bool, ()> {
    let Some((operator, value)) = asked.as_object().and_then(|it| it.iter().next()) else {
        return Ok(asked == its);
    };
    match &**operator {
        "$ne" => Ok(value != its),
        "$eq" => Ok(value == its),
        it if it.starts_with('$') => Err(()),
        _ => Ok(false),
    }
}

const EMAILS: [&str; 2] = ["ada@example.com", "bob@example.com"];

/// `db.users.findOne({ email, password })`
fn signs_in(got: &Value) -> Option<&'static str> {
    let is_it = |it: &&&str| meets(&got["email"], it) == Ok(true) && got["password"] == "s3";
    EMAILS.iter().find(is_it).copied()
}

fn token(at: usize) -> String {
    format!("{}-{}", ["ab", "cd", "ef", "gh", "ij"][at % 5], at * 7919)
}

const LOGIN: &str = r#"{"email":"bob@example.com","password":"s3"}"#;
const FORM: &str = "application/x-www-form-urlencoded";

/// What a check of a request says: the words of each value that reacted.
async fn told(app: &App, id: Uuid) -> (String, Vec<String>) {
    let answer = run(app, id, json!({ "can_change": true })).await.unwrap();
    let values = answer["values"].as_array().unwrap().iter();
    let reacts = values.filter(|it| it["came"] == "reacts");
    let says = reacts.map(|it| it["says"].as_str().unwrap().to_string());
    (answer["says"].as_str().unwrap().to_string(), says.collect())
}

#[tokio::test]
async fn an_operator_that_a_database_reads_is_told() {
    let json: (&str, &str, &str) = ("POST", "application/json", LOGIN);
    let cases: [(&str, (&str, &str, &str), &str, Shop, &str, Severity); 6] = [
        (
            "a sign-in that gives a new token each time",
            json,
            "/api/login",
            |got, at| match signs_in(got) {
                Some(who) => Json(json!({ "user": who, "token": token(at) })).into_response(),
                None => status(401, "Wrong email or password"),
            },
            r#"email takes an operator: {"$ne":""} gives 200, a wrong value 401"#,
            Severity::High,
        ),
        (
            "one that has 200 for each",
            json,
            "/api/login",
            |got, at| match signs_in(got) {
                Some(_) => Json(json!({ "ok": true, "token": token(at) })).into_response(),
                None => Json(json!({ "ok": false, "error": "Wrong" })).into_response(),
            },
            r#"email takes an operator: {"$ne":""} gives another answer than a wrong value"#,
            Severity::High,
        ),
        (
            "a form, which leads on",
            ("POST", FORM, "email=bob%40example.com&password=s3"),
            "/login",
            |got, at| match signs_in(got) {
                Some(_) => leads(&format!("/home?s={}", token(at))),
                None => leads("/login?failed=1"),
            },
            "email takes an operator: email[$ne]= gives another answer than a wrong value",
            Severity::High,
        ),
        (
            "an account in a query",
            ("GET", "text/plain", ""),
            "/users?email=bob@example.com&v=2",
            |got, _| match EMAILS
                .iter()
                .find(|it| meets(&got["email"], it) == Ok(true))
            {
                Some(it) => Json(json!({ "email": it })).into_response(),
                None => status(404, "Nobody"),
            },
            "email takes an operator: email[$ne]= gives 200, a wrong value 404",
            Severity::Medium,
        ),
        // The error goes out as an answer without a user.
        (
            "an app that keeps its errors to itself",
            ("GET", "text/plain", ""),
            "/users?email=bob@example.com",
            |got, _| {
                let is_it = |it: &&&str| meets(&got["email"], it) == Ok(true);
                let found: Vec<_> = EMAILS.iter().filter(is_it).collect();
                Json(json!({ "users": found })).into_response()
            },
            "email takes an operator: email[$ne]= gives another answer than a wrong value",
            Severity::Medium,
        ),
        // Who has signed in once is known by nobody, and the captured value was wrong.
        (
            "the captured request had no answer either",
            ("GET", "text/plain", ""),
            "/users?email=carol@example.com",
            |got, _| match EMAILS
                .iter()
                .find(|it| meets(&got["email"], it) == Ok(true))
            {
                Some(it) => Json(json!({ "email": it })).into_response(),
                None => status(404, "Nobody"),
            },
            "email takes an operator: email[$ne]= gives 200, a wrong value 404",
            Severity::Medium,
        ),
    ];
    for (what, (method, kind, body), path, shop, says, severity) in cases {
        let app = serve(shop).await;
        let id = asks(&app, method, path, kind, body).await;
        let (all, reacted) = told(&app, id).await;
        assert_eq!(reacted, [says], "{what}: {all}");
        let found = listed(&app).await;
        let found: Vec<_> = found.iter().map(|it| (&*it.title, &it.severity)).collect();
        assert_eq!(found, [("email takes an operator", &severity)], "{what}");
    }
}

/// Puts a request in History, as a browser would have sent it.
async fn asks(app: &App, method: &str, path: &str, kind: &'static str, body: &str) -> Uuid {
    let id = post(app, method, kind, body).await;
    let mut record = app.session.store.get(id).await.unwrap();
    (record.id, record.path) = (Uuid::new_v4(), path.to_string());
    let id = record.id;
    app.session.store.insert(record).await;
    id
}

#[tokio::test]
async fn no_operator_is_told_in_doubt() {
    fn found(is_there: bool) -> Response {
        match is_there {
            true => Json(json!({ "email": EMAILS[1] })).into_response(),
            false => status(404, "Nobody"),
        }
    }
    /// The operator that was sent, or nothing for a text.
    fn operator(got: &Value) -> Option<&str> {
        let object = got["email"].as_object()?;
        object.keys().next().map(|it| &**it)
    }
    let cases: [(&str, Shop); 14] = [
        ("it makes a text of what it gets", |got, _| {
            found(got["email"] == EMAILS[1])
        }),
        ("it wants a text", |got, _| match got["email"].as_str() {
            Some(it) => found(it == EMAILS[1]),
            None => status(400, "email must be a text"),
        }),
        ("no text is no filter, so it has all", |got, _| {
            match got["email"].as_str() {
                Some(it) => found(it == EMAILS[1]),
                None => Json(json!(EMAILS)).into_response(),
            }
        }),
        // As express-mongo-sanitize does it.
        ("it takes the operators out", |got, _| match operator(got) {
            Some(_) => Json(json!(EMAILS)).into_response(),
            None => found(got["email"] == EMAILS[1]),
        }),
        ("a filter in front", |got, _| match operator(got) {
            Some("$ne" | "$eq" | "$gt") => status(403, "Blocked"),
            _ => found(got["email"] == EMAILS[1]),
        }),
        ("a filter that answers 200", |got, _| match operator(got) {
            Some("$ne" | "$eq" | "$gt") => page("Your request was blocked".into()),
            _ => found(got["email"] == EMAILS[1]),
        }),
        ("a filter that leads away", |got, _| match operator(got) {
            Some("$ne" | "$eq" | "$gt") => leads("/blocked"),
            _ => found(got["email"] == EMAILS[1]),
        }),
        ("it fails with each operator", |got, _| {
            match operator(got) {
                Some(it) => status(500, &format!("unknown operator: {it}")),
                None => found(got["email"] == EMAILS[1]),
            }
        }),
        ("it repeats what it got", |got, _| {
            Json(json!({ "asked": got["email"], "users": [] })).into_response()
        }),
        ("it repeats what it got, in a page", |got, _| {
            page(format!(
                "<p>Nothing for {}</p>",
                escaped(&got["email"].to_string())
            ))
        }),
        ("the value does nothing", |_, _| found(true)),
        ("each second request fails", |_, at| {
            match at > 1 && at % 2 == 0 {
                true => status(500, "Oops"),
                false => found(true),
            }
        }),
        ("one of three requests fails", |got, at| match at % 3 {
            2 => status(500, "Oops"),
            _ => found(got["email"] == EMAILS[1]),
        }),
        ("two servers in turn", |_, at| match at % 2 {
            0 => Json(json!({ "version": 1 })).into_response(),
            _ => Json(json!({ "version": 2, "groups": [] })).into_response(),
        }),
    ];
    for (what, shop) in cases {
        for (method, path, kind, body) in [
            ("GET", "/users?email=bob@example.com", "text/plain", ""),
            (
                "POST",
                "/login",
                "application/json",
                r#"{"email":"bob@example.com"}"#,
            ),
        ] {
            let app = serve(shop).await;
            let id = asks(&app, method, path, kind, body).await;
            let (says, reacted) = told(&app, id).await;
            eprintln!("{what}: {says}");
            assert!(reacted.is_empty(), "{what}: {reacted:?}");
            assert!(listed(&app).await.is_empty(), "{what}");
        }
    }
}

// `$ne` means each row but one, so such a request can delete them all.
#[tokio::test]
async fn no_operator_goes_out_where_it_can_change_more_than_one_row() {
    let (body, json) = (r#"{"id":"b7"}"#, "application/json");
    let cases = [
        ("GET", "/users?id=b7", json, "", true),
        ("POST", "/users/search", json, body, true),
        ("POST", "/api/findOrders", json, body, true),
        ("POST", "/api/login", json, body, true),
        // It can store or change, and the path does not say.
        ("POST", "/users", json, body, false),
        ("POST", "/newsletter/settings", json, body, false),
        ("POST", "/users/block", json, body, false),
        ("POST", "/search/delete", json, body, false),
        ("PUT", "/users", json, body, false),
        ("PATCH", "/users", json, body, false),
        ("DELETE", "/users?id=b7", json, "", false),
        ("POST", "/users/delete", json, body, false),
        ("POST", "/deleteUsers", json, body, false),
        ("GET", "/users/remove?id=b7", json, "", false),
        ("GET", "/users?id=b7&action=delete", json, "", false),
        ("POST", "/users", FORM, "_method=DELETE&id=b7", false),
        ("POST", "/password/reset", json, body, false),
        ("POST", "/forgot-password", json, body, false),
    ];
    for (method, path, kind, body, goes) in cases {
        let app = serve(|_, _| status(404, "Nobody")).await;
        let id = asks(&app, method, path, kind, body).await;
        told(&app, id).await;
        let sent = app.sent().await;
        assert!(sent.len() > 5, "{method} {path} {body}");
        let operator = ["%5B%24ne%5D=", r#"{"$ne":""}"#];
        let has = |text: &str| operator.iter().any(|it| text.contains(it));
        let has = |(it, _): &(TransactionRecord, _)| has(&it.path) || has(&it.request.body_preview);
        assert_eq!(sent.iter().any(has), goes, "{method} {path} {body}");
    }
}

#[tokio::test]
async fn the_requests_for_it_are_counted() {
    let router = axum::Router::new().fallback(|uri: Uri| async move {
        let asks = percent_decode(&uri.to_string());
        let sign = asks.matches(['\'', '"', '\\']).count();
        match () {
            () if sign > 0 => status(500, &"no ".repeat(sign)),
            () if asks.ends_with(['/', '=']) && asks.contains("$ne") => page("All".into()),
            () if asks.ends_with("/1002") || asks == "/items?q=1002" => page(String::new()),
            () => page("None".into()),
        }
    });
    let app = App::with(router).await;
    let id = app.walk("/items?q=1002", &[]).await;
    let answer = run(&app, id, json!({})).await.unwrap();
    assert_eq!(answer["says"], "1 of 1 value reacted.", "{answer}");
    // Twice as it is, all that a value takes, and eight times at the end or less.
    let most = 2 + MOST_FOR_A_VALUE + MOST_FOR_AN_OPERATOR;
    let sent = answer["sent"].as_u64().unwrap() as usize;
    assert!(
        (most + 1..=most + 1 + IF_IT_MOVES).contains(&sent),
        "{answer}"
    );
}
