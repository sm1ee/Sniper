// Display initialization only: actual handlers, synthetic DOM/settings, and
// deferred fake requests. No app bootstrap, browser, server, or resource fetches.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");
const nextTurn = () => new Promise(resolve => setImmediate(resolve));
const plain = value => JSON.parse(JSON.stringify(value));
function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
const defaults = { size_px: 12, theme: "charcoal", ui_font: "plex", mono_font: "jetbrains", render_resources: false, findings_color: "severity" };
function snapshot(revision, display = {}) {
  return {
    ...(revision === undefined ? {} : { server_revision: revision }),
    display_settings: { ...defaults, ...display },
    active_tool: "proxy", active_proxy_tab: "http-history",
    history_column_widths: { host: 276 }, history_column_order: ["host"],
    workbench_height: 550, workbench_pane_widths: { request_percent: 42 },
    http_query: "", http_method: "", http_sort_key: "index", http_sort_direction: "desc",
    http_filter_settings: {
      in_scope_only: false, hide_without_responses: false, only_parameterized: false, only_notes: true,
      search_term: "", regex: false, case_sensitive: false, negative_search: false,
      mime: { html: true, script: true, json: true, css: true, image: true, websocket: true, other: true },
      status: { success: true, redirect: true, client_error: true, server_error: true, other: true },
      hidden_extensions: "png,ico,css,woff,woff2,ttf,svg,jpg,jpeg,gif", port: "", color_tags: [],
    },
    websocket_pane_width: null, websocket_query: "", websocket_sort_key: "started_at",
    websocket_sort_direction: "desc", websocket_in_scope_only: false, websocket_live_only: false,
    websocket_stack_height: null, ws_replay_left_width: null, ws_replay_frame_detail_height: null,
  };
}
const nondefault = { size_px: 16, theme: "paper", ui_font: "notokr", mono_font: "plexmono", render_resources: true, findings_color: "purple" };

function fixture() {
  const requests = [], timers = new Map(), errors = [], notices = [], styles = new Map();
  let timerId = 0, redraws = 0;
  const document = {
    activeElement: null, getElementById: () => null,
    body: { dataset: {} }, documentElement: { style: { setProperty: (key, value) => styles.set(key, value) } },
  };
  function node(tagName = "BUTTON") {
    const handlers = new Map(), classes = new Set();
    const control = {
      tagName, type: "button", checked: false, value: "", disabled: false, textContent: "",
      children: [], tabIndex: 0, isConnected: true,
      classList: {
        add: value => classes.add(value), remove: value => classes.delete(value), contains: value => classes.has(value),
        toggle(value, force = !classes.has(value)) { if (force) classes.add(value); else classes.delete(value); },
      },
      addEventListener(type, callback) {
        if (!handlers.has(type)) handlers.set(type, []);
        handlers.get(type).push(callback);
      },
      dispatch(type) { handlers.get(type)?.forEach(callback => callback({ target: control })); },
      click() { if (!control.disabled) control.dispatch("click"); },
      focus() { document.activeElement = control; },
      contains: target => control === target || control.children.includes(target),
    };
    return control;
  }
  const els = {};
  for (const name of ["openDisplaySettingsButton", "closeDisplaySettingsButton", "applyDisplaySettingsButton", "resetDisplaySettingsButton", "retryDisplaySettingsButton", "displaySettingsLoadStatus"]) els[name] = node();
  for (const name of ["displayThemeSelect", "displayUiFontSelect", "displayMonoFontSelect", "displayFindingsColorSelect"]) els[name] = node("SELECT");
  els.displaySizeInput = node("INPUT"); els.displaySizeInput.type = "number";
  els.displaySizeInput.reportValidity = () => true;
  els.displayRenderResourcesInput = node("INPUT"); els.displayRenderResourcesInput.type = "checkbox";
  for (const name of ["displaySettingsModal", "filterModal", "curlImportModal"]) {
    els[name] = node("DIV"); els[name].classList.add("hidden");
  }
  els.displaySettingsModal.children = Object.values(els);
  document.activeElement = els.openDisplaySettingsButton;
  const state = {
    displaySettings: { sizePx: 12, theme: "charcoal", uiFont: "plex", monoFont: "jetbrains", renderResources: false },
    historyColumnWidths: {}, historyColumnOrder: [], wsColumnWidths: {}, workbenchPaneWidths: {},
  };
  const globals = {
    state, els, document, closeScannerSettings() {}, displaySettingsPreviewActive: false, compareLoadGeneration: 0, displaySettingsReturnFocus: null,
    displaySettingsEditedControls: new Set(), displaySettingsReady: false, pendingDisplaySettingsApply: null,
    uiSettingsLoadState: "loading", uiSettingsLoadPromise: null,
    uiSettingsInitialPostGeneration: 0, uiSettingsInitialPostRevision: 0,
    uiSettingsClientId: "fixture-local", uiSettingsSaveVersion: 0, uiSettingsServerRevision: 0,
    uiSettingsSaveTimer: null, uiSettingsDirty: false, uiSettingsInFlight: false,
    uiSettingsSavePromise: null, lastUiSettingsPayload: null, activeConfirmDialog: null,
    WS_COLUMN_RULES: {}, console: { error: error => errors.push(error) },
    showToast: (...notice) => notices.push(notice),
    DISPLAY_THEME_OPTIONS: new Set(["charcoal", "paper", "ivory"]),
    DISPLAY_UI_FONT_OPTIONS: new Set(["plex", "system", "notokr"]),
    DISPLAY_MONO_FONT_OPTIONS: new Set(["jetbrains", "sfmono", "plexmono"]),
    clamp: (value, min, max) => Math.min(max, Math.max(min, value)),
    window: {
      clearTimeout: id => timers.delete(id),
      setTimeout(callback, delay) { const id = ++timerId; timers.set(id, { callback, delay }); return id; },
    },
    fetch(url, options) {
      assert.equal(url, "/api/ui-settings");
      assert.ok(!options || options.method === "POST");
      const request = { ...deferred(), options }; requests.push(request); return request.promise;
    },
    restoreModalFocus: target => target?.focus(), renderShortcutReference() {}, remeasureEditors() {}, loadVulndataStatus() {}, selectSettingsTab() {},
    redrawResponsePreviews: () => redraws++,
    serializeHttpFilterSettings: () => state.filterSettings || {},
    serializeWorkbenchPaneWidths: () => state.workbenchPaneWidths,
  };
  for (const name of [
    "sanitizeActiveTool", "sanitizeActiveProxyTab", "sanitizeHttpQuery", "sanitizeHttpMethod",
    "sanitizeHttpSortKey", "sanitizeHttpSortDirection", "sanitizeHttpFilterSettings",
    "sanitizeHistoryColumnWidths", "sanitizeHistoryColumnOrder", "sanitizeWorkbenchHeight",
    "sanitizeWorkbenchPaneWidths", "sanitizeWebsocketPaneWidth", "sanitizeServiceMapDetailWidth", "sanitizeSessionSidebarWidth", "applySessionSidebarWidth", "applyServiceMapDetailWidth", "sanitizeWebsocketQuery",
    "sanitizeWebsocketSortKey", "sanitizeWebsocketSortDirection", "sanitizeWebsocketStackHeight",
    "sanitizeWsReplayLeftWidth", "sanitizeWsReplayFrameDetailHeight",
  ]) globals[name] = value => value;
  globals.sanitizeHistoryColumnOrder = value => value || [];
  for (const name of [
    "hydrateFilterForm", "syncColorTagFilterUI", "syncHttpInScopePill", "syncHttpCapturePill",
    "renderHistoryHeader", "applyHistoryColumnWidths", "applyWsColumnWidths", "updateWebsocketSortIndicators",
    "applySavedWorkbenchPaneWidths", "applySavedWebsocketPaneWidth", "applySavedWebsocketStackHeight",
    "applySavedWsReplayLayout", "applyWorkbenchStackHeight", "closeFilterModal", "applyFilterSettings", "closeCurlImportModal",
    "refreshHistoryFindings",
  ]) globals[name] = () => {};
  const names = [
    "createDefaultDisplaySettings", "sanitizeDisplaySettings", "openDisplaySettingsModal", "closeDisplaySettingsModal",
    "hydrateDisplaySettingsForm", "collectDisplaySettingsFormValues", "previewDisplaySettingsFromForm",
    "saveDisplaySettingsFromForm", "applyDisplaySettingsState", "retireFindingActionProgress", "invalidateFindingNavigation", "applyUiSettingsSnapshot", "loadUiSettings",
    "updateUiSettingsServerRevision", "isModalVisible", "getActiveModalAction", "persistUiSettings",
    "setActiveTool", "setActiveProxyTab",
    "snapshotUiSettings", "nextUiSettingsSnapshot", "scheduleUiSettingsSave", "scheduleUiSettingsRetry",
  ];
  names.push("displaySettingsFormControls", "updateDisplaySettingsReadiness", "isUiSettingsLoadSnapshot");
  const context = loadFunctions(names, globals);
  const start = appSource.indexOf('  els.applyDisplaySettingsButton.addEventListener("click",');
  const end = appSource.indexOf('\n  onClickWithProgress(els.openCertFolderButton', start);
  assert.ok(start >= 0 && end > start);
  vm.runInContext(appSource.slice(start, end), context);
  document.addEventListener = (_, handler) => { context.keydown = handler; };
  const keyStart = appSource.indexOf('  document.addEventListener("keydown", (event) => {\n    const activeModalAction');
  const keyEnd = appSource.indexOf('    if (\n      !event.defaultPrevented', keyStart);
  vm.runInContext(appSource.slice(keyStart, keyEnd) + "  });", context);
  context.applyDisplaySettingsState();
  const key = (key, target = els.displaySizeInput) => context.keydown({
    key, target, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; },
  });
  const payload = index => JSON.parse(requests[index].options.body);
  const respond = (index, body) => requests[index].resolve({ ok: true, json: async () => body });
  const succeed = (index, revision = 8) => respond(index, { ...payload(index), server_revision: revision });
  function edit(name, value, event = "change") {
    const control = els[name]; control[name === "displayRenderResourcesInput" ? "checked" : "value"] = value; control.dispatch(event);
  }
  function runTimers() { for (const [id, timer] of [...timers]) { timers.delete(id); timer.callback(); } }
  async function ready(body = snapshot(7, nondefault)) { const loading = context.loadUiSettings(); respond(requests.length - 1, body); await loading; }
  return { context, state, els, document, requests, timers, errors, notices, styles, key, payload, respond, succeed, edit, runTimers, ready, get redraws() { return redraws; } };
}

for (const [label, initial] of [
  ["omitted-zero defaults", snapshot(undefined)], ["existing revision", snapshot(7, nondefault)],
  ["nondefault legacy revision zero", snapshot(undefined, nondefault)],
]) {
  for (const action of ["click", "keyboard", "handler"]) {
    test(`${label}: pending GET blocks ${action} Apply without changing committed settings`, async () => {
      const f = fixture(), loading = f.context.loadUiSettings();
      f.context.openDisplaySettingsModal(); f.edit("displayThemeSelect", "ivory");
      const before = plain(f.state.displaySettings);
      if (action === "click") f.els.applyDisplaySettingsButton.click();
      if (action === "keyboard") f.key("Enter");
      if (action === "handler") f.context.saveDisplaySettingsFromForm();
      assert.equal(f.requests.length, 1, "Only the initial GET may run");
      assert.equal(f.context.uiSettingsSaveVersion, 0);
      assert.equal(f.context.uiSettingsDirty, false);
      assert.deepEqual(plain(f.state.displaySettings), before);
      assert.equal(f.context.isModalVisible(f.els.displaySettingsModal), true);
      assert.equal(f.els.applyDisplaySettingsButton.disabled, true);
      f.respond(0, initial); await loading;
      assert.equal(f.els.applyDisplaySettingsButton.disabled, false);
      assert.equal(f.els.displayThemeSelect.value, "ivory");
      assert.equal(f.els.displaySizeInput.value, String(initial.display_settings.size_px));
      assert.equal(f.els.displayUiFontSelect.value, initial.display_settings.ui_font);
      assert.equal(f.els.displayMonoFontSelect.value, initial.display_settings.mono_font);
      assert.equal(f.els.displayRenderResourcesInput.checked, initial.display_settings.render_resources);
      f.els.applyDisplaySettingsButton.click();
      assert.equal(f.requests.length, 2); assert.equal(f.context.uiSettingsSaveVersion, 1);
      assert.deepEqual(f.payload(1).display_settings, { ...initial.display_settings, theme: "ivory" });
      assert.equal(f.payload(1).server_revision, initial.server_revision || 0);
      assert.deepEqual(f.payload(1).history_column_widths, initial.history_column_widths);
      assert.deepEqual(f.payload(1).http_filter_settings, initial.http_filter_settings);
      assert.equal(f.payload(1).workbench_height, 550);
      f.succeed(1); await nextTurn();
    });
  }
}

test("omitted optional layout fields and sanitized legacy Display fields remain compatible", async () => {
  const f = fixture(), initial = snapshot(undefined);
  delete initial.history_column_order; delete initial.workbench_pane_widths;
  // JSON-safe unknown Display values still use the existing sanitization.
  initial.display_settings = { theme: "old-theme", ui_font: "old-font", size_px: 25 };
  await f.ready(initial); f.context.openDisplaySettingsModal();
  assert.equal(f.els.applyDisplaySettingsButton.disabled, false);
  assert.equal(f.els.displayThemeSelect.value, "charcoal"); assert.equal(f.els.displaySizeInput.value, "20");
  assert.equal(f.els.displayUiFontSelect.value, "plex"); assert.equal(f.els.displayMonoFontSelect.value, "jetbrains");
  assert.equal(f.els.displayRenderResourcesInput.checked, false); assert.equal(f.requests.length, 1);
});

for (const [control, away, back, field] of [
  ["displayThemeSelect", "ivory", "charcoal", "theme"], ["displaySizeInput", "18", "12", "size_px"],
  ["displayUiFontSelect", "system", "plex", "ui_font"], ["displayMonoFontSelect", "sfmono", "jetbrains", "mono_font"],
  ["displayRenderResourcesInput", true, false, "render_resources"],
]) {
  test(`initial hydration preserves an explicit ${control} edit back to default`, async () => {
    const f = fixture(), loading = f.context.loadUiSettings(); f.context.openDisplaySettingsModal();
    f.edit(control, away, "input"); f.edit(control, back, "change");
    f.respond(0, snapshot(7, nondefault)); await loading;
    const values = plain(f.context.collectDisplaySettingsFormValues());
    const wire = { size_px: values.sizePx, theme: values.theme, ui_font: values.uiFont, mono_font: values.monoFont, render_resources: values.renderResources, findings_color: values.findingsColor };
    assert.deepEqual(wire, { ...nondefault, [field]: defaults[field] });
    assert.equal(f.requests.length, 1); assert.equal(f.redraws, 0);
  });
}

test("Reset marks all Display fields without applying or loading resources", async () => {
  const f = fixture(), loading = f.context.loadUiSettings(); f.context.openDisplaySettingsModal();
  f.els.resetDisplaySettingsButton.click();
  f.respond(0, snapshot(7, nondefault)); await loading;
  assert.deepEqual(plain(f.context.collectDisplaySettingsFormValues()), { sizePx: 12, theme: "charcoal", uiFont: "plex", monoFont: "jetbrains", renderResources: false, findingsColor: "severity" });
  assert.equal(f.document.body.dataset.theme, "charcoal"); assert.equal(f.styles.get("--ui-root-size"), "16px");
  assert.equal(f.requests.length, 1); assert.equal(f.redraws, 0);
  f.key("Escape");
  assert.equal(f.context.displaySettingsEditedControls.size, 0);
  assert.equal(f.document.body.dataset.theme, "paper");
  f.context.openDisplaySettingsModal(); assert.equal(f.els.displayRenderResourcesInput.checked, true);
});

for (const action of ["Apply", "Enter"]) {
  test(`${action} leaves an invalid text size and the rest of the draft open for correction`, async () => {
    const f = fixture();
    await f.ready();
    f.context.openDisplaySettingsModal();
    f.edit("displayThemeSelect", "ivory");
    f.edit("displaySizeInput", "", "input");
    f.els.displaySizeInput.reportValidity = () => false;
    if (action === "Enter") f.key("Enter");
    else f.els.applyDisplaySettingsButton.click();
    assert.equal(f.requests.length, 1);
    assert.equal(f.context.isModalVisible(f.els.displaySettingsModal), true);
    assert.equal(f.els.displaySizeInput.value, "");
    assert.equal(f.state.displaySettings.sizePx, 16);
    assert.equal(f.state.displaySettings.theme, "paper");
    assert.equal(f.document.body.dataset.theme, "ivory");
    f.els.displaySizeInput.reportValidity = () => true;
    f.edit("displaySizeInput", "14", "input");
    f.key("Enter");
    assert.deepEqual(f.payload(1).display_settings, { ...nondefault, theme: "ivory", size_px: 14 });
    f.succeed(1);
    await nextTurn();
  });
}

test("applying an unchanged preview closes Settings without writing it again", async () => {
  const f = fixture();
  await f.ready();
  f.context.openDisplaySettingsModal();
  f.edit("displayThemeSelect", "ivory");
  f.edit("displayThemeSelect", "paper");
  f.els.applyDisplaySettingsButton.click();
  assert.equal(f.context.isModalVisible(f.els.displaySettingsModal), false);
  assert.equal(f.document.activeElement, f.els.openDisplaySettingsButton);
  assert.equal(f.requests.length, 1);
  assert.equal(f.context.pendingDisplaySettingsApply, null);
});

test("Retry keeps keyboard focus in Settings without stealing it on completion", async () => {
  const f = fixture(), first = f.context.loadUiSettings();
  f.context.openDisplaySettingsModal();
  f.requests[0].reject(new Error("offline"));
  await first;
  f.els.retryDisplaySettingsButton.focus();
  f.els.retryDisplaySettingsButton.click();
  assert.equal(f.document.activeElement, f.els.displayThemeSelect);
  f.els.displaySizeInput.focus();
  f.respond(1, snapshot(1));
  await nextTurn();
  assert.equal(f.document.activeElement, f.els.displaySizeInput);
});

test("size-only draft remains unpreviewed through hydration and redundant open", async () => {
  const f = fixture(), loading = f.context.loadUiSettings(); f.context.openDisplaySettingsModal();
  f.edit("displaySizeInput", "1", "input"); f.els.displaySizeInput.focus();
  f.context.openDisplaySettingsModal();
  assert.equal(f.document.activeElement, f.els.displaySizeInput);
  f.respond(0, snapshot(7, nondefault)); await loading;
  assert.equal(f.els.displaySizeInput.value, "1"); assert.equal(f.context.displaySettingsPreviewActive, false);
  assert.equal(f.styles.get("--ui-root-size"), "16px"); assert.equal(f.document.body.dataset.theme, "paper");
  f.context.closeDisplaySettingsModal(); f.context.openDisplaySettingsModal();
  assert.equal(f.els.displaySizeInput.value, "16"); assert.equal(f.context.displaySettingsEditedControls.size, 0);
});

test("Cancel before hydration clears edits; a reopened untouched form receives saved values", async () => {
  const f = fixture(), loading = f.context.loadUiSettings(); f.context.openDisplaySettingsModal();
  f.edit("displayThemeSelect", "ivory"); f.context.closeDisplaySettingsModal();
  f.context.openDisplaySettingsModal(); f.respond(0, snapshot(7, nondefault)); await loading;
  assert.equal(f.els.displayThemeSelect.value, "paper"); assert.equal(f.els.displaySizeInput.value, "16");
  assert.equal(f.context.displaySettingsEditedControls.size, 0); assert.equal(f.requests.length, 1);
});

const failures = [
  ["network", null], ["HTTP", null], ["JSON", null],
  ...[null, [], "settings", 42, false, {}, { display_settings: null }, { display_settings: [] }, { display_settings: "settings" }].map((body, i) => [`shape ${i}`, body]),
  ...[{ server_revision: null }, { server_revision: "7" }, { server_revision: -1 }, { server_revision: 1.5 }, { server_revision: Number.MAX_SAFE_INTEGER + 1 }, { server_revision: true },
    { client_version: null }, { client_version: -1 }, { client_version: "2" }, { client_version: 1.5 },
    { client_version: Number.MAX_SAFE_INTEGER + 1 }, { client_id: null }, { client_id: 42 }].map((meta, i) => [`metadata ${i}`, { ...snapshot(7), ...meta }]),
];
for (const [kind, body] of failures) {
  test(`initial ${kind} failure retains the draft and offers a single-flight, read-only Retry`, async () => {
    const f = fixture(), loading = f.context.loadUiSettings(); f.context.openDisplaySettingsModal();
    f.edit("displayThemeSelect", "ivory");
    const before = plain(f.state);
    if (kind === "network") f.requests[0].reject(new Error("synthetic unavailable"));
    else if (kind === "HTTP") f.requests[0].resolve({ ok: false, text: async () => "synthetic unavailable" });
    else if (kind === "JSON") f.requests[0].resolve({ ok: true, json: async () => { throw new Error("synthetic JSON"); } });
    else f.respond(0, body);
    await loading;
    assert.deepEqual(plain(f.state), before, "An invalid GET must not change committed preferences");
    assert.equal(f.els.applyDisplaySettingsButton.disabled, true);
    assert.match(f.els.displaySettingsLoadStatus.textContent, /load|retry/i);
    assert.equal(f.els.retryDisplaySettingsButton.disabled, false);
    assert.equal(f.els.retryDisplaySettingsButton.classList.contains("hidden"), false);
    f.key("Enter"); assert.equal(f.requests.length, 1);
    f.els.retryDisplaySettingsButton.click(); f.els.retryDisplaySettingsButton.click();
    const retry = f.context.loadUiSettings();
    assert.equal(f.requests.length, 2); assert.equal(f.els.retryDisplaySettingsButton.disabled, true);
    assert.equal(f.els.displayThemeSelect.value, "ivory");
    f.respond(1, snapshot(undefined, nondefault)); await retry;
    assert.equal(f.els.applyDisplaySettingsButton.disabled, false);
    assert.equal(f.els.displayThemeSelect.value, "ivory"); assert.equal(f.els.displayUiFontSelect.value, "notokr");
    assert.equal(f.requests.length, 2, "Retry must never submit the draft");
    assert.equal(f.context.uiSettingsSaveVersion, 0); assert.equal(f.context.uiSettingsDirty, false);
  });
}

test("repeated initial reads share one pending request; repeated failures preserve the draft", async () => {
  const f = fixture(), first = f.context.loadUiSettings(), second = f.context.loadUiSettings();
  assert.equal(f.requests.length, 1); f.context.openDisplaySettingsModal(); f.edit("displaySizeInput", "18", "input");
  f.requests[0].reject(new Error("synthetic first failure")); await Promise.all([first, second]);
  f.els.retryDisplaySettingsButton.click(); f.requests[1].reject(new Error("synthetic second failure")); await nextTurn();
  assert.equal(f.els.displaySizeInput.value, "18"); assert.equal(f.els.applyDisplaySettingsButton.disabled, true);
  f.els.retryDisplaySettingsButton.click(); f.respond(2, snapshot(7, nondefault)); await nextTurn();
  assert.equal(f.els.displaySizeInput.value, "18"); assert.equal(f.requests.length, 3);
});

for (const response of ["accepted", "conflict"]) {
  for (const first of ["GET", "POST"]) {
    test(`preexisting ${response} POST finishing ${first === "POST" ? "before" : "after"} GET cannot consume a Display Apply`, async () => {
      const f = fixture(), loading = f.context.loadUiSettings(); f.context.openDisplaySettingsModal(); f.edit("displayThemeSelect", "ivory");
      f.state.workbenchHeight = 600; f.context.uiSettingsDirty = true;
      const saving = f.context.persistUiSettings();
      const winner = response === "accepted" ? { ...f.payload(1), server_revision: 8 } : { ...snapshot(8, nondefault), client_id: "fixture-other", client_version: 3 };
      if (first === "GET") {
        f.respond(0, snapshot(7, nondefault)); await nextTurn();
        assert.equal(f.els.applyDisplaySettingsButton.disabled, true);
        assert.equal(f.context.uiSettingsLoadState, "waiting");
        f.key("Enter"); assert.equal(f.requests.length, 2); assert.equal(f.context.uiSettingsSaveVersion, 1);
        assert.equal(f.context.isModalVisible(f.els.displaySettingsModal), true);
        f.respond(1, winner); await saving; await loading;
      } else {
        f.respond(1, winner); await saving;
        assert.equal(f.els.applyDisplaySettingsButton.disabled, true);
        // Real default responses omit revision 0, rather than encoding it.
        f.respond(0, snapshot(undefined)); await loading;
        assert.equal(f.context.uiSettingsServerRevision, 8);
        assert.equal(f.state.workbenchHeight, winner.workbench_height);
      }
      assert.equal(f.context.uiSettingsLoadState, "failed");
      assert.equal(f.els.applyDisplaySettingsButton.disabled, true);
      assert.equal(f.els.displayThemeSelect.value, "ivory");
      const retry = f.context.loadUiSettings(); f.respond(2, winner); await retry;
      assert.equal(f.requests.length, 3, "A fresh read must not submit the draft");
      assert.equal(f.els.applyDisplaySettingsButton.disabled, false);
      assert.equal(f.els.displayThemeSelect.value, "ivory");
      f.context.saveDisplaySettingsFromForm();
      assert.equal(f.payload(3).display_settings.theme, "ivory");
      assert.equal(f.payload(3).server_revision, 8);
      assert.equal(f.payload(3).display_settings.ui_font, winner.display_settings.ui_font);
      f.succeed(3, 9); await nextTurn();
    });
  }
}

for (const getFirst of [false, true]) {
  test(`preexisting POST failure ${getFirst ? "after" : "before"} GET requires a fresh read before Display can replace its retry`, async () => {
    const f = fixture(), loading = f.context.loadUiSettings(); f.context.openDisplaySettingsModal(); f.edit("displayThemeSelect", "ivory");
    f.context.uiSettingsDirty = true; const saving = f.context.persistUiSettings();
    const rejected = assert.rejects(saving, /synthetic/);
    if (getFirst) { f.respond(0, snapshot(7, nondefault)); await nextTurn(); assert.equal(f.els.applyDisplaySettingsButton.disabled, true); }
    f.requests[1].reject(new Error("synthetic unavailable")); await rejected;
    if (!getFirst) f.respond(0, snapshot(7, nondefault));
    await loading;
    assert.equal(f.timers.size, 1); assert.equal(f.els.applyDisplaySettingsButton.disabled, true);
    assert.equal(f.context.uiSettingsLoadState, "failed");
    const retry = f.context.loadUiSettings(); f.respond(2, snapshot(7, nondefault)); await retry;
    assert.equal(f.els.applyDisplaySettingsButton.disabled, false);
    f.context.saveDisplaySettingsFromForm(); assert.equal(f.timers.size, 0);
    assert.equal(f.payload(3).display_settings.theme, "ivory"); assert.equal(f.payload(3).display_settings.ui_font, "notokr");
    f.succeed(3); await nextTurn(); assert.equal(f.context.uiSettingsDirty, false);
  });
}

test("an already-running retry also holds the initialization gate until its conflict settles", async () => {
  const f = fixture(), loading = f.context.loadUiSettings(); f.context.openDisplaySettingsModal(); f.edit("displayThemeSelect", "ivory");
  f.context.uiSettingsDirty = true; const saving = f.context.persistUiSettings(); const rejected = assert.rejects(saving);
  f.requests[1].reject(new Error("synthetic unavailable")); await rejected; f.runTimers();
  f.respond(0, snapshot(7, nondefault)); await nextTurn();
  assert.equal(f.els.applyDisplaySettingsButton.disabled, true); f.key("Enter"); assert.equal(f.requests.length, 3);
  f.respond(2, { ...snapshot(8, nondefault), client_id: "fixture-other", client_version: 4 }); await loading;
  assert.equal(f.els.applyDisplaySettingsButton.disabled, true);
  const retry = f.context.loadUiSettings(); f.respond(3, snapshot(8, nondefault)); await retry;
  assert.equal(f.els.applyDisplaySettingsButton.disabled, false); assert.equal(f.els.displayThemeSelect.value, "ivory");
  assert.equal(f.els.displayMonoFontSelect.value, "plexmono");
});

for (const failure of ["HTTP", "JSON", "shape", "metadata"]) {
  test(`a pre-initialization POST ${failure} failure makes the overlapping GET ambiguous`, async () => {
    const f = fixture(), loading = f.context.loadUiSettings();
    f.context.openDisplaySettingsModal(); f.edit("displaySizeInput", "18", "input");
    f.context.uiSettingsDirty = true; const saving = f.context.persistUiSettings();
    const rejected = assert.rejects(saving);
    if (failure === "HTTP") f.requests[1].resolve({ ok: false, text: async () => "synthetic unavailable" });
    if (failure === "JSON") f.requests[1].resolve({ ok: true, json: async () => { throw new Error("synthetic unavailable"); } });
    if (failure === "shape") f.respond(1, []);
    if (failure === "metadata") f.respond(1, { server_revision: "8" });
    await rejected; f.respond(0, snapshot(undefined)); await loading;
    assert.equal(f.context.uiSettingsLoadState, "failed");
    assert.equal(f.els.applyDisplaySettingsButton.disabled, true);
    assert.equal(f.context.uiSettingsInitialPostRevision, 0);
    assert.equal(f.els.displaySizeInput.value, "18");
    const retry = f.context.loadUiSettings(); f.respond(2, snapshot(8, nondefault)); await retry;
    assert.equal(f.els.applyDisplaySettingsButton.disabled, false);
    assert.equal(f.els.displaySizeInput.value, "18");
    assert.equal(f.els.displayUiFontSelect.value, "notokr"); assert.equal(f.requests.length, 3);
  });
}

for (const shape of ["compatible", "incompatible", "partial"]) {
  test(`an equal-revision ${shape} POST overlap also requires a clean GET`, async () => {
    const f = fixture(), loading = f.context.loadUiSettings();
    f.context.openDisplaySettingsModal(); f.edit("displayThemeSelect", "ivory");
    f.context.uiSettingsDirty = true; const saving = f.context.persistUiSettings();
    const response = shape === "partial" ? { server_revision: 0 }
      : { ...snapshot(0, shape === "incompatible" ? nondefault : {}), client_id: "fixture-other", client_version: 1 };
    f.respond(1, response); await saving;
    const before = plain(f.state);
    f.respond(0, snapshot(undefined)); await loading;
    assert.equal(f.context.uiSettingsLoadState, "failed");
    assert.deepEqual(plain(f.state), before, "An ambiguous GET must not mutate any committed baseline");
    const retry = f.context.loadUiSettings(); f.respond(2, snapshot(undefined, nondefault)); await retry;
    assert.equal(f.els.applyDisplaySettingsButton.disabled, false);
    assert.equal(f.els.displayThemeSelect.value, "ivory"); assert.equal(f.els.displayUiFontSelect.value, "notokr");
    assert.equal(f.state.workbenchHeight, 550); assert.equal(f.requests.length, 3);
  });
}

test("the valid POST revision floor survives failed reads and retries", async () => {
  const f = fixture(); f.context.uiSettingsDirty = true; const saving = f.context.persistUiSettings();
  f.succeed(0, 8); await saving;
  for (const revision of [undefined, 7]) {
    const loading = f.context.loadUiSettings(); f.respond(f.requests.length - 1, snapshot(revision, nondefault)); await loading;
    assert.equal(f.context.uiSettingsLoadState, "failed"); assert.equal(f.els.applyDisplaySettingsButton.disabled, true);
    assert.equal(f.context.uiSettingsInitialPostRevision, 8);
  }
  const retry = f.context.loadUiSettings(); f.respond(3, snapshot(8, nondefault)); await retry;
  assert.equal(f.els.applyDisplaySettingsButton.disabled, false); assert.equal(f.context.uiSettingsServerRevision, 8);
  assert.equal(f.context.uiSettingsSaveVersion, 1); assert.equal(f.requests.length, 4);
});

test("an unsafe POST revision cannot become an initialization revision floor", async () => {
  const f = fixture(), loading = f.context.loadUiSettings();
  f.context.uiSettingsDirty = true; const saving = f.context.persistUiSettings();
  f.succeed(1, Number.MAX_SAFE_INTEGER + 1);
  await assert.rejects(saving, /Invalid UI settings/);
  assert.equal(f.context.uiSettingsServerRevision, 0);
  f.respond(0, snapshot(undefined)); await loading;
  assert.equal(f.context.uiSettingsLoadState, "failed");
  assert.equal(f.context.uiSettingsInitialPostRevision, 0);
});

test("POST completion during GET JSON parsing is also detected", async () => {
  const f = fixture(), body = deferred(), loading = f.context.loadUiSettings();
  f.requests[0].resolve({ ok: true, json: () => body.promise }); await nextTurn();
  f.context.uiSettingsDirty = true; const saving = f.context.persistUiSettings(); f.succeed(1, 8); await saving;
  body.resolve(snapshot(7, nondefault)); await loading;
  assert.equal(f.context.uiSettingsLoadState, "failed"); assert.equal(f.els.applyDisplaySettingsButton.disabled, true);
});

test("ready Display still queues repeated Apply in order and preserves normal server-wins conflicts", async () => {
  const f = fixture(); await f.ready(); f.context.openDisplaySettingsModal(); f.edit("displayThemeSelect", "ivory");
  f.context.saveDisplaySettingsFromForm(); assert.equal(f.context.displaySettingsEditedControls.size, 0);
  f.context.openDisplaySettingsModal(); f.edit("displaySizeInput", "18", "input"); f.context.saveDisplaySettingsFromForm();
  assert.equal(f.requests.length, 2); assert.equal(f.els.applyDisplaySettingsButton.disabled, false);
  f.succeed(1, 8); await nextTurn();
  assert.equal(f.payload(2).display_settings.theme, "ivory"); assert.equal(f.payload(2).display_settings.size_px, 18);
  assert.equal(f.payload(2).client_version, 2); assert.equal(f.payload(2).server_revision, 8);
  f.respond(2, { ...snapshot(9, nondefault), client_id: "fixture-other", client_version: 4 }); await nextTurn();
  assert.equal(f.state.displaySettings.theme, "paper"); assert.equal(f.state.displaySettings.sizePx, 16);
  assert.equal(f.context.uiSettingsDirty, false); assert.equal(f.context.uiSettingsSavePromise, null);
});

test("Display requires a whole text size from 8 to 20 px", () => {
  const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
  const input = html.match(/<input\b[^>]*id="displaySizeInput"[^>]*>/)?.[0];
  assert.match(input, /\brequired\b/);
  for (const attr of ['type="number"', 'min="8"', 'max="20"', 'step="1"']) {
    assert.ok(input.includes(attr), attr);
  }
});

test("Display loading and Retry are accessible, and Apply starts disabled in markup", () => {
  const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
  assert.match(html, /<[^>]+id="displaySettingsLoadStatus"[^>]+role="status"/);
  assert.match(html, /<button[^>]+id="retryDisplaySettingsButton"[^>]+type="button"/);
  assert.match(html, /<button[^>]+id="applyDisplaySettingsButton"[^>]+disabled/);
});

// Explicit Apply feedback must follow each acknowledged Display payload rather
// than the whole settings loop, which can also contain unrelated layout saves.
const displaySaveWarning = "Display settings not confirmed. Retrying…";
function applyDisplay(f, theme = "ivory") {
  f.context.openDisplaySettingsModal();
  f.edit("displayThemeSelect", theme);
  f.context.saveDisplaySettingsFromForm();
}
function failDisplaySave(f, index, failure = "network") {
  const privateDetail = "synthetic private /example/settings.json response detail";
  if (failure === "network") f.requests[index].reject(new Error(privateDetail));
  if (failure === "HTTP") f.requests[index].resolve({ ok: false, text: async () => privateDetail });
  if (failure === "malformed JSON") f.requests[index].resolve({ ok: true, json: async () => { throw new Error(privateDetail); } });
  if (failure === "invalid shape") f.respond(index, []);
  if (failure === "invalid metadata") f.respond(index, { server_revision: "8" });
}
function assertDisplayWarning(f, count = 1) {
  assert.equal(f.notices.length, count);
  for (const [message, type] of f.notices) {
    assert.equal(message, displaySaveWarning, "Only static text may reach the warning");
    assert.equal(type, "warning");
  }
}

for (const failure of ["network", "HTTP", "malformed JSON", "invalid shape", "invalid metadata"]) {
  test(`explicit Display Apply warns after ${failure} failure without undoing appearance or retry`, async () => {
    const f = fixture(); await f.ready(); applyDisplay(f);
    assert.equal(f.context.isModalVisible(f.els.displaySettingsModal), false, "Apply closes normally before its response");
    failDisplaySave(f, 1, failure); await nextTurn();
    assertDisplayWarning(f);
    assert.equal(f.state.displaySettings.theme, "ivory");
    assert.equal(f.document.body.dataset.theme, "ivory");
    assert.equal(f.context.uiSettingsDirty, true);
    assert.equal(f.context.uiSettingsSavePromise, null);
    assert.equal(f.timers.size, 1);
    assert.equal([...f.timers.values()][0].delay, 1000, "Keep the existing retry cadence");
    assert.equal(f.context.isModalVisible(f.els.displaySettingsModal), false);
  });
}

test("late acknowledged Display Apply stays silent and does not disturb a reopened draft", async () => {
  const f = fixture(); await f.ready(); applyDisplay(f);
  f.context.openDisplaySettingsModal(); f.edit("displayThemeSelect", "charcoal");
  f.succeed(1); await nextTurn();
  assert.equal(f.notices.length, 0);
  assert.equal(f.els.displayThemeSelect.value, "charcoal");
  assert.equal(f.document.body.dataset.theme, "charcoal");
  assert.equal(f.state.displaySettings.theme, "ivory");
  assert.equal(f.context.isModalVisible(f.els.displaySettingsModal), true);
  assert.equal(f.context.pendingDisplaySettingsApply, null);
});

test("late Display failure preserves a reopened preview and cannot reopen a dismissed dialog", async () => {
  const f = fixture(); await f.ready(); applyDisplay(f);
  f.context.openDisplaySettingsModal(); f.edit("displayThemeSelect", "charcoal");
  failDisplaySave(f, 1); await nextTurn();
  assertDisplayWarning(f);
  assert.equal(f.els.displayThemeSelect.value, "charcoal");
  assert.equal(f.document.body.dataset.theme, "charcoal");
  assert.equal(f.context.isModalVisible(f.els.displaySettingsModal), true);
  f.context.closeDisplaySettingsModal();
  assert.equal(f.document.body.dataset.theme, "ivory");
  f.runTimers(); failDisplaySave(f, 2); await nextTurn();
  assertDisplayWarning(f);
  assert.equal(f.context.isModalVisible(f.els.displaySettingsModal), false);
});

test("repeated Display Apply sharing a failed in-flight request warns once", async () => {
  const f = fixture(); await f.ready(); applyDisplay(f); applyDisplay(f); applyDisplay(f);
  assert.equal(f.requests.length, 2, "Repeated Apply shares the first POST");
  failDisplaySave(f, 1); await nextTurn();
  assertDisplayWarning(f);
  assert.equal(f.context.pendingDisplaySettingsApply, null);
});

test("automatic retries stay silent through repeated failures and recovery", async () => {
  const f = fixture(); await f.ready(); applyDisplay(f);
  failDisplaySave(f, 1); await nextTurn(); assertDisplayWarning(f);
  for (const index of [2, 3]) {
    f.runTimers(); failDisplaySave(f, index); await nextTurn(); assertDisplayWarning(f);
  }
  f.runTimers(); f.succeed(4); await nextTurn();
  assertDisplayWarning(f);
  assert.equal(f.context.uiSettingsDirty, false);
  assert.equal(f.timers.size, 0);
});

test("a later distinct failed Apply warns again, even during an automatic retry", async () => {
  const f = fixture(); await f.ready(); applyDisplay(f);
  failDisplaySave(f, 1); await nextTurn(); assertDisplayWarning(f);
  f.runTimers(); applyDisplay(f, "charcoal");
  failDisplaySave(f, 2); await nextTurn();
  assertDisplayWarning(f, 2);
  assert.equal(f.state.displaySettings.theme, "charcoal");
  assert.equal(f.document.body.dataset.theme, "charcoal");
  assert.equal(f.timers.size, 1);
});

test("a background settings failure without explicit Apply never warns", async () => {
  const f = fixture(); await f.ready();
  f.context.scheduleUiSettingsSave(); f.runTimers();
  failDisplaySave(f, 1); await nextTurn();
  assert.equal(f.notices.length, 0);
  assert.equal(f.timers.size, 1);
});

test("an acknowledged Display payload cannot be blamed for a later unrelated failure in the same loop", async () => {
  const f = fixture(); await f.ready(); applyDisplay(f);
  f.state.workbenchHeight = 600; f.context.scheduleUiSettingsSave();
  f.succeed(1); await nextTurn();
  assert.equal(f.payload(2).workbench_height, 600);
  failDisplaySave(f, 2); await nextTurn();
  assert.equal(f.notices.length, 0);
  assert.equal(f.context.pendingDisplaySettingsApply, null);
  assert.equal(f.state.displaySettings.theme, "ivory");
});

test("an older acknowledged payload cannot suppress a newer unacknowledged Display Apply", async () => {
  const f = fixture(); await f.ready(); applyDisplay(f); applyDisplay(f, "charcoal");
  f.succeed(1); await nextTurn();
  assert.equal(f.payload(2).display_settings.theme, "charcoal");
  assert.equal(f.payload(2).client_version, 2);
  failDisplaySave(f, 2); await nextTurn();
  assertDisplayWarning(f);
  assert.equal(f.state.displaySettings.theme, "charcoal");
  assert.equal(f.document.body.dataset.theme, "charcoal");
});

test("identical Apply values share one acknowledged write", async () => {
  const f = fixture(); await f.ready(); applyDisplay(f); applyDisplay(f);
  f.succeed(1); await nextTurn();
  assert.equal(f.requests.length, 2, "One GET and one POST");
  assert.equal(f.context.uiSettingsDirty, false);
  assert.equal(f.context.pendingDisplaySettingsApply, null);
  assert.equal(f.notices.length, 0);
});

test("Display Apply queued behind an unrelated request waits for its own values", async () => {
  const f = fixture(); await f.ready();
  f.context.scheduleUiSettingsSave(); f.runTimers(); applyDisplay(f);
  f.succeed(1); await nextTurn();
  assert.equal(f.payload(2).display_settings.theme, "ivory");
  failDisplaySave(f, 2); await nextTurn(); assertDisplayWarning(f);
});

test("newer Display acknowledgement clears its warning before later unrelated loop failure", async () => {
  const f = fixture(); await f.ready(); applyDisplay(f); applyDisplay(f, "charcoal");
  f.succeed(1); await nextTurn();
  f.state.workbenchHeight = 600; f.context.scheduleUiSettingsSave();
  f.succeed(2, 9); await nextTurn();
  failDisplaySave(f, 3); await nextTurn();
  assert.equal(f.notices.length, 0);
  assert.equal(f.state.displaySettings.theme, "charcoal");
});

test("server-wins conflict settles Display feedback without changing existing conflict behavior", async () => {
  const f = fixture(); await f.ready(); applyDisplay(f); applyDisplay(f, "charcoal");
  f.respond(1, { ...snapshot(9, nondefault), client_id: "fixture-other", client_version: 4 }); await nextTurn();
  assert.equal(f.state.displaySettings.theme, "paper");
  assert.equal(f.payload(2).display_settings.theme, "paper");
  failDisplaySave(f, 2); await nextTurn();
  assert.equal(f.notices.length, 0, "A settled server winner is not an uncertain Display save");
  assert.equal(f.state.displaySettings.theme, "paper");
});

for (const acknowledgement of ["matching sparse", "legacy sparse conflict"]) {
  test(`${acknowledgement} acknowledgement retains normal validation and settles Display feedback`, async () => {
    const f = fixture(); await f.ready(); applyDisplay(f);
    f.state.workbenchHeight = 600; f.context.scheduleUiSettingsSave();
    const body = { server_revision: 8 };
    if (acknowledgement === "matching sparse") {
      body.client_id = f.payload(1).client_id;
      body.client_version = f.payload(1).client_version;
    }
    f.respond(1, body); await nextTurn();
    assert.equal(f.notices.length, 0);
    assert.equal(f.context.pendingDisplaySettingsApply, null);
    assert.equal(f.requests.length, 3);
    failDisplaySave(f, 2); await nextTurn();
    assert.equal(f.notices.length, 0);
    assert.equal(f.state.displaySettings.theme, acknowledgement === "matching sparse" ? "ivory" : "charcoal");
  });
}

test("a later explicit Apply with identical values receives its own failure warning", async () => {
  const f = fixture(); await f.ready(); applyDisplay(f);
  failDisplaySave(f, 1); await nextTurn(); assertDisplayWarning(f);
  applyDisplay(f);
  failDisplaySave(f, 2); await nextTurn(); assertDisplayWarning(f, 2);
  assert.equal(f.timers.size, 1);
});

for (const [field, value, payloadField] of [
  ["displaySizeInput", "18", "size_px"], ["displayUiFontSelect", "system", "ui_font"],
  ["displayMonoFontSelect", "sfmono", "mono_font"], ["displayRenderResourcesInput", false, "render_resources"],
]) {
  test(`newer ${field} Apply remains pending after an older appearance acknowledgement`, async () => {
    const f = fixture(); await f.ready(); applyDisplay(f);
    f.context.openDisplaySettingsModal(); f.edit(field, value); f.context.saveDisplaySettingsFromForm();
    f.succeed(1); await nextTurn();
    assert.equal(f.payload(2).display_settings[payloadField], field === "displaySizeInput" ? 18 : value);
    failDisplaySave(f, 2); await nextTurn(); assertDisplayWarning(f);
  });
}

function windowSettings(revision, edits = {}) {
  return {
    ...snapshot(revision), client_id: "other", client_version: 1,
    session_sidebar_width: null, session_sidebar_hidden: false, session_sort: "manual",
    session_groups_collapsed: [], session_sections_collapsed: [], session_row_details: ["domains"], auto_content_length: true,
    session_order: [], session_group_order: [], session_default_after: "", session_pinned: [],
    ...edits,
  };
}

test("a sidebar save keeps the other window's width and edits made during the request", async () => {
  const f = fixture();
  await f.ready(windowSettings(undefined));
  f.state.sessionSort = "name";
  f.context.uiSettingsDirty = true;
  const saving = f.context.persistUiSettings();
  f.state.sessionPinned = ["one"];
  f.context.scheduleUiSettingsSave();
  f.respond(1, windowSettings(1, { session_sidebar_width: 300, session_sections_collapsed: ["default"] }));
  await nextTurn();
  assert.equal(f.state.sessionSidebarWidth, 300);
  assert.equal(f.state.sessionSort, "name");
  assert.deepEqual(plain(f.state.sessionPinned), ["one"]);
  assert.equal(f.payload(2).server_revision, 1);
  assert.equal(f.payload(2).client_id, "fixture-local");
  assert.equal(f.payload(2).client_version, 2);
  assert.deepEqual(f.payload(2).session_sections_collapsed, ["default"]);
  assert.deepEqual(f.payload(2).session_pinned, ["one"]);
  assert.equal(f.payload(2).session_sort, "name");
  f.succeed(2, 2);
  await saving;
  f.runTimers();
  assert.equal(f.requests.length, 3);
});

test("a conflicting theme save preserves the other window's font and the new draft", async () => {
  const f = fixture();
  await f.ready(windowSettings(7));
  f.context.openDisplaySettingsModal();
  f.edit("displayThemeSelect", "ivory");
  f.edit("displayRenderResourcesInput", true);
  f.context.saveDisplaySettingsFromForm();
  f.context.openDisplaySettingsModal();
  f.edit("displayThemeSelect", "paper");
  f.respond(1, windowSettings(8, { display_settings: { ...defaults, size_px: 16 } }));
  await nextTurn();
  assert.equal(f.state.displaySettings.theme, "ivory");
  assert.equal(f.els.displayThemeSelect.value, "paper");
  assert.equal(f.document.body.dataset.theme, "paper");
  assert.equal(f.els.displaySizeInput.value, "16");
  assert.deepEqual(f.payload(2).display_settings, { ...defaults, theme: "ivory", size_px: 16 });
  failDisplaySave(f, 2);
  await nextTurn();
  assertDisplayWarning(f);
  f.runTimers();
  assert.deepEqual(f.payload(3).display_settings, f.payload(2).display_settings);
  f.succeed(3, 9);
  await nextTurn();
});

test("a save refused for another window's leaves this window's search, filters and columns alone", async () => {
  const f = fixture();
  await f.ready(windowSettings(7));
  f.state.query = "login";
  f.context.uiSettingsDirty = true;
  const saving = f.context.persistUiSettings();
  f.respond(1, windowSettings(8, {
    http_query: "other", http_method: "POST", history_column_widths: { host: 400 }, websocket_query: "chat",
  }));
  await nextTurn();
  assert.equal(f.state.query, "login");
  assert.equal(f.state.method, "");
  assert.equal(f.state.websocketQuery, "");
  assert.equal(f.state.historyColumnWidths.host, 276);
  assert.equal(f.payload(2).server_revision, 8);
  assert.equal(f.payload(2).http_query, "login");
  f.succeed(2, 9);
  await saving;
  f.runTimers();
  assert.equal(f.requests.length, 3);
});

test("the server wins a changed sort and an identical width needs no second save", async () => {
  const f = fixture();
  await f.ready(windowSettings(7));
  f.state.sessionSort = "name";
  f.state.sessionSidebarWidth = 280;
  f.context.uiSettingsDirty = true;
  const saving = f.context.persistUiSettings();
  f.respond(1, windowSettings(8, { session_sort: "created", session_sidebar_width: 280 }));
  await saving;
  assert.equal(f.state.sessionSort, "created");
  assert.equal(f.state.sessionSidebarWidth, 280);
  assert.equal(f.context.uiSettingsDirty, false);
  assert.equal(f.requests.length, 2);
});

test("a second conflict backs off and retries only the remaining edits", async () => {
  const f = fixture();
  await f.ready(windowSettings(7));
  f.state.sessionSort = "name";
  f.state.sessionDefaultAfter = "A";
  f.context.uiSettingsDirty = true;
  const saving = f.context.persistUiSettings();
  f.respond(1, windowSettings(8, { session_group_order: ["B"] }));
  await nextTurn();
  assert.equal(f.payload(2).session_default_after, "");
  assert.deepEqual(f.payload(2).session_group_order, ["B"]);
  f.respond(2, windowSettings(9, { session_group_order: ["B"], session_sidebar_width: 320 }));
  await assert.rejects(saving, /Retrying/);
  assert.equal(f.requests.length, 3);
  assert.equal(f.timers.size, 1);
  f.runTimers();
  assert.equal(f.payload(3).server_revision, 9);
  assert.equal(f.payload(3).session_sort, "name");
  assert.equal(f.payload(3).session_sidebar_width, 320);
  f.succeed(3, 10);
  await nextTurn();
  assert.equal(f.context.uiSettingsDirty, false);
});

test("the last acknowledged payload stays distinct from later edits and server list order", async () => {
  const f = fixture();
  await f.ready(windowSettings(7));
  f.state.sessionSectionsCollapsed = ["default", "pinned"];
  f.context.uiSettingsDirty = true;
  const saving = f.context.persistUiSettings();
  f.state.sessionSort = "name";
  f.context.scheduleUiSettingsSave();
  f.respond(1, { ...f.payload(1), server_revision: 8, session_sections_collapsed: ["pinned", "default"] });
  await nextTurn();
  f.respond(2, windowSettings(9, { session_sections_collapsed: ["pinned", "default"], session_sidebar_hidden: true }));
  await nextTurn();
  assert.deepEqual(f.payload(3).session_sections_collapsed, ["pinned", "default"]);
  assert.equal(f.payload(3).session_sidebar_hidden, true);
  assert.equal(f.payload(3).session_sort, "name");
  f.succeed(3, 10);
  await saving;
});

test("saving the sidebar keeps this window on its page and the next window on the saved page", async () => {
  const f = fixture();
  await f.ready(windowSettings(7));
  f.state.sessionSort = "name";
  f.context.uiSettingsDirty = true;
  const saving = f.context.persistUiSettings();
  f.respond(1, windowSettings(8, { active_tool: "dashboard", active_proxy_tab: "proxy-settings" }));
  await nextTurn();
  assert.equal(f.state.activeTool, "proxy");
  assert.equal(f.state.activeProxyTab, "http-history");
  assert.equal(f.payload(2).active_tool, "dashboard");
  assert.equal(f.payload(2).active_proxy_tab, "proxy-settings");
  f.succeed(2, 9);
  await saving;

  applyDisplay(f);
  assert.equal(f.payload(3).active_tool, "dashboard");
  assert.equal(f.payload(3).active_proxy_tab, "proxy-settings");
  f.succeed(3, 10);
  await nextTurn();
  f.context.setActiveTool("dashboard");
  assert.equal(f.state.activeTool, "dashboard");
  assert.equal(f.timers.size, 0);
  f.context.setActiveTool("logger");
  f.runTimers();
  assert.equal(f.payload(4).active_tool, "logger");
  f.succeed(4, 11);
  await nextTurn();
});

test("navigation during a pending save survives a concurrent appearance change", async () => {
  const f = fixture();
  await f.ready(windowSettings(2));
  f.context.setActiveTool("dashboard");
  f.runTimers();
  f.context.setActiveTool("logger");
  const remote = windowSettings(3, { display_settings: { ...defaults, theme: "paper" } });
  f.respond(1, remote);
  await nextTurn();
  assert.equal(f.state.activeTool, "logger");
  assert.equal(f.payload(2).active_tool, "logger");
  assert.equal(f.payload(2).display_settings.theme, "paper");
  f.succeed(2, 4);
  await nextTurn();
  f.runTimers();
  assert.equal(f.requests.length, 3);
});

test("two windows choosing different pages keep their own page without a write loop", async () => {
  const f = fixture();
  await f.ready(windowSettings(4));
  f.context.setActiveTool("dashboard");
  f.runTimers();
  f.respond(1, windowSettings(5, { active_tool: "logger" }));
  await nextTurn();
  assert.equal(f.state.activeTool, "dashboard");
  assert.equal(f.context.snapshotUiSettings().active_tool, "logger");
  assert.equal(f.requests.length, 2);
  assert.equal(f.context.uiSettingsDirty, false);
});

test("reselecting the current page or tab schedules no writes", async () => {
  const f = fixture();
  await f.ready(windowSettings(1));
  f.context.setActiveTool("proxy");
  f.context.setActiveProxyTab("http-history");
  assert.equal(f.timers.size, 0);
  assert.equal(f.context.uiSettingsDirty, false);
});

test("retrying a failed settings read leaves the visible page alone", async () => {
  const f = fixture();
  f.state.activeTool = "dashboard";
  const loading = f.context.loadUiSettings();
  f.requests[0].reject(new Error("offline"));
  await loading;
  await f.ready(windowSettings(2, { active_tool: "logger" }));
  assert.equal(f.state.activeTool, "dashboard");
  assert.equal(f.context.snapshotUiSettings().active_tool, "logger");
});

test("a slow first read queues only the last navigation and saves it with the loaded preferences", async () => {
  const f = fixture();
  const loading = f.context.loadUiSettings();
  f.context.setActiveTool("dashboard");
  f.context.setActiveTool("logger");
  f.runTimers();
  assert.equal(f.requests.length, 1);
  assert.equal(f.state.activeTool, "logger");
  f.respond(0, windowSettings(15, { session_sidebar_width: 320 }));
  await loading;
  assert.equal(f.context.displaySettingsReady, true);
  assert.equal(f.state.activeTool, "logger");
  f.runTimers();
  assert.equal(f.payload(1).server_revision, 15);
  assert.equal(f.payload(1).session_sidebar_width, 320);
  assert.equal(f.payload(1).active_tool, "logger");
  f.succeed(1, 16);
  await nextTurn();
  assert.equal(f.requests.length, 2);
});

test("a tab chosen before a failed read survives Retry without a redundant save", async () => {
  const f = fixture();
  f.state.activeTool = "proxy";
  const loading = f.context.loadUiSettings();
  f.context.setActiveProxyTab("proxy-settings");
  f.requests[0].reject(new Error("offline"));
  await loading;
  f.runTimers();
  assert.equal(f.requests.length, 1);
  await f.ready(windowSettings(7, { active_tool: "dashboard", active_proxy_tab: "proxy-settings" }));
  assert.equal(f.state.activeTool, "proxy");
  assert.equal(f.state.activeProxyTab, "proxy-settings");
  assert.equal(f.context.snapshotUiSettings().active_tool, "dashboard");
  assert.equal(f.timers.size, 0);
});
