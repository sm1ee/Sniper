// A right-click on the HTTP table's header chooses which columns it shows.
const assert = require("node:assert/strict");
const vm = require("node:vm");
const test = require("node:test");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const constant = (name) => appSource.match(new RegExp(`^const ${name} = [\\[{][^]*?[\\]}];`, "m"))[0];

function fixture(hidden = []) {
  const calls = [], menus = [];
  const state = { historyHiddenColumns: hidden, historyColumnWidths: {}, _historyColumnsGone: [] };
  const c = loadFunctions(["shownHistoryColumns", "toggleHistoryColumn", "showHistoryColumnMenu", "resetHistoryColumns",
    "sanitizeHistoryHiddenColumns", "redrawHistoryColumns"], {
    state,
    createDefaultHistoryColumnWidths: () => ({ host: 320 }),
    showChoiceMenu: (anchor, sections) => menus.push({ anchor, sections }),
    renderHistoryHeader: () => calls.push("header"),
    applyHistoryColumnWidths: () => calls.push("widths"),
    renderHistory: () => calls.push("rows"),
    scheduleUiSettingsSave: () => calls.push("save"),
  });
  for (const name of ["HISTORY_COLUMN_RULES", "HISTORY_COLUMN_DEFS", "DEFAULT_HISTORY_COLUMN_ORDER"]) {
    vm.runInContext(`${constant(name)}\nglobalThis.${name} = ${name};`, c);
  }
  state.historyColumnOrder = [...c.DEFAULT_HISTORY_COLUMN_ORDER];
  return { c, state, calls, menus };
}

test("the menu hides a column and shows it again at its place", () => {
  const { c, state, calls, menus } = fixture();
  c.showHistoryColumnMenu("header");
  const rows = () => menus[0].sections()[0].rows;
  assert.equal(menus[0].anchor, "header");
  assert.deepEqual([...rows()].map((row) => row.label).slice(0, 3), ["#", "Host", "Method"]);
  const tls = () => rows().find((row) => row.label === "TLS");
  assert.equal(tls().on, true);
  assert.equal(tls().keep, true, "several can be chosen in one go");
  tls().pick();
  assert.equal(tls().on, false);
  assert.ok(!c.shownHistoryColumns().includes("tls"));
  assert.deepEqual(calls, ["header", "widths", "rows", "save"]);
  tls().pick();
  assert.deepEqual([...c.shownHistoryColumns()], [...c.DEFAULT_HISTORY_COLUMN_ORDER]);
  assert.deepEqual([...state.historyHiddenColumns], []);
});

test("a column with no room has no mark, and one that is asked for stays", () => {
  const { c, state, menus } = fixture();
  state._historyColumnsGone = ["tls"];
  c.showHistoryColumnMenu("header");
  const tls = menus[0].sections()[0].rows.find((row) => row.label === "TLS");
  assert.equal(tls.on, false);
  tls.pick();
  assert.deepEqual([...state.historyHiddenColumns], []);
  assert.equal(state.historyColumnWidths.tls, c.HISTORY_COLUMN_RULES.tls.min, "a width that is set gives no way");
});

test("the last column stays", () => {
  const { c, calls } = fixture();
  for (const key of c.DEFAULT_HISTORY_COLUMN_ORDER) c.toggleHistoryColumn(key);
  assert.equal(c.shownHistoryColumns().length, 1);
  assert.equal(calls.filter((call) => call === "save").length, c.DEFAULT_HISTORY_COLUMN_ORDER.length - 1);
});

test("reset puts back every column, its place and its width", () => {
  const { c, state, menus } = fixture(["tls", "mime"]);
  state.historyColumnOrder.reverse();
  state.historyColumnWidths = { host: 700 };
  c.showHistoryColumnMenu("header");
  const reset = menus[0].sections().at(-1).rows[0];
  assert.deepEqual([reset.label, reset.on, reset.keep], ["Reset columns", undefined, undefined]);
  reset.pick();
  assert.deepEqual([...c.shownHistoryColumns()], [...c.DEFAULT_HISTORY_COLUMN_ORDER]);
  assert.equal(state.historyColumnWidths.host, 320);
});

test("a saved list that names no known column, or all of them, hides nothing", () => {
  const { c } = fixture();
  const read = (value) => [...c.sanitizeHistoryHiddenColumns(value)];
  assert.deepEqual(read(undefined), []);
  assert.deepEqual(read(["tls", "moon", "tls"]), ["tls"]);
  assert.deepEqual(read([...c.DEFAULT_HISTORY_COLUMN_ORDER]), []);
  assert.match(appSource, /state\.historyHiddenColumns = sanitizeHistoryHiddenColumns\(snapshot\?\.history_hidden_columns\);/);
  assert.match(appSource, /history_hidden_columns: \[\.\.\.state\.historyHiddenColumns\],/);
});

test("a choice that is kept open draws its mark again and keeps the focus", () => {
  let picked = 0, on = false, closed = 0, focused = null;
  const buttons = () => [...Array(2).keys()].map((index) => ({ index, focus() { focused = index; }, getAttribute: () => null,
    closest() { return drawn[index]; } }));
  let drawn = [];
  const listeners = {};
  const menu = { setAttribute() {}, addEventListener: (type, run) => { listeners[type] = run; }, querySelectorAll: () => drawn,
    set innerHTML(value) { this.html = value; drawn = buttons(); } };
  const { showChoiceMenu } = loadFunctions(["showChoiceMenu"], {
    document: { createElement: () => menu }, escapeHtml: (text) => text, placeMenuAt() {},
    closeSessionContextMenu: () => { closed += 1; },
  });
  showChoiceMenu({ focus() {} }, () => [{ rows: [{ label: "A" }, { label: "B", on, keep: true, pick() { picked += 1; on = !on; } }] }]);
  closed = 0;
  let stopped = false;
  listeners.click({ target: drawn[1], stopPropagation() { stopped = true; } });
  assert.deepEqual([picked, closed, stopped, focused], [1, 0, true, 1]);
  assert.match(menu.html, /role="menuitemcheckbox" aria-checked="true">B/);
});
