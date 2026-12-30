const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const zlib = require("node:zlib");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const toasts = [];
const c = loadFunctions([
  "recordToFormat", "historyRequestExportBlockedReason",
  "buildRawRequest", "buildRawRequestHead", "renderBody", "safeDecodeBase64", "mergeHeaders", "normalizedHeaders", "headerNameEquals",
  "parseRequestForExport", "parseHeaderLineForExport", "normalizeReplayHttpVersion",
  "exportHeaderValue", "exportableHeaderCandidates", "buildUrlFromTarget", "normalizeRepeaterTargetInput",
  "authorityToTargetState", "stripIpv6Brackets", "normalizePortValue", "defaultHttpPortForScheme",
  "isDefaultPortForScheme", "joinAuthority", "requestToPython", "requestToFetch", "requestToPowerShell",
  "requestToCurl", "shellQuote", "curlHttpVersionFlag", "urlNeedsPathAsIs", "rawPathFromUrlString",
  "exportableHeaders", "exportableHeadersForUrl", "isHttpPseudoHeaderName", "hostHeaderDiffersFromUrl",
  "httpRequestAuthoritiesEquivalent", "normalizeHttpRequestAuthority", "fetchExportBlockedReason", "requestFormatExportBlockedReason",
  "replayRequestToFormat", "getReplayExportTarget",
], {
  URL, TextEncoder,
  showToast: (...args) => toasts.push(args),
  deriveRepeaterRequest: tab => ({ body: tab.body || "", body_encoding: tab.body_encoding || "utf8" }),
  getRepeaterTargetConfig: () => ({ scheme: "https", host: "example.com", port: "" }),
});
const formats = ["curl", "python", "fetch", "powershell"];
const objectFormats = ["python", "fetch", "powershell"];
function record(body = "fixture", headers = []) {
  return {
    id: "fixture", kind: "http", method: "POST", scheme: "https", host: "example.com",
    path: "/export?key=one&key=two", http_version: "HTTP/1.1",
    request: {
      headers: [{ name: "host", value: "example.com" }, ...headers],
      body_preview: body, body_encoding: "utf8", body_size: Buffer.byteLength(body), preview_truncated: false,
    },
  };
}
function decodedRecord(body, contentType = "application/json") {
  const gzip = zlib.gzipSync(Buffer.from(body));
  assert.equal(zlib.gunzipSync(gzip).toString("utf8"), body);
  const result = record(body, [
    { name: "Content-Type", value: contentType },
    { name: "cOnTeNt-EnCoDiNg", value: "gzip" },
    { name: "Content-Length", value: String(gzip.length) },
    { name: "x-fixture", value: "retained" },
  ]);
  Object.assign(result.request, {
    content_decoded: true, body_size: gzip.length, decoded_body_size: Buffer.byteLength(body), content_type: contentType,
  });
  return result;
}
function inspectFetch(source) {
  let args;
  vm.runInNewContext(source, {
    atob, Uint8Array, fetch: (...input) => { args = input; return Promise.resolve({ text: async () => "" }); },
    console: { log() {} },
  });
  assert.ok(args);
  // Construct the request bytes; never invoke native fetch or contact an origin.
  return new Request(...args);
}

for (const [label, body, contentType] of [
  ["JSON", '{"fixture":"café 😀","items":[1,2]}', "application/json"],
  ["text with CRLF", "\r\n café 😀\r\nlast\r\n\r\n", "text/plain;charset=utf-8"],
  ["empty decoded gzip", "", "text/plain"],
]) {
  for (const format of formats) {
    test(`${format} exports ${label} with decoded entity headers`, async () => {
      const result = decodedRecord(body, contentType);
      const snapshot = JSON.stringify(result);
      const displayed = c.buildRawRequest(result);
      assert.match(displayed, /cOnTeNt-EnCoDiNg: gzip/);
      const exported = c.recordToFormat(result, format);
      assert.ok(exported);
      assert.doesNotMatch(exported, /content-(encoding|length)/i);
      assert.match(exported, /x-fixture/);
      assert.equal(JSON.stringify(result), snapshot);
      assert.equal(c.buildRawRequest(result), displayed);
      if (format === "fetch") {
        const request = inspectFetch(exported);
        assert.equal(request.headers.get("content-encoding"), null);
        assert.deepEqual(Buffer.from(await request.arrayBuffer()), Buffer.from(body));
      }
    });
  }
}

for (const format of formats) {
  test(`${format} preserves Content-Encoding when content_decoded is false or omitted`, () => {
    // Unknown encodings are retained by the capture model and may still contain UTF-8 text.
    for (const decoded of [false, undefined]) {
      const result = record("fixture\r\n", [{ name: "Content-Encoding", value: "x-fixture-encoding" }]);
      if (decoded !== undefined) result.request.content_decoded = decoded;
      const exported = c.recordToFormat(result, format);
      assert.match(exported, /Content-Encoding/);
      assert.match(exported, /x-fixture-encoding/);
    }
  });
  test(`${format} still blocks missing preview bytes and truncated decoded text`, () => {
    const gzip = zlib.gzipSync(Buffer.from("fixture"));
    const cases = [
      { body_preview: gzip.toString("base64"), body_encoding: "base64", body_size: 100, preview_truncated: true },
      // A zero preview cap retains metadata and a truncation flag, but no body bytes.
      { body_preview: "", body_encoding: "base64", body_size: gzip.length, preview_truncated: true },
      { body_preview: "partial", body_encoding: "utf8", body_size: gzip.length, content_decoded: true, decoded_body_size: 100, preview_truncated: true },
    ];
    for (const input of cases) {
      const result = record();
      Object.assign(result.request, input);
      assert.equal(c.recordToFormat(result, format), "");
      assert.match(toasts.at(-1)[0], /Truncated/);
    }
  });
}

// It was refused: "Binary captured request bodies cannot be exported safely."
test("a body that is no text goes into each format as its bytes", async () => {
  const bytes = Buffer.from(Array.from({ length: 256 * 300 }, (_, at) => at & 255)), base64 = bytes.toString("base64");
  const captured = record(base64, [{ name: "Content-Type", value: "image/png" }, { name: "Content-Length", value: String(bytes.length) }]);
  Object.assign(captured.request, { body_encoding: "base64", body_size: bytes.length, content_type: "image/png" });
  const draft = { requestText: `POST /export?key=one HTTP/1.1\nHost: example.com\nContent-Type: image/png\n\n${base64}`, body_encoding: "base64" };
  for (const [from, text] of [["a row", (format) => c.recordToFormat(captured, format)], ["a tab", (format) => c.replayRequestToFormat(format, draft)]]) {
    assert.ok(text("curl").startsWith(`echo '${base64}' | base64 --decode | curl -X 'POST' `), from);
    assert.match(text("curl"), / --data-binary @- /);
    assert.doesNotMatch(text("curl"), /--data-raw/);
    assert.ok(text("python").startsWith("import base64\nimport requests\n"), from);
    assert.ok(text("python").includes(`\ndata = base64.b64decode("${base64}")\n`), from);
    assert.ok(text("powershell").endsWith(`-Body ([Convert]::FromBase64String('${base64}'))`), from);
    assert.deepEqual(Buffer.from(await inspectFetch(text("fetch")).arrayBuffer()), bytes, from);
  }
  // What a row shows of a text in another charset is not what was sent.
  Object.assign(captured.request, { body_preview: "x9E=", content_type: "text/plain; charset=euc-kr" });
  assert.match(c.recordToFormat(captured, "curl"), /^echo 'x9E=' /);
});

test("chunks and a length by hand keep a body that is no text from being copied too, and so does a draft that is no Base64", () => {
  const draft = (body, ...headers) => ({ requestText: `POST /x HTTP/1.1\nHost: example.com\n${headers.join("\n")}\n\n${body}`, body_encoding: "base64" });
  const reason = (tab) => (c.replayRequestToFormat("curl", tab) ? "" : toasts.at(-1)[0]);
  assert.match(reason(draft(Buffer.from("2\r\n\xff\0\r\n0\r\n\r\n", "latin1").toString("base64"), "Transfer-Encoding: chunked")), /chunks/);
  assert.equal(reason(draft("/wA=", "Transfer-Encoding: chunked")), "");
  assert.equal(reason(draft("no Base64!", "X-A: 1")), "Enter a valid Base64 body.");
  c.state.autoContentLength = false;
  assert.equal(reason(draft("/wA=", "Content-Length: 2")), "");
  assert.match(reason(draft("/wA=", "Content-Length: 4")), /Content-Length of its own/);
  delete c.state.autoContentLength;
});

for (const format of objectFormats) {
  for (const secondName of ["x-fixture", "X-FiXtUrE"]) {
    test(`${format} refuses repeated ${secondName} rather than losing values`, () => {
      const result = record("fixture", [
        { name: "x-fixture", value: "first" }, { name: "x-between", value: "middle" },
        { name: secondName, value: "second" },
      ]);
      const snapshot = JSON.stringify(result);
      assert.equal(c.recordToFormat(result, format), "");
      assert.match(toasts.at(-1)[0], /repeated headers/i);
      assert.match(toasts.at(-1)[0], /cURL/);
      const parsed = c.parseRequestForExport(c.buildRawRequest(result), "https", "example.com", "");
      const exporter = { python: "requestToPython", fetch: "requestToFetch", powershell: "requestToPowerShell" }[format];
      assert.equal(c[exporter](parsed), "");
      assert.equal(c.replayRequestToFormat(format, { requestText: c.buildRawRequest(result) }), "");
      assert.equal(JSON.stringify(result), snapshot);
    });
  }
  test(`${format} permits unique fields, the cookie fields of an HTTP/2 request, and filtered length fields`, () => {
    const result = record("fixture", [
      { name: "Cookie", value: "first=1" }, { name: "cookie", value: "second=2" },
      { name: "x-fixture", value: "first" }, { name: "x-other", value: "second" },
      { name: "content-length", value: "7" }, { name: "Content-Length", value: "7" },
    ]);
    result.http_version = "HTTP/2";
    const exported = c.recordToFormat(result, format);
    assert.ok(exported);
    assert.match(exported, /first=1; second=2/);
    assert.doesNotMatch(exported, /content-length/i);
  });
  test(`${format} refuses the two Cookie lines of an HTTP/1.1 request rather than joining them`, () => {
    const result = record("fixture", [{ name: "Cookie", value: "role=user" }, { name: "cookie", value: "role=admin" }]);
    assert.equal(c.recordToFormat(result, format), "");
    assert.match(toasts.at(-1)[0], /repeated headers/i);
  });
}

function cookieRecord(httpVersion) {
  const result = record("", [
    { name: "Cookie", value: "role=user" }, { name: "X-Between", value: "1" }, { name: "Cookie", value: "role=admin" },
  ]);
  result.http_version = httpVersion;
  return result;
}

test("History shows and exports the Cookie lines of an HTTP/1.1 request as they were sent", () => {
  const result = cookieRecord("HTTP/1.1");
  assert.equal(c.buildRawRequest(result),
    "POST /export?key=one&key=two HTTP/1.1\nhost: example.com\nCookie: role=user\nX-Between: 1\nCookie: role=admin");
  const exported = c.recordToFormat(result, "curl");
  const at = ["-H 'Cookie: role=user'", "-H 'X-Between: 1'", "-H 'Cookie: role=admin'"].map(word => exported.indexOf(word));
  assert.ok(at[0] >= 0 && at[0] < at[1] && at[1] < at[2], exported);
});

// RFC 9113 8.2.3: an HTTP/2 request may carry its cookies as several fields,
// which are one header.
test("History shows the cookie fields of an HTTP/2 request as one header", () => {
  assert.equal(c.buildRawRequest(cookieRecord("HTTP/2")),
    "POST /export?key=one&key=two HTTP/2\nhost: example.com\nX-Between: 1\ncookie: role=user; role=admin");
});

test("cURL keeps repeated exported header fields and their order", () => {
  const result = record("fixture", [
    { name: "x-fixture", value: "first" }, { name: "x-between", value: "middle" },
    { name: "X-Fixture", value: "second" },
  ]);
  const exported = c.recordToFormat(result, "curl");
  assert.ok(exported.indexOf("x-fixture: first") < exported.indexOf("x-between: middle"));
  assert.ok(exported.indexOf("x-between: middle") < exported.indexOf("X-Fixture: second"));
});

test("Fetch retains its existing body and custom Host warnings", () => {
  const result = record("fixture");
  for (const method of ["GET", "HEAD"]) {
    result.method = method;
    assert.equal(c.recordToFormat(result, "fetch"), "");
    assert.match(toasts.at(-1)[0], /GET or HEAD/);
  }
  result.method = "POST";
  result.request.headers[0].value = "alternate.example.com";
  assert.equal(c.recordToFormat(result, "fetch"), "");
  assert.match(toasts.at(-1)[0], /custom Host/);
  assert.ok(c.recordToFormat(result, "python"));
});
