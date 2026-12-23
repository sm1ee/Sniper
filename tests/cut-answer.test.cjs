// Synthetic records only: no sends, traffic, or persisted state.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const CUT = "Failed to read upstream response body: error decoding response body: end of file before message length reached";

// The pane showed a 200 and nine bytes as if that were the whole answer.
test("the foot of a Replay response says that the site did not send all of it", () => {
  const record = { status: 200, duration_ms: 3, notes: ["Sent from Replay.", `${CUT} <b>`] };
  const meta = {};
  const c = loadFunctions(["updateReplaySearchPane", "buildSearchMeta", "escapeHtml", "countLines"], {
    state: { replayMessageSearch: { response: "" }, replayMessageViews: { response: "raw" } },
    els: { replayResponseSearchMeta: meta, replayResponseView: {} }, _replayResponseCMView: null,
    getActiveReplayTab: () => ({ responseRecord: record }), applyCodeSearch: () => ({ count: 0 }),
  });
  c.updateReplaySearchPane("response", "HTTP/1.1 200 OK");
  assert.equal(meta.innerHTML, `1 line · 3 ms · <span title="${CUT} &lt;b&gt;">cut off</span>`);
  record.notes.pop();
  c.updateReplaySearchPane("response", "HTTP/1.1 200 OK");
  assert.equal(meta.innerHTML, "1 line · 3 ms");
});

test("a Fuzzer result that was cut off keeps its status and says so", () => {
  const result = { index: 0, payload: "a", transaction_id: "0123456789", status: 200, duration_ms: 1, response_bytes: 9, note: null, cut_off: CUT };
  const body = { innerHTML: "", querySelector: () => null };
  const c = loadFunctions(["renderFuzzerResultsVirtual", "jsonArray", "fuzzerSelectionKeyForResult", "formatStatus", "formatSize", "escapeHtml"], {
    visibleFuzzerResults: () => [{ result, sourceIndex: 0 }], renderFuzzerResultsWorkflow() {},
    els: { fuzzerResultsBody: body }, state: { fuzzerAttackRecord: { results: [result] } },
    fuzzerResultsShell: () => ({ clientHeight: 100, scrollTop: 0 }),
    measuredFuzzerResultRowHeight: 27, FUZZER_RESULT_ROW_HEIGHT: 27, FUZZER_RESULT_BUFFER_ROWS: 0,
  });
  c.renderFuzzerResultsVirtual();
  assert.match(body.innerHTML, /<td>200[^<]*<\/td>/);
  assert.match(body.innerHTML, /title="Failed to read upstream response body: [^"]*">Connection closed</);
});
