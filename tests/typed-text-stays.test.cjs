// macOS writes curly quotes and long dashes over what is typed in any field
// whose spelling is checked, and a field takes that from the page's body.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const web = path.join(__dirname, "../web");

test("no field of the page lets the system replace what is typed", () => {
  const html = fs.readFileSync(path.join(web, "index.html"), "utf8");
  assert.ok(/<body[^>]*\sspellcheck="false"/.test(html), "the body turns spell checking off");
  for (const name of fs.readdirSync(web).filter(name => /\.(?:html|js)$/.test(name) && !name.includes("bundle"))) {
    assert.ok(!/spellcheck\W{1,4}true/i.test(fs.readFileSync(path.join(web, name), "utf8")), name);
  }
});
