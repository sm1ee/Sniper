// The client's scope check must agree with src/scope.rs: History drops a row
// whose update the client calls out of scope.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

function inScope(host, scope_patterns = [], excluded_scope_patterns = []) {
  const state = { runtime: { scope_patterns, excluded_scope_patterns } };
  const context = loadFunctions(["isInScopeHost", "hostMatchesScopePattern", "normalizeHostForMatching", "asciiHost", "hostWithoutPort"], { state, URL });
  return context.isInScopeHost(host);
}

test("globs, root dots and ports match as the server's matcher does", () => {
  assert.equal(inScope("api-v2.example.com", ["api-*.example.com"]), true);
  assert.equal(inScope("web.example.com", ["api-*.example.com"]), false);
  assert.equal(inScope("anything.example.net", ["*"]), true);
  assert.equal(inScope("example.com.", ["*.example.com"]), true);
  assert.equal(inScope("a.example.com:8443", ["*.example.com"]), true);
  assert.equal(inScope("notexample.com", ["*.example.com"]), false);
  assert.equal(inScope("EXAMPLE.com", ["example.com"]), true);
  assert.equal(inScope("ab", ["a*b*b"]), false, "literals cannot overlap");
  assert.equal(inScope("[0:0:0:0:0:0:0:1]:8443", ["::1"]), true);
  assert.equal(inScope("[2001:0db8::1]", ["2001:db8::1"]), true);
  assert.equal(inScope("[::2]:8443", ["0:0:0:0:0:0:0:1"]), false);
});

// src/scope.rs writes an IP literal as IpAddr::to_canonical().to_string().
test("an IPv4-mapped IPv6 literal is the IPv4 address it stands for", () => {
  assert.equal(inScope("[::ffff:1.2.3.4]:443", ["1.2.3.4"]), true);
  assert.equal(inScope("[::ffff:1.2.3.4]:443", ["1.2.3.*"]), true);
  assert.equal(inScope("[::FFFF:102:304]", ["1.2.3.4"]), true);
  assert.equal(inScope("1.2.3.4:443", ["::ffff:1.2.3.4"]), true);
  assert.equal(inScope("[::ffff:1.2.3.5]:443", ["1.2.3.4"]), false);
  assert.equal(inScope("[::ffff:255.0.128.9]", ["255.0.128.9"]), true);
  assert.equal(inScope("[::1.2.3.4]", ["1.2.3.4"]), false, "only the mapped range is IPv4");
});

test("a host that is not an IPv6 literal is not read as one", () => {
  assert.equal(inScope("x@[::1", ["::1"]), false);
  assert.equal(inScope("x@[::1", ["x@[::1"]), true);
  assert.equal(inScope("[::1]:8443", ["::1"]), true);
});

test("excludes work with and without includes", () => {
  assert.equal(inScope("log-1.example.com", [], ["log-*.example.com"]), false);
  assert.equal(inScope("app.example.com", [], ["log-*.example.com"]), true);
  assert.equal(inScope("log-1.example.com", ["*.example.com"], ["log-*.example.com"]), false);
  assert.equal(inScope("app.example.com", ["*.example.com"], ["log-*.example.com"]), true);
});

test("an IPv4 address is the same however it is written", () => {
  const written = ["127.0.0.1", "127.1", "2130706433", "0x7f.0.0.1", "0x7f000001"];
  for (const host of written) {
    for (const pattern of [...written, "127.0.*"]) assert.equal(inScope(host, [pattern]), true, `${host} and ${pattern}`);
    assert.equal(inScope(host, ["127.0.0.2"]), false, host);
  }
  for (const host of ["1.example.com", "example.com.1x", "127.0.0.1.example.com", "a.0x1"]) assert.equal(inScope(host, [host]), true);
});
