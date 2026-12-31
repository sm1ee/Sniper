//! What a value reaches that is more than data: a file of the server, the place
//! that a browser is sent to, and the headers of the answer. Each is tried only
//! where the value looks like a path, or where the captured answer leads to it or
//! has it in a header. The proof is the file, the address that a browser would
//! open, or the header, so no page has to keep still for it.

use url::{Position, Url};

use super::*;
use crate::{recon_sources::entity_decode, scanner::given_to};

use operators::only_reads;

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
/// The one that is asked for where the request may write, empty or delete what it
/// names. The kernel makes it anew for whoever reads it, and lets nobody change it.
const NOBODYS: &str = "/proc/version";
/// How a file outside its folder is named, as a finding says it.
const WAYS: [&str; 5] = ["../", "/", "....//", "%2e%2e%2f", "file://"];
/// Those of `elsewhere`.
const MOST_ADDRESSES: usize = 10;
/// A line break, and two characters whose last bytes are one: what cuts each down
/// to a byte writes it, and a check for the two bytes does not see it.
const BREAKS: [(&str, &str); 2] = [
    ("\r\n", "%0D%0A"),
    ("\u{560d}\u{560a}", "%E5%98%8D%E5%98%8A"),
];
/// These have no value of a request, though a number can stand in them.
const OF_THE_SERVER: [&str; 7] = [
    "age",
    "content-length",
    "date",
    "etag",
    "expires",
    "keep-alive",
    "last-modified",
];

/// What else is tried in a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reach {
    File,
    /// In a request that can change data.
    Unchangeable,
    Redirect,
    Header,
}

impl Reach {
    const ALL: [Self; 4] = [Self::File, Self::Unchangeable, Self::Redirect, Self::Header];

    /// The most requests that it takes.
    fn most(self) -> usize {
        match self {
            // Whether it is a path, both files, and the control and the second time.
            Self::File => 4 + 2 * WAYS.len() + 2,
            Self::Unchangeable => 4 + WAYS.len() + 2,
            Self::Redirect => MOST_ADDRESSES + 1,
            Self::Header => BREAKS.len() + 1,
        }
    }

    /// Those where nothing reacts.
    fn usual(self) -> usize {
        match self {
            Self::File | Self::Unchangeable => 2,
            Self::Redirect => MOST_ADDRESSES,
            Self::Header => BREAKS.len(),
        }
    }

    fn says(self) -> &'static str {
        match self {
            Self::File => "also as a path, up to /etc/passwd or win.ini",
            Self::Unchangeable => "also as a path, up to /proc/version, which nothing can change",
            Self::Redirect => "also as an address at example.com, which Sniper does not open",
            Self::Header => "also with a line break and a header behind it",
        }
    }
}

impl Input {
    /// What the captured answer does with the value says the rest.
    pub(super) fn reaches(&self, captured: &TransactionRecord) -> Vec<Reach> {
        let is_tried = |reach: &Reach| match reach {
            // No file is in the answer to a HEAD.
            Reach::File => only_reads(captured) && self.can_name_a_file(),
            Reach::Unchangeable => {
                captured.method != "HEAD" && !only_reads(captured) && self.can_name_a_file()
            }
            Reach::Redirect => self.is_where_it_leads(captured),
            Reach::Header => self.is_in_a_header(captured),
        };
        Reach::ALL.into_iter().filter(is_tried).collect()
    }

    /// Whether the answer sends a browser to the value. Not where that stands in
    /// the query of the address.
    fn is_where_it_leads(&self, answer: &TransactionRecord) -> bool {
        let value = self.value.trim();
        let Some((from, Leads { to, .. })) = address(answer).zip(leads_to(answer)) else {
            return false;
        };
        // The host of a path is the one that the server puts in front.
        let has_host = value.contains("//") || Url::parse(value).is_ok();
        let told = |url: &Url| match has_host {
            true => percent_decode(url.as_str()),
            false => percent_decode(&url[Position::BeforePath..]),
        };
        let to = told(&to);
        let forms = [value.to_string(), format!("/{value}")];
        let mut forms = forms.iter().filter_map(|it| from.join(it).ok());
        !value.is_empty()
            && forms.any(|its| {
                let rest = to.strip_prefix(&told(&its));
                rest.is_some_and(|it| it.is_empty() || it.starts_with(['?', '#', '&', '/']))
            })
    }

    /// Whether a header of the answer has the value, as a word of its own.
    fn is_in_a_header(&self, answer: &TransactionRecord) -> bool {
        let value = &*self.value;
        let goes_on = |one: Option<char>, next: Option<char>| {
            let is_word =
                |it: Option<char>| it.is_some_and(|it| it.is_alphanumeric() || "-_".contains(it));
            is_word(one) && is_word(next)
        };
        let has = |text: &str| {
            text.match_indices(value).any(|(at, _)| {
                let (before, after) = (&text[..at], &text[at + value.len()..]);
                !goes_on(before.chars().next_back(), value.chars().next())
                    && !goes_on(value.chars().next_back(), after.chars().next())
            })
        };
        let headers = answer.response.iter().flat_map(|it| &it.headers);
        let mut headers =
            headers.filter(|it| !OF_THE_SERVER.contains(&&*it.name.to_ascii_lowercase()));
        value.len() > 1 && headers.any(|it| has(&it.value) || has(&percent_decode(&it.value)))
    }

    /// Whether it looks like a path or the name of a file, or has the name of one.
    /// The path of the request is none: whatever stands in front tidies that up.
    pub(super) fn can_name_a_file(&self) -> bool {
        const KIND: &str = r"\.[A-Za-z][A-Za-z0-9]{0,4}$";
        static PATH: LazyLock<Regex> = LazyLock::new(|| {
            let name = r"[^\s/\\?#:*<>|@]+";
            Regex::new(&format!(
                r"^[/\\]?{name}(?:[/\\]{name})+$|^[/\\]?{name}{KIND}"
            ))
            .expect("valid")
        });
        // `Annual report.pdf`, where the name says that it is a file.
        static WORD: LazyLock<Regex> = LazyLock::new(|| {
            let name = r"[^\r\n/\\?#:*<>|]+";
            Regex::new(&format!(r"^[\w.-]+$|^[/\\]?{name}(?:[/\\]{name})*{KIND}")).expect("valid")
        });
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

    /// What the person has to know of a password in it, and which values are tried in which
    /// other ways, a line for each.
    pub(crate) fn tries(&self) -> Vec<String> {
        let line = |reach: Reach| {
            let all = self.inputs.iter().zip(&self.reaches);
            let names = all.filter(|(_, its)| its.contains(&reach));
            let names: Vec<_> = names.map(|(it, _)| &*it.name).collect();
            (!names.is_empty()).then(|| format!("{}: {}", names.join(", "), reach.says()))
        };
        let reaches = Reach::ALL.into_iter().filter_map(line);
        let warns = self.warns().into_iter();
        let entities = self.tries_entities();
        let all = warns.chain(reaches).chain(entities);
        all.chain(self.not_tried()).collect()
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
            (self.asker.doubt, self.asker.once) = (None, None);
            let judged = match reach {
                Reach::File => self.file(asked, false).await,
                Reach::Unchangeable => self.file(asked, true).await,
                Reach::Redirect => self.redirect(asked).await,
                Reach::Header => self.header(asked).await,
            };
            let once = |(says, answer): (String, Answer), why: &str| {
                Judged::Once(format!("{says} once: {why}"), answer)
            };
            let came = self.asker.once.take();
            match judged {
                Ok(Some(Judged::Unclear(why))) => found.push(match came {
                    Some(came) => once(came, &why),
                    None => Judged::Unclear(why),
                }),
                Ok(judged) => {
                    found.extend(judged.or_else(|| self.asker.doubt.take().map(Judged::Unclear)));
                }
                Err(why) => {
                    found.extend(came.map(|it| once(it, NOT_SURE)));
                    return Err(why);
                }
            }
        }
        Ok(())
    }

    /// Whether the server opens the file that the value names. If so, whether it
    /// opens one that every server has.
    async fn file(&mut self, asked: &Asked, changes: bool) -> Result<Option<Judged>, Ended> {
        let (name, value, aside) = (&asked.input.name, &asked.input.value, short());
        // What takes the end of a path alone, or no path, has an answer for both.
        if self.same_file(asked, "./").await?.is_none()
            || self.same_file(asked, &format!("{aside}/")).await?.is_some()
        {
            return Ok(None);
        }
        // A system goes through no folder that is not there, so this tells less.
        let back = self.same_file(asked, &format!("{aside}/../")).await?;
        let windows = self.same_file(asked, ".\\").await?;
        // An app on Linux can read a backslash as a slash too.
        let windows = windows.map(|_| ("Windows/win.ini", "C:/", "win.ini"));
        let files = match changes {
            true => vec![(&NOBODYS[1..], "/", NOBODYS)],
            false => {
                let passwd = ("etc/passwd", "/", "/etc/passwd");
                windows.into_iter().chain([passwd]).collect()
            }
        };
        let (folder, end) = asked.input.folder_and_name();
        // The part that was captured can lie behind the end of this file.
        let mut whole = self.plan.request.clone();
        let headers = &mut whole.request.headers;
        headers.retain(|it| !it.name.trim().eq_ignore_ascii_case("range"));
        let folders = folder.matches(['/', '\\']).count();
        let ways = files.into_iter().flat_map(|it| WAYS.map(|way| (it, way)));
        for ((file, disk, known_as), way) in ways {
            let written = |way: &str, file: &str| match way {
                "/" => format!("{disk}{file}"),
                "file://" => format!("file:///{}{file}", disk.trim_start_matches('/')),
                up => format!("{folder}{}{file}", up.repeat(UP + folders)),
            };
            // What drops such a request would end the check with the third.
            if self.asker.silent > 1 {
                break;
            }
            let attack = asked.input.only(&whole, &written(way, file));
            let Some((answer, shown)) = self.system_file(&attack).await? else {
                continue;
            };
            let known_way = match way {
                "/" => written(way, file),
                way => way.to_string(),
            };
            let says = format!("{known_way} gave {shown}");
            self.asker.once = Some((says, Arc::clone(&answer)));
            // A page about the file has its text, whatever folder it is in.
            let beside = written(way, &format!("{aside}/{file}"));
            let beside = asked.input.only(&whole, &beside);
            if self.system_file(&beside).await?.is_some() {
                return Ok(None);
            }
            if self.system_file(&attack).await?.is_none() {
                return Ok(Some(Judged::Unclear(self.asker.unclear())));
            }
            let title = format!("{name} opens {known_as}");
            let says = format!("{title}: {known_way} gives {shown}");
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
                leads_to: None,
            }))));
        }
        Ok(back.map(|shown_by| {
            let says = format!(
                "{name} is read as a path: {folder}x/../{end} gives the answer of {value}. No file outside its folder came"
            );
            Judged::Told(says, shown_by)
        }))
    }

    /// Whether a browser goes to whatever host the value names. That is one that
    /// nobody has, and Sniper follows no redirect.
    async fn redirect(&mut self, asked: &Asked) -> Result<Option<Judged>, Ended> {
        let (input, request) = (&asked.input, self.plan.request.clone());
        let Some((from, own)) = address(&asked.base).zip(leads_to(&asked.base)) else {
            return Ok(None);
        };
        // Its own address can stand in front of a path.
        let is_glued = own.text.starts_with("http") && input.value.starts_with('/');
        let host = || format!("{}.example.com", random_name());
        for at in 0..elsewhere(&host(), &from, &own.to, is_glued).len() {
            if self.asker.silent > 1 {
                break;
            }
            let mut shown = None;
            // Each time another one, or it can be an answer out of a cache.
            for round in 0..2 {
                let host = host();
                let value = elsewhere(&host, &from, &own.to, is_glued).swap_remove(at);
                let answer = self.asker.send(&input.only(&request, &value)).await?;
                let leads = answer.as_ref().and_then(|it| leads_to(it));
                let is_there = |leads: &Leads| {
                    let before = leads.site().and_then(|it| it.strip_suffix(&*host));
                    before.is_some_and(|it| it.is_empty() || it.ends_with('.'))
                };
                match answer.zip(leads.filter(is_there)) {
                    Some((answer, leads)) => {
                        let says = format!(
                            "{} sent a browser to {}",
                            value.replace('\t', "\\t"),
                            &leads.to[..Position::AfterPath]
                        );
                        self.asker.once = Some((says, Arc::clone(&answer)));
                        shown = Some((answer, leads, value));
                    }
                    None if round == 0 => break,
                    None => return Ok(Some(Judged::Unclear(self.asker.unclear()))),
                }
            }
            let Some((answer, leads, value)) = shown else {
                continue;
            };
            let title = format!("{}{LEADS_AWAY}", input.name);
            // Without what the server puts behind it: that can be the code of a sign-in.
            let site = &leads.to[..Position::AfterPath];
            let says = format!(
                "{title}: {} sends a browser to {site}",
                value.replace('\t', "\\t")
            );
            let parts = [&*value, site];
            let part = parts.into_iter().find(|it| leads.text.contains(it));
            let part = part.or(leads.to.host_str()).unwrap_or_default();
            let part = part.to_string();
            // `origin:port@host` reads as a password, and no text is shown by one that
            // is hidden.
            let shown = |it: &str| it[it.find('@').unwrap_or(0)..].to_string();
            let path = request.request.path.split('?').next().unwrap_or_default();
            let signs_in = signs_in_on(path) || input.words().collect::<String>() == "redirecturi";
            let (severity, why) = match signs_in {
                true => (
                    Severity::Medium,
                    "Whoever signs in by a link of somebody else ends at their page, and what the \
                     sign-in puts in the address goes there too.",
                ),
                false => (
                    Severity::Low,
                    "A link to this site can end at the page of somebody else.",
                ),
            };
            let (evidence, shows) = match leads.header {
                Some(name) => (
                    format!("{name}: {part}"),
                    Shows::Header {
                        name: name.to_string(),
                        value: shown(&part),
                    },
                ),
                None => (leads.text.clone(), Shows::Text(shown(&leads.text))),
            };
            return Ok(Some(Judged::Reacts(Box::new(Found {
                finding: self.finding(title, severity, &says, why, &evidence, &answer),
                says,
                shown_by: answer,
                control: Some((asked.base.id, shows)),
                leads_to: leads.site().map(str::to_string),
            }))));
        }
        Ok(None)
    }

    /// Whether a line break in the value ends the header that has it, so that what
    /// stands behind is a header of its own.
    async fn header(&mut self, asked: &Asked) -> Result<Option<Judged>, Ended> {
        for (breaks, written) in BREAKS {
            if self.asker.silent > 1 {
                break;
            }
            let mut shown = None;
            // Each time another name, or it can be an answer out of a cache.
            for round in 0..2 {
                let header = format!("x-{}", random_name());
                let more = format!("{breaks}{header}: 1");
                let asks = asked.input.put(&self.plan.request, "", &more);
                let answer = self.asker.send(&asks).await?;
                let has = |it: &Answer| {
                    let response = it.response.as_ref();
                    response.is_some_and(|it| it.header_value(&header).is_some())
                };
                match answer.filter(has) {
                    Some(answer) => {
                        let says = format!("{written}{header}: 1 came back as a header");
                        self.asker.once = Some((says, Arc::clone(&answer)));
                        shown = Some((answer, header));
                    }
                    None if round == 0 => break,
                    None => return Ok(Some(Judged::Unclear(self.asker.unclear()))),
                }
            }
            let Some((answer, header)) = shown else {
                continue;
            };
            let title = format!("{} adds a header to the answer", asked.input.name);
            let evidence = format!("{header}: 1");
            let says = format!("{title}: {written}{evidence} came back as one of its own");
            let why = "Whoever gets somebody to open such a link can set a cookie in their \
                       browser or lead it to another site, and a cache can keep that answer \
                       for others.";
            let shows = Shows::Header {
                name: header,
                value: "1".to_string(),
            };
            return Ok(Some(Judged::Reacts(Box::new(Found {
                finding: self.finding(title, Severity::Medium, &says, why, &evidence, &answer),
                says,
                shown_by: answer,
                control: Some((asked.base.id, shows)),
                leads_to: None,
            }))));
        }
        Ok(None)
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
    /// patterns of the scanner.
    pub(super) async fn system_file(
        &mut self,
        asks: &AtOnceRequest,
    ) -> Result<Option<(Answer, String)>, Ended> {
        let Some(answer) = self.asker.send(asks).await? else {
            return Ok(None);
        };
        let its = Arc::clone(&answer);
        let look = move || {
            let found = given_to(&its).filter(|it| FILES.contains(&&*it.title));
            found.map(|it| it.evidence).or_else(|| kernel_in(&its))
        };
        let found = tokio::task::spawn_blocking(look).await.ok().flatten();
        Ok(found.map(|it| (answer, it)))
    }
}

/// What `NOBODYS` has, as Linux and what stands in for it write it.
fn kernel_in(record: &TransactionRecord) -> Option<String> {
    static KERNEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"Linux version \d+\.\d+[\w.+-]* \([^\n<]{1,40}").expect("valid")
    });
    let body = record.response.as_ref()?.text_or_bytes();
    Some(KERNEL.find(&body)?.as_str().to_string())
}

/// Where an answer sends a browser by itself.
pub(super) struct Leads {
    pub to: Url,
    /// None where the page says it.
    header: Option<&'static str>,
    text: String,
}

impl Leads {
    fn site(&self) -> Option<&str> {
        // `shop://open` is an app, whatever host stands in it.
        let is_web = self.to.scheme().starts_with("http");
        self.to.host_str().filter(|_| is_web)
    }
}

/// The host that an answer sends a browser to by itself.
pub(crate) fn site_led_to(record: &TransactionRecord) -> Option<String> {
    leads_to(record)?.site().map(str::to_string)
}

/// Whether that is one that `redirect` made up. A host of the OAST server is none:
/// the check looks for its calls alone.
pub(crate) fn leads_to_made_up_site(record: &TransactionRecord) -> bool {
    let site = site_led_to(record).unwrap_or_default();
    let name = site.strip_suffix(".example.com").unwrap_or_default();
    let name = name.rsplit('.').next().unwrap_or_default();
    name.len() == 16 && has_random_name(name)
}

pub(super) fn address(record: &TransactionRecord) -> Option<Url> {
    Url::parse(&format!("{}{}", place_of(record).ok()?, record.path)).ok()
}

// shortcut: a script that goes elsewhere is not read. The scanner has a rule for
// an address of the query in one.
pub(super) fn leads_to(record: &TransactionRecord) -> Option<Leads> {
    static AFTER: LazyLock<Regex> = LazyLock::new(|| {
        let text = r#"(?is)^\s*[\d.]+\s*[;,\s]\s*(?:url\s*=\s*)?(?:"([^"]*)|'([^']*)|([^"'].*))"#;
        Regex::new(text).expect("valid")
    });
    // What a browser that runs scripts does not read as a tag.
    static NO_TAG: LazyLock<Regex> = LazyLock::new(|| {
        let names = "script|style|title|textarea|noscript|template";
        let text = format!(r"(?is)<!--.*?(?:-->|$)|<(?:{names})\b.*?(?:</(?:{names})\s*>|$)");
        Regex::new(&text).expect("valid")
    });
    static META: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)<meta\b(?:"[^"]*"|'[^']*'|[^>"'])*>"#).expect("valid"));
    static IS_REFRESH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)\bhttp-equiv\s*=\s*["']?refresh\b"#).expect("valid"));
    static CONTENT: LazyLock<Regex> = LazyLock::new(|| {
        let text = r#"(?i)\bcontent\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#;
        Regex::new(text).expect("valid")
    });
    let one = |found: regex::Captures| {
        let its = (1..4).find_map(|at| found.get(at));
        its.map(|it| it.as_str().to_string())
    };
    let (from, response) = (address(record)?, record.response.as_ref()?);
    let after = |text: &str| from.join(&AFTER.captures(text).and_then(one)?).ok();
    if matches!(record.status, Some(301 | 302 | 303 | 307 | 308)) {
        let text = response.header_value("location")?.to_string();
        let (to, header) = (from.join(&text).ok()?, Some("Location"));
        return Some(Leads { to, header, text });
    }
    if let Some(text) = response.header_value("refresh") {
        let (to, header, text) = (after(text)?, Some("Refresh"), text.to_string());
        return Some(Leads { to, header, text });
    }
    let kind = response.content_type.as_deref().unwrap_or_default();
    let page = response.text().filter(|_| kind.starts_with("text/html"))?;
    let page = NO_TAG.replace_all(&page, "");
    let mut tags = META.find_iter(&page).map(|it| it.as_str());
    let tag = tags.find(|it| IS_REFRESH.is_match(it))?;
    let text = CONTENT.captures(tag).and_then(one)?;
    let (to, header) = (after(&entity_decode(&text))?, None);
    Some(Leads { to, header, text })
}

/// An address at this host as it gets past a check: plain, without what the check
/// looks for, and beside the address `own` that the server leads to.
fn elsewhere(host: &str, from: &Url, own: &Url, is_glued: bool) -> Vec<String> {
    // Without slashes only another scheme is followed by a host.
    let other = if from.scheme() == "https" {
        "http"
    } else {
        "https"
    };
    let origin = &own[..Position::BeforePath];
    let name = own.host_str().unwrap_or_default();
    let mut ways = vec![
        format!("https://{host}/"),
        format!("//{host}/"),
        format!("/\\{host}/"),
        format!("{other}:{host}/"),
        format!("{origin}@{host}/"),
        format!("{}://{name}.{host}/", own.scheme()),
        format!("https://{host}/?{origin}"),
        format!("https://{host}#{origin}"),
        // A browser takes the tab out.
        format!("/\t/{host}/"),
    ];
    ways.extend(is_glued.then(|| format!("@{host}/")));
    ways
}

#[cfg(test)]
#[path = "reaches_tests.rs"]
pub(super) mod tests;
