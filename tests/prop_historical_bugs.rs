//! Zero-dependency deterministic property-based tests turning Sniper's
//! historical bug families (mined from 1,575 commits) into executable universal
//! invariants with shrinking.
//!
//! Configure seed/iterations via environment variables:
//!   SNIPER_PROP_SEED=42 SNIPER_PROP_CASES=512 cargo test --release --test prop_historical_bugs

use std::collections::BTreeMap;
use std::io::Write;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use bytes::Bytes;
use chrono::Utc;
use flate2::{write::GzEncoder, Compression};
use http::{HeaderMap, HeaderName, HeaderValue};
use sniper::config::AppConfig;
use sniper::fuzzer::base64_body_originals;
use sniper::match_replace::{
    MatchReplaceRule, MatchReplaceScope, MatchReplaceStore, MatchReplaceTarget,
};
use sniper::model::{BodyEncoding, HeaderRecord, MessageRecord, TrafficKind, TransactionRecord};
use sniper::scanner::{scan_transaction, ScannerConfig};
use sniper::scope::{host_matches_pattern, is_host_in_scope, normalize_host_for_matching};
use sniper::service_map_openapi::operation_path;
use sniper::session::SessionRegistry;
use sniper::state::AppState;
use sniper::store::{ListFilters, TransactionStore};
use sniper::templates::dsl::{self, Allow, Expr};
use sniper::templates::engine::{
    compile_passive, CompiledTemplate, PassiveSet, ResponseView, UrlVars,
};
use sniper::templates::jq::Query as JqQuery;
use sniper::templates::model::{classify, parse as parse_template};
use sniper::upstream_proxy::UpstreamProxy;
use sniper::vulndata::version::{at_or_above, below, in_range, Version};
use sniper::workspace::{
    can_replace_snapshot, FuzzerWorkspaceState, ReplayTabState, ReplayWorkspaceState,
    WorkspaceStateSnapshot, WorkspaceStateStore,
};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Zero-dependency SplitMix64 PRNG + shrinker
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Rng(u64);

impl Rng {
    fn from_env(salt: u64) -> Self {
        let base = std::env::var("SNIPER_PROP_SEED")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0x51A1_BE00_CAFE_BABEu64);
        Self(base.wrapping_add(salt.wrapping_mul(0x9E37_79B9_7F4A_7C15)))
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    fn bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn choose<'a, T>(&mut self, slice: &'a [T]) -> &'a T {
        &slice[self.usize(slice.len())]
    }

    fn ascii_token(&mut self, min_len: usize, max_len: usize) -> String {
        const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_";
        let len = min_len + self.usize(max_len.saturating_sub(min_len) + 1);
        (0..len)
            .map(|_| ALPHA[self.usize(ALPHA.len())] as char)
            .collect()
    }

    fn arbitrary_utf8(&mut self, max_chars: usize) -> String {
        const POOL: &[char] = &[
            'a', 'Z', '0', '9', '.', '-', '_', '/', ':', '?', '#', '%', '@', '*', '[', ']', '{',
            '}', '(', ')', '<', '>', '"', '\'', '\\', '\r', '\n', '\t', ' ', '=', '&', ';', '!',
            '~', '§', '한', '글', '中', 'é', 'İ', '\u{017f}', '\u{212a}', '😀', '\0',
        ];
        let len = self.usize(max_chars + 1);
        (0..len).map(|_| *self.choose(POOL)).collect()
    }
}

fn prop_cases(default: usize) -> usize {
    std::env::var("SNIPER_PROP_CASES")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(default)
}

fn shrink_string(s: &str, still_fails: impl Fn(&str) -> bool) -> String {
    let mut best = s.to_string();
    loop {
        let chars: Vec<char> = best.chars().collect();
        if chars.len() <= 1 {
            break;
        }
        let mut improved = false;
        let half = chars.len() / 2;
        for candidate in [
            chars[..half].iter().collect::<String>(),
            chars[half..].iter().collect::<String>(),
        ] {
            if still_fails(&candidate) {
                best = candidate;
                improved = true;
                break;
            }
        }
        if improved {
            continue;
        }
        for i in 0..chars.len() {
            let candidate: String = chars[..i].iter().chain(&chars[i + 1..]).collect();
            if still_fails(&candidate) {
                best = candidate;
                improved = true;
                break;
            }
        }
        if !improved {
            break;
        }
    }
    best
}

fn sample_record(seq: u64, host: &str, status: u16, ct: &str, body: String) -> TransactionRecord {
    let size = body.len();
    TransactionRecord {
        graphql: None,
        id: Uuid::new_v4(),
        started_at: Utc::now(),
        kind: TrafficKind::Http,
        sequence: seq,
        method: "GET".into(),
        scheme: "https".into(),
        host: host.into(),
        path: format!("/p/{seq}"),
        status: Some(status),
        duration_ms: 5,
        request: MessageRecord {
            headers: vec![HeaderRecord {
                name: "Host".into(),
                value: host.into(),
            }],
            body_preview: String::new(),
            body_encoding: BodyEncoding::Utf8,
            body_size: 0,
            decoded_body_size: None,
            content_decoded: false,
            preview_truncated: false,
            content_type: None,
        },
        response: Some(MessageRecord {
            headers: vec![HeaderRecord {
                name: "Content-Type".into(),
                value: ct.into(),
            }],
            body_preview: body,
            body_encoding: BodyEncoding::Utf8,
            body_size: size,
            decoded_body_size: None,
            content_decoded: false,
            preview_truncated: false,
            content_type: Some(ct.into()),
        }),
        notes: Vec::new(),
        color_tag: None,
        user_note: None,
        annotation_revision: 0,
        annotation_client_versions: BTreeMap::new(),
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
    }
}

// ---------------------------------------------------------------------------
// Family 1: Scope normalization, IPv6 canonicalization, boolean algebra & glob
// ---------------------------------------------------------------------------

#[test]
fn prop_scope_normalization_and_boolean_algebra() {
    let mut rng = Rng::from_env(1);
    let cases = prop_cases(256);

    // Regression found by property test: whitespace inside brackets must be idempotent.
    assert_eq!(normalize_host_for_matching("[\n]"), "");
    assert_eq!(normalize_host_for_matching("[ ::1 ]:443"), "::1");
    assert_eq!(
        normalize_host_for_matching("Example.COM :8080"),
        "example.com"
    );

    // Cross-language canonical fixture shared with `tests/prop-historical-bugs.test.cjs`.
    let parity: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/scope_parity_vectors.json"))
            .expect("valid scope parity fixture");
    for pair in parity["normalize"].as_array().unwrap() {
        let raw = pair[0].as_str().unwrap();
        let expected = pair[1].as_str().unwrap();
        assert_eq!(
            normalize_host_for_matching(raw),
            expected,
            "Rust normalize_host_for_matching drifted from shared parity vector {raw:?}"
        );
    }
    for triple in parity["matches"].as_array().unwrap() {
        let host = triple[0].as_str().unwrap();
        let pat = triple[1].as_str().unwrap();
        let expected = triple[2].as_bool().unwrap();
        assert_eq!(
            host_matches_pattern(host, pat),
            expected,
            "Rust host_matches_pattern drifted from shared parity vector ({host:?}, {pat:?})"
        );
    }

    for case in 0..cases {
        // Idempotence across realistic URL, hostname, glob, bracketed IPv6, port, and padded inputs.
        let scheme = *rng.choose(&["", "http://", "HTTPS://", "//"]);
        let pad_l = *rng.choose(&["", " ", "\t", "\n"]);
        let pad_r = *rng.choose(&["", " ", "\t"]);
        let port = 1 + rng.usize(65535);
        let port_part = if rng.bool() {
            format!(":{port}")
        } else {
            String::new()
        };
        let path_part = if rng.bool() {
            format!("/p/{}?q=1#f", rng.ascii_token(1, 6))
        } else {
            String::new()
        };
        let root_dot = if rng.bool() { "." } else { "" };
        let sub = rng.ascii_token(1, 8).to_ascii_lowercase();
        let dom = format!("{sub}.example.com");
        let base_host = match rng.usize(5) {
            0 => format!("{}{root_dot}", dom.to_ascii_uppercase()),
            1 => format!("*.{dom}"),
            2 => format!(
                "[ {} ]",
                rng.choose(&["::1", "0:0:0:0:0:0:0:1", "::ffff:127.0.0.1", "\n"])
            ),
            3 => "127.0.0.1".to_string(),
            _ => "\u{212a}.example.com".to_string(),
        };
        let raw = format!("{pad_l}{scheme}{base_host}{port_part}{path_part}{pad_r}");
        let once = normalize_host_for_matching(&raw);
        let twice = normalize_host_for_matching(&once);
        if once != twice {
            let shrunk = shrink_string(&raw, |s| {
                let a = normalize_host_for_matching(s);
                a != normalize_host_for_matching(&a)
            });
            panic!(
                "case {case}: normalize_host_for_matching not idempotent on {shrunk:?}: once={once:?}, twice={twice:?}"
            );
        }

        // Arbitrary UTF-8 must never panic.
        let _ = normalize_host_for_matching(&rng.arbitrary_utf8(40));

        // Case, port, trailing root dot, and URL-prefix invariance for hostnames.
        let decorated = format!("HTTPS://{}.:{port}/path?q=1#frag", dom.to_ascii_uppercase());
        assert_eq!(normalize_host_for_matching(&decorated), dom);
        assert!(host_matches_pattern(&decorated, "*.example.com"));
        assert!(host_matches_pattern(&decorated, &dom));

        // IPv4-mapped IPv6 & expanded IPv6 canonicalization invariance.
        let a = rng.usize(256) as u8;
        let b = rng.usize(256) as u8;
        let c = rng.usize(256) as u8;
        let d = rng.usize(256) as u8;
        let v4_mapped_dotted = format!("[::ffff:{a}.{b}.{c}.{d}]:{port}");
        let v4_mapped_hex = format!(
            "0000:0000:0000:0000:0000:FFFF:{:02x}{:02x}:{:02x}{:02x}",
            a, b, c, d
        );
        assert_eq!(
            normalize_host_for_matching(&v4_mapped_dotted),
            normalize_host_for_matching(&v4_mapped_hex),
            "IPv4-mapped IPv6 forms must canonicalize identically"
        );
        assert!(host_matches_pattern(&v4_mapped_dotted, &v4_mapped_hex));

        // Scope algebra: exclude always dominates include; empty include admits all non-excluded.
        let inc_len = rng.usize(5);
        let exc_len = rng.usize(5);
        let pool = [
            "*.example.com",
            "api.example.com",
            "log-*.example.com",
            "*.example.org",
            "[::1]",
            &dom,
        ];
        let include: Vec<String> = (0..inc_len)
            .map(|_| (*rng.choose(&pool)).to_string())
            .collect();
        let exclude: Vec<String> = (0..exc_len)
            .map(|_| (*rng.choose(&pool)).to_string())
            .collect();

        let in_scope = is_host_in_scope(&dom, &include, &exclude);
        let excluded = exclude.iter().any(|p| host_matches_pattern(&dom, p));
        let included = include.is_empty() || include.iter().any(|p| host_matches_pattern(&dom, p));
        assert_eq!(in_scope, included && !excluded);
        if excluded {
            assert!(!in_scope, "exclude must dominate include");
        }
    }

    // Pathological backtracking glob must stay linear-time.
    let hostile_host = format!("{}.example.com", "a".repeat(200));
    let hostile_pat = format!("{}b.example.com", "*a".repeat(40));
    assert!(!host_matches_pattern(&hostile_host, &hostile_pat));
}

// ---------------------------------------------------------------------------
// Family 2: UpstreamProxy credential fidelity & fail-closed loop refusal
// ---------------------------------------------------------------------------

#[test]
fn prop_upstream_proxy_validation_credentials_and_bypass_parity() {
    let mut rng = Rng::from_env(2);
    let cases = prop_cases(128);

    for _ in 0..cases {
        // Inline credentials, unsupported schemes, fragments, queries, or whitespace in URL
        // must always be rejected by validate().
        let bad_urls = [
            "http://user:pass@proxy.example.com:3128",
            "https://proxy.example.com:3128",
            "ftp://proxy.example.com:21",
            "http://proxy.example.com:3128/path",
            "http://proxy.example.com:3128?q=1",
            "http://proxy.example.com:3128#frag",
            "http://proxy.example.com:3128 ",
        ];
        let bad_proxy = UpstreamProxy {
            enabled: true,
            url: (*rng.choose(&bad_urls)).to_string(),
            username: String::new(),
            password: String::new(),
            bypass_hosts: Vec::new(),
            connect_elsewhere: Vec::new(),
            own_listeners: Default::default(),
            blocks_outside: None,
        };
        assert!(
            bad_proxy.validate().is_err(),
            "malformed upstream proxy URL {:?} must fail validation",
            bad_proxy.url
        );

        // External proxy URLs with arbitrary percent-like credentials must validate and
        // build a reqwest Client cleanly (escaping '%' before setting URL userinfo).
        let scheme = *rng.choose(&["http", "socks5", "socks5h"]);
        let user = format!("u%2F{}%3A{}", rng.ascii_token(1, 6), rng.usize(99));
        let pass = format!("p%40{}%25{}", rng.ascii_token(1, 6), rng.usize(99));
        let proxy = UpstreamProxy {
            enabled: true,
            url: format!("{scheme}://proxy.example.com:3128"),
            username: user,
            password: pass,
            bypass_hosts: vec!["*.internal.example.com".into(), "[::1]".into()],
            connect_elsewhere: Vec::new(),
            own_listeners: Default::default(),
            blocks_outside: None,
        };
        proxy
            .validate()
            .expect("valid external upstream proxy with percent-like credentials should validate");
        let _ = proxy
            .apply(reqwest::Client::builder())
            .expect("apply() must handle percent-like credentials cleanly");
        assert!(proxy.bypasses("svc.internal.example.com"));
        assert!(proxy.bypasses("0:0:0:0:0:0:0:1"));
        assert!(!proxy.bypasses("api.example.com"));
    }

    // Fail-closed own-listener loop refusal across percent-encoded loopback
    // and IPv6-mapped representations (the exact parser-differential bug fixed
    // in refuse_own_listener).
    let data_dir = std::env::temp_dir().join(format!("sniper-prop-upstream-{}", Uuid::new_v4()));
    let proxy_port = 18971u16;
    let state = AppState::new(AppConfig {
        proxy_addr: format!("127.0.0.1:{proxy_port}").parse().unwrap(),
        ui_addr: "127.0.0.1:0".parse().unwrap(),
        max_entries: 16,
        max_transaction_entries: 16,
        body_preview_bytes: 1024,
        data_dir: data_dir.clone(),
    })
    .unwrap();
    let own = state.own_listeners().clone();
    let pct_encode_some = |raw: &str, rng: &mut Rng| -> String {
        let mut out = String::new();
        let mut encoded_any = false;
        for byte in raw.bytes() {
            if byte != b'.' && byte != b':' && byte != b'[' && byte != b']' && rng.bool() {
                out.push_str(&format!("%{byte:02X}"));
                encoded_any = true;
            } else {
                out.push(byte as char);
            }
        }
        if !encoded_any {
            if let Some(first) = raw.bytes().next() {
                return format!("%{first:02X}{}", &raw[1..]);
            }
        }
        out
    };
    for _ in 0..cases {
        let scheme = *rng.choose(&["http", "socks5", "socks5h"]);
        let host = match rng.usize(5) {
            0 => pct_encode_some("127.0.0.1", &mut rng),
            1 => pct_encode_some("localhost", &mut rng),
            2 => "127.0.0.1".to_string(),
            3 => "[::ffff:127.0.0.1]".to_string(),
            _ => "0x7f.0.0.1".to_string(),
        };
        let loop_proxy = UpstreamProxy {
            enabled: true,
            url: format!("{scheme}://{host}:{proxy_port}"),
            username: String::new(),
            password: String::new(),
            bypass_hosts: Vec::new(),
            connect_elsewhere: Vec::new(),
            own_listeners: own.clone(),
            blocks_outside: None,
        };
        assert!(
            loop_proxy.apply(reqwest::Client::builder()).is_err(),
            "own-listener upstream proxy URL {:?} must be refused fail-closed",
            loop_proxy.url
        );
    }
    drop(state);
    let _ = std::fs::remove_dir_all(&data_dir);
}

// ---------------------------------------------------------------------------
// Family 3: Content-Encoding multi-member gzip & Match & Replace obs-text
// ---------------------------------------------------------------------------

#[tokio::test]
async fn prop_content_encoding_and_match_replace_invariants() {
    let mut rng = Rng::from_env(3);
    let cases = prop_cases(128);

    for _ in 0..cases {
        // Multi-member gzip response body must decode cleanly during Match & Replace
        // response body editing without corrupting output.
        let members = 1 + rng.usize(3);
        let mut expected = String::new();
        let mut encoded = Vec::new();
        for m in 0..members {
            let chunk = format!("chunk-{m}-NEEDLE-{}", rng.ascii_token(2, 16));
            expected.push_str(&chunk);
            let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(chunk.as_bytes()).unwrap();
            encoded.extend_from_slice(&enc.finish().unwrap());
        }
        let mut gz_headers = HeaderMap::new();
        gz_headers.insert(
            HeaderName::from_static("content-encoding"),
            HeaderValue::from_static("gzip"),
        );
        let body_rule = MatchReplaceRule {
            id: Uuid::new_v4(),
            enabled: true,
            annotation_only_enabled: None,
            annotation_note: None,
            annotation_color: None,
            description: "replace needle".into(),
            scope: MatchReplaceScope::Response,
            target: MatchReplaceTarget::Body,
            search: "NEEDLE".into(),
            replace: "PATCHED".into(),
            regex: false,
            case_sensitive: true,
            host_pattern: String::new(),
            path_pattern: String::new(),
            script: None,
            used_in: None,
        };
        let gz_store = MatchReplaceStore::from_rules(vec![body_rule]);
        let gz_applied = gz_store
            .apply_response(gz_headers, Bytes::from(encoded))
            .await;
        assert_eq!(
            String::from_utf8_lossy(&gz_applied.body),
            expected.replace("NEEDLE", "PATCHED"),
            "multi-member gzip response must decode and replace every member"
        );
        assert!(
            !gz_applied.headers.contains_key("content-encoding"),
            "content-encoding must be stripped after replacing a compressed body"
        );

        // Raw obs-text header bytes (0x80..=0xFE) must survive edits to other headers.
        let obs_byte = 0x80u8 + (rng.usize(0x7f) as u8);
        let raw_obs = vec![b'v', b'-', obs_byte, b'-', b'x'];
        let mut resp_headers = HeaderMap::new();
        resp_headers.insert(
            HeaderName::from_static("x-obs"),
            HeaderValue::from_bytes(&raw_obs).unwrap(),
        );
        resp_headers.insert(
            HeaderName::from_static("x-edit"),
            HeaderValue::from_static("before"),
        );
        let hdr_rule = MatchReplaceRule {
            id: Uuid::new_v4(),
            enabled: true,
            annotation_only_enabled: None,
            annotation_note: None,
            annotation_color: None,
            description: "edit x-edit".into(),
            scope: MatchReplaceScope::Response,
            target: MatchReplaceTarget::HeaderValue,
            search: "before".into(),
            replace: "after".into(),
            regex: false,
            case_sensitive: true,
            host_pattern: String::new(),
            path_pattern: String::new(),
            script: None,
            used_in: None,
        };
        let store = MatchReplaceStore::from_rules(vec![hdr_rule]);
        let applied = store
            .apply_response(resp_headers, Bytes::from_static(b"ok"))
            .await;
        assert_eq!(
            applied.headers.get("x-obs").unwrap().as_bytes(),
            raw_obs.as_slice(),
            "untouched obs-text header bytes must survive modification of another header"
        );
        assert_eq!(applied.headers.get("x-edit").unwrap().as_bytes(), b"after");
    }
}

// ---------------------------------------------------------------------------
// Family 4: TransactionStore stateful model check (VecDeque + head_offset +
//           trim + delete + update + annotate + scope filter parity)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn prop_transaction_store_stateful_model_check() {
    let mut rng = Rng::from_env(4);
    let cap = 25usize;
    let temp_dir = std::env::temp_dir().join(format!("sniper-prop-store-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let (mut registry, mut session) = SessionRegistry::load_or_create(&temp_dir, cap, cap).unwrap();
    let session_id = session.id();
    // Reference model: oldest-to-newest list of (id, path, status, body, color_tag).
    // Supports duplicate IDs matching TransactionStore's newest-authoritative semantics.
    let mut model: Vec<(Uuid, String, u16, String, Option<String>)> = Vec::new();
    let mut seq = 0u64;

    for step in 0..prop_cases(240) {
        let op = rng.usize(12);
        if op < 5 || model.is_empty() {
            // Insert (occasionally reusing an existing UUID to stress duplicate-ID trimming/indexing)
            seq += 1;
            let host = *rng.choose(&[
                "api.example.com",
                "cdn.example.com",
                "other.example.org",
                "app.example.com",
            ]);
            let status = *rng.choose(&[200u16, 201, 302, 404, 500]);
            let body = format!("body-{step}-{}", rng.ascii_token(4, 16));
            let mut rec = sample_record(seq, host, status, "text/plain", body.clone());
            if !model.is_empty() && rng.usize(10) == 0 {
                rec.id = model[rng.usize(model.len())].0;
            }
            let id = rec.id;
            let path = rec.path.clone();
            session.store.insert(rec).await;
            model.push((id, path, status, body, None));
        } else if op < 7 {
            // Update existing record (updates newest authoritative row for that ID)
            let pick = rng.usize(model.len());
            let id = model[pick].0;
            let latest_idx = model.iter().rposition(|row| row.0 == id).unwrap();
            let new_body = format!("updated-{step}-{}", rng.ascii_token(3, 12));
            let new_status = *rng.choose(&[200u16, 204, 403, 502]);
            let nb = new_body.clone();
            let updated = session
                .store
                .update_record(id, move |r| {
                    r.status = Some(new_status);
                    if let Some(resp) = r.response.as_mut() {
                        resp.body_preview = nb;
                    }
                })
                .await;
            assert!(updated.is_some());
            model[latest_idx].2 = new_status;
            model[latest_idx].3 = new_body;
        } else if op < 9 {
            // Annotate (updates newest authoritative row for that ID)
            let pick = rng.usize(model.len());
            let id = model[pick].0;
            let latest_idx = model.iter().rposition(|row| row.0 == id).unwrap();
            let color = Some((*rng.choose(&["red", "green", "blue"])).to_string());
            let res = session
                .store
                .update_annotations(id, Some(color.clone()), None)
                .await;
            assert!(res.is_some());
            model[latest_idx].4 = color;
        } else if op < 10 {
            // Delete 1..=3 records by ID (removes all rows matching those IDs)
            let count = (1 + rng.usize(3)).min(model.len());
            let mut ids = Vec::with_capacity(count);
            for _ in 0..count {
                let idx = rng.usize(model.len());
                ids.push(model[idx].0);
            }
            let unique_ids: std::collections::HashSet<Uuid> = ids.iter().copied().collect();
            model.retain(|row| !unique_ids.contains(&row.0));
            let removed = session.store.delete_ids(&ids).await.unwrap();
            assert_eq!(removed, unique_ids.len());
        } else {
            // Persist snapshot (rewrites transactions.ndjson, updates BodyLocators)
            // and periodically reload the session from disk across a simulated restart.
            session.persist().await.unwrap();
            if rng.bool() {
                drop(session);
                drop(registry);
                let reloaded = SessionRegistry::load_or_create(&temp_dir, cap, cap).unwrap();
                registry = reloaded.0;
                session = reloaded.1;
                assert_eq!(session.id(), session_id);
            }
        }

        // Verify full store parity (including on-disk BodyLocator body reads!) after every step.
        assert_eq!(session.store.len().await, model.len());
        let mut checked_ids = std::collections::HashSet::new();
        for (id, path, status, body, color) in model.iter().rev() {
            if !checked_ids.insert(*id) {
                continue;
            }
            let got = session
                .store
                .get(*id)
                .await
                .expect("every retained model ID must resolve via store.get");
            assert_eq!(got.id, *id);
            assert_eq!(got.path, *path);
            assert_eq!(got.status, Some(*status));
            assert_eq!(got.response.as_ref().unwrap().body_preview, *body);
            assert_eq!(got.color_tag, *color);
        }
    }

    // Verify list_page scope filtering + partial sort window matches full sort
    // across randomized sort keys, directions, limits, and offsets.
    for sort_key in ["time", "status", "host", "path", "method", "size"] {
        for sort_dir in ["asc", "desc"] {
            let offset = rng.usize(6);
            let limit = 1 + rng.usize(7);
            let filters = ListFilters {
                in_scope_only: true,
                scope_patterns: vec!["*.example.com".into()],
                excluded_scope_patterns: vec!["cdn.example.com".into()],
                sort_key: Some(sort_key.into()),
                sort_direction: Some(sort_dir.into()),
                limit: Some(limit),
                offset: Some(offset),
                ..ListFilters::default()
            };
            let page = session.store.list_page(&filters).await;
            let full = session
                .store
                .list_page(&ListFilters {
                    limit: Some(0),
                    offset: Some(0),
                    ..filters.clone()
                })
                .await;
            let expected: Vec<u64> = full
                .items
                .iter()
                .skip(offset)
                .take(limit)
                .map(|s| s.sequence)
                .collect();
            let actual: Vec<u64> = page.items.iter().map(|s| s.sequence).collect();
            assert_eq!(
                actual, expected,
                "partial sort window disagreed with full sort for key={sort_key} dir={sort_dir} offset={offset} limit={limit}"
            );
        }
    }
    drop(session);
    drop(registry);

    // Part B: Bounded-cap TransactionStore stress test for `VecDeque` + `head_offset`
    // trimming with duplicate UUIDs, updates, annotations, and deletes.
    let bounded_dir = temp_dir.join("bounded");
    std::fs::create_dir_all(&bounded_dir).unwrap();
    let bounded = TransactionStore::from_records_with_journal(
        Vec::new(),
        bounded_dir.join("transactions.journal"),
        Some(cap),
    );
    let mut bounded_model: Vec<(Uuid, String, u16)> = Vec::new();
    for step in 0..prop_cases(200) {
        seq += 1;
        let body = format!("b-{step}");
        let mut rec = sample_record(seq, "api.example.com", 200, "text/plain", body.clone());
        if !bounded_model.is_empty() && rng.usize(6) == 0 {
            rec.id = bounded_model[rng.usize(bounded_model.len())].0;
        }
        let id = rec.id;
        bounded.insert(rec).await;
        bounded_model.push((id, body, 200));
        if bounded_model.len() > cap {
            let overflow = bounded_model.len() - cap;
            bounded_model.drain(0..overflow);
        }
        assert_eq!(bounded.len().await, bounded_model.len());
        let mut seen = std::collections::HashSet::new();
        for (mid, mbody, _) in bounded_model.iter().rev() {
            if !seen.insert(*mid) {
                continue;
            }
            let got = bounded
                .get(*mid)
                .await
                .expect("bounded store id must resolve");
            assert_eq!(got.response.as_ref().unwrap().body_preview, *mbody);
        }
    }
    drop(bounded);
    let _ = std::fs::remove_dir_all(&temp_dir);
}

// ---------------------------------------------------------------------------
// Family 5: Workspace optimistic concurrency & anti-wipe invariants
// ---------------------------------------------------------------------------

#[tokio::test]
async fn prop_workspace_concurrency_and_anti_wipe() {
    let mut rng = Rng::from_env(5);
    let cases = prop_cases(256);

    for _ in 0..cases {
        let cur_rev = rng.next_u64() % 10;
        let cur_has_tabs = rng.bool();
        let cur_tseq = if cur_has_tabs { rng.usize(5) } else { 0 };
        let cur_has_fuzzer = rng.bool();

        let mut current = WorkspaceStateSnapshot::default();
        current.revision = cur_rev;
        current.client_id = Some("client-a".into());
        current.client_version = 5;
        current.replay = ReplayWorkspaceState {
            tabs: if cur_has_tabs {
                vec![ReplayTabState::default()]
            } else {
                Vec::new()
            },
            tab_sequence: cur_tseq,
            ..ReplayWorkspaceState::default()
        };
        if cur_has_fuzzer {
            current.fuzzer = FuzzerWorkspaceState {
                request_text: "GET /§1§ HTTP/1.1\r\nHost: example.com\r\n\r\n".into(),
                ..FuzzerWorkspaceState::default()
            };
        }

        // Unloaded stale reset must NEVER replace stored tabs or live Fuzzer state.
        let unloaded = WorkspaceStateSnapshot {
            revision: cur_rev.wrapping_add(1),
            client_id: Some("client-a".into()),
            client_version: 99,
            ..WorkspaceStateSnapshot::default()
        };
        if cur_has_tabs || cur_has_fuzzer {
            assert!(
                !can_replace_snapshot(&unloaded, &current),
                "unloaded reset must never wipe stored replay tabs or live Fuzzer state"
            );
        }

        // Deliberate close-all at matching revision MUST succeed (even legacy tab_sequence == 0).
        let close_all = WorkspaceStateSnapshot {
            revision: cur_rev,
            client_id: Some("client-b".into()),
            client_version: 1,
            replay: ReplayWorkspaceState {
                tabs: Vec::new(),
                tab_sequence: cur_tseq,
                ..ReplayWorkspaceState::default()
            },
            fuzzer: current.fuzzer.clone(),
            ..WorkspaceStateSnapshot::default()
        };
        assert!(
            can_replace_snapshot(&close_all, &current),
            "deliberate close-all at matching revision must succeed"
        );

        // Loaded same-client keepalive close-all (tab_sequence > 0, stale rev,
        // higher client_version) must also succeed without a spurious 409.
        if cur_tseq > 0 {
            let keepalive_close = WorkspaceStateSnapshot {
                revision: cur_rev.wrapping_add(1),
                client_id: Some("client-a".into()),
                client_version: 6,
                replay: ReplayWorkspaceState {
                    tabs: Vec::new(),
                    tab_sequence: cur_tseq,
                    ..ReplayWorkspaceState::default()
                },
                fuzzer: current.fuzzer.clone(),
                ..WorkspaceStateSnapshot::default()
            };
            assert!(
                can_replace_snapshot(&keepalive_close, &current),
                "loaded same-client keepalive close-all must succeed"
            );
        }
    }

    // Revision u64::MAX must never silently saturate on replace_snapshot_checked.
    let mut maxed = WorkspaceStateSnapshot::default();
    maxed.revision = u64::MAX;
    let store = WorkspaceStateStore::from_snapshot(maxed.clone());
    assert!(
        store.replace_snapshot_checked(maxed).await.is_err(),
        "revision exhaustion at u64::MAX must refuse instead of saturating"
    );
}

// ---------------------------------------------------------------------------
// Family 6: Vulndata SemVer strict weak order & partial-version monotonicity
// ---------------------------------------------------------------------------

#[test]
fn prop_vulndata_semver_strict_weak_order_and_partial_soundness() {
    let mut rng = Rng::from_env(6);
    let cases = prop_cases(256);

    let gen_prerelease = |rng: &mut Rng| -> String {
        let kind = rng.usize(4);
        match kind {
            0 => String::new(),
            1 => {
                // Adversarial huge numeric prerelease with leading zeros (formerly caused cycles!)
                let zeros = "0".repeat(rng.usize(45));
                let tail = rng.usize(1000);
                format!("-{zeros}{tail}")
            }
            2 => format!("-{}{}", rng.choose(&["alpha", "beta", "rc"]), rng.usize(5)),
            _ => {
                // > u128::MAX digit string
                let digits = format!("4{}", "0".repeat(38 + rng.usize(5)));
                format!("-{digits}")
            }
        }
    };

    let gen_version = |rng: &mut Rng| -> Version {
        let maj = rng.usize(4);
        let min = rng.usize(4);
        let pat = rng.usize(4);
        let pre = gen_prerelease(rng);
        Version::parse(&format!("{maj}.{min}.{pat}{pre}")).unwrap()
    };

    for _ in 0..cases {
        let a = gen_version(&mut rng);
        let b = gen_version(&mut rng);
        let c = gen_version(&mut rng);

        // Irreflexivity: !(a < a)
        assert_eq!(below(&a, &a), Some(false), "below({a:?}, {a:?}) != false");

        // Asymmetry: a < b => !(b < a)
        let ab = below(&a, &b).unwrap();
        let ba = below(&b, &a).unwrap();
        assert!(!(ab && ba), "asymmetry violated for {a:?} and {b:?}");

        // Transitivity: a < b && b < c => a < c
        let bc = below(&b, &c).unwrap();
        let ac = below(&a, &c).unwrap();
        if ab && bc {
            assert!(
                ac,
                "transitivity violated: {a:?} < {b:?} < {c:?} but !({a:?} < {c:?})"
            );
        }

        // Exact equivalence with at_or_above: below(a, b) == !at_or_above(a, b)
        assert_eq!(Some(!ab), at_or_above(&a, &b));

        // Partial version soundness (both release AND prerelease partial versions!):
        // whenever `below(partial, bound) == Some(decided)`, every concrete extension
        // `maj.min.ext` (carrying the same prerelease) must agree with `decided`.
        let pmaj = rng.usize(4);
        let pmin = rng.usize(4);
        let ppre = gen_prerelease(&mut rng);
        let partial = Version::parse(&format!("{pmaj}.{pmin}{ppre}")).unwrap();
        if let Some(decided) = below(&partial, &b) {
            for ext in [0u32, 1, 5, 99] {
                let concrete = Version::parse(&format!("{pmaj}.{pmin}.{ext}{ppre}")).unwrap();
                assert_eq!(
                    below(&concrete, &b),
                    Some(decided),
                    "partial decision for {partial:?} vs {b:?} disagreed with concrete {concrete:?}"
                );
            }
        }
        let _ = in_range(&a, Some(&b), &c);
    }

    // Partial prerelease conservatism: `3.5.0-alpha` vs `3.5.0.0` (and `1.2-beta` vs `1.2.0`)
    // must return `None` because concrete extensions disagree (`3.5.0.0-alpha < 3.5.0.0`,
    // whereas `3.5.0.1-alpha > 3.5.0.0`).
    let alpha = Version::parse("3.5.0-alpha").unwrap();
    let four_seg = Version::parse("3.5.0.0").unwrap();
    assert_eq!(below(&alpha, &four_seg), None);
    assert_eq!(
        below(
            &Version::parse("1.2-beta").unwrap(),
            &Version::parse("1.2.0").unwrap()
        ),
        None
    );
}

// ---------------------------------------------------------------------------
// Family 7: Templates Go-regex, untrusted DSL/jq panic-freedom, and
//           PassiveSet == brute-force differential equivalence
// ---------------------------------------------------------------------------

#[test]
fn prop_templates_untrusted_panic_freedom_and_passive_set_equivalence() {
    let mut rng = Rng::from_env(7);
    let cases = prop_cases(200);

    // 1. Go regex translator, DSL compiler/eval, and jq compiler/extract must never panic.
    for _ in 0..cases {
        let raw = rng.arbitrary_utf8(48);
        let _ = dsl::go_regex(&raw);
        let _ = dsl::go_regex_with_case(&raw, true);
        let _ = Expr::compile(&raw, Allow::default());
        let _ = JqQuery::compile(&raw);
    }

    // Deeply nested DSL/jq expressions must fail gracefully instead of overflowing the stack.
    let deep_dsl = format!("{}true{}", "(".repeat(200), ")".repeat(200));
    assert!(Expr::compile(&deep_dsl, Allow::default()).is_err());
    let deep_jq = format!("{}.a{}", "(".repeat(200), ")".repeat(200));
    assert!(JqQuery::compile(&deep_jq).is_err());

    // 2. PassiveSet::scan == brute-force evaluation across mixed Word/Regex/Status/DSL templates.
    let mut templates: Vec<Arc<CompiledTemplate>> = Vec::new();
    let sample_bodies = [
        "alpha beta gamma",
        "ALPHA only",
        "exact favicon payload 1",
        "한글 페이지 with Token-42",
        "Welcome to \u{212a}ibana and OPEN AP\u{0130} with To\u{212a}en-42",
        "HIT FIRST=1 SECOND=2 THIRD=3",
        "",
    ];
    let hash0 = dsl::mmh3_base64_py(sample_bodies[2].as_bytes()).unwrap();
    let sources = [
        "id: p-word-and\ninfo: {}\nhttp:\n  - method: GET\n    path: ['{{BaseURL}}']\n    matchers-condition: and\n    matchers:\n      - type: status\n        status: [200]\n      - type: word\n        words: ['alpha', 'beta']\n        condition: and\n".to_string(),
        "id: p-dsl-tolower\ninfo: {}\nhttp:\n  - method: GET\n    path: ['{{BaseURL}}']\n    matchers:\n      - type: dsl\n        dsl:\n          - \"status_code == 200 && contains(tolower(body), 'token-42')\"\n".to_string(),
        "id: p-dsl-tolower-unicode\ninfo: {}\nhttp:\n  - method: GET\n    path: ['{{BaseURL}}']\n    matchers:\n      - type: dsl\n        dsl:\n          - \"contains(tolower(body), 'kibana') || contains(tolower(body), 'api') || contains_any(tolower(all_headers), 'kong', 'zzz')\"\n".to_string(),
        format!(
            "id: p-dsl-mmh3\ninfo: {{}}\nhttp:\n  - method: GET\n    path: ['{{{{BaseURL}}}}']\n    matchers:\n      - type: dsl\n        dsl:\n          - \"status_code == 200 && mmh3(base64_py(body)) == '{hash0}'\"\n"
        ),
        "id: p-dsl-or\ninfo: {}\nhttp:\n  - method: GET\n    path: ['{{BaseURL}}']\n    matchers:\n      - type: dsl\n        dsl:\n          - \"contains(body, 'gamma') || contains(header, 'X-Special')\"\n".to_string(),
        "id: p-status-only\ninfo: {}\nhttp:\n  - method: GET\n    path: ['{{BaseURL}}']\n    matchers:\n      - type: status\n        status: [404, 500]\n".to_string(),
        "id: p-extract-order\ninfo: {}\nhttp:\n  - method: GET\n    path: ['{{BaseURL}}']\n    matchers:\n      - type: word\n        words: ['HIT']\n    extractors:\n      - type: regex\n        regex: ['FIRST=[0-9]+']\n      - type: regex\n        name: mid\n        regex: ['SECOND=[0-9]+']\n      - type: regex\n        regex: ['THIRD=[0-9]+']\n".to_string(),
    ];
    for src in &sources {
        let parsed = parse_template(src).unwrap();
        let classified = classify(&parsed);
        assert!(classified.passive.is_some());
        templates.push(Arc::new(compile_passive(&parsed, &classified).unwrap()));
    }
    let set = PassiveSet::new(templates.clone());
    assert_eq!(
        set.always_evaluated(),
        0,
        "all 7 DSL/Word/Status templates must be prefiltered"
    );

    for i in 0..cases {
        let status = *rng.choose(&[200u16, 201, 404, 500]);
        let body = if rng.bool() {
            (*rng.choose(&sample_bodies)).to_string()
        } else {
            rng.arbitrary_utf8(40)
        };
        let mut rec = sample_record(i as u64, "app.example.com", status, "text/html", body);
        if rng.bool() {
            rec.response.as_mut().unwrap().headers.push(HeaderRecord {
                name: "X-Special".into(),
                value: "yes".into(),
            });
        }
        if rng.bool() {
            rec.response.as_mut().unwrap().headers.push(HeaderRecord {
                name: "Server".into(),
                value: (*rng.choose(&["\u{212a}ong/3.4", "nginx", "AP\u{0130}-gw"])).into(),
            });
        }
        let view = ResponseView::from_record(&rec, UrlVars::of_record(&rec).unwrap(), 1024 * 1024)
            .unwrap();
        let fast: Vec<(String, _)> = set
            .scan(&view)
            .into_iter()
            .map(|(t, m)| (t.info.id.clone(), m))
            .collect();
        let brute: Vec<(String, _)> = templates
            .iter()
            .flat_map(|t| {
                t.evaluate(&view)
                    .into_iter()
                    .map(|m| (t.info.id.clone(), m))
            })
            .collect();
        assert_eq!(fast, brute, "PassiveSet must exactly match full scan");
    }
}

// ---------------------------------------------------------------------------
// Family 8: Passive scanner panic-freedom & original_response isolation
// ---------------------------------------------------------------------------

#[test]
fn prop_scanner_panic_freedom_and_original_response_isolation() {
    let mut rng = Rng::from_env(8);
    let config = ScannerConfig::default();

    for i in 0..prop_cases(128) {
        let body = rng.arbitrary_utf8(200);
        let ct = *rng.choose(&[
            "application/json",
            "text/html; charset=utf-8",
            "application/javascript",
            "text/plain",
            "application/xml",
        ]);
        let status = *rng.choose(&[200u16, 302, 400, 404, 500]);
        let mut rec = sample_record(i as u64, "app.example.com", status, ct, body);
        // Inject arbitrary headers/cookies (including 2-digit cookie years and malformed CSP/JWT).
        let cookie_val = format!(
            "sid={}; Expires=Thu, 01-Jan-29 00:00:00 GMT",
            rng.ascii_token(4, 12)
        );
        rec.response.as_mut().unwrap().headers.push(HeaderRecord {
            name: "Set-Cookie".into(),
            value: cookie_val,
        });
        let _ = scan_transaction(&rec, &config);
    }

    // Original response & original status isolation: local intercept/M&R edits must not
    // cause false findings when the upstream sent a clean 200 JSON response.
    let mut rec = sample_record(
        1,
        "app.example.com",
        500,
        "text/plain",
        "You have an error in your SQL syntax; MySQL".into(),
    );
    rec.original_status = Some(200);
    rec.original_response = Some(MessageRecord {
        headers: vec![HeaderRecord {
            name: "Content-Type".into(),
            value: "application/json".into(),
        }],
        body_preview: r#"{"ok":true}"#.into(),
        body_encoding: BodyEncoding::Utf8,
        body_size: 11,
        decoded_body_size: None,
        content_decoded: false,
        preview_truncated: false,
        content_type: Some("application/json".into()),
    });
    let findings = scan_transaction(&rec, &config);
    assert!(
        findings.is_empty(),
        "local response edit must not produce SQL/error findings against clean original_response: {findings:?}"
    );
    let view =
        ResponseView::from_record(&rec, UrlVars::of_record(&rec).unwrap(), 1024 * 1024).unwrap();
    let status_200_parsed = parse_template(
        "id: orig-status\ninfo: {}\nhttp:\n  - method: GET\n    path: ['{{BaseURL}}']\n    matchers:\n      - type: status\n        status: [200]\n",
    )
    .unwrap();
    let status_200_class = classify(&status_200_parsed);
    let status_200_tpl = compile_passive(&status_200_parsed, &status_200_class).unwrap();
    assert_eq!(
        status_200_tpl.evaluate(&view).len(),
        1,
        "ResponseView::from_record must expose original_status when response was locally edited"
    );
}

// ---------------------------------------------------------------------------
// Family 9: Fuzzer binary body positions & Service Map OpenAPI path idempotence
// ---------------------------------------------------------------------------

#[test]
fn prop_fuzzer_binary_positions_and_openapi_operation_path() {
    let mut rng = Rng::from_env(9);

    for _ in 0..prop_cases(256) {
        // Binary fuzzer body round-trip across random 0..=4 marker spans.
        let segments = 1 + rng.usize(4);
        let mut expected_raw = Vec::new();
        let mut marked = String::new();
        for seg in 0..segments {
            let chunk: Vec<u8> = (0..1 + rng.usize(24))
                .map(|_| (rng.next_u64() & 0xff) as u8)
                .collect();
            expected_raw.extend_from_slice(&chunk);
            let b64 = STANDARD.encode(&chunk);
            if seg % 2 == 1 {
                marked.push('§');
                marked.push_str(&b64);
                marked.push('§');
            } else {
                marked.push_str(&b64);
            }
        }
        let recovered = base64_body_originals(&marked)
            .expect("valid base64 segments with § markers must decode");
        assert_eq!(recovered, expected_raw);

        // OpenAPI operation_path must never panic, must escape literal '{'/'}' in raw
        // URL segments (preventing OpenAPI template-parameter forgery), and must collapse
        // dynamic numeric/UUID segments identically.
        let path = format!("/{}", rng.arbitrary_utf8(40));
        let p = operation_path(&path);
        assert!(
            p.starts_with('/'),
            "operation_path must always start with '/'"
        );
        let forged = format!("/v1/{{{}}}/items", rng.ascii_token(1, 8));
        let normalized_forged = operation_path(&forged);
        assert!(
            normalized_forged.contains("%7B") && normalized_forged.contains("%7D"),
            "literal braces in raw request path must be percent-encoded: {normalized_forged:?}"
        );
        let n1 = 1 + rng.usize(999_999);
        let n2 = 1 + rng.usize(999_999);
        assert_eq!(
            operation_path(&format!("/users/{n1}/orders/{}", Uuid::new_v4())),
            operation_path(&format!("/users/{n2}/orders/{}", Uuid::new_v4())),
        );
    }

    // Smoke-check IPv6 localhost normalization parity for Rust side.
    let v6_lo = IpAddr::V6(Ipv6Addr::LOCALHOST).to_string();
    assert_eq!(normalize_host_for_matching("[0:0:0:0:0:0:0:1]:443"), v6_lo);
}
