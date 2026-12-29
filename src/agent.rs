//! The agent that works beside a session: what was said, what it may send,
//! and the requests that wait for the person.
//!
//! The agent is a program of its own, and reaches Sniper only through
//! `sniper-cli mcp`. What it may send is decided here and not in that
//! program's permission settings, so the limits are the same for every agent.
//! `kept` writes what was said into the session's folder, and nothing else.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Mutex, MutexGuard},
    time::Instant,
};

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};
use uuid::Uuid;

use crate::{
    model::{url_as_written, EditableRequest, RequestTargetOverride},
    scope::{is_host_in_scope, normalize_host_for_matching},
    workspace::ReplayTabState,
};

pub mod acts;
pub mod files;
pub mod hidden;
mod kept;
pub mod pictures;
mod progress;
mod run;
pub mod shown;

use acts::{Act, Destination};
pub use files::File;
pub use run::{Installed, Message, Model, Place, Read, Turn, KEPT};
use shown::Written;

/// The programs the panel can talk to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Claude,
    Codex,
    Omp,
    Opencode,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Claude, Kind::Codex, Kind::Omp, Kind::Opencode];

    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }

    pub fn id(self) -> &'static str {
        match self {
            Kind::Claude => "claude",
            Kind::Codex => "codex",
            Kind::Omp => "omp",
            Kind::Opencode => "opencode",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Claude => "Claude Code",
            Kind::Codex => "Codex",
            Kind::Omp => "OMP",
            Kind::Opencode => "OpenCode",
        }
    }

    /// The name on what it makes in Sniper, as `sniper-cli` gives it.
    fn actor(self) -> &'static str {
        match self {
            Kind::Claude => "Claude",
            kind => kind.name(),
        }
    }

    /// Whether helpers of it can be held to Sniper's tools, and to the turn
    /// that started them.
    fn has_helpers(self) -> bool {
        self == Kind::Claude
    }
}

/// Which program answers, with which model, how much effort, whether fast and
/// whether it may start helpers.
/// What is left out is as the person set it in that program.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub agent: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helpers: Option<bool>,
}

/// The request a message is about, by its number in History or in Replay's
/// tab strip.
#[derive(Clone, Debug, Deserialize)]
pub struct About {
    /// What the panel calls it.
    pub label: String,
    pub request: Option<u64>,
    pub tab: Option<usize>,
}

impl About {
    fn what(&self) -> String {
        match (self.request, self.tab) {
            (Some(number), _) => format!("Request {number} in HTTP"),
            (_, Some(number)) => format!("Replay tab {number}"),
            _ => self.label.clone(),
        }
    }
}

/// What the agent may send. What it reads has no limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Nothing.
    Look,
    /// What the person lets through, one request at a time.
    #[default]
    Ask,
    /// Whatever goes to a host in Scope.
    Scope,
    /// Everything but what is out of Scope and what is risky.
    Any,
    /// Everything but what is out of Scope. It never asks.
    Never,
}

/// Work that goes on by itself once it is started, by its id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    Attack(Uuid),
    Scan(Uuid),
    Access(Uuid),
    Recon(Uuid),
}

/// The header each call of an agent's run carries, with the run's token.
pub const RUN_HEADER: &str = "x-sniper-agent";
/// Names one operation of a run, on every call it makes.
pub const CALL_HEADER: &str = "x-sniper-agent-call";

pub fn is_from_agent(headers: &axum::http::HeaderMap) -> bool {
    headers.contains_key(RUN_HEADER)
}

/// Whether Scope keeps the agent from the host of `url`.
pub fn is_out_of_scope(url: &str, scope: &(Vec<String>, Vec<String>)) -> bool {
    Destination::url(url).map_or(true, |to| to.outgoing().reach(scope) == Reach::Outside)
}

/// Where a request goes, as Scope has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    Inside,
    Outside,
    /// No Scope is set. Every host counts as in it then, which vouches for none.
    Unset,
}

#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Send,
    Ask,
    /// Why not, for the agent to read.
    Refuse(String),
}

/// A request the agent wants to send, by what the limits look at.
#[derive(Clone, Debug)]
pub struct Outgoing {
    method: String,
    url: String,
    /// Each host it names or connects to. A server behind a shared front is
    /// reached by the name in the request, so both have to be in Scope.
    hosts: Vec<String>,
    /// Whether its body can hold a second request. The person looks at each.
    pub holds_another: bool,
}

impl Changes {
    /// Of a session where nothing was said.
    pub fn none() -> Self {
        Self {
            conversation: Uuid::nil(),
            mode: Mode::default(),
            choice: None,
            working: false,
            working_ms: None,
            previous: false,
            unread: Vec::new(),
            items: Vec::new(),
        }
    }
}

impl Outgoing {
    pub fn new(request: &EditableRequest, target: Option<&RequestTargetOverride>) -> Self {
        let mut hosts = vec![normalize_host_for_matching(&request.host)];
        for host in request
            .named_hosts()
            .chain(target.map(|target| target.host.as_str()))
        {
            let host = normalize_host_for_matching(host);
            if !host.is_empty() && !hosts.contains(&host) {
                hosts.push(host);
            }
        }
        Self {
            method: request.method.clone(),
            url: url_as_written(&acts::origin(request, target), &request.path),
            hosts,
            holds_another: false,
        }
    }

    fn out_of_scope(&self, (include, exclude): &(Vec<String>, Vec<String>)) -> String {
        let out = self
            .hosts
            .iter()
            .filter(|host| !is_host_in_scope(host, include, exclude));
        let out: Vec<_> = out.map(String::as_str).collect();
        format!(
            "Out of scope, so nothing is sent: {}. When the person asked for this host, ask them \
             to let you add it to Scope.",
            out.join(", ")
        )
    }

    fn reach(&self, scope: &(Vec<String>, Vec<String>)) -> Reach {
        let (include, exclude) = scope;
        if !self
            .hosts
            .iter()
            .all(|host| is_host_in_scope(host, include, exclude))
        {
            Reach::Outside
        } else if include.is_empty() {
            Reach::Unset
        } else {
            Reach::Inside
        }
    }
}

/// A line of the panel.
#[derive(Clone, Debug, Serialize)]
pub struct Item {
    pub id: u64,
    #[serde(skip)]
    revision: u64,
    #[serde(flatten)]
    pub what: What,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum What {
    /// What the person wrote, and the request they pointed at.
    You {
        text: String,
        /// The agent outside Sniper that wrote it in their place.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        /// Names such a message, for its sender to ask what came of it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<Uuid>,
        #[serde(skip_serializing_if = "Option::is_none")]
        about: Option<String>,
        /// The names of the pictures that went with it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pictures: Vec<Uuid>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<File>,
    },
    /// What the agent answered.
    Agent {
        text: String,
        /// The seconds the turn took, on the answer that ended it.
        #[serde(skip_serializing_if = "Option::is_none")]
        took: Option<u64>,
    },
    // The line of a file had this name before it was in a release.
    #[serde(alias = "file")]
    Step(Step),
    /// A request that waits for the person, or did.
    Ask {
        tab_id: String,
        method: String,
        url: String,
        /// Every host that "don't ask again" is about.
        host: String,
        /// The name of the saved sign-in it carries.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sign_in: Option<String>,
        /// Whether its body can hold a second request, which the card says.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        holds_another: bool,
        state: AskState,
    },
    /// A change that waits for the person, or did. Its requests are many, or
    /// it has none.
    Allow {
        title: String,
        detail: String,
        button: String,
        /// What "don't ask again" is about.
        #[serde(skip_serializing_if = "Option::is_none")]
        again: Option<String>,
        state: AskState,
    },
    /// Why a run ended, in the agent's words.
    Error { text: String },
}

/// What the agent did, and where a click on it leads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Step {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<String>,
    /// The sequence or the attack to open on that screen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<Uuid>,
    /// The person asked to see it, so the window goes there by itself.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub show: bool,
    /// For the person to read, and no part of the work: the panel leaves it in
    /// view when it folds a turn.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stays: bool,
    /// A file that the agent made. It has no kind of its own: an older version
    /// reads no conversation with one that it does not know.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<File>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskState {
    Waiting,
    Sent,
    Skipped,
    /// The run ended first.
    Ended,
}

/// What a window that shows a session has to draw again.
#[derive(Clone, Debug, Serialize)]
pub struct Changes {
    /// Another id is another conversation: what the window shows is over.
    pub conversation: Uuid,
    pub mode: Mode,
    /// Nothing until one is made here: the last one made anywhere counts then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choice: Option<Choice>,
    pub working: bool,
    /// For how long it has worked on what it came to last. Not the time it
    /// began at: the clock of the window can be another machine's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_ms: Option<u64>,
    /// Whether there is another one to go back to.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub previous: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<Unread>,
    pub items: Vec<Item>,
}

/// What the person wrote while the agent worked, for as long as the agent has
/// not come to it.
#[derive(Clone, Debug, Serialize)]
pub struct Unread {
    #[serde(skip)]
    id: Uuid,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<Uuid>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<File>,
}

impl Unread {
    fn said(self) -> What {
        What::You {
            message: self.from.is_some().then_some(self.id),
            text: self.text,
            from: self.from,
            about: self.about,
            pictures: self.pictures,
            files: self.files,
        }
    }
}

/// The person's answer to a request that waits.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Send,
    /// Send it, and further GET and HEAD requests to its host without asking.
    SendAndStopAsking,
    Skip,
}

struct Waiting {
    item: u64,
    /// What "don't ask again" adds to `no_ask`.
    about: Vec<String>,
    /// The permission to send, or nothing when the person skips.
    answer: oneshot::Sender<Option<Uuid>>,
}

/// What a card showed that the person let through.
#[derive(Debug)]
pub struct Shown {
    /// The Replay tab. A change has none.
    tab: Option<String>,
    /// The request in it then. None when the tab was closed.
    request: Option<Written>,
    /// Whether it said that the body can hold a second request.
    holds_another: bool,
}

impl Shown {
    /// The yes is to the request on the card, whoever makes the call that sends
    /// one. The error is for the agent.
    pub fn lets_out(
        &self,
        request: &EditableRequest,
        target: Option<&RequestTargetOverride>,
        http_version: Option<&str>,
        unspaced: &[usize],
    ) -> Result<(), String> {
        let its = self.request.as_ref();
        its.filter(|its| its.is(request, target, http_version, unspaced))
            .map(|_| ())
            .ok_or_else(|| NOT_SHOWN.to_string())
    }
}

enum Asked {
    Settled(Uuid),
    Waits(u64, oneshot::Receiver<Option<Uuid>>),
}

struct Run {
    kind: Kind,
    helpers: bool,
    /// Whether it was given any.
    pictures: bool,
    /// Whether the model it works with takes none.
    blind: bool,
    /// Names the run on every call it makes. Dropped with it, so what is left
    /// of a stopped run can do nothing.
    token: String,
    /// What the person writes. The process ends when this closes.
    messages: mpsc::UnboundedSender<Turn>,
    /// Why an operation was refused, by its name, until it asks.
    refused: HashMap<String, String>,
}

/// What was said in a conversation, without what runs in it.
#[derive(Clone, Serialize, Deserialize)]
struct Said {
    conversation: Uuid,
    items: Vec<What>,
}

struct Conversation {
    id: Uuid,
    mode: Mode,
    choice: Option<Choice>,
    working: bool,
    /// When the person wrote what it works on.
    asked_at: Instant,
    unread: Vec<Unread>,
    items: Vec<Item>,
    /// The one that was here before it.
    previous: Option<Said>,
    /// The last change of anything but the items.
    revision: u64,
    /// The last change that is in the session's folder.
    saved: u64,
    run: Option<Run>,
    /// What it started that may still go on.
    jobs: Vec<Job>,
    /// The cards that wait: helpers work side by side.
    waiting: Vec<Waiting>,
    /// The permissions to send one request each, with what the person saw where
    /// they gave it and not the mode.
    grants: HashMap<Uuid, Option<Shown>>,
    /// What the person said not to ask about again: hosts, which are in small
    /// letters, and kinds of changes, which are not.
    no_ask: HashSet<String>,
}

impl Conversation {
    fn new(mode: Mode, revision: u64) -> Self {
        Self {
            id: Uuid::new_v4(),
            mode,
            choice: None,
            working: false,
            asked_at: Instant::now(),
            unread: Vec::new(),
            items: Vec::new(),
            previous: None,
            revision,
            saved: 0,
            run: None,
            jobs: Vec::new(),
            waiting: Vec::new(),
            grants: HashMap::new(),
            no_ask: HashSet::new(),
        }
    }

    fn said(&self) -> Said {
        let mut items: Vec<_> = self.items.iter().map(|item| item.what.clone()).collect();
        // Read again only when Sniper ended in the turn: it is written once more
        // when the turn is over.
        if self.working {
            items.extend(self.unread.iter().cloned().map(Unread::said));
            let text = CUT_OFF.to_string();
            items.push(What::Error { text });
        }
        Said {
            conversation: self.id,
            items,
        }
    }

    /// Goes to another conversation and keeps this one as the one before it,
    /// unless nothing was said. The mode and the choice stay.
    fn turn_to(&mut self, mut next: Self, revision: u64) {
        self.leave(revision);
        next.mode = self.mode;
        next.choice = self.choice.take();
        next.previous = match self.items.is_empty() {
            true => self.previous.take(),
            false => Some(self.said()),
        };
        *self = next;
    }

    fn push(&mut self, what: What, revision: u64) -> u64 {
        let id = self.items.len() as u64 + 1;
        self.items.push(Item { id, revision, what });
        id
    }

    fn item(&mut self, id: u64, revision: u64) -> Option<&mut What> {
        let item = self
            .items
            .get_mut(usize::try_from(id).ok()?.checked_sub(1)?)?;
        item.revision = revision;
        Some(&mut item.what)
    }

    fn settle(&mut self, item: u64, state: AskState, revision: u64) {
        if let Some(What::Ask { state: current, .. } | What::Allow { state: current, .. }) =
            self.item(item, revision)
        {
            *current = state;
        }
    }

    /// Puts what the agent has come to among what was said.
    fn read(&mut self, is: impl Fn(Uuid) -> bool, revision: u64) {
        let all = std::mem::take(&mut self.unread);
        let (read, unread): (Vec<_>, _) = all.into_iter().partition(|it| is(it.id));
        self.unread = unread;
        for it in read {
            self.push(it.said(), revision);
            self.asked_at = Instant::now();
            self.revision = revision;
        }
    }

    fn skip_cards(&mut self, revision: u64) {
        for waiting in std::mem::take(&mut self.waiting) {
            self.settle(waiting.item, AskState::Skipped, revision);
            let _ = waiting.answer.send(None);
        }
    }

    fn decide(&self, request: &Outgoing, scope: &(Vec<String>, Vec<String>)) -> Decision {
        match (self.mode, request.reach(scope)) {
            (Mode::Look, _) => Decision::Refuse(
                "This session is set to Look only, so nothing is sent. The Replay tab stays open \
                 for the person."
                    .to_string(),
            ),
            (_, Reach::Outside) => Decision::Refuse(request.out_of_scope(scope)),
            (Mode::Never, _) if request.holds_another => {
                Decision::Refuse(acts::HOLDS_ANOTHER.to_string())
            }
            _ if request.holds_another => Decision::Ask,
            (Mode::Scope, Reach::Inside) | (Mode::Any | Mode::Never, _) => Decision::Send,
            _ if matches!(request.method.as_str(), "GET" | "HEAD")
                && request.hosts.iter().all(|host| self.no_ask.contains(host)) =>
            {
                Decision::Send
            }
            _ => Decision::Ask,
        }
    }

    fn decide_act(&self, act: &Act, scope: &(Vec<String>, Vec<String>)) -> Decision {
        if !act.needs_asking() {
            return Decision::Send;
        }
        if self.mode == Mode::Look {
            return Decision::Refuse(
                "This session is set to Look only, so nothing is sent and nothing that is there \
                 is changed. The person can choose more above the conversation."
                    .to_string(),
            );
        }
        let going: Vec<_> = act.sends.iter().map(Destination::outgoing).collect();
        let reaches = |reach| going.iter().position(|to| to.reach(scope) == reach);
        if let Some(at) = reaches(Reach::Outside) {
            return Decision::Refuse(going[at].out_of_scope(scope));
        }
        if let (Mode::Never, Some(why)) = (self.mode, act.needs_person) {
            return Decision::Refuse(why.to_string());
        }
        let inside = !going.is_empty() && reaches(Reach::Unset).is_none();
        if self.mode == Mode::Scope && inside && !act.always_asks
            || self.mode == Mode::Any && !act.risky
            || self.mode == Mode::Never
        {
            return Decision::Send;
        }
        match act.again {
            Some(about) if self.no_ask.contains(about) => Decision::Send,
            _ => Decision::Ask,
        }
    }

    /// Starts a run, and ends the one before it. The receiver gets what the
    /// person writes, and closes when the run is to end.
    fn begin(
        &mut self,
        kind: Kind,
        helpers: bool,
        revision: u64,
    ) -> (String, mpsc::UnboundedReceiver<Turn>) {
        self.stop(revision);
        let token = Uuid::new_v4().simple().to_string();
        let (messages, receiver) = mpsc::unbounded_channel();
        self.run = Some(Run {
            kind,
            helpers,
            pictures: false,
            blind: false,
            token: token.clone(),
            messages,
            refused: HashMap::new(),
        });
        (token, receiver)
    }

    /// Ends the run: its process, its token and the requests that wait. What
    /// it did not come to is what the next one is told.
    fn stop(&mut self, revision: u64) {
        self.read(|_| true, revision);
        self.run = None;
        self.grants.clear();
        self.working = false;
        self.revision = revision;
        for waiting in std::mem::take(&mut self.waiting) {
            self.settle(waiting.item, AskState::Ended, revision);
        }
    }

    /// The same because the person wants it, which is said where it worked.
    fn leave(&mut self, revision: u64) {
        self.read(|_| true, revision);
        if self.working {
            let stopped = Step {
                text: STOPPED.to_string(),
                stays: true,
                ..Step::default()
            };
            self.push(What::Step(stopped), revision);
        }
        self.stop(revision);
    }

    fn take_waiting(&mut self, item: u64) -> Option<Waiting> {
        let at = self.waiting.iter().position(|card| card.item == item)?;
        Some(self.waiting.remove(at))
    }
}

/// The step that says that a turn was stopped.
const STOPPED: &str = "Stopped";
/// What a turn ends with that was running when Sniper was quit or killed. A quit
/// can fail, and then Sniper goes on without the turn.
const CUT_OFF: &str = "The agent was stopped before it was done, because Sniper was ending.";
const RUN_ENDED: &str = "This agent run has ended.";
const ASK_AGAIN: &str = "The person has to allow this request now. Ask again.";
const NOT_SHOWN: &str = "This is not the request that the card showed, so nothing is sent: ask \
                         again, and send what the Replay tab has then.";

/// One agent for each session.
pub struct Agents {
    sessions: Mutex<HashMap<Uuid, Conversation>>,
    /// Counts the changes of every conversation, and wakes who shows one.
    revision: watch::Sender<u64>,
    /// Told when somebody who is elsewhere should come back.
    calls: watch::Sender<()>,
    programs: run::Programs,
    /// Where the sessions keep their files. Nothing keeps nothing.
    folder: Option<PathBuf>,
    /// Held while conversations are written.
    saving: tokio::sync::Mutex<()>,
}

impl Default for Agents {
    fn default() -> Self {
        Self {
            sessions: Mutex::default(),
            revision: watch::channel(0).0,
            calls: watch::channel(()).0,
            programs: run::Programs::default(),
            folder: None,
            saving: tokio::sync::Mutex::default(),
        }
    }
}

impl Agents {
    fn sessions(&self) -> MutexGuard<'_, HashMap<Uuid, Conversation>> {
        self.sessions.lock().unwrap()
    }

    /// Runs one change under the lock, and wakes the windows after it.
    fn change<T>(&self, change: impl FnOnce(&mut HashMap<Uuid, Conversation>, u64) -> T) -> T {
        let mut sessions = self.sessions();
        let revision = *self.revision.borrow() + 1;
        let result = change(&mut sessions, revision);
        self.revision.send_replace(revision);
        result
    }

    /// The same for the conversation a run belongs to. Nothing for a run that
    /// ended: what it still says is nobody's.
    fn change_run<T>(
        &self,
        token: &str,
        change: impl FnOnce(&mut Conversation, u64) -> T,
    ) -> Option<T> {
        self.change(|sessions, revision| {
            let conversation = sessions.values_mut().find(|conversation| {
                conversation
                    .run
                    .as_ref()
                    .is_some_and(|run| run.token == token)
            })?;
            Some(change(conversation, revision))
        })
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.revision.subscribe()
    }

    /// Wakes when a card begins to wait or an agent is done, in any session. Not
    /// when the person stops one.
    pub fn calls(&self) -> watch::Receiver<()> {
        self.calls.subscribe()
    }

    /// What changed in a session's conversation after `seen`, and the revision
    /// to ask with next time.
    pub fn changes_since(&self, session: Uuid, seen: u64) -> Option<(u64, Changes)> {
        let sessions = self.sessions();
        let revision = *self.revision.borrow();
        let conversation = sessions.get(&session)?;
        let items: Vec<Item> = conversation
            .items
            .iter()
            .filter(|item| item.revision > seen)
            .cloned()
            .collect();
        if items.is_empty() && conversation.revision <= seen {
            return None;
        }
        Some((
            revision,
            Changes {
                conversation: conversation.id,
                mode: conversation.mode,
                choice: conversation.choice.clone(),
                working: conversation.working,
                working_ms: conversation
                    .working
                    .then(|| conversation.asked_at.elapsed().as_millis() as u64),
                previous: conversation.previous.is_some(),
                unread: conversation.unread.clone(),
                items,
            },
        ))
    }

    /// Whether a session's agent works, and how many cards wait there.
    pub fn activity(&self, session: Uuid) -> (bool, usize) {
        let sessions = self.sessions();
        sessions
            .get(&session)
            .map_or((false, 0), |it| (it.working, it.waiting.len()))
    }

    /// The session a run belongs to.
    pub fn session_of(&self, token: &str) -> Option<Uuid> {
        self.run_of(token).map(|(session, _)| session)
    }

    pub fn run_of(&self, token: &str) -> Option<(Uuid, Kind)> {
        self.sessions().iter().find_map(|(session, conversation)| {
            let run = conversation.run.as_ref()?;
            (run.token == token).then_some((*session, run.kind))
        })
    }

    /// Which conversation a session has, and how much the person has written in
    /// it: more than before means that they have answered.
    pub fn written(&self, session: Uuid) -> (Uuid, usize) {
        let sessions = self.sessions();
        sessions.get(&session).map_or_else(Default::default, |it| {
            let read = it
                .items
                .iter()
                .filter(|item| matches!(item.what, What::You { from: None, .. }));
            let unread = it.unread.iter().filter(|it| it.from.is_none());
            (it.id, read.count() + unread.count())
        })
    }

    pub fn set_mode(&self, session: Uuid, mode: Mode) {
        self.change(|sessions, revision| {
            let conversation = sessions
                .entry(session)
                .or_insert_with(|| Conversation::new(mode, revision));
            conversation.mode = mode;
            conversation.revision = revision;
            // The card would offer what the send then refuses.
            if mode == Mode::Look {
                conversation.skip_cards(revision);
            }
        })
    }

    /// Whether a run may still send. It may not once it was stopped or the
    /// person picked Look only, also in the middle of what it sends.
    pub fn may_send(&self, token: &str) -> bool {
        self.sessions().values().any(|conversation| {
            let run = conversation.run.as_ref();
            run.is_some_and(|run| run.token == token) && conversation.mode != Mode::Look
        })
    }

    /// Comes back when a run may no longer send.
    pub async fn sends_no_more(&self, token: &str) {
        let mut changed = self.subscribe();
        while self.may_send(token) && changed.changed().await.is_ok() {}
    }

    /// Starts a run without a program: for one that a test plays itself.
    pub fn begin(&self, session: Uuid, kind: Kind) -> (String, mpsc::UnboundedReceiver<Turn>) {
        self.change(|sessions, revision| {
            sessions
                .entry(session)
                .or_insert_with(|| Conversation::new(Mode::default(), revision))
                .begin(kind, false, revision)
        })
    }

    /// Adds a line the bridge reports: what the agent did.
    pub fn step(&self, token: &str, step: Step) {
        self.change_run(token, |conversation, revision| {
            conversation.push(What::Step(step), revision)
        });
    }

    /// Asks to send a tab. Comes back at once when the mode and Scope settle
    /// it, and otherwise when the person has. The error is for the agent.
    pub async fn ask(
        &self,
        token: &str,
        tab_id: String,
        request: Outgoing,
        sign_in: Option<String>,
        scope: &(Vec<String>, Vec<String>),
    ) -> Result<Uuid, String> {
        let decide = |conversation: &Conversation| conversation.decide(&request, scope);
        let card = What::Ask {
            tab_id,
            method: request.method.clone(),
            url: request.url.clone(),
            host: request.hosts.join(", "),
            sign_in,
            holds_another: request.holds_another,
            state: AskState::Waiting,
        };
        self.settle_or_ask(token, decide, card, request.hosts.clone())
            .await
    }

    /// The same for a change, or for requests that have no tab.
    pub async fn allow(
        &self,
        token: &str,
        act: &Act,
        scope: &(Vec<String>, Vec<String>),
    ) -> Result<Uuid, String> {
        let decide = |conversation: &Conversation| conversation.decide_act(act, scope);
        let card = What::Allow {
            title: act.title.clone(),
            detail: act.detail.clone(),
            button: act.button.to_string(),
            again: act.again.map(str::to_string),
            state: AskState::Waiting,
        };
        let about = act.again.iter().map(|about| about.to_string()).collect();
        self.settle_or_ask(token, decide, card, about).await
    }

    async fn settle_or_ask(
        &self,
        token: &str,
        decide: impl FnOnce(&Conversation) -> Decision,
        card: What,
        about: Vec<String>,
    ) -> Result<Uuid, String> {
        let asked = self.change_run(token, |conversation, revision| match decide(conversation) {
            Decision::Refuse(why) => Err(why),
            Decision::Send => {
                let id = Uuid::new_v4();
                conversation.grants.insert(id, None);
                Ok(Asked::Settled(id))
            }
            Decision::Ask => {
                let item = conversation.push(card, revision);
                let (answer, answered) = oneshot::channel();
                conversation.waiting.push(Waiting {
                    item,
                    about,
                    answer,
                });
                self.calls.send_replace(());
                Ok(Asked::Waits(item, answered))
            }
        });
        let (item, answered) = match asked.unwrap_or_else(|| Err(RUN_ENDED.to_string()))? {
            Asked::Settled(grant) => return Ok(grant),
            Asked::Waits(item, answered) => (item, answered),
        };
        let _closes = ClosesCard {
            agents: self,
            token,
            item,
        };
        match answered.await {
            Ok(Some(grant)) => Ok(grant),
            Ok(None) => Err("The person skipped this. Nothing was sent or changed.".to_string()),
            Err(_) => Err(RUN_ENDED.to_string()),
        }
    }

    /// The Replay tab a card shows, while it waits.
    pub fn waiting_tab(&self, session: Uuid, item: u64) -> Option<String> {
        let sessions = self.sessions();
        let waiting = sessions.get(&session)?;
        waiting.items.iter().find_map(|line| match &line.what {
            What::Ask {
                tab_id,
                state: AskState::Waiting,
                ..
            } if line.id == item => Some(tab_id.clone()),
            _ => None,
        })
    }

    /// The person's answer to a card. False when nothing waits under it.
    pub fn answer(&self, session: Uuid, item: u64, answer: Answer) -> bool {
        self.answer_tab(session, item, answer, None)
    }

    /// The same for a card that shows a Replay tab, with that tab as they saw it.
    pub fn answer_tab(
        &self,
        session: Uuid,
        item: u64,
        answer: Answer,
        shown: Option<&ReplayTabState>,
    ) -> bool {
        self.change(|sessions, revision| {
            let Some(conversation) = sessions.get_mut(&session) else {
                return false;
            };
            let Some(waiting) = conversation.take_waiting(item) else {
                return false;
            };
            if matches!(answer, Answer::Skip) {
                conversation.settle(item, AskState::Skipped, revision);
                let _ = waiting.answer.send(None);
                return true;
            }
            if matches!(answer, Answer::SendAndStopAsking) {
                conversation.no_ask.extend(waiting.about);
            }
            let line = conversation.items.iter().find(|line| line.id == item);
            let (tab, holds_another) = match line.map(|line| &line.what) {
                Some(What::Ask {
                    tab_id,
                    holds_another,
                    ..
                }) => (Some(tab_id.clone()), *holds_another),
                _ => (None, false),
            };
            let id = Uuid::new_v4();
            let shown = Shown {
                tab,
                request: shown.map(Written::of),
                holds_another,
            };
            conversation.grants.insert(id, Some(shown));
            conversation.settle(item, AskState::Sent, revision);
            let _ = waiting.answer.send(Some(id));
            true
        })
    }

    /// Comes before the agent saves another request in these tabs. What the
    /// person reads on a card has to be what goes out, so none that waits
    /// changes, and one that they let through is let through no more. The error
    /// is for the agent.
    pub fn change_tabs(&self, token: &str, tabs: &[String]) -> Result<(), String> {
        let refused = self.change_run(token, |conversation, _| {
            let waits = conversation.items.iter().any(|line| {
                matches!(&line.what, What::Ask { tab_id, state: AskState::Waiting, .. }
                    if tabs.contains(tab_id))
            });
            if waits {
                let why = "This tab stays as it is while a card shows it to the person. Wait for \
                           their answer, or open another tab.";
                return Err(why.to_string());
            }
            conversation.grants.retain(|_, shown| {
                let tab = shown.as_ref().and_then(|shown| shown.tab.as_ref());
                !tab.is_some_and(|tab| tabs.contains(tab))
            });
            Ok(())
        });
        refused.unwrap_or_else(|| Err(RUN_ENDED.to_string()))
    }

    /// Uses up the permission to send, just before the request goes out. The
    /// tab, Scope and the mode can have changed since it was given, so they
    /// are looked at again as they are now. Whose it is, and what the person let
    /// through if there was a card. The error is for the agent.
    pub fn take_grant(
        &self,
        token: &str,
        session: Uuid,
        grant: Option<Uuid>,
        request: &Outgoing,
        scope: &(Vec<String>, Vec<String>),
    ) -> Result<(Kind, Option<Shown>), String> {
        if self.session_of(token) != Some(session) {
            return Err(RUN_ENDED.to_string());
        }
        let (kind, shown) = self.use_up(token, grant, |conversation| {
            conversation.decide(request, scope)
        })?;
        // The person can have made one of it, but the card did not say so.
        if request.holds_another && !shown.as_ref().is_some_and(|shown| shown.holds_another) {
            return Err(ASK_AGAIN.to_string());
        }
        Ok((kind, shown))
    }

    /// The same for a change. True when the person let it through on a card.
    pub fn take_allowance(
        &self,
        token: &str,
        grant: Uuid,
        act: &Act,
        scope: &(Vec<String>, Vec<String>),
    ) -> Result<bool, String> {
        self.use_up(token, Some(grant), |conversation| {
            conversation.decide_act(act, scope)
        })
        .map(|(_, shown)| shown.is_some())
    }

    fn use_up(
        &self,
        token: &str,
        grant: Option<Uuid>,
        decide: impl FnOnce(&Conversation) -> Decision,
    ) -> Result<(Kind, Option<Shown>), String> {
        self.change_run(token, |conversation, _| {
            let shown = grant
                .and_then(|grant| conversation.grants.remove(&grant))
                .ok_or("Nothing is sent without asking first.")?;
            match decide(conversation) {
                Decision::Refuse(why) => Err(why),
                Decision::Ask if shown.is_none() => Err(ASK_AGAIN.to_string()),
                _ => {
                    let run = conversation.run.as_ref();
                    Ok((run.map_or(Kind::Claude, |run| run.kind), shown))
                }
            }
        })
        .unwrap_or_else(|| Err(RUN_ENDED.to_string()))
    }

    /// Keeps why an operation of the run was refused: the program that carries
    /// it out does not pass on what an answer said.
    pub fn refused(&self, token: &str, call: &str, why: &str) {
        self.change_run(token, |conversation, _| {
            let run = conversation.run.as_mut()?;
            run.refused.insert(call.to_string(), why.to_string())
        });
    }

    pub fn why_refused(&self, token: &str, call: &str) -> Option<String> {
        self.change_run(token, |conversation, _| {
            conversation.run.as_mut()?.refused.remove(call)
        })?
    }

    /// Keeps a job in mind that the run started. Not for a run that has ended.
    pub fn started(&self, token: &str, job: Job) -> bool {
        self.change_run(token, |conversation, _| conversation.jobs.push(job))
            .is_some()
    }

    /// The jobs of a session's conversation, for whoever ends them.
    pub fn take_jobs(&self, session: Uuid) -> Vec<Job> {
        let mut sessions = self.sessions();
        let conversation = sessions.get_mut(&session);
        conversation.map_or(Vec::new(), |it| std::mem::take(&mut it.jobs))
    }

    /// Ends a session's run. What was said stays.
    pub fn stop(&self, session: Uuid) {
        self.change(|sessions, revision| {
            if let Some(conversation) = sessions.get_mut(&session) {
                conversation.leave(revision);
            }
        })
    }

    /// For a Sniper that ends. A turn that goes on is not done, and says so as
    /// after a kill: what the agent had said so far is no answer.
    pub fn stop_all(&self) {
        self.change(|sessions, revision| {
            for conversation in sessions.values_mut() {
                conversation.read(|_| true, revision);
                if conversation.working {
                    let text = CUT_OFF.to_string();
                    conversation.push(What::Error { text }, revision);
                }
                conversation.stop(revision);
            }
        })
    }

    /// Ends the run and starts another conversation.
    pub fn new_conversation(&self, session: Uuid) {
        self.change(|sessions, revision| {
            if let Some(conversation) = sessions.get_mut(&session) {
                let next = Conversation::new(Mode::default(), revision);
                conversation.turn_to(next, revision);
            }
        })
    }

    /// Ends the run and goes back to the conversation before, which changes
    /// places with this one.
    pub fn previous_conversation(&self, session: Uuid) {
        self.change(|sessions, revision| {
            let conversation = sessions.get_mut(&session)?;
            let next = Conversation::again(conversation.previous.take()?, revision);
            conversation.turn_to(next, revision);
            Some(())
        });
    }

    /// For a session that is gone.
    pub fn forget(&self, session: Uuid) {
        self.change(|sessions, _| sessions.remove(&session));
    }
}

/// Closes a card whose asker is gone: an agent that gave up on the call, or a
/// bridge that died.
struct ClosesCard<'a> {
    agents: &'a Agents,
    token: &'a str,
    item: u64,
}

impl Drop for ClosesCard<'_> {
    fn drop(&mut self) {
        let item = self.item;
        self.agents
            .change_run(self.token, |conversation, revision| {
                if conversation.take_waiting(item).is_some() {
                    conversation.settle(item, AskState::Ended, revision);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BodyEncoding, HeaderRecord};

    type Scope = (Vec<String>, Vec<String>);

    fn scope(include: &[&str], exclude: &[&str]) -> Scope {
        let owned = |hosts: &[&str]| hosts.iter().map(|host| host.to_string()).collect();
        (owned(include), owned(exclude))
    }

    fn request(method: &str, host: &str) -> EditableRequest {
        EditableRequest {
            scheme: "https".to_string(),
            host: host.to_string(),
            method: method.to_string(),
            path: "/orders/1002".to_string(),
            headers: Vec::new(),
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        }
    }

    fn outgoing(method: &str, host: &str) -> Outgoing {
        Outgoing::new(&request(method, host), None)
    }

    fn items(agents: &Agents, session: Uuid) -> Vec<What> {
        agents
            .changes_since(session, 0)
            .map(|(_, changes)| changes.items.into_iter().map(|item| item.what).collect())
            .unwrap_or_default()
    }

    fn card_state(agents: &Agents, session: Uuid) -> Option<AskState> {
        items(agents, session)
            .into_iter()
            .rev()
            .find_map(|what| match what {
                What::Ask { state, .. } => Some(state),
                _ => None,
            })
    }

    fn step(text: &str) -> Step {
        Step {
            text: text.to_string(),
            ..Step::default()
        }
    }

    /// Runs `ask` until its card is up. The id is the card's.
    async fn asking(
        agents: &std::sync::Arc<Agents>,
        session: Uuid,
        token: &str,
        request: Outgoing,
        scope: Scope,
    ) -> (tokio::task::JoinHandle<Result<Uuid, String>>, u64) {
        let (task_agents, token) = (agents.clone(), token.to_string());
        let mut changed = agents.subscribe();
        let task = tokio::spawn(async move {
            task_agents
                .ask(&token, "tab".to_string(), request, None, &scope)
                .await
        });
        loop {
            let card = agents.changes_since(session, 0).and_then(|(_, changes)| {
                changes.items.into_iter().find(|item| {
                    matches!(
                        item.what,
                        What::Ask {
                            state: AskState::Waiting,
                            ..
                        }
                    )
                })
            });
            if let Some(card) = card {
                return (task, card.id);
            }
            tokio::time::timeout(std::time::Duration::from_secs(30), changed.changed())
                .await
                .expect("the card comes up")
                .unwrap();
        }
    }

    #[test]
    fn the_mode_and_scope_say_what_is_sent() {
        let set = scope(&["shop.example.com"], &[]);
        let unset = scope(&[], &[]);
        let excluded = scope(&[], &["shop.example.com"]);
        let table = [
            (Mode::Look, &set, "shop.example.com", "refuse"),
            (Mode::Look, &unset, "shop.example.com", "refuse"),
            (Mode::Ask, &set, "shop.example.com", "ask"),
            (Mode::Ask, &set, "other.example.com", "refuse"),
            (Mode::Ask, &unset, "shop.example.com", "ask"),
            (Mode::Ask, &excluded, "shop.example.com", "refuse"),
            (Mode::Scope, &set, "shop.example.com", "send"),
            (Mode::Scope, &set, "shop.example.com:8443", "send"),
            (Mode::Scope, &set, "other.example.com", "refuse"),
            (Mode::Scope, &unset, "shop.example.com", "ask"),
            (Mode::Scope, &excluded, "shop.example.com", "refuse"),
            (Mode::Any, &set, "shop.example.com", "send"),
            (Mode::Any, &unset, "shop.example.com", "send"),
            (Mode::Any, &set, "other.example.com", "refuse"),
            (Mode::Any, &excluded, "shop.example.com", "refuse"),
            (Mode::Never, &unset, "shop.example.com", "send"),
            (Mode::Never, &set, "other.example.com", "refuse"),
        ];
        for (mode, scope, host, expected) in table {
            let conversation = Conversation::new(mode, 0);
            let decision = match conversation.decide(&outgoing("GET", host), scope) {
                Decision::Send => "send",
                Decision::Ask => "ask",
                Decision::Refuse(_) => "refuse",
            };
            assert_eq!(decision, expected, "{mode:?} {scope:?} {host}");
        }
    }

    // The request goes out as it is written, so each place a server may read a
    // host from is one that it reaches.
    #[test]
    fn a_host_that_only_the_written_request_names_counts() {
        let set = scope(&["shop.example.com"], &[]);
        let reaches = |path: &str, name: &str, value: &str| {
            let mut request = request("GET", "shop.example.com");
            request.path = path.to_string();
            request.headers.push(HeaderRecord {
                name: name.to_string(),
                value: value.to_string(),
            });
            Outgoing::new(&request, None).reach(&set)
        };
        let other = "other.example.com";
        assert!(reaches("/", "Host", "shop.example.com") == Reach::Inside);
        assert!(reaches("/", "Host ", other) == Reach::Outside);
        assert!(reaches("https://other.example.com/a", "X-A", "") == Reach::Outside);
    }

    #[test]
    fn a_change_is_asked_about_by_what_it_does() {
        let set = scope(&["shop.example.com"], &[]);
        let unset = scope(&[], &[]);
        let to = |hosts: &[&str]| -> Vec<Destination> {
            let destination = |host: &&str| Destination {
                request: request("GET", host),
                target: None,
                says: request("GET", host),
            };
            hosts.iter().map(destination).collect()
        };
        let act = |hosts: &[&str]| Act {
            title: "Change it?".to_string(),
            sends: to(hosts),
            ..Act::default()
        };
        let shop: &[&str] = &["shop.example.com"];
        let both: &[&str] = &["shop.example.com", "other.example.com"];
        let scan = Act {
            always_asks: true,
            ..act(shop)
        };
        let risky = Act {
            risky: true,
            ..act(&[])
        };
        let persons = Act {
            needs_person: Some("Ask the person."),
            ..risky.clone()
        };
        for (mode, scope, act, expected) in [
            (Mode::Any, &unset, persons.clone(), "ask"),
            (Mode::Never, &unset, persons, "refuse"),
            (Mode::Look, &set, act(&[]), "refuse"),
            (Mode::Look, &set, act(shop), "refuse"),
            (Mode::Look, &set, Act::default(), "send"),
            (Mode::Ask, &set, act(&[]), "ask"),
            (Mode::Ask, &set, act(shop), "ask"),
            (Mode::Ask, &set, act(both), "refuse"),
            (Mode::Ask, &set, Act::default(), "send"),
            // A change that sends nothing is the person's.
            (Mode::Scope, &set, act(&[]), "ask"),
            (Mode::Scope, &set, act(shop), "send"),
            (Mode::Scope, &unset, act(shop), "ask"),
            (Mode::Scope, &set, act(both), "refuse"),
            (Mode::Scope, &set, scan.clone(), "ask"),
            (Mode::Any, &set, act(&[]), "send"),
            (Mode::Any, &unset, act(shop), "send"),
            (Mode::Any, &set, act(both), "refuse"),
            (Mode::Any, &set, scan, "send"),
            (Mode::Any, &unset, risky.clone(), "ask"),
            (Mode::Never, &unset, risky, "send"),
            (Mode::Never, &set, act(both), "refuse"),
        ] {
            let conversation = Conversation::new(mode, 0);
            let decision = match conversation.decide_act(&act, scope) {
                Decision::Send => "send",
                Decision::Ask => "ask",
                Decision::Refuse(_) => "refuse",
            };
            assert_eq!(decision, expected, "{mode:?} {scope:?} {act:?}");
        }
    }

    #[tokio::test]
    async fn a_kind_of_change_is_not_asked_about_again() {
        let agents = std::sync::Arc::new(Agents::default());
        let session = Uuid::new_v4();
        let (token, _messages) = agents.begin(session, Kind::Claude);
        let unset = scope(&[], &[]);
        let act = Act {
            title: "Turn Intercept on?".to_string(),
            button: "Apply",
            again: Some("Intercept"),
            ..Act::default()
        };
        let mut changed = agents.subscribe();
        let task = {
            let (agents, token, act, unset) =
                (agents.clone(), token.clone(), act.clone(), unset.clone());
            tokio::spawn(async move { agents.allow(&token, &act, &unset).await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), changed.changed())
            .await
            .expect("the card comes up")
            .unwrap();
        assert!(matches!(
            &items(&agents, session)[..],
            [What::Allow { title, again: Some(about), state: AskState::Waiting, .. }]
                if *title == act.title && about == "Intercept"
        ));
        assert!(agents.answer(session, 1, Answer::SendAndStopAsking));
        let grant = task.await.unwrap().unwrap();
        assert!(matches!(
            &items(&agents, session)[..],
            [What::Allow {
                state: AskState::Sent,
                ..
            }]
        ));
        agents
            .take_allowance(&token, grant, &act, &unset)
            .expect("the person let it");
        assert!(agents.take_allowance(&token, grant, &act, &unset).is_err());

        // The next one goes without a card, and another kind does not.
        agents.allow(&token, &act, &unset).await.unwrap();
        assert_eq!(items(&agents, session).len(), 1);
        let other = Act {
            again: Some("Replay tabs"),
            ..act
        };
        assert_eq!(
            agents.sessions()[&session].decide_act(&other, &unset),
            Decision::Ask
        );
    }

    #[test]
    fn every_host_a_request_names_has_to_be_in_scope() {
        let set = scope(&["shop.example.com"], &[]);
        let conversation = Conversation::new(Mode::Scope, 0);
        let to = |host: &str| RequestTargetOverride {
            scheme: "https".to_string(),
            host: host.to_string(),
            port: "443".to_string(),
        };
        let plain = request("GET", "shop.example.com");
        let mut named = plain.clone();
        named.headers = vec![HeaderRecord {
            name: "HOST".to_string(),
            value: "other.example.com".to_string(),
        }];

        let decide = |request: &EditableRequest, target: Option<&RequestTargetOverride>| {
            conversation.decide(&Outgoing::new(request, target), &set)
        };
        assert_eq!(
            decide(&plain, Some(&to("shop.example.com"))),
            Decision::Send
        );
        assert_eq!(decide(&plain, Some(&to(""))), Decision::Send);
        for refused in [
            decide(&plain, Some(&to("other.example.com"))),
            decide(
                &request("GET", "other.example.com"),
                Some(&to("shop.example.com")),
            ),
            decide(&named, None),
        ] {
            let Decision::Refuse(why) = refused else {
                panic!("{refused:?}");
            };
            assert!(why.contains("nothing is sent: other.example.com."), "{why}");
        }
    }

    #[tokio::test]
    async fn a_request_waits_for_the_person_and_goes_once() {
        let agents = std::sync::Arc::new(Agents::default());
        let session = Uuid::new_v4();
        let (token, _messages) = agents.begin(session, Kind::Codex);
        let unset = scope(&[], &[]);
        let get = outgoing("GET", "shop.example.com");

        let calls = agents.calls();
        let (task, card) = asking(&agents, session, &token, get.clone(), unset.clone()).await;
        assert!(calls.has_changed().unwrap(), "the person is called to it");
        assert!(!agents.answer(session, card + 1, Answer::Send));
        assert!(agents.answer(session, card, Answer::Send));
        let grant = task.await.unwrap().unwrap();
        assert_eq!(card_state(&agents, session), Some(AskState::Sent));

        let take = |grant| agents.take_grant(&token, session, grant, &get, &unset);
        assert!(take(None).is_err());
        assert!(take(Some(Uuid::new_v4())).is_err());
        assert!(agents
            .take_grant(&token, Uuid::new_v4(), Some(grant), &get, &unset)
            .is_err());
        let taken = take(Some(grant)).map(|(kind, shown)| (kind, shown.is_some()));
        assert_eq!(taken, Ok((Kind::Codex, true)));
        assert!(take(Some(grant)).is_err(), "a grant is good once");
        assert!(!agents.answer(session, card, Answer::Send));
    }

    #[tokio::test]
    async fn a_skipped_request_is_not_sent() {
        let agents = std::sync::Arc::new(Agents::default());
        let session = Uuid::new_v4();
        let (token, _messages) = agents.begin(session, Kind::Claude);
        let get = outgoing("GET", "shop.example.com");
        let (task, card) = asking(&agents, session, &token, get, scope(&[], &[])).await;
        assert!(agents.answer(session, card, Answer::Skip));
        assert!(task.await.unwrap().unwrap_err().contains("skipped"));
        assert_eq!(card_state(&agents, session), Some(AskState::Skipped));
    }

    #[tokio::test]
    async fn what_changed_while_the_card_waited_counts() {
        let agents = std::sync::Arc::new(Agents::default());
        let session = Uuid::new_v4();
        let (token, _messages) = agents.begin(session, Kind::Claude);
        let unset = scope(&[], &[]);
        let get = outgoing("GET", "shop.example.com");

        // Scope, and the host the person typed into the tab.
        let set = scope(&["shop.example.com"], &[]);
        for (request, now) in [
            (&get, scope(&["other.example.com"], &[])),
            (&outgoing("GET", "other.example.com"), set.clone()),
        ] {
            let (task, card) = asking(&agents, session, &token, get.clone(), unset.clone()).await;
            assert!(agents.answer(session, card, Answer::Send));
            let grant = task.await.unwrap().unwrap();
            let refused = agents.take_grant(&token, session, Some(grant), request, &now);
            assert!(refused.unwrap_err().contains("Scope"));
        }

        // The card did not say that a second request can be in it.
        let (task, card) = asking(&agents, session, &token, get.clone(), unset.clone()).await;
        assert!(agents.answer(session, card, Answer::Send));
        let grant = task.await.unwrap().unwrap();
        let mut two = get.clone();
        two.holds_another = true;
        let refused = agents.take_grant(&token, session, Some(grant), &two, &unset);
        assert!(refused.unwrap_err().contains("Ask again"));

        // Look only closes the card.
        let (task, _) = asking(&agents, session, &token, get.clone(), unset.clone()).await;
        agents.set_mode(session, Mode::Look);
        assert!(task.await.unwrap().is_err());
        assert_eq!(card_state(&agents, session), Some(AskState::Skipped));

        // What the mode allowed, and no longer does, needs the person.
        agents.set_mode(session, Mode::Scope);
        let grant = agents
            .ask(&token, "tab".to_string(), get.clone(), None, &set)
            .await
            .unwrap();
        agents.set_mode(session, Mode::Ask);
        assert!(agents
            .take_grant(&token, session, Some(grant), &get, &set)
            .is_err());
    }

    #[tokio::test]
    async fn a_host_the_person_allowed_is_not_asked_about_again() {
        let agents = std::sync::Arc::new(Agents::default());
        let session = Uuid::new_v4();
        let (token, _messages) = agents.begin(session, Kind::Claude);
        let unset = scope(&[], &[]);
        let get = outgoing("GET", "shop.example.com");
        let (task, card) = asking(&agents, session, &token, get.clone(), unset.clone()).await;
        assert!(agents.answer(session, card, Answer::SendAndStopAsking));
        task.await.unwrap().unwrap();

        let decide = |method: &str, host: &str, scope: &Scope| {
            agents.sessions()[&session].decide(&outgoing(method, host), scope)
        };
        assert_eq!(
            decide("GET", "shop.example.com:8443", &unset),
            Decision::Send
        );
        assert_eq!(decide("HEAD", "shop.example.com", &unset), Decision::Send);
        assert_eq!(decide("POST", "shop.example.com", &unset), Decision::Ask);
        assert_eq!(decide("GET", "other.example.com", &unset), Decision::Ask);
        assert!(matches!(
            decide(
                "GET",
                "shop.example.com",
                &scope(&["other.example.com"], &[])
            ),
            Decision::Refuse(_)
        ));

        // It ends with the conversation. The mode does not.
        agents.set_mode(session, Mode::Scope);
        agents.new_conversation(session);
        assert_eq!(decide("GET", "shop.example.com", &unset), Decision::Ask);
        assert_eq!(agents.sessions()[&session].mode, Mode::Scope);
    }

    #[tokio::test]
    async fn stop_ends_the_card_the_token_and_the_process() {
        let agents = std::sync::Arc::new(Agents::default());
        let session = Uuid::new_v4();
        let (token, mut messages) = agents.begin(session, Kind::Claude);
        let unset = scope(&[], &[]);
        let get = outgoing("GET", "shop.example.com");
        let (task, card) = asking(&agents, session, &token, get.clone(), unset.clone()).await;

        agents.stop(session);
        assert!(task.await.unwrap().unwrap_err().contains("ended"));
        assert_eq!(card_state(&agents, session), Some(AskState::Ended));
        assert!(!agents.answer(session, card, Answer::Send));
        assert_eq!(agents.session_of(&token), None);
        assert_eq!(messages.recv().await, None, "the process is told to end");
        agents.step(&token, step("Read GET /late"));
        assert_eq!(items(&agents, session).len(), 1, "a late line is dropped");

        // A grant does not outlive its run either.
        let (token, _messages) = agents.begin(session, Kind::Claude);
        let (task, card) = asking(&agents, session, &token, get.clone(), unset.clone()).await;
        agents.answer(session, card, Answer::Send);
        let grant = task.await.unwrap().unwrap();
        let (next, _messages) = agents.begin(session, Kind::Claude);
        for token in [&token, &next] {
            assert!(agents
                .take_grant(token, session, Some(grant), &get, &unset)
                .is_err());
        }
    }

    #[tokio::test]
    async fn two_requests_wait_side_by_side() {
        let agents = std::sync::Arc::new(Agents::default());
        let session = Uuid::new_v4();
        let (token, _messages) = agents.begin(session, Kind::Claude);
        let unset = scope(&[], &[]);
        let get = outgoing("GET", "shop.example.com");
        let ask = || {
            let (agents, token) = (agents.clone(), token.clone());
            let (get, unset) = (get.clone(), unset.clone());
            tokio::spawn(async move {
                agents
                    .ask(&token, "tab".to_string(), get, None, &unset)
                    .await
            })
        };
        let (first, second) = (ask(), ask());
        while items(&agents, session).len() < 2 {
            tokio::task::yield_now().await;
        }
        assert!(agents.answer(session, 2, Answer::Send));
        assert!(agents.answer(session, 1, Answer::Send));
        let grants = [first.await.unwrap(), second.await.unwrap()].map(Result::unwrap);
        for grant in grants {
            let take = || agents.take_grant(&token, session, Some(grant), &get, &unset);
            assert!(take().is_ok());
            assert!(take().is_err(), "each goes once");
        }

        let (first, second) = (ask(), ask());
        while items(&agents, session).len() < 4 {
            tokio::task::yield_now().await;
        }
        agents.set_mode(session, Mode::Look);
        for card in [first, second] {
            assert!(card.await.unwrap().unwrap_err().contains("skipped"));
        }
    }

    #[tokio::test]
    async fn a_card_closes_when_its_asker_is_gone() {
        let agents = std::sync::Arc::new(Agents::default());
        let session = Uuid::new_v4();
        let (token, _messages) = agents.begin(session, Kind::Claude);
        let get = outgoing("GET", "shop.example.com");
        let unset = scope(&[], &[]);
        let (task, card) = asking(&agents, session, &token, get.clone(), unset.clone()).await;

        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(card_state(&agents, session), Some(AskState::Ended));
        assert!(!agents.answer(session, card, Answer::Send));
        let (_task, next) = asking(&agents, session, &token, get, unset).await;
        assert!(next > card);
    }

    #[tokio::test]
    async fn a_card_names_every_host_it_stops_asking_about() {
        let agents = std::sync::Arc::new(Agents::default());
        let session = Uuid::new_v4();
        let (token, _messages) = agents.begin(session, Kind::Claude);
        let mut named = request("GET", "shop.example.com");
        named.headers.push(HeaderRecord {
            name: "Host".to_string(),
            value: "admin.example.com".to_string(),
        });
        let going = Outgoing::new(&named, None);
        let (_task, _) = asking(&agents, session, &token, going, scope(&[], &[])).await;
        assert!(matches!(
            &items(&agents, session)[..],
            [What::Ask { host, .. }] if host == "shop.example.com, admin.example.com"
        ));
    }

    #[test]
    fn a_window_gets_what_it_has_not_seen() {
        let agents = Agents::default();
        let (session, other) = (Uuid::new_v4(), Uuid::new_v4());
        assert!(agents.changes_since(session, 0).is_none());
        let (token, _messages) = agents.begin(session, Kind::Claude);
        let (other_token, _other_messages) = agents.begin(other, Kind::Claude);
        agents.step(&token, step("Read GET /me"));
        let (seen, first) = agents.changes_since(session, 0).unwrap();
        assert_eq!(first.items.len(), 1);

        agents.step(&other_token, step("Read GET /other"));
        assert!(agents.changes_since(session, seen).is_none());
        agents.step(&token, step("Read GET /orders"));
        let (seen, second) = agents.changes_since(session, seen).unwrap();
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].id, 2);
        assert_eq!(second.conversation, first.conversation);
        assert_eq!(second.working_ms, None);
        {
            let mut sessions = agents.sessions();
            let conversation = sessions.get_mut(&session).unwrap();
            conversation.working = true;
            conversation.asked_at -= std::time::Duration::from_secs(15);
        }
        let (_, long) = agents.changes_since(session, 0).unwrap();
        assert!(matches!(long.working_ms, Some(15_000..=60_000)));

        agents.new_conversation(session);
        let (_, third) = agents.changes_since(session, seen).unwrap();
        assert_ne!(third.conversation, first.conversation);
        assert!(third.items.is_empty());
        agents.forget(session);
        assert!(agents.changes_since(session, 0).is_none());
    }
}
