const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
require("../web/at-once.js");
const { finding, fits, open, wayLine } = require("../web/around.js");

const read = (name) => fs.readFileSync(path.join(__dirname, name), "utf8");
const settle = () => new Promise((resolve) => setTimeout(resolve, 5));
const formatSize = (bytes) => `${bytes} B`;

const plan = { number: 7, method: "GET", host: "http://shop.example.com", path: "/admin/users?all=1", status: 403, ways: 24, planned: 50 };
const found = {
  ...plan, says: "2 of 24 ways got through. 1 answers so for any path. 1 unclear.",
  answers: [
    { way: "//admin/users", came: "same_as", same_as: 3, status: 200, response_bytes: 51, request: "r9", number: 9 },
    { way: "X-Rewrite-URL: /admin/users", came: "got_through", status: 200, response_bytes: 51, request: "r12", number: 12 },
    { way: "/ADMIN/USERS", came: "any_path", status: 200, response_bytes: 9, request: "r14", number: 14 },
    { way: "/admin/users;", came: "unclear", why: "It answers 500", status: 500, response_bytes: 9, request: "r16", number: 16 },
  ],
};

test("it is offered for a GET or HEAD that was refused", () => {
  for (const [row, is] of [
    [{ method: "GET", status: 403 }, true], [{ method: "HEAD", status: 401 }, true], [{ method: "POST", status: 403 }, false],
    [{ method: "GET", status: 404 }, false], [{ method: "GET" }, false], [null, false],
  ]) assert.equal(fits(row), is, JSON.stringify(row));
});

test("a way says what it got, and a finding lists the ways", () => {
  assert.equal(wayLine(found.answers[0], formatSize), "//admin/users · 200 · 51 B · Same as #3");
  assert.equal(wayLine(found.answers[1], formatSize), "X-Rewrite-URL: /admin/users · 200 · 51 B");
  assert.deepEqual(finding(found, formatSize), {
    title: "GET http://shop.example.com/admin/users answers past its 403",
    severity: "high",
    note: "#7 is refused with 403. The same account gets an answer by:\n"
      + "//admin/users · 200 · 51 B · Same as #3 (#9)\nX-Rewrite-URL: /admin/users · 200 · 51 B (#12)",
  });
});

// As much of a page as the dialog asks for.
class Node {
  constructor(tag) { Object.assign(this, { tag, children: [], listeners: {}, classes: new Set(), textContent: "" }); }
  get classList() { return { toggle: (name, on) => this.classes[on ? "add" : "delete"](name) }; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute() {}
  addEventListener(kind, run) { this.listeners[kind] = run; }
  focus() { Node.focused = this; }
  all(tag) { return this.children.flatMap((child) => [...(child.tag === tag ? [child] : []), ...child.all(tag)]); }
}

async function dialog(answer, preview = () => plan) {
  const it = { asked: [], opened: [], found: [], closes: 0 };
  open({
    document: { createElement: (tag) => new Node(tag) }, formatSize,
    sessionId: () => "s1",
    request: async (to, { body, signal }) => {
      const asked = JSON.parse(body);
      it.asked.push([to, asked]);
      it.signal = signal;
      const given = await (asked.preview ? preview : answer)(asked, signal);
      return given.ok === undefined ? { ok: true, json: async () => given } : given;
    },
    openDialog: (backdrop, onClose) => {
      it.page = backdrop;
      return () => { it.closes += 1; onClose(); };
    },
    openRow: (id) => it.opened.push(id),
    askForFinding: (...what) => it.found.push(what),
  }, "r7");
  await settle();
  it.buttons = () => it.page.all("button").map((button) => button.textContent);
  it.button = (label) => it.page.all("button").find((button) => button.textContent === label);
  it.lines = () => it.page.all("p").map((line) => line.textContent);
  it.submit = async () => { it.page.all("form")[0].listeners.submit({ preventDefault() {} }); await settle(); };
  return it;
}

test("it counts first, sends once, and lists only what got through", async () => {
  const it = await dialog(() => found);
  assert.deepEqual(it.lines(), ["GET /admin/users?all=1 answers 403.", "At most 50 requests, one after the other."]);
  assert.deepEqual(it.asked, [["/api/access/around", { session_id: "s1", request: "r7", preview: true }]]);
  assert.equal(Node.focused, it.button("Try"));
  await it.submit();
  assert.deepEqual(it.asked[1], ["/api/access/around", { session_id: "s1", request: "r7", preview: false }]);
  assert.equal(it.lines()[1], found.says);
  const ways = ["//admin/users · 200 · 51 B · Same as #3", "X-Rewrite-URL: /admin/users · 200 · 51 B"];
  assert.deepEqual(it.buttons(), [...ways, "Close", "Add finding…"]);
  it.button(ways[1]).listeners.click();
  assert.deepEqual([it.opened, it.closes], [["r12"], 1]);
  it.button("Add finding…").listeners.click();
  assert.deepEqual(it.found, [["r9", finding(found, formatSize)]]);
  await it.submit();
  assert.equal(it.asked.length, 2);
});

test("nothing is offered where nothing got through, and an error is said", async () => {
  const none = await dialog(() => ({ ...plan, says: "24 ways, all refused.", answers: [] }));
  await none.submit();
  assert.deepEqual([none.lines()[1], none.buttons()], ["24 ways, all refused.", ["Close"]]);

  const refused = await dialog(() => found, () => ({ ok: false, text: async () => "shop.example.com is outside Scope." }));
  assert.equal(refused.lines()[1], "shop.example.com is outside Scope.");
  assert.equal(refused.button("Try").disabled, true);
  await refused.submit();
  assert.equal(refused.asked.length, 1);

  const it = await dialog((_asked, signal) => new Promise((_, failed) => {
    signal.addEventListener("abort", () => failed(new Error("aborted")));
  }));
  await it.submit();
  assert.equal(it.lines()[1], "Sending…");
  it.button("Cancel").listeners.click();
  await settle();
  assert.equal(it.signal.aborted, true);
  assert.equal(it.lines()[1], "Sending…");
});

test("the menu has it for the row it is opened on", () => {
  const hidden = [];
  const rows = { r1: { method: "GET", status: 403 }, r2: { method: "GET", status: 200 } };
  const { openContextMenu } = loadFunctions(["openContextMenu"], {
    SniperAround: { fits }, SniperInputs: { guesses: () => false }, getHistoryItem: (id) => rows[id] || null, currentSessionId: () => "s1",
    createTransactionRecordMenuTarget() {}, renderContextMenuNotes() {}, loadUserNote() {}, positionContextMenu() {},
    contextMenuTargetId: null, contextMenuSessionId: null, contextMenuRecordTarget: null, contextMenuAnchor: null,
    els: {
      contextMenu: { classList: { remove() {} }, querySelectorAll: () => [] },
      tryAroundButton: { classList: { toggle: (_name, on) => hidden.push(on) } },
    },
  });
  openContextMenu(0, 0, "r1");
  openContextMenu(0, 0, "r2");
  // One of Check access that HTTP has not read.
  openContextMenu(0, 0, "r3");
  openContextMenu(0, 0, "r3", { method: "GET", status: 401 });
  assert.deepEqual(hidden, [false, true, true, false]);
});

test("the page loads the script before the app, and nothing captured becomes markup", () => {
  const html = read("../web/index.html");
  const at = (name) => html.indexOf(`src="/${name}"`);
  assert.ok(at("around.js") > at("at-once.js") && at("around.js") < at("app.js"));
  assert.doesNotMatch(read("../web/around.js"), /innerHTML|insertAdjacentHTML/);
  assert.match(read("../src/api.rs"), /\.route\("\/around\.js", script!\("around\.js"\)\)/);
});
