//! What a value reaches that is more than data: a file of the server. It is
//! tried only where the value looks like a path, and the proof is the file, so no
//! page has to keep still for it.

use super::*;
use crate::scanner::{scan_transaction, ScannerConfig};

/// The words in a name that say that its value names a file.
const FILE_WORDS: [&str; 32] = [
    "file",
    "filename",
    "path",
    "page",
    "template",
    "tpl",
    "lang",
    "language",
    "locale",
    "doc",
    "document",
    "folder",
    "dir",
    "directory",
    "include",
    "view",
    "theme",
    "skin",
    "layout",
    "module",
    "style",
    "stylesheet",
    "download",
    "attachment",
    "report",
    "log",
    "content",
    "load",
    "read",
    "image",
    "img",
    "avatar",
];

/// How many folders it goes up: more than there are above the files of an app.
const UP: usize = 10;
/// How the scanner names the files that are asked for.
const FILES: [&str; 2] = ["/etc/passwd in response", "win.ini in response"];
/// How a file outside its folder is named, as a finding says it.
const WAYS: [&str; 5] = ["../", "/", "....//", "%2e%2e%2f", "file://"];

/// What else is tried in a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reach {
    File,
}

impl Reach {
    /// The most requests that it takes.
    fn most(self) -> usize {
        match self {
            // Whether it is a path, and one, the control and the second time.
            Self::File => 4 + WAYS.len() + 2,
        }
    }

    /// Those where nothing reacts.
    fn usual(self) -> usize {
        match self {
            Self::File => 2,
        }
    }

    fn says(self) -> &'static str {
        match self {
            Self::File => "also as a path, up to /etc/passwd or win.ini",
        }
    }
}

impl Input {
    pub(super) fn reaches(&self) -> Vec<Reach> {
        let file = self.can_name_a_file().then_some(Reach::File);
        file.into_iter().collect()
    }

    /// Whether it looks like a path or the name of a file, or has the name of one.
    /// The path of the request is none: whatever stands in front tidies that up.
    pub(super) fn can_name_a_file(&self) -> bool {
        static PATH: LazyLock<Regex> = LazyLock::new(|| {
            let name = r"[^\s/\\?#:*<>|@]+";
            Regex::new(&format!(
                r"^[/\\]?{name}(?:[/\\]{name})+$|^[/\\]?{name}\.[A-Za-z][A-Za-z0-9]{{0,4}}$"
            ))
            .expect("valid")
        });
        static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\w.-]+$").expect("valid"));
        let value = &*self.value;
        let named = || self.words().any(|it| FILE_WORDS.contains(&&*it)) && WORD.is_match(value);
        // Not `2026/12/29`, nor an ID.
        self.part != Part::Path
            && value.contains(char::is_alphabetic)
            && !self.is_id()
            && (PATH.is_match(value) || named())
    }

    /// `mail/` and `welcome`.
    fn folder_and_name(&self) -> (&str, &str) {
        let end = self.value.rfind(['/', '\\']).map_or(0, |at| at + 1);
        self.value.split_at(end)
    }
}

impl Plan {
    pub(super) fn reach_sends(&self) -> usize {
        self.reaches.iter().flatten().map(|it| it.most()).sum()
    }

    pub(super) fn usual_reach_sends(&self) -> usize {
        self.reaches.iter().flatten().map(|it| it.usual()).sum()
    }

    /// Which values are tried in which other ways, a line for each way.
    pub(crate) fn tries(&self) -> Vec<String> {
        let line = |reach: Reach| {
            let all = self.inputs.iter().zip(&self.reaches);
            let names = all.filter(|(_, its)| its.contains(&reach));
            let names: Vec<_> = names.map(|(it, _)| &*it.name).collect();
            (!names.is_empty()).then(|| format!("{}: {}", names.join(", "), reach.says()))
        };
        [Reach::File].into_iter().filter_map(line).collect()
    }
}

impl Run {
    /// What came of the other ways, as far as they got.
    pub(super) async fn reaches(
        &mut self,
        asked: &Asked,
        reaches: &[Reach],
        found: &mut Vec<Judged>,
    ) -> Result<(), Ended> {
        for reach in reaches {
            self.asker.doubt = None;
            let judged = match reach {
                Reach::File => self.file(asked).await?,
            };
            found.extend(judged.or_else(|| self.asker.doubt.take().map(Judged::Unclear)));
        }
        Ok(())
    }

    /// Whether the server opens the file that the value names. If so, whether it
    /// opens one that every server has.
    async fn file(&mut self, asked: &Asked) -> Result<Option<Judged>, Ended> {
        let (name, value, aside) = (&asked.input.name, &asked.input.value, short());
        // What takes the end of a path alone, or no path, has an answer for both.
        if self.same_file(asked, "./").await?.is_none()
            || self.same_file(asked, &format!("{aside}/")).await?.is_some()
        {
            return Ok(None);
        }
        // A system goes through no folder that is not there, so this tells less.
        let back = self.same_file(asked, &format!("{aside}/../")).await?;
        let (file, disk, known_as) = match self.same_file(asked, ".\\").await? {
            Some(_) => ("Windows/win.ini", "C:/", "win.ini"),
            None => ("etc/passwd", "/", "/etc/passwd"),
        };
        let (folder, end) = asked.input.folder_and_name();
        let written = |way: &str, file: &str| match way {
            "/" => format!("{disk}{file}"),
            "file://" => format!("file:///{}{file}", disk.trim_start_matches('/')),
            up => format!("{folder}{}{file}", up.repeat(UP)),
        };
        for way in WAYS {
            // What drops such a request would end the check with the third.
            if self.asker.silent > 1 {
                break;
            }
            let attack = asked.input.only(&self.plan.request, &written(way, file));
            let Some((answer, shown)) = self.system_file(&attack).await? else {
                continue;
            };
            // A page about the file has its text, whatever folder it is in.
            let beside = written(way, &format!("{aside}/{file}"));
            let beside = asked.input.only(&self.plan.request, &beside);
            if self.system_file(&beside).await?.is_some() {
                return Ok(None);
            }
            if self.system_file(&attack).await?.is_none() {
                return Ok(Some(Judged::Unclear(self.asker.unclear())));
            }
            let title = format!("{name} opens {known_as}");
            let way = match way {
                "/" => written(way, file),
                way => way.to_string(),
            };
            let says = format!("{title}: {way} gives {shown}");
            let why =
                "The server opens whatever file the value names, as far as the app can read: \
                       its settings, its keys and its source code too.";
            // JSON can write each slash as `\/`.
            let shows = shown.split('/').next().unwrap_or_default().to_string();
            return Ok(Some(Judged::Reacts(Box::new(Found {
                finding: self.finding(title, Severity::High, &says, why, &shown, &answer),
                says,
                shown_by: answer,
                control: Some((asked.base.id, Shows::Text(shows))),
            }))));
        }
        Ok(back.map(|shown_by| {
            let says = format!(
                "{name} is read as a path: {folder}x/../{end} gives the answer of {value}. No file outside its folder came"
            );
            Judged::Told(says, shown_by)
        }))
    }

    /// The answer to the value with these folders in front of its last part, where
    /// it is that to the value itself. What stands before can have to begin so.
    async fn same_file(&mut self, asked: &Asked, more: &str) -> Result<Option<Answer>, Ended> {
        let (folder, name) = asked.input.folder_and_name();
        let its = format!("{folder}{more}{name}");
        let asks = asked.input.only(&self.plan.request, &its);
        let Some(answer) = self.asker.send(&asks).await? else {
            return Ok(None);
        };
        let echo = echo(&[more]);
        let like = self.asker.alike(&asked.base, &answer, &echo).await;
        Ok((like == Some(true)).then_some(answer))
    }

    /// The answer to a request and what in it is of a file of the system, by the
    /// rule of the scanner.
    async fn system_file(
        &mut self,
        asks: &AtOnceRequest,
    ) -> Result<Option<(Answer, String)>, Ended> {
        let Some(answer) = self.asker.send(asks).await? else {
            return Ok(None);
        };
        let its = Arc::clone(&answer);
        let look = move || {
            let mut config = ScannerConfig::default();
            config
                .rules
                .iter_mut()
                .for_each(|(it, on)| *on = it == "info");
            let mut found = scan_transaction(&its, &config).into_iter();
            found.find(|it| FILES.contains(&&*it.title))
        };
        let found = tokio::task::spawn_blocking(look).await.ok().flatten();
        Ok(found.map(|it| (answer, it.evidence)))
    }
}

#[cfg(test)]
#[path = "reaches_tests.rs"]
mod tests;
