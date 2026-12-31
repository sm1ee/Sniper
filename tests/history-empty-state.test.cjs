// Synthetic paging and filter fixtures only: no app startup, capture, or network.
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const test = require("node:test");
const { loadFunctions, toggleButton } = require("./frontend-test-helpers.cjs");

const http = { id: "http", method: "GET", host: "http.example.com", path: "/", scheme: "https", status: 200, has_response: true };
const tunnel = { id: "tunnel", method: "CONNECT", host: "tunnel.example.com:443", path: "tunnel.example.com:443", scheme: "https", status: 200, has_response: true };

function fixture(rows = [http, tunnel], query = "") {
  const state = { query, method: "", items: [], historyListError: "", historyColumnOrder: ["method"], sortKey: "index", sortDirection: "desc" };
  const els = { historyMeta: {}, historyFirst: toggleButton(), historyTableBody: {}, lowerWorkbench: toggleButton() };
  let visibleRows = [], browserLaunchers = 0;
  const c = loadFunctions([
    "createDefaultFilterSettings", "summaryMatchesActiveHistoryFilters", "summaryMatchesStatusFilter",
    "summaryMatchesMimeFilter", "summaryMatchesHiddenExtensions", "summaryMatchesPortFilter",
    "summaryMatchesColorTags", "summaryMatchesAdvancedSearch", "summaryQuickSearchHaystack",
    "selectedStatusClasses", "selectedMimeTypes", "inferMimeType", "extractSummaryPathExtension",
    "formatSize", "effectiveSummaryPort", "defaultSummaryPortForScheme", "extractHostPort",
    "foldHeaderSearchText", "isKnownCount", "countHiddenConnectItems", "renderHistory",
    "describeHttpFilters", "isSessionEmpty", "emptySessionMessage", "historyEmptyMessage", "escapeHtml",
    "createHistoryQueryState", "historyQuerySignature", "isCurrentHistoryQuerySignature",
    "buildTransactionsPageUrl", "searchHistoryBodies", "renderHistoryFirst", "hiddenExtensionOfSearch", "showHiddenExtension",
    "countHiddenByFilter", "hiddenByFilterMessage", "clearHistoryFilters", "clearedHistoryFilters",
  ], {
    state, els, URLSearchParams, fetch: async () => ({ ok: false }), formatTimestamp: () => "", isInScopeHost: () => true,
    SERVICE_MAP_FILTER_MIME_LABELS: { html: "HTML", script: "script", json: "JSON", css: "CSS", image: "images", websocket: "WebSocket", other: "other types" },
    SERVICE_MAP_FILTER_STATUS_LABELS: { success: "2xx", redirect: "3xx", clientError: "4xx", serverError: "5xx", other: "other status" },
    currentSessionId: () => "fixture-session",
    // The proxy listener records into the session these tests show.
    sessionFeed: () => ({ kind: "main", port: "8080" }),
    sessionProxyAddress: () => "127.0.0.1:8080",
    getVisibleEntries: () => state.items.filter(row => c.summaryMatchesActiveHistoryFilters(row)).map(item => ({ item })),
    renderSortHeaders() {},
    renderHistoryVirtual() { visibleRows = state._historyEntries.map(entry => entry.item.id); },
    mountBrowserLaunchers() { browserLaunchers++; },
    scheduleHistoryBackfill() {},
  });
  state.filterSettings = c.createDefaultFilterSettings();
  // The API's total covers the session; hidden CONNECT counts apply all filters
  // except hide_connect (store.rs list_page), not every tunnel in the session.
  state.items = rows.filter(row => c.summaryMatchesActiveHistoryFilters(row));
  state.historyPaging = {
    querySignature: c.historyQuerySignature(),
    total: rows.length, filteredTotal: state.items.length,
    hiddenConnectTotal: rows.filter(row => row.method === "CONNECT" && c.summaryMatchesActiveHistoryFilters(row, { includeConnect: true })).length,
    fullyLoaded: true, loading: false, hasMore: false,
  };
  return {
    c, state, els,
    render() { c.renderHistory(); return els.historyTableBody.innerHTML || ""; },
    message(hidden = c.countHiddenConnectItems()) { return c.historyEmptyMessage(hidden, state.historyPaging); },
    get visibleRows() { return visibleRows; },
    get browserLaunchers() { return browserLaunchers; },
  };
}

test("a tunnel-only search in a mixed session explains the filter, not CA trust", () => {
  const f = fixture([http, tunnel], "tunnel.example.com");
  assert.deepEqual(f.state.historyPaging, { querySignature: f.c.historyQuerySignature(), total: 2, filteredTotal: 0, hiddenConnectTotal: 1, fullyLoaded: true, loading: false, hasMore: false });
  const html = f.render();
  assert.match(html, /No HTTP traffic matches the current filter settings/);
  assert.match(html, /CONNECT tunnels are hidden/);
  assert.doesNotMatch(html, /Only CONNECT|Root CA|data-browser-launcher/);
});

test("the same mixed session without a filter still displays its captured HTTP row", () => {
  const f = fixture();
  assert.equal(f.state.historyPaging.total, 2);
  assert.equal(f.state.historyPaging.filteredTotal, 1);
  assert.equal(f.state.historyPaging.hiddenConnectTotal, 1);
  assert.equal(f.render(), "");
  assert.deepEqual(Array.from(f.visibleRows), ["http"]);
  assert.equal(f.browserLaunchers, 0);
});

// Two sentences about older history stood there for a tenth of a second at each
// change of the session, and then the rows.
test("the list says nothing until its first page is here", () => {
  const f = fixture();
  f.state.items = [];
  f.state.historyPaging = { querySignature: "", total: 0, filteredTotal: null, hiddenConnectTotal: null, fullyLoaded: false, loading: true, hasMore: true };
  assert.equal(f.render(), "");
  assert.equal(f.els.historyMeta.title, "Loading requests… · hiding browser requests, png, ico +8");
});

// It used to read "Filter settings: 1 loaded item visible | 1 CONNECT tunnel
// hidden | 1/1 server-matched summaries loaded | 2 retained | sort: # desc".
test("the filter summary is the match count and what the filter dialog hides", () => {
  const f = fixture();
  f.render();
  assert.equal(f.els.historyMeta.title, "1 request · hiding browser requests, png, ico +8");
  // One of the two is in sight, by the width of the centre.
  assert.equal(f.els.historyMeta.innerHTML, '1 request · <span class="filter-names">hiding browser requests, png, ico +8</span><span class="filter-short">filtered</span>');
  f.state.filterSettings.hideBrowserRequests = false;
  f.render();
  assert.equal(f.els.historyMeta.title, "1 request · hiding png, ico, css +7");
  f.state.filterSettings.hideWithoutResponses = true;
  f.state.filterSettings.hiddenExtensions = "";
  f.state.method = "GET";
  f.state.historyPaging = { ...f.state.historyPaging, filteredTotal: null, fullyLoaded: false, hasMore: true };
  f.render();
  // The method has its own control beside the summary; more rows load on scroll.
  assert.equal(f.els.historyMeta.title, "1+ requests · responses only");
  f.state.filterSettings = { ...f.state.filterSettings, hideWithoutResponses: false, searchTerm: "<img>" };
  f.render();
  assert.match(f.els.historyMeta.innerHTML, /with "&lt;img&gt;"|with &quot;&lt;img&gt;&quot;/, "what is searched for is no markup");
  f.state.filterSettings = { ...f.state.filterSettings, searchTerm: "" };
  f.render();
  assert.equal(f.els.historyMeta.innerHTML, "1+ requests");
  f.state.filterSettings.hideWithoutResponses = true;
  f.state.items = [];
  f.render();
  assert.equal(f.els.historyMeta.title, "Loading requests… · responses only");
});

test("what the browser sent by itself is listed only when the filter shows it", () => {
  const own = { ...http, id: "own", browser_request: true };
  const f = fixture([http, own]);
  const shown = () => { f.render(); return Array.from(f.visibleRows); };
  const asked = () => new URLSearchParams(f.c.buildTransactionsPageUrl({ limit: 100 }).split("?")[1]).get("hide_browser_requests");
  Object.assign(f.c, { URLSearchParams });
  // Its rows come from the server and, live, from the feed: both go by the filter.
  f.state.items = [http, own];
  assert.deepEqual(shown(), ["http"]);
  assert.equal(asked(), "true");
  const signature = f.c.historyQuerySignature();
  f.state.filterSettings.hideBrowserRequests = false;
  assert.notEqual(f.c.historyQuerySignature(), signature);
  assert.deepEqual(shown(), ["http", "own"]);
  assert.equal(asked(), null);
});

test("what checks sent leaves the list only by the filter's switch, and Clear filters brings it back", () => {
  const checked = { ...http, id: "checked", sent_by_check: true };
  const f = fixture([http, checked]);
  const shown = () => { f.render(); return Array.from(f.visibleRows); };
  const asked = () => new URLSearchParams(f.c.buildTransactionsPageUrl({ limit: 100 }).split("?")[1]).get("hide_sent_by_checks");
  Object.assign(f.c, { URLSearchParams });
  f.state.items = [http, checked];
  assert.deepEqual(shown(), ["http", "checked"]);
  assert.equal(asked(), null);
  const signature = f.c.historyQuerySignature();
  f.state.filterSettings.hideSentByChecks = true;
  assert.notEqual(f.c.historyQuerySignature(), signature);
  assert.deepEqual(shown(), ["http"]);
  assert.equal(asked(), "true");
  assert.equal(f.c.clearedHistoryFilters().hideSentByChecks, false);
});

test("exact complete counts allow a conditional CA hint for an entirely tunnel-only session", () => {
  const f = fixture([tunnel]);
  const html = f.render();
  assert.match(html, /This session has only CONNECT tunnels, which the list hides\./);
  assert.match(html, /Sniper Root CA/);
  // The certificate is in Settings, which nothing here said.
  assert.match(html, /<button[^>]*data-show-certificate>Certificate…</);
  assert.doesNotMatch(html, /data-browser-launcher/);
});

test("the pane below asks to select a request only where the list has one", () => {
  const f = fixture(), asks = () => !f.els.lowerWorkbench.classList.contains("nothing-listed");
  f.render();
  assert.equal(asks(), true);
  f.state.items = [];
  f.render();
  assert.equal(asks(), false);
  assert.doesNotMatch(f.els.historyTableBody.innerHTML, /data-show-certificate/);
});

for (const [name, overrides, loading] of [
  ["partial", { fullyLoaded: false }, false],
  ["loading", { fullyLoaded: false, loading: true }, true],
  ["loading with previously complete counts", { loading: true }, true],
  ["inconsistent has-more flag", { hasMore: true }, false],
]) {
  test(`${name} paging keeps progress ahead of tunnel-only advice`, () => {
    const f = fixture([tunnel]);
    Object.assign(f.state.historyPaging, overrides);
    assert.equal(f.message(), loading
      ? "No loaded traffic matches yet. Older history is still loading."
      : "No loaded traffic matches yet. Older history will load as needed.");
  });
}

for (const [name, overrides, hidden] of [
  ["unknown exact tunnel count", { hiddenConnectTotal: null }, 1],
  ["unknown filtered count", { filteredTotal: null }, 1],
  ["unknown retained count", { total: null }, 1],
  ["negative retained count", { total: -1 }, 1],
  ["missing query ownership", { querySignature: "" }, 1],
  ["more tunnels than retained rows", { total: 1, hiddenConnectTotal: 2 }, 2],
  ["nonempty filtered HTTP count", { filteredTotal: 1 }, 1],
  ["count argument inconsistent with exact count", {}, 2],
  ["fractional counts", { total: 1.5, hiddenConnectTotal: 1.5 }, 1.5],
  ["unsafe integer counts", { total: Number.MAX_SAFE_INTEGER + 1, hiddenConnectTotal: Number.MAX_SAFE_INTEGER + 1 }, Number.MAX_SAFE_INTEGER + 1],
  ["nonfinite counts", { total: Infinity, hiddenConnectTotal: Infinity }, Infinity],
  ["zero retained but positive hidden count", { total: 0 }, 1],
]) {
  test(`${name} never diagnoses the whole session or calls a fallback count matching`, () => {
    const f = fixture([tunnel]);
    Object.assign(f.state.historyPaging, overrides);
    const message = f.message(hidden);
    assert.match(message, /No HTTP traffic matches the current filter settings/);
    assert.match(message, /CONNECT tunnels are hidden/);
    assert.doesNotMatch(message, /Only CONNECT|Root CA|[Mm]atching CONNECT/);
  });
}

test("counts from a previous query cannot justify a current tunnel-only diagnosis", () => {
  const f = fixture([tunnel]);
  f.state.query = "different-filter";
  assert.doesNotMatch(f.render(), /Only CONNECT|Root CA/);
});

test("a loaded CONNECT fallback is not exact evidence about the whole session", () => {
  const f = fixture([tunnel]);
  f.state.historyPaging.hiddenConnectTotal = null;
  f.state._connectCount = 1;
  assert.equal(f.c.countHiddenConnectItems(), 1);
  assert.doesNotMatch(f.render(), /Only CONNECT|Root CA|[Mm]atching CONNECT/);
});

test("zero retained traffic keeps the capture onboarding message", () => {
  const f = fixture([]);
  const html = f.render();
  assert.match(html, /No traffic yet/);
  assert.match(html, /data-browser-launcher/);
  assert.doesNotMatch(html, /Only CONNECT|Root CA/);
});

test("filter errors take precedence over complete and loading tunnel-only states", () => {
  for (const loading of [false, true]) {
    const f = fixture([tunnel]);
    f.state.historyListError = "Synthetic filter error";
    f.state.historyPaging.loading = loading;
    f.state.historyPaging.fullyLoaded = !loading;
    assert.equal(f.message(), "HTTP filter error: Synthetic filter error");
  }
});

test("an ordinary no-match without hidden tunnels retains its filter explanation", () => {
  const f = fixture([http]);
  f.state.filterSettings.hideWithoutResponses = true;
  f.state.items = [];
  assert.equal(f.message(), "No traffic matches the current filter settings.");
  assert.doesNotMatch(f.render(), /Root CA|data-browser-launcher|data-search-bodies/);
});

test("a text that is not found says where it was looked for and offers the bodies", () => {
  const f = fixture([http], "access_token");
  assert.match(f.render(), /Not found in hosts, paths and headers\.[^]*<button[^>]*data-search-bodies[^>]*>Search bodies<\/button>/);
  // The filter dialog's text is looked for in the same places.
  const filter = fixture([http]);
  filter.state.filterSettings.searchTerm = "access_token";
  filter.state.items = [];
  assert.equal(filter.message(), "Not found in hosts, paths and headers.");
  assert.doesNotMatch(filter.render(), /data-search-bodies/);
});

test("a path whose extension the filter hides says so, and one press shows it", () => {
  // As a press on it in the Site map searches for it.
  const picture = { ...http, id: "picture", path: "/logo.PNG" };
  const f = fixture([http, picture], "http.example.com /logo.PNG");
  let saves = 0;
  const refreshes = [];
  Object.assign(f.c, { scheduleUiSettingsSave() { saves++; }, scheduleRefresh: options => refreshes.push(options) });
  assert.match(f.render(), /The filter hides png\.[^]*<button[^>]*data-show-extension[^>]*>Show png<\/button>/);
  assert.doesNotMatch(f.render(), /data-search-bodies/);

  f.c.showHiddenExtension();
  assert.equal(f.state.filterSettings.hiddenExtensions, "ico,css,woff,woff2,ttf,svg,jpg,jpeg,gif");
  assert.deepEqual([saves, refreshes.length], [1, 1]);
  assert.ok(f.c.summaryMatchesActiveHistoryFilters(picture));

  // It is not there once the filter shows it: then the text was not found.
  f.state.items = [];
  assert.match(f.render(), /Not found in hosts, paths and headers\./);
});

// The session hides .css from the start, and its rows were said to be nowhere.
test("a text that only hidden rows have says how many, and one press shows them", async () => {
  const style = { ...http, id: "style", path: "/account/profile.css" };
  const f = fixture([http, style, tunnel], "http.example.com/account");
  const asked = [], refreshes = [];
  let count = 2;
  Object.assign(f.c, {
    URLSearchParams, HTTP_HISTORY_PAGE_SIZE: 100, syncColorTagFilterUI() {}, syncHttpInScopePill() {}, scheduleUiSettingsSave() {},
    fetch: async (url) => { asked.push(new URL(url, "http://127.0.0.1").searchParams); return { ok: true, json: async () => ({ filtered_total: count }) }; },
    scheduleRefresh: (options) => refreshes.push(options),
  });
  Object.assign(f.els, { searchInput: { value: f.state.query }, historySinceLabel: {} });
  f.els.methodFilter = { value: "POST" };
  Object.assign(f.state, { method: "POST", historySince: new Map([["fixture-session", "2026-12-31T00:00:00Z"]]) });
  f.state.items = [];
  const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
  f.state.historyPaging.querySignature = "of another text";
  f.render();
  assert.equal(asked.length, 0, "the list is not that of this text yet");
  f.state.historyPaging.querySignature = f.c.historyQuerySignature();
  f.render();
  await settle();
  assert.match(f.render(), /The filter hides 2 requests\.[^]*<button[^>]*data-clear-filters[^>]*>Clear filters<\/button>/);
  assert.equal(asked.length, 1);
  const [query] = asked;
  assert.deepEqual(["q", "session_id", "method", "since", "hidden_extensions", "hide_browser_requests", "hide_connect"].map((name) => query.get(name)),
    ["http.example.com/account", "fixture-session", null, null, null, null, "true"]);
  // The server stops counting where it can go by the number of a row.
  assert.notEqual(query.get("sort_key"), "index");

  // A row that came since can be hidden too.
  count = 3;
  f.state.historyPaging.total += 1;
  f.render();
  await settle();
  assert.match(f.render(), /The filter hides 3 requests\./);

  f.c.clearHistoryFilters(f.state.query);
  assert.deepEqual([f.state.query, f.els.searchInput.value], ["http.example.com/account", "http.example.com/account"], "it is what the rows are looked for by");
  assert.deepEqual([f.state.method, f.state.filterSettings.hiddenExtensions, f.state.historySince.size], ["", "", 0]);
  assert.ok(f.c.summaryMatchesActiveHistoryFilters(style));
  f.c.clearHistoryFilters();
  assert.equal(f.state.query, "");

  // None is hidden: then it is said where the text was looked for.
  const none = fixture([http], "access_token");
  Object.assign(none.c, { URLSearchParams, HTTP_HISTORY_PAGE_SIZE: 100, fetch: async () => ({ ok: true, json: async () => ({ filtered_total: 0 }) }) });
  none.render();
  await settle();
  assert.match(none.render(), /Not found in hosts, paths and headers\./);
});

function bodySearchFixture(outcome) {
  const f = fixture([{ ...http, sequence: 7 }], "access_token");
  const calls = [], refreshes = [], toasts = [];
  Object.assign(f.c, {
    URLSearchParams, HTTP_HISTORY_PAGE_SIZE: 100,
    fetch: async url => { calls.push(new URL(url, "http://127.0.0.1")); return { ok: true, json: async () => outcome }; },
    requireOkResponse: async () => {}, scheduleRefresh: options => refreshes.push(options),
    showToast: (...args) => toasts.push(args),
  });
  return Object.assign(f, { calls, refreshes, toasts });
}

test("a search of the bodies asks with the list's filters and lists what it found", async () => {
  const f = bodySearchFixture({ transactions: [{ sequence: 7 }, { sequence: 3 }], complete: true });
  f.state.method = "POST";
  f.state.filterSettings.port = "443";
  await f.c.searchHistoryBodies();
  const asked = Object.fromEntries(f.calls[0].searchParams);
  assert.equal(f.calls[0].pathname, "/api/transactions-search");
  assert.deepEqual([asked.value, asked.sides, asked.method, asked.port, asked.hide_connect, asked.session_id, asked.q],
    ["access_token", "request-body,response-body", "POST", "443", "true", "fixture-session", undefined]);
  assert.equal(f.refreshes.length, 1, "the list is read again with the hits");
  const page = () => new URL(f.c.buildTransactionsPageUrl(), "http://127.0.0.1").searchParams;
  assert.deepEqual([page().get("q"), page().get("body_hits")], ["access_token", "7,3"]);
  f.state.method = "";
  assert.equal(page().get("body_hits"), null, "other filters were not searched with");
  f.state.method = "POST";
  f.state.sortKey = "length";
  assert.equal(page().get("body_hits"), "7,3", "the order of the list changes nothing");
  assert.equal(f.c.summaryMatchesActiveHistoryFilters({ ...http, method: "POST", sequence: 7 }), true);
  assert.equal(f.c.summaryMatchesActiveHistoryFilters({ ...http, method: "POST", sequence: 8 }), false);
  f.state.query = "access_tokens";
  assert.equal(page().get("body_hits"), null, "another text was not searched for");
});

// The button goes when the rows come, and the focus went with it: the next Tab
// began at the top of the page.
test("the list has the focus after a button of the empty list was pressed", () => {
  const source = readFileSync(join(__dirname, "../web/app.js"), "utf8").replaceAll("\r\n", "\n");
  const start = source.lastIndexOf('  els.historyTableBody.addEventListener("click"', source.indexOf("const bodies = event.target"));
  const handler = source.slice(start, source.indexOf("\n  });\n", start) + 7);
  for (const [button, runs] of [["search-bodies", "search"], ["show-extension", "extension"], ["clear-filters", "list"]]) {
    const did = [];
    let press;
    new Function("state", "clearHistoryFilters", "scheduleRefresh", "els", "withButtonProgress", "searchHistoryBodies", "showHiddenExtension", "handleWorkspaceActionError", handler)(
      { query: "kettle" }, (text) => assert.equal(text, "kettle"), () => did.push("list"),
      { historyTableBody: { addEventListener: (_, listener) => { press = listener; } }, trafficRegion: { focus() { did.push("focus"); } } },
      (_, work) => Promise.resolve(work()), () => did.push("search"), () => did.push("extension"), assert.fail,
    );
    press({ target: { closest: (selector) => (selector.includes(`[data-${button}]`) ? {} : null) } });
    assert.deepEqual(did, ["focus", runs]);
    press({ target: { closest: () => null } });
    assert.equal(did.length, 2);
  }
});

// By keys the button was 36 presses of Tab from the search.
test("Enter in the search looks in the bodies once hosts, paths and headers have nothing", () => {
  const source = readFileSync(join(__dirname, "../web/app.js"), "utf8").replaceAll("\r\n", "\n");
  const start = source.indexOf('  els.searchInput.addEventListener("keydown"');
  const handler = source.slice(start, source.indexOf("\n  });\n", start) + 7);
  const press = ({ typed = "kettle", offered = true, loading = false, drawnFor = "kettle", key = {} } = {}) => {
    const did = [];
    let listener;
    const state = { query: "kettle", historyPaging: { loading, querySignature: drawnFor } };
    new Function("openTypedRequest", "typedHistoryQuery", "els", "state", "withButtonProgress", "searchHistoryBodies", "isCurrentHistoryQuerySignature", "scheduleRefresh", "handleWorkspaceActionError",
      "clearTimeout", "scheduleUiSettingsSave", "clearHttpHistorySelectionPreview", `let _searchDebounce;${handler}`)(
      () => typed.startsWith("#") && did.push("row"), () => typed,
      { searchInput: { value: typed, addEventListener: (_, added) => { listener = added; } }, historyTableBody: { querySelector: () => (offered ? {} : null) } },
      state, (_, work) => Promise.resolve(work()), () => did.push("bodies"), (signature) => signature === state.query, () => did.push("list"), assert.fail,
      () => {}, () => {}, () => {},
    );
    listener({ key: "Enter", preventDefault() {}, ...key });
    return did;
  };
  assert.deepEqual(press(), ["bodies"]);
  assert.deepEqual(press({ offered: false }), ["list"]);
  // What stands there is of the text before.
  assert.deepEqual(press({ typed: "kettles" }), ["list"]);
  assert.deepEqual(press({ drawnFor: "kettl" }), ["list"]);
  assert.deepEqual(press({ loading: true }), ["list"]);
  assert.deepEqual(press({ key: { keyCode: 229 } }), ["list"], "it ends a composition");
  assert.deepEqual(press({ key: { key: "a" } }), []);
  assert.deepEqual(press({ typed: "#1891" }), ["row"]);
  assert.deepEqual(press({ typed: "#1891", key: { isComposing: true } }), ["list"]);
});

// As the list and the answers of the checks write it.
test("#1891 in the search goes to that request, and hides no row while it is typed", async () => {
  const went = [], toasts = [], els = { searchInput: { value: "" } };
  const c = loadFunctions(["typedHistoryQuery", "openTypedRequest"], {
    els, openRequestNumber: async (number) => { if (number > 1891) throw new Error(`HTTP has no request #${number}.`); went.push(number); },
    showToast: (...args) => toasts.push(args),
  });
  for (const [typed, query] of [["#", ""], [" #18 ", ""], ["#1891", ""], ["1891", "1891"], ["#top", "#top"], [" kettle", "kettle"]]) {
    els.searchInput.value = typed;
    assert.equal(c.typedHistoryQuery(), query, typed);
  }
  els.searchInput.value = "kettle";
  assert.equal(c.openTypedRequest(), false);
  els.searchInput.value = "#";
  assert.equal(c.openTypedRequest(), false);
  els.searchInput.value = " #1891 ";
  assert.equal(c.openTypedRequest(), true);
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual([went, els.searchInput.value], [[1891], ""], "the list has every row again");
  els.searchInput.value = "#1892";
  c.openTypedRequest();
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual([toasts[0][0], els.searchInput.value], ["HTTP has no request #1892.", "#1892"]);
});

test("a search of the bodies that finds nothing says what it looked at", async () => {
  for (const [complete, message] of [
    [true, "Not found in hosts, paths, headers and bodies."],
    [false, "Not found in hosts, paths and headers, nor in the bodies that could be read."],
  ]) {
    const f = bodySearchFixture({ transactions: [], complete });
    await f.c.searchHistoryBodies();
    assert.match(f.els.historyTableBody.innerHTML, new RegExp(message));
    assert.doesNotMatch(f.els.historyTableBody.innerHTML, /data-search-bodies/);
    assert.equal(f.refreshes.length, 0);
  }
});

test("a search of the bodies that stops early says so", async () => {
  const f = bodySearchFixture({ transactions: [{ sequence: 7 }], complete: false, stopped_by: "max_matches" });
  await f.c.searchHistoryBodies();
  assert.match(f.toasts[0][0], /older requests/i);
  assert.equal(f.calls.length, 1, "what was left out can be the first");
});

test("the line above the list says that the bodies are searched, then where the text was first", async () => {
  const items = [{ id: "four", sequence: 4, method: "POST", host: "example.com", path: "/login" }];
  for (const [outcome, line] of [
    [{ transactions: [{ sequence: 7 }], complete: true, items }, "First in #4"],
    [{ transactions: [], complete: true, items }, "First in #4"],
    [{ transactions: [], complete: true, items: [] }, ""],
    // A cut body somewhere is in every real session; a search that stopped never came to the oldest.
    [{ transactions: [{ sequence: 7 }], complete: false, items }, "First in #4"],
    [{ transactions: [{ sequence: 7 }], complete: false, stopped_by: "byte_budget", items }, ""],
  ]) {
    const f = bodySearchFixture(outcome), first = f.els.historyFirst;
    f.c.getVisibleEntries = () => [{ item: http }];
    f.render();
    const done = f.c.searchHistoryBodies();
    assert.deepEqual([first.textContent, first.disabled], ["Searching bodies…", true]);
    assert.equal(f.message(), "Searching bodies…");
    await done;
    assert.deepEqual([first.textContent, first.disabled, first.classList.contains("hidden")], [line, false, !line]);
    assert.equal(/could not be searched/.test(first.title), !!line && !outcome.complete);
    if (!outcome.stopped_by) {
      const asked = Object.fromEntries(f.calls.at(-1).searchParams);
      assert.deepEqual([asked.q, asked.sort_key, asked.sort_direction, asked.limit], ["access_token", "index", "asc", "1"]);
      assert.equal(asked.body_hits, outcome.transactions.length ? "7" : undefined, "the rows of the list, and no others");
    }
    f.state.query = "";
    f.c.renderHistoryFirst();
    assert.equal(first.textContent, "");
  }
});

// A list with some rows was taken for all of them.
test("rows that were found offer a search of the bodies beside the count", () => {
  const f = bodySearchFixture({ transactions: [], complete: true }), first = f.els.historyFirst;
  f.c.getVisibleEntries = () => [{ item: http }];
  f.render();
  assert.deepEqual([first.textContent, first.disabled, first.classList.contains("hidden")], ["Search bodies", false, false]);
  assert.equal(first.title, "Searched: hosts, paths and headers");
  f.state.query = "";
  f.render();
  assert.equal(first.classList.contains("hidden"), true, "nothing is searched for");
  f.state.query = "access_token";
  f.c.getVisibleEntries = () => [];
  f.render();
  assert.equal(first.classList.contains("hidden"), true, "an empty list offers it in its middle");
});

test("a search of the bodies that fails leaves the list as it was", async () => {
  const f = bodySearchFixture({});
  f.c.requireOkResponse = async () => { throw new Error("no"); };
  await assert.rejects(f.c.searchHistoryBodies());
  assert.equal(f.state.historyBodySearch, null);
  assert.match(f.els.historyTableBody.innerHTML, /data-search-bodies/);
});
