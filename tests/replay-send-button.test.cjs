// Send is one button. While an answer is awaited it reads Cancel, but not for
// the first 300 ms: a quick answer must not make it blink. The second click of
// a double click is not a wish to cancel what the first one sent.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function setup({ sentAgo, entries = [], index = null } = {}) {
  const tab = { id: "a", type: "http", historyEntries: entries, historyIndex: index };
  const classes = new Set(["primary-action"]);
  const calls = [], timers = [];
  const button = () => ({ hidden: false, disabled: false });
  const els = {
    sendReplayButton: { textContent: "Send", classList: { toggle: (name, on) => (on ? classes.add(name) : classes.delete(name)) } },
    replayBackButton: button(), replayForwardButton: button(), replayResponseSearchMeta: { textContent: "1 line" },
  };
  const context = loadFunctions(["syncReplaySendButton", "replayWaitText", "replaySendClicked", "syncReplayHistoryButtons",
    "canNavigateReplayHistory", "normalizeRepeaterHistoryIndex", "isReplayTabSending", "clamp"], {
    els, state: { activeReplayTabId: "a", replayWaitTimer: 0 }, getActiveReplayTab: () => tab,
    setTimeout: (run, ms) => { timers.push({ run, ms }); return timers.length; }, clearTimeout() {},
    sendReplay: async () => { calls.push("send"); }, cancelReplaySend: () => calls.push("cancel"), handleReplayActionError() {},
    updateReplaySearchPane: (...args) => calls.push(["foot", ...args]),
  });
  vm.runInContext("var _replaySendControllers = new Map(); var ago = null;", context);
  const sent = (ago) => { context.at = Date.now() - ago; vm.runInContext("_replaySendControllers.set('a', { sentAt: at })", context); };
  if (sentAgo !== undefined) sent(sentAgo);
  return { context, tab, els, classes, calls, timers, sent, over: () => vm.runInContext("_replaySendControllers.delete('a')", context) };
}

test("Send reads Cancel once the answer takes 300 ms, and Send again after it", () => {
  const f = setup({ sentAgo: 20 });
  f.context.syncReplaySendButton(f.tab);
  assert.equal(f.els.sendReplayButton.textContent, "Send");
  assert.ok(f.timers[0].ms > 200 && f.timers[0].ms <= 300, "it looks again when the 300 ms are over");
  f.sent(320);
  f.timers[0].run();
  assert.equal(f.els.sendReplayButton.textContent, "Cancel");
  assert.equal(f.classes.has("primary-action"), false);
  assert.equal(f.els.replayResponseSearchMeta.textContent, "Waiting…");
  f.sent(3200);
  f.timers.at(-1).run();
  assert.equal(f.els.replayResponseSearchMeta.textContent, "Waiting… 3 s");
  f.over();
  f.context.syncReplaySendButton(f.tab);
  assert.equal(f.els.sendReplayButton.textContent, "Send");
  assert.equal(f.classes.has("primary-action"), true);
  assert.equal(f.calls.at(-1)[0], "foot", "the foot no longer says that it waits");
});

test("a click on Cancel cancels, and the second click of a double click does nothing", () => {
  const f = setup({ sentAgo: 100 });
  f.context.syncReplaySendButton(f.tab);
  f.context.replaySendClicked({ detail: 1 });
  assert.deepEqual(f.calls, [], "it still reads Send, and a request is out");
  f.sent(400);
  f.context.syncReplaySendButton(f.tab);
  f.context.replaySendClicked({ detail: 2 });
  assert.deepEqual(f.calls, []);
  f.context.replaySendClicked({ detail: 1 });
  assert.deepEqual(f.calls, ["cancel"]);
  f.over();
  f.context.replaySendClicked({ detail: 0 });
  assert.deepEqual(f.calls, ["cancel", "send"], "the keyboard's click has no count");
});

// Behind the address, so that no gap stands between Send and the address before,
// and in a place of their own, so that no field moves when they come.
test("the arrows of the history come with a second send, behind the address, and move nothing", () => {
  const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");
  const at = ["sendReplayButton", "replayHostInput", "replayBackButton", "replayForwardButton"].map((id) => html.indexOf(`id="${id}"`));
  assert.ok(at[0] > 0);
  assert.deepEqual(at, [...at].sort((left, right) => left - right));
  for (const id of ["replayBackButton", "replayForwardButton"]) assert.match(html, new RegExp(`keeps-place" id="${id}"[^>]* hidden`));
  for (const [entries, index, hidden, back, forward] of [[[], null, true, true, true], [[{}], 0, true, true, true], [[{}, {}], 1, false, false, true]]) {
    const f = setup({ entries, index });
    f.context.syncReplayHistoryButtons(f.tab);
    assert.deepEqual([f.els.replayBackButton.hidden, f.els.replayForwardButton.hidden], [hidden, hidden]);
    assert.deepEqual([f.els.replayBackButton.disabled, f.els.replayForwardButton.disabled], [back, forward]);
  }
});

test("what a response adds to its head comes behind the tabs that are always there", () => {
  const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");
  const head = html.slice(html.indexOf("<h2>Response</h2>", html.indexOf('id="httpReplayWorkbench"')), html.indexOf('id="replayResponseCM"'));
  const at = ["<h2>", 'data-replay-view="pretty"', 'data-replay-view="hex"', 'data-fields-target="response"', 'data-replay-view="render"',
    'id="replayChanges"', 'id="replayResponseMeta"', 'id="replayFollowRedirectButton"'].map((part) => head.indexOf(part));
  assert.equal(at[0], 0);
  assert.deepEqual(at, [...at].sort((left, right) => left - right));
});
