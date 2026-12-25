"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

function createRawEditorHarness(autoContentLengthChecked = true) {
  const document = {
    getElementById(id) {
      if (id === "proxySettingAutoContentLength") {
        return { checked: autoContentLengthChecked };
      }
      return null;
    },
  };
  return loadFunctions([
    "splitRawHttpMessage",
    "headerNameEquals",
    "headerValue",
    "normalizedHeaders",
    "buildEditableRawRequest",
    "parseReplayHttpVersionToken",
    "editableRequestBodyLength",
    "validateRawHttpBodyFraming",
    "parseEditableRawRequest",
    "replayRequestEditCandidate",
    "acceptReplayRequestEdit",
    "replayEditorShowsDraft",
    "replayRequestTextsEquivalent",
    "replayRequestEditorText",
    "replayRequestSizeError",
    "canStoreReplayRequest",
    "replayHttpVersionFromText",
    "normalizeReplayHttpVersion",
    "isHttpPseudoHeaderName",
    "stripIpv6Brackets",
    "joinAuthority",
    "hostHeaderDiffersFromUrl",
    "exportableHeaderCandidates",
    "exportableHeadersForUrl",
    "fetchExportBlockedReason",
  ], {
    document,
    TextEncoder,
    URL,
    state: { replayMessageViews: { request: "raw" } },
    httpRequestAuthoritiesEquivalent: (a, b) => String(a).toLowerCase() === String(b).toLowerCase(),
  });
}

test("surgical auto Content-Length preserves duplicate headers, Cookie casing/order, CRLF, and blank separator", () => {
  const ctx = createRawEditorHarness(true);
  const raw = [
    "POST https://example.com/api HTTP/1.1",
    "Host: example.com",
    "Cookie: a=1",
    "Content-Type: application/json",
    "Content-Type: text/plain",
    "Cookie: b=2",
    "Content-Length: 3",
    "",
    "hello-world",
  ].join("\r\n");

  const parsed = ctx.parseEditableRawRequest(raw, { scheme: "https", host: "example.com" });
  assert.equal(parsed.headers.filter((h) => h.name === "Content-Type").length, 2);
  assert.equal(parsed.headers.filter((h) => h.name === "Cookie").length, 2);
  assert.equal(
    parsed._normalizedRawText,
    [
      "POST https://example.com/api HTTP/1.1",
      "Host: example.com",
      "Cookie: a=1",
      "Content-Type: application/json",
      "Content-Type: text/plain",
      "Cookie: b=2",
      "Content-Length: 11",
      "",
      "hello-world",
    ].join("\r\n"),
  );
});

test("replayRequestEditCandidate keeps manual Content-Length edits when body did not change", () => {
  const ctx = createRawEditorHarness(true);
  const tab = {
    baseRequest: { scheme: "https", host: "example.com", body_encoding: "utf8" },
    requestText: "POST /test HTTP/1.1\nHost: example.com\nContent-Length: 5\n\nhello",
  };
  const edited = "POST /test HTTP/1.1\nHost: example.com\nContent-Length: 50\n\nhello";
  const candidate = ctx.replayRequestEditCandidate(tab, edited);
  assert.equal(
    candidate.requestText,
    edited,
    "manual Content-Length edit must not snap back while body is unchanged",
  );
});

test("a body edit made while a header is half typed still sets Content-Length", () => {
  const ctx = createRawEditorHarness(true);
  const tab = {
    baseRequest: { scheme: "https", host: "example.com", body_encoding: "utf8" },
    requestText: "POST /test HTTP/1.1\nHost: example.com\nContent-Length: 4\nAccept: */*\n\nbody",
  };
  const edit = (from, to) => {
    tab.requestText = ctx.replayRequestEditCandidate(tab, tab.requestText.replace(from, to)).requestText;
  };
  // Enter at the end of the last header: the new empty line is the body's first.
  edit("Accept: */*\n", "Accept: */*\n\n");
  assert.equal(tab.requestText, "POST /test HTTP/1.1\nHost: example.com\nContent-Length: 5\nAccept: */*\n\n\nbody");
  // X on that line makes it a header again, one that does not parse yet.
  edit("Accept: */*\n\n", "Accept: */*\nX\n");
  // The header is completed. This edit leaves the body alone.
  edit("\nX\n", "\nX: 1\n");
  assert.equal(tab.requestText, "POST /test HTTP/1.1\nHost: example.com\nContent-Length: 4\nAccept: */*\nX: 1\n\nbody");
});

test("removing the body from the menu sets Content-Length as a typed edit does", () => {
  const ctx = createRawEditorHarness(true);
  const tab = {
    id: "tab-1",
    baseRequest: { scheme: "https", host: "example.com", body_encoding: "utf8" },
    requestText: "POST /test HTTP/1.1\nHost: example.com\nContent-Length: 4\n\nbody",
  };
  let click;
  const button = { dataset: { replayAction: "toggle-body" }, addEventListener(_type, handler) { click = handler; } };
  Object.assign(ctx, {
    getReplayContextMenu: () => ({ querySelectorAll: () => [button] }),
    replayContextMenuTabId: tab.id,
    getReplayTabById: id => (id === tab.id ? tab : null),
    clearReplayResponseForDraftChange() {}, syncReplayRequestEditorForTab() {}, scheduleWorkspaceStateSave() {},
    closeReplayContextMenu() {},
  });
  const start = appSource.indexOf("  // Action buttons\n", appSource.indexOf("function initReplayContextMenu() {"));
  vm.runInContext(appSource.slice(start, appSource.indexOf("  // Close on outside click\n", start)), ctx);
  click();
  assert.equal(tab.requestText, "POST /test HTTP/1.1\nHost: example.com\nContent-Length: 0");
});

test("the menu of a request names what its body item does", () => {
  const item = { classList: { toggle() {} } }, tab = { id: "tab-1" };
  const menu = { style: {}, classList: { remove() {} }, querySelectorAll: () => [], querySelector: () => item };
  const ctx = loadFunctions(["showReplayContextMenu"], {
    getActiveReplayTab: () => tab, getReplayContextMenu: () => menu, offerMenuEdits() {}, replayContextMenuTabId: null, window: {},
  });
  for (const [text, name] of [["GET / HTTP/1.1\r\nHost: example.com", "Add body"], ["POST / HTTP/1.1\nHost: example.com\n\na=1", "Remove body"]]) {
    tab.requestText = text;
    ctx.showReplayContextMenu({ preventDefault() {}, clientX: 1, clientY: 1 });
    assert.equal(item.textContent, name);
  }
});

test("replayHttpVersionFromText supports RFC 9110 extension methods like M-SEARCH", () => {
  const ctx = createRawEditorHarness(true);
  assert.equal(ctx.replayHttpVersionFromText("M-SEARCH * HTTP/1.1\r\nHost: example.com"), "HTTP/1.1");
  assert.equal(ctx.replayHttpVersionFromText("VERSION-CONTROL /doc HTTP/2\nHost: example.com"), "HTTP/2");
});

test("buildEditableRawRequest preserves duplicate Cookie headers, casing, and order", () => {
  const ctx = createRawEditorHarness(true);
  const raw = ctx.buildEditableRawRequest({
    method: "GET",
    path: "/check",
    http_version: "HTTP/1.1",
    host: "example.com",
    headers: [
      { name: "Host", value: "example.com" },
      { name: "Cookie", value: "role=user" },
      { name: "X-Custom", value: "1" },
      { name: "Cookie", value: "role=admin" },
    ],
    body: "",
  });
  assert.equal(
    raw,
    [
      "GET /check HTTP/1.1",
      "Host: example.com",
      "Cookie: role=user",
      "X-Custom: 1",
      "Cookie: role=admin",
    ].join("\n"),
  );
});

test("exportableHeadersForUrl and fetchExportBlockedReason preserve duplicate Host headers", () => {
  const ctx = createRawEditorHarness(true);
  const headers = [
    { name: "Host", value: "example.com" },
    { name: "Host", value: "evil.example.com" },
    { name: "Accept", value: "*/*" },
  ];
  const exported = ctx.exportableHeadersForUrl(headers, "https://example.com/path");
  assert.deepEqual(
    exported
      .filter((h) => h.name.toLowerCase() === "host")
      .map((h) => ({ name: h.name, value: h.value })),
    [
      { name: "Host", value: "example.com" },
      { name: "Host", value: "evil.example.com" },
    ],
  );
  const blocked = ctx.fetchExportBlockedReason({
    method: "GET",
    url: "https://example.com/path",
    headers,
    body: "",
    bodyProvided: false,
  });
  assert.match(blocked, /custom Host/i);
});

test("a request that went out without a Host is shown and opened without one", () => {
  const ctx = loadFunctions([
    "buildRawRequestHead", "buildFindingsRawMessage", "findingsBodyPlaceholder", "mergeHeaders", "normalizedHeaders", "headerNameEquals",
    "editableRequestFromRecord", "buildEditableRawRequest",
  ], { renderBody: () => "" });
  const shown = (http_version) => {
    const record = {
      scheme: "https", host: "shop.example.com", method: "GET", path: "/a", http_version,
      request: { headers: [{ name: "X-Test", value: "1" }], body_preview: "" },
    };
    return [
      ctx.buildRawRequestHead(record),
      ctx.buildFindingsRawMessage(record, "request"),
      ctx.buildEditableRawRequest(ctx.editableRequestFromRecord(record)),
    ];
  };
  for (const version of ["HTTP/1.1", "HTTP/1.0"]) {
    for (const text of shown(version)) assert.equal(text, `GET /a ${version}\nX-Test: 1`);
  }
  // HTTP/2 has it in :authority.
  for (const text of shown("HTTP/2")) assert.equal(text, "GET /a HTTP/2\nhost: shop.example.com\nX-Test: 1");
});
