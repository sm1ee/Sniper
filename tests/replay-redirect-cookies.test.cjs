// Synthetic requests only: the one that Follow makes is read, and none is sent.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

async function follow(from, location, setCookies, sent = ["base=1"], path) {
  const url = new URL(from);
  const target = { scheme: url.protocol.slice(0, -1), host: url.hostname, port: url.port };
  const headers = [{ name: "Host", value: url.host }, { name: "Authorization", value: "Basic example" },
    ...sent.map((value) => ({ name: "Cookie", value }))];
  const response = { headers: [{ name: "Location", value: location },
    ...setCookies.map((value) => ({ name: "Set-Cookie", value }))] };
  const tab = { id: "tab", requestText: "", responseRecord: { status: 302, response } };
  let made;
  const c = loadFunctions([
    "followRedirect", "normalizedHeaders", "headerNameEquals", "buildUrlFromTarget", "joinAuthority",
    "isDefaultPortForScheme", "defaultHttpPortForScheme", "stripIpv6Brackets", "normalizePortValue",
    "redirectTargetsSameOrigin", "isRedirectCredentialHeader", "isRedirectRequestBodyHeader",
    "httpRequestAuthoritiesEquivalent", "normalizeHttpRequestAuthority", "normalizeRepeaterTargetInput", "authorityToTargetState",
  ], {
    URL, els: {}, showToast(message) { throw new Error(message); },
    getActiveReplayTab: () => tab,
    isReplayTabSending: () => false, cloneReplayTabState: () => null,
    createDefaultEditableRequest: () => ({}), getRepeaterTargetConfig: () => target,
    parseEditableRawRequest: () => ({ ...target, method: "GET", path: path ?? url.pathname + url.search, headers, body: "" }),
    replayEffectiveHttpVersion: () => null, buildEditableRawRequest: () => "",
    requireOkResponse: async () => {},
    fetch: async (_path, { body }) => ({ json: async () => JSON.parse(body) }),
    canStoreReplayRequest(_text, request) { made = request; return false; },
  });
  await c.followRedirect();
  const value = (name) => made.headers.find((header) => header.name.toLowerCase() === name)?.value;
  return { cookie: value("cookie"), authorization: value("authorization"), to: `${value("host")}${made.path}` };
}

const cookieTo = async (...args) => (await follow(...args)).cookie;
const SHOP = "http://shop.example.com:8080/go";

test("Follow does not send a cookie that the site took back", async () => {
  for (const gone of ["base=; Max-Age=0; Path=/", "base=x; Max-Age=-1", "base=x; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Path=/",
    // Max-Age counts, where there are both.
    "base=x; Expires=Fri, 01 Jan 2100 00:00:00 GMT; Max-Age=0"]) {
    assert.equal(await cookieTo(SHOP, "/show", [gone, "n=1"]), "n=1", gone);
  }
  for (const kept of ["base=2; Max-Age=60", "base=2; Expires=Fri, 01 Jan 2100 00:00:00 GMT", "base=2; Expires=soon", "base=2; Path=/"]) {
    assert.equal(await cookieTo(SHOP, "/show", [kept]), "base=2", kept);
  }
});

test("Follow keeps a cookie to its path and its domain", async () => {
  assert.equal(await cookieTo(SHOP, "/show", ["p=1; Path=/admin"]), "base=1");
  assert.equal(await cookieTo(SHOP, "/administrator", ["p=1; Path=/admin"]), "base=1");
  assert.equal(await cookieTo(SHOP, "/admin", ["p=1; Path=/admin"]), "base=1; p=1");
  assert.equal(await cookieTo(SHOP, "/admin", ["p=1; Path=/admin/"]), "base=1");
  assert.equal(await cookieTo(SHOP, "/admin/users", ["p=1; Path=/admin"]), "base=1; p=1");
  // Without a Path it is that of the directory that set it.
  assert.equal(await cookieTo("http://shop.example.com/auth/login", "/home", ["p=1"]), "base=1");
  assert.equal(await cookieTo("http://shop.example.com/auth/login", "/auth/done", ["p=1"]), "base=1; p=1");
  assert.equal(await cookieTo(SHOP, "/show", ["d=1; Domain=other.example.com"]), "base=1");
  // One that another path has is not taken back either.
  assert.equal(await cookieTo(SHOP, "/show", ["base=; Max-Age=0; Path=/admin"]), "base=1");
  // A sign-in on one host for all of the domain.
  assert.equal(await cookieTo("https://login.example.com/", "https://shop.example.com/", ["all=1; Domain=.example.com; Secure", "own=1"]), "all=1");
});

test("cookies stay with the host on another port and from http to https", async () => {
  for (const to of ["http://shop.example.com:9090/show", "https://shop.example.com/show"]) {
    const made = await follow(SHOP, to, ["n=1", "s=1; Secure"]);
    assert.equal(made.cookie, to.startsWith("https") ? "base=1; n=1; s=1" : "base=1; n=1", to);
    assert.equal(made.authorization, undefined, "that one is for the origin");
  }
  assert.equal((await follow(SHOP, "/show", [])).authorization, "Basic example");
  assert.equal(await cookieTo(SHOP, "http://other.example.com/", ["n=1"]), undefined);
  // Which of the request's own were Secure is not known.
  assert.equal(await cookieTo("https://shop.example.com/", "http://shop.example.com/", ["n=1", "s=1; Secure"]), "n=1");
});

// A sign-in often clears an older cookie of the same name on another path or for the whole domain.
test("cookies of one name are apart when their domain or path is", async () => {
  const from = "https://shop.example.com/login";
  const cleared = "sid=; Path=/; Domain=.example.com; Max-Age=0";
  for (const set of [["sid=new; Path=/; Secure", cleared], [cleared, "sid=new; Path=/; Secure"]]) {
    assert.equal(await cookieTo(from, "/home", set, ["sid=old"]), "sid=new", set.join(" | "));
  }
  assert.equal(await cookieTo(from, "/app/home", ["sid=new; Path=/", "sid=; Path=/app; Max-Age=0"]), "base=1; sid=new");
  assert.equal(await cookieTo(from, "/home", ["sid=1; Path=/", "sid=2; Path=/"]), "base=1; sid=2");
  // Many servers read only the first, and a browser puts the longest path there.
  assert.equal(await cookieTo(from, "/admin", ["sid=1; Path=/", "sid=2; Path=/admin"]), "base=1; sid=2; sid=1");
});

test("an Expires that is no date does not remove a cookie", async () => {
  for (const expires of ["0", "-1", "1970-01-01 00:00:00"]) {
    assert.equal(await cookieTo(SHOP, "/show", [`sid=new; Expires=${expires}`]), "base=1; sid=new", expires);
  }
  assert.equal(await cookieTo(SHOP, "/show", ["base=x; Expires=Thu, 01-Jan-1970 00:00:01 GMT"]), undefined);
});

test("a cookie for a whole top level goes nowhere", async () => {
  assert.equal(await cookieTo("https://shop.example.com/", "https://www.example.com/", ["sid=1; Domain=com"]), undefined);
  assert.equal(await cookieTo("https://shop.example.com/", "/show", ["sid=1; Domain=com"]), "base=1");
  assert.equal(await cookieTo("http://localhost/", "/show", ["sid=1; Domain=localhost"]), "base=1; sid=1");
});

// The answer is that server's, whatever the request line said.
test("Follow stays with the server that answered when the target is a whole URL", async () => {
  for (const target of ["http://internal.example.com/admin", "http://shop.example.com:8080/go", "HTTP://internal.example.com?a"]) {
    const made = await follow(SHOP, "/login", [], ["base=1"], target);
    assert.equal(made.to, "shop.example.com:8080/login", target);
    assert.equal(made.cookie, "base=1", target);
  }
  assert.equal((await follow(SHOP, "next", [], ["base=1"], "http://internal.example.com/a/b")).to, "shop.example.com:8080/a/next");
});
