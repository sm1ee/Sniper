//! A saved sign-in as sniper-cli uses it: by its name. The values go into the
//! tab or the draft, on the host they were saved for, and to no output.
use std::{path::PathBuf, sync::Arc};

use axum::http::HeaderMap;
use serde_json::{json, Value};
use sniper::{
    config::AppConfig,
    model::{MessageRecord, TransactionRecord},
    state::AppState,
};
use tokio::task::JoinHandle;
use uuid::Uuid;

const COOKIE: &str = "4f1c9a7d2b8e60531122334455667788";
const TOKEN: &str = "fixture-token-0123456789abcdef";
const SECOND: &str = "99887766554433221100ffeeddccbbaa";

struct Fixture {
    dir: PathBuf,
    api: String,
    state: Arc<AppState>,
    server: JoinHandle<()>,
}

impl Fixture {
    async fn start() -> Self {
        let dir = std::env::temp_dir().join(format!("sniper-cli-sign-ins-{}", Uuid::new_v4()));
        let state = Arc::new(
            AppState::new(AppConfig {
                data_dir: dir.clone(),
                proxy_addr: "127.0.0.1:0".parse().unwrap(),
                ui_addr: "127.0.0.1:0".parse().unwrap(),
                max_entries: 100,
                max_transaction_entries: 100,
                body_preview_bytes: 1024,
            })
            .unwrap(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let app = sniper::api::router(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            dir,
            api,
            state,
            server,
        }
    }

    /// A captured request to `host`, signed in with `cookie`.
    async fn capture(&self, host: &str, cookie: &str) -> Uuid {
        self.capture_as(host, cookie, 200).await
    }

    async fn capture_as(&self, host: &str, cookie: &str, status: u16) -> Uuid {
        let mut headers = HeaderMap::new();
        headers.insert("host", host.parse().unwrap());
        headers.insert("cookie", format!("session={cookie}").parse().unwrap());
        headers.insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
        headers.insert("accept", "*/*".parse().unwrap());
        let scheme = match host.starts_with("127.0.0.1") {
            true => "http",
            false => "https",
        };
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            scheme.into(),
            host.into(),
            "/me".into(),
            Some(status),
            1,
            MessageRecord::from_headers_and_body(&headers, b"", 0),
            Some(MessageRecord::from_headers_and_body(
                &HeaderMap::new(),
                b"",
                0,
            )),
            vec![],
            None,
            None,
        );
        let id = record.id;
        self.state.session().await.store.insert(record).await;
        id
    }

    async fn run(&self, args: &[&str]) -> std::process::Output {
        tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
            .env("SNIPER_DATA_DIR", &self.dir)
            .args(["--output", "compact", "--api", &self.api])
            .args((!args.contains(&"--dry-run")).then_some("--yes"))
            .args(args)
            .output()
            .await
            .unwrap()
    }

    /// Runs sniper-cli. What it prints, errors included, has no value.
    async fn command(&self, args: &[&str]) -> Result<Value, String> {
        let output = self.run(args).await;
        let printed = String::from_utf8([output.stdout.clone(), output.stderr].concat()).unwrap();
        for value in [COOKIE, TOKEN, SECOND] {
            assert!(!printed.contains(value), "{args:?}: {printed}");
        }
        match output.status.success() {
            true => Ok(serde_json::from_slice(&output.stdout).unwrap()),
            false => Err(printed),
        }
    }

    async fn workspace(&self) -> Value {
        json!(self.state.session().await.workspace.snapshot().await)
    }

    async fn tab_text(&self, id: &str) -> String {
        let workspace = self.workspace().await;
        let tabs = workspace["replay"]["tabs"].as_array().unwrap();
        let tab = tabs.iter().find(|tab| tab["id"] == id).unwrap();
        tab["request_text"].as_str().unwrap().to_string()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn data(answer: &Value) -> &Value {
    answer.get("data").unwrap_or(answer)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sign_in_is_saved_listed_updated_and_removed_by_its_name() {
    let fixture = Fixture::start().await;
    fixture.capture("shop.example.com", COOKIE).await;
    let saved = ["sign-in", "save", "--request", "1", "--name", "user B"];
    fixture.command(&saved).await.unwrap();

    let list = fixture.command(&["sign-in", "list"]).await.unwrap();
    let text = data(&list).to_string();
    for part in [
        "user B",
        "https://shop.example.com",
        "cookie",
        "\"request\":1",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }

    let newer = fixture.capture("shop.example.com", SECOND).await;
    let update = ["sign-in", "update", "user B"];
    let updated = fixture.command(&update).await.unwrap();
    assert!(updated.to_string().contains("\"request\":2"), "{updated}");
    // The other way to name the request, and the other way to call it.
    let input = json!({ "request": newer, "name": "user C" }).to_string();
    let save = ["call", "sign_in.save", "--input", &input];
    let same = fixture.command(&save).await.unwrap_err();
    assert!(
        same.contains("This is the same sign-in as user B."),
        "{same}"
    );

    let remove = ["sign-in", "remove", "user B"];
    fixture.command(&remove).await.unwrap();
    let gone = fixture.command(&remove).await.unwrap_err();
    assert!(
        gone.contains("There is no sign-in with the name user B."),
        "{gone}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_is_signed_in_by_a_name_and_signed_out() {
    let fixture = Fixture::start().await;
    let captured = fixture.capture("shop.example.com", COOKIE).await;
    let save = ["sign-in", "save", "--request", "1", "--name", "user B"];
    fixture.command(&save).await.unwrap();
    std::fs::create_dir_all(&fixture.dir).unwrap();
    let file = fixture.dir.join("request.txt");
    let mine = "GET /orders/1 HTTP/1.1\nHost: shop.example.com\nCookie: session=mine-0123456789\nAccept: a/b\n\n";
    std::fs::write(&file, mine).unwrap();
    let file = file.to_str().unwrap();

    let open = |host: &'static str| {
        [
            "replay",
            "open",
            "--request-file",
            file,
            "--host",
            host,
            "--sign-in",
            "user B",
        ]
    };
    let opened = fixture.command(&open("shop.example.com")).await.unwrap();
    let id = data(&opened)["id"].as_str().unwrap();
    let printed = data(&opened)["request_text"].as_str().unwrap();
    assert!(printed.contains("cookie: session=<hidden>"), "{printed}");
    let text = fixture.tab_text(id).await;
    let theirs = format!(
        "GET /orders/1 HTTP/1.1\nHost: shop.example.com\ncookie: session={COOKIE}\n\
         authorization: Bearer {TOKEN}\nAccept: a/b\n"
    );
    assert!(text.starts_with(&theirs), "{text}");

    let update = ["replay", "update", "--tab-id", id, "--signed-out"];
    fixture.command(&update).await.unwrap();
    let text = fixture.tab_text(id).await;
    let nobody = "GET /orders/1 HTTP/1.1\nHost: shop.example.com\nAccept: a/b\n";
    assert!(text.starts_with(nobody), "{text}");

    // A host it was not saved for gets nothing, and no tab is opened.
    let refused = fixture
        .command(&open("other.example.com"))
        .await
        .unwrap_err();
    let why =
        "user B was not saved for https://other.example.com, only for https://shop.example.com.";
    assert!(refused.contains(why), "{refused}");
    let input = json!({ "tab_id": id, "sign_in": "user B", "host": "other.example.com" });
    let input = input.to_string();
    let call = ["call", "replay.update", "--input", &input];
    let refused = fixture.command(&call).await.unwrap_err();
    assert!(refused.contains(why), "{refused}");
    let tabs = fixture.workspace().await["replay"]["tabs"].clone();
    assert_eq!(tabs.as_array().unwrap().len(), 1);
    assert_eq!(fixture.tab_text(id).await, text);

    let id = captured.to_string();
    let replay = ["capture", "http", "replay", "--id", &id, "--signed-out"];
    let opened = fixture.command(&replay).await.unwrap();
    let text = data(&opened)["request_text"].as_str().unwrap();
    assert!(
        text.contains("accept: */*") && !text.contains("cookie"),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fuzzer_draft_is_signed_in_by_a_name_and_signed_out() {
    let fixture = Fixture::start().await;
    fixture.capture("shop.example.com", COOKIE).await;
    let save = ["sign-in", "save", "--request", "1", "--name", "user B"];
    fixture.command(&save).await.unwrap();
    std::fs::create_dir_all(&fixture.dir).unwrap();
    let file = fixture.dir.join("request.txt");
    std::fs::write(
        &file,
        "GET /orders/§1§ HTTP/1.1\nHost: shop.example.com\n\n",
    )
    .unwrap();
    let file = file.to_str().unwrap();
    let set = |how: &[&'static str]| -> Vec<&str> {
        let set = ["fuzzer", "set-template", "--request-file", file];
        [&set[..], how].concat()
    };

    let made = fixture
        .command(&set(&["--sign-in", "user B"]))
        .await
        .unwrap();
    let printed = data(&made)["request_text"].as_str().unwrap();
    assert!(printed.contains("cookie: session=<hidden>"), "{printed}");
    let draft = fixture.workspace().await["fuzzer"]["request_text"].clone();
    let draft = draft.as_str().unwrap();
    let theirs = format!("Host: shop.example.com\ncookie: session={COOKIE}\n");
    assert!(draft.contains(&theirs), "{draft}");
    assert!(draft.starts_with("GET /orders/§1§ "), "{draft}");
    // An attack takes the newer values of that name.
    let name = |workspace: Value| workspace["fuzzer"]["sign_in"].clone();
    assert_eq!(name(fixture.workspace().await), "user B");

    let elsewhere = set(&["--sign-in", "user B", "--port", "8443"]);
    let refused = fixture.command(&elsewhere).await.unwrap_err();
    assert!(
        refused.contains("user B was not saved for https://shop.example.com:8443"),
        "{refused}"
    );

    fixture.command(&set(&["--signed-out"])).await.unwrap();
    let draft = fixture.workspace().await["fuzzer"]["request_text"].clone();
    assert!(!draft.as_str().unwrap().contains("cookie"), "{draft}");
    assert_eq!(name(fixture.workspace().await), Value::Null);

    // A captured request has the name of the sign-in that it carries.
    let own = fixture
        .capture("shop.example.com", COOKIE)
        .await
        .to_string();
    let other = fixture
        .capture("shop.example.com", SECOND)
        .await
        .to_string();
    for (id, whose) in [(own, json!("user B")), (other, Value::Null)] {
        let set = ["fuzzer", "set-template", "--transaction-id", &id];
        // It prints a captured request as it was captured.
        assert!(fixture.run(&set).await.status.success());
        assert_eq!(name(fixture.workspace().await), whose);
    }
}

// The accounts are saved sign-ins, so the values stay in the server here too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_of_access_is_counted_started_and_read() {
    let fixture = Fixture::start().await;
    let shop = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = shop.local_addr().unwrap().to_string();
    // Lets in whoever is signed in, and asks for no name.
    let invoice = |headers: HeaderMap| async move {
        match headers.contains_key("cookie") {
            true => (axum::http::StatusCode::OK, "{\"invoice\":7001}"),
            false => (axum::http::StatusCode::UNAUTHORIZED, ""),
        }
    };
    let app = axum::Router::new().route("/me", axum::routing::get(invoice));
    let shop = tokio::spawn(async move { axum::serve(shop, app).await.unwrap() });
    for (cookie, name, number) in [(COOKIE, "user A", "1"), (SECOND, "user B", "2")] {
        fixture.capture(&host, cookie).await;
        let save = ["sign-in", "save", "--request", number, "--name", name];
        fixture.command(&save).await.unwrap();
    }
    let access = |args: &'static [&'static str]| {
        let args = [&["access"], args].concat();
        let fixture = &fixture;
        async move { fixture.command(&args).await }
    };

    let counts = access(&["check", "--host", "127.0.0.1", "--signed-out", "--dry-run"]);
    let counts = counts.await.unwrap();
    let counts = data(&counts);
    assert_eq!(counts["chosen"], 2, "{counts}");
    // The one of user B is no duplicate of that of user A.
    assert_eq!(counts["left_out"], json!({}), "{counts}");
    assert_eq!(
        (&counts["endpoints"], &counts["planned"]),
        (&json!(2), &json!(6))
    );
    assert_eq!(counts["accounts"], json!(["user A", "user B"]), "{counts}");
    let list = access(&["list"]).await.unwrap();
    assert_eq!(data(&list)["checks"], json!([]), "{list}");
    for args in [
        &["check", "--signed-out"][..],
        &[
            "check",
            "--request",
            "1",
            "--host",
            "127.0.0.1",
            "--signed-out",
        ],
        &["check", "--request", "1"],
        &["check", "--request", "1", "--as", "user C"],
    ] {
        assert!(access(args).await.is_err(), "{args:?}");
    }

    let check = ["check", "--request", "1", "--as", "user B", "--signed-out"];
    let check = fixture
        .command(&[&["access"], &check[..]].concat())
        .await
        .unwrap();
    let id = data(&check)["id"].as_str().unwrap().to_string();
    let show = ["access", "show", "--id", &id];
    let shown = loop {
        let shown = fixture.command(&show).await.unwrap();
        if data(&shown)["running"] == false {
            break data(&shown).clone();
        }
    };
    let row = &shown["rows"][0];
    assert_eq!(
        (&row["number"], &row["owner"]),
        (&json!(1), &json!("user A"))
    );
    assert_eq!(row["accounts"]["user B"]["verdict"], "same", "{shown}");
    assert_eq!(row["signed_out"]["verdict"], "refused", "{shown}");
    assert_eq!(
        (&row["stands_out"], &shown["sent"]),
        (&json!(true), &json!(4))
    );
    let list = access(&["list"]).await.unwrap();
    assert_eq!(data(&list)["checks"][0]["id"], json!(id), "{list}");
    let ended = fixture.command(&["access", "stop", "--id", &id]).await;
    assert!(ended
        .unwrap_err()
        .contains("No check with that id is running."));
    shop.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_write_of_a_tab_is_checked_by_what_its_owner_is_given() {
    let fixture = Fixture::start().await;
    let shop = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = shop.local_addr().unwrap().to_string();
    let port = host.rsplit_once(':').unwrap().1.to_string();
    // Changes it for whoever is signed in, and says that there is nothing.
    let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (read, write) = (Arc::clone(&writes), Arc::clone(&writes));
    let me = axum::routing::get(move || {
        let times = read.load(std::sync::atomic::Ordering::SeqCst);
        async move { format!("{{\"name\":\"ada {times}\"}}") }
    })
    .patch(move |headers: HeaderMap| {
        let signed_in = headers.contains_key("cookie");
        write.fetch_add(usize::from(signed_in), std::sync::atomic::Ordering::SeqCst);
        async move {
            match signed_in {
                true => axum::http::StatusCode::NOT_FOUND,
                false => axum::http::StatusCode::UNAUTHORIZED,
            }
        }
    });
    let app = axum::Router::new().route("/me", me);
    let shop = tokio::spawn(async move { axum::serve(shop, app).await.unwrap() });
    for (cookie, name, number) in [(COOKIE, "user A", "1"), (SECOND, "user B", "2")] {
        fixture.capture(&host, cookie).await;
        let save = ["sign-in", "save", "--request", number, "--name", name];
        fixture.command(&save).await.unwrap();
    }
    let file = fixture.dir.join("request.txt");
    let request = format!("PATCH /me HTTP/1.1\nHost: {host}\n\n{{\"name\":\"eve\"}}");
    std::fs::write(&file, request).unwrap();
    let opened = fixture
        .command(&[
            "replay",
            "open",
            "--request-file",
            file.to_str().unwrap(),
            "--scheme",
            "http",
            "--host",
            "127.0.0.1",
            "--port",
            &port,
            "--sign-in",
            "user A",
        ])
        .await
        .unwrap();
    let tab = data(&opened)["id"].as_str().unwrap().to_string();
    let change = |how: &[&'static str]| {
        let args = [&["access", "change", "--tab-id", &*tab], how].concat();
        let args: Vec<_> = args.into_iter().map(String::from).collect();
        let fixture = &fixture;
        async move {
            let args: Vec<_> = args.iter().map(String::as_str).collect();
            fixture.command(&args).await
        }
    };

    let lists = change(&["--as", "user B", "--dry-run"]).await.unwrap();
    let lists = data(&lists);
    assert_eq!(lists["looks"][0]["number"], 1, "{lists}");
    assert_eq!(lists["looks"].as_array().unwrap().len(), 1, "{lists}");
    assert_eq!(lists["carries"], "user A", "{lists}");
    let both = change(&["--as", "user B", "--signed-out"]).await;
    assert!(both.unwrap_err().contains("cannot be used with"));
    let nobody = change(&["--as", "user C"]).await.unwrap_err();
    assert!(nobody.contains("user C"), "{nobody}");
    let sent = || writes.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(sent(), 0);

    let refused = change(&["--signed-out"]).await.unwrap();
    assert_eq!(data(&refused)["verdict"], "refused", "{refused}");
    let changed = change(&["--as", "user B", "--look", "1"]).await.unwrap();
    let changed = data(&changed);
    assert_eq!((&changed["verdict"], sent()), (&json!("changed"), 1));
    assert_eq!(
        changed["changes"],
        json!([{ "at": "name", "old": "\"ada 0\"", "new": "\"ada 1\"" }])
    );
    assert_eq!(changed["sent"][2]["status"], 404, "{changed}");

    // Fields that go with it: the page has no role, and the name is another one.
    for (wrong, why) in [
        (&["--also", "role"][..], "give NAME=VALUE"),
        (&["--also", "a=1", "--also", "a=2"], "--also has a twice"),
        (&["--also", "name=eve"], "name is in the request already"),
    ] {
        let told = change(wrong).await.unwrap_err();
        assert!(told.contains(why), "{told}");
    }
    assert_eq!(sent(), 1);
    let how = ["--look", "1", "--also", "role=admin", "--also", "role_id=1"];
    let adds = change(&how).await.unwrap();
    let why = "The look does not show role";
    assert_eq!((&data(&adds)["why"], sent()), (&json!(why), 2), "{adds}");
    let input = json!({ "tab_id": tab, "look": 1, "also": { "role": "7" } }).to_string();
    let adds = fixture
        .command(&["call", "access.change", "--input", &input])
        .await;
    let adds = adds.unwrap();
    assert_eq!((&data(&adds)["why"], sent()), (&json!(why), 3), "{adds}");

    // One thing that it goes without.
    let both = change(&["--leave-out", "name", "--also", "a=1"]).await;
    assert!(both.unwrap_err().contains("cannot be used with"));
    let nothing = change(&["--leave-out", "price"]).await.unwrap_err();
    assert!(
        nothing.contains("no price that can be left out"),
        "{nothing}"
    );
    let lists = change(&["--dry-run", "--leave-out", "name"]).await.unwrap();
    let lists = data(&lists);
    assert_eq!(
        lists["can_leave_out"][0],
        json!({ "name": "name", "in": "body" })
    );
    let goes = "Without name it can change more than the one thing.";
    assert_eq!((&lists["goes"], sent()), (&json!(goes), 3));
    let input = json!({ "tab_id": tab, "look": 1, "leave_out": "name" }).to_string();
    let call = ["call", "access.change", "--input", &input];
    let left = fixture.command(&call).await.unwrap();
    let left = data(&left);
    assert_eq!((&left["verdict"], sent()), (&json!("changed"), 4), "{left}");
    assert_eq!(left["went"], "It went without name.");
    shop.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_write_of_a_tab_goes_out_as_another_site() {
    let fixture = Fixture::start().await;
    let shop = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = shop.local_addr().unwrap().to_string();
    let port = host.rsplit_once(':').unwrap().1.to_string();
    // Takes it from any site, as often as it comes.
    let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (read, write) = (Arc::clone(&writes), Arc::clone(&writes));
    let me = axum::routing::get(move || {
        let name = match read.load(std::sync::atomic::Ordering::SeqCst) {
            0 => "ada",
            _ => "eve",
        };
        async move { format!("{{\"name\":\"{name}\"}}") }
    })
    .post(move |headers: HeaderMap| {
        let is_right = headers["content-type"] == "text/plain"
            && headers.contains_key("cookie")
            && !headers.contains_key("authorization");
        write.fetch_add(usize::from(is_right), std::sync::atomic::Ordering::SeqCst);
        async {}
    });
    let app = axum::Router::new().route("/me", me);
    let shop = tokio::spawn(async move { axum::serve(shop, app).await.unwrap() });
    fixture.capture(&host, COOKIE).await;
    let save = ["sign-in", "save", "--request", "1", "--name", "user A"];
    fixture.command(&save).await.unwrap();
    let file = fixture.dir.join("request.txt");
    let request = format!(
        "POST /me HTTP/1.1\nHost: {host}\nContent-Type: application/json\n\n{{\"name\":\"eve\"}}"
    );
    std::fs::write(&file, request).unwrap();
    let open = [
        "replay",
        "open",
        "--request-file",
        file.to_str().unwrap(),
        "--scheme",
        "http",
        "--host",
        "127.0.0.1",
        "--port",
        &port,
        "--sign-in",
        "user A",
    ];
    let opened = fixture.command(&open).await.unwrap();
    let tab = data(&opened)["id"].as_str().unwrap().to_string();
    let as_site = ["access", "change", "--tab-id", &tab, "--as-another-site"];
    let sent = || writes.load(std::sync::atomic::Ordering::SeqCst);

    for with in [
        &["--as", "user A"][..],
        &["--signed-out"],
        &["--also", "a=1"],
    ] {
        let both = fixture.command(&[&as_site[..], with].concat()).await;
        assert!(both.unwrap_err().contains("cannot be used with"));
    }
    let lists = [&as_site[..], &["--dry-run"]].concat();
    let lists = fixture.command(&lists).await.unwrap();
    assert_eq!(data(&lists)["looks"][0]["number"], 1, "{lists}");
    let goes = "It goes without authorization, and as text/plain: a server that reads only JSON sees an empty body.";
    assert_eq!(data(&lists)["goes"], goes, "{lists}");
    assert_eq!(sent(), 0);

    let input = json!({ "tab_id": tab, "as_another_site": true }).to_string();
    let call = ["call", "access.change", "--input", &input];
    let told = fixture.command(&call).await.unwrap();
    let told = data(&told);
    assert_eq!((&told["verdict"], sent()), (&json!("sent"), 1));
    assert_eq!(told["why"], "The write answers 200.", "{told}");
    let change = json!([{ "at": "name", "old": "\"ada\"", "new": "\"eve\"" }]);
    assert_eq!(told["changes"], change);
    let went = "It went without authorization, and as text/plain. HTTP has no Set-Cookie of session, so whether a browser sends it from another site is not known.";
    assert_eq!(told["went"], went);
    let listed = fixture.command(&["findings", "count"]).await.unwrap();
    assert_eq!(data(&listed)["count"], 0, "{listed}");

    // One of the person, as those that older versions wrote, is never sent again.
    let row = &told["sent"][2];
    assert_eq!(row["does"], "write");
    let finding = json!({ "session_id": told["session_id"], "record_id": row["request"], "title": "Any site can make this change", "severity": "low", "detail": "" });
    let to = format!("{}/api/findings", fixture.api);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let added = client.post(to).json(&finding).send().await.unwrap();
    assert!(added.status().is_success());
    let listed = fixture.command(&["findings", "list"]).await.unwrap();
    let id = data(&listed)[0]["id"].as_str().unwrap();
    let retest = fixture.command(&["findings", "retest", "--id", id]).await;
    let retest = retest.unwrap_err();
    assert!(retest.contains("no control request"), "{retest}");
    assert_eq!(sent(), 1);
    shop.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ways_around_a_refusal_are_counted_and_tried() {
    let fixture = Fixture::start().await;
    let shop = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = shop.local_addr().unwrap().to_string();
    // A front that knows /me by its letters, and an app that takes // for /.
    let app = axum::Router::new().fallback(|uri: axum::http::Uri| async move {
        match uri.path() {
            "/me" => (axum::http::StatusCode::FORBIDDEN, "No entry here."),
            "//me" => (axum::http::StatusCode::OK, "{\"name\":\"ada\"}"),
            _ => (axum::http::StatusCode::NOT_FOUND, ""),
        }
    });
    let shop = tokio::spawn(async move { axum::serve(shop, app).await.unwrap() });
    fixture.capture(&host, COOKIE).await;
    let read = fixture
        .command(&["access", "around", "--request", "1", "--dry-run"])
        .await;
    assert!(read.unwrap_err().contains("401 or 403"));

    let id = fixture.capture_as(&host, COOKIE, 403).await.to_string();
    let counts = ["access", "around", "--request", "2", "--dry-run"];
    let counts = fixture.command(&counts).await.unwrap();
    let counts = data(&counts);
    // The path has one part, so it has no other last slash and last letter.
    assert_eq!(
        (&counts["ways"], &counts["planned"]),
        (&json!(17), &json!(38)),
        "{counts}"
    );
    let tried = fixture
        .command(&["access", "around", "--request", &id])
        .await
        .unwrap();
    let tried = data(&tried);
    assert_eq!(tried["says"], "1 of 17 ways got through.", "{tried}");
    assert_eq!(tried["answers"][0]["way"], "//me", "{tried}");
    assert_eq!(tried["answers"][0]["came"], "got_through", "{tried}");
    assert_eq!(tried["sent"], 1 + 8 + 17 + 1, "{tried}");
    shop.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_goes_out_as_another_site() {
    let fixture = Fixture::start().await;
    let shop = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = shop.local_addr().unwrap().to_string();
    // Allows whoever asks.
    let app = axum::Router::new().fallback(|headers: axum::http::HeaderMap| async move {
        let origin = headers.get("origin").cloned();
        let mut allows = axum::http::HeaderMap::new();
        if let Some(origin) = origin {
            allows.insert("access-control-allow-origin", origin);
            let yes = axum::http::HeaderValue::from_static("true");
            allows.insert("access-control-allow-credentials", yes);
        }
        match headers.contains_key("cookie") {
            true => (axum::http::StatusCode::OK, allows, "{\"name\":\"ada\"}"),
            false => (axum::http::StatusCode::UNAUTHORIZED, allows, ""),
        }
    });
    let shop = tokio::spawn(async move { axum::serve(shop, app).await.unwrap() });
    let id = fixture.capture(&host, COOKIE).await.to_string();
    let counts = ["access", "other-site", "--request", "1", "--dry-run"];
    let counts = fixture.command(&counts).await.unwrap();
    assert_eq!(data(&counts)["planned"], 7, "{counts}");
    let tried = ["access", "other-site", "--request", &id];
    let tried = fixture.command(&tried).await.unwrap();
    let tried = data(&tried);
    assert_eq!(
        (&tried["came"], &tried["severity"], &tried["sent"]),
        (&json!("found"), &json!("medium"), &json!(4)),
        "{tried}"
    );
    assert!(tried["finding"].is_string(), "{tried}");

    // For a form a browser asks nothing, but the server is asked, and the person can
    // leave it at that. HTTP has it refused signed out.
    let store = &fixture.state.session().await.store;
    let mut form = store.get(id.parse().unwrap()).await.unwrap();
    (form.id, form.method) = (Uuid::new_v4(), "POST".to_string());
    let answer = form.response.as_mut().unwrap();
    answer.body_preview = "{\"name\":\"ada\"}".to_string();
    let headers = &mut form.request.headers;
    headers.retain(|it| it.name != "authorization");
    let mut nobody = form.clone();
    (nobody.id, nobody.status) = (Uuid::new_v4(), Some(401));
    nobody.request.headers.retain(|it| it.name != "cookie");
    store.insert(nobody).await;
    let id = form.id.to_string();
    store.insert(form).await;
    for (more, planned, came, sent) in
        [(&["--ask-only"][..], 3, "unclear", 1), (&[], 4, "found", 2)]
    {
        let args = [&["access", "other-site", "--request", &id], more].concat();
        let counts = fixture.command(&[&args[..], &["--dry-run"]].concat()).await;
        let counts = counts.unwrap();
        let counts = (&data(&counts)["asks"], &data(&counts)["planned"]);
        assert_eq!(counts, (&json!(3), &json!(planned)));
        let tried = fixture.command(&args).await.unwrap();
        let tried = (&data(&tried)["came"], &data(&tried)["sent"]);
        assert_eq!(tried, (&json!(came), &json!(sent)));
    }
    shop.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_token_of_a_request_is_checked() {
    let fixture = Fixture::start().await;
    let shop = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = shop.local_addr().unwrap().to_string();
    // {"alg":"HS256"} and {"sub":"1042"}. It takes this one, and any without a
    // signature.
    const JWT: &str = concat!("eyJhbGciOiJIUzI1NiJ9", ".eyJzdWIiOiIxMDQyIn0.", "c2lnbmVk");
    let app = axum::Router::new().fallback(|headers: axum::http::HeaderMap| async move {
        let cookie = headers.get("cookie").map(|it| it.to_str().unwrap());
        match cookie.is_some_and(|it| it.strip_prefix("session=") == Some(JWT) || it.ends_with('.'))
        {
            true => (axum::http::StatusCode::OK, "{\"name\":\"ada\"}"),
            false => (axum::http::StatusCode::UNAUTHORIZED, ""),
        }
    });
    let shop = tokio::spawn(async move { axum::serve(shop, app).await.unwrap() });
    let id = fixture.capture(&host, JWT).await.to_string();
    let counts = ["access", "token", "--request", "1", "--dry-run"];
    let counts = fixture.command(&counts).await.unwrap();
    assert_eq!(data(&counts)["planned"], 14, "{counts}");
    let tried = fixture
        .command(&["access", "token", "--request", &id])
        .await;
    let tried = tried.unwrap();
    let says = "Accepted without a signature: an empty one gives the same as the signed token, a broken one gives 401.";
    assert_eq!(data(&tried)["says"], says, "{tried}");
    assert!(data(&tried)["finding"].is_string(), "{tried}");
    shop.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_inputs_of_a_request_are_counted_and_checked() {
    let fixture = Fixture::start().await;
    let shop = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = shop.local_addr().unwrap().to_string();
    // Puts the word between two quotes of a query.
    let app = axum::Router::new().fallback(|uri: axum::http::Uri| async move {
        match uri.query().unwrap_or_default().matches("%27").count() % 2 {
            0 => (axum::http::StatusCode::OK, "Shoes"),
            _ => (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "Error"),
        }
    });
    let shop = tokio::spawn(async move { axum::serve(shop, app).await.unwrap() });
    for method in ["GET", "POST"] {
        let id = fixture.capture(&host, COOKIE).await;
        let session = fixture.state.session().await;
        let mut record = session.store.get(id).await.unwrap();
        (record.id, record.method) = (Uuid::new_v4(), method.to_string());
        record.path = "/search?q=shoe".to_string();
        session.store.insert(record).await;
    }
    let check = ["findings", "check-inputs", "--request"];
    let command = |more: &[&'static str]| {
        let args = [&check[..], more].concat();
        async { fixture.command(&{ args }).await }
    };
    let counts = command(&["2", "--dry-run"]).await.unwrap();
    let counts = data(&counts);
    assert_eq!(counts["values"], json!(["q"]), "{counts}");
    assert_eq!(
        (&counts["usual"], &counts["planned"]),
        (&json!(10), &json!(24))
    );

    let checked = command(&["2"]).await.unwrap();
    let checked = data(&checked);
    assert_eq!(checked["says"], "1 of 1 value reacted.", "{checked}");
    let reacted = &checked["values"][0];
    let says = "q reacts to a quote: ' gives 500, '' gives 200";
    assert_eq!(reacted["says"], says, "{checked}");
    let finding = [
        "findings",
        "get",
        "--id",
        reacted["finding"].as_str().unwrap(),
    ];
    let finding = fixture.command(&finding).await.unwrap();
    assert_eq!(data(&finding)["title"], "q reacts to a quote", "{finding}");

    let refused = command(&["4"]).await.unwrap_err();
    assert!(
        refused.contains("Add --can-change to send it."),
        "{refused}"
    );
    let checked = command(&["4", "--can-change"]).await.unwrap();
    assert_eq!(data(&checked)["values"][0]["says"], says, "{checked}");
    shop.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_through_a_cache_is_signed_out_and_counted() {
    let fixture = Fixture::start().await;
    let shop = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = shop.local_addr().unwrap().to_string();
    // Reads a path up to its `;`, and keeps what ends as a style sheet.
    let kept = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri, headers: HeaderMap| {
        let path = uri.path().to_string();
        let (plain, mut kept) = (path.split(';').next() == Some("/me"), kept.lock().unwrap());
        let given = kept.contains(&path) || plain && headers.contains_key("cookie");
        if given && path.ends_with(".css") {
            kept.insert(path.clone());
        }
        let answer = match (given, plain) {
            (true, _) => (axum::http::StatusCode::OK, "{\"name\":\"ada\"}"),
            (_, true) => (axum::http::StatusCode::UNAUTHORIZED, ""),
            _ => (axum::http::StatusCode::NOT_FOUND, ""),
        };
        async move { answer }
    });
    let shop = tokio::spawn(async move { axum::serve(shop, app).await.unwrap() });
    let id = fixture.capture(&host, COOKIE).await;
    let check = ["access", "check", "--request", "1", "--through-cache"];
    let why = fixture.command(&check).await.unwrap_err();
    assert!(why.contains("HTTP shows no cache before these"), "{why}");

    let store = Arc::clone(&fixture.state.session().await.store);
    let mut record = store.get(id).await.unwrap();
    record.id = Uuid::new_v4();
    let headers = HeaderMap::from_iter([(axum::http::header::AGE, "12".parse().unwrap())]);
    record.response = Some(MessageRecord::from_headers_and_body(&headers, b"", 0));
    store.insert(record).await;
    let dry_run = [&check[..], &["--dry-run"]].concat();
    let counts = fixture.command(&dry_run).await.unwrap();
    let counts = data(&counts);
    assert_eq!(
        (&counts["planned"], &counts["cache_requests"]),
        (&json!(3 + 15), &json!(15)),
        "{counts}"
    );
    let check = fixture.command(&check).await.unwrap();
    let show = data(&check)["id"].as_str().unwrap().to_string();
    let show = ["access", "show", "--id", &show];
    let shown = loop {
        let shown = fixture.command(&show).await.unwrap();
        if data(&shown)["running"] == false {
            break data(&shown).clone();
        }
    };
    let row = &shown["rows"][0];
    assert_eq!(row["signed_out"]["verdict"], "refused", "{shown}");
    assert_eq!(row["cache"]["verdict"], "same", "{shown}");
    let why = row["cache"]["why"].as_str().unwrap();
    assert!(why.starts_with("Anybody can read it at /me;k"), "{why}");
    assert_eq!(row["stands_out"], true, "{shown}");
    shop.abort();
}
