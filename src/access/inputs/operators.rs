//! Whether a value can be an operator of a document database. An app that hands on
//! the JSON that it got, or `email[$ne]=` of a form, which Express and PHP read as an
//! object, asks its database for each row that does not have the value.

use super::*;
use crate::{access::params::ACTS, sign_ins::signs_in_on};

/// The most requests for it, beside those that `MOST_FOR_A_VALUE` has room for: the
/// operator and what stands beside it, three times.
pub(super) const MOST_FOR_AN_OPERATOR: usize = 4;
/// What the answer to the value with letters behind it is told as.
pub(super) const WRONG: &str = "a wrong value";
/// Words of a path that a POST only reads on.
const READS: [&str; 11] = [
    "browse", "count", "exists", "fetch", "filter", "find", "get", "list", "lookup", "query",
    "search",
];

impl CheckInputs {
    /// Whether an operator can go out: it means many rows, so not where a request
    /// changes or deletes what it finds, or sends something to whoever that is. Most
    /// POSTs do, so one has to say that it reads, or be a sign-in.
    pub(super) fn takes_operators(request: &EditableRequest, inputs: &[Input]) -> bool {
        let acts = |word: &str| word == "forgot" || ACTS.contains(&word);
        let path = request.path.split('?').next().unwrap_or_default();
        // `action=delete`, and `_method=DELETE` of a form.
        let mut values = inputs.iter().map(|it| it.value.to_ascii_lowercase());
        let words = words(path);
        let reads = match &*request.method {
            "GET" | "HEAD" => true,
            "POST" => signs_in_on(path) || words.iter().any(|it| READS.contains(&&**it)),
            _ => false,
        };
        reads && !words.iter().any(|it| acts(it)) && !values.any(|it| acts(&it))
    }
}

impl Input {
    /// The request with an operator in place of the value, and how that is written.
    fn operator(
        &self,
        request: &AtOnceRequest,
        sign: &str,
        value: &str,
    ) -> (AtOnceRequest, String) {
        let mut asks = request.clone();
        let (text, at) = (self.text(&mut asks), &self.at);
        let written = match self.part {
            Part::Json => {
                let written = serde_json::json!({ sign: value }).to_string();
                text.replace_range(at.start - 1..at.end + 1, &written);
                written
            }
            _ => {
                let name = format!("[{sign}]");
                text.replace_range(at.clone(), value);
                let encoded = percent_encode(&name, |it| it.is_ascii_alphanumeric());
                text.insert_str(at.start - 1, &encoded);
                format!("{}{name}={value}", self.name)
            }
        };
        asks.request.normalize_content_length();
        (asks, written)
    }
}

impl Run {
    /// Whether `$ne` finds what a wrong value does not.
    pub(super) async fn operator(&mut self, asked: &mut Asked) -> Result<Option<Judged>, Ended> {
        let by_status = self.asker.by_status;
        let judged = self.not_equal(asked).await;
        self.asker.by_status = by_status;
        judged
    }

    async fn not_equal(&mut self, asked: &mut Asked) -> Result<Option<Judged>, Ended> {
        let (input, request) = (asked.input.clone(), self.plan.request.clone());
        let word = asked.word.clone();
        let echo = echo(&["$ne", "$zz", "$eq", &word]);
        let (attack, written) = input.operator(&request, "$ne", "");
        // An app that takes any object, or none, answers one of no database in the same way.
        let (other, _) = input.operator(&request, "$zz", "");
        let Some(shown) = self.asker.send(&attack).await? else {
            return Ok(None);
        };
        if !matches!(shown.status, Some(200..=399)) {
            return Ok(None);
        }
        let Some(wrong) = self.plain(asked).await? else {
            return Ok(None);
        };
        // Another status tells enough, whatever else changes in the page.
        if shown.status != wrong.status {
            self.asker.by_status = Some(MOVES);
        }
        if self.asker.alike(&wrong, &shown, &echo).await != Some(false) {
            return Ok(None);
        }
        let Some(other) = self.asker.send(&other).await? else {
            return Ok(None);
        };
        if self.asker.alike(&shown, &other, &echo).await != Some(false) {
            return Ok(None);
        }
        // A filter in front knows this one as well as the first, and no row has the word.
        // It goes first: every second request can have a broken server.
        let (same, _) = input.operator(&request, "$eq", &word);
        // What a page has now and then can be there twice.
        let times = if shown.status == wrong.status { 2 } else { 1 };
        for (asks, has_it) in [(&same, false), (&attack, true)].repeat(times) {
            let answer = self.asker.send(asks).await?;
            let like = match &answer {
                Some(answer) if !has_it || answer.status == shown.status => {
                    self.asker.alike(&wrong, answer, &echo).await
                }
                _ => None,
            };
            if like != Some(!has_it) {
                return Ok(Some(Judged::Unclear(self.asker.unclear())));
            }
        }
        let path = request.request.path.split('?').next().unwrap_or_default();
        let (severity, why) = match signs_in_on(path) {
            true => (
                Severity::High,
                "The app hands the value to its database as it came, so an operator signs in \
                 without the value.",
            ),
            false => (
                Severity::Medium,
                "The app hands the value to its database as it came, so an operator finds what \
                 has another value.",
            ),
        };
        let title = format!("{} takes an operator", input.name);
        let found = self.found(title, severity, why, (&written, shown), (WRONG, wrong));
        Ok(Some(found.await))
    }
}

#[cfg(test)]
#[path = "operators_tests.rs"]
mod tests;
