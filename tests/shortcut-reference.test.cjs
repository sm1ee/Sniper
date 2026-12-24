// Settings > Shortcuts: a pair of keys stands on one row, and what the keys do
// starts at one edge in every group.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

test("a pair of keys shares a row, and every group gives its keys the same room", () => {
  const style = {}, host = { childElementCount: 0, innerHTML: "", style: { setProperty: (name, value) => { style[name] = value; } } };
  loadFunctions(["renderShortcutReference", "formatShortcut", "escapeHtml"], {
    document: { getElementById: () => host },
    SHORTCUT_KEY_NAMES: { up: "↑", down: "↓", mod: "⌘", shift: "⇧" },
    SHORTCUT_REFERENCE: [["HTTP history", [["up / down", "Previous or next row"]]], ["Replay", [["shift+mod+t", "Reopen the closed tab"]]]],
  }).renderShortcutReference();
  assert.match(host.innerHTML, /<dt><kbd>↑<\/kbd> \/ <kbd>↓<\/kbd><\/dt>\s*<dd>Previous or next row<\/dd>/);
  assert.match(host.innerHTML, /<dt><kbd>⇧ \+ ⌘ \+ T<\/kbd><\/dt>/);
  assert.equal(style["--shortcut-keys"], "9ch");
});
