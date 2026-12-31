// The Inspector lists the values of the query, a form and the cookies, and says
// below one that is Base64 what it has in it. Only what surely is Base64: a
// text below a value that is none would say what nobody sent.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const b64 = (text) => Buffer.from(text).toString("base64");
const b64url = (text) => Buffer.from(text).toString("base64url");
const globals = { atob, btoa, TextDecoder, Uint8Array };
const { readableBase64 } = loadFunctions(["readableBase64"], globals);

test("a value that is Base64 of JSON or of plain text says what it has", () => {
  const user = '{"user":"alice","role":"staff"}';
  for (const [value, said] of [
    [b64(user), user],
    [b64url(user), user],
    [b64("[1,2]"), "[1,2]"],
    ["\u{20}" + b64(user) + " ", user],
    // With a + and a /, which Base64url writes in another way.
    [b64('{"a":"주문~~>>>"}'), '{"a":"주문~~>>>"}'],
    [b64("/orders/7?view=full"), "/orders/7?view=full"],
    [b64("alice:s3cret-word"), "alice:s3cret-word"],
    [b64("주문 메모 24"), "주문 메모 24"],
    [b64("<?xml version='1.0'?>\n<Response/>"), "<?xml version='1.0'?>\n<Response/>"],
    // What an app signs: a JWT, and a session of Flask.
    [`${b64url('{"alg":"HS256"}')}.${b64url(user)}.${"c2ln".repeat(8)}`, `{"alg":"HS256"}\n${user}`],
    [`${b64url(user)}.aGVsbA.mK3n-Zp0`, user],
  ]) assert.equal(readableBase64(value), said, value);
});

test("a value that is something else, or can be, says nothing", () => {
  for (const value of [
    "", "7", "1042", "true", "password", "username", "authorization", "SearchResultPage", "de106a1c-cc42-429a-9547-d9e7e910aea6",
    "encyclopedia", "Circumstantially", "RENOUNCEMENT", "anthemPilot", "anthem/Pilot",
    "5d2e8f0a1b3c4d6e7f8091a2b3c4d5e6", "2026-12-31", "alice@example.com", "/orders/7", "a.b.c", "1.12.4", "text/html", "gzip, deflate, br",
    // Too short to be sure of, and an empty object.
    b64("alice"), b64("1234567"), b64("{}"), "e30.e30.x",
    // Bytes, and bits left over that no encoder writes.
    Buffer.from([0, 1, 2, 3, 4, 5, 6, 7, 8, 9]).toString("base64"), b64("plain\u0000text here"), `${b64("plain text").slice(0, -3)}Z==`,
    "A".repeat(70000), `${"a".repeat(60000)}A`,
  ]) assert.equal(readableBase64(value), null, value.slice(0, 60));
});

test("words and random tokens are not taken for Base64", () => {
  const parts = ["search", "result", "admin", "filter", "order", "status", "customer", "account", "number", "product", "category", "language", "description", "configuration", "international", "responsibility"];
  const joined = parts.flatMap((a) => parts.flatMap((b) => [a + b, `${a}-${b}`, `${a}_${b}`, a + b[0].toUpperCase() + b.slice(1), (a + b).toUpperCase()]));
  assert.deepEqual(joined.filter((word) => readableBase64(word)), []);
  // A session ID of 128 bits in each of the usual forms.
  let state = 7;
  const byte = () => ((state = (state * 1103515245 + 12345) % 2147483648) >>> 16) & 255;
  const ids = Array.from({ length: 20000 }, () => Buffer.from(Array.from({ length: 16 }, byte)));
  assert.deepEqual(ids.flatMap((id) => [id.toString("hex"), id.toString("base64"), id.toString("base64url")]).filter((id) => readableBase64(id)), []);
});

const names = ["renderInspectorValues", "renderHeaderList", "headerSaid", "nameValuePairs", "readableBase64", "normalizedHeaders", "escapeHtml", "startOfValue", "formatSize"];

function values({ path, ...request }) {
  const section = () => ({ hidden: null, count: {}, body: {}, classList: { toggle(name, on) { assert.equal(name, "hidden"); this.on = on; } },
    querySelector(what) { return what === ".section-count" ? this.count : this.body; } });
  const els = { querySection: section(), formSection: section(), cookiesSection: section() };
  const c = loadFunctions(names, { ...globals, els });
  c.renderInspectorValues({ path, request }, (element, markup) => { element.innerHTML = markup; });
  return Object.values(els).map((it) => (it.classList.on ? null : [it.count.textContent, it.body.innerHTML.replace(/\s*\n\s*/g, "")]));
}

test("the query, a form and the cookies are listed, each only where there is one", () => {
  const next = '{"to":"<b>/home</b>"}';
  const [query, form, cookies] = values({
    path: `/login?next=${encodeURIComponent(b64(next))}&q=a+b%20%EC%A3%BC&bad=%zz&flag`,
    headers: [
      { name: "Content-Type", value: "application/x-www-form-urlencoded; charset=utf-8" },
      { name: "Cookie", value: `sid=alice; prefs=${b64('{"dark":true}')}` },
    ],
    body_preview: "user=alice&state=", body_encoding: "utf8",
  });
  assert.equal(query[0], "4");
  assert.match(query[1], new RegExp(`<span>next</span><strong>${b64(next).replace(/[+=]/g, "\\$&")}</strong><p class="header-said">`));
  assert.match(query[1], /\{&quot;to&quot;:&quot;&lt;b&gt;\/home&lt;\/b&gt;&quot;\}<\/p>/, "it never becomes markup");
  assert.match(query[1], /<span>q<\/span><strong>a b 주<\/strong><\/div>/);
  assert.match(query[1], /<span>bad<\/span><strong>%zz<\/strong>/);
  assert.match(query[1], /<span>flag<\/span><strong><\/strong>/);
  assert.equal(form[0], "2");
  assert.match(form[1], /<span>user<\/span><strong>alice<\/strong>.*<span>state<\/span><strong><\/strong>/);
  assert.equal(cookies[0], "2");
  assert.match(cookies[1], /<span>sid<\/span><strong>alice<\/strong><\/div>.*<span>prefs<\/span><strong>[\w=]+<\/strong><p class="header-said">.*dark/);
  assert.deepEqual(values({ path: "/orders/7", headers: [], body_preview: "a=b" }), [null, null, null]);
  assert.deepEqual(values({ path: "/a?", headers: [{ name: "content-type", value: "application/json" }], body_preview: "{}" }), [null, null, null]);
});

test("a header says it too: after the scheme, and in a cookie that the server sets", () => {
  const list = (name, value) => loadFunctions(names, globals).renderHeaderList([{ name, value }]).replace(/\s*\n\s*/g, "");
  assert.match(list("Authorization", `Basic ${b64("alice:pass-1234")}`), /<p class="header-said">.*alice:pass-1234<\/p>/);
  const jwt = `${b64url('{"alg":"HS256"}')}.${b64url('{"sub":"alice"}')}.c2ln`;
  assert.match(list("Authorization", `Bearer ${jwt}`), /header-said.*alg.*sub/s);
  assert.match(list("X-User", b64('{"id":7}')), /header-said/);
  assert.match(list("Set-Cookie", `prefs=${b64('{"dark":true}')}; Path=/; HttpOnly`), /header-said.*dark/);
  for (const [name, value] of [["Authorization", "Bearer 5d2e8f0a1b3c4d6e7f8091a2b3c4d5e6"], ["User-Agent", "curl/8.7.1"], ["Set-Cookie", "sid=alice; Path=/"], ["Accept", "*/*"], ["ETag", '"abc"']]) {
    assert.doesNotMatch(list(name, value), /header-said/, name);
  }
});

// WebKit takes 12 seconds to lay out 400 KB without a space, and the window
// was gone at each start while the row was the newest.
test("a long value shows its start and its size, and a long list its first rows", () => {
  const form = (body_preview) => values({ path: "/upload", headers: [{ name: "content-type", value: "application/x-www-form-urlencoded" }], body_preview, body_encoding: "utf8" })[1];
  const photo = "iVBORw0KGgo".repeat(40000);
  const [count, shown] = form(`photo=${photo}&name=alice`);
  assert.equal(count, "2");
  assert.ok(shown.length < 20000, `${shown.length}`);
  assert.match(shown, /<span>photo<\/span><strong>iVBORw0KGgo\w{8000,}<span>… \[first 8\.0 KB of 430 KB shown\]<\/span><\/strong><\/div>.*<strong>alice<\/strong>/);
  // A header as long as servers take it is there in full.
  const token = "t".repeat(8000), list = (value) => loadFunctions(names, globals).renderHeaderList([{ name: "Authorization", value }]);
  assert.match(list(`Bearer ${token}`), new RegExp(`<strong>Bearer ${token}</strong>`));
  // What a value says can be long too.
  const said = list(b64(JSON.stringify({ photo: photo.slice(0, 40000) })));
  assert.ok(said.length < 40000 && /header-said.*photo.*of 39 KB shown/s.test(said), `${said.length}`);
  const [many, rows] = form("a=1&".repeat(5000));
  assert.equal(many, "5000");
  assert.equal(rows.match(/header-row/g).length, 1000);
  assert.match(rows, /<p class="empty-copy">First 1,000 of 5,000 shown<\/p>$/);
});
