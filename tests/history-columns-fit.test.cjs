// The HTTP table's columns share the width there is, so that none is out of
// sight on a window of an ordinary size. A width the person set is kept.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const test = require("node:test");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const constant = (name) => appSource.match(new RegExp(`^const ${name} = [\\[{][^]*?[\\]}];`, "m"))[0];
const sum = (widths) => Object.values(widths).reduce((total, width) => total + width, 0);

function fixture({ room, sizePx = 12, set = {}, order }) {
  const styles = {}, drawn = [], state = { displaySettings: { sizePx }, historyColumnWidths: {}, sortKey: "index" };
  const c = loadFunctions(["applyHistoryColumnWidths", "fittedHistoryColumnWidths", "sanitizeHistoryColumnWidths", "clamp"], {
    state,
    els: { historyTable: {
      parentElement: { clientWidth: room },
      style: { setProperty(key, value) { styles[key] = value; } },
      querySelectorAll: () => [],
    } },
    renderHistoryHeader: () => drawn.push("header"),
    renderHistory: () => drawn.push("rows"),
  });
  for (const name of ["HISTORY_COLUMN_RULES", "DEFAULT_HISTORY_COLUMN_ORDER", "HISTORY_COLUMNS_THAT_GO"]) {
    vm.runInContext(`${constant(name)}\nglobalThis.${name} = ${name};`, c);
  }
  state.historyColumnWidths = c.sanitizeHistoryColumnWidths(set);
  state.historyColumnOrder = order || [...c.DEFAULT_HISTORY_COLUMN_ORDER];
  c.applyHistoryColumnWidths();
  const shown = Object.fromEntries(Object.keys(state.historyColumnWidths)
    .filter((key) => `--history-col-${key}` in styles).map((key) => [key, parseFloat(styles[`--history-col-${key}`])]));
  return { c, state, shown, styles, drawn, rules: c.HISTORY_COLUMN_RULES };
}

test("every column is in sight on a 1440px window beside the session list", () => {
  const { shown, styles, rules } = fixture({ room: 1235 });
  assert.equal(sum(shown), 1235);
  assert.equal(styles["--history-table-width"], "1235px");
  for (const [key, width] of Object.entries(shown)) assert.ok(width >= rules[key].min, `${key} is ${width}`);
});

test("the short columns give way before Host and URL do", () => {
  const { shown, rules } = fixture({ room: 1600 });
  assert.equal(shown.host, rules.host.default);
  // And the few pixels that rounding leaves.
  assert.ok(shown.path >= rules.path.default && shown.path < rules.path.default + 10);
  assert.ok(shown.notes < rules.notes.default);
});

test("what is over goes to the URL", () => {
  const { shown, rules } = fixture({ room: 2400 });
  assert.equal(sum(shown), 2400);
  assert.equal(shown.host, rules.host.default);
  assert.ok(shown.path > rules.path.default);
});

test("a width the person set is kept, and the others share the rest", () => {
  const { shown, state } = fixture({ room: 1500, set: { host: 444 } });
  assert.equal(shown.host, 444);
  assert.equal(sum(shown), 1500);
  // What is shown is not what is saved, or a narrow window would set them all.
  assert.equal(state.historyColumnWidths.path, 420);
});

test("the last column takes what is over when the person set the URL", () => {
  const { shown } = fixture({ room: 2400, set: { path: 300 } });
  assert.equal(shown.path, 300);
  assert.equal(sum(shown), 2400);
  assert.ok(shown.started_at > 176);
});

// They were past the table's edge, with Status and Time among them.
test("where even the least widths do not fit, the columns read least go", () => {
  for (const [room, gone] of [[930, ["tls"]], [847, ["edited", "tls"]], [700, ["edited", "mime", "notes", "tls"]],
    [507, ["edited", "length", "mime", "notes", "started_at", "tls"]]]) {
    const { c, state, shown, drawn } = fixture({ room });
    assert.deepEqual([...state._historyColumnsGone].sort(), gone, `at ${room}`);
    assert.equal(sum(shown), room);
    assert.deepEqual([...c.shownHistoryColumns()], [...c.DEFAULT_HISTORY_COLUMN_ORDER].filter((key) => key in shown));
    assert.deepEqual(drawn, ["header", "rows"]);
    c.applyHistoryColumnWidths();
    assert.equal(drawn.length, 2, "drawn again only when other columns go");
  }
});

test("a column stays that the table is sorted by, or that the person set", () => {
  const { c, state, shown } = fixture({ room: 847, set: { edited: 80 } });
  assert.equal(shown.edited, 80);
  state.sortKey = "tls";
  c.applyHistoryColumnWidths();
  assert.ok(!state._historyColumnsGone.includes("tls"));
});

test("a table with widths that the person set scrolls when they do not fit", () => {
  const { shown } = fixture({ room: 507, set: { host: 500, path: 400 } });
  assert.deepEqual([shown.host, shown.path], [500, 400]);
  assert.ok(sum(shown) > 507);
});

test("no column goes where the table scrolls without it too", () => {
  for (const [room, set] of [[1080, { path: 900 }], [1080, { host: 500, path: 400 }], [507, { host: 500, path: 400 }]]) {
    const { c, state, shown } = fixture({ room, set });
    assert.ok(sum(shown) > room);
    assert.deepEqual([...state._historyColumnsGone], []);
    assert.equal(c.shownHistoryColumns().length, c.DEFAULT_HISTORY_COLUMN_ORDER.length);
  }
  // With a little more room it fits, and they go as before.
  const { state, shown } = fixture({ room: 1280, set: { path: 900 } });
  assert.equal(state._historyColumnsGone.length, 6);
  assert.equal(sum(shown), 1280);
});

test("a table that is out of view keeps the columns it has", () => {
  const { c, state, drawn } = fixture({ room: 507 });
  c.els.historyTable.parentElement.clientWidth = 0;
  c.applyHistoryColumnWidths();
  assert.equal(state._historyColumnsGone.length, 6);
  assert.equal(drawn.length, 2);
});

test("large text gives way less, and the number keeps six digits", () => {
  const { shown, rules } = fixture({ room: 1100, sizePx: 20 });
  assert.ok(shown.started_at > rules.started_at.min);
  // The style sheet's own floor. With less counted here the table scrolled by the rest.
  const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8");
  const [, digits, more] = css.match(/\.history-table \.col-index\s*\{[^}]*calc\((\d)ch \+ (\d+)px\)/);
  assert.ok(shown.index >= digits * 0.6 * 20 + Number(more), `${shown.index}`);
});

test("a note keeps room to be read, and a row of another day room to say it", () => {
  const { c, state, shown, styles, rules } = fixture({ room: 1200 });
  assert.equal(shown.started_at, rules.started_at.min);
  assert.ok(shown.notes >= 138, `Notes is ${shown.notes}`);
  state._historyOlderDay = true;
  c.applyHistoryColumnWidths();
  assert.equal(styles["--history-col-started_at"], "132px");
});

test("Status stands before Modified, so the narrowest window still has it", () => {
  const { c } = fixture({ room: 700 });
  const order = c.DEFAULT_HISTORY_COLUMN_ORDER;
  assert.equal(order.indexOf("edited"), order.indexOf("status") + 1);
});

test("a hidden table keeps the widths as they are set", () => {
  const { shown, state } = fixture({ room: 0 });
  assert.deepEqual(shown, { ...state.historyColumnWidths });
});

test("the fit watches the width of the list and not its height, which it changes itself", () => {
  const watched = [];
  const context = loadFunctions(["wireHistoryColumnFit"], {
    ResizeObserver: class { observe(element) { watched.push(element); } },
    document: { getElementById: (id) => id },
    els: { historyTable: { parentElement: "shell", tHead: "head" } },
  });
  context.wireHistoryColumnFit();
  assert.deepEqual(watched, ["historyColumnResizeHelp", "head"]);
  const css = fs.readFileSync(path.join(__dirname, "..", "web", "styles.css"), "utf8");
  assert.match(css, /\n#historyColumnResizeHelp \{[^}]*position: static;[^}]*width: auto;[^}]*height: 0;/);
});

test("the columns stay as they are while a note is edited, since its rows are not drawn anew", () => {
  const { c, state, styles, drawn } = fixture({ room: 1235 });
  const input = { dataset: {} }, before = { ...styles };
  let editor = input;
  c.els.historyTableBody = { querySelector: (selector) => (selector === "input.note-inline-input" ? editor : null) };
  c.els.historyTable.parentElement.clientWidth = 847;
  c.applyHistoryColumnWidths();
  assert.deepEqual([[...state._historyColumnsGone], drawn, styles], [[], [], before]);
  assert.equal(input.dataset.historyRenderPending, "true");
  editor = null;
  c.applyHistoryColumnWidths();
  assert.deepEqual([[...state._historyColumnsGone], drawn, styles["--history-table-width"]], [["tls", "edited"], ["header", "rows"], "847px"]);
});
