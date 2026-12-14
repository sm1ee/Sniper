// Offline saved-session UI checks. All responses are synthetic; no API runs.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const session = (id, active = false) => ({ id, name: `Session ${id}`, active, storage_path: `/fixture/sessions/${id}` });
const response = body => ({ ok: true, json: async () => body });
function fixture() {
  const active = session("fixture-active", true);
  const state = { sessions: [active, session("fixture-stored")], activeSession: active };
  const errors = [], rendered = [];
  const context = loadFunctions(["loadSessions", "jsonArray"], {
    state, currentSessionId: () => state.activeSession?.id,
    sessionsLoadGeneration: 0, sessionsAppliedLoadGeneration: 0, resetFindingsUiState() {},
    // No workspace is loaded, as at start-up, unless a test says otherwise.
    workspaceLoaded: false,
    fetch: async () => response([]),
    requireOkResponse: async res => { if (!res.ok) throw new Error("Failed to load sessions."); },
    renderDashboard: () => rendered.push([...state.sessions]),
    handleWorkspaceActionError: error => errors.push(error),
    console: { error() {} },
  });
  return { state, errors, rendered, context };
}

for (const payload of [null, {}, { error: "unavailable" }, "bad response", [null], [{}], [{ id: "bad", name: "Bad" }]]) {
  test(`malformed session list ${JSON.stringify(payload)} preserves saved sessions`, async () => {
    const f = fixture();
    const previous = f.state.sessions, active = f.state.activeSession;
    f.context.fetch = async () => response(payload);
    await assert.rejects(f.context.loadSessions());
    assert.equal(f.state.sessions, previous);
    assert.equal(f.state.activeSession, active);
    assert.equal(f.rendered.length, 0);
  });
}

for (const failure of ["HTTP", "network", "JSON"]) {
  test(`dashboard Reload reports ${failure} failure and can retry`, async () => {
    const f = fixture();
    const previous = f.state.sessions;
    f.context.fetch = async () => {
      if (failure === "network") throw new Error("Connection lost");
      return failure === "HTTP" ? { ok: false } : { ok: true, json: async () => { throw new Error("Bad JSON"); } };
    };
    f.context.els = { dashboardReloadSessionsButton: {} };
    f.context.onClickWithProgress = (_, handler) => { f.context.reload = handler; };
    const start = appSource.indexOf("  onClickWithProgress(els.dashboardReloadSessionsButton,");
    const end = appSource.indexOf("  els.sessionPageButton.addEventListener(", start);
    assert.ok(start !== -1 && end > start);
    vm.runInContext(appSource.slice(start, end), f.context);
    await f.context.reload();
    assert.equal(f.state.sessions, previous);
    assert.equal(f.errors.length, 1, "failure must reach the visible error handler");
    const latest = [session("fixture-active", true), session("fixture-new")];
    f.context.fetch = async () => response(latest);
    await f.context.reload();
    assert.equal(f.state.sessions, latest);
    assert.equal(f.errors.length, 1);
  });
}

test("a genuinely empty session list remains valid", async () => {
  const f = fixture();
  await f.context.loadSessions();
  assert.equal(f.state.sessions.length, 0);
  assert.equal(f.state.activeSession, null);
});

function dashboardFixture(sessions, selectedSessionId) {
  const state = { sessions, activeSession: sessions.find(s => s.active) || null, selectedSessionId };
  const els = new Proxy({}, { get: (obj, key) => obj[key] ||= { querySelectorAll: () => [] } });
  const context = loadFunctions(["renderDashboard", "sessionFindingCount", "formatSize"], {
    state, els, document: { getElementById: () => null }, getSortedSessions: () => sessions,
    formatCappedCount: value => String(value ?? 0), retainedTransactionsCap() {}, retainedEntriesCap() {},
    formatTimestamp: () => "-", escapeHtml: value => String(value),
  });
  return { state, els, context };
}

test("refreshing away a selected saved session selects the displayed active session", () => {
  const f = dashboardFixture([session("fixture-active", true)], "fixture-removed");
  f.context.renderDashboard();
  assert.equal(f.state.selectedSessionId, "fixture-active", "Open storage must target the session that is displayed");
  assert.equal(f.els.dashboardCurrentSessionPath.textContent, "/fixture/sessions/fixture-active");
});

test("refresh preserves a selected saved session that still exists", () => {
  const f = dashboardFixture([session("fixture-active", true), session("fixture-stored")], "fixture-stored");
  f.context.renderDashboard();
  assert.equal(f.state.selectedSessionId, "fixture-stored");
  assert.equal(f.els.dashboardCurrentSessionPath.textContent, "/fixture/sessions/fixture-stored");
});

test("an empty refreshed list clears an obsolete selection", () => {
  const f = dashboardFixture([], "fixture-removed");
  f.context.renderDashboard();
  assert.equal(f.state.selectedSessionId, null);
  assert.equal(f.els.dashboardCurrentSessionStorage.hidden, true, "no session, so no storage line");
});

// The session in use carries a dot; only the others can be opened or deleted.
test("only the sessions not in use offer Open and Delete", () => {
  const f = dashboardFixture([session("fixture-active", true), session("fixture-stored")], "fixture-active");
  f.context.renderDashboard();
  const [active, stored] = f.els.dashboardSessionsBody.innerHTML.split("</tr>");
  assert.match(active, /class="history-row selected session-active"/);
  assert.doesNotMatch(active, /session-open-button|session-delete-button|>Active</);
  assert.match(stored, /session-open-button[^]*session-delete-button/);
  assert.equal(f.els.dashboardCurrentSessionStorage.hidden, false);
});

// A session is made with the list's +, so the page has no New session of its own.
test("All sessions is one list with its actions in the header", () => {
  const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");
  const shell = html.slice(html.indexOf('id="sessionAllPanel"'), html.indexOf('id="proxyShell"'));
  assert.match(shell, /<h2>Sessions<\/h2>/);
  // Reload stays reachable: the recovery messages tell people to use it.
  assert.match(shell, /<details class="more-menu"[^]*id="dashboardReloadSessionsButton"[^>]*>Reload sessions<\/button>/);
  for (const gone of ["Status", "Requests", "Websockets", "Events", "Fuzzer", "Rules", "Created", "Opened"]) {
    assert.doesNotMatch(shell, new RegExp(`id="dashboardCurrentSession${gone}"`), gone);
  }
});

test("a refreshed dashboard never restores a removed selection from a stale workspace session", () => {
  const f = dashboardFixture([session("fixture-new-active", true)], "fixture-removed");
  // External session reload keeps the old workspace until pending drafts save.
  f.state.activeSession = session("fixture-old-active", true);
  f.context.renderDashboard();
  assert.equal(f.state.selectedSessionId, "fixture-new-active");
  assert.equal(f.els.dashboardCurrentSessionPath.textContent, "/fixture/sessions/fixture-new-active");
  assert.equal(f.state.activeSession.id, "fixture-old-active", "render must not change workspace write ownership");
});

// The mark is the session on screen. Where the proxy listener records is the
// port beside a name, and the two can be different sessions.
test("the dashboard marks the session on screen and names the port where the proxy records", () => {
  const f = dashboardFixture([session("fixture-new-active", true), session("fixture-old-active")], "fixture-old-active");
  f.state.activeSession = session("fixture-old-active");
  f.state.settings = { proxy_addr: "127.0.0.1:8080" };
  f.context.renderDashboard();
  assert.equal(f.state.selectedSessionId, "fixture-old-active");
  const html = f.els.dashboardSessionsBody.innerHTML;
  assert.match(html, /session-active" data-id="fixture-old-active"/);
  assert.doesNotMatch(html, /session-active" data-id="fixture-new-active"/);
  const row = id => html.match(new RegExp(`data-id="${id}">([^]*?)</tr>`))[1];
  assert.match(row("fixture-new-active"), /<span class="session-sidebar-port in-table"[^>]*>:8080<\/span>/);
  assert.doesNotMatch(row("fixture-old-active"), /session-sidebar-port/);
});

// Promise ordering is controlled here; these never call a real API or session action.
function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
const nextTurn = () => new Promise(resolve => setImmediate(resolve));
function raceFixture() {
  const f = fixture();
  f.requests = [];
  f.context.fetch = (path, options) => {
    assert.equal(path, "/api/sessions");
    assert.equal(options, undefined, "list refresh must remain a read");
    const request = deferred();
    f.requests.push(request);
    return request.promise;
  };
  return f;
}

for (const duringParsing of [false, true]) {
  test(`older session list cannot replace newer rows ${duringParsing ? "after delayed JSON" : "after delayed headers"}`, async () => {
    const f = raceFixture(), body = deferred();
    const older = f.context.loadSessions();
    if (duringParsing) {
      f.requests[0].resolve({ ok: true, json: () => body.promise });
      await nextTurn();
    }
    const newer = f.context.loadSessions();
    const latest = [session("fixture-active", true), session("fixture-latest")];
    f.requests[1].resolve(response(latest));
    await newer;
    if (duringParsing) body.resolve([session("fixture-active", true), session("fixture-obsolete")]);
    else f.requests[0].resolve(response([session("fixture-active", true), session("fixture-obsolete")]));
    await older;
    assert.equal(f.state.sessions, latest);
    assert.equal(f.state.activeSession, latest[0]);
    assert.equal(f.rendered.length, 1);
  });
}

for (const failure of ["network", "HTTP", "JSON", "shape"]) {
  test(`superseded session-list ${failure} failure cannot report an obsolete error`, async () => {
    const f = raceFixture(), body = deferred();
    const older = f.context.loadSessions();
    if (failure === "JSON") {
      f.requests[0].resolve({ ok: true, json: () => body.promise });
      await nextTurn();
    }
    const newer = f.context.loadSessions();
    const latest = [session("fixture-active", true), session("fixture-latest")];
    f.requests[1].resolve(response(latest));
    await newer;
    if (failure === "network") f.requests[0].reject(new Error("Old network failure"));
    if (failure === "HTTP") f.requests[0].resolve({ ok: false });
    if (failure === "JSON") body.reject(new Error("Old JSON failure"));
    if (failure === "shape") f.requests[0].resolve(response({ obsolete: true }));
    await assert.doesNotReject(older);
    assert.equal(f.state.sessions, latest);
    assert.equal(f.rendered.length, 1);
  });
}

test("a session-list read still supplies its awaited result while a newer read is pending", async () => {
  const f = raceFixture();
  const older = f.context.loadSessions(), newer = f.context.loadSessions();
  const first = [session("fixture-active", true), session("fixture-first")];
  f.requests[0].resolve(response(first));
  await older;
  assert.equal(f.state.sessions, first);
  const latest = [session("fixture-active", true), session("fixture-latest")];
  f.requests[1].resolve(response(latest));
  await newer;
  assert.equal(f.state.sessions, latest);
  assert.equal(f.rendered.length, 2);
});

test("a failed newer session-list read does not discard a successful older read", async () => {
  const f = raceFixture();
  const older = f.context.loadSessions(), newer = f.context.loadSessions();
  const rejected = assert.rejects(newer, /Newest read unavailable/);
  f.requests[1].reject(new Error("Newest read unavailable"));
  await rejected;
  const first = [session("fixture-active", true), session("fixture-first")];
  f.requests[0].resolve(response(first));
  await older;
  assert.equal(f.state.sessions, first);
  assert.equal(f.rendered.length, 1);
});

test("an obsolete list cannot resurrect rows after a newer empty list", async () => {
  const f = raceFixture();
  const older = f.context.loadSessions(), newer = f.context.loadSessions();
  f.requests[1].resolve(response([]));
  await newer;
  f.requests[0].resolve(response([session("fixture-active", true)]));
  await older;
  assert.equal(f.state.sessions.length, 0);
  assert.equal(f.state.activeSession, null);
  assert.equal(f.rendered.length, 1);
});

// A list without the session on screen means it was deleted, and the window
// then shows another session.
test("a superseded read cannot announce that the session on screen is gone", async () => {
  const f = raceFixture(), left = [];
  f.context.workspaceLoaded = true;
  f.state.viewedSessionId = "fixture-active";
  f.context.showDefaultSessionAfterDelete = async id => { left.push(id); };
  const older = f.context.loadSessions();
  const newer = f.context.loadSessions();
  const latest = [session("fixture-active", true), session("fixture-latest")];
  f.requests[1].resolve(response(latest));
  await newer;
  f.requests[0].resolve(response([session("fixture-obsolete", true)]));
  await older;
  assert.deepEqual(left, []);
  assert.equal(f.state.sessions, latest);
});

test("a list without the session on screen leaves it, also on a rows-only refresh", async () => {
  for (const options of [undefined, { preserveWorkspaceOwner: true }]) {
    const f = raceFixture(), left = [];
    f.context.workspaceLoaded = true;
    f.context.workspaceStateGeneration = 0;
    f.state.viewedSessionId = "fixture-active";
    f.context.showDefaultSessionAfterDelete = async id => { left.push(id); };
    const reading = f.context.loadSessions(options);
    const latest = [session("fixture-other", true)];
    f.requests[0].resolve(response(latest));
    await reading;
    assert.deepEqual(left, ["fixture-active"]);
    assert.equal(f.state.sessions, latest);
    assert.equal(f.state.activeSession.id, "fixture-active", "the reload that follows relabels, not the list");
  }
});

test("the proxy listener moving elsewhere leaves the window on its session", async () => {
  const f = raceFixture();
  f.context.workspaceLoaded = true;
  f.state.activeSession = session("fixture-stored");
  f.state.viewedSessionId = "fixture-stored";
  const reading = f.context.loadSessions();
  const moved = [session("fixture-active"), session("fixture-stored"), session("fixture-new", true)];
  f.requests[0].resolve(response(moved));
  await reading;
  assert.equal(f.state.activeSession, moved[1]);
  assert.equal(f.state.viewedSessionId, "fixture-stored");
});

test("a click on a session is the one the next list read shows", async () => {
  const f = raceFixture();
  f.context.workspaceLoaded = false;
  f.state.viewedSessionId = "fixture-stored";
  const reading = f.context.loadSessions();
  const listed = [session("fixture-active", true), session("fixture-stored")];
  f.requests[0].resolve(response(listed));
  await reading;
  assert.equal(f.state.activeSession, listed[1]);
});

// A click asked for a session that was deleted before the window loaded it.
// The window takes the session the proxy records into, and says why.
test("a session deleted before it loaded gives way to the proxy's session, with a notice", async () => {
  const f = raceFixture(), toasts = [];
  f.context.workspaceLoaded = false;
  f.context.showToast = (...args) => toasts.push(args);
  f.state.viewedSessionId = "fixture-gone";
  const reading = f.context.loadSessions();
  const listed = [session("fixture-active", true), session("fixture-stored")];
  f.requests[0].resolve(response(listed));
  await reading;
  assert.equal(f.state.activeSession, listed[0]);
  assert.equal(f.state.viewedSessionId, "fixture-active");
  assert.equal(toasts.length, 1);
  assert.match(toasts[0][0], /was deleted/);
});

test("errors from leaving a deleted session are not swallowed by a newer list", async () => {
  const f = raceFixture(), change = deferred();
  f.context.workspaceLoaded = true;
  f.state.viewedSessionId = "fixture-active";
  f.context.showDefaultSessionAfterDelete = () => change.promise;
  const first = f.context.loadSessions();
  f.requests[0].resolve(response([session("fixture-new-active", true)]));
  await nextTurn();
  const newer = f.context.loadSessions();
  f.requests[1].resolve(response([session("fixture-active", true)]));
  await newer;
  const rejected = assert.rejects(first, /Fixture transition error/);
  change.reject(new Error("Fixture transition error"));
  await rejected;
});

// The header line was "<name> is stored in <path>"; the selected row and the
// detail below already name the session.
test("the storage line is the selected session's path and Open", () => {
  const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");
  const line = html.match(/<p class="dashboard-storage" id="dashboardCurrentSessionStorage">([^]*?)<\/p>/)[1];
  assert.doesNotMatch(line, /stored in|dashboardCurrentSessionName/);
  assert.match(line, /^<span class="dashboard-storage-path" id="dashboardCurrentSessionPath">Loading…<\/span> <button class="session-path-open-btn" id="dashboardOpenStorageBtn" type="button">Open<\/button>$/);
});

// Double-click a name (or Rename in its menu) edits it in place; Enter or
// leaving the field saves, Escape cancels.
function renameFixture(reply = { ok: true, json: async () => ({}) }) {
  const sessions = [session("fixture-active", true), session("fixture-stored")];
  const state = { sessions, activeSession: sessions[0], selectedSessionId: "fixture-stored", sessionRename: null };
  const requests = [], toasts = [], reloads = [];
  const els = new Proxy({}, { get: (obj, key) => obj[key] ||= { querySelectorAll: () => [], querySelector: () => null } });
  const context = loadFunctions(["renderDashboard", "sessionFindingCount", "formatSize", "startSessionRename",
    "cancelSessionRename", "commitSessionRename", "wireSessionRenameInput", "focusSessionNameButton"], {
    state, els, document: { getElementById: () => null }, getSortedSessions: () => sessions,
    formatCappedCount: value => String(value ?? 0), retainedTransactionsCap() {}, retainedEntriesCap() {},
    formatTimestamp: () => "-", escapeHtml: value => String(value), sessionRenameInput: null,
    fetch: async (url, init) => { requests.push([url, init]); return reply; },
    requireOkResponse: async res => { if (!res.ok) throw new Error("session name cannot contain control characters"); },
    showToast: (message, kind) => toasts.push([message, kind]),
    loadSessions: async () => reloads.push(true),
    console: { error() {} },
  });
  return { state, els, context, requests, toasts, reloads, sessions };
}

test("starting a rename shows the name in a field in place of the row's name", () => {
  const f = renameFixture();
  f.context.startSessionRename("fixture-stored");
  const [, stored] = f.els.dashboardSessionsBody.innerHTML.split("</tr>");
  assert.match(stored, /<input class="session-name-input" type="text" value="Session fixture-stored" aria-label="Rename session Session fixture-stored"/);
  assert.doesNotMatch(stored, /session-select-button/);
  f.state.sessionRename.draft = "Typed so far";
  f.context.renderDashboard();
  assert.match(f.els.dashboardSessionsBody.innerHTML, /value="Typed so far"/, "a redraw keeps what was typed");
});

test("Enter saves a changed name with PATCH and reloads the session list", async () => {
  const f = renameFixture();
  f.context.startSessionRename("fixture-stored");
  f.state.sessionRename.draft = "  Checkout API  ";
  await f.context.commitSessionRename();
  assert.deepEqual(f.requests.map(([url, init]) => [url, init.method, init.body]),
    [["/api/sessions/fixture-stored", "PATCH", JSON.stringify({ name: "Checkout API" })]]);
  assert.equal(f.sessions[1].name, "Checkout API");
  assert.equal(f.state.sessionRename, null);
  assert.equal(f.reloads.length, 1);
});

test("an unchanged or blank name closes the field without a request", async () => {
  for (const draft of ["Session fixture-stored", "   "]) {
    const f = renameFixture();
    f.context.startSessionRename("fixture-stored");
    f.state.sessionRename.draft = draft;
    await f.context.commitSessionRename();
    assert.equal(f.requests.length, 0, JSON.stringify(draft));
    assert.equal(f.state.sessionRename, null);
  }
});

test("a refused name keeps the field and its text, and says why", async () => {
  const f = renameFixture({ ok: false });
  f.context.startSessionRename("fixture-stored");
  f.state.sessionRename.draft = "Bad\u0007name";
  await f.context.commitSessionRename();
  assert.deepEqual(f.toasts, [["session name cannot contain control characters", "error"]]);
  assert.equal(f.state.sessionRename.draft, "Bad\u0007name");
  assert.equal(f.state.sessionRename.pending, false);
  assert.equal(f.sessions[1].name, "Session fixture-stored");
  assert.equal(f.reloads.length, 0);
});

test("Escape puts the name back", () => {
  const f = renameFixture();
  f.context.startSessionRename("fixture-stored");
  f.state.sessionRename.draft = "Not this";
  f.context.cancelSessionRename();
  assert.equal(f.state.sessionRename, null);
  assert.match(f.els.dashboardSessionsBody.innerHTML, /session-select-button[^>]*>Session fixture-stored</);
});

test("rename locks the submitted field, follows a refreshed list and respects moved focus", async () => {
  const f = renameFixture();
  let resolve;
  f.context.fetch = () => new Promise(done => { resolve = done; });
  f.context.startSessionRename("fixture-stored");
  f.state.sessionRename.draft = "Saved";
  const input = f.context.sessionRenameInput = {};
  f.context.document.activeElement = input;
  f.context.focusSessionNameButton = assert.fail;
  const save = f.context.commitSessionRename({ refocus: true });
  assert.equal(input.readOnly, true);
  f.state.sessions = f.sessions.map(entry => ({ ...entry }));
  f.context.document.activeElement = {};
  resolve({ ok: true });
  await save;
  assert.equal(f.state.sessions[1].name, "Saved");
  assert.equal(f.state.sessionRename, null);
});

test("a refused rename unlocks the replacement input for retry", async () => {
  const f = renameFixture({ ok: false });
  f.context.startSessionRename("fixture-stored");
  f.state.sessionRename.draft = "Retry";
  const save = f.context.commitSessionRename({ refocus: true });
  const input = { addEventListener() {}, focus() {}, select() {} };
  f.context.wireSessionRenameInput(null, { querySelector: () => input });
  assert.equal(input.readOnly, true);
  await save;
  assert.equal(input.readOnly, false);
  assert.equal(f.state.sessionRename.draft, "Retry");
});
