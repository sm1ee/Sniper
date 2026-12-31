// Local Findings filtering only. Extract the real input handler and render
// helpers, with synthetic saved metadata and inert timers; never boot the app.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions, toggleButton } = require("./frontend-test-helpers.cjs");

const emptyMessage = "No findings yet: the passive scan looks for them in captured requests.";
const filteredMessage = "No findings match your filters.";
const row = (id, title) => Object.freeze({
  id, record_id: `record-${id}`, severity: "info", category: "header", title,
  host: "example.com", path: "/saved", found_at: "2026-10-11T00:00:00Z",
});

function fixture(data = [row("alpha", "Alpha saved entry"), row("beta", "Beta saved entry")]) {
  const rows = Object.freeze(data);
  const timers = new Map(), handlers = new Map();
  let nextTimer = 0, paints = 0, tablePaints = 0;
  const badgeClasses = new Set();
  const shell = { clientHeight: 300, scrollTop: 0 };
  const table = { tHead: { getBoundingClientRect: () => ({ height: 29 }) } };
  const body = {
    innerHTML: "", querySelector: () => null,
    closest: selector => selector === "table" ? table : shell,
  };
  const els = {
    findingsBody: body,
    findingsFilterSeverity: { value: "" },
    findingsFilterCategory: { value: "", options: [{ value: "", dataset: {} }, { value: "header", dataset: {} }], appendChild() {} },
    findingsFilterSearch: { value: "", addEventListener: (name, handler) => handlers.set(name, handler) },
    findingsInScopeOnly: toggleButton(),
    findingsBadge: { textContent: "", title: "", classList: {
      toggle(name, enabled) { if (enabled) badgeClasses.add(name); else badgeClasses.delete(name); },
    } },
  };
  const state = { activeSession: { id: "session-a" }, _findingsEntries: [], _findingsRead: true };
  const forbidden = action => () => assert.fail(`Unexpected ${action}`);
  const clearTimeout = id => timers.delete(id);
  const c = loadFunctions([
    "getFilteredFindings", "renderFindings", "updateCategoryFilter", "ensureFindingsCategoryOption",
    "renderFindingsVirtual", "getFindingsRowHeight", "measuredRowPitch", "severityClass", "severityLabel", "escapeHtml",
    "resetFindingsUiState", "clearFindingDetail", "updateFindingsSelection", "setFindingDetailActionsEnabled", "resetFindingsSearchUi",
    "updateFindingsBadge", "formatCappedCount", "retainedEntriesCap",
    "displayHost", "extractHostPort", "defaultSummaryPortForScheme",
  ], { refreshHistoryFindings() {},
    state, els, findingsData: rows, selectedFindingId: null, findingsDetailGeneration: 0,
    findingsStateGeneration: 0, findingsLoadGeneration: 0, findingsBadgeCount: rows.length,
    findingsLoadPromise: null, findingsLoadSessionId: null, lastFindingsBadgePollAt: 0,
    findingsBadgeRefreshTimer: 0, findingsListRefreshTimer: 0,
    findingsSortKey: "severity", findingsSortDir: "asc",
    SEVERITY_ORDER: { critical: 0, high: 1, medium: 2, low: 3, info: 4 },
    BUILTIN_FINDING_CATEGORIES: new Set(["header", "known_cve"]), BUILTIN_RULE_LABELS: { header: "Headers", known_cve: "Known CVE" },
    FINDINGS_ROW_HEIGHT: 30, FINDINGS_BUFFER_ROWS: 5, measuredFindingsRowHeight: 30,
    isInScopeHost: host => host === "example.com", formatTimestamp: value => value,
    document: { getElementById: () => null, createElement: () => ({ dataset: {} }) },
    getCMView: () => null,
    fetch: forbidden("API call"), loadFindingDetail: forbidden("detail read"),
    window: { clearTimeout }, clearTimeout,
    setTimeout(callback, delay) {
      assert.equal(delay, 200);
      const id = ++nextTimer;
      timers.set(id, callback);
      return id;
    },
  });
  // Bind only the production search input callback, without action controls.
  const start = appSource.indexOf("  if (els.findingsFilterSearch) {", appSource.indexOf("function bindFindingsEvents()"));
  const end = appSource.indexOf("  if (els.findingsInScopeOnly) {", start);
  assert.ok(start >= 0 && end > start);
  vm.runInContext(appSource.slice(start, end), c);
  const render = c.renderFindings;
  c.renderFindings = () => { paints++; return render(); };
  const renderTable = c.renderFindingsVirtual;
  c.renderFindingsVirtual = () => { tablePaints++; return renderTable(); };
  c.renderFindings();
  c.updateFindingsBadge();
  return {
    c, els, state, body, rows, timers, badgeClasses, paints: () => paints, tablePaints: () => tablePaints,
    input(value) { els.findingsFilterSearch.value = value; handlers.get("input")(); },
    flush() { for (const [id, callback] of [...timers]) { timers.delete(id); callback(); } },
    ids: () => Array.from(state._findingsEntries, item => item.id),
    assertMessage(message) {
      assert.equal(body.innerHTML, `<tr class="empty-row"><td colspan="6">${message}</td></tr>`);
    },
  };
}

for (const query of ["does-not-match", "別の項目🔎"]) {
  test(`unmatched local Findings search distinguishes filtered results from no saved findings: ${query}`, () => {
    const f = fixture();
    const original = JSON.stringify(f.rows);
    f.input(query);
    f.flush();
    assert.deepEqual(f.ids(), []);
    f.assertMessage(filteredMessage);
    assert.equal(f.c.findingsData, f.rows);
    assert.equal(JSON.stringify(f.rows), original);
    assert.equal(f.els.findingsFilterSearch.value, query);
    assert.equal(f.c.findingsBadgeCount, 2);
    assert.equal(f.els.findingsBadge.textContent, "2");
    assert.equal(f.badgeClasses.has("hidden"), false);
    assert.equal(f.tablePaints(), 1, "empty filtered results do not render table rows");
  });
}

// HTTPS captured through CONNECT keeps the tunnel's "host:443" while Replay
// and scans store the bare host, so one origin showed both ways down the column.
test("the Host column leaves out the finding's default port as History does", () => {
  const at = (id, host, scheme) => ({ ...row(id, `${id} entry`), host, ...(scheme && { scheme }) });
  const f = fixture([at("proxy", "api.example.com:443", "https"), at("replay", "api.example.com", "https"),
    at("alt", "api.example.com:8443", "https"), at("plain", "api.example.com:80", "http"),
    at("tlsport", "api.example.com:443", "http"), at("old", "api.example.com:443"),
    at("v6", "[2001:db8::1]:443", "https")]);
  const hosts = Object.fromEntries(Array.from(f.body.innerHTML.matchAll(
    /data-finding-id="(\w+)"[\s\S]*?<td class="findings-col-host">([^<]*)<\/td>/g), (m) => [m[1], m[2]]));
  assert.deepEqual(hosts, {
    proxy: "api.example.com", replay: "api.example.com", alt: "api.example.com:8443",
    plain: "api.example.com", tlsport: "api.example.com:443", v6: "[2001:db8::1]",
    // Saved before findings kept a scheme: its :443 is taken as HTTPS's.
    old: "api.example.com",
  });
});

test("clearing an applied unmatched search restores the saved Findings rows", () => {
  const f = fixture();
  f.input("does-not-match"); f.flush();
  f.assertMessage(filteredMessage);
  f.input(""); f.flush();
  assert.deepEqual(f.ids(), ["alpha", "beta"]);
  assert.match(f.body.innerHTML, /data-finding-id="alpha"/);
  assert.match(f.body.innerHTML, /data-finding-id="beta"/);
  assert.doesNotMatch(f.body.innerHTML, /No findings/);
  assert.equal(f.tablePaints(), 2, "clearing the filter renders the saved table again");
  assert.equal(f.c.findingsBadgeCount, 2);
  assert.equal(f.els.findingsBadge.textContent, "2");
});

test("rapid search edits retain the existing debounce and use the latest field text", () => {
  const f = fixture();
  f.input("alpha"); f.input("  BETA  ");
  assert.equal(f.paints(), 1);
  assert.equal(f.timers.size, 1);
  f.flush();
  assert.equal(f.paints(), 2);
  assert.deepEqual(f.ids(), ["beta"]);
  assert.equal(f.els.findingsFilterSearch.value, "  BETA  ");
});

test("clearing a pending unmatched search cancels its debounce without hiding saved rows", () => {
  const f = fixture();
  f.input("does-not-match"); f.input("");
  assert.equal(f.timers.size, 1);
  f.flush();
  assert.deepEqual(f.ids(), ["alpha", "beta"]);
  assert.equal(f.paints(), 2);
  assert.equal(f.timers.size, 0);
  f.flush();
  assert.equal(f.paints(), 2);
});

test("a whitespace-only clear preserves existing local filter controls and saved metadata", () => {
  const f = fixture();
  const original = JSON.stringify(f.rows);
  f.els.findingsFilterCategory.value = "header";
  f.els.findingsFilterSeverity.value = "info";
  f.els.findingsInScopeOnly.checked = true;
  f.input("alpha"); f.flush();
  f.input(" \t "); f.flush();
  assert.deepEqual(f.ids(), ["alpha", "beta"]);
  assert.equal(f.els.findingsFilterCategory.value, "header");
  assert.equal(f.els.findingsFilterSeverity.value, "info");
  assert.equal(f.els.findingsInScopeOnly.checked, true);
  assert.equal(JSON.stringify(f.rows), original);
});

test("an empty list says when nothing is looked for, and offers to start", () => {
  const f = fixture([]);
  f.els.scannerQuickToggle = toggleButton(false);
  f.c.renderFindings();
  f.assertMessage('Passive scan is off <button class="secondary-action" type="button" data-scan-on>Turn on</button>');
  f.els.scannerQuickToggle.checked = true;
  f.c.renderFindings();
  f.assertMessage(emptyMessage);
});

test("a category has one name in the row and the filter, and the search takes the name and the id", () => {
  const named = (id, category) => ({ ...row(id, `${id} entry`), category });
  const f = fixture([named("a", "known_cve"), named("b", "agent"), named("c", "my rule"), named("d", "header")]);
  assert.deepEqual([...f.body.innerHTML.matchAll(/<td class="findings-col-category">([^<]*)</g)].map(match => match[1]),
    ["Known CVE", "Agent", "my rule", "Headers"]);
  f.input("known cve"); f.flush();
  assert.deepEqual(f.ids(), ["a"]);
  f.input("known_cve"); f.flush();
  assert.deepEqual(f.ids(), ["a"]);
});

for (const query of ["", "does-not-match"]) {
  test(`genuinely empty Findings retain the existing empty message with query ${JSON.stringify(query)}`, () => {
    const f = fixture([]);
    f.assertMessage(emptyMessage);
    f.input(query); f.flush();
    f.assertMessage(emptyMessage);
    assert.deepEqual(f.ids(), []);
  });
}

for (const pending of [false, true]) {
  test(`session reset says nothing of findings that are not read with ${pending ? "pending" : "applied"} unmatched search`, () => {
    const f = fixture();
    f.input("does-not-match");
    if (!pending) { f.flush(); f.assertMessage(filteredMessage); }
    f.state.activeSession = { id: "session-b" };
    f.c.resetFindingsUiState();
    f.assertMessage("");
    assert.deepEqual(f.ids(), []);
    assert.equal(f.c.findingsData.length, 0);
    assert.equal(f.els.findingsFilterSearch.value, "does-not-match");
    assert.equal(f.c.findingsBadgeCount, 0);
    assert.equal(f.els.findingsBadge.textContent, "");
    assert.equal(f.badgeClasses.has("hidden"), false, "it keeps its room until the count is read");
    f.flush();
    f.assertMessage("");
    assert.deepEqual(f.ids(), []);
  });
}
