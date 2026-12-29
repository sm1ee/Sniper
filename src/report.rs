//! Findings as a report in Markdown, ready to paste where a bug is told to the
//! people who can fix it. It has only what the finding and its request say, and
//! no value that signs in, nor the secret that a finding is about.

use std::sync::{Arc, LazyLock};

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use regex::Regex;
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    agent::hidden::{from_its_key, CUT},
    api::{finding_of, resolve_read_session_for_optional_id},
    model::{BodyEncoding, MessageRecord, TransactionRecord},
    scanner::{self, ScannerFinding},
    session::SessionContext,
    state::AppState,
    store::host_without_default_port,
};

/// How many findings one report has.
const MOST: usize = 100;
/// The lines of a response around what shows the bug.
const LINES: usize = 30;
/// Bytes of a line. A page can be one line.
const LINE: usize = 400;
/// Bytes of a request's body, and of a response's on either side of the bug.
const BODY: usize = 16 * 1024;

#[derive(Deserialize)]
pub struct ReportQuery {
    #[serde(default)]
    session_id: Option<Uuid>,
    /// The ids, with commas between them.
    ids: String,
}

pub async fn report(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ReportQuery>,
) -> Response {
    let ids: Result<Vec<Uuid>, _> = query.ids.split(',').map(|id| id.trim().parse()).collect();
    let ids = match ids {
        Ok(ids) if ids.len() <= MOST => ids,
        Ok(_) => {
            let why = format!("A report has {MOST} findings at most.");
            return (StatusCode::BAD_REQUEST, why).into_response();
        }
        Err(_) => return (StatusCode::BAD_REQUEST, "`ids` are UUIDs.").into_response(),
    };
    let session = match resolve_read_session_for_optional_id(&state, query.session_id).await {
        Ok(session) => session,
        Err(response) => return response,
    };
    let mut reports = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(finding) = finding_of(&state, &session, id).await else {
            let why = format!("There is no finding {id}.");
            return (StatusCode::NOT_FOUND, why).into_response();
        };
        let record = session.store.get(finding.record_id).await;
        reports.push(markdown(&state, &session, &finding, record).await);
    }
    Json(reports.join("\n")).into_response()
}

async fn markdown(
    state: &AppState,
    session: &SessionContext,
    finding: &ScannerFinding,
    record: Option<TransactionRecord>,
) -> String {
    // Zeros stand for what is hidden until the end. The first `head` bytes are
    // headers.
    let mut titles = vec![finding.title.clone()];
    let hide = async |text: String, head: usize, titles: &[String]| {
        let text = text.replace('\0', " ");
        let shown = state.unseen_in(session, &text).await.blank(&text, head);
        let mut shown = shown.into_bytes();
        for secret in titles.iter().flat_map(|it| scanner::secrets_in(&text, it)) {
            shown[secret].fill(0);
        }
        String::from_utf8(shown).expect("whole letters")
    };
    let title: Vec<_> = finding.title.split_whitespace().collect();
    let title = without_tags(&hide(title.join(" "), 0, &titles).await);
    let path = hide(finding.path.clone(), 0, &titles).await;
    let host = host_without_default_port(&finding.host, &finding.scheme);
    let mut head = format!(
        "# {title}\n\nSeverity: {:?} · Host: {host} · Path: {}\n",
        finding.severity,
        code(&cut_line(&path, 0)),
    );
    if !finding.also_at.is_empty() {
        let also = hide(finding.also_at.join("\n"), 0, &titles).await;
        let also: Vec<_> = also.lines().map(|at| code(&cut_line(at, 0))).collect();
        head += &format!("\nAlso at: {}\n", also.join(", "));
    }
    let [summary, impact, fix] = parts(&hide(finding.detail.clone(), 0, &titles).await);
    head += &section("Summary", &summary);

    let mut rest = String::new();
    if let Some(mut record) = record {
        // What the site answered, not what a rule made of it.
        let was = record.original_response.take();
        let is_changed = was.is_some();
        if is_changed {
            record.response = was;
            record.status = record.original_status.or(record.status);
        }
        if scanner::response_is_snipers_own(&record) {
            record.response = None;
        }
        // What one finding of an answer hides, the report of each other does.
        let config = scanner::ScannerConfig::default();
        let also = scanner::scan_transaction(&record, &config).into_iter();
        titles.extend(also.map(|it| it.title));
        titles.sort();
        titles.dedup();
        let response = record.response.as_mut();
        // Whether the line of the finding is still that line. `&` reads both.
        let is_as_scanned =
            !read_body(&mut record.request) & !response.is_some_and(read_body) & !is_changed;

        let (mut text, start) = message(&record, true).unwrap_or_default();
        keep_around(&mut text, start, start);
        let request = hide(text, start, &titles).await;
        let host = host_without_default_port(&record.host, &record.scheme);
        head += &format!(
            "\n## Steps to reproduce\n\n1. Send this request to `{}://{host}`:\n\n{}",
            record.scheme,
            fenced(&request),
        );
        if let Some((mut text, start)) = message(&record, false) {
            let location = finding.location.clone().filter(|_| is_as_scanned);
            let location = location
                .or_else(|| scanner::infer_finding_location(&record, finding))
                .filter(|location| location.side == "response");
            let line = location.as_ref().and_then(|location| location.line);
            let was_at = place(&text, line.unwrap_or(1), finding);
            // Of the file alone: a summary with the word "password" says none.
            // And of all of it: its first line can say what a table has.
            // Code has names where a table or a file of settings has values.
            let is_code = |it: &&String| it.ends_with(" source code in response");
            let of_code: Vec<_> = titles.iter().filter(is_code).collect();
            let is_told = |it: &&String| of_code.is_empty() || of_code.contains(it);
            let of_a_file = |it| scanner::secrets_of_a_file(&text[start..], it);
            let secrets: Vec<_> = titles
                .iter()
                .filter(is_told)
                .flat_map(|it| of_a_file(it))
                .collect();
            let at = keep_around(&mut text, start, was_at);
            let [from, to] = [text[start..].starts_with(CUT), text.ends_with(CUT)].map(|is_cut| {
                if is_cut {
                    CUT.len_utf8()
                } else {
                    0
                }
            });
            let kept = start + from..text.len() - to;
            // As it was, or `hide` takes away the name that a value has.
            let mut shown = hide(text, start, &titles).await.into_bytes();
            for secret in secrets {
                let place = |it: usize| (start + it + at).saturating_sub(was_at);
                let from = place(secret.start).max(kept.start);
                let to = place(secret.end).min(kept.end);
                if from < to {
                    shown[from..to].fill(0);
                }
            }
            let shown = String::from_utf8(shown).expect("whole letters");
            rest += &format!(
                "\n2. The response{}:\n\n{}",
                if location.is_some() { " shows it" } else { "" },
                fenced(&around(&shown, at)),
            );
        }
    }
    if let Some(last) = finding.check.as_ref().and_then(|check| check.last.as_ref()) {
        let at = last.at.format("%Y-%m-%d %H:%M");
        rest += &section("Retest", &format!("{}, {at} UTC.", last.says));
    }
    rest += &section("Impact", &impact);
    rest += &section("Fix", &fix);
    if [&head, &rest].iter().any(|text| text.contains('\0')) {
        head += "\nValues that sign in are replaced with `[hidden]`.\n";
    }
    printable(&(head + &rest))
}

fn section(name: &str, text: &str) -> String {
    match text.trim() {
        "" => String::new(),
        text => format!("\n## {name}\n\n{text}\n"),
    }
}

/// What a detail says, without what it calls its impact and its fix, and these
/// two. The agent writes them so, or not at all.
fn parts(detail: &str) -> [String; 3] {
    static LABEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)^\s*(?:#+\s*)?[*_]*(?:(impact)|fix|remediation|recommendation)[*_]*(?::[*_]*|\s*$)",
        )
        .expect("a valid pattern")
    });
    let mut parts = [const { String::new() }; 3];
    let (mut part, mut is_code) = (0, false);
    for mut line in detail.lines() {
        let is_fence = line.trim_start().starts_with("```");
        is_code ^= is_fence;
        if is_code || is_fence {
            parts[part] += line;
        } else {
            if let Some(label) = LABEL.captures(line) {
                part = if label.get(1).is_some() { 1 } else { 2 };
                line = line[label[0].len()..].trim_start();
            } else if line.starts_with('#') {
                part = 0;
            }
            parts[part] += &without_tags(line);
        }
        parts[part].push('\n');
    }
    parts
}

/// A line with its tags as text. Markdown takes one for HTML, and it is gone
/// from what is read.
fn without_tags(line: &str) -> String {
    static TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("<([a-zA-Z/!?])").expect("a valid pattern"));
    // Every second part is code.
    let parts = line.split('`').enumerate();
    let parts = parts.map(|(index, part)| match index % 2 {
        0 => TAG.replace_all(part, r"\<$1"),
        _ => part.into(),
    });
    parts.collect::<Vec<_>>().join("`")
}

/// Makes a body the text that the report shows, and says whether its lines are
/// others then.
fn read_body(message: &mut MessageRecord) -> bool {
    let is_text = message.body_encoding == BodyEncoding::Utf8;
    let text = message.text().filter(|text| !text.contains('\0'));
    let mut text = match text {
        Some(text) => text.into_owned(),
        None => format!("[binary body, {} bytes]", message.body_size),
    };
    text.extend(message.preview_truncated.then_some(CUT));
    message.body_preview = text;
    message.body_encoding = BodyEncoding::Utf8;
    !is_text
}

/// A message as the scanner counts its lines, and where its body begins.
fn message(record: &TransactionRecord, is_request: bool) -> Option<(String, usize)> {
    let (text, body) = match is_request {
        true => (
            scanner::raw_request_text_for_finding(record),
            &record.request.body_preview,
        ),
        false => (
            scanner::raw_response_text_for_finding(record)?,
            &record.response.as_ref()?.body_preview,
        ),
    };
    let start = text.len() - body.len();
    Some((text, start))
}

/// Where in a message a finding shows. A page can be one line, so the line is
/// not enough.
fn place(text: &str, line: usize, finding: &ScannerFinding) -> usize {
    let newlines = text.match_indices('\n').map(|(at, _)| at + 1);
    let start = std::iter::once(0)
        .chain(newlines)
        .nth(line.saturating_sub(1));
    let start = start.unwrap_or_default();
    let line = text[start..].split('\n').next().unwrap_or_default();
    start + scanner::column_of_finding(line, finding)
}

/// Cuts a body to what lies around a place, and says where that is then: to look
/// for each sign-in in a body of megabytes takes seconds. It cuts between lines
/// where it can, as half a value is not known for one.
fn keep_around(text: &mut String, body: usize, at: usize) -> usize {
    let after = at.max(body);
    let to = text.ceil_char_boundary(after + BODY);
    if to < text.len() {
        let line = text[after..to].rfind('\n');
        text.truncate(line.map_or(to, |line| after + line + 1));
        text.push(CUT);
    }
    let mut from = text.floor_char_boundary(at.saturating_sub(BODY));
    if from > body {
        from += text[from..at].find('\n').unwrap_or_default();
        from = from_its_key(text.as_bytes(), from);
    }
    if from <= body {
        return at;
    }
    text.replace_range(body..from, CUT.encode_utf8(&mut [0; 4]));
    at - (from - body) + CUT.len_utf8()
}

/// The status line and the lines around a place.
fn around(text: &str, at: usize) -> String {
    let lines: Vec<_> = text.split('\n').collect();
    let place = text[..at].matches('\n').count();
    let column = at - text[..at].rfind('\n').map_or(0, |newline| newline + 1);
    let from = match place + LINES / 3 < LINES {
        true => 0,
        false => place - LINES / 3,
    };
    let to = lines.len().min(from + LINES);
    let mut shown = Vec::new();
    if from > 0 {
        shown.extend([cut_line(lines[0], 0), CUT.into()]);
    }
    for (index, line) in lines.iter().enumerate().take(to).skip(from) {
        shown.push(cut_line(line, if index == place { column } else { 0 }));
    }
    shown.extend((to < lines.len()).then(|| CUT.into()));
    shown.join("\n")
}

fn cut_line(line: &str, at: usize) -> String {
    if line.len() <= LINE {
        return line.into();
    }
    let from = line.floor_char_boundary(at.saturating_sub(LINE / 3));
    let to = line.ceil_char_boundary((from + LINE).min(line.len()));
    let [before, after] = [from > 0, to < line.len()].map(|cut| if cut { "…" } else { "" });
    format!("{before}{}{after}", &line[from..to])
}

/// More backticks than a text has in a row.
fn ticks(text: &str, least: usize) -> String {
    let longest = text.split(|letter| letter != '`').map(str::len).max();
    "`".repeat(least.max(longest.unwrap_or_default() + 1))
}

fn fenced(text: &str) -> String {
    let fence = ticks(text, 3);
    format!("{fence}http\n{}\n{fence}\n", text.trim_end())
}

fn code(text: &str) -> String {
    let ticks = ticks(text, 1);
    let beside = if text.contains('`') { " " } else { "" };
    format!("{ticks}{beside}{text}{beside}{ticks}")
}

/// Says where something is hidden, and leaves out the characters that a
/// terminal acts on: the CLI prints this.
pub(crate) fn printable(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut last = ' ';
    for letter in text.chars() {
        match letter {
            '\0' if last == '\0' => {}
            '\0' => shown += "[hidden]",
            '\r' => {}
            '\n' | '\t' => shown.push(letter),
            letter if letter.is_control() => shown.push(char::REPLACEMENT_CHARACTER),
            letter => shown.push(letter),
        }
        last = letter;
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::AppConfig,
        recheck::{Checked, FindingCheck, Outcome},
        scanner::Severity,
    };
    use http::HeaderMap;

    const TOKEN: &str = "tok_9f8e7d6c5b4a39281706f5e4d3c2b1a0";

    async fn fixture() -> (Arc<AppState>, Arc<SessionContext>) {
        let state = AppState::new(AppConfig {
            proxy_addr: "127.0.0.1:0".parse().unwrap(),
            ui_addr: "127.0.0.1:0".parse().unwrap(),
            max_entries: 100,
            max_transaction_entries: 100,
            body_preview_bytes: 1 << 20,
            data_dir: std::env::temp_dir().join(format!("sniper-report-{}", Uuid::new_v4())),
        });
        let state = Arc::new(state.unwrap());
        let session = state.session().await;
        (state, session)
    }

    fn message(headers: &[(&'static str, &str)], body: &[u8]) -> MessageRecord {
        let headers = headers.iter().map(|(name, value)| {
            let name = http::HeaderName::from_static(name);
            (name, value.parse().unwrap())
        });
        let headers: HeaderMap = headers.collect();
        MessageRecord::from_headers_and_body(&headers, body, 1 << 20)
    }

    async fn found(
        session: &SessionContext,
        (request, response): (MessageRecord, Option<MessageRecord>),
        finding: impl FnOnce(&mut ScannerFinding),
    ) -> Uuid {
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            "POST".into(),
            "https".into(),
            "shop.example.com:443".into(),
            format!("/orders/1042?access_token={TOKEN}"),
            response.is_some().then_some(200),
            1,
            request,
            response,
            vec![],
            None,
            None,
        );
        let mut found = ScannerFinding {
            id: Uuid::new_v4(),
            record_id: record.id,
            found_at: chrono::Utc::now(),
            rule_id: "agent:claude".into(),
            severity: Severity::High,
            category: "agent".into(),
            title: "Another user's order\ncomes back".into(),
            detail: String::new(),
            evidence: String::new(),
            scheme: record.scheme.clone(),
            host: record.host.clone(),
            path: record.path.clone(),
            location: None,
            check: None,
            also_at: Vec::new(),
            hidden: false,
        };
        finding(&mut found);
        session.store.insert(record).await;
        let id = found.id;
        assert!(session.scanner.push(found).await);
        id
    }

    async fn report_of(state: &Arc<AppState>, ids: &[Uuid]) -> (StatusCode, String) {
        let ids: Vec<_> = ids.iter().map(Uuid::to_string).collect();
        let query = ReportQuery {
            session_id: None,
            ids: ids.join(","),
        };
        let response = report(State(state.clone()), Query(query)).await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1 << 24).await;
        let body = String::from_utf8(body.unwrap().to_vec()).unwrap();
        (status, serde_json::from_str(&body).unwrap_or(body))
    }

    #[tokio::test]
    async fn a_report_has_what_the_finding_says_and_no_sign_in() {
        let (state, session) = fixture().await;
        let request = message(
            &[
                ("host", "shop.example.com"),
                ("authorization", &format!("Bearer {TOKEN}")),
                ("content-type", "application/json"),
            ],
            b"{\"note\":\"```\"}",
        );
        let mut page: Vec<_> = (1..=60).map(|line| format!("line {line}")).collect();
        page[39] = format!(
            "{}\"owner\":\"someone@example.com\"{}",
            "a".repeat(5_000),
            "b".repeat(5_000)
        );
        let response = message(&[("content-type", "text/html")], page.join("\n").as_bytes());
        let id = found(&session, (request, Some(response)), |finding| {
            finding.title = "An order of <b>another</b> user\ncomes back".into();
            finding.also_at = vec![
                "m.example.com".into(),
                format!("api.example.com/a?token={TOKEN}"),
            ];
            finding.detail = "Any id is served, in <pre> and `<b>`.
```
<b>
Impact: none here
```

**Impact:** Everybody reads every order.
## Fix
Check the owner."
                .into();
            finding.evidence = "\"owner\":\"someone@example.com\"".into();
            finding.check = Some(FindingCheck {
                control_id: Uuid::new_v4(),
                control: String::new(),
                signed_id: None,
                shows: vec![],
                sign_in: None,
                control_sign_in: None,
                was_there: true,
                last: Some(Checked {
                    at: "2026-12-24T09:30:00Z".parse().unwrap(),
                    result: Outcome::StillThere,
                    says: "Still there".into(),
                    sent: 3,
                    reproduced: 3,
                    sign_in: None,
                    attack_id: Uuid::new_v4(),
                    control_id: None,
                }),
            });
        })
        .await;

        let (status, report) = report_of(&state, &[id]).await;
        assert_eq!(status, StatusCode::OK);
        let (request, response) = report.split_once("\n2. ").unwrap();
        assert_eq!(
            request,
            "# An order of \\<b>another\\</b> user comes back

Severity: High · Host: shop.example.com · Path: `/orders/1042?access_token=[hidden]`

Also at: `m.example.com`, `api.example.com/a?token=[hidden]`

## Summary

Any id is served, in \\<pre> and `<b>`.
```
<b>
Impact: none here
```

## Steps to reproduce

1. Send this request to `https://shop.example.com`:

````http
POST /orders/1042?access_token=[hidden] HTTP/1.1
host: shop.example.com
authorization: Bearer [hidden]
content-type: application/json

{\"note\":\"```\"}
````

Values that sign in are replaced with `[hidden]`.
"
        );
        let (response, rest) = response.split_once("\n```\n").unwrap();
        let lines: Vec<_> = response.lines().collect();
        assert_eq!(
            lines[..5],
            ["The response shows it:", "", "```http", "HTTP/1.1 200", "…"]
        );
        assert_eq!(lines.last(), Some(&"…"));
        assert!((LINES..LINES + 10).contains(&lines.len()), "{response}");
        let shows = lines.iter().find(|line| line.contains("someone@")).unwrap();
        assert!(shows.starts_with("…aaa") && shows.ends_with("bbb…"));
        assert!(shows.len() < LINE + 10, "{}", shows.len());
        assert!(lines.contains(&"line 39") && lines.contains(&"line 41"));
        assert_eq!(
            rest,
            "
## Retest

Still there, 2026-12-24 09:30 UTC.

## Impact

Everybody reads every order.

## Fix

Check the owner.
"
        );
    }

    #[tokio::test]
    async fn a_report_leaves_out_what_is_not_there() {
        let (state, session) = fixture().await;
        let plain = || message(&[("host", "shop.example.com")], b"");
        let picture = message(&[("content-type", "image/png")], b"\x89PNG\r\n\x1a\n\0\0");
        let binary = found(&session, (plain(), Some(picture)), |_| {}).await;
        let unanswered = found(&session, (picture_request(), None), |finding| {
            finding.title = "No answer".into();
        })
        .await;
        let gone = found(&session, (plain(), None), |finding| {
            finding.title = "No request".into();
            finding.record_id = Uuid::new_v4();
        })
        .await;

        let (_, report) = report_of(&state, &[binary, unanswered, gone]).await;
        let reports: Vec<_> = report.split("\n# ").collect();
        assert_eq!(reports.len(), 3, "{report}");
        assert!(reports[0].contains(
            "\n2. The response:\n\n```http\nHTTP/1.1 200\ncontent-type: image/png\n\n[binary body, 10 bytes]\n```\n"
        ));
        assert!(reports[1].contains("\n\n[binary body, 3 bytes]\n```\n"));
        assert!(!reports[1].contains("\n2. "));
        for heading in ["Summary", "Retest", "Impact", "Fix"] {
            assert!(!report.contains(&format!("## {heading}")), "{report}");
        }
        assert_eq!(report.matches("## Steps to reproduce").count(), 2);

        let nobody = Uuid::new_v4();
        assert_eq!(
            report_of(&state, &[binary, nobody]).await,
            (
                StatusCode::NOT_FOUND,
                format!("There is no finding {nobody}.")
            )
        );
        assert_eq!(
            report_of(&state, &vec![binary; MOST + 1]).await.0,
            StatusCode::BAD_REQUEST
        );
    }

    fn picture_request() -> MessageRecord {
        message(&[("content-type", "image/png")], b"\xff\0\xfe")
    }

    /// Who can repair it has to know that a secret is there, and not the secret.
    #[tokio::test]
    async fn a_report_says_where_a_secret_is_and_not_the_secret() {
        let (state, session) = fixture().await;
        // Split so secret scanning does not take a test sample for a leaked key.
        let github = concat!("ghp", "_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
        let slack = concat!("xoxb", "-112233445566-a1B2c3D4e5F6");
        let line = "Qm9vCg7xYz3Kq8Lw".repeat(4);
        let [begin, end] = ["BEGIN", "END"].map(|at| format!("-----{at} EC PRIVATE KEY-----"));
        let jwt = concat!(
            "eyJhbGciOiJIUzI1NiJ9",
            ".eyJzdWIiOiI3In0",
            ".c2lnbmF0dXJlLXRlc3Q"
        );
        for (title, evidence, page, shown) in [
            (
                "GitHub Personal Access Token detected in response",
                github,
                format!("const a=1,t=\"{github}\";\nconst u='{slack}';"),
                "const a=1,t=\"ghp_[hidden]\";\nconst u='xoxb[hidden]';".to_string(),
            ),
            // The agent writes one of its own, and can quote it.
            (
                "The script has a token",
                "const a",
                format!("const a=1,t=\"{github}\";"),
                "const a=1,t=\"ghp_[hidden]\";".to_string(),
            ),
            (
                "Private Key detected in response",
                &begin,
                format!("one\n{begin}\n{line}\n{line}\n{end}\ntwo"),
                format!("one\n{begin}\n[hidden]\n{end}\ntwo"),
            ),
            (
                "Google Cloud service account key detected in response",
                &begin,
                format!("k(\"{begin}\\n{line}\\n{end}\")"),
                format!("k(\"{begin}\\n[hidden]\\n{end}\")"),
            ),
            (
                "Resident registration number in response",
                "******-1******",
                "<td>900101-1234568</td>\n<td>020202-3456789</td>".to_string(),
                "<td>[hidden]-[hidden]</td>\n<td>[hidden]-[hidden]</td>".to_string(),
            ),
            (
                "Connection string with password detected in response",
                "Server=db",
                "Server=db.example.com;User ID=sa;Password=Sunshine2Sunshine2;Encrypt=True"
                    .to_string(),
                "Server=db.example.com;User ID=sa;Password=[hidden];Encrypt=True".to_string(),
            ),
            (
                "MongoDB connection string detected in response",
                "mongodb://",
                "uri: 'mongodb://app:pw@db.example.com/shop', pool: 5".to_string(),
                "uri: 'mong[hidden]', pool: 5".to_string(),
            ),
            (
                "Password detected in response",
                "password",
                "{\"password\":\"correct horse 9 battery\",\"id\":1}".to_string(),
                "{\"password\":\"[hidden]\",\"id\":1}".to_string(),
            ),
            (
                "Azure Storage/SAS Key detected in response",
                "AccountKey",
                format!("AccountName=shop;AccountKey={line};x"),
                "AccountName=shop;AccountKey=Qm9v[hidden];x".to_string(),
            ),
            (
                "JWT without expiration",
                jwt,
                format!("{{\"access\":\"{jwt}\"}}"),
                "{\"access\":\"eyJh[hidden]\"}".to_string(),
            ),
            (
                "One-time code or reset link in the answer",
                "\"otp\":\"",
                format!(
                    "{{\"otp\":\"482913\",\"smsCode\":482913,\"resetLink\":\"https://example.com/r/{}\"}}",
                    &line[..20]
                ),
                "{\"otp\":\"[hidden]\",\"smsCode\":[hidden],\"resetLink\":\"[hidden]\"}"
                    .to_string(),
            ),
            (
                "Password hash in response",
                "\"passwordHash\":\"$2b$",
                format!(
                    "[{{\"id\":7,\"passwordHash\":\"$2b$12${}\"}},{{\"password_hash\":\"{}\"}}]",
                    &line[..53],
                    "9f86d081".repeat(8)
                ),
                "[{\"id\":7,\"passwordHash\":\"[hidden]\"},{\"password_hash\":\"[hidden]\"}]"
                    .to_string(),
            ),
            (
                "Basic credentials in response",
                "btoa(\"svc:",
                "x=btoa(\"svc:Nq72kLm0xZ\");h['Authorization']='Basic c3ZjOk5xNzJrTG0weFo='"
                    .to_string(),
                "x=btoa(\"svc:[hidden]\");h['Authorization']='Basic [hidden]'".to_string(),
            ),
            // The other parts of an RSA key are enough to make `d`.
            (
                "Private key of a JWK in response",
                "\"d\":\"Qm9v",
                ["n", "d", "p", "q", "dp", "dq", "qi", "k"]
                    .map(|part| format!("\"{part}\":\"{line}\""))
                    .join(",\n"),
                format!("\"n\":\"{line}\",\n")
                    + &["d", "p", "q", "dp", "dq", "qi", "k"]
                        .map(|part| format!("\"{part}\":\"[hidden]\""))
                        .join(",\n"),
            ),
            (
                "Azure link can change a whole container",
                "sp=rwdl&sr=c&sig=",
                format!(
                    "{{\"href\":\"https://example.com/docs?sp=rwdl&sr=c&sig={}%3D&a=1\"}}",
                    &line[..40]
                ),
                "{\"href\":\"https://example.com/docs?sp=rwdl&sr=c&sig=[hidden]&a=1\"}"
                    .to_string(),
            ),
            // The policy works with its signature alone.
            (
                "Upload policy allows any file name",
                "eyJleHBpcmF0aW9u",
                format!(
                    "{{\"policy\":\"eyJleHBpcmF0aW9u\",\"signature\":\"{line}\",\n\"x-amz-signature\": \"{line}\"}}<input name=\"signature\" value=\"{line}\">"
                ),
                "{\"policy\":\"eyJleHBpcmF0aW9u\",\"signature\":\"[hidden]\",\n\"x-amz-signature\": \"[hidden]\"}<input name=\"signature\" value=\"[hidden]\">"
                    .to_string(),
            ),
            // It signs nobody in.
            (
                "Internal IP address detected in response",
                "10.1.2.3",
                "{\"host\":\"10.1.2.3\"}".to_string(),
                "{\"host\":\"10.1.2.3\"}".to_string(),
            ),
        ] {
            let answer = message(&[("content-type", "text/plain")], page.as_bytes());
            let id = found(&session, (message(&[], b""), Some(answer)), |finding| {
                finding.title = title.into();
                finding.evidence = evidence.into();
                finding.detail = format!("It has `{github}`.");
            })
            .await;
            let (_, report) = report_of(&state, &[id]).await;
            let answer = format!("\ncontent-type: text/plain\n\n{shown}\n```\n");
            assert!(report.contains(&answer), "{title}: {report}");
            assert!(report.contains("It has `ghp_[hidden]`."), "{report}");
            assert!(report.contains("are replaced with `[hidden]`"), "{report}");
        }
    }

    /// A file that a server gave out has passwords of each kind in it. What is
    /// between the marks is none of the report's.
    #[tokio::test]
    async fn a_report_of_a_file_has_none_of_its_passwords() {
        let (state, session) = fixture().await;
        let long = "Qm9vCg7xYz3Kq8Lw".repeat(6);
        let (php, env) = ("PHP source code in response", ".env file exposed");
        for (title, page) in [
            (php, "<?php\n$pass = '«made-up 9»';\n$db = [\"db_password\" => \"«made-up 9»\", 'port' => 3306];"),
            (php, "<?php define( 'AUTH_KEY', '«made-up 9»' );\n$c = mysqli_connect(«'db01', 'shop', 'made-up'»);\n$p = $_POST['pass'];"),
            // A name of one can stand where the value of another would.
            (php, "<?php $a = ['password', '«secret»' => '«made-up»'];"),
            (env, "{\"a\":\"password=«token=»'«made-up»'\"}"),
            // As highlight_file prints it, in a string of JSON, and out of
            // `php://filter`.
            (php, "&lt;?php&nbsp;$pass</span><span style=\"color: #007700\">&nbsp;=&nbsp;</span><span style=\"color: #DD0000\">'«made-up»'</span>;"),
            (php, "{\"text\":\"<?php\\n$pass = \\\"«made-up»\\\";\\n\"}"),
            (php, "<div>Qm9vCg7xYz3Kq8LwQm9v«LONG»</div>"),
            (php, "<?cuc\n$cnff = '«znqr-hc»';"),
            (php, "<?php $pass = '«made-up»'; // <?cuc $cnff = '«znqr-hc»';"),
            (php, "<?cuc $cnff = '«znqr-hc»'; // <?php $pass = '«made-up»';"),
            (php, "{\"a\":\"<?php $pass = '«made-up»'; // <?cuc $cnff = '«znqr-hc»';\"}"),
            (php, "{\"a\":\"<?cuc $cnff = '«znqr-hc»'; // <?php $pass = '«made-up»';\"}"),
            ("Python source code in response", "SECRET_KEY = \"«made-up»\"\nURL = 'mysq«l://shop:made-up@db01/shop»'\ntoken = request.args.get('token')\ndb = sqlite3.connect('orders.db')"),
            ("Shell source code in response", "export PGPASSWORD=«made-up»\nmysqldump -u shop -p«made-up» shop"),
            (env, "DB_PASSWORD=«made-up 9»\nAPP_KEY=«base64:made+up/9=»\nDB_HOST=db01"),
            (env, "DB_PASSWORD=\"«made-up 9»\"\nDB_PASS='«made-up 9»'\nDB_HOST=db01"),
            ("Settings of a Spring app exposed", "    username: shop\n    password: «made-up»\n    port: 1"),
            ("appsettings.json file exposed", "{\"a\":\"Server=db01;User Id=shop;Password=«made-up»;\"}"),
            ("web.config file exposed", "<add key=\"ApiSecret\" value=\"«made-up»\" />\n<machineKey validationKey=\"«made-up»\" />"),
            ("Login of a package registry exposed", "//npm.example.com/:_authToken=«made-up»"),
            ("Login of a Docker registry exposed", "{\"auths\":{\"example.com\":{\"auth\":\"«LONG»\"}}}"),
            ("Login of a Kubernetes cluster exposed", "- user:\n    client-key-data: «LONG»\n    token: «made-up»"),
            ("Kubernetes secret exposed", "kind: Secret\nmetadata:\n  name: shop\ndata:\n  url: «bWFkZS11cA==»"),
            ("Login of a Git server exposed", "https://shop:«made-up»@git.example.com"),
            (".netrc file exposed", "machine example.com login shop password «made-up»"),
            ("Login of a database exposed", "db01:5432:shop:shop:«made-up»"),
            ("tomcat-users.xml file exposed", "<user username=\"a\" password=\"«made-up»\" roles=\"manager-gui\"/>"),
            ("Terraform state exposed", "\"instance_class\": \"db.t3\",\n\"password\": \"«made-up»\","),
            ("History of a shell exposed", "cd /srv\nmysql -u root -p«made-up» shop\ncurl -u shop:«made-up» https://example.com/"),
            ("Password hash file exposed", "root:«$6$abcdefgh$LONG»:19000:0:99999:7:::\nadmin:«$apr1$abcdefgh$LONG»"),
            ("Database dump exposed", "INSERT INTO users VALUES (1,'someone@example.com','«$2y$10$LONG»');"),
            // The rule for passwords reads on to the quote.
            ("Environment of a process in response", "{\"text\":\"PATH=/bin\\u0000DB_PASSWORD=«made-up\\u0000HOME=/root»\"}"),
            ("phpinfo() page exposed", "<tr><td class=\"e\">DB_PASSWORD </td><td class=\"v\">«made-up» </td></tr>"),
            // A table has them under a name in its first line, whatever they
            // are and whatever the finding is about.
            ("Passwords in a table in response", "id,name,password\n1,Ann,«made-up-7Q»\n2,Bob,«sunshine»\n3,\"Carl, C\",\"«a,\"\"b»\"\n4,Dan,«1»\n5,Eve,\n6,Finn"),
            ("A list of users", "login;pwd_hash;role\nann;«made up»;admin"),
            // A type stands between the name and the value.
            ("TypeScript source code in response", "const password: string = '«made-up»';\nexport const DB_PASSWORD = «`made-up`;»\nif (password === '«made-up»') {}"),
            ("Rust source code in response", "pub const PASSWORD: &str = \"«made-up»\";"),
            ("Clojure source code in response", "(ns shop.db)\n(def password \"«made-up»\")"),
            ("Go source code in response", "var password string = \"«made-up»\""),
            ("Swift source code in response", "let password: String = \"«made-up»\""),
            // The files with a login in them, each in its own form.
            ("Login in a settings file exposed", ": PSK \"«made up»\"\nann : EAP \"«made-up»\"\n: RSA a.key \"«made-up»\""),
            ("Login in a settings file exposed", "network={\n\tssid=\"shop\"\n\tpsk=\"«made-up»\"\n}"),
            ("Login in a settings file exposed", "requirepass «made-up»\nmasterauth «made-up»"),
            ("Login in a settings file exposed", "<Host>db01</Host>\n<Pass encoding=\"«base64»\">«bWFkZQ==»</Pass>"),
            ("WireGuard key in response", "PrivateKey = «bWFkZS11cA=»\nPublicKey = bWFk\nPresharedKey = «bWFkZS11cA=»"),
            ("Settings of a Java app exposed", "<property name=\"password\"><value>«made-up»</value></property>"),
            ("Password in XML in response", "<a><user>ann</user><password>«made up»</password><Token>«a»</Token></a>"),
            ("Environment of a process exposed", "SMTP_HOST=db01\nSMTP_PW=«made-up»"),
            // Behind a letter, a type or a call, and in a list.
            ("Python source code in response", "app.secret_key = b'«made-up»'\nJWT_SECRET = r\"«made-up»\"\nTOKEN = f\"«made-up»\"\nPASSWORDS = [\"«made-up»\", \"«word»\"]\nDB_PASSWORD = os.getenv(\"DB_PASSWORD\", \"«made-up»\")\nUSERS = {\"ann\": \"«Made-Up-9»\"}\nNAME = 'orders'"),
            ("C# source code in response", "var password = @\"«made-up»\";\nvar token = $\"«made-up»\";\nvar name = @\"orders\";"),
            ("Go source code in response", "const dsn = \"root:«made-up»@tcp(db:3306)/shop\"\nvar jwtKey = []byte(\"«made-up»\")\nvar local = \"shop:«made/up»@unix(/tmp/a.sock)/shop\""),
            ("PHP source code in response", "$auth = base64_encode('«ann:made-up»');\nlogin('ann', '«Made-Up-9»');\n$dsn = 'host=db01;password=«made-up»';"),
            // In several lines.
            ("PHP source code in response", "$password = <<<EOT\n«kettle\n»EOT;\n$name = 'orders';"),
            ("Python source code in response", "PASSWORD = \"\"\"«\nkettle\n»\"\"\"\nSECRET = ('«kettle»'\n          '«teapot»')\nNAME = 'orders'"),
            ("Settings with a password exposed", "app:\n  api-key: «|»\n    «kettle»\n  signers:\n    - «teapot»\n  hosts:\n    - db01"),
            ("appsettings.json file exposed", "{\"Default\":\"Server=db01;Password=«kettle»\",\"Jwt\":{\"Issuer\":\"«shop»\",\"Key\":\"«teapot»\"},\"Host\":\"db01\"}"),
            ("History of a shell exposed", "openssl enc -aes-256-cbc -k «kettle» -in a"),
            ("MongoDB connection string detected in response", "const app = express();\nconst secret = Buffer.from('«kettle»');\nconst name = 'orders';"),
            ("Ruby source code in response", "TOKEN = %q(«Made-Up-9»)\nNAME = %q(orders)"),
            // What no word of a list tells: in the settings of a server the
            // values that are known to be harmless are those that stay.
            (env, "APP_NAME=shop\nMASTERKEY=«kettle»\nADMIN_PIN=«482913»\nSENTRY_DSN=«https://abc@example.com/1»\nDEBUG=true\nWORKERS=4\nPUSHER_CRED=«x»\nDB_PORT=5432\nREDIS_URL=redis://db01:6379"),
            ("Settings of a Spring app exposed", "shop.name=orders\nshop.signing=«kettle»\nserver.port=8080"),
            ("Settings with a password exposed", "db:\n  host: db01\n  bind_pw: «kettle»\n  pepper: \"«kettle»\"\nlog:\n  level: info"),
            ("Docker Compose file with a password exposed", "  image: mysql:8\n  command: [\"app\",\"--password\",\"«made-up»\"]\n  environment:\n    - DB_HOST=db01\n    - PEPPER=«kettle»"),
            ("Database dump exposed", "INSERT INTO users VALUES (1,'ann@example.com','«Made-Up-9»');"),
            ("Settings of a network device exposed", "version 15.2\nhostname edge-r1\nenable secret «5 $1$mERr$LONG»\nusername ann privilege 15 password «0 kettle»\nradius-server key «kettle»\ncrypto isakmp key «monkey» address 203.0.113.7\nsnmp-server community «kettle» RO\nsnmp-server host 10.0.0.9 version 2c «kettle»\ninterface GigabitEthernet0/1\n ip ospf message-digest-key «1 md5 kettle»\nend"),
            ("Settings of a network device exposed", "hostname \"sw1\"\nsnmp-server community \"«kettle»\" unrestricted\nradius-server host 10.0.0.9 key \"«kettle»\""),
            ("Settings of a network device exposed", "/interface ovpn-server server\nset enabled=yes ipsec-secret=«kettle use-ipsec=yes»\n/snmp community\nset [ find default=yes ] name=«kettle»\n/ip address\nadd address=10.0.0.1/24 interface=ether1"),
            ("Settings of a network device exposed", "#\nsysname core1\nsnmp-agent community read cipher «kettle»\nospf 1\n authentication-mode md5 1 cipher «teapot»"),
            ("Settings of a network device exposed", "config system snmp community\n    edit 1\n        set name \"«kettle»\"\n    next\nend\nconfig wireless-controller vap\n    set ssid \"shop\"\n    set passphrase «teapot»\nend"),
            ("Settings of a network device exposed", "<pfsense>\n<version>21.7</version>\n<rocommunity>«kettle»</rocommunity>\n<prv>«LONG»</prv>\n<tls>«kettle»</tls>\n</pfsense>"),
            ("Settings of a network device exposed", "set system host-name edge\nset snmp community «kettle» authorization «read-only»\nset security ike policy p pre-shared-key «ascii-text \"kettle\"»"),
            ("History of a shell exposed", "cd /srv\nredis-cli -a «made-up» ping\nldapsearch -x -w «made-up» -b dc=x\nsmbclient //fs/a -U ann%«made-up»\nsqlplus ann/«made-up»@db01\necho \"«kettle»\" | sudo -S ls\n./deploy --token «kettle --host db01»\nmysqladmin -u root password «kettle»"),
            ("Password of a command in response", "+ docker login -u ci -p «made-up» example.com\n+ ./deploy --token «kettle» --host db01"),
            ("Password in a setting in response", "[{\"name\":\"DB_PASSWORD\",\"value\":\"«Made-Up-9»\"},{\"name\":\"DB_PASS\",\"value\":\"«kettle»\"},{\"name\":\"DB_HOST\",\"value\":\"db01\"}]"),
            // It is about no file, and says so of itself.
            ("Verbose answer", "password = 'made-up'"),
        ] {
            let page = page.replace("LONG", &long);
            let mut parts = page.split(['«', '»']).enumerate();
            let shown = parts.clone().map(|(at, part)| if at % 2 == 1 { "[hidden]" } else { part });
            let shown = format!("\ncontent-type: text/plain\n\n{}\n```\n", shown.collect::<String>());
            let body: String = parts.by_ref().map(|(_, part)| part).collect();
            let answer = message(&[("content-type", "text/plain")], body.as_bytes());
            let id = found(&session, (message(&[], b""), Some(answer)), |finding| {
                finding.title = title.into();
                finding.detail = "It has the passwords of the server.".into();
                // Two of one kind on a host are one finding.
                finding.host = format!("{}.example.com", finding.id);
            })
            .await;
            let (_, report) = report_of(&state, &[id]).await;
            assert!(report.contains(&shown), "{title}: {report}\nnot as {shown}");
            // What Sniper says of it, and the request, are not the file.
            let (says, _) = report.split_once("\n2. ").unwrap();
            assert!(says.starts_with(&format!("# {title}\n")), "{says}");
            assert!(says.contains("It has the passwords of the server."), "{says}");
            assert!(says.contains("=[hidden] HTTP/1.1\n"), "{says}");
        }
    }

    /// The first line of a table says what its cells are, and a finding deep in
    /// one shows the lines around it.
    #[tokio::test]
    async fn a_report_of_a_place_deep_in_a_table_has_none_of_its_passwords() {
        let (state, session) = fixture().await;
        let row = |at: usize| format!("{at},ann{at},kettle-{at}-ä,here\n");
        let table = "id,name,password,note\n".to_string();
        let table = table + &(1000..5000).map(row).collect::<String>();
        for at in [1000, 1003, 1500, 3000, 4990, 4999] {
            let table = table.replace(&format!("-{at}-ä,here"), &format!("-{at}-ä,needle"));
            let answer = message(&[("content-type", "text/csv")], table.as_bytes());
            let id = found(&session, (message(&[], b""), Some(answer)), |finding| {
                finding.title = format!("Something at {at}");
                finding.evidence = "needle".into();
            })
            .await;
            let (_, report) = report_of(&state, &[id]).await;
            assert!(
                report.contains(&format!("{at},ann{at},[hidden],needle\n")),
                "{report}"
            );
            assert!(!report.contains("kettle"), "{report}");
        }
    }

    /// A long body is cut before it is looked through, and the cut can part a
    /// value from its name.
    #[tokio::test]
    async fn a_sign_in_that_was_cut_in_two_is_hidden() {
        let (state, session) = fixture().await;
        let secret = "q8Zr2LkP9xVb7NwT4mYc6HsD1fGj3KaE5uRo0iQp";
        for before in (0..secret.len()).step_by(4) {
            // Lines so long that the first after the cut is among those shown.
            let line = "a".repeat(2_047) + "\n";
            let filler = line.repeat(8);
            let filler = &filler[before..];
            let page = format!("x = {secret}\n{filler}needle");
            let page = message(&[("content-type", "text/plain")], page.as_bytes());
            let id = found(&session, (message(&[], b""), Some(page)), |finding| {
                finding.title = format!("Cut {before}");
                finding.evidence = "needle".into();
            })
            .await;
            let (_, report) = report_of(&state, &[id]).await;
            assert!(report.contains("needle"), "{report}");
            assert!(
                !report.contains(&secret[secret.len() - 12..]),
                "{before}: {report}"
            );
        }
    }

    /// Only the first line of a key says what it is.
    #[tokio::test]
    async fn the_end_of_a_long_private_key_is_hidden() {
        let (state, session) = fixture().await;
        let key = "lQVYBGcAAAABDAC7\n".repeat(1_200);
        let page = format!("-----BEGIN PGP PRIVATE KEY BLOCK-----\n\n{key}-----END\nneedle");
        let page = message(&[("content-type", "text/plain")], page.as_bytes());
        let id = found(&session, (message(&[], b""), Some(page)), |finding| {
            finding.evidence = "needle".into();
        })
        .await;
        let (_, report) = report_of(&state, &[id]).await;
        assert!(report.contains("needle"), "{report}");
        assert!(!report.contains("lQVYBG"), "{report}");
    }

    /// The CLI prints it, and a terminal acts on some characters.
    #[tokio::test]
    async fn a_report_has_no_control_characters() {
        let (state, session) = fixture().await;
        let page = message(
            &[("content-type", "text/plain")],
            b"one\r\n\x1b]0;title\x07two",
        );
        let id = found(&session, (message(&[], b""), Some(page)), |finding| {
            finding.evidence = "two".into()
        })
        .await;
        let (_, report) = report_of(&state, &[id]).await;
        assert!(
            report.contains("\none\n\u{fffd}]0;title\u{fffd}two\n"),
            "{report:?}"
        );
    }
}
