// With the menu of a row open, the arrow keys moved the selection of the list
// behind it.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

// A field of the menu.
const inField = { closest: () => inField };

function fixture(names, open = true) {
  const document = { activeElement: null, querySelectorAll: () => (open ? [menu] : []) };
  const items = names.map((name) => ({ name, getClientRects: () => (name === "hidden" ? [] : [1]), focus() { document.activeElement = this; } }));
  const menu = { getClientRects: () => [1], querySelectorAll: () => items };
  const c = loadFunctions(["onOpenMenuKeydown"], { document, isEditableTarget: (target) => target !== "row", isSelectableTextTarget: (target) => target === inField });
  return (key, extra = {}) => {
    const event = { key, target: document.activeElement || "row", taken: false, preventDefault() { this.taken = true; }, stopPropagation() {}, ...extra };
    c.onOpenMenuKeydown(event);
    return [document.activeElement?.name, event.taken];
  };
}

test("the arrow keys walk the items of an open menu, round its ends", () => {
  const press = fixture(["Copy", "hidden", "Send"]);
  assert.deepEqual(press("ArrowDown"), ["Copy", true]);
  assert.deepEqual(press("ArrowDown"), ["Send", true]);
  assert.deepEqual(press("ArrowDown"), ["Copy", true]);
  assert.deepEqual(press("ArrowUp"), ["Send", true]);
  assert.deepEqual(fixture(["Copy", "Send"])("ArrowUp"), ["Send", true]);
});

// In Access they went to the next answer behind the menu, which stayed about the one before.
test("Left and Right do nothing behind an open menu", () => {
  for (const key of ["ArrowLeft", "ArrowRight"]) {
    const press = fixture(["Copy", "Send"]);
    assert.deepEqual(press(key), [undefined, true]);
    press("ArrowDown");
    assert.deepEqual(press(key), ["Copy", true]);
    assert.deepEqual(press(key, { target: inField }), ["Copy", false]);
    assert.deepEqual(fixture(["Copy"], false)(key), [undefined, false]);
  }
});

test("they stay with the list, a field and a chord otherwise", () => {
  assert.deepEqual(fixture(["Copy"], false)("ArrowDown"), [undefined, false]);
  assert.deepEqual(fixture(["Copy"])("ArrowDown", { target: inField }), [undefined, false]);
  assert.deepEqual(fixture(["Copy"])("ArrowDown", { shiftKey: true }), [undefined, false]);
  assert.deepEqual(fixture(["Copy"])("Enter"), [undefined, false]);
});

// The item had the focus, and it goes out of view with its menu. A window that it
// opened gave the focus to a main tab then, where the arrows move no list.
test("the focus goes back to where it was before the item that was chosen runs", () => {
  const leave = (event, { walked = true, target } = {}) => {
    const list = { name: "list", isConnected: true, focus() { document.activeElement = this; } };
    const document = { activeElement: list, querySelectorAll: () => [menu] };
    const item = { name: "item", getClientRects: () => [1], contains: (at) => at === item, focus() { document.activeElement = this; }, closest: () => menu };
    const menu = { getClientRects: () => [1], querySelectorAll: () => [item] };
    list.closest = () => null;
    const c = loadFunctions(["onOpenMenuKeydown", "leaveOpenMenu"], { document, menuCameFrom: null, isSelectableTextTarget: () => false });
    if (walked) c.onOpenMenuKeydown({ key: "ArrowDown", target: list, preventDefault() {}, stopPropagation() {} });
    c.leaveOpenMenu({ target: item, ...event, ...(target ? { target } : {}) });
    return document.activeElement.name;
  };
  assert.equal(leave({ type: "click" }), "list");
  assert.equal(leave({ type: "keydown", key: "Escape" }), "list");
  assert.equal(leave({ type: "keydown", key: "ArrowDown" }), "item");
  assert.equal(leave({ type: "click" }, { walked: false }), "list");
});

// WebKit takes the focus from where it is for a press on a button. After GET in
// the menu of Replay's request, Cmd+Z did nothing and a letter went before GET.
test("a press in a menu leaves the focus where it was, and one in a field of it does not", () => {
  const c = loadFunctions(["keepFocusUnderMenu"]);
  const press = (inside) => {
    const event = { target: { closest: (query) => query.split(", ").some((part) => inside.includes(part)) ? {} : null }, kept: false, preventDefault() { this.kept = true; } };
    c.keepFocusUnderMenu(event);
    return event.kept;
  };
  assert.equal(press([".context-menu", "button"]), true);
  assert.equal(press([".context-menu", "input"]), false);
  assert.equal(press([".context-menu", "textarea"]), false);
  assert.equal(press(["button"]), false);
  assert.match(appSource, /document\.addEventListener\("mousedown", keepFocusUnderMenu, true\);/);
});

// "Save sign-in…" and "New group…" put a field in place of the menu. It took the
// focus with it when it went, and the next Tab began at the top of the page.
test("the focus goes back to where it was after a name was given or left", () => {
  const press = (key, value = "Alice", from = "input") => {
    const list = { name: "list", focus() { document.activeElement = this; } };
    const document = { activeElement: list };
    const field = (name) => ({ name, value, select() {}, focus() { document.activeElement = this; }, addEventListener(_, handler) { this.press = handler; } });
    const parts = { div: field("div"), input: field("field"), button: field("save") };
    const c = loadFunctions(["askReplayGroupName", "normalizeReplayTabCustomLabel", "escapeHtml"], {
      document, sessionContextMenuEl: { querySelector: (part) => parts[part] }, closeSessionContextMenu() { document.activeElement = null; },
    });
    const saved = [];
    c.askReplayGroupName(null, "", (name) => saved.push(name));
    if (key === "click") parts.button.press({});
    else parts.div.press({ key, target: parts[from], stopPropagation() {}, preventDefault() {} });
    return [document.activeElement?.name, ...saved];
  };
  assert.deepEqual(press("Enter"), ["list", "Alice"]);
  assert.deepEqual(press("Escape"), ["list"]);
  assert.deepEqual(press("a"), ["field"]);
  assert.deepEqual(press("Enter", ""), ["field"]);
  // By the mouse alone there was no way to save it.
  assert.deepEqual(press("click"), ["list", "Alice"]);
  assert.deepEqual(press("click", " "), ["field"]);
  assert.deepEqual(press("Escape", "Alice", "button"), ["list"]);
  assert.deepEqual(press("Enter", "Alice", "button"), ["field"], "its click saves");
});

// By the mouse nothing had it before the menu, in WebKit at least.
test("after a name was given with the focus on nothing, it goes to what the screen is for", () => {
  const document = { body: { focus() {} } }, went = [];
  document.activeElement = document.body;
  const field = () => ({ value: "Alice", select() {}, focus() { document.activeElement = this; }, addEventListener(_, handler) { this.press = handler; } });
  const parts = { div: field(), input: field(), button: field() };
  const c = loadFunctions(["askReplayGroupName", "normalizeReplayTabCustomLabel", "escapeHtml"], {
    document, sessionContextMenuEl: { querySelector: (part) => parts[part] }, closeSessionContextMenu() { document.activeElement = document.body; },
    goOnHere: (from) => went.push(from),
  });
  c.askReplayGroupName(null, "", () => went.push("saved"));
  parts.button.press({});
  assert.deepEqual(went, [undefined, "saved"]);
});

// The ⋯ menus are <details>: Esc left them open, and in Settings it closed the
// dialog around them instead.
test("Esc closes an open ⋯ menu alone, before the dialog around it", () => {
  let focused = "";
  const menu = (name, drawn = true) => ({
    name, open: true, getClientRects: () => (drawn ? [1] : []),
    querySelector: () => ({ focus() { focused = name; } }),
  });
  const press = (menus, dialog = null, key = "Escape") => {
    focused = "";
    const c = loadFunctions(["onMoreMenuEscape"], {
      document: { querySelectorAll: () => menus.filter((shown) => shown.open) }, getActiveModalAction: () => dialog,
    });
    let stopped = false;
    c.onMoreMenuEscape({ key, preventDefault() {}, stopImmediatePropagation() { stopped = true; } });
    return [focused, stopped, menus.map((shown) => shown.open)];
  };
  assert.deepEqual(press([menu("tcp")]), ["tcp", true, [false]]);
  const settings = menu("settings");
  assert.deepEqual(press([menu("replay"), settings], { modal: { contains: (shown) => shown === settings } }), ["settings", true, [true, false]]);
  assert.deepEqual(press([menu("replay")], { modal: { contains: () => false } }), ["", false, [true]]);
  assert.deepEqual(press([menu("on another screen", false)]), ["", false, [true]]);
  assert.deepEqual(press([]), ["", false, []]);
  assert.deepEqual(press([menu("tcp")], null, "Enter"), ["", false, [true]]);
});

test("a press on a row of a ⋯ menu closes it and leaves the focus on the ⋯, a tick in it does not", () => {
  let focused = 0;
  const row = { closest: (selector) => (selector === "button.context-menu-item" ? row : null) }, tick = { closest: () => null }, outside = { closest: () => null };
  const menu = { open: true, contains: (target) => target !== outside, querySelector: () => ({ focus() { focused += 1; } }) };
  const c = loadFunctions(["onMoreMenuClick"], { document: { querySelectorAll: () => (menu.open ? [menu] : []) } });
  c.onMoreMenuClick({ target: tick });
  assert.deepEqual([menu.open, focused], [true, 0]);
  c.onMoreMenuClick({ target: row });
  assert.deepEqual([menu.open, focused], [false, 1]);
  menu.open = true;
  c.onMoreMenuClick({ target: outside });
  assert.deepEqual([menu.open, focused], [false, 1]);
});

// The menu key, or Shift+F10, had a menu in the Fuzzer's results alone.
test("the menu key opens the menu of the chosen row of the list on screen", () => {
  const marks = { websocketFramesBody: "tr.frame-selected", fuzzerResultsBody: "tr.fuzzer-result-selected", accessRows: "tr.recon-selected", eventLogList: ".event-log-row.selected" };
  const list = (name, { chosen = true, drawn = true } = {}) => {
    const row = { name, getClientRects: () => (drawn ? [1] : []), getBoundingClientRect: () => ({ left: 10, bottom: 40 }),
      dispatchEvent(event) { opened.push([name, event.type, event.clientX, event.clientY]); } };
    return { querySelector: (selector) => (chosen && selector.includes(marks[name] || "tr.selected") ? row : null), row };
  };
  let opened = [];
  const press = (els, { key = "ContextMenu", shiftKey = false, target = "body", dialog = null, extra = {}, wsKeyboardFocus = "frames" } = {}) => {
    opened = [];
    const names = ["historyTableBody", "websocketFramesBody", "findingsBody", "fuzzerResultsBody", "dashboardSessionsBody"];
    const c = loadFunctions(["onRowMenuKey"], {
      window: {}, state: { wsKeyboardFocus },
      els: { ...Object.fromEntries(names.map((name) => [name, list(name, { drawn: false })])), ...els },
      getActiveModalAction: () => dialog, isEditableTarget: (at) => at === "field" || !!at.closest,
      MouseEvent: class { constructor(type, init) { Object.assign(this, { type }, init); } },
    });
    const event = { key, shiftKey, target, taken: false, preventDefault() { this.taken = true; }, ...extra };
    c.onRowMenuKey(event);
    return [opened, event.taken];
  };
  for (const name of ["historyTableBody", "websocketTableBody", "websocketFramesBody", "findingsBody", "fuzzerResultsBody", "dashboardSessionsBody", "accessRows", "interceptTableBody", "responseInterceptTableBody", "eventLogList"]) {
    assert.deepEqual(press({ [name]: list(name) }), [[[name, "contextmenu", 26, 40]], true]);
  }
  // A connection and one of its frames can both be chosen: the arrows say which is meant.
  const both = { websocketTableBody: list("websocketTableBody"), websocketFramesBody: list("websocketFramesBody") };
  for (const [wsKeyboardFocus, name] of [["sessions", "websocketTableBody"], ["frames", "websocketFramesBody"]]) {
    assert.deepEqual(press(both, { wsKeyboardFocus })[0].map(([opener]) => opener), [name]);
  }
  const http = { historyTableBody: list("http") };
  assert.equal(press(http, { key: "F10", shiftKey: true })[1], true);
  // A row of the sidebar has the focus itself.
  const session = list("session").row;
  assert.deepEqual(press(http, { target: { closest: () => session } })[0].map(([name]) => name), ["session"]);
  for (const options of [{ key: "F10" }, { key: "Enter" }, { target: "field" }, { target: { closest: () => null } }, { dialog: {} }, { extra: { isComposing: true } }, { extra: { metaKey: true } }]) {
    assert.deepEqual(press(http, options), [[], false], JSON.stringify(options));
  }
  assert.deepEqual(press({ historyTableBody: list("http", { chosen: false }) }), [[], false]);
});

test("Shift+F10 in an editor opens its menu at the caret, and an editor without one lets the key be", () => {
  for (const has of [true, false]) {
    let opened = null;
    const editor = { closest: (query) => query === ".cm-content" ? editor : null, dispatchEvent: (event) => { opened = event; return !has; } };
    const view = { state: { selection: { main: { head: 7 } } }, coordsAtPos: (at) => ({ left: at, bottom: 40 }) };
    const c = loadFunctions(["onRowMenuKey"], {
      getActiveModalAction: () => null, isEditableTarget: () => true, window: { CM: { EditorView: { findFromDOM: (at) => at === editor && view } } },
      MouseEvent: class { constructor(type, init) { Object.assign(this, { type }, init); } },
    });
    const event = { key: "F10", shiftKey: true, target: editor, taken: false, preventDefault() { this.taken = true; } };
    c.onRowMenuKey(event);
    assert.deepEqual([opened.type, opened.bubbles, opened.cancelable, opened.clientX, opened.clientY, event.taken], ["contextmenu", true, true, 7, 40, has]);
  }
});

// It stayed over the rows that the person had coloured one of.
test("a colour that is chosen closes the menu", () => {
  const start = appSource.indexOf('els.contextMenu.querySelectorAll(".color-dot").forEach((dot) => {'), end = appSource.indexOf("\n});\n", start) + 5;
  const did = [], dot = { dataset: { color: "red" }, classList: { toggle() {} }, addEventListener: (_, click) => { dot.click = click; } };
  vm.runInNewContext(appSource.slice(start, end), {
    els: { contextMenu: { querySelectorAll: () => [dot] } }, contextMenuTargetId: "r1", contextMenuSessionId: "s1", contextMenuSessionIsCurrent: () => true,
    updateAnnotations: (id, change, session) => did.push([id, change.color_tag, session]), closeContextMenu: () => did.push("closed"),
  });
  dot.click();
  assert.deepEqual(did, [["r1", "red", "s1"], "closed"]);
});

test("the arrows walk the menu of an editor, and stay in a field of the menu", () => {
  const press = (inMenu) => {
    const item = { getClientRects: () => [1], focus() { document.activeElement = this; } };
    const menu = { getClientRects: () => [1], querySelectorAll: () => [item] }, field = { closest: () => (inMenu ? menu : null) };
    const document = { activeElement: field, querySelectorAll: () => [menu] };
    const c = loadFunctions(["onOpenMenuKeydown"], { document, menuCameFrom: null, isSelectableTextTarget: () => true });
    c.onOpenMenuKeydown({ key: "ArrowDown", target: field, preventDefault() {}, stopPropagation() {} });
    return document.activeElement === item;
  };
  assert.deepEqual([press(false), press(true)], [true, false]);
});

// Forward keeps the focus for the message after it.
test("Enter that is held down presses a button once", () => {
  const { onHeldEnter } = loadFunctions(["onHeldEnter"], {});
  const taken = (event) => {
    let is = false;
    onHeldEnter({ key: "Enter", repeat: true, target: { closest: (query) => query === "button" }, preventDefault() { is = true; }, ...event });
    return is;
  };
  assert.equal(taken(), true);
  assert.equal(taken({ repeat: false }), false);
  assert.equal(taken({ key: "ArrowDown" }), false);
  assert.equal(taken({ target: { closest: () => null } }), false);
});
