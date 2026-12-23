// The page holds the newest 5,000 findings, and its filters and search see no
// others. A High filter that lists nothing must not read as "there is none".
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function fixture() {
  const counts = { listed: 0, all: 0 };
  const bar = { children: [], append(node) { node.remove = () => { bar.children = []; }; bar.children.push(node); },
    querySelector: () => bar.children[0] || null };
  const c = loadFunctions(["loadFindings", "fetchFindingsCount", "commitFindingsBadgeCount", "updateFindingsBadge",
    "formatCappedCount", "retainedEntriesCap"], {
    state: { settings: { max_entries: 20000 } }, FINDINGS_LIST_LIMIT: 5000, findingsData: [], findingsBadgeCount: 0,
    findingsLoadPromise: null, findingsLoadSessionId: null, findingsStateGeneration: 0, findingsLoadGeneration: 0,
    findingsCountReadGeneration: 0, findingsCountAcceptedGeneration: 0, findingsEventEpoch: 0,
    els: { findingsBadge: { classList: { toggle() {} } }, findingsFilterSearch: { parentElement: bar } },
    document: { createElement: () => ({}) },
    currentSessionId: () => "session-a", sessionQueryPath: path => path, jsonArray: value => value,
    refreshHistoryFindings() {}, renderFindings() {},
    fetch: async path => ({ ok: true, json: async () => path.includes("/count")
      ? { count: counts.all } : Array.from({ length: counts.listed }, (_, id) => ({ id })) }),
  });
  return async (listed, all) => {
    Object.assign(counts, { listed, all });
    await c.loadFindings();
    return bar.children.map(node => node.textContent);
  };
}

// Grouped as the machine's locale groups them.
const note = (listed, all) => `Newest ${listed.toLocaleString()} of ${all.toLocaleString()}`;

test("the Findings toolbar says when the list leaves older findings out", async () => {
  const load = fixture();
  assert.deepEqual(await load(4999, 4999), []);
  assert.deepEqual(await load(5000, 5000), []);
  assert.deepEqual(await load(5000, 12345), [note(5000, 12345)]);
  assert.deepEqual(await load(5000, 12346), [note(5000, 12346)], "one note, kept current");
  assert.deepEqual(await load(3, 3), [], "gone after Clear");
});

test("a count that is ahead of a short list is not a limit", async () => {
  assert.deepEqual(await fixture()(10, 11), []);
});
