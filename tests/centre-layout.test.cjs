// The centre's layout: panes edge to edge with a line between them, arranged by
// the room the centre has. Source contracts and synthetic elements; how it looks
// is checked in a web view.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const read = (name) => fs.readFileSync(path.join(__dirname, "../web", name), "utf8").replace(/\r\n/g, "\n");
const css = read("styles.css"), html = read("index.html");
const rule = (selector) => {
  const at = css.indexOf(`\n${selector} {`);
  assert.ok(at >= 0, selector);
  return css.slice(at, css.indexOf("}", at));
};

test("a pane has no frame, and what parts two of them is a line", () => {
  assert.doesNotMatch(rule(".panel-card"), /border|radius/);
  assert.doesNotMatch(rule(".proxy-panel"), /padding/);
  assert.match(rule(":is(.split-panel, .tools-workbench, .sequence-layout, .recon-shell, .templates-shell)"), /gap: 1px;\s*background: var\(--line-strong\);/);
});

test("a screen is arranged by the centre's width, not the window's", () => {
  assert.match(rule(".workspace"), /container: workspace \/ inline-size;/);
  // What stays with the window: the top strip, dialogs and what they hold.
  for (const block of css.split(/\n(?=@media \(max-width)/).slice(1)) {
    const body = block.slice(0, block.indexOf("\n}\n"));
    assert.doesNotMatch(body, /\.(lower-workbench|replay-workbench|recon-shell|templates-shell|sequence-layout|fuzzer-top-row|tools-workbench|websocket-workbench|service-map-content)\b/, body.slice(0, 60));
  }
  assert.doesNotMatch(appSource, /matchMedia\("?\(?max-width/);
  assert.doesNotMatch(appSource, /matchMedia\([A-Z_]+BREAKPOINT\)/);
});

test("the room asked for in code is the centre's", () => {
  const f = loadFunctions(["centreWithin"], { document: { querySelector: (name) => (name === ".workspace" ? { clientWidth: 860 } : null) } });
  assert.equal(f.centreWithin(900), true);
  assert.equal(f.centreWithin(860), true);
  assert.equal(f.centreWithin(700), false);
});

function replay({ width = 860, stacked = false } = {}) {
  const state = { replayStacked: stacked, replayRequestPercent: null };
  const properties = new Map(), classes = new Set(), listeners = {}, documentListeners = {}, handleAttributes = {};
  const box = { left: 0, top: 0, width, height: 600 };
  const workbench = {
    style: { setProperty: (name, value) => properties.set(name, value), removeProperty: (name) => properties.delete(name) },
    classList: { toggle: (name, on) => (on ? classes.add(name) : classes.delete(name)), contains: (name) => classes.has(name) },
    getBoundingClientRect: () => box,
  };
  const handle = {
    classList: { add() {}, remove() {} },
    setAttribute: (name, value) => { handleAttributes[name] = value; },
    addEventListener: (type, handler) => { listeners[type] = handler; },
  };
  let saves = 0;
  const context = loadFunctions(["clamp", "startDragResize", "sanitizeReplayRequestPercent", "applyReplayArrangement", "bindReplayResizer", "centreWithin"], {
    state, els: { httpReplayWorkbench: workbench, replayPaneResizer: handle, replayStackedInput: { checked: null } },
    document: {
      querySelector: (name) => (name === ".workspace" ? { clientWidth: box.width } : null),
      body: { classList: { add() {}, remove() {} } },
      addEventListener: (type, handler) => { documentListeners[type] = handler; },
      removeEventListener: (type) => { delete documentListeners[type]; },
    },
    scheduleUiSettingsSave: () => { saves += 1; },
  });
  context.applyReplayArrangement();
  context.bindReplayResizer(handle);
  return { state, properties, classes, handleAttributes, box, context, saves: () => saves,
    key: (key) => { let stopped = false; listeners.keydown({ key, preventDefault() { stopped = true; } }); return stopped; },
    reset: () => listeners.dblclick(),
    drag(x, y) {
      listeners.mousedown({ clientX: 0, clientY: 0, preventDefault() {} });
      documentListeners.mousemove({ clientX: x, clientY: y, buttons: 1 });
      documentListeners.mouseup();
    } };
}

test("Replay's request and response are parted by a divider that is dragged, reset and kept", () => {
  const f = replay();
  assert.equal(f.classes.has("stacked"), false);
  assert.equal(f.handleAttributes["aria-orientation"], "vertical");
  f.drag(172, 40);
  assert.equal(f.state.replayRequestPercent, 70);
  assert.equal(f.properties.get("--replay-request-share"), "70fr");
  assert.equal(f.properties.get("--replay-response-share"), "30fr");
  assert.equal(f.saves(), 1);
  f.drag(9999, 0);
  assert.equal(f.state.replayRequestPercent, 80, "the response stays in sight");
  f.reset();
  assert.equal(f.state.replayRequestPercent, null);
  assert.equal(f.properties.has("--replay-request-share"), false);
  assert.equal(f.saves(), 3);
});

test("stacked, the same divider goes up and down", () => {
  const f = replay({ stacked: true });
  assert.equal(f.classes.has("stacked"), true);
  assert.equal(f.handleAttributes["aria-orientation"], "horizontal");
  f.drag(400, -120);
  assert.equal(f.state.replayRequestPercent, 30);
  assert.equal(f.key("ArrowRight"), false);
  assert.equal(f.key("ArrowDown"), true);
  assert.equal(f.state.replayRequestPercent, 33);
});

test("a centre too narrow for two messages side by side stacks them", () => {
  const f = replay({ width: 700 });
  assert.equal(f.classes.has("stacked"), true);
  assert.equal(f.state.replayStacked, false, "the choice itself is left alone");
  f.box.width = 701;
  f.context.applyReplayArrangement();
  assert.equal(f.classes.has("stacked"), false);
});

test("the choice is in Replay's tab settings and is kept with the other settings", () => {
  assert.match(html, /<span>Response below request<\/span>\s*<input type="checkbox" id="replayStackedInput">/);
  assert.match(html, /<div class="pane-resizer" id="replayPaneResizer" role="separator"[^>]*tabindex="0"/);
  assert.match(appSource, /state\.replayStacked = snapshot\?\.replay_stacked === true;/);
  assert.match(appSource, /replay_stacked: state\.replayStacked === true,/);
  assert.match(appSource, /replay_request_percent: state\.replayRequestPercent,/);
});

test("a saved share that is no share is dropped", () => {
  const { context } = replay();
  assert.equal(context.sanitizeReplayRequestPercent(35.6), 35.6);
  assert.equal(context.sanitizeReplayRequestPercent(5), 20);
  assert.equal(context.sanitizeReplayRequestPercent(null), null);
  assert.equal(context.sanitizeReplayRequestPercent("x"), null);
});

test("a list whose detail is not chosen has the whole width", () => {
  assert.match(html, /<aside class="recon-detail" id="reconDetail"[^>]* hidden>/);
  assert.match(html, /<aside class="recon-detail" id="templatesDetail"[^>]* hidden>/);
  assert.match(css, /\.recon-results:has\(> \.recon-detail\[hidden\]\) \{ grid-template: minmax\(0, 1fr\) \/ minmax\(0, 1fr\); \}/);
});

test("Esc closes a list's details, unless a field, a menu or a dialog has it", () => {
  const drawn = [{}], menu = { getClientRects: () => [] }, clicks = [];
  const detail = (rects) => ({ getClientRects: () => rects, click: () => clicks.push(rects) });
  let modal = null, field = false;
  const context = loadFunctions(["onDetailEscape"], {
    getActiveModalAction: () => modal, isEditableTarget: () => field,
    document: { querySelectorAll: (selector) => selector === ".context-menu" ? [menu] : [detail([]), detail(drawn)] },
  });
  const press = (over = {}) => {
    const event = { key: "Escape", prevented: false, target: {}, preventDefault() { this.prevented = true; }, ...over };
    context.onDetailEscape(event);
    return event.prevented;
  };
  assert.equal(press(), true);
  assert.deepEqual(clicks, [drawn], "the pane on screen alone");
  assert.equal(press({ key: "Enter" }), false);
  assert.equal(press({ isComposing: true }), false);
  field = true;
  assert.equal(press(), false);
  const asked = [];
  const button = (found) => ({ target: { closest: (selector) => { asked.push(selector); return found; } } });
  assert.equal(press(button({})), true, "a button of the screen");
  assert.equal(press(button(null)), false, "one of the Agent panel, or with its menu open");
  assert.equal(asked[0], ".workspace button:not([aria-haspopup][aria-expanded='true'])");
  assert.equal(clicks.pop(), drawn);
  field = false; modal = {};
  assert.equal(press(), false);
  modal = null; menu.getClientRects = () => drawn;
  assert.equal(press(), false);
  assert.equal(clicks.length, 1);
  assert.match(appSource, /document\.addEventListener\("keydown", onDetailEscape, true\);/);
});

test("Findings and OAST give an unselected detail's room to the list", () => {
  assert.match(css, /#findingsPanel:has\(#findingsDetailContent\.hidden\) > :is\(\.findings-detail-resizer, \.findings-detail-panel\),\s*\.oast-detail\[hidden\], \.stack-resizer:has\(\+ \.oast-detail\[hidden\]\) \{ display: none; \}/);
  assert.match(html, /<section class="panel-card oast-detail" id="oastDetail" hidden>/);
  for (const id of ["findingsDetailClose", "oastDetailClose"]) {
    assert.match(html, new RegExp(`id="${id}" type="button" data-detail-close`), id);
  }
});
