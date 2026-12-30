//! Input that comes back in a page unescaped: a value that was sent has a `<`
//! or a quote, and stands in the HTML answer as it was sent, where a browser
//! reads that sign as part of the page. A value that comes back harmless is
//! nothing: search words and page numbers do on most pages.

use std::{borrow::Cow, sync::LazyLock};

use regex::Regex;
use serde_json::Value;
use tokio::sync::{Semaphore, SemaphorePermit};
use url::form_urlencoded;

use super::{
    evidence_window, is_binary_body, is_html_page_response, make_finding, non_utf8_text_response,
    truncate_evidence, ScannerFinding, Severity,
};
use crate::{
    model::{MessageRecord, TransactionRecord},
    store::TransactionStore,
};

pub(crate) const CATEGORY: &str = "input";
/// More of a page than this is not read, nor a longer value looked for.
const MAX_PAGE_BYTES: usize = 1024 * 1024;
const MAX_BODY_BYTES: usize = 256 * 1024;
const MAX_VALUE_BYTES: usize = 2 * 1024;
/// How many earlier pages of the endpoint are asked whether they have the
/// same text.
const EARLIER_PAGES: usize = 5;

/// A tag begins or ends here.
static MARKUP: LazyLock<Regex> = LazyLock::new(|| Regex::new("<[A-Za-z/]").expect("valid"));
/// A tag and nothing else, as any page has some.
static ONE_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new("^</?[A-Za-z0-9]+ */?>$").unwrap());

/// The names and values that a request sends, decoded: of its query, a form or
/// JSON.
pub(super) fn values(path: &str, request: &MessageRecord) -> Vec<(String, String)> {
    fn strings(name: &str, value: Value, found: &mut Vec<(String, String)>) {
        match value {
            Value::String(text) => found.push((name.to_string(), text)),
            Value::Array(items) => items.into_iter().for_each(|it| strings(name, it, found)),
            Value::Object(fields) => fields.into_iter().for_each(|(k, v)| strings(&k, v, found)),
            _ => {}
        }
    }
    let decoded = |text: &str| {
        form_urlencoded::parse(text.as_bytes())
            .into_owned()
            .collect()
    };
    let query = path.split_once('?').map_or("", |it| it.1);
    let mut found: Vec<_> = decoded(query.split('#').next().unwrap_or(""));
    let kind = request.header_value("content-type");
    let kind = kind.or(request.content_type.as_deref()).unwrap_or("");
    let body = &request.body_preview;
    if is_binary_body(request) || body.len() > MAX_BODY_BYTES {
    } else if kind.contains("json") || body.starts_with(['{', '[']) {
        // A beacon can have an object in each line, and says it is plain text.
        for value in serde_json::Deserializer::from_str(body).into_iter() {
            let Ok(value) = value else { break };
            strings("", value, &mut found);
        }
    } else if kind.contains("urlencoded") {
        found.extend(decoded(body));
    }
    found
}

/// Those with a sign that a page has to escape.
fn sent(record: &TransactionRecord) -> Vec<(String, String)> {
    let mut found = values(&record.path, &record.request);
    for (_, value) in &mut found {
        *value = value.trim().to_string();
    }
    found.retain(|(_, value)| {
        value.len() <= MAX_VALUE_BYTES && (value.contains(['"', '\'']) || MARKUP.is_match(value))
    });
    found
}

/// The page as the server wrote it, if this is one that a browser shows.
fn page(record: &TransactionRecord) -> Option<Cow<'_, str>> {
    let answer = (record.original_response.as_ref()).or(record.response.as_ref())?;
    let shown = is_html_page_response(answer)
        && answer.header_value("location").is_none()
        && !(answer.header_value("content-disposition")).is_some_and(|it| {
            it.trim_start()
                .to_ascii_lowercase()
                .starts_with("attachment")
        })
        && !super::response_is_snipers_own(record)
        && answer.body_size <= MAX_PAGE_BYTES;
    if !shown {
        return None;
    }
    match non_utf8_text_response(answer) {
        Some(text) => Some(text.body_preview.into()),
        None => (!is_binary_body(answer)).then(|| answer.body_preview.as_str().into()),
    }
}

/// Whether the record is worth a closer look.
pub(crate) fn may_come_back(record: &TransactionRecord) -> bool {
    page(record).is_some() && !sent(record).is_empty()
}

/// Looking takes a blocking thread for a moment, for a few pages of the disk
/// at the most. A record waits for its turn: a Fuzzer run sends many of these
/// at once, and the one that comes back is what it is for.
pub(crate) async fn permit() -> Option<SemaphorePermit<'static>> {
    static PERMITS: Semaphore = Semaphore::const_new(2);
    PERMITS.acquire().await.ok()
}

/// What the browser is reading where a value begins.
#[derive(Debug, PartialEq)]
enum Place {
    /// Text, or a tag outside of quotes.
    Open,
    /// An attribute that this quote ends.
    Quoted(char),
    /// A string of a script, that this quote ends, or the script itself.
    InScript(char),
    /// What only this text ends.
    Until(&'static str),
}

// shortcut: enough of HTML to know a text from an attribute. A page that a
// browser repairs in its own way can be read differently.
fn place_at(page: &str, at: usize) -> Place {
    let bytes = page.as_bytes();
    let find = |what: &str, from: usize| {
        super::find_ascii_ci(&bytes[from.min(bytes.len())..], what.as_bytes()).map(|it| from + it)
    };
    let mut from = 0;
    loop {
        let Some(tag) = find("<", from).filter(|tag| *tag < at) else {
            return Place::Open;
        };
        if page[tag..].starts_with("<!--") {
            match find("-->", tag + 4) {
                Some(end) if end < at => from = end + 3,
                _ => return Place::Until("-->"),
            }
            continue;
        }
        from = tag + 1;
        if !bytes
            .get(from)
            .is_some_and(|it| it.is_ascii_alphabetic() || matches!(it, b'/' | b'!' | b'?'))
        {
            continue;
        }
        let (mut quote, mut last) = (None, b' ');
        while from < at && (quote.is_some() || bytes[from] != b'>') {
            let byte = bytes[from];
            match quote {
                Some(open) if open == byte => quote = None,
                None if last == b'=' && matches!(byte, b'"' | b'\'') => quote = Some(byte),
                _ => {}
            }
            if !byte.is_ascii_whitespace() {
                last = byte;
            }
            from += 1;
        }
        if from == at {
            return quote.map_or(Place::Open, |quote| Place::Quoted(quote.into()));
        }
        for (name, end) in [("script", "</script"), ("style", "</style")] {
            let named = bytes[tag + 1..].get(..name.len());
            if named.is_some_and(|it| it.eq_ignore_ascii_case(name.as_bytes()))
                && !bytes[tag + 1 + name.len()].is_ascii_alphanumeric()
            {
                let ends = find(end, from);
                if ends.is_none_or(|ends| ends >= at) {
                    let string = (name == "script").then(|| string_at(&page[from + 1..at]));
                    return string.flatten().map_or(Place::Until(end), Place::InScript);
                }
                from = ends.unwrap_or(from);
            }
        }
    }
}

/// The quote of the string that a script is in at its end.
// shortcut: a regular expression with a quote in it is read as a string, up to
// the end of its line.
fn string_at(script: &str) -> Option<char> {
    let mut open = None;
    let mut rest = script;
    while let Some(next) = rest.chars().next() {
        let mut taken = next.len_utf8();
        match (open, next) {
            (Some(_), '\\') => taken += rest[1..].chars().next().map_or(0, char::len_utf8),
            (Some(quote), _) if quote == next => open = None,
            (Some('"' | '\''), '\n') => open = None,
            (None, '"' | '\'' | '`') => open = Some(next),
            (None, '/') if rest.starts_with("//") => {
                taken = rest.find('\n').unwrap_or(rest.len());
            }
            (None, '/') if rest.starts_with("/*") => {
                taken = rest.find("*/").map_or(rest.len(), |end| end + 2);
            }
            _ => {}
        }
        rest = &rest[taken..];
    }
    open
}

/// Where the page has this value in a place that one of its signs changes.
fn unescaped(page: &str, value: &str) -> Option<(usize, char)> {
    let has = |end: &str| value.to_ascii_lowercase().contains(end).then_some('<');
    // A page with a hundred of them says no more with the last.
    page.match_indices(value).take(20).find_map(|(at, _)| {
        // `lamp"` stands in any `alt="Desk lamp"`. What was sent has the quote of the page
        // behind its own.
        let ends = |quote: char| {
            let is_last = value.find(quote)? + 1 == value.len();
            let is_sent = !is_last || page[at + value.len()..].starts_with(quote);
            is_sent.then_some(quote)
        };
        let sign = match place_at(page, at) {
            Place::Open => MARKUP.is_match(value).then_some('<'),
            Place::Quoted(quote) => ends(quote),
            Place::InScript(quote) => ends(quote).or_else(|| has("</script")),
            Place::Until(end) => has(end),
        };
        sign.map(|sign| (at, sign))
    })
}

/// Whether the page of this record has the text in a string of a script.
pub(crate) fn is_in_a_script(record: &TransactionRecord, text: &str) -> bool {
    page(record).is_some_and(|page| {
        let mut all = page.match_indices(text).take(20);
        all.any(|(at, _)| matches!(place_at(&page, at), Place::InScript(_)))
    })
}

/// The parameters whose value the page of this record has unescaped, less
/// those that `listed` knows. Reads earlier pages from the disk: not for the
/// proxy's own threads.
pub(crate) fn findings(
    store: &TransactionStore,
    record: &TransactionRecord,
    listed: impl Fn(&ScannerFinding) -> bool,
) -> Vec<ScannerFinding> {
    let Some(page) = page(record) else {
        return Vec::new();
    };
    let mut found: Vec<ScannerFinding> = Vec::new();
    for (name, value) in sent(record) {
        let Some((at, sign)) = unescaped(&page, &value) else {
            continue;
        };
        let what = match sign {
            '<' => "a browser reads the < in it as markup".to_string(),
            quote => format!("the {quote} in it ends the text that it stands in"),
        };
        let finding = make_finding(
            record,
            Severity::Medium,
            CATEGORY,
            format!("{} comes back unescaped", truncate_evidence(&name, 60)),
            format!(
                "The page has the value as it was sent, and {what}. A script sent in its place \
                 runs in the page, unless a Content-Security-Policy stops it."
            ),
            evidence_window(&page, at, value.len().min(80), 16, 16),
        );
        let again = found.iter().any(|it| it.title == finding.title);
        if !again && !listed(&finding) && !stood_there(store, record, &value) {
            found.push(finding);
        }
    }
    found
}

/// Whether an earlier page of the endpoint has the text although no request
/// had sent it. With no page to compare, one tag alone counts as the page's, and
/// so do signs alone: `"` ends each attribute.
fn stood_there(store: &TransactionStore, record: &TransactionRecord, value: &str) -> bool {
    let earlier = store.earlier_pages(record, EARLIER_PAGES, |_| true);
    let mut unsent = (earlier.iter())
        .filter(|it| !sent(it).iter().any(|(_, sent)| sent.contains(value)))
        .filter_map(page)
        .peekable();
    if unsent.peek().is_none() {
        return ONE_TAG.is_match(value) || !value.contains(char::is_alphanumeric);
    }
    unsent.any(|page| page.contains(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(path: &str, sent: Option<(&str, &str)>, kind: &str, body: &str) -> TransactionRecord {
        let message = |kind: &str, body: &str| {
            let headers = json!([{ "name": "Content-Type", "value": kind }]);
            let size = body.len();
            serde_json::from_value(
                json!({ "headers": headers, "body_preview": body, "body_size": size, "content_type": kind }),
            )
            .unwrap()
        };
        let (method, request) = match sent {
            Some((kind, body)) => ("POST", message(kind, body)),
            None => ("GET", serde_json::from_value(json!({})).unwrap()),
        };
        TransactionRecord::http(
            chrono::Utc::now(),
            method.into(),
            "https".into(),
            "example.com".into(),
            path.into(),
            Some(200),
            1,
            request,
            Some(message(kind, body)),
            vec![],
            None,
            None,
        )
    }

    async fn found(records: &[TransactionRecord]) -> Vec<String> {
        let store = std::sync::Arc::new(TransactionStore::new());
        let mut found = Vec::new();
        for record in records {
            store.insert(record.clone()).await;
            let (store, record) = (store.clone(), record.clone());
            let more = tokio::task::spawn_blocking(move || {
                if !may_come_back(&record) {
                    return Vec::new();
                }
                findings(&store, &record, |_| false)
            });
            let more = more.await.unwrap().into_iter();
            found.extend(more.map(|it| format!("{}: {}", it.title, it.evidence)));
        }
        found
    }

    #[tokio::test]
    async fn a_value_counts_where_the_browser_would_read_its_sign() {
        // `x"<b>` in a query, and `x'` in the same way.
        const BOTH: &str = "/s?q=x%22%3Cb%3E";
        const APOSTROPHE: &str = "/s?q=x%27y";
        // `lamp"`, which ends an attribute of the page's own too.
        const LAST: &str = "/s?q=lamp%22";
        for (why, path, body, comes_back) in [
            ("in the text", BOTH, r#"<p>x"<b></p>"#, true),
            ("escaped", BOTH, "<p>x&quot;&lt;b&gt;</p>", false),
            ("still encoded", BOTH, r#"<a href="?q=x%22%3Cb%3E">"#, false),
            ("in the title", BOTH, r#"<title>x"<b></title>"#, true),
            ("ends the attribute", BOTH, r#"<input value="x"<b>">"#, true),
            ("another quote", BOTH, r#"<input value='x"<b>'>"#, false),
            ("no quote at all", BOTH, r#"<input value=x"<b>>"#, true),
            (
                "in a tag's > too",
                BOTH,
                r#"<a title=">" rel="x"<b>">"#,
                true,
            ),
            ("an apostrophe in the text", APOSTROPHE, "<p>x'y</p>", false),
            (
                "or in double quotes",
                APOSTROPHE,
                r#"<p title="x'y">"#,
                false,
            ),
            ("or in single ones", APOSTROPHE, "<p title='x'y'>", true),
            ("in a comment", BOTH, r#"<!-- x"<b> -->"#, false),
            (
                "out of a string",
                BOTH,
                r#"<script>a="x"<b>"</script>"#,
                true,
            ),
            (
                "as JSON has it",
                BOTH,
                r#"<script>a="x\"<b>"</script>"#,
                false,
            ),
            (
                "another string",
                BOTH,
                r#"<script>a='x"<b>'</script>"#,
                false,
            ),
            (
                "after a comment",
                BOTH,
                "<script>// it's\na='x\"<b>'</script>",
                false,
            ),
            // No string holds it, and what the script does with it is unknown.
            (
                "a JSON value",
                "/s?q=%7B%22a%22:1%7D",
                r#"<script>var b="", f={"a":1}</script>"#,
                false,
            ),
            (
                "a script that ends",
                "/s?q=%3C/script%3E%3Cb%3E",
                r#"<script>a="</script><b>"</script>"#,
                true,
            ),
            // It ends no attribute, and a browser reads no tag in one.
            (
                "a script that ends in an attribute",
                "/s?q=%3C/script%3E%3Cb%3E",
                r#"<input value="</script><b>">"#,
                false,
            ),
            (
                "the quote of the page",
                LAST,
                r#"<img alt="Desk lamp"><a href="/lamp">"#,
                false,
            ),
            (
                "and one before it",
                LAST,
                r#"<img alt="Desk lamp"><input value="lamp"">"#,
                true,
            ),
            (
                "the quote of a script",
                LAST,
                r#"<script>a="Desk lamp"</script>"#,
                false,
            ),
            (
                "and one before that",
                LAST,
                r#"<script>a="lamp""</script>"#,
                true,
            ),
            (
                "a quote with more behind it",
                "/s?q=lamp%22x",
                r#"<img title="lamp"x in shop">"#,
                true,
            ),
            ("no sign", "/s?q=shoes", "<p>shoes</p>", false),
            ("a sum", "/s?q=1+%3C+2", "<p>1 < 2</p>", false),
        ] {
            let record = row(path, None, "text/html; charset=utf-8", body);
            let found = found(&[record]).await;
            assert_eq!(!found.is_empty(), comes_back, "{why}: {found:?}");
        }
        let json = row(BOTH, None, "application/json", r#"{"q":"x"<b>"}"#);
        assert!(found(&[json]).await.is_empty(), "no page");
    }

    #[tokio::test]
    async fn a_form_and_json_send_values_too() {
        let html = r#"<p>Hello x"<b></p>"#;
        for (kind, body) in [
            ("application/x-www-form-urlencoded", "a=1&nick=x%22%3Cb%3E"),
            ("application/json", r#"{"me":{"nick":"x\"<b>"}}"#),
        ] {
            let record = row("/me", Some((kind, body)), "text/html", html);
            let found = found(&[record]).await;
            let expected = ["nick comes back unescaped: <p>Hello x\"<b></p>"];
            assert_eq!(found, expected, "{kind}");
        }
    }

    // The page has a `<b>` of its own.
    #[tokio::test]
    async fn text_that_the_page_has_anyway_is_not_what_was_sent() {
        let html = |body: &str| format!("<p>Hello <b>you</b></p>{body}");
        let plain = row("/s", None, "text/html", &html(""));
        let bold = row("/s?q=%3Cb%3E", None, "text/html", &html("<b>"));
        assert!(found(&[plain.clone(), bold.clone()]).await.is_empty());
        // Nothing to compare with: a tag alone may well be the page's.
        assert!(found(&[bold]).await.is_empty());
        let probe = |q: &str| row(q, None, "text/html", &html("x\"<b>"));
        let sent = probe("/s?q=x%22%3Cb%3E");
        assert_eq!(found(&[plain.clone(), sent.clone()]).await.len(), 1);
        // The page before has it because it was sent then too.
        assert_eq!(found(&[sent.clone(), sent.clone()]).await.len(), 2);
        // It stays in the page from now on: that says no less.
        assert_eq!(found(&[sent.clone(), probe("/s")]).await.len(), 1);
        assert!(found(&[probe("/s"), sent]).await.is_empty());
    }

    // Each page has some: this one escapes what was sent.
    #[tokio::test]
    async fn a_quote_alone_is_the_pages_own_until_a_page_shows_otherwise() {
        let probe = |sent: &str, shown: &str| {
            let page = format!(r#"<html lang="en"><input value='{shown}'><p>{shown}</p>"#);
            row(&format!("/s?q={sent}"), None, "text/html", &page)
        };
        for quote in ["%22", "%27", "%22%3E"] {
            let escaped = probe(quote, "&#34;");
            let first = found(&[escaped.clone()]).await;
            assert!(first.is_empty(), "the first page, {quote}");
            // Each of these has the quote too, so none tells what the page has.
            let mut rows = vec![probe("", "")];
            rows.extend((0..EARLIER_PAGES).map(|n| probe(&format!("x{quote}{n}"), "x&#34;")));
            rows.push(escaped);
            assert!(found(&rows).await.is_empty(), "after probes, {quote}");
        }
        let clean = row("/s", None, "text/html", "<p title=x></p>");
        let back = row("/s?q=%22", None, "text/html", r#"<p title="""></p>"#);
        assert_eq!(found(&[clean, back]).await.len(), 1);
    }

    #[test]
    fn a_rule_turns_it_off_and_an_endpoint_and_a_parameter_have_one() {
        let store = std::sync::Arc::new(TransactionStore::new());
        let mut config = super::super::ScannerConfig::default();
        let scan = |config: &super::super::ScannerConfig| {
            let mut rescan =
                super::super::Rescan::new(config.clone()).with_history(Some(store.clone()));
            for path in [
                "/o/1?q=x%22%3Cb%3E",
                "/o/2?q=x%22%3Cb%3E",
                "/o/2?r=x%22%3Cb%3E",
            ] {
                rescan.scan(&row(path, None, "text/html", r#"<p>x"<b></p>"#));
            }
            let (found, _) = rescan.finish();
            let of_this = found.into_iter().filter(|it| it.category == CATEGORY);
            of_this.map(|it| it.title).collect::<Vec<_>>()
        };
        let both = ["r comes back unescaped", "q comes back unescaped"];
        assert_eq!(scan(&config), both);
        config.rules.insert(CATEGORY.to_string(), false);
        assert!(scan(&config).is_empty());
    }
}
