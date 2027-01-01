//! A finding that needs the requests before it. It has the run of a Sequence that
//! showed it, and is checked by one more run of that Sequence.

use std::collections::HashMap;

use super::*;
use crate::{
    agent::acts::as_run,
    sequence::{self, SequenceDefinition, SequenceRunRecord},
};

/// What a finding has of the Sequence whose run showed it. It is no `FindingCheck`:
/// a version that does not know it must not send the last request alone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FindingSteps {
    pub sequence_id: Uuid,
    /// Its name then.
    pub sequence: String,
    /// The step of the finding's own request.
    pub step_id: Uuid,
    /// The saved sign-in that this one came with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<String>,
    pub before: Vec<StepBefore>,
    /// All of it has to be in the answer of that step. Without any the finding is
    /// not checked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shows: Vec<Shows>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<Checked>,
}

/// A step that goes before, as it went out when the finding was made.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepBefore {
    pub step_id: Uuid,
    pub record_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<String>,
    /// The names of the values that were taken from its answer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub takes: Vec<String>,
}

impl FindingSteps {
    /// The steps of a finding that `row` shows, by the newest run that sent it
    /// behind another one. An error is a sentence for who adds it.
    pub(crate) async fn of(
        state: &AppState,
        session: &SessionContext,
        row: &TransactionRecord,
        shows: Option<&Vec<Shows>>,
    ) -> Result<Option<Self>, String> {
        let Some((run, at)) = session.sequence.newest_run_with(row.id).await else {
            return Ok(None);
        };
        let shows = shows.cloned().unwrap_or_default();
        if !shows.is_empty() {
            can_show(&shows)?;
            if !holds(state, session, &shows, row).await {
                return Err(NOT_SHOWN.into());
            }
        }
        let mut before = Vec::with_capacity(at);
        for result in &run.step_results[..at] {
            let Some(record_id) = result.transaction_id else {
                continue;
            };
            let its = session.store.get(record_id).await;
            let mut takes: Vec<_> = result.extracted.keys().cloned().collect();
            takes.sort();
            before.push(StepBefore {
                step_id: result.step_id,
                record_id,
                sign_in: its.and_then(|it| carried(state, &it)),
                takes,
            });
        }
        Ok(Some(Self {
            sequence_id: run.sequence_id,
            step_id: run.step_results[at].step_id,
            sequence: run.sequence_name,
            sign_in: carried(state, row),
            before,
            shows,
            last: None,
        }))
    }

    /// The requests of History that it is about, beside the finding's own.
    pub(crate) fn requests(&self) -> impl Iterator<Item = Uuid> + '_ {
        let sent = self.last.iter();
        let sent = sent.flat_map(|it| it.before.iter().chain([&it.attack_id]));
        self.before
            .iter()
            .map(|it| &it.record_id)
            .chain(sent)
            .copied()
    }
}

/// The Sequence as one check runs it.
pub(crate) struct Steps {
    /// Up to and with the step of the finding.
    pub(crate) definition: SequenceDefinition,
    /// The status that each step before was answered with when the finding was made.
    statuses: HashMap<Uuid, Option<u16>>,
}

impl Steps {
    /// Asked before anything goes out: whether the Sequence, as it is saved now, leads
    /// to the request `was` still.
    pub(super) async fn of(
        session: &SessionContext,
        steps: &FindingSteps,
        was: &TransactionRecord,
    ) -> Result<Self, String> {
        if steps.shows.is_empty() {
            return Err("This finding does not say what shows it.".into());
        }
        let name = &steps.sequence;
        let definition = session.sequence.get_definition(steps.sequence_id).await;
        let mut definition =
            definition.ok_or_else(|| format!("The sequence “{name}” of this finding is gone."))?;
        crate::api::validate_sequence_definition(&definition)?;
        let mut all = definition.steps.iter();
        let at = all.position(|it| it.id == steps.step_id).ok_or_else(|| {
            format!("The sequence “{name}” no longer has the step of this finding.")
        })?;
        let step = &definition.steps[at];
        if step.request.method != was.method {
            return Err(format!(
                "The step of this finding is another request now: {}, and it was {}.",
                step.request.method, was.method
            ));
        }
        for (index, step) in definition.steps[..=at].iter().enumerate() {
            // The rest of the definition says that it is a name and no text.
            if let Some(name) = sequence::unset_in(&definition, index) {
                return Err(format!(
                    "Step {} takes {{{{{name}}}}} from no step before it.",
                    index + 1
                ));
            }
            let request = as_run(&step.request);
            // What a response fills in is known once that has come.
            if request.host.contains("{{") {
                continue;
            }
            let target = step.target.as_ref();
            if index == at && sign_ins::place(&request, target)? != sign_ins::place_of(was)? {
                return Err("The step of this finding goes to another host now.".into());
            }
            let can_go = proxy::check_replay_hosts(session, &request, target).await;
            can_go.map_err(|why| format!("Step {}: {why}", index + 1))?;
        }
        let mut statuses = HashMap::new();
        for before in &steps.before {
            let row = session.store.get(before.record_id).await.ok_or(NO_ROW)?;
            statuses.insert(before.step_id, row.status);
        }
        definition.steps.truncate(at + 1);
        Ok(Self {
            definition,
            statuses,
        })
    }

    /// The first method that can change something.
    pub(super) fn changes(&self) -> Option<&str> {
        let mut methods = self.definition.steps.iter().map(|it| &*it.request.method);
        methods.find(|method| !is_safe(method))
    }

    /// Where each step goes, line by line.
    pub(super) fn lines(&self) -> String {
        let steps = self.definition.steps.iter().enumerate();
        let lines = steps.map(|(at, step)| format!("{}\n", acts::step_line(at, step)));
        lines.collect()
    }

    /// Why a run says nothing of the finding: it did not get to its last step, or a step
    /// before was answered in another way than then. Else the row of that step.
    fn row_of(&self, run: &SequenceRunRecord) -> Result<Uuid, String> {
        let results = &run.step_results;
        let row = results.last().and_then(|it| it.transaction_id);
        let Some(row) = row.filter(|_| results.len() == self.definition.steps.len()) else {
            let why = run.failure().unwrap_or_default();
            return Err(format!("The run ended at {why} {SAYS_NOTHING}"));
        };
        for (at, result) in results[..results.len() - 1].iter().enumerate() {
            // One that came into the Sequence since has none.
            let was = self.statuses.get(&result.step_id);
            if let Some(was) = was.filter(|was| **was != result.status) {
                let said = |it: Option<u16>| it.map_or("nothing".into(), |it| it.to_string());
                return Err(format!(
                    "Step {} was answered {}, and {} when the finding was made. {SAYS_NOTHING}",
                    at + 1,
                    said(result.status),
                    said(*was),
                ));
            }
        }
        Ok(row)
    }
}

const SAYS_NOTHING: &str = "This says nothing of the finding.";

/// Runs the Sequence once, and judges the answer of its last step. An error leaves what
/// was known. No control says that the rest of the app is as it was, so nothing here is
/// ever gone.
pub(super) async fn check(
    state: &Arc<AppState>,
    session: &Arc<SessionContext>,
    plan: &Plan,
    steps: &Steps,
    agent: Option<&str>,
    caller: sequence::Caller,
) -> Result<Checked, String> {
    let known = plan.finding.steps.as_ref().expect("it has its steps");
    let (its_state, its_session) = (state.clone(), session.clone());
    let definition = steps.definition.clone();
    let run = sequence::run_sequence(its_state, its_session, definition, agent, Some(caller));
    let run = run.await.map_err(|error| error.to_string())?;
    let (row, results) = (steps.row_of(&run)?, &run.step_results);
    let record = session.store.get(row).await.ok_or(NO_ROW)?;
    // It takes a value from this answer too, and one without the bug can lack that.
    if record.response.is_none() {
        let why = run.failure().unwrap_or_default();
        return Err(format!("The run ended at {why} {SAYS_NOTHING}"));
    }
    let shows = holds(state, session, &known.shows, &record).await;
    came_whole(&known.shows, shows, &record)?;
    let place = sign_ins::place_of(&record)?;
    if plan.was.as_ref().map(sign_ins::place_of) != Some(Ok(place)) {
        return Err(format!(
            "The last step went to another host. {SAYS_NOTHING}"
        ));
    }
    if let Some(why) = plan.says_nothing(&record, shows) {
        return Err(why);
    }
    let signed_out = plan.is_signed_out(&record);
    if !shows && !signed_out {
        not_out_of_a_cache(plan.was.as_ref(), &[&record])?;
        // One that somebody took out can be what the bug needs.
        let went = |it: &StepBefore| results.iter().any(|sent| sent.step_id == it.step_id);
        if let Some(at) = known.before.iter().position(|it| !went(it)) {
            return Err(format!(
                "The sequence no longer has step {} of this finding before it. {SAYS_NOTHING}",
                at + 1
            ));
        }
    }
    let status = record.status.map(|status| status.to_string());
    let first = agent.is_some() && known.last.is_none();
    let reproduced = usize::from(shows);
    let (result, says) = outcome(first, None, (reproduced, 1), status, false, signed_out);
    let sent = results.iter().filter_map(|it| it.transaction_id);
    let mut before: Vec<_> = sent.collect();
    let sent = before.len();
    before.pop();
    Ok(Checked {
        at: Utc::now(),
        result,
        says,
        sent,
        reproduced,
        each_time: shows,
        sign_in: carried(state, &record),
        attack_id: record.id,
        control_id: None,
        before,
    })
}

/// What the window asks before a finding is added.
#[derive(Deserialize)]
pub(super) struct Asked {
    #[serde(default)]
    session_id: Option<Uuid>,
    record_id: Uuid,
}

/// The Sequence that a finding of a request would have, and null for none.
pub(super) async fn of_a_row(
    State(state): State<Arc<AppState>>,
    Query(asked): Query<Asked>,
) -> Result<Response, Response> {
    let session = resolve_read_session_for_optional_id(&state, asked.session_id).await?;
    let run = session.sequence.newest_run_with(asked.record_id).await;
    let has = run
        .map(|(run, at)| serde_json::json!({ "sequence": run.sequence_name, "requests": at + 1 }));
    Ok(Json(has).into_response())
}
