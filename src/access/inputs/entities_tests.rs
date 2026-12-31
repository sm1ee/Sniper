use serde_json::json;

use super::{
    super::{
        addresses::tests::{hello, serve, Shop},
        reaches::tests::retest,
        tests::{answered, escaped, listed, post, run, status, ACCOUNTS},
    },
    *,
};
use crate::{access::tests::App, recon_sources::entity_decode};

const BODY: &str = "<?xml version=\"1.0\"?>\n<order id=\"7\"><item>shoe</item><note><![CDATA[Ring twice]]></note></order>";

/// What a parser opens.
#[derive(Clone, Copy, Default)]
struct Opens {
    /// Files, and an address over HTTP or by its name alone.
    files: bool,
    http: bool,
    dns: bool,
    /// The same for the DTD itself.
    parameter: bool,
}

type Calls = Vec<(&'static str, String)>;

/// The text of each element as a parser gives it to the app, in their order, and the calls
/// that it made. The error is that of a parser.
fn parsed(body: &str, opens: Opens) -> (Calls, Result<Vec<String>, String>) {
    let whole = |text: &str| Regex::new(text).unwrap();
    let mut calls = Vec::new();
    let mut open = |address: &str| {
        let kind = match (opens.http, opens.dns) {
            (true, _) => Some("http"),
            (_, true) => Some("dns"),
            _ => None,
        };
        match address.strip_prefix("file://") {
            Some("/etc/passwd") if opens.files => Ok(ACCOUNTS.to_string()),
            None if kind.is_some() => {
                calls.extend(kind.map(|it| (it, address.to_string())));
                Err(format!("no element in {address}"))
            }
            _ => Err(format!("failed to load external entity \"{address}\"")),
        }
    };
    let doctype = whole(r"(?s)<!DOCTYPE \w+(?: \[(.*?)\])?>");
    let dtd = doctype.captures(body);
    let dtd = dtd.map_or(String::new(), |it| {
        it.get(1).map_or("", |it| it.as_str()).into()
    });
    let dtd = whole("(?s)<!--.*?-->").replace_all(&dtd, "").into_owned();
    let mut entities = HashMap::new();
    for it in whole("<!ENTITY (% )?(\\w+) (SYSTEM )?\"([^\"]*)\">").captures_iter(&dtd) {
        let is_used = |sign: &str| {
            let named = format!("{sign}{};", &it[2]);
            body.replace(&it[0], "").contains(&named)
        };
        let text = match (it.get(3).is_some(), it.get(1).is_some()) {
            (false, _) => Ok(entity_decode(&it[4])),
            (true, true) if opens.parameter && is_used("%") => open(&it[4]),
            (true, false) if is_used("&") => open(&it[4]),
            _ => Ok(String::new()),
        };
        match text {
            Ok(text) => entities.insert(it[2].to_string(), text),
            Err(why) => return (calls, Err(why)),
        };
    }
    let rest = doctype.replace(body, "");
    let element = whole(r"(?s)<(\w+)[^<>]*>(?:<!\[CDATA\[(.*?)\]\]>|([^<]*))</");
    let mut texts = Vec::new();
    for it in element.captures_iter(&rest) {
        let mut text = match it.get(2) {
            Some(raw) => raw.as_str().to_string(),
            None => entity_decode(&it[3]),
        };
        for (name, its) in &entities {
            text = text.replace(&format!("&{name};"), its);
        }
        if it.get(2).is_none() && whole(r"&\w+;").is_match(&text) {
            return (calls, Err("undefined entity".into()));
        }
        texts.push(text);
    }
    (calls, Ok(texts))
}

/// A shop that shows what it did not find.
fn not_found(texts: Result<Vec<String>, String>) -> Response {
    match texts {
        Ok(texts) => status(200, &format!("No {} here", texts[0])),
        Err(why) => status(400, &format!("Bad XML: {}", escaped(&why))),
    }
}

async fn asks(app: &App, body: &str) -> Uuid {
    let id = post(app, "POST", "application/xml", body).await;
    answered(app, id).await
}

/// How many requests with a DOCTYPE went out.
async fn with_a_doctype(app: &App) -> usize {
    let sent = app.sent().await;
    let bodies = sent.iter().map(|(it, _)| &it.request.body_preview);
    bodies.filter(|it| it.contains("<!DOCTYPE")).count()
}

#[tokio::test]
async fn a_parser_that_opens_an_entity_is_told_with_its_proof() {
    let cases: [(&str, Shop, &str); 4] = [
        (
            "a file that comes back",
            |values, _| {
                let opens = Opens {
                    files: true,
                    http: true,
                    ..Opens::default()
                };
                let (calls, texts) = parsed(&values[""], opens);
                (calls, not_found(texts))
            },
            ": /etc/passwd in the place of order/item gives root:x:0:0:",
        ),
        (
            "an address, and nothing comes back",
            |values, _| {
                let opens = Opens {
                    http: true,
                    ..Opens::default()
                };
                (parsed(&values[""], opens).0, hello())
            },
            " (HTTP callback at ",
        ),
        (
            "the DTD alone",
            |values, _| {
                let opens = Opens {
                    http: true,
                    parameter: true,
                    ..Opens::default()
                };
                let body = values[""].replace("<item>&", "<item>");
                (parsed(&body, opens).0, hello())
            },
            " (HTTP callback at ",
        ),
        (
            "a filter looks up each host, and the parser opens one",
            |values, _| {
                let opens = Opens {
                    http: true,
                    ..Opens::default()
                };
                let mut calls = parsed(&values[""], opens).0;
                let url = Regex::new("http://[^\"]+").unwrap();
                let all = url.find_iter(&values[""]);
                calls.extend(all.map(|it| ("dns", it.as_str().to_string())));
                (calls, hello())
            },
            " (HTTP callback at ",
        ),
    ];
    for (what, shop, how) in cases {
        let (app, _heard) = serve(shop, false).await;
        let id = asks(&app, BODY).await;
        let preview = run(&app, id, json!({ "preview": true })).await.unwrap();
        let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
        let counted = |it: &str| preview[it].as_u64().unwrap();
        let sent = answer["sent"].as_u64().unwrap();
        assert!(sent <= counted("planned"), "{what}: {answer} {preview}");
        let found = listed(&app).await;
        assert_eq!(found.len(), 1, "{what}: {answer} {found:?}");
        let found = &found[0];
        assert_eq!((&*found.title, &found.severity), (OPENS, &Severity::High));
        assert!(
            found.detail.starts_with(&format!("{OPENS}{how}")),
            "{what}: {found:?}"
        );
        let told = answer["says"].as_str().unwrap();
        assert!(told.starts_with("1 of 3 values reacted."), "{what}: {told}");
        // Its row is the one that shows it.
        let shown = app.session.store.get(found.record_id).await.unwrap();
        assert!(shown.request.body_preview.contains("SYSTEM"), "{what}");
        // Its row has the DTD of the check, so Check inputs does not take that one.
        let retest = recheck::Plan::of(&app.state, &app.session, found.id).await;
        if let Some(why) = retest.err() {
            let says =
                "Retest cannot check this finding. Its text names the request for Check inputs.";
            assert_eq!(why, says, "{what}");
            let number = found
                .detail
                .split("Check inputs on request ")
                .nth(1)
                .unwrap();
            let number: u64 = number.split(' ').next().unwrap().parse().unwrap();
            assert_eq!(Some(number), preview["number"].as_u64(), "{what}");
        }
        // The second time it is the same one.
        let again = run(&app, id, json!({ "can_change": true })).await.unwrap();
        assert_eq!(listed(&app).await.len(), 1, "{what}: {again}");
    }
}

// To tell an address of its own net, a parser looks the host up, and then it refuses.
#[tokio::test]
async fn a_look_up_shows_no_entity_that_was_opened() {
    let shop: Shop = |values, _| {
        let opens = Opens {
            dns: true,
            ..Opens::default()
        };
        (parsed(&values[""], opens).0, hello())
    };
    let (app, _heard) = serve(shop, false).await;
    let id = asks(&app, BODY).await;
    let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
    let found = listed(&app).await;
    assert_eq!(found.len(), 1, "{answer} {found:?}");
    let title = "Server looks up a host from an entity of XML";
    assert_eq!(
        (&*found[0].title, &found[0].severity),
        (title, &Severity::Low)
    );
    let detail = &found[0].detail;
    assert!(
        detail.starts_with(&format!("{title} (DNS callback at ")),
        "{detail}"
    );
}

#[tokio::test]
async fn a_file_that_an_entity_opened_can_be_checked_again() {
    let shop: Shop = |values, _| {
        let opens = Opens {
            files: true,
            ..Opens::default()
        };
        (Vec::new(), not_found(parsed(&values[""], opens).1))
    };
    let (app, _heard) = serve(shop, false).await;
    let id = asks(&app, BODY).await;
    run(&app, id, json!({ "can_change": true })).await.unwrap();
    let found = listed(&app).await.remove(0);
    let told = retest(&app, found.id).await;
    assert!(
        told.contains("Reproduced 1 of 1") || told.contains("Still there"),
        "{told}"
    );
}

#[tokio::test]
async fn nothing_is_written_of_a_parser_in_doubt() {
    const REFUSES: &str = "Nothing reacted. The server refuses a DOCTYPE.";
    const NOTHING: &str = "Nothing reacted.";
    const CALLS: &str =
        "Nothing reacted. 1 value unclear: something calls each address that it sees.";
    let cases: [(&str, Shop, &str, usize); 13] = [
        (
            "it refuses a DOCTYPE",
            |values, _| match values[""].contains("<!DOCTYPE") {
                true => (Vec::new(), status(400, "DOCTYPE is disallowed")),
                false => (Vec::new(), hello()),
            },
            REFUSES,
            2,
        ),
        (
            "it says so in an answer like the others",
            |values, _| match values[""].contains("<!DOCTYPE") {
                true => (
                    Vec::new(),
                    Json(json!({ "error": "no DTD" })).into_response(),
                ),
                false => (Vec::new(), Json(json!({ "ok": true })).into_response()),
            },
            REFUSES,
            2,
        ),
        (
            "a filter in front",
            |values, _| match values[""].contains("<!DOCTYPE") {
                true => (Vec::new(), status(403, "Blocked")),
                false => (Vec::new(), hello()),
            },
            REFUSES,
            2,
        ),
        (
            "it knows no entity",
            |values, _| {
                let body = Regex::new("<!DOCTYPE[^\\[]*\\[.*?\\]>").unwrap();
                let body = body.replace(&values[""], "").into_owned();
                (Vec::new(), not_found(parsed(&body, Opens::default()).1))
            },
            NOTHING,
            6,
        ),
        (
            "it gives the whole body back",
            |values, _| (Vec::new(), status(200, &values[""])),
            NOTHING,
            6,
        ),
        (
            "and in JSON",
            |values, _| {
                (
                    Vec::new(),
                    Json(json!({ "got": values[""] })).into_response(),
                )
            },
            NOTHING,
            6,
        ),
        (
            "it opens nothing from outside",
            |values, _| {
                let (calls, texts) = parsed(&values[""], Opens::default());
                (calls, not_found(texts))
            },
            "Nothing reacted. The server puts in what a DOCTYPE declares, but no file that an \
             entity names.",
            7,
        ),
        (
            "a page about the file",
            |values, _| {
                let (calls, texts) = parsed(&values[""], Opens::default());
                match texts {
                    Err(why) if why.contains("file") => (calls, status(400, ACCOUNTS)),
                    texts => (calls, not_found(texts)),
                }
            },
            NOTHING,
            4,
        ),
        (
            "something that calls each address",
            |values, _| {
                let url = Regex::new("http://[^\"<> ]+").unwrap();
                let all = url.find_iter(&values[""]);
                (
                    all.map(|it| ("http", it.as_str().to_string())).collect(),
                    hello(),
                )
            },
            CALLS,
            6,
        ),
        (
            "and each one behind SYSTEM",
            |values, _| {
                let url = Regex::new("SYSTEM \"(http://[^\"]+)").unwrap();
                let all = url.captures_iter(&values[""]);
                (all.map(|it| ("dns", it[1].to_string())).collect(), hello())
            },
            CALLS,
            6,
        ),
        (
            "a filter that reads the DTD and opens what it names",
            |values, _| {
                let comments = Regex::new("(?s)<!--.*?-->").unwrap();
                let body = comments.replace_all(&values[""], "");
                let url = Regex::new("SYSTEM \"(http://[^\"]+)").unwrap();
                let all = url.captures_iter(&body);
                (all.map(|it| ("http", it[1].to_string())).collect(), hello())
            },
            CALLS,
            6,
        ),
        (
            "and takes its time for the first one",
            |values, _| {
                let url = Regex::new("SYSTEM \"(http://[^\"]+)").unwrap();
                let is_used = Regex::new("&\\w+;|%\\w+;").unwrap().is_match(&values[""]);
                let kind = if is_used { "http" } else { "http late" };
                let all = url.captures_iter(&values[""]);
                (all.map(|it| (kind, it[1].to_string())).collect(), hello())
            },
            CALLS,
            // Two more, or none where the machine is slow.
            0,
        ),
        (
            "it gives no answer to one",
            |values, _| match values[""].contains("<!DOCTYPE") {
                true => (Vec::new(), [("x-no-answer", "1")].into_response()),
                false => (Vec::new(), hello()),
            },
            "",
            1,
        ),
    ];
    for (what, shop, says, sends) in cases {
        let (app, _heard) = serve(shop, false).await;
        let id = asks(&app, BODY).await;
        let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
        let told = answer["says"].as_str().unwrap();
        match says {
            "" => assert!(told.starts_with("Nothing reacted. Nothing can be said of a DOCTYPE: ")),
            _ => assert_eq!(told, says, "{what}: {answer}"),
        }
        assert!(listed(&app).await.is_empty(), "{what}: {answer}");
        let sent = with_a_doctype(&app).await;
        assert!(sends == 0 || sent == sends, "{what}: {sent}");
        // What came of the scan of these rows is no finding of a file either.
        let all = app.session.scanner.snapshot(None).await;
        let is_of_it = |title: &str| title.contains("passwd") || title.contains("external entity");
        assert!(!all.iter().any(|it| is_of_it(&it.title)), "{what}: {all:?}");
    }
}

// Two answers that nobody can compare are no refusal.
#[tokio::test]
async fn a_page_that_changes_by_itself_does_not_refuse_a_doctype() {
    let shop: Shop = |values, _| {
        let (calls, texts) = parsed(&values[""], Opens::default());
        let words: String = (0..8)
            .map(|_| format!("<p>{}</p>", Uuid::new_v4()))
            .collect();
        (calls, status(200, &format!("{words}{}", texts.is_ok())))
    };
    let (app, _heard) = serve(shop, false).await;
    let id = asks(&app, BODY).await;
    let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
    let told = answer["says"].as_str().unwrap();
    assert!(!told.contains("DOCTYPE"), "{answer}");
    assert!(listed(&app).await.is_empty(), "{answer}");
    assert!(with_a_doctype(&app).await > 2, "{answer}");
}

#[tokio::test]
async fn what_a_doctype_is_tried_with_is_said_and_counted_first() {
    let shop: Shop = |_, _| (Vec::new(), hello());
    let (app, _heard) = serve(shop, false).await;
    let id = asks(&app, BODY).await;
    let on = run(&app, id, json!({ "preview": true })).await.unwrap();
    assert_eq!(
        on["values"],
        json!(["order/@id", "order/item", "order/note"])
    );
    assert_eq!(
        on["tries"],
        json!([
            "order/item, order/note: also as an entity of a DOCTYPE, up to /etc/passwd or win.ini"
        ])
    );
    assert_eq!(
        on["addresses"],
        "an entity of a DOCTYPE: also with an address at the OAST server localhost, and 10 \
         seconds for its callbacks"
    );
    let mut config = app.session.oast.get_config().await;
    config.enabled = false;
    app.session.oast.update_config(config).await;
    let off = run(&app, id, json!({ "preview": true })).await.unwrap();
    let count = |it: &Value| ["usual", "planned"].map(|name| it[name].as_u64().unwrap());
    // The three, and the request as it is once in between. What is called goes out twice
    // more, beside the one that nothing uses.
    let [usual, planned] = count(&off);
    assert_eq!(count(&on), [usual + 4, planned + 10]);
    assert_eq!(
        off["addresses"],
        "an entity of a DOCTYPE: not tried with an address, as OAST is off in Capture ▸ Settings"
    );
    let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
    assert_eq!(answer["says"], "Nothing reacted.", "{answer}");
    // Another body gets none.
    let id = post(&app, "POST", "application/json", r#"{"q":"shoe"}"#).await;
    let answer = run(&app, id, json!({ "preview": true })).await.unwrap();
    assert_eq!((answer.get("tries"), answer.get("addresses")), (None, None));
}

/// A request with this body, and what goes out with this DTD and its entity `x` in the place
/// of one value.
fn with_a_dtd(body: &str, dtd: &str, at: usize) -> EditableRequest {
    let request = EditableRequest {
        scheme: "http".into(),
        host: "example.com".into(),
        method: "POST".into(),
        path: "/".into(),
        headers: vec![crate::model::HeaderRecord {
            name: "content-type".into(),
            value: "text/xml".into(),
        }],
        body: body.into(),
        body_encoding: BodyEncoding::Utf8,
        preview_truncated: false,
    };
    let values = inputs(&request, false, &HashSet::new());
    let entities = Entities {
        dtd: values.dtd.unwrap(),
        places: Vec::new(),
    };
    let request = AtOnceRequest {
        request,
        target: None,
        source_transaction_id: None,
        http_version: None,
        unspaced: Vec::new(),
    };
    let place = Some((&values.inputs[at], "x"));
    entities.put(&request, dtd, place).request
}

// The request of a finding is what its report shows, and it goes to other people.
#[test]
fn a_report_hides_a_password_behind_a_doctype_too() {
    for (body, secret) in [
        (
            "<LoginRequest><Email>bob@example.com</Email><Word>sunshine</Word></LoginRequest>",
            "sunshine",
        ),
        (
            "<call><q>shoe</q><param name=\"pin\">4711</param></call>",
            "4711",
        ),
        (
            "<m><q>shoe</q><member><name>password</name><value>good1</value></member></m>",
            "good1",
        ),
    ] {
        for dtd in [
            external("x", "file:///etc/passwd"),
            "<!-- <!ENTITY x SYSTEM \"http://a.example.com/]>\"> -->".to_string(),
            external("% x", "http://a.example.com/") + " %x;",
        ] {
            let asks = with_a_dtd(body, &dtd, 0);
            let values = inputs(&asks, false, &HashSet::new());
            let secrets: Vec<_> = values.secrets.iter().map(|it| &*it.value).collect();
            assert!(secrets.contains(&secret), "{} {secrets:?}", asks.body);
            // Nothing is tried behind a DTD that somebody wrote.
            assert!(values.inputs.is_empty() && values.dtd.is_none());
        }
    }
}

#[test]
fn an_entity_stands_in_the_place_of_one_value() {
    let of = |body: &str, at| with_a_dtd(body, &external("x", "file:///a"), at).body;
    const DTD: &str = "[<!ENTITY x SYSTEM \"file:///a\">]>";
    assert_eq!(
        of("<?xml version=\"1.0\"?>\n<n:a xmlns:n=\"u\"><b> 1 </b><c>2</c></n:a>", 0),
        format!("<?xml version=\"1.0\"?>\n<!DOCTYPE n:a {DTD}<n:a xmlns:n=\"u\"><b> &x; </b><c>2</c></n:a>")
    );
    assert_eq!(
        of(
            "<!DOCTYPE a SYSTEM \"a.dtd\"><a><b>1</b><c><![CDATA[2]]></c></a>",
            1
        ),
        format!("<!DOCTYPE a SYSTEM \"a.dtd\" {DTD}<a><b>1</b><c>&x;</c></a>")
    );
}
