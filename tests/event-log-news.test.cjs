// The dot on the Logger tab: a problem of the session on screen that nobody
// has looked at. Synthetic events only.
const assert = require("node:assert/strict");
const test = require("node:test");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const event = (id, second, level = "info", source = "fuzzer") => ({
  id, level, captured_at: `2026-01-01T00:00:${String(second).padStart(2, "0")}Z`, source, title: id, message: "",
});

function fixture() {
  const state = { eventLog: [], activeTool: "proxy" };
  const classes = new Set(), saved = { a: [], b: [] };
  const tab = { title: "", classList: { toggle(name, on) { on ? classes.add(name) : classes.delete(name); } } };
  const context = loadFunctions([
    "loadEventLog", "resetEventLogUiState", "applyEventLogEvent", "applyEventLogEntry", "mergeEventLogEntries",
    "renderEventLogNews", "jsonArray", "requireOkResponse",
  ], {
    state, els: { loggerTab: tab, eventLogSearch: {} }, session: "a", EVENT_LOG_LIMIT: 200, EVENT_LOG_PAGE: 200, _eventLogIsWhole: false, _eventLogFrame: 0,
    eventLogView: {}, newEventLogView: () => ({}), setToggleButton() {}, requestAnimationFrame: draw => draw(), _eventLogSeen: new Map(),
    _eventLogLoadGeneration: 0, _eventLogMutationGeneration: 0, _eventLogClearGeneration: 0,
    sessionQueryPath: (path, session) => session,
    fetch: async session => ({ ok: true, json: async () => saved[session] }),
  });
  context.currentSessionId = () => context.session;
  context.renderEventLog = () => context.renderEventLogNews();
  const show = async (session) => {
    context.session = session;
    context.resetEventLogUiState();
    context.renderEventLog();
    await context.loadEventLog();
  };
  const arrives = (entry) => { saved[context.session].unshift(entry); context.applyEventLogEvent({ data: JSON.stringify(entry) }); };
  return { state, saved, context, tab, show, arrives, dot: () => [...classes].join() };
}

test("a warning or an error that came since shows on the Logger tab until Logger opens", async () => {
  const f = fixture();
  f.saved.a = [event("before", 1, "error")];
  await f.show("a");
  assert.equal(f.dot(), "", "what was there when the window opened is no news");
  f.arrives(event("sent", 2));
  assert.equal(f.dot(), "", "info is no news");
  f.arrives(event("refused", 3, "warn"));
  f.arrives(event("later", 4));
  assert.equal(f.dot(), "is-warning");
  assert.equal(f.tab.title, "New warning");
  f.arrives(event("failed", 5, "error"));
  assert.equal(f.dot(), "is-error", "the worst of them");
  assert.equal(f.tab.title, "New error");
  f.state.activeTool = "logger";
  f.context.renderEventLog();
  assert.equal(f.dot(), "");
  assert.equal(f.tab.title, "");
  f.arrives(event("in sight", 6, "error"));
  f.state.activeTool = "proxy";
  f.context.renderEventLog();
  assert.equal(f.dot(), "", "it came while the log was on screen");
});

test("a problem that the start of Sniper found is news to the first window", async () => {
  const f = fixture();
  f.state.settings = { started_at: event("", 2).captured_at };
  f.saved.a = [event("a history could not be read", 3, "warn", "session"), event("yesterday", 1, "error")];
  await f.show("a");
  assert.equal(f.dot(), "is-warning", "and what is older than the start is not");
  f.state.activeTool = "logger";
  f.context.renderEventLog();
  f.state.activeTool = "proxy";
  await f.show("a");
  assert.equal(f.dot(), "");
});

test("a request that failed in the traffic is no news: a browser makes them all day", async () => {
  const f = fixture();
  await f.show("a");
  f.arrives(event("Upstream request failed", 1, "warn", "proxy"));
  f.arrives(event("Blocked out of scope", 2, "warn", "proxy"));
  assert.equal(f.dot(), "");
  f.arrives(event("Intercept queue full", 3, "warn", "intercept"));
  f.arrives(event("Response read failed", 4, "warn", "proxy"));
  assert.equal(f.dot(), "is-warning");
});

test("each session has its own news", async () => {
  const f = fixture();
  await f.show("a");
  f.arrives(event("a-failed", 1, "error"));
  await f.show("b");
  assert.equal(f.dot(), "");
  f.saved.b = [event("b-failed", 3, "error")];
  await f.show("a");
  assert.equal(f.dot(), "is-error", "still not looked at");
  f.state.activeTool = "logger";
  f.context.renderEventLog();
  f.state.activeTool = "proxy";
  await f.show("b");
  assert.equal(f.dot(), "is-error", "it came while the other session was on screen");
});

test("an event counts wherever the person is", () => {
  const handler = appSource.slice(appSource.indexOf('addEventListener("event_log",'), appSource.indexOf('addEventListener("event_log_gap"'));
  assert.match(handler, /if \(!applyEventLogEvent\(event\) && state\.activeTool === "logger"\)/);
});
