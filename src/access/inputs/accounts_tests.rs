use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Bytes;
use serde_json::json;

use super::{
    super::tests::{leads, page, run, status},
    *,
};
use crate::{access::tests::App, model::MessageRecord};

const JSON: &str = "application/json";
const FORM: &str = "application/x-www-form-urlencoded";

/// A request that has something of an account, and what a server says to a wrong one.
struct Asks {
    what: &'static str,
    line: &'static str,
    kind: &'static str,
    body: &'static str,
    /// What stands in it when it is right, and when it is not.
    right: &'static str,
    wrong: &'static str,
    refuses: fn() -> Response,
}

/// A server that knows the right one, and who asked with another one how often.
struct Shop {
    app: App,
    asked: Arc<AtomicUsize>,
    wrong: Arc<AtomicUsize>,
}

fn welcome() -> Response {
    Json(json!({ "ok": true, "user": { "name": "Bob" }, "error": null })).into_response()
}

impl Asks {
    /// `is_good` is whether the server takes the right one still.
    async fn shop(&self, is_good: bool) -> Shop {
        let (asked, wrong) = (Arc::default(), Arc::default());
        let (count, bad): (Arc<AtomicUsize>, Arc<AtomicUsize>) =
            (Arc::clone(&asked), Arc::clone(&wrong));
        let (right, refuses) = (self.right, self.refuses);
        let answer = move |request: axum::extract::Request| async move {
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
            count.fetch_add(1, Ordering::SeqCst);
            let headers = parts.headers.values().map(|it| it.to_str().unwrap());
            let headers = headers.collect::<Vec<_>>().join("\n");
            let all = format!(
                "{}\n{headers}\n{}",
                parts.uri,
                String::from_utf8_lossy(&body)
            );
            let is_right = is_good && all.contains(right);
            if !is_right && bad.fetch_add(1, Ordering::SeqCst) < 5 {
                return refuses();
            }
            match is_right && bad.load(Ordering::SeqCst) < 5 {
                true => welcome(),
                false => status(423, "locked"),
            }
        };
        let app = App::with(axum::Router::new().fallback(answer)).await;
        Shop { app, asked, wrong }
    }

    /// Puts it in History with the right one or the wrong one, as it was answered.
    async fn captured(&self, shop: &Shop, is_right: bool) -> Uuid {
        let written = |text: &str| match is_right {
            true => text.to_string(),
            false => text.replace(self.right, self.wrong),
        };
        let line = written(self.line);
        let (method, path) = line.split_once(' ').unwrap();
        let (path, more) = path.split_once('\n').unwrap_or((path, ""));
        let mut headers = HeaderMap::new();
        if !self.kind.is_empty() {
            headers.insert("content-type", self.kind.parse().unwrap());
        }
        for line in more.lines() {
            let (name, value) = line.split_once(": ").unwrap();
            let name: axum::http::HeaderName = name.parse().unwrap();
            let value = value.replace("{host}", &shop.app.shop.to_string());
            headers.insert(name, value.parse().unwrap());
        }
        let answer = if is_right {
            welcome()
        } else {
            (self.refuses)()
        };
        let message = |headers: &HeaderMap, body: &[u8]| {
            MessageRecord::from_headers_and_body(headers, body, 1 << 16)
        };
        put(
            shop,
            method,
            path,
            message(&headers, written(self.body).as_bytes()),
            answer,
        )
        .await
    }
}

async fn put(shop: &Shop, method: &str, path: &str, asks: MessageRecord, its: Response) -> Uuid {
    let (its, body) = its.into_parts();
    let body: Bytes = axum::body::to_bytes(body, 1 << 16).await.unwrap();
    let record = TransactionRecord::http(
        Utc::now(),
        method.to_string(),
        "http".to_string(),
        shop.app.shop.to_string(),
        path.to_string(),
        Some(its.status.as_u16()),
        1,
        asks,
        Some(MessageRecord::from_headers_and_body(
            &its.headers,
            &body,
            1 << 16,
        )),
        Vec::new(),
        None,
        None,
    );
    let id = record.id;
    shop.app.session.store.insert(record).await;
    id
}

fn no(status_is: u16) -> Response {
    status(status_is, r#"{"error":"wrong one"}"#)
}

/// One for each place that it can stand in, and each way to say no.
fn of_an_account() -> Vec<Asks> {
    let asks = |what, line, kind, body, right, wrong, refuses| Asks {
        what,
        line,
        kind,
        body,
        right,
        wrong,
        refuses,
    };
    let pin = |what, refuses| {
        let body = r#"{"note":"rent","pin":"4711"}"#;
        asks(
            what,
            "POST /pay",
            JSON,
            body,
            r#""4711""#,
            r#""4712""#,
            refuses,
        )
    };
    let login = |what, line, refuses| {
        let body = "username=bob&password=good1";
        asks(what, line, FORM, body, "=good1", "=wrong", refuses)
    };
    vec![
        // Where it stands.
        asks(
            "a PIN as a number",
            "POST /pay/confirm",
            JSON,
            r#"{"note":"rent","pin":4711}"#,
            ":4711}",
            ":4712}",
            || no(401),
        ),
        asks(
            "a code as a number",
            "POST /session",
            JSON,
            r#"{"phone":"0100","otp":123456}"#,
            ":123456}",
            ":123457}",
            || no(400),
        ),
        asks(
            "a code of the path",
            "GET /otp/check/483920?lang=en",
            "",
            "",
            "/483920",
            "/483921",
            || no(422),
        ),
        asks(
            "a code by its path",
            "POST /otp/check",
            JSON,
            r#"{"phone":"0100","code":"48392"}"#,
            r#""48392""#,
            r#""48393""#,
            || no(422),
        ),
        asks(
            "a code beside a phone",
            "POST /signup/confirm",
            JSON,
            r#"{"phone":"0100","code":"483920"}"#,
            r#""483920""#,
            r#""483921""#,
            || no(400),
        ),
        asks(
            "Basic",
            "GET /reports?q=abc\nauthorization: Basic Ym9iOmdvb2Qx",
            "",
            "",
            "Ym9iOmdvb2Qx",
            "Ym9iOndyb25n",
            || no(401),
        ),
        asks(
            "Digest",
            "GET /reports?q=abc\nauthorization: Digest username=\"bob\", response=\"6629fae4\"",
            "",
            "",
            "6629fae4",
            "6629fae5",
            || no(401),
        ),
        asks(
            "a PIN in a header",
            "GET /reports?q=abc\nx-transaction-pin: 4711",
            "",
            "",
            "4711",
            "4712",
            || no(403),
        ),
        asks(
            "a password in a cookie",
            "GET /reports?q=abc\ncookie: lang=en; userpw=good1",
            "",
            "",
            "=good1",
            "=wrong",
            || no(403),
        ),
        asks(
            "a form in parts",
            "POST /session?lang=en",
            "multipart/form-data; boundary=x",
            "--x\r\ncontent-disposition: form-data; name=\"password\"\r\n\r\ngood1\r\n--x--\r\n",
            "good1",
            "wrong",
            || no(400),
        ),
        asks(
            "XML",
            "POST /soap?lang=en",
            "text/xml",
            "<Envelope><Login><User>bob</User><Password>good1</Password></Login></Envelope>",
            "good1",
            "wrong",
            || no(400),
        ),
        asks(
            "a sign-in in other words",
            "POST /user/login",
            JSON,
            r#"{"email":"bob@example.com","geheim":"sunshine"}"#,
            "sunshine",
            "sunshin3",
            || no(401),
        ),
        // How it is refused.
        pin("404", || no(404)),
        pin("a text", || status(200, "Wrong PIN, 4 attempts left")),
        pin("ok", || status(200, r#"{"ok":false}"#)),
        pin("success", || {
            status(200, r#"{"success":"false","data":null}"#)
        }),
        pin("an error", || {
            status(200, r#"{"data":null,"errors":[{"code":17}]}"#)
        }),
        pin("a code", || {
            status(
                200,
                r#"{"resultCode":"E001","resultMsg":"비밀번호가 일치하지 않습니다"}"#,
            )
        }),
        pin("a code inside", || {
            status(200, r#"{"header":{"status":"INVALID_PIN"},"body":{}}"#)
        }),
        login("its own address", "POST /login", || leads("/login?error=1")),
        login(
            "the page that it came from",
            "POST /login_check\nreferer: http://{host}/welcome",
            || leads("/welcome?again"),
        ),
        login("a page to sign in on", "POST /j_security_check", || {
            leads("/login.jsp")
        }),
        login(
            "an error in the address",
            "POST /member/loginProc.do",
            || leads("/?loginError=1"),
        ),
        login("the same form once more", "POST /session", || {
            page(
                "<form><input name=username><input name='password' type='password'></form>"
                    .to_string(),
            )
        }),
        login("a window that says so", "POST /member/loginProc.do", || {
            page("<script>alert('비밀번호가 틀립니다.');history.back();</script>".to_string())
        }),
        login(
            "a script that leads back",
            "POST /member/loginProc.do",
            || page("<script>location.href = '/member/login.do';</script>".to_string()),
        ),
    ]
}

#[tokio::test]
async fn what_was_refused_does_not_go_out_again() {
    let mut wrong = Vec::new();
    for asks in of_an_account() {
        let shop = asks.shop(true).await;
        let id = asks.captured(&shop, false).await;
        let answer = run(&shop.app, id, json!({ "can_change": true })).await;
        let sent = shop.asked.load(Ordering::SeqCst);
        let says_why = |why: &String| why.contains("a wrong one can lock an account.");
        if sent > 0 || !answer.as_ref().is_err_and(says_why) {
            wrong.push(format!("{}: {sent} sent: {answer:?}", asks.what));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// A code is good for one time, and a password can be another one since.
#[tokio::test]
async fn a_check_ends_with_the_first_refusal() {
    let mut wrong = Vec::new();
    for asks in of_an_account() {
        let shop = asks.shop(false).await;
        let id = asks.captured(&shop, true).await;
        let answer = run(&shop.app, id, json!({ "can_change": true })).await;
        // Of some there is no other value to check.
        let is_told = |it: &Value| it["says"].as_str().unwrap().starts_with("Stopped");
        let is_right = answer
            .as_ref()
            .map_or_else(|why| why.contains("no value to check"), is_told);
        let sent = shop.asked.load(Ordering::SeqCst);
        if sent > 1 || !is_right {
            wrong.push(format!("{}: {sent} sent: {answer:?}", asks.what));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// And the right one is checked to the end, with no wrong one but the first of a word
// under a name that nobody knows.
#[tokio::test]
async fn no_wrong_one_goes_out_again_and_again() {
    let mut told = Vec::new();
    let mut asks = of_an_account();
    let named = [
        "motdepasse",
        "mot_de_passe",
        "passe",
        "clave",
        "claveAcceso",
        "parola",
        "kennwort",
        "sifre",
        "haslo",
        "heslo",
        "wachtwoord",
        "katasandi",
        "matkhau",
        "패스워드",
        "upw",
        "txtpw",
        "cardpw",
        "curpw",
        "pword",
        "psswd",
        "credential",
        "accessCode",
        "validationCode",
        "vcode",
        "checkCode",
        "unlockCode",
        "mpin",
        "tpin",
        "pinno",
        "cvcode",
        "loginKey",
        "securityAnswer",
        "privKey",
        "ssh_key",
        "recoveryPhrase",
        "seedPhrase",
        "mnemonic",
        "licenseKey",
    ];
    for name in named {
        // A word, so that its name alone tells.
        let body = format!(r#"{{"email":"bob@example.com","{name}":"sunshine"}}"#);
        asks.push(Asks {
            what: name,
            line: "POST /session",
            kind: JSON,
            body: body.leak(),
            right: r#":"sunshine""#,
            wrong: "",
            refuses: || no(401),
        });
    }
    for asks in &asks {
        let shop = asks.shop(true).await;
        let id = asks.captured(&shop, true).await;
        let answer = run(&shop.app, id, json!({ "can_change": true })).await;
        let is_right = answer.as_ref().map_or_else(
            |why| why.contains("no value to check"),
            |it| !it["says"].as_str().unwrap().starts_with("Stopped"),
        );
        let bad = shop.wrong.load(Ordering::SeqCst);
        if bad > 0 || !is_right {
            told.push(format!("{}: {bad} wrong ones: {answer:?}", asks.what));
        }
    }
    assert!(told.is_empty(), "{}", told.join("\n"));
}

/// Each with a name that is on no list.
#[tokio::test]
async fn a_password_under_a_name_that_nobody_knows() {
    const LOCKS: &str = "the server refuses a wrong one";
    let ways: [(&str, fn() -> Response); 6] = [
        ("401", || no(401)),
        ("400", || no(400)),
        ("422", || no(422)),
        ("ok", || status(200, r#"{"ok":false}"#)),
        ("a page", || page("Your password is wrong".to_string())),
        ("back", || leads("/session/new?error=1")),
    ];
    for (what, refuses) in ways {
        for (value, most) in [
            ("s3cret", 0),
            ("p%ssw&rt", 0),
            ("qwrtzp", 0),
            ("sunshine", 1),
            ("48213", 1),
        ] {
            let body =
                json!({ "email": "bob@example.com", "geheimwoord": value, "city": "Berlin" });
            let right = format!(r#""geheimwoord":"{value}""#);
            let asks = Asks {
                what,
                line: "POST /session",
                kind: JSON,
                body: body.to_string().leak(),
                right: right.leak(),
                wrong: "",
                refuses,
            };
            let shop = asks.shop(true).await;
            let id = asks.captured(&shop, true).await;
            let answer = run(&shop.app, id, json!({ "can_change": true }))
                .await
                .unwrap();
            let bad = shop.wrong.load(Ordering::SeqCst);
            assert_eq!(bad, most, "{what}, {value}: {answer}");
            let values = answer["values"].as_array().unwrap();
            let its = values.iter().find(|it| it["name"] == "geheimwoord");
            let says = its.map(|it| it["says"].as_str().unwrap_or_default());
            assert_eq!(
                says,
                (most > 0).then_some(LOCKS),
                "{what}, {value}: {answer}"
            );
            // The rest is checked to the end.
            let city = values.iter().find(|it| it["name"] == "city").unwrap();
            assert_eq!(city["came"], "nothing", "{answer}");
        }
    }
}

// The page of a form says which field is the password, whatever its name is.
#[tokio::test]
async fn the_page_of_a_form_names_its_password() {
    const FORM_IS: &str = "<form action=/enter method=post><input name=\"nick\">\
                           <input class=big type=\"password\" name=\"word\"></form>";
    for (at, line, most) in [
        (
            "/welcome",
            "POST /enter\nreferer: http://{host}/welcome?a=1",
            0,
        ),
        ("/enter", "POST /enter", 0),
        // Another page says nothing of this one, and the first refusal ends it.
        ("/other", "POST /enter\nreferer: http://{host}/welcome", 1),
    ] {
        let asks = Asks {
            what: at,
            line,
            kind: FORM,
            body: "nick=bob&word=sunshine&city=Berlin",
            right: "word=sunshine&",
            wrong: "word=moonshine&",
            refuses: || no(400),
        };
        let shop = asks.shop(true).await;
        let nothing = MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 0);
        put(
            &shop,
            "GET",
            at,
            nothing,
            axum::response::Html(FORM_IS).into_response(),
        )
        .await;
        let id = asks.captured(&shop, true).await;
        let answer = run(&shop.app, id, json!({ "can_change": true }))
            .await
            .unwrap();
        assert_eq!(shop.wrong.load(Ordering::SeqCst), most, "{at}: {answer}");
        if most == 0 {
            let id = asks.captured(&shop, false).await;
            let answer = run(&shop.app, id, json!({ "can_change": true })).await;
            assert!(
                answer.unwrap_err().contains("would send its word again"),
                "{at}"
            );
        }
    }
}

// What an ordinary form has beside the name of a user is checked as ever.
#[test]
fn an_ordinary_form_keeps_its_values() {
    let names = |method: &str, body: Value| {
        let request = EditableRequest {
            scheme: "http".into(),
            host: "example.com".into(),
            method: method.into(),
            path: "/profile".into(),
            headers: vec![HeaderRecord {
                name: "content-type".into(),
                value: JSON.into(),
            }],
            body: body.to_string(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let found = inputs(&request, false, &HashSet::new());
        let names = |of: Vec<String>| of.join(" ");
        let tried = found.inputs.into_iter().map(|it| it.name).collect();
        (names(tried), names(found.left_out))
    };
    for body in [
        json!({ "email": "bob@example.com", "firstName": "Bob", "zip": "10115", "birthday": "1990-01-02" }),
        json!({ "email": "bob@example.com", "message": "Where is order A-1024?", "orderNumber": "A1024x" }),
        json!({ "userId": "bob", "sku": "TS4-red", "size": "XL42", "couponCode": "SAVE20" }),
        json!({ "username": "bob", "website": "https://example.com/~bob1", "timezone": "GMT+2" }),
        json!({ "email": "bob@example.com", "wish": "sunshine", "slogan": "Never 2 late" }),
        json!({ "phone": "010-1234-5678", "countryCode": "KR82", "ean": "4006381333931" }),
        json!({ "sku": "TS4-red", "ean": "ab12cd", "remarks": "p%ss" }),
    ] {
        let all = body.as_object().unwrap();
        let (tried, left_out) = names("POST", body.clone());
        assert_eq!(left_out, "", "{body}");
        assert_eq!(tried.split(' ').count(), all.len(), "{body}");
    }
    // A read checks nothing of an account by a name that nobody knows.
    let body = json!({ "email": "bob@example.com", "geheim": "s3cret" });
    assert_eq!(names("GET", body.clone()).1, "");
    assert_eq!(names("POST", body).1, "geheim");
}
