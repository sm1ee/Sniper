// With the menu of a row open, the arrow keys moved the selection of the list
// behind it.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function fixture(names, open = true) {
  const document = { activeElement: null, querySelectorAll: () => (open ? [menu] : []) };
  const items = names.map((name) => ({ name, getClientRects: () => (name === "hidden" ? [] : [1]), focus() { document.activeElement = this; } }));
  const menu = { getClientRects: () => [1], querySelectorAll: () => items };
  const c = loadFunctions(["onOpenMenuKeydown"], { document, isEditableTarget: (target) => target !== "row", isSelectableTextTarget: (target) => target === "field" });
  return (key, extra = {}) => {
    const event = { key, target: document.activeElement || "row", taken: false, preventDefault() { this.taken = true; }, stopPropagation() {}, ...extra };
    c.onOpenMenuKeydown(event);
    return [document.activeElement?.name, event.taken];
  };
}

test("the arrow keys walk the items of an open menu, round its ends", () => {
  const press = fixture(["Copy", "hidden", "Send"]);
  assert.deepEqual(press("ArrowDown"), ["Copy", true]);
  assert.deepEqual(press("ArrowDown"), ["Send", true]);
  assert.deepEqual(press("ArrowDown"), ["Copy", true]);
  assert.deepEqual(press("ArrowUp"), ["Send", true]);
  assert.deepEqual(fixture(["Copy", "Send"])("ArrowUp"), ["Send", true]);
});

test("they stay with the list, a field and a chord otherwise", () => {
  assert.deepEqual(fixture(["Copy"], false)("ArrowDown"), [undefined, false]);
  assert.deepEqual(fixture(["Copy"])("ArrowDown", { target: "field" }), [undefined, false]);
  assert.deepEqual(fixture(["Copy"])("ArrowDown", { shiftKey: true }), [undefined, false]);
  assert.deepEqual(fixture(["Copy"])("Enter"), [undefined, false]);
});
