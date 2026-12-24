// The Replay editor and its target fields only. No application or network.
const assert = require("node:assert/strict");
const vm = require("node:vm");
const test = require("node:test");
const { editorFixture, source } = require("./replay-editor-fixture.cjs");

const HOST = "127.0.0.1:10";
const origin = `GET /a HTTP/1.1\nHost: ${HOST}\n\n`;
const whole = `GET http://${HOST}/a HTTP/1.1\nHost: ${HOST}\n\n`;

// A tab that goes to port 9 under the name of port 10.
function setup(requestText = origin) {
  const f = editorFixture();
  for (const name of ["targetStatesEquivalent", "joinAuthority", "httpRequestAuthoritiesEquivalent",
    "normalizeHttpRequestAuthority"]) vm.runInContext(source(name), f.context);
  f.a.baseRequest = { ...f.a.baseRequest, scheme: "http", host: "127.0.0.1:9" };
  Object.assign(f.a, { requestText, targetScheme: "http", targetHost: "127.0.0.1", targetPort: "9" });
  f.render();
  f.type = (text) => f.edit(0, f.cv().view.state.doc.length, text);
  f.goesTo = () => {
    const { scheme, host, port } = f.context.getRepeaterTargetConfig(f.a);
    assert.equal(f.els.replayPortInput.value, port, "the Port field shows where it goes");
    return `${scheme}://${host}:${port}`;
  };
  return f;
}

test("a whole URL typed in the request line is the target, also when Host names it already", () => {
  const f = setup();
  f.type(whole);
  assert.equal(f.goesTo(), "http://127.0.0.1:10");
});

test("a whole URL is the target once Host agrees with it, not while it is typed", () => {
  const f = setup();
  f.type(whole.replaceAll(HOST, "127.0.0.1:1"));
  f.type(whole.replace(`Host: ${HOST}`, "Host: 127.0.0.1:1"));
  assert.equal(f.goesTo(), "http://127.0.0.1:1");
  f.type(whole);
  assert.equal(f.goesTo(), "http://127.0.0.1:10");
});

test("a whole URL beside a Host that names another server leaves the target", () => {
  const f = setup();
  f.type(whole.replace(`http://${HOST}/a`, "http://internal.example.com/a"));
  assert.equal(f.goesTo(), "http://127.0.0.1:9");
});

test("a path or a Host alone leaves the target", () => {
  const f = setup();
  f.type(origin.replace("/a", "/b"));
  f.type(origin.replace(HOST, "shop.example.com"));
  assert.equal(f.goesTo(), "http://127.0.0.1:9");
});

test("a target chosen after the URL stays while the rest is edited", () => {
  const f = setup(whole);
  f.type(whole.replace("/a", "/b"));
  assert.equal(f.goesTo(), "http://127.0.0.1:9");
});
