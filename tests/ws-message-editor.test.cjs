// The message of a WebSocket tab in Replay, in the editor of the other requests:
// what goes out is what was captured, but for what somebody typed. The editor's
// state and history are CodeMirror's own; nothing is connected.
const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { editorFixture, source, CM } = require("./replay-editor-fixture.cjs");
const { openEditor } = require("./editor-view-fixture.cjs");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");
const { plain } = require("./replay-workspace-fixture.cjs");

const base64 = (bytes) => Buffer.from(bytes, "latin1").toString("base64");
const utf8 = (text) => Buffer.from(text, "utf8").toString("base64");
const BYTES = "\x00\xff\xfe\x10abc", SIP = "REGISTER sip:example.com SIP/2.0\r\nContent-Length: 0\r\n\r\n";

class Element {
  constructor() { this.on = {}; this.value = ""; this.dataset = {}; this.classList = { add() {}, remove() {}, toggle() {} }; }
  addEventListener(type, run) { this.on[type] = run; }
  querySelectorAll() { return []; }
  setAttribute() {}
  toggleAttribute() {}
  closest() { return this; }
  contains() { return true; }
}

/** Replay with one tab for each of `messages`, as the server has them saved. */
function open(...messages) {
  const f = editorFixture(), sent = [], queue = new Element(), rows = [];
  queue.querySelectorAll = (what) => (what === ".ws-setup-row" ? rows : []);
  const plainEls = f.els;
  f.els = f.context.els = new Proxy(plainEls, { get: (els, name) => (name in els || typeof name !== "string" ? els[name] : els[name] = new Element()) });
  Object.assign(f.els, { wsReplayPaneResizer: null, wsReplayFrameResizer: null });
  f.document.getElementById = (id) => (id === "wsSetupQueue" ? { classList: { add() {}, remove() {} } } : id === "wsSetupQueueList" ? queue : null);
  Object.assign(f.context, {
    TextEncoder, Element, btoa, bareMessageDecoPlugin: [], renderedWsReplayTab: null, flushWorkspaceStateForReplayAction: async () => 10,
    onClickWithProgress: (button, run) => button.addEventListener("click", run), refreshWsReplayFramesOnce: async () => {},
    WS_REPLAY_MAX_SETUP_QUEUE_ITEMS: 100, WS_REPLAY_MAX_RENDERED_FRAMES: 1000, WEBSOCKET_FRAME_ROW_PREVIEW_CHARS: 160,
    renderWsFrameDetail() {}, clearWsFrameListRender() {}, handleWsReplayActionError(error) { throw error; },
    snapshotWsReplayFrames: () => ({ frames: [], truncated: false }), closeReplayContextMenu() {}, wsConnectClicked() {},
    fetch: async (url, options) => { const { body, kind } = JSON.parse(options.body); sent.push([kind, body]); return { ok: true }; },
  });
  for (const name of ["UUID_PATTERN"]) f.context[name] = vm.runInContext(new RegExp(`^const ${name} = (.*);$`, "m").exec(appSource)[1], f.context);
  for (const name of ["renderReplay", "duplicateActiveReplayTab", "hydrateReplayTab", "snapshotWorkspaceState", "syncActiveWsReplayDraftFromDom",
    "createWsReplayTab", "renderWsReplay", "renderWsSetupQueue", "renderWsFrameList", "renderWsStatus", "wsReplayRenderedFrameWindow", "renderFramePreview", "formatWsFrameSize",
    "wsReplayDisplayHandshakeText", "wsReplayDisplayHandshakeHeaders", "wsReplayHostHeaderValue", "defaultWsPortForScheme", "joinAuthority", "isDefaultPortForScheme",
    "normalizeWsSetupItem", "limitWsSetupQueueItems", "appendWsSetupNotice", "truncateSetupLabel", "wsSetupItemFromCapturedFrame", "normalizeWsFrameKind",
    "normalizeWebsocketFrame", "normalizeWebsocketFrames", "getWsReplayFrames", "websocketFramesAreTruncated", "websocketFirstRetainedFrameIndex", "websocketRetainedFrameCount", "normalizeWebsocketCount", "normalizeWebsocketFrameIndex", "normalizeWsReplaySavedFrameIndex",
    "normalizeWsReplaySavedFrameWindowStart", "wsReplayFrameWindowMaxStart", "snapshotWsReplaySelectedFrameIndex", "snapshotWsReplayFrameWindowStart",
    "rebuildWsReplayFrameTracking", "getRawWsReplayFrames", "wsFrameIndexValue", "isUuidString", "isWsReplayTabAlive", "normalizeWsMessageType", "isWsFrameReplayable",
    "wsReplayMessageTypeForFrame", "wsReplayEditorTextForFrame", "wsReplayBodyForSend", "wsSend", "sendWsMessage", "bindWsReplayEvents",
    "safeEncodeBase64", "safeDecodeBase64", "base64ToBytes", "binaryBodyText", "binaryBodyBase64", "escapeHtml",
    "wsMessageShown", "renderWsMessage", "keepWsMessage", "openWsMessage", "setWsMessageType"]) vm.runInContext(source(name), f.context);
  f.state.replayTabs = messages.map((message, index) => {
    const tab = f.context.hydrateReplayTab({ type: "websocket", id: `00000000-0000-4000-9000-00000000000${index}`, sequence: index + 1,
      ws_scheme: "ws", ws_host: "example.com", ws_port: "80", ws_path: "/", ...message });
    return Object.assign(tab, { wsStatus: "connected", wsSessionId: "session-a" });
  });
  f.state.activeReplayTabId = f.state.replayTabs[0].id;
  f.context.bindWsReplayEvents();
  f.render();
  const view = () => f.context.getCMView("wsMessage").view;
  return {
    ...f, sent, view, tabs: f.state.replayTabs, tab: () => f.context.getActiveReplayTab(),
    shown: () => f.context.getCMView("wsMessage").getText(),
    type: (at, text, remove = 0) => view().dispatch({ changes: { from: at, to: at + remove, insert: text }, userEvent: "input.type" }),
    async send() { await f.context.wsSend(); return sent.at(-1); },
    choose(type) { f.els.wsMessageType.value = type; f.els.wsMessageType.on.change(); },
    go(tab) { f.state.activeReplayTabId = tab.id; f.render(); },
    openQueued(index) { const row = new Element(); row.dataset.idx = String(index); rows.splice(0, rows.length, row); f.context.renderWsSetupQueue(); row.on.dblclick(); },
    openFrame(index) { const row = new Element(); row.dataset.frameIndex = String(index); f.els.wsFrameList.ondblclick({ target: row }); },
    saved: () => plain(f.context.snapshotWorkspaceState()).replay.tabs.map((tab) => [tab.ws_message_type, tab.ws_editor_text, tab.ws_editor_body_encoded]),
  };
}
const text = (body) => ({ ws_editor_text: body, ws_message_type: "text" });
const binary = (bytes, type = "binary") => ({ ws_editor_text: base64(bytes), ws_message_type: type, ws_editor_body_encoded: true });

test("a text message keeps its CR, as it is and after an edit elsewhere in it", async () => {
  for (const message of [SIP, "line1\r\nline2\rline3\nend", '{\r\n  "a": 1\r\n}', "\r", "a\r\n", "\n", ""]) {
    const page = open(text(message));
    assert.deepEqual(await page.send(), ["text", message]);
    page.type(0, "X");
    assert.deepEqual(await page.send(), ["text", `X${message}`]);
    assert.deepEqual(page.saved(), [["text", `X${message}`, false]]);
  }
});

test("a binary message shows its bytes, and those that nobody touched go out as they were", async () => {
  const page = open(binary(BYTES));
  assert.equal(page.shown(), BYTES);
  assert.deepEqual(await page.send(), ["binary", base64(BYTES)]);
  page.type(6, "Z", 1);
  assert.deepEqual(await page.send(), ["binary", base64("\x00\xff\xfe\x10abZ")]);
  page.type(6, "", 1);
  page.type(6, "c");
  assert.deepEqual(await page.send(), ["binary", base64(BYTES)], "the same text again is the same bytes");
  assert.deepEqual(page.saved(), [["binary", base64(BYTES), true]]);
  const breaks = open(binary("\r\n\r\xe9\n"));
  breaks.type(3, "!");
  assert.deepEqual(await breaks.send(), ["binary", base64("\r\n\r\xe9!\n")]);
});

test("a letter that no byte is goes out as UTF-8, and stays a letter while its tab is drawn again", async () => {
  const page = open(binary(BYTES), text("other"));
  page.type(4, "\ud55c");
  const bytes = "\x00\xff\xfe\x10\xed\x95\x9cabc";
  assert.deepEqual(await page.send(), ["binary", base64(bytes)]);
  page.render();
  assert.equal(page.shown(), "\x00\xff\xfe\x10\ud55cabc");
  page.go(page.tabs[1]);
  page.go(page.tabs[0]);
  assert.equal(page.shown(), bytes);
  assert.deepEqual(await page.send(), ["binary", base64(bytes)]);
});

test("another type sends the same bytes, and shows what it sends", async () => {
  const words = "caf\u00e9 \ud55c\r\n";
  let page = open(text(words));
  page.choose("binary");
  assert.equal(page.shown(), Buffer.from(words).toString("latin1"));
  assert.deepEqual(await page.send(), ["binary", utf8(words)]);
  page.choose("ping");
  assert.deepEqual(await page.send(), ["ping", utf8(words)]);
  page.choose("text");
  assert.equal(page.shown(), words);
  assert.deepEqual(await page.send(), ["text", words]);

  // Bytes that are no text: each is a letter there, and a byte again on the way back.
  page = open(binary(BYTES));
  page.choose("text");
  assert.equal(page.shown(), BYTES);
  assert.deepEqual(await page.send(), ["text", BYTES]);
  page.type(7, "!");
  page.choose("binary");
  assert.deepEqual(await page.send(), ["binary", base64(`${BYTES}!`)]);
  page = open(binary(BYTES, "ping"));
  page.choose("binary");
  assert.deepEqual(await page.send(), ["binary", base64(BYTES)]);
});

// Before 0.5.3 a binary message that was typed was kept as its letters.
test("a tab that 0.5.2 saved opens with the bytes that 0.5.2 sent, and 0.5.2 sends those that are saved now", async () => {
  const cases = [[{ ws_editor_text: "caf\u00e9", ws_message_type: "binary" }, "caf\xe9"],
    [{ ws_editor_text: "\ud55c\u00e9", ws_message_type: "pong" }, "\xed\x95\x9c\xc3\xa9"],
    [binary(BYTES, "ping"), BYTES], [text("caf\u00e9\r\n"), null]];
  for (const [message, bytes] of cases) {
    const page = open(message), sent = [message.ws_message_type, bytes === null ? message.ws_editor_text : base64(bytes)];
    assert.deepEqual(await page.send(), sent);
    assert.deepEqual(page.saved(), [[message.ws_message_type, message.ws_editor_text, !!message.ws_editor_body_encoded]], "a look changes nothing");
    page.type(0, "x");
    const [[type, body, encoded]] = page.saved();
    // What 0.5.2 makes of it: Base64 as it stands, or the text.
    assert.equal(encoded, type !== "text");
    assert.equal(body, bytes === null ? `x${message.ws_editor_text}` : base64(`x${bytes}`));
  }
});

test("a message from the queue or the frames comes with its type and its bytes", async () => {
  const frame = (index, kind, body, body_encoding = "base64") => ({ index, direction: "client_to_server", kind, body, body_encoding, body_size: 1 });
  const page = open({ ...text("mine"), ws_setup_queue: [{ body: base64(BYTES), kind: "binary", body_encoded: true }, { body: SIP, kind: "text" }],
    ws_frames: [frame(0, "ping", base64("p\xff")), frame(1, "text", SIP, "utf8")] });
  page.openQueued(0);
  assert.equal(page.els.wsMessageType.value, "binary");
  assert.equal(page.shown(), BYTES);
  assert.deepEqual(await page.send(), ["binary", base64(BYTES)]);
  page.openQueued(1);
  assert.deepEqual(await page.send(), ["text", SIP]);
  page.openFrame(0);
  assert.equal(page.shown(), "p\xff");
  assert.deepEqual(await page.send(), ["ping", base64("p\xff")]);
  page.openFrame(1);
  assert.equal(page.els.wsMessageType.value, "text");
  assert.deepEqual(await page.send(), ["text", SIP]);
});

test("a binary frame reads as in Capture", () => {
  const els = { wsFrameDetail: {}, wsReplayFrameResizer: {}, wsFrameDetailPath: {}, wsFrameDetailTitle: {}, wsFrameDetailView: {}, frameDetailMeta: {}, frameDetailBody: {},
    frameDetailResizer: { classList: { remove() {} } }, frameDetailPanel: { classList: { remove() {} } } };
  for (const bytes of [BYTES, '{"a": 1}', "<b>\xff"]) {
    const frame = { index: 0, direction: "client_to_server", kind: "binary", body: base64(bytes), body_preview: base64(bytes), body_size: bytes.length, body_encoding: "base64" };
    const context = loadFunctions(["renderWsFrameDetail", "showFrameDetail", "renderBinaryFrameDetailText", "toHexDumpFromBytes", "base64ToBytes", "formatSize", "escapeHtml", "prettyJsonText"], {
      els, getActiveReplayTab: () => ({ type: "websocket", wsSelectedFrameIndex: 0 }), getWsReplayFrames: () => [frame], formatWsFrameSize: String,
    });
    context.renderWsFrameDetail();
    context.showFrameDetail(frame);
    assert.equal(els.wsFrameDetailView.innerHTML, els.frameDetailBody.innerHTML);
    assert.ok(els.wsFrameDetailView.innerHTML.includes(base64(bytes)));
  }
});

// It was drawn as a response: the first line bold, and the next ones as headers.
test("a text frame reads as in Capture, from its first line on", () => {
  const els = { wsFrameDetail: {}, wsReplayFrameResizer: {}, wsFrameDetailPath: {}, wsFrameDetailTitle: {}, wsFrameDetailView: {}, frameDetailMeta: {}, frameDetailBody: {},
    frameDetailResizer: { classList: { remove() {} } }, frameDetailPanel: { classList: { remove() {} } } };
  for (const body of ["INVITE sip:a@example.com SIP/2.0\nVia: SIP/2.0/UDP\n\nv=0", '{"a": {"b": 1}}', "hello"]) {
    const frame = { index: 0, direction: "server_to_client", kind: "text", body, body_preview: body, body_size: body.length, body_encoding: "utf8" };
    const context = loadFunctions(["renderWsFrameDetail", "showFrameDetail", "formatSize", "escapeHtml", "prettyJsonText", "highlightBodyLine", "bodyLineMode",
      "highlightBodyPart", "looksLikeJson", "looksLikeMarkup", "looksLikeFormEncoded", "highlightJsonLine", "highlightQueryString"], {
      els, getActiveReplayTab: () => ({ type: "websocket", wsSelectedFrameIndex: 0 }), getWsReplayFrames: () => [frame], formatWsFrameSize: String,
      wrapCodeLine: (line, name) => (assert.equal(name, "code-line code-line-body"), `${line}\n`),
    });
    context.renderWsFrameDetail();
    context.showFrameDetail(frame);
    assert.equal(els.wsFrameDetailView.innerHTML, `${els.frameDetailBody.innerHTML}\n`);
  }
});

test("Undo stays in its tab and its reading, and brings a CR back", async () => {
  const page = open(text("one\r\ntwo"), text("other"));
  page.type(3, "", 1);
  assert.equal(page.shown(), "onetwo");
  CM.undo(page.view());
  assert.deepEqual(await page.send(), ["text", "one\r\ntwo"]);
  page.type(0, "X");
  page.go(page.tabs[1]);
  assert.equal(CM.undo(page.view()), false, "another tab has its own history");
  assert.deepEqual(await page.send(), ["text", "other"]);
  page.type(0, "\u00e9");
  page.choose("binary");
  assert.equal(CM.undo(page.view()), false, "a text is no bytes");
});

test("a duplicate has the message as it is on screen", async () => {
  const page = open(binary(BYTES));
  page.type(7, "\r\n");
  page.context.duplicateActiveReplayTab();
  assert.equal(page.state.replayTabs.length, 2);
  Object.assign(page.tab(), { wsStatus: "connected", wsSessionId: "session-a" });
  assert.equal(page.shown(), `${BYTES}\n`);
  assert.deepEqual(await page.send(), ["binary", base64(`${BYTES}\n`)]);
});

test("Cmd+Enter sends, and an edit after the tab was left changes no other", async () => {
  const page = open(text("hi"), text("other"));
  let stopped = 0;
  page.els.wsMessageCM.on.keydown({ metaKey: true, key: "Enter", preventDefault() { stopped += 1; } });
  await new Promise(setImmediate);
  assert.deepEqual([page.sent, stopped], [[["text", "hi"]], 1]);
  page.state.activeReplayTabId = page.tabs[1].id;
  page.type(0, "X");
  assert.deepEqual(page.tabs.map((tab) => tab.wsEditorText), ["hi", "other"]);
});

test("JSON has its colours from the first line on, and a large message is drawn in part", () => {
  const colours = (doc) => {
    const page = openEditor({ httpHighlight: false, messageHighlight: true, content: doc }), found = [];
    for (const set of page.view.state.facet(page.context.CM.EditorView.decorations)) {
      const marks = typeof set === "function" ? set(page.view) : set;
      for (const cursor = marks.iter(); cursor.value; cursor.next()) if (cursor.value.spec.class) found.push([cursor.value.spec.class, page.view.state.sliceDoc(cursor.from, cursor.to)]);
    }
    return { found, page };
  };
  assert.deepEqual(colours('{"a": 1}').found.map((mark) => mark.join(" ")).filter((mark) => !mark.includes("punct")), ['tok-json-key "a"', "tok-json-num 1"]);
  assert.deepEqual(colours("GET /a HTTP/1.1").found.filter(([name]) => /method|target|version/.test(name)), [], "it is no request");
  const large = "{\"id\": 1, \"name\": \"x\"},\n".repeat(45000);
  const { page, found } = colours(large);
  assert.ok(page.drawnLines() < 200 && found.length < 2000, `${page.drawnLines()} lines, ${found.length} colours`);
  assert.equal(page.editor.getText(), large);
});
