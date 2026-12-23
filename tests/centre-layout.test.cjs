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

