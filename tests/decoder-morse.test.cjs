const assert = require("node:assert/strict");
const test = require("node:test");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { fixture } = require("./decoder-numeric-fixture.cjs");

test("Morse keeps the words of a text apart, both ways", () => {
  const { context, elements } = fixture();
  vm.runInContext(fs.readFileSync(path.join(__dirname, "../web/decoder/lib/xmorse.min.js"), "utf8"), context);
  const code = "... --- ... / -- . / -. --- .--";
  assert.equal(elements.morse1.calculate("SOS  me\nnow "), code);
  assert.equal(elements.morse2.calculate(code), "SOS ME NOW");
  for (const written of ["... --- .../-- .", "... --- ... / -- .\n", "... --- ...\n-- .", " ... --- ... // -- ."]) {
    assert.equal(elements.morse2.calculate(written), "SOS ME", JSON.stringify(written));
  }
  assert.equal(elements.morse2.calculate(".-  -..."), "AB");
  assert.equal(elements.morse2.calculate(""), "");
});
