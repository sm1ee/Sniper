// The switch was kept in the window alone, and the app's window forgets that
// when it closes: a wrong length sent on purpose was corrected the next day.
const assert = require("node:assert/strict");
const test = require("node:test");
const { appSource } = require("./frontend-test-helpers.cjs");

test("Update Content-Length is saved with the settings, and every read of it is the saved one", () => {
  assert.doesNotMatch(appSource, /sniper_auto_content_length/);
  assert.match(appSource, /auto_content_length: state\.autoContentLength !== false,/);
  assert.match(appSource, /state\.autoContentLength = snapshot\?\.auto_content_length !== false;/);
  assert.match(appSource, /els\.proxySettingAutoContentLength\.checked = state\.autoContentLength;/);
});

test("the choice goes from one window to another", () => {
  const start = appSource.indexOf("function mergeWindowPreferences(");
  assert.match(appSource.slice(start, start + 1200), /"active_proxy_tab", "auto_content_length"\)/);
});
