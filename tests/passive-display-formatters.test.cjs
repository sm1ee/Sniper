// Synthetic metadata only: no app bootstrap, network, persistence, or actions.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

function fixture(names = [], globals = {}) {
  const c = loadFunctions([
    "formatTimestamp", "formatSize", "formatWsFrameSize", "formatStatus", "statusTone", "escapeHtml", ...names,
  ], globals);
  const formatter = appSource.match(/^const HISTORY_TIME_FORMATTER = new Intl\.DateTimeFormat\([^]*?^\}\);/m);
  assert.ok(formatter, "use the app's actual timestamp locale and precision");
  vm.runInContext(formatter[0], c);
  return c;
}

const node = () => ({ textContent: "", innerHTML: "", value: "", querySelector: () => null });

// The API uses chrono DateTime<Utc>. AutoSi serializes fractions with 0, 3, 6,
// or 9 digits. Display intentionally stops at seconds; sorting is separate.
test("timestamp display accepts every server precision and equivalent UTC offsets", () => {
  const c = fixture();
  const expected = c.formatTimestamp("2026-10-19T12:34:56Z");
  assert.notEqual(expected, "-");
  for (const timestamp of [
    "2026-10-19T12:34:56.123Z", "2026-10-19T12:34:56.123456Z",
    "2026-10-19T12:34:56.123456789Z", "2026-10-19T14:34:56+02:00",
    "2026-10-19T07:34:56-05:00",
  ]) assert.equal(c.formatTimestamp(timestamp), expected);
});

class In2026 extends Date {
  constructor(...args) { super(...(args.length ? args : [2026, 11, 24])); }
}

test("the hour after midnight is 00, as the search reads it", () => {
  assert.equal(fixture([], { Date: In2026 }).formatTimestamp(new Date(2026, 11, 23, 0, 5, 10).toISOString()), "Dec 23 00:05:10");
});

// A saved run of a year ago read as one of last week.
test("a time of another year says which", () => {
  const c = fixture([], { Date: In2026 });
  assert.equal(c.formatTimestamp(new Date(2025, 11, 23, 0, 5, 10).toISOString()), "Dec 23, 2025 00:05:10");
  assert.equal(c.formatTimestamp(new Date(2027, 0, 1, 9, 5, 10).toISOString()), "Jan 01, 2027 09:05:10");
  // WebKit, which the app runs in, writes "at" between the day and the time.
  const parts = Object.entries({ month: "Dec", literal: " at ", day: "23", hour: "00", minute: "05", second: "10" }).map(([type, value]) => ({ type, value }));
  const webkit = loadFunctions(["formatTimestamp"], { Date: In2026, HISTORY_TIME_FORMATTER: { formatToParts: () => parts } });
  assert.equal(webkit.formatTimestamp("2025-06-23T00:05:10Z"), "Dec 23, 2025 00:05:10");
});

test("a row says the time alone for today and its day from midnight on", () => {
  let now = [2026, 11, 24, 23, 59, 0];
  class Clock extends Date {
    constructor(...args) { super(...(args.length ? args : now)); }
  }
  const c = fixture(["prepareHistoryItem", "getHistoryTimeLabel"], { Date: Clock, observeAnnotationRevision() {}, inferMimeType: () => "" });
  const today = { started_at: new Date(2026, 11, 24, 0, 5, 10).toISOString() };
  const before = { started_at: new Date(2026, 11, 23, 23, 5, 10).toISOString() };
  c.prepareHistoryItem(today);
  c.prepareHistoryItem(before);
  assert.deepEqual([c.getHistoryTimeLabel(today), c.getHistoryTimeLabel(before)], ["00:05:10", "Dec 23 23:05:10"]);
  now = [2026, 11, 25, 0, 0, 1];
  assert.equal(c.getHistoryTimeLabel(today), "Dec 24 00:05:10");
  assert.equal(c.formatRowTime(undefined), "-");
});

// "expires Dec 20" of a root that lasts ten years read as four days ago.
test("what says when the root certificate ends names the year", () => {
  assert.equal(fixture(["certificateDay"]).certificateDay("2036-12-20T12:00:00Z"), "Dec 20, 2036");
  assert.equal(fixture(["certificateDay"]).certificateDay(undefined), "-");
  assert.equal([...appSource.matchAll(/certificate\.expires_at/g)].length, 1);
  assert.equal([...appSource.matchAll(/certificateDay\([\w.]*certificate\.expires_at\)/g)].length, 1);
});

test("missing or unparseable timestamp metadata has a neutral fallback", () => {
  const c = fixture();
  for (const value of [undefined, null, "", "invalid timestamp", "2026-99-99T00:00:00Z"])
    assert.equal(c.formatTimestamp(value), "-");
});

test("byte formatters retain their established 1024-based units and rounding", () => {
  const c = fixture();
  for (const [bytes, expected] of [
    [0, "0 B"], [1, "1 B"], [1023, "1023 B"], [1024, "1.0 KB"], [1536, "1.5 KB"],
    [10 * 1024, "10 KB"], [1024 ** 2, "1.0 MB"], [16 * 1024 ** 2, "16 MB"], [1024 ** 3, "1.0 GB"],
  ]) assert.equal(c.formatSize(bytes), expected);
  for (const [bytes, expected] of [[0, "0 B"], [1023, "1023 B"], [1024, "1.0 KB"], [1536, "1.5 KB"], [1024 ** 2, "1024.0 KB"]])
    assert.equal(c.formatWsFrameSize(bytes), expected);
});

test("defensive byte guards do not emit nonfinite labels", () => {
  // NaN/Infinity cannot arrive in valid JSON or the unsigned API fields. These
  // assertions protect existing helper defenses, not a claimed server defect.
  const c = fixture();
  for (const value of [undefined, "unknown", -1, NaN, Infinity, -Infinity]) {
    assert.equal(c.formatSize(value), "0 B");
    assert.equal(c.formatWsFrameSize(value), "");
  }
});

test("history cells use the shared labels and refresh their derived time and size", () => {
  const c = fixture(["prepareHistoryItem", "getHistoryTimeLabel", "renderHistoryCell"], {
    observeAnnotationRevision() {}, inferMimeType: () => "text",
  });
  const item = { started_at: "2026-10-19T12:34:56.123456789Z", request_bytes: 1024, response_bytes: 512, status: null };
  c.prepareHistoryItem(item);
  assert.equal(c.renderHistoryCell("length", item, {}), '<td class="col-center">512 B</td>');
  assert.equal(c.renderHistoryCell("status", item, {}), '<td><span class="status-pill-row none">n/a</span></td>');
  const time = () => `<td title="${c.escapeHtml(c.formatTimestamp(item.started_at))}">${c.escapeHtml(c.formatRowTime(item.started_at))}</td>`;
  assert.equal(c.renderHistoryCell("started_at", item, {}), time());
  item.started_at = "2026-10-19T13:34:56Z";
  item.response_bytes = 1024;
  item.status = 204;
  c.prepareHistoryItem(item);
  assert.equal(c.renderHistoryCell("length", item, {}), '<td class="col-center">1.0 KB</td>');
  // Its size is not known before its end, and "0 B" said that nothing came.
  assert.equal(c.renderHistoryCell("length", { ...item, answer_open: true }, {}),
    '<td class="col-center" title="The answer has not ended yet"><span class="note-preview is-own">Open</span></td>');
  assert.equal(c.renderHistoryCell("status", item, {}), '<td><span class="status-pill-row ok">204</span></td>');
  assert.equal(c.renderHistoryCell("started_at", item, {}), time());
});

test("Notes says in a word what Sniper noted, and the person's own note as it is", () => {
  const c = fixture(["renderHistoryCell"], { state: {} });
  const cell = (note_preview, has_user_note = false) => c.renderHistoryCell("notes", { note_preview, has_user_note, note_count: 1 }, {});
  for (const [note, word] of [["Sent from Replay.", "Replay"], ["Sent from Fuzzer.", "Fuzzer"], ["Sent from Sequence.", "Sequence"], ["Sent by Check access.", "Access"], ["Sent by Check inputs.", "Check inputs"], ["Sent by Try ways around.", "Ways around"], ["Sent by Try as another site.", "Another site"], ["Sent by Check token.", "Check token"], ["Sent by Check change.", "Check change"], ["Sent by Send at once, to look.", "Send at once"], ["Sent at the same moment as others.", "At once"],
    ["WebSocket upgrade proxied and mirrored into WebSockets history.", "WebSocket"]]) {
    assert.match(cell(note), new RegExp(`<span class="note-preview is-own">${word}</span>`));
    assert.ok(cell(note).includes(`title="${note}"`), "the sentence is in the tooltip");
  }
  const mine = cell("Sent from Replay. Try again as admin", true);
  assert.match(mine, /<span class="note-icon" role="img" aria-label="Note"><\/span><span class="note-preview">Sent from Replay\. Try again as admin</);
});

test("the TLS column names only what went out in clear", () => {
  const c = fixture(["renderHistoryCell", "isTlsRecord"]);
  assert.equal(c.renderHistoryCell("tls", { scheme: "https" }, {}), '<td title="Sent over TLS"></td>');
  assert.match(c.renderHistoryCell("tls", { scheme: "http" }, {}), />http</);
});

test("optional decoded body size falls back to wire size while an explicit zero stays zero", () => {
  const c = fixture(["binaryBodyPlaceholder"]);
  for (const decoded_body_size of [undefined, null, 0, 2048]) {
    const msg = Object.freeze({ body_size: 1024, content_type: "application/octet-stream",
      ...(decoded_body_size === undefined ? {} : { decoded_body_size }) });
    const expected = decoded_body_size == null ? "1.0 KB" : decoded_body_size === 0 ? "0 B" : "2.0 KB";
    assert.equal(c.binaryBodyPlaceholder(msg), `[application/octet-stream, ${expected}, base64 preview omitted]`);
  }
});

test("HTTP inspector renders zero duration and a missing response without invalid metadata", () => {
  const els = Object.fromEntries([
    "summaryList", "requestHeaderCount",
    "responseHeaderCount", "requestHeadersBody", "responseHeadersBody", "notesCard",
  ].map(key => [key, node()]));
  let notesHidden = null;
  els.notesPanel = { classList: { toggle(name, on) { assert.equal(name, "hidden"); notesHidden = on; } } };
  const c = fixture(["renderDetail", "renderSummaryRows", "normalizedHeaders", "renderHeaderList", "renderInspectorValues", "nameValuePairs", "headerSaid", "startOfValue", "readableBase64", "recordProtocol"], {
    els, state: { showOriginal: {} }, cancelHistoryDetailLoading() {}, renderViewTabs() {}, renderMessagePanes() {},
  });
  const record = Object.freeze({
    kind: "http", method: "GET", scheme: "https", host: "example.com:443", path: "/", http_version: "HTTP/1.1",
    started_at: "2026-10-19T12:34:56Z", status: null, duration_ms: 0, notes: [],
    request: { headers: [], body_size: 0, content_type: null }, response: null,
  });
  c.renderDetail(record);
  assert.match(els.summaryList.innerHTML, />Duration<[^]*?>0 ms</);
  assert.match(els.summaryList.innerHTML, />Request size<[^]*?>0 B</);
  assert.match(els.summaryList.innerHTML, />Response size<[^]*?>0 B</);
  assert.match(els.summaryList.innerHTML, />MIME type<[^]*?>n\/<wbr>a</);
  assert.match(els.summaryList.innerHTML, />Protocol<[^]*?>HTTP\/<wbr>1\.1 over TLS</);
  assert.doesNotMatch(els.summaryList.innerHTML, />(Method|Path|Host)</, "the Request pane beside it begins with them");
  assert.doesNotMatch(els.summaryList.innerHTML, />(Notes|User note)</);
  assert.equal(notesHidden, true, "a request without a note has no Notes section");
  c.renderDetail({ ...record, scheme: "http", user_note: "retry <as admin>", notes: ["Sent from Replay."] });
  assert.match(els.summaryList.innerHTML, />HTTP\/<wbr>1\.1<\/dd>/);
  assert.equal(notesHidden, false);
  assert.equal(els.notesCard.innerHTML, "<p>retry &lt;as admin&gt;</p><p>Sent from Replay.</p>");
  assert.doesNotMatch(els.summaryList.innerHTML, /undefined|NaN|Infinity|Invalid Date/);
});

for (const [closed_at, duration_ms, expected] of [
  [null, null, "Open"], ["2026-10-19T12:34:56Z", null, "Closed"],
  ["2026-10-19T12:34:56Z", 0, "0.0 s"], ["2026-10-19T12:34:56Z", 1250, "1.3 s"],
]) {
  test(`WebSocket history presents optional duration as ${expected}`, () => {
    const session = Object.freeze({ id: "synthetic-session", host: "example.com", path: "/",
      status: null, frame_count: 0, started_at: "2026-10-19T12:34:56Z", closed_at, duration_ms });
    const els = { websocketSearchInput: node(), websocketMeta: node(), wsHideClosed: node(), websocketTableBody: node() };
    const c = fixture(["renderWebsocketSessionTable"], {
      els, state: { websocketQuery: "", websocketSessions: [session] },
      websocketRenderedSessionWindow: entries => ({ renderedEntries: entries, topPadding: 0, bottomPadding: 0 }),
      scheduleWebsocketQueryBackfill() {}, buildWebsocketFilterSummary: () => "", updateWebsocketSortIndicators() {},
      websocketSessionDisplayNumber: () => 1,
    });
    c.renderWebsocketSessionTable([{ session, index: 0 }]);
    assert.match(els.websocketTableBody.innerHTML, new RegExp(`<td${expected === "Open" ? ' class="tcp-status tcp-status-open"' : ""}>${expected}</td>`));
    assert.match(els.websocketTableBody.innerHTML, /<td>n\/a<\/td>/);
    assert.doesNotMatch(els.websocketTableBody.innerHTML, /undefined|NaN|Infinity|Invalid Date/);
  });
}

test("drawing the WebSocket list again leaves the space just typed in its search", () => {
  const els = { websocketSearchInput: node(), websocketMeta: node(), wsHideClosed: node(), websocketTableBody: node() };
  els.websocketSearchInput.value = "chat ";
  const state = { websocketQuery: "chat", websocketSessions: [] };
  const c = fixture(["renderWebsocketSessionTable"], {
    els, state, websocketFilterIsActive: () => true,
    websocketRenderedSessionWindow: entries => ({ renderedEntries: entries, topPadding: 0, bottomPadding: 0 }),
    scheduleWebsocketQueryBackfill() {}, buildWebsocketFilterSummary: () => "", updateWebsocketSortIndicators() {},
  });
  c.renderWebsocketSessionTable([]);
  assert.equal(els.websocketSearchInput.value, "chat ");
  assert.equal(els.wsHideClosed.hidden, false, "a filter may be why there is none");
  state.websocketQuery = "other";
  c.renderWebsocketSessionTable([]);
  assert.equal(els.websocketSearchInput.value, "other");
  c.websocketFilterIsActive = () => false;
  c.renderWebsocketSessionTable([]);
  assert.equal(els.wsHideClosed.hidden, true);
  // A session that was just opened has not read its list.
  assert.match(els.websocketTableBody.innerHTML, /Loading WebSocket connections…/);
  state.websocketPaging = { loading: false, querySignature: "read" };
  c.renderWebsocketSessionTable([]);
  assert.match(els.websocketTableBody.innerHTML, /No WebSocket connections yet/);
});

for (const duration_ms of [null, 0, 1250]) {
  test(`saved result table renders nullable duration ${duration_ms} and status without starting work`, () => {
    const result = Object.freeze({ index: 0, payload: "synthetic", transaction_id: null,
      status: null, duration_ms, response_bytes: 0, note: null });
    const body = node();
    const c = fixture(["renderFuzzerResultsVirtual", "jsonArray", "fuzzerSelectionKeyForResult"], {
      visibleFuzzerResults: () => [{ result, sourceIndex: 0 }], renderFuzzerResultsWorkflow() {},
      els: { fuzzerResultsBody: body }, state: { fuzzerAttackRecord: { results: [result] } },
      fuzzerResultsShell: () => ({ clientHeight: 100, scrollTop: 0 }),
      measuredFuzzerResultRowHeight: 27, FUZZER_RESULT_ROW_HEIGHT: 27, FUZZER_RESULT_BUFFER_ROWS: 0,
    });
    c.renderFuzzerResultsVirtual();
    assert.match(body.innerHTML, new RegExp(`<td>${duration_ms == null ? "-" : `${duration_ms} ms`}</td>`));
    assert.match(body.innerHTML, /<td>n\/a<\/td>/);
    assert.match(body.innerHTML, /<td>0 B<\/td>/);
    assert.doesNotMatch(body.innerHTML, /undefined|NaN|Infinity|Invalid Date/);
  });
}

test("an editor's status line counts lines, and highlights only once there are some", () => {
  const c = loadFunctions(["buildSearchMeta"]);
  assert.equal(c.buildSearchMeta(1, 0), "1 line");
  assert.equal(c.buildSearchMeta(7, 0), "7 lines");
  assert.equal(c.buildSearchMeta(7, 1), '<span class="search-hit-count">1 highlight</span> · 7 lines');
  assert.equal(c.buildSearchMeta(7, 3), '<span class="search-hit-count">3 highlights</span> · 7 lines');
});

// Sort arrows show only on a sorted header, which the WebSocket table must mark
// as the history's does.
test("the WebSocket table marks its sorted header active", () => {
  const button = (key) => {
    const classes = new Set();
    const indicator = { textContent: "↕" };
    return {
      dataset: { wsSortKey: key }, indicator,
      classList: { toggle(name, on) { if (on) classes.add(name); else classes.delete(name); }, contains: (name) => classes.has(name) },
      querySelector: () => indicator, closest: () => ({ setAttribute() {} }),
    };
  };
  const buttons = [button("index"), button("host")];
  const c = loadFunctions(["updateWebsocketSortIndicators"], {
    document: { querySelectorAll: () => buttons },
    state: { websocketSortKey: "host", websocketSortDirection: "asc" },
  });
  c.updateWebsocketSortIndicators();
  assert.deepEqual(buttons.map((b) => b.classList.contains("active")), [false, true]);
  assert.deepEqual(buttons.map((b) => b.indicator.textContent), ["↕", "↑"]);
});

// HTTPS captured through CONNECT keeps the tunnel's "host:443"; the column
// showed that port on every row, beside a TLS column that already says it.
test("the Host column leaves out the scheme's default port and keeps any other", () => {
  const c = fixture(["renderHistoryCell", "displayHost", "extractHostPort", "defaultSummaryPortForScheme"]);
  const cell = (host, scheme) => c.renderHistoryCell("host", { host, scheme }, {});
  assert.equal(cell("www.example.com:443", "https"), '<td class="cell-host">www.example.com</td>');
  assert.equal(cell("www.example.com:80", "http"), '<td class="cell-host">www.example.com</td>');
  assert.equal(cell("[2001:db8::1]:443", "https"), '<td class="cell-host">[2001:db8::1]</td>');
  for (const [host, scheme] of [["www.example.com:8443", "https"], ["www.example.com:443", "http"],
    ["www.example.com:80", "https"], ["www.example.com", "https"], ["[2001:db8::1]", "https"]]) {
    assert.equal(cell(host, scheme), `<td class="cell-host">${host}</td>`, `${scheme} ${host}`);
  }
});
