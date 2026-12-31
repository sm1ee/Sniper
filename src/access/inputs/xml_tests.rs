use serde_json::json;

use super::{
    super::tests::{answered, listed, page, post, run, status, ACCOUNTS},
    *,
};
use crate::access::tests::App;

const SOAP: &str = "xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"";

fn request(kind: &str, body: &str) -> EditableRequest {
    let header = |name: &str, value: &str| crate::model::HeaderRecord {
        name: name.into(),
        value: value.into(),
    };
    EditableRequest {
        scheme: "http".into(),
        host: "example.com".into(),
        method: "POST".into(),
        path: "/api".into(),
        headers: vec![header("Content-Type", kind), header("Content-Length", "0")],
        body: body.into(),
        body_encoding: BodyEncoding::Utf8,
        preview_truncated: false,
    }
}

fn values_of(request: &EditableRequest) -> Values {
    inputs(request, false, &HashSet::new())
}

/// The names that are tried, and those that are not.
fn names(kind: &str, body: &str) -> (Vec<String>, Vec<String>) {
    let Values {
        inputs,
        mut left_out,
        as_they_are,
        ..
    } = values_of(&request(kind, body));
    left_out.extend(as_they_are);
    (inputs.into_iter().map(|it| it.name).collect(), left_out)
}

#[test]
fn the_values_of_a_body_of_xml_are_named_by_their_path() {
    let soap = |inner: &str| {
        format!(
            "<?xml version=\"1.0\"?><s:Envelope {SOAP}><s:Header><a:Action xmlns:a=\"urn:a\">urn:GetPrice</a:Action></s:Header>\
             <s:Body xmlns:w=\"http://example.com/w\">{inner}</s:Body></s:Envelope>"
        )
    };
    let deep = |by: usize| format!("<a>{}<z>1</z>{}</a>", "<b>".repeat(by), "</b>".repeat(by));
    let long = "<ReservationRequest><GuestInformationOfTheBooking><HomeAddress><FirstName>Ada\
                </FirstName><LastName>Li</LastName></HomeAddress></GuestInformationOfTheBooking></ReservationRequest>";
    let cases = [
        (
            "<?xml version=\"1.0\"?>\n<!-- one -->\n<order id=\"7\" note='x'>\n  <item sku=\"a1\">Red &amp; <b>big</b> shoe</item>\n  <qty>2</qty><by/><for></for>\n</order>\n".to_string(),
            "order/@id order/@note order/item/@sku order/item order/item/b order/qty order/for",
            "",
        ),
        // Those of a list have one name, as in JSON.
        ("<o><i><q>1</q></i><i><q>2</q></i></o>".to_string(), "o/i/q", ""),
        // A prefix is one of the client, and what names one is no value.
        (
            "<n:order xmlns:n=\"http://example.com/a\" xmlns=\"http://example.com/b\" n:kind=\"x\"><n:q>1</n:q></n:order>".to_string(),
            "order/q",
            "",
        ),
        (soap("<w:GetPrice><w:Item>shoe</w:Item></w:GetPrice>"), "GetPrice/Item", "Header/Action"),
        (soap("<w:Item>shoe</w:Item>"), "Item", "Header/Action"),
        // What says which value it is, in each of these ways.
        (
            "<p><param name=\"q\">shoe</param><param name=\"page\" value=\"2\"/><f id=\"9\">a</f></p>".to_string(),
            "p/param/@name p/param[q] p/param/@value[page] p/f/@id p/f",
            "",
        ),
        (
            "<r><member><name>q</name><value><string>shoe</string></value></member></r>".to_string(),
            "r/member/name r/member/value[q]/string",
            "",
        ),
        (deep(100), "", ""),
        (deep(200), "", "the XML body (it is nested too deep)"),
        (
            long.to_string(),
            "…nRequest/GuestInformationOfTheBooking/HomeAddress/FirstName …onRequest/GuestInformationOfTheBooking/HomeAddress/LastName",
            "",
        ),
        // Of these nobody can tell what stands where.
        ("<a><b>1</a></b>".to_string(), "", "the XML body (it is not well-formed)"),
        ("<a>1</a><a>2</a>".to_string(), "", "the XML body (it is not well-formed)"),
        ("<a b=c>1</a>".to_string(), "", "the XML body (it is not well-formed)"),
        ("<a>&more;</a>".to_string(), "", "the XML body (it is not well-formed)"),
        ("<a>1</a> and more".to_string(), "", "the XML body (it is not well-formed)"),
        (
            "<!DOCTYPE a [<!ENTITY more \"x\">]><a>1</a>".to_string(),
            "",
            "the XML body (it has a DTD of its own)",
        ),
        ("<!DOCTYPE a SYSTEM \"a.dtd\"><a>1</a>".to_string(), "a", ""),
    ];
    for (body, tried, not) in cases {
        let (inputs, left_out) = names("application/xml", &body);
        let inputs = inputs.join(" ");
        if body != deep(100) {
            assert_eq!(inputs, tried, "{body}");
        } else {
            assert!(inputs.ends_with("/b/b/z"), "{inputs}");
        }
        assert_eq!(left_out.join(" "), not, "{body}");
    }
    // By its type or by how it begins, and nothing else that looks a little like it.
    let body = "<a><b>1</b></a>";
    for (kind, is_one) in [
        ("text/xml; charset=utf-8", true),
        ("application/soap+xml", true),
        ("text/plain", false),
        ("text/html", false),
    ] {
        let tried = names(kind, body).0;
        assert_eq!(
            tried,
            ["a/b"].map(String::from)[..usize::from(is_one)],
            "{kind}"
        );
        let tried = names(kind, &format!("<?xml version=\"1.0\"?>{body}")).0;
        assert_eq!(tried, ["a/b"], "{kind}");
    }
}

#[test]
fn a_body_in_another_encoding_is_left_out_where_its_letters_are() {
    let of = |encoding: &str, text: &str| {
        format!("\u{feff}<?xml version='1.0' encoding='{encoding}'?><a><b>{text}</b></a>")
    };
    for (kind, encoding, text, is_read) in [
        ("text/xml", "UTF-8", "schön", true),
        ("text/xml; charset=UTF-8", "utf-8", "schön", true),
        ("text/xml", "ISO-8859-1", "schön", false),
        ("text/xml; charset=euc-kr", "utf-8", "schön", false),
        ("text/xml", "ISO-8859-1", "nice", false),
        ("text/xml", "utf-16", "nice", false),
    ] {
        let (tried, left_out) = names(kind, &of(encoding, text));
        assert_eq!(!tried.is_empty(), is_read, "{kind} {encoding} {text}");
        assert_eq!(left_out.is_empty(), is_read, "{kind} {encoding} {text}");
        // Without the mark of UTF-8 in front, one of ASCII is the same in each.
        let body = of(encoding, text).replace('\u{feff}', "");
        let is_read = is_read || text == "nice";
        assert_eq!(
            !names(kind, &body).0.is_empty(),
            is_read,
            "{kind} {encoding} {text}"
        );
    }
    let mut utf_16 = request("text/xml", "PGEvPg==");
    utf_16.body_encoding = BodyEncoding::Base64;
    let values = values_of(&utf_16);
    assert_eq!(values.as_they_are, ["the XML body (it is not in UTF-8)"]);
}

/// The texts of a document as a parser reads them, whatever they are written in.
fn read_again(body: &str) -> Vec<String> {
    let (elements, all, _) = pieces(body).unwrap();
    let mut texts = vec![String::new(); elements.len()];
    let mut attributes = Vec::new();
    for it in all {
        let text = &body[it.at.clone()];
        let text = match it.place {
            Place::Cdata => text.to_string(),
            _ => entity_decode(text),
        };
        match it.attribute {
            Some(_) => attributes.push(text),
            None => texts[it.element] += &text,
        }
    }
    texts.retain(|it| !it.is_empty());
    [attributes, texts].concat()
}

#[test]
fn a_value_goes_in_as_xml_asks_and_the_rest_stays() {
    const TEXT: &str = "'\"\\ é <b>&amp; ]]>\r\n\u{560a}";
    let body = "<?xml version=\"1.0\"?>\n<a one=\"1 &lt; 2\" two='x'>\n  <b> Red &#38; blue </b>\
                <c><![CDATA[a<b>&amp;]]></c><d></d>\n</a>";
    let request = request("text/xml", body);
    let sent = AtOnceRequest {
        request: request.clone(),
        target: None,
        source_transaction_id: None,
        http_version: None,
        unspaced: Vec::new(),
    };
    let found = values_of(&request).inputs;
    let was: Vec<_> = found.iter().map(|it| &*it.value).collect();
    assert_eq!(was, ["1 < 2", "x", "Red & blue", "a<b>&amp;", ""]);
    for (at, input) in found.iter().enumerate() {
        let mut expected: Vec<String> = was.iter().map(|it| it.to_string()).collect();
        let is = |text: &str| (!text.is_empty()).then(|| text.to_string());
        for (asks, is_now) in [
            (
                input.put(&sent, "x/", TEXT),
                format!("x/{}{TEXT}", input.value),
            ),
            (input.only(&sent, TEXT), TEXT.to_string()),
        ] {
            let asks = asks.request;
            expected[at] = is_now;
            let all: Vec<_> = expected.iter().filter_map(|it| is(it)).collect();
            assert_eq!(read_again(&asks.body), all, "{}", asks.body);
            assert_eq!(asks.headers[1].value, asks.body.len().to_string());
            // Byte for byte but for the one value, and a quote as it is where it can.
            assert!(asks.body.starts_with(&body[..input.at.start]));
            assert!(asks.body.ends_with(&body[input.at.end..]));
            let is_raw = asks.body.contains("'\"\\ ");
            assert_eq!(is_raw, input.part != Part::Xml(Place::Attribute));
        }
    }
}

/// A shop that gets the texts of a document, in the order of its elements.
async fn shop(app_of: fn(&[String]) -> Response) -> App {
    let answer = move |body: String| async move {
        match pieces(&body) {
            Ok(_) => app_of(&read_again(&body)),
            Err(why) => status(400, why),
        }
    };
    App::with(axum::Router::new().fallback(answer)).await
}

#[tokio::test]
async fn a_value_of_xml_that_the_server_stumbles_over_is_told() {
    fn sql(text: &str) -> Response {
        match text.replace("''", "").contains('\'') {
            true => status(500, "SQLSTATE[42000]"),
            false => page("Nothing found".to_string()),
        }
    }
    let soap = format!(
        "<s:Envelope {SOAP}><s:Header><Id>7</Id></s:Header><s:Body><Find><q>shoe</q></Find></s:Body></s:Envelope>"
    );
    let cases: [(&str, fn(&[String]) -> Response, &str, Severity); 6] = [
        (
            "<find><q>shoe</q><page>2</page></find>",
            |its| sql(&its[0]),
            "find/q reacts to a quote",
            Severity::Medium,
        ),
        (
            "<find><q><![CDATA[shoe]]></q></find>",
            |its| sql(&its[0]),
            "find/q reacts to a quote",
            Severity::Medium,
        ),
        (
            "<find q='shoe'><page>2</page></find>",
            |its| sql(&its[0]),
            "find/@q reacts to a quote",
            Severity::Medium,
        ),
        (
            &soap,
            |its| sql(&its[2]),
            "Find/q reacts to a quote",
            Severity::Medium,
        ),
        (
            "<find><q>shoe</q><page>2</page></find>",
            |its| match its[0]
                .split_once("{{")
                .and_then(|(_, it)| it.split_once("}}"))
            {
                Some((sum, _)) => {
                    let (one, two) = sum.split_once('*').unwrap();
                    let [one, two] = [one, two].map(|it| it.parse::<u64>().unwrap());
                    page(format!("Hello {}", one * two))
                }
                None => page("Hello".to_string()),
            },
            "find/q is run as a template",
            Severity::High,
        ),
        (
            "<print><template>mail/invoice.html</template></print>",
            |its| {
                let mut at = Vec::new();
                for part in format!("srv/{}", its[0]).split('/') {
                    match part {
                        ".." => drop(at.pop()),
                        "" | "." => {}
                        part => at.push(part.to_string()),
                    }
                }
                match &*at.join("/") {
                    "srv/mail/invoice.html" => page("Invoice".to_string()),
                    "proc/version" => status(
                        200,
                        "Linux version 6.8.0-45-generic (build@example) (gcc 13)",
                    ),
                    "etc/passwd" => status(200, ACCOUNTS),
                    _ => status(404, "nothing"),
                }
            },
            "print/template opens /proc/version",
            Severity::High,
        ),
    ];
    for (body, app_of, title, severity) in cases {
        let app = shop(app_of).await;
        let id = post(&app, "POST", "text/xml", body).await;
        let id = answered(&app, id).await;
        let preview = run(&app, id, json!({ "preview": true })).await.unwrap();
        let answer = run(&app, id, json!({ "can_change": true })).await.unwrap();
        assert!(answer["sent"].as_u64() <= preview["planned"].as_u64());
        let found = listed(&app).await;
        let titles: Vec<_> = found.iter().map(|it| (&*it.title, &it.severity)).collect();
        assert_eq!(titles, [(title, &severity)], "{body}: {answer}");
        // Nothing went out that is no XML.
        for (row, _) in app.sent().await {
            let body = &row.request.body_preview;
            assert!(
                body.starts_with("<!DOCTYPE") || pieces(body).is_ok(),
                "{body}"
            );
        }
    }
}

// The names of a sign-in and of a code, wherever they stand in a document.
#[test]
fn what_signs_in_is_left_out_of_xml_too() {
    let soap = |header: &str, inner: &str| {
        format!(
            "<s:Envelope {SOAP}><s:Header>{header}</s:Header><s:Body>{inner}</s:Body></s:Envelope>"
        )
    };
    let security = "<w:Security xmlns:w=\"urn:w\"><w:UsernameToken><w:Username>bob</w:Username>\
                    <w:Password Type=\"urn:text\">good1</w:Password></w:UsernameToken></w:Security>";
    let cases = [
        (
            soap(security, "<GetPrice><Item>shoe</Item></GetPrice>"),
            "GetPrice/Item",
            "good1",
        ),
        // Whoever signs in may be tried, as in a form, and nothing else of it.
        (
            soap("", "<LoginRequest><Email>bob@example.com</Email><Word>sunshine</Word><Lang>en</Lang></LoginRequest>"),
            "LoginRequest/Email",
            "sunshine",
        ),
        (
            "<order><item>shoe</item><payment><cvv>123</cvv></payment></order>".to_string(),
            "order/item",
            "123",
        ),
        (
            "<form><field name=\"pin\">4711</field><field id=\"password\">good1</field><field name=\"q\">shoe</field></form>".to_string(),
            "form/field/@name form/field/@id form/field[q]",
            "4711 good1",
        ),
        (
            "<p><param key='otp' value='483920'/><q>shoe</q></p>".to_string(),
            "p/param/@key p/q",
            "483920",
        ),
        (
            "<m><member><name>password</name><value><string>good1</string></value></member><q>shoe</q></m>".to_string(),
            "m/member/name m/q",
            "good1",
        ),
        // In a text of its own, and as JSON.
        (
            "<m><data><![CDATA[<login><password>good1</password></login>]]></data><q>shoe</q></m>".to_string(),
            "m/q",
            "good1",
        ),
        ("<m><data>{\"pin\": \"4711\"}</data><q>shoe</q></m>".to_string(), "m/q", "4711"),
        // And in one that is left out.
        ("<m><password>good1</password><q>&more;</q></m>".to_string(), "", "good1"),
    ];
    for (body, tried, secrets) in cases {
        let values = values_of(&request("text/xml", &body));
        let names: Vec<_> = values.inputs.iter().map(|it| &*it.name).collect();
        assert_eq!(names.join(" "), tried, "{body}");
        let its: Vec<_> = values.secrets.iter().map(|it| &*it.value).collect();
        for secret in secrets.split(' ') {
            assert!(its.contains(&secret), "{body}: {its:?}");
        }
    }
    // By what a code is asked for at any address, too.
    let body = "<VerifyRequest><code>AB12</code><lang>en</lang></VerifyRequest>";
    assert_eq!(names("text/xml", body).0, ["VerifyRequest/lang"]);
}

/// The names that are tried in a body, and all that a report of it hides.
fn tried_and_hidden(kind: &str, body: &str) -> (String, Vec<String>) {
    let values = values_of(&request(kind, body));
    let names: Vec<_> = values.inputs.into_iter().map(|it| it.name).collect();
    let hidden = values.secrets.into_iter().map(|it| it.value);
    (names.join(" "), hidden.collect())
}

// A document inside a SOAP call mostly begins on a line of its own.
#[test]
fn a_password_in_a_text_is_seen_behind_a_line_break() {
    let inner = "<login><user>bob</user><password>good1</password></login>";
    for (kind, body) in [
        (
            "text/xml",
            format!("<m><data><![CDATA[\n{inner}]]></data><q>shoe</q></m>"),
        ),
        (
            "application/json",
            json!({ "data": format!("\n  {inner}"), "q": "shoe" }).to_string(),
        ),
        (
            "application/json",
            json!({ "data": "\n{\"pin\": \"good1\"}", "q": "shoe" }).to_string(),
        ),
    ] {
        let (tried, hidden) = tried_and_hidden(kind, &body);
        assert!(["m/q", "q"].contains(&&*tried), "{body}: {tried}");
        assert_eq!(hidden, ["good1"], "{body}");
    }
}

// Axis gives each element an `id`, and others number theirs.
#[test]
fn an_attribute_takes_no_element_its_name() {
    let soap = |header: &str, inner: &str| {
        format!(
            "<s:Envelope {SOAP}><s:Header>{header}</s:Header><s:Body>{inner}</s:Body></s:Envelope>"
        )
    };
    let user = |inner: &str| format!("<user><nick>bob</nick>{inner}</user>");
    let cases = [
        (user("<password id=\"1\">sunshine</password>"), "user/nick"),
        (user("<password name=\"f2\">sunshine</password>"), "user/nick"),
        (user("<password key=\"k2\">sunshine</password>"), "user/nick"),
        (user("<password name=\"auth\">sunshine</password>"), "user/nick"),
        (user("<pin id=\"p\">sunshine</pin>"), "user/nick"),
        (user("<apiKey name=\"main\">sunshine</apiKey>"), "user/nick"),
        (
            user("<Credential name=\"bob\">sunshine</Credential>"),
            "user/nick user/Credential/@name",
        ),
        (user("<field name=\"f1\" id=\"password\">sunshine</field>"), "user/nick user/field/@name user/field/@id"),
        // Without a word, a value was gone where its element had an empty one.
        (
            "<user><password id=\"\">sunshine</password><item name=\"\">shoe</item></user>".into(),
            "user/item/@name user/item",
        ),
        // `p` is one beside a user.
        (
            "<user><username id=\"u1\">bob</username><p>sunshine</p></user>".into(),
            "user/username/@id user/username",
        ),
        (
            "<LoginRequest><user id=\"1\">bob</user><word id=\"2\">sunshine</word></LoginRequest>".into(),
            "LoginRequest/user/@id LoginRequest/user LoginRequest/word/@id",
        ),
        (
            soap("", "<addUser><nick id=\"id0\">bob</nick><password id=\"id1\">sunshine</password></addUser>"),
            "addUser/nick/@id addUser/nick",
        ),
        (
            soap("<Security><Password Id=\"x\">sunshine</Password></Security>", "<Find><q>shoe</q></Find>"),
            "Find/q",
        ),
    ];
    for (body, tried) in cases {
        let (names, hidden) = tried_and_hidden("text/xml", &body);
        assert_eq!(names, tried, "{body}");
        assert!(hidden.contains(&"sunshine".into()), "{body}: {hidden:?}");
    }
    let body = user("<token id=\"5\">eyJhbGciOi-x</token>");
    assert_eq!(tried_and_hidden("text/xml", &body).0, "user/nick");
}

// The elements say what kind of a value they have, and what stands in front of them says
// which one it is.
#[test]
fn a_key_names_what_stands_behind_it() {
    let plist = |inner: &str| {
        format!(
            "<?xml version=\"1.0\"?><!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
             \"http://www.example.com/a.dtd\"><plist version=\"1.0\"><dict>{inner}</dict></plist>"
        )
    };
    let form = |inner: &str| format!("<Request>{inner}<q>shoe</q></Request>");
    let cases = [
        (
            plist("<key>password</key><string>sunshine</string><key>username</key><string>bob</string>"),
            "plist/@version plist/dict/key plist/dict/string[2]",
        ),
        (
            plist("<key>q</key><string>shoe</string><key>logins</key><array><dict><key>pin</key><string>sunshine</string></dict></array>"),
            "plist/@version plist/dict/key plist/dict/string plist/dict/array/dict/key",
        ),
        (
            form("<field name=\"password\"><text>sunshine</text></field><field name=\"to\"><text>Ada</text></field>"),
            "Request/field/@name Request/field[to]/text Request/q",
        ),
        (
            form("<Attribute Name=\"password\"><AttributeValue>sunshine</AttributeValue></Attribute>"),
            "Request/Attribute/@Name Request/q",
        ),
        (
            form("<password name=\"a\"><value>sunshine</value></password>"),
            "Request/q",
        ),
        (
            form("<property name=\"password\" text=\"sunshine\"/>"),
            "Request/property/@name Request/q",
        ),
        // As .NET writes a dictionary.
        (
            form("<item><key><string>password</string></key><value><string>sunshine</string></value></item>"),
            "Request/item/key/string Request/q",
        ),
        ("<password><value>sunshine</value></password>".into(), ""),
        (
            form("<param><name>password</name>sunshine</param>"),
            "Request/param/name Request/q",
        ),
        // Not each `<name>` is one of a value: a price is not a code of the name `shoe`.
        (
            "<order><name>shoe</name><price>1200</price><password>sunshine</password></order>".into(),
            "order/name order/price",
        ),
    ];
    for (body, tried) in cases {
        let (names, hidden) = tried_and_hidden("application/xml", &body);
        assert_eq!(names, tried, "{body}");
        assert!(hidden.contains(&"sunshine".into()), "{body}: {hidden:?}");
    }
}

// A name is one, and a key can be that of a licence. It goes into the title of a finding,
// and the report hides it in the request.
#[test]
fn a_key_is_shown_in_no_name() {
    let of = |inner: &str| format!("<order>{inner}</order>");
    let cases = [
        (
            of("<license key=\"Zx81kQp0-22\">gold</license>"),
            "order/license",
        ),
        (
            of("<account key=\"sk_Zx81\">gold</account><account key=\"sk_Zx82\">blue</account>"),
            "order/account/@key order/account[1] order/account[2]",
        ),
        (
            of("<client><key>Zx81</key><value>gold</value></client>"),
            "order/client/key order/client/value",
        ),
        (
            of("<add key=\"Zx81\" value=\"gold\"/><add key=\"Zx82\" value=\"blue\"/>"),
            "order/add/@key order/add[1]/@value order/add[2]/@value",
        ),
        (
            of("<e><key>Zx81</key><value><s>gold</s></value></e><e><key>Zx82</key><value><s>blue</s></value></e>"),
            "order/e/key order/e[1]/value/s order/e[2]/value/s",
        ),
        (
            of("<d><key>Zx81</key><s>gold</s><key>Zx82</key><s>blue</s></d><d><q>1</q></d>"),
            "order/d/key order/d/s[1] order/d/s[2] order/d/q",
        ),
    ];
    for (body, tried) in cases {
        let (names, _) = tried_and_hidden("text/xml", &body);
        assert_eq!(names, tried, "{body}");
    }
    // Nor in what the person is told of a password.
    let body = of("<pin key=\"Zx81kQp0\"><text>sunshine</text></pin><q>shoe</q>");
    let secrets = values_of(&request("text/xml", &body)).secrets;
    let names: Vec<_> = secrets.into_iter().map(|it| it.name).collect();
    assert_eq!(names, ["order/pin/@key", "order/pin/text"]);
}

// JAX-WS calls them so where nobody said otherwise, and Axis `in0`. What they are the
// operation alone can say.
#[test]
fn values_that_nobody_named_are_left_out_or_told() {
    let soap = |inner: &str| format!("<s:Envelope {SOAP}><s:Body>{inner}</s:Body></s:Envelope>");
    let of = |operation: &str, stem: &str| {
        soap(&format!(
            "<n:{operation} xmlns:n=\"urn:x\"><{stem}0>bob</{stem}0><{stem}1>sunshine</{stem}1></n:{operation}>"
        ))
    };
    for body in [
        of("authenticateUser", "arg"),
        of("checkPassword", "arg"),
        of("changePassword", "arg"),
        of("verifyOtp", "arg"),
        of("getAccessToken", "in"),
        of("signOn", "in"),
        of("doAuth", "String_"),
        of("doLogin", "arg"),
        "<Request><Login><arg0>bob</arg0><arg1>sunshine</arg1></Login></Request>".into(),
        "<Request><doLogin><arg0>bob</arg0><arg1>sunshine</arg1></doLogin></Request>".into(),
    ] {
        let (tried, hidden) = tried_and_hidden("text/xml", &body);
        assert_eq!((&*tried, hidden), ("", vec!["sunshine".into()]), "{body}");
    }
    // Such an operation says what its other values are too: `old` alone is no password.
    for (body, tried) in [
        (
            "<ChangePassword><userName>bob</userName><old>sunshine</old></ChangePassword>",
            "ChangePassword/userName",
        ),
        (
            "<setPin><user>bob</user><text>sunshine</text></setPin>",
            "setPin/user",
        ),
    ] {
        let hidden = vec!["sunshine".to_string()];
        assert_eq!(tried_and_hidden("text/xml", body), (tried.into(), hidden));
    }
    // Where it does not, the person is told.
    for (body, tried, unnamed) in [
        (
            of("validateUser", "arg"),
            "validateUser/arg0 validateUser/arg1",
            2,
        ),
        // One without a value is not sent.
        (
            soap("<find><arg1>shoe</arg1><arg3>red</arg3></find>"),
            "find/arg1 find/arg3",
            2,
        ),
        // XML-RPC has no names but in a struct.
        (
            "<methodCall><methodName>a.find</methodName><params><param><value><string>shoe\
             </string></value></param></params></methodCall>"
                .into(),
            "methodCall/methodName methodCall/params/param/value/string",
            1,
        ),
        (
            soap("<find><q1>shoe</q1><lang>en</lang></find>"),
            "find/q1 find/lang",
            0,
        ),
        (
            soap("<find><arg0 name=\"q\">shoe</arg0></find>"),
            "find/arg0/@name find/arg0[q]",
            0,
        ),
        (
            soap("<authorizePayment><shop>shoe</shop></authorizePayment>"),
            "authorizePayment/shop",
            0,
        ),
    ] {
        let values = values_of(&request("text/xml", &body));
        let names: Vec<_> = values.inputs.iter().map(|it| &*it.name).collect();
        assert_eq!(names.join(" "), tried, "{body}");
        assert_eq!(values.unnamed, names[names.len() - unnamed..], "{body}");
    }
}

#[tokio::test]
async fn what_nobody_named_is_said_before_anything_goes_out() {
    let app = shop(|_| page("Hello".to_string())).await;
    let body = "<check><arg0>bob</arg0><arg1>sunshine</arg1></check>";
    let id = post(&app, "POST", "text/xml", body).await;
    let preview = run(&app, id, json!({ "preview": true })).await.unwrap();
    let says = "Nothing says what check/arg0, check/arg1 are. If one is a password, it goes out \
                wrong too, and an account can lock.";
    assert_eq!(
        (&preview["can_lock"], &preview["tries"][0]),
        (&json!(true), &json!(says))
    );
    let why = run(&app, id, json!({})).await.unwrap_err();
    assert!(format!("{why:?}").contains(says), "{why:?}");
}

// The names are longer than the ones that a report had before the values were tried.
#[test]
fn a_password_is_hidden_wherever_its_element_stands() {
    let security = "<Auth><u>bob</u><p>sunshine</p></Auth>";
    let soap = format!(
        "<s:Envelope {SOAP}><s:Header>{security}</s:Header><s:Body><Find><q>shoe</q></Find></s:Body></s:Envelope>"
    );
    let of = |inner: &str| format!("<Request>{inner}<item>shoe</item></Request>");
    let many: String = (0..6)
        .map(|at| format!("<pin{at}>a&amp;b{at}</pin{at}>"))
        .collect();
    for (body, tried) in [
        (of(security), "Request/item"),
        (soap, "Find/q"),
        (
            of(&format!("{many}<password>sunshine</password>")),
            "Request/item",
        ),
    ] {
        let (names, hidden) = tried_and_hidden("text/xml", &body);
        assert_eq!(names, tried, "{body}");
        assert!(hidden.contains(&"sunshine".into()), "{body}: {hidden:?}");
    }
}

// A report has the body as it was sent.
#[test]
fn a_password_of_xml_is_hidden_however_it_is_written() {
    let body = "<login><user>bob</user><password>a&amp;b&#x21;c</password></login>";
    let secrets = values_of(&request("text/xml", body)).secrets;
    let shown = text_without(body, &secrets);
    assert_eq!(
        shown,
        "<login><user>bob</user><password>[hidden]</password></login>"
    );
}
