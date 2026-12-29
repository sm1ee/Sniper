// OAST status before the payload: synthetic status and runtime only.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

// Callbacks are polled for the session the proxy listener records into.
let feed = "main";
const context = loadFunctions(["oastStatusLine"], { URL, currentSessionId: () => "session-a", sessionFeed: () => ({ kind: feed }) });
// Copied out of the vm realm, so deepEqual compares values, not prototypes.
const oastStatusLine = (...args) => ({ ...context.oastStatusLine(...args) });
const runtime = (extras = {}) => ({ oast_enabled: true, oast_server_url: "https://oast.example.com", ...extras });

// It read "Custom" alone, whether OAST was off, had no server, or was set up.
test("the OAST status says whether it is off, has no server, or which server it uses", () => {
  assert.deepEqual(oastStatusLine({ provider: "custom" }, runtime({ oast_enabled: false })), { text: "Turn on OAST" });
  assert.deepEqual(oastStatusLine({ provider: "custom" }, runtime({ oast_server_url: "  " })), { text: "Custom · No server URL" });
  assert.deepEqual(oastStatusLine({ provider: "custom" }, runtime()), { text: "Custom · oast.example.com" });
  assert.deepEqual(oastStatusLine({ provider: "boast" }, runtime()), { text: "BOAST · Not registered" });
  assert.deepEqual(oastStatusLine({ provider: "interactsh", registered: true, payload_domain: "abc.oast.example.com" }, runtime()),
    { text: "Interactsh · oast.example.com", title: "Registered as abc.oast.example.com" });
  assert.deepEqual(oastStatusLine({ provider: "custom" }, runtime({ oast_server_url: "not a url" })), { text: "Custom · not a url" });
  assert.deepEqual(oastStatusLine({}, null), { text: "Turn on OAST" });
});

// It read "Registered" while every poll failed.
test("the OAST status says why the last poll failed", () => {
  const last_failure = "Polling failed: the server answered 401 Unauthorized";
  assert.deepEqual(oastStatusLine({ provider: "interactsh", registered: true, payload_domain: "abc.oast.example.com", last_failure }, runtime()),
    { text: `Interactsh · ${last_failure}` });
  assert.deepEqual(oastStatusLine({ provider: "custom", last_failure }, runtime({ oast_enabled: false })), { text: "Turn on OAST" });
});

test("the OAST status of a session the proxy does not record into says where callbacks are polled", () => {
  for (const kind of ["port", "none"]) {
    feed = kind;
    assert.deepEqual(oastStatusLine({ provider: "interactsh", registered: true, payload_domain: "abc.oast.example.com" }, runtime()),
      { text: "Polled only in the session the proxy records into" });
    // Off is still what the session is set to.
    assert.deepEqual(oastStatusLine({ provider: "custom" }, runtime({ oast_enabled: false })), { text: "Turn on OAST" });
  }
  feed = "main";
});

// "Turn on OAST" hid itself with its tab: the focus was on nothing, and the
// switch it leads to was one of eight on the page.
test("the way to a section of Settings ends on its first control", () => {
  const steps = [];
  const section = { scrollIntoView: () => steps.push("scroll"), querySelector: () => ({ focus: () => steps.push("focus") }) };
  const page = loadFunctions(["openCaptureSettings"], {
    setActiveProxyTab: (tab) => steps.push(tab), renderProxyPanels: () => steps.push("render"),
    document: { getElementById: (id) => (id === "captureSettingsOast" ? section : null) },
  });
  page.openCaptureSettings("captureSettingsOast");
  assert.deepEqual(steps, ["proxy-settings", "render", "scroll", "focus"]);
  page.openCaptureSettings("gone");
});

// It counted the open tab's list alone, so a callback that came while another
// tab was open, or before a restart, was nowhere to see.
test("the OAST badge counts what the event stream says, whichever tab is open", () => {
  const streams = [];
  let hidden = true;
  let session = "session-a";
  const oastBadge = { textContent: "", classList: { toggle: (_name, on) => { hidden = on; } } };
  const page = loadFunctions(["connectEvents", "updateOastBadge"], {
    eventSource: null, workspaceStateGeneration: 1, targetServiceMapEventStreamReady: () => false,
    currentSessionId: () => session,
    sessionQueryPath: (path) => path,
    state: { oastCallbacks: [] },
    els: { oastBadge },
    EventSource: function () {
      const listeners = {};
      this.addEventListener = (type, listener) => { listeners[type] = listener; };
      this.say = (type, data) => listeners[type]?.({ data });
      streams.push(this);
    },
  });
  page.connectEvents();
  streams[0].say("oast", "3");
  assert.deepEqual([oastBadge.textContent, hidden], ["3", false]);
  streams[0].say("oast", "0");
  assert.deepEqual([oastBadge.textContent, hidden], ["", true]);
  session = "session-b";
  streams[0].say("oast", "7");
  assert.equal(oastBadge.textContent, "", "of a session no longer on screen");
});

test("the divider under a list gives the list its height and keeps room for both", () => {
  const handlers = {}, set = [];
  let move;
  const { bindStackListResizer } = loadFunctions(["bindStackListResizer"], {
    clamp: (value, low, high) => Math.min(high, Math.max(low, value)),
    startDragResize: (_handle, options) => { move = (clientY) => options.onMove({ clientY }); },
  });
  bindStackListResizer({
    parentElement: { getBoundingClientRect: () => ({ height: 600 }),
      style: { setProperty: (...args) => set.push(args), removeProperty: (name) => set.push([name]) } },
    previousElementSibling: { getBoundingClientRect: () => ({ height: 300 }) },
    addEventListener: (type, handler) => { handlers[type] = handler; },
  });
  handlers.mousedown({ clientY: 400, preventDefault() {} });
  for (const y of [450, 0, 2000]) move(y);
  handlers.dblclick();
  assert.deepEqual(set, [["--stack-list-height", "350px"], ["--stack-list-height", "120px"], ["--stack-list-height", "480px"], ["--stack-list-height"]]);
});
