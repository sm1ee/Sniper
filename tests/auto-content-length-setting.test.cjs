// The switch was kept in the window alone, and the app's window forgets that
// when it closes: a wrong length sent on purpose was corrected the next day.
const assert = require("node:assert/strict");
const test = require("node:test");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

test("Update Content-Length is saved with the settings, and every read of it is the saved one", () => {
  assert.match(appSource, /auto_content_length: state\.autoContentLength !== false,/);
  assert.match(appSource, /state\.autoContentLength = snapshot\?\.auto_content_length !== false;/);
  assert.match(appSource, /els\.proxySettingAutoContentLength\.checked = state\.autoContentLength;/);
});

test("the choice goes from one window to another", () => {
  const start = appSource.indexOf("function mergeWindowPreferences(");
  assert.match(appSource.slice(start, start + 1200), /"active_proxy_tab", "auto_content_length"\)/);
});

test("a choice made in a browser with v0.4.10 is taken over once", () => {
  const run = (kept, uiSettingsLoadState = "loaded") => {
    const store = new Map(kept === undefined ? [] : [["sniper_auto_content_length", kept]]);
    let saves = 0;
    const box = { checked: true };
    const c = loadFunctions(["takeOverAutoContentLength"], {
      state: { autoContentLength: true }, uiSettingsLoadState, els: { proxySettingAutoContentLength: box }, scheduleUiSettingsSave: () => { saves += 1; },
      localStorage: { getItem: (key) => store.get(key) ?? null, removeItem: (key) => store.delete(key) },
    });
    c.takeOverAutoContentLength();
    return [c.state.autoContentLength, box.checked, saves, store.size];
  };
  assert.deepEqual(run("false"), [false, false, 1, 0]);
  assert.deepEqual(run("true"), [true, true, 0, 0]);
  assert.deepEqual(run(undefined), [true, true, 0, 0]);
  assert.deepEqual(run("false", "failed"), [true, true, 0, 1], "settings that did not load cannot be saved: it waits for the next start");
});
