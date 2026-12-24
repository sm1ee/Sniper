// Opening Logger by its tab and read errors, using a synthetic tab and reads.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");
function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
const entry = id => ({ id, captured_at: "2026-01-01", level: "info", source: "fixture", title: id, message: "Saved event" });
function fixture() {
  const state = { activeTool: "dashboard", eventLog: [entry("saved-old")] };
  const requests = [], actions = [], toasts = [], panels = [];
  let listener;
  const els = {};
  const c = loadFunctions([
    "retireFindingActionProgress", "invalidateFindingNavigation", "setActiveTool", "loadEventLog", "jsonArray",
    "renderEventLog", "mergeEventLogEntries",
  ], {
    closeScannerSettings() {},
    state, els, renderEventLogNews() {}, _eventLogSeen: new Map(), session: "saved-session", EVENT_LOG_LIMIT: 500, EVENT_LOG_PAGE: 500, _eventLogIsWhole: false, _eventLogFrame: 0,
    eventLogView: {}, newEventLogView: () => ({}), setToggleButton() {}, drawEventLog() {},
    _eventLogLoadGeneration: 0, _eventLogMutationGeneration: 0, _eventLogClearGeneration: 0,
    sanitizeActiveTool: value => value, scheduleUiSettingsSave() {},
    renderToolPanels() { panels.push(state.activeTool); },
    fetch(path) { const request = { path, ...deferred() }; requests.push(request); return request.promise; },
    sessionQueryPath: (path, session) => `${session}:${path}`,
    requireOkResponse: async response => { if (!response.ok) throw new Error("Fixture HTTP failure"); },
    formatTimestamp: value => value, showToast(message, type) { toasts.push({ message, type }); },
    mainTabs: [{ dataset: { tool: "logger" }, addEventListener(_type, callback) { listener = callback; } }],
  });
  c.currentSessionId = () => c.session;
  const load = c.loadEventLog;
  c.loadEventLog = () => { const action = load(); actions.push(action); action.catch(() => {}); return action; };
  const start = appSource.indexOf("  mainTabs.forEach((tab) => {", appSource.indexOf("function bindEvents()"));
  const end = appSource.indexOf("\n  proxyTabs.forEach", start);
  assert.ok(start >= 0 && end > start);
  vm.runInContext(appSource.slice(start, end), c);
  c.renderEventLog();
  return { c, state, requests, actions, toasts, panels, click: () => listener(), els };
}

test("opening Event log displays its panel immediately while the read is pending", async () => {
  const f = fixture();
  f.click();
  const before = [...f.panels];
  f.requests[0].resolve({ ok: true, json: async () => [entry("saved-new")] });
  await Promise.allSettled(f.actions);
  assert.deepEqual(before, ["logger"]);
  assert.deepEqual(f.panels, ["logger"]);
  assert.equal(f.state.eventLog[0].id, "saved-new");
});

for (const failure of ["network", "HTTP", "body"]) {
  test(`explicit Event log ${failure} failure stays on its panel, reports, and allows retry`, async () => {
    const f = fixture();
    f.click();
    if (failure === "network") f.requests[0].reject(new Error("Fixture network failure"));
    if (failure === "HTTP") f.requests[0].resolve({ ok: false });
    if (failure === "body") f.requests[0].resolve({ ok: true, json: async () => { throw new Error("Fixture body failure"); } });
    assert.deepEqual((await Promise.allSettled(f.actions)).map(result => result.status), ["rejected"]);
    assert.equal(f.state.activeTool, "logger");
    assert.deepEqual(f.panels, ["logger"]);
    assert.equal(f.toasts.length, 1);
    assert.equal(f.toasts[0].type, "error");
    assert.match(f.toasts[0].message, /failure/i);
    assert.equal(f.state.eventLog[0].id, "saved-old");
    f.click();
    f.requests[1].resolve({ ok: true, json: async () => [entry("saved-retry")] });
    await f.actions[1];
    assert.equal(f.state.eventLog[0].id, "saved-retry");
    assert.equal(f.toasts.length, 1);
  });
}

test("navigation away while Event log loads is not repainted by its delayed completion", async () => {
  const f = fixture();
  f.click();
  f.c.setActiveTool("dashboard");
  f.c.renderToolPanels();
  f.requests[0].resolve({ ok: true, json: async () => [entry("saved-new")] });
  await Promise.all(f.actions);
  assert.equal(f.state.activeTool, "dashboard");
  assert.deepEqual(f.panels, ["logger", "dashboard"]);
});

test("superseded Event log errors remain silent through the tab", async () => {
  const f = fixture();
  f.click();
  const newer = f.c.loadEventLog();
  f.requests[1].resolve({ ok: true, json: async () => [entry("saved-new")] });
  await newer;
  f.requests[0].reject(new Error("Stale read failure"));
  await Promise.all(f.actions);
  assert.deepEqual(f.toasts, []);
  assert.equal(f.state.eventLog[0].id, "saved-new");
});
