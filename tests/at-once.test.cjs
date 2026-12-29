const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
const { answerLabel, ask, open, resultLine } = require("../web/at-once.js");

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
  assert.equal(answerLabel({ count: 18, status: 200 }), "18 × 200");
  assert.equal(answerLabel({ count: 2, status: null }), "2 × no answer");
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
  select() {}
  all(tag) { return this.children.flatMap((child) => [...(child.tag === tag ? [child] : []), ...child.all(tag)]); }
}

function dialog(what, answer) {
  const it = { asked: [], opened: [], closes: 0 };
  open({
    document: { createElement: (tag) => new Node(tag), get activeElement() { return Node.focused; } },
    sessionId: () => "s1",
    request: async (path, { body, signal }) => {
      it.asked.push([path, JSON.parse(body)]);
      it.signal = signal;
      return answer(signal);
    },
    openDialog: (backdrop, onClose) => {
      it.page = backdrop;
      return () => { it.closes += 1; onClose(); };
    },
    openRow: (id) => it.opened.push(id),
  }, what);
  [it.times] = it.page.all("input");
  it.button = (label) => it.page.all("button").find((button) => button.textContent === label);
  it.says = () => it.page.all("p")[1];
  it.submit = async () => { it.page.all("form")[0].listeners.submit({ preventDefault() {} }); await settle(); };
  return it;
}

const one = { requests: [{ request: { method: "POST" } }], summary: "POST http://shop.example.com/redeem" };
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
  assert.deepEqual([it.opened, it.closes], [["r1"], 1]);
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

test("each tab of a group goes once, and closing the dialog ends the send", async () => {
  const it = dialog({ requests: [{}, {}, {}], summary: "The 3 tabs" }, (signal) => new Promise((_, failed) => {
    signal.addEventListener("abort", () => failed(new Error("aborted")));
  }));
  assert.equal(it.times, undefined);
  await it.submit();
  assert.equal(it.asked[0][1].copies, 1);
  assert.equal(it.says().textContent, "Sending…");
  assert.equal(it.button("Send").disabled, true);
  await it.submit();
  assert.equal(it.asked.length, 1);
  it.button("Stop").listeners.click();
  await settle();
  assert.equal(it.signal.aborted, true);
  assert.equal(it.says().textContent, "Sending…");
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
  const tabs = [{ requestText: "/a", sourceTransactionId: "r1", httpVersionMode: "HTTP/2" }, { requestText: "/b", target }];
  sendReplayTabsAtOnce([tabs[0]]);
  sendReplayTabsAtOnce([tabs[1]]);
  sendReplayTabsAtOnce(tabs, "The 2 tabs");
  assert.deepEqual(opened.map((it) => it.summary), ["GET https://shop.example.com/a", "GET http://127.0.0.1:8080/b", "The 2 tabs"]);
  sendReplayTabsAtOnce([{ requestText: "GET / HTTP/1.1\nHost:a.example.com\nX-A: 1\nX-B:  2\nX-C:\t3\nX-D:\n\nX-E:4" }]);
  assert.deepEqual(plain(opened.pop().requests[0].unspaced), [0, 3, 4], "the headers with no space after the colon");
  const [first, second] = plain(opened[2].requests);
  assert.deepEqual([first.request.path, first.target, first.source_transaction_id, first.http_version], ["/a", null, "r1", "HTTP/2"]);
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
