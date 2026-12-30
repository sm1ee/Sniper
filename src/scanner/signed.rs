//! What an answer hands out to be used without a sign-in: a signed link to
//! storage, and the policy of a form that uploads to it. An app gives them out
//! by design, so one counts for what it allows beyond that: a whole container
//! of Azure, a life of years, any name for a file.

use std::{collections::HashMap, sync::LazyLock};

use aho_corasick::AhoCorasick;
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
use chrono::{DateTime, Utc};

use super::{
    is_binary_body, make_finding, next_char_boundary, previous_char_boundary, truncate_evidence,
    words::{FirstWords, Of},
    ScannerFinding, Severity,
};
use crate::model::TransactionRecord;

const CHANGES: &str = "Azure link can change a whole container";
const LISTS: &str = "Azure link lists a whole container";
const LASTS: &str = "Signed link is good for years";
const ANY_NAME: &str = "Upload policy allows any file name";
const ANY_TYPE: &str = "Upload policy allows any file type";
pub(super) const TITLES: [&str; 5] = [CHANGES, LISTS, LASTS, ANY_NAME, ANY_TYPE];

/// The end of a link up to its signature, and a policy in Base64.
pub(super) const SIGNS: &[&str] = &[
    "sig=",
    "Signature=",
    // {"expiration", { "expiration", {"conditions" and one on lines.
    "eyJleHBpcmF0aW9u",
    "eyAiZXhwaXJhdGlvb",
    "eyJjb25kaXRpb25z",
    "ewogICJleHBpcmF0aW9u",
];

pub(super) fn check(
    record: &TransactionRecord,
    words: &FirstWords,
    findings: &mut Vec<ScannerFinding>,
) {
    static ALL: LazyLock<AhoCorasick> =
        LazyLock::new(|| AhoCorasick::new(SIGNS).expect("valid signs"));
    let Some(response) = &record.response else {
        return;
    };
    if is_binary_body(response)
        || !matches!(record.status, Some(200..=299))
        || !words.has(Of::SignedLinks)
    {
        return;
    }
    let body = response.body_preview.as_str();
    let mut found: Vec<ScannerFinding> = Vec::new();
    // shortcut: a list of files has a link for each. The first 200 are read.
    for sign in ALL.find_iter(body).take(200) {
        let told = match sign.pattern().as_usize() {
            0 | 1 => link(record, body, sign.end()),
            _ => policy(body, sign.start()),
        };
        let Some((severity, title, detail, evidence)) = told else {
            continue;
        };
        if !found.iter().any(|it| it.title == title) {
            let category = "disclosure";
            found.push(make_finding(
                record, severity, category, title, detail, evidence,
            ));
        }
    }
    findings.extend(found);
}

type Told = (Severity, &'static str, String, String);

/// A link with a signature that ends at `signature`, where its value begins.
fn link(record: &TransactionRecord, body: &str, signature: usize) -> Option<Told> {
    let ends =
        |it: char| it.is_whitespace() || matches!(it, '"' | '\'' | '<' | '>' | '`' | '(' | ')');
    let from = previous_char_boundary(body, signature.saturating_sub(1500));
    let written = &body[from..signature];
    let start = written.char_indices().rev().find(|(_, it)| ends(*it));
    let start = start.map_or(from, |(at, it)| from + at + it.len_utf8());
    let to = next_char_boundary(body, (signature + 1500).min(body.len()));
    let end = body[signature..to]
        .find(ends)
        .map_or(to, |at| signature + at);
    let written = body[start..end]
        .replace("&amp;", "&")
        .replace("\\u0026", "&");
    let (address, query) = written.split_once('?')?;
    let query: HashMap<_, _> =
        url::form_urlencoded::parse(query.trim_end_matches('\\').as_bytes()).collect();
    let of = |name: &str| query.get(name).map(|it| it.as_ref());
    // The link up to what makes it work.
    let shown = &body[start..signature];
    let shown = &shown[previous_char_boundary(shown, shown.len().saturating_sub(300))..];

    let is_azure = ["sv", "sp", "se", "sig"]
        .iter()
        .all(|name| of(name).is_some());
    if is_azure {
        let allowed = of("sp")?;
        let whole = match (of("sr"), of("ss")) {
            (Some("c"), _) => "a whole container",
            (None, Some(_)) => "a whole storage account",
            _ => "",
        };
        let changes = allowed.contains(['w', 'd', 'c', 'a']);
        if !whole.is_empty() && (changes || allowed.contains('l')) {
            let (severity, title, does) = match changes {
                true => (Severity::High, CHANGES, "writes or deletes files in"),
                false => (Severity::Medium, LISTS, "lists the files of"),
            };
            return Some((
                severity,
                title,
                format!(
                    "Whoever has this link {does} {whole} of Azure, until {}. Its permissions are \
                     sp={}.",
                    truncate_evidence(of("se")?, 30),
                    truncate_evidence(allowed, 20)
                ),
                shown.to_string(),
            ));
        }
    }
    let until = if is_azure {
        let end = of("se")?;
        let day = chrono::NaiveDate::parse_from_str(end.get(..10)?, "%Y-%m-%d").ok()?;
        day.and_hms_opt(0, 0, 0)?.and_utc()
    } else {
        // S3, Google Cloud Storage and CloudFront, each with its second name.
        [
            "AWSAccessKeyId",
            "GoogleAccessId",
            "Key-Pair-Id",
            "OSSAccessKeyId",
        ]
        .iter()
        .find_map(|name| of(name))?;
        DateTime::<Utc>::from_timestamp(of("Expires")?.parse().ok()?, 0)?
    };
    let days = (until - record.started_at).num_days();
    (days > 366 && address.contains("//")).then(|| {
        (
            Severity::Low,
            LASTS,
            format!(
                "Whoever has this link opens the file without a sign-in until {}. It cannot be \
                 taken back alone, and an address stays in logs and histories.",
                until.format("%Y-%m-%d")
            ),
            shown.to_string(),
        )
    })
}

/// The policy of a form that uploads to S3 or Google Cloud Storage.
fn policy(body: &str, start: usize) -> Option<Told> {
    let to = next_char_boundary(body, (start + 8192).min(body.len()));
    let written = &body[start..to];
    let is_base64 = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/');
    let end = written
        .bytes()
        .position(|byte| !is_base64(byte))
        .unwrap_or(written.len());
    let decoded = STANDARD_NO_PAD.decode(&written[..end]).ok()?;
    let policy: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    let conditions = policy["conditions"].as_array()?;
    let any = |field: &str| {
        conditions.iter().any(|it| {
            it[0]
                .as_str()
                .is_some_and(|how| how.eq_ignore_ascii_case("starts-with"))
                && it[1]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(field))
                && it[2].as_str() == Some("")
        })
    };
    let bucket = conditions.iter().find_map(|it| match &it["bucket"] {
        serde_json::Value::String(name) => Some(name.as_str()),
        _ => (it[1] == "$bucket").then(|| it[2].as_str()).flatten(),
    });
    let bucket = truncate_evidence(bucket.unwrap_or("a bucket"), 63);
    let shown = truncate_evidence(&written[..end], 40)
        .trim_end_matches("...")
        .to_string();
    if any("$key") {
        return Some((
            Severity::Medium,
            ANY_NAME,
            format!(
                "Its condition [\"starts-with\", \"$key\", \"\"] fits every name in {bucket}: an \
                 upload can take the place of a file of somebody else."
            ),
            shown,
        ));
    }
    any("$Content-Type").then(|| {
        (
            Severity::Low,
            ANY_TYPE,
            format!(
                "Its condition [\"starts-with\", \"$Content-Type\", \"\"] fits text/html too: a \
                 page can be uploaded to {bucket} and opened there."
            ),
            shown,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{finding_scope, scan_transaction, ScannerConfig};
    use base64::engine::general_purpose::STANDARD;
    use serde_json::json;

    fn listed_as(kind: &str, body: &str) -> Vec<ScannerFinding> {
        let answer = json!({
            "headers": [{ "name": "Content-Type", "value": kind }],
            "body_preview": body, "content_type": kind,
        });
        let record = TransactionRecord::http(
            "2026-12-01T00:00:00Z".parse().unwrap(),
            "GET".into(),
            "https".into(),
            "example.com".into(),
            "/files/12".into(),
            Some(200),
            1,
            serde_json::from_value(json!({})).unwrap(),
            Some(serde_json::from_value(answer).unwrap()),
            vec![],
            None,
            None,
        );
        let mut config = ScannerConfig::default();
        for (rule, on) in &mut config.rules {
            *on = rule == "disclosure";
        }
        let mut found = scan_transaction(&record, &config);
        found.retain(|it| TITLES.contains(&&*it.title));
        for it in &found {
            assert!(body.contains(&it.evidence), "{}", it.evidence);
            assert!(!it.evidence.contains("Zk3vQ9"), "{}", it.evidence);
        }
        found
    }

    const SIGNED: &str = "Zk3vQ9pLx7Rt2WmN8sYb%3D";

    #[test]
    fn a_link_to_a_whole_container_is_listed_for_what_it_allows() {
        let link = |rest: &str| {
            format!("https://example.com/docs/9.pdf?sv=2022-11-02&se=2027-01-01T00:00:00Z&{rest}&sig={SIGNED}")
        };
        for (title, link) in [
            (CHANGES, link("sr=c&sp=rwdl")),
            (CHANGES, link("ss=b&srt=sco&sp=rwdlac")),
            (LISTS, link("sr=c&sp=rl")),
            (LASTS, link("sr=b&sp=r").replace("se=2027", "se=2036")),
            // Its own permissions say more than its life.
            (CHANGES, link("sr=c&sp=w").replace("se=2027", "se=2036")),
        ] {
            for body in [
                json!({ "href": link }).to_string(),
                json!({ "href": link }).to_string().replace('&', "\\u0026"),
                format!("<a href=\"{}\">9</a>", link.replace('&', "&amp;")),
                format!("var u='{link}',v=1;"),
            ] {
                let found = listed_as("text/html", &body);
                assert_eq!(found.len(), 1, "{body}: {found:?}");
                assert_eq!(found[0].title, title);
                assert_eq!(finding_scope(&found[0]), "/files/{number}");
            }
        }
        for link in [
            link("sr=b&sp=r"),
            // One file that the person uploads, and a container to read by name.
            link("sr=b&sp=cw"),
            link("sr=c&sp=r"),
            link("sr=c&sp=rwdl").replace("&sig=", "&other="),
            "https://example.com/a?sig=1&sp=rwdl&sr=c".to_string(),
        ] {
            let found = listed_as("application/json", &json!({ "href": link }).to_string());
            assert!(found.is_empty(), "{link}: {found:?}");
        }
    }

    #[test]
    fn a_signed_link_counts_when_it_outlives_a_year() {
        let of = |who: &str, until: &str| {
            format!("{{\"url\":\"https://example.com/a.pdf?{who}=APKA2JXAMPLE&Expires={until}&Signature={SIGNED}\"}}")
        };
        for who in ["AWSAccessKeyId", "GoogleAccessId", "Key-Pair-Id"] {
            let found = listed_as("application/json", &of(who, "2090000000"));
            assert_eq!(found.len(), 1, "{who}: {found:?}");
            assert_eq!(
                (&*found[0].title, &found[0].severity),
                (LASTS, &Severity::Low)
            );
            // A week, and half a year.
            for until in [
                "1796688000",
                "1812000000",
                "1",
                "never",
                "99999999999999999999",
            ] {
                assert!(
                    listed_as("application/json", &of(who, until)).is_empty(),
                    "{until}"
                );
            }
        }
        for body in [
            of("page", "2090000000"),
            format!("{{\"q\":\"AWSAccessKeyId=A&Expires=2090000000&Signature={SIGNED}\"}}"),
            format!("Signature={SIGNED}"),
            format!(
                "{{\"u\":\"https://example.com/a?X-Amz-Expires=604800&X-Amz-Signature={SIGNED}\"}}"
            ),
        ] {
            assert!(listed_as("application/json", &body).is_empty(), "{body}");
        }
    }

    #[test]
    fn a_policy_for_uploads_counts_for_what_it_leaves_open() {
        let forms = |conditions: &serde_json::Value| {
            let until = "\"expiration\": \"2026-12-01T01:00:00Z\"";
            [
                format!("{{{until}, \"conditions\": {conditions}}}"),
                format!("{{ {until}, \"conditions\": {conditions} }}"),
                format!("{{\"conditions\": {conditions}, {until}}}"),
                format!("{{\n  {until},\n  \"conditions\": {conditions}\n}}"),
            ]
            .map(|it| json!({ "fields": { "policy": STANDARD.encode(it) } }).to_string())
        };
        for (title, conditions) in [
            (
                ANY_NAME,
                json!([{ "bucket": "up" }, ["starts-with", "$key", ""]]),
            ),
            (
                ANY_NAME,
                json!([
                    ["starts-with", "$key", ""],
                    ["starts-with", "$Content-Type", ""]
                ]),
            ),
            (
                ANY_TYPE,
                json!([
                    ["starts-with", "$key", "u/7/"],
                    ["starts-with", "$content-type", ""]
                ]),
            ),
        ] {
            for form in forms(&conditions) {
                let found = listed_as("application/json", &form);
                assert_eq!(found.len(), 1, "{conditions}: {found:?}");
                assert_eq!(found[0].title, title);
            }
        }
        for conditions in [
            json!([{ "bucket": "up" }, { "key": "u/7/a.png" }]),
            json!([["starts-with", "$key", "u/7/"], { "Content-Type": "image/png" }]),
            json!([
                ["starts-with", "$key", "u/7/"],
                ["starts-with", "$Content-Type", "image/"]
            ]),
            json!([["content-length-range", 0, 1048576], ["eq", "$key", ""]]),
            json!("any"),
        ] {
            for form in forms(&conditions) {
                let found = listed_as("application/json", &form);
                assert!(found.is_empty(), "{conditions}: {found:?}");
            }
        }
        assert!(listed_as("application/json", "{\"a\":\"eyJleHBpcmF0aW9uIjoxfQ\"}").is_empty());
    }
}
