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
  const names = ["wsStatusBar", "wsStatusIndicator", "wsStatusText", "wsConnectButton", "wsSendButton", "wsSchemeSelect", "wsHostInput",
    "wsPortInput", "wsPathInput", "wsFrameDetail", "wsReplayFrameResizer", "wsFrameDetailPath", "wsFrameDetailTitle", "wsFrameDetailView"];
  const els = Object.fromEntries(names.map((name) => [name, element()]));
  const calls = [];
  const context = loadFunctions(["renderWsStatus", "wsConnectClicked", "renderWsFrameDetail", "escapeHtml"], {
    els, getActiveReplayTab: () => tab, handleWsReplayActionError() {},
    getWsReplayFrames: () => [{ index: 2, direction: "client_to_server", kind: "text", body_size: 4 }],
    formatWsFrameSize: (size) => `${size} B`, decodeWsFrameBody: () => "ping", prettyJsonText: (text) => text, renderCodeHtml: (text) => text,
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
