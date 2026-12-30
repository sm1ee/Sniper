// "New from now" in HTTP history. Synthetic rows; no app startup or network.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");
const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");

const SINCE = "2026-12-23T12:40:00.500Z";
const row = (id, started_at) => ({ id, started_at, method: "GET", host: "example.com", path: "/", scheme: "https", status: 200, has_response: true });

function fixture() {
  let session = "session-a", hidden = true;
  const refreshes = [];
  const chip = { classList: { toggle: (_name, force) => { hidden = force; } } };
  const state = { sortKey: "index", sortDirection: "desc", items: [], historyColumnOrder: ["method"], historySince: new Map(), activeTool: "proxy", activeProxyTab: "http-history" };
  const els = { historyMeta: {}, historyTableBody: {}, historySince: chip, historySinceLabel: {}, historySinceClear: {} };
  const context = loadFunctions([
    "createDefaultFilterSettings", "createHistoryQueryState", "historyQuerySignature", "buildTransactionsPageUrl",
    "selectedStatusClasses", "selectedMimeTypes", "summaryMatchesActiveHistoryFilters", "summaryMatchesStatusFilter",
    "summaryMatchesMimeFilter", "summaryMatchesHiddenExtensions", "summaryMatchesPortFilter", "summaryMatchesColorTags",
    "summaryMatchesAdvancedSearch", "inferMimeType", "extractSummaryPathExtension", "renderHistory", "describeHttpFilters",
    "isKnownCount", "historyEmptyMessage", "isCurrentHistoryQuerySignature", "historySince", "historySinceTime", "setHistorySince",
    "serializeHttpFilterSettings", "sanitizeHttpFilterSettings", "sanitizeHttpBooleanMap", "sanitizeHttpColorTags", "truncateUiSettingsText",
  ], {
    state, els, URLSearchParams, document: { activeElement: null }, HTTP_HISTORY_PAGE_SIZE: 5000, HTTP_COLOR_TAG_OPTIONS: new Set(),
    SERVICE_MAP_FILTER_MIME_LABELS: {}, SERVICE_MAP_FILTER_STATUS_LABELS: {},
    currentSessionId: () => session, formatTimestamp: value => value, countHiddenConnectItems: () => 0,
    getVisibleEntries: () => state.items.map(item => ({ item })), renderSortHeaders() {}, renderHistoryVirtual() {}, isSessionEmpty: () => false,
    escapeHtml: String, mountBrowserLaunchers() {}, scheduleHistoryBackfill() {},
    clearHttpHistorySelectionPreview() {}, scheduleRefresh: options => refreshes.push(options),
  });
  state.filterSettings = context.createDefaultFilterSettings();
  state.historyPaging = { fullyLoaded: true, filteredTotal: 0, total: 3 };
  return {
    context, state, els, refreshes,
    show: id => { session = id; },
    get chip() { return hidden ? "" : els.historySinceLabel.textContent; },
    query: () => new URL(context.buildTransactionsPageUrl(), "http://127.0.0.1").searchParams,
  };
}

test("the server is asked for the rows since that moment, for the count and every page", () => {
  const f = fixture();
  assert.equal(f.query().get("since"), null);
  const before = f.context.historyQuerySignature();
  f.context.setHistorySince(SINCE);
  assert.equal(f.query().get("since"), SINCE);
  assert.notEqual(f.context.historyQuerySignature(), before, "a page of the list before is not added to this one");
  assert.deepEqual({ ...f.refreshes[0] }, { resetScroll: true });
});

test("a live row that started before it stays out, as the server would leave it out", () => {
  const f = fixture();
  f.context.setHistorySince(SINCE);
  assert.equal(f.context.summaryMatchesActiveHistoryFilters(row("old", "2026-12-23T12:40:00.499999Z")), false);
  assert.equal(f.context.summaryMatchesActiveHistoryFilters(row("same", "2026-12-23T12:40:00.500001Z")), true);
  assert.equal(f.context.summaryMatchesActiveHistoryFilters(row("new", "2026-12-23T12:40:09Z")), true);
});

test("a chip says since when, and the empty list says it too", () => {
  const f = fixture();
  f.context.renderHistory();
  assert.equal(f.chip, "");
  f.context.setHistorySince(SINCE);
  f.context.renderHistory();
  assert.match(f.chip, /^Since \d\d:\d\d$/);
  assert.match(f.els.historyTableBody.innerHTML, /No matching requests since \d\d:\d\d\./);
  // A text that is not found can still be in a body.
  f.context.state.query = "access_token";
  f.context.renderHistory();
  assert.match(f.els.historyTableBody.innerHTML, /Not found in hosts, paths and headers\.[^]*data-search-bodies/);
  f.context.state.query = "";
  f.context.setHistorySince("");
  f.context.renderHistory();
  assert.equal(f.chip, "");
  assert.match(f.els.historyTableBody.innerHTML, /No traffic matches the current filter settings/);
});

test("each session keeps its own moment, and none is saved", () => {
  const f = fixture();
  f.context.setHistorySince(SINCE);
  f.show("session-b");
  f.context.renderHistory();
  assert.deepEqual([f.query().get("since"), f.chip], [null, ""]);
  f.show("session-a");
  assert.equal(f.query().get("since"), SINCE);
  assert.doesNotMatch(JSON.stringify(f.context.serializeHttpFilterSettings()), /since|12:40/);
});

test("the key starts anew from now, in HTTP history alone", () => {
  const set = [], prevented = [];
  const state = { activeTool: "proxy", activeProxyTab: "http-history" };
  const context = vm.createContext({ state, IS_APPLE_PLATFORM: true, isEditableTarget: target => target.editable === true, setHistorySince: value => set.push(value) });
  const start = appSource.indexOf("    // Cmd+E: only what comes from now on");
  assert.ok(start > 0);
  vm.runInContext(`function press(event) {\n${appSource.slice(start, appSource.indexOf("\n    }\n", start) + 7)}}`, context);
  const press = (over = {}) => context.press({ key: "e", metaKey: true, target: { closest: () => null }, preventDefault: () => prevented.push(1), ...over });
  press();
  press();
  assert.equal(set.length, 2);
  assert.ok(Math.abs(Date.parse(set[1]) - Date.now()) < 5000);
  press({ repeat: true });
  press({ shiftKey: true });
  // Ctrl+E goes to the end of a line in a field on a Mac.
  press({ metaKey: false, ctrlKey: true, target: { editable: true, closest: () => null } });
  press({ target: { closest: () => ({}) } });
  state.activeProxyTab = "findings";
  press();
  assert.equal(set.length, 2);
  assert.equal(prevented.length, 2);
  assert.match(appSource, /\["mod\+e", "New from now"\]/);
});

test("Escape takes the chip away as its × does, also in the search field once that is empty", () => {
  const start = appSource.indexOf('els.searchInput.addEventListener("keydown"');
  let press; const set = [], els = { searchInput: { value: "abc", addEventListener: (_type, listener) => { press = listener; } } };
  vm.runInNewContext(appSource.slice(start, appSource.indexOf("\n  });\n", start) + 6), { els, setHistorySince: value => set.push(value) });
  press({ key: "Escape" });
  assert.deepEqual(set, [], "the field is cleared first");
  els.searchInput.value = "";
  press({ key: "Escape", isComposing: true });
  press({ key: "Escape" });
  assert.deepEqual(set, [""]);
  assert.match(html, /<button id="historySinceClear" type="button" data-detail-close /);
});
