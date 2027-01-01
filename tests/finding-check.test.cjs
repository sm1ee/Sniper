// The line in a finding's detail that says what came of sending it again, the
// two responses behind it, and Retest. What is sent and how it is judged is
// tested in tests/finding_recheck.rs.
const assert = require("node:assert/strict");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");
const css = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/styles.css"), "utf8");

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

function element() {
  const classes = new Set();
  return {
    hidden: false, disabled: false, textContent: "", title: "", placeholder: "", dataset: {}, attributes: {}, listeners: {},
    classList: {
      add: (name) => classes.add(name), remove: (name) => classes.delete(name), contains: (name) => classes.has(name),
      toggle: (name, on) => (on ? classes.add(name) : classes.delete(name)),
    },
    setAttribute(name, value) { this.attributes[name] = value; },
    removeAttribute(name) { delete this.attributes[name]; },
    addEventListener(name, run) { this.listeners[name] = run; },
  };
}

const answered = (id, method = "GET") => ({
  id, method, host: "shop.example.com", path: `/orders/${id}`, status: 200, response: { headers: [], body_preview: `order ${id}` },
});

function fixture({ check, steps, method } = {}) {
  const finding = { id: "finding", record_id: "attack", title: "The order of another user", ...(check && { check }), ...(steps && { steps }) };
  const record = answered("attack", method);
  const pane = () => {
    const title = element(), input = element(), label = element();
    input.parentElement = label;
    input.closest = () => ({ querySelector: () => title });
    return { title, input };
  };
  const panes = { left: pane(), right: pane() };
  const line = element();
  line.button = element();
  line.querySelector = () => line.button;
  line.parentElement = element();
  const els = {
    findingsDetailTitle: element(), findingsDetailDesc: element(), findingsDetailJump: element(), findingsDetailRetest: element(), findingsDetailCheck: line,
    findingsReqSearchInput: panes.left.input, findingsResSearchInput: panes.right.input,
    findingsReqCM: {}, findingsResCM: {}, findingsReqSearchMeta: {}, findingsResSearchMeta: {},
  };
  const state = { activeTool: "proxy", activeProxyTab: "findings" };
  const f = { els, state, panes, finding, record, session: "session-a", sent: [], texts: {}, asked: null, shown: [], failed: [] };
  // What the server says to a call, by the start of its path.
  f.answers = { "/api/transactions/": (url) => answered(url.split("/")[3].split("?")[0]) };
  const c = loadFunctions([
    "showFindingCheck", "showFindingText", "renderFindingDescription", "severityLabel", "findingCategoryName", "escapeHtml", "findingNote", "compareFindingCheck", "retestFinding", "sendFindingAgain", "refreshOpenFinding", "takeFindingCheck", "showFindingSending", "requestsOf",
    "runFindingAction", "setFindingDetailActionsEnabled", "withButtonProgress", "requireOkResponse", "readApiErrorMessage",
    "formatStructuredApiErrorMessage", "handleFindingActionError", "updateFindingsCodePaneCM",
  ], {
    els, state, workspaceStateGeneration: 0, findingsDetailGeneration: 0, findingActionPending: null,
    selectedFindingId: "finding", BUTTON_PROGRESS_DELAY_MS: 180, setTimeout, clearTimeout,
    console: { error() {} },
    document: { getElementById: (id) => els[id] || null },
    currentSessionId: () => f.session,
    formatRowTime: () => "Dec 24, 07:12",
    sessionQueryPath: (path) => `${path}?session_id=${f.session}`,
    sessionWritePath: (path) => `${path}${path.includes("?") ? "&" : "?"}session_id=${f.session}`,
    transactionPath: (id) => `/api/transactions/${id}?session_id=${f.session}`,
    async fetch(url, options) {
      f.sent.push(`${options?.method || "GET"} ${url}`);
      const answer = Object.entries(f.answers).find(([start]) => url.startsWith(start))[1];
      const said = await (typeof answer === "function" ? answer(url) : answer);
      return said.refused
        ? { ok: false, status: said.status || 409, headers: new Map([["content-type", "text/plain"], ["x-sniper-steps", said.listed]]), text: async () => said.refused }
        : { ok: true, headers: new Map(), json: async () => said };
    },
    async compareResponses(before, after) { f.asked = [before.id, after.id]; return { changes: ["one"], note: f.note }; },
    updateCodePaneCM(key, _container, text, { owner }) { f.texts[key] = text; f.owner = owner; return { lineCount: 8, matchCount: 0 }; },
    getCMView: () => null, findingEvidenceRanges: () => [],
    buildSearchMeta: (lines) => `${lines} lines`,
    buildFindingsRawMessage: (it, side) => `${side} of ${it.id}`,
    FINDING_CATEGORY_NAMES: new Map(), loadFindingDetail(id) { f.read = id; },
    openAgentScreen(name, id) { f.opened = [name, id]; },
    markFindingChanges(changes, it) { f.marked = [changes, it.id]; },
    showFindingDetail(it, its) { f.shown.push(it); c.setFindingDetailActionsEnabled(true); c.showFindingCheck(it, its); },
    goOnHere(from) { f.goesOn = from; },
    showConfirmDialog(message, confirm, options) { f.dialog = { message, confirm, ...options, from: f.goesOn }; },
    showToast(message) { f.failed.push(message); },
  });
  c.showFindingCheck(finding, record);
  // As a click does, or the keyboard.
  f.press = () => c.withButtonProgress(els.findingsDetailRetest, c.retestFinding);
  return Object.assign(f, { c, line });
}

const check = (last) => ({ control_id: "control", shows: [{ status: 200 }], ...(last && { last }) });
const reproduced = { at: "2026-12-24T07:12:00Z", result: "still_there", says: "Reproduced 3 of 3", attack_id: "sent-attack", control_id: "sent-control" };

test("a finding that cannot be checked has no line and no Retest", () => {
  const f = fixture();
  assert.equal(f.line.hidden, true);
  assert.equal(f.els.findingsDetailRetest.hidden, true);
});

// By a rule with `:has(…:empty)` WebKit left it out for good once a detail was closed.
test("the line is there again after the detail was closed", () => {
  const f = fixture();
  const row = f.line.parentElement;
  assert.equal(row.hidden, true, "it says nothing");
  f.c.showFindingCheck({ ...f.finding, detail: "Any id is served." }, f.record);
  assert.equal(row.hidden, false);
  f.c.showFindingCheck(null, null);
  assert.equal(row.hidden, true);
  f.c.showFindingCheck({ ...f.finding, also_at: ["api.example.com"] }, f.record);
  assert.equal(row.hidden, false);
  f.c.showFindingCheck({ ...f.finding, check: check() }, f.record);
  assert.equal(row.hidden, false);
  assert.doesNotMatch(css, /findings-detail-line:has\([^{]*:empty/);
  assert.match(css, /\.findings-detail-line\[hidden\][^{]*\{ display: none; \}/);
});

test("the line says what came of it, as whom, and when", () => {
  for (const [last, says] of [
    [null, "Not checked"],
    [reproduced, "Reproduced 3 of 3 · Dec 24, 07:12"],
    [{ ...reproduced, says: "Gone (403)", sign_in: "user B" }, "Gone (403) · as user B · Dec 24, 07:12"],
  ]) {
    const f = fixture({ check: check(last) });
    assert.equal(f.line.hidden, false);
    assert.equal(f.els.findingsDetailRetest.hidden, false);
    assert.equal(f.line.button.textContent, says);
    assert.equal(f.line.button.attributes["aria-pressed"], "false");
  }
});

const steps = (more) => ({
  sequence_id: "sequence", sequence: "Checkout", step_id: "pay", shows: [{ text: "bob" }],
  before: [{ step_id: "visit", record_id: "a" }, { step_id: "cart", record_id: "b" }], ...more,
});

test("a finding with steps names its sequence, and a press opens it", async () => {
  for (const [more, says, hasRetest] of [
    [{}, "Not checked · 3 requests of Checkout", true],
    [{ last: { ...reproduced, says: "Still there" } }, "Still there · Dec 24, 07:12 · 3 requests of Checkout", true],
    // Nobody said what shows it.
    [{ shows: undefined }, "3 requests of Checkout", false],
  ]) {
    const f = fixture({ steps: steps(more) });
    assert.deepEqual([f.line.hidden, f.line.parentElement.hidden, f.els.findingsDetailRetest.hidden], [false, false, !hasRetest]);
    assert.deepEqual([f.line.button.textContent, f.line.button.title], [says, "Open the sequence"]);
    assert.equal(f.line.button.attributes["aria-pressed"], undefined);
    await f.c.compareFindingCheck();
    assert.deepEqual([f.opened, f.sent], [["sequence", "sequence"], []]);
  }
});

test("a finding whose sequence was deleted says so in place of Retest", () => {
  for (const [more, read, says, isThere] of [
    [{}, [], "Sequence “Checkout” was deleted", false],
    [{ last: { ...reproduced, says: "Still there" } }, [{ id: "other" }], "Still there · Dec 24, 07:12 · Sequence “Checkout” was deleted", false],
    [{}, [{ id: "sequence", steps: [{ id: "visit" }, { id: "pay" }] }], "Not checked · 3 requests of Checkout", true],
    // The list is on its way, or could not be read.
    [{}, null, "Not checked · 3 requests of Checkout", true],
  ]) {
    const f = fixture({ steps: steps(more) });
    Object.assign(f.state, { sequencesRead: Boolean(read), sequenceDefinitions: read || [] });
    f.c.showFindingCheck(f.finding, f.record);
    assert.equal(f.line.button.textContent, says);
    assert.deepEqual([f.els.findingsDetailRetest.hidden, f.line.button.disabled], [!isThere, !isThere]);
    assert.equal(f.line.button.title, isThere ? "Open the sequence" : "");
  }
  const f = fixture({ steps: steps() });
  Object.assign(f.state, { sequencesRead: true, sequenceDefinitions: [] });
  f.c.showFindingCheck(f.finding, f.record);
  f.c.showFindingCheck({ ...f.finding, steps: undefined, check: check() }, f.record);
  assert.deepEqual([f.els.findingsDetailRetest.hidden, f.line.button.disabled], [false, false], "the next finding has both");
});

test("a finding whose step was removed from its sequence says so, and a press opens the sequence", () => {
  for (const [more, says] of [
    [{}, "Step was removed from sequence “Checkout”"],
    [{ last: { ...reproduced, says: "Still there" } }, "Still there · Dec 24, 07:12 · Step was removed from sequence “Checkout”"],
  ]) {
    const f = fixture({ steps: steps(more) });
    Object.assign(f.state, { sequencesRead: true, sequenceDefinitions: [{ id: "sequence", steps: [{ id: "visit" }] }] });
    f.c.showFindingCheck(f.finding, f.record);
    assert.equal(f.line.button.textContent, says);
    assert.deepEqual([f.els.findingsDetailRetest.hidden, f.line.button.disabled, f.line.button.title], [true, false, "Open the sequence"]);
  }
});

test("Retest of steps asks first where one of them can change something", async () => {
  const f = fixture({ steps: steps() });
  const asks = "POST can change something each time it is sent:\n1. POST https://shop.example.com/visit\n2. GET https://shop.example.com/pay\n";
  const lists = (asks, listed) => ({ refused: `${asks}Confirm that it goes out once more.`, listed, status: 422 });
  f.answers["/api/findings/finding/retest"] = lists(asks, "a1");
  await f.press();
  assert.deepEqual(f.sent, ["POST /api/findings/finding/retest?session_id=session-a"]);
  assert.deepEqual([f.dialog.message, f.failed], [`${asks}\nEach goes out once.`, []]);
  assert.equal(f.els.findingsDetailRetest.disabled, false);
  // WebKit took the focus from it while it was off, and the window gives back what it finds.
  assert.equal(f.dialog.from, f.els.findingsDetailRetest);

  // Somebody saved the sequence while the person read that.
  const now = asks.replace("GET", "DELETE");
  f.answers["/api/findings/finding/retest"] = lists(now, "b2");
  await f.dialog.confirm();
  assert.equal(f.sent[1], "POST /api/findings/finding/retest?once=true&steps=a1&session_id=session-a");
  assert.deepEqual([f.dialog.message, f.failed], [`${now}\nEach goes out once.`, []]);

  f.answers["/api/findings/finding/retest"] = { ...reproduced, says: "Not shown now (403)" };
  await f.dialog.confirm();
  assert.equal(f.sent[2], "POST /api/findings/finding/retest?once=true&steps=b2&session_id=session-a");
  assert.equal(f.line.button.textContent, "Not shown now (403) · Dec 24, 07:12 · 3 requests of Checkout");

  // Any other refusal is said as it is.
  f.answers["/api/findings/finding/retest"] = { refused: "The sequence “Checkout” of this finding is gone." };
  await f.press();
  assert.deepEqual(f.failed, ["The sequence “Checkout” of this finding is gone."]);
});

test("the line names the control, which Retest sends too", () => {
  const f = fixture({ check: { ...check(), control: "GET https://shop.example.com/orders/1001" } });
  assert.equal(f.line.button.title, "Compare with the control, GET https://shop.example.com/orders/1001");
});

test("a press opens the two responses with the changes marked, another the request", async () => {
  const f = fixture({ check: check(reproduced) });
  await f.c.compareFindingCheck();
  assert.deepEqual(f.asked, ["sent-control", "sent-attack"]);
  assert.deepEqual(f.texts, { findingsReq: "response of sent-control", findingsRes: "response of sent-attack" });
  assert.deepEqual(JSON.parse(JSON.stringify(f.marked)), [["one"], "sent-attack"]);
  assert.equal(f.line.button.attributes["aria-pressed"], "true");
  assert.deepEqual([f.panes.left.title.textContent, f.panes.right.title.textContent], ["Control response", "Attack response"]);
  assert.equal(f.panes.left.input.placeholder, "Search control response");
  assert.equal(f.els.findingsReqSearchMeta.innerHTML, "8 lines");
  // The menu of a pane acts on the one it shows.
  assert.equal(f.state._findingCheck.compared.records.map((it) => it.id).join(), "sent-control,sent-attack");
  // The marks go with the text of these two.
  assert.equal(f.owner, "finding-check");
  await f.c.compareFindingCheck();
  assert.equal(f.shown.length, 1);
  assert.equal(f.line.button.attributes["aria-pressed"], "false");
  assert.deepEqual([f.panes.left.title.textContent, f.panes.right.title.textContent], ["Request", "Response"]);
});

test("a response that is gone is told in the words of the window", async () => {
  const f = fixture({ check: check(reproduced) });
  f.answers = { "/api/transactions/": { status: 404, refused: "There is no request sent-control." } };
  await f.c.compareFindingCheck();
  assert.deepEqual(f.failed, ["The response is no longer in HTTP."]);
});

test("the line says why a comparison may not have all changes", async () => {
  const f = fixture({ check: check(reproduced) });
  f.note = "Sniper kept only the beginning of a body: the rest is not compared.";
  await f.c.compareFindingCheck();
  assert.equal(f.line.button.title, f.note);
  await f.c.compareFindingCheck();
  assert.equal(f.line.button.title, "Compare with the control");
});

test("what was not sent again is compared as it was captured", async () => {
  const f = fixture({ check: check() });
  await f.c.compareFindingCheck();
  assert.deepEqual(f.asked, ["control", "attack"]);
  // The control of one that can change something is not sent.
  const { control_id, ...once } = reproduced;
  const g = fixture({ check: check(once) });
  await g.c.compareFindingCheck();
  assert.deepEqual(g.asked, ["control", "sent-attack"]);
});

test("a finding chosen meanwhile keeps its panes", async () => {
  const f = fixture({ check: check(reproduced) });
  const going = f.c.compareFindingCheck();
  f.c.showFindingCheck({ ...f.finding, id: "other" }, f.record);
  await going;
  assert.deepEqual(f.texts, {});
  assert.equal(f.line.button.attributes["aria-pressed"], "false");
});

test("Retest sends what changes nothing at once and says what came of it", async () => {
  const f = fixture({ check: check(reproduced) });
  f.answers["/api/findings/"] = { ...reproduced, says: "Gone (403)", result: "gone" };
  await f.c.retestFinding();
  assert.equal(f.dialog, undefined);
  assert.deepEqual(f.sent, ["POST /api/findings/finding/retest?session_id=session-a"]);
  assert.equal(f.line.button.textContent, "Gone (403) · Dec 24, 07:12");
});

test("Retest asks before it sends what can change something", async () => {
  const f = fixture({ check: check(), method: "POST" });
  f.answers["/api/findings/"] = { ...reproduced, says: "Still there" };
  f.c.retestFinding();
  await settle();
  assert.deepEqual(f.sent, []);
  assert.equal(f.dialog.message, "POST shop.example.com/orders/attack can change something. It is sent once, without the control.");
  assert.equal(f.dialog.confirmLabel, "Send");
  f.dialog.confirm();
  await settle();
  assert.deepEqual(f.sent, ["POST /api/findings/finding/retest?once=true&session_id=session-a"]);
  assert.equal(f.line.button.textContent, "Still there · Dec 24, 07:12");
});

test("a check that says nothing leaves the line and says why", async () => {
  const f = fixture({ check: check(reproduced) });
  f.answers["/api/findings/"] = { refused: "The server answered 429, which says nothing of the finding." };
  await f.c.retestFinding();
  assert.deepEqual(f.failed, ["The server answered 429, which says nothing of the finding."]);
  assert.equal(f.line.button.textContent, "Reproduced 3 of 3 · Dec 24, 07:12");
});

const elsewhere = {
  "the HTTP tab": (f) => { f.state.activeProxyTab = "http-history"; },
  "another finding": (f) => f.c.showFindingDetail({ ...f.finding, id: "other", title: "Other" }, answered("other")),
};
for (const [where, look] of Object.entries(elsewhere)) {
  test(`a refusal is said to a person who looks at ${where} meanwhile`, async () => {
    const f = fixture({ check: check(reproduced) });
    let refuse;
    f.answers["/api/findings/"] = new Promise((resolve) => { refuse = resolve; });
    const going = f.press();
    look(f);
    refuse({ refused: "The server answered 429, which says nothing of the finding." });
    await going;
    assert.deepEqual(f.failed, ["The order of another user: The server answered 429, which says nothing of the finding."]);
  });
}

test("a refusal of a session that is no longer shown is not said", async () => {
  const f = fixture({ check: check(reproduced) });
  let refuse;
  f.answers["/api/findings/"] = new Promise((resolve) => { refuse = resolve; });
  const going = f.press();
  f.session = "session-b";
  f.c.showFindingCheck(null, null);
  refuse({ refused: "The server answered 429, which says nothing of the finding." });
  await going;
  assert.deepEqual(f.failed, []);
});

test("Retest stays off until its answer, whatever was looked at meanwhile", async () => {
  const f = fixture({ check: check(reproduced) });
  const { findingsDetailRetest: retest } = f.els;
  let answer;
  f.answers["/api/findings/"] = new Promise((resolve) => { answer = resolve; });
  const going = f.press();
  elsewhere["another finding"](f);
  assert.equal(retest.disabled, false, "the other finding can be sent");
  f.c.showFindingDetail(f.finding, f.record);
  assert.equal(retest.disabled, true);
  assert.equal(retest.classList.contains("is-working"), true);
  await f.press();
  await f.c.retestFinding();
  // The line leads from the comparison back to the request.
  await f.c.compareFindingCheck();
  await f.c.compareFindingCheck();
  assert.equal(retest.disabled, true);
  const sent = f.sent.filter((it) => it.startsWith("POST"));
  assert.equal(sent.length, 1);
  answer({ ...reproduced, says: "Gone (403)", at: "later" });
  await going;
  assert.equal(retest.disabled, false);
  assert.equal(retest.classList.contains("is-working"), false);
  assert.equal(f.line.button.textContent, "Gone (403) · Dec 24, 07:12");
});

test("a result from elsewhere comes to the open finding, and is left alone when it is the same", async () => {
  const f = fixture({ check: check() });
  f.answers["/api/findings/"] = { ...f.finding, check: check(reproduced) };
  await f.c.refreshOpenFinding();
  assert.equal(f.line.button.textContent, "Reproduced 3 of 3 · Dec 24, 07:12");
  await f.c.compareFindingCheck();
  await f.c.refreshOpenFinding();
  assert.equal(f.line.button.attributes["aria-pressed"], "true");
  // The two responses on screen are of the send before.
  f.answers["/api/findings/"] = { ...f.finding, check: check({ ...reproduced, at: "later", says: "Gone (403)" }) };
  await f.c.refreshOpenFinding();
  assert.equal(f.line.button.attributes["aria-pressed"], "false");
  assert.equal(f.shown.length, 1);
});

// The list went by the new severity, and the detail below it still had the old
// words. The agent, sniper-cli and another window can edit too.
test("an edit from elsewhere comes to the open finding", async () => {
  const f = fixture(), said = () => [f.els.findingsDetailTitle.textContent, f.els.findingsDetailDesc.innerHTML.replace(/<[^>]*>/g, " ").trim()];
  f.c.showFindingText({ ...f.finding, severity: "high", detail: "The page answers.", note: "Mine." }, f.record);
  assert.deepEqual(said(), ["The order of another user", "The page answers.  Note: Mine."]);
  const newer = { ...f.finding, title: "Orders of others", severity: "critical", detail: "The page answers.", note: "From elsewhere", original: { severity: "high" } };
  f.answers["/api/findings/"] = newer;
  await f.c.refreshOpenFinding();
  assert.deepEqual(said(), ["Orders of others", "The page answers.  Note: From elsewhere\nSeverity was High at first."]);
  // The same once more draws nothing, so that what was opened in it stays open.
  f.els.findingsDetailDesc.innerHTML = "as it was";
  await f.c.refreshOpenFinding();
  assert.equal(f.els.findingsDetailDesc.innerHTML, "as it was");
  assert.equal(f.read, undefined);
  // Found anew, it is about another request.
  f.answers["/api/findings/"] = { ...newer, record_id: "newer" };
  await f.c.refreshOpenFinding();
  assert.equal(f.read, "finding");
});

test("an edit leaves the two responses on screen that are compared", async () => {
  const f = fixture({ check: check(reproduced) });
  await f.c.compareFindingCheck();
  f.answers["/api/findings/"] = { ...f.finding, severity: "low", note: "Test data." };
  await f.c.refreshOpenFinding();
  assert.match(f.els.findingsDetailDesc.innerHTML, /Test data/);
  assert.equal(f.line.button.attributes["aria-pressed"], "true");
  assert.equal(f.shown.length, 0);
});

test("nothing is sent again for a request that History no longer has", () => {
  const f = fixture({ check: check(reproduced) });
  f.c.showFindingCheck(f.finding, null);
  f.c.retestFinding();
  assert.deepEqual(f.sent, []);
});
