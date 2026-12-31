// One check that found the same on many paths of a host is one row, and what is
// under it opens. Synthetic findings; no server and no scan.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const minute = n => new Date(Date.UTC(2026, 0, 1, 0, n)).toISOString();
let made = 0;
const finding = (title, path, more = {}) => ({ id: `f${++made}`, record_id: `r${made}`, found_at: minute(1_000 - made),
  severity: "low", category: "header", title, scheme: "https", host: "example.com", path, ...more });

function fixture(findings) {
  const loads = [], jumps = [], filters = {}, handlers = {};
  for (const name of ["Severity", "Category", "Search"]) filters[`findingsFilter${name}`] = { value: "" };
  const shell = { clientHeight: 400, scrollTop: 0, addEventListener() {} };
  const body = { innerHTML: "", addEventListener(type, callback) { handlers[type] = callback; },
    closest: selector => selector === "table" ? null : shell, querySelector: () => null };
  const c = loadFunctions(["renderFindings", "renderFindingsVirtual", "getFindingsRowHeight", "measuredRowPitch", "getFilteredFindings", "toggleFindingsSort", "toggleFindingsGroup", "updateFindingsSelection", "scrollFindingsToId",
    "findingsArrowNav", "displayHost", "extractHostPort", "defaultSummaryPortForScheme", "escapeHtml",
    "severityClass", "severityLabel", "agentPointedAt", "resetFindingsUiState", "isEditableTarget"], {
    HTMLElement: class HTMLElement {},
    state: { activeTool: "proxy", activeProxyTab: "findings", items: [] }, els: { findingsBody: body, ...filters },
    findingsData: findings, selectedFindingId: null, findingsSortKey: "found_at", findingsSortDir: "desc",
    SEVERITY_ORDER: { critical: 0, high: 1, medium: 2, low: 3, info: 4 },
    FINDINGS_ROW_HEIGHT: 30, FINDINGS_BUFFER_ROWS: 200, measuredFindingsRowHeight: 30,
    updateCategoryFilter() {}, updateFindingsSortHeaders() {}, formatTimestamp: value => value,
    updateFindingsBadge() {}, refreshHistoryFindings() {}, getActiveModalAction: () => null,
    clearFindingDetail() { c.selectedFindingId = null; }, jumpToTransaction: id => jumps.push(id),
    loadFindingDetail: id => loads.push(id), currentSessionId: () => "s", findingsStateGeneration: 0,
    findingsLoadGeneration: 0, findingsBadgeRefreshTimer: 0, findingsListRefreshTimer: 0,
    document: { addEventListener(type, callback) { handlers[type] = callback; } },
  });
  // The list's own handlers, without the actions that send.
  const source = appSource.slice(appSource.indexOf("function bindFindingsEvents()"));
  const part = (from, to) => source.slice(source.indexOf(from), source.indexOf(to, source.indexOf(from)));
  vm.runInContext(part("  if (els.findingsBody) {", "\n  if (els.findingsDetailClose) {"), c);
  vm.runInContext(part("  // Arrow key navigation", "\n  // Findings detail search"), c);
  c.renderFindings();
  const f = {
    c, loads, jumps, filters, body,
    /** The rows as drawn: `Title /path ×N`, with + before an open one and > before one under it. */
    rows: () => [...body.innerHTML.matchAll(/<tr class="history-row[^]*?<\/tr>/g)].map(([row]) => {
      const text = name => row.match(new RegExp(`<td class="findings-col-${name}[^]*?</td>`))[0].replace(/<[^>]*>/g, " ").trim().replace(/\s+/g, " ");
      const count = /×\d+/.exec(text("title"))?.[0];
      const mark = /findings-under/.test(row) ? ">" : /aria-expanded="true"/.test(row) ? "+" : "";
      return `${mark}${text("title").replace(` ${count}`, "")} ${text("path")}${count ? ` ${count}` : ""}`;
    }),
    /** A click on the count of, or on, the row that shows this path. */
    click(path, on = "count", type = "click") {
      const id = findings.find(it => it.path === path).id;
      const row = { dataset: { findingId: id, recordId: findings.find(it => it.id === id).record_id } };
      const closest = selector => selector === ".findings-count" ? (on === "count" ? {} : null) : row;
      handlers[type]({ target: { closest } });
    },
    key(key, more = {}) {
      let prevented = false;
      handlers.keydown({ key, target: {}, preventDefault() { prevented = true; }, ...more });
      return prevented;
    },
    selected: () => findings.find(it => it.id === c.selectedFindingId)?.path,
  };
  return f;
}
const three = () => [
  finding("Missing HSTS", "/a"), finding("Server version", "/a"), finding("Missing HSTS", "/b"),
  finding("Missing HSTS", "/c"), finding("Missing HSTS", "/other", { host: "api.example.com" }),
];

test("the same finding on a host is one row with its count, and the newest stands for it", () => {
  const f = fixture(three());
  assert.deepEqual(f.rows(), ["Missing HSTS /a ×3", "Server version /a", "Missing HSTS /other"]);
  assert.equal((f.body.innerHTML.match(/findings-count/g) || []).length, 1, "one alone has no count");
});

test("a more severe one stands for the others, however old", () => {
  const f = fixture([finding("Token in URL", "/new"), finding("Other", "/x"),
    finding("Token in URL", "/old", { severity: "high" }), finding("Token in URL", "/older", { severity: "high" })]);
  assert.deepEqual(f.rows(), ["Other /x", "Token in URL /old ×3"]);
});

test("one host is one host with its default port or without, another check is another row", () => {
  const f = fixture([finding("A", "/1", { host: "Example.com:443" }), finding("A", "/2"), finding("A", "/3", { rule_id: "nuclei:x" }),
    finding("A", "/4", { category: "cookie" }), finding("A", "/5", { host: "example.com:8443" })]);
  assert.deepEqual(f.rows(), ["A /1 ×2", "A /3", "A /4", "A /5"]);
});

test("what the agent wrote is never put with another", () => {
  const agent = { rule_id: "agent:note", severity: "high" };
  const f = fixture([finding("Order of another user", "/1", agent), finding("Order of another user", "/2", agent)]);
  assert.deepEqual(f.rows(), ["Order of another user /1", "Order of another user /2"]);
});

test("a press on the count opens and closes the row and reads nothing", () => {
  const f = fixture(three());
  f.click("/a");
  assert.deepEqual(f.rows(), ["+Missing HSTS /a ×3", ">Missing HSTS /b", ">Missing HSTS /c", "Server version /a", "Missing HSTS /other"]);
  assert.equal(f.selected(), undefined);
  f.click("/a", "count", "dblclick");
  assert.deepEqual(f.jumps, [], "two presses on the count are two presses, not a jump");
  f.click("/a");
  assert.deepEqual(f.rows(), ["Missing HSTS /a ×3", "Server version /a", "Missing HSTS /other"]);
  assert.deepEqual(f.loads, []);
});

test("Right opens the selected row, the arrows go through what is under it, Left closes from there", () => {
  const f = fixture(three());
  assert.equal(f.key("ArrowRight"), false, "nothing is selected");
  f.click("/a", "row");
  assert.equal(f.key("ArrowLeft"), false, "it is closed");
  assert.equal(f.key("ArrowRight", { metaKey: true }), false);
  assert.equal(f.key("ArrowRight"), true);
  assert.equal(f.rows().length, 5);
  assert.equal(f.key("ArrowRight"), false, "it is open");
  f.key("ArrowDown"); f.key("ArrowDown");
  assert.equal(f.selected(), "/c");
  assert.equal(f.key("ArrowLeft"), true);
  assert.deepEqual(f.rows(), ["Missing HSTS /a ×3", "Server version /a", "Missing HSTS /other"]);
  assert.equal(f.selected(), "/a", "the row that holds it");
  assert.equal(f.loads.at(-1), f.c.selectedFindingId, "and the pane shows what is selected");
  f.key("ArrowDown");
  assert.equal(f.key("ArrowRight"), false, "a finding alone has nothing under it");
});

test("the filters and the search count what they leave, and sorting goes for both levels", () => {
  const all = [finding("Error page", "/b", { severity: "high" }), finding("Cookie", "/z"), finding("Error page", "/c", { severity: "medium" }),
    finding("Error page", "/a", { severity: "medium" }), finding("Error page", "/d")];
  const f = fixture(all);
  f.filters.findingsFilterSeverity.value = "medium";
  f.c.renderFindings();
  assert.deepEqual(f.rows(), ["Error page /b ×3"]);
  f.filters.findingsFilterSeverity.value = "";
  f.c.renderFindings();
  f.click("/b");
  f.c.toggleFindingsSort("path");
  assert.deepEqual(f.rows(), ["+Error page /b ×4", ">Error page /a", ">Error page /c", ">Error page /d", "Cookie /z"]);
  f.c.toggleFindingsSort("path");
  assert.deepEqual(f.rows(), ["Cookie /z", "+Error page /b ×4", ">Error page /d", ">Error page /c", ">Error page /a"]);
  f.filters.findingsFilterSearch.value = "/c";
  f.c.renderFindings();
  assert.deepEqual(f.rows(), ["Error page /c"]);
});

test("a finding that comes in does not take the one that is read from the screen", () => {
  const f = fixture(three());
  f.click("/a", "row");
  f.c.findingsData = [finding("Missing HSTS", "/newer", { found_at: minute(2_000) }), ...f.c.findingsData];
  f.c.renderFindings();
  assert.equal(f.selected(), "/a", "its pane stays open");
  assert.deepEqual(f.rows()[0], "Missing HSTS /a ×4");
  f.key("ArrowRight");
  assert.deepEqual(f.rows().slice(0, 4), ["+Missing HSTS /newer ×4", ">Missing HSTS /a", ">Missing HSTS /b", ">Missing HSTS /c"]);
  assert.equal(f.selected(), "/a");
});

// One of three was called Low, and the whole row said Low ×3 until it was left.
test("a row says what its most severe finding is while a lesser one of it is read", () => {
  const medium = { severity: "medium" }, title = "Traceback";
  const all = [finding(title, "/a", medium), finding("Other", "/x", medium), finding(title, "/b", medium), finding(title, "/c", medium)];
  const f = fixture(all);
  f.c.findingsSortKey = "severity";
  f.click("/a", "row");
  all[0].severity = "low";
  f.c.renderFindings();
  const severities = () => [...f.body.innerHTML.matchAll(/severity-badge severity-(\w+)/g)].map(([, name]) => name);
  assert.deepEqual(f.rows(), ["Other /x", "+Traceback /b ×3", ">Traceback /c", ">Traceback /a"]);
  assert.deepEqual([severities().join(), f.selected()], ["medium,medium,medium,low", "/a"]);
  // It was chosen with another row, and the row closes all the same.
  f.c.state._findingsChosen = all.map((it) => it.id);
  assert.equal(f.key("ArrowLeft"), true);
  assert.deepEqual(f.rows(), ["Other /x", "Traceback /b ×3"]);
  assert.deepEqual([severities().join(), f.selected()], ["medium,medium", "/b"]);
});

test("another session starts with its rows closed", () => {
  const all = three(), f = fixture(all);
  f.click("/a");
  f.c.resetFindingsUiState();
  f.c.findingsData = all;
  f.c.renderFindings();
  assert.deepEqual(f.rows()[0], "Missing HSTS /a ×3");
});
