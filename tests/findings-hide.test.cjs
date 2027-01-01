// Hiding what means nothing here, seeing it again, and a finding the person
// writes down. What the server keeps of them is tested in src/api.rs.
const assert = require("node:assert/strict");
const test = require("node:test");
const vm = require("node:vm");
const { appSource, loadFunctions } = require("./frontend-test-helpers.cjs");

const element = () => ({
  textContent: "", classes: new Set(["hidden"]),
  get classList() {
    const { classes } = this;
    return { toggle: (name, on) => (on ? classes.add(name) : classes.delete(name)), contains: (name) => classes.has(name) };
  },
  get shown() { return !this.classes.has("hidden"); },
});

const finding = (id, title = id) => ({
  id, title, record_id: `r-${id}`, rule_id: title, category: "header", severity: "low",
  host: "example.com", path: `/${id}`, found_at: "2026-12-24T07:12:00Z",
});

function fixture(findings) {
  const f = { session: "session-a", shown: findings, hidden: [], posts: [], toasts: [], read: [], failed: [] };
  const els = {
    findingsBody: null, findingsBadge: element(), findingsHiddenButton: element(), findingsHiddenPill: element(), findingsDetailHide: element(),
  };
  const state = {};
  const c = loadFunctions([
    "loadFindings", "fetchFindingsCount", "commitFindingsBadgeCount", "updateFindingsBadge", "isSevereFinding", "groupFindings",
    "findingsOfRow", "hideFindings", "showHiddenFindings", "renderFindings", "getFilteredFindings", "sessionQueryPath", "sessionWritePath",
    "expectedActiveSessionIdForWrite", "requireOkResponse", "handleFindingActionError", "jsonArray",
    "chosenFindings", "chooseFinding", "markChosenFindings", "showChosenFindingsMenu",
  ], {
    els, state, URLSearchParams, console: { error() {} },
    findingsData: [], findingsBadgeCount: 0, findingsBadgeSevere: false, findingsLoadPromise: null, findingsLoadSessionId: null,
    findingsStateGeneration: 0, findingsLoadGeneration: 0, findingsCountReadGeneration: 0, findingsCountAcceptedGeneration: 0, findingsEventEpoch: 0,
    findingsSortKey: "path", findingsSortDir: "asc", findingsHiding: false, selectedFindingId: null,
    FINDINGS_LIST_LIMIT: 5000, SEVERITY_ORDER: { critical: 0, high: 1, medium: 2, low: 3, info: 4 },
    currentSessionId: () => f.session,
    displayHost: (host) => host, findingCategoryName: (name) => name, formatCappedCount: (count) => String(count), retainedEntriesCap: () => null,
    updateFindingsLimitNote() {}, refreshHistoryFindings() { f.marked = c.findingsData.map((it) => it.id); }, updateCategoryFilter() {},
    renderFindingsVirtual() {}, writeRows(_body, rows) { f.says = rows.replace(/<[^>]*>/g, ""); }, updateFindingsSelection() {},
    clearFindingDetail() { c.selectedFindingId = null; },
    loadFindingDetail(id) { f.read.push(id); },
    openReplayStripMenu: (_event, items) => { f.menu = items; },
    copyFindingsReport: (target) => { f.reported = target.findings; },
    showToast: (message) => f.failed.push(message),
    showActionToast(message, label, action) { f.toasts.push({ message, label, action }); },
    async fetch(url, options) {
      const json = (value) => ({ ok: true, json: async () => value });
      if (url === "/api/findings/hide?session_id=session-a") {
        const { ids, hidden } = JSON.parse(options.body);
        f.posts.push([ids.length, hidden]);
        const [from, to] = hidden ? ["shown", "hidden"] : ["hidden", "shown"];
        const moved = f[from].filter((it) => ids.includes(it.id));
        f[from] = f[from].filter((it) => !ids.includes(it.id));
        f[to] = [...f[to], ...moved];
        return json({ ids: moved.map((it) => it.id) });
      }
      if (url.startsWith("/api/findings/count")) return json({ count: f.shown.length, severe: 0, hidden: f.hidden.length });
      return json(url.includes("hidden=true") ? f.hidden : f.shown);
    },
  });
  // The rows are drawn into this; the drawing itself is stubbed.
  els.findingsBody = {};
  f.rows = () => state._findingsEntries.map((it) => it.id).join();
  return Object.assign(f, { c, els, state });
}

test("Hide takes the finding from the list, the badge and the marks, and reads the next", async () => {
  const f = fixture([finding("a"), finding("b"), finding("c")]);
  await f.c.loadFindings();
  assert.equal(f.els.findingsHiddenButton.shown, false);
  f.c.selectedFindingId = "b";
  await f.c.hideFindings(["b"]);
  assert.deepEqual([f.rows(), f.els.findingsBadge.textContent, f.marked.join()], ["a,c", "2", "a,c"]);
  assert.deepEqual([f.c.selectedFindingId, f.read.join()], ["c", "c"]);
  assert.deepEqual([f.els.findingsHiddenButton.shown, f.els.findingsHiddenButton.textContent], [true, "Hidden (1)…"]);
  assert.deepEqual([f.toasts[0].message, f.toasts[0].label], ["Finding hidden", "Undo"]);
  await f.toasts[0].action();
  assert.deepEqual([f.rows(), f.els.findingsHiddenButton.shown], ["a,b,c", false]);
  assert.equal(f.toasts.length, 1);
  // At the end of the list the one before it is read.
  f.c.selectedFindingId = "c";
  await f.c.hideFindings(["c"]);
  assert.equal(f.c.selectedFindingId, "b");
});

// Whoever had forty of no meaning here hid each by itself.
test("Shift takes every row up to this one, Cmd adds or leaves out one, and any other click ends it", async () => {
  const f = fixture(["a", "b", "c", "d", "e"].map((id) => finding(id)));
  await f.c.loadFindings();
  const choose = (id, keys) => { f.c.chooseFinding(id, keys); return [f.c.chosenFindings().join(), f.c.selectedFindingId]; };
  const shiftKey = true, metaKey = true;
  assert.deepEqual(choose("b"), ["b", "b"]);
  assert.deepEqual(choose("d", { shiftKey }), ["b,c,d", "d"]);
  // From the same row, the other way round.
  assert.deepEqual(choose("a", { shiftKey }), ["a,b", "a"]);
  assert.deepEqual(choose("e", { metaKey }), ["a,b,e", "e"]);
  assert.deepEqual(choose("a", { ctrlKey: true }), ["b,e", "e"], "the one that is read stays");
  assert.deepEqual(choose("e", { metaKey }), ["b", "b"], "it was read: another of them is");
  assert.deepEqual(choose("b", { metaKey }), ["b", "b"], "one is always chosen");
  assert.deepEqual(choose("d", { shiftKey }), ["b,c,d", "d"]);
  assert.deepEqual(choose("c"), ["c", "c"]);
  // Another list, a search for one, may have none of them.
  choose("d", { shiftKey });
  f.c.selectedFindingId = "a";
  assert.deepEqual([...f.c.chosenFindings()], ["a"]);
  f.c.selectedFindingId = "z";
  assert.deepEqual(choose("c", { shiftKey }), ["c", "c"], "no row to start from");
});

// Delete hid five, Undo brought them back, and the third Delete hid them again.
test("a choice of several that is over does not come back with one of its rows", async () => {
  const f = fixture(["a", "b", "c", "d"].map((id) => finding(id)));
  await f.c.loadFindings();
  f.els.findingsBody.querySelectorAll = () => [];
  f.c.chooseFinding("a");
  f.c.chooseFinding("b", { shiftKey: true });
  f.c.markChosenFindings();
  assert.equal(f.c.chosenFindings().join(), "a,b");
  f.c.selectedFindingId = "c";
  f.c.markChosenFindings();
  f.c.selectedFindingId = "a";
  assert.equal(f.c.chosenFindings().join(), "a");
});

// It went on down the list, one request and one toast for each row.
test("Delete that is held down hides once", () => {
  const listener = appSource.match(/addEventListener\("keydown", (\(e\) => \{\n    \/\/ Only handle when findings tab[^]*?\n  \})\);/)[1];
  const hid = [];
  const press = vm.runInNewContext(`(${listener})`, {
    state: { activeTool: "proxy", activeProxyTab: "findings" }, selectedFindingId: "a", getActiveModalAction: () => null, isEditableTarget: () => false,
    chosenFindings: () => ["a", "b"], findingsOfRow: (id) => [id], hideFindings: (ids) => hid.push(ids.join()),
  });
  for (const repeat of [false, true, true]) {
    let kept = 0;
    press({ key: "Delete", repeat, preventDefault() { kept += 1; } });
    assert.equal(kept, 1, "nor does the page take it");
  }
  assert.deepEqual(hid, ["a,b"]);
});

test("one more of the same leaves a closed row that is chosen as it is", async () => {
  const at = (id, title, minute) => ({ ...finding(id, title), found_at: `2026-12-24T07:${minute}:00Z` });
  const f = fixture([at("a", "Trace", 10), at("b", "Header", 10), at("c", "Cookie", 10)]);
  await f.c.loadFindings();
  f.c.chooseFinding("a");
  f.c.chooseFinding("b", { shiftKey: true });
  f.shown = [...f.shown, at("d", "Trace", 20), at("e", "Header", 20), at("f", "Cookie", 20)];
  await f.c.loadFindings();
  assert.equal(f.rows(), "a,b,f");
  assert.equal(f.c.chosenFindings().flatMap(f.c.findingsOfRow).join(), "a,d,b,e");
});

test("the menu of several hides them all in one step, or copies one report of them", async () => {
  const f = fixture(["a", "b", "c", "d"].map((id) => finding(id)));
  await f.c.loadFindings();
  f.c.chooseFinding("b");
  f.c.chooseFinding("c", { shiftKey: true });
  f.c.showChosenFindingsMenu({}, f.c.chosenFindings().flatMap(f.c.findingsOfRow));
  assert.deepEqual([...f.menu].map(([label]) => label), ["Copy report of 2 findings", "Hide 2 findings"]);
  f.menu[0][1]();
  assert.deepEqual([...f.reported], ["b", "c"]);
  await f.menu[1][1]();
  assert.deepEqual([f.rows(), f.posts.length, f.c.selectedFindingId], ["a,d", 1, "d"]);
  assert.deepEqual(f.toasts.map(({ message }) => message), ["2 findings hidden"]);
  await f.toasts[0].action();
  assert.equal(f.rows(), "a,b,c,d");
  f.state._hiddenFindings = [];
  f.c.showChosenFindingsMenu({}, ["a", "b"]);
  assert.equal(f.menu[1][0], "Show 2 findings again");
});

// Another window had it hidden, and this list is read again a moment later.
test("one that is hidden already goes from the list without a word", async () => {
  const f = fixture([finding("a"), finding("b")]);
  await f.c.loadFindings();
  [f.hidden, f.shown] = [[f.shown[0]], [f.shown[1]]];
  await f.c.hideFindings(["a"]);
  assert.deepEqual([f.rows(), f.toasts.length, f.failed.length], ["b", 0, 0]);
});

test("a closed row stands for all its findings, an open one for itself", async () => {
  const same = ["a", "b", "c"].map((id) => finding(id, "Missing header"));
  const f = fixture([...same, finding("d")]);
  await f.c.loadFindings();
  assert.deepEqual([...f.c.findingsOfRow("a")], ["a", "b", "c"]);
  await f.c.hideFindings(f.c.findingsOfRow("a"));
  assert.deepEqual([f.rows(), f.toasts[0].message], ["d", "3 findings hidden"]);
  await f.toasts[0].action();
  f.state._findingsOpenGroups.add(f.state._findingsGroups.get("a").key);
  assert.deepEqual([...f.c.findingsOfRow("b")], ["b"]);
  f.state._findingsOpenGroups.clear();
  // The one that is read goes, and its row stays with the next of them.
  f.c.selectedFindingId = "a";
  await f.c.hideFindings(["a"]);
  assert.deepEqual([f.c.selectedFindingId, f.rows()], ["b", "b,d"]);
});

test("a report is copied as the server wrote it, for the session that was asked", async () => {
  const f = fixture([]), copied = [], asked = [];
  const c = loadFunctions(["copyFindingsReport", "createRecordClipboardOwner", "sessionQueryPath", "requireOkResponse", "readApiErrorMessage"], {
    state: {}, currentSessionId: () => f.session, URLSearchParams,
    copyTextToClipboard: async (text, { isCurrent }) => isCurrent() && copied.push(text), showToast: (message) => f.toasts.push(message),
    handleClipboardActionError: (error) => f.failed.push(error.message),
    async fetch(url) {
      asked.push(url);
      return url.includes("gone")
        ? { ok: false, status: 404, headers: { get: () => "text/plain" }, text: async () => "There is no finding gone." }
        : { ok: true, json: async () => "# One\n" };
    },
  });
  const target = { sessionId: "session-a", clipboardSessionGeneration: 0 };
  await c.copyFindingsReport({ ...target, findings: ["a", "b"] });
  assert.deepEqual([asked[0], copied.join()], ["/api/findings/report?ids=a,b&session_id=session-a", "# One\n"]);
  await c.copyFindingsReport({ ...target, findings: ["a"] });
  assert.deepEqual(f.toasts, ["Copied report of 2 findings", "Copied report"]);
  await c.copyFindingsReport({ ...target, findings: ["gone"] });
  assert.deepEqual([copied.length, f.failed.join()], [2, "There is no finding gone."]);
  const late = c.copyFindingsReport({ ...target, findings: ["a"] });
  f.session = "session-b";
  await late;
  assert.deepEqual([copied.length, f.toasts.length], [2, 2]);
});

test("the hidden ones are in the same list until the last is shown again", async () => {
  const f = fixture([finding("a"), finding("b"), finding("c")]);
  await f.c.loadFindings();
  await f.c.hideFindings(["a"]);
  await f.c.hideFindings(["b"]);
  await f.c.showHiddenFindings(true);
  assert.deepEqual([f.rows(), f.els.findingsBadge.textContent, f.marked.join()], ["a,b", "1", "c"]);
  assert.deepEqual([f.els.findingsHiddenPill.shown, f.els.findingsHiddenButton.shown], [true, false]);
  assert.equal(f.els.findingsDetailHide.textContent, "Show again");
  await f.c.hideFindings(["a"], false);
  assert.equal(f.rows(), "b");
  assert.equal(f.toasts.length, 2);
  await f.c.hideFindings(["b"], false);
  assert.deepEqual([f.rows(), f.els.findingsHiddenPill.shown], ["a,b,c", false]);
  assert.equal(f.els.findingsDetailHide.textContent, "Hide");
});

// "No findings yet" stood there while ⋯ had "Hidden (1)…", and for a moment at
// each change of the session.
test("a list without a finding says why, and nothing before it was read", async () => {
  const f = fixture([finding("a"), finding("b")]);
  f.c.renderFindings();
  assert.equal(f.says, "");
  await f.c.loadFindings();
  await f.c.hideFindings(["a", "b"]);
  assert.equal(f.says, "2 findings are hidden.");
  [f.hidden, f.shown] = [[f.hidden[0]], []];
  await f.c.loadFindings();
  assert.equal(f.says, "1 finding is hidden.");
  f.hidden = [];
  await f.c.loadFindings();
  assert.match(f.says, /^No findings yet: /);
});

test("Undo goes to the session it was hidden in, and leaves the list on screen alone", async () => {
  const f = fixture([finding("a")]);
  await f.c.loadFindings();
  await f.c.hideFindings(["a"]);
  f.session = "session-b";
  f.c.findingsData = [];
  await f.toasts[0].action();
  assert.deepEqual(f.posts, [[1, true], [1, false]]);
  assert.equal(f.c.findingsData.length, 0);
});

test("Add finding… sends what was written, once, and stays open when it was refused", async () => {
  const control = (value = "") => ({ value, focused: 0, focus() { this.focused += 1; } });
  const elements = { title: control(), severity: control("medium"), note: control(" No owner check. ") };
  elements.title.addEventListener = (kind, run) => { elements.title[kind] = run; };
  const about = {};
  const button = { classList: { add() {}, remove() {} } }, cancel = { addEventListener() {} };
  const form = { elements, querySelector: () => button, addEventListener(_name, run) { this.submit = () => run({ preventDefault() {} }); } };
  const backdrop = { querySelector: (what) => ({ form, ".at-once-what": about })[what] || cancel };
  const f = { sent: [], told: [], failed: [], closed: 0, refuse: "Findings already has this one for this endpoint, shown or hidden." };
  const c = loadFunctions(["askForFinding", "withButtonProgress", "requireOkResponse", "readApiErrorMessage", "handleFindingActionError", "severityLabel"], {
    BUTTON_PROGRESS_DELAY_MS: 180, setTimeout, clearTimeout, console: { error() {} },
    SEVERITY_ORDER: { critical: 0, high: 1, medium: 2, low: 3, info: 4 },
    document: { createElement: () => backdrop }, currentSessionId: () => "session-a",
    getHistoryItem: (id) => (id === "record" ? { method: "GET", path: "/orders/7?view=full" } : null),
    openOneUseDialog(_backdrop, apply) { f.apply = apply; return () => { f.closed += 1; }; },
    showToast: (message, kind) => (kind === "error" ? f.failed : f.told).push(message),
    async fetch(url, options) {
      f.sent.push([url, JSON.parse(options.body)]);
      return f.refuse ? { ok: false, headers: new Map(), text: async () => f.refuse } : { ok: true };
    },
  });
  c.askForFinding("record");
  assert.equal(elements.title.focused, 1);
  // Its request stands in Access, and a filter keeps it out of HTTP.
  c.loadTransactionRecordById = async (id, session) => { f.read = [id, session]; return { method: "GET", path: "/api/orders/5?full=1" }; };
  c.askForFinding("elsewhere");
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual([f.read, about.textContent], [["elsewhere", "session-a"], "GET /api/orders/5"]);
  c.askForFinding("record");
  elements.title.focused = 1;
  // The list behind the window is out of focus, and Add did nothing without a title.
  assert.deepEqual([about.textContent, button.disabled], ["GET /orders/7", true]);
  await f.apply();
  assert.deepEqual([f.sent.length, elements.title.focused], [0, 2]);
  elements.title.value = " Any order can be read ";
  elements.title.input();
  assert.equal(button.disabled, false);
  await Promise.all([f.apply(), form.submit()]);
  assert.deepEqual([f.sent.length, f.failed, f.closed], [1, [f.refuse], 0]);
  f.refuse = "";
  await f.apply();
  assert.deepEqual(f.sent[1], ["/api/findings", {
    session_id: "session-a", record_id: "record", title: "Any order can be read", severity: "medium", detail: "No owner check.",
  }]);
  assert.deepEqual([f.told, f.closed], [["Finding added"], 1]);
});

// What a pane shows of a body is JSON that was laid out anew.
test("Add finding… for a step of a Sequence takes what is marked in its answer", async () => {
  const response = { headers: [{ name: "X-Owner", value: "bob" }], body_preview: '{"id":7,"owner":"bob the 1st"}' };
  const text = 'HTTP/1.1 200\nX-Owner: bob\n\n{\n  "id": 7,\n  "owner": "bob the 1st"\n}';
  const has = { sequence: "Checkout", requests: 3 };
  for (const [marked, steps, typed, shows] of [
    ['"id": 7,\n  "owner": "bob the 1st"', has, null, [{ text: '"id":7,"owner":"bob the 1st"' }]],
    ["X-Owner: bob", has, null, [{ header: { name: "X-Owner", value: "bob" } }]],
    ["X-Owner: bob", has, "bob the", [{ text: "bob the" }]],
    ["", has, null, undefined],
    ['"id": 7', null, null, undefined],
  ]) {
    const control = (value = "") => ({ value, focus() {}, addEventListener() {} });
    const elements = { title: control(), severity: control("high"), note: control(), ...(steps && { shown: control() }) };
    const button = { classList: { add() {}, remove() {} } }, form = { elements, querySelector: () => button, addEventListener() {} };
    const backdrop = { querySelector: (what) => ({ form, ".at-once-what": {} })[what] || { addEventListener() {} } };
    const f = { sent: [] }, from = text.indexOf(marked), main = { from, to: from + marked.length };
    const doc = { toString: () => text };
    const c = loadFunctions([
      "addFindingTo", "markedInAnswer", "requestsOf", "askForFinding", "withButtonProgress", "requireOkResponse", "sessionQueryPath", "severityLabel", "escapeHtml",
    ], {
      BUTTON_PROGRESS_DELAY_MS: 180, setTimeout, clearTimeout, SEVERITY_ORDER: { high: 1, medium: 2 },
      state: { selectedRecord: { id: "record", response } }, readableMessage: (it) => it,
      getCMView: () => ({ view: { state: { doc, selection: { main } } } }), handleFindingActionError: (error) => { throw error; },
      document: { createElement: () => backdrop }, currentSessionId: () => "session-a", getHistoryItem: () => null, showToast() {},
      loadTransactionRecordById: async () => { throw new Error("gone"); },
      openOneUseDialog(_backdrop, apply) { f.apply = apply; return () => {}; },
      async fetch(url, options) {
        if (options) f.sent.push(JSON.parse(options.body));
        else f.asked = url;
        return { ok: true, json: async () => steps };
      },
    });
    await c.addFindingTo("record");
    assert.equal(f.asked, "/api/findings/steps?record_id=record&session_id=session-a");
    assert.equal(/Shown by/.test(backdrop.innerHTML), Boolean(steps));
    assert.equal(/3 requests of Checkout/.test(backdrop.innerHTML), Boolean(steps));
    elements.title.value = "Any order";
    if (typed) elements.shown.value = typed;
    button.disabled = false;
    await f.apply();
    assert.deepEqual(f.sent[0].shows, shows);
    assert.equal(f.sent[0].evidence, shows && elements.shown.value);
  }
});

test("Edit… sends what was changed alone, and reads the list again", async () => {
  const saved = { id: "a", record_id: "r-a", rule_id: "", category: "header", severity: "medium", title: "Missing header", detail: "The rule says this.", note: "Ask Bob." };
  const own = { ...saved, id: "b", rule_id: "agent:you", category: "you", title: "A guess", detail: "At first sight.", note: undefined };
  const control = () => ({ value: "", focused: 0, focus() { this.focused += 1; }, addEventListener() {} });
  const open = async (finding, change, state = {}) => {
    const f = { sent: [], told: [], loads: 0, closed: 0 };
    const elements = { title: control(), severity: control(), note: control() }, about = { textContent: "" };
    const button = { classList: { add() {}, remove() {} } }, form = { elements, querySelector: () => button, addEventListener() {} };
    const backdrop = { querySelector: (what) => ({ form, ".at-once-what": about })[what] || { addEventListener() {} } };
    const c = loadFunctions(["editFinding", "askForFinding", "isAddedFinding", "saveFindingEdit", "withButtonProgress", "requireOkResponse", "sessionQueryPath", "severityLabel"], {
      BUTTON_PROGRESS_DELAY_MS: 180, setTimeout, clearTimeout, URLSearchParams, findingsLoadGeneration: 1, findingsLoadPromise: {},
      SEVERITY_ORDER: { critical: 0, high: 1, medium: 2, low: 3, info: 4 }, handleFindingActionError: (error) => { throw error; },
      state, document: { createElement: () => backdrop }, currentSessionId: () => "session-a", getHistoryItem: () => null,
      loadTransactionRecordById: async () => null,
      openOneUseDialog(_backdrop, apply) { f.apply = apply; return () => { f.closed += 1; }; },
      showToast: (message) => f.told.push(message),
      async loadFindings() { assert.equal(c.findingsLoadPromise, null); f.loads += 1; },
      async fetch(url, options) {
        if (options) f.sent.push([url, JSON.parse(options.body)]);
        return { ok: true, json: async () => finding };
      },
    });
    await c.editFinding(finding.id);
    f.shown = [elements.title.value, elements.severity.value, elements.note.value, about.textContent];
    f.markup = backdrop.innerHTML;
    f.focus = Object.keys(elements).find((name) => elements[name].focused);
    change(elements);
    await f.apply();
    return f;
  };
  let f = await open(saved, (fields) => { fields.severity.value = "low"; });
  assert.deepEqual([f.shown, f.focus], [["Missing header", "medium", "Ask Bob.", "Missing header"], "severity"]);
  assert.match(f.markup, /<label class="settings-field hidden"><span>Title</, "a rule keeps its title");
  assert.deepEqual(f.sent, [["/api/findings/edit", { session_id: "session-a", id: "a", severity: "low" }]]);
  assert.deepEqual([f.loads, f.closed, f.told], [1, 1, ["Finding changed"]]);
  f = await open(own, (fields) => { fields.title.value = " Any order can be read "; fields.note.value = ""; });
  assert.deepEqual([f.shown, f.focus], [["A guess", "medium", "At first sight.", ""], "title"]);
  assert.doesNotMatch(f.markup, /settings-field hidden/);
  assert.deepEqual(f.sent[0][1], { session_id: "session-a", id: "b", title: "Any order can be read", note: "" });
  f = await open(saved, () => {});
  assert.deepEqual([f.sent.length, f.closed], [0, 1]);
  // What shows one that needs the requests before it cannot be changed here.
  f = await open({ ...own, steps: { sequence: "Checkout", before: [{}, {}], shows: [{ text: "bob" }] } }, () => {});
  assert.doesNotMatch(f.markup, /Shown by|requests of/);
  // Its row stands for three, and this is one of them.
  f = await open({ ...saved, path: "/a" }, () => {}, { _findingsGroups: new Map([["a", { findings: [{}, {}, {}] }]]) });
  assert.equal(f.shown[3], "Missing header. 1 of 3: /a");
});
