//! Send at once with a look: what a GET shows before the requests and after
//! them. A coupon may count twenty times, and a like that counts once is right,
//! though both answer 200 to each. How often is right only the person knows, so
//! this says what changed and gives no verdict.

use super::*;
use crate::{
    agent::acts::Allowed,
    at_once::{self, AtOncePayload, SentAtOnce},
    model::AT_ONCE_LOOK_NOTE,
};

/// Two looks before and one after.
const LOOKS: usize = 3;
/// Changes that the sentence names, and how much of each value.
const MOST_SAID: usize = 3;
const LONGEST_SAID: usize = 60;

#[derive(Debug, Deserialize)]
pub struct LookAtOnce {
    #[serde(flatten)]
    pub sends: AtOncePayload,
    /// The GET of History to look at, by its id or its number.
    #[serde(default)]
    pub look: Option<String>,
    /// Says what it can look at, and sends nothing.
    #[serde(default)]
    pub preview: bool,
}

pub(crate) struct Plan {
    pub place: String,
    pub look: Look,
    pub sends: Vec<AtOnceRequest>,
}

impl Plan {
    /// As that of Check change.
    pub(crate) fn reads(&self) -> Value {
        serde_json::json!((
            &self.place,
            &self.look.path,
            &self.look.operation,
            &self.look.owner
        ))
    }
}

impl LookAtOnce {
    /// Where the first request goes: what is looked at is there too.
    fn place(&self) -> Result<String, String> {
        let first = self.sends.requests.first();
        let first = first.ok_or("There is no request to send.")?;
        sign_ins::place(&first.request, first.target.as_ref())
    }

    pub(crate) async fn plan(
        &self,
        session: &SessionContext,
        state: &AppState,
    ) -> Result<Plan, String> {
        let sends = self.sends.sends()?;
        let place = self.place()?;
        let look = self.look.as_deref();
        let look = look.ok_or("Name the request to look at.")?;
        let look = Look::named(session, state, &place, look).await?;
        Ok(Plan { place, look, sends })
    }

    /// What can be looked at: by the address the own requests of the account that
    /// sends these, and beside them its other ones and whatever the host has.
    async fn preview(
        &self,
        session: &SessionContext,
        state: &AppState,
        by_agent: bool,
    ) -> Result<Value, String> {
        let sends = self.sends.sends()?;
        let place = self.place()?;
        let writes = sends.iter().map(|sent| &sent.request);
        let writes = writes.filter(|it| !matches!(&*it.method, "GET" | "HEAD" | "OPTIONS"));
        let mut paths: Vec<_> = writes.map(|it| &*it.path).collect();
        paths.sort_unstable();
        paths.dedup();
        // Somebody else's wallet would show no transfer. Of what the agent typed
        // this would tell it that its guess is right.
        let (sign_ins, sent) = (&state.sign_ins, &sends[0].request.headers);
        let owner = sign_ins.owner(sent, &place);
        let is_own = |record: &TransactionRecord, look: &Look| {
            let is_named = owner.is_some() && look.owner == owner;
            by_agent || is_named || is_same_account(&record.request.headers, sent)
        };
        let (mut own, mut others) = (Vec::new(), Vec::new());
        for path in paths {
            own.extend(looks(session, sign_ins, &place, Some(path), is_own).await);
        }
        others.extend(looks(session, sign_ins, &place, None, is_own).await);
        others.extend(looks(session, sign_ins, &place, None, |_, _| true).await);
        let mut seen = HashSet::new();
        own.retain(|look| seen.insert(look.request));
        others.retain(|look| seen.insert(look.request));
        Ok(serde_json::json!({
            "preview": true,
            "session_id": session.id(),
            "host": place,
            "looks": own,
            "others": others,
            "asked": sends.len(),
            "planned": sends.len() + LOOKS,
        }))
    }
}

/// "10 of 10 gave 200. balance: 100 → -500."
fn says(sent: &SentAtOnce, seen: &Judged, look: &Look) -> String {
    let mut answers: Vec<_> = sent
        .answers
        .iter()
        .map(|kind| match kind.status {
            Some(status) => format!("gave {status}"),
            None => "got no answer".to_string(),
        })
        .zip(sent.answers.iter().map(|kind| kind.count))
        .enumerate()
        .map(|(at, (came, count))| match at {
            0 => format!("{count} of {} {came}", sent.asked),
            _ => format!("{count} {came}"),
        })
        .collect();
    answers.extend(sent.not_sent.map(|count| format!("{count} not sent")));
    let seen = what_changed(seen, look);
    format!("{}. {}.", answers.join(", "), seen.trim_end_matches('.'))
}

fn what_changed(seen: &Judged, look: &Look) -> String {
    match seen.verdict {
        Outcome::Unchanged if seen.changes.is_empty() => {
            let at = look.operation.as_ref().unwrap_or(&look.path);
            return format!("{at} shows no change");
        }
        Outcome::Changed | Outcome::Unchanged => {}
        _ => return format!("Unclear: {}", seen.why.as_deref().unwrap_or_default()),
    }
    // A number that went up or down says more than a line that came.
    let is_number =
        |value: &Option<String>| value.as_ref().is_some_and(|it| it.parse::<f64>().is_ok());
    let mut changes: Vec<_> = seen.changes.iter().collect();
    changes.sort_by_key(|it| match (&it.old, &it.new) {
        (Some(_), Some(_)) if is_number(&it.old) && is_number(&it.new) => {
            it.by_itself.is_some() as u8
        }
        (Some(_), Some(_)) => 2,
        _ => 3,
    });
    let said = changes.iter().take(MOST_SAID).map(|it| line(it));
    let said = said.collect::<Vec<_>>().join(", ");
    match changes.len().saturating_sub(MOST_SAID) + seen.more {
        0 => said,
        more => format!("{said} and {more} more"),
    }
}

/// Adds the numbers that change by themselves too: one that went further than it
/// does by itself has the requests in it, and any other is told where nothing
/// else is, as no change would be wrong.
fn with_moved(judged: Option<Judged>, moved: Vec<Moved>) -> Judged {
    // Two steps of 0.1 are not the same in a float.
    let went = |it: &Moved| (it.now - it.by_itself).abs() > 1e-6;
    let (further, steady): (Vec<_>, Vec<_>) = moved.into_iter().partition(went);
    let numbers = |these: Vec<Moved>| these.into_iter().map(|it| it.seen).collect::<Vec<_>>();
    match judged {
        Some(judged) if further.is_empty() || judged.verdict == Outcome::Changed => {
            let mut judged = judged;
            judged.changes.extend(numbers(further));
            judged
        }
        None if further.is_empty() => Judged {
            verdict: Outcome::Unchanged,
            ..Judged::changed(numbers(steady))
        },
        _ => Judged::changed(numbers(further)),
    }
}

/// As `changeLine` in web/check-change.js.
pub(super) fn line(change: &Seen) -> String {
    let Seen { at, old, new, .. } = change;
    let at = if at.is_empty() { "body" } else { at };
    let short = |value: &str| match value.char_indices().nth(LONGEST_SAID) {
        Some((end, _)) => format!("{}…", &value[..end]),
        None => value.to_string(),
    };
    match (old.as_deref(), new.as_deref()) {
        (Some(old), Some(new)) => {
            let by_itself = change.by_itself.iter();
            let by_itself = by_itself.map(|it| format!(", by itself {it} each time"));
            let by_itself: String = by_itself.collect();
            format!("{at}: {} → {}{by_itself}", short(old), short(new))
        }
        (Some(old), None) => format!("{at}: {} is gone", short(old)),
        (_, new) => format!("{at}: {} is new", short(new.unwrap_or_default())),
    }
}

/// Lists what it can look at, or sends the requests between the looks.
pub async fn check(
    State(state): State<Arc<AppState>>,
    allowed: Allowed,
    headers: HeaderMap,
    Json(asked): Json<LookAtOnce>,
) -> Response {
    match checked(state, &allowed, &headers, asked).await {
        Ok(answer) => Json(answer).into_response(),
        Err(response) => response,
    }
}

pub(super) async fn checked(
    state: Arc<AppState>,
    allowed: &Allowed,
    headers: &HeaderMap,
    asked: LookAtOnce,
) -> Result<Value, Response> {
    let refused = |why: String| (StatusCode::BAD_REQUEST, why).into_response();
    let session = state.session_context_for_id(asked.sends.session_id).await;
    let session = session.map_err(|error| session_load_error(error).into_response())?;
    let agent = agent_token(headers).map(str::to_string);
    if asked.preview {
        let preview = asked.preview(&session, &state, agent.is_some()).await;
        return preview.map_err(refused);
    }
    let plan = asked.plan(&session, &state).await.map_err(refused)?;
    let changed = |why: String| (StatusCode::CONFLICT, why).into_response();
    is_as_allowed(allowed, || plan.reads()).map_err(changed)?;
    let run = |sender| async move {
        let mut looking = Looking::at(&plan.look, &plan.place, sender).await?;
        let (sent, seen) = go(plan.sends, &mut looking).await;
        let mut answer = serde_json::json!(sent);
        if let (Some(sent), Some(token)) = (&sent, &agent) {
            at_once::tell(&looking.sender.state, token, &asked.sends.requests, sent);
        }
        let says = match &sent {
            Some(sent) => says(sent, &seen, &plan.look),
            None => seen.why.clone().unwrap_or_default(),
        };
        let says = [Some(says), looking.renewed.take()];
        let says: Vec<_> = says.into_iter().flatten().collect();
        answer["says"] = says.join(" ").into();
        answer["session_id"] = looking.sender.session.id().to_string().into();
        answer["look"] = serde_json::json!(seen);
        answer["look"]["sent"] = looking.rows();
        Ok(answer)
    };
    wait_for(state, session, headers, AT_ONCE_LOOK_NOTE, run).await
}

/// Nothing goes out at once unless both looks before it show the thing.
async fn go(sends: Vec<AtOnceRequest>, looking: &mut Looking) -> (Option<SentAtOnce>, Judged) {
    let before = match looking.before().await {
        Ok(before) => before,
        Err(why) => return (None, why),
    };
    let sender = &looking.sender;
    if let Some(why) = sender.is_over() {
        return (None, not_sent(&why));
    }
    let values: Vec<_> = sends
        .iter()
        .flat_map(|it| values_sent(&it.request))
        .collect();
    let wrote = sends.iter().flat_map(|it| forged::all_sent(&it.request));
    let wrote = wrote.map(|it| it.1).collect::<Vec<_>>().join("\n");
    let by_agent = sender.agent.is_some();
    let sent = at_once::send(&sender.state, &sender.session, sends, by_agent).await;
    let went = sent.answers.iter().map(|kind| kind.transaction_ids.len());
    let progress = &sender.going.progress.sent;
    progress.fetch_add(went.sum(), Ordering::Relaxed);
    // A queue can have done half of them by the last answer, and the amount is
    // what tells.
    tokio::time::sleep(LATER).await;
    let judge = move |looks: [&TransactionRecord; 3]| {
        let (judged, moved) = seen(looks, &values);
        with_moved(judged, moved)
    };
    looking.wrote = wrote;
    let seen = looking.after(&before, judge).await;
    (Some(sent), seen)
}

#[cfg(test)]
#[path = "at_once_tests.rs"]
mod tests;
