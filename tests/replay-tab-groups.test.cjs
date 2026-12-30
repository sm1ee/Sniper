// Replay tabs in groups: a group is the tabs that carry one name. It is a box
// where its first tab is, on an agent's row while every tab in it is an
// agent's and on the last row otherwise, and folds to its name.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
const { fixture, plain } = require("./replay-workspace-fixture.cjs");

const ids = (tabs) => [...tabs].map((tab) => tab.id);

function strip(tabs, extra = {}) {
  let markup = "";
  const calls = { saves: 0, pins: [] };
  const state = { replayTabs: tabs, activeReplayTabId: tabs[0]?.id || null, replayRenamingTabId: null,
    replayFoldedGroups: [], replaySelectedTabIds: [], ...extra };
  const context = loadFunctions(["renderReplayTabs", "getReplayTabVisualOrder", "commitReplayTabDrag", "moveReplayTabBeside",
    "replayTabById", "moveReplayTabsToGroup", "renameReplayTabGroup", "toggleReplayTabGroup", "selectReplayTabs", "escapeHtml"], {
    state,
    els: { replayTabStrip: { set innerHTML(value) { markup = value; }, querySelectorAll: () => [], querySelector: () => null, classList: { toggle() {} } } },
    replayTabAutoLabel: (tab) => tab.id, replayTabLabel: (tab) => tab.id, replayTabTooltipLabel: (tab, label) => label,
    scrollActiveReplayTabIntoView() {}, clearReplayTabDropSlot() {}, document: { activeElement: null },
    scheduleWorkspaceStateSave: () => calls.saves++,
    persistReplayTabMetadataEdit: (tab, field, previous) => calls.pins.push([tab.id, previous]),
  });
  // What is on a row, the last one by default, a group as [its name, its tabs].
  const drawn = (rowName = "tabs") => {
    context.renderReplayTabs();
    const row = [], open = [];
    const inside = markup.split(`data-replay-tab-row="${rowName}"`)[1].split("data-replay-tab-row=")[0];
    for (const [tag] of inside.matchAll(/<div\b[^>]*>|<\/div>/g)) {
      if (tag === "</div>") { open.pop(); continue; }
      const into = open.at(-1) || row;
      const id = tag.match(/data-replay-tab-id="([^"]+)"/)?.[1];
      const name = tag.match(/data-replay-tab-group="([^"]*)"/)?.[1];
      if (id) into.push(id);
      if (name !== undefined) row.push([name, []]);
      open.push(name === undefined ? into : row.at(-1)[1]);
    }
    return row;
  };
  const group = (name, folded = false) => {
    const box = { dataset: { replayTabGroup: name } };
    if (folded) state.replayFoldedGroups = [name];
    return box;
  };
  const drop = (draggedId, place, before, after, slotData = {}) => {
    const slot = { dataset: slotData, parentElement: { dataset: place },
      previousElementSibling: before || null, nextElementSibling: after || null };
    context.els.replayTabStrip.querySelector = () => slot;
    vm.runInContext(`var replayTabDragId = ${JSON.stringify(draggedId)};`, context);
    context.commitReplayTabDrag();
  };
  const beside = (id) => ({ dataset: { replayTabId: id } });
  return { context, state, calls, drawn, markup: () => markup, drop, beside, group, tab: (id) => state.replayTabs.find((tab) => tab.id === id) };
}

test("a group is drawn once, where its first tab is, whoever opened its tabs", () => {
  const f = strip([{ id: "a" }, { id: "g1", group: "login" }, { id: "b" },
    { id: "g2", group: "login", openedBy: "Claude" }, { id: "agent", openedBy: "Claude" }, { id: "p", group: "login", pinned: true }]);
  assert.deepEqual(plain(f.drawn()), ["a", ["login", ["g1", "g2"]], "b"]);
  const [pinnedRow, rest] = f.markup().split('data-replay-tab-row="agent"');
  assert.match(pinnedRow, /data-replay-tab-id="p"/, "a pinned tab stays on its row");
  const agentRow = rest.split('data-replay-tab-row="tabs"')[0];
  assert.match(agentRow, /data-replay-tab-id="agent"/);
  assert.doesNotMatch(agentRow, /data-replay-tab-id="g2"/);
  assert.match(f.markup().split('data-replay-tab-id="g2"')[1].split("</div>")[0], /data-actor="Claude"/, "it still says who opened it");
});

test("a group with an agent's tabs alone is on the agent's row, until a person's tab is in it", () => {
  const f = strip([{ id: "mine" }, { id: "g1", group: "check", openedBy: "Claude" }, { id: "loose", openedBy: "Claude" },
    { id: "g2", group: "check", openedBy: "Codex" }, { id: "p", group: "check", pinned: true }]);
  assert.deepEqual(plain(f.drawn("agent")), [["check", ["g1", "g2"]], "loose"], "a pinned tab is on its own row and does not count");
  assert.deepEqual(plain(f.drawn()), ["mine"]);
  assert.match(f.markup(), /class="replay-tab [^"]*agent" data-replay-tab-id="g1"/, "its tabs look like the row's others");
  f.context.toggleReplayTabGroup("check");
  assert.deepEqual(plain(f.drawn("agent")), [["check", []], "loose"], "it folds there as well");
  f.context.toggleReplayTabGroup("check");
  f.context.moveReplayTabsToGroup(["mine"], "check");
  assert.deepEqual(plain(f.drawn("agent")), ["loose"]);
  assert.deepEqual(plain(f.drawn()), [["check", ["g1", "g2", "mine"]]]);
});

test("a person takes an agent's group by dragging it to the last row", () => {
  const tabs = () => [{ id: "g1", group: "check", openedBy: "Claude" }, { id: "g2", group: "check", openedBy: "Claude" },
    { id: "loose", openedBy: "Claude" }, { id: "mine" }];
  const f = strip(tabs());
  f.drawn();
  f.drop("g1", { replayTabRow: "agent" }, f.beside("loose"), null, { replayTabGroup: "check" });
  assert.deepEqual(plain(f.drawn("agent")), ["loose", ["check", ["g1", "g2"]]], "on its own row it only moves");
  f.drop("g1", { replayTabRow: "tabs" }, f.beside("mine"), null, { replayTabGroup: "check" });
  assert.deepEqual(plain(f.drawn("agent")), ["loose"]);
  assert.deepEqual(plain(f.drawn()), ["mine", ["check", ["g1", "g2"]]]);
  assert.deepEqual(plain(f.state.replayTabs.map((tab) => tab.openedBy || "")), ["Claude", "", "", ""]);
  const only = strip(tabs().slice(0, 2));
  only.drawn();
  only.drop("g1", { replayTabRow: "tabs" }, null, null, { replayTabGroup: "check" });
  assert.deepEqual(plain(only.drawn()), [["check", ["g1", "g2"]]], "also with nothing on the last row");
  assert.equal(only.calls.saves, 1);
});

test("where a dragged group can go: an agent's to its row and the last one, a person's to the last one alone", () => {
  const rows = ["pinned", "agent", "tabs"].map((name, index) => ({ dataset: { replayTabRow: name },
    getBoundingClientRect: () => ({ left: 0, right: 400, width: 400, top: index * 40, bottom: index * 40 + 32, height: 32 }) }));
  const aimed = (tabs, clientY) => {
    const state = { replayTabs: tabs };
    const context = loadFunctions(["replayTabDropRow", "replayTabById", "replayTabRow", "replayGroupTabs"],
      { state, els: { replayTabStrip: { querySelectorAll: () => rows } } });
    vm.runInContext('var replayTabDragId = "g1";', context);
    return context.replayTabDropRow({ clientX: 10, clientY }, { dataset: { replayTabGroup: "check" } }).dataset.replayTabRow;
  };
  const agents = [{ id: "g1", group: "check", openedBy: "Claude" }];
  assert.deepEqual([10, 50, 90].map((y) => aimed(agents, y)), ["agent", "agent", "tabs"], "a group is never pinned");
  const mixed = [...agents, { id: "g2", group: "check" }];
  assert.deepEqual([10, 50, 90].map((y) => aimed(mixed, y)), ["tabs", "tabs", "tabs"]);
});

test("a group's name is text", () => {
  const f = strip([{ id: "a", group: '<b "x">' }]);
  f.drawn();
  assert.match(f.markup(), /data-replay-tab-group="&lt;b &quot;x&quot;&gt;"/);
  assert.doesNotMatch(f.markup(), /<b "x">/);
});

test("folded, a group shows its name and the open tab alone, and is saved", () => {
  const f = strip([{ id: "a" }, { id: "g1", group: "login" }, { id: "g2", group: "login" }]);
  f.context.toggleReplayTabGroup("login");
  assert.equal(f.calls.saves, 1);
  assert.deepEqual(plain(f.drawn()), ["a", ["login", []]]);
  assert.match(f.markup(), /class="replay-tab-group-name"[^>]* aria-expanded="false"/);
  f.state.activeReplayTabId = "g2";
  assert.deepEqual(plain(f.drawn()), ["a", ["login", ["g2"]]]);
  f.context.toggleReplayTabGroup("login");
  assert.deepEqual(plain(f.drawn()), ["a", ["login", ["g1", "g2"]]]);
  assert.match(f.markup(), /class="replay-tab-group-name"[^>]* aria-expanded="true"/);
});

test("a group that ends is not remembered as folded", () => {
  const f = strip([{ id: "a", group: "login" }, { id: "b" }], { replayFoldedGroups: ["login"] });
  f.context.moveReplayTabsToGroup(["a"], "");
  assert.deepEqual(plain(f.state.replayFoldedGroups), []);
  f.context.moveReplayTabsToGroup(["b"], "login");
  assert.deepEqual(plain(f.drawn()), ["a", ["login", ["b"]]]);
});

test("a new group is where the first of its tabs was; a group that is there stays where it is", () => {
  const f = strip([{ id: "a" }, { id: "b" }, { id: "c" }, { id: "d" }], { replaySelectedTabIds: ["b", "d"] });
  f.context.moveReplayTabsToGroup(["d", "b"], "login");
  assert.deepEqual(plain(f.drawn()), ["a", ["login", ["b", "d"]], "c"]);
  assert.deepEqual(plain(f.state.replaySelectedTabIds), [], "what was selected is done with");
  f.context.moveReplayTabsToGroup(["a"], "login");
  assert.deepEqual(plain(f.drawn()), [["login", ["b", "d", "a"]], "c"]);
  f.context.moveReplayTabsToGroup(["d"], "");
  assert.deepEqual(plain(f.drawn()), [["login", ["b", "a"]], "d", "c"], "taken out, a tab is next to the group");
  assert.equal(f.calls.saves, 3);
});

test("a pinned tab put in a group leaves the pinned row; pinned later, it comes back to its group", () => {
  const f = strip([{ id: "p", pinned: true }, { id: "g", group: "login" }]);
  f.context.moveReplayTabsToGroup(["p"], "login");
  assert.deepEqual(plain(f.drawn()), [["login", ["g", "p"]]]);
  f.tab("p").pinned = true;
  assert.deepEqual(plain(f.drawn()), [["login", ["g"]]]);
  f.tab("p").pinned = false;
  assert.deepEqual(plain(f.drawn()), [["login", ["g", "p"]]]);
});

test("a renamed group stays folded, joins a group that has the name, and ends without one", () => {
  const f = strip([{ id: "a", group: "one" }, { id: "b" }, { id: "c", group: "two" }], { replayFoldedGroups: ["one"], activeReplayTabId: "b" });
  f.context.renameReplayTabGroup("one", "three");
  assert.deepEqual(plain(f.drawn()), [["three", []], "b", ["two", ["c"]]]);
  f.context.renameReplayTabGroup("three", "two");
  assert.deepEqual(plain(f.state.replayTabs.map((tab) => tab.group || "")), ["two", "two", ""], "one group, where its first tab is");
  f.context.renameReplayTabGroup("two", "");
  assert.deepEqual(ids(f.state.replayTabs.filter((tab) => tab.group)), []);
  assert.deepEqual(plain(f.state.replayFoldedGroups), []);
});

test("a tab dropped in a group joins it, and one dropped outside leaves it", () => {
  const f = strip([{ id: "a" }, { id: "g1", group: "login" }, { id: "g2", group: "login" }, { id: "b", openedBy: "Claude" }]);
  f.drawn();
  f.drop("a", { replayTabGroup: "login" }, f.beside("g1"), f.beside("g2"));
  assert.deepEqual(plain(f.drawn()), [["login", ["g1", "a", "g2"]]]);
  f.drop("b", { replayTabGroup: "login" }, f.beside("g2"), null);
  assert.deepEqual(plain(f.drawn()), [["login", ["g1", "a", "g2", "b"]]]);
  assert.equal(f.tab("b").openedBy, "Claude", "a group says who opened its tabs");
  f.drop("g1", { replayTabRow: "tabs" }, f.group("login"), null);
  assert.deepEqual(plain(f.drawn()), [["login", ["a", "g2", "b"]], "g1"]);
  f.drop("b", { replayTabRow: "agent" }, null, null);
  assert.equal(f.tab("b").group, "");
  assert.equal(f.tab("b").openedBy, "Claude");
});

// The slot follows the group's name there, which is no tab.
test("a tab dropped right after a group's name is its first", () => {
  const f = strip([{ id: "a" }, { id: "g1", group: "login" }, { id: "g2", group: "login" }]);
  f.drawn();
  f.drop("a", { replayTabGroup: "login" }, { dataset: {} }, f.beside("g1"));
  assert.deepEqual(plain(f.drawn()), [["login", ["a", "g1", "g2"]]]);
});

test("a tab dropped on a folded group goes to its end, and the group stays folded", () => {
  const f = strip([{ id: "a" }, { id: "b" }, { id: "g1", group: "login" }, { id: "g2", group: "login" }, { id: "c" }], { activeReplayTabId: "c" });
  f.group("login", true);
  f.drawn();
  f.drop("a", { replayTabGroup: "login" }, { dataset: {} }, null);
  assert.deepEqual(plain(f.drawn()), ["b", ["login", []], "c"]);
  assert.deepEqual(ids(f.state.replayTabs), ["b", "g1", "g2", "a", "c"]);
});

test("a tab dropped beside a group is beside all of it", () => {
  const f = strip([{ id: "g1", group: "login" }, { id: "g2", group: "login" }, { id: "a" }, { id: "b" }]);
  f.drawn();
  f.drop("b", { replayTabRow: "tabs" }, f.group("login"), f.beside("a"));
  assert.deepEqual(ids(f.state.replayTabs), ["g1", "g2", "b", "a"]);
  f.drop("a", { replayTabRow: "tabs" }, null, f.group("login"));
  assert.deepEqual(ids(f.state.replayTabs), ["a", "g1", "g2", "b"]);
});

test("dragged by its name, a group goes whole and its tabs stay as they are", () => {
  const f = strip([{ id: "g1", group: "login", openedBy: "Claude" }, { id: "g2", group: "login" }, { id: "a" }, { id: "h", group: "admin" }]);
  f.drawn();
  f.drop("g1", { replayTabRow: "tabs" }, f.group("admin"), null, { replayTabGroup: "login" });
  assert.deepEqual(plain(f.drawn()), ["a", ["admin", ["h"]], ["login", ["g1", "g2"]]]);
  assert.equal(f.tab("g1").openedBy, "Claude");
  assert.deepEqual(f.calls.pins, []);
  assert.equal(f.calls.saves, 1);
});

test("one of the selected tabs dragged takes the others with it", () => {
  const f = strip([{ id: "a" }, { id: "b" }, { id: "g", group: "login" }, { id: "c" }, { id: "p", pinned: true }],
    { replaySelectedTabIds: ["a", "c", "p"] });
  f.drawn();
  f.drop("a", { replayTabGroup: "login" }, f.beside("g"), null);
  assert.deepEqual(plain(f.drawn()), ["b", ["login", ["g", "p", "a", "c"]]], "in the order they were on the strip");
  assert.deepEqual(f.calls.pins, [["p", true]]);
  assert.deepEqual(plain(f.state.replaySelectedTabIds), []);
  f.state.replaySelectedTabIds = ["a", "c"];
  f.drop("b", { replayTabGroup: "login" }, f.beside("g"), f.beside("p"));
  assert.deepEqual(plain(f.drawn()), [["login", ["g", "b", "p", "a", "c"]]], "one that is not selected goes alone");
});

test("a pinned tab keeps its group for when it is unpinned", () => {
  const f = strip([{ id: "g1", group: "login" }, { id: "g2", group: "login" }]);
  f.drawn();
  f.drop("g2", { replayTabRow: "pinned" }, null, null);
  assert.equal(f.tab("g2").pinned, true);
  assert.equal(f.tab("g2").group, "login");
});

test("a dragged tab goes into the group under the pointer, and beside it at its edges", () => {
  const { replayTabDropPlace } = loadFunctions(["replayTabDropPlace"]);
  const box = { left: 100, right: 300 };
  const group = { getBoundingClientRect: () => box };
  const row = { contains: (element) => element === group };
  const at = (clientX, over = group, slot = { dataset: {} }) => replayTabDropPlace(row, slot, { clientX, target: { closest: () => over } });
  assert.equal(at(200), group);
  assert.equal(at(103), row, "its left edge");
  assert.equal(at(297), row, "its right edge");
  assert.equal(at(200, null), row, "over a loose tab or none");
  assert.equal(at(200, group, { dataset: { replayTabGroup: "login" } }), row, "a group does not go into a group");
});

test("Cmd-click adds a tab to the open one, Shift-click selects up to it, and a plain click lets go", () => {
  const f = strip([{ id: "a" }, { id: "b" }, { id: "g", group: "login" }, { id: "c" }], { replayFoldedGroups: ["login"] });
  const click = (id, keys = {}) => f.context.selectReplayTabs(id, keys);
  assert.equal(click("b"), false, "a plain click opens the tab");
  assert.equal(click("c", { metaKey: true }), true);
  assert.deepEqual(plain(f.state.replaySelectedTabIds), ["a", "c"]);
  click("c", { ctrlKey: true });
  assert.deepEqual(plain(f.state.replaySelectedTabIds), ["a"]);
  click("c", { shiftKey: true });
  assert.deepEqual(plain(f.state.replaySelectedTabIds), ["a", "b", "c"], "not the folded ones, which are not on the strip");
  f.drawn();
  assert.match(f.markup(), /class="replay-tab [^"]*selected[^"]*" data-replay-tab-id="b"/);
  assert.equal(click("a"), true, "on the open tab it only lets go, and does not rename");
  assert.deepEqual(plain(f.state.replaySelectedTabIds), []);
});

function menu(run) {
  let element = null;
  const handlers = {};
  const input = { value: "", handlers: {}, addEventListener(type, handler) { this.handlers[type] = handler; }, focus() {}, select() {} };
  const calls = [];
  return { calls, input, open: (state, closed = 0) => {
    const context = loadFunctions(["showReplayTabMenu", "reopenReplayTabItem", "showReplayTabGroupMenu", "openReplayStripMenu", "askReplayGroupName", "replayGroupTabs",
      "normalizeReplayTabCustomLabel", "escapeHtml"], {
      state: { replaySelectedTabIds: [], ...state },
      closeSessionContextMenu: () => calls.push(["closed"]),
      document: { createElement: () => { element = { style: {}, innerHTML: "", addEventListener: (type, handler) => { handlers[type] = handler; },
        getBoundingClientRect: () => ({ width: 180, height: 90 }), querySelector: () => input }; return element; }, body: { appendChild() {} } },
      window: { innerWidth: 1000, innerHeight: 800 },
      moveReplayTabsToGroup: (...args) => calls.push(["move", ...args]),
      sendReplayTabsAtOnce: (tabs, summary) => calls.push(["at once", tabs.map((tab) => tab.id), summary]),
      renameReplayTabGroup: (...args) => calls.push(["rename", ...args]),
      closeReplayTabGroup: (...args) => calls.push(["close", ...args]),
      beginReplayTabRename: (id) => calls.push(["rename tab", id]),
      openReplayTab: (id) => { context.state.activeReplayTabId = id; calls.push(["open", id]); },
      duplicateActiveReplayTab: () => calls.push(["duplicate", context.state.activeReplayTabId]),
      closeReplayTabs: (tabs, ...args) => calls.push(["close tabs", tabs.map((tab) => tab.id), ...args]),
      lastClosedReplayTabs: () => (closed ? { tabs: Array(closed).fill({}) } : undefined),
      reopenClosedReplayTabs: () => calls.push(["reopen"]),
    });
    vm.runInContext("var sessionContextMenuEl = null;", context);
    run(context, { clientX: 990, clientY: 20 });
    const items = [...element.innerHTML.matchAll(/data-action="([^"]+)"(?: data-group="([^"]+)")?[^>]*>([^<]*)</g)].map((match) => match.slice(1, 4));
    const pick = (label) => {
      const found = items.find((item) => item[2] === label);
      let stopped = false;
      handlers.click({ target: { closest: () => ({ dataset: { action: found[0], group: found[1] } }) }, stopPropagation: () => { stopped = true; } });
      return stopped;
    };
    return { element, items: items.map((item) => item[2]), pick };
  } };
}

test("a tab's menu moves it, or all the selected, to a group, a new one or none", () => {
  const tabs = [{ id: "a" }, { id: "b", group: "login" }, { id: "c", group: "admin" }];
  let m = menu((context, event) => context.showReplayTabMenu(event, "b"));
  let opened = m.open({ replayTabs: tabs });
  assert.deepEqual(opened.items, ["Rename", "Duplicate", "Move to admin", "New group…", "Remove from group", "Close", "Close others"]);
  assert.equal(opened.element.style.left, "816px", "kept inside the window");
  opened.pick("Move to admin");
  opened.pick("Remove from group");
  assert.deepEqual(plain(m.calls.filter(([name]) => name === "move")), [["move", ["b"], "admin"], ["move", ["b"], ""]]);
  m = menu((context, event) => context.showReplayTabMenu(event, "a"));
  opened = m.open({ replayTabs: tabs, replaySelectedTabIds: ["b", "a"] });
  assert.deepEqual(opened.items, ["Move to admin", "Move to login", "New group…", "Remove from group", "Close 2 tabs", "Close others"]);
  assert.equal(opened.pick("New group…"), true, "the menu stays for the name");
  m.input.value = "  sign   up ";
  // Or the editor, which has the focus by then, gets a line break.
  let isPrevented = false;
  m.input.handlers.keydown({ key: "Enter", stopPropagation() {}, preventDefault() { isPrevented = true; } });
  assert.ok(isPrevented);
  assert.deepEqual(plain(m.calls.find(([name]) => name === "move")), ["move", ["b", "a"], "sign up"]);
});

test("a tab's menu renames, copies and closes it, and closes the others but the pinned ones", () => {
  const m = menu((context, event) => context.showReplayTabMenu(event, "b"));
  const opened = m.open({ activeReplayTabId: "a", replayTabs: [{ id: "a" }, { id: "p", pinned: true }, { id: "b" }, { id: "c" }] });
  for (const item of ["Rename", "Duplicate", "Close", "Close others"]) opened.pick(item);
  assert.deepEqual(plain(m.calls.filter(([name]) => name !== "closed")), [["rename tab", "b"], ["open", "b"], ["duplicate", "b"],
    ["close tabs", ["b"]], ["close tabs", ["a", "c"], "Close others"]]);
  const alone = m.open({ replayTabs: [{ id: "p", pinned: true }, { id: "b" }] });
  assert.equal(alone.items.includes("Close others"), false, "a pinned tab alone is no other to close");
});

test("closing several tabs asks once, and they come back together", async () => {
  const asked = [], closed = [];
  const context = loadFunctions(["closeReplayTabs"], {
    state: { activeReplayTabId: "a" }, showConfirmDialog: (...args) => asked.push(args), handleWorkspaceActionError() {},
    closeRepeaterTab: async (id, rename, close) => { closed.push([id, close]); },
  });
  await context.closeReplayTabs([{ id: "b" }], "Close");
  assert.deepEqual(closed.map(([id]) => id), ["b"]);
  assert.equal(asked.length, 0, "one tab closes as its × does");
  closed.length = 0;
  context.closeReplayTabs([{ id: "a" }, { id: "b" }, { id: "c" }], "Close others");
  assert.equal(asked[0][0], "Close 3 tabs?");
  assert.equal(closed.length, 0);
  await asked[0][1]();
  assert.deepEqual(closed.map(([id]) => id), ["b", "c", "a"], "the open one last, or each beside it would open in its turn");
  assert.equal(new Set(closed.map(([, close]) => close)).size, 1);
});

test("a tab's menu brings back what was closed last", () => {
  const m = menu((context, event) => context.showReplayTabMenu(event, "a"));
  assert.deepEqual(m.open({ replayTabs: [{ id: "a" }] }, 1).items, ["Rename", "Duplicate", "New group…", "Close", "Reopen closed tab"]);
  const opened = m.open({ replayTabs: [{ id: "a" }] }, 3);
  assert.deepEqual(opened.items, ["Rename", "Duplicate", "New group…", "Close", "Reopen 3 closed tabs"]);
  opened.pick("Reopen 3 closed tabs");
  assert.deepEqual(m.calls.at(-1), ["reopen"]);
});

test("no name, a composing Enter and Escape make no group", () => {
  const m = menu((context, event) => context.showReplayTabMenu(event, "a"));
  m.open({ replayTabs: [{ id: "a" }] }).pick("New group…");
  m.input.value = "   ";
  m.input.handlers.keydown({ key: "Enter", stopPropagation() {}, preventDefault() {} });
  m.input.value = "로그인";
  m.input.handlers.keydown({ key: "Enter", isComposing: true, stopPropagation() {} });
  m.input.handlers.keydown({ key: "Escape", stopPropagation() {} });
  assert.deepEqual(m.calls.filter(([name]) => name === "move"), []);
});

test("a group's menu renames it, ends it or closes its tabs", () => {
  const m = menu((context, event) => context.showReplayTabGroupMenu(event, "login"));
  const opened = m.open({ replayTabs: [{ id: "b", group: "login" }, { id: "w", group: "login", type: "websocket" }] });
  assert.deepEqual(opened.items, ["Rename group", "Ungroup", "Close group"]);
  opened.pick("Rename group");
  assert.match(opened.element.innerHTML, /value="login"/);
  m.input.value = "sign up";
  m.input.handlers.keydown({ key: "Enter", stopPropagation() {}, preventDefault() {} });
  opened.pick("Ungroup");
  opened.pick("Close group");
  assert.deepEqual(plain(m.calls.filter(([name]) => name !== "closed")), [["rename", "login", "sign up"], ["rename", "login", ""], ["close", "login"]]);
});

test("the tabs of a group go at once when there are two that can", () => {
  const m = menu((context, event) => context.showReplayTabGroupMenu(event, "login"));
  const tab = (id, more) => ({ id, group: "login", ...more });
  const opened = m.open({ replayTabs: [tab("a"), tab("p", { pinned: true }), tab("w", { type: "websocket" }), tab("b")] });
  assert.equal(opened.items[0], "Send at once…");
  opened.pick("Send at once…");
  assert.deepEqual(plain(m.calls.filter(([name]) => name !== "closed")), [["at once", ["a", "b"], "The 2 tabs of “login”, each once."]]);
});

test("closing a group asks first, and closes its tabs but not a pinned one", async () => {
  const closed = [];
  let asked = null;
  const { closeReplayTabGroup } = loadFunctions(["closeReplayTabGroup", "closeReplayTabs", "replayGroupTabs"], {
    state: { replayTabs: [{ id: "a" }, { id: "g1", group: "login" }, { id: "p", group: "login", pinned: true }, { id: "g2", group: "login" }] },
    showConfirmDialog: (message, confirm, options) => { asked = { message, confirm, options }; },
    closeRepeaterTab: async (id) => closed.push(id), handleWorkspaceActionError() {},
  });
  closeReplayTabGroup("login");
  assert.equal(asked.message, 'Close 2 tabs in "login"?');
  assert.deepEqual(closed, []);
  await asked.confirm();
  assert.deepEqual(closed, ["g1", "g2"]);
});

test("closing the open tab opens one that is on the strip, not one in a folded group", async () => {
  const f = fixture();
  const [first, inGroup, open] = ["first", "in-group", "open"].map((name) => f.tab(name));
  inGroup.group = "login";
  f.seed([first, inGroup, open], open.id);
  f.state.replayFoldedGroups = ["login"];
  const closing = f.context.closeRepeaterTab(open.id);
  assert.equal(f.state.activeReplayTabId, first.id);
  f.succeed(0, { session_id: "session-a", revision: 11 });
  await closing;
});

test("a copy of a tab is in its group", () => {
  const f = fixture();
  assert.equal(f.context.createReplayTab({ group: "login" }).group, "login");
  assert.equal(f.context.createReplayTab().group, "");
  const source = require("./frontend-test-helpers.cjs").appSource;
  const duplicate = source.match(/^function duplicateActiveReplayTab\([^]*?^\}/m)[0];
  assert.equal(duplicate.match(/group: tab\.group/g).length, 2, "an HTTP tab and a WebSocket tab");
});

test("a group arrives with the saved workspace and goes back out with every save", async () => {
  const f = fixture();
  const mine = f.tab("mine");
  f.seed([mine]);
  const snapshot = f.remote([mine], 12);
  snapshot.replay.tabs[0].group = "login";
  snapshot.replay.tabs.push({ ...snapshot.replay.tabs[0], id: "second", sequence: 9, group: "admin" });
  snapshot.replay.folded_groups = ["admin"];
  await f.adopt(snapshot);
  assert.equal(mine.group, "login");
  assert.equal(f.state.replayTabs.find((tab) => tab.id === "second").group, "admin");
  assert.deepEqual(plain(f.state.replayFoldedGroups), ["admin"]);
  const saved = plain(f.context.snapshotWorkspaceState());
  assert.deepEqual(saved.replay.tabs.map((tab) => tab.group), ["login", "admin"]);
  assert.deepEqual(saved.replay.folded_groups, ["admin"]);
  assert.equal(f.context.cloneReplayTabState(mine).group, "login");
  f.state.replayFoldedGroups = ["admin", "login"];
  f.context.scheduleWorkspaceStateSave();
  f.context.flushWorkspaceStateOnUnload({ type: "pagehide" });
  const unload = JSON.parse(await f.beacons[0].blob.text());
  assert.deepEqual(unload.replay.tabs.map((tab) => tab.group), ["login", "admin"]);
  assert.deepEqual(unload.replay.folded_groups, ["admin", "login"]);
});

test("a group taken away elsewhere goes here too, and one given here stays", async () => {
  const f = fixture();
  const [a, b] = [f.tab("a"), f.tab("b")];
  a.group = "login";
  f.seed([a, b]);
  b.group = "admin";
  const snapshot = f.remote([a, b], 12);
  // A tab that a CLI opened in no group comes without the field.
  delete snapshot.replay.tabs[0].group;
  delete snapshot.replay.tabs[1].group;
  f.state.replayFoldedGroups = ["admin"];
  await f.adopt(snapshot);
  assert.equal(a.group, "");
  assert.equal(b.group, "admin");
  assert.deepEqual(plain(f.state.replayFoldedGroups), ["admin"], "folded here since the last save");
  assert.equal(f.context.workspaceSaveConflictPending, false);
});
