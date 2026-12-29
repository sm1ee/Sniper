//! What was said beside a session, kept in the session's own folder: it is
//! there again after a restart, and goes with the session.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{pictures, Agents, AskState, Choice, Conversation, File, Item, Mode, Said, Step, What};

const FILE: &str = "agent.json";
/// One that could not be read, as a later version wrote it. The pictures and the
/// files of the session stay with it.
pub(super) const UNREAD: &str = "agent.unread.json";

/// What the file holds. The mode and what is not asked about again are left
/// out: after a restart the agent asks before it sends.
#[derive(Serialize, Deserialize)]
struct Kept {
    #[serde(flatten)]
    said: Said,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    choice: Option<Choice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous: Option<Said>,
}

impl Conversation {
    /// One that goes on from what was said. The program that answers next is
    /// told it: none keeps a conversation of its own.
    pub(super) fn again(said: Said, revision: u64) -> Self {
        let items = said.items.into_iter().zip(1..).map(|(mut what, id)| {
            if let What::Ask { state, .. } | What::Allow { state, .. } = &mut what {
                if *state == AskState::Waiting {
                    *state = AskState::Ended;
                }
            }
            if let What::Step(Step { file, .. }) = &mut what {
                what = file.take().map_or(what, File::made);
            }
            Item { id, revision, what }
        });
        Self {
            id: said.conversation,
            items: items.collect(),
            ..Self::new(Mode::default(), revision)
        }
    }

    fn from_kept(kept: Kept, revision: u64) -> Self {
        Self {
            choice: kept.choice,
            previous: kept.previous,
            saved: revision,
            ..Self::again(kept.said, revision)
        }
    }

    fn changed_at(&self) -> u64 {
        let items = self.items.iter().map(|item| item.revision);
        items.max().unwrap_or(0).max(self.revision)
    }
}

impl Agents {
    /// `folder` has a folder for each session, named by its id.
    pub fn kept_in(folder: PathBuf) -> Self {
        Self {
            folder: Some(folder),
            ..Self::default()
        }
    }

    /// Brings back what was said in a session before Sniper started again.
    /// Asked before anything is read or changed there.
    pub async fn open(&self, session: Uuid) {
        let Some(folder) = &self.folder else { return };
        if self.sessions().contains_key(&session) {
            return;
        }
        let path = folder.join(session.to_string()).join(FILE);
        let read = tokio::task::spawn_blocking(move || read(&path)).await;
        if let Ok(Some(kept)) = read {
            self.change(|sessions, revision| {
                sessions
                    .entry(session)
                    .or_insert_with(|| Conversation::from_kept(kept, revision));
            });
        }
    }

    /// Writes what was said since the last time. A conversation the agent
    /// works in is written once it is done, or by `save_so_far`.
    pub async fn save(&self) {
        self.save_those(|_, it| !it.working).await
    }

    /// Writes one conversation while the agent works in it. A turn can take
    /// hours, and Sniper can be killed in it.
    pub(super) async fn save_so_far(&self, session: Uuid) {
        self.save_those(|its, _| *its == session).await
    }

    async fn save_those(&self, are: impl Fn(&Uuid, &Conversation) -> bool) {
        let Some(folder) = &self.folder else { return };
        // One at a time, so that an older state is not written over a newer.
        let _saving = self.saving.lock().await;
        let mut due = Vec::new();
        for (session, it) in self.sessions().iter_mut() {
            let changed_at = it.changed_at();
            if changed_at <= it.saved || !are(session, it) {
                continue;
            }
            it.saved = changed_at;
            let kept = Kept {
                said: it.said(),
                choice: it.choice.clone(),
                previous: it.previous.clone(),
            };
            due.push((folder.join(session.to_string()).join(FILE), kept));
        }
        let written = tokio::task::spawn_blocking(move || {
            for (path, kept) in due {
                // The session was deleted meanwhile, and gets no folder again.
                let Some(session) = path.parent().filter(|folder| folder.is_dir()) else {
                    continue;
                };
                match crate::session::write_json(&path, &kept) {
                    Ok(()) => {
                        let kept = std::iter::once(&kept.said).chain(&kept.previous);
                        pictures::sweep(session, kept);
                    }
                    Err(error) => {
                        tracing::warn!(?error, "failed to keep what was said to an agent")
                    }
                }
            }
        });
        let _ = written.await;
    }
}

fn read(path: &Path) -> Option<Kept> {
    let bytes = std::fs::read(path).ok()?;
    let kept = serde_json::from_slice(&bytes).inspect_err(|error| {
        tracing::warn!(?error, "failed to read what was said to an agent");
        // The next save would go over it.
        let _ = std::fs::rename(path, path.with_file_name(UNREAD));
    });
    kept.ok()
}
