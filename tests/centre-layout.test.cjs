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
