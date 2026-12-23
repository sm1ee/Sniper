//! `request_read` with `compared_to`: what differs between two responses, in the
//! words of the agent's answers.
//!
//! The comparison gets the responses as the agent may see them. One of what was
//! captured would cut a hidden value where it differs from another, and a part
//! of a value is one that `hide` does not find.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use sniper::{
    model::MessageRecord,
    response_changes::{compare, is_random, text, Answer, Change, Part},
};

use super::*;

/// Characters of one value in the list.
const VALUE_PART: usize = 500;

/// A hidden value as the agent sees it, and as the comparison does.
static SHOWN: LazyLock<Regex> = LazyLock::new(|| {
    let shown = format!(r"{}: value (\d+)\]", regex::escape(HIDDEN));
    Regex::new(&shown).expect("a valid pattern")
});
static WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"h(\d+)D2d3E4n5v6A7l8U9e\d+x|hidden_value_(\d+)x").expect("a valid pattern")
});

impl Secrets {
    /// One word for each hidden value, random where the value is, so that the
    /// comparison tells noise from a change as it does of the value.
    fn as_words(&self, text: &str) -> String {
        let random: HashSet<String> = self
            .0
            .iter()
            .filter(|(value, _)| is_random(value))
            .map(|(_, number)| number.to_string())
            .collect();
        // With the number at both ends, or two of them would be nearly the same.
        let word = |shown: &Captures| match random.contains(&shown[1]) {
            true => format!("h{0}D2d3E4n5v6A7l8U9e{0}x", &shown[1]),
            false => format!("hidden_value_{}x", &shown[1]),
        };
        SHOWN.replace_all(text, word).into_owned()
    }
}

impl Tools {
    pub(super) async fn compared(
        &self,
        before: &TransactionRecord,
        after: &TransactionRecord,
    ) -> Result<String> {
        self.step(
            &format!(
                "Compared {} {} with #{}",
                after.method, after.path, before.sequence
            ),
            Some(after.id),
            None,
        )
        .await;
        let (old, new) = (self.shown(before).await?, self.shown(after).await?);
        let answer = |record: &TransactionRecord, response| Answer {
            status: record.status,
            response,
        };
        let comparison = compare(answer(before, old.as_ref()), answer(after, new.as_ref()));

        let name = |record: &TransactionRecord| {
            let path = cut(&record.path, 300);
            let (number, method) = (record.sequence, &record.method);
            format!(
                "#{number} {method} {}://{}{path}",
                record.scheme, record.host
            )
        };
        let mut text = format!("{} compared to {}\n\n", name(after), name(before));
        text += &match comparison.real {
            0 => "No changes.".to_string(),
            1 => "1 change:".to_string(),
            count => format!("{count} changes:"),
        };
        let (noise, real): (Vec<_>, Vec<_>) =
            comparison.changes.iter().partition(|change| change.noise);
        text.extend(real.into_iter().map(change_text));
        if !noise.is_empty() {
            text += "\n\nBy themselves (moments, ids, random values):";
            text.extend(noise.into_iter().map(change_text));
        }
        if let Some(stopped) = comparison.stopped {
            text += &format!("\n\n[{}]", stopped.sentence());
        }
        Ok(WORD
            .replace_all(&text, |word: &Captures| {
                let number = word.get(1).or(word.get(2));
                format!("{HIDDEN}: value {}]", number.map_or("", |n| n.as_str()))
            })
            .into_owned())
    }

    /// The response of a record without its sign-in values.
    async fn shown(&self, record: &TransactionRecord) -> Result<Option<MessageRecord>> {
        let Some(mut response) = record.response.clone() else {
            return Ok(None);
        };
        for header in &mut response.headers {
            header.value = mask(&header.name, &header.value, &|value| self.stand_in(value));
        }
        if let Some(body) = text(record.response.as_ref()) {
            let mut body = body.into_owned();
            // Of a value that is cut there, the beginning goes too.
            if response.preview_truncated {
                body.push(CUT);
            }
            let mut body = self.hide(&body).await?;
            if response.preview_truncated {
                body.pop();
            }
            (response.body_preview, response.body_encoding) = (body, BodyEncoding::Utf8);
        }
        let secrets = self.secrets.lock().unwrap();
        for header in &mut response.headers {
            header.value = secrets.as_words(&header.value);
        }
        response.body_preview = secrets.as_words(&response.body_preview);
        Ok(Some(response))
    }
}

fn change_text(change: &Change) -> String {
    let value = |value: &Option<String>| match value {
        Some(value) => cut(value, VALUE_PART),
        None => "(none)".to_string(),
    };
    let at = match (change.part, change.at.as_str()) {
        (Part::Status, _) => "status",
        (_, "") => "body",
        (_, at) => at,
    };
    format!("\n{at}: {} -> {}", value(&change.old), value(&change.new))
}
