//! The files of a conversation: which there can be, and how they are kept. A
//! session has them in a folder of their own, beside that of the pictures.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{pictures, Agents, Step, What, RUN_ENDED};

/// Beside `agent.json`, whose lines name the files in it.
pub(super) const FOLDER: &str = "agent-files";

/// In bytes, as UTF-8.
const LARGEST: usize = 2 * 1024 * 1024;
/// How many the agent makes in one conversation.
const MOST: usize = 50;
const LONGEST_NAME: usize = 120;
/// What a system runs on a double click, or follows to another place. The agent
/// reads what others wrote, and could be talked into one. A page or a script is
/// what a person asks for to show a bug.
const PROGRAMS: &str = "action app appimage bat cmd com command cpl desktop dmg exe fileloc hta \
    inetloc jar jse lnk mobileconfig msc msi pif pkg ps1 reg run scf scr terminal tool url vbe vbs \
    webloc workflow wsf wsh";

/// A file as a line of the conversation names it. Its text is in the folder,
/// under its id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub id: Uuid,
    pub name: String,
    pub size: usize,
    pub lines: usize,
}

impl File {
    fn new(name: String, text: &str) -> Self {
        Self {
            id: Uuid::new_v4(),
            name,
            size: text.len(),
            lines: text.lines().count(),
        }
    }

    /// Whether this is its name or its id.
    pub fn is(&self, which: &str) -> bool {
        self.name == which || self.id.to_string() == which
    }

    /// As a program is told of one.
    pub(super) fn told(&self) -> String {
        let Self {
            name, lines, size, ..
        } = self;
        format!("“{name}” ({lines} lines, {size} bytes)")
    }

    /// The line of one that the agent made.
    pub(super) fn made(self) -> What {
        What::Step(Step {
            text: format!("Made {}", self.name),
            stays: true,
            file: Some(self),
            ..Step::default()
        })
    }
}

/// The files that a line of the conversation names.
pub(super) fn of(line: &What) -> &[File] {
    match line {
        What::Step(step) => step.file.as_slice(),
        What::You { files, .. } => files,
        _ => &[],
    }
}

/// Whether a letter is not seen, and changes how the others read.
fn is_unseen(letter: char) -> bool {
    letter.is_control()
        || matches!(letter, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Why the agent cannot give a file this name, for it to read.
fn check_name(name: &str) -> Result<(), String> {
    // Windows leaves out a dot or a space at the end, and what is before it
    // is the ending then.
    let is_bare = !name.is_empty()
        && !name.contains(['/', '\\'])
        && !name.contains(is_unseen)
        && !name.starts_with('.')
        && !name.ends_with(['.', ' ']);
    if !is_bare {
        return Err(
            "A file has a bare name such as report.md: no folder, no control character, and no \
             dot at its beginning or end."
                .to_string(),
        );
    }
    if name.chars().count() > LONGEST_NAME {
        return Err(format!("A name has {LONGEST_NAME} characters at most."));
    }
    let ending = name.rsplit_once('.').map(|(_, ending)| ending);
    let ending = ending.unwrap_or_default().to_ascii_lowercase();
    if PROGRAMS.split(' ').any(|program| program == ending) {
        return Err(format!(
            "A double click on a .{ending} file runs something or leads elsewhere, so none is made. \
             Use another ending, such as .txt."
        ));
    }
    Ok(())
}

fn check_text(text: &str) -> Result<(), String> {
    if text.len() > LARGEST {
        return Err(format!("A file has {} MB at most.", LARGEST >> 20));
    }
    Ok(())
}

/// The files that the person puts beside a message, by name and text. The error
/// is for them.
pub fn given(
    files: impl IntoIterator<Item = (String, String)>,
) -> Result<Vec<(File, String)>, String> {
    let mut given: Vec<(File, String)> = Vec::new();
    for (name, text) in files {
        check_text(&text)?;
        if text.contains('\0') {
            return Err("Only text files and images can be sent.".to_string());
        }
        let no_name = |letter| is_unseen(letter) || matches!(letter, '/' | '\\');
        let name = name.replace(no_name, "_");
        // No file system has a longer one.
        let bare: String = name.chars().take(255).collect();
        // The agent asks for one by its name.
        let is_free = |name: &String| given.iter().all(|(file, _)| file.name != *name);
        let others = (2..).map(|number| format!("({number}) {bare}"));
        let name = std::iter::once(bare.clone()).chain(others).find(is_free);
        given.push((File::new(name.unwrap_or_default(), &text), text));
    }
    Ok(given)
}

impl Agents {
    /// Keeps a file that the agent of a run made, and shows it in its
    /// conversation. The error is for the agent.
    pub async fn make_file(&self, token: &str, name: String, text: String) -> Result<File, String> {
        check_name(&name)?;
        check_text(&text)?;
        let session = self.session_of(token).ok_or(RUN_ENDED)?;
        let folder = self.folder_of(session, FOLDER);
        let folder = folder.ok_or("No file is kept here.")?;
        // Held until the conversation names it, as for the pictures of a message.
        let _saving = self.saving.lock().await;
        let is_full = self.sessions().get(&session).is_some_and(|it| {
            let made =
                |item: &&super::Item| matches!(&item.what, What::Step(it) if it.file.is_some());
            it.items.iter().filter(made).count() >= MOST
        });
        if is_full {
            return Err(format!(
                "This conversation has {MOST} files, and takes no more."
            ));
        }
        let file = File::new(name, &text);
        let files = vec![(folder.join(file.id.to_string()), text.into_bytes())];
        pictures::keep(folder, files)
            .await
            .map_err(|error| format!("The file was not kept: {error}"))?;
        let line = file.clone().made();
        self.change_run(token, |conversation, revision| {
            conversation.push(line, revision)
        })
        .ok_or(RUN_ENDED)?;
        Ok(file)
    }

    /// The files of a session's conversation, in its order.
    pub fn files(&self, session: Uuid) -> Vec<File> {
        let sessions = self.sessions();
        let Some(conversation) = sessions.get(&session) else {
            return Vec::new();
        };
        let read = conversation.items.iter().flat_map(|item| of(&item.what));
        let unread = conversation.unread.iter().flat_map(|it| &it.files);
        read.chain(unread).cloned().collect()
    }

    /// One of them, by its id or its name: the last one of that name.
    pub async fn file(&self, session: Uuid, which: &str) -> Option<(File, Vec<u8>)> {
        let mut files = self.files(session).into_iter().rev();
        let file = files.find(|file| file.is(which))?;
        let bytes = self.read_kept(session, FOLDER, file.id).await?;
        Some((file, bytes))
    }
}
