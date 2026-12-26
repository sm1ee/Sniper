// The callback list had the newest at the bottom, headers that did nothing
// and no way to walk it with the keyboard, unlike every other list.
const assert = require("node:assert/strict");
const test = require("node:test");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

// As the server lists them: the one that came last is first.
const callbacks = [
  { id: "c", received_at: "2026-12-23T04:00:01.500Z", protocol: "dns", remote_addr: "192.0.2.9:53", correlation_id: "c" },
  { id: "b", received_at: "2026-12-23T04:00:01.500Z", protocol: "dns", remote_addr: "192.0.2.9:53", correlation_id: "k" },
  { id: "a", received_at: "2026-12-23T04:00:00Z", protocol: "http", remote_addr: "192.0.2.10:9", correlation_id: "k" },
];
const table = (sort) => loadFunctions(["sortedOastCallbacks", "toggleOastSort"], {
  state: { oastCallbacks: callbacks, oastSort: sort }, renderOastCallbacks: () => {},
});
const ids = (c) => Array.from(c.sortedOastCallbacks(), (cb) => cb.id).join("");

test("the newest callback is on top, and of two at one time the later one", () => {
  assert.equal(ids(table({ key: "received_at", direction: "desc" })), "cba");
  assert.match(appSource, /oastSort: \{ key: "received_at", direction: "desc" \}/);
});

test("a header sorts by its column and turns round on a second press", () => {
  const c = table({ key: "received_at", direction: "desc" });
  c.toggleOastSort("remote_addr");
  assert.equal(ids(c), "bca", "192.0.2.9 comes before 192.0.2.10");
  c.toggleOastSort("remote_addr");
  assert.equal(ids(c), "acb");
  c.toggleOastSort("received_at");
  assert.equal(ids(c), "cba", "time starts with the newest");
});

test("the arrow keys walk the list as it is shown, and stop at its ends", () => {
  const picked = [];
  const c = loadFunctions(["clamp", "sortedOastCallbacks", "moveOastSelection"], {
    state: { oastCallbacks: callbacks, oastSort: { key: "received_at", direction: "desc" }, selectedOastId: null },
    selectOastCallback: (id) => { picked.push(id); c.state.selectedOastId = id; },
    els: { oastTableBody: { querySelector: () => null } },
  });
  for (const step of [1, 1, 1, 1, -1]) c.moveOastSelection(step);
  assert.equal(picked.join(""), "cbab");
});

const classes = () => { const set = new Set(); return { contains: (name) => set.has(name), toggle: (name, on) => (on ? set.add(name) : set.delete(name)) }; };
const bar = (over = {}) => {
  const calls = [];
  const field = { value: "", focus: () => calls.push("focus"), select: () => calls.push("select") };
  const els = { oastPayloadText: field, oastMore: { hidden: true, open: true } };
  for (const id of ["oastPayloadBox", "oastGenerateButton", "oastCopyPayloadButton"]) els[id] = { classList: classes() };
  const c = loadFunctions(["renderOastBar", "generateOastPayload", "requestOastPayload"], {
    state: { oastCallbacks: [], runtime: { oast_enabled: true, oast_server_url: "https://oast.example.com" } }, els,
    currentSessionId: () => "session-a", sessionQueryPath: (path) => path,
    fetch: async () => ({ ok: true, json: async () => ({ payload: "abc.oast.example.com" }) }),
    showToast: (text) => calls.push(text), copyTextToClipboard: async (text) => calls.push(`copy ${text}`), ...over,
  });
  const shown = () => ["oastPayloadBox", "oastGenerateButton", "oastCopyPayloadButton"].filter((id) => !els[id].classList.contains("hidden"));
  return { c, els, calls, shown };
};

test("the bar offers what there is to do: nothing but the status with OAST off, Copy and Clear with something to act on", () => {
  const f = bar();
  f.c.renderOastBar();
  assert.deepEqual(f.shown(), ["oastPayloadBox", "oastGenerateButton"]);
  assert.equal(f.els.oastMore.hidden, true);
  f.els.oastPayloadText.value = "abc.oast.example.com";
  f.c.state.oastCallbacks = callbacks;
  f.c.renderOastBar();
  assert.deepEqual(f.shown(), ["oastPayloadBox", "oastGenerateButton", "oastCopyPayloadButton"]);
  assert.equal(f.els.oastMore.hidden, false);
  f.c.state.runtime.oast_enabled = false;
  f.c.renderOastBar();
  assert.deepEqual(f.shown(), []);
  assert.equal(f.els.oastMore.hidden, false, "callbacks of before can still be cleared");
});

test("a new payload is copied at once, or selected where the clipboard refuses", async () => {
  const f = bar();
  await f.c.generateOastPayload();
  assert.equal(f.els.oastPayloadText.value, "abc.oast.example.com");
  assert.deepEqual(f.calls, ["copy abc.oast.example.com", "Copied OAST payload"]);
  const refused = bar({ copyTextToClipboard: async () => { throw new Error("refused"); } });
  await refused.c.generateOastPayload();
  assert.deepEqual(refused.calls, ["focus", "select", "Payload ready"]);
});

// It removed every callback of the session at the first click.
test("Clear callbacks asks first, and not for another session than it named", async () => {
  let session = "session-a", click, asked, cleared = 0;
  const start = appSource.indexOf("  if (els.oastClearButton) {"), end = appSource.indexOf("  els.oastPayloadText?.addEventListener", start);
  const els = { oastClearButton: { addEventListener: (_type, handler) => { click = handler; } } };
  new Function("els", "state", "currentSessionId", "showConfirmDialog", "clearOastCallbacks", "handleOastActionError", appSource.slice(start, end))(
    els, { oastCallbacks: callbacks }, () => session, (message, confirm) => { asked = { message, confirm }; },
    async () => { cleared += 1; }, () => {});
  click();
  assert.equal(asked.message, "Clear 3 callbacks? This cannot be undone.");
  assert.equal(cleared, 0);
  session = "session-b";
  asked.confirm();
  assert.equal(cleared, 0);
  session = "session-a";
  asked.confirm();
  assert.equal(cleared, 1);
});

const detail = (answer) => {
  const els = { oastDetail: {}, oastDetailTitle: {}, oastDetailView: {}, oastSentIn: { replaceChildren() {} }, oastTableBody: { querySelector: () => null } };
  const c = loadFunctions(["selectOastCallback", "loadOastDetail", "showOastDetail", "clearOastDetail", "requireOkResponse"], {
    state: { selectedOastId: null, oastCallbacks: callbacks }, els, currentSessionId: () => "session-a", sessionQueryPath: (path) => path,
    formatTimestamp: () => "Dec 23 at 13:00:00", showOastSentIn: async () => {}, renderOastCallbacks() {},
    readApiErrorMessage: async () => "the callback is gone", handleOastActionError(error) { throw error; }, fetch: answer,
  });
  const shown = () => [els.oastDetail.hidden, els.oastDetailTitle.textContent, els.oastDetailTitle.title, els.oastDetailView.textContent];
  return { c, shown, settle: () => new Promise((done) => setImmediate(done)) };
};
const head = [false, "HTTP from 192.0.2.10:9 · Dec 23 at 13:00:00", "2026-12-23T04:00:00Z"];

test("a callback's details are its data, under who sent it and when, which the row knows at once", async () => {
  const f = detail(async () => ({ ok: true, json: async () => ({ ...callbacks[2], raw_data: "GET / HTTP/1.1" }) }));
  f.c.selectOastCallback("a");
  assert.deepEqual(f.shown(), [...head, ""]);
  await f.settle();
  assert.deepEqual(f.shown(), [...head, "GET / HTTP/1.1"]);
  f.c.clearOastDetail();
  assert.deepEqual(f.shown(), [true, "", "", ""]);
});

test("a callback that cannot be read says so where its data would be", async () => {
  for (const [answer, said] of [[async () => ({ ok: false }), /the callback is gone/], [async () => { throw new Error("The server is not there"); }, /The server is not there/]]) {
    const f = detail(answer);
    f.c.selectOastCallback("a"); await f.settle();
    assert.deepEqual(f.shown().slice(0, 3), head);
    assert.match(f.shown()[3], said);
  }
});

// Who sent the payload was for the reader to find, by a search of History.
const sentIn = async ({ id = "c59e3a0b7d1f4a2e8b6c", hits = [], tabs = [], stale = false } = {}) => {
  const asked = [], opened = [];
  let lines = [];
  const c = loadFunctions(["showOastSentIn"], {
    state: { replayTabs: tabs }, currentSessionId: () => "session-a", URLSearchParams,
    fetch: async (url) => { asked.push(new URL(url, "http://localhost").searchParams); return { ok: true, json: async () => ({ transactions: hits }) }; },
    document: { createElement: () => ({ addEventListener(_type, open) { this.open = open; } }) },
    els: { oastSentIn: { replaceChildren: (...buttons) => { lines = buttons; } } },
    jumpToTransaction: (to) => opened.push(`request ${to}`), openReplayTab: (to) => opened.push(`tab ${to}`),
  });
  await c.showOastSentIn({ correlation_id: id }, () => !stale);
  lines.forEach((line) => line.open());
  return { asked, opened, lines: lines.map((line) => line.textContent) };
};
const hit = (sequence, method, path, ...sides) => ({ id: `r${sequence}`, sequence, method, host: "shop.example.com", path, matches: sides.map((side) => ({ side })) });

test("a callback names the requests that carried its payload, and each opens", async () => {
  const found = await sentIn({ hits: [hit(123, "POST", "/api/import", "request-body"), hit(130, "GET", "/echo", "response-headers"), hit(131, "GET", "/a?u=k", "url", "request-headers")] });
  assert.deepEqual(found.lines, ["Sent in #123 POST /api/import", "Sent in #131 GET /a?u=k"]);
  assert.deepEqual(found.opened, ["request r123", "request r131"]);
  assert.deepEqual([found.asked[0].get("value"), found.asked[0].get("sides"), found.asked[0].get("session_id")], ["c59e3a0b7d1f4a2e8b6c", "url,headers,request-body", "session-a"]);
});

test("a Replay tab still knows what it sent when History does not", async () => {
  const tab = (id, body) => ({ id, responseRecord: { method: "POST", host: "shop.example.com", path: "/api/import", request: { body_preview: body } } });
  const tabs = [tab("one", "{}"), tab("two", '{"url":"http://C59E3A0B7D1F4A2E8B6Cxyz.oast.example.com"}'), { id: "new", responseRecord: null }];
  const found = await sentIn({ tabs });
  assert.deepEqual([found.lines, found.opened], [["Sent in Replay POST /api/import"], ["tab two"]]);
  assert.deepEqual((await sentIn({ tabs, hits: [hit(5, "GET", "/", "url")] })).lines, ["Sent in #5 GET /"]);
});

test("a callback nothing carried says nothing, nor one whose id is a short number, nor one no longer open", async () => {
  assert.deepEqual((await sentIn()).lines, []);
  const short = await sentIn({ id: "42", hits: [hit(1, "GET", "/42", "url")] });
  assert.deepEqual([short.asked.length, short.lines], [0, []]);
  assert.deepEqual((await sentIn({ stale: true, hits: [hit(1, "GET", "/", "url")] })).lines, []);
});
