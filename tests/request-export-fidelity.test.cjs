// A copied command sends the request it was copied from, or says that it cannot.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const c = loadFunctions([
  "parseRequestForExport", "parseHeaderLineForExport", "exportHeaderValue", "exportableHeaderCandidates",
  "requestFormatExportBlockedReason", "fetchExportBlockedReason", "requestToCurl", "requestToPython", "requestToFetch",
  "requestToPowerShell", "encodedUrlNote", "exportableHeaders", "exportableHeadersForUrl", "isHttpPseudoHeaderName", "hostHeaderDiffersFromUrl",
  "httpRequestAuthoritiesEquivalent", "normalizeHttpRequestAuthority", "curlHttpVersionFlag", "urlNeedsPathAsIs",
  "rawPathFromUrlString", "shellQuote", "normalizedHeaders", "headerNameEquals", "normalizeReplayHttpVersion",
  "buildUrlFromTarget", "normalizeRepeaterTargetInput", "authorityToTargetState", "stripIpv6Brackets", "normalizePortValue",
  "defaultHttpPortForScheme", "isDefaultPortForScheme", "joinAuthority", "packetRequestText",
], { URL, TextEncoder });
const parse = (text) => c.parseRequestForExport(text, "https", "example.com", "");
const get = (path) => parse(`GET ${path} HTTP/1.1\nHost: example.com`);

test("a path that Python, fetch and PowerShell would change is left to cURL", () => {
  for (const [format, label] of [["python", "Python"], ["fetch", "Fetch"], ["powershell", "PowerShell"]]) {
    for (const path of ["/a/../b", "/a/%2e%2e/b", "/./b?x=1"]) {
      assert.equal(c.requestFormatExportBlockedReason(get(path), format),
        `${label} cannot send this path as it is. Use cURL export instead.`, `${format} ${path}`);
    }
    assert.equal(c.requestFormatExportBlockedReason(get("/a/b?next=/../c"), format), "");
  }
  // A browser and .NET read \ as /.
  // requests writes \ as %5C, and takes the escape off a letter, a digit and -._~.
  assert.match(c.requestFormatExportBlockedReason(get("/a\\b"), "python"), /as it is/);
  assert.match(c.requestFormatExportBlockedReason(get("/%61dmin"), "python"), /as it is/);
  assert.match(c.requestFormatExportBlockedReason(get("/a?id=%31"), "python"), /as it is/);
  // One % alone makes it escape every other one too: %20 becomes %2520.
  assert.match(c.requestFormatExportBlockedReason(get("/a?q=%20&r=100%"), "python"), /as it is/);
  assert.equal(c.requestFormatExportBlockedReason(get("/%61dmin"), "fetch"), "");
  assert.equal(c.requestFormatExportBlockedReason(get("/a%2Fb?q=%20%26&r=100%25"), "python"), "");
  assert.match(c.requestFormatExportBlockedReason(get("/a\\b"), "fetch"), /as it is/);
  assert.match(c.requestFormatExportBlockedReason(get("/a\\b"), "powershell"), /as it is/);
  assert.equal(c.requestFormatExportBlockedReason(get("/a?x=\\b"), "fetch"), "");
});

// Measured with requests 2.34 on urllib3 2.7, and with the URL of Node.
test("a copy names the characters of the URL that its library sends encoded", () => {
  const first = (format, path) => c[format](get(path)).split("\n")[0];
  assert.equal(first("requestToPython", "/a?filter[name]=a|b"), "# requests percent-encodes [ ] | in this URL. cURL sends it as it is.");
  assert.equal(first("requestToFetch", "/{id}?q='\"><svg>"), "// fetch percent-encodes { } ' \" > < in this URL. cURL sends it as it is.");
  assert.equal(first("requestToPowerShell", "/x?q=\"><svg>"), "# PowerShell percent-encodes \" > < in this URL. cURL sends it as it is.");
  assert.equal(first("requestToPython", "/a/b?c=1&d='(x)'"), "import requests");
  assert.match(first("requestToFetch", "/a?filter[name]=a|b"), /^fetch\(/);
  assert.match(first("requestToPowerShell", "/a?filter[name]=b"), /^Invoke-WebRequest/);
});

test("a body without a Content-Type is sent without one", () => {
  const plain = parse("POST /x HTTP/1.1\nHost: example.com\n\na=1");
  assert.match(c.requestToCurl(plain), /-H 'Content-Type:' \\\n/);
  assert.match(c.requestToFetch(plain), /body: new TextEncoder\(\)\.encode\("a=1"\)/);
  const typed = parse("POST /x HTTP/1.1\nHost: example.com\ncontent-type: text/plain\n\na=1");
  assert.doesNotMatch(c.requestToCurl(typed), /'Content-Type:'/);
  assert.match(c.requestToFetch(typed), /body: "a=1"/);
  assert.doesNotMatch(c.requestToCurl(get("/x")), /Content-Type/);
});

test("PowerShell sends text beyond ASCII as UTF-8", () => {
  const body = (text) => c.requestToPowerShell(parse(`POST /x HTTP/1.1\nHost: example.com\nContent-Type: text/plain\n\n${text}`));
  assert.match(body("한글 '1'"), /-Body \(\[Text\.Encoding\]::UTF8\.GetBytes\('한글 ''1'''\)\)$/);
  assert.match(body("plain"), /-Body 'plain'$/);
});

test("a packet of the Map without a body is copied without one", () => {
  const request = { method: "GET", path: "/x", http_version: "HTTP/1.1", headers: [{ name: "Host", value: "example.com" }] };
  assert.equal(parse(c.packetRequestText({ ...request, body: "" })).bodyProvided, false);
  assert.equal(parse(c.packetRequestText({ ...request, body: "a=1" })).body, "a=1");
});

test("a target that is no path is sent to the server that the request goes to", () => {
  for (const target of ["http://internal.example.com/admin", "@other.example.com/x", "a", "*"]) {
    const parsed = get(target);
    assert.match(c.requestToCurl(parsed), new RegExp(`--request-target '${target.replace("*", "\\*")}' [^]*'https://example\\.com/'$`), target);
    for (const format of ["python", "fetch", "powershell"]) {
      assert.match(c.requestFormatExportBlockedReason(parsed, format), /cannot send the request target/, `${format} ${target}`);
    }
  }
});

test("chunks that are written by hand are left out of a copy, with the reason", () => {
  const post = (coding, body) => parse(`POST /x HTTP/1.1\nHost: example.com\n${coding}\nContent-Type: text/plain\n\n${body}`);
  for (const [coding, body] of [
    ["Transfer-Encoding: chunked", "5\r\nhello\r\n0\r\n\r\n"], ["transfer-encoding: gzip, Chunked", "5;a=b\nhello\n0\n\n"],
    ["Transfer-Encoding: chunked", "0\r\n\r\nG"],
  ]) {
    for (const format of ["curl", "python", "fetch", "powershell"]) {
      assert.match(c.requestFormatExportBlockedReason(post(coding, body), format), /chunks/, `${format} ${coding}`);
    }
  }
  // A body that was read out of its chunks is copied, and so is one of numbers.
  assert.equal(c.requestFormatExportBlockedReason(post("Transfer-Encoding: chunked", "hello"), "curl"), "");
  assert.equal(c.requestFormatExportBlockedReason(post("X-A: chunked", "5\r\nhello"), "curl"), "");
});

test("headers that no copied command sends as written are left out of a copy, with the reason", () => {
  const post = (...lines) => parse(`POST /x HTTP/1.1\nHost: example.com\n${lines.join("\n")}\nContent-Type: text/plain\n\nhello`);
  const blocked = (...lines) => c.requestFormatExportBlockedReason(post(...lines), "curl");
  try {
    for (const update of [true, false]) {
      c.state.autoContentLength = update;
      assert.match(blocked("Content-Length : 99", "Content-Length: 5"), /"Content-Length "/);
      assert.match(blocked("Transfer-Encoding : chunked", "Content-Length: 5"), /"Transfer-Encoding "/);
      assert.match(blocked("@/etc/hosts: 1"), /"@\/etc\/hosts"/);
      assert.match(blocked("X-A: 1", " X-B: 2"), /" X-B"/);
      assert.match(blocked("Content-Length: 5", "Content-Length: 5"), /Content-Length/);
      assert.match(blocked("Transfer-Encoding: chunked", "Content-Length: 5"), /Content-Length/);
      assert.equal(blocked("Content-Length: 5"), "");
      assert.equal(blocked("Transfer-Encoding: chunked"), "");
      // Send puts a stale length right, unless it was told to keep it.
      assert.equal(blocked("Content-Length: 3"), update ? "" : "This request has a Content-Length of its own, and no copied command can send it.");
    }
  } finally {
    delete c.state.autoContentLength;
  }
});

test("Copy URL names the server that the request goes to, with the whole target", () => {
  const copied = [];
  const url = loadFunctions([
    "copyReplayUrl", "transactionUrlFromSource", "deriveRepeaterRequest", "parseEditableRawRequest", "splitRawHttpMessage", "headerValue",
    "parseReplayHttpVersionToken", "editableRequestBodyLength", "buildUrlFromTarget", "normalizeRepeaterTargetInput", "authorityToTargetState",
    "stripIpv6Brackets", "normalizePortValue", "defaultHttpPortForScheme", "isDefaultPortForScheme", "joinAuthority",
    "httpRequestAuthoritiesEquivalent", "normalizeHttpRequestAuthority", "normalizedHeaders", "headerNameEquals", "normalizeReplayHttpVersion",
  ], {
    URL, TextEncoder, document: { getElementById: () => null }, state: {}, showToast() {}, getActiveReplayTab: () => null,
    getReplayExportTarget: () => ({ scheme: "https", host: "shop.example.com", port: "443" }),
    copyTextToClipboard: async (text) => { copied.push(text); },
  });
  const copy = (line) => {
    url.copyReplayUrl({ baseRequest: { scheme: "https", host: "shop.example.com" }, requestText: `${line}\nHost: shop.example.com\n\n` });
    return copied.pop();
  };
  assert.equal(copy("GET /a?x=1 HTTP/1.1"), "https://shop.example.com/a?x=1");
  assert.equal(copy("GET http://internal.example.com/a?x=1 HTTP/1.1"), "https://shop.example.com/a?x=1");
  assert.equal(copy("GET /a b?x=1 HTTP/1.1"), "https://shop.example.com/a%20b?x=1");
  assert.equal(copy("\nGET /a HTTP/1.1"), "https://shop.example.com/a");
  const row = { scheme: "https", host: "shop.example.com", path: "http://internal.example.com" };
  assert.equal(url.transactionUrlFromSource(row), "https://shop.example.com/");
});
