// A Scope draft must not take back what sniper-cli, an agent or another window
// saved since it began. Production save, reload and render run in a VM.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function fixture() {
  const posts = [], notices = [], toasts = [], actions = [];
  // The server: it refuses a save that began from lists it no longer has.
  const server = { scope_patterns: ["a.example.com"], excluded_scope_patterns: ["no.example.com"], http_capture_enabled: true };
  const lists = ({ scope_patterns, excluded_scope_patterns }) => JSON.stringify([scope_patterns, excluded_scope_patterns]);
  const input = () => ({ value: "" });
  const classes = new Set();
  const els = {
    searchInput: input(), websocketSearchInput: input(),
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
    "saveTargetScope", "changeSavedScope", "addHostToScope", "hostForScope", "hostMatchesScopePattern", "normalizeHostForMatching",
    "hostWithoutPort", "asciiHost", "reloadScopeUnderDraft", "renderTarget", "savedOver", "changedElsewhere", "requireOkResponse",
    "readApiErrorMessage", "formatStructuredApiErrorMessage", "currentUnsavedEdits", "keepUnsavedEdits", "restoreUnsavedEdits",
  ], {
    unsavedEdits: new Map(), sessionSearches: new Map(), proxySettingsDirty: () => false,
    state, els, document, URLSearchParams, workspaceStateGeneration: 0, console: { error() {} },
    expectedActiveSessionIdForWrite: () => null, renderInterceptStatus() {}, renderProxySettings() {},
    renderTargetScopeBlock() {}, invalidateVisibleEntriesCache() {}, scheduleRefresh() {}, writeRows() {},
    showToast: (...args) => toasts.push(args), URL, fetch: async () => ({ ok: true, json: async () => ({ ...server }) }),
    showActionToast: (...args) => actions.push(args),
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
  context.loadTargetSiteMap = async (forced) => {
    state.runtime = { ...server };
    context.syncTargetScopeDraft(forced);
    context.renderTarget();
  };
  const type = (text, editor = els.targetScopeEditor) => {
    editor.value = text;
    state[editor === els.targetScopeEditor ? "targetScopeDraft" : "targetScopeExcludeDraft"] = text;
    state.targetScopeDirty = true;
    state.targetScopeEditorSessionId = "session-a";
  };
  return { context, state, els, server, posts, notices, toasts, actions, document, type, unsaved: () => !classes.has("hidden") };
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
  f.document.activeElement = Object.assign(f.els.targetScopeEditor, { closest: () => null });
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

test("a host is added to Scope from the menu of a request, and Undo takes it out", async () => {
  const f = fixture();
  await f.context.loadTargetSiteMap();
  // The window has not read this one yet.
  f.server.scope_patterns = ["a.example.com", "cli.example.com"];
  await f.context.addHostToScope("api.example.com");
  assert.deepEqual(f.server.scope_patterns, ["a.example.com", "cli.example.com", "api.example.com"]);
  assert.deepEqual(f.server.excluded_scope_patterns, ["no.example.com"]);
  assert.equal(f.els.targetScopeEditor.value, "a.example.com\ncli.example.com\napi.example.com");
  const [message, label, undo] = f.actions[0];
  assert.deepEqual([message, label], ["Added api.example.com to Scope", "Undo"]);
  f.server.scope_patterns = [...f.server.scope_patterns, "later.example.com"];
  await undo();
  assert.deepEqual(f.server.scope_patterns, ["a.example.com", "cli.example.com", "later.example.com"]);
  f.state.activeSession = { id: "session-b" };
  await assert.rejects(undo(), /another session/);
});

test("what is typed on the Scope page is neither saved nor lost by it", async () => {
  const f = fixture();
  await f.context.loadTargetSiteMap();
  f.type("typed.example.com");
  await f.context.addHostToScope("api.example.com");
  assert.deepEqual(f.server.scope_patterns, ["a.example.com", "api.example.com"]);
  assert.equal(f.els.targetScopeEditor.value, "api.example.com\ntyped.example.com");
  assert.equal(f.unsaved(), true);
  // The draft goes on from what is saved now.
  assert.equal(await f.context.saveTargetScope({ skipReload: true }), true);
  assert.deepEqual(f.server.scope_patterns, ["api.example.com", "typed.example.com"]);
});

test("Undo fills the Scope page too while the caret is in it", async () => {
  const f = fixture();
  await f.context.loadTargetSiteMap();
  await f.context.addHostToScope("api.example.com");
  // It has the caret as soon as the page is opened.
  f.document.activeElement = Object.assign(f.els.targetScopeEditor, { closest: () => null });
  await f.actions[0][2]();
  assert.equal(f.els.targetScopeEditor.value, "a.example.com");
  assert.equal(f.unsaved(), false);
});

test("Undo leaves the same host where it was typed on the Scope page, not saved", async () => {
  const f = fixture();
  await f.context.loadTargetSiteMap();
  f.type("a.example.com\napi.example.com");
  await f.context.addHostToScope("api.example.com");
  assert.equal(f.unsaved(), false);
  await f.actions[0][2]();
  assert.deepEqual(f.server.scope_patterns, ["a.example.com"]);
  assert.equal(f.els.targetScopeEditor.value, "a.example.com\napi.example.com");
  assert.equal(f.unsaved(), true);
  assert.equal(await f.context.saveTargetScope({ skipReload: true }), true);
  assert.deepEqual(f.server.scope_patterns, ["a.example.com", "api.example.com"]);
});

test("a typed host is kept when the window leaves the session before Undo is answered", async () => {
  for (const typed of ["a.example.com\napi.example.com", "a.example.com\napi.example.com\nother.example.com"]) for (const until of ["read", "saved"]) {
    const f = fixture(), { context: c, state } = f;
    // As reloadSessionWorkspace does on the way to another session, and back.
    const show = async (id) => {
      c.keepUnsavedEdits();
      c.workspaceStateGeneration += 1;
      Object.assign(state, { activeSession: { id }, targetScopeDirty: false, targetScopeBegan: null, targetScopeEditorSessionId: null });
      if (id === "session-a") { await c.loadTargetSiteMap(true); c.restoreUnsavedEdits(); } else f.els.targetScopeEditor.value = "";
    };
    await c.loadTargetSiteMap();
    f.type(typed);
    await c.addHostToScope("api.example.com");
    const ask = c.fetch, post = c.postRuntimeSettings;
    if (until === "read") c.fetch = async (...given) => { c.fetch = ask; await show("session-b"); return ask(...given); };
    else c.postRuntimeSettings = async (...given) => { const said = await post(...given); await show("session-b"); return said; };
    await f.actions[0][2]();
    assert.deepEqual([state.activeSession.id, f.server.scope_patterns, f.els.targetScopeEditor.value], ["session-b", ["a.example.com"], ""]);
    c.postRuntimeSettings = post;
    await show("session-a");
    assert.deepEqual([f.els.targetScopeEditor.value, f.unsaved()], [typed, true], until);
    assert.equal(await c.saveTargetScope({ skipReload: true }), true, "nobody else changed it");
    assert.deepEqual(f.server.scope_patterns, typed.split("\n"));
  }
});

test("an Undo that fails leaves the host saved, and a save goes on from there", async () => {
  const f = fixture(), post = f.context.postRuntimeSettings;
  await f.context.loadTargetSiteMap();
  f.type("a.example.com\napi.example.com");
  await f.context.addHostToScope("api.example.com");
  f.context.postRuntimeSettings = async () => { throw new Error("offline"); };
  await assert.rejects(f.actions[0][2](), /offline/);
  f.context.postRuntimeSettings = post;
  f.type("a.example.com\napi.example.com\nother.example.com");
  assert.equal(await f.context.saveTargetScope({ skipReload: true }), true);
  assert.deepEqual(f.server.scope_patterns, ["a.example.com", "api.example.com", "other.example.com"]);
});

test("a typed host that was taken out again before Undo does not come back", async () => {
  const f = fixture();
  await f.context.loadTargetSiteMap();
  f.type("a.example.com\napi.example.com");
  await f.context.addHostToScope("api.example.com");
  f.type("a.example.com");
  await f.actions[0][2]();
  assert.deepEqual([f.server.scope_patterns, f.els.targetScopeEditor.value, f.unsaved()], [["a.example.com"], "a.example.com", false]);
});

test("a host that somebody else put in Scope while the menu was open is not added, and there is no Undo", async () => {
  const f = fixture();
  await f.context.loadTargetSiteMap();
  for (const line of ["api.example.com", "*.example.com"]) {
    f.server.scope_patterns = ["a.example.com", line];
    await f.context.addHostToScope("api.example.com");
    assert.deepEqual(f.server.scope_patterns, ["a.example.com", line]);
    // The page shows what was found.
    assert.equal(f.els.targetScopeEditor.value, `a.example.com\n${line}`);
  }
  Object.assign(f.server, { scope_patterns: ["a.example.com"], excluded_scope_patterns: ["api.example.com"] });
  await f.context.addHostToScope("api.example.com");
  assert.deepEqual([f.posts.length, f.actions.length], [0, 0]);
  assert.deepEqual(f.toasts.map(([message]) => message), ["api.example.com is in Scope already",
    "api.example.com is in Scope already", "Not added: api.example.com is under Out of scope."]);
});

test("the first host says when requests to the others are blocked from then on", async () => {
  const f = fixture();
  Object.assign(f.server, { scope_patterns: [], block_out_of_scope: true });
  await f.context.addHostToScope("api.example.com");
  await f.context.addHostToScope("www.example.com");
  assert.deepEqual(f.actions.map(([message]) => message), [
    "Added api.example.com to Scope. Requests to other hosts are blocked now.", "Added www.example.com to Scope"]);
});

test("a host is offered for Scope only while no line of it says anything of the host", async () => {
  const f = fixture();
  const offered = (host, ...lists) => {
    [f.state.runtime.scope_patterns, f.state.runtime.excluded_scope_patterns] = [lists[0] || [], lists[1] || []];
    return f.context.hostForScope(host);
  };
  await f.context.loadTargetSiteMap();
  assert.equal(offered("API.example.com:8443"), "api.example.com", "as a save of the Scope page keeps it");
  assert.equal(offered("https://api.example.com"), "api.example.com", "a row of Access has the scheme too");
  assert.equal(offered("[::1]:8080"), "::1");
  assert.equal(offered("api.example.com", ["www.example.com"]), "api.example.com");
  assert.equal(offered("api.example.com", ["*.example.com"]), "");
  assert.equal(offered("api.example.com", ["www.example.com"], ["api.example.com"]), "", "it would stay out");
  assert.equal(offered("*.com"), "", "a page can ask for such a name, and it would let in more than itself");
  assert.equal(offered(undefined), "");
});
