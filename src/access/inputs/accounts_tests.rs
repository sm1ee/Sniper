use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{body::Bytes, extract::Query};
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
            "XML that says who signs the message",
            "POST /soap",
            "text/xml",
            "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Header><w:Security xmlns:w=\"urn:w\">\
             <w:Username>bob</w:Username><w:Password>good1</w:Password></w:Security></s:Header>\
             <s:Body><GetPrice><item>shoe</item></GetPrice></s:Body></s:Envelope>",
            "good1",
            "wrong",
            |_| no(400),
        ),
        asks(
            "XML that names its values",
            "POST /rpc",
            "application/xml",
            "<call><param name=\"pin\">4711</param><param name=\"to\" value=\"Ada\"/><member><name>memo</name><value>rent</value></member></call>",
            ">4711<",
            ">4712<",
            |_| no(400),
        ),
        asks(
            "a sign-in in XML in other words",
            "POST /soap",
            "application/soap+xml",
            "<LoginRequest><email>bob@example.com</email><geheim><![CDATA[sunshine]]></geheim></LoginRequest>",
            "sunshine",
            "sunshin3",
            |_| no(401),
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
            "a sign-in in other words, with more beside it",
            "POST /user/login",
            FORM,
            "email=bob%40example.com&geheim=sunshine&sprog=da",
            "sunshine",
            "sunshin3",
            |_| no(400),
        ),
        asks(
            "a PIN in other words beside a user",
            "POST /api/session",
            JSON,
            r#"{"user":"bob","nip":"4711","q":"abc"}"#,
            "4711",
            "4712",
            |_| no(400),
        ),
        asks(
            "a PIN of a sign-in in other words",
            "POST /user/login",
            JSON,
            r#"{"user":"bob","nip":4711,"lang":"pl"}"#,
            "4711",
            "4712",
            |_| no(400),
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
        // `p` is what the query gives it to.
        asks(
            "a variable of GraphQL",
            "POST /graphql",
            JSON,
            r#"{"query":"mutation($u: String!, $p: String!) { login(email: $u, password: $p) { id } }","variables":{"u":"bob@example.com","p":"good1"}}"#,
            r#""good1""#,
            r#""wrong""#,
            |_| no(400),
        ),
        asks(
            "a number in a field of an input of GraphQL",
            "POST /graphql",
            JSON,
            r#"{"query":"mutation($n: Int, $m: String) { pay(input: {pin: $n, memo: $m}) { id } }","variables":{"n":4711,"m":"rent"}}"#,
            ":4711",
            ":4712",
            |_| no(400),
        ),
        asks(
            "a field of an object in a variable of GraphQL",
            "POST /graphql",
            JSON,
            r#"{"query":"mutation($i: In, $p: Raw) { login(input: $i, password: $p) { id } }","variables":{"i":{"email":"bob"},"p":{"raw":"good1"}}}"#,
            r#""good1""#,
            r#""wrong""#,
            |_| no(400),
        ),
        asks(
            "a batch of GraphQL",
            "POST /graphql",
            JSON,
            r#"[{"query":"query($n: String) { shoes(name: $n) { id } }","variables":{"n":"Ada"}},{"query":"mutation($c: String) { enter(otp: $c) { id } }","variables":{"c":"good1"}}]"#,
            r#""good1""#,
            r#""wrong""#,
            |_| no(400),
        ),
        asks(
            "variables of GraphQL as a text",
            "POST /shops/42/graphql",
            JSON,
            r#"{"query":"mutation($p: String!) { login(password: $p) { id } }","variables":"{\"p\":\"good1\"}"}"#,
            r#"\"good1\""#,
            r#"\"wrong\""#,
            |_| no(400),
        ),
        asks(
            "variables of GraphQL in a form",
            "POST /graphql",
            FORM,
            "query=mutation(%24p%3AString)%7Blogin(password%3A%24p)%7Bid%7D%7D&variables=%7B%22p%22%3A%22good1%22%7D&lang=en",
            "%22good1%22",
            "%22wrong%22",
            |_| no(400),
        ),
        asks(
            "variables of GraphQL in an address",
            "GET /shops/42/graphql?query=query(%24p%3AString)%7Bbox(pin%3A%24p)%7Bid%7D%7D&variables=%7B%22p%22%3A%22good1%22%7D",
            "",
            "",
            "%22good1%22",
            "%22wrong%22",
            |_| no(400),
        ),
        asks(
            "a query of GraphQL in the address, and its variables in the body",
            "POST /graphql?query=mutation(%24p%3AString)%7Blogin(password%3A%24p)%7Bid%7D%7D",
            JSON,
            r#"{"variables":{"p":"good1"},"lang":"en"}"#,
            r#""good1""#,
            r#""wrong""#,
            |_| no(400),
        ),
        asks(
            "a query of GraphQL that is all of the body",
            "POST /shops/42/graphql?variables=%7B%22p%22%3A%22good1%22%7D",
            "application/graphql",
            "mutation($p: String) { login(password: $p) { id } }",
            "%22good1%22",
            "%22wrong%22",
            |_| no(400),
        ),
        asks(
            "a password that a query of GraphQL has for its variable",
            "POST /graphql",
            JSON,
            r#"{"query":"mutation($m: String, $p: String = \"good1\") { login(email: $m, password: $p) { id } }","variables":{"m":"bob"}}"#,
            "good1",
            "wrong",
            |_| no(400),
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

// What is captured can name a thing or set what it names: another number cancels
// somebody else's order, and another PIN is the one of the door from then on.
#[tokio::test]
async fn nothing_goes_out_with_another_one_than_the_captured() {
    let mut all = of_an_account();
    let named = "motdepasse mot_de_passe passe clave claveAcceso parola kennwort sifre haslo \
                 heslo wachtwoord katasandi matkhau 패스워드 upw txtpw cardpw curpw pword psswd \
                 credential accessCode validationCode vcode checkCode unlockCode mpin tpin pinno \
                 cvcode loginKey securityAnswer privKey ssh_key recoveryPhrase seedPhrase \
                 mnemonic licenseKey tan mtan tancode yzm smsotp otpvalue userotp onayKodu \
                 認証番号 验证码 card_cvn x_card_code csc last4 geheimwort authNo CardCode certNo \
                 confirmationNumber passhash";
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
        Ok(it) => wrong == 0 && !it["says"].as_str().unwrap().starts_with("Stopped"),
    })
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
            Ok(it) => sent == 1 && it["says"].as_str().unwrap().starts_with("Stopped: "),
        },
    )
    .await;
}

// One that was refused already goes out no more where the status says so, and once where
// a count does. Where neither tells, the person was told that the account can lock.
#[tokio::test]
async fn a_captured_refusal_goes_out_once_at_most() {
    let counts: [Refuses; 3] = [
        |left| {
            status(
                200,
                &format!(r#"{{"result":"FAIL","failCount":{}}}"#, 20 - left),
            )
        },
        |left| {
            status(
                200,
                &format!(r#"{{"errors":{{"password":["Wrong password, {left} left."]}}}}"#),
            )
        },
        |left| {
            let token = Uuid::new_v4().simple();
            page(format!(
                "<input name=_csrf value={token}><p>Wrong password ({left}/20)</p>"
            ))
        },
    ];
    let of = counts.map(|refuses| Asks {
        what: "a count",
        line: "POST /member/loginProc",
        kind: FORM,
        body: "username=bob&password=good1",
        right: "=good1",
        wrong: "=wrong",
        refuses,
    });
    all_of(of.into(), true, false, |answer, sent, _| {
        let its = answer.as_ref().unwrap();
        sent == 1 && its["says"] == "Stopped: the request as it is gets another answer now."
    })
    .await;
    let by_status = |it: &Asks| matches!((it.refuses)(9).status().as_u16(), 400..=499);
    let of = of_an_account().into_iter().filter(by_status).collect();
    all_of(of, true, false, |answer, sent, _| {
        sent == 0
            && answer
                .as_ref()
                .unwrap_err()
                .contains("a wrong one can lock an account.")
    })
    .await;
}

// What the person says yes to, and how often it is true.
#[tokio::test]
async fn a_request_with_a_password_or_a_code_needs_a_yes() {
    for (line, kind, body, names) in [
        ("GET /export?q=abc&pin=4711", "", "", Some("pin")),
        (
            "GET /reports?q=abc\nauthorization: Basic Ym9iOmdvb2Qx",
            "",
            "",
            Some("authorization"),
        ),
        (
            "POST /user/login",
            FORM,
            "username=bob&password=good1&otp=483920",
            Some("password, otp"),
        ),
        (
            "GET /shops/42/graphql?query=query(%24p%3AString)%7Bbox(pin%3A%24p)%7Bid%7D%7D&variables=%7B%22p%22%3A%22good1%22%7D",
            "",
            "",
            Some("variables.p"),
        ),
        (
            "POST /graphql",
            JSON,
            r#"{"query":"mutation($m: ID, $p: String) { login(email: $m, password: $p) { id } }","variables":{"m":"bob","p":"good1"}}"#,
            Some("variables.p"),
        ),
        (
            "POST /graphql",
            JSON,
            r#"{"document":"mutation($m: ID, $p: String) { login(email: $m, password: $p) { id } }","variables":{"m":"bob","p":"good1"}}"#,
            Some("variables.p"),
        ),
        ("GET /reports?q=abc&api_key=ab12cd34", "", "", None),
        ("GET /reports?q=abc", "", "", None),
    ] {
        let asks = Asks {
            what: "",
            line,
            kind,
            body,
            right: "",
            wrong: "",
            refuses: |_| no(401),
        };
        let shop = asks.shop(true).await;
        let id = asks.captured(&shop, true).await;
        let plan = run(&shop.app, id, json!({ "preview": true }))
            .await
            .unwrap();
        assert_eq!(plan["can_lock"], names.is_some(), "{line}: {plan}");
        let no_yes = run(&shop.app, id, json!({ "can_lock": false })).await;
        let Some(names) = names else {
            assert!(no_yes.is_ok(), "{line}: {no_yes:?}");
            continue;
        };
        let (says, sends) = (plan["tries"].to_string(), &plan["planned"]);
        let begins = format!(
            "This request has a password ({names}). It goes out up to {sends} times, up to "
        );
        let ends = " of them with the captured values: if the password is wrong by now, the account can lock.";
        assert!(
            says.contains(&begins) && says.contains(ends),
            "{line}: {says}"
        );
        // Another name is a failed sign-in, whatever the password is.
        let fails = "The others are failed sign-ins: a server that counts them for your address \
                     can lock that out, even with the right password.";
        assert_eq!(
            says.contains(fails),
            line.contains("login"),
            "{line}: {says}"
        );
        // In a POST the other sentence stands before it, and one yes covers both.
        let why = no_yes.unwrap_err();
        assert!(
            why.ends_with("Confirm that it goes out again and again."),
            "{why}"
        );
        assert!(why.contains(&begins), "{why}");
        assert_eq!(why.contains("POST can change"), !body.is_empty(), "{why}");
        assert_eq!(shop.asked.load(Ordering::SeqCst), 0, "{line}");
        let yes = if body.is_empty() {
            "can_lock"
        } else {
            "can_change"
        };
        let answer = run(&shop.app, id, json!({ "can_lock": false, yes: true })).await;
        assert!(answer.is_ok(), "{line}: {answer:?}");
        // As often as was said, with the captured values and in all.
        let said = says.split_once("times, up to ").unwrap().1;
        let said: usize = said.split(' ').next().unwrap().parse().unwrap();
        let rows = shop.app.session.store.snapshot(None).await;
        let captured = rows.iter().find(|it| it.id == id).unwrap();
        let is_as_it_is = |it: &&TransactionRecord| {
            it.path == captured.path && it.request.body_bytes() == captured.request.body_bytes()
        };
        let as_it_is = rows.iter().filter(is_as_it_is).count() - 1;
        assert!(
            (1..=said).contains(&as_it_is),
            "{line}: {as_it_is} of {said}"
        );
    }
}

// What Basic signs in is mostly data, which goes on since it was captured.
#[tokio::test]
async fn behind_basic_the_status_tells_whether_it_is_right_still() {
    let answers = Arc::new(AtomicUsize::new(0));
    let answer = move |request: axum::extract::Request| async move {
        let count = answers.fetch_add(1, Ordering::SeqCst);
        if request.headers()["authorization"] != "Basic Ym9iOmdvb2Qx" {
            return no(401);
        }
        let path = request.uri().to_string().replace("%27", "'");
        match path.replace("''", "").contains('\'') {
            true => status(500, "Oops"),
            false => Json(json!({ "queues": ["orders"], "messages": count })).into_response(),
        }
    };
    for (key, says) in [
        ("Ym9iOmdvb2Qx", "1 of 1 value reacted."),
        ("Ym9iOndyb25n", "Stopped: Looks signed out."),
    ] {
        let app = App::with(axum::Router::new().fallback(answer.clone())).await;
        let (asked, wrong) = Default::default();
        let shop = Shop { app, asked, wrong };
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Basic {key}").parse().unwrap());
        let asks = MessageRecord::from_headers_and_body(&headers, &[], 0);
        let its = Json(json!({ "queues": ["orders"], "messages": 90 })).into_response();
        let id = put(&shop, "GET", "/queues?name=orders", asks, its).await;
        let answer = run(&shop.app, id, json!({})).await.unwrap();
        assert_eq!(answer["says"], says, "{answer}");
    }
    // The form of a router can have the same in a field.
    let body = json!({ "do": "login", "login_authorization": "Ym9iOmdvb2Qx" });
    assert!(has_to_come_again(&values("POST", &body).secrets));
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
        put(&shop, "GET", at, nothing.clone(), form).await;
        // The answers to the form itself are pages of its address too.
        for _ in 0..5 {
            let moved = page("<input name=q>Moved".to_string());
            put(&shop, "POST", "/enter", nothing.clone(), moved).await;
        }
        let id = asks.captured(&shop, true).await;
        // For a file with many requests, all pages are read at once.
        let session = shop.app.state.session().await;
        let request = session.store.get(id).await.unwrap();
        let fields = PasswordFields::of(&session, &[id]).await.of_one(&request);
        assert_eq!(fields, password_fields(&session, &request).await);
        assert_eq!(fields.contains("word"), is_named, "{at}");
        let answer = run(&shop.app, id, json!({ "can_change": true })).await;
        let says = answer.unwrap()["says"].to_string();
        let its = if is_named {
            "Not tried: word."
        } else {
            "Nothing reacted."
        };
        assert!(says.contains(its), "{at}: {says}");
    }
}

// Only the page, or the place, tells that it is a password: no name does.
#[tokio::test]
async fn a_password_that_no_name_tells_stands_in_no_finding_and_no_report() {
    const FORM_IS: &str = "<form><input name=q><input type=password name=word></form>";
    for (line, kind, body, kept, error) in [
        (
            "GET /export?q=abc&word=P%40ss!word&n=x",
            "",
            "",
            "&word=[hidden]&n=x",
            "right syntax to use near 'P@ss!word'' at line 1",
        ),
        (
            "POST /enter",
            FORM,
            "q=abc&word=P%40ss!word&n=x",
            "&word=[hidden]&n=x",
            r#"{"error":"INSERT INTO users VALUES ('abc'','P@ss!word','x')"}"#,
        ),
        (
            "POST /enter",
            JSON,
            r#"{"q":"abc","word":"P@\"ss!word","n":"x"}"#,
            r#","word":"[hidden]","n":"x"#,
            r#"{"sql":"word = \u0027P@\"ss!word\u0027"}"#,
        ),
        // As PHP writes it.
        (
            "POST /enter",
            JSON,
            r#"{"q":"abc","word":"gr\u00fc\/ss!word","n":"x"}"#,
            r#","word":"[hidden]","n":"x"#,
            r#"{"sql":"word = 'gr\u00fc\/ss!word'"}"#,
        ),
    ] {
        let answer = move |uri: axum::http::Uri, body: Bytes| async move {
            let all = format!("{uri} {}", String::from_utf8_lossy(&body)).replace("%27", "'");
            match all.replace("''", "").contains('\'') {
                true => status(500, error),
                false => welcome(),
            }
        };
        let app = App::with(axum::Router::new().fallback(answer)).await;
        let (asked, wrong) = Default::default();
        let shop = Shop { app, asked, wrong };
        let asks = Asks {
            what: "",
            line,
            kind,
            body,
            right: "",
            wrong: "",
            refuses: |_| no(400),
        };
        let nothing = MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 0);
        let form = axum::response::Html(FORM_IS).into_response();
        let at = line.split([' ', '?']).nth(1).unwrap();
        put(&shop, "GET", at, nothing, form).await;
        let id = asks.captured(&shop, true).await;
        let yes = json!({ "can_change": true });
        run(&shop.app, id, yes.clone()).await.unwrap();
        run(&shop.app, id, yes).await.unwrap();
        let found = shop.app.session.scanner.snapshot(None).await;
        let found: Vec<_> = found.iter().filter(|it| it.category == INPUTS).collect();
        let names: Vec<_> = found.iter().map(|it| &*it.title).collect();
        assert_eq!(names.len(), 2, "{line}: {names:?}");
        for finding in found {
            let query =
                json!({ "session_id": shop.app.session.id(), "ids": finding.id.to_string() });
            let query = serde_json::from_value(query).unwrap();
            let report = crate::report::report(State(Arc::clone(&shop.app.state)), Query(query));
            let report = axum::body::to_bytes(report.await.into_body(), 1 << 20).await;
            let report: String = serde_json::from_slice(&report.unwrap()).unwrap();
            let all = serde_json::to_string(finding).unwrap() + &report;
            assert!(!all.contains("ss!word"), "{line}: {all}");
            assert!(finding.evidence.contains(HIDDEN), "{line}: {all}");
            assert!(report.contains(kept), "{line}: {report}");
            assert!(
                report.contains("replaced with `[hidden]`"),
                "{line}: {report}"
            );
        }
    }
}

fn at_all() -> EditableRequest {
    EditableRequest {
        scheme: "http".into(),
        host: "example.com".into(),
        method: "POST".into(),
        path: "/profile".into(),
        headers: vec![HeaderRecord {
            name: "content-type".into(),
            value: JSON.into(),
        }],
        body: String::new(),
        body_encoding: BodyEncoding::Utf8,
        preview_truncated: false,
    }
}

fn values(method: &str, body: &Value) -> Values {
    let request = EditableRequest {
        method: method.into(),
        body: body.to_string(),
        ..at_all()
    };
    inputs(&request, false, &HashSet::new())
}

/// Where a request has the hash of a query alone, or where the query has no such variable.
#[test]
fn a_variable_that_no_query_gives_to_anything_is_told() {
    let extensions = json!({ "persistedQuery": { "version": 1, "sha256Hash": "ab12" } });
    let variables = json!({ "m": "bob", "p": "sunshine", "password": "good1" });
    let hash = json!({ "extensions": extensions, "variables": variables });
    let query = "mutation($m: ID) { enter(name: $m) { id } }";
    let text = json!({ "query": query, "variables": { "m": "bob", "p": "sunshine" } });
    for (body, is_graphql, tried, unnamed) in [
        (
            &hash,
            true,
            "variables.m variables.p",
            "variables.m variables.p",
        ),
        (&text, true, "variables.m variables.p", "variables.p"),
        // Nobody says that this one is GraphQL.
        (
            &json!({ "variables": { "m": "bob" } }),
            false,
            "variables.m",
            "",
        ),
    ] {
        let request = EditableRequest {
            body: body.to_string(),
            ..at_all()
        };
        let found = inputs(&request, is_graphql, &HashSet::new());
        let names: Vec<_> = found.inputs.iter().map(|it| &*it.name).collect();
        assert_eq!(
            (&*names.join(" "), &*found.unnamed.join(" ")),
            (tried, unnamed),
            "{body}"
        );
    }
}

#[test]
fn a_code_in_the_path_is_told_by_its_form() {
    let secrets = |path: &str| {
        let request = EditableRequest {
            method: "GET".into(),
            path: path.into(),
            body: String::new(),
            ..at_all()
        };
        let found = inputs(&request, false, &HashSet::new());
        let secrets = found.secrets.into_iter();
        (secrets.map(|it| (it.name, it.value))).collect::<Vec<_>>()
    };
    let hex = "0123456789abcdef0123456789abcdef";
    let of_django = format!("c4x1ab-{hex}");
    for (path, name, value) in [
        (format!("/reset/MQ/{of_django}/"), "MQ/{token}", &*of_django),
        (
            "/users/confirm-reset/Zk3vQ9pLx7Rt2WmN8sYbZk3v?a=1".into(),
            "confirm-reset/{token}",
            "Zk3vQ9pLx7Rt2WmN8sYbZk3v",
        ),
        (format!("/reset/{hex}"), "reset/{hex}", hex),
    ] {
        assert_eq!(secrets(&path), [(name.into(), value.into())], "{path}");
    }
    // The name of an article, of an advisory, of a script and of its folder.
    for path in [
        "/items/key-features",
        "/security/advisories/GHSA-jfh8-c2jp-5v3q",
        "/help/reset/how-to-reset-iphone15-pro-max-in-2024",
        "/activate/windows-11-pro-n-24h2-x64",
        "/_next/static/chunks/app/reset-password/page-4ed993c7a1b2c3d4e5f6.js",
        "/reset/static/4ed993c7a1b2c3d4e5f6a7b8.woff2",
        "/files/Zk3vQ9pLx7Rt2WmN8sYbZk3v",
    ] {
        assert_eq!(secrets(path), [], "{path}");
    }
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

// Only what an account can lock by needs a yes. A long list is not named to its end.
#[test]
fn what_the_person_says_yes_to() {
    let named = |body: Value| {
        let found = values("POST", &body);
        let says = warns(&found.secrets, 9, None).unwrap_or_default();
        let names = says.split(['(', ')']).nth(1).unwrap_or_default();
        (names.to_string(), found.secrets.len())
    };
    let inner = json!({ "pin": "4711" }).to_string();
    let graphql = |names: &str, variables: Value| {
        let query = format!("mutation($a: ID, $b: ID, $c: ID) {{ do({names}) {{ id }} }}");
        json!({ "query": query, "variables": variables })
    };
    for (body, its) in [
        // A variable of GraphQL is also the user, or what the request does, where the query
        // gives it to that.
        (
            graphql("user: $a, nip: $b", json!({ "a": "bob", "b": "4711" })),
            "variables.b",
        ),
        (
            graphql("name: $a, nip: $b", json!({ "a": "bob", "b": "4711" })),
            "",
        ),
        (
            graphql("username: $a, year: $b", json!({ "a": "bob", "b": "2024" })),
            "",
        ),
        // One of these names alone says that it is a number.
        (
            graphql(
                "username: $a, year: $b, geheim: $b",
                json!({ "a": "bob", "b": "2024" }),
            ),
            "variables.b",
        ),
        (
            graphql(
                "action: $a, email: $b, geheim: $c",
                json!({ "a": "login", "b": "bob", "c": "ab12" }),
            ),
            // The text of the query can have it too.
            "query, variables.c",
        ),
        (graphql("apiKey: $a", json!({ "a": "ab12" })), ""),
        (json!({ "pin": 4711, "memo": "rent" }), "pin"),
        (json!({ "phone": "010", "code": "483920" }), "code"),
        (json!({ "deptCode": "4711", "parcel": "4711" }), ""),
        (json!({ "apiKey": "ab12", "license_key": "cd34" }), ""),
        (
            json!({ "username": "admin", "secretkey": "ab12" }),
            "secretkey",
        ),
        // As SquirrelMail has it.
        (
            json!({ "login_username": "bob", "secretkey": "ab12" }),
            "secretkey",
        ),
        (
            json!({ "do": "login", "mail": "bob", "secret": "ab12" }),
            "secret",
        ),
        (
            json!({ "do": "login", "mail": "bob", "kodeord": "ab12", "nip": 4711, "sprog": "da" }),
            "kodeord, nip",
        ),
        // A number under a name that says nothing is more likely a PIN beside a user.
        (json!({ "user": "bob", "nip": "4711" }), "nip"),
        (json!({ "name": "bob", "nip": "4711" }), ""),
        (json!({ "otpRequired": true, "password": "" }), ""),
        (json!({ "a": { "b": inner } }), "pin"),
        (
            json!({ "pin": "1", "otp": "2", "cvv": "3" }),
            "cvv, otp, pin",
        ),
        (
            json!({ "of": [{ "password": "a1" }, { "password": "b2" }] }),
            "of.password",
        ),
    ] {
        assert_eq!(named(body.clone()).0, its, "{body}");
    }
    let users: Vec<_> = (0..9000)
        .map(|it| json!({ "password": it.to_string() }))
        .collect();
    let list = json!({ "all": users }).to_string();
    assert!(named(json!({ "users": users })).1 <= MOST_VALUES + 1);
    assert!(named(json!({ "file": list })).1 <= MOST_VALUES + 1);
}

// A token is another one each time, and all else that differs can be a refusal.
#[test]
fn the_captured_answer_again() {
    let jwt = |of: &str| {
        let of = base64::Engine::encode(&base64::prelude::BASE64_URL_SAFE_NO_PAD, of);
        format!("eyJhbGciOiJIUzI1NiJ9.{of}.{}", Uuid::new_v4().simple())
    };
    let its = |of: &str| json!({ "ok": true, "access_token": jwt(of), "at": Utc::now() });
    let led = |to: String| (302, Some(to), Value::Null);
    let code = || Uuid::new_v4().simple();
    let page_of = |it: &str| (200, None, json!(format!("<p>{it}</p>")));
    for (was, is, is_it) in [
        (
            (200, None, its(r#"{"iat":1}"#)),
            (200, None, its(r#"{"iat":2}"#)),
            true,
        ),
        (
            (200, None, json!({ "sid": "ab-1" })),
            (200, None, json!({ "sid": "cd-2" })),
            true,
        ),
        (
            (200, None, json!({ "sid": "ab-1" })),
            (200, None, json!({ "sid": null })),
            false,
        ),
        (
            (200, None, json!({ "ok": true })),
            (200, None, json!({ "ok": false })),
            false,
        ),
        (
            (200, None, json!({ "failCount": 1 })),
            (200, None, json!({ "failCount": 2 })),
            false,
        ),
        (
            (200, None, json!("Wrong, 2 left")),
            (200, None, json!("Wrong, 1 left")),
            false,
        ),
        (
            (200, None, json!({ "ok": true })),
            (400, None, json!({ "ok": true })),
            false,
        ),
        // A refusal under the name of the field, of a session or in the address.
        (
            (
                200,
                None,
                json!({ "password": ["Wrong password. 3 attempts left."] }),
            ),
            (
                200,
                None,
                json!({ "password": ["Wrong password. 2 attempts left."] }),
            ),
            false,
        ),
        (
            (200, None, json!({ "email": "ok", "password": "ok" })),
            (200, None, json!({ "email": "ok", "password": "wrong" })),
            false,
        ),
        (
            (200, None, json!({ "auth": "ok" })),
            (200, None, json!({ "auth": "failed" })),
            false,
        ),
        (
            (200, None, json!({ "session": "refused, 3 left" })),
            (200, None, json!({ "session": "refused, 2 left" })),
            false,
        ),
        (
            led("/login?says=Wrong%20password%2C%203%20left".into()),
            led("/login?says=Wrong%20password%2C%202%20left".into()),
            false,
        ),
        // A page counts and shows its time, and where it is of a password that can say more.
        (
            page_of("<h1>Welcome</h1>Online: 12"),
            page_of("<h1>Welcome</h1>Online: 9"),
            true,
        ),
        (
            page_of("Orders, at 10:01:09 in 7 ms"),
            page_of("Orders, at 11:32:40 in 12 ms"),
            true,
        ),
        (
            page_of("Orders at 10:01:09"),
            page_of("Orders at 10:01:07"),
            true,
        ),
        (page_of("Welcome"), page_of("Locked"), false),
        // In a language of which no word is known.
        (
            page_of("로그인하지 못했습니다. 3회 남았습니다."),
            page_of("로그인하지 못했습니다. 2회 남았습니다."),
            false,
        ),
        (
            page_of("Der er 10 forsøg tilbage."),
            page_of("Der er 9 forsøg tilbage."),
            false,
        ),
        (page_of("3"), page_of("2"), false),
        (
            page_of("Wrong password (3/20)"),
            page_of("Wrong password (4/20)"),
            false,
        ),
        (
            page_of("Login failed. 3 attempts left."),
            page_of("Login failed. 2 attempts left."),
            false,
        ),
        (
            page_of("Wrong PIN, 3 left"),
            page_of("Wrong PIN, 2 left"),
            false,
        ),
        (
            page_of("<input type=password name=word>3 left"),
            page_of("<input type=password name=word>2 left"),
            false,
        ),
        (led("/home".into()), led("/login".into()), false),
        (led("/home?try=1".into()), led("/home?try=2".into()), false),
        (led("/home".into()), led("/home?error".into()), false),
        (
            led(format!("/cb?code={}&state=ab", code())),
            led(format!("/cb?code={}&state=ab", code())),
            true,
        ),
    ] {
        let record = |(status, to, body): &(u16, Option<String>, Value)| {
            let mut headers = HeaderMap::new();
            if let Some(to) = to {
                headers.insert("location", to.parse().unwrap());
            }
            let nothing = MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 0);
            let body = match body.as_str().filter(|it| it.starts_with('<')) {
                Some(page) => page.to_string(),
                None => body.to_string(),
            };
            let its = MessageRecord::from_headers_and_body(&headers, body.as_bytes(), 1 << 16);
            TransactionRecord::http(
                Utc::now(),
                "POST".into(),
                "http".into(),
                "example.com".into(),
                "/session".into(),
                Some(*status),
                1,
                nothing,
                Some(its),
                Vec::new(),
                None,
                None,
            )
        };
        assert_eq!(
            came_again(&record(&was), &record(&is)),
            is_it,
            "{was:?} {is:?}"
        );
    }
}

// A page says a value again in its own way, and an address inside of another one in two.
#[test]
fn a_value_is_hidden_in_each_way_that_it_is_written() {
    let hidden = |text: &str, value: &str| text_without(text, &[to_hide(value.into())]);
    let value = "Gr+een/Ket=tle&7";
    for written in [
        value,
        r"Gr+een\/Ket=tle&7",
        r"Gr\u002Been\u002fKet=tle\u00267",
        "Gr%2Been%2FKet%3Dtle%267",
        "Gr%2been%2fKet%3dtle%267",
        // As `encodeURI` and `encodeURIComponent` of it again write it.
        "Gr+een/Ket=tle%267",
        "Gr%252Been%252FKet%253Dtle%25267",
        "Gr+een/Ket=tle&amp;7",
        "Gr&#43;een&#x2F;Ket&#061;tle&#x26;7",
    ] {
        for (before, after) in [
            ("\"you\":\"", "\""),
            ("value='", "'>"),
            (
                "https://example.com/in?next=%2Freset%3Ftoken%3D",
                "%26a%3D1",
            ),
            ("https://example.com/in?u=%252Freset%252F", "%252F"),
        ] {
            let text = format!("{before}{written}{after}");
            let shown = format!("{before}{HIDDEN}{after}");
            assert_eq!(hidden(&text, value), shown, "{text}");
            // One step has it as the one before wrote it.
            assert_eq!(
                hidden(&format!("is {value}."), written),
                format!("is {HIDDEN}.")
            );
        }
    }
    for (value, text) in [
        ("correct horse 7", "q=correct+horse+7&q=correct%20horse%207"),
        (
            "gr\u{fc}n\"ss!",
            r#"gr%C3%BCn%22ss! gr\u00fcn\"ss! gr&#252;n&quot;ss!"#,
        ),
        ("100%sure&", "100%25sure%26 100%sure&amp; 100%sure&"),
    ] {
        let shown = hidden(text, value);
        let is_shown = ["ss!", "horse", "sure", "amp;"].map(|it| shown.contains(it));
        assert_eq!(is_shown, [false; 4], "{shown}");
    }
    // The longer one goes first, or its end stays.
    let both = ["Gr+een", value].map(|it| to_hide(it.into()));
    assert_eq!(
        text_without("is Gr%2Been/Ket=tle&amp;7", &both),
        format!("is {HIDDEN}")
    );

    // A short one is looked for as it is, and a part of a word is none.
    let page = "<a href=\"/a?b=1&amp;c=2&amp;d=%2Fe%2Ff%20g\">a &amp; b + c</a>";
    for value in ["/", "&", " ", "=", "//", " & ", "%2F", "a", "1&"] {
        let shown = hidden(page, value);
        let count = |it: &str| shown.matches(it).count();
        assert_eq!((count("&amp;"), count("%2F")), (3, 2), "{value}: {shown}");
    }
    assert_eq!(hidden("ab%2Bcdef ab+cde", "ab+cd"), "ab%2Bcdef ab+cde");
    assert_eq!(hidden(page, "%2Fa"), page);
}

#[test]
fn a_code_in_a_path_is_hidden_however_it_is_written() {
    let code = "Zk3vQ9pL+7Rt2/mN8sYbZk3v==";
    let in_a_path = "Zk3vQ9pL%2B7Rt2%2FmN8sYbZk3v%3D%3D";
    let sent = |path: &str, referer: &str| {
        let header = |name: &str, value: &str| HeaderRecord {
            name: name.into(),
            value: value.into(),
        };
        let mut headers = HeaderMap::new();
        headers.insert("content-type", JSON.parse().unwrap());
        let asks = MessageRecord::from_headers_and_body(&headers, b"{}", 1 << 16);
        let mut record = TransactionRecord::http(
            Utc::now(),
            "GET".into(),
            "https".into(),
            "shop.example.com".into(),
            path.into(),
            None,
            1,
            asks,
            None,
            Vec::new(),
            None,
            None,
        );
        record.request.headers.push(header("referer", referer));
        let secrets = secrets_to_hide(&record, &HashSet::new());
        hide(&mut record, &secrets);
        format!("{} {:?}", record.path, record.request.headers)
    };
    let page = |path: &str| format!("https://shop.example.com{path}");
    for (path, referer) in [
        (format!("/reset/{in_a_path}"), String::new()),
        (
            format!("/reset/{in_a_path}/"),
            page(&format!("/reset/{in_a_path}")),
        ),
        ("/app.js".into(), page(&format!("/reset/{in_a_path}?a=1"))),
        (
            format!("/reset?code={in_a_path}"),
            page(&format!("/in?next=%2Freset%2F{code}")),
        ),
        (
            "/reset/Zk3vQ9pL+7Rt25mN8sYbZk3v==/edit".into(),
            String::new(),
        ),
    ] {
        let shown = sent(&path, &referer);
        assert!(!shown.contains("Zk3v"), "{path} {referer}: {shown}");
        assert!(shown.contains("/reset"), "{path} {referer}: {shown}");
    }
}

// A page has JSON with JSON in it, a script has `\x2b`, and a feed writes its entities twice.
#[test]
fn a_value_is_hidden_where_it_is_written_twice() {
    let hidden = |text: &str, value: &str| text_without(text, &[to_hide(value.into())]);
    let value = "Gr+een/Ket=\"tle\\7&";
    let in_json = |it: &str| serde_json::to_string(it).unwrap();
    let in_html = |it: &str| it.replace('&', "&amp;").replace('"', "&quot;");
    let in_address =
        |it: &str| url::form_urlencoded::byte_serialize(it.as_bytes()).collect::<String>();
    let once = in_json(value);
    for text in [
        in_json(&once),
        in_json(&once.replace('/', "\\/")),
        in_json(&in_json(&once)).replace('/', "\\/"),
        in_json(&once.replace('+', "\\u002b").replace('&', "\\u0026")),
        in_html(&once),
        in_html(&in_html(value)),
        in_json(&in_html(value)).replace('&', "\\u0026"),
        format!("u={}", in_address(&once)),
        format!("u={}", in_address(&in_address(&once))),
        r"u\x3dGr\x2Been\x2fKet\x3D\x22tle\x5c7\x26".into(),
        r#"'Gr+een\/Ket=\"tle\\7&'"#.into(),
    ] {
        let shown = hidden(&text, value);
        assert!(shown.contains(HIDDEN), "{text}: {shown}");
        assert!(
            !shown.contains("een") && !shown.contains("tle"),
            "{text}: {shown}"
        );
    }
}

// A test account has `admin`, and a list of users has it in each row. A form can have
// thousands of fields, and a password has a letter of each.
#[test]
fn a_value_that_a_large_answer_has_all_over_takes_no_minutes() {
    let begun = std::time::Instant::now();
    let shown = text_without(&"7 ".repeat(1 << 20), &[to_hide("7".into())]);
    assert_eq!(shown.len(), (HIDDEN.len() + 1) << 20);
    let fields = "b=b1&".repeat(200_000);
    let shown = without(&format!("/?{fields}c=a!b"), &[to_hide("a!b".into())]);
    assert_eq!(shown, format!("/?{fields}c={HIDDEN}"));
    assert!(begun.elapsed().as_secs() < 30, "{:?}", begun.elapsed());
}
