const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
require("../web/at-once.js");
require("../web/around.js");
require("../web/other-site.js");
const { fits, open } = require("../web/check-token.js");

const { loadFunctions } = require("./frontend-test-helpers.cjs");

const read = (name) => fs.readFileSync(path.join(__dirname, name), "utf8");

test("it is offered for a GET or HEAD that a JWT signed in", () => {
  // {"alg":"HS256"} and {"sub":"1042"}
  const token = ["eyJhbGciOiJIUzI1NiJ9", "eyJzdWIiOiIxMDQyIn0", "c2lnbmVk"].join(".");
  const sent = (value) => ({ method: "GET", status: 200, request: { headers: [{ name: "Host", value: "example.com" }, { name: "Cookie", value }] } });
  for (const [row, is] of [
    [{ method: "GET", status: 200, has_jwt: true }, true], [{ method: "HEAD", status: 204, has_jwt: true }, true],
    [{ method: "GET", status: 200 }, false], [{ method: "POST", status: 200, has_jwt: true }, false],
    [{ method: "GET", status: 401, has_jwt: true }, false], [{ method: "GET", status: 101, has_jwt: true }, false],
    [{ method: "GET", has_jwt: true }, false], [null, false],
    // The record of a Replay tab.
    [sent(`theme=dark; at=${token}`), true], [sent("sid=3f9a8b7c6d5e4f3a2b1c"), false], [sent(token.replace(/c2.*/, "")), false],
  ]) assert.equal(!!fits(row), is, JSON.stringify(row));
});

test("the menu of a request and the one beside Send lead to it", () => {
  const app = read("../web/app.js"), page = read("../web/index.html");
  assert.ok(page.indexOf("/other-site.js") < page.indexOf("/check-token.js") && page.indexOf("/check-token.js") < page.indexOf("/app.js"));
  assert.match(page, /id="checkTokenButton" data-action="check-token"/);
  assert.match(app, /action === "check-token"\) \{\s*SniperCheckToken\.open\(/);
  assert.match(app, /SniperCheckToken\.fits\(sent\) \? \[\{ label: "Check token…"/);
  assert.match(read("../src/api.rs"), /\.route\("\/check-token\.js", script!\("check-token\.js"\)\)/);
});

// A request that was just opened from HTTP had to be sent before the menu named
// it, and nothing said why.
test("the row that a tab came from counts until the request is another one", () => {
  const menus = [], checked = [];
  const token = ["eyJhbGciOiJIUzI1NiJ9", "eyJzdWIiOiIxMDQyIn0", "c2lnbmVk"].join(".");
  const row = (status) => ({ id: "r1", scheme: "https", host: "example.com", method: "GET", path: "/me", status,
    request: { headers: [{ name: "Host", value: "example.com" }, { name: "Authorization", value: `Bearer ${token}` }], body: "" } });
  const text = `GET /me HTTP/1.1\nAuthorization: Bearer ${token}`;
  const state = { replayTabs: [] };
  const c = loadFunctions(["openTransactionRecordInReplay", "showReplaySendMenu", "replayTabIsAt", "replayEntryTarget"], {
    state, els: {}, SniperCheckChange: { METHODS: [] }, SniperCheckToken: { fits, open: (_app, id) => checked.push(id) },
    isWebSocketUpgradeRecord: () => false, isRequestPreviewTruncated: () => false,
    editableRequestFromRecord: (record) => ({ ...record.request, scheme: record.scheme, host: record.host }),
    buildEditableRawRequest: () => text, createReplayTab: (seed) => ({ id: "t", ...seed, target: "example.com" }),
    setActiveTool() {}, scheduleWorkspaceStateSave() {}, renderToolPanels() {}, replayDialogHost: () => ({}), openFinding() {},
    getActiveReplayTab: () => state.replayTabs.at(-1), earlierReplaySend: () => null,
    replayRequestTextsEquivalent: (one, other) => one === other, authorityToTargetState: (host) => ({ host }),
    normalizeRepeaterTargetInput: (host) => host, getRepeaterTargetConfig: (tab) => tab.target, targetStatesEquivalent: (one, other) => one === other,
    showChoiceMenu: (_button, [{ rows }]) => menus.push(rows),
  });
  const offered = () => {
    c.showReplaySendMenu({ stopPropagation() {} });
    return menus.at(-1).find((item) => item.label === "Check token…");
  };
  c.openTransactionRecordInReplay(row(200));
  const [tab] = state.replayTabs;
  offered().pick();
  assert.deepEqual(checked, ["r1"]);
  tab.requestText = text.replace("/me", "/you");
  assert.equal(offered(), undefined, "the row has another request than the tab");
  tab.requestText = text;
  assert.ok(offered(), "the edit was undone");
  tab.target = "127.0.0.1";
  assert.equal(offered(), undefined, "it goes to another server");
  tab.target = "example.com";
  // Its own answer comes first, and one that is no 2xx leaves the row's.
  tab.responseRecord = { ...row(401), id: "own" };
  offered().pick();
  tab.responseRecord = { ...row(200), id: "own" };
  offered().pick();
  assert.deepEqual(checked, ["r1", "r1", "own"]);
  c.openTransactionRecordInReplay(row(403));
  assert.equal(offered(), undefined);
});

// The same host had another verifier under /api/v1, and nothing said so.
test("below the result stands where else the token signs in, which leads to a request there", async (t) => {
  const { frame } = globalThis.SniperAtOnce;
  t.after(() => { globalThis.SniperAtOnce.frame = frame; });
  const node = (props = {}) => Object.assign({ children: [], listeners: {}, classList: { toggle() {} }, setAttribute() {}, focus() {},
    append(...all) { this.children.push(...all); }, replaceChildren(...all) { this.children = all; },
    addEventListener(name, run) { this.listeners[name] = run; } }, props);
  const [form, body, footer] = [node(), node(), node()], opened = [];
  globalThis.SniperAtOnce.frame = () => ({ backdrop: node(), form, body, footer,
    element: (_tag, className) => node({ className }), button: (className, textContent, click) => node({ className, textContent, click }) });
  const says = "The same token also signs in /api/v1 (12 requests). Not checked there.";
  const asked = [];
  let elsewhere = [{ says, path: "/api/v1", requests: 12, request: "r8", number: 118 }];
  await open({
    sessionId: () => "s1", newId: () => "n1", openDialog: () => () => {}, openRow: (id) => opened.push(id),
    request: async (url, { body: sent }) => {
      const { preview } = JSON.parse(sent);
      asked.push(preview);
      return { ok: true, json: async () => (preview ? { method: "GET", path: "/api/v2/me", planned: 9 } : { came: "not_found", says: "No forged token is accepted.", sent: 9, elsewhere }) };
    },
  }, "r1");
  await form.listeners.submit({ preventDefault() {} });
  const lines = body.children.at(-1);
  assert.deepEqual([lines.hidden, lines.children.map((it) => it.textContent)], [false, [says]]);
  lines.children[0].click();
  assert.deepEqual([opened, asked], [["r8"], [true, false]], "it opens a request there, and sends none");
  elsewhere = undefined;
  await form.listeners.submit({ preventDefault() {} });
  assert.equal(lines.hidden, true);
});
