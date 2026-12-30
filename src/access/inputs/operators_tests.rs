use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{body::Bytes, http::Uri};
use serde_json::{json, Map};

use super::super::{
    super::tests::App,
    tests::{answered, escaped, leads, listed, page, post, run, status},
    *,
};
use crate::model::HeaderRecord;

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

/// It takes the right password alone, or nobody could tell that the captured one was.
async fn serve(shop: Shop) -> App {
    // The captured answer comes before the first one.
    let asked = Arc::new(AtomicUsize::new(usize::MAX));
    App::with(axum::Router::new().fallback(move |uri: Uri, body: Bytes| {
        let body = String::from_utf8(body.to_vec()).unwrap();
        let text = uri.query().unwrap_or(&body);
        let got: Value = serde_json::from_str(text).unwrap_or_else(|_| fields(text));
        let password = got.get("password").or(got.get("userPw"));
        let is_right = password.is_none_or(|it| it == "s3" || it == "Reset7");
        let at = is_right.then(|| asked.fetch_add(1, Ordering::SeqCst));
        async move { at.map_or_else(|| status(401, "Wrong password"), |at| shop(&got, at)) }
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
    format!(
        "{}-{:016}",
        ["ab", "cd", "ef", "gh", "ij"][at % 5],
        at.wrapping_mul(7919)
    )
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
    let cases: [(&str, (&str, &str, &str), &str, Shop, &str); 3] = [
        (
            "a sign-in that gives a new token each time",
            json,
            "/api/login",
            |got, at| match signs_in(got) {
                Some(who) => Json(json!({ "user": who, "token": token(at) })).into_response(),
                None => status(401, "Wrong email or password"),
            },
            r#"email takes an operator: {"$eq":…} gives 200, a wrong value 401"#,
        ),
        (
            "one that has 200 for each",
            json,
            "/api/login",
            |got, at| match signs_in(got) {
                Some(_) => Json(json!({ "ok": true, "token": token(at) })).into_response(),
                None => Json(json!({ "ok": false, "error": "Wrong" })).into_response(),
            },
            r#"email takes an operator: {"$eq":…} gives another answer than a wrong value"#,
        ),
        (
            "a form, which leads on",
            ("POST", FORM, "email=bob%40example.com&password=s3"),
            "/login",
            |got, at| match signs_in(got) {
                Some(_) => leads(&format!("/home?s={}", token(at))),
                None => leads("/login?failed=1"),
            },
            "email takes an operator: email[$eq]=… gives another answer than a wrong value",
        ),
    ];
    for (what, (method, kind, body), path, shop, says) in cases {
        let app = serve(shop).await;
        let id = asks(&app, method, path, kind, body).await;
        let (all, reacted) = told(&app, id).await;
        assert_eq!(reacted, [says], "{what}: {all}");
        let found = listed(&app).await;
        let found: Vec<_> = found.iter().map(|it| (&*it.title, &it.severity)).collect();
        assert_eq!(
            found,
            [("email takes an operator", &Severity::High)],
            "{what}"
        );
    }
}

/// Puts a request in History, as a browser would have sent it.
async fn asks(app: &App, method: &str, path: &str, kind: &'static str, body: &str) -> Uuid {
    let id = post(app, method, kind, body).await;
    let mut record = app.session.store.get(id).await.unwrap();
    (record.id, record.path) = (Uuid::new_v4(), path.to_string());
    let id = record.id;
    app.session.store.insert(record).await;
    answered(app, id).await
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
    let cases: [(&str, Shop); 16] = [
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
        ("it takes whatever the object has", |got, _| {
            let inner = got["email"].as_object().and_then(|it| it.values().next());
            found(inner.unwrap_or(&got["email"]) == EMAILS[1])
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
        // One of four, and by chance the same ad for each wrong name.
        ("a page for a wrong name with an ad", |got, _| {
            let ad = match (operator(got), &got["email"]) {
                (None, it) if it == EMAILS[1] => return found(true),
                (Some("$eq"), it) if it["$eq"] == EMAILS[1] => "Tea",
                (Some("$zz"), _) => "Books",
                _ => "Shoes",
            };
            Json(json!({ "error": "Wrong email or password", "ad": ad })).into_response()
        }),
        ("two servers in turn", |_, at| match at % 2 {
            0 => Json(json!({ "version": 1 })).into_response(),
            _ => Json(json!({ "version": 2, "groups": [] })).into_response(),
        }),
    ];
    for (what, shop) in cases {
        let app = serve(shop).await;
        let id = asks(&app, "POST", "/login", JSON, LOGIN).await;
        let (says, reacted) = told(&app, id).await;
        eprintln!("{what}: {says}");
        assert!(reacted.is_empty(), "{what}: {reacted:?}");
        assert!(listed(&app).await.is_empty(), "{what}");
    }
}

/// Whether an operator went out in a check of this request.
async fn goes_out(
    (method, path, kind, body): (&str, &str, &'static str, &str),
    header: Option<(&str, &str)>,
) -> bool {
    let app = serve(|_, _| page("Hello".to_string())).await;
    let mut id = asks(&app, method, path, kind, body).await;
    if let Some((name, value)) = header {
        let mut record = app.session.store.get(id).await.unwrap();
        let (name, value) = (name.to_string(), value.to_string());
        record.id = Uuid::new_v4();
        record.request.headers.push(HeaderRecord { name, value });
        id = record.id;
        app.session.store.insert(record).await;
    }
    told(&app, id).await;
    let sent = app.sent().await;
    assert!(sent.len() > 5, "{method} {path} {body}");
    let has = |text: &str| text.contains("%5B%24") || text.contains(r#"{"$"#);
    let has = |(it, _): &(TransactionRecord, _)| has(&it.path) || has(&it.request.body_preview);
    sent.iter().any(has)
}

const JSON: &str = "application/json";

// An app that wants a text can drop the filter for an object, and then such a request
// deletes every row. No list of what a request can do is ever complete: some of these
// have a word that nobody knows.
#[tokio::test]
async fn no_operator_goes_out_where_it_can_change_more_than_one_row() {
    let id = r#"{"id":"b7"}"#;
    let cases = [
        ("POST", "/users", JSON, id),
        ("POST", "/newsletter/settings", JSON, id),
        ("POST", "/users/block", JSON, id),
        ("POST", "/search/delete", JSON, id),
        ("PUT", "/users", JSON, id),
        ("PATCH", "/users", JSON, id),
        ("DELETE", "/users?id=b7", JSON, ""),
        ("POST", "/users/delete", JSON, id),
        ("POST", "/deleteUsers", JSON, id),
        ("GET", "/users/remove?id=b7", JSON, ""),
        ("GET", "/users?id=b7&action=delete", JSON, ""),
        ("POST", "/users", FORM, "_method=DELETE&id=b7"),
        ("POST", "/password/reset", JSON, id),
        ("POST", "/forgot-password", JSON, id),
        // By these a server lost all of its accounts, or closed them.
        ("GET", "/ajax.php?action=delete_user&id=u3", JSON, ""),
        ("GET", "/users?action=deleteUser&id=u3", JSON, ""),
        ("GET", "/users?method=users.remove&id=u3", JSON, ""),
        ("GET", "/users?act=del&id=u3", JSON, ""),
        ("GET", "/admin/user_del.php?id=u3", JSON, ""),
        ("GET", "/user/del?id=u3", JSON, ""),
        (
            "POST",
            "/rpc/query",
            JSON,
            r#"{"method":"deleteUser","id":"u3"}"#,
        ),
        (
            "POST",
            "/api/find",
            JSON,
            r#"{"op":"users.remove","id":"u3"}"#,
        ),
        ("GET", "/users/ban?id=u3", JSON, ""),
        ("GET", "/user/archive?email=ada@example.com", JSON, ""),
        ("POST", "/user/find-and-ban", JSON, id),
        ("POST", "/users/list/disable", JSON, id),
        ("POST", "/api/get-and-lock", JSON, id),
        ("POST", "/api/login/lock", JSON, LOGIN),
        ("POST", "/todo-list/complete", JSON, id),
        (
            "POST",
            "/api/users/search",
            JSON,
            r#"{"delete":true,"id":"u3"}"#,
        ),
        ("GET", "/users?delete=1&id=u3", JSON, ""),
        ("GET", "/users/deactivate?id=u3", JSON, ""),
        ("GET", "/users/3/block?reason=spam", JSON, ""),
        ("GET", "/api/getAndDelete?id=u3", JSON, ""),
        ("POST", "/search/save", JSON, id),
        // These send a link to whoever comes first.
        ("POST", "/api/auth/signin/email", JSON, LOGIN),
        (
            "POST",
            "/login/magic-link",
            JSON,
            r#"{"email":"bob@example.com"}"#,
        ),
        ("POST", "/login", JSON, r#"{"email":"bob@example.com"}"#),
        // A word that no list has.
        ("GET", "/users/zap?id=u3", JSON, ""),
        ("GET", "/zapUsers?id=u3", JSON, ""),
        ("GET", "/users/zap/12-34?id=u3", JSON, ""),
        ("GET", "/users:zap?id=u3", JSON, ""),
        ("GET", "/zap.php?id=u3", JSON, ""),
        ("POST", "/users/search/zap", JSON, id),
        ("POST", "/users/findAndZap", JSON, id),
        ("GET", "/users?do=zap&id=u3", JSON, ""),
        ("GET", "/users?id=u3&task=7", JSON, ""),
        (
            "POST",
            "/users/search",
            JSON,
            r#"{"id":"u3","then":{"op":"zap"}}"#,
        ),
        (
            "POST",
            "/users/search",
            JSON,
            r#"[{"jsonrpc":"2.0","method":"zap","params":{"id":"u3"}}]"#,
        ),
        ("POST", "/users/search", JSON, r#"{"id":"u3","command":4}"#),
        ("POST", "/users/search", FORM, "id=u3&formaction=zap"),
        ("GET", "/users?id=u3&handler=Zap", JSON, ""),
        // However a word is written, and whatever stands around it.
        ("GET", "/api/deleteuser?id=u3", JSON, ""),
        ("GET", "/api/userdelete/list?id=u3", JSON, ""),
        ("GET", "/DELETEUsers?id=u3", JSON, ""),
        ("GET", "/users/%64elete?id=u3", JSON, ""),
        ("GET", "/users/removeAll/list?id=u3", JSON, ""),
        ("GET", "/users2delete/list?id=u3", JSON, ""),
        ("GET", "/users?id=u3;purge=1", JSON, ""),
        ("GET", "/users?id=u3&purge", JSON, ""),
        ("GET", "/users?id=u3&state=toBeDeleted", JSON, ""),
        ("GET", "/users?id=u3&work=%EC%82%AD%EC%A0%9C", JSON, ""),
        (
            "POST",
            "/users/search",
            JSON,
            r#"{"id":"u3","options":{"dropAfter":{}}}"#,
        ),
        // It puts something into a list, sends a text or closes a message.
        ("POST", "/todo-list", JSON, id),
        ("POST", "/mailing-list", JSON, r#"{"email":"b"}"#),
        ("POST", "/lists/3/items", JSON, id),
        ("GET", "/sms?phone=b7", JSON, ""),
        ("GET", "/messages/read?id=b7", JSON, ""),
        // Nobody can tell what this one says.
        ("POST", "/users/search?id=u3", "text/xml", "<a>zap</a>"),
        (
            "POST",
            "/users/search?id=u3",
            "multipart/form-data; boundary=x",
            "--x",
        ),
        ("GET", "/?id=u3", JSON, ""),
        ("GET", "/users/%EC%82%AD%EC%A0%9C?id=u3", JSON, ""),
        // Three lists of words were not enough: each of these changed twenty rows for one.
        ("GET", "/admin/user/status?id=u3&value=0", JSON, ""),
        ("GET", "/admin/bonus?user=u3&points=100", JSON, ""),
        ("GET", "/admin/user/hapus?id=u3", JSON, ""),
        ("GET", "/cart/minus?item=u3", JSON, ""),
        ("GET", "/invoices?void=1&id=u3", JSON, ""),
        ("GET", "/orders?id=u3&event=capture", JSON, ""),
        ("GET", "/api/getOtp?phone=u3", JSON, ""),
        ("GET", "/orders/%EA%B2%B0%EC%A0%9C/list?id=u3", JSON, ""),
        (
            "POST",
            "/users/search",
            JSON,
            r#"{"id":"u3","bulk":"decline"}"#,
        ),
        // So what seems to read gets none either.
        ("GET", "/users?id=b7", JSON, ""),
        ("GET", "/api/v2/user?id=b7&lang=en", JSON, ""),
        ("GET", "/user.php?id=b7", JSON, ""),
        ("GET", "/search?q=shoe", JSON, ""),
        ("GET", "/orders/1002/items?color=red", JSON, ""),
        ("GET", "/userList.do?dept=b7", JSON, ""),
        ("GET", "/getUserById?id=b7", JSON, ""),
        ("GET", "/users?id=b7&action=view_list&mode=search", JSON, ""),
        ("GET", "/users?id=64add7c3f29b1d0e8f5a6b7c&x=b7", JSON, ""),
        ("GET", "/products?kind=b7&sort=created_at", JSON, ""),
        ("GET", "/customers?address=b7", JSON, ""),
        ("GET", "/payments?of=b7", JSON, ""),
        ("POST", "/users/search", JSON, id),
        ("POST", "/orders/search", FORM, "id=b7"),
        ("POST", "/api/findOrders", JSON, id),
        ("POST", "/users/_search", JSON, id),
        ("POST", "/users/list", JSON, id),
        (
            "POST",
            "/rpc/query",
            JSON,
            r#"{"method":"users.get","id":"b7"}"#,
        ),
    ];
    let mut went = Vec::new();
    for case in cases {
        if goes_out(case, None).await {
            went.push(format!("{case:?}"));
        }
    }
    let login = ("POST", "/api/login", JSON, LOGIN);
    for header in [
        ("X-HTTP-Method-Override", "DELETE"),
        ("x-http-method", "PATCH"),
        ("X-Method-Override", "ZAP"),
        ("SOAPAction", "\"urn:Zap\""),
        ("next-action", "7f3a9c"),
    ] {
        if goes_out(login, Some(header)).await {
            went.push(format!("{header:?}"));
        }
    }
    assert!(went.is_empty(), "{went:#?}");
}

#[tokio::test]
async fn an_operator_goes_out_where_a_request_signs_in() {
    let cases = [
        ("POST", "/api/login", JSON, LOGIN),
        ("POST", "/login.do", FORM, "userId=mark&userPw=s3"),
        (
            "POST",
            "/auth/signin",
            FORM,
            "email=mark@example.com&password=Reset7&submit=Submit&action=login",
        ),
        ("POST", "/v1/auth", JSON, LOGIN),
    ];
    let mut stayed = Vec::new();
    for case in cases {
        if !goes_out(case, None).await {
            stayed.push(format!("{case:?}"));
        }
    }
    assert!(stayed.is_empty(), "{stayed:#?}");
}

#[tokio::test]
async fn the_requests_for_it_are_counted() {
    let router = axum::Router::new().fallback(|body: String| async move {
        let asks = percent_decode(&body);
        let sign = asks.matches(['\'', '"', '\\']).count();
        match () {
            () if sign > 0 => status(500, &"no ".repeat(sign)),
            () if asks.starts_with("id[$eq]=1002&") || asks == "id=1002&password=s3" => {
                page(String::new())
            }
            () => page("None".into()),
        }
    });
    let app = App::with(router).await;
    let id = asks(&app, "POST", "/login", FORM, "id=1002&password=s3").await;
    let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
    let says = "1 of 1 value reacted. Not tried: password.";
    assert_eq!(answer["says"], says, "{answer}");
    // One with a wrong password, twice as it is, all that a value takes with one as it is
    // behind each two, and eight times at the end or less.
    let changed = MOST_FOR_A_VALUE + MOST_FOR_AN_OPERATOR;
    let most = 3 + changed + changed / WRONG_IN_A_ROW;
    let sent = answer["sent"].as_u64().unwrap() as usize;
    assert!(
        (most - 2..=most + 1 + IF_IT_MOVES).contains(&sent),
        "{answer}"
    );
}

// Whatever a request does, `$eq` does it to what the captured one named.
#[tokio::test]
async fn no_operator_finds_more_than_the_captured_request() {
    let app = serve(|got, _| {
        let is_it = |it: &&&str| meets(&got["email"], it) == Ok(true);
        let found: Vec<_> = EMAILS.iter().filter(is_it).collect();
        Json(json!({ "users": found })).into_response()
    })
    .await;
    let id = asks(&app, "POST", "/api/login", JSON, LOGIN).await;
    let (says, reacted) = told(&app, id).await;
    assert_eq!(reacted.len(), 1, "{says}");
    for (row, _) in app.sent().await {
        let answer = row.response.unwrap().body_preview;
        assert!(!answer.contains(EMAILS[0]), "{answer}");
    }
}
