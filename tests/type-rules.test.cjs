"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

const read = (name) => fs.readFileSync(path.join(__dirname, "../web", name), "utf8").replace(/\r\n/g, "\n");
const css = read("styles.css").replace(/\/\*[\s\S]*?\*\//g, "");
const app = read("app.js");

// At the default size the URL column and the status line read 9px, and the
// intercept rule list 8px: text people read for hours.
test("no text is set below 10px at the default size", () => {
  for (const token of ["--font-2xs", "--font-xs", "--font-sm"]) {
    assert.match(css, new RegExp(`${token}: max\\(10px, `), token);
  }
  const px = [...css.matchAll(/font-size:\s*(\d+(?:\.\d+)?)px/g)].map((m) => m[0]).filter((d) => parseFloat(d.split(":")[1]) < 10);
  assert.deepEqual(px, []);
  // The root is the 12px base size, so a rem under 10/12 is under 10px.
  const rem = [...css.matchAll(/font-size:\s*(\d*\.\d+)rem/g)].filter((m) => Number(m[1]) * 12 < 10).map((m) => m[0]);
  assert.deepEqual(rem, []);
});

// Text size in Settings moves the root. Text set in px stays behind: the
// Map's details and the preview of a decoded value did.
test("text follows the size chosen in Settings", () => {
  // A mark in a box of a fixed size, and the Map's flow, a drawing.
  const fixed = /app-logo|icon-button|-close|-symbol|-chevron|-dot|service-map-flow|-mark|role-label/;
  const px = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .filter(([, name, body]) => !fixed.test(name) && /font(?:-size)?: (?:\d+ )?[\d.]+px/.test(body))
    .map(([, name]) => name.trim());
  assert.deepEqual(px, []);
});

// Hierarchy comes from size and colour. At 700 a count or a badge shouted.
test("type weights stop at 600", () => {
  assert.deepEqual([...css.matchAll(/font-weight:\s*(?:700|800|900|bold)\b/g)].map((m) => m[0]), []);
  assert.deepEqual([...app.matchAll(/fontWeight:\s*"(?:700|800|900|bold)"/g)].map((m) => m[0]), []);
});

// A severity read in tracked capitals beside sentence-case labels.
test("labels are sentence case, without tracking", () => {
  assert.doesNotMatch(css, /text-transform:\s*uppercase/);
  assert.doesNotMatch(css, /\.service-map-flow-kicker[^}]*letter-spacing/);
});
