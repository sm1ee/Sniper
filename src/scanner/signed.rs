//! What an answer hands out to be used without a sign-in: a signed link to
//! storage, and the policy of a form that uploads to it. An app gives them out
//! by design, so one counts for what it allows beyond that: a whole container
//! of Azure, a life of years, any name for a file, or another file than its own.

use std::{
    collections::{BTreeSet, HashMap},
    ops::Range,
    sync::LazyLock,
};

use aho_corasick::AhoCorasick;
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
use chrono::{DateTime, Utc};
use url::Url;

use super::{
    is_binary_body, make_finding, next_char_boundary, percent_decode, previous_char_boundary,
    quoted::Answer,
    truncate_evidence,
    words::{FirstWords, Of},
    ScannerFinding, Severity,
};
use crate::model::TransactionRecord;

const CHANGES: &str = "Azure link can change a whole container";
const LISTS: &str = "Azure link lists a whole container";
const LASTS: &str = "Signed link is good for years";
const ANY_NAME: &str = "Upload policy allows any file name";
const ANY_TYPE: &str = "Upload policy allows any file type";
const SAME: &str = "Links to different files have the same signature";
pub(super) const TITLES: [&str; 6] = [CHANGES, LISTS, LASTS, ANY_NAME, ANY_TYPE, SAME];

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
    let mut links = Vec::new();
    let answer = Answer::new(record, response);
    // shortcut: a list of files has a link for each. The first 200 are read.
    for sign in ALL.find_iter(body).take(200) {
        let told = match sign.pattern().as_usize() {
            0 | 1 => [
                link(record, body, sign.end()),
                // The links of a guide are its example, with one signature for all.
                Some(sign.end())
                    .filter(|at| !answer.is_for_a_reader(*at))
                    .and_then(|at| another_file(record, body, at, &mut links)),
            ],
            _ => [policy(body, sign.start()), None],
        };
        for (severity, title, detail, evidence) in told.into_iter().flatten() {
            if !found.iter().any(|it| it.title == title) {
                let category = "disclosure";
                found.push(make_finding(
                    record, severity, category, title, detail, evidence,
                ));
            }
        }
    }
    findings.extend(found);
}

type Told = (Severity, &'static str, String, String);

/// Where the link is whose signature begins at `signature`.
fn link_at(body: &str, signature: usize) -> Range<usize> {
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
    start..end
}

fn unescaped(link: &str) -> String {
    link.replace("&amp;", "&")
        .replace("\\u0026", "&")
        .replace("\\/", "/")
}

/// The link up to what makes it work.
fn shown(body: &str, start: usize, signature: usize) -> String {
    let shown = &body[start..signature];
    shown[previous_char_boundary(shown, shown.len().saturating_sub(300))..].to_string()
}

/// A link with a signature that begins at `signature`.
fn link(record: &TransactionRecord, body: &str, signature: usize) -> Option<Told> {
    let at = link_at(body, signature);
    let start = at.start;
    let written = unescaped(&body[at]);
    let (address, query) = written.split_once('?')?;
    let query: HashMap<_, _> =
        url::form_urlencoded::parse(query.trim_end_matches('\\').as_bytes()).collect();
    let of = |name: &str| query.get(name).map(|it| it.as_ref());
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
                shown(body, start, signature),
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
            shown(body, start, signature),
        )
    })
}

/// A link to another file than one of `links`, where the signature and whatever
/// else stands in the query are the same. So nothing signs which file it is.
fn another_file(
    record: &TransactionRecord,
    body: &str,
    signature: usize,
    links: &mut Vec<Url>,
) -> Option<Told> {
    // In a table a comma ends it. A link of Azure can have one, so `link` keeps it.
    let at = link_at(body, signature);
    let comma = body[at.start..signature].rfind(",http");
    let start = comma.map_or(at.start, |it| at.start + it + 1);
    let end = body[signature..at.end].find(',');
    let end = end.map_or(at.end, |it| signature + it);
    let written = unescaped(&body[start..end]);
    let written = written.trim_end_matches('\\');
    if !written.starts_with(['/', 'h']) {
        return None;
    }
    let own = Url::parse(&format!("{}://{}/", record.scheme, record.host)).ok()?;
    let link = own.join(written).ok()?;
    if !is_signed_alone(&link, record.started_at) || !is_a_document(link.path()) {
        return None;
    }
    let query = |it: &Url| {
        let query = it.query_pairs().into_owned();
        query.collect::<BTreeSet<_>>()
    };
    let is_same = |it: &&Url| {
        it.origin() == link.origin()
            && query(it) == query(&link)
            && are_two_files(it.path(), link.path())
    };
    let Some(other) = links.iter().find(is_same) else {
        links.push(link);
        return None;
    };
    let address = |it: &Url| {
        let address = format!("{}{}", it.origin().ascii_serialization(), it.path());
        truncate_evidence(&address, 200)
    };
    Some((
        Severity::Low,
        SAME,
        format!(
            "{} and {} have the same signature, so it does not say which file a link is for. Put \
             the path of a file that you have no link to in one of them, to see whether the \
             server gives you that file too.",
            address(other),
            address(&link)
        ),
        shown(body, start, signature),
    ))
}

/// Whether a link has a signature, and beside it nothing but a time around `now`.
/// Any other value can say how far the signature reaches: a folder, a policy, a
/// container of Azure, a list of files or the person that they are for.
fn is_signed_alone(link: &Url, now: DateTime<Utc>) -> bool {
    let is_signature = |name: &str| name == "sig" || name.ends_with("Signature");
    let is_made = |value: &str| {
        value.len() >= 16
            && value.bytes().any(|it| it.is_ascii_digit())
            && value.bytes().any(|it| it.is_ascii_alphabetic())
    };
    let is_a_time = |value: &str| {
        let seconds = value.parse().map(|it: i64| match value.len() {
            13 => it / 1000,
            _ => it,
        });
        let is_near = |it: i64| it.abs_diff(now.timestamp()) < 10 * 366 * 86_400;
        let date = value.get(..10).unwrap_or("");
        seconds.is_ok_and(is_near) || chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok()
    };
    let query: Vec<_> = link.query_pairs().collect();
    let (signatures, others): (Vec<_>, Vec<_>) = query.iter().partition(|it| is_signature(&it.0));
    matches!(&signatures[..], [(_, value)] if is_made(value))
        && others.iter().all(|(_, value)| is_a_time(value))
}

/// Whether a path names a document or a table, which is given to somebody. Any
/// other can be a picture, a piece of a film or of a map, which a CDN has by the
/// hundred under one signature, or no file at all.
fn is_a_document(path: &str) -> bool {
    const ENDINGS: [&str; 13] = [
        "csv", "doc", "docx", "ods", "odt", "pdf", "ppt", "pptx", "rtf", "tsv", "xls", "xlsx",
        "zip",
    ];
    path.rsplit_once('.')
        .is_some_and(|(_, ending)| ENDINGS.contains(&&*ending.to_ascii_lowercase()))
}

/// Whether two paths are of two things. One document has several forms, such as
/// `/a.csv` and `/a.en.pdf` or `/7/view` and `/7/download`, and pages and previews
/// below its number, which the signature can well be of.
fn are_two_files(one: &str, two: &str) -> bool {
    let named = |part: &str| part.contains(|it: char| it.is_ascii_digit() || it == '.');
    let stem = |part: &str| part.find('.').unwrap_or(part.len());
    let is_version = |part: &str| {
        let number = part.strip_prefix('v').unwrap_or("");
        !number.is_empty() && number.bytes().all(|it| it.is_ascii_digit())
    };
    let is_a_number =
        |part: &str| part.contains(|it: char| it.is_ascii_digit()) && !is_version(part);
    let (one, two) = (percent_decode(one), percent_decode(two));
    let (one, two): (Vec<_>, Vec<_>) = (one.split('/').collect(), two.split('/').collect());
    let pairs = || one.iter().zip(&two);
    one.len() == two.len()
        && !pairs()
            .take_while(|(one, two)| one == two)
            .any(|(one, _)| is_a_number(one))
        && pairs().any(|(one, two)| {
            named(one)
                && named(two)
                && !(is_version(one) && is_version(two))
                && one[..stem(one)] != two[..stem(two)]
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
    use base64::engine::general_purpose::{STANDARD, URL_SAFE};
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
    fn two_files_with_one_signature_are_told() {
        // A signature that is right for its link has its own letters at the end.
        let (one, two) = (format!("{SIGNED}a1"), format!("{SIGNED}b2"));
        let host = "https://files.example.com";
        let both = |a: &str, b: &str| (format!("{host}{a}"), format!("{host}{b}"));
        let with = |query: &str| {
            let query = query.replace("SIGNED", SIGNED);
            move |path: &str| format!("{path}?{query}")
        };
        let plain = with("exp=1798700000&sig=SIGNED");
        for (a, b) in [
            both(&plain("/o/a/2026-11.csv"), &plain("/o/a/2026-10.csv")),
            both(&plain("/o/a/plan.pdf"), &plain("/o/b/notes.pdf")),
            both(&plain("/o/7/export.zip"), &plain("/o/8/export.zip")),
            {
                let own = with("Expires=1798700000&Signature=SIGNED");
                (own("/api/files/7/bill.pdf"), own("/api/files/8/bill.pdf"))
            },
            // In another order, and in a table.
            (
                format!("{host}/o/a.pdf?exp=1798700000&sig={SIGNED}"),
                format!("{host}/o/b.pdf?sig={SIGNED}&exp=1798700000"),
            ),
        ] {
            for body in [
                json!([{ "url": a }, { "url": b }]).to_string(),
                json!([{ "url": a }, { "url": b }])
                    .to_string()
                    .replace('/', "\\/"),
                json!([a, a, b]).to_string().replace('&', "\\u0026"),
                format!("<a href=\"{a}\">1</a> <a href=\"{b}\">2</a>").replace('&', "&amp;"),
            ] {
                let found = listed_as("text/html", &body);
                assert_eq!(found.len(), 1, "{body}: {found:?}");
                assert_eq!(
                    (&*found[0].title, &found[0].severity),
                    (SAME, &Severity::Low)
                );
                for link in [&a, &b] {
                    let path = link.split('?').next().unwrap();
                    assert!(found[0].detail.contains(path), "{}", found[0].detail);
                }
                assert!(!found[0].detail.contains(SIGNED), "{}", found[0].detail);
            }
        }
        let (a, b) = both(&plain("/o/a.csv"), &plain("/o/b.csv"));
        let table = format!("name,link,when\na,{a},2026\nb,{b},2025\n");
        assert_eq!(listed_as("text/csv", &table).len(), 1);
        // Forms of signed links that are right, and what nobody can tell.
        let signed = |a: &str, b: &str, query: &str| {
            let query = with(query);
            both(&query(a), &query(b))
        };
        let (csv, other) = ("/o/a/2026-11.csv", "/o/a/2026-10.csv");
        let mut wrong = Vec::new();
        for (why, (a, b)) in [
            (
                "each link has its own signature",
                both(
                    &format!("{csv}?exp=1798700000&sig={one}"),
                    &format!("{other}?exp=1798700000&sig={two}"),
                ),
            ),
            (
                "S3, version 4",
                both(
                    &format!(
                        "{csv}?X-Amz-Credential=A%2F20261201%2Fus-east-1&X-Amz-Signature={one}"
                    ),
                    &format!(
                        "{other}?X-Amz-Credential=A%2F20261201%2Fus-east-1&X-Amz-Signature={two}"
                    ),
                ),
            ),
            (
                "a container of Azure to read by name",
                signed(
                    csv,
                    other,
                    "sv=2022-11-02&se=2027-01-01T00:00:00Z&sr=c&sp=r&sig=SIGNED",
                ),
            ),
            (
                "a folder of Azure",
                signed(
                    csv,
                    other,
                    "sv=2022-11-02&se=2027-01-01T00:00:00Z&sr=d&sdd=2&sp=r&sig=SIGNED",
                ),
            ),
            (
                "a step of Azure Logic Apps",
                signed(
                    "/workflows/a1/run",
                    "/workflows/b2/run",
                    "sp=%2Ftriggers%2Frun&sv=1.0&sig=SIGNED",
                ),
            ),
            ("CloudFront, with a policy for a folder", {
                let policy =
                    json!({ "Statement": [{ "Resource": "https://files.example.com/o/a/*" }] });
                let policy = STANDARD.encode(policy.to_string());
                let policy = policy.replace('+', "-").replace('=', "_").replace('/', "~");
                signed(
                    csv,
                    other,
                    &format!("Policy={policy}&Key-Pair-Id=K1&Signature=SIGNED"),
                )
            }),
            ("Google's CDN, with the start of an address", {
                let start = URL_SAFE.encode("https://files.example.com/o/a/");
                signed(
                    csv,
                    other,
                    &format!("URLPrefix={start}&Expires=1798700000&KeyName=k1&Signature=SIGNED"),
                )
            }),
            (
                "an access list with a wildcard",
                signed(csv, other, "exp=1798700000&acl=%2Fo%2Fa%2F*&sig=SIGNED"),
            ),
            (
                "the path of a folder",
                signed(
                    csv,
                    other,
                    "token_path=%2Fo%2Fa%2F&expires=1798700000&sig=SIGNED",
                ),
            ),
            (
                "the name of a folder",
                signed(
                    "/x/reports/1.csv",
                    "/x/reports/2.csv",
                    "dir=reports&exp=1798700000&sig=SIGNED",
                ),
            ),
            (
                "pictures",
                signed("/p/1.jpg", "/p/2.jpg", "exp=1798700000&sig=SIGNED"),
            ),
            (
                "pieces of a film",
                signed("/v/seg-1.ts", "/v/seg-2.ts", "exp=1798700000&sig=SIGNED"),
            ),
            (
                "what can be pictures of a CDN",
                signed("/u/7/avatar", "/u/8/avatar", "exp=1798700000&sig=SIGNED"),
            ),
            (
                "one file twice",
                signed(csv, csv, "exp=1798700000&sig=SIGNED"),
            ),
            (
                "one file in two forms",
                signed(
                    "/o/7/report.csv",
                    "/o/7/report.pdf",
                    "exp=1798700000&sig=SIGNED",
                ),
            ),
            ("two things to do with one file", {
                let own = with("exp=1798700000&sig=SIGNED");
                (own("/files/7/view"), own("/files/7/download"))
            }),
            (
                "another time",
                both(
                    &format!("{csv}?exp=1798700000&sig={SIGNED}"),
                    &format!("{other}?exp=1798700600&sig={SIGNED}"),
                ),
            ),
            (
                "two hosts",
                (
                    format!("https://a.example.com{}", plain(csv)),
                    format!("https://b.example.com{}", plain(other)),
                ),
            ),
            (
                "no signature",
                both(
                    &format!("{csv}?exp=1798700000&sig=YOUR_SIGNATURE"),
                    &format!("{other}?exp=1798700000&sig=YOUR_SIGNATURE"),
                ),
            ),
            (
                "a container of Azure, by a policy that it keeps",
                signed(csv, other, "sv=2022-11-02&si=readers&sr=c&sig=SIGNED"),
            ),
            (
                "a folder of Azure, by such a policy",
                signed(csv, other, "sv=2022-11-02&si=read&sr=d&sdd=1&sig=SIGNED"),
            ),
            (
                "the name of a folder with a space",
                signed(
                    "/x/my%20reports/1.csv",
                    "/x/my%20reports/2.csv",
                    "folder=my%20reports&exp=1798700000&sig=SIGNED",
                ),
            ),
            (
                "the start of the name of a file",
                signed(
                    "/x/acme-01.csv",
                    "/x/acme-02.csv",
                    "prefix=acme-&exp=1798700000&sig=SIGNED",
                ),
            ),
            (
                "a list of files",
                signed(
                    "/dl/a.csv",
                    "/dl/b.csv",
                    "files=a.csv,b.csv&exp=1798700000&sig=SIGNED",
                ),
            ),
            (
                "a policy in hex",
                signed(
                    csv,
                    other,
                    "policy=7b2270617468223a222f6f2f612f2a227d&sig=SIGNED",
                ),
            ),
            (
                "a path encoded twice",
                signed(csv, other, "path=%252Fo%252Fa%252F&sig=SIGNED"),
            ),
            (
                "the person that the links are for",
                signed("/o/a.pdf", "/o/b.pdf", "u=42&sig=SIGNED"),
            ),
            (
                "one export as zip and tar.gz",
                signed(
                    "/exports/a/data.zip",
                    "/exports/a/data.csv.zip",
                    "exp=1798700000&sig=SIGNED",
                ),
            ),
            (
                "one report in two languages",
                signed(
                    "/r/report.en.pdf",
                    "/r/report.ko.pdf",
                    "exp=1798700000&sig=SIGNED",
                ),
            ),
            (
                "a document and its preview",
                signed(
                    "/documents/7/original.pdf",
                    "/documents/7/preview.pdf",
                    "exp=1798700000&sig=SIGNED",
                ),
            ),
            (
                "the pages of one document",
                signed(
                    "/documents/7/pages/1.pdf",
                    "/documents/7/pages/2.pdf",
                    "exp=1798700000&sig=SIGNED",
                ),
            ),
            (
                "one file in two versions of the API",
                signed(
                    "/api/v1/files/7.pdf",
                    "/api/v2/files/7.pdf",
                    "exp=1798700000&sig=SIGNED",
                ),
            ),
            (
                "subtitles",
                signed("/v/en.srt", "/v/ko.srt", "exp=1798700000&sig=SIGNED"),
            ),
            (
                "pieces of a film, by another name",
                signed(
                    "/v/seg_1.cmfv",
                    "/v/seg_2.cmfv",
                    "exp=1798700000&sig=SIGNED",
                ),
            ),
            (
                "the tiles of a map",
                signed(
                    "/tiles/a/5.pbf",
                    "/tiles/a/6.pbf",
                    "exp=1798700000&sig=SIGNED",
                ),
            ),
            (
                "a picture in one of its sizes",
                signed(
                    "/p/1.jpg!thumb",
                    "/p/2.jpg!thumb",
                    "exp=1798700000&sig=SIGNED",
                ),
            ),
            (
                "a name with a dot",
                signed(
                    "/avatars/ann.smith",
                    "/avatars/bob.jones",
                    "exp=1798700000&sig=SIGNED",
                ),
            ),
            ("pictures of the app", {
                let own = with("exp=1798700000&sig=SIGNED");
                (own("/api/users/7/avatar"), own("/api/users/8/avatar"))
            }),
            ("two lists that somebody can leave", {
                let own = with("exp=1798700000&sig=SIGNED");
                (own("/mail/off/7"), own("/mail/off/8"))
            }),
        ] {
            let found = listed_as("application/json", &json!([a, b]).to_string());
            if !found.is_empty() {
                wrong.push(why);
            }
        }
        assert!(wrong.is_empty(), "{wrong:?}");
        // A picture stands in a page without an ending too.
        let own = with("exp=1798700000&sig=SIGNED");
        let page = format!("<img src=\"{}\"><img src=\"{}\">", own("/u/7"), own("/u/8"));
        let found = listed_as("text/html", &page);
        assert!(found.is_empty(), "{found:?}");
        // The example of a guide.
        let (a, b) = (own("/v1/files/1.pdf"), own("/v1/files/2.pdf"));
        let page = format!("<pre>GET {host}{a}</pre><pre>GET {host}{b}</pre>");
        let found = listed_as("text/html", &page.replace('&', "&amp;"));
        assert!(found.is_empty(), "{found:?}");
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
