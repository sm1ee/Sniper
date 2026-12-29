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

// `sniper` in a browser tab has no quit to stop: the tab closed over the edits.
test("a browser tab asks before it closes over unsaved edits, and its connections stay while it does", () => {
  const leave = (change, { type = "beforeunload", ipc } = {}) => {
    const f = fixture(), event = { type, asked: false, preventDefault() { this.asked = true; } };
    let ended = 0;
    change(f);
    const context = loadFunctions(["flushWorkspaceStateOnUnload", "requestWorkspaceUnloadPrompt", "sessionsWithUnsavedEdits", "currentUnsavedEdits"], {
      state: f.state, unsavedEdits: f.unsavedEdits, currentSessionId: () => "a", proxySettingsDirty: () => Boolean(f.state.settingsDirty),
      window: { clearTimeout() {}, ipc },
      wsTranscriptSaveTimer: null, wsTranscriptFirstDirtyAt: 0, workspaceSaveConflictPending: false, workspaceLoaded: true,
      workspaceSaveDirty: false, workspaceSaveTimer: null, workspaceSaveInFlight: false, WORKSPACE_UNLOAD_UNSAVED_MESSAGE: "Unsaved edits",
      syncReplayDraftsBeforeWorkspaceClose() {}, disconnectWsReplayTabsOnUnload() { ended += 1; },
    });
    context.flushWorkspaceStateOnUnload(event);
    return [event.asked, ended];
  };
  assert.deepEqual(leave(() => {}), [false, 0]);
  assert.deepEqual(leave((f) => { f.state.targetScopeDirty = true; }), [true, 0]);
  assert.deepEqual(leave((f) => { f.state.matchReplaceDirty = true; }), [true, 0]);
  assert.deepEqual(leave((f) => { f.state.settingsDirty = true; f.state.proxySettingsFilled = new Map(); }), [true, 0]);
  assert.deepEqual(leave((f) => { f.unsavedEdits.set("b", { rules: {} }); }), [true, 0]);
  assert.deepEqual(leave((f) => { f.unsavedEdits.set("deleted", { rules: {} }); }), [false, 0]);
  assert.deepEqual(leave((f) => { f.state.targetScopeDirty = true; }, { ipc: {} }), [false, 0], "the desktop app asks by itself");
  assert.deepEqual(leave((f) => { f.state.targetScopeDirty = true; }, { type: "pagehide" }), [false, 1]);
});

// A session that was shown for the first time looked empty: it had the search of
// the one before it.
test("each session has the search that was typed in it", async () => {
  const state = { activeSession: { id: "a" }, sessions: [], matchReplaceRules: [], query: "kettle", websocketQuery: "chat", websocketFrameQuery: "price" };
  const els = { searchInput: { value: "kettle " }, websocketSearchInput: { value: "chat" }, websocketFrameSearch: { value: "price" } };
  let next = "a", listed;
  const nothing = ["loadIntercepts", "loadResponseIntercepts", "loadInterceptRules", "loadWebsockets", "loadEventLog", "loadMatchReplaceRules",
    "loadSequences", "loadTargetSiteMap", "refreshScannerQuickToggle", "loadSettings", "loadWorkspaceState", "connectEvents", "renderToolPanels",
    "resetSessionScopedUiState", "scheduleUiSettingsSave", "proxySettingsDirty"];
  const context = loadFunctions(["reloadSessionWorkspace", "keepUnsavedEdits", "currentUnsavedEdits", "showSearches", "restoreUnsavedEdits"], {
    state, els, unsavedEdits: new Map(), sessionSearches: new Map(), workspaceStateGeneration: 1, currentSessionId: () => state.activeSession.id,
    loadSessions: async () => { state.activeSession = { id: next }; },
    loadTransactions: async () => { listed = [state.query, state.websocketQuery, state.websocketFrameQuery]; },
    ...Object.fromEntries(nothing.map((name) => [name, () => {}])),
  });
  const show = async (id) => {
    next = id;
    await context.reloadSessionWorkspace({ cleanupBeforeReset: false });
    return [els.searchInput.value, ...listed];
  };
  assert.deepEqual(await show("b"), ["", "", "", ""]);
  assert.equal(els.websocketFrameSearch.value, "");
  els.searchInput.value = "tray";
  assert.deepEqual(await show("a"), ["kettle ", "kettle", "chat", "price"]);
  assert.equal(els.websocketFrameSearch.value, "price");
  assert.deepEqual(await show("b"), ["tray", "tray", "", ""]);
  // The session on screen is only read again: what is typed meanwhile stays.
  context.loadSettings = () => { els.searchInput.value = "trays"; };
  assert.equal((await show("b"))[0], "trays");
});
