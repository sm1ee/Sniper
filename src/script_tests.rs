use super::*;

fn header(name: &str, value: &str) -> HeaderRecord {
    HeaderRecord {
        name: name.into(),
        value: value.into(),
    }
}

fn asked(body: &[u8]) -> Request {
    Request {
        scheme: "https".into(),
        host: "example.com".into(),
        port: Some(443),
        method: "POST".into(),
        path: "/pay?a=1".into(),
        headers: vec![
            header("Host", "example.com"),
            header("X-Two", "one"),
            header("Cookie", "a=1"),
            header("x-two", "two"),
        ],
        body: Ok(Bytes::copy_from_slice(body)),
    }
}

fn answered(body: &[u8]) -> Response {
    Response {
        status: 403,
        headers: vec![header("content-type", "application/json")],
        body: Ok(Bytes::copy_from_slice(body)),
    }
}

async fn on_request(code: &str, request: Request) -> Ran {
    let ran = Script::default().run(code, request, None).await;
    ran.expect("the script has onRequest")
}

/// What `expression` is in a script, as its console.log writes it.
async fn said(expression: &str) -> String {
    let code = format!("function onRequest(request) {{ console.log({expression}); }}");
    let ran = on_request(&code, asked(b"{\"price\":5}")).await;
    match ran.done {
        Ok(_) => ran.output,
        Err(why) => why,
    }
}

#[track_caller]
fn goes(ran: Ran) -> Message {
    match ran.done {
        Ok(Done::Goes(message)) => message,
        other => panic!("the message does not go on: {other:?}"),
    }
}

fn lines(message: &Message) -> Vec<String> {
    let headers = message.headers.iter();
    headers
        .map(|it| format!("{}: {}", it.name, it.value))
        .collect()
}

#[tokio::test]
async fn a_script_changes_a_request_and_its_answer() {
    let code = r#"
        function onRequest(request) {
          const body = JSON.parse(request.body);
          body.price = 1;
          request.body = JSON.stringify(body);
          request.method = "PUT";
          request.path += "&b=2";
          request.headers["X-Sign"] = hmacSha256("my-key", request.body);
          request.headers["X-TWO"] = "1";
          delete request.headers.cookie;
        }
        const onResponse = (response, request) => {
          response.status = 200;
          response.body = response.body.replace('"role":"user"', '"role":"admin"') + request.path;
        };
    "#;
    let script = Script::default();
    let message = goes(
        script
            .run(code, asked(b"{\"price\":5}"), None)
            .await
            .unwrap(),
    );
    assert_eq!((&*message.method, &*message.path), ("PUT", "/pay?a=1&b=2"));
    assert_eq!(message.body.as_deref(), Some(&b"{\"price\":1}"[..]));
    let wrote = lines(&message);
    assert_eq!(wrote[..3], ["Host: example.com", "X-Two: 1", "x-two: two"]);
    assert!(wrote[3].starts_with("X-Sign: ") && wrote[3].len() == 8 + 64);
    assert_eq!(message.places, [Some(0), None, Some(3), None]);

    let answer = Some(answered(b"{\"role\":\"user\"}"));
    let message = goes(script.run(code, asked(b""), answer).await.unwrap());
    assert_eq!(message.status, 200);
    assert_eq!(
        message.body.as_deref(),
        Some(&b"{\"role\":\"admin\"}/pay?a=1"[..])
    );
    assert_eq!(message.places, [Some(0)]);
}

#[tokio::test]
async fn what_a_script_leaves_alone_stays_byte_for_byte() {
    let binary = b"\x00\xff\xfe\x80 text";
    for code in [
        "function onRequest(request) {}",
        "function onRequest(request) { request.body; request.headers.host; return request; }",
        "function onRequest(request) { request.body = request.body.replace('nothing', ''); }",
        "function onRequest(request) { request.body; request.bytes; }",
        "function onRequest(request) { request.body; request.bytes = request.bytes; }",
    ] {
        let message = goes(on_request(code, asked(binary)).await);
        let body = message.body.as_deref().unwrap_or(binary);
        assert_eq!(body, binary, "{code}");
        assert_eq!(message.headers, asked(b"").headers, "{code}");
    }
    let code = "function onRequest(request) { request.bytes[0] = 65; }";
    let message = goes(on_request(code, asked(binary)).await);
    assert_eq!(message.body.as_deref(), Some(&b"A\xff\xfe\x80 text"[..]));
    let code = "function onRequest(request) { request.bytes = request.bytes.subarray(5); console.log(request.body); }";
    let ran = on_request(code, asked(binary)).await;
    assert_eq!(ran.output, "text");
    assert_eq!(goes(ran).body.as_deref(), Some(&b"text"[..]));
}

#[tokio::test]
async fn headers_are_read_by_any_case_and_keep_their_order() {
    for (expression, expected) in [
        ("request.headers['x-TWO']", "one"),
        ("request.headers.none", "null"),
        ("request.headers.all('x-two')", r#"["one","two"]"#),
        (
            "'cookie' in request.headers, 'none' in request.headers",
            "true false",
        ),
        (
            "[...request.headers].map(([name]) => name).join()",
            "Host,X-Two,Cookie,x-two",
        ),
        (
            "Object.keys(request.headers)",
            r#"["Host","X-Two","Cookie"]"#,
        ),
        (
            "request.headers",
            r#"{"Host":"example.com","X-Two":"one","Cookie":"a=1"}"#,
        ),
        (
            "request.scheme, request.host, request.port",
            "https example.com 443",
        ),
    ] {
        assert_eq!(said(expression).await, expected, "{expression}");
    }
    let code = "function onRequest(request) { request.headers.add('Cookie', 'b=2'); request.headers['X-New'] = 7; delete request.headers['x-two']; }";
    let message = goes(on_request(code, asked(b"")).await);
    let expected = [
        "Host: example.com",
        "Cookie: a=1",
        "Cookie: b=2",
        "X-New: 7",
    ];
    assert_eq!(lines(&message), expected);
    let code = "function onRequest(request) { request.headers = { A: '1', B: ['2', '3'] }; }";
    let message = goes(on_request(code, asked(b"")).await);
    assert_eq!(lines(&message), ["A: 1", "B: 2", "B: 3"]);
}

/// The known answers are those of openssl.
#[tokio::test]
async fn the_helpers_give_what_others_give() {
    for (expression, expected) in [
        ("md5('abc')", "900150983cd24fb0d6963f7d28e17f72"),
        ("sha1('abc')", "a9993e364706816aba3e25717850c26c9cd0d89d"),
        (
            "sha256('abc', 'base64')",
            "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=",
        ),
        ("sha512('abc').slice(0, 32)", "ddaf35a193617abacc417349ae204131"),
        ("sha1('abc', 'bytes').length", "20"),
        // RFC 2202 and RFC 4231, the second with a key longer than a block.
        ("hmacSha1('Jefe', 'what do ya want for nothing?')", "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"),
        (
            "hmacSha256(new Uint8Array(131).fill(0xaa), 'Test Using Larger Than Block-Size Key - Hash Key First')",
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
        ),
        ("hmacSha512('Jefe', 'what do ya want for nothing?').slice(0, 32)", "164b7a7bfcf819e2e395fbe73b56e0a3"),
        // NIST SP 800-38A, the first block of CBC and of ECB.
        (
            "aesEncrypt({ mode: 'cbc', key: hexDecode('2b7e151628aed2a6abf7158809cf4f3c'), iv: hexDecode('000102030405060708090a0b0c0d0e0f'), data: hexDecode('6bc1bee22e409f96e93d7e117393172a') }).slice(0, 32)",
            "7649abac8119b246cee98e9b12e9197d",
        ),
        (
            "aesEncrypt({ mode: 'ecb', key: hexDecode('2b7e151628aed2a6abf7158809cf4f3c'), data: hexDecode('6bc1bee22e409f96e93d7e117393172a') }).slice(0, 32)",
            "3ad77bb40d7a3660a89ecaf32466ef97",
        ),
        // Test case 2 of GCM: the text and then the tag.
        (
            "aesEncrypt({ mode: 'gcm', key: new Uint8Array(16), iv: new Uint8Array(12), data: new Uint8Array(16) })",
            "0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf",
        ),
        ("aesDecrypt({ key: 'k'.repeat(24), iv: 'i'.repeat(16), data: aesEncrypt({ key: 'k'.repeat(24), iv: 'i'.repeat(16), data: '한글 text', as: 'bytes' }) })", "한글 text"),
        ("aesDecrypt({ mode: 'GCM', key: 'k'.repeat(32), iv: 'i'.repeat(16), data: aesEncrypt({ mode: 'gcm', key: 'k'.repeat(32), iv: 'i'.repeat(16), data: 'x', as: 'bytes' }) })", "x"),
        ("aesDecrypt({ key: 'k'.repeat(16), iv: 'i'.repeat(16), data: new Uint8Array(16) })", "line 1: TypeError: This was not encrypted with that key, iv and mode"),
        ("aesEncrypt({ key: 'short', iv: '', data: '' })", "line 1: TypeError: A key of AES has 16, 24 or 32 bytes, and this one 5"),
        ("base64Encode('한'), base64UrlEncode(hexDecode('fbff')), base64Decode('7ZWc'), base64UrlDecode('-_8')", "7ZWc -_8 Uint8Array(3) ed959c Uint8Array(2) fbff"),
        ("JSON.parse(base64UrlDecode('eyJzdWIiOjF9')).sub", "1"),
        ("toText(toBytes('한')), hexEncode('한')", "한 ed959c"),
        ("btoa('\\xff'), atob('/w==').charCodeAt(0)", "/w== 255"),
        ("new URLSearchParams('?a=1&a=2&b=%ED%95%9C+x').getAll('a')", r#"["1","2"]"#),
        ("String(new URLSearchParams({ q: '한 x&y' }))", "q=%ED%95%9C+x%26y"),
        ("(() => { const q = new URLSearchParams('b=1&a=2&b=3'); q.set('b', 9); q.append('c', ''); return [...q].join('|') + q; })()", "b,9|a,2|c,b=9&a=2&c="),
        ("/^[0-9a-f-]{36}$/.test(uuid())", "true"),
        ("typeof require, typeof fetch, typeof setTimeout, typeof std, typeof os, typeof native", "undefined undefined undefined undefined undefined undefined"),
        ("md5(null)", "line 1: TypeError: This takes a text or a Uint8Array, and got null"),
    ] {
        assert_eq!(said(expression).await, expected, "{expression}");
    }
}

#[tokio::test]
async fn an_error_has_its_line_in_the_code_of_the_person() {
    for (line, expected) in [
        ("null.x", "line 3: TypeError: "),
        (
            "request.host = 'other.example.com'",
            "line 3: TypeError: request.host cannot be set",
        ),
        (
            "request.url = '/x'",
            "line 3: TypeError: request has no url",
        ),
        (
            "request.path = 'http://other.example.com/'",
            "line 3: TypeError: path begins with a /",
        ),
        (
            "request.path = '/a\\r\\nX: 1'",
            "line 3: TypeError: path has a line break",
        ),
        (
            "request.method = 'GET /'",
            "line 3: TypeError: This is no method",
        ),
        (
            "request.headers['X-A'] = 'a\\r\\nX-B: 1'",
            "line 3: TypeError: This cannot be a header",
        ),
        (
            "request.headers['X-A'] = undefined",
            "line 3: TypeError: The header X-A was set to undefined",
        ),
        (
            "request.body = { a: 1 }",
            "line 3: TypeError: body is a text",
        ),
        (
            "return { status: 200 }",
            "TypeError: Return reply({ … }), drop() or nothing",
        ),
        (
            "return Promise.resolve()",
            "TypeError: The function cannot be async",
        ),
        ("throw 'only a text'", "only a text"),
    ] {
        let code = format!("const a = 1;\nfunction onRequest(request) {{\n  {line};\n}}");
        let ran = on_request(&code, asked(b"{}")).await;
        let why = ran.done.expect_err(line);
        assert!(why.starts_with(expected), "{line}: {why}");
    }
    for (code, expected) in [
        (
            "function onRequest(request) {\n  let = ;\n}",
            "line 2: SyntaxError: ",
        ),
        ("\n\nmissing()", "line 3: ReferenceError: "),
        (
            "const a = 1;",
            "it has no function onRequest and none onResponse",
        ),
        ("for (;;) {}", TOO_SLOW),
        ("import x from 'x'", "line 1: SyntaxError: "),
    ] {
        let script = Script::default();
        let why = script.engine(code).await.err().expect(code).to_string();
        assert!(why.starts_with(expected), "{code}: {why}");
    }
    let code = "function onResponse(response, request) {\n  request.path = '/';\n}";
    let script = Script::default();
    let ran = script.run(code, asked(b""), Some(answered(b""))).await;
    let why = ran.unwrap().done.unwrap_err();
    assert!(
        why.starts_with("line 2: TypeError: request was sent already"),
        "{why}"
    );
}

#[tokio::test]
async fn a_script_ends_at_its_limits_and_runs_on() {
    let code = r#"
        let n = 0;
        function onRequest(request) {
          n += 1;
          if (request.path === "/endless") for (;;);
          if (request.path === "/memory") { const a = []; for (;;) a.push(toBytes("x".repeat(1e6))); }
          if (request.path === "/deep") (function f() { f(); })();
          if (request.path === "/pattern") /^(a+)+$/.test("a".repeat(40) + "b");
          if (request.path === "/log") for (let i = 0; i < 9999; i++) console.log("한한한");
          request.headers["X-N"] = n;
        }
    "#;
    let script = Script::default();
    let went = |path: &'static str| {
        let request = Request {
            path: path.into(),
            ..asked(b"")
        };
        let script = &script;
        async move { script.run(code, request, None).await.unwrap() }
    };
    for (path, expected) in [
        ("/endless", TOO_SLOW),
        ("/memory", "out of memory"),
        ("/deep", "line 7: RangeError"),
        ("/pattern", TOO_SLOW),
    ] {
        let began = Instant::now();
        let why = went(path).await.done.unwrap_err();
        assert!(why.contains(expected), "{path}: {why}");
        assert!(began.elapsed() < 10 * CALL, "{path}");
    }
    let output = went("/log").await.output;
    assert!(output.len() > MAX_OUTPUT - 16 && output.len() <= MAX_OUTPUT);
    assert_eq!(lines(&goes(went("/").await)).last().unwrap(), "X-N: 6");

    let long = Request {
        body: Ok(vec![b'x'; MAX_BODY + 1].into()),
        ..asked(b"")
    };
    let message = goes(script.run(code, long.clone(), None).await.unwrap());
    assert_eq!(lines(&message).last().unwrap(), "X-N: 7");
    let why = on_request("function onRequest(request) { request.body; }", long).await;
    let why = why.done.unwrap_err();
    assert_eq!(why, "line 1: TypeError: the body is over 16 MB");
}

// An engine that is full has no room for an error, and throws null.
#[tokio::test]
async fn a_script_that_keeps_too_much_says_so_each_time() {
    let code =
        "const kept = []; function onRequest() { for (;;) kept.push(new Array(1000).fill({})); }";
    let script = Script::default();
    for _ in 0..3 {
        let ran = script.run(code, asked(b""), None).await.unwrap();
        let why = ran.done.unwrap_err();
        assert!(why.contains("out of memory"), "{why}");
    }
}

#[tokio::test]
async fn a_script_answers_or_drops_a_request() {
    let code = "function onRequest() { return reply({ status: 201, headers: { 'X-A': ['1', '2'] }, body: 'made' }); }";
    let ran = on_request(code, asked(b"")).await;
    let Ok(Done::Reply(reply)) = ran.done else {
        panic!("no reply: {ran:?}")
    };
    assert_eq!(
        (reply.status, lines(&reply)),
        (201, vec!["X-A: 1".into(), "X-A: 2".into()])
    );
    assert_eq!(reply.body.as_deref(), Some(&b"made"[..]));
    let ran = on_request("onRequest = () => drop()", asked(b"")).await;
    assert_eq!(ran.done, Ok(Done::Drop));
    let code = "function onResponse() { return drop(); }";
    let script = Script::default();
    let ran = script.run(code, asked(b""), Some(answered(b""))).await;
    let why = ran.unwrap().done.unwrap_err();
    assert_eq!(why, "TypeError: reply() and drop() are for onRequest");
}

#[tokio::test]
async fn a_message_kept_from_an_earlier_call_reads_nothing_of_the_next() {
    let code = r#"
        let last;
        function onRequest(request) {
          if (last) console.log(last.body);
          last = request;
        }
    "#;
    let script = Script::default();
    goes(script.run(code, asked(b"one"), None).await.unwrap());
    let why = script.run(code, asked(b"two"), None).await.unwrap().done;
    let why = why.unwrap_err();
    assert!(
        why.starts_with("line 4: TypeError: This message is gone"),
        "{why}"
    );
}

#[tokio::test]
async fn messages_that_wait_too_long_go_on_and_the_thread_ends_with_its_script() {
    let code = "let n = 0; function onRequest(request) { n += 1; for (const end = Date.now() + 700; Date.now() < end;); console.log(n); }";
    let script = Script::default();
    script.engine(code).await.unwrap();
    let calls = (0..12).map(|_| script.run(code, asked(b""), None));
    let ran = futures_util::future::join_all(calls).await;
    let ran = ran.into_iter().map(|ran| ran.unwrap().done);
    let (went, waited): (Vec<_>, Vec<_>) = ran.partition(Result::is_ok);
    assert!(went.len() >= 5 && !waited.is_empty(), "{} went", went.len());
    let why = "it waited longer than 5 s for the messages before it";
    assert!(waited.iter().all(|it| *it == Err(why.to_string())));

    let held = Arc::downgrade(&script.0);
    drop(script);
    assert!(held.upgrade().is_none(), "nothing but the rule holds it");
}
