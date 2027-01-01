//! Findings as a report in Markdown, ready to paste where a bug is told to the
//! people who can fix it. It has only what the finding, its request and its control
//! say, and no value that signs in, nor the secret that a finding is about.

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
    access::inputs::{self, Secret, Sought},
    agent::hidden::{from_its_key, Unseen, CUT},
    api::{finding_of, resolve_read_session_for_optional_id},
    model::{BodyEncoding, HeaderRecord, MessageRecord, TransactionRecord},
    scanner::{self, ScannerFinding},
    session::SessionContext,
    sign_ins::may_sign_in,
    state::AppState,
    store::host_without_default_port,
};

/// Bytes of a body at most that is looked through for a file with whole ones.
pub(crate) const TO_CLEAN: usize = 5_000_000;
/// How many findings one report has.
const MOST: usize = 100;
/// The lines of a response around what shows the bug.
const LINES: usize = 30;
/// Those on either side of it, where a rule found it by itself.
const BESIDE: usize = 2;
/// Stands for a value that signs in, as `inputs` writes it.
const HIDDEN: &str = "[hidden]";
/// Stands for lines that are left out.
const CUT_OUT: &str = "[...]";
/// Stands for a body that can have more secrets than anybody finds.
const LEFT_OUT: &str = "[The body is left out: it can have passwords.]";
/// Bytes of a line. A page can be one line.
const LINE: usize = 400;
/// Bytes of a request's body, and of a response's on either side of the bug.
const BODY: usize = 16 * 1024;
/// Bytes of a value at least that is hidden in the words of a finding too: a PIN or a year
/// can be another number there.
const A_VALUE: usize = 8;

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
    let mut titles = vec![finding.title.clone(), finding.title_now().to_string()];
    let hide = async |text: String, head: usize, titles: &[String]| {
        let text = text.replace('\0', " ");
        let unseen = state.unseen_in(session, &text).await;
        blanked(&text, head, titles, &unseen)
    };
    // A password that its page or its place tells, and no name.
    let secrets_of = async |row: &TransactionRecord| {
        let fields = inputs::password_fields(session, row).await;
        inputs::secrets_to_hide(row, &fields)
    };
    let mut secrets = match &record {
        Some(it) => secrets_of(it).await,
        None => Vec::new(),
    };
    // What one step signs in with or is given, the next one sends, and can send where no
    // name tells what it is. So what is hidden in one of them is hidden in all.
    let mut before = Vec::new();
    if let (Some(steps), Some(last)) = (&finding.steps, &record) {
        for step in &steps.before {
            before.push((step, session.store.get(step.record_id).await));
        }
        let rows = before.iter().filter_map(|(_, row)| row.as_ref());
        let mut rows: Vec<_> = rows.chain([last]).cloned().collect();
        for row in &mut rows {
            secrets.extend(secrets_of(row).await);
            as_the_site_answered(row);
            titles.extend(scanner::scan_for_report(row).into_iter().map(|it| it.title));
            read_body(&mut row.request);
            row.response.as_mut().map(read_body);
        }
        titles.sort();
        titles.dedup();
        // The report has the names of the values that a step takes, and one of these can
        // tell what no name in a request does.
        let run = session.sequence.newest_run_with(last.id).await;
        let results = run.iter().flat_map(|(run, at)| &run.step_results[..*at]);
        let taken: Vec<_> = results.flat_map(|it| &it.extracted).collect();
        for (name, value) in &taken {
            let named = serde_json::json!({ *name: value }).to_string();
            if inputs::is_of_an_account(name) || hide(named, 0, &titles).await.contains('\0') {
                secrets.push(inputs::to_hide(value.to_string()));
            }
        }
        for row in &rows {
            for is_request in [true, false] {
                let Some((text, start)) = message(row, is_request) else {
                    continue;
                };
                let shown = hide(text.clone(), start, &titles).await;
                let named = scanner::named(&text[start..]);
                let named = named.into_iter().map(|it| text[start..][it].to_string());
                let hidden = zeroed(&text, &shown).into_iter().chain(named);
                // A short one can be another number, but for what the next step sends.
                let is_sent = |it: &String| taken.iter().any(|(_, value)| *value == it);
                let hidden = hidden.filter(|it| it.len() >= A_VALUE || is_sent(it));
                secrets.extend(hidden.map(inputs::to_hide));
            }
        }
    }
    let title: Vec<_> = finding.title_now().split_whitespace().collect();
    let mut title = hide(title.join(" "), 0, &titles).await;
    let (says, note) = finding.detail_now();
    let mut detail = hide(says.to_string(), 0, &titles).await;
    let mut note = hide(note.to_string(), 0, &titles).await;
    let path = hide(inputs::without(&finding.path, &secrets), 0, &titles).await;
    let host = host_without_default_port(&finding.host, &finding.scheme);
    let mut place_of_it = format!(
        "Severity: {:?} · Host: {host} · Path: {}\n",
        finding.severity_now(),
        code(&cut_line(&path, 0)),
    );
    if !finding.also_at.is_empty() {
        let also = hide(finding.also_at.join("\n"), 0, &titles).await;
        let also: Vec<_> = also.lines().map(|at| code(&cut_line(at, 0))).collect();
        place_of_it += &format!("\nAlso at: {}\n", also.join(", "));
    }

    let (mut steps, mut rest) = (String::new(), String::new());
    // The number of the step that the answer is.
    let mut next = before.len() + 2;
    // What is hidden in the request and in its answer.
    let mut hidden: Vec<String> = secrets.iter().map(|it| it.value.clone()).collect();
    let check = finding.check.as_ref();
    // A request as it goes out, with what is hidden in it.
    let request_of = async |row: &TransactionRecord, titles: &[String]| {
        let (mut text, start) = message(row, true).unwrap_or_default();
        keep_around(&mut text, start, start);
        let request = hide(text.clone(), start, titles).await;
        let hidden = zeroed(&text, &request);
        let host = host_without_default_port(&row.host, &row.scheme);
        let to = format!("Send this request to `{}://{host}`", row.scheme);
        (to, fenced(&request), hidden)
    };
    // Whose a request is: by the name of its sign-in, or of nobody.
    let whose = async |name: Option<&String>, headers: &[HeaderRecord], sent: &str| {
        let is_open = || !may_sign_in(headers) && !sent.contains('\0') && !sent.contains(HIDDEN);
        match name {
            Some(name) => format!(" as {}", without_tags(&hide(name.clone(), 0, &[]).await)),
            None if is_open() => " signed out".to_string(),
            None => String::new(),
        }
    };
    let mut control = None;
    if let Some(check) = check.filter(|_| record.is_some()) {
        control = session.store.get(check.control_id).await.zip(Some(check));
    }
    if let Some(mut record) = record {
        let is_changed = as_the_site_answered(&mut record);
        // What one finding of an answer hides, the report of each other does.
        let also = scanner::scan_for_report(&record);
        titles.extend(also.iter().map(|it| it.title.clone()));
        titles.sort();
        titles.dedup();
        let size = record.response.as_ref().map_or(0, |it| it.body_size);
        let response = record.response.as_mut();
        // Whether the line of the finding is still that line. `&` reads both.
        let is_as_scanned =
            !read_body(&mut record.request) & !response.is_some_and(read_body) & !is_changed;

        inputs::hide(&mut record, &secrets);
        let (to, request, its) = request_of(&record, &titles).await;
        hidden.extend(its);
        let sign_in = control.as_ref().map(|(_, it)| &it.sign_in);
        let sign_in = sign_in.or(finding.steps.as_ref().map(|it| &it.sign_in));
        let who = match sign_in {
            Some(name) => whose(name.as_ref(), &record.request.headers, &path).await,
            None => String::new(),
        };
        steps = "\n## Steps to reproduce\n".to_string();
        for (at, (step, row)) in before.into_iter().enumerate() {
            let number = at + 1;
            let Some(mut row) = row else {
                steps += &format!("\n{number}. The request of this step is no longer in HTTP.\n");
                continue;
            };
            as_the_site_answered(&mut row);
            read_body(&mut row.request);
            inputs::hide(&mut row, &secrets);
            let (to, request, its) = request_of(&row, &titles).await;
            hidden.extend(its);
            let sent = hide(row.path.clone(), 0, &titles).await;
            let who = whose(step.sign_in.as_ref(), &row.request.headers, &sent).await;
            let status = row.status.map_or("no answer".into(), |it| it.to_string());
            let mut got = format!("It gets {status}.");
            if !step.takes.is_empty() {
                let names: Vec<_> = step.takes.iter().map(|it| code(it)).collect();
                got += &format!(" Take {} from the answer.", names.join(", "));
            }
            steps += &format!("\n{number}. {to}{who}:\n\n{request}\n{got}\n");
        }
        steps += &format!("\n{}. {to}{who}:\n\n{request}", next - 1);
        if let Some((mut text, start)) = message(&record, false) {
            // Where the rule itself saw it.
            let mut same = also.iter().filter(|it| {
                is_as_scanned && it.title == finding.title && it.evidence == finding.evidence
            });
            let known = same.find_map(|it| it.location.clone());
            let known = known.filter(|location| location.side == "response");
            let location = (known.clone())
                .or_else(|| finding.location.clone().filter(|_| is_as_scanned))
                .or_else(|| scanner::infer_finding_location(&record, finding))
                .filter(|location| location.side == "response");
            let line = location.as_ref().and_then(|location| location.line);
            let mut shows = if location.is_some() { " shows it" } else { "" }.to_string();
            // Nobody finds each secret of a file, so its report has no line of it.
            let is_left_out = start < text.len()
                && (scanner::can_have_passwords(finding)
                    || also.iter().any(scanner::is_of_all_of_an_answer));
            let was_at = place(&text, line.unwrap_or(1), finding);
            // Of all of a body: its first line can say what a table has.
            let secrets = scanner::named(&text[start..]);
            hidden.extend(
                secrets
                    .iter()
                    .map(|it| text[start..][it.clone()].to_string()),
            );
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
            let mut shown = hide(text.clone(), start, &titles).await.into_bytes();
            for secret in secrets {
                let place = |it: usize| (start + it + at).saturating_sub(was_at);
                let from = place(secret.start).max(kept.start);
                let to = place(secret.end).min(kept.end);
                if from < to {
                    shown[from..to].fill(0);
                }
            }
            let shown = String::from_utf8(shown).expect("whole letters");
            hidden.extend(zeroed(&text, &shown));
            let shown = if is_left_out {
                let above = text[..start].matches('\n').count();
                // Nothing else leads to it, so none that was only looked for.
                let line = known.and_then(|location| location.line);
                if let Some(line) = line.filter(|line| *line > above) {
                    shows += &format!(" in line {} of its body", line - above);
                }
                shows += &format!(" ({size} bytes)");
                format!("{}\n\n{LEFT_OUT}", beside(&shown[..start], start, 0))
            } else if finding.outlives_rescan() {
                around(&shown, at)
            } else {
                beside(&shown, start, at)
            };
            rest += &format!("\n{next}. The response{shows}:\n\n{}", fenced(&shown));
            next += 1;
        }
        if let Some((mut control, check)) = control {
            as_the_site_answered(&mut control);
            let fields = inputs::password_fields(session, &control).await;
            let secrets = inputs::secrets_to_hide(&control, &fields);
            let also = scanner::scan_for_report(&control);
            titles.extend(also.into_iter().map(|it| it.title));
            let sent = format!("{} {}", control.method, control.path);
            let sent = inputs::without(&sent, &secrets);
            let mut shown = hide(sent.clone(), 0, &titles).await;
            hidden.extend(secrets.into_iter().map(|it| it.value));
            hidden.extend(zeroed(&sent, &shown));
            blot([&mut shown], hidden.clone());
            let headers = &control.request.headers;
            let who = whose(check.control_sign_in.as_ref(), headers, &shown).await;
            let answered = control.response.and(control.status);
            let answered = answered.map_or("no answer".into(), |it| it.to_string());
            rest += &format!(
                "\n{next}. What is normal: {}{who} gets {answered}.\n",
                code(&cut_line(&shown, 0)),
            );
        }
    }
    let checked = check.map(|it| &it.last);
    let checked = checked.or(finding.steps.as_ref().map(|it| &it.last));
    if let Some(last) = checked.and_then(Option::as_ref) {
        let at = last.at.format("%Y-%m-%d %H:%M");
        rest += &section("Retest", &format!("{}, {at} UTC.", last.says));
    }
    // Who writes a finding names the token that they have read.
    blot([&mut title, &mut detail, &mut note], hidden);
    let [mut summary, mut impact, mut fix] = parts(&detail);
    // Somebody wrote it as an agent writes a detail, or not.
    for (part, more) in [&mut summary, &mut impact, &mut fix]
        .into_iter()
        .zip(parts(&note))
    {
        if !more.trim().is_empty() {
            *part = format!("{}\n\n{more}", part.trim_end());
        }
    }
    let mut head = format!("# {}\n\n{place_of_it}", without_tags(&title));
    head += &section("Summary", &summary);
    head += &steps;
    rest += &section("Impact", &impact);
    rest += &section("Fix", &fix);
    let is_hidden = |text: &&String| text.contains('\0') || text.contains(HIDDEN);
    if [&head, &rest].iter().any(is_hidden) {
        head += "\nValues whose name says that they sign in are replaced with `[hidden]`.\n";
    }
    printable(&(head + &rest))
}

/// Leaves in a row what the site answered, not what a rule or Intercept made of
/// it, and says whether that was another answer.
pub(crate) fn as_the_site_answered(record: &mut TransactionRecord) -> bool {
    let was = record.original_response.take();
    let is_changed = was.is_some();
    if is_changed {
        record.response = was;
        record.status = record.original_status.or(record.status);
    }
    if scanner::response_is_snipers_own(record) {
        record.response = None;
    }
    is_changed
}

/// A text with zeros for what is hidden in it. Its first `head` bytes are headers.
fn blanked(text: &str, head: usize, titles: &[String], unseen: &Unseen) -> String {
    let mut shown = unseen.blank(text, head).into_bytes();
    for secret in titles.iter().flat_map(|it| scanner::secrets_in(text, it)) {
        shown[secret].fill(0);
    }
    String::from_utf8(shown).expect("whole letters")
}

/// Hides in a whole row what its report hides, for a file that goes to other
/// people. `unseen` has all that signs in to its session. Says why the body of
/// the request, and that of the answer, is left out.
pub(crate) fn clean(
    record: &mut TransactionRecord,
    secrets: &[Secret],
    unseen: &Unseen,
) -> [Option<&'static str>; 2] {
    let mut why = [None; 2];
    let mut as_they_were = [const { None }; 2];
    let messages = [Some(&mut record.request), record.response.as_mut()];
    for (side, message) in messages.into_iter().enumerate() {
        let Some(message) = message else { continue };
        let is_seen = message.text().is_some_and(|it| !it.contains('\0'));
        let body = &mut message.body_preview;
        if body.is_empty() {
            continue;
        }
        if body.len() > TO_CLEAN {
            why[side] = Some("it is too large to look for sign-ins in it");
        } else if !is_seen && !is_media_without(message, unseen) {
            why[side] = Some("nobody can look for sign-ins in it");
        } else {
            as_they_were[side] =
                Some((message.body_preview.clone(), message.body_encoding.clone()));
        }
        if why[side].is_some() || !is_seen {
            message.body_preview.clear();
            message.body_encoding = BodyEncoding::Utf8;
        }
    }
    let also = scanner::scan_for_report(record);
    let mut titles: Vec<_> = also.iter().map(|it| it.title.clone()).collect();
    titles.sort();
    titles.dedup();
    read_body(&mut record.request);
    if let Some(response) = &mut record.response {
        read_body(response);
        if !response.body_preview.is_empty() && also.iter().any(scanner::is_of_all_of_an_answer) {
            why[1] = Some("it can have passwords");
            response.body_preview.clear();
        }
    }
    let read = |record: &TransactionRecord| {
        let answer = record.response.as_ref();
        [&record.request, answer.unwrap_or(&record.request)].map(|it| it.body_preview.clone())
    };
    let was = read(record);
    inputs::hide(record, secrets);
    let mut hidden: Vec<String> = secrets.iter().map(|it| it.value.clone()).collect();
    for (side, is_request) in [(0, true), (1, false)] {
        let Some((text, start)) = message(record, is_request) else {
            continue;
        };
        let text = text.replace('\0', " ");
        let mut shown = blanked(&text, start, &titles, &unseen.within(&text)).into_bytes();
        if !is_request {
            for secret in scanner::named(&text[start..]) {
                shown[start..][secret].fill(0);
            }
        }
        let shown = String::from_utf8(shown).expect("whole letters");
        hidden.extend(zeroed(&text, &shown));
        if is_request && !record.path.is_empty() {
            let at = record.method.len() + 1;
            record.path = marked(&shown[at..at + record.path.len()]);
        }
        let message = match is_request {
            true => &mut record.request,
            false => record.response.as_mut().expect("it has a text"),
        };
        // From the last one up, as the text can begin with a `Host` that the row lacks.
        let mut end = if start < text.len() { start - 2 } else { start };
        for header in message.headers.iter_mut().rev() {
            let from = end - header.value.len();
            end = from - ": ".len() - header.name.len() - 1;
            header.value = marked(&shown[from..from + header.value.len()]);
        }
        let mut body = &shown[start..];
        let mut read = &*was[side];
        if message.preview_truncated {
            body = body.strip_suffix(CUT).unwrap_or(body);
            read = read.strip_suffix(CUT).unwrap_or(read);
        }
        message.body_preview = marked(body);
        // Byte for byte, whatever its charset is.
        if let Some((preview, encoding)) = as_they_were[side].take().filter(|_| body == read) {
            (message.body_preview, message.body_encoding) = (preview, encoding);
        }
        if why[side].is_some() {
            message.body_preview.clear();
        }
    }
    if let Some(note) = &mut record.user_note {
        *note = blanked(note, 0, &titles, &unseen.within(note));
        blot([note], hidden);
        *note = marked(note);
    }
    why
}

/// Whether a body is a picture, a sound or a font, and no value that signs in
/// stands in it.
fn is_media_without(message: &MessageRecord, unseen: &Unseen) -> bool {
    let kind = message.content_type.as_deref().unwrap_or_default();
    let kind = kind.trim_start().to_ascii_lowercase();
    let is_media = ["image/", "audio/", "video/", "font/"];
    is_media.iter().any(|it| kind.starts_with(it)) && !message.is_still_compressed() && {
        let bytes = message.body_bytes();
        let text: String = bytes.iter().map(|it| char::from(*it)).collect();
        unseen.within(&text).0.is_empty()
    }
}

/// Takes out of the words of a finding too what its messages hide. A longer value
/// comes first, or the end of it stays.
fn blot<const N: usize>(texts: [&mut String; N], mut hidden: Vec<String>) {
    hidden.retain(|it| it.len() >= A_VALUE);
    hidden.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    hidden.dedup();
    let hidden: Vec<_> = hidden.iter().map(|it| Sought::new(it)).collect();
    for text in texts {
        for value in &hidden {
            for at in value.places(text).into_iter().rev() {
                text.replace_range(at, "\0");
            }
        }
    }
}

/// Says where something is hidden.
fn marked(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut last = ' ';
    for letter in text.chars() {
        match letter {
            '\0' if last == '\0' => {}
            '\0' => shown += "[hidden]",
            letter => shown.push(letter),
        }
        last = letter;
    }
    shown
}

/// The parts of a text that are zeros in what is shown of it.
fn zeroed(text: &str, shown: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut at = 0;
    for part in shown.as_bytes().chunk_by(|a, b| (*a == 0) == (*b == 0)) {
        if part[0] == 0 {
            parts.push(text[at..at + part.len()].to_string());
        }
        at += part.len();
    }
    parts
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
    let (mut part, mut is_code, mut fence) = (0, false, "");
    for mut line in detail.lines() {
        let start = line.trim_start();
        let marks = &start[..start.len() - start.trim_start_matches('`').len()];
        // Three do not end what four began.
        let is_fence = marks.len() >= if is_code { fence.len() } else { 3 };
        if is_fence && !is_code {
            fence = marks;
        }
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
    // Or all that comes after it is code.
    if is_code {
        parts[part] += fence;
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

/// The status, the headers, and the lines of the body beside a place in it.
fn beside(text: &str, body: usize, at: usize) -> String {
    let head = text[..body].trim_end().split('\n');
    let mut shown: Vec<_> = head.map(|line| cut_line(line, 0)).collect();
    if body == text.len() {
        return shown.join("\n");
    }
    shown.push(String::new());
    let lines: Vec<_> = text[body..].lines().collect();
    let place = text[body..at.max(body)].matches('\n').count();
    let column = at - text[..at].rfind('\n').map_or(0, |newline| newline + 1);
    // What stands in a header needs none of the body.
    let (from, to) = match at < body {
        true => (0, 0),
        false => (
            place.saturating_sub(BESIDE),
            lines.len().min(place + BESIDE + 1),
        ),
    };
    shown.extend((from > 0).then(|| CUT_OUT.into()));
    for (index, line) in lines.iter().enumerate().take(to).skip(from) {
        shown.push(cut_line(line, if index == place { column } else { 0 }));
    }
    shown.extend((to < lines.len()).then(|| CUT_OUT.into()));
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
        let mut record = TransactionRecord::http(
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
            steps: None,
            also_at: Vec::new(),
            digest: String::new(),
            edit: None,
            hidden: false,
        };
        finding(&mut found);
        record.path = found.path.clone();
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
                leads_to: None,
                sign_in: None,
                control_sign_in: None,
                was_there: true,
                last: Some(Checked {
                    at: "2026-12-24T09:30:00Z".parse().unwrap(),
                    result: Outcome::StillThere,
                    says: "Still there".into(),
                    sent: 3,
                    reproduced: 3,
                    each_time: true,
                    sign_in: None,
                    attack_id: Uuid::new_v4(),
                    control_id: None,
                    before: Vec::new(),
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

Values whose name says that they sign in are replaced with `[hidden]`.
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

    /// Who reads one request alone cannot tell what is wrong with its answer.
    #[tokio::test]
    async fn a_report_says_what_is_normal() {
        const OWN: &str = "Xq7Lm2Vt9Rk4Wz8N";
        let answer = |body: &str| message(&[("content-type", "application/json")], body.as_bytes());
        let cookie = format!("session={OWN}");
        let (signed_in, out) = (&[("cookie", &*cookie)][..], &[][..]);
        // Who sent each, the path of the control with its status, and what is said of the two.
        for (who, sent, path, status, is_at, says) in [
            (
                [Some("sam"), Some("omar")],
                [signed_in, signed_in],
                format!("/orders/2001?access_token={OWN}"),
                Some(403),
                " as sam",
                "`POST /orders/2001?access_token=[hidden]` as omar gets 403.",
            ),
            (
                [Some("sam"), None],
                [signed_in, out],
                "/orders/1042".to_string(),
                Some(401),
                " as sam",
                "`POST /orders/1042` signed out gets 401.",
            ),
            // Signed in by its address, which is the last that anybody would call signed out.
            (
                [Some("sam"), None],
                [signed_in, out],
                format!("/orders/1042?access_token={OWN}"),
                Some(200),
                " as sam",
                "`POST /orders/1042?access_token=[hidden]` gets 200.",
            ),
            // Nobody knows whose it is, or it is of nobody and is given the data.
            (
                [None, None],
                [out, signed_in],
                format!("/reset/{TOKEN}"),
                None,
                " signed out",
                "`POST /reset/[hidden]` gets no answer.",
            ),
        ] {
            let (state, session) = fixture().await;
            let mut control = TransactionRecord::http(
                chrono::Utc::now(),
                "POST".into(),
                "https".into(),
                "shop.example.com:443".into(),
                path.clone(),
                status,
                1,
                message(sent[1], b""),
                status.map(|_| answer("{}")),
                vec![],
                None,
                None,
            );
            // Not what a rule made of it.
            if status.is_some() {
                control.original_response = control.response.clone();
                (control.original_status, control.status) = (status, Some(299));
            }
            let check = FindingCheck {
                control_id: control.id,
                control: format!("POST https://shop.example.com{path}"),
                signed_id: None,
                shows: vec![],
                leads_to: None,
                sign_in: who[0].map(Into::into),
                control_sign_in: who[1].map(Into::into),
                was_there: true,
                last: None,
            };
            let request = || message(sent[0], b"");
            let words = |it: &mut ScannerFinding| {
                it.path = "/orders/1042".into();
                it.detail = format!("Not as {path} is.");
            };
            let id = found(&session, (request(), Some(answer("{}"))), |it| {
                words(it);
                it.check = Some(check.clone());
            })
            .await;
            // It is no longer in HTTP.
            let (_, without) = report_of(&state, &[id]).await;
            session.store.insert(control).await;
            let (_, report) = report_of(&state, &[id]).await;
            assert!(
                report.contains(&format!(
                    "1. Send this request to `https://shop.example.com`{is_at}:\n"
                )),
                "{report}"
            );
            assert!(
                report.contains(&format!("\n```\n\n3. What is normal: {says}\n")),
                "{report}"
            );
            for value in [OWN, TOKEN] {
                assert!(!report.contains(value), "{value}: {report}");
            }
            assert!(!without.contains("What is normal"), "{without}");
            assert!(
                without.contains("to `https://shop.example.com`:\n"),
                "{without}"
            );

            // Without an answer there is no step for it.
            let id = found(&session, (request(), None), |it| {
                words(it);
                it.title = "Unanswered".into();
                it.check = Some(check);
            })
            .await;
            let (_, report) = report_of(&state, &[id]).await;
            assert!(report.contains("\n\n2. What is normal: `"), "{report}");
        }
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
        let github = concat!("ghp", "_zQWBuTSOoRi4A9spHcVY5ncnsDkxkJ0mLq17");
        let jwt = concat!(
            "eyJhbGciOiJIUzI1NiJ9",
            ".eyJzdWIiOiI3In0",
            ".c2lnbmF0dXJlLXRlc3Q"
        );
        let left_out = |line: &str| {
            format!("shows it{line} (SIZE bytes):\n\n```http\nHTTP/1.1 200\ncontent-type: text/plain\n\n{LEFT_OUT}\n```\n")
        };
        for (title, evidence, page, shown) in [
            (
                "GitHub Personal Access Token detected in response",
                github,
                format!("const a=1;\nconst t=\"{github}\", b='kettle';"),
                left_out(" in line 2 of its body"),
            ),
            // The agent writes one of its own, and can quote it.
            (
                "The script has a token",
                "const a",
                format!("const a=1,t=\"{github}\", b='kettle';"),
                left_out(""),
            ),
            (
                "JWT without expiration",
                jwt,
                format!("{{\"access\":\"{jwt}\"}}"),
                "\n\n{\"access\":\"eyJh[hidden]\"}\n```\n".to_string(),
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
            let shown = shown.replace("SIZE", &page.len().to_string());
            assert!(report.contains(&shown), "{title}: {report}");
            assert!(!report.contains("kettle"), "{title}: {report}");
            assert!(report.contains("It has `ghp_[hidden]`."), "{report}");
            assert!(report.contains("are replaced with `[hidden]`"), "{report}");
        }
    }

    // The code of a reset link stands in the address of its page, which the form
    // sends as its `Referer` and the answer leads back to.
    #[tokio::test]
    async fn a_report_does_not_show_the_code_of_a_reset_link() {
        let hex = "0123456789abcdef".repeat(4);
        let of_django = format!("c4x1ab-{}", &hex[..32]);
        let page = format!("https://shop.example.com/password/reset/{hex}?email=a%40example.com");
        let form = format!("token={hex}&email=a%40example.com&password=abc");
        let back = format!("/password/reset/{hex}");
        let asks = |path: String, referer: &str, body: &str, location: &str| {
            let kind = "application/x-www-form-urlencoded";
            let mut sent = vec![("host", "shop.example.com"), ("content-type", kind)];
            sent.extend((!referer.is_empty()).then_some(("referer", referer)));
            (
                path,
                message(&sent, body.as_bytes()),
                message(&[("location", location)], b""),
            )
        };
        let key = "9ent1FtGIrAcPd1bBr2i";
        // Rails 8, whose own purpose stands in it, and django-allauth.
        let of_rails = "eyJfcmFpbHMiOnsiZGF0YSI6WzcsIlprM3ZRMXhMOWEiXSwiZXhwIjoiMjAyNi0xMi0zMFQxMDo0NTowMC4wMDBaIiwicHVyIjoiVXNlclxucGFzc3dvcmRfcmVzZXRcbjkwMCJ9fQ--48168fa99cb7e014e77dbf4af79fc5b2a50caac8e820883ea7326f88bc713ac9";
        let of_allauth = "Mg:1vZ3kq:p7Kx2mQv9Lr4Tb8Wn3Zc6Hd1Fj5Gs0Yt";
        let own = "p7Kx2mQv9Lr4Tb8Wn3Zc6Hd1Fj5Gs0Yt";
        let confirms = format!("https://shop.example.com/users/confirm/{own}");
        for (what, code, (path, request, response)) in [
            (
                "WordPress",
                key,
                asks(
                    format!("/wp-login.php?action=rp&key={key}&login=a"),
                    "",
                    "",
                    "/wp-login.php?action=rp",
                ),
            ),
            (
                "Django",
                &*of_django,
                asks(
                    format!("/reset/MQ/{of_django}/"),
                    "",
                    "",
                    "/reset/MQ/set-password/",
                ),
            ),
            (
                "the form of Laravel",
                &*hex,
                asks("/password/reset".into(), &page, &form, &page),
            ),
            (
                "a script of its page",
                &*hex,
                asks("/build/app.js".into(), &page, "", ""),
            ),
            (
                "what leads to it",
                &*hex,
                asks("/r/7".into(), "", "", &back),
            ),
            (
                "Rails 8",
                of_rails,
                asks(
                    format!("/passwords/{of_rails}/edit"),
                    "",
                    "",
                    "/passwords/new",
                ),
            ),
            (
                "django-allauth",
                of_allauth,
                asks(format!("/accounts/confirm-email/{of_allauth}/"), "", "", ""),
            ),
            (
                "a link of its own",
                own,
                asks("/build/app.js".into(), &confirms, "", &confirms),
            ),
        ] {
            let (state, session) = fixture().await;
            let id = found(&session, (request, Some(response)), |it| {
                it.path = path.clone()
            })
            .await;
            let (_, report) = report_of(&state, &[id]).await;
            assert!(!report.contains(code), "{what}: {report}");
            assert!(
                report.contains("replaced with `[hidden]`"),
                "{what}: {report}"
            );
        }
        // An ordinary one keeps its path, and the page that it came from.
        for path in [
            "/items/key-features",
            "/products?key=price",
            "/products?key=price-low-to-high-by-name",
            "/files?key=uploads/2024/12/photo-1234.jpg",
            "/security/advisories/GHSA-jfh8-c2jp-5v3q",
            "/help/reset/how-to-reset-iphone15-pro-max-in-2024",
            "/orders/confirm/7",
            "/passwords/7/edit",
            "/confirm/assets/app-4ed993c7a1b2c3d4e5f60718.js",
            "/shares/p7Kx2mQv9Lr4Tb8Wn3Zc6Hd1Fj5Gs0Yt",
        ] {
            let page = format!("https://shop.example.com{path}");
            let (state, session) = fixture().await;
            let (path, request, response) = asks(path.into(), &page, "", path);
            let id = found(&session, (request, Some(response)), |it| {
                it.path = path.clone()
            })
            .await;
            let (_, report) = report_of(&state, &[id]).await;
            for shown in [
                format!("Path: `{path}`"),
                format!("POST {path} HTTP/1.1"),
                format!("referer: {page}\n"),
                format!("location: {path}\n"),
            ] {
                assert!(report.contains(&shown), "{shown}: {report}");
            }
            assert!(!report.contains("[hidden]"), "{report}");
        }
    }

    // `[hidden]` in the request and the token of somebody else in the summary above it.
    #[tokio::test]
    async fn the_words_of_a_finding_show_nothing_that_its_messages_hide() {
        let (own, bobs) = ("Xq7Lm2Vt9Rk4Wz8N", "b0b5T0k3nQ7xL9mVr2Kd");
        let password = "Gr33n-Kettle-77";
        let answer = serde_json::json!({ "id": 2, "owner": "someone@example.com",
            "access_token": bobs, "password": password, "pin": "48213" });
        let page = |kind: &str, body: String| message(&[("content-type", kind)], body.as_bytes());
        let ordinary = page("application/json", answer.to_string());
        // Its body is left out.
        let settings = format!("APP_ENV=prod\nDB_PASSWORD={password}\nAPI_TOKEN={bobs}\n");
        let of_a_file = page("text/plain", settings);
        let shown = format!(r#"{{"access_token":"{bobs}","secret":"{password}"}}"#);
        let shown = page("application/json", shown);
        for (path, response, is_left_out) in [
            ("/api/users/2", ordinary, true),
            ("/.env", of_a_file, true),
            ("/api/users/2/keys", shown, false),
        ] {
            let (state, session) = fixture().await;
            let cookie = format!("session={own}");
            let request = message(&[("host", "shop.example.com"), ("cookie", &cookie)], b"");
            let id = found(&session, (request, Some(response)), |it| {
                it.path = path.into();
                it.title = format!("Anna reads the token {bobs}");
                it.detail = format!(
                    "With {own} she gets `{bobs}` of someone@example.com, 비밀번호는 {password}입니다.\n\n\
                     Impact: {bobs} signs in as Ben, whose pin is 48213.\n\nFix: end {bobs}."
                );
            })
            .await;
            let (_, report) = report_of(&state, &[id]).await;
            for value in [own, bobs, password] {
                assert!(!report.contains(value), "{path}, {value}: {report}");
            }
            for shown in [
                "# Anna reads the token [hidden]\n",
                "With [hidden] she gets `[hidden]` of someone@example.com, 비밀번호는 [hidden]입니다.",
                "## Impact\n\n[hidden] signs in as Ben, whose pin is 48213.\n",
                "## Fix\n\nend [hidden].\n",
                "Values whose name says that they sign in are replaced with `[hidden]`.",
            ] {
                assert!(report.contains(shown), "{path}, {shown}: {report}");
            }
            assert_eq!(report.contains(LEFT_OUT), is_left_out, "{path}: {report}");
        }
    }

    /// An agent copies it from an address or from a page.
    #[tokio::test]
    async fn the_words_of_a_finding_hide_a_value_however_it_is_written() {
        let (state, session) = fixture().await;
        let request = message(
            &[
                ("host", "shop.example.com"),
                ("cookie", "session=Xq7+Lm2/Vt9=Rk4Wz8N"),
            ],
            b"",
        );
        let id = found(&session, (request, None), |it| {
            it.detail = "It is Xq7%2bLm2%2fVt9%3dRk4Wz8N in the address, Xq7&#43;Lm2/Vt9=Rk4Wz8N \
                in the page and Xq7+Lm2\\/Vt9=Rk4Wz8N in JSON."
                .into()
        })
        .await;
        let (_, report) = report_of(&state, &[id]).await;
        let says = "It is [hidden] in the address, [hidden] in the page and [hidden] in JSON.";
        assert!(report.contains(says), "{report}");
    }

    /// `p` tells nothing, and a server can say again what it got.
    #[tokio::test]
    async fn a_report_hides_the_password_in_a_variable_of_graphql() {
        let password = "Gr33n+Kettle";
        let query = "mutation($u: String!, $p: String!) { login(user: $u, password: $p) { id } }";
        let json =
            serde_json::json!({ "query": query, "variables": { "u": "alice", "p": password } });
        let pairs = [
            ("query", query),
            ("variables", &json["variables"].to_string()),
        ];
        let form = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish();
        let by_form = "application/x-www-form-urlencoded";
        let as_a_text =
            serde_json::json!({ "query": query, "variables": json["variables"].to_string() });
        let by_query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("query", query)
            .finish();
        let its_own = query.replace("$p: String!", &format!("$p: String = \"{password}\""));
        for (path, kind, body) in [
            (
                format!("/graphql?{by_query}"),
                "application/json",
                serde_json::json!({ "variables": json["variables"] }).to_string(),
            ),
            (
                "/graphql".to_string(),
                "application/json",
                serde_json::json!({ "query": its_own, "variables": { "u": "alice" } }).to_string(),
            ),
            (
                "/graphql".to_string(),
                "application/json",
                serde_json::json!({ "query": query, "variables": { "p": { "raw": password } } })
                    .to_string(),
            ),
            ("/graphql".to_string(), "application/json", json.to_string()),
            (
                "/graphql".to_string(),
                "application/json",
                as_a_text.to_string(),
            ),
            (
                "/graphql".to_string(),
                "application/json",
                serde_json::json!({ "payload": json.to_string() }).to_string(),
            ),
            ("/graphql".to_string(), by_form, form.clone()),
            (
                format!("/graphql?{form}"),
                "application/json",
                String::new(),
            ),
        ] {
            let (state, session) = fixture().await;
            let sent = message(
                &[("host", "shop.example.com"), ("content-type", kind)],
                body.as_bytes(),
            );
            let says = format!("No user alice with {password}");
            let answer = message(&[("content-type", "text/plain")], says.as_bytes());
            let id = found(&session, (sent, Some(answer)), |it| {
                it.path = path.clone();
                it.detail = format!("It says {password} again.");
            })
            .await;
            let (_, report) = report_of(&state, &[id]).await;
            assert!(!report.contains("Kettle"), "{path} {kind}: {report}");
            for shown in ["No user alice with [hidden]", "It says [hidden] again."] {
                assert!(report.contains(shown), "{path} {kind}: {report}");
            }
        }
    }

    // All that comes after it was code.
    #[tokio::test]
    async fn a_fence_that_the_detail_leaves_open_ends_with_it() {
        let (state, session) = fixture().await;
        let sent = message(&[("host", "shop.example.com")], b"");
        let id = found(&session, (sent, None), |it| {
            it.detail = "Send it:\n\n````sh\n```\ncurl https://shop.example.com/".into()
        })
        .await;
        let (_, report) = report_of(&state, &[id]).await;
        assert!(
            report.contains("curl https://shop.example.com/\n````\n\n## Steps"),
            "{report}"
        );
    }

    /// What a rule finds in an answer of 200, and what its report says of the
    /// response.
    async fn answers_of(path: &str, kind: &str, body: &[u8]) -> Vec<(String, String)> {
        let (state, session) = fixture().await;
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            "shop.example.com".into(),
            path.into(),
            Some(200),
            1,
            message(&[], b""),
            Some(message(&[("content-type", kind)], body)),
            vec![],
            None,
            None,
        );
        session.store.insert(record.clone()).await;
        let mut reports = Vec::new();
        for found in scanner::scan_transaction(&record, &Default::default()) {
            let (id, title) = (found.id, found.title.clone());
            if ["cookie", "header", "misconfig"].contains(&&*found.category) {
                continue;
            }
            session.scanner.push(found).await;
            let (_, report) = report_of(&state, &[id]).await;
            let (_, response) = report.split_once("\n2. The response").unwrap();
            reports.push((title, response.into()));
        }
        reports
    }

    /// The response alone.
    async fn reports_of(path: &str, kind: &str, body: &[u8]) -> Vec<(String, String)> {
        let mut reports = answers_of(path, kind, body).await;
        for (_, report) in &mut reports {
            let (_, response) = report.split_once("```http\n").unwrap();
            *report = response.split_once("\n```\n").unwrap().0.into();
        }
        reports
    }

    /// Nobody finds each password in a file that a server gave out, so what
    /// stands between the marks is in no report of it.
    #[tokio::test]
    async fn a_report_of_what_can_have_passwords_has_nothing_of_the_body() {
        for (title, path, kind, body) in [
            (
                ".env file exposed",
                "/.env",
                "text/plain",
                "APP_ENV=production\nDB_PASSWORD=«kettleBirch»\nUNLOCK=«cedarCup»\nAPP_KEY=x\n",
            ),
            (
                "Database dump exposed",
                "/shop.sql",
                "text/plain",
                "-- PostgreSQL database dump\n\nCOPY public.users (id, name, password) FROM stdin;\n1\tann\t«cedarCup»\n\\.\nINSERT INTO users VALUES (1,'ann','«kettle»');\n",
            ),
            (
                "Settings of a network device exposed",
                "/router.cfg",
                "text/plain",
                "Current configuration : 1200 bytes\nversion 15.2\nhostname edge-r1\nenable password «kettle»\nsnmp-server community «private» RO\n",
            ),
            (
                "Log file exposed",
                "/logs/access.log",
                "text/plain",
                "203.0.113.7 - - [29/Dec/2026:08:00:00 +0000] \"GET /reset-password/«9f86d081884c7d659a2feaa0c55ad015» HTTP/1.1\" 200 12\n203.0.113.7 - - [29/Dec/2026:08:00:01 +0000] \"GET /login?user=ann&pw=«Vh7-Lantern-39» HTTP/1.1\" 200 12\n203.0.113.7 - - [29/Dec/2026:08:00:02 +0000] \"GET / HTTP/1.1\" 200 12\n",
            ),
            (
                "ASP source code in response",
                "/inc/db.asp.bak",
                "text/plain",
                "<%\nDim path, dbPass\npath = \"C:\\inetpub\\data\\\"\ndbPass = \"«Vh7-Lantern-39»\"\nSet conn = Server.CreateObject(\"ADODB.Connection\")\n%>",
            ),
            (
                "Password in a setting in response",
                "/api/variables",
                "application/json",
                "[{\"name\":\"DB_PASSWORD\",\"value\":\"«Made-Up-9»\"},{\"name\":\"UNLOCK\",\"value\":\"«kettle»\"}]",
            ),
            (
                "Passwords in a table in response",
                "/users.csv",
                "text/csv",
                "id,email,password,unlock\n1,ann@example.com,«Made-Up-7Q»,«kettle»\n",
            ),
            (
                "Password of a command in response",
                "/job/7/log",
                "text/plain",
                "+ docker login -u ci -p «Made-Up-7Q» r.example.com\n+ ./deploy «kettle»\n",
            ),
            (
                "Server-side code in HTML comment",
                "/a",
                "text/html",
                "<p>a</p><!-- $db = mysqli_connect(\"localhost\",\"shop\",\"«Vh7-Lantern-39»\",\"shop\"); --><p>b</p>",
            ),
            (
                "SQL query in HTML comment",
                "/a",
                "text/html",
                "<p>a</p><!-- INSERT INTO users (name, pw) VALUES ('admin', '«Vh7-Lantern-39»'); --><p>b</p>",
            ),
            (
                "Internal IP address detected in response",
                "/api/config",
                "application/json",
                "{\"host\":\"10.1.2.3\",\"unlock\":\"«kettleBirch»\"}",
            ),
            (
                "Directory listing enabled",
                "/dl/",
                "text/html",
                "<html><head><title>Index of /dl</title></head><body><h1>Index of /dl</h1><a href=\"?unlock=«kettleBirch»\">Name</a><a href=\"../\">Parent Directory</a></body></html>",
            ),
        ] {
            let mut parts = body.split(['«', '»']).enumerate();
            let secrets: Vec<_> = parts.clone().filter(|it| it.0 % 2 == 1).collect();
            let body: String = parts.by_ref().map(|(_, part)| part).collect();
            let reports = reports_of(path, kind, body.as_bytes()).await;
            let (_, response) = (reports.iter().find(|it| it.0 == title))
                .unwrap_or_else(|| panic!("{title}: {reports:?}"));
            let due = format!("HTTP/1.1 200\ncontent-type: {kind}\n\n{LEFT_OUT}");
            assert_eq!(*response, due, "{title}");
            for (_, secret) in secrets {
                assert!(!format!("{reports:?}").contains(secret), "{reports:?}");
            }
        }
        // Nor has one of an archive.
        let zip = b"PK\x03\x04\x14\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x08\0\0\0shop.sql";
        let reports = reports_of("/backup-2026-12-29.zip", "application/zip", zip).await;
        let due = format!("HTTP/1.1 200\ncontent-type: application/zip\n\n{LEFT_OUT}");
        assert_eq!(reports, [("Archive of the app exposed".into(), due)]);
    }

    /// Another word than those of a rule can be the password, in the comment and
    /// beside it, and a login for a test can stand beside a form.
    #[tokio::test]
    async fn a_report_of_a_comment_or_a_form_leaves_the_page_out() {
        let to = "http://shop.example.com/in";
        let form = format!("<form action=\"{to}\"><input type=\"password\" name=\"word\"></form>");
        for (title, page, line) in [
            (
                "HTML comment contains 'admin'",
                "<p>Test login: ann / Vh7-Lantern-39</p>\n<!-- ann / Vh7-Lantern-39 (admin) -->",
                " in line 2 of its body",
            ),
            (
                "HTML comment contains 'todo'",
                "<p>ann / Vh7-Lantern-39</p><!--\nTODO: out before production\n-->",
                " in line 2 of its body",
            ),
            (
                "Password form submits over HTTP",
                &format!("<p>Test login: ann / Vh7-Lantern-39</p>\n{form}"),
                "",
            ),
        ] {
            let reports = answers_of("/a", "text/html", page.as_bytes()).await;
            let (_, answer) = (reports.iter().find(|it| it.0 == title))
                .unwrap_or_else(|| panic!("{title}: {reports:?}"));
            let due = format!(" shows it{line} ({} bytes):\n", page.len());
            assert!(answer.starts_with(&due), "{title}: {answer}");
            assert!(answer.contains(LEFT_OUT), "{title}: {answer}");
            assert!(!answer.contains("Lantern"), "{title}: {answer}");
        }
    }

    /// The body has no line in a report, so whoever reads it looks at the one
    /// that it names.
    #[tokio::test]
    async fn a_report_names_a_line_only_where_the_rule_knows_it() {
        let php = "<?php\n$c = mysqli_connect('db01', 'shop', 'Vh7-Lantern-39');\n$b = 1;\n";
        let (raw, json) = (
            format!("\n\n\n{php}"),
            serde_json::json!({ "content": php }),
        );
        for (title, path, kind, body, line) in [
            (
                "PHP source code in response",
                "/a.php.bak",
                "text/plain",
                &*raw,
                " in line 4 of its body",
            ),
            // Code in JSON has lines of its own.
            (
                "PHP source code in response",
                "/api/file?name=../a.php",
                "application/json",
                &format!("{json:#}"),
                "",
            ),
            (
                "Python source code in response",
                "/api/file?name=app.py",
                "application/json",
                &format!("{:#}", serde_json::json!({ "content": "import os\nfrom flask import Flask\napp = Flask(__name__)\n" })),
                "",
            ),
            // The same name stands above it, and has no password there.
            (
                "Password of a command in response",
                "/job/1/consoleText",
                "text/plain",
                "Started\n+ mysql -u root -p$DB_PASS shop\n+ ls\n+ mysql -u root -pVh7-Lantern-39 shop\n",
                "",
            ),
            (
                "Password in a form in response",
                "/settings",
                "text/html",
                "<form>\n<input type=\"password\" name=\"smtp_password\" value=\"&#x2022;&#x2022;&#x2022;&#x2022;\">\n<input type=\"password\" name=\"smtp_password\" value=\"Vh7-Lantern-39\">\n</form>",
                "",
            ),
            (
                "Password in XML in response",
                "/a.xml",
                "application/xml",
                "<a>\n<password></password>\n<password>Vh7-Lantern-39</password>\n</a>",
                "",
            ),
        ] {
            let reports = answers_of(path, kind, body.as_bytes()).await;
            let (_, answer) = (reports.iter().find(|it| it.0 == title))
                .unwrap_or_else(|| panic!("{title}: {reports:?}"));
            let due = format!(" shows it{line} ({} bytes):\n", body.len());
            assert!(answer.starts_with(&due), "{title}: {answer}");
        }
    }

    /// What another rule finds is a line, and those beside it say where that is.
    #[tokio::test]
    async fn a_report_of_a_rule_shows_two_lines_on_either_side() {
        let (state, session) = fixture().await;
        let lines: Vec<_> = (1..=9).map(|line| format!("line {line}")).collect();
        let page = lines
            .join("\n")
            .replace("line 3", "\"password\": \"kettle\"");
        for (evidence, body) in [
            (
                "line 5",
                "[...]\n\"password\": \"[hidden]\"\nline 4\nline 5\nline 6\nline 7\n[...]",
            ),
            (
                "line 1",
                "line 1\nline 2\n\"password\": \"[hidden]\"\n[...]",
            ),
            ("line 9", "[...]\nline 7\nline 8\nline 9"),
            ("text/plain", "[...]"),
        ] {
            let answer = message(&[("content-type", "text/plain")], page.as_bytes());
            let id = found(&session, (message(&[], b""), Some(answer)), |finding| {
                finding.rule_id = "mine".into();
                finding.category = "custom".into();
                finding.evidence = evidence.into();
            })
            .await;
            let (_, report) = report_of(&state, &[id]).await;
            let shown = format!("```http\nHTTP/1.1 200\ncontent-type: text/plain\n\n{body}\n```\n");
            assert!(report.contains(&shown), "{evidence}: {report}");
        }
    }

    /// The agent and a person say what they found, and their report has the lines
    /// around it. What a name tells for a secret is hidden there, whatever they
    /// call their finding. What is between the marks is none of the report's.
    #[tokio::test]
    async fn a_report_of_an_agent_hides_what_stands_under_the_name_of_a_secret() {
        let (state, session) = fixture().await;
        for page in [
            "{\"id\":7,\"db_password\":\"«kettle»\",\"dbpw\":\"«a»\",\"adminPassword\" : \"«a \\\"b»\",\"host\":\"db01\"}",
            "{\"password\":«482913»,\"passwort\":\"«kettle»\",\"apiKey\":\"«x»\",\"text\":\"{\\\"token\\\":\\\"«kettle»\\\"}\"}",
            "const a = { password: '«kettle»', user: 'ann' };\n$pass = '«made up»';\nif (password) {}",
            "What runs there now:\nDB_HOST=db01\nDB_PASSWORD=«made-up 9»\nexport API_TOKEN=«made-up»\nAPP_KEY=«base64:made+up/9=»\nDB_PASS='«a»'",
            "    username: shop\n    password: «made up»\n    port: 1",
            "<tr><td class=\"e\">DB_PASSWORD </td><td class=\"v\">«made-up »</td></tr>",
            "<table><tr><th>Name</th><th>Password</th><th>Role</th></tr>\n<tr><td>ann</td><td>«kettle»</td><td>admin</td></tr>\n<tr><td>bob</td><td>«<b>teapot</b>»</td><td>user</td></tr></table>",
            "<table><tr><th>Password</th><td>«kettle»</td></tr><tr><th>Name</th><td>ann</td></tr></table>",
            "<a><user>ann</user><password>«made up»</password><Token>«a»</Token></a>",
            "<add key=\"ApiSecret\" value=\"«made-up»\" />\n<machineKey validationKey=\"«made-up»\" />",
            "id,name,password\n1,Ann,«kettle»\n2,Bob,«sunshine»\n3,\"Carl, C\",\"«a,\"\"b»\"\n4,Dan,«1»\n5,Eve,\n6,Finn",
            "login;pwd_hash;role\nann;«made up»;admin",
            r#"[{"name":"DB_HOST","value":"db01"},{"name":"DB_PASS","value":"«kettle»"},{"value":"«a \"b»","type":"plain","key":"JWT_SECRET"},{"id":"token","value":""}]"#,
            "The password is wrong.\nThe token: see below\nA key and a secret",
            // The three that `fetch` takes are no secret, and the rest of a page has them.
            "// include\nfetch('/me',{credentials:'include'});fetch('/a',{ \"credentials\": \"same-origin\" });\nfetch('/b',{credentials:`omit`,password:'«omit»'});a({credentials:'«include-9»'})",
        ] {
            let mut parts = page.split(['«', '»']).enumerate();
            let shown = parts.clone().map(|(at, part)| if at % 2 == 1 { "[hidden]" } else { part });
            let shown = format!("\ncontent-type: text/plain\n\n{}\n```\n", shown.collect::<String>());
            let body: String = parts.by_ref().map(|(_, part)| part).collect();
            let answer = message(&[("content-type", "text/plain")], body.as_bytes());
            let id = found(&session, (message(&[], b""), Some(answer)), |finding| {
                finding.title = "Verbose answer".into();
                // Two of one kind on a host are one finding.
                finding.host = format!("{}.example.com", finding.id);
            })
            .await;
            let (_, report) = report_of(&state, &[id]).await;
            assert!(report.contains(&shown), "{report}\nnot as {shown}");
        }
    }

    /// Whoever wrote the finding, its report has no more of a file than that of
    /// a rule.
    #[tokio::test]
    async fn a_report_of_an_agent_on_a_file_does_not_show_the_file() {
        let (state, session) = fixture().await;
        for (path, page, is_left_out) in [
            (
                "/.env",
                "APP_ENV=production\nDB_HOST=10.0.0.5\nUNLOCK=kettle-1\nDB_PASSWORD=kettle-2\n",
                true,
            ),
            (
                "/db.php.bak",
                "<?php\n$unlock = 'kettle-1';\nmysqli_connect('db01', 'root', 'kettle-2');\n",
                true,
            ),
            (
                "/backup/sw1.cfg",
                "version 15.2\nhostname sw1\nenable secret 5 kettle-1\nusername ann privilege 15 password 0 kettle-2\ninterface Vlan1\nline vty 0 4\nend\n",
                true,
            ),
            (
                "/api/orders/7",
                "{\"id\":7,\"email\":\"ann@example.com\",\"unlock\":\"kettle-1\"}",
                false,
            ),
        ] {
            for rule in ["agent:claude", "agent:you", "nuclei:git-config", ""] {
                let answer = message(&[("content-type", "text/plain")], page.as_bytes());
                let id = found(&session, (message(&[], b""), Some(answer)), |finding| {
                    finding.title = "Settings of the server".into();
                    finding.rule_id = rule.into();
                    finding.evidence = page.lines().nth(2).unwrap_or(page).into();
                    finding.host = format!("{}.example.com", finding.id);
                    finding.path = path.into();
                })
                .await;
                let (_, report) = report_of(&state, &[id]).await;
                let shown = match is_left_out {
                    true => LEFT_OUT,
                    false => page,
                };
                let shown = format!("content-type: text/plain\n\n{shown}\n```");
                assert!(report.contains(&shown), "{path} {rule}: {report}");
                assert_ne!(report.contains("kettle"), is_left_out, "{report}");
            }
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
