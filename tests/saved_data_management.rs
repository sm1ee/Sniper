//! End-to-end CLI checks use only generated records in a unique temporary data directory.
use std::{path::Path, sync::Arc};

use http::HeaderMap;
use serde_json::{json, Value};
use sniper::{
    config::AppConfig,
    model::{MessageRecord, TransactionRecord},
    state::AppState,
    unread::{UnreadReason, UnreadTls},
};
use uuid::Uuid;

async fn call(
    api: &str,
    dir: &Path,
    operation: &str,
    input: Value,
    flags: &[&str],
) -> (bool, Value) {
    let result = tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
        .env("SNIPER_DATA_DIR", dir)
        .args([
            "--api",
            api,
            "--output",
            "compact",
            "call",
            operation,
            "--input",
            &input.to_string(),
        ])
        .args(flags)
        .output()
        .await
        .unwrap();
    let value = serde_json::from_slice(&result.stdout).unwrap_or_else(|_| {
        panic!(
            "invalid JSON: {} / {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        )
    });
    (result.status.success(), value)
}

fn record(path: &str) -> TransactionRecord {
    TransactionRecord::http(
        chrono::Utc::now(),
        "GET".into(),
        "https".into(),
        "example.com".into(),
        path.into(),
        Some(200),
        1,
        MessageRecord::from_headers_and_body(&HeaderMap::new(), b"synthetic fixture", 1024),
        None,
        Vec::new(),
        None,
        None,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_data_cli_confirms_selection_and_survives_restart() {
    let dir = std::env::temp_dir().join(format!("sniper-saved-data-cli-{}", Uuid::new_v4()));
    let config = AppConfig {
        data_dir: dir.clone(),
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 1024,
    };
    let state = Arc::new(AppState::new(config.clone()).unwrap());
    let session = state.session().await;
    let id = session.id();
    let first = record("/one");
    let first_id = first.id;
    let second = record("/two");
    let second_id = second.id;
    session.store.insert(first).await;
    session.store.insert(second).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let app = sniper::api::router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    // Dry-run must succeed without a reachable API and may not alter the fixture.
    for (operation, input) in [
        ("capture.http.clear", json!({"session_id":id})),
        (
            "capture.http.delete",
            json!({"session_id":id,"ids":[first_id]}),
        ),
        ("session.rename", json!({"id":id,"name":"Archive"})),
    ] {
        let (ok, output) = call(
            "http://127.0.0.1:1",
            &dir,
            operation,
            input.clone(),
            &["--dry-run"],
        )
        .await;
        assert!(ok, "{output}");
        assert_eq!(output["data"]["dry_run"], true);
        let (ok, output) = call(&api, &dir, operation, input, &[]).await;
        assert!(!ok);
        assert_eq!(output["error"]["code"], "CONFIRMATION_REQUIRED");
        assert_eq!(session.store.len().await, 2);
    }
    let (ok, output) = call(
        &api,
        &dir,
        "session.rename",
        json!({"id":id,"name":" Archive "}),
        &["--yes"],
    )
    .await;
    assert!(ok, "{output}");
    assert_eq!(output["data"]["name"], "Archive");
    let selection = json!({"session_id":id,"host":"example.com"});
    let (ok, preview) = call(&api, &dir, "capture.http.select", selection.clone(), &[]).await;
    assert!(ok, "{preview}");
    assert_eq!(preview["data"]["count"], 2);
    let token = preview["data"]["selection_token"].clone();
    let (ok, output) = call(
        &api,
        &dir,
        "capture.http.delete",
        json!({"session_id":id,"ids":[first_id,Uuid::new_v4()]}),
        &["--yes"],
    )
    .await;
    assert!(!ok, "{output}");
    assert_eq!(session.store.len().await, 2);
    let (ok, output) = call(
        &api,
        &dir,
        "capture.http.delete",
        json!({"session_id":id,"ids":[first_id]}),
        &["--yes"],
    )
    .await;
    assert!(ok, "{output}");
    assert_eq!(output["data"]["removed"], 1);
    let mut deletion = selection.clone();
    deletion["selection_token"] = token;
    let (ok, output) = call(&api, &dir, "capture.http.delete", deletion, &["--yes"]).await;
    assert!(!ok, "{output}");
    assert!(session.store.get(second_id).await.is_some());
    let (ok, preview) = call(&api, &dir, "capture.http.select", selection.clone(), &[]).await;
    assert!(ok, "{preview}");
    let mut deletion = selection;
    deletion["selection_token"] = preview["data"]["selection_token"].clone();
    let (ok, output) = call(&api, &dir, "capture.http.delete", deletion, &["--yes"]).await;
    assert!(ok, "{output}");
    assert_eq!(output["data"]["removed"], 1);
    session.store.insert(record("/clear")).await;
    let (ok, output) = call(
        &api,
        &dir,
        "capture.http.clear",
        json!({"session_id":id}),
        &["--yes"],
    )
    .await;
    assert!(ok, "{output}");
    assert_eq!(output["data"]["removed"], 1);
    let (ok, output) = call(&api, &dir, "session.delete", json!({"id":id}), &["--yes"]).await;
    assert!(!ok, "active session deletion should fail: {output}");
    let (ok, created) = call(
        &api,
        &dir,
        "session.create",
        json!({"name":"Other"}),
        &["--yes"],
    )
    .await;
    assert!(ok, "{created}");
    let other = created["data"]["id"].clone();
    let (ok, output) = call(&api, &dir, "session.switch", json!({"id":id}), &["--yes"]).await;
    assert!(ok, "{output}");
    let (ok, output) = call(
        &api,
        &dir,
        "session.delete",
        json!({"id":other}),
        &["--yes"],
    )
    .await;
    assert!(ok, "{output}");
    server.abort();
    let _ = server.await;
    drop(session);
    drop(state);
    let reopened = AppState::new(config).unwrap();
    assert_eq!(reopened.session().await.id(), id);
    assert_eq!(reopened.session().await.store.len().await, 0);
    assert_eq!(reopened.list_sessions().await[0].name, "Archive");
    drop(reopened);
    std::fs::remove_dir_all(dir).unwrap();
}

// The list of the UI, for a client that has no screen. It stays without the
// hosts that the session passes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cli_tells_which_hosts_were_not_read() {
    let dir = std::env::temp_dir().join(format!("sniper-unread-cli-{}", Uuid::new_v4()));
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
    let session = state.session().await;
    for host in ["pay.example.com", "api.example.com", "api.example.com"] {
        let message = MessageRecord::from_headers_and_body(&HeaderMap::new(), &[], 0);
        let mut row = TransactionRecord::tunnel(
            chrono::Utc::now(),
            format!("{host}:443"),
            Some(200),
            1,
            message,
            Vec::new(),
        );
        row.client_address = Some("192.0.2.7".parse().unwrap());
        row.unread = Some(UnreadTls {
            host: host.into(),
            reason: UnreadReason::CertificateRefused,
        });
        session.store.insert(row).await;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let app = sniper::api::router(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let (ok, output) = call(&api, &dir, "capture.http.unread", json!({}), &[]).await;
    assert!(ok, "{output}");
    assert_eq!(output["meta"]["session_id"], json!(session.id()));
    let mut hosts = output["data"]["hosts"].clone();
    for host in hosts.as_array_mut().unwrap() {
        assert!(host.as_object_mut().unwrap().remove("last_at").is_some());
    }
    assert_eq!(
        hosts,
        json!([
            {"host":"api.example.com","connections":2,"reason":"certificate_refused"},
            {"host":"pay.example.com","connections":1,"reason":"certificate_refused"},
        ])
    );
    assert_eq!(output["data"]["likely_cause"], "ca_not_trusted");

    let mut settings = session.runtime.snapshot().await;
    settings.passthrough_hosts = vec!["api.example.com".into()];
    session.runtime.replace_snapshot(settings).await;
    let input = json!({"session_id":session.id()});
    let (ok, output) = call(&api, &dir, "capture.http.unread", input, &[]).await;
    assert!(ok, "{output}");
    assert_eq!(output["data"]["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(output["data"]["hosts"][0]["host"], "pay.example.com");
    assert_eq!(output["data"]["likely_cause"], Value::Null);
    server.abort();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_har_file_of_the_cli_comes_in_again() {
    let dir = std::env::temp_dir().join(format!("sniper-har-cli-{}", Uuid::new_v4()));
    let config = AppConfig {
        data_dir: dir.clone(),
        proxy_addr: "127.0.0.1:0".parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 100,
        max_transaction_entries: 100,
        body_preview_bytes: 1024,
    };
    let state = Arc::new(AppState::new(config).unwrap());
    let session = state.session().await;
    let mut ids = Vec::new();
    for path in ["/one", "/two?access_token=synthetic-4b1f0c77", "/three"] {
        let row = record(path);
        ids.push(row.id);
        session.store.insert(row).await;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let app = sniper::api::router(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let export = async |input: Value| call(&api, &dir, "capture.http.export", input, &[]).await;
    let paths = |har: &Value| -> Vec<String> {
        let entries = har["log"]["entries"].as_array().unwrap();
        let path = |it: &Value| it["request"]["url"].as_str().unwrap()[19..].to_string();
        entries.iter().map(path).collect()
    };

    // A row by its number in HTTP, and one by its ID.
    let (ok, output) = export(json!({"requests":[1, ids[2]]})).await;
    assert!(ok, "{output}");
    assert_eq!(output["meta"]["session_id"], json!(session.id()));
    assert_eq!(paths(&output["data"]), ["/one", "/three"]);
    let (_, output) = export(json!({"query":"/two"})).await;
    assert_eq!(paths(&output["data"]), ["/two?access_token=[hidden]"]);
    // By number: Windows takes 32 KB in a command line, and the IDs are twice that.
    let (ok, output) = export(json!({"requests":vec![1; 1_500]})).await;
    assert!(ok, "{output}");
    for (input, why) in [
        (json!({"requests":[1],"query":"/two"}), "not both"),
        (json!({"requests":[9]}), "no request #9"),
        (json!({"query":"/four"}), "no such request"),
        (json!({"requests":vec![1; 1_501]}), "1,500 requests at most"),
    ] {
        let (ok, output) = export(input).await;
        assert!(!ok && output.to_string().contains(why), "{output}");
    }

    let out = dir.join("all.har");
    let input = json!({"out":out,"with_sign_ins":true});
    let (ok, output) = export(input.clone()).await;
    assert!(ok, "{output}");
    assert_eq!(output["data"]["comment"], "3 requests. With sign-ins.");
    let size = std::fs::metadata(&out).unwrap().len();
    assert_eq!(output["data"]["bytes"], size);
    // Nothing of a file that could not be written stays there.
    let (ok, output) = export(json!({"out":dir.join("none/all.har")})).await;
    assert!(!ok, "{output}");
    let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
    assert!(!left.iter().any(|it| {
        let name = it.as_ref().unwrap().file_name();
        name.to_string_lossy().ends_with(".part")
    }));

    let other = state.create_session(Some("other".into())).await.unwrap().id;
    let input = json!({"file":out,"session_id":other});
    let (ok, output) = call(&api, &dir, "capture.http.import", input, &["--yes"]).await;
    assert!(ok, "{output}");
    let again = state.session().await;
    assert_eq!(again.id(), other);
    let mut rows = Vec::new();
    for row in again.store.list(&Default::default()).await {
        rows.push(again.store.get(row.id).await.unwrap());
    }
    rows.sort_by_key(|row| row.started_at);
    for (row, id) in rows.iter().zip(ids) {
        let was = session.store.get(id).await.unwrap();
        assert_eq!((&row.path, row.started_at), (&was.path, was.started_at));
        assert_eq!(row.request.body_bytes(), was.request.body_bytes());
    }
    assert_eq!(rows.len(), 3);

    // Without an envelope it is the file itself.
    let printed = tokio::process::Command::new(env!("CARGO_BIN_EXE_sniper-cli"))
        .env("SNIPER_DATA_DIR", &dir)
        .args(["--api", &api, "capture", "http", "export", "--limit", "1"])
        .output()
        .await
        .unwrap();
    let printed: Value = serde_json::from_slice(&printed.stdout).unwrap();
    assert_eq!(paths(&printed), ["/three"]);
    server.abort();
    let _ = std::fs::remove_dir_all(dir);
}
