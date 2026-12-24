//! The pictures of a conversation: which there can be, and the folder a
//! session keeps them in, one file for each.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use base64::Engine as _;
use uuid::Uuid;

use super::{files, Agents, Choice, File, Kind, Message, Place, Read, Said, What};

/// Beside `agent.json`, whose lines name the files in it.
const FOLDER: &str = "agent-pictures";

/// How many go with one message, and to a program that takes over. OMP gives a
/// provider it has no rule for no more in one request.
pub const MOST: usize = 5;
/// In bytes. The panel makes a larger one smaller before it sends it.
pub const LARGEST: usize = 1024 * 1024;
/// On either side, in pixels. Every program takes one of this size.
pub const LONGEST: u32 = 2000;
/// In all, of one that a window shows and no program is given. Each takes four
/// bytes of memory. The panel has the same number for what is pasted.
const MOST_PIXELS: u64 = 50_000_000;

/// What a picture is by its own bytes. SVG is none: it can carry script.
pub fn kind(bytes: &[u8]) -> Option<&'static str> {
    let head = &bytes[..bytes.len().min(12)];
    crate::service_map::favicon_type(head).filter(|kind| *kind != "image/x-icon")
}

/// Its width and height, as the head of the file has them. It is not decoded:
/// a small file can unpack to gigabytes.
pub fn size(bytes: &[u8]) -> Option<(u32, u32)> {
    // Up to four bytes at a place, the first one the lowest.
    let little = |at: usize, length: usize| {
        let part = bytes.get(at..at + length)?;
        Some(
            part.iter()
                .rev()
                .fold(0, |all, byte| all << 8 | u32::from(*byte)),
        )
    };
    let big = |at: usize, length: usize| {
        let part = bytes.get(at..at + length)?;
        Some(part.iter().fold(0, |all, byte| all << 8 | u32::from(*byte)))
    };
    match (kind(bytes)?, bytes.get(12..16)) {
        ("image/png", Some(b"IHDR")) => Some((big(16, 4)?, big(20, 4)?)),
        ("image/gif", _) => Some((little(6, 2)?, little(8, 2)?)),
        ("image/webp", Some(b"VP8 ")) => Some((little(26, 2)? & 0x3FFF, little(28, 2)? & 0x3FFF)),
        ("image/webp", Some(b"VP8L")) => {
            let sides = little(21, 4)?;
            Some(((sides & 0x3FFF) + 1, (sides >> 14 & 0x3FFF) + 1))
        }
        ("image/webp", Some(b"VP8X")) => Some((little(24, 3)? + 1, little(27, 3)? + 1)),
        ("image/jpeg", _) => {
            let mut at = 2;
            loop {
                match (*bytes.get(at)?, *bytes.get(at + 1)?) {
                    (0xFF, 0xFF) => at += 1,
                    // The frame, whichever way it is coded.
                    (0xFF, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) => {
                        return Some((big(at + 7, 2)?, big(at + 5, 2)?));
                    }
                    (0xFF, 0xD9 | 0xDA) => return None,
                    (0xFF, _) => at += 2 + big(at + 2, 2)? as usize,
                    _ => return None,
                }
            }
        }
        _ => None,
    }
}

/// Whether a window can show one from captured traffic.
pub fn can_show(bytes: &[u8]) -> bool {
    size(bytes).is_some_and(|(width, height)| u64::from(width) * u64::from(height) <= MOST_PIXELS)
}

/// What it is, or in a line for the person why it is not taken.
pub fn check(bytes: &[u8]) -> Result<&'static str, String> {
    let kind = kind(bytes).ok_or("Only PNG, JPEG, GIF and WebP images can be sent.")?;
    if bytes.len() > LARGEST {
        return Err(format!("An image can have {} MB at most.", LARGEST >> 20));
    }
    match size(bytes) {
        Some((width, height)) if width.min(height) > 0 => match width.max(height) > LONGEST {
            true => Err(format!(
                "An image can have {LONGEST} pixels on a side at most."
            )),
            false => Ok(kind),
        },
        _ => Err("This image cannot be read.".to_string()),
    }
}

/// One as the programs are given it: what it is, and its bytes in base64.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Picture {
    pub kind: &'static str,
    pub data: String,
}

/// Removes the pictures and the files that none of the conversations of a
/// session names.
pub(super) fn sweep<'a>(session: &Path, kept: impl Iterator<Item = &'a Said>) {
    // What that conversation names is not known.
    if session.join(super::kept::UNREAD).exists() {
        return;
    }
    let mut named = HashSet::new();
    for line in kept.flat_map(|said| &said.items) {
        if let What::You { pictures, .. } = line {
            named.extend(pictures.iter().map(Uuid::to_string));
        }
        named.extend(files::of(line).iter().map(|file| file.id.to_string()));
    }
    let folders = [FOLDER, files::FOLDER].map(|folder| std::fs::read_dir(session.join(folder)));
    for file in folders.into_iter().flatten().flatten().flatten() {
        if !file
            .file_name()
            .to_str()
            .is_some_and(|name| named.contains(name))
        {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

fn write(folder: &Path, files: &[(PathBuf, Vec<u8>)]) -> anyhow::Result<()> {
    // Not with the folder above it: a session that was deleted gets none again.
    if let Err(error) = std::fs::create_dir(folder) {
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error.into());
        }
    }
    crate::platform::tighten_private_dir(folder)?;
    for (path, bytes) in files {
        crate::templates::library::write_atomically(path, bytes)?;
    }
    Ok(())
}

/// The same off the runtime, which it would hold up.
pub(super) async fn keep(folder: PathBuf, files: Vec<(PathBuf, Vec<u8>)>) -> anyhow::Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    tokio::task::spawn_blocking(move || write(&folder, &files)).await?
}

impl Agents {
    /// Where a session has its pictures or its files.
    pub(super) fn folder_of(&self, session: Uuid, name: &str) -> Option<PathBuf> {
        let folder = self.folder.as_ref()?;
        Some(folder.join(session.to_string()).join(name))
    }

    /// Gives the agent what the person wrote, with the pictures and the files
    /// they put beside it. The error is for the person, who has it all still.
    pub async fn say(
        self: &Arc<Self>,
        session: Uuid,
        mut message: Message,
        pictures: Vec<Vec<u8>>,
        files: Vec<(File, String)>,
        last: Choice,
        place: Place,
    ) -> Result<Uuid, String> {
        if pictures.is_empty() && files.is_empty() {
            return self.message(session, message, last, place);
        }
        let chosen = self
            .sessions()
            .get(&session)
            .and_then(|it| it.choice.clone());
        let choice = chosen.unwrap_or_else(|| last.clone());
        // These two say which models take pictures, once they were asked.
        if !pictures.is_empty()
            && matches!(choice.agent, Kind::Codex | Kind::Omp)
            && !self.programs.has_listed(choice.agent)
        {
            self.installed(Read::Old, &place.folder).await;
        }
        // A no can be an old one, or come from a question that failed.
        if !pictures.is_empty()
            && choice.agent == Kind::Omp
            && self.programs.refuses_pictures(&choice).is_some()
        {
            self.programs.ask_omp(Duration::ZERO, &place.folder).await;
        }
        let folder = |name| self.folder_of(session, name).ok_or("Nothing is kept here.");
        let (images, texts) = (folder(FOLDER)?, folder(files::FOLDER)?);
        message.pictures = pictures.iter().map(|_| Uuid::new_v4()).collect();
        let paths = message
            .pictures
            .iter()
            .map(|id| images.join(id.to_string()));
        let pictures: Vec<_> = paths.zip(pictures).collect();
        let paths = files
            .iter()
            .map(|(file, _)| texts.join(file.id.to_string()));
        let paths: Vec<_> = paths.collect();
        let (named, files): (_, Vec<_>) = files.into_iter().unzip();
        message.files = named;
        let files = paths
            .into_iter()
            .zip(files.into_iter().map(String::into_bytes));
        let files: Vec<_> = files.collect();
        let written = pictures.iter().chain(&files);
        let written: Vec<_> = written.map(|(path, _)| path.clone()).collect();
        // Held until the message names them: what nothing names is swept away
        // when a conversation is written.
        let _saving = self.saving.lock().await;
        keep(images, pictures)
            .await
            .map_err(|error| format!("The image was not kept: {error}"))?;
        keep(texts, files)
            .await
            .map_err(|error| format!("The file was not kept: {error}"))?;
        let said = self.message(session, message, last, place);
        if said.is_err() {
            let remove = move || {
                for path in written {
                    let _ = std::fs::remove_file(path);
                }
            };
            let _ = tokio::task::spawn_blocking(remove).await;
        }
        said
    }

    /// A picture that went with a message, by its name.
    pub async fn picture(&self, session: Uuid, id: Uuid) -> Option<Vec<u8>> {
        self.read_kept(session, FOLDER, id).await
    }

    pub(super) async fn read_kept(&self, session: Uuid, folder: &str, id: Uuid) -> Option<Vec<u8>> {
        let path = self.folder_of(session, folder)?.join(id.to_string());
        let read = tokio::task::spawn_blocking(move || std::fs::read(path)).await;
        read.ok()?.ok()
    }

    /// Those that go with a message, for its program.
    pub(super) async fn read_pictures(&self, session: Uuid, names: &[Uuid]) -> Vec<Picture> {
        let mut pictures = Vec::new();
        for id in names {
            let bytes = self.picture(session, *id).await.unwrap_or_default();
            pictures.extend(kind(&bytes).map(|kind| {
                let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
                Picture { kind, data }
            }));
        }
        pictures
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The head of a PNG of this size, which is all that is looked at.
    pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes
    }

    fn webp(chunk: &[u8]) -> Vec<u8> {
        [b"RIFF\0\0\0\0WEBP".as_slice(), chunk].concat()
    }

    #[test]
    fn a_picture_is_told_by_its_bytes_and_measured_by_its_head() {
        let jpeg = |marker: u8| {
            let mut bytes = b"\xff\xd8\xff\xe0\0\x04\0\0\xff\xc4\0\x04\0\0\xff\xff".to_vec();
            bytes.extend([marker, 0, 11, 8, 0x01, 0xE0, 0x02, 0x80, 3]);
            bytes
        };
        let gif = b"GIF89a\x80\x02\xe0\x01".to_vec();
        let lossy = webp(b"VP8 \0\0\0\0\0\0\0\x9d\x01\x2a\x80\x02\xe0\x01");
        // 14 bits each, less one: 639 and 479.
        let lossless = webp(
            &[
                b"VP8L\0\0\0\0\x2f".as_slice(),
                &0x0077_C27F_u32.to_le_bytes(),
            ]
            .concat(),
        );
        let extended = webp(b"VP8X\0\0\0\0\0\0\0\0\x7f\x02\0\xdf\x01\0");
        for (name, bytes, is) in [
            ("png", png(640, 480), "image/png"),
            ("baseline jpeg", jpeg(0xC0), "image/jpeg"),
            ("progressive jpeg", jpeg(0xC2), "image/jpeg"),
            ("gif", gif, "image/gif"),
            ("lossy webp", lossy, "image/webp"),
            ("lossless webp", lossless, "image/webp"),
            ("extended webp", extended, "image/webp"),
        ] {
            assert_eq!(kind(&bytes), Some(is), "{name}");
            assert_eq!(size(&bytes), Some((640, 480)), "{name}");
            assert_eq!(check(&bytes), Ok(is), "{name}");
            // Cut short anywhere it has no size, and nothing breaks.
            for length in 0..bytes.len() - 1 {
                assert!(check(&bytes[..length]).is_err(), "{name} of {length}");
            }
        }
    }

    #[test]
    fn what_is_no_picture_or_too_large_is_refused_in_a_line() {
        let refused = |bytes: &[u8]| check(bytes).unwrap_err();
        let other = "Only PNG, JPEG, GIF and WebP images can be sent.";
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script/></svg>";
        for bytes in [
            svg.as_slice(),
            b"%PDF-1.7 and more",
            b"\0\0\x01\0\x01\0\x10\x10\0\0\0\0",
            b"",
        ] {
            assert_eq!(refused(bytes), other);
        }
        assert_eq!(check(&png(LONGEST, 1)), Ok("image/png"));
        let too_wide = "An image can have 2000 pixels on a side at most.";
        assert_eq!(refused(&png(LONGEST + 1, 1)), too_wide);
        assert_eq!(refused(&png(1, u32::MAX)), too_wide);
        assert_eq!(refused(&png(0, 10)), "This image cannot be read.");
        let mut heavy = png(10, 10);
        heavy.resize(LARGEST, 0);
        assert_eq!(check(&heavy), Ok("image/png"));
        heavy.push(0);
        assert_eq!(refused(&heavy), "An image can have 1 MB at most.");
    }
}
