// The Open browser menu's switch that shares sign-ins with session browsers,
// against a fetch stub; no server and no browser.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

// By default the server keeps what is posted.
const keeps = (_url, init) => ({ ok: true, json: async () => ({ enabled: JSON.parse(init.body).enabled }) });

function menuFixture({ shareSignIns, answer = keeps } = {}) {
  let html = "";
  const element = {
    isConnected: true, setAttribute() {}, querySelector: () => null,
    get innerHTML() { return html; }, set innerHTML(value) { html = value; },
  };
  const menu = { anchor: {}, element, shareSignIns };
  const posts = [];
  const toasts = [];
  const context = loadFunctions(["renderBrowserMenu", "saveShareSignIns"], {
    browserMenu: menu,
    browserMenuRowHtml: () => "",
    closeBrowserMenu() {}, openSniperBrowser: async () => {}, setPreferredBrowser: async () => {},
    requireOkResponse: async (response, message) => { if (!response.ok) throw new Error(message); },
    showToast: (message, kind) => toasts.push({ message, kind }),
    fetch: async (url, init) => {
      posts.push({ url, method: init?.method, body: init?.body });
      return answer(url, init);
    },
  });
  const attributes = {};
  const switchElement = { setAttribute(name, value) { attributes[name] = value; } };
  return {
    menu, element, posts, toasts, attributes,
    render: () => context.renderBrowserMenu([]),
    click: () => element.onclick({
      target: { closest: (selector) => (selector === "[data-share-sign-ins]" ? switchElement : null) },
    }),
  };
}

test("the menu shows saved sharing as a switch, and leaves it out when it could not be read", () => {
  const on = menuFixture({ shareSignIns: true });
  on.render();
  // Two words, like the choices above it; what it does is its tooltip.
  const row = on.element.innerHTML.match(/<label class="browser-menu-option browser-menu-share" title="([^"]*)">\s*Share sign-ins\s*<button class="switch" type="button" role="switch" aria-checked="true" aria-label="Share sign-ins" data-share-sign-ins><\/button>\s*<\/label>/);
  assert.ok(row, "a label and a switch");
  assert.match(row[1], /sign-ins of all of Sniper's browsers/);
  assert.match(row[1], /^Saved/, "unlike the checkboxes, it outlives this opening");
  const unknown = menuFixture({ shareSignIns: null });
  unknown.render();
  assert.doesNotMatch(unknown.element.innerHTML, /data-share-sign-ins/);
});

test("the switch saves the value it turns to, and a re-render keeps it", async () => {
  const f = menuFixture({ shareSignIns: false });
  f.render();
  await f.click();
  assert.deepEqual(f.posts, [{ url: "/api/browser/share-sign-ins", method: "POST", body: JSON.stringify({ enabled: true }) }]);
  assert.equal(f.attributes["aria-checked"], "true");
  f.render(); // "Make default" re-renders the menu.
  assert.match(f.element.innerHTML, /role="switch" aria-checked="true"/);
  assert.deepEqual(f.toasts, []);
});

test("a failed save leaves the switch where it was and says why", async () => {
  const f = menuFixture({ shareSignIns: false, answer: () => ({ ok: false }) });
  f.render();
  await f.click();
  assert.equal(f.attributes["aria-checked"], undefined);
  assert.equal(f.menu.shareSignIns, false);
  assert.equal(f.toasts.length, 1);
  assert.match(f.toasts[0].message, /sign-in/i);
});

test("the saved state reads as a boolean, or as nothing when it cannot be read", async () => {
  const cases = [
    [async () => ({ ok: true, json: async () => ({ enabled: true }) }), true],
    [async () => ({ ok: false }), null],
    [async () => { throw new Error("offline"); }, null],
  ];
  for (const [fetch, expected] of cases) {
    const context = loadFunctions(["fetchShareSignIns"], { fetch });
    assert.equal(await context.fetchShareSignIns(), expected);
  }
});

test("opening the menu reads the switch along with the browser list", async () => {
  let shown;
  const element = { addEventListener() {}, querySelector: () => null };
  const context = loadFunctions(["toggleBrowserMenu"], {
    browserMenu: null,
    closeBrowserMenu: () => false,
    document: { createElement: () => element },
    fetchBrowserCatalog: async () => [],
    fetchShareSignIns: async () => true,
    renderBrowserMenu() { shown = context.browserMenu.shareSignIns; },
  });
  await context.toggleBrowserMenu({ setAttribute() {} });
  assert.equal(shown, true);
});
