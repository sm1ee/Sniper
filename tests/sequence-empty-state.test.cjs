// With no sequence the Sequence tool shows one line on what a sequence does
// and the button that makes one, not three empty panes and disabled buttons.
// Selected-empty guidance and local step edits use inert DOM only: no requests.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function fixture(definitions, editing = null) {
  const nodes = new Map();
  const node = () => {
    const names = new Set();
    return {
      innerHTML: "", textContent: "", disabled: false, querySelectorAll: () => [], addEventListener() {},
      classList: { toggle: (n, on) => (on ? names.add(n) : names.delete(n)), contains: (n) => names.has(n) },
    };
  };
  const document = { getElementById: (id) => nodes.get(id) || nodes.set(id, node()).get(id) };
  const state = {
    sequenceDefinitions: definitions, sequencePastRuns: [], selectedSequenceId: definitions[0]?.id || null,
    editingSequence: editing, sequenceRunning: false, sequenceRunResult: null,
    sequenceDirty: false, sequenceDraftVersion: 0,
  };
  let nextId = 0;
  const toasts = [];
  const c = loadFunctions([
    "sequenceExtractionGuidance", "renderSequencePanel", "renderSequenceList", "sequenceDisplayName", "sequenceNameInputValue", "syncSequenceRunButton",
    "addSequenceStep", "removeSequenceStep", "markSequenceDraftDirty", "bumpSequenceDraftVersion", "escapeHtml",
  ], {
    document, state, showActionToast: (...args) => toasts.push(args), syncSequenceStepFromDom() {}, formatTimestamp: String, normalizeSequenceRunResult: () => null,
    jsonArray: (value) => (Array.isArray(value) ? value : []),
    generateUuid: () => `synthetic-step-${++nextId}`, normalizeReplayHttpVersion: value => value,
    buildEditableRawRequest: request => `${request.method} ${request.path} HTTP/1.1`,
    fetch: () => assert.fail("empty guidance and local step edits must not send requests"),
  });
  return { c, state, toasts, el: (id) => document.getElementById(id) };
}

const hidden = (f, id) => f.el(id).classList.contains("hidden");

test("no sequence: the empty state stands in for the panes", () => {
  const f = fixture([]);
  f.c.renderSequencePanel();
  assert.equal(hidden(f, "sequenceEmpty"), false);
  assert.equal(hidden(f, "sequenceLayout"), true);
});

test("with sequences the panes return, and the editor's buttons wait for a sequence", () => {
  const f = fixture([{ id: "seq-1", name: "Login", steps: [] }]);
  f.c.renderSequencePanel();
  assert.equal(hidden(f, "sequenceEmpty"), true);
  assert.equal(hidden(f, "sequenceLayout"), false);
  for (const id of ["addSequenceStepButton", "saveSequenceButton", "runSequenceButton"]) assert.equal(hidden(f, id), true, id);
  assert.equal(f.el("sequenceStepsContainer").innerHTML, "");
});

test("the empty state offers New sequence and names what a step can reuse", () => {
  const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");
  const empty = html.match(/<section class="sequence-empty hidden" id="sequenceEmpty">[^]*?<\/section>/)[0];
  assert.match(empty, /<code>\{\{variable\}\}<\/code>/);
  assert.match(empty, /id="sequenceEmptyNewButton"[^>]*>New sequence<\/button>/);
});

test("a selected zero-step sequence names the next action without adding controls or changing the draft", () => {
  const definition = { id: "seq-1", name: "New sequence", steps: [] };
  const f = fixture([definition], structuredClone(definition));
  const before = JSON.stringify(f.state.editingSequence);
  f.c.renderSequencePanel();
  const markup = f.el("sequenceStepsContainer").innerHTML;
  assert.equal(markup, '<p class="empty-copy">No steps yet</p>');
  assert.doesNotMatch(markup, /<button|<textarea|<summary|\{\{variable\}\}/);
  assert.equal(hidden(f, "sequenceEmpty"), true);
  assert.equal(hidden(f, "sequenceLayout"), false);
  assert.equal(f.el("addSequenceStepButton").disabled, false);
  assert.equal(f.el("runSequenceButton").disabled, true);
  assert.equal(JSON.stringify(f.state.editingSequence), before);
  assert.equal(f.state.sequenceDirty, false);
  assert.equal(f.state.sequenceDraftVersion, 0);
});

test("adding the first local step removes the cue and removing the final step restores it", () => {
  const definition = { id: "seq-1", name: "New sequence", steps: [] };
  const f = fixture([definition], structuredClone(definition));
  f.c.renderSequencePanel();
  for (let repeat = 0; repeat < 2; repeat += 1) {
    f.c.addSequenceStep();
    const step = f.state.editingSequence.steps[0];
    assert.equal(step.request.method, "GET");
    assert.equal(step.request.host, "");
    assert.equal(step.request.path, "/");
    assert.equal(step.extractions.length, 0);
    assert.equal(step.target, null);
    assert.match(f.el("sequenceStepsContainer").innerHTML, /class="step-request-text"/);
    assert.match(f.el("sequenceStepsContainer").innerHTML, />Save a value from the response</);
    assert.doesNotMatch(f.el("sequenceStepsContainer").innerHTML, /<details/);
    assert.doesNotMatch(f.el("sequenceStepsContainer").innerHTML, /No steps yet/);
    assert.equal(f.el("runSequenceButton").disabled, false);
    f.c.removeSequenceStep(0);
    assert.equal(f.state.editingSequence.steps.length, 0);
    assert.equal((f.el("sequenceStepsContainer").innerHTML.match(/No steps yet/g) || []).length, 1);
    assert.equal(f.el("runSequenceButton").disabled, true);
  }
  assert.equal(f.state.sequenceDirty, true);
  assert.equal(f.state.sequenceDraftVersion, 4);
});

test("a new step is ready to be written: its request has the focus, with its text chosen", () => {
  const definition = { id: "seq-1", name: "New sequence", steps: [] };
  const f = fixture([definition], structuredClone(definition)), did = [];
  const request = (n) => ({ focus: () => did.push(`focus ${n}`), select: () => did.push(`select ${n}`) });
  f.el("sequenceStepsContainer").querySelectorAll = (query) => query === ".step-request-text" ? f.state.editingSequence.steps.map((_, n) => request(n)) : [];
  f.c.addSequenceStep();
  f.c.addSequenceStep();
  assert.deepEqual(did, ["focus 0", "select 0", "focus 1", "select 1"]);
});

test("the line of a sequence without steps keeps off the edge of its pane", () => {
  const css = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/styles.css"), "utf8");
  assert.match(css, /\.sequence-steps-container > \.empty-copy \{ padding: 12px 14px; \}/);
});

test("Save is there only while something is not saved, and keeps its place", () => {
  const definition = { id: "seq-1", name: "Login", steps: [] };
  const f = fixture([definition], structuredClone(definition));
  f.c.renderSequencePanel();
  assert.equal(f.el("saveSequenceButton").hidden, true);
  f.c.markSequenceDraftDirty();
  assert.equal(f.el("saveSequenceButton").hidden, false);
  f.state.sequenceDirty = false;
  f.c.renderSequencePanel();
  assert.equal(f.el("saveSequenceButton").hidden, true);
  const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");
  assert.match(html, /<button class="[^"]*\bkeeps-place\b[^"]*" id="saveSequenceButton"[^>]* hidden/);
});

// The × sits beside the step that a click opens, and took it with its request.
test("Undo puts a deleted step back in its place, in its own sequence only", () => {
  const step = (id) => ({ id, label: id, request: {}, request_text: `GET /${id} HTTP/1.1`, extractions: [] });
  const definition = { id: "seq-1", name: "Login", steps: ["a", "b", "c"].map(step) };
  const f = fixture([definition], definition), ids = () => Array.from(f.state.editingSequence.steps, (one) => one.id).join();
  f.c.removeSequenceStep(1);
  assert.equal(ids(), "a,c");
  const [message, label, undo] = f.toasts[0];
  assert.deepEqual([message, label], ["Step deleted", "Undo"]);

  f.state.editingSequence = { id: "seq-2", name: "Other", steps: [] };
  assert.throws(undo, /no longer open/);
  assert.equal(ids(), "");
  // Save puts the server's copy in the place of the draft.
  f.state.editingSequence = { ...definition, steps: [step("a"), step("c")] };
  f.state.sequenceDirty = false;
  undo(); undo();
  assert.equal(ids(), "a,b,c");
  assert.equal(f.state.editingSequence.steps[1].request_text, "GET /b HTTP/1.1");
  assert.equal(f.state.sequenceDirty, true);
});

// It went with the button that was pressed, and the next Tab began at the top.
test("after a step is deleted the focus is on the × of the next one, or on Add step", () => {
  const step = (id) => ({ id, label: id, request: {}, request_text: `GET /${id} HTTP/1.1`, extractions: [] });
  const definition = { id: "seq-1", name: "Login", steps: ["a", "b", "c"].map(step) };
  const f = fixture([definition], definition), went = [];
  f.c.goOnHere = (to) => went.push(to);
  const container = f.el("sequenceStepsContainer"), drawn = container.querySelectorAll;
  container.querySelectorAll = (what) => what === ".step-remove"
    ? f.state.editingSequence.steps.map((one) => ({ name: one.id, addEventListener() {} })) : drawn(what);
  for (const [index, next] of [[1, "c"], [1, "a"]]) {
    f.c.removeSequenceStep(index);
    assert.equal(went.at(-1)?.name, next);
  }
  f.c.removeSequenceStep(0);
  assert.equal(went.at(-1), f.el("addSequenceStepButton"));
  assert.equal(went.length, 3);
});

test("nonempty drafts retain escaped request and extraction markup with unchanged Run availability", () => {
  const definition = { id: "seq-1", name: "Saved sequence", steps: [{
    id: "step-1", label: 'First <step> & "label"', request: {},
    request_text: "GET / HTTP/1.1\nHost: example.com\n\n<draft>&",
    extractions: [{ variable_name: "token", source: "response_header", pattern: "X-Fixture", group: 1 }],
  }] };
  const f = fixture([definition], structuredClone(definition));
  const before = JSON.stringify(f.state.editingSequence);
  f.c.renderSequencePanel();
  const markup = f.el("sequenceStepsContainer").innerHTML;
  assert.match(markup, /value="First &lt;step&gt; &amp; &quot;label&quot;"/);
  assert.ok(markup.includes("GET / HTTP/1.1\nHost: example.com\n\n&lt;draft&gt;&amp;</textarea>"));
  assert.match(markup, /<summary>1 extraction<\/summary>/);
  assert.match(markup, /<option value="response_header" selected>Header<\/option>/);
  assert.match(markup, /value="X-Fixture"/);
  assert.doesNotMatch(markup, /No steps yet/);
  assert.equal(f.el("runSequenceButton").disabled, false);
  assert.equal(f.el("runSequenceButton").textContent, "Run");
  f.state.sequenceRunning = true;
  f.state.sequenceRun = { sequence: f.state.editingSequence, says: null, isStopping: false };
  f.c.renderSequencePanel();
  assert.equal(f.el("sequenceStepsContainer").innerHTML, markup);
  assert.equal(f.el("runSequenceButton").disabled, false);
  assert.equal(f.el("runSequenceButton").textContent, "Stop");
  assert.equal(JSON.stringify(f.state.editingSequence), before);
  assert.equal(f.state.sequenceDirty, false);
  assert.equal(f.state.sequenceDraftVersion, 0);
});
