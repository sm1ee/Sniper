// The desktop app's web view shows no title, so a button that is only a glyph
// had no name anywhere on the screen.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function fixture() {
  const listeners = {}, shown = [];
  let now = 1000, timers = [], menu = false;
  const root = {
    hidden: true, style: {}, offsetWidth: 80, offsetHeight: 24, textContent: "", isConnected: true,
    setAttribute() {},
  };
  const document = {
    createElement: () => root,
    body: { appendChild: (node) => shown.push(node) },
    documentElement: { clientWidth: 800, clientHeight: 600 },
    addEventListener: (kind, run) => { listeners[kind] = run; },
    querySelectorAll: () => (menu ? [{ getClientRects: () => [1] }] : []),
  };
  const context = loadFunctions(["bindButtonNames"], {
    document,
    window: { SniperServiceMap: { morePopupPlacement: (at) => ({ left: at.left, top: at.bottom + 4 }) } },
    Date: { now: () => now },
    setTimeout: (run, ms) => { const timer = { run, at: now + ms }; timers.push(timer); return timer; },
    clearTimeout: (timer) => { timers = timers.filter((each) => each !== timer); },
    getComputedStyle: () => ({ textOverflow: "ellipsis" }),
  });
  context.bindButtonNames();
  const button = (title, text = "") => {
    const node = {
      title, textContent: text, isConnected: true, dataset: {}, focused: false,
      getBoundingClientRect: () => ({ left: 10, top: 10, bottom: 30 }),
      contains: (other) => other === node,
      closest: () => node,
      matches: () => node.focused,
      getAttribute: () => null,
    };
    return node;
  };
  const fire = (kind, target, more = {}) => listeners[kind]({ target, pointerType: "mouse", relatedTarget: null, ...more });
  const pass = (ms) => {
    now += ms;
    const due = timers.filter((timer) => timer.at <= now);
    timers = timers.filter((timer) => timer.at > now);
    for (const { run } of due) run();
  };
  return { button, fire, pass, openMenu: () => { menu = true; }, name: () => (root.hidden ? null : root.textContent) };
}

test("a button without words says its name after a moment, and the next one at once", () => {
  const f = fixture(), first = f.button("Settings"), second = f.button("Agent");
  f.fire("pointerover", first);
  assert.equal(f.name(), null);
  // The browser's own title would come beside it.
  assert.equal(first.title, "");
  f.pass(500);
  assert.equal(f.name(), "Settings");
  f.fire("pointerout", first, { relatedTarget: second });
  assert.deepEqual([f.name(), first.title], [null, "Settings"]);
  f.fire("pointerover", second);
  assert.equal(f.name(), "Agent");
  f.fire("pointerout", second);
  f.pass(5000);
  f.fire("pointerover", first);
  assert.equal(f.name(), null, "a moment again, once the pointer was elsewhere");
});

test("a click, a key and a scroll take the name away, and it stays away", () => {
  for (const [kind, given] of [["pointerdown"], ["keydown"], ["scroll"]]) {
    const f = fixture(), button = f.button("Settings");
    f.fire("pointerover", button);
    f.pass(500);
    f.fire(kind, given || button);
    f.fire("pointerover", button);
    f.pass(5000);
    assert.deepEqual([f.name(), button.title], [null, "Settings"], kind);
  }
});

test("the keyboard gets the name too", () => {
  const f = fixture(), button = f.button("Settings");
  f.fire("focusin", button);
  f.pass(500);
  assert.equal(f.name(), null, "not after a click, which gives the focus as well");
  button.focused = true;
  f.fire("focusin", button);
  f.pass(500);
  assert.equal(f.name(), "Settings");
  f.fire("focusout", button);
  assert.equal(f.name(), null);
});

test("words on the button are enough, and an open menu is left alone", () => {
  const f = fixture(), words = f.button("Open a browser", "Open browser");
  f.fire("pointerover", words);
  f.pass(500);
  assert.deepEqual([f.name(), words.title], [null, "Open a browser"]);
  const close = f.button("Close", "×");
  f.fire("pointerover", close);
  f.openMenu();
  f.pass(500);
  assert.equal(f.name(), null);
});

test("a name that changed under the pointer is kept", () => {
  const f = fixture(), button = f.button("Send");
  f.fire("pointerover", button);
  f.pass(500);
  button.title = "Stop";
  f.fire("pointerout", button);
  assert.equal(button.title, "Stop");
});

test("text that its column cuts is said whole, and the text has no title after it", () => {
  const f = fixture();
  const cell = { ...f.button("", "/api/orders/21/lines"), scrollWidth: 180, clientWidth: 120, closest: () => null };
  f.fire("pointerover", cell);
  f.pass(500);
  assert.equal(f.name(), "/api/orders/21/lines");
  f.fire("pointerout", cell);
  assert.deepEqual([f.name(), cell.title], [null, ""], "the row can say something else by then");
  const whole = { ...cell, scrollWidth: 120 };
  f.fire("pointerover", whole);
  f.pass(500);
  assert.equal(f.name(), null);
});
