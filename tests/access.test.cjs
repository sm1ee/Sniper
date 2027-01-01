const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
const { cellOf, columnOf, countsLine, createController, leftOutLine, nothingLine, sortRows } = require("../web/access.js");

const read = (name) => fs.readFileSync(path.join(__dirname, name), "utf8");
const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

// As much of a page as the module asks for: a tag, one class or one data
// attribute to find by, and events that go up.
class Node {
  constructor(tag = "div") {
    Object.assign(this, { tag, children: [], own: "", parent: null, hidden: false, dataset: {}, attributes: {}, listeners: {}, classes: new Set() });
    this.classList = {
      add: (...names) => names.forEach((name) => this.classes.add(name)),
      remove: (...names) => names.forEach((name) => this.classes.delete(name)),
      contains: (name) => this.classes.has(name),
      toggle: (name, on = !this.classes.has(name)) => { this.classes[on ? "add" : "delete"](name); },
    };
  }
  set className(names) { this.classes = new Set(names.split(" ").filter(Boolean)); }
  set textContent(text) { this.children = []; this.own = text; }
  get textContent() { return this.own + this.children.map((child) => child.textContent).join(""); }
  get firstChild() { return this.children[0]; }
  take(nodes) { for (const node of nodes) node.parent = this; return nodes; }
  append(...nodes) { this.children.push(...this.take(nodes)); }
  prepend(...nodes) { this.children.unshift(...this.take(nodes)); }
  replaceChildren(...nodes) { this.own = ""; this.children = this.take(nodes); }
  setAttribute(name, value) { this.attributes[name] = value; }
  is(selector) {
    if (selector.startsWith(".")) return this.classes.has(selector.slice(1));
    if (!selector.startsWith("[data-")) return this.tag === selector;
    return selector.slice(6, -1).replace(/-(.)/g, (_, letter) => letter.toUpperCase()) in this.dataset;
  }
  querySelectorAll(selector) {
    return this.children.flatMap((child) => [...(child.is(selector) ? [child] : []), ...child.querySelectorAll(selector)]);
  }
  querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
  closest(selector) { return this.is(selector) ? this : this.parent?.closest(selector) || null; }
  addEventListener(kind, run) { (this.listeners[kind] ||= []).push(run); }
  send(kind, more = {}) {
    const event = { target: this, preventDefault() { event.prevented = true; }, ...more };
    for (let node = this; node; node = node.parent) for (const run of node.listeners[kind] || []) run(event);
    return event;
  }
  focus() { Node.focused = this; }
  scrollIntoView() { Node.inView = this; }
  get parentElement() { return this.parent; }
  get style() { return { setProperty: (name, value) => { this.attributes[name] = value; } }; }
}

const answer = (verdict, number, status = 200) => ({ verdict, status, response_bytes: 10, request: `r${number}`, number });
const row = (number, path, more = {}) => ({
  method: "GET", host: "https://shop.example.com", path, request: `q${number}`, number, stands_out: false, owner: "ada",
  owner_answer: answer(undefined, number + 100), accounts: {}, ...more,
});
const summary = (more = {}) => ({
  id: "c1", started_at: "2026-01-01T10:00:00Z", running: false, stopped: false, accounts: ["bob"], signed_out: true, chosen: 5,
  left_out: { duplicate: 2, signs_out: 1 }, endpoints: 2, planned: 8, sent: 8, stand_out: 1, ended: [], ...more,
});
const ROWS = [
  row(7, "/invoices/7", { stands_out: true, accounts: { bob: answer("same", 201) }, signed_out: answer("refused", 202, 401) }),
  row(3, "/me", { accounts: { bob: answer("different", 203) }, signed_out: answer("refused", 204, 401) }),
];

// One that is on screen looks for new checks all the time.
const controllers = [];
test.afterEach(() => controllers.splice(0).forEach((controller) => controller.setVisible(false)));

// The keys as the app reads them.
class HTMLElement {}
const { tableArrowStep } = loadFunctions(["tableArrowStep", "isEditableTarget"], { HTMLElement, getActiveModalAction: () => null });

function fixture({ checks = [], preview = {}, shown = ["q1", "q2"] } = {}) {
  const nodes = new Map(), sent = [], drawn = [], menus = [], jumps = [], painted = [], toasts = [];
  const get = (id) => nodes.get(id) || nodes.set(id, Object.assign(new Node(), { id })).get(id);
  const document = Object.assign(new Node("document"), { getElementById: get, createElement: (tag) => new Node(tag) });
  Object.defineProperty(document, "activeElement", { get: () => Node.focused });
  for (const view of ["standing", "all"]) {
    const tab = new Node("button");
    tab.dataset.accessView = view;
    get("accessViews").append(tab);
  }
  const cancel = new Node("button"), close = new Node("button");
  cancel.dataset.close = close.dataset.detailClose = "";
  get("accessForm").append(cancel);
  get("accessModal").append(get("accessForm"));
  get("accessModal").classList.add("hidden");
  get("accessTable").append(get("accessHead"));
  get("accessDetail").append(close);
  const app = {
    document, session: "s1",
    sessionId: () => app.session,
    arrowStep: tableArrowStep,
    formatTime: (time) => time,
    countLabel: ({ real }) => `${real} changes`,
    async request(url, options) {
      const body = options && JSON.parse(options.body);
      if (body) sent.push(body);
      let said;
      if (body?.preview) said = { chosen: body.requests.length, endpoints: 1, planned: 4, left_out: { duplicate: 1 }, hosts: [], accounts: ["bob"], ...preview };
      else if (body) said = checks[checks.push({ ...summary({ id: "c9", running: false }), rows: [] }) - 1];
      else if (/checks\?/.test(url)) said = { checks: checks.map(({ rows, ...rest }) => rest).reverse() };
      else said = checks.find((check) => url.includes(check.id));
      return { ok: true, json: async () => said };
    },
    async shownRequests() { return { ids: shown, more: false }; },
    showScreen: () => { app.screens = (app.screens || 0) + 1; controller.setVisible(true); },
    menu: (event, ...asked) => menus.push(asked),
    jump: (id) => jumps.push(id),
    row: (id) => (id === "q2" ? { method: "GET", path: "/orders/2?page=1" } : null),
    restoreFocus: () => {},
    toast: (...said) => toasts.push(said),
    record: async (id) => ({ id, status: 200, response: {} }),
    compare: async (before, after) => ({ real: 1, noise: 0, changes: [], of: [before.id, after.id] }),
    drawResponse: (side, id) => drawn.push([side, id]),
    paint: (changes) => painted.push(changes.of),
  };
  const controller = createController(app);
  controllers.push(controller);
  const table = () => get("accessRows").children.map((line) => line.children.map((cell) => cell.textContent));
  return { app, controller, document, drawn, get, jumps, menus, painted, sent, table, toasts };
}

test("the lines say how many requests there are and why the rest is left out", () => {
  assert.equal(countsLine({ chosen: 143, endpoints: 61 }, 1), "61 of 143 requests: GET, HEAD and GraphQL queries, no duplicates.");
  assert.equal(countsLine({ chosen: 1, endpoints: 1 }, 1), "3 requests.");
  assert.equal(countsLine({ chosen: 1, endpoints: 0, left_out: { method: 1 } }), "1 request, none to check: not GET or HEAD.");
  assert.equal(countsLine({ chosen: 52, endpoints: 0, left_out: { method: 2, static_file: 50 } }), "52 requests, none to check: 50 static files, 2 not GET or HEAD.");
  assert.equal(leftOutLine({ static_file: 12, duplicate: 40, out_of_scope: 1 }), "40 duplicates, 12 static files, 1 outside Scope");
  assert.equal(leftOutLine({ static_file: 1 }), "1 static file");
  // The same words as the server's.
  const plan = read("../src/access/plan.rs");
  const snake = (name) => name.replace(/(?!^)([A-Z])/g, "_$1").toLowerCase();
  const words = [...plan.matchAll(/Self::(\w+) => "([^"]+)"/g)];
  assert.equal(words.length, 13);
  for (const [, name, text] of words) assert.equal(leftOutLine({ [snake(name)]: 2 }), `2 ${text}`);
});

test("the lines say how many requests a cache takes, and what they leave there", () => {
  const leaves = "A hit leaves a copy of your page in the cache under a random name. Use a test account.";
  assert.equal(countsLine({ chosen: 1, endpoints: 1 }, 2, 17), `At most 21 requests. ${leaves}`);
  assert.equal(
    countsLine({ chosen: 143, endpoints: 61 }, 1, 1037),
    `61 of 143 requests: GET, HEAD and GraphQL queries, no duplicates. At most 1,037 more through a cache. ${leaves}`,
  );
});

test("a cell says the verdict, and why nothing is said", () => {
  const [invoice] = ROWS;
  assert.equal(cellOf(invoice, "owner").text, "ada · 200");
  assert.deepEqual(cellOf(invoice, "as:bob"), { text: "Same", verdict: "same", title: "Answered 200" });
  assert.equal(cellOf(invoice, "as:ada").text, "Owner");
  assert.equal(cellOf(invoice, "as:eve").text, "—");
  const unread = row(1, "/slow", { not_judged: "No answer", owner: null, owner_answer: { response_bytes: 0 } });
  assert.equal(cellOf(unread, "owner").text, "No answer");
  // Said once: the status is why it was not judged.
  const failed = row(9, "/broken", { not_judged: "The owner gets 500", owner_answer: { request: "a9", status: 500 } });
  assert.equal(cellOf(failed, "owner").text, "ada · 500");
  assert.equal(columnOf(invoice, ["owner", "as:bob", "signed_out"]), "as:bob");
  assert.equal(columnOf(ROWS[1], ["owner", "as:bob", "signed_out"]), "as:bob");
  assert.equal(columnOf(unread, ["owner", "as:bob", "signed_out"]), "owner");
});

test("a check at work says what it sent, and what failed apart from it", async () => {
  const line = async (more) => {
    const f = fixture({ checks: [{ ...summary({ running: true, sent: 1, ...more }), rows: [] }] });
    f.app.showScreen();
    await settle();
    return f.get("accessMeta").textContent;
  };
  assert.equal(await line({ failed: 2 }), "0 of 2 endpoints, 1 request sent, 2 failed");
  assert.equal(await line({ failed: 0 }), "0 of 2 endpoints, 1 request sent");
  // One of an older Sniper.
  assert.equal(await line({}), "0 of 2 endpoints, 1 request sent");
});

test("the rows keep the server's order until a head is pressed", () => {
  const paths = (sort) => sortRows(ROWS, sort).map((it) => it.path);
  assert.deepEqual(paths({ key: "" }), ["/invoices/7", "/me"]);
  assert.deepEqual(paths({ key: "as:bob", direction: "asc" }), ["/me", "/invoices/7"]);
  assert.deepEqual(paths({ key: "path", direction: "desc" }), ["/me", "/invoices/7"]);
});

test("the dialog counts, and sends nothing before Check is pressed", async () => {
  const f = fixture();
  f.app.showScreen();
  await settle();
  await f.controller.ask("q2");
  const labels = (id) => f.get(id).querySelectorAll("input").map((box) => [box.value, box.checked]);
  assert.equal(f.get("accessModal").classList.contains("hidden"), false);
  assert.deepEqual(labels("accessWhich"), [["one", true], ["all", false]]);
  // It names the request, as the windows beside it do, and says what the boxes are.
  assert.deepEqual(f.get("accessWhich").children.map((line) => line.textContent), ["GET /orders/2", "All 2 shown in HTTP"]);
  assert.equal(f.get("accessWhom").children[0].textContent, "Send as");
  assert.equal(Node.focused, f.get("accessStart"));
  assert.deepEqual(labels("accessWhom"), [["as:bob", true], ["signed_out", true]]);
  // Twice as it was captured, and once for each that is ticked.
  assert.equal(f.get("accessCounts").textContent, "4 requests.");
  assert.deepEqual(f.sent, [{ session_id: "s1", requests: ["q2"], preview: true }]);

  const [bob, nobody] = f.get("accessWhom").querySelectorAll("input");
  bob.checked = nobody.checked = false;
  nobody.send("change");
  assert.equal(f.get("accessStart").disabled, true);
  assert.equal(f.get("accessCounts").textContent, "Choose one above.");
  bob.checked = true;
  bob.send("change");
  const [one, all] = f.get("accessWhich").querySelectorAll("input");
  all.send("change");
  await settle();
  assert.equal(f.get("accessCounts").textContent, "1 of 2 requests: GET, HEAD and GraphQL queries, no duplicates.");
  one.send("change");
  await settle();
  assert.deepEqual(f.sent.at(-1).requests, ["q2"]);
  // What was chosen stays chosen.
  assert.deepEqual(labels("accessWhom"), [["as:bob", true], ["signed_out", false]]);
  assert.equal(f.get("accessForm").send("submit").prevented, true);
  await settle();
  assert.deepEqual(f.sent.at(-1), { session_id: "s1", requests: ["q2"], signed_out: false, as: ["bob"] });
  assert.equal(f.get("accessModal").classList.contains("hidden"), true);
  assert.equal(f.app.screens, 2);
});

test("the dialog opens with who was asked last in this session", async () => {
  const f = fixture({ preview: { accounts: ["bob", "cy"] } });
  const ticks = () => f.get("accessWhom").querySelectorAll("input").map((box) => [box.value, box.checked]);
  const ask = async () => { await f.controller.ask("q2"); await settle(); };
  f.app.showScreen();
  await ask();
  const [, cy, nobody] = f.get("accessWhom").querySelectorAll("input");
  cy.checked = nobody.checked = false;
  cy.send("change");
  // A dialog that was closed asked nobody.
  f.controller.close();
  await ask();
  assert.deepEqual(ticks(), [["as:bob", true], ["as:cy", true], ["signed_out", true]]);
  const [, again, out] = f.get("accessWhom").querySelectorAll("input");
  again.checked = out.checked = false;
  again.send("change");
  f.get("accessForm").send("submit");
  await settle();
  await ask();
  assert.deepEqual(ticks(), [["as:bob", true], ["as:cy", false], ["signed_out", false]]);
  f.controller.close();
  // Other names stand for other people in another session.
  f.app.session = "s2";
  f.controller.syncSession();
  await ask();
  assert.deepEqual(ticks(), [["as:bob", true], ["as:cy", true], ["signed_out", true]]);
});

test("a cache is asked signed out, and only where the server saw one", async () => {
  const f = fixture({ preview: { cache_requests: 15 } });
  await f.controller.ask("q2");
  const boxes = f.get("accessWhom").querySelectorAll("input"), [bob, nobody, cache] = boxes;
  assert.deepEqual(boxes.map((box) => [box.value, box.checked]), [["as:bob", true], ["signed_out", true], ["cache", false]]);
  const press = (box, on) => {
    box.checked = on;
    f.get("accessWhom").send("change", { target: box });
  };
  press(bob, false);
  press(nobody, false);
  press(cache, true);
  assert.equal(nobody.checked, true);
  assert.match(f.get("accessCounts").textContent, /^At most 18 requests\. A hit leaves a copy /);
  press(nobody, false);
  assert.equal(cache.checked, false);
  assert.equal(f.get("accessStart").disabled, true);
  press(cache, true);
  f.get("accessForm").send("submit");
  await settle();
  const { signed_out, as, through_cache } = f.sent.at(-1);
  assert.deepEqual([signed_out, as, through_cache], [true, [], true]);
});

test("a check has a column for what a cache gives away", async () => {
  const given = row(4, "/me", {
    stands_out: true, signed_out: answer("refused", 300, 401), cache: { ...answer("same", 301), why: "Anybody can read it at /me;k3f9.css" },
  });
  const rows = [given, row(5, "/news", { signed_out: answer("same", 302) })];
  const f = fixture({ checks: [{ ...summary({ accounts: [], through_cache: true }), rows }] });
  f.app.showScreen();
  await settle();
  const heads = f.get("accessHead").querySelectorAll("th").map((head) => head.textContent.split(" ↕")[0].trim());
  assert.deepEqual(heads, ["Method", "Endpoint", "Owner", "Signed out", "Cache"]);
  assert.equal(columnOf(given, ["owner", "signed_out", "cache"]), "cache");
  assert.deepEqual(cellOf(given, "cache"), { text: "Same", verdict: "same", title: "Anybody can read it at /me;k3f9.css. Answered 200" });
  assert.equal(cellOf(rows[1], "cache").text, "—");
  // It opens with what stands out, though no account was asked.
  assert.equal(f.get("accessRows").querySelectorAll("tr").length, 1);
});

test("a request of a check has its name, also where HTTP does not show it", async () => {
  const f = fixture({ checks: [{ ...summary(), rows: ROWS }] });
  f.app.showScreen();
  await settle();
  await f.controller.ask("q7");
  assert.equal(f.get("accessWhich").children[0].textContent, "GET /invoices/7");
  await f.controller.ask("gone");
  assert.equal(f.get("accessWhich").children[0].textContent, "This request");
});

test("a request with nothing to check cannot be sent", async () => {
  const f = fixture({ preview: { endpoints: 0, accounts: [], left_out: { method: 1 } }, shown: ["q2"] });
  await f.controller.ask("q2");
  // The only one that is shown is no choice.
  assert.deepEqual(f.get("accessWhich").children.map((line) => [line.tag, line.textContent]), [["p", "GET /orders/2"]]);
  assert.equal(f.get("accessCounts").textContent, "1 request, none to check: not GET or HEAD.");
  assert.equal(Node.focused, f.get("accessForm").children[0]);
  assert.equal(f.get("accessStart").disabled, true);
  f.get("accessForm").children[0].send("click");
  assert.equal(f.get("accessModal").classList.contains("hidden"), true);
});

test("what stands out is alone until All is chosen, and a cell opens both answers", async () => {
  const f = fixture({ checks: [{ ...summary(), rows: ROWS }] });
  f.controller.setVisible(true);
  await settle();
  const heads = () => f.get("accessHead").children[0].children.map((head) => head.textContent.replace(/ .$/u, ""));
  assert.deepEqual(heads(), ["Method", "Endpoint", "Owner", "bob", "Signed out"]);
  assert.deepEqual(f.table(), [["GET", "/invoices/7", "ada · 200", "Same", "Refused"]]);
  // The table is as wide as its columns need, and Endpoint is never squeezed out.
  assert.equal(f.get("accessTable").attributes["--columns"], 3);
  assert.equal(f.get("accessLeftOut").textContent, "Left out: 2 duplicates, 1 signing out");
  assert.equal(f.get("accessViews").textContent, "Stands out 1All 2");
  assert.ok(f.get("accessRows").querySelector(".warn"));
  f.get("accessViews").children[1].send("click");
  assert.equal(f.table().length, 2);

  const [first, second] = f.get("accessRows").children;
  first.children[4].send("click");
  await settle();
  assert.deepEqual(f.drawn, [["owner", "r107"], ["other", "r202"]]);
  assert.deepEqual(f.painted, [["r107", "r202"]]);
  assert.equal(f.get("accessOtherTitle").textContent, "Signed out · #202 · 401");
  assert.equal(f.get("accessDetailCount").textContent, "1 changes");
  // The arrow keys go on in the same column.
  f.document.send("keydown", { key: "ArrowDown" });
  await settle();
  assert.deepEqual(f.painted.at(-1), ["r103", "r204"]);
  // The menu is that of the answer under the pointer, which HTTP may not list.
  second.children[3].send("contextmenu");
  second.children[1].send("contextmenu");
  assert.deepEqual(f.menus, [["r203", { method: "GET", status: 200 }, "https://shop.example.com"], ["q3", undefined, "https://shop.example.com"]]);
  // A double click goes to that same request, and the keys of the menu are for
  // the answer that is marked.
  assert.equal(f.controller.marked(), "r203");
  f.get("accessRows").children[1].children[4].send("click", { detail: 1 });
  assert.deepEqual(f.jumps, []);
  f.get("accessRows").children[1].children[4].send("click", { detail: 2 });
  f.get("accessRows").children[1].children[1].send("click", { detail: 2 });
  assert.deepEqual(f.jumps, ["r204", "q3"]);

  f.app.session = "s2";
  f.controller.syncSession();
  assert.equal(f.get("accessDetail").hidden, true);
});

test("Left and Right go to the answers of the marked row, with the marked cell in view", async () => {
  const rows = [
    row(1, "/a", { accounts: { bob: answer("same", 11), dan: answer("different", 13) }, signed_out: answer("refused", 14, 401) }),
    row(2, "/b", { accounts: { bob: answer("same", 21), eve: answer("same", 22), dan: answer("same", 23) }, signed_out: answer("refused", 24, 401) }),
  ];
  const f = fixture({ checks: [{ ...summary({ accounts: ["bob", "eve", "dan"], stand_out: 0 }), rows }] });
  f.controller.setVisible(true);
  await settle();
  f.get("accessViews").children[1].send("click");
  const press = async (key, more) => {
    const event = f.document.send("keydown", { key, ...more });
    await settle();
    return [f.drawn.at(-1)?.[1], event.prevented === true];
  };
  assert.deepEqual(await press("ArrowRight"), [undefined, false], "no row is marked, so the list scrolls");
  assert.deepEqual(await press("ArrowDown"), ["r11", true]);
  // Eve was not asked for this one.
  assert.deepEqual(await press("ArrowRight"), ["r13", true]);
  assert.equal(f.get("accessOtherTitle").textContent, "dan · #13 · 200");
  assert.deepEqual([Node.inView.dataset.column, Node.inView.classes.has("access-open")], ["as:dan", true]);
  assert.deepEqual(await press("ArrowDown"), ["r23", true]);
  assert.equal(Node.inView.dataset.column, "as:dan");
  assert.deepEqual(await press("ArrowLeft"), ["r22", true]);
  assert.deepEqual(await press("ArrowLeft"), ["r21", true]);
  assert.deepEqual(await press("ArrowLeft"), ["r102", true], "the owner's");
  assert.deepEqual(await press("ArrowLeft"), ["r102", false]);
  const field = Object.assign(new HTMLElement(), { tagName: "SELECT" });
  // The answers of the agent scroll by them.
  const log = Object.assign(new HTMLElement(), { tagName: "DIV", closest: (selector) => selector === "#agentLog" });
  for (const key of ["ArrowRight", "ArrowUp"]) assert.deepEqual(await press(key, { target: log }), ["r102", false]);
  for (const key of ["ArrowRight", "ArrowDown"]) assert.deepEqual(await press(key, { target: field }), ["r102", false]);
});

test("a session that is back on screen shows the check and the answer that were read there", async () => {
  const f = fixture({ checks: [{ ...summary(), rows: ROWS }, { ...summary({ id: "c2" }), rows: ROWS }] });
  await f.controller.openCheck("c1");
  f.get("accessViews").children[1].send("click");
  f.get("accessRows").children[1].children[4].send("click");
  const place = () => [f.get("accessChecks").children.find((option) => option.selected).value, f.table().length, f.controller.marked(), f.get("accessDetail").hidden];
  assert.deepEqual(place(), ["c1", 2, "r204", false]);
  const show = async (session) => {
    f.app.session = session;
    f.controller.syncSession();
    await settle();
  };
  await show("s2");
  assert.deepEqual([f.controller.marked(), f.get("accessDetail").hidden], [undefined, true]);
  await show("s1");
  assert.deepEqual(place(), ["c1", 2, "r204", false]);
  assert.equal(Node.inView.dataset.column, "signed_out");
  // One that starts meanwhile is asked for by its name.
  await show("s2");
  f.app.session = "s1";
  await f.controller.openCheck("c2");
  assert.equal(f.get("accessChecks").children.find((option) => option.selected).value, "c2");
  assert.equal(f.controller.marked(), undefined);
});

test("the marked cell is brought into view beside the answers, which take half of the list", async (t) => {
  const f = fixture({ checks: [{ ...summary(), rows: ROWS }] }), shown = [];
  t.mock.method(Node.prototype, "scrollIntoView", () => shown.push(!f.get("accessDetail").hidden));
  f.controller.setVisible(true);
  await settle();
  f.document.send("keydown", { key: "ArrowUp" });
  assert.deepEqual(shown, [true]);
});

test("with nobody signed in asked, all is shown from the start", async () => {
  const rows = [row(4, "/news", { signed_out: answer("same", 300) })];
  const f = fixture({ checks: [{ ...summary({ accounts: [], stand_out: 0, ended: [] }), rows }] });
  f.controller.setVisible(true);
  await settle();
  assert.deepEqual(f.table(), [["GET", "/news", "ada · 200", "Same"]]);
  assert.equal(f.get("accessRows").querySelector(".warn"), null);
});

test("the check of one request shows what came of it, whether it stands out or not", async () => {
  const rows = [row(3, "/me", { accounts: { bob: answer("refused", 203, 403) }, signed_out: answer("refused", 204, 401) })];
  const f = fixture({ checks: [{ ...summary({ endpoints: 1, stand_out: 0 }), rows }] });
  f.controller.setVisible(true);
  await settle();
  assert.deepEqual(f.table(), [["GET", "/me", "ada · 200", "Refused", "Refused"]]);
  assert.equal(f.get("accessViews").children[1].attributes["aria-selected"], "true");
});

test("a check that was stopped at once does not say that nothing stands out", async () => {
  const said = async (more) => {
    const f = fixture({ checks: [{ ...summary({ stand_out: 0, ...more }), rows: more.rows }] });
    f.controller.setVisible(true);
    await settle();
    return [f.get("accessMeta").textContent, f.get("accessEmpty").textContent];
  };
  assert.deepEqual(await said({ stopped: true, rows: [] }), ["Stopped at 0 of 2 endpoints", ""]);
  assert.deepEqual(await said({ rows: [ROWS[1]] }), ["", "Nothing stands out."]);
  // What was not judged is no good news, and neither is an account that has gone.
  const out = row(4, "/a", { not_judged: "Looks signed out" });
  assert.deepEqual(await said({ rows: [out, out] }), ["", "Nothing stands out. 2 of 2 endpoints were not judged: Looks signed out."]);
  assert.deepEqual(await said({ rows: [ROWS[1]], ended: ["bob"] }), ["", "Nothing stands out. bob looks signed out."]);
});

test("no head is marked as signed out before there is a check", async () => {
  const { controller, get } = fixture();
  controller.setVisible(true);
  await settle();
  const marked = () => get("accessHead").querySelectorAll(".access-ended").length;
  assert.equal(marked(), 0);
  // The mark went on and off with each time the heads were drawn.
  get("accessHead").querySelector("[data-access-sort]").send("click");
  assert.equal(marked(), 0);
});

test("the reason that is met most often is told", () => {
  const rows = ["No answer", "Looks signed out", "Looks signed out", undefined].map((not_judged) => ({ not_judged }));
  assert.equal(nothingLine({ rows, ended: [] }), "Nothing stands out. 3 of 4 endpoints were not judged, most often: Looks signed out.");
  assert.equal(nothingLine({ rows: [{ not_judged: "Nothing is sent." }], ended: [] }), "Nothing stands out. 1 of 1 endpoint was not judged: Nothing is sent.");
  assert.equal(nothingLine({ rows, running: true }), "Checking…");
  assert.equal(nothingLine({ rows: [], ended: [] }), "");
});

test("what was not judged is told beside a row that stands out too", async () => {
  const limited = [8, 9].map((number) => row(number, `/orders/${number}`, { not_judged: "The owner gets 429" }));
  const f = fixture({ checks: [{ ...summary({ endpoints: 4 }), rows: [...ROWS, ...limited] }] });
  f.controller.setVisible(true);
  await settle();
  assert.equal(f.table().length, 1);
  const left = "2 of 4 endpoints were not judged: The owner gets 429. Left out: 2 duplicates, 1 signing out";
  assert.equal(f.get("accessLeftOut").textContent, left);
});

test("a check that sniper-cli or the agent starts comes on screen, and one a person chose stays", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const turn = async () => { for (let at = 0; at < 20; at++) await null; };
  const checks = [], f = fixture({ checks });
  const start = (id) => checks.push({ ...summary({ id, running: true, stand_out: 0 }), rows: [] });
  const stop = () => f.get("accessStop").classList.contains("hidden");
  const chosen = () => f.get("accessChecks").children.find((option) => option.selected)?.value;
  f.controller.setVisible(true);
  await turn();
  assert.equal(f.get("accessEmpty").textContent, "No checks yet. In HTTP, right-click a request and choose Check ▸ Check access…");
  start("c1");
  t.mock.timers.tick(10_000);
  await turn();
  assert.equal(stop(), false);
  Object.assign(checks[0], { running: false, rows: ROWS, stand_out: 1 });
  t.mock.timers.tick(1_000);
  await turn();
  assert.equal(f.table().length, 1);
  // Nothing is new: what is under the pointer is not drawn again.
  const [line] = f.get("accessRows").children;
  t.mock.timers.tick(10_000);
  await turn();
  assert.equal(f.get("accessRows").children[0], line);

  start("c2");
  t.mock.timers.tick(10_000);
  await turn();
  assert.equal(chosen(), "c2");
  f.get("accessChecks").value = "c1";
  f.get("accessChecks").send("change");
  await turn();
  t.mock.timers.tick(10_000);
  await turn();
  assert.equal(chosen(), "c1");
  // The agent has begun one, and says so.
  start("c3");
  f.controller.refresh();
  await turn();
  assert.equal(chosen(), "c3");
  f.controller.setVisible(false);
});

test("a check that is no longer kept is said to be gone, and the newest is not passed off as it", async () => {
  const f = fixture({ checks: [{ ...summary(), rows: ROWS }] });
  await f.controller.openCheck("c1");
  assert.deepEqual(f.toasts, []);
  await f.controller.openCheck("c0");
  assert.deepEqual(f.toasts, [["This check is no longer kept.", "info"]]);
});

test("an event of a check and a step of the agent lead to that check", async () => {
  const opened = [];
  const { openEventLogEntry } = loadFunctions(["openEventLogEntry"], {
    eventLogLead: (entry) => entry.about.screen,
    openAgentScreen: (...where) => opened.push(where),
  });
  await openEventLogEntry({ about: { screen: "access", id: "c1" } });
  assert.deepEqual(opened, [["access", "c1"]]);
});

test("after the dialog the arrow keys move in the table, and no button has the focus", () => {
  const given = [], els = { trafficRegion: {} };
  const { accessHost } = loadFunctions(["accessHost"], {
    CM: {}, SniperReplayChanges: { changesField: () => ({}) }, document: {}, els, restoreModalFocus: (...where) => given.push(where),
    currentSessionId() {}, tableArrowStep() {}, formatTimestamp() {}, getHistoryItem() {}, loadTransactionRecordById() {}, compareResponses() {}, showToast() {},
  });
  accessHost().restoreFocus("the item of the menu");
  assert.deepEqual(given, [["the item of the menu", els.trafficRegion]]);
});

test("the page has what the script draws in", () => {
  const html = read("../web/index.html"), app = read("../web/app.js"), script = read("../web/access.js");
  const parts = script.match(/fromEntries\(\[([^\]]+)\]/)[1].match(/\w+/g);
  for (const part of parts) assert.equal(html.split(`id="access${part}"`).length, 2, part);
  assert.match(html, /data-action="check-access"[^>]*>Check access…</);
  assert.ok(html.indexOf('src="/access.js"') > 0 && html.indexOf('src="/access.js"') < html.indexOf('src="/app.js"'));
  assert.match(app, /action === "check-access"/);
  assert.match(app, /access: \["templates", "access"\]/);
  assert.match(read("../src/bin/sniper-cli/actions.rs"), /\("access", "Access"\)/);
  const css = read("../web/styles.css");
  // Narrow, four columns fit the 520 px that two open panels leave of a window
  // of 1100, and six the 768 px of one of 1000 with the session list: "Signed out",
  // the last one, was out of sight.
  assert.ok(css.includes(".scan-shell .access-table { min-width: calc(192px + var(--columns, 3) * 82px); }"));
  assert.ok(css.includes(".access-table th:nth-child(n + 3) { width: clamp(82px, calc((100cqi - 232px) / var(--columns, 3)), 116px); }"));
  // What was captured is written as text.
  assert.doesNotMatch(script, /innerHTML|insertAdjacentHTML/);
});
