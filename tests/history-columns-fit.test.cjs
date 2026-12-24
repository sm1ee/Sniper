// The HTTP table's columns share the width there is, so that none is out of
// sight on a window of an ordinary size. A width the person set is kept.
const assert = require("node:assert/strict");
const vm = require("node:vm");
const test = require("node:test");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const constant = (name) => appSource.match(new RegExp(`^const ${name} = [\\[{][^]*?[\\]}];`, "m"))[0];
const sum = (widths) => Object.values(widths).reduce((total, width) => total + width, 0);

function fixture({ room, sizePx = 12, set = {}, order }) {
  const styles = {}, state = { displaySettings: { sizePx }, historyColumnWidths: {} };
  const c = loadFunctions(["applyHistoryColumnWidths", "fittedHistoryColumnWidths", "sanitizeHistoryColumnWidths", "clamp"], {
    state,
    els: { historyTable: {
      parentElement: { clientWidth: room },
      style: { setProperty(key, value) { styles[key] = value; } },
      querySelectorAll: () => [],
    } },
  });
  for (const name of ["HISTORY_COLUMN_RULES", "DEFAULT_HISTORY_COLUMN_ORDER"]) {
    vm.runInContext(`${constant(name)}\nglobalThis.${name} = ${name};`, c);
  }
  state.historyColumnWidths = c.sanitizeHistoryColumnWidths(set);
  state.historyColumnOrder = order || [...c.DEFAULT_HISTORY_COLUMN_ORDER];
  c.applyHistoryColumnWidths();
  const shown = Object.fromEntries(Object.keys(state.historyColumnWidths)
    .map((key) => [key, parseFloat(styles[`--history-col-${key}`])]));
  return { c, state, shown, styles, rules: c.HISTORY_COLUMN_RULES };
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

test("the table scrolls when even the least widths do not fit", () => {
  const { shown, rules } = fixture({ room: 700 });
  assert.equal(shown.path, rules.path.min);
  assert.ok(sum(shown) > 700);
});

test("large text gives way less, and the number keeps five digits", () => {
  const { shown, rules } = fixture({ room: 700, sizePx: 20 });
  assert.ok(shown.started_at > rules.started_at.min);
  assert.ok(shown.index >= 5 * 0.6 * 20 + 20);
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
