"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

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
