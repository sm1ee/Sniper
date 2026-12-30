// Synthetic connect/preflight fixtures only. No real WebSocket connections.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource } = require("./frontend-test-helpers.cjs");
const { fixture, deferred, plain } = require("./replay-workspace-fixture.cjs");
const settled = () => new Promise(resolve => setImmediate(resolve));

function setup() {
  const f = fixture(); f.a = f.tab("a"); f.b = f.tab("b"); f.seed([f.a, f.b]);
  for (const [tab, name] of [[f.a, "a"], [f.b, "b"]]) {
    Object.assign(tab, { type: "websocket", wsScheme: "wss", wsHost: `${name}.example.com`, wsPort: "443", wsPath: `/${name}`,
      wsStatus: "disconnected", wsHandshakeText: `X-Test-Identity: tab-${name}`, wsHandshakeEdited: true,
      wsHeaders: [], wsSetupQueue: [], wsFrames: [], wsLifecycleToken: 0 });
  }
  for (const [name, value] of Object.entries({ wsSchemeSelect: "wss", wsHostInput: "a.example.com",
    wsPortInput: "443", wsPathInput: "/a", wsHandshakeHeaders: "X-Test-Identity: tab-a" })) f.els[name] = { value };
  f.preflights = []; f.connects = []; f.disconnects = []; f.effects = []; f.errors = []; f.restores = [];
  Object.assign(f.context, {
    flushWorkspaceStateForReplayAction: () => { const d = deferred(); f.preflights.push(d); return d.promise; },
    flushWorkspaceState: async () => {},
    setWsReplayTargetInputValidity() {},
    keepClosedReplayTab() {},
    cloneReplayTabState: tab => plain(tab),
    scheduleWorkspaceStateSave: () => f.effects.push("save"),
    renderWsStatus: () => f.effects.push("status"), renderWsSetupQueue: () => f.effects.push("setup"),
    renderWsFrameList: () => f.effects.push("frames"), startWsFrames: () => f.effects.push("reset frames"),
    startWsPoll: () => f.effects.push("poll"), stopWsPoll() {}, clearWsFrameListRender() {},
    refreshWsReplayFramesOnce: async () => {}, refreshWsReplayFramesUntilSettled: async () => {},
    runSetupQueue: async () => {},
    disconnectWsReplayBackend: async (...args) => { f.disconnects.push(args); return { ok: true }; },
    handleWorkspaceActionError: error => f.errors.push(error),
    handleReplayWorkspaceRevisionConflict: snapshot => f.errors.push(snapshot),
    restoreReplayTabConflictState: (tab, snapshot) => { f.restores.push(snapshot); Object.assign(tab, snapshot); },
    fetch: (url, options) => {
      assert.equal(url, "/api/replay/ws-connect");
      const d = { url, options, ...deferred() }; f.connects.push(d); return d.promise;
    },
  });
  for (const name of ["wsConnect", "wsDisconnect", "cleanupWsReplayTab", "parseWsHandshakeHeaders", "isWsReplayTabAlive",
    "validateWsReplayTargetInput", "normalizeWsReplayTargetFields", "defaultWsPortForScheme", "explicitAuthorityPort", "isDefaultPortForScheme", "joinAuthority", "wsReplayHostHeaderValue",
    "readWorkspaceRevisionConflictPayload", "isWorkspaceRevisionConflictPayload"]) {
    const source = appSource.match(new RegExp(`^(?:async )?function ${name}\\([^]*?^\\}$`, "m"));
    assert.ok(source, name); vm.runInContext(source[0], f.context);
  }
  f.resolvePreflight = async (index = 0) => { f.preflights[index].resolve(10); await settled(); };
  f.finish = async running => { f.connects.at(-1).resolve({ ok: true }); await running; };
  f.interrupt = async kind => {
    if (kind === "close") await f.context.closeRepeaterTab(f.a.id);
    else if (kind === "disconnect") {
      const running = f.context.wsDisconnect(); await settled();
      await f.resolvePreflight(1); await running;
    } else if (kind === "replacement") f.state.replayTabs = [plain(f.a), f.b];
    else f.state.activeSession = { id: "session-b" };
  };
  f.snapshot = () => plain({ state: f.state, effects: f.effects, errors: f.errors, restores: f.restores, toasts: f.toasts });
  return f;
}

test("connect snapshots target and headers before switching to another tab during workspace save", async () => {
  const f = setup(), running = f.context.wsConnect();
  f.state.activeReplayTabId = f.b.id;
  f.els.wsHandshakeHeaders.value = "X-Test-Identity: tab-b";
  f.els.wsHostInput.value = "b.example.com"; f.els.wsPathInput.value = "/b";
  await f.resolvePreflight(); assert.equal(f.connects.length, 1);
  const payload = JSON.parse(f.connects[0].options.body);
  assert.deepEqual(payload, { session_id: "session-a", expected_active_session_id: "session-a", expected_workspace_revision: 10,
    id: f.a.id, scheme: "wss", host: "a.example.com", port: 443, path: "/a", headers: [{ name: "X-Test-Identity", value: "tab-a" }] });
  await f.finish(running);
});

// Replay sends one in a request of HTTP as it is written.
test("a path with a blank goes out", async () => {
  const f = setup(), check = (path) => f.context.validateWsReplayTargetInput("ws", "a.example.com", "80", path).pathError;
  f.els.wsPathInput.value = "/room one?name=a b";
  const running = f.context.wsConnect();
  await f.resolvePreflight();
  assert.equal(JSON.parse(f.connects[0].options.body).path, "/room one?name=a b");
  await f.finish(running);
  for (const path of ["/a\tb", "/a#b", "//a", "a b"]) assert.match(check(path), /^WebSocket path must start with/, path);
});

test("connect cannot mix later model edits into its captured target or headers", async () => {
  const f = setup(), running = f.context.wsConnect();
  f.a.wsScheme = "ws"; f.a.wsHost = "edited.example.com"; f.a.wsHandshakeEdited = false;
  f.a.wsHeaders = [{ name: "X-Later", value: "ignored" }];
  f.els.wsHandshakeHeaders.value = "X-Test-Identity: later";
  await f.resolvePreflight();
  const payload = JSON.parse(f.connects[0].options.body);
  assert.equal(payload.scheme, "wss"); assert.equal(payload.host, "a.example.com");
  assert.deepEqual(payload.headers, [{ name: "X-Test-Identity", value: "tab-a" }]);
  await f.finish(running);
});

test("repeated connect clicks while preflight is pending do not supersede the operation", async () => {
  const f = setup(), running = f.context.wsConnect(), token = f.a.wsLifecycleToken;
  const repeated = f.context.wsConnect(); await settled();
  assert.equal(f.preflights.length, 1); assert.equal(f.a.wsLifecycleToken, token);
  await repeated; await f.resolvePreflight(); await f.finish(running);
});

test("an already connected tab does not initiate another connection", async () => {
  const f = setup(); f.a.wsStatus = "connected";
  const running = f.context.wsConnect(); await settled();
  assert.equal(f.preflights.length, 0); assert.equal(f.connects.length, 0); await running;
});

test("invalid handshake headers fail before workspace preflight or connection dispatch", async () => {
  const f = setup(); f.els.wsHandshakeHeaders.value = "invalid header";
  const running = f.context.wsConnect(); await settled();
  assert.equal(f.preflights.length, 0); assert.equal(f.connects.length, 0); await running;
  assert.equal(f.a.wsStatus, "error"); assert.match(f.a.wsError, /Invalid WebSocket handshake header/);
});

for (const kind of ["close", "disconnect", "session", "replacement"]) {
  for (const result of ["success", "conflict"]) {
    test(`connect preflight ${result} after ${kind} cannot dispatch or restore old state`, async () => {
      const f = setup(), running = f.context.wsConnect(); await f.interrupt(kind);
      const before = f.snapshot();
      if (result === "success") f.preflights[0].resolve(10);
      else f.preflights[0].reject(vm.runInContext("new WorkspaceStateConflictError({ revision: 11 })", f.context));
      await settled(); assert.equal(f.connects.length, 0); await running;
      assert.deepEqual(f.snapshot(), before);
    });
  }
}

test("disconnect and reconnect during old preflight only dispatches the newest connection", async () => {
  const f = setup(), old = f.context.wsConnect(); await f.interrupt("disconnect");
  f.els.wsHandshakeHeaders.value = "X-Test-Identity: reconnect";
  const newer = f.context.wsConnect();
  await f.resolvePreflight(); assert.equal(f.connects.length, 0); await old;
  await f.resolvePreflight(2); assert.equal(f.connects.length, 1);
  assert.equal(JSON.parse(f.connects[0].options.body).headers[0].value, "reconnect");
  await f.finish(newer);
});

for (const kind of ["close", "disconnect", "session", "replacement"]) {
  test(`delayed connect conflict after ${kind} cannot restore the stale tab`, async () => {
    const f = setup(), running = f.context.wsConnect(); await f.resolvePreflight();
    const body = deferred();
    f.connects[0].resolve({ ok: false, status: 409, headers: { get: () => "application/json" }, clone: () => ({ json: () => body.promise }) });
    await settled(); await f.interrupt(kind);
    const before = f.snapshot();
    body.resolve({ revision: 11, replay: {}, fuzzer: {} }); await running;
    assert.deepEqual(f.snapshot(), before);
  });
}

for (const [name, refuse] of [
  ["the save before it meets a conflict", f => f.preflights[0].reject(new Error("changed elsewhere"))],
  ["the server answers with a conflict", f => {
    f.context.disconnectWsReplayBackend = async () => ({ ok: false, workspaceConflict: { revision: 11 }, message: "changed" });
    f.preflights[0].resolve(10);
  }],
  ["the server refuses", f => {
    f.context.disconnectWsReplayBackend = async () => ({ ok: false, message: "refused" });
    f.preflights[0].resolve(10);
  }],
]) {
  test(`a connection that stays open goes on receiving when ${name}`, async () => {
    const f = setup();
    f.context.WorkspaceStateConflictError = class extends Error {};
    f.a.wsStatus = "connected";
    const running = f.context.wsDisconnect().catch(() => {});
    await settled(); refuse(f); await running;
    assert.equal(f.a.wsStatus, "connected");
    assert.equal(f.effects.filter(effect => effect === "poll").length, 1);
  });
}

// The disconnect ended the connection while the message waited for the save
// before it, and the message was dropped without a word.
test("a message goes out before the disconnect that follows it at once", async () => {
  const f = setup(), order = [];
  for (const name of ["wsSend", "sendWsMessage"]) {
    const source = appSource.match(new RegExp(`^(?:async )?function ${name}\\([^]*?^\\}$`, "m"));
    if (source) vm.runInContext(source[0], f.context);
  }
  Object.assign(f.context, {
    wsReplayBodyForSend: (body) => body,
    fetch: async (url, options) => { order.push([url, JSON.parse(options.body).body]); return { ok: true }; },
    disconnectWsReplayBackend: async () => { order.push(["disconnect"]); return { ok: true }; },
  });
  Object.assign(f.a, { wsStatus: "connected", wsSessionId: "session-a", wsMessageType: "text", wsEditorText: "last words" });
  const running = [f.context.wsSend(), f.context.wsDisconnect()];
  for (let turn = 0; turn < 10; turn += 1) { f.preflights.forEach((save) => save.resolve(10)); await settled(); }
  await Promise.all(running);
  assert.deepEqual(order, [["/api/replay/ws-send", "last words"], ["disconnect"]]);
  assert.equal(f.a.wsStatus, "disconnected");
});

// It went out between two of them, so a server that asks for a sign-in first
// got it too early.
test("messages sent while the setup messages go out go behind them, in their order", async () => {
  const f = setup(), sent = [];
  for (const name of ["wsSend", "sendWsMessage", "runSetupQueue"]) {
    vm.runInContext(appSource.match(new RegExp(`^(?:async )?function ${name}\\([^]*?^\\}$`, "m"))[0], f.context);
  }
  Object.assign(f.context, {
    wsReplayBodyForSend: (body) => body, normalizeWsMessageType: (kind) => kind, setTimeout: (done) => setImmediate(done),
    flushWorkspaceStateForReplayAction: async () => 10,
    fetch: async (url, options) => {
      const { body, kind } = JSON.parse(options.body);
      sent.push(`${body} (${kind})`);
      await settled();
      return { ok: true };
    },
  });
  Object.assign(f.a, { wsStatus: "connected", wsSessionId: "session-a", wsMessageType: "text", wsEditorText: "first",
    wsSetupQueue: ["sign in", "subscribe", "start"].map((body) => ({ body, kind: "text", autoSend: true })) });
  const setupRun = f.context.runSetupQueue(f.a, 0);
  while (!sent.length) await settled();
  const mine = [f.context.wsSend()];
  Object.assign(f.a, { wsEditorText: "second", wsMessageType: "binary" });
  mine.push(f.context.wsSend());
  f.a.wsEditorText = "typed since";
  await Promise.all([setupRun, ...mine]);
  assert.deepEqual(sent, ["sign in (text)", "subscribe (text)", "start (text)", "first (text)", "second (binary)"]);
  assert.equal(f.a.wsSetupRunning, false);
});
