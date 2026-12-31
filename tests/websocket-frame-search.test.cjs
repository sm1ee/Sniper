// Synthetic frames only: no app bootstrap, network or persistence.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
const SniperOtherSite = require("../web/other-site.js");

const base64 = (...parts) => Buffer.concat(parts.map((part) => Buffer.from(part))).toString("base64");
const FRAMES = [
  { index: 10, direction: "client_to_server", kind: "text", body_preview: '{"type":"Order","id":1}' },
  { index: 11, direction: "server_to_client", kind: "text", body_preview: '{"type":"price"}' },
  { index: 12, direction: "client_to_server", kind: "binary", body_encoding: "base64", body_preview: base64([0, 255], "order 토큰") },
  { index: 13, direction: "server_to_client", kind: "ping", body_preview: "" },
];

function fixture({ frames = FRAMES, connection = {}, fetch } = {}) {
  const said = [], copied = [], opened = [], jumped = [], tried = [];
  const shell = { clientHeight: 0, scrollTop: 90, getBoundingClientRect: () => ({ height: 0 }) };
  const body = {
    innerHTML: "", querySelector: () => null, querySelectorAll: () => [],
    closest: (selector) => (selector === "table" ? { tHead: null } : shell),
  };
  const state = {
    selectedFrameIdx: null, selectedWebsocketId: "ws-1", activeSession: { id: "session-a" }, wsKeyboardFocus: "sessions",
    selectedWebsocketRecord: { id: "ws-1", scheme: "https", host: "example.com", path: "/live", frame_count: frames.length, last_frame_index: 13,
      started_at: "2026-10-19T12:34:56.123456Z", status: 101, frames, ...connection },
  };
  const els = { websocketFramesBody: body, websocketFrameMeta: { textContent: "" }, websocketFrameSearch: { value: "" },
    websocketFramesColumn: { focus() { opened.push("column"); } }, wsFrameContextMenu: { classList: { add() {} } } };
  const context = loadFunctions(["searchWebsocketFrames", "onWebsocketFrameSearchKeydown", "renderWebsocketFrameTable", "moveFrameSelection", "getWebsocketFrames",
    "normalizeWebsocketFrames", "normalizeWebsocketFrame", "normalizeWebsocketFrameIndex", "websocketFirstRetainedFrameIndex", "websocketRetainedFrameCount", "normalizeWebsocketCount",
    "websocketRenderedFrameWindow", "websocketFramesShell", "resetWebsocketFrameScroll", "ensureWebsocketFramePositionInView",
    "renderFramePreview", "renderBinaryFrameDetailText", "toHexDumpFromBytes", "base64ToBytes", "escapeHtml", "formatSize", "clamp",
    "copyWebsocketFrame", "showWebsocketConnectionMenu", "websocketHandshakeRow", "copyMenuTargetUrl", "createRecordClipboardOwner",
    "transactionUrlFromSource", "buildUrlFromTarget", "normalizeRepeaterTargetInput", "authorityToTargetState", "defaultHttpPortForScheme", "isDefaultPortForScheme", "joinAuthority", "stripIpv6Brackets", "normalizePortValue", "sessionQueryPath"], {
    state, els, Uint8Array, TextDecoder, URL, URLSearchParams, fetch, atob: (value) => Buffer.from(value, "base64").toString("latin1"),
    WEBSOCKET_MAX_LOADED_FRAMES: 5000, WEBSOCKET_FRAME_ROW_HEIGHT: 25, WEBSOCKET_MAX_RENDERED_FRAME_ROWS: 20, WEBSOCKET_FRAME_BUFFER_ROWS: 5,
    WEBSOCKET_FRAME_ROW_PREVIEW_CHARS: 160, measuredWebsocketFrameRowHeight: 0, foundWebsocketFrames: {},
    currentSessionId: () => state.activeSession.id, hideFrameDetail() { state.selectedFrameIdx = null; opened.push("closed"); },
    showFrameDetail(frame) { opened.push(frame.index); }, showToast: (message) => said.push(message), console: { error() {} },
    copyTextToClipboard: async (text) => { copied.push(text); }, jumpToTransaction: (id) => jumped.push(id),
    selectWebsocketSession: async (id) => { opened.push(id); }, openTransactionRecordInReplay: (record) => opened.push(["replay", record.id]),
    SniperOtherSite: { fits: SniperOtherSite.fits, open: (_app, id) => tried.push(id) }, replayDialogHost: () => ({}), openFinding() {},
    openReplayStripMenu: (event, items) => { context.items = items; }, requireOkResponse: async (response) => response,
  });
  const listed = () => [...body.innerHTML.matchAll(/data-frame-index="(\d+)"/g)].map(([, index]) => Number(index));
  const search = (value) => { els.websocketFrameSearch.value = value; context.searchWebsocketFrames(); return listed(); };
  return { context, state, els, body, shell, listed, search, said, copied, opened, jumped, tried };
}

test("the search leaves the frames that have its text, a binary one by what it holds", () => {
  const f = fixture();
  assert.deepEqual(f.search(" order "), [10, 12]);
  assert.equal(f.els.websocketFrameMeta.textContent, "2 of 4");
  assert.equal(f.shell.scrollTop, 0);
  assert.match(f.body.innerHTML, /<td class="cell-narrow">13<\/td>/, "a frame keeps its number");
  assert.deepEqual(f.search("토큰"), [12]);
  // What its row shows is Base64.
  assert.deepEqual(f.search(FRAMES[2].body_preview.slice(0, 6)), [12]);
  assert.deepEqual(f.search("nothing"), []);
  assert.match(f.body.innerHTML, /No loaded frame has this text/);
  assert.deepEqual(f.search(""), [10, 11, 12, 13]);
  assert.equal(f.els.websocketFrameMeta.textContent, "");
});

test("a search says that older frames are not in it, and still offers them", () => {
  const f = fixture({ connection: { frame_count: 14, retained_frame_count: 14, frames_truncated: true } });
  for (const [text, found] of [["order", [10, 12]], ["nothing", []]]) {
    assert.deepEqual(f.search(text), found);
    assert.match(f.body.innerHTML, /Searching 4 loaded frames \(10 older not loaded\)/);
    assert.match(f.body.innerHTML, /data-ws-load-older-frames/);
  }
  f.search("");
  assert.match(f.body.innerHTML, /Showing 4 loaded frames/);
});

test("the arrows walk the frames that the search left, from its field too", () => {
  const f = fixture();
  f.search("order");
  const key = (name) => { let taken = false; f.context.onWebsocketFrameSearchKeydown({ key: name, preventDefault() { taken = true; } }); return taken; };
  assert.equal(key("a"), false);
  assert.equal(key("ArrowDown"), true);
  assert.deepEqual([f.state.selectedFrameIdx, f.state.wsKeyboardFocus, f.opened.at(-1)], [10, "frames", "column"]);
  f.context.moveFrameSelection(1);
  assert.equal(f.state.selectedFrameIdx, 12);
  // The chosen one is chosen still when the field has the focus again.
  key("Enter");
  assert.equal(f.state.selectedFrameIdx, 12);
  f.search("price");
  assert.equal(f.state.selectedFrameIdx, null, "a detail has its row in the list");
  f.search("nothing");
  key("ArrowDown");
  assert.equal(f.state.selectedFrameIdx, null);
});

test("Copy takes the text of a frame, and a binary one as its detail shows it", async () => {
  const cut = { index: 14, kind: "text", body_preview: "a long one", preview_truncated: true };
  const f = fixture({ frames: [...FRAMES, cut] });
  for (const index of [10, 12, 14, 13, 99]) await f.context.copyWebsocketFrame(index);
  assert.equal(f.copied[0], FRAMES[0].body_preview);
  assert.match(f.copied[1], /Hex \/ ASCII preview:\n[^]*Base64 preview:\n/);
  assert.equal(f.copied[2], "a long one\n\n[frame incomplete]");
  assert.equal(f.copied.length, 3);
  assert.deepEqual(f.said, ["Copied frame", "Copied frame", "Copied frame preview", "The frame is empty.", "That WebSocket frame is no longer loaded."]);
});

test("the row of a connection has a menu: Replay, its row in HTTP, the check of that row, its URL", async () => {
  const asked = [];
  const rows = [{ id: "other", started_at: "2026-10-19T12:34:56.123456Z", host: "example.com", path: "/other" },
    { id: "http-9", started_at: "2026-10-19T12:34:56.123456Z", host: "example.com", path: "/live" }];
  const f = fixture({ fetch: async (url) => { asked.push(url); return { ok: true, json: async () => rows }; } });
  f.state.websocketSessions = [f.state.selectedWebsocketRecord];
  let stopped = 0;
  f.context.showWebsocketConnectionMenu({ preventDefault() { stopped += 1; }, stopPropagation() { stopped += 1; } }, "ws-1");
  assert.equal(stopped, 2);
  assert.deepEqual([...f.context.items].map(([label]) => label), ["Send to Replay", "Show in HTTP", "Try as another site…", "Copy URL"]);
  const [replay, http, tryIt, url] = [...f.context.items].map(([, run]) => run);
  await replay();
  assert.deepEqual([...f.opened.at(-1)], ["replay", "ws-1"]);
  await http();
  assert.match(asked[0], /^\/api\/transactions\?.*session_id=session-a/);
  assert.match(asked[0], /status=101/);
  assert.match(asked[0], /since=2026-10-19T12%3A34%3A56.123456Z/);
  assert.deepEqual(f.jumped, ["http-9"]);
  await tryIt();
  assert.deepEqual(f.tried, ["http-9"], "the check is of a row of HTTP");
  url();
  assert.deepEqual(f.copied, ["wss://example.com/live"]);
  // One that is not encrypted has port 80, and got 443.
  Object.assign(f.state.websocketSessions[0], { scheme: "http", host: "example.com:80" });
  f.context.showWebsocketConnectionMenu({ preventDefault() {}, stopPropagation() {} }, "ws-1");
  f.context.items.at(-1)[1]();
  assert.equal(f.copied.at(-1), "ws://example.com/live");
  // HTTP was not recorded, or its row is gone.
  rows.length = 1;
  await http();
  assert.deepEqual(f.jumped, ["http-9"]);
  assert.equal(f.said.pop(), "HTTP has no row for this connection.");
  await tryIt();
  assert.equal(f.said.pop(), "HTTP has no row for this connection.");
  assert.equal(f.tried.length, 1);
  // Refused, or still opening: the row of HTTP does not have the check either.
  for (const status of [403, null]) {
    f.state.websocketSessions[0].status = status;
    f.context.showWebsocketConnectionMenu({ preventDefault() {}, stopPropagation() {} }, "ws-1");
    assert.deepEqual([...f.context.items].map(([label]) => label), ["Send to Replay", "Show in HTTP", "Copy URL"]);
  }
});
