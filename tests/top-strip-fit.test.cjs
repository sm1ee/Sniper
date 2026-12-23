// The main tabs beside the proxy state, the version, the browser button and the
// logo: at 1280 pixels Logger was cut off, and at 964 everything after Scan was.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

// What each step frees, as the stylesheet does.
const FREED = [0, 60, 170, 224, 300, 400];

function fit(missing) {
  const scrolled = [];
  const strip = { dataset: {} };
  const tabs = { scrollWidth: 600, get clientWidth() { return 600 - missing + FREED[Number(strip.dataset.fit)]; },
    querySelector: () => ({ scrollIntoView: () => scrolled.push(strip.dataset.fit) }) };
  strip.querySelector = () => tabs;
  loadFunctions(["fitTopStrip"], { TOP_STRIP_STEPS: 5 }).fitTopStrip(strip);
  return [strip.dataset.fit, scrolled.length];
}

test("the strip gives up no more than the tabs need", () => {
  assert.deepEqual(fit(0), ["0", 0]);
  assert.deepEqual(fit(40), ["1", 0]);
  assert.deepEqual(fit(200), ["3", 0]);
  assert.deepEqual(fit(400), ["5", 0]);
});

test("the open tab is scrolled into view when nothing is left to give up", () => {
  assert.deepEqual(fit(500), ["5", 1]);
});

test("the stylesheet has a rule for each step", () => {
  const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8");
  for (let step = 1; step <= 5; step += 1) assert.match(css, new RegExp(`\\.top-strip[^{]*data-fit="${step === 1 ? 0 : step}"`));
});
