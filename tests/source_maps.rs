//! The original source in a captured source map: over the API, which the page
//! uses, and from `sniper-cli`.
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
        let dir = std::env::temp_dir().join(format!("sniper-source-maps-{}", Uuid::new_v4()));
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

    async fn capture(&self, path: &str, body: &str) -> Uuid {
        let empty = MessageRecord::from_headers_and_body(&HeaderMap::new(), b"", 0);
        let answer =
            MessageRecord::from_headers_and_body(&HeaderMap::new(), body.as_bytes(), 1 << 20);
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
        // As a row that was read back from the disk, without its body.
        session.persist().await.unwrap();
        id
    }

    async fn get(&self, id: Uuid, file: Option<&str>) -> (u16, String) {
        let session = self.state.session().await.id();
        let url = format!("{}/api/transactions/{id}/source-map", self.api);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut query = vec![("session_id", session.to_string())];
        query.extend(file.map(|file| ("file", file.to_string())));
        let answer = client.get(url).query(&query).send().await.unwrap();
        (answer.status().as_u16(), answer.text().await.unwrap())
    }

    async fn command(&self, args: &[&str]) -> (i32, Value) {
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
            .env("SNIPER_DATA_DIR", &self.dir)
            .args(["--output", "compact", "--api", &self.api])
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
async fn the_files_of_a_map_are_listed_and_one_is_read() {
    let fixture = Fixture::start().await;
    let map = r#"{"version":3,"file":"index.js","mappings":"AAAA","sources":["webpack://shop/webpack/bootstrap","webpack://shop/./src/pay & go.ts?4c1f"],"sourcesContent":["b()","// TODO: check the price"],"names":[],"sourceRoot":""}"#;
    let id = fixture.capture("/index.js.map", map).await;
    let source = "webpack://shop/./src/pay & go.ts?4c1f";
    let own = json!({ "name": "src/pay & go.ts", "source": source, "size": 24 });
    let bootstrap = "webpack://shop/webpack/bootstrap";
    let library =
        json!({ "name": "webpack/bootstrap", "source": bootstrap, "size": 3, "library": true });
    let list = json!({ "files": [own, library] });
    let mut file = json!({ "files": [own] });
    file["files"][0]["text"] = "// TODO: check the price".into();

    let read = |text: String| serde_json::from_str::<Value>(&text).unwrap();
    let (status, listed) = fixture.get(id, None).await;
    assert_eq!((status, read(listed)), (200, list.clone()));
    let (status, one) = fixture.get(id, Some("src/pay & go.ts")).await;
    assert_eq!((status, read(one)), (200, file.clone()));
    let (status, why) = fixture.get(id, Some("pay")).await;
    assert_eq!((status, &*why), (404, "The source map has no file pay."));

    let id = id.to_string();
    let get = ["capture", "http", "get", "--id", &id];
    let all = [&get[..], &["--sources"]].concat();
    assert_eq!(fixture.command(&all).await, (0, list));
    let one = [&get[..], &["--source", "src/pay & go.ts"]].concat();
    assert_eq!(fixture.command(&one).await, (0, file.clone()));
    let input = json!({ "id": id, "source": "src/pay & go.ts" }).to_string();
    let call = ["call", "capture.http.get", "--input", &input];
    assert_eq!(fixture.command(&call).await.1["data"], file);
    let (exit, answer) = fixture
        .command(&[&get[..], &["--source", "pay"]].concat())
        .await;
    assert_ne!(exit, 0);
    let why = answer["error"]["message"].as_str().unwrap();
    assert_eq!(why, "The source map has no file pay.");

    let page = fixture.capture("/", "<p>Hello</p>").await;
    let (status, why) = fixture.get(page, None).await;
    assert_eq!((status, &*why), (404, "This response has no source map."));
    // A tab of Replay outlives its row, and an id tells nobody which.
    let (status, why) = fixture.get(Uuid::new_v4(), None).await;
    assert_eq!(
        (status, &*why),
        (404, "This response is no longer in HTTP.")
    );
}
