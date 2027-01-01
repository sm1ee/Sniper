const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
require("../web/at-once.js");
const { finding, fits, open, wayLine } = require("../web/around.js");
require("../web/other-site.js");
const checkToken = require("../web/check-token.js");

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
  get classList() {
    const { classes } = this, [add, remove] = ["add", "delete"].map((does) => (name) => classes[does](name));
    return { add, remove, contains: (name) => classes.has(name), toggle: (name, on) => (on ? add : remove)(name) };
  }
  append(...nodes) { this.children.push(...nodes); }
  // What leaves the page loses the focus, also when it comes back at once.
  replaceChildren(...nodes) {
    if (this.children.includes(Node.focused)) Node.focused = null;
    this.children = nodes;
  }
  setAttribute() {}
  addEventListener(kind, run) { this.listeners[kind] = run; }
  focus() { Node.focused = this; }
  all(tag) { return this.children.flatMap((child) => [...(child.tag === tag ? [child] : []), ...child.all(tag)]); }
}

async function dialog(answer, preview = () => plan, show = open) {
  const it = { asked: [], opened: [], found: [], runs: [], ids: 0, closes: 0 };
  show({
    document: { createElement: (tag) => new Node(tag) }, formatSize,
    sessionId: () => "s1",
    newId: () => `run-${it.ids += 1}`,
    request: async (to, { method, headers, body, signal }) => {
      // How far a run is, and Stop.
      if (to.startsWith("/api/access/runs/")) {
        it.runs.push([method, to]);
        if (method === "POST") it.stopped();
        return { ok: true, json: async () => ({ sent: 42, waits: false }) };
      }
      const asked = JSON.parse(body);
      it.asked.push([to, asked]);
      it.run = headers["x-sniper-run"];
      it.signal = signal;
      const given = await (asked.preview ? preview : answer)(asked, signal);
      return given.ok === undefined ? { ok: true, json: async () => given } : given;
    },
    openDialog: (backdrop, onClose) => {
      it.page = backdrop;
      return it.close = () => { it.closes += 1; onClose(); };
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

test("it says as whom it goes out", async () => {
  const it = await dialog(() => found, () => ({ ...plan, sign_in: "ada" }));
  assert.equal(it.lines()[1], "At most 50 requests, one after the other, as ada.");
});

test("it counts first, sends once, and lists only what got through", async () => {
  const it = await dialog(() => found);
  assert.deepEqual(it.lines(), ["GET /admin/users?all=1 answers 403.", "At most 50 requests, one after the other."]);
  assert.deepEqual(it.asked, [["/api/access/around", { session_id: "s1", request: "r7", preview: true }]]);
  assert.equal(Node.focused, it.button("Try"));
  await it.submit();
  assert.deepEqual(it.asked[1], ["/api/access/around", { session_id: "s1", request: "r7", preview: false }]);
  assert.equal(it.lines()[1], found.says);
  const ways = ["//admin/users · 200 · 51 B · Same as #3", "X-Rewrite-URL: /admin/users · 200 · 51 B"];
  assert.deepEqual(it.buttons(), [...ways, "Try again", "Close", "Add finding…"]);
  // The same again, in the same window.
  const again = it.submit();
  assert.deepEqual([it.lines()[1], it.page.all("div").at(-1).hidden], ["0 of at most 50 requests", true]);
  assert.deepEqual(it.page.all("form")[0].children[2].children.map((node) => node.textContent), ["Stop", "Try"]);
  await again;
  assert.deepEqual([it.asked[2], it.lines()[1]], [it.asked[1], found.says]);
  it.button(ways[1]).listeners.click();
  assert.deepEqual([it.opened, it.closes], [["r12"], 0], "the window goes on hold in the app");
  it.button("Add finding…").listeners.click();
  assert.deepEqual(it.found, [["r9", finding(found, formatSize)]]);
});

test("nothing is offered where nothing got through, and an error is said", async () => {
  const none = await dialog(() => ({ ...plan, says: "24 ways, all refused.", answers: [] }));
  await none.submit();
  assert.deepEqual([none.lines()[1], none.buttons()], ["24 ways, all refused.", ["Try again", "Close"]]);

  const refused = await dialog(() => found, () => ({ ok: false, text: async () => "shop.example.com is outside Scope." }));
  assert.equal(refused.lines()[1], "shop.example.com is outside Scope.");
  assert.equal(refused.button("Try").disabled, true);
  await refused.submit();
  assert.equal(refused.asked.length, 1);

  const it = await dialog((_asked, signal) => new Promise((_, failed) => {
    signal.addEventListener("abort", () => failed(new Error("aborted")));
  }));
  await it.submit();
  assert.equal(it.lines()[1], "0 of at most 50 requests");
  it.close();
  await settle();
  assert.equal(it.signal.aborted, true);
  assert.equal(it.lines()[1], "0 of at most 50 requests");
});

test("Check token has the word of its title on the button, as Check inputs has", async () => {
  const it = await dialog(() => ({ ...plan, says: "Refused without a signature." }), () => plan, checkToken.open);
  assert.deepEqual(it.buttons(), ["Cancel", "Check"]);
  const run = it.submit();
  assert.deepEqual(it.buttons(), ["Stop", "Check"]);
  await run;
  assert.deepEqual(it.buttons(), ["Check again", "Close"]);
});

test("Stop asks for what got through by then, and the window shows it", async () => {
  let done;
  const it = await dialog(() => new Promise((answer) => { done = answer; }));
  const says = "Stopped after 43 requests. 2 got through.";
  it.stopped = () => done({ ...found, says });
  await it.submit();
  assert.equal(Node.focused?.textContent, "Stop", "what had the focus is off, and Stop is what is left to press");
  it.button("Stop").listeners.click();
  await settle();
  assert.deepEqual(it.runs, [["POST", `/api/access/runs/${it.run}`]]);
  assert.deepEqual([it.signal.aborted, it.closes, it.lines()[1]], [false, 0, says]);
  assert.ok(it.button("Add finding…"));
});

test("the menu has it for the row it is opened on", () => {
  const hidden = [];
  const rows = { r1: { method: "GET", status: 403 }, r2: { method: "GET", status: 200 } };
  const { openContextMenu } = loadFunctions(["openContextMenu"], {
    SniperAround: { fits }, SniperOtherSite: { fits: () => false }, SniperCheckToken: { fits: () => false }, SniperInputs: { guesses: () => false }, getHistoryItem: (id) => rows[id] || null, currentSessionId: () => "s1",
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

// The windows of the app, with the real dialogs in them and a page as small as they need.
function windows(answer = () => found) {
  const it = { asked: [], opened: [], page: [], session: "s1", signals: [], list: new Node("section"), screen: new EventTarget() };
  const document = { createElement: (tag) => new Node(tag), body: { appendChild: (node) => it.page.push(node) } };
  Object.defineProperty(document, "activeElement", { get: () => Node.focused || document.body });
  Node.prototype.querySelector = function (selector) { return [...this.all("div"), ...this.all("h2")].find((node) => selector === `.${node.className}` || selector === node.tag) || null; };
  Node.prototype.remove = function () { it.page.splice(it.page.indexOf(this), 1); };
  Node.prototype.contains = function (node) { return this === node || this.children.some((child) => child.contains(node)); };
  const state = { activeProxyTab: "http-history" }, els = { leftCheck: new Node("span"), leftCheckBack: new Node("button") };
  els.leftCheck.classList.add("hidden");
  const c = loadFunctions(["openOneUseDialog", "replayDialogHost", "leaveCheck", "backToCheck", "dropLeftCheck"], {
    document, window: it.screen, AbortController, state, els, MOTION: { duration: 0 }, setTimeout: (run) => run(), activeConfirmDialog: null, compareLoadGeneration: 0, leftCheck: null,
    restoreModalFocus: (to) => { Node.focused = to === document.body ? null : to; }, currentSessionId: () => it.session, generateUuid: () => "run",
    askForFinding: (...what) => { it.found = what; },
    openFinding: (id) => { state.activeProxyTab = "findings"; it.opened.push(id); },
    jumpToTransaction: (id) => { state.activeProxyTab = "http-history"; it.opened.push(id); },
    fetch: async (_path, { body, signal }) => {
      const asked = JSON.parse(body);
      it.asked.push(asked);
      it.signals.push(signal);
      return { ok: true, json: async () => (asked.preview ? plan : answer(asked)) };
    },
  });
  const app = { ...c.replayDialogHost(), formatSize };
  const window = async (show = open, id = "r7") => {
    await show(app, id);
    await settle();
    const page = it.page.at(-1), [form] = page.all("form");
    return {
      page, body: page.querySelector(".modal-body"), button: (label) => page.all("button").find((button) => button.textContent === label),
      run: async () => {
        const event = { target: form, preventDefault() {} };
        form.listeners.submit(event);
        page.listeners.submit?.(event);
        await settle();
      },
    };
  };
  return Object.assign(it, { c, state, els, window, shows: () => (els.leftCheck.classes.has("hidden") ? null : els.leftCheckBack.textContent) });
}
const way = "X-Rewrite-URL: /admin/users · 200 · 51 B";

test("a result that a press on a row left is there again, as it was, and nothing goes out twice", async () => {
  const it = windows(), dialog = await it.window();
  await dialog.run();
  Object.assign(dialog.body, { scrollTop: 120 });
  assert.equal(it.shows(), null);
  dialog.button(way).focus();
  dialog.button(way).listeners.click();
  assert.deepEqual([it.opened, it.shows()], [["r12"], "Back to Try ways around"]);
  assert.equal(dialog.page.classes.has("hidden"), true);
  // A view that is out of the page forgets where it was scrolled to.
  dialog.body.scrollTop = 0;
  const asked = it.asked.length;
  it.c.backToCheck();
  assert.deepEqual([it.page, dialog.page.classes.has("hidden"), dialog.body.scrollTop], [[dialog.page], false, 120]);
  assert.equal(Node.focused, dialog.button(way));
  assert.deepEqual([it.asked.length, it.shows()], [asked, null]);
  // Its buttons do what they did.
  await dialog.run();
  assert.equal(it.asked.length, asked + 1);
  assert.equal(it.asked.at(-1).preview, false);
  dialog.button("Add finding…").listeners.click();
  assert.equal(it.found[0], "r9");
  dialog.button("Close").listeners.click();
  assert.deepEqual([it.page, it.shows()], [[], null]);
});

test("the second half of a double click on the way back does not close the result", async () => {
  const it = windows(), dialog = await it.window();
  await dialog.run();
  dialog.button(way).listeners.click();
  it.c.backToCheck();
  // The window is under the pointer by then.
  dialog.page.listeners.click({ target: dialog.page, detail: 2 });
  assert.deepEqual(it.page, [dialog.page]);
  dialog.page.listeners.click({ target: dialog.page, detail: 1 });
  assert.deepEqual(it.page, []);
});

test("the second half of a double click leaves the focus in the window that the first one opened", async () => {
  const it = windows(), dialog = await it.window();
  const keeps = (target, detail) => {
    let kept = false;
    dialog.page.listeners.mousedown?.({ target, detail, preventDefault: () => { kept = true; } });
    return kept;
  };
  // A press beside it closes it, and two in a text of it mark a word.
  assert.deepEqual([keeps(dialog.page, 2), keeps(dialog.page, 1), keeps(dialog.body, 2)], [true, false, false]);
});

test("the second half of a double click on a row stops there, and what comes after does not", async () => {
  const it = windows(), dialog = await it.window();
  await dialog.run();
  dialog.button(way).listeners.click();
  const reaches = (kind, detail) => {
    const event = new CustomEvent(kind, { detail, cancelable: true });
    it.screen.dispatchEvent(event);
    return !event.cancelBubble && !event.defaultPrevented;
  };
  assert.deepEqual(["mousedown", "click", "dblclick"].map((kind) => reaches(kind, 2)), [false, false, false]);
  // The next double click is one of that screen.
  assert.deepEqual([reaches("mousedown", 1), reaches("click", 1), reaches("mousedown", 2), reaches("dblclick", 2)], [true, true, true, true]);
});

test("of two results the last one is kept, until another check starts or the session changes", async () => {
  const it = windows(), leave = async () => {
    const dialog = await it.window();
    await dialog.run();
    dialog.button(way).listeners.click();
    return dialog;
  };
  const first = await leave();
  // One that is only looked at starts nothing.
  const looked = await it.window();
  looked.button("Cancel").listeners.click();
  assert.deepEqual([it.shows(), it.page], ["Back to Try ways around", [first.page]]);
  const second = await it.window();
  await second.run();
  assert.deepEqual([it.shows(), it.page], [null, [second.page]]);
  second.button(way).listeners.click();
  assert.deepEqual(it.page, [second.page]);
  assert.equal(it.signals.at(-1).aborted, false);
  it.c.dropLeftCheck();
  assert.deepEqual([it.shows(), it.page, it.signals.at(-1).aborted], [null, [], true]);
});

test("a check that a result goes on to leaves the way back until it starts", async () => {
  const it = windows(), names = await it.window();
  await names.run();
  let next = null;
  it.c.replayDialogHost().leave(() => { next = it.window(); });
  next = await next;
  assert.deepEqual([it.shows(), it.page], ["Back to Try ways around", [names.page, next.page]]);
  next.button("Cancel").listeners.click();
  assert.deepEqual([it.shows(), it.page], ["Back to Try ways around", [names.page]]);
});

test("a result that led to Findings leaves the way back there", async () => {
  const it = windows(() => ({ ...plan, says: "Accepted.", finding: "f1" })), dialog = await it.window(checkToken.open);
  await dialog.run();
  dialog.button("Open in Findings").listeners.click();
  assert.deepEqual([it.opened, it.shows()], [["f1"], "Back to Check token"]);
  // Closed, it gives the focus to the list of Findings and not to where it was opened.
  it.c.goOnHere = () => it.list.focus();
  it.c.backToCheck();
  dialog.button("Close").listeners.click();
  assert.equal(Node.focused, it.list);
  // One place for HTTP and Findings, where nothing moves when it comes and goes.
  assert.match(read("../web/index.html"), /<nav class="sub-tabs" aria-label="Capture tools">(?:(?!<\/nav>)[^])*id="leftCheck"/);
});

test("the page loads the script before the app, and nothing captured becomes markup", () => {
  const html = read("../web/index.html");
  const at = (name) => html.indexOf(`src="/${name}"`);
  assert.ok(at("around.js") > at("at-once.js") && at("around.js") < at("app.js"));
  assert.doesNotMatch(read("../web/around.js"), /innerHTML|insertAdjacentHTML/);
  assert.match(read("../src/api.rs"), /\.route\("\/around\.js", script!\("around\.js"\)\)/);
});
