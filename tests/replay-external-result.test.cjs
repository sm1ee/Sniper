// A send made elsewhere (sniper-cli, the Agent panel, a second window) into a
// tab with an edit under way here: the tab takes the result and keeps the edit.
// Passive state fixtures only; no server, session or request execution.
const assert = require("node:assert/strict");
const test = require("node:test");
const { fixture, plain } = require("./replay-workspace-fixture.cjs");
const { editorFixture } = require("./replay-editor-fixture.cjs");

const RESULT = ["historyEntries", "historyIndex", "responseRecord", "notice"];
const without = (value, keys) => Object.fromEntries(Object.entries(plain(value)).filter(([key]) => !keys.includes(key)));
const stored = (snapshot, id) => snapshot.replay.tabs.find(tab => tab.id === id);
const baseline = (f, id) => stored(f.context.workspaceSaveCommittedSnapshot, id);

function setup() {
  const f = fixture();
  f.a = f.tab("first"); f.b = f.tab("second");
  f.seed([f.a, f.b], f.a.id);
  return f;
}
// What `sniper-cli replay send` stores: the result, and the tab's request as sent.
function sentElsewhere(f, tab, id, revision = 11, status = 200) {
  const snapshot = f.remote(f.state.replayTabs, revision), target = stored(snapshot, tab.id);
  const record = { id, status, response: { headers: [], body: id } };
  target.request_text = `GET /sent-${id} HTTP/1.1\r\nHost: example.com\r\n\r\n`;
  target.target_port = "8443";
  target.response_record = record;
  target.notice = "";
  target.history_entries.push({ request: target.base_request, request_text: target.request_text, http_version_mode: "",
    response_record: record, notice: "", target_scheme: "https", target_host: "example.com", target_port: "8443" });
  target.history_index = target.history_entries.length - 1;
  return snapshot;
}

const edits = {
  "Hex view": f => { f.state.replayMessageViews.request = "hex"; },
  "Hex bytes": f => { f.a.requestBytes = new Uint8Array([255, 0, 1]); },
  "unsynced editor text": f => f.setEditor("GET /unfinished HTTP/1.1"),
  "a host being typed": f => { f.els.replayHostInput.value = "draft.example.com"; },
  "a port being typed": f => { f.els.replayPortInput.value = "not-yet-a-port"; },
  "another HTTP version": f => { f.versionSelect.value = "HTTP/2"; },
  "a rename": f => {
    f.state.replayRenamingTabId = f.a.id;
    f.els.renameInput = { value: "unfinished name", selectionStart: 4 };
    f.document.activeElement = f.els.renameInput;
  },
};
for (const [name, edit] of Object.entries(edits)) {
  test(`a tab with ${name} takes the result of a send made elsewhere, and only that`, async () => {
    const f = setup(); edit(f);
    const before = without(f.a, RESULT), committed = without(baseline(f, f.a.id), ["history_entries", "history_index", "response_record", "notice"]);
    const dom = plain(f.els), focus = f.document.activeElement, view = f.state.replayMessageViews.request;
    await f.adopt(sentElsewhere(f, f.a, "one"));

    assert.equal(f.a.responseRecord?.id, "one");
    assert.deepEqual(f.a.historyEntries.map(entry => entry.responseRecord.id), ["one"]);
    assert.equal(f.a.historyIndex, 0);
    assert.deepEqual(without(f.a, RESULT), before, "the draft, target and name stay");
    assert.deepEqual(plain(f.els), dom);
    assert.equal(f.document.activeElement, focus);
    assert.equal(f.state.replayMessageViews.request, view);
    assert.deepEqual(plain(f.renders), [{ kind: "response", id: "one" }, ...(name === "a rename" ? [] : [{ kind: "strip" }])]);

    // The next full save carries the result on, and the baseline knows it.
    assert.equal(stored(f.context.snapshotWorkspaceState(), f.a.id).history_entries.length, 1);
    assert.equal(baseline(f, f.a.id).response_record.id, "one");
    assert.equal(baseline(f, f.a.id).history_entries.length, 1);
    assert.deepEqual(without(baseline(f, f.a.id), ["history_entries", "history_index", "response_record", "notice"]), committed);

    await f.adopt(sentElsewhere(f, f.a, "two", 12));
    assert.equal(f.a.responseRecord.id, "two");
    assert.equal(f.a.historyIndex, 1);
    assert.equal(f.els.replayBackButton.disabled, false, "Back reaches the send before it");
    assert.equal(f.els.replayForwardButton.disabled, true);
  });
}

test("a tab that is sending waits for its own result", async () => {
  const f = setup();
  f.context._replaySendControllers.set(f.a.id, {});
  const before = plain(f.a);
  await f.adopt(sentElsewhere(f, f.a, "one"));
  assert.deepEqual(plain(f.a), before);
  assert.equal(baseline(f, f.a.id).response_record, null);
  assert.deepEqual(f.renders, []);
});

test("a tab in the background with Hex bytes takes the result without drawing it", async () => {
  const f = setup();
  f.b.requestBytes = new Uint8Array([255, 0, 1]);
  await f.adopt(sentElsewhere(f, f.b, "one"));
  assert.equal(f.b.responseRecord?.id, "one");
  assert.deepEqual(plain(f.b.requestBytes), plain(new Uint8Array([255, 0, 1])));
  assert.deepEqual(f.renders.map(render => render.kind), ["strip"]);
});

// The workspace another writer saves holds every tab. One that did not touch
// this tab's result says nothing about it.
for (const view of ["hex", "raw"]) {
  test(`a result received here and not saved yet survives a write about another tab (${view} view)`, async () => {
    const f = setup();
    f.state.replayMessageViews.request = view;
    const elsewhere = f.remote([f.a, f.b]);
    stored(elsewhere, f.b.id).custom_label = "renamed elsewhere";
    f.a.responseRecord = { id: "mine", status: 200 };
    f.a.historyEntries = [{ request: f.a.baseRequest, requestText: f.a.requestText, responseRecord: f.a.responseRecord,
      targetScheme: "https", targetHost: "example.com", targetPort: "443" }];
    f.a.historyIndex = 0;
    await f.adopt(elsewhere);
    assert.equal(f.b.customLabel, "renamed elsewhere");
    assert.equal(f.a.responseRecord?.id, "mine");
    assert.equal(f.a.historyEntries.length, 1);
  });
}

test("the real editor keeps its Hex bytes, or its text, caret and Undo", async () => {
  const f = editorFixture();
  const shown = [];
  f.context.renderReplayResponseOnly = tab => shown.push(tab.responseRecord.id);
  f.render();
  f.edit(4, 4, "typed-");
  // Text the draft has not taken yet, as while an input method composes.
  f.a.requestText = f.a.requestText.replace("typed-", "");
  const text = f.cv().getText(), caret = f.selection(), cv = f.cv();
  await f.adopt(sentElsewhere(f, f.a, "one"));
  assert.equal(f.cv(), cv);
  assert.equal(f.cv().getText(), text);
  assert.deepEqual(f.selection(), caret);
  assert.equal(f.undo(), true);

  f.state.replayMessageViews.request = "hex";
  f.context.renderReplayViewContent("request");
  const bytes = f.a.requestBytes, hex = f.cv().getText();
  assert.ok(bytes);
  await f.adopt(sentElsewhere(f, f.a, "two", 12));
  assert.equal(f.a.requestBytes, bytes);
  assert.equal(f.cv().getText(), hex);
  assert.deepEqual(shown, ["one", "two"]);
});
