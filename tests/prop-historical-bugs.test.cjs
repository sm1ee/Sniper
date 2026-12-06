"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
const { PropRng, propCases, shrinkString } = require("./prop-harness.cjs");

// ---------------------------------------------------------------------------
// Family 10: Raw HTTP splitting & surgical Content-Length preservation
// ---------------------------------------------------------------------------

test("prop: splitRawHttpMessage splits on the FIRST blank line even when body has blank lines", () => {
  const c = loadFunctions(["splitRawHttpMessage"]);
  const rng = PropRng.fromEnv(10);

  for (let i = 0; i < propCases(256); i++) {
    const eol = rng.bool() ? "\r\n" : "\n";
    const hdrCount = 1 + rng.int(6);
    const hdrLines = [`POST /api/${rng.asciiToken(1, 8)} HTTP/1.1`, "Host: app.example.com"];
    for (let h = 0; h < hdrCount; h++) {
      hdrLines.push(`X-H-${h}: ${rng.asciiToken(0, 12)}`);
    }
    const head = hdrLines.join(eol);
    // Deliberately embed extra blank lines & fake headers inside the body!
    const body = `${rng.arbitraryString(20)}${eol}${eol}Fake-Header: 1${eol}${eol}${rng.arbitraryString(20)}`;
    const raw = `${head}${eol}${eol}${body}`;
    const split = c.splitRawHttpMessage(raw);
    assert.equal(split.head, head.replace(/\r\n/g, "\n"));
    assert.equal(split.body, body);
  }
});

test("prop: parseEditableRawRequest handles autoContentLength UTF-8 byte lengths, rejects mismatched Content-Length when manual, and preserves duplicate headers", () => {
  const c = loadFunctions(
    [
      "buildEditableRawRequest",
      "parseEditableRawRequest",
      "mergeHeaders",
      "normalizedHeaders",
      "headerNameEquals",
      "headerValue",
      "splitRawHttpMessage",
      "parseReplayHttpVersionToken",
      "normalizeReplayHttpVersion",
      "editableRequestBodyLength",
      "decodedBase64Length",
      "validateRawHttpBodyFraming",
    ],
    {
      TextEncoder,
      atob,
      btoa,
      URL,
      document: { getElementById: () => ({ checked: false }) },
    }
  );
  const rng = PropRng.fromEnv(101);
  const encoder = new TextEncoder();

  for (let i = 0; i < propCases(150); i++) {
    const method = rng.choose(["GET", "POST", "PUT", "PATCH", "DELETE"]);
    const path = `/v1/${rng.asciiToken(1, 10)}?a=${rng.asciiToken(1, 6)}`;
    // Include multi-byte UTF-8 so byte length != UTF-16 .length
    const body = `${rng.asciiToken(0, 12)}한글😀${rng.asciiToken(0, 12)}`;
    const exactBytes = encoder.encode(body).length;
    const req = {
      scheme: "https",
      host: "api.example.com",
      method,
      path,
      headers: [
        { name: "Host", value: "api.example.com" },
        { name: "X-Dup", value: "first" },
        { name: "X-Dup", value: "second" },
        { name: "Content-Length", value: String(exactBytes) },
      ],
      body,
      body_encoding: "utf8",
      http_version: "HTTP/1.1",
    };
    const raw = c.buildEditableRawRequest(req, false);
    const parsed = c.parseEditableRawRequest(raw, req, false, { autoContentLength: false });
    assert.equal(parsed.method, method);
    assert.equal(parsed.path, path);
    assert.equal(parsed.body, body);
    const dups = parsed.headers.filter((h) => h.name.toLowerCase() === "x-dup");
    assert.deepEqual(
      Array.from(dups, (h) => h.value),
      ["first", "second"],
      "duplicate headers must stay intact in order"
    );
    const cl = parsed.headers.find((h) => h.name.toLowerCase() === "content-length");
    assert.equal(cl?.value, String(exactBytes));

    // When autoContentLength=true, stale Content-Length must update to exact UTF-8 byte length.
    const staleReq = {
      ...req,
      headers: [
        { name: "Host", value: "api.example.com" },
        { name: "Content-Length", value: String(exactBytes + 1 + rng.int(500)) },
      ],
    };
    const staleRaw = c.buildEditableRawRequest(staleReq, false);
    const autoParsed = c.parseEditableRawRequest(staleRaw, staleReq, false, {
      autoContentLength: true,
    });
    const autoCl = autoParsed.headers.find((h) => h.name.toLowerCase() === "content-length");
    assert.equal(autoCl?.value, String(exactBytes));

    // When autoContentLength=false, mismatched Content-Length must throw instead of silently
    // corrupting framing on the wire.
    assert.throws(
      () => c.parseEditableRawRequest(staleRaw, staleReq, false, { autoContentLength: false }),
      /Content-Length/
    );
  }
});

// ---------------------------------------------------------------------------
// Family 11: shellQuote safety, cURL round-trip & flag-order invariance
// ---------------------------------------------------------------------------

function decodeShellQuoted(quoted) {
  if (quoted.startsWith("$'") && quoted.endsWith("'")) {
    const inner = quoted.slice(2, -1);
    let out = "";
    for (let i = 0; i < inner.length; i++) {
      if (inner[i] === "\\" && i + 1 < inner.length) {
        const next = inner[++i];
        if (next === "n") out += "\n";
        else if (next === "r") out += "\r";
        else if (next === "t") out += "\t";
        else if (next === "\\") out += "\\";
        else if (next === "'") out += "'";
        else if (next === "x" && i + 2 < inner.length) {
          out += String.fromCharCode(parseInt(inner.slice(i + 1, i + 3), 16));
          i += 2;
        } else {
          out += next;
        }
      } else {
        out += inner[i];
      }
    }
    return out;
  }
  assert.ok(quoted.startsWith("'") && quoted.endsWith("'"), `unexpected quoting: ${quoted}`);
  return quoted.slice(1, -1).replace(/'\\''/g, "'");
}

test("prop: shellQuote safely quotes arbitrary strings and round-trips cleanly", () => {
  const c = loadFunctions(["shellQuote"]);
  const rng = PropRng.fromEnv(11);

  for (let i = 0; i < propCases(256); i++) {
    const input = rng.arbitraryString(40);
    const quoted = c.shellQuote(input);
    const decoded = decodeShellQuoted(quoted);
    if (decoded !== input) {
      const shrunk = shrinkString(input, (s) => decodeShellQuoted(c.shellQuote(s)) !== s);
      assert.fail(`shellQuote round-trip failed for ${JSON.stringify(shrunk)}`);
    }
  }
});

test("prop: requestToCurl -> parseCurlCommand round-trips method, headers, dot-segments and body + flag order invariance", () => {
  const c = loadFunctions(
    [
      "parseRequestForExport",
      "parseHeaderLineForExport",
      "normalizeReplayHttpVersion",
      "exportHeaderValue",
      "exportableHeaderCandidates",
      "buildUrlFromTarget",
      "normalizeRepeaterTargetInput",
      "authorityToTargetState",
      "stripIpv6Brackets",
      "normalizePortValue",
      "defaultHttpPortForScheme",
      "isDefaultPortForScheme",
      "joinAuthority",
      "requestToCurl",
      "curlHttpVersionFlag",
      "urlNeedsPathAsIs",
      "rawPathFromUrlString",
      "shellQuote",
      "exportableHeaders",
      "exportableHeadersForUrl",
      "isHttpPseudoHeaderName",
      "hostHeaderDiffersFromUrl",
      "httpRequestAuthoritiesEquivalent",
      "normalizeHttpRequestAuthority",
      "parseCurlCommand",
      "parseCurlFormField",
      "splitShellWords",
      "decodeAnsiCStringEscape",
      "encodeCurlDataUrlencode",
      "curlDataBinaryBodyIsPlainText",
      "appendCurlGetQuery",
      "mergeHeaders",
      "normalizedHeaders",
      "headerNameEquals",
      "headerValue",
      "splitRawHttpMessage",
      "parseEditableRawRequest",
      "parseReplayHttpVersionToken",
      "editableRequestBodyLength",
      "decodedBase64Length",
      "validateRawHttpBodyFraming",
    ],
    {
      URL,
      TextEncoder,
      TextDecoder,
      atob,
      btoa,
      document: { getElementById: () => ({ checked: false }) },
      showToast: () => {},
      HTTP_METHOD_TOKEN_RE: /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/,
    }
  );
  const rng = PropRng.fromEnv(112);

  for (let i = 0; i < propCases(150); i++) {
    const method = rng.choose(["GET", "POST", "PUT", "DELETE", "PATCH"]);
    const hasDotSeg = rng.bool();
    const path = hasDotSeg
      ? `/a/../b/${rng.asciiToken(1, 8)}?k=${rng.asciiToken(1, 6)}`
      : `/api/${rng.asciiToken(1, 8)}?k=${rng.asciiToken(1, 6)}`;
    const body = method === "GET" ? "" : `{"v":"${rng.asciiToken(1, 16)}"}`;
    const headers = [
      { name: "Host", value: "api.example.com" },
      { name: "X-Custom", value: rng.asciiToken(1, 12) },
    ];
    if (body) {
      headers.push({ name: "Content-Type", value: "application/json" });
    }
    const rawReq = `${method} ${path} HTTP/1.1\r\n${headers.map((h) => `${h.name}: ${h.value}`).join("\r\n")}\r\n\r\n${body}`;
    const exported = c.parseRequestForExport(rawReq, "https", "api.example.com", "443");
    const curl = c.requestToCurl(exported);
    if (hasDotSeg) {
      assert.ok(curl.includes("--path-as-is"), `dot-segment path must emit --path-as-is: ${curl}`);
    }
    const imported = c.parseCurlCommand(curl);
    const parsed = c.parseEditableRawRequest(imported.requestText, {
      scheme: imported.scheme || "https",
      host: imported.host || "api.example.com",
      body_encoding: "utf8",
    });
    assert.equal(parsed.method, method);
    assert.equal(parsed.path, path);
    assert.equal(parsed.body, body);

    // Option-order invariance for parseCurlCommand
    if (body) {
      const url = `https://api.example.com${path}`;
      const a = c.parseCurlCommand(`curl -X ${method} -H 'X-A: 1' -d '${body}' '${url}'`);
      const b = c.parseCurlCommand(`curl -d '${body}' '${url}' -H 'X-A: 1' -X ${method}`);
      assert.equal(a.requestText, b.requestText);
    }
  }
});

// ---------------------------------------------------------------------------
// Family 12: Compare unified diff exact reconstruction: apply(A, diff(A, B)) === B
// ---------------------------------------------------------------------------

function reconstructFromUnifiedDiff(diffText) {
  const lines = diffText.split("\n");
  assert.ok(lines[0].startsWith("--- "));
  assert.ok(lines[1].startsWith("+++ "));
  const outA = [];
  const outB = [];
  for (let i = 2; i < lines.length; i++) {
    const line = lines[i];
    if (line.startsWith("  ")) {
      const content = line.slice(2);
      outA.push(content);
      outB.push(content);
    } else if (line.startsWith("- ")) {
      outA.push(line.slice(2));
    } else if (line.startsWith("+ ")) {
      outB.push(line.slice(2));
    } else {
      assert.fail(`unexpected diff line prefix: ${JSON.stringify(line)}`);
    }
  }
  return { outA, outB };
}

test("prop: computeUnifiedDiff accurately reconstructs both A and B for arbitrary line arrays", () => {
  const c = loadFunctions(["computeUnifiedDiff"]);
  const rng = PropRng.fromEnv(12);
  const vocab = ["alpha", "beta", "gamma", "delta", "epsilon", "", "  indented", "한글"];

  for (let i = 0; i < propCases(256); i++) {
    const lenA = rng.int(25);
    const lenB = rng.int(25);
    const linesA = Array.from({ length: lenA }, () => rng.choose(vocab));
    const linesB = Array.from({ length: lenB }, () => rng.choose(vocab));
    const diff = c.computeUnifiedDiff(linesA, linesB, "a", "b");
    const { outA, outB } = reconstructFromUnifiedDiff(diff);
    assert.deepEqual(outA, linesA, `diff failed to reconstruct A on case ${i}`);
    assert.deepEqual(outB, linesB, `diff failed to reconstruct B on case ${i}`);
    if (linesA.length === linesB.length && linesA.every((v, idx) => v === linesB[idx])) {
      assert.ok(
        !diff.split("\n").slice(2).some((l) => l.startsWith("+ ") || l.startsWith("- ")),
        "identical inputs must emit zero +/- edit lines"
      );
    }
  }
});

// ---------------------------------------------------------------------------
// Family 13: Cross-language Rust <-> JS scope normalization & matching parity
// ---------------------------------------------------------------------------

test("prop: JS normalizeHostForMatching & hostMatchesScopePattern match Rust src/scope.rs semantics", () => {
  const c = loadFunctions(
    ["normalizeHostForMatching", "hostMatchesScopePattern", "hostWithoutPort"],
    { URL }
  );
  const rng = PropRng.fromEnv(13);

  // Explicit cross-language parity cases that previously diverged before Pillar 4:
  assert.equal(c.normalizeHostForMatching("[::ffff:127.0.0.1]:8443"), "::ffff:127.0.0.1");
  assert.equal(c.normalizeHostForMatching("0:0:0:0:0:ffff:7f00:0001"), "::ffff:127.0.0.1");
  assert.equal(c.normalizeHostForMatching("[0:0:0:0:0:0:0:1]:443"), "::1");
  // ASCII-only lowercasing: Unicode Kelvin sign (U+212A) must NOT become ASCII 'k'.
  assert.equal(c.normalizeHostForMatching("\u212a.example.com"), "\u212a.example.com");
  assert.equal(c.normalizeHostForMatching("\u0130.example.com"), "\u0130.example.com");

  // Regression found by this property test: whitespace inside brackets must be idempotent.
  assert.equal(c.normalizeHostForMatching("[\n]"), "");
  assert.equal(c.normalizeHostForMatching("[ ::1 ]:443"), "::1");
  assert.equal(c.normalizeHostForMatching("Example.COM :8080"), "example.com");

  for (let i = 0; i < propCases(256); i++) {
    // Idempotence across realistic URL, hostname, glob, bracketed IPv6, port, and padded inputs.
    const scheme = rng.choose(["", "http://", "HTTPS://", "//"]);
    const padL = rng.choose(["", " ", "\t", "\n"]);
    const padR = rng.choose(["", " ", "\t"]);
    const portPart = rng.bool() ? `:${1 + rng.int(65535)}` : "";
    const pathPart = rng.bool() ? `/p/${rng.asciiToken(1, 6)}?q=1#f` : "";
    const rootDot = rng.bool() ? "." : "";
    const baseHost = rng.choose([
      `${rng.asciiToken(1, 8)}.Example.COM${rootDot}`,
      `*.${rng.asciiToken(1, 6)}.example.com`,
      `[ ${rng.choose(["::1", "0:0:0:0:0:0:0:1", "::ffff:127.0.0.1", "\n"])} ]`,
      "127.0.0.1",
      "\u212a.example.com",
    ]);
    const raw = `${padL}${scheme}${baseHost}${portPart}${pathPart}${padR}`;
    const once = c.normalizeHostForMatching(raw);
    const twice = c.normalizeHostForMatching(once);
    assert.equal(once, twice, `normalizeHostForMatching not idempotent on ${JSON.stringify(raw)}`);

    // IPv4-mapped IPv6 dotted vs hex equivalence
    const a = rng.int(256);
    const b = rng.int(256);
    const cOct = rng.int(256);
    const d = rng.int(256);
    const port = 1 + rng.int(65535);
    const dotted = `[::ffff:${a}.${b}.${cOct}.${d}]:${port}`;
    const hex = `0000:0000:0000:0000:0000:FFFF:${((a << 8) | b).toString(16)}:${((cOct << 8) | d).toString(16)}`;
    const expected = `::ffff:${a}.${b}.${cOct}.${d}`;
    assert.equal(c.normalizeHostForMatching(dotted), expected);
    assert.equal(c.normalizeHostForMatching(hex), expected);
    assert.ok(c.hostMatchesScopePattern(c.normalizeHostForMatching(dotted), hex));
  }
});

// ---------------------------------------------------------------------------
// Family 14: History paging trimmedHeadCount contiguity after gap replacement
// ---------------------------------------------------------------------------

test("prop: replaceHistoryItemsForGap always resets trimmedHeadCount to 0", () => {
  const c = loadFunctions(["replaceHistoryItemsForGap"], {
    state: {
      items: [],
      _connectCount: 0,
      _itemsVersion: 0,
      historyPaging: { trimmedHeadCount: 0, offset: 0, total: 0 },
    },
    applyPendingAnnotationsToItems: () => {},
    prepareHistoryItem: () => {},
    rebuildHistoryItemIndex: () => {},
    invalidateVisibleEntriesCache: () => {},
    keepLiveEvictedSelection: () => {},
    moveHistorySelectionIfMissing: () => {},
    refreshHistoryPagingCursorFromItems: () => {},
  });
  const rng = PropRng.fromEnv(14);

  for (let i = 0; i < propCases(128); i++) {
    c.state.historyPaging.trimmedHeadCount = 1 + rng.int(5000);
    const fresh = Array.from({ length: 1 + rng.int(20) }, (_, idx) => ({
      id: `id-${i}-${idx}`,
      method: idx % 5 === 0 ? "CONNECT" : "GET",
    }));
    const count = c.replaceHistoryItemsForGap(fresh, { live: rng.bool() });
    assert.equal(count, fresh.length);
    assert.equal(
      c.state.historyPaging.trimmedHeadCount,
      0,
      "gap replacement from server offset 0 must reset trimmedHeadCount to 0"
    );
  }
});
