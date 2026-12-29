// A fake DOM and a local fetch stub only; nothing is sent.
// Settings saved the whole form, so a setting another client changed after the
// form was filled (sniper-cli turning intercept on, an agent's scope edit) was
// put back by a save of something else.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
for (const [id, expected] of [
  ["oastPayloadText", { id: "oastPayloadText", type: "text", autocomplete: "off",
    placeholder: "Generate or paste a payload domain", spellcheck: "false", "aria-label": "OAST payload" }],
  ["proxySettingOastToken", { id: "proxySettingOastToken", type: "password", autocomplete: "off", spellcheck: "false",
    placeholder: "Optional", "aria-label": "OAST token" }],
]) test(`${id} retains its explicit name, input policy and empty default`, () => {
  const matches = [...html.matchAll(new RegExp(`<input\\b([^>]*\\bid="${id}"[^>]*)/>`, "g"))];
  assert.equal(matches.length, 1);
  const attrs = Object.fromEntries([...matches[0][1].matchAll(/([^\s=]+)(?:="([^"]*)")?/g)]
    .map(([, name, value]) => [name, value ?? ""]));
  assert.deepEqual(attrs, expected);
});

function fixture() {
  const elements = new Map();
  const element = (id) => {
    if (!elements.has(id)) {
      let value = "";
      elements.set(id, {
        id, checked: false, textContent: "", placeholder: "", disabled: false, style: {}, handlers: new Map(),
        addEventListener(type, handler) { this.handlers.set(type, handler); },
        classList: { add() {}, remove() {}, toggle() {}, contains: () => false },
        // A form field keeps its value as text, as the DOM does.
        get value() { return value; },
        set value(next) { value = String(next ?? ""); },
      });
    }
    return elements.get(id);
  };
  const els = new Proxy({}, { get: (_, key) => element(String(key)) });
  const state = {
    activeSession: { id: "s-1" },
    settings: {
      startup: { proxy_bind_host: "127.0.0.1", proxy_port: 8080, proxy_addr: "127.0.0.1:8080" },
      proxy_addr: "127.0.0.1:8080", ui_addr: "127.0.0.1:8081", body_preview_bytes: 1024, data_dir: "/data",
      certificate: { special_host_https: "https://sniper", common_name: "Sniper", expires_at: "2030-01-01T00:00:00Z" },
    },
    runtime: {
      intercept_enabled: false, websocket_capture_enabled: false, upstream_insecure: true,
      upstream_proxy: { enabled: false, url: "", username: "", password: "" },
      scope_patterns: ["app.example.com"], passthrough_hosts: [], upstream_bypass_hosts: [],
      oast_enabled: false, oast_provider: "custom", oast_server_url: "", oast_polling_interval_secs: 5,
    },
  };
  const posts = [];
  const document = { getElementById: element, activeElement: null };
  const c = loadFunctions([
    "renderProxySettings", "renderOastSettingsControls", "proxySettingsFromRuntime", "saveProxySettings",
    "syncCaptureSettingsForm", "proxySettingsDirty", "proxySettingsFormValues",
    "postRuntimeSettings", "currentSessionId", "strictIntegerInRange", "isValidIpLiteral",
    "normalizeIpLiteralForSettings", "validateOastServerUrlForSettings",
    "putChangesOnTopOfStored", "listOnTopOfStored", "requireOkResponse",
  ], {
    sessionQueryPath: (url) => url,
    state, els, document,
    localStorage: { getItem: () => null }, OAST_TOKEN_REDACTION: "********",
    renderUpstreamPeerSettings() {}, renderHistoryRetentionSettings() {}, formatSize: String, formatTimestamp: String,
    expectedActiveSessionIdForWrite: (id) => id, renderInterceptStatus() {}, invalidateVisibleEntriesCache() {},
    scheduleRefresh() {}, loadSettings: async () => {}, URL,
    fetch: async (url, init) => {
      if (!init) return { ok: true, json: async () => structuredClone(state.runtime) };
      const body = JSON.parse(init.body);
      posts.push({ url, body });
      return { ok: true, json: async () => ({ ...state.runtime, ...body }) };
    },
  });
  return { c, state, element, document, posts };
}

// Only initialized local token editing and an explicitly invoked, stubbed
// runtime save. No startup request, service or real credential is permitted.
function tokenFixture(configured = true) {
  const f = fixture();
  f.state.runtime.oast_token = configured ? "********" : "";
  f.state.oastTokenClearPending = false;
  f.c.fetch = async (url, init) => {
    assert.equal(url, "/api/runtime"); assert.equal(init.method, "POST");
    const body = JSON.parse(init.body); f.posts.push({ url, body });
    const reply = { ...f.state.runtime, ...body };
    if (reply.oast_token) reply.oast_token = "********";
    return { ok: true, json: async () => reply };
  };
  f.c.renderProxySettings();
  const start = appSource.indexOf("  if (els.proxySettingOastClearToken) {", appSource.indexOf("  // OAST\n"));
  const end = appSource.indexOf("  if (els.oastGenerateButton) {", start);
  assert.ok(start > 0 && end > start);
  vm.runInContext(appSource.slice(start, end), f.c);
  f.token = f.element("proxySettingOastToken");
  f.input = value => { f.document.activeElement = f.token; f.token.value = value; f.token.handlers.get("input")(); };
  f.clear = () => f.element("proxySettingOastClearToken").handlers.get("click")();
  return f;
}

for (const configured of [false, true]) test(`OAST token ${configured ? "configured" : "empty"} display stays blank without any request`, () => {
  const f = tokenFixture(configured);
  assert.equal(f.token.value, "");
  assert.equal(f.token.placeholder, configured ? "Token configured; leave blank to keep it" : "Optional token");
  assert.equal(f.element("proxySettingOastClearToken").disabled, !configured);
  assert.equal(f.posts.length, 0);
});

test("OAST token edit and focused redraw preserve the draft without saving until explicit action", async () => {
  const f = tokenFixture(); f.input("  SYNTHETIC-NOT-A-TOKEN  ");
  f.token.selectionStart = 2; f.token.selectionEnd = 8;
  f.c.renderOastSettingsControls({ hydrateValues: true });
  assert.equal(f.element("proxySettingOastToken"), f.token);
  assert.equal(f.token.value, "  SYNTHETIC-NOT-A-TOKEN  ");
  assert.equal(f.token.selectionStart, 2); assert.equal(f.token.selectionEnd, 8);
  assert.equal(f.state.oastTokenClearPending, false); assert.equal(f.posts.length, 0);
  await f.c.saveProxySettings();
  assert.equal(f.posts.length, 1); assert.equal(f.posts[0].body.oast_token, "SYNTHETIC-NOT-A-TOKEN");
  assert.deepEqual(Object.keys(f.posts[0].body).sort(), ["expected_active_session_id", "oast_token", "session_id"]);
  assert.equal(f.token.value, ""); assert.equal(f.state.runtime.oast_token, "********");
});

test("OAST token Clear is local until explicit save and then sends only the existing empty-token intent", async () => {
  const f = tokenFixture(); f.input("SYNTHETIC-NOT-A-TOKEN"); f.clear();
  assert.equal(f.token.value, ""); assert.equal(f.state.oastTokenClearPending, true); assert.equal(f.posts.length, 0);
  await f.c.saveProxySettings();
  assert.equal(f.posts.length, 1); assert.equal(f.posts[0].body.oast_token, "");
  assert.equal(f.state.oastTokenClearPending, false); assert.equal(f.token.value, "");
});

test("new OAST token input cancels pending clear without saving or exposing a stored value", async () => {
  const f = tokenFixture(); f.clear(); f.input("SYNTHETIC-NOT-A-TOKEN");
  assert.equal(f.state.oastTokenClearPending, false); assert.equal(f.token.value, "SYNTHETIC-NOT-A-TOKEN");
  assert.equal(f.posts.length, 0);
  await f.c.saveProxySettings();
  assert.equal(f.posts.length, 1); assert.equal(f.posts[0].body.oast_token, "SYNTHETIC-NOT-A-TOKEN");
  assert.equal(f.token.value, "");
});

for (const value of ["", "********"]) test(`OAST token ${value ? "redaction marker" : "blank entry"} does not overwrite the configured token`, async () => {
  const f = tokenFixture(); f.input(value);
  assert.equal(f.posts.length, 0);
  await f.c.saveProxySettings();
  assert.equal(f.posts.length, 1); assert.equal(Object.hasOwn(f.posts[0].body, "oast_token"), false);
  assert.equal(f.state.runtime.oast_token, "********");
});

test("OAST provider display keeps its existing token-field visibility without sending anything", () => {
  const f = tokenFixture();
  for (const provider of ["boast", "interactsh", "custom"]) {
    f.element("proxySettingOastProvider").value = provider;
    f.c.renderOastSettingsControls();
    assert.equal(f.element("oastTokenField").style.display, provider === "boast" ? "none" : "");
  }
  assert.equal(f.posts.length, 0);
});

test("saving Settings sends the fields changed in the form, not settings changed elsewhere", async () => {
  const f = fixture();
  f.c.renderProxySettings();
  // The operator turns WebSocket capture on and saves, while sniper-cli had
  // turned intercept on and an agent had added a scope pattern.
  f.element("proxySettingWebsocketCapture").checked = true;
  await f.c.saveProxySettings();
  assert.equal(f.posts.length, 1);
  const sent = f.posts[0].body;
  assert.equal(sent.websocket_capture_enabled, true);
  for (const untouched of ["intercept_enabled", "scope_patterns", "upstream_proxy", "upstream_insecure", "oast_enabled"]) {
    assert.equal(Object.hasOwn(sent, untouched), false, `${untouched} was sent: ${JSON.stringify(sent)}`);
  }
  assert.equal(sent.session_id, "s-1");
});

test("a field typed in Settings is sent even when the form was redrawn under it", async () => {
  const f = fixture();
  f.c.renderProxySettings();
  const passed = f.element("proxySettingPassthroughHosts");
  passed.value = "app.example.com\napi.example.com";
  // A runtime refresh redraws the form while the field is still in use.
  f.document.activeElement = passed;
  f.c.renderProxySettings();
  f.element("proxyChainUrl").value = "http://proxy.example.com:3128";
  f.element("proxyChainEnabled").checked = true;
  await f.c.saveProxySettings();
  const sent = f.posts[0].body;
  assert.deepEqual(sent.passthrough_hosts, ["app.example.com", "api.example.com"]);
  assert.deepEqual(sent.upstream_proxy, { enabled: true, url: "http://proxy.example.com:3128", username: "", password: "" });
});

// The rows of Connect elsewhere are one field of the form: they come from the
// saved list, stay as they were typed, and go out whole and in their order.
test("the list of Connect elsewhere is drawn, kept while it is typed and saved as it stands", async () => {
  const f = fixture();
  f.c.escapeHtml = String;
  const rows = f.element("connectElsewhereRows");
  // As the page parses what it is given.
  let html = "";
  Object.defineProperty(rows, "innerHTML", { get: () => html, set(next) {
    html = next;
    rows.children = next.split("<div ").slice(1).map((row) => {
      const inputs = [...row.matchAll(/<input value="([^"]*)"/g)].map(([, value]) => ({ value }));
      return { querySelectorAll: () => inputs };
    });
  } });
  const saved = [{ host: "app.example.com", server: "192.0.2.10" }, { host: "*.example.com", server: "staging.example.com:8443" }];
  f.state.runtime.connect_elsewhere = saved;
  f.c.renderProxySettings();
  assert.equal(rows.children.length, 2);
  assert.equal(f.c.proxySettingsDirty(), false, "a list as it is saved is no change");

  const [server] = rows.children[0].querySelectorAll().slice(1);
  server.value = " 192.0.2.20 ";
  rows.children.push({ querySelectorAll: () => [{ value: "" }, { value: " " }] });
  vm.runInContext("readConnectElsewhere()", f.c);
  f.c.renderProxySettings();
  assert.equal(server.value, " 192.0.2.20 ", "a redraw leaves what is typed");
  assert.equal(rows.children.length, 3, "and a row that is still blank");
  await f.c.saveProxySettings();
  const sent = f.posts[0].body;
  assert.deepEqual(sent.connect_elsewhere, [{ host: "app.example.com", server: "192.0.2.20" }, saved[1]]);
  assert.equal(Object.hasOwn(sent, "upstream_proxy"), false);
});

// The first row has nowhere to go: its button is hidden and takes no focus.
test("a row that is moved up keeps the focus, at the top in its Host", () => {
  const { changeConnectElsewhereRow } = loadFunctions(["changeConnectElsewhereRow"], {
    els: {}, readConnectElsewhere() {}, syncCaptureSettingsForm() {},
  });
  let rows, focused;
  rows = ["a", "b", "c"].map((name) => {
    const row = {
      get previousElementSibling() { return rows[rows.indexOf(row) - 1]; },
      before(moved) { rows = rows.filter((other) => other !== moved); rows.splice(rows.indexOf(row), 0, moved); },
      querySelector: () => ({ focus() { focused = `Host of ${name}`; } }),
    };
    row.name = name;
    row.up = { dataset: { elsewhereUp: "" }, closest: (selector) => (selector === "button" ? row.up : row),
      focus() { if (row.previousElementSibling) focused = `Move up of ${name}`; } };
    return row;
  });
  const press = (row) => { focused = null; changeConnectElsewhereRow({ target: row.up }); return [rows.map(({ name }) => name).join(""), focused]; };
  const last = rows[2];
  assert.deepEqual(press(last), ["acb", "Move up of c"]);
  assert.deepEqual(press(last), ["cab", "Host of c"]);
});

// Both have a screen of their own, and a second editor here could put back
// what was changed there.
test("Scope and the Intercept switch are not in this form, and a save does not send them", async () => {
  assert.doesNotMatch(html, /id="proxySetting(Intercept|ScopePatterns)"|data-settings-jump="captureSettingsScope"/);
  const f = fixture(); f.state.runtime.intercept_enabled = true;
  f.c.renderProxySettings();
  f.element("proxySettingWebsocketCapture").checked = true;
  await f.c.saveProxySettings();
  assert.deepEqual(Object.keys(f.posts[0].body).sort(), ["expected_active_session_id", "session_id", "websocket_capture_enabled"]);
});

// Save and Revert appear only while there is something to save, and go away
// when a change is put back by hand.
test("Save and Revert show only while the form differs from what was loaded", () => {
  const f = fixture();
  let hidden = true;
  f.element("proxySettingsSaveBar").classList = { toggle(name, value) { if (name === "hidden") hidden = value; } };
  f.c.renderProxySettings();
  assert.equal(hidden, true, "a freshly loaded form has nothing to save");
  f.element("proxySettingWebsocketCapture").checked = true; f.c.syncCaptureSettingsForm();
  assert.equal(hidden, false);
  f.element("proxySettingWebsocketCapture").checked = false; f.c.syncCaptureSettingsForm();
  assert.equal(hidden, true, "putting a change back leaves nothing to save");
  f.element("proxySettingPassthroughHosts").value = "\n  \n"; f.c.syncCaptureSettingsForm();
  assert.equal(hidden, true, "blank lines are not a change, as Save reads them");
  f.element("proxySettingPort").value = "8081"; f.c.syncCaptureSettingsForm();
  assert.equal(hidden, false, "a new listener port is a change");
  f.element("proxySettingPort").value = "8080"; f.state.oastTokenClearPending = true; f.c.syncCaptureSettingsForm();
  assert.equal(hidden, false, "clearing the OAST token is a change");
  assert.equal(f.posts.length, 0, "showing the bar saves nothing");
});

// The indicator, the sidebar and the session page print the main listener's
// port. A rebind changed the address in memory and redrew none of them, and a
// listener that had failed to bind stayed "Offline" on its new port.
test("a rebind redraws what prints the proxy's port, with the listener up", async () => {
  const f = fixture();
  f.state.settings.proxy_online = false;
  const drawn = [];
  f.c.renderSessionFeed = () => drawn.push([f.state.settings.proxy_addr, f.state.settings.proxy_online]);
  f.c.renderProxySettings();
  f.element("proxySettingPort").value = "8090";
  f.c.fetch = async (url, init) => {
    const body = JSON.parse(init.body);
    f.posts.push({ url, body });
    if (url !== "/api/startup-settings") return { ok: true, json: async () => ({ ...f.state.runtime, ...body }) };
    return { ok: true, json: async () => ({
      proxy_bind_host: "127.0.0.1", proxy_port: 8090, proxy_addr: "127.0.0.1:8090",
      active_proxy_addr: "127.0.0.1:8090", rebound: true,
    }) };
  };
  await f.c.saveProxySettings();
  assert.equal(f.posts[0].url, "/api/startup-settings");
  assert.deepEqual(drawn, [["127.0.0.1:8090", true]]);
});

// The production loader and Save over a server that keeps what it accepts and
// refuses an upstream proxy with credentials in its address.
function serverFixture() {
  const f = fixture();
  const REFUSED = "Proxy address must be http://host:port; enter credentials separately";
  const server = { ...f.state.settings, runtime: { ...f.state.runtime, oast_token: "********" }, active_session: { id: "s-1" }, proxy_online: true };
  const other = loadFunctions(["loadSettings", "_applySettings", "renderProxySettings", "renderOastSettingsControls", "proxySettingsFromRuntime",
    "saveProxySettings", "syncCaptureSettingsForm", "proxySettingsDirty", "proxySettingsFormValues", "postRuntimeSettings", "currentSessionId",
    "strictIntegerInRange", "isValidIpLiteral", "normalizeIpLiteralForSettings", "validateOastServerUrlForSettings",
    "putChangesOnTopOfStored", "listOnTopOfStored", "requireOkResponse"], {
    ...Object.fromEntries(["renderUpstreamPeerSettings", "renderHistoryRetentionSettings", "renderInterceptStatus", "invalidateVisibleEntriesCache",
      "scheduleRefresh", "syncHttpCapturePill", "updateProxyStatusIndicator", "updateRemoteUiIndicator", "renderDashboard", "renderSessionFeed",
      "resetFindingsUiState"].map(name => [name, () => {}])),
    state: f.state, els: f.c.els, document: f.document, localStorage: { getItem: () => null }, OAST_TOKEN_REDACTION: "********",
    formatSize: String, formatTimestamp: String, escapeHtml: String, expectedActiveSessionIdForWrite: (id) => id,
    sessionQueryPath: (path) => path, URL, WorkspaceSessionMismatchError: class extends Error {},
    fetch: async (url, init) => {
      if (!init) return { ok: true, json: async () => structuredClone(url === "/api/runtime" ? server.runtime : server) };
      const body = JSON.parse(init.body);
      f.posts.push({ url, body });
      if (url === "/api/startup-settings") {
        const { proxy_bind_host, proxy_port } = body, proxy_addr = `${proxy_bind_host}:${proxy_port}`;
        server.startup = { proxy_bind_host, proxy_port, proxy_addr, active_proxy_addr: proxy_addr, rebound: true };
        return { ok: true, json: async () => structuredClone(server.startup) };
      }
      if (body.upstream_proxy?.url.includes("@")) return { ok: false, text: async () => REFUSED };
      const { session_id, expected_active_session_id, ...changes } = body;
      if ("oast_token" in changes) changes.oast_token &&= "********";
      await f.saving?.();
      Object.assign(server.runtime, changes);
      return { ok: true, json: async () => structuredClone(server.runtime) };
    },
  });
  Object.assign(f, { c: other, server, REFUSED });
  f.value = (id) => f.element(id).value;
  const start = appSource.indexOf("  onClickWithProgress(els.reloadProxySettingsButton");
  other.onClickWithProgress = (_button, action) => { f.revert = action; };
  vm.runInContext(appSource.slice(start, appSource.indexOf("  const captureSettings =", start)), other);
  return f;
}

test("a refused save keeps everything that was typed", async () => {
  const f = serverFixture(); await f.c.loadSettings();
  f.element("proxySettingPassthroughHosts").value = "pinned.example.com\n";
  f.element("proxyChainEnabled").checked = true;
  f.element("proxyChainUrl").value = "http://user:pass@proxy.example.com:3128";
  f.element("proxySettingOastInterval").value = "9";
  f.state.oastTokenClearPending = true;
  await assert.rejects(f.c.saveProxySettings(), { message: f.REFUSED });
  assert.equal(f.value("proxySettingPassthroughHosts"), "pinned.example.com\n");
  assert.equal(f.element("proxyChainEnabled").checked, true);
  assert.equal(f.value("proxyChainUrl"), "http://user:pass@proxy.example.com:3128");
  assert.equal(f.value("proxySettingOastInterval"), "9");
  assert.equal(f.state.oastTokenClearPending, true, "Clear is a change as well");
  assert.equal(f.c.proxySettingsDirty(), true, "Save and Revert stay");
  // Corrected and saved, the form shows what the server keeps.
  f.element("proxyChainUrl").value = "http://proxy.example.com:3128";
  await f.c.saveProxySettings();
  assert.equal(f.value("proxySettingPassthroughHosts"), "pinned.example.com");
  assert.deepEqual(f.server.runtime.passthrough_hosts, ["pinned.example.com"]);
  assert.equal(f.server.runtime.oast_token, "");
  assert.equal(f.c.proxySettingsDirty(), false);
});

test("a save that is refused in part says which part was saved", async () => {
  const f = serverFixture(); await f.c.loadSettings();
  f.element("proxySettingPort").value = "8090";
  f.element("proxyChainUrl").value = "http://user:pass@proxy.example.com:3128";
  await assert.rejects(f.c.saveProxySettings(), (error) => {
    assert.match(error.message, /listen address was saved/);
    assert.ok(error.message.endsWith(f.REFUSED), error.message);
    return true;
  });
  assert.equal(f.value("proxySettingPort"), "8090");
  assert.equal(f.value("proxyChainUrl"), "http://user:pass@proxy.example.com:3128");
  f.element("proxyChainUrl").value = "";
  assert.equal(f.c.proxySettingsDirty(), false, "the saved address is no longer a change");
  // It is saved once: a later change elsewhere is shown, not put back.
  f.server.startup = { ...f.server.startup, proxy_port: 9000 };
  await f.c.loadSettings();
  assert.equal(f.value("proxySettingPort"), "9000");
});

test("a new read of the settings keeps what was typed and shows what others changed", async () => {
  const f = serverFixture(); await f.c.loadSettings();
  f.element("proxySettingPassthroughHosts").value = "typed.example.com";
  f.element("proxySettingUpstreamInsecure").checked = false;
  Object.assign(f.server.runtime, { websocket_capture_enabled: true, passthrough_hosts: ["other.example.com"], upstream_bypass_hosts: ["agent.example.com"] });
  await f.c.loadSettings();
  assert.equal(f.value("proxySettingPassthroughHosts"), "typed.example.com");
  assert.equal(f.element("proxySettingUpstreamInsecure").checked, false);
  assert.equal(f.element("proxySettingWebsocketCapture").checked, true);
  assert.equal(f.value("proxyChainBypassHosts"), "agent.example.com");
  await f.c.saveProxySettings();
  const { session_id, expected_active_session_id, ...sent } = f.posts[0].body;
  assert.deepEqual(sent, { upstream_insecure: false, passthrough_hosts: ["typed.example.com", "other.example.com"] });
});

// `sniper-cli` adds to a list while the screen is open. The form was filled
// before that, and its Save put back the old list with one more entry.
test("a save changes a list that another client changed, and does not put the old one back", async () => {
  const f = serverFixture();
  const to = (host, server = "192.0.2.10") => ({ host, server });
  f.server.runtime.connect_elsewhere = [to("one.example.com"), to("two.example.com"), to("*.example.com")];
  f.server.runtime.passthrough_hosts = ["one.example.com"];
  f.server.runtime.upstream_bypass_hosts = ["one.example.com", "two.example.com"];
  Object.assign(f.element("connectElsewhereRows"), { children: [] });
  await f.c.loadSettings();
  const elsewhere = f.element("connectElsewhere");
  // Here: the first goes to another server, the second goes away, one is added.
  elsewhere.value = JSON.stringify([to("one.example.com", "192.0.2.20"), to("*.example.com"), to("mine.example.org")]);
  f.element("proxySettingPassthroughHosts").value = "one.example.com\nmine.example.com";
  f.element("proxyChainBypassHosts").value = "two.example.com";
  f.element("proxyChainEnabled").checked = true;
  // There: two are added, one of them above the pattern that would take it.
  Object.assign(f.server.runtime, {
    connect_elsewhere: [to("one.example.com"), to("two.example.com"), to("cli.example.com"), to("*.example.com"), to("cli.example.org")],
    passthrough_hosts: ["one.example.com", "cli.example.com"],
    upstream_bypass_hosts: ["one.example.com", "two.example.com", "cli.example.com"],
    upstream_proxy: { enabled: false, url: "http://proxy.example.com:3128", username: "cli", password: "********" },
  });
  await f.c.saveProxySettings();
  assert.deepEqual(f.server.runtime.connect_elsewhere, [to("one.example.com", "192.0.2.20"), to("cli.example.com"), to("*.example.com"),
    to("mine.example.org"), to("cli.example.org")]);
  assert.deepEqual(f.server.runtime.passthrough_hosts, ["one.example.com", "mine.example.com", "cli.example.com"]);
  assert.deepEqual(f.server.runtime.upstream_bypass_hosts, ["two.example.com", "cli.example.com"]);
  assert.deepEqual(f.server.runtime.upstream_proxy, { enabled: true, url: "http://proxy.example.com:3128", username: "cli", password: "********" });
  assert.equal(f.value("proxySettingPassthroughHosts"), "one.example.com\nmine.example.com\ncli.example.com", "the form shows what is stored");
  assert.equal(f.c.proxySettingsDirty(), false);
});

test("Revert drops what was typed, and typing during a save is not part of it", async () => {
  const f = serverFixture(); await f.c.loadSettings();
  f.element("proxyChainBypassHosts").value = "typed.example.com"; f.element("proxySettingPort").value = "8090";
  await f.revert();
  assert.equal(f.value("proxyChainBypassHosts"), ""); assert.equal(f.value("proxySettingPort"), "8080");
  assert.equal(f.c.proxySettingsDirty(), false);
  f.element("proxyChainBypassHosts").value = "saved.example.com";
  f.saving = () => { f.element("proxySettingPassthroughHosts").value = "later.example.com"; };
  await f.c.saveProxySettings();
  assert.deepEqual(f.server.runtime.upstream_bypass_hosts, ["saved.example.com"]);
  assert.equal(f.value("proxySettingPassthroughHosts"), "later.example.com");
  assert.equal(f.c.proxySettingsDirty(), true);
});

// They were thrown away without a word when the window showed another session.
test("settings that were not saved are unsaved on the way back to their session, and in no other", () => {
  const f = fixture();
  f.c.unsavedEdits = new Map(); f.c.sessionSearches = new Map();
  for (const name of ["currentUnsavedEdits", "keepUnsavedEdits", "restoreUnsavedEdits"]) vm.runInContext(appSource.match(new RegExp(`^function ${name}\\([^]*?^}`, "m"))[0], f.c);
  const show = (id) => {
    f.c.keepUnsavedEdits();
    f.state.proxySettingsFilled = null; // As the reset does.
    f.state.activeSession = { id };
    f.c.renderProxySettings();
    f.c.restoreUnsavedEdits();
  };
  const hosts = f.element("proxySettingPassthroughHosts");
  f.c.renderProxySettings();
  hosts.value = "pay.example.com";
  show("s-2");
  assert.equal(hosts.value, "");
  assert.equal(f.c.proxySettingsDirty(), false);
  // Another client saved a setting that was not touched here.
  f.state.runtime.upstream_bypass_hosts = ["cdn.example.com"];
  show("s-1");
  assert.equal(hosts.value, "pay.example.com");
  assert.equal(f.element("proxyChainBypassHosts").value, "cdn.example.com");
  assert.equal(f.c.proxySettingsDirty(), true, "Save and Revert are there");
  assert.equal(f.posts.length, 0);
});

// The bar with Save stays behind with the page, so OAST still said "Turn on
// OAST" after its switch was on, and nothing told that it was not saved.
test("the tab of Settings says that something in it is not saved", () => {
  const read = (name) => require("node:fs").readFileSync(require("node:path").join(__dirname, "../web", name), "utf8");
  const page = read("index.html"), styles = read("styles.css");
  assert.match(page, /data-proxy-tab="proxy-settings">Settings <small class="match-replace-unsaved">Unsaved<\/small><\/button>/);
  const rule = styles.match(/\.proxy-shell:not\(:has\(([^{]*)\)\) \.sub-tab \.match-replace-unsaved \{\s*display: none;/);
  assert.ok(rule, "it is hidden while everything is saved");
  const places = rule[1].split(",").map((place) => place.trim().split(":")[0].slice(1));
  assert.deepEqual(places, ["proxySettingsSaveBar", "historyRetentionSave", "upstreamPeerSave"]);
  for (const id of places) assert.match(page, new RegExp(`id="${id}"`));
});
