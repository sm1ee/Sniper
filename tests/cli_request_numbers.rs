//! `sniper-cli` takes a request of HTTP by the number that the window shows.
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

struct Fixture {
    dir: PathBuf,
    api: String,
    state: Arc<AppState>,
    server: JoinHandle<()>,
}

impl Fixture {
    async fn start() -> Self {
        let dir = std::env::temp_dir().join(format!("sniper-numbers-{}", Uuid::new_v4()));
        let config = AppConfig {
            data_dir: dir.clone(),
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 1 << 20,
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let router = sniper::api::router(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            dir,
            api,
            state,
            server,
        }
    }

    /// The ID and the number of a captured request.
    async fn capture(&self, path: &str, body: &str) -> (String, String) {
        let empty = MessageRecord::from_headers_and_body(&HeaderMap::new(), b"", 0);
        let answer = MessageRecord::from_headers_and_body(&HeaderMap::new(), body.as_bytes(), 1024);
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            "shop.example.com".into(),
            path.into(),
            Some(200),
            1,
            empty,
            Some(answer),
            vec![],
            None,
            None,
        );
        let id = record.id;
        let session = self.state.session().await;
        session.store.insert(record).await;
        let number = session.store.get(id).await.unwrap().sequence;
        (id.to_string(), number.to_string())
    }

    async fn command(&self, args: &[&str]) -> (i32, Value) {
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
            .env("SNIPER_DATA_DIR", &self.dir)
            .args(["--output", "compact", "--yes", "--api", &self.api])
            .args(args)
            .output()
            .await
            .unwrap();
        let answer = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| panic!("{args:?}: {output:?}"));
        (output.status.code().unwrap(), answer)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_is_named_by_its_number() {
    let fixture = Fixture::start().await;
    let (first_id, first) = fixture.capture("/orders/1", "one").await;
    let (id, number) = fixture.capture("/orders/2", "two").await;
    let id = id.as_str();

    let get = ["capture", "http", "get", "--id"];
    let by_number = fixture.command(&[&get[..], &[&number]].concat()).await;
    assert_eq!((by_number.0, &by_number.1["id"]), (0, &json!(id)));
    assert_eq!(
        by_number,
        fixture.command(&[&get[..], &[id]].concat()).await
    );
    // As a number of JSON too, as the ones that took it already do.
    for given in [
        json!(id),
        json!(number),
        json!(number.parse::<u64>().unwrap()),
    ] {
        let input = json!({ "id": given }).to_string();
        let (exit, read) = fixture
            .command(&["call", "capture.http.get", "--input", &input])
            .await;
        assert_eq!((exit, &read["data"]["id"]), (0, &json!(id)), "{read}");
    }

    let compared = fixture
        .command(&["capture", "http", "compare", &first, &number])
        .await;
    assert_eq!(compared.0, 0, "{compared:?}");
    assert_eq!(
        compared,
        fixture
            .command(&["capture", "http", "compare", &first_id, id])
            .await
    );

    for open in [
        &["replay", "open", "--transaction-id", &number][..],
        &["capture", "http", "replay", "--id", &number],
    ] {
        let (exit, tab) = fixture.command(open).await;
        assert_eq!(
            (exit, &tab["source_transaction_id"]),
            (0, &json!(id)),
            "{tab}"
        );
        assert!(tab["request_text"]
            .as_str()
            .unwrap()
            .starts_with("GET /orders/2 "));
    }
    for (seed, of) in [
        (
            &["fuzzer", "set-template", "--transaction-id", &number][..],
            id,
        ),
        (&["capture", "http", "fuzzer", "--id", &first], &first_id),
    ] {
        let (exit, draft) = fixture.command(seed).await;
        assert_eq!(
            (exit, &draft["source_transaction_id"]),
            (0, &json!(of)),
            "{draft}"
        );
    }
    let note = [
        "capture", "http", "annotate", "--id", &number, "--note", "Look",
    ];
    let (exit, row) = fixture.command(&note).await;
    assert_eq!(
        (exit, &row["id"], &row["note_preview"]),
        (0, &json!(id), &json!("Look")),
        "{row}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wrong_name_says_what_an_id_is() {
    let fixture = Fixture::start().await;
    fixture.capture("/", "one").await;
    let why = |answer: &Value| answer["error"]["message"].as_str().unwrap().to_string();

    let (exit, answer) = fixture
        .command(&["capture", "http", "get", "--id", "9999"])
        .await;
    assert_ne!(exit, 0);
    assert_eq!(why(&answer), "HTTP has no request #9999");
    for id in ["the-login", "-1"] {
        let id = format!("--id={id}");
        let (exit, answer) = fixture.command(&["capture", "http", "get", &id]).await;
        assert_eq!(exit, 2);
        assert!(
            why(&answer).contains("a request is named by its ID or its number in HTTP"),
            "{answer}"
        );
    }
    let input = json!({ "id": "the-login" }).to_string();
    let (exit, answer) = fixture
        .command(&["call", "capture.http.get", "--input", &input])
        .await;
    assert_eq!(
        (exit, &answer["error"]["code"]),
        (2, &json!("INVALID_INPUT"))
    );

    // A finding has no number, and a deletion takes no request by one.
    let session = fixture.state.session().await.id().to_string();
    for args in [
        &["findings", "get", "--id", "2291"][..],
        &[
            "capture",
            "http",
            "select",
            "--session-id",
            &session,
            "--id",
            "2291",
        ],
    ] {
        let (exit, answer) = fixture.command(args).await;
        assert_eq!(exit, 2);
        assert!(
            why(&answer).contains("an ID is a UUID, such as "),
            "{answer}"
        );
        assert!(!why(&answer).contains("simple format"), "{answer}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_script_is_put_in_from_a_file_and_tried_on_a_request() {
    let fixture = Fixture::start().await;
    let (_, number) = fixture.capture("/orders/1", "one").await;
    let file = fixture.dir.join("sign.js");
    let file = file.to_str().unwrap();
    let put = async |code: &str, flags: &[&str]| {
        std::fs::write(file, code).unwrap();
        let add = ["capture", "auto-replace", "add-script", file];
        fixture.command(&[&add[..], flags].concat()).await
    };
    let test = async |flags: &[&str]| {
        let test = ["capture", "auto-replace", "test", "--id", &number];
        fixture.command(&[&test[..], flags].concat()).await
    };
    let plain = json!([{
        "id": Uuid::new_v4(), "enabled": true, "description": "Beta", "scope": "response",
        "target": "body", "search": "one", "replace": "two", "regex": false, "case_sensitive": true,
    }]);
    std::fs::write(file, plain.to_string()).unwrap();
    let set = ["capture", "auto-replace", "set", "--file", file];
    assert_eq!(fixture.command(&set).await.0, 0);

    // Before it is saved, and the error has its line.
    std::fs::write(
        file,
        "\nfunction onRequest(r) { r.headers.A = '1'; console.log('hi'); }",
    )
    .unwrap();
    let (exit, tried) = test(&["--script", file]).await;
    assert_eq!((exit, &tried["output"]), (0, &json!(["hi"])), "{tried}");
    let added = &tried["request"]["after"]["headers"][0];
    assert_eq!(added, &json!({ "name": "A", "value": "1" }));
    std::fs::write(file, "function onRequest(r) {\n  nothing();\n}").unwrap();
    let (_, tried) = test(&["--script", file]).await;
    assert!(
        (tried["error"].as_str().unwrap()).starts_with("line 2:"),
        "{tried}"
    );
    let (exit, refused) = put("function onRequest(r) {\n  let let;\n}", &[]).await;
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(
        exit != 0 && why.contains("Replace rule sign: line 2:"),
        "{why}"
    );

    let (exit, row) = put(
        "\nfunction onRequest(r) { r.path = '/a'; }",
        &["--host", "shop.example.com"],
    )
    .await;
    assert_eq!(exit, 0, "{row}");
    let id = row["id"].clone();
    let expected = json!({
        "id": id, "name": "sign", "kind": "script", "on": true, "host": "shop.example.com",
        "path": "", "used_in": ["proxy", "replay", "fuzzer"], "new": true,
        "first_line": "function onRequest(r) { r.path = '/a'; }",
    });
    assert_eq!(row, expected);
    // The same name is the same rule, and what is not named stays.
    let flags = ["--name", "sign", "--used-in", "proxy,checks", "--off"];
    let (_, row) = put("function onRequest(r) { r.path = '/b'; }", &flags).await;
    let host = json!("shop.example.com");
    assert_eq!(
        (&row["id"], &row["new"], &row["on"], &row["host"]),
        (&id, &json!(false), &json!(false), &host)
    );
    assert_eq!(row["used_in"], json!(["proxy", "checks"]));
    let list = ["capture", "auto-replace", "list"];
    let (_, rules) = fixture.command(&list).await;
    assert_eq!(rules.as_array().unwrap().len(), 2, "{rules}");
    assert_eq!(rules[0]["search"], "one");
    assert_eq!(
        rules[1]["replace"],
        "function onRequest(r) { r.path = '/b'; }"
    );
    let (_, rows) = fixture.command(&[&list[..], &["--summary"]].concat()).await;
    let brief = |row: &Value| [row["kind"].clone(), row["name"].clone(), row["on"].clone()];
    assert_eq!(
        brief(&rows[0]),
        [json!("replace"), json!("Beta"), json!(true)]
    );
    assert_eq!(
        brief(&rows[1]),
        [json!("script"), json!("sign"), json!(false)]
    );
    assert!(rows[1].get("replace").is_none(), "{rows}");

    // A saved one, by its name or its ID, also while it is off.
    for named in ["sign", id.as_str().unwrap()] {
        let (_, tried) = test(&["--rule", named]).await;
        assert_eq!(tried["request"]["after"]["path"], "/b", "{tried}");
    }
    let (_, tried) = test(&["--rule", "sign", "--place", "replay"]).await;
    assert!(
        tried["error"].as_str().unwrap().contains("not for this"),
        "{tried}"
    );
    for (flags, why) in [
        (&["--rule", "Nobody"][..], "no Replace rule is called"),
        (&["--script", "/nowhere.js"], "/nowhere.js"),
    ] {
        let (exit, refused) = test(flags).await;
        let told = refused["error"]["message"].as_str().unwrap();
        assert!(exit != 0 && told.contains(why), "{told}");
    }
    // It would take the place of a rule that finds and replaces.
    let (exit, refused) = put("function onRequest(r) {}", &["--name", "Beta"]).await;
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(exit != 0 && why.contains("`Beta` is no script"), "{why}");
    let (_, now) = fixture.command(&list).await;
    assert_eq!(now, rules);
}
