// The hosts whose HTTPS was to be read and was not: HTTP history lists no
// tunnels, so an app that refuses the certificate looked like one that is silent.
const assert = require("node:assert/strict");
const vm = require("node:vm");
const test = require("node:test");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const constant = (name) => appSource.match(new RegExp(`^const ${name} = {[^]*?^};`, "m"))[0];
const row = (host, extra = {}) => ({ host, connections: 1, last_at: "2026-10-08T12:00:00Z", reason: "certificate_refused", ...extra });
const answer = (body, ok = true) => ({ ok, json: async () => body });
const settled = () => new Promise((resolve) => setImmediate(resolve));

function fixture(replies) {
  const requests = [], toasts = [], timers = [], listeners = {};
  let session = "one", menu = null, focused = "";
  const button = {
    hidden: true, textContent: "",
    classList: { toggle: (name, on) => { assert.equal(name, "hidden"); button.hidden = on; } },
  };
  const state = { runtime: {}, activeTool: "proxy", activeProxyTab: "http-history" };
  const c = loadFunctions([
    "loadUnreadHosts", "scheduleUnreadHosts", "renderUnreadHosts", "showUnreadHosts", "passHostThrough",
    "sessionQueryPath", "isHttpHistoryVisible", "escapeHtml",
  ], {
    state, unreadHostsTimer: 0,
    els: { historyUnread: button, historyMeta: { focus() { focused = "requests"; } } },
    window: { setTimeout: (run) => timers.push(run) },
    document: {
      createElement: () => (menu = {
        open: true, innerHTML: "", attributes: {},
        setAttribute(name, value) { this.attributes[name] = value; },
        addEventListener: (type, run) => { listeners[type] = run; },
        focus() { focused = "list"; },
      }),
    },
    currentSessionId: () => session,
    expectedActiveSessionIdForWrite: () => null,
    fetch: async (path) => {
      requests.push(path);
      return replies(path);
    },
    postRuntimeSettings: async (path, body) => {
      requests.push([path, JSON.parse(JSON.stringify(body))]);
      return replies(path, body);
    },
    requireOkResponse: async (response, message) => { if (!response.ok) throw new Error(message); },
    formatTimestamp: (value) => `at ${value.slice(11, 16)}`,
    placeMenuAt() {}, closeSessionContextMenu() { if (menu) menu.open = false; },
    renderProxySettings() {}, showToast: (message, kind) => toasts.push([message, kind]),
    console: { error() {} },
  });
  for (const name of ["UNREAD_REASONS", "UNREAD_CAUSES"]) {
    vm.runInContext(`${constant(name)}\nglobalThis.${name} = ${name};`, c);
  }
  const press = async (host) => {
    const pass = { dataset: { host }, disabled: false };
    let stopped = false;
    listeners.click({ target: { closest: () => pass }, stopPropagation() { stopped = true; } });
    assert.ok(stopped, "a click in the list is not one beside it, which closes it");
    for (let turn = 0; turn < 5; turn += 1) await settled();
    return pass;
  };
  return {
    c, state, button, requests, toasts, timers, press,
    get menu() { return menu; }, get focused() { return focused; },
    show(id) { session = id; },
  };
}

test("the button counts the hosts, and is not there without one", async () => {
  let hosts = [row("pay.example.com"), row("api.example.com")];
  const f = fixture(() => answer({ hosts, likely_cause: null }));
  await f.c.loadUnreadHosts();
  assert.deepEqual(f.requests, ["/api/transactions/unread-hosts?session_id=one"]);
  assert.deepEqual([f.button.hidden, f.button.textContent], [false, "2 hosts not read"]);
  hosts = [row("pay.example.com")];
  await f.c.loadUnreadHosts();
  assert.equal(f.button.textContent, "1 host not read");
  hosts = [];
  await f.c.loadUnreadHosts();
  assert.equal(f.button.hidden, true);
});

test("a session shows its own hosts alone, also when an answer is late", async () => {
  const waiting = [];
  const f = fixture(() => new Promise((resolve) => waiting.push(resolve)));
  const first = f.c.loadUnreadHosts();
  waiting[0](answer({ hosts: [row("pay.example.com")], likely_cause: null }));
  await first;
  const late = f.c.loadUnreadHosts();
  f.show("two");
  const second = f.c.loadUnreadHosts();
  assert.equal(f.button.hidden, true, "not the hosts of the session before");
  waiting[2](answer({ hosts: [], likely_cause: null }));
  await second;
  waiting[1](answer({ hosts: [row("pay.example.com")], likely_cause: null }));
  await late;
  assert.equal(f.button.hidden, true);
});

test("traffic reads the list again once for many rows, and only where it is shown", () => {
  const f = fixture(() => answer({ hosts: [], likely_cause: null }));
  f.c.scheduleUnreadHosts();
  f.c.scheduleUnreadHosts();
  assert.equal(f.timers.length, 1);
  f.timers[0]();
  assert.equal(f.requests.length, 1);
  f.state.activeProxyTab = "findings";
  f.c.scheduleUnreadHosts();
  assert.equal(f.timers.length, 1);
});

test("the list says how often, when and why, and what is likely behind it", async () => {
  const f = fixture(() => answer({
    hosts: [
      row("pay.example.com", { connections: 1200 }), row("a.example.com", { reason: "closed" }),
      row("b.example.com", { reason: "silent" }), row("c.example.com", { reason: "no_request" }),
      row('"><img src=x>', { reason: "handshake_failed" }),
    ],
    likely_cause: "pinned",
  }));
  await f.c.loadUnreadHosts();
  f.c.showUnreadHosts(f.button);
  const html = f.menu.innerHTML;
  assert.deepEqual([f.menu.attributes.role, f.menu.attributes["aria-label"]], ["dialog", "Hosts not read"]);
  assert.match(html, /pay\.example\.com[^]*The app refused Sniper(&#39;|&#039;|')s certificate · 1,200 connections · at 12:00/);
  assert.match(html, /The app closed the connection · 1 connection · at 12:00/);
  assert.match(html, /The app sent nothing/);
  assert.match(html, /The app closed the connection before a request/);
  assert.match(html, /The TLS handshake failed/);
  assert.match(html, /likely pins its certificate/);
  assert.equal(html.match(/>Pass through</g).length, 5);
  assert.ok(!html.includes("<img"), "a host is text");
  assert.equal(f.focused, "list", "Enter pressed twice passes nothing through");
});

test("nothing is said of the cause where the server says nothing", async () => {
  const f = fixture(() => answer({ hosts: [row("pay.example.com")], likely_cause: null }));
  await f.c.loadUnreadHosts();
  f.c.showUnreadHosts(f.button);
  assert.doesNotMatch(f.menu.innerHTML, /likely/);
});

test("Pass through adds the host to the list as it is now, and its row goes", async () => {
  let passed = ["old.example.com", "cli.example.com"];
  const f = fixture((path, body) => {
    if (body) passed = body.passthrough_hosts;
    if (path.startsWith("/api/runtime")) return answer({ passthrough_hosts: passed });
    const hosts = [row("pay.example.com:8443"), row("api.example.com")].filter(({ host }) => !passed.includes(host));
    return answer({ hosts, likely_cause: null });
  });
  // sniper-cli has added one since this window read the settings.
  f.state.runtime = { passthrough_hosts: ["old.example.com"] };
  await f.c.loadUnreadHosts();
  f.c.showUnreadHosts(f.button);
  const pressed = await f.press("pay.example.com:8443");
  assert.equal(pressed.disabled, true, "one press is one write");
  assert.deepEqual(f.requests.slice(1), [
    "/api/runtime?session_id=one",
    ["/api/runtime", {
      session_id: "one", expected_active_session_id: null,
      passthrough_hosts: ["old.example.com", "cli.example.com", "pay.example.com:8443"],
    }],
    "/api/transactions/unread-hosts?session_id=one",
  ]);
  assert.deepEqual(f.state.runtime.passthrough_hosts, passed, "Settings shows it");
  assert.doesNotMatch(f.menu.innerHTML, /pay\.example\.com/);
  assert.match(f.menu.innerHTML, /api\.example\.com/);
  assert.deepEqual([f.menu.open, f.focused, f.button.textContent], [true, "list", "1 host not read"]);
  await f.press("api.example.com");
  assert.deepEqual([f.menu.open, f.focused, f.button.hidden], [false, "requests", true]);
});

test("a refused write says so and keeps the row", async () => {
  const f = fixture((path, body) => (body ? answer({}, false)
    : answer(path.startsWith("/api/runtime") ? { passthrough_hosts: [] } : { hosts: [row("pay.example.com")], likely_cause: null })));
  await f.c.loadUnreadHosts();
  f.c.showUnreadHosts(f.button);
  const pressed = await f.press("pay.example.com");
  assert.deepEqual(f.toasts, [["Failed to pass the host through.", "error"]]);
  assert.equal(pressed.disabled, false);
  assert.match(f.menu.innerHTML, /pay\.example\.com/);
});
