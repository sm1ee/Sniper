// A Replay tab without a name of its own is named by its number, method and
// path. Ten tabs of one host differ in the path, so the host is left out until
// the strip holds tabs of more than one.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const NAMES = ["replayTabLabel", "replayTabAutoLabel", "replayTabAddress", "replayTabStripLabel", "replayTabTooltipLabel", "replayTabHosts",
  "deriveRepeaterRequest", "getRepeaterTargetConfig", "parseEditableRawRequest", "splitRawHttpMessage", "parseReplayHttpVersionToken", "normalizeReplayHttpVersion",
  "authorityToTargetState", "normalizeRepeaterTargetInput", "normalizePortValue", "stripIpv6Brackets", "joinAuthority", "displayHost",
  "extractHostPort", "defaultSummaryPortForScheme", "defaultHttpPortForScheme", "cloneEditableRequest", "createDefaultEditableRequest", "headerValue",
  "normalizedHeaders", "headerNameEquals", "editableRequestBodyLength", "decodedBase64Length", "validateRawHttpBodyFraming",
  "httpRequestAuthoritiesEquivalent", "normalizeHttpRequestAuthority", "explicitAuthorityPort", "isDefaultPortForScheme"];

const http = (sequence, line, host = "shop.example.com", more = {}) => ({ id: `t${sequence}`, sequence, type: "http",
  requestText: `${line} HTTP/1.1\nHost: ${host}\n\n`,
  baseRequest: { method: "GET", scheme: "https", host, path: "/old", headers: [], body: "", body_encoding: "utf8" }, ...more });

function labels(tabs) {
  const context = loadFunctions(NAMES, { URL, TextEncoder, state: { replayTabs: tabs }, document: { getElementById: () => null } });
  context.replayTabHosts();
  return { context, auto: tabs.map((tab) => context.replayTabLabel(tab)) };
}

test("tabs of one host are named by number, method and path", () => {
  const { auto } = labels([http(1, "GET /api/orders/3?x=1"), http(4, "POST /login", "shop.example.com:443"), http(5, "GET /")]);
  assert.deepEqual(auto, ["1. GET /api/orders/3", "4. POST /login", "5. GET /"]);
});

test("the host stands before the path once the strip holds two", () => {
  const { auto } = labels([http(1, "GET /login"), http(2, "GET /v1/me", "api.example.com"),
    http(3, "GET /x", "127.0.0.1:8080", { targetScheme: "http" })]);
  assert.deepEqual(auto, ["1. GET shop.example.com/login", "2. GET api.example.com/v1/me", "3. GET 127.0.0.1:8080/x"]);
});

test("a tab goes by where it connects, and one with no host yet does not count", () => {
  const { auto } = labels([http(1, "GET /a", "shop.example.com", { targetHost: "127.0.0.1", targetPort: "8443", targetScheme: "https" }),
    http(2, "GET /", "")]);
  assert.deepEqual(auto, ["1. GET /a", "2. GET draft"]);
});

test("a WebSocket tab is named by its path, and a name a person gave stays", () => {
  const { auto } = labels([{ id: "w", sequence: 2, type: "websocket", wsScheme: "wss", wsHost: "shop.example.com", wsPort: "443", wsPath: "/socket" },
    http(3, "GET /a", "shop.example.com", { customLabel: "GraphQL" })]);
  assert.deepEqual(auto, ["2. WS /socket", "GraphQL"]);
});

test("the tooltip holds the whole address, and who opened the tab", () => {
  const { context } = labels([]);
  const tab = http(2, "GET /api/orders/3?x=1");
  assert.equal(context.replayTabTooltipLabel(tab), "2. GET https://shop.example.com/api/orders/3?x=1");
  assert.equal(context.replayTabTooltipLabel({ ...tab, openedBy: "Codex" }), "2. GET https://shop.example.com/api/orders/3?x=1\nOpened by Codex");
  assert.equal(context.replayTabTooltipLabel({ ...tab, openedBy: "Codex", pinned: true, customLabel: "mine" }),
    "mine\n2. GET https://shop.example.com/api/orders/3?x=1");
});

// The end of a path tells two tabs apart, and an ellipsis there would take it.
test("a long path is cut at its start on the strip alone", () => {
  const { context } = labels([]);
  const tab = http(12, "GET /api/v2/customers/1001/orders/3/lines");
  assert.equal(context.replayTabStripLabel(tab), "12. GET …1001/orders/3/lines");
  assert.equal(context.replayTabLabel(tab), "12. GET /api/v2/customers/1001/orders/3/lines");
  const named = "a name of the person's that is longer than the tab";
  assert.equal(context.replayTabStripLabel({ ...tab, customLabel: named }), named, "a name is cut by the tab's own width");
});

test("beside a host the strip shortens the host, and the path only when it is too long by itself", () => {
  const tabs = [http(6, "GET /api/orders/7"), http(7, "GET /search?q=1"), http(8, "GET /", "api.example.com"),
    http(9, "GET /api/v2/customers/1001/orders/3/lines"), http(10, "GET /api/v2/orders/100")];
  const { context } = labels(tabs);
  assert.deepEqual(tabs.map((tab) => context.replayTabStripLabel(tab)), ["6. GET shop.ex…/api/orders/7", "7. GET shop.example.…/search",
    "8. GET api.example.com/", "9. GET …/1001/orders/3/lines", "10. GET s…/api/v2/orders/100"]);
});
