// Passive inspector metadata only, using synthetic saved-record fixtures.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
const c = loadFunctions(["recordProtocol", "normalizedHeaders"]);
const ordinaryHeaders = [{ name: "content-type", value: "text/plain" }];
const pseudoHeaders = [{ name: ":method", value: "GET" }];
function check(record, expected) {
  assert.equal(c.recordProtocol(record), expected);
}

for (const headers of [[], ordinaryHeaders, undefined]) {
  test(`explicit HTTP/2 metadata wins without pseudo-headers (${JSON.stringify(headers)})`, () => {
    check({ http_version: "HTTP/2", request: { headers } }, "HTTP/2");
  });
}

for (const version of ["HTTP/1.0", "HTTP/1.1"]) {
  test(`${version} metadata takes precedence over incidental pseudo-header names`, () => {
    check({ http_version: version, request: { headers: pseudoHeaders } }, version);
  });
}

for (const version of ["HTTP/0.9", "HTTP/3"]) {
  test(`${version} is named instead of HTTP/1`, () => {
    check({ http_version: version, request: { headers: ordinaryHeaders } }, version);
  });
}

test("HTTP/2 metadata remains usable when legacy request metadata is absent", () => {
  check({ http_version: "HTTP/2" }, "HTTP/2");
});

for (const http_version of [undefined, null, ""]) {
  test(`with ${JSON.stringify(http_version)} recorded the headers tell the family, and no version is made up`, () => {
    check({ http_version, request: { headers: pseudoHeaders } }, "HTTP/2");
    check({ http_version, request: { headers: ordinaryHeaders } }, "HTTP/1");
  });
}

test("the response protocol does not replace captured request protocol metadata", () => {
  check({ http_version: "HTTP/1.1", response_http_version: "HTTP/2", request: { headers: ordinaryHeaders } }, "HTTP/1.1");
  check({ http_version: "HTTP/2", response_http_version: "HTTP/1.1", request: { headers: ordinaryHeaders } }, "HTTP/2");
});
