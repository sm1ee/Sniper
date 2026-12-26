// A quit and an update ask before they lose what was typed in Scope, Replace
// and Capture settings and not saved. The confirm dialog is a list of calls.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

function fixture() {
  const asked = [], sent = [], toasts = [], steps = [];
  const step = (name) => async () => { steps.push(name); };
  const state = {
    activeSession: { id: "a" }, sessions: [{ id: "a", name: "First" }, { id: "b", name: "Second" }],
    targetScopeDirty: false, matchReplaceDirty: false, matchReplaceRules: [],
  };
  const unsavedEdits = new Map();
  const context = loadFunctions([
    "flushBeforeNativeClose", "askAboutUnsavedEdits", "currentUnsavedEdits", "keepUnsavedEdits", "reportDesktopCloseBlocked",
  ], {
    state, unsavedEdits, editsToLose: "", uiSettingsSaveTimer: null, uiSettingsDirty: false, uiSettingsInFlight: false,
    currentSessionId: () => state.activeSession.id,
    proxySettingsDirty: () => Boolean(state.settingsDirty),
    showConfirmDialog: (message, confirm, options) => asked.push({ message, confirm, ...options }),
    showToast: (text) => toasts.push(text),
    window: { clearTimeout() {}, ipc: { postMessage: (message) => sent.push(message) } },
    document: { querySelectorAll: () => [] },
    flushAllPendingAnnotations: step("notes"), flushProxySettingsSaveBeforeClose: step("settings"),
    flushSequenceDraft: step("sequence"), syncReplayDraftsBeforeWorkspaceClose: step("drafts"),
    flushWsReplayTabsBeforeClose: step("websockets"), flushWorkspaceState: step("workspace"),
  });
  vm.runInContext(appSource.match(/^const ASKED_BEFORE_QUIT = .*$/m)[0].replace("const", "var"), context);
  return { context, state, unsavedEdits, asked, sent, toasts, steps };
}

test("a quit with nothing unsaved asks nothing", async () => {
  const f = fixture();
  await f.context.flushBeforeNativeClose();
  assert.equal(f.asked.length, 0);
  assert.equal(f.steps.at(-1), "workspace");
});

test("a quit asks about each place with unsaved edits, in the other sessions too", async () => {
  const f = fixture();
  Object.assign(f.state, { targetScopeDirty: true, targetScopeDraft: "example.com", settingsDirty: true });
  f.state.proxySettingsFilled = new Map([[{ value: "8081" }, { key: "value" }]]);
  f.unsavedEdits.set("b", { rules: { rules: [{ id: "r" }] } });
  f.unsavedEdits.set("deleted", { scope: { patterns: "example.net" } });
  await assert.rejects(f.context.flushBeforeNativeClose(), { message: f.context.ASKED_BEFORE_QUIT });
  assert.equal(f.asked[0].message, "Not saved:\nReplace in “Second”\nScope, Capture settings");
  assert.equal(f.asked[0].title, "Quit without saving?");
  assert.equal(f.asked[0].confirmLabel, "Quit");
  assert.ok(!f.steps.includes("websockets"), "its connections stay open while it asks");
  // The dialog says it: no notice that the quit failed beside it.
  f.context.reportDesktopCloseBlocked(f.context.ASKED_BEFORE_QUIT);
  assert.deepEqual(f.toasts, []);

  f.asked[0].confirm();
  assert.deepEqual(f.sent, ["sniper:quit"]);
  await f.context.flushBeforeNativeClose();
  assert.equal(f.asked.length, 1);
  assert.equal(f.steps.at(-1), "workspace");

  // That quit failed after all, and more was typed since.
  f.state.targetScopeDraft = "example.com\nexample.org";
  await assert.rejects(f.context.flushBeforeNativeClose());
  assert.equal(f.asked.length, 2);
});

test("a question that is cancelled leaves nothing behind that a save would not clear", async () => {
  const f = fixture();
  Object.assign(f.state, { matchReplaceDirty: true, matchReplaceRules: [{ id: "r" }] });
  await assert.rejects(f.context.flushBeforeNativeClose());
  assert.equal(f.asked[0].message, "Not saved: Replace");
  assert.equal(f.unsavedEdits.size, 0);
  f.state.matchReplaceDirty = false;
  await f.context.flushBeforeNativeClose();
  assert.equal(f.asked.length, 1);
});

test("an update asks before it starts, and its own saves do not ask", async () => {
  const f = fixture();
  Object.assign(f.state, { targetScopeDirty: true, targetScopeDraft: "example.com" });
  await f.context.flushBeforeNativeClose({ closing: false });
  assert.equal(f.asked.length, 0);
  const update = appSource.match(/^async function performSelfUpdate\(\) \{[^]*?^\}/m)[0];
  assert.ok(update.indexOf('askAboutUnsavedEdits("Update", performSelfUpdate)') < update.indexOf("aria-disabled\", \"true\")"));
  let went = 0;
  assert.equal(f.context.askAboutUnsavedEdits("Update", () => { went += 1; }), true);
  assert.equal(f.asked[0].title, "Update without saving?");
  f.asked[0].confirm();
  assert.equal(went, 1);
  assert.equal(f.context.askAboutUnsavedEdits("Update", () => {}), false);
});
