// Whatever led to another screen, or took its own button away, left the focus on
// nothing: the next Tab began at the top of the page.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const page = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");

// A page of a few elements, each a box of 10 by 10 at a height of its own.
function screen() {
  const document = { body: { name: "body" }, elementFromPoint: (x, y) => y >= 0 && all.find((item) => !item.gone && item.top <= y && y < item.top + 10) || null };
  const all = [];
  const make = (name, parent, { marked = false, control = false, inside = null, nav = false, top = all.length * 10 } = {}) => {
    const item = {
      name, parentElement: parent, isConnected: true, disabled: false, gone: false, top, marked, control,
      getClientRects: () => item.gone || !item.isConnected ? [] : [{ left: 0, top, bottom: top + 10, width: 10, height: 10 }],
      getBoundingClientRect: () => ({ top: 0, bottom: 300 }),
      querySelectorAll: (query) => all.filter((it) => (query === "[data-goes-on]" ? it.marked : it.control) && it.isIn(item)),
      querySelector: (query) => inside && query.startsWith(".cm-content") && { name: inside, focus() { document.activeElement = this; }, getClientRects: () => [{}] },
      isIn: (other) => { for (let at = parent; at; at = at.parentElement) if (at === other) return true; return false; },
      closest: () => nav ? item : null,
      contains: (other) => other === item,
      focus(options) { assert.equal(options.preventScroll, true); document.activeElement = item; },
    };
    all.push(item);
    return item;
  };
  const main = make("main", null);
  document.querySelector = () => main;
  document.activeElement = document.body;
  const context = loadFunctions(["goOnHere"], { document, getComputedStyle: (item) => ({ visibility: item.unseen ? "hidden" : "visible" }) });
  return { document, main, make, go: (from) => { context.goOnHere(from); return document.activeElement.name; } };
}

test("the focus goes to what the screen is for, or to its first control in view", () => {
  const led = screen();
  led.make("Intercept", led.main, { control: true, nav: true });
  led.make("Search", led.main, { control: true });
  const list = led.make("list", led.main, { marked: true });
  led.make("request", led.main, { marked: true, inside: "editor" });
  assert.equal(led.go(), "list");
  led.document.activeElement = led.document.body;
  list.gone = true;
  assert.equal(led.go(), "editor");

  const plain = screen();
  plain.make("Intercept", plain.main, { control: true, nav: true });
  plain.make("scrolled away", plain.main, { control: true, top: -40 });
  plain.make("off", plain.main, { control: true }).disabled = true;
  plain.make("first", plain.main, { control: true });
  assert.equal(plain.go(), "first");
});

test("a focus that is still on something stays there", () => {
  const f = screen();
  const field = f.make("field", f.main, { control: true });
  f.make("list", f.main, { marked: true });
  f.document.activeElement = field;
  assert.equal(f.go(), "field");
  // WebKit takes it from one that went off or away only with the next frame.
  field.disabled = true;
  assert.equal(f.go(), "list");
  f.document.activeElement = field;
  field.disabled = false;
  field.gone = true;
  assert.equal(f.go(), "list");
});

test("a button that took itself away gives the focus to what is nearest, and one that stayed has it", () => {
  const f = screen();
  f.make("elsewhere", f.main, { marked: true });
  const pane = f.make("pane", f.main), bar = f.make("bar", pane);
  f.make("rules", pane, { marked: true });
  const save = f.make("Save", bar, { control: true });
  assert.equal(f.go(save), "Save");
  f.document.activeElement = f.document.body;
  save.gone = true;
  assert.equal(f.go(save), "rules");
  // Save in Replace keeps its place in the row.
  f.document.activeElement = f.document.body;
  save.gone = false;
  save.unseen = true;
  assert.equal(f.go(save), "rules");
  f.document.activeElement = f.document.body;
  save.isConnected = false;
  assert.equal(f.go(save), "elsewhere");
});

test("the buttons that go away by their own work ask where to go on", () => {
  for (const button of ["saveMatchReplaceRuleButton", "deleteMatchReplaceRuleButton"]) assert.ok(appSource.includes(`onClickWithProgress(els.${button}, `), button);
  const save = appSource.match(/^  els\.saveProxySettingsButton\.addEventListener[^]*?^  \}\);/m)[0];
  assert.match(save, /const hadFocus = [^]*disabled = true;[^]*syncCaptureSettingsForm\(\);\s*if \(hadFocus\) goOnHere\(els\.saveProxySettingsButton\);/);
});

test("an act that leads to a screen takes the focus along once, and a press of a tab does not", async () => {
  const state = { activeTool: "proxy", activeProxyTab: "http-history" };
  let went = 0, back = 0;
  const c = loadFunctions(["setActiveTool", "setActiveProxyTab", "goOnWhereLed"], {
    state, goOnHere: () => { went += 1; }, takeCaretBack: () => { back += 1; }, sanitizeActiveTool: (tool) => tool, sanitizeActiveProxyTab: (tab) => tab,
    closeScannerSettings() {}, invalidateFindingNavigation() {}, scheduleUiSettingsSave() {},
  });
  const draw = async () => { c.goOnWhereLed(); await null; await null; const count = went; went = 0; return count; };
  c.setActiveTool("replay", { byTab: true });
  assert.equal(await draw(), 0);
  assert.equal(back, 1);
  c.setActiveTool("fuzzer");
  assert.equal(await draw(), 1);
  assert.equal(await draw(), 0);
  assert.equal(back, 1);
  c.setActiveProxyTab("findings");
  assert.equal(await draw(), 1);
  c.setActiveProxyTab("findings");
  assert.equal(await draw(), 0, "it was there");
  for (const name of ["renderToolPanels", "renderProxyPanels"]) {
    assert.match(appSource.match(new RegExp(`^function ${name}\\([^]*?^}`, "m"))[0], /goOnWhereLed\(\)/, name);
  }
  const tabs = appSource.match(/^  \(els\.scanTabs \|\| \[\]\)\.forEach[^]*?if \(state\.activeProxyTab === "intercept"\)/m)[0];
  assert.equal(tabs.match(/setActive\w+\(/g).length, tabs.match(/\{ byTab: true \}\)/g).length);
});

test("what a screen is for is marked, one time where a screen has one", () => {
  for (const id of ["trafficRegion", "interceptQueueShell", "replayRequestCM", "wsMessageCM",
    "input-value", "fuzzerRequestCM", "serviceMapViewport", "eventLogList"]) {
    assert.match(page, new RegExp(`<[^>]*id="${id}"[^>]*\\sdata-goes-on>`), id);
  }
  for (const name of ["TCP connections", "WebSocket connections", "Findings", "OAST callbacks"]) {
    assert.match(page, new RegExp(`<div class="history-table-shell" tabindex="0" aria-label="${name}" data-goes-on>`), name);
  }
  assert.match(fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8"), /^\.history-table-shell:focus-visible \{ outline: 1px/m);
  // In a list whose rows have buttons it is that of the chosen row.
  for (const name of ["match-replace-edit-rule", "seq-select"]) assert.match(appSource, new RegExp(`class="${name}"[^\\n]*\\$\\{\\w+ && " data-goes-on"\\}>`), name);
});

// What a person typed in Replay went on in the Fuzzer's request when the agent
// showed that, and a Space or an Enter pressed what had the focus there.
function typing() {
  const f = screen(), listeners = new Set();
  const listen = (type, act, { signal }) => {
    const listener = { type, act };
    listeners.add(listener);
    signal.addEventListener("abort", () => listeners.delete(listener));
  };
  f.document.addEventListener = listen;
  let anchorNode = null;
  const c = loadFunctions(["letGoOfKeys", "leaveCaret", "caretField", "caretEditor"], {
    state: {}, document: f.document, caretsLeft: new Map(), saveContentEditableCaret() {}, AbortController, isSelectableTextTarget: (item) => !!item?.types,
    window: { getSelection: () => ({ anchorNode, removeAllRanges() { anchorNode = null; } }), addEventListener: (type, act, options) => listen(`${type} after all`, act, options) },
  });
  const tell = (type, event) => { for (const listener of [...listeners]) if (listener.type === type) listener.act(event); };
  const part = (name, parent, types = false) => Object.assign(f.make(name, parent), {
    types, matches: () => false, blur() { f.document.activeElement = f.document.body; },
    contains(other) { return other === this || !!other?.isIn?.(this); },
  });
  return {
    ...f, part, listeners, letGoOfKeys: c.letGoOfKeys,
    // What a text stands in: `editor` is the editor around it, if there is one.
    caretIn(editor) { anchorNode = { nodeType: 3, parentElement: { closest: () => editor } }; },
    caret: () => !!anchorNode,
    // Whether the key is held back. The page takes the arrows.
    press(key, { taken = key.startsWith("Arrow"), ...more } = {}) {
      const event = { key, ...more, defaultPrevented: taken, preventDefault() { event.held = true; }, stopImmediatePropagation() { event.stopped = true; } };
      tell("keydown", event);
      if (!event.stopped) tell("keydown after all", event);
      return !!(event.held && event.stopped);
    },
    goes: (type) => tell(type),
  };
}

test("a screen that changes by itself takes the keys of who types there", () => {
  const f = typing(), pane = f.part("pane", f.main), field = f.part("field", pane, true);
  f.caretIn(field);
  f.document.activeElement = field;
  f.letGoOfKeys();
  assert.deepEqual([f.document.activeElement.name, f.caret(), f.listeners.size], ["field", true, 0], "in view, and what it is in stayed");
  f.letGoOfKeys(pane);
  assert.deepEqual([f.document.activeElement.name, f.caret()], ["body", false], "in view, and something else is in it");
  assert.deepEqual(["Enter", "Delete", "Backspace", "a", "Tab", "Escape"].map((key) => f.press(key)), [true, true, true, false, false, false]);
  assert.deepEqual([f.press("ArrowDown"), f.press("Backspace")], [false, true], "an arrow is typed as unseeing as a letter");
  f.goes("focusin");
  assert.deepEqual([f.press("Enter"), f.listeners.size], [false, 0], "who goes on somewhere has the keys back");

  f.document.activeElement = field;
  field.gone = true;
  f.letGoOfKeys();
  assert.deepEqual([f.document.activeElement.name, f.press("Enter")], ["body", true]);
  f.goes("pointerdown");
  assert.equal(f.listeners.size, 0);
});

// WebKit leaves the focus on nothing after a click on Send: Cmd+Enter then
// forwarded the held message that the agent had just shown, and Backspace hid a finding.
test("a screen that changes by itself takes the keys of who has the focus on nothing", () => {
  const f = typing(), pane = f.part("pane", f.main);
  f.letGoOfKeys();
  assert.deepEqual([f.press("Enter", { metaKey: true }), f.press("Backspace"), f.press("a"), f.press("Meta")], [true, true, false, false]);
  assert.equal(f.press("Enter", { metaKey: true }), true, "the second time too");
  f.press("ArrowDown", { taken: false });
  assert.equal(f.press("Backspace"), true, "nothing there took that arrow");
  f.press("ArrowDown");
  assert.deepEqual([f.press("Backspace"), f.listeners.size], [false, 0], "who goes down the new list sees what they hide");

  f.letGoOfKeys(pane);
  assert.equal(f.press("Backspace"), true);
  f.goes("pointerdown");
  assert.equal(f.press("Backspace"), false);
  pane.gone = true;
  f.letGoOfKeys(pane);
  assert.equal(f.listeners.size, 0, "what changed is not on screen");

  // After that click, WebKit writes on in the editor that has the caret.
  pane.gone = false;
  const editor = f.part("editor", pane, true);
  f.caretIn(editor);
  f.letGoOfKeys();
  assert.deepEqual([f.caret(), f.listeners.size], [true, 0], "the same text is on screen");
  f.letGoOfKeys(pane);
  assert.deepEqual([f.caret(), f.press("Backspace")], [false, true], "another text is there");
  f.goes("focusin");
  // A text that is only selected can still be copied.
  f.caretIn(null);
  f.letGoOfKeys();
  assert.equal(f.caret(), true);
});

test("a button or a list that keeps the focus keeps its own keys, and no other", () => {
  const f = typing(), pane = f.part("pane", f.main), list = f.part("list", f.main);
  f.document.activeElement = list;
  f.letGoOfKeys(pane);
  assert.equal(f.document.activeElement.name, "list");
  assert.deepEqual([f.press("Enter"), f.press("Enter", { metaKey: true }), f.press("Enter", { ctrlKey: true }), f.press("Delete")], [false, true, true, true]);
  f.press("ArrowDown");
  assert.equal(f.press("Enter", { metaKey: true }), false);
  pane.gone = true;
  f.letGoOfKeys(pane);
  assert.equal(f.listeners.size, 0, "what changed is not on screen");
});

test("what the agent shows by itself takes no focus along, and a press of its step does", async () => {
  for (const byItself of [true, false]) {
    const did = [], state = { activeTool: "fuzzer", activeProxyTab: "intercept", activeReplayTabId: "a", selectedSequenceId: "q1", sequenceDefinitions: [{ id: "q2" }] };
    const card = { name: "sequence" };
    const tab = (dataset) => ({ dataset, click: () => { did.push("click"); state.activeTool = dataset.tool; } });
    const c = loadFunctions(["openAgentScreen", "openAgentTab", "openAgentSequence", "openReplayTab", "jumpToTransaction", "setActiveTool", "setActiveProxyTab", "goOnWhereLed"], {
      state, els: {}, workspaceStateGeneration: 0, mainTabs: [tab({ tool: "sequence" })], AGENT_SCREENS: { sequence: ["sequence"] }, accessController: null,
      document: { querySelector: () => card }, handleSequenceActionError: assert.fail,
      sanitizeActiveTool: (tool) => tool, sanitizeActiveProxyTab: (name) => name, closeScannerSettings() {}, invalidateFindingNavigation() {}, scheduleUiSettingsSave() {},
      replayTabById: (id) => ({ id }), getActiveReplayTab: () => null, preserveActiveHttpReplayDraftBeforeNavigation: () => true, scheduleWorkspaceStateSave() {}, renderReplay() {},
      currentSessionId: () => "s", scheduleHistoryDetailLoading() {}, loadTransactionDetail: async () => null,
      renderToolPanels: () => c.goOnWhereLed(),
      selectSequence: async () => { did.push("sequence"); },
      goOnHere: () => did.push("goes on"), takeCaretBack: () => did.push("goes back"),
      letGoOfKeys: (place) => { state.ledToScreen = null; did.push(place ? `lets go of ${place.name}` : "lets go"); }, letGoOfReplayKeys: () => did.push("lets go of Replay"),
    });
    const after = async (act) => { did.length = 0; await act(); await null; await null; return did.join(", "); };
    assert.equal(await after(() => c.openAgentTab("b", byItself)), byItself ? "lets go of Replay, lets go" : "goes on");
    assert.equal(await after(() => c.jumpToTransaction("r1", byItself)), byItself ? "lets go" : "goes on");
    assert.equal(await after(() => c.openAgentScreen("sequence", "q2", byItself)), byItself ? "click, lets go, lets go of sequence, sequence" : "click, goes on, sequence");
    if (!byItself) continue;
    // Cmd+Enter goes on where nothing changed for it.
    assert.equal(await after(() => c.openAgentScreen("sequence", null, true)), "click");
    await c.openAgentTab("b", true);
    assert.equal(await after(() => c.openAgentTab("b", true)), "");
    assert.equal(await after(() => c.openAgentTab("a", true)), "lets go of Replay");
  }
});

// It pressed the first button of the page, which sorted the list with the next Space.
test("the list of sessions takes the focus from who opens it, and not when the agent shows it", async () => {
  for (const byItself of [true, false]) {
    let went = 0;
    const body = {}, state = { activeTool: "replay", activeProxyTab: "intercept" };
    const c = loadFunctions(["openAgentScreen", "toggleSessionPage", "setActiveTool", "goOnWhereLed", "letGoOfKeys", "leaveCaret", "caretField", "caretEditor"], {
      state, goOnHere: () => { went += 1; }, mainTabs: [], AbortController, isSelectableTextTarget: () => false,
      document: { body, activeElement: body, addEventListener() {} }, window: { getSelection: () => ({}), addEventListener() {} },
      sanitizeActiveTool: (tool) => tool, closeScannerSettings() {}, invalidateFindingNavigation() {}, scheduleUiSettingsSave() {},
      renderToolPanels: () => c.goOnWhereLed(), loadSessions: async () => {}, handleWorkspaceActionError: assert.fail, setSessionPageView() {},
    });
    c.openAgentScreen("sessions", null, byItself);
    await null;
    await null;
    assert.deepEqual([state.activeTool, went], ["dashboard", byItself ? 0 : 1]);
    c.goOnWhereLed();
    await null;
    assert.equal(went, byItself ? 0 : 1, "nor with the next drawing");
  }
});

test("a rule that is deleted elsewhere leaves the keys to no other rule", async () => {
  let lost = 0;
  const editor = {}, rules = [{ id: "b" }];
  const state = { matchReplaceRules: [], selectedMatchReplaceRuleId: "a", activeTool: "proxy" };
  const { loadMatchReplaceRules } = loadFunctions(["loadMatchReplaceRules", "readMatchReplaceRules", "jsonArray", "matchReplaceRuleUnsaved", "canonicalMatchReplaceRule"], {
    state, workspaceStateGeneration: 0, currentSessionId: () => "s", getMatchReplaceSaveOwner: () => ({}), sessionQueryPath: (path) => path,
    fetch: async () => ({ ok: true, json: async () => rules }), requireOkResponse: async () => {}, renderMatchReplaceRules() {},
    document: { getElementById: () => ({ parentElement: editor }) },
    letGoOfKeys: (place) => { assert.equal(place, editor); assert.equal(state.selectedMatchReplaceRuleId, "a"); lost += 1; },
  });
  await loadMatchReplaceRules();
  assert.deepEqual([state.selectedMatchReplaceRuleId, lost], ["b", 1]);
  await loadMatchReplaceRules();
  assert.equal(lost, 1, "it is still there");
});

test("a tab that is pressed leaves no caret in the editor that goes out of view", () => {
  const document = { body: {} }, editor = { matches: () => false }, text = { nodeType: 3 };
  let at, gone = 0;
  const c = loadFunctions(["setActiveTool", "setActiveProxyTab", "leaveCaret", "caretField", "caretEditor"], {
    state: { activeTool: "replay", activeProxyTab: "http-history" }, document, caretsLeft: new Map(), saveContentEditableCaret() {},
    window: { getSelection: () => ({ anchorNode: at, removeAllRanges() { gone += 1; } }) },
    sanitizeActiveTool: (tool) => tool, sanitizeActiveProxyTab: (tab) => tab,
    closeScannerSettings() {}, invalidateFindingNavigation() {}, scheduleUiSettingsSave() {},
  });
  const inside = (parent) => ({ ...text, parentElement: { closest: () => parent } });
  // A text that is only selected, in the conversation of the agent for one, stays selected.
  for (const [anchorNode, left] of [[inside(editor), 1], [{ nodeType: 1, closest: () => editor }, 1], [inside(null), 0], [null, 0]]) {
    at = anchorNode;
    for (const [set, to, back] of [["setActiveTool", "fuzzer", "replay"], ["setActiveProxyTab", "intercept", "http-history"]]) {
      gone = 0;
      c[set](to, { byTab: true });
      assert.equal(gone, left);
      c[set](back, { byTab: true });
    }
  }
});

// What was typed after a look at another tool was lost: the caret was taken as Replay
// was left, or it would have been written there unseen, and nobody gave it back.
test("a press of the tab of a screen that was left gives its editor the caret back", async () => {
  const body = { name: "nothing" }, document = { body, activeElement: body, addEventListener() {} };
  const state = { activeTool: "replay", activeProxyTab: "intercept" };
  const placed = [];
  let anchorNode = null;
  const editor = (name, tool, { view = true, readOnly = false } = {}) => ({
    name, textContent: "GET /", view: view && { state: { doc: { text: "GET /", eq(other) { return other.text === this.text; } } } },
    matches: () => readOnly, blur() { document.activeElement = body; },
    getClientRects: () => (state.activeTool === tool ? [{}] : []),
    focus(options) { assert.equal(options.preventScroll, true); document.activeElement = this; anchorNode = inside(this); },
  });
  const inside = (parent) => ({ nodeType: 3, parentElement: { closest: () => parent } });
  const c = loadFunctions(["setActiveTool", "setActiveProxyTab", "goOnWhereLed", "leaveCaret", "caretField", "caretEditor", "takeCaretBack", "letGoOfKeys"], {
    state, document, caretsLeft: new Map(), AbortController, isSelectableTextTarget: () => true, goOnHere: () => assert.fail("no act led here"),
    window: { getSelection: () => ({ anchorNode, removeAllRanges() { anchorNode = null; } }), CM: { EditorView: { findFromDOM: (item) => item.view || null } } },
    saveContentEditableCaret: () => 3, restoreContentEditableCaret: (item, place) => placed.push(`${item.name} ${place}`),
    sanitizeActiveTool: (tool) => tool, sanitizeActiveProxyTab: (tab) => tab,
    closeScannerSettings() {}, invalidateFindingNavigation() {}, scheduleUiSettingsSave() {},
  });
  const show = async (tool, byItself = false) => {
    c.setActiveTool(tool, { byTab: true });
    c.goOnWhereLed();
    if (byItself) c.letGoOfKeys();
    await null;
    await null;
    // WebKit takes the focus from what is out of view with the next frame.
    if (document.activeElement !== body && !document.activeElement.getClientRects().length) document.activeElement = body;
    return document.activeElement.name;
  };
  // A click on a tab takes the focus from the editor, and the caret stays there.
  const typeIn = (item) => { document.activeElement = body; anchorNode = inside(item); };
  const replay = editor("Replay", "replay"), fuzzer = editor("Fuzzer", "fuzzer"), message = editor("message", "map", { view: false });

  typeIn(replay);
  assert.equal(await show("fuzzer"), "nothing");
  assert.equal(anchorNode, null, "nothing is written in a hidden editor");
  typeIn(fuzzer);
  assert.equal(await show("replay"), "Replay");
  assert.equal(await show("fuzzer"), "Fuzzer", "each tool has its own");
  assert.equal(await show("tools"), "nothing");

  assert.equal(await show("replay", true), "nothing", "the agent shows it");
  assert.equal(await show("fuzzer", true), "nothing");
  assert.equal(await show("replay"), "Replay", "and the person comes back");

  assert.equal(await show("tools"), "nothing");
  document.activeElement = { name: "the field of the agent", getClientRects: () => [{}] };
  assert.equal(await show("replay"), "the field of the agent");

  typeIn(replay);
  await show("tools");
  replay.view.state.doc = { ...replay.view.state.doc, text: "POST /" };
  assert.equal(await show("replay"), "nothing", "another text is there");

  // The message of a WebSocket is no CodeMirror, which finds its place by itself.
  await show("map");
  typeIn(message);
  await show("replay");
  assert.deepEqual([await show("map"), placed], ["message", ["message 3"]]);

  const answer = editor("answer", "logger", { readOnly: true });
  await show("logger");
  typeIn(answer);
  await show("map");
  document.activeElement = body;
  assert.equal(await show("logger"), "nothing", "nobody types there, and the arrows are the list's");
});

// It was lost in the Input of Tools and in the search field of HTTP.
test("a press of the tab of a screen that was left gives its field the focus back", async () => {
  const body = {}, document = { body, activeElement: body, addEventListener() {} };
  const state = { activeTool: "tools", activeProxyTab: "http-history", fieldLeft: null };
  let drawn = "tools";
  const item = (name, tool, more = {}) => ({
    name, tool, value: "ab", types: true, closest: (selector) => (selector === "main" && tool ? {} : null),
    getClientRects: () => (!tool || drawn === tool ? [{}] : []),
    blur() { state.fieldLeft = this; document.activeElement = body; },
    focus(options) { assert.equal(options.preventScroll, true); document.activeElement = this; }, ...more,
  });
  const c = loadFunctions(["setActiveTool", "goOnWhereLed", "leaveCaret", "caretField", "caretEditor", "takeCaretBack", "letGoOfKeys"], {
    state, document, caretsLeft: new Map(), AbortController, isSelectableTextTarget: (it) => !!it?.types, goOnHere: () => assert.fail("no act led here"),
    window: { getSelection: () => ({ anchorNode: null, removeAllRanges() {} }), addEventListener() {} },
    saveContentEditableCaret: () => null, restoreContentEditableCaret() {}, sanitizeActiveTool: (tool) => tool,
    closeScannerSettings() {}, invalidateFindingNavigation() {}, scheduleUiSettingsSave() {},
  });
  const show = async (tool, { by = "press", itself = false } = {}) => {
    // WebKit takes the focus from what has it before the click, and a shortcut leaves it.
    if (by === "press" && document.activeElement !== body) document.activeElement.blur();
    c.setActiveTool(tool, { byTab: true });
    drawn = tool;
    c.goOnWhereLed();
    if (itself) c.letGoOfKeys();
    await null;
    await null;
    if (document.activeElement !== body && !document.activeElement.getClientRects().length) document.activeElement.blur();
    return document.activeElement.name;
  };
  const input = item("Input", "tools"), search = item("search", "proxy"), list = item("list", "proxy", { value: undefined, types: false });
  document.activeElement = input;
  assert.equal(await show("proxy"), undefined);
  document.activeElement = search;
  assert.equal(await show("tools"), "Input");
  assert.equal(await show("proxy", { by: "shortcut" }), "search", "each tool has its own");
  assert.equal(await show("tools", { itself: true }), undefined, "the agent shows it");
  assert.equal(await show("replay"), undefined);
  assert.equal(await show("tools"), "Input", "and the person comes back");

  await show("replay");
  input.value = "abc";
  await show("logger");
  assert.equal(await show("tools"), undefined, "another text is there");

  // They went on in the list, and the arrows are that one's.
  await show("proxy");
  search.blur();
  document.activeElement = list;
  await show("tools");
  assert.equal(await show("proxy"), undefined);

  // A field that is there whatever tool is shown has the focus where it was given.
  document.activeElement = item("the field of the agent", null);
  await show("tools");
  assert.equal(await show("proxy"), undefined);
  assert.match(appSource, /^document\.addEventListener\("focusout", \(\{ target \}\) => \{ state\.fieldLeft = target; \}\);$/m);
});
