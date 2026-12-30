//! The map takes what a row says once and keeps it (`MapParts`). Each read here is
//! compared with one that has nothing kept: the capped read, which takes all of it
//! from the rows each time.
use super::*;
use crate::{
    service_map::{build_bounded, ServiceMap},
    service_map_technology::CatalogVersion,
};
use rand::{prelude::SliceRandom, rngs::StdRng, Rng, SeedableRng};

const SESSION: Uuid = Uuid::from_u128(77);

type Question = (
    CatalogVersion,
    ListFilters,
    bool,
    Option<String>,
    Vec<String>,
    Vec<String>,
);

fn pick<T: Clone>(any: &mut StdRng, of: &[T]) -> T {
    of.choose(any).unwrap().clone()
}

fn message(headers: Vec<(&str, String)>, body: &str) -> MessageRecord {
    let mut map = http::HeaderMap::new();
    for (name, value) in headers {
        map.append(
            http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
    }
    MessageRecord::from_headers_and_body(&map, body.as_bytes(), 1 << 20)
}

/// A row of a few sites, so that rows share some of what they say and not all.
fn row(any: &mut StdRng) -> TransactionRecord {
    let hosts = [
        "app.example.com",
        "api.example.com:8443",
        "cdn.example.com",
        "[::1]:9443",
        "other.example.com",
        "bad host",
    ];
    let number = any.gen_range(0..40);
    let (path, kind, body) = match any.gen_range(0..7) {
        0 => ("/".into(), "text/html", "<html><script src=\"/jquery-3.5.1.min.js\"></script><meta name=\"generator\" content=\"WordPress 6.4.2\"></html>".to_string()),
        1 => (format!("/static/{number}/app.js?v={number}"), "application/javascript", format!("/*! jQuery v3.{}.1 | (c) */", number % 6)),
        2 => (format!("/api/items/{number}?page=2"), "application/json", "{\"a\":1}".into()),
        3 => ("/favicon.ico".into(), "image/png", "icon".into()),
        4 => (format!("/orders/{{id}}/{number}"), "text/html; charset=utf-8", "<p>".into()),
        5 => (format!("/v2/{number}#part"), "not a type", String::new()),
        _ => ("/login".into(), "text/html", "<html>".into()),
    };
    let mut asked = vec![(
        "user-agent",
        pick(any, &["Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36", "curl/8.7.1"]).to_string(),
    )];
    if any.gen_bool(0.6) {
        asked.push(("referer", format!("https://{}/", pick(any, &hosts[..3]))));
    }
    if any.gen_bool(0.3) {
        asked.push(("origin", "https://app.example.com".into()));
    }
    if any.gen_bool(0.3) {
        asked.push(("authorization", pick(any, &["Bearer a", "Basic b"]).into()));
    }
    if any.gen_bool(0.2) {
        asked.push(("cookie", format!("sid{number}=1; JSESSIONID=2")));
    }
    let mut answered = vec![("content-type", kind.to_string())];
    if any.gen_bool(0.5) {
        let server = [
            "nginx/1.28.0",
            "Apache/2.4.62 (Unix)",
            "made-up/7",
            "gunicorn/21.2.0",
        ];
        answered.push(("server", pick(any, &server).into()));
    }
    if any.gen_bool(0.2) {
        answered.push(("set-cookie", format!("c{number}=1; Path=/")));
        answered.push(("x-made-up", number.to_string()));
    }
    if any.gen_bool(0.3) {
        answered.push((
            "access-control-allow-origin",
            pick(any, &["*", "https://app.example.com"]).into(),
        ));
        answered.push(("access-control-allow-credentials", "true".into()));
    }
    let status = pick(any, &[200, 200, 200, 302, 404, 500]);
    if status == 302 {
        answered.push((
            "location",
            format!("https://app.example.com/next/{number}?q=1"),
        ));
    }
    let answer = any.gen_bool(0.9).then(|| message(answered, &body));
    let mut row = TransactionRecord::http(
        chrono::DateTime::from_timestamp(1_760_000_000 + any.gen_range(0..90_000), 0).unwrap(),
        pick(any, &["GET", "GET", "GET", "POST", "CONNECT"]).into(),
        pick(any, &["https", "https", "http", "ftp"]).into(),
        pick(any, &hosts).into(),
        path,
        answer.is_some().then_some(status),
        1,
        message(asked, ""),
        answer,
        vec![],
        None,
        None,
    );
    row.client_address = pick(any, &[None, "127.0.0.1".parse().ok(), "::1".parse().ok()]);
    row
}

/// Rows as a session's files give them: the newest first, each with its number.
fn rows(any: &mut StdRng, count: u64) -> Vec<TransactionRecord> {
    let numbered = |sequence| TransactionRecord {
        sequence,
        ..row(any)
    };
    (1..=count).rev().map(numbered).collect()
}

fn question(any: &mut StdRng) -> Question {
    let list = |all: &[&str]| all.iter().map(|it| it.to_string()).collect::<Vec<_>>();
    let mut filters = ListFilters::default();
    match any.gen_range(0..8) {
        0 => filters.status_classes = Some(list(&["success", "redirect"])),
        1 => filters.mime_types = Some(list(&["html", "script"])),
        2 => filters.only_notes = true,
        3 => filters.hidden_extensions = list(&["js", "ico"]),
        4 => filters.hide_without_responses = true,
        5 => filters.advanced_search = Some("nginx".into()),
        _ => {}
    }
    let (include, exclude) = pick(
        any,
        &[
            (vec![], vec![]),
            (list(&["app.example.com"]), vec![]),
            (list(&["*.example.com"]), list(&["cdn.example.com"])),
        ],
    );
    let origins = [
        "https://app.example.com",
        "http://[::1]:9443",
        "https://nobody.example.com",
    ];
    (
        pick(
            any,
            &[CatalogVersion::V2, CatalogVersion::V2, CatalogVersion::V1],
        ),
        filters,
        any.gen_bool(0.4),
        any.gen_bool(0.3).then(|| pick(any, &origins).to_string()),
        include,
        exclude,
    )
}

/// What the map of the session says, without what every read has of its own.
fn answers(store: &TransactionStore, asked: &Question) -> [ServiceMap; 3] {
    let (catalog, filters, only, origin, include, exclude) = asked;
    let kept = || {
        let origin = origin.clone();
        let read = store.service_map_all_rows_blocking(
            SESSION, *catalog, filters, *only, origin, include, exclude,
        );
        let (map, read) = read.unwrap();
        assert!(read, "every body was read");
        map
    };
    let maps = [kept(), kept()];
    let most = maps[0].snapshot.limits.max_records;
    let (rows, _) =
        store.service_map_snapshot_blocking_for_catalog(SESSION, most, *catalog, filters);
    let anew = build_bounded(SESSION, rows, most, *only, origin.clone(), include, exclude);
    let [first, second] = maps;
    [first, second, anew.unwrap()].map(|mut map| {
        map.snapshot.id = Uuid::nil();
        map.snapshot.captured_at = Default::default();
        map
    })
}

/// A body that is read now adds its row to the samples behind the others.
fn without_samples(map: &ServiceMap) -> String {
    fn clear(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(all) => {
                all.remove("evidence");
                all.values_mut().for_each(clear);
            }
            serde_json::Value::Array(all) => all.iter_mut().for_each(clear),
            _ => {}
        }
    }
    let mut value = serde_json::to_value(map).unwrap();
    clear(&mut value);
    value.to_string()
}

fn assert_same(kept: &str, anew: &str, when: &str) {
    if kept != anew {
        let same = kept.bytes().zip(anew.bytes()).take_while(|(a, b)| a == b);
        let from = same.count().saturating_sub(120);
        let near = |text: &str| {
            String::from_utf8_lossy(&text.as_bytes()[from..])
                .chars()
                .take(300)
                .collect::<String>()
        };
        panic!("{when}\nkept {}\nanew {}", near(kept), near(anew));
    }
}

/// Writes the rows and their bodies as a save of the session does.
async fn save(store: &Arc<TransactionStore>, dir: &Path) {
    let snapshot = store.snapshot_for_persistence(None).await.unwrap();
    let staged = dir.join("staged");
    fs::create_dir_all(&staged).unwrap();
    // The newest last: of two rows with one ID, that one's line counts.
    let mut records: Vec<_> = snapshot.iter().map(|(row, _)| row.clone()).collect();
    records.reverse();
    let locators =
        crate::session::write_transactions_file_for_test_returning_locators(&staged, &records)
            .unwrap();
    let (from, to) = (
        staged.join("transactions.ndjson"),
        dir.join("transactions.ndjson"),
    );
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || {
        store.publish_persistence_snapshot(&snapshot, locators, || {
            crate::platform::rename(&from, &to)
        })
    })
    .await
    .unwrap()
    .unwrap();
}

/// One change of the history, as a capture, an edit, a delete or a save makes it.
async fn change(any: &mut StdRng, store: &Arc<TransactionStore>, dir: &Path) -> &'static str {
    let ids: Vec<Uuid> = store
        .inner
        .read()
        .await
        .entries
        .iter()
        .map(|it| it.id)
        .collect();
    if ids.is_empty() || any.gen_bool(0.4) {
        for _ in 0..any.gen_range(1..30) {
            store.insert(row(any)).await;
        }
        return "insert";
    }
    let id = pick(any, &ids);
    match any.gen_range(0..7) {
        0 | 1 => {
            // An answer that comes later, or a row that a rule changed.
            let new = row(any);
            store
                .update_record(id, |old| {
                    old.status = new.status;
                    old.response = new.response;
                    old.request = new.request;
                    old.path = new.path;
                    old.host = new.host;
                })
                .await;
            "update"
        }
        2 => {
            let note = any.gen_bool(0.7).then(|| "note".to_string());
            store
                .update_annotations(id, Some(Some("red".into())), Some(note))
                .await
                .unwrap();
            "annotate"
        }
        3 => {
            let gone: Vec<_> = ids.choose_multiple(any, 5).copied().collect();
            store.delete_ids(&gone).await.unwrap();
            "delete"
        }
        4 => {
            let mut again = row(any);
            again.id = id;
            store.insert(again).await;
            "insert with an ID that is there"
        }
        5 if any.gen_bool(0.3) => {
            store.replace_all(rows(any, 60)).await;
            "replace"
        }
        _ => {
            save(store, dir).await;
            "save"
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_map_of_kept_parts_is_the_map_of_a_read_from_nothing() {
    let (mut epochs, mut kept, mut rows_there, mut changes) = (0, 0, 0, Vec::new());
    for seed in 0..8 {
        let mut any = StdRng::seed_from_u64(seed);
        let dir = std::env::temp_dir().join(format!("sniper-map-parts-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let rows = rows(&mut any, 120);
        // Full, so that each row that comes in takes the oldest one out.
        let store = Arc::new(TransactionStore::from_records_with_journal(
            rows,
            dir.join("transactions.journal"),
            Some(160),
        ));
        for step in 0..40 {
            let what = change(&mut any, &store, &dir).await;
            let asked = question(&mut any);
            let reader = Arc::clone(&store);
            let when = format!("seed {seed}, step {step}, after {what}, {asked:?}");
            tokio::task::spawn_blocking(move || {
                let [first, second, anew] = answers(&reader, &asked);
                assert_same(&without_samples(&first), &without_samples(&anew), &when);
                let text = |map| serde_json::to_string(&map).unwrap();
                assert_same(&text(second), &text(anew), &when);
            })
            .await
            .unwrap();
            changes.push(what);
        }
        epochs += store.map_parts().epoch - 1;
        // A read of them all, to count those that found no room.
        let reader = Arc::clone(&store);
        let all = (
            CatalogVersion::V2,
            ListFilters::default(),
            false,
            None,
            vec![],
            vec![],
        );
        tokio::task::spawn_blocking(move || answers(&reader, &all))
            .await
            .unwrap();
        let inner = store.inner.read().await;
        let is_kept = |it: &&CachedSummary| store.map_parts().has(&it.map_numbers);
        kept += inner.summaries.iter().filter(is_kept).count();
        rows_there += inner.summaries.len();
        drop(inner);
        drop(store);
        fs::remove_dir_all(dir).unwrap();
    }
    // Rows were kept, and others found no room; the parts began anew on the way,
    // and each kind of change was made.
    assert!(
        kept > rows_there / 5 && kept < rows_there,
        "{kept} of {rows_there}"
    );
    assert!(epochs > 0);
    for what in [
        "insert",
        "update",
        "annotate",
        "delete",
        "insert with an ID that is there",
        "replace",
        "save",
    ] {
        assert!(changes.contains(&what), "{what}");
    }
}
