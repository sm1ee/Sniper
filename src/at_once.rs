//! Several requests that arrive at the same moment.
//!
//! What a server does twice, when two requests meet between its look and its
//! write, shows only when they are there together. So each goes out but for its
//! end, and the ends go when all the others are there: over HTTP/2 the last
//! frame of each stream in one write, over HTTP/1.1 the last byte of each
//! connection. Everything else is Replay's: its checks, its connections, its
//! rows (`send_replay_at_once` in src/proxy.rs). `Holding` keeps the ends back,
//! and `Moment` knows when.

use std::{
    collections::VecDeque,
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
    task::{Context, Waker},
    time::Duration,
};

use axum::{
    extract::State as Shared,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::stream::{FuturesUnordered, StreamExt};
use reqwest::{Client, Holds, HoldsEach};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::{
    access::Going,
    agent::Step,
    api,
    event_log::{count_of, requests_sent, EventLevel},
    model::{EditableRequest, RequestTargetOverride},
    proxy::{self, SentFrom},
    session::SessionContext,
    state::AppState,
};

/// More are no test of a race any more, but a load on the server.
pub const MOST: usize = 50;
/// The end of a request waits this long for the others. A server gives up on a
/// request that does not end.
const READY: Duration = Duration::from_secs(10);
/// What a server has not read by its answer has this long to go.
const REST: Duration = Duration::from_secs(1);

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const RST_STREAM: u8 = 3;
const SETTINGS: u8 = 4;
const END_STREAM: u8 = 1;
/// What a client says first over HTTP/2, before its frames.
const PREFACE: usize = 24;

/// How the ends of the requests to one server were kept back.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Http1,
    /// Streams of one connection, and how many the server lets be open.
    Http2 {
        most: usize,
    },
}

/// Requests that can share a connection.
#[derive(Default)]
struct Lane {
    way: Option<Way>,
    /// Each with the host that its request names, the one of the first request
    /// first. A client that goes closes its connection, and the end of what
    /// that carries may still be to come: they stay until all is over.
    clients: Vec<(String, Client)>,
}

#[derive(Clone, Default)]
struct Slot {
    lane: usize,
    /// All of it but its end has gone.
    held: bool,
    ended: bool,
}

#[derive(Default)]
struct Now {
    /// The ends may go.
    open: bool,
    /// Nobody waits for the answers any more.
    over: bool,
    waits: Vec<Waker>,
    /// How many connections still have something of a request to send.
    sending: usize,
    lanes: Vec<Lane>,
    slots: Vec<Slot>,
}

#[derive(Default)]
struct Moment {
    now: Mutex<Now>,
    changed: Notify,
}

impl Moment {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn wake(now: &mut Now) {
        now.waits.drain(..).for_each(Waker::wake);
    }
}

/// Ends the connections with the wait for them, however that goes.
struct Over(Arc<Moment>);

impl Drop for Over {
    fn drop(&mut self) {
        let mut now = self.0.now();
        now.over = true;
        Moment::wake(&mut now);
        // A connection that goes with its client locks this too.
        let lanes = std::mem::take(&mut now.lanes);
        drop(now);
        drop(lanes);
    }
}

/// One of the requests, as the send of it knows it.
pub(crate) struct Place {
    moment: Arc<Moment>,
    lane: usize,
    slot: usize,
}

impl Place {
    /// The connection that is there already, for a request that HTTP/2 can say
    /// and that names the same `host`: a rule may have given this one another,
    /// and a client is made for the server and what is named to it.
    pub(crate) fn client(&self, host: &str) -> Option<Client> {
        let now = self.moment.now();
        let lane = now.lanes.get(self.lane)?;
        let shares = matches!(lane.way, Some(Way::Http2 { .. }));
        let (of, client) = lane.clients.first().filter(|_| shares)?;
        (of == host).then(|| client.clone())
    }

    pub(crate) fn has(&self, host: &str, client: &Client) {
        if let Some(lane) = self.moment.now().lanes.get_mut(self.lane) {
            lane.clients.push((host.to_string(), client.clone()));
        }
    }

    /// Keeps back the end of what its connection carries. `http1` is how long
    /// the request is over HTTP/1, and None when it is to go over HTTP/2.
    pub(crate) fn holds(&self, http1: Option<usize>) -> HoldsEach {
        let (moment, lane, slot) = (Arc::clone(&self.moment), self.lane, self.slot);
        let connected = AtomicBool::new(false);
        Arc::new(move |chose_http2| {
            let left = http1.filter(|_| !chose_http2);
            // A client that several share for HTTP/2 has the bytes of the first
            // one for HTTP/1, and must not send them for another.
            let refused = connected.swap(true, Ordering::Relaxed) && left.is_some();
            if let (Some(lane), Some(_)) = (moment.now().lanes.get_mut(lane), left) {
                lane.way.get_or_insert(Way::Http1);
            }
            moment.changed.notify_one();
            Box::new(Holding {
                moment: Arc::clone(&moment),
                lane,
                slot,
                refused,
                left,
                greeting: PREFACE,
                frame: Vec::new(),
                ends: Vec::new(),
                unsaid: 0,
                sending: false,
                first: Some(Vec::new()),
            })
        })
    }
}

/// Keeps back the end of each request on one connection.
struct Holding {
    moment: Arc<Moment>,
    lane: usize,
    slot: usize,
    refused: bool,
    /// Of an HTTP/1 request: how much is still to come. None over HTTP/2.
    left: Option<usize>,
    /// Over HTTP/2: how much of the preface is still to come, the frame that
    /// has not come whole, and the first frame of the server.
    greeting: usize,
    frame: Vec<u8>,
    first: Option<Vec<u8>>,
    /// The ends, by their stream.
    ends: Vec<([u8; 4], Vec<u8>)>,
    /// Ends whose beginnings are not on the wire yet.
    unsaid: usize,
    /// Whether it is one of those that `Now::sending` counts.
    sending: bool,
}

impl Drop for Holding {
    fn drop(&mut self) {
        self.count(false);
    }
}

impl Holds for Holding {
    fn poll_out(
        &mut self,
        cx: &mut Context<'_>,
        written: &[u8],
        out: &mut Vec<u8>,
    ) -> io::Result<()> {
        let mut now = self.moment.now();
        if now.over || self.refused {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        if now.open {
            drop(now);
            let before = out.len();
            self.ends.drain(..).for_each(|(_, end)| out.extend(end));
            out.append(&mut self.frame);
            out.extend_from_slice(written);
            if let Some(left) = &mut self.left {
                *left = left.saturating_sub(out.len() - before);
            }
            return Ok(());
        }
        if !now.waits.iter().any(|waker| waker.will_wake(cx.waker())) {
            now.waits.push(cx.waker().clone());
        }
        drop(now);
        match &mut self.left {
            Some(left) => {
                let goes = written.len().min(left.saturating_sub(1));
                let (goes, end) = written.split_at(goes);
                out.extend_from_slice(goes);
                *left -= goes.len();
                if !end.is_empty() {
                    self.ends.push(([0; 4], end.to_vec()));
                    self.unsaid += 1;
                }
            }
            None => self.frames(written, out),
        }
        if self.has_more() {
            self.count(true);
        }
        Ok(())
    }

    fn went(&mut self) {
        if !self.has_more() {
            self.count(false);
        }
        let ends = std::mem::take(&mut self.unsaid);
        if ends == 0 {
            return;
        }
        let mut now = self.moment.now();
        if self.left.is_some() {
            now.slots[self.slot].held = true;
        } else {
            let waits = |slot: &&mut Slot| slot.lane == self.lane && !slot.held && !slot.ended;
            let slots = now.slots.iter_mut().filter(waits);
            slots.take(ends).for_each(|slot| slot.held = true);
        }
        drop(now);
        self.moment.changed.notify_one();
    }

    /// Reads how many streams the server lets be open: it says so first.
    fn came(&mut self, read: &[u8]) {
        let Some(first) = self.first.as_mut().filter(|_| self.left.is_none()) else {
            return;
        };
        first.extend_from_slice(read);
        let Some(length) = frame_length(first).filter(|length| first.len() >= *length) else {
            return;
        };
        let mut most = MOST;
        if first[3] == SETTINGS {
            for setting in first[9..length].chunks_exact(6) {
                if let [0, 3, value @ ..] = setting {
                    let value = u32::from_be_bytes(value.try_into().unwrap_or_default());
                    most = most.min(value as usize);
                }
            }
        }
        self.first = None;
        if let Some(lane) = self.moment.now().lanes.get_mut(self.lane) {
            lane.way.get_or_insert(Way::Http2 { most });
        }
        self.moment.changed.notify_one();
    }
}

/// How long an HTTP/2 frame is with its head, once that is there.
fn frame_length(bytes: &[u8]) -> Option<usize> {
    let head = bytes.get(..9)?;
    Some(9 + u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize)
}

impl Holding {
    fn has_more(&self) -> bool {
        self.left.map_or(!self.ends.is_empty(), |left| left > 0)
    }

    fn count(&mut self, sending: bool) {
        if std::mem::replace(&mut self.sending, sending) == sending {
            return;
        }
        let mut now = self.moment.now();
        match sending {
            true => now.sending += 1,
            false => now.sending -= 1,
        }
        drop(now);
        self.moment.changed.notify_one();
    }

    /// Lets frames through but for the end of each stream: the last byte of a
    /// body, or where there is none an empty DATA frame in place of the mark on
    /// the headers. The h2 crate never pads a frame.
    fn frames(&mut self, written: &[u8], out: &mut Vec<u8>) {
        let (greeting, written) = written.split_at(self.greeting.min(written.len()));
        self.greeting -= greeting.len();
        out.extend_from_slice(greeting);
        self.frame.extend_from_slice(written);
        while let Some(length) = frame_length(&self.frame).filter(|it| self.frame.len() >= *it) {
            let mut frame: Vec<u8> = self.frame.drain(..length).collect();
            let kind = frame[3];
            let stream = [frame[5], frame[6], frame[7], frame[8]];
            if kind == RST_STREAM {
                self.ends.retain(|(of, _)| *of != stream);
            }
            if matches!(kind, DATA | HEADERS) && frame[4] & END_STREAM != 0 {
                frame[4] &= !END_STREAM;
                let last = (kind == DATA && length > 9).then(|| frame.pop()).flatten();
                let mut end = vec![0, 0, last.is_some() as u8, DATA, END_STREAM];
                end.extend(stream);
                end.extend(last);
                self.ends.push((stream, end));
                self.unsaid += 1;
                let size = (frame.len() - 9) as u32;
                frame[..3].copy_from_slice(&size.to_be_bytes()[1..]);
                if kind == DATA && size == 0 {
                    continue;
                }
            }
            out.append(&mut frame);
        }
    }
}

/// A request to be sent with the others.
#[derive(Clone, Debug, Deserialize)]
pub struct AtOnceRequest {
    pub request: EditableRequest,
    pub target: Option<RequestTargetOverride>,
    pub source_transaction_id: Option<Uuid>,
    pub http_version: Option<String>,
    /// As in a send of Replay.
    #[serde(default)]
    pub unspaced: Vec<usize>,
}

impl AtOnceRequest {
    /// Whether Replay can send it.
    pub(crate) fn check(&self) -> Result<(), String> {
        api::normalize_replay_http_version(self.http_version.as_deref())?;
        if let Some(target) = &self.target {
            api::validate_request_target_override_for_request(&self.request, target)?;
        }
        api::validate_runnable_editable_request(&self.request)
    }
}

#[derive(Debug, Deserialize)]
pub struct AtOncePayload {
    pub session_id: Uuid,
    pub requests: Vec<AtOnceRequest>,
    /// How often one request goes out.
    #[serde(default = "one")]
    pub copies: usize,
}

fn one() -> usize {
    1
}

impl AtOncePayload {
    /// All that goes out. The error is for who asked.
    pub(crate) fn sends(&self) -> Result<Vec<AtOnceRequest>, String> {
        if self.copies != 1 && self.requests.len() != 1 {
            return Err("Only one request goes out more than once.".to_string());
        }
        let count = self.requests.len().saturating_mul(self.copies);
        if !(2..=MOST).contains(&count) {
            return Err(format!("Send 2 to {MOST} requests at once."));
        }
        for sent in &self.requests {
            sent.check()?;
        }
        let all = self.requests.iter().cycle().take(count);
        Ok(all.cloned().collect())
    }
}

/// The answers that are alike.
#[derive(Debug, Serialize)]
pub struct AnswerKind {
    /// None when no answer came, and `error` has why for the first of them.
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub count: usize,
    /// Their rows in History.
    pub transaction_ids: Vec<Uuid>,
}

#[derive(Debug, Serialize)]
pub struct SentAtOnce {
    pub session_id: Uuid,
    pub asked: usize,
    /// How many ends went in the same moment.
    pub together: usize,
    /// How many were answered before their end went: the server did not wait
    /// for it, so these met nobody.
    pub answered_early: usize,
    /// "HTTP/2" and "HTTP/1.1", as they were used.
    pub over: Vec<&'static str>,
    /// How many requests the server takes at a time on one connection, when
    /// that is why some were not sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_takes: Option<usize>,
    /// How many did not go out: over what the server takes, or behind a first
    /// one that got no connection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_sent: Option<usize>,
    /// How many had no answer yet when the person stopped it. Before the ends
    /// went, `together` is 0 and the server has none of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<usize>,
    /// The most frequent first.
    pub answers: Vec<AnswerKind>,
}

impl SentAtOnce {
    /// One of the rows, if there is any.
    fn row(&self) -> Option<Uuid> {
        let rows = self.answers.iter().flat_map(|kind| &kind.transaction_ids);
        rows.copied().next()
    }
}

type Ended = (
    usize,
    Result<crate::model::TransactionRecord, proxy::ReplaySendError>,
);

/// Sends them all, and comes back with their answers, or once the person stopped
/// it with those that came. Dropping it closes every connection.
pub(crate) async fn send(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    sends: Vec<AtOnceRequest>,
    by_agent: bool,
    going: &Going,
) -> SentAtOnce {
    let asked = sends.len();
    let mut lanes: Vec<(AtOnceRequest, VecDeque<usize>)> = Vec::new();
    let mut slots = Vec::new();
    for (at, sent) in sends.iter().enumerate() {
        let lane = lanes
            .iter()
            .position(|(one, _)| shares_connection(one, sent));
        let lane = lane.unwrap_or_else(|| {
            lanes.push((sent.clone(), VecDeque::new()));
            lanes.len() - 1
        });
        lanes[lane].1.push_back(at);
        slots.push(Slot {
            lane,
            ..Slot::default()
        });
    }
    let moment = Arc::new(Moment::default());
    {
        let mut now = moment.now();
        now.lanes.resize_with(lanes.len(), Lane::default);
        now.slots = vec![
            Slot {
                ended: true,
                ..Slot::default()
            };
            asked
        ];
    }
    let _over = Over(Arc::clone(&moment));
    let sends = &sends;
    let begin = |slot: usize| {
        // Until now it was none that the others wait for.
        moment.now().slots[slot] = slots[slot].clone();
        let place = Place {
            moment: Arc::clone(&moment),
            lane: slots[slot].lane,
            slot,
        };
        async move {
            let sent = sends[slot].clone();
            let from = SentFrom::AtOnce { by_agent };
            let sent = proxy::send_replay_at_once(
                Arc::clone(state),
                Arc::clone(session),
                sent.request,
                sent.target,
                sent.source_transaction_id,
                sent.http_version,
                from,
                Some(&place),
                &sent.unspaced,
            );
            (slot, sent.await)
        }
    };
    // The first request to a server says how the others go: it has the
    // connection, and the server's word on how many that takes.
    let mut running = FuturesUnordered::new();
    for (_, waiting) in &mut lanes {
        running.extend(waiting.pop_front().map(begin));
    }
    let mut server_takes = None;
    let mut ended: Vec<Ended> = Vec::new();
    let stop = going.stopped();
    tokio::pin!(stop);
    let mut is_stopped = false;
    let too_long = tokio::time::sleep(READY);
    tokio::pin!(too_long);
    loop {
        for (at, (_, waiting)) in lanes.iter_mut().enumerate() {
            let (way, idle) = {
                let now = moment.now();
                let mut slots = now.slots.iter().zip(&slots);
                let idle = slots.all(|(now, slot)| slot.lane != at || now.ended);
                (now.lanes[at].way, idle)
            };
            match way {
                Some(Way::Http2 { most }) if most <= waiting.len() => {
                    waiting.truncate(most.saturating_sub(1));
                    server_takes = Some(most);
                }
                Some(_) => {}
                // It did not come to a connection, and nor would the others.
                None if idle => waiting.clear(),
                None => continue,
            }
            running.extend(waiting.drain(..).map(begin));
        }
        let waits = lanes.iter().any(|(_, waiting)| !waiting.is_empty());
        if !waits
            && moment
                .now()
                .slots
                .iter()
                .all(|slot| slot.held || slot.ended)
        {
            break;
        }
        tokio::select! {
            Some(end) = running.next() => {
                moment.now().slots[end.0].ended = true;
                ended.push(end);
                going.has_sent_one();
            }
            () = moment.changed.notified() => {}
            () = &mut too_long => break,
            () = &mut stop => {
                is_stopped = true;
                break;
            }
        }
    }
    let (together, over) = {
        let mut now = moment.now();
        now.open = !is_stopped;
        Moment::wake(&mut now);
        let held = now.slots.iter();
        let held = held.filter(|slot| now.open && slot.held && !slot.ended);
        let ways = |http2| {
            now.lanes.iter().any(|lane| {
                lane.way
                    .is_some_and(|way| matches!(way, Way::Http2 { .. }) == http2)
            })
        };
        let over = [(true, "HTTP/2"), (false, "HTTP/1.1")].into_iter();
        let over = over.filter(|(http2, _)| ways(*http2)).map(|(_, name)| name);
        (held.count(), over.collect::<Vec<_>>())
    };
    let answered_early = ended.iter().filter(|(_, end)| end.is_ok()).count();
    while !is_stopped {
        tokio::select! {
            end = running.next() => {
                let Some(end) = end else { break };
                ended.push(end);
                going.has_sent_one();
            }
            () = &mut stop => is_stopped = true,
        }
    }
    // A server can answer and read on. What it has not got yet goes with the
    // connections, and with the last answer there is nothing else to wait for.
    let rest = async {
        while moment.now().sending > 0 {
            moment.changed.notified().await;
        }
    };
    if !is_stopped {
        let _ = tokio::time::timeout(REST, rest).await;
    }
    ended.sort_by_key(|(at, _)| *at);
    // A row has the host that its request went to.
    let row = ended.iter().find_map(|(_, end)| match end {
        Ok(record) => Some(record),
        Err(error) => error.record(),
    });
    let (first, to) = (&sends[0].request, &sends[0].target);
    let mut what = match row {
        Some(row) => proxy::request_for_the_log(&row.method, &row.host, &row.path),
        None => proxy::request_for_the_log(&first.method, &first.host, &first.path),
    };
    let differs = |sent: &AtOnceRequest| sent.request != *first || sent.target != *to;
    if sends.iter().any(differs) {
        what += &format!(" and {}", count_of(asked - 1, "other"));
    }
    let some = |count: usize| Some(count).filter(|count| *count > 0);
    let not_sent = some(asked - ended.len() - running.len());
    let stopped = some(running.len());
    let answers = kinds(ended);
    let sent = SentAtOnce {
        session_id: session.id(),
        asked,
        together,
        answered_early,
        over,
        server_takes,
        not_sent,
        stopped,
        answers,
    };
    log(session, &what, &sent).await;
    sent
}

/// Whether one connection may carry both.
fn shares_connection(one: &AtOnceRequest, other: &AtOnceRequest) -> bool {
    let to = |sent: &AtOnceRequest| {
        let request = &sent.request;
        let target = sent.target.as_ref();
        (
            (request.scheme.clone(), request.host.clone()),
            target.map(|it| (it.scheme.clone(), it.host.clone(), it.port.clone())),
            sent.http_version.clone(),
            crate::as_written::is_for_http1(request, &sent.unspaced),
        )
    };
    to(one) == to(other)
}

fn kinds(ended: Vec<Ended>) -> Vec<AnswerKind> {
    let mut kinds: Vec<AnswerKind> = Vec::new();
    for (_, end) in ended {
        let (status, error, id) = match end {
            Ok(record) => (record.status, None, Some(record.id)),
            Err(error) => (
                None,
                Some(error.to_string()),
                error.record().map(|row| row.id),
            ),
        };
        let at = kinds.iter().position(|kind| kind.status == status);
        let at = at.unwrap_or_else(|| {
            kinds.push(AnswerKind {
                status,
                error,
                count: 0,
                transaction_ids: Vec::new(),
            });
            kinds.len() - 1
        });
        kinds[at].count += 1;
        kinds[at].transaction_ids.extend(id);
    }
    kinds.sort_by_key(|kind| std::cmp::Reverse(kind.count));
    kinds
}

/// One line for them all.
async fn log(session: &SessionContext, what: &str, sent: &SentAtOnce) {
    let answers: Vec<_> = sent
        .answers
        .iter()
        .map(|kind| match kind.status {
            Some(status) => format!("{} × {status}", kind.count),
            None => format!("{} × no answer", kind.count),
        })
        .chain(sent.not_sent.map(|count| format!("{count} not sent")))
        .chain(sent.stopped.map(|count| format!("{count} stopped")))
        .collect();
    let message = format!(
        "{} at the same moment, {what}: {}",
        requests_sent(sent.together, 0, sent.asked),
        answers.join(", ")
    );
    let title = "Send at once";
    let log = &session.event_log;
    match sent.row() {
        Some(row) => {
            let about = ("history", row);
            log.push_about(EventLevel::Info, "replay", title, message, about)
                .await
        }
        None => log.push(EventLevel::Info, "replay", title, message).await,
    };
}

pub async fn start(
    Shared(state): Shared<Arc<AppState>>,
    headers: HeaderMap,
    Json(asked): Json<AtOncePayload>,
) -> Response {
    let sends = match asked.sends() {
        Ok(sends) => sends,
        Err(why) => return (StatusCode::BAD_REQUEST, why).into_response(),
    };
    let session = match state.session_context_for_id(asked.session_id).await {
        Ok(session) => session,
        Err(error) => return (StatusCode::NOT_FOUND, error.to_string()).into_response(),
    };
    let owner = api::begin_session_proxy_operation(&state, &session, None, None).await;
    let _owner = match owner {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    let going = match Going::begin(&state, &headers) {
        Ok(going) => going,
        Err(response) => return response,
    };
    let by_agent = crate::agent::is_from_agent(&headers);
    let sent = send(&state, &session, sends, by_agent, &going).await;
    if let Some(token) = api::agent_token(&headers) {
        tell(&state, token, &asked.requests, &sent);
    }
    Json(sent).into_response()
}

/// Says in the panel of the agent how many of its requests went.
pub(crate) fn tell(state: &AppState, token: &str, requests: &[AtOnceRequest], sent: &SentAtOnce) {
    let to = crate::agent::acts::origins(requests);
    let went = requests_sent(sent.together, 0, sent.asked);
    let step = Step {
        text: format!("{went} at the same moment to {to}"),
        record_id: sent.row(),
        screen: Some("replay".to_string()),
        ..Step::default()
    };
    state.agents.step(token, step);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(kind: u8, flags: u8, stream: u8, says: &[u8]) -> Vec<u8> {
        let head = [0, 0, says.len() as u8, kind, flags, 0, 0, 0, stream];
        [&head, says].concat()
    }

    /// Two streams in pieces of any size: all but their ends goes, and then
    /// the ends alone.
    #[test]
    fn the_end_of_each_stream_is_kept_back() {
        let written = [
            &b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"[..],
            &frame(SETTINGS, 0, 0, b"......"),
            &frame(HEADERS, 4 | END_STREAM, 1, b"get"),
            &frame(HEADERS, 4, 3, b"post"),
            &frame(DATA, 0, 3, b"bo"),
            &frame(DATA, END_STREAM, 3, b"dy"),
            &frame(HEADERS, 4, 5, b"post"),
            &frame(DATA, END_STREAM, 5, b""),
            &frame(HEADERS, 4 | END_STREAM, 7, b"left"),
            &frame(RST_STREAM, 0, 7, b"\0\0\0\x08"),
        ]
        .concat();
        let goes = [
            &written[..PREFACE + 15],
            &frame(HEADERS, 4, 1, b"get"),
            &frame(HEADERS, 4, 3, b"post"),
            &frame(DATA, 0, 3, b"bo"),
            &frame(DATA, 0, 3, b"d"),
            &frame(HEADERS, 4, 5, b"post"),
            &frame(HEADERS, 4, 7, b"left"),
            &frame(RST_STREAM, 0, 7, b"\0\0\0\x08"),
        ]
        .concat();
        let ends = [
            frame(DATA, END_STREAM, 1, b""),
            frame(DATA, END_STREAM, 3, b"y"),
            frame(DATA, END_STREAM, 5, b""),
        ]
        .concat();
        for size in [1, 7, 30, written.len()] {
            let moment = Arc::new(Moment::default());
            moment.now().lanes.push(Lane::default());
            moment.now().slots = vec![Slot::default(); 4];
            let place = Place {
                moment: Arc::clone(&moment),
                lane: 0,
                slot: 0,
            };
            let mut holding = place.holds(None)(true);
            let cx = &mut Context::from_waker(Waker::noop());
            let mut out = Vec::new();
            for piece in written.chunks(size) {
                holding.poll_out(cx, piece, &mut out).unwrap();
            }
            assert_eq!(out, goes, "{size}");
            assert!(moment.now().slots.iter().all(|slot| !slot.held));
            holding.went();
            assert!(moment.now().slots.iter().all(|slot| slot.held));
            out.clear();
            moment.now().open = true;
            holding.poll_out(cx, b"more", &mut out).unwrap();
            assert_eq!(out, [&ends[..], b"more"].concat(), "{size}");

            // The server's word on how many streams it takes.
            for piece in frame(SETTINGS, 0, 0, b"\0\x04\0\0\0\x09\0\x03\0\0\0\x05").chunks(size) {
                holding.came(piece);
            }
            assert_eq!(moment.now().lanes[0].way, Some(Way::Http2 { most: 5 }));
            moment.now().over = true;
            assert!(holding.poll_out(cx, b"", &mut out).is_err());
        }
    }

    /// A client that several share knows the bytes of the first one alone.
    #[test]
    fn a_second_http1_connection_of_one_client_carries_nothing() {
        let moment = Arc::new(Moment::default());
        moment.now().lanes.push(Lane::default());
        moment.now().slots = vec![Slot::default()];
        let place = Place {
            moment: Arc::clone(&moment),
            lane: 0,
            slot: 0,
        };
        let holds = place.holds(Some(4));
        let cx = &mut Context::from_waker(Waker::noop());
        let mut out = Vec::new();
        let mut first = holds(false);
        first.poll_out(cx, b"ab", &mut out).unwrap();
        first.poll_out(cx, b"cd", &mut out).unwrap();
        assert_eq!(out, b"abc");
        assert!(holds(false).poll_out(cx, b"abcd", &mut out).is_err());
        moment.now().open = true;
        first.poll_out(cx, b"", &mut out).unwrap();
        assert_eq!(out, b"abcd");
    }
}
