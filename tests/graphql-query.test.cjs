// GraphQL in Replay: the query with its line breaks and the variables, taken
// from the request and written back into it.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");
const graphql = require("../web/graphql-query.js");
const { editorFixture, source } = require("./replay-editor-fixture.cjs");
const { appSource } = require("./frontend-test-helpers.cjs");

const post = (body) => ({ method: "POST", path: "/graphql", headers: [], body, body_encoding: "utf8" });
const get = (target) => ({ method: "GET", path: target, headers: [], body: "", body_encoding: "utf8" });
const shown = (request) => graphql.operations(request)?.map(({ title, query, variables }) => [title, query, variables]);

test("a body, a batch and a URL say what they ask, operation by operation", () => {
  const body = '{"operationName":"User","query":"query User($id: ID!) {\\n  user(id: $id) { name }\\n}","variables":{"id":12345678901234567890}}';
  assert.deepEqual(shown(post(body)), [
    ["query User", "query User($id: ID!) {\n  user(id: $id) { name }\n}", '{"id":12345678901234567890}'],
  ]);
  const batch = '[{"query":"{ me { id } }"},{"query":"# adds\\nmutation Add { add }","variables":null}]';
  assert.deepEqual(shown(post(batch)), [
    ["query", "{ me { id } }", ""],
    ["mutation Add", "# adds\nmutation Add { add }", "null"],
  ]);
  assert.deepEqual(shown(get("/graphql?a=1&query=query+Me%7Bme%7D&variables=%7B%22x%22%3A1%7D")), [["query Me", "query Me{me}", '{"x":1}']]);
  // Two operations in one document: the one that is asked for.
  assert.equal(shown(post('{"operationName":"B","query":"query A { a }\\nmutation B { b }"}'))[0][0], "mutation B");
});

test("an operation is named by its own line, not by a field that is called query", () => {
  const body = { query: "mutation Pay($id: ID!) {\n  pay(id: $id) {\n    query {\n      me { id }\n    }\n  }\n}" };
  for (const operationName of [undefined, null, "Pay"]) {
    assert.equal(shown(post(JSON.stringify({ ...body, operationName })))[0][0], "mutation Pay");
  }
  assert.equal(shown(post(JSON.stringify({ query: "\n\n  query\n  Me { me }" })))[0][0], "query Me");
});

// It opens in Replay with the headers of the request that it was asked from.
test("the question for the schema goes where the request went", () => {
  for (const [path, expected] of [
    ["/graphql", "/graphql"],
    ["/v1/graphql?query=%7Bme%7D&variables=%7B%7D", "/v1/graphql"],
    ["/graphql?version=3&operationName=Me&to=a?b", "/graphql?version=3&to=a?b"],
  ]) {
    const asked = graphql.askForSchema(path);
    assert.deepEqual([asked.method, asked.path, asked.request.path], ["POST", expected, expected]);
    assert.deepEqual(shown(post(asked.request.body)).map(([title]) => title), ["query IntrospectionQuery"]);
    const { query } = JSON.parse(asked.request.body);
    assert.equal(query.split("{").length, query.split("}").length);
  }
});

// Each redraw of Replay asks for the name, also with the view closed.
test("a query with many blank lines is read in no time", () => {
  for (const blank of ["\n", "    \n", ",\n"]) {
    const body = JSON.stringify({ query: `query A { a }${blank.repeat(100000)}x` });
    const started = performance.now();
    assert.equal(shown(post(body))[0][0], "query A");
    const took = performance.now() - started;
    assert.ok(took < 1000, `${JSON.stringify(blank)}: ${Math.round(took)} ms`);
  }
});

test("a search that is called query, and anything else, is not GraphQL", () => {
  for (const request of [
    post('{"query":"shoes"}'), post('{"query":{"match_all":{}}}'), post('{"query":"{ a }"'), post("[]"), post("null"), post(""),
    post('[{"query":"{ a }"},{"id":1}]'), get("/search?query=shoes"), get("/graphql"), get("/x?query=%ZZ"), null,
    { ...post('{"query":"{ a }"}'), body_encoding: "base64" },
    post(`{"query":"${"#".repeat(50000)}x"}`),
  ]) assert.equal(graphql.operations(request), null, JSON.stringify(request)?.slice(0, 80));
  // Open, the view stays while the query is being written.
  assert.equal(graphql.operations(post('{"query":""}'), true).length, 1);
});

test("an edit changes its own value and nothing around it", () => {
  const body = '{ "id": 12345678901234567890,  "query": "{ a }", "variables": {"n": 1.0, "s": "}\\"{"}, "x": [1, {"query": "no"}] }';
  assert.equal(
    graphql.edited(post(body), 0, "query", '{\n  b(s: "é")\n}').body,
    body.replace('"{ a }"', '"{\\n  b(s: \\"é\\")\\n}"'),
  );
  assert.equal(
    graphql.edited(post(body), 0, "variables", '{\n  "n": 2.0,\n  "big": 98765432109876543210\n}').body,
    body.replace('{"n": 1.0, "s": "}\\"{"}', '{"n":2.0,"big":98765432109876543210}'),
  );
  const batch = '[{"query":"{ a }"},\n {"query":"{ b }"}]';
  assert.equal(graphql.edited(post(batch), 1, "query", "{ c }").body, '[{"query":"{ a }"},\n {"query":"{ c }"}]');
  // Variables that were not there come right after the query.
  assert.equal(graphql.edited(post(batch), 0, "variables", '{"a":1}').body, '[{"query":"{ a }","variables":{"a":1}},\n {"query":"{ b }"}]');
  // The last of two members with one name is the one a server reads.
  assert.equal(graphql.edited(post('{"query":"{ a }","query":"{ b }"}'), 0, "query", "{ c }").body, '{"query":"{ a }","query":"{ c }"}');
  assert.throws(() => graphql.edited(post(batch), 0, "variables", '{"a":'), /JSON/);
  assert.equal(
    graphql.edited(get("/graphql?a=%2f&query=%7Bme%7D&z#f"), 0, "query", "{ a(b: 1) & c }").path,
    "/graphql?a=%2f&query=%7B%20a(b%3A%201)%20%26%20c%20%7D&z#f",
  );
  assert.equal(graphql.edited(get("/graphql?query=%7Bme%7D"), 0, "variables", '{ "a": 1 }').path, "/graphql?query=%7Bme%7D&variables=%7B%22a%22%3A1%7D");
});

function replay(requestText, view = "raw") {
  const f = editorFixture();
  for (const name of ["decodedBase64Length", "buildEditableRawRequest", "normalizedHeaders", "mergeHeaders"]) {
    try { vm.runInContext(source(name), f.context); } catch (error) { if (!f.context[name]) throw error; }
  }
  const find = f.document.getElementById;
  f.document.getElementById = (id) => id === "proxySettingAutoContentLength" ? { checked: true } : find(id);
  f.a.requestText = requestText;
  f.render();
  if (view !== "raw") f.context.state.replayMessageViews.request = view;
  const element = (tag) => ({
    tag, children: [], style: {}, dataset: {}, attrs: {}, listeners: {}, hidden: false, textContent: "",
    classList: { add() {}, remove() {} },
    append(...nodes) { this.children.push(...nodes); }, replaceChildren(...nodes) { this.children = nodes; },
    setAttribute(name, value) { this.attrs[name] = value; }, addEventListener(name, listener) { this.listeners[name] = listener; },
    querySelectorAll: () => [],
  });
  const button = Object.assign(element("button"), { dataset: { fieldsTarget: "request" } });
  const card = element("section");
  button.closest = () => card;
  const query = f.document.querySelectorAll;
  f.document.querySelectorAll = (selector) => selector === ".replay-fields-tab" ? [button] : query(selector);
  f.document.createElement = element;
  for (const file of ["graphql-query.js", "protobuf-fields.js"]) {
    vm.runInContext(fs.readFileSync(path.join(__dirname, "../web", file), "utf8"), f.context);
  }
  const start = appSource.indexOf("globalThis.SniperProtobufFields?.init(() => {");
  vm.runInContext(appSource.slice(start, appSource.indexOf("\n  bindWsReplayEvents();", start)), f.context);
  const inputs = () => {
    const found = [];
    (function walk(node) { if (node.tag === "textarea") found.push(node); node.children.forEach(walk); })(card.children[0]);
    return found;
  };
  const type = (input, value) => { input.value = value; input.listeners.input(); };
  return { ...f, button, inputs, type, view: () => card.children[0] };
}

const REQUEST = 'POST /graphql HTTP/1.1\nHost: a.test\nContent-Type: application/json\nContent-Length: 17\n\n{"query":"{ a }"}';

test("Replay names the tab GraphQL, and an edit there is in the request that is sent", () => {
  const f = replay(REQUEST);
  assert.equal(f.button.hidden, false);
  assert.equal(f.button.textContent, "GraphQL");
  f.button.listeners.click();
  const [query, variables] = f.inputs();
  assert.equal(query.value, "{ a }");
  f.type(query, "{\n  b\n}");
  assert.match(f.a.requestText, /Content-Length: 21\n\n\{"query":"\{\\n  b\\n\}"\}$/);
  // The caret stays: the field that is typed in is not drawn again.
  assert.equal(f.inputs()[0], query);
  f.type(query, "");
  assert.match(f.a.requestText, /\{"query":""\}$/);
  assert.equal(f.inputs()[0], query);
  f.type(query, "{ b }");

  f.type(variables, '{"n":');
  assert.match(f.a.requestText, /\{"query":"\{ b \}"\}$/, "what is not JSON yet does not break the body");
  assert.equal(variables.attrs["aria-invalid"], "true");
  f.type(variables, '{"n": 1}');
  assert.match(f.a.requestText, /\{"query":"\{ b \}","variables":\{"n":1\}\}$/);
  assert.equal(variables.attrs["aria-invalid"], "false");
});

test("the query in a URL is edited in the request line, and the Pretty view does not spread the body", () => {
  const url = replay("GET /graphql?query=%7Bme%7D HTTP/1.1\nHost: a.test\n\n");
  url.button.listeners.click();
  url.type(url.inputs()[0], "{you}");
  assert.match(url.a.requestText, /^GET \/graphql\?query=%7Byou%7D HTTP\/1\.1\nHost: a\.test\n/);

  const pretty = replay(REQUEST, "pretty");
  pretty.button.listeners.click();
  pretty.type(pretty.inputs()[0], "{ bc }");
  assert.match(pretty.a.requestText, /Content-Length: 18\n\n\{"query":"\{ bc \}"\}$/);
});

test("the query of a request line that ends the text is edited too", () => {
  const f = replay("GET /graphql?query=%7Bme%7D HTTP/1.1");
  f.button.listeners.click();
  f.type(f.inputs()[0], "{you}");
  assert.match(f.a.requestText, /^GET \/graphql\?query=%7Byou%7D HTTP\/1\.1\s*$/);
});

test("the query is edited in a draft that begins with an empty line too", () => {
  for (const end of ["\n", "\r\n"]) {
    const f = replay(`${end}GET /graphql?query=%7Bme%7D HTTP/1.1${end}Host: a.test${end}${end}`);
    f.button.listeners.click();
    f.type(f.inputs()[0], "{you}");
    assert.match(f.a.requestText, /^\r?\nGET \/graphql\?query=%7Byou%7D HTTP\/1\.1\r?\nHost: a\.test/);
  }
});

test("the view can be written in as soon as the request can", () => {
  const f = replay(REQUEST, "pretty");
  const show = (view) => {
    f.context.state.replayMessageViews.request = view;
    f.context.SniperProtobufFields.sync();
    return f.inputs()[0].readOnly;
  };
  f.button.listeners.click();
  assert.equal(show("pretty"), false);
  assert.equal(show("hex"), true, "an edit here would be lost");
  assert.equal(show("pretty"), false);
});

test("the Hex view is read only, and a request that is no GraphQL keeps its Fields", () => {
  const hex = replay(REQUEST, "hex");
  hex.button.listeners.click();
  assert.equal(hex.inputs()[0].readOnly, true);
  const other = replay(REQUEST.replace("{ a }", "shoes"));
  assert.equal(other.button.hidden, true);
  assert.equal(other.button.textContent, "Fields");
});

test("the module is loaded before the view that uses it", () => {
  const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");
  assert.ok(html.indexOf('src="/graphql-query.js"') > 0);
  assert.ok(html.indexOf('src="/graphql-query.js"') < html.indexOf('src="/protobuf-fields.js"'));
});
