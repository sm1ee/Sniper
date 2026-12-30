// A Sequence draft must not take back what the agent, sniper-cli or another
// window saved since it was opened. Production save, run and reload in a VM.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const step = (id, label = id, path = `/${id}`) => ({ id, label, request: { host: "example.com" },
  request_text: `GET ${path} HTTP/1.1\r\nHost: example.com\r\n\r\n`, extractions: [] });
const copy = (value) => JSON.parse(JSON.stringify(value));

function fixture(steps = [step("one"), step("two")]) {
  const server = { definition: { id: "a", name: "Mine", steps }, runs: 0 };
  const notices = [], toasts = [], drawn = [];
  const state = { activeSession: { id: "session-a" }, sequenceDefinitions: [], selectedSequenceId: null, editingSequence: null,
    sequenceDirty: false, sequenceDraftVersion: 0, sequencePastRuns: [], sequenceRunning: false };
  const context = loadFunctions([
    "loadSequences", "openFirstSequence", "openSequenceDraft", "flushSequenceDraft", "runCurrentSequence", "refreshSequences",
    "reloadSequenceUnderDraft", "sequenceStepWith", "currentSequenceSessionId", "isCurrentSequenceSession", "isCurrentSequenceRun", "sequenceSessionPath",
    "bumpSequenceDraftVersion", "markSequenceDraftDirty", "savedOver", "changedElsewhere", "requireOkResponse",
  ], {
    state, document: { getElementById: () => ({}), querySelector: () => "editor" }, letGoOfKeys: (from) => drawn.push(`keys leave the ${from}`), workspaceStateGeneration: 0, currentSessionId: () => state.activeSession.id,
    expectedActiveSessionIdForWrite: () => null, jsonArray: (value) => value || [], syncSequenceStepFromDom() {},
    renderSequencePanel: () => drawn.push("all"), renderSequenceList: () => drawn.push("list"), scheduleRefresh() {}, normalizeSequenceRunResult: (value) => value, syncSequenceRunButton() {},
    buildEditableRawRequest: (request) => JSON.stringify(request), readApiErrorMessage: async () => "refused",
    showToast: (...args) => toasts.push(args[0]), showChangedElsewhere: (message, reload) => notices.push({ message, reload }),
    fetch: async (url, options = {}) => {
      const reply = (status, body) => ({ ok: status < 400, status, clone() { return this; }, json: async () => copy(body) });
      if (url.endsWith("/run")) { server.runs += 1; return reply(200, {}); }
      if (options.method !== "POST") return reply(200, url.includes("sequence-runs") ? server.pastRuns || [] : [server.definition, server.other].filter(Boolean));
      const { session_id, expected_active_session_id, expected, ...definition } = JSON.parse(options.body);
      if (expected && server.definition && !expected.some((one) => JSON.stringify(one) === JSON.stringify(server.definition))) {
        return reply(409, { code: "CHANGED_ELSEWHERE", error: "This sequence was changed elsewhere, so it was not saved." });
      }
      server.definition = definition;
      return reply(204, null);
    },
  });
  context.renderSequenceRuns = () => drawn.push("runs");
  vm.runInContext(appSource.match(/^async function saveCurrentSequence\([^]*?^\}$/m)[0], context);
  return { context, state, server, notices, toasts, drawn,
    async open() { await context.loadSequences(); context.openFirstSequence(); },
    edit(change) { change(state.editingSequence); context.markSequenceDraftDirty(); },
    labels: (definition = state.editingSequence) => copy(definition).steps.map((one) => one.label) };
}

test("Save keeps a step that was added elsewhere, and Reload puts the draft on top of it", async () => {
  const f = fixture(); await f.open();
  f.edit((draft) => { draft.name = "Typed"; draft.steps[1].label = "Typed two"; draft.steps.push(step("mine")); });
  f.server.definition = { id: "a", name: "Mine", steps: [step("one", "Agent one"), step("two", "two", "/agent"), step("login")] };
  // The window reads the list again and leaves the open draft alone.
  await f.context.refreshSequences();

  assert.ok(!await f.context.saveCurrentSequence());
  assert.deepEqual(f.labels(f.server.definition), ["Agent one", "two", "login"]);
  assert.deepEqual(f.labels(), ["one", "Typed two", "mine"]);
  assert.equal(f.state.sequenceDirty, true);
  assert.equal(f.notices[0].message, "This sequence was changed elsewhere, so it was not saved.");

  await f.notices[0].reload();
  assert.equal(f.state.editingSequence.name, "Typed");
  assert.deepEqual(f.labels(), ["Agent one", "Typed two", "login", "mine"]);
  assert.match(f.state.editingSequence.steps[1].request_text, /^GET \/agent /, "the request of a step whose label was typed");
  assert.equal(f.state.sequenceDirty, true);
  assert.equal(await f.context.saveCurrentSequence(), true);
  assert.deepEqual(f.labels(f.server.definition), ["Agent one", "Typed two", "login", "mine"]);
});

test("Run neither saves over the newer sequence nor runs, and says so once", async () => {
  const f = fixture(); await f.open();
  f.server.definition = { ...f.server.definition, steps: [step("one"), step("two"), step("login")] };
  await f.context.runCurrentSequence();
  assert.equal(f.server.runs, 0);
  assert.equal(f.server.definition.steps.length, 3);
  assert.deepEqual([f.notices.map((one) => one.message), f.toasts], [["Not run: the sequence was changed elsewhere."], []]);
  // Nothing was typed, so Reload shows the newer one as it is.
  await f.notices[0].reload();
  assert.deepEqual(f.labels(), ["one", "two", "login"]);
  assert.equal(f.state.sequenceDirty, false);
  await f.context.runCurrentSequence();
  assert.equal(f.server.runs, 1);
});

test("Reload drops a step that was removed on either side, unless it was edited here", async () => {
  const f = fixture([step("one"), step("two"), step("three"), step("four")]); await f.open();
  f.edit((draft) => { draft.steps.splice(0, 1); draft.steps[0].request_text = "GET /typed HTTP/1.1\r\n\r\n"; });
  f.server.definition = { id: "a", name: "Mine", steps: [step("one"), step("four")] };
  await f.context.saveCurrentSequence(); await f.notices[0].reload();
  assert.deepEqual(f.labels(), ["four", "two"]);
});

test("the window's own saves are not taken for another's, and a sequence deleted elsewhere is saved again", async () => {
  const f = fixture(); await f.open();
  f.edit((draft) => { draft.name = "First"; });
  const first = f.context.saveCurrentSequence();
  f.edit((draft) => { draft.name = "Second"; });
  await Promise.all([first, f.context.saveCurrentSequence()]);
  f.edit((draft) => { draft.name = "Third"; });
  assert.equal(await f.context.saveCurrentSequence(), true);
  assert.equal(f.server.definition.name, "Third");
  f.server.definition = null;
  f.edit((draft) => { draft.name = "Fourth"; });
  assert.equal(await f.context.saveCurrentSequence(), true);
  assert.equal(f.server.definition.name, "Fourth");
  assert.equal(f.notices.length, 0);
});

// A sequence that sniper-cli made was in the list after a reload alone.
test("the server says when the sequences changed, and the window reads them", () => {
  const listeners = {};
  let session = "session-a", reads = 0;
  const page = loadFunctions(["connectEvents"], {
    eventSource: null, workspaceStateGeneration: 1, targetServiceMapEventStreamReady: () => false, state: {}, els: {},
    currentSessionId: () => session, sessionQueryPath: (path) => path, refreshSequences: async () => { reads += 1; },
    EventSource: function () { this.addEventListener = (type, listener) => { listeners[type] = listener; }; },
  });
  page.connectEvents();
  listeners.sequences({ data: "1" });
  assert.equal(reads, 1);
  session = "session-b";
  listeners.sequences({ data: "2" });
  assert.equal(reads, 1, "of a session no longer on screen");
});

test("a change elsewhere draws the list, and the editor only when its own sequence is another one", async () => {
  const f = fixture(); await f.open();
  f.server.other = { id: "b", name: "From the CLI", steps: [] };
  await f.context.refreshSequences();
  assert.deepEqual(f.drawn, ["list"], "whoever types in the editor keeps the caret");
  assert.deepEqual(f.state.sequenceDefinitions.map((def) => def.id), ["a", "b"]);
  f.server.pastRuns = [{ id: "run-1", sequence_id: "b" }];
  await f.context.refreshSequences();
  assert.deepEqual(f.drawn.splice(0), ["list", "list", "runs"]);

  f.server.definition = { ...f.server.definition, name: "Renamed" };
  await f.context.refreshSequences();
  assert.deepEqual(f.drawn.splice(0), ["keys leave the editor", "all"]);
  assert.equal(f.state.editingSequence.name, "Renamed");

  f.edit((draft) => { draft.name = "Typed"; });
  f.server.definition = { ...f.server.definition, name: "Again" };
  await f.context.refreshSequences();
  assert.deepEqual(f.drawn.splice(0), ["list"]);
  assert.equal(f.state.editingSequence.name, "Typed");

  f.state.sequenceDirty = false;
  f.server.definition = null;
  await f.context.refreshSequences();
  assert.deepEqual([f.drawn.splice(0), f.state.editingSequence, f.state.selectedSequenceId], [["keys leave the editor", "all"], null, null]);
  // New has made one and not opened it yet: that is its own to do.
  await f.context.refreshSequences();
  assert.deepEqual([f.drawn, f.state.selectedSequenceId], [["list"], null]);
});
