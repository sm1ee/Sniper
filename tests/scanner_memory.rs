//! What the rules of the passive scan hold in memory once a few ordinary
//! answers were scanned. A pattern takes from 50 KB to several MB, and most
//! are for a file or an error that a session never meets, so one that is built
//! before an answer has the words it needs shows here.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicIsize, Ordering},
};

use serde_json::json;
use sniper::{
    model::TransactionRecord,
    scanner::{scan_transaction, ScannerConfig},
};

struct Counting;

static HELD: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        HELD.fetch_add(layout.size() as isize, Ordering::Relaxed);
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        HELD.fetch_sub(layout.size() as isize, Ordering::Relaxed);
        System.dealloc(at, layout)
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn answer(status: u16, path: &str, kind: &str, body: &str) -> TransactionRecord {
    let message = |headers: serde_json::Value, body: &str, kind: Option<&str>| {
        json!({
            "headers": headers, "body_preview": body, "body_encoding": "utf8",
            "body_size": body.len(), "preview_truncated": false, "content_type": kind,
        })
    };
    let of_the_answer = json!([{ "name": "Content-Type", "value": kind }]);
    serde_json::from_value(json!({
        "id": "6f2a1c1e-0f0a-4a57-9b0e-0a4f2f9f6a11",
        "started_at": "2026-01-01T00:00:00Z",
        "kind": "http",
        "method": "GET",
        "scheme": "https",
        "host": "shop.example.com",
        "path": path,
        "status": status,
        "duration_ms": 12,
        "request": message(json!([{ "name": "Host", "value": "shop.example.com" }]), "", None),
        "response": message(of_the_answer, body, Some(kind)),
        "notes": [],
    }))
    .expect("a record")
}

#[test]
fn the_rules_that_no_answer_needs_are_not_built() {
    let html = "text/html; charset=utf-8";
    let page = "<!doctype html><title>Shop</title><link rel=stylesheet href=/style.css><h1>Kettles</h1><p>Green, 25 euro.</p><script src=/app.js></script>";
    let login = "<!doctype html><title>Sign in</title><form method=post><input name=user><input type=password name=password><button>Sign in</button></form>";
    let answers = [
        answer(200, "/", html, page),
        answer(200, "/login", html, login),
        answer(200, "/search?q=kettle", html, page),
        answer(404, "/missing", html, "<h1>Not found</h1>"),
        answer(
            200,
            "/robots.txt",
            "text/plain",
            "User-agent: *\nDisallow: /admin\n",
        ),
        answer(200, "/style.css", "text/css", "body{margin:0;color:#222}"),
        answer(
            200,
            "/app.js",
            "text/javascript",
            "fetch('/api/orders').then(r => r.json()).then(show)",
        ),
        answer(
            200,
            "/api/me",
            "application/json",
            r#"{"id":7,"name":"Ann","email":"ann@example.com"}"#,
        ),
        answer(
            200,
            "/api/orders",
            "application/json",
            r#"[{"id":1042,"item":"Kettle","total":25}]"#,
        ),
    ];
    let config = ScannerConfig::default();
    let before = HELD.load(Ordering::Relaxed);
    for record in &answers {
        scan_transaction(record, &config);
    }
    let held = (HELD.load(Ordering::Relaxed) - before) / 1024 / 1024;
    // The signatures of servers, which the map shares, are 32 of the 43.
    assert!(held < 50, "the rules hold {held} MB");
}
