"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

// A declaration that reads a property nothing defines, with no fallback, is
// invalid when it is computed: the radius, colour or font quietly becomes the
// default, and nothing reports it.
test("the stylesheet reads no custom property that nothing defines", () => {
  const web = path.join(__dirname, "../web");
  const css = fs.readFileSync(path.join(web, "styles.css"), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
  const defined = new Set([...css.matchAll(/(--[\w-]+)\s*:/g)].map((match) => match[1]));
  // A script or the markup can set one too.
  for (const file of fs.readdirSync(web).filter((name) => /\.(js|html)$/.test(name))) {
    const text = fs.readFileSync(path.join(web, file), "utf8");
    for (const match of text.matchAll(/setProperty\(\s*["'`](--[\w-]+)/g)) defined.add(match[1]);
    for (const match of text.matchAll(/(--[\w-]+)\s*:/g)) defined.add(match[1]);
  }
  const read = [...css.matchAll(/var\(\s*(--[\w-]+)\s*\)/g)].map((match) => match[1]);
  const missing = [...new Set(read.filter((name) => !defined.has(name)))].sort();
  assert.deepEqual(missing, []);
});

// Apple SD Gothic Neo is on every Mac and Malgun Gothic on every Windows, both
// with Latin letters of many widths: before the system's own coding font they
// took every code view, whatever font was chosen.
test("a code font falls back to the system's coding font before a proportional one", () => {
  const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8");
  const property = (name) => [...css.matchAll(new RegExp(`${name}:\\s*([^;]+);`, "g"))].map((match) => match[1]);
  const [system] = property("--mono-system");
  const stacks = property("--mono").map((stack) => stack.replace("var(--mono-system)", system).split(",").map((name) => name.trim().replaceAll('"', "")));
  assert.equal(stacks.length, 6);
  for (const stack of stacks) {
    for (const proportional of ["Apple SD Gothic Neo", "Malgun Gothic"]) {
      for (const coding of ["ui-monospace", "Menlo", "Consolas"]) {
        assert.ok(stack.includes(coding) && stack.indexOf(coding) < stack.indexOf(proportional), `${coding} in ${stack.join(", ")}`);
      }
    }
    assert.equal(stack.at(-1), "monospace");
  }
});

// Their "…" stands at half height and looks like the "⋯" of a menu button.
test("the ellipsis of the interface does not come from a Korean system font", () => {
  const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8");
  assert.match(css, /@font-face \{\s*font-family: "Sniper Ellipsis";\s*src: local\([^;]+;\s*unicode-range: U\+2026;\s*\}/);
  const stacks = [...css.matchAll(/--sans:\s*([^;]+);/g)].map((match) => match[1]);
  assert.equal(stacks.length, 6);
  for (const stack of stacks) {
    for (const korean of ["Apple SD Gothic Neo", "Noto Sans KR", "Malgun Gothic"]) assert.ok(stack.indexOf("Sniper Ellipsis") < stack.indexOf(korean), stack);
  }
});
