//! A finding of the agent, looked at again. Sniper sends the request that shows
//! the bug, and beside it a control where the bug must not show, and judges the
//! answers by the condition the finding was written with. The model never
//! judges.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Weak,
};

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    access::{
        cache::{out_of_a_cache, shows_a_cache},
        change::is_an_error,
        inputs::{site_led_to, LOOK_AGAIN},
        other_site::{self, OTHER_SITE},
        params::is_another_page,
        token::TOKEN,
    },
    agent::{
        acts::{self, is_as_allowed, Allowed},
        hidden::CUT,
    },
    api::{
        agent_token, begin_session_proxy_operation, guard_session_write_operation,
        resolve_session_for_optional_id, validate_runnable_editable_request, version_to_send_again,
    },
    model::{EditableRequest, TransactionRecord, AGENT_NOTE, REPLAY_NOTE},
    proxy::{self, SentFrom},
    scanner::{ScannerFinding, INPUTS, MAX_SCANNER_FIELD_BYTES},
    session::SessionContext,
    sign_ins,
    state::AppState,
};

/// How often one check sends the attack.
const TIMES: usize = 3;
/// How many conditions a finding can have.
const MOST: usize = 3;

/// What shows the bug in a response.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Shows {
    Status(u16),
    /// A text of the body, letter by letter.
    Text(String),
    /// A header, and a text of its value.
    Header {
        name: String,
        value: String,
    },
}

/// What a finding needs to be checked, and what came of it last.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FindingCheck {
    /// The request where the bug must not show.
    pub control_id: Uuid,
    /// Its method and address. The person sends it with the request of the
    /// finding, and sees that one alone.
    #[serde(default)]
    pub control: String,
    /// The request that signs in as it is, which the attack was made of. A refusal
    /// of the attack is the repair while this one is answered still, and no end
    /// of the token or of the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_id: Option<Uuid>,
    /// All of it has to be in a response that shows the bug.
    pub shows: Vec<Shows>,
    /// The host that an answer with the bug sends a browser to, for a finding of
    /// Check inputs. It counts in place of `shows`: `/login?next=` has the text of
    /// the address too, and leads nowhere else. A version that does not know it
    /// goes by `shows`, and so does a finding that was saved without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leads_to: Option<String>,
    /// The saved sign-ins that the two requests came with. The name tells it
    /// still when the values are newer than those of the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_sign_in: Option<String>,
    /// Whether a check has shown the bug each time, so that it can be gone. One
    /// that shows now and then stays away by chance too.
    #[serde(default)]
    pub was_there: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<Checked>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Checked {
    pub at: DateTime<Utc>,
    pub result: Outcome,
    /// The result in the words that everybody reads.
    pub says: String,
    /// All that went out, the control too.
    pub sent: usize,
    pub reproduced: usize,
    /// Whether each request of the attack showed it.
    #[serde(skip)]
    pub each_time: bool,
    /// The saved sign-in that the attack went out with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<String>,
    pub attack_id: Uuid,
    /// None where the attack went out alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_id: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    StillThere,
    /// It did not show, and no check before has shown it each time either.
    NotReproduced,
    Gone,
    ControlSame,
    SignedOut,
}

impl Checked {
    /// Of a finding that a check which looks for bugs has come upon again, by
    /// the answers that show it.
    pub(crate) fn found_again(
        attack_id: Uuid,
        control_id: Option<Uuid>,
        sign_in: Option<String>,
    ) -> Self {
        let (result, says) = outcome(false, true, (1, 1), None, false, false);
        Self {
            at: Utc::now(),
            result,
            says,
            sent: 1,
            reproduced: 1,
            each_time: true,
            sign_in,
            attack_id,
            control_id,
        }
    }
}

impl FindingCheck {
    /// The check of a finding that `attack` shows, if both parts of it are
    /// given. The condition has to tell the two responses apart now. An error
    /// is a sentence for the agent.
    pub(crate) async fn new(
        state: &AppState,
        session: &SessionContext,
        attack: &TransactionRecord,
        control_id: Option<Uuid>,
        shows: Option<Vec<Shows>>,
    ) -> Result<Option<Self>, String> {
        let (control_id, shows) = match (control_id, shows) {
            (None, None) => return Ok(None),
            (Some(control_id), Some(shows)) => (control_id, shows),
            _ => return Err("Give a control request and what shows the bug, or neither.".into()),
        };
        let says_something = |it: &Shows| match it {
            Shows::Status(_) => true,
            Shows::Text(text) => !text.is_empty() && text.len() <= MAX_SCANNER_FIELD_BYTES,
            Shows::Header { name, value } => {
                !name.is_empty() && [name, value].iter().all(|it| it.len() <= 1024)
            }
        };
        if !(1..=MOST).contains(&shows.len()) || !shows.iter().all(says_something) {
            return Err("Say in one to three ways what shows the bug.".into());
        }
        let control = session.store.get(control_id).await;
        let control = control.ok_or("HTTP does not have the control request.")?;
        // It goes out by the button of the person, so it must not lead to a
        // place that the finding does not name.
        let is_there = sign_ins::place_of(&control)? == sign_ins::place_of(attack)?;
        if control.method != attack.method || !is_there {
            return Err(
                "The control has to be the same request, with the same method and host.".into(),
            );
        }
        for record in [attack, &control] {
            let can_go = validate_runnable_editable_request(&record.editable_request());
            can_go.map_err(|why| format!("#{} cannot be sent again: {why}", record.sequence))?;
        }
        if !holds(state, session, &shows, attack).await {
            // The same for each value, or an agent could try whether it knows a hidden one.
            return Err(
                "The response of the request does not show this. A value that signs in, such as \
                 a token, counts as not there."
                    .into(),
            );
        }
        if holds(state, session, &shows, &control).await {
            return Err("The control request gives the same.".into());
        }
        Ok(Some(Self::proved(state, attack, &control, shows)))
    }

    /// The check of a finding that Sniper has proved by itself, by more than
    /// `shows` can say.
    pub(crate) fn proved(
        state: &AppState,
        attack: &TransactionRecord,
        control: &TransactionRecord,
        shows: Vec<Shows>,
    ) -> Self {
        let carried = |record: &TransactionRecord| {
            let place = sign_ins::place_of(record).ok()?;
            state.sign_ins.carried(&record.request.headers, &place)
        };
        Self {
            control_id: control.id,
            control: acts::line(&control.editable_request(), None),
            signed_id: None,
            shows,
            leads_to: None,
            sign_in: carried(attack),
            control_sign_in: carried(control),
            was_there: false,
            last: None,
        }
    }

    /// Whether a response shows the bug.
    async fn is_shown_by(
        &self,
        state: &AppState,
        session: &SessionContext,
        record: &TransactionRecord,
    ) -> bool {
        match &self.leads_to {
            Some(_) => site_led_to(record) == self.leads_to,
            None => holds(state, session, &self.shows, record).await,
        }
    }

    /// The requests of History that it is about.
    pub(crate) fn requests(&self) -> impl Iterator<Item = Uuid> + '_ {
        let last = self.last.iter();
        let sent = last.flat_map(|it| [Some(it.attack_id), it.control_id]);
        let own = [Some(self.control_id), self.signed_id];
        own.into_iter().chain(sent).flatten()
    }
}

/// Whether a response shows the bug. It is read without what the agent is not
/// shown: the agent wrote the condition and is told the answer, so a right
/// guess at a hidden value has to count as a wrong one.
async fn holds(
    state: &AppState,
    session: &SessionContext,
    shows: &[Shows],
    record: &TransactionRecord,
) -> bool {
    let Some(response) = &record.response else {
        return false;
    };
    let headers = response.headers.iter();
    let mut text: String = headers
        .map(|header| format!("{}: {}\n", header.name, header.value))
        .collect();
    let head = text.len();
    text += &response.text_or_bytes();
    // Half a value at the end is told by the cut.
    text.extend(is_cut(record).then_some(CUT));
    let shown = state.unseen_in(session, &text).await.blank(&text, head);
    let (headers, body) = shown.split_at(head);
    // What is hidden is zeros there, and their number is told to nobody.
    let has = |all: &str, part: &str| !part.contains('\0') && all.contains(part);
    shows.iter().all(|it| match it {
        Shows::Status(status) => record.status == Some(*status),
        Shows::Text(text) => has(body, text),
        Shows::Header { name, value } => headers
            .lines()
            .filter_map(|line| line.split_once(": "))
            .any(|(it, its)| it.eq_ignore_ascii_case(name) && has(its, value)),
    })
}

pub(crate) fn is_cut(record: &TransactionRecord) -> bool {
    let response = record.response.as_ref();
    record.cut_off().is_some() || response.is_some_and(|it| it.preview_truncated)
}

/// Whether a page has a field for a password. A page to sign in on can come with
/// status 200.
pub(crate) fn asks_password(record: &TransactionRecord) -> bool {
    let body = record.response.as_ref().map(|it| it.text_or_bytes());
    let body = body.unwrap_or_default().to_ascii_lowercase();
    let fields = ["type=\"password\"", "type='password'", "type=password"];
    fields.iter().any(|field| body.contains(field))
}

/// A captured request as it goes out again.
pub(crate) struct Going {
    pub(crate) request: EditableRequest,
    source: Uuid,
    http_version: Option<String>,
    /// Whether its captured response asks for a password.
    asks_password: bool,
    /// The saved sign-in whose newest values it has.
    pub(crate) sign_in: Option<String>,
}

impl Going {
    async fn of(
        state: &AppState,
        session: &SessionContext,
        id: Uuid,
        saved: Option<&String>,
        of_its_token: bool,
    ) -> Result<Self, String> {
        let record = session.store.get(id).await;
        let record = record.ok_or("A request of this finding is no longer in HTTP.")?;
        let mut request = record.editable_request();
        let place = sign_ins::place_of(&record)?;
        let sign_ins = &state.sign_ins;
        // Its values tell it, also those that were renewed since: it can have
        // another name by now, and another account the old one.
        let sign_in = match saved {
            Some(name) => sign_ins.was(name, &request.headers, &place),
            None if of_its_token => sign_ins.carried(&request.headers, &place),
            None => sign_ins.retested_as(&record, &place, &session.store).await,
        };
        let mut now = None;
        if let Some(name) = sign_in {
            let renewed = sign_ins::renew_as(state, &name, &place, &mut request.headers);
            now = renewed.await.is_ok().then_some(name);
        }
        if sign_ins::is_renewed_in_part(&record.request.headers, &request) {
            (request, now) = (record.editable_request(), None);
        }
        Ok(Self {
            request,
            source: id,
            asks_password: asks_password(&record),
            http_version: version_to_send_again(record.http_version.as_deref()),
            sign_in: now,
        })
    }
}

/// What one check sends.
pub(crate) struct Plan {
    pub(crate) finding: ScannerFinding,
    pub(crate) attack: Going,
    pub(crate) times: usize,
    /// None where a request can change something each time it is sent. The
    /// attack goes out once then, and only when the person has confirmed it.
    pub(crate) control: Option<Going>,
    /// The answer that shows the bug, as it was captured.
    was: Option<TransactionRecord>,
    /// The control as it was captured.
    control_was: Option<TransactionRecord>,
    /// What tells a repair from a token or a session that has ended.
    pub(crate) signed: Option<Going>,
    /// The cookie that a browser does not send with the attack, as HTTP says now.
    /// It goes out without it.
    held: Option<String>,
}

impl Plan {
    pub(crate) async fn of(
        state: &AppState,
        session: &SessionContext,
        finding: Uuid,
    ) -> Result<Self, String> {
        let finding = session.scanner.get(finding).await;
        let finding = finding.ok_or("There is no such finding.")?;
        let check = finding.check.as_ref();
        // Such as a call of the server, which no answer shows.
        let why = match finding.category == INPUTS {
            true if finding.detail.contains(LOOK_AGAIN) => {
                "Retest cannot check this finding. Its text names the request for Check inputs."
            }
            true => "Retest cannot check this finding. Use Check inputs on its request again.",
            false => "This finding has no control request to check it with.",
        };
        let check = check.ok_or(why)?;
        let control_was = session.store.get(check.control_id).await;
        let was = session.store.get(finding.record_id).await;
        // That a token works still can be what was found: after a sign-out, or one that
        // somebody signed. IF the control was let in with the very same, THEN it is not.
        let is_let_in_alike = was.iter().zip(&control_was).any(|(was, control)| {
            let [was, its] = [was, control].map(|it| sign_ins::who(&it.request.headers));
            was == its && !sign_ins::looks_signed_out(control)
        });
        let of_its_token = finding.category == TOKEN || !is_let_in_alike;
        let going = |id, saved| Going::of(state, session, id, saved, of_its_token);
        let mut attack = going(finding.record_id, check.sign_in.as_ref()).await?;
        let held = match finding.category == OTHER_SITE {
            true => other_site::without_held(session, &mut attack.request).await,
            false => None,
        };
        let method = Method::from_bytes(attack.request.method.as_bytes());
        let (times, control) = match method.is_ok_and(|method| method.is_safe()) {
            true => {
                let control = going(check.control_id, check.control_sign_in.as_ref());
                (TIMES, Some(control.await?))
            }
            false => (1, None),
        };
        let signed = match check.signed_id {
            // Both have the newest cookies.
            Some(id) if finding.category == OTHER_SITE => {
                Some(going(id, check.sign_in.as_ref()).await?)
            }
            // With the same token, and no newer one: the attack has no newer one.
            Some(id) => session.store.get(id).await.map(|was| Going {
                request: was.editable_request(),
                source: was.id,
                http_version: version_to_send_again(was.http_version.as_deref()),
                asks_password: asks_password(&was),
                sign_in: None,
            }),
            None => None,
        };
        Ok(Self {
            attack,
            held,
            signed,
            times,
            control,
            was,
            control_was,
            finding,
        })
    }

    /// Whether its answers are read as Try as another site reads them, between two
    /// of the person's own.
    pub(crate) fn is_other_site(&self) -> bool {
        self.finding.category == OTHER_SITE && self.signed.is_some()
    }

    /// The requests that go out, and whose sign-ins they get: the values can be
    /// newer by the time they do.
    pub(crate) fn reads(&self) -> serde_json::Value {
        let going = [
            Some(&self.attack),
            self.control.as_ref(),
            self.signed.as_ref(),
        ];
        serde_json::json!(going.map(|it| it.map(|it| (it.source, &it.sign_in))))
    }

    /// Why it does not go out: the agent sends no request again that can change
    /// something, and the person once, when they have confirmed it.
    pub(crate) fn refuses(&self, by_agent: bool) -> Option<String> {
        let method = &self.attack.request.method;
        let rest = match by_agent {
            true => ", so only the person sends it again.",
            false => ". Confirm that it goes out once more.",
        };
        let changes = self.control.is_none();
        changes.then(|| format!("{method} can change something each time it is sent{rest}"))
    }

    /// Nobody has to sign in again for a request that was signed in as nobody.
    fn is_signed_out(&self, answer: &TransactionRecord) -> bool {
        let looks_so = sign_ins::looks_signed_out(answer)
            || asks_password(answer) && !self.attack.asks_password;
        looks_so && sign_ins::says_who(&self.attack.request.headers)
    }

    /// Whether an answer is like a captured one. An app can say with 200, in words of
    /// its own, that a session is over.
    fn is_as(&self, was: Option<&TransactionRecord>, answer: &TransactionRecord) -> bool {
        was.is_some_and(|was| {
            is_like(was, answer)
                && (self.finding.category != INPUTS || !is_another_page(was, answer))
        })
    }

    fn is_as_the_control_was(&self, answer: &TransactionRecord) -> bool {
        self.is_as(self.control_was.as_ref(), answer)
    }

    /// Whether an answer can have what shows the bug and be another one: a status
    /// alone is that of many.
    fn is_by_chance(&self, answer: &TransactionRecord) -> bool {
        let shows = self.finding.check.iter().flat_map(|it| &it.shows);
        let mut shows = shows.filter(|it| !matches!(it, Shows::Status(_)));
        shows.next().is_none() && !self.is_other_site() && !self.is_as(self.was.as_ref(), answer)
    }

    /// Why an answer to the attack, with or without the bug in it, says neither that
    /// the bug is there nor that it is gone.
    fn says_nothing(&self, answer: &TransactionRecord, shows: bool) -> Option<String> {
        let status = answer.status?;
        let is_of_the_server = match status {
            _ if shows => self.is_by_chance(answer),
            // To get past a limit is a bug too, and 429 its control.
            429 => self.control_was.as_ref().and_then(|it| it.status) != Some(429),
            502..=504 => true,
            // Beside a control, that one tells whether all of the server fails.
            408 | 500..=599 => self.control.is_none(),
            // Each framework has its own for a session or a token that ended. The one of
            // the harmless sign is that of an app that is repaired.
            _ if self.finding.category == INPUTS && !self.is_signed_out(answer) => {
                self.control.is_none() && !self.is_as_the_control_was(answer)
            }
            _ => false,
        };
        is_of_the_server
            .then(|| format!("The server answered {status}, which says nothing of the finding."))
    }
}

/// Whether the control is answered as it was. A page that says "Back soon", a
/// page to sign in on and an error can all come with 200.
fn is_like(was: &TransactionRecord, now: &TransactionRecord) -> bool {
    let kind = |record: &TransactionRecord| {
        let kind = record.response.as_ref()?.content_type.as_deref()?;
        let kind = kind.split(';').next().unwrap_or_default();
        Some(kind.trim().to_ascii_lowercase())
    };
    now.status == was.status
        && kind(now) == kind(was)
        && (asks_password(was) || !asks_password(now))
        && !is_an_error(was, now)
}

/// `answer` is what the last one to the attack was: 403 can be the repair, and a
/// token of the request that has run out.
fn outcome(
    first: bool,
    can_be_gone: bool,
    (reproduced, sent): (usize, usize),
    answer: Option<String>,
    control: bool,
    signed_out: bool,
) -> (Outcome, String) {
    let count = format!("{reproduced} of {sent}");
    match (reproduced, first) {
        (0, _) if signed_out => (Outcome::SignedOut, "Signed out".into()),
        (0, _) if !can_be_gone => (Outcome::NotReproduced, format!("Reproduced {count}")),
        (0, _) => {
            let answer = answer.map_or(String::new(), |answer| format!(" ({answer})"));
            (Outcome::Gone, format!("Gone{answer}"))
        }
        _ if control => (Outcome::ControlSame, "The control gives the same".into()),
        (_, true) => (Outcome::StillThere, format!("Reproduced {count}")),
        _ if reproduced < sent => (Outcome::StillThere, format!("Still there, {count}")),
        _ => (Outcome::StillThere, "Still there".into()),
    }
}

/// Sends what is planned, one request after the other, and judges the answers.
/// An error leaves what was known of the finding. Nothing more goes out once
/// `caller` is gone.
async fn check(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    plan: &Plan,
    agent: Option<(&str, &'static str)>,
    caller: &Weak<()>,
) -> Result<Checked, String> {
    let known = plan.finding.check.as_ref().expect("a plan has a check");
    let from = agent.map_or(SentFrom::Replay, |(_, name)| SentFrom::Agent(name));
    let count = &AtomicUsize::new(0);
    let send = |going: &Going| {
        let (request, source, version) = (
            going.request.clone(),
            going.source,
            going.http_version.clone(),
        );
        async move {
            if agent.is_some_and(|(token, _)| !state.agents.may_send(token)) {
                return Err("The person stopped the agent, so nothing more is sent.".to_string());
            }
            if caller.strong_count() == 0 {
                return Err("The program or window that started the check went away.".to_string());
            }
            count.fetch_add(1, Ordering::Relaxed);
            let (state, session) = (state.clone(), session.clone());
            let sent = if proxy::is_websocket_upgrade_editable(&request) {
                let note = agent.map_or(REPLAY_NOTE, |_| AGENT_NOTE);
                proxy::send_handshake(&state, &session, request, from, note).await
            } else {
                let sent = proxy::try_send_replay_request_for_session(
                    state.clone(),
                    session.clone(),
                    request,
                    None,
                    Some(source),
                    version,
                    from,
                    &[],
                );
                sent.await
            };
            let record = sent.map_err(|error| error.to_string())?;
            let shows = known.is_shown_by(&state, &session, &record).await;
            let reads_body = known.shows.iter().any(|it| matches!(it, Shows::Text(_)));
            if !shows && reads_body && is_cut(&record) {
                let why = "The response did not come whole, which says nothing of the finding.";
                return Err(why.to_string());
            }
            Ok((record, shows))
        }
    };
    let send_as_it_is = || async {
        let Some(going) = plan.signed.as_ref().filter(|_| plan.is_other_site()) else {
            return Ok(None);
        };
        let (record, _) = send(going).await?;
        match plan.says_nothing(&record, false) {
            Some(why) => Err(why),
            None => Ok(Some(Arc::new(record))),
        }
    };
    let own = send_as_it_is().await?;
    let mut answers = Vec::new();
    for _ in 0..plan.times {
        let (record, shows) = send(&plan.attack).await?;
        if let Some(why) = plan.says_nothing(&record, shows) {
            return Err(why);
        }
        answers.push((Arc::new(record), shows));
    }
    let mut control = match &plan.control {
        Some(going) => Some(send(going).await?),
        None => None,
    };
    let again = send_as_it_is().await?;
    let mut is_read_again = None;
    if let (Some(own), Some(again), Some((nobody, shows))) = (own, again, &mut control) {
        // By what the answers are, whatever text both of them have.
        *shows = false;
        let was = Arc::new(plan.control_was.clone().unwrap_or_else(|| nobody.clone()));
        let nobodys = [&was, &Arc::new(nobody.clone())];
        let asks = &plan.attack.request;
        let read = other_site::read_again(asks, [&own, &again], nobodys, &mut answers);
        is_read_again = Some(read.await?);
    }
    let reproduced = answers.iter().filter(|(_, shows)| *shows).count();
    let answer = answers.last().and_then(|(record, _)| {
        let status = record.status.map(|status| status.to_string());
        let held = plan.held.clone();
        held.or_else(|| other_site::closes(record)).or(status)
    });
    // The one to look at is one that shows the bug.
    let shown = answers.iter().rfind(|(_, shows)| *shows).or(answers.last());
    let attack_id = shown.map_or(plan.attack.source, |(record, _)| record.id);
    let mut signed_out = answers.iter().any(|(it, _)| plan.is_signed_out(it));
    if let Some(is_ended) = is_read_again {
        signed_out = is_ended;
    } else if let Some(going) = plan.signed.as_ref().filter(|_| reproduced == 0) {
        let (record, shows) = send(going).await?;
        if let Some(status @ (429 | 500..)) = record.status {
            return Err(format!(
                "The server answered {status}, which says nothing of the finding."
            ));
        }
        signed_out = !shows;
    } else if reproduced == 0
        && !signed_out
        && plan.signed.is_none()
        && [TOKEN, OTHER_SITE].contains(&&*plan.finding.category)
    {
        // The person deleted its row, or an older version saved the finding, which
        // does not know the field.
        let why = "It did not show, but the request that tells a repair from the end of \
                   your sign-in is gone. Run the check on this request again.";
        return Err(why.to_string());
    }
    // It fails with the attack where the server is down, or where the session has
    // ended and the app has another answer for that than 401.
    let answers_as_it_did =
        |(answer, _): &(TransactionRecord, bool)| plan.is_as_the_control_was(answer);
    // Its control is the same request with another value, so while that one is
    // answered still, a page to sign in on is where the repair leads.
    let is_signed_in =
        |it: &(TransactionRecord, bool)| answers_as_it_did(it) && !plan.is_signed_out(&it.0);
    if known.leads_to.is_some() && control.as_ref().is_some_and(is_signed_in) {
        signed_out = false;
    }
    let is_told = signed_out || is_read_again.is_some();
    if reproduced == 0 && !is_told && !control.iter().all(answers_as_it_did) {
        let why = "The control no longer answers as it did, which says nothing of the finding.";
        return Err(why.to_string());
    }
    let first = agent.is_some() && known.last.is_none();
    let (result, mut says) = outcome(
        first,
        // Before any check, the captured response has shown it.
        known.was_there || known.last.is_none() && !first,
        (reproduced, plan.times),
        answer,
        control.as_ref().is_some_and(|(_, shows)| *shows),
        signed_out,
    );
    // It gives one the page of another for a while, and the app was not asked then.
    let is_a_copy = |it: &TransactionRecord| {
        let answer = it.response.as_ref();
        answer.is_some_and(|it| shows_a_cache(it).1)
    };
    let can_be_one = |it: &TransactionRecord| {
        it.response
            .as_ref()
            .is_some_and(|it| out_of_a_cache(it).is_some())
    };
    let mut now = answers.iter().map(|(it, _)| &**it);
    let which = match result {
        Outcome::Gone if plan.was.as_ref().is_some_and(is_a_copy) => "The captured answer came",
        Outcome::Gone if now.clone().all(is_a_copy) => "Each answer came",
        Outcome::Gone if now.all(can_be_one) => "Each answer can come",
        _ => "",
    };
    if !which.is_empty() {
        return Err(format!(
            "{which} out of a cache, so one without the bug says nothing of the finding."
        ));
    }
    let place = plan.was.as_ref().map(sign_ins::place_of);
    let went_as = (result, &plan.attack.sign_in, place);
    if let (Outcome::SignedOut, Some(name), Some(Ok(place))) = went_as {
        if let Some(newer) = sign_ins::newer_one(state, session, name, &place).await {
            says = format!("{says}. {newer}");
        }
    }
    // Only who reads the finding knows whether it is about the one that it had.
    let had = plan
        .was
        .as_ref()
        .map(|it| sign_ins::who(&it.request.headers));
    let is_newer = known.sign_in.is_none()
        && had.is_some_and(|had| !sign_ins::who(&plan.attack.request.headers).is_subset(&had));
    if is_newer && result != Outcome::SignedOut {
        says += ", with a newer token";
    }
    Ok(Checked {
        at: Utc::now(),
        result,
        says,
        sent: count.load(Ordering::Relaxed),
        reproduced,
        each_time: reproduced == plan.times,
        sign_in: plan.attack.sign_in.clone(),
        attack_id,
        control_id: control.map(|(record, _)| record.id),
    })
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/findings/:id/retest", post(retest))
}

#[derive(Deserialize)]
struct Retest {
    #[serde(default)]
    session_id: Option<Uuid>,
    /// The person has confirmed that a request that can change something goes
    /// out once more.
    #[serde(default)]
    once: bool,
}

async fn retest(
    State(state): State<Arc<AppState>>,
    allowed: Allowed,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(query): Query<Retest>,
) -> Response {
    match retested(&state, &allowed, &headers, id, query).await {
        Ok(checked) => Json(checked).into_response(),
        Err(response) => response,
    }
}

async fn retested(
    state: &Arc<AppState>,
    allowed: &Allowed,
    headers: &HeaderMap,
    id: Uuid,
    query: Retest,
) -> Result<Checked, Response> {
    let refuse = |why: String| (StatusCode::CONFLICT, why).into_response();
    // Before anything goes out. `sniper-cli` tells the two by the status.
    let not_sent = |why: String| (StatusCode::UNPROCESSABLE_ENTITY, why).into_response();
    let session = resolve_session_for_optional_id(state, query.session_id).await?;
    let session_owner = begin_session_proxy_operation(state, &session, None, None).await?;
    // It can have ended while the session was waited for. Without its run a call
    // of the agent would count as one of the person.
    let agent = match agent_token(headers) {
        Some(token) => {
            let run = state.agents.run_of(token);
            let (_, kind) = run.ok_or_else(|| not_sent("This agent run has ended.".into()))?;
            Some((token.to_string(), kind.name()))
        }
        None => None,
    };
    let plan = Plan::of(state, &session, id).await.map_err(not_sent)?;
    is_as_allowed(allowed, || plan.reads()).map_err(not_sent)?;
    // What is hidden since then would make each bug look repaired.
    let known = plan.finding.check.as_ref().expect("a plan has a check");
    let is_shown = match &plan.was {
        Some(captured) => known.is_shown_by(state, &session, captured).await,
        None => false,
    };
    if !is_shown {
        let why = "The captured answer does not show this any more, so a retest says nothing. \
                   Nothing was sent.";
        return Err(not_sent(why.to_string()));
    }
    let confirmed = agent.is_none() && query.once;
    if let Some(why) = plan.refuses(agent.is_some()).filter(|_| !confirmed) {
        return Err(not_sent(why));
    }
    // It outlives its caller, as a run of a sequence does: a request that the
    // server has got would otherwise be written down nowhere, and be sent again.
    let waits = Arc::new(());
    let caller = Arc::downgrade(&waits);
    let state = state.clone();
    let checked = tokio::spawn(async move {
        let agent = agent.as_ref().map(|(token, name)| (&**token, *name));
        let checked = check(&state, &session, &plan, agent, &caller);
        let checked = checked.await.map_err(refuse)?;
        // A move of the proxy holds the session until its work has ended.
        drop(session_owner);
        let _operation_guard = guard_session_write_operation(&state, &session, false).await?;
        let kept = session.scanner.set_checked(&plan.finding, checked.clone());
        if !kept.await {
            return Err(refuse("This finding is gone.".into()));
        }
        session.schedule_state_persist();
        Ok(checked)
    });
    checked.await.unwrap_or_else(|_| {
        let why = "The check broke off. Look at HTTP before it is sent again.";
        Err((StatusCode::INTERNAL_SERVER_ERROR, why).into_response())
    })
}
