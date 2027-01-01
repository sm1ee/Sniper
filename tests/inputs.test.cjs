const test = require("node:test");
const assert = require("node:assert/strict");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
require("../web/at-once.js");
const { guess, guesses, namesLine, open, sendsLine, valuesLine } = require("../web/inputs.js");

const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

const plan = {
  number: 7, method: "GET", host: "http://shop.example.com", path: "/search?q=shoe&sort=price&page=2",
  values: ["q", "sort", "page"], left_out: 0, can_change: false, usual: 25, planned: 51,
};
const result = {
  ...plan, says: "1 of 3 values reacted. 1 value unclear: its answers do not agree.", checked: 3, sent: 31,
  values: [
    { name: "sort", came: "reacts", says: "sort reacts to a quote: ' gives 500, '' gives 200", finding: "f1", request: "r9", number: 9 },
    { name: "page", came: "unclear", says: "its answers do not agree" },
    { name: "q", came: "nothing" },
  ],
};

test("it says which values go out and how often", () => {
  assert.equal(valuesLine(plan), "GET /search: q, sort, page");
  assert.equal(valuesLine({ ...plan, left_out: 4 }), "GET /search: q, sort, page. 4 more are left out");
  assert.equal(sendsLine(plan), "About 25 requests, at most 51, one after the other.");
});

// As much of a page as the dialog asks for.
class Node {
  constructor(tag) { Object.assign(this, { tag, children: [], listeners: {}, classes: new Set(), textContent: "" }); }
  get classList() { return { toggle: (name, on) => this.classes[on ? "add" : "delete"](name) }; }
  // As in a page, a new text puts away what stood in the line.
  get textContent() { return this.text; }
  set textContent(text) { [this.text, this.children] = [text, []]; }
  append(...nodes) { this.children.push(...nodes); }
  // What leaves the page loses the focus, also when it comes back at once.
  replaceChildren(...nodes) {
    if (this.children.includes(Node.focused)) Node.focused = null;
    this.children = nodes;
  }
  setAttribute(name, value) { (this.attributes ||= {})[name] = value; }
  addEventListener(kind, run) { this.listeners[kind] = run; }
  focus() { Node.focused = this; }
  all(tag) { return this.children.flatMap((child) => [...(child.tag === tag ? [child] : []), ...child.all(tag)]); }
}

async function dialog(answer, preview = () => plan, show = open) {
  const it = { asked: [], opened: [], runs: [], ids: 0, closes: 0 };
  show({
    document: { createElement: (tag) => new Node(tag) },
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
    openRow: (id) => it.opened.push(["row", id]),
    openFinding: (id) => it.opened.push(["finding", id]),
    leave: (go) => {
      it.left = (it.left || 0) + 1;
      go();
    },
  }, "r7");
  await settle();
  it.buttons = () => it.page.all("button").map((button) => button.textContent);
  it.button = (label) => it.page.all("button").find((button) => button.textContent === label);
  it.lines = () => it.page.all("p").map((line) => line.textContent).filter(Boolean);
  it.submit = async () => { it.page.all("form")[0].listeners.submit({ preventDefault() {} }); await settle(); };
  return it;
}

test("it says as whom it goes out", async () => {
  const it = await dialog(() => result, () => ({ ...plan, sign_in: "ada" }));
  assert.equal(it.lines()[1], "About 25 requests, at most 51, one after the other, as ada.");
});

test("it counts first, sends once, and a line opens its finding", async () => {
  const it = await dialog(() => result);
  assert.deepEqual(it.lines(), ["GET /search: q, sort, page", "About 25 requests, at most 51, one after the other."]);
  assert.deepEqual(it.asked, [["/api/access/inputs", { session_id: "s1", request: "r7", preview: true }]]);
  assert.equal(Node.focused, it.button("Check"));
  await it.submit();
  assert.deepEqual(it.asked[1], ["/api/access/inputs", { session_id: "s1", request: "r7", can_change: false }]);
  assert.deepEqual(it.lines(), ["GET /search: q, sort, page", result.says, "page: its answers do not agree"]);
  assert.deepEqual(it.buttons(), [result.values[0].says, "Check again", "Close"]);
  it.button(result.values[0].says).listeners.click();
  assert.deepEqual([it.opened, it.closes], [[["finding", "f1"]], 0]);
});

test("after its end the same check starts again in the same window", async () => {
  let answer = result;
  const it = await dialog(() => answer);
  await it.submit();
  assert.equal(Node.focused, it.button("Close"));
  answer = { ...plan, says: "Nothing reacted.", values: [], finding: null };
  const again = it.submit();
  // What the last one found is not told of this one.
  assert.deepEqual(it.lines().slice(1), ["0 of at most 51 requests"]);
  assert.equal(it.page.all("div").find((node) => node.classes.size === 0 && node.className.includes("around-ways")).hidden, true);
  assert.deepEqual([it.button("Check").disabled, !!it.button("Stop")], [true, true]);
  await again;
  assert.deepEqual(it.asked[2], it.asked[1]);
  assert.equal(it.lines()[1], "Nothing reacted.");
  assert.equal(it.closes, 0);
});

test("it says where an address goes, or that none does, also beside the result", async () => {
  const addresses = "url: not tried with an address, as OAST is off in Capture ▸ Settings";
  const it = await dialog(() => ({ ...plan, addresses, says: "Nothing reacted.", values: [] }), () => ({ ...plan, addresses }));
  assert.equal(it.lines()[1], addresses);
  await it.submit();
  assert.deepEqual(it.lines(), ["GET /search: q, sort, page", addresses, "Nothing reacted."]);
});

test("it says what else is tried in which values, a line for each", async () => {
  const tries = ["file: also as a path, up to /etc/passwd or win.ini"], addresses = "url: also with an address";
  const it = await dialog(() => ({ ...plan, tries, says: "Nothing reacted.", values: [] }), () => ({ ...plan, tries, addresses }));
  assert.deepEqual(it.lines().slice(1, 3), [...tries, addresses]);
});

test("what is unclear for one reason is said once", async () => {
  const why = "the page changes by itself";
  const values = plan.values.map((name) => ({ name, came: "unclear", says: why }));
  const it = await dialog(() => ({ ...plan, says: `3 values unclear: ${why}.`, values }));
  await it.submit();
  assert.deepEqual(it.lines(), ["GET /search: q, sort, page", `3 values unclear: ${why}.`]);
  // Which one it is, where the check did not come to the others.
  const cut = await dialog(() => ({ ...plan, says: `Stopped after 14 requests. 1 value unclear: ${why}.`, values: values.slice(0, 1) }));
  await cut.submit();
  assert.equal(cut.lines()[2], `q: ${why}`);
});

test("a request that can change data says so, and no key sends it at once", async () => {
  Node.focused = null;
  const it = await dialog(() => ({ ...plan, says: "Nothing reacted.", values: [] }), () => ({ ...plan, method: "POST", can_change: true }));
  // After the name of the request and the count, in the words of Check change.
  assert.deepEqual(it.lines(), ["POST /search: q, sort, page", "About 25 requests, at most 51, one after the other."]);
  const warning = () => it.page.all("p").flatMap((line) => line.all("span")).map((part) => [part.className, part.textContent]);
  assert.deepEqual(warning(), [["recon-warning", " This can change data."]]);
  assert.equal(Node.focused, it.button("Cancel"));
  await it.submit();
  assert.equal(it.asked[1][1].can_change, true);
  assert.deepEqual(warning(), []);
  assert.deepEqual(it.buttons(), ["Check again", "Close"]);
});

// A redirect that came once: whoever wants to know more looks at its row.
test("an unclear value that showed something once leads to its row", async () => {
  const once = { name: "next", came: "unclear", says: "https://k1.example.com/ sent a browser to https://k1.example.com/ once: its answers do not agree", request: "r9", number: 9 };
  const line = `next: ${once.says}`;
  // The line above says the same where it is the only value, and leads nowhere.
  for (const values of [[once], [once, result.values[1]]]) {
    const it = await dialog(() => ({ ...plan, values, says: `1 value unclear: ${once.says}.` }), () => ({ ...plan, values: values.map(({ name }) => name) }));
    await it.submit();
    assert.deepEqual(it.buttons(), [line, "Check again", "Close"]);
    assert.equal(it.lines().includes("page: its answers do not agree"), values.length > 1);
    assert.equal(it.button(line).title, "Open in HTTP");
    it.button(line).listeners.click();
    assert.deepEqual([it.opened, it.closes], [[["row", "r9"]], 0]);
  }
});

test("a request with a password says how often it goes out, and no key sends it at once", async () => {
  const says = "This request has a password (pin).", tries = [says, "Not tried: pin."];
  for (const show of [open, guess]) {
    Node.focused = null;
    const it = await dialog(() => ({ ...plan, says: "Nothing reacted.", values: [] }), (asked) => ({ ...plan, in: asked.in, names: 9, tries, can_lock: true }), show);
    const warnings = it.page.all("p").filter((line) => line.className === "recon-warning");
    assert.deepEqual([it.lines()[1], ...warnings.map((line) => line.textContent)], [says, says]);
    assert.equal(Node.focused, it.button("Cancel"));
    await it.submit();
    assert.equal(it.asked[1][1].can_lock, true);
  }
});

test("closing the window ends it, and an error is said", async () => {
  const refused = await dialog(() => result, () => ({ ok: false, text: async () => "shop.example.com is outside Scope." }));
  assert.deepEqual(refused.lines(), ["shop.example.com is outside Scope."]);
  assert.equal(refused.button("Check").disabled, true);
  await refused.submit();
  assert.equal(refused.asked.length, 1);

  const it = await dialog((_asked, signal) => new Promise((_, failed) => {
    signal.addEventListener("abort", () => failed(new Error("aborted")));
  }));
  await it.submit();
  assert.equal(it.lines()[1], "0 of at most 51 requests");
  it.close();
  await settle();
  assert.deepEqual([it.signal.aborted, it.runs], [true, []]);
});

test("Stop asks for what was found by then, and the window shows it", async () => {
  let found;
  const it = await dialog(() => new Promise((done) => { found = done; }));
  const says = "Stopped after 43 requests. 1 value unclear: the check ended before it was sure.";
  it.stopped = () => found({ ...result, says });
  await it.submit();
  assert.equal(Node.focused?.textContent, "Stop", "what had the focus is off, and Stop is what is left to press");
  it.button("Stop").listeners.click();
  assert.equal(it.lines()[1], "Stopping…");
  await settle();
  assert.deepEqual(it.runs, [["POST", `/api/access/runs/${it.run}`]]);
  assert.deepEqual([it.signal.aborted, it.closes, it.lines()[1]], [false, 0, says]);
  assert.deepEqual(it.buttons(), [result.values[0].says, "Check again", "Close"]);
  it.button("Close").listeners.click();
  assert.equal(it.closes, 1);
});

const names = (asked) => ({
  number: 7, method: "GET", host: "http://shop.example.com", path: "/search?q=shoe", in: asked.in,
  names: asked.in === "query" ? 1462 : 105, of_the_session: asked.in === "query" ? 12 : 0, usual: 11, planned: 212,
});

test("names go to the place that is chosen, and each opens its row", async () => {
  assert.equal(namesLine(names({ in: "query" })), "GET /search: 1,462 names, 12 of them from this session");
  const says = "2 names found. 1 name unclear: the page does not keep still.";
  const values = [
    { name: "X-Debug", came: "changes", says: "X-Debug changes the answer", request: "r9", number: 9 },
    { name: "X-Lang", came: "comes_back", says: "X-Lang comes back in the page", request: "r8", number: 8 },
  ];
  const it = await dialog((asked) => ({ ...names(asked), says, finding: "f1", values }), names, guess);
  const asks = { session_id: "s1", request: "r7" };
  assert.deepEqual(it.asked, [["/api/access/params", { ...asks, in: "query", preview: true }]]);
  assert.equal(Node.focused, it.button("Guess"));
  const [query, headers] = it.page.all("input");
  assert.deepEqual([query.checked, headers.checked], [true, false]);
  const parts = it.page.all("form")[0].children[1].children;
  assert.deepEqual([parts[0].textContent, parts[1].all("input")], [it.lines()[0], [query, headers]]);
  headers.listeners.change();
  assert.equal(it.button("Guess").disabled, true);
  assert.equal(Node.focused, headers);
  await settle();
  assert.deepEqual(it.lines(), ["GET /search: 105 headers", "About 11 requests, at most 212, one after the other."]);
  await it.submit();
  assert.deepEqual(it.asked[2], ["/api/access/params", { ...asks, in: "headers" }]);
  assert.deepEqual([query.disabled, headers.disabled], [false, false]);
  assert.deepEqual(it.lines(), ["GET /search: 105 headers", says]);
  // Close on the left and what follows on the right, as in the other windows.
  assert.deepEqual(it.buttons(), [...values.map((it) => it.says), "Guess again", "Close", "Open in Findings"]);
  // Check inputs takes no header.
  assert.equal(it.button("Check inputs"), undefined);
  assert.equal(it.button("Open in Findings").className, "primary-action");
  assert.equal(Node.focused, it.button("Close"));
  it.button("X-Debug changes the answer").listeners.click();
  it.button("Open in Findings").listeners.click();
  assert.deepEqual(it.opened, [["row", "r9"], ["finding", "f1"]]);
  // The other place is another check: it is counted, and starts with its name.
  query.listeners.change();
  assert.deepEqual(it.page.all("form")[0].children[2].children.map((node) => node.textContent), ["Close", "Guess"]);
  await settle();
  assert.equal(it.lines()[1], "About 11 requests, at most 212, one after the other.");
  await it.submit();
  assert.deepEqual(it.asked.at(-1), ["/api/access/params", { ...asks, in: "query" }]);
});

test("the count of a place that is no longer chosen is not shown", async () => {
  const late = [];
  const slow = (asked) => new Promise((done) => late.push(() => done(names(asked))));
  const it = await dialog(() => null, slow, guess);
  it.page.all("input")[1].listeners.change();
  await settle();
  late[1]();
  await settle();
  late[0]();
  await settle();
  assert.equal(it.lines()[0], "GET /search: 105 headers");
  assert.equal(it.button("Guess").disabled, false);
});

test("a name of the query that was found goes on to Check inputs with its row", async () => {
  const values = [
    { name: "debug", came: "comes_back", says: "debug comes back in the page", request: "r9", number: 9 },
    { name: "lang", came: "changes", says: "lang changes the answer, and the cache gives that page to others", request: "r8", number: 8, finding: "f2" },
    { name: "mode", came: "unclear", says: "its answers do not agree" },
  ];
  const it = await dialog((asked) => ({ ...names(asked), says: "2 names found.", finding: "f1", values }), (asked) => (asked.in ? names(asked) : plan), guess);
  await it.submit();
  assert.deepEqual(it.buttons(), [values[0].says, "Check inputs", values[1].says, "Check inputs", "Guess again", "Close", "Open in Findings"]);
  const [first] = it.page.all("button").filter((button) => button.textContent === "Check inputs");
  assert.equal(first.attributes["aria-label"], "Check inputs of the request with debug");
  first.listeners.click();
  await settle();
  // The names stay behind the way back until that check starts.
  assert.deepEqual([it.closes, it.left], [0, 1]);
  assert.deepEqual(it.asked.at(-1), ["/api/access/inputs", { session_id: "s1", request: "r9", preview: true }]);
  assert.deepEqual(it.opened, []);
});

test("only a GET or HEAD is guessed at", () => {
  assert.deepEqual(["GET", "HEAD", "POST"].map((method) => guesses({ method })), [true, true, false]);
  assert.equal(guesses(null), false);
});

function findings(listed, { shown = listed, hidden = [] } = {}) {
  const calls = [];
  const filter = (value) => ({ value });
  const els = { findingsFilterSeverity: filter("high"), findingsFilterCategory: filter(""), findingsFilterSearch: filter("jwt") };
  const context = {
    calls, els, selectedFindingId: null, findingsData: listed, state: { _findingsEntries: shown, _hiddenFindings: null },
    currentSessionId: () => "s1",
    openAgentScreen: (name) => calls.push(name),
    loadFindings: async () => {},
    showHiddenFindings: async (on) => {
      calls.push(on ? "hidden" : "others");
      context.state._hiddenFindings = on ? hidden : null;
      context.state._findingsEntries = on ? hidden : shown;
    },
    renderFindings: () => calls.push("render"),
    updateFindingsSelection: (id) => calls.push(`select ${id}`),
    loadFindingDetail: (id) => calls.push(`read ${id}`),
  };
  return loadFunctions(["openFinding"], context);
}

test("a finding opens, also where a filter leaves it out", async () => {
  const there = findings([{ id: "f1" }]);
  await there.openFinding("f1");
  assert.deepEqual([...there.calls], ["findings", "render", "select f1", "read f1"]);
  assert.equal(there.els.findingsFilterSeverity.value, "high");
  const filtered = findings([{ id: "f1" }], { shown: [] });
  await filtered.openFinding("f1");
  assert.deepEqual([filtered.els.findingsFilterSeverity.value, filtered.els.findingsFilterSearch.value], ["", ""]);
  assert.equal(filtered.calls.at(-1), "read f1");
});

// Check inputs found again what the person had hidden: its line closed the
// dialog and led to a list without it.
test("a hidden finding opens under Hidden, and one that is not there leaves the others on screen", async () => {
  const hidden = findings([{ id: "f2" }], { hidden: [{ id: "f1" }] });
  await hidden.openFinding("f1");
  assert.deepEqual([...hidden.calls], ["findings", "hidden", "render", "select f1", "read f1"]);
  const gone = findings([{ id: "f2" }]);
  await gone.openFinding("f1");
  assert.deepEqual([...gone.calls].slice(0, 4), ["findings", "hidden", "others", "render"]);
});
