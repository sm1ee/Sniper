// A Replay tab closed by mistake took its request and its history with it.
const assert = require("node:assert/strict");
const test = require("node:test");
const { fixture, plain } = require("./replay-workspace-fixture.cjs");

function reopening() {
  const f = fixture();
  f.context.setActiveTool = () => {};
  f.context.renderToolPanels = () => {};
  const labels = () => f.state.replayTabs.map((tab) => tab.customLabel);
  return Object.assign(f, { labels, close: (tab, ...rest) => f.context.closeRepeaterTab(tab.id, ...rest) });
}

test("the last closed tab comes back where it was, with all it had, and is opened", () => {
  const f = reopening();
  const [first, second, third] = ["first", "second", "third"].map((name) => f.tab(name));
  second.group = "login";
  second.openedBy = "Claude";
  second.historyEntries = [{ request: second.baseRequest, requestText: "GET /old HTTP/1.1", targetScheme: "https", targetHost: "example.com", targetPort: "443" }];
  f.seed([first, second, third], first.id);
  const before = plain(f.context.snapshotHttpReplayTab(second));
  f.close(second);
  f.close(third);
  assert.deepEqual(f.labels(), ["first"]);
  f.context.reopenClosedReplayTabs();
  assert.deepEqual(f.labels(), ["first", "third"]);
  f.context.reopenClosedReplayTabs();
  assert.deepEqual(f.labels(), ["first", "second", "third"]);
  const back = f.state.replayTabs[1];
  assert.equal(f.state.activeReplayTabId, back.id);
  // A new id: the close of the old one may still be on its way to the server.
  assert.notEqual(back.id, second.id);
  assert.deepEqual({ ...plain(f.context.snapshotHttpReplayTab(back)), id: second.id }, before);
  f.context.reopenClosedReplayTabs();
  assert.equal(f.state.replayTabs.length, 3, "nothing more to bring back");
});

test("tabs closed together come back together", () => {
  const f = reopening();
  const tabs = ["a", "b", "c", "d"].map((name) => f.tab(name));
  f.seed(tabs, tabs[0].id);
  const close = { tabs: [] };
  f.close(tabs[1], null, close);
  f.close(tabs[2], null, close);
  f.context.reopenClosedReplayTabs();
  assert.deepEqual(f.labels(), ["a", "b", "c", "d"]);
});

test("a tab goes back to its own session only", () => {
  const f = reopening();
  const tabs = ["a", "b"].map((name) => f.tab(name));
  f.seed(tabs, tabs[0].id);
  f.close(tabs[1]);
  f.state.activeSession = { id: "session-b" };
  assert.equal(f.context.lastClosedReplayTabs(), undefined);
  f.context.reopenClosedReplayTabs();
  assert.deepEqual(f.labels(), ["a"]);
  f.state.activeSession = { id: "session-a" };
  f.context.reopenClosedReplayTabs();
  assert.deepEqual(f.labels(), ["a", "b"]);
});

test("a close that was not saved puts the tab back, and there is none to reopen", async () => {
  const f = reopening();
  const tabs = ["a", "b"].map((name) => f.tab(name));
  f.seed(tabs, tabs[0].id);
  const closing = f.close(tabs[1]);
  f.requests[0].reject(new Error("offline"));
  await closing;
  assert.deepEqual(f.labels(), ["a", "b"]);
  assert.equal(f.context.lastClosedReplayTabs(), undefined);
});

test("no more tabs come back than a session can hold", () => {
  const f = reopening();
  const tabs = ["a", "b"].map((name) => f.tab(name));
  f.seed(tabs, tabs[0].id);
  f.close(tabs[1]);
  f.context.MAX_REPLAY_TABS = 1;
  f.context.reopenClosedReplayTabs();
  assert.deepEqual(f.labels(), ["a"]);
  assert.match(f.toasts.at(-1)[0], /Close a Replay tab/);
  f.context.MAX_REPLAY_TABS = 512;
  f.context.reopenClosedReplayTabs();
  assert.deepEqual(f.labels(), ["a", "b"], "it is kept until there is room");
});
