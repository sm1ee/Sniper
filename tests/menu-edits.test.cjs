// The right-click menus of the panes stand in for the system's, which has Cut,
// Copy and Paste. The clipboard here is a stand-in too.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function fixture({ selected = "", page = "", editable = true, clipboard = "typed 'x' --", readable = true } = {}) {
  const at = {}, elsewhere = {}, copied = [], edits = [], toasts = [], sought = [];
  const view = {
    dom: { contains: (node) => node === at },
    state: {
      selection: { ranges: [{ from: 0, to: selected.length, empty: !selected }] },
      sliceDoc: () => selected,
      replaceSelection: (text) => ({ inserted: text }),
    },
    dispatch: (edit) => edits.push({ ...edit }), focus() {},
  };
  const button = (editAction) => ({ dataset: { editAction }, shown: true, classList: { toggle(_name, hide) { this.owner.shown = !hide; } } });
  const buttons = ["cut", "copy", "paste", "find"].map(button);
  const section = { shown: true, classList: { toggle(_name, hide) { section.shown = !hide; } } };
  for (const entry of buttons) entry.classList.owner = entry;
  const menu = { querySelectorAll: () => buttons, querySelector: () => section };
  const c = loadFunctions(["offerMenuEdits", "runMenuEdit", "getCMView", "getSelectedCMText"], {
    _cmViews: { replayReq: { view, _editable: editable } }, menuEdit: null,
    window: { getSelection: () => ({ anchorNode: page ? at : null, toString: () => page }) },
    navigator: { clipboard: readable ? { readText: async () => { if (clipboard == null) throw new Error("refused"); return clipboard; } } : {} },
    copyTextToClipboard: async (text) => { copied.push(text); },
    handleClipboardActionError: (error) => toasts.push(error.message),
    findInHistory: async (text) => { sought.push(text); }, handleWorkspaceActionError: assert.fail,
    showToast: (text) => toasts.push(text), formatShortcut: (chord) => chord,
  });
  return { c, copied, edits, toasts, sought, find: buttons[3],
    open(target = at) { c.offerMenuEdits(menu, target); return section.shown ? buttons.filter((entry) => entry.shown).map((entry) => entry.dataset.editAction) : []; },
    elsewhere };
}

test("a pane's menu offers what can be done with the text in it", () => {
  assert.deepEqual(fixture({ selected: "host: example.com" }).open(), ["cut", "copy", "paste", "find"]);
  assert.deepEqual(fixture().open(), ["paste"]);
  assert.deepEqual(fixture({ selected: "hos", editable: false }).open(), ["copy"]);
  assert.deepEqual(fixture({ editable: false }).open(), []);
  // A right-click selects the word under it, before the editor knows.
  assert.deepEqual(fixture({ page: "example", editable: false }).open(), ["copy", "find"]);
  // A page that may not read the clipboard, and a row of results.
  assert.deepEqual(fixture({ readable: false }).open(), []);
  const f = fixture({ selected: "host" });
  assert.deepEqual(f.open(f.elsewhere), []);
});

test("Cut, Copy and Paste act on the selection in the editor", async () => {
  const f = fixture({ selected: "host: example.com" });
  f.open();
  await f.c.runMenuEdit("copy");
  assert.deepEqual([f.copied, f.edits], [["host: example.com"], []]);
  await f.c.runMenuEdit("cut");
  assert.deepEqual([f.copied.length, f.edits], [2, [{ inserted: "", userEvent: "delete.cut" }]]);
  await f.c.runMenuEdit("paste");
  assert.deepEqual(f.edits[1], { inserted: "typed 'x' --", userEvent: "input.paste" });
  assert.deepEqual(f.toasts, []);
});

test("a value that is selected is looked for in the whole session", async () => {
  const f = fixture({ selected: " 5f0c2f0e-77b1-4a51-9d0c-1a2b3c4d5e6f\n", editable: false });
  f.open();
  assert.equal(f.find.textContent, 'Find "5f0c2f0e-77b1-4a51-9d0c-…"');
  await f.c.runMenuEdit("find");
  assert.deepEqual([f.sought, f.copied, f.edits], [["5f0c2f0e-77b1-4a51-9d0c-1a2b3c4d5e6f"], [], []]);
  for (const [selected, offered] of [["abc", false], ["abcd", true], [" abc ", false], ["ab\ncd", false], ["a".repeat(200), true], ["a".repeat(201), false]]) {
    assert.equal(fixture({ selected, editable: false }).open().includes("find"), offered, selected);
  }
});

test("a refused read of the clipboard names the key that pastes", async () => {
  const f = fixture({ clipboard: null });
  f.open();
  await f.c.runMenuEdit("paste");
  assert.deepEqual([f.edits, f.toasts], [[], ["Could not read the clipboard. Press mod+v to paste."]]);
});

test("both menus start with the edits, hidden until there is something to do", () => {
  const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
  for (const [id, actions] of [["replayContextMenu", ["cut", "copy", "paste", "find"]], ["paneContextMenu", ["copy", "find"]]]) {
    const start = html.slice(html.indexOf(`id="${id}"`)).split("context-menu-divider")[0];
    assert.match(start, /class="context-menu-edits hidden"/);
    assert.deepEqual([...start.matchAll(/data-edit-action="(\w+)"/g)].map((match) => match[1]), actions);
  }
});
