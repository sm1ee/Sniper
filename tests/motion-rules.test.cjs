"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8")
  .replace(/\r\n/g, "\n").replace(/\/\*[\s\S]*?\*\//g, "");
const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
  .map(([, selector, body]) => ({ selector: selector.trim().replace(/\s+/g, " "), body }));
const declared = (selector) => rules.filter((rule) => rule.selector.split(",").map((part) => part.trim()).includes(selector))
  .map((rule) => rule.body).join("\n");

// A tab shrank to 92% under the pointer's press, and a colour dot grew by a
// fifth when pointed at. A control stays the size it is, and says it is
// pressed or pointed at with its colour.
test("no control changes size when it is pressed or pointed at", () => {
  const resized = rules.filter((rule) => /:(hover|active)/.test(rule.selector) && /scale\(/.test(rule.body))
    .map((rule) => rule.selector);
  assert.deepEqual(resized, []);
  assert.match(declared(".primary-action:active"), /opacity: 0\.8;/, "a press still shows");
  assert.doesNotMatch(declared(".primary-action"), /transition:[^;]*transform/);
});

// Rows are selected with the arrow keys and rewritten as traffic arrives. A
// background that fades left a trail behind the selection and a blink under
// the pointer.
test("a table row's background does not fade", () => {
  assert.doesNotMatch(declared(".history-row"), /transition/);
});

// White at a few percent shows on a dark theme and is nothing on a light one,
// where pointing at a row then gave no sign. The theme's own text colour at
// the same strength shows on both.
test("pointing at something is shown with the theme's colour, not with white", () => {
  const fixed = rules.filter((rule) => rule.selector.includes(":hover")
    && /background(-color)?:\s*rgba\(255, 255, 255, 0\.0\d+\)/.test(rule.body)).map((rule) => rule.selector);
  assert.deepEqual(fixed, []);
  assert.match(declared(".history-row:hover"), /background: color-mix\(in srgb, var\(--text\) 4%, transparent\);/);
});

// The session list went in one frame, and the workspace jumped by its width.
// It slides past the window's edge and its column closes with it. It is shown
// at once when it opens, so a field it opens with can take the focus, and
// hidden only once it is out of sight.
test("the session list slides in and out, and holds still under reduced motion", () => {
  const slide = "margin-left var(--motion)";
  assert.match(css, /--motion: 200ms cubic-bezier\(0\.2, 0, 0, 1\);/);
  assert.ok(declared(".session-sidebar").includes(`transition: ${slide};`), "it slides");
  const collapsed = declared(".session-sidebar.is-collapsed");
  assert.match(collapsed, /margin-left: calc\(-1 \* min\(var\(--session-sidebar-width, 208px\), 45vw\)\);/, "by its own width");
  assert.match(collapsed, /visibility: hidden;/);
  // A drag that closes it gives it its old width back in the same slide.
  assert.ok(collapsed.includes(`transition: ${slide}, width var(--motion), visibility 0s 200ms;`), "hidden after the slide");
  assert.match(reducedMotion, /\.session-sidebar,\s*\.session-sidebar\.is-collapsed,\s*\.agent-panel,\s*\.agent-panel\.hidden \{\s*transition: none;\s*\}/);
});

const reducedMotion = [...css.matchAll(/@media \(prefers-reduced-motion: reduce\) \{((?:[^{}]*\{[^{}]*\})*[^{}]*)\}/g)]
    .map((match) => match[1]).join("\n");

// Menus, windows and the Agent panel were there, or gone, in one frame while
// the session list beside them slid.
test("menus, windows and the Agent panel slide, and hold still under reduced motion", () => {
  assert.match(declared(".context-menu"), /animation: menu-in 140ms/);
  assert.match(declared(".session-context-menu"), /animation: menu-in 140ms/);
  // A menu is measured as soon as it is there, and a scaled one measures less.
  assert.doesNotMatch(css.match(/@keyframes menu-in \{[\s\S]*?\}\s*\}/)[0], /scale/);
  for (const shown of [".modal-backdrop", ".agent-panel", ".agent-panel.hidden"]) {
    assert.match(declared(shown), /transition: [^;]*display 200ms allow-discrete;/, `${shown} stays until it has slid out`);
  }
  assert.match(declared(".modal-backdrop.hidden"), /pointer-events: none;/, "a window that goes takes no click");
  assert.match(reducedMotion, /\.modal-backdrop,\s*\.modal-card \{\s*transition: none;/);
  assert.match(reducedMotion, /\.context-menu,\s*\.session-context-menu \{\s*animation: none;/);
});

// A box on a page: where it is, what it plays, and what is in it.
function box(id, top, parentElement = null) {
  return { id, parentElement, played: [], animate(frames) { this.played.push(frames[0].transform || frames[0].height); },
    getBoundingClientRect: () => ({ left: 0, right: 100, top, bottom: top + 20, height: 20 }) };
}
function moved(before, after, reduced = false) {
  const context = loadFunctions(["trackMoves", "slideIn", "prefersReducedMotion"],
    { MOTION: {}, window: { matchMedia: () => ({ matches: reduced }) } });
  let shown = before;
  const list = { ...box("list", 0), getClientRects: () => [{ left: 0, right: 100, top: 0, bottom: 200 }], querySelectorAll: () => shown };
  const play = context.trackMoves(list, "", (row) => row.id);
  shown = after;
  play();
  return Object.fromEntries(after.map((row) => [row.id, row.played]));
}

// Folding a group, pinning, sorting and closing a tab put every row after it
// somewhere else in one frame.
test("rows slide from where they were, and only what is new comes in", () => {
  assert.deepEqual(moved([box("a", 0), box("b", 20), box("c", 40)], [box("a", 0), box("c", 20), box("new", 40)]), {
    a: [], c: ["translate(0px, 20px)"], new: ["translate(0, -6px)"],
  });
  assert.deepEqual(moved([box("a", 0)], [box("b", 0)]), { b: [] }, "another list has not moved");
  assert.deepEqual(moved([box("a", 0), box("far", 900)], [box("a", 0), box("far", 700)]), { a: [], far: [] }, "nor what nobody sees");
  assert.deepEqual(moved([box("a", 0)], [box("a", 40)], true), { a: [] }, "nor under reduced motion");
  const was = box("group", 0), is = box("group", 40);
  assert.deepEqual(moved([was, box("tab", 5, was)], [is, box("tab", 45, is)]), { group: ["translate(0px, -40px)"], tab: [] },
    "a group carries its tabs");
});

// A site with twelve thousand paths folded out of sight first and then jumped.
test("a part that folds moves within the window, also when it is drawn anew", () => {
  const context = loadFunctions(["slideHeight", "prefersReducedMotion"],
    { MOTION: {}, window: { innerHeight: 800, matchMedia: () => ({ matches: false }) } });
  const tall = (height) => ({ played: [], getBoundingClientRect: () => ({ height }),
    animate(frames) { this.played = frames.map((at) => at.height); } });
  const open = tall(90000), folded = tall(40);
  context.slideHeight(open, () => folded);
  assert.deepEqual([...folded.played], ["800px", "40px"]);
  assert.deepEqual(open.played, []);
  const still = tall(40);
  context.slideHeight(still, () => {});
  assert.deepEqual(still.played, [], "nothing moved");
});

// Folding a section of the History inspector threw: classList.toggle says
// true, which was taken for the section drawn anew.
test("a change that answers something else than a part still slides", () => {
  const context = loadFunctions(["slideHeight", "prefersReducedMotion"],
    { MOTION: {}, window: { innerHeight: 800, matchMedia: () => ({ matches: false }) } });
  let height = 300;
  const part = { played: [], getBoundingClientRect: () => ({ height }), animate(frames) { this.played = frames.map((at) => at.height); } };
  context.slideHeight(part, () => { height = 40; return true; });
  assert.deepEqual([...part.played], ["300px", "40px"]);
});
