// Offline: the response pane of Replay while the request that was sent is edited.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { editorFixture, source } = require("./replay-editor-fixture.cjs");

function sentFixture() {
  const f = editorFixture(), shown = {};
  const button = () => {
    const names = new Set(["hidden"]);
    return { hidden: () => names.has("hidden"), focus() {}, classList: { add: (name) => names.add(name), toggle: (name, on) => names[on ? "add" : "delete"](name) } };
  };
  f.els.replayShowResponseButton = button();
  f.els.replayFollowRedirectButton = button();
  for (const name of ["recordRepeaterHistory", "isUnsentReplayEntry", "renderReplayEmptyResponse", "renderReplayResponseOnly", "showEarlierReplayResponse", "snapshotHttpReplayTab"]) vm.runInContext(source(name), f.context);
  Object.assign(f.context, {
    REPEATER_HISTORY_LIMIT: 50, _replayResponseCMView: null, buildRawResponse: (record) => record.text,
    renderReplayResponseView: (text) => { shown.text = text; },
  });
  f.shown = () => shown.text;
  f.a.responseRecord = { id: "answer", status: 200, text: "HTTP/1.1 200 OK", response: { headers: [] } };
  f.context.recordRepeaterHistory(f.a, { request: f.a.baseRequest, requestText: f.a.requestText, responseRecord: f.a.responseRecord,
    target: { scheme: f.a.targetScheme, host: f.a.targetHost, port: f.a.targetPort } });
  f.a.responseRecord = f.a.historyEntries[0].responseRecord;
  f.render();
  return f;
}

test("the response of a request comes back when the request is again the one that was sent", () => {
  const f = sentFixture();
  assert.equal(f.a.responseRecord.id, "answer");
  f.edit(4, 5, "/x");
  assert.equal(f.a.responseRecord, null);
  assert.equal(f.shown(), "The request changed since its response");
  assert.equal(f.els.replayShowResponseButton.hidden(), false);
  f.undo();
  assert.equal(f.a.responseRecord.id, "answer");
  assert.equal(f.shown(), "HTTP/1.1 200 OK");
  assert.equal(f.els.replayResponseMeta.textContent, "");
  assert.equal(f.els.replayShowResponseButton.hidden(), true);
});

test("a response that is asked for stays beside the edits, and says of which request it is", () => {
  const f = sentFixture();
  f.edit(4, 5, "/x");
  f.context.showEarlierReplayResponse();
  for (const text of ["y", "z"]) {
    assert.equal(f.shown(), "HTTP/1.1 200 OK");
    assert.equal(f.els.replayResponseMeta.textContent, "The request changed since its response");
    assert.equal(f.els.replayShowResponseButton.hidden(), true);
    f.edit(5, 5, text);
  }
  assert.equal(f.a.responseRecord.id, "answer");
  const saved = f.context.snapshotHttpReplayTab(f.a);
  assert.equal(saved.response_record, null, "whoever reads the tab gets no answer to another request");
  assert.equal(saved.history_entries[0].response_record.id, "answer");
  for (let step = 0; step < 3; step++) f.undo();
  assert.equal(f.els.replayResponseMeta.textContent, "", "it is the answer to this request");
  f.edit(4, 5, "/x");
  assert.equal(f.a.responseRecord, null, "the next edit clears it again");
});

test("a tab without a send has no response yet", () => {
  const f = sentFixture();
  f.switchTo(f.b);
  assert.equal(f.shown(), "No response yet");
  assert.equal(f.els.replayShowResponseButton.hidden(), true);
});

// The two words broke in a pane 396px wide, and the response moved down.
test("Show response stays on one line in a narrow pane", () => {
  const css = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/styles.css"), "utf8").replace(/\r\n/g, "\n");
  const rule = (selector) => css.match(new RegExp(`^${selector} \\{[^}]*\\}`, "m"))?.[0] || "";
  assert.match(rule("\\.replay-panel-toolbar \\.accent-action"), /white-space: nowrap;/);
  assert.match(rule("\\.replay-response-copy"), /text-overflow: ellipsis;\n  white-space: nowrap;/, "nor does what stands there once it is shown");
  assert.match(rule("\\.replay-response-copy:empty"), /display: none;/, "nothing is told, which takes no gap");
});
