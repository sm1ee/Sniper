// Regression tests for frontend fixes introduced in release/0.4.5.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
const tcp = require("../web/tcp-capture.js");
const templates = require("../web/templates.js");

test("computeUnifiedDiff uses LCS alignment so inserted headers do not cascade diffs", () => {
  const { computeUnifiedDiff } = loadFunctions(["computeUnifiedDiff"], {});
  const diff = computeUnifiedDiff(
    ["GET / HTTP/1.1", "Host: example.com", "Accept: */*", "", "body"],
    ["GET / HTTP/1.1", "X-Inserted: 1", "Host: example.com", "Accept: */*", "", "body"],
    "Base",
    "Target",
  );
  assert.equal(
    diff,
    [
      "--- Base",
      "+++ Target",
      "  GET / HTTP/1.1",
      "+ X-Inserted: 1",
      "  Host: example.com",
      "  Accept: */*",
      "  ",
      "  body",
    ].join("\n"),
  );
});

test("computeUnifiedDiff aligns two changes that are thousands of lines apart", () => {
  const { computeUnifiedDiff } = loadFunctions(["computeUnifiedDiff"], {});
  const base = Array.from({ length: 3000 }, (_, i) => `line ${i}`);
  const target = [...base];
  target[2899] = "changed";
  target.splice(10, 0, "inserted");
  const changed = computeUnifiedDiff(base, target, "Base", "Target").split("\n").filter((line) => /^[+-] /.test(line));
  // The count first: a diff by position marks some 5,800 lines here.
  assert.equal(changed.length, 3);
  assert.deepEqual(changed, ["+ inserted", "- line 2899", "+ changed"]);
});

test("computeUnifiedDiff compares by position only past the bound of its table", () => {
  const { computeUnifiedDiff } = loadFunctions(["computeUnifiedDiff"], {});
  const lines = (count, name) => Array.from({ length: count }, (_, i) => `${name}${i}`);
  // 4,000 x 4,000 cells are the bound: no line of one side is in the other, so
  // the table gives every removal and then every addition.
  const aligned = computeUnifiedDiff(lines(3999, "a"), lines(3999, "b"), "Base", "Target").split("\n");
  assert.deepEqual(aligned.slice(2, 5), ["- a0", "- a1", "- a2"]);
  assert.equal(aligned.length, 2 + 3999 * 2);
  const positional = computeUnifiedDiff(lines(4000, "a"), lines(4000, "b"), "Base", "Target").split("\n");
  assert.deepEqual(positional.slice(2, 6), ["- a0", "+ b0", "- a1", "+ b1"]);
  assert.equal(positional.length, 2 + 4000 * 2);
});

test("cURL importer preserves explicit Content-Length, --request-target, and CRLF line continuations", () => {
  const c = loadFunctions(
    [
      "parseCurlCommand", "splitShellWords", "decodeAnsiCStringEscape", "shellQuote",
      "encodeCurlDataUrlencode", "curlDataBinaryBodyIsPlainText", "appendCurlGetQuery",
      "defaultHttpPortForScheme", "rawPathFromUrlString", "normalizedHeaders", "headerNameEquals",
      "normalizeReplayHttpVersion",
    ],
    {
      URL, TextEncoder, TextDecoder,
      HTTP_METHOD_TOKEN_RE: /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/,
    },
  );

  const cl = c.parseCurlCommand(
    "curl -X POST https://example.com/smuggle -H 'Content-Length: 0' -H 'Transfer-Encoding: chunked' --data-raw '5\r\nhello\r\n0\r\n\r\n'",
  );
  assert.ok(cl && !cl.error);
  assert.ok(cl.headers.some((h) => h.name === "Content-Length" && h.value === "0"));

  const star = c.parseCurlCommand("curl -X OPTIONS --request-target '*' https://example.com");
  assert.ok(star && !star.error);
  assert.equal(star.path, "*");
  assert.match(star.requestText, /^OPTIONS \* HTTP\/1\.1\n/);

  const eq = c.parseCurlCommand("curl --request-target=/raw/target?a=1 https://example.com/ignored");
  assert.ok(eq && !eq.error);
  assert.equal(eq.path, "/raw/target?a=1");

  const crlf = c.parseCurlCommand("curl https://example.com/crlf \\\r\n  -H 'X-Test: ok'");
  assert.ok(crlf && !crlf.error);
  assert.equal(crlf.path, "/crlf");
  assert.ok(crlf.headers.some((h) => h.name === "X-Test" && h.value === "ok"));
});

test("code exporters quote PowerShell methods, encode non-ASCII Python bodies, and ANSI-C quote CR bodies", () => {
  const c = loadFunctions(
    [
      "parseRequestForExport", "parseHeaderLineForExport", "normalizeReplayHttpVersion",
      "exportHeaderValue", "exportableHeaderCandidates", "buildUrlFromTarget",
      "normalizeRepeaterTargetInput", "authorityToTargetState", "stripIpv6Brackets",
      "normalizePortValue", "defaultHttpPortForScheme", "isDefaultPortForScheme", "joinAuthority",
      "requestToPython", "requestToPowerShell", "requestToCurl", "shellQuote",
      "curlHttpVersionFlag", "urlNeedsPathAsIs", "rawPathFromUrlString",
      "exportableHeaders", "exportableHeadersForUrl", "isHttpPseudoHeaderName",
      "hostHeaderDiffersFromUrl", "httpRequestAuthoritiesEquivalent", "normalizeHttpRequestAuthority",
      "fetchExportBlockedReason", "requestFormatExportBlockedReason", "normalizedHeaders", "headerNameEquals",
      "splitShellWords", "decodeAnsiCStringEscape",
    ],
    { URL, TextEncoder, TextDecoder },
  );

  const parsed = c.parseRequestForExport(
    "POST /api HTTP/1.1\nHost: example.com\nContent-Type: text/plain\n\n한글\r\nline2",
    "https",
    "example.com",
    "",
  );
  const ps = c.requestToPowerShell(parsed);
  assert.match(ps, /-Method 'POST'/);

  const py = c.requestToPython(parsed);
  assert.match(py, /data = "한글\\r\\nline2"\.encode\("utf-8"\)/);

  const quoted = c.shellQuote("a\r\nb'c\\d");
  assert.equal(quoted, "'a'$'\\x0d''\nb'\\''c\\d'");
  assert.deepEqual(Array.from(c.splitShellWords(quoted)), ["a\r\nb'c\\d"]);
});

test("virtual tables update _rows on empty state and clear _rows on in-place history selection", () => {
  const els = {
    historyMeta: { textContent: "" },
    historyTable: { closest: () => null, tHead: null },
    historyTableBody: {
      innerHTML: "",
      _rows: "old-rows",
      querySelector: () => null,
    },
    fuzzerResultsBody: {
      innerHTML: "",
      _rows: "old-fuzzer-rows",
      closest: () => null,
    },
  };
  const state = {
    query: "",
    method: "",
    items: [],
    selectedId: null,
    historyListError: "",
    historyColumnOrder: ["method"],
    sortKey: "index",
    sortDirection: "desc",
    historyPaging: { total: 0, filteredTotal: 0, hiddenConnectTotal: 0, fullyLoaded: true, loading: false, hasMore: false, querySignature: "" },
  };
  const c = loadFunctions(
    [
      "createDefaultFilterSettings", "renderHistory", "updateHistorySelection",
      "renderEmptyFuzzerResults", "fuzzerResultsShell",
      "isSessionEmpty", "emptySessionMessage", "historyEmptyMessage",
      "describeHttpFilters", "countHiddenConnectItems", "isKnownCount", "escapeHtml",
    ],
    {
      els,
      state,
      SERVICE_MAP_FILTER_MIME_LABELS: { html: "HTML", script: "script", json: "JSON", css: "CSS", image: "images", websocket: "WebSocket", other: "other types" },
      SERVICE_MAP_FILTER_STATUS_LABELS: { success: "2xx", redirect: "3xx", clientError: "4xx", serverError: "5xx", other: "other status" },
      currentSessionId: () => "s1",
      sessionFeed: () => ({ kind: "main", port: "8080" }),
      sessionProxyAddress: () => "127.0.0.1:8080",
      emptySessionActions: () => "",
      getVisibleEntries: () => [],
      renderSortHeaders() {},
      renderHistoryVirtual() {},
      mountBrowserLaunchers() {},
      scheduleHistoryBackfill() {},
      scrollHistoryToId() {},
      hideFuzzerDetailPanel() {},
      renderFuzzerResultsWorkflow() {},
    },
  );
  state.filterSettings = c.createDefaultFilterSettings();
  c.renderHistory();
  assert.equal(els.historyTableBody._rows, els.historyTableBody.innerHTML);

  els.historyTableBody._rows = "cached-selection-markup";
  c.updateHistorySelection("row-2");
  assert.equal(els.historyTableBody._rows, null);

  c.renderEmptyFuzzerResults("No results", []);
  assert.equal(els.fuzzerResultsBody._rows, els.fuzzerResultsBody.innerHTML);
});

test("decoder JWT parser trims whitespace and hasher entropy/ruler stay bounded", () => {
  const jwtSrc = fs.readFileSync(path.join(__dirname, "../web/decoder/lib/custom-jwt.js"), "utf8");
  const jwtCtx = vm.createContext({ atob, btoa, TextEncoder, TextDecoder });
  vm.runInContext(jwtSrc, jwtCtx);

  const b64 = (obj) => Buffer.from(JSON.stringify(obj)).toString("base64url");
  const token = `${b64({ alg: "HS256", typ: "JWT" })}.${b64({ sub: "user" })}.sig`;
  const parts = jwtCtx.splitToken(`  ${token}\n`);
  assert.equal(parts.header, b64({ alg: "HS256", typ: "JWT" }));
  assert.equal(parts.signature, "sig");
  assert.deepEqual(JSON.parse(jwtCtx.decodeUtf8Base64Url(` ${parts.payload}\n`)), { sub: "user" });

  const hasherSrc = fs.readFileSync(path.join(__dirname, "../web/decoder/hasher.js"), "utf8");
  const entropyFn = hasherSrc.match(/^function calculateEntropy\([\s\S]*?^\}/m)[0];
  const rulerFn = hasherSrc.match(/^  ruler : function \([\s\S]*?^  \}/m)[0];
  const hasherCtx = vm.createContext({});
  vm.runInContext(`${entropyFn}\nvar hasher = { ${rulerFn} };`, hasherCtx);

  const longEntropy = hasherCtx.calculateEntropy("Aa1!".repeat(60));
  assert.ok(Number.isFinite(Number(longEntropy.bits)), `expected finite bits, got ${longEntropy.bits}`);
  assert.equal(longEntropy.strength, "Very strong");
  assert.equal(hasherCtx.calculateEntropy("").bits, "0.00");

  assert.ok(hasherCtx.hasher.ruler("abcd", 1).includes("<span"));
  assert.equal(hasherCtx.hasher.ruler("a".repeat(2049), 1), "");
});

test("TCP Replay marks host/port/TLS edits dirty and stays open when another TCP connection is chosen", async () => {
  let nodes = new Map();
  function node() {
    return {
      value: "", checked: false, children: [], dataset: {}, listeners: {}, textContent: "",
      disabled: false, hidden: false, attributes: {},
      classList: { toggle() {} },
      setAttribute(k, v) { this.attributes[k] = v; },
      addEventListener(e, f) { this.listeners[e] = f; },
      append(...n) { this.children.push(...n); },
      replaceChildren(...n) { this.children = [...n]; },
    };
  }
  const document = {
    getElementById(id) { if (!nodes.has(id)) nodes.set(id, node()); return nodes.get(id); },
    createElement: node,
  };
  const replay = tcp.createReplayController({
    document,
    sessionId: () => "s1",
    writePath: (p) => p,
    request: async () => ({ ok: true, status: 200, json: async () => ({}) }),
  });
  const rec1 = { id: "c1", target: "a.example.com:9000", status: "closed", server_tls: false, chunks: [] };
  replay.load(rec1);
  document.getElementById("tcpReplayHost").value = "edited.example.com";
  document.getElementById("tcpReplayHost").listeners.input();
  replay.load(rec1);
  assert.equal(document.getElementById("tcpReplayHost").value, "edited.example.com");

  // Choosing a connection in the list is select(): the detail is none while
  // the chosen record loads, so the panel passes through "no connection".
  nodes = new Map();
  const records = {
    c1: { id: "c1", protocol: "tcp", target: "a.example.com:9000", status: "closed", chunks: [] },
    c2: { id: "c2", protocol: "tcp", target: "b.example.com:9001", status: "closed", chunks: [] },
    c3: { id: "c3", protocol: "udp", target: "a.example.com:5353", status: "closed", chunks: [] },
  };
  const controller = tcp.createController({
    document,
    intercept: true,
    sessionId: () => "s1",
    readPath: (p) => p,
    writePath: (p) => p,
    openSettings() {},
    request: async (path) => ({
      ok: true,
      status: 200,
      json: async () => {
        const id = /\/api\/tcp\/connections\/([^/?]+)$/.exec(path)?.[1];
        if (id) return records[id];
        return path.endsWith("/pending") ? { items: [] } : { enabled: false, revision: 1, direction: "both" };
      },
    }),
  });
  const shows = (id) => document.getElementById(id).hidden === false;
  await controller.select("c1");
  document.getElementById("tcpReplayTab").listeners.click();
  assert.equal(shows("tcpReplaySurface"), true);
  assert.equal(document.getElementById("tcpReplayHost").value, "a.example.com");
  await controller.select("c2");
  assert.equal(shows("tcpReplaySurface"), true, "Replay stays open for the next TCP connection");
  assert.equal(document.getElementById("tcpReplayHost").value, "b.example.com");
  await controller.select("c3");
  assert.equal(shows("tcpStreamSurface"), true, "a UDP connection has no Replay");
  assert.equal(document.getElementById("tcpReplayHost").value, "b.example.com");
  await controller.select("c1");
  assert.equal(shows("tcpStreamSurface"), true, "Replay does not come back after a connection that had none");
  document.getElementById("tcpReplayTab").listeners.click();
  const loading = controller.select("c2");
  document.getElementById("tcpStreamTab").listeners.click();
  await loading;
  assert.equal(shows("tcpStreamSurface"), true, "a tab picked while the connection loads is kept");
});
