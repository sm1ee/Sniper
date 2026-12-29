// Whatever led to another screen, or took its own button away, left the focus on
// nothing: the next Tab began at the top of the page.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const page = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");

// A page of a few elements, each a box of 10 by 10 at a height of its own.
function screen() {
  const document = { body: { name: "body" }, elementFromPoint: (x, y) => y >= 0 && all.find((item) => !item.gone && item.top <= y && y < item.top + 10) || null };
  const all = [];
  const make = (name, parent, { marked = false, control = false, inside = null, nav = false, top = all.length * 10 } = {}) => {
    const item = {
      name, parentElement: parent, isConnected: true, disabled: false, gone: false, top, marked, control,
      getClientRects: () => item.gone || !item.isConnected ? [] : [{ left: 0, top, bottom: top + 10, width: 10, height: 10 }],
      getBoundingClientRect: () => ({ top: 0, bottom: 300 }),
      querySelectorAll: (query) => all.filter((it) => (query === "[data-goes-on]" ? it.marked : it.control) && it.isIn(item)),
      querySelector: (query) => inside && query.startsWith(".cm-content") && { name: inside, focus() { document.activeElement = this; }, getClientRects: () => [{}] },
      isIn: (other) => { for (let at = parent; at; at = at.parentElement) if (at === other) return true; return false; },
      closest: () => nav ? item : null,
      contains: (other) => other === item,
      focus(options) { assert.equal(options.preventScroll, true); document.activeElement = item; },
    };
    all.push(item);
    return item;
  };
  const main = make("main", null);
  document.querySelector = () => main;
  document.activeElement = document.body;
  const context = loadFunctions(["goOnHere"], { document, getComputedStyle: (item) => ({ visibility: item.unseen ? "hidden" : "visible" }) });
  return { document, main, make, go: (from) => { context.goOnHere(from); return document.activeElement.name; } };
}

test("the focus goes to what the screen is for, or to its first control in view", () => {
  const led = screen();
  led.make("Intercept", led.main, { control: true, nav: true });
  led.make("Search", led.main, { control: true });
  const list = led.make("list", led.main, { marked: true });
  led.make("request", led.main, { marked: true, inside: "editor" });
  assert.equal(led.go(), "list");
  led.document.activeElement = led.document.body;
  list.gone = true;
  assert.equal(led.go(), "editor");

  const plain = screen();
  plain.make("Intercept", plain.main, { control: true, nav: true });
  plain.make("scrolled away", plain.main, { control: true, top: -40 });
  plain.make("off", plain.main, { control: true }).disabled = true;
  plain.make("first", plain.main, { control: true });
  assert.equal(plain.go(), "first");
});

test("a focus that is still on something stays there", () => {
  const f = screen();
  const field = f.make("field", f.main, { control: true });
  f.make("list", f.main, { marked: true });
  f.document.activeElement = field;
  assert.equal(f.go(), "field");
  // WebKit takes it from one that went off or away only with the next frame.
  field.disabled = true;
  assert.equal(f.go(), "list");
  f.document.activeElement = field;
  field.disabled = false;
  field.gone = true;
  assert.equal(f.go(), "list");
});

test("a button that took itself away gives the focus to what is nearest, and one that stayed has it", () => {
  const f = screen();
  f.make("elsewhere", f.main, { marked: true });
  const pane = f.make("pane", f.main), bar = f.make("bar", pane);
  f.make("rules", pane, { marked: true });
  const save = f.make("Save", bar, { control: true });
  assert.equal(f.go(save), "Save");
  f.document.activeElement = f.document.body;
  save.gone = true;
  assert.equal(f.go(save), "rules");
  // Save in Replace keeps its place in the row.
  f.document.activeElement = f.document.body;
  save.gone = false;
  save.unseen = true;
  assert.equal(f.go(save), "rules");
  f.document.activeElement = f.document.body;
  save.isConnected = false;
  assert.equal(f.go(save), "elsewhere");
});

test("the buttons that go away by their own work ask where to go on", () => {
  for (const button of ["saveMatchReplaceRuleButton", "deleteMatchReplaceRuleButton"]) assert.ok(appSource.includes(`onClickWithProgress(els.${button}, `), button);
  const save = appSource.match(/^  els\.saveProxySettingsButton\.addEventListener[^]*?^  \}\);/m)[0];
  assert.match(save, /const hadFocus = [^]*disabled = true;[^]*syncCaptureSettingsForm\(\);\s*if \(hadFocus\) goOnHere\(els\.saveProxySettingsButton\);/);
});

test("an act that leads to a screen takes the focus along once, and a press of a tab does not", async () => {
  const state = { activeTool: "proxy", activeProxyTab: "http-history" };
  let went = 0;
  const c = loadFunctions(["setActiveTool", "setActiveProxyTab", "goOnWhereLed"], {
    state, goOnHere: () => { went += 1; }, sanitizeActiveTool: (tool) => tool, sanitizeActiveProxyTab: (tab) => tab,
    closeScannerSettings() {}, invalidateFindingNavigation() {}, scheduleUiSettingsSave() {},
  });
  const draw = async () => { c.goOnWhereLed(); await null; await null; const count = went; went = 0; return count; };
  c.setActiveTool("replay", { byTab: true });
  assert.equal(await draw(), 0);
  c.setActiveTool("fuzzer");
  assert.equal(await draw(), 1);
  assert.equal(await draw(), 0);
  c.setActiveProxyTab("findings");
  assert.equal(await draw(), 1);
  c.setActiveProxyTab("findings");
  assert.equal(await draw(), 0, "it was there");
  for (const name of ["renderToolPanels", "renderProxyPanels"]) {
    assert.match(appSource.match(new RegExp(`^function ${name}\\([^]*?^}`, "m"))[0], /goOnWhereLed\(\)/, name);
  }
  const tabs = appSource.match(/^  \(els\.scanTabs \|\| \[\]\)\.forEach[^]*?if \(state\.activeProxyTab === "intercept"\)/m)[0];
  assert.equal(tabs.match(/setActive\w+\(/g).length, tabs.match(/\{ byTab: true \}\)/g).length);
});

test("what a screen is for is marked, one time where a screen has one", () => {
  for (const id of ["trafficRegion", "interceptQueueShell", "replayRequestCM", "wsMessageHighlight",
    "input-value", "fuzzerRequestCM", "serviceMapViewport", "eventLogList"]) {
    assert.match(page, new RegExp(`<[^>]*id="${id}"[^>]*\\sdata-goes-on>`), id);
  }
  for (const name of ["TCP connections", "WebSocket connections", "Findings", "OAST callbacks"]) {
    assert.match(page, new RegExp(`<div class="history-table-shell" tabindex="0" aria-label="${name}" data-goes-on>`), name);
  }
  assert.match(fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8"), /^\.history-table-shell:focus-visible \{ outline: 1px/m);
  // In a list whose rows have buttons it is that of the chosen row.
  for (const name of ["match-replace-edit-rule", "seq-select"]) assert.match(appSource, new RegExp(`class="${name}"[^\\n]*\\$\\{\\w+ && " data-goes-on"\\}>`), name);
});
