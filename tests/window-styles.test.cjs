// Stylesheet text only: what the windows of the app have in common.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");

// Windows checkouts use CRLF.
const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8").replace(/\r\n/g, "\n");
const rule = (selector) => css.match(new RegExp(`^${selector.replace(/[.()[\]]/g, "\\$&")} \\{([^}]*)\\}`, "m"))?.[1] ?? "";

// It was white at 5%, which no light theme shows.
test("the foot of a window has the line that its head has", () => {
  assert.match(rule(".modal-header"), /border-bottom: 1px solid var\(--line\);/);
  assert.match(rule(".modal-footer"), /border-top: 1px solid var\(--line\);/);
});
