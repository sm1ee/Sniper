// A live summary for a row that is already listed updates that row. A streamed
// response is listed when it starts and again when its body finishes; dropping
// the second left the row on "0 B" and the streaming note. Fixtures only: no app
// startup, API, or captured data.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const noop = () => {};
const STREAMING = "Streaming response capture is still in progress.";

const provisional = (overrides = {}) => ({
  id: "stream-1", sequence: 1, method: "GET", host: "example.com", path: "/page",
  status: 200, response_bytes: 0, note_count: 1, has_response: true,
  note_preview: STREAMING, ...overrides,
});
const completed = (overrides = {}) => ({
  id: "stream-1", sequence: 1, method: "GET", host: "example.com", path: "/page",
  status: 200, response_bytes: 1226, note_count: 0, has_response: true, ...overrides,
});

function fixture(items = []) {
  const state = {
    items: items.map((item) => ({ ...item })), selectedId: null, selectedRecord: null,
    _itemsVersion: 0, sortKey: "index", sortDirection: "desc",
    historyPaging: { trimmedHeadCount: 0, offset: items.length, total: items.length, filteredTotal: items.length },
  };
  const pending = [];
  const reloads = [];
  const refreshes = [];
  const c = loadFunctions([
    "flushTransactionDeltas", "applyLiveSummaryUpdate", "mergeHistoryItems",
    "rebuildHistoryItemIndex", "getHistoryItem", "canReuseSelectedHistoryRecord",
    "historyRecordSummarySignature", "applyPendingAnnotationsToItems",
  ], {
    state, _pendingTransactionSummaries: pending, _historyFullLoadInFlight: false, _searchActiveUntil: 0,
    console, Date, els: {},
    isHttpHistoryVisible: () => true, canMergeRecentTransactions: () => true,
    summaryMatchesActiveHistoryFilters: () => true, canUseSequenceCursorForHistoryPaging: () => true,
    isKnownCount: (value) => Number.isFinite(value),
    scheduleTransactionDeltaFlush: noop, scheduleIncrementalRefresh: () => refreshes.push(1),
    prepareHistoryItem: (item) => item, trimHistoryCache: noop,
    invalidateVisibleEntriesCache: noop, resortLoadedHistoryItemsForCurrentSort: noop, renderHistory: noop,
    async loadTransactionDetail(id) { reloads.push(id); return null; },
  });
  c.currentSessionId = () => "session-a";
  c.rebuildHistoryItemIndex();
  const deliver = (...summaries) => {
    for (const summary of summaries) pending.push({ sessionId: "session-a", summary });
    c.flushTransactionDeltas();
  };
  return { c, state, deliver, reloads, refreshes };
}

test("a streamed response that finishes updates its row", () => {
  const f = fixture([provisional()]);
  f.deliver(completed());
  const row = f.c.getHistoryItem("stream-1");
  assert.equal(f.state.items.length, 1, "updated in place, not listed twice");
  assert.equal(row.response_bytes, 1226);
  assert.equal(row.note_count, 0);
  assert.equal(row.note_preview, null, "the omitted preview clears the streaming note");
});

test("a row is no longer open once its answer has ended", () => {
  const f = fixture([provisional({ answer_open: true })]);
  // The summary leaves the field out then.
  f.deliver(completed());
  assert.equal(f.c.getHistoryItem("stream-1").answer_open, false);
});

test("an update leaves the operator's annotations to their own save path", () => {
  const f = fixture([provisional({
    color_tag: "red", has_user_note: true, note_preview: "check this", annotation_revision: 7,
  })]);
  // The server's summary carries no annotation fields here, as when it was built
  // before the note was saved.
  f.deliver(completed());
  const row = f.c.getHistoryItem("stream-1");
  assert.equal(row.response_bytes, 1226);
  assert.equal(row.color_tag, "red");
  assert.equal(row.has_user_note, true);
  assert.equal(row.note_preview, "check this");
  assert.equal(row.annotation_revision, 7);
});

test("a start and a finish in one flush list the finished record once", () => {
  const f = fixture();
  f.deliver(provisional(), completed());
  assert.equal(f.state.items.length, 1);
  assert.equal(f.state.items[0].response_bytes, 1226);
  assert.equal(f.state.items[0].note_preview ?? null, null);
});

test("the inspector reloads a selected record that changed underneath it", () => {
  const f = fixture([provisional()]);
  f.state.selectedId = "stream-1";
  f.state.selectedRecord = { id: "stream-1", sequence: 1, method: "GET", host: "example.com", path: "/page",
    status: 200, response: { body_size: 0 }, notes: [STREAMING] };
  f.deliver(completed());
  assert.deepEqual(f.reloads, ["stream-1"]);
});

test("a tag or a note set elsewhere shows on a listed row, unless an edit of it is under way", () => {
  const f = fixture([completed({ color_tag: "red", annotation_revision: 7 })]);
  const row = () => f.c.getHistoryItem("stream-1");
  f.deliver(completed({ color_tag: "blue", has_user_note: true, note_preview: "from the CLI", annotation_revision: 9 }));
  assert.deepEqual([row().color_tag, row().has_user_note, row().note_preview, row().annotation_revision], ["blue", true, "from the CLI", 9]);
  f.deliver(completed({ color_tag: "red", annotation_revision: 8 }));
  assert.equal(row().color_tag, "blue", "an older one does not undo it");
  f.state._annotationInFlight = new Set(["stream-1"]);
  f.deliver(completed({ color_tag: "green", annotation_revision: 10 }));
  assert.equal(row().color_tag, "blue");
  f.state._annotationInFlight.clear();
  f.deliver(completed({ annotation_revision: 11 }));
  assert.deepEqual([row().color_tag, row().has_user_note, row().note_preview], [null, false, null], "a cleared one is left out of a summary");
});

// The server tells of a change to any request as it tells of a new one.
const row = (sequence, more = {}) => ({ id: `r${sequence}`, sequence, method: "GET", host: "example.com", path: "/", status: 200, has_response: true, ...more });
const listed = (f) => Array.from(f.state.items, (item) => item.sequence);

test("a change to a request that is not read yet is not listed as a new one", () => {
  const f = fixture([row(20), row(19), row(18)]);
  Object.assign(f.state.historyPaging, { hasMore: true, total: 20, filteredTotal: 20 });
  f.deliver(row(5, { color_tag: "red" }));
  assert.deepEqual(listed(f), [20, 19, 18]);
  assert.deepEqual([f.state.historyPaging.total, f.state.historyPaging.filteredTotal], [20, 20]);
  f.deliver(row(21));
  assert.deepEqual([listed(f), f.state.historyPaging.total], [[21, 20, 19, 18], 21]);
});

test("a change that lets a request match the filter puts it in its place", () => {
  const f = fixture([row(20), row(15), row(10)]);
  Object.assign(f.state.historyPaging, { hasMore: false, total: 20, filteredTotal: 3 });
  f.deliver(row(12), row(3));
  assert.deepEqual(listed(f), [20, 15, 12, 10, 3]);
  assert.deepEqual([f.state.historyPaging.total, f.state.historyPaging.filteredTotal], [20, 5]);
  assert.equal(f.refreshes.length > 0, true, "the counts come with the next read");
});

test("with the newest rows let go, only a new request counts above", () => {
  const f = fixture([row(12), row(10)]);
  Object.assign(f.state.historyPaging, { hasMore: false, trimmedHeadCount: 8, total: 20, filteredTotal: 10 });
  f.state._historyNewestSequence = 20;
  f.deliver(row(18), row(11), row(21));
  assert.deepEqual(listed(f), [12, 11, 10]);
  assert.deepEqual([f.state.historyPaging.trimmedHeadCount, f.state.historyPaging.total], [9, 21]);
});
