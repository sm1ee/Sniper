const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { ago, createController } = require("../web/sign-ins.js");

const read = (name) => fs.readFileSync(path.join(__dirname, name), "utf8").replace(/\r\n/g, "\n");
const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

class Node {
  constructor(tag = "div") {
    Object.assign(this, { tag, children: [], own: "", hidden: false, listeners: [] });
    this.classList = { toggle: (name, on) => { assert.equal(name, "hidden"); this.hidden = on; } };
  }
  set textContent(text) { this.children = []; this.own = text; }
  get textContent() { return this.own + this.children.map((child) => child.textContent).join(""); }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.own = ""; this.children = nodes; }
  setAttribute(name, value) { this[name] = value; }
  addEventListener(kind, run) { assert.equal(kind, "click"); this.listeners.push(run); }
  press() { for (const run of this.listeners) run({ stopPropagation() {} }); }
}

const SHOP = "https://shop.example.com";
const saved = (name, more = {}) => ({
  name, session_id: "s1", saved_at: "2026-01-01T10:00:00Z",
  hosts: [{ host: SHOP, headers: ["Cookie"], request: 12, captured_at: "2026-01-01T09:58:00Z" }], ...more,
});

// `answers` has what the server says to a path: a value, or an Error of its
// refusal, or a function of what was sent.
function fixture(answers = {}) {
  const calls = [], failures = [], told = [], names = [], menus = [], nodes = new Map();
  const page = { activeElement: null };
  const get = (id) => nodes.get(id) || nodes.set(id, new Node()).get(id);
  const tab = { id: "t1", requestText: "GET / HTTP/1.1\nCookie: s=1\n\n", responseRecord: null };
  const app = {
    active: tab,
    document: Object.assign(page, { getElementById: get, createElement: (tag) => new Node(tag) }),
    focusRequest() { page.activeElement = "request"; },
    now: () => Date.parse("2026-01-01T10:00:00Z"),
    async request(url, options) {
      const body = options && JSON.parse(options.body);
      calls.push(body ? [url, body] : url);
      const path = url.split("?")[0];
      let answer = answers[path];
      if (typeof answer === "function") answer = answer(body);
      const refused = answer instanceof Error || answer === undefined;
      return { ok: !refused, json: async () => answer, text: async () => answer?.message || "" };
    },
    session: () => "s1",
    otherSession: (id) => id !== "s1" && "Session B",
    isHex: () => !!app.hex,
    tab: () => app.active,
    draft: () => ({ request: { host: "shop.example.com" }, target: null }),
    // As the page does it: the response of another request goes.
    setText(it, text) { it.requestText = text; it.responseRecord = null; controller.sync(); },
    askName: (at, name, save) => names.push({ at, name, save }),
    menu: (at, items) => menus.push(items),
    tell: (text) => told.push(text),
    fail: (error) => failures.push(error.message),
  };
  const controller = createController(app);
  const line = () => {
    const [box, text, button] = ["replaySignInLine", "replaySignInText", "replaySignInUpdate"].map(get);
    return box.hidden ? null : text.textContent + (button.hidden ? "" : ` [${button.textContent || "Update"}]`);
  };
  const receive = async (id, status = 401) => { tab.responseRecord = { id, status }; controller.sync(); await settle(); };
  return { app, calls, controller, failures, get, line, menus, names, page, receive, tab, told };
}
const nameSays = async (f, wanted) => {
  for (let tries = 0; tries < 6_000 && f.get("replaySignInName").textContent !== wanted; tries += 1) await settle();
  assert.equal(f.get("replaySignInName").textContent, wanted);
};
// The page asks for the name beside the title after each change.
const lastPress = (f) => f.calls.findLast(([path]) => path !== "/api/sign-ins/for");
const rows = (f) => f.get("replaySignInMenu").children.map((node) => node.textContent);

test("saving asks for the name alone", async () => {
  const f = fixture({
    "/api/transactions/r1/sign-in": { name: null, signs_in: true, signed_out: false },
    "/api/sign-ins": (body) => body ? saved(body.name) : [
      saved("user A", { saved_at: "2026-01-01T10:00:00.5Z" }), saved("user B"),
      saved("theirs", { session_id: "s2", saved_at: "2026-01-01T11:00:00Z" })],
  });
  await f.controller.save({ clientX: 1 }, "r1", "s1");
  assert.deepEqual(f.names.map(({ name }) => name), [""]);
  f.names[0].save("user C");
  await settle();
  assert.deepEqual(f.calls.at(-1), ["/api/sign-ins", { session_id: "s1", request: "r1", name: "user C" }]);
  assert.deepEqual([f.told, f.failures], [["Saved user C"], []]);
});

// The last one saved was offered for the request of another account, and Enter
// saved it over that.
test("saving offers the name that the request belongs to", async () => {
  const offered = async (owner) => {
    const f = fixture({
      "/api/transactions/r1/sign-in": { name: null, owner, signs_in: true, signed_out: false },
      "/api/sign-ins": [saved("user A"), saved("user B", { saved_at: "2026-01-01T11:00:00Z" }), saved("theirs", { session_id: "s2" })],
    });
    await f.controller.save({}, "r1", "s1");
    return f.names[0].name;
  };
  assert.equal(await offered("user A"), "user A");
  assert.equal(await offered(null), "", "a cookie says nothing of its account, and the second account is saved right after the first");
  assert.equal(await offered("theirs"), "", "no name of another session can be saved here, and user B is another account");
});

test("a request with nothing that signs in, and one that is saved already, say so", async () => {
  const none = fixture({ "/api/transactions/r1/sign-in": { name: null, signs_in: false, signed_out: false } });
  await none.controller.save({}, "r1", "s1");
  assert.deepEqual(none.failures, ["This request has no cookie or sign-in header."]);
  assert.deepEqual(none.names, []);

  const same = fixture({
    "/api/transactions/r1/sign-in": { name: "user A", signs_in: true, signed_out: false },
    "/api/sign-ins": (body) => body ? new Error("This is the same sign-in as user A.") : [saved("user A")],
  });
  await same.controller.save({}, "r1", "s1");
  same.names[0].save("user B");
  await settle();
  assert.deepEqual([same.told, same.failures], [[], ["This is the same sign-in as user A."]]);
});

test("the menu has the names of this host, the way out, and how to change them", async () => {
  const f = fixture({
    "/api/sign-ins/for": { host: SHOP, names: ["user A", "user B"], carries: "user A" },
    "/api/sign-ins": [saved("user A"), saved("user B")],
    "/api/sign-ins/put": (body) => ({ request: {}, text: body.name ? "GET / HTTP/1.1\nCookie: s=2\n\n" : "GET / HTTP/1.1\n\n" }),
  });
  const shown = f.controller.drawMenu(f.tab, { clientX: 5 });
  // It is there at once, and the names come to it.
  assert.deepEqual(rows(f), ["Signed out"]);
  await shown;
  assert.deepEqual(rows(f), ["user A", "user B", "Signed out", "Rename or remove…"]);

  const section = f.get("replaySignInMenu").children;
  assert.deepEqual(section.map((node) => node["aria-checked"]), ["true", "false", undefined, undefined]);
  const text = f.tab.requestText;
  section[1].press();
  await settle();
  assert.deepEqual(lastPress(f), ["/api/sign-ins/put", { request: { host: "shop.example.com" }, target: null, name: "user B", text }]);
  assert.equal(f.tab.requestText, "GET / HTTP/1.1\nCookie: s=2\n\n");
  section[2].press();
  await settle();
  assert.equal(lastPress(f)[1].name, null);
  assert.equal(f.tab.requestText, "GET / HTTP/1.1\n\n");
});

test("without names the menu has only the way out, also where nothing answers", async () => {
  const f = fixture({ "/api/sign-ins/for": new Error("The request has no host."), "/api/sign-ins": [] });
  await f.controller.drawMenu(f.tab, {});
  assert.deepEqual(rows(f), ["Signed out"]);
  assert.deepEqual(f.failures, []);
});

test("an answer for a menu that was opened again is not drawn", async () => {
  const f = fixture({ "/api/sign-ins/for": { host: SHOP, names: ["user A"] }, "/api/sign-ins": [saved("user A")] });
  const first = f.controller.drawMenu(f.tab, {});
  const second = f.controller.drawMenu(f.tab, {});
  await Promise.all([first, second]);
  assert.deepEqual(rows(f), ["user A", "Signed out", "Rename or remove…"]);
});

test("a name is renamed and removed from the last entry", async () => {
  const f = fixture({
    "/api/sign-ins/for": { host: SHOP, names: [] }, "/api/sign-ins": [saved("user A")],
    "/api/sign-ins/rename": saved("user Z"), "/api/sign-ins/remove": null,
  });
  await f.controller.drawMenu(f.tab, { clientX: 5 });
  f.get("replaySignInMenu").children.at(-1).press();
  await settle();
  const click = { stopPropagation() {} };
  f.menus[0].find(([label]) => label === "user A")[1](click);
  assert.deepEqual(f.menus[1].map(([label]) => label), ["Rename user A", "Remove user A"]);
  f.menus[1][0][1](click);
  assert.equal(f.names[0].name, "user A");
  f.names[0].save("user Z");
  await settle();
  assert.deepEqual(lastPress(f), ["/api/sign-ins/rename", { from: "user A", to: "user Z" }]);
  f.menus[1][1][1](click);
  await settle();
  assert.deepEqual(lastPress(f), ["/api/sign-ins/remove", { name: "user A" }]);
  assert.deepEqual(f.failures, []);
});

test("Hex, where a choice could not be undone, has none", async () => {
  const f = fixture({ "/api/sign-ins/for": { host: SHOP, names: ["user A"] }, "/api/sign-ins": [saved("user A")] });
  await f.controller.drawMenu(f.tab, {});
  const slow = f.controller.drawMenu(f.tab, {});
  f.app.hex = true;
  await Promise.all([f.controller.drawMenu(f.tab, {}), slow]);
  assert.deepEqual(rows(f), []);
  assert.equal(f.get("replaySignInPart").hidden, true);
  f.app.hex = false;
  await f.controller.drawMenu(f.tab, {});
  assert.deepEqual([rows(f).length, f.get("replaySignInPart").hidden], [3, false]);
});

test("a choice that changes nothing leaves the response and the line", async () => {
  const f = fixture({
    "/api/transactions/r1/sign-in": { name: "user B", host: SHOP, signs_in: true, signed_out: true },
    "/api/sign-ins/put": (body) => ({ request: {}, text: body.text }),
  });
  await f.receive("r1");
  await f.controller.signIn(f.tab, "user B");
  await f.controller.signIn(f.tab, null);
  assert.equal(f.tab.responseRecord?.id, "r1");
  assert.equal(f.line(), "user B looks signed out [Update]");
});

test("a choice does not write over what was typed while the server answered", async () => {
  let puts = 0;
  const f = fixture({ "/api/sign-ins/put": (body) => {
    if (++puts === 1) f.tab.requestText = "GET /typed HTTP/1.1\n\n";
    return { request: {}, text: `${body.text}+` };
  } });
  await f.controller.signIn(f.tab, "user A");
  assert.deepEqual([puts, f.tab.requestText], [2, "GET /typed HTTP/1.1\n\n+"]);
});

test("one line says who looks signed out, and Update says where the values are from", async () => {
  const f = fixture({
    "/api/transactions/r1/sign-in": { name: "user B", host: SHOP, signs_in: true, signed_out: true },
    "/api/sign-ins/for": { host: SHOP, names: ["user B"], carries: "user B" },
    "/api/sign-ins/update": saved("user B", { session_id: "s2", hosts: [
      { host: "https://api.example.com", headers: [], request: 3, captured_at: "2026-01-01T01:00:00Z" },
      { host: SHOP, headers: [], request: 128, captured_at: "2026-01-01T09:58:00Z" }] }),
    "/api/sign-ins/put": (body) => ({ request: {}, text: body.name ? "GET / HTTP/1.1\nCookie: s=9\n\n" : "GET / HTTP/1.1\n\n" }),
  });
  f.controller.sync();
  assert.equal(f.line(), null);
  await f.receive("r1");
  assert.equal(f.line(), "user B looks signed out [Update]");
  f.controller.sync();
  assert.equal(f.calls.length, 1, "a redraw asks nothing");
  // Nothing is updated before the press, and a second one while it works does
  // nothing.
  f.page.activeElement = f.get("replaySignInUpdate");
  f.get("replaySignInUpdate").press();
  f.get("replaySignInUpdate").press();
  await settle();
  const updates = f.calls.filter(([url]) => url === "/api/sign-ins/update");
  assert.deepEqual(updates.map(([, body]) => body), [{ name: "user B", host: SHOP }]);
  assert.equal(f.page.activeElement, "request", "the button is gone, and had the focus");
  assert.equal(f.tab.requestText, "GET / HTTP/1.1\nCookie: s=9\n\n");
  assert.equal(f.line(), "From #128 in Session B, 2 min ago");
  // It is about the values that are in the request: another choice ends it.
  await f.controller.signIn(f.tab, null);
  assert.equal(f.line(), null);
  await f.receive("r1");
  f.get("replaySignInUpdate").press();
  await settle();
  assert.equal(f.line(), "From #128 in Session B, 2 min ago");
  f.controller.sync();
  assert.equal(f.line(), "From #128 in Session B, 2 min ago", "drawn again");
  // Nor is it about what an undo or a key leaves there.
  f.app.setText(f.tab, "GET / HTTP/1.1\nCookie: s=1\n\n");
  assert.equal(f.line(), null);
  await f.receive("r3");
  // Another tab has no line, and the next answer takes it away.
  const own = f.app.active;
  f.app.active = { id: "t2", requestText: "", responseRecord: null };
  f.controller.sync();
  assert.equal(f.line(), null);
  f.app.active = own;
  await f.receive("r2", 200);
  assert.equal(f.line(), null);
});

test("without a newer sign-in it says what to do, and can be pressed again", async () => {
  const f = fixture({
    "/api/transactions/r1/sign-in": { name: "user B", host: SHOP, signs_in: true, signed_out: true },
    "/api/sign-ins/for": { host: SHOP, names: ["user B"], carries: "user B" },
    "/api/sign-ins/update": new Error("Sign in again in that session's browser, then update."),
  });
  await f.receive("r1");
  const button = f.page.activeElement = f.get("replaySignInUpdate");
  for (let press = 0; press < 2; press++) {
    button.press();
    await settle();
    assert.equal(f.line(), "Sign in again in that session's browser, then update. [Update]");
  }
  assert.equal(f.calls.filter(([url]) => url === "/api/sign-ins/update").length, 2);
  assert.equal(f.tab.responseRecord.id, "r1");
  assert.equal(f.page.activeElement, button);
});

test("a name that another tab has updated already is only put on", async () => {
  const f = fixture({
    "/api/transactions/r1/sign-in": { name: "user B", host: SHOP, signs_in: true, signed_out: true },
    "/api/sign-ins/for": { host: SHOP, names: ["user B"] },
    "/api/sign-ins": [saved("user B")],
    "/api/sign-ins/put": { request: {}, text: "new" },
  });
  await f.receive("r1");
  f.get("replaySignInUpdate").press();
  await settle();
  assert.equal(f.line(), "From #12, 2 min ago");
  assert.ok(!f.calls.some(([url]) => url === "/api/sign-ins/update"));
});

test("a sign-in that was renamed is updated under its name", async () => {
  // Its values can be newer already. Another account can have the old name.
  for (const own of [{ carries: "user C" }, { had: "user C" }]) {
    const names = { "user B": saved("user B"), "user C": saved("user C") };
    const known = (body) => names[body.name] || new Error(`There is no sign-in with the name ${body.name}.`);
    const f = fixture({
      "/api/transactions/r1/sign-in": { name: "user B", host: SHOP, signs_in: true, signed_out: true },
      "/api/sign-ins/for": { host: SHOP, names: ["user B", "user C"], ...own },
      "/api/sign-ins": Object.values(names),
      "/api/sign-ins/update": known,
      "/api/sign-ins/put": (body) => (names[body.name] ? { request: {}, text: `as ${body.name}` } : known(body)),
    });
    await f.receive("r1");
    f.get("replaySignInUpdate").press();
    await settle();
    assert.equal(f.line(), "From #12, 2 min ago");
    assert.equal(f.tab.requestText, "as user C");
  }
});

test("an answer that is no sign of that, or whose request is gone, has no line", async () => {
  for (const answer of [
    { name: null, host: SHOP, signs_in: true, signed_out: true },
    { name: "user B", host: SHOP, signs_in: true, signed_out: false },
    undefined,
  ]) {
    const f = fixture({ "/api/transactions/r1/sign-in": answer });
    await f.receive("r1", 403);
    assert.equal(f.line(), null);
    assert.deepEqual(f.failures, []);
  }
});

test("the button of the line stays in one piece beside a long name", () => {
  assert.match(read("../web/styles.css"), /\n\.replay-sign-in-line > button \{\n  flex: none;\n\}/);
});

test("a time is said as the person reads it", () => {
  const now = Date.parse("2026-01-10T12:00:00Z");
  const said = ["2026-01-10T12:00:03Z", "2026-01-10T11:59:01Z", "2026-01-10T11:58:00Z", "2026-01-10T09:30:00Z", "2026-01-09T11:00:00Z", "2026-01-07T12:00:00Z"];
  assert.deepEqual(said.map((time) => ago(time, now)), ["just now", "just now", "2 min ago", "2 h ago", "1 day ago", "3 days ago"]);
});

test("the page has what the script draws in", () => {
  const html = read("../web/index.html"), app = read("../web/app.js");
  for (const id of ["replaySignInMenu", "replaySignInLine", "replaySignInText", "replaySignInUpdate"]) {
    assert.equal(html.split(`id="${id}"`).length, 2, id);
  }
  assert.match(html, /data-action="save-sign-in"[^>]*>Save sign-in…</);
  assert.ok(html.indexOf('src="/sign-ins.js"') > 0 && html.indexOf('src="/sign-ins.js"') < html.indexOf('src="/app.js"'));
  // What was captured is written as text.
  assert.doesNotMatch(read("../web/sign-ins.js"), /innerHTML|insertAdjacentHTML/);
  assert.match(app, /action === "save-sign-in"/);
});

test("the head of the request names the sign-in that it carries, and nothing for none", async () => {
  let carries = "user A", had;
  const f = fixture({
    "/api/sign-ins/for": () => ({ host: SHOP, names: [], carries, had }),
    "/api/sign-ins": [saved("user A")],
    "/api/sign-ins/rename": (body) => { carries = body.to; return {}; },
  });
  f.controller.sync();
  await nameSays(f, "user A");
  // Typed: asked once, when the typing pauses.
  carries = null;
  const before = f.calls.length;
  for (let letter = 0; letter < 5; letter += 1) f.controller.sync();
  await nameSays(f, "");
  assert.equal(f.calls.length, before + 1);

  // Its values were renewed since, and it is still the same account.
  had = "user A";
  f.controller.sync();
  await nameSays(f, "user A");
  had = undefined;

  // Another tab does not keep the name of the one before.
  carries = "user A";
  f.controller.sync();
  await nameSays(f, "user A");
  f.app.active = null;
  f.controller.sync();
  assert.equal(f.get("replaySignInName").textContent, "");

  f.app.active = f.tab;
  await f.controller.drawMenu(f.tab, {});
  f.get("replaySignInMenu").children.at(-1).press();
  await settle();
  f.menus[0][0][1]({ stopPropagation() {} });
  f.menus[1][0][1]({ stopPropagation() {} });
  f.names[0].save("user C");
  await nameSays(f, "user C");
});
