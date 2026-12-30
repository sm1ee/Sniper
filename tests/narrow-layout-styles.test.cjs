// What only a look at a narrow window shows, kept as rules of the sheet.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8")
  .replace(/\r\n/g, "\n").replace(/\/\*[^]*?\*\//g, "");
const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
  .map(([, selectors, body]) => ({ selectors: selectors.split(",").map((one) => one.trim()), body }));
const bodies = (selector) => rules.filter((rule) => rule.selectors.includes(selector)).map((rule) => rule.body);

test("no width of the window stretches a button such as the + of Replay's strip", () => {
  for (const body of bodies(".utility-button")) assert.doesNotMatch(body, /(?:^|\s)(?:width|flex):/);
  assert.deepEqual(bodies(".replay-tab-strip").filter((body) => /stretch/.test(body)), []);
});

test("the launcher's right half has all its edges where the left half is given up", () => {
  const [alone] = bodies('.top-strip[data-fit="4"] .browser-launch-caret');
  assert.match(alone || "", /border-left: 1px solid/);
  assert.match(alone, /border-radius: var\(--radius-md\)/);
});

test("the names of the Fuzzer's columns keep apart in a narrow centre", () => {
  assert.match(css, /@container workspace \(max-width: 640px\) \{[^@]*\.fuzzer-results-table \{ min-width: 480px; \}/);
});

test("a pane's head without a button is as tall as one with it", () => {
  const heads = bodies(".panel-toolbar").filter((body) => /min-height/.test(body));
  assert.deepEqual(heads.map((body) => body.match(/min-height: ([^;]*)/)[1]), ["calc(var(--control-h) + 19px)"]);
  // Its own padding, line and button, which the height above counts.
  assert.match(bodies(".panel-toolbar")[0], /padding: 10px 14px 8px;\s*border-bottom: 1px/);
  assert.equal(bodies(".panel-toolbar").filter((body) => /padding/.test(body)).length, 1, "a short window has the same");
  assert.match(bodies(".sequence-name-field input")[0], /min-height: var\(--control-h\)/);
});

test("the empty Sequence screen lies flat, as the other empty screens do", () => {
  assert.doesNotMatch(bodies(".sequence-empty").join(), /border|margin|background/);
});

test("HTTPS, a port and HTTP/1.1 are read whole at the largest text", () => {
  for (const selector of [".replay-target-bar", ".fuzzer-request-target .replay-target-bar"]) {
    const columns = bodies(selector).map((body) => body.match(/grid-template-columns: ([^;]*)/)?.[1]).filter(Boolean);
    assert.ok(columns.length);
    for (const column of columns) assert.match(column, /^minmax\(86px, max-content\) minmax\(\d+px, 1fr\) var\(--target-port\)( minmax\(96px, max-content\))?$/);
  }
});

// Findings read "Pass…" beside a quarter of the table that belonged to no column.
test("a spacer row adds no column to a table that hides some in a narrow centre", () => {
  for (const name of ["renderFindingsVirtual", "renderWebsocketSessionTable"]) {
    const spacers = loadFunctions([name])[name].toString().match(/virtual-spacer"><td[^>]*>/g);
    assert.equal(spacers.length, 2, name);
    for (const spacer of spacers) assert.doesNotMatch(spacer, /colspan/, name);
  }
});

// With a frame open at 1100x700 and both side panels, none was left to click.
test("an open frame, dragged taller or not, gives way before the list of frames does", () => {
  for (const selector of [".websocket-frames-column .history-table-shell", ".websocket-workbench .history-table-shell"]) {
    for (const body of bodies(selector)) assert.doesNotMatch(body, /min-height: 0/);
  }
  assert.match(bodies(".websocket-frames-column .history-table-shell").join(), /min-height: 80px/);
  assert.match(bodies(".frame-detail-panel").join(), /flex: 0 1 240px/);
  assert.match(loadFunctions(["initFrameDetailResizer"]).initFrameDetailResizer.toString(), /style\.flex = "0 1 " \+ h/);
});

test("the largest text cuts no column of the frames and pushes nothing of Replace over an edge", () => {
  for (let column = 1; column <= 4; column++) {
    assert.match(bodies(`.frame-table td:nth-child(${column})`).join(), /width: calc\(\dch \+ \d+px\)/, `column ${column}`);
  }
  assert.match(bodies("#matchReplacePanel .match-replace-rules-table").join(), /min-width: 0;/);
  // The hidden Save keeps its place, so a second line would start with Delete.
  assert.match(bodies("#matchReplaceEditorHeader .toolbar-actions").join(), /flex: none;\s*flex-wrap: nowrap;/);
});

// `.mini-table` stands further down, and its 640 won over the 280 of the frames.
test("the list of frames is as wide as its pane", () => {
  assert.match(bodies(".mini-table.frame-table").join(), /min-width: 280px/);
  assert.deepEqual(bodies(".frame-table").filter((body) => /min-width/.test(body)), []);
});

// "+2" stood behind the text, where the cell was cut.
test("a long note leaves the number of the others in sight", () => {
  assert.match(bodies(".note-preview:has(+ .note-more)").join(), /max-width: calc\(100% - 3em\);[^}]*text-overflow: ellipsis/);
});

test("the WebSocket list fits as long as it has all its columns", () => {
  const [, least] = css.match(/@container workspace \(max-width: 800px\) \{\s*#websocketTable \{ min-width: (\d+)px/);
  const [, fewer] = css.match(/@container workspace \(max-width: (\d+)px\) \{\s*#websocketTable \{ min-width: 0/);
  assert.ok(Number(least) + 13 <= Number(fewer) + 1, `${least} at ${fewer}`);
});

// The only session was cut in half where its table scrolls sideways.
test("the scroll bar under All sessions covers no row", () => {
  assert.match(bodies(".session-table").join(), /margin-bottom: 12px/);
  assert.match(css, /\*::-webkit-scrollbar \{[^}]*height: 12px/);
});

test("the scroll bar of Scan is no bar of the color between its panes", () => {
  for (const shell of [".recon-shell", ".templates-shell"]) {
    const scrolls = bodies(shell).filter((body) => /flex-direction: column/.test(body));
    assert.equal(scrolls.length, 1, shell);
    assert.match(scrolls[0], /gap: 0;.*background: none/, shell);
  }
});

// At 1100x700 with both side panels, each message had the height of one line.
test("a request and a response that lie one over the other get more than half of a low window", () => {
  // The table's own floor, or its last row runs over the head of the request.
  assert.match(bodies(".traffic-region").join(), /min-height: 140px/);
  assert.match(bodies(".proxy-shell").at(-1), /minmax\(140px, 1fr\)/);
  assert.match(bodies(".proxy-shell").at(-1), /minmax\(180px, var\(--workbench-pane-height, 54vh\)\)/);
  assert.match(css, /@container workspace \(max-width: 560px\) \{\s*\.proxy-shell \{/);
  assert.ok(css.lastIndexOf(".proxy-shell {") > css.indexOf("@media (max-height: 760px)"), "after the rules for a low window");
});

// TCP Replay, an empty Replay and the confirm window had taller ones each.
test("a button is as tall as the field beside it unless its place says otherwise", () => {
  assert.match(bodies(".primary-action").find((body) => /min-height/.test(body) && /cursor: pointer/.test(body)), /min-height: var\(--control-h\);\s*padding: 4px 14px;/);
  const confirm = loadFunctions(["showConfirmDialog"]).showConfirmDialog.toString();
  assert.match(confirm, /<div class="modal-actions">/);
  assert.doesNotMatch(confirm, /<button[^>]* style=/);
});

test("a row reached with the arrow keys does not stop under the head of its list", () => {
  for (const selector of [".mini-table tbody tr", ".ws-frame-list .history-row", "#websocketFramesBody .history-row"]) {
    assert.match(bodies(selector).join(), /scroll-margin-top: calc\(var\(--font-xs\) \+ 18px\)/, selector);
  }
});

test("an open inspector hides only the panes it covers, and the Map's packets have none", () => {
  const hiding = rules.filter(({ selectors, body }) => /visibility: hidden/.test(body) && /^\.lower-workbench/.test(selectors[0]));
  assert.equal(hiding.length, 1);
  assert.match(hiding[0].selectors[0], /^\.lower-workbench:has\(> \.inspector-column\):not\(\.inspector-collapsed\)/);
});

const narrowed = (selector, width) => [...css.matchAll(/@container workspace \(max-width: (\d+)px\) \{([^@]*?\n)\}/g)]
  .filter(([, max]) => width <= Number(max)).flatMap(([, , block]) => [...block.matchAll(/([^{}]+)\{([^{}]*)\}/g)])
  .filter(([, selectors]) => selectors.includes(selector)).map(([, selectors, body]) => [selectors, body]);

// It scrolled sideways under 852, and from 1101 to 1203.
test("All sessions fits its centre with a name that can be read", () => {
  const widths = [170, 84, 84, 88, 96, 64, 80, 136, 120, 156];
  for (let width = 420; width < 1204; width += 1) {
    const rules = narrowed(".session-table", width);
    const gone = rules.filter(([, body]) => /display: none/.test(body)).map(([selectors]) => selectors).join();
    const shown = widths.filter((_, at) => !gone.includes(`:nth-child(${at + 1})`) && !(gone.includes(":nth-child(n + 5):nth-child(-n + 7)") && at > 3 && at < 7));
    const least = Number(rules.findLast(([, body]) => /min-width/.test(body))?.[1].match(/min-width: (\d+)/)[1] ?? 1204);
    assert.ok(least <= width - 12, `${least} in ${width}`);
    assert.ok(shown.reduce((sum, one) => sum + one) <= width, `${shown} in ${width}`);
  }
});

// Recon's Sources and Active scan's Tags stood past the edge.
test("a list of Scan leaves its last column out where the form beside it takes the room", () => {
  const [[, body], [gone, hides]] = narrowed(".recon-table:not(.access-table)", 720);
  assert.match(body, /min-width: 0/);
  assert.match(gone, /tr > :last-child:not\(:only-child\)/, "an empty list keeps its line");
  assert.match(hides, /display: none/);
  // Beside the form there is what is left of it: 480, which all its columns need.
  assert.ok(721 - Math.max(230, 721 * 0.27) - 1 >= 480);
});

// Findings and TCP gave a third of an empty table to no column.
test("the line of an empty list spans no column that a narrow centre hides", () => {
  const rule = css.match(/([^{}]*\.mini-table :is\(\.tcp-empty, \.recon-empty\)) \{([^}]*)\}/);
  assert.match(rule?.[1] || "", /:is\(\.findings-table, #websocketTable\) \.empty-row > td:only-child/);
  assert.match(rule[2], /display: block/);
  assert.match(rule[2], /border: 0/, "no line under a part of the width");
});

test("the count of HTTP is not cut in a narrow centre, where the filters have no names", () => {
  assert.match(css, /\.filter-short \{ display: none; \}\s*@container workspace \(max-width: 1100px\) \{\s*\.filter-names \{ display: none; \}\s*\.filter-short \{ display: inline; \}/);
});
