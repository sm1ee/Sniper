// The Changes button over a Replay response: which send it compares with, what
// it says, and where each change stands in the text on screen. The comparison
// itself is tested in src/response_changes.rs.
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { earlierResponse, countLabel, placeChanges, changesField, createController } = require("../web/replay-changes.js");
const { loadFunctions } = require("./frontend-test-helpers.cjs");

const { prettyFormat } = loadFunctions(["prettyFormat", "prettyJsonText", "prettyMarkup", "markupTagEnd", "readableMessage", "base64ToBytes"]);
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
const record = (id, body = "{}") => ({ id, status: 200, response: { headers: [], body_preview: body } });
const change = (part, at, old, now, range, noise = false) => ({
  part, at, noise, ...(old === null ? {} : { old }), ...(now === null ? {} : { new: now }), ...(range ? { range: { start: range[0], end: range[1] } } : {}),
});
// The change of one value, found in the body as the server counts it.
const field = (body, at, old, now, noise) => {
  const start = body.indexOf(now);
  return change("body", at, old, now, [start, start + now.length], noise);
};
const marked = (text, { ranges }) => ranges.map(({ from, to }) => text.slice(from, to));

function fixture(tab) {
  const element = () => ({
    attributes: {}, listeners: {}, hidden: false, disabled: false, textContent: "", title: "",
    setAttribute(name, value) { this.attributes[name] = value; },
    addEventListener(kind, run) { this.listeners[kind] = run; },
    click() {
      const event = { stopped: false, stopPropagation() { event.stopped = true; } };
      this.listeners.click(event);
      return event;
    },
  });
  const f = { tab, box: element(), button: element(), menuButton: element(), asked: [], painted: [], failed: [], rows: [] };
  f.answers = [];
  f.controller = createController({
    ...f,
    tab: () => f.tab,
    text: () => (f.tab.responseRecord ? `HTTP/1.1 ${f.tab.responseRecord.status}\n\n${f.tab.responseRecord.response.body_preview}` : null),
    body: (response) => response.body_preview,
    showText: () => { f.shownText = true; },
    compare: (before, after) => {
      f.asked.push(`${before.id} ${after.id}`);
      return new Promise((answer, fail) => f.answers.push({ answer, fail }));
    },
    menu: (_anchor, sections) => { f.rows = sections[0].rows; },
    paint: (placed, reveal) => f.painted.push({ ...placed, reveal }),
    fail: (error) => f.failed.push(error.message),
  });
  f.controller.sync();
  return f;
}
const tabOf = (...records) => ({
  id: "t", historyEntries: records.map((responseRecord) => ({ responseRecord })), historyIndex: records.length - 1, responseRecord: records.at(-1),
});

test("a response is compared with the one before it, or with the first", () => {
  const [one, two, three] = ["1", "2", "3"].map((id) => record(id));
  const tab = tabOf(one, two, null, three);
  assert.equal(earlierResponse(tab, "previous"), two, "a send that failed has no response to compare with");
  assert.equal(earlierResponse(tab, "first"), one);
  // ‹ goes back in the history: what came later is not before it.
  assert.equal(earlierResponse({ ...tab, historyIndex: 1 }, "previous"), one);
  assert.equal(earlierResponse({ ...tab, historyIndex: 0 }, "previous"), null);
  assert.equal(earlierResponse({ historyEntries: [] }, "first"), null);
});

test("the button counts the real changes and says when there may be more", () => {
  assert.equal(countLabel({ real: 0, noise: 4 }), "No changes");
  assert.equal(countLabel({ real: 1 }), "1 change");
  assert.equal(countLabel({ real: 3 }), "3 changes");
  assert.equal(countLabel({ real: 1, stopped: "cut_body" }), "1+ changes");
  assert.equal(countLabel({ real: 0, stopped: "cut_body" }), "Not all compared");
  assert.equal(countLabel({ real: 2000, stopped: "many_changes" }), "2,000+ changes");
});

test("a change in one line of JSON is found in Raw and in Pretty", () => {
  const body = '{"id":1003,"owner":{"name":"bob"},"tags":["a","c"],"at":"10:05"}';
  const message = { content_type: "application/json", body_preview: body };
  const raw = `HTTP/1.1 403\nServer: x\nX-Id: 7\nX-Id: 9\n\n${body}`;
  const changes = [
    change("status", "", "200", "403"),
    change("header", "X-Id", "8", "9"),
    field(body, "id", "1002", "1003"),
    field(body, "owner.name", '"alice"', '"bob"'),
    field(body, "tags[1]", '"b"', '"c"'),
    field(body, "at", '"10:00"', '"10:05"', true),
  ];
  const texts = ["403", "9", "1003", '"bob"', '"c"', '"10:05"'];
  for (const text of [raw, prettyFormat(raw, message)]) {
    const placed = placeChanges(changes, text, body);
    assert.deepEqual(marked(text, placed), texts);
    assert.deepEqual(placed.ranges.map((range) => range.noise), [false, false, false, false, false, true]);
    assert.equal(placed.ranges[2].title, "Was 1002");
    assert.equal(placed.notes.length, 0);
  }
  assert.notEqual(prettyFormat(raw, message), raw);
});

test("a change in HTML is found where Pretty lays it out, and a CRLF body where the editor shows it", () => {
  const body = "<ul><li>Alice</li>\r\n\r\n   <li>Bob <b>1003</b></li></ul>\u00a0<p>end</p>";
  const changes = [field(body, "line 3", "Carol", "Bob"), field(body, "line 3", "1002", "1003"), field(body, "line 3", null, "end")];
  const message = { content_type: "text/html", body_preview: body };
  const raw = `HTTP/1.1 200\n\n${body}`;
  for (const text of [raw, prettyFormat(raw, message)].map((text) => text.replaceAll("\r\n", "\n"))) {
    const placed = placeChanges(changes, text, body);
    assert.deepEqual(marked(text, placed), ["Bob", "1003", "end"]);
    assert.equal(placed.ranges[2].title, "New");
  }
});

test("a value of more lines is marked without its indent", () => {
  const body = '{"items":[{"sku":"hat"}]}';
  const raw = `HTTP/1.1 200\n\n${body}`;
  const added = [field(body, "items[0]", null, '{"sku":"hat"}')];
  const pretty = prettyFormat(raw, { content_type: "application/json", body_preview: body });
  assert.deepEqual(marked(pretty, placeChanges(added, pretty, body)), ["{", '"sku": "hat"', "}"]);
});

test("a trailer is marked behind the body, and one that is gone is told there", async () => {
  const body = '{"id":1}';
  const text = `HTTP/2 200\ngrpc-status: 5\n\n${body}\n\ngrpc-status: 5\nx-took: 7`;
  const changes = [change("trailer", "grpc-status", "0", "5"), change("trailer", "x-took", "6", "7", null, true), change("trailer", "x-old", "a", null)];
  const placed = placeChanges(changes, text, body);
  assert.deepEqual(marked(text, placed), ["5", "7"]);
  assert.equal(placed.ranges[0].from, text.lastIndexOf("grpc-status: 5") + "grpc-status: ".length);
  assert.deepEqual(placed.notes.map(({ at, text, line }) => [at, text, line]), [[text.length, "x-old: a", true]]);

  const sent = [];
  const { replayChangesHost } = loadFunctions(["replayChangesHost", "readableMessage", "base64ToBytes"], {
    CM: null, SniperReplayChanges: { changesField: () => ({}) }, document: { getElementById: () => null },
    showChoiceMenu: null, getActiveReplayTab: null, requireOkResponse: async () => {},
    fetch: async (_url, options) => { sent.push(JSON.parse(options.body)); return { json: async () => ({}) }; },
  });
  const trailers = [{ name: "grpc-status", value: "5" }];
  await replayChangesHost().compare(record("1"), { ...record("2"), response_trailers: trailers });
  assert.deepEqual([sent[0].before.response_trailers, sent[0].after.response_trailers], [undefined, trailers]);
});

test("a value that is gone is told where it stood, and a header that is gone below the others", () => {
  const body = '{"id":1,"total":5}';
  const at = '{"id":1'.length;
  const message = { content_type: "application/json", body_preview: body };
  const raw = `HTTP/1.1 200\nServer: x\n\n${body}`;
  const changes = [change("header", "X-Old", "v", null), change("body", "coupon", '"X"', null, [at, at])];
  for (const text of [raw, prettyFormat(raw, message)]) {
    const { ranges, notes } = placeChanges(changes, text, body);
    assert.equal(ranges.length, 0);
    assert.deepEqual(notes.map((note) => note.text), ["X-Old: v", 'coupon: "X"']);
    assert.ok(text.slice(0, notes[0].at).endsWith("Server: x") && notes[0].line);
    assert.ok(text.slice(0, notes[1].at).endsWith('"id":1') || text.slice(0, notes[1].at).endsWith('"id": 1'), text.slice(0, notes[1].at));
  }
  // Of a text the words are enough: a line number says nothing on the screen.
  const [note] = placeChanges([change("body", "line 1", "gone", null, [0, 0])], "HTTP/1.1 200\n\nx", "x").notes;
  assert.equal(note.text, "gone");
  // Bytes have no words, and a body that is gone no place.
  const [bytes] = placeChanges([change("body", "", "10 bytes", "12 bytes")], "HTTP/1.1 200\n\n\x00", "AA==").notes;
  assert.equal(bytes.text, "10 bytes → 12 bytes");
  assert.equal(bytes.gone, false);
  const [all] = placeChanges([change("body", "line 1", "z".repeat(900), null, [0, 0])], "HTTP/1.1 204", "").notes;
  assert.equal(all.at, "HTTP/1.1 204".length);
  assert.equal(all.text.length, 81);
});

test("the button is there from the second send on and asks only when it is pressed", async () => {
  const [one, two] = [record("1"), record("2", "ab")];
  const f = fixture(tabOf(one));
  assert.equal(f.box.hidden, true);
  f.tab = tabOf(one, two);
  f.controller.sync();
  assert.deepEqual([f.box.hidden, f.button.disabled, f.button.textContent], [false, false, "Changes"]);
  assert.equal(f.asked.length, 0);

  f.button.click();
  assert.equal(f.shownText, true);
  assert.deepEqual(f.asked, ["1 2"]);
  assert.equal(f.button.attributes["aria-pressed"], "true");
  assert.equal(f.menuButton.hidden, true, "the first response is the one before it");
  f.answers[0].answer({ real: 1, noise: 2, changes: [change("body", "line 1", "x", "b", [1, 2])] });
  await settle();
  assert.equal(f.button.textContent, "1 change");
  assert.match(f.button.title, /2 more changed by themselves/);
  assert.equal(f.painted.at(-1).reveal, "HTTP/1.1 200\n\na".length, "the first change comes into view");
  f.controller.sync();
  assert.equal(f.painted.at(-1).ranges.length, 1);
  assert.equal(f.painted.at(-1).reveal, undefined, "and not again at the next redraw");
  assert.equal(f.asked.length, 1);

  // Typing in the request clears the response; a draft has nothing to compare.
  f.tab = { ...f.tab, responseRecord: null };
  f.controller.sync();
  assert.deepEqual([f.box.hidden, f.button.disabled, f.button.textContent], [false, true, "Changes"]);
  assert.equal(f.painted.at(-1).ranges.length, 0);

  f.button.click();
  assert.equal(f.button.attributes["aria-pressed"], "false");
  f.tab = { type: "websocket" };
  f.controller.sync();
  assert.equal(f.box.hidden, true);
});

test("the comparison follows the response in view, and a late answer changes nothing", async () => {
  const [one, two, three] = ["1", "2", "3"].map((id) => record(id));
  const f = fixture(tabOf(one, two, three));
  f.button.click();
  assert.deepEqual(f.asked, ["2 3"]);
  f.tab = { ...f.tab, historyIndex: 1, responseRecord: two };
  f.controller.sync();
  assert.deepEqual(f.asked, ["2 3", "1 2"]);
  f.answers[0].answer({ real: 9, noise: 0, changes: [] });
  await settle();
  assert.equal(f.button.textContent, "Changes");
  f.answers[1].answer({ real: 0, noise: 0, changes: [] });
  await settle();
  assert.equal(f.button.textContent, "No changes");

  f.tab = tabOf(one, two, three);
  f.controller.sync();
  assert.equal(f.menuButton.hidden, false);
  assert.equal(f.menuButton.click().stopped, true, "a click that goes on closes the menu it opened");
  assert.deepEqual(f.rows.map((row) => [row.label, row.on]), [["Compare with the response before it", true], ["Compare with the first response", false]]);
  f.rows[1].pick();
  assert.equal(f.asked.at(-1), "1 3");
});

test("a comparison that fails lets go of the button", async () => {
  const f = fixture(tabOf(record("1"), record("2")));
  f.button.click();
  f.answers[0].fail(new Error("no answer"));
  await settle();
  assert.deepEqual(f.failed, ["no answer"]);
  assert.equal(f.button.attributes["aria-pressed"], "false");
  f.button.click();
  assert.equal(f.asked.length, 2, "the next press asks again");
});

test("the marks stay until the text is another", () => {
  const bundle = vm.createContext({ console, navigator: { userAgent: "node", platform: "MacIntel" }, window: {} });
  vm.runInContext(`${fs.readFileSync(path.join(__dirname, "../web/codemirror.bundle.js"), "utf8")}\nthis.CM = CM;`, bundle);
  const { field: marks, set } = changesField(bundle.CM);
  let state = bundle.CM.EditorState.create({ doc: "one two", extensions: [marks] });
  const count = () => {
    let found = 0;
    state.field(marks).between(0, state.doc.length, () => { found += 1; });
    return found;
  };
  const placed = {
    ranges: [{ from: 4, to: 7, noise: false, title: "Was 2" }, { from: 90, to: 95, noise: false, title: "" }],
    notes: [{ at: 0, text: "x", title: "x", gone: true }],
  };
  state = state.update({ effects: set.of(placed) }).state;
  assert.equal(count(), 2);
  state = state.update({ selection: { anchor: 1 } }).state;
  assert.equal(count(), 2);
  state = state.update({ changes: { from: 0, to: 7, insert: "other" } }).state;
  assert.equal(count(), 0);
});

test("the page has the button over the response, and the script before app.js", () => {
  const read = (name) => fs.readFileSync(path.join(__dirname, "..", name), "utf8");
  const html = read("web/index.html"), api = read("src/api.rs"), app = read("web/app.js");
  const response = html.slice(html.indexOf('id="replayResponseMeta"'), html.indexOf('id="replayResponseCM"'));
  assert.match(response, /id="replayChanges" hidden/);
  assert.match(response, /id="replayChangesButton"[^>]*aria-pressed="false"[^>]*>Changes</);
  assert.match(response, /id="replayChangesMenu"[^>]*aria-haspopup="menu"/);
  assert.ok(html.indexOf('src="/replay-changes.js"') > 0 && html.indexOf('src="/replay-changes.js"') < html.indexOf('src="/app.js"'));
  assert.match(api, /include_str!\("\.\.\/web\/replay-changes\.js"\)/);
  assert.match(app, /SniperReplayChanges\?\.sync\(\)/);
});
