// A Scope draft must not take back what sniper-cli, an agent or another window
// saved since it began. Production save, reload and render run in a VM.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function fixture() {
  const posts = [], notices = [], toasts = [];
  // The server: it refuses a save that began from lists it no longer has.
  const server = { scope_patterns: ["a.example.com"], excluded_scope_patterns: ["no.example.com"], http_capture_enabled: true };
  const lists = ({ scope_patterns, excluded_scope_patterns }) => JSON.stringify([scope_patterns, excluded_scope_patterns]);
  const input = () => ({ value: "" });
  const classes = new Set();
  const els = {
    targetScopeEditor: input(), targetScopeExcludeEditor: input(), targetTree: { dataset: {}, querySelectorAll: () => [] },
    saveTargetScopeButton: { classList: { toggle: (name, on) => { if (on) classes.add(name); else classes.delete(name); } } },
  };
  const state = {
    activeTool: "target", activeSession: { id: "session-a" }, runtime: null, targetSiteMap: [],
    targetExpandedHosts: new Set(), targetScopeDraft: "", targetScopeExcludeDraft: "", targetScopeDirty: false,
    targetScopeBegan: null,
  };
  const document = { activeElement: null };
  const context = loadFunctions([
    "currentSessionId", "sessionQueryPath", "formatScopePatternsText", "scopePatternLines", "scopeLists", "syncTargetScopeDraft",
    "saveTargetScope", "reloadScopeUnderDraft", "renderTarget", "savedOver", "changedElsewhere", "requireOkResponse",
    "readApiErrorMessage", "formatStructuredApiErrorMessage",
  ], {
    state, els, document, URLSearchParams, workspaceStateGeneration: 0, console: { error() {} },
    expectedActiveSessionIdForWrite: () => null, renderInterceptStatus() {}, renderProxySettings() {},
    renderTargetScopeBlock() {}, invalidateVisibleEntriesCache() {}, scheduleRefresh() {}, writeRows() {},
    showToast: (...args) => toasts.push(args),
    showChangedElsewhere: (message, reload) => notices.push({ message, reload }),
    postRuntimeSettings: async (_path, body) => {
      posts.push(body);
      const { expected_scopes: expected } = body;
      if (expected && !expected.some((scope) => lists(scope) === lists(server))) {
        return { ok: false, status: 409, headers: { get: () => "application/json" }, clone() { return this; },
          json: async () => ({ code: "CHANGED_ELSEWHERE", error: "The scope was changed elsewhere, so nothing was saved." }) };
      }
      const { scope_patterns, excluded_scope_patterns } = JSON.parse(JSON.stringify(body));
      Object.assign(server, { scope_patterns, excluded_scope_patterns });
      return { ok: true, status: 200, json: async () => ({ ...server }) };
    },
  });
  // The read alone; what it does with a draft has tests of its own.
  context.loadTargetSiteMap = async () => {
    state.runtime = { ...server };
    context.syncTargetScopeDraft();
    context.renderTarget();
  };
  const type = (text, editor = els.targetScopeEditor) => {
    editor.value = text;
    state[editor === els.targetScopeEditor ? "targetScopeDraft" : "targetScopeExcludeDraft"] = text;
    state.targetScopeDirty = true;
    state.targetScopeEditorSessionId = "session-a";
  };
  return { context, state, els, server, posts, notices, toasts, document, type, unsaved: () => !classes.has("hidden") };
}

test("a save does not take back an exclusion made elsewhere, and Reload keeps both", async () => {
  const f = fixture();
  await f.context.loadTargetSiteMap();
  f.type("a.example.com\nperson.example.com");
  f.server.excluded_scope_patterns = ["no.example.com", "pay.example.com"];
  // The window reads it and leaves the draft alone.
  await f.context.loadTargetSiteMap();

  assert.equal(await f.context.saveTargetScope({ skipReload: true }), false);
  assert.deepEqual(f.server.excluded_scope_patterns, ["no.example.com", "pay.example.com"]);
  assert.equal(f.els.targetScopeEditor.value, "a.example.com\nperson.example.com");
  assert.equal(f.notices[0].message, "The scope was changed elsewhere, so nothing was saved.");

  await f.notices[0].reload();
  assert.equal(f.els.targetScopeEditor.value, "a.example.com\nperson.example.com");
  assert.equal(f.els.targetScopeExcludeEditor.value, "no.example.com\npay.example.com");
  assert.equal(f.unsaved(), true);
  assert.equal(await f.context.saveTargetScope({ skipReload: true }), true);
  assert.deepEqual(f.server.scope_patterns, ["a.example.com", "person.example.com"]);
  assert.deepEqual(f.server.excluded_scope_patterns, ["no.example.com", "pay.example.com"]);
});

test("Reload takes away what was removed on either side of the same list", async () => {
  const f = fixture();
  f.server.scope_patterns = ["a.example.com", "b.example.com", "c.example.com"];
  await f.context.loadTargetSiteMap();
  f.type("a.example.com\nc.example.com\nmine.example.com");
  f.server.scope_patterns = ["a.example.com", "b.example.com", "theirs.example.com"];
  await f.context.saveTargetScope({ skipReload: true });
  await f.notices[0].reload();
  assert.equal(f.els.targetScopeEditor.value, "a.example.com\ntheirs.example.com\nmine.example.com");
});

test("a draft typed into a field that still shows the older lists began from those", async () => {
  const f = fixture();
  await f.context.loadTargetSiteMap();
  // The field with the caret keeps its text when a newer scope is read.
  f.state.targetScopeEditorSessionId = "session-a";
  f.els.targetScopeEditor.closest = () => null;
  f.document.activeElement = f.els.targetScopeEditor;
  f.server.scope_patterns = ["a.example.com", "cli.example.com"];
  await f.context.loadTargetSiteMap();
  assert.equal(f.els.targetScopeEditor.value, "a.example.com");
  f.type("a.example.com\nperson.example.com");
  assert.equal(await f.context.saveTargetScope({ skipReload: true }), false);
  assert.deepEqual(f.server.scope_patterns, ["a.example.com", "cli.example.com"]);
});

test("a window's own saves, one after the other or both under way, are not taken for another's", async () => {
  const f = fixture();
  await f.context.loadTargetSiteMap();
  f.type("one.example.com");
  const first = f.context.saveTargetScope({ skipReload: true });
  f.type("two.example.com");
  await Promise.all([first, f.context.saveTargetScope({ skipReload: true })]);
  f.type("three.example.com");
  assert.equal(await f.context.saveTargetScope({ skipReload: true }), true);
  assert.deepEqual(f.server.scope_patterns, ["three.example.com"]);
  assert.equal(f.notices.length, 0);
});
