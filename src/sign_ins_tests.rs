use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};

use super::*;
use crate::{
    config::AppConfig,
    model::{MessageRecord, REPLAY_NOTE},
    session::SessionContext,
    state::AppState,
};

// No key that a scanner of this repository could take for a real one.
const A: &str = "sid=3f9a8b7c6d5e4f3a2b1c";
const B: &str = "sid=9c8b7a6d5e4f3a2b1c0d";
const NEWER_B: &str = "sid=7d1e2f3a4b5c6d7e8f90";

fn value_of(cookie: &str) -> &str {
    cookie.split_once('=').unwrap().1
}

fn headers(lines: &[(&str, &str)]) -> Vec<HeaderRecord> {
    let header = |(name, value): &(&str, &str)| HeaderRecord {
        name: name.to_string(),
        value: value.to_string(),
    };
    lines.iter().map(header).collect()
}

fn message(lines: &[(&str, &str)]) -> MessageRecord {
    let mut message = MessageRecord::from_headers_and_body(&Default::default(), &[], 0);
    message.headers = headers(lines);
    message
}

/// A request to a URL and its answer.
fn row(url: &str, sent: &[(&str, &str)], status: u16, got: &[(&str, &str)]) -> TransactionRecord {
    let (scheme, rest) = url.split_once("://").unwrap();
    let (host, path) = rest.split_at(rest.find('/').unwrap());
    TransactionRecord::http(
        Utc::now(),
        "GET".to_string(),
        scheme.to_string(),
        host.to_string(),
        path.to_string(),
        Some(status),
        1,
        message(sent),
        Some(message(got)),
        Vec::new(),
        None,
        None,
    )
}

fn draft(scheme: &str, host: &str, lines: &[(&str, &str)]) -> EditableRequest {
    EditableRequest {
        scheme: scheme.to_string(),
        host: host.to_string(),
        method: "GET".to_string(),
        path: "/".to_string(),
        headers: headers(lines),
        body: String::new(),
        body_encoding: BodyEncoding::Utf8,
        preview_truncated: false,
    }
}

fn to(host: &str, port: &str) -> RequestTargetOverride {
    RequestTargetOverride {
        scheme: String::new(),
        host: host.to_string(),
        port: port.to_string(),
    }
}

fn request_of(answer: &str) -> EditableRequest {
    let answer: Value = serde_json::from_str(answer).unwrap();
    serde_json::from_value(answer["request"].clone()).unwrap()
}

struct App {
    config: AppConfig,
    state: Arc<AppState>,
}

impl App {
    fn new() -> Self {
        let any: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let config = AppConfig {
            proxy_addr: any,
            ui_addr: any,
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
            data_dir: std::env::temp_dir().join(format!("sniper-sign-ins-{}", Uuid::new_v4())),
        };
        let state = Arc::new(AppState::new(config.clone()).unwrap());
        Self { config, state }
    }

    fn start_again(&mut self) {
        self.state = Arc::new(AppState::new(self.config.clone()).unwrap());
    }

    async fn session(&self, name: &str) -> Arc<SessionContext> {
        let made = self.state.create_inactive_session(Some(name.into())).await;
        let id = made.unwrap().id;
        let session = self.state.writable_session_context(Some(id)).await;
        session.unwrap()
    }

    fn file(&self, session: Uuid) -> PathBuf {
        let sessions = self.config.data_dir.join("sessions");
        sessions.join(session.to_string()).join(FILE)
    }

    async fn save(
        &self,
        session: &SessionContext,
        name: &str,
        row: TransactionRecord,
    ) -> Answer<u64> {
        let id = row.id;
        session.store.insert(row).await;
        let row = session.store.get(id).await.unwrap();
        let saved = self.state.sign_ins.save(session.id(), name, &row).await;
        saved.map(|_| row.sequence)
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> (u16, String) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = crate::api::router(self.state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut request = client.request(method.parse().unwrap(), format!("http://{addr}{path}"));
        if !body.is_null() {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let answer = (response.status().as_u16(), response.text().await.unwrap());
        server.abort();
        answer
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.config.data_dir);
    }
}

#[test]
fn a_sign_in_stands_where_the_old_one_stood() {
    let old = [
        ("Host", "shop.example.com"),
        ("Cookie", "sid=1"),
        ("Accept", "*/*"),
        ("Authorization", "Bearer abc"),
        ("X-Trace", "7"),
        ("Cookie", "theme=dark"),
    ];
    let mut request = headers(&old);
    let sign_in = headers(&[("authorization", "Bearer new"), ("cookie", B)]);
    put(&mut request, &sign_in);
    let expected = [
        ("Host", "shop.example.com"),
        ("authorization", "Bearer new"),
        ("cookie", B),
        ("Accept", "*/*"),
        ("X-Trace", "7"),
    ];
    assert_eq!(request, headers(&expected));

    put(&mut request, &[]);
    let signed_out = [
        ("Host", "shop.example.com"),
        ("Accept", "*/*"),
        ("X-Trace", "7"),
    ];
    assert_eq!(request, headers(&signed_out));

    // One that was signed out has no place for it but the end.
    put(&mut request, &headers(&[("Cookie", A)]));
    assert_eq!(request.last(), headers(&[("Cookie", A)]).first());

    // What an app sends there while nobody is signed in is no credential.
    let own = headers(&[("X-Session-Id", value_of(B))]);
    for nobody in ["null", "guest", "0", "", "§null§"] {
        let mut request = headers(&[("Host", "x"), ("x-session-id", nobody), ("Accept", "*/*")]);
        put(&mut request, &own);
        let signed_in = [
            ("Host", "x"),
            ("X-Session-Id", value_of(B)),
            ("Accept", "*/*"),
        ];
        assert_eq!(request, headers(&signed_in), "{nobody}");
        let text = format!("GET / HTTP/1.1\nx-session-id: {nobody}\nHost: x\n\n");
        let signed_in = format!("GET / HTTP/1.1\nX-Session-Id: {}\nHost: x\n\n", value_of(B));
        assert_eq!(put_in_text(&text, &own), signed_in);
    }
}

#[test]
fn a_sign_in_changes_only_its_lines_of_a_text() {
    let new = headers(&[("Cookie", B)]);
    for (text, expected) in [
        (
            "POST /§1§ HTTP/1.1\r\nHost: x\r\ncookie: sid=1\r\nX-Half\r\nAuthorization: Bearer 1\r\n\r\nCookie: body\r\n\r\n",
            "POST /§1§ HTTP/1.1\r\nHost: x\r\nCookie: NEW\r\nX-Half\r\n\r\nCookie: body\r\n\r\n",
        ),
        ("GET / HTTP/1.1\nHost:x", "GET / HTTP/1.1\nHost:x\nCookie: NEW"),
        ("GET / HTTP/1.1\nHost: x\n", "GET / HTTP/1.1\nHost: x\nCookie: NEW\n"),
        ("GET / HTTP/1.1\nCookie: a=1\n\n", "GET / HTTP/1.1\nCookie: NEW\n\n"),
    ] {
        assert_eq!(put_in_text(text, &new), expected.replace("NEW", B), "{text}");
    }
    // A line that only looks like a header.
    let line = "GET /api-key/a:3f9a8b7c6d5e4f3a2b1c";
    assert_eq!(put_in_text(line, &[]), line);
    assert_eq!(hidden_in_text(line), line);
    let signed_out = put_in_text("GET / HTTP/1.1\nCookie: a=1\nHost: x\n\nb", &[]);
    assert_eq!(signed_out, "GET / HTTP/1.1\nHost: x\n\nb");
    assert_eq!(
        put_in_text("GET / HTTP/1.1\nCookie: a=1", &[]),
        "GET / HTTP/1.1"
    );

    let text = format!("GET / HTTP/1.1\nCookie: {A}; a=1\nAuthorization: Bearer abc\nHost: x\n\nb");
    let shown = "GET / HTTP/1.1\nCookie: sid=<hidden>; a=<hidden>\nAuthorization: Bearer <hidden>\nHost: x\n\nb";
    assert_eq!(hidden_in_text(&text), shown);
}

#[test]
fn newer_values_leave_the_rest_of_a_request_as_it_was_tried() {
    let tried = "role=admin; theme=dark; XSRF-TOKEN=1; acting_user=bob; mfa=wrong";
    let tried = format!("{A}; {tried}");
    let mut request = headers(&[
        ("Host", "shop.example.com"),
        ("Cookie", &tried),
        ("X-Csrf-Token", "1"),
        ("X-Forwarded-For", "127.0.0.1"),
    ]);
    let now = "role=user; theme=light; XSRF-TOKEN=2; acting_user=carl; \
               mfa=5c6b7a8d9e0f1a2b3c4d5e6f; lang=en";
    let now = format!("{B}; {now}");
    renew(&mut request, &headers(&[("cookie", &now)]));
    // The header against forgery is in no sign-in, and has to say what the
    // cookie says.
    let renewed = "role=admin; theme=dark; XSRF-TOKEN=1; acting_user=bob; mfa=wrong";
    let renewed = format!("{B}; {renewed}");
    let expected = [
        ("Host", "shop.example.com"),
        ("Cookie", &*renewed),
        ("X-Csrf-Token", "1"),
        ("X-Forwarded-For", "127.0.0.1"),
    ];
    assert_eq!(request, headers(&expected));

    // It goes out as it is written, and many servers read it.
    let mut blank = headers(&[("Cookie ", A)]);
    renew(&mut blank, &headers(&[("cookie", B)]));
    assert_eq!(blank, headers(&[("Cookie ", B)]));
}

#[test]
fn split_cookies_are_one_header() {
    // HTTP/2 lets a client send a header for each cookie, and an HTTP/1.1
    // client can send two as well.
    let split = [
        (":authority", "shop.example.com"),
        ("cookie", A),
        ("x-api-key", "k-1"),
        ("cookie", "theme=dark"),
        ("cookie", " "),
    ];
    let joined = format!("{A}; theme=dark");
    let expected = [("cookie", joined.as_str()), ("x-api-key", "k-1")];
    assert_eq!(of(&headers(&split)), headers(&expected));
}

#[test]
fn only_an_answer_for_nobody_looks_signed_out() {
    for (url, status, location, signed_out) in [
        ("https://shop.example.com/me", 401, None, true),
        ("https://shop.example.com/me", 403, None, false),
        ("https://shop.example.com/me", 200, Some("/login"), false),
        ("https://shop.example.com/me", 302, None, false),
        (
            "https://shop.example.com/me",
            302,
            Some("/login?next=/me"),
            true,
        ),
        (
            "https://shop.example.com/me",
            302,
            Some("/login?next=https://shop.example.com/me"),
            true,
        ),
        (
            "https://shop.example.com/me",
            303,
            Some("/users/sign_in"),
            true,
        ),
        (
            "https://shop.example.com/me",
            302,
            Some("/Account/LogIn.aspx"),
            true,
        ),
        ("https://shop.example.com/me", 302, Some("login"), true),
        (
            "https://shop.example.com/me",
            302,
            Some("https://login.example.com/"),
            true,
        ),
        (
            "https://shop.example.com/",
            302,
            Some("//login.example.com/"),
            true,
        ),
        (
            "https://shop.example.com/me",
            302,
            Some("https://id.example.com/oauth2/v1/authorize?client_id=1"),
            true,
        ),
        (
            "https://shop.example.com/me",
            302,
            Some("/orders?from=login"),
            false,
        ),
        ("https://shop.example.com/me", 302, Some("/plugins"), false),
        // A sign-in that worked, and a sign-in page at its other address.
        (
            "https://shop.example.com/login",
            302,
            Some("/orders"),
            false,
        ),
        (
            "http://shop.example.com/login",
            301,
            Some("https://shop.example.com/login/"),
            false,
        ),
        (
            "https://id.example.com/start",
            302,
            Some("https://shop.example.com/auth/callback?code=1"),
            false,
        ),
        // An app that lives below such a word, and the page it signs in on.
        (
            "https://id.example.com/auth/admin",
            302,
            Some("/auth/admin/master/console/"),
            false,
        ),
        (
            "https://id.example.com/auth/admin/",
            302,
            Some("/auth/realms/master/protocol/openid-connect/auth"),
            true,
        ),
        (
            "https://shop.example.com/me",
            302,
            Some("/auth/google"),
            true,
        ),
        // Words that only have the letters.
        (
            "https://shop.example.com/me",
            302,
            Some("/catalog-index"),
            false,
        ),
        (
            "https://shop.example.com/me",
            302,
            Some("/catalog_info/5"),
            false,
        ),
        (
            "https://shop.example.com/me",
            302,
            Some("/blog-intro"),
            false,
        ),
        (
            "https://shop.example.com/me",
            302,
            Some("/design-info"),
            false,
        ),
        ("https://shop.example.com/me", 302, Some("/userlogin"), true),
        ("https://shop.example.com/me", 302, Some("/log-in"), true),
        (
            "https://shop.example.com/me",
            302,
            Some("/loginForm.do"),
            true,
        ),
        (
            "https://shop.example.com/me",
            302,
            Some("/member/doLogin"),
            true,
        ),
    ] {
        let got: Vec<_> = location.map(|it| ("Location", it)).into_iter().collect();
        let row = row(url, &[], status, &got);
        assert_eq!(
            looks_signed_out(&row),
            signed_out,
            "{url} {status} {location:?}"
        );
    }
    let mut no_answer = row("https://shop.example.com/me", &[], 200, &[]);
    (no_answer.status, no_answer.response) = (None, None);
    assert!(!looks_signed_out(&no_answer));
}

#[tokio::test]
async fn a_sign_in_goes_only_to_the_host_it_was_saved_for() {
    let app = App::new();
    let session = app.session("a").await;
    let sent = [("Host", "other.example.com"), ("Cookie", B)];
    let saved = row("https://shop.example.com:8443/me", &sent, 200, &[]);
    app.save(&session, "user B", saved).await.unwrap();

    // Where it is sent to counts, and not what its Host header says.
    let there = draft(
        "https",
        "shop.example.com:8443",
        &[("Host", "other.example.com")],
    );
    let by_target = draft("https", "other.example.com", &[]);
    for (request, target) in [
        (&there, None),
        (&by_target, Some(to("shop.example.com", "8443"))),
        (&by_target, Some(to("SHOP.example.com:8443", ""))),
    ] {
        let place = place(request, target.as_ref()).unwrap();
        let headers = app.state.sign_ins.headers("user B", &place);
        assert_eq!(headers.unwrap()[0].value, B, "{place}");
        assert_eq!(app.state.sign_ins.names_for(&place), ["user B"]);
    }

    let host = [("Host", "shop.example.com:8443")];
    for (request, target) in [
        // The port alone differs.
        (draft("https", "shop.example.com", &host), None),
        (draft("https", "shop.example.com:9443", &host), None),
        (draft("http", "shop.example.com:8443", &host), None),
        (draft("https", "other.example.com", &host), None),
        (draft("https", "a.shop.example.com:8443", &host), None),
        // The request names the host, and goes elsewhere.
        (there.clone(), Some(to("other.example.com", ""))),
        (there.clone(), Some(to("", "443"))),
    ] {
        let place = place(&request, target.as_ref()).unwrap();
        let why = app.state.sign_ins.headers("user B", &place).err().unwrap();
        assert_eq!(
            why,
            format!("user B was not saved for {place}, only for https://shop.example.com:8443.")
        );
        assert!(app.state.sign_ins.names_for(&place).is_empty());
        let carried = app
            .state
            .sign_ins
            .carried(&headers(&[("Cookie", B)]), &place);
        assert_eq!(carried, None, "{place}");
    }
}

#[tokio::test]
async fn sign_ins_are_there_after_a_restart() {
    let mut app = App::new();
    let (first, second) = (app.session("first").await, app.session("second").await);
    let (a, b) = (first.id(), second.id());
    let shop = "https://shop.example.com/";
    let sent = [("Cookie", A)];
    let number = app
        .save(&first, "user A", row(shop, &sent, 200, &[]))
        .await
        .unwrap();
    app.save(&second, "user B", row(shop, &[("Cookie", B)], 200, &[]))
        .await
        .unwrap();
    app.save(
        &first,
        "user A",
        row("https://api.example.com/", &sent, 200, &[]),
    )
    .await
    .unwrap();
    let before = app.state.sign_ins.list();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(app.file(a)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // Traffic that is cleared does not take what was saved from it.
    first.store.delete_all().await.unwrap();
    drop((first, second));
    app.start_again();
    let list = app.state.sign_ins.list();
    assert_eq!(list, before);
    assert_eq!((list[0].session_id, list[1].session_id), (a, b));
    let hosts: Vec<_> = list[0]
        .hosts
        .iter()
        .map(|it| (it.host.as_str(), &it.headers))
        .collect();
    let cookie = vec!["Cookie".to_string()];
    let expected = [
        ("https://shop.example.com", &cookie),
        ("https://api.example.com", &cookie),
    ];
    assert_eq!(hosts, expected);
    assert_eq!(list[0].hosts[0].request, number);
    assert!(app
        .state
        .sign_ins
        .headers("user A", "https://shop.example.com")
        .is_ok());

    // The numbers begin again, and a newer request can have a lower one.
    let first = app.state.writable_session_context(Some(a)).await.unwrap();
    first
        .store
        .insert(row(shop, &[("Cookie", NEWER_B)], 200, &[]))
        .await;
    let sign_ins = &app.state.sign_ins;
    let place = "https://shop.example.com";
    let updated = sign_ins.update("user A", Some(place), &first.store).await;
    assert!(updated.unwrap().hosts[0].request <= number);
    assert_eq!(sign_ins.headers("user A", place).unwrap()[0].value, NEWER_B);
}

// It is the only copy of what other names of the session have.
#[tokio::test]
async fn a_file_that_cannot_be_read_is_not_written_over() {
    let mut app = App::new();
    let session = app.session("a").await;
    let id = session.id();
    let shop = "https://shop.example.com/";
    let with = |cookie: &str| row(shop, &[("Cookie", cookie)], 200, &[]);
    app.save(&session, "user A", with(A)).await.unwrap();
    drop(session);
    let file = app.file(id);
    let folder = file.parent().unwrap().to_path_buf();
    let kept = std::fs::read_to_string(&file).unwrap();

    // One that a later Sniper wrote.
    let newer = format!("{{\"version\":2,\"sign_ins\":{kept}}}");
    std::fs::write(&file, &newer).unwrap();
    app.start_again();
    assert!(app.state.sign_ins.list().is_empty());
    let session = app.state.writable_session_context(Some(id)).await.unwrap();
    app.save(&session, "user B", with(B)).await.unwrap();
    let aside = std::fs::read_dir(&folder).unwrap().filter_map(|it| {
        let path = it.unwrap().path();
        let name = path.file_name()?.to_str()?;
        name.starts_with(".sign-ins.corrupt-").then_some(path)
    });
    let aside: Vec<_> = aside.collect();
    assert_eq!(aside.len(), 1, "{folder:?}");
    assert_eq!(std::fs::read_to_string(&aside[0]).unwrap(), newer);
    drop(session);

    // One that could not be read may be whole.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let allow = |mode| std::fs::set_permissions(&file, PermissionsExt::from_mode(mode));
        allow(0o000).unwrap();
        // It stays readable to root.
        if std::fs::read(&file).is_ok() {
            return;
        }
        app.start_again();
        let session = app.state.writable_session_context(Some(id)).await.unwrap();
        let why = app.save(&session, "user C", with(NEWER_B)).await;
        assert_eq!(
            why.err().unwrap(),
            "The sign-ins of this session could not be read. Start Sniper again."
        );
        allow(0o600).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains("user B"));
    }
}

#[tokio::test]
async fn a_deleted_session_takes_its_sign_ins() {
    let app = App::new();
    let session = app.session("a").await;
    let id = session.id();
    let row = row("https://shop.example.com/", &[("Cookie", A)], 200, &[]);
    app.save(&session, "user A", row.clone()).await.unwrap();
    drop(session);
    app.state.delete_session(id).await.unwrap();
    assert!(app.state.sign_ins.list().is_empty());
    assert!(!app.file(id).exists());

    // Nor does a save that comes late bring its folder back.
    let late = app.state.sign_ins.save(id, "user A", &row).await;
    assert_eq!(late.err().unwrap(), "This session is gone.");
    assert!(!app.file(id).parent().unwrap().exists());
    assert!(app.state.sign_ins.list().is_empty());
}

#[tokio::test]
async fn a_name_is_one_sign_in_in_every_session() {
    let app = App::new();
    let (first, second) = (app.session("first").await, app.session("second").await);
    let shop = "https://shop.example.com/";
    let api = "https://api.example.com/";
    let with = |url: &str, cookie: &str| row(url, &[("Cookie", cookie)], 200, &[]);
    let sign_ins = &app.state.sign_ins;
    let refused = |answer: Answer<u64>| answer.err().unwrap();

    app.save(&first, "user A", with(shop, A)).await.unwrap();
    assert_eq!(
        refused(app.save(&second, "user A", with(shop, B)).await),
        "Another session has a sign-in with the name user A."
    );
    // The same values, by any other name and with other cookies beside them.
    for (session, name) in [(&first, "user A"), (&first, "user B"), (&second, "user B")] {
        let beside = format!("_ga=GA1.1.1234567890.1760000000; {A}; theme=dark");
        assert_eq!(
            refused(app.save(session, name, with(shop, &beside)).await),
            "This is the same sign-in as user A."
        );
    }
    assert_eq!(
        refused(app.save(&first, "user B", with(api, A)).await),
        "This is the same sign-in as user A."
    );
    assert_eq!(
        refused(
            app.save(
                &first,
                "user C",
                row(shop, &[("X-Csrf-Token", "1")], 200, &[])
            )
            .await
        ),
        "This request has no cookie or sign-in header."
    );
    for name in [" ", "a\nb", &"a".repeat(81)] {
        assert!(app.save(&first, name, with(shop, B)).await.is_err());
    }
    assert_eq!(sign_ins.list().len(), 1);

    // Another host is added to the name, and newer values replace the old.
    app.save(&first, " user A ", with(api, A)).await.unwrap();
    app.save(&first, "user A", with(shop, B)).await.unwrap();
    let list = sign_ins.list();
    assert_eq!((list.len(), list[0].hosts.len()), (1, 2));
    let now = |place: &str| sign_ins.headers("user A", place).unwrap()[0].value.clone();
    assert_eq!(now("https://shop.example.com"), B);
    assert_eq!(now("https://api.example.com"), A);

    app.save(&second, "user B", with(shop, NEWER_B))
        .await
        .unwrap();
    assert_eq!(
        sign_ins.rename("user B", "user A").await.err().unwrap(),
        "There is a sign-in with the name user A."
    );
    sign_ins.rename("user B", "admin").await.unwrap();
    sign_ins.remove("user A").await.unwrap();
    let left: Vec<_> = sign_ins.list().into_iter().map(|it| it.name).collect();
    assert_eq!(left, ["admin"]);
    assert_eq!(
        sign_ins.remove("user A").await.err().unwrap(),
        "There is no sign-in with the name user A."
    );
    // The values are gone from the disk too.
    let file = std::fs::read_to_string(app.file(first.id())).unwrap();
    assert!(!file.contains(value_of(B)), "removed");
}

#[tokio::test]
async fn a_request_carries_the_sign_in_whose_values_it_has() {
    let app = App::new();
    let session = app.session("a").await;
    let shop = "https://shop.example.com/";
    let key = ("X-Api-Key", "of-the-app");
    let bearer = |token: &str| format!("Bearer {token}");
    let (a, b) = (bearer(value_of(A)), bearer(value_of(B)));
    let sent = [key, ("Authorization", a.as_str())];
    app.save(&session, "user A", row(shop, &sent, 200, &[]))
        .await
        .unwrap();
    let sent = [key, ("Authorization", b.as_str())];
    app.save(&session, "user B", row(shop, &sent, 200, &[]))
        .await
        .unwrap();
    let by_cookie = row(shop, &[key, ("Cookie", B)], 200, &[]);
    app.save(&session, "user C", by_cookie).await.unwrap();
    // Nothing in it is random, so all of it counts.
    let toy = [("Cookie", "role=admin; user=1")];
    app.save(&session, "toy", row(shop, &toy, 200, &[]))
        .await
        .unwrap();

    let place = "https://shop.example.com";
    let carried = |lines: &[(&str, &str)]| app.state.sign_ins.carried(&headers(lines), place);
    let who = |name: &str| Some(name.to_string());
    assert_eq!(
        carried(&[
            ("authorization", &b),
            ("x-api-key", key.1),
            ("Accept", "*/*")
        ]),
        who("user B")
    );
    assert_eq!(
        carried(&[key, ("Authorization", &a), ("Cookie", NEWER_B)]),
        who("user A")
    );
    assert_eq!(
        carried(&[("Cookie", "user=1"), ("Cookie", "role=admin; lang=ko")]),
        who("toy")
    );
    // Nothing tells which of the two it goes out as.
    assert_eq!(carried(&[key, ("Authorization", &a), ("Cookie", B)]), None);
    // The key of the app is in both.
    assert_eq!(carried(&[key]), None);
    assert_eq!(carried(&[key, ("Authorization", "Bearer other")]), None);
    assert_eq!(carried(&[("Cookie", "role=admin; user=2")]), None);
    assert_eq!(carried(&[]), None);
}

/// A token of the kind that names its account, and is a new one each few minutes.
fn token(claims: Value) -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let part = |it: Value| URL_SAFE_NO_PAD.encode(it.to_string());
    let header = part(json!({ "alg": "HS256", "typ": "JWT" }));
    // A real signature is another one for other claims.
    let claims = part(claims);
    format!("{header}.{claims}.{claims}")
}

#[tokio::test]
async fn a_token_of_the_same_account_tells_whose_a_request_is() {
    let place = "https://shop.example.com";
    let of = |sub: &str, at: u32| {
        token(
            json!({ "iss": place, "sub": sub, "role": "user", "iat": at, "exp": at + 900, "jti": at.to_string() }),
        )
    };
    let app = App::new();
    let session = app.session("a").await;
    for (name, device, sub) in [
        ("user A", "aaaa1111bbbb2222", "17"),
        ("user B", "cccc3333dddd4444", "18"),
    ] {
        let (bearer, cookie) = (
            of(sub, 1_760_000_900),
            format!("sid={device}; at={}", of(sub, 1_760_000_900)),
        );
        let bearer = format!("Bearer {bearer}");
        let sent = [("Authorization", &*bearer), ("Cookie", &*cookie)];
        let record = row("https://shop.example.com/api/me", &sent, 200, &[]);
        app.save(&session, name, record).await.unwrap();
    }
    let owner = |lines: &[(&str, &str)]| app.state.sign_ins.owner(&headers(lines), place);
    let page = |device: &str, token: &str| format!("sid={device}; at={token}; theme=dark");
    let (ours, old) = (of("17", 1_760_000_900), of("17", 1_760_000_000));
    let name = Some("user A".to_string());
    // A page has no `Authorization`, and a request from before a refresh has
    // the token before.
    let device = "aaaa1111bbbb2222";
    assert_eq!(owner(&[("Cookie", &page(device, &ours))]), name);
    assert_eq!(owner(&[("Cookie", &page(device, &old))]), name);
    let bearer = format!("Bearer {old}");
    assert_eq!(owner(&[("Authorization", &bearer)]), name);
    // It does not carry the sign-in: a retest would send the new token, and a
    // finding can be that the old one still works.
    let sent = headers(&[("Authorization", &bearer)]);
    assert_eq!(app.state.sign_ins.carried(&sent, place), None);

    // Another account in the same browser, one with other rights, and one whose
    // token names nobody.
    let other = of("19", 1_760_000_000);
    assert_eq!(owner(&[("Cookie", &page(device, &other))]), None);
    let admin = token(json!({ "iss": place, "sub": "17", "role": "admin", "iat": 1_760_000_000 }));
    assert_eq!(owner(&[("Cookie", &page(device, &admin))]), None);
    let cookie = page(device, &other);
    assert_eq!(
        owner(&[("Authorization", &bearer), ("Cookie", &cookie)]),
        None
    );
    // A page with a part of what one account has, and of nobody else.
    assert_eq!(owner(&[("Cookie", "sid=aaaa1111bbbb2222")]), name);
    // A token of the app beside a cookie of the person.
    let elsewhere = page("eeee5555ffff6666", &old);
    assert_eq!(owner(&[("Cookie", &elsewhere)]), None);
}

// Somebody signs in anew, and History has what they sent before that.
#[tokio::test]
async fn a_request_from_before_an_update_is_of_the_same_account() {
    let place = "https://shop.example.com";
    let of = |sub: &str, at: u32| {
        let claims = json!({ "sub": sub, "iat": at, "exp": at + 900 });
        format!("Bearer {}", token(claims))
    };
    let app = App::new();
    let session = app.session("a").await;
    let save = |cookie: &'static str, bearer: String| {
        let sent = [("Authorization", &*bearer), ("Cookie", cookie)];
        let record = row("https://shop.example.com/api/me", &sent, 200, &[]);
        app.save(&session, "user B", record)
    };
    let owner = |lines: &[(&str, &str)]| app.state.sign_ins.owner(&headers(lines), place);
    let before = of("18", 1_760_000_000);
    save(B, of("18", 1_760_000_900)).await.unwrap();
    save(NEWER_B, of("18", 1_760_009_000)).await.unwrap();
    let name = Some("user B".to_string());
    assert_eq!(owner(&[("Authorization", &before), ("Cookie", B)]), name);
    // The cookie of somebody else, and somebody else with the cookie.
    assert_eq!(owner(&[("Authorization", &before), ("Cookie", A)]), None);
    let other = of("19", 1_760_000_000);
    assert_eq!(owner(&[("Authorization", &other), ("Cookie", B)]), None);

    // The name goes to another account, and what it had says nothing of that.
    save(A, other).await.unwrap();
    assert_eq!(owner(&[("Authorization", &before), ("Cookie", B)]), None);
}

#[tokio::test]
async fn a_token_without_an_account_tells_nobody() {
    let place = "https://shop.example.com";
    let of = |at: u32| {
        format!(
            "Bearer {}",
            token(json!({ "iss": place, "jti": at.to_string(), "iat": at }))
        )
    };
    let app = App::new();
    let session = app.session("a").await;
    let record = row(
        "https://shop.example.com/api/me",
        &[("Authorization", &of(1))],
        200,
        &[],
    );
    app.save(&session, "user A", record).await.unwrap();
    let owner = app
        .state
        .sign_ins
        .owner(&headers(&[("Authorization", &of(2))]), place);
    assert_eq!(owner, None);
}

#[tokio::test]
async fn two_accounts_behind_one_credential_are_two_sign_ins() {
    let place = "https://shop.example.com";
    let basic = ("Authorization", "Basic c2hhcmVkOnBhc3N3b3Jk");
    let key = ("X-Api-Key", "the-key-of-the-app");
    let device = "device=3f9a8b7c6d5e4f3a2b1c";
    let signed = |user: &str| format!("user=\"2|1:0|10:1760000000|4:user|8:{user}==|3f9a8b7c\"");
    for (shared, alice, bob) in [
        (basic, "user=alice".to_string(), "user=bob".to_string()),
        (key, "user_id=17".to_string(), "user_id=18".to_string()),
        (basic, signed("YWxpY2U"), signed("Ym9i")),
        (
            ("Accept", "*/*"),
            format!("{device}; user=alice"),
            format!("{device}; user=bob"),
        ),
    ] {
        let app = App::new();
        let (first, second) = (app.session("first").await, app.session("second").await);
        let sent = |cookie: &str| {
            let lines = [shared, ("Cookie", cookie)];
            row(&format!("{place}/me"), &lines, 200, &[])
        };
        let sign_ins = &app.state.sign_ins;
        let carried =
            |cookie: &str| sign_ins.carried(&headers(&[shared, ("Cookie", cookie)]), place);
        app.save(&first, "user A", sent(&alice)).await.unwrap();
        assert_eq!(carried(&bob), None, "{bob}");
        // What both of them have tells of neither.
        assert_eq!(carried(device), None, "{alice}");
        app.save(&second, "user B", sent(&bob)).await.unwrap();
        for (cookie, name) in [(alice, "user A"), (bob, "user B")] {
            assert_eq!(carried(&cookie).as_deref(), Some(name));
            // What changes from page to page tells nothing.
            let later = format!("consent=1760000001; {cookie}");
            assert_eq!(carried(&later).as_deref(), Some(name));
        }
    }
}

#[tokio::test]
async fn a_cookie_that_changes_from_page_to_page_is_not_who_somebody_is() {
    let place = "https://shop.example.com";
    for name in [
        "_abck",
        "wcs_bt",
        "_pk_id.1.1fff",
        "_uetsid",
        "mp_shop_mixpanel",
    ] {
        let app = App::new();
        let session = app.session("a").await;
        let sent = |value: &str| format!("{A}; {name}={value}");
        let old = sent("A1B2c3D4e5F6g7H8i9J0");
        let record = row("https://shop.example.com/me", &[("Cookie", &old)], 200, &[]);
        app.save(&session, "user A", record).await.unwrap();
        let new = sent("Z9y8X7w6V5u4T3s2R1q0");
        let carried = app
            .state
            .sign_ins
            .carried(&headers(&[("Cookie", &new)]), place);
        assert_eq!(carried.as_deref(), Some("user A"), "{name}");
    }
}

#[tokio::test]
async fn an_update_takes_the_newest_request_that_is_signed_in() {
    let app = App::new();
    let session = app.session("a").await;
    let (me, place) = ("https://shop.example.com/me", "https://shop.example.com");
    let with = |cookie: &str, status: u16, got: &[(&str, &str)]| {
        row(me, &[("Cookie", cookie)], status, got)
    };
    app.save(&session, "user A", with(A, 200, &[]))
        .await
        .unwrap();
    app.save(&session, "user B", with(B, 200, &[]))
        .await
        .unwrap();
    let sign_ins = &app.state.sign_ins;
    let update = || sign_ins.update("user B", Some(place), &session.store);

    // None of these is a sign-in of user B that is newer.
    let mut from_replay = with(NEWER_B, 200, &[]);
    from_replay.notes = vec![REPLAY_NOTE.to_string()];
    let elsewhere = "https://shop.example.com:8443/me";
    let mut held = with(NEWER_B, 200, &[]);
    (held.status, held.response) = (None, None);
    // The person, the agent or a Replace rule changed it on its way, and the
    // answer is to that.
    let mut edited = with(NEWER_B, 200, &[]);
    let sent = [("Cookie", "sid=5e6f7a8b9c0d1e2f3a4b")];
    edited.original_request = Some(message(&sent));
    // What a page to sign in on loads has the cookie of a visitor.
    let mut script = with(NEWER_B, 200, &[]);
    script.response.as_mut().unwrap().content_type = Some("text/javascript".to_string());
    let image = [("Cookie", NEWER_B), ("Sec-Fetch-Dest", "image")];
    for not_it in [
        edited,
        script,
        row(me, &image, 200, &[]),
        row(
            "https://shop.example.com/oauth2/authorize",
            &[("Cookie", NEWER_B)],
            200,
            &[],
        ),
        row(
            "https://shop.example.com/realms/x/openid-connect/auth",
            &[("Cookie", NEWER_B)],
            200,
            &[],
        ),
        with(NEWER_B, 401, &[]),
        with(NEWER_B, 302, &[("Location", "/login")]),
        row(
            "https://shop.example.com/login",
            &[("Cookie", NEWER_B)],
            200,
            &[],
        ),
        row(elsewhere, &[("Cookie", NEWER_B)], 200, &[]),
        row(me, &[("Cookie", "lang=3f9a8b7c6d5e4f3a2b1d")], 200, &[]),
        row(me, &[("Accept", "*/*")], 200, &[]),
        from_replay,
        held,
        // The same person still, and then another one.
        with(B, 200, &[]),
        with(A, 200, &[]),
    ] {
        session.store.insert(not_it).await;
        assert_eq!(update().await.err().unwrap(), NOTHING_NEWER);
    }

    // A rule that changes something else in every request is no edit of it. What
    // it put in is not taken.
    let newer = format!("lang=ko; {NEWER_B}");
    let mut record = with(&format!("{newer}; debug=1"), 200, &[]);
    record.original_request = Some(message(&[("Cookie", &newer)]));
    let id = record.id;
    session.store.insert(record).await;
    session.store.insert(with(NEWER_B, 401, &[])).await;
    let updated = update().await.unwrap();
    let record = session.store.get(id).await.unwrap();
    let from = &updated.hosts[0];
    assert_eq!(
        (from.request, from.captured_at),
        (record.sequence, record.started_at)
    );
    assert_eq!(sign_ins.headers("user B", place).unwrap()[0].value, newer);
    assert_eq!(update().await.err().unwrap(), NOTHING_NEWER);

    // An app can live below a word that a page to sign in on has too.
    for (path, cookie) in [
        ("/auth/admin/realms", "sid=1a2b3c4d5e6f7a8b9c0d"),
        ("/sso/me", "sid=2b3c4d5e6f7a8b9c0d1e"),
        ("/api/auth/me", "sid=3c4d5e6f7a8b9c0d1e2f"),
        ("/catalog-index", "sid=4d5e6f7a8b9c0d1e2f3a"),
    ] {
        let url = format!("{place}{path}");
        session
            .store
            .insert(row(&url, &[("Cookie", cookie)], 200, &[]))
            .await;
        update().await.expect(path);
        assert_eq!(sign_ins.headers("user B", place).unwrap()[0].value, cookie);
    }
}

/// A token of an account from a time on, as the tests of `follow` need it.
fn token_of(sub: &str, at: i64) -> String {
    let place = "https://shop.example.com";
    token(json!({ "iss": place, "sub": sub, "role": "user", "iat": at, "exp": at + 300 }))
}

const DEVICE: &str = "sid=aaaa1111bbbb2222";

#[tokio::test]
async fn a_sign_in_follows_its_account_before_something_goes_out() {
    let app = App::new();
    let home = app.session("home").await;
    let (shop, place) = (
        "https://shop.example.com/api/me",
        "https://shop.example.com",
    );
    let cookie = |device: &str, token: &str| format!("{device}; at={token}; theme=dark");
    let (first, second) = (token_of("17", 1_760_000_900), token_of("17", 1_760_001_200));
    let saved = row(shop, &[("Cookie", &cookie(DEVICE, &first))], 200, &[]);
    let mut later = saved.started_at;
    app.save(&home, "user A", saved).await.unwrap();
    let opaque = row("https://api.example.com/", &[("Cookie", A)], 200, &[]);
    app.save(&home, "user B", opaque).await.unwrap();

    let goes_out = |name: &'static str, host: &'static str| {
        let (state, home) = (Arc::clone(&app.state), Arc::clone(&home));
        async move {
            let mut request = draft("https", host, &[("Host", host)]);
            let place = format!("https://{host}");
            let put = put_as(&state, &home, &mut request, Some(name), &place).await;
            put.unwrap();
            request.headers[1].value.clone()
        }
    };
    let ours = |host| goes_out("user A", host);
    let mut add = |mut record: TransactionRecord| {
        later += chrono::Duration::seconds(1);
        record.started_at = later;
        home.store.insert(record)
    };
    assert_eq!(ours("shop.example.com").await, cookie(DEVICE, &first));

    // Another account, one with other rights, another browser, one whose
    // token names nobody, a token from before, and what is said elsewhere,
    // signed out, or by Sniper.
    let sent = |cookie: String| row(shop, &[("Cookie", &cookie)], 200, &[]);
    let admin = token(json!({ "iss": place, "sub": "17", "role": "admin", "iat": 1 }));
    let elsewhere = "https://other.example.com/api/me";
    let mut own = sent(cookie(DEVICE, &second));
    own.notes.push(REPLAY_NOTE.to_string());
    for (why, record) in [
        (
            "another account",
            sent(cookie(DEVICE, &token_of("18", 1_760_001_200))),
        ),
        ("other rights", sent(cookie(DEVICE, &admin))),
        (
            "another browser",
            sent(cookie("sid=cccc3333dddd4444", &second)),
        ),
        ("no account", sent(cookie(DEVICE, "9c8b7a6d5e4f3a2b1c0d"))),
        (
            "from before",
            sent(cookie(DEVICE, &token_of("17", 1_760_000_000))),
        ),
        (
            "elsewhere",
            row(elsewhere, &[("Cookie", &cookie(DEVICE, &second))], 200, &[]),
        ),
        (
            "signed out",
            row(shop, &[("Cookie", &cookie(DEVICE, &second))], 401, &[]),
        ),
        ("by Sniper", own),
    ] {
        add(record).await;
        assert_eq!(
            ours("shop.example.com").await,
            cookie(DEVICE, &first),
            "{why}"
        );
    }
    // The same place, by a value that names no account. Update takes it.
    add(row(
        "https://api.example.com/",
        &[("Cookie", NEWER_B)],
        200,
        &[],
    ))
    .await;
    assert_eq!(goes_out("user B", "api.example.com").await, A);
    app.state
        .sign_ins
        .update("user B", None, &home.store)
        .await
        .unwrap();
    assert_eq!(goes_out("user B", "api.example.com").await, NEWER_B);

    let newer = sent(cookie(DEVICE, &second));
    let number = add(newer).await;
    assert_eq!(ours("shop.example.com").await, cookie(DEVICE, &second));
    // Replay's "Sign in as" and `sniper-cli` get it from here.
    let third = token_of("17", 1_760_001_500);
    add(sent(cookie(DEVICE, &third))).await;
    let asks = json!({ "request": draft("https", "shop.example.com", &[]), "name": "user A" });
    let (_, text) = app.call("POST", "/api/sign-ins/put", asks).await;
    let expected = headers(&[("Cookie", &cookie(DEVICE, &third))]);
    assert_eq!(request_of(&text).headers, expected);
    // The list says from when it is.
    let list = app.state.sign_ins.list();
    let host = &serde_json::to_value(&list[0]).unwrap()["hosts"][0];
    assert_eq!(host["captured_at"], json!(later), "{number:?}");
}

/// What a sign-in has after a client of its session sent something later.
async fn followed(saved: &[(&str, &str)], later: &[(&str, &str)], status: u16) -> bool {
    let app = App::new();
    let home = app.session("home").await;
    let (shop, place) = (
        "https://shop.example.com/api/me",
        "https://shop.example.com",
    );
    let first = row(shop, saved, 200, &[]);
    app.save(&home, "user A", first).await.unwrap();
    let mut second = row(shop, later, status, &[]);
    second.started_at += chrono::Duration::seconds(1);
    home.store.insert(second).await;
    let now = newest(&app.state, "user A", place).await.unwrap();
    assert!(now == headers(saved) || now == headers(later));
    now == headers(later)
}

#[tokio::test]
async fn a_sign_in_as_somebody_else_does_not_become_the_one_behind_it() {
    let bearer = |sub: &str, at: i64| format!("Bearer {}", token_of(sub, at));
    let cookie = |at: i64| format!("admin_token={}", token_of("1", at));
    let (old, new) = (1_760_000_900, 1_760_001_200);
    let saved = [
        ("Authorization", &*bearer("17", old)),
        ("Cookie", &*cookie(old)),
    ];
    // The admin acts as 17, and then as nobody else.
    let as_17 = [
        ("Authorization", &*bearer("17", new)),
        ("Cookie", &*cookie(new)),
    ];
    let as_admin = [
        ("Authorization", &*bearer("1", new)),
        ("Cookie", &*cookie(new)),
    ];
    assert!(followed(&saved, &as_17, 200).await);
    assert!(!followed(&saved, &as_admin, 200).await);

    // Nor is what the admin sends a request of that sign-in.
    let app = App::new();
    let home = app.session("home").await;
    let first = row("https://shop.example.com/", &saved, 200, &[]);
    app.save(&home, "user A", first).await.unwrap();
    let owner = |lines: &[(&str, &str)]| {
        let sign_ins = &app.state.sign_ins;
        sign_ins.owner(&headers(lines), "https://shop.example.com")
    };
    assert_eq!(owner(&as_17).as_deref(), Some("user A"));
    assert_eq!(owner(&as_admin), None);
}

#[tokio::test]
async fn a_sign_in_keeps_all_that_says_who_sends_it() {
    let bearer = |at: i64| format!("Bearer {}", token_of("web-app", at));
    let user = "shopper=4f3a2b1c0d9e8f7a6b5c";
    let (old, new) = (bearer(1_760_000_900), bearer(1_760_001_200));
    let saved = [("Authorization", &*old), ("Cookie", user)];
    let later = [("Authorization", &*new), ("Cookie", user)];
    assert!(followed(&saved, &later, 200).await);
    // The token is the app's, and nobody is signed in.
    assert!(!followed(&saved, &later[..1], 200).await);
    // One name can stand there twice: a cookie of the site and one of the app.
    let twice = "JSESSIONID=4f3a2b1c0d9e8f7a; JSESSIONID=9c8b7a6d5e4f3a2b";
    let (saved, later) = ([saved[0], ("Cookie", twice)], [later[0], ("Cookie", twice)]);
    assert!(followed(&saved, &later, 200).await);
}

#[tokio::test]
async fn a_token_that_somebody_changed_is_no_newer_one() {
    let bearer = |at: i64| format!("Bearer {}", token_of("17", at));
    let good = bearer(1_760_000_900);
    // What a check of the signature is tried with, and 403 is a refusal of it.
    let signed = |token: &str, by: &str| format!("{}.{by}", token.rsplit_once('.').unwrap().0);
    let forged = signed(&good, "AAAA");
    assert_ne!(good, forged);
    for status in [200, 403] {
        let (saved, later) = ([("Authorization", &*good)], [("Authorization", &*forged)]);
        assert!(!followed(&saved, &later, status).await, "{status}");
    }
    // Nor is one that was made to live longer: the real ones end before it, and
    // none of them would be followed any more.
    let (later, own) = (bearer(1_790_000_000), good.rsplit_once('.').unwrap().1);
    let taken = |later: String, status| {
        let good = good.clone();
        async move {
            followed(
                &[("Authorization", &good)],
                &[("Authorization", &later)],
                status,
            )
            .await
        }
    };
    assert!(!taken(signed(&later, own), 200).await);
    assert!(!taken(signed(&later, ""), 200).await);
    assert!(!taken(signed(&later, "b3RoZXI"), 403).await);
    assert!(taken(signed(&later, "b3RoZXI"), 200).await);
    // A server of a developer can sign none of its tokens.
    let (first, next) = (signed(&good, ""), signed(&bearer(1_760_001_200), ""));
    let (saved, later) = ([("Authorization", &*first)], [("Authorization", &*next)]);
    assert!(followed(&saved, &later, 200).await);
}

#[tokio::test]
async fn a_token_that_the_server_refused_is_no_newer_one() {
    let now = Utc::now();
    let place = "https://shop.example.com";
    // Lives for as many seconds, by a clock that is as many ahead.
    let made = |at: i64, lives: i64| {
        let at = now.timestamp() + at;
        token(json!({ "sub": "17", "iat": at, "exp": at + lives }))
    };
    let (real, forged, next) = (made(0, 300), made(1, 3600), made(2, 300));
    // Where the forged one went, what came of it, there and at a page for everybody, and
    // what the sign-in has then.
    for (path, refused, public, then) in [
        ("/api/me", 401, 200, &real),
        ("/api/me", 401, 401, &real),
        // An address can refuse everybody.
        ("/api/admin", 401, 200, &forged),
        // Nothing tells what it is, until the browser has another one.
        ("/api/me", 200, 200, &forged),
    ] {
        let app = App::new();
        let home = app.session("home").await;
        let sent = |path: &str, token: &str, status, at| {
            let cookie = format!("at={token}");
            let url = format!("{place}{path}");
            let mut record = row(&url, &[("Cookie", &cookie)], status, &[]);
            record.started_at = now + chrono::Duration::milliseconds(at);
            record
        };
        let saved = app.save(&home, "zed", sent("/api/me", &real, 200, 1));
        saved.await.unwrap();
        home.store.insert(sent(path, &forged, refused, 3)).await;
        home.store.insert(sent("/", &forged, public, 4)).await;
        let has = |token: &str| headers(&[("Cookie", &format!("at={token}"))]);
        let newest = || async { newest(&app.state, "zed", place).await.unwrap() };
        assert_eq!(newest().await, has(then), "{path} {refused} {public}");
        // The real ones end before it.
        home.store.insert(sent("/api/me", &next, 200, 5)).await;
        assert_eq!(newest().await, has(&next), "{path} {refused} {public}");
    }
}

#[tokio::test]
async fn a_name_that_was_saved_again_meanwhile_keeps_what_it_was_given() {
    let app = App::new();
    let home = app.session("home").await;
    let (shop, place) = (
        "https://shop.example.com/api/me",
        "https://shop.example.com",
    );
    let bearer = |sub: &str, at: i64| format!("Bearer {}", token_of(sub, at));
    let mut rows = [
        ("17", 1_760_000_900),
        ("17", 1_760_001_200),
        ("18", 1_760_001_200),
    ]
    .map(|(sub, at)| row(shop, &[("Authorization", &bearer(sub, at))], 200, &[]));
    for (at, row) in rows.iter_mut().enumerate() {
        row.started_at += chrono::Duration::seconds(at as i64);
    }
    let [first, second, other] = rows;
    app.save(&home, "user A", first).await.unwrap();
    home.store.insert(second).await;
    // The person gives the name to another account while a send looks for newer
    // values of the old one. The save is first in line.
    let sign_ins = &app.state.sign_ins;
    let saving = Arc::clone(&sign_ins.saving).lock_owned().await;
    let save = sign_ins.save(home.id(), "user A", &other);
    let release = async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        drop(saving);
    };
    let (saved, _, ()) = tokio::join!(save, newest(&app.state, "user A", place), release);
    saved.unwrap();
    let now = sign_ins.headers("user A", place).unwrap();
    let theirs = bearer("18", 1_760_001_200);
    assert_eq!(now, headers(&[("Authorization", &theirs)]));
}

#[tokio::test]
async fn a_run_follows_its_sign_in_under_another_name() {
    let app = App::new();
    let home = app.session("home").await;
    let (shop, place) = (
        "https://shop.example.com/api/me",
        "https://shop.example.com",
    );
    let bearer = |at: i64| format!("Bearer {}", token_of("17", at));
    let (old, new) = (bearer(1_760_000_900), bearer(1_760_001_200));
    let saved = row(shop, &[("Authorization", &old)], 200, &[]);
    let mut later = row(shop, &[("Authorization", &new)], 200, &[]);
    later.started_at = saved.started_at + chrono::Duration::seconds(1);
    app.save(&home, "user A", saved).await.unwrap();
    let who = app.state.sign_ins.id("user A", place);
    app.state.sign_ins.rename("user A", "user C").await.unwrap();
    home.store.insert(later).await;
    let request = draft("https", "shop.example.com", &[("Authorization", &old)]);
    let sent = renewed(&app.state, who, place, &request).await;
    assert_eq!(sent.headers, headers(&[("Authorization", &new)]));
}

// The browser of a session cookie is not followed, as nothing tells whose a new
// one is. The person says so with Update, and a run goes on with that. A key that
// every client of an app sends tells nobody from another either.
#[tokio::test]
async fn a_run_keeps_to_its_sign_in_and_not_to_the_name() {
    let app = App::new();
    let home = app.session("home").await;
    let (shop, place) = (
        "https://shop.example.com/api/me",
        "https://shop.example.com",
    );
    let sent = |url, cookie: &str| {
        let headers = [("X-Api-Key", "3f9a8b7c-of-the-app"), ("Cookie", cookie)];
        row(url, &headers, 200, &[])
    };
    app.save(&home, "user A", sent(shop, A)).await.unwrap();
    app.save(&home, "user B", sent(shop, B)).await.unwrap();
    let who = app.state.sign_ins.id("user A", place);
    let request = sent(shop, A).editable_request();
    let goes_out = || async {
        let request = renewed(&app.state, who, place, &request).await;
        request.headers[1].value.clone()
    };
    let newer = A.replace(&A[A.len() - 6..], "newer1");
    home.store.insert(sent(shop, &newer)).await;
    let sign_ins = &app.state.sign_ins;
    sign_ins.update("user A", None, &home.store).await.unwrap();
    // One more host is no reason to go back.
    let api = sent("https://api.example.com/me", &newer);
    app.save(&home, "user A", api).await.unwrap();
    assert_eq!(goes_out().await, newer);
    // Nor is what the name is at that host by now.
    let newest = sent("https://api.example.com/me", NEWER_B);
    app.save(&home, "user A", newest).await.unwrap();
    assert_eq!(goes_out().await, newer);
    sign_ins.rename("user A", "user C").await.unwrap();
    sign_ins.rename("user B", "user A").await.unwrap();
    assert_eq!(goes_out().await, newer);
    sign_ins.remove("user C").await.unwrap();
    assert_eq!(goes_out().await, A);
}

#[tokio::test]
async fn a_run_stays_with_the_account_that_it_began_as() {
    let app = App::new();
    let home = app.session("home").await;
    let (shop, place) = (
        "https://shop.example.com/api/me",
        "https://shop.example.com",
    );
    let bearer = |sub: &str, at: i64| format!("Bearer {}", token_of(sub, at));
    let ours = bearer("17", 1_760_000_900);
    let sent = |value: &str| row(shop, &[("Authorization", value)], 200, &[]);
    app.save(&home, "user A", sent(&ours)).await.unwrap();
    let who = app.state.sign_ins.id("user A", place);
    let request = draft("https", "shop.example.com", &[("Authorization", &ours)]);
    let goes_out = || async {
        let request = renewed(&app.state, who, place, &request).await;
        request.headers[0].value.clone()
    };
    assert_eq!(goes_out().await, ours);
    // The name is another account's by now.
    let theirs = sent(&bearer("18", 1_760_001_200));
    app.save(&home, "user A", theirs).await.unwrap();
    assert_eq!(goes_out().await, ours);
}

// A look at the history of a session takes a while, and the name can be saved for
// somebody else in it.
#[tokio::test]
async fn a_name_that_is_saved_for_another_while_a_run_waits_is_not_taken() {
    let app = App::new();
    let home = app.session("home").await;
    let (shop, place) = (
        "https://shop.example.com/api/me",
        "https://shop.example.com",
    );
    app.save(&home, "user A", row(shop, &[("Cookie", A)], 200, &[]))
        .await
        .unwrap();
    let who = app.state.sign_ins.id("user A", place);
    let request = draft("https", "shop.example.com", &[("Cookie", A)]);
    let waits = app.state.sign_ins.followed.lock().await;
    let theirs = async {
        let saved = app.save(&home, "user A", row(shop, &[("Cookie", B)], 200, &[]));
        saved.await.unwrap();
        drop(waits);
    };
    // The first one is asked first, and gets as far as the look.
    let (sent, ()) = tokio::join!(renewed(&app.state, who, place, &request), theirs);
    assert_eq!(sent.headers, headers(&[("Cookie", A)]));
}

#[tokio::test]
async fn a_history_without_an_answer_to_a_client_is_not_read_again() {
    use std::sync::atomic::Ordering;
    let app = App::new();
    let home = app.session("home").await;
    let (shop, place) = (
        "https://shop.example.com/api/me",
        "https://shop.example.com",
    );
    let bearer = |at: i64| format!("Bearer {}", token_of("17", at));
    let saved = row(shop, &[("Authorization", &bearer(1_760_000_900))], 200, &[]);
    app.save(&home, "user A", saved).await.unwrap();
    let reads = || home.store.newest_reads.load(Ordering::Relaxed);
    let before = reads();
    let all_at_once = || async {
        let sends = (0..16).map(|_| newest(&app.state, "user A", place));
        for got in futures_util::future::join_all(sends).await {
            got.unwrap();
        }
    };
    for _ in 0..100 {
        all_at_once().await;
        // The Fuzzer's own rows go into the same history.
        let mut own = row(shop, &[("Authorization", &bearer(1_760_001_200))], 200, &[]);
        own.notes.push(REPLAY_NOTE.to_string());
        home.store.insert(own).await;
    }
    assert_eq!(reads() - before, 1);
    // What a client waits for says nothing yet.
    let mut asked = row(shop, &[("Authorization", &bearer(1_760_001_200))], 200, &[]);
    let answer = asked.response.take();
    let id = asked.id;
    home.store.insert(asked).await;
    all_at_once().await;
    assert_eq!(reads() - before, 1);
    let answered = |record: &mut TransactionRecord| record.response = answer.clone();
    home.store.update_record(id, answered).await.unwrap();
    all_at_once().await;
    let got = newest(&app.state, "user A", place).await.unwrap();
    assert_eq!(got, headers(&[("Authorization", &bearer(1_760_001_200))]));
    // Once for the answer, and once by the newer value.
    assert_eq!(reads() - before, 3);
}

#[tokio::test]
async fn a_value_that_was_renewed_is_still_the_one_of_its_sign_in() {
    let mut app = App::new();
    let home = app.session("home").await;
    let (shop, place) = (
        "https://shop.example.com/api/me",
        "https://shop.example.com",
    );
    let bearer = |sub: &str, at: i64| format!("Bearer {}", token_of(sub, at));
    let (old, new) = (bearer("17", 1_760_000_900), bearer("17", 1_760_001_200));
    let first = row(
        shop,
        &[("Authorization", &old), ("Cookie", DEVICE)],
        200,
        &[],
    );
    app.save(&home, "user A", first).await.unwrap();
    let mut second = row(
        shop,
        &[("Authorization", &new), ("Cookie", DEVICE)],
        200,
        &[],
    );
    second.started_at += chrono::Duration::seconds(1);
    home.store.insert(second).await;
    newest(&app.state, "user A", place).await.unwrap();

    for again in [false, true] {
        if again {
            app.start_again();
        }
        let sign_ins = &app.state.sign_ins;
        let had = |lines: &[(&str, &str)]| sign_ins.had(&headers(lines), place);
        let name = Some("user A".to_string());
        for bearer in [&old, &new] {
            assert_eq!(had(&[("Authorization", bearer), ("Cookie", DEVICE)]), name);
        }
        // A finding can be that the old one still works.
        let sent = headers(&[("Authorization", &old), ("Cookie", DEVICE)]);
        assert_eq!(sign_ins.carried(&sent, place), None);
        // One that the person typed over.
        for typed in [
            &bearer("18", 1_760_000_900),
            "Bearer §token§",
            "Bearer null",
        ] {
            assert_eq!(had(&[("Authorization", typed), ("Cookie", DEVICE)]), None);
        }
        assert_eq!(had(&[("Authorization", &old), ("Cookie", A)]), None);
        // It can still work, so it stays where it was saved for, and out of
        // what the agent reads.
        let sent = draft("https", "x", &[("X-Old", &old)]);
        let api = "https://api.example.com";
        let check = |place| sign_ins.check(&sent, &sent.headers, place, &home);
        assert!(check(api).await.is_err());
        check(place).await.unwrap();
        let token = old.strip_prefix("Bearer ").unwrap();
        assert_eq!(sign_ins.values(|it| it == token).len(), 1);
    }

    // The name is given to another account. Its requests are not the old one's.
    let theirs = bearer("18", 1_760_001_500);
    let sent = [("Authorization", &*theirs), ("Cookie", DEVICE)];
    let third = row(shop, &sent, 200, &[]);
    app.save(&home, "user A", third).await.unwrap();
    let sign_ins = &app.state.sign_ins;
    let had = |lines: &[(&str, &str)]| sign_ins.had(&headers(lines), place);
    assert_eq!(had(&sent).as_deref(), Some("user A"));
    assert_eq!(had(&[("Authorization", &new), ("Cookie", DEVICE)]), None);
}

#[test]
fn one_of_two_values_with_one_name_can_be_what_is_tried() {
    let mut request = headers(&[("Cookie", &format!("{A}; sid=§1§")), ("X-Api-Key", "k-1")]);
    let now = headers(&[("Cookie", B), ("X-Api-Key", "k-2")]);
    renew(&mut request, &now);
    let expected = headers(&[("Cookie", &format!("{A}; sid=§1§")), ("X-Api-Key", "k-2")]);
    assert_eq!(request, expected);
}

#[tokio::test]
async fn an_answer_an_error_and_the_event_log_have_no_value() {
    let app = App::new();
    let session = app.session("a").await;
    let id = session.id();
    let shop = "https://shop.example.com/";
    let mut texts = Vec::new();
    let mut rows = Vec::new();
    for (url, cookie) in [
        (shop, A),
        (shop, B),
        ("https://api.example.com/", B),
        (shop, NEWER_B),
    ] {
        let row = row(url, &[("Cookie", cookie)], 200, &[]);
        rows.push(json!(row.id));
        session.store.insert(row).await;
    }
    let save = |row: &Value, name: &str| json!({ "session_id": id, "request": row, "name": name });
    let draft =
        |host: &str, name: Value| json!({ "request": draft("https", host, &[]), "name": name });
    for (path, body, status) in [
        ("", save(&rows[0], "user A"), 200),
        ("", save(&rows[0], "user B"), 409),
        ("", save(&json!("2"), "user B"), 200),
        ("", save(&rows[2], "user B"), 200),
        ("", save(&json!(Uuid::new_v4()), "user C"), 404),
        ("/for", draft("shop.example.com", Value::Null), 200),
        ("/put", draft("other.example.com", json!("user B")), 409),
        ("/put", draft("shop.example.com", json!("nobody")), 409),
        ("/update", json!({ "name": "user B" }), 200),
        ("/update", json!({ "name": "user B" }), 409),
        ("/rename", json!({ "from": "user B", "to": "user A" }), 409),
        ("/rename", json!({ "from": "user B", "to": "admin" }), 200),
        ("/remove", json!({ "name": "user A" }), 200),
    ] {
        let path = format!("/api/sign-ins{path}");
        let (got, text) = app.call("POST", &path, body.clone()).await;
        assert_eq!(got, status, "{path} {body}: {text}");
        texts.push(text);
    }
    texts.push(app.call("GET", "/api/sign-ins", Value::Null).await.1);
    let plain = row(shop, &[("Accept", "*/*")], 401, &[]);
    rows.push(json!(plain.id));
    session.store.insert(plain).await;
    for (at, name, signs_in, signed_out) in [
        (3, json!("admin"), true, false),
        (4, Value::Null, false, true),
    ] {
        let row = rows[at].as_str().unwrap();
        let path = format!("/api/transactions/{row}/sign-in?session_id={id}");
        let (_, carried) = app.call("GET", &path, Value::Null).await;
        let expected = json!({
            "name": name, "owner": name, "host": "https://shop.example.com",
            "signs_in": signs_in, "signed_out": signed_out,
        });
        assert_eq!(serde_json::from_str::<Value>(&carried).unwrap(), expected);
        texts.push(carried);
    }
    let log = session.event_log.list(None).await;
    texts.push(serde_json::to_string(&log).unwrap());
    for text in &texts {
        for cookie in [A, B, NEWER_B] {
            assert!(!text.contains(value_of(cookie)), "{text}");
        }
    }

    // The one that has it is the request it was asked for.
    let (_, text) = app
        .call(
            "POST",
            "/api/sign-ins/put",
            draft("shop.example.com", json!("admin")),
        )
        .await;
    let request = request_of(&text);
    assert_eq!(request.headers, headers(&[("Cookie", NEWER_B)]));
    let (_, text) = app
        .call("POST", "/api/sign-ins/put", json!({ "request": request }))
        .await;
    assert!(request_of(&text).headers.is_empty());
}

#[tokio::test]
async fn a_saved_value_strays_only_where_no_client_sends_it() {
    let app = App::new();
    let session = app.session("One").await;
    let shop = "https://shop.example.com";
    let mine = row("https://shop.example.com/me", &[("cookie", A)], 200, &[]);
    app.save(&session, "user A", mine).await.unwrap();
    let sign_ins = &app.state.sign_ins;
    let check = |cookie: &'static str, place: &'static str| {
        let session = session.clone();
        async move {
            let sent = draft("https", "x", &[("Cookie", cookie)]);
            sign_ins.check(&sent, &sent.headers, place, &session).await
        }
    };

    check(A, shop).await.unwrap();
    let api = "https://api.example.com";
    let why =
        "user A was not saved for https://api.example.com, only for https://shop.example.com.";
    assert_eq!(check(A, api).await.unwrap_err(), why);
    // Beside others too, and not one that no name has.
    let among = "theme=dark; sid=3f9a8b7c6d5e4f3a2b1c; x=1";
    assert_eq!(check(among, api).await.unwrap_err(), why);
    check(B, api).await.unwrap();

    // Sniper's own request there is no sign that it belongs there.
    let mut own = row("https://api.example.com/me", &[("cookie", A)], 200, &[]);
    own.notes.push(REPLAY_NOTE.to_string());
    session.store.insert(own).await;
    assert_eq!(check(A, api).await.unwrap_err(), why);
    let client = row("https://api.example.com/me", &[("cookie", A)], 200, &[]);
    session.store.insert(client).await;
    check(A, api).await.unwrap();
}

#[tokio::test]
async fn a_saved_value_is_found_wherever_a_request_has_it() {
    let app = App::new();
    let session = app.session("One").await;
    let shop = "https://shop.example.com";
    let place = "https://other.example.com";
    let (sid, token) = (value_of(A), value_of(NEWER_B));
    let bearer = format!("Bearer {token}");
    let lines = [
        ("Cookie", "short=s1; user=kim.example@mail.example.com; _ga=GA1.1.1234567890.1760000000; sid=3f9a8b7c6d5e4f3a2b1c"),
        ("Authorization", bearer.as_str()),
    ];
    let saved = row(&format!("{shop}/me"), &lines, 200, &[]);
    app.save(&session, "user A", saved).await.unwrap();
    let sign_ins = &app.state.sign_ins;
    let with = |change: &dyn Fn(&mut EditableRequest)| {
        let mut request = draft("https", "other.example.com", &[]);
        change(&mut request);
        request
    };
    let header = |name: &str, value: &str| {
        with(&|it: &mut EditableRequest| it.headers = headers(&[(name, value)]))
    };
    let body = |body: String| with(&|it: &mut EditableRequest| it.body.clone_from(&body));
    let encoded = |bytes: &[u8]| STANDARD.encode(bytes);

    for (what, request) in [
        (
            "a header of another name",
            header("X-Note", &format!("a={sid}.")),
        ),
        ("the name of a header", header(&format!("X-{sid}"), "1")),
        ("a position on the name", header("§Cookie§", A)),
        (
            "a cookie of another name",
            header("Cookie", &format!("a={sid}")),
        ),
        ("a token without its scheme", header("X-Note", token)),
        ("the path", with(&|it| it.path = format!("/c?x={sid}"))),
        ("the method", with(&|it| it.method = sid.to_string())),
        (
            "the host",
            with(&|it| it.host = format!("{sid}.example.com")),
        ),
        ("the body", body(format!("Cookie: {A}\n\n"))),
        (
            "a body of bytes",
            with(&|it| {
                it.body = encoded(&[b"\xff\x00", sid.as_bytes(), b"\xfe"].concat());
                it.body_encoding = BodyEncoding::Base64;
            }),
        ),
        (
            "percent-encoded",
            body(sid.bytes().map(|it| format!("%{it:02x}")).collect()),
        ),
        (
            "a short one by its name",
            header("Cookie", "user=kim.example@mail.example.com"),
        ),
        // Replay sends it as it is written, and many servers read it.
        (
            "a short one behind a name with a blank",
            header("Cookie ", "user=kim.example@mail.example.com"),
        ),
    ] {
        let why = sign_ins
            .check(&request, &request.headers, place, &session)
            .await
            .err();
        let why = why.unwrap_or_else(|| panic!("{what} passes"));
        assert_eq!(
            why,
            format!("user A was not saved for {place}, only for {shop}.")
        );
        sign_ins
            .check(&request, &request.headers, shop, &session)
            .await
            .expect(what);
    }
    for (what, request) in [
        (
            "what counts visits",
            header("Cookie", "_ga=GA1.1.1234567890.1760000000"),
        ),
        (
            "the address of the person",
            body("to=kim.example@mail.example.com".to_string()),
        ),
        // As far as this looks, and no farther.
        ("in Base64", body(encoded(sid.as_bytes()))),
        ("cut in two", body(format!("{}-{}", &sid[..9], &sid[9..]))),
    ] {
        sign_ins
            .check(&request, &request.headers, place, &session)
            .await
            .expect(what);
    }

    // The same value signs in at a third host, under another name.
    let api = row(
        "https://api.example.com/",
        &[("X-Auth-Token", sid)],
        200,
        &[],
    );
    app.save(&session, "user A", api).await.unwrap();
    session.store.delete_all().await.unwrap();
    let there = header("X-Note", sid);
    let api = "https://api.example.com";
    sign_ins
        .check(&there, &there.headers, api, &session)
        .await
        .unwrap();
    assert!(sign_ins
        .check(&there, &there.headers, place, &session)
        .await
        .is_err());

    // A client of the session has it in its address there.
    let client = row(&format!("{place}/c?x={sid}"), &[], 200, &[]);
    session.store.insert(client).await;
    sign_ins
        .check(&there, &there.headers, place, &session)
        .await
        .unwrap();
    let other = header("X-Note", token);
    assert!(sign_ins
        .check(&other, &other.headers, place, &session)
        .await
        .is_err());
}

#[tokio::test]
async fn a_saved_value_is_found_however_often_it_was_encoded() {
    let app = App::new();
    let session = &app.session("One").await;
    let (shop, place) = ("https://shop.example.com", "https://other.example.com");
    let forms = ["5d2e8/0a1b3c+d6e7==", "5d2e8%2F0a1b3c%2Bd6e7%3D%3D"];
    let again = "5d2e8%252F0a1b3c%252Bd6e7%253D%253D";
    let sign_ins = &app.state.sign_ins;
    let to = |place: &str, form: &str| row(&format!("{place}/c?x={form}"), &[], 200, &[]);
    let check = |place, form: &str| {
        let request = to(place, form).editable_request();
        async move {
            sign_ins
                .check(&request, &request.headers, place, &session)
                .await
        }
    };
    for (saved, sent) in [
        (forms[0], &[forms[0], forms[1]][..]),
        (
            forms[1],
            &[forms[0], forms[1], again, "5d2e8%2f0a1b3c%2bd6e7=="][..],
        ),
    ] {
        let me = |place: &str, value: &str| {
            row(
                &format!("{place}/me"),
                &[("Cookie", &format!("session={value}"))],
                200,
                &[],
            )
        };
        app.save(&session, "user A", me(shop, saved)).await.unwrap();
        for form in sent {
            assert!(check(place, form).await.is_err(), "{saved} as {form}");
            check(shop, form).await.unwrap();
        }
        for wrong in ["5d2e8%2F0a1b3c%2Bd6e8%3D%3D", "5d2e8"] {
            check(place, wrong).await.expect(wrong);
        }
        // Saved for both places, in another form there.
        app.save(&session, "user A", me(place, forms[0]))
            .await
            .unwrap();
        session.store.delete_all().await.unwrap();
        check(place, sent[1]).await.unwrap();
        // A client of the session sends it so.
        let third = "https://api.example.com";
        assert!(check(third, saved).await.is_err());
        let client = to(third, sent[1]);
        session.store.insert(client).await;
        check(third, saved).await.unwrap();
        session.store.delete_all().await.unwrap();
        sign_ins.remove("user A").await.unwrap();
    }
}

// It has no row in History yet, and a client sends it there.
#[tokio::test]
async fn a_held_request_tells_where_a_client_sends_a_value() {
    let app = App::new();
    let session = app.session("One").await;
    let saved = row("https://shop.example.com/me", &[("Cookie", A)], 200, &[]);
    app.save(&session, "user A", saved).await.unwrap();
    let api = |lines: &[(&str, &str)]| draft("https", "api.example.com", lines);
    let held = crate::intercept::InterceptRecord {
        id: Uuid::new_v4(),
        started_at: Utc::now(),
        peer_addr: String::new(),
        request: api(&[("Cookie", A)]),
        is_websocket: false,
    };
    let queue = session.clone();
    let waits = tokio::spawn(async move { queue.intercepts.enqueue(held).await });
    while session.intercepts.held().await == 0 {
        tokio::task::yield_now().await;
    }
    let changed = api(&[("Cookie", &format!("{A}; role=admin"))]);
    let check = |place| {
        app.state
            .sign_ins
            .check(&changed, &changed.headers, place, &session)
    };
    check("https://api.example.com").await.unwrap();
    for place in ["https://other.example.com", "http://api.example.com"] {
        assert!(check(place).await.is_err(), "{place}");
    }
    session.intercepts.drop_all().await;
    waits.await.unwrap();
    assert!(check("https://api.example.com").await.is_err());
}

#[tokio::test]
async fn an_update_does_not_take_who_signed_in_after_the_account() {
    let app = App::new();
    let home = app.session("home").await;
    let (me, place) = ("https://shop.example.com/me", "https://shop.example.com");
    let bearer = |sub: &str, at: i64| format!("Bearer {}", token_of(sub, at));
    let sent = |value: &str| row(me, &[("Authorization", value)], 200, &[]);
    let ours = bearer("17", 1_760_000_900);
    app.save(&home, "user A", sent(&ours)).await.unwrap();
    let sign_ins = &app.state.sign_ins;
    let has = || sign_ins.headers("user A", place).unwrap()[0].value.clone();

    // The browser is signed out, and in as somebody that has no name here.
    home.store.insert(sent(&bearer("18", 1_760_001_200))).await;
    let update = || sign_ins.update("user A", None, &home.store);
    assert_eq!(update().await.err().unwrap(), NOTHING_NEWER);
    assert_eq!(has(), ours);
    // Nor who somebody acts as beside their own sign-in.
    let theirs = format!("admin_token={}", token_of("18", 1_760_001_200));
    let as_18 = [("Authorization", &*ours), ("Cookie", &*theirs)];
    home.store.insert(row(me, &as_18, 200, &[])).await;
    assert_eq!(update().await.err().unwrap(), NOTHING_NEWER);
    // The same account with other rights is still the one.
    let claims = json!({ "sub": "17", "role": "admin", "iat": 1_760_001_300 });
    let again = format!("Bearer {}", token(claims));
    home.store.insert(sent(&again)).await;
    update().await.unwrap();
    assert_eq!(has(), again);
}

#[tokio::test]
async fn a_header_against_forgery_brings_nobody_else_with_it() {
    let of_a_token = format!("admin_token={}", token_of("1", 1_760_000_900));
    for admin in [&*of_a_token, "admin_session=4f3a2b1c0d9e8f7a"] {
        a_header_brings_nobody_else(admin).await;
    }
}

async fn a_header_brings_nobody_else(admin: &str) {
    let app = App::new();
    let home = app.session("home").await;
    let (shop, place) = ("https://shop.example.com/", "https://shop.example.com");
    let customer = format!("Bearer {}", token_of("17", 1_760_000_900));
    let saved = row(shop, &[("Cookie", admin)], 200, &[]);
    let mut later = saved.started_at;
    app.save(&home, "admin", saved).await.unwrap();
    // The admin's own page, and then what the admin sends as a customer.
    let own = [("Cookie", admin), ("X-CSRF-Token", "3f9a8b7c-own")];
    let as_customer = [
        ("Cookie", admin),
        ("Authorization", &*customer),
        ("X-CSRF-Token", "9c8b7a6d-theirs"),
    ];
    for lines in [&own[..], &as_customer[..]] {
        let mut sent = row(shop, lines, 200, &[]);
        later += chrono::Duration::seconds(1);
        sent.started_at = later;
        home.store.insert(sent).await;
    }
    let mut request = draft(
        "https",
        "shop.example.com",
        &[("Cookie", A), ("X-CSRF-Token", "7d1e2f3a-other")],
    );
    let left = put_as(&app.state, &home, &mut request, Some("admin"), place).await;
    assert_eq!((request.headers, left), (headers(&own), Ok(false)));
}

// The app renews its token every few minutes, and a write is long ago by then.
#[tokio::test]
async fn an_account_keeps_its_header_against_forgery_when_its_token_is_renewed() {
    let app = App::new();
    let here = app.session("here").await;
    let place = "https://shop.example.com";
    let shop = "https://shop.example.com/api/me";
    let of = |sub: &str, at: u32| {
        let claims = json!({ "sub": sub, "iat": at, "exp": at + 900 });
        format!("Bearer {}", token(claims))
    };
    // The one that wrote was not the newest when it was saved, nor later.
    let (first, wrote, newest) = (
        of("18", 1_760_000_000),
        of("18", 1_760_000_900),
        of("18", 1_760_001_800),
    );
    let before = "sid=5c6b7a8d9e0f1a2b3c4d";
    for cookie in [before, B] {
        let sent = [("authorization", &*first), ("cookie", cookie)];
        let saved = app.save(&here, "user B", row(shop, &sent, 200, &[]));
        saved.await.unwrap();
    }
    let mut later = Utc::now();
    let mut add = |lines: &[(&str, &str)]| {
        later += chrono::Duration::seconds(1);
        let mut record = row(shop, lines, 200, &[]);
        record.started_at = later;
        here.store.insert(record)
    };
    let writes = [
        ("authorization", &*wrote),
        ("cookie", B),
        ("x-csrf-token", "9c8b7a6d-of-b"),
    ];
    add(&writes).await;
    // A session from before an Update has a token of its own.
    let ended = [
        ("authorization", &*wrote),
        ("cookie", before),
        ("x-csrf-token", "of-the-session-before"),
    ];
    add(&ended).await;
    // An admin's cookie beside a token of the account is not the account.
    let as_b = [
        ("authorization", &*newest),
        ("cookie", A),
        ("x-csrf-token", "of-somebody-else"),
    ];
    add(&as_b).await;
    add(&[("authorization", &*newest), ("cookie", B)]).await;

    let asked = [
        ("authorization", &*of("17", 1_760_000_000)),
        ("cookie", A),
        ("x-csrf-token", "3f9a8b7c-of-a"),
    ];
    let mut request = draft("https", "shop.example.com", &asked);
    request.method = "PATCH".to_string();
    let left = put_as(&app.state, &here, &mut request, Some("user B"), place).await;
    let own = [
        ("authorization", &*newest),
        ("cookie", B),
        ("x-csrf-token", "9c8b7a6d-of-b"),
    ];
    assert_eq!((request.headers, left), (headers(&own), Ok(false)));
}

#[tokio::test]
async fn an_account_gets_its_own_header_against_forgery() {
    let app = App::new();
    let here = app.session("here").await;
    let home = app.session("home").await;
    let shop = "https://shop.example.com/";
    let place = "https://shop.example.com";
    let save =
        |session, name, cookie| app.save(session, name, row(shop, &[("Cookie", cookie)], 200, &[]));
    save(&here, "user A", A).await.unwrap();
    save(&home, "user B", B).await.unwrap();
    const OF_A: &str = "3f9a8b7c-of-a";
    const OF_B: &str = "9c8b7a6d-of-b";
    const NEWER: &str = "7d1e2f3a-of-b";

    let put = |name: Option<&'static str>, lines: &[(&str, &str)], body: &str| {
        let mut request = draft("https", "shop.example.com", lines);
        (request.method, request.body) = ("POST".to_string(), body.to_string());
        let (state, here) = (Arc::clone(&app.state), Arc::clone(&here));
        async move {
            let left = put_as(&state, &here, &mut request, name, place).await;
            (request.headers, left.unwrap())
        }
    };
    let asked = [("Cookie", A), ("Accept", "*/*"), ("X-CSRF-Token", OF_A)];

    // Nobody saw user B send one, and what is there is the owner's.
    let (sent, left) = put(Some("user B"), &asked, "").await;
    let not_found = [("Cookie", B), ("Accept", "*/*"), ("X-CSRF-Token", OF_A)];
    assert_eq!((sent, left), (headers(&not_found), true));

    let with = |url: &str, cookie: &str, token: &str, status: u16| {
        row(
            url,
            &[("cookie", cookie), ("x-csrf-token", token)],
            status,
            &[],
        )
    };
    let mut later = Utc::now();
    let mut add = |mut record: TransactionRecord, note: Option<&str>| {
        later += chrono::Duration::seconds(1);
        record.started_at = later;
        record.notes.extend(note.map(String::from));
        record
    };
    let both = format!("{B}; XSRF-TOKEN={NEWER}");
    // It was saved from another session, and the newest is there.
    here.store.insert(add(with(shop, B, OF_B, 200), None)).await;
    home.store
        .insert(add(with(shop, &both, NEWER, 200), None))
        .await;
    // Not of user B, not at this place, not signed in, and not of a client.
    let other = "https://other.example.com/";
    here.store
        .insert(add(with(shop, A, "of-user-a-too", 200), None))
        .await;
    here.store
        .insert(add(with(other, B, "of-another-host", 200), None))
        .await;
    here.store
        .insert(add(with(shop, B, "signed-out-now", 401), None))
        .await;
    let sent = add(with(shop, B, "of-the-owner-again", 200), Some(REPLAY_NOTE));
    here.store.insert(sent).await;
    // The cookie of a double submit comes along, or the two would differ.
    let own = [
        ("cookie", &*both),
        ("x-csrf-token", NEWER),
        ("Accept", "*/*"),
    ];
    let (sent, left) = put(Some("user B"), &asked, "").await;
    assert_eq!((sent, left), (headers(&own), false));

    // One in a form stays, and so does the owner's when nobody is signed in.
    let (_, left) = put(Some("user B"), &asked, "authenticity_token=3f9a8b7c&a=1").await;
    assert!(left);
    let (sent, left) = put(None, &asked, "").await;
    assert_eq!((sent, left), (headers(&asked[1..]), true));

    // Without one, or with a flag that is the same for all, there is nothing
    // to change.
    for more in [("Accept", "*/*"), ("X-CSRF", "1")] {
        let (sent, left) = put(Some("user B"), &[("Cookie", A), more], "").await;
        assert_eq!((sent, left), (headers(&[("Cookie", B), more]), false));
    }
    let nowhere = "https://other.example.com";
    let mut request = draft("https", "other.example.com", &asked);
    let refused = put_as(&app.state, &here, &mut request, Some("user B"), nowhere).await;
    assert!(refused.is_err() && request.headers == headers(&asked));
}

// ── Whose a request is ──

/// When the rows below begin, so that no token of theirs had ended by then and each
/// has since.
static BEGAN: std::sync::LazyLock<DateTime<Utc>> =
    std::sync::LazyLock::new(|| Utc::now() - chrono::Duration::hours(1));

/// Headers in short: `K` is the key of an app, `S1` a cookie of a session, `D1`
/// one of a device, `r1` one of another path, `ubob` one that says as whom an admin
/// acts, `17@1` a token of account 17 from time 1, and `at=17@1` one in a cookie.
/// Somebody made `17@1x`, with another signature, `17@1n`, with none, `17@2k`, with that
/// of `17@1`, and `17@1s`, with its own times and a secret that they guessed.
fn in_short(text: &str) -> Vec<HeaderRecord> {
    let of = |text: &str| {
        let (sub, at) = text.split_once('@').unwrap();
        let real = |at: i64| token_of(sub, BEGAN.timestamp() + 300 * at);
        let made = at.trim_end_matches(char::is_alphabetic);
        let token = real(made.parse().unwrap());
        let signed = |by: &str| format!("{}.{by}", token.rsplit_once('.').unwrap().0);
        match &at[made.len()..] {
            "x" => signed("b3RoZXI"),
            "n" => signed(""),
            "k" => signed(real(1).rsplit_once('.').unwrap().1),
            "s" => token_of(
                sub,
                ends(&(String::new(), token)).unwrap().timestamp() - 290,
            ),
            _ => token,
        }
    };
    let long = |number: &str| format!("{number}f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c");
    let (mut found, mut cookies) = (Vec::new(), Vec::new());
    for word in text.split_whitespace() {
        match word.split_at(1) {
            ("K", number) => found.push(("X-Api-Key", long(&format!("4{number}")))),
            ("S", number) => cookies.push(format!("session={}", long(number))),
            ("D", number) => cookies.push(format!("device={}", long(number))),
            ("r", number) => cookies.push(format!("refresh_token=7e6d5c4b3a2f1e0d{number}")),
            ("u", name) => cookies.push(format!("acting_user={name}")),
            ("a", token) => cookies.push(format!("at={}", of(&token[2..]))),
            _ => found.push(("Authorization", format!("Bearer {}", of(word)))),
        }
    }
    if !cookies.is_empty() {
        found.push(("Cookie", cookies.join("; ")));
    }
    let lines: Vec<_> = found.iter().map(|(name, it)| (*name, &**it)).collect();
    headers(&lines)
}

/// Who a request is of for each that asks, once `steps` came after `before`, in
/// which it was sent: the owner, as whom it goes out, a retest, the Fuzzer, a run
/// that began before the steps, whose header against forgery it has, and a check.
/// `sniper` in front of it was sent by Sniper, `POST` is a write, as are `mutation`,
/// `logout` and `override` by GET, `link` has its token in the address too, and
/// `refused` was answered with 401.
async fn whose(before: &str, request: &str, steps: &str) -> String {
    let (app, place) = (App::new(), "https://shop.example.com");
    let session = app.session("a").await;
    let second = std::cell::Cell::new(0);
    let sent = |host: &str, what: &str| {
        let url = format!("https://{host}.example.com/api/me");
        let mut record = row(&url, &[], 200, &[]);
        const HOW: [&str; 7] = [
            "sniper", "POST", "mutation", "logout", "override", "link", "refused",
        ];
        let is_header = |it: &&str| !HOW.contains(it);
        let how: Vec<_> = what.split(' ').take_while(|it| !is_header(it)).collect();
        record.request.headers = in_short(
            &what
                .split(' ')
                .filter(is_header)
                .collect::<Vec<_>>()
                .join(" "),
        );
        for how in how {
            match how {
                "sniper" => record.notes.push(REPLAY_NOTE.to_string()),
                "POST" => record.method = how.to_string(),
                "mutation" => record.path = "/graphql?query=mutation+Add{add{id}}".to_string(),
                "logout" => record.path = "/logout?next=/home".to_string(),
                "link" => {
                    let token = &record.request.headers.last().unwrap().value;
                    let token = token.rsplit(['=', ' ']).next().unwrap();
                    record.path = format!("/files/1002?access_token={token}");
                }
                "override" => {
                    let delete = headers(&[("X-HTTP-Method-Override", "DELETE")]);
                    record.request.headers.extend(delete);
                }
                _ => record.status = Some(401),
            }
        }
        second.set(second.get() + 1);
        record.started_at = *BEGAN + chrono::Duration::seconds(second.get());
        record
    };
    // The server gave its clients those that nobody made.
    let words = [before, request, steps].join(" ").replace(';', " ");
    let tokens = words
        .split(' ')
        .filter(|it| it.contains('@') && !it.ends_with(char::is_alphabetic));
    let given = in_short(&tokens.collect::<Vec<_>>().join(" "));
    let given: Vec<_> = given.iter().map(|it| ("Set-Cookie", &*it.value)).collect();
    let mut signs_in = row("https://login.example.com/token", &[], 200, &given);
    signs_in.started_at = *BEGAN;
    session.store.insert(signs_in).await;
    // What comes in `before` was there first.
    second.set(100);
    let mut captured = sent("shop", request);
    second.set(0);
    let forgery = headers(&[("X-Csrf-Token", "of-this-request")]);
    captured.request.headers.extend(forgery.iter().cloned());
    let captured = (captured.id, session.store.insert(captured).await).0;
    let captured = session.store.get(captured).await.unwrap();
    let own = captured.editable_request();

    let sign_ins = &app.state.sign_ins;
    let mut kept = (None, None, None);
    let all = [before, "captured", steps].join(";");
    for step in all.split(';').map(str::trim).filter(|it| !it.is_empty()) {
        let (does, rest) = step.split_once(' ').unwrap_or((step, ""));
        let (name, what) = rest.split_once(' ').unwrap_or((rest, ""));
        match does {
            "save" => _ = app.save(&session, name, sent("shop", what)).await.unwrap(),
            "elsewhere" => _ = app.save(&session, name, sent("api", what)).await.unwrap(),
            "update" => {
                session.store.insert(sent("shop", what)).await;
                let updated = sign_ins.update(name, Some(place), &session.store);
                updated.await.unwrap();
            }
            "rename" => _ = sign_ins.rename(name, what).await.unwrap(),
            "remove" => sign_ins.remove(name).await.unwrap(),
            "seen" => _ = session.store.insert(sent("shop", rest)).await,
            "leaves" => {
                let mut leaves = sent("shop", rest);
                leaves.path = "/logout".to_string();
                session.store.insert(leaves).await;
            }
            _ => {
                second.set(100);
                let had = sign_ins.had(&own.headers, place);
                let who = had.as_ref().and_then(|name| sign_ins.id(name, place));
                kept = (sign_ins.carried(&own.headers, place), had, who);
            }
        }
    }

    // What goes out says it: the newest values of a name in the request, or the
    // request as it was.
    let names = sign_ins.names_for(place);
    let goes_as = |sent: &[HeaderRecord]| {
        let as_name = |name: &&String| {
            let mut own = own.headers.clone();
            renew(&mut own, &sign_ins.headers(name, place).unwrap());
            own == sent
        };
        (sent != own.headers).then(|| names.iter().find(as_name).cloned())
    };
    let who = |name: Option<String>, sent: Option<&[HeaderRecord]>| {
        let told = name.unwrap_or_else(|| "-".to_string());
        match sent.and_then(goes_as) {
            Some(sent) if sent.as_ref() != Some(&told) => format!("{told}, sent as {sent:?}"),
            _ => told,
        }
    };

    let mut told = vec![
        who(sign_ins.owner(&own.headers, place), None),
        who(sign_ins.had(&own.headers, place), None),
    ];
    let check = json!({
        "control_id": captured.id, "control": "", "shows": [], "was_there": true,
        "sign_in": kept.0, "control_sign_in": kept.0,
    });
    let retest = |category: &str| {
        let finding = json!({
            "id": Uuid::new_v4(), "record_id": captured.id, "found_at": Utc::now(),
            "severity": "info", "category": category, "title": "", "detail": "", "evidence": "",
            "host": "shop.example.com", "path": "/api/me", "check": check,
        });
        let finding: crate::scanner::ScannerFinding = serde_json::from_value(finding).unwrap();
        let (state, session) = (&app.state, &session);
        async move {
            let id = finding.id;
            session.scanner.replace_all(vec![finding]).await;
            crate::recheck::Plan::of(state, session, id)
                .await
                .unwrap()
                .attack
        }
    };
    let attack = retest("").await;
    told.push(who(attack.sign_in, Some(&attack.request.headers)));
    // What is found of a token is not told by another one.
    if kept.0.is_none() {
        let carried = sign_ins.carried(&own.headers, place);
        assert_eq!(retest(crate::access::token::TOKEN).await.sign_in, carried);
    }

    let mut workspace = session.workspace.snapshot().await;
    workspace.fuzzer.sign_in = kept.1;
    session.workspace.replace_snapshot(workspace).await;
    let fuzzer = crate::fuzzer::sign_in_of(&app.state, &session, &own, None).await;
    let named = |id: Uuid| {
        names
            .iter()
            .find(|name| sign_ins.id(name, place) == Some(id))
            .cloned()
    };
    told.push(who(fuzzer.and_then(|(id, _)| named(id)), None));

    // Its name is not told, so only what goes out says as whom.
    let run = renewed(&app.state, kept.2, place, &own).await;
    told.push(match goes_as(&run.headers) {
        Some(name) => name.unwrap_or("mixed".to_string()),
        None => kept.2.and_then(named).unwrap_or("-".to_string()),
    });

    let mut its_own = Vec::new();
    for name in &names {
        let values = sign_ins.headers(name, place).unwrap();
        let tokens = ["x-csrf-token".to_string()];
        let found = newest_with(&app.state, &session, name, &values, place, &tokens).await;
        its_own.extend(found.map(|_| name.clone()));
    }
    told.push(match its_own.is_empty() {
        true => "-".to_string(),
        false => its_own.join("+"),
    });

    let mut checked = own.clone();
    let taken = Taken::of(&session.store);
    let reads = only_reads(&captured);
    let name = sign_ins.goes_on_as(&own, place, reads, &taken).await;
    if let Some(name) = &name {
        let renewed = renew_as(&app.state, name, place, &mut checked.headers);
        renewed.await.unwrap();
    }
    told.push(who(name, Some(&checked.headers)));
    told.join(" ")
}

#[tokio::test]
async fn a_token_that_comes_back_to_who_sent_it_was_given_by_nobody() {
    let app = App::new();
    let store = &app.session("a").await.store;
    let (place, now) = ("https://shop.example.com", Utc::now());
    let url = "https://shop.example.com/debug";
    let token = token_of("17", now.timestamp());
    let pair = ("cookie at".to_string(), token.clone());
    let gave = || async { Taken::of(store).gave(place, &pair).await };
    let cookie = format!("at={token}");
    let answer = |sent: &[(&str, &str)], minutes| {
        let mut record = row(url, sent, 200, &[("X-Debug", &cookie)]);
        record.started_at = now + chrono::Duration::minutes(minutes);
        record
    };
    store.insert(answer(&[("Cookie", &cookie)], 0)).await;
    assert!(!gave().await);
    // Nor is one that an answer had only later.
    store.insert(answer(&[], 1)).await;
    assert!(!gave().await);
    store.insert(answer(&[], -1)).await;
    assert!(gave().await);
}

// The number of a row is that of its session, and a check can run in another one.
#[tokio::test]
async fn a_newer_sign_in_is_named_with_its_session() {
    let (app, place) = (App::new(), "https://shop.example.com");
    let (home, other) = (app.session("a").await, app.session("b").await);
    let of = |cookies: &str| {
        let mut record = row("https://shop.example.com/api/me", &[], 200, &[]);
        record.request.headers = headers(&[("Cookie", cookies)]);
        record
    };
    app.save(&home, "ada", of("session=1f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c"))
        .await
        .unwrap();
    let says = |session: Arc<SessionContext>| {
        let state = app.state.clone();
        async move { newer_one(&state, &session, "ada", place).await }
    };
    assert_eq!(says(home.clone()).await, None);
    let newer = of("session=2f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c");
    let id = newer.id;
    home.store.insert(newer).await;
    let number = home.store.get(id).await.unwrap().sequence;
    let has = format!("a newer sign-in in #{number}: if it is ada's, update ada");
    assert_eq!(says(home.clone()).await, Some(format!("HTTP has {has}")));
    assert_eq!(
        says(other).await,
        Some(format!("HTTP of its session has {has}"))
    );

    // It is known whose that one is, and Update takes none of somebody else.
    let bobs = home.store.get(id).await.unwrap();
    let sign_ins = &app.state.sign_ins;
    sign_ins.save(home.id(), "bob", &bobs).await.unwrap();
    assert_eq!(says(home.clone()).await, None);
    assert_eq!(
        sign_ins.update("ada", None, &home.store).await.unwrap_err(),
        NOTHING_NEWER
    );
    // Also once bob has another one.
    let another = of("session=3f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c");
    sign_ins.save(home.id(), "bob", &another).await.unwrap();
    assert_eq!(says(home).await, None);
}

// Each that asks whose a request is, by all that can become of a sign-in. A
// request that goes out as somebody else and an owner who is not are the two that
// must never be; "-" leaves it as it was captured.
#[tokio::test]
async fn whose_a_request_is_whoever_asks() {
    let (ada, ada2, nobody, visitor) = (
        "ada ada ada ada ada ada ada",
        "ada2 ada2 ada2 ada2 ada2 ada2 ada2",
        "- - - - - - -",
        "visitor visitor visitor visitor visitor visitor visitor",
    );
    // What was saved when it was sent; the request; what came after. Then the
    // owner, as whom it goes out, a retest, the Fuzzer, a run, the header, and a check.
    let table = [
        // A token that names the account.
        ("save ada K 17@1", "K 17@1", "", ada),
        ("save ada K 17@1", "K 17@1", "update ada K 17@2", ada),
        ("save ada K 17@1", "K 17@1", "save ada K 17@2", ada),
        ("save ada K 17@2", "K 17@1", "", "ada - - - - ada ada"),
        ("save ada K 17@2", "K 18@1", "", nobody),
        ("save ada K 17@1", "K 17@1", "save ada K 18@2", nobody),
        ("save ada K 17@1", "K 17@1", "rename ada ada2", ada2),
        (
            "save ada K 17@1",
            "K 17@1",
            "rename ada ada2; update ada2 K 17@2",
            "ada2 ada2 ada2 - ada2 ada2 ada2",
        ),
        (
            "save ada K 17@1",
            "K 17@1",
            "rename ada ada2; update ada2 K 17@2; save ada K 18@2",
            "ada2 ada2 ada2 - ada2 ada2 ada2",
        ),
        ("save ada K 17@1", "K 17@1", "remove ada", nobody),
        (
            "save ada K 17@1",
            "K 17@1",
            "remove ada; save ada K 17@3",
            "ada - ada - - ada ada",
        ),
        (
            "save ada K 17@1; elsewhere ada K 17@1",
            "K 17@1",
            "update ada K 17@2; elsewhere ada K 17@2",
            ada,
        ),
        // One that no sign-in had, as those between two updates.
        (
            "save ada K 17@1",
            "K 17@2",
            "update ada K 17@3",
            "ada - ada - - ada ada",
        ),
        (
            "save ada K 17@1; seen K 17@2",
            "sniper K 17@2",
            "update ada K 17@3",
            "ada - ada - - - ada",
        ),
        // As whom an admin acts is no token, and stays as it was.
        (
            "save ada 17@1 ubob",
            "17@1 ubob",
            "update ada 17@2 ucarl",
            "ada - ada - ada - -",
        ),
        (
            "save ada 17@1 ubob",
            "17@2 ubob",
            "update ada 17@3 ucarl",
            "ada - - - - - -",
        ),
        // One that has not ended goes out in a retest, as the finding has it.
        (
            "save ada K 17@1",
            "K 17@40",
            "update ada K 17@41",
            "ada - - - - ada ada",
        ),
        // That no client sent, that a server refused, or in a write.
        (
            "save ada K 17@1",
            "sniper K 17@2",
            "update ada K 17@3",
            "ada - - - - - -",
        ),
        (
            "save ada K 17@1",
            "refused K 17@2",
            "update ada K 17@3",
            "ada - - - - - -",
        ),
        (
            "save ada K 17@1",
            "POST K 17@2",
            "update ada K 17@3",
            "ada - - - - ada -",
        ),
        (
            "save ada K 17@1",
            "mutation K 17@2",
            "update ada K 17@3",
            "ada - - - - ada -",
        ),
        (
            "save ada K 17@1",
            "logout K 17@2",
            "update ada K 17@3",
            "ada - - - - ada -",
        ),
        (
            "save ada K 17@1",
            "override K 17@2",
            "update ada K 17@3",
            "ada - - - - ada -",
        ),
        // Its address has the token of before still, and both have to be the same.
        (
            "save ada K 17@1",
            "link K 17@2",
            "update ada K 17@3",
            "ada - - - - ada -",
        ),
        (
            "save ada K 17@1",
            "link K 17@1",
            "update ada K 17@2",
            "ada ada - ada ada ada ada",
        ),
        // Somebody made it to try the signature, and the server took it.
        ("save ada K 17@2", "K 17@2x", "", "ada - - - - ada -"),
        (
            "save ada K 17@1; seen K 17@2",
            "K 17@2x",
            "update ada K 17@3",
            "ada - - - - ada -",
        ),
        (
            "save ada K 17@1",
            "K 17@2n",
            "update ada K 17@3",
            "ada - - - - ada -",
        ),
        (
            "save ada K 17@1",
            "K 17@2k",
            "update ada K 17@3",
            "ada - - - - ada -",
        ),
        // Or with a secret that they had guessed: no answer had it, and a page that is
        // for everybody takes any.
        (
            "save ada K 17@1",
            "K 17@2s",
            "update ada K 17@3",
            "ada - - - - ada -",
        ),
        (
            "save ada K 17@1; seen K 17@2s",
            "refused K 17@2s",
            "update ada K 17@3",
            "ada - - - - - -",
        ),
        // An old one that still works is what such a finding can be about: its client
        // had a newer one, had signed out, or it had ended by then.
        (
            "save ada K 17@1; seen K 17@3",
            "K 17@2",
            "",
            "ada - - - - ada ada",
        ),
        (
            "save ada K 17@1; seen K 17@2; leaves K 17@2",
            "sniper K 17@2",
            "update ada K 17@3",
            "ada - - - - - ada",
        ),
        ("", "K 17@-2", "save ada K 17@1", "ada - - - - ada ada"),
        // An admin who acts as the account, and a token that stands elsewhere now.
        ("save ada 17@1", "17@2 at=1@2", "update ada 17@3", nobody),
        (
            "save ada at=17@1",
            "17@2",
            "update ada at=17@3",
            "ada - - - - ada -",
        ),
        // One more value, one less, and one of somebody else beside it.
        ("save ada K 17@1", "K 17@1", "update ada K 17@2 r2", ada),
        (
            "save ada K 17@1",
            "K 17@1 r1",
            "update ada K 17@2 r2",
            "- - ada - ada - -",
        ),
        (
            "save ada K 17@1 D1",
            "K 17@1 D1",
            "update ada K 17@2",
            "ada ada ada ada ada - ada",
        ),
        (
            "save ada K 17@1",
            "K 17@1 at=18@1",
            "",
            "ada ada ada ada ada - ada",
        ),
        (
            "save ada K 17@1",
            "K 17@1 at=18@1",
            "update ada K 17@2",
            "ada ada ada ada ada - ada",
        ),
        (
            "save ada K 17@1; save bob K at=18@1",
            "K 17@1 at=18@1",
            "",
            nobody,
        ),
        // A cookie that names nobody.
        ("save ada K S1", "K S1", "", ada),
        ("save ada K S1", "K S3", "", nobody),
        (
            "save ada K S1",
            "K S1",
            "update ada K S2",
            "- - ada - ada - -",
        ),
        ("save ada K S1", "K S1", "save ada K S2", "- - ada - - - -"),
        (
            "save ada K S1",
            "K S1 r1",
            "update ada K S2 r2",
            "- - ada - ada - -",
        ),
        (
            "save ada K S1",
            "K S1 r1",
            "update ada K S2 r2; update ada K S3 r3",
            "- - ada - ada - -",
        ),
        (
            "save ada K S1 r1",
            "K S1 r1",
            "save ada K S2",
            "- - ada - - - -",
        ),
        (
            "save ada K S1",
            "K S1",
            "rename ada ada2; update ada2 K S2",
            "- - ada2 - ada2 - -",
        ),
        (
            "save ada K S1",
            "K S1",
            "rename ada ada2; save ada2 K S2",
            "- - - - - - -",
        ),
        (
            "save ada K S1",
            "K S1",
            "rename ada ada2; update ada2 K S2; save ada K S3",
            "- - ada2 - ada2 - -",
        ),
        ("save ada K S1", "K S1", "remove ada; save ada K S3", nobody),
        (
            "save ada K S1",
            "K S1",
            "remove ada; save ada K 18@1",
            nobody,
        ),
        ("save ada K S1", "K S1", "save ada K 18@1", nobody),
        (
            "save ada K S1; elsewhere ada K S1",
            "K S1",
            "update ada K S2; elsewhere ada K S2",
            "- - ada - ada - -",
        ),
        ("save ada K1", "K1", "save ada K2", "- - ada - - - -"),
        // It was saved under a wrong name first.
        (
            "save bob K S1; save bob K S3; save ada K S1",
            "K S1",
            "update ada K S2",
            "- - ada - ada - -",
        ),
        (
            "save bob K S1; save bob K S3; save ada K S1",
            "K S1",
            "update ada K S2; remove ada",
            nobody,
        ),
        // Both, and a page that has a part of them.
        (
            "save ada S1 17@1",
            "S1 17@1",
            "update ada S2 17@2",
            "ada - ada - ada - -",
        ),
        (
            "save ada S1 17@2",
            "S1 17@1",
            "save ada S2 17@3",
            "ada - - - - - -",
        ),
        ("save ada S1 17@1", "S3 17@1", "", nobody),
        ("save ada S1 17@1", "S1", "", "ada ada - ada ada - ada"),
        (
            "save ada S1 17@1",
            "S1",
            "update ada S2 17@2",
            "ada - - - ada - -",
        ),
        ("save ada S1 17@1", "S1 D1", "", nobody),
        (
            "save ada D1 at=17@1 17@1",
            "D1 at=17@1",
            "update ada D1 at=17@2 17@2",
            ada,
        ),
        ("save ada S1 17@1", "S1 18@2", "save ada S2 18@1", nobody),
        // Two accounts in one browser, or behind the key of one app.
        ("save ada D1 17@1", "D1", "", "ada - - - - - -"),
        ("save ada D1 S1 17@1; save bob D1 S2 18@1", "D1", "", nobody),
        (
            "save ada D1 S1 17@1; save bob D1 S2 18@1",
            "D1 S1",
            "",
            "ada ada - ada ada - ada",
        ),
        (
            "save ada D1 S1; save bob D1 S3",
            "D1 S3",
            "update ada D1 S2; remove bob",
            nobody,
        ),
        (
            "save ada D1 S1; save bob D1 S3",
            "D1 S3",
            "update ada D1 S2; remove bob; rename ada bob",
            nobody,
        ),
        (
            "save ada 90@1 S1; save visitor2 90@1",
            "90@1 S3",
            "",
            nobody,
        ),
        (
            "save ada 90@1 S1",
            "90@1 S1",
            "remove ada; save bob 90@1 S3",
            nobody,
        ),
        (
            "save ada 90@1 S1",
            "90@1 S1",
            "remove ada; save ada 90@1 S3",
            nobody,
        ),
    ];
    let alone = [
        ("save ada K S1", "K", "", "ada - - - - - -"),
        ("save ada K S1; save visitor K", "K", "", visitor),
    ];
    // A visitor beside them who sends the key of the app alone.
    let beside = table
        .iter()
        .filter(|(_, request, ..)| request.contains('K'));
    let beside = beside.map(|(before, request, steps, expected)| {
        let before = format!("{before}; save visitor K");
        (before, *request, *steps, *expected)
    });
    let table = table.iter().chain(&alone);
    let table =
        table.map(|(before, request, steps, it)| (before.to_string(), *request, *steps, *it));
    let mut wrong = Vec::new();
    for (before, request, steps, expected) in table.chain(beside) {
        let told = whose(&before, request, steps).await;
        if told != expected {
            wrong.push(format!(
                "{before} | {request} | {steps}\n  is {told}\n  not {expected}"
            ));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}
