//! How far the agent is with one message, and what it answered: for another
//! agent, which sent it with `sniper-cli agent send` and sees no panel.

use serde::Serialize;
use uuid::Uuid;

use super::{Agents, Conversation, Item, What, STOPPED};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Done,
    Working,
    /// A card is up, and only the person can answer it.
    WaitsForPerson,
    Failed,
}

/// A card that waits, in words.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Card {
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct Progress {
    /// Names the message, to ask for it again. One of the person has no name.
    pub after: Option<Uuid>,
    pub status: Status,
    /// The agent's words since the message: all of them once it is done.
    pub answer: String,
    /// What else came after the message: what the agent did, its cards, and
    /// what others wrote meanwhile.
    pub items: Vec<Item>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<Card>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Whether a turn is over with this line.
fn ends_a_turn(what: &What) -> bool {
    match what {
        What::Agent { took, .. } => took.is_some(),
        What::Step(step) => step.stays && step.text == STOPPED,
        What::Error { .. } => true,
        _ => false,
    }
}

impl Conversation {
    /// Of the message with this name, or of the last one. Nothing when it is
    /// not in this conversation.
    fn progress(&self, after: Option<Uuid>) -> Option<Progress> {
        let mut unread = self.unread.iter().rev();
        let (after, since) = match unread.find(|it| after.is_none_or(|id| it.id == id)) {
            // It has not come to this one, so nothing is after it yet.
            Some(it) => (it.from.is_some().then_some(it.id), &[][..]),
            None => self.items.iter().enumerate().rev().find_map(|(at, item)| {
                let What::You { message, .. } = &item.what else {
                    return None;
                };
                let is_it = after.is_none() || *message == after;
                is_it.then(|| (*message, &self.items[at + 1..]))
            })?,
        };
        // A message that comes while it works is answered in the same turn, so
        // the turn ends where the agent did and not at the next message.
        let end = since.iter().position(|item| ends_a_turn(&item.what));
        let turn = &since[..end.map_or(since.len(), |at| at + 1)];
        let over = end.is_some() || !self.working;

        let words = turn.iter().filter_map(|item| match &item.what {
            What::Agent { text, .. } => Some(text.as_str()),
            _ => None,
        });
        let answer = words.collect::<Vec<_>>().join("\n\n");
        let error = match turn.last().map(|item| &item.what) {
            Some(What::Error { text }) => Some(text.clone()),
            // The one step that ends a turn.
            Some(What::Step(_)) if end.is_some() => {
                Some("The agent was stopped before it was done.".to_string())
            }
            _ if over && answer.is_empty() => {
                Some("The agent ended without an answer.".to_string())
            }
            _ => None,
        };
        let card = self.waiting.first().filter(|_| !over).and_then(|waiting| {
            let item = self.items.iter().find(|item| item.id == waiting.item)?;
            match &item.what {
                What::Ask {
                    method,
                    url,
                    holds_another,
                    ..
                } => Some(Card {
                    title: "Send this request?".to_string(),
                    detail: match holds_another {
                        true => format!("{method} {url}\nIts body can hold a second request."),
                        false => format!("{method} {url}"),
                    },
                }),
                What::Allow { title, detail, .. } => Some(Card {
                    title: title.clone(),
                    detail: detail.trim_end().to_string(),
                }),
                _ => None,
            }
        });
        let status = match (&error, over, &card) {
            (Some(_), ..) => Status::Failed,
            (None, true, _) => Status::Done,
            (None, false, Some(_)) => Status::WaitsForPerson,
            (None, false, None) => Status::Working,
        };
        let items = turn
            .iter()
            .filter(|item| !matches!(item.what, What::Agent { .. } | What::Error { .. }))
            .cloned()
            .collect();
        Some(Progress {
            after,
            status,
            answer,
            items,
            card,
            error,
        })
    }
}

impl Agents {
    /// Nothing when the message is not in the session's conversation, or when
    /// nothing was said there.
    pub fn progress(&self, session: Uuid, after: Option<Uuid>) -> Option<Progress> {
        self.sessions().get(&session)?.progress(after)
    }
}
