use std::collections::VecDeque;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, RwLock};
use uuid::Uuid;

const MAX_EVENT_LOG_BROADCAST_CAPACITY: usize = 4096;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventLevel {
    Info,
    Warn,
    Error,
}

/// Where a row of the Logger leads: a screen by the name `sniper-cli` has for
/// it, and the item there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventAbout {
    pub screen: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Uuid>,
}

impl From<&str> for EventAbout {
    fn from(screen: &str) -> Self {
        let screen = screen.to_string();
        Self { screen, id: None }
    }
}

impl From<(&str, Uuid)> for EventAbout {
    fn from((screen, id): (&str, Uuid)) -> Self {
        let id = Some(id);
        Self {
            id,
            ..screen.into()
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventLogEntry {
    pub id: Uuid,
    pub captured_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<EventAbout>,
    pub level: EventLevel,
    pub source: String,
    pub title: String,
    pub message: String,
}

pub struct EventLogStore {
    max_entries: usize,
    entries: RwLock<VecDeque<EventLogEntry>>,
    events: broadcast::Sender<EventLogEntry>,
}

impl EventLogStore {
    pub fn new(max_entries: usize) -> Self {
        Self::from_entries(max_entries, Vec::new())
    }

    pub fn from_entries(max_entries: usize, records: Vec<EventLogEntry>) -> Self {
        let (events, _) =
            broadcast::channel(max_entries.clamp(64, MAX_EVENT_LOG_BROADCAST_CAPACITY));
        let mut entries = VecDeque::with_capacity(records.len().min(max_entries));
        entries.extend(records.into_iter().take(max_entries));
        Self {
            max_entries,
            entries: RwLock::new(entries),
            events,
        }
    }

    pub async fn push(
        &self,
        level: EventLevel,
        source: impl Into<String>,
        title: impl Into<String>,
        message: impl Into<String>,
    ) -> EventLogEntry {
        self.push_with_evicted(level, source, title, message, None)
            .await
            .0
    }

    pub async fn push_about(
        &self,
        level: EventLevel,
        source: impl Into<String>,
        title: impl Into<String>,
        message: impl Into<String>,
        about: impl Into<EventAbout>,
    ) -> EventLogEntry {
        self.push_with_evicted(level, source, title, message, Some(about.into()))
            .await
            .0
    }

    pub async fn push_with_evicted(
        &self,
        level: EventLevel,
        source: impl Into<String>,
        title: impl Into<String>,
        message: impl Into<String>,
        about: Option<EventAbout>,
    ) -> (EventLogEntry, Vec<EventLogEntry>) {
        let entry = EventLogEntry {
            id: Uuid::new_v4(),
            captured_at: Utc::now(),
            about,
            level,
            source: source.into(),
            title: without_queries(&title.into()),
            message: without_queries(&message.into()),
        };

        let mut entries = self.entries.write().await;
        entries.push_front(entry.clone());
        let mut evicted = Vec::new();
        while entries.len() > self.max_entries {
            if let Some(record) = entries.pop_back() {
                evicted.push(record);
            }
        }
        let _ = self.events.send(entry.clone());
        (entry, evicted)
    }

    pub async fn remove_and_restore(&self, id: Uuid, restore: Vec<EventLogEntry>) -> bool {
        let mut entries = self.entries.write().await;
        let before = entries.len();
        entries.retain(|entry| entry.id != id);
        let removed = entries.len() < before;
        if removed {
            for record in restore {
                if entries.len() >= self.max_entries {
                    break;
                }
                entries.push_back(record);
            }
        }
        removed
    }

    pub async fn list(&self, limit: Option<usize>) -> Vec<EventLogEntry> {
        let entries = self.entries.read().await;
        entries
            .iter()
            .take(limit.unwrap_or(self.max_entries).min(self.max_entries))
            .cloned()
            .collect()
    }

    pub async fn snapshot(&self, limit: Option<usize>) -> Vec<EventLogEntry> {
        self.list(limit).await
    }

    pub async fn len(&self) -> usize {
        self.entries.read().await.len()
    }

    pub async fn is_empty(&self) -> bool {
        self.entries.read().await.is_empty()
    }

    pub async fn replace_all(&self, records: Vec<EventLogEntry>) {
        let mut entries = self.entries.write().await;
        entries.clear();
        entries.extend(records.into_iter().take(self.max_entries));
    }

    pub async fn clear(&self) {
        self.entries.write().await.clear();
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EventLogEntry> {
        self.events.subscribe()
    }
}

/// A line with the query and the fragment of each URL left out: they can carry
/// a token, and an error of the HTTP client quotes the URL it was for.
fn without_queries(line: &str) -> String {
    let words = line.split_inclusive(|end: char| end.is_whitespace() || "\"<>".contains(end));
    let mut kept = String::with_capacity(line.len());
    for word in words {
        // A question in a text has neither a path before it nor a value.
        let query = word.match_indices(['?', '#']).find(|(at, mark)| {
            word[*at..].contains('=') || *mark == "?" && word[..*at].contains('/')
        });
        let Some((at, _)) = query else {
            kept += word;
            continue;
        };
        let end = |letter: char| letter.is_whitespace() || "\"'<>()[]{}.,:;".contains(letter);
        let query = word[at + 1..].trim_end_matches(end);
        kept += &word[..=at];
        if !query.is_empty() {
            kept.push('…');
        }
        kept += &word[at + 1 + query.len()..];
    }
    kept
}

/// "1 request", "3 requests": a count as a message says it.
pub(crate) fn count_of(count: usize, what: &str) -> String {
    format!("{count} {what}{}", if count == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_count_reads_as_a_sentence_does() {
        assert_eq!(count_of(0, "rule"), "0 rules");
        assert_eq!(count_of(1, "request"), "1 request");
        assert_eq!(count_of(2, "request"), "2 requests");
    }

    // A line said `GET example.com/cb?code=…` with the code, and an error of the
    // client quotes the whole URL it could not reach.
    #[tokio::test]
    async fn a_line_has_no_query_of_a_url() {
        let store = EventLogStore::new(100);
        for (line, kept) in [
            (
                "GET example.com/cb?code=abc&state=1 from 127.0.0.1:9",
                "GET example.com/cb?… from 127.0.0.1:9",
            ),
            (
                "error sending request for url (https://example.com/a/b?access_token=abc): client error",
                "error sending request for url (https://example.com/a/b?…): client error",
            ),
            (
                r#"no answer: {"url":"/a?sig=abc","status":500}"#,
                r#"no answer: {"url":"/a?…","status":500}"#,
            ),
            (
                "Went to https://example.com/cb#id_token=abc.def, then 비밀/가?나=다.",
                "Went to https://example.com/cb#…, then 비밀/가?….",
            ),
            ("https://example.com?token=abc", "https://example.com?…"),
            // Nothing to take away.
            ("Sent /orders/7 to example.com:443", "Sent /orders/7 to example.com:443"),
            ("Is it #3 or /a#3? Yes", "Is it #3 or /a#3? Yes"),
            ("^https?://example\\.com:8443$ is in Scope", "^https?://example\\.com:8443$ is in Scope"),
            ("two  spaces\n and a line ", "two  spaces\n and a line "),
        ] {
            let entry = store.push(EventLevel::Info, "test", line, line).await;
            assert_eq!(entry.message, kept);
            assert_eq!(entry.title, kept);
        }
    }

    #[tokio::test]
    async fn remove_and_restore_recovers_evicted_entry_after_failed_insert() {
        let store = EventLogStore::new(1);
        let old = store.push(EventLevel::Info, "test", "old", "old").await;
        let (new, evicted) = store
            .push_with_evicted(EventLevel::Info, "test", "new", "new", None)
            .await;

        assert_eq!(
            evicted.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![old.id]
        );

        assert!(store.remove_and_restore(new.id, evicted).await);
        let entries = store.snapshot(None).await;
        assert_eq!(
            entries.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![old.id]
        );
    }

    #[tokio::test]
    async fn an_entry_says_what_it_is_about_only_where_that_is_known() {
        let store = EventLogStore::new(10);
        let plain = store.push(EventLevel::Info, "test", "plain", "").await;
        let id = Uuid::new_v4();
        store
            .push_about(EventLevel::Info, "test", "sent", "", ("history", id))
            .await;
        store
            .push_about(EventLevel::Info, "test", "changed", "", "scope")
            .await;
        let written = serde_json::to_value(store.snapshot(None).await).unwrap();
        assert_eq!(written[0]["about"], serde_json::json!({"screen": "scope"}));
        assert_eq!(
            written[1]["about"],
            serde_json::json!({"screen": "history", "id": id})
        );
        assert!(written[2].get("about").is_none());
        // A session of an older version has entries like the last one.
        let read: Vec<EventLogEntry> = serde_json::from_value(written).unwrap();
        assert_eq!(read[1].about, Some(("history", id).into()));
        assert_eq!((read[2].id, &read[2].about), (plain.id, &None));
    }

    #[tokio::test]
    async fn from_entries_does_not_preallocate_full_retention_for_empty_restore() {
        let store = EventLogStore::from_entries(500_000, Vec::new());

        assert_eq!(store.entries.read().await.capacity(), 0);
    }
}
