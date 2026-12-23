//! Query-filter wording follows the existing shared read predicate. Synthetic
//! rows and a loopback API only; no proxy, upstream requests or body mutation.
use std::sync::Arc;

use http::HeaderMap;
use serde_json::Value;
use sniper::{
    config::AppConfig,
    model::{MessageRecord, TransactionRecord},
    state::AppState,
};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn query_filter_excludes_body_only_fields_but_parameter_inspection_keeps_them() {
    let dir = std::env::temp_dir().join(format!("sniper-query-filter-{}", Uuid::new_v4()));
    let state = Arc::new(
        AppState::new(AppConfig {
            data_dir: dir.clone(),
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
        })
        .unwrap(),
    );
    let session = state.session().await;
    let session_id = session.id().to_string();
    let bodies = [
        ("/json", "application/json", r#"{"field":"value"}"#, "json"),
        (
            "/form",
            "application/x-www-form-urlencoded",
            "field=value",
            "form",
        ),
        (
            "/multipart",
            "multipart/form-data; boundary=fixture",
            "--fixture\r\nContent-Disposition: form-data; name=\"field\"\r\n\r\nvalue\r\n--fixture--\r\n",
            "multipart",
        ),
    ];
    for (method, path, content_type, body) in [
        ("GET", "/query?field=value", "", ""),
        ("GET", "/empty?", "", ""),
    ]
    .into_iter()
    .chain(
        bodies
            .iter()
            .map(|(path, content_type, body, _)| ("POST", *path, *content_type, *body)),
    ) {
        let mut headers = HeaderMap::new();
        if !content_type.is_empty() {
            headers.insert("content-type", content_type.parse().unwrap());
        }
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            method.into(),
            "https".into(),
            "example.com".into(),
            path.into(),
            Some(200),
            1,
            MessageRecord::from_headers_and_body(&headers, body.as_bytes(), 4096),
            Some(MessageRecord::from_headers_and_body(
                &HeaderMap::new(),
                b"",
                1024,
            )),
            Vec::new(),
            None,
            None,
        );
        session.store.insert(record).await;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let app = sniper::api::router(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for (enabled, expected) in [(false, 5), (true, 2)] {
        for endpoint in ["transactions", "target/service-map"] {
            let mut query = vec![
                ("session_id", session_id.clone()),
                ("only_parameterized", enabled.to_string()),
            ];
            if endpoint == "target/service-map" {
                query.extend([("all_rows", "true".into()), ("fresh", "true".into())]);
            }
            let response = client
                .get(format!("{api}/api/{endpoint}"))
                .query(&query)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            if endpoint == "transactions" {
                assert_eq!(response.as_array().unwrap().len(), expected);
                if enabled {
                    assert!(response
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|row| row["path"].as_str().unwrap().contains('?')));
                }
            } else {
                assert_eq!(response["snapshot"]["included_rows"], expected);
                assert_eq!(
                    response["origins"][0]["endpoints"]
                        .as_array()
                        .unwrap()
                        .len(),
                    expected
                );
                if enabled {
                    assert_eq!(response["snapshot"]["filtered_rows"], 3);
                }
            }
        }
    }
    for (path, _, _, location) in bodies {
        let parameters = client
            .get(format!("{api}/api/target/service-map/parameters"))
            .query(&[
                ("session_id", session_id.as_str()),
                ("origin", "https://example.com"),
                ("method", "POST"),
                ("path", path),
            ])
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(parameters["available"], true);
        assert_eq!(parameters["parameters"].as_array().unwrap().len(), 1);
        assert_eq!(parameters["parameters"][0]["name"], "field");
        assert_eq!(parameters["parameters"][0]["location"], location);
    }
    server.abort();
    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

// A misspelt value matched no row, so the answer was an empty list, or a 400
// that named neither the field nor what it takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_filter_value_that_does_not_exist_is_refused_with_those_that_do() {
    let dir = std::env::temp_dir().join(format!("sniper-filter-values-{}", Uuid::new_v4()));
    let state = Arc::new(
        AppState::new(AppConfig {
            data_dir: dir.clone(),
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 4096,
        })
        .unwrap(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let app = sniper::api::router(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let ask = |endpoint: &'static str, field: &'static str, value: &'static str| {
        let request = client
            .get(format!("{api}/api/{endpoint}"))
            .query(&[(field, value)])
            // The search needs a value; the map takes no field it does not know.
            .query(if endpoint.starts_with("trans") {
                &[("value", "x")][..]
            } else {
                &[]
            });
        async move {
            let response = request.send().await.unwrap();
            (response.status().as_u16(), response.text().await.unwrap())
        }
    };
    let history = ["transactions", "transactions-page", "transactions-search"];
    let classes = "success, redirect, client_error, server_error, other";
    let types = "html, script, json, css, image, websocket, other";
    let colors = "red, orange, yellow, green, blue, purple";
    for (field, wrong, takes, right) in [
        ("status", "40O", "such as 403", "403"),
        ("status", "forbidden", "4xx", "599"),
        ("status", "99", "100 to 599", "100"),
        ("status_range", "forbidden", "4xx", "4xx"),
        ("status_range", "403", "200-299", "200-299"),
        ("status_classes", "success,4xx", classes, classes),
        ("mime_types", "xml", types, types),
        ("color_tags", "pink", colors, colors),
        ("finding_color", "pink", colors, "severity"),
    ] {
        for endpoint in history {
            let (status, answer) = ask(endpoint, field, wrong).await;
            assert_eq!(status, 400, "{endpoint}?{field}={wrong}: {answer}");
            let named = answer.contains(&format!("invalid {field} filter: "));
            assert!(named && answer.contains(takes), "{field}={wrong}: {answer}");
            assert_eq!(ask(endpoint, field, right).await.0, 200, "{field}={right}");
        }
        // The window sends a group with nothing chosen as an empty value.
        if field.ends_with('s') && field != "status" {
            assert_eq!(ask("transactions", field, "").await.0, 200, "{field}");
        }
    }
    for (field, wrong, takes) in [
        ("status_classes", "4xx", classes),
        ("mime_types", "xml", types),
        ("color_tags", "pink", colors),
    ] {
        let map = client
            .get(format!("{api}/api/target/service-map"))
            .query(&[(field, wrong)]);
        let response = map.send().await.unwrap();
        assert_eq!(response.status(), 400, "{field}={wrong}");
        assert!(response.text().await.unwrap().contains(takes), "{field}");
        // All of the values, and a group with nothing chosen.
        for right in [takes, ""] {
            let (status, answer) = ask("target/service-map", field, right).await;
            assert_eq!(status, 200, "{field}={right}: {answer}");
        }
    }
    server.abort();
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}
