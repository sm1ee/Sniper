// Settings ▸ Runtime ▸ Browser: the switch that shares sign-ins with session
// browsers, against a fetch stub; no server.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

// By default the server answers with what was posted, or "off" to a read.
const echo = (_url, init) => ({
  ok: true,
  json: async () => ({ enabled: init?.body ? JSON.parse(init.body).enabled : false }),
});

function fixture(answer = echo) {
  const nodes = {};
  const node = (id) => nodes[id] ??= {
    id, textContent: "", attributes: {}, classes: new Set(),
    classList: { toggle(name, on) { if (on) nodes[id].classes.add(name); else nodes[id].classes.delete(name); } },
    setAttribute(name, value) { this.attributes[name] = String(value); },
    getAttribute(name) { return this.attributes[name] ?? null; },
  };
  const calls = [];
  const c = loadFunctions(["loadBrowserShareSignIns", "toggleBrowserShareSignIns", "browserShareSignInsRequest"], {
    document: { getElementById: node },
    requireOkResponse: async (response, message) => { if (!response.ok) throw new Error(message); },
    fetch: async (url, init) => {
      calls.push({ url, method: init?.method || "GET", body: init?.body });
      return answer(url, init);
    },
  });
  return { c, node, calls };
}

test("the switch shows what the server keeps", async () => {
  const f = fixture(() => ({ ok: true, json: async () => ({ enabled: true }) }));
  await f.c.loadBrowserShareSignIns();
  assert.deepEqual(f.calls, [{ url: "/api/browser/share-sign-ins", method: "GET", body: undefined }]);
  assert.equal(f.node("browserShareSignIns").attributes["aria-checked"], "true");
});

test("the switch posts the value it turns to", async () => {
  const f = fixture();
  f.node("browserShareSignIns").setAttribute("aria-checked", "false");
  await f.c.toggleBrowserShareSignIns();
  assert.deepEqual(f.calls.at(-1), { url: "/api/browser/share-sign-ins", method: "POST", body: JSON.stringify({ enabled: true }) });
  assert.equal(f.node("browserShareSignIns").attributes["aria-checked"], "true");
  await f.c.toggleBrowserShareSignIns();
  assert.equal(f.calls.at(-1).body, JSON.stringify({ enabled: false }));
  assert.equal(f.node("browserShareSignIns").attributes["aria-checked"], "false");
});

test("a failed save leaves the switch where it was and says why", async () => {
  const f = fixture(() => ({ ok: false }));
  f.node("browserShareSignIns").setAttribute("aria-checked", "false");
  await f.c.toggleBrowserShareSignIns();
  assert.equal(f.node("browserShareSignIns").attributes["aria-checked"], "false");
  assert.match(f.node("browserSettingsMessage").textContent, /sign-in/i);
  assert.ok(f.node("browserSettingsMessage").classes.has("error"));
});
