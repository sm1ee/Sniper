// The one button of WebSocket Replay, its state line and its frame details.
// No connection is made.
const test = require("node:test");
const assert = require("node:assert/strict");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const element = () => {
  const classes = new Set();
  return { textContent: "", hidden: false, innerHTML: "", classList: { toggle: (name, on) => { on ? classes.add(name) : classes.delete(name); }, contains: (name) => classes.has(name) } };
};
function setup(tab) {
  const names = ["wsConnectMenuButton", "wsStatusBar", "wsStatusIndicator", "wsStatusText", "wsConnectButton", "wsSendButton", "wsSchemeSelect", "wsHostInput",
    "wsPortInput", "wsPathInput", "wsFrameDetail", "wsReplayFrameResizer", "wsFrameDetailPath", "wsFrameDetailTitle", "wsFrameDetailView"];
  const els = Object.fromEntries(names.map((name) => [name, element()]));
  const calls = [];
  const context = loadFunctions(["renderWsStatus", "wsConnectClicked", "renderWsFrameDetail", "escapeHtml"], {
    els, getActiveReplayTab: () => tab, handleWsReplayActionError() {},
    getWsReplayFrames: () => [{ index: 2, direction: "client_to_server", kind: "text", body_size: 4 }],
    formatWsFrameSize: (size) => `${size} B`, prettyJsonText: (text) => text, highlightBodyLine: (line) => line, wrapCodeLine: (line) => line,
    wsConnect: async () => { calls.push("connect"); }, wsDisconnect: async () => { calls.push("disconnect"); },
    withButtonProgress: (button, work) => work(),
  });
  return { context, els, calls };
}

test("one button connects, then disconnects, and the state shows only while there is one", () => {
  const tab = { type: "websocket", wsStatus: "disconnected" };
  const f = setup(tab);
  const shown = (status, error = null) => {
    Object.assign(tab, { wsStatus: status, wsError: error });
    f.context.renderWsStatus();
    return [f.els.wsConnectButton.textContent, f.els.wsStatusBar.hidden ? "" : f.els.wsStatusText.textContent];
  };
  assert.deepEqual(shown("disconnected"), ["Connect", ""]);
  assert.deepEqual(shown("connecting"), ["Disconnect", "Connecting…"]);
  assert.deepEqual(shown("connected"), ["Disconnect", "Connected"]);
  assert.deepEqual(shown("error", "refused"), ["Connect", "Error: refused"]);
});

test("the handshake goes out as it is typed, and the tab says what Sniper changed", () => {
  const tab = { id: "tab", type: "websocket", wsHandshakeEdited: true, wsNextFrameIndex: 1 };
  const wsHandshakeNotes = element();
  const wsHandshakeHeaders = { value: "Host: a.example.com\nHost:  b.example.com\nX-Odd : 1 \nx-empty:\n" };
  const context = loadFunctions(["parseWsHandshakeHeaders", "applyWsReplayFramePollResponse"], {
    els: { wsHandshakeHeaders }, state: { activeReplayTabId: "tab" }, normalizeWebsocketFrames: () => [],
    updateWsReplayNextFrameIndex() {}, renderWsStatus: () => { wsHandshakeNotes.textContent = tab.wsNotes; },
  });
  const typed = Array.from(context.parseWsHandshakeHeaders(tab), ({ name, value }) => `${name}|${value}`);
  assert.deepEqual(typed, ["Host|a.example.com", "Host| b.example.com", "X-Odd |1 ", "x-empty|"]);
  wsHandshakeHeaders.value = " : 1";
  assert.throws(() => context.parseWsHandshakeHeaders(tab), /Invalid WebSocket handshake header/);

  context.applyWsReplayFramePollResponse(tab, { frames: [], notes: ["No Host header went out."] }, 0);
  assert.equal(wsHandshakeNotes.textContent, "No Host header went out.");
});

test("the frames of a tab are the rows of Capture, and the arrow says the way", () => {
  const frame = (index, direction, more) => ({ index, direction, kind: "text", body_encoding: "utf8", body: "", body_size: 4, ...more });
  const frames = [frame(0, "server_to_client", { body: "<b>hi</b>" }), frame(1, "client_to_server", { body: "ping" }), frame(2, "server_to_client"),
    frame(3, "client_to_server", { kind: "binary", body: "AAEC", body_preview: "AAEC", body_encoding: "base64" }), frame(4, "server_to_client", { kind: "close", body: "1000" })];
  const tab = { type: "websocket", wsSelectedFrameIndex: 1 }, wsFrameList = { scrollTop: 0, scrollHeight: 0, clientHeight: 0 };
  const context = loadFunctions(["renderWsFrameList", "wsReplayRenderedFrameWindow", "formatWsFrameSize", "escapeHtml", "renderFramePreview"], {
    els: { wsFrameList }, getActiveReplayTab: () => tab, clearWsFrameListRender() {}, getWsReplayFrames: () => frames, renderWsFrameDetail() {},
    WS_REPLAY_MAX_RENDERED_FRAMES: 1000, WEBSOCKET_FRAME_ROW_PREVIEW_CHARS: 160,
  });
  context.renderWsFrameList();
  const rows = wsFrameList.innerHTML.split('<tr class="history-row').slice(1);
  assert.deepEqual(rows.map((row) => row.startsWith(" frame-selected")), [false, true, false, false, false]);
  assert.deepEqual(rows.map((row) => row.match(/aria-label="([^"]+)"[^>]*>(.)</).slice(1).join(" ")),
    ["From the server ←", "To the server →", "From the server ←", "To the server →", "From the server ←"]);
  assert.deepEqual(rows.map((row) => row.match(/cell-url">([^\n]*)<\/td>/)[1]),
    ["&lt;b&gt;hi&lt;/b&gt;", "ping", "(empty)", "[binary] [base64] AAEC", "[close] 1000"]);
});

test("a second click that follows at once does not close what the first opened", () => {
  const tab = { type: "websocket", wsStatus: "disconnected" };
  const f = setup(tab);
  f.context.wsConnectClicked({ detail: 1 });
  assert.deepEqual(f.calls, ["connect"]);
  Object.assign(tab, { wsStatus: "connected", wsConnectedAt: Date.now() });
  f.context.wsConnectClicked({ detail: 2 });
  f.context.wsConnectClicked({ detail: 0 });
  assert.deepEqual(f.calls, ["connect"], "neither a double click nor a held Enter");
  tab.wsConnectedAt = Date.now() - 1000;
  f.context.wsConnectClicked({ detail: 1 });
  assert.deepEqual(f.calls, ["connect", "disconnect"]);
});

test("frame details stand only with a selected frame", () => {
  const tab = { type: "websocket", wsStatus: "connected", wsSelectedFrameIndex: -1 };
  const f = setup(tab);
  f.context.renderWsFrameDetail();
  assert.deepEqual([f.els.wsFrameDetail.hidden, f.els.wsReplayFrameResizer.hidden], [true, true]);
  tab.wsSelectedFrameIndex = 2;
  f.context.renderWsFrameDetail();
  assert.deepEqual([f.els.wsFrameDetail.hidden, f.els.wsReplayFrameResizer.hidden, f.els.wsFrameDetailTitle.textContent], [false, false, "Frame #3"]);
});

// The headers named the server, and that went out, where the page had asked for
// another Host.
test("a tab from a capture sends the Host that was captured", () => {
  const wsHandshakeHeaders = { value: "" }, state = { replayTabs: [], replayTabSequence: 0 };
  const context = loadFunctions(["createWsReplayTab", "parseWsHandshakeHeaders", "wsReplayDisplayHandshakeText", "wsReplayDisplayHandshakeHeaders",
    "wsReplayHostHeaderValue", "refreshWsHandshakeHeadersForTarget", "normalizedHeaders", "headerNameEquals", "joinAuthority", "isDefaultPortForScheme",
    "defaultWsPortForScheme", "normalizePortValue", "normalizeWebsocketFrames", "limitWsSetupQueueItems", "appendWsSetupNotice", "normalizeWsMessageType"], {
    state, els: { wsHandshakeHeaders }, generateUuid: () => "tab", normalizeReplayTabCustomLabel: String, websocketFramesAreTruncated: () => false,
    normalizeWsReplaySavedFrameIndex: () => -1, normalizeWsReplaySavedFrameWindowStart: () => null, rebuildWsReplayFrameTracking() {},
    WS_REPLAY_MAX_SETUP_QUEUE_ITEMS: 250, scheduleWorkspaceStateSave() {}, renderReplay() {},
  });
  const sent = (tab) => {
    wsHandshakeHeaders.value = tab.wsHandshakeText || context.wsReplayDisplayHandshakeText(tab);
    return Array.from(context.parseWsHandshakeHeaders(tab), ({ name, value }) => `${name}: ${value}`);
  };
  const open = (hosts, more) => context.createWsReplayTab({ scheme: "ws", host: "127.0.0.1", port: 8080, path: "/",
    headers: [{ name: "X-One", value: "1" }, ...hosts.map((value) => ({ name: "Host", value }))], ...more });
  const own = "Host: 127.0.0.1:8080";
  for (const [hosts, headers, after] of [
    [["shop.example.com"], ["X-One: 1", "Host: shop.example.com"]],
    [["127.0.0.1"], ["X-One: 1", "Host: 127.0.0.1"]],
    [["127.0.0.1:8080", "b.example.com"], ["X-One: 1", own, "Host: b.example.com"]],
    [["127.0.0.1:8080"], [own, "X-One: 1"], ["Host: other.example.com:8080", "X-One: 1"]],
    [[], [own, "X-One: 1"], ["Host: other.example.com:8080", "X-One: 1"]],
  ]) {
    const tab = open(hosts);
    assert.deepEqual(sent(tab), headers);
    tab.wsHost = "other.example.com";
    context.refreshWsHandshakeHeadersForTarget(tab);
    assert.deepEqual(sent(tab), after || headers, "one of its own follows the server that the tab is for");
  }
  // A duplicate has what its tab sent, whose server can be another one by now.
  assert.deepEqual(sent(open(["127.0.0.1:8080"], { host: "other.example.com", handshakeEdited: false })), ["Host: other.example.com:8080", "X-One: 1"]);
});

// Opening a session draws none of Replay. The fields still have the WebSocket of
// the session that was left, and the tab that is active now is another one.
test("a WebSocket tab that was not drawn yet takes nothing from the fields", () => {
  const tab = { type: "websocket", wsScheme: "wss", wsHost: "new.example.com", wsPort: "443", wsPath: "/new", wsMessageType: "text", wsEditorText: "new" };
  const before = { ...tab };
  const context = loadFunctions(["syncActiveWsReplayDraftFromDom", "setWsMessageType"], {
    els: {
      wsSchemeSelect: { value: "ws" }, wsHostInput: { value: "old.example.com" }, wsPortInput: { value: "80" }, wsPathInput: { value: "/old" },
      wsHandshakeHeaders: { value: "Host: old.example.com" }, wsMessageType: { value: "binary" },
    },
    renderedWsReplayTab: { type: "websocket", wsHost: "old.example.com" }, getActiveReplayTab: () => tab,
    validateWsReplayTargetInput: () => ({ valid: true }), setWsReplayTargetInputValidity() {}, refreshWsHandshakeHeadersForTarget() {},
    normalizeWsReplayTargetFields: (scheme, host, port) => ({ scheme, host, port }), wsReplayDisplayHandshakeText: () => "Host: new.example.com",
    normalizeWsMessageType: (type) => type, scheduleWorkspaceStateSave() {},
  });
  context.syncActiveWsReplayDraftFromDom();
  assert.deepEqual({ ...tab }, before);
});

test("a message goes out when its tab is closed right after Send", async () => {
  const tab = { id: "a", type: "websocket", wsStatus: "connected", wsLifecycleToken: 0, wsSessionId: "s", wsMessageType: "text", wsEditorText: "bye" };
  const calls = [];
  const state = { replayTabs: [tab], activeReplayTabId: "a", replayTabSequence: 1 };
  let saved;
  const save = new Promise((resolve) => { saved = resolve; });
  const context = loadFunctions(["wsSend", "sendWsMessage", "isWsReplayTabAlive", "closeRepeaterTab", "replayTabById", "getActiveReplayTab"], {
    state, els: {}, workspaceStateGeneration: 0,
    workspacePendingReplayCloses: new Map(), _replaySendControllers: new Map(),
    currentSessionId: () => "s", expectedActiveSessionIdForWrite: (id) => id, wsReplayBodyForSend: (body) => body,
    scheduleWorkspaceStateSave() {}, flushWorkspaceStateForReplayAction: () => save, flushWorkspaceState: async () => {},
    preserveActiveHttpReplayDraftBeforeNavigation: () => true, shownReplayTabs: () => state.replayTabs, keepClosedReplayTab() {}, renderReplay() {}, renderReplayTabs() {},
    refreshWsReplayFramesOnce: async () => {}, showToast: (text) => calls.push(text),
    cleanupWsReplayTab: async () => { calls.push("disconnect"); }, fetch: async (path, options) => { calls.push(JSON.parse(options.body).body); return { ok: true }; },
  });
  const sent = context.wsSend();
  const closed = context.closeRepeaterTab("a");
  saved(4);
  await Promise.all([sent, closed]);
  assert.deepEqual(calls, ["bye", "disconnect"]);
  assert.deepEqual(state.replayTabs, []);
});

test("Disconnect ends with the server's close, and waits for one only so long", async () => {
  const { loadFunctions } = require("./frontend-test-helpers.cjs");
  for (const [frames, reads] of [[["", "close"], 2], [["", "", ""], 4]]) {
    let now = 0, read = 0;
    const tab = { wsLifecycleToken: 1, wsFrames: [{ kind: "close", direction: "client_to_server" }] };
    const c = loadFunctions(["refreshWsReplayFramesUntilSettled"], {
      isWsReplayTabAlive: () => true, WS_REPLAY_FINAL_POLL_INTERVAL_MS: 100, WS_REPLAY_FINAL_POLL_TIMEOUT_MS: 400,
      Date: { now: () => now }, window: { setTimeout: (done, ms) => { now += ms; done(); } },
      refreshWsReplayFramesOnce: async () => {
        const kind = frames[read++];
        if (kind) tab.wsFrames.push({ kind, direction: "server_to_client" });
        return !!kind;
      },
    });
    await c.refreshWsReplayFramesUntilSettled(tab, {});
    assert.equal(read, reads);
  }
});

test("the handshake goes out as a saved sign-in", async () => {
  const { createController } = require("../web/sign-ins.js");
  const section = { open: false }, asked = [], menus = [], failures = [];
  const tab = { type: "websocket", wsScheme: "wss", wsHost: "chat.example.com", wsPort: "443", wsHandshakeText: "",
    wsHeaders: [{ name: "Host", value: "chat.example.com" }, { name: "Cookie", value: "sid=ada" }] };
  let active = tab;
  const els = { wsConnectMenuButton: element(), wsHandshakeHeaders: { value: "Host: chat.example.com\nCookie: sid=ada", closest: () => section } };
  const signIns = createController({
    document: { getElementById: () => ({ addEventListener() {} }) }, tell() {}, fail: (error) => failures.push(error.message),
    async request(path, options) {
      const body = JSON.parse(options.body);
      asked.push([path, body.name, body.request.scheme, body.request.host, body.request.headers.map((it) => it.value).join()]);
      const put = body.name ? [{ name: "Cookie", value: "sid=bob" }] : [];
      const answer = path.endsWith("/put") ? { request: { headers: [body.request.headers[0], ...put] } } : { names: ["ada", "bob"], carries: "ada" };
      return { ok: true, json: async () => answer };
    },
  });
  const { showWsConnectMenu } = loadFunctions(["showWsConnectMenu", "parseWsHandshakeHeaders", "wsReplayHostHeaderValue", "normalizePortValue", "defaultWsPortForScheme",
    "isDefaultPortForScheme", "joinAuthority", "headerNameEquals", "normalizedHeaders"], {
    els, getActiveReplayTab: () => active, SniperSignIns: { controller: signIns }, scheduleWorkspaceStateSave() {},
    showChoiceMenu: (anchor, [section]) => { assert.equal(anchor, els.wsConnectMenuButton); menus.push(section); },
  });
  const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

  await showWsConnectMenu();
  assert.equal(menus[0].label, "Sign in as");
  assert.deepEqual(menus[0].rows.map(({ label, on }) => [label, on]), [["ada", true], ["bob", false], ["Signed out", undefined]]);
  menus[0].rows[1].pick();
  await settle();
  assert.deepEqual(asked.at(-1), ["/api/sign-ins/put", "bob", "wss", "chat.example.com", "chat.example.com,sid=ada"]);
  assert.equal(els.wsHandshakeHeaders.value, "Host: chat.example.com\nCookie: sid=bob");
  // Connect takes them from here, and what changed is in sight.
  assert.deepEqual([tab.wsHandshakeText, tab.wsHandshakeEdited, section.open], [els.wsHandshakeHeaders.value, true, true]);

  // The headers are those of the tab that the menu was opened for.
  await showWsConnectMenu();
  active = { type: "websocket" };
  menus[1].rows[2].pick();
  await settle();
  assert.equal(tab.wsHandshakeText, "Host: chat.example.com");
  assert.equal(els.wsHandshakeHeaders.value, "Host: chat.example.com\nCookie: sid=bob");
  assert.deepEqual(failures, []);
});

// The server numbers the frames of a connection from 0, and the tab goes on.
test("Connect keeps the frames of the connections before, with a line where the new one opened", async () => {
  const at = (second) => `2026-12-30T13:02:${second}.000Z`;
  const frame = (index, body, second, kind = "text") => ({ index, body, kind, captured_at: at(second), direction: "server_to_client", body_encoding: "utf8", body_size: body.length });
  const tab = { id: "a", type: "websocket", wsStatus: "disconnected", wsFrames: [], wsSelectedFrameIndex: -1 };
  const wsFrameList = { scrollTop: 0, scrollHeight: 0, clientHeight: 0, innerHTML: "" };
  const server = { frames: [], status: "connected" };
  const context = loadFunctions(["startWsFrames", "refreshWsReplayFramesOnce", "refreshWsReplayFramesUntilSettled", "applyWsReplayFramePollResponse",
    "nextWsFrameIndex", "rebuildWsReplayFrameTracking", "ensureWsReplayFrameTracking", "trackWsReplayFrameIndex", "forgetWsReplayFrameIndex", "updateWsReplayNextFrameIndex",
    "wsFrameIndexValue", "getRawWsReplayFrames", "getWsReplayFrames", "normalizeWebsocketFrames", "normalizeWebsocketFrame", "trimWsReplayFrames",
    "snapshotWsReplayFrames", "truncateUtf8Preview", "utf8ByteLength", "normalizeWsFrameKind", "websocketFramesAreTruncated", "websocketRetainedFrameCount", "normalizeWebsocketCount", "websocketFirstRetainedFrameIndex", "normalizeWebsocketFrameIndex", "renderWsFrameList", "wsReplayRenderedFrameWindow", "formatHeldTime", "formatWsFrameSize", "escapeHtml", "renderFramePreview"], {
    els: { wsFrameList }, state: { activeReplayTabId: "a", activeSession: { id: "s" } }, getActiveReplayTab: () => tab, isWsReplayTabAlive: () => true,
    clearWsFrameListRender() {}, scheduleWsFrameListRender: () => context.renderWsFrameList(), renderWsFrameDetail() {}, renderWsStatus() {},
    scheduleWorkspaceStateSave() {}, scheduleWsTranscriptWorkspaceSave() {}, window: { setTimeout: (done) => done() },
    WS_REPLAY_MAX_RENDERED_FRAMES: 1000, WS_REPLAY_MAX_LOADED_FRAMES: 5, WEBSOCKET_FRAME_ROW_PREVIEW_CHARS: 160,
    TextEncoder, WS_REPLAY_FINAL_POLL_INTERVAL_MS: 1, WS_REPLAY_FINAL_POLL_TIMEOUT_MS: 1000, WS_REPLAY_MAX_PERSISTED_FRAMES: 500, WS_REPLAY_MAX_PERSISTED_FRAME_BODY_BYTES: 1000,
    fetch: async (path) => {
      const since = Number(path.match(/since=(\d+)/)[1]);
      const frames = server.frames.filter((it) => it.index >= since);
      return { ok: true, json: async () => ({ status: server.status, frames, first_retained_index: server.frames[0]?.index ?? null, next_index: frames.length ? frames.at(-1).index + 1 : since, gap: false }) };
    },
  });
  const shown = () => [...wsFrameList.innerHTML.matchAll(/<tr class="(history-row|frame-connection)[^]*?<\/tr>/g)].map(([row, kind]) =>
    kind === "history-row" ? `${row.match(/cell-narrow">(\d+)</)[1]} ${row.match(/cell-url">([^<]*)</)[1]}` : row.match(/>([^<]+)<\/td>/)[1].replace(/\d\d:(\d\d:\d\d)/, "$1"));

  context.startWsFrames(tab);
  server.frames = [frame(0, "hello", 11), frame(1, "1000", 12, "close")];
  await context.refreshWsReplayFramesOnce(tab);
  assert.deepEqual(shown(), ["1 hello", "2 [close] 1000"], "no line over the first connection");

  // A connection that is not there yet says nothing. One that is open does,
  // before its first frame.
  Object.assign(server, { frames: [], status: "connecting" });
  context.startWsFrames(tab);
  await context.refreshWsReplayFramesOnce(tab);
  context.renderWsFrameList();
  assert.deepEqual(shown(), ["1 hello", "2 [close] 1000"]);
  server.status = "connected";
  await context.refreshWsReplayFramesOnce(tab);
  context.renderWsFrameList();
  assert.match(shown()[2], /^Connected again \d\d:\d\d/);
  assert.equal(shown().length, 3);

  // The line stays where it was once there are frames, in what is saved too.
  Object.assign(server, { frames: [frame(0, "hello again", 21)] });
  tab.wsConnectedAgain = at(20);
  await context.refreshWsReplayFramesOnce(tab);
  assert.deepEqual(shown(), ["1 hello", "2 [close] 1000", "Connected again 02:20", "3 hello again"]);
  assert.deepEqual(Array.from(context.snapshotWsReplayFrames(tab).frames, (it) => it.connected_at || ""), ["", "", at(20)]);

  // The close of the connection before does not end the wait for this one's.
  const settled = context.refreshWsReplayFramesUntilSettled(tab, {});
  server.frames.push(frame(1, "1000", 22, "close"));
  await settled;
  assert.equal(shown().at(-1), "4 [close] 1000");

  // Frames can come with the first word of the connection, and the limit is of
  // the tab as a whole.
  server.frames = [frame(0, "third", 31), frame(1, "last", 32)];
  context.startWsFrames(tab);
  await context.refreshWsReplayFramesOnce(tab);
  assert.deepEqual(shown(), ["2 [close] 1000", "Connected again 02:20", "3 hello again", "4 [close] 1000", "Connected again 02:31", "5 third", "6 last"]);
  assert.match(tab.wsError, /before #2/);
});
