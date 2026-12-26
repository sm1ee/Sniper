//! Drives a browser that Sniper opened, for the agent of the Agent panel: reads
//! its page as text, and uses it step by step.
//!
//! Whether a round may run is decided before it gets here
//! (`src/agent/acts.rs`). The round holds to that: it acts only on the origins
//! it was given, and stops where the page is not the one the agent read.
//! Nothing of a page goes to a log or a file.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{BrowserKind, Control, LaunchContext, Running};
use crate::{agent::hidden::CUT, state::AppState};

mod cdp;
mod ego;
mod tree;

#[cfg(test)]
#[path = "../../tests/agents/devtools.rs"]
pub(crate) mod devtools;

/// Steps of one round.
pub const STEPS: usize = 20;
/// Characters that one step types.
const TYPED: usize = 10_000;
/// Characters of a page in one answer.
const PART: usize = 12_000;
pub const VERBS: &[&str] = &[
    "goto",
    "back",
    "reload",
    "click",
    "type",
    "select",
    "press",
    "hover",
    "scroll",
    "wait",
    "tab",
    "close",
    "hand_over",
];
pub const KEYS: &[&str] = &[
    "Enter",
    "Tab",
    "Escape",
    "Backspace",
    "Delete",
    "Space",
    "ArrowUp",
    "ArrowDown",
    "ArrowLeft",
    "ArrowRight",
    "Home",
    "End",
    "PageUp",
    "PageDown",
];

/// What the agent asks for.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wanted {
    pub session_id: Uuid,
    pub steps: Vec<Written>,
}

/// A step as the agent writes it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Written {
    #[serde(rename = "do")]
    verb: String,
    target: Option<String>,
    text: Option<String>,
    url: Option<String>,
    #[serde(default)]
    accept: bool,
}

/// A step that can be carried out. A target is the number after `@` in the
/// page's text.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Step {
    Goto {
        url: String,
    },
    Back,
    Reload,
    Click {
        target: u64,
        accept: bool,
    },
    Type {
        target: u64,
        text: String,
    },
    Select {
        target: u64,
        text: String,
    },
    Press {
        key: &'static str,
        target: Option<u64>,
        accept: bool,
    },
    Hover {
        target: u64,
    },
    Scroll {
        target: Option<u64>,
        up: bool,
    },
    Wait {
        text: Option<String>,
    },
    Tab {
        number: usize,
    },
    Close,
    HandOver,
}

impl Written {
    fn read(self) -> Result<Step, String> {
        let verb = self.verb.as_str();
        let takes: &[&str] = match verb {
            "goto" => &["url"],
            "click" => &["target", "accept"],
            "type" | "select" => &["target", "text"],
            "press" => &["text", "target", "accept"],
            "hover" => &["target"],
            "scroll" => &["target", "text"],
            "wait" | "tab" => &["text"],
            "back" | "reload" | "close" | "hand_over" => &[],
            _ => {
                return Err(format!(
                    "`do` is one of {}, not “{verb}”.",
                    VERBS.join(", ")
                ))
            }
        };
        let given = [
            ("target", self.target.is_some()),
            ("text", self.text.is_some()),
            ("url", self.url.is_some()),
            ("accept", self.accept),
        ];
        let wrong = given
            .iter()
            .find(|(name, given)| *given && !takes.contains(name));
        if let Some((name, _)) = wrong {
            return Err(match takes {
                [] => format!("{verb} does not take `{name}`. It takes nothing."),
                takes => format!(
                    "{verb} does not take `{name}`. It takes `{}`.",
                    takes.join("`, `")
                ),
            });
        }
        let target = self.target.as_deref().map(mark).transpose()?;
        let needed = || target.ok_or(format!("{verb} needs a `target`, such as @21."));
        let long = |text: &String| text.chars().count() > TYPED;
        if self.text.as_ref().is_some_and(long) {
            return Err(format!("`text` has at most {TYPED} characters."));
        }
        let accept = self.accept;
        Ok(match (verb, self.text) {
            ("goto", _) => Step::Goto {
                url: address(self.url.as_deref().unwrap_or_default())?,
            },
            ("back", _) => Step::Back,
            ("reload", _) => Step::Reload,
            ("click", _) => Step::Click {
                target: needed()?,
                accept,
            },
            ("type", Some(text)) => Step::Type {
                target: needed()?,
                text,
            },
            ("select", Some(text)) => Step::Select {
                target: needed()?,
                text,
            },
            ("press", text) => {
                let named = text.unwrap_or_default();
                let key = KEYS.iter().find(|key| **key == named);
                let key = key.ok_or(format!("`text` is one of {}.", KEYS.join(", ")))?;
                Step::Press {
                    key,
                    target,
                    accept,
                }
            }
            ("hover", _) => Step::Hover { target: needed()? },
            ("scroll", text) => match (target, text.as_deref()) {
                (Some(_), None) => Step::Scroll { target, up: false },
                (None, Some(way @ ("up" | "down"))) => Step::Scroll {
                    target,
                    up: way == "up",
                },
                _ => {
                    return Err(
                        "scroll needs either a `target`, or up or down as `text`.".to_string()
                    )
                }
            },
            ("wait", text) => Step::Wait {
                text: text.filter(|text| !text.trim().is_empty()),
            },
            ("tab", text) => {
                let number = text.and_then(|text| text.trim().parse().ok());
                Step::Tab {
                    number: number.ok_or("`text` is the number of a tab in the last answer.")?,
                }
            }
            ("close", _) => Step::Close,
            ("hand_over", _) => Step::HandOver,
            _ => return Err(format!("{verb} needs `text`.")),
        })
    }
}

fn mark(target: &str) -> Result<u64, String> {
    let digits = target.trim().strip_prefix('@').unwrap_or_default();
    let number = digits.bytes().all(|byte| byte.is_ascii_digit());
    let number = number.then(|| digits.parse().ok()).flatten();
    number.ok_or("`target` is a mark of the page's text, such as @21.".to_string())
}

fn address(url: &str) -> Result<String, String> {
    match url::Url::parse(url.trim()) {
        Ok(parsed) if origin(parsed.as_str()).is_some() => Ok(parsed.into()),
        _ => Err("`url` is a whole address that starts with http:// or https://.".to_string()),
    }
}

/// The steps of a round, or what is wrong with them.
pub fn steps(written: Vec<Written>) -> Result<Vec<Step>, String> {
    if written.is_empty() || written.len() > STEPS {
        return Err(format!("Give 1 to {STEPS} `steps`."));
    }
    let mut steps: Vec<Step> = Vec::new();
    // Whether the page that was read is left behind, and its marks with it.
    let mut left = false;
    for (at, written) in written.into_iter().enumerate() {
        let wrong = |why: String| format!("Step {}: {why}", at + 1);
        let step = written.read().map_err(wrong)?;
        match steps.last() {
            Some(Step::HandOver) => {
                return Err(wrong("nothing comes after hand_over.".to_string()))
            }
            Some(Step::Close) if !matches!(step, Step::Goto { .. } | Step::Tab { .. }) => {
                return Err(wrong("only goto or tab comes after close.".to_string()))
            }
            _ => {}
        }
        if left && step.target().is_some() {
            return Err(wrong(
                "its `target` is a mark of the page before. End the round before this step, \
                 and use the marks of the page you get."
                    .to_string(),
            ));
        }
        left |= matches!(
            step,
            Step::Goto { .. } | Step::Back | Step::Reload | Step::Tab { .. } | Step::Close
        );
        steps.push(step);
    }
    Ok(steps)
}

impl Step {
    pub fn target(&self) -> Option<u64> {
        match self {
            Step::Click { target, .. }
            | Step::Type { target, .. }
            | Step::Select { target, .. }
            | Step::Hover { target } => Some(*target),
            Step::Press { target, .. } | Step::Scroll { target, .. } => *target,
            _ => None,
        }
    }

    /// Whether it can make the page that is open send something.
    pub fn acts(&self) -> bool {
        matches!(
            self,
            Step::Back
                | Step::Reload
                | Step::Click { .. }
                | Step::Type { .. }
                | Step::Select { .. }
                | Step::Press { .. }
                | Step::Hover { .. }
        )
    }

    /// Whether it opens the address of a link that it is for.
    pub fn follows(&self, role: &str) -> bool {
        match self {
            Step::Click { .. } | Step::Press { key: "Enter", .. } => true,
            // On the link itself it scrolls.
            Step::Press { key: "Space", .. } => role != "link",
            _ => false,
        }
    }

    /// Whether it takes the mouse or the keys.
    fn uses(&self) -> bool {
        self.target().is_some() || matches!(self, Step::Press { .. } | Step::Scroll { .. })
    }

    /// Whether it answers OK to a dialog.
    fn accepts(&self) -> bool {
        matches!(
            self,
            Step::Click { accept: true, .. } | Step::Press { accept: true, .. }
        )
    }
}

/// The origin of a page of a site. None for a page of the browser's own.
pub fn origin(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    let site = matches!(url.scheme(), "http" | "https") && url.has_host();
    site.then(|| url.origin().ascii_serialization())
}

/// What can stand around a mark in ego's text.
const BRACKETS: &[char] = &['[', ']', '(', ')', ',', ':'];

/// A page as the agent was shown it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    pub url: String,
    pub title: String,
    pub text: String,
    pub tabs: Vec<Tab>,
    /// The document that the marks in `text` count for.
    pub(crate) document: String,
    /// Whether it can have a link without saying where that leads: the text of
    /// ego lite is its own.
    pub(crate) hides_links: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Tab {
    pub number: usize,
    pub title: String,
    pub url: String,
    pub current: bool,
    /// What the browser calls it.
    #[serde(skip)]
    pub(crate) id: String,
}

/// What the text of a page says of one mark.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Marked {
    pub role: String,
    pub name: String,
    pub leads_to: Option<String>,
    /// What is typed there is not for the screen.
    pub password: bool,
}

impl Tab {
    #[cfg(test)]
    pub(crate) fn made_up(number: usize, url: &str) -> Self {
        Self {
            number,
            title: String::new(),
            url: url.to_string(),
            current: number == 1,
            id: format!("T{number}"),
        }
    }
}

impl Marked {
    /// Whether it is still what a card says: what it holds can be another
    /// thing by then.
    fn is_as(&self, before: &Self) -> bool {
        let said = |it: &Self| (it.role.clone(), it.name.clone(), it.leads_to.clone());
        said(self) == said(before)
    }
}

impl Page {
    #[cfg(test)]
    pub(crate) fn made_up(url: &str, text: &str) -> Self {
        Self {
            url: url.to_string(),
            text: text.to_string(),
            document: "made-up".to_string(),
            ..Self::default()
        }
    }

    /// Stands for a page that is not the agent's to read.
    pub fn not_shown(why: &str, tabs: Vec<Tab>) -> Self {
        Self {
            text: why.to_string(),
            tabs,
            ..Self::default()
        }
    }

    pub fn tab(&self, number: usize) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.number == number)
    }

    /// The line of a mark.
    fn line(&self, target: u64) -> Option<&str> {
        let marks = [format!("@{target}"), format!("ref={target}")];
        self.text.lines().find(|line| {
            // What is in quotes the page wrote, so a mark there stands for
            // nothing. Nor does one in the address of a link.
            let plain = unquoted(line).0;
            let mut words = plain.split_whitespace();
            words.any(|word| {
                marks
                    .iter()
                    .any(|mark| *mark == word.trim_matches(BRACKETS))
            })
        })
    }

    pub fn marked(&self, target: u64) -> Option<Marked> {
        let line = self.line(target)?;
        let (plain, quoted) = unquoted(line);
        let is_word = |word: &&str| word.starts_with(char::is_alphabetic) && !word.contains('=');
        let is_address = |text: &str| text.starts_with("http://") || text.starts_with("https://");
        let written_out = plain
            .find("https://")
            .into_iter()
            .chain(plain.find("http://"))
            .min()
            .and_then(|at| plain[at..].split_whitespace().next())
            .map(|url| url.trim_end_matches([']', ')', '>', ',']).to_string());
        // `url="…"`, and not the ` = "…"` of what a field holds.
        let in_quotes = quoted
            .iter()
            .find(|(before, text)| before.ends_with('=') && is_address(text));
        let lower = line.to_lowercase();
        Some(Marked {
            role: plain
                .split_whitespace()
                .find(is_word)
                .unwrap_or_default()
                .to_string(),
            name: quoted
                .iter()
                .find(|(before, _)| !before.trim_end().ends_with('='))
                .map_or(String::new(), |(_, text)| text.clone()),
            leads_to: written_out.or(in_quotes.map(|(_, text)| text.clone())),
            password: lower.contains("password") || plain.contains(tree::CHARACTERS),
        })
    }

    /// One part of the text, whole lines of it, and where the next one begins.
    /// It begins where a line does or a part of a long one ends: the agent could
    /// have any other place be in the middle of a hidden value.
    pub fn part(&self, from: usize) -> (String, usize) {
        let before = self.text.chars().take(from).enumerate();
        let line = before.filter(|(_, letter)| *letter == '\n').last();
        let line = line.map_or(0, |(at, _)| at + 1);
        let from = match from < self.text.chars().count() {
            true => from - (from - line) % PART,
            false => from,
        };
        let text: Vec<char> = self.text.chars().skip(from).take(PART + 1).collect();
        let more = text.len() > PART;
        let whole = text.iter().take(PART).rposition(|letter| *letter == '\n');
        let end = match whole {
            Some(end) if more => end + 1,
            _ => text.len().min(PART),
        };
        let mut part: String = text[..end].iter().collect();
        // What is hidden of a value that is cut is told by this mark.
        if more && whole.is_none() {
            part.push(CUT);
        }
        if from > 0 && !part.is_empty() && self.text.chars().nth(from - 1) != Some('\n') {
            part.insert(0, CUT);
        }
        (part, from + end)
    }
}

/// A line without what is in quotes, and that, each beside what is before it.
fn unquoted(line: &str) -> (String, Vec<(String, String)>) {
    let (mut plain, mut quoted) = (String::new(), Vec::new());
    let mut rest = line;
    while let Some(start) = rest.find('"') {
        plain += &rest[..start];
        let inside = &rest[start + 1..];
        let mut escaped = false;
        let end = inside.find(|letter| {
            let ends = letter == '"' && !escaped;
            escaped = letter == '\\' && !escaped;
            ends
        });
        let end = end.unwrap_or(inside.len());
        let text = serde_json::from_str(&format!("\"{}\"", &inside[..end]));
        let text = text.unwrap_or_else(|_| inside[..end].to_string());
        quoted.push((plain.clone(), text));
        plain.push(' ');
        rest = inside.get(end + 1..).unwrap_or_default();
    }
    (plain + rest, quoted)
}

/// The browser of one session as its agent uses it.
#[derive(Default)]
pub struct Drive {
    pub browser: Option<BrowserKind>,
    pub page: Option<Page>,
    /// What the person had written when they got the browser. The agent has it
    /// again once they have written more.
    pub with_person: Option<(Uuid, usize)>,
    /// The task space in ego lite that holds the tabs of this session. It
    /// keeps its name when the session gets another.
    pub(crate) space: String,
    /// The tab in use.
    tab: Option<String>,
    /// The one before it, where a page opened the tab in use.
    before: Option<String>,
    /// The tabs the agent opened. The others are the person's: it reads them,
    /// but closes none and leads none elsewhere. ego knows its own itself.
    own: HashSet<String>,
}

/// The browsers of the sessions. Each is locked for as long as a round runs
/// in it.
#[derive(Default)]
pub struct Drives(Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<Drive>>>>);

impl Drives {
    pub fn of(&self, state: &AppState, session: Uuid) -> Arc<tokio::sync::Mutex<Drive>> {
        let name = state.sessions.summary(session).map(|session| session.name);
        let new = || {
            // Sessions can have the same name, and one ego holds the spaces of all.
            let id = &session.simple().to_string()[..4];
            let space = format!("{} · Sniper {id}", name.unwrap_or_default());
            Arc::new(tokio::sync::Mutex::new(Drive {
                space,
                ..Drive::default()
            }))
        };
        let mut drives = self.0.lock().unwrap();
        drives.entry(session).or_insert_with(new).clone()
    }

    pub fn forget(&self, session: Uuid) {
        self.0.lock().unwrap().remove(&session);
    }
}

/// The browser for a session's agent, whether it is open or not.
#[derive(Debug)]
pub struct Found {
    pub kind: BrowserKind,
    /// The one that opens by default, where that cannot be used from here.
    pub instead_of: Option<BrowserKind>,
    /// None while it is not open.
    pub control: Option<Control>,
}

/// Finds it, and opens nothing. The error is for the agent.
pub async fn find(
    state: &AppState,
    session: Uuid,
    used: Option<BrowserKind>,
) -> Result<Found, String> {
    let main = state.get_active_proxy_addr().await;
    let proxy = state.proxy_addr_for_session(session).await;
    let mut ctx = LaunchContext::new(
        &state.config.data_dir,
        main,
        state.certificates.root_der_bytes(),
    );
    // Another session has a browser of its own, which sends to its own port.
    // While that port is closed, opening the browser opens it.
    let own = session != state.sessions.active_session_id();
    let closed = own && state.session_port_context(session).is_none();
    if own {
        ctx.proxy_addr = proxy;
        ctx = ctx.for_session(session, main);
    }
    ctx.preferred = crate::api::preferred_browser(state).await;
    let missing = || match super::find_executable(BrowserKind::Ego) {
        Some(_) => ego::NOT_SET_UP,
        None => NOT_INSTALLED,
    };
    let (kind, instead_of) = super::drivable(&ctx, used).ok_or_else(missing)?;
    let running = match closed {
        true => Running::No,
        false => super::running(&ctx, kind).await,
    };
    let control = match running {
        Running::No => None,
        Running::Here(control) => Some(control),
        Running::OutOfReach => {
            return Err(format!(
                "{} is open in a way that Sniper cannot control. Ask the person to quit it (on \
                 macOS closing the window is not enough), then try again.",
                kind.title()
            ))
        }
    };
    Ok(Found {
        kind,
        instead_of,
        control,
    })
}

/// What a round is to do. Without steps it only reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct Round<'a> {
    pub steps: &'a [Step],
    /// The only origins it acts on.
    pub origins: &'a [String],
    /// Reads this tab of the last answer.
    pub tab: Option<usize>,
    /// Whether Sniper opened the browser just now.
    pub opened: bool,
    /// Whether the person had the browser and has written since.
    pub take: bool,
    /// The ports that Sniper listens on. What a page there says is not for the
    /// agent.
    pub closed: &'a [u16],
}

impl Round<'_> {
    /// The sites that were looked at before the round: those it acts on, and the
    /// one of the page read last.
    fn known(&self, page: Option<&Page>) -> Vec<String> {
        let read = page.and_then(|page| origin(&page.url));
        self.origins.iter().cloned().chain(read).collect()
    }
}

/// Whether the agent may know what a page says. A name can lead to Sniper as
/// well as an address, so its ports count under each.
fn may_read(url: &str, known: &[String], closed: &[u16]) -> bool {
    let port = url::Url::parse(url)
        .ok()
        .and_then(|url| url.port_or_known_default());
    origin(url).is_some_and(|origin| {
        known.contains(&origin) || port.is_some_and(|port| !closed.contains(&port))
    })
}

/// What came of a round. The page it ended on is in the `Drive`.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub done: usize,
    /// Why the next step was not done.
    pub failed: Option<String>,
    pub notes: Vec<String>,
    /// The person has the browser now.
    pub with_person: bool,
}

/// Carries out a round. The error is for the agent, and names no way to reach
/// the browser.
pub async fn go(control: &Control, drive: &mut Drive, round: Round<'_>) -> Result<Outcome, String> {
    match control {
        Control::Cdp { endpoint } => cdp::go(endpoint, drive, round).await,
        Control::EgoCli { server_name, .. } => ego::go(server_name, drive, round).await,
        _ => Err("This browser cannot be used from here.".to_string()),
    }
}

fn went_on(url: &str) -> String {
    match origin(url) {
        Some(origin) => format!("The page went on to {origin}. Look at it, then go on."),
        None => "The page of the site is gone. Look at what is there, then go on.".to_string(),
    }
}

/// Why Enter is not pressed on a link that the card says nothing of.
fn leads_away(url: &str) -> String {
    let site = origin(url).unwrap_or_default();
    format!("This would open {site}. Use the mark of the link itself, or goto.")
}

pub const WITH_PERSON: &str =
    "The person has the browser. End your turn and wait for them to write.";
const NOT_INSTALLED: &str =
    "The agent can use ego lite, Chrome, Edge, Brave and Chromium, and none of them is installed. \
     Ask the person to install one.";
const NO_TAB: &str = "No tab is open. Open a page with goto.";
const CHANGED: &str = "The page has changed since you read it.";
const IN_A_FRAME: &str =
    "This would reach a frame of another site, which cannot be used from here. The person can do it.";
const SLOW: &str =
    "The page did not answer in time. Its next page can be slow or held by Intercept: read it \
     again later. Or a dialog is open in it: ask the person to answer it, or close the tab if it \
     is yours.";
const NOT_READ: &str = "This page is not read, so no text in it is waited for.";
const NOT_KEPT: &str =
    "A new tab did not stay open: it was for a download, closed itself, or the browser blocked it.";
const NOT_THEIRS: &str = "This tab is the person's, so it stays open.";
/// The browser asks a person before it does that, and not a program.
const FROM_A_FORM: &str = "This page came from a form, and a reload can send it again. Open its \
                           address with goto.";
const A_FILE: &str = "The page asks for a file, which only the person can choose.";

/// What is told of a dialog that a step brought up.
fn dialog_note(kind: &str, said: &str, ok: bool) -> String {
    match (kind, ok) {
        ("alert", _) => format!("The page said “{said}”."),
        ("beforeunload", _) => "The page asked before it was left.".to_string(),
        (_, true) => format!("The page asked “{said}”: OK."),
        (_, false) => format!("The page asked “{said}”: Cancel. `accept` answers OK."),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    fn read(written: Value) -> Result<Vec<Step>, String> {
        steps(serde_json::from_value(written).map_err(|error| error.to_string())?)
    }

    #[test]
    fn a_step_says_what_it_does_and_no_more() {
        assert_eq!(
            read(json!([
                { "do": "type", "target": "@7", "text": "" },
                { "do": "press", "text": "Enter", "target": "@7", "accept": true },
                { "do": "scroll", "text": "up" },
                { "do": "wait" },
                { "do": "goto", "url": "https://shop.example.com" },
                { "do": "press", "text": "Tab" },
                { "do": "close" },
                { "do": "tab", "text": "2" },
                { "do": "hand_over" },
            ]))
            .unwrap(),
            [
                Step::Type {
                    target: 7,
                    text: String::new()
                },
                Step::Press {
                    key: "Enter",
                    target: Some(7),
                    accept: true
                },
                Step::Scroll {
                    target: None,
                    up: true
                },
                Step::Wait { text: None },
                Step::Goto {
                    url: "https://shop.example.com/".to_string()
                },
                Step::Press {
                    key: "Tab",
                    target: None,
                    accept: false
                },
                Step::Close,
                Step::Tab { number: 2 },
                Step::HandOver,
            ]
        );
    }

    #[test]
    fn a_wrong_step_is_named_with_what_is_allowed() {
        let long = "a".repeat(TYPED + 1);
        for (written, why) in [
            (json!([]), "Give 1 to 20"),
            (json!(vec![json!({ "do": "wait" }); 21]), "Give 1 to 20"),
            (
                json!([{ "do": "wait" }, { "do": "run" }]),
                "Step 2: `do` is one of goto, back",
            ),
            (json!([{ "do": "click", "selector": "a" }]), "unknown field"),
            (
                json!([{ "do": "click", "target": "@1", "text": "a" }]),
                "It takes `target`, `accept`",
            ),
            (
                json!([{ "do": "type", "target": "@1", "text": "a", "accept": true }]),
                "does not take `accept`",
            ),
            (
                json!([{ "do": "back", "url": "https://example.com" }]),
                "It takes nothing",
            ),
            (json!([{ "do": "click" }]), "needs a `target`"),
            (json!([{ "do": "click", "target": "21" }]), "such as @21"),
            (json!([{ "do": "click", "target": "@2 1" }]), "such as @21"),
            (json!([{ "do": "click", "target": "@+21" }]), "such as @21"),
            (json!([{ "do": "click", "target": "#pay" }]), "such as @21"),
            (json!([{ "do": "type", "target": "@1" }]), "needs `text`"),
            (
                json!([{ "do": "type", "target": "@1", "text": long }]),
                "at most 10000",
            ),
            (
                json!([{ "do": "press", "text": "Meta+Q" }]),
                "one of Enter, Tab",
            ),
            (json!([{ "do": "scroll" }]), "up or down"),
            (json!([{ "do": "scroll", "text": "left" }]), "up or down"),
            (json!([{ "do": "tab", "text": "next" }]), "number of a tab"),
            (json!([{ "do": "goto" }]), "http:// or https://"),
            (
                json!([{ "do": "goto", "url": "file:///etc/hosts" }]),
                "http:// or https://",
            ),
            (
                json!([{ "do": "goto", "url": "javascript:alert(1)" }]),
                "http:// or https://",
            ),
            (
                json!([{ "do": "goto", "url": "/orders" }]),
                "http:// or https://",
            ),
            (
                json!([{ "do": "hand_over" }, { "do": "wait" }]),
                "Step 2: nothing comes after",
            ),
            (
                json!([{ "do": "close" }, { "do": "reload" }]),
                "Step 2: only goto or tab",
            ),
            (
                json!([{ "do": "reload" }, { "do": "click", "target": "@1" }]),
                "Step 2: its `target` is a mark of the page before",
            ),
        ] {
            let error = read(written.clone()).unwrap_err();
            assert!(error.contains(why), "{written}: {error}");
        }
    }

    #[test]
    fn a_mark_is_looked_up_in_the_text_of_either_browser() {
        // As `tree` writes it.
        let page = Page::made_up(
            "https://shop.example.com/",
            r#"heading "Orders \"new\""
  link "Pay https://good.example.com @22" @21 https://pay.example.com/a?b=1
  text "button @22 https://bad.example.com"
  button @22
  textbox @23 = "https://value.example.com" required
  textbox "Code" @24 = (0 characters)
  textbox "New password" @25 = """#,
        );
        let marked = |target| page.marked(target).unwrap();
        assert_eq!(
            marked(21),
            Marked {
                role: "link".to_string(),
                name: "Pay https://good.example.com @22".to_string(),
                leads_to: Some("https://pay.example.com/a?b=1".to_string()),
                password: false,
            }
        );
        // What the page wrote names nothing.
        assert_eq!(
            marked(22),
            Marked {
                role: "button".to_string(),
                ..Marked::default()
            }
        );
        assert_eq!((marked(23).name, marked(23).leads_to), Default::default());
        assert!(marked(24).password && marked(25).password);
        assert!(!marked(23).password);
        assert_eq!(page.marked(2), None);

        // Nor does an address, which anybody can choose who may post a link.
        let page = Page::made_up(
            "https://shop.example.com/",
            r#"link "See the offer" @31 https://evil.example.com/@55/@56?ref=40
  text "or" @55x
  button "Delete account" @55
  textbox "Password" @56 = (0 characters)
  button "Pay now" [disabled, ref=40]"#,
        );
        let marked = |target| page.marked(target).unwrap();
        assert_eq!(&*marked(55).name, "Delete account");
        assert_eq!((&*marked(56).name, marked(56).password), ("Password", true));
        assert_eq!((&*marked(40).name, marked(40).leads_to), ("Pay now", None));

        // ego's own form is not documented, so several are read.
        let page = Page::made_up(
            "https://shop.example.com/",
            "- link \"Orders\" [ref=5] [url=https://shop.example.com/orders]\n\
             \x20 @6 button \"Sign in\"\n\
             link \"Help\" ref=7 href=\"https://help.example.com/\"\n\
             - textbox \"Name\" [ref=8]: Kim",
        );
        let marked = |target| page.marked(target).unwrap();
        assert_eq!((&*marked(5).role, &*marked(5).name), ("link", "Orders"));
        assert_eq!(
            marked(5).leads_to.as_deref(),
            Some("https://shop.example.com/orders")
        );
        assert_eq!((&*marked(6).role, &*marked(6).name), ("button", "Sign in"));
        assert_eq!(
            marked(7).leads_to.as_deref(),
            Some("https://help.example.com/")
        );
        assert_eq!((&*marked(8).role, &*marked(8).name), ("textbox", "Name"));
    }

    #[test]
    fn a_long_page_comes_in_whole_lines() {
        let line = |n: usize| format!("text \"line {n:05}\"\n");
        let page = Page {
            text: (0..2_000).map(line).collect(),
            ..Page::default()
        };
        let (mut whole, mut from) = (String::new(), 0);
        while from < page.text.chars().count() {
            let (part, next) = page.part(from);
            assert!(part.ends_with('\n') && part.chars().count() <= PART);
            whole += &part;
            from = next;
        }
        assert_eq!(whole, page.text);
        // One line of that length is cut, and says so.
        let page = Page {
            text: "가".repeat(PART + 5),
            ..Page::default()
        };
        let (part, next) = page.part(0);
        assert!(part.ends_with(CUT) && next == PART);
        assert_eq!(
            page.part(next),
            (format!("{CUT}{}", "가".repeat(5)), PART + 5)
        );
        assert_eq!(page.part(99_999), (String::new(), 99_999));
        // Nor does it begin in the middle of a value because the agent says so.
        let page = Page::made_up(
            "",
            &format!("one\nsid=0123456789\n{}", "a".repeat(PART + 9)),
        );
        for (from, begins, next) in [(0, "one\n", 19), (12, "sid=", 19), (30, "aaa", 19 + PART)] {
            let (part, at) = page.part(from);
            assert!(part.starts_with(begins) && at == next, "{from}: {at}");
        }
        let last = page.part(19 + PART + 5);
        assert_eq!(last, (format!("{CUT}{}", "a".repeat(9)), 19 + PART + 9));
    }
}
