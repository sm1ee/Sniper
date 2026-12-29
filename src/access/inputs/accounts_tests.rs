use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Bytes;
use serde_json::json;

use super::{
    super::tests::{leads, page, run, status},
    *,
};
use crate::{
    access::tests::App,
    model::{HeaderRecord, MessageRecord},
};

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
    refuses: Refuses,
}

/// A server that knows the right one, and how often it was asked and got another one. It
/// locks at the third in a row, for good.
struct Shop {
    app: App,
    asked: Arc<AtomicUsize>,
    wrong: Arc<AtomicUsize>,
}

/// What it says to a wrong one as often as `left` says.
type Refuses = fn(left: usize) -> Response;

fn welcome() -> Response {
    Json(json!({ "ok": true, "user": { "name": "Bob" }, "error": null })).into_response()
}

impl Asks {
    /// `is_good` is whether the server takes the right one still.
    async fn shop(&self, is_good: bool) -> Shop {
        let (asked, wrong) = (Arc::default(), Arc::default());
        let (count, bad): (Arc<AtomicUsize>, Arc<AtomicUsize>) =
            (Arc::clone(&asked), Arc::clone(&wrong));
        let (right, refuses, in_a_row) = (self.right, self.refuses, Arc::new(AtomicUsize::new(0)));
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
            let is_locked = in_a_row.load(Ordering::SeqCst) >= 3;
            if is_good && all.contains(right) && !is_locked {
                in_a_row.store(0, Ordering::SeqCst);
                return welcome();
            }
            let left = 9_usize.saturating_sub(bad.fetch_add(1, Ordering::SeqCst));
            match in_a_row.fetch_add(1, Ordering::SeqCst) {
                0..3 => refuses(left),
                _ => status(423, "locked"),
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
            (self.refuses)(17)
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
            |_| no(401),
        ),
        asks(
            "a code as a number",
            "POST /session",
            JSON,
            r#"{"phone":"0100","otp":123456}"#,
            ":123456}",
            ":123457}",
            |_| no(400),
        ),
        asks(
            "a code of the path",
            "GET /otp/check/483920?lang=en",
            "",
            "",
            "/483920",
            "/483921",
            |_| no(422),
        ),
        asks(
            "a code by its path",
            "POST /otp/check",
            JSON,
            r#"{"phone":"0100","code":"48392"}"#,
            r#""48392""#,
            r#""48393""#,
            |_| no(422),
        ),
        asks(
            "a code beside a phone",
            "POST /signup/confirm",
            JSON,
            r#"{"phone":"0100","code":"483920"}"#,
            r#""483920""#,
            r#""483921""#,
            |_| no(400),
        ),
        asks(
            "Basic",
            "GET /reports?q=abc\nauthorization: Basic Ym9iOmdvb2Qx",
            "",
            "",
            "Ym9iOmdvb2Qx",
            "Ym9iOndyb25n",
            |_| no(401),
        ),
        asks(
            "Digest",
            "GET /reports?q=abc\nauthorization: Digest username=\"bob\", response=\"6629fae4\"",
            "",
            "",
            "6629fae4",
            "6629fae5",
            |_| no(401),
        ),
        asks(
            "a PIN in a header",
            "GET /reports?q=abc\nx-transaction-pin: 4711",
            "",
            "",
            "4711",
            "4712",
            |_| no(403),
        ),
        asks(
            "a password in a cookie",
            "GET /reports?q=abc\ncookie: lang=en; userpw=good1",
            "",
            "",
            "=good1",
            "=wrong",
            |_| no(403),
        ),
        asks(
            "a form in parts",
            "POST /session?lang=en",
            "multipart/form-data; boundary=x",
            "--x\r\ncontent-disposition: form-data; name=\"password\"\r\n\r\ngood1\r\n--x--\r\n",
            "good1",
            "wrong",
            |_| no(400),
        ),
        asks(
            "XML",
            "POST /soap?lang=en",
            "text/xml",
            "<Envelope><Login><User>bob</User><Password>good1</Password></Login></Envelope>",
            "good1",
            "wrong",
            |_| no(400),
        ),
        asks(
            "a sign-in in other words",
            "POST /user/login",
            JSON,
            r#"{"email":"bob@example.com","geheim":"sunshine"}"#,
            "sunshine",
            "sunshin3",
            |_| no(401),
        ),
        asks(
            "JSON in a form",
            "POST /pay.php",
            FORM,
            "json=%7B%22pin%22%3A%224711%22%7D&memo=rent",
            "4711",
            "4712",
            |_| no(400),
        ),
        asks(
            "JSON in JSON",
            "POST /queue",
            JSON,
            r#"{"payload":"{\"to\":\"Bob\",\"pin\":\"4711\"}","memo":"rent"}"#,
            "4711",
            "4712",
            |_| no(400),
        ),
        asks(
            "a list of names and values",
            "POST /forms/submit",
            JSON,
            r#"{"fields":[{"name":"user","value":"bob"},{"name":"password","value":"good1"}]}"#,
            "good1",
            "wrong",
            |_| no(400),
        ),
        asks(
            "the same in a form",
            "POST /forms/submit",
            FORM,
            "f[0][name]=user&f[0][value]=bob&f[1][name]=password&f[1][value]=good1&form=enter",
            "=good1",
            "=wrong",
            |_| no(400),
        ),
        asks(
            "u and p",
            "GET /rest/list.view?u=bob&p=sesame&c=web",
            "",
            "",
            "p=sesame",
            "p=sesam3",
            |_| status(200, "<answer status=\"failed\" version=\"1.16.1\"/>"),
        ),
        asks(
            "a method that signs in",
            "POST /json",
            JSON,
            r#"{"method":"auth.login","params":["deluge"],"id":1}"#,
            "deluge",
            "delug3",
            |_| status(200, r#"{"id":1,"result":false,"error":null}"#),
        ),
        asks(
            "an operation of GraphQL",
            "POST /graphql",
            JSON,
            r#"{"query":"mutation { login(user: \"bob\", password: \"good1\") { id } }","variables":{"lang":"en"}}"#,
            "good1",
            "wrong",
            |_| {
                status(
                    200,
                    r#"{"errors":[{"message":"no"}],"data":{"login":null}}"#,
                )
            },
        ),
        asks(
            "an answer to a question",
            "POST /security-question",
            JSON,
            r#"{"question":"pet","answer":"fluffy"}"#,
            "fluffy",
            "fluff",
            |_| no(400),
        ),
        asks(
            "a user and what a password makes",
            "GET /login_sid.lua?version=2&username=bob&response=9b1f33a2-6d8a0f2c",
            "",
            "",
            "6d8a0f2c",
            "6d8a0f21",
            |_| {
                status(
                    200,
                    "<SessionInfo><SID>0000</SID><Challenge>9b1f33a2</Challenge></SessionInfo>",
                )
            },
        ),
        // How it is refused.
        pin("404", |_| no(404)),
        // In words of any language, and with a number that is another one each time.
        pin("a text", |left| {
            status(200, &format!("Wrong PIN, {left} attempts left"))
        }),
        pin("a text in JSON", |left| {
            let left = format!("密码有误，还可以尝试{left}次");
            Json(json!({ "code": 1001, "msg": left, "data": null })).into_response()
        }),
        pin("no text", |_| status(200, r#"{"d":false}"#)),
        pin("a bare 0", |_| status(200, "0")),
        pin("a long page", |left| {
            let links = "<a href=/c/1>Department number 1</a> ".repeat(60);
            page(format!(
                "{links}<p>That isn't right. {left} tries left.</p>"
            ))
        }),
        pin("a step back", |_| leads("/pay/step2")),
        pin("an id and a time", |_| {
            let id = Uuid::new_v4();
            Json(json!({ "ok": false, "trace": id, "at": Utc::now() })).into_response()
        }),
        pin("ok", |_| status(200, r#"{"ok":false}"#)),
        pin("success", |_| {
            status(200, r#"{"success":"false","data":null}"#)
        }),
        pin("an error", |_| {
            status(200, r#"{"data":null,"errors":[{"code":17}]}"#)
        }),
        pin("a code", |_| {
            status(
                200,
                r#"{"resultCode":"E001","resultMsg":"비밀번호가 일치하지 않습니다"}"#,
            )
        }),
        pin("a code inside", |_| {
            status(200, r#"{"header":{"status":"INVALID_PIN"},"body":{}}"#)
        }),
        login("its own address", "POST /login", |_| {
            leads("/login?error=1")
        }),
        login(
            "the page that it came from",
            "POST /login_check\nreferer: http://{host}/welcome",
            |_| leads("/welcome?again"),
        ),
        login("a page to sign in on", "POST /j_security_check", |_| {
            leads("/login.jsp")
        }),
        login(
            "an error in the address",
            "POST /member/loginProc.do",
            |_| leads("/?loginError=1"),
        ),
        login("the same form once more", "POST /session", |_| {
            page(
                "<form><input name=username><input name='password' type='password'></form>"
                    .to_string(),
            )
        }),
        login("a window that says so", "POST /member/loginProc.do", |_| {
            page("<script>alert('비밀번호가 틀립니다.');history.back();</script>".to_string())
        }),
        login(
            "a script that leads back",
            "POST /member/loginProc.do",
            |_| page("<script>location.href = '/member/login.do';</script>".to_string()),
        ),
    ]
}

/// What a check says to each, with how many arrived and how many of these were wrong ones.
async fn all_of(
    of: Vec<Asks>,
    is_good: bool,
    is_right: bool,
    is_as_it_should: fn(&Result<Value, String>, usize, usize) -> bool,
) {
    let mut told = Vec::new();
    for asks in of {
        let shop = asks.shop(is_good).await;
        let id = asks.captured(&shop, is_right).await;
        let answer = run(&shop.app, id, json!({ "can_change": true })).await;
        let [sent, wrong] = [&shop.asked, &shop.wrong].map(|it| it.load(Ordering::SeqCst));
        if !is_as_it_should(&answer, sent, wrong) {
            told.push(format!(
                "{}: {sent} sent, {wrong} wrong: {answer:?}",
                asks.what
            ));
        }
    }
    assert!(told.is_empty(), "{}", told.join("\n"));
}

// The status says it, or that a wrong one gets the same answer.
#[tokio::test]
async fn a_captured_refusal_costs_one_wrong_one_at_most() {
    all_of(
        of_an_account(),
        true,
        false,
        |answer, sent, _| match answer {
            Err(why) => {
                let is_told = ["a wrong one can lock an account.", "no value to check"];
                sent == 0 && is_told.iter().any(|it| why.contains(it))
            }
            Ok(it) => {
                let says = it["says"].as_str().unwrap();
                // A password can have been set by it, so the right one comes behind.
                let most = if says.contains("assword") { 2 } else { 1 };
                says.contains(" gets the same answer, so nothing else goes out") && sent <= most
            }
        },
    )
    .await;
}

// A code is good for one time, and a password can be another one since.
#[tokio::test]
async fn one_that_is_used_up_goes_out_once() {
    all_of(
        of_an_account(),
        false,
        true,
        |answer, sent, _| match answer {
            Err(why) => sent == 0 && why.contains("no value to check"),
            Ok(it) => sent <= 2 && it["says"].as_str().unwrap().starts_with("Stopped: "),
        },
    )
    .await;
}

// And with the right one all is checked, for the price of one wrong one.
#[tokio::test]
async fn the_right_one_is_checked_to_the_end() {
    let mut all = of_an_account();
    let named = "motdepasse mot_de_passe passe clave claveAcceso parola kennwort sifre haslo \
                 heslo wachtwoord katasandi matkhau 패스워드 upw txtpw cardpw curpw pword psswd \
                 credential accessCode validationCode vcode checkCode unlockCode mpin tpin pinno \
                 cvcode loginKey securityAnswer privKey ssh_key recoveryPhrase seedPhrase \
                 mnemonic licenseKey tan mtan tancode yzm smsotp otpvalue userotp onayKodu \
                 認証番号 验证码 card_cvn x_card_code csc last4 geheimwort";
    for name in named.split_whitespace() {
        // A word, so that its name alone tells.
        let body = format!(r#"{{"email":"bob@example.com","{name}":"sunshine"}}"#);
        all.push(Asks {
            what: name,
            line: "POST /session",
            kind: JSON,
            body: body.leak(),
            right: r#":"sunshine""#,
            wrong: "",
            refuses: |_| no(401),
        });
    }
    all_of(all, true, true, |answer, _, wrong| match answer {
        Err(why) => wrong == 0 && why.contains("no value to check"),
        Ok(it) => wrong <= 1 && !it["says"].as_str().unwrap().starts_with("Stopped"),
    })
    .await;
}

// Under a name that nobody knows it is tried, and no server gets three in a row.
#[tokio::test]
async fn a_password_under_a_name_that_nobody_knows() {
    let ways: [(&str, Refuses); 6] = [
        ("401", |_| no(401)),
        ("400", |_| no(400)),
        ("422", |_| no(422)),
        ("ok", |_| status(200, r#"{"ok":false}"#)),
        ("a page", |_| page("Your password is wrong".to_string())),
        ("back", |_| leads("/session/new?error=1")),
    ];
    let of = ways.map(|(what, refuses)| Asks {
        what,
        line: "POST /session",
        kind: JSON,
        body: r#"{"email":"bob@example.com","geheimwoord":"s3cret","city":"Berlin"}"#,
        right: r#""geheimwoord":"s3cret""#,
        wrong: "",
        refuses,
    });
    all_of(of.into(), true, true, |answer, sent, wrong| {
        // One that waits for the third gets the right one before it.
        let is_checked = answer
            .as_ref()
            .is_ok_and(|it| it["says"] == "Nothing reacted.");
        is_checked && wrong > 2 && wrong * 2 < sent
    })
    .await;
}

// The page of a form says which field is the password, whatever its name is.
#[tokio::test]
async fn the_page_of_a_form_names_its_password() {
    const FORM_IS: &str = "<form action=/enter method=post><input name=\"nick\">\
                           <input class=big type=\"password\" name=\"word\"></form>";
    for (at, line, is_named) in [
        (
            "/welcome",
            "POST /enter\nreferer: http://{host}/welcome?a=1",
            true,
        ),
        ("/enter", "POST /enter", true),
        // Another page says nothing of this one.
        (
            "/other",
            "POST /enter\nreferer: http://{host}/welcome",
            false,
        ),
    ] {
        let asks = Asks {
            what: at,
            line,
            kind: FORM,
            body: "nick=bob&word=sunshine&city=Berlin",
            right: "word=sunshine&",
            wrong: "word=moonshine&",
            refuses: |_| no(400),
        };
        let shop = asks.shop(true).await;
        let nothing = MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 0);
        let form = axum::response::Html(FORM_IS).into_response();
        put(&shop, "GET", at, nothing, form).await;
        // Of one that no page and no name tells of, nobody can know that it was refused.
        for is_right in [Some(true), is_named.then_some(false)]
            .into_iter()
            .flatten()
        {
            let id = asks.captured(&shop, is_right).await;
            let answer = run(&shop.app, id, json!({ "can_change": true })).await;
            let says = answer.unwrap()["says"].to_string();
            let its = match (is_named, is_right) {
                (true, true) => "Not tried: word.",
                (true, false) => "a wrong word gets the same answer",
                (false, _) => "Nothing reacted.",
            };
            assert!(says.contains(its), "{at}: {is_right}: {says}");
        }
    }
}

fn values(method: &str, body: &Value) -> Values {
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
    inputs(&request, false, &HashSet::new())
}

// What an ordinary form has beside the name of a user is checked as ever.
#[test]
fn an_ordinary_form_keeps_its_values() {
    let names = |method: &str, body: Value| {
        let found = values(method, &body);
        let names = |of: Vec<String>| of.join(" ");
        let tried = found.inputs.into_iter().map(|it| it.name).collect();
        (names(tried), names(found.left_out))
    };
    for body in [
        json!({ "email": "bob@example.com", "firstName": "Bob", "zip": "10115", "birthday": "1990-01-02" }),
        json!({ "email": "bob@example.com", "message": "Where is order A-1024?", "orderNumber": "10244" }),
        json!({ "userId": "bob", "sku": "TS4-red", "size": "XL42", "voucher": "SAVE20" }),
        json!({ "username": "bob", "website": "https://example.com/~bob1", "timezone": "GMT+2" }),
        json!({ "email": "bob@example.com", "message": "Where is order A-1024?", "orderNumber": "A1024x" }),
        json!({ "userId": "bob", "sku": "TS4-red", "size": "XL42", "couponCode": "SAVE20" }),
        json!({ "email": "bob@example.com", "wish": "sunshine", "slogan": "Never 2 late" }),
        json!({ "sku": "TS4-red", "ean": "ab12cd", "remarks": "p%ss" }),
        json!({ "email": "bob@example.com", "plate": "BAB1234", "flight": "LH1234", "vatId": "DE123456789" }),
        json!({ "phone": "010-1234-5678", "countryCode": "KR82", "ean": "4006381333931" }),
        json!({ "email": "bob@example.com", "passport": "C01X00T47", "zipCode": "K1A0B1", "amount": "1500" }),
    ] {
        let all = body.as_object().unwrap();
        let (tried, left_out) = names("POST", body.clone());
        assert_eq!(left_out, "", "{body}");
        assert_eq!(tried.split(' ').count(), all.len(), "{body}");
    }
    // A number that can be a code is one in a write, and is named.
    let body = json!({ "zlecenie": "A-1024", "kod": "483920", "parcel": "4711" });
    assert_eq!(names("GET", body.clone()).1, "");
    assert_eq!(names("POST", body).1, "kod parcel");
    // In a sign-in nothing but the user is tried.
    let body = json!({ "action": "login", "email": "bob@example.com", "geheim": "s3cret" });
    assert_eq!(names("POST", body).1, "action geheim");
}

// A wrong one goes out of what is a secret for sure: whatever else is wrong gets the
// captured answer too, and that would end the check. A long list has not a request for each.
#[test]
fn a_wrong_one_goes_out_of_a_secret_alone() {
    let controls = |body: Value| {
        let found = values("POST", &body);
        let wrong = wrong_ones(&found.secrets).map(|it| it.split(':').next().unwrap().to_string());
        (wrong.collect::<Vec<_>>().join(" "), found.secrets.len())
    };
    let inner = json!({ "pin": "4711" }).to_string();
    for (body, its) in [
        (json!({ "pin": 4711, "memo": "rent" }), "pin"),
        (json!({ "phone": "010", "code": "483920" }), "code"),
        (json!({ "deptCode": "4711", "parcel": "4711" }), ""),
        (json!({ "apiKey": "ab12", "license_key": "cd34" }), ""),
        (json!({ "otpRequired": true, "password": "" }), ""),
        (
            json!({ "current_password": "a1", "password": "b2" }),
            "current_password",
        ),
        (
            json!({ "password": "a1", "new_password": "b2" }),
            "password",
        ),
        (
            json!({ "password": "a1", "again": "a1", "password2": "a1" }),
            "",
        ),
        (json!({ "a": { "b": inner } }), "pin"),
        (json!({ "pin": "1", "otp": "2", "cvv": "3" }), "cvv otp"),
    ] {
        assert_eq!(controls(body.clone()).0, its, "{body}");
    }
    let users: Vec<_> = (0..9000)
        .map(|it| json!({ "password": it.to_string() }))
        .collect();
    let list = json!({ "all": users }).to_string();
    assert!(controls(json!({ "users": users })).1 <= MOST_VALUES + 1);
    assert!(controls(json!({ "file": list })).1 <= MOST_VALUES + 1);
}

/// The control has to get past what looks at the form of a value.
#[test]
fn a_wrong_one_looks_like_the_right_one() {
    for (right, wrong) in [
        ("4711", "4712"),
        ("4719", "4710"),
        ("s3cret!", "s3creu!"),
        ("9b1f", "9b1e"),
        ("ZZ", "ZY"),
        ("암호", "암호1"),
    ] {
        assert_eq!(wrong_one(right), wrong);
    }
}
