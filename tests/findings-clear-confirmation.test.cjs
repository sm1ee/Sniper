// Clear in Findings asks first and says what Rescan cannot find again.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

function fixture(count) {
  const posts = [], dialogs = [], toasts = [];
  let resets = 0;
  const state = { activeSession: { id: "session-a", name: "Shop" } };
  const els = { findingsClearButton: { addEventListener(_name, callback) { this.click = callback; } } };
  const context = loadFunctions(["currentSessionId", "sessionQueryPath"], {
    state, els, workspaceStateGeneration: 0, console: { error() {} },
    sessionWritePath: (path) => path,
    requireOkResponse: async (response) => assert.ok(response.ok),
    withButtonProgress: (_button, work) => work(),
    resetFindingsUiState: () => { resets += 1; },
    showToast: (...args) => toasts.push(args),
    showConfirmDialog: (message, onConfirm, options) => dialogs.push({ message, onConfirm, options }),
    fetch: async (url, options) => {
      if (options) { posts.push([options.method, url]); return { ok: true }; }
      assert.equal(url, "/api/findings/count?session_id=session-a");
      if (!count) throw new Error("unreachable");
      return { ok: true, json: async () => count };
    },
  });
  const start = appSource.indexOf("  if (els.findingsClearButton) {", appSource.indexOf("function bindFindingsEvents()"));
  vm.runInContext(appSource.slice(start, appSource.indexOf("\n  // Filters", start)), context);
  return { context, state, posts, dialogs, toasts, click: () => els.findingsClearButton.click(), resets: () => resets };
}

test("Clear deletes nothing until the question is answered", async () => {
  const f = fixture({ count: 7, beyond_rescan: 2 });
  await f.click();
  assert.deepEqual(f.posts, []);
  assert.equal(f.dialogs.length, 1);
  assert.equal(f.dialogs[0].message, "Rescan does not bring back 2 of them.");
  assert.equal(f.dialogs[0].options.title, "Clear 7 findings?");
  await f.dialogs[0].onConfirm();
  assert.deepEqual(f.posts, [["POST", "/api/findings/clear"]]);
  assert.equal(f.resets(), 1);
});

// A row of the list stands for many findings, so the question says how many go.
for (const [name, count, which, line] of [
  ["all of them", { count: 2803, beyond_rescan: 2803 }, "Clear 2,803 findings?", "Rescan does not bring them back."],
  ["none of them", { count: 3, beyond_rescan: 0 }, "Clear 3 findings?", "Rescan can find them again."],
  ["the hidden ones too", { count: 3, beyond_rescan: 0, hidden: 2 }, "Clear 3 findings?", "Rescan can find them again. Sniper also forgets the 2 you hid."],
  // The severity and the note that somebody gave went without a word.
  ["edits and notes", { count: 1, beyond_rescan: 0, edited: 1 }, "Clear 1 finding?", "Rescan can find them again. Edits and notes are lost for good."],
  ["a single one", { count: 1, beyond_rescan: 0 }, "Clear 1 finding?", "Rescan can find them again."],
  ["a number that could not be read", null, "Clear every finding?", "This cannot be undone."],
]) {
  test(`Clear says what is lost for ${name}`, async () => {
    const f = fixture(count);
    await f.click();
    assert.deepEqual([f.dialogs[0].options.title, f.dialogs[0].message], [which, line]);
  });
}

test("An answer given after the session changed deletes nothing", async () => {
  const f = fixture({ count: 1, beyond_rescan: 0 });
  await f.click();
  f.context.workspaceStateGeneration += 1;
  await f.dialogs[0].onConfirm();
  assert.deepEqual(f.posts, []);
  assert.match(f.toasts[0][0], /session changed/);
});
