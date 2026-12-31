const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

// The real list functions over a table that has a height and a scroll offset,
// and a server that has more requests than the list holds.
const PAGE = 500;
const CAP = 2 * PAGE;
const ROW = 27;
const HEAD = 30;
const VIEW = 600;
const noop = () => {};

function table() {
  let scrollTop = 0;
  let html = "";
  let height = 0;
  const max = () => Math.max(0, HEAD + height - VIEW);
  const clamp = (value) => Math.max(0, Math.min(value, max()));
  const shell = {
    clientHeight: VIEW,
    get scrollTop() { return scrollTop; },
    set scrollTop(value) { scrollTop = clamp(value); },
  };
  const element = { closest: () => shell, tHead: { getBoundingClientRect: () => ({ height: HEAD }) } };
  const body = {
    get innerHTML() { return html; },
    set innerHTML(value) {
      html = value;
      height = 0;
      for (const [, attributes, inner] of value.matchAll(/<tr\b([^>]*)>([\s\S]*?)<\/tr>/g)) {
        height += attributes.includes("virtual-spacer") ? Number(inner.match(/height:([\d.]+)px/)[1]) : ROW;
      }
      scrollTop = clamp(scrollTop);
    },
    querySelector: () => null,
    querySelectorAll: () => [],
  };
  return { shell, element, body, max };
}

function record(sequence) {
  return { id: `r${sequence}`, sequence, method: "GET", host: "example.com", path: "/", status: 200 };
}

function fixture({ total, sortKey = "index" }) {
  const sortDirection = sortKey === "index" ? "desc" : "asc";
  // The server lists them newest first; for the other sort all rows tie, and
  // the tie is broken by age.
  const server = { records: Array.from({ length: total }, (_, index) => record(total - index)), requests: [] };
  const dom = table();
  const timers = [], hidden = [];
  const state = {
    items: [], selectedId: null, selectedRecord: null, _itemsVersion: 0, sortKey, sortDirection, method: "", query: "",
    activeTool: "proxy", activeProxyTab: "http-history",
    historyColumnOrder: ["index"], filterSettings: {}, activeSession: { id: "session-a" },
  };
  const window = { setTimeout: (run) => timers.push(run) };
  const c = loadFunctions([
    "loadTransactions", "fetchTransactionPage", "createHistoryPagingState", "resetHistoryScrollPosition",
    "renderHistory", "renderHistoryVirtual", "scheduleHistoryBackfill", "clearHistoryBackfill",
    "loadMoreTransactions", "loadNewerTransactions", "mergeHistoryItems", "replaceHistoryItemsForGap",
    "trimHistoryCache", "adjustHistoryScrollAfterHeadTrim", "holdHistoryScroll", "heldHistoryRange", "keepPlace", "loadTransactionsWhereLeft", "keepEvictedSelection",
    "reconcileHistorySelectionAfterTrim", "moveHistorySelectionIfMissing", "rebuildHistoryItemIndex",
    "getHistoryItem", "jsonArray", "canUseSequenceCursorForHistoryPaging", "canMergeRecentTransactions",
    "updateHistoryPagingCursor", "refreshHistoryPagingCursorFromItems", "isKnownCount", "getVisibleEntries",
    "invalidateVisibleEntriesCache", "ensureHistoryWindowContainsRecord", "sequenceCursorAfter",
    "applyTransactionDeltaEvent", "scheduleTransactionDeltaFlush", "flushTransactionDeltas",
    "applyLiveSummaryUpdate", "scheduleIncrementalRefresh", "scheduleRefresh", "consumeHistoryLoadOptions",
    "isHttpHistoryVisible", "resortLoadedHistoryItemsForCurrentSort", "clearHttpHistoryLoadedRowsForPendingQuery",
  ], {
    state, window, clearTimeout: noop,
    els: { historyMeta: {}, historyTable: dom.element, historyTableBody: dom.body },
    HTTP_HISTORY_PAGE_SIZE: PAGE, HTTP_HISTORY_MAX_LOADED_ITEMS: CAP, HTTP_HISTORY_BACKFILL_DELAY_MS: 80,
    HTTP_HISTORY_SCROLL_PREFETCH_ROWS: 120, HISTORY_BUFFER_ROWS: 30,
    measuredHistoryRowHeight: ROW, HISTORY_ROW_HEIGHT: ROW,
    sessionPlaces: new Map(), selectedFindingId: null,
    _historyBackfillTimer: 0, _searchActiveUntil: 0, _historyFullLoadInFlight: 0, _historyPagingGeneration: 0,
    _incrementalTimer: 0, _transactionDeltaTimer: 0, _pendingTransactionSummaries: [], refreshTimer: null,
    buildTransactionsPageUrl: (query) => query,
    fetch: async (query) => {
      const { offset = 0, limit, beforeSequence = null, afterSequence = null } = query;
      server.requests.push({ offset, limit, beforeSequence, afterSequence });
      const all = server.records.filter((row) => row.sequence !== server.hidden);
      const inRange = all.filter((row) => (beforeSequence == null || row.sequence < beforeSequence)
        && (afterSequence == null || row.sequence > afterSequence));
      // Newer rows are the ones next to the cursor, not the newest of all.
      const items = afterSequence == null ? inRange.slice(offset, offset + limit) : inRange.slice(-limit);
      const reached = items.length + (afterSequence == null ? offset : 0);
      // What happens while the answer is on its way.
      const meanwhile = server.meanwhile;
      server.meanwhile = null;
      meanwhile?.();
      return { ok: true, json: async () => ({
        items: items.map((row) => ({ ...row })), total: all.length,
        filtered_total: beforeSequence == null && afterSequence == null && reached === all.length ? all.length : null,
        has_more: reached < inRange.length,
      }) };
    },
    countHiddenConnectItems: () => 0, describeHttpFilters: () => [], renderSortHeaders: noop,
    getHistoryRowHeight: () => ROW, renderHistoryCell: () => "", escapeHtml: String,
    clearHttpHistorySelectionPreview: () => { state.selectedId = null; }, isSessionEmpty: () => false, historyEmptyMessage: () => "",
    mountBrowserLaunchers: noop, prepareHistoryItem: noop, applyPendingAnnotationsToItems: noop, releaseDetachedHistoryNoteEdits: noop,
    precomputeItemIndexes: () => c.rebuildHistoryItemIndex(), renderEmptyDetail: noop, showToast: noop,
    summaryMatchesActiveHistoryFilters: () => true, canReuseSelectedHistoryRecord: () => true,
    selectHistoryTransaction: async (id) => { state.selectedId = id; }, loadTransactionDetail: async () => null,
    showHiddenByFilter: ({ id }) => hidden.push(id), scheduleUiSettingsSave: noop,
    currentSessionId: () => "session-a", createHistoryQueryState: () => ({ query: state.query, sortKey: state.sortKey, sortDirection: state.sortDirection }),
    historyQuerySignature: (query = c.createHistoryQueryState()) => JSON.stringify(query),
    isCurrentHistoryQuerySignature: (signature) => signature === c.historyQuerySignature(),
  });
  const settle = async () => {
    for (let round = 0; round < 40; round += 1) {
      await new Promise((resolve) => setImmediate(resolve));
      for (const run of timers.splice(0)) await run();
    }
  };
  const ids = () => Array.from(state.items, (item) => item.sequence);
  // The sequence of the row at the top of the view.
  const top = () => state.items[Math.floor(dom.shell.scrollTop / ROW)]?.sequence;
  const scrollTo = async (offset) => {
    dom.shell.scrollTop = offset;
    c.renderHistoryVirtual();
    await settle();
  };
  const scrollUntil = async (offset, reached) => {
    for (let step = 0; step < 12; step += 1) {
      if (reached()) return;
      await scrollTo(offset());
      assertNoGap();
    }
    assert.ok(reached(), `still at #${top()}`);
  };
  const scrollPastFirstPages = () => scrollUntil(dom.max, () => state.historyPaging.trimmedHeadCount > 0);
  const scrollToNewest = () => scrollUntil(() => 0, () => top() === server.records[0].sequence);
  const capture = async (count = 1) => {
    for (let index = 0; index < count; index += 1) {
      const row = record(server.records[0].sequence + 1);
      server.records.unshift(row);
      const event = { data: JSON.stringify(row), lastEventId: "" };
      if (!c.applyTransactionDeltaEvent(event, "session-a")) c.scheduleIncrementalRefresh();
    }
    await settle();
  };
  const captureMeanwhile = () => {
    server.meanwhile = () => {
      const row = record(server.records[0].sequence + 1);
      server.records.unshift(row);
      c.applyTransactionDeltaEvent({ data: JSON.stringify(row), lastEventId: "" }, "session-a");
      c.flushTransactionDeltas();
    };
  };
  const update = async (sequence, change) => {
    const row = server.records.find((item) => item.sequence === sequence);
    Object.assign(row, change);
    const event = { data: JSON.stringify(row), lastEventId: "" };
    if (!c.applyTransactionDeltaEvent(event, "session-a")) c.scheduleIncrementalRefresh();
  };
  function assertNoGap() {
    const shown = ids();
    const all = server.records.map((row) => row.sequence);
    const from = all.indexOf(shown[0]);
    const gap = shown.findIndex((sequence, index) => sequence !== all[from + index]);
    assert.equal(gap, -1, `#${shown[gap]} stands directly under #${shown[gap - 1]}`);
  }
  return { c, state, server, hidden, dom, settle, ids, top, scrollTo, scrollPastFirstPages, scrollToNewest, capture, captureMeanwhile, update, assertNoGap };
}

test("the list keeps two pages, and the server gives that many in one answer", () => {
  const constant = (file, name) => fs.readFileSync(path.join(__dirname, "..", file), "utf8")
    .match(new RegExp(`const ${name}[^=]*= ([^;]*);`))[1];
  assert.equal(constant("web/app.js", "HTTP_HISTORY_MAX_LOADED_ITEMS"), "2 * HTTP_HISTORY_PAGE_SIZE");
  assert.equal(2 * constant("web/app.js", "HTTP_HISTORY_PAGE_SIZE"), Number(constant("src/api.rs", "MAX_PAGE_LIMIT")));
});

for (const sortKey of ["index", "host"]) {
  test(`sort ${sortKey}: scrolling reaches the oldest request and comes back to the newest`, async () => {
    const f = fixture({ total: 2300, sortKey });
    await f.c.loadTransactions();
    await f.settle();
    let last = f.top();
    for (let step = 0; step < 12 && f.ids().at(-1) !== 1; step += 1) {
      await f.scrollTo(f.dom.max());
      assert.ok(f.top() < last, `step ${step} went from ${last} to ${f.top()}`);
      last = f.top();
      f.assertNoGap();
      assert.ok(f.state.items.length <= CAP);
    }
    await f.scrollTo(f.dom.max());
    assert.equal(f.ids().at(-1), 1);
    last = f.top();
    for (let step = 0; step < 12 && f.ids()[0] !== 2300; step += 1) {
      await f.scrollTo(0);
      assert.ok(f.top() > last, `step ${step} went from ${last} to ${f.top()}`);
      last = f.top();
      f.assertNoGap();
    }
    await f.scrollTo(0);
    assert.equal(f.top(), 2300);
  });

  test(`sort ${sortKey}: a new request leaves the older rows on screen alone`, async () => {
    const f = fixture({ total: 2300, sortKey });
    await f.c.loadTransactions();
    await f.scrollPastFirstPages();
    await f.scrollTo(Math.round(f.dom.max() / 2) + 5);
    const [top, offset] = [f.top(), f.dom.shell.scrollTop % ROW];
    f.state.selectedId = `r${top}`;
    await f.capture(3);
    assert.equal(f.top(), top);
    assert.equal(f.dom.shell.scrollTop % ROW, offset);
    assert.equal(f.state.selectedId, `r${top}`);
    f.assertNoGap();
    await f.scrollToNewest();
    assert.equal(f.top(), 2303);
  });
}

test("a new request does not move the rows somebody reads, and shows at the top", async () => {
  const f = fixture({ total: 300 });
  await f.c.loadTransactions();
  await f.capture();
  assert.equal(f.top(), 301);
  await f.scrollTo(50 * ROW + 4);
  assert.equal(f.top(), 251);
  await f.capture(4);
  assert.equal(f.top(), 251);
  assert.equal(f.dom.shell.scrollTop, 54 * ROW + 4);
  await f.scrollTo(0);
  assert.equal(f.top(), 305);
});

test("a jump out of another order goes back to that of #, but not for a request that a filter hides", async () => {
  const f = fixture({ total: 2300, sortKey: "host" });
  await f.c.loadTransactions();
  await f.settle();
  f.state.selectedId = "r40";
  assert.equal(f.ids().includes(40), false);
  f.server.hidden = 40;
  assert.equal(await f.c.ensureHistoryWindowContainsRecord(record(40)), false);
  assert.deepEqual(f.hidden, ["r40"]);
  assert.equal(f.state.sortKey, "host");
  f.server.hidden = null;
  f.state.selectedId = "r40";
  assert.equal(await f.c.ensureHistoryWindowContainsRecord(record(40)), true);
  await f.settle();
  assert.deepEqual([f.state.sortKey, f.state.sortDirection], ["index", "desc"]);
  assert.ok(f.ids().includes(40));
  assert.equal(f.state.selectedId, "r40");
  f.assertNoGap();
  await f.scrollToNewest();
  assert.equal(f.top(), 2300);
});

test("a jump to an old request leaves out nothing around it", async () => {
  const f = fixture({ total: 2300 });
  await f.c.loadTransactions();
  f.state.selectedId = "r1200";
  assert.equal(await f.c.ensureHistoryWindowContainsRecord(record(1200)), true);
  await f.settle();
  assert.ok(f.ids().includes(1200));
  f.assertNoGap();
  await f.capture(2);
  f.assertNoGap();
  // The poll of a quiet session keeps it too.
  f.c.scheduleIncrementalRefresh();
  await f.settle();
  assert.ok(f.ids().includes(1200));
  assert.equal(f.state.selectedId, "r1200");
  f.assertNoGap();
  await f.scrollToNewest();
  assert.equal(f.top(), 2302);
});

test("a reload keeps the place in the list", async () => {
  const f = fixture({ total: 2300 });
  await f.c.loadTransactions();
  await f.scrollPastFirstPages();
  await f.scrollTo(Math.round(f.dom.max() / 2));
  const top = f.top();
  f.state.selectedId = `r${top}`;
  // Another tab was open meanwhile.
  f.server.records.unshift(...[2303, 2302, 2301].map(record));
  await f.c.loadTransactions(true, { resetScroll: false });
  await f.settle();
  assert.equal(f.top(), top);
  assert.equal(f.state.selectedId, `r${top}`);
  f.assertNoGap();
  await f.c.loadTransactions(true, { resetScroll: true });
  await f.settle();
  assert.equal(f.top(), 2303);
});

for (const [name, total, deep] of [["", 300, false], [", far down a long list", 2300, true]]) {
  test(`a session that is back on screen shows the request that was read, where it stood${name}`, async () => {
    const f = fixture({ total });
    await f.c.loadTransactions();
    if (deep) await f.scrollPastFirstPages();
    await f.scrollTo(Math.round(f.dom.max() / 2) + 5);
    const [top, offset] = [f.top(), f.dom.shell.scrollTop % ROW];
    f.state.selectedId = `r${top - 3}`;
    // The window goes to another session, which empties the list.
    f.c.keepPlace();
    f.state.items = [];
    f.state.selectedId = null;
    f.state.historyPaging = { ...f.c.createHistoryPagingState(), querySignature: "the search of the other session" };
    f.state._itemsVersion += 1;
    f.c.invalidateVisibleEntriesCache();
    f.c.renderHistory();
    f.dom.shell.scrollTop = 0;
    f.server.records.unshift(...[3, 2, 1].map((more) => record(total + more)));
    await f.c.loadTransactionsWhereLeft();
    await f.settle();
    assert.equal(f.state.selectedId, `r${top - 3}`);
    assert.equal(f.top(), top);
    assert.equal(f.dom.shell.scrollTop % ROW, offset);
    f.assertNoGap();
  });
}

test("the marked connection is kept by session too", async () => {
  const f = fixture({ total: 3 });
  await f.c.loadTransactions();
  Object.assign(f.state, { selectedWebsocketId: "w2", websocketPaging: { limit: 1000 } });
  f.c.keepPlace();
  f.state.selectedWebsocketId = null;
  await f.c.loadTransactionsWhereLeft();
  assert.deepEqual({ ...f.state._websocketLeft }, { id: "w2", limit: 1000 });
});

test("a session that was left at the top of its list goes on with the newest", async () => {
  const f = fixture({ total: 300 });
  await f.c.loadTransactionsWhereLeft();
  assert.equal(f.state.selectedId, "r300", "one that was not on screen yet begins at the first row");
  f.c.keepPlace();
  f.server.records.unshift(record(301));
  await f.c.loadTransactionsWhereLeft();
  await f.settle();
  assert.equal(f.top(), 301);
  assert.equal(f.state.selectedId, "r300");
});

test("a reload at the top of a long list shows the new requests, and goes on following", async () => {
  const f = fixture({ total: 2300 });
  await f.c.loadTransactions();
  await f.scrollTo(f.dom.max());
  assert.equal(f.state.items.length, CAP);
  await f.scrollToNewest();
  f.server.records.unshift(...[2303, 2302, 2301].map(record));
  await f.c.loadTransactions(true, { resetScroll: false });
  await f.settle();
  assert.equal(f.top(), 2303);
  await f.capture();
  assert.equal(f.top(), 2304);
  f.assertNoGap();
});

test("a request captured while the newest rows are read back is in the list", async () => {
  const f = fixture({ total: 2300 });
  await f.c.loadTransactions();
  await f.scrollPastFirstPages();
  f.captureMeanwhile();
  await f.scrollToNewest();
  assert.equal(f.top(), 2301);
  f.assertNoGap();
});

test("a request captured while older rows are read leaves no gap", async () => {
  const f = fixture({ total: 2300 });
  await f.c.loadTransactions();
  await f.scrollTo(f.dom.max());
  assert.equal(f.state.items.length, CAP);
  f.captureMeanwhile();
  await f.scrollTo(f.dom.max());
  assert.equal(f.server.meanwhile, null, "older rows were read");
  f.assertNoGap();
});

test("a reload that finds none of the rows it held shows the newest ones", async () => {
  const f = fixture({ total: 2300 });
  await f.c.loadTransactions();
  await f.scrollPastFirstPages();
  // In scope is on, and Scope now holds a host whose requests are all newer.
  f.server.records = Array.from({ length: 10 }, (_, index) => record(2310 - index));
  await f.c.loadTransactions(true, { resetScroll: false });
  await f.settle();
  assert.equal(f.ids().length, 10);
  assert.equal(f.state.historyPaging.trimmedHeadCount, 0);
  await f.capture();
  assert.equal(f.ids()[0], 2311);
});

test("a response that ends while somebody types in the search still shows its size", async () => {
  const f = fixture({ total: 30 });
  await f.c.loadTransactions();
  f.c._searchActiveUntil = Date.now() + 60_000;
  await f.update(30, { response_bytes: 4096 });
  for (let round = 0; round < 3; round += 1) await new Promise((resolve) => setImmediate(resolve));
  f.c.flushTransactionDeltas();
  assert.equal(f.state.items[0].response_bytes, 4096);
});
