const test = require("node:test");
const assert = require("node:assert/strict");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function fixture({ ready = true, sizePx = 12 } = {}) {
  const calls = [];
  const context = loadFunctions(["textSizeStep", "changeTextSize", "clamp"], {
    state: { displaySettings: { sizePx, theme: "graphite" } },
    displaySettingsReady: ready,
    applyDisplaySettingsState: () => calls.push("apply"),
    hydrateDisplaySettingsForm: (options) => calls.push(["form", options.preserveDraft]),
    scheduleUiSettingsSave: () => calls.push("save"),
  });
  return { calls, context };
}
const press = (key, more = {}) => ({ key, code: "", metaKey: true, shiftKey: true, ctrlKey: false, altKey: false, ...more });

test("Shift and Command with plus or minus is a step in text size", () => {
  const { textSizeStep } = fixture().context;
  assert.deepEqual(["+", "=", "-", "_"].map((key) => textSizeStep(press(key))), [1, 1, -1, -1]);
  assert.equal(textSizeStep(press("+", { metaKey: false, ctrlKey: true })), 1);
  // A layout or an input method can give another character for the same keys.
  assert.deepEqual(["Equal", "Minus", "NumpadAdd", "NumpadSubtract"].map((code) => textSizeStep(press("", { code }))), [1, -1, 1, -1]);
  for (const event of [press("+", { shiftKey: false }), press("+", { metaKey: false }), press("+", { altKey: true }), press("0")]) {
    assert.equal(textSizeStep(event), 0);
  }
});

test("a step is shown at once and saved, and stops at the sizes Settings takes", () => {
  const f = fixture();
  f.context.changeTextSize(1);
  assert.equal(f.context.state.displaySettings.sizePx, 13);
  assert.deepEqual(f.calls, ["apply", ["form", true], "save"]);
  assert.equal(f.context.state.displaySettings.theme, "graphite");
  for (const [sizePx, step] of [[20, 1], [8, -1]]) {
    const end = fixture({ sizePx });
    end.context.changeTextSize(step);
    assert.equal(end.context.state.displaySettings.sizePx, sizePx);
    assert.deepEqual(end.calls, []);
  }
});

test("a step waits for the saved settings, which it would write over", () => {
  const f = fixture({ ready: false });
  f.context.changeTextSize(1);
  assert.equal(f.context.state.displaySettings.sizePx, 12);
  assert.deepEqual(f.calls, []);
});

test("every editor measures its lines again after a change of the text", () => {
  // Its line numbers stood where the old lines had been.
  const asked = [];
  const editors = ["request", "response"].map((name) => ({ viewState: {}, requestMeasure() { asked.push([name, this.viewState.mustMeasureContent]); } }));
  const c = loadFunctions(["applyDisplaySettingsState", "remeasureEditors"], {
    state: { displaySettings: { sizePx: 10, theme: "charcoal", uiFont: "plex", monoFont: "jetbrains" } },
    document: { documentElement: { style: { setProperty() {} } }, body: { dataset: {} }, querySelectorAll: () => editors },
    CM: { EditorView: { findFromDOM: (editor) => editor } },
  });
  c.applyDisplaySettingsState();
  assert.deepEqual(asked, [["request", "refresh"], ["response", "refresh"]]);
});
