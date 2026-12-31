// The menu of a request had up to 20 entries, six of them checks and four
// formats to copy in. Those stand behind one entry each.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
const menu = (id) => html.split(`<div class="context-menu hidden" id="${id}">`)[1].split(/\n    <\/div>/)[0];
const groups = (id) => [...menu(id).matchAll(/data-menu-group[^>]*>([^<]+)<\/button>\s*<div class="[^"]*hidden[^"]*"[^>]*>([^]*?)<\/div>/g)]
  .map(([, name, rows]) => [name, [...rows.matchAll(/type="button">([^<]+)</g)].map(([, label]) => label)]);

test("the menu of a request has twelve entries at most, with all that can be in it", () => {
  const [checks, copies] = groups("contextMenu");
  assert.deepEqual(checks, ["Check", ["Check access…", "Check inputs…", "Check token…", "Guess parameters…", "Try ways around…", "Try as another site…", "Ask for the schema"]]);
  assert.deepEqual(copies, ["Copy or save", ["cURL", "Python", "fetch", "PowerShell", "Save as HAR", "Save as HAR with sign-ins"]]);
  const all = menu("contextMenu").match(/class="context-menu-item/g).length;
  assert.equal(all - checks[1].length - copies[1].length, 12);
  assert.match(menu("contextMenu"), /data-action="add-to-scope"[^>]*>Add host to Scope</);
});

test("every menu of a request copies in the same way", () => {
  for (const id of ["contextMenu", "interceptContextMenu", "paneContextMenu", "replayContextMenu"]) {
    const copies = groups(id).find(([name]) => /^Copy (as|or save)$/.test(name));
    assert.deepEqual(copies?.[1].slice(0, 4), ["cURL", "Python", "fetch", "PowerShell"], id);
  }
});

test("an entry that stands for several shows them in the place of its menu", () => {
  const pressed = [], shown = [];
  const row = (textContent, { hidden = false, checked = null } = {}) => ({
    textContent, classList: { contains: (name) => name === "hidden" && hidden }, getAttribute: () => checked, click: () => pressed.push(textContent),
  });
  const list = { focused: 0, focus() { this.focused += 1; } };
  const menuNode = { hidden: false, classList: { add: (name) => { menuNode.hidden = name === "hidden"; } }, getBoundingClientRect: () => ({ left: 40, top: 90 }) };
  const opener = {
    textContent: "Check", nextElementSibling: { children: [row("Check access…"), row("Try ways around…", { hidden: true }), row("Alice", { checked: "true" })] },
    closest: (selector) => (selector === ".context-menu" ? menuNode : null),
  };
  const c = loadFunctions(["onMenuGroupClick"], { document: { activeElement: list }, showChoiceMenu: (anchor, sections) => shown.push([anchor, sections]) });
  let stopped = 0;
  const press = (node) => c.onMenuGroupClick({ target: { closest: () => node }, stopPropagation: () => { stopped += 1; } });

  press(null);
  assert.deepEqual([stopped, shown.length], [0, 0], "any other click goes on");
  press(opener);
  // Else the menu's own click would close it and forget the request.
  assert.equal(stopped, 1);
  assert.equal(menuNode.hidden, true, "no menu over a menu");
  const [anchor, [{ label, rows }]] = shown[0];
  assert.equal(label, "Check");
  assert.deepEqual([...rows].map((it) => [it.label, it.on]), [["Check access…", undefined], ["Alice", true]]);
  // Placed under its anchor by 4 px (placeMenuAt).
  assert.deepEqual([anchor.getBoundingClientRect().left, anchor.getBoundingClientRect().bottom + 4], [40, 90]);
  anchor.focus();
  assert.equal(list.focused, 1, "the focus goes back to the list");
  rows[0].pick();
  assert.deepEqual(pressed, ["Check access…"], "a row does what it did");
});
