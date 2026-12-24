// The Logger's list: what folds, what is shown, where a row leads and what
// stays where it was while more comes. Synthetic events and a small DOM.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const ROW = 20;
class Node {
  constructor(tag) { Object.assign(this, { tag, children: [], parent: null, attributes: {}, classes: new Set(), own: "", scrollTop: 0, title: "" }); }
  get className() { return [...this.classes].join(" "); }
  set className(value) { this.classes = new Set(value.split(/\s+/).filter(Boolean)); }
  get classList() {
    return {
      contains: name => this.classes.has(name), add: (...names) => names.forEach(name => this.classes.add(name)),
      toggle: (name, on) => { on ? this.classes.add(name) : this.classes.delete(name); },
    };
  }
  get textContent() { return this.own + this.children.map(child => typeof child === "string" ? child : child.textContent).join(""); }
  set textContent(value) { this.own = String(value); this.children = []; }
  set innerHTML(_value) { throw new Error("an event became markup"); }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  removeAttribute(name) { delete this.attributes[name]; }
  append(...nodes) { for (const node of nodes) this.insertBefore(node, null); }
  insertBefore(node, before) {
    if (typeof node === "string") { this.children.push(node); return; }
    node.remove();
    const at = before ? this.children.indexOf(before) : this.children.length;
    this.children.splice(at, 0, node);
    node.parent = this;
  }
  remove() { if (this.parent) this.parent.children.splice(this.parent.children.indexOf(this), 1); this.parent = null; }
  get firstChild() { return this.children[0] || null; }
  get nextSibling() { return this.parent?.children[this.parent.children.indexOf(this) + 1] || null; }
  get isConnected() { return Boolean(this.parent); }
  get offsetTop() { return this.parent.children.indexOf(this) * ROW; }
  get offsetHeight() { return ROW; }
  get clientHeight() { return 5 * ROW; }
  get scrollHeight() { return this.children.length * ROW; }
  scrollIntoView() { this.parent.seen = this; }
}

let clock = 0;
const NOW = new Date(2026, 11, 23, 15, 0, 0);
class At extends Date {
  constructor(...args) { super(...(args.length ? args : [NOW])); }
}
// The newest first, a minute between them, as the server gives them.
function event(title, { source = "proxy", level = "info", message = "", about, days = 0, id } = {}) {
  clock += 1;
  const at = new Date(2026, 11, 23 - days, 14, 0, 0, clock);
  return { id: id || `e${clock}`, captured_at: at.toISOString(), level, source, title, message, ...(about && { about }) };
}

function fixture(log = []) {
  const state = { eventLog: log, activeTool: "logger", intercepts: [], responseIntercepts: [], items: [] };
  const list = new Node("div"), went = [], toasts = [];
  const els = { eventLogList: list, eventLogSearch: { value: "" }, eventLogProblems: new Node("button"), clearEventLogButton: new Node("button") };
  const context = loadFunctions([
    "newEventLogView", "eventLogFacts", "eventLogRows", "eventLogDay", "eventLogLead", "eventLogTimes", "eventLogNode", "eventLogMessage", "drawEventLog",
    "markEventLogSelection", "selectEventLogRow", "moveEventLogSelection", "toggleEventLogGroup", "openEventLogEntry",
    "eventLogCopyText", "renderEventLog", "methodTone", "formatHeldTime", "formatTimestamp", "setToggleButton",
  ], {
    state, els, Date: At, EVENT_LOG_PAGE: 200, _eventLogFacts: new WeakMap(),
    EVENT_LOG_PLACES: { proxy: "Proxy", replay: "Replay", intercept: "Intercept", match_replace: "Replace", config: "Settings", settings: "Settings" },
    EVENT_LOG_LEADS: { history: "HTTP", intercept: "Intercept", fuzzer: "Fuzzer", sequence: "Sequence", "capture-settings": "Settings" },
    HISTORY_TIME_FORMATTER: new Intl.DateTimeFormat("en-US", { month: "short", day: "2-digit" }),
    document: { createElement: tag => new Node(tag) }, trackMoves: () => () => {}, renderEventLogNews() {},
    currentSessionId: () => "s", transactionPath: id => id,
    fetch: async id => ({ status: id === "gone" ? 404 : 200 }),
    openAgentScreen: (...to) => went.push(to), jumpToTransaction: id => went.push(["history", id]),
    switchInterceptQueueTab: tab => went.push([`${tab} queue`]), selectInterceptQueueItem: async (queue, id) => went.push([queue, id]),
    selectWebsocketSession: async id => went.push(["socket", id]), showToast: text => toasts.push(text),
  });
  context.eventLogView = context.newEventLogView();
  context.drawEventLog();
  const rows = () => list.children.filter(node => node._row && !node._row.day);
  return { state, list, went, toasts, els, context, view: () => context.eventLogView, rows, texts: () => list.children.map(node => node.textContent) };
}
const text = (node, name) => node.children.find(child => child.classes?.has(name))?.textContent;
const inText = (node, name) => text(node.children.find(child => child.classes?.has("event-log-text")), name);

test("a day is a heading, and a row has the time alone", () => {
  const f = fixture([event("c"), event("b", { days: 1 }), event("a", { days: 30 })]);
  assert.deepEqual(f.list.children.filter(node => node._row.day).map(node => node.textContent), ["Today", "Yesterday", "Nov 23"]);
  assert.match(text(f.rows()[0], "event-log-time"), /^14:00:00$/);
});

test("Clear is there while there is something to clear", () => {
  const f = fixture([event("a")]);
  assert.equal(f.els.clearEventLogButton.hidden, false);
  f.state.eventLog = [];
  f.context.renderEventLog();
  assert.equal(f.els.clearEventLogButton.hidden, true);
});

test("entries that follow each other and say the same are one row with a count, which opens", () => {
  const queued = Array.from({ length: 3 }, (_, index) => event("Request queued", { source: "intercept", message: `GET example.com/${index}` }));
  const f = fixture([event("Request sent", { source: "replay" }), ...queued, event("Request queued", { source: "intercept", days: 1 })]);
  assert.equal(f.rows().length, 3, "a day parts them");
  const group = f.rows()[1];
  assert.equal(inText(group, "event-log-count"), "×3");
  assert.equal(group.attributes["aria-expanded"], "false");
  f.context.toggleEventLogGroup(group._row);
  assert.equal(f.rows().length, 6);
  assert.equal(f.rows()[1].attributes["aria-expanded"], "true");
  assert.deepEqual(f.rows().slice(2, 5).map(node => node._row.entry.id), queued.map(entry => entry.id));
  assert.ok(f.rows()[2].classList.contains("is-inside"));
  assert.match(f.rows()[2].textContent, /^14:00:00GET example\.com\/0$/, "what the group's row says is not said again");
  f.context.toggleEventLogGroup(f.rows()[1]._row);
  assert.equal(f.rows().length, 3);
  // Another level is another thing.
  const mixed = fixture([event("OAST", { level: "warn" }), event("OAST")]);
  assert.equal(mixed.rows().length, 2);
});

test("an entry that the server counted says so, alone and in a group", () => {
  const unread = event("Request not read", { level: "warn", message: "It said no." });
  const f = fixture([{ ...unread, count: 12 }]);
  assert.equal(inText(f.rows()[0], "event-log-count"), "×12");
  assert.equal(inText(f.rows()[0], "event-log-message"), "It said no.");
  assert.equal(f.rows()[0].attributes["aria-expanded"], undefined, "there is nothing to open");
  assert.match(f.context.eventLogCopyText(f.rows()[0]._row), /It said no\.\s+×12$/);
  // It goes on in its place, and its row says the new number and time.
  f.state.eventLog = [{ ...unread, count: 13, captured_at: event("later").captured_at }];
  f.context.drawEventLog();
  assert.equal(inText(f.rows()[0], "event-log-count"), "×13");
  assert.equal(f.rows().length, 1);
  // Another message of the same title: the group's row says them all.
  f.state.eventLog = [event("Request not read", { level: "warn", message: "Another." }), ...f.state.eventLog];
  f.context.drawEventLog();
  assert.equal(inText(f.rows()[0], "event-log-count"), "×14");
  f.context.toggleEventLogGroup(f.rows()[0]._row);
  assert.deepEqual(f.rows().slice(1).map(row => inText(row, "event-log-count")), [undefined, "×13"]);
});

test("only a warning and an error have a mark", () => {
  const f = fixture([event("a"), event("b", { level: "warn" }), event("c", { level: "error" })]);
  const marks = f.rows().map(node => node.children.find(child => child.classes?.has("event-log-mark"))?.attributes["aria-label"]);
  assert.deepEqual(marks, [undefined, "Warning", "Error"]);
  assert.deepEqual(f.rows().map(node => ["is-warning", "is-error"].filter(name => node.classList.contains(name)).join()), ["", "is-warning", "is-error"]);
});

test("a source is named as its place in the app", () => {
  const f = fixture([event("a", { source: "match_replace" }), event("b", { source: "config" }), event("c", { source: "new_thing" })]);
  assert.deepEqual(f.rows().map(node => text(node, "event-log-place")), ["Replace", "Settings", "New thing"]);
});

test("a request in a message has its method in the colour of History, and nothing becomes markup", () => {
  const parts = message => Array.from(fixture().context.eventLogMessage(message), part => typeof part === "string" ? part : [part.className, part.textContent]);
  assert.deepEqual(parts("GET example.com/a?b=1"), [["method-pill is-get", "GET"], " example.com/a?b=1"]);
  assert.deepEqual(parts("Claude Code: POST example.com/login"), ["Claude Code: ", ["method-pill is-post", "POST"], " example.com/login"]);
  assert.deepEqual(parts("In scope: 2 listed"), ["In scope: 2 listed"]);
  assert.deepEqual(parts(""), []);
  const f = fixture([event("<b>title</b>", { message: "<img src=x onerror=alert(1)>" })]);
  assert.match(f.rows()[0].textContent, /<b>title<\/b>.*<img src=x/);
});

test("a message does not say its title again", () => {
  const f = fixture([event("Upstream request failed", { level: "warn", message: "Upstream request failed: connection refused" })]);
  assert.equal(inText(f.rows()[0], "event-log-message"), "connection refused");
  assert.match(f.context.eventLogCopyText(f.rows()[0]._row), /Proxy {2}Upstream request failed: connection refused$/);
});

test("the search, the problems and a source narrow what is shown", () => {
  const f = fixture([
    event("Request sent", { source: "replay", message: "GET example.com/Cart" }),
    event("Read failed", { source: "proxy", level: "warn", message: "GET example.com/cart" }),
    event("Settings changed", { source: "settings" }),
  ]);
  const shown = change => { Object.assign(f.view(), { search: "", problems: false, place: "", ...change }); f.context.drawEventLog(); return f.rows().map(node => node._row.entry.title); };
  assert.deepEqual(shown({ search: " cart " }), ["Request sent", "Read failed"]);
  assert.deepEqual(shown({ search: "replay" }), ["Request sent"], "the name on the row");
  assert.deepEqual(shown({ problems: true }), ["Read failed"]);
  assert.deepEqual(shown({ place: "Settings" }), ["Settings changed"]);
  assert.deepEqual(shown({ search: "nothing" }), []);
  assert.deepEqual(f.texts(), ["No matches"]);
  assert.deepEqual(fixture().texts(), ["No events yet"]);
});

test("a row leads to what it is about, and one without looks as if it did not", async () => {
  const f = fixture([
    event("sent", { about: { screen: "history", id: "r1" } }), event("deleted", { about: { screen: "history", id: "gone" } }),
    event("attack", { about: { screen: "fuzzer", id: "a1" } }), event("settings", { about: { screen: "capture-settings" } }),
    event("held", { about: { screen: "intercept", id: "h1" } }), event("let go", { about: { screen: "intercept", id: "h2" } }),
    event("answer", { about: { screen: "history", id: "h3" } }), event("old"), event("newer version", { about: { screen: "somewhere" } }),
  ]);
  f.state.intercepts = [{ id: "h1" }];
  f.state.responseIntercepts = [{ id: "h3" }];
  f.context.drawEventLog();
  assert.deepEqual(f.rows().map(node => text(node, "event-log-lead")),
    ["Open in HTTP", "Open in HTTP", "Open in Fuzzer", "Open in Settings", "Open in Intercept", undefined, "Open in Intercept", undefined, undefined]);
  for (const node of f.rows()) await f.context.openEventLogEntry(node._row.entry);
  assert.deepEqual(f.went, [
    ["history", "r1"], ["fuzzer", "a1"], ["capture-settings", undefined],
    ["intercept", undefined], ["request queue"], ["request", "h1"], ["intercept", undefined], ["response queue"], ["response", "h3"],
  ]);
  assert.deepEqual(f.toasts, ["This request is no longer in HTTP."]);
});

test("the arrow keys go through the rows as they are drawn", () => {
  const f = fixture([event("c"), event("b"), event("a", { days: 1 })]);
  const chosen = () => f.rows().filter(node => node.classList.contains("selected")).map(node => node._row.entry.title).join();
  for (const [step, title] of [[1, "c"], [1, "b"], [1, "a"], [1, "a"], [-1, "b"]]) {
    f.context.moveEventLogSelection(step);
    assert.equal(chosen(), title);
    assert.equal(f.list.attributes["aria-activedescendant"], f.list.seen.id);
  }
});

test("a new entry moves neither what is read nor an open group", () => {
  const old = Array.from({ length: 30 }, (_, index) => event(`old ${index}`));
  const pair = [event("pair", { message: "2" }), event("pair", { message: "1" })];
  const f = fixture([...pair, ...old]);
  // At the top with nothing chosen it is followed.
  f.state.eventLog = [event("first"), ...f.state.eventLog];
  f.context.drawEventLog();
  assert.equal(f.list.scrollTop, 0);
  f.context.toggleEventLogGroup(f.rows()[1]._row);
  f.list.scrollTop = 8 * ROW;
  const read = f.list.children[8], kept = [...f.list.children];
  f.state.eventLog = [event("second"), event("pair", { message: "3" }), ...f.state.eventLog];
  f.context.drawEventLog();
  assert.equal(read.offsetTop - f.list.scrollTop, 0, "the row stays where it was");
  assert.ok(kept.every(node => node.isConnected), "no row is made again");
  assert.equal(f.rows().find(node => node._row.count)._row.isOpen, true);
  // One that joins the entry that is chosen does not hide it.
  const one = fixture([event("Request sent", { id: "one" })]);
  one.context.selectEventLogRow("one");
  one.state.eventLog = [event("Request sent"), ...one.state.eventLog];
  one.context.drawEventLog();
  assert.equal(one.rows().length, 3);
  assert.ok(one.rows()[2].classList.contains("selected"));
  assert.equal(one.rows()[2].offsetTop - one.list.scrollTop, ROW, "nor move it");
});

test("nothing is drawn while another screen is open", () => {
  const f = fixture([event("a")]);
  const drawn = f.list.insertBefore;
  f.list.insertBefore = f.list.append = () => assert.fail("a row was drawn that nobody sees");
  f.state.activeTool = "proxy";
  for (let index = 0; index < 50; index += 1) {
    f.state.eventLog = [event(`failed ${index}`, { level: "warn" }), ...f.state.eventLog];
    f.context.renderEventLog();
  }
  Object.assign(f.list, { insertBefore: drawn, append: Node.prototype.append });
  f.state.activeTool = "logger";
  f.context.renderEventLog();
  assert.equal(f.rows().length, 51);
});

test("the rest of the log that comes after its first part is not drawn at once", () => {
  const all = Array.from({ length: 5000 }, (_, index) => event(`entry ${index}`));
  const f = fixture(all.slice(0, 200));
  f.context.selectEventLogRow(all[3].id);
  f.state.eventLog = all;
  f.context.drawEventLog();
  assert.equal(f.list.children.length, 200);
});

test("a long log is drawn a part at a time", () => {
  const f = fixture(Array.from({ length: 1000 }, (_, index) => event(`entry ${index}`)));
  assert.equal(f.list.children.length, 200);
  for (let step = 0; step < 250; step += 1) f.context.moveEventLogSelection(1);
  assert.equal(f.rows().find(node => node.classList.contains("selected"))._row.entry.title, "entry 249");
});

test("the chosen row has its whole message, and the others one line", () => {
  const css = fs.readFileSync(path.join(__dirname, "../web/styles.css"), "utf8");
  const rule = selector => css.split(`\n${selector} {`)[1]?.split("}")[0];
  assert.match(rule(".event-log-text"), /white-space: nowrap;[^]*text-overflow: ellipsis;|text-overflow: ellipsis;[^]*white-space: nowrap;/);
  assert.match(rule(".event-log-row.selected .event-log-text"), /white-space: pre-wrap;[^]*overflow-wrap: anywhere;|overflow-wrap: anywhere;[^]*white-space: pre-wrap;/);
});
