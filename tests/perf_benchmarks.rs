//! Reproducible microbenchmarks for Pillar 1 performance optimizations.
//! Marked `#[ignore]` so regular `cargo test --release` runs fast; execute with:
//!   cargo test --release --test perf_benchmarks -- --ignored --nocapture

use std::sync::Arc;
use std::time::Instant;

use chrono::Utc;
use sniper::{
    match_replace::{
        MatchReplaceRule, MatchReplaceScope, MatchReplaceStore, MatchReplaceTarget, UsedIn,
    },
    model::{
        BodyEncoding, EditableRequest, HeaderRecord, MessageRecord, TrafficKind, TransactionRecord,
    },
    scanner::{scan_transaction, ScannerConfig},
    store::{BodySearchRequest, BodySearchSides, ListFilters, TransactionStore},
    templates::{
        engine::{compile_passive, PassiveSet, ResponseView, UrlVars},
        model::{classify, parse as parse_yaml},
    },
    vulndata::{findings::for_record as vulndata_for_record, index::VulnIndex},
};
use uuid::Uuid;

fn sample_headers(n: usize) -> Vec<HeaderRecord> {
    let mut h = vec![
        HeaderRecord {
            name: "Host".into(),
            value: "app.example.com".into(),
        },
        HeaderRecord {
            name: "User-Agent".into(),
            value: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)".into(),
        },
        HeaderRecord {
            name: "Accept".into(),
            value: "text/html,application/json,*/*".into(),
        },
        HeaderRecord {
            name: "Accept-Language".into(),
            value: "en-US,en;q=0.9,ko;q=0.8".into(),
        },
        HeaderRecord {
            name: "Cache-Control".into(),
            value: "no-cache".into(),
        },
    ];
    for i in h.len()..n {
        h.push(HeaderRecord {
            name: format!("X-Custom-Header-{i}"),
            value: format!("value-{i}-ordinary-token-data"),
        });
    }
    h
}

fn sample_transaction(seq: u64, host: &str, ct: &str, body: String) -> TransactionRecord {
    TransactionRecord {
        id: Uuid::new_v4(),
        started_at: Utc::now(),
        kind: TrafficKind::Http,
        sequence: seq,
        method: "GET".into(),
        scheme: "https".into(),
        host: host.into(),
        path: format!("/api/v1/items/{seq}?page=1&sort=desc"),
        status: Some(200),
        duration_ms: 12,
        request: MessageRecord {
            headers: sample_headers(10),
            body_preview: String::new(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 0,
            decoded_body_size: None,
            content_decoded: false,
            preview_truncated: false,
            content_type: None,
        },
        response: Some(MessageRecord {
            headers: vec![
                HeaderRecord {
                    name: "Content-Type".into(),
                    value: ct.into(),
                },
                HeaderRecord {
                    name: "Server".into(),
                    value: "nginx".into(),
                },
                HeaderRecord {
                    name: "Cache-Control".into(),
                    value: "private".into(),
                },
            ],
            body_size: body.len(),
            body_preview: body,
            body_encoding: BodyEncoding::Utf8,
            decoded_body_size: None,
            content_decoded: false,
            preview_truncated: false,
            content_type: Some(ct.into()),
        }),
        notes: Vec::new(),
        color_tag: None,
        user_note: None,
        annotation_revision: 0,
        annotation_client_versions: Default::default(),
        original_request: None,
        original_method: None,
        original_path: None,
        original_response: None,
        original_status: None,
        http_version: Some("HTTP/1.1".into()),
        response_http_version: Some("HTTP/1.1".into()),
        response_trailers: Vec::new(),
        observed_socket_peer: None,
        client_address: None,
        unread: None,
        graphql: None,
    }
}

#[tokio::test]
#[ignore]
async fn bench_all_hot_paths() {
    println!("=== Sniper Performance Benchmarks ===");

    // 1. Match & Replace: 1,000 requests x 10 case-insensitive/regex rules x 20 headers
    {
        let rules: Vec<MatchReplaceRule> = (0..10)
            .map(|i| MatchReplaceRule {
                id: Uuid::new_v4(),
                enabled: true,
                annotation_only_enabled: None,
                annotation_note: None,
                annotation_color: None,
                description: format!("rule-{i}"),
                scope: MatchReplaceScope::Request,
                target: MatchReplaceTarget::HeaderValue,
                search: if i % 2 == 0 {
                    format!("x-nonexistent-pattern-{i}-[0-9]+")
                } else {
                    format!("X-Missing-Literal-{i}")
                },
                replace: "replaced".into(),
                regex: i % 2 == 0,
                case_sensitive: false,
                host_pattern: String::new(),
                path_pattern: String::new(),
                script: None,
                used_in: None,
            })
            .collect();
        let store = MatchReplaceStore::from_rules(rules);
        let req = EditableRequest {
            scheme: "https".into(),
            host: "app.example.com".into(),
            method: "POST".into(),
            path: "/api/submit".into(),
            headers: sample_headers(20),
            body: r#"{"ok":true}"#.into(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        };
        let t0 = Instant::now();
        let mut changed_count = 0usize;
        for _ in 0..1_000 {
            let applied = store.apply_request(UsedIn::Proxy, req.clone()).await;
            if applied.traffic_changed {
                changed_count += 1;
            }
        }
        let elapsed = t0.elapsed();
        println!(
            "BENCH match_replace_1k_req_10_rules_20_hdrs: {:.2} ms (changed={changed_count})",
            elapsed.as_secs_f64() * 1000.0
        );
    }

    // 2. Passive Scanner: 100 realistic 120KB JSON/HTML responses with missing security headers
    {
        let mut json_body = String::with_capacity(130_000);
        json_body.push_str(r#"{"status":"ok","items":["#);
        for i in 0..1_500 {
            if i > 0 {
                json_body.push(',');
            }
            json_body.push_str(&format!(
                r#"{{"id":{i},"title":"Item {i} — 한글 테스트 © 2026","summary":"Ordinary payload text without secrets"}}"#
            ));
        }
        json_body.push_str("]}");
        let rec = sample_transaction(1, "app.example.com", "application/json", json_body);
        let config = ScannerConfig::default();
        let t0 = Instant::now();
        let mut total_findings = 0usize;
        for _ in 0..100 {
            total_findings += scan_transaction(&rec, &config).len();
        }
        let elapsed = t0.elapsed();
        println!(
            "BENCH scanner_100x_120kb_json: {:.2} ms (findings={total_findings})",
            elapsed.as_secs_f64() * 1000.0
        );

        let mut html_body = String::with_capacity(130_000);
        html_body.push_str("<!doctype html><html><head><title>App © 2026</title></head><body>");
        for i in 0..1_500 {
            html_body.push_str(&format!(
                "<p>Row {i} ordinary content without secrets</p>\n"
            ));
        }
        html_body.push_str("</body></html>");
        let html_rec =
            sample_transaction(10, "app.example.com", "text/html; charset=utf-8", html_body);
        let t1 = Instant::now();
        let mut html_findings = 0usize;
        for _ in 0..100 {
            html_findings += scan_transaction(&html_rec, &config).len();
        }
        println!(
            "BENCH scanner_100x_120kb_html_findings: {:.2} ms (findings={html_findings})",
            t1.elapsed().as_secs_f64() * 1000.0
        );
    }

    // 3. Service Map / Libraries on multilingual UTF-8 HTML & JS bodies (via vulndata::findings::for_record)
    {
        let mut html_body = String::with_capacity(130_000);
        html_body
            .push_str("<!doctype html><html><head><title>App © 2026 — 한글</title></head><body>");
        for i in 0..1_500 {
            html_body.push_str(&format!(
                "<div class=\"card\" data-id=\"{i}\">Hello world — item {i} © example</div>\n"
            ));
        }
        html_body.push_str("</body></html>");
        let rec = sample_transaction(2, "app.example.com", "text/html; charset=utf-8", html_body);
        let index = VulnIndex::build(
            Vec::new(),
            Default::default(),
            Default::default(),
            String::new(),
        );
        let t0 = Instant::now();
        let mut total = 0usize;
        for _ in 0..100 {
            total += vulndata_for_record(&index, &rec).len();
        }
        let elapsed = t0.elapsed();
        println!(
            "BENCH libraries_unicode_100x_120kb_html: {:.2} ms (findings={total})",
            elapsed.as_secs_f64() * 1000.0
        );
    }

    // 4. Scope filtering in TransactionStore::list_page (10,000 records x 40 patterns)
    {
        let hosts = [
            "api.example.com",
            "cdn.example.com",
            "admin.example.com",
            "static.other.test",
            "telemetry.example.com",
            "app-1.example.com",
            "app-2.example.com",
            "2001:0db8::1",
        ];
        let records: Vec<TransactionRecord> = (1..=10_000u64)
            .map(|seq| {
                sample_transaction(
                    seq,
                    hosts[(seq as usize) % hosts.len()],
                    "text/plain",
                    "ok".into(),
                )
            })
            .collect();
        let store = TransactionStore::from_records(records);
        let mut include = vec!["*.example.com".to_string(), "2001:db8::1".to_string()];
        let mut exclude = vec!["telemetry.example.com".to_string()];
        for i in 0..20 {
            include.push(format!("svc-{i}-*.example.com"));
            exclude.push(format!("noise-{i}-*.example.com"));
        }
        let filters = ListFilters {
            in_scope_only: true,
            scope_patterns: include,
            excluded_scope_patterns: exclude,
            limit: Some(20_000),
            offset: Some(0),
            ..ListFilters::default()
        };
        let t0 = Instant::now();
        let mut matched = 0usize;
        for _ in 0..10 {
            matched = store.list_page(&filters).await.items.len();
        }
        let elapsed = t0.elapsed();
        println!(
            "BENCH store_list_page_scope_10x_10k_rows_42_pats: {:.2} ms (matched={matched})",
            elapsed.as_secs_f64() * 1000.0
        );
    }

    // 5. Capped inserts in TransactionStore (trim_to_max_entries): 3,000 inserts at cap=2,000
    {
        let initial: Vec<TransactionRecord> = (1..=2_000u64)
            .map(|seq| sample_transaction(seq, "app.example.com", "text/plain", "ok".into()))
            .collect();
        let store = TransactionStore::from_records_with_max_entries(initial, Some(2_000));
        let t0 = Instant::now();
        for seq in 2_001..=5_000u64 {
            let rec = sample_transaction(seq, "app.example.com", "text/plain", "ok".into());
            let _ = store.insert(rec).await;
        }
        let elapsed = t0.elapsed();
        println!(
            "BENCH store_capped_inserts_3k_at_cap_2k: {:.2} ms",
            elapsed.as_secs_f64() * 1000.0
        );
    }

    // 6. Body search on 1,000 records (URL+headers only AND body search)
    {
        let records: Vec<TransactionRecord> = (1..=1_000u64)
            .map(|seq| {
                let body = "abcdefghij".repeat(2_000);
                sample_transaction(seq, "app.example.com", "text/plain", body)
            })
            .collect();
        let store = TransactionStore::from_records(records);
        let filters = ListFilters::default();
        let req = BodySearchRequest {
            value: "NeedleNotPresentAnywhere".into(),
            sides: BodySearchSides::default(),
            case_sensitive: false,
            max_matches: 100,
            byte_budget: 64 * 1024 * 1024,
            context_bytes: 32,
        };
        let t0 = Instant::now();
        let out = store.search_bodies(&filters, &req).await;
        let elapsed = t0.elapsed();
        println!(
            "BENCH store_search_bodies_1k_x_20kb: {:.2} ms (scanned={})",
            elapsed.as_secs_f64() * 1000.0,
            out.records_scanned
        );
    }

    // 7. Nuclei PassiveSet: 100 responses x 80 DSL & regex templates (including favicon mmh3 DSL)
    {
        let mut templates = Vec::new();
        for i in 0..40 {
            let yaml = format!(
                "id: bench-dsl-body-{i}\ninfo:\n  name: Bench DSL {i}\n  severity: info\nhttp:\n  - method: GET\n    path:\n      - '{{{{BaseURL}}}}'\n    matchers-condition: and\n    matchers:\n      - type: status\n        status:\n          - 200\n      - type: dsl\n        dsl:\n          - 'contains(tolower(body), \"never-matched-marker-{i}\")'\n"
            );
            let parsed = parse_yaml(&yaml).unwrap();
            let class = classify(&parsed);
            if let Ok(compiled) = compile_passive(&parsed, &class) {
                templates.push(Arc::new(compiled));
            }
        }
        for i in 0..40 {
            let yaml = format!(
                "id: bench-dsl-favicon-{i}\ninfo:\n  name: Bench Favicon {i}\n  severity: info\nhttp:\n  - method: GET\n    path:\n      - '{{{{BaseURL}}}}'\n    matchers:\n      - type: dsl\n        dsl:\n          - 'status_code == 200 && mmh3(base64_py(body)) == \"{i}123456\"'\n"
            );
            let parsed = parse_yaml(&yaml).unwrap();
            let class = classify(&parsed);
            if let Ok(compiled) = compile_passive(&parsed, &class) {
                templates.push(Arc::new(compiled));
            }
        }
        let compiled_count = templates.len();
        let passive_set = PassiveSet::new(templates);
        let body = "<html><body>Ordinary response content ".repeat(1_500);
        let rec = sample_transaction(1, "app.example.com", "text/html", body);
        let url = UrlVars::of_record(&rec).unwrap();
        let view = ResponseView::from_record(&rec, url, 1024 * 1024).unwrap();
        let t0 = Instant::now();
        let mut hits = 0usize;
        for _ in 0..100 {
            hits += passive_set.scan(&view).len();
        }
        let elapsed = t0.elapsed();
        println!(
            "BENCH templates_passive_set_100x_{compiled_count}_dsl_55kb: {:.2} ms (hits={hits})",
            elapsed.as_secs_f64() * 1000.0
        );
    }
}
