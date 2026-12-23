// Passive state fixtures only; deferred fetches never leave this process.
// A refused workspace save used to leave the window stuck: every later action
// stacked another error toast, and the only way out was restarting the app.
// Reload now takes the other writer's workspace and keeps the edits made here.
const assert = require("node:assert/strict");
const test = require("node:test");
const { fixture, plain } = require("./replay-workspace-fixture.cjs");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const remoteFuzzer = {
  base_request: null, source_transaction_id: null, target: null, target_request_authority: null,
  notice: "", request_text: "GET /remote-fuzzer HTTP/1.1", payloads_text: "remote",
  options: { attack_type: "battering_ram", url_encode: false, concurrency: 1, delay: "500", stop_match: "locked", stop_regex: false },
  attack_record_id: null,
};

async function reload(f, snapshot) {
  const index = f.requests.length;
  const pending = f.context.reconcileWorkspaceConflict();
  if (f.requests.length > index) f.succeed(index, snapshot);
  await pending;
}

function seeded(...labels) {
  const f = fixture();
  const tabs = labels.map(label => f.tab(label));
  f.seed(tabs, tabs[0].id);
  return { f, tabs };
}

test("Reload keeps a tab edited here that was closed elsewhere", async () => {
  const { f, tabs: [a, b] } = seeded("a", "b");
  a.customLabel = "edited here";
  await f.adopt(f.remote([b]));
  assert.equal(f.context.workspaceSaveConflictPending, true);
  assert.equal(f.notices.at(-1).reload, true);

  await reload(f, f.remote([b], 11));
  assert.equal(f.context.workspaceSaveConflictPending, false);
  assert.equal(f.state.workspaceRevision, 11);
  assert.deepEqual([...f.state.replayTabs.map(tab => tab.id)], [a.id, b.id]);
  assert.equal(a.customLabel, "edited here");
  assert.deepEqual(f.notices.at(-1), { dismissed: true });
  assert.equal(f.context.workspaceSaveDirty, true, "the kept tab is saved back");
  assert.deepEqual(plain(f.context.snapshotWorkspaceState().replay.tabs).map(tab => tab.id), [a.id, b.id]);
});

test("Reload keeps the Fuzzer edited here over another writer's Fuzzer", async () => {
  const { f, tabs: [a] } = seeded("a");
  f.state.fuzzerPayloadsText = "local-draft";
  await f.adopt({ ...f.remote([a]), fuzzer: plain(remoteFuzzer) });
  assert.equal(f.context.workspaceSaveConflictPending, true);

  await reload(f, { ...f.remote([a], 11), fuzzer: plain(remoteFuzzer) });
  assert.equal(f.context.workspaceSaveConflictPending, false);
  assert.equal(f.state.workspaceRevision, 11);
  assert.equal(f.state.fuzzerPayloadsText, "local-draft");
  assert.deepEqual(plain(f.context.workspaceSaveCommittedSnapshot.fuzzer), remoteFuzzer);
  assert.equal(f.context.snapshotWorkspaceState().fuzzer.payloads_text, "local-draft");
});

test("Reload after a refused send brings in a tab opened elsewhere and keeps the local edit", async () => {
  const { f, tabs: [a] } = seeded("a");
  const theirs = f.context.createReplayTab({ customLabel: "opened elsewhere", requestText: "GET /cli HTTP/1.1\r\nHost: example.com\r\n\r\n" });
  f.state.replayTabs = f.state.replayTabs.filter(tab => tab.id !== theirs.id);
  const latest = f.remote([plain(f.context.workspaceSaveCommittedSnapshot.replay.tabs[0]), theirs], 11);
  a.customLabel = "local label";
  // A send is not repeated for the operator, so its refusal still waits for Reload.
  f.context.handleReplayWorkspaceRevisionConflict(latest);
  assert.equal(f.context.workspaceSaveConflictPending, true);
  assert.match(f.notices.at(-1).message, /changed elsewhere .*the replay was not sent/);

  await reload(f, latest);
  assert.equal(f.context.workspaceSaveConflictPending, false);
  assert.equal(f.state.workspaceRevision, 11);
  assert.deepEqual([...f.state.replayTabs.map(tab => tab.id)], [a.id, theirs.id]);
  assert.equal(a.customLabel, "local label");
});

// A save refused only because sniper-cli or another window saved first is the
// race the workspace_state event lost. Had the event come first, the window
// would have taken that workspace without a word; it does the same now, then
// saves again. The notice stayed up while an agent kept opening tabs.
const settled = () => new Promise(resolve => setImmediate(resolve));

async function refuseFirstSave(f, latest) {
  f.context.scheduleWorkspaceStateSave();
  const saving = f.context.flushQueuedWorkspaceStateSave();
  f.requests.at(-1).resolve({ ok: false, status: 409, json: async () => latest });
  await settled();
  return { saving };
}

test("a save another writer beat takes that writer's workspace and saves again, with no notice", async () => {
  const { f, tabs: [a] } = seeded("a");
  const theirs = f.context.createReplayTab({ customLabel: "opened elsewhere", requestText: "GET /cli HTTP/1.1\r\nHost: example.com\r\n\r\n" });
  f.state.replayTabs = f.state.replayTabs.filter(tab => tab.id !== theirs.id);
  a.pinned = true;
  const { saving } = await refuseFirstSave(f, f.remote([plain(f.context.workspaceSaveCommittedSnapshot.replay.tabs[0]), theirs], 11));
  assert.equal(f.requests.length, 2, "saved again, without reading the workspace the refusal carried");
  const again = JSON.parse(f.requests[1].options.body);
  assert.equal(again.revision, 11);
  assert.deepEqual(again.replay.tabs.map(tab => [tab.id, tab.pinned]), [[a.id, true], [theirs.id, false]]);
  f.succeed(1, { session_id: "session-a", revision: 12 });
  await saving;
  assert.equal(f.context.workspaceSaveConflictPending, false);
  assert.equal(f.state.workspaceRevision, 12);
  assert.deepEqual(f.notices, []);
});

test("a save refused after its event already brought the newer workspace saves again", async () => {
  const { f, tabs: [a] } = seeded("a");
  a.pinned = true;
  f.context.scheduleWorkspaceStateSave();
  const saving = f.context.flushQueuedWorkspaceStateSave();
  const latest = f.remote([plain(f.context.workspaceSaveCommittedSnapshot.replay.tabs[0])], 11);
  await f.adopt(latest);
  assert.equal(f.state.workspaceRevision, 11);
  f.requests[0].resolve({ ok: false, status: 409, json: async () => latest });
  await settled();
  assert.equal(f.requests.length, 3);
  assert.equal(JSON.parse(f.requests[2].options.body).revision, 11);
  f.succeed(2, { session_id: "session-a", revision: 12 });
  await saving;
  assert.equal(f.context.workspaceSaveConflictPending, false);
  assert.deepEqual(f.notices, []);
});

test("a refused save stops at a tab edited here and closed elsewhere, as the event would", async () => {
  const { f, tabs: [a, b] } = seeded("a", "b");
  a.customLabel = "edited here";
  await (await refuseFirstSave(f, f.remote([b], 11))).saving;
  assert.equal(f.requests.length, 1);
  assert.equal(f.context.workspaceSaveConflictPending, true);
  assert.equal(f.state.workspaceRevision, 10);
  assert.match(f.notices.at(-1).message, /closed elsewhere/);
  assert.equal(f.notices.at(-1).reload, true);
});

test("a save that may have committed offers no Reload and Reload does nothing", async () => {
  const { f } = seeded("a");
  f.context.workspaceSaveConflictPending = true;
  f.context.workspaceSaveConflictLatest = { code: "WORKSPACE_COMMIT_UNCERTAIN" };
  await f.context.reconcileWorkspaceConflict();
  assert.equal(f.requests.length, 0);
  assert.equal(f.context.workspaceSaveConflictPending, true);
});

test("the conflict notice is one element however often it is shown", () => {
  class Element {
    constructor(tag) { Object.assign(this, { tag, children: [], listeners: {}, attributes: {}, isConnected: false }); }
    appendChild(child) { child.isConnected = true; this.children.push(child); return child; }
    replaceChildren(...children) { this.children = children; }
    setAttribute(name, value) { this.attributes[name] = value; }
    addEventListener(type, callback) { this.listeners[type] = callback; }
    remove() { this.isConnected = false; container.children = container.children.filter(child => child !== this); }
  }
  const container = new Element("div");
  let reconciles = 0;
  const context = loadFunctions(["showWorkspaceConflictNotice", "dismissWorkspaceConflictNotice"], {
    document: { getElementById: id => id === "toastContainer" ? container : null, createElement: tag => new Element(tag) },
    workspaceConflictNotice: null,
    reconcileWorkspaceConflict: async () => { reconciles += 1; },
    showToast() {},
  });
  context.showWorkspaceConflictNotice("first");
  context.showWorkspaceConflictNotice("second");
  assert.equal(container.children.length, 1);
  const [text, button] = container.children[0].children;
  assert.equal(text.textContent, "second");
  assert.equal(button.textContent, "Reload");
  button.listeners.click();
  assert.equal(reconciles, 1);
  context.showWorkspaceConflictNotice("reload the app", { reload: false });
  assert.equal(container.children.length, 1);
  assert.equal(container.children[0].children.length, 1);
  context.dismissWorkspaceConflictNotice();
  assert.equal(container.children.length, 0);
});
