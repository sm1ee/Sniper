// What a sequence run gave: each step leads to its request in HTTP, and a past
// run comes back into Run results. In-memory replies only; nothing is sent.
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
    "renderSequencePanel", "renderSequenceRuns", "renderSequenceList", "openFirstSequence", "showPastSequenceRun",
    "normalizeSequenceRunResult", "sequenceDisplayName", "sequenceNameInputValue", "syncSequenceRunButton",
    "sequenceExtractionGuidance", "bumpSequenceDraftVersion", "currentSequenceSessionId", "isCurrentSequenceSession",
    "sequenceSessionPath", "requireOkResponse", "escapeHtml",
  ], {
    document, state, formatTimestamp: String, jsonArray: (value) => (Array.isArray(value) ? value : []),
    readApiErrorMessage: async () => "gone",
    fetch: (url) => new Promise((resolve) => replies.push({ url, answer: (body) => resolve({ ok: true, json: async () => body }) })),
  });
  return { c, state, replies, html: (id) => document.getElementById(id).innerHTML, text: (id) => document.getElementById(id).textContent };
}

test("a step's result leads to its request, and an unsent step does not", () => {
  const f = fixture();
  f.state.sequenceRunResult = run("run-1");
  f.c.renderSequenceRuns();
  assert.match(f.html("sequenceRunResultsBody"), /<tr class="history-row" data-transaction-id="tx-1">/);
  assert.match(f.html("sequenceRunResultsBody"), /<button type="button" class="seq-select">GET \/a<\/button>/);
  assert.equal(f.text("sequenceRunMeta"), "Login <1> · Completed");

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

test("a past run comes back into Run results", async () => {
  const f = fixture();
  f.state.sequencePastRuns = [{ id: "run-1", sequence_name: "Login", status: "failed", step_count: 1, started_at: "then" }];
  const shown = f.c.showPastSequenceRun("run-1");
  assert.equal(f.replies[0].url, "/api/sequence-runs/run-1?session_id=session-a");
  f.replies[0].answer(run("run-1"));
  await shown;
  assert.equal(f.state.sequenceRunResult.id, "run-1");
  assert.match(f.html("sequencePastRunsBody"), /<tr class="history-row selected" data-run-id="run-1">/);
  assert.match(f.html("sequencePastRunsBody"), /<td>Failed<\/td>/);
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
