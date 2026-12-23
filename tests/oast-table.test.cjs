// The callback list had the newest at the bottom, headers that did nothing
// and no way to walk it with the keyboard, unlike every other list.
const assert = require("node:assert/strict");
const test = require("node:test");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

// As the server lists them: the one that came last is first.
const callbacks = [
  { id: "c", received_at: "2026-12-23T04:00:01.500Z", protocol: "dns", remote_addr: "192.0.2.9:53", correlation_id: "c" },
  { id: "b", received_at: "2026-12-23T04:00:01.500Z", protocol: "dns", remote_addr: "192.0.2.9:53", correlation_id: "k" },
  { id: "a", received_at: "2026-12-23T04:00:00Z", protocol: "http", remote_addr: "192.0.2.10:9", correlation_id: "k" },
];
const table = (sort) => loadFunctions(["sortedOastCallbacks", "toggleOastSort"], {
  state: { oastCallbacks: callbacks, oastSort: sort }, renderOastCallbacks: () => {},
});
const ids = (c) => Array.from(c.sortedOastCallbacks(), (cb) => cb.id).join("");

test("the newest callback is on top, and of two at one time the later one", () => {
  assert.equal(ids(table({ key: "received_at", direction: "desc" })), "cba");
  assert.match(appSource, /oastSort: \{ key: "received_at", direction: "desc" \}/);
});

test("a header sorts by its column and turns round on a second press", () => {
  const c = table({ key: "received_at", direction: "desc" });
  c.toggleOastSort("remote_addr");
  assert.equal(ids(c), "bca", "192.0.2.9 comes before 192.0.2.10");
  c.toggleOastSort("remote_addr");
  assert.equal(ids(c), "acb");
  c.toggleOastSort("received_at");
  assert.equal(ids(c), "cba", "time starts with the newest");
});

test("the arrow keys walk the list as it is shown, and stop at its ends", () => {
  const picked = [];
  const c = loadFunctions(["clamp", "sortedOastCallbacks", "moveOastSelection"], {
    state: { oastCallbacks: callbacks, oastSort: { key: "received_at", direction: "desc" }, selectedOastId: null },
    selectOastCallback: (id) => { picked.push(id); c.state.selectedOastId = id; },
    els: { oastTableBody: { querySelector: () => null } },
  });
  for (const step of [1, 1, 1, 1, -1]) c.moveOastSelection(step);
  assert.equal(picked.join(""), "cbab");
});
