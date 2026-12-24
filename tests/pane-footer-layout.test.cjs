// Stylesheet text only: the foot of a message pane, its search box and counts.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");

// Windows checkouts use CRLF; the rules below are matched line by line.
const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8").replace(/\r\n/g, "\n");
const rules = (part) => [...css.matchAll(/^([^{}@/]+)\{([^}]*)\}/gm)]
  .filter(([, selector]) => selector.includes(part))
  .map(([, selector, body]) => ({ selector: selector.trim(), body }));

// The box once stopped at 420px, with empty space between it and the count.
test("a pane's search box takes the row up to the text beside it, in every pane", () => {
  const box = rules(".pane-search").filter(({ selector }) => !selector.includes("input"));
  assert.ok(box.some(({ body }) => /flex: 1 1 \d+px;/.test(body)));
  for (const { selector, body } of box) assert.doesNotMatch(body, /max-width/, selector);
});

test("a split pane narrows with the space the agent's panel leaves it", () => {
  for (const name of [".split-panel", ".split-panel-tight"]) {
    const columns = rules(name).find(({ selector, body }) => selector === name && /columns/.test(body));
    assert.match(columns.body, /minmax\(0, [\d.]+fr\) minmax\(0, [\d.]+fr\);/, name);
  }
});

test("a count beside a search box keeps its own width, and Intercept's long text wraps", () => {
  const only = (selector) => rules(selector).find((rule) => rule.selector === selector)?.body;
  assert.match(only(".pane-footer > span"), /flex: 0 0 auto;\s+white-space: nowrap;/);
  assert.match(only(".pane-footer > span:empty"), /display: none;/);
  assert.match(only(".pane-footer > #interceptMeta"), /flex: 0 1 auto;\s+white-space: normal;/);
});

test("the search at the foot of a pane is as high as other fields, with room around it", () => {
  // Also in a window of the usual height: no rule for low ones takes it back.
  const foot = rules(".pane-footer").filter(({ selector }) => selector === ".pane-footer");
  assert.deepEqual(foot.map(({ body }) => /min-height: (.*);/.exec(body)?.[1]), ["calc(var(--control-h) + 14px)"]);
  const [field] = rules(".pane-search input").filter(({ selector }) => selector === ".pane-search input");
  assert.match(field.body, /min-height: var\(--control-h\);/);
});
