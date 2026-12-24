//! The files of a conversation: which there can be, and how they are kept. A
//! session has them in a folder of their own, beside that of the pictures.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{pictures, Agents, What, RUN_ENDED};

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
}

/// The files that a line of the conversation names.
pub(super) fn of(line: &What) -> &[File] {
    match line {
        What::File { file } => std::slice::from_ref(file),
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
            let made = |item: &&super::Item| matches!(item.what, What::File { .. });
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
        let line = What::File { file: file.clone() };
        self.change_run(token, |conversation, revision| {
            conversation.push(line, revision)
        })
        .ok_or(RUN_ENDED)?;
        Ok(file)
    }

    /// A file of a session's conversation, by its id or its name: the last one
    /// of that name.
    pub async fn file(&self, session: Uuid, which: &str) -> Option<(File, Vec<u8>)> {
        let file = {
            let sessions = self.sessions();
            let lines = sessions.get(&session)?.items.iter();
            let mut files = lines.flat_map(|item| of(&item.what)).rev();
            files
                .find(|file| file.name == which || file.id.to_string() == which)?
                .clone()
        };
        let bytes = self.read_kept(session, FOLDER, file.id).await?;
        Some((file, bytes))
    }
}
