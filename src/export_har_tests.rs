use std::io::Write as _;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Duration, Utc};
use flate2::{write::GzEncoder, Compression};
use http::{HeaderMap, HeaderName, HeaderValue};

use super::*;
use crate::{
    config::AppConfig,
    import::requests_in,
    model::{HeaderRecord, ObservedSocketPeer, ObservedSocketPeerRoute},
};

const COOKIE: &str = "sess_4b1f0c77a9d24e6f8a31";
const TOKEN: &str = "tok_9f8e7d6c5b4a39281706f5e4d3c2b1a0";

async fn fixture() -> (Arc<AppState>, Arc<SessionContext>) {
    let state = AppState::new(AppConfig {
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 1_000,
        max_transaction_entries: 1_000,
        body_preview_bytes: 1 << 20,
        data_dir: std::env::temp_dir().join(format!("sniper-har-{}", Uuid::new_v4())),
    });
    let state = Arc::new(state.unwrap());
    let session = state.session().await;
    (state, session)
}

fn header_map(headers: &[(&str, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let name = HeaderName::from_bytes(name.as_bytes()).unwrap();
        map.append(name, HeaderValue::from_str(value).unwrap());
    }
    map
}

fn message(headers: &[(&str, &str)], body: &[u8]) -> MessageRecord {
    let mut message = MessageRecord::from_headers_and_body(&header_map(headers), body, 1 << 20);
    // In their order, as a row of HTTP/1.1 has them.
    let header = |(name, value): &(&str, &str)| HeaderRecord {
        name: name.to_string(),
        value: value.to_string(),
    };
    message.headers = headers.iter().map(header).collect();
    message
}

fn row(
    (method, address): (&str, &str),
    request: MessageRecord,
    answer: Option<(u16, MessageRecord)>,
) -> TransactionRecord {
    let (scheme, rest) = address.split_once("://").unwrap();
    let at = rest.find('/').unwrap();
    let (status, response) = answer.unzip();
    let mut record = TransactionRecord::http(
        "2026-12-24T10:00:00.123456Z".parse().unwrap(),
        method.into(),
        scheme.into(),
        rest[..at].into(),
        rest[at..].into(),
        status,
        12,
        request,
        response,
        Vec::new(),
        None,
        None,
    );
    record.http_version = Some("HTTP/1.1".into());
    record.response_http_version = record.response.as_ref().map(|_| "HTTP/1.1".into());
    record
}

async fn saved(
    (state, session): &(Arc<AppState>, Arc<SessionContext>),
    ids: Vec<Uuid>,
    sign_ins: bool,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let answer = answer(Arc::clone(state), Arc::clone(session), ids, sign_ins).await;
    let (head, body) = answer.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (head.status, head.headers, body.to_vec())
}

async fn keep(session: &SessionContext, record: TransactionRecord) -> Uuid {
    let id = record.id;
    session.store.insert(record).await;
    id
}

/// Every field that HAR 1.2 asks for, by its kind.
fn check_fields(file: &[u8]) -> Value {
    let file: Value = serde_json::from_slice(file).unwrap();
    let has = |of: &Value, texts: &[&str], numbers: &[&str], lists: &[&str]| {
        for name in texts {
            assert!(of[name].is_string(), "{name} in {of}");
        }
        for name in numbers {
            assert!(of[name].is_i64(), "{name} in {of}");
        }
        for name in lists {
            assert!(of[name].is_array(), "{name} in {of}");
        }
    };
    let pairs = |list: &Value| {
        for pair in list.as_array().unwrap() {
            has(pair, &["name", "value"], &[], &[]);
        }
    };
    let log = &file["log"];
    has(log, &["version", "comment"], &[], &["entries"]);
    has(&log["creator"], &["name", "version"], &[], &[]);
    assert_eq!(log["version"], "1.2");
    for entry in log["entries"].as_array().unwrap() {
        has(entry, &["startedDateTime"], &["time"], &[]);
        DateTime::parse_from_rfc3339(entry["startedDateTime"].as_str().unwrap()).unwrap();
        assert!(entry["cache"].is_object());
        let timings = &entry["timings"];
        has(timings, &[], &["send", "wait", "receive"], &[]);
        assert_eq!(timings["wait"], entry["time"]);
        let sizes = ["headersSize", "bodySize"];
        let lists = ["cookies", "headers"];
        let request = &entry["request"];
        has(request, &["method", "url", "httpVersion"], &sizes, &lists);
        let response = &entry["response"];
        let texts = ["statusText", "httpVersion", "redirectURL"];
        has(response, &texts, &["status"], &lists);
        has(response, &[], &sizes, &[]);
        has(&response["content"], &["mimeType"], &["size"], &[]);
        for list in [
            &request["cookies"],
            &request["headers"],
            &request["queryString"],
            &response["cookies"],
            &response["headers"],
        ] {
            pairs(list);
        }
        if let Some(data) = request.get("postData") {
            has(data, &["mimeType", "text"], &[], &["params"]);
            pairs(&data["params"]);
        }
    }
    file
}

/// Numbers that look random and are the same each time.
struct Dice(u64);

impl Dice {
    fn under(&mut self, most: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % most as u64) as usize
    }

    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.under(all.len())]
    }

    fn body(&mut self) -> (&'static str, Vec<u8>) {
        let length = self.under(3_000);
        match self.under(6) {
            0 => ("text/plain", Vec::new()),
            1 => (
                "image/png",
                (0..length).map(|_| self.under(256) as u8).collect(),
            ),
            2 => (
                "application/json",
                "{\"a\":\"\u{d55c}\u{1f600}\\n\"}\r\n".into(),
            ),
            // No UTF-8, though it is text.
            3 => (
                "text/html; charset=euc-kr",
                b"<p>\xc7\xd1\xb1\xdb</p>".to_vec(),
            ),
            4 => (
                "application/x-www-form-urlencoded",
                b"a=1&b=%20x+y&a=2".to_vec(),
            ),
            _ => ("text/html", "<p>\t\u{e9} \u{2028}</p>".repeat(20).into()),
        }
    }

    fn row(&mut self) -> TransactionRecord {
        let is_later = self.under(3) == 0;
        let version = if is_later { "HTTP/2" } else { "HTTP/1.1" };
        let host = self.of(&[
            "example.com",
            "example.com:8443",
            "127.0.0.1:81",
            "[::1]:82",
        ]);
        let path = self.of(&["/", "/a/../b?x=1&x=%2F&y", "/\u{d55c} ?q=<\">", "/?", "//x"]);
        let mut sent = vec![("X-A", "1"), ("Accept", "*/*"), ("x-a", ""), ("X-A", " 1 ")];
        if !is_later {
            sent.insert(self.under(3), ("Host", host));
        }
        sent.extend((self.under(2) == 0).then_some(("Cookie", "a=1; b=x=y;c")));
        let (kind, body) = self.body();
        sent.push(("Content-Type", kind));
        let packed = gzip(&body);
        let request = match self.under(4) {
            0 => {
                // One that a client compressed stays as it came.
                sent.push(("Content-Encoding", "gzip"));
                let mut request =
                    message(&sent[..sent.len() - 1], &[&packed[..], &[0xff]].concat());
                request.headers.push(HeaderRecord {
                    name: "Content-Encoding".into(),
                    value: "gzip".into(),
                });
                request
            }
            _ => message(&sent, &body),
        };
        let (kind, body) = self.body();
        let mut answered = vec![
            ("Set-Cookie", "a=1; Path=/; HttpOnly"),
            ("content-type", kind),
            (
                "Set-Cookie",
                "b=2; Expires=Thu, 01 Jan 2026 00:00:00 GMT; Secure",
            ),
        ];
        let answer = match self.under(5) {
            0 => None,
            // An empty one says nowhere that it was compressed.
            1 if !body.is_empty() => {
                answered.push(("Content-Encoding", "gzip"));
                Some(message(&answered, &gzip(&body)))
            }
            2 => {
                let mut cut = message(&answered, &body);
                let map = header_map(&answered);
                let most = body.len() / 2;
                let kept = MessageRecord::from_answer(&map, &body, body.len(), most, true).0;
                cut.body_preview = kept.body_preview;
                cut.body_encoding = kept.body_encoding;
                cut.preview_truncated = kept.preview_truncated;
                Some(cut)
            }
            _ => Some(message(&answered, &body)),
        };
        let status = self.of(&[200, 204, 302, 404, 599, 701]);
        let method = self.of(&["GET", "POST", "PATCH", "M-SEARCH"]);
        let address = format!("{}://{host}{path}", self.of(&["http", "https"]));
        let mut row = row((method, &address), request, answer.map(|it| (status, it)));
        row.started_at += Duration::microseconds(self.under(1 << 30) as i64);
        row.duration_ms = self.under(9_000) as u64;
        row.http_version = Some(version.into());
        row.response_http_version = row.response.as_ref().map(|_| version.into());
        row.user_note = (self.under(4) == 0).then(|| "Look\nhere \u{d55c}".into());
        row
    }
}

fn gzip(body: &[u8]) -> Vec<u8> {
    let mut packed = GzEncoder::new(Vec::new(), Compression::fast());
    packed.write_all(body).unwrap();
    packed.finish().unwrap()
}

/// All that a file can say of a row.
fn says(row: &TransactionRecord) -> Value {
    json!([
        row.started_at,
        row.duration_ms,
        row.method,
        row.scheme,
        row.host,
        row.path,
        row.http_version,
        row.request,
        row.status,
        row.response_http_version,
        row.response,
        row.user_note,
    ])
}

#[tokio::test]
async fn what_is_saved_comes_in_again_as_it_was() {
    let its = fixture().await;
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
    let mut rows: Vec<_> = (0..300).map(|_| dice.row()).collect();
    let mut ids = Vec::new();
    for row in &rows {
        ids.push(keep(&its.1, row.clone()).await);
    }
    let (status, _, file) = saved(&its, ids, true).await;
    assert_eq!(status, StatusCode::OK);
    check_fields(&file);
    let again = requests_in(&file);
    rows.sort_by_key(|row| row.started_at);
    assert_eq!(again.len(), rows.len());
    for (row, again) in rows.iter().zip(&again) {
        assert_eq!(says(row), says(again));
    }
}

// Its pseudo-headers and its data URLs are in no row, and several Set-Cookie
// stand in one with line breaks.
#[tokio::test]
async fn a_file_of_chrome_s_goes_through() {
    let entry = |url: &str, response: Value| {
        json!({
            "_connectionId": "7", "_initiator": { "type": "other" }, "_priority": "High",
            "_resourceType": "document", "cache": {}, "connection": "443",
            "request": {
                "method": "POST", "url": url, "httpVersion": "http/2.0",
                "headers": [
                    { "name": ":authority", "value": "example.com" }, { "name": ":path", "value": "/a?b=1" },
                    { "name": "content-type", "value": "application/x-www-form-urlencoded" },
                    { "name": "cookie", "value": "a=1; b=2" },
                ],
                "queryString": [{ "name": "b", "value": "1" }],
                "cookies": [{ "name": "a", "value": "1", "path": "/", "domain": "example.com",
                              "expires": "2027-01-01T00:00:00.000Z", "httpOnly": true, "secure": true }],
                "headersSize": -1, "bodySize": 5,
                "postData": { "mimeType": "application/x-www-form-urlencoded", "text": "x=1+2",
                              "params": [{ "name": "x", "value": "1+2" }] },
            },
            "response": response,
            "serverIPAddress": "127.0.0.1", "startedDateTime": "2026-12-24T10:00:00.123Z",
            "time": 41.7, "timings": { "blocked": 1.2, "dns": -1, "ssl": -1, "connect": -1,
                "send": 0.1, "wait": 40.0, "receive": 0.4, "_blocked_queueing": 0.9 },
        })
    };
    let picture = STANDARD.encode(b"\x89PNG\r\n\x1a\n\0\0");
    let answered = json!({
        "status": 302, "statusText": "", "httpVersion": "http/2.0",
        "headers": [{ "name": "set-cookie", "value": "a=1; Path=/\nb=2" },
                    { "name": "location", "value": "/next" }, { "name": "content-type", "value": "image/png" }],
        "cookies": [], "redirectURL": "/next", "headersSize": -1, "bodySize": -1, "_transferSize": 90,
        "content": { "size": 10, "mimeType": "image/png", "text": picture, "encoding": "base64" },
    });
    let none = json!({
        "status": 0, "statusText": "", "httpVersion": "", "headers": [], "cookies": [],
        "content": { "size": 0, "mimeType": "x-unknown" }, "redirectURL": "",
        "headersSize": -1, "bodySize": -1, "_transferSize": 0, "_error": "net::ERR_ABORTED",
    });
    let file = json!({ "log": {
        "version": "1.2", "creator": { "name": "WebInspector", "version": "537.36" },
        "pages": [{ "startedDateTime": "2026-12-24T10:00:00.000Z", "id": "page_1", "title": "",
                    "pageTimings": { "onContentLoad": 1, "onLoad": 2 } }],
        "entries": [entry("https://example.com/a?b=1", answered), entry("https://example.com/b", none),
                    entry("data:image/png;base64,AAAA", json!({}))],
    }});
    let its = fixture().await;
    let (rows, mut ids) = (requests_in(file.to_string().as_bytes()), Vec::new());
    for row in &rows {
        ids.push(keep(&its.1, row.clone()).await);
    }
    let (_, headers, again) = saved(&its, ids, true).await;
    let shown = check_fields(&again);
    assert_eq!(
        headers["content-disposition"],
        "attachment; filename=\"example.com.har\""
    );
    let by_time = |rows: &[TransactionRecord]| rows.iter().map(says).collect::<Vec<_>>();
    assert_eq!(
        (rows.len(), by_time(&requests_in(&again))),
        (2, by_time(&rows))
    );
    let [first, second] = [0, 1].map(|at| &shown["log"]["entries"][at]);
    let response = &first["response"];
    assert_eq!(response["cookies"].as_array().unwrap().len(), 2);
    assert_eq!(
        (&response["redirectURL"], &response["statusText"]),
        (&json!("/next"), &json!("Found"))
    );
    assert_eq!(
        first["request"]["postData"]["params"],
        json!([{ "name": "x", "value": "1 2" }])
    );
    assert_eq!(second["response"]["status"], 0);
}

#[tokio::test]
async fn a_file_for_others_hides_what_a_report_hides() {
    let its = fixture().await;
    let jwt = concat!(
        "eyJhbGciOiJIUzI1NiJ9",
        ".eyJzdWIiOiI0MiJ9",
        ".c2lnbmF0dXJlLW9mLWl0"
    );
    let cookie = format!("theme=dark; session={COOKIE}");
    let form = b"user=alice&password=Winter-is-2026&page=2\r\n";
    let page = format!("<p>\r\nHello</p>\r\n<script>var t = '{COOKIE}'; n = 1</script>");
    let mut sign_in = row(
        (
            "POST",
            &format!("https://example.com/in?lang=en&access_token={TOKEN}"),
        ),
        message(
            &[
                ("Host", "example.com"),
                ("Cookie", &cookie),
                ("Authorization", &format!("Bearer {jwt}")),
                ("Content-Type", "application/x-www-form-urlencoded"),
            ],
            form,
        ),
        Some((
            200,
            message(
                &[
                    ("Content-Type", "text/html"),
                    ("Set-Cookie", &format!("session={COOKIE}; Path=/; HttpOnly")),
                ],
                page.as_bytes(),
            ),
        )),
    );
    sign_in.user_note = Some(format!("Try {TOKEN} as bob"));
    let get = |path: &str, kind: &str, body: &[u8]| {
        let (sent, answered) = ([("Host", "example.com")], [("Content-Type", kind)]);
        let answer = Some((200, message(&answered, body)));
        let address = format!("https://example.com{path}");
        row(("GET", &address), message(&sent, b""), answer)
    };
    let picture = b"\x89PNG\r\n\x1a\n\0\0\xff";
    let with_a_token = [&picture[..], COOKIE.as_bytes()].concat();
    let plain = "a\r\n\tb \u{d55c} ".repeat(3);
    let large = "x ".repeat(report::TO_CLEAN / 2 + 1);
    let mut rows = vec![
        sign_in,
        get("/a.txt", "text/plain", plain.as_bytes()),
        get("/ko", "text/html; charset=euc-kr", b"<p>\xc7\xd1</p>"),
        get("/a.png", "image/png", picture),
        get("/b.png", "image/png", &with_a_token),
        get("/a.bin", "application/octet-stream", b"\0\xff\x01"),
        // What stands beside the error can be anything, so its report has none of it.
        get("/fail", "text/plain", b"Traceback (most recent call last):\n  File \"/srv/app.py\", line 3, in run\n    db.login(pin)\nValueError: 4711"),
        get("/large", "text/plain", b""),
    ];
    let body = rows[7].response.as_mut().unwrap();
    (body.body_size, body.body_preview) = (large.len(), large);
    let mut ids = Vec::new();
    for (index, mut row) in rows.into_iter().enumerate() {
        row.started_at += Duration::seconds(index as i64);
        ids.push(keep(&its.1, row).await);
    }

    let (_, _, whole) = saved(&its, ids.clone(), true).await;
    let whole = String::from_utf8(whole).unwrap();
    for secret in [COOKIE, TOKEN, jwt, "Winter-is-2026"] {
        assert!(whole.contains(secret), "{secret}");
    }
    let (_, _, file) = saved(&its, ids, false).await;
    let text = String::from_utf8(file.clone()).unwrap();
    for secret in [
        COOKIE,
        TOKEN,
        jwt,
        "Winter-is-2026",
        "4711",
        &STANDARD.encode(&with_a_token),
    ] {
        assert!(!text.contains(secret), "{secret} is in the file");
    }
    let file = check_fields(&file);
    let entries = file["log"]["entries"].as_array().unwrap();
    let request = &entries[0]["request"];
    assert_eq!(
        request["url"],
        "https://example.com/in?lang=en&access_token=[hidden]"
    );
    assert_eq!(
        request["queryString"][0],
        json!({ "name": "lang", "value": "en" })
    );
    assert_eq!(request["cookies"][0]["value"], "[hidden]");
    assert_eq!(request["headers"][0]["value"], "example.com");
    assert_eq!(
        request["postData"]["text"],
        "user=alice&password=[hidden]&page=2\r\n"
    );
    let answer = &entries[0]["response"];
    let shown = "<p>\r\nHello</p>\r\n<script>var t = '[hidden]'; n = 1</script>";
    assert_eq!(answer["content"]["text"], shown);
    assert_eq!(
        answer["cookies"][0],
        json!({ "name": "session", "value": "[hidden]",
        "path": "/", "httpOnly": true, "secure": false })
    );
    assert_eq!(entries[0]["comment"], "Try [hidden] as bob");
    let content = |at: usize| &entries[at]["response"]["content"];
    // The rest is there to the byte.
    assert_eq!(content(1)["text"], plain);
    let decoded = |at: usize| {
        STANDARD
            .decode(content(at)["text"].as_str().unwrap())
            .unwrap()
    };
    assert_eq!(decoded(2), b"<p>\xc7\xd1</p>");
    assert_eq!(decoded(3), picture);
    for (at, why) in [
        (4, "nobody can look for sign-ins in it"),
        (5, "nobody can look for sign-ins in it"),
        (6, "it can have passwords"),
        (7, "it is too large to look for sign-ins in it"),
    ] {
        assert_eq!(content(at)["text"], "", "{at}");
        assert_eq!(content(at)["comment"], format!("Left out: {why}."), "{at}");
    }
    let says = file["log"]["comment"].as_str().unwrap();
    assert!(says.ends_with("4 bodies are left out."), "{says}");
}

#[tokio::test]
async fn what_a_file_has_no_place_for_is_counted() {
    let its = fixture().await;
    let upgrade = [
        ("Host", "example.com"),
        ("Connection", "Upgrade"),
        ("Upgrade", "websocket"),
    ];
    let socket = row(
        ("GET", "https://example.com/ws"),
        message(&upgrade, b""),
        Some((101, message(&[("Upgrade", "websocket")], b""))),
    );
    let sent = message(&[("Host", "example.com:81")], b"");
    let mut changed = row(
        ("GET", "http://example.com:81/a#b"),
        sent.clone(),
        Some((200, message(&[], b"of a rule"))),
    );
    changed.original_response = Some(message(&[], b"of the server"));
    changed.original_status = Some(500);
    let peer = Some("127.0.0.1:81".parse().unwrap());
    changed.observed_socket_peer = Some(ObservedSocketPeer::from_remote_addr(
        Utc::now(),
        ObservedSocketPeerRoute::Direct,
        peer,
    ));
    let mut tunnel = row(("CONNECT", "https://example.com/"), sent, None);
    tunnel.kind = TrafficKind::Tunnel;
    let mut ids = Vec::new();
    for row in [socket, changed, tunnel] {
        ids.push(keep(&its.1, row).await);
    }
    let tunnel = ids[2];
    ids.push(Uuid::new_v4());
    let (_, headers, file) = saved(&its, ids, true).await;
    let file = check_fields(&file);
    assert_eq!(
        headers["content-disposition"],
        "attachment; filename=\"sniper.har\""
    );
    assert_eq!(
        file["log"]["comment"],
        "2 requests. With sign-ins. 1 CONNECT tunnel is left out. \
         The messages of 1 WebSocket are left out. 1 request is not there any more."
    );
    let entry = &file["log"]["entries"][1];
    assert_eq!(entry["request"]["url"], "http://example.com:81/a%23b");
    assert_eq!(entry["serverIPAddress"], "127.0.0.1");
    assert_eq!(
        (
            &entry["response"]["status"],
            &entry["response"]["content"]["text"]
        ),
        (&json!(500), &json!("of the server"))
    );

    for (ids, why) in [
        (vec![tunnel], "no place for a CONNECT tunnel"),
        (vec![], "no such request"),
    ] {
        let (status, _, said) = saved(&its, ids, true).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(String::from_utf8(said).unwrap().contains(why));
    }
}

#[tokio::test]
async fn the_rows_are_named_or_found_by_the_filters_of_the_list() {
    use hyper::service::Service as _;

    let (state, session) = fixture().await;
    let mut ids = Vec::new();
    for path in ["a", "b", "c"] {
        let address = format!("https://example.com/{path}");
        let sent = message(&[("Cookie", &format!("s={COOKIE}"))], b"");
        ids.push(keep(&session, row(("GET", &address), sent, None)).await);
    }
    let (token, _messages) = (state.agents).begin(session.id(), crate::agent::Kind::Claude);
    let app = crate::api::router(Arc::clone(&state));
    let ask = async |method: &str, query: &str, by_the_agent: bool| {
        let mut request = axum::extract::Request::builder()
            .method(method)
            .uri(format!("/api/transactions-har{query}"))
            .header("host", "127.0.0.1");
        if by_the_agent {
            request = request.header(crate::agent::RUN_HEADER, &token);
        }
        let app = hyper_util::service::TowerToHyperService::new(app.clone());
        let answer = app.call(request.body(Body::empty()).unwrap()).await;
        let (head, body) = answer.unwrap().into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (head.status, String::from_utf8(body.to_vec()).unwrap())
    };
    let paths = |file: &str| -> Vec<String> {
        let rows = requests_in(file.as_bytes());
        rows.into_iter().map(|row| row.path).collect()
    };
    assert_eq!(paths(&ask("GET", "", false).await.1), ["/a", "/b", "/c"]);
    assert_eq!(paths(&ask("GET", "?q=/b", false).await.1), ["/b"]);
    // The newest two, as in the list, but in the order they were sent.
    assert_eq!(paths(&ask("GET", "?limit=2", false).await.1), ["/b", "/c"]);
    let named = format!("?ids={},{}&sign_ins=true", ids[2], ids[0]);
    let (status, file) = ask("GET", &named, false).await;
    assert_eq!(
        (status, paths(&file)),
        (StatusCode::OK, vec!["/a".into(), "/c".into()])
    );
    assert!(file.contains(COOKIE));
    // A window asks this first, or a refusal would be what is saved.
    assert_eq!(
        ask("HEAD", &named, false).await,
        (StatusCode::OK, String::new())
    );
    assert_eq!(ask("HEAD", "?q=none", false).await.0, StatusCode::NOT_FOUND);
    assert_eq!(ask("GET", "?ids=7", false).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        ask("GET", "?status_range=9", false).await.0,
        StatusCode::BAD_REQUEST
    );

    assert_eq!(ask("GET", &named, true).await.0, StatusCode::FORBIDDEN);
    let (status, file) = ask("GET", &named.replace("true", "false"), true).await;
    assert_eq!((status, file.contains(COOKIE)), (StatusCode::OK, false));
}
