// Appearance form drafts only. DOM and snapshots are synthetic; no app starts.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

function modal() {
  const classes = new Set(["hidden"]);
  return { classList: {
    add: name => classes.add(name), remove: name => classes.delete(name),
    contains: name => classes.has(name),
  } };
}
function fixture() {
  const state = {
    displaySettings: { sizePx: 12, theme: "paper", uiFont: "plex", monoFont: "jetbrains" },
    wsColumnWidths: {},
  };
  const rootStyles = new Map(), writes = [], restored = [];
  const opener = {}, close = {};
  const document = {
    activeElement: opener, getElementById: () => null,
    documentElement: { style: { setProperty: (key, value) => rootStyles.set(key, value) } },
    body: { dataset: {} },
  };
  close.focus = () => { document.activeElement = close; };
  const els = {
    displaySettingsModal: modal(), filterModal: modal(),
    openDisplaySettingsButton: opener, closeDisplaySettingsButton: close,
    displayThemeSelect: {}, displaySizeInput: { checkValidity: () => true, setAttribute() {} }, displaySizeHint: {}, displayUiFontSelect: {}, displayMonoFontSelect: {},
    displayRenderResourcesInput: {}, displayFindingsColorSelect: {},
    sessionSidebar: { classList: { remove() {} } },
  };
  const globals = {
    state, els, document, compareLoadGeneration: 0, displaySettingsReturnFocus: null,
    displaySettingsReady: true, pendingDisplaySettingsApply: null, displaySizeTyped: false,
    uiSettingsServerRevision: 0, uiSettingsDirty: false, uiSettingsSaveTimer: null,
    window: { clearTimeout() {} }, WS_COLUMN_RULES: {},
    DISPLAY_THEME_OPTIONS: new Set(["charcoal", "paper", "ivory"]),
    DISPLAY_UI_FONT_OPTIONS: new Set(["plex", "system", "notokr"]),
    DISPLAY_MONO_FONT_OPTIONS: new Set(["jetbrains", "sfmono", "plexmono"]),
    clamp: (value, min, max) => Math.min(max, Math.max(min, value)),
    renderShortcutReference() {}, remeasureEditors() {}, loadVulndataStatus() {}, selectSettingsTab() {}, renderSessionSidebar() {},
    restoreModalFocus: target => { restored.push(target); document.activeElement = target; },
    persistUiSettings: async () => { writes.push({ ...state.displaySettings }); },
    sanitizeHistoryColumnWidths: value => value || {}, sanitizeHistoryColumnOrder: value => value || [],
  };
  for (const name of [
    "sanitizeActiveTool", "sanitizeActiveProxyTab", "sanitizeHttpQuery", "sanitizeHttpMethod",
    "sanitizeHttpSortKey", "sanitizeHttpSortDirection", "sanitizeHttpFilterSettings",
    "sanitizeWorkbenchHeight", "sanitizeWorkbenchPaneWidths", "sanitizeWebsocketPaneWidth",
    "sanitizeServiceMapDetailWidth", "sanitizeSessionSidebarWidth", "applySessionSidebarWidth", "applyServiceMapDetailWidth",
    "sanitizeWebsocketQuery", "sanitizeWebsocketSortKey", "sanitizeWebsocketSortDirection",
    "sanitizeWebsocketStackHeight", "sanitizeWsReplayLeftWidth", "sanitizeWsReplayFrameDetailHeight",
  ]) globals[name] = value => value;
  for (const name of [
    "hydrateFilterForm", "syncColorTagFilterUI", "syncHttpInScopePill", "syncHttpCapturePill",
    "renderHistoryHeader", "applyHistoryColumnWidths", "applyWsColumnWidths", "updateWebsocketSortIndicators",
    "applySavedWorkbenchPaneWidths", "applySavedWebsocketPaneWidth", "applySavedWebsocketStackHeight",
    "applySavedWsReplayLayout", "applyWorkbenchStackHeight", "refreshHistoryFindings",
  ]) globals[name] = () => {};
  const context = loadFunctions([
    "createDefaultDisplaySettings", "sanitizeDisplaySettings", "openDisplaySettingsModal", "closeDisplaySettingsModal",
    "displaySettingsFormControls", "hydrateDisplaySettingsForm", "markDisplaySize",
    "saveDisplaySettingsFromForm", "saveDisplaySettings", "applyDisplaySettingsState", "retireFindingActionProgress", "invalidateFindingNavigation", "applyUiSettingsSnapshot",
    "updateUiSettingsServerRevision", "isModalVisible",
  ], globals);
  const remote = {
    server_revision: 7,
    display_settings: { size_px: 16, theme: "charcoal", ui_font: "notokr", mono_font: "plexmono" },
  };
  function type(size) { els.displaySizeInput.value = size; context.displaySizeTyped = true; }
  const values = () => [els.displayThemeSelect.value, els.displaySizeInput.value, els.displayUiFontSelect.value, els.displayMonoFontSelect.value];
  return { context, state, els, document, rootStyles, writes, restored, opener, remote, type, values };
}

test("reopening visible settings keeps the typed size and the focus", () => {
  const f = fixture(); f.context.openDisplaySettingsModal(); f.type("18");
  f.document.activeElement = f.els.displaySizeInput;
  f.context.openDisplaySettingsModal();
  assert.equal(f.els.displaySizeInput.value, "18");
  assert.equal(f.document.activeElement, f.els.displaySizeInput);
  assert.equal(f.context.displaySettingsReturnFocus, f.opener);
  assert.equal(f.writes.length, 0);
});

test("a background settings snapshot shows in the open window, but not over a size being typed", () => {
  const f = fixture(); f.context.openDisplaySettingsModal(); f.type("18");
  f.context.applyUiSettingsSnapshot(f.remote);
  assert.deepEqual(f.values(), ["charcoal", "18", "notokr", "plexmono"]);
  assert.equal(f.document.body.dataset.theme, "charcoal");
  assert.equal(f.rootStyles.get("--ui-root-size"), "16px");
  assert.equal(f.context.uiSettingsServerRevision, 7);
  assert.equal(f.writes.length, 0);
  f.context.saveDisplaySettingsFromForm();
  assert.deepEqual(f.writes, [{ sizePx: 18, theme: "charcoal", uiFont: "notokr", monoFont: "plexmono", renderResources: false, findingsColor: "severity" }]);
});

test("late startup hydration refreshes the appearance form", async () => {
  const f = fixture();
  f.context.takeOverAutoContentLength = () => {};
  f.context.loadUiSettings = async () => f.context.applyUiSettingsSnapshot(f.remote);
  const start = appSource.indexOf("  await loadUiSettings();");
  const end = appSource.indexOf("  await loadSessions();", start);
  assert.ok(start !== -1 && end > start);
  await vm.runInContext(`(async () => {${appSource.slice(start, end)}})()`, f.context);
  assert.deepEqual(f.values(), ["charcoal", "16", "notokr", "plexmono"]);
  assert.equal(f.document.body.dataset.theme, "charcoal");
});
