const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
const { answerLabel, ask, finding, frame, open, resultLine } = require("../web/at-once.js");

const read = (name) => fs.readFileSync(path.join(__dirname, name), "utf8");
const plain = (value) => JSON.parse(JSON.stringify(value));
const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

test("the result says how many went, by which way, and what kept the rest back", () => {
  const sent = { asked: 20, together: 20, answered_early: 0, over: ["HTTP/2"] };
  assert.equal(resultLine(sent), "20 sent at the same moment over HTTP/2.");
  assert.equal(resultLine({ ...sent, together: 8, server_takes: 8, not_sent: 12 }), "8 of 20 sent at the same moment over HTTP/2. The server takes 8 at a time. 12 were not sent.");
  assert.equal(resultLine({ ...sent, asked: 2, together: 1, not_sent: 1 }), "1 of 2 sent at the same moment over HTTP/2. 1 was not sent.");
  assert.equal(resultLine({ ...sent, together: 19, answered_early: 1, over: ["HTTP/2", "HTTP/1.1"] }),
    "19 of 20 sent at the same moment over HTTP/2 and HTTP/1.1. 1 was answered before the end of the request went.");
  assert.equal(resultLine({ ...sent, together: 0, over: [] }), "Nothing was sent.");
  assert.equal(resultLine({ ...sent, together: 0, over: [], not_sent: 19 }), "The first request did not get through, so the other 19 were not sent.");
  assert.equal(resultLine({ ...sent, stopped: 3 }), "20 sent at the same moment over HTTP/2. It was stopped before 3 were answered.");
  assert.equal(resultLine({ ...sent, stopped: 1 }), "20 sent at the same moment over HTTP/2. It was stopped before 1 was answered.");
  assert.equal(resultLine({ ...sent, together: 0, over: ["HTTP/2"], stopped: 20 }), "Not sent: it was stopped.");
  assert.equal(resultLine({ ...sent, together: 0, over: [], stopped: 1, not_sent: 19 }), "Not sent: it was stopped.");
  assert.equal(answerLabel({ count: 18, status: 200 }), "18 × 200");
  assert.equal(answerLabel({ count: 2, status: null }), "2 × no answer");
});

// As much of a page as the dialog asks for.
class Node {
  constructor(tag) { Object.assign(this, { tag, children: [], listeners: {}, classes: new Set(), textContent: "", value: "" }); }
  get classList() { return { toggle: (name, on) => this.classes[on ? "add" : "delete"](name) }; }
  append(...nodes) { this.children.push(...nodes); }
  // As in a page, what is taken out has no focus any more, also where it comes back.
  replaceChildren(...nodes) {
    if (this.children.includes(Node.focused)) Node.focused = null;
    this.children = nodes;
  }
  setAttribute(name, value) { this[name] = value; }
  addEventListener(kind, run) { this.listeners[kind] = run; }
  focus() { Node.focused = this; }
  select() {}
  all(tag) { return this.children.flatMap((child) => [...(child.tag === tag ? [child] : []), ...child.all(tag)]); }
}

const none = { looks: [], others: [] };

function dialog(what, answer, preview = none) {
  const it = { asked: [], opened: [], closes: 0, runs: [], previews: [], found: [] };
  it.ready = open({
    document: { createElement: (tag) => new Node(tag), get activeElement() { return Node.focused; } },
    sessionId: () => "s1",
    newId: () => "run-1",
    request: async (path, { method, body, signal }) => {
      if (path.startsWith("/api/access/runs/")) {
        it.runs.push(`${method} ${path}`);
        if (method === "POST") it.stopped();
        return { ok: true, json: async () => ({ sent: 1, waits: false }) };
      }
      const asked = JSON.parse(body);
      if (asked.preview) {
        it.previews.push([path, asked]);
        return { ok: true, json: async () => preview };
      }
      it.asked.push([path, asked]);
      it.signal = signal;
      return answer(signal);
    },
    openDialog: (backdrop, onClose) => {
      it.page = backdrop;
      it.away = onClose;
      return () => { it.closes += 1; onClose(); };
    },
    openRow: (id) => it.opened.push(id),
    askForFinding: (...asked) => it.found.push(asked),
  }, what);
  [it.times] = it.page.all("input");
  [it.look] = it.page.all("select");
  it.lookField = it.page.all("label").find((label) => label.all("select").length);
  it.button = (label) => it.page.all("button").find((button) => button.textContent === label);
  it.says = () => it.page.all("p")[1];
  it.submit = async () => { it.page.all("form")[0].listeners.submit({ preventDefault() {} }); await settle(); };
  return it;
}

const one = { requests: [{ request: { method: "POST", path: "/redeem" } }], summary: "POST http://shop.example.com/redeem" };
const answers = [{ status: 200, count: 18, transaction_ids: ["r1", "r2"] }, { status: null, error: "It hung up", count: 2, transaction_ids: [] }];
const result = { asked: 20, together: 20, answered_early: 0, over: ["HTTP/1.1"], answers };

test("one request goes out as often as the number says, and each kind of answer opens one of its rows", async () => {
  const it = dialog(one, () => ({ ok: true, json: async () => result }));
  assert.equal(it.page.all("p")[0].textContent, one.summary);
  const row = it.page.all("div").find((node) => node.className === "at-once-answers");
  assert.ok(!row.hidden, "its room is there before the first answer, so that Send stays where it is");
  assert.equal(it.times.value, 20);
  for (const wrong of ["1", "51", "2.5", ""]) {
    it.times.value = wrong;
    await it.submit();
    assert.equal(it.says().textContent, "Give a number from 2 to 50.");
  }
  assert.deepEqual(it.asked, []);
  it.times.value = "7";
  await it.submit();
  assert.deepEqual(it.asked, [["/api/replay/at-once", { session_id: "s1", requests: one.requests, copies: 7 }]]);
  assert.equal(it.says().textContent, "20 sent at the same moment over HTTP/1.1.");
  assert.equal(it.button("2 × no answer").disabled, true);
  assert.equal(it.button("2 × no answer").title, "It hung up");
  it.button("18 × 200").listeners.click();
  assert.deepEqual([it.opened, it.closes], [["r1"], 0]);
});

const wallet = { request: "r9", number: 9, path: "/wallet" }, me = { request: "r8", number: 8, path: "/me", owner: "ada" };
const looked = {
  ...result, says: "10 of 10 gave 200. balance: 100 → -500.",
  look: { verdict: "changed", changes: [], sent: [{ request: "l1", status: 200 }, { request: "l2", status: 200 }, { status: null, why: "It hung up" }] },
};

test("a look that fits by its address goes with the requests, and its result comes first", async () => {
  const it = dialog(one, () => ({ ok: true, json: async () => looked }), { looks: [wallet], others: [me] });
  await it.ready;
  assert.deepEqual(it.previews, [["/api/access/at-once", { session_id: "s1", requests: one.requests, copies: 20, preview: true }]]);
  assert.deepEqual(it.look.all("option").map((option) => option.textContent), ["None", "#9 /wallet", "#8 /me · ada"]);
  assert.equal(it.look.value, "r9");
  assert.equal(it.says().textContent, "At most 23 requests.");
  it.times.value = "10";
  it.times.listeners.input();
  assert.equal(it.says().textContent, "At most 13 requests.");
  await it.submit();
  assert.deepEqual(it.asked, [["/api/access/at-once", { session_id: "s1", requests: one.requests, copies: 10, look: "r9" }]]);
  assert.equal(it.says().textContent, "10 of 10 gave 200. balance: 100 → -500. 20 sent at the same moment over HTTP/1.1.");
  assert.deepEqual(it.page.all("button").map((button) => button.textContent),
    ["18 × 200", "2 × no answer", "Look 1 · 200", "Look 2 · 200", "Look 3 · no answer", "Add finding…", "Close", "Send"]);
  assert.deepEqual([it.button("Look 3 · no answer").disabled, it.button("Look 3 · no answer").title], [true, "It hung up"]);
  it.button("Look 2 · 200").listeners.click();
  assert.deepEqual(it.opened, ["l2"]);

  // Without a look they go as they did.
  it.look.value = "";
  it.look.listeners.change();
  assert.equal(it.says().textContent, "");
  await it.submit();
  assert.deepEqual(it.asked[1], ["/api/replay/at-once", { session_id: "s1", requests: one.requests, copies: 10 }]);
});

// How often is right is the person's to know, so it is no verdict and has no severity.
test("what came of it can be a finding, about an answer that was no refusal", async () => {
  const says = "2 of 20 gave 200, 18 gave 409. balance: 100 → 80.";
  const kinds = [{ status: 409, count: 18, transaction_ids: ["r1"] }, { status: 200, count: 2, transaction_ids: ["r2", "r3"] }];
  const raced = { ...result, says, answers: kinds, look: { ...looked.look, sent: [{ request: "l1", number: 11, status: 200 }, { request: "l2", number: 12, status: 200 }] } };
  let given = raced;
  const it = dialog(one, () => ({ ok: true, json: async () => given }), { looks: [wallet], others: [] });
  await it.ready;
  assert.equal(it.button("Add finding…"), undefined);
  await it.submit();
  const footer = () => it.page.all("footer")[0].children.map((button) => button.textContent);
  // On the right it would move Send to where Stop was.
  assert.deepEqual(footer(), ["Add finding…", "Close", "Send"]);
  it.button("Add finding…").listeners.click();
  assert.deepEqual([it.closes, it.found], [1, [["r2", {
    title: "POST http://shop.example.com/redeem sent 20 times at the same moment: 2 get 200",
    note: `${says}\n20 sent at the same moment over HTTP/1.1.\nLooks: #11, #12.`,
  }]]]);

  given = { asked: 0, over: [], answers: [{ status: null, error: "It hung up", count: 1, transaction_ids: [] }] };
  await it.submit();
  assert.deepEqual(footer(), ["Close", "Send"], "it is about no request");
  given = { says: "Not sent: the owner's GET answers 401.", look: { verdict: "not_sent", sent: [] } };
  await it.submit();
  assert.deepEqual(footer(), ["Close", "Send"]);

  // Without a look, and where all are refused.
  const group = ["/pay?step=2", "/ship", "/ship"].map((path) => ({ request: { method: "POST", path } }));
  const refused = { ...result, asked: 3, together: 2, not_sent: 1, answers: [{ status: 403, count: 1, transaction_ids: ["r1"] }] };
  assert.deepEqual(finding(refused, { requests: group, summary: "The 3 tabs of “checkout”, each once." }), ["r1", {
    title: "2 requests at the same moment: 1 gets 403",
    note: "Requests: POST /pay, POST /ship.\n2 of 3 sent at the same moment over HTTP/1.1. 1 was not sent.\nAnswers: 1 × 403.",
  }]);
});

test("where no address fits nothing is looked at by itself, and with nothing to look at there is no field", async () => {
  const it = dialog(one, () => ({ ok: true, json: async () => result }), { looks: [], others: [me] });
  await it.ready;
  assert.deepEqual([it.look.value, it.lookField.hidden, it.says().textContent], ["", false, ""]);
  const empty = dialog(one, () => ({ ok: true, json: async () => result }));
  await empty.ready;
  assert.equal(empty.lookField.hidden, true);
  await empty.submit();
  assert.equal(empty.asked[0][0], "/api/replay/at-once");
});

test("a look that fails sends nothing, and Stop lets the run say what went", async () => {
  const why = "Not sent: the owner's GET answers 401.";
  const failed = dialog(one, () => ({ ok: true, json: async () => ({ says: why, look: { verdict: "not_sent", sent: [{ request: "l1", status: 401 }] } }) }), { looks: [wallet], others: [] });
  await failed.ready;
  await failed.submit();
  assert.equal(failed.says().textContent, why);
  assert.ok(failed.says().classes.has("recon-warning"));
  assert.ok(failed.button("Look 1 · 401") && !failed.button("Send").disabled);

  let done;
  const it = dialog(one, () => new Promise((answer) => { done = answer; }), { looks: [wallet], others: [] });
  it.stopped = () => done({ ok: true, json: async () => ({ says: "Not sent: it was stopped.", look: { verdict: "not_sent", sent: [] } }) });
  await it.ready;
  await it.submit();
  assert.equal(it.says().textContent, "0 of at most 23 requests");
  assert.equal(Node.focused?.textContent, "Stop", "what had the focus is off, and Stop is what is left to press");
  it.button("Stop").listeners.click();
  await settle();
  assert.deepEqual([it.runs, it.closes, it.signal.aborted], [["POST /api/access/runs/run-1"], 0, false]);
  assert.equal(it.says().textContent, "Not sent: it was stopped.");
  it.button("Close").listeners.click();
  assert.equal(it.closes, 1);
});

// What is off has no focus, and the keyboard was in no field after the answer.
test("Return in the number sends again and again", async () => {
  const it = dialog(one, () => {
    Node.focused = null;
    return { ok: true, json: async () => result };
  });
  for (let sent = 1; sent < 3; sent++) {
    assert.equal(Node.focused, it.times);
    await it.submit();
    assert.equal(it.asked.length, sent);
  }
  assert.equal(Node.focused, it.times);
  assert.ok(it.button("Close"));
});

test("each tab of a group goes once, and Stop leaves the window with what came by then", async () => {
  let done;
  const it = dialog({ requests: Array(3).fill(one.requests[0]), summary: "The 3 tabs" }, () => new Promise((answer) => { done = answer; }));
  it.stopped = () => done({ ok: true, json: async () => ({ asked: 3, together: 3, answered_early: 0, over: ["HTTP/1.1"], stopped: 1, answers: [{ status: 200, count: 2, transaction_ids: ["r1", "r2"] }] }) });
  assert.equal(it.times, undefined);
  await it.submit();
  assert.equal(it.asked[0][1].copies, 1);
  assert.equal(it.says().textContent, "0 of at most 3 requests");
  assert.equal(it.says()["aria-busy"], "true", "by this the window keeps a click beside it, and Escape is its Stop");
  assert.equal(it.button("Send").disabled, true);
  await it.submit();
  assert.equal(it.asked.length, 1);
  it.button("Stop").listeners.click();
  await settle();
  assert.deepEqual([it.runs, it.closes, it.signal.aborted], [["POST /api/access/runs/run-1"], 0, false]);
  assert.equal(it.says().textContent, "3 sent at the same moment over HTTP/1.1. It was stopped before 1 was answered.");
  assert.equal(it.says()["aria-busy"], "false");
  it.button("2 × 200").listeners.click();
  assert.deepEqual([it.opened, it.closes], [["r1"], 0]);
});

test("a page that goes away ends the send", async () => {
  const it = dialog(one, (signal) => new Promise((_, failed) => {
    signal.addEventListener("abort", () => failed(new Error("aborted")));
  }));
  await it.submit();
  it.away();
  await settle();
  assert.equal(it.signal.aborted, true);
  assert.equal(it.says().textContent, "0 of at most 20 requests", "nobody reads a result");
});

test("a click beside the window of a check that runs does not reach what closes it", () => {
  const { backdrop, body } = frame({ createElement: (tag) => new Node(tag) }, "Check inputs");
  let busy = null, held = 0;
  body.querySelector = (selector) => (selector === '[aria-busy="true"]' ? busy : assert.fail(selector));
  const press = (target) => backdrop.listeners.click?.({ target, stopImmediatePropagation() { held += 1; } });
  press(backdrop);
  assert.equal(held, 0);
  busy = {};
  press(body);
  assert.equal(held, 0, "a click in it goes where it went");
  press(backdrop);
  assert.equal(held, 1, "what it had found was lost");
});

test("the first Escape of a check that runs is its Stop, and the next one closes", () => {
  const { backdrop, body, footer } = frame({ createElement: (tag) => new Node(tag) }, "Check inputs");
  assert.equal(backdrop.tabIndex, -1, "a click on its text gave the focus to the page, which heard Escape instead");
  const runs = { textContent: "12 of at most 40 requests" };
  let busy = null, stops = 0;
  body.querySelector = () => busy;
  footer.append({ textContent: "Stop", click() { stops += 1; runs.textContent = "Stopping…"; } }, { textContent: "Check" });
  // Whether the page still hears of it, which closes the window.
  const press = (key, more = {}) => {
    const event = { key, defaultPrevented: false, preventDefault() { event.defaultPrevented = true; }, ...more };
    backdrop.listeners.keydown?.(event);
    return !event.defaultPrevented;
  };
  assert.equal(press("Escape"), true, "nothing runs yet");
  busy = runs;
  assert.equal(press("Tab"), true);
  assert.equal(press("Escape", { isComposing: true }), true);
  assert.equal(stops, 0);
  assert.equal(press("Escape"), false);
  assert.equal(stops, 1, "what it had found was lost");
  assert.equal(press("Escape"), true, "a server that says nothing would keep the window open");
  assert.equal(stops, 1);
});

test("what the server refuses is said, and can be sent again", async () => {
  const it = dialog(one, () => ({ ok: false, text: async () => "This request has no host." }));
  await it.submit();
  assert.equal(it.says().textContent, "This request has no host.");
  assert.ok(it.says().classes.has("recon-warning"));
  assert.equal(it.button("Send").disabled, false);
});

test("a line follows a run by an id of its own, and leaves nothing behind", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const turn = () => new Promise((resolve) => setImmediate(resolve));
  const follow = () => {
    const it = { looks: [], said: { ok: true, sent: 7 }, line: new Node("p") };
    it.line.setAttribute = (name, value) => { it[name] = value; };
    const app = {
      newId: () => `run-${follow.ids += 1}`,
      request: (to, { method, headers }) => {
        if (headers) {
          it.id = headers["x-sniper-run"];
          return new Promise((done, failed) => Object.assign(it, { done, failed }));
        }
        it.looks.push(`${method} ${to}`);
        return Promise.resolve({ ok: it.said.ok, json: async () => it.said });
      },
    };
    it.run = ask(app, { path: "/api/access/inputs", body: {}, says: it.line, planned: 236 });
    return it;
  };
  follow.ids = 0;
  const [one, other] = [follow(), follow()];
  assert.equal(one.line.textContent, "0 of at most 236 requests");
  // A screen reader would read out each number.
  assert.equal(one["aria-busy"], "true");
  one.said.sent = 42;
  t.mock.timers.tick(500);
  await turn();
  assert.deepEqual([one.looks, other.looks], [["GET /api/access/runs/run-1"], ["GET /api/access/runs/run-2"]]);
  assert.deepEqual([one, other].map((it) => it.line.textContent), ["42 of at most 236 requests", "7 of at most 236 requests"]);
  one.said.waits = true;
  t.mock.timers.tick(500);
  await turn();
  assert.equal(one.line.textContent, "Waiting for callbacks");

  // Sniper does not know the run yet, so Stop is said until the answer comes.
  one.said = { ok: false };
  one.run.stop();
  await turn();
  t.mock.timers.tick(500);
  await turn();
  assert.equal(one.line.textContent, "Stopping…");
  assert.deepEqual(one.looks.slice(2), ["POST /api/access/runs/run-1", "POST /api/access/runs/run-1"]);
  one.done("answer");
  assert.equal(await one.run.answer, "answer");
  one.line.textContent = "Nothing reacted.";
  assert.equal(one["aria-busy"], "false");
  other.failed(new Error("aborted"));
  await assert.rejects(other.run.answer, /aborted/);
  const looks = [one.looks.length, other.looks.length];
  t.mock.timers.tick(5_000);
  await turn();
  assert.deepEqual([one.looks.length, other.looks.length], looks);
  assert.equal(one.line.textContent, "Nothing reacted.");
});

test("Replay gives the requests of its tabs, each with its target and version", () => {
  const opened = [], toasts = [], reported = [];
  const field = (value) => ({ value, reportValidity() { reported.push(this.value); } });
  const { sendReplayTabsAtOnce, els } = loadFunctions(["sendReplayTabsAtOnce", "replayTabSend", "replaySendLine", "replayDialogHost"], {
    askForFinding() {},
    SniperAtOnce: { MOST: 50, open: (app, what) => opened.push(what) }, document: {}, currentSessionId() {}, generateUuid() {}, jumpToTransaction() {},
    createDefaultEditableRequest: () => ({}),
    parseEditableRawRequest: (text) => ({ scheme: "https", host: "shop.example.com", method: "GET", path: text, preview_truncated: text === "/cut" }),
    getRepeaterTargetConfig: (tab) => tab.target, replayTargetOverridePayload: (_tab, _request, target) => target || null,
    replayEffectiveHttpVersion: (_request, _text, mode) => mode, joinAuthority: (host, port) => `${host}:${port}`,
    showToast: (text) => toasts.push(text),
    getActiveReplayTab: () => tabs[1], els: { replayHostInput: field("127.0.0.1"), replayPortInput: field("8080") },
    validateManualRepeaterTargetInput: (host) => ({ valid: !host.includes("/") }), setReplayTargetInputValidity() {},
  });
  const target = { scheme: "http", host: "127.0.0.1", port: "8080" };
  const tabs = [{ requestText: "/a?page=2&view=full", sourceTransactionId: "r1", httpVersionMode: "HTTP/2" }, { requestText: "/b", target }];
  sendReplayTabsAtOnce([tabs[0]]);
  sendReplayTabsAtOnce([tabs[1]]);
  sendReplayTabsAtOnce(tabs, "The 2 tabs");
  assert.deepEqual(opened.map((it) => it.summary), ["GET https://shop.example.com/a", "GET http://127.0.0.1:8080/b", "The 2 tabs"]);
  sendReplayTabsAtOnce([{ requestText: "GET / HTTP/1.1\nHost:a.example.com\nX-A: 1\nX-B:  2\nX-C:\t3\nX-D:\n\nX-E:4" }]);
  assert.deepEqual(plain(opened.pop().requests[0].unspaced), [0, 3, 4], "the headers with no space after the colon");
  const [first, second] = plain(opened[2].requests);
  assert.deepEqual([first.request.path, first.target, first.source_transaction_id, first.http_version], ["/a?page=2&view=full", null, "r1", "HTTP/2"]);
  assert.deepEqual([second.request.path, second.target], ["/b", target]);
  sendReplayTabsAtOnce([{ requestText: "/cut" }]);
  sendReplayTabsAtOnce(Array(51).fill(tabs[0]));
  assert.equal(opened.length, 3);
  assert.match(toasts[0], /preview-truncated/);
  assert.equal(toasts[1], "No more than 50 requests go out at once.");

  // A target that Replay marks as wrong is not the open tab's yet, which still
  // has the one before it.
  els.replayHostInput.value = "https://staging.example.com/api";
  sendReplayTabsAtOnce([tabs[1]]);
  sendReplayTabsAtOnce(tabs, "The 2 tabs");
  assert.deepEqual([opened.length, reported.length], [3, 4]);
  sendReplayTabsAtOnce([tabs[0]]);
  assert.equal(opened.length, 4, "the fields are the open tab's");
});

test("the page has the script and the button, and what was captured is written as text", () => {
  const html = read("../web/index.html");
  assert.ok(html.indexOf('src="/at-once.js"') > 0 && html.indexOf('src="/at-once.js"') < html.indexOf('src="/app.js"'));
  assert.match(html, /id="replaySendMenuButton"[^>]*aria-haspopup="menu"/);
  assert.doesNotMatch(read("../web/at-once.js"), /innerHTML|insertAdjacentHTML/);
});
