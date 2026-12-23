// Cmd+Enter sends in Replay and forwards in Intercept. The editor's own
// Cmd+Enter puts a blank line below the cursor, which ends a request's headers:
// the rest of them went out as its body.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const bundle = vm.createContext({ console, setTimeout, clearTimeout });
vm.runInContext(fs.readFileSync(path.join(__dirname, "../web/codemirror.bundle.js"), "utf8"), bundle);

test("an editor leaves the app's chords to the app", () => {
  const { CM } = bundle;
  const c = loadFunctions(["createBaseExtensions"], { CM, sniperCMTheme: [], lineEndings: { recorded: () => false } });
  const state = CM.EditorState.create({ doc: "GET / HTTP/1.1\nHost: example.com", extensions: c.createBaseExtensions() });
  const keys = Array.from(state.facet(CM.keymap)).flatMap((list) => Array.from(list, ({ key }) => key));
  assert.ok(keys.includes("Enter") && keys.includes("Mod-z"), "it still edits");
  assert.deepEqual(keys.filter((key) => ["Mod-Enter", "Mod-i", "Mod-r", "Mod-k", "Mod-1"].includes(key)), []);
});

// The browser's own Select all takes the lines that are drawn: Cmd+C then gave
// 342 characters of a body of 48,889.
test("Cmd+A takes all of a read-only pane, drawn or not", () => {
  const { CM } = bundle;
  const c = loadFunctions(["createBaseExtensions"], { CM, sniperCMTheme: [] });
  const view = {
    state: CM.EditorState.create({ doc: "line\n".repeat(5000), extensions: c.createBaseExtensions({ readOnly: true }) }),
    dispatch: (change) => { view.state = change.state || view.state.update(change).state; },
  };
  const keys = Array.from(view.state.facet(CM.keymap)).flatMap((list) => Array.from(list));
  const press = (name) => {
    assert.equal(keys.find(({ key, mac }) => (key || mac) === name)?.run(view), true, name);
    const { from, to } = view.state.selection.main;
    return [from, to];
  };
  assert.deepEqual(press("Mod-a"), [0, 25000]);
  assert.deepEqual(press("Cmd-ArrowUp"), [0, 0]);
  assert.deepEqual(press("Cmd-ArrowDown"), [25000, 25000]);
  assert.ok(!keys.some(({ key }) => key === "Enter" || key === "Ctrl-f"), "nothing else is taken from the page");
});

function replay(tab) {
  const marker = appSource.indexOf("    // Cmd+Enter sends the request of the open Replay tab");
  assert.ok(marker > 0, "missing shortcut block");
  const start = appSource.indexOf("\n    if (", marker), end = appSource.indexOf("\n    }\n", start) + 7;
  const c = vm.createContext({ state: { activeTool: "replay" }, sent: 0, getActiveReplayTab: () => tab,
    sendReplay: async () => { c.sent += 1; }, handleReplayActionError() {} });
  vm.runInContext(`function shortcut(event) {${appSource.slice(start, end)}\n}`, c);
  c.press = (extra = {}) => {
    const event = { metaKey: true, ctrlKey: false, shiftKey: false, altKey: false, key: "Enter", defaultPrevented: false,
      preventDefault() { this.defaultPrevented = true; }, ...extra };
    c.shortcut(event);
    return event.defaultPrevented;
  };
  return c;
}

// A key pressed in the Agent panel or in a name of the session list is theirs.
function intercept() {
  const start = appSource.indexOf('state.activeProxyTab === "intercept"\n    ) {\n      if (state.interceptQueueTab');
  const from = appSource.lastIndexOf("\n    if (", start), end = appSource.indexOf("\n    }\n", start) + 7;
  assert.ok(start > 0 && from > 0, "missing shortcut block");
  const c = vm.createContext({ state: { activeTool: "proxy", activeProxyTab: "intercept", selectedInterceptRecord: {} }, sent: 0,
    forwardSelectedIntercept: async () => { c.sent += 1; } });
  vm.runInContext(`function shortcut(event) {${appSource.slice(from, end)}\n}`, c);
  c.press = (extra) => c.shortcut({ metaKey: true, key: "Enter", preventDefault() {}, ...extra });
  return c;
}

test("Cmd+Enter beside the tool sends and forwards nothing", () => {
  const beside = { closest: (selector) => /#agentPanel/.test(selector) && /#sessionSidebar/.test(selector) };
  const inside = { closest: () => null };
  for (const c of [replay({ id: "tab-1" }), intercept()]) {
    c.press({ target: beside });
    c.press({ target: inside, defaultPrevented: true });
    assert.equal(c.sent, 0);
    c.press({ target: inside });
    assert.equal(c.sent, 1);
  }
});

test("Cmd+Enter in Replay sends the open HTTP tab", () => {
  const c = replay({ id: "tab-1" });
  assert.equal(c.press(), true);
  assert.equal(c.press({ metaKey: false, ctrlKey: true }), true);
  assert.equal(c.sent, 2);
  for (const other of [{ metaKey: false }, { shiftKey: true }, { altKey: true }, { repeat: true }, { isComposing: true }, { key: "a" }]) c.press(other);
  c.press({ defaultPrevented: true });
  c.state.activeTool = "fuzzer";
  c.press();
  assert.equal(c.sent, 2);
  for (const none of [null, { id: "ws", type: "websocket" }]) {
    const other = replay(none);
    assert.equal(other.press(), false, "the WebSocket editor sends its message itself");
    assert.equal(other.sent, 0);
  }
});
