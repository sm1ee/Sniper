// What a sequence run gave: each step leads to its request in HTTP, and a past
// run comes back into Results. In-memory replies only; nothing is sent.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const definition = (id, name = id) => ({ id, name, steps: [] });
const run = (id, step = {}) => ({
  id, sequence_id: "a", sequence_name: "Login <1>", status: "completed",
  step_results: [{ label: "GET /a", status: 200, duration_ms: 3, extracted: {}, transaction_id: "tx-1", ...step }],
});

function fixture({ definitions = [definition("a"), definition("b")] } = {}) {
  const nodes = new Map();
  const node = () => {
    const names = new Set();
    return {
      innerHTML: "", textContent: "", value: "", disabled: false, querySelectorAll: () => [], addEventListener() {},
      classList: { toggle: (n, on) => (on ? names.add(n) : names.delete(n)), contains: (n) => names.has(n) },
    };
  };
  const document = { getElementById: (id) => nodes.get(id) || nodes.set(id, node()).get(id) };
  const state = {
    activeSession: { id: "session-a" }, sequenceDefinitions: definitions, sequencePastRuns: [],
    selectedSequenceId: null, editingSequence: null, sequenceRunning: false, sequenceRunResult: null,
    sequenceDirty: false, sequenceDraftVersion: 0, sequenceSelectionGeneration: 0,
  };
  const replies = [];
  const c = loadFunctions([
    "renderSequencePanel", "renderSequenceRuns", "renderSequenceList", "openFirstSequence", "openLastSequenceRun", "showPastSequenceRun",
    "normalizeSequenceRunResult", "sequenceDisplayName", "sequenceNameInputValue", "syncSequenceRunButton",
    "sequenceExtractionGuidance", "bumpSequenceDraftVersion", "currentSequenceSessionId", "isCurrentSequenceSession",
    "sequenceSessionPath", "requireOkResponse", "escapeHtml",
  ], {
    document, state, formatTimestamp: String, jsonArray: (value) => (Array.isArray(value) ? value : []),
    readApiErrorMessage: async () => "gone",
    fetch: (url) => new Promise((resolve) => replies.push({ url, answer: (body) => resolve({ ok: true, json: async () => body }) })),
  });
  return { c, state, replies, html: (id) => document.getElementById(id).innerHTML };
}

test("a step's result leads to its request, and an unsent step does not", () => {
  const f = fixture();
  f.state.sequenceRunResult = run("run-1");
  f.c.renderSequenceRuns();
  assert.match(f.html("sequenceRunResultsBody"), /<tr class="history-row" data-transaction-id="tx-1">/);
  assert.match(f.html("sequenceRunResultsBody"), /<button type="button" class="seq-select">GET \/a<\/button>/);
  assert.equal(f.html("sequenceRunMeta"), "Login &lt;1&gt;", "a run of another sequence says which");
  f.state.selectedSequenceId = "a"; f.c.renderSequenceRuns();
  assert.equal(f.html("sequenceRunMeta"), "", "a run that completed has nothing to say");
  for (const [status, said] of [["failed", '<span class="sequence-run-failed">Failed</span>'], ["other", "Unknown"]]) {
    f.state.sequenceRunResult = { ...run("run-1"), status }; f.c.renderSequenceRuns();
    assert.equal(f.html("sequenceRunMeta"), said);
  }

  f.state.sequenceRunResult = run("run-2", { transaction_id: null, status: null, error: "Host <b> is missing" });
  f.c.renderSequenceRuns();
  assert.doesNotMatch(f.html("sequenceRunResultsBody"), /data-transaction-id|<button/);
  assert.match(f.html("sequenceRunResultsBody"), /<p class="sequence-step-error">Host &lt;b&gt; is missing<\/p>/);
});

test("what a step saved stands under its name", () => {
  const f = fixture();
  f.state.sequenceRunResult = run("run-1", { extracted: { sid: "x<y", token: "1" } });
  f.c.renderSequenceRuns();
  assert.match(f.html("sequenceRunResultsBody"), /<p class="sequence-step-values">sid = x&lt;y<\/p><p class="sequence-step-values">token = 1<\/p>/);
});

test("a past run comes back into Results", async () => {
  const f = fixture();
  f.state.sequencePastRuns = [{ id: "run-1", sequence_id: "gone", sequence_name: "Login", status: "failed", step_count: 1, started_at: "then" }];
  const shown = f.c.showPastSequenceRun("run-1");
  assert.equal(f.replies[0].url, "/api/sequence-runs/run-1?session_id=session-a");
  f.replies[0].answer(run("run-1"));
  await shown;
  assert.equal(f.state.sequenceRunResult.id, "run-1");
  assert.match(f.html("sequencePastRunsBody"), /<tr class="history-row selected" data-run-id="run-1">/);
  assert.match(f.html("sequencePastRunsBody"), /<td><span class="sequence-run-failed">Failed<\/span><\/td>/);
});

test("each past run says how it went, and one that failed stands out", () => {
  const f = fixture();
  f.state.sequencePastRuns = [{}, { status: "failed" }, { status: "failed", stopped: true }]
    .map((it, i) => ({ ...past(`run-${i}`, "a"), ...it }));
  f.c.renderSequenceRuns();
  assert.deepEqual([...f.html("sequencePastRunsBody").matchAll(/<td>([^<]*|<span[^]*?<\/span>)<\/td>/g)].map((it) => it[1]),
    ["Completed", '<span class="sequence-run-failed">Failed</span>', "Stopped"]);
});

test("a past run that arrives late does not replace what is shown now", async () => {
  for (const change of [
    (f) => { f.state.sequenceRunResult = run("new"); },
    (f) => { f.state.sequenceSelectionGeneration += 1; },
    (f) => { f.state.activeSession = { id: "session-b" }; },
  ]) {
    const f = fixture();
    const shown = f.c.showPastSequenceRun("run-1");
    change(f);
    const before = f.state.sequenceRunResult;
    f.replies[0].answer(run("run-1"));
    await shown;
    assert.equal(f.state.sequenceRunResult, before);
  }
  const f = fixture();
  const first = f.c.showPastSequenceRun("run-1");
  const second = f.c.showPastSequenceRun("run-2");
  f.replies[1].answer(run("run-2"));
  await second;
  f.replies[0].answer(run("run-1"));
  await first;
  assert.equal(f.state.sequenceRunResult.id, "run-2");
});

test("the first sequence is open when none was picked", () => {
  const f = fixture();
  f.c.openFirstSequence();
  assert.equal(f.state.selectedSequenceId, "a");
  assert.equal(f.state.editingSequence.id, "a");
  assert.notEqual(f.state.editingSequence, f.state.sequenceDefinitions[0]);

  f.state.selectedSequenceId = "b";
  f.state.editingSequence = definition("b");
  f.c.openFirstSequence();
  assert.equal(f.state.selectedSequenceId, "b");

  const empty = fixture({ definitions: [] });
  empty.c.openFirstSequence();
  assert.equal(empty.state.editingSequence, null);
});

const past = (id, sequence) => ({ id, sequence_id: sequence, sequence_name: `Named ${sequence}`, status: "completed", started_at: `at ${id}` });

test("a sequence opens with its newest run, and says there are none only when it never ran", async () => {
  const f = fixture();
  f.state.sequencePastRuns = [past("b2", "b"), past("a2", "a"), past("a1", "a")];
  f.c.openFirstSequence();
  f.c.renderSequencePanel();
  assert.equal(f.html("sequenceRunResultsBody"), "", "not \"No results yet.\" while the run is read");
  f.c.openLastSequenceRun();
  assert.match(f.replies[0].url, /sequence-runs\/a2\?/);
  f.replies[0].answer(run("a2"));
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(f.state.sequenceRunResult.id, "a2");
  f.c.openLastSequenceRun();
  assert.equal(f.replies.length, 1, "a run on screen stays");

  const never = fixture();
  never.state.sequencePastRuns = [past("b2", "b")];
  never.c.openFirstSequence();
  never.c.renderSequencePanel();
  never.c.openLastSequenceRun();
  assert.equal(never.replies.length, 0);
  assert.match(never.html("sequenceRunResultsBody"), /No results yet/);
});

test("Past runs are those of the open sequence; a run without its sequence keeps its name", () => {
  const f = fixture(), ids = () => [...f.html("sequencePastRunsBody").matchAll(/data-run-id="([^"]+)"/g)].map(([, id]) => id).join();
  f.state.sequencePastRuns = [past("gone1", "gone"), past("b2", "b"), past("a2", "a"), past("a1", "a")];
  f.c.openFirstSequence();
  f.c.renderSequenceRuns();
  assert.equal(ids(), "a2,a1,gone1");
  assert.match(f.html("sequencePastRunsBody"), />at a2<\/button><\/td>/);
  assert.doesNotMatch(f.html("sequencePastRunsBody"), /Named a/);
  assert.match(f.html("sequencePastRunsBody"), />at gone1<\/button><p class="sequence-step-values">Named gone<\/p>/);
  f.state.selectedSequenceId = null;
  f.c.renderSequenceRuns();
  assert.equal(ids(), "gone1,b2,a2,a1", "with none open there is nothing to choose by");
});

test("the finding on screen hears that its sequence was deleted", async () => {
  const shown = [], finding = { id: "f", steps: { sequence_id: "a" } };
  const state = { activeSession: { id: "session-a" }, _findingCheck: { finding, record: "record", compared: null } };
  const c = loadFunctions(["loadSequences", "currentSequenceSessionId", "isCurrentSequenceSession", "sequenceSessionPath"], {
    state, jsonArray: (it) => it, requireOkResponse: async () => {}, fetch: async () => ({ json: async () => [] }),
    showFindingCheck: (...given) => shown.push([state.sequencesRead, ...given]),
  });
  await c.loadSequences();
  assert.deepEqual(shown, [[true, finding, "record", null]]);
  state._findingCheck = null;
  await c.loadSequences();
  assert.equal(shown.length, 1);
});
