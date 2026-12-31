use std::sync::Mutex;

use axum::http::{Method, Uri};
use serde_json::json;

use super::{
    super::super::tests::{App, ADA, BOB},
    *,
};
use crate::model::MessageRecord;

const FORM: &str = "application/x-www-form-urlencoded";

fn write(path: &str, headers: &[(&str, &str)], body: &str) -> EditableRequest {
    let header = |(name, value): &(&str, &str)| HeaderRecord {
        name: name.to_string(),
        value: value.to_string(),
    };
    EditableRequest {
        scheme: "http".to_string(),
        host: "app.example.com".to_string(),
        method: "POST".to_string(),
        path: path.to_string(),
        headers: headers.iter().map(header).collect(),
        body: body.to_string(),
        body_encoding: BodyEncoding::Utf8,
        preview_truncated: false,
    }
}

/// What a body is without each of its fields.
fn bodies(kind: &str, body: &str) -> Vec<(String, String)> {
    let write = write("/", &[("content-type", kind)], body);
    let left_out = |it: &Part| {
        let mut write = write.clone();
        it.leave_out(&mut write);
        (it.name.clone(), write.body)
    };
    parts(&write).iter().map(left_out).collect()
}

fn of(all: &[(String, String)]) -> Vec<(&str, &str)> {
    all.iter().map(|(name, body)| (&**name, &**body)).collect()
}

#[test]
fn the_rest_of_a_body_stays_as_it_is_written() {
    let json = "application/json";
    let all = bodies(json, "{ \"id\": 7,\n  \"price\" : 5.00 , \"by\":\"a,b\"}\n");
    assert_eq!(
        of(&all),
        [
            ("id", "{ \"price\" : 5.00 , \"by\":\"a,b\"}\n"),
            ("price", "{ \"id\": 7,\n  \"by\":\"a,b\"}\n"),
            ("by", "{ \"id\": 7,\n  \"price\" : 5.00}\n"),
        ]
    );
    // By its path, also in a list, and what has others in it goes with them.
    let all = bodies(
        json,
        r#"{"user":{"role":"a","csrf":"\"}"},"items":[{"id":1},{"id":2,"n":0}]}"#,
    );
    assert_eq!(
        of(&all),
        [
            ("user", r#"{"items":[{"id":1},{"id":2,"n":0}]}"#),
            (
                "user.role",
                r#"{"user":{"csrf":"\"}"},"items":[{"id":1},{"id":2,"n":0}]}"#
            ),
            (
                "user.csrf",
                r#"{"user":{"role":"a"},"items":[{"id":1},{"id":2,"n":0}]}"#
            ),
            ("items", r#"{"user":{"role":"a","csrf":"\"}"}}"#),
            (
                "items[0].id",
                r#"{"user":{"role":"a","csrf":"\"}"},"items":[{},{"id":2,"n":0}]}"#
            ),
            (
                "items[1].id",
                r#"{"user":{"role":"a","csrf":"\"}"},"items":[{"id":1},{"n":0}]}"#
            ),
            (
                "items[1].n",
                r#"{"user":{"role":"a","csrf":"\"}"},"items":[{"id":1},{"id":2}]}"#
            ),
        ]
    );
    for (_, body) in &all {
        assert!(serde_json::from_str::<Value>(body).is_ok(), "{body}");
    }
    // Two of one name, and a field that a form sends as JSON.
    let all = bodies(FORM, r#"{"a":1,"a":2}"#);
    assert_eq!(
        of(&all),
        [
            ("a (body, 1 of 2)", r#"{"a":2}"#),
            ("a (body, 2 of 2)", r#"{"a":1}"#)
        ]
    );
    // The variables of GraphQL are called as the fields that are added.
    let all = bodies(
        json,
        r#"{"query":"mutation","variables":{"id":7,"input":{"role":"a"}}}"#,
    );
    let names: Vec<_> = all.iter().map(|it| &*it.0).collect();
    assert_eq!(names, ["query", "variables", "id", "input", "input.role"]);
    let all = bodies(
        "application/json-patch+json",
        r#"[{"op":"replace","path":"/name","value":"Ada"}, {"op":"add","path":"/user/role","value":"a"}]"#,
    );
    assert_eq!(
        of(&all),
        [
            ("/name", r#"[{"op":"add","path":"/user/role","value":"a"}]"#),
            (
                "/user/role",
                r#"[{"op":"replace","path":"/name","value":"Ada"}]"#
            ),
        ]
    );

    let all = bodies(FORM, "to=a%26b&user%5Brole%5D=&tag=x&tag=y&flag");
    assert_eq!(
        of(&all),
        [
            ("to", "user%5Brole%5D=&tag=x&tag=y&flag"),
            ("user[role]", "to=a%26b&tag=x&tag=y&flag"),
            ("tag (body, 1 of 2)", "to=a%26b&user%5Brole%5D=&tag=y&flag"),
            ("tag (body, 2 of 2)", "to=a%26b&user%5Brole%5D=&tag=x&flag"),
            // It can be a token.
            ("part 5 of the body", "to=a%26b&user%5Brole%5D=&tag=x&tag=y"),
        ]
    );
    assert_eq!(of(&bodies(FORM, "csrf=1")), [("csrf", "")]);

    let part = |name: &str, more: &str, value: &str| {
        format!("--x1\r\nContent-Disposition: form-data; name=\"{name}\"{more}\r\n\r\n{value}\r\n")
    };
    let (name, file, csrf) = (
        part("name", "", "eve\r\n"),
        part("file", "; filename=\"a.txt\"", "--x\r\n"),
        part("csrf", "", "abc"),
    );
    let all = bodies(
        "multipart/form-data; boundary=x1",
        &format!("{name}{file}{csrf}--x1--\r\n"),
    );
    assert_eq!(
        of(&all),
        [
            ("name", &*format!("{file}{csrf}--x1--\r\n")),
            ("file", &*format!("{name}{csrf}--x1--\r\n")),
            ("csrf", &*format!("{name}{file}--x1--\r\n")),
        ]
    );
    // Nothing in these has a name.
    for (kind, body) in [
        ("text/plain", "a=1"),
        (json, "{\"a\":"),
        (json, "7"),
        (FORM, ""),
        // Another body with the type of a form, as `curl -d` sends it.
        (FORM, "<user><password>hunter2xyz</password></user>"),
        (FORM, "<user id=\"7\">a&amp;b=c</user>"),
        (
            FORM,
            "{\"password\":\"hunter2xyz\"}\n{\"note\":\"a=b&c=d\"}",
        ),
        (FORM, "hunter2xyz"),
    ] {
        assert_eq!(bodies(kind, body), [], "{body}");
    }
}

/// Joomla has its token as the name of a field, and a cookie can be a value alone.
#[test]
fn what_can_be_a_secret_has_a_number_for_a_name() {
    let token = "5b4a3c2d1e0f9a8b7c6d";
    let path = format!("/?q=1&{token}=1&hunter2xyz");
    let cookie = "sid=3f9a8b7c6d5e4f3a2b1c; bare9f8e7d6c5b4a3f2e1d; theme=dark";
    let body = format!("name=eve&{token}=1&jform[{token}]=1&user[role]=a");
    let asked = write(&path, &[("content-type", FORM), ("cookie", cookie)], &body);
    let all = parts(&asked);
    let names: Vec<_> = listed(&all, false).map(|it| &*it.name).collect();
    assert_eq!(
        names,
        [
            "name",
            "part 2 of the body",
            "part 3 of the body",
            "user[role]",
            "q",
            "part 2 of the query",
            "part 3 of the query",
            "part 2 of the cookie",
            "theme"
        ]
    );
    // Whoever has only the names cannot ask whether a text is there.
    for text in [token, "hunter2xyz", "bare9f8e7d6c5b4a3f2e1d"] {
        assert!(find(&all, text, false).is_err(), "{text}");
    }
    let mut write = asked.clone();
    let part = find(&all, "part 2 of the cookie", false).unwrap();
    part.leave_out(&mut write);
    let without = "sid=3f9a8b7c6d5e4f3a2b1c; theme=dark";
    assert_eq!(write.headers[1].value, without);
    assert!(!part.is_out(&write, &asked));

    let json = format!(r#"{{"id":7,"{token}":{{"a":1}}}}"#);
    let all = bodies("application/json", &json);
    let names: Vec<_> = all.iter().map(|it| &*it.0).collect();
    assert_eq!(names, ["id", "part 2 of the body", "part 3 of the body"]);
}

#[test]
fn a_body_of_bytes_stays_one() {
    let bytes = b"a=\xff&csrf=1&b=\xfe";
    let mut write = write("/", &[("content-type", FORM), ("content-length", "13")], "");
    (write.body, write.body_encoding) = (STANDARD.encode(bytes), BodyEncoding::Base64);
    let all = parts(&write);
    find(&all, "csrf", false).unwrap().leave_out(&mut write);
    assert_eq!(write.body_bytes(), b"a=\xff&b=\xfe");
    assert_eq!(write.headers[1].value, "7");
}

#[test]
fn a_name_stands_for_one_thing() {
    let asked = write(
        "/orders?id=7&csrf=a%20b&",
        &[
            ("Host", "app.example.com"),
            ("Accept", "*/*"),
            ("Content-Type", FORM),
            ("Content-Length", "11"),
            ("Origin", "http://app.example.com"),
            ("X-CSRF", "1"),
            ("Cookie", "sid=3f9a8b7c6d5e4f3a2b1c; csrf=9;theme=dark"),
        ],
        "csrf=1&ID=7",
    );
    let all = parts(&asked);
    let names: Vec<_> = listed(&all, false)
        .map(|it| (&*it.name, it.place))
        .collect();
    // Neither what a browser has in each request nor all that signs it in.
    assert_eq!(
        names,
        [
            ("csrf (body)", In::Body),
            ("ID", In::Body),
            ("id", In::Query),
            ("csrf (query)", In::Query),
            ("Origin", In::Header),
            ("X-CSRF", In::Header),
            ("csrf (cookie)", In::Cookie),
            ("theme", In::Cookie),
        ]
    );
    // Such a page sends nothing else of its own.
    assert_eq!(listed(&all, true).count(), 4);

    let without = |name: &str, is_another_site: bool| {
        let mut write = asked.clone();
        find(&all, name, is_another_site).map(|it| {
            it.leave_out(&mut write);
            let cookie = write.headers.iter().find(|it| it.name == "Cookie");
            let cookie = cookie.map_or(String::new(), |it| it.value.clone());
            (write.path, write.headers.len(), cookie, write.body)
        })
    };
    let (path, sid, body) = (
        "/orders?id=7&csrf=a%20b&",
        "sid=3f9a8b7c6d5e4f3a2b1c",
        "csrf=1&ID=7",
    );
    let cookies = format!("{sid}; csrf=9;theme=dark");
    let is = |path: &str, headers, cookies: &str, body: &str| {
        Ok((
            path.to_string(),
            headers,
            cookies.to_string(),
            body.to_string(),
        ))
    };
    let error = |why: &str| Err(why.to_string());
    for (name, expected) in [
        ("csrf (body)", is(path, 7, &cookies, "ID=7")),
        ("id", is("/orders?csrf=a%20b&", 7, &cookies, body)),
        ("csrf (query)", is("/orders?id=7&", 7, &cookies, body)),
        // The name of a header has its letters in any way.
        ("x-csrf", is(path, 6, &cookies, body)),
        (
            "csrf (cookie)",
            is(path, 7, &format!("{sid}; theme=dark"), body),
        ),
        ("theme", is(path, 7, &format!("{sid}; csrf=9"), body)),
        (
            "csrf",
            error("csrf is there 3 times. Name one: csrf (body), csrf (query), csrf (cookie)."),
        ),
        (
            "price",
            error("This request has no price that can be left out."),
        ),
        (
            "Accept",
            error("This request has no Accept that can be left out."),
        ),
        (
            "sid",
            error("Without sid nothing signs it in. Send it signed out."),
        ),
    ] {
        assert_eq!(without(name, false), expected, "{name}");
    }
    let why = "As another site only a field of the body or a value of the query can be left out.";
    assert_eq!(without("theme", true), error(why));

    // Beside another cookie that signs in it is not all of that.
    let two = write(
        "/",
        &[(
            "cookie",
            "sid=3f9a8b7c6d5e4f3a2b1c; auth=9c8b7a6d5e4f3a2b1c0d",
        )],
        "",
    );
    assert_eq!(listed(&parts(&two), false).count(), 2);
    let alone = write("/?a=1", &[("cookie", "theme=dark")], "");
    let mut request = alone.clone();
    parts(&alone)[0].leave_out(&mut request);
    parts(&alone)[1].leave_out(&mut request);
    assert_eq!((&*request.path, request.headers.len()), ("/", 0));
}

/// An order of ada, at a server that asks for a token where its path says so.
#[derive(Default)]
struct Shop {
    status: Option<String>,
    writes: Vec<(HeaderMap, String, String)>,
}

async fn shop(
    State(shop): State<Arc<Mutex<Shop>>>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
    body: String,
) -> Response {
    let mut shop = shop.lock().unwrap();
    let cookie = headers.get("cookie").map(|it| it.to_str().unwrap());
    let cookie = cookie.unwrap_or_default().to_string();
    if method == Method::GET {
        if !cookie.contains(ADA) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let status = shop.status.as_deref().unwrap_or("open");
        return Json(json!({ "id": 7, "status": status })).into_response();
    }
    let path = uri.path_and_query().unwrap().to_string();
    shop.writes
        .push((headers.clone(), path.clone(), body.clone()));
    let asked: Value = serde_json::from_str(&body).unwrap_or_default();
    let is_right = match uri.path() {
        "/checks" => headers.contains_key("x-csrf-token"),
        "/quiet" => return StatusCode::OK.into_response(),
        "/asks" if asked["approved_by"].is_null() => {
            return StatusCode::UNPROCESSABLE_ENTITY.into_response();
        }
        _ => true,
    };
    if !is_right {
        return StatusCode::FORBIDDEN.into_response();
    }
    shop.status = asked["status"].as_str().map(str::to_string);
    Json(json!({ "ok": true })).into_response()
}

async fn app() -> (App, Arc<Mutex<Shop>>) {
    let state = Arc::new(Mutex::new(Shop::default()));
    let router = axum::Router::new()
        .fallback(shop)
        .with_state(Arc::clone(&state));
    let app = App::with(router).await;
    app.save("ada", ADA).await;
    app.save("bob", BOB).await;
    (app, state)
}

/// Runs a check of a PATCH of ada's order at `path`.
async fn run(app: &App, path: &str, more: Value) -> Result<Value, String> {
    let mut asked = json!({
        "session_id": app.session.id(),
        "request": {
            "scheme": "http",
            "host": app.shop.to_string(),
            "method": "PATCH",
            "path": path,
            "headers": [
                { "name": "content-type", "value": "application/json" },
                { "name": "cookie", "value": format!("{ADA}; theme=dark") },
                { "name": "x-csrf-token", "value": "3f9a8b7c-of-ada" },
            ],
            "body": r#"{"status":"cancelled","approved_by":"maya"}"#,
            "body_encoding": "utf8",
            "preview_truncated": false,
        },
    });
    let more = more.as_object().unwrap().clone();
    asked.as_object_mut().unwrap().extend(more);
    let asked = serde_json::from_value(asked).unwrap();
    let state = Arc::clone(&app.state);
    match checked(state, &None, &HeaderMap::new(), asked).await {
        Ok(answer) => Ok(answer),
        Err(response) => {
            let body = axum::body::to_bytes(response.into_body(), 4096).await;
            Err(String::from_utf8_lossy(&body.unwrap()).into_owned())
        }
    }
}

#[tokio::test]
async fn the_owner_is_given_what_came_of_a_write_without_one_thing() {
    let (app, shop) = app().await;
    let without = |name: &str| Some(format!("It went without {name}."));
    for (path, more, verdict, why, went) in [
        // Nobody looks at the token.
        (
            "/any",
            json!({ "leave_out": "x-csrf-token" }),
            "changed",
            None,
            without("x-csrf-token"),
        ),
        (
            "/checks",
            json!({ "leave_out": "x-csrf-token" }),
            "refused",
            None,
            without("x-csrf-token"),
        ),
        (
            "/checks",
            json!({ "leave_out": "approved_by" }),
            "changed",
            None,
            without("approved_by"),
        ),
        (
            "/checks",
            json!({ "leave_out": "theme" }),
            "changed",
            None,
            without("theme"),
        ),
        (
            "/asks",
            json!({ "leave_out": "approved_by" }),
            "unclear",
            Some("The write answers 422"),
            without("approved_by"),
        ),
        // The token that is left out is not one of somebody else any more.
        (
            "/checks",
            json!({ "leave_out": "x-csrf-token", "as": "bob" }),
            "refused",
            None,
            without("x-csrf-token"),
        ),
        ("/any", json!({}), "changed", None, None),
    ] {
        app.walk(path, &[("cookie", ADA)]).await;
        *shop.lock().unwrap() = Shop::default();
        let mut preview = more.clone();
        preview["preview"] = true.into();
        let sent = app.sent().await.len();
        let shown = run(&app, path, preview).await.unwrap();
        assert_eq!(app.sent().await.len(), sent, "a preview sends nothing");
        let named: Vec<_> = shown["can_leave_out"].as_array().unwrap().iter().collect();
        let all = json!([
            { "name": "status", "in": "body" },
            { "name": "approved_by", "in": "body" },
            { "name": "theme", "in": "cookie" },
            { "name": "x-csrf-token", "in": "header" },
        ]);
        let is_as = more["as"].is_string();
        assert_eq!(named.len(), if is_as { 3 } else { 4 }, "{shown}");
        assert!(is_as || shown["can_leave_out"] == all, "{shown}");
        let goes = more["leave_out"].as_str();
        let goes =
            goes.map(|name| format!("Without {name} it can change more than the one thing."));
        assert_eq!(shown["goes"].as_str(), goes.as_deref());

        let answer = run(&app, path, more.clone()).await.unwrap();
        assert_eq!(answer["verdict"], verdict, "{path} {more}: {answer}");
        assert_eq!(answer["why"].as_str(), why, "{answer}");
        assert_eq!(answer["went"].as_str(), went.as_deref());
        let writes = shop.lock().unwrap().writes.len();
        assert_eq!(writes, 1, "the write goes out once: {answer}");
        let (headers, _, body) = shop.lock().unwrap().writes[0].clone();
        let length = headers["content-length"].to_str().unwrap();
        assert_eq!(length, body.len().to_string());
        if goes.is_some_and(|it| it.contains("approved_by")) {
            assert_eq!(body, r#"{"status":"cancelled"}"#);
        }
    }
    // One or the other, and only what is there.
    let sent = app.sent().await.len();
    for (more, why) in [
        (
            json!({ "leave_out": "theme", "also": { "role": "admin" } }),
            "Add a field or leave one out, not both.",
        ),
        (
            json!({ "leave_out": "price" }),
            "This request has no price that can be left out.",
        ),
    ] {
        assert_eq!(run(&app, "/any", more).await, Err(why.to_string()));
    }
    assert_eq!(app.sent().await.len(), sent);
}

/// The write as it is has set the values, and then somebody tries it without the token.
#[tokio::test]
async fn a_value_that_an_earlier_write_has_set_proves_nothing() {
    let (app, shop) = app().await;
    app.walk("/any", &[("cookie", ADA)]).await;
    let first = run(&app, "/any", json!({})).await.unwrap();
    assert_eq!(first["verdict"], "changed", "{first}");
    let without = json!({ "leave_out": "x-csrf-token" });
    let answer = run(&app, "/any", without.clone()).await.unwrap();
    let why = "The value of status stood there before. Type another value.";
    assert_eq!(
        (&answer["verdict"], &answer["why"]),
        (&json!("unclear"), &json!(why))
    );
    // A field that is left out can be the one that sets it.
    let answer = run(&app, "/any", json!({ "leave_out": "status" }))
        .await
        .unwrap();
    assert_eq!(answer["verdict"], "changed", "{answer}");
    // Nothing comes of it, and it would show.
    shop.lock().unwrap().status = Some("open".to_string());
    app.walk("/quiet", &[("cookie", ADA)]).await;
    let answer = run(&app, "/quiet", without).await.unwrap();
    assert_eq!(
        (&answer["verdict"], &answer["why"]),
        (&json!("unchanged"), &Value::Null)
    );
}

#[test]
fn what_a_look_had_before_is_told_by_name() {
    let look = |path: &str, body: &str| {
        let message =
            MessageRecord::from_headers_and_body(&HeaderMap::new(), body.as_bytes(), 4096);
        TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "http".to_string(),
            "app.example.com".to_string(),
            path.to_string(),
            Some(200),
            1,
            message.clone(),
            Some(message),
            Vec::new(),
            None,
            None,
        )
    };
    let shown = r#"{"id":7,"name":"eve","role":"user","price":"5.00"}"#;
    // With names of its own.
    let other = r#"{"id":7,"displayName":"eve","kind":"user","plan":"free"}"#;
    let page = r#"<title>Order 7</title><input name=name value="Eve O&#39;Hara">
        <input name=role value="user"><button>Save</button>"#;
    for (shown, was, body, names) in [
        (shown, "", "name=eve&note=hello", Some("name")),
        (
            shown,
            "",
            "name=eve&price=5&note=hello",
            Some("name, price"),
        ),
        // Another value of one would have shown it.
        (shown, "", "name=eve&role=admin&note=hello", None),
        // It names the thing, and none of the rest is shown.
        (shown, "", "id=7&note=hello", None),
        (shown, "", "note=hello", None),
        (shown, "", "", None),
        (other, "", "name=eve&source=settings", Some("name")),
        (other, "", "id=7&source=settings", None),
        (
            page,
            "",
            "name=Eve+O'Hara&note=hello&commit=Save",
            Some("name, commit"),
        ),
        (page, "", "id=7&note=hello", None),
        // Neither is what can be a token.
        (page, "", "5b4a3c2d1e0f9a8b7c6d=7&role=user", Some("role")),
        (other, "", "5b4a3c2d1e0f9a8b7c6d=eve", None),
        // What the person typed over is there still, and the new value is not.
        (
            page,
            "name=Eve+O'Hara&role=user",
            "name=Bob&role=user",
            None,
        ),
        (other, "name=eve&role=user", "name=bob&role=user", None),
        // The page can have no place for it.
        (
            page,
            "note=old&role=user",
            "note=new&role=user",
            Some("role"),
        ),
        // The write as it is has set it since.
        (
            page,
            "name=Bob&role=user",
            "name=Eve+O'Hara&role=user",
            Some("name, role"),
        ),
    ] {
        let [was, write] =
            [was, body].map(|body| write("/orders/7", &[("content-type", FORM)], body));
        let told = stood_by_name(&write, Some(&was), &look("/orders/7", shown));
        let says = |names| format!("The value of {names} stood there before. Type another value.");
        assert_eq!(told, names.map(says), "{body} {shown}");
    }
}

/// The write has it all the same then.
#[tokio::test]
async fn a_replace_rule_that_puts_it_back_leaves_it_unclear() {
    let (app, _) = app().await;
    app.walk("/any", &[("cookie", ADA)]).await;
    let rules = json!([{
        "id": Uuid::new_v4(),
        "enabled": true,
        "description": "",
        "scope": "request",
        "target": "body",
        "search": "\"cancelled\"",
        "replace": "\"cancelled\",\"approved_by\":\"maya\"",
        "regex": false,
        "case_sensitive": false,
    }]);
    let rules = serde_json::from_value(rules).unwrap();
    app.session.match_replace.replace_all(rules).await;
    let answer = run(&app, "/any", json!({ "leave_out": "approved_by" })).await;
    let answer = answer.unwrap();
    assert_eq!(answer["verdict"], "unclear", "{answer}");
    assert_eq!(answer["why"], "A Replace rule changed the request");
}
